use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use futures_channel::oneshot;
use litematica_preview_core::PreviewInfo;
use litematica_shaderpack::source::World;
use rune::Tx;
use wasm_bindgen_futures::spawn_local;

use super::{App, LocalFile, update};
use crate::preferences::{Preferences, WorldSettings};
use crate::region::{Dimension, REGION_BLOCKS, region_focus};
use crate::render::camera::Camera;
use crate::web::collection::{Collection, Item, compare_paths};
use crate::web::io::{self, Entry};
use crate::web::worker::WorldRequest;

pub(crate) fn open_collection(entries: Vec<Entry>, incomplete: bool) {
    let take = io::stash_collection(entries);
    update(move |s| {
        let Some(mut entries) = take().filter(|entries| !entries.is_empty()) else {
            return;
        };
        // Directory readers return filesystem order. Keep drop order between roots.
        entries.sort_by(|a, b| {
            a.root
                .cmp(&b.root)
                .then_with(|| compare_paths(&a.path, &b.path))
        });
        s.close_modal();
        let list = Collection::new(
            entries
                .iter()
                .map(|entry| (entry.root, Path::new(&entry.path))),
        );
        let enabled = s.preferences.world.enabled;
        let index = list.anchor(0, enabled);
        let item = list.item(index, enabled);
        let catalog = Rc::new(Catalog {
            entries,
            list,
            cameras: RefCell::default(),
        });
        s.navigate(Selection {
            catalog,
            index,
            item,
        });
        s.navigation.incomplete = incomplete;
    });
}

struct Catalog {
    entries: Vec<Entry>,
    list: Collection,
    cameras: RefCell<HashMap<Item, (usize, Camera)>>,
}

#[derive(Clone)]
pub(super) struct Selection {
    catalog: Rc<Catalog>,
    index: usize,
    item: Item,
}

impl Selection {
    fn same_item(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.catalog, &other.catalog)
            && self.item == other.item
            && self.index == other.index
    }

    fn row(&self, row: usize, enabled: bool) -> Self {
        let list = &self.catalog.list;
        let index = if list.position(self.index, enabled) == row {
            self.index
        } else {
            let anchor = list.anchor(row, enabled);
            let item = list.item(anchor, enabled);
            self.catalog
                .cameras
                .borrow()
                .get(&item)
                .map_or(anchor, |(index, _)| *index)
        };
        Self {
            catalog: self.catalog.clone(),
            index,
            item: list.item(index, enabled),
        }
    }

    fn saved_camera(&self) -> Option<std::cell::Ref<'_, Camera>> {
        std::cell::Ref::filter_map(self.catalog.cameras.borrow(), |cameras| {
            let (index, camera) = cameras.get(&self.item)?;
            (*index == self.index).then_some(camera)
        })
        .ok()
    }

    fn path(&self) -> &Path {
        Path::new(&self.catalog.entries[self.index].path)
    }

    fn dimension(&self) -> Option<Dimension<'_>> {
        if !matches!(self.item, Item::World(_)) {
            return None;
        }
        Dimension::from_regions(self.path().parent()?)
    }

    fn title(&self) -> String {
        self.dimension().map_or_else(
            || {
                self.path()
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            },
            |d| d.title(),
        )
    }

    fn description(&self) -> String {
        match self.item {
            Item::World(id) => {
                let count = self.catalog.list.group(id).members.len();
                match self.dimension().and_then(|d| d.save.parent()) {
                    Some(parent) if !parent.as_os_str().is_empty() => {
                        t!(
                            "browser.regions",
                            location = parent.display(),
                            count = count
                        )
                    }
                    _ => t!("web.regions", count = count),
                }
            }
            Item::File(_) => self
                .path()
                .parent()
                .unwrap_or(Path::new(""))
                .display()
                .to_string(),
        }
    }

    async fn read(
        self,
        distance: u32,
        mut focus: Option<[f32; 3]>,
        mut cached: Vec<((i32, i32), web_sys::Blob)>,
    ) -> Result<LocalFile, String> {
        let mut file = match self.item {
            Item::File(index) => {
                LocalFile::new(self.title(), self.catalog.entries[index].read().await?)
            }
            Item::World(id) => {
                let members = &self.catalog.list.group(id).members;
                let &(_, coord) = members
                    .iter()
                    .find(|(index, _)| *index == self.index)
                    .unwrap();
                let anchor = &self.catalog.entries[self.index];
                if focus.is_none() && anchor.archived() {
                    let blob = anchor.read().await?;
                    focus = crate::web::mesh::world::archive_home(&blob, coord).await?;
                    cached.push((coord, blob));
                }
                let [cx, _, cz] = focus.unwrap_or_else(|| region_focus(coord));
                // Before the first location table is read, the home chunk may be anywhere in this region.
                let margin = if focus.is_none() {
                    REGION_BLOCKS
                } else {
                    REGION_BLOCKS / 2.0
                };
                let reach = ((distance + 1) * WorldSettings::COLUMN_BLOCKS) as f32 + margin;
                let mut nearby = Vec::new();
                for &(index, coord) in members {
                    let [x, _, z] = region_focus(coord);
                    let (dx, dz) = (x - cx, z - cz);
                    if dx.abs() <= reach && dz.abs() <= reach {
                        nearby.push((dx * dx + dz * dz, index, coord));
                    }
                }
                nearby.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
                nearby.truncate(crate::web::mesh::world::MAX_REGIONS);
                if anchor.archived() {
                    // Admit the closest regions first, then extract in one forward pass.
                    let mut budget = crate::formats::MAX_SCHEMATIC_BYTES as u64;
                    if let Some(&(_, index, _)) = nearby.first()
                        && self.catalog.entries[index].size() > budget
                    {
                        return Err(t!(
                            "web_io.file.too_large",
                            name = &self.catalog.entries[index].path,
                            limit = budget >> 20
                        ));
                    }
                    nearby.retain(|&(_, index, _)| {
                        let size = self.catalog.entries[index].size();
                        if size > budget {
                            return false;
                        }
                        budget -= size;
                        true
                    });
                    nearby.sort_unstable_by_key(|&(_, index, _)| self.catalog.entries[index].order);
                }
                let mut regions = Vec::with_capacity(nearby.len());
                for (_, index, coord) in nearby {
                    let entry = &self.catalog.entries[index];
                    let blob = if let Some((_, blob)) = cached.iter().find(|(key, _)| *key == coord)
                    {
                        blob.clone()
                    } else {
                        entry.read().await?
                    };
                    regions.push((coord, blob));
                }
                let Some((_, first)) = regions.first() else {
                    return Err(t!("web.no_geometry").into());
                };
                let mut file = LocalFile::new(self.title(), first.clone());
                file.world = Some(WorldRequest {
                    regions,
                    distance,
                    focus,
                });
                file
            }
        };
        file.source = Some(self);
        Ok(file)
    }
}

