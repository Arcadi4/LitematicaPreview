use litematica_preview_core::MeshPart;

const POSITION_BYTES: usize = 8;

/// Orders the quads of a blended part back to front.
///
/// Quads at the same distance keep their emission order, so coplanar layers
/// stay stacked as the mesher wrote them. Only [`Self::new`] allocates.
pub(crate) struct QuadSorter {
    /// By original quad index.
    centers: Vec<[f32; 3]>,
    /// By original quad index.
    #[cfg(any(not(target_arch = "wasm32"), test))]
    visible: Vec<bool>,
    /// The inverted distance bits above the original quad index, so ascending
    /// entries run back to front with ties in emission order.
    order: Vec<u64>,
    /// The part's index bytes in emission order.
    source: Vec<u8>,
    /// The visible quads in the current order, `sorted_len` bytes long.
    sorted: Vec<u8>,
    sorted_len: usize,
    index_size: usize,
}

impl QuadSorter {
    /// Starts in emission order with every quad visible.
    ///
    /// Vertices must start with a UNORM16x4 position that decodes as
    /// `origin + position * extent`. Returns `None` when the part does not fit
    /// `geometry` or is not made of independent four-vertex quads.
    pub fn new(
        geometry: &[u8],
        part: &MeshPart,
        stride: usize,
        origin: [f32; 3],
        extent: [f32; 3],
    ) -> Option<Self> {
        let index_size = part.index_size as usize;
        if stride < POSITION_BYTES
            || !matches!(index_size, 2 | 4)
            || !part.vertex_count.is_multiple_of(4)
            || u64::from(part.index_count) != u64::from(part.vertex_count / 4) * 6
        {
            return None;
        }
        let vertices = slice(geometry, part.vertex_offset, part.vertex_count, stride)?;
        let source = slice(geometry, part.index_offset, part.index_count, index_size)?;
        let independent = source
            .chunks_exact(6 * index_size)
            .enumerate()
            .all(|(quad, indices)| {
                indices
                    .chunks_exact(index_size)
                    .all(|index| read_index(index) / 4 == quad)
            });
        if !independent {
            return None;
        }

        // Summing the quantized corners is exact, so quads with the same
        // corners tie whichever corner they start from.
        let scale = extent.map(|extent| extent / (4.0 * 65535.0));
        let centers: Vec<[f32; 3]> = vertices
            .chunks_exact(4 * stride)
            .map(|corners| {
                let mut sum = [0u32; 3];
                for vertex in corners.chunks_exact(stride) {
                    for (sum, value) in sum.iter_mut().zip(vertex.as_chunks::<2>().0) {
                        *sum += u32::from(u16::from_le_bytes(*value));
                    }
                }
                std::array::from_fn(|axis| origin[axis] + sum[axis] as f32 * scale[axis])
            })
            .collect();
        Some(Self {
            #[cfg(any(not(target_arch = "wasm32"), test))]
            visible: vec![true; centers.len()],
            order: (0..centers.len() as u64).collect(),
            centers,
            source: source.to_vec(),
            sorted: source.to_vec(),
            sorted_len: source.len(),
            index_size,
        })
    }

    /// Orders the quads by descending distance between `eye` and their
    /// centres. Returns whether the order changed, counting hidden quads.
    pub fn sort(&mut self, eye: [f32; 3]) -> bool {
        let mut ordered = true;
        let mut previous = 0;
        for entry in &mut self.order {
            let quad = quad_of(*entry);
            let [x, y, z] = self.centers[quad];
            let [x, y, z] = [x - eye[0], y - eye[1], z - eye[2]];
            let distance = x * x + y * y + z * z;
            *entry = u64::from(!distance.to_bits()) << 32 | quad as u64;
            ordered &= previous <= *entry;
            previous = *entry;
        }
        if ordered {
            return false;
        }
        if !insertion_sort(&mut self.order) {
            self.order.sort_unstable();
        }
        self.write_indices();
        true
    }

    /// The visible quads' index bytes in the current order, in the part's own
    /// index width.
    pub fn indices(&self) -> &[u8] {
        &self.sorted[..self.sorted_len]
    }

    /// Limits [`Self::indices`] to the quads `visible` accepts by original
    /// quad index. Replaces the previous selection and holds across sorts.
    #[cfg(any(not(target_arch = "wasm32"), test))]
    pub fn retain(&mut self, visible: impl Fn(usize) -> bool) {
        for (quad, slot) in self.visible.iter_mut().enumerate() {
            *slot = visible(quad);
        }
        self.write_indices();
    }

