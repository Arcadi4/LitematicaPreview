//! The Texture Packs page.

use rune::{El, col, icon, row, text};
use rune_kit::{Kit, SortableItem, SortableList, SortableMove, Switch, watch_scroll_viewport};

use crate::app::App;
use crate::icons::Icon;
use crate::packs_ui::{self, PackKind};
use crate::preview;
use crate::texture_packs::{TexturePack, TexturePackLibrary, TexturePackState};

const PAGE: &str = "texture-packs";
const STACK: &str = "texture-pack-stack";

fn enabled(packs: &[TexturePack]) -> impl Iterator<Item = &str> {
    packs
        .iter()
        .filter(|pack| pack.enabled)
        .map(|pack| pack.id.as_str())
}

impl App {
    /// Shows the library after `update`, and builds the previews again if other packs are
    /// enabled now or in another order.
    pub(crate) fn update_packs(
        &mut self,
        update: impl FnOnce(&TexturePackLibrary) -> Result<TexturePackState, String>,
    ) {
        match update(&self.pack_library) {
            Ok(TexturePackState { packs }) => {
                let same = enabled(&packs).eq(enabled(&self.packs));
                self.packs = packs;
                if !same {
                    self.reload_previews();
                }
            }
            Err(error) => self.notice = Some(error),
        }
    }

    fn move_pack(&mut self, moved: &SortableMove) {
        let mut order: Vec<_> = self
            .packs
            .iter()
            .map(|pack| pack.id.clone())
            .filter(|id| *id != moved.item_id)
            .collect();
        order.insert(moved.to_index.min(order.len()), moved.item_id.clone());
        self.update_packs(|library| library.set_order(&order));
    }

    /// Enabling reads every enabled pack, which can take seconds.
    fn toggle_pack(&mut self, id: String, enabled: bool) {
        if self.pack_busy {
            return;
        }
        self.pack_busy = true;
        let library = self.pack_library.clone();
        self.background(
            move || {
                library
                    .set_enabled(&id, enabled, |layers| {
                        preview::validate_texture_library(layers, |layer| {
                            std::fs::read(&layer.path).map_err(|error| error.to_string())
                        })
                    })
                    .map(drop)
            },
            |s, result, _| {
                s.pack_busy = false;
                match result {
                    // The library may have changed since the task saved it.
                    Ok(()) => s.update_packs(TexturePackLibrary::state),
                    Err(error) => s.notice = Some(error),
                }
            },
        );
    }
}

/// The Recommended menu goes to `layers`.
pub(crate) fn view(s: &App, kit: &Kit, layers: &mut Vec<El>) -> El {
    let intro = if s.packs.is_empty() {
        "Texture packs replace the textures that come with the app."
    } else {
        "A pack covers the ones below it. Drag packs to change their order."
    };
    let content = col()
        .w_full()
        .max_w(640.0)
        .gap(12.0)
        .child(packs_ui::intro(kit, intro))
        .child(packs_ui::toolbar(s, kit, PackKind::Texture, layers));
    let content = if s.packs.is_empty() {
        content.child(packs_ui::empty(
            kit,
            "no-packs",
            "No texture packs installed",
        ))
    } else {
        content.child(
            col()
                .w_full()
                .gap(8.0)
                .child(stack(s, kit))
                .child(bundled(kit)),
        )
    };
    packs_ui::page(s, kit, PAGE, content, |scroll| {
        watch_scroll_viewport(scroll, STACK)
    })
}

fn stack(s: &App, kit: &Kit) -> El {
    let draggable = !s.pack_busy && s.packs.len() > 1;
    let items = s.packs.iter().map(|pack| {
        let (row_pack, kit, busy) = (pack.clone(), kit.clone(), s.pack_busy);
        SortableItem::with_handle(&pack.id, &pack.name, move |handle| {
            let grip = row()
                .size(20.0, 28.0)
                .center()
                .radius(kit.radius.sm)
                .label(format!("Reorder {}", row_pack.name))
                .child(
                    icon(Icon::ReorderDots.glyph(), 16.0)
                        .color(kit.c.icon_muted)
                        .a11y_hidden(),
                );
            pack_card(&kit, &row_pack, busy, handle.bind(grip))
        })
        .draggable(draggable)
    });
    SortableList::new(STACK)
        .label("Texture packs, highest priority first")
        .gap(8.0)
        .scroll_viewport_key(PAGE)
        .clamp_drag_to_viewport(true)
        .items(items)
        .state(&s.pack_order, |s: &mut App| &mut s.pack_order)
        .on_move(|s: &mut App, moved| s.move_pack(&moved))
        .build(kit)
}

fn pack_card(kit: &Kit, pack: &TexturePack, busy: bool, grip: El) -> El {
    let id = pack.id.clone();
    let removed = pack.id.clone();
    let enable = !pack.enabled;
    packs_ui::card(kit)
        .child(grip)
        .child(
            text(&pack.name)
                .font(kit.ty.ui)
                .color(if pack.enabled {
                    kit.c.text_base
                } else {
                    kit.c.text_muted
                })
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
        .child(
            Switch::new(pack.enabled)
                .label(format!("Use {}", pack.name))
                .hide_label()
                .disabled(busy)
                .on_toggle(move |s: &mut App| s.toggle_pack(id.clone(), enable))
                .build(kit),
        )
        .child(
            packs_ui::remove_button(&pack.name)
                .disabled(busy)
                .on_press(move |s: &mut App| s.update_packs(|library| library.remove(&removed)))
                .build(kit),
        )
}

/// The end of the stack, which cannot move or be turned off.
fn bundled(kit: &Kit) -> El {
    packs_ui::card(kit)
        .key("bundled-textures")
        .child(
            row().size(20.0, 28.0).center().child(
                icon(Icon::Cube.glyph(), 16.0)
                    .color(kit.c.icon_muted)
                    .a11y_hidden(),
            ),
        )
        .child(
            text("Minecraft textures")
                .font(kit.ty.ui)
                .color(kit.c.text_base)
                .grow(1.0),
        )
        .child(
            text("Used where no pack above has a texture")
                .font(kit.ty.small)
                .color(kit.c.text_muted),
        )
}
