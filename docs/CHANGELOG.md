# Changelog

本文件记录 rsre 的公共 API 与可观察行为变化。格式参考 Keep a Changelog，版本遵循 SemVer（当前为 0.y，破坏性变更前会在此说明）。

## [0.6.0] - 2026-12-22

### Added

- WASAPI 指定端点选择：`IMMDeviceEnumerator::EnumAudioEndpoints`/`IMMDeviceCollection`/`IMMDevice::GetId` 枚举活动端点；`AudioCaptureConfig.device`（`system_device`/`microphone_device`）支持端点 ID（大小写不敏感）或 1-based 序号，找不到时返回明确 `AUDIO_UNAVAILABLE`。
- CLI 新增 `rsre audio-devices [system|microphone]` 与录制参数 `--system-device`/`--microphone-device`；Windows CI 增加枚举冒烟。
- 文档同步指定设备能力与“真实声卡仍未实机验证”的限制。

### Changed

- 版本号 `0.5.0` → `0.6.0`。

## [0.5.0] - 2026-12-22

### Added

- H.264 规范 in-loop 去块滤波（`src/encode/h264_deblock.rs`）：按 8×8 边界强度计算对 IDR 与 P 帧重建图执行 luma 4 条边/色度宏块边与内部边滤波；切片头启用去块并写入 alpha/beta 偏移；P 帧记录每 4×4 块非零标志与相邻 MV 差推导 bS。新增单测用 128×96 两帧（IDR+P）经 FFmpeg 解码 rawvideo yuv420p，与编码器重建帧逐像素 0 差异。
- `EchoCanceller` 升级为每声道 1024-tap 鲁棒 NLMS：每声道独立权重、预热窗、基于误差/预测比的双讲步长抑制、权重泄漏与限幅；新增 48 kHz / 600 样本延迟收敛（衰减 >12 dB）与双讲近端语音保持单测；引擎默认 AEC 改用 1024 taps。
- 性能：H.264 去块启用后 release 60 帧 8 Mbps 基准 1080p 90.50 fps、1440p 43.20 fps、4K 29.42 fps，三档平均码率 8.00 Mbps。

### Changed

- AEC 内层采用滞后 8 样本块更新（预测仍逐样本使用完整 1024-tap 滤波），保证 2 vCPU 调试/CI 构建实时余量；仍为线性自适应滤波，无显式延迟估计/非线性残余回声抑制，未做真实声学验证。
- 文档同步 0.5.0 能力、性能与剩余缺口；版本号 `0.4.0` → `0.5.0`。

## [0.4.0] - 2026-12-22

### Added

- Windows 采集补齐（仍为 GDI，未引入 DXGI/WGC）：`EnumDisplayMonitors`/`GetMonitorInfoW` 枚举多显示器并主屏优先排序，`open` 支持 `PrimaryDisplay`/`Display{id}`/`Region` 按虚拟桌面或指定显示器校验，`Window` 使用完整窗口矩形；显示器拓扑变化检测返回 `DeviceLost`；窗口采集优先 `PrintWindow(PW_RENDERFULLCONTENT)`，失败回退 `PrintWindow(0)`/`BitBlt`；`CursorMode::Visible` 通过 `GetCursorInfo`/`GetIconInfo`/`DrawIconEx` 合成软件光标。
- WASAPI 多声道下混：解析 `WAVEFORMATEXTENSIBLE.channel_mask`（非扩展格式给默认掩码），按 FL/FR/FC/LFE/BL/BR/SL/SR 权重以 f32 下混到 stereo/mono；修复单声道增益；新增 5.1/7.1 单元测试（Windows cfg）。
- ALSA 非阻塞采集：`snd_pcm_open` 使用 `SND_PCM_NONBLOCK`，`readi` 返回 `-EAGAIN` 时返回 `Ok(None)`，避免静音/挂起时阻塞导致 stop 超时遗留线程。
- 中文标注文字：新增 `src/unicode_font.rs`；Linux/macOS 通过 `dlopen/dlsym` 动态加载系统 FreeType 2（无第三方 crate；`RSRE_FONT_PATH` 或 `--font PATH` 指定字体），Windows 使用 Win32 GDI 系统字体（Microsoft YaHei UI/SimSun）；缺字、彩色 emoji、缺库/缺字体显式返回 `InvalidConfig`；`ScreenshotOptions` 新增 `font_path: Option<String>`（不再实现 `Copy`），CLI 新增 `--font PATH`。
- H.264 码率约束：新增帧目标预算、码率债务与高 QP 跳宏块；场景切换检测改为比较相邻源帧；运动补偿 MV/色度采样越界 clamp 修复 `P_Skip` 越界 panic。
- 文档：新增 `docs/REVIEW-RESPONSE-2026-12.md` 逐项回应外部评审；README/安全许可/用户指南/兼容矩阵/Windows 说明/PRD 核对同步更新。
- CI：Linux 安装 `fonts-wqy-zenhei` 并运行中文标注冒烟；Windows 运行 GDI 中文标注冒烟。

