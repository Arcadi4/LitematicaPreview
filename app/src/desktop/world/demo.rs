//! Preference panes share the decoded samples but render into independent GPU targets.

use std::collections::HashSet;
use std::sync::{Arc, Once, OnceLock};

use litematica_preview_core::{
    MeshBatch, PackAtlas, PreviewOptions, RegionSession, RegionSessionOptions, RegionSource,
    RegionStep, Texture,
};
use litematica_shaderpack::source::World as ShaderWorld;
use litematica_viewer::HiddenLiquids;
use rune::wgpu;

use super::{Coord, WIDTH, focus_column};
use crate::desktop::diorama::Diorama;
use crate::desktop::preferences_ui::{PreviewChoice, PreviewPane};
use crate::desktop::preview;
use crate::desktop::source::Source;
use crate::region::region_focus;
use crate::resources::{self, Demo};
use litematica_render::camera::Camera;
use litematica_render::context::LiveScene;
use litematica_render::settings::WorldBackground;
use litematica_render::terrain::Terrain;
use litematica_render::terrain::{Heightfield, Tile};
use litematica_render::upload::UploadWindow;

const RADIUS: i32 = 2;
/// The central 3×3 columns come first in the ring order.
const CORE: usize = 9;
/// Seconds before the outer ring first enters; the centre loads meanwhile.
const RING_START: f32 = 1.0;
/// Seconds in one enter, hold, leave, hold loop of the outer ring.
const PERIOD: f32 = 6.0;
const ENTER_STEP: f32 = 0.15;
const LEAVE_START: f32 = 3.6;
const LEAVE_STEP: f32 = 0.1;
const CORE_STEP: f32 = 0.07;
/// A lens wide enough for the clouds overhead, the horizon and the space below the terrain, even
/// in a pane taller than it is wide.
const HORIZON_FOV: f32 = 64.0;
const HORIZON_MIN_PITCH: f32 = 0.1;
/// Blocks that view spans vertically at the terrain's centre. Panes narrower than
/// [`HORIZON_ASPECT`] span more, which keeps the terrain's sides in view.
const HORIZON_SPAN: f32 = 124.0;
const HORIZON_ASPECT: f32 = 1.25;

pub(crate) struct Sample {
    batches: Vec<MeshBatch>,
    textures: Vec<Texture>,
    min: [f32; 3],
    max: [f32; 3],
    ring: Option<Vec<Coord>>,
    heights: Heightfield,
}

struct Cache {
    start: Once,
    ready: OnceLock<Result<Sample, String>>,
}

impl Cache {
    const fn new() -> Self {
        Self {
            start: Once::new(),
            ready: OnceLock::new(),
        }
    }

    fn load(
        &'static self,
        mesh: fn() -> Result<Sample, String>,
    ) -> Option<&'static Result<Sample, String>> {
        self.start.call_once(|| {
            std::thread::spawn(move || {
                let result = mesh();
                if let Err(error) = &result {
                    eprintln!("Failed to prepare preference preview: {error}");
                }
                let _ = self.ready.set(result);
            });
        });
        self.ready.get()
    }
}

impl Sample {
    pub(crate) fn centre(&self) -> [f32; 3] {
        std::array::from_fn(|i| (self.min[i] + self.max[i]) * 0.5)
    }

    /// Where a ray first meets the sample's terrain.
    pub(crate) fn pick(
        &self,
        origin: [f64; 3],
        dir: [f32; 3],
        ceiling: Option<i32>,
        hidden: HiddenLiquids,
    ) -> Option<[f64; 3]> {
        self.heights.pick(origin, dir, ceiling, hidden)
    }

