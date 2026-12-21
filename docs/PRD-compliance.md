# PRD 逐项核对（如实状态）

> 对应附件《跨平台录屏引擎 PRD.md》。**总评：部分实现，未通过发布门禁。** 本文件不把“接口存在/代码写了”写成“已验收”；没有在本环境实际运行或达到定量目标的条目一律标为部分实现/未验证/未实现。
>
> 图例：
> - ✅ 已实现且在本环境实测通过（有测试或实测产物）
> - 🟡 部分实现，或已实现但仅部分验证 / 未达定量验收标准
> - ❌ 未实现（或仅声明占位）
> - ⚪ 不适用/受环境限制无法验证（说明中给出原因）
>
> 环境：Ubuntu 22.04 x86_64，2 vCPU，无 GPU（无 `/dev/dri`），无 `/dev/snd`，Xvfb `:99.0` 1920×1080（单显示器），rustc 1.100.1。Windows/macOS 由 GitHub Actions 托管 runner 验证（Windows GDI 真实主屏捕获、GUI 窗口构造与隐藏 GUI 录制冒烟通过；WASAPI 仅编译与格式解码单测，无真实音频端点）；无 ARM64 环境，无真实采集卡/声卡。

## 0. 总结计数（按 PRD 条款 ID）

- 功能需求（7.1–7.13）：共 100 条。✅ 41 条、🟡 41 条、❌ 18 条（按各表状态列首个标记计数，标注“🟡/❌”的条目计入 🟡；逐条见下）。
- 交付物（4.5）：核心 crate ✅；rustdoc（可生成）🟡 未逐项评审；用户指南 ✅；集成示例 🟡；测试套件 🟡；基准套件 ✅（数据未达标）；兼容性矩阵 🟡（文档有，覆盖不足）；性能报告 ✅；安全与许可证报告 🟡（LICENSE 全文已补；缺独立评审）。
- 发布门禁（9.5）：**不通过**（8h 长稳、性能目标、兼容矩阵、独立评审未满足；三平台 CI 与 100 次 kill -9 本场景已满足）。

## 附加能力：专业截屏子系统（非 PRD 原 100 条条款）

| 能力 | 状态 | 证据 / 缺口 |
|---|---|---|
| 单帧截屏（主屏/区域/窗口/合成）与 PNG/JPEG/BMP 自研编码 | ✅ | `src/screenshot.rs`、`src/image/{mod,deflate,png,jpeg,bmp}.rs`；零第三方依赖；`rsre screenshot`、`rsre_screenshot` C ABI、Python `take_screenshot`、Windows GUI「截屏 PNG/JPEG/BMP」按钮；单元 9 + 集成 4 + FFI 2 项通过；PIL 解码校验 PNG/JPEG/BMP（BMP=PNG 逐像素一致，JPEG MAE 0.86/255）；Linux X11 `:99` 真实 1920×1080 PNG；Windows CI `--smoke-screenshot`。Windows GDI 区域要求偶数尺寸（后端 4:2:0 裁剪约束，已在截图入口显式拒绝奇数区域） |
| 截图标注引擎（矩形/椭圆/直线/箭头/文字/序号/马赛克/高亮/遮盖） | ✅ 核心与 CLI/FFI | `src/annotate.rs` 光栅化：ASCII 内置矢量字体，中文等非 ASCII 在 Linux/macOS 动态加载系统 FreeType 2、Windows 使用 GDI 系统字体（`src/unicode_font.rs`，可 `--font`）；`rsre annotate --op`、`rsre_annotate_screenshot`、Python `annotate_screenshot`、`AnnotationEditor` 撤销/重做；5 项单元 + 集成/FFI 测试；PIL 解码校验全原语示例；Linux/Windows CI 中英文冒烟。彩色 emoji 与交互式 GUI 标注画布未实现 |
| 截图专业编辑与工作流（交互式标注 GUI、裁剪/贴纸/图层重排、滚动长截图、OCR、历史管理、分享、全局快捷键、托盘） | ❌ | 尚未实现；当前提供核心/命令行/API 标注与原始截图保存 |

## 7.1 捕获（CAP）

