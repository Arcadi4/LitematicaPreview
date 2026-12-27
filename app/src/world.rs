//! Minecraft dimension layout detection and the region streaming thread.

pub(crate) mod demo;
mod height;
mod planner;
pub(crate) mod surface;
pub(crate) mod terrain;

use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use litematica_preview_core::{
    MeshBatch, PackAtlas, PreviewInfo, PreviewOptions, RegionSession, RegionSessionOptions,
    RegionSource, RegionStep, ShaderRules,
};
use parking_lot::{Mutex, RwLock};

use crate::browse_thumbnail::FileVersion;
use crate::preferences::WorldSettings;
use crate::preview::{self, PackLayer, PackRules};
use crate::render::camera::Frustum;
use crate::render::context::LiveScene;
use crate::render::upload::UploadWindow;
use crate::resources;
use crate::section::HiddenLiquids;
use crate::source::{Source, World, region_coord};
use surface::Heightfield;
use terrain::Terrain;

/// One mesh chunk coordinate in the session's chunk grid.
type Coord = (i32, i32, i32);
type Column = (i32, i32);

const STEP_BUDGET: Duration = Duration::from_millis(6);
const INFO_INTERVAL: Duration = Duration::from_millis(50);
const WIDTH: i32 = WorldSettings::COLUMN_BLOCKS as i32;
const WORLD_LAYERS: (i32, i32) = RegionSession::COLUMN_LAYERS;
const CANCELLED: &str = "The region stream was cancelled.";

pub(crate) struct Layout {
    pub world: World,
    pub regions: Vec<RegionSource>,
    pub layers: (i32, i32),
    /// Where the first view looks; see [`start_focus`].
    pub focus: [f32; 3],
}

pub(crate) fn region_focus((x, z): (i32, i32)) -> [f32; 3] {
    [x as f32 * 512.0 + 256.0, 64.0, z as f32 * 512.0 + 256.0]
}

/// A region starts with one location per chunk, zeroed for chunks that were never saved.
const LOCATIONS: usize = 4096;

/// The region's centre, or the saved chunk nearest to it when the centre was never generated.
pub(crate) fn start_focus(source: &Source) -> Option<[f32; 3]> {
    let region = source.region()?;
    let mut locations = [0; LOCATIONS];
    let read = source
        .open()
        .is_ok_and(|mut reader| reader.read_exact(&mut locations).is_ok());
    Some(if read {
        saved_focus(region, &locations)
    } else {
        region_focus(region)
    })
}

fn saved_focus(region: (i32, i32), locations: &[u8]) -> [f32; 3] {
    let [x, y, z] = region_focus(region);
    let nearest = locations
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
        .filter(|(_, location)| **location != [0; 4])
        .map(|(index, _)| [index % 32, index / 32].map(|chunk| chunk as f32 * WIDTH as f32 - 248.0))
        .min_by(|a, b| a[0].hypot(a[1]).total_cmp(&b[0].hypot(b[1])));
    match nearest {
        Some([dx, dz]) if dx.abs().max(dz.abs()) > WIDTH as f32 * 0.5 => [x + dx, y, z + dz],
        _ => [x, y, z],
    }
}

/// The world `source` belongs to, or None for a source that previews on its own: anything but
/// `<world>/region/r.<x>.<z>.mca` (case-insensitive) with at least one sibling region, or a
/// built-in region.
pub(crate) fn detect(source: &Source) -> Result<Option<Layout>, String> {
    match source {
        Source::File(path) => Ok(detect_folder(source, path)),
        Source::Demo(_) => Ok(None),
        Source::Woodlands(dimension, start) => {
            let world = World::Woodlands(*dimension);
            let mut focus = region_focus(*start);
            let regions = resources::woodlands_regions(*dimension)
                .iter()
                .map(|&region| {
                    let bytes = resources::woodlands(*dimension, region)?;
                    if region == *start
                        && let Some(locations) = bytes.get(..LOCATIONS)
                    {
                        focus = saved_focus(region, locations);
                    }
                    Ok(RegionSource::Memory {
                        region,
                        bytes: bytes.into(),
                    })
                })
                .collect::<Result<_, String>>()?;
            Ok(Some(Layout {
                layers: height::bounds(&world),
                world,
                regions,
                focus,
            }))
        }
    }
}

/// The world `source` streams as, by the same rules as [`detect`].
pub(crate) fn world_of(source: &Source) -> Option<World> {
    let world = source.world()?;
    match source {
        Source::File(path) => sibling_regions(path).map(|_| world),
        _ => Some(world),
    }
}

