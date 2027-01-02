//! The Shader Packs page, and how the active pack reaches [`App::shader_pack`].

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use litematica_shaderpack::options::{OptionEntry, OptionKind, Options, ScreenItem, Values};
use litematica_shaderpack::pack::{self, Pack, Request};
use litematica_shaderpack::source::World;
use litematica_shaderpack::translate::Backend;
use litematica_shaderpack::types::PackError;
use rune::{Align, El, Tx, col, icon, row, text};
use rune_kit::{
    Button, ButtonVariant, Callout, Collapsible, ControlSize, Dialog, IconButton,
    IconButtonVariant, Kit, Menu, MenuItem, RadioItem, RadioSurface, Select, SelectOption,
    SelectState, Slider, Switch,
};
use uuid::Uuid;

use crate::app::{App, Page, Preview};
use crate::icons::Icon;
use crate::packs_ui::{self, PackKind, PackUi};
use crate::preferences::{MAX_SHADER_TIME, WorldSettings};
use crate::preferences_ui::{
    SLIDER_WIDTH, TIME_DRAG_STEP, TIME_KEY_STEP, group, note, setting, time_label, with_readout,
    world_time_description,
};
use crate::render::pack::shader_host;
use crate::shader_packs::{ShaderPack, ShaderPackLibrary, ShaderPackState};
use crate::viewer_ui::replace;

/// Seconds without another option change before the pack loads again.
const OPTION_DELAY: f64 = 0.4;
const PAGE: &str = "shader-packs";
const OPTIONS_HEADER: &str = "shader-options-header";

static DEFAULTS: Values = Values::new();

/// How the active pack is doing.
#[derive(Debug, Default)]
pub(crate) enum ShaderStatus {
    #[default]
    Off,
    /// [`App::shader_pack`] keeps the previous pack until this load ends.
    Loading,
    Ready {
        warnings: Vec<PackError>,
    },
    Failed(ShaderFailure),
}

/// Keep the diagnostic separate so the explanation follows language changes.
#[derive(Debug)]
pub(crate) enum ShaderFailure {
    Load(String),
    Draw(String),
}

impl ShaderStatus {
    fn ready(pack: &Pack) -> Self {
        Self::Ready {
            warnings: pack.errors.clone(),
        }
    }
}

/// What a pack was loaded with, besides its dimension.
struct Loaded {
    id: String,
    values: Values,
}

/// What the page and its loads keep between frames.
#[derive(Default)]
pub(crate) struct ShaderUi {
    pub(crate) packs: PackUi,
    /// Session-wide comparison with built-in lighting, independent of pack loads.
    pub(crate) paused: bool,
    /// ID of the installed ZIP awaiting confirmation.
    pub(crate) pending_removal: Option<String>,
    /// Sub-screens opened from the main one, innermost last.
    path: Vec<String>,
    warnings_open: bool,
    profiles: SelectState,
    /// The option whose values are listed.
    choosing: Option<String>,
    /// The option slider under the pointer and the index it shows.
    sliding: Option<(String, usize)>,
    /// Time before a drag, so returning to it (including Escape) does not queue a save.
    time_start: Option<u32>,
    /// Counts loads. A load of an older generation is cancelled and its result ignored.
    generation: Arc<AtomicU64>,
    /// When changed options load, on the clock of [`App::poll`].
    due: Option<f64>,
    /// The dimension of the newest load. `None` without an active pack.
    world: Option<World>,
    /// Describes [`App::shader_pack`].
    loaded: Option<Loaded>,
}

impl ShaderUi {
    fn supersede(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn is_current(&self, generation: u64) -> bool {
        self.generation.load(Ordering::Relaxed) == generation
    }
}

/// The library stores archives under their ID, which means nothing to the user.
fn describe(error: &PackError, id: &str) -> String {
    if error.origin == id {
        error.message.clone()
    } else {
        error.to_string()
    }
}

pub(crate) fn validate(name: &str, bytes: &[u8]) -> Result<(), String> {
    let id = format!("litematica-preview-{}", Uuid::new_v4());
    let path = std::env::temp_dir().join(format!("{id}.zip"));
    let result = std::fs::write(&path, bytes)
        .map_err(|error| error.to_string())
        .and_then(|()| {
            pack::inspect(&path, &shader_host())
                .map(drop)
                .map_err(|error| describe(&error, &id))
        });
    let _ = std::fs::remove_file(&path);
    result.map_err(|error| t!("shaders.unusable", name = name, error = error))
}

/// Values that equal the default are stored as absent.
fn stored<'a>(entry: &OptionEntry, value: &'a str) -> Option<&'a str> {
    (value != entry.default_value()).then_some(value)
}

impl App {
    fn active_shader_pack(&self) -> Option<&ShaderPack> {
        let id = self.shader_packs.active.as_ref()?;
        self.shader_packs.packs.iter().find(|pack| pack.id == *id)
    }

    fn shader_values(&self) -> &Values {
        self.shader_packs
            .active
            .as_ref()
            .and_then(|id| self.shader_packs.options.get(id))
            .unwrap_or(&DEFAULTS)
    }

    /// False when the library could not be changed, which the user is told.
    fn update_shader_library(
        &mut self,
        update: impl FnOnce(&ShaderPackLibrary) -> Result<ShaderPackState, String>,
    ) -> bool {
        match update(&self.shader_library) {
            Ok(state) => {
                self.shader_packs = state;
                true
            }
            Err(error) => {
                self.notice = Some(error);
                false
            }
        }
    }

    /// Imports and downloads only refresh the list. Lighting changes by explicit choice.
    pub(crate) fn refresh_shader_packs(&mut self) {
        self.update_shader_library(ShaderPackLibrary::state);
    }

    /// `None` returns to the built-in lighting.
    fn choose_shader_pack(&mut self, id: Option<&str>) {
        if self.shader_packs.active.as_deref() != id
            && self.update_shader_library(|library| library.set_active(id))
        {
            self.switch_shader_pack();
        }
        if id.is_some() && self.shader_packs.active.as_deref() == id {
            self.resume_preview_shader();
        }
    }

    fn confirm_shader_removal(&mut self, tx: &mut Tx) {
        let Some(id) = self.shader_ui.pending_removal.take() else {
            return;
        };
        let active = self.shader_packs.active.as_ref() == Some(&id);
        if self.update_shader_library(|library| library.remove(&id)) {
            if active {
                self.switch_shader_pack();
            }
            // The dialog's usual focus target was removed with the pack.
            tx.focus(
                choice_key(self.shader_packs.active.as_deref()),
                tx.by_keys(),
            );
        }
    }

    pub(crate) fn toggle_preview_shader(&mut self) {
        if self.shader_packs.active.is_none() {
            self.shader_ui.packs.picker.toggle();
        } else if self.pack_lights_view() {
            self.shader_ui.paused = true;
        } else {
            self.resume_preview_shader();
        }
    }

    fn resume_preview_shader(&mut self) {
        self.shader_ui.paused = false;
        if let Some(tab) = self.active_tab_mut() {
            tab.camera.set_orthographic(false);
        }
        if matches!(self.shader_status, ShaderStatus::Failed(_)) {
            self.apply_shader_pack();
        }
    }

    /// Whether a shader pack draws the active tab, which then shows nothing that only the
    /// built-in lighting draws.
    pub(crate) fn pack_lights_view(&self) -> bool {
        !self.shader_ui.paused
            && self
                .shader_pack
                .as_ref()
                .is_some_and(|pack| self.shader_ui.world == Some(pack.world))
            && !matches!(self.shader_status, ShaderStatus::Failed(_))
            && self
                .active_tab()
                .is_some_and(|tab| !tab.camera.is_orthographic())
    }

    /// The dimension of the active tab.
    pub(crate) fn shader_world(&self) -> World {
        self.active_tab().map_or(World::Overworld, |tab| {
            if tab.is_schematic() {
                tab.schematic_dimension
            } else {
                tab.source.shader_world()
            }
        })
    }

    /// Loads the active pack for the dimension of the active tab, unless the newest load is
    /// for it already.
    pub(crate) fn follow_dimension(&mut self) {
        let world = self.shader_world();
        if self.shader_ui.world.is_none_or(|newest| newest == world) {
            return;
        }
        // The pack on screen may still be right when the load for another dimension is not done.
        let shown = self.shader_pack.as_deref().filter(|pack| {
            pack.world == world
                && self.shader_options.is_some()
                && self.shader_ui.loaded.as_ref().is_some_and(|loaded| {
                    self.shader_packs.active.as_ref() == Some(&loaded.id)
                        && loaded.values == *self.shader_values()
                })
        });
        if let Some(pack) = shown {
            self.shader_status = ShaderStatus::ready(pack);
            self.shader_ui.supersede();
            self.shader_ui.due = None;
            self.shader_ui.world = Some(world);
        } else {
            self.apply_shader_pack();
        }
    }

