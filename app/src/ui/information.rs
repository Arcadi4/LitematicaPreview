#[cfg(not(target_arch = "wasm32"))]
use litematica_viewer::Details;
use rune::{El, Tx, row, text};
use rune_kit::{ControlSize, IconButton, IconButtonVariant, Kit};

use crate::app::App;
use crate::ui::icons::Icon;
use crate::ui::materials_ui;
use crate::ui::viewport::{VIEWPORT, control_divider, viewport_overlay};
use litematica_viewer::materials::number;

#[derive(Default)]
pub(crate) struct Information {
    pub open: bool,
    pub technical: bool,
}

impl App {
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn details(&self) -> Option<&Details> {
        match &self.preview {
            crate::app::Preview::Ready(data) if !self.streaming() => data.details.as_deref(),
            _ => None,
        }
    }

    fn toggle_information(&mut self, tx: &mut Tx) {
        if self.close_information(tx) || self.details().is_none() {
            return;
        }
        self.close_materials(tx);
        self.information.open = true;
        tx.focus_when_shown("close-information", false);
    }

    pub(crate) fn close_information(&mut self, tx: &mut Tx) -> bool {
        if !self.information.open {
            return false;
        }
        self.information.open = false;
        tx.focus(VIEWPORT, false);
        true
    }
}

/// `streamed_blocks` stands in for the material total until the details arrive.
pub(crate) fn caption(s: &App, kit: &Kit, streamed_blocks: u64, show_dimensions: bool) -> El {
    let details = s.details();
    let blocks = details.map_or(streamed_blocks, |details| details.blocks);
    let blocks = t!("view.blocks", count = number(blocks));
    let stats = viewport_overlay(kit).shrink().min_w(0.0);
    #[cfg(target_arch = "wasm32")]
    let stats = stats.child(
        text(s.name().unwrap_or_default())
            .font(kit.ty.small_medium)
            .color(kit.c.text_base)
            .min_w(0.0)
            .shrink()
            .truncate(),
    );
    let mut stats = stats.child(materials_ui::block_count(s, kit, blocks));
    let Some(details) = details else {
        return stats.key("preview-metadata");
    };
    if show_dimensions {
        stats = stats.child(control_divider(kit)).child(
            text(crate::ui::information_ui::dimensions(details.dimensions()))
                .key("schematic-dimensions")
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .px(6.0)
                .min_w(0.0)
                .shrink()
                .help(t!("information.axes")),
        );
    }
    let open = s.information.open;
    row()
        .key("preview-metadata")
        .center_y()
        .shrink()
        .min_w(0.0)
        .gap(6.0)
        .child(stats)
        .child(
            viewport_overlay(kit).child(
                IconButton::new(Icon::Info.glyph())
                    .variant(IconButtonVariant::GhostMuted)
                    .control_size(ControlSize::Small)
                    .label(t!("information.title"))
                    .help(t!("information.title"))
                    .expanded(open)
                    .pressed(open)
                    .on_press(App::toggle_information)
                    .build(kit)
                    .key("toggle-information"),
            ),
        )
}
