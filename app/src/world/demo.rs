//! Live previews of each [`ColumnTransition`] for the preferences page.
//!
//! The centre of the bundled world sample stays loaded while the outer ring
//! enters and leaves on a shared clock.

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use litematica_preview_core::{
    MeshBatch, PackAtlas, PreviewOptions, RegionSession, RegionSessionOptions, RegionStep, Texture,
};
use rune::wgpu;

use super::terrain::Terrain;
use super::{Coord, WIDTH, focus_column, region_focus};
use crate::preview;
use crate::render::camera::Camera;
use crate::render::context::LiveScene;
use crate::render::lighting::FrameLighting;
use crate::render::scene::ColumnTransition;
use crate::render::upload::UploadWindow;

const RADIUS: i32 = 2;
/// Seconds before the outer ring first enters; the centre loads meanwhile.
const RING_START: f32 = 1.0;
/// Seconds in one enter, hold, leave, hold loop of the outer ring.
const PERIOD: f32 = 6.0;
const ENTER_STEP: f32 = 0.15;
const LEAVE_START: f32 = 3.6;
const LEAVE_STEP: f32 = 0.1;
const CORE_STEP: f32 = 0.07;
/// Camera distance relative to the fitted view; the landscape overfills it slightly.
const FRAMING: f32 = 0.7;
/// Radians per second the camera circles the landscape.
const ORBIT: f32 = 0.12;

/// The meshed landscape, shared by every preview.
struct Landscape {
    columns: Vec<MeshBatch>,
    textures: Vec<Texture>,
    min: [f32; 3],
    max: [f32; 3],
    /// Column order of the loop: centre outward, then around the ring.
    order: Vec<Coord>,
}

static LANDSCAPE: OnceLock<Option<Landscape>> = OnceLock::new();
static MESHING: AtomicBool = AtomicBool::new(false);

/// The landscape once its worker has meshed it; the first call starts the worker.
fn landscape(path: &Path) -> Option<&'static Landscape> {
    if !MESHING.swap(true, Ordering::Relaxed) {
        let path = path.to_owned();
        std::thread::spawn(move || {
            let landscape = crate::resources::world_demo(&path, true)
                .and_then(|region| Landscape::mesh(&region));
            if let Err(error) = &landscape {
                eprintln!("The transition preview landscape failed to mesh: {error}");
            }
            let _ = LANDSCAPE.set(landscape.ok());
        });
    }
    LANDSCAPE.get()?.as_ref()
}

impl Landscape {
    fn mesh(path: &Path) -> Result<Self, String> {
        let pack = preview::vanilla_pack()?;
        let atlas = PackAtlas::build(&pack, preview::MAX_ATLAS_SIDE)?;
        let options = RegionSessionOptions {
            preview: PreviewOptions {
                chunk_size: Some(WIDTH as u16),
                ..PreviewOptions::default()
            },
            limits: preview::stream_decode_limits(),
        };
        let mut session =
            RegionSession::open_columns(&[path.to_owned()], &pack, atlas, options, &|| Ok(()))
                .map_err(|error| error.to_string())?;
        let mut textures: Vec<_> = session.take_atlas().into_iter().collect();
        let (cx, cz) = focus_column(region_focus(path).ok_or("Invalid demo region name")?);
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
        loop {
            match session.step(&|| Ok(()))? {
                RegionStep::Batch(mut batch) => {
                    textures.append(&mut batch.textures);
                    columns.push(batch);
                }
                RegionStep::Empty(coord) => return Err(format!("Missing demo column {coord:?}")),
                RegionStep::Idle => break,
            }
        }
        let info = session.info();
        Ok(Self {
            columns,
            textures,
            min: info.min,
            max: info.max,
            order,
        })
    }

