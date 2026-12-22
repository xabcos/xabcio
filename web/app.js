'use strict';
const $ = (id) => document.getElementById(id);
const icons = {
  route: 'M5 6h2c4 0 6 12 10 12h4m-3-3 3 3-3 3M4 18h2c2 0 3-1 4-3m4-6c1-2 2-3 4-3h3m-3-3 3 3-3 3',
  file: 'M14 2H5v20h14V7ZM14 2v6h5M8 12h8m-8 4h6',
  search: 'M17 10.5a6.5 6.5 0 1 1-13 0 6.5 6.5 0 1 1 13 0ZM15.5 15.5 21 21',
  refresh: 'M20 10A8 8 0 0 0 6 6L3 9m0-5v5h5M4 14a8 8 0 0 0 14 4l3-3m0 5v-5h-5',
  arrow: 'M5 12h14m-6-6 6 6-6 6',
  plus: 'M5 12h14M12 5v14',
  close: 'M6 6l12 12M6 18 18 6',
  check: 'M4 12l5 5L20 6',
  undo: 'M9 5 3 11l6 6M3 11h11a6 6 0 0 1 6 6v2',
  moon: 'M21 14A9.5 9.5 0 0 1 10 3a9 9 0 1 0 11 11Z',
  sun: 'M16 12a4 4 0 1 1-8 0 4 4 0 1 1 8 0ZM12 2v2m0 16v2M2 12h2m16 0h2M5 5l1.5 1.5m11 11L19 19M5 19l1.5-1.5m11-11L19 5',
  trash: 'M3 6h18M9 6V3h6v3M5 6l1 15h12l1-15M10 10v7m4-7v7',
  copy: 'M8 8h12v13H8zM4 16V3h12',
  logout: 'M10 4H4v16h6m-1-8h12m-5-5 5 5-5 5',
  edit: 'm15 5 4 4M4 20l1-5L17 3a1.5 1.5 0 0 1 2 0l2 2a1.5 1.5 0 0 1 0 2L9 19ZM13 20h8',
  stack: 'm12 3 10 5-10 5L2 8zm-10 9 10 5 10-5M2 16l10 5 10-5',
  browser: 'M3 5h18v14H3zM3 10h18M6 7.5h.01m3 0h.01',
  shield: 'M12 3 4 6v6c0 4 4 8 8 9 4-1 8-5 8-9V6ZM8 12l3 3 5-6',
};
const svg = (key) => '<svg viewBox="0 0 24 24" aria-hidden="true"><path d="' + icons[key] + '"/></svg>';
document.querySelectorAll('[data-icon]').forEach((i) => (i.innerHTML = svg(i.dataset.icon)));
const icon = (key) => {
  const i = document.createElement('i');
  i.innerHTML = svg(key);
  return i;
};
const node = (tag, cls = '', content) => {
  const e = document.createElement(tag);
  e.className = cls;
  if (content != null) e.textContent = content;
  return e;
};
function badge(title, color) {
  const el = node('span', 'badge ' + color);
  el.append(node('b', 'dot'), title);
  return el;
}
const media = matchMedia('(prefers-color-scheme: dark)');
function theme(value) {
  document.documentElement.dataset.theme = value;
  $('theme').replaceChildren(icon(value === 'dark' ? 'sun' : 'moon'));
}
function savedTheme(value) {
  try {
    if (value) localStorage.setItem('theme', value);
    return localStorage.getItem('theme');
  } catch {
    // Private browsing may disable storage. In-memory sign-in still works.
    return null;
  }
}
theme(savedTheme() || (media.matches ? 'dark' : 'light'));
$('theme').onclick = () => {
  theme(document.documentElement.dataset.theme === 'dark' ? 'light' : 'dark');
  savedTheme(document.documentElement.dataset.theme);
};
let state,
  auth = '',
  index,
  editingRevision,
  timer,
  dirty = false,
  refreshing = false,
  saving = false,
  samples = [];
