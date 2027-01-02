//! Live GPU geometry appended directly from Core mesh batches.

pub(super) mod transition;

#[cfg(target_arch = "wasm32")]
use std::cell::RefCell;
#[cfg(not(target_arch = "wasm32"))]
use std::collections::HashMap;
use std::ops::Range;
#[cfg(target_arch = "wasm32")]
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use crate::render::camera::{Camera, Frustum};
use crate::render::context::RenderError;
use crate::render::math::dot3;
use crate::render::pack::sort::QuadSorter;
#[cfg(not(target_arch = "wasm32"))]
use crate::render::pipelines::{GROUND_COLUMNS, GROUND_SIDE, GROUND_TILE};
use crate::render::pipelines::{MeshLayout, PART_UNIFORM_BYTES, Pipelines};
use crate::render::upload::{OwnedBuffer, OwnedView, UploadPermit};
use crate::section::{HiddenLiquids, LayerRange};
#[cfg(not(target_arch = "wasm32"))]
use crate::terrain::{
    Caps, Cells, Coord, CutPartUpdate, CutUpdate, Patch, Role, TerrainUpdate, TextureDraw, tile,
};
#[cfg(not(target_arch = "wasm32"))]
use litematica_preview_core::CutSide;
use litematica_preview_core::{
    CapRange, Liquid, MaterialMaps, MeshBatch, MeshPart, PartClass, PreviewInfo,
    SHADER_VERTEX_STRIDE, ShadedCaps, Texture,
};
use nucleation::meshing::ResourcePackSource;
use rune::wgpu;
pub use transition::ColumnTransition;
#[cfg(not(target_arch = "wasm32"))]
use transition::Transitions;

/// Columns per side of a terrain patch, also used by the motion uniform.
pub(crate) const SPAN: i32 = 4;

/// Chunk XZ, local XZ and layer, sizes, normal and tint. See `Patch::pack`.
#[cfg(not(target_arch = "wasm32"))]
const TERRAIN_INSTANCE_STRIDE: usize = 24;

/// `INSTANCE_SHADED_LIQUID` in `model.wgsl`.
const SHADED_LIQUID: u32 = 1;

/// Blocks from the eye within which blended quads are kept in order. Farther layers cover too
/// few pixels for their order to show.
const SORT_DISTANCE: f32 = 128.0;
/// Blocks the eye moves before a batch is due for sorting again.
const SORT_STEP: f32 = 0.5;
/// Batches [`Scene::sort_blended`] sorts per frame.
const SORT_BATCHES: usize = 4;

/// Bytes of exposed caps that share a buffer. It stays until the last of their batches is gone,
/// so larger ones would outlive unloaded columns.
const CAP_BUFFER: usize = 1 << 20;

/// One mesh part.
struct Part {
    alpha_mode: u32,
    class: PartClass,
    liquid: Option<Liquid>,
    bounds: ([f32; 3], [f32; 3]),
    texture_index: u32,
    vertex_offset: u64,
    vertex_length: u64,
    index_offset: u64,
    index_count: u32,
    /// Index width in bytes, used to slice the packed geometry buffer.
    index_size: u32,
    index_format: wgpu::IndexFormat,
    /// Current packed index bytes of a tagged cut part, in emission order.
    #[cfg(not(target_arch = "wasm32"))]
    cut_indices: Option<Vec<u8>>,
    /// Orders the quads of a blended part with shader attributes.
    sorter: Option<Box<QuadSorter>>,
    /// Replaces the batch's own indices once the cut or the order changed. Each change gets a
    /// new buffer, because a frame recorded earlier may still be waiting to draw the old one.
    own_indices: Option<OwnedBuffer>,
}

impl Part {
    fn new(batch: &MeshBatch, part: &MeshPart, layout: MeshLayout) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        let cut_indices = (!part.cap && part.cut_side != CutSide::None).then(|| {
            let start = part.index_offset;
            let end = start + (part.index_count * part.index_size) as usize;
            batch.geometry[start..end].to_vec()
        });
        let sorter = if layout == MeshLayout::Shaded && part.alpha_mode == 2 && !part.cap {
            QuadSorter::new(
                &batch.geometry,
                part,
                batch.vertex_stride as usize,
                batch.origin,
                batch.extent,
            )
            .map(Box::new)
        } else {
            None
        };
        Self {
            #[cfg(not(target_arch = "wasm32"))]
            cut_indices,
            sorter,
            ..Self::stored(part, batch.vertex_stride, 0)
        }
    }

    /// A part drawn as Core wrote it, from `start` on in its buffer.
    fn stored(part: &MeshPart, stride: u32, start: usize) -> Self {
        Self {
            alpha_mode: part.alpha_mode,
            class: part.class,
            liquid: part.liquid,
            bounds: (part.min, part.max),
            texture_index: part.texture_index,
            vertex_offset: (start + part.vertex_offset) as u64,
            vertex_length: part.vertex_count as u64 * stride as u64,
            index_offset: (start + part.index_offset) as u64,
            index_count: part.index_count,
            index_size: part.index_size,
            index_format: if part.index_size == 2 {
                wgpu::IndexFormat::Uint16
            } else {
                wgpu::IndexFormat::Uint32
            },
            #[cfg(not(target_arch = "wasm32"))]
            cut_indices: None,
            sorter: None,
            own_indices: None,
        }
    }

    fn vertices(&self) -> Range<u64> {
        self.vertex_offset..self.vertex_offset + self.vertex_length
    }

    /// The buffer and the bytes in it that hold the indices to draw.
    fn indices<'a>(&'a self, geometry: &'a wgpu::Buffer) -> (&'a wgpu::Buffer, Range<u64>) {
        let (buffer, start) = self
            .own_indices
            .as_deref()
            .map_or((geometry, self.index_offset), |buffer| (buffer, 0));
        let length = self.index_count as u64 * self.index_size as u64;
        (buffer, start..start + length)
    }

    /// Adopts the cells `update` leaves visible and returns the index bytes to draw, which keep
    /// the current order of a sorted part.
    #[cfg(not(target_arch = "wasm32"))]
    fn recut(&mut self, update: &CutPartUpdate) -> &[u8] {
        self.index_count = update.index_count;
        self.cut_indices = Some(update.indices.clone());
        if let Some(sorter) = &mut self.sorter {
            let visible = quads(&update.indices, self.index_size as usize);
            sorter.retain(|quad| visible.binary_search(&quad).is_ok());
            return sorter.indices();
        }
        self.cut_indices.as_deref().unwrap_or_default()
    }
}

/// The original numbers of the independent quads that `indices` draws, ascending like the
/// indices of a [`CutPartUpdate`].
#[cfg(not(target_arch = "wasm32"))]
fn quads(indices: &[u8], index_size: usize) -> Vec<usize> {
    indices
        .chunks_exact(6 * index_size)
        .map(|quad| {
            let vertex = quad[..index_size]
                .iter()
                .rev()
                .fold(0usize, |index, byte| index << 8 | usize::from(*byte));
            vertex / 4
        })
        .collect()
}

/// Uploads packed indices, or nothing when none are left to draw.
fn upload_indices(device: &wgpu::Device, queue: &wgpu::Queue, bytes: &[u8]) -> Option<OwnedBuffer> {
    if bytes.is_empty() {
        return None;
    }
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("part indices"),
        size: bytes.len() as u64,
        usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&buffer, 0, bytes);
    Some(OwnedBuffer(buffer))
}

fn distance_squared(a: [f32; 3], b: [f32; 3]) -> f32 {
    let offset = std::array::from_fn(|axis| a[axis] - b[axis]);
    dot3(offset, offset)
}

/// Deferred file batches keep their draw slot, but no geometry buffers.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
pub(super) enum Placement {
    Append,
    Defer,
    Restore(usize),
}

/// One Core batch's retained GPU geometry.
struct GeometryBatch {
    indexed: Option<IndexedBatch>,
    #[cfg(not(target_arch = "wasm32"))]
    caps: Option<Caps<wgpu::Buffer>>,
    /// Source chunk coordinate for streamed batches.
    #[cfg(not(target_arch = "wasm32"))]
    coord: Option<Coord>,
    /// Source-space geometry bounds for frustum culling.
    bounds: ([f32; 3], [f32; 3]),
    /// Middle of the batch's cell in the source chunk grid. Cells are equally large, so their
    /// distances from the eye order them back to front.
    centre: [f32; 3],
}

impl GeometryBatch {
    #[cfg(not(target_arch = "wasm32"))]
    fn bytes(&self) -> u64 {
        self.indexed
            .as_ref()
            .and_then(|batch| batch.geometry.as_ref())
            .map_or(0, |geometry| geometry.size())
            + self.caps.as_ref().map_or(0, |c| c.instances.size())
    }

