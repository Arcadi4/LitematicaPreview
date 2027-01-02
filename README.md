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

The [web viewer](https://litematica.arcadia.moe/) needs a browser with WebGPU. Try **Medieval Cottage** or drop files, a folder or an archive (ZIP, 7z, RAR or tar) onto the viewer. Your files stay on your device. You can rotate and zoom while Minecraft's textures download. Blocks use Nucleation's colors until the textures are ready.

You can drop compressed tar archives such as `.tar.gz`, `.tar.xz` and `.tar.bz2` directly. For a file such as `tower.litematic.gz`, remove the outer compression layer first and drop `tower.litematic`.

Use the arrows or the numbered dropdown to switch previews. A save with multiple `.mca` files under `region/` appears as one item per dimension. Turn off **Enable Save Previews** in **View options** to inspect individual regions. **Preferences** controls render distance, lighting, camera and appearance. **Home** closes the collection.

Choose **Textures → Recommended** or **Shaders → Recommended** on the home screen or in the viewer. Select **Download** to fetch a pack directly from Modrinth. The viewer checks the file against Modrinth’s SHA-512 hash and saves it in this browser. Next time, select **Use** beside an **Available** pack to apply it without downloading it again. Clearing site data removes saved packs. If browser storage is unavailable, downloads last only in the current tab. Local `.zip` files are never saved.

The browser downloads the shader compiler only when a preview needs a shader pack (up to 128 MiB) and compiles it locally. Shaders run in perspective view. A world uses its own dimension; for schematics you can choose the dimension and time of day. WebGPU limits can disable some options or prevent a pack from loading. Use the **Shaders** and **Textures** menus to compare against built-in lighting and textures without removing your packs.

Copy the image or save a PNG or JPEG from the top bar. On phones, open the save menu for these actions. If a shader pack exceeds the GPU budget, the viewer lowers the preview resolution and shows the new dimensions. Exports use that resolution. The controls stay sharp, and the preview returns to full resolution when it fits again.

On desktop, hover over a sidebar file for a second to see its folder, size and modification date. For Litematic files, the popup also shows the creator and build details saved in the file.

Select **Schematic information** beside the block count to see the dimensions (X × Y × Z), author, Minecraft version and other details saved in the file. When the selection includes empty space, the panel also shows the size of the occupied area.

Select the block count to see materials for the whole schematic, even when some layers are hidden. Search by name or block ID, then choose **Copy list** to paste the visible rows into a spreadsheet. The **Language** and **Theme** menus in the top bar follow your browser by default.

## Features

### Light it with a shader pack

See your build in the light of an Iris or OptiFine shader pack. The picture above uses Photon. In the Overworld, drag the time slider in the preview to change the lighting. Streamed worlds have their own slider even without a shader pack.

Download Photon, Complementary, BSL and other recommended packs from Modrinth, or import a ZIP. In the desktop app, select an installed pack to use it in perspective view.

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

- The app does not edit or convert builds.
- Worlds must be from Java Edition. From Bedrock Edition, `.mcstructure` files open.
- The recommended packs in the desktop app were tested on macOS, not yet on Windows or Linux. Other packs may look wrong.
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

The web build uses `curl` to download [glslang-wasm@1.2.2](https://www.npmjs.com/package/glslang-wasm/v/1.2.2), [zip.js@2.39.0](https://www.npmjs.com/package/@zip.js/zip.js/v/2.39.0) and [streamarchive@0.2.0](https://www.npmjs.com/package/streamarchive/v/0.2.0) from npm into `target/npm`. It verifies each archive against its pinned SHA-512 digest before extracting it with `tar`.

To build without contacting npm, set `LP_NPM_DIR` to a directory containing `glslang-wasm-1.2.2.tgz`, `zip.js-2.39.0.tgz` and `streamarchive-0.2.0.tgz`. Missing or invalid archives stop the build. To reuse the cache from a previous build:

```bash
LP_NPM_DIR="$PWD/target/npm" just package-web
```

When upgrading `glslang-wasm`, update the pinned version and SHA-512 digest together. Check the synchronous compiler adapter in [shader-worker.js](packaging/web/shader-worker.js) against the new package and update it if the interface changed.

To run the browser smoke test, build the site first, then use Node.js 24:

```bash
npm install --no-save --no-package-lock playwright@1.60.0 pngjs@7.0.0
npx playwright install --no-shell chromium
node packaging/web/smoke.mjs
node packaging/web/archive.test.mjs
```

### Deploy the web viewer

[Cloudflare Workers Builds](https://developers.cloudflare.com/workers/ci-cd/builds/configuration/) deploys the viewer and shader compiler as one static site on every push to `main` in `Arcadi4/LitematicaPreview`. Shaders compile in the browser. Desktop releases are independent. GitHub Actions needs no deployment credentials.

On other branches in the same repository, Cloudflare creates or updates an isolated preview only when a push changes web build inputs. These include the web viewer, shared Rust code, bundled assets and demos, dependencies, and web build tools. Desktop-only and documentation-only changes skip previews.

Enable branch previews for the `litematica-preview` Worker and run these commands from the repository root:

| Setting | Command |
| --- | --- |
| Build | `bash packaging/web/build.sh` |
| Production | `cd packaging/web && npx --yes cf@1.4.0 deploy ../../target/web` |
| Branch preview | `cd packaging/web && npx --yes cf@1.4.0 previews deploy ../../target/web` |

The [Worker configuration](packaging/web/cloudflare.config.ts) sets the custom domain to `litematica.arcadia.moe`. To check the static assets locally without publishing:

```bash
just package-web
(cd packaging/web && npx --yes cf@1.4.0 deploy ../../target/web --dry-run)
```

## Credits

- [Nucleation](https://github.com/Schem-at/Nucleation) by [@Nano112](https://github.com/Nano112) reads the files and builds the geometry. Thank you!
- [Rune](https://github.com/anomalyco/rune) draws the interface.
- Sample builds: see [fixtures/README.md](./fixtures/README.md).
- Builds in the pictures: [NetherGames](https://github.com/NetherGamesMC), [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/), edited and converted from Bedrock Edition. Terrain: [Tectonic](https://modrinth.com/datapack/tectonic) by Apollo.
- Shader packs: [Photon](https://modrinth.com/shader/photon-shader) by SixthSurge and [Complementary Reimagined](https://modrinth.com/shader/complementary-reimagined) by EminGT.

Not an official Minecraft product. Not approved by or associated with Mojang or Microsoft.