    fn switch_shader_pack(&mut self) {
        self.shader_ui.paused = false;
        self.shader_options = None;
        self.shader_ui.path.clear();
        self.shader_ui.warnings_open = false;
        self.shader_ui.profiles.close();
        self.shader_ui.choosing = None;
        self.shader_ui.sliding = None;
        self.reset_confirming = false;
        self.apply_shader_pack();
    }

    /// Loads the active pack with its options and for the active tab's dimension in the
    /// background, in place of any load before it. Without an active pack the built-in
    /// lighting returns at once.
    pub(crate) fn apply_shader_pack(&mut self) {
        self.shader_ui.due = None;
        let generation = self.shader_ui.supersede();
        let Some(id) = self.active_shader_pack().map(|pack| pack.id.clone()) else {
            self.shader_options = None;
            self.shader_ui.world = None;
            self.shader_status = ShaderStatus::Off;
            self.show_shader_pack(None);
            return;
        };
        let world = self.shader_world();
        self.shader_ui.world = Some(world);
        self.shader_status = ShaderStatus::Loading;
        if self.shader_options.is_some() {
            self.load_shader_pack(generation, world);
            return;
        }
        let path = self.shader_library.path(&id);
        self.background(
            move || pack::inspect(&path, &shader_host()).map_err(|error| describe(&error, &id)),
            move |s, options, _| {
                if !s.shader_ui.is_current(generation) {
                    return;
                }
                match options {
                    Ok(options) => {
                        s.shader_options = Some(Arc::new(options));
                        s.load_shader_pack(generation, world);
                    }
                    Err(error) => s.finish_shader_load(generation, Err(error)),
                }
            },
        );
    }

    fn load_shader_pack(&mut self, generation: u64, world: World) {
        let Some(ShaderPack { id, name, .. }) = self.active_shader_pack().cloned() else {
            return;
        };
        let path = self.shader_library.path(&id);
        let values = self.shader_values().clone();
        let newest = Arc::clone(&self.shader_ui.generation);
        self.background(
            move || {
                let request = Request {
                    path: &path,
                    values: &values,
                    host: &shader_host(),
                    world,
                    backend: Backend::native(),
                };
                let superseded = || newest.load(Ordering::Relaxed) != generation;
                let mut pack =
                    pack::load(&request, &superseded).map_err(|error| describe(&error, &id))?;
                pack.name = name;
                Ok(pack)
            },
            move |s, result, _| s.finish_shader_load(generation, result),
        );
    }

    fn finish_shader_load(&mut self, generation: u64, result: Result<Pack, String>) {
        if !self.shader_ui.is_current(generation) {
            return;
        }
        match result {
            Ok(pack) => {
                self.shader_status = ShaderStatus::ready(&pack);
                self.show_shader_pack(Some(Arc::new(pack)));
            }
            Err(error) => self.shader_failed(ShaderFailure::Load(error)),
        }
    }

    /// Turns off a pack that compiled but could not draw. It stays selected.
    pub(crate) fn fail_shader_pack(&mut self, error: String) {
        if self.shader_pack.is_none() {
            return;
        }
        if matches!(self.shader_status, ShaderStatus::Loading) {
            // The old pack was still drawing. The replacement has not failed.
            self.show_shader_pack(None);
        } else {
            self.shader_failed(ShaderFailure::Draw(error));
        }
    }

    fn shader_failed(&mut self, error: ShaderFailure) {
        if self.page != Page::ShaderPacks
            && let Some(pack) = self.active_shader_pack()
        {
            self.notice = Some(t!("shaders.failure_notice", name = &pack.name));
        }
        self.shader_status = ShaderStatus::Failed(error);
        self.show_shader_pack(None);
    }

    /// Geometry carries the pack's IDs, so it is rebuilt unless the same pack still assigns
    /// the same ones.
    fn show_shader_pack(&mut self, pack: Option<Arc<Pack>>) {
        let loaded = match (&pack, &self.shader_packs.active) {
            (Some(_), Some(id)) => Some(Loaded {
                id: id.clone(),
                values: self.shader_values().clone(),
            }),
            _ => None,
        };
        let shown = self.shader_ui.loaded.as_ref();
        let same_geometry = shown.map(|shown| &shown.id) == loaded.as_ref().map(|new| &new.id)
            && match (&self.shader_pack, &pack) {
                (Some(old), Some(new)) => {
                    old.blocks == new.blocks
                        && old.items == new.items
                        && old.entities == new.entities
                }
                (old, new) => old.is_none() && new.is_none(),
            };
        self.shader_ui.loaded = loaded;
        self.shader_pack = pack;
        if !same_geometry {
            self.reload_previews();
        }
    }

    /// Loads changed options once they have settled.
    pub(crate) fn poll_shader_options(&mut self, now: f64, tx: &mut Tx) -> bool {
        let Some(due) = self.shader_ui.due else {
            return false;
        };
        if now < due {
            tx.wake_after(Duration::from_secs_f64(due - now));
            return false;
        }
        self.apply_shader_pack();
        true
    }

    fn shader_options_changed(&mut self, tx: &mut Tx) {
        self.shader_ui.supersede();
        self.shader_status = ShaderStatus::Loading;
        self.shader_ui.due = Some(tx.clock() + OPTION_DELAY);
        tx.wake_after(Duration::from_secs_f64(OPTION_DELAY));
    }

    fn set_shader_option(&mut self, name: &str, value: &str, tx: &mut Tx) {
        let (Some(options), Some(id)) = (
            self.shader_options.clone(),
            self.shader_packs.active.clone(),
        ) else {
            return;
        };
        let Some(entry) = options.entry(name) else {
            return;
        };
        if entry.value(self.shader_values()) != value
            && self.update_shader_library(|library| {
                library.set_option(&id, name, stored(entry, value))
            })
        {
            self.shader_options_changed(tx);
        }
    }

    /// Shows a value while its slider moves and keeps the one it is `done` on.
    fn slide_shader_option(&mut self, name: &str, index: usize, done: bool, tx: &mut Tx) {
        if !done {
            self.shader_ui.sliding = Some((name.to_owned(), index));
            return;
        }
        self.shader_ui.sliding = None;
        let Some(options) = self.shader_options.clone() else {
            return;
        };
        if let Some(entry) = options.entry(name)
            && let OptionKind::Value { allowed, .. } = &entry.kind
            && let Some(value) = allowed.get(index)
        {
            self.set_shader_option(name, value, tx);
        }
    }

    /// Options the profile does not name keep their values.
    fn apply_shader_profile(&mut self, name: &str, tx: &mut Tx) {
        let Some(options) = self.shader_options.clone() else {
            return;
        };
        let Some(profile) = options
            .profiles()
            .iter()
            .find(|profile| profile.name == name)
        else {
            return;
        };
        let mut values = self.shader_values().clone();
        for (name, value) in &profile.values {
            let Some(entry) = options.entry(name) else {
                continue;
            };
            if let Some(value) = stored(entry, value) {
                values.insert(name.clone(), value.to_owned());
            } else {
                values.remove(name);
            }
        }
        self.set_shader_values(values, tx);
    }

    fn set_shader_values(&mut self, values: Values, tx: &mut Tx) {
        let Some(id) = self.shader_packs.active.clone() else {
            return;
        };
        if values != *self.shader_values()
            && self.update_shader_library(|library| library.set_options(&id, values))
        {
            self.shader_options_changed(tx);
        }
    }
}

