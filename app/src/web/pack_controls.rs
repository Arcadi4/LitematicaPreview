//! Pack selections belong to this tab. A cached ZIP, a selection and the pack
//! installed on the displayed scene have separate lifetimes.

use litematica_shaderpack::options::Values;
use litematica_shaderpack::source::World;
use rune::{Cx, El, col, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, Dialog, IconButton, IconButtonVariant, Kit, Menu, MenuItem,
    RadioItem, Slider, Spinner,
};
use web_sys::File;

use super::{App, Change, LocalFile};
use crate::icons::Icon;
use crate::modrinth::{Loader, Project};
use crate::preferences::MAX_SHADER_TIME;
use crate::resources::{DIMENSIONS, dimension_name};
use crate::viewer_ui::shader::label;
use crate::web::io;
use crate::web::shaders::Compiled;

struct ShaderInput {
    file: File,
    values: Values,
}

struct Failure {
    input: ShaderInput,
    message: String,
}

pub(crate) struct State {
    pub(crate) dimension: World,
    paused_texture: Option<LocalFile>,
    paused_shader: Option<Box<Compiled>>,
    deferred: Option<ShaderInput>,
    failed: Option<Failure>,
    settings: bool,
    minute: Option<u32>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            dimension: World::Overworld,
            paused_texture: None,
            paused_shader: None,
            deferred: None,
            failed: None,
            settings: false,
            minute: None,
        }
    }
}

impl State {
    pub(crate) fn dialog_open(&self) -> bool {
        self.settings
    }

    pub(crate) fn close_dialog(&mut self) {
        self.settings = false;
        self.minute = None;
    }
}

impl App {
    fn selected_texture(&self) -> Option<&LocalFile> {
        self.packs
            .paused_texture
            .as_ref()
            .or_else(|| Change::candidate(self.pending_overlay.as_ref(), self.overlay.as_ref()))
    }

    pub(crate) fn pack_name(&self) -> Option<&str> {
        self.selected_texture().map(|file| file.name.as_str())
    }

    pub(crate) fn texture_enabled(&self) -> bool {
        self.packs.paused_texture.is_none() && self.selected_texture().is_some()
    }

    pub(crate) fn forget_paused_texture(&mut self) {
        self.packs.paused_texture = None;
    }

    fn compare_texture(&mut self) {
        io::cancel_pack();
        self.cancel_project(Loader::Minecraft);
        self.dismiss();
        if let Some(file) = self.packs.paused_texture.take() {
            self.apply_pack(file);
            return;
        }
        // Home can have a chosen ZIP that has not yet been meshed.
        self.packs.paused_texture = match self.pending_overlay.take() {
            Some(change) => change.selection(),
            None => self.overlay.take(),
        };
        self.overlay = None;
        if self.active.is_some() || self.pending.is_some() {
            self.rebuild();
        }
    }

    pub(crate) fn clear_pack(&mut self) {
        self.cancel_project(Loader::Minecraft);
        self.dismiss();
        if self.packs.paused_texture.take().is_some() {
            return;
        }
        if self.active.is_none() && self.pending.is_none() {
            self.pending_overlay = None;
            self.overlay = None;
        } else {
            self.pending_overlay = Some(Change::Clear);
            self.rebuild();
        }
    }

    fn selected_shader_file(&self) -> Option<&File> {
        self.shaders
            .pending_file()
            .or_else(|| self.packs.deferred.as_ref().map(|input| &input.file))
            .or_else(|| {
                self.queued_shader
                    .as_ref()
                    .or(self.staged_shader.as_ref())
                    .or(self.active_shader.as_ref())
                    .or(self.packs.paused_shader.as_ref())
                    .map(|shader| &shader.file)
            })
    }

    pub(crate) fn selected_project(&self, project: &Project) -> bool {
        self.selected_texture()
            .is_some_and(|pack| self.recommendations.matches(&pack.bytes, project))
            || self
                .selected_shader_file()
                .is_some_and(|file| self.recommendations.matches(file, project))
    }

