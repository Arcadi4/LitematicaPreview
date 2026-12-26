//! The Texture Packs page.

use rune::{El, col, icon, row, text};
use rune_kit::{
    Kit, Menu, MenuItem, SortableItem, SortableList, SortableMove, Switch, watch_scroll_viewport,
};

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
    pub(crate) fn texture_packs_on(&self) -> bool {
        !self.textures_bypassed && enabled(&self.packs).next().is_some()
    }

    pub(crate) fn toggle_preview_textures(&mut self) {
        if self.pack_busy.is_some() {
            return;
        }
        if enabled(&self.packs).next().is_none() {
            self.texture_ui.picker.toggle();
            return;
        }
        // A pack can change the model bounds. Compare without fitting the camera again.
        if let Some(tab) = self.active_tab_mut()
            && tab.loaded
        {
            tab.interacted = true;
        }
        self.textures_bypassed = !self.textures_bypassed;
        self.reload_previews();
    }

    /// Editing the enabled stack ends a comparison, even if both views use bundled textures.
    pub(crate) fn update_packs(
        &mut self,
        update: impl FnOnce(&TexturePackLibrary) -> Result<TexturePackState, String>,
    ) {
        match update(&self.pack_library) {
            Ok(TexturePackState { packs }) => {
                let changed = enabled(&packs).ne(enabled(&self.packs));
                self.packs = packs;
                if changed {
                    let was_bypassed = std::mem::take(&mut self.textures_bypassed);
                    if !was_bypassed || self.texture_packs_on() {
                        self.reload_previews();
                    }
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
        if self.pack_busy.is_some() {
            return;
        }
        self.pack_busy = Some(id.clone());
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
                s.pack_busy = None;
                match result {
                    // The library may have changed since the task saved it.
                    Ok(()) => s.update_packs(TexturePackLibrary::state),
                    Err(error) => s.notice = Some(error),
                }
            },
        );
    }
}

pub(crate) fn picker_items(s: &App, mut menu: Menu) -> Menu {
    if s.packs.is_empty() {
        return menu.item(
            MenuItem::new("No texture packs installed")
                .key("texture-picker-empty")
                .aria_disabled(true),
        );
    }
    if s.textures_bypassed {
        menu = menu.group_label("Texture packs paused");
    }
    for pack in &s.packs {
        let id = pack.id.clone();
        let enable = !pack.enabled;
        let mut item = MenuItem::new(&pack.name)
            .key(format!("texture-picker-{id}"))
            .checked(pack.enabled)
            .aria_disabled(s.pack_busy.is_some());
        if s.pack_busy.as_ref() == Some(&id) {
            item = item.badge("Checking…");
        }
        menu = menu.item(item.on_select(move |s: &mut App| s.toggle_pack(id.clone(), enable)));
    }
    menu
}

/// The Recommended menu goes to `layers`.
pub(crate) fn view(s: &App, kit: &Kit, layers: &mut Vec<El>) -> El {
    let sortable = s.packs.len() > 1 && s.pack_busy.is_none();
    let intro = if sortable {
        "A pack covers the ones below it. Drag the handles to change the order."
    } else if s.packs.len() < 2 {
        "Texture packs replace the textures that come with the app."
    } else {
        "A pack covers the ones below it."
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
                .child(stack(s, kit, sortable))
                .child(bundled(kit)),
        )
    };
    packs_ui::page(s, kit, PAGE, content, |scroll| {
        watch_scroll_viewport(scroll, STACK)
    })
}

fn stack(s: &App, kit: &Kit, sortable: bool) -> El {
    let items = s.packs.iter().map(|pack| {
        if !sortable {
            let card = pack_card(kit, pack, s.pack_busy.as_deref(), None);
            return SortableItem::new(&pack.id, &pack.name, card).draggable(false);
        }
        let (row_pack, kit) = (pack.clone(), kit.clone());
        SortableItem::with_handle(&pack.id, &pack.name, move |handle| {
            let grip = row()
                .size(20.0, 28.0)
                .center()
                .radius(kit.radius.sm)
                .label(format!("Reorder {}", row_pack.name))
                .help("Press Space to pick up or drop a pack. Use the arrow keys to move it.")
                .child(
                    icon(Icon::ReorderDots.glyph(), 16.0)
                        .color(kit.c.icon_muted)
                        .a11y_hidden(),
                );
            pack_card(&kit, &row_pack, None, Some(handle.bind(grip)))
        })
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

fn pack_card(kit: &Kit, pack: &TexturePack, busy: Option<&str>, grip: Option<El>) -> El {
    let id = pack.id.clone();
    let removed = pack.id.clone();
    let enable = !pack.enabled;
    packs_ui::card(kit)
        .children(grip)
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
        .children((busy == Some(pack.id.as_str())).then(|| {
            packs_ui::busy(kit, "Checking…")
                .key("checking")
                .role("status")
                .label(format!("Checking {}", pack.name))
        }))
        .child(
            Switch::new(pack.enabled)
                .label(format!("Use {}", pack.name))
                .hide_label()
                .disabled(busy.is_some())
                .on_toggle(move |s: &mut App| s.toggle_pack(id.clone(), enable))
                .build(kit),
        )
        .child(
            packs_ui::remove_button(&pack.name)
                .disabled(busy.is_some())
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