const fmt = (n) => n.toLocaleString('en-US');
const main = document.querySelector('main');
function note(text) {
  clearTimeout(timer);
  $('toast').textContent = text;
  $('toast').hidden = false;
  timer = setTimeout(() => ($('toast').hidden = true), 3600);
}
async function request(path, body, method, bearer = auth) {
  const headers = { 'X-Xabcio': '1' };
  if (bearer) headers.Authorization = 'Bearer ' + bearer;
  const options = { headers, cache: 'no-store', signal: AbortSignal.timeout(30000) };
  if (body) {
    headers['Content-Type'] = 'application/json';
    options.method = path === 'config' ? 'PUT' : 'POST';
    options.body = JSON.stringify(body);
  }
  if (method) options.method = method;
  const res = await fetch('/api/' + path, options);
  const data = await res.json();
  if (path === 'me' && res.headers.get('x-xabcio-session') === '1') {
    $('rememberRow').hidden = false;
    $('authHint').textContent = '浏览器仅保存登录会话。使用共享设备时，请取消勾选。';
  }
  if (res.status === 401) {
    auth = '';
    main.hidden = true;
    $('logout').hidden = true;
    for (const dialog of document.querySelectorAll('dialog[open]:not(#auth)')) dialog.close();
    fleet.reset();
    if (!$('auth').open) $('auth').showModal();
    else if (path === 'me' && !bearer) throw new Error('请允许此站点使用 Cookie，或取消勾选后重试。');
  }
  if (!res.ok) throw new Error(data.error || '请求失败 ' + res.status);
  return data;
}
const statusNames = { pending: '检测中', up: '可用', mixed: '部分可用', down: '不可达', local: '本地响应' };
function status(route) {
  const nodes = route.targets;
  if (!nodes.length) return 'local';
  if (nodes.some((t) => t.health === 'pending')) return 'pending';
  const good = nodes.filter((t) => t.health === 'up').length;
  return good === nodes.length ? 'up' : good ? 'mixed' : 'down';
}
function drawTable() {
  if (!state) return;
  const pattern = $('search').value.trim().toLowerCase(),
    filter = $('filter').value;
  const rows = [];
  state.routes.forEach((r, i) => {
    const condition = status(r),
      rule = r.rule,
      p = rule.policy || {};
    if (
      (filter && condition !== filter) ||
      (pattern &&
        ![r.name, r.host, r.path, ...r.aliases, ...rule.targets, ...r.targets.map((t) => t.addr)]
          .join(' ')
          .toLowerCase()
          .includes(pattern))
    )
      return;
    const row = node('button', 'row');
    row.dataset.id = i;
    row.onclick = () => openRoute(i);
    const name = node('span', 'name');
    name.append(
      icon(
        p.trusted_only
          ? 'shield'
          : p.file || p.acme
            ? 'file'
            : p.redirect
              ? 'arrow'
              : rule.targets.length > 1
                ? 'stack'
                : r.host.startsWith('admin.') || r.host.startsWith('manage.')
                  ? 'browser'
                  : 'route',
      ),
      node('span', '', r.name),
    );
    const domain = node('span', 'domain', r.host + (r.aliases.length ? ' +' + r.aliases.length : ''));
    domain.title = [r.host, ...r.aliases].join(', ');
    domain.append(node('small', '', p.pattern ? '正则匹配' : (p.exact ? '= ' : '') + r.path));
    const dest = node('span', 'destination');
    if (rule.targets.length) {
      dest.textContent = rule.targets[0];
      if (rule.targets.length > 1)
        dest.append(node('small', '', '另有 ' + (rule.targets.length - 1) + ' 个地址'));
    } else
      dest.append(
        node(
          'span',
          '',
          p.file
            ? '静态文件 · ' + p.file
            : p.acme
              ? 'ACME 验证'
              : p.redirect
                ? '301 重定向'
                : 'HTTP ' + p.status,
        ),
      );
    row.append(
      name,
      domain,
      dest,
      node('span', 'num', fmt(r.requests)),
      badge(statusNames[condition], condition),
      icon('edit'),
    );
    rows.push(row);
  });
  const focused = document.activeElement?.dataset.id;
  $('rows').replaceChildren(...rows);
  if (focused) rows.find((r) => r.dataset.id === focused)?.focus({ preventScroll: true });
  $('count').textContent = rows.length;
  $('empty').hidden = !!rows.length;
  $('empty').textContent = state.routes.length
    ? '没有匹配的路由'
    : $('new').hidden
      ? '当前授权范围内没有路由'
      : '还没有路由，点击「新建路由」连接第一个上游。';
}
function chart(total, reset) {
  const now = performance.now() / 1000;
  if (reset) samples = [];
  const last = samples.at(-1);
  if (last && now - last.t < 0.5) return;
  const rate = last ? Math.max(0, (total - last.total) / (now - last.t)) : 0;
  $('rate').textContent = last ? rate.toFixed(rate >= 100 ? 0 : 1) : '—';
  samples = samples.filter((s) => s.t > now - 60);
  samples.push({ t: now, rate, total });
  const scale = 33 / Math.max(1, ...samples.map((s) => s.rate));
  const points = samples.map((s) => [
    (176 - (now - s.t) * 2.86).toFixed(2),
    (38 - s.rate * scale).toFixed(2),
  ]);
  const d = 'M' + points.map((p) => p.join(' ')).join(' L');
  $('area').setAttribute('d', d + ' V42 H' + points[0][0] + ' Z');
  $('curve').setAttribute('d', d);
  $('point').setAttribute('cy', points.at(-1)[1]);
  $('point').setAttribute('visibility', 'visible');
}
function uptime(t = 0) {
  return (
    (t >= 86400 ? Math.floor(t / 86400) + ' 天 ' : '') +
    (t >= 3600 ? (Math.floor(t / 3600) % 24) + ' 小时 ' : '') +
    (t >= 60 ? (Math.floor(t / 60) % 60) + ' 分钟' : t + ' 秒')
  );
}
function metrics(reset) {
  const total = (field) => state.routes.reduce((a, r) => a + r[field], 0);
  const upstream = new Map(state.routes.flatMap((r) => r.targets.map((t) => [t.addr, t.health])));
  const up = [...upstream.values()].filter((s) => s === 'up').length;
  $('health').replaceChildren(String(up), node('small', '', ' / ' + upstream.size));
  const requests = total('requests');
  $('requests').textContent = fmt(requests);
  $('inflight').textContent = fmt(total('active'));
  $('errors').textContent = fmt(total('failures'));
  fleet.diagnostics(state.routes);
  $('uptime').textContent = '已运行 ' + uptime(state.uptime);
  chart(requests, reset);
  drawTable();
}
function sync(data) {
  const changed = data.revision !== state?.revision;
  state = data;
  dirty = false;
  main.hidden = false;
  $('logout').hidden = !auth && !fleet.active;
  $('listeners').textContent = data.gateway
    ? [data.gateway.listen, data.gateway.https].filter(Boolean).join('  /  ')
    : data.node;
  $('workers').textContent = data.workers + ' 个工作线程';
  $('footer').textContent = '𝐗𝐀𝐁𝐂𝐈𝐎 · v' + state.build + '　·　配置版本 ' + state.version;
  $('raw').value = data.source ?? '';
  if (data.source != null) draft();
  $('rollback').disabled = !state.rollback;
  metrics(changed);
}
function connected(flag) {
  $('liveDot').className = 'dot ' + (flag ? 'up' : 'down');
  $('connection').textContent = flag ? '运行中' : '未连接';
}
async function refresh(force = false) {
  if (refreshing || saving || (!force && (document.hidden || $('auth').open))) return;
  refreshing = true;
  try {
    if (!(await fleet.ready(force))) return;
    const rev = state?.revision,
      peer = fleet.selected;
    const full = !state || (force && !dirty);
    const next = await request(fleet.scoped(full ? 'state' : 'stats'));
    if (saving || rev !== state?.revision || peer !== fleet.selected) return;
    if (next.revision !== rev) {
      if (dirty || $('drawer').open) {
        $('draftState').textContent = '已有新版本，发布前请刷新';
        return;
      }
      const current = full ? next : await request(fleet.scoped('state'));
      if (dirty || saving || $('drawer').open || rev !== state?.revision || peer !== fleet.selected) return;
      sync(current);
      if (fleet.active && !['routes', 'config'].includes(fleet.page)) fleet.navigate();
      else if (fleet.active) $(fleet.page).hidden = false;
    } else {
      state.routes.forEach((r, i) => Object.assign(r, { diagnostics: null }, next.routes[i]));
      state.uptime = next.uptime;
      metrics(false);
    }
    connected(true);
    if ($('auth').open) $('auth').close();
  } catch (e) {
    connected(false);
    if (fleet.active && !state && ['routes', 'config'].includes(fleet.page)) {
      location.hash = 'nodes';
      note(e.message);
    }
    if (force) {
      if ($('auth').open) $('authError').textContent = e.message;
      else note(e.message);
    }
  } finally {
    refreshing = false;
  }
}
function draft() {
  dirty = $('raw').value !== state.source;
  $('discard').disabled = $('publish').disabled = !dirty;
  $('draftState').textContent = dirty ? '尚未发布' : '已同步 · v' + state.version;
  const count = $('raw').value.split('\n').length;
  if ($('numbers').dataset.count != count) {
    $('numbers').textContent = Array.from({ length: count }, (_, i) => i + 1).join('\n');
    $('numbers').dataset.count = count;
  }
  result(dirty ? '保存前会再次校验' : state.routes.length + ' 条路由已载入');
}
function result(text, err = false) {
  $('result').textContent = text;
  $('result').classList.toggle('error', err);
}
function ask(title, text, ok) {
  $('confirmTitle').textContent = title;
  $('confirmText').textContent = text;
  $('confirmOk').textContent = ok;
  const box = $('confirm');
  box.returnValue = '';
  box.showModal();
  return new Promise((resolve) => (box.onclose = () => resolve(box.returnValue === 'ok')));
}
function openRoute(i) {
  if (dirty) {
    location.hash = 'config';
    return note('请先保存或放弃 TOML 草稿');
  }
  if (!state) return;
  index = i;
  editingRevision = state.revision;
  const r = state.routes[i],
    rule = r?.rule || {
      name: '',
      host: '',
      path: '/',
      targets: [],
      cors: [],
      timeout_secs: 3600,
      max_body_mib: 200,
    };
  const local = r && !rule.targets.length;
  $('editTitle').textContent = !r ? '新建路由' : '编辑路由';
  const form = $('editForm');
  for (const el of form.querySelectorAll('[name]')) {
    const value = rule[el.name] ?? '';
    el.value = Array.isArray(value) ? value.join(el.name === 'aliases' ? ' ' : '\n') : value;
  }
  $('targetField').hidden = $('limitField').hidden = !!local;
  form.elements.namedItem('targets').required = !local;
  const policy = rule.policy;
  $('advanced').hidden = !policy;
  if (policy) {
    const labels = [
      policy.pattern,
      policy.exact ? '精确匹配' : '',
      policy.file,
      policy.acme ? 'ACME' : '',
      policy.redirect,
      policy.status ? 'HTTP ' + policy.status : '',
      policy.max_body_kib ? policy.max_body_kib + ' KiB 请求上限' : '',
      policy.public_cache ? '公开缓存' : '',
    ].filter(Boolean);
    $('policyHint').textContent =
      (labels.length ? labels.join(' · ') + '。' : '') + '保存时保留高级策略，可在 TOML 中编辑。';
  }
  const readOnly = fleet.readOnly || (fleet.active && !fleet.owner && local);
  $('remove').hidden = !r || readOnly;
  $('save').hidden = readOnly;
  $('save').textContent = fleet.editor ? '提交草稿' : fleet.upstreamPolicy === 'smart' ? '提交变更' : '保存并生效';
  $('jump').hidden = fleet.active && !fleet.owner;
  for (const item of form.querySelectorAll('[name]')) item.disabled = readOnly;
  for (const field of ['host', 'aliases', 'path', 'targets']) {
    form.elements.namedItem(field).readOnly = fleet.upstreamPolicy === 'existing';
  }
  $('editError').textContent = '';
  $('nodeDetail').replaceChildren(
    ...(r?.targets || []).map((t) => {
      const d = node('div', '');
      d.append(node('b', 'dot ' + t.health), t.addr + ' · ' + statusNames[t.health]);
      return d;
    }),
  );
  $('drawer').showModal();
  fleet.services(!local && !readOnly);
  if (!policy) form.elements.namedItem('name').focus();
}
async function update(path, body = {}, inDrawer = false) {
  if (saving) return;
  saving = true;
  const action = inDrawer ? $('save') : $('publish');
  action.disabled = true;
  try {
    const args = { revision: inDrawer ? editingRevision : state.revision, ...body };
    const res = fleet.active ? await fleet.edit(path, args) : await request(path, args);
    if (!res) {
      if (inDrawer) $('drawer').close();
      return;
    }
    if (path === 'validate') {
      result('校验通过 · ' + res.count + ' 条路由');
      return;
    }
    if (inDrawer) $('drawer').close();
    sync(res);
    note('版本 ' + res.version + ' 已生效');
  } catch (e) {
    if (inDrawer) $('editError').textContent = e.message;
    else result(e.message, true);
  } finally {
    saving = false;
    action.disabled = !inDrawer && !dirty;
  }
}
$('editForm').onsubmit = (e) => {
  e.preventDefault();
  const rule = Object.fromEntries(new FormData(e.target));
  rule.aliases = rule.aliases.trim().split(/\s+/).filter(Boolean);
  for (const k of ['name', 'host', 'path']) rule[k] = rule[k].trim();
  for (const k of ['targets', 'cors'])
    rule[k] = rule[k]
      .split('\n')
      .map((x) => x.trim())
      .filter(Boolean);
  for (const k of ['timeout_secs', 'max_body_mib']) rule[k] = Number(rule[k]);
  update('config', { edit: { index, rule } }, true);
};
$('remove').onclick = async () => {
  if (
    await ask(
      '删除路由',
      '确定删除「' + state.routes[index].name + '」？新请求将立即停止匹配这条规则。',
      '删除',
    )
  )
    update('config', { edit: { index } }, true);
};
$('jump').onclick = () => {
  $('drawer').close();
  location.hash = 'config';
  requestAnimationFrame(() => {
    const raw = $('raw'),
      offset = [...raw.value.matchAll(/^\s*\[\[routes\]\]/gm)][index]?.index || 0;
    raw.focus();
    raw.setSelectionRange(offset, offset);
    raw.scrollTop = Math.max(
      0,
      (raw.value.slice(0, offset).split('\n').length - 2) * parseFloat(getComputedStyle(raw).lineHeight),
    );
  });
};
$('cancel').onclick = $('close').onclick = () => $('drawer').close();
$('new').onclick = () => openRoute(null);
$('search').oninput = $('filter').onchange = drawTable;
$('refresh').onclick = () => refresh(true);
$('raw').onscroll = () => ($('numbers').scrollTop = $('raw').scrollTop);
$('raw').oninput = draft;
$('raw').onkeydown = (e) => {
  if (e.key === 'Tab') {
    e.preventDefault();
    e.target.setRangeText('  ', e.target.selectionStart, e.target.selectionEnd, 'end');
    draft();
  }
};
$('discard').onclick = async () => {
  if (await ask('放弃草稿', '恢复当前运行版本，未保存的编辑将丢失。', '放弃')) {
    sync(state);
    refresh(true);
  }
};
$('copy').onclick = async () => {
  try {
    await navigator.clipboard.writeText($('raw').value);
    note('已复制配置');
  } catch {
    $('raw').select();
    note('已选中配置，请使用系统复制快捷键');
  }
};
$('validate').onclick = () => update('validate', { source: $('raw').value });
$('publish').onclick = () => update('config', { source: $('raw').value });
$('reload').onclick = async () => {
  if (await ask('从磁盘重载', '重新读取 TOML、证书和 DNS。校验通过后生效，未保存草稿将被替换。', '重载'))
    update('reload');
};
$('rollback').onclick = async () => {
  if (await ask('回退配置', '将上一份配置写回磁盘并立即生效，未保存的草稿会被替换。', '回退'))
    update('rollback');
};
$('auth').oncancel = (e) => e.preventDefault();
$('access').onsubmit = async (e) => {
  e.preventDefault();
  const submit = e.submitter || $('access').querySelector('button');
  if (submit.disabled) return;
  submit.disabled = true;
  const token = $('token').value.trim();
  $('token').value = '';
  $('authError').textContent = '';
  const remember = !$('rememberRow').hidden && $('remember').checked;
  try {
    if (remember) await request('session', null, 'POST', token);
    else auth = token;
    await refresh(true);
  } catch (e) {
    $('authError').textContent = e.message;
  } finally {
    submit.disabled = false;
  }
};
$('logout').onclick = async () => {
  if (dirty && !(await ask('退出管理', '未保存的编辑将丢失。', '退出'))) return;
  try {
    if (fleet.active && !auth) await request('session', null, 'DELETE');
    dirty = false;
    auth = '';
    location.reload();
  } catch (e) {
    note('退出失败，请重试。' + e.message);
  }
};
function navigate() {
  fleet.navigate();
  window.scrollTo(0, 0);
  if (fleet.active) refresh(true);
}
window.addEventListener('hashchange', navigate);
window.addEventListener('beforeunload', (e) => {
  if (dirty) {
    e.preventDefault();
    e.returnValue = true;
  }
});
document.addEventListener('keydown', (e) => {
  if (document.querySelector('dialog[open]')) return;
  if (e.key === '/' && !$('routes').hidden && e.target.tagName !== 'INPUT') {
    e.preventDefault();
    $('search').focus();
  }
  if ((e.ctrlKey || e.metaKey) && e.key === 's' && !$('config').hidden) {
    e.preventDefault();
    $('publish').click();
  }
});
fleet.init();
navigate();
refresh();
setInterval(refresh, 2000);