fn detect_folder(source: &Source, path: &Path) -> Option<Layout> {
    let world = source.world()?;
    let mut paths = sibling_regions(path)?;
    paths.sort_by_cached_key(|path| region_coord(path));
    Some(Layout {
        layers: height::bounds(&world),
        world,
        regions: paths.into_iter().map(RegionSource::File).collect(),
        focus: start_focus(source)?,
    })
}

/// Every region in the folder of `path`, itself included. None when it has no sibling.
fn sibling_regions(path: &Path) -> Option<Vec<PathBuf>> {
    let paths: Vec<PathBuf> = fs::read_dir(path.parent()?)
        .ok()?
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let path = entry.path();
            region_coord(&path)?;
            let kind = entry.file_type().ok()?;
            (kind.is_file() || (kind.is_symlink() && path.is_file())).then_some(path)
        })
        .collect();
    (paths.len() >= 2 && paths.iter().any(|entry| entry == path)).then_some(paths)
}

pub(crate) enum Event {
    Source(FileVersion),
    Paused {
        resident_bytes: usize,
    },
    Info {
        info: PreviewInfo,
        min_layer: i32,
        max_layer: i32,
        resident_bytes: usize,
        /// Whether `info` holds the bounds of any geometry, cut faces included.
        bounded: bool,
        /// The first view has finished loading.
        settled: bool,
    },
    Warning {
        message: String,
    },
    Failed {
        message: String,
    },
}

/// A single camera snapshot, in source coordinates, including its projection.
#[derive(Clone, Copy)]
pub(crate) struct View {
    pub focus: [f64; 3],
    pub eye: [f64; 3],
    pub forward: [f32; 3],
    pub frustum: Frustum,
}

pub(crate) struct Streamer {
    pub(crate) load_id: u64,
    commands: Sender<Command>,
    heights: Arc<RwLock<Heightfield>>,
    cancel: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

pub(crate) struct Start<'a> {
    pub load_id: u64,
    pub layout: Layout,
    pub settings: WorldSettings,
    pub layers: &'a [PackLayer],
    pub scene: &'a Arc<Mutex<LiveScene>>,
    pub upload: Arc<UploadWindow>,
    pub dispatch: crate::app::Dispatch,
    pub view: View,
    pub atlas_side: u32,
    pub packs: preview::PackCache,
    /// Mesh for a shader pack, in the layout its programs read.
    pub rules: Option<Arc<PackRules>>,
}

impl Streamer {
    pub(crate) fn start(start: Start<'_>) -> Result<Self, String> {
        let heights = Arc::new(RwLock::new(Heightfield::default()));
        let state = State {
            load_id: start.load_id,
            layout: start.layout,
            settings: start.settings.sanitized(),
            layers: start.layers.to_vec(),
            scene: Arc::downgrade(start.scene),
            upload: start.upload,
            dispatch: start.dispatch,
            view: start.view,
            heights: Arc::clone(&heights),
            atlas_side: start.atlas_side,
            packs: start.packs,
            rules: start.rules,
        };
        let (commands, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let join = thread::Builder::new()
            .name("region-stream".into())
            .spawn(move || worker(&state, &receiver, &flag))
            .map_err(|error| t!("preview.world.start_failed", error = error))?;
        Ok(Self {
            load_id: start.load_id,
            commands,
            heights,
            cancel,
            join: Some(join),
        })
    }

    pub(crate) fn set_view(&self, view: View) {
        let _ = self.commands.send(Command::View(view));
    }

    pub(crate) fn pick(
        &self,
        origin: [f64; 3],
        dir: [f32; 3],
        ceiling: Option<i32>,
        hidden: HiddenLiquids,
    ) -> Option<[f64; 3]> {
        self.heights.read().pick(origin, dir, ceiling, hidden)
    }

    pub(crate) fn surface_y(
        &self,
        x: f64,
        z: f64,
        ceiling: Option<i32>,
        hidden: HiddenLiquids,
    ) -> Option<f64> {
        self.heights.read().surface_y(x, z, ceiling, hidden)
    }

    pub(crate) fn set_settings(&self, settings: WorldSettings) {
        let _ = self.commands.send(Command::Settings(settings));
    }

    pub(crate) fn set_paused(&self, paused: bool) {
        let _ = self.commands.send(Command::Paused(paused));
    }
}

#[cfg(test)]
impl Streamer {
    /// A stream without a worker, over one column whose cells hold `surfaces`: the height of
    /// each and whether only a cut exposes it.
    pub(crate) fn idle(load_id: u64, surfaces: &[(f32, bool)]) -> Self {
        let mut heights = Heightfield::default();
        heights.set_bounds([0.0; 3], 384.0);
        heights.insert((0, 0, 0), surface::Tile::flat(surfaces));
        Self {
            load_id,
            commands: mpsc::channel().0,
            heights: Arc::new(RwLock::new(heights)),
            cancel: Arc::default(),
            join: None,
        }
    }
}

impl Drop for Streamer {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        let _ = self.commands.send(Command::Stop);
        let Some(join) = self.join.take() else {
            return;
        };
        // Reap off the UI thread: the worker may still be meshing a step.
        let _ = thread::Builder::new()
            .name("region-stream-reaper".into())
            .spawn(move || {
                let _ = join.join();
            });
    }
}

