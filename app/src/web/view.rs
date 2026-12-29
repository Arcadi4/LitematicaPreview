//! Browser shell for the shared Rune schematic viewport.

use rune::{Cx, El, TextStyle, Tx, col, el, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, Menu, MenuItem,
    Placement, Spinner, Toast, ToastRegion,
};

use crate::app::App;
use crate::formats;
use crate::i18n::Language;
use crate::icons::Icon;
use crate::layer_rail::RAIL_INSET;
use crate::materials::number;
use crate::materials_ui;
use crate::preferences::{Action, Theme};
use crate::resources::Demo;
use crate::section;
use crate::viewer_ui::{drop_overlay, liquid_items, stage_rail, toast_entry};
use crate::viewport::{self, CAPTION_INSET, control_divider, viewport_overlay};
use crate::web::io;

pub(crate) const WELCOME_EMBLEM: &str = "welcome-emblem";

pub(crate) fn view(s: &App, cx: &mut Cx<App>) -> El {
    s.reduced_motion.set(cx.is_reduced_motion());
    let kit = Kit::neutral(s.preferences.theme.is_dark(cx.system_dark()));
    let width = cx.window_width();
    let mut layers = vec![toasts(s, &kit, width)];
    let content = if s.info.is_some() {
        stage(s, cx, &kit, &mut layers)
    } else {
        welcome(s, &kit, cx.window_height())
    };
    let mut viewer = col()
        .key("viewer")
        .w_full()
        .h_full()
        .fill(kit.c.bg_base)
        .on_key_up(App::key_up)
        .child(content);
    if s.info.is_none() {
        viewer = viewer.child(language_menu(s, &kit, &mut layers).pin(
            None,
            Some(12.0),
            Some(12.0),
            None,
        ));
    }
    if s.dropping {
        layers.push(drop_overlay(&kit, t!("web.drop"), None));
    }
    rune_kit::root(io::drop_target(viewer), layers)
}

fn pick(pack_only: bool) -> impl Fn(&mut App) {
    move |s| {
        if let Err(error) = io::pick(pack_only) {
            s.show_error(error, false);
        }
    }
}

fn language_menu(s: &App, kit: &Kit, layers: &mut Vec<El>) -> El {
    let label = t!("preferences.appearance.language");
    let trigger = IconButton::new(Icon::Globe.glyph())
        .variant(IconButtonVariant::GhostMuted)
        .control_size(if s.info.is_some() {
            ControlSize::Small
        } else {
            ControlSize::Large
        })
        .label(label)
        .help(label)
        .expanded(s.language_menu.is_open())
        .build(kit);
    let mut menu = Menu::new("language")
        .label(label)
        .placement(Placement::BottomEnd)
        .trigger(trigger)
        .open_state(&s.language_menu, |s: &mut App| &mut s.language_menu);
    if s.language_menu.is_open() {
        for (key, label, language) in [
            (
                "system",
                t!("preferences.appearance.system"),
                Language::System,
            ),
            (
                "en",
                t!("preferences.appearance.english"),
                Language::English,
            ),
            (
                "zh-Hans",
                t!("preferences.appearance.simplified_chinese"),
                Language::SimplifiedChinese,
            ),
        ] {
            menu = menu.item(
                MenuItem::new(label)
                    .key(key)
                    .radio(s.preferences.language == language)
                    .on_select(move |s: &mut App| s.set_language(language)),
            );
        }
    }
    menu.build(kit, layers)
}

fn clear_pack(s: &mut App) {
    io::cancel_pack();
    s.clear_pack();
}

