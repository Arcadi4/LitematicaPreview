//! Shared pack controls for the preview and the pack pages.

use std::path::PathBuf;

use rune::{El, ScrollSpec, Tx, col, icon, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, Menu, MenuItem,
    MenuState, Placement, Popover, ProgressCircle, Spinner,
};

use crate::app::{App, Page};
use crate::icons::Icon;
use crate::modrinth::{self, DownloadError, Loader, Project};
use crate::shader_packs::ShaderPackLibrary;
use crate::texture_packs::{TexturePack, TexturePackLibrary};
use crate::view::replace;
use crate::viewer_ui::drop_overlay;
use crate::viewport::VIEWPORT;
use crate::{shader_packs_ui, texture_packs_ui};

const MENU_WIDTH: f32 = 500.0;
const PACK_ICON: f32 = 40.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PackKind {
    Texture,
    Shader,
}

type Section = (Option<fn() -> &'static str>, &'static [Project]);

impl PackKind {
    fn loader(self) -> Loader {
        match self {
            Self::Texture => Loader::Minecraft,
            Self::Shader => Loader::Iris,
        }
    }

    fn recommended(self) -> &'static [Section] {
        static TEXTURES: [Section; 2] = [
            (Some(|| t!("packs.recommended.add_ons")), &modrinth::ADD_ONS),
            (Some(|| t!("packs.recommended.full")), &modrinth::FULL_PACKS),
        ];
        static SHADERS: [Section; 1] = [(None, &modrinth::SHADER_PACKS)];
        match self {
            Self::Texture => &TEXTURES,
            Self::Shader => &SHADERS,
        }
    }

    fn projects(self) -> impl Iterator<Item = &'static Project> {
        self.recommended()
            .iter()
            .flat_map(|(_, projects)| *projects)
    }
}

