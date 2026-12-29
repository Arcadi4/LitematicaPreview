//! Browser-local file input and PNG export. Schematic and pack bytes stay on the client.

use std::cell::{Cell, RefCell};
use std::path::Path;

use js_sys::{Array, Uint8Array};
use rune::{El, FileDragId};
use wasm_bindgen::{JsCast, closure::Closure};
use web_sys::{Blob, Document, Event, File, HtmlAnchorElement, HtmlInputElement, Url};

use crate::app::App;
use crate::web::mesh::MAX_PACK_BYTES;
use crate::{app, formats};

const PICKER: &str = "viewer-file";
const ONE_FILE: &str = "Choose one schematic or texture pack at a time.";

thread_local! {
    // Rune queues Send updates, but browser files must stay on the UI thread.
    static NEXT_ID: Cell<u64> = const { Cell::new(0) };
    static SCHEMATIC: RefCell<Option<(u64, Blob)>> = const { RefCell::new(None) };
    static PACK: RefCell<Option<(u64, Blob)>> = const { RefCell::new(None) };
    static LAST_DROP: Cell<Option<(FileDragId, bool)>> = const { Cell::new(None) };
}

fn is_pack(name: &str) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
}

pub(crate) fn stash_file(name: &str, file: Blob) -> u64 {
    let id = NEXT_ID.get() + 1;
    NEXT_ID.set(id);
    let slot = if is_pack(name) { &PACK } else { &SCHEMATIC };
    slot.set(Some((id, file)));
    id
}

pub(crate) fn take_file(id: u64) -> Option<Blob> {
    [&SCHEMATIC, &PACK].into_iter().find_map(|slot| {
        slot.with_borrow_mut(|file| file.take_if(|(key, _)| *key == id))
            .map(|(_, blob)| blob)
    })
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
    set_filter(&input, false);
    let change = Closure::<dyn FnMut(Event)>::new(|event: Event| {
        let input: HtmlInputElement = event.current_target().unwrap().unchecked_into();
        if let Some(files) = input.files() {
            if files.length() != 1 {
                app::error(ONE_FILE.into());
            } else if let Some(file) = files.get(0) {
                open(file, input.accept() == ".zip", None);
            }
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
    Ok(())
}

fn set_filter(input: &HtmlInputElement, pack_only: bool) {
    if pack_only {
        input.set_accept(".zip");
    } else {
        input.set_accept(&format!("{},.zip", formats::EXTENSIONS.join(",")));
    }
}

pub(crate) fn pick(pack_only: bool) -> Result<(), String> {
    let input: HtmlInputElement = document()?
        .get_element_by_id(PICKER)
        .ok_or("The file picker is unavailable.")?
        .unchecked_into();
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
                app::error(ONE_FILE.into());
                return;
            };
            match handle
                .js_file()
                .and_then(|value| value.dyn_into::<File>().ok())
            {
                Some(file) => open(file, false, tx.drag_id()),
                None => app::error(format!(
                    "Could not read {}. Choose the file again.",
                    handle.name()
                )),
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
                app::error(ONE_FILE.into());
            } else if files.len() != 1 {
                app::error(ONE_FILE.into());
            } else {
                app::error(unsupported());
            }
        })
}

fn unsupported() -> String {
    format!(
        "Choose a schematic ({}) or a .zip texture pack.",
        formats::EXTENSIONS.join(", ")
    )
}

fn open(file: File, pack_only: bool, drag: Option<FileDragId>) {
    let name = file.name();
    let pack = is_pack(&name);
    let limit = if pack {
        cancel_pack();
        MAX_PACK_BYTES
    } else if pack_only {
        app::error("Choose a .zip texture pack.".into());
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
        app::error(format!("{name} is empty."));
        return;
    }
    if size > limit as f64 {
        app::error(format!("{name} exceeds the {} MiB limit.", limit >> 20));
        return;
    }
    LAST_DROP.set(drag.map(|id| (id, pack)));
    app::open_file(name, file.into());
}

pub(crate) fn blob(bytes: &[u8]) -> Result<Blob, String> {
    Blob::new_with_u8_array_sequence(&Array::of1(&Uint8Array::from(bytes)))
        .map_err(|_| "Could not create the schematic file.".to_owned())
}

pub(crate) fn download(name: &str, png: &Blob) -> Result<(), String> {
    let document = document()?;
    let link: HtmlAnchorElement = document
        .create_element("a")
        .map_err(|_| "Could not create the download link.")?
        .unchecked_into();
    let url =
        Url::create_object_url_with_blob(png).map_err(|_| "Could not create the PNG download.")?;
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