    /// The squared distance from `eye`, if the batch has blended quads to sort for it.
    fn sort_due(&self, eye: [f32; 3]) -> Option<f32> {
        let batch = self.indexed.as_ref()?;
        let moved = batch
            .sorted_from
            .is_none_or(|last| distance_squared(last, eye) > SORT_STEP * SORT_STEP);
        if !moved || batch.parts.iter().all(|part| part.sorter.is_none()) {
            return None;
        }
        let (min, max) = self.bounds;
        let nearest = std::array::from_fn(|axis| eye[axis].max(min[axis]).min(max[axis]));
        let distance = distance_squared(nearest, eye);
        (distance <= SORT_DISTANCE * SORT_DISTANCE).then_some(distance)
    }
}

struct IndexedBatch {
    /// An enclosed chunk can have only hidden faces.
    geometry: Option<OwnedBuffer>,
    #[cfg(target_arch = "wasm32")]
    _uniform: OwnedBuffer,
    layout: MeshLayout,
    /// Source-space quantization frame; see [`MeshBatch`].
    origin: [f32; 3],
    extent: [f32; 3],
    transform: wgpu::BindGroup,
    has_blend: bool,
    parts: Vec<Part>,
    ordinary: usize,
    caps: Vec<CapRange>,
    /// What stands in for `caps` in a batch with shader attributes.
    shaded_caps: Option<Arc<ShadedCaps>>,
    exposed: Exposed,
    /// The eye the blended quads were last sorted for.
    sorted_from: Option<[f32; 3]>,
}

/// The part of [`IndexedBatch::shaded_caps`] that a cut shows. See [`Scene::expose`].
#[derive(Default)]
struct Exposed {
    section: Option<LayerRange>,
    parts: Vec<Part>,
    /// Shared with other batches. `None` without parts.
    #[cfg(target_arch = "wasm32")]
    geometry: Option<Rc<OwnedBuffer>>,
    #[cfg(not(target_arch = "wasm32"))]
    geometry: Option<wgpu::Buffer>,
}

impl Exposed {
    fn draws(&self, section: Option<LayerRange>) -> impl Iterator<Item = (&wgpu::Buffer, &Part)> {
        let geometry = self.geometry.as_ref().filter(|_| self.section == section);
        #[cfg(target_arch = "wasm32")]
        let geometry = geometry.map(|buffer| &buffer.0);
        geometry
            .into_iter()
            .flat_map(|geometry| self.parts.iter().map(move |part| (geometry, part)))
    }
}

/// Blended parts write no depth and are unsorted, so each blended phase draws across every
/// batch before the next one starts: glass blends over the water of any column behind it.
#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Solid,
    Liquid,
    Dry,
    DryCaps,
}

impl Phase {
    const BLENDED: [Phase; 3] = [Phase::Liquid, Phase::Dry, Phase::DryCaps];

    fn of(part: &Part, cap: bool) -> Self {
        if part.alpha_mode != 2 {
            Phase::Solid
        } else if part.liquid.is_some() {
            Phase::Liquid
        } else if cap {
            Phase::DryCaps
        } else {
            Phase::Dry
        }
    }
}

/// Draw ranges for one layer in a sorted list of caps.
pub(crate) fn at_layer<T>(ranges: &[T], layer: i32, key: impl Fn(&T) -> i32) -> &[T] {
    let start = ranges.partition_point(|r| key(r) < layer);
    let rest = &ranges[start..];
    &rest[..rest.partition_point(|r| key(r) == layer)]
}

impl IndexedBatch {
    fn geometry(&self) -> &wgpu::Buffer {
        self.geometry
            .as_deref()
            .expect("a stored part has geometry")
    }

    /// The parts of a phase, each with its buffer, its indices and the instance to draw.
    fn draws(
        &self,
        section: Option<LayerRange>,
        phase: Phase,
    ) -> impl Iterator<Item = (&wgpu::Buffer, &Part, Range<u32>, u32)> {
        let caps = section.map_or(&[][..], |section| {
            at_layer(&self.caps, section.high, |range| range.layer)
        });
        let caps = caps.iter().map(move |range| {
            let part = &self.parts[range.part];
            let indices = range.first_index..range.first_index + range.index_count;
            (self.geometry(), part, indices, 0)
        });
        let exposed = self
            .exposed
            .draws(section)
            .map(move |(geometry, part)| (geometry, part, 0..part.index_count, 0));
        let caps = caps
            .chain(exposed)
            .filter(move |(_, part, ..)| Phase::of(part, true) == phase);
        let shaded = self.layout == MeshLayout::Shaded;
        let ordinary = self.parts[..self.ordinary]
            .iter()
            .filter(move |part| Phase::of(part, false) == phase)
            .map(move |part| {
                let instance = if shaded && part.liquid.is_some() {
                    SHADED_LIQUID
                } else {
                    0
                };
                (self.geometry(), part, 0..part.index_count, instance)
            });
        caps.chain(ordinary)
    }

    fn sort(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, eye: [f32; 3]) {
        self.sorted_from = Some(eye);
        for part in &mut self.parts {
            if let Some(sorter) = &mut part.sorter
                && sorter.sort(eye)
            {
                part.own_indices = upload_indices(device, queue, sorter.indices());
            }
        }
    }
}

/// One part as a shader pack draws it. Vertices have the
/// [`SHADER_VERTEX_STRIDE`](litematica_preview_core::SHADER_VERTEX_STRIDE) layout.
pub(crate) struct PackDraw<'a> {
    pub geometry: &'a wgpu::Buffer,
    pub vertices: Range<u64>,
    pub index_buffer: &'a wgpu::Buffer,
    pub indices: Range<u64>,
    pub index_format: wgpu::IndexFormat,
    pub index_count: u32,
    pub class: PartClass,
    pub alpha_mode: u32,
    pub liquid: Option<Liquid>,
    /// For [`Scene::pack_texture`].
    pub texture: u32,
    /// Core position of the batch origin, before `drop`.
    pub origin: [f32; 3],
    pub extent: [f32; 3],
    /// Blocks the column is displaced downward while it enters or leaves.
    pub drop: f32,
    /// Reaches 0 for a column that has yet to appear.
    pub opacity: f32,
    /// Belongs to a column on its way out, which a picture of the settled scene omits.
    pub leaving: bool,
}

/// A batch in view of [`Scene::pack_draws`].
#[derive(Clone, Copy)]
struct Placed<'a> {
    batch: &'a IndexedBatch,
    /// Squared, from the eye to [`GeometryBatch::centre`].
    distance: f32,
    /// See [`Transitions::displacement`].
    displaced: f32,
    leaving: bool,
}

/// One uploaded texture in both of its readings.
struct BlockTexture {
    /// Decodes sRGB, for the built-in lighting.
    binding: wgpu::BindGroup,
    texture: wgpu::Texture,
    /// Only shader packs need a view without sRGB decoding.
    stored: OnceLock<wgpu::TextureView>,
}

/// One instanced terrain patch: a buffer of merged quads plus the texture
/// ranges drawn from it.
#[cfg(not(target_arch = "wasm32"))]
struct TerrainPatch {
    bounds: ([f32; 3], [f32; 3]),
    instances: wgpu::Buffer,
    /// Texture slot and instance range pairs, in draw order.
    draws: Vec<TextureDraw>,
}

#[cfg(not(target_arch = "wasm32"))]
fn upload_instances(device: &wgpu::Device, queue: &wgpu::Queue, bytes: &[u8]) -> wgpu::Buffer {
    let instances = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("terrain instances"),
        size: bytes.len() as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&instances, 0, bytes);
    instances
}

#[cfg(not(target_arch = "wasm32"))]
impl TerrainPatch {
    fn upload(device: &wgpu::Device, queue: &wgpu::Queue, patch: &mut Patch) -> Self {
        Self {
            bounds: patch.bounds,
            instances: upload_instances(device, queue, &patch.instances),
            draws: std::mem::take(&mut patch.draws),
        }
    }
}

/// The ground-grid geometry built once from the completed model bounds.
struct Grid {
    buffer: OwnedBuffer,
    count: u32,
}

/// The GPU side of one progressively displayed preview load.
pub struct Scene {
    device: wgpu::Device,
    queue: wgpu::Queue,
    /// Stream-global texture slots; a slot fills with its first-use pixels.
    textures: Vec<Option<BlockTexture>>,
    /// Slots are append-only, so one shared owner covers every draw of this stream.
    #[cfg(target_arch = "wasm32")]
    pub(super) texture_owners: Rc<RefCell<Vec<OwnedView>>>,
    /// Normals and specular that line up with texture 0.
    materials: [Option<OwnedView>; 2],
    resource_pack: Option<Arc<ResourcePackSource>>,
    batches: Vec<GeometryBatch>,
    #[cfg(not(target_arch = "wasm32"))]
    batch_by_coord: HashMap<Coord, usize>,
    /// Streamed merged-quad patches, independent of standard batch identities.
    #[cfg(not(target_arch = "wasm32"))]
    patches: HashMap<Coord, TerrainPatch>,
    #[cfg(not(target_arch = "wasm32"))]
    transitions: Transitions,
    /// How the columns in `transitions` move.
    #[cfg(not(target_arch = "wasm32"))]
    transition: ColumnTransition,
    #[cfg(not(target_arch = "wasm32"))]
    pending_cuts: HashMap<(Coord, usize), CutPartUpdate>,
    #[cfg(not(target_arch = "wasm32"))]
    ground: HashMap<Coord, Arc<Cells>>,
    /// Bumped when `ground` changes.
    #[cfg(not(target_arch = "wasm32"))]
    ground_revision: u64,
    grid: Option<Grid>,
    /// The eye of the last [`Self::sort_blended`].
    eye: [f32; 3],
}