pub(crate) fn picker_items(s: &App, mut menu: Menu) -> Menu {
    menu = menu.item(
        MenuItem::new(t!("shaders.built_in"))
            .key("shader-picker-built-in")
            .radio(s.shader_packs.active.is_none())
            .on_select(|s: &mut App| s.choose_shader_pack(None)),
    );
    if s.shader_packs.packs.is_empty() {
        return menu.item(
            MenuItem::new(t!("shaders.none_installed"))
                .key("shader-picker-empty")
                .aria_disabled(true),
        );
    }
    for pack in &s.shader_packs.packs {
        let id = pack.id.clone();
        let active = s.shader_packs.active.as_ref() == Some(&id);
        let mut item = MenuItem::new(&pack.name)
            .key(format!("shader-picker-{id}"))
            .radio(active);
        if active {
            item = match s.shader_status {
                ShaderStatus::Loading => item.badge(t!("shaders.loading")).aria_disabled(true),
                ShaderStatus::Failed(_) => item
                    .badge(t!("shaders.failed"))
                    .help(t!("shaders.retry_help")),
                ShaderStatus::Ready { .. } if s.shader_ui.paused => {
                    item.badge(t!("shaders.paused"))
                }
                _ => item,
            };
        }
        menu = menu.item(item.on_select(move |s: &mut App| s.choose_shader_pack(Some(&id))));
    }
    menu
}

/// The profile menu and removal dialog go to `layers`.
pub(crate) fn view(s: &App, kit: &Kit, layers: &mut Vec<El>) -> El {
    let mut content = col()
        .w_full()
        .max_w(640.0)
        .gap(12.0)
        .child(packs_ui::intro(kit, t!("shaders.intro")))
        .child(packs_ui::toolbar(s, kit, PackKind::Shader, layers))
        .child(library(s, kit));
    if s.shader_packs.active.is_some() {
        content = content
            .children(problems(s, kit))
            .children(preview_lighting(s, kit))
            .child(time_of_day(s, kit))
            .children(options(s, kit, layers));
    }
    if let Some(id) = &s.shader_ui.pending_removal
        && let Some(pack) = s.shader_packs.packs.iter().find(|pack| &pack.id == id)
    {
        removal_dialog(s, kit, pack, layers);
    }
    packs_ui::page(s, kit, PAGE, content, |scroll| scroll)
}

fn library(s: &App, kit: &Kit) -> El {
    let mut list = col()
        .key("shader-pack-list")
        .role("radiogroup")
        .focus_group()
        .label(t!("shaders.pack"))
        .w_full()
        .gap(8.0)
        .child(choice(s, kit, None))
        .children(
            s.shader_packs
                .packs
                .iter()
                .map(|pack| choice(s, kit, Some(pack))),
        );
    if s.shader_packs.packs.is_empty() {
        list = list.child(packs_ui::empty(
            kit,
            "no-shader-packs",
            t!("shaders.none_installed"),
        ));
    }
    list
}

fn choice_key(id: Option<&str>) -> String {
    format!("select-shader-{}", id.unwrap_or("built-in"))
}

fn remove_key(id: &str) -> String {
    format!("remove-shader-{id}")
}

/// `None` is the built-in lighting.
fn choice(s: &App, kit: &Kit, pack: Option<&ShaderPack>) -> El {
    let id = pack.map(|pack| pack.id.clone());
    let name = pack.map_or_else(|| t!("shaders.built_in"), |pack| pack.name.as_str());
    let active = s.shader_packs.active == id;
    let status = if active {
        match &s.shader_status {
            ShaderStatus::Loading => Some(packs_ui::busy(kit, t!("shaders.loading"))),
            ShaderStatus::Ready { .. } if s.shader_ui.paused => Some(
                text(t!("shaders.paused"))
                    .font(kit.ty.small_medium)
                    .color(kit.c.text_muted),
            ),
            ShaderStatus::Ready { .. } => Some(packs_ui::done(kit, t!("shaders.ready"))),
            ShaderStatus::Failed(_) => Some(
                text(t!("shaders.failed"))
                    .font(kit.ty.small_medium)
                    .color(kit.c.danger.fg)
                    .label(t!("shaders.failed_label", name = name)),
            ),
            ShaderStatus::Off => None,
        }
        .map(|status| status.key("shader-status").role("status"))
    } else {
        None
    };
    let remove = id.clone().map(|id| {
        let key = remove_key(&id);
        packs_ui::remove_button(name)
            .on_press(move |s: &mut App| s.shader_ui.pending_removal = Some(id.clone()))
            .build(kit)
            .key(key)
            .focus_group_item(false)
    });
    packs_ui::card(kit)
        .key(id.as_deref().unwrap_or("built-in-lighting"))
        .transition(replace())
        .child(
            RadioItem::new(name, active)
                .key(choice_key(id.as_deref()))
                .surface(RadioSurface::Layer1)
                .on_select(move |s: &mut App| s.choose_shader_pack(id.as_deref()))
                .build(kit)
                .grow(1.0)
                .min_w(0.0),
        )
        .children(status)
        .children(remove)
}

fn removal_dialog(s: &App, kit: &Kit, pack: &ShaderPack, layers: &mut Vec<El>) {
    let cancel = |s: &mut App| s.shader_ui.pending_removal = None;
    let path = s.shader_library.path(&pack.id).display().to_string();
    let archive = text(path.as_str())
        .key("shader-zip-path")
        .w_full()
        .font(kit.ty.small)
        .color(kit.c.text_base)
        .wrap_anywhere();
    let actions = row()
        .w_full()
        .gap(8.0)
        .child(
            Button::new(t!("shaders.copy_path"))
                .variant(ButtonVariant::GhostMuted)
                .on_press(move |_: &mut App, tx: &mut Tx| tx.copy(&path))
                .build(kit)
                .key("copy-shader-path")
                .label(t!("shaders.copy_path_label")),
        )
        .child(row().grow(1.0))
        .child(
            Button::new(t!("shaders.cancel"))
                .on_press(cancel)
                .build(kit)
                .key("cancel-remove-shader")
                .autofocus(),
        )
        .child(
            Button::new(t!("shaders.remove"))
                .variant(ButtonVariant::Danger)
                .on_press(App::confirm_shader_removal)
                .build(kit)
                .key("confirm-remove-shader"),
        );
    let description = if pack.project.is_some() {
        t!("shaders.remove_download")
    } else {
        t!("shaders.remove_copy")
    };
    Dialog::alert(
        "remove-shader",
        t!("shaders.remove_title", name = &pack.name),
    )
    .open(true)
    .description(description)
    .fit()
    .close_button(false)
    .focus_return(remove_key(&pack.id))
    .on_close(cancel)
    .body_padded(true)
    .body_scrollable(true)
    .child(archive)
    .footer(actions)
    .build(kit, layers);
}

fn problems(s: &App, kit: &Kit) -> Option<El> {
    match &s.shader_status {
        ShaderStatus::Ready { warnings } if !warnings.is_empty() => {
            let count = warnings.len();
            let title = if count == 1 {
                t!("shaders.warning", count = count)
            } else {
                t!("shaders.warnings", count = count)
            };
            let open = s.shader_ui.warnings_open;
            let mut list = Collapsible::new(title, open)
                .key("shader-warnings")
                .arrow_always()
                .on_toggle(|s: &mut App| {
                    s.shader_ui.warnings_open = !s.shader_ui.warnings_open;
                });
            if open {
                for warning in warnings {
                    list = list.child(
                        text(warning.to_string())
                            .w_full()
                            .pb(4.0)
                            .font(kit.ty.caption())
                            .color(kit.c.text_muted)
                            .wrap_anywhere(),
                    );
                }
            }
            Some(list.build(kit))
        }
        ShaderStatus::Failed(error) => {
            let name = &s.active_shader_pack()?.name;
            let description = match error {
                ShaderFailure::Load(error) => t!("shaders.load_error", error = error),
                ShaderFailure::Draw(error) => t!("shaders.draw_error", error = error),
            };
            Some(
                Callout::danger()
                    .role("alert")
                    .title(t!("shaders.failure_title", name = name))
                    .description(description.as_str())
                    .wrap_anywhere()
                    .trailing(
                        Button::new(t!("shaders.retry"))
                            .on_press(App::resume_preview_shader)
                            .build(kit)
                            .key("retry-shader")
                            .label(t!("shaders.retry_label", name = name)),
                    )
                    .build(kit)
                    .key("shader-problem"),
            )
        }
        ShaderStatus::Off | ShaderStatus::Loading | ShaderStatus::Ready { .. } => None,
    }
}

