use std::hash::Hash;

use litematica_preview_core::Liquid;
use litematica_shaderpack::source::World as ShaderWorld;
use rune::{
    Cursor, Cx, Effect, El, Key, Phase, PointerButton, Spring, SpringPair, Stagger, TextStyle,
    Transition, Tx, WheelEvent, col, el, icon, row, text,
};
use rune_kit::shell::{
    Page as ShellPage, PaneState, SidebarRow, SidebarToggle, SplitView, TabItem, TabOrientation,
    TabOverflow, TabStrip, Toolbar, toolbar_height,
};
use rune_kit::{
    Button, ButtonVariant, ControlSize, CopyButton, Divider, IconButton, IconButtonMetrics,
    IconButtonVariant, Kit, Menu, MenuItem, Placement, Spinner, TextInput, Toast, ToastRegion,
};

use crate::app::{App, Page, Preview, SECTION_ENTRY, SectionEntry, VIEWPORT, ZOOM_STEP};
use crate::formats;
use crate::icons::Icon;
use crate::materials::number;
use crate::packs_ui::PackKind;
use crate::preferences::Action;
use crate::render::camera::Preset;
use crate::resources::{DIMENSIONS, dimension_name};
use crate::section::{self, Bounds, LayerRange, Overlay, Rail};
use crate::shader_packs_ui::ShaderStatus;
use crate::source::Source;
use crate::{library_ui, packs_ui, preferences_ui, shader_packs_ui, texture_packs_ui, update};

pub(crate) const SCENE_EFFECT: u32 = 1;
/// Rune Kit's tab pill radius, so the active tab's wash sits flush in its surface.
const TAB_RADIUS: f32 = 6.0;
const FRAME_INSET: f32 = 8.0;
/// Leave room for the preview toolbar and the controls beside preference labels.
const MIN_MAIN_WIDTH: f32 = 464.0;
const RAIL_INSET: f32 = 12.0;
const CAPTION_INSET: f32 = 8.0;
const OVERLAY_PADDING: f32 = 4.0;
const TOGGLE_GAP: f32 = 8.0;
const PAGE_SPRINGS: SpringPair = SpringPair::new(Spring::new(0.2, 0.0), Spring::new(0.16, 0.0));
const OVERLAY_SPRINGS: SpringPair = SpringPair::new(Spring::new(0.14, 0.0), Spring::new(0.10, 0.0));

fn reveal() -> Transition {
    Transition::offset(0.0, 10.0).combined(Transition::opacity())
}

pub(crate) fn instant_exit(enter: Transition) -> Transition {
    Transition {
        insertion: enter.insertion,
        removal: Effect::IDENTITY,
        pop_layout: enter.pop_layout,
        springs: SpringPair::new(enter.springs.enter, Spring::NONE),
    }
}

pub(crate) fn replace() -> Transition {
    instant_exit(reveal())
}

pub(crate) const OPEN_SHORTCUT: &str = if cfg!(target_os = "macos") {
    "⌘O"
} else {
    "Ctrl+O"
};
pub(crate) const OPEN_FOLDER_SHORTCUT: &str = if cfg!(target_os = "macos") {
    "⇧⌘O"
} else {
    "Ctrl+Shift+O"
};
pub(crate) const SETTINGS_SHORTCUT: &str = if cfg!(target_os = "macos") {
    "⌘,"
} else {
    "Ctrl+,"
};

pub(crate) fn view(s: &App, cx: &mut Cx<App>) -> El {
    s.reduced_motion.set(cx.is_reduced_motion());
    let kit = Kit::neutral(s.preferences.theme.is_dark(cx.system_dark()));
    let page_key = match s.page {
        Page::Viewer => "page-viewer",
        Page::Preferences => "page-preferences",
        Page::TexturePacks => "page-texture-packs",
        Page::ShaderPacks => "page-shader-packs",
    };
    let mut layers = vec![toasts(s, cx, &kit)];
    let base = match s.page {
        Page::Viewer => split(s, cx, &kit, &mut layers),
        Page::Preferences => preferences(s, cx, &kit),
        Page::TexturePacks => {
            let body = contained(&kit, "texture-packs-body", (), &mut layers, |layers| {
                texture_packs_ui::view(s, &kit, layers)
            });
            page_shell(cx, &kit, t!("view.texture_packs"), body)
        }
        Page::ShaderPacks => {
            let body = contained(&kit, "shader-packs-body", (), &mut layers, |layers| {
                shader_packs_ui::view(s, &kit, layers)
            });
            page_shell(cx, &kit, t!("view.shader_packs"), body)
        }
    }
    .key(page_key)
    .transition(instant_exit(Transition::opacity().springs(PAGE_SPRINGS)))
    .on_key_up(App::key_up)
    .on_drop_hover(|s: &mut App, inside, _| s.dropping = inside)
    .on_drop_files(|s: &mut App, paths, _| {
        s.dropping = false;
        let paths = paths.to_vec();
        match s.page {
            Page::TexturePacks => s.drop_on_packs(PackKind::Texture, paths),
            Page::ShaderPacks => s.drop_on_packs(PackKind::Shader, paths),
            Page::Viewer | Page::Preferences => s.open_paths(paths),
        }
    });
    rune_kit::root(base, layers)
}

/// What `build` draws, or an error in its place if it panics, so that the rest of the window
/// keeps working. It draws again when `retry` changes or the user asks for it. The menus it
/// opens go to `layers`.
fn contained(
    kit: &Kit,
    key: &'static str,
    retry: impl Hash,
    layers: &mut Vec<El>,
    build: impl FnOnce(&mut Vec<El>) -> El,
) -> El {
    let mut menus = Vec::new();
    let mut failed = false;
    let part = rune::panic_boundary(
        key,
        retry,
        || build(&mut menus),
        |report| {
            failed = true;
            crashed(kit, key, report.message())
        },
    );
    if !failed {
        layers.append(&mut menus);
    }
    part
}

fn crashed(kit: &Kit, key: &'static str, message: &str) -> El {
    col()
        .key(format!("{key}-crashed"))
        .role("alert")
        .w_full()
        .h_full()
        .min_h(0.0)
        .padding(16.0)
        .gap(8.0)
        .center()
        .child(
            text(t!("view.crashed"))
                .font(kit.ty.ui_medium)
                .color(kit.c.text_base)
                .wrap(),
        )
        .child(
            text(message)
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .wrap_anywhere(),
        )
        .child(
            Button::new(t!("view.try_again"))
                .on_press(move |_: &mut App, tx: &mut Tx| tx.recover_panic_at(key))
                .build(kit)
                .key("try-again"),
        )
}

pub(crate) fn drop_overlay(kit: &Kit, title: &str, detail: &str) -> El {
    col()
        .key("drop-overlay")
        .transition(Transition::opacity().springs(OVERLAY_SPRINGS))
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .center()
        .gap(10.0)
        .inert()
        .fill(kit.alpha(kit.c.bg_base, 0.94))
        .child(
            icon(Icon::OpenFiles.glyph(), 28.0)
                .color(kit.c.icon_muted)
                .a11y_hidden(),
        )
        .child(text(title).font(kit.ty.body_medium).color(kit.c.text_base))
        .child(text(detail).font(kit.ty.small).color(kit.c.text_muted))
}

/// `range` remembers the requested width across narrower layouts. Keep the original
/// upper bound per window so the live pane can use the same range as the grip.
fn window_sidebar(s: &App, cx: &Cx<App>) -> PaneState {
    struct SidebarMax(f32);
    let mut pane = s.sidebar;
    let configured = rune::runtime_slot(|| SidebarMax(pane.max_width()), None);
    let max = configured.borrow().0;
    if pane.max_width() == max {
        pane = pane.with_width(pane.width());
    }
    let limit = (cx.window_width() - FRAME_INSET - MIN_MAIN_WIDTH).floor();
    pane.range(pane.min_width(), max.min(limit))
}

