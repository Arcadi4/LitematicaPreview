//! Read only the saved columns near the camera and their one-column lighting halo.
//! Core takes complete in-memory regions, so give it compact Anvil images with
//! rewritten location tables. Compressed records still go through Core unchanged.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use js_sys::{Array, Float32Array, Function, Promise, Uint8Array};
use litematica_preview_core::{
    PackAtlas, RegionSession, RegionSessionOptions, RegionSource, RegionStep, ShaderRules,
};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;
use web_sys::Blob;

use super::{CACHE, CHUNK_SIZE, Event, MAX_ATLAS_SIDE, MAX_SCENE_BYTES, Output, preview_options};
use crate::formats::{MAX_SCHEMATIC_BYTES, decode_limits};
use crate::region::{REGION_CHUNKS as WIDTH, saved_focus};
use litematica_render::settings::WorldSettings;

const SECTOR: usize = 4096;
const HEADER: usize = 2 * SECTOR;
const BLOCKS: i32 = CHUNK_SIZE as i32;
// A diameter of 256 columns plus the halo can touch ten regions per axis.
pub(crate) const MAX_REGIONS: usize = 100;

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
    next: Function,
) -> Result<(), JsValue> {
    let mut packs = CACHE.with_borrow_mut(|cache| {
        cache.document = None;
        std::mem::take(&mut cache.packs)
    });
    packs.update(vanilla)?;
    let mut output = packs.prepare(overlay, max_side, shader, &emit)?;
    let focus = focus.map(|v| [v[0], v[1], v[2]]);
    output
        .world(regions, focus, distance, next)
        .await
        .map_err(|error| output.failure(error))
}

struct Window {
    focus: [f32; 3],
    radius: f32,
    sources: Vec<RegionSource>,
    columns: Vec<Column>,
    regions: HashMap<Column, Region>,
}