#[derive(Default)]
pub(crate) struct PackUi {
    pub(crate) picker: MenuState,
    pub(crate) menu_open: bool,
    /// Imports under way, each of one or more files.
    importing: usize,
    downloads: Vec<Download>,
    /// Download errors by project ID, kept until the next attempt.
    failed: Vec<(&'static str, DownloadError)>,
    /// The icons of recommended projects, by ID.
    icons: Vec<(&'static str, rune::Image)>,
    /// Requests for icons under way.
    icon_requests: usize,
}

struct Download {
    /// The project's ID.
    id: &'static str,
    /// How much of the archive arrived. The app checks and imports it at 100.
    percent: Option<u8>,
}

/// The index at which a downloaded texture pack joins the stack: add-ons on top, and a full
/// pack above everything but the recommended add-ons that lead the stack.
fn place(packs: &[TexturePack], project: &Project) -> usize {
    let is_add_on = |id: &str| modrinth::ADD_ONS.iter().any(|add_on| add_on.id == id);
    if is_add_on(project.id) {
        return 0;
    }
    packs
        .iter()
        .position(|pack| !pack.project.as_deref().is_some_and(is_add_on))
        .unwrap_or(packs.len())
}

/// Both libraries, for a background task.
struct Libraries {
    textures: TexturePackLibrary,
    shaders: ShaderPackLibrary,
}

impl Libraries {
    fn add(
        &self,
        kind: PackKind,
        name: &str,
        bytes: &[u8],
        project: Option<&Project>,
    ) -> Result<(), String> {
        match kind {
            PackKind::Texture => match project {
                None => self.textures.import(name, bytes),
                Some(project) => self
                    .textures
                    .add(name, Some(project.id), bytes, |packs| place(packs, project)),
            }
            .map(drop),
            PackKind::Shader => {
                let validate = |bytes: &[u8]| shader_packs_ui::validate(name, bytes);
                self.shaders
                    .add(name, project.map(|project| project.id), bytes, validate)
                    .map(drop)
            }
        }
    }
}

impl App {
    pub(crate) fn optimizing_textures(&self) -> bool {
        self.texture_ui.importing > 0
            || self
                .texture_ui
                .downloads
                .iter()
                .any(|d| d.percent == Some(100))
    }

    fn pack_ui(&self, kind: PackKind) -> &PackUi {
        match kind {
            PackKind::Texture => &self.texture_ui,
            PackKind::Shader => &self.shader_ui.packs,
        }
    }

    pub(crate) fn pack_ui_mut(&mut self, kind: PackKind) -> &mut PackUi {
        match kind {
            PackKind::Texture => &mut self.texture_ui,
            PackKind::Shader => &mut self.shader_ui.packs,
        }
    }

    fn libraries(&self) -> Libraries {
        Libraries {
            textures: self.pack_library.clone(),
            shaders: self.shader_library.clone(),
        }
    }

    fn has_project(&self, kind: PackKind, id: &str) -> bool {
        match kind {
            PackKind::Texture => self
                .packs
                .iter()
                .any(|pack| pack.project.as_deref() == Some(id)),
            PackKind::Shader => self
                .shader_packs
                .packs
                .iter()
                .any(|pack| pack.project.as_deref() == Some(id)),
        }
    }

    fn show_pack_picker(&mut self, kind: PackKind, tx: &mut Tx) {
        let (title, filter) = match kind {
            PackKind::Texture => (t!("packs.import.textures"), t!("packs.import.texture_zip")),
            PackKind::Shader => (t!("packs.import.shaders"), t!("packs.import.shader_zip")),
        };
        tx.open_files(
            rune::FileDialogOptions {
                title: title.into(),
                ..Default::default()
            }
            .filter(filter, &["zip"]),
            move |s: &mut App, result, _| match result {
                Ok(Some(paths)) => s.import_packs(kind, paths),
                Ok(None) => (),
                Err(error) => s.notice = Some(error.to_string()),
            },
        );
    }

    /// Imports the ZIPs and opens everything else, as a drop on any other page does.
    pub(crate) fn drop_on_packs(&mut self, kind: PackKind, paths: Vec<PathBuf>) {
        let (packs, others): (Vec<_>, Vec<_>) = paths.into_iter().partition(|path| {
            path.extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"))
        });
        if !packs.is_empty() {
            self.import_packs(kind, packs);
        }
        if !others.is_empty() {
            self.open_paths(others);
        }
    }

    fn refresh_packs(&mut self, kind: PackKind) {
        match kind {
            PackKind::Texture => self.update_packs(TexturePackLibrary::state),
            PackKind::Shader => self.refresh_shader_packs(),
        }
    }

    /// A file that cannot be imported does not keep the others out.
    fn import_packs(&mut self, kind: PackKind, paths: Vec<PathBuf>) {
        self.pack_ui_mut(kind).importing += 1;
        let libraries = self.libraries();
        self.background(
            move || {
                let mut imported = false;
                let mut errors = Vec::new();
                for path in paths {
                    let name = path.file_stem().unwrap_or_default().to_string_lossy();
                    let bytes = match kind {
                        PackKind::Texture => crate::preview::read_resource_pack(&path, || Ok(()))
                            .map_err(|error| t!("packs.error.texture", name = name, error = error)),
                        PackKind::Shader => std::fs::read(&path).map_err(|error| {
                            t!("packs.error.read", path = path.display(), error = error)
                        }),
                    };
                    let added = bytes.and_then(|bytes| libraries.add(kind, &name, &bytes, None));
                    match added {
                        Ok(()) => imported = true,
                        Err(error) => errors.push(error),
                    }
                }
                Ok((imported, errors))
            },
            move |s, result, _| {
                s.pack_ui_mut(kind).importing -= 1;
                let (imported, errors) = result.unwrap_or_else(|error| (false, vec![error]));
                if imported {
                    s.refresh_packs(kind);
                }
                if !errors.is_empty() {
                    s.notice = Some(errors.join("\n"));
                }
            },
        );
    }

    fn download_pack(&mut self, kind: PackKind, project: &'static Project) {
        let ui = self.pack_ui_mut(kind);
        if ui
            .downloads
            .iter()
            .any(|download| download.id == project.id)
        {
            return;
        }
        ui.downloads.push(Download {
            id: project.id,
            percent: None,
        });
        ui.failed.retain(|(id, _)| *id != project.id);
        let libraries = self.libraries();
        let dispatch = self.dispatch.clone();
        let progress = move |percent| {
            if let Some(dispatch) = &dispatch {
                dispatch.update(move |s, _| s.set_download_progress(kind, project.id, percent));
            }
        };
        self.background(
            move || {
                let report = progress.clone();
                let download = project.download(kind.loader(), move |percent| {
                    if percent < 100 {
                        report(percent);
                    }
                });
                // Keep the cause so a failed recommendation follows language changes.
                Ok(download.and_then(|archive| {
                    // A download without a Content-Length never reports a percentage.
                    progress(100);
                    libraries
                        .add(kind, &archive.name, &archive.bytes, Some(project))
                        .map_err(DownloadError::Install)
                }))
            },
            move |s, result, _| {
                s.pack_ui_mut(kind)
                    .downloads
                    .retain(|download| download.id != project.id);
                match result.unwrap_or_else(|error| Err(DownloadError::Install(error))) {
                    Ok(()) => s.refresh_packs(kind),
                    Err(error) => {
                        let page = match kind {
                            PackKind::Texture => Page::TexturePacks,
                            PackKind::Shader => Page::ShaderPacks,
                        };
                        if s.page != page || !s.pack_ui(kind).menu_open {
                            s.notice = Some(t!(
                                "packs.error.not_added",
                                name = project.title,
                                error = error
                            ));
                        }
                        s.pack_ui_mut(kind).failed.push((project.id, error));
                    }
                }
            },
        );
    }

    fn set_download_progress(&mut self, kind: PackKind, id: &str, percent: u8) -> bool {
        let downloads = &mut self.pack_ui_mut(kind).downloads;
        let Some(download) = downloads.iter_mut().find(|download| download.id == id) else {
            return false;
        };
        download.percent = Some(percent);
        true
    }

    fn open_pack_menu(&mut self, kind: PackKind) {
        self.pack_ui_mut(kind).menu_open = true;
        self.request_icons(kind);
    }

    /// Asks for the icons that are missing. One that fails is asked for when the menu opens again.
    fn request_icons(&mut self, kind: PackKind) {
        let ui = self.pack_ui_mut(kind);
        if ui.icon_requests > 0 {
            return;
        }
        let missing: Vec<_> = kind
            .projects()
            .filter(|project| !ui.icons.iter().any(|(id, _)| *id == project.id))
            .collect();
        if missing.is_empty() {
            return;
        }
        ui.icon_requests += 1;
        self.background(
            move || modrinth::icon_urls(&missing),
            move |s, urls, _| {
                s.pack_ui_mut(kind).icon_requests -= 1;
                for (id, url) in urls.unwrap_or_default() {
                    s.request_icon(kind, id, url);
                }
            },
        );
    }

    fn request_icon(&mut self, kind: PackKind, id: &'static str, url: String) {
        self.pack_ui_mut(kind).icon_requests += 1;
        self.background(
            move || modrinth::icon(&url),
            move |s, bytes, _| {
                let images = s.images.as_ref();
                let image = images
                    .zip(bytes.ok())
                    .map(|(images, bytes)| images.load_scaled(bytes, PACK_ICON, 2.0));
                let ui = s.pack_ui_mut(kind);
                ui.icon_requests -= 1;
                ui.icons.extend(image.map(|image| (id, image)));
            },
        );
    }

    /// Escape dismisses the removal dialog or a Recommended menu before leaving the page.
    pub(crate) fn close_pack_menus(&mut self) -> bool {
        let mut closed = self.shader_ui.pending_removal.take().is_some();
        for kind in [PackKind::Texture, PackKind::Shader] {
            let ui = self.pack_ui_mut(kind);
            closed |= std::mem::take(&mut ui.menu_open);
        }
        closed
    }
}

/// The scrolling page keyed `key` around a column of `content`.
pub(crate) fn page(s: &App, kit: &Kit, key: &str, content: El, wrap: impl FnOnce(El) -> El) -> El {
    let scroll = col()
        .key(key)
        .w_full()
        .h_full()
        .min_h(0.0)
        .padding(16.0)
        .items_center()
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(content);
    col()
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(kit.scroll_bar(wrap(scroll)))
        .children(
            s.dropping
                .then(|| drop_overlay(kit, t!("packs.drop.title"), Some(t!("packs.drop.help")))),
        )
}

pub(crate) fn intro(kit: &Kit, copy: &str) -> El {
    text(copy)
        .font(kit.ty.small)
        .color(kit.c.text_muted)
        .wrap()
        .w_full()
}

pub(crate) fn card(kit: &Kit) -> El {
    row()
        .w_full()
        .min_h(44.0)
        .px(10.0)
        .py(6.0)
        .gap(8.0)
        .center_y()
        .radius(kit.radius.lg)
        .fill(kit.c.layer_01)
        .border(1.0, kit.c.border_base)
}

pub(crate) fn empty(kit: &Kit, key: &str, title: &str) -> El {
    col()
        .key(key)
        .transition(replace())
        .w_full()
        .padding(18.0)
        .gap(4.0)
        .center()
        .radius(kit.radius.lg)
        .fill(kit.c.layer_01)
        .border(1.0, kit.c.border_base)
        .child(text(title).font(kit.ty.ui_medium).color(kit.c.text_base))
        .child(
            text(t!("packs.empty.help"))
                .font(kit.ty.small)
                .color(kit.c.text_muted),
        )
}

pub(crate) fn remove_button(name: &str) -> IconButton {
    IconButton::new(Icon::Delete.glyph())
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .label(t!("packs.remove", name = name))
}

pub(crate) fn picker(s: &App, kit: &Kit, kind: PackKind, layers: &mut Vec<El>) -> El {
    let (key, label, manage, page) = match kind {
        PackKind::Texture => (
            "texture-picker",
            t!("packs.choose.textures"),
            t!("packs.manage.textures"),
            Page::TexturePacks,
        ),
        PackKind::Shader => (
            "shader-picker",
            t!("packs.choose.shaders"),
            t!("packs.manage.shaders"),
            Page::ShaderPacks,
        ),
    };
    let ui = s.pack_ui(kind);
    let trigger = IconButton::new(kit.glyph.chevron_up)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .label(label)
        .help(label)
        .expanded(ui.picker.is_open())
        .build(kit)
        .key(match kind {
            PackKind::Texture => "choose-textures",
            PackKind::Shader => "choose-shaders",
        });
    let mut menu = Menu::new(key)
        .label(label)
        .placement(Placement::TopEnd)
        .boundary(VIEWPORT)
        .max_width(288.0)
        .trigger(trigger)
        .open_state(&ui.picker, move |s: &mut App| {
            &mut s.pack_ui_mut(kind).picker
        });
    if ui.picker.is_open() {
        menu = match kind {
            PackKind::Texture => texture_packs_ui::picker_items(s, menu),
            PackKind::Shader => shader_packs_ui::picker_items(s, menu),
        };
        let importing = ui.importing > 0;
        menu = menu
            .separator()
            .item(
                MenuItem::new(match (kind, importing) {
                    (_, false) => t!("packs.import.zip"),
                    (PackKind::Texture, true) => t!("packs.optimizing_textures"),
                    (PackKind::Shader, true) => t!("packs.importing"),
                })
                .key(format!("{key}-import"))
                .icon(Icon::OpenFiles.glyph())
                .aria_disabled(importing || (kind == PackKind::Texture && s.pack_busy.is_some()))
                .on_select_tx(move |s: &mut App, tx| s.show_pack_picker(kind, tx)),
            )
            .item(
                MenuItem::new(manage)
                    .key(format!("{key}-manage"))
                    .icon(Icon::Settings.glyph())
                    .on_select(move |s: &mut App| s.open_page(page)),
            );
    }
    menu.build(kit, layers)
}

/// The menu goes to `layers`.
pub(crate) fn toolbar(s: &App, kit: &Kit, kind: PackKind, layers: &mut Vec<El>) -> El {
    let ui = s.pack_ui(kind);
    let status = match kind {
        PackKind::Texture if ui.importing > 0 || (!ui.menu_open && s.optimizing_textures()) => {
            Some(t!("packs.optimizing_textures"))
        }
        PackKind::Shader if ui.importing > 0 => Some(t!("packs.importing")),
        _ => None,
    };
    row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            Button::new(t!("packs.import.button"))
                .icon(Icon::OpenFiles.glyph())
                .on_press(move |s: &mut App, tx: &mut Tx| s.show_pack_picker(kind, tx))
                .build(kit)
                .key("import-pack"),
        )
        .child(recommended(s, kit, kind, layers))
        .children(status.map(|copy| {
            busy(kit, copy)
                .key("importing")
                .role("status")
                .transition(replace())
        }))
        .children((!ui.menu_open && !ui.failed.is_empty()).then(|| {
            let count = ui.failed.len();
            let message = if count == 1 {
                text(t!("packs.download.failed_one"))
            } else {
                text(t!("packs.download.failed_many", count = count))
            };
            message
                .key("failed-downloads")
                .role("status")
                .font(kit.ty.small)
                .color(kit.c.danger.fg)
                .wrap()
        }))
}

pub(crate) fn busy(kit: &Kit, copy: &str) -> El {
    row()
        .gap(6.0)
        .center_y()
        .child(Spinner::new().size(12.0).color(kit.c.icon_muted).build(kit))
        .child(text(copy).font(kit.ty.small).color(kit.c.text_muted))
}

pub(crate) fn done(kit: &Kit, copy: &str) -> El {
    row()
        .gap(6.0)
        .center_y()
        .child(
            icon(Icon::Checkmark.glyph(), 12.0)
                .color(kit.c.success.fg)
                .a11y_hidden(),
        )
        .child(text(copy).font(kit.ty.small).color(kit.c.text_muted))
}

fn recommended(s: &App, kit: &Kit, kind: PackKind, layers: &mut Vec<El>) -> El {
    let trigger = Button::new(t!("packs.recommended.button"))
        .icon(Icon::ArrowDownload.glyph())
        .trailing(
            icon(kit.glyph.chevron_down, 12.0)
                .color(kit.c.icon_muted)
                .a11y_hidden(),
        )
        .on_press(move |s: &mut App| {
            if !s.close_pack_menus() {
                s.open_pack_menu(kind);
            }
        })
        .build(kit)
        .key("recommended");
    let menu = Popover::new("recommended-packs").trigger(trigger);
    if !s.pack_ui(kind).menu_open {
        return menu.build_trigger(kit);
    }
    let mut list = col()
        .key("recommended-list")
        .w_full()
        .shrink()
        .min_h(0.0)
        // Keep the scroll bar clear of the buttons and their focus rings.
        .pr(12.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });
    for (title, projects) in kind.recommended() {
        if let Some(title) = title {
            list = list.child(
                text(title())
                    .role("heading")
                    .level(3)
                    .pt(8.0)
                    .font(kit.ty.small_medium)
                    .color(kit.c.text_muted),
            );
        }
        list = list.children(
            projects
                .iter()
                .map(|project| recommendation(s, kit, kind, project)),
        );
    }
    menu.open(true)
        .label(match kind {
            PackKind::Texture => t!("packs.recommended.textures"),
            PackKind::Shader => t!("packs.recommended.shaders"),
        })
        .placement(Placement::BottomStart)
        .width(MENU_WIDTH)
        .child(kit.scroll_bar(list))
        .child(
            text(t!("packs.recommended.disclaimer"))
                .pt(10.0)
                .font(kit.ty.caption())
                .color(kit.c.text_muted)
                .wrap(),
        )
        .on_close(|s: &mut App| {
            s.close_pack_menus();
        })
        .build(kit, layers)
}

