use std::collections::HashMap;
use std::path::Path;

use crate::region::region;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Item {
    File(usize),
    World(usize),
}

pub(crate) struct Group {
    pub(crate) members: Vec<(usize, (i32, i32))>,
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
        let mut folders = HashMap::new();
        let mut groups = Vec::new();
        for (index, (root, path)) in paths.enumerate() {
            let Some((folder, coord)) = region(path) else {
                continue;
            };
            let group = *folders.entry((root, folder)).or_insert_with(|| {
                groups.push(Group {
                    members: Vec::new(),
                });
                groups.len() - 1
            });
            groups[group].members.push((index, coord));
        }
        groups.retain(|g| g.members.len() >= 2);
        let mut membership = vec![None; count];
        for (group, g) in groups.iter_mut().enumerate() {
            for &(index, _) in &g.members {
                membership[index] = Some(group);
            }
            g.members.sort_unstable_by_key(|&(_, (x, z))| {
                let square = |n| (i128::from(n) * 2 + 1).pow(2);
                (square(x) + square(z), x, z)
            });
        }
        let mut slots = vec![None; groups.len()];
        let mut collapsed = Vec::new();
        let mut position = Vec::with_capacity(count);
        for (index, group) in membership.iter().enumerate() {
            let row = if let Some(group) = *group {
                *slots[group].get_or_insert_with(|| {
                    collapsed.push(groups[group].members[0].0);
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
    fn toggle_projects_the_same_source_without_merging_roots_or_dimensions() {
        let paths = [
            (0, "save/region/r.8.0.mca"),
            (0, "other.schem"),
            (1, "save/region/r.0.0.mca"),
            (0, "save/DIM-1/region/r.0.-1.mca"),
            (0, "save/region/r.0.0.mca"),
            (0, "save/DIM-1/region/r.0.0.mca"),
            (0, "loose/r.1.2.mca"),
        ];
        let list = Collection::new(paths.iter().map(|&(root, path)| (root, Path::new(path))));
        assert_eq!(list.len(true), 5);
        assert_eq!(list.anchor(0, true), 4);
        assert_eq!(list.item(0, true), list.item(4, true));
        assert_ne!(list.item(0, true), list.item(5, true));
        assert_eq!(list.item(2, true), Item::File(2));
        assert_eq!(list.item(6, true), Item::File(6));
        assert_eq!(list.position(5, true), 3);
        assert_eq!(list.position(5, false), 5);
        let Item::World(id) = list.item(5, true) else {
            panic!()
        };
        assert_eq!(list.group(id).members[0].1, (0, -1));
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
