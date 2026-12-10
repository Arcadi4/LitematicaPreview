//! Minecraft dimension layout detection and the region streaming thread.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use litematica_preview_core::{
    PackAtlas, PreviewInfo, PreviewOptions, RegionSession, RegionSessionOptions, RegionStep,
};
use parking_lot::Mutex;

use crate::preferences::WorldSettings;
use crate::preview::{self, PackLayer};
use crate::render::context::LiveScene;
use crate::render::upload::UploadWindow;

/// One mesh chunk coordinate in the session's chunk grid.
type Coord = (i32, i32, i32);

const STEP_BUDGET: Duration = Duration::from_millis(8);
const INFO_INTERVAL: Duration = Duration::from_millis(200);
/// World height when a session has not produced geometry yet.
const FALLBACK_LAYERS: (i32, i32) = (-64, 319);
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
        let (x, z) = region_coord(self.paths.get(self.opened)?)?;
        Some([x as f32 * 512.0 + 256.0, 64.0, z as f32 * 512.0 + 256.0])
    }
}

/// Some only for `<world>/region/r.<x>.<z>.mca` (case-insensitive) with at
/// least one sibling `r.<x>.<z>.mca`. This is the "Minecraft dimension"
/// pattern; a loose .mca or a renamed file stays a single-file preview.
pub(crate) fn detect(path: &Path) -> Option<Layout> {
    let directory = path.parent()?;
    if !directory
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("region"))
    {
        return None;
    }
    region_coord(path)?;
    let mut paths: Vec<PathBuf> = fs::read_dir(directory)
        .ok()?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|entry| region_coord(entry).is_some() && entry.is_file())
        .collect();
    paths.sort_by(|a, b| region_coord(a).cmp(&region_coord(b)).then_with(|| a.cmp(b)));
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
    Info {
        info: PreviewInfo,
        min_layer: i32,
        max_layer: i32,
        resident_bytes: usize,
    },
    Warning {
        message: String,
    },
    Failed {
        message: String,
    },
}

pub(crate) struct Streamer {
    commands: Sender<Command>,
    cancel: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

pub(crate) struct Start<'a> {
    pub load_id: u64,
    pub layout: Layout,
    pub settings: WorldSettings,
    pub layers: &'a [PackLayer],
    pub scene: Arc<Mutex<LiveScene>>,
    pub upload: Arc<UploadWindow>,
    pub dispatch: crate::app::Dispatch,
    pub focus: [f32; 3],
    pub forward: [f32; 3],
    pub chunk_size: u32,
    pub atlas_side: u32,
    pub thread_count: Option<u8>,
}

