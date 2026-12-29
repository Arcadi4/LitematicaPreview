//! Residency for live file loads only. The table follows Scene's draw slots;
//! empty Core batches advance the replay index without taking a slot.

use std::sync::mpsc::SyncSender;

use super::{
    Camera, FrameCamera, Frustum, LayerRange, LiveScene, MeshBatch, RenderError, ShadowView,
    UploadPermit, World,
};
use crate::preview::cap_bytes;
use crate::render::scene::{Placement, in_section};

struct Page {
    index: usize,
    bounds: ([f32; 3], [f32; 3]),
    casts: bool,
    bytes: usize,
    resident: bool,
}

impl Page {
    fn new(index: usize, batch: &MeshBatch) -> Option<Self> {
        if batch.parts.is_empty() && batch.shaded_caps.is_none() {
            return None;
        }
        Some(Self {
            index,
            bounds: (batch.info.min, batch.info.max),
            casts: batch.shaded_caps.is_some()
                || batch.parts.iter().any(|part| part.alpha_mode != 2),
            bytes: batch.geometry.len().saturating_add(cap_bytes(batch)),
            resident: true,
        })
    }
}

#[derive(Default, PartialEq)]
enum View {
    /// Nothing is being presented yet. First encode must request any skipped pages.
    #[default]
    Unseen,
    /// Shader packs can use additional views not described by the built-in camera.
    All,
    Camera {
        frame: FrameCamera,
        layers: Option<LayerRange>,
        shadow: Option<ShadowView>,
    },
}

impl View {
    /// Use the same source-space planes and layer edges as the two draw passes.
    fn required(&self) -> impl Fn(&Page) -> bool {
        let frustum = |frame: FrameCamera| {
            Frustum::from_view_projection(&frame.view_projection, frame.offset)
        };
        let planes = match self {
            Self::Camera {
                frame,
                layers,
                shadow,
            } => Some((
                frustum(*frame),
                *layers,
                shadow.map(|sun| frustum(sun.frame(*frame))),
            )),
            _ => None,
        };
        move |page| {
            let Some((camera, layers, sun)) = &planes else {
                return matches!(self, Self::All);
            };
            let (min, max) = page.bounds;
            in_section(*layers, page.bounds)
                && (camera.intersects_aabb(min, max)
                    || page.casts && sun.as_ref().is_some_and(|s| s.intersects_aabb(min, max)))
        }
    }
}

#[derive(Default)]
pub(super) struct FilePages {
    entries: Vec<Page>,
    emitted: usize,
    /// Texture and material pixels are permanent. Only resident geometry and cuts can leave.
    used: usize,
    limit: usize,
    paged: bool,
    finished: bool,
    shaded: bool,
    view: View,
    /// A slot can't become eligible again until the view changes. Each scan therefore
    /// advances at most once through the table for an unchanged view.
    eviction: usize,
    missing: usize,
    reserved: bool,
    wake: Option<SyncSender<()>>,
}

impl FilePages {
    pub(super) fn finish(&mut self) {
        if self.paged {
            self.finished = true;
        } else {
            // A fully resident file will never need to replay its stream.
            *self = Self::default();
        }
    }

    pub(super) fn complete(&self) -> bool {
        self.emitted == 0 || self.finished
    }

    fn set_view(&mut self, view: View) {
        if self.view != view {
            self.view = view;
            self.eviction = 0;
            self.missing = 0;
            self.reserved = false;
        }
    }

    fn make_room(&mut self, bytes: usize, mut evict: impl FnMut(usize)) -> Result<(), String> {
        if bytes <= self.limit - self.used {
            return Ok(());
        }
        let required = self.view.required();
        while self.eviction < self.entries.len() {
            let slot = self.eviction;
            self.eviction += 1;
            let page = &mut self.entries[slot];
            if page.resident && !required(page) {
                evict(slot);
                self.used -= page.bytes;
                page.resident = false;
                self.paged = true;
                if bytes <= self.limit - self.used {
                    return Ok(());
                }
            }
        }
        Err(t!("capture.pages.visible_memory_limit").into())
    }

    fn admit(
        &mut self,
        page: Option<Page>,
        textures: usize,
        mut evict: impl FnMut(usize),
    ) -> Result<Placement, String> {
        // Even a deferred batch may be the only publisher of a later part's texture.
        self.make_room(textures, &mut evict)?;
        self.used += textures;
        self.emitted += 1;
        let Some(mut page) = page else {
            return Ok(Placement::Append);
        };
        let placement = if page.bytes > self.limit - self.used && !self.view.required()(&page) {
            page.resident = false;
            self.paged = true;
            Placement::Defer
        } else {
            self.make_room(page.bytes, evict)?;
            self.used += page.bytes;
            Placement::Append
        };
        self.entries.push(page);
        Ok(placement)
    }