fn welcome(s: &App, kit: &Kit, height: f32) -> El {
    let mut demos = col()
        .key("demos")
        .w_full()
        .max_w(360.0)
        .gap(2.0)
        .padding(6.0)
        .radius(kit.radius.lg)
        .border(1.0, kit.c.border_base);
    for demo in Demo::ALL {
        let info = demo.info();
        let label = demo.label();
        demos = demos.child(
            row()
                .w_full()
                .center_y()
                .gap(4.0)
                .child(
                    Button::new(label)
                        .variant(ButtonVariant::Ghost)
                        .icon(Icon::Cube.glyph())
                        .on_press(move |s: &mut App| s.open_demo(demo))
                        .build(kit)
                        .key(format!("demo-{}", info.name)),
                )
                .child(el().grow(1.0).inert())
                .child(
                    text(info.author)
                        .font(kit.ty.small)
                        .color(kit.c.text_muted)
                        .min_w(0.0)
                        .shrink()
                        .truncate(),
                )
                .child(
                    IconButton::new(Icon::Open.glyph())
                        .variant(IconButtonVariant::GhostMuted)
                        .control_size(ControlSize::Small)
                        .label(t!("web.examples.credits", name = label))
                        .help(info.url)
                        .on_press(move |s: &mut App, tx: &mut Tx| {
                            if let Err(error) = tx.open_url(info.url) {
                                s.show_error(error.to_string(), false);
                            }
                        })
                        .build(kit)
                        .key(format!("demo-credit-{}", info.name)),
                ),
        );
    }
    // Extend into the padding and gap without moving the heading or taking presses.
    let emblem = rune::effect(viewport::SCENE_EFFECT)
        .key(WELCOME_EMBLEM)
        .absolute(-16.0, -16.0)
        .size(88.0, 88.0)
        .a11y_hidden();
    let emblem = if s.reduced_motion.get() {
        emblem.inert()
    } else {
        // The compositor reads Rune's pointer directly, including when it leaves the slot.
        emblem
            .on_pointer_move_any(|_, tx| tx.live_only())
            .on_hover_change_any(|_, tx| tx.live_only())
            .wheel_passes_below()
    };
    let content = col()
        .w_full()
        .max_w(560.0)
        .items_center()
        .gap(16.0)
        .padding(16.0)
        .child(el().size(56.0, 56.0).child(emblem))
        .child(
            col()
                .items_center()
                .gap(6.0)
                .child(
                    text("Litematica Preview")
                        .role("heading")
                        .level(1)
                        .font(TextStyle {
                            size: 22.0,
                            weight: 600.0,
                            line_height: 28.0,
                            ..kit.ty.ui_medium
                        })
                        .color(kit.c.text_base),
                )
                .child(
                    text(t!("web.welcome.drop"))
                        .font(kit.ty.ui)
                        .color(kit.c.text_muted)
                        .wrap(),
                ),
        )
        .child(
            Button::new(t!("web.open"))
                .icon(Icon::OpenFiles.glyph())
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Large)
                .on_press(pick(false))
                .build(kit)
                .key("open-file"),
        )
        .child(
            text(formats::EXTENSIONS.join("   "))
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .wrap(),
        )
        .children(s.pack_name().map(|name| {
            row()
                .center_y()
                .gap(6.0)
                .child(
                    text(name)
                        .font(kit.ty.small)
                        .color(kit.c.text_base)
                        .truncate()
                        .shrink(),
                )
                .child(
                    Button::new(t!("web.welcome.remove_pack"))
                        .control_size(ControlSize::Small)
                        .on_press(clear_pack)
                        .build(kit)
                        .key("remove-pack"),
                )
        }))
        .child(
            text(t!("web.examples.title"))
                .role("heading")
                .level(2)
                .mt(8.0)
                .font(kit.ty.small_medium)
                .color(kit.c.text_muted),
        )
        .child(demos)
        .child(
            text(t!("web.welcome.privacy"))
                .font(kit.ty.small)
                .color(kit.c.text_faint),
        );
    // Center when there is room; keep the first action reachable on short screens.
    let page = col().key("welcome").w_full().h_full().items_center();
    if height >= 560.0 {
        page.center().child(content)
    } else {
        kit.scroll_bar(
            page.scroll(rune::ScrollSpec {
                stick_bottom: false,
            })
            .child(content),
        )
    }
}

fn show_rail(s: &App, width: f32) -> bool {
    let side_by_side =
        2.0 * CAPTION_INSET + materials_ui::PANEL_WIDTH + section::RAIL_WIDTH + RAIL_INSET;
    !s.spectator && (!s.materials.open || width >= side_by_side)
}

