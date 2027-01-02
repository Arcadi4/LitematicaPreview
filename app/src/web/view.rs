//! Browser shell for the shared Rune schematic viewport.

use rune::{Cx, El, Tx, col, el, icon, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, Dialog, IconButton, IconButtonVariant, Kit, Menu, MenuItem,
    Placement, Spinner, Toast, ToastRegion,
};

use crate::app::{App, Notice, export, pack_controls};
use crate::i18n::{self, Language};
use crate::icons::Icon;
use crate::information_ui;
use crate::layer_rail::RAIL_INSET;
use crate::materials_ui;
use crate::modrinth::{Loader, Project};
use crate::preferences::{Action, Theme};
use crate::resources::Demo;
use crate::section;
use crate::viewer_ui::recommendations::{self, Entry};
use crate::viewer_ui::shader::label;
use crate::viewer_ui::{
    caption, drop_overlay, page_transition, stage_rail, toast_entry, toast_right, view_options,
    welcome_content,
};
use crate::viewport::{self, CAPTION_INSET, toolbar, viewport_overlay};
use crate::web::shaders::Compiled;
use crate::web::{io, settings};

pub(crate) fn view(s: &App, cx: &mut Cx<App>) -> El {
    s.reduced_motion.set(cx.is_reduced_motion());
    let mut kit = Kit::neutral(s.preferences.theme.is_dark(cx.system_dark()));
    if cx.touch_controls() {
        kit = kit.with_touch_controls(true);
    }
    let mut layers = vec![toasts(s, cx, &kit)];
    let content = if s.info.is_some() {
        stage(s, cx, &kit, &mut layers).transition(rune::Transition::none())
    } else {
        welcome(s, &kit, cx, &mut layers).transition(page_transition())
    };
    let mut viewer = col()
        .key("viewer")
        .w_full()
        .h_full()
        .fill(kit.c.bg_base)
        .on_key_up(App::key_up)
        .child(content);
    if !s.presented {
        viewer = viewer.on_mount_any(|tx| {
            tx.after_presented(|s: &mut App, _, tx| {
                s.presented = true;
                tx.animated();
            });
        });
    }
    if s.info.is_none() {
        viewer =
            viewer.child(appearance(s, &kit, &mut layers).pin(None, Some(12.0), Some(12.0), None));
    }
    settings::dialog(s, &kit, cx, &mut layers);
    pack_controls::dialogs(s, &kit, cx, &mut layers);
    if let Some(loader) = s.recommendations.open {
        recommended(s, &kit, cx, loader, &mut layers);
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

fn pick_folder(s: &mut App) {
    if let Err(error) = io::pick_folder() {
        s.show_error(error, false);
    }
}

fn appearance(s: &App, kit: &Kit, layers: &mut Vec<El>) -> El {
    let title = t!("preferences.appearance.theme");
    let trigger = IconButton::new(Icon::Color.glyph())
        .variant(IconButtonVariant::GhostMuted)
        .control_size(if s.info.is_some() {
            ControlSize::Small
        } else {
            ControlSize::Large
        })
        .label(title)
        .help(title)
        .expanded(s.theme_menu.is_open())
        .build(kit);
    let mut theme = Menu::new("theme")
        .label(title)
        .placement(Placement::BottomEnd)
        .trigger(trigger)
        .open_state(&s.theme_menu, |s: &mut App| &mut s.theme_menu);
    if s.theme_menu.is_open() {
        theme = theme_items(s, theme);
    }
    row()
        .center_y()
        .gap(2.0)
        .child(language_menu(s, kit, layers))
        .child(theme.build(kit, layers))
        .child(settings::trigger(s, kit, layers))
}

fn collection(s: &App, kit: &Kit, layers: &mut Vec<El>) -> Option<El> {
    let (current, count) = s.position()?;
    let title = t!("web.collection");
    let trigger = Button::new(format!("{} / {count}", current + 1))
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .expanded(s.collection_menu.is_open())
        .trailing(icon(kit.glyph.chevron_down, 12.0).color(kit.c.icon_muted))
        .help(title)
        .build(kit)
        .label(title);
    let mut menu = Menu::new("collection")
        .label(title)
        .placement(Placement::BottomStart)
        .max_width(320.0)
        .trigger(trigger)
        .open_state(&s.collection_menu, |s: &mut App| &mut s.collection_menu);
    if s.collection_menu.is_open() {
        const PAGE: usize = 64;
        let page = s.navigation.page.unwrap_or(current / PAGE);
        let start = page * PAGE;
        let end = (start + PAGE).min(count);
        let jump = |page: usize, glyph| {
            MenuItem::new(format!(
                "{} – {}",
                1 + page * PAGE,
                ((page + 1) * PAGE).min(count)
            ))
            .key(format!("page-{page}"))
            .icon(glyph)
            .close_on_select(false)
            .on_select(move |s: &mut App| s.navigation.page = Some(page))
        };
        if page > 0 {
            menu = menu.item(jump(page - 1, Icon::Back.glyph()));
        }
        if end < count {
            menu = menu.item(jump(page + 1, Icon::Forward.glyph()));
        }
        for index in start..end {
            let (name, path) = s.row_label(index);
            let mut item = MenuItem::new(name)
                .key(format!("entry-{index}"))
                .radio(current == index)
                .on_select(move |s: &mut App| s.select_row(index));
            if !path.is_empty() {
                item = item.description(path);
            }
            menu = menu.item(item);
        }
    }
    let arrow = |glyph, action: Action, delta| {
        IconButton::new(glyph)
            .variant(IconButtonVariant::GhostMuted)
            .control_size(ControlSize::Small)
            .label(action.title())
            .help(action.title())
            .on_press(move |s: &mut App| {
                s.step_file(delta);
            })
            .build(kit)
            .key(format!("step-{delta}"))
    };
    Some(
        viewport_overlay(kit)
            .key("navigation")
            .child(arrow(Icon::Back.glyph(), Action::PreviousFile, -1))
            .child(menu.build(kit, layers))
            .child(arrow(Icon::Forward.glyph(), Action::NextFile, 1)),
    )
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

fn welcome(s: &App, kit: &Kit, cx: &Cx<App>, layers: &mut Vec<El>) -> El {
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
    let actions = row()
        .max_w_full()
        .flex_wrap()
        .gap(8.0)
        .center()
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
            Button::new(t!("view.welcome.open_folder"))
                .icon(Icon::OpenFolder.glyph())
                .control_size(ControlSize::Large)
                .on_press(pick_folder)
                .build(kit)
                .key("open-folder"),
        )
        .child(texture_menu(s, kit, layers, false))
        .child(shader_menu(s, kit, layers, false).control);
    let examples = col()
        .w_full()
        .items_center()
        .gap(12.0)
        .children(collection(s, kit, layers))
        .children(s.pack_name().map(|name| {
            row()
                .center_y()
                .max_w(280.0)
                .gap(6.0)
                .child(
                    text(name)
                        .font(kit.ty.small)
                        .color(kit.c.text_base)
                        .min_w(0.0)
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
                .font(kit.ty.small_medium)
                .color(kit.c.text_muted),
        )
        .child(demos)
        .child(
            text(t!("web.welcome.privacy"))
                .font(kit.ty.small)
                .color(kit.c.text_faint),
        );
    let ready = s.presented || s.reduced_motion.get();
    let height = cx.window_height();
    // Let the last example scroll clear of notifications without recentering on progress.
    let clearance = match (
        cx.layout_with("welcome-content", |r| r[1] + r[3]),
        cx.layout_with("demos", |r| r[1] + r[3]),
        cx.layout_with("toast-region", |r| r[1]),
    ) {
        (Some(end), Some(bottom), Some(toast)) => (height - toast + 16.0 - (end - bottom)).max(0.0),
        _ => 0.0,
    };
    let content = welcome_content(s, kit, t!("web.welcome.drop"), actions, examples, ready)
        .key("welcome-content")
        .max_w(560.0)
        .min_h(height)
        .padding(16.0)
        .pt(64.0)
        .pb(64.0)
        .center();
    kit.scroll_bar(
        col()
            .key("welcome")
            .w_full()
            .h_full()
            .items_center()
            .scroll(rune::ScrollSpec {
                stick_bottom: false,
            })
            .child(content)
            .children((clearance > 0.0).then(|| el().h(clearance).inert())),
    )
}

fn show_rail(s: &App, width: f32) -> bool {
    let side_by_side =
        2.0 * CAPTION_INSET + materials_ui::PANEL_WIDTH + section::RAIL_WIDTH + RAIL_INSET;
    !s.spectator && (!(s.materials.open || s.information.open) || width >= side_by_side)
}

fn stage(s: &App, cx: &Cx<App>, kit: &Kit, layers: &mut Vec<El>) -> El {
    let shortcut = |action: Action| s.preferences.binding(action).label();
    let scene = viewport::stage(s.spectator).mount_whole();
    if s.spectator {
        let footer = toolbar::flight_controls(kit, &s.camera, shortcut, cx.pointer_locked());
        return viewport::preview(scene, col(), None, None, footer);
    }
    let width = cx.window_width();
    let narrow = width < 400.0;
    let options = view_options(
        s,
        kit,
        layers,
        s.camera.hidden_liquids(),
        |s, liquid| {
            let mut hidden = s.camera.hidden_liquids();
            hidden.toggle(liquid);
            s.camera.set_hidden_liquids(hidden);
        },
        |mut menu| {
            if narrow {
                menu = menu.item(
                    MenuItem::new(t!("view.grid.title"))
                        .key("toggle-grid")
                        .checked(s.grid)
                        .close_on_select(false)
                        .on_select(App::toggle_grid),
                );
            }
            if s.navigation.grouped() {
                menu = menu.item(
                    MenuItem::new(t!("view.options.save_previews"))
                        .key("save-previews")
                        .checked(s.preferences.world.enabled)
                        .on_select(|s: &mut App| {
                            let mut prefs = s.preferences.clone();
                            prefs.world.enabled = !prefs.world.enabled;
                            s.apply_preferences(prefs);
                        }),
                );
            }
            menu
        },
    );
    let rail = if show_rail(s, width) {
        stage_rail(s, cx, kit)
    } else {
        None
    };
    let footer = toolbar::Toolbar {
        camera: Some(&s.camera),
        loaded: true,
        compact: width < if kit.touch_controls() { 600.0 } else { 480.0 },
        grid: (!narrow).then_some(s.grid),
        options,
        textures: texture_menu(s, kit, layers, narrow),
        shaders: Some(shader_menu(s, kit, layers, narrow)),
    }
    .build(s, kit, layers);
    viewport::preview(
        scene,
        col()
            .transition(page_transition())
            .child(header(s, kit, width, layers)),
        rail,
        materials_ui::panel(s, kit).or_else(|| information_ui::panel(s, kit)),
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
        .children((width >= 520.0).then(|| {
            IconButton::new(Icon::OpenFolder.glyph())
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label(t!("view.welcome.open_folder"))
                .help(t!("view.welcome.open_folder"))
                .on_press(pick_folder)
                .build(kit)
                .key("open-folder")
        }))
        .children((width >= 440.0).then(|| demos.build(kit, layers)));
    let info = s.info.as_ref().expect("preview is open");
    let metadata = if s.is_world() && width < 480.0 {
        viewport_overlay(kit).shrink().min_w(0.0).child(
            text(s.name().unwrap_or_default())
                .font(kit.ty.small_medium)
                .color(kit.c.text_base)
                .min_w(0.0)
                .truncate()
                .shrink(),
        )
    } else {
        crate::information::caption(s, kit, info.block_count as u64, width >= 620.0)
    };
    let export = viewport_overlay(kit)
        .key("export-controls")
        .gap(2.0)
        .child(appearance(s, kit, layers))
        .child(export::controls(
            s,
            kit,
            layers,
            width < 480.0 || kit.touch_controls(),
        ));
    let navigation = collection(s, kit, layers);
    let actions = row().w_full().center_y().gap(6.0).child(files);
    let spacer = el().grow(1.0).inert();
    if width < 520.0
        || kit.touch_controls() && width < 660.0
        || navigation.is_some() && width < 800.0
    {
        col()
            .key("preview-header")
            .w_full()
            .items_start()
            .child(actions.child(spacer).child(export))
            .child(if width >= 420.0 || s.is_world() {
                row()
                    .w_full()
                    .center_y()
                    .gap(6.0)
                    .children(navigation)
                    .child(caption(metadata))
            } else {
                col()
                    .w_full()
                    .items_start()
                    .children(navigation)
                    .child(caption(metadata).max_w_full())
            })
    } else {
        actions
            .key("preview-header")
            .children(navigation)
            .child(caption(metadata))
            .child(spacer)
            .child(export)
    }
}

fn pack_trigger(kit: &Kit, button: Button, narrow: bool) -> El {
    let mut button = button
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small);
    if !narrow {
        button = button.trailing(icon(kit.glyph.chevron_up, 12.0).color(kit.c.icon_muted));
    }
    button.build(kit).px(6.0)
}

fn recommended_item(loader: Loader) -> MenuItem {
    MenuItem::new(t!("packs.recommended.button"))
        .key("recommended")
        .icon(Icon::ArrowDownload.glyph())
        .on_select(move |s: &mut App| s.open_recommendations(loader))
}

fn recommended(s: &App, kit: &Kit, cx: &Cx<App>, loader: Loader, layers: &mut Vec<El>) {
    let list = recommendations::list(
        kit,
        loader,
        cx.window_width() < 520.0,
        |s, error| {
            s.close_recommendations();
            s.show_error(error, false);
        },
        |project| recommendation(s, kit, loader, project),
    );
    Dialog::new("recommended-packs", recommendations::title(loader))
        .open(true)
        .width(560.0)
        .fit()
        .focus_return(match loader {
            Loader::Minecraft => "texture-picker-trigger",
            Loader::Iris => "shader-picker-trigger",
        })
        .close_label(t!("web.options.close_recommended"))
        .on_close(App::close_recommendations)
        .child(kit.scroll_bar(list.px(16.0).pb(8.0)))
        .footer(recommendations::disclaimer(kit).w_full())
        .build(kit, layers);
}

fn recommendation<'a>(
    s: &'a App,
    kit: &Kit,
    loader: Loader,
    project: &'static Project,
) -> Entry<'a> {
    let ui = &s.recommendations;
    let error = ui
        .error(loader)
        .filter(|(failed, _)| failed.id == project.id);
    let status = if ui.restoring() {
        Spinner::new().size(16.0).build(kit).a11y_hidden()
    } else if ui
        .download(loader)
        .is_some_and(|(p, _, _)| p.id == project.id)
    {
        Spinner::new()
            .size(16.0)
            .color(kit.c.icon_muted)
            .build(kit)
            .role("status")
            .label(t!("packs.download.downloading_name", name = project.title))
    } else if ui.saved(project).is_some() {
        pack_controls::saved_status(s, kit, loader, project)
    } else {
        recommendations::download_button(kit, project, error.is_some(), move |s| {
            s.choose_project(loader, project)
        })
    };
    Entry {
        image: ui.icon(project.id),
        status,
        error: error.map(|(_, error)| recommendations::failure(project, error)),
    }
}

fn texture_menu(s: &App, kit: &Kit, layers: &mut Vec<El>, narrow: bool) -> El {
    let title = t!("view.textures.title");
    let pack_name = s.pack_name();
    let button = Button::new(title)
        .help(t!("view.textures.choose"))
        .expanded(s.texture_menu.is_open())
        .pressed(s.texture_enabled());
    let home = s.info.is_none();
    let trigger = if home {
        button
            .icon(Icon::BoxMultiple.glyph())
            .control_size(ControlSize::Large)
            .trailing(icon(kit.glyph.chevron_down, 12.0).color(kit.c.icon_muted))
            .build(kit)
            .key("open-textures")
    } else {
        pack_trigger(kit, button, narrow).key("toggle-textures")
    };
    let mut menu = Menu::new("texture-picker")
        .label(title)
        .max_width(288.0)
        .trigger(trigger)
        .open_state(&s.texture_menu, |s: &mut App| &mut s.texture_menu);
    menu = if home {
        menu.placement(Placement::BottomEnd)
    } else {
        menu.placement(Placement::TopEnd)
            .boundary(viewport::VIEWPORT)
    };
    if s.texture_menu.is_open() {
        menu = menu
            .item(
                MenuItem::new(t!("web.options.open_pack"))
                    .key("import-pack")
                    .icon(Icon::OpenFiles.glyph())
                    .on_select(pick(true)),
            )
            .item(recommended_item(Loader::Minecraft));
        menu = pack_controls::texture_items(s, menu);
        if let Some(name) = pack_name {
            menu = menu.item(
                MenuItem::new(t!("web.options.remove_pack"))
                    .key("remove-pack")
                    .description(name)
                    .on_select(clear_pack),
            );
        }
    }
    menu.build(kit, layers)
}

fn disabled_shader_options(shader: &Compiled) -> String {
    let separator = if crate::i18n::is_chinese() {
        "、"
    } else {
        ", "
    };
    let mut options = String::new();
    for key in &shader.disabled {
        if !options.is_empty() {
            options.push_str(separator);
        }
        let name = label(&shader.options, "option", key);
        let name = name.trim();
        options.push_str(name);
        if name != key {
            options.push_str(" (");
            options.push_str(key);
            options.push(')');
        }
    }
    t!("web.shaders.disabled", options = options)
}

fn shader_menu(s: &App, kit: &Kit, layers: &mut Vec<El>, narrow: bool) -> toolbar::ShaderControls {
    let title = t!("view.shaders.title");
    let active = s.active_shader();
    let pending = s.shader_pending();
    let can_start = s.can_start_shader();
    let button = Button::new(title)
        .help(t!("view.shaders.choose"))
        .disabled(!pending && !can_start)
        .expanded(s.shader_menu.is_open())
        .pressed(s.shader_drawing());
    let home = s.info.is_none();
    let trigger = if home {
        button
            .icon(Icon::Color.glyph())
            .control_size(ControlSize::Large)
            .trailing(icon(kit.glyph.chevron_down, 12.0).color(kit.c.icon_muted))
            .build(kit)
            .key("open-shaders")
    } else {
        pack_trigger(kit, button, narrow).key("toggle-shaders")
    };
    let mut menu = Menu::new("shader-picker")
        .label(title)
        .max_width(288.0)
        .trigger(trigger)
        .open_state(&s.shader_menu, |s: &mut App| &mut s.shader_menu);
    menu = if home {
        menu.placement(Placement::BottomEnd)
    } else {
        menu.placement(Placement::TopEnd)
            .boundary(viewport::VIEWPORT)
    };
    if s.shader_menu.is_open() {
        if pending {
            menu = menu.item(
                MenuItem::new(t!("view.loading.cancel"))
                    .key("cancel-shader")
                    .on_select(App::cancel_shader),
            );
            if can_start {
                menu = menu.item(recommended_item(Loader::Iris));
            }
        } else {
            menu = menu
                .item(
                    MenuItem::new(t!("web.shaders.open"))
                        .key("open-shader")
                        .icon(Icon::OpenFiles.glyph())
                        .aria_disabled(!can_start)
                        .on_select(|s: &mut App| {
                            if s.can_start_shader()
                                && let Err(error) = io::pick_shader()
                            {
                                s.show_error(error, false);
                            }
                        }),
                )
                .item(recommended_item(Loader::Iris).aria_disabled(!can_start));
            menu = pack_controls::shader_items(s, menu);
            if let Some(shader) = active {
                menu = menu.item(
                    MenuItem::new(t!("web.shaders.remove"))
                        .key("remove-shader")
                        .description(shader.file.name())
                        .aria_disabled(!can_start)
                        .on_select(App::clear_shader),
                );
                if !shader.disabled.is_empty() {
                    menu = menu.separator().custom(
                        col()
                            .key("shader-limits")
                            .px(12.0)
                            .py(6.0)
                            .gap(4.0)
                            .child(
                                text(disabled_shader_options(shader))
                                    .font(kit.ty.ui_medium)
                                    .color(kit.c.text_base)
                                    .wrap(),
                            )
                            .child(
                                text(t!("web.shaders.storage_limit"))
                                    .font(kit.ty.ui)
                                    .color(kit.c.text_muted)
                                    .wrap(),
                            ),
                    );
                }
            }
        }
    }
    toolbar::ShaderControls {
        control: menu.build(kit, layers),
        active: active.is_some(),
    }
}

fn theme_items(s: &App, mut menu: Menu) -> Menu {
    for (key, label, theme) in [
        ("System", t!("preferences.appearance.system"), Theme::System),
        ("Light", t!("preferences.appearance.light"), Theme::Light),
        ("Dark", t!("preferences.appearance.dark"), Theme::Dark),
    ] {
        menu = menu.item(
            MenuItem::new(label)
                .key(key)
                .radio(s.preferences.theme == theme)
                .on_select(move |s: &mut App| s.set_theme(theme)),
        );
    }
    menu
}

fn shader_warning(shader: &Compiled, width: f32) -> Option<Toast> {
    if shader.disabled.is_empty() || shader.warning_dismissed {
        return None;
    }
    Some(
        Toast::new("shader-limits", disabled_shader_options(shader))
            .description(t!("web.shaders.storage_limit"))
            .width(width)
            .wrap_title(true)
            .on_close(App::dismiss_shader_warning),
    )
}

fn toasts(s: &App, cx: &Cx<App>, kit: &Kit) -> El {
    let right = toast_right(cx, 16.0);
    let width = (cx.window_width() - right - 16.0).min(320.0);
    let bottom = if s.info.is_none() {
        16.0
    } else if cx.touch_controls() {
        68.0
    } else {
        56.0
    };
    let mut region = ToastRegion::new().pin(None, None, Some(right), Some(bottom));
    let entry = |toast: Toast| toast_entry(toast.build(kit));
    let alert = |key: &str, message: &str| {
        Toast::new(key, message)
            .role("alert")
            .width(width)
            .wrap_title(true)
    };
    let spinner = || Spinner::new().size(16.0).color(kit.c.icon_muted).build(kit);
    let download = |key: &str, title: &str, received: u64, total: Option<u64>| {
        let toast = Toast::new(key, title)
            .width(width)
            .wrap_title(true)
            .lead(spinner());
        let mib = |bytes: u64| bytes as f64 / 1_048_576.0;
        match total.filter(|&size| size > 0 && size >= received) {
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
        }
    };
    if let Some((received, total)) = s.download {
        region = region.toast(entry(download(
            "pack-download",
            t!("web.download.title"),
            received,
            total,
        )));
    } else if let Some(message) = &s.download_error {
        region = region.toast(entry(
            alert("pack-download-error", message)
                .on_close(App::dismiss_download_error)
                .action(kit, t!("view.loading.retry"), true, |s: &mut App, _| {
                    s.retry_download()
                }),
        ));
    }
    for (loader, progress_key, error_key) in [
        (
            Loader::Minecraft,
            "texture-project-download",
            "texture-project-error",
        ),
        (
            Loader::Iris,
            "shader-project-download",
            "shader-project-error",
        ),
    ] {
        if let Some((project, received, total)) = s.recommendations.download(loader) {
            let title = t!("packs.download.downloading_name", name = project.title);
            let toast = download(progress_key, &title, received, total);
            region = region.toast(entry(toast.action(
                kit,
                t!("web.download.cancel"),
                false,
                move |s: &mut App, _| s.cancel_project(loader),
            )));
        } else if let Some((project, error)) = s.recommendations.error(loader) {
            let message = recommendations::failure(project, error);
            region = region.toast(entry(
                alert(error_key, &message)
                    .on_close(move |s: &mut App| s.dismiss_project_error(loader))
                    .action(
                        kit,
                        t!("web.download.retry"),
                        true,
                        move |s: &mut App, _| s.retry_project(loader),
                    ),
            ));
        }
    }
    if s.shader_pending() {
        let toast = match s.shaders.progress() {
            Some((received, total)) => download(
                "shader-download",
                t!("web.shaders.download"),
                received,
                Some(total),
            ),
            None => Toast::new("shader-loading", t!("view.shaders.loading"))
                .width(width)
                .wrap_title(true)
                .lead(spinner()),
        };
        region = region.toast(entry(toast.action(
            kit,
            t!("view.loading.cancel"),
            false,
            |s: &mut App, _| s.cancel_shader(),
        )));
    } else if s.loading || s.capturing || s.navigation.reading() {
        let status = if s.navigation.reading() {
            t!("web.reading")
        } else if s.capturing {
            t!("web.preparing_image")
        } else if s.applying_textures() {
            t!("web.applying_textures")
        } else {
            t!("web.building_preview")
        };
        region = region.toast(entry(
            Toast::new("busy", status).width(width).lead(spinner()),
        ));
    } else if !s.has_notice()
        && !s.spectator
        && !s.shader_menu.is_open()
        && let Some(shader) = s.active_shader()
    {
        if let Some((w, h)) = s.reduced_shader_size() {
            region = region.toast(entry(
                Toast::new("shader-resolution", t!("web.shaders.reduced"))
                    .description(t!("web.shaders.resolution", width = w, height = h))
                    .width(width)
                    .wrap_title(true)
                    .on_close(App::dismiss_resolution_warning),
            ));
        }
        if let Some(toast) = shader_warning(shader, width) {
            region = region.toast(entry(toast));
        }
    }
    if let Some(notice) = &s.notice {
        let toast = match notice {
            Notice::Copied { message, .. } => Toast::new("notice", i18n::text(*message))
                .width(width)
                .wrap_title(true),
            Notice::Error { message, retry } => {
                let mut toast = alert("notice", message);
                if *retry {
                    toast = toast.action(kit, t!("view.loading.retry"), true, |s: &mut App, _| {
                        s.retry()
                    });
                }
                toast
            }
        };
        region = region.toast(entry(toast.on_close(App::dismiss)));
    } else if let Some(message) = &s.shader_size_warning {
        region = region.toast(entry(alert("notice", message).on_close(App::dismiss)));
    }
    region.build(kit).instant_changes()
}
