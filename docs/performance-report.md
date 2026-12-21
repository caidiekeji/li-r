# 性能与稳定性实测报告

> 所有数字均来自本仓库在本机的实际运行产物：`reports/performance.json`、`reports/performance_stdout.txt`、`reports/soak_90s.txt`、`reports/soak_90s_rss.csv`、`reports/kill9_100.txt`。没有实测的项目在表中明确标为“未测量/未执行”，不做推断。

## 1. 测试环境

| 项 | 值 |
|---|---|
| 主机 | 云主机（2 vCPU，Intel Xeon Platinum 8457C，3.9 GiB RAM，无 `/dev/dri`、无 `/dev/snd`） |
| OS / 内核 | Ubuntu 22.04.5 LTS x86_64 / Linux 6.6.95 |
| 工具链 | rustc 1.100.1 / cargo 1.100.1；release profile：`opt-level=3`, `debug=1`, `lto=false`, `codegen-units=4`, `panic=unwind` |
| 显示环境 | Xvfb + Openbox，`DISPLAY=:99.0`，1920×1080，单个 X11 显示器 `VNC-0` |
| 验证 oracle | 系统 FFmpeg / ffprobe 4.4.2（仅测试与脚本使用，不在引擎运行链路） |

## 2. 编码器基准（`rsre-bench`，release）

命令：`./target/release/rsre-bench --frames 60 --keyframe-ms 2000 --bitrate-mbps 8 --out reports/performance.json`

方法：`rsre-bench` 在计时区外生成 1920×1080/2560×1440/3840×2160 的 NV12 合成运动画面（每帧像素都变化的渐变+移动条），计时区仅包含 `H264Encoder::submit` + `poll_packet`（提交一帧并取完当帧可产生的包）。60 帧含 1 个 IDR（Intra16x16 帧内预测+变换编码）和 59 个 P 帧（多尺度运动搜索/补偿+残差）；不含采集、归一化、音频、封装、磁盘写入与 FFI 开销。合成图案熵很高（最坏情况），不能代表静态桌面共享/文档场景。

| 分辨率@目标 | 编码帧率 | 实时倍率 | 每帧耗时 avg / p50 / p95 / max | 首帧(IDR)字节 | 60 帧总输出 | 平均码率 | 峰值 RSS | `ok` |
|---|---:|---:|---|---:|---:|---:|---:|---|
| 1920×1080@60 (1080p60) | **31.00 fps** | 0.52× | 29.18 / 28.96 / 30.89 / 35.25 ms | 52,436 B | 5,266,122 B / 1.936 s | **42.13 Mbps** | 13,604 KiB | true |
| 2560×1440@60 (1440p60) | **20.92 fps** | 0.35× | 42.33 / 41.92 / 44.05 / 49.47 ms | 31,291 B | 2,779,464 B / 2.868 s | **22.24 Mbps** | 22,920 KiB | true |
| 3840×2160@60 (4K60) | **8.00 fps** | 0.13× | 112.60 / 112.71 / 116.00 / 130.55 ms | 96,039 B | 22,818,597 B / 7.497 s | **182.55 Mbps** | 52,100 KiB | true |

当前版本包含 x86_64 SSE2 SAD 快速路径（保留标量回退）、候选 MV 去重与 SAD 提前终止（best-so-far 剪枝）、按 bits-per-pixel 预算估算初始 QP、码控快速收敛（QP 上限放宽到 51），以及音画漂移指标的时间轴换算修正；首帧体积由最初 I_PCM 的约 3.1MB 降至 52KB（1080p）/96KB（4K）。**基准口径修正**：`rsre-bench` 旧实现把 `avg_bitrate_mbps` 除以编码墙钟时间（`wall_secs`），而 60 帧@60fps 的媒体时长固定为 1s，导致此前所有码率数字被低估约 `wall_secs` 倍（例如 1080p 22.16→42.13 Mbps）。现已改为按 `frames/fps` 媒体时长计算；`output_bytes` 未变，上表为修正口径后的实测值，旧文档中的码率数字作废。吞吐相对上一轮（31.56/21.12/8.12 fps）处于同机运行波动范围内。

对照 PRD 性能目标：

