//! What the Texture Packs and Shader Packs pages share: importing and the page around the
//! packs.

use std::path::PathBuf;

use rune::{El, ScrollSpec, Tx, col, icon, row, text};
use rune_kit::{Button, ControlSize, IconButton, IconButtonVariant, Kit, Spinner};

use crate::app::App;
use crate::icons::Icon;
use crate::shader_packs::ShaderPackLibrary;
use crate::texture_packs::TexturePackLibrary;
use crate::view::{drop_overlay, replace};
use crate::{preview, shader_packs_ui};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PackKind {
    Texture,
    Shader,
}

/// What a page keeps between frames for the controls above its packs.
#[derive(Default)]
pub(crate) struct PackUi {
    /// Imports under way, each of one or more files.
    importing: usize,
}

/// Both libraries, for a background task.
struct Libraries {
    textures: TexturePackLibrary,
    shaders: ShaderPackLibrary,
}

impl Libraries {
    /// Returns the ID of the new pack.
    fn import(&self, kind: PackKind, name: &str, bytes: &[u8]) -> Result<String, String> {
        match kind {
            PackKind::Texture => self
                .textures
                .import(name, bytes, |bytes| {
                    preview::validate_texture_pack(name, bytes)
                })
                .map(|pack| pack.id),
            PackKind::Shader => self
                .shaders
                .import(name, bytes, |bytes| shader_packs_ui::validate(name, bytes))
                .map(|pack| pack.id),
        }
    }
}

impl App {
    fn pack_ui(&self, kind: PackKind) -> &PackUi {
        match kind {
            PackKind::Texture => &self.texture_ui,
            PackKind::Shader => &self.shader_ui.packs,
        }
    }

    fn pack_ui_mut(&mut self, kind: PackKind) -> &mut PackUi {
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

    fn show_pack_picker(&mut self, kind: PackKind, tx: &mut Tx) {
        let (title, filter) = match kind {
            PackKind::Texture => ("Import Minecraft resource packs", "Resource pack ZIP"),
            PackKind::Shader => ("Import Minecraft shader packs", "Shader pack ZIP"),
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

    /// A file that cannot be imported does not keep the others out.
    fn import_packs(&mut self, kind: PackKind, paths: Vec<PathBuf>) {
        self.pack_ui_mut(kind).importing += 1;
        let libraries = self.libraries();
        self.background(
            move || {
                let mut newest = None;
                let mut errors = Vec::new();
                for path in paths {
                    let name = path.file_stem().unwrap_or_default().to_string_lossy();
                    let added = std::fs::read(&path)
                        .map_err(|error| format!("Could not read {}: {error}", path.display()))
                        .and_then(|bytes| libraries.import(kind, &name, &bytes));
                    match added {
                        Ok(id) => newest = Some(id),
                        Err(error) => errors.push(error),
                    }
                }
                Ok((newest, errors))
            },
            move |s, result, _| {
                s.pack_ui_mut(kind).importing -= 1;
                let (newest, errors) = result.unwrap_or_else(|error| (None, vec![error]));
                if let Some(id) = newest {
                    s.use_new_pack(kind, &id);
                }
                if !errors.is_empty() {
                    s.notice = Some(errors.join("\n"));
                }
            },
        );
    }

    /// Texture packs join the stack enabled. Only one shader pack draws, so the new one does.
    fn use_new_pack(&mut self, kind: PackKind, id: &str) {
        match kind {
            PackKind::Texture => self.update_packs(TexturePackLibrary::state),
            PackKind::Shader => {
                if self.update_shader_library(ShaderPackLibrary::state) {
                    self.choose_shader_pack(Some(id));
                }
            }
        }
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
        .child(wrap(scroll))
        .children(s.dropping.then(|| {
            drop_overlay(
                kit,
                "Drop packs to import them",
                "Each pack is one ZIP. Other files open in tabs.",
            )
        }))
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
            text("Import a ZIP, or drop one here.")
                .font(kit.ty.small)
                .color(kit.c.text_muted),
        )
}

pub(crate) fn remove_button(name: &str) -> IconButton {
    IconButton::new(Icon::Delete.glyph())
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .label(format!("Remove {name}"))
}

pub(crate) fn toolbar(s: &App, kit: &Kit, kind: PackKind) -> El {
    let importing = s.pack_ui(kind).importing > 0;
    row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            Button::new("Import…")
                .icon(Icon::OpenFiles.glyph())
                .on_press(move |s: &mut App, tx: &mut Tx| s.show_pack_picker(kind, tx))
                .build(kit)
                .key("import-pack"),
        )
        .children(importing.then(|| {
            busy(kit, "Importing…")
                .key("importing")
                .role("status")
                .transition(replace())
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
