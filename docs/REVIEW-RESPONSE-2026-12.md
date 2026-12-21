# 外部评审核对与补齐记录（2026-12）

评审对象：`caidiekeji/li-r`（当时 0.3.0，14 次提交）评估报告。结论：**评审的大部分判断属实**；本轮（0.4.0）按“可验证的真实修复”补齐了其中可在本环境落地的部分，其余仍明确列为缺口，不宣称已全部补齐。

## 评审点逐项状态

| 评审指出 | 核对结果 | 0.4.0 处理 | 验证状态 |
|---|---|---|---|
| Windows 仅 GDI 单屏；无 DXGI/WGC | 属实 | 未引入 DXGI/WGC（仍 GDI），但补上多显示器枚举/`display:<id>`/虚拟桌面区域/主屏优先排序、拓扑变化检测 | Windows 目标交叉 Clippy 通过；运行时待 CI/实机 |
| 窗口采集是屏幕矩形，被遮挡抓到上层内容 | 属实 | 优先 `PrintWindow(PW_RENDERFULLCONTENT)`，失败回退 `PrintWindow(0)` 再回退 `BitBlt`；不做“保证隔离”的承诺 | 交叉编译通过；运行时待实机 |
| 无硬件光标 | 属实 | `CursorMode::Visible` 下 `GetCursorInfo`/`GetIconInfo`/`DrawIconEx` 软件合成光标（带热点偏移） | 交叉编译通过；运行时待 CI/实机 |
| 窗口/分辨率变化直接终止录制 | 属实 | 未修复动态重建编码器；拓扑变化仍返回明确 `DeviceLost` 并停止 | 仍为缺口 |
| WASAPI 只支持默认端点 | 属实 | 仍仅默认端点；未实现指定设备 | 仍为缺口 |
| WASAPI 多声道只读前两声道，丢中置/环绕 | 属实 | 读取 `WAVEFORMATEXTENSIBLE.channel_mask`，按 FL/FR/FC/LFE/BL/BR/SL/SR 权重下混到 stereo/mono，修正单声道增益；新增 5.1/7.1 单测 | Windows 目标交叉编译通过；真实多声道端点未实测 |
| ALSA 阻塞读导致 stop 超时/遗留线程 | 属实 | `snd_pcm_open(..., SND_PCM_NONBLOCK)`，`readi` 返回 `-EAGAIN` 时 `Ok(None)` 让采集循环让出 | 单元/集成通过；无 `/dev/snd` 实机未验证 |
| AEC 仅简化 NLMS | 属实 | 未改；仍 128/256-tap NLMS，不宣称处理真实回声 | 仍为缺口 |
| H.264 高熵码率严重超标 | 属实 | 帧目标预算 + 码率债务 + 高 QP 跳宏块；场景切换改为比较相邻源帧，越界 MV/色度采样 clamp；修复 P_Skip 越界 panic | 60 帧 8 Mbps 高熵基准 1080p 70.34 fps / 1440p 32.82 fps / 4K 22.42 fps，三档 8.00 Mbps；FFmpeg 解码 MAE<8 与硬切 IDR 测试通过 |
| H.264 Baseline/无去块/无 B 帧/无硬件编码 | 属实 | 未改变编码工具集；高熵下通过跳宏块保码率会牺牲残差，真实桌面文字/视频质量仍待评估 | 仍为缺口 |
| 标注文字仅 ASCII，中文/emoji 报错 | 属实 | ASCII 保持内置矢量字体；非 ASCII 在 Linux/macOS 动态加载系统 FreeType 2（无 crate 依赖；可用 `RSRE_FONT_PATH`/`--font`），Windows 用 GDI（Microsoft YaHei UI/SimSun）；缺字、彩色 emoji、缺库/缺字体显式报错 | 本机 `cargo test --lib annotate::` 5 项通过；实测中文标注 PNG 渲染清晰；Windows CI 加中文冒烟 |
| 无交互式标注 GUI/裁剪/贴纸/长截图/OCR | 属实 | 未实现，不提供假入口 | 仍为缺口 |
| MP4 无音轨、无 AAC | 属实 | 未实现 AAC；音频仍走 MKV PCM，MP4 带音频明确报错 | 仍为缺口 |
| 许可证/出处 | MIT OR Apache-2.0 属实 | 仓库已含 `LICENSE-MIT`/`LICENSE-APACHE`；FreeType 为运行期可选系统库（不随包分发）；H.264 专利与 AI 生成代码相似性核查仍需法务确认 | 待法务，未声称通过 |
| 2–8h 长稳、独立安全评审 | 属实 | 本轮未做；现有 90s soak 与故障注入不能替代 | 仍为缺口 |

## 本机实测口径（Ubuntu 22.04，2 vCPU）

- `cargo test --release`：Linux 104 项通过（单元 70 + 集成 34）；Windows 专属 WASAPI 新单测在交叉编译中通过，实际运行次数以 CI 为准。
- `rsre-bench --resolutions 1920x1080@60,2560x1440@60,3840x2160@60 --frames 60 --bitrate-mbps 8`：8.00 / 8.00 / 8.00 Mbps；编码 70.34 / 32.82 / 22.42 fps。
- 未在本机验证：Windows GDI 多屏/PrintWindow/光标/中文 GDI 运行时、WASAPI 真实声卡与多声道端点、ALSA 真实硬件、macOS FreeType 字体、真实桌面 1080p60 画质。
