//! Browser preferences use the same controls as desktop, without its live preview panes.

use rune::{Cx, El, ScrollSpec, col, row};
use rune_kit::{Button, ButtonVariant, ControlSize, Dialog, IconButton, IconButtonVariant, Kit};

use crate::app::App;
use crate::icons::Icon;
use crate::preference_controls::{
    TIME_DRAG_STEP, TIME_KEY_STEP, camera, change, choice, group, language, note,
    render_distance_setting, setting, slide, slider, theme, time_label, toggle_setting,
    with_readout, world_time_description,
};
use crate::preferences::{Preferences, WorldBackground, WorldSettings};
use crate::render::scene::ColumnTransition;

#[derive(Default, PartialEq, Eq)]
pub(crate) enum State {
    #[default]
    Closed,
    Open,
    ConfirmReset,
}

impl State {
    pub(crate) fn is_open(&self) -> bool {
        *self != Self::Closed
    }

    pub(crate) fn close(&mut self) {
        *self = Self::Closed;
    }

    pub(crate) fn escape(&mut self) {
        if *self == Self::ConfirmReset {
            *self = Self::Open;
        } else {
            self.close();
        }
    }
}

pub(crate) fn trigger(s: &App, kit: &Kit, _layers: &mut Vec<El>) -> El {
    IconButton::new(Icon::Settings.glyph())
        .variant(IconButtonVariant::GhostMuted)
        .control_size(if s.info.is_some() {
            ControlSize::Small
        } else {
            ControlSize::Large
        })
        .label(t!("view.preferences"))
        .help(t!("view.open_preferences"))
        .expanded(s.settings.is_open())
        .on_press(|s: &mut App| s.settings = State::Open)
        .build(kit)
        .key("settings-trigger")
}

pub(crate) fn dialog(s: &App, kit: &Kit, cx: &Cx<App>, layers: &mut Vec<El>) {
    if !s.settings.is_open() {
        return;
    }
    // Leave room for the distance slider and its readout even at 320 points.
    let narrow = cx.window_width() < 400.0;
    let body = col()
        .key("settings-scroll")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(
            col()
                .w_full()
                .gap(20.0)
                .px(if narrow { 6.0 } else { 16.0 })
                .pb(16.0)
                .child(appearance(s, kit))
                .child(camera(s, kit, t!("preferences.section.controls")))
                .child(world(s, kit))
                .child(projections(s, kit))
                .child(
                    Button::new(t!("preferences.reset.all"))
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Large)
                        .on_press(|s: &mut App| s.settings = State::ConfirmReset)
                        .build(kit)
                        .key("reset-settings"),
                ),
        );
    Dialog::new("settings", t!("view.preferences"))
        .open(true)
        .width(560.0)
        .height(640.0)
        .layer_margin(if narrow { 4.0 } else { 16.0 })
        .focus_return("settings-trigger")
        .close_label(t!("web_settings.close"))
        .on_close(|s: &mut App| s.settings.close())
        .child(kit.scroll_bar(body))
        .build(kit, layers);
    if s.settings == State::ConfirmReset {
        reset_dialog(kit, layers);
    }
}

fn reset_dialog(kit: &Kit, layers: &mut Vec<El>) {
    let cancel = |s: &mut App| s.settings.escape();
    let actions = row()
        .gap(8.0)
        .child(
            Button::new(t!("preferences.reset.cancel"))
                .on_press(cancel)
                .build(kit)
                .key("cancel-reset-settings")
                .autofocus(),
        )
        .child(
            Button::new(t!("preferences.reset.confirm"))
                .variant(ButtonVariant::Danger)
                .on_press(|s: &mut App| {
                    s.settings = State::Open;
                    s.apply_preferences(Preferences::default());
                })
                .build(kit)
                .key("confirm-reset-settings"),
        );
    Dialog::alert("reset-all", t!("preferences.reset.title"))
        .open(true)
        .description(t!("web_settings.reset_description"))
        .fit()
        .close_button(false)
        .focus_return("reset-settings")
        .on_close(cancel)
        .footer(actions)
        .build(kit, layers);
}

fn appearance(s: &App, kit: &Kit) -> El {
    group(
        kit,
        "appearance",
        Some(t!("preferences.section.appearance")),
        vec![
            setting(
                kit,
                "theme",
                t!("preferences.appearance.theme"),
                None,
                theme(s, kit),
            ),
            setting(
                kit,
                "language",
                t!("preferences.appearance.language"),
                None,
                language(s, kit),
            ),
        ],
        None,
    )
}