enum Command {
    View(View),
    Settings(WorldSettings),
    Paused(bool),
    Stop,
}

struct State {
    load_id: u64,
    layout: Layout,
    settings: WorldSettings,
    layers: Vec<PackLayer>,
    /// The window owns the scene, so a busy worker cannot hold on to a lost device.
    scene: Weak<Mutex<LiveScene>>,
    upload: Arc<UploadWindow>,
    dispatch: crate::app::Dispatch,
    view: View,
    heights: Arc<RwLock<Heightfield>>,
    atlas_side: u32,
    packs: preview::PackCache,
    rules: Option<Arc<PackRules>>,
}

impl State {
    fn scene(&self) -> Result<Arc<Mutex<LiveScene>>, String> {
        self.scene.upgrade().ok_or_else(|| CANCELLED.into())
    }
}

fn worker(state: &State, commands: &Receiver<Command>, cancel: &AtomicBool) {
    let result = catch_unwind(AssertUnwindSafe(|| stream(state, commands, cancel)))
        .unwrap_or_else(|panic| Err(preview::panic_message(panic)));
    if let Err(message) = result
        && !cancel.load(Ordering::Relaxed)
        && state.scene.strong_count() > 0
    {
        emit(state, Event::Failed { message });
    }
}

fn emit(state: &State, event: Event) {
    let load_id = state.load_id;
    let dispatch = state.dispatch.clone();
    dispatch.update(move |s, tx| s.stream_event(load_id, event, tx));
}

