# Contributing to RSRE / Li-rp

感谢你愿意参与这个零第三方依赖的录屏引擎项目。提交贡献前请先阅读 [README](README.md)、[架构说明](docs/architecture.md) 与 [行为准则](CODE_OF_CONDUCT.md)。

## 开发环境

- Rust stable（CI 覆盖 MSRV 1.80 与当前 stable）。
- Linux：X11 集成测试需要 X 服务（`DISPLAY` 或 `xvfb-run`）；FFmpeg/ffprobe 仅作为测试 oracle。
- Windows：GDI/WASAPI 使用系统自带 Win32/COM API，无需额外运行库。
- macOS：目前仅构建核心库、CLI 与合成录制测试，原生捕获未实现。

## 提交前必须通过

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features
cargo test --release
bash scripts/ci.sh
```

Windows 相关改动需确保 `cargo check --target x86_64-pc-windows-msvc --all-targets` 通过；可运行 `cargo clippy --target x86_64-pc-windows-msvc --all-targets --all-features -- -D warnings` 检查平台条件编译分支。

## 代码规范

- 除非经过维护者讨论，不引入新的第三方 Rust crate；项目的核心约束是零第三方运行时/构建依赖。
- 所有 `unsafe` 块必须带 `SAFETY:` 注释说明前置条件；公共 Rust API 不应暴露 `unsafe`。
- 修改 C ABI 时同步更新 `include/rsre.h`、Rust FFI 导出、C/Python 示例与相关测试。
- 新增/修复行为必须带自动化测试或说明无法自动验证的原因；测试工具（如 FFmpeg）只能作为验证 oracle，不能进入引擎运行链路。
- 文档必须如实描述已实现能力与未验证边界，不得把“接口存在/代码写了”写成“已验收”。
- 不提交生成产物（`target/`）、本地绝对路径、凭据、密钥或敏感录制内容。

## 提交与 Pull Request

1. 从 `main` 创建主题分支，保持提交聚焦、可审阅。
2. 提交信息推荐使用 Conventional Commits（如 `fix(capture): ...`、`docs: ...`）。
3. PR 描述中说明：变更内容、验证命令与结果、已知限制/风险；关联 Issue（如有）。
4. 维护者会检查 CI 是否全绿，以及文档、测试和变更日志是否同步。

## 许可

除非贡献者明确另行声明，提交贡献即表示同意按本仓库的 `MIT OR Apache-2.0` 双许可发布，并确认有权提交该代码。