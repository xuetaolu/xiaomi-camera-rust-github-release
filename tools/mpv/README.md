# MPV 运行时安装

MPV 是播放器运行时依赖，本仓库只包含项目使用的 `zoom_pan.lua`，不分发 MPV 或其 DLL。

## 下载

从 [MPV 官方 Windows 安装页面](https://mpv.io/installation/)进入 Windows x86_64 构建提供方的发布页。该页面目前列出 [shinchiro Windows builds](https://github.com/shinchiro/mpv-winbuild-cmake/releases) 和 [zhongfly Windows builds](https://github.com/zhongfly/mpv-winbuild/releases)。它们是第三方构建；下载前请阅读对应发布说明，核对发布页提供的校验值和许可证文件。

## 安装

1. 下载适用于 **Windows x86_64** 的 MPV 压缩包。
2. 解压后，将 `mpv.exe`、`d3dcompiler_43.dll` 和该构建需要的其他 DLL 放到本目录 `tools/mpv/`。这些文件应与 `zoom_pan.lua` 位于同一目录；不要把它们提交到 Git。
3. 保留压缩包附带的许可证和第三方声明，按该构建的条款使用或再分发。
4. 回到仓库根目录运行 `scripts/setup.ps1` 检查运行环境。

MPV 的实际依赖 DLL 会随构建版本变化；如果 MPV 无法启动，请先检查所下载构建的发行说明和运行库文件。应用传给 MPV 的 `--gpu-context=d3d11`、`--vo=gpu`、`--hwdec=d3d11va` 是硬件解码请求，是否能使用取决于视频编码、MPV 构建和显卡驱动。

## 项目脚本

`zoom_pan.lua` 是本项目的鼠标缩放和平移脚本，按项目根目录的 MIT License 提供。MPV、FFmpeg 及 MPV 构建使用的其他组件不在该许可证范围内。源码和依赖说明见仓库根目录的 [THIRD_PARTY_NOTICES.md](../../THIRD_PARTY_NOTICES.md)。