    pub(crate) fn select_shader(&mut self, file: File) {
        self.request_shader(ShaderInput {
            file,
            values: Values::default(),
        });
    }

    fn request_shader(&mut self, input: ShaderInput) {
        self.cancel_shader();
        self.dismiss();
        self.packs.close_dialog();
        self.packs.failed = None;
        self.replayed_shader = false;
        if self.active.is_none() || self.pending.is_some() || self.navigation.reading() {
            self.packs.deferred = Some(input);
            self.packs.paused_shader = None;
        } else {
            self.packs.deferred = None;
            self.compile_shader(input);
        }
    }

    fn compile_shader(&mut self, input: ShaderInput) {
        if !self.loader.has_textures() {
            self.retry_download();
            if let Some(message) = &self.download_error {
                self.packs.failed = Some(Failure {
                    input,
                    message: message.clone(),
                });
                self.restoring_shader = false;
                return;
            }
        }
        if let Err(message) = self
            .shaders
            .start(input.file, input.values, self.dimension())
        {
            self.shader_failed(message);
        }
    }

    fn reuse_shader(&mut self, shader: Box<Compiled>) {
        if self.shaders.reusable(&shader, self.dimension()) {
            self.queued_shader = Some(shader);
            self.begin_shader_change();
        } else {
            self.compile_shader(ShaderInput {
                file: shader.file,
                values: shader.values,
            });
        }
    }

    pub(super) fn keep_shader_selection(&mut self) {
        if self.packs.deferred.is_none()
            && let Some(shader) = self.active_shader.take()
        {
            self.packs.deferred = Some(ShaderInput {
                file: shader.file,
                values: shader.values,
            });
        }
    }

    // Called after committing the unshaded replacement and its real dimension.
    // The previous scene can still be restored if opening the file fails earlier.
    pub(super) fn restore_file_shader(&mut self) {
        let active = self.active_shader.take();
        if let Some(input) = self.packs.deferred.take() {
            self.reset_shader_request();
            self.compile_shader(input);
        } else if self.restoring_shader {
            if let Some((file, values)) = self.shaders.cancel() {
                // A device recovery may have started before the new dimension was known.
                self.compile_shader(ShaderInput { file, values });
            } else if let Some(shader) = self.queued_shader.take().or(active) {
                self.reuse_shader(shader);
            }
        } else if active.is_some() {
            self.release_unused_shader();
        }
    }

    pub(super) fn shader_committed(&mut self) {
        self.packs.paused_shader = None;
        self.packs.failed = None;
    }

    pub(super) fn shader_failed(&mut self, message: String) {
        self.restoring_shader = false;
        if let Some((file, values)) = self.shaders.take_failed() {
            self.packs.failed = Some(Failure {
                input: ShaderInput { file, values },
                message: message.clone(),
            });
        }
        self.show_error(message, false);
    }

    pub(super) fn remember_shader_failure(&mut self, message: &str) {
        if let Some(shader) = self.staged_shader.as_ref().or(self.active_shader.as_ref()) {
            self.packs.failed = Some(Failure {
                input: ShaderInput {
                    file: shader.file.clone(),
                    values: shader.values.clone(),
                },
                message: message.to_owned(),
            });
        }
    }

    fn retry_shader(&mut self) {
        if let Some(failed) = self.packs.failed.take() {
            self.request_shader(failed.input);
        }
    }

    pub(crate) fn clear_shader(&mut self) {
        if !self.can_start_shader() {
            return;
        }
        self.cancel_shader();
        self.dismiss();
        self.shaders.shutdown();
        self.packs.deferred = None;
        self.packs.paused_shader = None;
        self.packs.failed = None;
        self.replayed_shader = false;
        if self.active_shader.take().is_some() {
            self.release_unused_shader();
            self.rebuild();
        }
    }

