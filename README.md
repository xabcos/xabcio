# XABCIO

[English](README.en.md) · [路由策略](docs/routing.md) · [TCP 转发](docs/streams.md) · [多节点部署](docs/control.md) · [Agent 指南](web/llms.txt) · [OpenAPI](web/openapi.json)

XABCIO 是基于 [Pingora](https://github.com/cloudflare/pingora) 的 HTTP 与 TCP 流量网关。一个 Rust 二进制内置管理台，可独立运行，也可用一个 Control 管理多个 Node。

控制台默认中文。点击登录框或控制台右上角的 **EN** 切换至英文，点击 **中文** 切回。浏览器会记住选择。切换时保留当前节点、筛选条件和配置草稿。

每个 Node 从本地 TOML 构建路由快照。业务请求直接由 Node 转发，Control 离线时已有路由仍然可用。Control 用内嵌的 redb 保存授权、发布历史和审计记录。

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/console-dark.png">
  <img alt="XABCIO 控制台，展示三个本地测试节点的连接状态、路由和请求计数" src="docs/console.png">
</picture>

## 运行模式

| 命令 | 用途 |
| --- | --- |
| `xabcio run` | 单机转发与本地管理 |
| `xabcio control` | 授权、审核、发布与回滚 |
| `xabcio node` | 独立转发并主动连接 Control |

## 快速开始

在 macOS 或 Linux 上准备最新稳定版 Rust、C 编译器、CMake、Make 和 Perl。初次构建会编译 OpenSSL。下面的示例只监听回环地址，无需上游服务或 DNS 记录。

```sh
git clone https://github.com/xabcos/xabcio.git
cd xabcio
cargo build --release --locked
cp -n examples/quickstart.toml xabcio.toml
./target/release/xabcio check
./target/release/xabcio run
```

在另一个终端发出请求。收到 `204 No Content` 后，打开[本地管理台](http://127.0.0.1:9080) 查看路由和请求计数。

```sh
curl -i -H 'Host: api.example.com' http://127.0.0.1:8180/health
```

该路由由网关直接回应，只验证入口和匹配规则。要转发真实请求，可在管理台添加上游，或参考[反向代理示例](xabcio.example.toml)。`./target/release/xabcio init proxy.toml` 可以生成这份示例，已有文件会保留。`check` 校验配置、DNS 和证书，不绑定端口。`init`、`check` 和 `run` 的默认文件均为 `xabcio.toml`。

## 配置和发布

下面的配置将两个域名下的 `/v1` 请求转发到本机两个 HTTP 服务。将 `targets` 替换为可用的上游地址。

```toml
[gateway]
listen = "127.0.0.1:8180"
admin = "127.0.0.1:9080"
threads = 0
access_log = "errors"

[[routes]]
name = "模型 API"
host = "api.example.com"
aliases = ["models.example.com"]
path = "/v1"
targets = ["127.0.0.1:5443", "127.0.0.1:5444"]
timeout_secs = 3600
max_body_mib = 200
cors = ["https://admin.example.com"]
```

- 「路由」按当前节点和完整主机名展示站点。单条规则点击即可编辑，多条规则展开后按匹配优先级排列。点站点右侧的「+」可沿用主域名新增规则，名称留空时由控制台生成。
- [站点与规则](docs/routing.md#站点与规则)支持搜索名称、域名、别名、路径及上游。高级规则可从抽屉跳到 TOML 行，表单保存时保留手写策略。
- 为 Agent 按节点和域名签发[智能授权密钥](docs/control.md#上游授权)。Owner 可直接调整授权，Agent 沿用原密钥。Operator 可以发现并绑定可信服务，其他地址由 Owner 审核发布。
- 在「路由 → 响应诊断」查看 SSE 和协议升级连接、上游与网关各自返回的 429 和 5xx，以及没有写出状态码的请求。Agent 使用同一份[路由指标](docs/control.md#状态与恢复)。
- 日常推荐 `access_log = "errors"`。排障时可临时切到 `"all"`，用 `"off"` 关闭。切换[访问日志](docs/routing.md#访问日志)不影响计数和在途连接。
- 先校验，再写同目录临时文件并原子重命名。管理请求以版本号防止覆盖并发修改。磁盘有外部改动时，先用「从磁盘重载」。路由发布不重启，在途 SSE 和 WebSocket 继续使用原路由。
- 单机「回退上一版」保留本进程内上一份不同的 TOML。重启会清空历史。长期历史请单独备份。重载时重新读取证书内容和 DNS 记录。`[gateway]` 中仅 `access_log` 支持热更新。
- 管理端口只允许回环地址。未设置 `XABCIO_ADMIN_TOKEN` 时，同机进程可以访问本地管理接口。共享机器上请始终设密钥。公网管理需显式启用独立 TLS 域名，见[部署说明](deploy/README.md)。

## IP 访问控制

Owner 可在 HTTP 或 TCP 规则中展开「IP 访问控制」，按 IPv4、IPv6 地址或网段设置允许和拒绝列表。拒绝优先，允许列表为空时放行其余来源。HTTP 默认只改当前规则，也可核对路径与别名后同步到本站其他现有规则，自动跳过 ACME 验证。TCP 仅检查新连接的直连地址。详见[来源判定和同步范围](docs/routing.md#ip-访问控制)。

## TCP 转发与 TLS 透传

在已有配置中添加独立的 TCP 监听。以下规则只允许在本机访问。

```toml
[[streams]]
name = "PostgreSQL"
listen = "127.0.0.1:15432"
targets = ["127.0.0.1:5432"]
```

指定 `sni` 后可在同一端口按 TLS 域名选择上游，由后端完成握手。Owner 可在「路由 → TCP」新增、编辑或删除转发。监听端口可热更新，已建立的连接继续沿用原规则。未配置 TCP 时不会额外监听端口或启动专属线程池。参见[配置示例](examples/streams.toml)和[转发规则、并发限制与权限](docs/streams.md)。

## HTTP 请求如何转发

1. Host 使用散列表，优先匹配具体域名，再尝试 `*`。同域优先精确路径，再按路径前缀从长到短，等长时正则优先，同优先级按配置顺序。`/v1` 匹配 `/v1/models`，不会误匹配 `/v10`。路径和查询串原样发给上游。
2. 校验时解析 DNS、编译正则、构建连接参数。发布用 ArcSwap 原子切换。未变更的路由复用统计、缓存和探测状态。每轮按地址探测 TCP 连接，超时 2 秒。常规探测间隔 10 秒，失败地址在本轮结束 1 秒后复测，仍失败时每隔 2 秒再试。默认在可用地址间轮询。长连接业务可选 `least_active`，HTTP 按在途请求数、TCP 按活动连接数选择上游。见[上游选择与恢复](docs/routing.md#上游选择与恢复)。TCP 可达仅说明端口接受连接。
3. Pingora 处理连接池、HTTP/1.1、下游 HTTP/2、TLS 和流式转发。每次请求最多一次上游尝试，避免重复提交计费请求。保留业务认证头与下划线会话头。客户端地址按对端重建，只有可信代理网段可以提交 `CF-Connecting-IP`。
4. 读写超时按流量间隔计算。带长度的超限请求可在转发前拒绝。流式上传按已读字节限制，返回 413 前可能有部分数据已流向上游。响应侧不做全量缓冲，按需启用的公开缓存除外。

## 验证

```sh
cargo build --release --locked
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
python3 tests/gateway.py target/release/xabcio
python3 tests/streams.py target/release/xabcio
CHECK_DOCS=1 python3 tests/fleet.py target/release/xabcio
python3 tests/upgrade.py target/release/xabcio
```

集成测试通过本机回环地址、临时自签证书和两个测试上游验证 TLS、客户端证书、管理隔离、路由、CORS、超限上传、429 和 5xx 来源、SSE 首段与取消、WebSocket 帧、缓存、发布冲突、回退和 SIGTERM 宽限期。需要 Python 3、openssl 和支持 HTTP/2 的 curl。

多节点集成测试在本机启动 1 个 Control 和 3 个 Node，验证 mTLS、身份隔离、预览与回执、离线转发、并发冲突、密钥编辑与撤销、会话续期和重启后回滚。若已安装原生 Playwright 和 Chromium，可增加环境变量 `BROWSER_TEST="$PWD/tests/console.cjs"` 运行浏览器交互测试。

升级测试检查长连接在进程退出宽限期内能否完成。实际监听套接字交接需要在 Linux 上使用 `--systemd` 验证，见[受管 Node 热升级](deploy/README.md#受管-node-热升级)。

[部署与管理](deploy/README.md) · [CI 与逐台发布](deploy/rollout.md) · [从 Nginx 迁移](docs/migration.md) · [性能实测与复现](docs/performance.md)

[贡献指南](CONTRIBUTING.md) · [私下报告安全问题](SECURITY.md)

## 许可证

XABCIO 采用 [Apache License 2.0](LICENSE)（`Apache-2.0`）。
