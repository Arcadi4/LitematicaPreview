# Unreleased

## Features

- Use Litematica Preview in Simplified Chinese. The app follows your system language by default. Choose English or 简体中文 in Preferences → Appearance to switch without restarting.
- Light previews with Iris and OptiFine shader packs, tested with MakeUp Ultra Fast, Complementary Reimagined and Photon. Import a pack's ZIP on the new Shader Packs page, change its options and choose the time of day. Copied and saved images use the pack too. Packs need the perspective view, and some fade large builds into fog as they do in the game. Colored block light from packs works only on macOS.
- Switch a schematic between the Overworld, the Nether and The End without moving the camera or changing the visible layers.
- Download recommended texture and shader packs from Modrinth with the new Recommended menu on the Texture Packs and Shader Packs pages. It includes XK Redstone Display, which shows signal strength and the way machine blocks face. Each pack shows its icon, author and license and links to its page. The app connects to Modrinth only when you open the menu or download a pack.
- Open a folder to browse every schematic and world below it as a tree. Find one by name with Ctrl+F (⌘F on macOS), and choose a folder to open at launch in Preferences → Library ([#77](https://github.com/Arcadi4/LitematicaPreview/issues/77)).
- Hide everything above a height in a streamed world to look into caves and buildings. Drag or scroll the layer rail, which marks the highest loaded layer and sticks to it as you drag past. Cut ground turns into flat, dark areas with one colour per material and a white outline, at any zoom and in copied and saved images. Turn that off with Highlight Cut in the View options.
- Hide water or lava in worlds and schematics with the new View options button.
- Explore the Nether and The End alongside the Woodlands Overworld in the built-in world demo.

## Improvements

- The app now chooses the chunk size, worker count and world memory budget automatically. Saved manual performance settings no longer apply.
- Set the render distance for streamed worlds up to 128 chunks. Use the arrow keys to adjust it one chunk at a time.
- Choose an angle or switch projection from the Camera menu. Changing the angle or fitting the view no longer switches off shader packs.
- Choose texture packs and shaders without leaving the preview. Toggle them off to compare with the built-in look without losing your selections. Turning shaders back on restores perspective if needed.
- Compare save and region previews at the top of Preferences → World Previews. By default, each dimension opens in one tab. Turn off **Enable Save Previews** in the preview’s View options menu to list and open individual `.mca` files like schematics.
- Drag texture packs to change their order, and see the Minecraft textures they fall back to at the end of the list.
- Import several texture or shader packs at once, or drop their ZIPs on the page. Downloading or importing a shader pack leaves the current lighting unchanged until you select it. Before removing a pack, you can copy its ZIP path to back it up.
- Switch between numbered tabs with Ctrl+1 through Ctrl+8 (⌘ on macOS). Use Ctrl+9 for the last tab, or Ctrl+Tab and Ctrl+Shift+Tab to cycle.
- A checkmark on the Copy button confirms that the preview image reached the clipboard.
- Use the arrow keys to orbit the preview even when a folder is open. Use Alt+Left and Alt+Right (⌥ on macOS) to browse files.
- See how many items a closed folder holds in a pill beside its name. The pill next to the sidebar title counts everything listed, or the matches while you filter.
- See a thumbnail beside every schematic on screen as you scroll, filter or open folders. Very large builds and world files keep an icon, so they never hold up the rest.
- Keep the preview corners rounded even when sky or terrain fills the entire view.
- See schematics appear, change and disappear in the sidebar while other apps work in the opened folder, and get the offer to reload an open schematic as soon as it is saved.
- Hold Shift while dragging the layer rail to move it slowly, or click a number beside it to type a layer.
- Adjust the time of day in the preview for streamed Overworld terrain and for Overworld schematics lit by a shader pack.
- Drag a schematic from the sidebar into a folder or another app to copy it there.
- Previews use the faster graphics card on computers with two.
- When one part of the window fails to draw, it shows an error with a Try Again button and the rest keeps working, where the app used to close.
- Fly up with Space and down with Ctrl or Shift, even while moving forward or sideways.
- Zoom smoothly with each notch of a mouse wheel, where the view used to jump. Flying, zooming and turning to an angle now run at your display's full refresh rate.
- Panels, notices, lists and status labels move in and out more smoothly on desktop and on the web. Loading messages appear only when the work takes more than a moment. With Reduce Motion on, they only fade.
- Rest the pointer on a file in the sidebar for half a second to see its details, then move down the list to compare files without waiting again.

# v1.0.0-rc.4

## Features

- Stream Java Edition worlds from a `region/` folder ([#76](https://github.com/Arcadi4/LitematicaPreview/issues/76)).
- Choose chunk transitions and toggle distance fog.
- Open a built-in Woodlands world and new schematic demos.

## Improvements

- Keep tab previews cached, load in the background and offer to reload changed files.
- Navigate with orthographic or perspective views, zoom toward the pointer and jump to isometric, top or front.
- Scroll to adjust flight speed in spectator mode.
- Scroll the mouse wheel the Windows way by default.
- Shade each block face differently, replacing the Lighting preferences.
- Cast shadows in streamed worlds, with an adjustable time of day.

## Fixes

- Load the built-in demos even when the cache folder cannot be written.

# v1.0.0-rc.3

## Features

- Invert the mouse camera axes and zoom direction, and pan the camera by right-dragging ([#78](https://github.com/Arcadi4/LitematicaPreview/issues/78)).

## Fixes

- Show the app icon for the Start menu, taskbar, pinning, Apps & Features, and file associations on Windows ([#75](https://github.com/Arcadi4/LitematicaPreview/issues/75)).
- Share mesh bindings so large schematics stay within the Direct3D 12 descriptor heap instead of exhausting it and reloading the tab ([#80](https://github.com/Arcadi4/LitematicaPreview/issues/80)).

# v1.0.0-rc.2

## Features

- Limit the preview to a range of block layers from a vertical section rail, with solid cut surfaces and clickable neighbour layers for one-layer cuts ([#73](https://github.com/Arcadi4/LitematicaPreview/issues/73)).

## Improvements

- Redraw only the damaged regions of the window when the preview scene and sky inputs are unchanged.

## Fixes

- Release the window's GPU resources on device loss so Rune can create a replacement device.

# v1.0.0-rc.1

## Features

- Replace the desktop interface with the native Rune UI and add macOS support.
- Open several schematics in one window with tabs ([#63](https://github.com/Arcadi4/LitematicaPreview/issues/63)). Browse supported files in the same directory with cached vanilla-texture thumbnails ([#13](https://github.com/Arcadi4/LitematicaPreview/issues/13)).
- Configure preview and spectator key bindings, spectator mouse sensitivity, and field of view in Preferences ([#53](https://github.com/Arcadi4/LitematicaPreview/issues/53), [#54](https://github.com/Arcadi4/LitematicaPreview/issues/54)).
- Choose the interface theme beneath a Minecraft sun or moon. The view turns slightly toward the pointer, shifting highlights and shadows across the controls. Reduced Motion keeps the scene still.
- Adjust ambient light, sunlight, and sun direction in a live Lighting preferences section. Settings persist and apply to previews and exports.
- Choose the install directory in Windows Setup ([#60](https://github.com/Arcadi4/LitematicaPreview/issues/60)).
- Select GitHub or Cloudflare for in-app updates on Windows and macOS. AppImage uses AppImageUpdate, and apt manages Debian package upgrades.
- Render the preview with a transparent background. PNG and clipboard exports keep transparency; JPEG exports flatten over the dark backdrop.
- Strip symbols from release binaries to reduce download size.

## Fixes

- Record key bindings from the active keyboard layout, so non-QWERTY layouts no longer store a QWERTY key.

# v0.7.0

## Features

- Add Velopack updates for signed Windows installers and portable packages, and an optional signed apt repository for Debian packages.

# v0.6.2

## Fixes

- Ignore viewport inputs when there are no available rendering devices.

# v0.6.1

## Fixes

- Lazy load previewer to prevent start up failure on GPU-less machines.
- Rename release files.
- Lower compatibility requirement to Ubuntu 22.04.

# v0.6.0

## Features

- Copy or export the current preview to the clipboard or as PNG or JPEG from the toolbar ([#41](https://github.com/Arcadi4/LitematicaPreview/issues/41)).
- Add spectator flight with WASD movement, vertical controls, and mouse look while retaining orbit mode ([#30](https://github.com/Arcadi4/LitematicaPreview/issues/30)).

# v0.5.2

## Fixes

- Blend every translucent surface once. Back faces are now culled for all transparent parts, not only greedy ones, so water and ice stop washing out behind stained glass and enclosed water stays visible at grazing angles ([#40](https://github.com/Arcadi4/LitematicaPreview/issues/40)).

# v0.5.1

## Fixes

- Fix water inside stained glass washing out at some viewing angles. Stained-glass geometry now culls its far wall instead of blending it through the near wall ([#40](https://github.com/Arcadi4/LitematicaPreview/issues/40)).
- Grow texture atlases up to the graphics device limit, capped at 8,192 pixels per side, for schematics with many textures ([#42](https://github.com/Arcadi4/LitematicaPreview/issues/42)).

# v0.5.0

## Features

- Add Linux x64 Debian/AppImage packaging and a Vulkan offscreen viewport composited beneath WebKitGTK by GTK, with bounded asynchronous frame readback and parented modal file pickers ([#28](https://github.com/Arcadi4/LitematicaPreview/issues/28)). Windows retains its Direct3D 12 surface; macOS support is unchanged.

## ToDos

- Add recent-files history.
- Add lighting shader.
- Multi-file preview ([#13](https://github.com/Arcadi4/LitematicaPreview/issues/13))

# v0.4.0

## Features

- Copy the current preview to the clipboard or save it as PNG or JPEG from the toolbar ([#31](https://github.com/Arcadi4/LitematicaPreview/issues/31)).
- Render previews with a native wgpu (Direct3D 12) pipeline that draws directly into the window surface beneath the Fluent interface. Pointer and keyboard gestures are forwarded to the renderer, and load progress arrives as events instead of streamed geometry ([#17](https://github.com/Arcadi4/LitematicaPreview/issues/17)).
- Import Minecraft Java resource packs, keep them in the app data folder, and arrange the enabled packs by priority. Missing textures, models, and block states fall back through lower packs to bundled vanilla, and the previous single-pack selection is migrated.
- Preview Minecraft Anvil region files (`.mca`).

## Improvements

- Feed the native renderer from bounded in-process mesh sessions. Prepared batches reach the GPU without converting attributes or rebasing indices, upload admission is bounded by batch count and a 64 MiB staging budget, and upload credits track the actual worker count.
- Discard transient render attachment contents and release the depth and MSAA attachments when no visible geometry needs them.
- Share material uniforms within geometry batches, reducing per-part buffer allocations.
- Reduce default preview chunk memory peaks and parallelize palette analysis.
- Add a host pressure suite with pinned decode baselines and frame metrics on Windows hardware, with pull-request reports that fail on regressions.
- Port the test suites to TypeScript and add the comment policy to the contributor guide.

## Fixes

- Bound viewport backing sizes to device limits and negotiate native adapter buffer capabilities instead of assuming them.
- Preserve durable viewport state across scene resets and camera depth when the final geometry bounds arrive.
- Fit and clip the camera to the visible stage rectangle, and keep pointer mapping aligned with the native viewport across resizes.
- Restore isolated decoder failure boundaries and binary transfer recovery on cancellation.
- Keep the viewport clear color in the linear color space.
- Set `default-run` to `LitematicaPreview` so `cargo run` starts the app.

## ToDos

- Add recent-files history.
- Add lighting shader.
- Multi-file preview ([#13](https://github.com/Arcadi4/LitematicaPreview/issues/13))

# v0.3.1

## Features

- Extend saved texture packs with enabled priority stacks, fallback through lower packs to vanilla, and migration of the previous selection ([#29](https://github.com/Arcadi4/LitematicaPreview/issues/29)).
- Gather preview settings, control help, and theme choice in a single settings dialog with Performance, Control, and Appearance sections in a scrollable sidebar layout.
- Make every preview setting more compact and add an info notice that explains what the setting does without leaving the dialog.

## Improvements

- Keep the window responsive while uploading models by yielding the render loop once per upload page instead of once per GPU allocation.

## ToDos

- Add recent-files history.
- Add lighting shader.
- Multi-file preview ([#13](https://github.com/Arcadi4/LitematicaPreview/issues/13))

# v0.3.0

## Features

- Enable multithreaded preview generation by default with 4 worker threads when enough logical processors are available. Existing saved settings are preserved. Loading time reduced by about 50%.
- Add a conservative memory scheduling option for multithreaded previews. It is disabled by default; enabling it reduces concurrent mesh work and queued upload batches, which may slow decoding.
- Show the combined host and decoder private working sets during loading. This figure excludes WebView2 and GPU memory.

## Improvements

- Start uploading complete geometry batches while later chunks are still being generated. Keep mesh work, host batches, and upload preparation bounded, and discard staged results on cancellation or failure.
- Pack preview data into shared arenas for fewer IPC reads and GPU buffer allocations without changing draw order.
- Keep the optional decoder process-memory limit effective with either scheduling mode.

## ToDos

- Add recent-files history.
- Add lighting shader.

# v0.2.0

## Features

- Add preview settings for chunk separation and an optional decoder memory limit. The limit is off by default; when enabled, it starts
  at 2048 MB and accepts values up to 8192 MB.
- Show separate loading progress for decoding, mesh generation, and model upload.
- Display decoder memory while loading and uploaded model-data size in the footer.

## Improvements

- Replace the chunk-size selector with a five-stop slider: 16, 32, 64, 128, and 256 blocks per side.
- Reduce peak decoding memory for .litematic previews with fixed-buffer, two-pass streaming and compact block indexing. Peak memory usage dropped by **90%**.
- Avoid retaining the full decompressed .litematic document and packed block-state arrays during preview decoding.

## ToDos

- Add recent-files history.
- Add lighting shader.
- Continue improving memory use for formats that retain dense decoding paths.

# v0.1.0

> Initial release of Litematica Preview — an offline Minecraft schematic and structure viewer for Windows x64.

## Highlights

- Supports `.litematic`, `.schem`, `.schematic`, `.nbt`, `.snbt`, `.mcstructure`, `.mca`, and `.nusn` formats
- Fast offline rendering powered by WebGL 2 and Nucleation
- Distributed as both an installer (`.exe`) and a portable zip package

## ToDos

- Decrease memory usage when decoding schematic and structure
- Make memory limit a changeable option
- Support "history files" feature
- Add lightning shader
