# 安全、隐私与许可证报告

> 结论先行：**第三方依赖数量为 0**（`Cargo.toml` 无 `[dependencies]`，`Cargo.lock` 仅有根包 `rsre`），不存在第三方 crate 许可证兼容问题。本报告也如实列出运行期系统库、`unsafe` 边界、隐私行为与**未完成的安全评审项**。

## 1. 依赖审计

| 项目 | 审计结果 |
|---|---|
| 第三方 Rust crate | **无**。`Cargo.toml` 仅有 `[package]`、`[lib]`、`[[bin]]`、`[features]`、`[profile.*]`；`Cargo.lock` 仅含 `rsre 0.6.0`。无构建脚本 `build.rs`，无 proc-macro。 |
| 运行时动态库（release `rsre` / `librsre.so` 的 `ldd`） | `libc.so.6`、`libm.so.6`、`libgcc_s.so.1`、`linux-vdso.so.1`、动态链接器；均为系统/编译器运行库。 |
| 运行期可选加载 | `audio::alsa` 在首次配置麦克风源时 `dlopen("libasound.so.2")` + `dlsym` 解析 ALSA 符号；库不存在时返回 `AudioUnavailable`。`unicode_font` 在 Linux/macOS 需要渲染非 ASCII 标注文字时 `dlopen("libfreetype.so.6" / "libfreetype.6.dylib")` 并解析 FreeType 2 符号；不随本项目分发 FreeType 二进制，库/字体缺失或字形缺失时显式返回 `InvalidConfig`。Windows 该路径改用系统 GDI（`gdi32/user32`），不依赖 FreeType。 |
| 测试/脚本外部工具 | `ffmpeg` / `ffprobe` 4.4.2 仅作为测试 oracle 与脚本验证工具（`tests/h264_ffmpeg.rs`、`tests/mux_ffmpeg.rs`、`tests/engine_recording.rs`、`scripts/chaos_kill9.sh`、`scripts/soak_test.sh`），**不在引擎运行链路**；`cc` 用于编译 C 示例；`python3` 用于 FFI 示例。 |
| 自研声明核对 | H.264 编码（`src/encode/*`）、MP4/MKV 封装（`src/mux/*`）、X11 协议客户端（`src/capture/x11.rs`）、ALSA 动态绑定（`src/audio/alsa.rs`）、重采样/混音/NLMS AEC（`src/audio/pcm.rs`）、标注光栅化（`src/annotate.rs`）、引擎/路由/时钟/遥测均为本仓库源码；未复制第三方源码，未链接/封装 OBS、FFmpeg、GStreamer、openh264、rav1e 或任何录屏引擎。H.264 实现参考公开标准码表/公式并可用 FFmpeg 交叉验证（源码中存在标准去量化公式的参考注释；H.264 去块滤波的 alpha/beta/tc0 规范码表与公开标准/FFmpeg 解码结果交叉核对，FFmpeg 仅用于测试 oracle 与公式核对，不参与构建或运行）；**商用前仍需法务对 H.264 专利池授权与 AI 生成代码来源/FFmpeg 相似性做独立核查，本项目未声称已通过**。非 ASCII 标注在 Linux/macOS 运行期调用系统 FreeType（FreeType License / GPLv2 双许可）与系统字体；若再分发时捆绑 FreeType 或字体文件，需附对应许可与版权声明。 |
| 许可证 | 本仓库原创代码：`MIT OR Apache-2.0`（`Cargo.toml` `license` 字段）。无第三方许可证需要分发。 |

**许可证文本**：仓库根目录已附带 `LICENSE-MIT` 与 `LICENSE-APACHE` 全文文件，与 `Cargo.toml` 声明一致。

## 2. 权限模型与最小化

