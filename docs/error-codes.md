# 错误码、事件与日志说明

## 1. 错误模型

`RsreError { kind, code, message, source }`（`src/error.rs`）：
- `kind`：`Config / Capture / Encode / Mux / Engine / Audio / Frame / Io / Internal`，用于匹配错误层次。
- `code`：稳定的数字错误码（见下表）与规范名 `code().name()`；Rust `code()` 返回 `ErrorCode`，`message()` 面向开发者、不包含堆栈/SQL/内部路径。
- FFI 中操作函数返回 `0` 或正数错误码，`rsre_error_name(code)` 返回规范名，`rsre_last_error_message()` 返回线程局部错误消息。

## 2. 错误码表

| 数字 | 规范名 | 类别 | 含义 / 触发示例 |
|---:|---|---|---|
| 1000 | `INVALID_CONFIG` | 配置 | 配置越界（fps、码率、队列、关键帧间隔、分片间隔、interleave 等）；FFI `struct_size` 不匹配或字段编码未知 |
| 1001 | `CAPTURE_UNAVAILABLE` | 捕获 | 采集后端不可用（如 `DISPLAY` 不存在、无 X11 连接） |
| 1002 | `PERMISSION_DENIED` | 捕获 | 权限被拒绝（合成故障 `PermissionRevokedAt` 可注入；Linux X11 无独立权限弹窗，Xauthority 拒绝会表现为捕获不可用） |
| 1003 | `SOURCE_NOT_FOUND` | 捕获 | 指定显示器/窗口 ID 不存在、窗口不可见或无法定位 |
| 1004 | `DEVICE_LOST` | 捕获 | 采集中设备丢失（显示器断开、窗口销毁、合成故障 `DeviceLostAt`）；已录文件经 finish 收尾后可播放 |
| 1005 | `TIMEOUT` | 通用 | 超时（如启动时首帧 1s 内未到达） |
| 1006 | `BACKEND_UNSUPPORTED` | 平台 | 后端能力不支持（如平台无对应实现时的兼容性报错） |
| 1007 | `INVALID_REGION` | 捕获 | 区域矩形为空、越界或非法 |
| 2000 | `ENCODER_UNSUPPORTED` | 编码 | 不支持的编码器/profile（HEVC、AV1、H.264 Main/High、硬件编码器） |
| 2001 | `ENCODER_INIT` | 编码 | 编码器初始化失败（如尺寸非法、奇数宽高、超出 7680×4320/36864 宏块上限） |
| 2002 | `ENCODER_FAILED` | 编码 | 运行中编码失败 |
| 3000 | `MUX_UNSUPPORTED` | 封装 | 不支持的容器/组合：WebM、MP4+音频、非 PCM 音频、未知 codec 配置 |
| 3001 | `MUX_IO` | 封装 | 容器写入 I/O 错误（非磁盘满） |
| 3002 | `MUX_INVALID_TRACK` | 封装 | 写入/配置的 track id 不存在或重复 |
| 3003 | `MUX_FINALIZED` | 封装 | 已 `finish()` 后继续写包 |
| 3004 | `DISK_FULL` | 封装 | 写入返回 `ENOSPC` 或注入的磁盘满故障；错误传播到引擎，文件已尽力 finish |
| 4000 | `INVALID_STATE` | 引擎 | 当前状态不允许该操作（如 Idle 时 pause、Recording 时 start） |
| 4001 | `ALREADY_STARTED` | 引擎 | 重复启动（按状态机返回 `InvalidState`/已启动语义） |
| 4002 | `NOT_STARTED` | 引擎/捕获 | 未启动就调用采集/停止等（重复 stop 本身幂等，不返回该错误） |
| 4003 | `STOP_TIMEOUT` | 引擎 | `stop()` 在 1.9s 预算内未等到全部线程结束；状态置 Error，`last_error` 记录，线程均在有限阻塞点等待后自行退出 |
| 5000 | `AUDIO_UNAVAILABLE` | 音频 | 音频不可用：Linux 系统音频回环/PipeWire monitor 或 macOS 音频未实现；Windows 指定音频设备不受支持或默认端点初始化失败；本机无 libasound/无声卡设备；音频 disabled 却创建源 |
| 5001 | `AUDIO_FORMAT` | 音频 | 采样率/声道/采样格式不支持或 PCM 长度非法 |
| 6000 | `INVALID_FRAME` | 帧 | 帧字段/stride/负载长度非法、旋转角度不是 0/90/180/270、编码器收到几何不匹配的帧 |
| 7000 | `IO` | I/O | 通用文件 I/O 失败（目录不存在、权限不足等） |
| 9000 | `INTERNAL` | 内部 | 不应到达的内部错误（如向 X11 后端传入合成源） |