### Changed

- H.264 60 帧 8 Mbps 高熵合成基准（2 vCPU VM）：1080p 70.34 fps、1440p 32.82 fps、4K 22.42 fps，三档平均码率均 8.00 Mbps（修复前 42.13/22.24/182.55 Mbps）。高熵内容下通过跳过残差宏块满足预算，画质取舍如实披露，真实桌面画质未验证。
- 版本号 `0.3.0` → `0.4.0`。

## [0.3.0] - 2026-12-22

### Added

- 完全自研截图标注引擎 `src/annotate.rs`（零第三方依赖）：矩形/椭圆（抗锯齿描边或填充）、直线/箭头（距离场抗锯齿 + 4×4 超采样三角箭头）、文字（内置 ASCII 矢量笔画字体，scale 1..=16）、序号圆标、马赛克（分块均值）、半透明高亮与纯色遮盖；所有绘制裁剪到图像边界，参数在渲染前完整校验，非 ASCII 文本与非法规格返回 `InvalidConfig`。
- `AnnotationEditor` 文档模型（添加、线性撤销/重做、尺寸匹配校验）与 `render_annotations` / `Annotation::parse` 公共 Rust API。
- 标注接入全部入口：CLI 新增 `rsre annotate`（要求至少一个 `--op`），`rsre screenshot` 也支持重复 `--op`；C ABI 新增 `rsre_annotate_screenshot`（按行解析 ops，复用线程局部摘要）；Python 新增 `annotate_screenshot`；`examples/c/screenshot.c` 支持追加标注参数；`save_annotated_screenshot` 纳入摘要 JSON 的 `annotations` 字段。
- 标注测试：4 项单元测试 + 1 项集成测试 + 1 项 FFI 测试；Python/C/CLI 与 Windows/macOS CI 标注冒烟；PIL 解码验证全原语示例截图。
- 文档：README、用户指南、PRD 附加能力、兼容矩阵、安全与许可、Windows 说明同步更新（如实标注：交互式 GUI 标注画布、中文/emoji 字体、裁剪/贴纸/图层重排、滚动长截图、OCR、历史管理仍未实现）。

## [0.2.0] - 2026-12-21

### Added