    fn missing_slot(&mut self) -> Option<usize> {
        if !self.paged || self.missing == self.entries.len() {
            return None;
        }
        let required = self.view.required();
        while let Some(page) = self.entries.get(self.missing) {
            if !page.resident && required(page) {
                return Some(self.missing);
            }
            self.missing += 1;
        }
        None
    }

    fn next(&mut self, evict: impl FnMut(usize)) -> Result<Option<usize>, String> {
        let Some(slot) = self.missing_slot() else {
            return Ok(None);
        };
        if !self.reserved {
            // Check the whole view before spending time remeshing a prefix of it.
            let bytes = {
                let required = self.view.required();
                self.entries[slot..]
                    .iter()
                    .filter(|page| !page.resident && required(page))
                    .fold(0usize, |sum, page| sum.saturating_add(page.bytes))
            };
            self.make_room(bytes, evict)?;
            self.reserved = true;
        }
        Ok(Some(self.entries[slot].index))
    }

    fn restore(&mut self, index: usize) -> Option<usize> {
        // The camera may have moved while Core was rebuilding this page. Only the
        // single loader can consume the space reserved by `next`.
        let slot = self.missing_slot()?;
        let page = &mut self.entries[slot];
        if page.index != index {
            return None;
        }
        page.resident = true;
        self.used += page.bytes;
        self.missing += 1;
        Some(slot)
    }
}

impl LiveScene {
    pub(crate) fn reserve_file_materials(
        &mut self,
        bytes: usize,
        limit: usize,
    ) -> Result<(), String> {
        if bytes > limit {
            return Err(t!("capture.pages.shader_memory_limit").into());
        }
        self.pages.used = bytes;
        self.pages.shaded = true;
        self.pages.set_view(View::All);
        Ok(())
    }

    pub(crate) fn attach_file(
        &mut self,
        batch: &MeshBatch,
        permit: UploadPermit,
        limit: usize,
    ) -> Result<(), String> {
        let scene = self
            .scene
            .as_mut()
            .ok_or_else(|| t!("capture.pages.load_not_started"))?;
        let textures = batch.textures.iter().fold(0usize, |bytes, texture| {
            bytes.saturating_add(texture.pixels.len())
        });
        self.pages.limit = limit;
        let page = Page::new(self.pages.emitted, batch);
        let placement = self
            .pages
            .admit(page, textures, |slot| scene.evict_page(slot))?;
        if let Err(error) = scene.place_batch(&self.pipelines, batch, permit, placement) {
            self.clear();
            return Err(error.to_string());
        }
        // Discovery, not residency, triggers the first frame and its camera request.
        self.has_visible_batch |= !batch.parts.is_empty();
        self.revision = self.revision.wrapping_add(1);
        Ok(())
    }

    pub(crate) fn is_paged(&self) -> bool {
        self.pages.paged
    }

    pub(crate) fn watch_pages(&mut self, sender: SyncSender<()>) {
        self.pages.wake = Some(sender);
    }

    pub(crate) fn missing_page(&mut self) -> Result<Option<usize>, String> {
        let scene = self
            .scene
            .as_mut()
            .ok_or_else(|| t!("capture.pages.preview_closed"))?;
        self.pages.next(|slot| scene.evict_page(slot))
    }

    pub(crate) fn restore_page(
        &mut self,
        index: usize,
        batch: &MeshBatch,
        permit: UploadPermit,
    ) -> Result<(), String> {
        let Some(slot) = self.pages.restore(index) else {
            return Ok(());
        };
        let scene = self
            .scene
            .as_mut()
            .ok_or_else(|| t!("capture.pages.preview_closed"))?;
        if let Err(error) =
            scene.place_batch(&self.pipelines, batch, permit, Placement::Restore(slot))
        {
            self.clear();
            return Err(error.to_string());
        }
        self.revision = self.revision.wrapping_add(1);
        Ok(())
    }

    fn file_view(&self, camera: &Camera, frame: FrameCamera) -> View {
        if self.pages.shaded || self.pack.is_set() {
            return View::All;
        }
        let shadow = self
            .sun
            .filter(|_| self.world == World::Overworld)
            .and_then(|minute| ShadowView::new(minute, camera));
        View::Camera {
            frame,
            layers: camera.drawn_layers(),
            shadow,
        }
    }

    pub(super) fn request_pages(&mut self, camera: &Camera, frame: FrameCamera) -> bool {
        if self.scene.is_none() || (self.pages.emitted == 0 && self.has_visible_batch) {
            return true;
        }
        self.pages.set_view(self.file_view(camera, frame));
        if self.pages.missing_slot().is_none() {
            return true;
        }
        if let Some(sender) = &self.pages.wake {
            let _ = sender.try_send(());
        }
        false
    }

