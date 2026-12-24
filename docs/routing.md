# 路由策略

每条 `[[routes]]` 必须填写 `name`、`host` 和 `path`。配置文件上限为 256 KiB。域名与路径条件不能重复。缺省读写超时 3600 秒，请求体上限 200 MiB。

| 位置 | 配置项 | 含义 |
| --- | --- | --- |
| gateway | threads | 流量工作线程数，0 使用可用 CPU 数 |
| gateway | trusted_proxies | 可信 CDN 的连接源 CIDR 列表，默认空 |
| gateway | drop_unknown_hosts | 无匹配域名时断开 HTTP，默认返回 404。未知 TLS SNI 拒绝握手 |
| gateway | access_log | [访问日志](#访问日志)可热更新，省略时关闭 |
| routes | aliases | 其他完整域名 |
| routes | targets | 1 至 64 个去重上游，写作 `host:port` 或 `https://host:port`。HTTPS 使用目标主机名作为 SNI |
| routes | timeout_secs | 读写超时为 1 至 86400 秒。本地文件和缓存命中也受写超时限制，每次最多写 64 KiB，下载总时长可以超过该值 |
| routes | cors | 允许来源的完整列表。空值沿用上游，单独的 `*` 允许所有来源 |
| routes.policy | exact、pattern | 精确匹配、对完整路径应用的正则，二者互斥。正则还须满足 path 前缀 |
| routes.policy | balance | 默认 `round_robin`。`least_active` 优先选择当前规则下在途请求最少的地址 |
| routes.policy | connect_secs、max_body_kib | 连接超时默认 10 秒。KiB 上限覆盖 max_body_mib |
| routes.policy | trusted_only、allow_clients、deny | 仅限受信代理、允许的客户端、拒绝的直连地址或客户端。支持 IP 和 CIDR |
| routes.policy | allow_ua、deny_ua | 忽略大小写的 UA 正则，允许规则可豁免 UA 拒绝规则 |
| routes.policy | response_headers | 设置响应头，禁止改写消息长度、分块、升级等传输头 |
| routes.policy | cors_methods、cors_headers、cors_age | 预检允许方法、请求头和缓存秒数 |
| routes.policy | minimal_headers | 为特定游戏端点精简请求头，普通请求设为 JSON，保留升级握手所需头。常规 API 应关闭 |
| routes.policy | public_cache | 按路由启用小型公开内容内存缓存 |

## 站点与规则

控制台按节点和主域名 `host` 分组，忽略域名大小写。`api.example.com` 和 `www.example.com` 是两个站点。别名只属于声明它的规则。点站点右侧的「+」只带入主域名，避免把新路径开放给其他别名。新建时规则名称留空，控制台会组合域名和路径，并为可见范围内的重名规则加编号。原有名称不会自动改写。

站点只有一条规则时点击即可编辑。展开多条规则时，精确路径排在前面，随后按前缀从长到短排列。相同长度的前缀中，正则优先，同优先级保留配置顺序。列表不会调整 TOML，编辑、删除和 Agent API 仍以单条规则为单位。带别名的规则也可能参与其他主机名的匹配。

站点的请求数和 5xx 来自当前可见的规则，每条只计一次。状态反映上游可达性。仅有本地规则的站点显示「本地响应」。有代理规则时，即使本地健康检查仍能响应，全部上游不可达也会显示「不可达」。

搜索或筛选会展开匹配规则，站点行仍显示该站点的整体数据。选择「部分可用」时，只展示这类站点中部分可用或不可达的规则。清除筛选后恢复原来的展开状态。

## IP 访问控制

在「路由」中打开一条 HTTP 规则，展开「IP 访问控制」。每行填写一个 IPv4、IPv6 地址或网段。单个地址保存为 `/32` 或 `/128`。以下配置允许指定网段和一个 IPv6 地址，并排除其中一个 IPv4 地址。

```toml
policy.allow_clients = ["192.0.2.0/24", "2001:db8::1"]
policy.deny = ["192.0.2.8"]
```

直连地址在 `gateway.trusted_proxies` 内且 `CF-Connecting-IP` 有效时，网关采用该请求头中的客户端地址，其他情况使用直连地址。启用 `trusted_only` 时必须满足上述两个条件。拒绝列表先检查客户端和直连地址，命中任一即返回 403。允许列表只检查客户端，留空时放行其余来源。检查发生在访问缓存、本地响应和转发之前。拒绝共享的 CDN 出口地址会同时影响经过该出口的访客。IPv4 映射地址在匹配前转为 IPv4，请用 IPv4 网段匹配。CIDR 保留原地址族。

默认只更新当前规则，别名沿用该规则。Owner 可勾选「同步到本站其他现有规则」，保存前核对路径、规则名和别名。同步覆盖同一节点上主域名相同的现有规则的两份列表，包括本地响应。为避免影响证书续期，标记为 `policy.acme = true` 的验证规则只允许单独编辑，整站同步会跳过它们。修改主域名时按修改后的值分组，忽略大小写。搜索、筛选和折叠不缩小范围。别名不会扩展到其他站点，新建规则也不会自动继承。同步不会改动其他规则的上游、匹配方式或其他策略。

## 上游选择与恢复

每次构建配置时，同一个主机和端口只解析一次。下一次构建重新解析，解析失败时保留现网快照。各路由独立设置 TLS 和超时。

Node 每轮对相同的 IP 和端口只发起一次 TCP 探测，最多并发 32 个，单次限时 2 秒。探测完成 10 秒后开始下一轮。失败的地址先等 1 秒再试，之后间隔 2 秒，恢复后退出快速复测。重载配置会触发新一轮探测。

HTTP 和 TCP 按实际 IP 与端口共用健康探测。重载时保留仍在使用的地址的健康状态。优先选择已通过探测的地址。没有已确认可用的地址时，才尝试尚未完成首次探测的地址。全部不可达时，HTTP 返回 502，TCP 关闭新连接。HTTP 每个请求最多向上游发送一次。

如果已健康的上游拒绝建连或网络不可达，网关会将该地址重置为待检查，优先使用其他已通过探测的地址。明文 HTTP 建连超时或 TCP 首次建连超时也会触发此调整。HTTPS 总超时可能包含 TLS 握手，因此只依靠后续 TCP 探测确认这类超时涉及的地址是否可达。业务状态码和客户端取消不会改变共享的 TCP 健康状态。首个失败的 HTTP 请求会返回错误，后续请求才受调整影响。

多上游默认按 `round_robin` 轮询。请求时长差异较大时，例如同一模型池同时处理流式和短请求，可以在配置文件中为该路由设置 `policy.balance = "least_active"`。

```toml
[[routes]]
name = "Inference"
host = "api.example.com"
path = "/"
targets = ["127.0.0.1:9001", "127.0.0.1:9002"]
policy.balance = "least_active"
```

`least_active` 统计当前路由下每个地址的在途上游请求，从选定上游持续到请求结束或取消。SSE 和 WebSocket 会在活动期间占用计数，闲置的连接池连接、本地响应和缓存命中不计入。负载相同的上游轮流接收请求，多个工作线程并发选择时允许瞬时偏差。配置热更新时，保留相同规则标识和地址的计数。首次启用此策略只统计之后的新请求。可以在 `GET /api/stats` 的 `routes[].targets[].active` 查看。默认轮询不维护这项计数。

## 访问日志

| `[gateway]` 中的配置 | 匹配路由后记录的请求 |
| --- | --- |
| `access_log = "errors"` | 最终写出 429 或 5xx，以及没有写出状态码的请求 |
| `access_log = "all"` 或 `true` | 全部，包括成功请求和其他 4xx |
| `access_log = "off"` 或 `false` | 关闭访问日志 |

日志只包含路由名、方法、状态码、发送的正文字节数和耗时。状态码 0 对应 `no_response`，不能单凭它推断原因。响应头发出后中断的 200 流仍按 200 处理。访问日志不包含管理请求或未匹配路由的请求。

每次请求沿用匹配路由时的日志设置。`off` 跳过计时，`errors` 为异常请求保留耗时，正常请求无需格式化和入队。异步队列最多容纳 4,096 行，满时丢弃新日志。路由计数和 Control 发布审计独立运行。

## 本地响应

`targets` 与 `status`、`redirect`、`file`、`acme` 五选一。以下示例独立于快速开始。

```toml
[gateway]
listen = "127.0.0.1:8180"
admin = "127.0.0.1:9080"

[gateway.files]
home = "public/index.html"
theme = "public/theme.mp3"

[[routes]]
name = "首页"
host = "example.com"
path = "/"
[routes.policy]
exact = true
file = "home"
response_headers = { Cache-Control = "no-cache" }

[[routes]]
name = "健康检查"
host = "example.com"
path = "/health"
policy.exact = true
policy.status = 204

[[routes]]
name = "旧域名"
host = "old.example.com"
path = "/"
policy.redirect = "https://example.com/"
```

文件相对配置文件解析。只提供显式列出的单文件，单个最多 32 MiB，支持 HEAD、单段 Range 和 HTML gzip。文件内容按修改时间与长度更新。重定向使用固定的 301 地址。

## 公开缓存

仅在明确需要的公开页面上开启。按协议、主机、路径与 Accept-Encoding 分键，每条路由最多 128 项，每项正文最多 1 MiB。仅收录显式声明 public 和正 max-age 的 200 响应，最多缓存一小时。带 Cookie、认证头、查询串、Range、条件头、Origin 的请求和设置 Cookie、SSE、复杂 Vary 的响应绕过缓存。

网关在写出响应前遇到连接等错误时，可回送过期不超过 300 秒的内容。上游实际返回的 HTTP 5xx 直接透传。缓存随进程或路由替换清空，没有磁盘持久化、后台更新或条件重验证。登录、付费、上传和个性化接口应放在独立的无缓存路由上。