    fn write_indices(&mut self) {
        let quads = self.order.iter().copied().map(quad_of);
        #[cfg(any(not(target_arch = "wasm32"), test))]
        let quads = quads.filter(|quad| self.visible[*quad]);
        // A constant quad size keeps each copy a few moves instead of a call.
        self.sorted_len = if self.index_size == 2 {
            copy_quads::<12>(quads, &self.source, &mut self.sorted)
        } else {
            copy_quads::<24>(quads, &self.source, &mut self.sorted)
        };
    }
}

fn slice(bytes: &[u8], offset: usize, count: u32, size: usize) -> Option<&[u8]> {
    let length = (count as usize).checked_mul(size)?;
    bytes.get(offset..offset.checked_add(length)?)
}

fn read_index(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .rev()
        .fold(0, |index, byte| index << 8 | usize::from(*byte))
}

fn quad_of(entry: u64) -> usize {
    entry as u32 as usize
}

/// Returns the number of bytes written.
fn copy_quads<const BYTES: usize>(
    quads: impl Iterator<Item = usize>,
    source: &[u8],
    target: &mut [u8],
) -> usize {
    let source = source.as_chunks::<BYTES>().0;
    let mut written = 0;
    for (quad, slot) in quads.zip(target.as_chunks_mut::<BYTES>().0) {
        *slot = source[quad];
        written += BYTES;
    }
    written
}

/// Sorts nearly ordered entries in linear time. Gives up and returns false,
/// leaving a permutation of the entries, once they prove too far out of order.
fn insertion_sort(entries: &mut [u64]) -> bool {
    let mut budget = entries.len() * 4;
    for index in 1..entries.len() {
        let entry = entries[index];
        let mut slot = index;
        while slot > 0 && entries[slot - 1] > entry {
            entries[slot] = entries[slot - 1];
            slot -= 1;
        }
        entries[slot] = entry;
        let Some(rest) = budget.checked_sub(index - slot) else {
            return false;
        };
        budget = rest;
    }
    true
}

#[cfg(test)]
mod tests {
    use litematica_preview_core::{CutGroup, CutSide, PartClass};

    use super::*;

    const STRIDE: usize = 44;
    const PADDING: usize = 12;
    const ORIGIN: [f32; 3] = [-100.0; 3];
    /// One quantization step is one block.
    const EXTENT: [f32; 3] = [65535.0; 3];
    const NEAR_SIDE: [f32; 3] = [0.5, 0.5, -50.0];
    const FAR_SIDE: [f32; 3] = [0.5, 0.5, 5000.0];

    /// Alternates windings so that a mixed-up pattern shows.
    fn quad_indices(quad: u32) -> [u32; 6] {
        let pattern = if quad.is_multiple_of(2) {
            [0, 1, 2, 0, 2, 3]
        } else {
            [2, 1, 0, 3, 2, 0]
        };
        pattern.map(|corner| quad * 4 + corner)
    }

    /// One unit quad facing Z at each of `depths`.
    fn quads(depths: &[i32], index_size: u32) -> (Vec<u8>, MeshPart) {
        let mut geometry = vec![0xff; PADDING];
        for depth in depths {
            for [x, y] in [[0, 0], [1, 0], [1, 1], [0, 1]] {
                let start = geometry.len();
                for value in [x, y, *depth] {
                    geometry.extend_from_slice(&((value + 100) as u16).to_le_bytes());
                }
                geometry.resize(start + STRIDE, 0xff);
            }
        }
        let index_offset = geometry.len();
        for quad in 0..depths.len() as u32 {
            for index in quad_indices(quad) {
                geometry.extend_from_slice(&index.to_le_bytes()[..index_size as usize]);
            }
        }
        let part = MeshPart {
            vertex_offset: PADDING,
            index_offset,
            vertex_count: depths.len() as u32 * 4,
            index_count: depths.len() as u32 * 6,
            index_size,
            alpha_mode: 2,
            texture_index: 0,
            cut_side: CutSide::None,
            cut_group: CutGroup::None,
            liquid: None,
            cap: false,
            class: PartClass::Terrain,
            min: [0.0; 3],
            max: [0.0; 3],
        };
        (geometry, part)
    }

    fn build(geometry: &[u8], part: &MeshPart) -> Option<QuadSorter> {
        QuadSorter::new(geometry, part, STRIDE, ORIGIN, EXTENT)
    }

