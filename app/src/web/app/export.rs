//! Export the current preview, without the surrounding Rune controls.

use std::path::Path;

use js_sys::{Array, Object, Promise, Reflect};
use rune::{El, row};
use rune_kit::{
    Button, ButtonVariant, ControlSize, Dialog, IconButton, IconButtonVariant, Kit, Menu, MenuItem,
    Placement,
};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::{JsFuture, future_to_promise, spawn_local};
use web_sys::{ClipboardItem, DomException, File, FilePropertyBag, Navigator, ShareData};

use super::{App, Modal, update};
use crate::ui::icons::Icon;
use crate::web::io;
use litematica_render::capture::CaptureJob;
use litematica_render::capture::ImageFormat;

#[derive(Clone, Copy)]
enum Action {
    Copy,
    Png,
    Jpeg,
    Share,
}

pub(crate) fn controls(s: &App, kit: &Kit, layers: &mut Vec<El>, compact: bool) -> El {
    let disabled = !s.can_capture();
    let button = |icon: Icon, label, help| {
        IconButton::new(icon.glyph())
            .variant(IconButtonVariant::GhostMuted)
            .control_size(ControlSize::Small)
            .label(label)
            .help(if disabled {
                t!("web_export.wait")
            } else {
                help
            })
            .aria_disabled(disabled)
    };
    let icon = if compact { Icon::Save } else { Icon::More };
    let label = t!("web_export.menu");
    let trigger = button(icon, label, label)
        .expanded(s.export_menu.is_open())
        .build(kit);
    let mut menu = Menu::new("image-export")
        .label(label)
        .placement(Placement::BottomEnd)
        .trigger(trigger)
        .open_state(&s.export_menu, |s: &mut App| &mut s.export_menu);
    if s.export_menu.is_open() {
        let item = |key, label, action| {
            MenuItem::new(label)
                .key(key)
                .aria_disabled(disabled)
                .on_select(move |s: &mut App| s.export(action))
        };
        if compact {
            menu = menu
                .item(item("copy", t!("view.image.copy"), Action::Copy))
                .item(item("png", t!("web.save_png"), Action::Png));
        }
        menu = menu.item(item("jpeg", t!("web_export.jpeg"), Action::Jpeg));
        if can_share_png() {
            menu = menu.item(item("share", t!("web_export.share"), Action::Share));
        }
    }
    let menu = menu.build(kit, layers);
    if compact {
        return menu;
    }
    row()
        .center_y()
        .gap(2.0)
        .child(
            button(
                Icon::Copy,
                t!("view.image.copy"),
                t!("view.image.copy_help"),
            )
            .on_press(|s: &mut App| s.export(Action::Copy))
            .build(kit)
            .key("copy-image"),
        )
        .child(
            button(Icon::Save, t!("web.save_png"), t!("web.save_png_help"))
                .on_press(|s: &mut App| s.export(Action::Png))
                .build(kit)
                .key("save-image"),
        )
        .child(menu)
}

impl App {
    fn export(&mut self, action: Action) {
        if !self.can_capture() {
            return;
        }
        let job = {
            let mut slot = self.gpu.borrow_mut();
            let Some(gpu) = slot.as_mut() else { return };
            let (Some(scene), Some(size)) = (&mut gpu.displayed, gpu.size) else {
                return;
            };
            scene.capture(size, &self.camera)
        };
        let job = match job {
            Ok(job) => job,
            Err(error) => {
                self.show_error(error.to_string(), false);
                return;
            }
        };
        self.capturing = true;
        let id = self.capture_id;
        let (format, extension) = match action {
            Action::Copy => {
                let write = copy(job);
                spawn_local(async move {
                    let error = write.await.err();
                    finish(id, move |s| {
                        s.copy_result(const { litematica_i18n::key("view.image.copied") }, error);
                        Ok(())
                    });
                });
                return;
            }
            Action::Png | Action::Share => (ImageFormat::Png, "png"),
            Action::Jpeg => (ImageFormat::Jpeg, "jpg"),
        };
        // Never send a local directory or archive path to a share target.
        let stem = self
            .name()
            .and_then(|name| name.rsplit(['/', '\\']).next())
            .and_then(|name| {
                if self.is_world() {
                    Some(name)
                } else {
                    Path::new(name).file_stem()?.to_str()
                }
            })
            .unwrap_or_else(|| t!("settings.mode.preview"));
        let name = format!("{stem}.{extension}");
        spawn_local(async move {
            let image = job.encode(format).await;
            finish(id, move |s| {
                let image = image?;
                if matches!(action, Action::Share) {
                    s.share_image(&name, &image)
                } else {
                    io::download(&name, &image)
                }
            });
        });
    }

