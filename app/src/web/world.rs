//! A browser load delivers one finite set of columns. Keep the picking surface after the
//! final upload, but not the source faces used to rebuild neighbouring patches.

#[path = "../world/surface.rs"]
mod surface;
#[path = "../world/terrain.rs"]
mod terrain;

use litematica_preview_core::MeshBatch;

use crate::render::camera::Camera;
use crate::terrain::{Coord, TerrainUpdate, WIDTH, WORLD_LAYERS};
use surface::{Heightfield, Tile};
use terrain::Terrain;

type Column = (i32, i32);

#[derive(Default)]
pub(crate) struct Columns {
    terrain: Option<Terrain>,
    surface: Heightfield,
}

impl Columns {
    pub(crate) fn insert(&mut self, coord: Coord, batch: &mut MeshBatch) -> TerrainUpdate {
        // Extract the surface before terrain batching compacts the original vertices.
        let tile = Tile::extract(coord, batch);
        let mut update = self.terrain.get_or_insert_default().insert(coord, batch);
        if let Some(tile) = tile {
            update.ground = tile.ground();
            self.surface.insert(coord, tile);
        }
        update
    }

    pub(crate) fn finish(&mut self) {
        self.terrain = None;
    }

    pub(crate) fn finished(&self) -> bool {
        self.terrain.is_none()
    }

    pub(crate) fn resolve_home(&self, camera: &mut Camera, initial: bool) {
        if initial && camera.is_home_grounded() {
            return;
        }
        if let Some([x, _, z]) = camera.home()
            && let Some(y) = self.surface.surface_y(
                x,
                z,
                camera.section().map(|range| range.high),
                camera.hidden_liquids(),
            )
        {
            camera.set_home_height(y, initial);
        }
    }

    pub(crate) fn pick(&self, camera: &Camera, pixel: [f32; 2]) -> Option<[f64; 3]> {
        let (origin, ray) = camera.ray(pixel);
        self.surface.pick(
            origin,
            ray,
            camera.section().map(|range| range.high),
            camera.hidden_liquids(),
        )
    }
}
