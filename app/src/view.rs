use rune::{
    Cursor, Cx, Edge, Effect, El, Phase, PointerButton, Spring, SpringPair, Stagger, TextStyle,
    Transition, Tx, col, el, icon, row, text,
};
use rune_kit::shell::{
    Page as ShellPage, Sidebar, SidebarHeader, SidebarRow, SidebarToggle, SplitView, TabItem,
    TabOrientation, TabOverflow, TabStrip, Toolbar,
};
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, Spinner, Switch, Toast,
    ToastRegion,
};

use crate::app::{App, Capture, Page, Preview, VIEWPORT, ZOOM_STEP, title};
use crate::browse::{self, BrowseRow};
use crate::formats;
use crate::icons::Icon;
use crate::preferences::Action;
use crate::render::camera::Preset;
use crate::section::{self, Bounds, LayerRange, Overlay};
use crate::{preferences_ui, preview, resources, update};

pub(crate) const SCENE_EFFECT: u32 = 1;
pub(crate) const LIGHTING_SCENE: &str = "lighting-scene";
/// Rune Kit's tab pill radius, so the active tab's wash sits flush in its surface.
const TAB_RADIUS: f32 = 6.0;
/// Rune Kit's title bar height, Large toggle size, and the gap to a control beside it.
const TITLEBAR_HEIGHT: f32 = 48.0;
const TOGGLE_SIZE: f32 = 28.0;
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

fn replace() -> Transition {
    instant_exit(reveal())
}

const OPEN_SHORTCUT: &str = if cfg!(target_os = "macos") {
    "⌘O"
} else {
    "Ctrl+O"
};
const OPEN_FOLDER_SHORTCUT: &str = if cfg!(target_os = "macos") {
    "⇧⌘O"
} else {
    "Ctrl+Shift+O"
};
const SETTINGS_SHORTCUT: &str = if cfg!(target_os = "macos") {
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
    };
    let base = match s.page {
        Page::Viewer => split(s, cx, &kit),
        Page::Preferences => preferences(s, cx, &kit),
        Page::TexturePacks => page_shell(cx, &kit, "Texture Packs", texture_packs(s, &kit)),
    }
    .key(page_key)
    .transition(instant_exit(Transition::opacity().springs(PAGE_SPRINGS)))
    .on_key_up(App::key_up)
    .on_drop_hover(|s: &mut App, inside, _| s.dropping = inside)
    .on_drop_files(|s: &mut App, paths, _| {
        s.dropping = false;
        s.open_paths(paths.to_vec());
    });
    rune_kit::root(base, [toasts(s, &kit)])
}

fn drop_overlay(kit: &Kit) -> El {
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
        .child(
            text("Drop schematics to open them")
                .font(kit.ty.body_medium)
                .color(kit.c.text_base),
        )
        .child(
            text("They open in a tab beside this one")
                .font(kit.ty.small)
                .color(kit.c.text_muted),
        )
}

fn split(s: &App, cx: &mut Cx<App>, kit: &Kit) -> El {
    let main = viewer(s, kit);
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
                    .label("Texture Packs")
                    .help("Manage texture packs")
                    .on_press(|s: &mut App| s.open_page(Page::TexturePacks))
                    .build(kit)
                    .key("texture-packs"),
            )
            .trailing(
                IconButton::new(Icon::Settings.glyph())
                    .variant(IconButtonVariant::GhostMuted)
                    .label("Preferences")
                    .help("Open preferences")
                    .shortcut(SETTINGS_SHORTCUT)
                    .on_press(|s: &mut App| s.open_page(Page::Preferences))
                    .build(kit)
                    .key("preferences"),
            );
    }
    let sidebar = sidebar(s, kit);
    let mut split = SplitView::new(main)
        .sidebar(&s.sidebar, |s: &mut App| &mut s.sidebar, sidebar)
        .toolbar(toolbar)
        .titlebar_inset(cx.titlebar_inset())
        .frame_inset(8.0)
        .sidebar_padding(16.0, 12.0)
        .sidebar_toggle(
            SidebarToggle::new()
                .size(ControlSize::Large)
                .edge(16.0)
                .gap(4.0)
                .in_header()
                .shortcut(""),
        )
        .reduced_motion(cx.is_reduced_motion());
    if s.tabs.is_empty() {
        split = split.toolbar_in_panel();
    }
    split.build(kit)
}

