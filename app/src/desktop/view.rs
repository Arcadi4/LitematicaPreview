mod tabs;
mod toasts;

use std::hash::Hash;

use rune::{Cx, El, Tx, col, el, row, text};
use rune_kit::shell::{
    Page as ShellPage, PaneState, SidebarRow, SidebarToggle, SplitView, Toolbar, toolbar_height,
};
use rune_kit::{
    Button, ButtonVariant, ControlSize, CopyButton, IconButton, IconButtonMetrics,
    IconButtonVariant, Kit, Spinner,
};

use self::tabs::tabs;
use self::toasts::toasts;
use crate::app::{App, Page, Preview};
use crate::desktop::packs_ui::PackKind;
use crate::desktop::shader_packs_ui::ShaderStatus;
use crate::desktop::source::Source;
use crate::desktop::{library_ui, packs_ui, preferences_ui, shader_packs_ui, texture_packs_ui};
use crate::preferences::Action;
use crate::ui::icons::Icon;
use crate::ui::materials_ui;
use crate::ui::motion;
use crate::ui::viewer_ui::lighting::{dimension_menu, preview_time, world_options};
use crate::ui::viewer_ui::{caption, drop_overlay, stage_rail, view_options, welcome_content};
use crate::ui::viewport::{self, Viewport, toolbar, viewport_overlay};
use litematica_viewer::materials::number;

const FRAME_INSET: f32 = 8.0;
/// Leave room for the preview toolbar and the controls beside preference labels.
const MIN_MAIN_WIDTH: f32 = 464.0;
const TOGGLE_GAP: f32 = 8.0;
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
    .transition(motion::page())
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
        viewer(s, cx, kit, layers)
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

fn viewer(s: &App, cx: &Cx<App>, kit: &Kit, layers: &mut Vec<El>) -> El {
    let content = if s.active.is_none() {
        welcome(s, kit)
    } else {
        stage(s, cx, kit, layers)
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
            Some(t!("view.drop.detail")),
        ));
    }
    viewer
}

fn welcome(s: &App, kit: &Kit) -> El {
    let hint = if s.library.count().total() > 0 {
        t!("view.welcome.choose_or_drop")
    } else {
        t!("view.welcome.drop")
    };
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
        );
    col()
        .key("welcome")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .padding(24.0)
        .center()
        .child(welcome_content(s, kit, hint, actions, examples, true).max_w(640.0))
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

fn stage(s: &App, cx: &Cx<App>, kit: &Kit, layers: &mut Vec<El>) -> El {
    let mut scene = viewport::stage(s.spectator);
    if let Some(image) = s.placeholder() {
        scene = scene.child(load_placeholder(image));
    }
    let rail = if matches!(s.preview, Preview::Ready(_)) {
        stage_rail(s, cx, kit)
    } else {
        None
    };
    let controls = col().child(
        row()
            .key("preview-header")
            .w_full()
            .center_y()
            .gap(4.0)
            .child(caption(stage_caption(s, cx, kit)))
            .child(el().grow(1.0).inert())
            .child(export_controls(s, kit, layers)),
    );
    let controls = controls.children(time_controls(s, kit));
    viewport::preview(
        scene,
        controls,
        rail,
        materials_ui::panel(s, kit).or_else(|| crate::ui::information_ui::panel(s, kit)),
        view_controls(s, kit, layers),
    )
}

pub(crate) fn time_controls(s: &App, kit: &Kit) -> Option<El> {
    if !matches!(s.preview, Preview::Ready(_)) {
        return None;
    }
    preview_time(s, kit, 144.0, s.shader_world())
}

