//! The viewer's sidebar: the open [`Library`](crate::desktop::library::Library) as a tree, or the ways
//! to open one.

use std::sync::Arc;
use std::time::Duration;

use rune::{Color, DragItem, El, Key, Transition, Tx, col, el, icon, row, text};
use rune_kit::shell::{Sidebar, SidebarRow};
use rune_kit::{
    ControlSize, HoverCard, IconButton, IconButtonVariant, Kit, Menu, MenuItem, Placement, Spinner,
    TextInput, Tree, TreeItem, TreeStyle, context_menu,
};

use crate::app::{App, Page};
use crate::desktop::library::{self, Entry, Item, Place, TREE};
use crate::desktop::source::Source;
use crate::desktop::view::{OPEN_FOLDER_SHORTCUT, OPEN_SHORTCUT, SETTINGS_SHORTCUT};
use crate::resources::DemoInfo;
use crate::ui::icons::Icon;
use crate::ui::motion;
use crate::ui::viewport;

pub(crate) const FILTER: &str = "library-filter";
const ROW_HEIGHT: f32 = 28.0;
const DEMO_HEIGHT: f32 = 48.0;
const GLYPH: f32 = 16.0;
const PILL: f32 = 16.0;
/// How long the pointer rests on a file before its popup opens, as long as for a tooltip.
const HINT_DELAY: Duration = Duration::from_millis(500);
/// The same while a popup is open, so that it follows the pointer down the list.
const HINT_SWITCH: Duration = Duration::from_millis(80);
/// Longer than [`HINT_SWITCH`], so that a popup stays open from one file to the next.
const HINT_LINGER: Duration = Duration::from_millis(150);

const FILTER_SHORTCUT: &str = if cfg!(target_os = "macos") {
    "⌘F"
} else {
    "Ctrl+F"
};

fn show_in_files_label() -> &'static str {
    if cfg!(target_os = "macos") {
        t!("browser.show_in_finder")
    } else if cfg!(windows) {
        t!("browser.show_in_explorer")
    } else {
        t!("browser.show_in_files")
    }
}

/// Open menus go to `layers`.
pub(crate) fn sidebar(s: &App, kit: &Kit, layers: &mut Vec<El>) -> El {
    let mut sidebar = Sidebar::new()
        .label(t!("browser.schematics"))
        .inset(0.0)
        .header_gap(2.0)
        .header_padding(0.0, 8.0)
        .row_gap(2.0);
    match s.library.place() {
        None => {
            sidebar = sidebar
                .header(
                    SidebarRow::new(t!("browser.open_files"))
                        .icon(Icon::OpenFiles.glyph())
                        .detail(OPEN_SHORTCUT)
                        .height(32.0)
                        .on_select(|s: &mut App, tx: &mut Tx| s.open_dialog(tx))
                        .build(kit)
                        .key("sidebar-open-files"),
                )
                .header(
                    SidebarRow::new(t!("browser.open_folder"))
                        .icon(Icon::OpenFolder.glyph())
                        .detail(OPEN_FOLDER_SHORTCUT)
                        .height(32.0)
                        .on_select(|s: &mut App, tx| s.open_folder(tx))
                        .build(kit)
                        .key("sidebar-open-folder"),
                );
        }
        Some(Place::Demos) => {
            sidebar = sidebar.header(heading(s, kit));
            for item in s.library.matches() {
                if let Source::Demo(demo) = item.source() {
                    sidebar = sidebar.child(demo_row(s, demo.info(), item, kit));
                }
            }
        }
        Some(_) => {
            let actions = row()
                .gap(2.0)
                .child(filter_button(s, kit))
                .child(library_menu(s, kit, layers));
            sidebar = sidebar.header(heading(s, kit).child(actions));
            if let Some(edit) = &s.library_filter {
                sidebar = sidebar.header(filter(edit, kit));
            }
            sidebar = sidebar.body(if s.library.tree.visible_len() == 0 {
                empty(s, kit)
            } else {
                row_menu(s, tree(s, kit), kit, layers)
            });
        }
    }
    if let Some(hint) = s.file_hints.last() {
        hint.popup(kit, layers);
    }
    sidebar
        .footer(
            SidebarRow::new(t!("browser.texture_packs"))
                .icon(Icon::BoxMultiple.glyph())
                .height(32.0)
                .on_select(|s: &mut App, _| s.open_page(Page::TexturePacks))
                .build(kit)
                .key("sidebar-texture-packs"),
        )
        .footer(
            SidebarRow::new(t!("browser.shader_packs"))
                .icon(Icon::Color.glyph())
                .height(32.0)
                .on_select(|s: &mut App, _| s.open_page(Page::ShaderPacks))
                .build(kit)
                .key("sidebar-shader-packs"),
        )
        .footer(
            SidebarRow::new(t!("browser.preferences"))
                .icon(Icon::Settings.glyph())
                .detail(SETTINGS_SHORTCUT)
                .height(32.0)
                .on_select(|s: &mut App, _| s.open_page(Page::Preferences))
                .build(kit)
                .key("sidebar-preferences"),
        )
        .build(kit)
}

/// How many items something holds. The shape sets the number apart from the name before it.
fn count_pill(count: impl Into<String>, highlighted: bool, kit: &Kit) -> El {
    let (fill, ink) = if highlighted {
        (kit.alpha(kit.c.bg_accent, 0.24), kit.c.text_accent)
    } else {
        (kit.alpha(kit.c.text_base, 0.09), kit.c.text_muted)
    };
    row()
        .key("count")
        .transition(Transition::opacity())
        .h(PILL)
        .min_w(PILL + 4.0)
        .px(6.0)
        .center()
        .radius(PILL / 2.0)
        .fill(fill)
        .a11y_hidden()
        .child(
            text(count.into())
                .key("count-number")
                .font(kit.ty.text_xsmall_medium.features("'tnum' 1"))
                .color(ink),
        )
}

