//! Each worker owns its reply queue. Replacing a busy mesher cancels synchronous
//! WASM work and discards even replies already delivered to the browser thread.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use js_sys::{Array, Uint8Array};
use rune::Waker;
use wasm_bindgen::prelude::*;
use web_sys::{ErrorEvent, MessageEvent, Worker, WorkerOptions, WorkerType};

use super::wire;

pub(crate) enum Event {
    Mesh { data: wire::Event, textured: bool },
    Progress { received: u32, total: u32 },
    PackReady,
    Failed(String),
    TextureFailed(String),
}

struct Task {
    worker: Worker,
    replies: Rc<RefCell<VecDeque<JsValue>>>,
    _receive: Closure<dyn Fn(web_sys::Event)>,
}

impl Task {
    fn new(wake: Waker) -> Result<Self, JsValue> {
        let options = WorkerOptions::new();
        options.set_type(WorkerType::Module);
        let worker = Worker::new_with_options("./worker.js", &options)?;
        let replies = Rc::new(RefCell::new(VecDeque::new()));
        let queue = Rc::clone(&replies);
        let receive = Closure::<dyn Fn(web_sys::Event)>::new(move |event: web_sys::Event| {
            let reply = if event.type_() == "message" {
                event.unchecked_into::<MessageEvent>().data()
            } else if event.type_() == "error" {
                event.prevent_default();
                let detail = event
                    .dyn_ref::<ErrorEvent>()
                    .map(ErrorEvent::message)
                    .unwrap_or_default();
                if detail.is_empty() {
                    "Unable to start the preview worker.".into()
                } else {
                    format!("Preview worker failed: {detail}").into()
                }
            } else {
                "Unable to read the preview worker's response.".into()
            };
            queue.borrow_mut().push_back(reply);
            wake();
        });
        let callback = Some(receive.as_ref().unchecked_ref());
        worker.set_onmessage(callback);
        worker.set_onerror(callback);
        worker.set_onmessageerror(callback);
        Ok(Self {
            worker,
            replies,
            _receive: receive,
        })
    }

    fn submit(idle: Option<Self>, wake: &Waker, request: &JsValue) -> Result<Self, JsValue> {
        let task = match idle {
            Some(task) => task,
            None => Self::new(wake.clone())?,
        };
        task.worker.post_message(request)?;
        Ok(task)
    }

    fn next(&self) -> Option<JsValue> {
        self.replies.borrow_mut().pop_front()
    }
}

