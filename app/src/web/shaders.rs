use std::borrow::Cow;
use std::cell::RefCell;
use std::io::{self, BufReader, Read};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use bincode::Options as _;
use js_sys::{Array, Reflect, Uint8Array};
use litematica_shaderpack::options::{Options, Values};
use litematica_shaderpack::pack::{self, Pack, Request};
use litematica_shaderpack::source::{PackSource, World};
use litematica_shaderpack::translate::Backend;
use rune::Waker;
use wasm_bindgen::prelude::*;
use web_sys::{ErrorEvent, File, MessageEvent, Window, Worker, WorkerOptions, WorkerType};

use super::mesh::MAX_PACK_BYTES;
use crate::render::pack::shader_host;

const MAX_VALUES_BYTES: usize = 1 << 20;
const MAX_COMPILED_BYTES: usize = 128 << 20;
// Only the browser thread can interrupt a synchronous WASM compile.
const TIMEOUT_MS: i32 = 180_000;

#[wasm_bindgen]
pub fn compile_shader_pack(
    name: &str,
    bytes: &[u8],
    values: &[u8],
    max_workgroup_bytes: u32,
) -> Result<Vec<u8>, JsValue> {
    if bytes.len() > MAX_PACK_BYTES || values.len() > MAX_VALUES_BYTES {
        return Err("Shader pack input exceeds the browser limit".into());
    }
    let values: Values = bincode::DefaultOptions::new()
        .with_limit(MAX_VALUES_BYTES as u64)
        .deserialize(values)
        .map_err(|error| error.to_string())?;
    let source = PackSource::from_zip(name, bytes).map_err(|error| error.to_string())?;
    let host = shader_host();
    let request = Request {
        path: Path::new(name),
        values: &values,
        host: &host,
        world: World::Overworld,
        backend: Backend::WebGpu,
    };
    let compiled = pack::load_for_device(&source, &request, max_workgroup_bytes)
        .map_err(|error| error.to_string())?;
    drop(source);
    bincode::DefaultOptions::new()
        .with_limit(MAX_COMPILED_BYTES as u64)
        .serialize(&compiled)
        .map_err(|error| error.to_string().into())
}

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = console, js_name = warn)]
    fn warn(message: &str);
}

struct ReplyReader {
    bytes: Uint8Array,
    offset: u32,
}

impl Read for ReplyReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let count = out.len().min((self.bytes.length() - self.offset) as usize);
        if count != 0 {
            let end = self.offset + count as u32;
            self.bytes
                .subarray(self.offset, end)
                .copy_to(&mut out[..count]);
            self.offset = end;
        }
        Ok(count)
    }
}

pub(crate) struct Compiled {
    pub(crate) file: File,
    pub(crate) pack: Arc<Pack>,
    pub(crate) options: Options,
    pub(crate) values: Values,
    pub(crate) disabled: Vec<String>,
    pub(crate) warning_dismissed: bool,
}

impl Compiled {
    fn decode(bytes: Uint8Array, file: File, values: Values) -> Result<Self, String> {
        let length = bytes.length();
        if length as usize > MAX_COMPILED_BYTES {
            return Err(t!("web_worker.response_failed").into());
        }
        let mut input = BufReader::new(ReplyReader { bytes, offset: 0 });
        let pack::DevicePack {
            pack,
            options,
            disabled,
        } = bincode::DefaultOptions::new()
            .with_limit(u64::from(length))
            .deserialize_from(&mut input)
            .map_err(|error| error.to_string())?;
        // deserialize_from permits trailing bytes, including any already buffered.
        if !input.buffer().is_empty() || input.get_ref().offset != length {
            return Err(t!("web_worker.response_failed").into());
        }
        let compiled = Self {
            file,
            pack: Arc::new(pack),
            options,
            values,
            disabled,
            warning_dismissed: false,
        };
        compiled.report_diagnostics();
        Ok(compiled)
    }