| 指标 | PRD 目标 | 实测 | 结论 |
|---|---|---|---|
| 1080p60 软件编码吞吐 | ≥60 fps 且 CPU ≤35%（4 核） | 31.00 fps（2 核 VM，未采 CPU%） | ❌ 未达标（吞吐不足；CPU 占比未测量） |
| 1440p60 / 4K60 | 支持 720p30–4K60 | 20.92 fps / 8.00 fps | ❌ 未达 60fps（能编码但非实时） |
| 码率控制（默认 8Mbps，可配 2–20Mbps） | 接近目标码率 | 合成高熵图案下 22.24–182.55 Mbps（1080p 42.13 / 1440p 22.24 / 4K 182.55） | ❌ 三档均显著高于 8Mbps 目标（未在真实桌面验证） |
| 内存（1080p60 <250MB） | <250MB | 峰值 RSS 13.3MB（1080p）/ 50.9MB（4K），仅编码器基准进程 | ✅ 本基准口径低于目标（不含完整引擎/OS回读缓冲；90s 完整引擎见 §3） |
| 关键帧间隔 2s | 可配置 | 60 帧/1.94–7.50s 内 1 个关键帧（PTS 时间窗口仅 1s，未跨过下一个 2s） | 🟡 配置与关键帧计数测试有；本基准仅 1s 媒体时长，不构成 2s 间隔验证 |
| GPU 占用 | <15%（硬件路径） | 无 GPU 路径 | — 不适用（未实现硬件编码） |
| 端到端延迟（含采集/编码/封装） | <100ms 硬 / <250ms 软 | 未测量 | ❌ 未验证；90s soak 的编码延迟 avg 2.73ms/p95 3.66ms 仅反映编码阶段 |
| CPU 占用 | ≤8% 硬 / ≤35% 软（4 核） | 未测量（无 `perf`/cgroup 采样；基准仅给吞吐） | ❌ 未验证 |

其他观察：
- 1080p 关键帧由最初 I_PCM 的约 3.1MB 降至约 52KB（4K 96KB）；但高熵合成图案按媒体时长计算的真实码率为 42.13/22.24/182.55 Mbps，三档均显著高于 8Mbps 目标，最大 QP=51 仍无法压到目标，需要块级跳编码/码率分配等更深入改造；静态桌面场景预期更低，但未测真实桌面码率。
- 合成高熵图案下 60 帧内 RSS 稳定，未见明显内存增长；基准存在运行间波动，不构成回归门禁。
- 新增 `scripts/perf_gate.py`：对 `reports/performance.json` 与 `reports/performance_baseline.json` 比较各分辨率 `frame_ms.avg`、`output_bytes`、`avg_bitrate_mbps`，任一项退化 >5% 返回非零；当前为手工门禁脚本，尚未接入强制 CI 阻断（基准受宿主机波动影响，建议在稳定基准机重复测量）。

## 3. 90 秒稳定性采样（`scripts/soak_test.sh 90`，**非 8 小时门禁**）

配置：合成视频 640×360 @20fps（目标 8Mbps 默认，2s 关键帧，fragment 500ms）+ 合成音频 48k/2ch，MKV 双独立 PCM 轨，约每 2s 采样 `/proc/<pid>/status`。原始数据：`reports/soak_90s.txt`、`reports/soak_90s_rss.csv`（已用升级后的编码器重跑）。

| 指标 | 实测 |
|---|---|
| 请求时长 / 实际 `elapsed_secs` | 90 s / 90.011 s；`duration_ms` 90,050 |
| 编码帧数 / 采集帧数 | 1801 / 1801（目标 20fps → 期望 1800；fps 20.009） |
| 丢帧 / 合并 / 过期 / 过载 | 0 / 0 / 0 / 0（drop_rate 0.000000） |
| 音频块 / 样本计数 | `audio_chunks` 9002（两源合计，每块 960 帧@48k，20ms 节拍）；`audio_samples` 8,641,920；`audio_dropped` 0 |
| 容器写入 | `packets_muxed` 10,803；`bytes_written` 51,058,599 B（视频编码 16,412,940 B + 双轨 PCM 等，较旧版 I_PCM 视频字节下降约 81%）；分段 1 |
| 编码延迟 | avg 2.73 ms，p95 3.66 ms，max 16.32 ms |
| 首帧延迟（start→首帧归一化完成） | 2.57 ms |
| 音画漂移（时间轴估算修正后） | 平均 ≈0.42 ms；**P95 9.83 ms**；峰值 27.94 ms |
| 峰值 RSS（2s 采样 45 次） | 5,440 KiB（≈5.31 MB）；结束时进程自报 5.37 MB |
| 峰值线程数 | 5（主线程 + 4 工作线程；结束时 `active_threads=0`、`active_buffers=0`、`file_handles=0`） |
| 可解码性 | ffmpeg `-xerror -v error` 零错误；ffprobe：h264 video + 2×pcm_s16le 48k stereo |
| 诊断包 | `--diagnostics` 已自动导出（见 `/tmp/rsre_soak_90/diag`） |

结论与缺口：
- 90 秒内无丢帧、无持续 RSS 增长迹象、资源计数归零、停止正常；但**8 小时连续录制未执行**，不能外推为无泄漏。
- 音画漂移指标修正后 90s 合成源 P95 为 9.83 ms（<40ms），平均 0.42 ms、峰值 27.94 ms；原 49.94 ms 主要来自直接比较不同发包周期（音频 20ms、视频 50ms）的最新 PTS 所产生的相位差。**2 小时长测仍未执行**，不能外推为长期同步稳定。
- “错误恢复成功率 >95%”未测量（无真实设备恢复路径）。

## 4. 混沌/崩溃测试

### 4.1 100 次 kill -9（`scripts/chaos_kill9.sh 100`，release CLI）