    pub(crate) fn cottage() -> Option<&'static Result<Self, String>> {
        static CACHE: Cache = Cache::new();
        CACHE.load(Self::mesh_schematic)
    }

    pub(crate) fn woodlands() -> Option<&'static Result<Self, String>> {
        static CACHE: Cache = Cache::new();
        CACHE.load(Self::mesh_world)
    }

    fn mesh_schematic() -> Result<Self, String> {
        let mut batches = Vec::new();
        let metadata = preview::decode(
            preview::PreviewRequest {
                source: &Source::Demo(Demo::MedievalCottage),
                layers: &[],
                options: PreviewOptions::default(),
                limits: preview::decode_limits(),
                max_texture_side: preview::MAX_ATLAS_SIDE,
                solid: false,
                rules: None,
            },
            &preview::PackCache::new(),
            || Ok(()),
            |_, _| Ok(()),
            |_, _| Ok(()),
            |batch| {
                batches.push(batch);
                Ok(())
            },
            |_, _, _| {},
        )?;
        Ok(Self {
            batches,
            textures: Vec::new(),
            min: metadata.min,
            max: metadata.max,
            ring: None,
            heights: Heightfield::default(),
        })
    }

    pub(crate) fn mesh_world() -> Result<Self, String> {
        let dimension = ShaderWorld::Overworld;
        let region = resources::woodlands_start(dimension);
        let source = RegionSource::Memory {
            region,
            bytes: resources::woodlands(dimension, region)?.into(),
        };
        let pack = preview::vanilla_pack()?;
        let atlas = PackAtlas::build(&pack, preview::MAX_ATLAS_SIDE)?;
        let options = RegionSessionOptions {
            preview: PreviewOptions {
                chunk_size: Some(WIDTH as u16),
                ..PreviewOptions::default()
            },
            limits: preview::stream_decode_limits(),
            caps: false,
            rules: None,
        };
        let mut session = RegionSession::open_columns([source], &pack, atlas, options, &|| Ok(()))
            .map_err(|error| error.to_string())?;
        let mut textures: Vec<_> = session.take_atlas().into_iter().collect();
        let (cx, cz) = focus_column(region_focus(region));
        let mut order: Vec<_> = (cx - RADIUS..=cx + RADIUS)
            .flat_map(|x| (cz - RADIUS..=cz + RADIUS).map(move |z| (x, 0, z)))
            .collect();
        order.sort_by(|&(ax, _, az), &(bx, _, bz)| {
            let key = |x: i32, z: i32| {
                let (dx, dz) = ((x - cx) as f32, (z - cz) as f32);
                (dx.abs().max(dz.abs()), dz.atan2(dx))
            };
            let (a, b) = (key(ax, az), key(bx, bz));
            a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1))
        });
        session.set_requests(&order);
        let mut columns = Vec::with_capacity(order.len());
        let mut heights = Heightfield::default();
        loop {
            match session.step(&|| Ok(()))? {
                RegionStep::Batch(mut batch) => {
                    textures.append(&mut batch.textures);
                    if let Some(coord) = batch.chunk_coord
                        && let Some(tile) = Tile::extract(coord, &batch)
                    {
                        heights.insert(coord, tile);
                    }
                    columns.push(batch);
                }
                RegionStep::Empty(coord) => return Err(format!("Missing demo column {coord:?}")),
                RegionStep::Idle => break,
            }
        }
        let info = session.info();
        let centre = std::array::from_fn(|i| f64::from(info.min[i] + info.max[i]) * 0.5);
        heights.set_bounds(centre, (RADIUS * WIDTH + WIDTH / 2) as f32);
        Ok(Self {
            batches: columns,
            textures,
            min: info.min,
            max: info.max,
            ring: Some(order),
            heights,
        })
    }

    fn wanted(index: usize, clock: f32) -> bool {
        if index < CORE {
            return clock >= index as f32 * CORE_STEP;
        }
        if clock < RING_START {
            return false;
        }
        let ring = (index - CORE) as f32;
        let t = (clock - RING_START).rem_euclid(PERIOD);
        ring * ENTER_STEP <= t && t < LEAVE_START + ring * LEAVE_STEP
    }
}

/// A [`MeshBatch`] copy without its textures, which upload once per scene.
fn copy(batch: &MeshBatch) -> MeshBatch {
    MeshBatch {
        geometry: batch.geometry.clone(),
        vertex_stride: batch.vertex_stride,
        parts: batch.parts.clone(),
        caps: batch.caps.clone(),
        shaded_caps: batch.shaded_caps.clone(),
        textures: Vec::new(),
        origin: batch.origin,
        extent: batch.extent,
        source_min: batch.source_min,
        source_max: batch.source_max,
        chunk_coord: batch.chunk_coord,
        vertex_count: batch.vertex_count,
        index_count: batch.index_count,
        info: batch.info,
    }
}

