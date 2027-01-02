//! Read only the saved columns near the camera and their one-column lighting halo.
//! Core takes complete in-memory regions, so give it compact Anvil images with
//! rewritten location tables. Compressed records still go through Core unchanged.

use std::collections::HashMap;
use std::sync::Arc;

use js_sys::{Array, Function, Uint8Array};
use litematica_preview_core::{
    PackAtlas, RegionSession, RegionSessionOptions, RegionSource, RegionStep, ShaderRules,
};
use litematica_shaderpack::ids::IdMap;
use nucleation::meshing::ResourcePackSource;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;
use web_sys::Blob;

use super::{
    CACHE, CHUNK_SIZE, Event, MAX_ATLAS_SIDE, MAX_SCENE_BYTES, Output, preview_options, wire,
};
use crate::formats::{MAX_SCHEMATIC_BYTES, decode_limits};
use crate::preferences::WorldSettings;

const SECTOR: usize = 4096;
const HEADER: usize = 2 * SECTOR;
const WIDTH: i32 = 32;
const BLOCKS: i32 = CHUNK_SIZE as i32;
// A diameter of 256 columns plus the halo can touch ten regions per axis.
pub(crate) const MAX_REGIONS: usize = 100;
// The fixed-size Done record must still fit if a window ends at its byte limit.
const DONE_BYTES: usize = 128;

type Column = (i32, i32);

#[wasm_bindgen]
#[allow(clippy::too_many_arguments)]
pub async fn mesh_world(
    regions: Array,
    focus: Option<Vec<f32>>,
    distance: u32,
    vanilla: Option<Vec<u8>>,
    overlay: Option<Vec<u8>>,
    max_side: u32,
    shader: Option<Vec<u8>>,
    emit: Function,
) -> Result<(), JsValue> {
    CACHE.with_borrow_mut(|cache| cache.document = None);
    let focus = focus.map(|v| [v[0], v[1], v[2]]);
    let window = Window::read(regions, focus, distance)
        .await
        .map_err(|error| wire::failure("model", &error))?;
    CACHE.with_borrow_mut(|cache| {
        cache.packs.update(vanilla)?;
        cache
            .packs
            .mesh(overlay, max_side, shader, &emit, |output, pack, rules| {
                output.world(window, pack, rules)
            })
    })
}

struct Window {
    focus: [f32; 3],
    radius: f32,
    sources: Vec<RegionSource>,
    columns: Vec<Column>,
}

impl Window {
    async fn read(
        files: Array,
        mut focus: Option<[f32; 3]>,
        distance: u32,
    ) -> Result<Self, String> {
        let mut regions = HashMap::new();
        let mut candidates = Vec::new();
        let distance = distance.clamp(WorldSettings::MIN_DISTANCE, WorldSettings::MAX_DISTANCE);
        let radius = f64::from(distance * WorldSettings::COLUMN_BLOCKS);
        for file in files.iter().take(MAX_REGIONS) {
            let entry: Array = file.unchecked_into();
            let coordinate = |i| entry.get(i).as_f64().unwrap() as i32;
            let (rx, rz) = (coordinate(0), coordinate(1));
            // Core's block coordinates, including the halo, must fit in i32.
            let limit = (i32::MAX / (WIDTH * BLOCKS) - 1) as u32;
            if rx.unsigned_abs().max(rz.unsigned_abs()) > limit {
                continue;
            }
            let file: Blob = entry.get(2).unchecked_into();
            if file.size() < (HEADER + 5) as f64 {
                continue;
            }
            let region = Region::read(file).await.map_err(read_error)?;
            if focus.is_none() {
                focus = region.home((rx, rz));
                if focus.is_none() {
                    continue;
                }
            }
            let [fx, _, fz] = focus.unwrap().map(f64::from);
            for (x, z) in region.saved() {
                let column = (rx * WIDTH + x, rz * WIDTH + z);
                let dx = center(column.0) - fx;
                let dz = center(column.1) - fz;
                // Use the nearest edge for admission and the centre for ordering.
                let edge = |d: f64| (d.abs() - f64::from(BLOCKS) * 0.5).max(0.0);
                if edge(dx).powi(2) + edge(dz).powi(2) < radius * radius {
                    candidates.push((dx * dx + dz * dz, column));
                }
            }
            regions.insert((rx, rz), region);
        }
        candidates.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let mut remaining = MAX_SCHEMATIC_BYTES;
        let mut columns = Vec::new();
        'columns: for (_, (x, z)) in candidates {
            for cz in z - 1..=z + 1 {
                for cx in x - 1..=x + 1 {
                    let key = (cx.div_euclid(WIDTH), cz.div_euclid(WIDTH));
                    let index = cz.rem_euclid(WIDTH) * WIDTH + cx.rem_euclid(WIDTH);
                    if let Some(region) = regions.get_mut(&key)
                        && !region
                            .include(index as usize, &mut remaining)
                            .map_err(read_error)?
                    {
                        break 'columns;
                    }
                }
            }
            columns.push((x, z));
        }
        if columns.is_empty() {
            return Err(t!("web_worker.world.empty").into());
        }
        let mut sources = Vec::new();
        for (coord, region) in regions {
            if region.sectors > 2 {
                sources.push(region.source(coord).await.map_err(read_error)?);
            }
        }
        Ok(Self {
            focus: focus.unwrap(),
            radius: radius as f32,
            sources,
            columns,
        })
    }
}

