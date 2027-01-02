use rune::Icon as Glyph;

macro_rules! fluent_icons {
    ($($(#[$attr:meta])* $variant:ident => $asset:literal),+ $(,)?) => {
        pub(crate) enum Icon {
            $($(#[$attr])* $variant),+
        }

        impl Icon {
            pub(crate) fn glyph(self) -> &'static Glyph {
                match self {
                    $($(#[$attr])* Self::$variant => &Glyph {
                        name: concat!("fluent-", $asset),
                        view: 20.0,
                        body: include_str!(concat!("../icons/", $asset, ".svg")),
                    }),+
                }
            }
        }
    };
}

fluent_icons! {
    OpenFiles => "document_add",
    OpenFolder => "folder_open",
    Open => "open",
    Search => "search",
    More => "more_horizontal",
    Dismiss => "dismiss",
    Settings => "settings",
    FullScreen => "full_screen_maximize",
    Copy => "copy",
    #[cfg(not(target_arch = "wasm32"))]
    Refresh => "arrow_sync",
    Home => "home",
    Info => "info",
    #[cfg(not(target_arch = "wasm32"))]
    Checkmark => "checkmark",
    ArrowDownload => "arrow_download",
    BoxMultiple => "box_multiple",
    Globe => "globe",
    Eye => "eye",
    ZoomIn => "zoom_in",
    ZoomOut => "zoom_out",
    Grid => "grid",
    Person => "person",
    Save => "save",
    Back => "arrow_left",
    #[cfg(target_arch = "wasm32")]
    Forward => "arrow_right",
    Delete => "delete",
    Cube => "cube",
    #[cfg(not(target_arch = "wasm32"))]
    Keyboard => "keyboard",
    Color => "color",
    #[cfg(not(target_arch = "wasm32"))]
    ReorderDots => "re_order_dots_vertical",
}
