use std::borrow::Cow;

use litematica_shaderpack::options::{OptionEntry, OptionKind, Options, ScreenItem, Values};
use litematica_shaderpack::types::PackError;
use rune::{El, Tx, col, icon, row, text};
use rune_kit::{
    Button, ButtonVariant, Collapsible, ControlSize, IconButton, IconButtonVariant, Kit, Select,
    SelectOption, SelectState,
};

use crate::app::App;
use crate::ui::icons::Icon;
use crate::ui::motion;
use crate::ui::preference_controls::{group, note, setting_row, slider, switch, with_readout};

/// Seconds without another option change before the pack loads again.
pub(crate) const OPTION_DELAY: f64 = 0.4;
const OPTIONS_HEADER: &str = "shader-options-header";

#[derive(Default)]
pub(crate) struct Editor {
    confirm_reset: bool,
    /// Sub-screens opened from the main one, innermost last.
    path: Vec<String>,
    /// The open screen was reached from the one above it.
    deeper: bool,
    warnings_open: bool,
    profiles: SelectState,
    /// The option whose values are listed.
    choosing: Option<String>,
    /// The option slider under the pointer and the index it shows.
    sliding: Option<(String, usize)>,
}

impl Editor {
    /// Leave the screen without losing the user's place in this pack.
    pub(crate) fn close(&mut self) {
        self.confirm_reset = false;
        self.profiles.close();
        self.choosing = None;
        self.sliding = None;
    }
}

/// Values that equal the default are stored as absent.
fn stored<'a>(entry: &OptionEntry, value: &'a str) -> Option<&'a str> {
    (value != entry.default_value()).then_some(value)
}

fn set_override(values: &mut Values, name: &str, value: Option<&str>) {
    if let Some(value) = value {
        values.insert(name.to_owned(), value.to_owned());
    } else {
        values.remove(name);
    }
}

impl App {
    pub(crate) fn set_shader_option(&mut self, name: &str, value: &str, tx: &mut Tx) {
        let Some(entry) = self
            .shader_options()
            .and_then(|options| options.entry(name))
        else {
            return;
        };
        if entry.value(self.shader_values()) != value {
            let value = stored(entry, value);
            self.shader_editor.confirm_reset = false;
            self.set_shader_override(name, value, tx);
        }
    }

    // The browser queues a complete snapshot. Desktop writes just the changed key.
    #[cfg(target_arch = "wasm32")]
    fn set_shader_override(&mut self, name: &str, value: Option<&str>, tx: &mut Tx) {
        let mut values = self.shader_values().clone();
        set_override(&mut values, name, value);
        self.set_shader_values(values, tx);
    }

    /// Show the pending value during a drag, without scheduling a compile until release.
    fn slide_shader_option(&mut self, name: &str, index: usize, done: bool, tx: &mut Tx) {
        let sliding = &mut self.shader_editor.sliding;
        if !done {
            match sliding {
                Some((target, current)) if target == name => *current = index,
                _ => *sliding = Some((name.to_owned(), index)),
            }
            return;
        }
        *sliding = None;
        if let Some(entry) = self
            .shader_options()
            .and_then(|options| options.entry(name))
            && let OptionKind::Value { allowed, .. } = &entry.kind
            && let Some(value) = allowed.get(index).cloned()
        {
            self.set_shader_option(name, &value, tx);
        }
    }

    /// Options the profile does not name keep their values.
    pub(crate) fn apply_shader_profile(&mut self, name: &str, tx: &mut Tx) {
        let Some(options) = self.shader_options() else {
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
            if let Some(entry) = options.entry(name) {
                set_override(&mut values, name, stored(entry, value));
            }
        }
        self.shader_editor.confirm_reset = false;
        self.set_shader_values(values, tx);
    }
}

pub(crate) fn warning_count(count: usize) -> String {
    if count == 1 {
        t!("shaders.warning", count = count)
    } else {
        t!("shaders.warnings", count = count)
    }
}

