//! The preferences page: appearance, library, world previews, controls, and updates.
//! Every change queues a save through `App::save_preferences`.
//!
//! The window's sidebar lists the [`PreferencesSection`]s and the main pane shows the selected
//! one. List sections use [`group`]s of [`setting`] rows.
//!
//! Key recording reads [`PhysicalInput`]: a key that typed text records that text, and one
//! without text (modifiers, navigation, function keys) records its physical chord. Text a host
//! delivers with no key behind it still arrives as a logical [`KeyEvent`].

use std::borrow::Cow;

use rune::{
    Align, Anim, Cursor, Drag, El, Key, KeyEvent, LiveRegion, Mods, Phase, PhysicalInput,
    PhysicalKeyCode, PointerEvent, Shape, Spring, SpringPair, TextStyle, Transition, Tx,
    canvas_with, col, el, icon, row, text,
};
use rune_kit::headless::{RadioGroup, RadioItem};
use rune_kit::shell::{Sidebar, SidebarRow};
use rune_kit::{
    Button, ButtonVariant, ControlSize, Dialog, Divider, Kit, SegmentedControl, Slider, Switch,
};

use crate::app::App;
use crate::i18n::Language;
use crate::icons::Icon;
use crate::preferences::{
    Action, Conflict, KeyChord, MAX_FOV_DEGREES, MAX_SENSITIVITY, MIN_FOV_DEGREES, MIN_SENSITIVITY,
    Mode, Theme, WorldBackground, WorldSettings, key_chord, key_chord_from_physical,
};
use crate::render::scene::ColumnTransition;
use crate::update::{Source, State as UpdateState};
use crate::view::replace;

/// The widest a section's column grows, its side padding included.
const CONTENT_WIDTH: f32 = 680.0;
/// Points from a group's edge to its rows' text. Group titles and notes share it, so every
/// line of copy in a section starts at the same x.
const ROW_INSET: f32 = 14.0;
/// A single-line row's height; rows with an explanation grow past it.
const ROW_HEIGHT: f32 = 44.0;
/// A slider's track length, knob included.
pub(crate) const SLIDER_WIDTH: f32 = 168.0;

/// A focused area of the preferences page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PreferencesSection {
    #[default]
    Appearance,
    Library,
    WorldPreviews,
    Controls,
    Updates,
}

impl PreferencesSection {
    const ALL: [PreferencesSection; 5] = [
        PreferencesSection::Appearance,
        PreferencesSection::Library,
        PreferencesSection::WorldPreviews,
        PreferencesSection::Controls,
        PreferencesSection::Updates,
    ];

    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Appearance => t!("preferences.section.appearance"),
            Self::Library => t!("preferences.section.library"),
            Self::Controls => t!("preferences.section.controls"),
            Self::WorldPreviews => t!("preferences.section.world_previews"),
            Self::Updates => t!("preferences.section.updates"),
        }
    }

    // The sky compositor also uses the sidebar's section key to locate its glow.
    pub(crate) fn key(self) -> &'static str {
        match self {
            PreferencesSection::Appearance => "Appearance",
            PreferencesSection::Library => "Library",
            PreferencesSection::Controls => "Controls",
            PreferencesSection::WorldPreviews => "World Previews",
            PreferencesSection::Updates => "Updates",
        }
    }

    fn glyph(self) -> &'static rune::Icon {
        match self {
            PreferencesSection::Appearance => Icon::Color.glyph(),
            PreferencesSection::Library => Icon::OpenFolder.glyph(),
            PreferencesSection::Controls => Icon::Keyboard.glyph(),
            PreferencesSection::WorldPreviews => Icon::Globe.glyph(),
            PreferencesSection::Updates => Icon::ArrowDownload.glyph(),
        }
    }
}

/// The section list for the window's sidebar, with the return action and reset at its foot.
pub fn sidebar(s: &App, k: &Kit, footer: El) -> El {
    let mut sidebar = Sidebar::new()
        .label(t!("preferences.sections"))
        .inset(0.0)
        .header_gap(2.0)
        .row_gap(2.0);
    for section in PreferencesSection::ALL {
        sidebar = sidebar.child(
            SidebarRow::new(section.title())
                .icon(section.glyph())
                .height(32.0)
                .selected(s.preferences_section == section)
                .on_select(move |s: &mut App, tx: &mut Tx| {
                    if s.preferences_section != section {
                        s.preferences_section = section;
                        s.reset_confirming = false;
                        s.recording = None;
                        s.recording_modifier = None;
                        tx.scroll_to_instant("preferences-scroll", 0.0, 0.0);
                    }
                })
                .build(k)
                .key(format!("section-{}", section.key())),
        );
    }
    let reset = SidebarRow::new(t!("preferences.reset.all"))
        .icon(Icon::Refresh.glyph())
        .height(32.0)
        .on_select(|s: &mut App, _: &mut Tx| {
            s.recording = None;
            s.recording_modifier = None;
            s.reset_confirming = true;
        })
        .build(k)
        .role("button")
        .key("reset-settings");
    sidebar.footer(reset).footer(footer).build(k)
}

fn reset_dialog(k: &Kit, layers: &mut Vec<El>) {
    let cancel = |s: &mut App| s.reset_confirming = false;
    let actions = row()
        .gap(8.0)
        .child(
            Button::new(t!("preferences.reset.cancel"))
                .on_press(cancel)
                .build(k)
                .key("cancel-reset-settings")
                .autofocus(),
        )
        .child(
            Button::new(t!("preferences.reset.confirm"))
                .variant(ButtonVariant::Danger)
                .on_press(reset_all)
                .build(k)
                .key("confirm-reset-settings"),
        );
    Dialog::alert("reset-all", t!("preferences.reset.title"))
        .open(true)
        .description(t!("preferences.reset.description"))
        .fit()
        .close_button(false)
        .focus_return("reset-settings")
        .on_close(cancel)
        .footer(actions)
        .build(k, layers);
}

fn reset_all(s: &mut App) {
    s.preferences.reset();
    s.apply_language();
    s.reset_confirming = false;
    s.preferences_section = PreferencesSection::default();
    s.recording = None;
    s.recording_modifier = None;
    s.notice = Some(t!("preferences.reset.done").to_owned());
    s.save_preferences();
}

/// The shell supplies the sidebar and the title.
pub fn view(s: &App, k: &Kit) -> El {
    let mut layers = Vec::new();
    if s.reset_confirming {
        reset_dialog(k, &mut layers);
    }
    rune_kit::root(section(s, k), layers).key("preferences-body")
}

fn section(s: &App, k: &Kit) -> El {
    let groups = match s.preferences_section {
        PreferencesSection::Appearance => return appearance(s, k),
        PreferencesSection::Library => vec![library(s, k)],
        PreferencesSection::WorldPreviews => world_previews(s, k),
        PreferencesSection::Controls => controls(s, k),
        PreferencesSection::Updates => updates(s, k),
    };
    k.scroll_bar(
        col()
            .key("preferences-scroll")
            .w_full()
            .h_full()
            .min_h(0.0)
            .scroll(rune::ScrollSpec {
                stick_bottom: false,
            })
            .items_center()
            .child(
                col()
                    .key(s.preferences_section.key())
                    .transition(replace())
                    .w_full()
                    .max_w(CONTENT_WIDTH)
                    .gap(24.0)
                    .px(28.0)
                    .pt(24.0)
                    .pb(28.0)
                    .children(groups),
            ),
    )
}

/// Rows on one outlined surface, ruled apart, under an optional title and over an optional
/// note.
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

/// Muted copy under a group: what its rows share, or how to use them.
pub(crate) fn note(k: &Kit, copy: &str) -> El {
    text(copy)
        .key("note")
        .w_full()
        .px(ROW_INSET)
        .font(k.ty.caption())
        .color(k.c.text_muted)
        .wrap()
}

