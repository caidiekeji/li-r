# RSRE 架构说明

## 1. 总览与六层管道

```
CaptureBackend ──► FrameNormalizer ──► FrameRouter(有界队列/背压) ──► VideoEncoder ──┐
                                                                                      ├─► Muxer(Interleaver/分段) ─► OutputSink
AudioCapture(system/mic/synthetic) ──► 重采样/混音/NLMS AEC/PCM 打包 ────────────────┘
```

- 所有层由 `src/lib.rs` 重导出的公共契约连接：`CaptureBackend`、`VideoEncoder`、`AudioCapture`、`Muxer`、`MediaClock`、`NormalizedFrame`。
- 平台相关代码仅存在于 `capture::x11`（手写 X11 线协议，不链接 libX11/XCB）与 `audio::alsa`（运行时 `dlopen`，不链接 libasound）。其余（编码、封装、路由、引擎、FFI）与平台无关。
- **零第三方 crate**：`Cargo.toml` 无 `[dependencies]`，`Cargo.lock` 仅包含 `rsre` 自身。平台系统库调用仅通过 `extern "C"` 声明（`libdl` 的 `dlopen/dlsym`、Unix `signal`），不使用外部源码或第三方编解码器。

## 2. 模块与职责

| 模块 | 职责 | 关键设计 |
|---|---|---|
| `frame.rs` | `NormalizedFrame`、`RawFrame`、`FrameFormat`(BGRA8/NV12/P010)、`ColorMetadata`、`Rect`、`GpuFrameHandle` | `NormalizedFrame` 携带 `pts/seq/width/height/stride/format/dirty_rects/color_metadata/payload`；`RawFrame::validate` 在入口拒绝非法尺寸/stride/负载长度（含负 stride 只允许 BGRA8） |
| `time.rs` | `MediaClock`、`SystemClock`、`SyntheticClock`、`MediaTime`/`MediaDuration` | 统一纳秒计时；暂停期间时钟停止前进，因此 PTS 连续且暂停不计入时间轴；`SystemClock::starting_at` 让 PTS 从录制起点开始 |
| `config.rs` | `EngineConfig`、`CaptureSource`、`SegmentConfig`、`AudioConfig`、`validate()`、`to_diagnostic_json()` | 范围校验（fps 1..=120、码率 100kbps..=100Mbps、队列 1..=64、关键帧 1ns..=60s、分片 20ms..=10s、interleave ≤2s 等）；`log_sensitive=false` 时诊断输出脱敏（路径替换、标题省略） |
| `error.rs` | `RsreError{kind, code, message, source}`、`ErrorCode`(1000..9000) | 数字错误码稳定；`code().name()` 供日志/事件/FFI 使用；错误响应不泄漏内部堆栈 |
| `telemetry.rs` | `Metrics`/`MetricsSnapshot`、`Event`/`EventBus`、结构化 JSON 日志 | 指标含 FPS、丢帧/合并/过期/过载、队列深度、编码延迟 avg/p95/max、首帧延迟、音画漂移、编码/落盘字节、内存 RSS（`/proc/self/statm`）、资源计数（实例/线程/缓冲/文件句柄/GPU 资源均为全局原子计数，支持多实例）；事件总线捕获订阅者 panic 并隔离（单测 `event_bus_isolates_panicking_subscriber`）；日志环形缓冲 2000 条（JSON Lines：ts_ns/level/target/message，按级别过滤） |
| `convert.rs` | BGRA8↔NV12↔P010 转换、tile 脏区比较、旋转、矩形旋转 | CPU 实现；P010 tone map 读取色彩元数据；BGRA 负 stride 自下而上支持 |
| `normalizer.rs` | `FrameNormalizer` | 统一 seq（单调递增，丢帧可通过 seq gap 观察）；把任意输入归一化为编码器要求的布局/旋转/格式；尺寸变化时把整帧标脏；不修改 `pts` |
| `router.rs` | `FrameRouter`（单消费者有界队列） | `push` 永不阻塞；三种策略：DropOldest（替换最旧）、CoalesceDirty（淘汰帧脏区并入下一帧/待处理脏区）、Backpressure（丢最新并返回 `DroppedNewest`）；过期帧在 push/pop 两侧按 `max_frame_age` 丢弃；连续满队列触发 `SustainedOverload` 信号 |
| `capture/x11.rs` | X11 采集后端 | 手写协议：连接（Unix socket 或 TCP）、`~/.Xauthority` MIT-MAGIC-COOKIE-1、Setup、InternAtom、QueryExtension、RandR 1.5 `GetMonitors`、GetGeometry、TranslateCoordinates、QueryPointer、GetProperty/GetAtomName、QueryTree、GetWindowAttributes、GetImage；软件 ARGB 光标合成；软件 tile 脏区比较；按 MediaClock 定时并跳过错过的节拍槽位 |
| `capture/synthetic.rs` | 确定性合成源 | 渐变+移动条测试图；`next_due_ns` 节拍调度（暂停/降帧后不爆发）；可注入 `None`/`DeviceLostAt(n)`/`PermissionRevokedAt(n)` 故障用于契约测试 |
| `encode/h264.rs` + `h264_cavlc.rs` + `bitstream.rs` | 自研 H.264 Baseline 编码器 | 见 §4 |
| `audio/mod.rs` + `pcm.rs` + `synthetic.rs` + `alsa.rs` | 音频层 | `AudioCapture` 契约：`configure/start/capture_chunk/stop`；`AudioChunk`→PCM S16LE 包；通道转换、流式线性重采样（跨块保留一帧历史保证连续）、混音削波、1024-tap/声道鲁棒 NLMS AEC（双讲步长抑制）；ALSA 动态加载读取 S16LE 交错，XRUN 时 `snd_pcm_recover` |
| `mux/mp4.rs` + `mkv.rs` + `mod.rs` | 自研封装 | 见 §5 |
| `engine.rs` | 多线程引擎 | 见 §3 |
| `ffi.rs` + `include/rsre.h` | C ABI | 不透明 `rsre_engine*` 句柄（内部 `Mutex<Inner>` 串行化）；`rsre_config` 由 `rsre_config_init` 初始化并校验 `struct_size`；操作返回 0 或正 ErrorCode；数据函数按 `-required` 探测缓冲区；事件经有界轮询队列（4096 条，丢最旧）；所有 `extern "C"` 边界用 `catch_unwind` 防跨边界 unwind；last-error 为线程局部 |
| `bin/rsre.rs`、`bin/rsre_bench.rs` | CLI 与基准 | 手写参数解析；Unix 信号处理函数仅做无锁原子写；基准测量编码耗时（输入帧生成不计时） |

