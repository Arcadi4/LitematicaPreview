//! Settings rows shared by the desktop preferences page and the browser dialog.

use rune::{Align, El, col, el, row, text};
use rune_kit::{ControlSize, Divider, Kit, SegmentedControl, Slider, Switch};

use crate::app::App;
use crate::i18n::Language;
use crate::preferences::{
    MAX_FOV_DEGREES, MAX_SENSITIVITY, MIN_FOV_DEGREES, MIN_SENSITIVITY, Preferences, Theme,
    WorldSettings,
};

/// Group titles and notes share the rows' text inset.
const ROW_INSET: f32 = if cfg!(target_arch = "wasm32") {
    10.0
} else {
    14.0
};
/// A slider's track length, knob included.
pub(crate) const SLIDER_WIDTH: f32 = 168.0;
pub(crate) const TIME_KEY_STEP: i32 = 15;
pub(crate) const TIME_DRAG_STEP: u32 = 5;

pub(crate) fn time_label() -> &'static str {
    t!("preferences.world.time")
}

pub(crate) fn world_time_description() -> &'static str {
    t!("preferences.world.time_description")
}

/// Desktop sliders preview in place and queue a save on release (or cancellation).
#[cfg(not(target_arch = "wasm32"))]
fn change(s: &mut App, done: bool, edit: impl FnOnce(&mut Preferences)) {
    let language = s.preferences.language;
    edit(&mut s.preferences);
    if s.preferences.language != language {
        s.apply_language();
    }
    if done {
        s.save_preferences();
    }
}

/// The browser compares old and new preferences to update the current view and collection.
#[cfg(target_arch = "wasm32")]
pub(crate) fn change(s: &mut App, _done: bool, edit: impl FnOnce(&mut Preferences)) {
    let mut next = s.preferences.clone();
    edit(&mut next);
    s.apply_preferences(next);
}

/// Snapped slider positions can repeat across many pointer moves. Only desktop needs
/// the final callback when the value is unchanged, to commit the live preview.
pub(crate) fn slide<T: PartialEq>(
    s: &mut App,
    done: bool,
    current: T,
    value: T,
    set: fn(&mut Preferences, T),
) {
    if current != value || (done && cfg!(not(target_arch = "wasm32"))) {
        change(s, done, |p| set(p, value));
    }
}

/// Rows on one outlined surface, ruled apart, under an optional title and over an optional note.
pub(crate) fn group(
    k: &Kit,
    key: &str,
    title: Option<&str>,
    rows: Vec<El>,
    note: Option<El>,
) -> El {
    let mut surface = col()
        .key("rows")
        .w_full()
        .radius(k.radius.lg)
        .border(1.0, k.c.border_base);
    for (index, entry) in rows.into_iter().enumerate() {
        if index > 0 {
            surface = surface.child(
                el().key(format!("rule-{index}"))
                    .w_full()
                    .px(ROW_INSET)
                    .child(Divider::horizontal().build(k)),
            );
        }
        surface = surface.child(entry);
    }
    let mut group = col().key(key).role("group").w_full().gap(8.0);
    if let Some(title) = title {
        group = group.label(title).child(
            text(title)
                .key("title")
                .role("heading")
                .level(2)
                .px(ROW_INSET)
                .font(k.ty.small_medium)
                .color(k.c.text_muted),
        );
    }
    group.child(surface).children(note)
}

pub(crate) fn note(k: &Kit, copy: &str) -> El {
    text(copy)
        .key("note")
        .w_full()
        .px(ROW_INSET)
        .font(k.ty.caption())
        .color(k.c.text_muted)
        .wrap()
}

pub(crate) fn copy(k: &Kit, label: &str, description: Option<&str>) -> El {
    let mut copy = col().key("copy").gap(2.0).child(
        text(label)
            .key("label")
            .font(k.ty.ui)
            .color(k.c.text_base)
            .wrap(),
    );
    if let Some(description) = description {
        copy = copy.child(
            text(description)
                .key("description")
                .font(k.ty.caption())
                .color(k.c.text_muted)
                .wrap(),
        );
    }
    copy
}

pub(crate) fn setting_row(key: &str, copy: El, control: Option<El>) -> El {
    row()
        .key(format!("setting-{key}"))
        .w_full()
        .min_h(44.0)
        .px(ROW_INSET)
        .py(8.0)
        .flex_wrap()
        .gaps(8.0, 24.0)
        .center_y()
        .child(copy.grow(1.0).flex_basis(184.0).min_w(0.0))
        .children(control)
}

