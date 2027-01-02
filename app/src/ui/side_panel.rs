//! The panel beside the viewport that holds the materials or the schematic's information.

use rune::{El, Key, Tx, col, el, row, text};
use rune_kit::{ControlSize, Divider, IconButton, IconButtonVariant, Kit};

use crate::app::App;
use crate::ui::icons::Icon;
use crate::ui::motion;

pub(crate) const PANEL_WIDTH: f32 = 332.0;

pub(crate) struct SidePanel {
    pub key: &'static str,
    pub title: &'static str,
    pub max_height: f32,
    pub close_key: &'static str,
    pub close_label: &'static str,
    pub close: fn(&mut App, &mut Tx) -> bool,
}

impl SidePanel {
    /// The frame and header, with `detail` beside the title. The caller adds the body.
    pub(crate) fn build(self, kit: &Kit, detail: Option<String>) -> El {
        let close = self.close;
        let header = row()
            .h(44.0)
            .pl(16.0)
            .pr(10.0)
            .gap(8.0)
            .center_y()
            .child(
                text(self.title)
                    .role("heading")
                    .level(2)
                    .min_w(0.0)
                    .shrink()
                    .truncate()
                    .font(kit.ty.body_medium)
                    .color(kit.c.text_base),
            )
            .children(detail.map(|detail| text(detail).font(kit.ty.small).color(kit.c.text_muted)))
            .child(el().grow(1.0))
            .child(
                IconButton::new(Icon::Dismiss.glyph())
                    .variant(IconButtonVariant::GhostMuted)
                    .control_size(ControlSize::Small)
                    .label(self.close_label)
                    .help(self.close_label)
                    .on_press(move |s: &mut App, tx: &mut Tx| {
                        close(s, tx);
                    })
                    .build(kit)
                    .key(self.close_key),
            );
        col()
            .key(self.key)
            .transition(motion::surface())
            .role("region")
            .label(self.title)
            .w(PANEL_WIDTH)
            .max_w_full()
            .max_h(self.max_height)
            .shrink()
            .min_w(0.0)
            .min_h(0.0)
            .radius(kit.radius.lg)
            .fill(kit.c.bg_base)
            .border(1.0, kit.c.border_base)
            .hit()
            .on_key_preview(move |s: &mut App, event, tx| {
                matches!(event.key, Key::Escape) && close(s, tx)
            })
            .child(header)
    }
}

pub(crate) fn divider(kit: &Kit) -> El {
    el().px(14.0).child(Divider::horizontal().build(kit))
}
