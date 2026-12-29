use std::borrow::Cow;

use litematica_shaderpack::options::Options;

/// `kind` is `option`, `screen` or `profile`.
pub(crate) fn label<'a>(options: &'a Options, kind: &str, name: &'a str) -> Cow<'a, str> {
    translation(options, &format!("{kind}.{name}"))
        .filter(|text| !text.trim().is_empty())
        .unwrap_or(Cow::Borrowed(name))
}

pub(crate) fn translation<'a>(options: &'a Options, key: &str) -> Option<Cow<'a, str>> {
    let text = if crate::i18n::is_chinese() {
        options.label_in("zh_cn", key)
    } else {
        options.label(key)
    };
    text.map(plain)
}

/// Removes Minecraft formatting codes from pack text.
pub(crate) fn plain(text: &str) -> Cow<'_, str> {
    if !text.contains('§') {
        return Cow::Borrowed(text);
    }
    let mut plain = String::with_capacity(text.len());
    let mut characters = text.chars();
    while let Some(character) = characters.next() {
        if character == '§' {
            characters.next();
        } else {
            plain.push(character);
        }
    }
    Cow::Owned(plain)
}