fn stage(s: &App, cx: &Cx<App>, kit: &Kit, layers: &mut Vec<El>) -> El {
    let shortcut = |action: Action| s.preferences.binding(action).label();
    let scene = viewport::stage(s.spectator);
    if s.spectator {
        let footer = viewport::flight_controls(kit, &s.camera, shortcut, cx.pointer_locked());
        return viewport::preview(scene, col(), None, None, footer);
    }
    let camera = viewport::camera_controls(kit, false, shortcut)
        .child(control_divider(kit))
        .child(viewport::camera_menu(
            s,
            kit,
            layers,
            Some(&s.camera),
            true,
            false,
        ))
        .child(viewport::spectator_button(
            kit,
            true,
            shortcut(Action::ToggleSpectator),
        ));
    let appearance = viewport_overlay(kit)
        .key("appearance-controls")
        .role("group")
        .label(t!("view.appearance"))
        .gap(2.0)
        .child(viewport::grid_toggle(kit, s.camera.grid_visible()))
        .child(options(s, kit, layers));
    let width = cx.window_width();
    let rail = if show_rail(s, width) {
        stage_rail(s, cx, kit)
    } else {
        None
    };
    let footer = viewport::footer()
        .child(camera)
        .child(el().grow(1.0).inert())
        .child(appearance);
    viewport::preview(
        scene,
        col().child(header(s, kit, width, layers)),
        rail,
        materials_ui::panel(s, kit),
        footer,
    )
}

fn header(s: &App, kit: &Kit, width: f32, layers: &mut Vec<El>) -> El {
    let trigger = IconButton::new(Icon::BoxMultiple.glyph())
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .label(t!("web.examples.title"))
        .help(t!("web.examples.open"))
        .expanded(s.demo_menu.is_open())
        .build(kit);
    let mut demos = Menu::new("examples")
        .label(t!("web.examples.title"))
        .placement(Placement::BottomStart)
        .trigger(trigger)
        .open_state(&s.demo_menu, |s: &mut App| &mut s.demo_menu);
    if s.demo_menu.is_open() {
        for demo in Demo::ALL {
            let info = demo.info();
            demos = demos.item(
                MenuItem::new(demo.label())
                    .key(info.name)
                    .description(info.author)
                    .on_select(move |s: &mut App| s.open_demo(demo)),
            );
        }
    }
    let files = viewport_overlay(kit)
        .key("files")
        .gap(2.0)
        .child(
            IconButton::new(Icon::Home.glyph())
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label(t!("web.home"))
                .help(t!("web.home_help"))
                .on_press(App::home)
                .build(kit)
                .key("home"),
        )
        .child(
            IconButton::new(Icon::OpenFiles.glyph())
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label(t!("web.open"))
                .help(t!("web.open_help"))
                .on_press(pick(false))
                .build(kit)
                .key("open-file"),
        )
        .child(demos.build(kit, layers));
    let mut caption = viewport_overlay(kit)
        .key("preview-metadata")
        .gap(8.0)
        .shrink()
        .min_w(0.0)
        .child(
            text(s.name().unwrap_or_default())
                .font(kit.ty.small_medium)
                .color(kit.c.text_base)
                .min_w(0.0)
                .shrink()
                .truncate(),
        );
    if let Some(info) = &s.info {
        let blocks = t!("view.blocks", count = number(info.block_count as u64));
        caption = caption.child(materials_ui::block_count(s, kit, blocks));
        if width >= 620.0 {
            caption = caption.child(
                text(t!("view.triangles", count = number(info.triangle_count)))
                    .font(kit.ty.small)
                    .color(kit.c.text_muted)
                    .inert(),
            );
        }
    }
    let export = viewport_overlay(kit)
        .key("export-controls")
        .gap(2.0)
        .child(language_menu(s, kit, layers))
        .child(
            IconButton::new(Icon::Save.glyph())
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label(t!("web.save_png"))
                .help(t!("web.save_png_help"))
                .disabled(s.capturing || s.loading)
                .on_press(App::capture)
                .build(kit)
                .key("save-image"),
        );
    row()
        .key("preview-header")
        .w_full()
        .center_y()
        .gap(6.0)
        .child(files)
        .child(caption)
        .child(el().grow(1.0).inert())
        .child(export)
}