fn preview_lighting(s: &App, kit: &Kit) -> Option<El> {
    if matches!(s.shader_status, ShaderStatus::Failed(_)) {
        return None;
    }
    let orthographic = s
        .active_tab()
        .is_some_and(|tab| tab.camera.is_orthographic());
    let (description, action, key) = if s.shader_ui.paused {
        let description = if orthographic {
            t!("shaders.paused_orthographic")
        } else {
            t!("shaders.paused_lighting")
        };
        (description, t!("shaders.resume"), "resume-shader")
    } else if orthographic {
        (
            t!("shaders.needs_perspective"),
            t!("shaders.use_perspective"),
            "use-perspective",
        )
    } else {
        return None;
    };
    Some(
        Callout::info()
            .description(description)
            .trailing(
                Button::new(action)
                    .on_press(App::resume_preview_shader)
                    .build(kit)
                    .key(key),
            )
            .build(kit)
            .key("shader-projection"),
    )
}

#[derive(Clone, Copy)]
enum Clock {
    Shader,
    World,
}

impl Clock {
    fn minute(self, s: &App) -> u32 {
        match self {
            Self::Shader => s.preferences.shader_time,
            Self::World => s.preferences.world.sun_minute,
        }
    }

    fn change(self, s: &mut App, minute: u32, done: bool) {
        let previous = self.minute(s);
        if minute != previous {
            match self {
                Self::Shader => s.preferences.set_shader_time(minute),
                Self::World => s.preferences.world.sun_minute = minute,
            }
            s.request_frame();
        }
        if done {
            // Rune commits the exact starting value on cancellation, even off the drag grid.
            if s.shader_ui.time_start.take().unwrap_or(previous) != minute {
                s.save_preferences();
            }
        } else {
            s.shader_ui.time_start.get_or_insert(previous);
        }
    }

    fn slider(self, s: &App, kit: &Kit, preview_width: Option<f32>) -> El {
        let (first, last, description) = match self {
            Self::Shader => (0, MAX_SHADER_TIME, t!("shaders.time_description")),
            Self::World => (
                WorldSettings::MIN_SUN_MINUTE,
                WorldSettings::MAX_SUN_MINUTE,
                world_time_description(),
            ),
        };
        let minute = self.minute(s);
        let (key, width, size, time) = match preview_width {
            Some(width) => (
                "preview-time",
                width,
                ControlSize::Small,
                format!("{:02}:{:02}", minute / 60, minute % 60),
            ),
            None => (
                "shader-time",
                SLIDER_WIDTH,
                ControlSize::Regular,
                format!("{}:{:02}", minute / 60, minute % 60),
            ),
        };
        let slider = Slider::new(key, minute as f32)
            .range(first as f32..=last as f32)
            .step(TIME_DRAG_STEP as f32)
            .keyboard_step(TIME_KEY_STEP as f32)
            .label(time_label())
            .hide_label()
            .value_text(time.as_str())
            .width(width)
            .control_size(size)
            .on_change(move |s: &mut App, minute, done| self.change(s, minute as u32, done))
            .build(kit)
            .description(description);
        if preview_width.is_none() {
            return with_readout(kit, slider, &time);
        }
        // Switching between clocks must cancel a held drag rather than retarget it.
        row()
            .key(match self {
                Self::Shader => "shader-clock",
                Self::World => "world-clock",
            })
            .gap(6.0)
            .center_y()
            .child(slider)
            .child(
                text(time)
                    .key("readout")
                    .w(40.0)
                    .align(Align::End)
                    .font(kit.ty.small.features("'tnum' 1"))
                    .color(kit.c.text_base)
                    .a11y_hidden(),
            )
    }
}

pub(crate) fn preview_time(s: &App, kit: &Kit, width: f32) -> Option<El> {
    s.active_tab()?;
    if s.spectator
        || !matches!(s.preview, Preview::Ready(_))
        || s.shader_world() != World::Overworld
    {
        return None;
    }
    let clock = if s.world_sun().is_some() {
        Clock::World
    } else if s.pack_lights_view() {
        Clock::Shader
    } else {
        return None;
    };
    Some(clock.slider(s, kit, Some(width)))
}

fn time_of_day(s: &App, kit: &Kit) -> El {
    group(
        kit,
        "shader-time-group",
        None,
        vec![setting(
            kit,
            "shader-time",
            time_label(),
            Some(t!("shaders.time_description")),
            Clock::Shader.slider(s, kit, None),
        )],
        Some(note(kit, t!("shaders.world_time_note"))),
    )
}

/// A text of the pack's language file without Minecraft's formatting codes.
fn translation(options: &Options, key: &str) -> Option<String> {
    let text = if crate::i18n::is_chinese() {
        options.label_in("zh_cn", key)
    } else {
        options.label(key)
    };
    text.map(plain)
}

fn plain(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut characters = text.chars();
    while let Some(character) = characters.next() {
        if character == '§' {
            characters.next();
        } else {
            plain.push(character);
        }
    }
    plain
}

/// `kind` is `option`, `screen` or `profile`.
fn label(options: &Options, kind: &str, name: &str) -> String {
    translation(options, &format!("{kind}.{name}")).unwrap_or_else(|| name.to_owned())
}

fn value_label(options: &Options, name: &str, value: &str) -> String {
    let part = |kind| translation(options, &format!("{kind}.{name}")).unwrap_or_default();
    let text = translation(options, &format!("value.{name}.{value}"));
    let text = text.as_deref().unwrap_or(value);
    format!("{}{text}{}", part("prefix"), part("suffix"))
}

/// Where the open screen is, from the main one down. Every screen above it is a link.
fn breadcrumb(kit: &Kit, options: &Options, path: &[String]) -> El {
    const INSET: f32 = 6.0;
    let mut trail = row()
        .key("shader-options-path")
        .role("navigation")
        .label(t!("shaders.option_screens"))
        .grow(1.0)
        .min_w(0.0)
        .gap(2.0)
        .center_y();
    let names = std::iter::once("").chain(path.iter().map(String::as_str));
    for (depth, name) in names.enumerate() {
        let title = (!name.is_empty()).then(|| label(options, "screen", name));
        let title = title.as_deref().unwrap_or_else(|| t!("shaders.options"));
        if depth == path.len() {
            let current = text(title)
                .role("heading")
                .level(2)
                .font(kit.ty.ui_medium)
                .color(kit.c.text_base)
                .truncate()
                .min_w(0.0);
            return trail.child(if depth == 0 {
                current
            } else {
                current.ml(INSET)
            });
        }
        let link = row()
            .key(format!("shader-options-up-{depth}"))
            .px(INSET)
            .py(4.0)
            // The first link's text lines up with the heading of the main screen.
            .ml(if depth == 0 { -INSET } else { 0.0 })
            .min_w(0.0)
            .shrink()
            .radius(kit.radius.sm)
            .child(
                text(title)
                    .font(kit.ty.ui)
                    .color(kit.c.text_muted)
                    .truncate()
                    .min_w(0.0),
            );
        trail = trail
            .child(
                kit.interactive(link)
                    .role("link")
                    .focusable(true)
                    .focus_ring(2.0, 0.0, kit.c.border_focus)
                    .label(title)
                    .on_press(move |s: &mut App, tx: &mut Tx| {
                        let key = format!("setting-screen-{}", s.shader_ui.path[depth]);
                        s.shader_ui.path.truncate(depth);
                        tx.scroll_into_view_in(PAGE, &key);
                        tx.focus(key, tx.by_keys());
                        s.reset_confirming = false;
                    }),
            )
            .child(
                icon(kit.glyph.caret_right, 12.0)
                    .color(kit.c.icon_muted)
                    .a11y_hidden(),
            );
    }
    trail
}

fn options(s: &App, kit: &Kit, layers: &mut Vec<El>) -> Option<El> {
    let options = s.shader_options.as_deref()?;
    let path = &s.shader_ui.path;
    let name = path.last().map_or("", String::as_str);
    let screen = options.screens().get(name)?;
    let header = row()
        .key(OPTIONS_HEADER)
        .w_full()
        .min_h(28.0)
        .gap(8.0)
        .center_y()
        .child(breadcrumb(kit, options, path))
        .child(reset_all(s, kit));

    let mut rows = Vec::with_capacity(screen.items.len());
    let placed = options
        .screens()
        .values()
        .any(|screen| screen.items.contains(&ScreenItem::Profile));
    if name.is_empty() && !placed {
        rows.extend(profile_row(s, kit, options, layers));
    }
    for item in &screen.items {
        match item {
            ScreenItem::Option(name) => rows.extend(
                options
                    .entry(name)
                    .map(|entry| option_row(s, kit, options, entry, layers)),
            ),
            ScreenItem::Screen(name) => rows.push(screen_row(kit, options, name)),
            ScreenItem::Profile => rows.extend(profile_row(s, kit, options, layers)),
            ScreenItem::Rest => rows.extend(
                options
                    .rest()
                    .map(|entry| option_row(s, kit, options, entry, layers)),
            ),
            // The rows are a list, so there is no grid to keep in shape.
            ScreenItem::Empty => {}
        }
    }
    let body = if rows.is_empty() {
        note(kit, t!("shaders.no_options"))
    } else {
        group(kit, &format!("shader-screen-{name}"), None, rows, None)
    };
    Some(col().w_full().gap(8.0).child(header).child(body))
}

