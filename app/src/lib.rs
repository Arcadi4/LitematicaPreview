#[macro_use]
pub mod i18n;

#[cfg(not(target_arch = "wasm32"))]
pub mod browse_thumbnail;
pub mod formats;
#[cfg(not(target_arch = "wasm32"))]
pub mod loader;
pub mod preferences;
#[cfg(not(target_arch = "wasm32"))]
pub mod preview;
pub mod preview_image;
pub mod render;
pub mod resources;
#[cfg(not(target_arch = "wasm32"))]
pub mod shader_packs;
#[cfg(not(target_arch = "wasm32"))]
pub mod source;
#[cfg(not(target_arch = "wasm32"))]
pub mod texture_packs;
#[cfg(not(target_arch = "wasm32"))]
pub mod update;

#[cfg_attr(target_arch = "wasm32", path = "web/app.rs")]
mod app;
mod compositor;
#[cfg(not(target_arch = "wasm32"))]
mod diorama;
#[cfg(not(target_arch = "wasm32"))]
mod download;
mod icons;
mod layer_rail;
#[cfg(not(target_arch = "wasm32"))]
mod library;
#[cfg(not(target_arch = "wasm32"))]
mod library_ui;
#[cfg(not(target_arch = "wasm32"))]
mod material_assets;
#[cfg(not(target_arch = "wasm32"))]
mod material_counts;
#[cfg(not(target_arch = "wasm32"))]
mod materials;
#[cfg(not(target_arch = "wasm32"))]
mod materials_ui;
#[cfg(not(target_arch = "wasm32"))]
mod memory;
#[cfg(not(target_arch = "wasm32"))]
mod modrinth;
#[cfg(not(target_arch = "wasm32"))]
mod packs_ui;
#[cfg(not(target_arch = "wasm32"))]
mod preferences_ui;
mod section;
#[cfg(not(target_arch = "wasm32"))]
mod shader_packs_ui;
mod terrain;
#[cfg(not(target_arch = "wasm32"))]
mod texture_packs_ui;
#[cfg(not(target_arch = "wasm32"))]
mod thumbnails;
#[cfg_attr(target_arch = "wasm32", path = "web/view.rs")]
mod view;
mod viewer_ui;
pub(crate) mod viewport;
#[cfg(not(target_arch = "wasm32"))]
mod watch;
#[cfg(target_arch = "wasm32")]
mod web;
#[cfg(not(target_arch = "wasm32"))]
mod world;

#[cfg(target_arch = "wasm32")]
pub use web::run;

#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::OnceLock;

#[cfg(not(target_arch = "wasm32"))]
use app::App;
#[cfg(not(target_arch = "wasm32"))]
use compositor::ViewerCompositor;

#[cfg(not(target_arch = "wasm32"))]
static NON_UNICODE_PATHS: OnceLock<Vec<PathBuf>> = OnceLock::new();
#[cfg(not(target_arch = "wasm32"))]
const APP_ID: &str = "dev.litematica.preview";