#[derive(Default)]
pub(crate) struct Navigation {
    target: Option<Selection>,
    read: Option<oneshot::Receiver<Result<LocalFile, String>>>,
    incomplete: bool,
    pub(crate) page: Option<usize>,
    pub(super) window: Option<([f32; 3], u32)>,
    next_read: f64,
    pub(super) restored: bool,
    pub(super) refresh: Option<LocalFile>,
}

impl Navigation {
    pub(crate) fn reading(&self) -> bool {
        self.read.is_some()
    }

    pub(crate) fn grouped(&self) -> bool {
        self.target
            .as_ref()
            .is_some_and(|s| matches!(s.catalog.list.item(s.index, true), Item::World(_)))
    }
}

impl App {
    pub(crate) fn position(&self) -> Option<(usize, usize)> {
        let current = self.navigation.target.as_ref()?;
        let list = &current.catalog.list;
        let enabled = self.preferences.world.enabled;
        let total = list.len(enabled);
        (total > 1).then(|| (list.position(current.index, enabled), total))
    }

    pub(crate) fn row_label(&self, row: usize) -> (String, String) {
        let selection = self
            .navigation
            .target
            .as_ref()
            .unwrap()
            .row(row, self.preferences.world.enabled);
        (selection.title(), selection.description())
    }

    pub(crate) fn select_row(&mut self, row: usize) {
        let Some(current) = &self.navigation.target else {
            return;
        };
        let enabled = self.preferences.world.enabled;
        if row < current.catalog.list.len(enabled) {
            self.navigate(current.row(row, enabled));
        }
    }

    pub(crate) fn step_file(&mut self, delta: isize) -> bool {
        let Some((row, total)) = self.position() else {
            return false;
        };
        self.select_row((row as isize + delta).rem_euclid(total as isize) as usize);
        true
    }

    pub(crate) fn cancel_open(&mut self) {
        io::cancel_open();
        if self.navigation.read.take().is_some() {
            self.navigation.page = None;
            self.collection_menu.close();
            self.navigation.incomplete = false;
            self.navigation.target = self.active.as_ref().and_then(|file| file.source.clone());
        }
    }