| ID | 状态 | 证据 / 缺口 |
|---|---|---|
| CAP-001 显示器捕获（P0，主/指定显示器，1080p60，首帧<1s） | 🟡 | Linux X11 主屏/`display:<id>` 已实现并实测（真实 `:99` 1920×1080 10fps 录制，ffmpeg 可播；首帧延迟 metric 在 debug X11 为 ~233ms、soak 合成 2.94ms，<1s）；**1080p60 未达标**（自研编码器 1080p 31.00fps，见性能报告）；Windows GDI 多显示器/区域/`PrintWindow` 优先窗口与软件光标已实现并通过 `windows-latest` 真实主屏捕获冒烟，DXGI/WGC 未实现，多屏/光标/PrintWindow 实机待验证；macOS 原生捕获未实现 |
| CAP-002 窗口捕获（P0，指定窗口、遮挡行为明确、尺寸变化可处理） | 🟡 | X11 窗口捕获/枚举已测（Chromium 窗口）；截图基于根窗口坐标，被遮挡时抓到上层遮挡内容（确定但非独立窗口合成）；窗口几何变化会重新查询，但运行中编码器不重建→尺寸变化可能触发编码错误收尾（FRM-005 未实现） |
| CAP-003 区域捕获（P1，矩形与坐标/DPI 正确） | ✅ | X11 区域捕获测试通过；DPI/缩放因子在 `DisplayInfo.scale_factor` 查询，但仅 1.0 缩放环境实测 |
| CAP-004 多显示器（P0，指定显示器、跨屏坐标、分辨率独立） | 🟡 | Linux RandR `GetMonitors` 与 Windows `EnumDisplayMonitors` 枚举、`display:<id>` 与虚拟桌面区域已实现；本机仅 1 个 X11 显示器，多屏坐标/并行未在真实多屏硬件验证 |
| CAP-005 光标捕获与合成（P0，可见/隐藏可配、PTS 正确、无闪烁） | 🟡 | X11 `composite_cursor` 软件合成可见/隐藏实现，脏区比较包含光标；无视觉人工检查与闪烁专项测试 |
| CAP-006 高帧率捕获 120fps（P1，偏差<5%） | 🟡 | 配置范围 1..=120、后端 `set_target_fps` 动态调整；实测 10/15/20/30fps，**120fps 未实测**，且全链路受编码器吞吐限制（1080p 23fps） |
| CAP-007 脏区/移动矩形元数据（P0） | ✅ | 软件 tile 比较产生 dirty_rects（X11 与合成源均随帧携带）；`software_dirty_rects_finds_only_changed_region` 单测；格式统一 `Vec<Rect>`；未用 XDamage 硬件扩展 |
| CAP-008 运行时能力查询（P0，GPU payload/dirty rect/max fps/native format/HDR） | ✅ | `CaptureCapabilities` 含 `gpu_payload/dirty_rects/max_fps/native_formats/hdr10/hlg/...`；`rsre capabilities` 输出编码器与已/未实现列表（CLI 未直接打印 capture caps，Rust API 可取） |
| CAP-009 权限请求与恢复（P0，明确错误码、可重试、丢失/撤销恢复或安全失败） | 🟡 | 合成后端 `PermissionRevokedAt`/`DeviceLostAt` 可注入，错误码 `PermissionDenied`/`DeviceLost`；引擎 DeviceLost 路径测试通过并安全收尾；无真实权限弹窗（X11 无此模型）、无自动重试/恢复 |
| CAP-010 HDR/色彩捕获（P1，HDR10/HLG 输入、元数据） | ❌ | X11 仅 8-bit BGRX；合成源 8-bit；无 HDR10/HLG 真实输入与元数据采集 |
| CAP-011 帧率控制（P0，1–120fps，偏差<5%） | 🟡 | 合成 `next_due_ns` 调度实测 20fps→20.007（90s soak）、20.286、X11 10fps 目标实测有丢/过期帧（debug 1920×1080 编码慢）；30fps 以下小尺寸偏差小，**高 fps 未验证** |
| CAP-012 设备热插拔（P1，恢复或安全降级） | ❌ | 无显示器/音频热插拔监听与重连；仅设备丢失时安全失败 |

## 7.2 帧契约与归一化（FRM）

| ID | 状态 | 证据 / 缺口 |
|---|---|---|
| FRM-001 NormalizedFrame 完整契约（P0） | ✅ | 字段 `pts/seq/width/height/stride/format/dirty_rects/color_metadata/payload`；单测与属性测试 |
| FRM-002 MediaClock 注入（P0） | ✅ | `Engine::with_clock`、`SyntheticClock` 暂停语义单测、引擎测试使用注入时钟；捕获后端 `start(Arc<dyn MediaClock>)` |
| FRM-003 格式转换 BGRA8↔NV12↔P010；GPU 优先失败回退 CPU（P0） | 🟡 | CPU：BGRA8→NV12、NV12→BGRA8、P010→NV12/BGRA 与 tone-map 路径有单测/属性测试；**未实现 NV12/BGRA→P010 输出**（无 10-bit 编码）；**无 GPU 路径/回退** |
| FRM-004 seq 统一分配（P0，可检测 gap） | ✅ | 归一化层分配单调 seq；`normalizer::tests` 覆盖；丢帧在路由器指标统计（seq gap 可用于外部观测） |
| FRM-005 分辨率/旋转/DPI 变化安全重建编码器或分段（P0） | ❌ | 归一化可处理单帧旋转/尺寸变化并标全脏，但**引擎运行中不重建编码器/不触发分段**；尺寸变化后 `encoder.submit` 返回 `INVALID_FRAME`，走错误收尾（文件可播但录制终止） |
| FRM-006 stride 与负 stride（P0） | ✅ | 单元 `negative_stride_bottom_up_bgra_is_supported`、`bottom_up_negative_stride_is_normalized_to_top_down`；属性测试随机 padding；负 stride 仅允许 BGRA8 的校验测试 |
| FRM-007 HDR 色彩转换（P1，HDR10/HLG→SDR 可配、色彩正确） | 🟡 | `tone_map_hdr` 可配，P010→NV12 对 SDR/limited range 有单测；无 HDR10/HLG 真实素材与色度计验证 |
| FRM-008 帧元数据透传（P1） | 🟡 | PTS/脏区/色彩元数据保留在 `NormalizedFrame` 并传入编码器；封装层仅写 BT.709 SDR 标志与标题/软件版本，**未写 HDR 静态元数据**，编码器不使用脏区/ROI |

