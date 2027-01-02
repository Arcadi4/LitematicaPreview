use std::fmt::Write;

pub struct Material<Icon> {
    pub id: String,
    pub name: String,
    pub count: u64,
    pub icon: Option<Icon>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Column {
    Material,
    Count,
    Stacks,
}

pub struct MaterialList<Icon> {
    pub sort: Column,
    pub descending: bool,
    all: Vec<Material<Icon>>,
    visible: Vec<usize>,
    total: u64,
}

impl<Icon> Default for MaterialList<Icon> {
    fn default() -> Self {
        Self {
            sort: Column::Count,
            descending: true,
            all: Vec::new(),
            visible: Vec::new(),
            total: 0,
        }
    }
}

impl<Icon> MaterialList<Icon> {
    pub fn populate(&mut self, rows: Vec<Material<Icon>>, query: &str) {
        self.total = rows.iter().map(|row| row.count).sum();
        self.all = rows;
        self.sort_rows(query);
    }

    pub fn rows(&self) -> impl ExactSizeIterator<Item = &Material<Icon>> {
        self.visible.iter().map(|&index| &self.all[index])
    }

    /// Update icons even for hidden rows without invalidating the sort or filter.
    pub fn icons_mut(&mut self) -> impl Iterator<Item = (&str, &mut Option<Icon>)> {
        self.all
            .iter_mut()
            .map(|row| (row.id.as_str(), &mut row.icon))
    }

    pub fn total(&self) -> u64 {
        self.total
    }

    pub fn types(&self) -> usize {
        self.all.len()
    }

    pub fn sort_by(&mut self, column: Column, query: &str) {
        self.descending = if self.sort == column {
            !self.descending
        } else {
            column != Column::Material
        };
        self.sort = column;
        self.sort_rows(query);
    }

    fn sort_rows(&mut self, query: &str) {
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
        self.filter(query);
    }

    pub fn filter(&mut self, query: &str) {
        let query = query.trim().to_lowercase();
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
}

pub fn number(n: u64) -> String {
    let mut digits = n.to_string();
    let mut at = digits.len();
    while at > 3 {
        at -= 3;
        digits.insert(at, ',');
    }
    digits
}

pub fn stacks(n: u64) -> String {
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

    #[test]
    fn numeric_order_keeps_ties_alphabetical_in_both_directions() {
        let mut list = MaterialList::<()>::default();
        let rows = [
            ("minecraft:stone", "Stone", 9),
            ("minecraft:stone_bricks", "Stone Bricks", 1_030),
            ("minecraft:dirt", "Dirt", 9),
            ("minecraft:glass", "Glass", 128),
        ]
        .into_iter()
        .map(|(id, name, count)| Material {
            id: id.into(),
            name: name.into(),
            count,
            icon: None,
        })
        .collect();
        list.populate(rows, "");
        fn names(list: &MaterialList<()>) -> Vec<&str> {
            list.rows().map(|row| row.name.as_str()).collect()
        }
        let descending = ["Stone Bricks", "Glass", "Dirt", "Stone"];
        let ascending = ["Dirt", "Stone", "Glass", "Stone Bricks"];
        assert_eq!(names(&list), descending);
        list.sort_by(Column::Count, "");
        assert_eq!(names(&list), ascending);
        list.sort_by(Column::Stacks, "");
        assert_eq!(names(&list), descending);
        list.sort_by(Column::Stacks, "");
        assert_eq!(names(&list), ascending);
        list.sort_by(Column::Material, "");
        assert_eq!(names(&list), ["Dirt", "Glass", "Stone", "Stone Bricks"]);
        list.sort_by(Column::Material, "");
        assert_eq!(names(&list), ["Stone Bricks", "Stone", "Glass", "Dirt"]);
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
