'use strict';

// Chinese is the source locale. Keep translations separate from API values and user data.
const i18n = (() => {
  const english = {
    // Navigation and access
    '𝐗𝐀𝐁𝐂𝐈𝐎 · 流量网关': '𝐗𝐀𝐁𝐂𝐈𝐎 · Traffic Gateway',
    '主导航': 'Main navigation',
    '概览': 'Overview',
    '节点': 'Nodes',
    '路由': 'Routes',
    '证书': 'Certificates',
    '发布': 'Deployments',
    '密钥': 'API keys',
    '事件': 'Events',
    '配置': 'Config',
    '当前节点': 'Selected node',
    '全部节点': 'All nodes',
    '正在连接': 'Connecting',
    '运行中': 'Running',
    '未连接': 'Disconnected',
    '切换主题': 'Toggle theme',
    '退出管理': 'Sign out',
    '连接到 𝐗𝐀𝐁𝐂𝐈𝐎': 'Sign in to 𝐗𝐀𝐁𝐂𝐈𝐎',
    '访问密钥': 'API key',
    '管理密钥': 'API keys',
    '路由名称': 'Route',
    '连接网关': 'Sign in',
    '密钥仅在当前页面有效，刷新后需重新输入。': 'Your key stays in this tab until you reload the page.',
    '请允许此站点使用 Cookie 后重试。': 'Allow cookies for this site and try again.',
    '未保存的编辑将丢失。': 'You’ll lose your unsaved changes.',
    '退出': 'Sign out',
    '退出失败，请重试。{0}': 'Couldn’t sign out. Please try again. {0}',
    '刷新': 'Refresh',
    '关闭': 'Close',
    '确认': 'Confirm',
    '取消': 'Cancel',

    // Fleet and TLS
    '网关概览': 'Gateway overview',
    '所有在线节点的实时流量与运行状态': 'Live traffic and health across all online nodes',
    '{0} 的实时流量与运行状态': 'Live traffic and health for {0}',
    '节点运行情况': 'Node health',
    '在线节点': 'Online nodes',
    '在线': 'Online',
    '离线': 'Offline',
    '已断开': 'Disconnected',
    '连接': 'Connection',
    '查看路由': 'View routes',
    '暂无已登记的节点': 'No nodes registered.',
    '各节点的连接状态与运行信息': 'Connection status and runtime details for each node',
    '程序版本': 'Version',
    '工作线程': 'Worker threads',
    '运行时间': 'Uptime',
    '这里显示已加载的证书。请在对应节点续期或移除。': 'Renew or remove each TLS certificate on the node that serves it.',
    '域名': 'Domain',
    '用途': 'Usage',
    '到期时间': 'Expires',
    '剩余有效期': 'Time left',
    '管理入口': 'Admin console',
    '双向 TLS': 'Mutual TLS',
    '未加载 TLS 证书': 'No TLS certificates loaded.',
    '已过期': 'Expired',
    '不足 1 天': 'Less than a day',
    '{0} 天': (n) => count(n, 'day'),
    '7 天': '7 days',
    '30 天': '30 days',
    '90 天': '90 days',

    // Traffic, health and diagnostics
    '流量路由': 'Routes',
    '累计请求': 'Total requests',
    '处理中': 'In flight',
    '上游可达': 'Healthy upstreams',
    '5xx 响应': '5xx responses',
    '每秒请求': 'Requests/s',
    '近 60 秒': 'Last 60 seconds',
    '近 60 秒请求速率': 'Requests per second over the last 60 seconds',
    '已运行 {0}': 'Uptime {0}',
    '{0} 个工作线程': (n) => count(n, 'worker thread'),
    '响应诊断': 'Response diagnostics',
    '流式连接': 'Streams',
    '流式连接 {0} · 429 响应 {1} · 无状态码 {2}': (streams, limited, missing) =>
      count(streams, 'stream') + ' · ' + limited + ' rate-limited (429) · ' + missing + ' without a status code',
    '上游 429': 'Upstream 429',
    '网关 429': 'Gateway 429',
    '上游 5xx': 'Upstream 5xx',
    '网关 5xx': 'Gateway 5xx',
    '无状态码': 'No status code',
    '流式连接包含当前的 SSE 和 101 升级连接。响应按路由累计。无状态码的请求需结合日志排查。':
      'Streams include active SSE and HTTP 101 connections. Response counts are cumulative per route. Check the logs for requests that ended without a status code.',
    '当前没有在途请求，也没有记录到 429、5xx 或缺少状态码的请求':
      'No requests in flight. No HTTP 429 or 5xx responses or missing status codes recorded.',
    '站点路由': 'Routes by site',
    '搜索域名、别名、路径、规则名称或上游地址': 'Search by domain, alias, path, rule name or upstream address',
    '搜索站点或规则': 'Search sites or rules',
    '按状态筛选': 'Filter by status',
    '全部状态': 'All statuses',
    '可用': 'Healthy',
    '不可达': 'Unreachable',
    '部分可用': 'Degraded',
    '本地响应': 'Local response',
    '检测中': 'Checking',
    '刷新指标': 'Refresh metrics',
    '站点与规则': 'Site and rule',
    '路径匹配': 'Path match',
    '上游 / 响应': 'Upstream / response',
    '请求数': 'Requests',
    '状态': 'Status',
    '另有 {0} 个地址': '+{0} more',
    '静态文件': 'Static file',
    'ACME 验证': 'ACME challenge',
    '301 重定向': '301 redirect',
    '{0} 个上游地址': (n) => count(n, 'upstream'),
    '{0} 个别名': (n) => count(n, 'alias', 'aliases'),
    '别名': 'Alias',
    '正则': 'Regex',
    '精确': 'Exact',
    '前缀': 'Prefix',
    '筛选时显示匹配数与规则总数，请求数和状态汇总整个站点':
      'The filter shows matching rules out of all rules. Requests and health cover the entire site.',
    '为 {0} 新增规则': 'Add a rule for {0}',
    '{0} 个站点': (n) => count(n, 'site'),
    '{0} 条规则': (n) => count(n, 'rule'),
    '没有匹配的路由': 'No matching routes.',
    '当前授权范围内没有路由': 'No routes in your scope.',
    '还没有路由，点击「新建路由」连接第一个上游。': 'Select “New route” to connect your first upstream.',

    // Route editor
    '新建路由': 'New route',
    '编辑规则': 'Edit rule',
    '新增规则': 'Add rule',
    '匹配域名': 'Host',
    '精确路径': 'Exact path',
    '路径前缀': 'Path prefix',
    '规则名称': 'Rule name',
    '留空自动生成': 'Leave blank to generate a name',
    '自动 · {0}': 'Auto · {0}',
    '域名别名': 'Domain aliases',
    '可选，多个域名用空格分隔': 'Optional, separated by spaces',
    '可信服务': 'Trusted service',
    '选择服务填入上游地址': 'Select a service to fill in its upstreams',
    '上游地址': 'Upstream addresses',
    '每行一个主机与端口，可加 https://。默认轮询，自动跳过不可达节点。':
      'Enter one host:port per line. Add https:// for TLS. The default is round robin. Unreachable upstreams are skipped.',
    '读写超时（秒）': 'Read/write timeout (s)',
    '请求体上限（MiB）': 'Max body size (MiB)',
    '跨域来源': 'Allowed origins (CORS)',
    '每行一个完整的来源。留空沿用上游响应，单独填写 * 允许所有来源。':
      'Enter one origin per line. Leave blank to keep upstream CORS headers, or enter * alone to allow any origin.',
    '精确匹配': 'Exact match',
    '{0} KiB 请求上限': 'Body limit of {0} KiB',
    '公开缓存': 'Public cache',
    '保存时保留高级策略，可在 TOML 中编辑。': 'Saving preserves advanced policies. Edit them in TOML.',
    '查看配置': 'View config',
    '删除': 'Delete',
    '删除路由': 'Delete route',
    '确定删除「{0}」？新请求将立即停止匹配这条规则。': 'Delete “{0}”? New requests will no longer match this rule.',
    '提交变更': 'Submit change',
    '提交草稿': 'Submit draft',
    '保存并生效': 'Save and apply',

    // Configuration, review and deployment
    '配置文件': 'Configuration',
    'TOML 配置': 'TOML configuration',
    '已同步': 'In sync',
    '尚未发布': 'Unpublished changes',
    '配置版本': 'Config version',
    'HTTP 路由和 TCP 转发可热更新': 'Apply HTTP and TCP rules without restarting.',
    '路由协议': 'Routing protocol',
    '新建转发': 'New TCP rule',
    '编辑转发': 'Edit TCP rule',
    '编辑': 'Edit',
    '转发模式': 'Forwarding mode',
    'TLS 透传': 'TLS passthrough',
    '仅匹配完整域名，证书由上游提供。': 'Match the exact SNI hostname. The upstream presents the certificate.',
    '每行一个主机与端口，不加协议前缀。': 'Enter one host:port per line without a scheme.',
    '负载均衡': 'Load balancing',
    '轮询': 'Round robin',
    '高级配置': 'Advanced settings',
    'IP 访问控制': 'IP access control',
    '允许来源': 'Allowed sources',
    '拒绝来源': 'Denied sources',
    '允许 {0} · 拒绝 {1}': 'Allow {0} · Deny {1}',
    '无 IP 限制': 'No IP restrictions',
    '仅限受信代理': 'Trusted proxies only',
    '每行一个 IP 或 CIDR。拒绝优先，允许列表留空时放行其余来源。': 'Enter one IP address or CIDR block per line. Deny takes precedence. An empty allowlist permits all other sources.',
    '允许列表检查客户端 IP。拒绝列表同时检查客户端和直连地址，请留意 CDN 出口。': 'The allowlist checks the client IP. The denylist also checks the direct peer, which may be a shared CDN address.',
    '只检查直连地址。已建立的连接不受影响。': 'Only the direct peer is checked. Existing connections stay open.',
    '同步到本站其他现有规则': 'Apply to other existing rules for this site',
    '同步 IP 访问控制': 'Apply IP access rules',
    '将覆盖 {0} 下 {1} 条规则的允许和拒绝列表，包含别名，跳过 ACME 验证。\n{2}\n\n{3}': 'Replace both lists on {1} rules for {0}, including aliases. ACME challenges are excluded.\n{2}\n\n{3}',
    '限制验证路径的来源可能导致证书续期失败。仍要发布吗？': 'Restricting the challenge path can prevent certificate renewal. Apply anyway?',
    'ACME 验证规则只能单独修改': 'Edit ACME challenge rules individually.',
    '请输入有效的 IP 地址或 CIDR': 'Enter a valid IP address or CIDR block.',
    '路由策略无效': 'Invalid route policy.',
    '建连超时（秒）': 'Connect timeout (s)',
    '空闲超时（秒）': 'Idle timeout (s)',
    '并发连接上限': 'Concurrent connection limit',
    '每条规则单独计数，0 表示不限。': 'Applies per rule. Set to 0 for unlimited connections.',
    '例如，内部服务': 'e.g. Internal service',
    '搜索名称、端口或 SNI': 'Search by name, port or SNI',
    '{0} 个监听地址': (n) => count(n, 'listener'),
    '还没有 TCP 规则，点击「新建转发」添加第一个监听地址。': 'Select “New TCP rule” to add your first listener.',
    '没有匹配的转发规则': 'No matching TCP rules.',
    '删除转发': 'Delete TCP rule',
    '确定删除「{0}」？已建立的连接将继续转发。': 'Delete “{0}”? Existing connections will remain open.',
    '请填写本机 IP 和端口，例如 127.0.0.1:9000 或 [::1]:9000。': 'Enter a local IP address and port, such as 127.0.0.1:9000 or [::1]:9000.',
    '确认监听范围': 'Confirm listener access',
    '「{0}」将监听所有网络接口，允许列表为空。': '“{0}” will listen on all interfaces with an empty allowlist.',
    'TCP 转发': 'TCP forwarding',
    '最少在途请求': 'Least requests',
    '最少连接': 'Least connections',
    '已切换上游 {0} 次': (n) => count(n, 'failover'),
    '规则 / SNI': 'Rule / SNI',
    '监听地址': 'Listener',
    '当前连接': 'Active connections',
    '累计连接': 'Total connections',
    '已拒绝': 'Denied',
    '转发失败': 'Failed',
    '编辑配置': 'Edit TOML',
    '{0} 条 TCP 规则': (n) => count(n, 'TCP rule'),
    '回退上一版': 'Roll back',
    '从磁盘重载': 'Reload from disk',
    '放弃更改': 'Discard',
    '复制': 'Copy',
    '校验': 'Validate',
    '保存前会再次校验': 'Validated again before saving',
    '{0} 条路由已载入': (n) => count(n, 'route') + ' loaded',
    '校验通过 · {0} 条路由': (n) => 'Valid · ' + count(n, 'route'),
    '版本 {0} 已生效': 'Version {0} is active.',
    '已有新版本，发布前请刷新': 'A newer version is active. Refresh before deploying.',
    '请先保存或放弃 TOML 草稿': 'Save or discard your TOML changes first.',
    '放弃草稿': 'Discard changes',
    '恢复当前运行版本，未保存的编辑将丢失。': 'Restore the active configuration? You’ll lose your unsaved changes.',
    '放弃': 'Discard',
    '已复制配置': 'Configuration copied.',
    '已选中配置，请使用系统复制快捷键': 'Configuration selected. Use your keyboard shortcut to copy it.',
    '重新读取 TOML、证书和 DNS。校验通过后生效，未保存草稿将被替换。':
      'Reload TOML and certificates and resolve DNS again? If validation passes, the new configuration takes effect immediately and replaces your unsaved draft.',
    '重载': 'Reload',
    '回退配置': 'Roll back configuration',
    '将上一份配置写回磁盘并立即生效，未保存的草稿会被替换。':
      'Write the previous configuration to disk and apply it now? This replaces your unsaved draft.',
    '回退': 'Roll back',
    '审核变更，查看发布结果或恢复上一份配置': 'Review changes, track deployments and roll back configurations',
    '变更预览': 'Preview',
    '已生效': 'Applied',
    '等待回执': 'Awaiting confirmation',
    '已取消': 'Canceled',
    '待审核': 'Pending review',
    '待 Owner 审核': 'Owner review required',
    '发布失败': 'Deployment failed',
    '版本冲突': 'Revision conflict',
    '变更': 'Change',
    '提交者': 'Author',
    '更新时间': 'Updated',
    '回滚': 'Rollback',
    '配置发布': 'Deployment',
    '审核': 'Review',
    '详情': 'Details',
    '暂无变更。提交路由或配置后，发布记录会显示在这里。': 'Route and configuration changes will appear here after submission.',
    '提交者 {0}　执行者 {1}　{2}': 'Author {0} · Actor {1} · {2}',
    '此变更涉及受限路径或未登记的上游，目前仅通过静态检查。请核对域名、路径和地址。Owner 批准后，节点将校验并发布。':
      'This change affects a restricted path or an unlisted upstream. Only static checks have passed. Verify domains, paths and addresses. After owner approval, the node will validate and apply the change.',
    '未检测到字段差异': 'No field changes detected.',
    '路由顺序': 'Route order',
    '同优先级的规则按配置顺序匹配，先匹配的规则生效。': 'For rules with equal priority, the first match in configuration order wins.',
    '网关': 'Gateway',
    '回滚配置': 'Roll back configuration',
    '恢复本次发布之前的配置，并创建新的发布记录。': 'Restore the configuration from before this deployment? This creates a new deployment record.',
    '确认回滚': 'Roll back',
    '已取消草稿': 'Draft canceled.',
    '配置已生效': 'Configuration applied.',
    '取消草稿': 'Cancel draft',
    '批准并发布': 'Approve and deploy',
    '确认发布': 'Deploy',
    '回滚此发布': 'Roll back deployment',
    '没有可恢复的版本': 'No previous configuration to restore.',
    '草稿已提交，等待 Owner 审核': 'Draft submitted for owner review.',

    // API keys and permissions
    '为每个 Agent 单独授权，密钥仅在创建时可复制': 'Give each agent its own key. You can only copy it when you create it.',
    '角色': 'Role',
    '节点与域名': 'Nodes and domains',
    '有效期': 'Expiration',
    '长期有效': 'No expiration',
    '撤销': 'Revoke',
    '撤销密钥': 'Revoke key',
    '将立即删除「{0}」及关联会话。此操作无法撤回。': 'Delete “{0}” and end all its sessions immediately? This cannot be undone.',
    '暂无有效密钥。为 Agent 创建独立身份。': 'No active keys. Create a separate key for each agent.',
    '创建密钥': 'Create key',
    '创建管理密钥': 'Create API key',
    '编辑管理密钥': 'Edit API key',
    '保存': 'Save',
    '保持至 {0}': 'Keep {0}',
    '扩大授权范围': 'Expand access',
    '将扩大「{0}」的授权范围（{1}）。所有使用该密钥的客户端将立即获得新权限。':
      'Expand access for “{0}” ({1})? All clients using this key will gain the new permissions immediately.',
    '确认保存': 'Confirm changes',
    '密钥已更新，原密钥继续有效。': 'Access updated. Clients can keep using the same key.',
    '更新密钥': 'Key updated',
    '名称': 'Name',
    '部署助手': 'Deployment assistant',
    '权限': 'Role',
    'Viewer · 只读': 'Viewer · Read only',
    'Editor · 提交草稿': 'Editor · Draft changes',
    'Operator · 可发布': 'Operator · Deploy changes',
    '授权域名': 'Allowed domains',
    'api.example.com 或 *.example.com': 'api.example.com or *.example.com',
    '空格分隔，单独使用 * 表示全部业务域名': 'Separate domains with spaces. Use * alone for all application domains.',
    '高级限制': 'Advanced restrictions',
    '上游授权': 'Upstream permissions',
    '智能授权': 'Smart access',
    '指定上游': 'Approved upstreams',
    '仅现有绑定': 'Existing bindings only',
    '按完整地址匹配，多个地址用空格分隔。': 'List exact upstream addresses separated by spaces.',
    '来源 IP 范围': 'Source IP ranges',
    '可选，CIDR 用空格分隔': 'Optional, space-separated CIDR blocks',
    '可发现可信服务。所有变更由 Owner 审核发布。': 'Discover trusted services. An owner reviews and deploys every change.',
    '可发布可信服务。其他上游仅能提交草稿，由 Owner 审核发布。': 'Deploy routes to trusted services. Other upstreams require owner review and deployment.',
    '新增或更换绑定时，只能使用下方地址。': 'New or updated bindings can only use the addresses listed below.',
    '可调整路由参数或删除路由，不能新增或更换绑定。': 'Edit route settings or delete routes. Upstream bindings cannot be added or changed.',
    '「{0}」已创建。窗口已关闭，如需复制请撤销后重新创建。': 'Key “{0}” was created after the dialog closed. To copy it, revoke it and create a new key.',
    '创建结果未确认，请先刷新密钥列表。': 'Key creation could not be confirmed. Refresh the key list before retrying.',
    '密钥已创建': 'API key created',
    '完成': 'Done',
    '复制会带上完整密钥，仅发给可信的 Agent。': 'The clipboard will contain the full key. Share it only with a trusted agent.',
    '给 Agent 的指令预览': 'Agent instructions preview',
    '仅复制密钥': 'Copy key only',
    '复制给 Agent': 'Copy for agent',
    '已复制指令和密钥，粘贴后即可补充任务。': 'Instructions and key copied. Paste them and add your task.',
    '已复制密钥。': 'Key copied.',
    '浏览器未允许自动复制，请手动复制已选中的内容。': 'Clipboard access was blocked. Copy the selected text manually.',

    // Audit events
    '最近的授权和配置操作': 'Recent access and configuration changes',
    '时间': 'Time',
    '操作': 'Action',
    '执行者': 'Actor',
    '重载配置': 'Configuration reloaded',
    '提交上游审核': 'Upstream review requested',
    '开始发布': 'Deployment started',
    '发布生效': 'Deployment applied',
    '暂无操作记录': 'No events recorded.',

    // Management API errors. Keep wire messages stable for older nodes and clients.
    '文件超过 256 KiB': 'File exceeds 256 KiB.',
    '磁盘文件已有改动，请先从磁盘重载': 'The file has changed. Reload from disk first.',
    '正在发布另一项更改，请稍后重试': 'Another deployment is in progress. Try again shortly.',
    '无法打开配置目录': 'Cannot open the configuration directory.',
    '节点正在升级，请稍后重试': 'This node is upgrading. Try again shortly.',
    '运行配置已更新，请先载入最新版本': 'The active configuration changed. Load the latest revision first.',
    '没有可回退的版本': 'No previous configuration to roll back to.',
    '请提交一份完整的 TOML 或一项路由变更': 'Provide the complete TOML configuration or one route change.',
    '仅允许本地同源管理请求': 'Local admin requests must be same-origin.',
    '管理入口需要 HTTPS 回源': 'The admin console requires HTTPS to the origin.',
    '管理入口未配置密钥': 'No admin key is configured.',
    '仅允许同源管理请求': 'Admin requests must be same-origin.',
    '此节点未托管管理中心': 'This node does not host the console.',
    '缺少管理请求标记': 'Missing admin request header.',
    '请输入有效的管理密钥': 'Enter a valid API key.',
    '没有这个接口': 'Endpoint not found.',
    '配置处理失败': 'Could not process the configuration.',
    '请输入管理密钥': 'Enter your API key.',
    '仅允许同源控制台请求': 'Console requests must be same-origin.',
    '无法创建登录会话': 'Could not start a session.',
    '无法识别来源': 'Could not identify the request origin.',
    '无效的 JSON 请求': 'Invalid JSON request.',
    '管理中心暂时不可用，请确认发布记录后再重试': 'Control is unavailable. Check deployment history before retrying.',
    '管理请求过大': 'Admin request too large.',
    '请求体不完整': 'Incomplete request body.',
    '找不到节点': 'Node not found.',
    '节点状态异常': 'Invalid node state.',
    '请指定 node': 'Select a node.',
    '无效路径': 'Invalid path.',
    '此接口不接受查询参数': 'This endpoint does not accept query parameters.',
    '仅支持 node 筛选': 'Only the node filter is supported.',
    '请在请求体指定 node': 'Specify the node in the request body.',
    '需要 node、revision 和一项合法变更': 'Provide a node, revision and one valid change.',
    '节点正在发布': 'Deployment in progress on this node.',
    '缺少 revision': 'Missing configuration revision.',
    '密钥或登录会话无效，请重新登录': 'Invalid key or expired session. Sign in again.',
    '缺少会话标识': 'Missing session ID.',
    '密钥已失效': 'This key is no longer valid.',
    '不支持此操作': 'Unsupported operation.',
    '无效的上游授权策略': 'Invalid upstream permission policy.',
    '请提供名称、角色、节点和域名范围': 'Enter a name and role, select at least one node and specify the allowed domains.',
    '仅指定上游策略需要填写完整地址，智能授权适用于 Editor 和 Operator':
      'Only approved upstreams require exact addresses. Smart access is available to editors and operators.',
    '授权范围、角色或有效期不合法': 'Invalid scope, role or expiration.',
    '找不到密钥': 'Key not found.',
    '请提供密钥版本': 'Include the current key revision.',
    '请提供密钥变更': 'Specify at least one change to the key.',
    '请确认授权变更': 'Confirm the permission changes.',
    '请确认扩大授权范围': 'Confirm the expanded access.',
    '密钥已更新，请重新打开编辑': 'This key has changed. Reopen it to see the latest settings.',
    '已有同名有效密钥': 'An active key already uses this name.',
    '授权已变更，正在刷新': 'Your permissions have changed. Refreshing…',
    '权限或资源范围不足': 'Your role or access scope does not allow this operation.',
    '存储操作失败': 'Storage operation failed.',
    '找不到变更': 'Change not found.',
    '配置版本已变化，请刷新并重新预览': 'The configuration changed. Refresh and preview again.',
    '节点配置不可用': 'Node configuration unavailable.',
    '请指定一项路由操作': 'Specify one route operation.',
    '完整配置不能同时指定路由': 'Submit either the full configuration or a route change.',
    '找不到路由': 'Route not found.',
    '请指定删除的路由': 'Specify the route to delete.',
    '请指定要修改的路由': 'Specify the route to edit.',
    'patch 不能为空': 'The patch cannot be empty.',
    '不支持该路由字段': 'Unsupported route field.',
    '路由字段类型错误': 'Invalid route field type.',
    '请提供路由': 'Provide a route.',
    '结构化操作不允许修改高级策略或 ID': 'Advanced policies and IDs cannot be changed in the route editor.',
    '节点正在校验或发布': 'The node is validating or applying a change.',
    '修改网关监听地址等设置需在本机修改并重启': 'Edit gateway settings on the host and restart. Only access_log can be updated live.',
    '请指定一项 TCP 规则操作': 'Specify one TCP rule change.',
    'TCP 规则不存在': 'TCP rule not found.',
    '请在 TOML 中使用 [[streams]] 定义 TCP 规则': 'Use [[streams]] in TOML for TCP rules.',
    '节点尚未就绪': 'The node is not ready yet.',
    'TCP 上游只接受主机:端口，不填写协议': 'Use host:port without a scheme for TCP upstreams.',
    'TCP 规则名称为空、重复或过长': 'Use a unique TCP rule name of 1–128 bytes.',
    'TCP 监听地址无效或与网关端口冲突': 'Invalid TCP listener or a port conflict with the gateway.',
    'SNI 必须是完整域名': 'Use an exact DNS name for SNI.',
    '共用 TCP 端口须使用同一监听地址和不同的 SNI 域名': 'Rules sharing a TCP port require the same listener address and distinct SNI names.',
    'TCP 连接超时应为 1–300 秒，空闲超时应为 1–86400 秒': 'Set the TCP connect timeout to 1–300 seconds and the idle timeout to 1–86400 seconds.',
    'TCP 规则需要 1 至 64 个不重复的上游地址': 'Specify 1–64 distinct TCP upstreams.',
    '监听地址总数超过 32，无法平滑交接': 'Listener handoff supports up to 32 sockets in total.',
    '增删或修改 TCP 监听地址需在本机修改配置并重启': 'To add, remove or change a TCP listener, edit the configuration on the host and restart.',
    '配置没有变化': 'No configuration changes.',
    '此节点正在发布': 'A deployment is in progress on this node.',
    '等待节点重连并确认上次发布': 'Waiting for the node to reconnect and confirm the previous deployment.',
    '此变更需要 Owner 审核并发布': 'An owner must review and deploy this change.',
    '当前授权不足，请由 Owner 执行回滚': 'An owner must review and perform this rollback.',
    '请重新预览并由 Owner 审核': 'Preview again and request owner review.',
    '节点拒绝配置': 'The node rejected the configuration.',
    '尚未收到节点回执，请查询变更状态': 'The node has not confirmed the deployment. Check the change status.',
    '节点离线或连接超时，请检查实际生效版本': 'Node offline or connection timed out. Check the active revision.',
    '服务清单不可用，请联系 Owner 检查节点清单': 'Service discovery unavailable. Ask an owner to check the service list for this node.',
    '文件不能超过 256 KiB': 'File size cannot exceed 256 KiB.',
    '服务名限 1 至 64 个英文字母、数字、下划线或连字符': 'Use 1–64 letters, digits, underscores or hyphens for service names.',
    '配置不能超过 256 KiB': 'Configuration cannot exceed 256 KiB.',
    '管理地址必须是回环地址，例如 127.0.0.1:9080': 'The admin listener must use a loopback address such as 127.0.0.1:9080.',
    '流量端口和管理端口必须非零且不同': 'Traffic and admin ports must be distinct and nonzero.',
    'threads 取值为 0 到 256': 'Set threads to a value between 0 and 256.',
    'https 监听地址和 [[gateway.tls]] 需同时配置，并使用独立端口': 'Configure the HTTPS listener and [[gateway.tls]] together on a dedicated port.',
    '路由 ID 不合法或已存在': 'Invalid or duplicate route ID.',
    '请在 TOML 中使用 [[routes]] 定义路由': 'Use [[routes]] to define routes in TOML.',
    '路由不存在': 'Route not found.',
    '高级策略请通过完整 TOML 修改': 'Edit advanced policies in the full TOML configuration.',
    '缺少路由索引': 'Missing route index.',
    '本地文件须引用 gateway.files 中的名称，并使用 exact 匹配': 'Use exact path matching and a file name from gateway.files.',
    '请配置 gateway.acme_root 和标准的 ACME 路径': 'Configure gateway.acme_root and the standard ACME challenge path.',
    '跳转地址必须为完整的 HTTP 或 HTTPS URL': 'Enter an absolute HTTP or HTTPS redirect URL.',
    '无效的 CORS 配置': 'Invalid CORS configuration.',
    '证书链为空': 'Empty certificate chain.',
    '证书与私钥不匹配': 'The certificate does not match the private key.',
    'mTLS 需要有效的客户端 CA 和 https_only = true': 'Mutual TLS requires a valid client CA and https_only = true.',
  };

  // Translate only known message templates. Keep names, addresses and parser details verbatim.
  const errors = [
    [/^请输入有效的 IP 地址或 CIDR at line \d+ column \d+$/, 'Enter a valid IP address or CIDR block.'],
    [/^TCP 监听地址「(.+)」不可用 (.+)$/, 'Cannot bind TCP listener “$1”. $2'],
    [/^请检查第 (\d+) 行附近的 TOML 和必填字段$/, 'Check the TOML syntax and required fields near line $1.'],
    [/^请检查 ([\w-]+) 的 domains$/, 'Check the domains for service “$1”.'],
    [/^([\w-]+) 需要 1 至 64 个不重复的完整上游地址$/, 'Specify 1–64 unique upstream addresses (host:port) for service “$1”.'],
    [/^请求失败 (\d+)$/, 'Request failed (HTTP $1).'],
    [/^上游地址「(.*)」无效，需要 主机:端口$/, 'Invalid upstream “$1”. Expected host:port.'],
    [/^路由名称为空、重复或过长「(.*)」$/, 'Route name “$1” is empty, duplicated or too long.'],
    [/^「(.*)」需要合法的域名或 \*，路径应以 \/ 开始且不含查询参数$/, 'For “$1”, use a valid domain or *. The path must start with / and contain no query string.'],
    [/^管理域名 (.*) 仅支持 ACME 验证路由$/, 'Only ACME challenge routes are allowed on the admin domain $1.'],
    [/^无效或重复的路由匹配条件 (.*)$/, 'Invalid or duplicate route match for $1.'],
    [/^「(.*)」需要 1 至 64 个不重复的上游地址$/, 'Specify 1–64 unique upstream addresses for “$1”.'],
    [/^「(.*)」超时应为 1–86400 秒，请求体上限应为 1–65536 MiB$/, 'For “$1”, set a timeout of 1–86400 seconds and a body limit of 1–65536 MiB.'],
    [/^「(.*)」跨域来源应填写完整源，.*$/, 'For “$1”, enter a full origin such as https://admin.example.com or use * alone.'],
    [/^「(.*)」应设置上游地址，或选择一种本地响应方式$/, 'Specify upstream addresses or one local response for “$1”.'],
    [/^「(.*)」路由策略组合或范围无效$/, 'Incompatible policy settings or values out of range for “$1”.'],
    [/^响应头名称无效 (.*)$/, 'Invalid response header name “$1”.'],
    [/^不可改写传输头 (.*)$/, 'Cannot rewrite transport header “$1”.'],
    [/^响应头值无效 (.*)$/, 'Invalid value for response header “$1”.'],
    [/^无法解析「(.*)」 (.*)$/, 'Cannot resolve “$1”. $2'],
    [/^请勿将上游「(.*)」指向本机网关或管理端口$/, 'Upstream “$1” cannot point to a local gateway or admin listener.'],
    [/^「(.*)」未解析到任何地址$/, 'No addresses resolved for “$1”.'],
    [/^HTTPS 域名不合法或重复 (.*)$/, 'Invalid or duplicate HTTPS domain “$1”.'],
    [/^无法加载 (\S+) 的 TLS 配置 (.*)$/, (_, host, error) => 'Cannot load TLS settings for ' + host + '. ' + tr(error)],
  ];

  function count(n, one, many = one + 's') {
    return n + ' ' + (String(n) === '1' ? one : many);
  }

  function tr(source, ...args) {
    const value = isEnglish() && Object.hasOwn(english, source) ? english[source] : source;
    if (typeof value === 'function') return value(...args);
    return args.length ? value.replace(/\{(\d+)\}/g, (_, i) => args[i]) : value;
  }

  function problem(message) {
    if (!isEnglish() || !message) return message;
    const prefix = message.match(/^services\/[\w-]+\.toml · /)?.[0] || '';
    const detail = message.slice(prefix.length);
    for (const [pattern, replacement] of errors) {
      if (pattern.test(detail)) return prefix + detail.replace(pattern, replacement);
    }
    return prefix + tr(detail);
  }

  // Capture only the original HTML, before the console inserts any runtime data.
  const labels = [];
  const texts = document.createTreeWalker(document, NodeFilter.SHOW_TEXT);
  while (texts.nextNode()) {
    const text = texts.currentNode;
    const source = text.data.trim();
    if (Object.hasOwn(english, source)) labels.push(() => { text.data = tr(source); });
  }
  for (const attr of ['title', 'placeholder', 'aria-label']) {
    for (const el of document.querySelectorAll('[' + attr + ']')) {
      const source = el.getAttribute(attr);
      if (Object.hasOwn(english, source)) labels.push(() => el.setAttribute(attr, tr(source)));
    }
  }

  const toggles = document.querySelectorAll('.language');
  const isEnglish = () => document.documentElement.lang === 'en';
  let dates;
  const date = (seconds) => seconds ? dates.format(seconds * 1000) : '—';
  function set(locale) {
    document.documentElement.lang = locale;
    dates = new Intl.DateTimeFormat(isEnglish() ? 'en-GB' : 'zh-CN', {
      dateStyle: 'medium', timeStyle: 'medium', hour12: false,
    });
    for (const label of labels) label();
    for (const button of toggles) {
      button.textContent = isEnglish() ? '中文' : 'EN';
      button.lang = isEnglish() ? 'zh-CN' : 'en';
      button.title = isEnglish() ? '切换到中文' : 'Switch to English';
      button.setAttribute('aria-label', button.title);
    }
  }
  set(preference('xabcio.language') === 'en' ? 'en' : 'zh-CN');
  function onChange(render) {
    for (const button of toggles) {
      button.onclick = () => {
        set(isEnglish() ? 'zh-CN' : 'en');
        preference('xabcio.language', document.documentElement.lang);
        render();
      };
    }
  }
  // Navigation uses plurals. A column identifies one resource and an event describes a completed action.
  const columns = { 节点: 'Node' };
  const events = { 创建密钥: 'Key created', 撤销密钥: 'Key revoked', 提交草稿: 'Draft submitted', 取消草稿: 'Draft canceled' };
  const column = (name) => isEnglish() && columns[name] || tr(name);
  const event = (name) => isEnglish() && events[name] || tr(name);
  return { tr, problem, date, column, event, isEnglish, onChange };
})();
const { tr, problem } = i18n;

function preference(name, value) {
  try {
    if (value !== undefined) localStorage.setItem(name, value);
    return localStorage.getItem(name);
  } catch {
    return null;
  }
}
