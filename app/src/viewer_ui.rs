use litematica_preview_core::Liquid;
use rune::{Cx, El, Spring, SpringPair, Transition, col, icon, text};
use rune_kit::{Kit, Menu, MenuItem};

use crate::app::App;
use crate::icons::Icon;
use crate::layer_rail::section_rail;
use crate::section::HiddenLiquids;
use crate::viewport::CAPTION_INSET;

pub(crate) fn stage_rail(s: &App, cx: &Cx<App>, kit: &Kit) -> Option<El> {
    let stage = cx.layout_with("preview", |r| (r[1], r[3]));
    let header_bottom = cx.layout_with("preview-header", |r| r[1] + r[3]);
    let footer_top = cx.layout_with("preview-footer", |r| r[1]);
    let (y, height) = stage?;
    let top = header_bottom? - y + CAPTION_INSET;
    let bottom = y + height - footer_top? + CAPTION_INSET;
    section_rail(s, kit, height, top, bottom)
}

pub(crate) fn overlay_fade() -> Transition {
    let fade = Transition::opacity();
    if cfg!(target_arch = "wasm32") {
        fade
    } else {
        fade.springs(SpringPair::new(
            Spring::new(0.14, 0.0),
            Spring::new(0.10, 0.0),
        ))
    }
}

pub(crate) fn toast_entry(toast: El) -> El {
    toast.transition(overlay_fade()).animated_changes()
}

pub(crate) fn drop_overlay(kit: &Kit, title: &str, detail: Option<&str>) -> El {
    let overlay = col()
        .key("drop-overlay")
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
        .child(text(title).font(kit.ty.body_medium).color(kit.c.text_base))
        .children(detail.map(|line| text(line).font(kit.ty.small).color(kit.c.text_muted)));
    #[cfg(not(target_arch = "wasm32"))]
    let overlay = overlay.transition(overlay_fade());
    overlay
}

pub(crate) fn liquid_items(
    mut menu: Menu,
    hidden: HiddenLiquids,
    toggle: fn(&mut App, Liquid),
) -> Menu {
    for (key, label, liquid) in [
        ("hide-water", t!("view.options.hide_water"), Liquid::Water),
        ("hide-lava", t!("view.options.hide_lava"), Liquid::Lava),
    ] {
        menu = menu.item(
            MenuItem::new(label)
                .key(key)
                .checked(hidden.hides(liquid))
                .close_on_select(false)
                .on_select(move |s: &mut App| toggle(s, liquid)),
        );
    }
    menu
}
