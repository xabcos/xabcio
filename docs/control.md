# 𝐗𝐀𝐁𝐂𝐈𝐎 多节点管理

一个二进制运行三种命令。`run` 继续提供原有单机管理。`control` 管理授权、变更、版本和审计。`node` 运行 Pingora，独立使用本机配置、证书和文件。Control 和第一台 Node 位于同一台主机，可以独立重启。其余机器只运行 Node。

## 请求路径

- 业务流量直接到 Node。Node 使用本地 TOML 和 ArcSwap 快照，业务请求无需访问 Control 或 redb。
- 控制台域名在第一台 Node 的 `[[gateway.tls]]` 配置中设置 `admin = true`。Node 核验 SNI、HTTPS 和同源策略，提供页面、`/llms.txt`、`/openapi.json`，仅通过本机 0600 Unix 套接字递交管理请求。不要将套接字放在公共目录。应用管理 API 统一以 `/api/` 开头。
- Node 主动建立 TLS 1.3 长连接。客户端只信任私有 CA，校验 Control 的 DNS 名。Control 校验客户端证书链并匹配显式登记的证书指纹。节点身份由证书确定。每台节点独立密钥。部署机器须校准时钟。
- 注册表由 `control.toml` 管理。更新节点身份或增加节点后重启 Control。Node 每两秒回报，断线后自动重连。离线节点不会自动接收写入，也不会在重连时被旧配置覆盖。

## 首台安装

在私有目录准备好现有 `xabcio.toml`、业务证书和管理站 TLS，详见[单机部署](../deploy/README.md)。设置 `XABCIO_ADMIN_TOKEN`，使用独立的高熵随机值。已有管理密钥可以继续使用。不要把它交给 Agent。以下操作按首次安装示例执行。路径相对于角色配置文件所在目录。

```sh
umask 077
mkdir -p run data
deploy/identity pki ca
deploy/identity pki control
deploy/identity pki node-control
cp -n deploy/control.example.toml control.toml
cp -n deploy/node.example.toml node.toml
./xabcio check xabcio.toml
```

分别执行 `./xabcio control control.toml` 和 `./xabcio node node.toml`。两者均需传入管理环境变量。服务模板位于 `deploy/xabcio-control.service` 和 `deploy/xabcio-node.service`。修改安装路径后再使用，切换前确认监听端口空闲。不要让旧单机服务与新节点同时占用同一端口。保留原有配置、程序和可独立执行的恢复操作。

初始控制链路只监听 `127.0.0.1:9447`。管理入口使用业务 HTTPS 端口与独立管理域名。本机管理端口仅监听回环，保留认证后的只读状态和 `/api/reload` 用于重新读取本地配置和续期后的证书。配置发布统一通过控制台或 Control API。

## 浏览器登录

在 HTTPS 控制台输入管理密钥，默认勾选「在此设备上保持登录 30 天」。刷新页面、重开浏览器或重启 Control 均可继续使用。共享设备请取消勾选，密钥仅在当前页面内存中使用。右上角「退出管理」撤销当前浏览器的会话。其他设备保留各自的会话。

控制台通过同源 `POST /api/session` 将密钥换成随机会话凭据。浏览器使用 `__Host-xabcio` Cookie，启用 `Secure`、`HttpOnly` 和 `SameSite=Strict`。原始密钥不会写入浏览器存储。Control 在 redb 中按会话摘要查找密钥身份，每次请求检查当前授权、有效期和来源 IP。会话从登录起最多有效 30 天，受密钥到期时间限制，不自动续期。撤销密钥或轮换管理密钥后，相关会话失效。

浏览器的会话请求必须带 `X-Xabcio: 1`，写操作还要通过同源 Origin 校验。`DELETE /api/session` 同时撤销服务端会话和清除浏览器 Cookie。Agent 继续使用专属 Bearer 密钥，显式传入密钥的请求只依照该密钥授权。

## 纳入更多节点

1. 在签发端用 `deploy/identity pki node-east` 生成示例节点 east 的专用凭据。将 `ca.key` 及签发备份离线保存。运行时无需 CA 私钥。Control 服务器证书使用 `control.xabcio.internal` 作为验证名称。
2. 在 Control 上保留 `listen = "127.0.0.1:9447"`。跨主机部署时，在首个 `[[nodes]]` 之前添加 `private_listen = "10.0.1.10:9447"`，使用 Control 的实际内网地址。防火墙仅允许指定节点访问私网端口。新增 `[[nodes]]`，填写唯一的 `id`、`name`、公开证书 `cert = "pki/node-east.pem"` 及 `source = "10.0.1.11"`，将 source 替换为 east 的实际内网出口地址。重启 Control。原有本机 Node 无需重启。
3. east 使用专属 `node-east.key`、`node-east.pem` 和公有 `ca.pem`。可在 east 生成私钥并仅向签发端发送 CSR。修改 east 的 `node.toml`，设置 `control = "10.0.1.10:9447"`、正确的证书路径，删除 `console`。保留 `server_name = "control.xabcio.internal"` 做证书校验。额外 Node 使用独立的本机管理密钥，无需 Control Owner 密钥。
4. 先在隔离的高端口完成健康检查和业务对照。核对证书、流式请求、WebSocket、跨域、上传、客户端证书和特殊路由。切换后确认 UI 中对应节点在线。不要直接重放真实计费请求。
5. 节点证书有效期为 730 天，CA 为 3650 天。到期前在独立目录签发新证书，替换登记证书及对应节点凭据，重启相关服务并验证。移除登记后重启 Control 使旧连接失效。

