# Development and release tasks. Run `just --list`.
#
# Recipes run in the justfile's directory, which is the repository root.

set positional-arguments

app := "litematica-preview"

# A local core checkout overrides the crates.io dependency for development.
# The path is TOML-escaped, then shell-quoted as one argument. `--locked` is
# dropped while the override is active because the lock cannot describe it.
core_path := env("LP_CORE_PATH", "")
core_patch := if core_path == "" {
    ""
} else {
    "--config=patch.crates-io.litematica-preview-core.path=" + quote("\"" + replace(replace(core_path, "\\", "\\\\"), "\"", "\\\"") + "\"")
}
locked := if core_path == "" { "--locked" } else { "" }

default:
    @just --list
prepare:
    git config core.hooksPath .githooks

dev *args:
    cargo {{core_patch}} run -p {{app}} {{locked}} -- "$@"

dev-web *args:
    cargo xtask dev-web "$@"

open *paths:
    cargo {{core_patch}} run -p {{app}} {{locked}} -- --open "$@"

build:
    cargo {{core_patch}} build -p {{app}} {{locked}}

preview:
    cargo {{core_patch}} build --release -p {{app}} {{locked}} --bin LitematicaPreview

# Refresh the bundled Chinese font after translation changes (curl, jq, hb-subset).
chinese-font:
    #!/usr/bin/env bash
    set -eu
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    upstream=https://cdn.jsdelivr.net/gh/google/fonts@a85815a42757630ce188fdad368c2dfc444d4773/ofl/notosanssc
    curl -fsSL "$upstream/NotoSansSC%5Bwght%5D.ttf" -o "$tmp/source.ttf"
    curl -fsSL "$upstream/OFL.txt" -o "$tmp/OFL.txt"
    # 年月日 come from the date formatter, not from a catalog.
    jq -sj '("简体中文年月日", .[][]) | gsub("[^\\p{Han}\u3000-\u303f\uff01-\uff60\uffe0-\uffe6]"; "")' \
        crates/i18n/locales/*/zh-Hans.json > "$tmp/text"
    hb-subset "$tmp/source.ttf" --variations=wght=400 --text-file="$tmp/text" \
        --output-file="$tmp/NotoSansSC.ttf"
    mkdir -p app/fonts
    sed 's/[[:space:]]*$//' "$tmp/OFL.txt" > app/fonts/OFL.txt
    mv "$tmp/NotoSansSC.ttf" app/fonts/

fmt:
    cargo fmt --all

lint:
    cargo clippy {{core_patch}} --workspace --all-targets {{locked}} -- -D warnings

test:
    cargo {{core_patch}} test --workspace {{locked}}

check:
    cargo fmt --all -- --check
    cargo clippy {{core_patch}} --workspace --all-targets {{locked}} -- -D warnings
    cargo {{core_patch}} test --workspace {{locked}}

package-windows *args:
    cargo xtask package-windows "$@"

package-linux *args:
    cargo xtask package-linux "$@"

package-macos *args:
    cargo xtask package-macos "$@"

package-web *args:
    cargo xtask package-web "$@"

publish-homebrew *args:
    cargo xtask publish-homebrew "$@"

apt-publish *args:
    @case "${1:-}" in --deb|--help|-h|"") cargo xtask apt-publish "$@" ;; *) cargo xtask apt-publish --deb "$@" ;; esac

release-check *args:
    cargo xtask release-check "$@"

release-publish *args:
    cargo xtask release-publish "$@"

release-apt *args:
    cargo xtask release-apt "$@"

checksums *args:
    cargo xtask checksums "$@"

version *args:
    cargo xtask version "$@"