impl Scene {
    pub fn new(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        Self {
            device,
            queue,
            textures: Vec::new(),
            #[cfg(target_arch = "wasm32")]
            texture_owners: Rc::default(),
            materials: [None, None],
            resource_pack: None,
            batches: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            batch_by_coord: HashMap::new(),
            #[cfg(not(target_arch = "wasm32"))]
            patches: HashMap::new(),
            #[cfg(not(target_arch = "wasm32"))]
            transitions: Transitions::default(),
            #[cfg(not(target_arch = "wasm32"))]
            transition: ColumnTransition::default(),
            #[cfg(not(target_arch = "wasm32"))]
            pending_cuts: HashMap::new(),
            #[cfg(not(target_arch = "wasm32"))]
            ground: HashMap::new(),
            #[cfg(not(target_arch = "wasm32"))]
            ground_revision: 0,
            grid: None,
            eye: [0.0; 3],
        }
    }

    /// First-use textures land before geometry.
    pub fn attach_batch(
        &mut self,
        pipelines: &Pipelines,
        batch: &MeshBatch,
        permit: UploadPermit,
    ) -> Result<(), RenderError> {
        self.place_batch(
            pipelines,
            batch,
            permit,
            #[cfg(not(target_arch = "wasm32"))]
            Placement::Append,
        )
    }

    pub(super) fn place_batch(
        &mut self,
        pipelines: &Pipelines,
        batch: &MeshBatch,
        permit: UploadPermit,
        #[cfg(not(target_arch = "wasm32"))] placement: Placement,
    ) -> Result<(), RenderError> {
        permit.check(&self.device).map_err(RenderError::Device)?;
        self.validate_batch(batch)?;
        self.write_batch(
            pipelines,
            batch,
            #[cfg(not(target_arch = "wasm32"))]
            Caps::default(),
            #[cfg(not(target_arch = "wasm32"))]
            placement,
        );
        #[cfg(not(target_arch = "wasm32"))]
        permit.submit(&self.queue).map_err(RenderError::Device)?;
        Ok(())
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn evict_page(&mut self, slot: usize) {
        self.batches[slot].indexed = None;
    }

    /// Uploads a validated batch's first-use textures and packed geometry.
    fn write_batch(
        &mut self,
        pipelines: &Pipelines,
        batch: &MeshBatch,
        #[cfg(not(target_arch = "wasm32"))] caps: Caps,
        #[cfg(not(target_arch = "wasm32"))] placement: Placement,
    ) {
        for texture in &batch.textures {
            self.write_texture(pipelines, texture);
        }

        let has_indexed = !batch.parts.is_empty() || batch.shaded_caps.is_some();
        #[cfg(not(target_arch = "wasm32"))]
        let caps = (!caps.instances.is_empty()).then(|| Caps {
            instances: upload_instances(&self.device, &self.queue, &caps.instances),
            draws: caps.draws,
        });
        #[cfg(not(target_arch = "wasm32"))]
        let empty = !has_indexed && caps.is_none();
        #[cfg(target_arch = "wasm32")]
        let empty = !has_indexed;
        if empty {
            return;
        }
        #[cfg(target_arch = "wasm32")]
        let upload = has_indexed;
        #[cfg(not(target_arch = "wasm32"))]
        let upload = has_indexed && !matches!(placement, Placement::Defer);
        let indexed = upload.then(|| {
            let geometry = (!batch.geometry.is_empty()).then(|| {
                let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("mesh batch geometry"),
                    size: batch.geometry.len() as u64,
                    usage: wgpu::BufferUsages::VERTEX
                        | wgpu::BufferUsages::INDEX
                        | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                self.queue.write_buffer(&buffer, 0, &batch.geometry);
                OwnedBuffer(buffer)
            });
            let layout = MeshLayout::of_stride(batch.vertex_stride)
                .expect("validation admits only known strides");
            pipelines.prepare(&self.device, layout);
            let (mut origin, extent) = if layout == MeshLayout::Float {
                ([0.0; 3], [1.0; 3])
            } else {
                (batch.origin, batch.extent)
            };
            let mut uniform_bytes = [0u8; PART_UNIFORM_BYTES as usize];
            if let Some((x, _, z)) = batch.chunk_coord {
                origin[0] -= x as f32 * 16.0;
                origin[2] -= z as f32 * 16.0;
                uniform_bytes[12..16].copy_from_slice(&x.to_le_bytes());
                uniform_bytes[28..32].copy_from_slice(&z.to_le_bytes());
            }
            for (base, values) in [(0, origin), (16, extent)] {
                for (axis, value) in values.iter().enumerate() {
                    let at = base + axis * 4;
                    uniform_bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
                }
            }
            let uniform = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("mesh batch transform"),
                size: PART_UNIFORM_BYTES,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.queue.write_buffer(&uniform, 0, &uniform_bytes);
            let mut caps = batch.caps.clone();
            caps.sort_unstable_by_key(|r| (r.layer, r.part));
            IndexedBatch {
                geometry,
                layout,
                origin: batch.origin,
                extent: batch.extent,
                transform: pipelines.bind_part(&self.device, &uniform),
                #[cfg(target_arch = "wasm32")]
                _uniform: OwnedBuffer(uniform),
                has_blend: batch.parts.iter().any(|part| part.alpha_mode == 2)
                    || batch.shaded_caps.is_some(),
                parts: batch
                    .parts
                    .iter()
                    .map(|part| Part::new(batch, part, layout))
                    .collect(),
                ordinary: batch.parts.partition_point(|part| !part.cap),
                caps,
                shaded_caps: batch.shaded_caps.clone(),
                exposed: Exposed::default(),
                sorted_from: None,
            }
        });
        #[cfg(not(target_arch = "wasm32"))]
        if let Placement::Restore(slot) = placement {
            self.batches[slot].indexed = indexed;
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(coord) = batch.chunk_coord {
            self.batch_by_coord.insert(coord, self.batches.len());
        }
        self.batches.push(GeometryBatch {
            indexed,
            #[cfg(not(target_arch = "wasm32"))]
            caps,
            #[cfg(not(target_arch = "wasm32"))]
            coord: batch.chunk_coord,
            bounds: (batch.info.min, batch.info.max),
            centre: std::array::from_fn(|axis| {
                batch.source_min[axis].midpoint(batch.source_max[axis])
            }),
        });
    }

    /// Uploads one stream texture. A filled slot keeps its first pixels.
    pub(crate) fn upload_texture(
        &mut self,
        pipelines: &Pipelines,
        texture: &Texture,
    ) -> Result<(), RenderError> {
        self.validate_texture(texture)?;
        self.write_texture(pipelines, texture);
        Ok(())
    }

    fn validate_texture(&self, texture: &Texture) -> Result<(), RenderError> {
        let limits = self.device.limits();
        if texture.width == 0
            || texture.height == 0
            || texture.width > limits.max_texture_dimension_2d
            || texture.height > limits.max_texture_dimension_2d
            || texture.pixels.len() as u64 != texture.width as u64 * texture.height as u64 * 4
        {
            return Err(RenderError::malformed_batch(t!(
                "graphics.batch.texture_size"
            )));
        }
        Ok(())
    }

    fn write_texture(&mut self, pipelines: &Pipelines, texture: &Texture) {
        let slot = texture.index as usize;
        if self.textures.len() <= slot {
            self.textures.resize_with(slot + 1, || None);
        }
        if self.textures[slot].is_some() {
            return;
        }
        let gpu = self.create_texture(
            "block texture",
            texture,
            wgpu::TextureFormat::Rgba8UnormSrgb,
            &[wgpu::TextureFormat::Rgba8Unorm],
        );
        let view = gpu.create_view(&wgpu::TextureViewDescriptor::default());
        self.textures[slot] = Some(BlockTexture {
            binding: pipelines.bind_texture(&self.device, &view, texture.repeat),
            texture: gpu,
            stored: OnceLock::new(),
        });
        #[cfg(target_arch = "wasm32")]
        self.texture_owners.borrow_mut().push(OwnedView(view));
    }

    fn create_texture(
        &self,
        label: &str,
        texture: &Texture,
        format: wgpu::TextureFormat,
        view_formats: &[wgpu::TextureFormat],
    ) -> wgpu::Texture {
        let gpu = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: texture.width,
                height: texture.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats,
        });
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &gpu,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &texture.pixels,
            wgpu::TexelCopyBufferLayout {
                bytes_per_row: Some(texture.width * 4),
                rows_per_image: Some(texture.height),
                offset: 0,
            },
            gpu.size(),
        );
        gpu
    }

    /// Replaces the PBR atlases that line up with texture 0. Web uploads one plane at a time.
    pub(crate) fn upload_materials(&mut self, maps: &MaterialMaps) -> Result<(), RenderError> {
        let maps = [&maps.normal, &maps.specular];
        for texture in maps.into_iter().flatten() {
            self.validate_texture(texture)?;
        }
        let uploaded = maps.map(|texture| {
            let texture = self.create_texture(
                "material atlas",
                texture.as_ref()?,
                wgpu::TextureFormat::Rgba8Unorm,
                &[],
            );
            Some(OwnedView(
                texture.create_view(&wgpu::TextureViewDescriptor::default()),
            ))
        });
        for (slot, plane) in self.materials.iter_mut().zip(uploaded) {
            #[cfg(target_arch = "wasm32")]
            if plane.is_none() {
                continue;
            }
            *slot = plane;
        }
        Ok(())
    }

    /// Normals and specular with the UVs of texture 0, each absent when the resource pack has
    /// no map of that kind.
    pub(crate) fn pack_materials(&self) -> [Option<&wgpu::TextureView>; 2] {
        self.materials.each_ref().map(Option::as_deref)
    }

    pub(crate) fn set_resource_pack(&mut self, pack: Arc<ResourcePackSource>) {
        self.resource_pack = Some(pack);
    }

    /// The pack the geometry was meshed with, known only while a shader pack is active.
    pub(crate) fn resource_pack(&self) -> Option<&Arc<ResourcePackSource>> {
        self.resource_pack.as_ref()
    }
}

