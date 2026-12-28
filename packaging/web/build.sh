#!/usr/bin/env bash
set -euo pipefail

if ! command -v rustup >/dev/null; then
  curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs |
    sh -s -- -y --profile minimal --no-modify-path
  export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
fi
rustup target add wasm32-unknown-unknown

# Use the upstream binary to keep cold builds within the Workers Builds timeout.
version=$(awk -F '"' '/^name = "wasm-bindgen"$/ { getline; print $2; exit }' Cargo.lock)
host=$(rustc -vV | awk '/^host:/ { print $2 }')
package="wasm-bindgen-${version:?}-${host/%-linux-gnu/-linux-musl}"
url="https://github.com/wasm-bindgen/wasm-bindgen/releases/download/$version/$package.tar.gz"
tools=$(mktemp -d)
trap 'rm -rf "$tools"' EXIT
(
  cd "$tools"
  curl -fsSLO "$url"
  checksum=$(curl -fsSL "$url.sha256sum" | awk '{print $1}')
  printf '%s  %s.tar.gz\n' "$checksum" "$package" | sha256sum -c -
  tar -xzf "$package.tar.gz" --strip-components=1 "$package/wasm-bindgen"
)
PATH="$tools:$PATH" cargo xtask package-web