| 能力 | 当前行为 | 权限/隐私说明 |
|---|---|---|
| 屏幕捕获（Windows） | GDI 多显示器枚举与采集、`PrintWindow` 优先的窗口采集、`CursorMode::Visible` 软件光标合成；不提升权限 | 窗口被遮挡时 `PrintWindow` 是否返回窗口自身内容取决于目标程序，失败回退 `BitBlt` 会抓到上层内容；窗口尺寸/显示器拓扑变化时停止录制 |
| 屏幕捕获（Linux X11） | 使用现有 `DISPLAY` 连接与 `~/.Xauthority` cookie；不提升权限、不安装守护进程、不修改系统配置 | X11 传统模型下任何能连接显示服务的客户端均可读取屏幕；无独立授权弹窗（X11 限制）。Wayland 的 Portal 权限流程**未实现** |
| 麦克风 | 仅在 `--audio microphone/system+mic` 时通过 ALSA 打开默认/指定采集设备（`S16_LE`，由配置决定采样率/声道） | 不访问摄像头、定位、通讯录等无关资源；无设备时安全失败 |
| 系统音频回环 | Windows：WASAPI 共享模式默认或指定输出端点回环已实现（需用户选择音频；`audio-devices` 枚举，设备参数支持 ID/序号）；Linux：**未实现**（返回 `AudioUnavailable`）；macOS：未实现 | Windows 不请求管理员权限；默认输出端点由系统音频服务管理；真实声卡采集未在 CI 验证 |
| Windows 屏幕/窗口/麦克风 | GDI 主屏/区域/顶层窗口矩形采集；WASAPI 默认或指定麦克风；不提升权限；仅在用户启动录制、截屏或枚举窗口时访问 | 窗口采集是主屏截图矩形，被遮挡时会抓到上层内容；无自动恢复；窗口最小化/关闭/尺寸变化时返回明确错误 |
| 截屏与图片编码 | 复用同一采集权限边界，仅写入用户明确指定的输出路径；PNG/JPEG/BMP 编码器完全自研（无 libpng/libjpeg），有尺寸上限 16384×16384 与缓冲区长度校验 | 无贴图/滚动截图/OCR/云上传；覆盖已有文件由 CLI/GUI 保存对话框（覆盖提示）负责；Windows 区域奇数尺寸显式报错而非静默裁剪 |
| 截图标注引擎 | 像素光栅化在内存完成，不访问网络；ASCII 用内置矢量字体；非 ASCII 在 Linux/macOS 运行期 `dlopen` 系统 FreeType 并读取系统字体文件（或 `RSRE_FONT_PATH`/`--font`），在 Windows 用 GDI 系统字体；所有尺寸/缩放/坐标/颜色先校验再渲染，绘制裁剪到图像边界 | 支持中文汉字；彩色 emoji 字体、缺字、缺少 FreeType/字体显式报错；无交互式 GUI 编辑器；标注结果只随用户指定输出文件落盘 |
| 文件写入 | 仅写入用户指定的输出路径、分段路径、日志文件与诊断目录；faststart 临时文件同目录 `.rsre-mdat.tmp`（结束后清理/重命名逻辑见 `mp4.rs`） | 不做目录遍历或后台文件收集 |
| 网络 | **无上传/遥测代码**；全仓库无 HTTP 客户端。唯一网络类型使用是 X11 连接：优先 Unix socket，`DISPLAY` 形如 `host:N` 时用 `TcpStream` 连接 X11 显示服务（本地协议，不是数据上传） | 遥测默认关闭且未实现启用开关 |
| 权限拒绝/撤销 | 合成后端可注入 `PermissionRevokedAt` 触发 `PermissionDenied` 路径；X11 连接失败/断开映射为捕获错误 | 无自动恢复；安全失败并 finalize |

## 3. 日志与诊断脱敏

- 默认 `log_sensitive=false`：`EngineConfig::to_diagnostic_json()` 不输出真实输出路径与窗口标题（替换/省略）；引擎启动日志输出 `output=<redacted>`，不记录窗口标题；`logs.jsonl` 来自内存环形缓冲（最多 2000 条；未配置 `log_file` 时不写 stderr/文件）；测试 `diagnostics_bundle_redacts_sensitive_fields` 验证诊断包不含敏感路径/标题。
- 显式 `--log-sensitive` / `log_sensitive=1` 才允许敏感字段进入配置/日志。
- 错误消息面向开发者，不包含堆栈；FFI 错误仅返回错误码与简短消息。
- 窗口枚举命令 `rsre windows` 仅在用户主动调用时向终端输出窗口标题（CLI 交互所需），不写入持久日志或诊断包。
- `system.json` 只记录 `DISPLAY`/`WAYLAND_DISPLAY` 是否存在（布尔值），不记录其值、主机名或用户名。
- 已知限制：全局日志配置是进程级（多 Engine 实例共享最近一次 `configure_logging`），并发实例下无法按实例独立脱敏策略；`log_sensitive=true` 时最近日志环形缓冲会保留敏感路径，导出诊断时一并写入（预期行为）。

## 4. `unsafe` 边界清单

公共 Rust API 无 `unsafe`。全部 `unsafe` 位于：