fn window_split(s: &App, cx: &Cx<App>, kit: &Kit, main: El, sidebar: El, toolbar: Toolbar) -> El {
    let preferences = s.page == Page::Preferences;
    let viewer_open = s.sidebar.is_open();
    let pane = window_sidebar(s, cx).auto_collapse(!preferences);
    let mut shown = pane;
    if preferences {
        shown.set_open(true);
    }
    let split = SplitView::new(main)
        .sidebar(
            &shown,
            move |s: &mut App| {
                // Rune opens a pane as it resizes. Preferences must not open the viewer's.
                if preferences && s.sidebar.is_resizing() {
                    s.sidebar.set_open(viewer_open);
                }
                &mut s.sidebar
            },
            sidebar,
        )
        .on_sidebar_width_change(|s: &mut App, width| {
            s.sidebar = s.sidebar.with_width(width);
        })
        .toolbar(toolbar)
        .titlebar_inset(cx.titlebar_inset())
        .frame_inset(FRAME_INSET)
        .sidebar_padding(16.0, 12.0)
        .reduced_motion(cx.is_reduced_motion());
    // Keep the draggable title bar and the collapsed sidebar's actions inside the welcome card.
    let split = if !preferences && s.tabs.is_empty() {
        split.toolbar_in_panel()
    } else {
        split
    };
    let split = if preferences {
        split.hide_sidebar_toggle()
    } else {
        split.sidebar_toggle(
            SidebarToggle::new()
                .size(ControlSize::Large)
                .edge(16.0)
                .gap(4.0)
                .in_header()
                .shortcut(""),
        )
    };
    split.build(kit).on_layout_tx(move |s: &mut App, _, tx| {
        // Seed Rune's next grip press from the width already used for this layout.
        s.sidebar = pane;
        tx.live_only();
    })
}

fn split(s: &App, cx: &mut Cx<App>, kit: &Kit, layers: &mut Vec<El>) -> El {
    let main = contained(kit, "viewer-body", s.active, layers, |layers| {
        viewer(s, kit, layers)
    });
    let mut toolbar = Toolbar::new();
    if !s.tabs.is_empty() {
        let mut strip = tabs(s, cx, kit);
        if s.sidebar.is_open() {
            // SplitView pads its toolbar 12 past the sidebar, where the panel sits flush.
            strip = strip.ml(-12.0);
            if let Some([width, _]) = cx.layout_size("main-pane") {
                strip = strip.w(width).min_w(width);
            }
        }
        toolbar = toolbar.leading(strip);
    }
    if !s.sidebar.is_open() {
        toolbar = toolbar
            .trailing(
                IconButton::new(Icon::BoxMultiple.glyph())
                    .variant(IconButtonVariant::GhostMuted)
                    .label(t!("view.texture_packs"))
                    .help(t!("view.manage_texture_packs"))
                    .on_press(|s: &mut App| s.open_page(Page::TexturePacks))
                    .build(kit)
                    .key("texture-packs"),
            )
            .trailing(
                IconButton::new(Icon::Color.glyph())
                    .variant(IconButtonVariant::GhostMuted)
                    .label(t!("view.shader_packs"))
                    .help(t!("view.manage_shader_packs"))
                    .on_press(|s: &mut App| s.open_page(Page::ShaderPacks))
                    .build(kit)
                    .key("shader-packs"),
            )
            .trailing(
                IconButton::new(Icon::Settings.glyph())
                    .variant(IconButtonVariant::GhostMuted)
                    .label(t!("view.preferences"))
                    .help(t!("view.open_preferences"))
                    .shortcut(SETTINGS_SHORTCUT)
                    .on_press(|s: &mut App| s.open_page(Page::Preferences))
                    .build(kit)
                    .key("preferences"),
            );
    }
    let mut sidebar = col()
        .key("viewer-sidebar")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(contained(kit, "sidebar-body", (), layers, |layers| {
            library_ui::sidebar(s, kit, layers)
        }));
    if !s.tabs.is_empty() {
        sidebar = sidebar.child(home_button(kit));
    }
    window_split(s, cx, kit, main, sidebar, toolbar)
}

/// Sits in the title bar, beside the sidebar toggle.
fn home_button(kit: &Kit) -> El {
    let size = IconButtonMetrics::kit(kit).large.size;
    IconButton::new(Icon::Home.glyph())
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Large)
        .label(t!("view.tabs.close_all"))
        .help(t!("view.tabs.return_home"))
        .on_press(|s: &mut App| s.home())
        .build(kit)
        .key("sidebar-home")
        .pin(
            None,
            Some(-(toolbar_height(kit) + size) / 2.0),
            Some(size + TOGGLE_GAP),
            None,
        )
}

fn viewer(s: &App, kit: &Kit, layers: &mut Vec<El>) -> El {
    let content = if s.active.is_none() {
        welcome(s, kit)
    } else {
        stage(s, kit, layers)
    };
    let mut viewer = col()
        .key("viewer")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(content);
    if s.dropping {
        viewer = viewer.child(drop_overlay(
            kit,
            t!("view.drop.title"),
            t!("view.drop.detail"),
        ));
    }
    viewer
}

fn tab_number(kit: &Kit, digits: String, active: bool) -> El {
    let surface = if active {
        rune_kit::over(kit.c.pressed, kit.c.bg_base)
    } else {
        kit.c.bg_base
    };
    // Rune lets long titles use the close button's space until hover or keyboard focus.
    row()
        .key("tab-number")
        .pin(None, Some(3.0), Some(6.0), Some(3.0))
        .pl(20.0)
        .pr(5.0)
        .center_y()
        .linear_gradient(
            std::f32::consts::FRAC_PI_2,
            [(0.0, surface.alpha(0.0)), (0.4, surface), (1.0, surface)],
        )
        .group_opacity(1.0, 0.0)
        .inert()
        .a11y_hidden()
        .child(
            text(digits)
                .font(kit.ty.caption().features("'tnum' 1"))
                .color(kit.alpha(kit.c.text_muted, 0.7)),
        )
}

fn tabs(s: &App, cx: &mut Cx<App>, kit: &Kit) -> El {
    let active = s.active_tab().map(|tab| tab.tab_token.as_str());
    let (surface, edge) = (kit.c.bg_base, kit.c.border_muted);
    let primary = if cfg!(target_os = "macos") {
        "⌘"
    } else {
        "Ctrl"
    };
    let items = s.tabs.iter().enumerate().map(|(index, tab)| {
        let number = index + 1;
        let title = tab.title();
        let close_label = t!("view.tabs.close_named", number = number, title = &title);
        let mut item = TabItem::new(tab.tab_token.as_str(), title)
            .help_detail(tab.location())
            .close_label(close_label);
        item = if tab.world.is_some() {
            item.icon(Icon::Globe.glyph())
        } else if let Some(image) = s.thumbnails.get(&tab.source) {
            item.avatar(thumbnail(image))
        } else {
            item.icon(Icon::Cube.glyph())
        };
        item.decorate(move |mut slot, _| {
            let digits = number.to_string();
            let selected = s.active == Some(tab.id);
            if number <= 8 {
                slot = slot
                    .help_row(t!("view.tabs.select"))
                    .help_keys([primary, &digits]);
            }
            if number == s.tabs.len() {
                slot = slot
                    .help_row(t!("view.tabs.select_last"))
                    .help_keys([primary, "9"]);
            }
            if selected {
                slot = slot
                    .help_row(t!("view.tabs.close"))
                    .help_keys([primary, "W"]);
            }
            slot.radius(TAB_RADIUS)
                .fill(surface)
                .border(1.0, edge)
                .clip_rounded(TAB_RADIUS)
                .child(tab_number(kit, digits, selected))
        })
    });
    TabStrip::new("tab-strip", TabOrientation::Horizontal)
        .tabs(items)
        .active(active)
        .viewport_width(cx.layout_size("tab-strip").map(|size| size[0]))
        .overflow(TabOverflow::ShrinkThenScroll {
            min_width: 120.0,
            max_width: 180.0,
            pinned_width: 36.0,
            fade_width: 16.0,
        })
        .gap(4.0)
        .row_height(28.0)
        .close_tab_stop(true)
        .fill(surface)
        .close_icon(Icon::Dismiss.glyph())
        .label(t!("view.tabs.open_previews"))
        .on_select(|s: &mut App, id: &str, tx: &mut Tx| {
            if let Ok(id) = id.parse::<u64>() {
                s.activate(id, tx);
                focus_selected_tab(s, tx);
            }
        })
        .on_close(|s: &mut App, id: &str, tx: &mut Tx| {
            if let Ok(id) = id.parse::<u64>() {
                s.close_tab(id, tx);
                focus_selected_tab(s, tx);
            }
        })
        .build(kit)
        .help(t!("view.tabs.next"))
        .help_keys(["Ctrl", "Tab"])
        .help_row(t!("view.tabs.previous"))
        .help_keys(["Ctrl", "Shift", "Tab"])
}