pub(crate) fn warnings(s: &App, kit: &Kit, warnings: &[PackError]) -> Option<El> {
    if warnings.is_empty() {
        return None;
    }
    let open = s.shader_editor.warnings_open;
    let mut list = Collapsible::new(warning_count(warnings.len()), open)
        .key("shader-warnings")
        .arrow_always()
        .on_toggle(|s: &mut App| {
            s.shader_editor.warnings_open = !s.shader_editor.warnings_open;
        });
    if open {
        // Match the browser compiler's console limits for untrusted GLSL diagnostics.
        #[cfg(target_arch = "wasm32")]
        let warnings = &warnings[..warnings.len().min(128)];
        for warning in warnings {
            let message = if cfg!(target_arch = "wasm32") {
                format!("{:.256}: {:.4096}", warning.origin, warning.message)
            } else {
                warning.to_string()
            };
            list = list.child(
                text(message)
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

/// `kind` is `option`, `screen` or `profile`.
pub(crate) fn label<'a>(options: &'a Options, kind: &str, name: &'a str) -> Cow<'a, str> {
    translation(options, &format!("{kind}.{name}"))
        .filter(|text| !text.trim().is_empty())
        .unwrap_or(Cow::Borrowed(name))
}

fn translation<'a>(options: &'a Options, key: &str) -> Option<Cow<'a, str>> {
    let text = if crate::i18n::is_chinese() {
        options.label_in("zh_cn", key)
    } else {
        options.label(key)
    };
    text.map(plain)
}

/// Removes Minecraft formatting codes from pack text.
fn plain(text: &str) -> Cow<'_, str> {
    if !text.contains('§') {
        return Cow::Borrowed(text);
    }
    let mut plain = String::with_capacity(text.len());
    let mut characters = text.chars();
    while let Some(character) = characters.next() {
        if character == '§' {
            characters.next();
        } else {
            plain.push(character);
        }
    }
    Cow::Owned(plain)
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
        .instant_changes()
        .role("navigation")
        .label(t!("shaders.option_screens"))
        .grow(1.0)
        .flex_basis(184.0)
        .flex_wrap()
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
                    .press_on_return()
                    .focus_ring(2.0, 0.0, kit.c.border_focus)
                    .label(title)
                    .on_press(move |s: &mut App, tx: &mut Tx| {
                        let editor = &mut s.shader_editor;
                        let key = format!("setting-screen-{}", editor.path[depth]);
                        editor.close();
                        editor.path.truncate(depth);
                        editor.deeper = false;
                        tx.scroll_into_view(&key);
                        tx.focus(key, tx.by_keys());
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

pub(crate) fn options(s: &App, kit: &Kit, layers: &mut Vec<El>) -> Option<El> {
    let options = s.shader_options()?;
    let path = &s.shader_editor.path;
    let name = path.last().map_or("", String::as_str);
    let screen = options.screens().get(name)?;
    let header = row()
        .key(OPTIONS_HEADER)
        .w_full()
        .min_h(28.0)
        .flex_wrap()
        .gap(8.0)
        .center_y()
        .child(breadcrumb(kit, options, path))
        .child(reset_all(s, kit));

    let mut rows = Vec::with_capacity(screen.items.len());
    let mut controls = Controls {
        kit,
        options,
        editor: &s.shader_editor,
        values: s.shader_values(),
        layers,
    };
    if name.is_empty()
        && !options
            .screens()
            .values()
            .any(|screen| screen.items.contains(&ScreenItem::Profile))
    {
        rows.extend(controls.profile());
    }
    for item in &screen.items {
        match item {
            ScreenItem::Option(name) => {
                rows.extend(options.entry(name).map(|entry| controls.option(entry)));
            }
            ScreenItem::Screen(name) => rows.push(screen_row(kit, options, name)),
            ScreenItem::Profile => rows.extend(controls.profile()),
            ScreenItem::Rest => rows.extend(options.rest().map(|entry| controls.option(entry))),
            ScreenItem::Empty => {}
        }
    }
    let body = if rows.is_empty() {
        note(kit, t!("shaders.no_options"))
    } else {
        group(kit, &format!("shader-screen-{name}"), None, rows, None)
    }
    .transition(motion::screen(s.shader_editor.deeper));
    Some(col().w_full().gap(8.0).child(header).child(body))
}

/// Asks once more before it resets, as the preferences do.
fn reset_all(s: &App, kit: &Kit) -> El {
    let button = if s.shader_editor.confirm_reset {
        Button::new(t!("shaders.confirm"))
            .variant(ButtonVariant::Danger)
            .on_press(|s: &mut App, tx: &mut Tx| {
                s.shader_editor.confirm_reset = false;
                s.set_shader_values(Values::new(), tx);
            })
    } else {
        Button::new(t!("shaders.reset_all"))
            .variant(ButtonVariant::GhostMuted)
            .disabled(s.shader_values().is_empty())
            .on_press(|s: &mut App| s.shader_editor.confirm_reset = true)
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
    let link = setting(kit, &format!("screen-{name}"), &label, arrow).radius(kit.radius.lg);
    kit.interactive(link)
        .role("button")
        .focusable(true)
        .press_on_return()
        .focus_ring(2.0, -2.0, kit.c.border_focus)
        .label(label.as_ref())
        .description(tooltip.as_ref())
        .help(tooltip.as_ref())
        .on_press(move |s: &mut App, tx: &mut Tx| {
            let editor = &mut s.shader_editor;
            editor.close();
            let parent = editor.path.len();
            editor.path.push(target.clone());
            editor.deeper = true;
            tx.scroll_into_view(OPTIONS_HEADER);
            tx.focus(format!("shader-options-up-{parent}"), tx.by_keys());
        })
}

fn setting(kit: &Kit, key: &str, label: &str, control: El) -> El {
    // A raw GLSL identifier may have no word boundaries at all.
    let copy = text(label)
        .font(kit.ty.ui)
        .color(kit.c.text_base)
        .wrap_anywhere()
        .a11y_hidden();
    setting_row(key, copy, Some(control)).justify_end()
}

struct Controls<'a> {
    kit: &'a Kit,
    options: &'a Options,
    editor: &'a Editor,
    values: &'a Values,
    layers: &'a mut Vec<El>,
}

impl Controls<'_> {
    fn select(&mut self, select: Select) -> El {
        select
            .press_on_return(true)
            .popup_autofocus(true)
            .build(self.kit, self.layers)
            .shrink()
            .min_w(0.0)
    }

    fn profile(&mut self) -> Option<El> {
        let options = self.options;
        if options.profiles().is_empty() {
            return None;
        }
        let choices = options.profiles().iter().map(|profile| {
            SelectOption::new(
                profile.name.as_str(),
                label(options, "profile", &profile.name).as_ref(),
            )
        });
        let current = options.current_profile(self.values);
        let select = Select::options("shader-profile", choices)
            .label(t!("shaders.profile"))
            .current_label(current.is_none().then(|| t!("shaders.custom")))
            .current(current)
            .open_state(&self.editor.profiles, |s: &mut App| {
                &mut s.shader_editor.profiles
            })
            .on_choose(App::apply_shader_profile);
        let control = self.select(select);
        let tooltip = translation(options, "profile.comment").unwrap_or_default();
        Some(
            setting(self.kit, "shader-profile", t!("shaders.profile"), control)
                .help(tooltip.as_ref()),
        )
    }

    fn option(&mut self, entry: &OptionEntry) -> El {
        let (kit, options) = (self.kit, self.options);
        let label = label(options, "option", &entry.name);
        let tooltip = translation(options, &format!("option.{}.comment", entry.name))
            .unwrap_or_else(|| plain(&entry.comment));
        let value = entry.value(self.values);
        let control = match &entry.kind {
            OptionKind::Bool { .. } => {
                let name = entry.name.clone();
                let on = value == "true";
                switch(kit, &label, on, move |s, tx| {
                    s.set_shader_option(&name, if on { "false" } else { "true" }, tx);
                })
            }
            OptionKind::Value { allowed, .. } => {
                if allowed.len() > 1 && options.sliders().contains(&entry.name) {
                    self.slider(&entry.name, &label, allowed, value)
                } else {
                    self.dropdown(&entry.name, &label, allowed, value)
                }
            }
        }
        .description(tooltip.as_ref());
        let side = if kit.touch_controls() { 44.0 } else { 20.0 };
        let reset = (value != entry.default_value()).then(|| {
            let name = entry.name.clone();
            let default = entry.default_value().to_owned();
            IconButton::new(Icon::Refresh.glyph())
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .side(side)
                .label(t!("shaders.reset_label", label = &label))
                .help(t!("shaders.reset_help"))
                .on_press(move |s: &mut App, tx: &mut Tx| s.set_shader_option(&name, &default, tx))
                .build(kit)
                .key("reset")
                .transition(motion::swap())
        });
        let control = row()
            .gap(8.0)
            .center_y()
            .shrink()
            .min_w(0.0)
            .child(row().size(side, side).mount_whole().children(reset))
            .child(control);
        setting(kit, &entry.name, &label, control).help(tooltip.as_ref())
    }

    fn slider(&self, name: &str, label: &str, allowed: &[String], value: &str) -> El {
        let index = match &self.editor.sliding {
            Some((sliding, index)) if sliding == name => *index,
            _ => allowed
                .iter()
                .position(|entry| entry == value)
                .expect("the value in effect is allowed"),
        };
        let readout = value_label(self.options, name, &allowed[index]);
        let target = name.to_owned();
        let key = format!("shader-option-{name}");
        let slider = slider(self.kit, &key, index as f32, label, &readout)
            .range(0.0..=(allowed.len() - 1) as f32)
            .step(1.0)
            .on_change_tx(move |s: &mut App, index, done, tx: &mut Tx| {
                s.slide_shader_option(&target, index as usize, done, tx);
            })
            .build(self.kit)
            .shrink();
        with_readout(self.kit, slider, &readout).shrink().min_w(0.0)
    }

    fn dropdown(&mut self, name: &str, label: &str, allowed: &[String], value: &str) -> El {
        let choices = allowed
            .iter()
            .map(|value| SelectOption::new(value.as_str(), value_label(self.options, name, value)));
        let open = self.editor.choosing.as_deref() == Some(name);
        let (toggled, chosen) = (name.to_owned(), name.to_owned());
        let select = Select::options(format!("shader-option-{name}"), choices)
            .label(label)
            .current(Some(value))
            .disabled(allowed.len() < 2)
            .open(open)
            .on_toggle(move |s: &mut App| {
                s.shader_editor.choosing = (!open).then(|| toggled.clone());
            })
            .on_close(|s: &mut App| s.shader_editor.choosing = None)
            .on_choose(move |s: &mut App, value: &str, tx: &mut Tx| {
                s.shader_editor.choosing = None;
                s.set_shader_option(&chosen, value, tx);
            });
        self.select(select)
    }
}