| 文件 | 内容 | 安全论证（详见代码内 `SAFETY:` 注释） |
|---|---|---|
| `src/audio/alsa.rs` | `extern "C"` 声明 `dlopen/dlsym/dlerror`；函数指针 `transmute` 为精确 ALSA 签名；`unsafe impl Send/Sync for AlsaApi`；`snd_pcm_*` 非阻塞调用；`PcmHandle` 的 `Drop` 调 `snd_pcm_close` | 符号指针非空并核对；`AlsaApi` 初始化后不可变，各线程使用各自 `snd_pcm_t`；PCM 句柄独占并恰好关闭一次；缓冲区长度校验后传入 |
| `src/unicode_font.rs` | Linux/macOS 的 `dlopen/dlsym/dlerror`、FreeType 结构体偏移读取、`FT_Load_Char` 位图指针拷贝；Windows GDI `CreateFontW`/`CreateDIBSection`/`DrawTextW`/`GetGlyphIndicesW` | 仅调用系统库/系统 API，FreeType 布局在 x86_64/aarch64 LP64 上按实测 `offsetof` 定义并有边界/空指针检查；位图拷贝在调用期间完成；缺失符号/字体/字形返回明确错误 |
| `src/ffi.rs` | `CStr::from_ptr`、`Box::from_raw`、`&*cfg`、`out.write`、`copy_nonoverlapping`、`engine_ref` | 模块文档规定调用方契约（有效指针/生命周期/UTF-8 字符串）；`struct_size` 校验；所有 `extern "C"` 入口 `catch_unwind` 防 panic 跨边界；空指针检查返回错误；字符串写入前检查 `cap >= required` |
| `src/bin/rsre.rs` | Unix `signal(2/15/10/12, handler)` | 处理器仅做 `AtomicBool/AtomicU32/AtomicU64` 的 lock-free 写，async-signal-safe；函数指针 ABI 匹配 `extern "C" fn(i32)` |
| `src/capture/windows.rs` | Win32 GDI/User32 FFI：`GetDC`/`BitBlt`/`CreateDIBSection`、`EnumDisplayMonitors`/`GetMonitorInfoW`、`PrintWindow`、`GetCursorInfo`/`GetIconInfo`/`DrawIconEx`、`EnumWindows`、`GetWindowRect` 等 | 仅调用系统已加载的 Win32 API；HWND 经 `IsWindow` 校验；DIB/DC/图标句柄在 Drop/路径内释放；尺寸偶数裁剪并检查错误返回；内存 DC 光标合成在独立缓冲区完成 |
| `src/audio/wasapi.rs` | COM/WASAPI FFI：`CoInitializeEx`/`CoUninitialize`、`IMMDeviceEnumerator`/`IAudioClient`/`IAudioCaptureClient` 虚表调用 | 每个采集实例独立初始化 COM；所有 COM 接口指针来自系统工厂并成对 Release；输入缓冲区在 `ReleaseBuffer` 前完成拷贝；格式与通道数先校验 |
| `src/bin/rsre_gui.rs` | Win32 GUI FFI：`CreateWindowExW`、消息循环、控件与文件对话框、`ShellExecuteW` | 窗口/控件句柄为空时拒绝操作；字体/状态指针生命周期覆盖消息循环；后台录制线程通过通道通信并在关闭时停止保存；字符串使用 NUL 终止宽字符串 |

潜在风险（如实披露）：
- FFI 调用方若在 `rsre_engine_destroy` 后继续使用句柄、或传入无效非空指针，属于未定义行为（C ABI 固有限制；文档/头文件已声明）。
- 事件队列满（4096）时静默丢弃最旧事件（不影响录制与指标）；如需无损事件流可使用 Rust `subscribe` 或提高上限（当前未提供 FFI 配置项）。
- `catch_unwind` 无法拦截 `abort`/栈溢出/段错误；Rust 默认 `panic = "unwind"`（release profile 已设定）。

## 5. 威胁模型与已缓解风险

| 风险 | 缓解 |
|---|---|
| 敏感路径/标题进入日志或诊断包 | 默认脱敏 + 单测覆盖 |
| 畸形输入导致 panic/内存越界 | Rust 安全代码 + 无 `unsafe` 解析；`tests/robustness.rs` 1000 组随机畸形帧、非法编码/封装配置、错误 track id 等返回明确错误；FFI 边界 `catch_unwind` |
| 磁盘满导致崩溃或文件损坏 | `OutputSink` 将 `ENOSPC` 映射 `DiskFull`；mux 线程错误收尾调用 `finish()`；测试覆盖 mux 层与引擎配置层（注入 sink） |
| 停止卡死 | 所有阻塞有界 + `stop()` 1.9s 预算超时返回 `StopTimeout` |
| 隐藏网络行为 | 无 HTTP/上传实现；可审计 `src/` 中网络使用仅 X11 客户端 |
| 命令/信号注入 | 无 shell 调用；CLI 手写参数解析；信号处理器最小化 |
| 构建供应链 | 零第三方 crate，无 `build.rs`，`Cargo.lock` 已提交 |

## 6. 未完成的安全/评审项（不得声称已通过）

- 本轮补齐后仍未执行独立第三方安全评审/渗透测试/依赖扫描工具（如 `cargo-audit`——因无第三方依赖，主要剩余风险在自研解析代码与 `unsafe` 系统调用边界）。
- 未实现 Wayland Portal 权限流程、macOS TCC 权限、Windows 权限模型（平台未实现）。
- 未实现自动化测试覆盖 fuzzing（当前为确定性畸形输入测试，不是覆盖率引导 fuzzer）。
- 未验证真实麦克风权限撤销/设备热插拔恢复路径；仅合成故障注入；WASAPI 多声道下混、Windows 多屏/PrintWindow/光标/中文 GDI 字体、ALSA 非阻塞均未在本机真实硬件/Windows 桌面验证，需 CI `windows-latest` 与实机复核。
- `rsre_engine_poll_event` 队列溢出静默丢弃最旧事件，未暴露丢弃计数。
- 公共项文档覆盖率未启用 `missing_docs` 门禁；`cargo doc --no-deps --all-features` 已通过严格告警检查（见 PRD 核对表）。
