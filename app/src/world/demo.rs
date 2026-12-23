//! Live previews of each [`ColumnTransition`] for the preferences page.
//!
//! A small procedural landscape streams through the same [`Terrain`] packer
//! and [`LiveScene`] as a real world: its centre loads once, then its outer
//! ring of columns enters and leaves on a loop. Every preview follows one
//! shared clock, so side-by-side previews stay in step.

use std::collections::HashSet;
use std::fmt::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use litematica_preview_core::{MeshBatch, PreviewOptions, Texture, load_chunks};
use rune::wgpu;

use super::terrain::Terrain;
use super::{Coord, WIDTH};
use crate::render::camera::Camera;
use crate::render::context::LiveScene;
use crate::render::lighting::FrameLighting;
use crate::render::scene::ColumnTransition;
use crate::render::upload::UploadWindow;

/// Columns along each side of the landscape.
const SIDE: i32 = 5;
/// Tallest terrain plus a tree stays under it; the meshed volume must stay under the core's
/// structure size limit.
const HEIGHT: i32 = 12;
/// Column pitch in the meshed schematic. The air between columns meshes each
/// one closed, like a streamed region column.
const SPACING: i32 = 2 * WIDTH;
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
/// Every block state [`schematic`] places.
const STATES: [&str; 6] = [
    "stone",
    "dirt",
    "grass_block",
    "coal_ore",
    "oak_log",
    "oak_leaves",
];

/// The meshed landscape, shared by every preview.
struct Landscape {
    columns: Vec<(Coord, MeshBatch)>,
    textures: Vec<Texture>,
    /// Column order of the loop: centre outward, then around the ring.
    order: Vec<Coord>,
}

static LANDSCAPE: OnceLock<Option<Landscape>> = OnceLock::new();
static MESHING: AtomicBool = AtomicBool::new(false);

/// The landscape once its worker has meshed it; the first call starts the worker.
fn landscape() -> Option<&'static Landscape> {
    if !MESHING.swap(true, Ordering::Relaxed) {
        std::thread::spawn(|| {
            let landscape = Landscape::mesh();
            if let Err(error) = &landscape {
                eprintln!("The transition preview landscape failed to mesh: {error}");
            }
            let _ = LANDSCAPE.set(landscape.ok());
        });
    }
    LANDSCAPE.get()?.as_ref()
}

impl Landscape {
    fn mesh() -> Result<Self, String> {
        let pack = crate::preview::vanilla_pack()?;
        let options = PreviewOptions {
            chunk_size: Some(WIDTH as u16),
            ..PreviewOptions::default()
        };
        let mut columns = Vec::new();
        let mut textures = Vec::new();
        load_chunks(
            schematic().as_bytes(),
            &pack,
            options,
            |mut batch| {
                textures.append(&mut batch.textures);
                let [x, z] =
                    [0, 2].map(|axis| (batch.source_min[axis] / SPACING as f32).round() as i32);
                let shift = [x, 0, z].map(|c| (c * (WIDTH - SPACING)) as f32);
                for axis in [0, 2] {
                    batch.origin[axis] += shift[axis];
                    batch.source_min[axis] += shift[axis];
                    batch.source_max[axis] += shift[axis];
                    batch.info.min[axis] += shift[axis];
                    batch.info.max[axis] += shift[axis];
                }
                let coord = (x, 0, z);
                batch.chunk_coord = Some(coord);
                columns.push((coord, batch));
                Ok(())
            },
            |_, _| Ok(()),
            || Ok(()),
        )?;
        let centre = (SIDE - 1) as f32 * 0.5;
        let mut order: Vec<_> = columns.iter().map(|(coord, _)| *coord).collect();
        order.sort_by(|&(ax, _, az), &(bx, _, bz)| {
            let key = |x: i32, z: i32| {
                let (dx, dz) = (x as f32 - centre, z as f32 - centre);
                (dx.abs().max(dz.abs()), dz.atan2(dx))
            };
            let (a, b) = (key(ax, az), key(bx, bz));
            a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1))
        });
        Ok(Self {
            columns,
            textures,
            order,
        })
    }

    fn bounds() -> ([f32; 3], [f32; 3]) {
        let side = (SIDE * WIDTH) as f32 - 0.5;
        ([-0.5; 3], [side, HEIGHT as f32 - 0.5, side])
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

/// Rolling hills of grass over dirt and stone, with a few oaks, as SNBT
/// structure data laid out [`SPACING`] apart.
fn schematic() -> String {
    let size = SPACING * (SIDE - 1) + WIDTH;
    let mut data = String::new();
    let mut put = |x: i32, y: i32, z: i32, state: &str| {
        let cx = x.div_euclid(WIDTH);
        let cz = z.div_euclid(WIDTH);
        let at = [
            cx * SPACING + x.rem_euclid(WIDTH),
            y,
            cz * SPACING + z.rem_euclid(WIDTH),
        ];
        let _ = write!(
            data,
            "{{pos:[{},{},{}],state:\"minecraft:{state}\"}},",
            at[0], at[1], at[2]
        );
    };
    let span = SIDE * WIDTH;
    for x in 0..span {
        for z in 0..span {
            let (fx, fz) = (x as f32, z as f32);
            let ground = 5.0
                + 1.4 * (fx * 0.11).sin()
                + 1.1 * (fz * 0.09 + 1.3).sin()
                + 0.8 * ((fx + fz) * 0.07).cos();
            let top = (ground.round() as i32).clamp(2, 7);
            for y in 0..top {
                let state = if y == top - 1 {
                    "grass_block"
                } else if y >= top - 3 {
                    "dirt"
                } else if (x * 7 + y * 13 + z * 5) % 23 == 0 {
                    "coal_ore"
                } else {
                    "stone"
                };
                put(x, y, z, state);
            }
            let (lx, lz) = (x.rem_euclid(WIDTH), z.rem_euclid(WIDTH));
            if (5..=10).contains(&lx) && (5..=10).contains(&lz) && (x * 31 + z * 17) % 97 == 0 {
                tree(&mut put, x, top, z);
            }
        }
    }
    data.pop();
    let palette = STATES
        .map(|state| format!("\"minecraft:{state}\""))
        .join(",");
    format!(
        "{{DataVersion:3953,size:[{size},{HEIGHT},{size}],palette:[{palette}],data:[{data}],entities:[]}}"
    )
}

fn tree(put: &mut impl FnMut(i32, i32, i32, &str), x: i32, ground: i32, z: i32) {
    for y in ground..ground + 4 {
        put(x, y, z, "oak_log");
    }
    for dy in 2..5 {
        let reach = if dy == 4 { 1 } else { 2 };
        for dx in -reach..=reach {
            for dz in -reach..=reach {
                if (dx, dz) != (0, 0) || dy == 4 {
                    put(x + dx, ground + dy, z + dz, "oak_leaves");
                }
            }
        }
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
        Self {
            transition,
            scene,
            camera: Camera::new(),
            stage: None,
            fitted: None,
        }
    }

    fn ensure_stage(&mut self, landscape: &Landscape) {
        if self.stage.is_some() {
            return;
        }
        let (min, max) = Landscape::bounds();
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
            let Some((_, source)) = landscape.columns.iter().find(|(c, _)| *c == coord) else {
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
    pub(crate) fn advance(&mut self, dt: f32, reduced_motion: bool) -> Result<(), String> {
        let Some(landscape) = landscape() else {
            return Ok(());
        };
        self.clock += dt;
        for preview in &mut self.previews {
            preview.sync(landscape, self.clock)?;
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