    fn navigate(&mut self, target: Selection) {
        self.dismiss();
        self.navigation.page = None;
        self.collection_menu.close();
        if self.pending.take().is_some() {
            self.loader.cancel();
            self.discard_build();
            self.loading = false;
            self.restoring_shader = false;
        }
        self.navigation.read = None;
        self.navigation.target = Some(target.clone());
        if self
            .active
            .as_ref()
            .and_then(|file| file.source.as_ref())
            .is_some_and(|s| s.same_item(&target))
        {
            self.upgrade();
            return;
        }
        let focus = target
            .saved_camera()
            .filter(|c| c.is_world())
            .map(|c| c.look_target());
        self.read_selection(target, focus, false);
    }

    fn read_selection(&mut self, selection: Selection, focus: Option<[f32; 3]>, refresh: bool) {
        let distance = self.preferences.world.render_distance;
        let cached = if refresh {
            self.active
                .as_ref()
                .and_then(|file| file.world.as_ref())
                .unwrap()
                .regions
                .clone()
        } else {
            Vec::new()
        };
        let (mut send, receive) = oneshot::channel();
        self.navigation.read = Some(receive);
        let wake = self.wake.clone().expect("viewer installed");
        spawn_local(async move {
            let mut read = std::pin::pin!(selection.read(distance, focus, cached));
            let result = std::future::poll_fn(|cx| {
                if send.poll_canceled(cx).is_ready() {
                    return std::task::Poll::Ready(None);
                }
                read.as_mut().poll(cx).map(Some)
            })
            .await;
            let Some(result) = result else { return };
            if send.send(result).is_ok() {
                wake();
            }
        });
    }

    pub(super) fn poll_navigation(&mut self, now: f64, tx: &mut Tx) -> bool {
        if let Some(read) = &mut self.navigation.read {
            let Ok(Some(result)) = read.try_recv() else {
                return false;
            };
            self.navigation.read = None;
            // A mixed drop also opens its packs, which clear earlier notices.
            let incomplete = std::mem::take(&mut self.navigation.incomplete);
            match result {
                Err(mut message) => {
                    if incomplete {
                        message.push('\n');
                        message.push_str(t!("web_io.file.incomplete"));
                    }
                    self.show_error(message, false);
                }
                Ok(file)
                    if self
                        .active
                        .as_ref()
                        .and_then(|f| f.source.as_ref())
                        .is_some_and(|s| s.same_item(file.source.as_ref().unwrap())) =>
                {
                    self.navigation.refresh = Some(file);
                    self.rebuild();
                }
                Ok(file) => {
                    self.open_model(file);
                    if incomplete {
                        self.show_error(t!("web_io.file.incomplete").into(), false);
                    }
                }
            }
            return true;
        }
        if self.loading || !self.camera.is_world() || self.shader_pending() {
            return false;
        }
        let Some(target) = &self.navigation.target else {
            return false;
        };
        if !self
            .active
            .as_ref()
            .and_then(|f| f.source.as_ref())
            .is_some_and(|s| s.same_item(target))
        {
            return false;
        }
        let focus = self.camera.look_target();
        let distance = self.preferences.world.render_distance;
        let Some((center, last)) = self.navigation.window else {
            return false;
        };
        if distance == last
            && (focus[0] - center[0])
                .abs()
                .max((focus[2] - center[2]).abs())
                < self.preferences.world.block_radius() * 0.4
        {
            return false;
        }
        if now < self.navigation.next_read {
            tx.wake_after(Duration::from_secs_f64(self.navigation.next_read - now));
            return false;
        }
        self.navigation.next_read = now + 0.25;
        self.navigation.window = Some((focus, distance));
        self.read_selection(target.clone(), Some(focus), true);
        true
    }

    pub(super) fn save_view(&self) {
        if let Some(source) = self.active.as_ref().and_then(|f| f.source.as_ref()) {
            source
                .catalog
                .cameras
                .borrow_mut()
                .insert(source.item, (source.index, self.camera.clone()));
        }
    }