fn viewer(s: &App, kit: &Kit) -> El {
    let content = if s.active.is_none() {
        welcome(s, kit)
    } else {
        stage(s, kit)
    };
    let mut viewer = col()
        .key("viewer")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(content);
    if s.active.is_some() {
        viewer = viewer.child(
            stage_caption(s, kit)
                .unwrap_or_else(|| preview_metadata(s, kit))
                .absolute(8.0, 8.0),
        );
    }
    if s.dropping {
        viewer = viewer.child(drop_overlay(kit));
    }
    viewer
}

fn tabs(s: &App, cx: &mut Cx<App>, kit: &Kit) -> El {
    let active = s.active_tab().map(|tab| tab.tab_token.as_str());
    let (surface, edge) = (kit.c.bg_base, kit.c.border_muted);
    let items = s.tabs.iter().map(|tab| {
        let label = title(&tab.path);
        let help = tab.path.display().to_string();
        let key = format!("tab-{}", tab.id);
        let mut item = TabItem::new(tab.tab_token.as_str(), label).closable(true);
        if let Some(image) = s.thumbnails.get(&tab.path) {
            item = item.avatar(thumbnail(image));
        } else {
            item = item.icon(Icon::Cube.glyph());
        }
        item.decorate(move |slot, _| {
            slot.key(key)
                .help(help)
                .radius(TAB_RADIUS)
                .fill(surface)
                .border(1.0, edge)
                .clip_rounded(TAB_RADIUS)
        })
    });
    TabStrip::new("tab-strip", TabOrientation::Horizontal)
        .tabs(items)
        .active(active)
        .viewport_width(cx.layout_size("tab-strip").map(|size| size[0]))
        .overflow(TabOverflow::ShrinkThenScroll {
            min_width: 104.0,
            max_width: 164.0,
            pinned_width: 36.0,
            fade_width: 16.0,
        })
        .gap(4.0)
        .row_height(28.0)
        .close_tab_stop(true)
        .fill(surface)
        .close_icon(Icon::Dismiss.glyph())
        .label("Open schematics")
        .on_select(|s: &mut App, id: &str, tx: &mut Tx| {
            if let Ok(id) = id.parse::<u64>() {
                s.activate(id, tx);
            }
        })
        .on_close(|s: &mut App, id: &str, tx: &mut Tx| {
            if let Ok(id) = id.parse::<u64>() {
                s.close_tab(id, tx);
            }
        })
        .build(kit)
}

fn welcome(s: &App, kit: &Kit) -> El {
    let extensions = formats::EXTENSIONS.join("    ");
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
            Button::new("Open Files…")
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
            Button::new("Open Folder…")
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
                .child(
                    text("Drop schematics or worlds anywhere to preview them offline")
                        .font(kit.ty.ui)
                        .color(kit.c.text_muted),
                ),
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
    let mut examples = row().gap(8.0).items_center();
    if !s.demos.is_empty() {
        examples = examples.child(
            Button::new("Explore schematics")
                .icon(Icon::BoxMultiple.glyph())
                .variant(ButtonVariant::GhostMuted)
                .on_press(|s: &mut App| s.open_paths(s.demos.clone()))
                .build(kit)
                .key("welcome-examples"),
        );
    }
    let examples = examples.child(
        Button::new("Explore a world")
            .icon(Icon::Globe.glyph())
            .variant(ButtonVariant::GhostMuted)
            .on_press(App::open_world_demo)
            .build(kit)
            .key("welcome-world"),
    );
    let examples = examples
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
            text(format!("Version {}", env!("CARGO_PKG_VERSION")))
                .font(kit.ty.small)
                .color(kit.c.text_faint)
                .mt(24.0),
        )
}