## 3. 多线程引擎（`engine.rs`）

线程（`start()` 时创建，名称前缀 `rsre-`）：

1. `rsre-mux`：从有界 `SyncSender<MuxPacket>`（容量 `(queue_capacity*8).clamp(16,128)`）收包，交给 `Interleaver` + 当前 `Muxer`；负责分段切换、写包后阈值检测、错误时 `finish()` 收尾；按实际落盘字节更新指标。
2. `rsre-encode`：`FrameRouter::pop` → 记录编码延迟 → `encoder.submit(frame)` → `poll_packet()` → 送 mux；读取 `force_keyframe` 原子标志触发 `request_keyframe()`（用于分段/恢复）；退出前 `flush()` 并排空。
3. `rsre-audio`：启动音频源；20ms 节拍（`chunk_period`）；每源取块 → 对齐采样率/声道 → AEC（可选，系统信号作参考）→ 混音或独立轨（`separate_tracks` 时 track 2 系统、track 3 麦克风）→ PCM 包；PTS 按 `base_pts_ns + samples_since_resume / sample_rate` 采样计数生成；暂停期间不产出，恢复时 `base` 重置为当前媒体时钟时间。
4. `rsre-capture`：按目标帧间隔调用 `backend.next_frame(5ms)`；暂停时睡眠不采集；减去 `epoch_ns` 得到媒体时间 → `normalizer.normalize` → `router.push`；路由报告持续过载时发 `Overloaded`/`Degraded` 事件并把目标 fps 降 25%（最低 10），同步调用 `backend.set_target_fps`。

`start()` 顺序：`validate()` → 能力/兼容检查（`compatibility_error`）→ 配置日志 → 确定时钟（默认 `SystemClock::starting_at(now)`，或注入时钟）→ 创建并 `start(clock)` 采集后端 → 同步等待首帧（1s 超时）并归一化 → 创建/配置编码器并取 `extradata` → 构建音频源 → 按 `separate_tracks` 生成音轨配置 → 构建 `MuxerConfig` → 创建首段文件 muxer → 建共享状态、路由与通道 → 首帧入队 → 状态 Idle→Recording → 启动四个线程。任一步失败都会停止已启动后端并恢复状态，不留下半开线程。

