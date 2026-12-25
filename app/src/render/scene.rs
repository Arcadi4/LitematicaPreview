//! Live GPU geometry appended directly from Core mesh batches.

pub(super) mod transition;

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use crate::render::camera::{Camera, Frustum};
use crate::render::context::RenderError;
use crate::render::pipelines::{GROUND_COLUMNS, PART_UNIFORM_BYTES, Pipelines};
use crate::render::upload::UploadPermit;
use crate::section::{HiddenLiquids, LayerRange};
use crate::world::surface::Cells;
use crate::world::terrain::{
    Caps, CutPartUpdate, CutUpdate, Patch, Role, TerrainUpdate, TextureDraw, at_layer, tile,
};
use litematica_preview_core::{CapRange, CutSide, Liquid, MeshBatch, PreviewInfo, Texture};
use rune::wgpu;
pub use transition::ColumnTransition;
use transition::Transitions;

type Coord = (i32, i32, i32);

/// Chunk XZ, local XZ and layer, sizes, normal and tint. See `Patch::pack`.
const TERRAIN_INSTANCE_STRIDE: usize = 24;

/// One mesh part.
struct Part {
    alpha_mode: u32,
    liquid: Option<Liquid>,
    texture_index: u32,
    vertex_offset: u64,
    vertex_length: u64,
    index_offset: u64,
    index_count: u32,
    /// Index width in bytes, used to slice the packed geometry buffer.
    index_size: u32,
    index_format: wgpu::IndexFormat,
    /// Current packed index bytes of a tagged cut part.
    cut_indices: Option<Vec<u8>>,
    /// Replaces the batch's own indices once the cut changed. Each change gets a new buffer,
    /// because a frame recorded earlier may still be waiting to draw the old one.
    cut_buffer: Option<wgpu::Buffer>,
}

/// One Core batch's retained GPU geometry.
struct GeometryBatch {
    indexed: Option<IndexedBatch>,
    caps: Option<Caps<wgpu::Buffer>>,
    /// Source chunk coordinate for streamed batches.
    coord: Option<Coord>,
    /// Source-space geometry bounds for frustum culling.
    bounds: ([f32; 3], [f32; 3]),
}

impl GeometryBatch {
    fn bytes(&self) -> u64 {
        self.indexed.as_ref().map_or(0, |b| b.geometry.size())
            + self.caps.as_ref().map_or(0, |c| c.instances.size())
    }
}

struct IndexedBatch {
    geometry: wgpu::Buffer,
    compact: bool,
    transform: wgpu::BindGroup,
    has_blend: bool,
    parts: Vec<Part>,
    ordinary: usize,
    caps: Vec<CapRange>,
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

impl IndexedBatch {
    fn draws(
        &self,
        section: Option<LayerRange>,
        phase: Phase,
    ) -> impl Iterator<Item = (&Part, Range<u32>)> {
        let caps = section.map_or(&[][..], |section| {
            at_layer(&self.caps, section.high, |range| range.layer)
        });
        let caps = caps
            .iter()
            .map(|range| (&self.parts[range.part], range))
            .filter(move |(part, _)| Phase::of(part, true) == phase)
            .map(|(part, range)| {
                let indices = range.first_index..range.first_index + range.index_count;
                (part, indices)
            });
        let ordinary = self.parts[..self.ordinary]
            .iter()
            .filter(move |part| Phase::of(part, false) == phase)
            .map(|part| (part, 0..part.index_count));
        caps.chain(ordinary)
    }
}

/// One instanced terrain patch: a buffer of merged quads plus the texture
/// ranges drawn from it.
struct TerrainPatch {
    bounds: ([f32; 3], [f32; 3]),
    instances: wgpu::Buffer,
    /// Texture slot and instance range pairs, in draw order.
    draws: Vec<TextureDraw>,
}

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
    buffer: wgpu::Buffer,
    count: u32,
}

/// The GPU side of one progressively displayed preview load.
pub struct Scene {
    device: wgpu::Device,
    queue: wgpu::Queue,
    /// Stream-global texture slots; a slot fills with its first-use pixels.
    textures: Vec<Option<wgpu::BindGroup>>,
    batches: Vec<GeometryBatch>,
    batch_by_coord: HashMap<Coord, usize>,
    /// Streamed merged-quad patches, independent of standard batch identities.
    patches: HashMap<Coord, TerrainPatch>,
    transitions: Transitions,
    pending_cuts: HashMap<(Coord, usize), CutPartUpdate>,
    ground: HashMap<Coord, Arc<Cells>>,
    /// Bumped when `ground` changes.
    ground_revision: u64,
    grid: Option<Grid>,
}

