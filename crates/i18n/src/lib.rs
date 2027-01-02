use rune_i18n::{I18n, Key};

#[allow(dead_code, reason = "Rune also generates a table of plural keys")]
mod catalog {
    include!(concat!(env!("OUT_DIR"), "/i18n.rs"));
}

#[cfg(not(feature = "isolated-locales"))]
pub fn with_translator<T>(f: impl FnOnce(&I18n) -> T) -> T {
    static TRANSLATOR: I18n = I18n::new(&catalog::CATALOG);
    f(&TRANSLATOR)
}

// Parallel headless apps must not change one another's interface language.
#[cfg(feature = "isolated-locales")]
pub fn with_translator<T>(f: impl FnOnce(&I18n) -> T) -> T {
    thread_local! {
        static TRANSLATOR: I18n = const { I18n::new(&catalog::CATALOG) };
    }
    TRANSLATOR.with(f)
}

pub const fn key(name: &str) -> Key {
    Key::named(catalog::KEYS, name)
}

pub fn text(key: Key) -> &'static str {
    with_translator(|translator| translator.text(key))
}

#[macro_export]
macro_rules! t {
    ($key:literal $(,)?) => {
        $crate::text(const { $crate::key($key) })
    };
    ($key:literal, $($name:ident = $value:expr),+ $(,)?) => {
        $crate::render($crate::t!($key), &[$((stringify!($name), &$value)),+])
    };
}

#[doc(hidden)]
pub use rune_i18n::render;
