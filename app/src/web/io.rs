//! Browser-local file input and PNG export. Schematic and pack bytes stay on the client.

use std::cell::Cell;
use std::path::Path;

use js_sys::{Array, Uint8Array};
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{
    Blob, BlobPropertyBag, Document, DragEvent, Event, FileList, HtmlAnchorElement,
    HtmlInputElement, Url,
};

use crate::web::mesh::{MAX_PACK_BYTES, MAX_SCHEMATIC_BYTES};
use crate::{app, formats};

const PICKER: &str = "viewer-file";

thread_local! {
    // A pack and a schematic can be read concurrently. Later choices supersede earlier
    // reads of the same kind, even when a small file finishes before a large one.
    static SCHEMATIC: Cell<u64> = const { Cell::new(0) };
    static PACK: Cell<u64> = const { Cell::new(0) };
}

pub(crate) fn cancel_open() {
    SCHEMATIC.set(SCHEMATIC.get() + 1);
}

pub(crate) fn cancel_pack() {
    PACK.set(PACK.get() + 1);
}

fn document() -> Result<Document, String> {
    web_sys::window()
        .and_then(|window| window.document())
        .ok_or_else(|| "The browser document is unavailable.".to_owned())
}

pub(crate) fn install() -> Result<(), String> {
    let document = document()?;
    let input: HtmlInputElement = document
        .create_element("input")
        .map_err(|_| "Could not create the file picker.")?
        .unchecked_into();
    input.set_id(PICKER);
    input.set_type("file");
    input.set_hidden(true);
    input.set_accept(&format!("{},.zip", formats::EXTENSIONS.join(",")));
    let change = Closure::<dyn FnMut(Event)>::new(|event: Event| {
        let input: HtmlInputElement = event.current_target().unwrap().unchecked_into();
        if let Some(files) = input.files() {
            open(files);
        }
        // Selecting the same file again must still emit a change event.
        input.set_value("");
    });
    input.set_onchange(Some(change.into_js_value().unchecked_ref()));
    document
        .body()
        .ok_or("The browser document is not ready.")?
        .append_child(&input)
        .map_err(|_| "Could not attach the file picker.")?;

    // Intercept file drags before Rune's canvas handlers choose a drop effect or
    // offer the same data to a focused text field. Leave other drag types alone.
    let listener = Closure::<dyn FnMut(DragEvent)>::new(drag).into_js_value();
    for kind in ["dragenter", "dragover", "dragleave", "drop"] {
        document
            .add_event_listener_with_callback_and_bool(kind, listener.unchecked_ref(), true)
            .map_err(|_| "Could not enable file drops.")?;
    }
    Ok(())
}

pub(crate) fn pick() -> Result<(), String> {
    let input: HtmlInputElement = document()?
        .get_element_by_id(PICKER)
        .ok_or("The file picker is unavailable.")?
        .unchecked_into();
    input.click();
    Ok(())
}

fn drag(event: DragEvent) {
    let Some(data) = event.data_transfer() else {
        return;
    };
    if !data.types().includes(&JsValue::from_str("Files"), 0) {
        return;
    }
    event.prevent_default();
    event.stop_propagation();
    match event.type_().as_str() {
        "dragenter" => app::drop_hover(true),
        "dragover" => data.set_drop_effect("copy"),
        "dragleave" if event.related_target().is_none() => app::drop_hover(false),
        "drop" => {
            app::drop_hover(false);
            if let Some(files) = data.files() {
                open(files);
            }
        }
        _ => {}
    }
}

fn open(files: FileList) {
    if files.length() != 1 {
        app::error("Choose one schematic or texture pack at a time.".into());
        return;
    }
    // Browsers clear the drop's FileList as soon as the event handler returns.
    let file = files.get(0).unwrap();
    let name = file.name();
    let path = Path::new(&name);
    let (request, limit) = if formats::is_supported_path(path) {
        (&SCHEMATIC, MAX_SCHEMATIC_BYTES)
    } else if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
    {
        (&PACK, MAX_PACK_BYTES)
    } else {
        app::error(format!(
            "Choose a schematic ({}) or a .zip texture pack.",
            formats::EXTENSIONS.join(", ")
        ));
        return;
    };
    let id = request.get() + 1;
    request.set(id);
    let size = file.size();
    if size == 0.0 {
        app::error(format!("{name} is empty."));
        return;
    }
    if size > limit as f64 {
        app::error(format!("{name} exceeds the {} MiB limit.", limit >> 20));
        return;
    }
    spawn_local(async move {
        let buffer = JsFuture::from(file.array_buffer()).await;
        if request.get() != id {
            return;
        }
        match buffer {
            Ok(bytes) => app::open_file(name, Uint8Array::new(&bytes).to_vec()),
            Err(_) => app::error(format!("Could not read {name}. Choose the file again.")),
        }
    });
}

pub(crate) fn download(name: &str, png: &[u8]) -> Result<(), String> {
    let document = document()?;
    let link: HtmlAnchorElement = document
        .create_element("a")
        .map_err(|_| "Could not create the download link.")?
        .unchecked_into();
    let options = BlobPropertyBag::new();
    options.set_type("image/png");
    let parts = Array::of1(&Uint8Array::from(png));
    let blob = Blob::new_with_u8_array_sequence_and_options(&parts, &options)
        .map_err(|_| "Could not create the PNG file.")?;
    let url = Url::create_object_url_with_blob(&blob)
        .map_err(|_| "Could not create the PNG download.")?;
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
        .map_err(|_| "Could not schedule cleanup of the PNG download.")?;
    Ok(())
}
