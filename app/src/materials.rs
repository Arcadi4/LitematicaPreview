use std::fmt::Write;
use std::sync::Arc;

use rune::{Image, TextEdit, Tx};

use crate::app::{App, Preview, source_version};
use crate::viewport::VIEWPORT;
use crate::{material_assets, material_counts};

pub(crate) struct Material {
    pub id: String,
    pub name: String,
    pub count: u64,
    pub icon: Option<Image>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Column {
    Material,
    Count,
    Stacks,
}

enum Load {
    Idle,
    Loading(Arc<()>),
    Ready,
    Failed(String),
}

pub(crate) struct Materials {
    pub open: bool,
    pub search: TextEdit,
    pub sort: Column,
    pub descending: bool,
    load: Load,
    all: Vec<Material>,
    visible: Vec<usize>,
    total: u64,
}

impl Default for Materials {
    fn default() -> Self {
        Self {
            open: false,
            search: TextEdit::new(""),
            sort: Column::Count,
            descending: true,
            load: Load::Idle,
            all: Vec::new(),
            visible: Vec::new(),
            total: 0,
        }
    }
}

fn prepare(counts: Vec<(String, u64)>) -> Vec<Material> {
    counts
        .into_iter()
        .map(|(id, count)| Material {
            name: material_assets::display_name(&id),
            icon: material_assets::thumbnail(&id),
            id,
            count,
        })
        .collect()
}

impl Materials {
    #[cfg(test)]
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
        self.total = rows.iter().map(|row| row.count).sum();
        self.all = rows;
        self.sort_rows();
    }

    fn finish(&mut self, request: &Arc<()>, result: Result<Vec<Material>, String>) {
        if matches!(&self.load, Load::Loading(active) if Arc::ptr_eq(active, request)) {
            match result {
                Ok(rows) => self.populate(rows),
                Err(error) => self.load = Load::Failed(error),
            }
        }
    }

    pub(crate) fn rows(&self) -> impl ExactSizeIterator<Item = &Material> {
        self.visible.iter().map(|&index| &self.all[index])
    }

    pub(crate) fn total(&self) -> u64 {
        self.total
    }

    pub(crate) fn types(&self) -> usize {
        self.all.len()
    }

    pub(crate) fn loading(&self) -> bool {
        matches!(self.load, Load::Loading(_))
    }

    pub(crate) fn error(&self) -> Option<&str> {
        match &self.load {
            Load::Failed(message) => Some(message),
            _ => None,
        }
    }

    pub(crate) fn sort_by(&mut self, column: Column) {
        self.descending = if self.sort == column {
            !self.descending
        } else {
            column != Column::Material
        };
        self.sort = column;
        self.sort_rows();
    }

    fn sort_rows(&mut self) {
        self.all.sort_unstable_by(|a, b| {
            let order = match self.sort {
                Column::Material => a.name.cmp(&b.name),
                Column::Count | Column::Stacks => a.count.cmp(&b.count),
            };
            let order = if self.descending {
                order.reverse()
            } else {
                order
            };
            order
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.id.cmp(&b.id))
        });
        self.filter();
    }

    pub(crate) fn filter(&mut self) {
        let query = self.search.text.trim().to_lowercase();
        self.visible.clear();
        if query.is_empty() {
            self.visible.extend(0..self.all.len());
            return;
        }
        let matches = |text: &str| {
            if text.is_ascii() {
                text.as_bytes()
                    .windows(query.len())
                    .any(|part| part.eq_ignore_ascii_case(query.as_bytes()))
            } else {
                text.to_lowercase().contains(&query)
            }
        };
        for (index, row) in self.all.iter().enumerate() {
            if matches(&row.name) || matches(&row.id) {
                self.visible.push(index);
            }
        }
    }

    pub(crate) fn tsv(&self) -> String {
        let mut text = String::from("Material\tID\tCount\tStacks");
        for row in self.rows() {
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

impl App {
    pub(crate) fn toggle_materials(&mut self, tx: &mut Tx) {
        if self.close_materials(tx)
            || self.streaming()
            || !matches!(self.preview, Preview::Ready(_))
        {
            return;
        }
        if matches!(self.materials.load, Load::Idle | Load::Failed(_)) {
            let Some(tab) = self.active_tab() else {
                return;
            };
            let source = tab.source.clone();
            let loaded = self.source;
            let request = Arc::new(());
            let reply = request.clone();
            self.background(
                move || {
                    let changed = "The file changed. Reload the preview to see its materials.";
                    let version = source_version(&source)?;
                    if loaded.is_some_and(|loaded| version != loaded) {
                        return Err(changed.into());
                    }
                    let counts = material_counts::count(&source)?;
                    if source_version(&source)? != version {
                        return Err(changed.into());
                    }
                    Ok(prepare(counts))
                },
                move |s, result, _| s.materials.finish(&reply, result),
            );
            // A missing dispatcher or failed thread spawn drops the reply immediately.
            self.materials.load = if Arc::strong_count(&request) == 1 {
                Load::Failed("Could not start the material count.".into())
            } else {
                Load::Loading(request)
            };
        }
        self.materials.open = true;
        tx.focus_when_shown("materials-search", false);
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

pub(crate) fn number(n: u64) -> String {
    let mut digits = n.to_string();
    let mut at = digits.len();
    while at > 3 {
        at -= 3;
        digits.insert(at, ',');
    }
    digits
}

pub(crate) fn stacks(n: u64) -> String {
    let mut text = number(n / 64);
    let remainder = n % 64;
    if remainder != 0 {
        write!(text, " + {remainder}").unwrap();
    }
    text
}

#[cfg(test)]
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
        list.rows().map(|row| row.name.as_str()).collect()
    }

    #[test]
    fn numeric_order_keeps_ties_alphabetical_in_both_directions() {
        let mut list = Materials::from_counts(counts());
        let descending = ["Stone Bricks", "Glass", "Dirt", "Stone"];
        let ascending = ["Dirt", "Stone", "Glass", "Stone Bricks"];
        assert_eq!(names(&list), descending);
        list.sort_by(Column::Count);
        assert_eq!(names(&list), ascending);
        list.sort_by(Column::Stacks);
        assert_eq!(names(&list), descending);
        list.sort_by(Column::Stacks);
        assert_eq!(names(&list), ascending);
        list.sort_by(Column::Material);
        assert_eq!(names(&list), ["Dirt", "Glass", "Stone", "Stone Bricks"]);
        list.sort_by(Column::Material);
        assert_eq!(names(&list), ["Stone Bricks", "Stone", "Glass", "Dirt"]);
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
        assert_eq!(list.total(), 1_176);
        assert_eq!(list.types(), 4);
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

    #[test]
    fn stack_boundaries_and_grouped_counts() {
        assert_eq!(stacks(0), "0");
        assert_eq!(stacks(63), "0 + 63");
        assert_eq!(stacks(64), "1");
        assert_eq!(stacks(65), "1 + 1");
        assert_eq!(number(1_002_003), "1,002,003");
    }
}