fn pack_icon(s: &App, kit: &Kit, kind: PackKind, project: &Project) -> El {
    let icons = &s.pack_ui(kind).icons;
    let image = icons
        .iter()
        .find(|(id, image)| *id == project.id && image.error().is_none());
    let tile = row()
        .key("icon")
        .size(PACK_ICON, PACK_ICON)
        .center()
        .radius(kit.radius.md)
        .a11y_hidden();
    match image {
        Some((_, image)) => tile.pixels_fit(image.pixels(), rune::SurfaceFit::Fit),
        None => tile
            .fill(kit.c.layer_01)
            .child(icon(Icon::BoxMultiple.glyph(), 20.0).color(kit.c.icon_muted)),
    }
}

fn download_status(kit: &Kit, kind: PackKind, project: &Project, download: &Download) -> El {
    match download.percent {
        None => busy(kit, t!("packs.download.starting"))
            .key("busy")
            .role("status"),
        Some(100) if kind == PackKind::Texture => busy(kit, t!("packs.download.optimizing"))
            .key("optimizing")
            .role("status")
            .label(t!("packs.download.optimizing_name", name = project.title)),
        Some(100) => busy(kit, t!("packs.download.installing"))
            .key("installing")
            .role("status"),
        Some(percent) => row()
            .key("progress")
            .gap(6.0)
            .center_y()
            .child(
                ProgressCircle::new(f32::from(percent) / 100.0)
                    .size(16.0)
                    .color(kit.c.icon_base)
                    .label(t!("packs.download.downloading_name", name = project.title))
                    .build(kit),
            )
            .child(
                text(format!("{percent}%"))
                    .font(kit.ty.small)
                    .color(kit.c.text_muted)
                    // Keeps the circle in place as digits are added.
                    .w(30.0)
                    .a11y_hidden(),
            ),
    }
}

