# 贡献指南

请将一次改动集中在一个问题上。修复缺陷时附上回归测试。安全问题请按 [SECURITY.md](SECURITY.md) 私下报告。

## 本机验证

在 macOS 或 Linux 上使用稳定版 Rust、C 编译器、CMake、Make、Perl、Python 3.9+、OpenSSL 和支持 HTTP/2 的 curl。在仓库根目录运行以下命令。

```sh
cargo build --release --locked
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
python3 -B tests/rollout.py
python3 -B tests/gateway.py target/release/xabcio
CHECK_DOCS=1 python3 -B tests/fleet.py target/release/xabcio
python3 -B tests/upgrade.py target/release/xabcio
```

发布测试使用模拟的 SSH 连接。网关集成测试使用回环地址和临时凭据。Linux CI 另行验证 systemd 监听交接和逐台发布。浏览器测试见 [README](README.md#验证)。

## 提交变更

说明问题、用户可见的变化、已运行的测试和未覆盖的环境。接口或配置有变化时，同步更新示例、[Agent 指南](web/llms.txt) 和 [OpenAPI](web/openapi.json) 中相关的部分。性能改动请附上相同条件下的对照结果。提交前检查差异和截图，移除生产配置、日志与凭据。

## Contributing

Keep each pull request focused. Build and test with the commands above on macOS or Linux. The rollout tests simulate SSH, and integration tests use temporary credentials and loopback listeners. Linux CI also checks systemd listener handoff.

Describe the user-visible change, tests you ran and any gaps. Add a regression test for bug fixes and update affected examples and API documentation. Include comparable measurements for performance changes. Keep production data and secrets out of commits and screenshots. Report vulnerabilities [privately](SECURITY.md).
