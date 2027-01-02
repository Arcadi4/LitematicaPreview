#[cfg(target_arch = "wasm32")]
use std::collections::HashMap;
use std::fmt::Write;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

use litematica_viewer::materials::{self, Column, MaterialList, stacks};
use rune::{Image, TextEdit, Tx};

use crate::app::App;
#[cfg(not(target_arch = "wasm32"))]
use crate::app::Preview;
use crate::ui::material_assets;
use crate::ui::viewport::VIEWPORT;
#[cfg(target_arch = "wasm32")]
use crate::web::wire::MaterialRow;

pub(crate) type Material = materials::Material<Image>;

fn material(id: String, count: u64, icon: Option<Image>) -> Material {
    Material {
        name: material_assets::display_name(&id),
        id,
        count,
        icon,
    }
}

enum Load {
    Idle,
    #[cfg(not(target_arch = "wasm32"))]
    Loading(Arc<()>),
    #[cfg(target_arch = "wasm32")]
    Loading {
        textured: bool,
    },
    /// Counts arrived before the vanilla pack. Keep them usable during the upgrade.
    #[cfg(target_arch = "wasm32")]
    Colors,
    Ready,
    Failed(String),
}

pub(crate) struct Materials {
    pub open: bool,
    pub search: TextEdit,
    pub list: MaterialList<Image>,
    load: Load,
}