    fn compare_shader(&mut self) {
        self.cancel_shader();
        self.dismiss();
        if self.active_shader.is_some() && self.camera.is_orthographic() {
            self.camera.set_orthographic(false);
        } else if let Some(shader) = self.active_shader.take() {
            self.packs.paused_shader = Some(shader);
            self.release_unused_shader();
            self.rebuild();
        } else if let Some(shader) = self.packs.paused_shader.take() {
            if self.active.is_none() {
                self.packs.deferred = Some(ShaderInput {
                    file: shader.file,
                    values: shader.values,
                });
            } else {
                self.reuse_shader(shader);
            }
        }
    }

    fn choose_dimension(&mut self, dimension: World) {
        if self.is_world() || self.dimension() == dimension {
            return;
        }
        self.packs.close_dialog();
        let shader = self.active_shader.take();
        self.release_unused_shader();
        self.packs.dimension = dimension;
        self.refresh_lighting();
        if let Some(shader) = shader {
            self.restoring_shader = true;
            self.reuse_shader(shader);
        }
    }

    fn choose_profile(&mut self, index: usize) {
        let Some(shader) = self.active_shader() else {
            return;
        };
        let Some(profile) = shader.options.profiles().get(index) else {
            return;
        };
        // As on desktop, keep options not named by this profile. Persist the
        // requested values, never the device's temporary WebGPU reductions.
        let mut values = shader.values.clone();
        for (name, value) in &profile.values {
            let Some(entry) = shader.options.entry(name) else {
                continue;
            };
            if value == entry.default_value() {
                values.remove(name);
            } else {
                values.insert(name.clone(), value.clone());
            }
        }
        if values != shader.values {
            self.request_shader(ShaderInput {
                file: shader.file.clone(),
                values,
            });
        }
    }
}

pub(crate) fn texture_items(s: &App, menu: Menu) -> Menu {
    if s.pack_name().is_none() {
        return menu;
    }
    menu.item(
        MenuItem::new(if s.texture_enabled() {
            t!("view.textures.minecraft")
        } else {
            t!("view.textures.resume")
        })
        .key("compare-textures")
        .aria_disabled(s.loading)
        .on_select(App::compare_texture),
    )
}

pub(crate) fn shader_items(s: &App, mut menu: Menu) -> Menu {
    let disabled = !s.can_start_shader() || s.loading;
    if s.active_shader.is_some() || s.packs.paused_shader.is_some() {
        let action = if s.active_shader.is_some() && !s.camera.is_orthographic() {
            t!("view.shaders.built_in_lighting")
        } else if s.camera.is_orthographic() {
            t!("view.shaders.resume_perspective")
        } else {
            t!("view.shaders.resume")
        };
        menu = menu.item(
            MenuItem::new(action)
                .key("compare-shaders")
                .aria_disabled(disabled)
                .on_select(App::compare_shader),
        );
    }
    if let Some(failed) = &s.packs.failed {
        menu = menu.item(
            MenuItem::new(t!("shaders.retry"))
                .key("retry-shader")
                .description(failed.input.file.name())
                .aria_disabled(disabled)
                .on_select(App::retry_shader),
        );
    }
    let shader_options = s.active_shader().is_some_and(|shader| {
        !shader.options.profiles().is_empty() || !shader.pack.errors.is_empty()
    });
    if !s.is_world() || shader_options || s.packs.failed.is_some() {
        let mut item = MenuItem::new(t!("web_packs.settings"))
            .key("shader-settings")
            .aria_disabled(disabled)
            .on_select(|s: &mut App| s.packs.settings = true);
        if let Some(shader) = s.active_shader() {
            let count = shader.pack.errors.len();
            if count > 0 {
                item = item.description(warning_count(count));
            } else if let Some(name) = shader.options.current_profile(&shader.values) {
                item = item.description(label(&shader.options, "profile", name).as_ref());
            }
        }
        menu = menu.item(item);
    }
    if s.active_shader.is_none()
        && let Some(file) = s
            .selected_shader_file()
            .or_else(|| s.packs.failed.as_ref().map(|failed| &failed.input.file))
    {
        menu = menu.item(
            MenuItem::new(t!("web.shaders.remove"))
                .key("remove-shader")
                .description(file.name())
                .aria_disabled(!s.can_start_shader())
                .on_select(App::clear_shader),
        );
    }
    menu
}