fn sidebar(s: &App, kit: &Kit) -> El {
    let mut sidebar = Sidebar::new()
        .label("Nearby schematics")
        .inset(0.0)
        .header_gap(2.0)
        .header_padding(0.0, 8.0)
        .row_gap(2.0);
    if let Some((all, _)) = s.nearby() {
        let (label, detail) = s.nearby_directory().map_or_else(
            || {
                (
                    "Selected files".into(),
                    "Schematics from multiple folders".into(),
                )
            },
            |folder| {
                (
                    folder
                        .file_name()
                        .unwrap_or(folder.as_os_str())
                        .to_string_lossy(),
                    folder.to_string_lossy(),
                )
            },
        );
        sidebar = sidebar.header(
            SidebarHeader::new(label.into_owned())
                .count(all.len())
                .build(kit)
                .help(detail),
        );
        let count = if s.browse_rows.is_empty() {
            all.len()
        } else {
            s.browse_rows.len()
        };
        let rows_kit = kit.clone();
        let height = if all.first().is_some_and(|path| s.demos.contains(path)) {
            48.0
        } else {
            32.0
        };
        sidebar = sidebar.row_height(height).virtual_rows(
            count,
            |s: &App, at| match s.browse_rows.get(at) {
                Some(BrowseRow::Group(id)) => browse::group_key(&s.nearby_groups()[*id]).into(),
                Some(BrowseRow::File { index, .. }) => format!("browse-{index}").into(),
                None => format!("browse-{at}").into(),
            },
            move |s: &App, at| match s.browse_rows.get(at) {
                Some(BrowseRow::Group(id)) => {
                    region_group_row(s, &s.nearby_groups()[*id], &rows_kit)
                }
                Some(BrowseRow::File { index, grouped }) => {
                    browse_file_row(s, *index, *grouped, height, &rows_kit)
                }
                None => browse_file_row(s, at, false, height, &rows_kit),
            },
        );
    } else {
        sidebar = sidebar
            .header(
                SidebarRow::new("Open Files…")
                    .icon(Icon::OpenFiles.glyph())
                    .detail(OPEN_SHORTCUT)
                    .height(32.0)
                    .on_select(|s: &mut App, tx: &mut Tx| s.open_dialog(tx))
                    .build(kit)
                    .key("sidebar-open-files"),
            )
            .header(
                SidebarRow::new("Open Folder…")
                    .icon(Icon::OpenFolder.glyph())
                    .detail(OPEN_FOLDER_SHORTCUT)
                    .height(32.0)
                    .on_select(|s: &mut App, tx| s.open_folder(tx))
                    .build(kit)
                    .key("sidebar-open-folder"),
            );
    }
    sidebar = sidebar
        .footer(
            SidebarRow::new("Texture Packs")
                .icon(Icon::BoxMultiple.glyph())
                .height(32.0)
                .on_select(|s: &mut App, _| s.open_page(Page::TexturePacks))
                .build(kit)
                .key("sidebar-texture-packs"),
        )
        .footer(
            SidebarRow::new("Preferences")
                .icon(Icon::Settings.glyph())
                .detail(SETTINGS_SHORTCUT)
                .height(32.0)
                .on_select(|s: &mut App, _| s.open_page(Page::Preferences))
                .build(kit)
                .key("sidebar-preferences"),
        );
    let mut browser = col()
        .key("schematic-browser")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(sidebar.build(kit));
    if s.nearby().is_some() {
        browser = browser.child(
            IconButton::new(Icon::Home.glyph())
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Large)
                .label("Home")
                .help("Return to home")
                .on_press(|s: &mut App| s.home())
                .build(kit)
                .key("sidebar-home")
                .pin(
                    None,
                    Some(-(TITLEBAR_HEIGHT + TOGGLE_SIZE) / 2.0),
                    Some(TOGGLE_SIZE + TOGGLE_GAP),
                    None,
                ),
        );
    }
    browser
}

fn browse_file_row(s: &App, at: usize, grouped: bool, height: f32, kit: &Kit) -> El {
    let Some((paths, selected)) = s.nearby() else {
        return col();
    };
    let Some(path) = paths.get(at) else {
        return col();
    };
    let mut row = if let Some(demo) = resources::demo_for_path(&s.demos, path) {
        SidebarRow::new(demo.name)
            .subtitle(format!("by {}", demo.author))
            .trailing(
                IconButton::new(Icon::Open.glyph())
                    .variant(IconButtonVariant::GhostMuted)
                    .control_size(ControlSize::Small)
                    .label(format!("Open credits for {}", demo.name))
                    .help(demo.url)
                    .on_press(move |s: &mut App, tx: &mut Tx| {
                        if let Err(error) = tx.open_url(demo.url) {
                            s.notice = Some(error.to_string());
                        }
                    })
                    .build(kit)
                    .key(format!("demo-credit-{at}")),
            )
    } else {
        SidebarRow::new(title(path))
    }
    .height(height - 2.0)
    .depth(u8::from(grouped))
    .selected(at == selected)
    .on_select(move |s: &mut App, tx: &mut Tx| s.browse_at(at, tx));
    if grouped {
        // A region file's whole-file thumbnail would misrepresent the streamed world.
        row = row.icon(Icon::Cube.glyph());
    } else if let Some(image) = s.thumbnails.get(path) {
        row = row.avatar(thumbnail(image));
    } else {
        row = row.icon(Icon::Cube.glyph());
    }
    col()
        .w_full()
        .h(height)
        .pb(2.0)
        .child(row.build(kit).w_full().help(path.display().to_string()))
}

