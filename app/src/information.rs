use litematica_preview_core::DecodedSchematic;
use rune::{El, Tx, row, text};
use rune_kit::{ControlSize, IconButton, IconButtonVariant, Kit};
use serde::{Deserialize, Serialize};

use crate::app::App;
use crate::icons::Icon;
use crate::materials::number;
use crate::materials_ui;
use crate::viewport::{VIEWPORT, control_divider, viewport_overlay};

#[derive(Default)]
pub(crate) struct Information {
    pub open: bool,
    pub technical: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct Details {
    pub name: Option<String>,
    pub author: Option<String>,
    pub description: Option<String>,
    pub created_ms: Option<i64>,
    pub modified_ms: Option<i64>,
    pub data_version: Option<i32>,
    pub format_version: Option<i32>,
    pub format: String,
    pub dimensions: Option<[i32; 3]>,
    pub occupied: [i32; 3],
    pub origin: [i32; 3],
    pub file_bytes: u64,
    pub region_count: Option<u64>,
    pub entity_count: u64,
    pub blocks: u64,
    pub block_types: Option<usize>,
    pub block_entities: u64,
    pub triangles: u64,
    pub textures: u32,
    pub geometry_bytes: u64,
}

impl Details {
    /// `counts` are the material counts, so that both panels report the same totals.
    pub(crate) fn new(
        source: &DecodedSchematic,
        file_bytes: usize,
        counts: &[(String, u64)],
    ) -> Self {
        let meta = source.metadata();
        Self {
            name: meta.name.clone(),
            author: meta.author.clone(),
            description: meta.description.clone(),
            created_ms: meta.created_ms,
            modified_ms: meta.modified_ms,
            data_version: meta.data_version,
            format_version: meta.format_version,
            format: meta.format.into(),
            dimensions: meta.dimensions,
            occupied: source.content_dimensions().into(),
            origin: source.content_origin().into(),
            file_bytes: file_bytes as u64,
            region_count: meta.region_count,
            entity_count: meta.entity_count,
            blocks: counts.iter().map(|(_, count)| count).sum(),
            block_types: Some(counts.len()),
            block_entities: source.block_entity_count() as u64,
            ..Self::default()
        }
    }

    pub(crate) fn dimensions(&self) -> [i32; 3] {
        self.dimensions.unwrap_or(self.occupied)
    }

    // Java releases only (misode/mcmeta versions and PrismarineJS protocolVersions).
    pub(crate) fn minecraft_version(&self) -> Option<&'static str> {
        Some(match self.data_version? {
            169 => "1.9",
            175 => "1.9.1",
            176 => "1.9.2",
            183 => "1.9.3",
            184 => "1.9.4",
            510 => "1.10",
            511 => "1.10.1",
            512 => "1.10.2",
            819 => "1.11",
            921 => "1.11.1",
            922 => "1.11.2",
            1139 => "1.12",
            1241 => "1.12.1",
            1343 => "1.12.2",
            1519 => "1.13",
            1628 => "1.13.1",
            1631 => "1.13.2",
            1952 => "1.14",
            1957 => "1.14.1",
            1963 => "1.14.2",
            1968 => "1.14.3",
            1976 => "1.14.4",
            2225 => "1.15",
            2227 => "1.15.1",
            2230 => "1.15.2",
            2566 => "1.16",
            2567 => "1.16.1",
            2578 => "1.16.2",
            2580 => "1.16.3",
            2584 => "1.16.4",
            2586 => "1.16.5",
            2724 => "1.17",
            2730 => "1.17.1",
            2860 => "1.18",
            2865 => "1.18.1",
            2975 => "1.18.2",
            3105 => "1.19",
            3117 => "1.19.1",
            3120 => "1.19.2",
            3218 => "1.19.3",
            3337 => "1.19.4",
            3463 => "1.20",
            3465 => "1.20.1",
            3578 => "1.20.2",
            3698 => "1.20.3",
            3700 => "1.20.4",
            3837 => "1.20.5",
            3839 => "1.20.6",
            3953 => "1.21",
            3955 => "1.21.1",
            4080 => "1.21.2",
            4082 => "1.21.3",
            4189 => "1.21.4",
            4325 => "1.21.5",
            4435 => "1.21.6",
            4438 => "1.21.7",
            4440 => "1.21.8",
            4554 => "1.21.9",
            4556 => "1.21.10",
            4671 => "1.21.11",
            4786 => "26.1",
            4788 => "26.1.1",
            4790 => "26.1.2",
            4903 => "26.2",
            5023 => "26.3",
            5136 => "26.4",
            5141 => "26.4.1",
            _ => return None,
        })
    }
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
            text(crate::information_ui::dimensions(details.dimensions()))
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