配置：fragmented MP4（`--fragment-ms 200`，320×180@20 合成源），每轮启动后在不同延迟（约 0.30s–0.705s）发送 `SIGKILL`，再对残留文件执行 `ffmpeg -v error -xerror -i file -f null -` 与 ffprobe 包计数。原始结果：`reports/kill9_100.txt`。

```json
{"test":"kill9","runs":100,"playable":100,"failed":0,"playable_but_empty":0,"out_dir":"/tmp/rsre_kill9_100"}
```

- 可播放率 **100/100（100%）**（目标 >99%）；0 个空文件；文件残留覆盖 100 个不同杀点。
- 范围限定：仅 fragmented MP4 + 合成源；未测试 MKV/faststart 被 kill -9（faststart 在 finish 前没有 moov，预期不可播放；MKV 设计上依赖已刷新的 Cluster 与回写 Duration，但未做 kill -9 统计），也未在 X11 真实采集上重复。

### 4.2 其他已执行的故障/可靠性测试

| 测试 | 结果 | 说明 |
|---|---|---|
| 磁盘满（mux 层注入 `DiskFull` sink） | 通过 | 写包返回 `DiskFull`；`finish()` 幂等不 panic（`engine_recording::muxer_disk_full_is_reported_and_finish_stays_safe`）；**引擎运行中真实 ENOSPC 注入未单独测试**（引擎层有配置级失败测试） |
| 捕获设备丢失（`DeviceLostAt(4)` 注入） | 通过 | `stop()` 返回 `DeviceLost`，发 `Error` 事件，已录文件 ffmpeg 可解码，资源计数归零（`capture_fault_finalizes_and_reports_error`） |
| 100 次暂停/恢复 + 3 次重启 | 通过 | 每轮 100 次 pause/resume（含重复调用幂等），3 个录制会话均编码 ≥1 帧，最终文件可解码，资源计数归零（`hundred_pause_resume_cycles_and_restarts_keep_resources_bounded`） |
| 权限撤销（`PermissionRevokedAt`） | 仅合成后端单元/代码路径；未单独引擎测试 | 返回 `PermissionDenied` 语义；无自动恢复 |
| 畸形输入迷你模糊测试 | 通过 | 1000 组随机畸形帧 + 非法编码/Mux 配置/track id：全部返回错误或安全忽略，无 panic（`tests/robustness.rs`） |
| 随机属性测试 | 通过 | 归一化几何/旋转/步长、BGRA↔NV12 往返误差、路由容量与 PTS 有序、重采样长度与样本界、配置校验与 JSON 转义（`tests/properties.rs`，5 项） |
| 停止耗时 | 集成测试断言 <2s；soak/CLI 正常退出 | 未单独用高精度计时统计 stop() 分布；超时路径返回 `StopTimeout` 的故障注入测试未单独覆盖 |

## 5. 真实 X11 采集冒烟（非性能基准）

| 场景 | 结果 |
|---|---|
| debug CLI：`DISPLAY=:99.0 rsre record --source primary --fps 10 --duration 1.0 -o x11.mp4` | 1920×1080 X11 实采；`frames_encoded=6`、`frames_expired=1`、`bytes_written=3,150,905`；ffprobe h264 1920×1080；ffmpeg 解码零错误 |
| release CLI：`examples/multi_monitor/record_all_displays.py /tmp/rsre_ex 0.8 10`（`display:0`） | 退出码 0；文件 3,150,974 B；ffprobe/ffmpeg 可解码（仅 1 个显示器） |
| 真实 1080p60 X11 端到端 | **未验证**；编码器基准在 2 核 VM 上 1080p 仅 31.00 fps，且未做 X11 60fps 抓取测试 |
| 多显示器并行 | **未验证**（本机只有 1 个 X11 显示器） |

## 6. 结论（对照 PRD 发布门禁）

| 门禁项 | 状态 |
|---|---|
| 1080p60 / 1440p60 / 4K60 基准与目标 | ❌ 基准已运行并出报告；吞吐与码率均未达目标 |
| 8 小时长稳 | ❌ 未执行（仅 90 秒采样） |
| 100 次 kill -9 恢复 | ✅ 本场景 100/100 可播放（仅 fragmented MP4 + 合成源） |
| 音画同步 P95 <40ms（2h） | 🟡 90s 合成源 P95 9.83ms 达标；2h 数据未测 |
| 三平台 CI | ✅ GitHub Actions 已覆盖 Ubuntu/Windows/macOS 完整测试、严格 Clippy 与冒烟；性能目标仍以本报告实测数据为准（未达标） |
| 兼容性矩阵全组合 | ❌ 见兼容性矩阵，大量平台/编码器/容器组合未实现或未验证 |
| CPU/GPU 占用、端到端延迟 | ❌ 未测量（无 GPU 路径） |
| 正常负载丢帧率 <0.1% | ✅ 90s soak 丢帧 0/1801（合成源，不代表 X11 真机负载） |
| 停止耗时 <2s | 🟡 集成测试断言通过，缺高精度分布与强制超时注入证据 |