fn warning_count(count: usize) -> String {
    if count == 1 {
        t!("shaders.warning", count = count)
    } else {
        t!("shaders.warnings", count = count)
    }
}

fn heading(kit: &Kit, title: &str) -> El {
    text(title)
        .role("heading")
        .level(3)
        .font(kit.ty.ui_medium)
        .color(kit.c.text_base)
        .wrap()
}

fn schematic_settings(s: &App, kit: &Kit, width: f32) -> El {
    let minute = s.packs.minute.unwrap_or(s.preferences.shader_time);
    let time = format!("{:02}:{:02}", minute / 60, minute % 60);
    let clock = Slider::new("shader-time", minute as f32)
        .label(t!("preferences.world.time"))
        .hide_label()
        .range(0.0..=MAX_SHADER_TIME as f32)
        .step(5.0)
        .keyboard_step(15.0)
        .value_text(time.as_str())
        .width(width)
        .on_change(|s: &mut App, minute, done| {
            if done {
                s.packs.minute = None;
                if s.preferences.shader_time != minute as u32 {
                    let mut next = s.preferences.clone();
                    next.set_shader_time(minute as u32);
                    s.apply_preferences(next);
                }
            } else {
                s.packs.minute = Some(minute as u32);
            }
        })
        .build(kit)
        .description(t!("shaders.time_description"));
    let dimensions = col()
        .key("shader-dimensions")
        .role("radiogroup")
        .label(t!("view.dimension.title"))
        .focus_group()
        .gap(6.0)
        .children(DIMENSIONS.into_iter().map(|dimension| {
            RadioItem::new(dimension_name(dimension), s.dimension() == dimension)
                .key(format!("dimension-{dimension:?}"))
                .on_select(move |s: &mut App| s.choose_dimension(dimension))
                .build(kit)
        }));
    col()
        .gap(8.0)
        .child(
            row()
                .center_y()
                .gap(8.0)
                .child(heading(kit, t!("preferences.world.time")))
                .child(
                    text(time)
                        .font(kit.ty.ui)
                        .color(kit.c.text_muted)
                        .a11y_hidden(),
                ),
        )
        .child(clock)
        .child(heading(kit, t!("view.dimension.title")))
        .child(dimensions)
}

fn settings_dialog(s: &App, kit: &Kit, cx: &Cx<App>, layers: &mut Vec<El>) {
    let mut content = col().w_full().gap(12.0);
    if let Some(failed) = &s.packs.failed {
        content = content
            .child(heading(
                kit,
                &t!("shaders.failed_label", name = failed.input.file.name()),
            ))
            .child(
                text(failed.message.as_str())
                    .role("alert")
                    .font(kit.ty.small)
                    .color(kit.c.danger.fg)
                    .wrap_anywhere(),
            )
            .child(
                Button::new(t!("shaders.retry"))
                    .on_press(App::retry_shader)
                    .build(kit)
                    .key("retry-failed"),
            );
    }
    if !s.is_world() {
        let width = (cx.window_width() - 96.0).clamp(100.0, 300.0);
        content = content.child(schematic_settings(s, kit, width));
    }
    if let Some(shader) = s.active_shader() {
        let profiles = shader.options.profiles();
        if !profiles.is_empty() {
            let current = shader.options.current_profile(&shader.values);
            let choices = col()
                .key("shader-profiles")
                .role("radiogroup")
                .label(t!("shaders.profile"))
                .focus_group()
                .gap(6.0)
                .children(profiles.iter().enumerate().map(|(index, profile)| {
                    let name = label(&shader.options, "profile", &profile.name);
                    RadioItem::new(name.as_ref(), current == Some(profile.name.as_str()))
                        .key(format!("profile-{index}"))
                        .on_select(move |s: &mut App| s.choose_profile(index))
                        .build(kit)
                }));
            content = content
                .child(heading(kit, t!("shaders.profile")))
                .child(choices);
        }
        let errors = &shader.pack.errors;
        if !errors.is_empty() {
            content = content.child(heading(kit, &warning_count(errors.len())));
            // Match the compiler console limits for untrusted GLSL diagnostics.
            content = content.children(errors.iter().take(128).map(|error| {
                text(format!("{:.256}: {:.4096}", error.origin, error.message))
                    .font(kit.ty.small)
                    .color(kit.c.text_muted)
                    .wrap_anywhere()
            }));
        }
    }
    Dialog::new("shader-options", t!("web_packs.settings"))
        .open(true)
        .width(400.0)
        .fit()
        .focus_return("shader-picker-trigger")
        .close_label(t!("web_packs.close"))
        .on_close(|s: &mut App| s.packs.close_dialog())
        .body_padded(true)
        .body_scrollable(true)
        .child(content)
        .build(kit, layers);
}