/// Override the viewport focus requested by activation only for keyboard use of the strip.
fn focus_selected_tab(s: &App, tx: &mut Tx) {
    if tx.by_keys()
        && let Some(id) = s.active
    {
        tx.focus(format!("t-{id}"), true);
    }
}

fn welcome(s: &App, kit: &Kit) -> El {
    let extensions = formats::EXTENSIONS.join("    ");
    let hint = if s.library.count().total() > 0 {
        t!("view.welcome.choose_or_drop")
    } else {
        t!("view.welcome.drop")
    };
    let stagger = Stagger::new(0.05);
    let logo = s.logo.as_ref().expect("logo is loaded in setup");
    let mark = el()
        .size(56.0, 56.0)
        .pixels(logo.pixels())
        .transition(reveal())
        .enter_delay(stagger.delay(0, 5))
        .a11y_hidden();
    let actions = row()
        .gap(8.0)
        .center_y()
        .child(
            Button::new(t!("view.welcome.open_files"))
                .icon(Icon::OpenFiles.glyph())
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Large)
                .shortcut("cmd+o")
                .disabled(s.choosing)
                .on_press(|s: &mut App, tx: &mut Tx| s.open_dialog(tx))
                .build(kit)
                .key("welcome-open-files"),
        )
        .child(
            Button::new(t!("view.welcome.open_folder"))
                .icon(Icon::OpenFolder.glyph())
                .control_size(ControlSize::Large)
                .shortcut("cmd+shift+o")
                .disabled(s.choosing)
                .on_press(App::open_folder)
                .build(kit)
                .key("welcome-open-folder"),
        )
        .transition(reveal())
        .enter_delay(stagger.delay(2, 5));
    let content = col()
        .w_full()
        .max_w(640.0)
        .gap(20.0)
        .items_center()
        .child(mark)
        .child(
            col()
                .gap(6.0)
                .items_center()
                .child(
                    text("Litematica Preview")
                        .font(rune::TextStyle {
                            size: 22.0,
                            weight: 600.0,
                            line_height: 28.0,
                            ..kit.ty.ui_medium
                        })
                        .color(kit.c.text_base),
                )
                .child(text(hint).font(kit.ty.ui).color(kit.c.text_muted)),
        )
        .transition(reveal())
        .enter_delay(stagger.delay(1, 5))
        .child(actions)
        .child(
            text(extensions)
                .font(kit.ty.small)
                .color(kit.c.text_faint)
                .transition(reveal())
                .enter_delay(stagger.delay(3, 5)),
        );
    let examples = row()
        .gap(8.0)
        .items_center()
        .child(
            Button::new(t!("view.welcome.explore_schematics"))
                .icon(Icon::BoxMultiple.glyph())
                .variant(ButtonVariant::GhostMuted)
                .on_press(App::open_demos)
                .build(kit)
                .key("welcome-examples"),
        )
        .child(
            Button::new(t!("view.welcome.explore_world"))
                .icon(Icon::Globe.glyph())
                .variant(ButtonVariant::GhostMuted)
                .on_press(App::open_world_demo)
                .build(kit)
                .key("welcome-world"),
        )
        .transition(reveal())
        .enter_delay(stagger.delay(4, 5));
    col()
        .key("welcome")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .padding(24.0)
        .center()
        .child(content.child(examples))
        .child(
            text(t!(
                "view.welcome.version",
                version = env!("CARGO_PKG_VERSION")
            ))
            .font(kit.ty.small)
            .color(kit.c.text_faint)
            .mt(24.0),
        )
}

fn stage(s: &App, kit: &Kit, layers: &mut Vec<El>) -> El {
    let model = rune::effect(SCENE_EFFECT)
        .key(VIEWPORT)
        .label(t!("view.viewport"))
        .role("region")
        .focusable(true)
        // Rune handles Space as focused-control activation before the window's key handler.
        .on_key(App::flight_key)
        .on_physical_input(App::flight_input)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .pointer_buttons([PointerButton::Middle, PointerButton::Secondary])
        .on_drag(|s: &mut App, drag, tx| {
            let now = [drag.x, drag.y];
            let pan = tx.button() == PointerButton::Middle
                || tx.button() == PointerButton::Secondary
                || tx.mods().shift;
            match drag.phase {
                Phase::Down => {
                    s.start_drag(now, pan);
                    tx.focus(VIEWPORT, false);
                }
                Phase::Move => {
                    let [dx, dy] = [now[0] - s.drag_previous[0], now[1] - s.drag_previous[1]];
                    if !s.spectator {
                        s.drag_camera(dx, dy, pan);
                    }
                    s.drag_previous = now;
                }
                Phase::Up => s.drag_previous = [0.0; 2],
            }
        })
        .on_pointer_move_local(|s: &mut App, point, tx| {
            if !s.spectator || tx.pointer_mode() != rune::PointerMode::FREE {
                return;
            }
            let now = [point.x, point.y];
            if let Some(last) = s.look_previous.replace(now) {
                s.look_camera(now[0] - last[0], now[1] - last[1]);
            }
        })
        .on_magnify(|s: &mut App, event, _| {
            if s.spectator {
                return false;
            }
            s.zoom_at([event.x, event.y], (1.0 + event.delta).recip());
            true
        });
    let mut scene = col()
        .w_full()
        .h_full()
        .min_h(0.0)
        // The viewport and this parent share an origin. Rail controls get first refusal.
        .on_wheel(|s: &mut App, wheel, _| {
            s.wheel_camera(&wheel);
            true
        })
        .child(model);
    if let Some(image) = s.placeholder() {
        scene = scene.child(load_placeholder(image));
    }
    let mut space = col().w_full().h(0.0).grow(1.0).items_start();
    if let Some(rail) = section_rail(s, kit) {
        scene = scene.child(rail);
        space = space.pr(section::RAIL_WIDTH + RAIL_INSET);
    }
    if s.materials.open && !s.streaming() && matches!(s.preview, Preview::Ready(_)) {
        space = space.child(crate::materials_ui::panel(s, kit).max_h(352.0));
    }
    let inset = Some(CAPTION_INSET);
    let mut controls = col().pin(inset, inset, inset, inset).gap(6.0).child(
        row()
            .key("preview-header")
            .w_full()
            .center_y()
            .gap(4.0)
            .child(
                stage_caption(s, kit)
                    .shrink()
                    .min_w(0.0)
                    .transition(instant_exit(Transition::opacity().springs(OVERLAY_SPRINGS)))
                    .instant_changes(),
            )
            .child(el().grow(1.0).inert())
            .child(export_controls(s, kit, layers)),
    );
    if let Some(time) = shader_packs_ui::preview_time(s, kit, 144.0) {
        controls = controls.child(
            viewport_overlay(kit)
                .key("time-controls")
                .self_start()
                .child(time),
        );
    }
    col()
        .key("preview")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(scene)
        .child(controls.child(space).child(view_controls(s, kit, layers)))
}

/// The cached thumbnail shown dimmed until the first geometry of a cold load draws.
fn load_placeholder(image: &rune::Image) -> El {
    col()
        .key("load-placeholder")
        .transition(Transition::opacity().springs(OVERLAY_SPRINGS))
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .center()
        .inert()
        .a11y_hidden()
        .child(
            el().size(192.0, 192.0)
                .pixels_fit(image.pixels(), rune::SurfaceFit::Fit)
                .layer_opacity(0.35),
        )
}

fn section_handle(kit: &Kit, edge: section::Edge, top: f32, value: i32, range: LayerRange) -> El {
    let (key, label) = match edge {
        section::Edge::High => ("section-high", t!("view.layers.top")),
        section::Edge::Low => ("section-low", t!("view.layers.bottom")),
    };
    el().key(key)
        .absolute(section::TRACK_X - section::CAP_WIDTH * 0.5, top)
        .size(section::CAP_WIDTH, section::CAP_HEIGHT)
        .radius(section::CAP_HEIGHT * 0.5)
        .fill(kit.c.bg_accent)
        .hover(kit.alpha(kit.c.text_base, 0.18))
        .role("slider")
        .label(label)
        .help(label)
        .range_value(
            f64::from(value),
            f64::from(range.low),
            f64::from(range.high),
        )
        .a11y_value(format!("{value}"))
        .focusable(true)
        .focus_ring(3.0, 2.0, kit.c.border_focus)
        .on_step(move |s: &mut App, steps, _| s.adjust_section_edge(edge, steps))
        .on_step_limit(move |s: &mut App, to_max, _| s.limit_section_edge(edge, to_max))
        .on_set_value(move |s: &mut App, value, _| s.set_section_edge(edge, value as i32))
}