impl Window {
    async fn read(
        files: Array,
        mut focus: Option<[f32; 3]>,
        distance: u32,
        session: Option<&RegionSession<'_>>,
        capacity: usize,
        mut cached: HashMap<Column, Region>,
    ) -> Result<Self, String> {
        let mut regions = HashMap::new();
        let mut candidates = Vec::new();
        let distance = distance.clamp(WorldSettings::MIN_DISTANCE, WorldSettings::MAX_DISTANCE);
        let radius = f64::from(distance * WorldSettings::COLUMN_BLOCKS);
        for file in files.iter().take(MAX_REGIONS) {
            let entry: Array = file.unchecked_into();
            let coordinate = |i| entry.get(i).as_f64().unwrap() as i32;
            let (rx, rz) = (coordinate(0), coordinate(1));
            if !in_bounds((rx, rz)) {
                continue;
            }
            let file: Blob = entry.get(2).unchecked_into();
            if file.size() < (HEADER + 5) as f64 {
                continue;
            }
            let region = match cached.remove(&(rx, rz)) {
                Some(region) => region,
                None => Region::read(file).await.map_err(read_error)?,
            };
            if focus.is_none() {
                focus = saved_focus((rx, rz), region.saved());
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
        candidates.truncate(capacity);
        let mut remaining = MAX_SCHEMATIC_BYTES;
        let mut columns = Vec::new();
        'columns: for (_, (x, z)) in candidates {
            if session.is_some_and(|s| s.is_resident((x, 0, z))) {
                columns.push((x, z));
                continue;
            }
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
        if focus.is_none() {
            return Err(t!("web_worker.world.empty").into());
        }
        let mut sources = Vec::new();
        for (&coord, region) in &mut regions {
            if region.sectors > 2 || session.is_none() && columns.is_empty() && sources.is_empty() {
                region.header.resize(HEADER, 0);
                sources.push(region.source(coord).await.map_err(read_error)?);
            }
        }
        Ok(Self {
            focus: focus.unwrap(),
            radius: radius as f32,
            sources,
            columns,
            regions,
        })
    }
}

fn in_bounds((rx, rz): Column) -> bool {
    // Core's block coordinates, including the halo, must fit in i32.
    let limit = (i32::MAX / (WIDTH * BLOCKS) - 1) as u32;
    rx.unsigned_abs().max(rz.unsigned_abs()) <= limit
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
    if !in_bounds(coord) || blob.size() < (HEADER + 5) as f64 {
        return Ok(None);
    }
    let region = Region::read(blob.clone()).await.map_err(read_error)?;
    Ok(saved_focus(coord, region.saved()))
}

impl Region {
    fn saved(&self) -> impl Iterator<Item = Column> + '_ {
        (0..WIDTH * WIDTH).filter_map(|i| self.location(i as usize).map(|_| (i % WIDTH, i / WIDTH)))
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

    async fn source(&mut self, region: Column) -> Result<RegionSource, JsValue> {
        self.parts
            .set(0, Uint8Array::from(self.header.as_slice()).into());
        let image = Blob::new_with_blob_sequence(&self.parts)?;
        self.header.clear();
        self.parts = Array::new_with_length(1);
        self.sectors = 2;
        let data = Uint8Array::new(&JsFuture::from(image.array_buffer()).await?);
        let mut bytes = Arc::<[u8]>::new_uninit_slice(data.length() as usize);
        data.copy_to_uninit(Arc::get_mut(&mut bytes).unwrap());
        // SAFETY: copy_to_uninit initializes the entire slice before it returns.
        let bytes = unsafe { bytes.assume_init() };
        Ok(RegionSource::Memory { region, bytes })
    }
}

impl Output<'_> {
    async fn world(
        &mut self,
        files: Array,
        focus: Option<[f32; 3]>,
        distance: u32,
        next: Function,
    ) -> Result<(), String> {
        let mut window =
            Window::read(files, focus, distance, None, usize::MAX, HashMap::new()).await?;
        let [x, y, z] = window.focus;
        let radius = window.radius;
        let pack = self.pack;
        let mut rules = self.rules.take();
        self.send(Event::Bounds {
            min: [x - radius, y - 128.0, z - radius],
            max: [x + radius, y + 128.0, z + radius],
        })?;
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
        let mut capacity = usize::MAX;
        let mut costs = HashMap::new();
        let mut overhead = 0;
        loop {
            let [fx, _, fz] = window.focus.map(f64::from);
            let mut wanted: HashSet<_> = window.columns.iter().copied().collect();
            let removed = session
                .resident()
                .iter()
                .copied()
                .filter(|&(x, _, z)| !wanted.contains(&(x, z)))
                .collect();
            self.release(&mut session, &mut costs, &mut overhead, removed)?;
            let mut missing: Vec<_> = window
                .columns
                .iter()
                .copied()
                .filter(|&(x, z)| !session.is_resident((x, 0, z)))
                .collect();
            missing.sort_by_cached_key(|&(x, z)| {
                let (u, v) = (x.div_euclid(8), z.div_euclid(8));
                let mid = |t| center(t * 8 + 3) + 8.0;
                (
                    ((mid(u) - fx).powi(2) + (mid(v) - fz).powi(2)).to_bits(),
                    u,
                    v,
                )
            });
            let mut update = JsValue::UNDEFINED;
            for (i, &(x, z)) in missing.iter().enumerate() {
                if !wanted.contains(&(x, z)) {
                    continue;
                }
                if i != 0 && i % 16 == 0 {
                    update = next_focus(&next, false).await?;
                    if !update.is_undefined() {
                        break;
                    }
                }
                let coord = (x, 0, z);
                session.set_requests(&[coord]);
                let step = session.step(&current)?;
                session.take_warnings();
                if let RegionStep::Batch(mut batch) = step {
                    if let Some(texture) = session.take_atlas() {
                        batch.textures.insert(0, texture);
                    }
                    let pixels = batch.textures.iter().map(|t| t.pixels.len()).sum::<usize>();
                    let geometry = batch.geometry.len() as u64;
                    self.remaining = MAX_SCENE_BYTES;
                    self.batch(batch)?;
                    // Core counts shared textures and resident geometry, not wire metadata or cut scratch.
                    let extra = (MAX_SCENE_BYTES - self.remaining - pixels)
                        .saturating_sub(session.geometry_bytes(coord));
                    costs.insert(coord, (extra, geometry));
                    overhead += extra;
                    if let Some((paths, maps)) = assets.take() {
                        let before = self.remaining;
                        self.shader_assets(pack, paths, maps)?;
                        overhead += before - self.remaining;
                    }
                }
                let mut victims = Vec::new();
                let mut used = session.resident_bytes() + overhead;
                while used > MAX_SCENE_BYTES {
                    let Some((x, z)) = window.columns.pop() else {
                        return Err(t!("web_io.wire.mesh_too_large").into());
                    };
                    wanted.remove(&(x, z));
                    let coord = (x, 0, z);
                    if session.is_resident(coord) {
                        used = used.saturating_sub(
                            session.geometry_bytes(coord) + costs.get(&coord).map_or(0, |c| c.0),
                        );
                        victims.push(coord);
                    }
                    capacity = window.columns.len().max(1);
                }
                self.release(&mut session, &mut costs, &mut overhead, victims)?;
            }
            if update.is_undefined() {
                let (min_layer, max_layer) = session
                    .layer_range()
                    .unwrap_or(RegionSession::COLUMN_LAYERS);
                self.remaining = MAX_SCENE_BYTES;
                self.send(Event::Done {
                    info: session.info(),
                    details: None,
                    geometry_bytes: self.geometry_bytes,
                    min_layer,
                    max_layer,
                })?;
                update = next_focus(&next, true).await?;
            }
            let request: Array = update.unchecked_into();
            let mut focus = [0.; 3];
            Float32Array::new(&request.get(1)).copy_to(&mut focus);
            window = Window::read(
                request.get(0).unchecked_into(),
                Some(focus),
                request.get(2).as_f64().unwrap() as u32,
                Some(&session),
                capacity,
                window.regions,
            )
            .await?;
            session.set_regions(std::mem::take(&mut window.sources));
        }
    }

    fn release(
        &mut self,
        session: &mut RegionSession<'_>,
        costs: &mut HashMap<(i32, i32, i32), (usize, u64)>,
        overhead: &mut usize,
        removed: Vec<(i32, i32, i32)>,
    ) -> Result<(), String> {
        if !removed.is_empty() {
            session.release(&removed);
            for coord in &removed {
                if let Some((extra, geometry)) = costs.remove(coord) {
                    *overhead -= extra;
                    self.geometry_bytes -= geometry;
                }
            }
            self.remaining = MAX_SCENE_BYTES;
            self.send(Event::Release(removed))?;
        }
        Ok(())
    }
}

async fn next_focus(next: &Function, wait: bool) -> Result<JsValue, String> {
    let promise: Promise = next
        .call1(&JsValue::UNDEFINED, &wait.into())
        .map_err(read_error)?
        .unchecked_into();
    JsFuture::from(promise).await.map_err(read_error)
}