fn stream(state: &State, commands: &Receiver<Command>, cancel: &AtomicBool) -> Result<(), String> {
    let check = || {
        if cancel.load(Ordering::Relaxed) {
            Err(CANCELLED.to_string())
        } else {
            Ok(())
        }
    };
    emit(state, Event::Source(state.layout.world.version()?));
    // The resolved pack must outlive the session that borrows it.
    let pack = state.packs.resolve(&state.layers, &check)?;
    let atlas_side = state.atlas_side.min(preview::MAX_ATLAS_SIDE);
    // Atlas packing has no cancellation hook; it is the only phase that cannot stop early.
    let atlas = if state.rules.is_some() {
        PackAtlas::build_for_shaders(&pack, atlas_side)?
    } else {
        PackAtlas::build(&pack, atlas_side)?
    };
    let materials = state.rules.is_some().then(|| atlas.material_maps(&pack));
    if let World::Folder(directory) = &state.layout.world
        && directory
            .parent()
            .is_some_and(|root| root.join("entities").is_dir())
    {
        emit(
            state,
            Event::Warning {
                message: t!("preview.world.entities_not_shown").into(),
            },
        );
    }
    let mut settings = state.settings.clone();
    let options = RegionSessionOptions {
        preview: PreviewOptions {
            chunk_size: Some(WIDTH as u16),
            ..crate::memory::preview_options()
        },
        limits: preview::stream_decode_limits(),
        caps: true,
        rules: state
            .rules
            .clone()
            .map(|rules| rules as Arc<dyn ShaderRules>),
    };
    let regions = state.layout.regions.iter().cloned();
    let core =
        RegionSession::open_columns(regions, &pack, atlas, options, &check).map_err(|error| {
            t!(
                "preview.world.open_failed",
                location = state.layout.world.location(),
                error = error
            )
        })?;
    check()?;
    let mut session = Resident {
        core,
        terrain: Terrain::default(),
        heights: &state.heights,
    };

    let mut view = state.view;
    let mut planned_focus = view.focus;
    let mut nearest = Vec::new();
    let mut admission = Admission::default();
    let [x, _, z] = view.focus.map(|p| p as f32);
    let radius = settings.block_radius();
    let (low, high) = state.layout.layers;
    state.scene()?.lock().prepare(
        [x - radius, low as f32, z - radius],
        [x + radius, high as f32, z + radius],
    );
    if let Some(materials) = materials {
        let scene = state.scene()?;
        let mut scene = scene.lock();
        scene.set_resource_pack(Arc::clone(&pack));
        scene
            .upload_materials(&materials)
            .map_err(|error| error.to_string())?;
    }
    // The session never releases the atlas, so terrain gets the whole budget on top of it.
    let atlas_bytes = if let Some(texture) = session.core.take_atlas() {
        state
            .scene()?
            .lock()
            .upload_texture(&texture)
            .map_err(|error| error.to_string())?;
        texture.pixels.len()
    } else {
        0
    };
    let budget = crate::memory::world_budget_bytes().saturating_add(atlas_bytes);

    let mut last_info = Instant::now()
        .checked_sub(INFO_INTERVAL)
        .unwrap_or_else(Instant::now);
    let mut warnings = Warnings::default();
    let mut seen_geometry = false;
    let mut settled = false;
    let mut searching = false;
    let mut settings_dirty = false;
    let mut reconcile_due = true;
    let mut info_dirty = false;
    let mut paused = false;
    let mut view_dirty = true;

    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        let mut stop = false;
        let was_paused = paused;
        let idle = session.core.pending() == 0 && !reconcile_due && admission.complete();
        if paused || idle {
            let received = if !paused && info_dirty {
                let wait = INFO_INTERVAL.saturating_sub(last_info.elapsed());
                commands.recv_timeout(wait).map_err(Some)
            } else {
                commands.recv().map_err(|_| None)
            };
            match received {
                Ok(command) => {
                    stop |= apply_command(
                        command,
                        &mut view,
                        &mut settings,
                        &mut view_dirty,
                        &mut settings_dirty,
                        &mut paused,
                    );
                }
                Err(Some(std::sync::mpsc::RecvTimeoutError::Timeout)) => {
                    if maybe_info(state, &session, &mut last_info, seen_geometry, settled) {
                        info_dirty = false;
                    }
                    continue;
                }
                Err(_) => return Ok(()),
            }
        }
        while let Ok(command) = commands.try_recv() {
            info_dirty |= matches!(command, Command::Paused(false));
            stop |= apply_command(
                command,
                &mut view,
                &mut settings,
                &mut view_dirty,
                &mut settings_dirty,
                &mut paused,
            );
        }
        if stop {
            return Ok(());
        }
        if paused {
            if !was_paused {
                emit(
                    state,
                    Event::Paused {
                        resident_bytes: resident_bytes(&session),
                    },
                );
            }
            continue;
        }
        info_dirty |= was_paused;
        if settings_dirty || view_dirty {
            let radius = settings.block_radius();
            let resident = |(x, z)| session.core.is_resident((x, 0, z));
            let whole = searching && !seen_geometry;
            nearest = planner::plan(&view, planned_focus, radius, whole, resident);
            admission.retarget(&nearest, settings_dirty, resident);
            planned_focus = view.focus;
            session.heights.write().set_bounds(view.focus, radius);
            reconcile_due = true;
            settings_dirty = false;
            view_dirty = false;
        }
        if reconcile_due {
            admission.cursor = 0;
            let victims = admission.trim(&session, &nearest, budget);
            if !victims.is_empty() {
                session.core.release(&victims);
                session.heights.write().remove(&victims);
                let mut update = session.terrain.remove(&victims);
                upload(state, None, &victims, &mut update, &check)?;
                info_dirty = true;
            }
            reconcile_due = resident_bytes(&session) > budget && admission.order.len() > 1;
            if reconcile_due {
                continue;
            }
        }
        if admission.cursor == 0 || (session.core.pending() == 0 && !admission.complete()) {
            admission.request_next(&mut session.core, &nearest);
        }

        let deadline = Instant::now() + STEP_BUDGET;
        while session.core.pending() > 0 {
            if cancel.load(Ordering::Relaxed) {
                return Ok(());
            }
            match session.core.step(&check) {
                Ok(RegionStep::Batch(mut batch)) => {
                    let coord = batch
                        .chunk_coord
                        .expect("region batches have a grid coordinate");
                    admission.loaded(coord);
                    // Terrain batching consumes the packed vertices. Decode outside
                    // the shared lock and publish only after the upload succeeds.
                    let surface = surface::Tile::extract(coord, &batch);
                    let mut update = session.terrain.insert(coord, &mut batch);
                    if let Some(surface) = &surface {
                        update.ground = surface.ground();
                    }
                    upload(state, Some(&batch), &[], &mut update, &check)?;
                    if let Some(surface) = surface {
                        session.heights.write().insert(coord, surface);
                    }
                    seen_geometry = true;
                    info_dirty = true;
                }
                Ok(RegionStep::Empty(coord)) => {
                    admission.loaded(coord);
                    info_dirty = true;
                }
                Ok(RegionStep::Idle) => break,
                Err(error) => {
                    if cancel.load(Ordering::Relaxed) {
                        return Ok(());
                    }
                    return Err(error);
                }
            }
            if resident_bytes(&session) > budget
                && (admission.limit > 1 || admission.order.len() > 1)
            {
                reconcile_due = true;
                break;
            }
            if Instant::now() >= deadline {
                break;
            }
        }
        for message in warnings.merge(session.core.take_warnings()) {
            emit(state, Event::Warning { message });
        }
        let complete = !reconcile_due && session.core.pending() == 0 && admission.complete();
        if complete && seen_geometry && !settled {
            settled = true;
            info_dirty = true;
        }
        if info_dirty && maybe_info(state, &session, &mut last_info, seen_geometry, settled) {
            info_dirty = false;
        }
        if complete && !seen_geometry {
            if searching {
                return Err(t!("preview.world.no_visible_chunks").into());
            }
            // Terrain may lie just outside an empty view.
            searching = true;
            view_dirty = true;
            reconcile_due = true;
        }
    }
}

