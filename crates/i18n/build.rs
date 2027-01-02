use std::path::Path;

fn main() {
    let out = std::env::var_os("OUT_DIR").unwrap();
    // Both the browser UI and its mesh worker need translations before their first frame.
    let options = rune_i18n::codegen::Options::new().with_later(false);
    rune_i18n::codegen::generate_with(Path::new("locales"), Path::new(&out), options)
        .expect("embed the interface translations");
}