/// The library's name and how many items the list below it holds right now.
fn heading(s: &App, kit: &Kit) -> El {
    let library = &s.library;
    let count = library.count();
    let filtering = !library.query().is_empty();
    let shown = library.matched();
    let mark = if filtering || shown > 0 {
        let more = if library.is_incomplete() { "+" } else { "" };
        Some(
            count_pill(format!("{shown}{more}"), filtering, kit)
                .transition(motion::swap())
                .instant_changes(),
        )
    } else if library.is_scanning() {
        Some(
            Spinner::new()
                .size(12.0)
                .color(kit.c.icon_muted)
                .build(kit)
                .key("library-scanning")
                .transition(motion::swap())
                .enter_delay(motion::INDICATOR_DELAY),
        )
    } else {
        None
    };
    let title = library.title();
    row()
        .key("library-heading")
        .w_full()
        .h(28.0)
        .pl(8.0)
        .gap(4.0)
        .center_y()
        .child(
            row()
                .grow(1.0)
                .min_w(0.0)
                .gap(8.0)
                .center_y()
                .role("heading")
                .level(2)
                .label(title.clone())
                .description(if filtering {
                    t!("browser.filtered_count", shown = shown, count = count)
                } else {
                    count.to_string()
                })
                .help(library.location())
                .child(
                    text(title)
                        .key("library-title")
                        .font(kit.ty.ui_medium)
                        .color(kit.c.text_base)
                        .shrink()
                        .min_w(0.0)
                        .truncate()
                        .a11y_hidden(),
                )
                .children(mark),
        )
}

fn filter_button(s: &App, kit: &Kit) -> El {
    let open = s.library_filter.is_some();
    IconButton::new(Icon::Search.glyph())
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .label(t!("browser.filter"))
        .help(t!("browser.filter_help"))
        .shortcut(FILTER_SHORTCUT)
        .expanded(open)
        .on_press(|s: &mut App, tx: &mut Tx| {
            if s.library_filter.is_some() {
                s.close_filter(tx);
            } else {
                s.open_filter(tx);
            }
        })
        .build(kit)
        .key("library-filter-toggle")
}

fn filter(edit: &rune::TextEdit, kit: &Kit) -> El {
    TextInput::new(edit)
        .placeholder(t!("browser.filter"))
        .clear_button()
        .clear_button_label(t!("browser.clear_filter"))
        .on_edit_opt(|s: &mut App| s.library_filter.as_mut())
        .on_change(App::apply_filter)
        .on_submit(|s: &mut App, tx: &mut Tx| {
            let first = s.library.matches().next().cloned();
            if let Some(item) = first {
                s.open_item(&item, tx);
            }
        })
        .on_key(|s: &mut App, event, tx| match event.key {
            Key::Escape => {
                s.close_filter(tx);
                true
            }
            Key::Down => {
                if s.library.reveal_first(tx) {
                    tx.focus(TREE, true);
                }
                true
            }
            _ => false,
        })
        .build(kit)
        .w_full()
        .mt(4.0)
        .key(FILTER)
        .transition(motion::fade())
        .enter_delay(motion::ROOM_DELAY)
}

fn library_menu(s: &App, kit: &Kit, layers: &mut Vec<El>) -> El {
    let options = t!("browser.folder_options");
    let trigger = IconButton::new(Icon::More.glyph())
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .label(options)
        .help(options)
        .expanded(s.library_menu.is_open())
        .build(kit);
    let mut menu = Menu::new("library-menu")
        .label(options)
        .trigger(trigger)
        .open_state(&s.library_menu, |s: &mut App| &mut s.library_menu);
    if let Some(root) = s.library.root() {
        let at_launch = s.preferences.library_folder.as_deref() == Some(root);
        menu = menu
            .item(MenuItem::new(t!("browser.refresh")).on_select(App::rescan_library))
            .item(
                MenuItem::new(t!("browser.collapse_all"))
                    .on_select(|s: &mut App| s.library.tree.collapse_all()),
            )
            .separator()
            .item(
                MenuItem::new(t!("browser.open_at_launch"))
                    .checked(at_launch)
                    .on_select(|s: &mut App| {
                        let root = s.library.root().map(ToOwned::to_owned);
                        let set = s.preferences.library_folder != root;
                        s.set_launch_folder(root.filter(|_| set));
                    }),
            )
            .item(
                MenuItem::new(show_in_files_label()).on_select_tx(|s: &mut App, tx| {
                    if let Some(root) = s.library.root().map(ToOwned::to_owned) {
                        show_in_files(s, &root, tx);
                    }
                }),
            )
            .separator();
    } else if let Some(Place::Files(Some(_))) = s.library.place() {
        menu = menu
            .item(
                MenuItem::new(t!("browser.include_subfolders")).on_select(|s: &mut App| {
                    if let Some(Place::Files(Some(folder))) = s.library.place() {
                        s.open_library(folder.clone(), false);
                    }
                }),
            )
            .separator();
    }
    menu = menu.item(
        MenuItem::new(t!("browser.open_folder"))
            .shortcut(OPEN_FOLDER_SHORTCUT)
            .on_select_tx(App::open_folder),
    );
    if s.library.root().is_some() {
        menu =
            menu.item(MenuItem::new(t!("browser.close_folder")).on_select_tx(App::close_library));
    }
    menu.build(kit, layers)
}

fn show_in_files(s: &mut App, path: &std::path::Path, tx: &mut Tx) {
    if let Err(error) = tx.reveal_path(path) {
        s.notice = Some(error.to_string());
    }
}

/// The menu of the row that [`App::row_menu`] names, over `tree`.
fn row_menu(s: &App, tree: El, kit: &Kit, layers: &mut Vec<El>) -> El {
    let target = s.row_menu.as_ref();
    let mut menu = context_menu("row-menu", tree, target.map(|(_, point)| *point))
        .on_close(|s: &mut App| s.row_menu = None);
    if let Some((id, _)) = target {
        if s.library.item(id).is_some() {
            let id = id.clone();
            menu = menu.item(MenuItem::new(t!("browser.open")).on_select_tx(
                move |s: &mut App, tx: &mut Tx| {
                    s.row_menu = None;
                    s.open_row(&id, tx);
                },
            ));
        }
        if let Some(path) = s.library.path(id) {
            let copied = path.display().to_string();
            menu = menu
                .item(MenuItem::new(show_in_files_label()).on_select_tx(
                    move |s: &mut App, tx: &mut Tx| {
                        s.row_menu = None;
                        show_in_files(s, &path, tx);
                    },
                ))
                .item(MenuItem::new(t!("browser.copy_path")).on_select_tx(
                    move |s: &mut App, tx: &mut Tx| {
                        s.row_menu = None;
                        tx.copy(&copied);
                    },
                ));
        }
    }
    menu.build(kit, layers)
}

