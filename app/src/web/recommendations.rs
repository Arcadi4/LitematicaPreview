//! Browser files stay on Rune's UI thread, including those restored from IndexedDB.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use js_sys::Map;
use rune::{Image, ImageCache, ImageLimits, Waker};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::spawn_local;
use web_sys::{AbortController, AbortSignal, Blob, File};

use crate::modrinth::{DownloadError, Loader, Project, web};
use crate::viewer_ui::recommendations::PACK_ICON;
use crate::web::mesh::MAX_PACK_BYTES;

#[wasm_bindgen(module = "/src/web/pack_store.js")]
extern "C" {
    #[wasm_bindgen(catch, js_name = loadPacks)]
    async fn load_packs() -> Result<Map, JsValue>;
    #[wasm_bindgen(catch, js_name = savePack)]
    async fn save_pack(id: &str, file: &File, signal: &AbortSignal) -> Result<(), JsValue>;
    #[wasm_bindgen(catch, js_name = deletePack)]
    async fn delete_pack(id: &str) -> Result<(), JsValue>;
}

pub(crate) struct SavedPack {
    pub(crate) file: File,
    pub(crate) persistent: bool,
    pub(crate) delete_failed: bool,
}

impl SavedPack {
    fn new(file: File, persistent: bool) -> Self {
        Self {
            file,
            persistent,
            delete_failed: false,
        }
    }
}

struct Deletion {
    id: &'static str,
    reply: Rc<Cell<Option<bool>>>,
}