fn copy(k: &Kit, label: &str, description: Option<&str>) -> El {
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

fn setting_row(key: &str, copy: El, control: Option<El>) -> El {
    row()
        .key(format!("setting-{key}"))
        .w_full()
        .min_h(ROW_HEIGHT)
        .px(ROW_INSET)
        .py(8.0)
        .flex_wrap()
        .gaps(8.0, 24.0)
        .center_y()
        .child(copy.grow(1.0).flex_basis(184.0).min_w(0.0))
        .children(control)
}

/// One setting. The copy is hidden from accessibility because the control owns its name and
/// description.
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

fn toggle_setting(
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

pub(crate) const SKY_EFFECT: u32 = 2;
pub(crate) const SKY_LIGHT_EFFECT: u32 = 3;
pub(crate) const SKY: &str = "overworld-sky";
pub(crate) const THEME_DOCK: &str = "theme-dock";

fn appearance(s: &App, k: &Kit) -> El {
    let selected = match s.preferences.theme {
        Theme::System => 0,
        Theme::Light => 1,
        Theme::Dark => 2,
    };
    let system = t!("preferences.appearance.system");
    let theme_label = t!("preferences.appearance.theme");
    let themes = [
        system,
        t!("preferences.appearance.light"),
        t!("preferences.appearance.dark"),
    ];
    let theme = SegmentedControl::new(&themes, Some(selected))
        .label(theme_label)
        .width(Some(264.0))
        .on_pick(|s: &mut App, index, _| {
            s.preferences.set_theme(match index {
                1 => Theme::Light,
                2 => Theme::Dark,
                _ => Theme::System,
            });
            s.save_preferences();
        })
        .build(k)
        .description(t!("preferences.appearance.theme_description"));

    let languages = [
        Language::System,
        Language::English,
        Language::SimplifiedChinese,
    ];
    let selected = languages
        .iter()
        .position(|&lang| lang == s.preferences.language);
    let language_label = t!("preferences.appearance.language");
    let names = [
        system,
        t!("preferences.appearance.english"),
        t!("preferences.appearance.simplified_chinese"),
    ];
    let language = SegmentedControl::new(&names, selected)
        .key("language")
        .label(language_label)
        .width(Some(264.0))
        .on_pick(move |s: &mut App, index, _| {
            s.preferences.language = languages[index];
            s.apply_language();
            s.save_preferences();
        })
        .build(k);

    let choice = |label: &str, control: El| {
        row()
            .center_y()
            .gap(12.0)
            .child(
                text(label)
                    .w(76.0)
                    .font(k.ty.ui_medium)
                    .color(k.c.text_base)
                    .a11y_hidden(),
            )
            .child(control)
    };
    let footer = col().key(THEME_DOCK).padding(5.0).child(
        col()
            .padding(10.0)
            .gap(8.0)
            .radius(k.radius.md)
            .fill(k.c.bg_base)
            .child(choice(theme_label, theme))
            .child(choice(language_label, language)),
    );
    col()
        .w_full()
        .h_full()
        .child(
            rune::effect(SKY_EFFECT)
                .key(SKY)
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .inert()
                .a11y_hidden(),
        )
        .child(
            col()
                .w_full()
                .h_full()
                .px(24.0)
                .py(24.0)
                .justify_end()
                .items_center()
                .child(footer),
        )
}

fn library(s: &App, k: &Kit) -> El {
    let folder = s.preferences.library_folder.as_ref();
    let place = match folder {
        Some(folder) => Cow::Owned(folder.display().to_string()),
        None => Cow::Borrowed(t!("preferences.library.none")),
    };
    let mut actions = row().gap(8.0).center_y();
    if folder.is_some() {
        actions = actions.child(
            Button::new(t!("preferences.library.clear"))
                .variant(ButtonVariant::GhostMuted)
                .on_press(|s: &mut App, _: &mut Tx| s.set_launch_folder(None))
                .build(k)
                .key("clear-launch-folder")
                .description(t!("preferences.library.clear_description")),
        );
    }
    actions = actions.child(
        Button::new(t!("preferences.library.choose"))
            .disabled(s.choosing)
            .on_press(App::choose_launch_folder)
            .build(k)
            .key("choose-launch-folder")
            .description(t!("preferences.library.folder", place = place)),
    );
    group(
        k,
        "library",
        None,
        vec![setting(
            k,
            "launch-folder",
            t!("preferences.library.launch"),
            Some(&place),
            actions,
        )],
        Some(note(k, t!("preferences.library.description"))),
    )
}

pub(crate) const PREVIEW_EFFECT: u32 = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewPane {
    Sun,
    Choice(PreviewChoice),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewChoice {
    Save(bool),
    World(bool),
    Schematic(bool),
    Background(WorldBackground),
    Transition(ColumnTransition),
}

impl PreferencesSection {
    pub(crate) fn panes(self) -> &'static [PreviewPane] {
        use PreviewChoice::*;
        use PreviewPane::*;
        match self {
            Self::WorldPreviews => &[
                Choice(Save(true)),
                Choice(Save(false)),
                Sun,
                Choice(Background(WorldBackground::Original)),
                Choice(Background(WorldBackground::Sky)),
                Choice(Background(WorldBackground::FloatingIslands)),
                Choice(World(true)),
                Choice(World(false)),
                Choice(Transition(ColumnTransition::Rise)),
                Choice(Transition(ColumnTransition::Grow)),
            ],
            Self::Controls => &[Choice(Schematic(true)), Choice(Schematic(false))],
            _ => &[],
        }
    }
}

impl PreviewPane {
    pub(crate) fn key(self) -> &'static str {
        use PreviewChoice::*;
        match self {
            Self::Sun => "world-sun",
            Self::Choice(Save(true)) => "save-whole",
            Self::Choice(Save(false)) => "save-region-files",
            Self::Choice(World(true)) => "world-orthographic",
            Self::Choice(World(false)) => "world-perspective",
            Self::Choice(Schematic(true)) => "schematic-orthographic",
            Self::Choice(Schematic(false)) => "schematic-perspective",
            Self::Choice(Background(WorldBackground::Original)) => "background-original",
            Self::Choice(Background(WorldBackground::Sky)) => "background-sky",
            Self::Choice(Background(WorldBackground::FloatingIslands)) => "background-floating",
            Self::Choice(Transition(ColumnTransition::Rise)) => "transition-rise",
            Self::Choice(Transition(ColumnTransition::Grow)) => "transition-grow",
        }
    }

    fn effect(self, section: PreferencesSection) -> El {
        let index = section
            .panes()
            .iter()
            .position(|p| *p == self)
            .expect("pane on current page");
        rune::effect(PREVIEW_EFFECT + index as u32)
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .inert()
            .a11y_hidden()
    }
}

impl PreviewChoice {
    fn selected(self, s: &App) -> bool {
        match self {
            Self::Save(enabled) => s.preferences.world.enabled == enabled,
            Self::World(ortho) => s.preferences.world_orthographic == ortho,
            Self::Schematic(ortho) => s.preferences.schematic_orthographic == ortho,
            Self::Background(background) => s.preferences.world.background == background,
            Self::Transition(t) => s.preferences.world.transition == t,
        }
    }

    fn choose(self, s: &mut App) {
        match self {
            Self::Save(enabled) => return s.set_save_previews(enabled),
            _ if self.selected(s) => return,
            Self::World(ortho) => s.preferences.world_orthographic = ortho,
            Self::Schematic(ortho) => s.preferences.schematic_orthographic = ortho,
            Self::Background(background) => s.preferences.world.background = background,
            Self::Transition(t) => s.preferences.world.transition = t,
        }
        s.save_preferences();
        s.request_frame();
    }
}

fn world_previews(s: &App, k: &Kit) -> Vec<El> {
    let enabled = s.preferences.world.enabled;
    let saves = group(
        k,
        "minecraft-saves",
        Some(t!("preferences.world.saves")),
        vec![
            toggle_setting(
                k,
                "world-streaming",
                t!("preferences.world.enable"),
                t!("preferences.world.enable_description"),
                enabled,
                |s: &mut App| s.set_save_previews(!s.preferences.world.enabled),
            ),
            preview_row(
                s,
                k,
                "save-preview-mode",
                t!("preferences.world.mode"),
                [PreviewChoice::Save(true), PreviewChoice::Save(false)],
            ),
        ],
        Some(note(k, t!("preferences.world.saves_note"))),
    );
    if !enabled {
        return vec![saves];
    }

    let transitions = group(
        k,
        "transitions",
        Some(t!("preferences.world.transitions")),
        vec![preview_row(
            s,
            k,
            "chunk-transitions",
            t!("preferences.world.transitions"),
            ColumnTransition::ALL.map(PreviewChoice::Transition),
        )],
        Some(note(
            k,
            if s.reduced_motion.get() {
                t!("preferences.world.reduced_motion")
            } else {
                t!("preferences.world.transitions_note")
            },
        )),
    );
    let sun = group(
        k,
        "sun",
        Some(t!("preferences.world.sun")),
        vec![row().w_full().h(400.0).child(sun_pane(s, k))],
        Some(note(k, t!("preferences.world.sun_note"))),
    );
    let background = group(
        k,
        "background",
        Some(t!("preferences.world.background")),
        vec![preview_row(
            s,
            k,
            "world-background",
            t!("preferences.world.background"),
            WorldBackground::ALL.map(PreviewChoice::Background),
        )],
        Some(note(k, t!("preferences.world.background_note"))),
    );
    vec![
        saves,
        sun,
        background,
        projection(
            s,
            k,
            PreviewChoice::World,
            t!("preferences.world.projection"),
        ),
        transitions,
        world_streaming(s, k),
    ]
}

fn world_streaming(s: &App, k: &Kit) -> El {
    let world = &s.preferences.world;
    let fog = toggle_setting(
        k,
        "world-fog",
        t!("preferences.world.fog"),
        t!("preferences.world.fog_description"),
        world.fog,
        |s: &mut App| {
            s.preferences.world.fog = !s.preferences.world.fog;
            s.save_preferences();
            s.request_frame();
        },
    );
    let footer = row()
        .key("world-footer")
        .w_full()
        .gap(16.0)
        .center_y()
        .child(
            note(k, t!("preferences.world.rendering_note"))
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            Button::new(t!("preferences.world.reset"))
                .icon(Icon::Refresh.glyph())
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|s: &mut App| {
                    let defaults = WorldSettings::default();
                    let world = &mut s.preferences.world;
                    world.render_distance = defaults.render_distance;
                    world.fog = defaults.fog;
                    s.notice = Some(t!("preferences.world.reset_done").to_owned());
                    s.save_preferences();
                    s.request_frame();
                })
                .build(k)
                .key("reset-streaming-settings"),
        );
    group(
        k,
        "streaming",
        Some(t!("preferences.world.rendering")),
        vec![render_distance_setting(k, world), fog],
        Some(footer),
    )
}