- 完全自研截屏子系统（零第三方依赖）：`src/screenshot.rs` 单帧截屏入口；`src/image/{mod,deflate,png,jpeg,bmp}.rs` 自研 LZ77+固定 Huffman DEFLATE/zlib、Adler-32/CRC-32、PNG（5 种扫描行滤波器）、Baseline JPEG（YCbCr 4:4:4、标准量化/Huffman 表、quality 1..=100）与 24-bit BMP 编码器；支持 BGRA8 正/负 stride、旋转与 tone-map 归一化路径，尺寸/缓冲区/质量参数完整校验。
- 截屏入口接入：CLI `rsre screenshot`（`--source/--display/--cursor/--timeout-ms/--jpeg-quality/-o`）；C ABI `rsre_screenshot` + `rsre_screenshot_last_summary_json`（`include/rsre.h`）；Python `take_screenshot` / `screenshot_synthetic`；`examples/c/screenshot.c`；Windows 原生 GUI「截屏 PNG/JPEG/BMP」按钮（按当前来源截屏，保存对话框，录制中可用）与 `--smoke-screenshot` 冒烟模式。
- 截屏验证：单元 9 + `tests/screenshot.rs` 3 + `tests/ffi.rs` 1 项；PIL 10.4 解码校验（BMP 与 PNG 逐像素一致，JPEG quality=90 平均绝对误差 0.86/255）；Linux X11 `:99` 真实 1920×1080 PNG；GitHub Actions Linux/Windows/macOS 冒烟与发布工作流同步覆盖。
- 原生 Win32 GUI 录屏器 `rsre-gui.exe`（`src/bin/rsre_gui.rs`，零第三方 crate）：主显示器/区域/指定窗口来源、FPS 1..=120、可选自动停止时长、MP4/MKV、音频模式选择、保存对话框与打开目录、开始/暂停/恢复/停止、实时时长/FPS/帧数/丢帧/字节指标；提供 `--smoke` 与隐藏窗口 `--smoke-record` 冒烟模式，Windows CI 已通过 GUI 真实 GDI 录制 1 秒 MP4。
- Windows WASAPI 音频采集（`src/audio/wasapi.rs`，纯 COM FFI）：共享模式默认输出端点回环（`system`）与默认输入端点（`microphone`），支持 PCM 16/24/32-bit 与 IEEE float32 混音格式解码为 S16LE，接入 `AudioMode::System/Microphone/SystemAndMicrophone`（PCM S16LE 写入 MKV）；仅默认端点，真实声卡采集未在 CI 验证。
- Windows 便携包新增 `start-recorder.bat` 与 `rsre-gui.exe`；README/兼容矩阵描述 GUI 与 WASAPI 能力边界。

- 场景切换强制 IDR：H.264 编码器每帧在 4×4 亮度采样网格上检测大范围突变（>35% 采样点变化超过 24），命中时把本帧提升为 IDR，避免切换窗口等硬切场景按旧参考帧编码导致持续块效应/拖影；新增 FFmpeg 解码回归测试（`tests/h264_ffmpeg.rs::hard_scene_cut_triggers_idr_and_decodes_cleanly`）。
- GUI 重绘防闪烁：主窗口增加 `WS_CLIPCHILDREN`，子控件增加 `WS_CLIPSIBLINGS`，避免窗口失焦/恢复时父窗口背景擦除覆盖控件造成闪烁残影。
- Windows 窗口源几何跟踪：每次取帧重新查询目标窗口矩形，窗口移动时跟随新位置；窗口最小化/关闭/移出主屏或尺寸变化时返回明确错误并提示停止重录，不再静默录制过期矩形。

- 开源工程化：补充 `CONTRIBUTING.md`、`SECURITY.md`、`CODE_OF_CONDUCT.md`、Issue/PR 模板、`.editorconfig` 与 Dependabot 配置；CI 新增严格 Clippy（Linux/Windows/macOS）、Rustdoc `-D warnings`、MSRV 1.80 检查与完整跨平台测试；修正 `Cargo.toml` 仓库元数据与多处过时文档/限制描述。
- CI/发布工程化：新增 `.github/workflows/release.yml` 与零标准库依赖打包脚本 `scripts/package_release.py`（tag `v*` 触发三平台预发布包）；Windows/macOS 完整测试安装 FFmpeg oracle；测试对 FFmpeg 4.4/8/9 兼容，并使用 `ffprobe -show_frames` 做不经过输出封装器的完整解码检查，避免空封装器粗粒度时基对真实抖动 PTS 误报重复 DTS；`macos-15` 固定运行器。
- clippy 全量清理：修复手写循环/冗余实现/FFI C ABI 指针契约标注等告警，`cargo clippy --all-targets --all-features -- -D warnings` 在 Linux 与 Windows 目标通过。

