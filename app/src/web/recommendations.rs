//! Session-only Modrinth requests. Browser files stay on Rune's UI thread.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use js_sys::WeakMap;
use rune::{Image, ImageCache, ImageLimits, Waker};
use wasm_bindgen_futures::spawn_local;
use web_sys::{AbortController, Blob, File};

use crate::modrinth::{DownloadError, Loader, Project, web};
use crate::viewer_ui::recommendations::PACK_ICON;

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
    Done(Result<File, DownloadError>),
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
    icons: HashMap<&'static str, Image>,
    images: Option<ImageCache>,
    icon_request: Option<Request<IconReplies>>,
    downloads: [Download; 2],
    // A File keeps its identity through local selection, rollback and shader
    // recompilation. Don't retain its bytes or infer provenance from its name.
    sources: WeakMap,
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
        self.icon_request = None;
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
            send(Reply::Done(result));
        });
    }

    pub(crate) fn matches(&self, file: &Blob, project: &Project) -> bool {
        self.sources.get(file) == project.id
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
            Reply::Done(Ok(file)) => {
                self.sources.set(&file, &project.id.into());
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