## 7.3 路由与背压（RT）

| ID | 状态 | 证据 / 缺口 |
|---|---|---|
| RT-001 有界队列（P0，默认 2–4，内存有界可配） | ✅ | 默认 `queue_capacity=3`，校验 1..=64；`VecDeque` 上限；单测/属性测试 |
| RT-002 三种 OverflowPolicy（P0，行为有测试） | ✅ | DropOldest/CoalesceDirty/Backpressure 单测 + 随机属性测试 |
| RT-003 max_frame_age 与降级（P0） | 🟡 | 过期帧 push/pop 丢弃有单测；持续过载信号单测；引擎收到 `SustainedOverload` 后发 `Degraded`/`Overload` 并把 fps 降 25%（下限 10）代码存在，但**无强制持续过载的引擎端到端测试** |
| RT-004 CoalesceDirty（P1，脏区合并正确） | ✅ | `coalesce_dirty_merges_evicted_frames_into_next` 单测 |
| RT-005 背压指标（P0） | ✅ | `MetricsSnapshot` 含 queue_depth/queue_capacity/frames_dropped/frames_coalesced/frames_expired/overloads |
| RT-006 暂停/恢复时间轴（P0） | ✅ | 时钟暂停单测；引擎 `pause_excludes_time_from_media_timeline` 集成测试；100 次暂停/恢复周期测试通过 |
| RT-007 多实例队列隔离（P1） | ✅ | 每 Engine 独立 `FrameRouter`；`two_engines_record_independently...` 测试 |

## 7.4 视频编码（ENC）

