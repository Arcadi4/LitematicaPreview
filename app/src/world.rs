//! Minecraft dimension layout detection and the region streaming thread.

pub(crate) mod demo;
pub(crate) mod terrain;

use std::collections::HashSet;
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use litematica_preview_core::{
    MeshBatch, PackAtlas, PreviewInfo, PreviewOptions, RegionSession, RegionSessionOptions,
    RegionStep,
};
use parking_lot::Mutex;

use crate::browse_thumbnail::{FileVersion, file_version};
use crate::preferences::WorldSettings;
use crate::preview::{self, PackLayer};
use crate::render::context::LiveScene;
use crate::render::upload::UploadWindow;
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
    pub paths: Vec<PathBuf>,
    pub opened: usize,
    pub directory: PathBuf,
}

impl Layout {
    /// Centre of the opened region, used as the first streaming focus while
    /// the camera has no model to frame yet.
    pub(crate) fn opened_focus(&self) -> Option<[f32; 3]> {
        region_focus(self.paths.get(self.opened)?)
    }
}

pub(crate) fn region_focus(path: &Path) -> Option<[f32; 3]> {
    let (x, z) = region_coord(path)?;
    Some([x as f32 * 512.0 + 256.0, 64.0, z as f32 * 512.0 + 256.0])
}

pub(crate) fn region_path(path: &Path) -> bool {
    path.parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("region"))
        && region_coord(path).is_some()
}

/// Some only for `<world>/region/r.<x>.<z>.mca` (case-insensitive) with at
/// least one sibling `r.<x>.<z>.mca`. This is the "Minecraft dimension"
/// pattern; a loose .mca or a renamed file stays a single-file preview.
pub(crate) fn detect(path: &Path) -> Option<Layout> {
    if !region_path(path) {
        return None;
    }
    let directory = path.parent()?;
    let mut paths: Vec<PathBuf> = fs::read_dir(directory)
        .ok()?
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let path = entry.path();
            region_coord(&path)?;
            let kind = entry.file_type().ok()?;
            (kind.is_file() || (kind.is_symlink() && path.is_file())).then_some(path)
        })
        .collect();
    paths.sort_by_cached_key(|path| region_coord(path));
    if paths.len() < 2 {
        return None;
    }
    let opened = paths.iter().position(|entry| entry == path)?;
    Some(Layout {
        paths,
        opened,
        directory: directory.to_path_buf(),
    })
}

/// Identity of every region file in `directory`. Minecraft rewrites them in place, which
/// leaves the directory's own metadata unchanged.
pub(crate) fn source_version(directory: &Path) -> Result<FileVersion, String> {
    let inspect = |error| format!("Unable to inspect {}: {error}", directory.display());
    let mut version = FileVersion::default();
    for entry in fs::read_dir(directory).map_err(inspect)? {
        let path = entry.map_err(inspect)?.path();
        if region_coord(&path).is_some()
            && let Some(file) = file_version(&path).map_err(inspect)?
        {
            version = version.merge(file);
        }
    }
    Ok(version)
}