impl Scene {
    fn validate_batch(&self, batch: &MeshBatch) -> Result<(), RenderError> {
        for texture in &batch.textures {
            self.validate_texture(texture)?;
        }
        if MeshLayout::of_stride(batch.vertex_stride).is_none()
            || !batch.geometry.len().is_multiple_of(4)
            || (batch.shaded_caps.is_some() && batch.vertex_stride as usize != SHADER_VERTEX_STRIDE)
            || (!batch.caps.is_empty() && batch.vertex_stride as usize == SHADER_VERTEX_STRIDE)
        {
            return Err(RenderError::malformed_batch(t!(
                "graphics.batch.geometry_layout"
            )));
        }
        let limits = self.device.limits();
        if batch.geometry.len() as u64 > limits.max_buffer_size {
            return Err(RenderError::malformed_batch(t!(
                "graphics.batch.geometry_limit"
            )));
        }
        if batch.shaded_caps.is_some() && !self.has_texture(0, Some(batch)) {
            return Err(RenderError::malformed_batch(t!(
                "graphics.batch.missing_texture"
            )));
        }
        let mut caps = batch.caps.iter().peekable();
        let mut in_caps = false;
        for (index, part) in batch.parts.iter().enumerate() {
            let vertex_length = part.vertex_count as u64 * batch.vertex_stride as u64;
            let vertex_end = (part.vertex_offset as u64).checked_add(vertex_length);
            let index_end = (part.index_offset as u64)
                .checked_add(part.index_count as u64 * part.index_size as u64);
            if !matches!(part.index_size, 2 | 4)
                || part.alpha_mode > 2
                || part.vertex_count == 0
                || part.index_count == 0
                || !part.vertex_offset.is_multiple_of(4)
                || !part.index_offset.is_multiple_of(4)
                || vertex_end.is_none_or(|end| end > part.index_offset as u64)
                || index_end.is_none_or(|end| end > batch.geometry.len() as u64)
            {
                return Err(RenderError::malformed_batch(t!(
                    "graphics.batch.missing_parts"
                )));
            }
            if !self.has_texture(part.texture_index, Some(batch)) {
                return Err(RenderError::malformed_batch(t!(
                    "graphics.batch.missing_texture"
                )));
            }
            if part.cap {
                in_caps = true;
                let mut end = 0;
                let mut previous = None;
                while let Some(range) = caps.next_if(|range| range.part == index) {
                    if previous.is_some_and(|layer| layer >= range.layer)
                        || range.first_index != end
                        || range.index_count == 0
                        || !range.index_count.is_multiple_of(6)
                        || range.index_count > part.index_count - end
                    {
                        return Err(RenderError::malformed_batch(t!(
                            "graphics.batch.cap_indices"
                        )));
                    }
                    previous = Some(range.layer);
                    end += range.index_count;
                }
                if end != part.index_count || part.vertex_count != end / 6 * 4 {
                    return Err(RenderError::malformed_batch(t!(
                        "graphics.batch.incomplete_cap"
                    )));
                }
            } else if in_caps {
                return Err(RenderError::malformed_batch(t!("graphics.batch.cap_order")));
            }
        }
        if caps.next().is_some() {
            return Err(RenderError::malformed_batch(t!(
                "graphics.batch.unknown_cap"
            )));
        }
        Ok(())
    }

    fn has_texture(&self, index: u32, batch: Option<&MeshBatch>) -> bool {
        self.textures
            .get(index as usize)
            .is_some_and(Option::is_some)
            || batch
                .is_some_and(|batch| batch.textures.iter().any(|texture| texture.index == index))
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Scene {
    fn validate_instances<'a>(
        &self,
        instances: &[u8],
        draws: impl Iterator<Item = &'a TextureDraw>,
        batch: Option<&MeshBatch>,
    ) -> Result<(), RenderError> {
        if instances.is_empty() {
            return Ok(());
        }
        if !instances.len().is_multiple_of(TERRAIN_INSTANCE_STRIDE) {
            return Err(RenderError::malformed_batch(t!(
                "graphics.terrain.instance_layout"
            )));
        }
        if instances.len() as u64 > self.device.limits().max_buffer_size {
            return Err(RenderError::malformed_batch(t!(
                "graphics.terrain.device_limit"
            )));
        }
        let count = u32::try_from(instances.len() / TERRAIN_INSTANCE_STRIDE)
            .map_err(|_| RenderError::malformed_batch(t!("graphics.terrain.too_large")))?;
        for (texture_index, range) in draws {
            if range.start >= range.end
                || range.end > count
                || !self.has_texture(*texture_index, batch)
            {
                return Err(RenderError::malformed_batch(t!(
                    "graphics.terrain.draw_range"
                )));
            }
        }
        Ok(())
    }

    pub(crate) fn update_terrain(
        &mut self,
        pipelines: &Pipelines,
        batch: Option<&MeshBatch>,
        removed: &[(i32, i32, i32)],
        update: &mut TerrainUpdate,
        permit: UploadPermit,
    ) -> Result<(), RenderError> {
        permit.check(&self.device).map_err(RenderError::Device)?;
        if let Some(batch) = batch {
            self.validate_batch(batch)?;
            self.validate_instances(
                &update.caps.instances,
                update.caps.draws.iter().map(|(_, draw)| draw),
                Some(batch),
            )?;
        }
        for patch in update.patches.iter() {
            self.validate_instances(&patch.instances, patch.draws.iter(), batch)?;
        }

        if !removed.is_empty() {
            self.apply_cut_updates(std::mem::take(&mut update.cuts));
            self.transitions.retire(
                &self.device,
                &self.queue,
                pipelines,
                removed,
                &mut self.batches,
            );
            self.rebuild_batch_index();
            for coord in removed {
                self.ground.remove(coord);
            }
            self.ground_revision += 1;
        }
        if let Some(batch) = batch {
            if let Some(coord) = batch.chunk_coord {
                self.transitions
                    .enter(&self.device, &self.queue, pipelines, coord);
                self.ground
                    .insert(coord, std::mem::take(&mut update.ground));
                self.ground_revision += 1;
            }
            self.write_batch(
                pipelines,
                batch,
                std::mem::take(&mut update.caps),
                Placement::Append,
            );
            self.apply_cut_updates(std::mem::take(&mut update.cuts));
        }
        for patch in &mut update.patches {
            match patch.role {
                Role::Merged => self.replace_patch(patch),
                Role::Column => {
                    self.transitions
                        .column(&self.device, pipelines, patch, &self.queue);
                }
                Role::Seam => self.transitions.seam(&self.device, &self.queue, patch),
            }
        }
        permit.submit(&self.queue).map_err(RenderError::Device)
    }

    pub(super) fn ground_revision(&self) -> u64 {
        self.ground_revision
    }

    /// The blocks that a cut at layer `y` goes through. Each texel holds 16 of them along x, and
    /// bit 16 where their column is loaded.
    pub(super) fn ground(&self, y: i32) -> Vec<u8> {
        let mut texels = vec![0; (GROUND_SIDE * GROUND_SIDE * 4) as usize];
        for (&(cx, _, cz), cells) in &self.ground {
            write_ground_tile(&mut texels, cx, cz, cells.rows(y));
        }
        texels
    }

    fn apply_cut_updates(&mut self, updates: Vec<CutUpdate>) {
        for update in updates {
            for part in update.parts {
                let Some(current) = self.cut_part(update.coord, part.part_index) else {
                    continue;
                };
                let same = cut_matches(current, &part);
                let hide = part.index_count < current.index_count;
                let key = (update.coord, part.part_index);
                if same {
                    self.pending_cuts.remove(&key);
                    continue;
                }
                if hide && self.transitions.near(update.coord) {
                    self.pending_cuts.insert(key, part);
                } else {
                    self.pending_cuts.remove(&key);
                    self.write_cut_part(update.coord, &part);
                }
            }
        }
    }

    fn flush_settled_cuts(&mut self) -> bool {
        let keys: Vec<(Coord, usize)> = self.pending_cuts.keys().copied().collect();
        let mut changed = false;
        for key @ (coord, _) in keys {
            if !self.batch_by_coord.contains_key(&coord) {
                self.pending_cuts.remove(&key);
                continue;
            }
            if !self.transitions.near(coord)
                && let Some(part) = self.pending_cuts.remove(&key)
            {
                self.write_cut_part(coord, &part);
                changed = true;
            }
        }
        changed
    }

    fn cut_part(&self, coord: Coord, part_index: usize) -> Option<&Part> {
        let batch = self.batch_by_coord.get(&coord)?;
        self.batches
            .get(*batch)?
            .indexed
            .as_ref()?
            .parts
            .get(part_index)
    }

    fn write_cut_part(&mut self, coord: Coord, update: &CutPartUpdate) {
        let Some(batch) = self.batch_by_coord.get(&coord).copied() else {
            return;
        };
        let Some(batch) = self.batches.get_mut(batch).and_then(|b| b.indexed.as_mut()) else {
            return;
        };
        let Some(part) = batch.parts.get_mut(update.part_index) else {
            return;
        };
        let indices = upload_indices(&self.device, &self.queue, part.recut(update));
        part.own_indices = indices;
    }

    fn rebuild_batch_index(&mut self) {
        self.batch_by_coord.clear();
        for (index, batch) in self.batches.iter().enumerate() {
            if let Some(coord) = batch.coord {
                self.batch_by_coord.insert(coord, index);
            }
        }
    }

    pub(super) fn advance(
        &mut self,
        dt: f32,
        reduced_motion: bool,
        transition: ColumnTransition,
    ) -> bool {
        self.transition = transition;
        let moved = self.transitions.advance(&self.queue, dt, reduced_motion);
        let flushed = self.flush_settled_cuts();
        moved || flushed
    }
}

impl Scene {
    #[cfg(target_arch = "wasm32")]
    pub(super) fn geometry_bytes(&self) -> u64 {
        let mut bytes = 0;
        for batch in self
            .batches
            .iter()
            .filter_map(|batch| batch.indexed.as_ref())
        {
            bytes += PART_UNIFORM_BYTES;
            if let Some(geometry) = &batch.geometry {
                bytes += geometry.size();
            }
            for part in &batch.parts {
                if let Some(indices) = &part.own_indices {
                    bytes += indices.size();
                }
            }
            // Only the first batch in a shared cut buffer starts at byte zero.
            if let Some(buffer) = &batch.exposed.geometry
                && batch.exposed.parts[0].vertex_offset == 0
            {
                bytes += buffer.0.size();
            }
        }
        bytes
    }

