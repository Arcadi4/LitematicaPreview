<!-- Images use www.github.com so that GitHub serves them through its image proxy. Relative paths go to raw.githubusercontent.com, which fails on some networks. -->
<div align="center">
  <img src="https://www.github.com/Arcadi4/LitematicaPreview/raw/main/assets/icon.png" alt="Litematica Preview icon" width="96"/>
  <h1>Litematica Preview</h1>
  <p><strong>Open your Minecraft builds and worlds in 3D, without starting the game.</strong></p>

[![Release](https://img.shields.io/github/v/release/Arcadi4/LitematicaPreview?style=flat-square&label=Release)](https://github.com/Arcadi4/LitematicaPreview/releases)

**[Download for Windows, macOS and Linux](https://github.com/Arcadi4/LitematicaPreview/releases)** · **[Open in your browser](https://litematica.arcadia.moe/)**

[Features](#features) · [Install](#install) · [Controls](#controls) · [Limits](#limits)

</div>

<!-- README-I18N:START -->

**English** | [中文](./README.zh.md)

<!-- README-I18N:END -->

> [!WARNING]
> **Using v0.7.x or earlier on Windows?** The old updater cannot install v1.0.0. [Download the latest release](https://github.com/Arcadi4/LitematicaPreview/releases/latest) manually to make a fresh install. You will lose your preferences and configured texture packs.

<p align="center">
  <img src="https://www.github.com/Arcadi4/LitematicaPreview/raw/main/assets/readme/shaders.webp" alt="A palace with golden towers and green domes in the app window, lit by a low sun under the Photon shader pack" width="100%"/>
</p>

A free desktop app that works offline, with Minecraft's textures included. It opens `.litematic`, `.schem`, `.schematic`, `.nbt`, `.snbt`, `.mcstructure` and `.nusn` files, and Java Edition worlds (`.mca`).

The [web viewer](https://litematica.arcadia.moe/) runs the same Rust app, Rune interface and renderer in a browser with WebGPU. Try **Medieval Cottage** or open a schematic. The file stays on your device. You can turn and zoom the build while `pack.zip` downloads. A notification shows progress. Nucleation's block colors appear first, then the textures replace them automatically. For world previews and shader packs, use the desktop app.

## Features

### Light it with a shader pack

See your build in the light of an Iris or OptiFine shader pack. The picture above uses Photon. In the Overworld, drag the time slider in the preview to change the lighting. Streamed worlds have their own slider even without a shader pack.

Download Photon, Complementary, BSL and other recommended packs from Modrinth inside the app, or import a ZIP. Select a pack to use it in perspective view.

Use the dimension menu in the preview to see the same schematic in the Overworld, the Nether or The End. Each tab remembers its own dimension.

### Cut builds and worlds open

Drag the layer rail down to look into rooms and caves. In a world, cut ground is flat, dark and outlined, so you can tell it from a cave floor at any distance. Hide water and lava to see what is below them. In a schematic, you can show a single layer and build along.

<p align="center">
  <img src="https://www.github.com/Arcadi4/LitematicaPreview/raw/main/assets/readme/world-cut.webp" alt="A world cut open: a large cave with hanging vines below the flat cut, a wooded hill behind it, and the layer rail at the side" width="100%"/>
</p>

### Walk through a world

Land loads around the camera. Press <kbd>V</kbd> to fly. Move the sun, and the shadows of hills and trees move with it. Add a sky, or let the land float above the clouds.

Choose **Explore a world** on the start page to visit the Overworld, the Nether and The End without opening a save.

<p align="center">
  <img src="https://www.github.com/Arcadi4/LitematicaPreview/raw/main/assets/readme/world.webp" alt="A snowy ridge, forests and a river in the app window, with clouds below the land and an orange evening sky" width="100%"/>
</p>

### Browse your folders

Open a folder to see every schematic and world below it, with thumbnails for schematics. Press <kbd>Ctrl</kbd>+<kbd>F</kbd> (<kbd>⌘</kbd>+<kbd>F</kbd> on macOS) to find one by name. Tabs remember their camera and layers.

<p align="center">
  <img src="https://www.github.com/Arcadi4/LitematicaPreview/raw/main/assets/readme/library.webp" alt="A folder tree with thumbnails, and three builds open in tabs" width="100%"/>
</p>

### And more

- Turn the camera while a large build still loads, piece by piece.
- Download recommended texture packs or import your own, and drag them into order.
- Copy the view as a picture, or save it as PNG or JPEG.
- Choose a camera angle without changing projection. Use **Camera** to switch between perspective and orthographic.
- Choose packs from the menus beside **Textures** and **Shaders**. Click either label to compare with the built-in textures or lighting without losing your selection.

## Install

Download the file for your system from the [release page](https://github.com/Arcadi4/LitematicaPreview/releases). The start page of the app has sample builds and a small world to try.

<details>
<summary><strong>Windows x64</strong></summary>

- **Installer:** run `LitematicaPreview-<version>-x86_64-setup.exe`.
- **Portable:** extract `LitematicaPreview-<version>-x86_64-portable.zip` and run `LitematicaPreview.exe`.

</details>

<details>
<summary><strong>macOS</strong></summary>

Open the `.dmg` for Apple silicon (`aarch64`) or Intel (`x86_64`) and drag the app to Applications. Or install with Homebrew:

```bash
brew install --cask Arcadi4/tap/litematica-preview
```

For Quick Look in Finder, see [LitematicaQL](https://github.com/Arcadi4/LitematicaQL).

</details>

<details>
<summary><strong>Linux x64</strong></summary>

Both need a Vulkan driver.

- **Debian package:** `sudo apt install ./LitematicaPreview-<version>-x86_64.deb`. Stable versions then update through apt.
- **AppImage:** run `chmod +x LitematicaPreview-<version>-x86_64.AppImage`, then open it. It updates with [AppImageUpdate](https://github.com/AppImageCommunity/AppImageUpdate).

</details>

## Controls

| To               | Use                                                                                                                                       |
| ---------------- | ----------------------------------------------------------------------------------------------------------------------------------------- |
| Open             | Drop files or a folder on the window                                                                                                      |
| Turn, move, zoom | Left drag, right drag, scroll                                                                                                             |
| Orbit, pan       | Arrow keys, <kbd>Shift</kbd> + arrow keys                                                                                                |
| Browse files     | <kbd>Alt</kbd>+<kbd>←</kbd> / <kbd>Alt</kbd>+<kbd>→</kbd> in the preview                                                                |
| Cycle tabs       | <kbd>Ctrl</kbd>+<kbd>Tab</kbd>, with <kbd>Shift</kbd> to go back                                                                          |
| Select a tab     | <kbd>Ctrl</kbd>+<kbd>1</kbd> through <kbd>8</kbd>, <kbd>Ctrl</kbd>+<kbd>9</kbd> for the last tab                                          |
| Close a tab      | <kbd>Ctrl</kbd>+<kbd>W</kbd>                                                                                                              |
| Reset the view   | <kbd>F</kbd>                                                                                                                              |
| Fly              | <kbd>V</kbd>, then <kbd>W</kbd> <kbd>A</kbd> <kbd>S</kbd> <kbd>D</kbd> to move, <kbd>Esc</kbd> to stop                                   |
| Rise, descend    | <kbd>Space</kbd> to rise, <kbd>Shift</kbd> to descend                                                                                     |

On macOS, use <kbd>⌥</kbd> for <kbd>Alt</kbd> and <kbd>⌘</kbd> for <kbd>Ctrl</kbd> when selecting or closing a tab. Use <kbd>Ctrl</kbd>+<kbd>Tab</kbd> to cycle tabs on all platforms. You can change camera, browsing and flight keys in **Preferences → Controls**.

## Limits

- The app does not edit or convert builds, and it has no material list.
- Worlds must be from Java Edition. From Bedrock Edition, `.mcstructure` files open.
- The recommended shader packs were tested on macOS, not yet on Windows or Linux. Other packs may look wrong.
- Under a shader pack, fog can hide distant blocks, and there is no weather. Colored block light needs Photon on macOS.

## Build from source

You need [Rust](https://rustup.rs), [just](https://github.com/casey/just) and a C++ compiler.

```bash
just dev      # run the app
just preview  # optimized build
just check    # formatting, lints and tests
```

### Web viewer

Add the WebAssembly target and install the `wasm-bindgen` CLI version that matches `Cargo.lock`. The local server uses Python 3.

```bash
rustup target add wasm32-unknown-unknown
version=$(awk -F '"' '/^name = "wasm-bindgen"$/ { getline; print $2; exit }' Cargo.lock)
cargo install wasm-bindgen-cli --locked --version "=$version"
just dev-web
```

Open <http://127.0.0.1:8080/>. WebGPU needs a secure context, so use localhost or HTTPS, not a `file:` URL. `just package-web` builds the static site in `target/web` without starting the server.

To run the same browser check as CI, build the site first, then use Node.js 24:

```bash
npm install --no-save --no-package-lock playwright@1.60.0 pngjs@7.0.0
npx playwright install --no-shell chromium
node packaging/web/smoke.mjs
```

### Deploy the web viewer

Use [Cloudflare Workers Static Assets](https://developers.cloudflare.com/cf/projects/#deploy-a-static-assets-directory). The [Worker configuration](packaging/web/cloudflare.config.ts) connects `litematica-preview` to `litematica.arcadia.moe`. Set `CLOUDFLARE_ACCOUNT_ID` to the account that owns the `arcadia.moe` zone and `CLOUDFLARE_API_TOKEN` to a dedicated deployment token. Do not use the desktop download mirror's credentials.

Creating the Worker requires Workers **Admin** at product scope. To attach the domain, grant **Workers Routes Write** for `arcadia.moe`. Once configured, use **Editor** scoped to this Worker for releases that do not change the domain. See [Workers permissions](https://developers.cloudflare.com/workers/authorization/workers/#routes-and-custom-domains).

Set `RELEASE_TAG` to the version you built, for example `v1.2.0`. The dry run checks the package locally. The last command publishes it.

```bash
npm install --global cf@1.4.0
just package-web
(cd packaging/web && cf deploy ../../target/web --dry-run)
cargo xtask deploy-web --tag "${RELEASE_TAG:?Set RELEASE_TAG first}"
```

For automated releases, set the GitHub Actions variable `CLOUDFLARE_WEB_ACCOUNT_ID` and secret `CLOUDFLARE_WEB_API_TOKEN`. The release workflow deploys the tested assets only for the latest stable tag after publication. Without both settings it skips deployment. Pull requests never deploy.

## Credits

- [Nucleation](https://github.com/Schem-at/Nucleation) by [@Nano112](https://github.com/Nano112) reads the files and builds the geometry. Thank you!
- [Rune](https://github.com/anomalyco/rune) draws the interface.
- Sample builds: see [fixtures/README.md](./fixtures/README.md).
- Builds in the pictures: [NetherGames](https://github.com/NetherGamesMC), [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/), edited and converted from Bedrock Edition. Terrain: [Tectonic](https://modrinth.com/datapack/tectonic) by Apollo.
- Shader packs: [Photon](https://modrinth.com/shader/photon-shader) by SixthSurge and [Complementary Reimagined](https://modrinth.com/shader/complementary-reimagined) by EminGT.

Not an official Minecraft product. Not approved by or associated with Mojang or Microsoft.
