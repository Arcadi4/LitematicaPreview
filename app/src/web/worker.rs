//! Each worker owns its replies. Replacing a busy worker cancels synchronous
//! WASM work and discards even replies already delivered to the browser thread.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use bincode::Options;
use js_sys::{Array, Float32Array, Object, Reflect, Uint8Array};
use litematica_shaderpack::pack::Pack as ShaderPack;
use rune::Waker;
use wasm_bindgen::prelude::*;
use web_sys::{Blob, ErrorEvent, MessageEvent, Worker, WorkerOptions, WorkerType};

use super::wire;

pub(crate) enum Event {
    Mesh { data: wire::Event, textured: bool },
    Materials(Result<Vec<wire::MaterialRow>, String>),
    Progress { received: u32, total: u32 },
    PackReady,
    DownloadFailed(String),
    Failed(Failure, String),
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Failure {
    Model,
    Overlay,
    Vanilla,
    Worker,
}

pub(crate) struct WorldRequest {
    /// Region coordinates and immutable sources, nearest first.
    pub(crate) regions: Vec<((i32, i32), Blob)>,
    pub(crate) focus: Option<[f32; 3]>,
    /// Radius in 16-block columns.
    pub(crate) distance: u32,
}

enum Input<'a> {
    Document(&'a Blob),
    World(&'a WorldRequest),
}

enum Request<'a> {
    Focus(&'a WorldRequest),
    Download {
        reload: bool,
    },
    Mesh {
        input: Input<'a>,
        vanilla: Option<&'a Blob>,
        overlay: Option<&'a Blob>,
        clear_overlay: bool,
        max_side: u32,
        need_bounds: bool,
        shader: Option<&'a ShaderPack>,
    },
    Materials {
        model: Option<&'a Blob>,
        vanilla: Option<&'a Blob>,
    },
}

impl Request<'_> {
    fn send(self, worker: &Worker) -> Result<(), JsValue> {
        let request = Object::new();
        let set = |key: &str, value: &JsValue| Reflect::set(&request, &key.into(), value);
        let source = |model: Option<&Blob>, vanilla: Option<&Blob>| -> Result<(), JsValue> {
            set("module", &wasm_bindgen::module())?;
            set("chinese", &crate::i18n::is_chinese().into())?;
            if let Some(file) = model {
                set("model", file)?;
            }
            if let Some(pack) = vanilla {
                set("vanilla", pack)?;
            }
            Ok(())
        };
        let set_world = |world: &WorldRequest| -> Result<(), JsValue> {
            let regions = Array::new();
            for ((x, z), file) in &world.regions {
                regions.push(&Array::of3(&(*x).into(), &(*z).into(), file));
            }
            set("regions", &regions)?;
            set("distance", &world.distance.into())?;
            if let Some(focus) = world.focus {
                set("focus", &Float32Array::from(focus.as_slice()))?;
            }
            Ok(())
        };
        match self {
            Self::Focus(world) => {
                set("kind", &"focus".into())?;
                set_world(world)?;
            }
            Self::Download { reload } => {
                set("kind", &"download".into())?;
                set("reload", &reload.into())?;
            }
            Self::Materials { model, vanilla } => {
                set("kind", &"materials".into())?;
                source(model, vanilla)?;
            }
            Self::Mesh {
                input,
                vanilla,
                overlay,
                clear_overlay,
                max_side,
                need_bounds,
                shader,
            } => {
                set("kind", &"mesh".into())?;
                set("maxSide", &max_side.into())?;
                set("needBounds", &need_bounds.into())?;
                match input {
                    Input::Document(file) => source(need_bounds.then_some(file), vanilla)?,
                    Input::World(world) => {
                        source(None, vanilla)?;
                        set_world(world)?;
                    }
                }
                if let Some(pack) = overlay {
                    set("overlay", pack)?;
                } else if clear_overlay {
                    set("clearOverlay", &JsValue::TRUE)?;
                }
                if let Some(pack) = shader {
                    let rules = wire::Shader {
                        blocks: &pack.blocks,
                        entities: &pack.entities,
                        resources: litematica_render::pack::resource_paths(pack),
                    };
                    let bytes = bincode::DefaultOptions::new()
                        .serialize(&rules)
                        .map_err(|error| JsValue::from_str(&error.to_string()))?;
                    let rules = Uint8Array::from(bytes.as_slice());
                    set("shader", &rules)?;
                    return worker
                        .post_message_with_transfer(&request, &Array::of1(&rules.buffer()));
                }
            }
        }
        worker.post_message(&request)
    }
}

pub(super) struct Task<T = VecDeque<JsValue>> {
    pub(super) worker: Worker,
    pub(super) replies: Rc<RefCell<T>>,
    _receive: Closure<dyn Fn(web_sys::Event)>,
}

impl<T: Default + 'static> Task<T> {
    pub(super) fn new(
        script: &str,
        wake: Waker,
        on_reply: fn(&mut T, JsValue),
    ) -> Result<Self, JsValue> {
        let options = WorkerOptions::new();
        options.set_type(WorkerType::Module);
        let worker = Worker::new_with_options(script, &options)?;
        let replies = Rc::new(RefCell::new(T::default()));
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
                    t!("web_worker.start_failed").into()
                } else {
                    t!("web_worker.failed", detail = detail).into()
                }
            } else {
                t!("web_worker.response_failed").into()
            };
            on_reply(&mut queue.borrow_mut(), reply);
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
}