fn section_picker(kit: &Kit, bounds: Bounds, centre: i32, interactive: bool) -> El {
    let rows = section::ruler_rows(centre, bounds);
    let top = section::ruler_top(
        section::edge_y(centre, bounds, section::RAIL_HEIGHT),
        section::RAIL_HEIGHT,
    );
    let width = section::ruler_width(&rows);
    let mut picker = col()
        .key("section-ruler")
        .absolute(section::ruler_left(width), top)
        .w(width)
        .h(section::RULER_HEIGHT)
        .padding(8.0)
        .radius(6.0)
        .fill(kit.c.bg_base)
        .border(1.0, kit.c.border_base);
    for (index, layer) in rows.into_iter().enumerate() {
        let current = layer == Some(centre);
        let key = layer.map_or_else(
            || format!("section-row-{index}"),
            |layer| format!("section-pick-{layer}"),
        );
        let mut item = row()
            .key(key)
            .h(section::RULER_ROW_HEIGHT)
            .w_full()
            .items_center()
            .radius(4.0)
            .fill(if current {
                kit.alpha(kit.c.bg_accent, 0.16)
            } else {
                kit.c.bg_base
            })
            .child(
                text(layer.map_or_else(String::new, |layer| format!("{layer}")))
                    .font(TextStyle {
                        line_height: 16.0,
                        ..kit.ty.small
                    })
                    .color(if current {
                        kit.c.text_base
                    } else {
                        kit.c.text_muted
                    })
                    .a11y_hidden(),
            );
        if let Some(layer) = layer
            && interactive
        {
            item = item
                .hover(kit.alpha(kit.c.bg_accent, 0.14))
                .cursor(Cursor::Pointer)
                .role("button")
                .label(t!("view.layers.show", layer = layer))
                .on_press(move |s: &mut App| s.set_section(LayerRange::new(layer, layer)));
        }
        picker = picker.child(item);
    }
    if !interactive {
        picker = picker.inert();
    }
    picker
}

fn section_number(kit: &Kit, edge: section::Edge, label: String) -> El {
    let (key, help) = match edge {
        section::Edge::High => ("section-high-number", t!("view.layers.edit_top")),
        section::Edge::Low => ("section-low-number", t!("view.layers.edit_bottom")),
    };
    row()
        .key(key)
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .center()
        .radius(5.0)
        .hover(kit.alpha(kit.c.text_base, 0.1))
        .cursor(Cursor::Text)
        .role("button")
        .label(help)
        .help(help)
        .on_press(move |s: &mut App, tx: &mut Tx| s.edit_section_edge(edge, tx))
        .child(
            text(label)
                .font(TextStyle {
                    line_height: 16.0,
                    ..kit.ty.small
                })
                .color(kit.c.text_base)
                .a11y_hidden(),
        )
}

fn section_entry(kit: &Kit, entry: &SectionEntry) -> El {
    let label = match entry.edge {
        section::Edge::High => t!("view.layers.top"),
        section::Edge::Low => t!("view.layers.bottom"),
    };
    let input = TextInput::new(&entry.edit)
        .label(label)
        .plain()
        .text_style(kit.ty.small)
        .height(24.0)
        .width(None)
        .invalid(entry.invalid)
        .select_all_on_focus(true)
        .on_edit_opt(|s: &mut App| s.section_entry.as_mut().map(|entry| &mut entry.edit))
        .on_change(|s: &mut App, _| {
            if let Some(entry) = &mut s.section_entry {
                entry.invalid = false;
            }
        })
        .on_submit(App::submit_section_entry)
        .on_key(|s: &mut App, event, tx| {
            let cancels = matches!(event.key, Key::Escape);
            if cancels {
                s.close_section_entry(tx);
            }
            cancels
        })
        .on_focus_change(|s: &mut App, focused, _| {
            if !focused {
                s.section_entry = None;
            }
        })
        .build(kit)
        .key(SECTION_ENTRY);
    row().grow(1.0).min_w(0.0).h_full().center_y().child(input)
}

fn wheel_layers(s: &mut App, wheel: WheelEvent, _: &mut Tx) -> bool {
    !s.spectator && s.section_wheel(&wheel)
}

fn section_readout(s: &App, kit: &Kit, rail: Rail, range: LayerRange, top: f32) -> El {
    let entry = s.section_entry.as_ref();
    let cell = |edge: section::Edge, label: String| match entry {
        Some(entry) if entry.edge == edge => section_entry(kit, entry),
        _ => section_number(kit, edge, label),
    };
    let border = match entry {
        Some(entry) if entry.invalid => kit.c.danger.fg,
        Some(_) => kit.c.border_focus,
        None => kit.c.border_base,
    };
    let mut readout = row()
        .key("section-readout")
        .absolute(0.0, top)
        .w(112.0)
        .h(section::READOUT_HEIGHT)
        .center_y()
        .radius(6.0)
        .fill(kit.c.bg_base)
        .on_wheel(wheel_layers)
        .border(1.0, border);
    readout = if rail.is_ceiling() {
        readout.child(cell(section::Edge::High, format!("Y {}", range.high)))
    } else {
        readout
            .child(cell(section::Edge::Low, range.low.to_string()))
            .child(
                text("–")
                    .font(kit.ty.small)
                    .color(kit.c.text_muted)
                    .a11y_hidden(),
            )
            .child(cell(section::Edge::High, range.high.to_string()))
    };
    if s.section_drag.is_some() {
        readout = readout.inert();
    }
    readout
}

/// Backed like the toolbars, because a scene may be as light as the text.
fn section_end_label(kit: &Kit, key: &'static str, top: f32, layer: i32) -> El {
    text(layer.to_string())
        .key(key)
        .absolute(section::TRACK_X + 13.0, top)
        .px(3.0)
        .radius(3.0)
        .fill(kit.alpha(kit.c.bg_base, 0.9))
        .font(TextStyle {
            line_height: 14.0,
            ..kit.ty.small
        })
        .color(kit.c.text_muted)
        .a11y_hidden()
}