    pub(super) fn require_capture_pages(&self, camera: &Camera) -> Result<(), RenderError> {
        if self.pages.complete() {
            if !self.is_paged() {
                return Ok(());
            }
            // A capture can precede the first encode at this camera.
            let view = self.file_view(camera, camera.frame_camera(false));
            let required = view.required();
            if self
                .pages
                .entries
                .iter()
                .all(|p| p.resident || !required(p))
            {
                return Ok(());
            }
        }
        Err(RenderError::Capture(
            t!("capture.pages.view_loading").into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::context::tests::column;

    fn view(x: f32, layers: Option<LayerRange>, shadow: Option<ShadowView>) -> View {
        let mut matrix = [0.0; 16];
        for i in 0..4 {
            matrix[i * 5] = 1.0;
        }
        View::Camera {
            frame: FrameCamera {
                view_projection: matrix,
                offset: [-x, 0.0, 0.0],
                section: [0.0; 4],
            },
            layers,
            shadow,
        }
    }

    fn page(index: usize, x: f32) -> Option<Page> {
        Some(Page {
            index,
            bounds: ([x, 0.0, 0.0], [x + 0.5, 1.0, 0.5]),
            casts: true,
            bytes: 10,
            resident: true,
        })
    }

    #[test]
    fn skipped_geometry_keeps_its_texture_charge_and_replays_in_its_original_slot() {
        let mut pages = FilePages {
            limit: 18,
            ..FilePages::default()
        };
        let mut evicted = Vec::new();
        let mut evict = |slot| evicted.push(slot);
        pages.admit(page(0, 0.0), 4, &mut evict).unwrap();
        pages.admit(None, 0, &mut evict).unwrap();
        pages.admit(page(2, 4.0), 4, &mut evict).unwrap();
        assert_eq!(pages.next(&mut evict).unwrap(), None);
        pages.set_view(view(4.0, None, None));
        assert_eq!(pages.next(&mut evict).unwrap(), Some(2));
        assert_eq!(pages.restore(2), Some(1));
        assert_eq!(pages.next(&mut evict).unwrap(), None);
        pages.set_view(view(0.0, None, None));
        assert_eq!(pages.next(&mut evict).unwrap(), Some(0));
        assert_eq!(pages.restore(0), Some(0));
        assert_eq!(evicted, [0, 1]);
        // Both published textures still consume space, even after the round trip.
        assert!(pages.admit(None, 1, |_| panic!("visible page")).is_err());
    }

    #[test]
    fn a_camera_change_during_replay_cannot_install_a_stale_page() {
        let mut pages = FilePages {
            limit: 10,
            ..FilePages::default()
        };
        pages.admit(page(0, 0.0), 0, |_| unreachable!()).unwrap();
        pages.set_view(view(4.0, None, None));
        let mut evicted = Vec::new();
        pages
            .admit(page(1, 4.0), 0, |slot| evicted.push(slot))
            .unwrap();
        assert_eq!(evicted, [0]);
        pages.set_view(view(0.0, None, None));
        assert_eq!(pages.next(|slot| evicted.push(slot)).unwrap(), Some(0));
        pages.set_view(view(4.0, None, None));
        assert_eq!(pages.restore(0), None);
        assert_eq!(pages.next(|_| unreachable!()).unwrap(), Some(1));
        assert_eq!(pages.restore(1), Some(1));
        pages.set_view(View::All);
        assert!(pages.next(|_| panic!("shader view")).is_err());
    }

    #[test]
    fn an_unfit_view_fails_before_replaying_any_geometry() {
        let mut pages = FilePages {
            limit: 10,
            ..FilePages::default()
        };
        pages.admit(page(0, 0.0), 0, |_| unreachable!()).unwrap();
        for index in 1..=2 {
            pages
                .admit(page(index, 4.0), 0, |_| unreachable!())
                .unwrap();
        }
        pages.set_view(view(4.0, None, None));
        let mut evicted = Vec::new();
        assert!(pages.next(|slot| evicted.push(slot)).is_err());
        assert_eq!(evicted, [0]);
    }

    #[test]
    fn emitted_bounds_drive_layer_and_shadow_residency() {
        let mut batch = column((8, 0), &[([0.0, 16.0], 0)]);
        batch.info.min = [0.0; 3];
        batch.info.max = [0.5; 3];
        let mut page = Page::new(0, &batch).unwrap();
        assert!(view(0.0, Some(LayerRange::new(1, 3)), None).required()(
            &page
        ));
        assert!(!view(0.0, Some(LayerRange::new(2, 3)), None).required()(
            &page
        ));

        page.bounds = ([4.0, 0.0, 0.0], [4.5, 0.5, 0.5]);
        let mut camera = Camera::new();
        camera.resize(512.0, 512.0);
        camera.set_world([0.0; 3], 64.0, true);
        let sun = ShadowView::new(720.0, &camera).unwrap();
        assert!(!view(0.0, None, None).required()(&page));
        assert!(view(0.0, None, Some(sun)).required()(&page));
        assert!(!view(0.0, Some(LayerRange::new(2, 3)), Some(sun)).required()(&page));
    }
}