### Changed

- Windows 原生 GDI 捕获后端 `capture/windows.rs`（零第三方 crate，纯 Win32 FFI）：`GetDC` + `CreateDIBSection`(top-down 32bpp BGRA) + `BitBlt(SRCCOPY|CAPTUREBLT)`，支持主显示器、区域与主屏内顶层窗口矩形，`EnumWindows` 枚举窗口，DPI 感知，分辨率变化提示重启；不支持多显示器、硬件光标与 DXGI/WGC；音频由 WASAPI 仅默认端点支持（PCM S16LE/MKV）。
- Windows 便携录制包：`scripts/windows/record-screen.bat`（双击录制主屏到 `rsre-recording.mp4`）与 `WINDOWS-README.txt`；GitHub Actions 的 `rsre-windows-x86_64` artifact 直接包含 `rsre.exe`、`rsre-bench.exe`、`rsre.dll/.lib`、`rsre.h` 与上述脚本。
- 三平台 CI 完成并验证：run `50620303298`（commit `862b67a`）Ubuntu/Windows/macOS 全部 success；Windows 在 `windows-latest` 上真实执行 `rsre.exe displays` 与 `rsre.exe record --source primary`，非空 MP4 冒烟通过。

### Changed

- 自研 H.264 Baseline 编码器升级：IDR 由 `I_PCM` 改为全 `I_Intra16x16` 帧内预测 + 4×4 整数 DCT/Hadamard 变换编码 + CAVLC（luma V/H/DC、色度 DC/H/V 预测；修复 luma DC 反量化缩放、IDCT 输出转置、色度 DC 4×4 象限预测三处 bug，编码器内部重建与 FFmpeg 解码逐字节一致）；P 帧加入多尺度整数像素运动搜索、`P_L0_16x16` 显式 MV、亮度/色度运动补偿与参考帧重建。
- MP4 faststart 支持 >4GiB：chunk 偏移超过 32 位时写 `co64`，`mdat` 超过 32 位时写 largesize 头（size=1 + 64-bit size）；新增 `co64` 单元测试（>4GiB 实文件端到端播放未实测）。
- 1 秒 60 帧编码基准（2 vCPU VM，合成高熵图案）：1080p 27.83 fps、1440p 19.10 fps、4K 7.34 fps（首帧体积由约 3.1MB 降至 75KB）。
- 新增 `LICENSE-MIT` 与 `LICENSE-APACHE` 全文；清理 `BitWriter` 未使用的 `align_zero`/`write_bytes`。
- 编码器性能/码控优化：x86_64 SSE2 `sad16_row`（非 x86_64 标量回退）、候选 MV 去重与 SAD best-so-far 提前终止、按 bits-per-pixel 估算初始 QP、QP 反馈快速收敛并放宽上限到 51。
- 实现真正的 feature 裁剪：`x11`（仅 Linux 且启用特性时编译）、`h264`（`bitstream`/`h264`/`h264_cavlc` 与编码器工厂）、`mp4`/`mkv`（封装模块与工厂）、`ffi`；关闭时对应工厂返回明确 `*_UNSUPPORTED` 错误而非编译失败或静默不可用，并补充禁用路径单测。`scripts/ci.sh` 增加 `--no-default-features` 与五个单特性组合的 `cargo check --all-targets`、`cargo test --lib`。
- 跨平台构建支持：`audio::alsa` 仅在 Linux 编译，Windows/macOS 麦克风请求返回 `AUDIO_UNAVAILABLE`；CLI 非 Unix 信号模块不再产生死代码；GitHub Actions 扩展为 Ubuntu/Windows/macOS 三平台 release 构建、库测试、合成源录制冒烟与产物上传（原生屏幕捕获仍仅 Linux X11）。
- 修复 `rsre-bench` 的 `avg_bitrate_mbps` 计算：此前误用编码墙钟时间作分母，现改为 `frames / fps` 媒体时长；`output_bytes` 不变，1080p/1440p/4K 实际为 42.13/22.24/182.55 Mbps。
- 音画漂移指标修正：`Metrics::record_av_pts` 用“对方最新 PTS + 距上次发包的实际耗时”估算同一时刻的流时间轴位置（>200ms 停顿不做外推），避免把音视频包周期相位差误算为同步漂移；90s soak P95 由 49.94ms 降至 9.83ms。
- 最新基准（2 vCPU VM）：1080p 31.00 fps、1440p 20.92 fps、4K 8.00 fps；修复 `rsre-bench` 码率口径后（媒体时长 1s），高熵图案实测码率 42.13 / 22.24 / 182.55 Mbps（旧版用编码墙钟时间作分母，所有旧码率数字作废）。