    pub(super) fn frame_selection(&mut self, info: &PreviewInfo) {
        let file = self.pending.as_ref().unwrap();
        let saved = file
            .source
            .as_ref()
            .and_then(|s| s.saved_camera().map(|camera| camera.clone()));
        self.navigation.restored = saved.is_some();
        if let Some(camera) = saved {
            self.camera = camera;
        } else if file.world.is_some() {
            let center = std::array::from_fn(|i| (info.min[i] + info.max[i]) * 0.5);
            self.camera.set_world(
                center,
                self.preferences.world.block_radius(),
                self.preferences.world_orthographic,
            );
        } else {
            self.camera.set_model_bounds(info.min, info.max);
        }
        if file.world.is_some() {
            self.camera
                .set_world_radius(self.preferences.world.block_radius());
            self.camera
                .set_orthographic(self.preferences.world_orthographic);
        } else {
            self.camera
                .set_orthographic(self.preferences.schematic_orthographic);
        }
        self.camera.set_grid(self.grid);
        self.camera.set_fov(self.preferences.fov);
        self.camera.set_sensitivity(self.preferences.sensitivity);
    }

    pub(crate) fn is_world(&self) -> bool {
        self.camera.is_world()
    }

    pub(crate) fn dimension(&self) -> World {
        let file = if self.previous_view.is_some() {
            &self.pending
        } else {
            &self.active
        };
        file.as_ref()
            .and_then(|f| f.source.as_ref())
            .and_then(Selection::dimension)
            .map_or(self.packs.dimension, |d| d.name.shader_world())
    }

    pub(crate) fn world_sun(&self) -> Option<f32> {
        self.is_world()
            .then_some(self.preferences.world.sun_minute as f32)
    }

    pub(super) fn sun_minute(&self) -> f32 {
        self.world_sun()
            .unwrap_or(self.preferences.shader_time as f32)
    }

    pub(crate) fn refresh_lighting(&mut self) {
        let mut slot = self.gpu.borrow_mut();
        let Some(gpu) = slot.as_mut() else { return };
        let prefs = &self.preferences.world;
        let configure = |scene: &mut crate::render::context::LiveScene,
                         file: Option<&LocalFile>| {
            let world = file.is_some_and(|file| file.world.is_some());
            let sun = world.then_some(prefs.sun_minute as f32);
            scene.set_world_fog(world && prefs.fog);
            scene.set_world_sun(sun);
            scene.set_world_sky(sun, prefs.background);
            scene.set_column_transition(prefs.transition);
            scene.set_highlight_cut(world && prefs.highlight_cut);
        };
        if let Some(scene) = &mut gpu.displayed {
            configure(scene, self.active.as_ref());
            if let Some(shader) = &self.active_shader {
                scene.set_shader_pack(
                    Some(shader.pack.clone()),
                    self.dimension(),
                    self.sun_minute(),
                );
            }
        }
        if let Some(scene) = &mut gpu.building {
            configure(scene, self.pending.as_ref().or(self.active.as_ref()));
        }
    }

    pub(crate) fn pick(&self, pixel: [f32; 2]) -> Option<[f64; 3]> {
        let slot = self.gpu.borrow();
        let gpu = slot.as_ref()?;
        let scene = if self.previous_view.is_some() {
            &gpu.building
        } else {
            &gpu.displayed
        };
        scene.as_ref()?.pick_world(&self.camera, pixel)
    }

    pub(crate) fn edit_preferences(&mut self, done: bool, edit: impl FnOnce(&mut Preferences)) {
        if !done {
            edit(&mut self.preferences);
            return;
        }
        let world = self.is_world();
        let projection = |p: &Preferences| {
            if world {
                p.world_orthographic
            } else {
                p.schematic_orthographic
            }
        };
        let prefs = &mut self.preferences;
        let (orthographic, theme, language, grouped) = (
            projection(prefs),
            prefs.theme,
            prefs.language,
            prefs.world.enabled,
        );
        edit(prefs);
        let enabled = prefs.world.enabled;
        if orthographic != projection(prefs) {
            self.camera.set_orthographic(projection(prefs));
        }
        self.camera.set_fov(prefs.fov);
        self.camera.set_sensitivity(prefs.sensitivity);
        if world {
            self.camera.set_world_radius(prefs.world.block_radius());
        }
        if theme != prefs.theme {
            super::apply_theme(prefs.theme);
        }
        if language != prefs.language {
            let language = prefs.language;
            self.set_language(language);
        } else {
            self.save_preferences();
        }
        self.refresh_lighting();
        if grouped != enabled
            && let Some(target) = &self.navigation.target
        {
            self.navigation.page = None;
            self.collection_menu.close();
            let item = target.catalog.list.item(target.index, enabled);
            if item != target.item {
                self.navigate(Selection {
                    item,
                    ..target.clone()
                });
            }
        }
    }
}