fn section_rail(s: &App, kit: &Kit) -> Option<El> {
    if !matches!(s.preview, Preview::Ready(_)) {
        return None;
    }
    let model = s.rail()?;
    let bounds = model.bounds;
    let Bounds { min, max } = bounds;
    let ceiling = model.is_ceiling();
    let section = s.section();
    let range = section.unwrap_or_else(|| bounds.all());
    let band = model.band(range, section::RAIL_HEIGHT);
    let band_x = section::TRACK_X - section::KNOB_WIDTH * 0.5;

    let mut rail = row()
        .key("section-rail")
        .size(section::RAIL_WIDTH, section::RAIL_HEIGHT)
        .drawn_rect_into(&s.section_rail)
        .hover_group()
        .role("group")
        .label(if ceiling {
            t!("view.layers.cut")
        } else {
            t!("view.layers.section")
        })
        .on_hover_change(|s: &mut App, hovered, _| s.section_hover = hovered);

    let full = section.is_none();
    rail = rail
        .child(
            el().key("section-band")
                .absolute(band_x, if full { 0.0 } else { band.top })
                .w(section::KNOB_WIDTH)
                .h(if full {
                    section::RAIL_HEIGHT
                } else {
                    band.height
                })
                .radius(section::KNOB_WIDTH * 0.5)
                .fill(if full {
                    kit.alpha(kit.c.layer_03, 0.5)
                } else {
                    kit.alpha(kit.c.bg_accent, 0.22)
                })
                .group_opacity(0.75, 1.0)
                .hover(kit.alpha(kit.c.text_base, 0.14))
                .on_hover_change_any(|_, _| {}),
        )
        .child(
            el().key("section-track")
                .absolute(section::TRACK_X - section::TRACK_WIDTH * 0.5, 0.0)
                .w(section::TRACK_WIDTH)
                .h(section::RAIL_HEIGHT)
                .radius(section::TRACK_WIDTH * 0.5)
                .fill(kit.c.layer_03)
                .group_opacity(0.8, 1.0)
                .inert(),
        );

    if let Some(y) = model.marker_y(section::RAIL_HEIGHT) {
        rail = rail.child(
            el().key("section-marker")
                .absolute(section::TRACK_X - section::CAP_WIDTH * 0.5, y - 1.0)
                .w(section::CAP_WIDTH)
                .h(2.0)
                .radius(1.0)
                .fill(kit.c.icon_muted)
                .inert()
                .a11y_hidden(),
        );
    }

    if !full && !ceiling && range.low == range.high {
        rail = rail.child(
            el().key("section-layer-line")
                .absolute(
                    section::TRACK_X - section::CAP_WIDTH * 0.5,
                    band.top + band.height * 0.5 - 0.5,
                )
                .w(section::CAP_WIDTH)
                .h(1.0)
                .fill(kit.c.bg_accent),
        );
    }

    rail = rail.child(section_handle(
        kit,
        section::Edge::High,
        band.top,
        range.high,
        LayerRange {
            low: range.low,
            high: max,
        },
    ));
    if !ceiling {
        rail = rail.child(section_handle(
            kit,
            section::Edge::Low,
            band.top + band.height - section::CAP_HEIGHT,
            range.low,
            LayerRange {
                low: min,
                high: range.high,
            },
        ));
    }
    // One layer takes every press, because a press can move a handle under the pointer and a
    // double click only counts on a single element. Its zones only set the cursor.
    let mut press = el()
        .key("section-press")
        .absolute(section::TRACK_X - section::CAP_WIDTH * 0.5, 0.0)
        .size(section::CAP_WIDTH, section::RAIL_HEIGHT)
        .hover_passes_below()
        .help(if ceiling {
            t!("view.layers.cut_help")
        } else {
            t!("view.layers.section_help")
        })
        .cursor(if ceiling {
            Cursor::ResizeRow
        } else {
            Cursor::Grab
        })
        .on_wheel(wheel_layers)
        .on_drag(|s: &mut App, drag, tx| s.section_drag(drag, tx));
    if !ceiling {
        for (key, top) in [
            ("section-press-high", band.top),
            (
                "section-press-low",
                band.top + band.height - section::CAP_HEIGHT,
            ),
        ] {
            press = press.child(
                el().key(key)
                    .absolute(0.0, top)
                    .size(section::CAP_WIDTH, section::CAP_HEIGHT)
                    .hover_passes_below()
                    .cursor(Cursor::ResizeRow),
            );
        }
    }
    rail = rail
        .child(press)
        .child(section_end_label(kit, "section-max-label", 0.0, max))
        .child(section_end_label(
            kit,
            "section-min-label",
            section::RAIL_HEIGHT - 14.0,
            min,
        ));

    let editing = s.section_entry.is_some();
    match model.overlay(section, s.section_hover, s.section_drag, editing) {
        Some(Overlay::Picker {
            centre,
            interactive,
        }) => {
            rail = rail.child(section_picker(kit, bounds, centre, interactive));
            if interactive {
                let ruler = section::ruler_top(
                    section::edge_y(centre, bounds, section::RAIL_HEIGHT),
                    section::RAIL_HEIGHT,
                );
                let top = section::readout_beside(ruler, section::RAIL_HEIGHT);
                rail = rail.child(section_readout(s, kit, model, range, top));
            }
        }
        Some(Overlay::Readout(range)) => {
            let height = if ceiling {
                section::CAP_HEIGHT
            } else {
                band.height
            };
            let top = section::readout_top(band.top + height * 0.5, section::RAIL_HEIGHT);
            rail = rail.child(section_readout(s, kit, model, range, top));
        }
        None => {}
    }

    if s.spectator {
        rail = rail.inert();
    }
    Some(
        row()
            .key("section-rail-layer")
            .pin(None, Some(0.0), Some(0.0), Some(0.0))
            .w(section::RAIL_WIDTH + RAIL_INSET)
            .pr(RAIL_INSET)
            .items_center()
            .justify_end()
            .child(rail),
    )
}

fn stage_caption(s: &App, kit: &Kit) -> El {
    let caption = || {
        row()
            .padding(8.0)
            .gap(8.0)
            .center_y()
            .radius(6.0)
            .fill(kit.c.bg_base)
            .border(1.0, kit.c.border_base)
    };
    match &s.preview {
        Preview::Loading(phase, done, total) => {
            let status = match *phase {
                "Loading region" => t!("view.loading.region"),
                "Opening schematic" => t!("view.loading.open"),
                "decode" => t!("view.loading.decode"),
                "mesh" => t!("view.loading.mesh"),
                "upload" => t!("view.loading.upload"),
                other => other,
            };
            let label = if *total == 0 {
                text(status)
            } else {
                text(t!(
                    "view.loading.progress",
                    status = status,
                    done = done,
                    total = total
                ))
            };
            caption()
                .key("stage-caption")
                .child(Spinner::new().size(12.0).color(kit.c.icon_muted).build(kit))
                .child(
                    label
                        .key("load-progress")
                        .shrink()
                        .min_w(0.0)
                        .wrap()
                        .font(kit.ty.small)
                        .color(kit.c.text_base),
                )
                .child(
                    Button::new(t!("view.loading.cancel"))
                        .variant(ButtonVariant::GhostMuted)
                        .control_size(ControlSize::Small)
                        .on_press(|s: &mut App, tx: &mut Tx| {
                            if let Some(id) = s.active {
                                s.close_tab(id, tx);
                            }
                        })
                        .build(kit),
                )
        }
        Preview::Failed(error) => caption()
            .key("failed-caption")
            .max_w(360.0)
            .child(
                text(error)
                    .key("preview-error")
                    .shrink()
                    .min_w(0.0)
                    .font(kit.ty.small)
                    .color(kit.c.text_base)
                    .wrap_anywhere(),
            )
            .children(
                s.active_tab()
                    .is_some_and(|tab| matches!(tab.source, Source::File(_)))
                    .then(|| {
                        Button::new(t!("view.loading.retry"))
                            .control_size(ControlSize::Small)
                            .on_press(App::reload_source)
                            .build(kit)
                            .key("retry-preview")
                    }),
            ),
        Preview::Ready(data) => {
            let blocks = t!("view.blocks", count = number(data.block_count as u64));
            let triangles = t!("view.triangles", count = number(data.triangle_count));
            viewport_overlay(kit)
                .key("preview-metadata")
                .gap(8.0)
                .child(block_count(s, kit, blocks))
                .child(caption_detail(kit, triangles))
        }
        Preview::None => viewport_overlay(kit)
            .key("preview-metadata")
            .child(caption_detail(kit, t!("view.loading.preparing").into())),
    }
}

fn caption_detail(kit: &Kit, label: String) -> El {
    text(label)
        .font(kit.ty.small)
        .color(kit.c.text_muted)
        .shrink()
        .min_w(0.0)
        .wrap()
        .inert()
}

fn block_count(s: &App, kit: &Kit, blocks: String) -> El {
    let count = row()
        .center_y()
        .px(6.0)
        .h(IconButtonMetrics::kit(kit).small.size);
    let label = |blocks: String| text(blocks).font(kit.ty.small);
    if s.streaming() {
        return count.child(label(blocks).color(kit.c.text_base)).inert();
    }
    let open = s.materials.open;
    let (chevron, ink) = if open {
        (kit.glyph.chevron_up, kit.c.text_accent)
    } else {
        (kit.glyph.chevron_down, kit.c.text_base)
    };
    count
        .key("toggle-materials")
        .role("button")
        .label(t!("view.materials"))
        .help(t!("view.materials"))
        .a11y_value(&blocks)
        .expanded(open)
        .focusable(true)
        .focus_ring(2.0, 1.0, kit.c.border_focus)
        .press_on_return()
        .cursor(Cursor::Pointer)
        .gap(4.0)
        .radius(4.0)
        .fill(if open {
            kit.alpha(kit.c.bg_accent, 0.14)
        } else {
            rune::Color::TRANSPARENT
        })
        .hover(kit.c.hover)
        .on_press(App::toggle_materials)
        .child(label(blocks).color(ink).a11y_hidden())
        .child(icon(chevron, 12.0).color(ink).a11y_hidden())
}

