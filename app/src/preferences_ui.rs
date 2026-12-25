//! The preferences page: appearance, camera feel, key bindings, preview workers, and update
//! behaviour. Every change saves immediately through `App::save_preferences`.
//!
//! The window's sidebar lists the [`PreferencesSection`]s and the main pane shows the selected
//! one. List sections use [`group`]s of [`setting`] rows.
//!
//! Key recording reads [`PhysicalInput`]: a key that typed text records that text, and one
//! without text (modifiers, navigation, function keys) records its physical chord. Text a host
//! delivers with no key behind it still arrives as a logical [`KeyEvent`].

use rune::{
    Align, Anim, Cursor, Drag, El, Key, KeyEvent, LiveRegion, Mods, Phase, PhysicalInput,
    PhysicalKeyCode, PointerEvent, Shadow, Shape, Spring, SpringPair, TextStyle, Transition, Tx,
    canvas_with, col, el, icon, row, text,
};
use rune_kit::shell::{Sidebar, SidebarRow};
use rune_kit::{Button, ButtonVariant, ControlSize, Divider, Kit, SegmentedControl, Switch};

use crate::app::App;
use crate::icons::Icon;
use crate::preferences::{
    Action, Conflict, KeyChord, MAX_FOV_DEGREES, MAX_SENSITIVITY, MIN_FOV_DEGREES, MIN_SENSITIVITY,
    Mode, PreviewSettings, Theme, WorldBackground, WorldSettings, key_chord,
    key_chord_from_physical,
};
use crate::render::scene::ColumnTransition;
use crate::update::{Source, State as UpdateState};
use crate::view::instant_exit;

/// The widest a section's column grows, its side padding included.
const CONTENT_WIDTH: f32 = 680.0;
/// Points from a group's edge to its rows' text. Group titles and notes share it, so every
/// line of copy in a section starts at the same x.
const ROW_INSET: f32 = 14.0;
/// A single-line row's height; rows with an explanation grow past it.
const ROW_HEIGHT: f32 = 44.0;
/// A slider's track length, knob included.
const SLIDER_WIDTH: f32 = 168.0;
const SLIDER_KNOB: f32 = 16.0;

/// A focused area of the preferences page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PreferencesSection {
    #[default]
    Appearance,
    Library,
    WorldPreviews,
    Controls,
    Performance,
    Updates,
}

impl PreferencesSection {
    const ALL: [PreferencesSection; 6] = [
        PreferencesSection::Appearance,
        PreferencesSection::Library,
        PreferencesSection::WorldPreviews,
        PreferencesSection::Controls,
        PreferencesSection::Performance,
        PreferencesSection::Updates,
    ];

    pub(crate) fn title(self) -> &'static str {
        match self {
            PreferencesSection::Appearance => "Appearance",
            PreferencesSection::Library => "Library",
            PreferencesSection::Controls => "Controls",
            PreferencesSection::WorldPreviews => "World Previews",
            PreferencesSection::Performance => "Performance",
            PreferencesSection::Updates => "Updates",
        }
    }

    fn glyph(self) -> &'static rune::Icon {
        match self {
            PreferencesSection::Appearance => Icon::Color.glyph(),
            PreferencesSection::Library => Icon::OpenFolder.glyph(),
            PreferencesSection::Controls => Icon::Keyboard.glyph(),
            PreferencesSection::WorldPreviews => Icon::Globe.glyph(),
            PreferencesSection::Performance => Icon::Gauge.glyph(),
            PreferencesSection::Updates => Icon::ArrowDownload.glyph(),
        }
    }
}

/// The section list for the window's sidebar, with the return action and reset at its foot.
pub fn sidebar(s: &App, k: &Kit, footer: El) -> El {
    let mut sidebar = Sidebar::new()
        .label("Preferences sections")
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
                        tx.scroll_to_instant("preferences-scroll", 0.0, 0.0);
                    }
                })
                .build(k)
                .key(format!("section-{}", section.title())),
        );
    }
    let (key, reset) = if s.reset_confirming {
        let confirm = row()
            .label("Confirm")
            .w_full()
            .h(32.0)
            .pl(8.0)
            .pr(8.0)
            .gap(6.0)
            .center_y()
            .radius(k.radius.md)
            .motion(k.motion.control)
            .hover_group()
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .child(
                icon(Icon::Refresh.glyph(), 16.0)
                    .color(k.c.danger.fg)
                    .a11y_hidden(),
            )
            .child(
                text("Confirm")
                    .key("confirm-label")
                    .font(k.ty.ui)
                    .color(k.c.danger.fg)
                    .truncate()
                    .grow(1.0)
                    .shrink()
                    .a11y_hidden(),
            );
        (
            "confirm-reset-settings",
            k.interactive(confirm)
                .on_press(|s: &mut App| reset_all(s))
                .role("button"),
        )
    } else {
        (
            "reset-settings",
            SidebarRow::new("Reset All Settings")
                .icon(Icon::Refresh.glyph())
                .height(32.0)
                .on_select(|s: &mut App, _: &mut Tx| s.reset_confirming = true)
                .build(k),
        )
    };
    sidebar.footer(reset.key(key)).footer(footer).build(k)
}

