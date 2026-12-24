# 部署与管理

生产使用单一 Linux 二进制，由普通用户的 systemd 用户服务托管。示例假定目录为 `~/0/xabcio`，并且本地管理绑定 `127.0.0.1:9080`。其他端口需同步设置 `XABCIO_ADMIN_PORT` 供重载脚本使用。

## 独立 HTTPS 管理域名

在已有配置中合并下面的字段。先使用 HTTP-01 验证路由取得证书，再添加 HTTPS 监听和证书表。证书、私钥、ACME 根目录均可相对 TOML 文件指定。

```toml
[gateway]
listen = "0.0.0.0:80"
admin = "127.0.0.1:9080"
https = "0.0.0.0:443"
acme_root = "public"
drop_unknown_hosts = true
access_log = "errors"

[[gateway.tls]]
host = "gateway.example.com"
cert = "certs/fullchain.pem"
key = "certs/privkey.pem"
admin = true

[[routes]]
name = "管理域名验证"
host = "gateway.example.com"
path = "/.well-known/acme-challenge/"
policy.acme = true
```

- 只有显式标记 `admin = true` 的 TLS 域名提供管理台。SNI 与 Host 必须匹配。该主机的普通 HTTP 页面请求跳转至 HTTPS，明文管理写请求被拒绝。CDN 需开启 HTTPS 回源及证书验证。登录密钥不应放入 URL、代码仓库或代理日志。
- 管理域名仅可额外指定 ACME 验证路由。其它站点使用单独的 `[[gateway.tls]]`，配合 `https_only = true` 可关闭明文入口。要校验客户端证书，另设 `client_ca = "certs/clients.pem"`，并开启 https_only。混合 mTLS 和公开域名时关闭会话恢复以隔离客户端身份。
- 配置了 HTTPS 管理但没有密钥时，程序拒绝启动。密钥是可改动全部业务路由的管理员凭证。单机模式仅在页面内存中保存密钥，刷新或退出后需重新输入。多节点模式支持[在 HTTPS 控制台保持登录](../docs/control.md#浏览器登录)。使用专用域名，避免与其他应用共享同源权限。

## 安装

将 Linux 发布程序、配置、`xabcio.service` 和 `reload` 放到目标目录。重载脚本使用系统 Python 3。下列命令仅在目标 Linux 主机执行。已有密钥会保留。

```sh
cd ~/0/xabcio
umask 077
chmod 700 . xabcio reload
chmod 600 xabcio.toml
if [ ! -e admin.env ]; then
    printf 'XABCIO_ADMIN_TOKEN=%s\n' "$(openssl rand -hex 32)" > admin.env
fi
chmod 600 admin.env
( set -a && . ./admin.env && ./xabcio check )
mkdir -p ~/.config/systemd/user
install -m 0644 xabcio.service ~/.config/systemd/user/xabcio.service
systemctl --user daemon-reload
```

在受限低端口系统上，由管理员对最终可执行文件设置 `setcap cap_net_bind_service=ep /绝对路径/xabcio`，并用 `getcap ./xabcio` 核对。每次替换二进制都要重新设置。服务进程使用普通用户。建议用 `loginctl show-user "$USER" -p Linger` 确认用户服务可在注销后继续运行。

确认入口端口空闲后执行 `systemctl --user enable --now xabcio`。对运行中的网关优先使用重载。升级先在独立端口验证，再安排备用实例接流。SIGTERM 停止监听并给在途连接默认 30 秒宽限期，SIGINT 快速退出。

从 0.2.4 开始，`run` 和 `node` 启动时可通过环境变量 `XABCIO_GRACE_SECONDS` 设置 1–86400 秒，`check` 会校验并显示该值。它只影响读取这个变量后启动的进程。Pingora 在 SIGTERM 后等待整个宽限期，即使没有在途请求。直接 restart 会让新连接等待。单机服务继续使用默认 30 秒。受管 Node 的服务文件设置 600 秒宽限和 630 秒停止超时。

## 受管 Node 热升级

多节点部署可通过 [GitHub Actions 或本机命令逐台发布](rollout.md)，两个入口都使用下方的 systemd 交接机制。

适用于已运行 0.2.5 或更新版本、使用随附 `xabcio-node.service` 和 `reload` 的 Linux 用户服务。需要支持 pidfd 的 Linux 和 Python 3.9+，已在 systemd 252 验证。先在独立端口验证可信的候选二进制、证书和上游。以下命令使用默认的 node.toml 和 xabcio.toml，需在同一台机器执行。安装低端口能力需要管理员权限。

```sh
cd ~/0/xabcio
install -d -m 700 run
install -m 700 /path/to/verified/xabcio run/staged
sudo setcap cap_net_bind_service=ep "$PWD/run/staged"
mv run/staged xabcio.next
systemctl --user reload xabcio-node
systemctl --user show xabcio-node -p MainPID -p ActiveState -p NRestarts
```

只有 systemd 的 Node 重载命令在发现 `xabcio.next` 时才接管程序。不要在此路径下载或解压。无候选文件时照常重载配置。证书钩子直接运行 `./reload`。手工执行 `restart` 会等旧进程退出，可能让入口中断 600 秒。

1. 部署脚本锁定配置目录，确认当前主进程、权限和磁盘配置。交接期间配置变更返回 409。保持节点身份、密钥、监听地址和配置文件不变。
2. 新进程先载入配置、证书和节点身份，再通过私有 `run/upgrade.sock` 接收 Pingora 监听套接字的副本。此时两个进程可以短暂同时接收连接。新进程暂缓连接 Control。
3. 脚本通过回环管理口核对新 PID、配置和全部上游的 TCP 状态，原子替换程序并等待 systemd 确认 MainPID。旧进程这时才停止监听，新进程接管 Control 会话。旧进程保留正在处理的 HTTP、SSE、WebSocket 连接并等待宽限期结束。超过期限的请求仍可能中断。计数从新进程启动开始，不重放请求。
4. 检查 Control 心跳、业务和证书。旧会话释放前 Control 会拒绝重复连接，Node 会自动重连。这段时间管理命令可能需要稍后再试。等待上一代退出再做下一次计划升级。新进程异常崩溃时，服务优先恢复监听，仍在退出中的旧连接可能受影响。

预检失败时检查并移走未消费的 `xabcio.next`。接管前失败的候选程序可在 `xabcio.failed` 检查。手动交接保留原程序为 `xabcio.previous`。[逐台发布](rollout.md#发布后清理)在验证和旧进程退出后清理本次回退程序，回退时可重新分发原发布包。手动回退到支持热升级的版本时，先确认配置兼容，再将保留的文件硬链接为 `xabcio.next` 并重载。旧版 0.2.4 缺少接收模式和上述保护，首次迁移和降级都需单独安排。Control 单独维护，使用原来的 redb。

在 Mac 原生运行 `python3 -B tests/upgrade.py target/release/xabcio` 验证退出与连接完整性。在有用户级 systemd 的 Linux 加 `--systemd`，使用临时服务、独立证书和回环端口验证监听传递、连续升级、失败保护和进程恢复。

## 常用操作

```sh
systemctl --user status xabcio
journalctl --user -u xabcio -n 60 --no-pager
systemctl --user reload xabcio
```

在服务器上替换同一路径中的证书和私钥后，运行 `~/0/xabcio/reload`。可将这条命令接入 ACME 部署钩子。重载先验证完整配置和密钥配对。失败后旧快照继续服务，须修复磁盘文件再重试。密钥轮换需更新 admin.env 并重新启动进程。

远程访问本地管理端口可用 `ssh -N -L 127.0.0.1:9080:127.0.0.1:9080 user@host`，然后打开 `http://127.0.0.1:9080`。请保持两端的管理端口一致。

## 管理 API

请求携带 `X-Xabcio: 1` 和 `Authorization: Bearer <密钥>`。先获取运行版本的 `revision`。操作使用 JSON，错误响应的 `error` 字段提供原因。

| 方法与路径 | 内容 |
| --- | --- |
| GET /api/state | 运行配置、完整 TOML、指标及版本 |
| GET /api/stats | 路由指标、探测状态和版本 |
| POST /api/validate | 提交 revision 和 source，校验候选配置 |
| PUT /api/config | 提交 revision 和 source，校验并落盘发布 |
| POST /api/reload | 提交 revision，从磁盘重读配置、DNS 及证书 |
| POST /api/rollback | 提交 revision，写回上一份配置并发布 |

409 表示版本冲突、磁盘变化或并发写入，422 表示配置校验失败。重载脚本给出了仅用标准库的调用示例。
