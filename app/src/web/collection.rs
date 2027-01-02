use std::cmp::Ordering;
use std::path::Path;

use litematica_shaderpack::source::World;
use rune_kit::natural_cmp;

use crate::region::{Dimension, DimensionName, Group, region, region_groups};

/// Compare all dimensions at their save's path, with its Overworld first.
pub(crate) fn compare_paths(a: &str, b: &str) -> Ordering {
    fn key(path: &str) -> (&str, bool) {
        let Some(d) =
            region(Path::new(path)).and_then(|(folder, _)| Dimension::from_regions(folder))
        else {
            return (path, false);
        };
        (
            d.save.to_str().unwrap(),
            d.name != DimensionName::Vanilla(World::Overworld),
        )
    }

    let (left, left_other) = key(a);
    let (right, right_other) = key(b);
    natural_cmp(left, right)
        .then_with(|| left_other.cmp(&right_other))
        .then_with(|| natural_cmp(a, b))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Item {
    File(usize),
    World(usize),
}

/// A cursor always identifies a source file, never its position in a filtered list.
pub(crate) struct Collection {
    groups: Vec<Group>,
    collapsed: Vec<usize>,
    position: Vec<usize>,
    membership: Vec<Option<usize>>,
}

impl Collection {
    pub(crate) fn new<'a>(paths: impl ExactSizeIterator<Item = (usize, &'a Path)>) -> Self {
        let count = paths.len();
        let groups: Vec<_> = region_groups(paths).into_values().collect();
        let mut membership = vec![None; count];
        for (group, g) in groups.iter().enumerate() {
            for &(index, _) in &g.members {
                membership[index] = Some(group);
            }
        }
        let mut slots = vec![None; groups.len()];
        let mut collapsed = Vec::new();
        let mut position = Vec::with_capacity(count);
        for (index, group) in membership.iter().enumerate() {
            let row = if let Some(group) = *group {
                *slots[group].get_or_insert_with(|| {
                    collapsed.push(groups[group].start());
                    collapsed.len() - 1
                })
            } else {
                collapsed.push(index);
                collapsed.len() - 1
            };
            position.push(row);
        }
        Self {
            groups,
            collapsed,
            position,
            membership,
        }
    }

    pub(crate) fn item(&self, index: usize, enabled: bool) -> Item {
        match self.membership[index] {
            Some(group) if enabled => Item::World(group),
            _ => Item::File(index),
        }
    }

    pub(crate) fn group(&self, id: usize) -> &Group {
        &self.groups[id]
    }

    pub(crate) fn len(&self, enabled: bool) -> usize {
        if enabled {
            self.collapsed.len()
        } else {
            self.membership.len()
        }
    }

    pub(crate) fn position(&self, index: usize, enabled: bool) -> usize {
        if enabled { self.position[index] } else { index }
    }

    pub(crate) fn anchor(&self, row: usize, enabled: bool) -> usize {
        if enabled { self.collapsed[row] } else { row }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggling_grouping_preserves_the_source_with_naturally_sorted_dimensions() {
        let mut paths = [
            "save/DIM-1/region/r.0.0.mca",
            "house10.schem",
            "save/region/r.0.0.mca",
            "save/DIM-1/region/r.0.-1.mca",
            "house2.schem",
            "save/region/r.8.0.mca",
        ];
        paths.sort_by(|a, b| compare_paths(a, b));
        let list = Collection::new(paths.iter().map(|path| (0, Path::new(path))));
        assert_eq!(list.len(true), 4);
        assert_eq!(paths[list.anchor(0, true)], "house2.schem");
        assert_eq!(paths[list.anchor(1, true)], "house10.schem");
        assert_eq!(paths[list.anchor(2, true)], "save/region/r.0.0.mca");
        assert_eq!(paths[list.anchor(3, true)], "save/DIM-1/region/r.0.-1.mca");
        let Item::World(group) = list.item(5, true) else {
            panic!()
        };
        assert_eq!(list.group(group).start(), list.anchor(3, true));
        assert_eq!(list.position(5, true), 3);
        assert_eq!(list.position(5, false), 5);
        for index in 0..paths.len() {
            for enabled in [true, false, true] {
                let row = list.position(index, enabled);
                assert_eq!(
                    list.item(list.anchor(row, enabled), enabled),
                    list.item(index, enabled)
                );
            }
        }
    }
}