### Remaining Gaps（仍未达标/未实现）

- 编码吞吐仍远未达 1080p60/1440p60/4K60（31.00/20.92/8.00 fps）；高熵图案按媒体时长实测码率 42.13/22.24/182.55 Mbps，三档均远高于 8 Mbps 目标；无 B 帧/去块/子宏块划分；码控仍为帧级 QP 反馈，QP=51 仍无法压低高熵噪声，需要块级码率分配/跳编码。
- Windows DXGI/WGC/多屏/硬件光标/WASAPI 指定设备与真实音频实录、macOS/Wayland 原生捕获与音频、Linux 系统音频回环、GPU/硬件编码、AAC/Opus/WebM、运行中分辨率变化重建、热插拔恢复、8h 长稳、独立安全评审、模糊测试、自动性能回归门禁仍未完成；`cargo crate-type` 仍始终生成 cdylib/staticlib（关闭 `ffi` 只是不编译 FFI 导出模块）。

## [0.1.0] - 2026-12-20

首个参考实现。**范围声明：部分实现 PRD，不可视为 PRD 全部功能/门禁通过**；逐项状态见 `docs/PRD-compliance.md`。

### Added

- 公共契约：`NormalizedFrame` / `RawFrame` / `FrameFormat`（BGRA8、NV12、P010）/ `ColorMetadata`、`MediaClock` / `SystemClock` / `SyntheticClock`、`EncodedPacket` / `VideoEncoder`、`AudioCapture` / `AudioChunk` / `EncodedAudioPacket`、`Muxer` / `MuxPacket` / `MuxerConfig`、`EngineConfig`、`RsreError` / `ErrorCode`（24 个稳定错误码）、`Event` / `EventBus` / `Metrics` / `MetricsSnapshot`。
- 捕获：合成后端（确定性、可注入时钟与故障）；Linux X11 手写协议后端（主/指定显示器、窗口、区域、RandR 显示器枚举、软件光标合成、软件 tile 脏区、Xauthority）。
- 归一化与转换：BGRA8↔NV12↔P010、0/90/180/270 旋转、正/负 stride、seq 分配、P010→NV12 tone-map 路径。
- 路由：有界队列；DropOldest / CoalesceDirty / Backpressure；过期帧丢弃；持续过载信号与引擎降帧；队列/丢弃/合并指标。
- 自研 H.264 Baseline 编码器：I_PCM 关键帧、P 帧零运动矢量残差、CAVLC、整数 DCT/Hadamard、QP 反馈码控、SPS/PPS/avcC、强制 IDR、`submit/poll_packet/flush` 契约。
- 音频：PCM S16LE 打包、采样计数 PTS、通道转换、流式线性重采样、混音削波、NLMS AEC、合成双音源、ALSA `dlopen` 麦克风采集。
- 自研封装：fragmented MP4、faststart MP4（≤4GiB）、MKV（EBML、Cluster/SimpleBlock、Cues、实时 Duration 回写、PCM 视频/多音轨）、Interleaver（`max_interleave_delay`）、分段、标题/软件版本元数据、`FileSink`/`MemorySink` 与 `DiskFull` 传播。
- 多线程引擎：Idle/Recording/Paused/Stopping/Error 状态机；capture/encode/audio/mux 线程；暂停/恢复时间轴；关键帧分段；错误收尾 finalize；`stop()` 1.9s 预算与 `StopTimeout`；重复 stop 幂等；多实例隔离；资源计数；`export_diagnostics` 脱敏诊断包；可注入时钟与捕获工厂。
- CLI `rsre`：`record`（合成/X11、分段、音频、faststart/fragmented、信号暂停恢复、定时停止、日志/诊断）、`displays`、`windows`、`capabilities`、`diagnose`、`--version`。
- 基准 `rsre-bench`：1080p/1440p/4K 编码吞吐与延迟 JSON 输出（`--out`）。
- C ABI（`feature = "ffi"`，默认开启）：`include/rsre.h`、`src/ffi.rs`；Python ctypes 绑定 `examples/python/rsre_ffi.py`；C 示例、桌面 GUI 示例、多显示器示例、分段示例。
- 测试：单元 56、集成 engine 9 / ffi 3 / h264_ffmpeg 2 / mux_ffmpeg 3 / x11_capture 2 / properties 5 / robustness 4（共 84 项在本机通过）；脚本 `scripts/ci.sh`、`scripts/chaos_kill9.sh`、`scripts/soak_test.sh`。
- 文档：`README.md`、`docs/architecture.md`、`docs/error-codes.md`、`docs/user-guide.md`、`docs/compatibility-matrix.md`、`docs/performance-report.md`、`docs/security-and-license.md`、`docs/PRD-compliance.md`；`reports/` 实测产物。