    fn sorter(depths: &[i32], index_size: u32) -> QuadSorter {
        let (geometry, part) = quads(depths, index_size);
        build(&geometry, &part).unwrap()
    }

    #[track_caller]
    fn assert_order(sorter: &QuadSorter, expected: &[u32]) {
        let indices: Vec<u32> = sorter
            .indices()
            .chunks_exact(sorter.index_size)
            .map(|index| read_index(index) as u32)
            .collect();
        let expected: Vec<u32> = expected.iter().copied().flat_map(quad_indices).collect();
        assert_eq!(indices, expected);
    }

    #[test]
    fn parallel_quads_run_back_to_front_from_either_side_in_both_widths() {
        for index_size in [2, 4] {
            let mut sorter = sorter(&[4, 0, 8], index_size);
            assert_order(&sorter, &[0, 1, 2]);
            assert!(sorter.sort(NEAR_SIDE));
            assert_order(&sorter, &[2, 0, 1]);
            assert!(sorter.sort(FAR_SIDE));
            assert_order(&sorter, &[1, 0, 2]);
        }
    }

    #[test]
    fn ties_keep_emission_order_after_the_order_flips() {
        let mut sorter = sorter(&[0, 4, 0, 4], 2);
        assert!(sorter.sort(NEAR_SIDE));
        assert_order(&sorter, &[1, 3, 0, 2]);
        assert!(sorter.sort(FAR_SIDE));
        assert_order(&sorter, &[0, 2, 1, 3]);
    }

    #[test]
    fn large_reorders_and_small_moves_both_end_fully_sorted() {
        let depths: Vec<i32> = (0..500).map(|quad| quad * 7 % 500).collect();
        let mut sorter = sorter(&depths, 2);
        for z in [-50.0, 1000.0, 250.2, 251.2, 252.2] {
            sorter.sort([0.5, 0.5, z]);
            let mut expected: Vec<u32> = (0..500).collect();
            expected.sort_by(|a, b| {
                let distance = |quad: u32| (depths[quad as usize] as f32 - z).abs();
                distance(*b).total_cmp(&distance(*a))
            });
            assert_order(&sorter, &expected);
        }
    }

    #[test]
    fn sort_reports_only_changed_orders() {
        let mut sorter = sorter(&[0, 4, 8], 2);
        assert!(!sorter.sort(FAR_SIDE));
        assert!(sorter.sort(NEAR_SIDE));
        assert!(!sorter.sort(NEAR_SIDE));
        assert!(!sorter.sort([0.5, 0.5, -49.0]));
        assert_order(&sorter, &[2, 1, 0]);
    }

    #[test]
    fn retained_quads_stay_hidden_across_a_sort_and_come_back_in_order() {
        let mut sorter = sorter(&[0, 4, 8], 2);
        sorter.sort(NEAR_SIDE);
        sorter.retain(|quad| quad != 1);
        assert_order(&sorter, &[2, 0]);
        assert!(sorter.sort(FAR_SIDE));
        assert_order(&sorter, &[0, 2]);
        sorter.retain(|_| true);
        assert_order(&sorter, &[0, 1, 2]);
    }

    #[test]
    fn parts_that_are_not_independent_quads_are_rejected() {
        let (geometry, part) = quads(&[0, 4], 2);
        let triangle = MeshPart {
            vertex_count: 3,
            index_count: 3,
            ..part
        };
        assert!(build(&geometry, &triangle).is_none());
        let missing_triangle = MeshPart {
            index_count: 9,
            ..part
        };
        assert!(build(&geometry, &missing_triangle).is_none());

        let mut shared = geometry;
        let second_quad = part.index_offset + 12;
        shared[second_quad..second_quad + 2].copy_from_slice(&3u16.to_le_bytes());
        assert!(build(&shared, &part).is_none());
    }

    #[test]
    fn geometry_outside_the_buffer_is_rejected() {
        let (geometry, part) = quads(&[0, 4], 2);
        assert!(build(&geometry[..geometry.len() - 1], &part).is_none());
        for offset in [geometry.len(), usize::MAX] {
            let vertices = MeshPart {
                vertex_offset: offset,
                ..part
            };
            assert!(build(&geometry, &vertices).is_none());
            let indices = MeshPart {
                index_offset: offset,
                ..part
            };
            assert!(build(&geometry, &indices).is_none());
        }
        assert!(QuadSorter::new(&geometry, &part, POSITION_BYTES - 1, ORIGIN, EXTENT).is_none());
    }
}
