//! Session-only Modrinth requests. Browser files stay on Rune's UI thread.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use js_sys::WeakMap;
use rune::{Image, ImageCache, ImageLimits, Waker};
use wasm_bindgen_futures::spawn_local;
use web_sys::{AbortController, Blob, File};

use crate::modrinth::{Loader, Project, web};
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
    Done(Result<File, String>),
}

struct Download {
    loader: Loader,
    project: &'static Project,
    progress: (u64, Option<u64>),
    request: Request<Option<Reply>>,
}

type IconReplies = Vec<(&'static str, Vec<u8>)>;

#[derive(Default)]
pub(crate) struct Recommendations {
    pub(crate) open: Option<Loader>,
    icons: HashMap<&'static str, Image>,
    images: Option<ImageCache>,
    icon_request: Option<Request<IconReplies>>,
    pending: Option<Download>,
    failed: Option<(Loader, &'static Project, String)>,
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

    pub(crate) fn download(&self) -> Option<(&'static Project, u64, Option<u64>)> {
        let pending = self.pending.as_ref()?;
        Some((pending.project, pending.progress.0, pending.progress.1))
    }

    pub(crate) fn error(&self) -> Option<(&'static Project, &str)> {
        let (_, project, message) = self.failed.as_ref()?;
        Some((*project, message))
    }

    pub(crate) fn take_error(&mut self) -> Option<(Loader, &'static Project, String)> {
        self.failed.take()
    }

    pub(crate) fn cancel(&mut self) {
        self.pending = None;
        self.failed = None;
    }

    pub(crate) fn cancel_for(&mut self, loader: Loader) {
        if self.pending.as_ref().is_some_and(|p| p.loader == loader)
            || self
                .failed
                .as_ref()
                .is_some_and(|(kind, ..)| *kind == loader)
        {
            self.cancel();
        }
    }

    pub(crate) fn start(&mut self, loader: Loader, project: &'static Project, wake: &Waker) {
        self.cancel();
        let request = match Request::new() {
            Ok(request) => request,
            Err(error) => {
                let message = t!("packs.error.modrinth", error = format!("{error:?}"));
                self.failed = Some((loader, project, message));
                return;
            }
        };
        let signal = request.controller.signal();
        let replies = Rc::clone(&request.replies);
        self.pending = Some(Download {
            loader,
            project,
            progress: (0, None),
            request,
        });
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

    pub(crate) fn downloading_shader(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|p| p.loader == Loader::Iris)
    }

    pub(crate) fn poll_download(&mut self, changed: &mut bool) -> Option<(Loader, File)> {
        let pending = self.pending.as_mut()?;
        let reply = pending.request.replies.take()?;
        *changed = true;
        match reply {
            Reply::Progress(received, total) => {
                pending.progress = (received, total);
                None
            }
            Reply::Done(result) => {
                let Download {
                    loader, project, ..
                } = self.pending.take().unwrap();
                match result {
                    Ok(file) => {
                        self.sources.set(&file, &project.id.into());
                        Some((loader, file))
                    }
                    Err(message) => {
                        self.failed = Some((loader, project, message));
                        None
                    }
                }
            }
        }
    }
}