impl Streamer {
    pub(crate) fn start(start: Start<'_>) -> Result<Self, String> {
        let state = State {
            load_id: start.load_id,
            layout: start.layout,
            settings: start.settings.sanitized(),
            layers: start.layers.to_vec(),
            scene: start.scene,
            upload: start.upload,
            dispatch: start.dispatch,
            focus: start.focus,
            forward: start.forward,
            chunk_size: start.chunk_size,
            atlas_side: start.atlas_side,
            thread_count: start.thread_count,
        };
        let (commands, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let join = thread::Builder::new()
            .name("region-stream".into())
            .spawn(move || worker(&state, &receiver, &flag))
            .map_err(|error| format!("Could not start region streaming: {error}"))?;
        Ok(Self {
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
    Stop,
}

struct State {
    load_id: u64,
    layout: Layout,
    settings: WorldSettings,
    layers: Vec<PackLayer>,
    scene: Arc<Mutex<LiveScene>>,
    upload: Arc<UploadWindow>,
    dispatch: crate::app::Dispatch,
    focus: [f32; 3],
    forward: [f32; 3],
    chunk_size: u32,
    atlas_side: u32,
    thread_count: Option<u8>,
}

fn worker(state: &State, commands: &Receiver<Command>, cancel: &AtomicBool) {
    if let Err(message) = stream(state, commands, cancel)
        && !cancel.load(Ordering::Relaxed)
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
    // The pack cache and the pack resolved from it must outlive the session.
    let mut packs = preview::PackCache::new();
    let pack = packs.resolve(&state.layers, &check)?;
    // Atlas packing has no cancellation hook; it is the only phase that cannot stop early.
    let atlas = PackAtlas::build(pack, state.atlas_side.min(preview::MAX_ATLAS_SIDE))?;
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
            chunk_size: Some(state.chunk_size as u16),
            thread_count: state.thread_count,
            speed_first: state.thread_count.is_some(),
        },
        limits: preview::stream_decode_limits(),
    };
    let mut session = RegionSession::open(&state.layout.paths, pack, atlas, options, &check)
        .map_err(|error| {
            format!(
                "Could not open the region files in {}: {error}",
                state.layout.directory.display()
            )
        })?;
    check()?;

    let mut focus = if state.focus.iter().all(|value| value.is_finite()) {
        state.focus
    } else {
        [0.0; 3]
    };
    let mut forward = state.forward;
    let mut wanted = desired(focus, forward, settings.block_radius(), state.chunk_size);
    let mut last_base = focus_chunk(focus, state.chunk_size);
    let (min, max) = if wanted.nearest.is_empty() {
        focus_bounds(focus, state.chunk_size)
    } else {
        bounds_of(&wanted.nearest, state.chunk_size)
    };
    state.scene.lock().prepare(min, max);
    if let Some(texture) = session.take_atlas() {
        state
            .scene
            .lock()
            .upload_texture(&texture)
            .map_err(|error| error.to_string())?;
    }

    let mut admission = Admission::new();
    let mut last_info = Instant::now()
        .checked_sub(INFO_INTERVAL)
        .unwrap_or_else(Instant::now);
    let mut last_warning: Option<String> = None;
    let mut seen_geometry = false;
    let mut settings_dirty = false;
    let mut reconcile_due = true;
    let mut info_dirty = false;

    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        let mut stop = false;
        let mut view_dirty = false;
        let idle = session.pending() == 0
            && !reconcile_due
            && admission.exhausted(session.resident_bytes(), budget, wanted.nearest.len());
        if idle {
            let received = if info_dirty {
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
                    );
                }
                Err(Some(std::sync::mpsc::RecvTimeoutError::Timeout)) => {
                    if maybe_info(state, &session, &mut last_info, seen_geometry) {
                        info_dirty = false;
                    }
                    continue;
                }
                Err(_) => return Ok(()),
            }
        }
        while let Ok(command) = commands.try_recv() {
            stop |= apply_command(
                command,
                &mut focus,
                &mut forward,
                &mut settings,
                &mut view_dirty,
                &mut settings_dirty,
            );
        }
        if stop {
            return Ok(());
        }
        if settings_dirty {
            budget = budget_bytes(&settings);
        }
        if settings_dirty || view_dirty {
            let base = focus_chunk(focus, state.chunk_size);
            if settings_dirty || base != last_base {
                wanted = desired(focus, forward, settings.block_radius(), state.chunk_size);
                last_base = base;
                admission.clamp(wanted.nearest.len());
                reconcile_due = true;
            }
            settings_dirty = false;
        }
        let mut shrunk = false;
        if reconcile_due {
            let before = admission.limit;
            if reconcile(&mut session, &state.scene, &wanted, &mut admission, budget) {
                info_dirty = true;
            }
            shrunk = admission.limit < before;
            reconcile_due = session.resident_bytes() > budget && admission.limit > 1;
        }
        if !shrunk && admission.grow(session.resident_bytes(), budget, &wanted.nearest) {
            session.set_requests(admission.admitted(&wanted.nearest));
        }
        drain_warnings(state, &mut session, &mut last_warning);

