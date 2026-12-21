# 兼容性矩阵（实测口径）

> 图例：✅ 已实现并在本环境验证；🟡 已实现/部分实现但本环境无法完整验证或未达目标；❌ 未实现；— 不适用。

## 1. OS × 架构 × 捕获后端

| OS / 架构 | 捕获后端 | 状态 | 验证记录 |
|---|---|---|---|
| Ubuntu 22.04 x86_64（内核 6.6.95，Xvfb `:99.0` 1920×1080 + Openbox + Chromium 窗口） | X11 手写协议（RandR 1.5、GetImage、软件光标、tile 脏区） | ✅ 显示器/区域/窗口 | `tests/x11_capture.rs` 2 项通过；`rsre displays/windows` 真实枚举；CLI `--source primary` 录制 1920×1080，ffmpeg 解码零错误；`examples/multi_monitor` 录制 `display:0` 通过 |
| Ubuntu 22.04 x86_64 | 合成后端 `SyntheticBackend` | ✅ | 单元、引擎 9 项、CLI、FFI、C、Python、soak、kill-9 全部基于此或混用 |
| Linux Wayland | PipeWire Portal | ❌ | 未实现；`WAYLAND_DISPLAY` 下无采集路径 |
| Windows x86_64 | GDI 多显示器/虚拟桌面区域/`PrintWindow` 优先窗口采集 + 软件光标合成 + 原生 Win32 GUI + GDI 中文标注字体（DXGI/WGC、窗口尺寸变化重建编码器、WASAPI 指定设备、AAC/MP4 音频未实现） | 🟡 | GitHub Actions `windows-latest` 执行 release 构建、库测试、合成源录制、真实 `record --source primary` GDI 捕获、`rsre.exe displays`、`rsre.exe screenshot --source primary`、英文/中文标注冒烟、`rsre-gui.exe --smoke`、隐藏 `--smoke-record` 与 `--smoke-screenshot`；多屏/光标/PrintWindow/WASAPI 实机仍待人工验证 |
| macOS 12+ Apple Silicon/Intel | 原生 ScreenCaptureKit 未实现；合成后端可用 | 🟡 | 代码按平台条件编译，GitHub Actions `macos-15` 执行 release 构建、严格 Clippy、完整测试与合成源录制；原生采集请求返回 `BACKEND_UNSUPPORTED` |
| Linux ARM64 | X11 | 🟡 | 代码无 x86 专用指令/内联汇编，但未在 ARM64 构建或实机验证 |
| 无 GPU 环境 | 纯 CPU 采集/编码 | ✅ | 本机无 `/dev/dri`，全部路径纯 CPU 运行（含 X11 软件路径） |

## 2. 编码器 × 容器 × 音频

| 视频编码 | 实现 | 状态 | 验证 |
|---|---|---|---|
| H.264 Baseline 8-bit 4:2:0 软件（自研 `rsre-native-h264-baseline`） | Intra16x16 帧内预测关键帧 + P 帧运动搜索/补偿 + 残差 CAVLC | ✅ 可编码并经 FFmpeg 解码；🟡 性能/码率未达 1080p60/8Mbps 目标 | `tests/h264_ffmpeg.rs`、`tests/mux_ffmpeg.rs`、`tests/engine_recording.rs`、CLI/X11 实采；1080p60 未达（见性能报告） |
| H.264 Main / High | — | ❌ | `create_video_encoder` 返回 `ENCODER_UNSUPPORTED` |
| HEVC / H.265 | — | ❌ | 同上（未实现） |
| AV1 | — | ❌ | 同上（未实现） |
| NVENC / VideoToolbox / VAAPI / Intel QSV / AMD AMF | — | ❌ | 无硬件编码后端，无回退阶梯（纯软件自研是唯一路径） |
| openh264 / rav1e | — | ❌（故意不引入：与“核心零第三方依赖/绝对自研”约束冲突；未提供第三方后端） | — |