fn center(chunk: i32) -> f64 {
    (f64::from(chunk) + 0.5) * f64::from(BLOCKS)
}

fn read_error(_: JsValue) -> String {
    t!("web_worker.world.read_failed").into()
}

struct Region {
    file: Blob,
    length: u64,
    locations: Vec<u8>,
    header: Vec<u8>,
    parts: Array,
    sectors: u32,
}

pub(crate) async fn archive_home(blob: &Blob, coord: Column) -> Result<Option<[f32; 3]>, String> {
    if blob.size() < (HEADER + 5) as f64 {
        return Ok(None);
    }
    Ok(Region::read(blob.clone())
        .await
        .map_err(read_error)?
        .home(coord))
}

impl Region {
    fn saved(&self) -> impl Iterator<Item = Column> + '_ {
        (0..WIDTH * WIDTH).filter_map(|i| self.location(i as usize).map(|_| (i % WIDTH, i / WIDTH)))
    }

    fn home(&self, (rx, rz): Column) -> Option<[f32; 3]> {
        let (x, z) = self
            .saved()
            .min_by_key(|&(x, z)| (2 * x + 1 - WIDTH).pow(2) + (2 * z + 1 - WIDTH).pow(2))?;
        Some([
            center(rx.checked_mul(WIDTH)?.checked_add(x)?) as f32,
            64.0,
            center(rz.checked_mul(WIDTH)?.checked_add(z)?) as f32,
        ])
    }

    async fn read(file: Blob) -> Result<Self, JsValue> {
        let table = file.slice_with_f64_and_f64(0.0, SECTOR as f64)?;
        let data = JsFuture::from(table.array_buffer()).await?;
        Ok(Self {
            length: file.size() as u64,
            file,
            locations: Uint8Array::new(&data).to_vec(),
            header: Vec::new(),
            parts: Array::new_with_length(1),
            sectors: 2,
        })
    }

    fn location(&self, index: usize) -> Option<(u64, u8)> {
        let entry = u32::from_be_bytes(self.locations[index * 4..][..4].try_into().unwrap());
        let offset = u64::from(entry >> 8) * SECTOR as u64;
        let count = entry as u8;
        (count != 0 && offset >= HEADER as u64 && offset + 5 <= self.length)
            .then_some((offset, count))
    }

    /// Include one saved record at most once, even across overlapping halos.
    fn include(&mut self, index: usize, remaining: &mut usize) -> Result<bool, JsValue> {
        let Some((offset, count)) = self.location(index) else {
            return Ok(true);
        };
        let start = index * 4;
        if !self.header.is_empty() && self.header[start + 3] != 0 {
            return Ok(true);
        }
        let bytes = usize::from(count) * SECTOR;
        let cost = bytes + if self.header.is_empty() { HEADER } else { 0 };
        if cost > *remaining {
            return Ok(false);
        }
        *remaining -= cost;
        if self.header.is_empty() {
            self.header.resize(HEADER, 0);
        }
        let record = self
            .file
            .slice_with_f64_and_f64(offset as f64, offset as f64 + bytes as f64)?;
        self.parts.push(&record);
        // Some writers omit padding on the final record. Keep subsequent offsets aligned.
        if record.size() < bytes as f64 {
            self.parts.push(&Uint8Array::new_with_length(
                bytes as u32 - record.size() as u32,
            ));
        }
        let entry = (self.sectors << 8) | u32::from(count);
        self.header[start..start + 4].copy_from_slice(&entry.to_be_bytes());
        self.sectors += u32::from(count);
        Ok(true)
    }

    async fn source(self, region: Column) -> Result<RegionSource, JsValue> {
        self.parts
            .set(0, Uint8Array::from(self.header.as_slice()).into());
        let image = Blob::new_with_blob_sequence(&self.parts)?;
        let data = Uint8Array::new(&JsFuture::from(image.array_buffer()).await?);
        let mut bytes = Arc::<[u8]>::new_uninit_slice(data.length() as usize);
        data.copy_to_uninit(Arc::get_mut(&mut bytes).unwrap());
        // SAFETY: copy_to_uninit initializes the entire slice before it returns.
        let bytes = unsafe { bytes.assume_init() };
        Ok(RegionSource::Memory { region, bytes })
    }
}