        let deadline = Instant::now() + STEP_BUDGET;
        while session.pending() > 0 {
            if cancel.load(Ordering::Relaxed) {
                return Ok(());
            }
            match session.step(&check) {
                Ok(RegionStep::Batch(batch)) => {
                    seen_geometry = true;
                    info_dirty = true;
                    attach(state, &batch, &check)?;
                }
                Ok(RegionStep::Empty(_)) => {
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
            if session.resident_bytes() > budget {
                reconcile_due = true;
            }
            if Instant::now() >= deadline {
                break;
            }
        }
        drain_warnings(state, &mut session, &mut last_warning);
        if info_dirty && maybe_info(state, &session, &mut last_info, seen_geometry) {
            info_dirty = false;
        }
        if should_fail(
            seen_geometry,
            session.pending(),
            wanted.nearest.len(),
            admission.limit,
            session.resident_bytes(),
            budget,
        ) {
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
        Command::Stop => true,
    }
}

/// Initial loading fails only after every target the budget admits stayed
/// empty; geometry once seen makes an empty neighbourhood a valid state.
fn exhausted(limit: usize, resident_bytes: usize, budget: usize, targets: usize) -> bool {
    limit >= targets || resident_bytes >= budget / 4 * 3
}

fn should_fail(
    seen_geometry: bool,
    pending: usize,
    targets: usize,
    limit: usize,
    resident_bytes: usize,
    budget: usize,
) -> bool {
    !seen_geometry
        && pending == 0
        && targets > 0
        && exhausted(limit, resident_bytes, budget, targets)
}

fn attach(
    state: &State,
    batch: &litematica_preview_core::MeshBatch,
    check: &impl Fn() -> Result<(), String>,
) -> Result<(), String> {
    let bytes = batch
        .textures
        .iter()
        .fold(batch.geometry.len(), |size, texture| {
            size.saturating_add(texture.pixels.len())
        });
    let permit = state.upload.acquire(bytes, check)?;
    check()?;
    state
        .scene
        .lock()
        .attach(batch, permit)
        .map_err(|error| error.to_string())
}

fn drain_warnings(state: &State, session: &mut RegionSession<'_>, last: &mut Option<String>) {
    for message in session.take_warnings() {
        if last.as_deref() == Some(message.as_str()) {
            continue;
        }
        *last = Some(message.clone());
        emit(state, Event::Warning { message });
    }
}

fn maybe_info(
    state: &State,
    session: &RegionSession<'_>,
    last: &mut Instant,
    seen_geometry: bool,
) -> bool {
    if last.elapsed() < INFO_INTERVAL {
        return false;
    }
    if session.info().part_count == 0 && !seen_geometry {
        return false;
    }
    *last = Instant::now();
    let (min_layer, max_layer) = session.layer_range().unwrap_or(FALLBACK_LAYERS);
    emit(
        state,
        Event::Info {
            info: session.info(),
            min_layer,
            max_layer,
            resident_bytes: session.resident_bytes(),
        },
    );
    true
}

/// The nearest targets the memory budget admits, grown gradually while the
/// budget has room and shrunk one per over-budget pass.
struct Admission {
    limit: usize,
    /// The admitted set last applied, so targets that leave it are cancelled.
    applied: HashSet<Coord>,
}

impl Admission {
    fn new() -> Self {
        Self {
            limit: 1,
            applied: HashSet::new(),
        }
    }

    fn clamp(&mut self, targets: usize) {
        self.limit = self.limit.clamp(1, targets.max(1));
    }

    fn admitted<'a>(&self, nearest: &'a [Coord]) -> &'a [Coord] {
        &nearest[..self.limit.min(nearest.len())]
    }

    /// Cancel every queued target first, then drop resident targets in
    /// proportion to the overshoot so one pass returns to the budget.
    fn shrink(
        &mut self,
        resident_bytes: usize,
        budget: usize,
        nearest: &[Coord],
        resident: &HashSet<Coord>,
    ) {
        if resident_bytes <= budget {
            return;
        }
        let admitted = &nearest[..self.limit.min(nearest.len())];
        let resident_admitted = admitted
            .iter()
            .filter(|coord| resident.contains(*coord))
            .count()
            .max(1);
        let average = resident_bytes.div_ceil(resident.len().max(1)).max(1);
        let excess = resident_bytes - budget;
        let extra = excess.div_ceil(average).max(1);
        self.limit = resident_admitted.saturating_sub(extra).max(1);
    }

    fn exhausted(&self, resident_bytes: usize, budget: usize, targets: usize) -> bool {
        exhausted(self.limit, resident_bytes, budget, targets)
    }

    /// Grow in batches so filling a large admitted set does not rebuild the
    /// request queue once per target.
    fn grow(&mut self, resident_bytes: usize, budget: usize, nearest: &[Coord]) -> bool {
        if self.exhausted(resident_bytes, budget, nearest.len()) {
            return false;
        }
        let step = (self.limit / 2).max(1);
        self.limit = self.limit.saturating_add(step).min(nearest.len().max(1));
        true
    }
}

