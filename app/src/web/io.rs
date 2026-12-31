//! Browser-local file input and PNG export. Schematic and pack bytes stay on the client.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::thread::LocalKey;

use js_sys::{Array, Uint8Array};
use rune::{El, FileDragId};
use wasm_bindgen::{JsCast, closure::Closure};
use web_sys::{Blob, Document, Event, File, HtmlAnchorElement, HtmlInputElement, Url};

use crate::app::App;
use crate::web::mesh::MAX_PACK_BYTES;
use crate::{app, formats};

const PICKER: &str = "viewer-file";
const SHADER_PICKER: &str = "viewer-shader";

thread_local! {
    // Rune queues Send updates, but browser files must stay on the UI thread.
    static NEXT_ID: Cell<u64> = const { Cell::new(0) };
    static SCHEMATIC: RefCell<Option<(u64, Blob)>> = const { RefCell::new(None) };
    static PACK: RefCell<Option<(u64, Blob)>> = const { RefCell::new(None) };
    static SHADER: RefCell<Option<(u64, File)>> = const { RefCell::new(None) };
    static LAST_DROP: Cell<Option<(FileDragId, bool)>> = const { Cell::new(None) };
}

pub(crate) fn is_pack(name: &str) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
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

pub(crate) fn stash_file(name: &str, file: Blob) -> impl FnOnce() -> Option<Blob> + Send + use<> {
    stash(if is_pack(name) { &PACK } else { &SCHEMATIC }, file)
}

pub(crate) fn stash_shader(file: File) -> impl FnOnce() -> Option<File> + Send {
    stash(&SHADER, file)
}

pub(crate) fn shader_pick_pending() -> bool {
    SHADER.with_borrow(Option::is_some)
}

pub(crate) fn cancel_shader() {
    SHADER.set(None);
}

pub(crate) fn cancel_open() {
    SCHEMATIC.set(None);
}

pub(crate) fn cancel_pack() {
    PACK.set(None);
}

fn document() -> Result<Document, String> {
    web_sys::window()
        .and_then(|window| window.document())
        .ok_or_else(|| t!("web_io.document.unavailable").to_owned())
}

pub(crate) fn install() -> Result<(), String> {
    let document = document()?;
    install_picker(&document, PICKER)?;
    install_picker(&document, SHADER_PICKER)
}

fn install_picker(document: &Document, id: &'static str) -> Result<(), String> {
    let input: HtmlInputElement = document
        .create_element("input")
        .map_err(|_| t!("web_io.picker.create"))?
        .unchecked_into();
    input.set_id(id);
    input.set_type("file");
    input.set_hidden(true);
    let shader = id == SHADER_PICKER;
    set_filter(&input, shader);
    let change = Closure::<dyn FnMut(Event)>::new(move |event: Event| {
        let input: HtmlInputElement = event.current_target().unwrap().unchecked_into();
        if let Some(files) = input.files() {
            if files.length() != 1 {
                app::error(t!("web_io.file.one").into());
            } else if let Some(file) = files.get(0) {
                if shader {
                    open_shader(file);
                } else {
                    open(file, input.accept() == ".zip", None);
                }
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
    if pack_only {
        input.set_accept(".zip");
    } else {
        input.set_accept(&format!("{},.zip", formats::EXTENSIONS.join(",")));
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

fn open_shader(file: File) {
    let name = file.name();
    if !is_pack(&name) {
        app::error(t!("web.shaders.zip_only").into());
    } else if file.size() == 0.0 {
        app::error(t!("web_io.file.empty", name = name));
    } else {
        app::open_shader(file);
    }
}

pub(crate) fn pick(pack_only: bool) -> Result<(), String> {
    let input = picker(PICKER)?;
    set_filter(&input, pack_only);
    input.click();
    Ok(())
}

pub(crate) fn drop_target(viewer: El) -> El {
    let mut extensions = [".zip"; formats::EXTENSIONS.len() + 1];
    extensions[1..].copy_from_slice(formats::EXTENSIONS);
    viewer
        .accepts_extensions(&extensions)
        .on_drop_hover(|s: &mut App, inside, _| s.dropping = inside)
        .on_drop_file_handles(|_: &mut App, files, tx| {
            let [handle] = files else {
                app::error(t!("web_io.file.one").into());
                return;
            };
            match handle
                .js_file()
                .and_then(|value| value.dyn_into::<File>().ok())
            {
                Some(file) => open(file, false, tx.drag_id()),
                None => app::error(t!("web_io.file.read", name = handle.name())),
            }
        })
        .on_drop_rejected_file_handles(|_: &mut App, files, tx| {
            // Rune delivers the accepted part of a mixed drop before the rejected part.
            if let Some((id, pack)) = LAST_DROP.take()
                && Some(id) == tx.drag_id()
            {
                if pack {
                    cancel_pack();
                } else {
                    cancel_open();
                }
                app::error(t!("web_io.file.one").into());
            } else if files.len() != 1 {
                app::error(t!("web_io.file.one").into());
            } else {
                app::error(unsupported());
            }
        })
}

fn unsupported() -> String {
    t!(
        "web_io.file.unsupported",
        extensions = formats::EXTENSIONS.join(", ")
    )
}

fn open(file: File, pack_only: bool, drag: Option<FileDragId>) {
    let name = file.name();
    let pack = is_pack(&name);
    let limit = if pack {
        cancel_pack();
        MAX_PACK_BYTES
    } else if pack_only {
        app::error(t!("web_io.file.pack_only").into());
        return;
    } else if formats::is_supported_path(Path::new(&name)) {
        cancel_open();
        formats::MAX_SCHEMATIC_BYTES
    } else {
        app::error(unsupported());
        return;
    };
    let size = file.size();
    if size == 0.0 {
        app::error(t!("web_io.file.empty", name = name));
        return;
    }
    if size > limit as f64 {
        app::error(t!(
            "web_io.file.too_large",
            name = name,
            limit = limit >> 20
        ));
        return;
    }
    LAST_DROP.set(drag.map(|id| (id, pack)));
    app::open_file(name, file.into());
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