fn render_distance_setting(k: &Kit, world: &WorldSettings) -> El {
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
    let track = Slider::new("slider-world-render-distance", position)
        .label(label)
        .hide_label()
        .value_text(readout.as_str())
        .width(SLIDER_WIDTH)
        .on_change(|s: &mut App, position, done| {
            let chunks = (MIN * RATIO.powf(position)).round() as u32;
            s.preferences.set_world_distance(chunks);
            if done {
                s.save_preferences();
            }
        })
        .build(k)
        .description(description.as_str())
        .range_value(f64::from(distance), f64::from(MIN), f64::from(MAX))
        .range_step(1.0)
        .on_step(|s: &mut App, steps, _| {
            let distance = s.preferences.world.render_distance;
            set_render_distance(s, distance.saturating_add_signed(steps));
        })
        .on_set_value(|s: &mut App, value, _| set_render_distance(s, value.round() as u32));
    setting(
        k,
        "world-render-distance",
        label,
        Some(&description),
        with_readout_width(k, track, &readout, 88.0),
    )
}

fn set_render_distance(s: &mut App, distance: u32) {
    let previous = s.preferences.world.render_distance;
    s.preferences.set_world_distance(distance);
    if s.preferences.world.render_distance != previous {
        s.save_preferences();
    }
}

pub(crate) fn time_label() -> &'static str {
    t!("preferences.world.time")
}

pub(crate) fn world_time_description() -> &'static str {
    t!("preferences.world.time_description")
}

pub(crate) const TIME_KEY_STEP: i32 = 15;
pub(crate) const TIME_DRAG_STEP: u32 = 5;

fn set_sun(s: &mut App, minute: u32) {
    let minute = minute.clamp(WorldSettings::MIN_SUN_MINUTE, WorldSettings::MAX_SUN_MINUTE);
    if minute != s.preferences.world.sun_minute {
        s.preferences.world.sun_minute = minute;
        s.save_preferences();
        s.request_frame();
    }
}

/// The [`crate::diorama::Diorama`], with the whole pane as its slider.
fn sun_pane(s: &App, k: &Kit) -> El {
    let minute = s.preferences.world.sun_minute;
    let (first, last) = (WorldSettings::MIN_SUN_MINUTE, WorldSettings::MAX_SUN_MINUTE);
    let time = format!("{}:{:02}", minute / 60, minute % 60);
    preview_pane(s, k, PreviewPane::Sun, false, pane_title(k, &time))
        .cursor(if s.diorama.holding() {
            Cursor::Grabbing
        } else {
            Cursor::Grab
        })
        .role("slider")
        .label(time_label())
        .description(world_time_description())
        .range_value(f64::from(minute), f64::from(first), f64::from(last))
        .range_step(f64::from(TIME_KEY_STEP))
        .a11y_value(time)
        .focusable(true)
        .focus_ring(2.0, 2.0, k.c.border_focus)
        .on_step(|s: &mut App, steps, _| {
            let minute = s.preferences.world.sun_minute;
            set_sun(s, minute.saturating_add_signed(steps * TIME_KEY_STEP));
        })
        .on_step_limit(move |s: &mut App, end, _| {
            set_sun(s, if end { last } else { first });
        })
        .on_pointer_move_local(|s: &mut App, at: PointerEvent, _| {
            s.diorama.hover([at.x, at.y]);
            s.request_frame();
        })
        .on_hover_change(|s: &mut App, inside, _| {
            if !inside {
                s.diorama.leave();
                s.request_frame();
            }
        })
        .on_drag(|s: &mut App, drag: &mut Drag, tx: &mut Tx| {
            if let Some(minute) = s.diorama.drag(drag, s.preferences.world.sun_minute) {
                s.preferences.world.sun_minute = if drag.cancelled() {
                    minute as u32
                } else {
                    ((minute / TIME_DRAG_STEP as f32).round() as u32 * TIME_DRAG_STEP)
                        .clamp(WorldSettings::MIN_SUN_MINUTE, WorldSettings::MAX_SUN_MINUTE)
                };
            }
            if drag.phase == Phase::Up && s.preferences.world.sun_minute as f32 != drag.data {
                s.save_preferences();
            }
            s.request_frame();
            tx.instant();
        })
}

fn projection(s: &App, k: &Kit, pane: fn(bool) -> PreviewChoice, title: &str) -> El {
    group(
        k,
        "projection",
        Some(title),
        vec![preview_row(
            s,
            k,
            "projection-mode",
            title,
            [pane(true), pane(false)],
        )],
        Some(note(k, t!("preferences.projection.note"))),
    )
}

fn preview_row<const N: usize>(
    s: &App,
    k: &Kit,
    key: &str,
    title: &str,
    panes: [PreviewChoice; N],
) -> El {
    RadioGroup::new(key)
        .label(title)
        .container(row().w_full().h(256.0).padding(12.0).gap(12.0))
        .items(panes.iter().map(|&pane| preview_choice(s, k, pane)))
        .on_select(move |s: &mut App, index, _| panes[index].choose(s))
        .build()
}

fn pane_title(k: &Kit, title: &str) -> El {
    text(title)
        .font(k.ty.ui_medium)
        .color(k.c.text_base)
        .a11y_hidden()
}

/// Covers the square corners of an opaque picture with the page's surface.
fn round_corners(k: &Kit) -> El {
    let (r, surface) = (k.radius.lg, k.c.bg_base);
    canvas_with(move |[w, h], _| {
        let (right, bottom) = (w - r, h - r);
        let arc = format!("A{r} {r} 0 0 0");
        Shape::new().fill_svg(
            &format!(
                "M0 0H{r}{arc} 0 {r}Z M{w} 0V{r}{arc} {right} 0Z \
                 M{w} {h}H{right}{arc} {w} {bottom}Z M0 {h}V{bottom}{arc} {r} {h}Z"
            ),
            surface,
        )
    })
    .absolute(0.0, 0.0)
    .w_full()
    .h_full()
    .inert()
    .a11y_hidden()
}

/// A live picture with `heading` in its corner.
fn preview_pane(s: &App, k: &Kit, pane: PreviewPane, chosen: bool, heading: El) -> El {
    let opaque = matches!(
        pane,
        PreviewPane::Choice(PreviewChoice::Background(
            WorldBackground::Sky | WorldBackground::FloatingIslands
        ))
    );
    col()
        .key(pane.key())
        .grow(1.0)
        .h_full()
        .min_w(0.0)
        .radius(k.radius.lg)
        .child(pane.effect(s.preferences_section))
        .children(opaque.then(|| round_corners(k)))
        .child(
            el().absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .inert()
                .radius(k.radius.lg)
                .border(
                    if chosen { 2.0 } else { 1.0 },
                    if chosen {
                        k.c.bg_accent
                    } else {
                        k.c.border_base
                    },
                ),
        )
        .child(
            row().px(12.0).py(10.0).inert().child(
                col()
                    .shrink()
                    .radius(k.radius.md)
                    .px(7.0)
                    .py(4.0)
                    .fill(k.alpha(k.c.bg_base, 0.9))
                    .child(heading),
            ),
        )
}