fn reset_all(s: &mut App) {
    s.preferences.reset();
    s.reset_confirming = false;
    s.preferences_section = PreferencesSection::default();
    s.recording = None;
    s.notice = Some("Settings reset to defaults.".to_owned());
    s.save_preferences();
}

/// The shell supplies the sidebar and the title.
pub fn view(s: &App, k: &Kit) -> El {
    let groups = match s.preferences_section {
        PreferencesSection::Appearance => return appearance(s, k),
        PreferencesSection::Library => vec![library(s, k)],
        PreferencesSection::WorldPreviews => world_previews(s, k),
        PreferencesSection::Controls => controls(s, k),
        PreferencesSection::Performance => performance(s, k),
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
                    .key(s.preferences_section.title())
                    .transition(instant_exit(
                        Transition::offset(0.0, 10.0).combined(Transition::opacity()),
                    ))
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
        .gap(24.0)
        .center_y()
        .child(copy.grow(1.0).min_w(0.0))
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
    disabled: bool,
    toggle: impl Fn(&mut App) + 'static,
) -> El {
    let control = Switch::new(checked)
        .label(label)
        .hide_label()
        .disabled(disabled)
        .on_toggle(toggle)
        .build(k)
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
    let theme_description = "Choose between light/dark theme.";
    let theme = SegmentedControl::new(&["System", "Light", "Dark"], Some(selected))
        .label("Theme")
        .width(Some(232.0))
        .on_pick(|s: &mut App, index, _| {
            s.preferences.set_theme(match index {
                1 => Theme::Light,
                2 => Theme::Dark,
                _ => Theme::System,
            });
            s.save_preferences();
        })
        .build(k)
        .description(theme_description);

    let footer = col()
        .items_center()
        .gap(9.0)
        .child(col().key(THEME_DOCK).px(5.0).py(5.0).child(theme));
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
    let place = folder.map_or_else(|| "None".to_owned(), |folder| folder.display().to_string());
    let mut actions = row().gap(8.0).center_y();
    if folder.is_some() {
        actions = actions.child(
            Button::new("Clear")
                .variant(ButtonVariant::GhostMuted)
                .on_press(|s: &mut App, _: &mut Tx| s.set_launch_folder(None))
                .build(k)
                .key("clear-launch-folder")
                .description("Start without a folder"),
        );
    }
    actions = actions.child(
        Button::new("Choose…")
            .disabled(s.choosing)
            .on_press(App::choose_launch_folder)
            .build(k)
            .key("choose-launch-folder")
            .description(format!("Folder to open at launch: {place}")),
    );
    group(
        k,
        "library",
        None,
        vec![setting(
            k,
            "launch-folder",
            "Open at launch",
            Some(&place),
            actions,
        )],
        Some(note(
            k,
            "This folder opens in the sidebar with everything below it each time the app starts.",
        )),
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
            Self::World(ortho) => s.preferences.world_orthographic == ortho,
            Self::Schematic(ortho) => s.preferences.schematic_orthographic == ortho,
            Self::Background(background) => s.preferences.world.background == background,
            Self::Transition(t) => s.preferences.world.transition == t,
        }
    }

    fn choose(self, s: &mut App) {
        if self.selected(s) {
            return;
        }
        match self {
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
    let transitions = group(
        k,
        "transitions",
        Some("Chunk transitions"),
        vec![preview_row(
            s,
            k,
            ColumnTransition::ALL.map(PreviewChoice::Transition),
        )],
        Some(note(k, "Choose how chunks appear and disappear.")),
    );
    let sun = group(
        k,
        "sun",
        Some("Sun"),
        vec![row().w_full().h(400.0).child(sun_pane(s, k))],
        Some(note(
            k,
            "Drag the sun to change the time of day and the shadows in streamed worlds. Drag anywhere else to look around, and double-click to return.",
        )),
    );
    let background = group(
        k,
        "background",
        Some("World background"),
        vec![preview_row(
            s,
            k,
            WorldBackground::ALL.map(PreviewChoice::Background),
        )],
        Some(note(
            k,
            "Original keeps exported images transparent. Sky and Floating islands follow the time chosen above and appear in exports; Floating islands adds clouds below the world. Shader packs draw their own sky.",
        )),
    );
    vec![
        sun,
        background,
        projection(s, k, PreviewChoice::World, "World projection"),
        transitions,
    ]
}

fn set_sun(s: &mut App, minute: u32) {
    s.preferences.world.sun_minute =
        minute.clamp(WorldSettings::MIN_SUN_MINUTE, WorldSettings::MAX_SUN_MINUTE);
    s.request_frame();
}

/// The [`crate::diorama::Diorama`], with the whole pane as its slider.
fn sun_pane(s: &App, k: &Kit) -> El {
    const STEP: i32 = 15;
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
        .label("Time of day")
        .description("Moves the sun and the shadows in streamed worlds.")
        .range_value(f64::from(minute), f64::from(first), f64::from(last))
        .range_step(f64::from(STEP))
        .a11y_value(time)
        .focusable(true)
        .focus_ring(2.0, 2.0, k.c.border_focus)
        .on_step(|s: &mut App, steps, _| {
            let minute = s.preferences.world.sun_minute;
            set_sun(s, minute.saturating_add_signed(steps * STEP));
            s.save_preferences();
        })
        .on_step_limit(move |s: &mut App, end, _| {
            set_sun(s, if end { last } else { first });
            s.save_preferences();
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
                set_sun(s, (minute / 5.0).round() as u32 * 5);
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
        vec![preview_row(s, k, [pane(true), pane(false)])],
        Some(note(
            k,
            "Orthographic keeps distant blocks the same size. Spectator mode always uses perspective.",
        )),
    )
}

fn preview_row(s: &App, k: &Kit, panes: impl IntoIterator<Item = PreviewChoice>) -> El {
    row()
        .w_full()
        .h(256.0)
        .padding(12.0)
        .gap(12.0)
        .children(panes.into_iter().map(|pane| preview_choice(s, k, pane)))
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

fn preview_choice(s: &App, k: &Kit, choice: PreviewChoice) -> El {
    let chosen = choice.selected(s);
    let title = match choice {
        PreviewChoice::World(true) | PreviewChoice::Schematic(true) => "Orthographic",
        PreviewChoice::World(false) | PreviewChoice::Schematic(false) => "Perspective",
        PreviewChoice::Background(WorldBackground::Original) => "Original",
        PreviewChoice::Background(WorldBackground::Sky) => "Sky",
        PreviewChoice::Background(WorldBackground::FloatingIslands) => "Floating islands",
        PreviewChoice::Transition(ColumnTransition::Rise) => "Rise",
        PreviewChoice::Transition(ColumnTransition::Grow) => "Grow",
    };
    let label = match choice {
        PreviewChoice::World(_) => format!("{title} view for streamed worlds"),
        PreviewChoice::Schematic(_) => format!("{title} view for schematics"),
        PreviewChoice::Background(_) => format!("{title} background for streamed worlds"),
        PreviewChoice::Transition(_) => format!("Use the {title} transition"),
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
    preview_pane(s, k, PreviewPane::Choice(choice), chosen, heading)
        .cursor(Cursor::Pointer)
        .role("button")
        .focusable(true)
        .focus_ring(2.0, 2.0, k.c.border_focus)
        .a11y_selected(chosen)
        .label(label)
        .on_press(move |s: &mut App| choice.choose(s))
}

fn controls(s: &App, k: &Kit) -> Vec<El> {
    vec![
        camera(s, k),
        projection(s, k, PreviewChoice::Schematic, "Schematic projection"),
        bindings(s, k, Mode::Preview, None),
        bindings(
            s,
            k,
            Mode::Spectator,
            Some(note(k, "Use the mouse wheel to adjust flight speed.")),
        ),
    ]
}

fn camera(s: &App, k: &Kit) -> El {
    let sensitivity = s.preferences.sensitivity;
    let fov = s.preferences.fov;
    let invert_mouse = toggle_setting(
        k,
        "invert-mouse",
        "Invert mouse input",
        "Reverse the direction of mouse drag and spectator control.",
        s.preferences.invert_mouse,
        false,
        |s: &mut App| {
            let enabled = !s.preferences.invert_mouse;
            s.preferences.set_invert_mouse(enabled);
            s.save_preferences();
        },
    );
    let invert_scroll = toggle_setting(
        k,
        "invert-scroll",
        "Invert mouse scroll",
        "Reverse scrolling for zoom, layer selection, and flight speed.",
        s.preferences.invert_scroll,
        false,
        |s: &mut App| {
            let enabled = !s.preferences.invert_scroll;
            s.preferences.set_invert_scroll(enabled);
            s.save_preferences();
        },
    );
    group(
        k,
        "controls-camera",
        Some("Camera feel"),
        vec![
            invert_mouse,
            invert_scroll,
            slider_setting(
                k,
                Slider {
                    key: "sensitivity",
                    label: "Mouse sensitivity",
                    description: "How far the spectator camera turns for a given pointer movement.",
                    readout: format!("{:.0}%", sensitivity * 100.0),
                    value: sensitivity,
                    range: SliderRange {
                        min: MIN_SENSITIVITY,
                        max: MAX_SENSITIVITY,
                        step: 0.05,
                        grain: 0.01,
                        log: true,
                    },
                    disabled: false,
                    get: |s| s.preferences.sensitivity,
                    set: |s, value| s.preferences.set_sensitivity(value),
                },
            ),
            slider_setting(
                k,
                Slider {
                    key: "fov",
                    label: "Field of view",
                    description: "Vertical field of view in spectator mode.",
                    readout: format!("{fov:.0}°"),
                    value: fov,
                    range: SliderRange {
                        min: MIN_FOV_DEGREES,
                        max: MAX_FOV_DEGREES,
                        step: 1.0,
                        grain: 1.0,
                        log: false,
                    },
                    disabled: false,
                    get: |s| s.preferences.fov,
                    set: |s, value| s.preferences.set_fov(value),
                },
            ),
        ],
        None,
    )
}

fn bindings(s: &App, k: &Kit, mode: Mode, note: Option<El>) -> El {
    let title = format!("{} camera", mode.title());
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
        "Press a key".to_owned()
    } else if keys.is_empty() {
        "Not bound".to_owned()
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
            "Press a key or modifier. Escape cancels; Backspace clears."
        } else {
            "Press to record a key for this action."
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
            if s.recording == Some(action) {
                s.recording = None;
                s.notice = None;
                tx.announce(
                    format!("{} recording cancelled.", action.title()),
                    LiveRegion::Polite,
                );
            } else {
                s.recording = Some(action);
                s.notice = None;
                tx.announce(
                    format!("Recording {}. Press a key or modifier.", action.title()),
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
            text("Press a key…")
                .key("record-prompt")
                .font(k.ty.ui_compact)
                .color(k.c.text_muted)
        } else {
            let value = if keys.is_empty() {
                text("Not bound")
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
                            text("Edit")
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
            s.notice = Some("Key recording cancelled.".to_owned());
            tx.announce("Key recording cancelled.", LiveRegion::Polite);
        }
        return true;
    };
    if !*pressed || *repeat {
        return true;
    }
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
    if let Some(key) = key_chord_from_physical(*key, *mods) {
        assign(s, action, key, tx);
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
        assign(s, action, key, tx);
    }
    true
}

fn assign(s: &mut App, action: Action, key: KeyChord, tx: &mut Tx) {
    match s.preferences.assign_binding(action, key) {
        Ok(()) => {
            let message = format!(
                "{} set to {}.",
                action.title(),
                s.preferences.binding(action).label()
            );
            s.recording = None;
            s.notice = Some(message.clone());
            s.save_preferences();
            tx.announce(message, LiveRegion::Polite);
        }
        Err(Conflict { action: used }) => {
            let message = format!("{} is already used by {}.", key.label(), used.title());
            s.notice = Some(message.clone());
            tx.announce(message, LiveRegion::Assertive);
        }
    }
}

fn cancel(s: &mut App, action: Action, tx: &mut Tx) {
    s.recording = None;
    s.notice = None;
    tx.announce(
        format!("{} recording cancelled.", action.title()),
        LiveRegion::Polite,
    );
}

fn clear(s: &mut App, action: Action, tx: &mut Tx) {
    s.preferences.clear_binding(action);
    s.recording = None;
    let message = format!("{} cleared.", action.title());
    s.notice = Some(message.clone());
    s.save_preferences();
    tx.announce(message, LiveRegion::Polite);
}

fn performance(s: &App, k: &Kit) -> Vec<El> {
    let preview = s.preferences.preview;
    let chunking_description = if preview.multithreading_enabled {
        "Smaller chunks reduce peak meshing memory and allow cancellation between chunks. Turn off multithreading to change this."
    } else {
        "Smaller chunks reduce peak meshing memory and allow cancellation between chunks."
    };
    let chunking = toggle_setting(
        k,
        "chunking",
        "Separate geometry into chunks",
        chunking_description,
        preview.chunking_enabled,
        preview.multithreading_enabled,
        |s: &mut App| {
            let enabled = !s.preferences.preview.chunking_enabled;
            s.preferences.set_chunking(enabled);
            s.save_preferences();
        },
    );
    let chunk_size = slider_setting(
        k,
        Slider {
            key: "chunk-size",
            label: "Chunk size",
            description: "The edge length, in blocks, of each geometry chunk.",
            readout: preview.chunk_size.to_string(),
            value: chunk_size_index(preview.chunk_size),
            range: SliderRange {
                min: 0.0,
                max: (PreviewSettings::CHUNK_SIZES.len() - 1) as f32,
                step: 1.0,
                grain: 1.0,
                log: false,
            },
            disabled: !preview.chunking_enabled,
            get: |s| chunk_size_index(s.preferences.preview.chunk_size),
            set: |s, index| {
                if let Some(size) = PreviewSettings::CHUNK_SIZES.get(index as usize) {
                    s.preferences.set_chunk_size(*size);
                }
            },
        },
    );
    let multithreading_description = if preview.chunking_enabled {
        "Uses more CPU cores while preparing and meshing a schematic."
    } else {
        "Uses more CPU cores while preparing and meshing a schematic. Turn on chunking to use multithreading."
    };
    let multithreading = toggle_setting(
        k,
        "multithreading",
        "Enable multithreading",
        multithreading_description,
        preview.multithreading_enabled,
        !preview.chunking_enabled,
        |s: &mut App| {
            let enabled = !s.preferences.preview.multithreading_enabled;
            s.preferences.set_multithreading(enabled);
            s.save_preferences();
        },
    );
    let threaded = preview.chunking_enabled && preview.multithreading_enabled;
    let thread_count = slider_setting(
        k,
        Slider {
            key: "threads",
            label: "Worker threads",
            description: if threaded {
                "The number of worker threads used while meshing."
            } else {
                "The number of worker threads used while meshing. Unavailable while chunking or multithreading is off."
            },
            readout: preview.thread_count.to_string(),
            value: f32::from(preview.thread_count),
            range: SliderRange {
                min: f32::from(PreviewSettings::MIN_THREADS),
                max: f32::from(PreviewSettings::MAX_THREADS),
                step: 1.0,
                grain: 1.0,
                log: false,
            },
            disabled: !threaded,
            get: |s| f32::from(s.preferences.preview.thread_count),
            set: |s, count| s.preferences.set_thread_count(count as u8),
        },
    );
    let footer = row()
        .key("preview-footer")
        .w_full()
        .gap(16.0)
        .center_y()
        .child(
            note(k, "Changes apply the next time you open a schematic.")
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            Button::new("Reset preview settings")
                .icon(Icon::Refresh.glyph())
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|s: &mut App| {
                    s.preferences.preview = PreviewSettings::default();
                    s.notice = Some("Preview settings reset.".to_owned());
                    s.save_preferences();
                })
                .build(k)
                .key("reset-preview-settings"),
        );
    let world_enabled = s.preferences.world.enabled;
    let world_distance = s.preferences.world.render_distance;
    let world_memory = s.preferences.world.memory_mb;
    let world_streaming = toggle_setting(
        k,
        "world-streaming",
        "Stream nearby regions",
        "Load full-height columns as you move horizontally. Applies to neighbouring Anvil files in a region/ folder.",
        world_enabled,
        false,
        |s: &mut App| {
            let enabled = !s.preferences.world.enabled;
            s.preferences.set_world_enabled(enabled);
            s.save_preferences();
        },
    );
    let world_distance_slider = slider_setting(
        k,
        Slider {
            key: "world-render-distance",
            label: "Render distance",
            description: "Horizontal radius around the camera, measured in 16-block chunks.",
            readout: format!(
                "{world_distance} chunks ({} blocks)",
                world_distance * WorldSettings::COLUMN_BLOCKS
            ),
            value: world_distance as f32,
            range: SliderRange {
                min: WorldSettings::MIN_DISTANCE as f32,
                max: WorldSettings::MAX_DISTANCE as f32,
                step: 1.0,
                grain: 1.0,
                log: false,
            },
            disabled: !world_enabled,
            get: |s| s.preferences.world.render_distance as f32,
            set: |s, distance| s.preferences.set_world_distance(distance as u32),
        },
    );
    let world_fog = toggle_setting(
        k,
        "world-fog",
        "Distance fog",
        "Soften distant terrain edges while keeping nearby cut faces clear.",
        s.preferences.world.fog,
        !world_enabled,
        |s: &mut App| {
            s.preferences.world.fog = !s.preferences.world.fog;
            s.save_preferences();
            s.request_frame();
        },
    );
    let world_memory_slider = slider_setting(
        k,
        Slider {
            key: "world-memory-budget",
            label: "Memory budget",
            description: "Reduce the loaded radius when terrain exceeds this budget.",
            readout: format!("{world_memory} MiB"),
            value: world_memory as f32,
            range: SliderRange {
                min: WorldSettings::MIN_MEMORY_MB as f32,
                max: WorldSettings::MAX_MEMORY_MB as f32,
                step: 64.0,
                grain: 64.0,
                log: false,
            },
            disabled: !world_enabled,
            get: |s| s.preferences.world.memory_mb as f32,
            set: |s, memory| s.preferences.set_world_memory(memory as u32),
        },
    );
    let world_footer = row()
        .key("world-footer")
        .w_full()
        .gap(16.0)
        .center_y()
        .child(
            note(k, "Changes apply to the active world.")
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            Button::new("Reset world settings")
                .icon(Icon::Refresh.glyph())
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|s: &mut App| {
                    s.preferences.world = WorldSettings::default();
                    s.notice = Some("World settings reset.".to_owned());
                    s.save_preferences();
                })
                .build(k)
                .key("reset-world-settings"),
        );
    vec![
        group(
            k,
            "preview",
            Some("Preview preparation"),
            vec![chunking, chunk_size, multithreading, thread_count],
            Some(footer),
        ),
        group(
            k,
            "world",
            Some("Minecraft worlds"),
            vec![
                world_streaming,
                world_distance_slider,
                world_fog,
                world_memory_slider,
            ],
            Some(world_footer),
        ),
    ]
}

fn chunk_size_index(size: u32) -> f32 {
    PreviewSettings::CHUNK_SIZES
        .iter()
        .position(|chunk| *chunk == size)
        .unwrap_or_default() as f32
}

const APPIMAGE_UPDATE_URL: &str = "https://github.com/AppImageCommunity/AppImageUpdate/issues";

fn updates(s: &App, k: &Kit) -> Vec<El> {
    let mut rows = Vec::new();
    match &s.update_mode {
        crate::update::Mode::SelfUpdate => {
            rows.push(toggle_setting(
                k,
                "auto-update",
                "Check for updates automatically",
                "When off, no update check runs at launch and the download source is hidden.",
                s.preferences.auto_update,
                false,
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
                let source_description = "Where update checks and downloads come from.";
                let source = SegmentedControl::new(&["GitHub", "Cloudflare"], Some(selected))
                    .label("Update source")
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
                    "Update source",
                    Some(source_description),
                    source,
                ));
                let in_flight = matches!(
                    &s.update_state,
                    UpdateState::Checking | UpdateState::Installing
                );
                let mut actions = row().gap(8.0).center_y().child(
                    Button::new("Check for updates")
                        .icon(Icon::Refresh.glyph())
                        .disabled(in_flight)
                        .on_press(|s: &mut App| s.check_update())
                        .build(k)
                        .key("check-updates"),
                );
                if matches!(&s.update_state, UpdateState::Available(_)) {
                    actions = actions.child(
                        Button::new("Install update")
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
            Some(
                "This build is an AppImage. Updates are installed with AppImageUpdate; the download source is not configurable here.",
            ),
            Some(
                Button::new("Check with AppImageUpdate")
                    .icon(Icon::ArrowDownload.glyph())
                    .on_press(|_: &mut App, tx: &mut Tx| {
                        let _ = tx.open_url(APPIMAGE_UPDATE_URL);
                    })
                    .build(k)
                    .key("check-appimage-update"),
            ),
        )),
        _ => rows.push(version_row(
            s,
            k,
            Some(
                "Updates are managed by your package manager. Update actions and the download source are unavailable in this build.",
            ),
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
            "Checking for updates…".to_owned(),
            k.c.text_muted,
            Icon::Info.glyph(),
        ),
        UpdateState::Current => (
            "Litematica Preview is up to date.".to_owned(),
            k.c.success.fg,
            Icon::Checkmark.glyph(),
        ),
        UpdateState::Available(release) => (
            format!("Version {} is available.", release.version),
            k.c.text_base,
            Icon::ArrowDownload.glyph(),
        ),
        UpdateState::Installing => (
            "Installing the update…".to_owned(),
            k.c.text_muted,
            Icon::Info.glyph(),
        ),
        UpdateState::Installed => (
            "Update installed. Restart Litematica Preview to finish.".to_owned(),
            k.c.success.fg,
            Icon::Checkmark.glyph(),
        ),
        UpdateState::Failed(error) => (
            format!("The update could not be completed: {error}"),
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

/// How a slider's value spans its track.
#[derive(Clone, Copy)]
struct SliderRange {
    min: f32,
    max: f32,
    /// What one arrow key moves the value by.
    step: f32,
    /// What every set value rounds to.
    grain: f32,
    /// Spaces the track geometrically, so every doubling takes the same travel.
    log: bool,
}

impl SliderRange {
    fn position(self, value: f32) -> f32 {
        let position = if self.log {
            (value / self.min).ln() / (self.max / self.min).ln()
        } else {
            (value - self.min) / (self.max - self.min)
        };
        position.clamp(0.0, 1.0)
    }

    fn value(self, position: f32) -> f32 {
        let position = position.clamp(0.0, 1.0);
        self.snap(if self.log {
            self.min * (self.max / self.min).powf(position)
        } else {
            self.min + position * (self.max - self.min)
        })
    }

    fn snap(self, value: f32) -> f32 {
        ((value / self.grain).round() * self.grain).clamp(self.min, self.max)
    }
}

/// A slider row: what it shows, and how it reads and writes the preference behind it.
struct Slider<'a> {
    key: &'a str,
    label: &'a str,
    description: &'a str,
    readout: String,
    value: f32,
    range: SliderRange,
    disabled: bool,
    get: fn(&App) -> f32,
    set: fn(&mut App, f32),
}

/// A knob on a track with the value read out beside it. A press on the track jumps the knob
/// there; a drag that starts on the knob keeps the knob where it was grabbed. Arrow keys step,
/// Home and End go to the ends. The value saves after each step and at the end of a drag.
fn slider_setting(k: &Kit, slider: Slider) -> El {
    let Slider {
        key,
        label,
        description,
        readout,
        value,
        range,
        disabled,
        get,
        set,
    } = slider;
    let height = 20.0;
    let rail = 4.0;
    let travel = SLIDER_WIDTH - SLIDER_KNOB;
    let knob_at = move |value: f32| SLIDER_KNOB / 2.0 + range.position(value) * travel;
    let on_knob = move |x: f32, value: f32| (x - knob_at(value)).abs() <= SLIDER_KNOB / 2.0 + 2.0;
    let value_at = move |x: f32| range.value((x - SLIDER_KNOB / 2.0) / travel);
    let position = range.position(value);
    let knob = el()
        .key("knob")
        .size(SLIDER_KNOB, SLIDER_KNOB)
        .absolute(position * travel, (height - SLIDER_KNOB) / 2.0)
        .radius(SLIDER_KNOB / 2.0)
        .fill(k.c.knob)
        .box_shadow(Shadow {
            spread: 0.5,
            color: k.c.border_strong,
            ..Default::default()
        })
        .motion(k.motion.control)
        .a11y_hidden();
    let mut track = el()
        .key(format!("slider-{key}"))
        .role("slider")
        .label(label)
        .description(description)
        .range_value(f64::from(value), f64::from(range.min), f64::from(range.max))
        .range_step(f64::from(range.step))
        .a11y_value(readout.clone())
        .disabled(disabled)
        .size(SLIDER_WIDTH, height)
        .radius(height / 2.0)
        .child(
            el().key("rail")
                .size(SLIDER_WIDTH, rail)
                .absolute(0.0, (height - rail) / 2.0)
                .radius(rail / 2.0)
                .fill(k.c.layer_03)
                .a11y_hidden(),
        )
        .child(
            el().key("fill")
                .size(SLIDER_KNOB / 2.0 + position * travel, rail)
                .absolute(0.0, (height - rail) / 2.0)
                .radius(rail / 2.0)
                .fill(k.c.bg_accent)
                .motion(k.motion.control)
                .a11y_hidden(),
        )
        .child(k.elevate(knob, &k.elevation.knob));
    track = if disabled {
        track.layer_opacity(0.5)
    } else {
        track
            .focus_ring(2.0, 2.0, k.c.border_focus)
            .on_step(move |s: &mut App, steps, _| {
                set(s, range.snap(get(s) + steps as f32 * range.step));
                s.save_preferences();
            })
            .on_step_limit(move |s: &mut App, end, _| {
                set(s, if end { range.max } else { range.min });
                s.save_preferences();
            })
            .on_drag(
                move |s: &mut App, d: &mut Drag, tx: &mut Tx| match d.phase {
                    Phase::Down => {
                        d.data = get(s);
                        if !on_knob(d.x, d.data) {
                            set(s, value_at(d.x));
                        }
                    }
                    Phase::Move => {
                        let grab = if on_knob(d.start_x, d.data) {
                            d.start_x - knob_at(d.data)
                        } else {
                            0.0
                        };
                        set(s, value_at(d.x - grab));
                        tx.instant();
                    }
                    Phase::Up => {
                        if d.cancelled() {
                            set(s, d.data);
                        }
                        s.save_preferences();
                    }
                },
            )
    };
    let control = row()
        .key(format!("slider-row-{key}"))
        .gap(12.0)
        .center_y()
        .child(track)
        .child(
            text(readout)
                .key("readout")
                .min_w(44.0)
                .align(Align::End)
                .font(TextStyle {
                    features: "'tnum' 1",
                    ..k.ty.ui
                })
                .color(if disabled {
                    k.c.text_faint
                } else {
                    k.c.text_muted
                })
                .a11y_hidden(),
        );
    setting(k, key, label, Some(description), control)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preferences::{HoldKey, Preferences};

    fn test_app() -> App {
        let mut app = App::new();
        app.preferences = Preferences::default();
        app.preferences_path = std::env::temp_dir().join(format!(
            "litematica-preview-recording-{}.json",
            std::process::id()
        ));
        app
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
    }

    #[test]
    fn a_focused_recorder_records_the_layout_text_of_the_physical_key() {
        use rune::{Env, Runtime};

        use crate::app::Page;

        let mut app = test_app();
        app.page = Page::Preferences;
        app.preferences_section = PreferencesSection::Controls;
        app.recording = Some(Action::FlyForward);
        let mut runtime =
            Runtime::new(app, crate::view::view, (1120.0, 740.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let (x, y) = runtime
            .find("record-flyForward")
            .expect("recorder is in view");
        runtime.pointer_move(x, y);
        runtime.pointer_down(x, y);
        runtime.pointer_up(x, y);
        runtime.frame(0.0);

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
        for _ in 0..30 {
            runtime.frame(1.0 / 60.0);
        }
    }

    #[test]
    fn projection_previews_save_independently_alongside_the_transition_choice() {
        use rune::{Env, Runtime};

        use crate::app::Page;

        let mut app = test_app();
        app.page = Page::Preferences;
        app.preferences_section = PreferencesSection::Controls;
        app.preferences.world.transition = ColumnTransition::Rise;
        app.preferences_path = std::env::temp_dir().join(format!(
            "litematica-preview-projection-{}.json",
            std::process::id()
        ));
        let mut runtime =
            Runtime::new(app, crate::view::view, (1120.0, 520.0), Env::new(true, 1.0));
        runtime.frame(0.0);

        press(&mut runtime, "Orthographic view for schematics");
        let saved = Preferences::load(&runtime.state.preferences_path).unwrap();
        assert!(saved.schematic_orthographic);
        assert!(saved.world_orthographic);

        press(&mut runtime, "World Previews");
        runtime.frame(1.0);
        reveal(&mut runtime, "Perspective view for streamed worlds");
        press(&mut runtime, "Perspective view for streamed worlds");
        press(&mut runtime, "Perspective view for streamed worlds");
        reveal(&mut runtime, "Use the Grow transition");
        press(&mut runtime, "Use the Grow transition");
        let saved = Preferences::load(&runtime.state.preferences_path).unwrap();
        std::fs::remove_file(&runtime.state.preferences_path).unwrap();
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
        app.preferences_path = std::env::temp_dir().join(format!(
            "litematica-preview-background-{}.json",
            std::process::id()
        ));
        let mut runtime =
            Runtime::new(app, crate::view::view, (1120.0, 740.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let saved = |runtime: &Runtime<App>| {
            Preferences::load(&runtime.state.preferences_path)
                .unwrap()
                .world
                .background
        };

        reveal(&mut runtime, ISLANDS);
        press(&mut runtime, ORIGINAL);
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
            runtime.focus_by_role("button", label);
            // Space presses a focused button; Return is for the window's default button.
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
        std::fs::remove_file(&runtime.state.preferences_path).unwrap();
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
        app.preferences_path = std::env::temp_dir().join(format!(
            "litematica-preview-sun-{}.json",
            std::process::id()
        ));
        let mut runtime = Runtime::new(
            app,
            crate::view::view,
            (1120.0, 1000.0),
            Env::new(true, 1.0),
        );
        runtime.frame(0.0);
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
        assert!(!runtime.state.preferences_path.exists());

        let from = runtime.state.diorama.sun();
        // The grab point is off centre, and the sun must not jump under it.
        drag(&mut runtime, [from[0] + 9.0, from[1] - 6.0], [0.0, 0.0]);
        assert!(minute(&runtime).abs_diff(start) <= 5);
        drag(&mut runtime, from, [2000.0, 400.0]);
        assert_ne!(minute(&runtime), start);
        let saved = Preferences::load(&runtime.state.preferences_path).unwrap();
        std::fs::remove_file(&runtime.state.preferences_path).unwrap();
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
        assert!(!runtime.state.preferences_path.exists());
    }

    #[test]
    fn the_controls_section_toggles_mouse_input_preferences() {
        use rune::{Env, Runtime};

        use crate::app::Page;

        let mut app = test_app();
        app.page = Page::Preferences;
        app.preferences_section = PreferencesSection::Controls;
        app.preferences_path = std::env::temp_dir().join(format!(
            "litematica-preview-mouse-input-{}.json",
            std::process::id()
        ));
        let mut runtime =
            Runtime::new(app, crate::view::view, (1120.0, 740.0), Env::new(true, 1.0));
        runtime.frame(0.0);

        assert!(!runtime.state.preferences.invert_mouse);
        assert!(!runtime.state.preferences.invert_scroll);

        press(&mut runtime, "Invert mouse input");
        press(&mut runtime, "Invert mouse scroll");
        assert!(runtime.state.preferences.invert_mouse);
        assert!(runtime.state.preferences.invert_scroll);
    }

    #[test]
    fn reset_asks_for_confirmation_before_restoring_defaults() {
        use rune::{Env, Runtime};

        use crate::app::Page;

        let mut app = test_app();
        app.page = Page::Preferences;
        app.preferences.set_fov(40.0);
        let mut runtime =
            Runtime::new(app, crate::view::view, (1120.0, 740.0), Env::new(true, 1.0));
        runtime.frame(0.0);
        let idle = runtime
            .elements()
            .into_iter()
            .find(|e| {
                e.key.as_deref() == Some("label") && e.text.as_deref() == Some("Reset All Settings")
            })
            .expect("reset label is drawn");
        let idle_x = idle.rect[0];
        let idle_color = idle.text_color;

        let press_reset = |runtime: &mut Runtime<App>| {
            let key = if runtime.state.reset_confirming {
                "confirm-reset-settings"
            } else {
                "reset-settings"
            };
            let (x, y) = runtime.find(key).expect("reset action is in view");
            runtime.pointer_down(x, y);
            runtime.pointer_up(x, y);
            runtime.frame(0.0);
            for _ in 0..30 {
                runtime.frame(1.0 / 60.0);
            }
        };

        press_reset(&mut runtime);
        assert!(runtime.state.reset_confirming);
        assert_eq!(runtime.state.preferences.fov, 40.0);
        let confirm = runtime
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("confirm-reset-settings"))
            .expect("confirm action is in view");
        assert_eq!(confirm.label.as_deref(), Some("Confirm"));
        let label = runtime
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("confirm-label"))
            .expect("confirm label is drawn");
        assert!((label.rect[0] - idle_x).abs() < 1.0);
        assert_ne!(label.text_color, idle_color);

        press_reset(&mut runtime);
        assert!(!runtime.state.reset_confirming);
        assert_eq!(runtime.state.preferences.fov, Preferences::default().fov);
    }
}