fn viewport_overlay(kit: &Kit) -> El {
    row()
        .center_y()
        .padding(OVERLAY_PADDING)
        .radius(6.0)
        .fill(kit.alpha(kit.c.bg_base, 0.9))
}

fn camera_menu(s: &App, kit: &Kit, layers: &mut Vec<El>, world: bool) -> El {
    let ortho = s
        .active_tab()
        .is_some_and(|tab| tab.camera.is_orthographic());
    let trigger = Button::new(t!("view.camera.title"))
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .icon(Icon::Cube.glyph())
        .trailing(icon(kit.glyph.chevron_up, 12.0).color(kit.c.icon_muted))
        .help(t!("view.camera.choose"))
        .expanded(s.camera_menu.is_open())
        .disabled(!matches!(s.preview, Preview::Ready(_)))
        .build(kit);
    let mut menu = Menu::new("camera-menu")
        .label(t!("view.camera.title"))
        .placement(Placement::TopStart)
        .trigger(trigger)
        .open_state(&s.camera_menu, |s: &mut App| &mut s.camera_menu);
    if s.camera_menu.is_open() {
        menu = menu.group_label(t!("view.camera.angle"));
        for (key, name, preset) in [
            (
                "view-Isometric",
                t!("view.camera.isometric"),
                Preset::Isometric,
            ),
            ("view-Top", t!("view.camera.top"), Preset::Top),
            ("view-Front", t!("view.camera.front"), Preset::Front),
        ] {
            if world && matches!(preset, Preset::Front) {
                continue;
            }
            menu = menu.item(
                MenuItem::new(name)
                    .key(key)
                    .on_select_tx(move |s: &mut App, tx| {
                        let reduced = s.reduced_motion.get();
                        let Some(camera) = s.camera_mut() else {
                            return;
                        };
                        if reduced {
                            camera.preset(preset);
                        } else {
                            camera.animate_preset(preset, tx.clock());
                            tx.wake_after(std::time::Duration::from_millis(16));
                        }
                    }),
            );
        }
        let projection = |name, key, enabled| {
            MenuItem::new(name)
                .key(key)
                .radio(ortho == enabled)
                .on_select(move |s: &mut App| {
                    if let Some(tab) = s.active_tab_mut() {
                        tab.camera.set_orthographic(enabled);
                    }
                })
        };
        let mut orthographic =
            projection(t!("view.camera.orthographic"), "view-orthographic", true);
        if s.shader_packs.active.is_some() {
            orthographic = orthographic.description(t!("view.camera.built_in_lighting"));
        }
        menu = menu
            .separator()
            .group_label(t!("view.camera.projection"))
            .item(projection(
                t!("view.camera.perspective"),
                "view-perspective",
                false,
            ))
            .item(orthographic);
    }
    menu.build(kit, layers)
}

/// Keep appearance options open for multiple changes. Switching preview mode reloads the tab.
fn view_options(s: &App, kit: &Kit, layers: &mut Vec<El>) -> El {
    let hidden = s.hidden_liquids();
    let highlights =
        s.active_tab().is_some_and(|tab| tab.camera.is_world()) && !s.pack_lights_view();
    let trigger = IconButton::new(Icon::Eye.glyph())
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .label(t!("view.options.title"))
        .help(t!("view.options.choose"))
        .expanded(s.view_menu.is_open())
        .pressed(hidden.any())
        .build(kit);
    let item = |key: &str, label: &str, liquid| {
        MenuItem::new(label)
            .key(key)
            .checked(hidden.hides(liquid))
            .close_on_select(false)
            .on_select(move |s: &mut App| s.toggle_liquid(liquid))
    };
    let mut menu = Menu::new("view-options")
        .label(t!("view.options.title"))
        .placement(Placement::TopEnd)
        .trigger(trigger)
        .open_state(&s.view_menu, |s: &mut App| &mut s.view_menu)
        .item(item(
            "hide-water",
            t!("view.options.hide_water"),
            Liquid::Water,
        ))
        .item(item(
            "hide-lava",
            t!("view.options.hide_lava"),
            Liquid::Lava,
        ));
    if highlights {
        menu = menu.separator().item(
            MenuItem::new(t!("view.options.highlight_cut"))
                .key("highlight-cut")
                .checked(s.preferences.world.highlight_cut)
                .close_on_select(false)
                .on_select(App::toggle_highlight_cut),
        );
    }
    if s.active_tab()
        .is_some_and(|tab| tab.source.region().is_some())
    {
        menu = menu.separator().item(
            MenuItem::new(t!("view.options.save_previews"))
                .key("save-previews")
                .checked(s.preferences.world.enabled)
                .on_select(|s: &mut App| s.set_save_previews(!s.preferences.world.enabled)),
        );
    }
    menu.build(kit, layers)
}

fn control_divider(kit: &Kit) -> El {
    Divider::vertical().build(kit).h(14.0).ml(4.0).mr(4.0)
}

fn texture_toggle(s: &App, kit: &Kit) -> El {
    let button = Button::new(t!("view.textures.title"))
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .disabled(s.pack_busy.is_some())
        .on_press(App::toggle_preview_textures);
    let button = if s.texture_packs_on() {
        button.pressed(true).help(t!("view.textures.minecraft"))
    } else if s.packs.iter().any(|p| p.enabled) {
        button.pressed(false).help(t!("view.textures.resume"))
    } else {
        button
            .expanded(s.texture_ui.picker.is_open())
            .press_on_return(true)
            .help(t!("view.textures.choose"))
    };
    button.build(kit).px(6.0).key("toggle-textures")
}

fn shader_toggle(s: &App, kit: &Kit) -> El {
    let button = Button::new(t!("view.shaders.title"))
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .on_press(App::toggle_preview_shader);
    let button = match &s.shader_status {
        ShaderStatus::Off => button
            .expanded(s.shader_ui.packs.picker.is_open())
            .press_on_return(true)
            .help(t!("view.shaders.choose")),
        ShaderStatus::Failed(_) => button.help(t!("view.shaders.retry")),
        ShaderStatus::Loading => button.aria_disabled(true).help(t!("view.shaders.loading")),
        ShaderStatus::Ready { .. } => {
            let on = s.pack_lights_view();
            button.pressed(on).help(if on {
                t!("view.shaders.built_in_lighting")
            } else if s
                .active_tab()
                .is_some_and(|tab| tab.camera.is_orthographic())
            {
                t!("view.shaders.resume_perspective")
            } else {
                t!("view.shaders.resume")
            })
        }
    };
    button.build(kit).px(6.0).key("toggle-shaders")
}