fn preview_choice(s: &App, k: &Kit, choice: PreviewChoice) -> RadioItem {
    let chosen = choice.selected(s);
    let title = match choice {
        PreviewChoice::Save(true) => t!("preferences.world.whole"),
        PreviewChoice::Save(false) => t!("preferences.world.regions"),
        PreviewChoice::World(true) | PreviewChoice::Schematic(true) => {
            t!("preferences.projection.orthographic")
        }
        PreviewChoice::World(false) | PreviewChoice::Schematic(false) => {
            t!("preferences.projection.perspective")
        }
        PreviewChoice::Background(WorldBackground::Original) => t!("preferences.world.original"),
        PreviewChoice::Background(WorldBackground::Sky) => t!("preferences.world.sky"),
        PreviewChoice::Background(WorldBackground::FloatingIslands) => {
            t!("preferences.world.floating")
        }
        PreviewChoice::Transition(ColumnTransition::Rise) => t!("preferences.world.rise"),
        PreviewChoice::Transition(ColumnTransition::Grow) => t!("preferences.world.grow"),
    };
    let label = match choice {
        PreviewChoice::Save(_) => title.to_owned(),
        PreviewChoice::World(_) => t!("preferences.projection.world", title = title),
        PreviewChoice::Schematic(_) => t!("preferences.projection.schematic", title = title),
        PreviewChoice::Background(_) => t!("preferences.world.background_choice", title = title),
        PreviewChoice::Transition(_) => t!("preferences.world.transition_choice", title = title),
    };
    // Three cards abreast are narrower than the longest title in a small window.
    let heading = row()
        .gap(6.0)
        .center_y()
        .child(pane_title(k, title).wrap().shrink());
    let heading = if chosen {
        heading.child(
            icon(Icon::Checkmark.glyph(), 14.0)
                .color(k.c.bg_accent)
                .a11y_hidden(),
        )
    } else {
        heading
    };
    let pane = PreviewPane::Choice(choice);
    RadioItem::new(pane.key(), label).checked(chosen).visual(
        preview_pane(s, k, pane, chosen, heading)
            .cursor(Cursor::Pointer)
            .focus_ring(2.0, 2.0, k.c.border_focus),
    )
}

fn controls(s: &App, k: &Kit) -> Vec<El> {
    let tab_shortcuts = if cfg!(target_os = "macos") {
        t!("preferences.controls.tabs_macos")
    } else {
        t!("preferences.controls.tabs")
    };
    vec![
        camera(s, k),
        projection(
            s,
            k,
            PreviewChoice::Schematic,
            t!("preferences.controls.projection"),
        ),
        bindings(s, k, Mode::Preview, Some(note(k, tab_shortcuts))),
        bindings(
            s,
            k,
            Mode::Spectator,
            Some(note(k, t!("preferences.controls.flight_speed"))),
        ),
    ]
}

fn camera(s: &App, k: &Kit) -> El {
    let sensitivity = s.preferences.sensitivity;
    let fov = s.preferences.fov;
    let invert_mouse = toggle_setting(
        k,
        "invert-mouse",
        t!("preferences.controls.invert_mouse"),
        t!("preferences.controls.invert_mouse_description"),
        s.preferences.invert_mouse,
        |s: &mut App| {
            let enabled = !s.preferences.invert_mouse;
            s.preferences.set_invert_mouse(enabled);
            s.save_preferences();
        },
    );
    let invert_scroll = toggle_setting(
        k,
        "invert-scroll",
        t!("preferences.controls.invert_scroll"),
        t!("preferences.controls.invert_scroll_description"),
        s.preferences.invert_scroll,
        |s: &mut App| {
            let enabled = !s.preferences.invert_scroll;
            s.preferences.set_invert_scroll(enabled);
            s.save_preferences();
        },
    );
    group(
        k,
        "controls-camera",
        Some(t!("preferences.controls.camera")),
        vec![
            invert_mouse,
            invert_scroll,
            sensitivity_setting(k, sensitivity),
            slider_setting(
                k,
                SliderSetting {
                    key: "fov",
                    label: t!("preferences.controls.fov"),
                    description: t!("preferences.controls.fov_description"),
                    readout: format!("{fov:.0}°"),
                    value: fov,
                    range: MIN_FOV_DEGREES..=MAX_FOV_DEGREES,
                    step: 1.0,
                    disabled: false,
                    set: |s, value| s.preferences.set_fov(value),
                },
            ),
        ],
        None,
    )
}

fn bindings(s: &App, k: &Kit, mode: Mode, note: Option<El>) -> El {
    let title = t!("preferences.controls.shortcuts", mode = mode.title());
    let rows = Action::all(mode)
        .iter()
        .map(|action| binding_row(s, k, *action))
        .collect();
    group(k, &format!("controls-{mode:?}"), Some(&title), rows, note)
}

fn binding_row(s: &App, k: &Kit, action: Action) -> El {
    let binding = s.preferences.binding(action);
    let recording = s.recording == Some(action);
    let keys = if recording {
        Vec::new()
    } else {
        binding.keycaps()
    };
    let value = if recording {
        t!("preferences.binding.press").to_owned()
    } else if keys.is_empty() {
        t!("preferences.binding.unbound").to_owned()
    } else {
        keys.join(" / ")
    };
    let record_key = format!("record-{}", action.key());
    let control = row()
        .key(record_key.clone())
        .role("button")
        .label(action.title())
        .a11y_value(value)
        .description(if recording {
            t!("preferences.binding.recording_description")
        } else {
            t!("preferences.binding.record_description")
        })
        .focusable(true)
        .h(28.0)
        // Fixed so resting, hover, and recording values blend without a width flight.
        .w(104.0)
        .px(3.0)
        // Hangs past the row's inset by its own padding, so the keycaps line up with the other
        // rows' controls.
        .mr(-3.0)
        .justify_end()
        .center_y()
        .radius(k.radius.md)
        .hover_group()
        .hover_motion(
            Anim::from(Spring::new(0.16, 0.0)),
            Anim::from(Spring::new(0.16, 0.0)),
        )
        .focus_ring(2.0, 2.0, k.c.border_focus)
        .on_press(move |s: &mut App, tx: &mut Tx| {
            s.recording_modifier = None;
            if s.recording == Some(action) {
                cancel(s, action, tx);
            } else {
                s.recording = Some(action);
                s.dismiss_notice();
                tx.announce(
                    t!("preferences.binding.recording", action = action.title()),
                    LiveRegion::Polite,
                );
            }
        })
        .on_physical_input(move |s: &mut App, input, tx| record_physical_input(s, input, tx))
        .on_layout_tx(move |s: &mut App, _, tx| {
            // Recording owns the keyboard, so physical keys reach `record_physical_input`
            // before key handlers, and focus navigation cannot take the key being recorded.
            if s.recording == Some(action) && tx.focused() != Some(record_key.as_str()) {
                tx.focus(record_key.clone(), false);
            }
        });
    let control = control.child(
        if recording {
            text(t!("preferences.binding.prompt"))
                .key("record-prompt")
                .font(k.ty.ui_compact)
                .color(k.c.text_muted)
        } else {
            let value = if keys.is_empty() {
                text(t!("preferences.binding.unbound"))
                    .font(k.ty.ui_compact)
                    .color(k.c.text_faint)
            } else {
                row()
                    .gap(6.0)
                    .center_y()
                    .children(keys.iter().map(|key| keycap(k, key)))
            };
            row()
                .key("record-value")
                .h(22.0)
                .center_y()
                .child(value.group_opacity(1.0, 0.0))
                .child(
                    row()
                        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                        .justify_end()
                        .center_y()
                        .child(
                            text(t!("preferences.binding.edit"))
                                .key("edit-hint")
                                .font(k.ty.ui_compact)
                                .color(k.c.text_muted)
                                .group_opacity(0.0, 1.0),
                        ),
                )
        }
        .transition(Transition::opacity().springs(SpringPair::new(
            Spring::new(0.12, 0.0),
            Spring::new(0.08, 0.0),
        )))
        .enter_delay(0.09)
        .a11y_hidden(),
    );
    setting(k, action.key(), action.title(), None, control)
}

/// [`rune_kit::Keybind`]'s keycap at row scale: here the keys are a row's value, not a hint
/// beside a command.
fn keycap(k: &Kit, label: &str) -> El {
    row()
        .min_w(22.0)
        .h(22.0)
        .px(6.0)
        .center()
        .radius(k.radius.sm)
        .fill(k.c.layer_03)
        .child(
            text(label)
                .font(TextStyle {
                    size: 12.0,
                    line_height: 14.0,
                    ..k.ty.small_medium
                })
                .color(k.c.text_base),
        )
}

/// Keys focus navigation or button activation would take before the app's key handler, plus
/// modifiers. These record their physical chord even when the layout also types text (Space is
/// "space", not the character a non-Latin layout types).
fn needs_physical_capture(key: PhysicalKeyCode) -> bool {
    use PhysicalKeyCode::*;
    matches!(
        key,
        ControlLeft
            | ControlRight
            | ShiftLeft
            | ShiftRight
            | AltLeft
            | AltRight
            | SuperLeft
            | SuperRight
            | Fn
            | FnLock
            | CapsLock
            | Space
            | Enter
            | NumpadEnter
            | Tab
            | Escape
            | Backspace
            | ArrowLeft
            | ArrowRight
            | ArrowUp
            | ArrowDown
            | Home
            | End
            | PageUp
            | PageDown
    )
}

