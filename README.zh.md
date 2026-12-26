<!-- Images use www.github.com so that GitHub serves them through its image proxy. Relative paths go to raw.githubusercontent.com, which fails on some networks. -->
<div align="center">
  <img src="https://www.github.com/Arcadi4/LitematicaPreview/raw/main/assets/icon.png" alt="Litematica Preview 图标" width="96"/>
  <h1>Litematica Preview</h1>
  <p><strong>不用启动游戏，就能以 3D 方式查看 Minecraft 投影和存档。</strong></p>

[![Release](https://img.shields.io/github/v/release/Arcadi4/LitematicaPreview?style=flat-square&label=Release)](https://github.com/Arcadi4/LitematicaPreview/releases)

**[下载 Windows、macOS 和 Linux 版](https://github.com/Arcadi4/LitematicaPreview/releases)**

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

## 功能

### 加载光影包

用 Iris 或 OptiFine 光影包渲染你的建筑。上图使用的是 Photon。在主世界中，拖动预览区的时间滑块即可改变光照。流式加载的主世界即使不使用光影包，也能单独调整时间。

可在应用内从 Modrinth 下载 Photon、Complementary、BSL 等推荐光影包，也可导入 ZIP 文件。选中光影包后，它会在透视视角下生效。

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

- 不能编辑或转换投影，也没有材料列表。
- 世界必须来自 Java 版。基岩版支持 `.mcstructure` 文件。
- 推荐的光影包目前只在 macOS 上测试过。其他光影包的画面可能不正常。
- 使用光影包时，远处的方块可能隐入雾中，也没有天气效果。彩色方块光需要在 macOS 上使用 Photon。

## 从源代码构建

需要安装 [Rust](https://rustup.rs)、[just](https://github.com/casey/just) 和 C++ 编译器。

```bash
just dev      # run the app
just preview  # optimized build
just check    # formatting, lints and tests
```

## 致谢

- [@Nano112](https://github.com/Nano112) 的 [Nucleation](https://github.com/Schem-at/Nucleation) 负责读取文件并生成模型，非常感谢！
- [Rune](https://github.com/anomalyco/rune) 负责绘制界面。
- 示例投影的作者见 [fixtures/README.md](./fixtures/README.md)。
- 图片中的建筑来自 [NetherGames](https://github.com/NetherGamesMC)，采用 [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/) 许可，经修改并由基岩版转换而来。地形由 Apollo 的 [Tectonic](https://modrinth.com/datapack/tectonic) 生成。
- 光影包：SixthSurge 的 [Photon](https://modrinth.com/shader/photon-shader) 和 EminGT 的 [Complementary Reimagined](https://modrinth.com/shader/complementary-reimagined)。

本项目不是 Minecraft 官方产品，未经 Mojang 或 Microsoft 批准，也与其没有关联。