#[derive(Default)]
enum Library {
    #[default]
    Unopened,
    Loading(Rc<RefCell<Option<Map>>>),
    Ready(HashMap<&'static str, SavedPack>),
}

// Each request owns its inbox. Dropping it also discards replies that arrived
// before cancellation but haven't been polled yet.
struct Request<T> {
    controller: AbortController,
    replies: Rc<RefCell<T>>,
}

impl<T: Default> Request<T> {
    fn new() -> Result<Self, wasm_bindgen::JsValue> {
        Ok(Self {
            controller: AbortController::new()?,
            replies: Rc::default(),
        })
    }
}

impl<T> Drop for Request<T> {
    fn drop(&mut self) {
        self.controller.abort();
    }
}

enum Reply {
    Progress(u64, Option<u64>),
    Done(Result<SavedPack, DownloadError>),
}

#[derive(Default)]
enum Download {
    #[default]
    Idle,
    Pending {
        project: &'static Project,
        progress: (u64, Option<u64>),
        request: Request<Option<Reply>>,
    },
    Failed(&'static Project, DownloadError),
}

type IconReplies = Vec<(&'static str, Vec<u8>)>;

#[derive(Default)]
pub(crate) struct Recommendations {
    pub(crate) open: Option<Loader>,
    pub(crate) confirming_delete: Option<&'static Project>,
    deletions: Vec<Deletion>,
    icons: HashMap<&'static str, Image>,
    images: Option<ImageCache>,
    icon_request: Option<Request<IconReplies>>,
    downloads: [Download; 2],
    library: Library,
}

impl Recommendations {
    pub(crate) fn icon(&self, id: &str) -> Option<&Image> {
        self.icons.get(id)
    }

    pub(crate) fn open(&mut self, loader: Loader, wake: &Waker) {
        if self.open == Some(loader) {
            return;
        }
        self.close();
        self.open = Some(loader);
        if matches!(self.library, Library::Unopened) {
            let reply = Rc::new(RefCell::new(None));
            self.library = Library::Loading(Rc::clone(&reply));
            let wake = wake.clone();
            spawn_local(async move {
                reply.replace(Some(load_packs().await.unwrap_or_default()));
                wake();
            });
        }
        let mut missing = loader.projects();
        missing.retain(|project| !self.icons.contains_key(project.id));
        if missing.is_empty() {
            return;
        }
        let Ok(request) = Request::new() else { return };
        let signal = request.controller.signal();
        let replies = Rc::clone(&request.replies);
        self.icon_request = Some(request);
        self.images
            .get_or_insert_with(|| ImageCache::new(wake.clone()));
        let wake = wake.clone();
        spawn_local(async move {
            let Ok(mut urls) = web::icon_urls(&missing, &signal).await else {
                return;
            };
            // At most one fetch and one scaled image per catalog entry, even
            // if the metadata contains duplicate listings.
            for project in missing {
                let Some(index) = urls.iter().position(|(id, _)| *id == project.id) else {
                    continue;
                };
                let (id, url) = urls.swap_remove(index);
                let signal = signal.clone();
                let replies = Rc::clone(&replies);
                let wake = wake.clone();
                spawn_local(async move {
                    if let Ok(bytes) = web::icon(&url, &signal).await
                        && !signal.aborted()
                    {
                        replies.borrow_mut().push((id, bytes));
                        wake();
                    }
                });
            }
        });
    }

    pub(crate) fn close(&mut self) {
        self.open = None;
        self.confirming_delete = None;
        self.icon_request = None;
    }

    pub(crate) fn restoring(&self) -> bool {
        matches!(self.library, Library::Loading(_))
    }

    pub(crate) fn poll_library(&mut self) -> bool {
        if let Library::Ready(packs) = &mut self.library {
            let pending = self.deletions.len();
            self.deletions.retain(|deletion| {
                let Some(success) = deletion.reply.take() else {
                    return true;
                };
                if success {
                    packs.remove(deletion.id);
                } else if let Some(pack) = packs.get_mut(deletion.id) {
                    pack.delete_failed = true;
                }
                false
            });
            return pending != self.deletions.len();
        }
        let Library::Loading(reply) = &self.library else {
            return false;
        };
        let Some(files) = reply.take() else {
            return false;
        };
        let mut packs = HashMap::new();
        for loader in [Loader::Minecraft, Loader::Iris] {
            for (_, projects) in loader.sections() {
                for project in *projects {
                    if let Ok(file) = files.get(&project.id.into()).dyn_into::<File>()
                        && file.size() > 0.0
                        && file.size() <= MAX_PACK_BYTES as f64
                    {
                        packs.insert(project.id, SavedPack::new(file, true));
                    }
                }
            }
        }
        self.library = Library::Ready(packs);
        true
    }

    pub(crate) fn saved(&self, project: &Project) -> Option<&SavedPack> {
        match &self.library {
            Library::Ready(packs) => packs.get(project.id),
            _ => None,
        }
    }

    pub(crate) fn deleting(&self, project: &Project) -> bool {
        self.deletions.iter().any(|delete| delete.id == project.id)
    }

    pub(crate) fn delete_confirmed(&mut self, wake: &Waker) {
        let Some(project) = self.confirming_delete.take() else {
            return;
        };
        let Library::Ready(packs) = &mut self.library else {
            return;
        };
        let Some(pack) = packs.get_mut(project.id) else {
            return;
        };
        if !pack.persistent {
            packs.remove(project.id);
            return;
        }
        // Keep the ZIP available until IndexedDB commits. A failed delete must
        // not turn into an unnecessary download, or overwrite a later save.
        let reply = Rc::new(Cell::new(None));
        self.deletions.push(Deletion {
            id: project.id,
            reply: Rc::clone(&reply),
        });
        pack.delete_failed = false;
        let wake = wake.clone();
        spawn_local(async move {
            reply.set(Some(delete_pack(project.id).await.is_ok()));
            wake();
        });
    }

    pub(crate) fn poll_icons(&mut self) -> bool {
        let Some(request) = &self.icon_request else {
            return false;
        };
        let mut replies = request.replies.borrow_mut();
        if replies.is_empty() {
            return false;
        }
        let images = self.images.as_ref().expect("icon cache initialized");
        let limits = ImageLimits::new()
            .with_max_side(1024)
            .with_max_alloc(8 << 20)
            .with_first_frame_only(true);
        for (id, bytes) in replies.drain(..) {
            let image = images.load_scaled_with_limits(bytes, PACK_ICON, 2.0, limits);
            self.icons.insert(id, image);
        }
        true
    }

    pub(crate) fn download(&self, loader: Loader) -> Option<(&'static Project, u64, Option<u64>)> {
        match self.downloads[loader as usize] {
            Download::Pending {
                project, progress, ..
            } => Some((project, progress.0, progress.1)),
            _ => None,
        }
    }

    pub(crate) fn error(&self, loader: Loader) -> Option<(&'static Project, &DownloadError)> {
        match &self.downloads[loader as usize] {
            Download::Failed(project, error) => Some((*project, error)),
            _ => None,
        }
    }

    pub(crate) fn cancel(&mut self, loader: Loader) {
        self.downloads[loader as usize] = Download::Idle;
    }

    pub(crate) fn start(&mut self, loader: Loader, project: &'static Project, wake: &Waker) {
        let slot = &mut self.downloads[loader as usize];
        let request = match Request::new() {
            Ok(request) => request,
            Err(error) => {
                *slot = Download::Failed(project, error.into());
                return;
            }
        };
        let signal = request.controller.signal();
        let replies = Rc::clone(&request.replies);
        *slot = Download::Pending {
            project,
            progress: (0, None),
            request,
        };
        let wake = wake.clone();
        spawn_local(async move {
            // Only the latest byte count matters between frames.
            let send = |reply| {
                if !signal.aborted() && replies.replace(Some(reply)).is_none() {
                    wake();
                }
            };
            let result = web::download(project, loader, &signal, |received, total| {
                send(Reply::Progress(received, total));
            })
            .await;
            let result = match result {
                Ok(file) => {
                    let persistent = save_pack(project.id, &file, &signal).await.is_ok();
                    Ok(SavedPack::new(file, persistent))
                }
                Err(error) => Err(error),
            };
            send(Reply::Done(result));
        });
    }

    pub(crate) fn matches(&self, file: &Blob, project: &Project) -> bool {
        // Local ZIPs with the same name must not appear selected.
        self.saved(project).is_some_and(|pack| &*pack.file == file)
    }

    pub(crate) fn poll_download(&mut self, loader: Loader, changed: &mut bool) -> Option<File> {
        let slot = &mut self.downloads[loader as usize];
        let Download::Pending {
            project,
            progress,
            request,
        } = slot
        else {
            return None;
        };
        let reply = request.replies.take()?;
        *changed = true;
        match reply {
            Reply::Progress(received, total) => {
                *progress = (received, total);
                None
            }
            Reply::Done(Ok(pack)) => {
                let Library::Ready(packs) = &mut self.library else {
                    unreachable!("downloads start after the library opens");
                };
                let file = pack.file.clone();
                packs.insert(project.id, pack);
                *slot = Download::Idle;
                Some(file)
            }
            Reply::Done(Err(error)) => {
                *slot = Download::Failed(project, error);
                None
            }
        }
    }
}
