# RSRE 用户指南

## 1. 快速开始（5 分钟）

```bash
export PATH="$HOME/.cargo/bin:$PATH"
cargo build --release
./target/release/rsre --version
./target/release/rsre capabilities
./target/release/rsre record --source synthetic:640x360 --fps 30 --duration 2 \
  --title "hello rsre" --output /tmp/hello.mp4
ffprobe -v error -show_entries stream=codec_name,width,height:format=duration,size -of default=nw=1 /tmp/hello.mp4
```

`record` 成功时 stdout 最后一行是 JSON：`{"ok":true,"frames_encoded":...,"duration_ms":...,"frames_dropped":...,"bytes_written":...,"segments":...,"segment_paths":[...],"metrics":{...}}`；失败时退出码 1 并向 stderr 打印错误，同时 stdout 输出 `{"ok":false,"error_code":...,"error_name":...,"message":...}`。用法错误退出码 2。

## 2. 命令行参考（`rsre --help`）

| 命令 | 作用 |
|---|---|
| `rsre record [OPTIONS]` | 录制到文件 |
| `rsre screenshot [OPTIONS]` | 截取单帧并保存为 PNG / JPEG / BMP（格式按扩展名推断），可带 `--op` 标注 |
| `rsre annotate [OPTIONS] --op SPEC...` | 截取单帧并渲染至少一个标注后保存 |
| `rsre displays [--display :99]` | 列出 X11 显示器（id/名称/x/y/宽高/主屏/缩放/旋转） |
| `rsre windows [--display :99]` | 列出带 `_NET_CLIENT_LIST` 的窗口（id/位置/尺寸/是否映射/标题） |
| `rsre capabilities` | 输出 JSON：版本、编码器能力（codec/profile/hardware/implementation/最大尺寸/输入格式）、已实现与未实现列表 |
| `rsre diagnose <DIR>` | 用默认配置导出诊断包（配置/日志/指标/系统信息） |

`screenshot` 选项：`-o/--output PATH`（默认 `screenshot.png`，支持 `.png` / `.jpg` / `.jpeg` / `.bmp`）、`--source SPEC`（与 `record` 相同，默认 `primary`）、`--display NAME`、`--cursor visible|hidden`、`--timeout-ms N`（1..=60000，默认 5000）、`--jpeg-quality N`（1..=100，默认 90）。成功时 stdout 输出 JSON 摘要 `{"path":...,"width":...,"height":...,"format":"png|jpeg|bmp","bytes_written":...,"pts_ms":...,"annotations":N}`。

标注选项：`--op SPEC` 可重复（`rsre screenshot` 可选，`rsre annotate` 至少一个），按出现顺序渲染；坐标系为截图左上角原点、像素单位。支持格式：`rect:x,y,w,h[,color[,thickness[,filled]]]`、`ellipse:x,y,w,h[,color[,thickness[,filled]]]`、`line:x1,y1,x2,y2[,color[,thickness]]`、`arrow:x1,y1,x2,y2[,color[,thickness]]`、`text:x,y,scale,color,text...`、`number:x,y,radius,color,label`、`mosaic:x,y,w,h,block`、`highlight:x,y,w,h,color,alpha`、`redact:x,y,w,h,color`。颜色支持 `#RRGGBB`、`RRGGBB` 和 `red|orange|yellow|green|blue|white|black`。ASCII 使用内置矢量笔画字体；非 ASCII（如中文）在 Linux/macOS 通过系统 FreeType 2 动态加载渲染，可用 `--font PATH` 或 `RSRE_FONT_PATH` 指定字体文件；Windows 使用系统 GDI 字体（Microsoft YaHei UI/SimSun），`--font` 不支持自定义路径。缺字、彩色 emoji、缺少字体或 FreeType 时返回明确的 `InvalidConfig` 错误。

`record` 主要选项（完整列表见 `--help`）：