fn region_group_row(s: &App, group: &browse::RegionGroup, kit: &Kit) -> El {
    let collapsed = !s.region_group_expanded(&group.directory);
    let active = s
        .nearby()
        .is_some_and(|(_, selected)| group.members.binary_search(&selected).is_ok());
    let directory = group.directory.clone();
    let help = format!(
        "{} · {} regions",
        group.directory.display(),
        group.members.len()
    );
    let header = SidebarHeader::new(group.label())
        .count(group.members.len())
        .collapsed(collapsed)
        .on_toggle(move |s: &mut App, tx: &mut Tx| {
            s.toggle_region_group(directory.clone());
            if active && let Some(key) = s.browse_selection_key() {
                tx.scroll_into_view_in("schematic-browser", key);
            }
        })
        .build(kit);
    let header = if collapsed && active {
        header.fill(kit.c.pressed)
    } else {
        header
    };
    col().w_full().h(32.0).center_y().child(header.help(help))
}

fn stage(s: &App, kit: &Kit) -> El {
    let model = rune::effect(SCENE_EFFECT)
        .key(VIEWPORT)
        .label("Schematic viewport")
        .role("region")
        .focusable(true)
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
        .on_wheel(|s: &mut App, wheel, _| {
            s.wheel_camera(&wheel);
            true
        })
        .on_magnify(|s: &mut App, event, _| {
            if s.spectator {
                return false;
            }
            s.zoom_at([event.x, event.y], (1.0 + event.delta).recip());
            true
        });
    let mut preview = col()
        .key("preview")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(model);
    if let Some(image) = s.placeholder() {
        preview = preview.child(load_placeholder(image));
    }
    let mut preview = preview.child(export_controls(s, kit)).child(
        row()
            .key("preview-footer")
            .pin(Some(8.0), None, Some(12.0), Some(8.0))
            .gap(12.0)
            .center_y()
            .child(viewport_overlay(kit).child(view_controls(s, kit))),
    );
    if let Some(rail) = section_rail(s, kit) {
        preview = preview.child(rail);
    }
    preview
}

/// The cached thumbnail shown dimmed until the first geometry of a cold load draws.
fn load_placeholder(image: &rune::Image) -> El {
    col()
        .key("load-placeholder")
        .transition(Transition::opacity())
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
        section::Edge::High => ("section-high", "Top visible layer"),
        section::Edge::Low => ("section-low", "Bottom visible layer"),
    };
    el().key(key)
        .absolute(section::TRACK_X - section::CAP_WIDTH * 0.5, top)
        .size(section::CAP_WIDTH, section::CAP_HEIGHT)
        .radius(section::CAP_HEIGHT * 0.5)
        .fill(kit.c.bg_accent)
        .hover(kit.alpha(kit.c.text_base, 0.18))
        .cursor(Cursor::ResizeRow)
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
        .on_drag(|s: &mut App, drag, tx| s.section_drag(drag, tx))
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
                .label(format!("Show layer {layer}"))
                .on_press(move |s: &mut App| s.set_section(LayerRange::new(layer, layer)));
        }
        picker = picker.child(item);
    }
    if !interactive {
        picker = picker.inert();
    }
    picker
}

fn section_readout(kit: &Kit, range: LayerRange, band: section::Band) -> El {
    let top = (band.top + band.height * 0.5 - 13.0).clamp(0.0, section::RAIL_HEIGHT - 26.0);
    col()
        .key("section-readout")
        .absolute(0.0, top)
        .w(112.0)
        .h(26.0)
        .center()
        .radius(6.0)
        .fill(kit.c.bg_base)
        .border(1.0, kit.c.border_base)
        .inert()
        .child(
            text(format!("{}–{}", range.low, range.high))
                .w_full()
                .align(rune::Align::Center)
                .font(TextStyle {
                    line_height: 16.0,
                    ..kit.ty.small
                })
                .color(kit.c.text_base)
                .a11y_hidden(),
        )
}

