use rune::{Cx, El, Tx, row, text};
use rune_kit::Kit;
use rune_kit::shell::{TabItem, TabOrientation, TabOverflow, TabStrip};

use crate::app::App;
use crate::ui::icons::Icon;
use crate::ui::viewport;

/// Rune Kit's tab pill radius, so the active tab's wash sits flush in its surface.
const TAB_RADIUS: f32 = 6.0;

fn tab_number(kit: &Kit, digits: String, active: bool) -> El {
    let surface = if active {
        rune_kit::over(kit.c.pressed, kit.c.bg_base)
    } else {
        kit.c.bg_base
    };
    // Rune lets long titles use the close button's space until hover or keyboard focus.
    row()
        .key("tab-number")
        .pin(None, Some(3.0), Some(6.0), Some(3.0))
        .pl(20.0)
        .pr(5.0)
        .center_y()
        .linear_gradient(
            std::f32::consts::FRAC_PI_2,
            [(0.0, surface.alpha(0.0)), (0.4, surface), (1.0, surface)],
        )
        .group_opacity(1.0, 0.0)
        .inert()
        .a11y_hidden()
        .child(
            text(digits)
                .font(kit.ty.caption().features("'tnum' 1"))
                .color(kit.alpha(kit.c.text_muted, 0.7)),
        )
}

pub(super) fn tabs(s: &App, cx: &mut Cx<App>, kit: &Kit) -> El {
    let active = s.active_tab().map(|tab| tab.tab_token.as_str());
    let (surface, edge) = (kit.c.bg_base, kit.c.border_muted);
    let primary = if cfg!(target_os = "macos") {
        "⌘"
    } else {
        "Ctrl"
    };
    let items = s.tabs.iter().enumerate().map(|(index, tab)| {
        let number = index + 1;
        let title = tab.title();
        let close_label = t!("view.tabs.close_named", number = number, title = &title);
        let mut item = TabItem::new(tab.tab_token.as_str(), title)
            .help_detail(tab.location())
            .close_label(close_label);
        item = if tab.world.is_some() {
            item.icon(Icon::Globe.glyph())
        } else if let Some(image) = s.thumbnails.get(&tab.source) {
            item.avatar(viewport::thumbnail(image, 16.0))
        } else {
            item.icon(Icon::Cube.glyph())
        };
        item.decorate(move |mut slot, _| {
            let digits = number.to_string();
            let selected = s.active == Some(tab.id);
            if number <= 8 {
                slot = slot
                    .help_row(t!("view.tabs.select"))
                    .help_keys([primary, &digits]);
            }
            if number == s.tabs.len() {
                slot = slot
                    .help_row(t!("view.tabs.select_last"))
                    .help_keys([primary, "9"]);
            }
            if selected {
                slot = slot
                    .help_row(t!("view.tabs.close"))
                    .help_keys([primary, "W"]);
            }
            slot.radius(TAB_RADIUS)
                .fill(surface)
                .border(1.0, edge)
                .clip_rounded(TAB_RADIUS)
                .child(tab_number(kit, digits, selected))
        })
    });
    TabStrip::new("tab-strip", TabOrientation::Horizontal)
        .tabs(items)
        .active(active)
        .viewport_width(cx.layout_size("tab-strip").map(|size| size[0]))
        .overflow(TabOverflow::ShrinkThenScroll {
            min_width: 120.0,
            max_width: 180.0,
            pinned_width: 36.0,
            fade_width: 16.0,
        })
        .gap(4.0)
        .row_height(28.0)
        .close_tab_stop(true)
        .fill(surface)
        .close_icon(Icon::Dismiss.glyph())
        .label(t!("view.tabs.open_previews"))
        .on_select(|s: &mut App, id: &str, tx: &mut Tx| {
            if let Ok(id) = id.parse::<u64>() {
                s.activate(id, tx);
                focus_selected_tab(s, tx);
            }
        })
        .on_close(|s: &mut App, id: &str, tx: &mut Tx| {
            if let Ok(id) = id.parse::<u64>() {
                s.close_tab(id, tx);
                focus_selected_tab(s, tx);
            }
        })
        .build(kit)
        .help(t!("view.tabs.next"))
        .help_keys(["Ctrl", "Tab"])
        .help_row(t!("view.tabs.previous"))
        .help_keys(["Ctrl", "Shift", "Tab"])
}

/// Override the viewport focus requested by activation only for keyboard use of the strip.
fn focus_selected_tab(s: &App, tx: &mut Tx) {
    if tx.by_keys()
        && let Some(id) = s.active
    {
        tx.focus(format!("t-{id}"), true);
    }
}