pub(crate) struct FileHint {
    row: Arc<str>,
    title: String,
    folder: Option<String>,
    lines: Vec<String>,
}

impl FileHint {
    fn popup(&self, kit: &Kit, layers: &mut Vec<El>) {
        let body = col()
            .padding(8.0)
            .gap(3.0)
            .child(
                text(&self.title)
                    .font(kit.ty.ui_medium)
                    .color(kit.c.text_base)
                    .wrap_anywhere(),
            )
            .children(self.folder.as_ref().map(|folder| {
                text(folder)
                    .font(kit.ty.small)
                    .color(kit.c.text_muted)
                    .wrap_anywhere()
                    .max_lines(2)
                    .elide_head()
            }))
            .children(self.lines.iter().map(|line| {
                text(line)
                    .font(kit.ty.small)
                    .color(kit.c.text_muted)
                    .wrap_anywhere()
                    .max_lines(2)
            }));
        HoverCard::new("file-preview")
            .anchor_key(self.row.as_ref())
            .placement(Placement::RightStart)
            .gutter(8.0)
            .width(264.0)
            .open(true)
            .on_escape(|s: &mut App, _| s.file_hints.clear())
            .child(body)
            .build_overlay(kit, layers);
    }
}

fn file_hint(source: &Source) -> Vec<String> {
    use crate::i18n::date_time;
    use crate::ui::information_ui::byte_size;

    let mut lines = Vec::new();
    let (header, bytes, modified) = match source {
        Source::File(path) => {
            let Ok(stat) = path.metadata() else {
                return lines;
            };
            let header = if stat.is_file()
                && path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("litematic"))
            {
                std::fs::File::open(path)
                    .ok()
                    .and_then(litematica_preview_core::read_litematic_metadata)
            } else {
                None
            };
            (header, stat.len(), stat.modified().ok())
        }
        Source::Demo(demo) => {
            let demo = demo.info();
            lines.push(t!("information.by", author = demo.author));
            let bytes = demo.bytes;
            let header = litematica_preview_core::read_litematic_metadata(bytes);
            (header, bytes.len() as u64, None)
        }
        Source::Woodlands(..) => return lines,
    };
    if let Some(header) = header {
        // Bound untrusted text before layout, which marks what it leaves out.
        let short = |value: Option<String>| {
            let value = value?;
            let value = value.trim();
            (!value.is_empty()).then(|| {
                value
                    .chars()
                    .take(256)
                    .map(|c| if c.is_control() { ' ' } else { c })
                    .collect::<String>()
            })
        };
        if let Source::File(path) = source {
            if let Some(name) = short(header.name)
                && path.file_stem().is_none_or(|stem| stem != name.as_str())
            {
                lines.push(name);
            }
            if let Some(author) = short(header.author) {
                lines.push(t!("information.by", author = author));
            }
        }
        if let Some(size) = header.dimensions {
            lines.push(crate::ui::information_ui::dimensions(size));
        }
        if let Some(blocks) = header.blocks {
            lines.push(t!(
                "view.blocks",
                count = litematica_viewer::materials::number(blocks)
            ));
        }
    }
    let size = byte_size(bytes);
    let modified = modified
        .and_then(|date| date.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        .and_then(date_time);
    lines.push(match modified {
        Some(date) => t!("browser.file_details", size = size, date = date),
        None => size,
    });
    lines
}

fn file_row(s: &App, built: El, id: &str, source: &Source) -> El {
    let id = id.to_owned();
    let source = source.clone();
    let delay = if s.file_hints.is_empty() {
        HINT_DELAY
    } else {
        HINT_SWITCH
    };
    built
        .hover_delays(delay, HINT_LINGER)
        .on_pressing_change(|s: &mut App, pressed, _| {
            if pressed {
                s.file_hints.clear();
            }
        })
        .on_hover_change(move |s: &mut App, inside, _| {
            if !inside {
                s.file_hints.retain(|hint| *hint.row != id);
                return;
            }
            let row: Arc<str> = Arc::from(id.as_str());
            let (title, folder) = match &source {
                Source::File(path) => (
                    path.file_name()
                        .unwrap_or(path.as_os_str())
                        .to_string_lossy()
                        .into_owned(),
                    path.parent().map(|folder| folder.display().to_string()),
                ),
                _ => (source.title(), None),
            };
            s.file_hints.push(FileHint {
                row: row.clone(),
                title,
                folder,
                lines: Vec::new(),
            });
            let read = source.clone();
            s.background(
                move || Ok(file_hint(&read)),
                move |s, result, tx| {
                    if let Some(hint) = s
                        .file_hints
                        .iter_mut()
                        .find(|hint| Arc::ptr_eq(&hint.row, &row))
                        && let Ok(lines) = result
                    {
                        hint.lines = lines;
                        // The card must not stretch after its text.
                        tx.instant();
                    }
                },
            );
        })
}