impl Default for Materials {
    fn default() -> Self {
        Self {
            open: false,
            search: TextEdit::new(""),
            list: MaterialList::default(),
            load: Load::Idle,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn prepare(counts: Vec<(String, u64)>) -> Vec<Material> {
    counts
        .into_iter()
        .map(|(id, count)| {
            let icon = material_assets::thumbnail(&id);
            material(id, count, icon)
        })
        .collect()
}

impl Materials {
    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn from_counts(counts: Vec<(String, u64)>) -> Self {
        let mut list = Self {
            open: true,
            ..Self::default()
        };
        list.populate(prepare(counts));
        list
    }

    fn populate(&mut self, rows: Vec<Material>) {
        self.load = Load::Ready;
        self.list.populate(rows, &self.search.text);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn finish(&mut self, request: &Arc<()>, result: Result<Vec<Material>, String>) {
        if matches!(&self.load, Load::Loading(active) if Arc::ptr_eq(active, request)) {
            match result {
                Ok(rows) => self.populate(rows),
                Err(error) => self.load = Load::Failed(error),
            }
        }
    }

    pub(crate) fn loading(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            matches!(self.load, Load::Loading(_))
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.list.types() == 0
                && (matches!(self.load, Load::Loading { .. })
                    || self.open && matches!(self.load, Load::Idle))
        }
    }

    pub(crate) fn error(&self) -> Option<&str> {
        match &self.load {
            Load::Failed(message) => Some(message),
            _ => None,
        }
    }

    pub(crate) fn sort_by(&mut self, column: Column) {
        self.list.sort_by(column, &self.search.text);
    }

    pub(crate) fn filter(&mut self) {
        self.list.filter(&self.search.text);
    }

    pub(crate) fn tsv(&self) -> String {
        let mut text = format!(
            "{}\tID\t{}\t{}",
            t!("materials.material"),
            t!("materials.count"),
            t!("materials.stacks")
        );
        for row in self.list.rows() {
            write!(
                text,
                "\n{}\t{}\t{}\t{}",
                row.name,
                row.id,
                row.count,
                stacks(row.count)
            )
            .unwrap();
        }
        text
    }
}

#[cfg(target_arch = "wasm32")]
impl Materials {
    /// Starting a mesh supersedes the worker's current request, not its document.
    pub(crate) fn interrupt(&mut self) {
        if matches!(self.load, Load::Loading { .. }) {
            self.load = if self.list.types() == 0 {
                Load::Idle
            } else {
                Load::Colors
            };
        }
    }

    pub(crate) fn begin(&mut self, textured: bool) -> bool {
        if !self.open {
            return false;
        }
        match self.load {
            Load::Idle => {}
            Load::Colors if textured => {}
            _ => return false,
        }
        self.load = Load::Loading { textured };
        true
    }

    pub(crate) fn finish(&mut self, result: Result<Vec<MaterialRow>, String>) {
        let Load::Loading { textured } = self.load else {
            return;
        };
        let rows = match result {
            Ok(rows) => rows,
            Err(error) => {
                self.load = if self.list.types() == 0 {
                    Load::Failed(error)
                } else {
                    Load::Colors
                };
                return;
            }
        };
        if self.list.types() != 0 {
            // Only the icons changed. Preserve the sorted rows and filtered indices.
            let icons: HashMap<_, _> = rows
                .iter()
                .filter_map(|row| Some((row.id.as_str(), row.icon.as_deref()?)))
                .collect();
            for (id, icon) in self.list.icons_mut() {
                *icon = icons.get(id).copied().map(material_assets::thumbnail_image);
            }
            self.load = Load::Ready;
            return;
        }
        self.populate(
            rows.into_iter()
                .map(|row| {
                    let icon = row.icon.as_deref().map(material_assets::thumbnail_image);
                    material(row.id, row.count, icon)
                })
                .collect(),
        );
        if !textured && self.list.types() != 0 {
            self.load = Load::Colors;
        }
    }
}

impl App {
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn materials_available(&self) -> bool {
        !self.streaming() && matches!(self.preview, Preview::Ready(_))
    }

    pub(crate) fn toggle_materials(&mut self, tx: &mut Tx) {
        if self.close_materials(tx) || !self.materials_available() {
            return;
        }
        self.close_information(tx);
        #[cfg(not(target_arch = "wasm32"))]
        if matches!(self.materials.load, Load::Idle | Load::Failed(_)) {
            let Preview::Ready(metadata) = &self.preview else {
                return;
            };
            let counts = Arc::clone(&metadata.counts);
            let request = Arc::new(());
            let reply = request.clone();
            self.background(
                move || Ok(prepare(Arc::unwrap_or_clone(counts))),
                move |s, result, _| s.materials.finish(&reply, result),
            );
            // A missing dispatcher or failed thread spawn drops the reply immediately.
            self.materials.load = if Arc::strong_count(&request) == 1 {
                Load::Failed(t!("materials.start_failed").into())
            } else {
                Load::Loading(request)
            };
        }
        self.materials.open = true;
        tx.focus_when_shown("materials-search", false);
        #[cfg(target_arch = "wasm32")]
        {
            if matches!(self.materials.load, Load::Failed(_)) {
                self.materials.load = Load::Idle;
            }
            self.request_materials();
        }
    }

    pub(crate) fn close_materials(&mut self, tx: &mut Tx) -> bool {
        if !self.materials.open {
            return false;
        }
        self.materials.open = false;
        tx.focus(VIEWPORT, false);
        true
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    fn counts() -> Vec<(String, u64)> {
        vec![
            ("minecraft:stone".into(), 9),
            ("minecraft:stone_bricks".into(), 1_030),
            ("minecraft:dirt".into(), 9),
            ("minecraft:glass".into(), 128),
        ]
    }

    fn names(list: &Materials) -> Vec<&str> {
        list.list.rows().map(|row| row.name.as_str()).collect()
    }

    #[test]
    fn copying_respects_filtered_order_but_totals_cover_the_whole_preview() {
        let mut list = Materials::from_counts(counts());
        list.search = TextEdit::new(" StOnE Br ");
        list.filter();
        assert_eq!(names(&list), ["Stone Bricks"]);
        list.search = TextEdit::new("CRAFT:STONE");
        list.filter();
        list.sort_by(Column::Count);
        assert_eq!(list.list.total(), 1_176);
        assert_eq!(list.list.types(), 4);
        assert_eq!(
            list.tsv(),
            "Material\tID\tCount\tStacks\nStone\tminecraft:stone\t9\t0 + 9\nStone Bricks\tminecraft:stone_bricks\t1030\t16 + 6"
        );
        list.search = TextEdit::new("");
        list.filter();
        assert_eq!(names(&list), ["Dirt", "Stone", "Glass", "Stone Bricks"]);
    }

    #[test]
    fn late_reply_cannot_replace_a_new_previews_filtered_results() {
        let old = Arc::new(());
        let current = Arc::new(());
        let mut list = Materials {
            load: Load::Loading(current.clone()),
            search: TextEdit::new("glass"),
            ..Materials::default()
        };
        list.finish(&old, Err("File changed".into()));
        assert!(list.loading());
        list.finish(&current, Ok(prepare(counts())));
        assert_eq!(names(&list), ["Glass"]);
        assert!(!list.open);
    }
}