| 容器 | 视频 | 音频（PCM S16LE） | 状态/验证 |
|---|---|---|---|
| MP4 fragmented | ✅ | ❌（返回 `MUX_UNSUPPORTED`） | ffprobe/ffmpeg 零错误；多 `moof`；kill -9 100/100 可播放 |
| MP4 faststart | ✅（`stco`；>4GiB 使用 `co64` + largesize `mdat`，co64 分支有单测） | ❌ | `moov` 位于 `mdat` 前，ffmpeg 可播；>4GiB 未实际构造文件端到端验证 |
| MKV（EBML/Matroska v2） | ✅ | ✅ 1–2 条 PCM 轨（混音或独立 track 2/3） | `tests/mux_ffmpeg.rs`、引擎集成测试、soak 90s（3 streams：h264 + 2×pcm_s16le 48k stereo）均 ffmpeg 零错误；Cues 写入，Seek 行为未用播放器人工验证 |
| WebM | ❌ | ❌ | 启动返回 `MUX_UNSUPPORTED` |
| AAC / Opus 音频 | — | ❌ | 配置解析保留枚举，`compatibility_error`/`MuxerConfig::validate` 拒绝 |

## 3. 平台功能矩阵

| 功能 | Linux X11 | 合成后端 | 其他平台 |
|---|---|---|---|
| 主显示器/指定显示器 | ✅ | — | ❌ |
| 多显示器枚举（RandR） | ✅ 枚举逻辑；本机仅 1 屏，多屏并行未验证 | — | ❌ |
| 窗口捕获（按 `_NET_CLIENT_LIST` id） | ✅ 已测 Chromium 窗口；不可见/销毁时错误收尾 | — | ❌ |
| 区域捕获（显示器坐标） | ✅ 已测 `0,0,rw,rh` | — | ❌ |
| 光标可见/隐藏（软件合成） | ✅ 实现；单测/集成覆盖合成与隐藏；未做视觉人工检查 | — | ❌ |
| 脏区元数据（软件 tile 比较） | ✅ 实现并有单测 `software_dirty_rects_finds_only_changed_region`，X11 帧携带 | ✅ 合成帧自带变化矩形 | ❌ |
| 运行时能力查询 | ✅ `CaptureCapabilities` / `rsre capabilities` | ✅ | ❌ |
| 1–120fps 配置 | 🟡 范围可配；实测 10/15/20fps；120fps 未实测 | 🟡 同上 | ❌ |
| HDR10/HLG 捕获 | ❌ X11 仅 8-bit BGRA | ❌ | ❌ |
| HDR→SDR 转换（P010 输入） | — | 🟡 `p010_to_nv12`/tone-map 路径有单元测试（limited range/SDR），无真实 HDR 素材 | ❌ |
| 设备丢失/权限撤销故障注入 | — | ✅ `DeviceLostAt`/`PermissionRevokedAt` | ❌ |
| 热插拔自动恢复/动态重建编码器 | ❌ | ❌ | ❌ |
| 单帧截屏（PNG/JPEG/BMP 自研编码） | ✅ `rsre screenshot`（X11 真实主屏 1920×1080 PNG + 合成源三格式）；CLI/C/Python 均已冒烟 | ✅ 三格式与 PIL 解码校验（BMP 与 PNG 逐像素一致） | 🟡 Windows：GDI + GUI 按钮 + CI `--smoke-screenshot` 冒烟；macOS：合成源截屏可运行，原生 ScreenCaptureKit 未实现 |
| 截图标注引擎（几何/箭头/ASCII 内置矢量文字 + 中文系统字体/序号/马赛克/高亮/遮盖） | ✅ `src/annotate.rs`；`rsre annotate` + C ABI + Python；单元/集成测试与 CI 冒烟 | ✅ 合成源标注输出 PIL 解码校验 | ✅ 同一 Rust 核心随三平台构建；Windows/macOS CI 运行 `rsre annotate` 冒烟 |
| 交互式标注 GUI、裁剪/贴纸/图层重排、滚动长截图/OCR/历史管理、彩色 emoji | ❌ | ❌ | ❌ |

## 4. 音频后端

