use std::borrow::Cow;
use std::io::{self, BufReader, Read};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use bincode::Options as _;
use js_sys::{Array, Uint8Array};
use litematica_shaderpack::options::{Options, Values};
use litematica_shaderpack::pack::{self, Pack, Request};
use litematica_shaderpack::source::{PackSource, World};
use litematica_shaderpack::translate::{Backend, install_worker_panic_hook};
use rune::Waker;
use wasm_bindgen::prelude::*;
use web_sys::{File, Window};

use super::mesh::MAX_PACK_BYTES;
use super::worker::{Task, field, progress};
use litematica_render::pack::shader_host;

const MAX_VALUES_BYTES: usize = 1 << 20;
const MAX_COMPILED_BYTES: usize = 128 << 20;
// Only the browser thread can interrupt a synchronous WASM compile.
const TIMEOUT_MS: i32 = 180_000;

#[wasm_bindgen]
pub fn compile_shader_pack(
    name: &str,
    bytes: &[u8],
    settings: &[u8],
    max_workgroup_bytes: u32,
) -> Result<Vec<u8>, JsValue> {
    install_worker_panic_hook();
    if bytes.len() > MAX_PACK_BYTES || settings.len() > MAX_VALUES_BYTES {
        return Err("Shader pack input exceeds the browser limit".into());
    }
    let (world, values): (World, Values) = bincode::DefaultOptions::new()
        .with_limit(MAX_VALUES_BYTES as u64)
        .deserialize(settings)
        .map_err(|error| error.to_string())?;
    let source = PackSource::from_zip(name, bytes).map_err(|error| error.to_string())?;
    let host = shader_host();
    let request = Request {
        path: Path::new(name),
        values: &values,
        host: &host,
        world,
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
    workgroup_limit: u32,
}

impl Compiled {
    fn decode(bytes: Uint8Array) -> Result<pack::DevicePack, String> {
        let length = bytes.length();
        if length as usize > MAX_COMPILED_BYTES {
            return Err(t!("web_worker.response_failed").into());
        }
        let mut input = BufReader::new(ReplyReader { bytes, offset: 0 });
        let compiled = bincode::DefaultOptions::new()
            .with_limit(u64::from(length))
            .deserialize_from(&mut input)
            .map_err(|error| error.to_string())?;
        // deserialize_from permits trailing bytes, including any already buffered.
        if !input.buffer().is_empty() || input.get_ref().offset != length {
            return Err(t!("web_worker.response_failed").into());
        }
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

#[derive(Default)]
struct Reply {
    progress: Option<(u64, u64)>,
    result: Option<JsValue>,
}

impl Reply {
    fn receive(&mut self, data: JsValue) {
        if self.result.is_some() {
            return;
        }
        if let Some((received, total)) = progress(&data) {
            self.progress = (received < total).then_some((u64::from(received), u64::from(total)));
        } else {
            self.progress = None;
            self.result = Some(data);
        }
    }
}

fn failure(data: JsValue, kind: Option<&str>) -> String {
    if let Some(message) = data.as_string() {
        return message;
    }
    let detail = || field(&data, "message").unwrap_or_default();
    match kind {
        Some("pack") => detail(),
        Some("read") => t!("web.shaders.read_failed").into(),
        Some("download") => {
            let detail = match field(&data, "reason").as_deref() {
                Some("http") => format!("HTTP {}", field(&data, "status").unwrap_or_default()),
                Some("oversized") => t!("web_worker.compiler.oversized").into(),
                Some("incomplete") => t!("web_worker.compiler.incomplete").into(),
                Some("timeout") => t!("web_worker.compiler.timeout").into(),
                _ => detail(),
            };
            t!("web.shaders.download_failed", detail = detail)
        }
        Some("start") => t!("web_worker.compiler.start_failed", detail = detail()),
        Some("compile") => t!("web_worker.failed", detail = detail()),
        _ => t!("web_worker.response_failed").into(),
    }
}

struct Timer {
    window: Window,
    handle: i32,
    _callback: Closure<dyn Fn()>,
}

impl Timer {
    fn start(task: &Task<Reply>, wake: Waker) -> Result<Self, JsValue> {
        let window = web_sys::window().ok_or_else(|| t!("web_worker.start_failed"))?;
        let reply = Rc::clone(&task.replies);
        let worker = task.worker.clone();
        let callback = Closure::<dyn Fn()>::new(move || {
            // A completed worker may still be waiting for the next frame to poll it.
            if reply.borrow().result.is_none() {
                worker.terminate();
                reply.borrow_mut().receive(t!("web.shaders.timeout").into());
                wake();
            }
        });
        let handle = window.set_timeout_with_callback_and_timeout_and_arguments_0(
            callback.as_ref().unchecked_ref(),
            TIMEOUT_MS,
        )?;
        Ok(Self {
            window,
            handle,
            _callback: callback,
        })
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        self.window.clear_timeout_with_handle(self.handle);
    }
}

struct Pending {
    file: File,
    values: Values,
    _timer: Timer,
}

#[derive(Default)]
pub(crate) struct ShaderCompiler {
    wake: Option<Waker>,
    max_workgroup_bytes: u32,
    task: Option<Task<Reply>>,
    pending: Option<Pending>,
    failed: Option<(File, Values)>,
    reload: bool,
}

impl ShaderCompiler {
    pub(crate) fn set_waker(&mut self, wake: Waker) {
        self.wake = Some(wake);
    }

    pub(crate) fn set_workgroup_limit(&mut self, bytes: u32) {
        self.max_workgroup_bytes = bytes;
    }

    pub(crate) fn reusable(&self, shader: &Compiled, world: World) -> bool {
        shader.pack.world == world && shader.workgroup_limit == self.max_workgroup_bytes
    }

    pub(crate) fn take_failed(&mut self) -> Option<(File, Values)> {
        self.failed.take()
    }

    pub(crate) fn start(&mut self, file: File, values: Values, world: World) -> Result<(), String> {
        self.failed = None;
        match self.send(&file, &values, world) {
            Ok(timer) => {
                self.pending = Some(Pending {
                    file,
                    values,
                    _timer: timer,
                });
                Ok(())
            }
            Err(error) => {
                self.failed = Some((file, values));
                Err(error)
            }
        }
    }

    fn send(&mut self, file: &File, values: &Values, world: World) -> Result<Timer, String> {
        // Take ownership before validation so local rejections free the idle worker too.
        if self.busy() {
            self.shutdown();
        }
        let idle = self.task.take();
        if file.size() > MAX_PACK_BYTES as f64 {
            return Err(t!("web.shaders.too_large", limit = MAX_PACK_BYTES >> 20));
        }
        let data = bincode::DefaultOptions::new()
            .with_limit(MAX_VALUES_BYTES as u64)
            .serialize(&(world, values))
            .map_err(|error| error.to_string())?;
        let failed = |error: JsValue| t!("web_worker.failed", detail = format!("{error:?}"));
        let wake = self.wake.clone().expect("viewer installed");
        let task = match idle {
            Some(task) => task,
            None => {
                Task::new("./shader-worker.js", wake.clone(), Reply::receive).map_err(failed)?
            }
        };
        let timer = Timer::start(&task, wake).map_err(failed)?;
        let data = Uint8Array::from(data.as_slice());
        let request = Array::of5(
            file,
            &data,
            &self.max_workgroup_bytes.into(),
            &wasm_bindgen::module(),
            &self.reload.into(),
        );
        task.worker
            .post_message_with_transfer(&request, &Array::of1(&data.buffer()))
            .map_err(failed)?;
        self.task = Some(task);
        Ok(timer)
    }

    pub(crate) fn cancel(&mut self) -> Option<(File, Values)> {
        let pending = self.pending.take()?;
        self.task = None;
        Some((pending.file, pending.values))
    }

    pub(crate) fn shutdown(&mut self) {
        self.pending = None;
        self.task = None;
    }

    pub(crate) fn busy(&self) -> bool {
        self.pending.is_some()
    }

    pub(crate) fn pending_file(&self) -> Option<&File> {
        Some(&self.pending.as_ref()?.file)
    }

    pub(crate) fn pending_values(&self, file: &File) -> Option<&Values> {
        let input = self.pending.as_ref()?;
        (&input.file == file).then_some(&input.values)
    }

    pub(crate) fn progress(&self) -> Option<(u64, u64)> {
        self.task.as_ref()?.replies.borrow().progress
    }

    pub(crate) fn poll(&mut self) -> Option<Result<Compiled, String>> {
        let reply = self.task.as_ref()?.replies.borrow_mut().result.take()?;
        let pending = self.pending.take()?;
        let result = match reply.dyn_into::<Uint8Array>() {
            Ok(bytes) => Compiled::decode(bytes),
            Err(error) => {
                let kind = field(&error, "kind");
                self.reload = kind.as_deref() == Some("download");
                Err(failure(error, kind.as_deref()))
            }
        };
        let compiled = match result {
            Ok(compiled) => compiled,
            Err(error) => {
                self.task = None;
                self.failed = Some((pending.file, pending.values));
                return Some(Err(error));
            }
        };
        self.reload = false;
        let shader = Compiled {
            file: pending.file,
            pack: Arc::new(compiled.pack),
            options: compiled.options,
            values: pending.values,
            disabled: compiled.disabled,
            warning_dismissed: false,
            workgroup_limit: self.max_workgroup_bytes,
        };
        shader.report_diagnostics();
        Some(Ok(shader))
    }
}