impl Drop for Task {
    fn drop(&mut self) {
        self.worker.set_onmessage(None);
        self.worker.set_onerror(None);
        self.worker.set_onmessageerror(None);
        self.worker.terminate();
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Change {
    Model,
    Overlay,
    Vanilla,
}

#[derive(Default)]
pub(crate) struct Loader {
    wake: Option<Waker>,
    file: Option<Uint8Array>,
    max_side: u32,
    vanilla: Option<Uint8Array>,
    overlay: Option<Uint8Array>,
    mesher: Option<Task>,
    busy: bool,
    download: Option<Task>,
    reload_pack: bool,
    colors_visible: bool,
    error: Option<String>,
}

impl Loader {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn set_waker(&mut self, wake: Waker) {
        self.wake = Some(wake);
        self.retry();
    }

    pub(crate) fn open(&mut self, bytes: Vec<u8>, max_side: u32) {
        self.file = Some(Uint8Array::from(bytes.as_slice()));
        self.max_side = max_side;
        self.retry();
    }

    pub(crate) fn close(&mut self) {
        self.cancel();
        self.file = None;
        if let Some(wake) = &self.wake {
            wake();
        }
    }

    pub(crate) fn cancel(&mut self) {
        self.mesher = None;
        self.busy = false;
        self.colors_visible = false;
        self.error = None;
    }

    pub(crate) fn retry(&mut self) {
        self.colors_visible = false;
        self.submit(Change::Model);
        self.download_pack();
    }

    pub(crate) fn set_pack(&mut self, bytes: Option<Vec<u8>>) {
        self.overlay = bytes.as_deref().map(Uint8Array::from);
        self.colors_visible = false;
        self.submit(Change::Overlay);
    }

    fn submit(&mut self, change: Change) {
        let (Some(file), Some(wake)) = (&self.file, &self.wake) else {
            return;
        };
        let idle = self.mesher.take().filter(|_| !self.busy);
        let request = Array::of4(
            file,
            &JsValue::UNDEFINED,
            &JsValue::UNDEFINED,
            &self.max_side.into(),
        );
        request.set(4, (change == Change::Model || idle.is_none()).into());
        if let Some(pack) = &self.vanilla {
            // A warm worker reuses parsed archives. An empty overlay removes the cached layer.
            let install = idle.is_none() || change == Change::Vanilla;
            if install {
                request.set(1, pack.clone().into());
            }
            if install || change == Change::Overlay {
                if let Some(overlay) = &self.overlay {
                    request.set(2, overlay.clone().into());
                } else if !install {
                    request.set(2, Uint8Array::new_with_length(0).into());
                }
            }
        }
        self.error = None;
        match Task::submit(idle, wake, &request) {
            Ok(task) => {
                self.mesher = Some(task);
                self.busy = true;
            }
            Err(error) => {
                self.busy = false;
                self.error = Some(message(error));
                wake();
            }
        }
    }

    fn download_pack(&mut self) {
        if self.vanilla.is_some() || self.download.is_some() {
            return;
        }
        let Some(wake) = &self.wake else { return };
        let request = if self.reload_pack {
            "reload-pack"
        } else {
            "pack"
        };
        match Task::submit(None, wake, &request.into()) {
            Ok(task) => self.download = Some(task),
            Err(error) => {
                self.error = Some(message(error));
                wake();
            }
        }
    }

    pub(crate) fn colors_shown(&mut self) {
        self.colors_visible = true;
        // The last download callback may have fired while the mesher was busy.
        if self.download.is_some()
            && let Some(wake) = &self.wake
        {
            wake();
        }
    }

    pub(crate) fn next(&mut self) -> Option<Event> {
        if let Some(error) = self.error.take() {
            return Some(self.failure(error));
        }
        if let Some(download) = &self.download
            && let Some(reply) = download
                .replies
                .borrow_mut()
                .pop_front_if(|value| Array::is_array(value))
        {
            let progress = reply.unchecked_into::<Array>();
            return Some(Event::Progress {
                received: progress.get(0).as_f64()? as u32,
                total: progress.get(1).as_f64()? as u32,
            });
        }
        if self.busy {
            let reply = self.mesher.as_ref()?.next()?;
            let result = match reply.dyn_into::<Uint8Array>() {
                Ok(bytes) => wire::decode(&bytes),
                Err(error) => {
                    // Only a rejected vanilla archive invalidates the downloaded bytes.
                    if error.is_instance_of::<js_sys::Error>() {
                        self.vanilla = None;
                        self.reload_pack = true;
                    }
                    Err(message(error))
                }
            };
            return Some(match result {
                Ok(data) => {
                    self.busy = !matches!(data, wire::Event::Done { .. });
                    Event::Mesh {
                        data,
                        textured: self.vanilla.is_some(),
                    }
                }
                Err(error) => {
                    let failure = self.failure(error);
                    self.cancel();
                    failure
                }
            });
        }
        // Cache the pack at home, but don't replace a mesh before its first frame.
        if self.mesher.is_some() && !self.colors_visible {
            return None;
        }
        let reply = self.download.as_ref()?.next()?;
        self.download = None;
        match reply.dyn_into::<Uint8Array>() {
            Ok(pack) => {
                self.vanilla = Some(pack);
                self.reload_pack = false;
                if self.colors_visible {
                    self.submit(Change::Vanilla);
                }
                Some(Event::PackReady)
            }
            Err(error) => {
                // An incomplete or wrongly sized response may also be cached.
                self.reload_pack = true;
                Some(Event::TextureFailed(message(error)))
            }
        }
    }

    fn failure(&self, error: String) -> Event {
        if self.colors_visible {
            Event::TextureFailed(error)
        } else {
            Event::Failed(error)
        }
    }
}

fn message(value: JsValue) -> String {
    if let Some(error) = value.dyn_ref::<js_sys::Error>() {
        error.message().into()
    } else {
        value.as_string().unwrap_or_else(|| format!("{value:?}"))
    }
}