/// Asks once more before it resets, as the preferences do.
fn reset_all(s: &App, kit: &Kit) -> El {
    let button = if s.reset_confirming {
        Button::new(t!("shaders.confirm"))
            .variant(ButtonVariant::Danger)
            .on_press(|s: &mut App, tx: &mut Tx| {
                s.reset_confirming = false;
                s.set_shader_values(Values::new(), tx);
            })
    } else {
        Button::new(t!("shaders.reset_all"))
            .variant(ButtonVariant::GhostMuted)
            .disabled(s.shader_values().is_empty())
            .on_press(|s: &mut App| s.reset_confirming = true)
    };
    button
        .icon(Icon::Refresh.glyph())
        .build(kit)
        .key("reset-shader-options")
}

fn screen_row(kit: &Kit, options: &Options, name: &str) -> El {
    let label = label(options, "screen", name);
    let tooltip = translation(options, &format!("screen.{name}.comment")).unwrap_or_default();
    let target = name.to_owned();
    let arrow = icon(kit.glyph.caret_right, 14.0)
        .color(kit.c.icon_muted)
        .a11y_hidden();
    let link = setting(kit, &format!("screen-{name}"), &label, None, arrow).radius(kit.radius.lg);
    kit.interactive(link)
        .role("button")
        .focusable(true)
        .press_on_return()
        .focus_ring(2.0, -2.0, kit.c.border_focus)
        .label(label)
        .description(tooltip.clone())
        .help(tooltip)
        .on_press(move |s: &mut App, tx: &mut Tx| {
            s.shader_ui.path.push(target.clone());
            s.reset_confirming = false;
            tx.scroll_into_view_in(PAGE, OPTIONS_HEADER);
            let parent = s.shader_ui.path.len() - 1;
            tx.focus(format!("shader-options-up-{parent}"), tx.by_keys());
        })
}

fn profile_row(s: &App, kit: &Kit, options: &Options, layers: &mut Vec<El>) -> Option<El> {
    if options.profiles().is_empty() {
        return None;
    }
    let choices = options.profiles().iter().map(|profile| {
        SelectOption::new(
            profile.name.as_str(),
            label(options, "profile", &profile.name),
        )
    });
    let current = options.current_profile(s.shader_values());
    let control = Select::options("shader-profile", choices)
        .label(t!("shaders.profile"))
        .current_label(current.is_none().then(|| t!("shaders.custom")))
        .current(current)
        .open_state(&s.shader_ui.profiles, |s: &mut App| {
            &mut s.shader_ui.profiles
        })
        .on_choose(|s: &mut App, name: &str, tx: &mut Tx| s.apply_shader_profile(name, tx))
        .build(kit, layers);
    let tooltip = translation(options, "profile.comment").unwrap_or_default();
    Some(setting(kit, "shader-profile", t!("shaders.profile"), None, control).help(tooltip))
}

fn option_row(
    s: &App,
    kit: &Kit,
    options: &Options,
    entry: &OptionEntry,
    layers: &mut Vec<El>,
) -> El {
    let label = label(options, "option", &entry.name);
    let tooltip = translation(options, &format!("option.{}.comment", entry.name))
        .unwrap_or_else(|| plain(&entry.comment));
    let value = entry.value(s.shader_values());
    let control = match &entry.kind {
        OptionKind::Bool { .. } => {
            let name = entry.name.clone();
            let on = value == "true";
            Switch::new(on)
                .label(label.as_str())
                .hide_label()
                .on_toggle_tx(move |s: &mut App, tx: &mut Tx| {
                    s.set_shader_option(&name, if on { "false" } else { "true" }, tx);
                })
                .build(kit)
        }
        OptionKind::Value { allowed, .. } => {
            if allowed.len() > 1 && options.sliders().contains(&entry.name) {
                let index = allowed.iter().position(|entry| entry == value);
                let index = index.expect("the value in effect is allowed");
                slider(s, kit, options, &entry.name, &label, allowed, index)
            } else {
                dropdown(s, kit, options, &entry.name, &label, allowed, value, layers)
            }
        }
    }
    .description(tooltip.as_str());
    let reset = (value != entry.default_value()).then(|| {
        let name = entry.name.clone();
        let default = entry.default_value().to_owned();
        IconButton::new(Icon::Refresh.glyph())
            .variant(IconButtonVariant::GhostMuted)
            .control_size(ControlSize::Small)
            .label(t!("shaders.reset_label", label = &label))
            .help(t!("shaders.reset_help"))
            .on_press(move |s: &mut App, tx: &mut Tx| s.set_shader_option(&name, &default, tx))
            .build(kit)
            .key("reset")
    });
    let control = row()
        .gap(8.0)
        .center_y()
        .child(row().size(20.0, 20.0).children(reset))
        .child(control);
    setting(kit, &entry.name, &label, None, control).help(tooltip)
}

fn slider(
    s: &App,
    kit: &Kit,
    options: &Options,
    name: &str,
    label: &str,
    allowed: &[String],
    index: usize,
) -> El {
    let index = match &s.shader_ui.sliding {
        Some((sliding, index)) if sliding == name => *index,
        _ => index,
    };
    let readout = value_label(options, name, &allowed[index]);
    let target = name.to_owned();
    let slider = Slider::new(format!("shader-option-{name}"), index as f32)
        .range(0.0..=(allowed.len() - 1) as f32)
        .step(1.0)
        .label(label)
        .hide_label()
        .value_text(readout.as_str())
        .width(SLIDER_WIDTH)
        .on_change_tx(move |s: &mut App, index, done, tx: &mut Tx| {
            s.slide_shader_option(&target, index as usize, done, tx);
        })
        .build(kit);
    with_readout(kit, slider, &readout)
}