    pub(crate) fn effective_values(&self) -> Cow<'_, Values> {
        let mut values = Cow::Borrowed(&self.values);
        for name in &self.disabled {
            values.to_mut().insert(name.clone(), "false".to_owned());
        }
        values
    }

    fn report_diagnostics(&self) {
        if !self.disabled.is_empty() {
            warn(&format!(
                "{}: temporarily disabled {} to fit the WebGPU workgroup storage limit",
                self.pack.name,
                self.disabled.join(", ")
            ));
        }
        let errors = &self.pack.errors;
        if errors.is_empty() {
            return;
        }
        let profile = self
            .options
            .current_profile(&self.effective_values())
            .unwrap_or("-");
        warn(&format!(
            "{} (profile: {profile}): {} shader pack diagnostics",
            self.pack.name,
            errors.len()
        ));
        for error in errors.iter().take(128) {
            warn(&format!("{:.256}: {:.4096}", error.origin, error.message));
        }
    }
}

enum Reply {
    Waiting(Option<(u64, u64)>),
    Ready(Uint8Array),
    Failed(String),
}

impl Reply {
    fn receive(event: web_sys::Event) -> Self {
        if event.type_() == "error" {
            event.prevent_default();
            let detail = event.dyn_ref::<ErrorEvent>().map(ErrorEvent::message);
            return Self::Failed(match detail.filter(|s| !s.is_empty()) {
                Some(detail) => t!("web_worker.failed", detail = detail),
                None => t!("web_worker.start_failed").into(),
            });
        }
        if event.type_() != "message" {
            return Self::Failed(t!("web_worker.response_failed").into());
        }
        let data = event.unchecked_into::<MessageEvent>().data();
        if data.is_instance_of::<Uint8Array>() {
            return Self::Ready(data.unchecked_into());
        }
        if Array::is_array(&data) {
            let progress = data.unchecked_into::<Array>();
            if let (Some(received), Some(total)) =
                (progress.get(0).as_f64(), progress.get(1).as_f64())
                && received >= 0.0
                && received <= total
                && total > 0.0
            {
                return Self::Waiting(
                    (received < total).then_some((received as u64, total as u64)),
                );
            }
            return Self::Failed(t!("web_worker.response_failed").into());
        }
        let field = |key: &str| Reflect::get(&data, &key.into()).ok()?.as_string();
        let detail = field("message").unwrap_or_default();
        match field("kind").as_deref() {
            Some("pack") => Self::Failed(detail),
            Some("read") => Self::Failed(t!("web.shaders.read_failed").into()),
            Some("download") => Self::Failed(t!("web.shaders.download_failed", detail = detail)),
            Some("compile") => Self::Failed(t!("web_worker.failed", detail = detail)),
            _ => Self::Failed(t!("web_worker.response_failed").into()),
        }
    }
}

struct Pending {
    file: File,
    values: Values,
    window: Window,
    timer: i32,
    reply: Rc<RefCell<Reply>>,
    _receive: Closure<dyn Fn(web_sys::Event)>,
    _timeout: Closure<dyn Fn()>,
}

struct CompilerWorker {
    worker: Worker,
    pending: Option<Pending>,
}

impl CompilerWorker {
    fn new() -> Result<Self, JsValue> {
        let options = WorkerOptions::new();
        options.set_type(WorkerType::Module);
        let worker = Worker::new_with_options("./shader-worker.js", &options)?;
        Ok(Self {
            worker,
            pending: None,
        })
    }

    fn submit(
        &mut self,
        wake: Waker,
        file: File,
        values: Values,
        data: &[u8],
        max_workgroup_bytes: u32,
    ) -> Result<(), JsValue> {
        let window = web_sys::window().ok_or_else(|| t!("web_worker.start_failed"))?;
        let reply = Rc::new(RefCell::new(Reply::Waiting(None)));
        let receive = {
            let reply = Rc::clone(&reply);
            let wake = wake.clone();
            Closure::<dyn Fn(web_sys::Event)>::new(move |event| {
                if matches!(*reply.borrow(), Reply::Waiting(_)) {
                    *reply.borrow_mut() = Reply::receive(event);
                    wake();
                }
            })
        };
        let timeout = {
            let reply = Rc::clone(&reply);
            let worker = self.worker.clone();
            Closure::<dyn Fn()>::new(move || {
                if matches!(*reply.borrow(), Reply::Waiting(_)) {
                    worker.terminate();
                    *reply.borrow_mut() = Reply::Failed(t!("web.shaders.timeout").into());
                    wake();
                }
            })
        };
        let timer = window.set_timeout_with_callback_and_timeout_and_arguments_0(
            timeout.as_ref().unchecked_ref(),
            TIMEOUT_MS,
        )?;
        let callback = Some(receive.as_ref().unchecked_ref());
        self.worker.set_onmessage(callback);
        self.worker.set_onerror(callback);
        self.worker.set_onmessageerror(callback);
        let data = Uint8Array::from(data);
        let request = Array::of4(
            &file,
            &data,
            &max_workgroup_bytes.into(),
            &wasm_bindgen::module(),
        );
        self.pending = Some(Pending {
            file,
            values,
            window,
            timer,
            reply,
            _receive: receive,
            _timeout: timeout,
        });
        self.worker
            .post_message_with_transfer(&request, &Array::of1(&data.buffer()))
    }