fn apply_command(
    command: Command,
    view: &mut View,
    settings: &mut WorldSettings,
    view_dirty: &mut bool,
    settings_dirty: &mut bool,
    paused: &mut bool,
) -> bool {
    match command {
        Command::View(next) => {
            // Zoom, aspect and projection can change the frustum without
            // moving the focus or turning the camera.
            *view = next;
            *view_dirty = true;
            false
        }
        Command::Settings(next) => {
            let next = next.sanitized();
            if next.render_distance != settings.render_distance {
                *settings = next;
                *settings_dirty = true;
            }
            false
        }
        Command::Paused(next) => {
            *paused = next;
            false
        }
        Command::Stop => true,
    }
}

// Empty columns also occupy the session's coordinate index and mesh table.
const ENTRY_BYTES: usize = 256;

struct Resident<'a> {
    core: RegionSession<'a>,
    terrain: Terrain,
    heights: &'a RwLock<Heightfield>,
}

fn resident_bytes(session: &Resident<'_>) -> usize {
    session
        .terrain
        .resident_bytes(session.core.resident_bytes())
        .saturating_add(session.core.resident().len() * ENTRY_BYTES)
        .saturating_add(session.heights.read().bytes())
}

fn upload(
    state: &State,
    batch: Option<&MeshBatch>,
    removed: &[Coord],
    update: &mut terrain::TerrainUpdate,
    check: &impl Fn() -> Result<(), String>,
) -> Result<(), String> {
    let mut bytes: usize = update
        .patches
        .iter()
        .map(|patch| patch.instances.len())
        .sum();
    bytes += update.caps.instances.len();
    bytes += update
        .cuts
        .iter()
        .flat_map(|update| &update.parts)
        .map(|part| part.indices.len())
        .sum::<usize>();
    if let Some(batch) = batch {
        bytes += batch.geometry.len();
        bytes += batch.textures.iter().map(|t| t.pixels.len()).sum::<usize>();
    }
    let permit = state.upload.acquire(bytes, check)?;
    check()?;
    state
        .scene()?
        .lock()
        .update_terrain(batch, removed, update, permit)
        .map_err(|error| error.to_string())
}

/// Reports each problem once, and unreadable chunks as one running count.
#[derive(Default)]
struct Warnings {
    seen: HashSet<String>,
    chunks: usize,
}

