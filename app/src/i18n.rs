use rune_i18n::{DateSkeleton, I18n, Key, TimeZone};
use serde::{Deserialize, Serialize};

#[allow(dead_code, reason = "Rune also generates a table of plural keys")]
mod catalog {
    include!(concat!(env!("OUT_DIR"), "/i18n.rs"));
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Language {
    #[default]
    #[serde(rename = "system")]
    System,
    #[serde(rename = "en")]
    English,
    #[serde(rename = "zh-Hans")]
    SimplifiedChinese,
}

#[cfg(not(test))]
fn with_translator<T>(f: impl FnOnce(&I18n) -> T) -> T {
    static TRANSLATOR: I18n = I18n::new(&catalog::CATALOG);
    f(&TRANSLATOR)
}

// Parallel headless apps must not change one another's interface language.
#[cfg(test)]
fn with_translator<T>(f: impl FnOnce(&I18n) -> T) -> T {
    thread_local! {
        static TRANSLATOR: I18n = const { I18n::new(&catalog::CATALOG) };
    }
    TRANSLATOR.with(f)
}

impl Language {
    fn resolve(self, translator: &I18n, system_languages: impl FnOnce() -> Vec<String>) -> usize {
        match self {
            Self::System => translator.negotiate(system_languages().iter().map(String::as_str)),
            Self::English => 0,
            Self::SimplifiedChinese => translator
                .find_locale("zh-Hans")
                .expect("Simplified Chinese is bundled with the app"),
        }
    }

    pub fn apply(self) {
        with_translator(|translator| {
            #[cfg(not(test))]
            let locale = self.resolve(translator, rune_i18n::system_languages);
            #[cfg(test)]
            let locale = self.resolve(translator, Vec::new);
            translator.set_locale(locale);
            #[cfg(not(test))]
            {
                let tag = translator.locales()[locale].tag();
                rune::text::set_language(Some(tag));
                rune::labels::set_locale(tag);
                let close = translator.text(key("view.close"));
                rune::set_labels(move |label| match label {
                    rune::Label::Close => Some(close.to_owned()),
                    _ => None,
                });
            }
        });
    }
}

pub fn is_chinese() -> bool {
    with_translator(|translator| translator.info().id() == "zh-Hans")
}

pub(crate) const fn key(name: &str) -> Key {
    Key::named(catalog::KEYS, name)
}

pub(crate) fn text(key: Key) -> &'static str {
    with_translator(|translator| translator.text(key))
}

/// Local date and time in the app language. `None` for a missing or corrupt file timestamp.
pub(crate) fn date_time(epoch_ms: i64) -> Option<String> {
    const YEAR_10000: i64 = 253_402_300_800_000;
    (1..YEAR_10000).contains(&epoch_ms).then(|| {
        with_translator(|translator| {
            translator.date_time(epoch_ms, DateSkeleton::YMMMdJm, TimeZone::Local)
        })
    })
}

macro_rules! t {
    ($key:literal $(,)?) => {
        $crate::i18n::text(const { $crate::i18n::key($key) })
    };
    ($key:literal, $($name:ident = $value:expr),+ $(,)?) => {
        ::rune_i18n::render(t!($key), &[$((stringify!($name), &$value)),+])
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_prefers_the_first_supported_language_and_script() {
        let translator = I18n::new(&catalog::CATALOG);
        let resolve = |languages: &[&str]| {
            let locale = Language::System.resolve(&translator, || {
                languages.iter().map(|s| (*s).to_owned()).collect()
            });
            translator.locales()[locale].id()
        };
        assert_eq!(resolve(&["en-US", "zh-CN"]), "en");
        assert_eq!(resolve(&["zh-CN", "en"]), "zh-Hans");
        assert_eq!(resolve(&["fr", "zh-SG"]), "zh-Hans");
        assert_eq!(resolve(&["zh-Hans"]), "zh-Hans");
        assert_eq!(resolve(&["zh-Hant"]), "en");
        assert_eq!(resolve(&["zh-TW"]), "en");
        assert_eq!(resolve(&["ja-JP"]), "en");
        assert_eq!(resolve(&[]), "en");
    }

    #[test]
    fn switching_languages_preserves_the_path_and_reorders_the_message() {
        let path = std::path::Path::new("城堡 {{path}}.litematic");
        let message = || t!("app.source.not_found", path = path.display());
        Language::SimplifiedChinese.apply();
        assert!(is_chinese());
        assert_eq!(message(), "找不到 城堡 {{path}}.litematic。");
        Language::English.apply();
        assert!(!is_chinese());
        assert_eq!(message(), "城堡 {{path}}.litematic was not found.");
    }
}