| ID | 状态 | 证据 / 缺口 |
|---|---|---|
| ENC-001 VideoEncoder 契约（P0） | ✅ | `submit` 按值所有权、`poll_packet` 非阻塞、`flush` 取回全部包；FFmpeg 交叉验证测试 |
| ENC-002 硬件编码矩阵（P0） | ❌ | NVENC/VideoToolbox/VAAPI/QSV/AMF 均未实现，无硬件回退 |
| ENC-003 软件编码 openh264/rav1e（P0） | ❌ | 为遵守“绝对自研、核心零第三方依赖”**未引入** openh264/rav1e；以自研 H.264 Baseline 编码器替代（⚠与 PRD 字面要求不一致） |
| ENC-004 编码格式 H.264；HEVC/AV1 可选（P0） | 🟡 | H.264 Baseline ✅ 自研并经 FFmpeg 解码验证（IDR 为 Intra16x16 帧内预测+变换编码，P 帧为多尺度运动搜索/补偿+残差；支持大范围场景突变自动提升 IDR）；Main/High 与 HEVC/AV1 ❌（显式 `ENCODER_UNSUPPORTED`，PRD 标注可选的 HEVC/AV1 未实现） |
| ENC-005 编码参数配置（P0，分辨率/fps/码率/关键帧/质量模式/profile） | 🟡 | 分辨率/fps/码率/关键帧间隔/profile(Baseline) 可配；**无质量模式档位**；码率控制为按 bpp 估算初始 QP + QP 反馈，高熵合成图案实测 42.13/22.24/182.55Mbps（1080p/1440p/4K，均高于 8Mbps 目标） |
| ENC-006 extradata/codec params（P0） | ✅ | 输出 avcC（含 SPS/PPS）供 MP4/MKV 使用；FFmpeg 解码验证 |
| ENC-007 关键帧请求（P0） | ✅ | ``request_keyframe`/force 原子标志与每帧场景突变检测强制 IDR；分段、引擎与硬切回归测试触发 IDR |
| ENC-008 运行时选择与回退（P0，硬件失败切软件） | 🟡 | `create_video_encoder(codec, profile, preference)` 能力发现与显式拒绝；因无硬件后端，**硬件失败自动切软件不存在**（仅软件自研实现） |
| ENC-009 低延迟模式（P1，端到端<100ms） | ❌ | 无低延迟模式配置；未测量端到端延迟（入队到落盘） |
| ENC-010 多档位与 ROI（P2） | ❌ | 未实现多码率档位/ROI 码率分配 |

## 7.5 音频（AUD）

| ID | 状态 | 证据 / 缺口 |
|---|---|---|
| AUD-001 AudioCapture 契约（P0，可注入模拟设备） | ✅ | 契约 + `SyntheticAudioSource` 可配置频率/采样率/声道；`create_audio_source` 工厂 |
| AUD-002 采样计数 PTS（P0） | ✅ | `synthetic_audio_pts_follow_sample_count`、`sample_counting_clock_advances_exactly` 单测；引擎音频线程按采样计数生成 PTS |
| AUD-003 重采样与格式统一（P0） | ✅ | 流式线性重采样、通道转换有单测与随机属性测试（输出帧数、样本界）；统一 S16LE PCM |
| AUD-004 共享 MediaClock；同步偏差 P95<40ms（P0） | 🟡 | 与视频使用同一 `MediaClock` 基线；修正漂移指标（估算同一时刻两流时间轴位置，而非直接比较不同发包周期的最新 PTS）后，**90s soak P95 9.83ms（平均 0.42ms、峰值 27.94ms）**；2 小时测试未执行 |
| AUD-005 音源选择与混音（P0） | 🟡 | 合成源、混音与独立音量单测通过；Windows WASAPI 系统回环/麦克风（默认端点或指定端点 ID/序号）与多声道掩码下混已实现并通过交叉编译、格式/5.1/7.1 下混单测与 Windows CI 枚举冒烟，但未在真实声卡上验证；Linux 系统回环未实现返回 `AUDIO_UNAVAILABLE`；ALSA 非阻塞读取已实现但无 `/dev/snd` 未实机验证 |
| AUD-006 AEC（P1，可开关，无明显回声） | 🟡 | 1024 taps/声道鲁棒 NLMS（双讲步长抑制，滞后块更新）：48kHz 600 样本延迟衍射收敛 >12dB、双讲保持单测；`--aec` 接入引擎；无真实扬声器/麦克风声学验证 |
| AUD-007 音频设备丢失恢复（P0） | ❌ | ALSA 读错误返回错误/安全失败；无自动重连；未做真实设备拔出测试 |
| AUD-008 多轨输出（P1） | ✅ | MKV 写入视频 + 独立系统/麦克风 PCM 轨（track 2/3）；`tests/mux_ffmpeg.rs`、引擎集成测试、soak ffprobe 确认 3 streams |
| AUD-009 音频编码 AAC/Opus/PCM（P0） | 🟡 | PCM S16LE ✅；AAC/Opus ❌（配置可解析，但兼容性检查/Muxer 校验显式拒绝） |

## 7.6 封装（MUX）

| ID | 状态 | 证据 / 缺口 |
|---|---|---|
| MUX-001 Muxer 契约与 codec 参数（P0） | ✅ | `configure(codec params/extradata/timebase)/write_packet/finish`；写前校验 |
| MUX-002 容器矩阵 MP4/MKV/WebM、主流播放器可播、支持 seek（P0） | 🟡 | MP4 fragmented/faststart（含 >4GiB `co64` 代码路径，co64 分支有单测）与 MKV 经 FFmpeg 解码验证；WebM ❌；仅 FFmpeg 验证，未用 VLC/mpv/QuickTime 人工播放；MKV Cues 与 faststart 索引已写但未做独立 seek 工具测试 |
| MUX-003 PTS 归并 max_interleave_delay（P0） | ✅ | `Interleaver` 单测 + 音频/视频 MKV 集成测试；`max_interleave_delay` 配置校验 ≤2s |
| MUX-004 DTS 单调与 B 帧（P0） | 🟡 | 无 B 帧输出（DTS=PTS 单调有保证）；**未实现 ctts / B 帧重排播放验证** |
| MUX-005 崩溃安全 fMP4/MKV，kill -9 后可播（P0） | 🟡 | fragmented MP4 100 次 kill -9 100/100 ffmpeg 可播（`reports/kill9_100.txt`）；**MKV kill -9 未统计验证**；faststart 预期中断不可播（设计如此） |
| MUX-006 分段录制（P0，按时间/大小，关键帧边界） | ✅ | 时间分段引擎测试 + CLI 分段测试（3 段/2 段均 ffmpeg 可播）；按字节阈值代码实现但本测试未专门覆盖字节阈值触发（可配置）；边界为关键帧 |
| MUX-007 faststart 与元数据（P1：标题、创建时间、软件版本） | 🟡 | faststart 测试通过（moov 在 mdat 前，可播）；>4GiB 自动切换 `co64` + largesize `mdat`（单测覆盖字段编码，未实际构造 >4GiB 文件端到端验证）；标题与 `©too` 软件版本写入并 ffprobe 验证；**创建/修改时间写 0（未写真实时间）** |
| MUX-008 多轨（P1，多视频/多音频） | 🟡 | MKV 多音频轨（2 条 PCM）验证通过；**多视频轨不支持**（`MuxerConfig.video` 为单轨 `Option`） |
| MUX-009 容器错误处理（P0，磁盘满/写失败安全失败并 finalize） | 🟡 | 注入 sink 的 DiskFull 测试通过（写包返回错误、`finish` 幂等不 panic）；引擎运行中真实 ENOSPC 未注入端到端验证；错误路径调用 finish |

## 7.7 引擎与生命周期（ENG）

| ID | 状态 | 证据 / 缺口 |
|---|---|---|
| ENG-001 多线程引擎（P0） | ✅ | capture/encode/audio/mux 四独立线程 + 有界通道；`tests/engine_recording.rs` |
| ENG-002 生命周期状态机（P0） | ✅ | Idle/Recording/Paused/Stopping/Error；重复 pause/resume/stop/start 幂等/明确错误测试 |
| ENG-003 有序关闭（P0） | ✅ | stop 顺序 capture→encode(flush)→audio→mux(finish)；源码与测试 |
| ENG-004 错误 finalize（P0） | ✅ | DeviceLost 故障注入测试：记录错误、文件可播、资源释放归零；mux finish 幂等 |
| ENG-005 降级阶梯（P0：GPU 零拷贝→GPU 拷贝→CPU；硬件→软件；事件可观测） | ❌ | 无 GPU/硬件路径；仅存在软件路径与过载降帧（不等价于 GPU/硬件阶梯） |
| ENG-006 停止超时（P0：2s 内返回；超时安全释放） | 🟡 | 1.9s 预算 + `StopTimeout` 已实现；集成测试断言正常停止快；**超时分支未做故障注入测试**；超时后线程为分离等待退出，非强制终止（文档已披露） |
| ENG-007 暂停/恢复（P0） | ✅ | 状态切换、时间轴连续、100 次循环测试通过 |
| ENG-008 多实例（P1） | ✅ | 两引擎并行录制测试；各自输出与资源隔离；FFI 单进程多句柄设计支持（未单独压测） |
| ENG-009 热插拔与动态重配（P1） | ❌ | 未实现 |
| ENG-010 资源治理（P0） | ✅ | 全局计数 active_instances/threads/buffers/file_handles/gpu_resources；多测试断言停止后为 0；GPU 资源恒 0（无 GPU 路径） |

## 7.8 可观测性（OBS）

| ID | 状态 | 证据 / 缺口 |
|---|---|---|
| OBS-001 核心指标（P0：FPS、丢帧、队列、编码延迟、音画漂移、内存、GPU） | 🟡 | 指标字段齐全（GPU 为 `null`，无 GPU 路径；RSS 用 Linux `/proc/self/statm`，非 Linux 平台未实现）；实测数据见性能报告（音画漂移 P95 超目标）；CLI 输出 metrics JSON |
| OBS-002 结构化日志、tracing 集成、按级别/目标过滤（P0） | 🟡 | 自研 JSON Lines 日志（ts_ns/level/target/message），按级别过滤；**未集成 tracing crate**（零第三方依赖约束），**无按 target 过滤**；进程级全局配置 |
| OBS-003 事件回调（P0） | ✅ | Rust `subscribe`（panic 隔离）+ FFI 事件轮询队列；测试覆盖状态/错误/分段事件 |
| OBS-004 诊断包（P1） | ✅ | `export_diagnostics` + CLI `--diagnostics`/`diagnose`；测试验证脱敏与文件产出 |
| OBS-005 性能剖析（P2，内置阶段耗时） | ❌ | 无内置 profiler/分阶段耗时剖析（仅有编码延迟、首帧等指标） |

## 7.9 错误处理（ERR）

| ID | 状态 | 证据 / 缺口 |
|---|---|---|
| ERR-001 错误类型层次（P0） | ✅ | `ErrorKind` 九类 + `ErrorCode` 分层编号（1xxx 配置/捕获、2xxx 编码、3xxx 封装、4xxx 引擎、5xxx 音频、6xxx 帧、7xxx IO、9xxx 内部） |
| ERR-002 不 panic、不吞错（P0） | 🟡 | 公共 API 返回 `Result`；FFI 边界 `catch_unwind`；事件订阅 panic 隔离；畸形输入测试 1000 组无 panic；但未做覆盖率引导模糊/所有公共 API panic 审计 |
| ERR-003 错误恢复（P0） | 🟡 | DeviceLost 安全失败并保留可播文件；无自动恢复/重试；PermissionDenied 仅合成路径；编码器失败走致命收尾 |
| ERR-004 超时控制（P0：捕获/编码/封装均超时） | 🟡 | 捕获 wait 有界、router/mux 通道有超时、stop 总预算 1.9s；**编码为同步 CPU 调用无独立超时**；文件写入系统调用无应用层超时 |
| ERR-005 降级错误上报（P0） | 🟡 | 过载降级发 `Degraded`/`Overload` 事件；未验证降级日志与端到端行为（无过载端到端测试） |

## 7.10 平台与兼容（PLT）

| ID | 状态 | 证据 / 缺口 |
|---|---|---|
| PLT-001 Windows（P0） | 🟡 | GDI 多显示器/区域/`PrintWindow` 优先窗口/软件光标、原生 Win32 GUI、GDI 中文标注、WASAPI 默认/指定端点与多声道下混已实现；GitHub Actions `windows-latest` 通过真实主屏录制、GUI 冒烟、中英文标注冒烟；WASAPI 真实声卡、多屏/光标/PrintWindow 运行时待实机验证；DXGI/WGC、窗口尺寸变化重建编码器、AAC/MP4、NVENC/QSV/AMF 未实现 |
| PLT-002 macOS（P0） | ❌ | 未实现 ScreenCaptureKit/VideoToolbox；GitHub Actions `macos-15` 已通过编译、Clippy、完整测试与合成源冒烟 |
| PLT-003 Linux X11（P0） | ✅ | Ubuntu 22.04 x86_64 实测；VAAPI 可选未实现（不强制） |
| PLT-004 Linux Wayland（P0） | ❌ | PipeWire Portal 未实现 |
| PLT-005 ARM64（P1；Apple Silicon P0） | ❌ | 未构建/未验证 ARM64；macOS 未实现 |
| PLT-006 无 GPU 环境（P0） | ✅ | 本机无 GPU，纯 CPU 采集+编码+封装全链路测试/实测通过 |
| PLT-007 HDR/色彩（P1） | ❌ | 无 HDR10/HLG 捕获、编码、封装（仅 P010→SDR 转换路径） |
| PLT-008 权限与沙箱（P0） | 🟡 | 仅用 X11/ALSA 或 Win32 GDI/WASAPI 必要访问，无提权；Wayland/平台沙箱行为未实现/未验证 |

## 7.11 API 与集成（API）

| ID | 状态 | 证据 / 缺口 |
|---|---|---|
| API-001 稳定公共 API（P0） | 🟡 | 模块重导出集中于 `lib.rs`，0.1.0 尚未冻结 semver；`CaptureCapabilities.platform` 为字符串不泄漏平台类型，但 `capture::x11` 等模块可被直接访问；无 API 评审记录 |
| API-002 unsafe 边界（P0） | ✅ | 公共 Rust API 无 `unsafe`；`unsafe` 仅在 `audio/alsa.rs`、`ffi.rs`、`bin/rsre.rs` 信号注册，均有 `SAFETY:` 注释/安全论证（见安全报告） |
| API-003 文档与示例（P0：5 分钟 hello world） | 🟡 | README 快速开始 + docs + examples + `cargo doc` 可生成；未做 rustdoc 逐项文档覆盖评审；GUI 示例仅编译检查（环境 Tk 崩溃） |
| API-004 feature 裁剪（P0） | ✅ | `x11/h264/mp4/mkv/ffi` 均实际条件编译：关闭对应模块时不编入，工厂返回明确错误（`BACKEND_UNSUPPORTED`/`ENCODER_UNSUPPORTED`/`MUX_UNSUPPORTED`），并新增禁用路径单测；`scripts/ci.sh` 覆盖空特性 + 每个单独特性的 `cargo check --all-targets` 与 `cargo test --lib` |
| API-005 FFI/C 绑定 + 至少一种语言绑定（P1） | ✅ | `include/rsre.h` + `src/ffi.rs`（默认启用）+ Python ctypes 绑定；C 示例编译运行、Python 示例实测、Rust FFI 测试 3 项通过 |
| API-006 集成示例（P0：命令行、桌面应用、多显示器、分段） | 🟡 | 四类示例均提供；CLI/分段/多显示器（单屏路径）实测；**桌面 Tkinter GUI 因本机 Xvfb+Tk 自身 xcb 崩溃仅做 `py_compile`，未运行验证** |

## 7.12 安全与隐私（SEC）

| ID | 状态 | 证据 / 缺口 |
|---|---|---|
| SEC-001 权限最小化（P0） | 🟡 | 仅申请 X11 显示连接与麦克风 ALSA 访问，无额外权限；X11 无授权弹窗（平台限制）；权限用途已在文档解释 |
| SEC-002 数据不上传（P0） | ✅ | 源码审计无 HTTP/上传/遥测代码；唯一 socket 为 X11 本地连接；无隐藏网络行为 |
| SEC-003 日志脱敏（P0） | ✅ | 默认不输出路径/窗口标题；`diagnostics_bundle_redacts_sensitive_fields` 测试；可显式 `--log-sensitive`；诊断包字段已核对 |
| SEC-004 依赖审计（P0） | 🟡 | 第三方依赖 0、`Cargo.lock` 提交、无 `build.rs`；已附带 `LICENSE-MIT` 与 `LICENSE-APACHE` 全文；**未执行独立依赖审计工具/评审** |

## 7.13 测试与质量（TEST）

| ID | 状态 | 证据 / 缺口 |
|---|---|---|
| TEST-001 确定性测试（时钟/模拟后端/编码器/封装器注入） | ✅ | `SyntheticClock`、`Engine::with_clock`、`with_capture_factory`、`SyntheticBackend` 故障、`MemorySink`、`FailingSink`；真实自研编码器用于确定性测试（无 mock 编码器） |
| TEST-002 策略测试（三种 overflow + PTS 归并） | ✅ | router 单测 + properties + `Interleaver` 单测 |
| TEST-003 跨平台 CI（三平台构建+测试） | ✅ | `.github/workflows/ci.yml` 在 Ubuntu 22.04 / Windows / macOS 执行 release 构建与完整测试（含 FFmpeg oracle）、严格 Clippy 与 Rustdoc/MSRV 检查；Windows 含真实 GDI 主屏捕获、GUI 冒烟与隐藏 GUI 录制冒烟 |
| TEST-004 性能基准与回归检测（P0） | 🟡 | `rsre-bench` + `reports/performance.json` 已运行并出报告；新增 `scripts/perf_gate.py` 与 `reports/performance_baseline.json` 做 >5% 回归比较（手工执行，未接入强制 CI 阻断）；性能目标未达标 |
| TEST-005 长稳测试 8 小时（P0） | ❌ | 仅运行 90 秒 soak（`reports/soak_90s.txt`，无丢帧、RSS 峰值约 5.3MB、可解码、音画漂移 P95 9.83ms）；8h 未执行 |
| TEST-006 兼容性矩阵（P0） | 🟡 | `docs/compatibility-matrix.md` 已列出实测矩阵与未实现项；未覆盖 OS×GPU×编码器×容器全组合（大量组合不存在） |
| TEST-007 模糊与混沌（P1：畸形帧、磁盘满、权限撤销、设备拔出、kill -9） | 🟡 | 确定性畸形输入 1000 组、mux DiskFull、DeviceLost 故障注入、100 次 kill -9 已做；权限撤销/设备拔出仅合成代码路径无端到端；无覆盖率引导 fuzzing |

## 8. 非功能需求核对（8.1–8.6）

| 条目 | 状态 | 实测/说明 |
|---|---|---|
| 8.1 默认 1080p60，支持 720p30–4K60 | 🟡/❌ | 分辨率可配并支持 1080p/1440p/4K 编码；但 1080p 编码 31.00fps、1440p 20.92fps、4K 8.00fps，均未实时；720p30 未专门跑但小尺寸可达 |
| 8.1 端到端延迟 <100ms 硬 / <250ms 软 | ❌ 未测量 | 无端到端测量；仅有编码阶段延迟（360p soak avg 2.73ms/p95 3.66ms） |
| 8.1 CPU 占用 ≤8% 硬 / ≤35% 软（4 核参考机） | ❌ 未测量 | 未做 CPU% 采样；无 4 核/硬件路径 |
| 8.1 内存 <250MB（1080p60 不含显存） | 🟡 | 编码器基准峰值 RSS 13.3MB（1080p）、50.9MB（4K）；90s 360p 完整引擎峰值约数 MB；1080p60 完整引擎未测 |
| 8.1 GPU 占用 <15% | ⚪ | 无 GPU 路径 |
| 8.1 首帧 <1s | ✅（有限场景） | 启动到首帧归一化 metric：soak 合成 2.57ms；X11 debug 1920×1080 ~233ms；未在 1080p60 完整引擎测 |
| 8.1 默认码率 8Mbps，可配 2–20Mbps | 🟡 | 默认与配置支持（校验更宽 0.1–100Mbps）；按媒体时长修正口径后实测高熵图案 42.13/22.24/182.55Mbps（1080p/1440p/4K 均未达 8Mbps），**码控未达标** |
| 8.1 关键帧间隔 2s 可配 | ✅ 配置/机制 | 默认 2000ms；`keyframe_then_pskip`/分段测试触发；未对 2s 精确定时做统计验证 |
| 8.2 8 小时无崩溃/无泄漏 | ❌ 未执行 | 90s 采样无异常不能替代 |
| 8.2 崩溃后可播放率 >99% | ✅ 本场景 | 100/100 fragmented MP4（合成源）；MKV/faststart/X11 未统计 |
| 8.2 正常负载丢帧 <0.1% | ✅ 有限场景 | 90s soak 0/1801；X11 debug 1920×1080 10fps 有 1 过期帧（小样本，非正常 release 负载） |
| 8.2 音画同步 P95 <40ms（2 小时） | 🟡 | 90s 合成源 P95 9.83ms 达标；2h 未测 |
| 8.2 错误恢复成功率 >95% | ❌ 未测量 | 无自动恢复路径 |
| 8.2 停止耗时 <2s | 🟡 | 1.9s 预算与测试断言通过；无分布统计/超时注入 |
| 8.3 兼容性（OS/GPU/编码器/容器/工具链/架构） | 🟡 | Linux X11、Windows GDI/WASAPI（CI 编译与主屏捕获/GUI 冒烟）、macOS 编译与合成源录制冒烟已进 CI；DXGI/WGC、macOS 原生采集、多架构与全组合见兼容性矩阵 |
| 8.3 Rust MSRV | ✅ | 声明 `rust-version=1.80`；CI `msrv` 任务用 Rust 1.80.0 验证 `cargo check --all-targets --all-features` |
| 8.4 不上传/权限最小化/日志脱敏/遥测关闭/依赖审计 | 🟡 | 前三项与遥测关闭已实现并测试（权限最小化为平台限制）；零第三方依赖且已提供 LICENSE 全文，缺独立评审 |
| 8.5 trait 边界/unsafe 集中/单测覆盖>70%/API 文档示例/变更日志/注入/共享契约测试 | 🟡 | trait 边界与注入 ✅；unsafe 集中有 SAFETY ✅；文档/变更日志/示例 ✅（GUI 未运行）；**覆盖率未用工具测量，不能声称 >70%**；**平台实现未共享同一套契约测试**（X11 与合成各有测试） |
| 8.6 feature 裁剪/依赖受控/锁文件/增量编译<30s | 🟡 | 第三方依赖 0、锁文件提交；`x11/h264/mp4/mkv/ffi` 均已按 feature 实际裁剪并进入 CI 特性矩阵；增量 debug 构建实测数秒，release 全量耗时未记录、无 30s 门禁；三平台 `cargo check --all-targets --all-features` 已进 CI |

## 9. 交付物核对（4.5 / 9.4）

| 交付物 | 状态 | 位置 / 缺口 |
|---|---|---|
| 核心 crate `rsre` | ✅ | `Cargo.toml` 零第三方依赖；`rlib/cdylib/staticlib` |
| API 文档（rustdoc + 架构说明 + 错误码说明） | 🟡 | `docs/architecture.md`、`docs/error-codes.md` 已完成；rustdoc 可通过 `cargo doc --no-deps` 生成，但公共项文档覆盖未逐项评审 |
| 用户指南 | ✅ | `docs/user-guide.md`（快速开始/配置/平台差异/故障排查） |
| 集成示例（CLI/桌面/多显示器/分段） | 🟡 | 四类均存在；桌面 GUI 为原生 Win32 `rsre-gui.exe`（Windows CI 构造与隐藏录制冒烟通过），多显示器仅单屏实跑 |
| 测试套件（单元/属性/集成/长稳/模糊/混沌） | 🟡 | 单元 56、集成 28（含属性、FFmpeg oracle、场景突变、封装、鲁棒性、X11）、90s 长稳、100 次 kill -9；缺 8h 长稳、覆盖率引导 fuzzing、真实权限撤销/拔出端到端 |
| 基准套件（1080p60/1440p60/4K60 + 回归报告） | 🟡 | `rsre-bench` + `reports/performance.json` + `docs/performance-report.md` + `scripts/perf_gate.py` 5% 回归比较；未接入强制 CI 阻断 |
| 兼容性矩阵 | 🟡 | `docs/compatibility-matrix.md`；未实现平台/组合标 ❌，非全组合验证通过 |
| 性能报告（CPU/GPU/内存/延迟/丢帧/同步） | 🟡 | `docs/performance-report.md`；内存/丢帧/编码延迟/同步有实测，CPU%/GPU%/端到端延迟未测且性能目标未达 |
| 安全与许可证报告 | 🟡 | `docs/security-and-license.md`；零第三方依赖审计完成；`LICENSE-MIT`/`LICENSE-APACHE` 已补齐；缺独立评审 |
| CHANGELOG | ✅ | `docs/CHANGELOG.md`（含 Known Limitations） |

## 10. 发布门禁（9.5）逐条结论

| 门禁条件 | 是否满足 | 说明 |
|---|---|---|
| 所有功能需求通过验收 | ❌ | 大量 ❌/🟡（见上） |
| 所有非功能需求达标 | ❌ | 吞吐、码率、CPU/端到端延迟未达标/未测（90s 音画同步 P95 已达标，2h 未测） |
| 8 小时长稳通过 | ❌ | 未执行（仅 90s） |
| 100 次 kill -9 可播放率 >99% | ✅ 本场景 | 100/100（fragmented MP4 + 合成源）；非全容器/全平台 |
| 三平台 CI 全绿 | ✅ | GitHub Actions CI 在 Ubuntu 22.04 / Windows / macOS 15 执行完整测试、严格 Clippy 与冒烟，MSRV 1.80 任务通过；真实硬件与全组合另见兼容性矩阵 |
| 兼容性矩阵验证通过 | ❌ | 未覆盖 |
| 公共 API、安全、许可证评审通过 | ❌ | 未做独立评审；许可证全文已补齐 |
| 文档、示例、变更日志完整 | 🟡 | 文档/变更日志已写；GUI 示例未运行验证；rustdoc 未逐项评审 |
| 无未修复 P0/P1 缺陷 | ❌ | 已知 P0/P1 缺口（性能、音画漂移、平台/编码器缺失、FRM-005、热插拔、系统音频等）未关闭 |

**因此本版本 0.1.0 不得标记为“可发布/完整满足 PRD”。** 若要继续推进到 PRD 完整交付，优先级最高的缺口为：三平台采集/硬件编码与降级阶梯、系统音频回环与 AAC/Opus、运行中分辨率变化安全重建、性能（H.264 编码吞吐/码控/关键帧体积/音频调度）、8h 长稳、真实硬件兼容矩阵与独立评审（三平台 CI 已接入）。