    /// Attached batches, then those of columns on their way out, each with whether it leaves.
    fn all_batches(&self) -> impl Iterator<Item = (&GeometryBatch, bool)> {
        #[cfg(not(target_arch = "wasm32"))]
        let leaving = self.transitions.batches().map(|(batch, _)| (batch, true));
        #[cfg(target_arch = "wasm32")]
        let leaving = std::iter::empty();
        self.batches
            .iter()
            .map(|batch| (batch, false))
            .chain(leaving)
    }

    /// Whether everything in the scene has the vertex layout shader packs read.
    pub(crate) fn pack_ready(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if !self.patches.is_empty() {
            return false;
        }
        self.all_batches().all(|(batch, _)| {
            batch
                .indexed
                .as_ref()
                .is_some_and(|batch| batch.layout == MeshLayout::Shaded)
        })
    }

    /// The parts to draw with a shader pack, for a scene that is [`Self::pack_ready`].
    ///
    /// Opaque and cutout parts come first. Blended ones follow, back to front by batch as seen
    /// from the eye of the last [`Self::sort_blended`]. Parts across the edge of `section` are
    /// included whole. Caps come from the last [`Self::expose`].
    pub(crate) fn pack_draws<'a>(
        &'a self,
        frustum: &Frustum,
        section: Option<LayerRange>,
        hidden: HiddenLiquids,
    ) -> impl Iterator<Item = PackDraw<'a>> + use<'a> {
        let frustum = *frustum;
        #[cfg(not(target_arch = "wasm32"))]
        let [_, travel] = self.transition.uniform();
        #[cfg(target_arch = "wasm32")]
        let travel = 0.0;
        let in_view = move |bounds, displaced: f32| {
            in_section(section, bounds) && transition::in_view(&frustum, bounds, displaced > 0.0)
        };
        let mut far_to_near: Vec<Placed<'a>> = self
            .all_batches()
            .filter_map(|(batch, leaving)| {
                #[cfg(not(target_arch = "wasm32"))]
                let displaced = batch
                    .coord
                    .map_or(0.0, |coord| self.transitions.displacement(coord));
                #[cfg(target_arch = "wasm32")]
                let displaced = 0.0;
                if !in_view(batch.bounds, displaced) {
                    return None;
                }
                let indexed = batch.indexed.as_ref()?;
                if indexed.parts.is_empty() && indexed.exposed.geometry.is_none() {
                    return None;
                }
                Some(Placed {
                    batch: indexed,
                    distance: distance_squared(batch.centre, self.eye),
                    displaced,
                    leaving,
                })
            })
            .collect();
        far_to_near.sort_unstable_by(|a, b| b.distance.total_cmp(&a.distance));
        let indices = 0..far_to_near.len();
        let solid = indices.clone().rev().map(|index| (index, false));
        let blended = indices.map(|index| (index, true));
        solid.chain(blended).flat_map(move |(index, blended)| {
            let Placed {
                batch,
                displaced,
                leaving,
                ..
            } = far_to_near[index];
            let parts = batch.parts.iter().map(move |part| (batch.geometry(), part));
            // Everything else lies behind the plane of the cut.
            parts
                .chain(batch.exposed.draws(section))
                .filter(move |(_, part)| {
                    (part.alpha_mode == 2) == blended
                        && part.index_count != 0
                        && !part.liquid.is_some_and(|liquid| hidden.hides(liquid))
                        && in_view(part.bounds, displaced)
                })
                .map(move |(geometry, part)| {
                    let (index_buffer, indices) = part.indices(geometry);
                    PackDraw {
                        geometry,
                        vertices: part.vertices(),
                        index_buffer,
                        indices,
                        index_format: part.index_format,
                        index_count: part.index_count,
                        class: part.class,
                        alpha_mode: part.alpha_mode,
                        liquid: part.liquid,
                        texture: part.texture_index,
                        origin: batch.origin,
                        extent: batch.extent,
                        drop: displaced * travel,
                        opacity: 1.0 - displaced,
                        leaving,
                    }
                })
        })
    }

    /// The texture's stored values without sRGB decoding, as shader packs expect them.
    pub(crate) fn pack_texture(&self, index: u32) -> Option<&wgpu::TextureView> {
        let texture = self.textures.get(index as usize)?.as_ref()?;
        Some(texture.stored.get_or_init(|| {
            texture.texture.create_view(&wgpu::TextureViewDescriptor {
                format: Some(wgpu::TextureFormat::Rgba8Unorm),
                ..Default::default()
            })
        }))
    }

    /// Brings the quads of blended parts near `eye` into back-to-front order, a few batches per
    /// call and the nearest first. Call before every [`Self::pack_draws`] from a new eye.
    pub(crate) fn sort_blended(&mut self, eye: [f32; 3]) {
        self.eye = eye;
        for _ in 0..SORT_BATCHES {
            let nearest = self
                .batches
                .iter_mut()
                .filter_map(|batch| Some((batch.sort_due(eye)?, batch)))
                .min_by(|(a, _), (b, _)| a.total_cmp(b));
            let Some(batch) = nearest.and_then(|(_, batch)| batch.indexed.as_mut()) else {
                return;
            };
            batch.sort(&self.device, &self.queue, eye);
        }
    }
}