/// The cached thumbnail shown dimmed until the first geometry of a cold load draws.
fn load_placeholder(image: &rune::Image) -> El {
    col()
        .key("load-placeholder")
        .transition(motion::dissolve())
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

fn stage_caption(s: &App, cx: &Cx<App>, kit: &Kit) -> El {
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
                .enter_delay(motion::INDICATOR_DELAY)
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
            let blocks = data.block_count as u64;
            if !s.streaming() {
                let wide = cx
                    .layout_size("preview")
                    .is_some_and(|size| size[0] >= 540.0);
                return crate::ui::information::caption(s, kit, blocks, wide);
            }
            let blocks = t!("view.blocks", count = number(blocks));
            let triangles = t!("view.triangles", count = number(data.triangle_count));
            viewport_overlay(kit)
                .key("preview-metadata")
                .gap(8.0)
                .child(materials_ui::block_count(s, kit, blocks))
                .child(caption_detail(kit, triangles))
        }
        Preview::None => col()
            .key("preparing-caption")
            .enter_delay(motion::INDICATOR_DELAY)
            .child(
                viewport_overlay(kit)
                    .key("preview-metadata")
                    .child(caption_detail(kit, t!("view.loading.preparing").into())),
            ),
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
    let active = s.camera();
    if s.spectator
        && let Some(camera) = active
    {
        return toolbar::flight_controls(kit, camera, shortcut);
    }
    let options = view_options(
        s,
        kit,
        layers,
        s.hidden_liquids(),
        App::toggle_liquid,
        |menu| {
            let region = s
                .active_tab()
                .is_some_and(|tab| tab.source.region().is_some());
            world_options(s, menu, region)
        },
    );
    let textures = row().child(texture_toggle(s, kit)).child(packs_ui::picker(
        s,
        kit,
        PackKind::Texture,
        layers,
    ));
    let shaders = row().child(shader_toggle(s, kit)).child(packs_ui::picker(
        s,
        kit,
        PackKind::Shader,
        layers,
    ));
    toolbar::Toolbar {
        camera: active,
        loaded,
        compact: false,
        grid: (!s.streaming()).then_some(s.grid),
        options,
        textures,
        shaders: Some(toolbar::ShaderControls {
            control: shaders,
            active: s.shader_packs.active.is_some(),
        }),
    }
    .build(s, kit, layers)
}

fn export_controls(s: &App, kit: &Kit, layers: &mut Vec<El>) -> El {
    let loaded = matches!(s.preview, Preview::Ready(_));
    viewport_overlay(kit)
        .key("export-controls")
        .gap(2.0)
        .children(
            s.can_select_dimension()
                .then(|| dimension_menu(s, kit, layers, s.shader_world())),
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

#[cfg(test)]
mod tests {
    use super::*;
    use rune::Key;
    use rune::{Env, KeyEvent, Mods, Runtime, WheelEvent};
    use std::path::PathBuf;

    #[test]
    fn a_leaving_notice_stays_in_place_and_never_blocks_the_page() {
        let section = preferences_ui::PreferencesSection::Controls;
        let mut app = App::new();
        app.page = Page::Preferences;
        app.preferences_section = section;
        app.notice = Some("Could not save the preferences.".into());
        let mut rt = Runtime::new(app, view, (1120.0, 480.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(0.0);
        let (shown, _) = rt.presented("notice").expect("notice");
        let (page, _) = rt.presented(section.key()).expect("controls");

        let above = [shown[0] + shown[2] * 0.5, shown[1] - 80.0];
        assert!(above[0] < page[0] + page[2], "the notice covers the page");
        rt.wheel_event(WheelEvent::new(0.0, -48.0).at(above[0], above[1]));
        rt.frame(0.5);
        let (scrolled, _) = rt.presented(section.key()).expect("controls");
        assert!(scrolled[1] < page[1], "the page scrolls above the notice");

        rt.update(|s, tx| {
            s.dismiss_notice();
            tx.animated();
        });
        rt.frame(1.0 / 60.0);
        let (leaving, opacity) = rt.presented("notice").expect("the notice fades out");
        assert_eq!(leaving, shown);
        assert!(opacity < 1.0);
    }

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

    #[test]
    fn welcome_keeps_the_toolbar_inside_the_card_with_or_without_the_sidebar() {
        let mut rt = Runtime::new(App::new(), view, (680.0, 480.0), Env::new(true, 1.0));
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
        let mut rt = Runtime::new(App::new(), view, (1120.0, 740.0), Env::new(true, 1.0));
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