`stop()` 顺序与超时预算：状态→Stopping，置 `stop` 标志；在 **1.9s 截止时间**内依次等待并 join capture → encode → audio → mux（`join_bounded` 轮询 `is_finished` + 条件等待）。所有线程阻塞点均有界（capture `next_frame` 最多等 5ms；router pop 用 `Condvar::wait_timeout`；mux 通道 `recv_timeout`；ALSA PCM 打开为阻塞读但仅在音频线程，本机无设备时不会进入；编码为同步计算）。若超时仍未结束，`stop()` 返回 `StopTimeout(4003)`、状态置 Error、记录 `last_error`，并继续按已收集结果完成汇总/清理（不会永久挂起）。join 结束后收集致命错误/分段路径，释放 router/clock/会话缓冲 guard，再取 `MetricsSnapshot()`，组装 `RecordingSummary`。有致命错误或 mux 错误或线程 panic 时返回错误（文件已尽力 `finish`），否则记录 `last_summary` 并回到 Idle。重复 `stop()` 幂等返回上次 summary（处于 Error 时清回 Idle 并返回 `last_error`）；`Drop` 调用 `stop()`。

状态机：`Idle → Recording ↔ Paused → Stopping → Idle`，任意录制/暂停态遇致命错误 → `Error`；重复 `pause/resume/stop/start` 按契约返回幂等结果或 `InvalidState`。事件：`StateChanged`、`Degraded`、`Error`、`FrameDrop`、`SegmentRotated`、`DeviceChanged`、`Overload`（具体变体见 `src/telemetry.rs`）。

分段：`segment.enabled` 且 `segment_path_for` 生成 `<parent>/<stem>_<index:06>.<ext>`（首段 index=1）；仅当视频关键帧到来且当前段已有媒体时，若 `elapsed >= max_duration` 或 `max(muxer.bytes_written(), seg_input_bytes) >= max_bytes` 才 finish 当前段并切下一段；写包后阈值超限则置 `rotation_requested` + `force_keyframe`，把切段延迟限制到下一个关键帧（最多约一个关键帧间隔）。每开一段发 `SegmentRotated{index}` 并累加指标。

诊断：`export_diagnostics(dir)` 写 `config.json`（按 `log_sensitive` 脱敏）、`logs.jsonl`（最近进程日志）、`metrics.json`、`system.json`（OS/架构/版本/CPU 数/`DISPLAY`/Wayland 存在性/状态），有 summary 时写 `summary.json`；停止时若配置了 `diagnostics_dir` 自动导出。

## 4. 自研 H.264 Baseline 编码器

- 规格：Baseline profile（constraint_set0/1）、8-bit 4:2:0、CAVLC、无 B 帧、按帧输出 Annex-B 转 AVCC（4 字节长度前缀）负载 + `avcC` extradata（profile 66、compat 0xC0、level 根据宏块数与 fps 选 31/32/40/42/51/52/62、`lengthSizeMinusOne=3`）。
- 帧类型：关键帧为 IDR，全部宏块为 `I_Intra16x16`（9 种模式中按 SAD 在 V/H/DC 间选择 luma 帧内预测，色度在 DC/H/V 间选择；4×4 整数 DCT + luma DC 4×4 Hadamard + 量化/反量化 + CAVLC 残差编码，并本地重建参考帧）；P 帧使用 `P_L0_16x16`/`P_Skip`，每个宏块做多尺度整数像素运动搜索（16×16 SAD）与运动补偿（亮度整像素、色度半样本双线性插值），再对残差做变换/量化/CAVLC；IDR 与 P 帧重建后执行 H.264 规范 in-loop 去块滤波（8×8 边界强度、alpha/beta/tc0 码表、luma/色度边滤波）。
- 变换/量化/熵编码：4×4 整数 DCT、luma/色度 Hadamard DC、CAVLC（coeff_token/nC 表、level_prefix/suffix、total_zeros、run_before）、标准 zig-zag 扫描、反量化重建参考帧（编码器内部重建与 FFmpeg 解码逐字节一致），QP 反馈在 18..51 调整以近似目标码率。
- 码流：Exp-Golomb、防竞争字节 `00 00 03`、SPS VUI（含 timing info）、PPS、IDR 时重发 SPS/PPS，首帧 `frame_num=0`、IDR 之后 `frame_num=1`。
- 验证：`tests/h264_ffmpeg.rs` 与 `tests/mux_ffmpeg.rs`、`tests/engine_recording.rs` 用系统 FFmpeg 4.4.2 解码，均零错误；`h264_ffmpeg` 断言关键帧字节数小于原始帧一半、IDR 与 P 帧 luma/Cb/Cr MAE<8；去块单测断言重建帧与 FFmpeg 解码 yuv420p 逐像素零差异。已知限制：仅 Baseline、8-bit、无 B 帧/子宏块划分；码率控制为帧级 QP 反馈+码率债务+高 QP 跳宏块，合成高熵 60 帧实测三档 8.00Mbps（真实桌面画质未评估）；4K60 编码吞吐未达实时（见性能报告）。