impl Scene {
    pub fn new(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        Self {
            device,
            queue,
            textures: Vec::new(),
            batches: Vec::new(),
            batch_by_coord: HashMap::new(),
            patches: HashMap::new(),
            transitions: Transitions::default(),
            pending_cuts: HashMap::new(),
            ground: HashMap::new(),
            ground_revision: 0,
            grid: None,
        }
    }

    /// First-use textures land before geometry. No CPU mesh bytes are retained.
    pub fn attach_batch(
        &mut self,
        pipelines: &Pipelines,
        batch: &MeshBatch,
        permit: UploadPermit,
    ) -> Result<(), RenderError> {
        permit.check(&self.device).map_err(RenderError::Device)?;
        self.validate_batch(batch)?;
        self.write_batch(pipelines, batch, Caps::default());
        permit.submit(&self.queue).map_err(RenderError::Device)
    }

    /// Uploads a validated batch's first-use textures and packed geometry.
    fn write_batch(&mut self, pipelines: &Pipelines, batch: &MeshBatch, caps: Caps) {
        for texture in &batch.textures {
            self.write_texture(pipelines, texture);
        }

        if batch.parts.is_empty() && caps.instances.is_empty() {
            return;
        }
        let caps = (!caps.instances.is_empty()).then(|| Caps {
            instances: upload_instances(&self.device, &self.queue, &caps.instances),
            draws: caps.draws,
        });
        let indexed = (!batch.parts.is_empty()).then(|| {
            let geometry = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("mesh batch geometry"),
                size: batch.geometry.len() as u64,
                usage: wgpu::BufferUsages::VERTEX
                    | wgpu::BufferUsages::INDEX
                    | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.queue.write_buffer(&geometry, 0, &batch.geometry);
            let compact = batch.vertex_stride == 24;
            let (mut origin, extent) = if compact {
                (batch.origin, batch.extent)
            } else {
                ([0.0; 3], [1.0; 3])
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
            let mut has_blend = false;
            let mut parts = Vec::with_capacity(batch.parts.len());
            for part in &batch.parts {
                has_blend |= part.alpha_mode == 2;
                let cut_indices = (!part.cap && part.cut_side != CutSide::None).then(|| {
                    let start = part.index_offset;
                    let end = start + (part.index_count * part.index_size) as usize;
                    batch.geometry[start..end].to_vec()
                });
                parts.push(Part {
                    alpha_mode: part.alpha_mode,
                    liquid: part.liquid,
                    texture_index: part.texture_index,
                    vertex_offset: part.vertex_offset as u64,
                    vertex_length: part.vertex_count as u64 * batch.vertex_stride as u64,
                    index_offset: part.index_offset as u64,
                    index_count: part.index_count,
                    index_size: part.index_size,
                    index_format: if part.index_size == 2 {
                        wgpu::IndexFormat::Uint16
                    } else {
                        wgpu::IndexFormat::Uint32
                    },
                    cut_indices,
                    cut_buffer: None,
                });
            }
            let mut caps = batch.caps.clone();
            caps.sort_unstable_by_key(|r| (r.layer, r.part));
            IndexedBatch {
                geometry,
                compact,
                transform: pipelines.bind_part(&self.device, &uniform),
                has_blend,
                parts,
                ordinary: batch.parts.partition_point(|part| !part.cap),
                caps,
            }
        });
        if let Some(coord) = batch.chunk_coord {
            self.batch_by_coord.insert(coord, self.batches.len());
        }
        self.batches.push(GeometryBatch {
            indexed,
            caps,
            coord: batch.chunk_coord,
            bounds: (batch.info.min, batch.info.max),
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
            return Err(RenderError::malformed_batch(
                "the batch contained an unexpected texture size",
            ));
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
        let gpu = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("block texture"),
            size: wgpu::Extent3d {
                width: texture.width,
                height: texture.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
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
        let view = gpu.create_view(&wgpu::TextureViewDescriptor::default());
        self.textures[slot] = Some(pipelines.bind_texture(&self.device, &view, texture.repeat));
    }

    fn validate_batch(&self, batch: &MeshBatch) -> Result<(), RenderError> {
        for texture in &batch.textures {
            self.validate_texture(texture)?;
        }
        if !matches!(batch.vertex_stride, 24 | 28) || !batch.geometry.len().is_multiple_of(4) {
            return Err(RenderError::malformed_batch(
                "the batch geometry layout is invalid",
            ));
        }
        let limits = self.device.limits();
        if batch.geometry.len() as u64 > limits.max_buffer_size {
            return Err(RenderError::malformed_batch(
                "the batch geometry exceeds the graphics device limit",
            ));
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
                return Err(RenderError::malformed_batch(
                    "the batch geometry does not contain its parts",
                ));
            }
            if !self.has_texture(part.texture_index, Some(batch)) {
                return Err(RenderError::malformed_batch(
                    "the part references a texture slot no batch uploaded",
                ));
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
                        return Err(RenderError::malformed_batch("invalid cap index range"));
                    }
                    previous = Some(range.layer);
                    end += range.index_count;
                }
                if end != part.index_count || part.vertex_count != end / 6 * 4 {
                    return Err(RenderError::malformed_batch("incomplete cap geometry"));
                }
            } else if in_caps {
                return Err(RenderError::malformed_batch("unordered cap parts"));
            }
        }
        if caps.next().is_some() {
            return Err(RenderError::malformed_batch("unknown cap part"));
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
            return Err(RenderError::malformed_batch(
                "the terrain patch instance layout is invalid",
            ));
        }
        if instances.len() as u64 > self.device.limits().max_buffer_size {
            return Err(RenderError::malformed_batch(
                "the terrain patch exceeds the graphics device limit",
            ));
        }
        let count = u32::try_from(instances.len() / TERRAIN_INSTANCE_STRIDE)
            .map_err(|_| RenderError::malformed_batch("the terrain patch is too large"))?;
        for (texture_index, range) in draws {
            if range.start >= range.end
                || range.end > count
                || !self.has_texture(*texture_index, batch)
            {
                return Err(RenderError::malformed_batch(
                    "the terrain patch draws outside its instances",
                ));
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
            self.write_batch(pipelines, batch, std::mem::take(&mut update.caps));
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
        let columns = GROUND_COLUMNS as usize;
        let mut texels = vec![0; columns * columns * 16 * 4];
        for (&(cx, _, cz), cells) in &self.ground {
            let [x, z] = [cx, cz].map(|at| at.rem_euclid(columns as i32) as usize);
            for (row, bits) in cells.rows(y).into_iter().enumerate() {
                let at = ((z * 16 + row) * columns + x) * 4;
                texels[at..at + 4].copy_from_slice(&(u32::from(bits) | 1 << 16).to_le_bytes());
            }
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
        part.index_count = update.index_count;
        part.cut_indices = Some(update.indices.clone());
        part.cut_buffer = (!update.indices.is_empty()).then(|| {
            let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("cut indices"),
                size: update.indices.len() as u64,
                usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.queue.write_buffer(&buffer, 0, &update.indices);
            buffer
        });
    }

    fn rebuild_batch_index(&mut self) {
        self.batch_by_coord.clear();
        for (index, batch) in self.batches.iter().enumerate() {
            if let Some(coord) = batch.coord {
                self.batch_by_coord.insert(coord, index);
            }
        }
    }

    pub(super) fn advance(&mut self, dt: f32, reduced_motion: bool) -> bool {
        let moved = self.transitions.advance(&self.queue, dt, reduced_motion);
        let flushed = self.flush_settled_cuts();
        moved || flushed
    }

    pub(super) fn animating(&self) -> bool {
        !self.transitions.idle()
    }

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
        !self.batches.is_empty() || !self.patches.is_empty()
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
            buffer,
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
        let transitions = self.playing(animate);
        let mut draw = Draw {
            pipelines,
            frustum: camera.frustum(),
            section: camera.drawn_layers(),
            hidden: camera.hidden_liquids(),
            shadow: false,
            animating: transitions.is_some(),
            interior: transition.shows_interior(),
            pipeline: None,
            texture: None,
        };
        self.draw_solid(&mut draw, pass, camera, transitions);
        let tile_motion = |coord: Option<Coord>| transitions.and_then(|t| t.binding(tile(coord?)));
        for phase in Phase::BLENDED {
            let active = self
                .batches
                .iter()
                .map(|batch| (batch, tile_motion(batch.coord)));
            let leaving = transitions.into_iter().flat_map(Transitions::batches);
            for (batch, motion) in active.chain(leaving) {
                self.draw_batch(&mut draw, pass, batch, motion, phase);
            }
        }
        Ok(())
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
        let transitions = self.playing(animate);
        let mut draw = Draw {
            pipelines,
            frustum,
            section: camera.drawn_layers(),
            hidden: camera.hidden_liquids(),
            shadow: true,
            animating: transitions.is_some(),
            interior: false,
            pipeline: None,
            texture: None,
        };
        self.draw_solid(&mut draw, pass, camera, transitions);
    }

    fn playing(&self, animate: bool) -> Option<&Transitions> {
        (animate && self.transitions.has_tiles()).then_some(&self.transitions)
    }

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
            for flight in self.flights(transitions, camera) {
                if let Some(patch) = flight.terrain {
                    self.draw_patch(draw, pass, patch, Role::Column, Some(flight.motion));
                }
                if let Some(batch) = flight.batch {
                    self.draw_batch(draw, pass, batch, Some(flight.motion), Phase::Solid);
                }
            }
        }
    }

    /// Columns in flight, back to front along the viewing rays.
    ///
    /// They fade while still writing depth, so they draw after all settled
    /// opaque geometry and back to front: anything drawn behind one later
    /// fails the depth test and leaves a hole in the fade.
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
            pass.set_pipeline(if draw.shadow {
                draw.pipelines.terrain_shadow()
            } else if interior {
                draw.pipelines.terrain_interior()
            } else {
                draw.pipelines.terrain_pipeline()
            });
            pass.set_bind_group(1, draw.pipelines.terrain_part(), &[0]);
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
        let mut bound = false;
        for (part, indices) in batch.draws(draw.section, phase) {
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
            let key = Bound::Scene(batch.compact, part.alpha_mode);
            if draw.pipeline != Some(key) {
                pass.set_pipeline(if draw.shadow {
                    draw.pipelines
                        .shadow_pipeline(batch.compact, part.alpha_mode)
                } else {
                    draw.pipelines
                        .scene_pipeline(batch.compact, part.alpha_mode)
                });
                draw.pipeline = Some(key);
            }
            draw.bind_texture(pass, &self.textures, part.texture_index);
            pass.set_vertex_buffer(
                0,
                batch
                    .geometry
                    .slice(part.vertex_offset..part.vertex_offset + part.vertex_length),
            );
            let (buffer, start) = part
                .cut_buffer
                .as_ref()
                .map_or((&batch.geometry, part.index_offset), |buffer| (buffer, 0));
            let end = start + part.index_count as u64 * part.index_size as u64;
            pass.set_index_buffer(buffer.slice(start..end), part.index_format);
            pass.draw_indexed(indices, 0, 0..1);
        }
    }
}