impl Task {
    fn submit(idle: Option<Self>, wake: &Waker, request: Request<'_>) -> Result<Self, JsValue> {
        let task = match idle {
            Some(task) => task,
            None => Self::new("./worker.js", wake.clone(), VecDeque::push_back)?,
        };
        request.send(&task.worker)?;
        Ok(task)
    }

    fn next(&self) -> Option<JsValue> {
        self.replies.borrow_mut().pop_front()
    }
}

impl<T> Drop for Task<T> {
    fn drop(&mut self) {
        self.worker.set_onmessage(None);
        self.worker.set_onerror(None);
        self.worker.set_onmessageerror(None);
        self.worker.terminate();
    }
}

#[derive(PartialEq)]
enum Job {
    Idle,
    Mesh,
    World,
    Materials,
}

struct Mesher {
    task: Task,
    job: Job,
    document: Option<Blob>,
    textured: bool,
    overlay: Option<Blob>,
}

#[derive(Default)]
enum Pack {
    #[default]
    NotStarted,
    Downloading(Task),
    Ready(Blob),
    Failed,
}

#[derive(Default)]
pub(crate) struct Loader {
    wake: Option<Waker>,
    mesher: Option<Mesher>,
    pack: Pack,
}

impl Loader {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn set_waker(&mut self, wake: Waker) {
        self.wake = Some(wake);
    }

    pub(crate) fn cancel(&mut self) {
        self.mesher = None;
    }

    pub(crate) fn has_textures(&self) -> bool {
        matches!(self.pack, Pack::Ready(_))
    }

    pub(crate) fn download_pack(&mut self) -> Result<(), String> {
        let reload = match self.pack {
            Pack::NotStarted => false,
            Pack::Failed => true,
            _ => return Ok(()),
        };
        let wake = self.wake.as_ref().expect("viewer installed");
        match Task::submit(None, wake, Request::Download { reload }) {
            Ok(task) => {
                self.pack = Pack::Downloading(task);
                Ok(())
            }
            Err(error) => {
                self.pack = Pack::Failed;
                Err(message(error))
            }
        }
    }

    fn vanilla(&self, cached: Option<&Mesher>) -> Option<&Blob> {
        match &self.pack {
            Pack::Ready(bytes) if !cached.is_some_and(|m| m.textured) => Some(bytes),
            _ => None,
        }
    }

    pub(crate) fn materials(&mut self, file: &Blob) -> Result<(), String> {
        if self.mesher.as_ref().is_some_and(|m| m.job != Job::Idle) {
            return Err(t!("web_worker.busy").into());
        }
        let wake = self.wake.as_ref().expect("viewer installed");
        let mut idle = self.mesher.take();
        // A failed replacement can leave the previous scene without a worker.
        let request = Request::Materials {
            model: (idle.as_ref().and_then(|m| m.document.as_ref()) != Some(file)).then_some(file),
            vanilla: self.vanilla(idle.as_ref()),
        };
        let overlay = idle.as_mut().and_then(|m| m.overlay.take());
        let task = Task::submit(idle.map(|m| m.task), wake, request).map_err(message)?;
        self.mesher = Some(Mesher {
            task,
            job: Job::Materials,
            document: Some(file.clone()),
            textured: self.has_textures(),
            overlay,
        });
        Ok(())
    }

    pub(crate) fn build(
        &mut self,
        file: &Blob,
        opening: bool,
        overlay: Option<&Blob>,
        max_side: u32,
        shader: Option<&ShaderPack>,
    ) -> Result<(), String> {
        self.submit(Input::Document(file), opening, overlay, max_side, shader)
    }

    pub(crate) fn build_world(
        &mut self,
        world: &WorldRequest,
        overlay: Option<&Blob>,
        max_side: u32,
        shader: Option<&ShaderPack>,
    ) -> Result<(), String> {
        self.submit(Input::World(world), true, overlay, max_side, shader)
    }

    pub(crate) fn focus_world(&self, world: &WorldRequest) -> Result<(), String> {
        let mesher = self
            .mesher
            .as_ref()
            .filter(|m| m.job == Job::World)
            .ok_or_else(|| t!("web_worker.response_failed").to_owned())?;
        Request::Focus(world)
            .send(&mesher.task.worker)
            .map_err(message)
    }

