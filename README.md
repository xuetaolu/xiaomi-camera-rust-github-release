# 小米摄像机录像回放（Rust）

Windows x64 桌面播放器，用于浏览和回放本机保存的小米摄像机 MP4 录像。界面、录像目录索引和时间轴由 Rust 实现；视频由单独安装的 [mpv](https://mpv.io/) 解码和渲染。

这是源代码项目，不附带可执行程序、mpv 二进制或摄像机录像。应用只读取本机配置的录像目录，不连接小米云，也不会上传录像。

## 快速开始

以下命令都在仓库根目录的 PowerShell 中运行。可以从 GitHub 下载 ZIP 并解压，也可以克隆仓库；然后进入包含 `Cargo.toml` 的项目目录。这份源码需要在 Windows x64 上构建。

### 1. 安装 Windows C++ 构建组件

安装 [Visual Studio Build Tools](https://visualstudio.microsoft.com/downloads/) 或 Visual Studio，并在安装器中选择 **Desktop development with C++（使用 C++ 的桌面开发）** 工作负载，包含 MSVC x64/x86 构建工具和 Windows SDK。可参考 [Microsoft 的 C++ 安装说明](https://learn.microsoft.com/cpp/build/vscpp-step-0-installation)。

### 2. 安装 mpv 运行时

从 [mpv 官方 Windows 安装页面](https://mpv.io/installation/)选择 Windows x86_64 构建。页面列出的 Windows 二进制是第三方构建（mpv 项目的测试版构建除外）；检查所选发布页的校验和和许可证。

将压缩包中的 `mpv.exe`、`d3dcompiler_43.dll` 以及该构建所需的其他 DLL **直接放入** `tools/mpv/`，不要保留额外的版本子目录。保留下载包附带的许可证文件。更多说明见 [mpv 运行时安装指南](tools/mpv/README.md)。本仓库不分发这些二进制文件。

### 3. 安装并检查 Rust 工具链

先完成上面两项，再运行：

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\setup.ps1
```

脚本会在需要时安装 Rust stable MSVC 工具链，并检查 MSVC C++ 构建工具和 `tools/mpv/` 中的必需运行文件。它不会安装 Visual Studio，也不会下载 mpv。

### 4. 配置录像目录

在第一次启动前，从示例创建本机配置并编辑录像根目录：

```powershell
if (-not (Test-Path .\config.json)) { Copy-Item .\config.example.json .\config.json }
notepad .\config.json
```

将 `mediaRoot` 改成**包含 `XiaomiCamera_*` 摄像机目录**的路径，例如：

```json
{
  "mediaRoot": "C:\\CameraRecordings"
}
```

目录结构和文件名要求见下文。`config.json`、索引缓存和播放位置只保存在本机，并由 Git 忽略。

### 5. 启动

双击 `start.bat`。它会在 Release 程序尚未生成时自动构建，然后启动播放器。也可以在 PowerShell 中分步执行：

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\build.ps1
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\run.ps1
```

首次构建需要联网下载 `Cargo.lock` 中的 Rust crate。构建产物默认位于 `target/updated/`。重新构建前先关闭播放器。

首次启动会扫描录像目录，并加载可恢复的播放位置；没有可恢复位置时，会跳到最新录像片段的开始位置。新加入录像后，点击界面上的“刷新录像”重新扫描。

## 录像目录格式

`mediaRoot` 指向包含摄像机目录的根目录。程序按目录名排序，最多读取前两个 `XiaomiCamera*` 目录；每个目录下需要直接包含 `0`、`1` 两个通道目录，录像文件直接放在通道目录中：

```text
C:\CameraRecordings\
├── XiaomiCamera_00_example\
│   ├── 0\
│   │   └── 00_20240101120000_20240101121500.mp4
│   └── 1\
└── XiaomiCamera_01_example\
    ├── 0\
    └── 1\
```

程序最多显示四路画面。扫描不递归进入额外子目录；文件名需要包含有效的 14 位开始时间戳（`YYYYMMDDHHMMSS`）。片段时长会从本机索引缓存、文件名中的结束时间戳或 MP4 媒体信息读取；都不可用时使用 15 分钟作为估算值。

## 播放操作

- 顶部日期控件打开月历；日期按钮可前后切换一天。四路共享播放头、播放/暂停和播放速度。
- 点击时间轴定位；拖动黄色播放头定位，拖动其他位置平移时间轴，滚轮缩放时间范围。时间轴可查看最长 24 小时，并可回到播放头继续跟随。
- 空格切换播放/暂停；键盘左右方向键前进或后退 10 秒。界面也有对应的播放和 ±10 秒按钮。
- 每路画面都可放大、重置、滚轮缩放和拖动调整位置；右键画面可在文件资源管理器中定位当前录像文件。放大一路时，其他路暂停。
- “独听”选择一路声音；未选独听时默认静音。正常速度下音轨保持可用，切换独听或定位时只调整音量，不重载视频。音量滑块范围为 0–400%，默认 100%；音量设置会保存。
- 播放速度提供 0.5×、1×、2×、4×、8×、16×，也可输入 0.1×–100× 自定义速度。实际速度受文件编码、磁盘读取和解码能力影响。
- “解码选项”默认启用四格高速跳帧，阈值默认为 4×，可关闭或调整；放大模式使用独立的 16×默认阈值。达到对应**播放倍率**时会跳过非关键帧。启用放大原分辨率时，低于放大阈值不跳帧；达到阈值后仍会跳帧，且不会自动降低分辨率。阈值会保存。
- “解码选项”默认在 **4×及以上停用音频解码**，阈值可在 1×–100× 间调整并保存。停用时 MPV 不选择音轨，不能播放声音；降到阈值以下会恢复自动音轨。可关闭此选项。
- “实验：双 MPV 预载下一片段”在新配置中默认开启，可关闭；提前时间可设为 5–60 秒，默认 30 秒。备用播放器会预先打开下一文件并探测首帧；切换时若需要定位到片段中段，仍可能等待。关闭可减少额外资源占用。

## 清理构建产物

关闭播放器后，在仓库根目录运行：

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\clean.ps1
```

此命令只清理 Cargo 构建产物（`target/`），不会删除本机 `config.json`、录像、mpv 运行时或 `.cache/` 中的播放位置和索引。若要重置本机播放位置与录像索引，可在确认后单独删除 `.cache/`；删除 `config.json` 后，应用下次启动会从 `config.example.json` 重新创建。

## 构建与支持范围

- **目标平台：** Windows x64，MSVC 工具链。Linux、macOS 和 Windows ARM64 不在当前支持范围内。
- **录像源：** 本地 MP4 文件及上文的目录结构；不支持实时 RTSP、云录像登录或任意媒体库目录。
- **解码：** 启动参数请求 mpv 使用 D3D11VA 硬件解码。是否使用硬解取决于 MPV 构建、视频编码、GPU 和驱动；界面会显示 MPV 回报的解码器状态。
- **依赖：** Rust crate 版本由 `Cargo.lock` 锁定；mpv 是单独安装的运行时，使用其自身许可证。详见 [第三方组件说明](THIRD_PARTY_NOTICES.md)。

更多支持和性能说明见 [docs/SUPPORT_AND_PERFORMANCE.md](docs/SUPPORT_AND_PERFORMANCE.md)。源码按 [MIT License](LICENSE) 提供。

## 隐私

本机 `config.json`、`.cache/`、`target/`、录像目录以及 mpv 二进制都不应提交到公开仓库。提交问题时请先检查截图和日志是否包含用户名、录像文件名或本机路径；不要上传监控录像、账号信息或未脱敏截图。
