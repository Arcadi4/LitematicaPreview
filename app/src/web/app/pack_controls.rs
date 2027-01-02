//! Pack selections belong to this tab. A cached ZIP, a selection and the pack
//! installed on the displayed scene have separate lifetimes.

use litematica_shaderpack::options::Values;
use litematica_shaderpack::source::World;
use rune::{El, Tx, col, text};
use rune_kit::{Button, Dialog, Kit, Menu, MenuItem, Select, SelectOption, SelectState};
use web_sys::File;

use super::{App, Change, LocalFile, Modal};
use crate::modrinth::{Loader, Project};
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
}

impl Default for State {
    fn default() -> Self {
        Self {
            dimension: World::Overworld,
            paused_texture: None,
            paused_shader: None,
            deferred: None,
            failed: None,
        }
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

    pub(crate) fn select_dimension(&mut self, dimension: World, _tx: &mut Tx) {
        if self.is_world() || self.dimension() == dimension {
            return;
        }
        let shader = self.active_shader.take();
        self.release_unused_shader();
        self.packs.dimension = dimension;
        self.refresh_lighting();
        if let Some(shader) = shader {
            self.restoring_shader = true;
            self.reuse_shader(shader);
        }
    }

    fn choose_profile(&mut self, name: &str, _tx: &mut Tx) {
        let Some(shader) = self.active_shader() else {
            return;
        };
        let Some(profile) = shader.options.profiles().iter().find(|p| p.name == name) else {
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
    if shader_options || s.packs.failed.is_some() {
        let mut item = MenuItem::new(t!("web_packs.settings"))
            .key("shader-settings")
            .aria_disabled(disabled)
            .on_select(|s: &mut App| s.modal = Some(Modal::Shader(Default::default())));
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

pub(crate) fn settings_dialog(s: &App, kit: &Kit, profiles: &SelectState, layers: &mut Vec<El>) {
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
    if let Some(shader) = s.active_shader() {
        if !shader.options.profiles().is_empty() {
            let current = shader.options.current_profile(&shader.values);
            let choices = shader.options.profiles().iter().map(|profile| {
                SelectOption::new(
                    profile.name.as_str(),
                    label(&shader.options, "profile", &profile.name).as_ref(),
                )
            });
            let choices = Select::options("shader-profile", choices)
                .label(t!("shaders.profile"))
                .current_label(current.is_none().then(|| t!("shaders.custom")))
                .current(current)
                .open_state(profiles, |s: &mut App| {
                    let Some(Modal::Shader(profiles)) = &mut s.modal else {
                        unreachable!()
                    };
                    profiles
                })
                .on_choose(App::choose_profile)
                .build(kit, layers);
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
        .on_close(App::close_modal)
        .body_padded(true)
        .body_scrollable(true)
        .child(content)
        .build(kit, layers);
}
