<!-- Images use www.github.com so that GitHub serves them through its image proxy. Relative paths go to raw.githubusercontent.com, which fails on some networks. -->
<div align="center">
  <img src="https://www.github.com/Arcadi4/LitematicaPreview/raw/main/assets/icon.png" alt="Litematica Preview 图标" width="96"/>
  <h1>Litematica Preview</h1>
  <p><strong>不用启动游戏，就能以 3D 方式查看 Minecraft 投影和存档。</strong></p>

[![Release](https://img.shields.io/github/v/release/Arcadi4/LitematicaPreview?style=flat-square&label=Release)](https://github.com/Arcadi4/LitematicaPreview/releases)

**[下载 Windows、macOS 和 Linux 版](https://github.com/Arcadi4/LitematicaPreview/releases)** · **[在浏览器中打开](https://litematica.arcadia.moe/)**

[功能](#功能) · [安装](#安装) · [操作](#操作) · [限制](#限制)

</div>

<!-- README-I18N:START -->

[English](./README.md) | **中文**

<!-- README-I18N:END -->

> [!WARNING]
> **还在使用 Windows 版 v0.7.x 或更早版本？** 旧版无法自动升级到 v1.0.0。请[下载最新版](https://github.com/Arcadi4/LitematicaPreview/releases/latest)并手动安装。材质包和应用配置将会丢失。

<p align="center">
  <img src="https://www.github.com/Arcadi4/LitematicaPreview/raw/main/assets/readme/shaders.webp" alt="应用窗口中的金色塔楼和绿色圆顶宫殿，由 Photon 光影包渲染，太阳低垂" width="100%"/>
</p>

免费的桌面应用，可以离线使用，自带 Minecraft 原版材质。支持 `.litematic`、`.schem`、`.schematic`、`.nbt`、`.snbt`、`.mcstructure`、`.nusn` 文件，以及 Java 版世界（`.mca`）。

[网页版](https://litematica.arcadia.moe/)需要支持 WebGPU 的浏览器。可以先试试**中世纪小屋**，也可以打开自己的投影。预览一出现就能旋转、缩放，不用等 Minecraft 材质下载完。材质就绪前，方块先用 Nucleation 提供的颜色显示。文件仅在本机处理。要打开世界存档，请使用桌面版。

选择 **材质**，即可在本次会话中使用本地 `.zip` 材质包。在预览界面选择 **材质 → 移除材质包**，即可恢复 Minecraft 原版材质。

打开投影后，选择 **光影 → 打开光影包…**，即可在本次会话中使用本地 `.zip` 光影包（不超过 128 MiB）。浏览器只在选定光影包后才下载编译器，在本机编译光影包。网页版光影仅在主世界的透视视角下生效。受设备的 WebGPU 限制，部分选项可能会被禁用，光影包也可能无法加载。选择 **光影 → 移除光影包** 可恢复内置光照。

点击方块数量可查看整个投影的方块清单，包括隐藏层。按名称或方块 ID 搜索后，选择 **复制清单**，即可将当前显示的行粘贴到电子表格。选择 **首页** 可返回示例列表。首页的语言菜单默认跟随浏览器，也可以手动选择 English 或简体中文。

## 功能

### 加载光影包

用 Iris 或 OptiFine 光影包渲染你的建筑。上图使用的是 Photon。在主世界中，拖动预览区的时间滑块即可改变光照。流式加载的主世界即使不使用光影包，也能单独调整时间。

在桌面版中，可从 Modrinth 下载 Photon、Complementary、BSL 等推荐光影包，也可导入 ZIP 文件。选中光影包后，它会在透视视角下生效。

在预览区的维度菜单中切换主世界、下界或末地，查看同一投影在不同维度下的效果。每个标签页都会记住各自的维度。

### 切开建筑和世界

向下拖动层级滑轨，就能看到房间内部和地下洞穴。世界的切面是带轮廓线的深色平面，远近都不会和洞穴地面混淆。还可以隐藏水和岩浆，看清下面的样子。查看投影时，可以只显示一层，照着逐层搭建。

<p align="center">
  <img src="https://www.github.com/Arcadi4/LitematicaPreview/raw/main/assets/readme/world-cut.webp" alt="切开的世界：平整的切面下露出一个垂着藤蔓的大洞穴，后面是长满树木的山丘，旁边是层级滑轨" width="100%"/>
</p>

### 在世界中漫游

区块围绕镜头加载。按 <kbd>V</kbd> 开始飞行。拖动太阳，山丘和树木的影子会随之移动。还可以加上天空，或者让整片土地浮在云海之上。

在起始页选择 **Explore a world**，无需打开存档即可游览主世界、下界和末地。

<p align="center">
  <img src="https://www.github.com/Arcadi4/LitematicaPreview/raw/main/assets/readme/world.webp" alt="应用窗口中的雪山山脊、森林和河流，地面下方是云层，天空被晚霞染成橙色" width="100%"/>
</p>

### 浏览文件夹

打开一个文件夹，就能看到其中各级目录的投影和世界，投影带有缩略图。按 <kbd>Ctrl</kbd>+<kbd>F</kbd>（macOS 上为 <kbd>⌘</kbd>+<kbd>F</kbd>）可以按名称查找。切换标签页时，视角和显示的层都会保留。

<p align="center">
  <img src="https://www.github.com/Arcadi4/LitematicaPreview/raw/main/assets/readme/library.webp" alt="带缩略图的文件夹树，以及标签页中打开的三个投影" width="100%"/>
</p>

### 其他功能

- 大型投影分块加载，加载时就可以转动视角。
- 下载推荐的材质包，或导入自己的资源包，拖动即可调整顺序。
- 复制当前画面，或保存为 PNG、JPEG。
- 切换镜头角度时，投影方式保持不变。可以在 **Camera** 菜单中切换透视和正交视角。
- 在 **Textures** 和 **Shaders** 旁的菜单中选择材质包或光影包。点击按钮即可对比原版材质或内置光照下的效果，已选的包会保留。

## 安装

从[发布页面](https://github.com/Arcadi4/LitematicaPreview/releases)下载适合你系统的文件。应用的起始页提供了示例投影和一个小型世界，可以先试试。

<details>
<summary><strong>Windows x64</strong></summary>

- **安装包：** 运行 `LitematicaPreview-<version>-x86_64-setup.exe`。
- **便携版：** 解压 `LitematicaPreview-<version>-x86_64-portable.zip`，运行 `LitematicaPreview.exe`。

</details>

<details>
<summary><strong>macOS</strong></summary>

打开适用于 Apple 芯片（`aarch64`）或 Intel（`x86_64`）的 `.dmg`，把应用拖进“应用程序”。也可以用 Homebrew 安装：

```bash
brew install --cask Arcadi4/tap/litematica-preview
```

如需在访达中使用“快速查看”，见 [LitematicaQL](https://github.com/Arcadi4/LitematicaQL)。

</details>

<details>
<summary><strong>Linux x64</strong></summary>

两者都需要 Vulkan 驱动。

- **Debian 包：** `sudo apt install ./LitematicaPreview-<version>-x86_64.deb`。安装正式版后，可以通过 apt 更新。
- **AppImage：** 先执行 `chmod +x LitematicaPreview-<version>-x86_64.AppImage`，再打开。它通过 [AppImageUpdate](https://github.com/AppImageCommunity/AppImageUpdate) 更新。

</details>

## 操作

| 操作             | 方法                                                                                                                                           |
| ---------------- | ---------------------------------------------------------------------------------------------------------------------------------------------- |
| 打开             | 把文件或文件夹拖进窗口                                                                                                                         |
| 旋转、平移、缩放 | 左键拖动、右键拖动、滚轮                                                                                                                       |
| 旋转、平移视角   | 方向键旋转，按住 <kbd>Shift</kbd> 再按方向键平移                                                                                              |
| 切换文件         | 在预览区按 <kbd>Alt</kbd>+<kbd>←</kbd> / <kbd>Alt</kbd>+<kbd>→</kbd>                                                                           |
| 循环切换标签页   | <kbd>Ctrl</kbd>+<kbd>Tab</kbd>，加按 <kbd>Shift</kbd> 反向切换                                                                                 |
| 按编号切换标签页 | <kbd>Ctrl</kbd>+<kbd>1</kbd> 至 <kbd>8</kbd>，<kbd>Ctrl</kbd>+<kbd>9</kbd> 切到最后一个                                                        |
| 关闭当前标签页   | <kbd>Ctrl</kbd>+<kbd>W</kbd>                                                                                                                  |
| 重置视角         | <kbd>F</kbd>                                                                                                                                   |
| 飞行             | 按 <kbd>V</kbd>，用 <kbd>W</kbd> <kbd>A</kbd> <kbd>S</kbd> <kbd>D</kbd> 移动，<kbd>Esc</kbd> 退出                                              |
| 上升、下降       | <kbd>Space</kbd> 上升，<kbd>Ctrl</kbd> 或 <kbd>Shift</kbd> 下降                                                                                |

在 macOS 上，用 <kbd>⌥</kbd> 代替 <kbd>Alt</kbd>。按编号切换或关闭标签页时，用 <kbd>⌘</kbd> 代替 <kbd>Ctrl</kbd>。循环切换标签页仍用 <kbd>Ctrl</kbd>+<kbd>Tab</kbd>。镜头、浏览和飞行按键可以在 **Preferences → Controls** 中修改。

## 限制

- 不能编辑或转换投影。
- 世界必须来自 Java 版。基岩版支持 `.mcstructure` 文件。
- 桌面版推荐的光影包目前只在 macOS 上测试过。其他光影包的画面可能不正常。
- 使用光影包时，远处的方块可能隐入雾中，也没有天气效果。彩色方块光需要在 macOS 上使用 Photon。

## 从源代码构建

需要安装 [Rust](https://rustup.rs)、[just](https://github.com/casey/just) 和 C++ 编译器。

```bash
just dev      # run the app
just preview  # optimized build
just check    # formatting, lints and tests
```

### 网页版

添加 WebAssembly 目标，并安装与 `Cargo.lock` 中版本一致的 `wasm-bindgen` 命令行工具。本地服务器需要 Python 3。

```bash
rustup target add wasm32-unknown-unknown
version=$(awk -F '"' '/^name = "wasm-bindgen"$/ { getline; print $2; exit }' Cargo.lock)
cargo install wasm-bindgen-cli --locked --version "=$version"
just dev-web
```

打开 <http://127.0.0.1:8080/>。WebGPU 需要安全上下文，请使用 localhost 或 HTTPS，不要直接打开 `file:` 地址。`just package-web` 只在 `target/web` 中生成静态网站，不启动服务器。

构建网页版时，构建工具会根据 [SHA256SUMS](packaging/glslang/SHA256SUMS) 从项目的 Cloudflare R2 存储桶获取编译器文件。文件缺失或损坏时，`curl` 会从 `https://download.arcadia.moe/litematica-preview/glslang/<sha256>/<name>` 下载对应文件，缓存到 `target/glslang/<sha256>/`。每次构建都会校验文件，通过 `LP_GLSLANG_DIR` 指定的本地文件也不例外。

如需从源码构建 glslang，先激活 emsdk 4.0.23，再运行：

```bash
bash packaging/glslang/build.sh "$PWD/target/glslang"
LP_GLSLANG_DIR="$PWD/target/glslang" just package-web
```

升级 `glslang-sys` 时，将 `Cargo.lock` 中的版本和校验值同步到[构建脚本](packaging/glslang/build.sh)。修改构建配方后，在**打包前**重新构建编译器并更新校验值。按各文件的哈希值分别上传，并保留旧文件，确保旧提交仍能构建。

两个 Cloudflare 账户都有名为 `apps-download` 的存储桶，请上传到 `arcadia.moe` 所属的账户，因为构建服务器无法通过 `download.tanh.moe` 的浏览器验证。

```bash
bash packaging/glslang/build.sh "$PWD/target/glslang"
(cd target/glslang && shasum -a 256 glslang.js glslang.wasm LICENSE) > packaging/glslang/SHA256SUMS
while read -r sha256 name; do
  case "$name" in
    glslang.js) type='text/javascript; charset=utf-8' ;;
    glslang.wasm) type='application/wasm' ;;
    LICENSE) type='text/plain; charset=utf-8' ;;
  esac
  CLOUDFLARE_ACCOUNT_ID=f4e323f273bab9cb104cbe7b945c58d3 \
  cf r2 objects put "litematica-preview/glslang/$sha256/$name" \
    --bucket-name apps-download --content-type "$type" --file "target/glslang/$name"
done < packaging/glslang/SHA256SUMS
```

如需在浏览器中做冒烟测试，先构建网站，再用 Node.js 24 运行：

```bash
npm install --no-save --no-package-lock playwright@1.60.0 pngjs@7.0.0
npx playwright install --no-shell chromium
node packaging/web/smoke.mjs
```

### 部署网页版

[Cloudflare Workers Builds](https://developers.cloudflare.com/workers/ci-cd/builds/configuration/) 监听 `Arcadi4/LitematicaPreview` 的 `main` 分支，将查看器和光影编译器一起部署为一个静态网站。服务器不编译光影包。桌面版独立发布。拉取请求不会触发部署，GitHub Actions 无需配置网站部署凭据。

将 `litematica-preview` Worker 的工作目录设为仓库根目录，关闭预览构建，并使用以下设置：

| 设置 | 命令 |
| --- | --- |
| 构建 | `bash packaging/web/build.sh` |
| 部署 | `cd packaging/web && npx --yes cf@1.4.0 deploy ../../target/web` |

[Worker 配置](packaging/web/cloudflare.config.ts) 指定的自定义域名为 `litematica.arcadia.moe`。如需在本地检查静态资源而不发布，运行：

```bash
just package-web
(cd packaging/web && npx --yes cf@1.4.0 deploy ../../target/web --dry-run)
```

## 致谢

- [@Nano112](https://github.com/Nano112) 的 [Nucleation](https://github.com/Schem-at/Nucleation) 负责读取文件并生成模型，非常感谢！
- [Rune](https://github.com/anomalyco/rune) 负责绘制界面。
- 示例投影的作者见 [fixtures/README.md](./fixtures/README.md)。
- 图片中的建筑来自 [NetherGames](https://github.com/NetherGamesMC)，采用 [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/) 许可，经修改并由基岩版转换而来。地形由 Apollo 的 [Tectonic](https://modrinth.com/datapack/tectonic) 生成。
- 光影包：SixthSurge 的 [Photon](https://modrinth.com/shader/photon-shader) 和 EminGT 的 [Complementary Reimagined](https://modrinth.com/shader/complementary-reimagined)。

本项目不是 Minecraft 官方产品，未经 Mojang 或 Microsoft 批准，也与其没有关联。