pub(crate) struct Preview<'a> {
    scene: LiveScene,
    camera: Camera,
    stage: Option<Stage>,
    sample: &'a Sample,
    fitted: Option<(u32, u32)>,
}

struct Stage {
    terrain: Terrain,
    resident: HashSet<Coord>,
    window: Arc<UploadWindow>,
}

impl<'a> Preview<'a> {
    pub(crate) fn new(
        mut scene: LiveScene,
        sample: &'a Sample,
        pane: PreviewPane,
    ) -> Result<Self, String> {
        scene.prepare(sample.min, sample.max);
        for texture in &sample.textures {
            scene
                .upload_texture(texture)
                .map_err(|error| error.to_string())?;
        }
        let mut camera = Camera::new();
        if sample.ring.is_some() {
            camera.set_world(sample.centre(), 256.0, true);
            scene.set_world_fog(true);
        } else {
            camera.set_model_bounds(sample.min, sample.max);
        }
        let window = scene.upload_window(4);
        let stage = if let PreviewPane::Choice(PreviewChoice::Transition(transition)) = pane {
            scene.set_column_transition(transition);
            Some(Stage {
                terrain: Terrain::default(),
                resident: HashSet::new(),
                window,
            })
        } else {
            // Keep the same camera and bounds for both save choices. Only the individual
            // region omits the surrounding columns, without copying or remeshing the sample.
            let cutout = (pane == PreviewPane::Choice(PreviewChoice::Save(false)))
                .then(|| &sample.ring.as_ref().expect("Woodlands columns")[..CORE]);
            for batch in &sample.batches {
                if let Some(columns) = cutout
                    && !batch
                        .chunk_coord
                        .is_some_and(|coord| columns.contains(&coord))
                {
                    continue;
                }
                let bytes = batch.geometry.len()
                    + batch.textures.iter().map(|t| t.pixels.len()).sum::<usize>();
                let permit = window.acquire(bytes, &|| Ok(()))?;
                scene
                    .attach(batch, permit)
                    .map_err(|error| error.to_string())?;
            }
            None
        };
        Ok(Self {
            scene,
            camera,
            stage,
            sample,
            fitted: None,
        })
    }

    /// Draws the sample as the island `diorama` looks at.
    pub(crate) fn encode_diorama(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        diorama: &Diorama,
        size: (u32, u32),
        scale: f32,
        corner: f32,
    ) -> Result<wgpu::TextureView, String> {
        self.scene.set_world_fog(false);
        self.scene.set_world_sun(Some(diorama.minute()));
        self.scene
            .set_daylight(diorama.daylight(size, scale, corner));
        let (view, _) = self
            .scene
            .encode(encoder, size, diorama.camera())
            .map_err(|error| error.to_string())?;
        Ok(view)
    }

    pub(crate) fn advance(
        &mut self,
        clock: f32,
        dt: f32,
        reduced_motion: bool,
    ) -> Result<(), String> {
        let (Some(stage), Some(order)) = (&mut self.stage, &self.sample.ring) else {
            return Ok(());
        };
        let scene = &mut self.scene;
        let mut leaving = Vec::new();
        let mut entering = Vec::new();
        for (index, &coord) in order.iter().enumerate() {
            let wanted = reduced_motion || Sample::wanted(index, clock);
            match (wanted, stage.resident.contains(&coord)) {
                (true, false) => entering.push(coord),
                (false, true) => leaving.push(coord),
                _ => {}
            }
        }
        let current = || Ok(());
        if !leaving.is_empty() {
            for coord in &leaving {
                stage.resident.remove(coord);
            }
            let mut update = stage.terrain.remove(&leaving);
            let permit = stage.window.acquire(0, &current)?;
            scene
                .update_terrain(None, &leaving, &mut update, permit)
                .map_err(|error| error.to_string())?;
        }
        for coord in entering {
            let Some(source) = self
                .sample
                .batches
                .iter()
                .find(|batch| batch.chunk_coord == Some(coord))
            else {
                continue;
            };
            let mut batch = copy(source);
            let mut update = stage.terrain.insert(coord, &mut batch);
            stage.resident.insert(coord);
            let permit = stage.window.acquire(batch.geometry.len(), &current)?;
            scene
                .update_terrain(Some(&batch), &[], &mut update, permit)
                .map_err(|error| error.to_string())?;
        }
        scene.advance_terrain(dt, reduced_motion);
        Ok(())
    }