fn view_controls(s: &App, kit: &Kit, layers: &mut Vec<El>) -> El {
    let loaded = matches!(s.preview, Preview::Ready(_));
    let shortcut = |action: Action| s.preferences.binding(action).label();
    let footer = row().key("preview-footer").w_full().center_y();
    if s.spectator
        && let Some(tab) = s.active_tab()
    {
        fn binding(keys: &str) -> &str {
            if keys.is_empty() {
                t!("view.spectator.not_bound")
            } else {
                keys
            }
        }
        let speed = tab.camera.flight_speed();
        return footer.child(
            viewport_overlay(kit)
                .key("flight-controls")
                .shrink()
                .gap(8.0)
                .center_y()
                .child(
                    IconButton::new(Icon::Person.glyph())
                        .variant(IconButtonVariant::GhostMuted)
                        .control_size(ControlSize::Small)
                        .label(t!("view.spectator.leave"))
                        .shortcut(shortcut(Action::FlyExit))
                        .on_press(App::toggle_flying)
                        .build(kit)
                        .key("spectator"),
                )
                .child(
                    text(t!(
                        "view.spectator.controls",
                        speed = format_args!("{speed:.1}"),
                        rise = binding(&shortcut(Action::FlyUp)),
                        descend = binding(&shortcut(Action::FlyDown))
                    ))
                    .wrap()
                    .shrink()
                    .font(kit.ty.small)
                    .color(kit.c.text_base),
                ),
        );
    }
    let world = s.active_tab().is_some_and(|tab| tab.camera.is_world());
    let camera = viewport_overlay(kit)
        .key("view-controls")
        .role("group")
        .label(t!("view.camera.controls"))
        .gap(2.0)
        .child(
            IconButton::new(Icon::FullScreen.glyph())
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label(if world {
                    t!("view.camera.home")
                } else {
                    t!("view.camera.fit")
                })
                .help(if world {
                    t!("view.camera.home_help")
                } else {
                    t!("view.camera.fit_help")
                })
                .shortcut(shortcut(Action::Fit))
                .on_press(|s: &mut App, tx: &mut Tx| s.fit_camera(tx))
                .build(kit)
                .key("fit"),
        )
        .child(
            IconButton::new(Icon::ZoomOut.glyph())
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label(t!("view.camera.zoom_out"))
                .help(t!("view.camera.zoom_out"))
                .shortcut(shortcut(Action::ZoomOut))
                .on_press(|s: &mut App, tx: &mut Tx| s.zoom_camera(ZOOM_STEP.recip(), tx))
                .build(kit)
                .key("zoom-out"),
        )
        .child(
            IconButton::new(Icon::ZoomIn.glyph())
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label(t!("view.camera.zoom_in"))
                .help(t!("view.camera.zoom_in"))
                .shortcut(shortcut(Action::ZoomIn))
                .on_press(|s: &mut App, tx: &mut Tx| s.zoom_camera(ZOOM_STEP, tx))
                .build(kit)
                .key("zoom-in"),
        )
        .child(control_divider(kit))
        .child(camera_menu(s, kit, layers, world))
        .child(
            IconButton::new(Icon::Person.glyph())
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label(t!("view.spectator.title"))
                .help(t!("view.spectator.help"))
                .shortcut(shortcut(Action::ToggleSpectator))
                .disabled(!loaded)
                .on_press(App::toggle_flying)
                .build(kit)
                .key("spectator"),
        );
    let appearance = viewport_overlay(kit)
        .key("appearance-controls")
        .role("group")
        .label(t!("view.appearance"))
        .gap(2.0)
        .children((!s.streaming()).then(|| {
            IconButton::new(Icon::Grid.glyph())
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label(t!("view.grid.title"))
                .help(if s.grid {
                    t!("view.grid.hide")
                } else {
                    t!("view.grid.show")
                })
                .pressed(s.grid)
                .on_press(|s: &mut App| s.toggle_grid())
                .build(kit)
                .key("toggle-grid")
        }))
        .child(view_options(s, kit, layers))
        .child(control_divider(kit))
        .child(row().child(texture_toggle(s, kit)).child(packs_ui::picker(
            s,
            kit,
            PackKind::Texture,
            layers,
        )))
        .child(row().child(shader_toggle(s, kit)).child(packs_ui::picker(
            s,
            kit,
            PackKind::Shader,
            layers,
        )));
    footer
        .child(camera)
        .child(el().grow(1.0).inert())
        .child(appearance)
}

fn dimension_menu(s: &App, kit: &Kit, layers: &mut Vec<El>) -> El {
    let current = s.shader_world();
    let trigger = Button::new(dimension_name(current))
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .trailing(icon(kit.glyph.chevron_down, 12.0).color(kit.c.icon_muted))
        .help(t!("view.dimension.choose"))
        .expanded(s.dimension_menu.is_open())
        .build(kit);
    let mut menu = Menu::new("dimension-menu")
        .label(t!("view.dimension.title"))
        .placement(Placement::BottomEnd)
        .trigger(trigger)
        .open_state(&s.dimension_menu, |s: &mut App| &mut s.dimension_menu);
    if s.dimension_menu.is_open() {
        for dimension in DIMENSIONS {
            let key = match dimension {
                ShaderWorld::Overworld => "dimension-overworld",
                ShaderWorld::Nether => "dimension-nether",
                ShaderWorld::End => "dimension-end",
            };
            menu = menu.item(
                MenuItem::new(dimension_name(dimension))
                    .key(key)
                    .radio(dimension == current)
                    .on_select_tx(move |s: &mut App, tx| s.select_dimension(dimension, tx)),
            );
        }
    }
    menu.build(kit, layers)
}

fn export_controls(s: &App, kit: &Kit, layers: &mut Vec<El>) -> El {
    let loaded = matches!(s.preview, Preview::Ready(_));
    viewport_overlay(kit)
        .key("export-controls")
        .gap(2.0)
        .children(
            s.can_select_dimension()
                .then(|| dimension_menu(s, kit, layers)),
        )
        .child(
            CopyButton::on_press_tx(|s: &mut App, _| s.copy_image())
                .icon(Icon::Copy.glyph())
                .copied_icon(Icon::Checkmark.glyph())
                .icon_variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label(t!("view.image.copy"))
                .help(t!("view.image.copy_help"))
                .copied_label(t!("view.image.copied"))
                .copied_help(t!("view.image.copied"))
                .copied(s.image_copied())
                .disabled(!loaded)
                .build(kit)
                .key("copy-image"),
        )
        .child(
            IconButton::new(Icon::Save.glyph())
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label(t!("view.image.save"))
                .help(t!("view.image.save_help"))
                .disabled(!loaded)
                .on_press(App::save_image)
                .build(kit)
                .key("save-image"),
        )
}

fn toast_entry(toast: El) -> El {
    toast
        .transition(Transition::opacity().springs(OVERLAY_SPRINGS))
        .animated_changes()
}

fn dismiss_update(s: &mut App) {
    if let update::State::Available(release) = &s.update_state {
        s.dismissed_update = Some(release.version.clone());
    }
}

fn toasts(s: &App, cx: &Cx<App>, kit: &Kit) -> El {
    let mut region = ToastRegion::new();
    let mut width: f32 = 320.0;
    if s.page == Page::Viewer && s.active.is_some() {
        let right = if matches!(s.preview, Preview::Ready(_)) && s.rail().is_some() {
            FRAME_INSET + RAIL_INSET + section::RAIL_WIDTH + 8.0
        } else {
            32.0
        };
        width = width.min(cx.window_width() - window_sidebar(s, cx).shown_width() - right - 8.0);
        region = region.pin(None, None, Some(right), Some(56.0));
    }
    if s.page == Page::Viewer && s.optimizing_textures() {
        region = region.toast(toast_entry(
            Toast::new("optimizing-textures", t!("packs.optimizing_textures"))
                .width(width)
                .wrap_title(true)
                .build(kit),
        ));
    }
    if let Some(notice) = s.notice_text() {
        region = region.toast(toast_entry(
            Toast::new("notice", notice)
                .width(width)
                .wrap_title(true)
                .on_close(|s: &mut App| s.dismiss_notice())
                .build(kit),
        ));
    }
    if s.page == Page::Viewer && s.source_changed {
        region = region.toast(toast_entry(
            Toast::new("source-changed", t!("view.toast.source_changed"))
                .width(width)
                .action(
                    kit,
                    t!("view.toast.reload"),
                    true,
                    |s: &mut App, _: &mut Tx| {
                        s.reload_source();
                    },
                )
                .on_close(|s: &mut App| s.source_changed = false)
                .build(kit),
        ));
    }
    if s.page == Page::Viewer
        && let update::State::Available(release) = &s.update_state
        && s.dismissed_update.as_ref() != Some(&release.version)
        && s.preferences.auto_update
    {
        region = region.toast(toast_entry(
            Toast::new("update-available", t!("view.toast.update_available"))
                .width(width)
                .on_close(dismiss_update)
                .action(
                    kit,
                    t!("view.toast.view_update"),
                    true,
                    |s: &mut App, _: &mut Tx| {
                        dismiss_update(s);
                        s.preferences_section = preferences_ui::PreferencesSection::Updates;
                        s.open_page(Page::Preferences);
                    },
                )
                .build(kit),
        ));
    }
    region.build(kit).instant_changes()
}

/// The preferences page keeps the viewer's frame: its sections take the window's sidebar, at
/// the sidebar's width, shown even where the viewer hides it.
fn preferences(s: &App, cx: &mut Cx<App>, kit: &Kit) -> El {
    let section = s.preferences_section.key();
    let body = contained(kit, "preferences-body", section, &mut Vec::new(), |_| {
        preferences_ui::view(s, kit)
    });
    window_split(
        s,
        cx,
        kit,
        body,
        preferences_ui::sidebar(s, kit, back_row(kit)),
        Toolbar::new().title(s.preferences_section.title()),
    )
    .children(
        (s.preferences_section == preferences_ui::PreferencesSection::Appearance).then(|| {
            rune::effect(preferences_ui::SKY_LIGHT_EFFECT)
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .inert()
                .a11y_hidden()
        }),
    )
}

