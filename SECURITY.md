# Security Policy

## Supported versions

当前仅维护 `main` 分支与 `0.1.x` 开发预览版；发现安全问题会在后续提交/发布中修复。

## Reporting a vulnerability

请**不要**在公开 Issue 中披露未修复的漏洞或敏感复现材料。请使用 GitHub 私密漏洞报告：

- https://github.com/caidiekeji/li-r/security/advisories/new

报告中请尽量包含：

- 受影响的版本/提交、操作系统与架构；
- 最小复现步骤与预期/实际行为；
- 影响评估（例如越界读写、FFI 崩溃、敏感路径泄露、拒绝服务）；
- 可选的修复建议。

这是维护者维护的开源项目，我们会在合理时间内确认收到并跟进；在修复发布前请不要公开细节。

## Scope

重点关注：

- `src/ffi.rs` 与 C ABI 的指针/生命周期边界；
- `src/capture/windows.rs`、`src/capture/x11.rs`、`src/audio/wasapi.rs`、`src/audio/alsa.rs` 的 `unsafe` 系统调用边界；
- `src/encode/*`、`src/mux/*` 对畸形输入/错误状态的健壮性；
- 日志/诊断包的隐私脱敏与路径处理。

已知且已在文档中披露的能力边界（如 Windows 窗口矩形截屏被遮挡时录到上层内容、GDI 对 DRM/硬件叠加层的限制、未签名二进制、WASAPI 真实声卡未在 CI 验证）不属于新的安全漏洞，但欢迎报告改进建议。

## 安全设计说明

详见 [docs/security-and-license.md](docs/security-and-license.md)。本项目没有网络上传/遥测代码；核心库无第三方 crate 依赖。