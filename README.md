# RSRE / Li-rp — 自研跨平台录屏引擎

[![CI](https://github.com/caidiekeji/li-r/actions/workflows/ci.yml/badge.svg)](https://github.com/caidiekeji/li-r/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](LICENSE-MIT)
[![Rust](https://img.shields.io/badge/rust-1.80%2B-orange.svg)](Cargo.toml)

> **项目状态：v0.6.0 开发预览版（pre-1.0）**。核心引擎、截屏与自研图片编码器、自研截图标注引擎、CLI、C ABI 与 Windows GUI 可构建运行并通过三平台 CI；但本仓库尚未通过 PRD 的全部发布门禁（性能、真实硬件采集、长稳、交互式标注 GUI/滚动截图/OCR、独立安全评审等），详见下方“诚实声明”与 [docs/PRD-compliance.md](docs/PRD-compliance.md)。

`rsre` 是代号 **Li-rp** 的录屏引擎参考实现：**核心库零第三方 crate 依赖**，采集（Linux X11 协议、Windows GDI/WASAPI）、帧归一化、有界背压路由、H.264 Baseline 编码器（含 in-loop 去块滤波）、PNG/JPEG/BMP 图片编码器（DEFLATE/CRC/Adler/Baseline JPEG）、自研截图标注引擎（内置 ASCII 矢量字体 + 系统 CJK 字体回退）、PCM/重采样/混音/1024-tap 鲁棒 NLMS AEC、MP4/MKV 封装、多线程引擎、Windows 原生 Win32 GUI（录制 + 截屏）、CLI、C ABI 与 Python ctypes 绑定全部在本仓库内自行实现。

> **诚实声明（请先读）**：本仓库是 PRD 的**部分实现**，不是“完整满足 PRD”。已实现并实测的能力见下表；未实现/未验证的能力（Windows DXGI/WGC/指定音频设备/真实音频硬件实录、macOS/Wayland 捕获、硬件编码、HEVC/AV1、AAC/Opus、WebM、HDR 实采、热插拔恢复、8 小时长稳等）在 [docs/PRD-compliance.md](docs/PRD-compliance.md) 中逐条如实标注。`openh264` / `rav1e` / `ffmpeg` / `libpng` / `libjpeg` 等第三方编解码与图像库**未使用**：H.264 编码、PNG/JPEG/BMP 编码、MP4/MKV 封装、H.264 解码验证逻辑均由本仓库自行实现（FFmpeg 4.4.2 仅在测试与脚本中充当外部解码/探测 oracle，不在引擎运行链路内）。

## 快速开始

环境：Linux（Ubuntu 22.04+，x86_64）、Rust stable（实测 rustc 1.100.1；`Cargo.toml` 声明 MSRV 1.80，已由 CI 的 `msrv` 任务用 Rust 1.80.0 验证 `cargo check --all-targets --all-features`）、X11 显示（`DISPLAY`）。

```bash
export PATH="$HOME/.cargo/bin:$PATH"
cargo build --release
cargo test                         # X11 测试需要可用的 DISPLAY；无显示时自动跳过
```

### 跨平台构建与 GitHub Actions

`.github/workflows/ci.yml` 在 `ubuntu-22.04`、`windows-latest`、`macos-15` 上执行 release 构建、测试与产物上传；三平台均启用严格 Clippy，Linux 运行完整 `scripts/ci.sh`（含 fmt、Clippy、Rustdoc `-D warnings`、Xvfb、FFmpeg oracle 与特性裁剪矩阵），Windows 额外运行合成源录制、原生 GDI 多显示器/主屏捕获、中文标注（GDI 字体）冒烟、`rsre-gui.exe --smoke` 窗口构造冒烟、`rsre-gui.exe --smoke-record` 隐藏 GUI 真实录制冒烟与 `rsre-gui.exe --smoke-screenshot` 截屏冒烟，并把 `rsre-gui.exe`、`rsre.exe`、`rsre-bench.exe`、`rsre.dll/.lib`、`rsre.h`、`start-recorder.bat`、`record-screen.bat`、`WINDOWS-README.txt` 打包为 `rsre-windows-x86_64` artifact，macOS 运行合成源录制与 PNG/JPEG 截屏/标注冒烟；Linux 额外覆盖截图与标注 CLI/C/Python 冒烟。另一项 MSRV 1.80 检查任务；标签 `v*` 触发 `.github/workflows/release.yml` 生成三平台预编译发布包。

当前平台边界（如实说明）：
- **Linux**：原生 X11 显示器/窗口/区域采集可用；ALSA 麦克风与系统音频状态见下。
- **Windows**：原生 GDI 多显示器枚举与采集（`display:<id>`、虚拟桌面区域、主屏优先排序）、`PrintWindow(PW_RENDERFULLCONTENT)` 优先的窗口采集（失败回退 `PrintWindow(0)` / `BitBlt`，对被遮挡窗口不再保证遮挡内容隔离）、`CursorMode::Visible` 软件光标合成（`GetCursorInfo`/`GetIconInfo`/`DrawIconEx`）、显示器拓扑变化检测返回 `DeviceLost` + 原生 Win32 GUI（`rsre-gui.exe`，录制 + 截屏保存对话框）+ WASAPI 共享模式系统回环/麦克风采集（默认端点或指定端点 ID/1-based 序号，`rsre audio-devices` 枚举）与多声道按 `WAVEFORMATEXTENSIBLE` 掩码下混到立体声/单声道（纯 Win32/COM FFI，无第三方 crate）+ GDI 中文字体渲染。GitHub Actions `windows-latest` 已通过真实主屏 GDI 录制/截屏、GUI 窗口构造、隐藏 GUI 录制与截屏、中文标注冒烟；**DXGI Desktop Duplication / WGC、窗口尺寸变化时重建编码器（当前仍停止并返回 `DeviceLost`）、AAC/MP4 音频未实现**；多屏、光标、PrintWindow、WASAPI 真实声卡未在个人 Windows 实机人工验证。
- **macOS**：核心库、CLI、合成录制与截屏（PNG/JPEG/BMP）、H.264 编码与 MP4/MKV 封装可构建并运行；原生 ScreenCaptureKit 与音频尚未实现，请求原生采集返回 `BACKEND_UNSUPPORTED` / `AUDIO_UNAVAILABLE`。

### Windows 便携版（可直接运行 GUI）

GitHub Actions 构建产物 `rsre-windows-x86_64` 解压后就是一个便携目录：

1. 把 artifact zip 解压到可写目录（例如桌面新建文件夹）。
2. 双击 `start-recorder.bat` 启动 `rsre-gui.exe`。
3. 在界面中选择来源（显示器 / 区域 / 指定窗口）、帧率、时长（0 为手动）、容器与音频（无音频 / 系统声音回环 / 麦克风 / 系统声音+麦克风），可点「浏览…」选择输出文件。
4. 点击「● 开始录制」；支持暂停/恢复、停止，界面实时显示时间、FPS、帧数、丢帧与写入大小；完成后点「打开目录」定位文件。
5. 选择音频时容器自动切为 MKV（PCM S16LE 音轨，WASAPI 多声道会下混为立体声），请使用 VLC / mpv 等播放器。
6. 点击「截屏 PNG/JPEG/BMP」可按当前来源（主显示器 / 区域 / 窗口）立即截屏，并通过保存对话框选择 `.png` / `.jpg` / `.jpeg` / `.bmp`；录制中也可截屏。GUI 目前保存原始截图，交互式标注编辑器尚未接入 GUI，可用命令行 `rsre annotate` 做批量标注。

便携包同时保留 `record-screen.bat`（CLI 包装，默认录制主屏 10 秒）与 `rsre.exe` 命令行：

```powershell
.\rsre.exe capabilities
.\rsre.exe displays
.\rsre.exe windows
.\rsre.exe record --source primary --fps 20 --duration 10 --output demo.mp4
.\rsre.exe record --source region:0,0,640,360 --fps 20 --duration 5 --output region.mp4
.\rsre.exe record --source window:<id> --fps 20 --duration 5 --output window.mp4
.\rsre.exe record --source primary --fps 20 --duration 10 --audio system --output system.mkv
.\rsre.exe screenshot --source primary --output shot.png
.\rsre.exe screenshot --source region:0,0,640,360 --cursor hidden --output region.jpg
.\rsre.exe annotate --source primary --output annotated.png --op "rect:20,20,300,120,#FF3B30,4,false" --op "arrow:340,140,760,80,#FFCC00,6" --op "text:24,170,3,#FFFFFF,Hello RSRE!"
.\rsre-gui.exe --help
```

说明：多显示器按 `displays` 枚举 id 选择；区域是虚拟桌面坐标（需手动输入，无屏幕框选遮罩）；窗口采集优先 `PrintWindow(PW_RENDERFULLCONTENT)`，失败回退屏幕矩形 `BitBlt`，目标窗口尺寸变化时停止录制；`CursorMode::Visible` 会合成软件光标；WASAPI 仅使用 Windows 默认输出/输入端点（多声道下混）；中文字体使用系统 Microsoft YaHei UI / SimSun，`--font` 自定义路径在 Windows 不支持；未做代码签名（SmartScreen 可能提示）。详见包内 `WINDOWS-README.txt`。

### Feature 裁剪

默认特性为 `x11,h264,mp4,mkv,ffi`，均可在 `Cargo.toml` 中独立关闭：关闭 `x11` 时 X11 采集/枚举返回 `BACKEND_UNSUPPORTED`；关闭 `h264` 时 `create_video_encoder(H264)` 返回 `ENCODER_UNSUPPORTED` 且能力列表为空；关闭 `mp4`/`mkv` 时对应封装器返回 `MUX_UNSUPPORTED`；关闭 `ffi` 时不编译 C ABI 模块。合成采集、音频基础能力、路由、引擎与 CLI 始终可用。

```bash
cargo check --all-targets --no-default-features
cargo test --no-default-features --lib
cargo check --all-targets --no-default-features --features h264
```

`scripts/ci.sh` 会逐一检查空特性与每个单独特性的构建与单元测试。

录制合成桌面（无需显示器和音频设备）：

```bash
./target/release/rsre record --source synthetic:320x180 --fps 20 --duration 2 \
  --title "demo" --output /tmp/demo.mp4
```

录制真实 X11 显示器 / 窗口 / 区域：

```bash
DISPLAY=:99.0 ./target/release/rsre displays
DISPLAY=:99.0 ./target/release/rsre windows
DISPLAY=:99.0 ./target/release/rsre record --source primary --fps 20 --duration 3 -o /tmp/screen.mp4
DISPLAY=:99.0 ./target/release/rsre record --source region:0,0,640,360 --fps 20 --duration 3 -o /tmp/region.mp4
```

录 MKV 并写入两条独立 PCM 音轨（合成 440Hz“系统”+660Hz“麦克风”）：

```bash
./target/release/rsre record --source synthetic:320x180 --fps 20 \
  --audio synthetic --sample-rate 48000 --channels 2 --separate-tracks \
  --duration 2 -o /tmp/av.mkv
```

分段录制（仅关键帧边界切段，文件名 `<stem>_000001.<ext>` 起）、faststart MP4、诊断包：

```bash
./target/release/rsre record --source synthetic:320x180 --fps 20 --segment-seconds 0.5 \
  --duration 1.6 --diagnostics /tmp/diag -o /tmp/seg.mp4
./target/release/rsre record --source synthetic:320x180 --fps 20 --mp4-mode faststart \
  --duration 1 -o /tmp/fast.mp4
./target/release/rsre diagnose /tmp/diag-only
```

截屏（自研 PNG / Baseline JPEG / 24-bit BMP 编码器，零第三方图像库；格式按输出扩展名推断）：

```bash
./target/release/rsre screenshot --source synthetic:320x180 --cursor hidden --output /tmp/shot.png
./target/release/rsre screenshot --source synthetic:320x180 --cursor hidden --jpeg-quality 85 --output /tmp/shot.jpg
DISPLAY=:99.0 ./target/release/rsre screenshot --source primary --timeout-ms 5000 --output /tmp/screen.png
DISPLAY=:99.0 ./target/release/rsre screenshot --source region:0,0,640,360 --output /tmp/region.bmp
```

标注截屏（自研标注引擎，按 `--op` 顺序光栅化到截图像素；ASCII 用内置矢量笔画字体，非 ASCII 文字在 Linux/macOS 通过系统 `libfreetype` 动态加载渲染（可用 `RSRE_FONT_PATH` 或 `--font` 指定字体），在 Windows 使用系统 GDI 中文字体）：

```bash
./target/release/rsre annotate --source synthetic:640x360 --cursor hidden -o /tmp/annot.png \
  --op "highlight:40,40,240,90,#FFCC00,120" \
  --op "rect:40,40,240,90,#FF3B30,6,false" \
  --op "arrow:300,120,540,70,#FF3B30,6" \
  --op "ellipse:450,200,140,90,#34C759,5,false" \
  --op "text:46,152,3,#FFFFFF,Hello, RSRE 2026!" \
  --op "number:300,280,22,#007AFF,1" \
  --op "mosaic:420,300,100,36,6" \
  --op "redact:540,300,70,30,#000000"
```

`--op` 可重复，支持：`rect:x,y,w,h[,color[,thickness[,filled]]]`、`ellipse:` 同上、`line:x1,y1,x2,y2[,color[,thickness]]`、`arrow:` 同上、`text:x,y,scale,color,text...`（支持中文，emoji 彩色字体不支持）、`number:x,y,radius,color,label`（仅 ASCII）、`mosaic:x,y,w,h,block`、`highlight:x,y,w,h,color,alpha`、`redact:x,y,w,h,color`；颜色支持 `#RRGGBB`、`RRGGBB` 或 `red|orange|yellow|green|blue|white|black`。`rsre screenshot` 也接受同样的 `--op`，`rsre annotate` 要求至少一个 `--op`。

`--source` 与 `record` 使用同一套规格（`primary` / `display:<id>` / `window:<id>` / `region:<x,y,w,h>[@display]` / `synthetic[:WxH]`）；成功时 stdout 输出 JSON 摘要（`path/width/height/format/bytes_written/pts_ms/annotations`）。C ABI 为 `rsre_screenshot` / `rsre_annotate_screenshot` + `rsre_screenshot_last_summary_json`（`ops_text` 按行分隔），Python 为 `rsre_ffi.take_screenshot(...)` / `screenshot_synthetic(...)` / `annotate_screenshot(...)`。标注引擎本身也提供 Rust API：`Annotation::parse`、`render_annotations`、`AnnotationEditor`（撤销/重做）。

查看全部参数：`rsre --help`。信号（Unix）：`SIGINT`/`SIGTERM` 停止，`SIGUSR1` 切换暂停/恢复，`SIGUSR2` 恢复。

## 集成示例

| 示例 | 路径 | 说明 | 验证状态 |
|---|---|---|---|
| 命令行录制/截屏/标注 | `target/release/rsre` | `record` / `screenshot` / `annotate` / `displays` / `windows` / `capabilities` / `diagnose` | 已实测（合成 + Linux X11 真实 `:99` 录制与 PNG/JPEG/BMP 截屏 + 全原语标注输出 PIL 解码验证 + Windows/macOS CI 标注冒烟） |
| Windows 图形界面 | `rsre-gui.exe`（`src/bin/rsre_gui.rs`） | 原生 Win32 录屏/截屏器：来源/区域/窗口、帧率/时长、MP4/MKV、音频、暂停恢复停止、截屏保存（PNG/JPEG/BMP）、状态指标、保存对话框 | Windows CI 通过 `--smoke`、隐藏 `--smoke-record`（真实 GDI 录制 1 秒 MP4）与 `--smoke-screenshot`（真实 GDI 截屏 PNG）；未在个人 Windows 机器人工验证 |
| C 示例 | `examples/c/record.c`、`examples/c/screenshot.c` | 直接调用 `include/rsre.h` C ABI（录制 / 截屏 / 标注截屏） | 已编译并运行（`cc`，合成 MP4、PNG 截屏与标注 PNG） |
| Python 绑定 + 示例 | `examples/python/rsre_ffi.py` | ctypes 绑定完整镜像 `rsre_config`；录制与 `take_screenshot` / `screenshot_synthetic` / `annotate_screenshot` | 已实测（MP4、带音频 MKV、PNG/JPEG 截屏与标注截屏） |
| 桌面 GUI | `examples/desktop/recorder_gui.py` | Tkinter 录制器（开始/暂停/恢复/停止） | 仅 `py_compile` 通过；本机 Xvfb 下 Tk 自身 xcb 断言崩溃（最小空窗口同样崩溃），未做运行验证 |
| 多显示器 | `examples/multi_monitor/record_all_displays.py` | 枚举 `rsre displays`，每显示器独立进程/引擎并行录制 | 已实测（本机仅 1 个 X11 显示器 `VNC-0`，多显示器并行路径未在多屏硬件验证） |
| 分段录制 | `examples/segmented/record_segmented.py` | MKV + 双音轨 + 0.5s 关键帧分段 | 已实测（产出 2 段，均 ffmpeg 可解码） |

## 能力一览（实测口径）

| 层 | 已实现 | 本环境验证 |
|---|---|---|
| 捕获 | Linux X11 手写协议客户端（Unix/TCP、Xauthority、RandR 1.5、GetImage、软件光标合成、软件 tile 脏区）；Windows GDI 原生主屏/区域/顶层窗口矩形采集（纯 Win32 FFI，奇数尺寸自动裁到偶数）；合成后端（确定性、可注入时钟、可注入 `DeviceLostAt`/`PermissionRevokedAt` 故障） | Linux X11 真实 `:99.0`（1920×1080 Xvfb+Openbox，Chromium 窗口）：显示器/区域/窗口捕获、枚举通过；Windows GDI 主屏真实捕获与 GUI 隐藏录制在 GitHub Actions `windows-latest` 通过；合成后端全部通过 |
| 帧契约/归一化 | `NormalizedFrame`；`MediaClock` 注入；BGRA8/NV12/P010 转换；0/90/180/270 旋转；正/负 stride；seq 单调分配；P010→NV12 tone map（SDR/limited range 逻辑有单测） | 单元 + 确定性属性测试通过；无真实 HDR 输入 |
| 路由 | 有界队列（默认 3，可配 1..=64）；DropOldest / CoalesceDirty / Backpressure；过期帧丢弃；持续过载事件 + 引擎降帧 25%（下限 10fps）；队列/丢弃/合并指标 | 单元测试 + 随机 push/pop 属性测试通过 |
| 视频编码 | 自研 H.264 Baseline（8-bit 4:2:0、CAVLC、无 B 帧、Intra16x16 帧内预测 + 变换编码 IDR、P 帧多尺度运动搜索/补偿 + 残差、帧内/P 帧规范 in-loop 去块滤波、x86_64 SSE2 SAD 快速路径、SPS/PPS/avcC extradata、强制 IDR、QP 反馈码控） | FFmpeg 交叉解码通过（IDR/P 帧 MAE<8；去块后重建帧与 FFmpeg 解码 yuv420p 逐像素零差异）；release 60 帧 8 Mbps 高熵合成基准 1080p 90.50 fps、1440p 43.20 fps、4K 29.42 fps，三档平均码率均 8.00 Mbps（2 vCPU VM；通过帧级预算 + 高 QP 跳宏块约束码率，高熵合成下画质为保码率牺牲残差，真实桌面/视频画质未验证）；短 clip 画质测试 IDR/P 帧 MAE<8 通过 |
| 音频 | `AudioCapture` 契约；合成双音源；采样计数 PTS；通道转换；流式线性重采样；混音；鲁棒 NLMS AEC（1024 taps/声道，双讲步长抑制，滞后 8 样本块更新）；Linux ALSA 非阻塞读（无数据返回 `Ok(None)`，避免 stop 超时遗留线程）；Windows WASAPI 共享模式系统回环 + 麦克风（默认端点或 `audio-devices` 返回的端点 ID/序号；纯 COM FFI；按 `WAVEFORMATEXTENSIBLE` 声道掩码下混 5.1/7.1 到立体声/单声道）；MKV 独立音轨 | 合成源/重采样/混音/AEC/代码路径有单测与引擎集成测试；Windows WASAPI 格式解码单测在 `windows-latest` 通过；本机无 `/dev/snd` 且 CI runner 无真实音频端点，ALSA 与 WASAPI 实机声卡采集**未验证**；Linux 系统音频回环未实现 |
| 封装 | 自研 MP4（fragmented `moof`/`mdat` + faststart 临时 mdat 回填 `stco`，>4GiB 使用 `co64` + largesize `mdat`）；自研 MKV（EBML、Cluster/SimpleBlock、Cues、实时回写 Duration、PCM 音轨）；PTS 归并 `Interleaver`；分段；标题/软件版本元数据；写入失败/磁盘满传播 | ffprobe/ffmpeg 零错误解码通过（fragmented/faststart MP4、MKV 视频 + 2 PCM 轨）；`co64` 分支有单测、>4GiB 实文件未端到端验证；kill -9 100 次结果见 `reports/kill9_100.txt` |
| 引擎 | Idle/Recording/Paused/Stopping/Error 状态机；capture/encode/audio/mux 独立线程；有界通道；暂停恢复时间轴；分段；错误 finalize；重复 stop 幂等；多实例隔离；资源计数；诊断导出（脱敏） | 9 项引擎集成测试通过（含 3 次重启 × 100 次暂停/恢复、故障注入、disk-full、诊断脱敏） |
| 截屏与图片编码 | 单帧截屏复用采集/归一化/旋转/tone-map 路径；自研 PNG（LZ77 + 固定 Huffman DEFLATE、Adler-32、CRC-32、5 种扫描行滤波器）、Baseline JPEG（YCbCr 4:4:4、标准量化/Huffman 表、quality 1..=100）、24-bit BMP（bottom-up BGR、4 字节对齐）；CLI/GUI/C ABI/Python 入口 | 单元 9 项 + 截图集成 4 项 + FFI 截图 2 项通过；开源验证：PIL 成功解码三种格式（BMP 与 PNG 逐像素一致、JPEG 平均绝对误差 0.86/255）；Linux X11 `:99` 真实 1920×1080 PNG 截屏；Windows CI `--smoke-screenshot` 与 `screenshot --source primary`。**未实现**：贴图、滚动长截图、OCR、云分享、截图历史管理 |
| 截图标注引擎 | 零依赖自研光栅化：矩形/椭圆（抗锯齿描边或填充）、直线/箭头（距离场抗锯齿 + 4×4 超采样箭头）、文字（ASCII 内置矢量笔画字体，缩放 1..=16；非 ASCII 走系统 FreeType（Linux/macOS 动态加载）或 Win32 GDI 字体，输入校验仅拒绝控制字符）、序号圆标、马赛克、半透明高亮、纯色遮盖；输入裁剪、无效参数/缺少字体显式报错；`AnnotationEditor` 线性撤销/重做；按命令顺序分层渲染 | 5 项标注单元测试 + 标注集成/FFI 测试通过；PIL 解码校验全原语示例图；Linux/Windows CI 英文与中文标注 CLI 冒烟（Linux 需系统字体，Windows 用 GDI）；本机实测中文标注 PNG 渲染清晰；**未实现**：交互式 GUI 标注画布与鼠标拖拽、彩色 emoji 字体、裁剪/贴纸/图层重排、截图历史与云端分享 |
| CLI / FFI | `rsre` CLI；`include/rsre.h` C ABI（配置、启停、暂停恢复、指标/事件 JSON 轮询、摘要、诊断导出、截图、标注截图）；Python ctypes 绑定 | CLI/C/Python 实测通过 |
| 基准 | `rsre-bench` release 基准；`scripts/chaos_kill9.sh`、`scripts/soak_test.sh`、`scripts/ci.sh` | 数据见 `reports/` 与 [docs/performance-report.md](docs/performance-report.md) |

## 仓库结构

```
Cargo.toml / Cargo.lock   零第三方依赖（Cargo.lock 只有 rsre 自身）
LICENSE-MIT / LICENSE-APACHE   MIT 与 Apache-2.0 许可证全文
CONTRIBUTING.md / CODE_OF_CONDUCT.md / SECURITY.md   贡献指南、行为准则、安全披露流程
.github/                  CI/Release 工作流、Issue/PR 模板、Dependabot
src/
  frame.rs time.rs config.rs error.rs telemetry.rs   公共契约、统一时钟、配置/校验、错误码、指标/事件/日志
  convert.rs normalizer.rs router.rs                 像素转换、归一化、背压路由
  image/{mod,deflate,png,jpeg,bmp}.rs               自研图片编码器（PNG / Baseline JPEG / BMP）
  annotate.rs                                        自研截图标注引擎（光栅化、矢量字体、撤销/重做）
  screenshot.rs                                      单帧截屏与标注截屏入口（CLI/FFI/GUI 共用）
  capture/{mod,synthetic,x11,windows}.rs             采集后端（X11 手写协议客户端；Windows GDI）
  encode/{mod,h264,h264_cavlc,bitstream}.rs          自研 H.264 Baseline 编码器与码流工具
  audio/{mod,pcm,synthetic,alsa,wasapi}.rs           音频契约、PCM 处理、合成源、ALSA 动态加载、Windows WASAPI
  mux/{mod,mp4,mkv}.rs                               封装器（MP4/MKV）、Interleaver、输出 sink
  engine.rs                                          多线程引擎、生命周期、分段、诊断
  ffi.rs                                             C ABI（feature = "ffi"，默认开启）
  bin/{rsre,rsre_bench,rsre_gui}.rs                  CLI、基准程序、Windows 原生 GUI 录屏器
include/rsre.h                                       C 头文件
scripts/windows/                                     Windows 双击录制脚本与便携包说明
examples/                                            C、Python、桌面 GUI、多显示器、分段示例
tests/                                               h264_ffmpeg、mux_ffmpeg、engine_recording、screenshot（含标注）、ffi、x11_capture、properties、robustness
scripts/                                             ci.sh、chaos_kill9.sh、soak_test.sh、perf_gate.py
docs/                                                架构、错误码、用户指南、兼容矩阵、性能、安全与许可、PRD 逐项核对、CHANGELOG
reports/                                             实测输出（基准 JSON、kill-9、soak）
```

## 文档

- [架构说明](docs/architecture.md)
- [错误码与事件](docs/error-codes.md)
- [用户指南](docs/user-guide.md)
- [兼容性矩阵](docs/compatibility-matrix.md)
- [性能报告](docs/performance-report.md)
- [安全与许可证报告](docs/security-and-license.md)
- [PRD 逐项核对](docs/PRD-compliance.md)
- [CHANGELOG](docs/CHANGELOG.md)
- [贡献指南](CONTRIBUTING.md)
- [安全披露](SECURITY.md)
- Rust API：`cargo doc --no-deps --all-features --open`

## 构建与测试

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features
cargo test                    # 单元 69 + 集成 34（engine 9、screenshot 4、ffi 5、h264_ffmpeg 2、mux_ffmpeg 3、x11 2、properties 5、robustness 4）
scripts/ci.sh                 # 本地 CI：fmt、Clippy、Rustdoc、特性矩阵、debug 测试、release 构建、C/Python 冒烟
scripts/chaos_kill9.sh 100    # 100 次 kill -9 后 ffmpeg 解码校验
scripts/soak_test.sh 90       # 90 秒音视频 + 诊断包采样（非 8 小时门禁）
./target/release/rsre-bench --out reports/performance.json
python3 scripts/perf_gate.py reports/performance_baseline.json reports/performance.json  # >5% 退化返回非零
```

## 许可

本仓库原创代码按 `MIT OR Apache-2.0` 双许可发布，全文见 [LICENSE-MIT](LICENSE-MIT) 与 [LICENSE-APACHE](LICENSE-APACHE)。详见 [安全与许可证报告](docs/security-and-license.md)。参与贡献前请阅读 [CONTRIBUTING.md](CONTRIBUTING.md) 与 [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md)；安全问题请按 [SECURITY.md](SECURITY.md) 私下披露。