双监听模式中，未配置 source 的节点只使用原来的本机入口。私网入口首先检查 TCP 对端 IP，再按双向 TLS 证书指纹匹配节点，并验证该节点的来源地址。使用明确的 RFC 1918 地址或 IPv6 ULA，地址变化需要同步更新配置。应用层校验无法替代网络防火墙。Node 断连后只重试配置的地址。原有单监听部署可保留现有配置。

## 发布与权限

在密钥页为每个 Agent 创建独立身份。令牌仅显示一次，redb 只保存验证摘要。选好角色、节点和域名即可创建，无需提前知道端口。域名采用完整域名或 `*.example.com`，后者不含根域名。节点按 ID 精确授权。高级限制可选来源 IP 范围（CIDR）。仅配置可信代理网段后才接受该代理传来的真实来源头。

| 身份 | 授权 |
| --- | --- |
| Viewer | 查看授权范围的状态、路由、指标和证书期限 |
| Editor | 另可预览、保存和撤销自己的路由草稿 |
| Operator | 另可发布和回滚自己授权范围内的变更 |
| Owner | 审核各身份的草稿、查看审计、管理密钥、编辑完整配置 |

### 上游授权

先将 Control 升级至 0.3.0 或更高版本，再升级提供管理页面的 Node。其他 0.2.7 业务节点可以分批升级。

控制台为新建的 Editor 和 Operator 默认选择「智能授权」。例如，给 Agent 授权节点 `east` 和域名 `api.example.com` 后，它可以在任务开始时查询服务，拿到当前地址再准备路由。Editor 的所有变更都需要 Owner 发布。

| 高级限制 | API 字段 `upstream_policy` | 新增或更改绑定时 |
| --- | --- | --- |
| 智能授权 | `smart` | 可信服务可由 Operator 发布。其他地址进入 Owner 审核 |
| 指定上游 | `exact` | 每个地址都必须与密钥的 `targets` 完整匹配，包含协议前缀和端口 |
| 仅现有绑定 | `existing` | 只可修改超时、名称等参数，或删除路由 |

新建路由，或修改域名、别名、匹配路径、上游列表，均视为新绑定。所有域名和别名都必须在密钥范围内。原有密钥沿用原策略。API 创建密钥时省略 `upstream_policy`，有上游地址按 `exact` 处理，空列表或省略地址按 `existing` 处理。使用 `smart` 时省略 `targets`。

**可选的可信服务清单**由 Owner 或可信部署系统维护。将[示例](../deploy/services.example.toml)放在 Control 配置所在目录的 `services/east.toml`，文件名使用节点 ID。只给受信任的维护者写权限，建议写入临时文件后原子替换。

```toml
[services.api]
domains = ["api.example.com"]
targets = ["127.0.0.1:5443"]
```

服务名限 1 至 64 个英文字母、数字、下划线或连字符。每项至少指定一个域名和 1 至 64 个不重复的完整上游地址。只登记允许向对应域名开放的业务地址。每个新绑定的地址必须覆盖该路由的所有域名。

Owner 和智能授权的 Agent 可通过 `GET /api/services?node=east` 查看各自范围内的服务。返回域名取两边授权的交集。清单缺失或留空表示没有可信服务。格式错误时查询和依赖清单的操作返回 503，Owner 可通过同一接口查看错误位置或字段。Control 按需读取，更新端口无需重启或重发密钥。已有路由保存具体地址，更新或删除清单不会更改线上流量。

### 预览与发布

完整协议见 [Agent 指南](../web/llms.txt) 与 [OpenAPI](../web/openapi.json)。从 `GET /api/me` 和 `GET /api/nodes` 开始。对一个节点提交带 `revision` 的变更。`dry_run=true` 不保存草稿，也不修改配置。

- `validation=static` 表示 Control 仅做静态检查。未登记的上游不会发给节点解析。保存后状态为 `review`，只有 Owner 能核对域名、路径和地址并批准发布。批准仅针对这次变更，不自动登记服务。
- `validation=node` 表示节点已校验配置。若 `requires_owner=true`，请将草稿 ID 交给 Owner。Operator 在发布和回滚时仍需满足绑定限制。清单撤销授权后要重新预览，不能沿用此前的授权发布。升级后旧密钥回滚也会检查恢复的绑定，超出权限时请由 Owner 回滚。

仅节点确认生效后标为 `applied`，重复请求同一已完成的发布 ID 不会再次写入。节点断线时检查 `GET /api/changes/{id}`，避免重新提交。节点重新连接后，Control 比较实际运行文档与前后版本确定最终状态。版本冲突要先刷新。回滚仅适用于当前最新成功版本，按新发布记录，不改写旧历史。多个节点分别发布，允许逐台观察和回切。