| 选项 | 默认 | 说明 |
|---|---|---|
| `-o, --output PATH` | `recording.mp4` | 输出文件；分段时作为命名模板（`<stem>_000001.<ext>`） |
| `--container mp4\|mkv` | 由扩展名推断，默认 mp4 | `webm` 可被解析但在启动时以 `MUX_UNSUPPORTED` 拒绝 |
| `--source SPEC` | `primary` | `synthetic[:WxH]`、`primary`、`display:<id>`、`window:<id>`、`region:<x,y,w,h>[@display_id]` |
| `--display NAME` | 环境 `DISPLAY` | X11 显示名，如 `:99` / `:99.0` |
| `--fps N` | 60 | 1..=120 |
| `--bitrate-mbps F` | 8 | 0.1..=100（校验范围 100kbps..=100Mbps） |
| `--keyframe-ms N` | 2000 | 1ms..=60s |
| `--cursor visible\|hidden` | visible | X11 软件光标合成开关 |
| `--queue N` | 3 | 有界队列深度 1..=64 |
| `--policy drop-oldest\|coalesce-dirty\|backpressure` | drop-oldest | 背压策略 |
| `--max-frame-age-ms N` | 100 | 过期帧阈值（1ns..=10s） |
| `--mp4-mode fragmented\|faststart` | fragmented | faststart 在结束时重建 moov 并回填偏移；>4GiB 自动使用 64 位 `co64` 与 largesize `mdat` |
| `--fragment-ms N` | 500 | fMP4 分片刷新间隔（20ms..=10s） |
| `--interleave-ms N` | 200 | 音视频交错 hold-back（≤2000ms） |
| `--audio off\|synthetic\|system\|microphone\|system+mic` | off | `system` 在 Linux 上会返回 `AUDIO_UNAVAILABLE`（回环未实现）；`microphone` 走 ALSA；音频**仅支持 MKV** |
| `--sample-rate N` / `--channels N` | 48000 / 2 | 8k..=192k；1 或 2 声道 |
| `--system-device ID\|N` / `--microphone-device ID\|N` | 系统默认端点 | Windows WASAPI 端点 ID（`rsre audio-devices [system\|microphone]` 输出）或 1-based 序号；非 Windows 平台忽略设备选择仅作用于 WASAPI |
| `--aec` | 关 | `system+mic` 时对麦克风做 1024-tap/声道鲁棒 NLMS 回声消除（双讲步长抑制；合成回声路径单测通过，未做真实声学验证） |
| `--separate-tracks` | 关 | 系统/麦克风写成两条独立 PCM 轨（track 2/3） |
| `--system-gain F` / `--microphone-gain F` | 1.0 | 0.0..=4.0 |
| `--segment-seconds S` / `--segment-bytes N` | 关 | 启用分段；边界为视频关键帧 |
| `--title TEXT` | 无 | 写入 MP4 `ilst` / MKV Info Title |
| `--log-level` / `--log-file` / `--log-sensitive` | info / 仅内存缓冲 / 关 | 结构化 JSON 日志级别；`--log-file` 追加写入文件（不配置则不落盘，仅保留在最多 2000 条的内存环形缓冲供诊断导出）；`--log-sensitive` 允许路径进入日志/配置诊断 |
| `--diagnostics DIR` | 无 | 停止时自动导出诊断包 |
| `--duration S` / `--duration-ms N` | 无 | 定时自动停止（适合脚本/测试） |

信号：`SIGINT`/`SIGTERM` 停止并完成 finalize；`SIGUSR1` 在录制/暂停间切换；`SIGUSR2` 恢复。

## 3. 配置（Rust `EngineConfig`）

默认配置 `EngineConfig::default()` 合法且面向 1080p60 MP4 合成/主屏（输出 `recording.mp4`，fps 60，8Mbps，2s 关键帧，队列 3，DropOldest，fragmented，500ms 分片，200ms interleave，音频关闭，日志 info，脱敏开启）。字段清单见 `cargo doc --no-deps` 的 `rsre::config::EngineConfig`。