impl Scene {
    /// Writes out the caps of batches with shader attributes for a cut to `section`. Call before
    /// drawing it.
    ///
    /// They sample the atlas and cannot merge, so only those of the current cut are kept.
    pub(crate) fn expose(&mut self, section: Option<LayerRange>) {
        let mut stale = self
            .batches
            .iter_mut()
            .filter_map(|batch| batch.indexed.as_mut())
            .filter(|batch| batch.shaded_caps.is_some() && batch.exposed.section != section)
            .peekable();
        while stale.peek().is_some() {
            let mut bytes = Vec::new();
            let mut written = Vec::new();
            while bytes.len() < CAP_BUFFER
                && let Some(batch) = stale.next()
            {
                batch.exposed = Exposed {
                    section,
                    ..Exposed::default()
                };
                let (Some(caps), Some(section)) = (&batch.shaded_caps, section) else {
                    continue;
                };
                let caps = caps.expose(section.low, section.high);
                if caps.parts.is_empty() {
                    continue;
                }
                let stride = SHADER_VERTEX_STRIDE as u32;
                let parts = caps.parts.iter();
                batch.exposed.parts = parts
                    .map(|part| Part::stored(part, stride, bytes.len()))
                    .collect();
                if bytes.is_empty() {
                    bytes = caps.geometry;
                } else {
                    bytes.extend_from_slice(&caps.geometry);
                }
                written.push(batch);
            }
            // Too large a layer for the device stays open.
            if bytes.is_empty() || bytes.len() as u64 > self.device.limits().max_buffer_size {
                continue;
            }
            let geometry = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("exposed caps"),
                size: bytes.len() as u64,
                usage: wgpu::BufferUsages::VERTEX
                    | wgpu::BufferUsages::INDEX
                    | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.queue.write_buffer(&geometry, 0, &bytes);
            #[cfg(target_arch = "wasm32")]
            let geometry = Rc::new(OwnedBuffer(geometry));
            for batch in written {
                batch.exposed.geometry = Some(geometry.clone());
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn animating(&self) -> bool {
        !self.transitions.idle()
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn replace_patch(&mut self, patch: &mut Patch) {
        if patch.instances.is_empty() {
            self.patches.remove(&patch.coord);
            return;
        }
        let gpu = TerrainPatch::upload(&self.device, &self.queue, patch);
        self.patches.insert(patch.coord, gpu);
    }

    /// Whether any attached standard batch or terrain patch can still draw.
    pub(crate) fn has_visible_batch(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if !self.patches.is_empty() {
            return true;
        }
        !self.batches.is_empty()
    }

    /// Builds the ground-grid geometry from the completed model bounds.
    /// Keeps it within a block of the model footprint so the plane cannot
    /// stretch behind a cutoff and read as part of the section.
    pub fn finish(&mut self, metadata: &PreviewInfo) {
        let half_x = (metadata.max[0] - metadata.min[0]).max(0.0) * 0.5 + 1.0;
        let half_z = (metadata.max[2] - metadata.min[2]).max(0.0) * 0.5 + 1.0;
        let extent = half_x.max(half_z) * 2.0;
        let step = (extent / 128.0).ceil().max(1.0);
        let x_steps = (half_x / step).ceil() as i32;
        let z_steps = (half_z / step).ceil() as i32;
        let x_edge = x_steps as f32 * step;
        let z_edge = z_steps as f32 * step;
        let y = (metadata.min[1] - metadata.max[1]) * 0.5 - 0.02;
        let mut lines =
            Vec::with_capacity(((z_steps * 2 + 1) * 6 + (x_steps * 2 + 1) * 6) as usize);
        for line in -z_steps..=z_steps {
            let offset = line as f32 * step;
            lines.extend_from_slice(&[-x_edge, y, offset, x_edge, y, offset]);
        }
        for line in -x_steps..=x_steps {
            let offset = line as f32 * step;
            lines.extend_from_slice(&[offset, y, -z_edge, offset, y, z_edge]);
        }
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ground grid"),
            size: lines.len() as u64 * 4,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bytes = lines
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect::<Vec<u8>>();
        self.queue.write_buffer(&buffer, 0, &bytes);
        self.grid = Some(Grid {
            buffer: OwnedBuffer(buffer),
            count: lines.len() as u32 / 3,
        });
    }

    /// Draws the grid and the parts of batches that intersect the camera
    /// frustum. Bounds stay in source coordinates, like the batch infos.
    pub fn draw(
        &self,
        pipelines: &Pipelines,
        pass: &mut wgpu::RenderPass,
        camera: &Camera,
    ) -> Result<(), RenderError> {
        self.draw_frame(pipelines, pass, camera, false, ColumnTransition::default())
    }

    pub(super) fn draw_frame(
        &self,
        pipelines: &Pipelines,
        pass: &mut wgpu::RenderPass,
        camera: &Camera,
        animate: bool,
        transition: ColumnTransition,
    ) -> Result<(), RenderError> {
        if camera.grid_visible()
            && let Some(grid) = self.grid.as_ref()
        {
            pass.set_pipeline(pipelines.grid_pipeline());
            pass.set_bind_group(0, pipelines.grid_camera(), &[]);
            pass.set_vertex_buffer(0, grid.buffer.slice(..));
            pass.draw(0..grid.count, 0..1);
        }
        pass.set_bind_group(0, pipelines.scene_camera(), &[]);
        let mut draw = Draw {
            pipelines,
            frustum: camera.frustum(),
            section: camera.drawn_layers(),
            hidden: camera.hidden_liquids(),
            shadow: false,
            animating: false,
            interior: transition.shows_interior(),
            in_flight: false,
            pipeline: None,
            texture: None,
        };
        self.draw_geometry(&mut draw, pass, camera, animate);
        Ok(())
    }

    #[cfg(target_arch = "wasm32")]
    fn draw_geometry(
        &self,
        draw: &mut Draw,
        pass: &mut wgpu::RenderPass,
        _camera: &Camera,
        _animate: bool,
    ) {
        pass.set_bind_group(3, &draw.pipelines.settled, &[]);
        for phase in [Phase::Solid].into_iter().chain(Phase::BLENDED) {
            for batch in &self.batches {
                self.draw_batch(draw, pass, batch, None, phase);
            }
            if draw.shadow {
                break;
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn draw_geometry(
        &self,
        draw: &mut Draw,
        pass: &mut wgpu::RenderPass,
        camera: &Camera,
        animate: bool,
    ) {
        let transitions = self.playing(animate);
        draw.animating = transitions.is_some();
        self.draw_solid(draw, pass, camera, transitions);
        if draw.shadow {
            return;
        }
        let tile_motion = |coord: Option<Coord>| transitions.and_then(|t| t.binding(tile(coord?)));
        for phase in Phase::BLENDED {
            let active = self
                .batches
                .iter()
                .map(|batch| (batch, tile_motion(batch.coord)));
            let leaving = transitions.into_iter().flat_map(Transitions::batches);
            for (batch, motion) in active.chain(leaving) {
                self.draw_batch(draw, pass, batch, motion, phase);
            }
        }
    }

    /// Draws everything that casts a shadow: opaque and cutout geometry inside `frustum`.
    pub(super) fn draw_shadows(
        &self,
        pipelines: &Pipelines,
        pass: &mut wgpu::RenderPass,
        camera: &Camera,
        frustum: Frustum,
        animate: bool,
    ) {
        pass.set_bind_group(0, pipelines.sun_camera(), &[]);
        let mut draw = Draw {
            pipelines,
            frustum,
            section: camera.drawn_layers(),
            hidden: camera.hidden_liquids(),
            shadow: true,
            animating: false,
            interior: false,
            in_flight: false,
            pipeline: None,
            texture: None,
        };
        self.draw_geometry(&mut draw, pass, camera, animate);
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn playing(&self, animate: bool) -> Option<&Transitions> {
        (animate && self.transitions.has_tiles()).then_some(&self.transitions)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn draw_solid(
        &self,
        draw: &mut Draw,
        pass: &mut wgpu::RenderPass,
        camera: &Camera,
        transitions: Option<&Transitions>,
    ) {
        pass.set_bind_group(3, &draw.pipelines.settled, &[]);
        let tile_motion = |coord: Option<Coord>| transitions.and_then(|t| t.binding(tile(coord?)));
        let moving = |batch: &GeometryBatch| {
            transitions.is_some_and(|t| batch.coord.is_some_and(|c| t.moving(c)))
        };
        for (key, patch) in &self.patches {
            let motion = transitions.and_then(|t| t.binding(*key));
            self.draw_patch(draw, pass, patch, Role::Merged, motion);
        }
        for (patch, motion) in transitions.into_iter().flat_map(Transitions::seams) {
            self.draw_patch(draw, pass, patch, Role::Seam, Some(motion));
        }
        for batch in self.batches.iter().filter(|batch| !moving(batch)) {
            self.draw_batch(draw, pass, batch, tile_motion(batch.coord), Phase::Solid);
        }
        if let Some(transitions) = transitions {
            draw.in_flight = true;
            for flight in self.flights(transitions, camera) {
                if let Some(patch) = flight.terrain {
                    self.draw_patch(draw, pass, patch, Role::Column, Some(flight.motion));
                }
                if let Some(batch) = flight.batch {
                    self.draw_batch(draw, pass, batch, Some(flight.motion), Phase::Solid);
                }
            }
            draw.in_flight = false;
        }
    }

    /// Columns in flight, back to front along the viewing rays.
    ///
    /// They fade while still writing depth, so they draw after all settled
    /// opaque geometry and back to front: anything drawn behind one later
    /// fails the depth test and leaves a hole in the fade.
    #[cfg(not(target_arch = "wasm32"))]
    fn flights<'a>(&'a self, transitions: &'a Transitions, camera: &Camera) -> Vec<Flight<'a>> {
        let eye = camera.eye64();
        let parallel = camera
            .is_orthographic()
            .then(|| camera.forward().map(f64::from));
        let mut flights: Vec<_> = transitions
            .columns()
            .map(|(coord @ (x, _, z), terrain, batch, motion)| {
                let dx = f64::from(x) * 16.0 + 8.0 - eye[0];
                let dz = f64::from(z) * 16.0 + 8.0 - eye[2];
                Flight {
                    coord,
                    distance: match parallel {
                        Some([x, _, z]) => dx * x + dz * z,
                        None => dx * dx + dz * dz,
                    },
                    terrain,
                    batch,
                    motion,
                }
            })
            .collect();
        for batch in &self.batches {
            let Some(coord) = batch.coord.filter(|&c| transitions.moving(c)) else {
                continue;
            };
            if let Some(flight) = flights.iter_mut().find(|f| f.coord == coord) {
                flight.batch = Some(batch);
            }
        }
        flights.sort_unstable_by(|a, b| b.distance.total_cmp(&a.distance));
        flights
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn draw_patch(
        &self,
        draw: &mut Draw,
        pass: &mut wgpu::RenderPass,
        patch: &TerrainPatch,
        role: Role,
        motion: Option<&wgpu::BindGroup>,
    ) {
        if !draw.in_view(patch.bounds, role == Role::Column) {
            return;
        }
        self.draw_instances(
            draw,
            pass,
            &patch.instances,
            patch.draws.iter(),
            role,
            motion,
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn draw_instances<'a>(
        &self,
        draw: &mut Draw,
        pass: &mut wgpu::RenderPass,
        instances: &wgpu::Buffer,
        draws: impl Iterator<Item = &'a TextureDraw>,
        role: Role,
        motion: Option<&wgpu::BindGroup>,
    ) {
        let interior = draw.interior && role == Role::Column;
        if draw.pipeline != Some(Bound::Terrain(interior)) {
            let terrain = &draw.pipelines.terrain;
            pass.set_pipeline(if draw.shadow {
                &terrain.shadow
            } else if interior {
                &terrain.interior
            } else {
                &terrain.opaque
            });
            pass.set_bind_group(1, &terrain.part, &[0]);
            draw.pipeline = Some(Bound::Terrain(interior));
        }
        if draw.animating {
            pass.set_bind_group(3, motion.unwrap_or(&draw.pipelines.settled), &[]);
        }
        pass.set_vertex_buffer(0, instances.slice(..));
        for (texture_index, range) in draws {
            draw.bind_texture(pass, &self.textures, *texture_index);
            pass.draw(role.vertices(), range.clone());
        }
    }

    fn draw_batch(
        &self,
        draw: &mut Draw,
        pass: &mut wgpu::RenderPass,
        batch: &GeometryBatch,
        motion: Option<&wgpu::BindGroup>,
        phase: Phase,
    ) {
        let blended = phase != Phase::Solid;
        if (blended && !batch.indexed.as_ref().is_some_and(|b| b.has_blend))
            || !draw.in_view(batch.bounds, motion.is_some())
        {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if !blended && let (Some(caps), Some(section)) = (&batch.caps, draw.section) {
            let ranges = caps.at(section.high);
            if !ranges.is_empty() {
                self.draw_instances(
                    draw,
                    pass,
                    &caps.instances,
                    ranges.iter().map(|(_, draw)| draw),
                    Role::Column,
                    motion,
                );
            }
        }
        let Some(batch) = &batch.indexed else {
            return;
        };
        // Opaque terrain is ordinary geometry here, and the cutout pipeline draws both sides.
        let both_sides = draw.interior && draw.in_flight && batch.layout == MeshLayout::Shaded;
        let mut bound = false;
        for (geometry, part, indices, instance) in batch.draws(draw.section, phase) {
            if part.index_count == 0 || part.liquid.is_some_and(|liquid| draw.hidden.hides(liquid))
            {
                continue;
            }
            if !bound {
                pass.set_bind_group(1, &batch.transform, &[0]);
                if draw.animating {
                    pass.set_bind_group(3, motion.unwrap_or(&draw.pipelines.settled), &[]);
                }
                bound = true;
            }
            let alpha_mode = if both_sides {
                part.alpha_mode.max(1)
            } else {
                part.alpha_mode
            };
            let key = Bound::Scene(batch.layout, alpha_mode);
            if draw.pipeline != Some(key) {
                pass.set_pipeline(if draw.shadow {
                    draw.pipelines
                        .shadow_pipeline(&self.device, batch.layout, alpha_mode)
                } else {
                    draw.pipelines.scene_pipeline(batch.layout, alpha_mode)
                });
                draw.pipeline = Some(key);
            }
            draw.bind_texture(pass, &self.textures, part.texture_index);
            pass.set_vertex_buffer(0, geometry.slice(part.vertices()));
            let (buffer, bytes) = part.indices(geometry);
            pass.set_index_buffer(buffer.slice(bytes), part.index_format);
            pass.draw_indexed(indices, 0, instance..instance + 1);
        }
    }
}

/// Matches `ground_row` in `model.wgsl`. Rows run left to right within each column's tile.
#[cfg(not(target_arch = "wasm32"))]
fn write_ground_tile(texels: &mut [u8], cx: i32, cz: i32, rows: [u16; 16]) {
    let tile = GROUND_TILE as usize;
    let [x, z] = [cx, cz].map(|at| at.rem_euclid(GROUND_COLUMNS as i32) as usize * tile);
    for (row, bits) in rows.into_iter().enumerate() {
        let at = ((z + row / tile) * GROUND_SIDE as usize + x + row % tile) * 4;
        texels[at..at + 4].copy_from_slice(&(u32::from(bits) | 1 << 16).to_le_bytes());
    }
}

/// A column in flight and the geometry it draws with; see [`Scene::flights`].
#[cfg(not(target_arch = "wasm32"))]
struct Flight<'a> {
    coord: Coord,
    distance: f64,
    terrain: Option<&'a TerrainPatch>,
    batch: Option<&'a GeometryBatch>,
    motion: &'a wgpu::BindGroup,
}

#[derive(Clone, Copy, PartialEq)]
enum Bound {
    /// Whether the terrain pipeline draws back faces.
    #[cfg(not(target_arch = "wasm32"))]
    Terrain(bool),
    Scene(MeshLayout, u32),
}

/// Render pass state carried across one frame's draws.
struct Draw<'a> {
    pipelines: &'a Pipelines,
    frustum: Frustum,
    section: Option<LayerRange>,
    hidden: HiddenLiquids,
    /// Depth only, from the sun.
    shadow: bool,
    animating: bool,
    /// In-flight columns draw back faces; see [`ColumnTransition::shows_interior`].
    interior: bool,
    /// Drawing the columns of [`Scene::flights`].
    in_flight: bool,
    pipeline: Option<Bound>,
    texture: Option<u32>,
}

impl Draw<'_> {
    fn in_view(&self, bounds: ([f32; 3], [f32; 3]), moving: bool) -> bool {
        in_section(self.section, bounds) && transition::in_view(&self.frustum, bounds, moving)
    }

    fn bind_texture(
        &mut self,
        pass: &mut wgpu::RenderPass,
        textures: &[Option<BlockTexture>],
        index: u32,
    ) {
        if self.texture != Some(index) {
            let texture = textures[index as usize].as_ref();
            pass.set_bind_group(2, texture.map(|texture| &texture.binding), &[]);
            self.texture = Some(index);
        }
    }
}

/// Whether any of the box can belong to a layer of `section`.
pub(super) fn in_section(section: Option<LayerRange>, (min, max): ([f32; 3], [f32; 3])) -> bool {
    section
        .is_none_or(|range| min[1] <= range.high as f32 + 0.5 && max[1] >= range.low as f32 - 0.5)
}

#[cfg(not(target_arch = "wasm32"))]
fn cut_matches(part: &Part, update: &CutPartUpdate) -> bool {
    part.index_count == update.index_count
        && part.cut_indices.as_deref() == Some(update.indices.as_slice())
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::render::context::TARGET_FORMAT;
    use crate::render::context::tests::{SIDE, capture, column, load};
    use crate::world::terrain::tests::{cut_cells, shaded};
    use litematica_preview_core::CutGroup;

    #[test]
    fn opposite_cut_columns_keep_their_own_rows_across_zero() {
        let radius = crate::preferences::WorldSettings::MAX_DISTANCE as i32;
        let mut texels = vec![0; (GROUND_SIDE * GROUND_SIDE * 4) as usize];
        let west = Cells::flat(0, 15..16, 3..5);
        let east = Cells::flat(0, 0..2, 15..16);
        write_ground_tile(&mut texels, -radius, -1, west.rows(0));
        write_ground_tile(&mut texels, radius, -1, east.rows(0));

        let side = GROUND_SIDE as usize;
        let word = |x: usize, z: usize| {
            let at = (z * side + x) * 4;
            u32::from_le_bytes(texels[at..at + 4].try_into().unwrap())
        };
        let east = radius as usize * 4;
        let west = side - east;
        assert_eq!(word(west + 3, side - 4), 0x1_8000);
        assert_eq!(word(west, side - 3), 0x1_8000);
        assert_eq!(word(east + 3, side - 1), 0x1_0003);
        assert_eq!(word(east, side - 3), 0x1_0000);
        assert_eq!(word(east, 0), 0);
    }

    fn part(indices: Vec<u8>) -> Part {
        Part {
            alpha_mode: 2,
            class: PartClass::Terrain,
            liquid: None,
            bounds: ([0.0; 3], [0.0; 3]),
            texture_index: 0,
            vertex_offset: 0,
            vertex_length: 0,
            index_offset: 0,
            index_count: 6,
            index_size: 2,
            index_format: wgpu::IndexFormat::Uint16,
            cut_indices: Some(indices),
            sorter: None,
            own_indices: None,
        }
    }

    /// A scene holding `batches`, without the upload window.
    fn scene(gpu: &rune::Gpu, batches: &[MeshBatch]) -> (Scene, Pipelines) {
        let pipelines = Pipelines::new(
            &gpu.device,
            &gpu.queue,
            1,
            TARGET_FORMAT,
            wgpu::TextureFormat::Depth32Float,
        );
        let mut scene = Scene::new(gpu.device.clone(), gpu.queue.clone());
        for batch in batches {
            scene.validate_batch(batch).expect("a well formed batch");
            scene.write_batch(&pipelines, batch, Caps::default(), Placement::Append);
        }
        (scene, pipelines)
    }

    /// Contains every position the tests use.
    fn everywhere() -> Frustum {
        let scale = 1.0 / 1024.0;
        let mut matrix = [0.0; 16];
        for axis in 0..3 {
            matrix[axis * 5] = scale;
        }
        (matrix[14], matrix[15]) = (0.5, 1.0);
        Frustum::from_view_projection(&matrix, [0.0; 3])
    }

    /// A floor in layer 0, water in layer 1 and glass in layer 3 over the whole column.
    fn pool(x: i32) -> MeshBatch {
        let all = [0.0, 16.0];
        let mut batch = shaded(column((x, 0), &[(all, 0), (all, 1), (all, 3)]));
        let layers = [
            (0, None, 0.5),
            (2, Some(Liquid::Water), 1.5),
            (2, None, 3.5),
        ];
        for (part, (alpha_mode, liquid, y)) in batch.parts.iter_mut().zip(layers) {
            part.alpha_mode = alpha_mode;
            part.liquid = liquid;
            (part.min[1], part.max[1]) = (y, y);
        }
        batch
    }

    #[test]
    fn a_shader_batch_validates_until_it_is_truncated() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let (scene, _) = scene(&gpu, &[]);
        let mut batch = pool(0);
        scene.validate_batch(&batch).expect("a complete batch");
        batch.geometry.truncate(batch.geometry.len() - 4);
        assert!(scene.validate_batch(&batch).is_err());
    }

    #[test]
    fn blended_pack_draws_run_back_to_front_without_hidden_liquids_or_cut_layers() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let (mut scene, _) = scene(&gpu, &[pool(1), pool(0), pool(2)]);
        let water = Some(Liquid::Water);
        let draws = |scene: &Scene, section, hidden| {
            let draws = scene.pack_draws(&everywhere(), section, hidden);
            let (blended, solid): (Vec<_>, Vec<_>) = draws.partition(|draw| draw.alpha_mode == 2);
            let blended: Vec<_> = blended
                .iter()
                .map(|draw| ((draw.origin[0] + 0.5) as i32 / 16, draw.liquid))
                .collect();
            (blended, solid.len())
        };
        let shown = HiddenLiquids::default();

        scene.sort_blended([-20.0, 10.0, 8.0]);
        let (blended, solid) = draws(&scene, None, shown);
        let expected = [2, 1, 0].map(|x| [(x, water), (x, None)]).concat();
        assert_eq!((blended, solid), (expected, 3));
        scene.sort_blended([80.0, 10.0, 8.0]);
        let (blended, _) = draws(&scene, None, shown);
        assert_eq!(blended, [0, 1, 2].map(|x| [(x, water), (x, None)]).concat());

        let dry = [(0, None), (1, None), (2, None)];
        let hidden = HiddenLiquids {
            water: true,
            lava: false,
        };
        assert_eq!(draws(&scene, None, hidden), (dry.to_vec(), 3));
        let glass = Some(LayerRange::new(3, 4));
        assert_eq!(draws(&scene, glass, shown), (dry.to_vec(), 0));
    }

    #[test]
    fn one_default_batch_keeps_the_scene_from_a_shader_pack() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let (mut scene, pipelines) = scene(&gpu, &[pool(0), pool(1)]);
        assert!(scene.pack_ready());
        let default = column((2, 0), &[([0.0, 16.0], 0)]);
        scene.write_batch(&pipelines, &default, Caps::default(), Placement::Append);
        assert!(!scene.pack_ready());
    }

    #[test]
    fn hiding_a_cell_of_a_sorted_part_leaves_the_others_in_order() {
        let batch = shaded(cut_cells((0, 0, 0), CutGroup::Water, &[1.0; 3]));
        let mut part = Part::new(&batch, &batch.parts[0], MeshLayout::Shaded);
        let all = part.cut_indices.clone().expect("a cut part");
        let cells = all.as_chunks::<12>().0;
        let sort = |part: &mut Part, z| {
            let sorter = part.sorter.as_mut().expect("a sorted part");
            sorter.sort([15.5, 0.0, z]);
            quads(sorter.indices(), 2)
        };
        assert_eq!(sort(&mut part, -50.0), [2, 1, 0]);

        let update = CutPartUpdate {
            part_index: 0,
            index_count: 12,
            indices: [cells[0], cells[2]].concat(),
        };
        assert_eq!(quads(part.recut(&update), 2), [2, 0]);
        assert_eq!(part.index_count, 12);
        assert_eq!(sort(&mut part, 50.0), [0, 2]);

        let restored = CutPartUpdate {
            part_index: 0,
            index_count: 18,
            indices: all.clone(),
        };
        assert_eq!(part.recut(&restored), all);
    }

    #[test]
    fn built_in_lighting_draws_a_shader_batch_like_its_default_twin() {
        let Some(gpu) = rune::Gpu::test_headless() else {
            return;
        };
        let mut camera = Camera::new();
        camera.resize(SIDE as f32, SIDE as f32);
        camera.set_world([7.5, 0.5, 7.5], 24.0, true);
        let render = |batch: &MeshBatch| capture(&mut load(&gpu, batch, Caps::default()), &camera);
        let default = || column((0, 0), &[([0.0, 16.0], 0), ([6.0, 10.0], 4)]);
        let mut batch = shaded(default());
        let expected = render(&default());
        assert!(expected.iter().any(|&value| value != 0));
        assert!(render(&batch) == expected);

        let part = batch.parts[0];
        for vertex in batch.geometry[part.vertex_offset..part.index_offset]
            .as_chunks_mut::<{ litematica_preview_core::SHADER_VERTEX_STRIDE }>()
            .0
        {
            vertex[26] = 64;
        }
        let brightness = |image: &[u8]| image.iter().map(|&value| u64::from(value)).sum::<u64>();
        assert!(brightness(&render(&batch)) < brightness(&expected));
    }

    #[test]
    fn equal_counts_with_different_cells_are_not_equal() {
        let current = part(vec![0, 0, 1, 0, 2, 0]);
        let same = CutPartUpdate {
            part_index: 0,
            index_count: 6,
            indices: vec![0, 0, 1, 0, 2, 0],
        };
        let replaced = CutPartUpdate {
            part_index: 0,
            index_count: 6,
            indices: vec![4, 0, 5, 0, 6, 0],
        };
        assert!(cut_matches(&current, &same));
        assert!(!cut_matches(&current, &replaced));
    }
}
