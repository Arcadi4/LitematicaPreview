//! Browser-local file input and PNG export. Schematic and pack bytes stay on the client.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::thread::LocalKey;

use js_sys::{Array, Uint8Array};
use rune::El;
use wasm_bindgen::{JsCast, JsValue, closure::Closure, prelude::wasm_bindgen};
use wasm_bindgen_futures::spawn_local;
use web_sys::{
    AbortController, AbortSignal, Blob, Document, Event, File, HtmlAnchorElement, HtmlInputElement,
    Url,
};

use crate::app::App;
use crate::web::mesh::MAX_PACK_BYTES;
use crate::{app, formats};

const PICKER: &str = "viewer-file";
const SHADER_PICKER: &str = "viewer-shader";
const FOLDER_PICKER: &str = "viewer-folder";
const ARCHIVES: &str = ".zip,.7z,.rar,.tar,.tar.gz,.tgz,.tar.bz2,.tbz,.tbz2,.tar.xz,.txz,.tar.lzma,.tar.zst,.tzst,.tar.lz4,.cpio,.cab,.lha,.lzh";

// A drop can contain models and both kinds of pack. A later pack choice
// supersedes only that part of the result, not the whole discovery.
struct PendingDiscovery {
    controller: AbortController,
    skip_pack: bool,
    skip_shader: bool,
}

thread_local! {
    // Rune queues Send updates, but browser files must stay on the UI thread.
    static NEXT_ID: Cell<u64> = const { Cell::new(0) };
    static INCOMING: RefCell<Option<(u64, Vec<Entry>)>> = const { RefCell::new(None) };
    static PACK: RefCell<Option<(u64, Blob)>> = const { RefCell::new(None) };
    static SHADER: RefCell<Option<(u64, File)>> = const { RefCell::new(None) };
    static DISCOVERY: RefCell<Option<PendingDiscovery>> = const { RefCell::new(None) };
}

type Slot<T> = LocalKey<RefCell<Option<(u64, T)>>>;

fn stash<T: 'static>(slot: &'static Slot<T>, file: T) -> impl FnOnce() -> Option<T> + Send {
    let id = NEXT_ID.get() + 1;
    NEXT_ID.set(id);
    slot.set(Some((id, file)));
    move || {
        slot.with_borrow_mut(|file| file.take_if(|(key, _)| *key == id))
            .map(|(_, file)| file)
    }
}

pub(crate) fn stash_collection(entries: Vec<Entry>) -> impl FnOnce() -> Option<Vec<Entry>> + Send {
    stash(&INCOMING, entries)
}

pub(crate) fn stash_file(file: Blob) -> impl FnOnce() -> Option<Blob> + Send {
    stash(&PACK, file)
}

pub(crate) fn stash_shader(file: File) -> impl FnOnce() -> Option<File> + Send {
    stash(&SHADER, file)
}

pub(crate) fn shader_pick_pending() -> bool {
    SHADER.with_borrow(Option::is_some)
}

pub(crate) fn cancel_shader() {
    SHADER.set(None);
    DISCOVERY.with_borrow_mut(|pending| {
        if let Some(discovery) = pending {
            discovery.skip_shader = true;
        }
    });
}

pub(crate) fn discovering() -> bool {
    DISCOVERY.with_borrow(Option::is_some)
}

pub(crate) fn cancel_open() {
    INCOMING.set(None);
    if let Some(discovery) = DISCOVERY.take() {
        discovery.controller.abort();
    }
}

pub(crate) fn cancel_pack() {
    PACK.set(None);
    DISCOVERY.with_borrow_mut(|pending| {
        if let Some(discovery) = pending {
            discovery.skip_pack = true;
        }
    });
}

#[wasm_bindgen(module = "/src/web/import.js")]
extern "C" {
    #[wasm_bindgen(js_name = listenDrops)]
    fn listen_drops(open: &js_sys::Function);
    #[wasm_bindgen(catch)]
    async fn discover(
        inputs: &Array,
        extensions: &str,
        archives: &str,
        limit: usize,
        signal: &AbortSignal,
    ) -> Result<Discovery, JsValue>;

    type Discovery;
    #[wasm_bindgen(method, getter)]
    fn entries(this: &Discovery) -> Array;
    #[wasm_bindgen(method, getter)]
    fn incomplete(this: &Discovery) -> bool;
    #[wasm_bindgen(method, getter)]
    fn pack(this: &Discovery) -> Option<File>;
    #[wasm_bindgen(method, getter)]
    fn shader(this: &Discovery) -> Option<File>;
    #[wasm_bindgen(method)]
    fn close(this: &Discovery);

    #[derive(Clone)]
    type Source;
    #[wasm_bindgen(method, getter)]
    fn path(this: &Source) -> String;
    #[wasm_bindgen(method, getter)]
    fn root(this: &Source) -> usize;
    #[wasm_bindgen(method, getter)]
    fn size(this: &Source) -> f64;
    #[wasm_bindgen(method, getter)]
    fn archived(this: &Source) -> bool;
    #[wasm_bindgen(method, catch)]
    async fn read(this: &Source, signal: &AbortSignal) -> Result<Blob, JsValue>;
}