/// Applies the admitted set: releases evicted and dropped targets in one call,
/// then requests the admitted targets that are missing.
fn reconcile(
    session: &mut RegionSession<'_>,
    scene: &Mutex<LiveScene>,
    desired: &Desired,
    admission: &mut Admission,
    budget: usize,
) -> bool {
    admission.clamp(desired.nearest.len());
    let resident: HashSet<Coord> = session.resident().iter().copied().collect();
    admission.shrink(
        session.resident_bytes(),
        budget,
        &desired.nearest,
        &resident,
    );
    let next: HashSet<Coord> = admission
        .admitted(&desired.nearest)
        .iter()
        .copied()
        .collect();
    let mut releases: HashSet<Coord> = admission.applied.difference(&next).copied().collect();
    releases.extend(
        resident
            .iter()
            .copied()
            .filter(|coord| !next.contains(coord)),
    );
    admission.applied = next;
    let released = !releases.is_empty();
    if released {
        let releases: Vec<Coord> = releases.into_iter().collect();
        session.release(&releases);
        scene.lock().remove_batches(&releases);
    }
    session.set_requests(admission.admitted(&desired.nearest));
    released
}

struct Desired {
    nearest: Vec<Coord>,
}

fn desired(focus: [f32; 3], forward: [f32; 3], radius: f32, chunk_size: u32) -> Desired {
    if !focus.iter().all(|value| value.is_finite()) {
        return Desired {
            nearest: Vec::new(),
        };
    }
    let size = chunk_size.max(1) as f32;
    let base = focus_chunk(focus, chunk_size);
    let radius = ((radius / size).ceil().max(1.0)) as i32;
    let limit = (radius as f32 * size).powi(2);
    let mut near = Vec::new();
    for dy in -radius..=radius {
        for dz in -radius..=radius {
            for dx in -radius..=radius {
                let coord = (base[0] + dx, base[1] + dy, base[2] + dz);
                let offset = [
                    (coord.0 as f32 + 0.5) * size - focus[0],
                    (coord.1 as f32 + 0.5) * size - focus[1],
                    (coord.2 as f32 + 0.5) * size - focus[2],
                ];
                let squared = offset[0] * offset[0] + offset[1] * offset[1] + offset[2] * offset[2];
                if squared <= limit {
                    let ahead =
                        offset[0] * forward[0] + offset[1] * forward[1] + offset[2] * forward[2];
                    // The focus chunk stays first so a one-target budget never drops it.
                    let score = if dx == 0 && dy == 0 && dz == 0 {
                        f32::NEG_INFINITY
                    } else {
                        squared - ahead.max(0.0) * size * 2.0
                    };
                    near.push((coord, score));
                }
            }
        }
    }
    near.sort_by(|(a, left), (b, right)| {
        left.total_cmp(right)
            .then_with(|| (a.1, a.2, a.0).cmp(&(b.1, b.2, b.0)))
    });
    Desired {
        nearest: near.into_iter().map(|(coord, _)| coord).collect(),
    }
}

fn focus_chunk(focus: [f32; 3], chunk_size: u32) -> [i32; 3] {
    let size = chunk_size.max(1) as f32;
    std::array::from_fn(|axis| (focus[axis] / size).floor() as i32)
}

fn bounds_of(chunks: &[(i32, i32, i32)], chunk_size: u32) -> ([f32; 3], [f32; 3]) {
    let size = chunk_size.max(1) as f32;
    let mut min = [i32::MAX; 3];
    let mut max = [i32::MIN; 3];
    for coord in chunks {
        for (axis, value) in [coord.0, coord.1, coord.2].into_iter().enumerate() {
            min[axis] = min[axis].min(value);
            max[axis] = max[axis].max(value);
        }
    }
    if min[0] > max[0] {
        return ([0.0; 3], [size; 3]);
    }
    (
        [
            min[0] as f32 * size,
            min[1] as f32 * size,
            min[2] as f32 * size,
        ],
        [
            (max[0] as f32 + 1.0) * size,
            (max[1] as f32 + 1.0) * size,
            (max[2] as f32 + 1.0) * size,
        ],
    )
}

