<!-- Images use www.github.com so that GitHub serves them through its image proxy. Relative paths go to raw.githubusercontent.com, which fails on some networks. -->
<div align="center">
  <img src="https://www.github.com/Arcadi4/LitematicaPreview/raw/main/assets/icon.png" alt="Litematica Preview icon" width="128"/>
  <h1>Litematica Preview</h1>
  <p><strong>Open your Minecraft builds and worlds in 3D, without starting the game.</strong></p>

[![Release](https://img.shields.io/github/v/release/Arcadi4/LitematicaPreview?include_prereleases&style=flat-square&label=Release)](https://github.com/Arcadi4/LitematicaPreview/releases)
[![Rune](https://img.shields.io/badge/UI-Rune-5546eb?style=flat-square)](https://github.com/anomalyco/rune)
[![Nucleation](https://img.shields.io/badge/Powered%20by-Nucleation-ff8c00?style=flat-square)](https://github.com/Schem-at/Nucleation)

[Install](#install) · [Features](#features) · [Controls](#controls) · [Limits](#limits)

</div>

<!-- README-I18N:START -->

**English** | [中文](./README.zh.md)

<!-- README-I18N:END -->

<p align="center">
  <img src="https://www.github.com/Arcadi4/LitematicaPreview/raw/main/assets/readme/hero.webp" alt="A white palace with teal domes stands half outside the Litematica Preview window" width="100%"/>
</p>

Litematica Preview is a free desktop app for Windows, macOS and Linux. It shows schematics and Java Edition worlds in 3D, with Minecraft's textures included. Your files are read on your computer, and nothing is uploaded.

- **Schematics:** `.litematic` `.schem` `.schematic` `.nbt` `.snbt` `.mcstructure` `.nusn`
- **Worlds:** the `region` folder of a Java Edition world (`.mca`)

## Features

### Cut a build open

Drag the layer rail to hide the layers above or below a height. Cut surfaces stay solid, so you see floors and walls instead of hollow blocks. Reduce the range to one layer to follow a build step by step.

<p align="center">
  <img src="https://www.github.com/Arcadi4/LitematicaPreview/raw/main/assets/readme/layers.webp" alt="The same temple three times: whole, without its dome, and without its roof, as the handle of the layer rail moves down" width="100%"/>
</p>

### Browse your folders

Open a folder to list the schematics and worlds in it and in its subfolders. Schematics get a small picture. Find a build by name with <kbd>Ctrl</kbd>+<kbd>F</kbd>, and choose a folder that opens at launch. Builds open in tabs, and a tab keeps its camera and its layer range when you return to it.

<p align="center">
  <img src="https://www.github.com/Arcadi4/LitematicaPreview/raw/main/assets/readme/library.webp" alt="A folder tree in the sidebar and three builds in tabs" width="100%"/>
</p>

### Walk through a world

Worlds load around the camera, so you can look around before all of the land is there. Press <kbd>V</kbd> to fly. Drag the sun in **Preferences → World Previews** to change the time of day, and the shadows of hills and trees follow.

<p align="center">
  <img src="https://www.github.com/Arcadi4/LitematicaPreview/raw/main/assets/readme/world.webp" alt="A world with a snowy ridge, forests and a river, open in the app window" width="100%"/>
</p>
<p align="center">
  <img src="https://www.github.com/Arcadi4/LitematicaPreview/raw/main/assets/readme/sun.webp" alt="The World Previews page, with a sun to drag above a floating island" width="70%"/>
</p>

### And more

- **Large builds appear piece by piece.** You can turn the camera while the rest still loads.
- **Your textures.** Import Java resource packs and put them in order. A block that is missing in the first pack comes from the next one, and at last from the included textures. The **Recommended** menu under **Texture Packs** downloads picks from Modrinth, such as XK Redstone Display for redstone builds.
- **Shader packs.** Light the preview with an Iris or OptiFine shader pack. Download one from the **Recommended** menu under **Shader Packs** or import a ZIP, adjust the pack's own options and choose the time of day. Packs draw the perspective view.
- **Pictures.** Copy the view or save it as PNG with a transparent background, or as JPEG.
- **Views.** Orthographic or perspective, with buttons for the isometric, top and front view.
- **Your settings.** Light or dark theme, 17 key bindings, mouse direction, field of view and worker threads.

## Controls

| Do this                                   | With                                                                                                                                                        |
| ----------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Turn, move, zoom                          | left drag, right drag, scroll                                                                                                                               |
| Fit the build in the window               | <kbd>F</kbd> or <kbd>Home</kbd>                                                                                                                             |
| Move the upper cut by one layer, by eight | <kbd>Page Up</kbd> / <kbd>Page Down</kbd>, with <kbd>Shift</kbd>                                                                                            |
| Open files, open a folder                 | <kbd>Ctrl</kbd>+<kbd>O</kbd>, <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>O</kbd>, or drop them on the window                                                     |
| Find a build by name                      | <kbd>Ctrl</kbd>+<kbd>F</kbd>                                                                                                                                |
| Fly                                       | <kbd>V</kbd>, then <kbd>W</kbd> <kbd>A</kbd> <kbd>S</kbd> <kbd>D</kbd>, <kbd>Space</kbd> up, <kbd>Ctrl</kbd> down, scroll for speed, <kbd>Esc</kbd> to stop |

On macOS, use <kbd>⌘</kbd> instead of <kbd>Ctrl</kbd> for the open and find shortcuts. You can change the camera and flight keys in **Preferences → Controls**.

## Install

Download the latest version from the [release page](https://github.com/Arcadi4/LitematicaPreview/releases).

### Windows x64

Choose the **installer** (`LitematicaPreview-<version>-x86_64-setup.exe`) to select an install directory and optionally register file types. Or extract the **portable ZIP** (`LitematicaPreview-<version>-x86_64-portable.zip`) and run `LitematicaPreview.exe`.

### macOS

Open the `.dmg` for Apple silicon (`aarch64`) or Intel (`x86_64`), then drag Litematica Preview to Applications. Or install it with Homebrew:

```bash
brew install --cask Arcadi4/tap/litematica-preview
```

For Quick Look in Finder, see [LitematicaQL](https://github.com/Arcadi4/LitematicaQL).

### Linux x64

Install the **Debian package** with `sudo apt install ./LitematicaPreview-<version>-x86_64.deb`, or make the **AppImage** (`LitematicaPreview-<version>-x86_64.AppImage`) executable with `chmod +x` and run it. Both need a Vulkan driver.

### Updates

Windows and macOS check for updates in the app, also when you installed with Homebrew. Choose **Cloudflare** as the source if you are in mainland China, or **GitHub** otherwise. You can turn the check off in **Preferences → Updates**.

The AppImage updates with the included [AppImageUpdate](https://github.com/AppImageCommunity/AppImageUpdate). The stable Debian package adds a signed apt source:

```bash
sudo apt update
sudo apt install litematica-preview
```

## Limits

- The app shows builds. It does not edit or convert them, and it has no material list.
- Worlds must be from Java Edition. From Bedrock Edition, the app opens `.mcstructure` files.
- In a world, the layer rail only hides what is above a height.

## Build from source

You need [Rust](https://rustup.rs) and [just](https://github.com/casey/just).

```bash
just dev      # run the app
just preview  # optimized build
just check    # formatting, lints and tests
```

## Credits

- [Nucleation](https://github.com/Schem-at/Nucleation) by [@Nano112](https://github.com/Nano112) reads the files and builds the 3D geometry. Thank you!
- [Rune](https://github.com/anomalyco/rune) draws the interface.
- The authors of the included builds are listed in [fixtures/README.md](./fixtures/README.md).
- Builds in the pictures: "White", "2022 Lobby" and "Snapdragons" by [NetherGames](https://github.com/NetherGamesMC), [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/), edited and converted from Bedrock Edition. Terrain generated with [Tectonic](https://modrinth.com/datapack/tectonic) by Apollo.

Not an official Minecraft product. Not approved by or associated with Mojang or Microsoft.
