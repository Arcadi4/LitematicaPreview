//! Browser shell for the shared Rune schematic viewport.

use litematica_preview_core::Liquid;
use rune::{Cx, El, TextStyle, Tx, col, el, icon, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, Menu, MenuItem,
    Placement, RangeHandle, RangeSlider, Spinner, Toast, ToastRegion,
};

use crate::app::App;
use crate::formats;
use crate::icons::Icon;
use crate::preferences::{Action, Theme};
use crate::resources::Demo;
use crate::section::{Bounds, Edge};
use crate::viewport::{self, CAPTION_INSET, control_divider, viewport_overlay};
use crate::web::io;

pub(crate) fn view(s: &App, cx: &mut Cx<App>) -> El {
    s.reduced_motion.set(cx.is_reduced_motion());
    let kit = Kit::neutral(s.preferences.theme.is_dark(cx.system_dark()));
    let width = cx.window_width();
    let mut layers = vec![toasts(s, &kit, width)];
    let content = if s.info.is_some() {
        stage(s, &kit, width, &mut layers)
    } else {
        welcome(s, &kit, cx.window_height())
    };
    let viewer = col()
        .key("viewer")
        .w_full()
        .h_full()
        .fill(kit.c.bg_base)
        .on_key_up(App::key_up)
        .child(content);
    if s.dropping {
        layers.push(
            col()
                .key("drop-overlay")
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .inert()
                .center()
                .gap(10.0)
                .fill(kit.alpha(kit.c.bg_base, 0.94))
                .child(icon(Icon::OpenFiles.glyph(), 28.0).color(kit.c.icon_muted))
                .child(
                    text("Drop a schematic or .zip texture pack")
                        .font(kit.ty.body_medium)
                        .color(kit.c.text_base),
                ),
        );
    }
    rune_kit::root(viewer, layers)
}

fn pick(s: &mut App) {
    if let Err(error) = io::pick() {
        s.notice = Some(error);
    }
}