/// Records a key the settings page receives before focus navigation. Returns true for the keys
/// it captures, so the viewer never sees a key meant for the recorder.
pub fn record_physical_input(s: &mut App, input: &PhysicalInput, tx: &mut Tx) -> bool {
    let Some(action) = s.recording else {
        return false;
    };
    let PhysicalInput::Key {
        key,
        mods,
        pressed,
        repeat,
        text,
        ..
    } = input
    else {
        if matches!(input, PhysicalInput::FocusLost) {
            s.recording = None;
            s.recording_modifier = None;
            let message = t!("preferences.binding.interrupted");
            s.notice = Some(message.to_owned());
            tx.announce(message, LiveRegion::Polite);
        }
        return true;
    };
    if *repeat || (!*pressed && s.recording_modifier != Some(*key)) {
        return true;
    }
    // A second key consumes the pending modifier even if the chord conflicts. Its release
    // must not then replace the binding with the modifier alone.
    let pending_modifier = s.recording_modifier.take();
    if *key == PhysicalKeyCode::Escape && *mods == Mods::default() {
        cancel(s, action, tx);
        return true;
    }
    if *key == PhysicalKeyCode::Backspace && *mods == Mods::default() {
        clear(s, action, tx);
        return true;
    }
    if !needs_physical_capture(*key)
        && let Some(text) = text
            .as_deref()
            .filter(|text| !text.chars().any(char::is_control))
    {
        let event = KeyEvent {
            key: Key::Text(text.to_owned()),
            mods: *mods,
        };
        if let Some(key) = key_chord(&event) {
            assign(s, action, key, tx);
        }
        return true;
    }
    if let Some(chord) = key_chord_from_physical(*key, *mods) {
        if *pressed && action.mode() == Mode::Preview && matches!(chord, KeyChord::Hold(_)) {
            if pending_modifier.is_none() {
                s.recording_modifier = Some(*key);
            }
        } else {
            assign(s, action, chord, tx);
        }
    }
    true
}

/// Records text a host delivered with no key behind it (Windows' `WM_CHAR` and `VK_PACKET`, the
/// emoji panel, voice typing). Every physical key is recorded by [`record_physical_input`]
/// before its logical event is delivered.
pub fn recording_key(s: &mut App, event: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(action) = s.recording else {
        return false;
    };
    if tx.key_repeat() {
        return true;
    }
    if matches!(&event.key, Key::Text(_))
        && let Some(key) = key_chord(event)
    {
        s.recording_modifier = None;
        assign(s, action, key, tx);
    }
    true
}

fn assign(s: &mut App, action: Action, key: KeyChord, tx: &mut Tx) {
    match s.preferences.assign_binding(action, key) {
        Ok(()) => {
            let message = t!(
                "preferences.binding.assigned",
                action = action.title(),
                keys = s.preferences.binding(action).label()
            );
            s.recording = None;
            s.notice = Some(message.clone());
            s.save_preferences();
            tx.announce(message, LiveRegion::Polite);
        }
        Err(Conflict { used_by }) => {
            let message = t!(
                "preferences.binding.conflict",
                keys = key.label(),
                used_by = used_by
            );
            s.notice = Some(message.clone());
            tx.announce(message, LiveRegion::Assertive);
        }
    }
}

fn cancel(s: &mut App, action: Action, tx: &mut Tx) {
    s.recording = None;
    s.dismiss_notice();
    tx.announce(
        t!("preferences.binding.cancelled", action = action.title()),
        LiveRegion::Polite,
    );
}

fn clear(s: &mut App, action: Action, tx: &mut Tx) {
    s.preferences.clear_binding(action);
    s.recording = None;
    let message = t!("preferences.binding.cleared", action = action.title());
    s.notice = Some(message.clone());
    s.save_preferences();
    tx.announce(message, LiveRegion::Polite);
}

fn updates(s: &App, k: &Kit) -> Vec<El> {
    let mut rows = Vec::new();
    match &s.update_mode {
        crate::update::Mode::SelfUpdate => {
            rows.push(toggle_setting(
                k,
                "auto-update",
                t!("preferences.updates.automatic"),
                t!("preferences.updates.automatic_description"),
                s.preferences.auto_update,
                |s: &mut App| {
                    let enabled = !s.preferences.auto_update;
                    s.preferences.set_auto_update(enabled);
                    s.save_preferences();
                },
            ));
            if s.preferences.auto_update {
                let selected = match &s.preferences.update_source {
                    Source::Cloudflare => 1,
                    _ => 0,
                };
                let source_label = t!("preferences.updates.source");
                let source_description = t!("preferences.updates.source_description");
                let source = SegmentedControl::new(&["GitHub", "Cloudflare"], Some(selected))
                    .label(source_label)
                    .width(Some(232.0))
                    .on_pick(|s: &mut App, index, _| {
                        s.preferences.set_update_source(if index == 1 {
                            Source::Cloudflare
                        } else {
                            Source::Github
                        });
                        s.save_preferences();
                    })
                    .build(k)
                    .description(source_description)
                    .focus_group();
                rows.push(setting(
                    k,
                    "source",
                    source_label,
                    Some(source_description),
                    source,
                ));
                let in_flight = matches!(
                    &s.update_state,
                    UpdateState::Checking | UpdateState::Installing
                );
                let mut actions = row().flex_wrap().max_w_full().gap(8.0).center_y().child(
                    Button::new(t!("preferences.updates.check"))
                        .icon(Icon::Refresh.glyph())
                        .disabled(in_flight)
                        .on_press(App::check_update)
                        .build(k)
                        .key("check-updates"),
                );
                if matches!(&s.update_state, UpdateState::Available(_)) {
                    actions = actions.child(
                        Button::new(t!("preferences.updates.install"))
                            .icon(Icon::ArrowDownload.glyph())
                            .variant(ButtonVariant::Contrast)
                            .on_press(|s: &mut App| s.install_update())
                            .build(k)
                            .key("install-update"),
                    );
                }
                rows.push(version_row(s, k, None, Some(actions)));
            }
        }
        crate::update::Mode::AppImage => rows.push(version_row(
            s,
            k,
            Some(t!("preferences.updates.appimage")),
            Some(
                Button::new(t!("preferences.updates.check_appimage"))
                    .icon(Icon::ArrowDownload.glyph())
                    .disabled(matches!(s.update_state, UpdateState::Checking))
                    .on_press(App::check_update)
                    .build(k)
                    .key("check-appimage-update"),
            ),
        )),
        _ => rows.push(version_row(
            s,
            k,
            Some(t!("preferences.updates.managed")),
            None,
        )),
    }
    vec![group(k, "updates-card", None, rows, None)]
}

/// The running version, the latest check's outcome and `description` under it, and the update
/// actions this build offers beside it.
fn version_row(s: &App, k: &Kit, description: Option<&str>, actions: Option<El>) -> El {
    let mut copy = copy(
        k,
        &format!("Litematica Preview {}", crate::update::current_version()),
        description,
    );
    if let Some(status) = update_status(s, k) {
        copy = copy.child(status);
    }
    setting_row("version", copy, actions)
}

fn update_status(s: &App, k: &Kit) -> Option<El> {
    let (message, color, glyph) = match &s.update_state {
        UpdateState::Idle => return None,
        UpdateState::Checking => (
            Cow::Borrowed(t!("preferences.updates.checking")),
            k.c.text_muted,
            Icon::Info.glyph(),
        ),
        UpdateState::Current => (
            Cow::Borrowed(t!("preferences.updates.current")),
            k.c.success.fg,
            Icon::Checkmark.glyph(),
        ),
        UpdateState::Available(release) => (
            Cow::Owned(t!(
                "preferences.updates.available",
                version = release.version
            )),
            k.c.text_base,
            Icon::ArrowDownload.glyph(),
        ),
        UpdateState::Installing => (
            Cow::Borrowed(t!("preferences.updates.installing")),
            k.c.text_muted,
            Icon::Info.glyph(),
        ),
        UpdateState::Installed => (
            Cow::Borrowed(t!("preferences.updates.installed")),
            k.c.success.fg,
            Icon::Checkmark.glyph(),
        ),
        UpdateState::Failed(error) => (
            Cow::Owned(t!("preferences.updates.failed", error = error)),
            k.c.danger.fg,
            Icon::Dismiss.glyph(),
        ),
    };
    Some(
        row()
            .key("update-status")
            .role("status")
            .w_full()
            .gap(4.0)
            .pt(2.0)
            .center_y()
            .child(icon(glyph, 12.0).color(color).a11y_hidden())
            .child(
                text(message)
                    .font(k.ty.caption())
                    .color(color)
                    .wrap()
                    .grow(1.0),
            ),
    )
}

/// A slider row with a linear scale. The same increment applies to drags and arrow keys.
struct SliderSetting<'a> {
    key: &'a str,
    label: &'a str,
    description: &'a str,
    readout: String,
    value: f32,
    range: std::ops::RangeInclusive<f32>,
    step: f32,
    disabled: bool,
    set: fn(&mut App, f32),
}

