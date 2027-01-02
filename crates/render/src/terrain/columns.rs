use super::{Coord, Heightfield, Terrain, TerrainUpdate, Tile};
use crate::camera::Camera;
use litematica_preview_core::MeshBatch;

#[derive(Default)]
pub(crate) struct Columns {
    terrain: Terrain,
    surface: Heightfield,
}

impl Columns {
    pub(crate) fn insert(&mut self, coord: Coord, batch: &mut MeshBatch) -> TerrainUpdate {
        // Extract the surface before terrain batching compacts the original vertices.
        let tile = Tile::extract(coord, batch);
        let mut update = self.terrain.insert(coord, batch);
        if let Some(tile) = tile {
            update.ground = tile.ground();
            self.surface.insert(coord, tile);
        }
        update
    }

    pub(crate) fn remove(&mut self, removed: &[Coord]) -> TerrainUpdate {
        self.surface.remove(removed);
        self.terrain.remove(removed)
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

    pub(crate) fn pick(&mut self, camera: &Camera, pixel: [f32; 2]) -> Option<[f64; 3]> {
        self.surface
            .set_bounds(camera.focus(), camera.ground_reach()?);
        let (origin, ray) = camera.ray(pixel);
        self.surface.pick(
            origin,
            ray,
            camera.section().map(|range| range.high),
            camera.hidden_liquids(),
        )
    }
}