fn open_demo(s: &mut App, demo: Demo) {
    io::cancel_open();
    let info = demo.info();
    s.open_file(format!("{}.litematic", info.name), info.bytes.to_vec());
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
        demos = demos.child(
            row()
                .w_full()
                .center_y()
                .gap(4.0)
                .child(
                    Button::new(info.name)
                        .variant(ButtonVariant::Ghost)
                        .icon(Icon::Cube.glyph())
                        .on_press(move |s: &mut App| open_demo(s, demo))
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
                        .label(format!("Open credits for {}", info.name))
                        .help(info.url)
                        .on_press(move |s: &mut App, tx: &mut Tx| {
                            if let Err(error) = tx.open_url(info.url) {
                                s.notice = Some(error.to_string());
                            }
                        })
                        .build(kit)
                        .key(format!("demo-credit-{}", info.name)),
                ),
        );
    }
    let content = col()
        .w_full()
        .max_w(560.0)
        .items_center()
        .gap(16.0)
        .padding(16.0)
        .children(
            s.logo
                .as_ref()
                .map(|logo| el().size(56.0, 56.0).pixels(logo.pixels()).a11y_hidden()),
        )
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
                    text("Drop a schematic or .zip texture pack here")
                        .font(kit.ty.ui)
                        .color(kit.c.text_muted)
                        .wrap(),
                ),
        )
        .child(
            Button::new("Open File…")
                .icon(Icon::OpenFiles.glyph())
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Large)
                .on_press(pick)
                .build(kit)
                .key("open-file"),
        )
        .child(
            text(formats::EXTENSIONS.join("   "))
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .wrap(),
        )
        .children(s.pack_name.as_ref().map(|name| {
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
                    Button::new("Remove pack")
                        .control_size(ControlSize::Small)
                        .on_press(clear_pack)
                        .build(kit)
                        .key("remove-pack"),
                )
        }))
        .child(
            text("Example schematics")
                .role("heading")
                .level(2)
                .mt(8.0)
                .font(kit.ty.small_medium)
                .color(kit.c.text_muted),
        )
        .child(demos)
        .child(
            text("Files stay on this device.")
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

fn stage(s: &App, kit: &Kit, width: f32, layers: &mut Vec<El>) -> El {
    let shortcut = |action: Action| s.preferences.binding(action).label();
    let preview = viewport::stage();
    if s.spectator {
        return preview.child(viewport::flight_controls(kit, &s.camera, shortcut));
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
        .gap(2.0)
        .child(viewport::grid_toggle(kit, s.camera.grid_visible()))
        .child(options(s, kit, layers));
    preview
        .child(header(s, kit, width, layers))
        .children(
            s.bounds()
                .filter(|bounds| bounds.min < bounds.max)
                .map(|bounds| section(s, kit, width, bounds)),
        )
        .child(
            viewport::footer()
                .child(camera)
                .child(el().grow(1.0).inert())
                .child(appearance),
        )
}

fn header(s: &App, kit: &Kit, width: f32, layers: &mut Vec<El>) -> El {
    let trigger = IconButton::new(Icon::BoxMultiple.glyph())
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .label("Example schematics")
        .help("Open an example schematic")
        .expanded(s.demo_menu.is_open())
        .build(kit);
    let mut demos = Menu::new("examples")
        .label("Example schematics")
        .placement(Placement::BottomStart)
        .trigger(trigger)
        .open_state(&s.demo_menu, |s: &mut App| &mut s.demo_menu);
    if s.demo_menu.is_open() {
        for demo in Demo::ALL {
            let info = demo.info();
            demos = demos.item(
                MenuItem::new(info.name)
                    .key(info.name)
                    .description(info.author)
                    .on_select(move |s: &mut App| open_demo(s, demo)),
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
                .label("Home")
                .help("Close the schematic and return home")
                .on_press(App::home)
                .build(kit)
                .key("home"),
        )
        .child(
            IconButton::new(Icon::OpenFiles.glyph())
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label("Open File…")
                .help("Open a schematic or .zip texture pack")
                .on_press(pick)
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
            text(s.name.as_deref().unwrap_or_default())
                .font(kit.ty.small_medium)
                .color(kit.c.text_base)
                .min_w(0.0)
                .shrink()
                .truncate(),
        );
    if width >= 620.0
        && let Some(info) = &s.info
    {
        caption = caption.child(
            text(format!(
                "{} blocks  ·  {} triangles",
                info.block_count, info.triangle_count
            ))
            .font(kit.ty.small)
            .color(kit.c.text_muted),
        );
    }
    let export = viewport_overlay(kit).key("export-controls").child(
        IconButton::new(Icon::Save.glyph())
            .variant(IconButtonVariant::GhostMuted)
            .control_size(ControlSize::Small)
            .label("Save PNG")
            .help("Download the preview as a PNG image")
            .disabled(s.capturing || s.loading)
            .on_press(App::capture)
            .build(kit)
            .key("save-image"),
    );
    row()
        .key("preview-header")
        .pin(
            Some(CAPTION_INSET),
            Some(CAPTION_INSET),
            Some(CAPTION_INSET),
            None,
        )
        .center_y()
        .gap(6.0)
        .child(files)
        .child(caption)
        .child(el().grow(1.0).inert())
        .child(export)
}

fn options(s: &App, kit: &Kit, layers: &mut Vec<El>) -> El {
    let hidden = s.camera.hidden_liquids();
    let trigger = IconButton::new(Icon::Eye.glyph())
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .label("View options")
        .help("Choose textures, liquids and theme")
        .expanded(s.options_menu.is_open())
        .pressed(hidden.any() || s.pack_name.is_some())
        .build(kit);
    let mut menu = Menu::new("view-options")
        .label("View options")
        .placement(Placement::TopEnd)
        .trigger(trigger)
        .open_state(&s.options_menu, |s: &mut App| &mut s.options_menu);
    if s.options_menu.is_open() {
        menu = menu.item(
            MenuItem::new("Open texture pack…")
                .key("import-pack")
                .icon(Icon::OpenFiles.glyph())
                .on_select(pick),
        );
        if let Some(name) = &s.pack_name {
            menu = menu.item(
                MenuItem::new("Remove texture pack")
                    .key("remove-pack")
                    .description(name)
                    .on_select(clear_pack),
            );
        }
        menu = menu.separator();
        for (label, liquid) in [("Hide Water", Liquid::Water), ("Hide Lava", Liquid::Lava)] {
            menu = menu.item(
                MenuItem::new(label)
                    .key(label)
                    .checked(hidden.hides(liquid))
                    .close_on_select(false)
                    .on_select(move |s: &mut App| {
                        let mut hidden = s.camera.hidden_liquids();
                        hidden.toggle(liquid);
                        s.camera.set_hidden_liquids(hidden);
                    }),
            );
        }
        menu = menu.separator().group_label("Theme");
        for (label, theme) in [
            ("System", Theme::System),
            ("Light", Theme::Light),
            ("Dark", Theme::Dark),
        ] {
            menu = menu.item(
                MenuItem::new(label)
                    .key(label)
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

fn section(s: &App, kit: &Kit, width: f32, bounds: Bounds) -> El {
    let range = s.section().unwrap_or_else(|| bounds.all());
    let slider = RangeSlider::new("section", range.low as f32, range.high as f32)
        .label("Visible layers")
        .low_label("Bottom layer")
        .high_label("Top layer")
        .range(bounds.min as f32..=bounds.max as f32)
        .step(1.0)
        .width((width - 184.0).clamp(70.0, 180.0))
        .control_size(ControlSize::Small)
        .on_change(move |s: &mut App, handle, value, _| {
            let edge = match handle {
                RangeHandle::Low => Edge::Low,
                RangeHandle::High => Edge::High,
            };
            s.set_section(bounds.section(range.with_edge(edge, value as i32, bounds)));
        })
        .build(kit);
    viewport_overlay(kit)
        .key("layers")
        .pin(Some(CAPTION_INSET), None, None, Some(50.0))
        .gap(8.0)
        .child(
            text(format!("Layers {}–{}", range.low, range.high))
                .font(kit.ty.small)
                .color(kit.c.text_base),
        )
        .child(slider)
        .child(
            IconButton::new(Icon::Refresh.glyph())
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label("Show all layers")
                .help("Show all layers")
                .disabled(s.section().is_none())
                .on_press(|s: &mut App| s.set_section(None))
                .build(kit)
                .key("reset-section"),
        )
}

fn toasts(s: &App, kit: &Kit, width: f32) -> El {
    let width = (width - 32.0).min(320.0);
    let bottom = if s.info.is_some() { 96.0 } else { 16.0 };
    let mut region = ToastRegion::new().pin(None, None, Some(16.0), Some(bottom));
    let spinner = || Spinner::new().size(16.0).color(kit.c.icon_muted).build(kit);
    if let Some((received, total)) = s.download {
        let mut toast = Toast::new("pack-download", "Downloading Minecraft textures")
            .width(width)
            .wrap_title(true)
            .lead(spinner());
        let mib = |bytes: u64| bytes as f64 / 1_048_576.0;
        toast = match total.filter(|&size| size > 0 && size >= received) {
            Some(size) => toast
                .description(format!("{:.1} of {:.1} MiB", mib(received), mib(size)))
                .progress(received as f32 / size as f32),
            None if received > 0 => toast.description(format!("{:.1} MiB received", mib(received))),
            None => toast,
        };
        region = region.toast(toast.build(kit));
    }
    if s.loading || s.capturing {
        let status = if s.capturing {
            "Preparing PNG…"
        } else {
            "Building preview…"
        };
        region = region.toast(
            Toast::new("busy", status)
                .width(width)
                .lead(spinner())
                .build(kit),
        );
    }
    if let Some(message) = &s.notice {
        let mut toast = Toast::new("notice", message.as_str())
            .role("alert")
            .width(width)
            .wrap_title(true)
            .on_close(App::dismiss);
        if s.can_retry {
            toast = toast.action(kit, "Retry", true, |s: &mut App, _| s.retry());
        }
        region = region.toast(toast.build(kit));
    }
    region.build(kit).instant_changes()
}