## 5. 自研封装器

**MP4（`mux/mp4.rs`）**
- 手写 ISO BMFF box：`ftyp`(isom/iso2/avc1/mp41)、`moov`(mvhd/tkhd/mdhd/hdlr/minf/vmhd/dinf/udta meta ilst 写 `©too` 与 title)、`mvex/trex`、`trak`(stbl: stsd/avc1+avcC/stts/stsc/stsz/stco/stss)。
- Fragmented 模式：每片 `moof(mfhd/traf[tfhd default-base-is-moof/tfdt v1/trun])` + `mdat`；`trun` flags：关键帧 `0x02000000`、非关键帧 `0x01010000`（首样本标记 + 非同步），`data_offset = moof_len + 8`；按 `fragment_duration`/关键帧/256 样本上限 flush；`tfdt` 取首样本 PTS ticks；样本 duration 由下一包 PTS 差值推算以保留丢帧产生的时间间隙。kill -9 后已写出的完整 `moof+mdat` 片段可被播放器解码（见性能/混沌报告）。
- Faststart 模式：mdat 负载写临时文件 `.rsre-mdat.tmp`，`finish()` 时构建带完整 stts/stsc/stsz 的 moov 并顺序拷入 sink；chunk 偏移 ≤4GiB 用 `stco`，超过 4GiB 自动改用 64 位 `co64`；`mdat` 总长超过 32 位时写 largesize 头（size=1 + 64-bit size）。`co64` 选择与字段编码有单元测试；本机未实际构造 >4GiB 文件做端到端播放验证。
- 限制：MP4 仅视频（未实现 AAC，音频+MP4 明确返回 `MuxUnsupported`）；无 B 帧，DTS==PTS；写入失败（如 `DiskFull`）返回错误，`finish()` 幂等且不 panic。

**MKV（`mux/mkv.rs`）**
- 手写 EBML：EBML Header（`matroska` doctype v2）、Segment（8 字节未知长度，支持实时增长）、Info（TimecodeScale=1ms、MuxingApp/WritingApp=`rsre <version>`、Title、Duration 占位并回写）、Tracks（V_MPEG4/ISO/AVC + CodecPrivate avcC + Colour BT.709；A_PCM/INT/LIT + SamplingFrequency/Channels/BitDepth 16）、Cluster/SimpleBlock、Cues（CuePoint/CueTrackPositions 指向各关键帧所在 cluster 位置）、Tags 无。
- 每约 1s 或 4MB 或新视频关键帧触发 cluster 刷新并 seek 回填 Info Duration；`finish()` 写 Cues 并幂等。支持视频 + 多条 PCM 音轨（track 2/3）。
- 限制：不支持 WebM；无 AAC/Opus；无 SeekingHead/CRC、无压缩 EBML。

**PTS 归并（`Interleaver`）**：按 PTS 排序；允许最大 `max_interleave_delay` 的 hold-back；延迟窗口到期或有轨结束/`finish()` 时全排空，避免死等。

**输出 sink**：`FileSink`（`ENOSPC`→`DiskFull`）、`MemorySink`（共享内存，测试）、任意实现 `OutputSink` 的故障注入 sink。

## 6. 资源治理与安全边界

- `telemetry.rs` 全局资源计数：`InstanceGuard`（Engine）、线程 guard、会话缓冲 guard、`FileHandleGuard`（mux 文件）、`GpuResources`（预留，当前无 GPU 路径使用）。测试断言停止后 `active_threads/active_buffers/file_handles` 为 0。
- `unsafe` 仅出现在三处：`audio/alsa.rs`（`dlopen`/`dlsym` 函数指针与 FFI 调用，逐条 SAFETY 注释）、`ffi.rs`（C 指针解引用/写入/Box 还原，逐条 SAFETY 注释并在模块文档声明调用方契约）、`bin/rsre.rs`（Unix `signal` 注册，SAFETY 注释）。公共 Rust API 无 `unsafe`。
- 无网络上传代码；唯一 socket 是 X11 本地显示连接（Unix socket，或 `DISPLAY` 指定主机时按 X11 协议连接）。

## 7. 关键事实核对入口

- 契约与范围校验：`src/config.rs`、`src/frame.rs`
- 引擎状态、停止与分段：`src/engine.rs`
- 封装格式：`src/mux/mp4.rs`、`src/mux/mkv.rs`
- 需求逐条状态：[PRD-compliance.md](PRD-compliance.md)
