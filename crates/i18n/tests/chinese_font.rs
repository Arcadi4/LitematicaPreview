use rune_font::{FontRef, GlyphId};

#[test]
fn bundled_font_covers_simplified_chinese_without_system_fonts() {
    let cmap = FontRef::from_data(include_bytes!("../../../app/fonts/NotoSansSC.ttf"))
        .and_then(|font| font.cmap())
        .expect("cannot read the bundled Chinese font; run `just chinese-font`");
    let translations = include_str!(concat!(env!("OUT_DIR"), "/i18n/zh-Hans.txt"));
    for ch in translations.chars().chain("简体中文".chars()) {
        // Han ideographs, CJK punctuation and fullwidth forms. Latin text uses the UI font.
        if matches!(ch as u32,
            0x3000..=0x303f | 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xf900..=0xfaff
            | 0xff01..=0xff60 | 0xffe0..=0xffe6 | 0x20000..=0x2fa1f | 0x30000..=0x3347f
        ) {
            assert!(
                cmap.map(ch).is_some_and(|glyph| glyph != GlyphId::NOTDEF),
                "bundled Chinese font lacks {ch} (U+{:04X}); run `just chinese-font`",
                ch as u32
            );
        }
    }
}