fn page_shell(cx: &mut Cx<App>, kit: &Kit, title: &str, body: El) -> El {
    cx.focus_into_popovers();
    ShellPage::new(body)
        .title(title)
        .leading(back(kit))
        .titlebar_inset(cx.titlebar_inset())
        .frame_inset(FRAME_INSET)
        .build(kit)
}

fn back_row(kit: &Kit) -> El {
    SidebarRow::new(t!("view.back"))
        .icon(Icon::Back.glyph())
        .height(32.0)
        .on_select(|s: &mut App, _| s.open_page(Page::Viewer))
        .build(kit)
        .key("back")
}

fn back(kit: &Kit) -> El {
    Button::new(t!("view.back"))
        .icon(Icon::Back.glyph())
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Regular)
        .help(t!("view.back_help"))
        .on_press(|s: &mut App| s.open_page(Page::Viewer))
        .build(kit)
        .key("back")
}

pub(crate) fn thumbnail(image: &rune::Image) -> El {
    el().size(16.0, 16.0)
        .radius(3.0)
        .pixels_fit(image.pixels(), rune::SurfaceFit::Fill)
}
#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, KeyEvent, Mods, Runtime};
    use std::path::PathBuf;
    use std::sync::Arc;

    #[test]
    fn keyboard_selection_and_close_keep_focus_in_the_tab_strip() {
        let mut app = App::new();
        app.open_demos(&mut Tx::default());
        let mut rt = Runtime::new(app, view, (1120.0, 740.0), Env::new(true, 1.0));
        rt.on_key = Some(App::key);
        rt.frame(0.0);
        rt.update(|_, tx| tx.focus("t-0", true));
        rt.frame(0.0);
        let press = |rt: &mut Runtime<App>, key| {
            rt.key(KeyEvent {
                key,
                mods: Mods::default(),
            });
            rt.frame(0.0);
        };
        press(&mut rt, Key::Right);
        assert_eq!(rt.state.active, Some(1));
        press(&mut rt, Key::Left);
        assert_eq!(rt.state.active, Some(0));
        press(&mut rt, Key::Tab);
        press(&mut rt, Key::Text(" ".into()));
        assert!(!rt.state.tabs.iter().any(|tab| tab.id == 0));
        assert_eq!(rt.state.active, Some(1));
        assert!(rt.elements().iter().any(|e| e.focused && e.role == "tab"));
    }

    #[test]
    fn narrow_preferences_keep_navigation_and_restore_the_wide_sidebar() {
        let mut app = App::new();
        app.page = Page::Preferences;
        app.preferences_section = preferences_ui::PreferencesSection::Controls;
        let wide = app.sidebar.max_width();
        app.sidebar.set_width(wide);
        app.sidebar.set_open(false);
        let mut rt = Runtime::new(app, view, (680.0, 480.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let (back, _) = rt.presented("back").expect("preferences navigation");
        let (main, _) = rt.presented("main-pane").expect("preferences pane");
        assert!(back[0] >= 0.0 && back[0] + back[2] <= main[0]);
        assert!(main[2] > main[0], "settings need more room than navigation");

        rt.set_viewport((1120.0, 740.0), 1.0);
        rt.frame(1.0);
        let (main, _) = rt.presented("main-pane").expect("preferences pane");
        assert_eq!(main[0], wide);
        assert!(!rt.state.sidebar.is_open(), "viewer stays collapsed");
    }

    #[test]
    fn sidebar_drag_starts_at_the_visible_edge_after_narrowing() {
        for page in [Page::Viewer, Page::Preferences] {
            let mut app = App::new();
            if page == Page::Viewer {
                app.open_demos(&mut Tx::default());
            }
            app.page = page;
            app.preferences_section = preferences_ui::PreferencesSection::Controls;
            let wide = app.sidebar.max_width();
            let min = app.sidebar.min_width();
            app.sidebar.set_width(wide);
            app.sidebar.set_open(page == Page::Viewer);
            let mut rt = Runtime::new(app, view, (1120.0, 740.0), Env::new(true, 1.0));
            rt.frame(0.0);
            rt.set_viewport((680.0, 480.0), 1.0);
            rt.frame(1.0);
            let (main, _) = rt.presented("main-pane").expect("narrow main pane");
            assert!(main[0] > min && main[0] < min + 24.0);
            let (grip, _) = rt.presented("sidebar-grip").expect("visible sidebar grip");
            let x = grip[0] + grip[2] * 0.5;
            let y = grip[1] + grip[3] * 0.5;
            rt.pointer_move(x, y);
            rt.pointer_down(x, y);
            rt.frame(0.0);
            rt.pointer_move(x - 24.0, y);
            rt.frame(0.0);
            rt.pointer_up(x - 24.0, y);
            rt.frame(0.0);
            let (main, _) = rt.presented("main-pane").expect("main pane");
            assert_eq!(main[0], min);
            rt.set_viewport((1120.0, 740.0), 1.0);
            rt.frame(1.0);
            let (main, _) = rt.presented("main-pane").expect("main pane");
            assert_eq!(main[0], min, "an explicit drag replaces the saved width");
            assert_eq!(rt.state.sidebar.is_open(), page == Page::Viewer);
        }
    }

    fn welcome_app() -> App {
        let mut app = App::new();
        app.setup(Arc::new(|| {}));
        app.logo
            .as_ref()
            .expect("logo loads")
            .wait()
            .expect("logo decodes");
        app
    }

    #[test]
    fn welcome_keeps_the_toolbar_inside_the_card_with_or_without_the_sidebar() {
        let mut rt = Runtime::new(welcome_app(), view, (680.0, 480.0), Env::new(true, 1.0));
        let lights = rune::Chrome::DEFAULT.titlebar_inset();
        rt.set_titlebar_inset(lights);
        rt.set_system_reduced_motion(true);
        rt.frame(0.0);
        let (main, _) = rt.presented("main-pane").unwrap();
        let (toggle, _) = rt.presented("sidebar-toggle").unwrap();
        assert_eq!(main[1], FRAME_INSET);
        assert!(toggle[0] >= lights && toggle[0] + toggle[2] <= main[0]);

        let click = |rt: &mut Runtime<App>, key| {
            let (x, y) = rt.find(key).unwrap();
            rt.pointer_move(x, y);
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(1.0);
        };
        click(&mut rt, "sidebar-toggle");
        assert!(!rt.state.sidebar.is_open());
        let (main, _) = rt.presented("main-pane").unwrap();
        let (toggle, _) = rt.presented("sidebar-toggle").unwrap();
        let (packs, _) = rt.presented("texture-packs").unwrap();
        assert_eq!(main[1], main[0], "same inset at the top and left");
        assert!(toggle[0] >= lights && toggle[0] + toggle[2] <= packs[0]);

        click(&mut rt, "preferences");
        assert!(rt.state.page == Page::Preferences);
        let (main, _) = rt.presented("main-pane").unwrap();
        let (toolbar, _) = rt.presented("toolbar").unwrap();
        assert!(main[1] >= toolbar[1] + toolbar[3]);
    }

    #[test]
    fn drop_hover_anywhere_shows_the_overlay_only_in_the_main_panel() {
        let mut rt = Runtime::new(welcome_app(), view, (1120.0, 740.0), Env::new(true, 1.0));
        rt.frame(0.0);

        let files = vec![PathBuf::from("/tmp/example.schem")];
        rt.drag_files(files.clone(), Some((30.0, 400.0)));
        rt.frame(1.0 / 60.0);
        assert!(
            rt.state.dropping,
            "the window still accepts drops everywhere"
        );

        let (overlay, _) = rt.presented("drop-overlay").expect("overlay is drawn");
        let (main, _) = rt.presented("main-pane").expect("main pane is drawn");
        assert!(
            overlay[0] >= main[0] - 1.0
                && overlay[1] >= main[1] - 1.0
                && overlay[0] + overlay[2] <= main[0] + main[2] + 1.0
                && overlay[1] + overlay[3] <= main[1] + main[3] + 1.0,
            "overlay {overlay:?} must stay inside main pane {main:?}"
        );

        rt.drop_files(files, Some((30.0, 400.0)));
        rt.frame(2.0 / 60.0);
        assert!(
            !rt.state.dropping,
            "dropping outside the panel still opens files"
        );
    }
}