impl Output<'_> {
    fn world(
        &mut self,
        window: Window,
        pack: &ResourcePackSource,
        mut rules: Option<wire::Shader<IdMap>>,
    ) -> Result<(), String> {
        let [x, y, z] = window.focus;
        let radius = window.radius;
        self.send(Event::Bounds {
            min: [x - radius, y - 128.0, z - radius],
            max: [x + radius, y + 128.0, z + radius],
        })?;
        self.remaining -= DONE_BYTES;
        self.atlas_side = self.max_side.min(MAX_ATLAS_SIDE);
        let atlas = if rules.is_some() {
            PackAtlas::build_for_shaders(pack, self.atlas_side)
        } else {
            PackAtlas::build(pack, self.atlas_side)
        }
        .inspect_err(|_| self.texture_limit = true)?;
        let mut assets = rules.as_mut().map(|rules| {
            (
                std::mem::take(&mut rules.resources),
                atlas.material_maps(pack),
            )
        });
        let mut limits = decode_limits();
        // These are per record, not per file. Core can read nine in a single step.
        limits.max_input_bytes = 255 * SECTOR;
        limits.max_decompressed_bytes = 4 * 1024 * 1024;
        limits.max_nbt_nodes = 128 * 1024;
        limits.max_nbt_collection_items = limits.max_decompressed_bytes;
        let options = RegionSessionOptions {
            preview: preview_options(),
            limits,
            caps: true,
            rules: rules.map(|rules| Arc::new(rules) as Arc<dyn ShaderRules>),
        };
        let current = || Ok(());
        let mut session =
            RegionSession::open_columns(window.sources, pack, atlas, options, &current)
                .map_err(|error| t!("web_worker.world.invalid", error = error))?;
        let mut warning = None;
        let mut info = session.info();
        for &(x, z) in &window.columns {
            // Queued requests pin all their decoded neighbours in Core's LRU.
            // Submit just one column so a wide view cannot pin the entire world.
            let coord = (x, 0, z);
            session.set_requests(&[coord]);
            let step = session.step(&current)?;
            let warnings = session.take_warnings();
            if warning.is_none() {
                warning = warnings.into_iter().next();
            }
            if session.resident_bytes() > MAX_SCENE_BYTES {
                session.release(&[coord]);
                break;
            }
            if let RegionStep::Batch(mut batch) = step {
                if let Some(texture) = session.take_atlas() {
                    batch.textures.insert(0, texture);
                }
                if !self.try_batch(batch)? {
                    session.release(&[coord]);
                    break;
                }
                if let Some((paths, maps)) = assets.take() {
                    self.shader_assets(pack, paths, maps)?;
                }
            }
            info = session.info();
        }
        if info.part_count == 0 {
            return Err(if let Some(error) = warning {
                t!("web_worker.world.invalid", error = error)
            } else if session.resident().len() < window.columns.len() {
                t!("web_io.wire.mesh_too_large").into()
            } else {
                t!("web_worker.world.empty").into()
            });
        }
        self.remaining += DONE_BYTES;
        let (min_layer, max_layer) = session
            .layer_range()
            .unwrap_or(RegionSession::COLUMN_LAYERS);
        self.send(Event::Done {
            info,
            details: None,
            geometry_bytes: self.geometry_bytes,
            min_layer,
            max_layer,
        })
    }
}