    fn share_image(&mut self, name: &str, image: &web_sys::Blob) -> Result<(), String> {
        let nav = navigator();
        let data = share_data(name, &Array::of1(image))
            .ok()
            .filter(|data| nav.can_share_with_data(data))
            .ok_or_else(|| t!("web_export.share_failed"))?;
        // A File, unlike a ClipboardItem, cannot contain a promise. If the GPU took
        // longer than the activation window, keep this frame for one fresh press.
        let activation = nav.user_activation();
        if !activation.is_undefined() && !activation.is_active() {
            self.close_modal();
            self.modal = Some(Modal::Share(data));
        } else {
            self.open_share_sheet(&data);
        }
        Ok(())
    }

    fn open_share_sheet(&mut self, data: &ShareData) {
        let sharing = navigator().share_with_data(data);
        self.capturing = true;
        let id = self.capture_id;
        spawn_local(async move {
            let result = JsFuture::from(sharing).await;
            finish(id, move |_| match result {
                Ok(_) => Ok(()),
                Err(error)
                    if error
                        .dyn_ref::<DomException>()
                        .is_some_and(|e| e.name() == "AbortError") =>
                {
                    Ok(())
                }
                Err(_) => Err(t!("web_export.share_failed").into()),
            });
        });
    }
}

fn finish(id: u64, done: impl FnOnce(&mut App) -> Result<(), String> + Send + 'static) {
    update(move |s| {
        if s.capture_id == id {
            s.capturing = false;
            if let Err(message) = done(s) {
                s.show_error(message, false);
            }
        }
    });
}

fn navigator() -> Navigator {
    web_sys::window().expect("browser UI thread").navigator()
}

fn has_method(object: &JsValue, method: &str) -> bool {
    Reflect::get(object, &method.into()).is_ok_and(|value| value.is_function())
}

// Start clipboard.write in the press handler, before awaiting WebGPU or the PNG
// encoder. Observe both promises even when permission is denied before readback.
fn copy(job: CaptureJob) -> impl Future<Output = Result<(), String>> {
    let png = future_to_promise(async move {
        job.encode(ImageFormat::Png)
            .await
            .map(JsValue::from)
            .map_err(JsValue::from)
    });
    let encoding = JsFuture::from(png.clone());
    let write = write_png(&png);
    async move {
        encoding.await.map_err(|error| {
            error
                .as_string()
                .unwrap_or_else(|| t!("capture.png").into())
        })?;
        write?.await.map_err(|_| t!("web_export.copy_failed"))?;
        Ok(())
    }
}

fn write_png(png: &Promise) -> Result<JsFuture, String> {
    let clipboard = navigator().clipboard();
    if !has_method(&clipboard, "write") {
        return Err(t!("web_export.copy_unavailable").into());
    }
    let record = Object::new();
    Reflect::set(&record, &ImageFormat::Png.mime_type().into(), png)
        .map_err(|_| t!("web_export.copy_failed"))?;
    let item = ClipboardItem::new_with_record_from_str_to_blob_promise(&record)
        .map_err(|_| t!("web_export.copy_unavailable"))?;
    Ok(JsFuture::from(clipboard.write(&Array::of1(&item))))
}

fn share_data(name: &str, parts: &Array) -> Result<ShareData, JsValue> {
    let options = FilePropertyBag::new();
    options.set_type(ImageFormat::Png.mime_type());
    let file = File::new_with_blob_sequence_and_options(parts, name, &options)?;
    let data = ShareData::new();
    data.set_files(&Array::of1(&file));
    Ok(data)
}

fn can_share_png() -> bool {
    // Some platforms support sharing only text or links. Probe file support once.
    thread_local! {
        static AVAILABLE: bool = {
            let nav = navigator();
            has_method(&nav, "share") && has_method(&nav, "canShare")
                && share_data("preview.png", &Array::new()).is_ok_and(|data| nav.can_share_with_data(&data))
        };
    }
    AVAILABLE.with(|available| *available)
}

pub(crate) fn share_dialog(kit: &Kit, layers: &mut Vec<El>) {
    let actions = row()
        .gap(8.0)
        .child(
            Button::new(t!("view.loading.cancel"))
                .on_press(App::close_modal)
                .build(kit),
        )
        .child(
            Button::new(t!("web_export.share"))
                .variant(ButtonVariant::Contrast)
                .on_press(|s: &mut App| {
                    if let Some(Modal::Share(data)) = s.modal.take() {
                        s.open_share_sheet(&data);
                    }
                })
                .build(kit)
                .autofocus(),
        );
    Dialog::new("image-share", t!("web_export.ready"))
        .open(true)
        .fit()
        .close_button(false)
        .focus_return("image-export-trigger")
        .on_close(App::close_modal)
        .footer(actions)
        .build(kit, layers);
}