fn section_rail(s: &App, kit: &Kit) -> Option<El> {
    if !matches!(s.preview, Preview::Ready(_)) {
        return None;
    }
    let tab = s.active_tab()?;
    let (min, max) = tab.layers?;
    let bounds = Bounds { min, max };
    let section = tab.camera.section();
    let range = section.unwrap_or_else(|| bounds.all());
    let band = section::band(range, bounds, section::RAIL_HEIGHT);
    let band_x = section::TRACK_X - section::KNOB_WIDTH * 0.5;

    let mut rail = row()
        .key("section-rail")
        .size(section::RAIL_WIDTH, section::RAIL_HEIGHT)
        .drawn_rect_into(&s.section_rail)
        .hover_group()
        .role("group")
        .label("Layer section")
        .help(
            "Drag the top or bottom edge to show a layer range. Scroll to step. Double-click to show every layer.",
        )
        .on_drag(|s: &mut App, drag, tx| s.section_drag(drag, tx))
        .on_wheel(|s: &mut App, wheel, _| s.section_wheel(&wheel))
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
                .cursor(Cursor::Grab)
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

    if !full && range.low == range.high {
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

    rail = rail
        .child(section_handle(
            kit,
            section::Edge::High,
            band.top,
            range.high,
            LayerRange {
                low: range.low,
                high: max,
            },
        ))
        .child(section_handle(
            kit,
            section::Edge::Low,
            band.top + band.height - section::CAP_HEIGHT,
            range.low,
            LayerRange {
                low: min,
                high: range.high,
            },
        ))
        .child(
            text(format!("{max}"))
                .key("section-max-label")
                .absolute(section::TRACK_X + 16.0, 0.0)
                .font(TextStyle {
                    line_height: 14.0,
                    ..kit.ty.small
                })
                .color(kit.c.text_faint)
                .group_opacity(0.6, 1.0)
                .a11y_hidden(),
        )
        .child(
            text(format!("{min}"))
                .key("section-min-label")
                .absolute(section::TRACK_X + 16.0, section::RAIL_HEIGHT - 14.0)
                .font(TextStyle {
                    line_height: 14.0,
                    ..kit.ty.small
                })
                .color(kit.c.text_faint)
                .group_opacity(0.6, 1.0)
                .a11y_hidden(),
        );

    match section::overlay(section, s.section_hover, s.section_drag) {
        Some(Overlay::Picker {
            centre,
            interactive,
        }) => {
            rail = rail.child(section_picker(kit, bounds, centre, interactive));
        }
        Some(Overlay::Readout(range)) => {
            rail = rail.child(section_readout(kit, range, band));
        }
        None => {}
    }

    Some(
        row()
            .key("section-rail-layer")
            .pin(None, Some(0.0), Some(0.0), Some(0.0))
            .w(section::RAIL_WIDTH + 12.0)
            .pr(12.0)
            .items_center()
            .justify_end()
            .child(rail),
    )
}

fn stage_caption(s: &App, kit: &Kit) -> Option<El> {
    let mut caption = row()
        .key("stage-caption")
        .transition(Transition::offset(0.0, -8.0).combined(Transition::opacity()))
        .padding(8.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .fill(kit.c.bg_base)
        .border(1.0, kit.c.border_base);
    match &s.preview {
        Preview::Loading(phase, done, total) => {
            let status = match *phase {
                "decode" => "Reading schematic",
                "mesh" => "Building geometry",
                "upload" => "Uploading geometry",
                other => other,
            };
            let label = if *total == 0 {
                status.to_string()
            } else {
                format!("{status} {done}/{total}")
            };
            caption = caption
                .child(Spinner::new().size(12.0).color(kit.c.icon_muted).build(kit))
                .child(
                    text(label)
                        .key("load-progress")
                        .font(kit.ty.small)
                        .color(kit.c.text_base),
                )
                .child(
                    Button::new("Cancel")
                        .variant(ButtonVariant::GhostMuted)
                        .control_size(ControlSize::Small)
                        .on_press(|s: &mut App, tx: &mut Tx| {
                            if let Some(id) = s.active {
                                s.close_tab(id, tx);
                            }
                        })
                        .build(kit),
                );
        }
        Preview::Failed(error) => {
            caption = caption.max_w(360.0).child(
                text(error)
                    .key("preview-error")
                    .font(kit.ty.small)
                    .color(kit.c.text_base)
                    .wrap(),
            );
        }
        _ => return None,
    }
    Some(caption)
}

fn viewport_overlay(kit: &Kit) -> El {
    row()
        .center_y()
        .padding(4.0)
        .radius(6.0)
        .fill(kit.alpha(kit.c.bg_base, 0.9))
}

fn view_controls(s: &App, kit: &Kit) -> El {
    let loaded = matches!(s.preview, Preview::Ready(_));
    let shortcut = |action: Action| s.preferences.binding(action).label();
    let world = s.active_tab().is_some_and(|tab| tab.camera.is_world());
    if s.spectator
        && let Some(tab) = s.active_tab()
    {
        return row()
            .key("flight-controls")
            .gap(8.0)
            .center_y()
            .child(
                IconButton::new(Icon::Person.glyph())
                    .variant(IconButtonVariant::GhostMuted)
                    .control_size(ControlSize::Small)
                    .label("Leave spectator")
                    .shortcut(shortcut(Action::FlyExit))
                    .on_press(App::toggle_flying)
                    .build(kit)
                    .key("spectator"),
            )
            .child(
                text(format!(
                    "{:.1} blocks/s · Scroll to change speed · {} to exit",
                    tab.camera.flight_speed(),
                    shortcut(Action::FlyExit)
                ))
                .font(kit.ty.small)
                .color(kit.c.text_base),
            );
    }
    let mut presets = row().gap(2.0);
    if loaded {
        for (name, preset) in [
            ("Isometric", Preset::Isometric),
            ("Top", Preset::Top),
            ("Front", Preset::Front),
        ] {
            if world && matches!(preset, Preset::Front) {
                continue;
            }
            presets = presets.child(
                Button::new(name)
                    .variant(ButtonVariant::GhostMuted)
                    .control_size(ControlSize::Small)
                    .on_press(move |s: &mut App| {
                        if let Some(camera) = s.camera_mut() {
                            camera.preset(preset);
                        }
                    })
                    .build(kit)
                    .key(format!("view-{name}"))
                    .help("Use an orthographic view until Fit or Home"),
            );
        }
    }
    row()
        .key("view-controls")
        .gap(2.0)
        .center_y()
        .child(
            IconButton::new(Icon::FullScreen.glyph())
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label(if world { "Home" } else { "Fit" })
                .help(if world {
                    "Return to the opened region"
                } else {
                    "Fit the schematic in view"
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
                .label("Zoom out")
                .help("Zoom out")
                .shortcut(shortcut(Action::ZoomOut))
                .on_press(|s: &mut App, tx: &mut Tx| s.zoom_camera(ZOOM_STEP.recip(), tx))
                .build(kit)
                .key("zoom-out"),
        )
        .child(
            IconButton::new(Icon::ZoomIn.glyph())
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label("Zoom in")
                .help("Zoom in")
                .shortcut(shortcut(Action::ZoomIn))
                .on_press(|s: &mut App, tx: &mut Tx| s.zoom_camera(ZOOM_STEP, tx))
                .build(kit)
                .key("zoom-in"),
        )
        .children((!s.streaming()).then(|| {
            IconButton::new(Icon::Grid.glyph())
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label(if s.grid { "Hide grid" } else { "Show grid" })
                .help(if s.grid {
                    "Hide the block grid"
                } else {
                    "Show the block grid"
                })
                .state(if s.grid {
                    rune_kit::State::Pressed
                } else {
                    rune_kit::State::Rest
                })
                .on_press(|s: &mut App| s.toggle_grid())
                .build(kit)
                .key("toggle-grid")
        }))
        .child(
            IconButton::new(Icon::Person.glyph())
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label("Spectator mode")
                .help("Fly with the keyboard and mouse. Scroll to change speed.")
                .shortcut(shortcut(Action::ToggleSpectator))
                .disabled(!loaded)
                .on_press(App::toggle_flying)
                .build(kit)
                .key("spectator"),
        )
        .child(presets)
}

fn export_controls(s: &App, kit: &Kit) -> El {
    let loaded = matches!(s.preview, Preview::Ready(_));
    viewport_overlay(kit)
        .key("export-controls")
        .pin(None, Some(8.0), Some(8.0), None)
        .gap(2.0)
        .child(
            IconButton::new(Icon::Copy.glyph())
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label("Copy image")
                .help("Copy the preview as an image")
                .disabled(!loaded)
                .on_press(|s: &mut App| s.capture = Some(Capture::Copy))
                .build(kit)
                .key("copy-image"),
        )
        .child(
            IconButton::new(Icon::Save.glyph())
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label("Save image…")
                .help("Save the preview as an image")
                .disabled(!loaded)
                .on_press(App::save_image)
                .build(kit)
                .key("save-image"),
        )
}

fn preview_metadata(s: &App, kit: &Kit) -> El {
    let counts = match &s.preview {
        Preview::Ready(data) => format!(
            "{} blocks  ·  {} triangles",
            data.block_count, data.triangle_count
        ),
        Preview::Loading(..) => "Loading…".into(),
        Preview::Failed(_) => "Preview unavailable".into(),
        Preview::None => "Preparing preview…".into(),
    };
    viewport_overlay(kit).inert().child(
        text(counts)
            .key("preview-metadata")
            .font(kit.ty.small)
            .color(kit.c.text_muted),
    )
}

fn toast_entry(toast: El) -> El {
    toast
        .transition(Transition::move_edge(Edge::Trailing))
        .animated_changes()
}

fn toasts(s: &App, kit: &Kit) -> El {
    let mut region = ToastRegion::new();
    if let Some(notice) = &s.notice {
        region = region.toast(toast_entry(
            Toast::new("notice", notice.as_str())
                .on_close(|s: &mut App| s.notice = None)
                .build(kit),
        ));
    }
    if s.page == Page::Viewer && s.source_changed {
        region = region.toast(toast_entry(
            Toast::new("source-changed", "This file changed on disk.")
                .action(kit, "Reload", true, |s: &mut App, _: &mut Tx| {
                    s.reload_source();
                })
                .on_close(|s: &mut App| s.source_changed = false)
                .build(kit),
        ));
    }
    if s.page == Page::Viewer
        && matches!(s.update_state, update::State::Available(_))
        && s.preferences.auto_update
    {
        region = region.toast(toast_entry(
            Toast::new("update-available", "An update is available.")
                .action(kit, "View update", true, |s: &mut App, _: &mut Tx| {
                    s.preferences_section = preferences_ui::PreferencesSection::Updates;
                    s.open_page(Page::Preferences);
                })
                .build(kit),
        ));
    }
    // The region's height lands at once, so the toast's own entrance stays horizontal.
    region.build(kit).instant_changes()
}

/// The preferences page keeps the viewer's frame: its sections take the window's sidebar, at
/// the sidebar's width, shown even where the viewer hides it.
fn preferences(s: &App, cx: &mut Cx<App>, kit: &Kit) -> El {
    let mut pane = s.sidebar;
    pane.set_open(true);
    SplitView::new(preferences_ui::view(s, kit))
        .sidebar(
            &pane,
            |s: &mut App| &mut s.sidebar,
            preferences_ui::sidebar(s, kit, back_row(kit)),
        )
        .toolbar(Toolbar::new().title(s.preferences_section.title()))
        .titlebar_inset(cx.titlebar_inset())
        .frame_inset(8.0)
        .sidebar_padding(16.0, 12.0)
        .hide_sidebar_toggle()
        .reduced_motion(cx.is_reduced_motion())
        .build(kit)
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
    let content = col()
        .key("page")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(col().w_full().grow(1.0).min_h(0.0).child(body));
    ShellPage::new(content)
        .title(title)
        .leading(back(kit))
        .titlebar_inset(cx.titlebar_inset())
        .frame_inset(8.0)
        .build(kit)
}

fn back_row(kit: &Kit) -> El {
    SidebarRow::new("Back")
        .icon(Icon::Back.glyph())
        .height(32.0)
        .on_select(|s: &mut App, _| s.open_page(Page::Viewer))
        .build(kit)
        .key("back")
}

fn back(kit: &Kit) -> El {
    Button::new("Back")
        .icon(Icon::Back.glyph())
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Regular)
        .help("Back to the preview")
        .on_press(|s: &mut App| s.open_page(Page::Viewer))
        .build(kit)
        .key("back")
}

fn texture_packs(s: &App, kit: &Kit) -> El {
    let mut content = col().w_full().max_w(640.0).gap(12.0).child(
        text("Enabled packs are applied from top to bottom. Bundled textures are used for missing blocks.")
            .font(kit.ty.small)
            .color(kit.c.text_muted)
            .wrap()
            .w_full(),
    );
    content = content.child(
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(
                Button::new("Import Pack…")
                    .icon(Icon::OpenFiles.glyph())
                    .disabled(s.pack_busy)
                    .on_press(App::show_texture_picker)
                    .build(kit)
                    .key("import-pack"),
            )
            .child(el().grow(1.0).a11y_hidden()),
    );
    if s.packs.is_empty() {
        content = content.child(
            col()
                .key("no-packs")
                .transition(replace())
                .w_full()
                .padding(18.0)
                .gap(4.0)
                .center()
                .radius(kit.radius.lg)
                .fill(kit.c.layer_01)
                .border(1.0, kit.c.border_base)
                .child(
                    text("No texture packs installed")
                        .font(kit.ty.ui_medium)
                        .color(kit.c.text_base),
                )
                .child(
                    text("Import a resource pack ZIP to use its blocks.")
                        .font(kit.ty.small)
                        .color(kit.c.text_muted),
                ),
        );
    }
    for (index, pack) in s.packs.iter().enumerate() {
        let id = pack.id.clone();
        let name = pack.name.clone();
        let remove_id = id.clone();
        let mut order: Vec<_> = s.packs.iter().map(|pack| pack.id.clone()).collect();
        let mut down = order.clone();
        if index > 0 {
            order.swap(index, index - 1);
        }
        if index + 1 < down.len() {
            down.swap(index, index + 1);
        }
        content = content.child(
            row()
                .key(&pack.id)
                .transition(replace())
                .w_full()
                .padding(10.0)
                .gap(8.0)
                .center_y()
                .radius(kit.radius.lg)
                .fill(kit.c.layer_01)
                .border(1.0, kit.c.border_base)
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(
                            text(&name)
                                .font(kit.ty.ui)
                                .color(kit.c.text_base)
                                .truncate(),
                        )
                        .child(
                            text(format!("Priority {}", index + 1))
                                .font(kit.ty.small)
                                .color(kit.c.text_faint),
                        ),
                )
                .child(
                    Switch::new(pack.enabled)
                        .label(name.clone())
                        .disabled(s.pack_busy)
                        .on_toggle(move |s: &mut App| {
                            let id = id.clone();
                            let enabled = !s.packs[index].enabled;
                            s.change_packs(move |lib| {
                                lib.set_enabled(&id, enabled, |layers| {
                                    preview::validate_texture_library(layers, |layer| {
                                        std::fs::read(&layer.path).map_err(|e| e.to_string())
                                    })
                                })
                                .map(|_| ())
                            });
                        })
                        .build(kit),
                )
                .child(
                    IconButton::new(Icon::ArrowUp.glyph())
                        .variant(IconButtonVariant::GhostMuted)
                        .control_size(ControlSize::Small)
                        .label(format!("Move {name} up"))
                        .disabled(index == 0 || s.pack_busy)
                        .on_press(move |s: &mut App| {
                            let order = order.clone();
                            s.change_packs(move |lib| lib.set_order(&order).map(|_| ()));
                        })
                        .build(kit),
                )
                .child(
                    IconButton::new(Icon::ChevronDown.glyph())
                        .variant(IconButtonVariant::GhostMuted)
                        .control_size(ControlSize::Small)
                        .label(format!("Move {name} down"))
                        .disabled(index + 1 == s.packs.len() || s.pack_busy)
                        .on_press(move |s: &mut App| {
                            let down = down.clone();
                            s.change_packs(move |lib| lib.set_order(&down).map(|_| ()));
                        })
                        .build(kit),
                )
                .child(
                    IconButton::new(Icon::Delete.glyph())
                        .variant(IconButtonVariant::GhostMuted)
                        .control_size(ControlSize::Small)
                        .label(format!("Remove {}", s.packs[index].name))
                        .disabled(s.pack_busy)
                        .on_press(move |s: &mut App| {
                            let id = remove_id.clone();
                            s.change_packs(move |lib| lib.remove(&id).map(|_| ()));
                        })
                        .build(kit),
                ),
        );
    }
    col()
        .key("texture-packs")
        .w_full()
        .h_full()
        .min_h(0.0)
        .padding(16.0)
        .items_center()
        .scroll(rune::ScrollSpec {
            stick_bottom: false,
        })
        .child(content)
}

fn thumbnail(image: &rune::Image) -> El {
    el().size(16.0, 16.0)
        .radius(3.0)
        .pixels_fit(image.pixels(), rune::SurfaceFit::Fill)
}
#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};
    use std::path::PathBuf;
    use std::sync::Arc;

    #[test]
    fn drop_hover_anywhere_shows_the_overlay_only_in_the_main_panel() {
        let mut app = App::new();
        app.setup(Arc::new(|| {}));
        app.logo
            .as_ref()
            .expect("logo loads")
            .wait()
            .expect("logo decodes");
        let mut rt = Runtime::new(app, view, (1120.0, 740.0), Env::new(true, 1.0));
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