/// The visible copy is hidden from accessibility because the control owns its name and description.
pub(crate) fn setting(
    k: &Kit,
    key: &str,
    label: &str,
    description: Option<&str>,
    control: El,
) -> El {
    setting_row(
        key,
        copy(k, label, description).a11y_hidden(),
        Some(control),
    )
}

pub(crate) fn toggle_setting(
    k: &Kit,
    key: &str,
    label: &str,
    description: &str,
    checked: bool,
    toggle: impl Fn(&mut App) + 'static,
) -> El {
    // Rune's compact switch uses layer_04 for the off track. In the neutral light
    // theme it is white, just like the knob and the settings surface.
    let mut switch_kit;
    let track = if !checked && !k.dark {
        switch_kit = k.clone();
        switch_kit.c.layer_04 = k.c.icon_muted;
        &switch_kit
    } else {
        k
    };
    let control = Switch::new(checked)
        .label(label)
        .hide_label()
        .on_toggle(toggle)
        .build(track)
        .description(description);
    setting(k, key, label, Some(description), control)
}

pub(crate) fn choice<T: Copy + PartialEq + 'static, const N: usize>(
    k: &Kit,
    key: &str,
    label: &str,
    current: T,
    options: [(&str, T); N],
    set: fn(&mut Preferences, T),
) -> El {
    let selected = options.iter().position(|&(_, value)| value == current);
    let names = options.map(|(name, _)| name);
    let values = options.map(|(_, value)| value);
    let mut control = SegmentedControl::new(&names, selected)
        .key(key)
        .label(label);
    if k.touch_controls() {
        control = control.segment_size(264.0 / N as f32, 44.0);
    }
    control
        .width(Some(264.0))
        .on_pick(move |s: &mut App, index, _| {
            if Some(index) != selected {
                change(s, true, |next| set(next, values[index]));
            }
        })
        .build(k)
}

pub(crate) fn theme(s: &App, k: &Kit) -> El {
    choice(
        k,
        "theme",
        t!("preferences.appearance.theme"),
        s.preferences.theme,
        [
            (t!("preferences.appearance.system"), Theme::System),
            (t!("preferences.appearance.light"), Theme::Light),
            (t!("preferences.appearance.dark"), Theme::Dark),
        ],
        Preferences::set_theme,
    )
    .description(t!("preferences.appearance.theme_description"))
}

pub(crate) fn language(s: &App, k: &Kit) -> El {
    choice(
        k,
        "language",
        t!("preferences.appearance.language"),
        s.preferences.language,
        [
            (t!("preferences.appearance.system"), Language::System),
            (t!("preferences.appearance.english"), Language::English),
            (
                t!("preferences.appearance.simplified_chinese"),
                Language::SimplifiedChinese,
            ),
        ],
        |p, language| p.language = language,
    )
}

pub(crate) fn camera(s: &App, k: &Kit, title: &str) -> El {
    let invert_mouse = toggle_setting(
        k,
        "invert-mouse",
        t!("preferences.controls.invert_mouse"),
        t!("preferences.controls.invert_mouse_description"),
        s.preferences.invert_mouse,
        |s| change(s, true, |p| p.set_invert_mouse(!p.invert_mouse)),
    );
    let invert_scroll = toggle_setting(
        k,
        "invert-scroll",
        t!("preferences.controls.invert_scroll"),
        t!("preferences.controls.invert_scroll_description"),
        s.preferences.invert_scroll,
        |s| change(s, true, |p| p.set_invert_scroll(!p.invert_scroll)),
    );
    group(
        k,
        "controls-camera",
        Some(title),
        vec![
            invert_mouse,
            invert_scroll,
            sensitivity_setting(k, s.preferences.sensitivity),
            fov_setting(k, s.preferences.fov),
        ],
        None,
    )
}

pub(crate) fn slider(k: &Kit, key: &str, value: f32, label: &str, readout: &str) -> Slider {
    let track = Slider::new(key, value)
        .label(label)
        .hide_label()
        .value_text(readout)
        .width(SLIDER_WIDTH);
    if k.touch_controls() {
        track.control_size(ControlSize::ExtraLarge)
    } else {
        track
    }
}