fn projections(s: &App, kit: &Kit) -> El {
    let projection = |key: &str, label: &str, ortho, set: fn(&mut Preferences, bool)| {
        let control = choice(
            kit,
            key,
            label,
            ortho,
            [
                (t!("preferences.projection.orthographic"), true),
                (t!("preferences.projection.perspective"), false),
            ],
            set,
        );
        setting(kit, key, label, None, control)
    };
    let mut rows = vec![projection(
        "schematic-projection",
        t!("preferences.controls.projection"),
        s.preferences.schematic_orthographic,
        |p: &mut Preferences, ortho| p.schematic_orthographic = ortho,
    )];
    if s.preferences.world.enabled {
        rows.push(projection(
            "world-projection",
            t!("preferences.world.projection"),
            s.preferences.world_orthographic,
            |p, ortho| p.world_orthographic = ortho,
        ));
    }
    group(
        kit,
        "projection",
        Some(t!("view.camera.projection")),
        rows,
        Some(note(kit, t!("preferences.projection.note"))),
    )
}

fn world(s: &App, kit: &Kit) -> El {
    let world = &s.preferences.world;
    let mut rows = vec![toggle_setting(
        kit,
        "world-streaming",
        t!("preferences.world.enable"),
        t!("preferences.world.enable_description"),
        world.enabled,
        |s| change(s, true, |p| p.set_world_enabled(!p.world.enabled)),
    )];
    if world.enabled {
        rows.extend([
            render_distance_setting(kit, world),
            toggle_setting(
                kit,
                "world-fog",
                t!("preferences.world.fog"),
                t!("preferences.world.fog_description"),
                world.fog,
                |s| change(s, true, |p| p.world.fog = !p.world.fog),
            ),
            toggle_setting(
                kit,
                "highlight-cut",
                t!("view.options.highlight_cut"),
                t!("web_settings.highlight_cut"),
                world.highlight_cut,
                |s| change(s, true, |p| p.world.highlight_cut = !p.world.highlight_cut),
            ),
            time(kit, world.sun_minute),
            background(kit, world.background),
            transitions(kit, world.transition, s.reduced_motion.get()),
        ]);
    }
    group(
        kit,
        "world",
        Some(t!("preferences.section.world_previews")),
        rows,
        None,
    )
}

fn time(kit: &Kit, minute: u32) -> El {
    let label = time_label();
    let description = world_time_description();
    let readout = format!("{}:{:02}", minute / 60, minute % 60);
    let track = slider(kit, "slider-world-time", minute as f32, label, &readout)
        .range(WorldSettings::MIN_SUN_MINUTE as f32..=WorldSettings::MAX_SUN_MINUTE as f32)
        .step(TIME_DRAG_STEP as f32)
        .keyboard_step(TIME_KEY_STEP as f32)
        .on_change(|s: &mut App, value, done| {
            slide(
                s,
                done,
                s.preferences.world.sun_minute,
                value as u32,
                |p, minute| p.world.sun_minute = minute,
            );
        })
        .build(kit)
        .description(description);
    setting(
        kit,
        "world-time",
        label,
        Some(description),
        with_readout(kit, track, &readout),
    )
}

fn background(kit: &Kit, current: WorldBackground) -> El {
    let label = t!("preferences.world.background");
    let description = t!("web_settings.background");
    let control = choice(
        kit,
        "world-background",
        label,
        current,
        [
            (t!("preferences.world.original"), WorldBackground::Original),
            (t!("preferences.world.sky"), WorldBackground::Sky),
            (t!("web_settings.islands"), WorldBackground::FloatingIslands),
        ],
        |p, background| p.world.background = background,
    )
    .description(description);
    setting(kit, "world-background", label, Some(description), control)
}

fn transitions(kit: &Kit, current: ColumnTransition, reduced_motion: bool) -> El {
    let label = t!("preferences.world.transitions");
    let description = if reduced_motion {
        t!("preferences.world.reduced_motion")
    } else {
        t!("preferences.world.transitions_note")
    };
    let control = choice(
        kit,
        "chunk-transitions",
        label,
        current,
        [
            (t!("preferences.world.rise"), ColumnTransition::Rise),
            (t!("preferences.world.grow"), ColumnTransition::Grow),
        ],
        |p, transition| p.world.transition = transition,
    )
    .description(description);
    setting(kit, "chunk-transitions", label, Some(description), control)
}