    fn finish(&mut self) -> Option<Pending> {
        let pending = self.pending.take()?;
        pending.window.clear_timeout_with_handle(pending.timer);
        self.worker.set_onmessage(None);
        self.worker.set_onerror(None);
        self.worker.set_onmessageerror(None);
        Some(pending)
    }
}

impl Drop for CompilerWorker {
    fn drop(&mut self) {
        drop(self.finish());
        self.worker.terminate();
    }
}

#[derive(Default)]
pub(crate) struct ShaderCompiler {
    wake: Option<Waker>,
    max_workgroup_bytes: u32,
    worker: Option<CompilerWorker>,
}

impl ShaderCompiler {
    pub(crate) fn set_waker(&mut self, wake: Waker) {
        self.wake = Some(wake);
    }

    pub(crate) fn set_workgroup_limit(&mut self, bytes: u32) {
        self.max_workgroup_bytes = bytes;
    }

    pub(crate) fn start(&mut self, file: File, values: Values) -> Result<(), String> {
        // Take ownership before validation so local rejections free the idle worker too.
        let idle = self.worker.take().filter(|worker| worker.pending.is_none());
        if file.size() > MAX_PACK_BYTES as f64 {
            return Err(t!("web.shaders.too_large", limit = MAX_PACK_BYTES >> 20));
        }
        let data = bincode::DefaultOptions::new()
            .with_limit(MAX_VALUES_BYTES as u64)
            .serialize(&values)
            .map_err(|error| error.to_string())?;
        let failed = |error: JsValue| t!("web_worker.failed", detail = format!("{error:?}"));
        let mut worker = match idle {
            Some(worker) => worker,
            None => CompilerWorker::new().map_err(failed)?,
        };
        let wake = self.wake.clone().expect("viewer installed");
        worker
            .submit(wake, file, values, &data, self.max_workgroup_bytes)
            .map_err(failed)?;
        self.worker = Some(worker);
        Ok(())
    }

    pub(crate) fn cancel(&mut self) -> Option<(File, Values)> {
        let pending = self.worker.as_mut()?.finish()?;
        self.shutdown();
        Some((pending.file, pending.values))
    }

    pub(crate) fn shutdown(&mut self) {
        self.worker = None;
    }

    fn pending(&self) -> Option<&Pending> {
        self.worker.as_ref()?.pending.as_ref()
    }

    pub(crate) fn busy(&self) -> bool {
        self.pending().is_some()
    }

    pub(crate) fn progress(&self) -> Option<(u64, u64)> {
        match *self.pending()?.reply.borrow() {
            Reply::Waiting(progress) => progress,
            _ => None,
        }
    }

    pub(crate) fn poll(&mut self) -> Option<Result<Compiled, String>> {
        if matches!(*self.pending()?.reply.borrow(), Reply::Waiting(_)) {
            return None;
        }
        let mut worker = self.worker.take()?;
        let pending = worker.finish()?;
        let result = match pending.reply.replace(Reply::Waiting(None)) {
            Reply::Ready(bytes) => Compiled::decode(bytes, pending.file, pending.values),
            Reply::Failed(error) => Err(error),
            Reply::Waiting(_) => unreachable!(),
        };
        if result.is_ok() {
            self.worker = Some(worker);
        }
        Some(result)
    }
}