pub(crate) fn saved_status(s: &App, kit: &Kit, loader: Loader, project: &'static Project) -> El {
    let saved = s
        .recommendations
        .saved(project)
        .expect("saved recommendation");
    if s.recommendations.deleting(project) {
        return Spinner::new()
            .size(16.0)
            .build(kit)
            .role("status")
            .label(t!("web_packs.deleting"));
    }
    let selected = s.selected_project(project);
    let state = if saved.delete_failed {
        t!("web_packs.delete_failed")
    } else if selected {
        t!("web.options.selected")
    } else if saved.persistent {
        t!("web.options.available")
    } else {
        t!("web.options.in_tab")
    };
    let mut actions = row().center_y().gap(4.0).justify_end();
    if !selected {
        actions = actions.child(
            Button::new(t!("web.options.use"))
                .control_size(ControlSize::Large)
                .on_press(move |s: &mut App| s.choose_project(loader, project))
                .build(kit)
                .key(format!("use-{}", project.id))
                .label(t!("packs.textures.use", name = project.title)),
        );
    }
    let remove = IconButton::new(Icon::Delete.glyph())
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Large)
        .label(t!("packs.remove", name = project.title))
        .help(t!("web_packs.delete"))
        .on_press(move |s: &mut App| s.recommendations.confirming_delete = Some(project))
        .build(kit)
        .key(format!("delete-{}", project.id));
    let status = text(state).font(kit.ty.caption()).wrap();
    let status = if saved.delete_failed {
        status.role("alert").color(kit.c.danger.fg)
    } else {
        let status = status.role("status").color(kit.c.success.fg);
        if selected {
            status.label(t!("packs.download.selected_name", name = project.title))
        } else {
            status
        }
    };
    col()
        .gap(4.0)
        .max_w(114.0)
        .child(status)
        .child(actions.child(remove))
}

fn delete_dialog(kit: &Kit, project: &'static Project, layers: &mut Vec<El>) {
    let cancel = |s: &mut App| s.recommendations.confirming_delete = None;
    let actions = row()
        .justify_end()
        .gap(8.0)
        .child(
            Button::new(t!("shaders.cancel"))
                .on_press(cancel)
                .build(kit)
                .key("cancel-delete-pack")
                .autofocus(),
        )
        .child(
            Button::new(t!("shaders.remove"))
                .variant(ButtonVariant::Danger)
                .on_press(|s: &mut App| {
                    s.recommendations
                        .delete_confirmed(s.wake.as_ref().expect("viewer installed"));
                })
                .build(kit)
                .key("confirm-delete-pack"),
        );
    Dialog::alert(
        "delete-pack",
        t!("shaders.remove_title", name = project.title),
    )
    .open(true)
    .fit()
    .description(t!("web_packs.delete_description"))
    .close_button(false)
    .focus_return(format!("delete-{}", project.id))
    .on_close(cancel)
    .footer(actions)
    .build(kit, layers);
}

pub(crate) fn dialogs(s: &App, kit: &Kit, cx: &Cx<App>, layers: &mut Vec<El>) {
    if let Some(project) = s.recommendations.confirming_delete {
        delete_dialog(kit, project, layers);
    } else if s.packs.settings {
        settings_dialog(s, kit, cx, layers);
    }
}