impl Warnings {
    fn merge(&mut self, messages: Vec<String>) -> Vec<String> {
        let mut shown = Vec::new();
        let mut latest = None;
        for message in messages {
            // Core names the chunk first: `Chunk (3, -4) could not be read …`.
            let chunk = message
                .strip_prefix("Chunk (")
                .and_then(|rest| rest.split_once(')'))
                .map(|(position, _)| position.to_owned());
            match chunk {
                Some(position) => {
                    if self.seen.insert(position) {
                        self.chunks += 1;
                        latest = Some(message);
                    }
                }
                None => {
                    if self.seen.insert(message.clone()) {
                        shown.push(message);
                    }
                }
            }
        }
        if let Some(message) = latest {
            shown.push(match self.chunks {
                1 => message,
                count => t!(
                    "preview.world.chunks_not_shown",
                    count = count,
                    message = message
                ),
            });
        }
        shown
    }
}

fn maybe_info(
    state: &State,
    session: &Resident<'_>,
    last: &mut Instant,
    seen_geometry: bool,
    settled: bool,
) -> bool {
    if last.elapsed() < INFO_INTERVAL {
        return false;
    }
    let info = session.terrain.info(session.core.info());
    if info.part_count == 0 && !seen_geometry {
        return false;
    }
    *last = Instant::now();
    let (min_layer, max_layer) = session.core.layer_range().unwrap_or(state.layout.layers);
    emit(
        state,
        Event::Info {
            info,
            min_layer,
            max_layer,
            resident_bytes: resident_bytes(session),
            bounded: session.core.bounds().is_some(),
            settled,
        },
    );
    true
}

#[derive(Default)]
struct Admission {
    limit: usize,
    capacity: Option<usize>,
    cursor: usize,
    requests: Vec<Coord>,
    order: Vec<Column>,
}

impl Admission {
    fn retarget(
        &mut self,
        nearest: &[Column],
        settings_changed: bool,
        resident: impl Fn(Column) -> bool,
    ) {
        // A slight turn must not retry the first column that didn't fit.
        // Reconsider the budget when new terrain displaces the admitted set.
        if settings_changed
            || self
                .capacity
                .is_some_and(|cap| nearest.iter().take(cap).any(|&column| !resident(column)))
        {
            self.capacity = None;
        }
        self.limit = self.capacity.unwrap_or(nearest.len()).min(nearest.len());
    }

    fn loaded(&mut self, (x, _, z): Coord) {
        self.order.push((x, z));
    }

    fn trim(&mut self, session: &Resident<'_>, nearest: &[Column], budget: usize) -> Vec<Coord> {
        let excess = resident_bytes(session).saturating_sub(budget);
        if excess == 0 {
            return Vec::new();
        }
        let heights = session.heights.read();
        self.evict(nearest, excess, |coord| {
            session.core.is_resident(coord).then(|| {
                session
                    .terrain
                    .geometry_bytes(coord, session.core.geometry_bytes(coord))
                    + heights.tile_bytes(coord)
                    + ENTRY_BYTES
            })
        })
    }

    fn evict(
        &mut self,
        nearest: &[Column],
        mut excess: usize,
        size: impl Fn(Coord) -> Option<usize>,
    ) -> Vec<Coord> {
        let admitted = &nearest[..self.limit];
        let wanted: HashSet<_> = admitted.iter().copied().collect();
        let mut releases = Vec::new();
        let mut drop_column = |(x, z): Column| {
            let coord = (x, 0, z);
            if let Some(bytes) = size(coord) {
                excess = excess.saturating_sub(bytes);
                releases.push(coord);
            }
            excess == 0
        };
        let mut removed = HashSet::new();
        let mut enough = false;
        for &column in &self.order {
            if !wanted.contains(&column) {
                removed.insert(column);
                if drop_column(column) {
                    enough = true;
                    break;
                }
            }
        }
        // Only reduce the visible radius after exhausting the off-view cache.
        while !enough && self.limit > 1 {
            self.limit -= 1;
            self.capacity = Some(self.limit);
            let column = nearest[self.limit];
            removed.insert(column);
            enough = drop_column(column);
        }
        self.order.retain(|column| !removed.contains(column));
        releases
    }

    fn complete(&self) -> bool {
        self.cursor == self.limit
    }

    fn request_next(&mut self, session: &mut RegionSession<'_>, nearest: &[Column]) {
        if let Some(window) =
            self.next_window(nearest, session.pending(), |c| session.is_resident(c))
        {
            session.set_requests(window);
        }
    }