> 说明：`config.rs::compatibility_error()` 在启动前显式拒绝：HEVC/AV1、非 Baseline、P010 输出、WebM、非 PCM S16LE 音频、音频+非 MKV 容器；`MUX_UNSUPPORTED`/`ENCODER_UNSUPPORTED`/`AUDIO_UNAVAILABLE`/`MUX_UNSUPPORTED(WebM)` 为实际返回码。`ALREADY_STARTED`/`TIMEOUT`/`ENCODER_FAILED` 等码已定义并在相应路径使用或保留；具体触发点以代码为准。

## 3. 错误处理原则

- 公共 Rust API 不 `panic`（订阅者 panic 被 `EventBus` 捕获隔离；FFI 边界 `catch_unwind`）；错误均返回 `Result` 并传播到 `start()/stop()` 调用方或事件总线。
- 录制线程遇到致命错误（捕获丢失、编码失败、mux 写入失败等）调用 `Shared::fail()`：只记录第一个致命错误，发出 `Event::Error`，置停止标志并把 Recording/Paused 迁移到 Error；`stop()` 随后完成有序关闭并返回该错误。
- 所有阻塞等待有界：捕获 `next_frame` 最多 5ms；router 条件变量超时；mux 通道 `recv_timeout`；`stop()` 预算 1.9s。
- 降级不视为致命错误：路由持续过载触发 `Event::Degraded`（采集帧率 25% 递减，最低 10fps）与 `Event::Overload`，录制继续。

## 4. 事件（`Event::to_json()` 输出的 `type` 字段）

| type | 触发 | JSON 字段 |
|---|---|---|
| `state_changed` | 状态机迁移 | `from`, `to`（`idle`/`recording`/`paused`/`stopping`/`error`） |
| `degraded` | 运行期降级（如编码帧率下调） | `stage`, `from`, `to`, `reason` |
| `error` | 致命错误 | `code`, `name`, `message`, `recoverable` |
| `frame_drop` | 丢帧统计通知 | `reason`, `count` |
| `segment_rotated` | 分段切换到新文件 | `index`（从 2 开始，第一段在启动时隐式建立） |
| `device_changed` | 设备变化（预留给热插拔；当前无自动热插拔路径会发出） | `kind`, `action` |
| `overload` | 路由持续过载 | `queue_depth`, `dropped_total` |

订阅方式：Rust `engine.subscribe(|event| ...)`；FFI `rsre_engine_poll_event()` 从有界队列（4096 条，满时丢弃最旧）非阻塞轮询事件 JSON。

## 5. 结构化日志

- JSON Lines 日志：若配置 `log_file`（`EngineConfig::log_file` / `--log-file`）则追加写入该文件；同时始终保留在进程内存环形缓冲（最多 2000 条，`recent_logs()`），供 `export_diagnostics` 写入 `logs.jsonl`。**未配置 `log_file` 时不写 stderr**（CLI 的 stderr 仅用于错误与事件提示）。字段：`ts_ns`、`level`、`target`、`message`（实现见 `telemetry.rs::log`）。
- 级别：`error|warn|info|debug|trace`（`LogLevel` / `--log-level`）；按全局级别过滤。`configure_logging` 是进程级设置，多 Engine 实例共享最近一次配置（文档已知限制）。
- 脱敏：`log_sensitive=false`（默认）时诊断包中的输出路径/标题被替换或省略，日志不记录窗口标题；`--log-sensitive` / `log_sensitive=1` 才允许敏感字段。测试 `diagnostics_bundle_redacts_sensitive_fields` 覆盖。
- 诊断包 `export_diagnostics(dir)`：`config.json`、`logs.jsonl`（进程最近最多 2000 条日志（LOG_CAPACITY））、`metrics.json`、`system.json`，有 summary 时附 `summary.json`。