/// A column in flight and the geometry it draws with; see [`Scene::flights`].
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
    Terrain(bool),
    Scene(bool, u32),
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
    pipeline: Option<Bound>,
    texture: Option<u32>,
}

impl Draw<'_> {
    fn in_view(&self, bounds: ([f32; 3], [f32; 3]), moving: bool) -> bool {
        self.section.is_none_or(|range| {
            bounds.0[1] <= range.high as f32 + 0.5 && bounds.1[1] >= range.low as f32 - 0.5
        }) && transition::in_view(&self.frustum, bounds, moving)
    }

    fn bind_texture(
        &mut self,
        pass: &mut wgpu::RenderPass,
        textures: &[Option<wgpu::BindGroup>],
        index: u32,
    ) {
        if self.texture != Some(index) {
            pass.set_bind_group(2, textures[index as usize].as_ref(), &[]);
            self.texture = Some(index);
        }
    }
}

fn cut_matches(part: &Part, update: &CutPartUpdate) -> bool {
    part.index_count == update.index_count
        && part.cut_indices.as_deref() == Some(update.indices.as_slice())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(indices: Vec<u8>) -> Part {
        Part {
            alpha_mode: 2,
            liquid: None,
            texture_index: 0,
            vertex_offset: 0,
            vertex_length: 0,
            index_offset: 0,
            index_count: 6,
            index_size: 2,
            index_format: wgpu::IndexFormat::Uint16,
            cut_indices: Some(indices),
            cut_buffer: None,
        }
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