    fn submit(
        &mut self,
        input: Input<'_>,
        opening: bool,
        overlay: Option<&Blob>,
        max_side: u32,
        shader: Option<&ShaderPack>,
    ) -> Result<(), String> {
        let wake = self.wake.as_ref().expect("viewer installed");
        // A busy worker owns its queue. Drop both, even if a materials reply
        // has arrived but hasn't been polled yet.
        let idle = self.mesher.take().filter(|m| m.job == Job::Idle);
        let cached = idle.as_ref();
        let document = match &input {
            Input::Document(file) => Some(*file),
            Input::World(_) => None,
        };
        let need_bounds = opening || cached.and_then(|m| m.document.as_ref()) != document;
        let textured = self.has_textures();
        let overlay = overlay.filter(|_| textured);
        let changed = cached.and_then(|m| m.overlay.as_ref()) != overlay;
        let request = Request::Mesh {
            input,
            vanilla: self.vanilla(cached),
            overlay: overlay.filter(|_| changed),
            clear_overlay: changed && overlay.is_none(),
            max_side,
            need_bounds,
            shader,
        };
        let task = Task::submit(idle.map(|m| m.task), wake, request).map_err(message)?;
        self.mesher = Some(Mesher {
            task,
            job: if document.is_none() {
                Job::World
            } else {
                Job::Mesh
            },
            document: document.cloned(),
            textured,
            overlay: overlay.cloned(),
        });
        Ok(())
    }

    pub(crate) fn next(&mut self) -> Option<Event> {
        if let Pack::Downloading(task) = &self.pack
            && let Some(reply) = task.next()
        {
            if let Some((received, total)) = progress(&reply) {
                return Some(Event::Progress { received, total });
            }
            return Some(match reply.dyn_into::<Blob>() {
                Ok(bytes) => {
                    self.pack = Pack::Ready(bytes);
                    Event::PackReady
                }
                Err(error) => {
                    self.pack = Pack::Failed;
                    Event::DownloadFailed(message(error))
                }
            });
        }
        let mesher = self.mesher.as_mut().filter(|m| m.job != Job::Idle)?;
        let reply = mesher
            .task
            .next()?
            .dyn_into::<Uint8Array>()
            .map_err(|error| {
                let kind = match field(&error, "kind").as_deref() {
                    Some("model") => Failure::Model,
                    Some("overlay") => Failure::Overlay,
                    Some("vanilla") => {
                        self.pack = Pack::Failed;
                        Failure::Vanilla
                    }
                    _ => Failure::Worker,
                };
                (kind, message(error))
            });
        // A fresh materials worker can be the first to read the downloaded pack.
        if mesher.job == Job::Materials && !matches!(reply, Err((Failure::Vanilla, _))) {
            let result = reply
                .map_err(|(_, message)| message)
                .and_then(|bytes| wire::decode_materials(&bytes));
            if result.is_ok() {
                mesher.job = Job::Idle;
            } else {
                self.mesher = None;
            }
            return Some(Event::Materials(result));
        }
        let result =
            reply.and_then(|bytes| wire::decode(&bytes).map_err(|error| (Failure::Worker, error)));
        Some(match result {
            Ok(data) => {
                if mesher.job == Job::Mesh && matches!(data, wire::Event::Done { .. }) {
                    mesher.job = Job::Idle;
                }
                Event::Mesh {
                    data,
                    textured: mesher.textured,
                }
            }
            Err((kind, message)) => Event::Failed(kind, message),
        })
    }
}

pub(super) fn progress(value: &JsValue) -> Option<(u32, u32)> {
    let progress = value.dyn_ref::<Array>()?;
    let received = progress.get(0).as_f64()?;
    let total = progress.get(1).as_f64()?;
    (received >= 0.0 && received <= total && total > 0.0 && total <= f64::from(u32::MAX))
        .then_some((received as u32, total as u32))
}

pub(super) fn field(value: &JsValue, name: &str) -> Option<String> {
    Reflect::get(value, &name.into()).ok()?.as_string()
}

fn message(value: JsValue) -> String {
    if let Some(message) = value.as_string() {
        return message;
    }
    let detail = || field(&value, "message").unwrap_or_else(|| format!("{value:?}"));
    match field(&value, "reason").as_deref() {
        Some("http") => t!(
            "web_worker.download.http",
            status = field(&value, "status").unwrap_or_default()
        ),
        Some("oversized") => t!("web_worker.download.oversized").into(),
        Some("incomplete") => t!("web_worker.download.incomplete").into(),
        Some("timeout") => t!("web_worker.download.timeout").into(),
        Some("network") => t!("web_worker.download.failed", error = detail()),
        Some("read") => match field(&value, "kind").as_deref() {
            Some("model") => t!("web_worker.model.read_failed").into(),
            Some("vanilla") => t!("web_worker.pack.vanilla_read_failed", error = detail()),
            _ => t!("web_worker.pack.read_failed").into(),
        },
        Some("wasmTrap") => t!("web_worker.wasm_trap").into(),
        Some("unknownRequest") => t!("web_worker.unknown_request").into(),
        _ => detail(),
    }
}