#[allow(clippy::too_many_arguments)]
fn dropdown(
    s: &App,
    kit: &Kit,
    options: &Options,
    name: &str,
    label: &str,
    allowed: &[String],
    value: &str,
    layers: &mut Vec<El>,
) -> El {
    let choices = allowed
        .iter()
        .map(|value| SelectOption::new(value.as_str(), value_label(options, name, value)));
    let open = s.shader_ui.choosing.as_deref() == Some(name);
    let (toggled, chosen) = (name.to_owned(), name.to_owned());
    Select::options(format!("shader-option-{name}"), choices)
        .label(label)
        .current(Some(value))
        .disabled(allowed.len() < 2)
        .open(open)
        .on_toggle(move |s: &mut App| {
            s.shader_ui.choosing = (!open).then(|| toggled.clone());
        })
        .on_close(|s: &mut App| s.shader_ui.choosing = None)
        .on_choose(move |s: &mut App, value: &str, tx: &mut Tx| {
            s.shader_ui.choosing = None;
            s.set_shader_option(&chosen, value, tx);
        })
        .build(kit, layers)
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};
    use std::path::PathBuf;
    use std::time::Instant;

    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    use super::*;
    use crate::app::Tab;
    use crate::preview::Metadata;
    use crate::render::camera::Camera;
    use crate::source::Source;
    use crate::viewport::Viewport;

    const VERTEX: &str = "#version 120\nvoid main() {\n    gl_Position = ftransform();\n}\n";
    const FRAGMENT: &str = "#version 120\n\
        #define GLOW\n\
        #define STEPS 4 // [2 4 8]\n\
        void main() {\n\
            float light = 1.0 / float(STEPS);\n\
        #ifdef GLOW\n\
            light *= 2.0;\n\
        #endif\n\
            gl_FragData[0] = vec4(light);\n\
        }\n";
    const BROKEN: &str = "#version 120\n\
        #define STEPS 4 // [2 4 8]\n\
        void main() {\n\
            gl_FragData[0] = vec4(undeclared / float(STEPS));\n\
        }\n";
    const PROPERTIES: &str = "profile.LOW = !GLOW STEPS=2\nprofile.HIGH = GLOW STEPS=8\n";

    struct TestDir(PathBuf);

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct Fixture {
        app: App,
        dir: TestDir,
        clock: f64,
    }

    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir()
                .join(format!("litematica-preview-shader-ui-{}", Uuid::new_v4()));
            let mut app = App::new();
            app.started = true;
            app.preferences_path = root.join("preferences.json");
            app.shader_library = ShaderPackLibrary::new(root.clone());
            app.shader_packs = ShaderPackState::default();
            app.setup(Arc::new(|| ()));
            Self {
                app,
                dir: TestDir(root),
                clock: 0.0,
            }
        }

        fn archive(fragment: &str) -> Vec<u8> {
            let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
            for (path, text) in [
                ("shaders/gbuffers_terrain.vsh", VERTEX),
                ("shaders/gbuffers_terrain.fsh", fragment),
                ("shaders/shaders.properties", PROPERTIES),
            ] {
                writer
                    .start_file(path, SimpleFileOptions::default())
                    .unwrap();
                writer.write_all(text.as_bytes()).unwrap();
            }
            writer.finish().unwrap().into_inner()
        }

        fn import(&mut self, name: &str, fragment: &str) -> String {
            let bytes = Self::archive(fragment);
            let pack = self
                .app
                .shader_library
                .add(name, None, &bytes, |bytes| validate(name, bytes))
                .unwrap();
            self.app.refresh_shader_packs();
            pack.id
        }

        /// Polls until the status is no longer `Loading`.
        fn settle(&mut self) {
            let start = Instant::now();
            while matches!(self.app.shader_status, ShaderStatus::Loading) {
                assert!(start.elapsed() < Duration::from_secs(60), "timed out");
                self.clock += 0.1;
                self.app.poll(self.clock, &mut Tx::default());
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        /// An app that finished loading a working pack, and the pack's ID.
        fn ready() -> (Self, String) {
            let mut fixture = Self::new();
            let id = fixture.import("Dusk", FRAGMENT);
            fixture.app.choose_shader_pack(Some(&id));
            fixture.settle();
            let status = &fixture.app.shader_status;
            assert!(matches!(status, ShaderStatus::Ready { .. }), "{status:?}");
            (fixture, id)
        }
    }

    fn values(pairs: &[(&str, &str)]) -> Values {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    fn tab(id: u64, path: &str) -> Tab {
        Tab {
            id,
            tab_token: id.to_string(),
            source: Source::File(path.into()),
            schematic_dimension: World::Overworld,
            camera: Camera::new(),
            interacted: false,
            loaded: true,
            layers: None,
            highest: None,
            world: None,
        }
    }

    fn preview() -> Preview {
        Preview::Ready(Metadata {
            block_count: 1,
            block_entity_count: 0,
            triangle_count: 12,
            min: [-0.5; 3],
            max: [0.5; 3],
            min_layer: 0,
            max_layer: 0,
            geometry_byte_length: 0,
            byte_length: 0,
            texture_count: 1,
            part_count: 1,
        })
    }

    #[test]
    fn a_drop_adds_valid_packs_around_a_broken_one_but_waits_for_a_choice() {
        let mut fixture = Fixture::new();
        let root = &fixture.dir.0;
        std::fs::create_dir_all(root).unwrap();
        let paths = ["Dawn.zip", "Notes.zip", "Dusk.ZIP"].map(|name| root.join(name));
        for path in [&paths[0], &paths[2]] {
            std::fs::write(path, Fixture::archive(FRAGMENT)).unwrap();
        }
        std::fs::write(&paths[1], b"not a pack").unwrap();

        fixture.app.drop_on_packs(PackKind::Shader, paths.into());
        let start = Instant::now();
        while fixture.app.shader_packs.packs.is_empty() {
            assert!(start.elapsed() < Duration::from_secs(60), "timed out");
            fixture.app.poll(0.0, &mut Tx::default());
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(fixture.app.notice_text().unwrap().contains("“Notes”"));

        let app = &mut fixture.app;
        let packs = app.shader_packs.packs.iter();
        let names: Vec<_> = packs.map(|pack| pack.name.as_str()).collect();
        assert_eq!(names, ["Dawn", "Dusk"]);
        assert!(app.shader_library.state().unwrap().active.is_none());
        assert!(matches!(app.shader_status, ShaderStatus::Off));
        assert!(app.shader_pack.is_none());

        let id = app.shader_packs.packs[0].id.clone();
        app.choose_shader_pack(Some(&id));
        fixture.settle();
        assert_eq!(fixture.app.shader_pack.as_ref().unwrap().name, "Dawn");
    }

    /// A loaded pack and tabs 0 to 3: a schematic, an Overworld and two Nethers.
    fn dimensions() -> Fixture {
        let (mut fixture, _) = Fixture::ready();
        let app = &mut fixture.app;
        // Regions then load like schematics, so no stream changes the preview.
        app.preferences.world.enabled = false;
        app.tabs = vec![
            tab(0, "/tmp/shader-test/house.schematic"),
            tab(1, "/tmp/shader-test/first/region/r.0.0.mca"),
            tab(2, "/tmp/shader-test/first/DIM-1/region/r.0.0.mca"),
            tab(3, "/tmp/shader-test/second/DIM-1/region/r.0.0.mca"),
        ];
        fixture
    }

    #[test]
    fn activating_a_pack_loads_and_stores_it() {
        let mut fixture = Fixture::new();
        let id = fixture.import("Dusk", FRAGMENT);
        fixture.app.choose_shader_pack(Some(&id));
        assert!(matches!(fixture.app.shader_status, ShaderStatus::Loading));
        assert!(fixture.app.shader_pack.is_none());

        fixture.settle();
        let app = &fixture.app;
        assert!(
            matches!(app.shader_status, ShaderStatus::Ready { .. }),
            "{:?}",
            app.shader_status
        );
        assert_eq!(app.shader_pack.as_ref().unwrap().name, "Dusk");
        assert!(
            app.shader_options
                .as_ref()
                .unwrap()
                .entry("STEPS")
                .is_some()
        );
    }

    #[test]
    fn installing_a_recommendation_keeps_the_current_shader_running() {
        let (mut fixture, id) = Fixture::ready();
        let app = &mut fixture.app;
        let shown = app.shader_pack.clone().unwrap();
        let project = &crate::modrinth::SHADER_PACKS[0];
        let pack = app
            .shader_library
            .add(
                project.title,
                Some(project.id),
                &Fixture::archive(FRAGMENT),
                |bytes| validate(project.title, bytes),
            )
            .unwrap();
        app.refresh_shader_packs();

        assert!(app.shader_packs.packs.contains(&pack));
        assert_eq!(app.shader_packs.active, Some(id));
        assert_eq!(app.shader_library.state().unwrap(), app.shader_packs);
        assert!(matches!(app.shader_status, ShaderStatus::Ready { .. }));
        assert!(Arc::ptr_eq(&shown, app.shader_pack.as_ref().unwrap()));
    }

    #[test]
    fn a_draw_error_does_not_blame_the_pack_still_loading() {
        let (mut fixture, _) = Fixture::ready();
        let dawn = fixture.import("Dawn", FRAGMENT);
        fixture.app.choose_shader_pack(Some(&dawn));
        fixture.app.fail_shader_pack("draw failed".into());
        assert!(matches!(fixture.app.shader_status, ShaderStatus::Loading));
        assert!(fixture.app.shader_pack.is_none());
        fixture.settle();
        assert_eq!(fixture.app.shader_pack.as_ref().unwrap().name, "Dawn");
    }

    #[test]
    fn a_stale_load_result_is_ignored() {
        let (mut fixture, _) = Fixture::ready();
        let app = &mut fixture.app;
        let stale = app.shader_ui.generation.load(Ordering::Relaxed);
        let late = Arc::into_inner(app.shader_pack.take().unwrap()).unwrap();
        app.choose_shader_pack(None);

        app.finish_shader_load(stale, Ok(late));
        assert!(matches!(app.shader_status, ShaderStatus::Off));
        assert!(app.shader_pack.is_none());
        app.finish_shader_load(stale, Err("late".into()));
        assert!(matches!(app.shader_status, ShaderStatus::Off));
    }

    #[test]
    fn choosing_the_default_value_removes_it() {
        let (mut fixture, _) = Fixture::ready();
        let app = &mut fixture.app;
        let tx = &mut Tx::default();
        app.set_shader_option("STEPS", "8", tx);
        app.set_shader_option("GLOW", "false", tx);
        assert_eq!(
            *app.shader_values(),
            values(&[("GLOW", "false"), ("STEPS", "8")])
        );

        app.set_shader_option("STEPS", "4", tx);
        assert_eq!(*app.shader_values(), values(&[("GLOW", "false")]));
        app.set_shader_option("GLOW", "true", tx);
        assert!(app.shader_packs.options.is_empty());
        assert_eq!(app.shader_library.state().unwrap(), app.shader_packs);
    }

    #[test]
    fn a_profile_applies_all_its_values() {
        let (mut fixture, _) = Fixture::ready();
        let app = &mut fixture.app;
        let tx = &mut Tx::default();
        app.apply_shader_profile("LOW", tx);
        assert_eq!(
            *app.shader_values(),
            values(&[("GLOW", "false"), ("STEPS", "2")])
        );

        app.apply_shader_profile("HIGH", tx);
        assert_eq!(*app.shader_values(), values(&[("STEPS", "8")]));
        assert_eq!(app.shader_library.state().unwrap(), app.shader_packs);
    }

    #[test]
    fn a_failing_pack_stays_selected_without_a_pack_to_draw() {
        let (mut fixture, _) = Fixture::ready();
        let broken = fixture.import("Broken", BROKEN);
        fixture.app.choose_shader_pack(Some(&broken));
        fixture.settle();

        let app = &fixture.app;
        assert!(
            matches!(app.shader_status, ShaderStatus::Failed(_)),
            "{:?}",
            app.shader_status
        );
        assert!(app.shader_pack.is_none());
        assert_eq!(app.shader_packs.active, Some(broken));
        assert!(app.shader_options.is_some());
    }

    #[test]
    fn removal_requires_confirmation_and_only_stops_the_selected_shader() {
        use rune::{Env, Key, KeyEvent, Mods, Runtime};

        let (mut fixture, dusk) = Fixture::ready();
        let dawn = fixture.import("Dawn", FRAGMENT);
        fixture
            .app
            .set_shader_option("STEPS", "8", &mut Tx::default());
        fixture.settle();
        let mut app = fixture.app;
        app.open_page(Page::ShaderPacks);
        let shown = app.shader_pack.clone().unwrap();
        let library = app.shader_library.clone();
        let mut rt = Runtime::new(app, crate::view::view, (680.0, 520.0), Env::new(true, 1.0));
        rt.on_key = Some(App::key);
        rt.frame(0.0);
        let press = |rt: &mut Runtime<App>, key| {
            rt.key(KeyEvent {
                key,
                mods: Mods::default(),
            });
            rt.frame(0.0);
        };
        let space = || Key::Text(" ".into());
        rt.focus_by_role("button", "Remove Dawn");
        press(&mut rt, space());
        press(&mut rt, Key::Tab);
        press(&mut rt, space());
        assert!(!library.path(&dawn).exists());
        assert!(Arc::ptr_eq(&shown, rt.state.shader_pack.as_ref().unwrap()));
        assert!(matches!(rt.state.shader_status, ShaderStatus::Ready { .. }));

        let saved = library.state().unwrap();
        assert_eq!(saved.active.as_ref(), Some(&dusk));
        assert_eq!(saved.options[&dusk]["STEPS"], "8");
        rt.focus_by_role("button", "Remove Dusk");
        // Cancel starts focused. Both Cancel and Escape must return to this pack's button.
        for cancel in [space(), Key::Escape] {
            press(&mut rt, space());
            assert_eq!(rt.state.shader_ui.pending_removal.as_ref(), Some(&dusk));
            assert_eq!(library.state().unwrap(), saved);
            assert!(library.path(&dusk).is_file());
            press(&mut rt, cancel);
            assert!(rt.state.shader_ui.pending_removal.is_none());
            assert!(rt.state.page == Page::ShaderPacks);
            assert_eq!(library.state().unwrap(), saved);
            assert!(library.path(&dusk).is_file());
        }

        press(&mut rt, space());
        press(&mut rt, Key::Tab);
        press(&mut rt, space());
        assert!(!library.path(&dusk).exists());
        assert_eq!(library.state().unwrap(), ShaderPackState::default());
        assert!(matches!(rt.state.shader_status, ShaderStatus::Off));
        assert!(rt.state.shader_pack.is_none());
        assert!(rt.state.shader_options.is_none());
    }

    #[test]
    fn changed_options_replace_the_pack_and_keep_the_geometry() {
        let (mut fixture, _) = Fixture::ready();
        let app = &mut fixture.app;
        app.tabs.push(tab(0, "/tmp/shader-test.schematic"));
        app.active = Some(0);
        app.preview = preview();
        let before = app.shader_pack.clone().unwrap();
        app.set_shader_option("STEPS", "8", &mut Tx::default());
        fixture.settle();

        let app = &mut fixture.app;
        assert!(!Arc::ptr_eq(&before, app.shader_pack.as_ref().unwrap()));
        assert!(matches!(app.preview, Preview::Ready(_)));
        app.choose_shader_pack(None);
        assert!(!matches!(app.preview, Preview::Ready(_)));
    }

    #[test]
    fn preview_time_follows_the_visible_overworld_shader() {
        let mut fixture = dimensions();
        let app = &mut fixture.app;
        let kit = Kit::neutral(true);
        let visible = |app: &App| preview_time(app, &kit, 100.0).is_some();
        app.active = Some(0);
        assert!(!visible(app));
        app.preview = preview();
        assert!(visible(app));
        app.toggle_preview_shader();
        assert!(!visible(app));
        app.toggle_preview_shader();
        app.tabs[0].camera.set_orthographic(true);
        assert!(!visible(app));
        app.tabs[0].camera.set_orthographic(false);
        app.spectator = true;
        assert!(!visible(app));
        app.spectator = false;
        app.active = Some(2);
        assert!(!visible(app));
        app.active = Some(0);
        app.shader_status = ShaderStatus::Failed(ShaderFailure::Draw("draw failed".into()));
        assert!(!visible(app));
    }

    #[test]
    fn preview_time_drags_live_and_commits_only_the_chosen_clock() {
        use rune::{Env, Key, KeyEvent, Mods, Runtime};

        use crate::preferences::Preferences;

        for (clock, first, last) in [(Clock::Shader, 0, 1439), (Clock::World, 7 * 60, 17 * 60)] {
            let fixture = Fixture::new();
            let mut app = fixture.app;
            app.preferences.shader_time = 1439;
            app.preferences.world.sun_minute = 723;
            let start = clock.minute(&app);
            let mut rt = Runtime::new(
                app,
                match clock {
                    Clock::Shader => {
                        |s, _| Clock::Shader.slider(s, &Kit::neutral(true), Some(120.0))
                    }
                    Clock::World => |s, _| Clock::World.slider(s, &Kit::neutral(true), Some(120.0)),
                },
                (240.0, 60.0),
                Env::new(true, 1.0),
            );
            rt.frame(0.0);
            let [x, y, w, h] = rt.presented("preview-time").unwrap().0;
            let y = y + h * 0.5;
            rt.pointer_down(x + 1.0, y);
            rt.frame(0.0);
            assert_eq!(clock.minute(&rt.state), first);
            rt.pointer_move(x + w * 0.35, y);
            rt.frame(0.0);
            let live = clock.minute(&rt.state);
            assert!(first < live && live < last);
            assert_eq!(live % 5, 0);
            let press = |rt: &mut Runtime<App>, key| {
                rt.key(KeyEvent {
                    key,
                    mods: Mods::default(),
                });
                rt.frame(0.0);
            };
            press(&mut rt, Key::Escape);
            rt.pointer_up(x + w * 0.35, y);
            rt.frame(0.0);
            assert_eq!(clock.minute(&rt.state), start);
            rt.state.preference_writer.flush();
            assert!(!rt.state.preferences_path.exists());

            rt.pointer_down(x + 1.0, y);
            rt.frame(0.0);
            rt.pointer_up(x + 1.0, y);
            rt.frame(0.0);
            let saved = |s: &App| {
                s.preference_writer.flush();
                let p = Preferences::load(&s.preferences_path).unwrap();
                (p.shader_time, p.world.sun_minute)
            };
            let expected = |minute| match clock {
                Clock::Shader => (minute, 723),
                Clock::World => (1439, minute),
            };
            assert_eq!(saved(&rt.state), expected(first));
            rt.focus_by_role("slider", time_label());
            press(&mut rt, Key::Right);
            assert_eq!(saved(&rt.state), expected(first + 15));
            press(&mut rt, Key::End);
            assert_eq!(saved(&rt.state), expected(last));
        }
    }

    #[test]
    fn comparing_lighting_keeps_the_pack_and_only_changes_the_active_lens() {
        let mut fixture = dimensions();
        let app = &mut fixture.app;
        app.active = Some(0);
        app.preview = preview();
        let pack = app.shader_pack.clone().unwrap();
        let saved = app.shader_library.state().unwrap();
        assert!(app.pack_lights_view());
        app.toggle_preview_shader();
        assert!(!app.pack_lights_view());
        assert_eq!(app.shader_library.state().unwrap(), saved);

        app.active = Some(1);
        assert!(!app.pack_lights_view());
        app.tabs[0].camera.set_orthographic(true);
        let camera = &mut app.tabs[1].camera;
        camera.set_model_bounds([-0.5; 3], [0.5; 3]);
        camera.orbit(31.0, -17.0);
        camera.set_orthographic(true);
        let eye = camera.eye_position();
        app.toggle_preview_shader();
        assert!(app.pack_lights_view());
        assert!(app.tabs[0].camera.is_orthographic());
        assert_eq!(app.tabs[1].camera.eye_position(), eye);
        assert!(Arc::ptr_eq(&pack, app.shader_pack.as_ref().unwrap()));
        assert!(matches!(app.preview, Preview::Ready(_)));
    }

    #[test]
    fn choosing_a_shader_before_schematic_bounds_keeps_the_pack_in_perspective() {
        let mut fixture = dimensions();
        let id = fixture.app.shader_packs.active.clone().unwrap();
        let app = &mut fixture.app;
        app.active = Some(0);
        app.preview = Preview::Loading("Opening schematic", 0, 0);
        app.tabs[0].loaded = false;
        app.tabs[0].camera.set_orthographic(true);
        assert!(!app.pack_lights_view());
        app.choose_shader_pack(Some(&id));
        app.tabs[0].camera.set_model_bounds([500.0; 3], [600.0; 3]);
        assert!(app.pack_lights_view());
        assert_eq!(app.tabs[0].camera.focus(), [550.0; 3]);
    }

    #[test]
    fn the_shader_picker_resumes_a_paused_pack_and_saves_built_in_lighting() {
        use rune::{Env, Key, KeyEvent, Runtime};

        let (fixture, id) = Fixture::ready();
        let mut app = fixture.app;
        app.tabs.push(tab(0, "/tmp/shader-test.schematic"));
        app.active = Some(0);
        app.preview = preview();
        let shown = app.shader_pack.clone().unwrap();
        let mut rt = Runtime::new(app, crate::view::view, (680.0, 480.0), Env::new(true, 1.0));
        rt.set_system_reduced_motion(true);
        rt.on_key = Some(App::key);
        rt.frame(0.0);
        let press = |rt: &mut Runtime<App>, key: &str, action| {
            rt.update(|_, tx| tx.focus(key, true));
            rt.frame(0.0);
            rt.key(KeyEvent::from(action));
            rt.frame(0.0);
        };
        press(&mut rt, "toggle-shaders", Key::Text(" ".into()));
        assert!(!rt.state.pack_lights_view());
        press(&mut rt, "choose-shaders", Key::Enter);
        press(&mut rt, &format!("shader-picker-{id}"), Key::Enter);
        assert!(rt.state.pack_lights_view());
        assert!(Arc::ptr_eq(&shown, rt.state.shader_pack.as_ref().unwrap()));
        assert_eq!(rt.state.shader_library.state().unwrap().active, Some(id));
        assert!(rt.find("shader-picker-menu").is_none());

        press(&mut rt, "choose-shaders", Key::Enter);
        press(&mut rt, "shader-picker-built-in", Key::Enter);
        assert!(rt.state.page == Page::Viewer);
        assert!(rt.state.shader_pack.is_none());
        assert!(rt.state.shader_library.state().unwrap().active.is_none());
    }

    #[test]
    fn the_preview_retries_a_failed_shader() {
        let (mut fixture, _) = Fixture::ready();
        fixture.app.fail_shader_pack("draw failed".into());
        fixture.app.toggle_preview_shader();
        fixture.settle();
        assert!(matches!(
            fixture.app.shader_status,
            ShaderStatus::Ready { .. }
        ));
        assert!(fixture.app.page == Page::Viewer);
    }

    #[test]
    fn fitting_a_preview_keeps_the_shader_in_perspective() {
        let (mut fixture, _) = Fixture::ready();
        let app = &mut fixture.app;
        app.preferences.schematic_orthographic = true;
        app.reduced_motion.set(true);
        app.tabs.push(tab(0, "/tmp/shader-test.schematic"));
        app.active = Some(0);
        app.tabs[0].camera.set_model_bounds([-0.5; 3], [0.5; 3]);
        app.tabs[0].camera.set_orthographic(true);
        assert!(!app.pack_lights_view());
        app.toggle_preview_shader();
        assert!(app.pack_lights_view());
        app.fit_camera(&mut Tx::default());
        assert!(app.pack_lights_view());
        assert!(app.preferences.schematic_orthographic);
    }

    #[test]
    fn a_schematic_changes_dimension_without_drawing_the_previous_pack_or_reloading_geometry() {
        let mut fixture = dimensions();
        let app = &mut fixture.app;
        let tx = &mut Tx::default();
        app.activate(0, tx);
        app.preview = preview();
        assert!(app.pack_lights_view());
        app.select_dimension(World::Nether, tx);
        assert!(!app.pack_lights_view());
        app.select_dimension(World::End, tx);
        assert_eq!(app.shader_world(), World::End);
        fixture.settle();

        let app = &mut fixture.app;
        let pack = app.shader_pack.clone().unwrap();
        assert_eq!(pack.world, World::End);
        assert!(app.pack_lights_view());
        assert!(matches!(app.preview, Preview::Ready(_)));
        app.activate(1, tx);
        assert!(!app.pack_lights_view());
        app.activate(0, tx);
        assert!(app.pack_lights_view());
        assert!(Arc::ptr_eq(&pack, app.shader_pack.as_ref().unwrap()));
    }

    #[test]
    fn a_tab_switch_loads_the_pack_only_for_another_dimension() {
        let mut fixture = dimensions();
        let app = &mut fixture.app;
        let tx = &mut Tx::default();
        let newest = |app: &App| app.shader_ui.generation.load(Ordering::Relaxed);
        let overworld = app.shader_pack.clone().unwrap();
        assert_eq!(overworld.world, World::Overworld);

        let loads = newest(app);
        app.activate(0, tx);
        app.activate(1, tx);
        assert_eq!(newest(app), loads);

        app.activate(2, tx);
        assert!(matches!(app.shader_status, ShaderStatus::Loading));
        assert!(!app.pack_lights_view());
        assert!(Arc::ptr_eq(&overworld, app.shader_pack.as_ref().unwrap()));
        let loads = newest(app);
        app.activate(3, tx);
        assert_eq!(newest(app), loads, "the load under way is for the Nether");

        app.preview = preview();
        fixture.settle();
        let app = &mut fixture.app;
        assert_eq!(app.shader_pack.as_ref().unwrap().world, World::Nether);
        assert!(
            matches!(app.preview, Preview::Ready(_)),
            "the geometry stays"
        );
        app.activate(2, tx);
        assert_eq!(newest(app), loads);
    }

    #[test]
    fn returning_before_the_other_dimension_loads_keeps_the_pack_shown() {
        let mut fixture = dimensions();
        let app = &mut fixture.app;
        let tx = &mut Tx::default();
        app.activate(0, tx);
        let overworld = app.shader_pack.clone().unwrap();
        app.activate(2, tx);
        let stale = app.shader_ui.generation.load(Ordering::Relaxed);
        app.activate(0, tx);
        app.finish_shader_load(stale, Err("late".into()));
        assert!(matches!(app.shader_status, ShaderStatus::Ready { .. }));
        assert!(Arc::ptr_eq(&overworld, app.shader_pack.as_ref().unwrap()));

        app.activate(2, tx);
        app.set_shader_option("STEPS", "8", tx);
        app.activate(0, tx);
        assert!(
            matches!(app.shader_status, ShaderStatus::Loading),
            "the pack shown has the old options"
        );
        fixture.settle();
        let pack = fixture.app.shader_pack.as_ref().unwrap();
        assert_eq!(pack.world, World::Overworld);
        assert!(!Arc::ptr_eq(&overworld, pack));
    }
}