struct Collection(Discovery);

impl Drop for Collection {
    fn drop(&mut self) {
        self.0.close();
    }
}

#[derive(Clone)]
pub(crate) struct Entry {
    pub(crate) path: String,
    pub(crate) root: usize,
    pub(crate) order: usize,
    source: Source,
    // The last outstanding member owns the worker, including during a read.
    _collection: Rc<Collection>,
}

impl Entry {
    pub(crate) fn archived(&self) -> bool {
        self.source.archived()
    }

    pub(crate) fn size(&self) -> u64 {
        self.source.size() as u64
    }

    pub(crate) async fn read(&self) -> Result<Blob, String> {
        struct Read(AbortController);
        impl Drop for Read {
            fn drop(&mut self) {
                self.0.abort();
            }
        }
        let read = Read(AbortController::new().map_err(|_| import_error("read"))?);
        let blob = self.source.read(&read.0.signal()).await.map_err(|error| {
            if self.archived() {
                import_error(&error.as_string().unwrap_or_default())
            } else {
                t!("web_io.file.read", name = &self.path)
            }
        })?;
        // Direct world regions support sparse Blob.slice reads, even if the
        // complete region would be too large for the schematic decoder.
        if !self.archived()
            && Path::new(&self.path)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("mca"))
        {
            return Ok(blob);
        }
        check_size(&self.path, &blob, formats::MAX_SCHEMATIC_BYTES)?;
        Ok(blob)
    }
}

fn check_size(name: &str, file: &Blob, limit: usize) -> Result<(), String> {
    if file.size() == 0.0 {
        return Err(t!("web_io.file.empty", name = name));
    }
    if file.size() > limit as f64 {
        return Err(t!(
            "web_io.file.too_large",
            name = name,
            limit = limit >> 20
        ));
    }
    Ok(())
}

fn document() -> Result<Document, String> {
    web_sys::window()
        .and_then(|window| window.document())
        .ok_or_else(|| t!("web_io.document.unavailable").to_owned())
}

pub(crate) fn install() -> Result<(), String> {
    let document = document()?;
    install_picker(&document, PICKER)?;
    install_picker(&document, FOLDER_PICKER)?;
    install_picker(&document, SHADER_PICKER)?;
    let drop = Closure::<dyn FnMut(Array)>::new(open);
    listen_drops(drop.into_js_value().unchecked_ref());
    Ok(())
}

fn install_picker(document: &Document, id: &'static str) -> Result<(), String> {
    let input: HtmlInputElement = document
        .create_element("input")
        .map_err(|_| t!("web_io.picker.create"))?
        .unchecked_into();
    input.set_id(id);
    input.set_type("file");
    input.set_hidden(true);
    if id == FOLDER_PICKER {
        input.set_multiple(true);
        input
            .set_attribute("webkitdirectory", "")
            .map_err(|_| t!("web_io.picker.create"))?;
    } else {
        set_filter(&input, id == SHADER_PICKER);
    }
    let change = Closure::<dyn FnMut(Event)>::new(move |event: Event| {
        let input: HtmlInputElement = event.current_target().unwrap().unchecked_into();
        if let Some(files) = input.files()
            && files.length() > 0
        {
            if input.multiple() {
                open(Array::from(files.as_ref()));
            } else if let Some(file) = files.get(0)
                && let Err(message) = open_pack(file, id == SHADER_PICKER)
            {
                app::error(message);
            }
            if id == PICKER {
                set_filter(&input, false);
            }
        }
        // Selecting the same file again must still emit a change event.
        input.set_value("");
    });
    input.set_onchange(Some(change.into_js_value().unchecked_ref()));
    document
        .body()
        .ok_or_else(|| t!("web_io.document.not_ready"))?
        .append_child(&input)
        .map_err(|_| t!("web_io.picker.attach"))?;
    Ok(())
}

fn set_filter(input: &HtmlInputElement, pack_only: bool) {
    input.set_multiple(!pack_only);
    if pack_only {
        input.set_accept(".zip");
    } else {
        // macOS pickers match only the last suffix. Discovery checks the full archive name.
        let mut accept = formats::EXTENSIONS.join(",");
        for suffix in ARCHIVES.split(',') {
            accept.push(',');
            accept.push_str(&suffix[suffix.rfind('.').unwrap()..]);
        }
        input.set_accept(&accept);
    }
}

fn picker(id: &str) -> Result<HtmlInputElement, String> {
    document()?
        .get_element_by_id(id)
        .map(JsCast::unchecked_into)
        .ok_or_else(|| t!("web_io.picker.unavailable").to_owned())
}

pub(crate) fn pick_shader() -> Result<(), String> {
    picker(SHADER_PICKER)?.click();
    Ok(())
}

pub(crate) fn pick_folder() -> Result<(), String> {
    picker(FOLDER_PICKER)?.click();
    Ok(())
}

