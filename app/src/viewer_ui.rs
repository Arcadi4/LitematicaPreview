use litematica_preview_core::Liquid;
use rune::{Cx, El, Spring, SpringPair, Transition, col, el, icon, text};
use rune_kit::{Kit, Menu, MenuItem};

use crate::app::App;
use crate::icons::Icon;
use crate::layer_rail::section_rail;
use crate::section::HiddenLiquids;
use crate::viewport::{CAPTION_INSET, SCENE_EFFECT};

pub(crate) const WELCOME_EMBLEM: &str = "welcome-emblem";

pub(crate) fn welcome_emblem(s: &App) -> El {
    // Leave room for the glass shadow without shifting the welcome layout.
    let emblem = rune::effect(SCENE_EFFECT)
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
    el().size(56.0, 56.0).child(emblem)
}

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

pub(crate) fn toast_right(cx: &Cx<App>, inset: f32) -> f32 {
    if let Some((left, bottom)) = cx.layout_with("section-rail", |r| (r[0], r[1] + r[3]))
        && let Some(top) = cx.layout_with("toast-region", |r| r[1])
        && top < bottom + CAPTION_INSET
    {
        return cx.window_width() - left + CAPTION_INSET;
    }
    inset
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