    /// Draws the terrain under the sun at `minute`, before `background`. Its framing replaces
    /// the one [`Self::encode`] chooses, so a preview uses only one of the two.
    pub(crate) fn encode_background(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        minute: f32,
        background: WorldBackground,
        size: (u32, u32),
        orientation: [f32; 2],
    ) -> Result<wgpu::TextureView, String> {
        self.scene.set_world_sun(Some(minute));
        self.scene.set_world_sky(Some(minute), background);
        if self.fitted.replace(size) != Some(size) {
            self.camera.set_fov(HORIZON_FOV);
            self.camera.resize(size.0 as f32, size.1 as f32);
            let span = HORIZON_SPAN * (HORIZON_ASPECT / self.camera.aspect()).max(1.0);
            self.camera
                .set_island(self.sample.centre(), 256.0, span, HORIZON_MIN_PITCH);
        }
        self.render(encoder, size, orientation)
    }

    pub(crate) fn encode(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        orthographic: bool,
        size: (u32, u32),
        orientation: [f32; 2],
    ) -> Result<wgpu::TextureView, String> {
        self.camera.set_orthographic(orthographic);
        if self.fitted.replace(size) != Some(size) {
            self.camera.resize(size.0 as f32, size.1 as f32);
            self.camera.fit();
            if self.camera.is_world() {
                let span = 140.0 / self.camera.aspect().min(1.25);
                self.camera.zoom(span / self.camera.span());
            } else {
                self.camera.zoom(0.93);
            }
        }
        self.render(encoder, size, orientation)
    }

    fn render(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        size: (u32, u32),
        orientation: [f32; 2],
    ) -> Result<wgpu::TextureView, String> {
        self.camera.set_orientation(orientation[0], orientation[1]);
        let (view, _) = self
            .scene
            .encode(encoder, size, &self.camera)
            .map_err(|error| error.to_string())?;
        Ok(view)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use litematica_render::context::request_headless_device;
    use litematica_render::test_support::read_frame;

    #[test]
    fn the_region_card_shows_the_same_terrain_without_the_surrounding_world() {
        let Ok((device, queue, _)) = request_headless_device() else {
            eprintln!("No headless adapter for the save preview test");
            return;
        };
        let factory = LiveScene::new(&device, &queue);
        let sample = Sample::mesh_world().unwrap();
        let render = |enabled| {
            let pane = PreviewPane::Choice(PreviewChoice::Save(enabled));
            let mut preview = Preview::new(factory.sibling(), &sample, pane).unwrap();
            preview.advance(0.0, 0.0, true).unwrap();
            let mut encoder = device.create_command_encoder(&Default::default());
            let orientation = [std::f32::consts::FRAC_PI_4, 0.72];
            let view = preview
                .encode(&mut encoder, true, (128, 128), orientation)
                .unwrap();
            read_frame(&device, &queue, encoder, view.texture())
        };
        let world = render(true);
        let region = render(false);
        let width = |pixels: &[u8]| {
            let rows = pixels.as_chunks::<{ 128 * 4 }>().0;
            (0..128)
                .filter(|&x| rows.iter().any(|row| row[x * 4 + 3] > 127))
                .count()
        };
        let full = width(world.rgba());
        let cut = width(region.rgba());
        assert!(
            full > 80 && cut > full / 2 && cut < full * 3 / 4,
            "{full} vs {cut}"
        );
        // A smaller picture made by zooming out would move the trees and ground too.
        let shared = world
            .rgba()
            .as_chunks::<4>()
            .0
            .iter()
            .zip(region.rgba().as_chunks::<4>().0)
            .filter(|(a, b)| a[3] == 255 && a == b)
            .count();
        assert!(shared > 128, "only {shared} matching terrain pixels");
    }
}
