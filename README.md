<div align="center">
  <img src="assets/icon.png" alt="Litematica Preview icon" width="200"/>
  <h1>Litematica Preview</h1>
  <p><strong>Minecraft schematic viewer for Windows, macOS, and Linux</strong></p>

[![Rune](https://img.shields.io/badge/UI-Rune-5546eb?style=flat-square)](https://github.com/anomalyco/rune)
[![Nucleation](https://img.shields.io/badge/Powered%20by-Nucleation-ff8c00?style=flat-square)](https://github.com/Schem-at/Nucleation)

</div>

<!-- README-I18N:START -->

**English** | [中文](./README.zh.md)

<!-- README-I18N:END -->

Litematica Preview is a native desktop viewer for Windows, macOS, and Linux. It previews `.litematic`, `.schem`, `.schematic`, `.nbt`, `.snbt`, `.mcstructure`, `.mca`, and `.nusn` files locally in 3D.

<p align="center">
  <img src="assets/screenshots/world.webp" alt="A Minecraft world streamed around the camera, with forests, rivers and shadows" width="100%"/>
</p>
<p align="center">
  <img src="assets/screenshots/schematic.webp" alt="Four schematics open in tabs, showing the CMIS storage system by Civic Dude" width="49%"/>
  <img src="assets/screenshots/sun.webp" alt="The World Previews page, with a sun to drag above a floating island" width="49%"/>
</p>

## Highlights

- Open several schematics in one window with tabs. Open a folder or a single file to browse nearby schematics with cached thumbnails.
- Orbit, pan and zoom toward the pointer. In Preferences, compare orthographic and perspective views side by side. Choose a view for worlds under **World Previews** and for schematics under **Controls**.
- See the shape of the land by its shadows. Grab the sun above a floating island in Preferences → **World Previews** to change the time of day.
- Press V to fly, scroll to change speed and press Escape to return to orbit. Adjust key bindings, field of view and mouse sensitivity in Preferences.
- Copy the preview or save it as PNG or JPEG. Stack Minecraft Java resource packs in priority order, with bundled textures as the fallback.
- Preview large schematics progressively with configurable chunk sizes and worker counts.

## Install

Download the latest release from the [release page](https://github.com/Arcadi4/LitematicaPreview/releases).

### Windows x64

Choose the **installer** (`LitematicaPreview-<version>-x86_64-setup.exe`) to select an install directory and optionally register file types. Or extract the **portable ZIP** (`LitematicaPreview-<version>-x86_64-portable.zip`) and run `LitematicaPreview.exe`.

### macOS

Open the `.dmg` for Apple silicon (`aarch64`) or Intel (`x86_64`), then drag Litematica Preview to Applications. You can also install it with `brew install --cask Arcadi4/tap/litematica-preview`. For Finder Quick Look, see [LitematicaQL](https://github.com/Arcadi4/LitematicaQL).

### Linux x64

Install the **Debian package** (`LitematicaPreview-<version>-x86_64.deb`) with `sudo apt install ./LitematicaPreview-<version>-x86_64.deb`, or make the **AppImage** (`LitematicaPreview-<version>-x86_64.AppImage`) executable with `chmod +x` and run it.

Linux requires a compatible Vulkan driver. AppImage updates use the bundled [AppImageUpdate](https://github.com/AppImageCommunity/AppImageUpdate/issues). Debian packages do not update from the app. Stable packages enroll a signed apt source for upgrades:

```bash
sudo apt update
sudo apt install litematica-preview
```

### Update sources

Windows and macOS, including Homebrew installations, can check for updates in Preferences. Choose **Cloudflare** if you are in mainland China, or **GitHub** otherwise. Turn off in-app updates to hide the source setting.

## Acknowledgements

Great thanks to [@Nano112](https://github.com/Nano112)'s project [Nucleation](https://github.com/Schem-at/Nucleation) for powering the whole parsing and meshing pipeline.