fn recommendation(s: &App, kit: &Kit, kind: PackKind, project: &'static Project) -> El {
    let ui = s.pack_ui(kind);
    let error = ui.failed.iter().find(|(id, _)| *id == project.id);
    let download = ui
        .downloads
        .iter()
        .find(|download| download.id == project.id);
    let status = if let Some(download) = download {
        download_status(kit, kind, project, download)
    } else if s.has_project(kind, project.id) {
        done(kit, t!("packs.download.installed"))
            .key("installed")
            .role("status")
            .label(t!("packs.download.installed_name", name = project.title))
    } else {
        let (action, label) = if error.is_some() {
            (
                t!("packs.download.retry"),
                t!("packs.download.retry_name", name = project.title),
            )
        } else {
            (
                t!("packs.download.button"),
                t!("packs.download.name", name = project.title),
            )
        };
        Button::new(action)
            .variant(ButtonVariant::Neutral)
            .control_size(ControlSize::Small)
            .on_press(move |s: &mut App| s.download_pack(kind, project))
            .build(kit)
            .key(format!("download-{}", project.id))
            .label(label)
    };
    row()
        .key(format!("recommended-{}", project.id))
        .w_full()
        .py(8.0)
        .gap(12.0)
        .center_y()
        .child(pack_icon(s, kit, kind, project))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(project.title)
                        .font(kit.ty.ui_medium)
                        .color(kit.c.text_base),
                )
                .child(
                    text((project.about)())
                        .font(kit.ty.small)
                        .color(kit.c.text_muted)
                        .wrap(),
                )
                .child(
                    text(format!("{} · {}", project.author, project.license))
                        .font(kit.ty.caption())
                        .color(kit.c.text_faint)
                        .wrap(),
                )
                .children(error.map(|(_, error)| {
                    text(t!(
                        "packs.error.not_added",
                        name = project.title,
                        error = error
                    ))
                    .key("error")
                    .role("alert")
                    .font(kit.ty.caption())
                    .color(kit.c.danger.fg)
                    .wrap_anywhere()
                })),
        )
        .child(
            IconButton::new(Icon::Globe.glyph())
                .variant(IconButtonVariant::GhostMuted)
                .control_size(ControlSize::Small)
                .label(t!("packs.recommended.open_name", name = project.title))
                .help(t!("packs.recommended.open"))
                .on_press(move |s: &mut App, tx: &mut Tx| {
                    if let Err(error) = tx.open_url(&project.page()) {
                        s.notice = Some(error.to_string());
                    }
                })
                .build(kit)
                .key("page"),
        )
        .child(row().w(104.0).justify_end().child(status))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_download_lands_where_it_can_be_seen() {
        let pack = |project: Option<&str>| TexturePack {
            id: String::new(),
            name: String::new(),
            project: project.map(str::to_owned),
            enabled: true,
        };
        let add_on = &modrinth::ADD_ONS[0];
        let full = &modrinth::FULL_PACKS[0];
        assert_eq!(place(&[], full), 0);
        let stack = [
            pack(Some(modrinth::ADD_ONS[1].id)),
            pack(None),
            pack(Some(modrinth::FULL_PACKS[1].id)),
        ];
        assert_eq!(place(&stack, add_on), 0);
        assert_eq!(place(&stack, full), 1, "above other packs, below add-ons");
        assert_eq!(place(&stack[..1], full), 1);
    }
}