| 音源 | 状态 | 验证 |
|---|---|---|
| 合成双音源（440Hz 系统 / 660Hz 麦克风，可独立轨） | ✅ | 单测 + 引擎/CLI/soak；`audio_samples`、采样计数 PTS 单测 |
| 麦克风（Linux ALSA `libasound.so.2` 动态加载，S16LE） | 🟡 仅 Linux 编译；本机无 `/dev/snd`，未能实机采集验证；macOS 返回 `AUDIO_UNAVAILABLE`（Windows 走 WASAPI） | `tests/robustness.rs` 仅覆盖无设备/安全路径；真实采集未验证 |
| 系统音频（Linux PulseAudio/PipeWire monitor） | ❌ | 返回 `AUDIO_UNAVAILABLE` |
| Windows WASAPI（系统回环 + 麦克风，默认或指定端点，多声道掩码下混 stereo/mono，PCM S16LE in MKV） | 🟡 纯 COM FFI 已实现并通过交叉编译、格式/5.1/7.1 下混单测与 Windows CI `audio-devices` 枚举冒烟；CI runner 无真实音频端点，实际声卡采集与指定端点录制未验证 | `src/audio/wasapi.rs` 解码与下混单测；GUI/CLI 音频路径依赖真实设备实测 |
| macOS ScreenCaptureKit audio | ❌ | 未实现；macOS 麦克风/系统音频请求返回 `AUDIO_UNAVAILABLE` |
| 重采样/通道转换/混音/削波 | ✅ | 单元 + 随机属性测试 |
| 1024-tap 鲁棒 NLMS AEC | 🟡 48kHz/600 样本延迟收敛 >12dB，双讲近端语音保持；无真实声学/设备验证 | `audio::pcm::tests::aec_*` |
| H.264 in-loop 去块滤波 | ✅ IDR/P 帧重建逐像素匹配 FFmpeg 解码 | `src/encode/h264.rs::deblocking_matches_ffmpeg_reconstruction` |
| 设备丢失自动恢复 | ❌ | ALSA 读失败返回错误（安全失败），不自动重连 |

## 5. 工具链 / 架构 / 构建

| 项 | 状态 |
|---|---|
| Rust stable（实测 1.100.1，2026-11-25 构建） | ✅ |
| MSRV 1.80（`Cargo.toml` `rust-version`） | ✅ CI `msrv` 任务用 Rust 1.80.0 执行 `cargo check --all-targets --all-features` |
| `x86_64-unknown-linux-gnu` | ✅ 实测 |
| ARM64 | ❌ 未构建/未验证 |
| `cargo check --all-targets --no-default-features` | ✅ 可编译且无警告；`x11/h264/mp4/mkv/ffi` 均实际条件编译，单特性构建与单元测试通过（CI 矩阵）；关闭模块时工厂返回明确错误 |
| 默认构建第三方依赖数 | 0（图片编码器同样零第三方依赖，不链接 libpng/libjpeg） |
| Release 产物大小（未 strip，含 debug=1） | `rsre` 8,406,224 B；`librsre.so` 7,989,960 B；`rsre-bench` 7,662,416 B |
| 测试矩阵覆盖 | Linux x86_64、Windows x86_64（GDI/WASAPI 编译与 GUI/GDI 冒烟）、macOS arm64（合成源冒烟）已由 CI 覆盖；真实硬件与非 arm64 组合未覆盖 |

## 6. 播放器/探测工具兼容性（测试 oracle）

| 工具 | 版本 | 结果 |
|---|---|---|
| FFmpeg / ffprobe | 4.4.2-0ubuntu0.22.04.1 | 生成的 fragmented MP4、faststart MP4、MKV（视频 / 视频+2 PCM 轨）、kill -9 残留文件全部零 stderr 解码通过；ffprobe 识别 h264/pcm_s16le、宽高、帧数、标题 |
| Pillow (PIL) | 10.4.0（仅测试 oracle，不在引擎依赖内） | 自研编码器输出的 PNG/JPEG/BMP 全部成功解码；BMP 与 PNG 逐像素一致（MAE 0），JPEG quality=90 在合成 320×180 渐变图上平均绝对误差 0.86/255、最大 16 |
| VLC / mpv / QuickTime / Windows Media Player | — | ❌ 未人工验证（PRD MUX-002 “主流播放器可播放”仅由 FFmpeg 解码佐证，不足以宣称全部播放器通过） |