fn slider_setting(k: &Kit, slider: SliderSetting<'_>) -> El {
    let SliderSetting {
        key,
        label,
        description,
        readout,
        value,
        range,
        step,
        disabled,
        set,
    } = slider;
    let track = Slider::new(format!("slider-{key}"), value)
        .range(range)
        .step(step)
        .keyboard_step(step)
        .label(label)
        .hide_label()
        .value_text(readout.as_str())
        .width(SLIDER_WIDTH)
        .disabled(disabled)
        // Kit reports the release position or, on cancellation, the pre-drag value.
        .on_change(move |s: &mut App, value, done| {
            set(s, value);
            if done {
                s.save_preferences();
            }
        })
        .build(k)
        .description(description);
    setting(
        k,
        key,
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
    let track = Slider::new("slider-sensitivity", position)
        .label(label)
        .hide_label()
        .value_text(readout.as_str())
        .width(SLIDER_WIDTH)
        .on_change(|s: &mut App, position, done| {
            let multiplier = MIN_SENSITIVITY * RATIO.powf(position);
            s.preferences
                .set_sensitivity((multiplier * 100.0).round() / 100.0);
            if done {
                s.save_preferences();
            }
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
            set_sensitivity(s, s.preferences.sensitivity + steps as f32 * STEP);
        })
        .on_set_value(|s: &mut App, value, _| set_sensitivity(s, value as f32));
    setting(
        k,
        "sensitivity",
        label,
        Some(description),
        with_readout(k, track, &readout),
    )
}

fn set_sensitivity(s: &mut App, value: f32) {
    let previous = s.preferences.sensitivity;
    s.preferences
        .set_sensitivity((value * 100.0).round() / 100.0);
    if s.preferences.sensitivity != previous {
        s.save_preferences();
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preferences::{HoldKey, Preferences};

    fn test_app() -> App {
        let mut app = App::new();
        app.preferences = Preferences::default();
        app.preferences_path = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        app
    }

    fn saved_preferences(app: &App) -> Preferences {
        app.preference_writer.flush();
        Preferences::load(&app.preferences_path).unwrap()
    }

    fn remove_preferences(app: &App) {
        app.preference_writer.flush();
        std::fs::remove_file(&app.preferences_path).unwrap();
    }

    fn key_event(key: Key) -> KeyEvent {
        KeyEvent {
            key,
            mods: Mods::default(),
        }
    }

    #[test]
    fn a_typed_key_records_its_layout_character_not_the_physical_qwerty_one() {
        let mut app = test_app();
        app.recording = Some(Action::FlyForward);
        let mut tx = Tx::default();
        // Colemak types `,` where QWERTY types `w`.
        let colemak_w = PhysicalInput::Key {
            key: PhysicalKeyCode::KeyW,
            mods: Mods::default(),
            pressed: true,
            repeat: false,
            text: Some(",".into()),
            consumed_mods: Mods::default(),
        };
        assert!(record_physical_input(&mut app, &colemak_w, &mut tx));
        assert_eq!(app.recording, None);

        let binding = app.preferences.binding(Action::FlyForward);
        assert!(binding.matches(&key_event(Key::Text(",".into())), &tx));
        assert!(!binding.matches(&key_event(Key::Text("w".into())), &tx));
        remove_preferences(&app);
    }

    #[test]
    fn a_key_without_text_records_its_physical_chord() {
        let mut app = test_app();
        app.recording = Some(Action::Fit);
        let mut tx = Tx::default();
        let f5 = PhysicalInput::Key {
            key: PhysicalKeyCode::F5,
            mods: Mods::default(),
            pressed: true,
            repeat: false,
            text: None,
            consumed_mods: Mods::default(),
        };
        assert!(record_physical_input(&mut app, &f5, &mut tx));
        assert_eq!(app.recording, None);
        assert!(
            app.preferences
                .binding(Action::Fit)
                .matches(&key_event(Key::Function(5)), &tx)
        );
        remove_preferences(&app);
    }

    #[test]
    fn host_text_without_a_physical_key_records() {
        let mut app = test_app();
        app.recording = Some(Action::FlyForward);
        let mut tx = Tx::default();
        let composed = key_event(Key::Text("é".into()));
        assert!(recording_key(&mut app, &composed, &mut tx));
        assert_eq!(app.recording, None);
        assert!(
            app.preferences
                .binding(Action::FlyForward)
                .matches(&composed, &tx)
        );
        remove_preferences(&app);
    }

    #[test]
    fn focus_keys_and_modifiers_still_record_from_physical_input() {
        let mut app = test_app();
        let mut tx = Tx::default();
        app.recording = Some(Action::Fit);
        let tab = PhysicalInput::Key {
            key: PhysicalKeyCode::Tab,
            mods: Mods::default(),
            pressed: true,
            repeat: false,
            text: None,
            consumed_mods: Mods::default(),
        };
        assert!(record_physical_input(&mut app, &tab, &mut tx));
        assert_eq!(app.recording, None);
        assert!(
            app.preferences
                .binding(Action::Fit)
                .matches(&key_event(Key::Tab), &tx)
        );

        app.recording = Some(Action::FlyForward);
        let shift = PhysicalInput::Key {
            key: PhysicalKeyCode::ShiftLeft,
            mods: Mods::default(),
            pressed: true,
            repeat: false,
            text: None,
            consumed_mods: Mods::default(),
        };
        assert!(record_physical_input(&mut app, &shift, &mut tx));
        assert_eq!(app.recording, None);
        assert_eq!(
            app.preferences.binding(Action::FlyForward).label(),
            KeyChord::Hold(HoldKey::Shift).label()
        );
        remove_preferences(&app);
    }

    #[test]
    fn a_preview_modifier_records_alone_on_release_but_not_after_a_chord_or_conflict() {
        let mut app = test_app();
        let mut tx = Tx::default();
        let alt = Mods {
            alt: true,
            ..Mods::default()
        };
        let input = |key, pressed| PhysicalInput::Key {
            key,
            mods: if pressed { alt } else { Mods::default() },
            pressed,
            repeat: false,
            text: None,
            consumed_mods: Mods::default(),
        };
        let down = input(PhysicalKeyCode::AltLeft, true);
        let up = input(PhysicalKeyCode::AltLeft, false);
        let left = input(PhysicalKeyCode::ArrowLeft, true);

        app.preferences.clear_binding(Action::PreviousFile);
        app.recording = Some(Action::PreviousFile);
        assert!(record_physical_input(&mut app, &down, &mut tx));
        assert!(record_physical_input(&mut app, &left, &mut tx));
        assert_eq!(app.recording, None);
        let chord = KeyEvent {
            key: Key::Left,
            mods: alt,
        };
        assert!(
            app.preferences
                .binding(Action::PreviousFile)
                .matches(&chord, &tx)
        );

        app.recording = Some(Action::Fit);
        for event in [&down, &left, &up] {
            assert!(record_physical_input(&mut app, event, &mut tx));
        }
        assert_eq!(app.recording, Some(Action::Fit));
        assert!(record_physical_input(&mut app, &down, &mut tx));
        assert_eq!(app.recording, Some(Action::Fit));
        assert!(record_physical_input(&mut app, &up, &mut tx));
        assert_eq!(app.recording, None);
        assert_eq!(
            saved_preferences(&app).binding(Action::Fit).label(),
            KeyChord::Hold(HoldKey::Alt).label()
        );
        remove_preferences(&app);
    }

    #[test]
    fn a_focused_recorder_records_the_layout_text_of_the_physical_key() {
        use rune::{Env, Runtime};

        use crate::app::Page;

        let mut app = test_app();
        app.page = Page::Preferences;
        app.preferences_section = PreferencesSection::Controls;
        let mut runtime =
            Runtime::new(app, crate::view::view, (1120.0, 740.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        reveal(&mut runtime, Action::FlyForward.title());
        let (x, y) = runtime
            .find("record-flyForward")
            .expect("recorder is in view");
        runtime.pointer_move(x, y);
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(0.0);
        assert_eq!(runtime.state.recording, Some(Action::FlyForward));

        runtime.physical_input(PhysicalInput::Key {
            key: PhysicalKeyCode::KeyW,
            mods: Mods::default(),
            pressed: true,
            repeat: false,
            text: Some(",".into()),
            consumed_mods: Mods::default(),
        });
        runtime.frame(0.0);

        assert_eq!(runtime.state.recording, None);
        let colemak_w = key_event(Key::Text(",".into()));
        assert!(
            runtime
                .state
                .preferences
                .binding(Action::FlyForward)
                .matches(&colemak_w, &Tx::default())
        );
        remove_preferences(&runtime.state);
    }

    fn press(runtime: &mut rune::Runtime<App>, label: &str) {
        let control = runtime
            .elements()
            .into_iter()
            .find(|e| e.label.as_deref() == Some(label))
            .unwrap_or_else(|| panic!("the {label} control is drawn"));
        let x = control.rect[0] + control.rect[2] * 0.5;
        let y = control.rect[1] + control.rect[3] * 0.5;
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(0.0);
    }

    /// Scrolls the preferences page until the control labelled `label` is in the middle of it.
    fn reveal(runtime: &mut rune::Runtime<App>, label: &str) {
        let control = runtime
            .elements()
            .into_iter()
            .find(|e| e.label.as_deref() == Some(label))
            .unwrap_or_else(|| panic!("the {label} control is on the page"));
        let y = control.rect[1] + control.rect[3] * 0.5;
        runtime.wheel(700.0, 300.0, 300.0 - y);
        settle(runtime);
    }

    fn settle(runtime: &mut rune::Runtime<App>) {
        for _ in 0..30 {
            runtime.frame(1.0 / 60.0);
        }
    }

    #[test]
    fn language_switches_in_place_and_saves_in_a_narrow_window() {
        use rune::{Env, Runtime};

        use crate::app::Page;

        let mut app = test_app();
        app.page = Page::Preferences;
        app.preferences_section = PreferencesSection::Appearance;
        app.sidebar.set_width(app.sidebar.max_width());
        let mut runtime = Runtime::new(app, crate::view::view, (680.0, 480.0), Env::new(true, 1.0));
        runtime.frame(0.0);

        press(&mut runtime, "简体中文");
        assert_eq!(
            saved_preferences(&runtime.state).language,
            Language::SimplifiedChinese
        );
        let elements = runtime.elements();
        for label in ["语言", "跟随系统", "深色", "世界预览", "English"] {
            assert!(
                elements
                    .iter()
                    .any(|e| e.text.as_deref() == Some(label) && !e.text_cut),
                "{label} is visible in full"
            );
        }
        press(&mut runtime, "深色");
        assert_eq!(saved_preferences(&runtime.state).theme, Theme::Dark);

        press(&mut runtime, "English");
        assert_eq!(
            saved_preferences(&runtime.state).language,
            Language::English
        );
        press(&mut runtime, "Light");
        assert_eq!(saved_preferences(&runtime.state).theme, Theme::Light);
        remove_preferences(&runtime.state);
    }

    #[test]
    fn projection_previews_save_independently_alongside_the_transition_choice() {
        use rune::{Env, Runtime};

        use crate::app::Page;

        let mut app = test_app();
        app.page = Page::Preferences;
        app.preferences_section = PreferencesSection::Controls;
        app.preferences.world.transition = ColumnTransition::Rise;
        let mut runtime =
            Runtime::new(app, crate::view::view, (1120.0, 520.0), Env::new(true, 1.0));
        runtime.frame(0.0);

        press(&mut runtime, "Orthographic view for schematics");
        let saved = saved_preferences(&runtime.state);
        assert!(saved.schematic_orthographic);
        assert!(saved.world_orthographic);

        press(&mut runtime, "World Previews");
        runtime.frame(1.0);
        reveal(&mut runtime, "Perspective view for streamed worlds");
        press(&mut runtime, "Perspective view for streamed worlds");
        press(&mut runtime, "Perspective view for streamed worlds");
        reveal(&mut runtime, "Use the Grow transition");
        runtime.focus_by_role("radio", "Use the Rise transition");
        runtime.key(key_event(Key::Right));
        runtime.frame(0.0);
        let saved = saved_preferences(&runtime.state);
        remove_preferences(&runtime.state);
        assert!(saved.schematic_orthographic);
        assert!(!saved.world_orthographic);
        assert_eq!(saved.world.transition, ColumnTransition::Grow);
    }

    #[test]
    fn the_world_background_switches_by_pointer_and_keyboard_saves_and_resets() {
        use rune::{Env, Runtime};

        use crate::app::Page;

        const ORIGINAL: &str = "Original background for streamed worlds";
        const SKY: &str = "Sky background for streamed worlds";
        const ISLANDS: &str = "Floating islands background for streamed worlds";

        let mut app = test_app();
        app.page = Page::Preferences;
        app.preferences_section = PreferencesSection::WorldPreviews;
        let mut runtime =
            Runtime::new(app, crate::view::view, (1120.0, 740.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let saved = |runtime: &Runtime<App>| saved_preferences(&runtime.state).world.background;

        reveal(&mut runtime, ISLANDS);
        press(&mut runtime, ORIGINAL);
        runtime.state.preference_writer.flush();
        assert!(
            !runtime.state.preferences_path.exists(),
            "the shipped background is already chosen"
        );
        for (label, background) in [
            (SKY, WorldBackground::Sky),
            (ISLANDS, WorldBackground::FloatingIslands),
        ] {
            press(&mut runtime, label);
            assert_eq!(runtime.state.preferences.world.background, background);
            assert_eq!(saved(&runtime), background);
        }

        for (label, background) in [
            (ORIGINAL, WorldBackground::Original),
            (SKY, WorldBackground::Sky),
            (ISLANDS, WorldBackground::FloatingIslands),
        ] {
            runtime.focus_by_role("radio", label);
            runtime.key(key_event(Key::Text(" ".into())));
            runtime.frame(0.0);
            assert_eq!(runtime.state.preferences.world.background, background);
            assert_eq!(saved(&runtime), background);
        }

        for key in ["reset-settings", "confirm-reset-settings"] {
            let (x, y) = runtime.find(key).expect("reset action is in view");
            runtime.pointer_down(x, y);
            runtime.pointer_up(x, y);
            for _ in 0..30 {
                runtime.frame(1.0 / 60.0);
            }
        }
        let reset = saved(&runtime);
        remove_preferences(&runtime.state);
        assert_eq!(
            runtime.state.preferences.world.background,
            WorldBackground::Original
        );
        assert_eq!(reset, WorldBackground::Original);
    }

    #[test]
    fn dragging_the_sun_follows_the_pointer_and_saves_the_time() {
        use rune::{Env, Runtime};

        use crate::app::Page;

        let mut app = test_app();
        app.page = Page::Preferences;
        app.preferences_section = PreferencesSection::WorldPreviews;
        let mut runtime = Runtime::new(
            app,
            crate::view::view,
            (1120.0, 1000.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
        reveal(&mut runtime, time_label());
        let pane = runtime
            .elements()
            .into_iter()
            .find(|e| e.label.as_deref() == Some("Time of day"))
            .expect("the sun picture is drawn");
        let [x, y, w, h] = pane.rect;
        let minute = |runtime: &Runtime<App>| runtime.state.preferences.world.sun_minute;
        let start = minute(&runtime);
        runtime.state.diorama = crate::diorama::Diorama::new(start);
        runtime.state.diorama.resize([w, h]);
        let drag = |runtime: &mut Runtime<App>, from: [f32; 2], by: [f32; 2]| {
            runtime.pointer_move(x + from[0], y + from[1]);
            runtime.pointer_down(x + from[0], y + from[1]);
            runtime.frame(0.0);
            runtime.pointer_move(x + from[0] + by[0], y + from[1] + by[1]);
            runtime.frame(0.0);
            runtime.pointer_up(x + from[0] + by[0], y + from[1] + by[1]);
            runtime.frame(0.0);
        };

        let sun = runtime.state.diorama.sun();
        drag(&mut runtime, [w * 0.5, h * 0.9], [80.0, 0.0]);
        assert_eq!(minute(&runtime), start, "looking around keeps the time");
        assert_ne!(runtime.state.diorama.sun(), sun);
        runtime.state.preference_writer.flush();
        assert!(!runtime.state.preferences_path.exists());

        let from = runtime.state.diorama.sun();
        // The grab point is off centre, and the sun must not jump under it.
        drag(&mut runtime, [from[0] + 9.0, from[1] - 6.0], [0.0, 0.0]);
        assert!(minute(&runtime).abs_diff(start) <= 5);
        drag(&mut runtime, from, [2000.0, 400.0]);
        assert_ne!(minute(&runtime), start);
        let saved = saved_preferences(&runtime.state);
        remove_preferences(&runtime.state);
        assert_eq!(saved.world.sun_minute, minute(&runtime));

        // Grab the sun while it still glides to the chosen time.
        runtime.state.preferences.world.sun_minute = 1020;
        runtime.state.diorama = crate::diorama::Diorama::new(720);
        runtime.state.diorama.resize([w, h]);
        let [sx, sy] = runtime.state.diorama.sun();
        runtime.pointer_move(x + sx, y + sy);
        runtime.pointer_down(x + sx, y + sy);
        runtime.frame(0.0);
        runtime.pointer_move(x + sx - 40.0, y + sy);
        runtime.frame(0.0);
        assert_ne!(minute(&runtime), 1020);
        runtime.key(rune::KeyEvent {
            key: rune::Key::Escape,
            mods: rune::Mods::default(),
        });
        runtime.frame(0.0);
        assert_eq!(minute(&runtime), 1020, "a cancelled drag keeps the time");
        runtime.state.preference_writer.flush();
        assert!(!runtime.state.preferences_path.exists());
    }

    #[test]
    fn the_controls_section_toggles_mouse_input_preferences() {
        use rune::{Env, Runtime};

        use crate::app::Page;

        let mut app = test_app();
        app.page = Page::Preferences;
        app.preferences_section = PreferencesSection::Controls;
        let mut runtime =
            Runtime::new(app, crate::view::view, (1120.0, 740.0), Env::new(true, 1.0));
        runtime.frame(0.0);

        assert!(!runtime.state.preferences.invert_mouse);
        assert!(!runtime.state.preferences.invert_scroll);

        press(&mut runtime, "Invert mouse input");
        press(&mut runtime, "Invert mouse scroll");
        assert!(runtime.state.preferences.invert_mouse);
        assert!(runtime.state.preferences.invert_scroll);
        remove_preferences(&runtime.state);
    }

    #[test]
    fn reset_asks_for_confirmation_before_restoring_defaults() {
        use rune::{Env, Runtime};

        use crate::app::Page;

        let mut app = test_app();
        app.page = Page::Preferences;
        app.preferences.set_fov(40.0);
        let mut runtime = Runtime::new(app, crate::view::view, (680.0, 520.0), Env::new(true, 1.0));
        let key = |runtime: &mut Runtime<App>, key| {
            runtime.key(key_event(key));
            runtime.frame(0.0);
        };
        let space = || Key::Text(" ".into());
        runtime.focus_by_role("button", "Reset All Settings");
        key(&mut runtime, space());
        assert!(runtime.state.reset_confirming);
        assert_eq!(runtime.state.preferences.fov, 40.0);

        // A second activation must cancel, not confirm. Both dismissals return focus.
        key(&mut runtime, space());
        assert!(!runtime.state.reset_confirming);
        key(&mut runtime, space());
        assert!(runtime.state.reset_confirming);
        key(&mut runtime, Key::Escape);
        assert!(!runtime.state.reset_confirming);
        assert_eq!(runtime.state.preferences.fov, 40.0);

        key(&mut runtime, space());
        key(&mut runtime, Key::Tab);
        key(&mut runtime, space());
        remove_preferences(&runtime.state);
        assert!(!runtime.state.reset_confirming);
        assert_eq!(runtime.state.preferences.fov, Preferences::default().fov);
    }

    #[test]
    fn sliders_preview_live_commit_the_release_and_restore_a_cancelled_drag() {
        use rune::{Env, Runtime};

        use crate::app::Page;

        let mut app = test_app();
        app.page = Page::Preferences;
        app.preferences_section = PreferencesSection::Controls;
        let mut runtime = Runtime::new(app, crate::view::view, (680.0, 740.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let (x, y) = runtime.find("slider-fov").unwrap();
        let initial = runtime.state.preferences.fov;
        runtime.pointer_down(x - 40.0, y);
        runtime.frame(0.0);
        assert!(runtime.state.preferences.fov < initial);
        runtime.state.preference_writer.flush();
        assert!(!runtime.state.preferences_path.exists());
        // There need not be a move event at the release point.
        runtime.pointer_up(x + SLIDER_WIDTH / 2.0, y);
        runtime.frame(0.0);
        let saved = saved_preferences(&runtime.state);
        assert_eq!(saved.fov, MAX_FOV_DEGREES);

        runtime.focus_by_role("slider", "Mouse sensitivity");
        runtime.key(key_event(Key::Right));
        runtime.frame(0.0);
        let stepped = runtime.state.preferences.sensitivity;
        assert_eq!(stepped, saved.sensitivity + 0.05);
        let (x, y) = runtime.find("slider-sensitivity").unwrap();
        runtime.pointer_down(x, y);
        runtime.frame(0.0);
        let midpoint = (MIN_SENSITIVITY * MAX_SENSITIVITY).sqrt();
        assert!((runtime.state.preferences.sensitivity - midpoint).abs() < 0.01);
        runtime.key(key_event(Key::Escape));
        runtime.frame(0.0);
        assert_eq!(runtime.state.preferences.sensitivity, stepped);
        let saved = saved_preferences(&runtime.state);
        remove_preferences(&runtime.state);
        assert_eq!(saved.sensitivity, stepped);
    }

    #[test]
    fn render_distance_drags_logarithmically_and_steps_in_whole_chunks() {
        use rune::a11y::{Action, ActionData};
        use rune::{Env, Runtime};

        use crate::app::Page;

        const SLIDER: &str = "slider-world-render-distance";
        let mut app = test_app();
        app.page = Page::Preferences;
        app.preferences_section = PreferencesSection::WorldPreviews;
        let mut runtime =
            Runtime::new(app, crate::view::view, (1120.0, 520.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        reveal(&mut runtime, "Render distance");
        let (x, y) = runtime.find(SLIDER).unwrap();
        runtime.pointer_down(x, y);
        runtime.frame(0.0);
        assert_eq!(runtime.state.preferences.world.render_distance, 16);
        runtime.pointer_move(x - SLIDER_WIDTH / 2.0, y);
        runtime.frame(0.0);
        assert_eq!(runtime.state.preferences.world.render_distance, 2);
        runtime.state.preference_writer.flush();
        assert!(!runtime.state.preferences_path.exists());

        runtime.pointer_up(x + SLIDER_WIDTH / 2.0, y);
        runtime.frame(0.0);
        let saved =
            |runtime: &Runtime<App>| saved_preferences(&runtime.state).world.render_distance;
        assert_eq!(saved(&runtime), 128);
        assert_eq!(runtime.find(SLIDER).unwrap().0, x);
        runtime.focus_by_role("slider", "Render distance");
        for (key, chunks) in [(Key::Left, 127), (Key::Right, 128)] {
            runtime.key(key_event(key));
            runtime.frame(0.0);
            assert_eq!(saved(&runtime), chunks);
        }

        assert!(runtime.accessibility_action(
            SLIDER,
            Action::SetValue,
            Some(ActionData::NumericValue(35.75)),
        ));
        runtime.frame(0.0);
        assert_eq!(saved(&runtime), 36);
        remove_preferences(&runtime.state);
    }

    #[test]
    fn save_previews_hide_world_controls_preserve_choices_and_reset_only_distance_and_fog() {
        use rune::{Env, Runtime};

        use crate::app::Page;

        let mut app = test_app();
        app.page = Page::Preferences;
        app.preferences_section = PreferencesSection::WorldPreviews;
        app.preferences.world_orthographic = false;
        app.preferences.world = WorldSettings {
            background: WorldBackground::Sky,
            sun_minute: WorldSettings::MIN_SUN_MINUTE,
            highlight_cut: false,
            transition: ColumnTransition::Grow,
            ..WorldSettings::default()
        };
        let mut runtime =
            Runtime::new(app, crate::view::view, (1120.0, 520.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        reveal(&mut runtime, "Render distance");
        runtime.focus_by_role("slider", "Render distance");
        runtime.key(key_event(Key::Left));
        runtime.frame(0.0);
        assert_eq!(saved_preferences(&runtime.state).world.render_distance, 23);
        press(&mut runtime, "Distance fog");
        reveal(&mut runtime, "Enable save previews");
        press(&mut runtime, "Enable save previews");
        assert!(!runtime.state.preferences.world.enabled);
        let saved = saved_preferences(&runtime.state).world;
        assert!(!saved.enabled);
        assert_eq!(saved.render_distance, 23);
        assert!(!saved.fog);

        // Rune lists outgoing elements until their exit transitions finish.
        settle(&mut runtime);
        let elements = runtime.elements();
        for label in [
            time_label(),
            "Sky background for streamed worlds",
            "Perspective view for streamed worlds",
            "Use the Grow transition",
            "Render distance",
            "Distance fog",
            "Reset distance and fog",
        ] {
            assert!(
                !elements.iter().any(|e| e.label.as_deref() == Some(label)),
                "{label} should be hidden in region file mode"
            );
        }
        assert!(!runtime.accessibility_action(
            "slider-world-render-distance",
            rune::a11y::Action::Increment,
            None,
        ));

        press(&mut runtime, "Whole saves");
        assert!(saved_preferences(&runtime.state).world.enabled);
        runtime.focus_by_role("radio", "Whole saves");
        runtime.key(key_event(Key::Right));
        runtime.frame(0.0);
        assert!(!saved_preferences(&runtime.state).world.enabled);
        runtime.key(key_event(Key::Left));
        settle(&mut runtime);
        let restored = saved_preferences(&runtime.state).world;
        assert!(restored.enabled);
        assert_eq!(restored.render_distance, 23);
        assert!(!restored.fog);

        reveal(&mut runtime, "Reset distance and fog");
        press(&mut runtime, "Reset distance and fog");
        let saved = saved_preferences(&runtime.state);
        remove_preferences(&runtime.state);
        assert!(saved.world.enabled);
        assert_eq!(saved.world.render_distance, 24);
        assert!(saved.world.fog);
        assert_eq!(saved.world.background, WorldBackground::Sky);
        assert_eq!(saved.world.sun_minute, WorldSettings::MIN_SUN_MINUTE);
        assert!(!saved.world.highlight_cut);
        assert_eq!(saved.world.transition, ColumnTransition::Grow);
        assert!(!saved.world_orthographic);
    }
}