fn tree(s: &App, kit: &Kit) -> El {
    let mut style = TreeStyle::from_kit(kit)
        .gap(6.0)
        .radius(kit.radius.md)
        .chevron_only_folders(true)
        .label(kit.ty.ui, kit.c.text_muted, kit.c.text_base);
    style.row_height = ROW_HEIGHT;
    style.indent = 14.0;
    style.padding = 8.0;
    style.selected = kit.c.pressed;
    let (padding, indent) = (style.padding, style.indent);

    let word = s.library.query().split_whitespace().next();
    let word = word.unwrap_or_default().to_owned();
    let muted = kit.c.icon_muted;
    let rows_kit = kit.clone();
    Tree::new(
        |s: &App| &s.library.tree,
        |s: &mut App| &mut s.library.tree,
        library::label,
    )
    .name(t!("browser.schematics"))
    .style(style)
    .scroll_bar(true)
    .row(move |node, row| {
        let closed = row.expanded == Some(false);
        let row = TreeItem::new(library::label(node)).highlight(word.clone());
        match &node.data {
            // An open folder shows its items, and a filter leaves fewer than it holds.
            Some(Entry::Folder(count)) if closed && word.is_empty() => {
                row.trailing(count_pill(count.total().to_string(), false, &rows_kit))
            }
            Some(Entry::Item {
                item: Item::World { .. },
                ..
            }) => row.icon(Icon::Globe.glyph()).icon_color(muted),
            Some(Entry::Folder(_)) => row,
            // Holds the place of the thumbnail, which only `row_el` can look up.
            _ => row.icon(Icon::Cube.glyph()).icon_color(Color::TRANSPARENT),
        }
    })
    .row_el(move |s: &App, node, row, built| match &node.data {
        Some(Entry::Folder(count)) => built.description(count.to_string()),
        Some(Entry::Item { item, .. }) => {
            let source = match item {
                Item::Schematic(source) => source,
                Item::World { world, regions, .. } => {
                    let location = world.location();
                    let help = if *regions == 1 {
                        t!("browser.one_region", location = location, count = regions)
                    } else {
                        t!("browser.regions", location = location, count = regions)
                    };
                    return built.help(help);
                }
            };
            let glyph = match s.thumbnails.get(source) {
                Some(image) => viewport::thumbnail(image, GLYPH),
                None => icon(Icon::Cube.glyph(), GLYPH).color(muted),
            };
            let thumbnail = el()
                .key("thumbnail")
                .pin(
                    Some(padding + row.depth as f32 * indent),
                    Some((ROW_HEIGHT - GLYPH) / 2.0),
                    None,
                    None,
                )
                .size(GLYPH, GLYPH)
                .a11y_hidden()
                .child(glyph);
            let built = watched(built.child(thumbnail), row.id);
            match item.path() {
                Some(path) => {
                    let built = file_row(s, built, row.id, source).description(source.location());
                    let path = path.to_owned();
                    built.drag_out(move |_: &App| Some(DragItem::new().file(&path)))
                }
                None => built.help(source.location()),
            }
        }
        None => built,
    })
    .open_on_click(true)
    .on_open(App::open_row)
    .on_menu(|s: &mut App, id, point, _| {
        s.file_hints.clear();
        s.row_menu = (s.library.item(id).is_some() || s.library.path(id).is_some())
            .then(|| (id.to_owned(), point));
    })
    .build(s, kit)
}

/// Shown in place of a tree without rows.
fn empty(s: &App, kit: &Kit) -> El {
    let message = if !s.library.query().is_empty() {
        t!("browser.no_matches")
    } else if s.library.is_scanning() {
        ""
    } else {
        t!("browser.empty_folder")
    };
    col()
        .key("library-empty")
        .transition(Transition::none())
        .instant_changes()
        .px(8.0)
        .child(
            text(message)
                .font(kit.ty.caption())
                .color(kit.c.text_muted)
                .wrap(),
        )
}

fn demo_row(s: &App, demo: DemoInfo, item: &Item, kit: &Kit) -> El {
    let source = item.source();
    let selected = s.active_tab().is_some_and(|tab| tab.source == *source);
    let opened = item.clone();
    let mut row = SidebarRow::new(demo.name)
        .subtitle(t!("browser.demo_author", author = demo.author))
        .height(DEMO_HEIGHT - 2.0)
        .selected(selected)
        .on_select(move |s: &mut App, tx: &mut Tx| s.open_item(&opened, tx))
        .trailing(
            IconButton::new(Icon::Open.glyph())
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label(t!("browser.demo_credits", name = demo.name))
                .help(demo.url)
                .on_press(move |s: &mut App, tx: &mut Tx| {
                    if let Err(error) = tx.open_url(demo.url) {
                        s.notice = Some(error.to_string());
                    }
                })
                .build(kit)
                .key(format!("demo-credit-{}", demo.name)),
        );
    row = match s.thumbnails.get(source) {
        Some(image) => row.avatar(viewport::thumbnail(image, GLYPH)),
        None => row.icon(Icon::Cube.glyph()),
    };
    let id = format!("demo-{}", demo.name);
    let built = watched(row.build(kit), demo.name);
    file_row(s, built, &id, source).key(id)
}

