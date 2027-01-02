pub(crate) mod confirm;
pub(crate) mod lighting;
pub(crate) mod recommendations;
pub(crate) mod shader;

use litematica_preview_core::Liquid;
use rune::{
    Align, Cx, Effect, El, Spring, SpringPair, Stagger, TextStyle, Transition, Tx, col, el, icon,
    text,
};
use rune_kit::{ControlSize, IconButton, IconButtonVariant, Kit, Menu, MenuItem, Placement};

use crate::app::App;
use crate::formats;
use crate::ui::icons::Icon;
use crate::ui::layer_rail::section_rail;
use crate::ui::viewport::{CAPTION_INSET, SCENE_EFFECT, VIEWPORT};
use litematica_viewer::HiddenLiquids;

pub(crate) const WELCOME_EMBLEM: &str = "welcome-emblem";

impl App {
    /// Copies `text` and reports the outcome in place of the current notice.
    pub(crate) fn copy_text(
        tx: &mut Tx,
        text: String,
        copied: rune_i18n::Key,
        failed: fn(String) -> String,
    ) {
        tx.copy_then(text, move |s: &mut App, result, _| {
            let error = result.err().map(|error| failed(error.to_string()));
            #[cfg(target_arch = "wasm32")]
            s.copy_result(copied, error);
            #[cfg(not(target_arch = "wasm32"))]
            {
                s.notice = Some(error.unwrap_or_else(|| litematica_i18n::text(copied).into()));
            }
        });
    }
}

fn instant_exit(enter: Transition) -> Transition {
    Transition {
        insertion: enter.insertion,
        removal: Effect::IDENTITY,
        pop_layout: enter.pop_layout,
        springs: SpringPair::new(enter.springs.enter, Spring::NONE),
    }
}

pub(crate) fn page_transition() -> Transition {
    instant_exit(Transition::opacity().springs(SpringPair::new(
        Spring::new(0.2, 0.0),
        Spring::new(0.16, 0.0),
    )))
}

fn reveal() -> Transition {
    Transition::offset(0.0, 10.0).combined(Transition::opacity())
}

pub(crate) fn replace() -> Transition {
    instant_exit(reveal())
}

pub(crate) fn welcome_content(
    s: &App,
    kit: &Kit,
    hint: &str,
    actions: El,
    examples: El,
    ready: bool,
) -> El {
    let stagger = Stagger::new(0.05);
    let enter = |item: El, index| {
        if !ready {
            // Rune skips first-frame transitions. Reserve the final layout around the live emblem.
            return item
                .key(format!("initial-{index}"))
                .layer_opacity(0.0)
                .a11y_hidden()
                .inert();
        }
        item.transition(reveal())
            .enter_delay(stagger.delay(index, 5))
    };
    let title = col()
        .w_full()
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
            text(hint)
                .font(kit.ty.ui)
                .color(kit.c.text_muted)
                .align(Align::Center)
                .wrap(),
        );
    let extensions = text(formats::EXTENSIONS.join("    "))
        .font(kit.ty.small)
        .color(kit.c.text_muted)
        .align(Align::Center)
        .wrap();
    col()
        .w_full()
        .items_center()
        .gap(20.0)
        // The emblem and preview must never occupy the same compositor slot together.
        .child(welcome_emblem(s).transition(replace()))
        .child(enter(title, 1))
        .child(enter(actions, 2))
        .child(enter(extensions, 3))
        .child(enter(examples, 4))
}

fn welcome_emblem(s: &App) -> El {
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
    Transition::opacity().springs(SpringPair::new(
        Spring::new(0.14, 0.0),
        Spring::new(0.10, 0.0),
    ))
}

pub(crate) fn caption(content: El) -> El {
    content
        .shrink()
        .min_w(0.0)
        .transition(instant_exit(overlay_fade()))
        .instant_changes()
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
    col()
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
        .children(detail.map(|line| text(line).font(kit.ty.small).color(kit.c.text_muted)))
        .transition(overlay_fade())
}

pub(crate) fn view_options(
    s: &App,
    kit: &Kit,
    layers: &mut Vec<El>,
    hidden: HiddenLiquids,
    toggle: fn(&mut App, Liquid),
    extra: impl FnOnce(Menu) -> Menu,
) -> El {
    let trigger = IconButton::new(Icon::Eye.glyph())
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .label(t!("view.options.title"))
        .help(t!("view.options.choose"))
        .expanded(s.view_menu.is_open())
        .pressed(hidden.any())
        .build(kit);
    let mut menu = Menu::new("view-options")
        .label(t!("view.options.title"))
        .placement(Placement::TopEnd)
        .boundary(VIEWPORT)
        .trigger(trigger)
        .open_state(&s.view_menu, |s: &mut App| &mut s.view_menu);
    if !s.view_menu.is_open() {
        return menu.build(kit, layers);
    }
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
    extra(menu).build(kit, layers)
}