必知约束（`validate()` 与兼容性检查）：
- 宽高须为偶数且编码器支持 2..=7680 × 2..=4320、宏块总数 ≤ 36864；
- 仅 H.264 Baseline + PCM S16LE；音频必须配 MKV；MP4 仅视频；
- `segment.max_duration` 若启用须 ≥100ms（详见 `validate()` 实现）；`max_interleave_delay` ≤2s；`fragment_duration` 20ms..=10s；
- 不满足能力矩阵时 `Engine::start()` 返回明确错误码（不是 panic）。

Rust 最小示例（对应 `examples/` 之外的嵌入式用法）：

```rust
use rsre::config::{CaptureSource, EngineConfig};
use rsre::engine::Engine;

fn main() -> rsre::Result<()> {
    let mut cfg = EngineConfig::default()
        .with_output("/tmp/rsre_rust_demo.mp4");
    cfg.capture = CaptureSource::Synthetic { width: 640, height: 360, animated: true };
    cfg.fps = 30;
    let mut engine = Engine::new(cfg)?;
    engine.subscribe(|ev| eprintln!("{}", ev.to_json()));
    engine.start()?;
    std::thread::sleep(std::time::Duration::from_millis(1000));
    let summary = engine.stop()?;
    println!("frames={} bytes={}", summary.frames_encoded, summary.bytes_written);
    Ok(())
}
```

## 4. C 与 Python 集成

- C：`#include "include/rsre.h"`；编译链接示例：
  `cc -std=c11 -Iinclude examples/c/record.c -Ltarget/debug -lrsre -Wl,-rpath,"$PWD/target/debug" -o rsre_record_c`
  截屏示例：`examples/c/screenshot.c`（调用 `rsre_screenshot`；带额外参数时调用 `rsre_annotate_screenshot`，`ops_text` 每行一个标注规格；成功后用 `rsre_screenshot_last_summary_json` 读取摘要）。
  调用顺序：`rsre_config_init` → 填字段 → `rsre_engine_create` → `rsre_engine_start` → 轮询 `rsre_engine_poll_event` / `rsre_engine_metrics_json` → `rsre_engine_stop(&summary)` → `rsre_engine_destroy`。字符串函数缓冲区不足返回 `-required`，按该长度重试。
- Python：`examples/python/rsre_ffi.py` 是完整 ctypes 绑定（也可 `from rsre_ffi import Engine, default_config, record_synthetic, take_screenshot, screenshot_synthetic`）；`RSRE_LIB` 可覆盖动态库路径，否则依次查 `target/{release,debug}/librsre.{so,dylib}` / `rsre.dll`。
- FFI 状态码：`0` 成功；正数=ErrorCode；`-1` 参数/panic 级错误。`rsre_engine` 句柄内部加锁，可从多线程调用；事件队列上限 4096；`destroy` 后句柄不可再用。

## 5. 平台差异（当前构建）

| 平台 | 状态 |
|---|---|
| Linux X11 | 已实现并实测（x86_64；Ubuntu 22.04）；需要 `DISPLAY` 与可访问的 X 显示（本地 socket 或 Xauthority） |
| Linux Wayland | **未实现**：`WAYLAND_DISPLAY` 下没有 PipeWire Portal 采集；仅可显式用 `--source synthetic` 或 XWayland 的 X11 `DISPLAY` |
| Linux 系统音频 | **未实现**（PulseAudio/PipeWire monitor 回环）；`--audio system` 返回 `AUDIO_UNAVAILABLE`；麦克风走 ALSA，需 libasound 与捕获设备 |
| Windows | GDI 多显示器/虚拟桌面区域/`PrintWindow` 优先窗口采集、软件光标合成、原生 Win32 GUI 录屏/截屏、GDI 中文标注字体、WASAPI 默认/指定端点音频与多声道下混已实现；**未实现** DXGI/WGC、窗口尺寸变化重建编码器、硬件编码 |
| macOS | **未实现**（无 ScreenCaptureKit/VideoToolbox） |