pub(crate) fn pick(pack_only: bool) -> Result<(), String> {
    let input = picker(PICKER)?;
    set_filter(&input, pack_only);
    input.click();
    Ok(())
}

pub(crate) fn drop_target(viewer: El) -> El {
    // The DOM listener captures both files and folders in one transaction,
    // before Rune partitions handles by extension and loses directory entries.
    viewer
        .on_drop_hover(|s: &mut App, inside, _| s.dropping = inside)
        .on_drop_file_handles(|s: &mut App, _, _| s.dropping = false)
}

fn open_pack(file: File, shader: bool) -> Result<(), String> {
    let name = file.name();
    if !Path::new(&name)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
    {
        let message = if shader {
            t!("web.shaders.zip_only")
        } else {
            t!("web_io.file.pack_only")
        };
        return Err(message.into());
    }
    check_size(&name, &file, MAX_PACK_BYTES)?;
    if shader {
        cancel_shader();
        app::open_shader(file);
    } else {
        cancel_pack();
        app::open_file(name, file.into());
    }
    Ok(())
}

fn import_error(code: &str) -> String {
    match code {
        "limit" => t!("web_io.archive.limit"),
        "encrypted" => t!("web_io.archive.encrypted"),
        "packs" => t!("web_io.archive.packs"),
        "archive" => t!("web_io.archive.invalid"),
        "decoder" => t!("web_io.archive.decoder"),
        _ => t!("web_io.archive.read"),
    }
    .to_owned()
}

fn open(inputs: Array) {
    cancel_open();
    let Ok(controller) = AbortController::new() else {
        app::error(import_error("read"));
        return;
    };
    let signal = controller.signal();
    DISCOVERY.set(Some(PendingDiscovery {
        controller,
        skip_pack: false,
        skip_shader: false,
    }));
    // The picker and drop listeners run outside Rune.
    app::update(|_| {});
    spawn_local(async move {
        let result = discover(
            &inputs,
            &formats::EXTENSIONS.join(","),
            ARCHIVES,
            formats::MAX_SCHEMATIC_BYTES,
            &signal,
        )
        .await
        .map(Collection)
        .map_err(|error| import_error(&error.as_string().unwrap_or_default()));
        if signal.aborted() {
            return;
        }
        let pending = DISCOVERY.take().expect("active discovery");
        if let Err(message) = result.and_then(|collection| dispatch(collection, pending)) {
            app::error(message);
        }
    });
}

fn dispatch(collection: Collection, pending: PendingDiscovery) -> Result<(), String> {
    let files = collection.0.entries();
    let pack = collection.0.pack();
    let shader = collection.0.shader();
    let has_entries = files.length() > 0;
    if !has_entries && pack.is_none() && shader.is_none() {
        return Err(t!(
            "web_io.file.unsupported",
            extensions = formats::EXTENSIONS.join(", ")
        ));
    }
    let incomplete = collection.0.incomplete();
    let pack = pack.filter(|_| !pending.skip_pack);
    let shader = shader.filter(|_| !pending.skip_shader);
    for file in pack.iter().chain(&shader) {
        check_size(&file.name(), file, MAX_PACK_BYTES)?;
    }
    if has_entries {
        let collection = Rc::new(collection);
        app::open_collection(
            files
                .iter()
                .enumerate()
                .map(|(order, value)| {
                    let source = value.unchecked_into::<Source>();
                    Entry {
                        path: source.path(),
                        root: source.root(),
                        order,
                        source,
                        _collection: Rc::clone(&collection),
                    }
                })
                .collect(),
            incomplete,
        );
    } else if pack.is_none() && shader.is_none() && !incomplete {
        // All results were superseded. No open or error update will clear the toast.
        app::update(|_| {});
    }
    if let Some(file) = pack {
        app::open_file(file.name(), file.into());
    }
    if let Some(file) = shader {
        app::open_shader(file);
    }
    if !has_entries && incomplete {
        return Err(t!("web_io.file.incomplete").into());
    }
    Ok(())
}

pub(crate) fn blob(bytes: &[u8]) -> Result<Blob, String> {
    Blob::new_with_u8_array_sequence(&Array::of1(&Uint8Array::from(bytes)))
        .map_err(|_| t!("web_io.file.create").to_owned())
}

pub(crate) fn download(name: &str, png: &Blob) -> Result<(), String> {
    let document = document()?;
    let link: HtmlAnchorElement = document
        .create_element("a")
        .map_err(|_| t!("web_io.download.link"))?
        .unchecked_into();
    let url = Url::create_object_url_with_blob(png).map_err(|_| t!("web_io.download.png"))?;
    link.set_href(&url);
    link.set_download(name);
    link.click();
    // The download starts asynchronously. Revoking in the click handler can cancel it.
    let release = Closure::once_into_js(move || {
        let _ = Url::revoke_object_url(&url);
    });
    web_sys::window()
        .unwrap()
        .set_timeout_with_callback_and_timeout_and_arguments_0(release.unchecked_ref(), 30_000)
        .map_err(|_| t!("web_io.download.cleanup"))?;
    Ok(())
}
