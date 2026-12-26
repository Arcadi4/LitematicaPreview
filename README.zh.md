<!-- Images use www.github.com so that GitHub serves them through its image proxy. Relative paths go to raw.githubusercontent.com, which fails on some networks. -->
<div align="center">
  <img src="https://www.github.com/Arcadi4/LitematicaPreview/raw/main/assets/icon.png" alt="Litematica Preview 图标" width="128"/>
  <h1>Litematica Preview</h1>
  <p><strong>不用启动游戏，就能以 3D 方式打开你的 Minecraft 建筑和世界。</strong></p>

[![Release](https://img.shields.io/github/v/release/Arcadi4/LitematicaPreview?include_prereleases&style=flat-square&label=Release)](https://github.com/Arcadi4/LitematicaPreview/releases)
[![Rune](https://img.shields.io/badge/UI-Rune-5546eb?style=flat-square)](https://github.com/anomalyco/rune)
[![Nucleation](https://img.shields.io/badge/Powered%20by-Nucleation-ff8c00?style=flat-square)](https://github.com/Schem-at/Nucleation)

[安装](#安装) · [功能](#功能) · [操作](#操作) · [限制](#限制)

</div>

<!-- README-I18N:START -->

[English](./README.md) | **中文**

<!-- README-I18N:END -->

<p align="center">
  <img src="https://www.github.com/Arcadi4/LitematicaPreview/raw/main/assets/readme/hero.webp" alt="一座青色圆顶的白色宫殿，一半立在 Litematica Preview 窗口之外" width="100%"/>
</p>

Litematica Preview 是一款免费的桌面应用，支持 Windows、macOS 和 Linux。它以 3D 方式显示投影和 Java 版世界，并自带 Minecraft 材质。文件只在你的电脑上读取，不会上传。

- **投影：** `.litematic` `.schem` `.schematic` `.nbt` `.snbt` `.mcstructure` `.nusn`
- **世界：** Java 版世界的 `region` 文件夹（`.mca`）

## 功能

### 切开建筑

拖动层级滑轨，可以隐藏某个高度以上或以下的方块。切面保持实心，看到的是完整的地板和墙体，不会露出空心的方块。把范围缩小到一层，就能逐层照着搭建。

<p align="center">
  <img src="https://www.github.com/Arcadi4/LitematicaPreview/raw/main/assets/readme/layers.webp" alt="同一座神殿的三个状态：完整、去掉穹顶、去掉屋顶，层级滑轨的滑块随之下移" width="100%"/>
</p>

### 浏览文件夹

打开一个文件夹，即可列出其中各级目录的投影和世界，投影带有缩略图。按 <kbd>Ctrl</kbd>+<kbd>F</kbd> 可以按名称查找，也可以指定一个在启动时自动打开的文件夹。建筑在标签页中打开，切换回来时，视角和层级范围保持不变。

<p align="center">
  <img src="https://www.github.com/Arcadi4/LitematicaPreview/raw/main/assets/readme/library.webp" alt="侧边栏中的文件夹树，以及标签页中的三个建筑" width="100%"/>
</p>

### 在世界中漫游

世界围绕镜头加载，不必等全部地形出现就可以四处查看。按 <kbd>V</kbd> 进入飞行。在 **Preferences → World Previews** 中拖动太阳即可调整时间，山丘和树木的阴影会随之移动。

<p align="center">
  <img src="https://www.github.com/Arcadi4/LitematicaPreview/raw/main/assets/readme/world.webp" alt="应用窗口中的一个世界，可见雪山山脊、森林和河流" width="100%"/>
</p>
<p align="center">
  <img src="https://www.github.com/Arcadi4/LitematicaPreview/raw/main/assets/readme/sun.webp" alt="“World Previews”页面，可拖动浮空岛上方的太阳" width="70%"/>
</p>

### 其他功能

- **大型建筑分块出现。** 其余部分还在加载时，就可以转动视角。
- **使用自己的材质。** 导入 Java 版资源包并排列顺序。第一个资源包中缺少的方块会使用下一个资源包，最后使用自带材质。**Texture Packs** 的 **Recommended** 菜单可从 Modrinth 下载推荐的资源包，例如适合红石作品的 XK Redstone Display。
- **光影包。** 可使用 Iris 或 OptiFine 光影包渲染预览。在 **Shader Packs** 的 **Recommended** 菜单中下载光影包，或导入 ZIP 文件，即可调整光影自带的选项和时间。光影仅在透视视角下生效。
- **导出图片。** 复制当前画面，或保存为背景透明的 PNG，也可以保存为 JPEG。
- **切换视角。** 支持正交和透视，并提供等轴测、俯视和正视按钮。
- **调整设置。** 浅色或深色主题、17 个快捷键、鼠标方向、视野和工作线程数。

## 操作

| 目的                   | 方法                                                                                                                                                           |
| ---------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 旋转、平移、缩放       | 左键拖动、右键拖动、滚轮                                                                                                                                       |
| 让建筑适应窗口         | <kbd>F</kbd> 或 <kbd>Home</kbd>                                                                                                                                |
| 将上切面移动一层或八层 | <kbd>Page Up</kbd> / <kbd>Page Down</kbd>，加按 <kbd>Shift</kbd> 移动八层                                                                                      |
| 打开文件、打开文件夹   | <kbd>Ctrl</kbd>+<kbd>O</kbd>、<kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>O</kbd>，或拖入窗口                                                                        |
| 按名称查找             | <kbd>Ctrl</kbd>+<kbd>F</kbd>                                                                                                                                   |
| 飞行                   | 按 <kbd>V</kbd>，再用 <kbd>W</kbd> <kbd>A</kbd> <kbd>S</kbd> <kbd>D</kbd> 移动，<kbd>Space</kbd> 上升，<kbd>Ctrl</kbd> 下降，滚轮调整速度，<kbd>Esc</kbd> 退出 |

在 macOS 上，打开和查找的快捷键用 <kbd>⌘</kbd> 代替 <kbd>Ctrl</kbd>。镜头和飞行按键可以在 **Preferences → Controls** 中修改。

## 安装

从 [发布页面](https://github.com/Arcadi4/LitematicaPreview/releases) 下载最新版本。

### Windows x64

选择**安装包**（`LitematicaPreview-<version>-x86_64-setup.exe`）可自选安装目录，也可以注册支持的文件类型。使用**便携版 ZIP**（`LitematicaPreview-<version>-x86_64-portable.zip`）时，解压后运行 `LitematicaPreview.exe`。

### macOS

打开适用于 Apple 芯片（`aarch64`）或 Intel（`x86_64`）的 `.dmg`，将 Litematica Preview 拖入“应用程序”。也可以用 Homebrew 安装：

```bash
brew install --cask Arcadi4/tap/litematica-preview
```

如需在访达中使用“快速查看”，可安装 [LitematicaQL](https://github.com/Arcadi4/LitematicaQL)。

### Linux x64

通过 `sudo apt install ./LitematicaPreview-<version>-x86_64.deb` 安装 **Debian 包**，或对 **AppImage**（`LitematicaPreview-<version>-x86_64.AppImage`）执行 `chmod +x` 后运行。两者都需要 Vulkan 驱动。

### 更新

Windows 和 macOS 版本在应用内检查更新，通过 Homebrew 安装的版本也是如此。中国大陆用户建议选择 **Cloudflare** 作为更新来源，其他地区可使用 **GitHub**。可以在 **Preferences → Updates** 中关闭检查。

AppImage 通过内置的 [AppImageUpdate](https://github.com/AppImageCommunity/AppImageUpdate) 更新。稳定版 Debian 包会添加签名的 apt 源：

```bash
sudo apt update
sudo apt install litematica-preview
```

## 限制

- 应用只用于查看，不能编辑或转换建筑，也没有材料列表。
- 世界必须来自 Java 版。基岩版只支持 `.mcstructure` 文件。
- 在世界中，层级滑轨只能隐藏某个高度以上的方块。

## 从源代码构建

需要安装 [Rust](https://rustup.rs) 和 [just](https://github.com/casey/just)。

```bash
just dev      # run the app
just preview  # optimized build
just check    # formatting, lints and tests
```

## 致谢

- [@Nano112](https://github.com/Nano112) 的 [Nucleation](https://github.com/Schem-at/Nucleation) 负责读取文件并生成 3D 网格，非常感谢！
- [Rune](https://github.com/anomalyco/rune) 负责绘制界面。
- 内置建筑的作者见 [fixtures/README.md](./fixtures/README.md)。
- 图片中的建筑：[NetherGames](https://github.com/NetherGamesMC) 的 “White”、“2022 Lobby” 和 “Snapdragons”，[CC BY 4.0](https://creativecommons.org/licenses/by/4.0/)，经修改并由基岩版转换而来。地形使用 Apollo 的 [Tectonic](https://modrinth.com/datapack/tectonic) 生成。

本项目不是 Minecraft 官方产品，未经 Mojang 或 Microsoft 批准，也与其没有关联。