fn fov_setting(k: &Kit, fov: f32) -> El {
    let label = t!("preferences.controls.fov");
    let description = t!("preferences.controls.fov_description");
    let readout = format!("{fov:.0}°");
    let track = slider(k, "slider-fov", fov, label, &readout)
        .range(MIN_FOV_DEGREES..=MAX_FOV_DEGREES)
        .step(1.0)
        .keyboard_step(1.0)
        .on_change(|s: &mut App, value, done| {
            slide(s, done, s.preferences.fov, value, Preferences::set_fov);
        })
        .build(k)
        .description(description);
    setting(
        k,
        "fov",
        label,
        Some(description),
        with_readout(k, track, &readout),
    )
}

/// Equal travel doubles the multiplier. Keyboard and accessibility actions still operate in
/// multiplier units, not fractions of the logarithmic track.
fn sensitivity_setting(k: &Kit, value: f32) -> El {
    const STEP: f32 = 0.05;
    const RATIO: f32 = MAX_SENSITIVITY / MIN_SENSITIVITY;
    let label = t!("preferences.controls.sensitivity");
    let description = t!("preferences.controls.sensitivity_description");
    let position = (value / MIN_SENSITIVITY).ln() / RATIO.ln();
    let readout = format!("{:.0}%", value * 100.0);
    let track = slider(k, "slider-sensitivity", position, label, &readout)
        .on_change(|s: &mut App, position, done| {
            set_sensitivity(s, MIN_SENSITIVITY * RATIO.powf(position), done);
        })
        .build(k)
        .description(description)
        .range_value(
            f64::from(value),
            f64::from(MIN_SENSITIVITY),
            f64::from(MAX_SENSITIVITY),
        )
        .range_step(f64::from(STEP))
        .on_step(|s: &mut App, steps, _| {
            set_sensitivity(s, s.preferences.sensitivity + steps as f32 * STEP, true);
        })
        .on_set_value(|s: &mut App, value, _| set_sensitivity(s, value as f32, true));
    setting(
        k,
        "sensitivity",
        label,
        Some(description),
        with_readout(k, track, &readout),
    )
}

fn set_sensitivity(s: &mut App, value: f32, done: bool) {
    slide(
        s,
        done,
        s.preferences.sensitivity,
        (value * 100.0).round() / 100.0,
        Preferences::set_sensitivity,
    );
}

pub(crate) fn render_distance_setting(k: &Kit, world: &WorldSettings) -> El {
    const MIN: f32 = WorldSettings::MIN_DISTANCE as f32;
    const MAX: f32 = WorldSettings::MAX_DISTANCE as f32;
    const RATIO: f32 = MAX / MIN;
    let label = t!("preferences.world.distance");
    let distance = world.render_distance;
    let position = (distance as f32 / MIN).ln() / RATIO.ln();
    let readout = t!("preferences.world.chunks", distance = distance);
    let description = t!(
        "preferences.world.distance_description",
        blocks = distance * WorldSettings::COLUMN_BLOCKS
    );
    let track = slider(k, "slider-world-render-distance", position, label, &readout)
        .on_change(|s: &mut App, position, done| {
            let chunks = (MIN * RATIO.powf(position)).round() as u32;
            slide(
                s,
                done,
                s.preferences.world.render_distance,
                chunks,
                Preferences::set_world_distance,
            );
        })
        .build(k)
        .description(description.as_str())
        .range_value(f64::from(distance), f64::from(MIN), f64::from(MAX))
        .range_step(1.0)
        .on_step(|s: &mut App, steps, _| {
            change(s, true, |p| {
                p.set_world_distance(p.world.render_distance.saturating_add_signed(steps));
            });
        })
        .on_set_value(|s: &mut App, value, _| {
            change(s, true, |p| p.set_world_distance(value.round() as u32));
        });
    setting(
        k,
        "world-render-distance",
        label,
        Some(&description),
        with_readout_width(k, track, &readout, 88.0),
    )
}

pub(crate) fn with_readout(kit: &Kit, slider: El, readout: &str) -> El {
    with_readout_width(kit, slider, readout, 72.0)
}

fn with_readout_width(kit: &Kit, slider: El, readout: &str, min_width: f32) -> El {
    row().gap(12.0).center_y().child(slider).child(
        text(readout)
            .key("readout")
            // Reserve the widest value so the track stays still while dragging.
            .min_w(min_width)
            .max_w(120.0)
            .truncate()
            .align(Align::End)
            .font(kit.ty.ui.features("'tnum' 1"))
            .color(kit.c.text_muted)
            .a11y_hidden(),
    )
}