Control 在发送前跳过等待方已超时的排队命令。已经发出的发布仍会等待节点回执或通过后续状态报告核对。收到 503 时，先查询原变更 ID，避免重复发布。

路由首次通过结构化操作编辑时会写入稳定 ID。旧 TOML 无需批量迁移。Owner 调整完整配置时，若已有路由重新排序或在已有路由前插入规则，点击「校验」会预览前后顺序。变更详情中的 `before.route_order` 和 `after.route_order` 按配置顺序列出各自版本的路由 ID 和名称。单独删除或在末尾追加规则只显示规则本身的差异。请核对同优先级的重叠规则，先匹配者生效。

热更新允许修改路由和 `gateway.access_log`。监听地址、身份、文件映射和证书路径由节点本机配置。配置编辑前保持私钥、业务令牌和其他秘密在配置正文之外。发布会保存 TOML 历史，请同样保护数据库和备份。

Owner 可在「配置」中修改[访问日志](routing.md#访问日志)，沿用校验、发布、审计和回滚流程。升级期间保留原来的布尔值。Control 和目标 Node 均升级到 0.2.6 或更高版本后，再使用字符串模式。回退程序到旧版前，先恢复布尔值或移除该项，旧版无法解析字符串。

## 业务证书续期与退役

「证书」页展示各节点实际加载的域名和到期时间。到期不会解除配置引用。先确定域名是否仍需服务，并检查其他域名、备用配置和回退服务是否共用证书。Control 和 Node 之间的身份凭据按上面的节点证书流程单独处理。

- **继续服务**　将新证书链和配对私钥放回原路径，运行 `./xabcio check xabcio.toml` 和 `systemctl --user reload xabcio-node`。用对应域名的 SNI 重新握手，核对域名、信任链和有效期。`check` 检查能否加载和密钥配对，不能代替客户端验证。
- **域名退役**　先备份节点配置。在同目录的候选配置中移除该域名的 `[[gateway.tls]]`，核对 HTTP 路由、别名和 ACME 验证规则。保留共用路由的其他域名。若移除最后一个 TLS 站点，同时移除 `gateway.https`。托管管理台的节点需先迁移管理入口。
- 增删 TLS 站点需要重启。用 `./xabcio check 候选文件.toml` 校验，确认线上配置未被并发修改后再替换。随附服务的退出宽限期为 600 秒，直接重启期间该节点可能无法接收新连接。先将流量移至其他节点或安排维护窗口，再逐台运行 `systemctl --user restart xabcio-node`。核对节点重新上线、原域名停止提供证书、其余站点握手及转发正常。失败时恢复原配置并重启。
- 仅停用退役域名独占的续期任务。同步更新巡检和回退配置，等回退窗口结束、确认无引用后再清理对应的证书和私钥。不要清空共享证书目录。

## 状态与恢复

- `/api/metrics?node=ID` 返回进程累计数及按 UTC 小时聚合的内存增量，保留当前小时和此前最多 23 小时。重启或长时间断线不补算缺失区间。每个小时段的 `seconds` 表示采样时长。不能把未覆盖时间计为零错误。
- **响应诊断**　在「路由」中展开查看，也可读取 `/api/stats?node=ID` 或 `/api/metrics?node=ID` 中的 `routes[].diagnostics`。先升级 Control，再逐台升级 Node，两端均支持后从首次增量心跳开始显示。旧版组合或刚重连时可能缺失。统计沿用节点和域名授权。
- `active` 覆盖当前路由的全部在途请求。`streams` 统计已收到响应头的 SSE 和 101 升级。等待首包、普通分块传输和音频流也可能很长。删除路由后，仍由旧快照服务的连接不会出现在当前路由列表中。切换前同时检查实际连接及业务日志。
- `upstream_429`、`gateway_429`、`upstream_5xx`、`gateway_5xx` 按最终写出的状态码区分响应来源。上游连接失败时网关生成的 502 也归入网关。两个 5xx 计数之和为 `failures`。`no_response` 表示记录时没有写出状态码，不能单凭它推断取消原因或统计已发出响应头之后的中断。累计值在 Node 重启、路由删除或 ID 更换时重置，未纳入小时历史。
- `data/xabcio.redb` 只允许由单个 Control 打开。备份时停止 Control，复制关闭后的数据库和控制配置到受保护的位置，再启动 Control。业务转发继续运行。单独备份每台 Node 的 TOML 和证书。
- 恢复旧数据库后核对密钥撤销状态，先限制管理入口并重新撤销不再信任的凭据。复核实际节点报告，再决定是否发布。Control 不自动向节点恢复旧数据。
- 没有候选程序时，`systemctl --user reload xabcio-node` 触发节点本机配置重载。服务名称以实际安装为准。业务配置热更新会保留在途流。替换二进制时保持配置不变，并按[受管 Node 热升级](../deploy/README.md#受管-node-热升级)准备交接与回切。