特性裁剪：`x11` 同时受 `target_os = "linux"` 与 `feature = "x11"` 门控，非 Linux 目标不会编译 X11 模块并返回 `BACKEND_UNSUPPORTED`；`h264`/`mp4`/`mkv`/`ffi` 也可独立关闭。其他平台：ALSA 通过运行时 `dlopen("libasound.so.2")` 加载，代码未在 Windows/macOS 编译验证。

## 6. 故障排查

| 现象 | 错误码/表现 | 处理 |
|---|---|---|
| `DISPLAY` 未设置或无法连接 | `CAPTURE_UNAVAILABLE` | 设置正确 `DISPLAY`；先 `rsre displays` 验证 |
| 指定窗口/显示器不存在 | `SOURCE_NOT_FOUND` | `rsre windows` / `rsre displays` 查看有效 ID；窗口被销毁或不可见时捕获返回 `DEVICE_LOST`/`SOURCE_NOT_FOUND` 并错误收尾 |
| 画面尺寸/速度不达预期 | 帧率不足、丢帧指标上升 | 自研 H.264 在 2 核 VM 上 release 1080p 约 32fps（见性能报告）；可降低分辨率/fps，或等后续优化；队列满时按策略丢帧并可能降帧 |
| `AUDIO_UNAVAILABLE` | 无 `/dev/snd`、无 libasound、或使用 `--audio system` | 用 `--audio synthetic` 做无设备验证；麦克风需真实 ALSA 设备；系统回环当前不支持 |
| `MUX_UNSUPPORTED` | WebM、MP4+音频、非 PCM 音频 | 音频改 `-o out.mkv`；WebM/MP4 音频不支持 |
| `ENCODER_UNSUPPORTED` | HEVC/AV1/非 Baseline/硬件编码 | 仅 H.264 Baseline 软件自研编码器可用 |
| `INVALID_CONFIG` | 参数越界 | 对照参数范围修正 |
| 窗口标题/路径出现在诊断包中 | 隐私 | 默认已脱敏；确认未加 `--log-sensitive`；`diagnostics_bundle_redacts_sensitive_fields` 测试覆盖 |
| `STOP_TIMEOUT` | 线程未在 1.9s 内退出 | 查看日志与 `last_error`；线程会在有界阻塞点返回后自行退出；报告该场景 |
| 分段数量/切换时机 | 仅在关键帧处切段，可能超出阈值最多约一个关键帧间隔 | 可缩短 `--keyframe-ms` 让切段更及时 |
| faststart 文件大于 4GiB | 支持（`co64` + largesize mdat） | 如播放器不兼容 64 位偏移，可改用 fragmented 模式或 MKV |
| Tkinter 示例在本机 Xvfb 崩溃 | `[xcb] ... XInitThreads` 断言 | 本机 Xvfb/Tk 组合问题（最小空 Tk 窗口同样崩溃），非 rsre 引擎；在常规桌面环境运行 `examples/desktop/recorder_gui.py` |

## 7. 已知实现边界（摘要）

- 停止超时不是强制终止线程：`join_bounded` 超时后仅放弃等待（线程被分离），因此实现上保证每个阻塞点有界；文档不宣称强制终止能力。
- 分辨率/旋转/DPI 运行中变化（FRM-005）：X11 目标几何变化时重新查询；但**编码器不会在运行中安全重建/分段**，若画面尺寸变化导致编码器 `submit` 失败，将走错误收尾（既有文件可播放）；窗口几何被重新查询后归一化尺寸变化同样会触发编码器错误。
- 真实设备热插拔恢复、权限撤销后自动恢复、GPU 零拷贝/降级阶梯、HDR 实采与编码、B 帧、AAC/Opus、WebM、Linux 系统音频回环与 macOS 音频：未实现；Windows WASAPI 默认/指定端点回环/麦克风已实现但真实声卡未验证。
- 详细逐项状态见 [PRD-compliance.md](PRD-compliance.md)。