    fn next_window(
        &mut self,
        nearest: &[Column],
        pending: usize,
        resident: impl Fn(Coord) -> bool,
    ) -> Option<&[Coord]> {
        const WINDOW: usize = 16;
        // Core pops requests from the front. Leave the remaining window
        // intact while it still covers the next missing columns in the plan.
        let queued = &self.requests[self.requests.len() - pending..];
        let mut next = [(0, 0, 0); WINDOW];
        let mut count = 0;
        for &(x, z) in &nearest[self.cursor..self.limit] {
            self.cursor += 1;
            let coord = (x, 0, z);
            if !resident(coord) {
                next[count] = coord;
                count += 1;
                if count == pending
                    && queued[0] == next[0]
                    && queued[1..].iter().all(|c| next[1..count].contains(c))
                {
                    return None;
                }
                if count == WINDOW {
                    break;
                }
            }
        }
        if count == 0 && pending == 0 {
            return None;
        }
        self.requests.clear();
        self.requests.extend_from_slice(&next[..count]);
        Some(&self.requests)
    }
}

pub(crate) fn focus_column([x, _, z]: [impl Into<f64>; 3]) -> Column {
    let size = f64::from(WIDTH);
    (
        (x.into() / size).floor() as i32,
        (z.into() / size).floor() as i32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "litematica-preview-world-{name}-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&directory).unwrap();
        directory
    }

    fn region_file(directory: &Path, name: &str) -> PathBuf {
        fs::create_dir_all(directory).unwrap();
        let path = directory.join(name);
        fs::write(&path, []).unwrap();
        path
    }

    fn layout(path: &Path) -> Option<Layout> {
        detect(&Source::File(path.into())).unwrap()
    }

    fn files(layout: &Layout) -> Vec<&PathBuf> {
        layout
            .regions
            .iter()
            .filter_map(|region| match region {
                RegionSource::File(path) => Some(path),
                RegionSource::Memory { .. } => None,
            })
            .collect()
    }

    #[test]
    fn unreadable_chunks_share_one_running_count() {
        let chunk = |x| format!("Chunk ({x}, 0) could not be read and is empty: bad data");
        let mut warnings = Warnings::default();
        assert_eq!(warnings.merge(vec![chunk(1)]), [chunk(1)]);
        assert!(warnings.merge(vec![chunk(1)]).is_empty(), "read again");
        assert_eq!(
            warnings.merge(vec![chunk(2), "Region file lost.".into(), chunk(3)]),
            [
                "Region file lost.".to_owned(),
                format!("3 chunks could not be shown. Latest: {}", chunk(3)),
            ]
        );
        assert!(warnings.merge(vec!["Region file lost.".into()]).is_empty());
    }

    #[test]
    fn detects_and_sorts_region_files() {
        let root = temp_dir("sorted");
        let region = root.join("region");
        let first = region_file(&region, "r.0.0.mca");
        let second = region_file(&region, "r.1.0.mca");
        let layout = layout(&second).expect("two region files make a layout");
        assert_eq!(files(&layout), [&first, &second]);
        assert_eq!(layout.focus, [768.0, 64.0, 256.0]);
        assert_eq!(layout.world, World::Folder(region));
        let sibling = self::layout(&first).expect("the sibling opens too");
        assert_eq!(sibling.focus, [256.0, 64.0, 256.0]);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_single_region_file_is_not_a_layout() {
        let root = temp_dir("single");
        let region = root.join("region");
        let only = region_file(&region, "r.0.0.mca");
        assert!(layout(&only).is_none());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn single_region_demos_stream_their_own_terrain() {
        use litematica_shaderpack::source::World as ShaderWorld;

        let [nether, end] = [ShaderWorld::Nether, ShaderWorld::End].map(|dimension| {
            let source = Source::Woodlands(dimension, (0, 0));
            let mut layout = detect(&source).unwrap().expect("built-in world");
            assert_eq!(layout.world, World::Woodlands(dimension));
            assert_eq!(layout.layers, (0, 255));
            assert_eq!(layout.focus, region_focus((0, 0)));
            let Some(RegionSource::Memory { region, bytes }) = layout.regions.pop() else {
                panic!("missing {dimension:?} terrain");
            };
            assert!(layout.regions.is_empty());
            assert_eq!(region, (0, 0));
            assert!(bytes[..] == *source.read(|| Ok(())).unwrap());
            bytes
        });
        assert!(nether != end);
    }

    #[test]
    fn rewriting_a_region_in_place_changes_the_world_version() {
        let root = temp_dir("version");
        let region = root.join("region");
        let first = region_file(&region, "r.0.0.mca");
        region_file(&region, "r.1.0.mca");
        let world = World::Folder(region.clone());
        let before = world.version().unwrap();
        fs::write(region.join("notes.txt"), b"unrelated").unwrap();
        assert!(world.version().unwrap() == before);
        fs::write(&first, b"saved").unwrap();
        assert!(world.version().unwrap() != before);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_non_region_parent_is_not_a_layout() {
        let root = temp_dir("parent");
        let directory = root.join("schematics");
        let first = region_file(&directory, "r.0.0.mca");
        region_file(&directory, "r.1.0.mca");
        assert!(layout(&first).is_none());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn eviction_is_fifo_outside_the_view_then_farthest_first_inside() {
        let mut admission = Admission {
            limit: 2,
            ..Admission::default()
        };
        let nearest = [(0, 0), (1, 0)];
        for x in [0, 4, 3, 1] {
            admission.loaded((x, 0, 0));
        }
        let size = |_| Some(20);
        assert_eq!(admission.evict(&nearest, 1, size), [(4, 0, 0)]);
        assert_eq!(admission.order, [(0, 0), (3, 0), (1, 0)]);
        let released = admission.evict(&nearest, 21, size);
        assert_eq!(released, [(3, 0, 0), (1, 0, 0)]);
        assert_eq!(admission.order, [(0, 0)]);
        assert_eq!(admission.limit, 1);
    }

    #[test]
    fn a_column_larger_than_the_budget_stays_visible() {
        let nearest = [(0, 0), (1, 0)];
        let mut admission = Admission::default();
        admission.retarget(&nearest, false, |_| false);
        admission.loaded((0, 0, 0));
        admission.loaded((1, 0, 0));
        let budget = 64 << 20;
        let column_bytes = 72 << 20;
        let excess = 2 * column_bytes - budget;
        let released = admission.evict(&nearest, excess, |_| Some(column_bytes));
        assert_eq!(released, [(1, 0, 0)]);
        assert_eq!(admission.order, [(0, 0)]);
        assert_eq!(admission.limit, 1);
    }

    #[test]
    fn a_small_turn_does_not_reload_the_column_that_exceeded_the_budget() {
        let mut admission = Admission::default();
        let nearest = [(0, 0), (1, 0), (2, 0)];
        admission.retarget(&nearest, false, |_| false);
        for x in 0..3 {
            admission.loaded((x, 0, 0));
        }
        assert_eq!(admission.evict(&nearest, 1, |_| Some(20)), [(2, 0, 0)]);
        admission.retarget(&nearest, false, |(x, _)| x < 2);
        assert!(
            admission
                .next_window(&nearest, 0, |(x, _, _)| x < 2)
                .is_none()
        );
        let moved = [(2, 0), (1, 0), (0, 0)];
        admission.retarget(&moved, false, |(x, _)| x < 2);
        admission.cursor = 0;
        assert_eq!(
            admission.next_window(&moved, 0, |(x, _, _)| x < 2).unwrap(),
            [(2, 0, 0)]
        );
    }

    #[test]
    fn view_changes_keep_the_pending_window_unless_priorities_change() {
        let mut admission = Admission::default();
        let nearest = [(0, 0), (1, 0), (2, 0)];
        admission.retarget(&nearest, false, |_| false);
        admission.next_window(&nearest, 0, |_| false).unwrap();
        admission.cursor = 0;
        let extended = [(0, 0), (1, 0), (2, 0), (3, 0)];
        admission.retarget(&extended, false, |_| false);
        assert!(admission.next_window(&extended, 2, |c| c.0 == 0).is_none());
        assert_eq!(
            admission.next_window(&extended, 0, |_| false).unwrap(),
            [(3, 0, 0)]
        );
        admission.cursor = 0;
        let turned = [(0, 0), (-1, 0)];
        admission.retarget(&turned, false, |_| false);
        assert_eq!(
            admission.next_window(&turned, 1, |c| c.0 == 0).unwrap(),
            [(-1, 0, 0)]
        );
    }

    #[test]
    fn uppercase_names_detect() {
        let root = temp_dir("uppercase");
        let region = root.join("REGION");
        let first = region_file(&region, "R.0.0.MCA");
        region_file(&region, "r.1.0.mca");
        let layout = layout(&first).expect("case-insensitive region files detect");
        assert_eq!(files(&layout).len(), 2);
        let _ = fs::remove_dir_all(root);
    }
}