fn region_coord(path: &Path) -> Option<(i32, i32)> {
    let mut parts = path.file_name()?.to_str()?.split('.');
    if !parts.next()?.eq_ignore_ascii_case("r") {
        return None;
    }
    let x = parts.next()?.parse().ok()?;
    let z = parts.next()?.parse().ok()?;
    if !parts.next()?.eq_ignore_ascii_case("mca") || parts.next().is_some() {
        return None;
    }
    Some((x, z))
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

pub(crate) struct Streamer {
    pub(crate) load_id: u64,
    commands: Sender<Command>,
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
    pub focus: [f32; 3],
    pub forward: [f32; 3],
    pub atlas_side: u32,
    pub thread_count: Option<u8>,
    pub packs: preview::PackCache,
}

impl Streamer {
    pub(crate) fn start(start: Start<'_>) -> Result<Self, String> {
        let state = State {
            load_id: start.load_id,
            layout: start.layout,
            settings: start.settings.sanitized(),
            layers: start.layers.to_vec(),
            scene: Arc::downgrade(start.scene),
            upload: start.upload,
            dispatch: start.dispatch,
            focus: start.focus,
            forward: start.forward,
            atlas_side: start.atlas_side,
            thread_count: start.thread_count,
            packs: start.packs,
        };
        let (commands, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let join = thread::Builder::new()
            .name("region-stream".into())
            .spawn(move || worker(&state, &receiver, &flag))
            .map_err(|error| format!("Could not start region streaming: {error}"))?;
        Ok(Self {
            load_id: start.load_id,
            commands,
            cancel,
            join: Some(join),
        })
    }

    pub(crate) fn set_view(&self, focus: [f32; 3], forward: [f32; 3]) {
        let _ = self.commands.send(Command::View { focus, forward });
    }

    pub(crate) fn set_settings(&self, settings: WorldSettings) {
        let _ = self.commands.send(Command::Settings(settings));
    }

    pub(crate) fn set_paused(&self, paused: bool) {
        let _ = self.commands.send(Command::Paused(paused));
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
    View { focus: [f32; 3], forward: [f32; 3] },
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
    focus: [f32; 3],
    forward: [f32; 3],
    atlas_side: u32,
    thread_count: Option<u8>,
    packs: preview::PackCache,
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
    dispatch.update(move |s, _| s.stream_event(load_id, event));
}

fn stream(state: &State, commands: &Receiver<Command>, cancel: &AtomicBool) -> Result<(), String> {
    let check = || {
        if cancel.load(Ordering::Relaxed) {
            Err(CANCELLED.to_string())
        } else {
            Ok(())
        }
    };
    emit(
        state,
        Event::Source(source_version(&state.layout.directory)?),
    );
    // The resolved pack must outlive the session that borrows it.
    let pack = state.packs.resolve(&state.layers, &check)?;
    // Atlas packing has no cancellation hook; it is the only phase that cannot stop early.
    let atlas = PackAtlas::build(&pack, state.atlas_side.min(preview::MAX_ATLAS_SIDE))?;
    if state
        .layout
        .directory
        .parent()
        .is_some_and(|root| root.join("entities").is_dir())
    {
        emit(
            state,
            Event::Warning {
                message: "Entities stored in the dimension's entities directory are not previewed."
                    .into(),
            },
        );
    }
    let mut settings = state.settings.clone();
    let mut budget = budget_bytes(&settings);
    let options = RegionSessionOptions {
        preview: PreviewOptions {
            memory_limit_mb: None,
            chunk_size: Some(WIDTH as u16),
            thread_count: state.thread_count,
            speed_first: state.thread_count.is_some(),
        },
        limits: preview::stream_decode_limits(),
    };
    let core = RegionSession::open_columns(&state.layout.paths, &pack, atlas, options, &check)
        .map_err(|error| {
            format!(
                "Could not open the region files in {}: {error}",
                state.layout.directory.display()
            )
        })?;
    check()?;
    let mut session = Resident {
        core,
        terrain: Terrain::default(),
    };

    let mut focus = if state.focus.iter().all(|value| value.is_finite()) {
        state.focus
    } else {
        [0.0; 3]
    };
    let mut forward = state.forward;
    let mut wanted = desired(focus, forward, settings.block_radius());
    let mut admission = Admission::new(wanted.nearest.len());
    let (min, max) = initial_bounds(focus, settings.block_radius());
    state.scene()?.lock().prepare(min, max);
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
    budget = budget.saturating_add(atlas_bytes);

    let mut last_info = Instant::now()
        .checked_sub(INFO_INTERVAL)
        .unwrap_or_else(Instant::now);
    let mut warnings = Warnings::default();
    let mut seen_geometry = false;
    let mut settled = false;
    let mut settings_dirty = false;
    let mut reconcile_due = true;
    let mut info_dirty = false;
    let mut paused = false;
    let mut view_dirty = false;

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
                        &mut focus,
                        &mut forward,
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
                &mut focus,
                &mut forward,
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
        if settings_dirty {
            budget = budget_bytes(&settings).saturating_add(atlas_bytes);
        }
        if settings_dirty || view_dirty {
            wanted = desired(focus, forward, settings.block_radius());
            admission.limit = wanted.nearest.len();
            reconcile_due = true;
            settings_dirty = false;
            view_dirty = false;
        }
        if reconcile_due {
            admission.cursor = 0;
            session.core.set_requests(&[]);
            let victims = admission.trim(&session, &wanted.nearest, budget);
            if !victims.is_empty() {
                session.core.release(&victims);
                let mut update = session.terrain.remove(&victims);
                upload(state, None, &victims, &mut update, &check)?;
                info_dirty = true;
            }
            reconcile_due = resident_bytes(&session) > budget && admission.order.len() > 1;
            if reconcile_due {
                continue;
            }
        }
        if session.core.pending() == 0 && !admission.complete() {
            admission.request_next(&mut session.core, &wanted.nearest);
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
                    let mut update = session.terrain.insert(coord, &mut batch);
                    upload(state, Some(&batch), &[], &mut update, &check)?;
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
        if !settled && !reconcile_due && session.core.pending() == 0 && admission.complete() {
            settled = true;
            info_dirty = true;
        }
        if info_dirty && maybe_info(state, &session, &mut last_info, seen_geometry, settled) {
            info_dirty = false;
        }
        if !seen_geometry && session.core.pending() == 0 && admission.complete() {
            return Err("The region files contain no visible chunks around the camera.".into());
        }
    }
}

fn apply_command(
    command: Command,
    focus: &mut [f32; 3],
    forward: &mut [f32; 3],
    settings: &mut WorldSettings,
    view_dirty: &mut bool,
    settings_dirty: &mut bool,
    paused: &mut bool,
) -> bool {
    match command {
        Command::View {
            focus: next,
            forward: next_forward,
        } => {
            if next.iter().all(|value| value.is_finite()) {
                *view_dirty |= *focus != next;
                *focus = next;
            }
            if next_forward.iter().all(|value| value.is_finite()) {
                *view_dirty |= *forward != next_forward;
                *forward = next_forward;
            }
            false
        }
        Command::Settings(next) => {
            let next = next.sanitized();
            if next.render_distance != settings.render_distance
                || next.memory_mb != settings.memory_mb
            {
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
}

fn resident_bytes(session: &Resident<'_>) -> usize {
    session
        .terrain
        .resident_bytes(session.core.resident_bytes())
        .saturating_add(session.core.resident().len() * ENTRY_BYTES)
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
                count => format!("{count} chunks could not be shown. Latest: {message}"),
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
    let (min_layer, max_layer) = session.core.layer_range().unwrap_or(WORLD_LAYERS);
    emit(
        state,
        Event::Info {
            info,
            min_layer,
            max_layer,
            resident_bytes: resident_bytes(session),
            settled,
        },
    );
    true
}

struct Admission {
    limit: usize,
    cursor: usize,
    requests: Vec<Coord>,
    order: Vec<Column>,
}

impl Admission {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            cursor: 0,
            requests: Vec::new(),
            order: Vec::new(),
        }
    }

    fn loaded(&mut self, (x, _, z): Coord) {
        self.order.push((x, z));
    }

    fn trim(&mut self, session: &Resident<'_>, nearest: &[Column], budget: usize) -> Vec<Coord> {
        let excess = resident_bytes(session).saturating_sub(budget);
        if excess == 0 {
            return Vec::new();
        }
        self.evict(nearest, excess, |coord| {
            session.core.is_resident(coord).then(|| {
                session
                    .terrain
                    .geometry_bytes(coord, session.core.geometry_bytes(coord))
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
        const WINDOW: usize = 16;
        self.requests.clear();
        for &(x, z) in &nearest[self.cursor..self.limit] {
            self.cursor += 1;
            let coord = (x, 0, z);
            if !session.is_resident(coord) {
                self.requests.push(coord);
                if self.requests.len() == WINDOW {
                    break;
                }
            }
        }
        session.set_requests(&self.requests);
    }
}

struct Desired {
    nearest: Vec<Column>,
}

fn desired(focus: [f32; 3], forward: [f32; 3], radius: f32) -> Desired {
    let size = WIDTH as f32;
    let (bx, bz) = focus_column(focus);
    let limit = radius.max(size).powi(2);
    let radius = (radius / size).ceil().max(1.0) as i32;
    let heading = forward[0].hypot(forward[2]).max(0.001);
    let (fx, fz) = (forward[0] / heading, forward[2] / heading);
    let mut near = Vec::with_capacity((2 * radius + 1).pow(2) as usize);
    for dz in -radius..=radius {
        for dx in -radius..=radius {
            let coord = (bx + dx, bz + dz);
            let x = (coord.0 as f32 + 0.5) * size - focus[0];
            let z = (coord.1 as f32 + 0.5) * size - focus[2];
            // A column's edge can fall inside the fog even when its centre is outside.
            let edge_x = (x.abs() - 0.5 * size).max(0.0);
            let edge_z = (z.abs() - 0.5 * size).max(0.0);
            if edge_x * edge_x + edge_z * edge_z < limit {
                let squared = x * x + z * z;
                let ahead = x * fx + z * fz;
                let score = if dx == 0 && dz == 0 {
                    f32::NEG_INFINITY
                } else {
                    squared - 0.6 * ahead.max(0.0).powi(2)
                };
                near.push((coord, score));
            }
        }
    }
    near.sort_unstable_by(|(a, left), (b, right)| left.total_cmp(right).then_with(|| a.cmp(b)));
    Desired {
        nearest: near.into_iter().map(|(coord, _)| coord).collect(),
    }
}

pub(crate) fn focus_column(focus: [f32; 3]) -> Column {
    let size = WIDTH as f32;
    (
        (focus[0] / size).floor() as i32,
        (focus[2] / size).floor() as i32,
    )
}

pub(crate) fn initial_bounds([x, y, z]: [f32; 3], radius: f32) -> ([f32; 3], [f32; 3]) {
    (
        [x - radius, WORLD_LAYERS.0 as f32, z - radius],
        [x + radius, y + 64.0, z + radius],
    )
}

fn budget_bytes(settings: &WorldSettings) -> usize {
    let megabytes = settings.memory_mb.max(WorldSettings::MIN_MEMORY_MB);
    (megabytes as usize).saturating_mul(1024 * 1024)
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
        let layout = detect(&second).expect("two region files make a layout");
        assert_eq!(layout.paths, vec![first.clone(), second.clone()]);
        assert_eq!(layout.opened, 1);
        assert_eq!(layout.directory, region);
        assert_eq!(detect(&first).expect("the sibling opens too").opened, 0);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_single_region_file_is_not_a_layout() {
        let root = temp_dir("single");
        let region = root.join("region");
        let only = region_file(&region, "r.0.0.mca");
        assert!(detect(&only).is_none());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rewriting_a_region_in_place_changes_the_world_version() {
        let root = temp_dir("version");
        let region = root.join("region");
        let first = region_file(&region, "r.0.0.mca");
        region_file(&region, "r.1.0.mca");
        let before = source_version(&region).unwrap();
        fs::write(region.join("notes.txt"), b"unrelated").unwrap();
        assert!(source_version(&region).unwrap() == before);
        fs::write(&first, b"saved").unwrap();
        assert!(source_version(&region).unwrap() != before);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_non_region_parent_is_not_a_layout() {
        let root = temp_dir("parent");
        let directory = root.join("schematics");
        let first = region_file(&directory, "r.0.0.mca");
        region_file(&directory, "r.1.0.mca");
        assert!(detect(&first).is_none());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn eviction_is_fifo_outside_the_view_then_farthest_first_inside() {
        let mut admission = Admission::new(2);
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
    fn turning_in_place_reorders_pending_columns_without_changing_the_radius() {
        let focus = [-8.0, 64.0, 8.0];
        let radius = WorldSettings::default().block_radius();
        let east = desired(focus, [1.0, 0.0, 0.0], radius);
        let west = desired(focus, [-1.0, 0.0, 0.0], radius);
        assert_eq!(east.nearest[..2], [(-1, 0), (0, 0)]);
        assert_eq!(west.nearest[..2], [(-1, 0), (-2, 0)]);
        let columns = |d: Desired| d.nearest.into_iter().collect::<HashSet<_>>();
        let visible = columns(west);
        let edge = -1 - (radius / WIDTH as f32) as i32;
        assert!(visible.contains(&(edge, 0)));
        assert!(!visible.contains(&(edge - 1, 0)));
        assert_eq!(visible, columns(east));
    }

    #[test]
    fn render_circle_includes_partial_columns_at_diagonal_edges() {
        let wanted = desired([0.0; 3], [0.0, 0.0, 1.0], 32.0);
        assert!(wanted.nearest.contains(&(1, 1)));
        assert!(wanted.nearest.contains(&(-2, -2)));
        assert!(!wanted.nearest.contains(&(2, 0)));
    }

    #[test]
    fn render_distance_is_independent_of_altitude() {
        let focus = [8.0, 16.0, 8.0];
        let radius = 64.0;
        let desired = desired(focus, [0.0, 0.0, -1.0], radius);
        for y in [-1024.0, 64.0, 4096.0] {
            let other = super::desired([8.0, y, 8.0], [0.0, 0.0, -1.0], radius);
            assert_eq!(other.nearest, desired.nearest);
        }
        assert!(!desired.nearest.contains(&(0, -5)));
        assert!(!desired.nearest.contains(&(0, 5)));
        let ahead = desired.nearest.iter().position(|c| *c == (0, -4)).unwrap();
        let behind = desired.nearest.iter().position(|c| *c == (0, 4)).unwrap();
        assert!(
            ahead < behind,
            "forward chunks prefetch before their mirror"
        );
    }

    #[test]
    fn uppercase_names_detect() {
        let root = temp_dir("uppercase");
        let region = root.join("REGION");
        let first = region_file(&region, "R.0.0.MCA");
        region_file(&region, "r.1.0.mca");
        let layout = detect(&first).expect("case-insensitive region files detect");
        assert_eq!(layout.paths.len(), 2);
        assert_eq!(layout.opened, 0);
        let _ = fs::remove_dir_all(root);
    }
}