    /// Whether the column at `index` in [`Self::order`] is resident at
    /// `clock` seconds into the loop.
    fn wanted(&self, index: usize, clock: f32) -> bool {
        let core = self.order.len().min(9);
        if index < core {
            return clock >= index as f32 * CORE_STEP;
        }
        if clock < RING_START {
            return false;
        }
        let ring = (index - core) as f32;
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

/// One preview: its own scene and pipelines, so several can encode in one
/// frame without sharing uniforms.
struct Preview {
    transition: ColumnTransition,
    scene: LiveScene,
    camera: Camera,
    stage: Option<Stage>,
    /// Pane size the camera last fitted the landscape to.
    fitted: Option<(u32, u32)>,
}

struct Stage {
    terrain: Terrain,
    resident: HashSet<Coord>,
    window: Arc<UploadWindow>,
}

impl Preview {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue, transition: ColumnTransition) -> Self {
        let mut scene = LiveScene::new(device, queue);
        scene.set_column_transition(transition);
        scene.set_world_fog(true);
        let mut camera = Camera::new();
        // Keep the miniature's narrow perspective independent of spectator FOV.
        camera.set_fov(28.0);
        Self {
            transition,
            scene,
            camera,
            stage: None,
            fitted: None,
        }
    }

    fn ensure_stage(&mut self, landscape: &Landscape) {
        if self.stage.is_some() {
            return;
        }
        let (min, max) = (landscape.min, landscape.max);
        self.scene.prepare(min, max);
        for texture in &landscape.textures {
            let _ = self.scene.upload_texture(texture);
        }
        self.camera.set_model_bounds(min, max);
        self.stage = Some(Stage {
            terrain: Terrain::default(),
            resident: HashSet::new(),
            window: self.scene.upload_window(4),
        });
    }

    fn sync(&mut self, landscape: &Landscape, clock: f32) -> Result<(), String> {
        self.ensure_stage(landscape);
        let (Some(stage), scene) = (self.stage.as_mut(), &mut self.scene) else {
            return Ok(());
        };
        let wanted: HashSet<Coord> = landscape
            .order
            .iter()
            .enumerate()
            .filter(|&(index, _)| landscape.wanted(index, clock))
            .map(|(_, coord)| *coord)
            .collect();
        let leaving: Vec<Coord> = stage.resident.difference(&wanted).copied().collect();
        let entering: Vec<Coord> = wanted.difference(&stage.resident).copied().collect();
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
            let Some(source) = landscape
                .columns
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
        Ok(())
    }
}

/// Every [`ColumnTransition`] previewed on one shared clock.
pub(crate) struct TransitionPreviews {
    clock: f32,
    previews: Vec<Preview>,
}

impl TransitionPreviews {
    pub(crate) fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        Self {
            clock: 0.0,
            previews: ColumnTransition::ALL
                .map(|transition| Preview::new(device, queue, transition))
                .into(),
        }
    }

    /// Steps the shared loop and every preview's column motion by `dt`
    /// seconds. The clock holds until the landscape has meshed, so the first
    /// frames show the centre loading.
    pub(crate) fn advance(
        &mut self,
        dt: f32,
        reduced_motion: bool,
        orthographic: bool,
        path: &Path,
    ) -> Result<(), String> {
        let Some(landscape) = landscape(path) else {
            return Ok(());
        };
        self.clock += dt;
        for preview in &mut self.previews {
            preview.sync(landscape, self.clock)?;
            if preview.camera.is_orthographic() != orthographic {
                preview.camera.set_orthographic(orthographic);
                preview.fitted = None;
            }
            preview.scene.advance_terrain(dt, reduced_motion);
        }
        Ok(())
    }

    /// Encodes `transition`'s preview at `size`, circling the landscape and
    /// leaning toward `aim` (each axis in `-1..=1`). `None` until the
    /// landscape has meshed.
    pub(crate) fn encode(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        transition: ColumnTransition,
        size: (u32, u32),
        lighting: FrameLighting,
        aim: [f32; 2],
        reduced_motion: bool,
    ) -> Result<Option<wgpu::TextureView>, String> {
        let orbit = if reduced_motion {
            0.0
        } else {
            self.clock * ORBIT
        };
        let Some(preview) = self
            .previews
            .iter_mut()
            .find(|preview| preview.transition == transition)
        else {
            return Ok(None);
        };
        if preview.stage.is_none() {
            return Ok(None);
        }
        if preview.fitted.replace(size) != Some(size) {
            preview.camera.resize(size.0 as f32, size.1 as f32);
            preview.camera.fit();
            preview.camera.zoom(FRAMING);
        }
        preview.camera.set_orientation(
            std::f32::consts::FRAC_PI_4 + orbit + aim[0] * 0.35,
            0.58 - aim[1] * 0.2,
        );
        preview.scene.set_lighting(lighting);
        let (view, _) = preview
            .scene
            .encode(encoder, size, &preview.camera)
            .map_err(|error| error.to_string())?;
        Ok(Some(view))
    }
}