#[cfg(not(target_arch = "wasm32"))]
fn path_argument(arg: &str) -> Option<PathBuf> {
    if arg.starts_with("file://") {
        url::Url::parse(arg).ok()?.to_file_path().ok()
    } else if arg.starts_with('-') {
        None
    } else {
        Some(PathBuf::from(arg))
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn initial_paths() -> Vec<PathBuf> {
    rune::extra_args()
        .iter()
        .filter_map(|arg| path_argument(arg))
        .chain(NON_UNICODE_PATHS.get().into_iter().flatten().cloned())
        .map(|path| std::path::absolute(&path).unwrap_or(path))
        .collect()
}

#[cfg(not(any(target_arch = "wasm32", target_os = "macos")))]
fn forward_documents(paths: impl Iterator<Item = std::ffi::OsString>) -> Result<(), String> {
    let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
    let urls = paths
        .map(|path| {
            if let Some(path) = path.to_str()
                && path.starts_with("file://")
            {
                return Ok(path.to_owned());
            }
            let absolute = cwd.join(path);
            url::Url::from_file_path(&absolute)
                .map(|url| url.to_string())
                .map_err(|()| format!("Could not open {}", absolute.display()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let program = std::env::var_os("APPIMAGE")
        .map(PathBuf::from)
        .map_or_else(std::env::current_exe, Ok)
        .map_err(|error| error.to_string())?;
    std::process::Command::new(program)
        .args(urls)
        .spawn()
        .map_err(|error| format!("Could not open Litematica Preview: {error}"))?;
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
pub fn run() -> Result<(), String> {
    let mut argv = std::env::args_os().skip(1).peekable();
    if argv.peek().is_some_and(|arg| arg == "--licenses") {
        println!(
            "Fluent UI System Icons\n\n{}\n\nglslang\n\n{}\n\nNoto Sans SC\n\n{}",
            include_str!("../icons/LICENSE").trim_end(),
            include_str!("../../shaderpack/licenses/glslang.txt").trim_end(),
            include_str!("../fonts/OFL.txt").trim_end()
        );
        return Ok(());
    }
    #[cfg(not(target_os = "macos"))]
    if argv.peek().is_some_and(|arg| arg == "--open") {
        argv.next();
        return forward_documents(argv);
    }
    let mut args = Vec::new();
    let mut non_unicode = Vec::new();
    for arg in argv {
        match arg.into_string() {
            Ok(arg) => args.push(arg),
            Err(path) => non_unicode.push(PathBuf::from(path)),
        }
    }
    let _ = NON_UNICODE_PATHS.set(non_unicode);
    rune::set_app_id(APP_ID);
    #[cfg(windows)]
    rune::set_app_icon_resource(1);
    #[cfg(not(target_os = "macos"))]
    if !cfg!(debug_assertions)
        && NON_UNICODE_PATHS.get().is_some_and(Vec::is_empty)
        && !args.iter().any(|arg| arg.starts_with('-'))
        && !rune::single_instance(APP_ID)
    {
        return Ok(());
    }
    rune::text::add_static_font(include_bytes!("../fonts/NotoSansSC.ttf"));
    let spec = rune::AppSpec {
        min_size: Some((680.0, 480.0)),
        setup: Some(App::setup),
        poll: Some(App::poll),
        on_key: Some(App::key),
        ..rune::AppSpec::new("Litematica Preview", (1120.0, 740.0), App::new, view::view)
    };
    let app = rune::App::new(spec)
        .args(args)
        .chrome(rune::Chrome {
            traffic_lights: Some((16.0, 17.0)),
            drag_regions: true,
            ..Default::default()
        })
        .modifier_keys()
        .srgb_blend(false)
        // Rune's fast exit runs quit hooks but can skip dropping the window state.
        .on_quit(|s, _| s.preference_writer.flush())
        .on_focus(|s, focused, _| {
            if focused {
                s.check_source();
                s.rescan_library();
            } else {
                s.stop_flying();
            }
        })
        .on_open_url(|s, url, _| {
            if url.starts_with("file://")
                && let Some(path) = path_argument(url)
            {
                s.queue_open(path);
            }
        })
        .on_open_files(|s, paths, _| {
            for path in paths {
                s.queue_open(path.clone());
            }
        })
        // Rune picks the display's GPU otherwise, which on many laptops is the slow one.
        .gpu_power_preference(rune::wgpu::PowerPreference::HighPerformance)
        .gpu_limits(|adapter, limits| {
            // OptiFine gives packs 24 texture units, and some store large voxel volumes.
            limits.max_sampled_textures_per_shader_stage =
                adapter.max_sampled_textures_per_shader_stage;
            limits.max_samplers_per_shader_stage = adapter.max_samplers_per_shader_stage;
            limits.max_storage_textures_per_shader_stage =
                adapter.max_storage_textures_per_shader_stage;
            limits.max_storage_buffers_per_shader_stage =
                adapter.max_storage_buffers_per_shader_stage;
            limits.max_storage_buffer_binding_size = adapter.max_storage_buffer_binding_size;
            limits.max_color_attachment_bytes_per_sample =
                adapter.max_color_attachment_bytes_per_sample;
        })
        .compositor(ViewerCompositor::default());
    app.try_run()
}