### Known Limitations（本版本明确未实现/未验证）

- 平台：Windows（DXGI/WGC）、macOS（ScreenCaptureKit）、Linux Wayland（PipeWire Portal）捕获未实现；仅在 Ubuntu 22.04 x86_64 X11 验证。
- 编码：HEVC/AV1、H.264 Main/High、硬件编码器（NVENC/VideoToolbox/VAAPI/QSV/AMF）、10-bit/HDR 编码、B 帧、GPU 零拷贝/降级阶梯、低延迟/ROI/多档位未实现；openh264/rav1e 第三方后端未引入（遵守零第三方依赖/自研约束）。
- 容器/音频：WebM、AAC、Opus、MP4 音频、Linux 系统音频回环（PulseAudio/PipeWire monitor）与 macOS 音频未实现；Windows WASAPI 已实现默认输出回环/默认麦克风（仅 PCM S16LE 且需 MKV，真实声卡采集未验证）。
- 功能：真实热插拔恢复、权限撤销自动恢复、运行中分辨率/旋转变化安全重建编码器或分段（当前触发编码器错误并安全收尾）、真实 HDR 捕获未实现。
- 性能/稳定性：1080p60/1440p60/4K60 未达实时（1080p 31.00 fps）；码率控制未达标（高熵合成图案 42.13/22.24/182.55 Mbps）；音画同步 P95 49.94ms 未达 <40ms；8 小时长稳未执行；三平台 CI 已运行但未覆盖真实硬件/全组合；独立安全评审未完成；MSRV 1.80 由 CI MSRV 任务验证。
- 验证缺口：ALSA 实机采集、Tkinter GUI 运行（本机 Xvfb/Tk 自身崩溃）、VLC/mpv 等播放器人工验证、多显示器硬件、真实桌面压缩/性能。
