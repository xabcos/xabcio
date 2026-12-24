'use strict';
// Both the console and external agents use the same versioned changes and grants.
const fleet = (() => {
  let user,
    nodes = [],
    selected = '',
    issuedKey = '',
    keyDialog,
    page,
    panel,
    last = 0;
  const pages = {
    overview: ['网关概览', '所有在线节点的实时流量与运行状态'],
    nodes: ['节点', '各节点的连接状态与运行信息'],
    certificates: ['证书', '这里显示已加载的证书。请在对应节点续期或移除。'],
    deployments: ['发布', '审核变更，查看发布结果或恢复上一份配置'],
    keys: ['管理密钥', '为每个 Agent 单独授权，密钥仅在创建时可复制'],
    events: ['事件', '最近的授权和配置操作'],
  };
  const changes = {
    preview: ['变更预览', 'local'],
    applied: ['已生效', 'up'],
    applying: ['等待回执', 'pending'],
    cancelled: ['已取消', 'local'],
    draft: ['待审核', 'pending'],
    review: ['待 Owner 审核', 'pending'],
    failed: ['发布失败', 'down'],
    conflict: ['版本冲突', 'down'],
  };
  const status = (name) => {
    const [label, style] = changes[name] ?? [name, 'down'];
    return [tr(label), style];
  };
  const connection = (n) => (n.online ? badge(tr('在线'), 'up') : badge(tr('离线'), 'down'));
  const { date } = i18n;
  const label = (id) => nodes.find((n) => n.id === id)?.name || id;
  const compact = (id) => (id === 'owner' ? 'Owner' : id?.slice(-8) || '—');
  const split = (s) =>
    s
      .trim()
      .split(/[\s,，]+/)
      .filter(Boolean);
  const scoped = (path) => (selected ? path + '?node=' + selected : path);
  const owner = () => user?.role === 'owner';
  const active = () => user?.mode === 'control';
  const canPublish = () => owner() || user?.role === 'operator';
  const policies = { smart: '智能授权', exact: '指定上游', existing: '仅现有绑定' };
  const draft = (c) => c.status === 'draft' || c.status === 'review';
  function btn(text, fn, style = 'outline') {
    const b = node('button', style, tr(text));
    b.type = 'button';
    b.onclick = async () => {
      b.disabled = true;
      try {
        await fn();
      } catch (e) {
        if ($('details').open) $('detailError').textContent = problem(e.message);
        else note(problem(e.message));
      } finally {
        b.disabled = false;
      }
    };
    return b;
  }
  function cell(title, detail) {
    const c = node('div', 'pairCell', title);
    if (detail) c.append(node('small', '', detail));
    return c;
  }
  function table(columns, rows, empty) {
    const box = node('div', 'table report');
    if (!rows.length) {
      box.append(node('div', 'quiet', tr(empty)));
      return box;
    }
    const labels = columns.map(i18n.column);
    const t = node('table'),
      header = t.createTHead().insertRow();
    for (const title of labels) header.append(node('th', '', title));
    const body = t.createTBody();
    for (const row of rows) {
      const r = body.insertRow();
      row.forEach((v, i) => {
        const c = r.insertCell();
        c.dataset.label = labels[i];
        c.append(v instanceof Node ? v : String(v ?? '—'));
      });
    }
    box.append(t);
    return box;
  }
  // Build the table once per revision. Polling must preserve focus and open drafts.
  function streams(rules) {
    if (!rules) {
      $('tcpRows').replaceChildren();
      return;
    }
    const updates = [];
    const rows = rules.map((r, i) => {
      const counts = ['active', 'connections', 'denied', 'failures'].map((key) => ({ key, value: node('span') }));
      const target = node('div', 'pairCell');
      let row, health, failovers;
      const search = [r.name, r.listen, r.sni, ...r.rule.targets, ...r.targets.map((t) => t.addr)].join(' ').toLowerCase();
      const edit = btn('编辑', () => openRoute(i));
      updates.push((query, filter) => {
        const next = targetStatus(r);
        const visible = (!filter || filter === next) && search.includes(query);
        row ??= edit.closest('tr');
        if (row.hidden === visible) row.hidden = !visible;
        if (!visible) return false;
        for (const c of counts) {
          if (c.last === r[c.key]) continue;
          c.last = r[c.key];
          c.value.textContent = fmt(c.last);
        }
        if (next === health && failovers === r.failovers) return true;
        health = next;
        failovers = r.failovers;
        target.replaceChildren(badge(tr(statusNames[next]), next), node('small', '', r.rule.targets.join(', ')));
        const details = [];
        if (r.rule.balance === 'least_active') details.push(tr('最少连接'));
        if (failovers) details.push(tr('已切换上游 {0} 次', fmt(failovers)));
        if (details.length) target.append(node('small', '', details.join(' · ')));
        return true;
      });
      return [cell(r.name, r.sni), r.listen, target, ...counts.map((c) => c.value), edit];
    });
    $('tcpRows').replaceChildren(table(
      ['规则 / SNI', '监听地址', '上游地址', '当前连接', '累计连接', '已拒绝', '转发失败', ''], rows,
      '还没有 TCP 规则，点击「新建转发」添加第一个监听地址。',
    ));
    return (query, filter) => {
      let visible = 0;
      for (const update of updates) if (update(query, filter)) visible++;
      $('count').textContent = tr('{0} 条规则', visible);
      $('tcpEmpty').hidden = !rules.length || visible > 0;
      $('tcpRows').hidden = !$('tcpEmpty').hidden;
    };
  }
  function diagnostics(routes) {
    const box = $('diagnostics');
    box.hidden = tcpView || !routes.length || routes.some((r) => !r.diagnostics);
    if (box.hidden) {
      $('signals').textContent = '';
      $('breakdown').replaceChildren();
      return;
    }
    let streams = 0,
      limited = 0,
      missing = 0;
    const rows = [];
    for (const r of routes) {
      const d = r.diagnostics;
      streams += d.streams;
      limited += d.upstream_429 + d.gateway_429;
      missing += d.no_response;
      if (!box.open) continue;
      const values = [
        r.active, d.streams, d.upstream_429, d.gateway_429, d.upstream_5xx, d.gateway_5xx, d.no_response,
      ];
      if (values.some(Boolean)) rows.push([cell(r.name, r.host + r.path), ...values.map(fmt)]);
    }
    $('signals').textContent = tr('流式连接 {0} · 429 响应 {1} · 无状态码 {2}', fmt(streams), fmt(limited), fmt(missing));
    if (box.open) {
      $('breakdown').replaceChildren(
        table(
          ['路由名称', '处理中', '流式连接', '上游 429', '网关 429', '上游 5xx', '网关 5xx', '无状态码'],
          rows,
          '当前没有在途请求，也没有记录到 429、5xx 或缺少状态码的请求',
        ),
      );
    }
  }
  function sameNodes(a, b) {
    return a.length === b.length && a.every((n, i) => n.id === b[i].id && n.name === b[i].name);
  }
  function setNodes(list) {
    const peer = $('peer');
    if (!peer.length || !sameNodes(nodes, list)) {
      peer.replaceChildren(new Option(tr('全部节点'), ''), ...list.map((n) => new Option(n.name, n.id)));
      // A missing node must not silently redirect a filter or draft to another node.
      if (selected && !list.some((n) => n.id === selected)) {
        const missing = new Option(selected, selected);
        missing.disabled = true;
        peer.add(missing);
      }
      peer.value = selected;
    }
    nodes = list;
  }
  function pick(id) {
    if (dirty && selected !== id) {
      $('peer').value = selected;
      note(tr('请先保存或放弃 TOML 草稿'));
      return false;
    }
    if (selected !== id) {
      state = null;
      panel = null;
      selected = id;
      samples = [];
      $('raw').value = '';
      $('rows').replaceChildren();
      streams();
      $('peer').value = id;
    }
    last = 0;
    return true;
  }
  function inventory() {
    return table(
      ['节点', '连接', '程序版本', '工作线程', '运行时间'],
      nodes.map((n) => [
        cell(n.name, n.id),
        connection(n),
        n.build || n.last_report?.build || '—',
        n.workers,
        n.online ? uptime(n.uptime) : '—',
      ]),
      '暂无已登记的节点',
    );
  }
  // Keep each row and its focus while counters change. Only the affected
  // node needs a new badge and action when its connection changes.
  function overview(items) {
    const fields = ['routes', 'requests', 'active', 'failures'];
    let totals, rows;
    function render() {
      const metrics = node('div', 'metrics totals');
      totals = ['在线节点', '路由', '累计请求', '处理中', '5xx 响应'].map((title) => {
        const box = node('div'), value = node('strong');
        box.append(node('span', '', tr(title)), value);
        metrics.append(box);
        return value;
      });
      const label = node('div', 'toolbar');
      label.append(node('h2', '', tr('节点运行情况')));
      rows = items.map((n) => ({
        name: cell(n.name, n.id),
        status: node('span'),
        counts: fields.map(() => node('span')),
        action: node('div'),
      }));
      update(items);
      return [metrics, label, table(
        ['节点', '连接', '路由', '累计请求', '处理中', '5xx', ''],
        rows.map((r) => [r.name, r.status, ...r.counts, r.action]),
        '暂无已登记的节点',
      )];
    }
    function text(el, value) {
      if (el.textContent !== value) el.textContent = value;
    }
    function update(next) {
      if (!sameNodes(items, next)) return false;
      items = next;
      const sums = [0, 0, 0, 0, 0];
      items.forEach((n, i) => {
        const row = rows[i];
        if (row.online !== n.online) {
          row.online = n.online;
          row.status.replaceChildren(connection(n));
          row.action.replaceChildren(n.online ? btn('查看路由', () => {
            if (pick(n.id)) location.hash = 'routes';
          }, 'plain') : cell(tr('已断开')));
        }
        if (n.online) sums[0]++;
        fields.forEach((key, j) => {
          if (n.online) sums[j + 1] += n[key];
          text(row.counts[j], n.online ? fmt(n[key]) : '—');
        });
      });
      totals.forEach((el, i) => text(el, i ? fmt(sums[i]) : sums[0] + ' / ' + items.length));
      return true;
    }
    return { render, update };
  }
  function validity(expires) {
    const remaining = expires * 1000 - Date.now();
    if (remaining <= 0) return badge(tr('已过期'), 'down');
    const days = Math.floor(remaining / 86400000);
    return badge(days ? tr('{0} 天', days) : tr('不足 1 天'), days < 30 ? 'pending' : 'up');
  }
  async function loadCertificates(items) {
    const lists = await Promise.all(items.map((n) => n.online ? request('certificates?node=' + n.id) : null));
    for (const certs of lists) certs?.sort((a, b) => a.expires_at - b.expires_at);
    return () => {
      const rows = items.flatMap((n, i) => {
        if (!n.online) return [[n.name, connection(n), '—', '—']];
        return lists[i].map((c) => [
          cell(c.host, n.name),
          c.admin ? tr('管理入口') : c.mtls ? tr('双向 TLS') : 'HTTPS',
          date(c.expires_at),
          validity(c.expires_at),
        ]);
      });
      return [table(['域名', '用途', '到期时间', '剩余有效期'], rows, '未加载 TLS 证书')];
    };
  }
  function history(items) {
    return table(
      ['变更', '节点', '提交者', '更新时间', '状态', ''],
      items.map((c) => [
        cell(c.rollback_of ? tr('回滚') : tr('配置发布')),
        label(c.node),
        compact(c.author),
        date(c.updated_at),
        badge(...status(c.status)),
        btn(draft(c) && user.role !== 'viewer' ? '审核' : '详情', async () => details(await request('changes/' + c.id))),
      ]),
      '暂无变更。提交路由或配置后，发布记录会显示在这里。',
    );
  }
  // Show changed policy fields without dumping all the defaults for each path.
  function diffFields(side) {
    const { policy, ...fields } = side || {};
    for (const [key, value] of Object.entries(policy || {})) {
      if (value == null || value === false || (typeof value === 'object' && !Object.keys(value).length)) continue;
      fields['policy.' + key] = value;
    }
    return fields;
  }
  function details(c) {
    const { id } = c;
    $('changeTitle').textContent = label(c.node) + ' · ' + status(c.status)[0];
    $('changeInfo').textContent = tr('提交者 {0}　执行者 {1}　{2}', compact(c.author), compact(c.operator), date(c.updated_at));
    $('detailError').textContent = problem(c.reason || '');
    const diff = $('diff'),
      tools = $('changeTools');
    diff.replaceChildren();
    const review = c.status === 'review';
    if (review) {
      diff.append(node('p', '', tr('此变更涉及受限路径或未登记的上游，目前仅通过静态检查。请核对域名、路径和地址。Owner 批准后，节点将校验并发布。')));
    }
    if (!c.diff.length) diff.append(node('p', '', tr('未检测到字段差异')));
    for (const r of c.diff) {
      const block = node('section'),
        a = diffFields(r.before),
        b = diffFields(r.after);
      if (a.route_order) {
        const order = (side) => side.route_order.map((r) => r.name + ' (' + r.id + ')').join(' → ');
        block.append(
          node('h3', '', tr('路由顺序')),
          node('small', '', tr('同优先级的规则按配置顺序匹配，先匹配的规则生效。')),
          node('pre', 'removed', '− ' + order(a)),
          node('pre', 'added', '+ ' + order(b)),
        );
        diff.append(block);
        continue;
      }
      block.append(node('h3', '', r.stream ? 'TCP · ' + r.stream : b.name || a.name || tr('网关')));
      if (review && b.host) {
        const hosts = [b.host, ...(b.aliases || [])].join(', ');
        block.append(node('pre', '', [hosts + ' ' + b.path, ...b.targets].join('\n')));
      }
      for (const k of new Set([...Object.keys(a), ...Object.keys(b)])) {
        if (k === 'id' || JSON.stringify(a[k]) === JSON.stringify(b[k])) continue;
        const key = k.replace(/^policy\./, '');
        block.append(node('small', '', key === 'allow_clients' ? tr('允许来源') : key === 'deny' ? tr('拒绝来源') : k));
        for (const [v, kind, mark] of [
          [a[k], 'removed', '− '],
          [b[k], 'added', '+ '],
        ]) {
          if (v !== undefined) block.append(node('pre', kind, mark + JSON.stringify(v, null, 2)));
        }
      }
      diff.append(block);
    }
    const close = () => $('details').close();
    const act = async (action) => {
      if (action === 'cancel') await request('changes/' + id, null, 'DELETE');
      if (action === 'apply') await request('changes/' + id + '/apply', {});
      if (action === 'rollback') {
        const s = await request('metrics?node=' + c.node);
        if (!(await ask('回滚配置', '恢复本次发布之前的配置，并创建新的发布记录。', '确认回滚'))) return;
        await request('deployments/' + id + '/rollback', { revision: s.revision });
      }
      close();
      note(action === 'cancel' ? tr('已取消草稿') : tr('配置已生效'));
      refresh(true);
    };
    tools.replaceChildren(btn('关闭', close, 'plain'));
    if (draft(c) && user.role !== 'viewer') {
      tools.append(btn('取消草稿', () => act('cancel')));
      if (owner() || (!review && canPublish()))
        tools.append(btn(review ? '批准并发布' : '确认发布', () => act('apply'), 'primary'));
    }
    if (c.status === 'applied' && canPublish()) tools.append(btn('回滚此发布', () => act('rollback')));
    $('details').showModal();
  }
  function keyList(keys) {
    // Older Controls include both revoked and expired grants.
    const now = Date.now() / 1000;
    const active = keys.filter((k) => k.revoked_at == null && (k.expires_at == null || k.expires_at > now));
    return table(
      ['名称', '角色', '节点与域名', '有效期', ''],
      active.map((k) => [
        cell(k.name),
        cell(k.role[0].toUpperCase() + k.role.slice(1), k.role !== 'viewer' && tr(policies[k.upstream_policy])),
        cell(k.nodes.map(label).join(' · '), k.domains.join(', ')),
        k.expires_at ? date(k.expires_at) : tr('长期有效'),
        btn('编辑', () => openKey(k)),
      ]),
      '暂无有效密钥。为 Agent 创建独立身份。',
    );
  }
  function restrictions() {
    const { role, upstream_policy: policy, targets } = $('keyForm').elements;
    const viewer = role.value === 'viewer';
    const exact = !viewer && policy.value === 'exact';
    $('upstreamOptions').hidden = viewer;
    $('policyLabel').textContent = viewer ? '' : tr(policies[policy.value]);
    $('exactTargets').hidden = !exact;
    targets.required = exact;
    $('upstreamHint').textContent = {
      smart: role.value === 'editor' ? tr('可发现可信服务。所有变更由 Owner 审核发布。') :
        tr('可发布可信服务。其他上游仅能提交草稿，由 Owner 审核发布。'),
      exact: tr('新增或更换绑定时，只能使用下方地址。'),
      existing: tr('可调整路由参数或删除路由，不能新增或更换绑定。'),
    }[policy.value];
  }
  function openKey(key = null) {
    if ($('saveKey').disabled) return;
    keyDialog = { key };
    const form = $('keyForm');
    form.reset();
    $('keyTitle').textContent = tr(key ? '编辑管理密钥' : '创建管理密钥');
    $('saveKey').textContent = tr(key ? '保存' : '创建密钥');
    $('revokeKey').hidden = $('keepExpiry').hidden = $('keepExpiry').disabled = !key;
    const unlimited = form.elements.days.querySelector('[value="0"]');
    unlimited.hidden = unlimited.disabled = !!key && !key.expires_at;
    if (key) {
      const fields = form.elements;
      for (const name of ['name', 'role', 'upstream_policy']) fields[name].value = key[name];
      for (const name of ['domains', 'targets', 'ips']) fields[name].value = key[name].join(' ');
      const expiry = new Date(key.expires_at * 1000).toLocaleDateString(document.documentElement.lang, { dateStyle: 'medium' });
      $('keepExpiry').textContent = key.expires_at ? tr('保持至 {0}', expiry) : tr('长期有效');
      $('keepExpiry').title = key.expires_at ? date(key.expires_at) : '';
      fields.days.value = 'keep';
    }
    $('restrictions').open = !!key && (key.ips.length > 0 || key.upstream_policy === 'exact');
    restrictions();
    form.hidden = false;
    $('issued').hidden = true;
    $('grantError').textContent = '';
    $('grants').replaceChildren(
      ...nodes.map((n) => {
        const input = node('input');
        input.type = 'checkbox';
        input.name = 'nodes';
        input.value = n.id;
        input.checked = key ? key.nodes.includes(n.id) : n.id === selected || nodes.length === 1;
        const l = node('label');
        l.append(input, n.name);
        return l;
      }),
    );
    $('keyBox').showModal();
    form.querySelector('.fields').scrollTop = 0;
  }
  async function revokeKey() {
    const { key } = keyDialog;
    if (!(await ask('撤销密钥', '将立即删除「{0}」及关联会话。此操作无法撤回。', '撤销', key.name))) return;
    $('saveKey').disabled = $('revokeKey').disabled = true;
    try {
      await request('keys/' + key.id, null, 'DELETE');
      $('keyBox').close();
    } catch (err) {
      keyError(err);
    } finally {
      $('saveKey').disabled = $('revokeKey').disabled = false;
      refresh(true);
    }
  }
  async function updateKey(key, grant) {
    const path = 'keys/' + key.id;
    const patch = { revision: key.revision };
    for (const [name, value] of Object.entries(grant)) {
      if (JSON.stringify(value) !== JSON.stringify(key[name])) patch[name] = value;
    }
    if (Object.keys(patch).length === 1) return true;
    try {
      await request(path, patch, 'PATCH');
    } catch (err) {
      if (!err.expanded || !$('keyBox').open) throw err;
      const labels = {
        role: '角色', nodes: '节点', domains: '授权域名', upstream_policy: '上游授权',
        ips: '来源 IP 范围', expires_at: '有效期',
      };
      const fields = err.expanded.map((name) => tr(labels[name])).join(i18n.isEnglish() ? ', ' : '、');
      if (!(await ask('扩大授权范围', '将扩大「{0}」的授权范围（{1}）。所有使用该密钥的客户端将立即获得新权限。', '确认保存', key.name, fields))) return false;
      await request(path, { ...patch, confirm: true }, 'PATCH');
    }
    note(tr('密钥已更新，原密钥继续有效。'));
    return true;
  }
  function keyError(err) {
    $('grantError').textContent = problem(err.message);
    $('grantError').scrollIntoView({ block: 'nearest' });
  }
  async function saveKey(e) {
    e.preventDefault();
    const dialog = keyDialog;
    const { key } = dialog;
    const data = new FormData(e.target);
    const days = data.get('days');
    const grant = {
      name: data.get('name').trim(),
      role: data.get('role'),
      nodes: data.getAll('nodes'),
    };
    if (days !== 'keep') grant.expires_at = Number(days) ? Math.floor(Date.now() / 1000) + Number(days) * 86400 : null;
    for (const f of ['domains', 'ips']) grant[f] = split(data.get(f));
    if (grant.role !== 'viewer') {
      grant.upstream_policy = data.get('upstream_policy');
      if (grant.upstream_policy === 'exact') grant.targets = split(data.get('targets'));
    }
    $('grantError').textContent = '';
    $('createKey').disabled = $('saveKey').disabled = $('revokeKey').disabled = true;
    try {
      if (key) {
        if (!(await updateKey(key, grant))) return;
        $('keyBox').close();
        refresh(true);
        return;
      }
      const res = await request('keys', grant);
      refresh(true);
      if (keyDialog !== dialog || !$('keyBox').open) {
        if (owner()) note(tr('「{0}」已创建。窗口已关闭，如需复制请撤销后重新创建。', grant.name));
        return;
      }
      issuedKey = res.token;
      $('keyForm').hidden = true;
      $('issued').hidden = false;
      $('agentPrompt').value = agentPrompt();
      $('copyAgent').focus();
    } catch (err) {
      if ($('keyBox').open) keyError(err);
      else if (owner()) note(key ? problem(err.message) : tr('创建结果未确认，请先刷新密钥列表。'));
      if (key) refresh(true);
    } finally {
      $('createKey').disabled = $('saveKey').disabled = $('revokeKey').disabled = false;
    }
  }
  function agentPrompt(key = 'xio_••••••••') {
    const intro = i18n.isEnglish()
      ? 'Help me manage the XABCIO traffic gateway.\nRead ' + $('agentGuide').href + '\nThen check your permissions with this request.'
      : '请帮我管理 XABCIO 流量网关。\n先阅读 ' + $('agentGuide').href + '\n再用以下请求确认授权范围。';
    const limits = i18n.isEnglish()
      ? 'Use this key only on this site. Never include it in replies, logs or code.\nIf no task is specified, summarize your permissions and wait for instructions.'
      : '密钥仅限本站，勿写入回复、日志或代码。\n若未指定任务，请简述权限并等我指示。';
    return `${intro}\n\nGET ${location.origin}/api/me\nAuthorization: Bearer ${key}\n\n${limits}`;
  }
  async function copyKey(forAgent) {
    const key = issuedKey;
    if (!key) return;
    const text = forAgent ? agentPrompt(key) : key;
    const field = $('agentPrompt');
    try {
      await navigator.clipboard.writeText(text);
      if (key !== issuedKey) return;
      field.value = agentPrompt();
      $('copyStatus').textContent = forAgent ? tr('已复制指令和密钥，粘贴后即可补充任务。') : tr('已复制密钥。');
    } catch {
      if (key !== issuedKey || !$('keyBox').open) return;
      field.value = text;
      field.focus();
      field.select();
      $('copyStatus').textContent = tr('浏览器未允许自动复制，请手动复制已选中的内容。');
    }
  }
  function clearKey() {
    keyDialog = null;
    issuedKey = '';
    $('agentPrompt').value = '';
    $('copyStatus').textContent = '';
  }
  function events(list) {
    const captions = {
      'key.created': '创建密钥',
      'key.updated': '更新密钥',
      'key.revoked': '撤销密钥',
      'node.reload': '重载配置',
      'change.draft': '提交草稿',
      'change.review': '提交上游审核',
      'change.cancelled': '取消草稿',
      'change.applying': '开始发布',
      'change.applied': '发布生效',
      'change.failed': '发布失败',
      'change.conflict': '版本冲突',
    };
    return table(
      ['时间', '操作', '执行者', '节点'],
      list.map((e) => [
        date(e.at),
        i18n.event(captions[e.action]) || e.action,
        compact(e.actor),
        label(e.node) || '—',
      ]),
      '暂无操作记录',
    );
  }

  const nav = document.querySelector('nav');
  function revealTab() {
    const tab = nav.querySelector('[aria-current]');
    if (tab && nav.scrollWidth > nav.clientWidth)
      nav.scrollLeft = tab.offsetLeft + (tab.offsetWidth - nav.clientWidth) / 2;
  }
  function navigate() {
    const link = [...nav.children].find((a) => a.hash === location.hash && !a.hidden);
    page = link?.hash.slice(1) || (active() ? 'overview' : 'routes');
    for (const a of nav.children) {
      if (a.hash === '#' + page) a.setAttribute('aria-current', 'page');
      else a.removeAttribute('aria-current');
    }
    requestAnimationFrame(revealTab);
    panel = null;
    const list = !!pages[page];
    $('routes').hidden = list || page === 'config';
    $('config').hidden = list || page !== 'config';
    $('fleet').hidden = !list;
    if (!active()) return;
    const global = ['keys', 'nodes', 'events'].includes(page);
    $('peer').hidden = global;
    $('peer').options[0].disabled = !list;
    if (!selected && !list) pick((nodes.find((n) => n.online) || nodes[0])?.id || '');
    $('peer').value = selected;
    if (list) {
      describePage();
      $('createKey').hidden = page !== 'keys';
      $('agentGuide').hidden = page !== 'keys';
      $('panel').replaceChildren();
    }
    last = 0;
  }
  function describePage() {
    const [title, caption] = pages[page];
    $('footer').textContent = '𝐗𝐀𝐁𝐂𝐈𝐎 · Control';
    $('pageTitle').textContent = tr(title);
    $('caption').textContent = page === 'overview' && selected
      ? tr('{0} 的实时流量与运行状态', label(selected)) : tr(caption);
  }
  function localize() {
    requestAnimationFrame(revealTab);
    if (!active() || !$('peer').length) return;
    $('peer').options[0].textContent = tr('全部节点');
    $('routesLink').textContent = tr('路由');
    $('configLink').textContent = tr('配置');
    if (pages[page]) describePage();
    if (panel) $('panel').replaceChildren(...panel.render());
  }
  // Keep just the current page's data so a language change never issues a request.
  async function loadPage(at, items) {
    if (at === 'nodes') return () => [inventory()];
    if (at === 'certificates') return loadCertificates(items);
    const list = await request(at === 'deployments' ? scoped('changes') : at);
    const render = { keys: keyList, events, deployments: history }[at];
    return () => [render(list)];
  }
  async function ready(force) {
    const initial = !user;
    if (initial) {
      user = await request('me');
      if (active()) {
        setNodes(await request('nodes'));
        if (nodes.length === 1) selected = nodes[0].id;
        document.body.classList.add('managed');
        document
          .querySelectorAll('[data-fleet]')
          .forEach((a) => (a.hidden = a.dataset.fleet === 'owner' && !owner()));
        $('configLink').hidden = !owner();
        $('new').hidden = user.role === 'viewer' || user.upstream_policy === 'existing';
        localize();
        document.querySelector('.brand').href = '#overview';
        main.hidden = false;
        $('logout').hidden = false;
        if ($('auth').open) $('auth').close();
        navigate();
      }
    }
    if (!active()) return true;
    if (!pages[page]) {
      if (!selected) {
        location.hash = 'nodes';
        return false;
      }
      return true;
    }
    const at = page,
      filter = selected;
    const live = at === 'overview' || at === 'nodes';
    if (!force && Date.now() - last < (live ? 1900 : 9500)) return false;
    if (!initial && (force || live || at === 'certificates')) {
      const list = await request('nodes');
      if (page !== at || selected !== filter || !user) return false;
      setNodes(list);
    }
    const items = filter ? nodes.filter((n) => n.id === filter) : nodes;
    if (!panel?.update?.(items)) {
      const next = at === 'overview' ? overview(items) : { render: await loadPage(at, items) };
      if (page !== at || selected !== filter || !user) return false;
      panel = next;
      describePage();
      $('panel').replaceChildren(...panel.render());
    }
    connected(true);
    last = Date.now();
    return false;
  }
  async function edit(path, args) {
    if (path === 'reload') return request(scoped('reload'), args);
    if (path === 'rollback') {
      if (!state.deployment) throw new Error('没有可恢复的版本');
      await request('deployments/' + state.deployment + '/rollback', args);
    } else {
      const p = { node: selected, revision: args.revision };
      if (args.edit) {
        const { index, rule, ip_access } = args.edit;
        if (index != null) p.route_id = state.routes[index].id;
        if (rule) p.rule = rule;
        if (ip_access) p.ip_access = ip_access;
        if (!rule && !ip_access) p.delete = true;
      } else if (args.stream) p.stream = args.stream;
      else p.source = args.source;
      if (path === 'validate') {
        const preview = await request('changes', { ...p, dry_run: true });
        if (preview.diff.some((r) => r.stream || r.before?.route_order)) details(preview);
        return preview;
      }
      const d = await request('changes', p);
      if (!canPublish() || d.requires_owner) {
        note(tr('草稿已提交，等待 Owner 审核'));
        location.hash = 'deployments';
        return;
      }
      await request('changes/' + d.id + '/apply', {});
    }
    return request(scoped('state'));
  }
  async function services(editable) {
    const field = $('serviceField'), select = $('serviceSelect');
    field.hidden = true;
    const prompt = new Option(tr('选择服务填入上游地址'), '');
    select.replaceChildren(prompt);
    if (!editable || !user?.permissions?.includes('services.read')) return;
    try {
      const data = await request(scoped('services'));
      if (!prompt.isConnected || data.node !== selected || !$('drawer').open) return;
      for (const [name, service] of Object.entries(data.services)) {
        select.add(new Option(name + ' · ' + service.domains.join(', '), service.targets.join('\n')));
      }
      field.hidden = select.length === 1;
    } catch (err) {
      if (prompt.isConnected && $('drawer').open) $('editError').textContent = problem(err.message);
    }
  }
  function init() {
    window.addEventListener('resize', revealTab);
    $('serviceSelect').onchange = (e) => {
      if (e.target.value) $('editForm').elements.targets.value = e.target.value;
      e.target.selectedIndex = 0;
    };
    const form = $('keyForm').elements;
    form.role.onchange = form.upstream_policy.onchange = restrictions;
    form.targets.oninvalid = () => ($('restrictions').open = true);
    $('diagnostics').ontoggle = () => {
      if (state) diagnostics(state.routes);
    };
    $('peer').onchange = () => {
      const id = $('peer').value;
      if (id === selected || !pick(id)) return;
      if (!pages[page]) {
        $('routes').hidden = true;
        $('config').hidden = true;
        location.hash = 'routes';
      }
      refresh(true);
    };
    $('sync').onclick = () => refresh(true);
    $('createKey').onclick = () => openKey();
    $('closeKey').onclick = $('cancelKey').onclick = () => $('keyBox').close();
    $('revokeKey').onclick = revokeKey;
    $('keyBox').onclose = clearKey;
    $('keyForm').onsubmit = saveKey;
    $('copyAgent').onclick = () => copyKey(true);
    $('copyKey').onclick = () => copyKey(false);
  }
  async function checkGrant(tag) {
    // The same node revision can now contain a different set of visible routes.
    if (!active() || !tag || tag === user.id + '.' + (user.revision ?? 0)) return;
    const previous = user;
    const next = await request('me');
    // A rename or expiry edit does not change the contents of an open form.
    const scope = ['id', 'role', 'nodes', 'domains', 'upstream_policy', 'targets', 'ips'];
    if (previous === user && scope.every((k) => JSON.stringify(previous[k]) === JSON.stringify(next[k]))) {
      user = next;
      return;
    }
    if (previous === user) {
      reset();
      refresh(true);
    }
    throw new Error('授权已变更，正在刷新');
  }
  function reset() {
    main.hidden = $('logout').hidden = true;
    for (const dialog of document.querySelectorAll('dialog[open]:not(#auth)')) dialog.close();
    $('editForm').reset();
    $('keyForm').reset();
    $('policyHint').textContent = '';
    $('confirmText').textContent = $('ipSummary').textContent = '';
    samples = [];
    $('diagnostics').open = false;
    diagnostics([]);
    panel = null;
    user = null;
    tcpView = false;
    $('search').value = $('filter').value = '';
    $('protocols').hidden = $('tcp').hidden = $('tcpMetrics').hidden = true;
    selected = '';
    nodes = [];
    state = null;
    dirty = false;
    $('raw').value = '';
    clearKey();
    streams();
    for (const id of ['panel', 'diff', 'rows', 'peer', 'grants', 'serviceSelect', 'nodeDetail']) $(id).replaceChildren();
    document.querySelectorAll('[data-fleet]').forEach((a) => (a.hidden = true));
    $('peer').hidden = true;
  }
  return {
    init,
    localize,
    diagnostics,
    streams,
    reset,
    checkGrant,
    navigate,
    ready,
    scoped,
    edit,
    services,
    get upstreamPolicy() {
      return user?.upstream_policy;
    },
    get active() {
      return active();
    },
    get owner() {
      return owner();
    },
    get readOnly() {
      return user?.role === 'viewer';
    },
    get editor() {
      return user?.role === 'editor';
    },
    get selected() {
      return selected;
    },
    get page() {
      return page;
    },
  };
})();