/// Tells the app when the row `id` comes on screen or leaves, which decides what gets a
/// thumbnail.
fn watched(row: El, id: &str) -> El {
    let (shown, gone) = (id.to_owned(), id.to_owned());
    row.on_visible(move |s: &mut App, visible, tx| s.show_row(&shown, visible, tx))
        // A row scrolled far away is removed without a last report.
        .on_unmount(move |s: &mut App, tx| s.show_row(&gone, false, tx))
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use rune::{Env, KeyEvent, Mods, Runtime};

    use super::*;
    use crate::desktop::view;
    use crate::preferences::{Action, Preferences, key_chord};
    use crate::resources::Demo;

    struct Files(PathBuf);

    impl Files {
        fn new(files: &[&str]) -> Self {
            let root = std::env::temp_dir().join(format!(
                "litematica-preview-sidebar-{}",
                uuid::Uuid::new_v4()
            ));
            for file in files {
                let path = root.join(file);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, []).unwrap();
            }
            Self(root)
        }

        /// A window without a GPU, so tabs open but never finish loading.
        fn window(&self) -> Window {
            let mut app = App::new();
            app.preferences = Preferences::default();
            app.preferences_path = self.0.join("preferences.json");
            self.start(app)
        }

        fn start(&self, mut app: App) -> Window {
            app.shader_packs = Default::default();
            app.setup(Arc::new(|| ()));
            let mut window = Window(Runtime::new(
                app,
                view::view,
                (1120.0, 740.0),
                Env::new(true, 1.0),
            ));
            window.0.on_key = Some(App::key);
            window.0.update(|s, tx| {
                s.poll(0.0, tx);
            });
            window.draw();
            window
        }
    }

    impl Drop for Files {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct Window(Runtime<App>);

    impl Window {
        /// Draws with every animation finished, so clicks land where things end up.
        fn draw(&mut self) {
            self.0.frame(0.0);
            self.0.settle_all();
            self.0.frame(0.0);
        }

        /// Runs background results until `done`.
        fn wait(&mut self, done: impl Fn(&App) -> bool) {
            let start = Instant::now();
            while !done(&self.0.state) {
                assert!(start.elapsed() < Duration::from_secs(20), "timed out");
                std::thread::sleep(Duration::from_millis(1));
                self.0.update(|s, tx| {
                    s.poll(0.0, tx);
                });
            }
            self.draw();
        }

        fn open(&mut self, paths: &[&Path]) {
            let paths: Vec<_> = paths.iter().map(|path| path.to_path_buf()).collect();
            let folder = paths[0].is_dir();
            let tabs = self.sources();
            self.0.update(|s, _| s.open_paths(paths));
            self.wait(|s| match folder {
                true => s.library.root().is_some() && !s.library.is_scanning(),
                false => s.tabs.iter().map(|tab| &tab.source).ne(tabs.iter()),
            });
        }

        fn sources(&self) -> Vec<Source> {
            let tabs = &self.0.state.tabs;
            tabs.iter().map(|tab| tab.source.clone()).collect()
        }

        fn tabs(&self) -> Vec<String> {
            self.0.state.tabs.iter().map(|tab| tab.title()).collect()
        }

        fn active(&self) -> Option<String> {
            self.0.state.active_tab().map(|tab| tab.title())
        }

        fn highlighted(&self) -> Option<&str> {
            self.0.state.library.tree.cursor()
        }

        fn click(&mut self, key: &str) {
            let (x, y) = self.0.find(key).unwrap_or_else(|| panic!("{key} is drawn"));
            self.0.pointer_move(x, y);
            self.0.pointer_down(x, y);
            self.0.pointer_up(x, y);
            self.draw();
        }

        fn press(&mut self, key: Key) {
            self.press_with(key, Mods::NONE);
        }

        fn press_with(&mut self, key: Key, mods: Mods) {
            self.0.key(KeyEvent { key, mods });
            self.draw();
        }

        /// The number in the heading, or on the folder with this key.
        fn count(&self, holder: &str) -> Option<String> {
            let elements = self.0.elements();
            let number = elements.iter().find(|element| {
                element.key.as_deref() == Some("count-number")
                    && element.path.contains(&format!("/{holder}/"))
            })?;
            number.text.clone()
        }
    }

    const HEADING: &str = "library-heading";

    #[test]
    fn file_hover_waits_and_identifies_an_unopened_file() {
        let files = Files::new(&["first.litematic", "other.nbt"]);
        std::fs::write(files.0.join("first.litematic"), b"broken").unwrap();
        let mut window = files.window();
        window.open(&[&files.0]);
        let (x, y) = window.0.find("first.litematic").unwrap();
        window.0.pointer_move(x, y);
        window.0.frame(0.01);
        window.0.frame(0.45);
        assert!(window.0.find("file-preview-card").is_none());
        window.0.frame(0.06);
        window.wait(|s| s.file_hints.last().is_some_and(|h| !h.lines.is_empty()));
        let [left, top, width, height] = window.0.presented("file-preview-card").unwrap().0;
        assert!(left > x && top <= y && width > 0.0 && height > 0.0);
        let elements = window.0.elements();
        let shown = |needle: &str| {
            elements.iter().any(|el| {
                el.path.contains("/file-preview-card/")
                    && el.text.as_ref().is_some_and(|t| t.contains(needle))
            })
        };
        assert!(shown("first.litematic") && shown("6 B"));
        assert!(window.tabs().is_empty());
        window.0.pointer_move(0.0, 0.0);
        window.0.frame(0.01);
        window.0.frame(0.2);
        window.draw();
        assert!(window.0.find("file-preview-card").is_none());
    }

    #[test]
    fn an_open_file_popup_moves_to_the_next_file_without_closing() {
        let files = Files::new(&["first.litematic", "other.nbt"]);
        let mut window = files.window();
        window.open(&[&files.0]);
        let rest = |window: &mut Window, key: &str, seconds: f64| {
            let (x, y) = window.0.find(key).unwrap();
            window.0.pointer_move(x, y);
            window.0.frame(0.01);
            window.0.frame(seconds);
        };
        let shown = |window: &Window| window.0.state.file_hints.last().map(|h| h.row.to_string());
        rest(&mut window, "first.litematic", 0.51);
        assert_eq!(shown(&window).as_deref(), Some("first.litematic"));
        rest(&mut window, "other.nbt", 0.1);
        assert_eq!(shown(&window).as_deref(), Some("other.nbt"));
        window.0.frame(0.1);
        assert_eq!(shown(&window).as_deref(), Some("other.nbt"));
        // Back before Rune reports that the pointer left the first file.
        rest(&mut window, "first.litematic", 0.16);
        rest(&mut window, "other.nbt", 0.1);
        rest(&mut window, "first.litematic", 0.16);
        assert_eq!(shown(&window).as_deref(), Some("first.litematic"));
        window.0.frame(0.5);
        assert_eq!(shown(&window).as_deref(), Some("first.litematic"));
    }

    #[test]
    fn a_demo_preview_dismisses_without_changing_the_open_tab() {
        let files = Files::new(&[]);
        let mut window = files.window();
        window.0.update(App::open_demos);
        window.draw();
        let before = window.active();
        let key = "demo-Medieval Cottage";
        let (x, y) = window.0.find(key).unwrap();
        window.0.pointer_move(x, y);
        window.0.frame(0.01);
        window.0.frame(1.01);
        window.wait(|s| s.file_hints.last().is_some_and(|h| !h.lines.is_empty()));
        assert!(window.0.elements().iter().any(|el| {
            el.path.contains("/file-preview-card/") && el.text.as_deref() == Some("24 × 24 × 22")
        }));
        window.press(Key::Escape);
        assert!(window.0.find("file-preview-card").is_none());
        assert_eq!(window.active(), before);
        window.click(key);
        assert_eq!(window.active().as_deref(), Some("Medieval Cottage"));
    }

    #[test]
    fn hover_finds_details_that_a_file_stores_after_its_blocks() {
        for (demo, size) in [
            (Demo::Cmis, "75 × 44 × 94"),
            (Demo::IrisSundae, "321 × 211 × 321"),
            (Demo::Yams, "208 × 57 × 176"),
        ] {
            let lines = file_hint(&Source::Demo(demo));
            assert!(lines.iter().any(|line| line == size), "{lines:?}");
        }
    }

    #[test]
    fn a_click_opens_while_arrow_keys_only_move_the_highlight() {
        let files = Files::new(&["castles/keep.nbt", "castles/tower.nbt", "hut.nbt"]);
        let mut window = files.window();
        window.open(&[&files.0]);
        assert!(window.tabs().is_empty(), "a folder opens nothing by itself");
        assert_eq!(window.count(HEADING).as_deref(), Some("3"));

        window.click("castles/keep.nbt");
        assert_eq!(window.tabs(), ["keep"]);

        window.0.update(|_, tx| tx.focus(TREE, true));
        window.draw();
        window.press(Key::Down);
        assert_eq!(window.highlighted(), Some("castles/tower.nbt"));
        assert_eq!(window.tabs(), ["keep"]);
        window.press(Key::Enter);
        assert_eq!(window.active().as_deref(), Some("tower"));

        // Enter moved focus into the viewport. Arrows orbit there, even with siblings.
        let camera = &mut window.0.state.active_tab_mut().unwrap().camera;
        camera.set_model_bounds([-0.5; 3], [15.5; 3]);
        let (eye, target) = (camera.eye64(), camera.focus());
        window.press(Key::Right);
        assert_eq!(window.active().as_deref(), Some("tower"));
        let camera = &window.0.state.active_tab().unwrap().camera;
        assert_ne!(camera.eye64(), eye);
        assert_eq!(camera.focus(), target);
        window.press_with(Key::Left, Mods::SHIFT);
        assert_ne!(window.0.state.active_tab().unwrap().camera.focus(), target);

        window.press_with(Key::Right, Mods::ALT);
        assert_eq!(window.active().as_deref(), Some("hut"));
        assert_eq!(window.highlighted(), Some("hut.nbt"));
        window.press_with(Key::Left, Mods::ALT);
        assert_eq!(window.active().as_deref(), Some("tower"));
        assert_eq!(window.highlighted(), Some("castles/tower.nbt"));
    }

    #[test]
    fn a_reassigned_browse_key_stays_out_of_the_filter_and_tree() {
        let files = Files::new(&["barn.nbt", "mill.nbt"]);
        let mut window = files.window();
        window.open(&[&files.0]);
        window.click("barn.nbt");
        window.0.state.preferences.clear_binding(Action::NextFile);
        window.press_with(Key::Right, Mods::ALT);
        assert_eq!(window.tabs(), ["barn"]);

        let key = KeyEvent::from(Key::Text("m".into()));
        window
            .0
            .state
            .preferences
            .assign_binding(Action::NextFile, key_chord(&key).unwrap())
            .unwrap();
        window.click("library-filter-toggle");
        window.press(key.key.clone());
        assert_eq!(window.0.state.library.query(), "m");
        assert_eq!(window.tabs(), ["barn"]);
        window.press(Key::Escape);
        window.press(key.key.clone());
        assert_eq!(window.tabs(), ["barn"]);
        window.click("barn.nbt");
        window.press(key.key.clone());
        assert_eq!(window.active().as_deref(), Some("mill"));
    }

    #[test]
    fn a_region_listed_without_its_siblings_still_belongs_to_its_world() {
        let files = Files::new(&["Survival/region/r.0.0.mca", "hut.nbt", "mill.nbt"]);
        let at = |name: &str| files.0.join(name);
        let mut window = files.window();
        window.open(&[&files.0]);
        std::fs::write(at("Survival/region/r.7.0.mca"), []).unwrap();
        window.open(&[&at("Survival/region/r.7.0.mca")]);
        window.click("Survival/region/r.0.0.mca");
        assert_eq!(window.tabs(), ["Survival"]);
        let near = Source::File(at("Survival/region/r.0.0.mca"));
        assert_eq!(window.sources(), [near]);

        let far = at("Survival/region/r.7.0.mca");
        window.open(&[&far, &at("hut.nbt")]);
        assert_eq!(window.tabs(), ["Survival", "hut"]);
        assert_eq!(window.sources()[0], Source::File(far));
    }

    #[test]
    fn the_nether_and_end_demos_open_separate_tabs_at_the_same_coordinates() {
        let files = Files::new(&[]);
        let mut window = files.window();
        window.0.update(App::open_world_demo);
        window.draw();
        window.click("Nether");
        window.click("The End");
        window.click("Nether");
        assert_eq!(window.tabs(), ["Overworld", "Nether", "The End"]);
        assert_eq!(window.active().as_deref(), Some("Nether"));
        assert_eq!(window.highlighted(), Some("Nether"));
    }

    #[test]
    fn a_world_keeps_one_tab_and_a_region_file_moves_it() {
        let files = Files::new(&[
            "saves/Survival/region/r.0.0.mca",
            "saves/Survival/region/r.7.0.mca",
            "saves/Survival/DIM-1/region/r.0.0.mca",
            "saves/Survival/DIM-1/region/r.1.0.mca",
            "hut.nbt",
        ]);
        let mut window = files.window();
        window.open(&[&files.0]);
        assert_eq!(window.count(HEADING).as_deref(), Some("3"));
        window.click("saves/Survival/:region");
        window.click("saves/Survival/:DIM-1:region");
        window.click("saves/Survival/:region");
        assert_eq!(window.tabs(), ["Survival", "Nether (Survival)"]);

        let far = files.0.join("saves/Survival/region/r.7.0.mca");
        window.open(&[&far]);
        assert_eq!(window.tabs(), ["Survival", "Nether (Survival)"]);
        assert_eq!(window.sources()[0], Source::File(far));
        assert_eq!(window.highlighted(), Some("saves/Survival/:region"));
    }

    #[test]
    fn a_pending_sibling_list_uses_the_current_world_preference() {
        let files = Files::new(&[
            "Survival/region/hut.schem",
            "Survival/region/r.0.0.mca",
            "Survival/region/r.1.0.mca",
        ]);
        let mut window = files.window();
        window.open(&[&files.0.join("Survival")]);
        window.click("region/hut.schem");

        // Closing the folder starts listing the active file's siblings. Change modes
        // before the next poll delivers them.
        window.0.update(|s, tx| {
            s.close_library(tx);
            s.set_save_previews(false);
        });
        window.wait(|s| matches!(s.library.place(), Some(Place::Files(_))));
        window.click("r.0.0.mca");
        window.click("hut.schem");
        assert_eq!(window.active().as_deref(), Some("hut"));
        window.click("r.1.0.mca");
        assert_eq!(window.tabs(), ["hut", "r.0.0", "r.1.0"]);
        assert_eq!(window.highlighted(), Some("r.1.0.mca"));

        window.0.update(|s, _| s.set_save_previews(true));
        window.draw();
        assert_eq!(window.tabs(), ["hut", "Survival"]);
        assert_eq!(window.highlighted(), Some(":region"));
        assert_eq!(window.count(HEADING).as_deref(), Some("2"));
    }

    #[test]
    fn turning_streaming_on_leaves_one_tab_for_each_world() {
        let files = Files::new(&[
            "library/S/region/r.0.0.mca",
            "library/S/region/r.1.0.mca",
            "library/Lone/region/r.5.0.mca",
            "Other/region/r.0.0.mca",
            "Other/region/r.2.0.mca",
        ]);
        let stream = |window: &mut Window, enabled| {
            window.0.update(|s, _| {
                s.preferences.world.enabled = enabled;
                s.save_preferences();
            });
            window.draw();
        };
        let other = ["r.0.0", "r.2.0"].map(|name| files.0.join(format!("Other/region/{name}.mca")));
        let mut window = files.window();
        stream(&mut window, false);
        window.open(&[&other[0], &other[1]]);
        window.open(&[&files.0.join("library")]);
        window.click("Lone/region/r.5.0.mca");
        window.click("S/region/r.0.0.mca");
        window.click("S/region/r.1.0.mca");
        assert_eq!(window.tabs().len(), 5);

        stream(&mut window, true);
        assert_eq!(window.tabs(), ["Other", "r.5.0", "S"]);
        let far = Source::File(files.0.join("library/S/region/r.1.0.mca"));
        assert_eq!(window.0.state.active_tab().unwrap().source, far);
        assert_eq!(window.highlighted(), Some("S"));

        stream(&mut window, false);
        assert_eq!(window.tabs(), ["r.0.0", "r.5.0", "r.1.0"]);
        assert_eq!(window.highlighted(), Some("S/region/r.1.0.mca"));
    }

    #[test]
    fn a_folder_outlives_its_tabs_and_loose_files_do_not() {
        let files = Files::new(&["a/one.nbt", "a/two.nbt", "b/three.nbt"]);
        let at = |name: &str| files.0.join(name);
        let mut window = files.window();
        window.open(&[&at("a/one.nbt")]);
        assert_eq!(window.0.state.library.title(), "a");
        window.open(&[&at("b/three.nbt")]);
        assert_eq!(window.0.state.library.title(), "b");
        window.click("t-0");
        window.wait(|s| s.library.title() == "a");
        assert_eq!(window.highlighted(), Some("one.nbt"));
        window.click("sidebar-home");
        assert!(window.0.state.library.place().is_none());

        window.open(&[&at("a")]);
        window.open(&[&at("b/three.nbt")]);
        assert_eq!(window.0.state.library.title(), "a", "the folder stays");
        assert_eq!(window.highlighted(), None);
        window.click("sidebar-home");
        assert!(window.tabs().is_empty());
        assert_eq!(window.count(HEADING).as_deref(), Some("2"));
    }

    #[test]
    fn a_folder_with_one_item_opens_it() {
        let files = Files::new(&["Survival/region/r.0.0.mca", "Survival/region/r.0.1.mca"]);
        let mut window = files.window();
        window.open(&[&files.0.join("Survival")]);
        assert_eq!(window.tabs(), ["Survival"]);
    }

    #[test]
    fn a_folder_someone_opens_is_shown_whatever_was_open_before() {
        let files = Files::new(&["one/only.nbt", "two/a.nbt", "two/b.nbt", "hut.nbt"]);
        for (folder, tabs) in [("one", ["hut", "only"].as_slice()), ("two", &["hut"])] {
            let mut window = files.window();
            window.open(&[&files.0.join("hut.nbt")]);
            window.0.update(|s, _| s.sidebar.set_open(false));
            window.open(&[&files.0.join(folder)]);
            assert_eq!(window.tabs(), tabs);
            assert_eq!(window.active().as_deref(), tabs.last().copied());
            assert!(window.0.state.sidebar.is_open());
        }
    }

    #[test]
    fn the_launch_folder_opens_without_a_tab() {
        let files = Files::new(&["library/one.nbt"]);
        let mut window = files.window();
        window.open(&[&files.0.join("library")]);
        window.click("library-menu-trigger");
        let menu = window.0.elements();
        let launch = menu
            .iter()
            .find(|element| element.text.as_deref() == Some("Open at Launch"))
            .expect("the menu is open");
        let (x, y) = (launch.rect[0] + 4.0, launch.rect[1] + 4.0);
        window.0.pointer_move(x, y);
        window.0.pointer_down(x, y);
        window.0.pointer_up(x, y);
        window.draw();

        window.0.state.preference_writer.flush();
        let path = files.0.join("preferences.json");
        let mut app = App::new();
        app.preferences = Preferences::load(&path).unwrap();
        app.preferences_path = path;
        let mut next = files.start(app);
        next.wait(|s| s.library.count().total() == 1);
        assert_eq!(next.0.state.library.title(), "library");
        assert!(next.tabs().is_empty());
    }

    #[test]
    fn the_filter_opens_its_first_match_and_escape_restores_the_tree() {
        let files = Files::new(&["castles/keep.nbt", "farms/iron.nbt", "farms/wheat.nbt"]);
        let mut window = files.window();
        window.open(&[&files.0]);
        window.click("farms/wheat.nbt");
        window.click("library-filter-toggle");
        for letter in ["f", "a", "r"] {
            window.press(Key::Text(letter.into()));
        }
        assert_eq!(window.count(HEADING).as_deref(), Some("2"));
        assert!(window.0.find("castles/keep.nbt").is_none());
        assert_eq!(window.highlighted(), Some("farms/iron.nbt"));
        window.press(Key::Enter);
        assert_eq!(window.active().as_deref(), Some("iron"));

        window.click(FILTER);
        window.press(Key::Escape);
        assert!(window.0.state.library_filter.is_none());
        assert_eq!(window.count(HEADING).as_deref(), Some("3"));
        assert_eq!(window.highlighted(), Some("farms/iron.nbt"));
    }

    #[test]
    fn down_from_the_filter_reveals_the_first_item_and_moves_the_keyboard_cursor() {
        let files = Files::new(&["castles/keep.nbt", "castles/tower.nbt"]);
        let mut window = files.window();
        window.open(&[&files.0]);
        window.click("castles");
        window.click("library-filter-toggle");
        window.press(Key::Down);
        assert_eq!(window.highlighted(), Some("castles/keep.nbt"));
        window.press(Key::Down);
        window.press(Key::Enter);
        assert_eq!(window.tabs(), ["tower"]);
    }

    #[test]
    fn no_matches_clears_selection_and_leaves_the_filter_editable() {
        let files = Files::new(&["barn.nbt", "mill.nbt"]);
        let mut window = files.window();
        window.open(&[&files.0]);
        window.click("library-filter-toggle");
        window.press(Key::Text("mill".into()));
        window.press(Key::Text("x".into()));
        assert!(window.0.state.library.tree.selected().next().is_none());
        window.press(Key::Down);
        window.press(Key::Enter);
        assert!(window.tabs().is_empty());
        window.press(Key::Backspace);
        assert_eq!(window.highlighted(), Some("mill.nbt"));
        window.press(Key::Down);
        window.press(Key::Enter);
        assert_eq!(window.tabs(), ["mill"]);
    }

    #[test]
    fn a_tab_the_filter_hides_is_no_match() {
        let files = Files::new(&["farms/barn.nbt", "keeps/tower.nbt"]);
        let mut window = files.window();
        window.open(&[&files.0]);
        window.click("farms/barn.nbt");
        window.click("keeps/tower.nbt");
        window.click("library-filter-toggle");
        window.press(Key::Text("tower".into()));
        window.click("t-0");
        assert_eq!(window.active().as_deref(), Some("barn"));
        assert_eq!(window.count(HEADING).as_deref(), Some("1"));
        assert!(window.0.find("farms/barn.nbt").is_none());

        window.click(FILTER);
        window.press(Key::Enter);
        assert_eq!(window.active().as_deref(), Some("tower"));

        window.click("t-0");
        window.0.update(|s, tx| {
            s.library_filter = Some(rune::TextEdit::new("barn"));
            s.apply_filter(tx);
        });
        assert_eq!(window.highlighted(), Some("farms/barn.nbt"));
    }

    #[test]
    fn escape_clears_the_filter_from_the_tree_and_the_viewport() {
        let files = Files::new(&["castles/keep.nbt", "farms/iron.nbt", "farms/wheat.nbt"]);
        let mut window = files.window();
        window.open(&[&files.0]);
        for (leave, tabs) in [(Key::Down, [].as_slice()), (Key::Enter, &["wheat"])] {
            window.click("library-filter-toggle");
            window.press(Key::Text("whe".into()));
            assert_eq!(window.count(HEADING).as_deref(), Some("1"));
            window.press(leave);
            window.press(Key::Escape);
            assert!(window.0.state.library_filter.is_none());
            assert_eq!(window.count(HEADING).as_deref(), Some("3"));
            assert_eq!(window.tabs(), tabs);
        }
        window.press(Key::Escape);
        assert!(window.tabs().is_empty(), "then it cancels the load");
    }

    #[test]
    fn only_rows_with_actions_open_a_context_menu() {
        let files = Files::new(&[]);
        let mut window = files.window();
        window.0.update(|s, _| {
            let paths = ["a/keep.nbt", "b/tower.nbt"].map(PathBuf::from);
            s.library = library::Library::files(paths.into(), false);
            s.sidebar.set_open(true);
        });
        window.draw();
        for (key, opens) in [("a", false), ("a/keep.nbt", true)] {
            let (x, y) = window.0.find(key).unwrap();
            window.0.pointer_move(x, y);
            window.0.secondary_down(x, y);
            window.0.secondary_up(x, y);
            window.draw();
            assert_eq!(window.0.state.row_menu.is_some(), opens);
        }
    }

    #[test]
    fn a_folder_counts_its_items_only_while_they_are_hidden() {
        let files = Files::new(&["castles/keep.nbt", "castles/old/tower.nbt", "hut.nbt"]);
        let mut window = files.window();
        window.open(&[&files.0]);
        assert_eq!(window.count("castles"), None);
        window.click("castles");
        assert_eq!(window.count("castles").as_deref(), Some("2"));
        assert!(window.0.find("castles/keep.nbt").is_none());
        window.click("castles");
        assert_eq!(window.count("castles"), None);
    }

    #[test]
    fn a_refresh_during_a_scan_finds_what_the_scan_missed() {
        let files = Files::new(&["one.nbt"]);
        let mut window = files.window();
        window.open(&[&files.0]);
        window.0.update(|s, _| s.rescan_library());
        // Long enough for the scan to read the folder. Its result waits for the next poll.
        std::thread::sleep(Duration::from_millis(100));
        std::fs::write(files.0.join("two.nbt"), []).unwrap();
        window.0.update(|s, _| s.rescan_library());
        window.wait(|s| s.library.count().total() == 2);
    }

    #[test]
    fn a_refresh_without_a_folder_notices_an_edited_sibling() {
        let files = Files::new(&["hut.nbt", "mill.nbt"]);
        let mill = files.0.join("mill.nbt");
        // Too big for a picture, so it is answered without a GPU.
        let big = std::fs::File::create(&mill).unwrap();
        big.set_len(64 * 1024 * 1024).unwrap();
        let mut window = files.window();
        window.open(&[&files.0.join("hut.nbt")]);
        window.draw();
        assert!(window.0.state.library.root().is_none());
        let waits = |s: &App| s.thumbnails.waiting().contains(&Source::File(mill.clone()));
        window.wait(|s| s.thumbnails.has_answer(&Source::File(mill.clone())));
        assert!(!waits(&window.0.state));

        big.set_len(0).unwrap();
        window.0.update(|s, _| s.rescan_library());
        window.wait(waits);
    }

    #[test]
    fn thumbnails_follow_the_rows_on_screen() {
        let names: Vec<String> = (0..200).map(|n| format!("{n:03}.nbt")).collect();
        let files = Files::new(&names.iter().map(String::as_str).collect::<Vec<_>>());
        let mut window = files.window();
        window.open(&[&files.0]);
        let wanted = |window: &mut Window| -> Vec<String> {
            window.draw();
            window.0.update(|s, tx| {
                s.poll(0.0, tx);
            });
            let waiting = window.0.state.thumbnails.waiting();
            waiting.iter().map(Source::title).collect()
        };
        let top = wanted(&mut window);
        assert_eq!(top[..3], ["000", "001", "002"]);
        assert!(top.len() < 60, "{top:?}");

        window.0.wheel(100.0, 400.0, -100.0 * ROW_HEIGHT);
        let middle = wanted(&mut window);
        assert_eq!(middle[..2], ["100", "101"]);
        assert!(middle.contains(&"099".into()) && !middle.contains(&"000".into()));

        window.click("library-filter-toggle");
        window.press(Key::Text("19".into()));
        let filtered = wanted(&mut window);
        assert_eq!(filtered.len(), 12);
        assert_eq!(filtered[..3], ["019", "119", "190"]);
    }
}
