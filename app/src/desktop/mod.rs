pub(crate) mod app;
mod browse_thumbnail;
mod diorama;
pub(crate) mod download;
mod library;
mod library_ui;
mod loader;
#[cfg(test)]
mod material_counts;
mod memory;
mod packs_ui;
pub(crate) mod preferences_ui;
pub mod preview;
mod shader_packs;
pub(crate) mod shader_packs_ui;
pub mod source;
mod texture_packs;
mod texture_packs_ui;
mod thumbnails;
pub(crate) mod update;
mod view;
mod watch;
pub(crate) mod world;

use std::path::PathBuf;
use std::sync::OnceLock;

use crate::compositor::{self, ViewerCompositor};
use app::App;

static NON_UNICODE_PATHS: OnceLock<Vec<PathBuf>> = OnceLock::new();
const APP_ID: &str = "dev.litematica.preview";

fn path_argument(arg: &str) -> Option<PathBuf> {
    if arg.starts_with("file://") {
        url::Url::parse(arg).ok()?.to_file_path().ok()
    } else if arg.starts_with('-') {
        None
    } else {
        Some(PathBuf::from(arg))
    }
}

fn initial_paths() -> Vec<PathBuf> {
    rune::extra_args()
        .iter()
        .filter_map(|arg| path_argument(arg))
        .chain(NON_UNICODE_PATHS.get().into_iter().flatten().cloned())
        .map(|path| std::path::absolute(&path).unwrap_or(path))
        .collect()
}

#[cfg(not(target_os = "macos"))]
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

pub fn run() -> Result<(), String> {
    let mut argv = std::env::args_os().skip(1).peekable();
    if argv.peek().is_some_and(|arg| arg == "--licenses") {
        println!(
            "Fluent UI System Icons\n\n{}\n\nglslang\n\n{}\n\nNoto Sans SC\n\n{}",
            include_str!("../../icons/LICENSE").trim_end(),
            include_str!("../../../crates/shaderpack/licenses/glslang.txt").trim_end(),
            include_str!("../../fonts/OFL.txt").trim_end()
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
    rune::text::add_static_font(include_bytes!("../../fonts/NotoSansSC.ttf"));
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
        .gpu_limits(compositor::shader_limits)
        .compositor(ViewerCompositor::default());
    app.try_run()
}
