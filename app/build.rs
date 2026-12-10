use std::path::Path;

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let icon = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets/app.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    let icon = icon.to_string_lossy().replace('\\', "/");
    winresource::WindowsResource::new()
        .set("FileDescription", "Litematica Preview")
        .set("ProductName", "Litematica Preview")
        .set_icon(&icon)
        .compile()
        .expect("embed the app icon");
}