fn focus_bounds(focus: [f32; 3], chunk_size: u32) -> ([f32; 3], [f32; 3]) {
    let size = chunk_size.max(1) as f32;
    let base = std::array::from_fn(|axis| (focus[axis] / size).floor() * size);
    (base, [base[0] + size, base[1] + size, base[2] + size])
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
    fn a_non_region_parent_is_not_a_layout() {
        let root = temp_dir("parent");
        let directory = root.join("schematics");
        let first = region_file(&directory, "r.0.0.mca");
        region_file(&directory, "r.1.0.mca");
        assert!(detect(&first).is_none());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn the_streaming_sphere_spans_render_distance_columns() {
        let focus = [16.0, 16.0, 16.0];
        let radius = WorldSettings::default().block_radius();
        assert_eq!(radius, 8.0 * WorldSettings::COLUMN_BLOCKS as f32);
        let desired = desired(focus, [0.0, 0.0, -1.0], radius, 32);
        assert!(desired.nearest.contains(&(0, 0, -4)));
        assert!(desired.nearest.contains(&(0, 0, 4)));
        assert!(!desired.nearest.contains(&(0, 0, -5)));
        assert!(!desired.nearest.contains(&(0, 0, 5)));
        let ahead = desired
            .nearest
            .iter()
            .position(|coord| *coord == (0, 0, -4));
        let behind = desired.nearest.iter().position(|coord| *coord == (0, 0, 4));
        assert!(
            ahead < behind,
            "forward chunks prefetch before their mirror"
        );
    }

    #[test]
    fn admission_truncates_to_the_nearest_targets() {
        let nearest: Vec<Coord> = (0..6).map(|index| (index, 0, 0)).collect();
        let mut admission = Admission::new();
        admission.clamp(nearest.len());
        assert_eq!(admission.admitted(&nearest), &nearest[..1]);
        admission.limit = 3;
        assert_eq!(admission.admitted(&nearest), &nearest[..3]);
        admission.limit = 9;
        admission.clamp(nearest.len());
        assert_eq!(admission.admitted(&nearest), &nearest[..]);
        admission.clamp(0);
        assert!(admission.admitted(&[]).is_empty());
        assert_eq!(admission.limit, 1);
    }

    #[test]
    fn a_budget_holding_one_fewer_target_converges() {
        let nearest: Vec<Coord> = (0..5).map(|index| (index, 0, 0)).collect();
        let budget = nearest.len() - 1;
        let mut admission = Admission::new();
        admission.limit = nearest.len();
        let mut resident: HashSet<Coord> = nearest.iter().copied().collect();
        admission.shrink(resident.len(), budget, &nearest, &resident);
        let admitted = admission.admitted(&nearest).to_vec();
        resident.retain(|coord| admitted.contains(coord));
        assert!(resident.len() <= budget);
        assert_eq!(admission.limit, budget);
        assert!(
            !admission.grow(resident.len(), budget, &nearest),
            "a full budget never re-admits a dropped target"
        );
        assert!(
            admission
                .admitted(&nearest)
                .iter()
                .all(|coord| resident.contains(coord))
        );
    }

    #[test]
    fn a_budget_change_mid_stream_takes_effect() {
        let nearest: Vec<Coord> = (0..8).map(|index| (index, 0, 0)).collect();
        let resident: HashSet<Coord> = nearest[..6].iter().copied().collect();
        let mut admission = Admission::new();
        admission.limit = nearest.len();
        admission.shrink(8, 4, &nearest, &resident);
        assert_eq!(admission.limit, 4, "cancels the queue and drops residents");
        admission.limit = 6;
        admission.shrink(8, 8, &nearest, &resident);
        assert_eq!(admission.limit, 6, "at budget leaves the prefix alone");
        assert!(admission.grow(4, 8, &nearest));
        assert!(admission.limit > 6 && admission.admitted(&nearest).contains(&nearest[6]));
    }

    #[test]
    fn an_empty_neighbourhood_after_geometry_stays_alive() {
        assert!(
            !should_fail(true, 0, 8, 1, 0, 1024),
            "geometry once seen makes an empty neighbourhood valid"
        );
        assert!(
            should_fail(false, 0, 8, 8, 0, 1024),
            "initial loading fails once the admitted targets are exhausted"
        );
        assert!(
            !should_fail(false, 2, 8, 1, 0, 1024),
            "pending work is not a failed load"
        );
        assert!(
            !should_fail(false, 0, 8, 1, 0, 1024),
            "a target still outside the admitted set keeps loading alive"
        );
    }

    #[test]
    fn bounds_cover_every_requested_chunk() {
        let bounds = bounds_of(&[(0, 0, 0), (1, -1, 2)], 32);
        assert_eq!(bounds.0, [0.0, -32.0, 0.0]);
        assert_eq!(bounds.1, [64.0, 32.0, 96.0]);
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