fn options(s: &App, kit: &Kit, layers: &mut Vec<El>) -> El {
    let hidden = s.camera.hidden_liquids();
    let pack_name = s.pack_name();
    let trigger = IconButton::new(Icon::Eye.glyph())
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .label(t!("view.options.title"))
        .help(t!("web.options.choose"))
        .expanded(s.options_menu.is_open())
        .pressed(hidden.any() || pack_name.is_some())
        .build(kit);
    let mut menu = Menu::new("view-options")
        .label(t!("view.options.title"))
        .placement(Placement::TopEnd)
        .trigger(trigger)
        .open_state(&s.options_menu, |s: &mut App| &mut s.options_menu);
    if s.options_menu.is_open() {
        menu = menu.item(
            MenuItem::new(t!("web.options.open_pack"))
                .key("import-pack")
                .icon(Icon::OpenFiles.glyph())
                .on_select(pick(true)),
        );
        if let Some(name) = pack_name {
            menu = menu.item(
                MenuItem::new(t!("web.options.remove_pack"))
                    .key("remove-pack")
                    .description(name)
                    .on_select(clear_pack),
            );
        }
        menu = liquid_items(menu.separator(), hidden, |s, liquid| {
            let mut hidden = s.camera.hidden_liquids();
            hidden.toggle(liquid);
            s.camera.set_hidden_liquids(hidden);
        });
        menu = menu
            .separator()
            .group_label(t!("preferences.appearance.theme"));
        for (key, label, theme) in [
            ("System", t!("preferences.appearance.system"), Theme::System),
            ("Light", t!("preferences.appearance.light"), Theme::Light),
            ("Dark", t!("preferences.appearance.dark"), Theme::Dark),
        ] {
            menu = menu.item(
                MenuItem::new(label)
                    .key(key)
                    .radio(s.preferences.theme == theme)
                    .on_select(move |s: &mut App| {
                        s.preferences.set_theme(theme);
                        s.save_preferences();
                    }),
            );
        }
    }
    menu.build(kit, layers)
}

fn toasts(s: &App, kit: &Kit, width: f32) -> El {
    let right = if show_rail(s, width) && s.rail().is_some() {
        RAIL_INSET + section::RAIL_WIDTH + 8.0
    } else {
        16.0
    };
    let width = (width - right - 16.0).min(320.0);
    let bottom = if s.info.is_some() { 56.0 } else { 16.0 };
    let mut region = ToastRegion::new().pin(None, None, Some(right), Some(bottom));
    let entry = |toast: Toast| toast_entry(toast.build(kit));
    let alert = |key: &str, message: &str| {
        Toast::new(key, message)
            .role("alert")
            .width(width)
            .wrap_title(true)
    };
    let spinner = || Spinner::new().size(16.0).color(kit.c.icon_muted).build(kit);
    if let Some((received, total)) = s.download {
        let mut toast = Toast::new("pack-download", t!("web.download.title"))
            .width(width)
            .wrap_title(true)
            .lead(spinner());
        let mib = |bytes: u64| bytes as f64 / 1_048_576.0;
        toast = match total.filter(|&size| size > 0 && size >= received) {
            Some(size) => toast
                .description(t!(
                    "web.download.progress",
                    received = format_args!("{:.1}", mib(received)),
                    total = format_args!("{:.1}", mib(size))
                ))
                .progress(received as f32 / size as f32),
            None if received > 0 => toast.description(t!(
                "web.download.received",
                received = format_args!("{:.1}", mib(received))
            )),
            None => toast,
        };
        region = region.toast(entry(toast));
    } else if let Some(message) = &s.download_error {
        region = region.toast(entry(
            alert("pack-download-error", message)
                .on_close(App::dismiss_download_error)
                .action(kit, t!("view.loading.retry"), true, |s: &mut App, _| {
                    s.retry_download()
                }),
        ));
    }
    if s.loading || s.capturing {
        let status = if s.capturing {
            t!("web.preparing_png")
        } else if s.applying_textures() {
            t!("web.applying_textures")
        } else {
            t!("web.building_preview")
        };
        region = region.toast(entry(
            Toast::new("busy", status).width(width).lead(spinner()),
        ));
    }
    if let Some(message) = &s.notice {
        let mut toast = alert("notice", message).on_close(App::dismiss);
        if s.can_retry {
            toast = toast.action(kit, t!("view.loading.retry"), true, |s: &mut App, _| {
                s.retry()
            });
        }
        region = region.toast(entry(toast));
    }
    region.build(kit).instant_changes()
}
