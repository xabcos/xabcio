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
  chevron: 'm9 6 6 6-6 6',
  branch: 'M5 4v8a3 3 0 0 0 3 3h11m-4-4 4 4-4 4',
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
theme(preference('theme') || (media.matches ? 'dark' : 'light'));
$('theme').onclick = () => {
  theme(document.documentElement.dataset.theme === 'dark' ? 'light' : 'dark');
  preference('theme', document.documentElement.dataset.theme);
};
let state,
  auth = '',
  sessions = false,
  authError = '',
  index,
  editingRevision,
  timer,
  tcpView = false,
  dirty = false,
  refreshing = false,
  refreshPending = false,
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
function describeLogin(message = authError) {
  authError = message;
  $('authError').textContent = problem(authError);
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
  if (path === 'me') {
    sessions = res.headers.get('x-xabcio-session') === '1';
    $('authHint').hidden = sessions;
  }
  if (res.status === 401) {
    auth = '';
    fleet.reset();
    if (!$('auth').open) {
      describeLogin('');
      $('auth').showModal();
    } else if (path === 'me' && sessions) throw new Error('请允许此站点使用 Cookie 后重试。');
  }
  if (path !== 'me' && !options.method) await fleet.checkGrant(res.headers.get('x-xabcio-grant'));
  if (!res.ok) throw Object.assign(new Error(data.error || '请求失败 ' + res.status), { expanded: data.expanded });
  return data;
}
const statusNames = { pending: '检测中', up: '可用', mixed: '部分可用', down: '不可达', local: '本地响应' };
function targetStatus(route) {
  const nodes = route.targets;
  if (!nodes.length) return 'local';
  if (nodes.some((t) => t.health === 'pending')) return 'pending';
  const good = nodes.filter((t) => t.health === 'up').length;
  return good === nodes.length ? 'up' : good ? 'mixed' : 'down';
}
// Match Snapshot::build. Sort a view only, never the array used for edits and stats.
function priority(a, b) {
  const left = a.route.rule.policy, right = b.route.rule.policy;
  return Number(!!right?.exact) - Number(!!left?.exact)
    || b.route.path.length - a.route.path.length
    || Number(right?.pattern != null) - Number(left?.pattern != null)
    || a.index - b.index;
}
function destination(rule) {
  const p = rule.policy || {};
  const dest = node('span', 'destination');
  if (rule.targets.length) {
    dest.textContent = rule.targets[0];
    const details = [];
    if (rule.targets.length > 1) details.push(tr('另有 {0} 个地址', rule.targets.length - 1));
    if (p.balance === 'least_active') details.push(tr('最少在途请求'));
    if (details.length) dest.append(node('small', '', details.join(' · ')));
  } else {
    const label = p.file ? tr('静态文件') + ' · ' + p.file : p.acme ? tr('ACME 验证') : p.redirect ? tr('301 重定向')
      : p.status ? 'HTTP ' + p.status : tr('本地响应');
    dest.append(node('span', '', label));
  }
  return dest;
}
function siteDestination(rules) {
  const targets = new Set(rules.flatMap(({ route }) => route.rule.targets));
  const local = rules.some(({ route }) => !route.rule.targets.length);
  const dest = node('span', 'destination');
  if (targets.size === 1) dest.textContent = targets.values().next().value;
  if (targets.size > 1) dest.append(node('span', '', tr('{0} 个上游地址', targets.size)));
  if (local) dest.append(node(targets.size ? 'small' : 'span', '', tr('本地响应')));
  return dest;
}
function rowTitle(symbol, title, aliases, subtitle) {
  const name = node('span', 'name'), text = node('span', '', title);
  if (subtitle) text.append(node('small', '', subtitle));
  if (aliases.length) {
    const summary = symbol === 'chevron' ? tr('{0} 个别名', aliases.length)
      : tr('别名') + ' · ' + aliases[0] + (aliases.length > 1 ? ' +' + (aliases.length - 1) : '');
    const alias = node('small', '', summary);
    alias.title = aliases.join(', ');
    text.append(alias);
  }
  name.append(icon(symbol), text);
  return name;
}
function makeRow(name, match, dest, action) {
  const button = node('button', 'row');
  button.type = 'button';
  button.onclick = action;
  const num = node('span', 'num'), count = node('span'), failures = node('small');
  num.append(count, failures);
  const health = badge('', 'local'), label = node('span');
  health.append(label);
  button.append(name, match, dest, num, health);
  let lastRequests, lastErrors, lastHealth;
  return {
    button,
    update(requests, errors, condition) {
      if (requests !== lastRequests) count.textContent = fmt(requests);
      if (errors !== lastErrors) failures.textContent = errors ? '5xx · ' + fmt(errors) : '';
      if (condition !== lastHealth) {
        health.className = 'badge ' + condition;
        label.textContent = tr(statusNames[condition]);
      }
      lastRequests = requests;
      lastErrors = errors;
      lastHealth = condition;
    },
  };
}
function ruleRow({ route: r, index }, single) {
  const p = r.rule.policy || {};
  const match = node('span', 'domain', r.path);
  match.append(node('small', '', p.exact ? tr('精确') : p.pattern != null ? tr('正则') + ' · ' + p.pattern : tr('前缀')));
  const restricted = p.trusted_only || p.allow_clients?.length || p.deny?.length;
  const symbol = restricted ? 'shield' : single ? 'browser' : 'branch';
  const subtitle = single && r.name !== r.host && r.name !== r.host + r.path ? r.name : '';
  const name = rowTitle(symbol, single ? r.host : r.name, r.aliases, subtitle);
  return makeRow(name, match, destination(r.rule), () => openRoute(index));
}
function makeSite(host, rules, { expanded = false, folded = false } = {}) {
  const box = node('div', 'site');
  const line = node('div', 'siteLine');
  box.append(line);
  const site = { box, rules };
  if (rules.length === 1) {
    rules[0].row = ruleRow(rules[0], true);
    line.append(rules[0].row.button);
  } else {
    const aliases = [...new Set(rules.flatMap(({ route }) => route.aliases.map((a) => a.toLowerCase())))];
    site.expanded = expanded;
    site.folded = folded;
    site.match = node('span', 'domain ruleCount');
    site.children = node('div', 'siteRules');
    const name = rowTitle('chevron', host, aliases);
    site.row = makeRow(name, site.match, siteDestination(rules), () => {
      if (site.filtering) site.folded = !site.folded;
      else site.expanded = !site.expanded;
      drawTable();
    });
    site.children.id = 'rules-' + rules[0].index;
    site.row.button.setAttribute('aria-controls', site.children.id);
    site.match.title = tr('筛选时显示匹配数与规则总数，请求数和状态汇总整个站点');
    line.append(site.row.button);
    box.append(site.children);
  }
  if (!$('new').hidden) {
    const add = node('button', 'icon plain addRule');
    add.type = 'button';
    add.title = tr('为 {0} 新增规则', host);
    add.setAttribute('aria-label', add.title);
    add.append(icon('plus'));
    add.onclick = () => openRoute(null, host);
    line.append(add);
  }
  return site;
}
function groupSites(routes, previous) {
  const groups = new Map();
  routes.forEach((route, index) => {
    const host = route.host.toLowerCase();
    if (!groups.has(host)) groups.set(host, []);
    const search = [host, route.name, route.path, route.rule.policy?.pattern, ...route.aliases,
      ...route.rule.targets, ...route.targets.map((t) => t.addr)].join(' ').toLowerCase();
    groups.get(host).push({ route, index, search });
  });
  const sites = new Map();
  for (const [host, rules] of groups) {
    sites.set(host, makeSite(host, rules.sort(priority), previous?.get(host)));
  }
  $('rows').replaceChildren(...Array.from(sites.values(), (site) => site.box));
  return sites;
}
function siteHealth(conditions) {
  // A local response says nothing about upstream reachability.
  if (conditions.size > 1) conditions.delete('local');
  if (conditions.size === 1) return conditions.values().next().value;
  if (conditions.has('down') || conditions.has('mixed')) return 'mixed';
  return conditions.has('pending') ? 'pending' : 'up';
}
function drawSite(site, query, filter, reset) {
  const { rules, children } = site;
  let requests = 0, failures = 0;
  const conditions = new Set();
  for (const entry of rules) {
    entry.health = targetStatus(entry.route);
    conditions.add(entry.health);
    requests += entry.route.requests;
    failures += entry.route.failures;
  }
  const health = siteHealth(conditions);
  // A mixed site can have individually healthy and unhealthy rules.
  const partial = filter === 'mixed' && health === 'mixed';
  let hits = 0;
  for (const entry of rules) {
    const affected = partial && entry.health === 'down';
    entry.hit = (!filter || filter === entry.health || affected) && entry.search.includes(query);
    if (entry.hit) hits++;
  }
  if (reset) site.folded = false;
  site.box.hidden = !hits;
  if (!hits) return 0;
  if (children) {
    // Keep manual expansion independent of the temporary search view.
    site.filtering = !!(query || filter);
    const open = site.filtering ? !site.folded : site.expanded;
    children.hidden = !open;
    site.row.button.setAttribute('aria-expanded', open);
    site.match.textContent = (hits === rules.length ? '' : hits + ' / ') + tr('{0} 条规则', rules.length);
    site.row.update(requests, failures, health);
    if (!open) return hits;
  }
  for (const entry of rules) {
    if (!entry.row) {
      entry.row = ruleRow(entry, false);
      children.append(entry.row.button);
    }
    entry.row.button.hidden = !entry.hit;
    if (entry.hit) entry.row.update(entry.route.requests, entry.route.failures, entry.health);
  }
  return hits;
}
function drawTable(event) {
  if (!state) return;
  const query = $('search').value.trim().toLowerCase(), filter = $('filter').value;
  if (tcpView) return state.updateStreams?.(query, filter);
  let visible = 0, matches = 0;
  for (const site of state.sites.values()) {
    const hits = drawSite(site, query, filter, !!event);
    if (hits) visible++;
    matches += hits;
  }
  $('count').textContent = tr('{0} 个站点', visible) + ' · ' + tr('{0} 条规则', matches);
  $('empty').hidden = !!visible;
  $('empty').textContent = state.routes.length
    ? tr('没有匹配的路由')
    : $('new').hidden
      ? tr('当前授权范围内没有路由')
      : tr('还没有路由，点击「新建路由」连接第一个上游。');
}
function sample(total, reset) {
  const now = performance.now() / 1000;
  if (reset) samples = [];
  const last = samples.at(-1);
  if (last && now - last.t < 0.5) return;
  const rate = last ? Math.max(0, (total - last.total) / (now - last.t)) : null;
  samples = samples.filter((s) => s.t > now - 60);
  samples.push({ t: now, rate, total });
}
function chart() {
  const { t: now, rate } = samples.at(-1);
  $('rate').textContent = rate == null ? '—' : rate.toFixed(rate >= 100 ? 0 : 1);
  const scale = 33 / Math.max(1, ...samples.map((s) => s.rate ?? 0));
  const points = samples.map((s) => [
    (176 - (now - s.t) * 2.86).toFixed(2),
    (38 - (s.rate ?? 0) * scale).toFixed(2),
  ]);
  const d = 'M' + points.map((p) => p.join(' ')).join(' L');
  $('area').setAttribute('d', d + ' V42 H' + points[0][0] + ' Z');
  $('curve').setAttribute('d', d);
  $('point').setAttribute('cy', points.at(-1)[1]);
  $('point').setAttribute('visibility', 'visible');
}
function uptime(t = 0) {
  const [day, hour, minute, second] = i18n.isEnglish() ? ['d ', 'h ', 'm', 's'] : [' 天 ', ' 小时 ', ' 分钟', ' 秒'];
  return (
    (t >= 86400 ? Math.floor(t / 86400) + day : '') +
    (t >= 3600 ? (Math.floor(t / 3600) % 24) + hour : '') +
    (t >= 60 ? (Math.floor(t / 60) % 60) + minute : t + second)
  );
}
function selectProtocol(tcp) {
  if (!state || !fleet.owner || tcpView === tcp) return;
  tcpView = tcp;
  $('search').value = $('filter').value = '';
  state.rebuildSites = true;
  metrics();
}
$('httpTab').onclick = () => selectProtocol(false);
$('tcpTab').onclick = () => selectProtocol(true);

function describeProtocol() {
  $('protocols').hidden = !fleet.owner;
  $('httpTab').setAttribute('aria-pressed', !tcpView);
  $('tcpTab').setAttribute('aria-pressed', tcpView);
  $('httpTotal').textContent = fmt(state.routes.length);
  $('tcpTotal').textContent = fmt(state.streams.length);
  $('httpTable').hidden = $('httpMetrics').hidden = tcpView;
  $('tcp').hidden = $('tcpMetrics').hidden = !tcpView;
  $('listTitle').textContent = tcpView ? tr('TCP 转发') : tr('站点路由');
  $('newLabel').textContent = tcpView ? tr('新建转发') : tr('新建路由');
  $('search').placeholder = tcpView ? tr('搜索名称、端口或 SNI') : tr('搜索站点或规则');
  $('search').setAttribute('aria-label', tcpView ? tr('搜索名称、端口或 SNI') : tr('搜索域名、别名、路径、规则名称或上游地址'));
  $('filter').querySelector('[value=local]').hidden = tcpView;
  $('listeners').textContent = tcpView
    ? tr('{0} 个监听地址', new Set(state.streams.map((r) => r.listen)).size)
    : state.gateway ? [state.gateway.listen, state.gateway.https].filter(Boolean).join('  /  ') : state.node;
  $('workers').textContent = tr('{0} 个工作线程', state.workers);
}
function metrics(reset) {
  const requests = state.routes.reduce((sum, r) => sum + r.requests, 0);
  if (reset !== undefined) sample(requests, reset);
  if ($('routes').hidden) return;
  if (state.rebuildSites) {
    describeProtocol();
    if (tcpView) {
      state.updateStreams = fleet.streams(state.streams);
      $('diagnostics').hidden = true;
    } else {
      state.sites = groupSites(state.routes, state.sites);
    }
    state.rebuildSites = false;
  }
  const rules = tcpView ? state.streams : state.routes;
  const total = (field) => fmt(rules.reduce((a, r) => a + r[field], 0));
  const upstream = new Map(rules.flatMap((r) => r.targets.map((t) => [t.addr, t.health])));
  const up = [...upstream.values()].filter((s) => s === 'up').length;
  $(tcpView ? 'tcpHealth' : 'health').replaceChildren(String(up), node('small', '', ' / ' + upstream.size));
  if (tcpView) {
    $('tcpConnections').textContent = total('connections');
    $('tcpActive').textContent = total('active');
    $('tcpFailures').textContent = total('failures');
  } else {
    $('requests').textContent = fmt(requests);
    $('inflight').textContent = total('active');
    $('errors').textContent = total('failures');
    fleet.diagnostics(state.routes);
    chart();
  }
  $('uptime').textContent = tr('已运行 {0}', uptime(state.uptime));
  drawTable();
}
function sync(data) {
  const changed = data.revision !== state?.revision;
  state = { ...data, streams: data.streams || [], sites: state?.sites, rebuildSites: true };
  state.names = new Set(data.routes.map((r) => r.name.trim()));
  dirty = false;
  main.hidden = false;
  $('logout').hidden = !auth && !fleet.active;
  describeNode();
  $('raw').value = data.source ?? '';
  if (data.source != null) draft();
  $('rollback').disabled = !state.rollback;
  metrics(changed);
}
function describeNode() {
  $('footer').textContent = '𝐗𝐀𝐁𝐂𝐈𝐎 · v' + state.build + ' · ' + tr('配置版本') + ' ' + state.version;
}
function connected(flag) {
  $('liveDot').className = 'dot ' + (flag ? 'up' : 'down');
  $('connection').textContent = flag ? tr('运行中') : tr('未连接');
}
async function refresh(force = false) {
  if (refreshing) {
    refreshPending ||= force;
    return;
  }
  if (saving || (!force && (document.hidden || $('auth').open))) return;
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
        state.stale = true;
        describeDraft();
        return;
      }
      const current = full ? next : await request(fleet.scoped('state'));
      if (dirty || saving || $('drawer').open || rev !== state?.revision || peer !== fleet.selected) return;
      if (fleet.active && ['routes', 'config'].includes(fleet.page)) $(fleet.page).hidden = false;
      sync(current);
      if (fleet.active && !['routes', 'config'].includes(fleet.page)) fleet.navigate();
    } else {
      state.routes.forEach((r, i) => Object.assign(r, { diagnostics: null }, next.routes[i]));
      state.streams?.forEach((r, i) => Object.assign(r, next.streams?.[i]));
      state.uptime = next.uptime;
      metrics(false);
    }
    connected(true);
    if ($('auth').open) $('auth').close();
  } catch (e) {
    connected(false);
    if (fleet.active && !state && ['routes', 'config'].includes(fleet.page)) {
      location.hash = 'nodes';
      note(problem(e.message));
    }
    if (force) {
      if ($('auth').open) describeLogin(e.message);
      else note(problem(e.message));
    }
  } finally {
    refreshing = false;
    if (refreshPending) {
      refreshPending = false;
      refresh(true);
    }
  }
}
function draft() {
  dirty = $('raw').value !== state.source;
  $('discard').disabled = $('publish').disabled = !dirty;
  state.validation = null;
  const count = $('raw').value.split('\n').length;
  if ($('numbers').dataset.count != count) {
    $('numbers').textContent = Array.from({ length: count }, (_, i) => i + 1).join('\n');
    $('numbers').dataset.count = count;
  }
  describeDraft();
}
function describeDraft() {
  $('draftState').textContent = state.stale ? tr('已有新版本，发布前请刷新')
    : dirty ? tr('尚未发布') : tr('已同步') + ' · v' + state.version;
  const check = state.validation;
  $('result').classList.toggle('error', !!check?.error);
  $('result').textContent = check?.error ? problem(check.error)
    : check ? tr('校验通过 · {0} 条路由', check.count)
    : dirty ? tr('保存前会再次校验') : tr('{0} 条路由已载入', state.routes.length);
  const streams = check ? check.streams : !dirty && state.streams?.length;
  if (streams) $('result').textContent += ' · ' + tr('{0} 条 TCP 规则', streams);
}
function ask(title, text, ok, ...args) {
  $('confirmTitle').textContent = tr(title);
  $('confirmText').textContent = tr(text, ...args);
  $('confirmOk').textContent = tr(ok);
  const box = $('confirm');
  box.returnValue = '';
  box.showModal();
  return new Promise((resolve) => (box.onclose = () => resolve(box.returnValue === 'ok')));
}
const editor = $('editForm');
const fields = editor.elements;
const lines = (s) => s.split('\n').map((x) => x.trim()).filter(Boolean);
const fieldText = (key, v) => Array.isArray(v) ? v.join(key === 'aliases' ? ' ' : '\n') : String(v ?? '');
function ipSummary() {
  const allow = lines(fields.allow_clients.value).length, deny = lines(fields.deny.value).length;
  return allow || deny ? tr('允许 {0} · 拒绝 {1}', allow, deny) : tr('无 IP 限制');
}
function showIpSummary() {
  $('ipSummary').textContent = ipSummary();
  $('editError').textContent = '';
}
fields.allow_clients.oninput = fields.deny.oninput = showIpSummary;
function siteRules() {
  const host = fields.host.value.trim().toLowerCase();
  return state.routes.filter((r, i) => i !== index && !r.rule.policy?.acme && r.host.toLowerCase() === host);
}
function syncOption() {
  $('syncSite').checked = false;
  $('syncSiteField').hidden = tcpView || $('ipAccess').hidden || !!state.routes[index]?.rule.policy?.acme || !siteRules().length;
}
function showSni() {
  const hidden = !tcpView || fields.mode.value !== 'sni';
  $('sniField').hidden = fields.sni.disabled = hidden;
}
fields.mode.onchange = showSni;
$('tcpAdvanced').addEventListener('invalid', () => { $('tcpAdvanced').open = true; }, true);

function openRoute(i, host = '') {
  if (dirty) {
    location.hash = 'config';
    return note(tr('请先保存或放弃 TOML 草稿'));
  }
  if (!state || (tcpView && !fleet.owner)) return;
  index = i;
  editingRevision = state.revision;
  const r = (tcpView ? state.streams : state.routes)[i];
  const rule = r?.rule || (tcpView
    ? { listen: '127.0.0.1:', targets: [], connect_secs: 10, timeout_secs: 3600, max_connections: 0 }
    : { host, path: host ? '' : '/', targets: [], timeout_secs: 3600, max_body_mib: 200 });
  const local = !tcpView && r && !rule.targets.length;
  const readOnly = fleet.readOnly || (fleet.active && !fleet.owner && local);
  $('editTitle').textContent = tcpView ? (r ? tr('编辑转发') : tr('新建转发'))
    : r ? tr('编辑规则') : host ? tr('新增规则') : tr('新建路由');
  for (const group of editor.querySelectorAll('[data-http], [data-tcp]')) {
    group.hidden = group.hasAttribute('data-http') === tcpView;
  }
  for (const el of editor.querySelectorAll('[name]')) {
    el.disabled = readOnly || !!el.closest('[data-http][hidden], [data-tcp][hidden]');
    el.value = fieldText(el.name, rule[el.name]);
  }
  fields.namedItem('name').required = tcpView;
  fields.mode.value = rule.sni ? 'sni' : 'tcp';
  fields.idle.value = rule.timeout_secs;
  fields.balance.value = rule.balance || 'round_robin';
  $('tcpAdvanced').open = false;
  showSni();
  $('targetField').hidden = !!local;
  $('limitField').hidden = tcpView || !!local;
  fields.targets.required = !local;
  const policy = rule.policy;
  $('ipAccess').hidden = readOnly || !fleet.owner;
  $('ipAccess').open = false;
  for (const key of ['allow_clients', 'deny']) {
    fields[key].disabled = $('ipAccess').hidden;
    fields[key].value = fieldText(key, (tcpView ? rule : policy)?.[key]);
  }
  showIpSummary();
  syncOption();
  $('pathLabel').textContent = policy?.exact ? tr('精确路径') : tr('路径前缀');
  $('advanced').hidden = tcpView ? !r : !policy;
  $('policyHint').hidden = !policy;
  if (policy) {
    const labels = [
      policy.pattern,
      policy.exact ? tr('精确匹配') : '',
      policy.file,
      policy.acme ? 'ACME' : '',
      policy.redirect,
      policy.status ? 'HTTP ' + policy.status : '',
      policy.max_body_kib ? tr('{0} KiB 请求上限', policy.max_body_kib) : '',
      policy.public_cache ? tr('公开缓存') : '',
      policy.trusted_only ? tr('仅限受信代理') : '',
    ].filter(Boolean);
    $('policyHint').textContent =
      (labels.length ? labels.join(' · ') + (i18n.isEnglish() ? '. ' : '。') : '') + tr('保存时保留高级策略，可在 TOML 中编辑。');
  }
  $('remove').hidden = !r || readOnly;
  $('save').hidden = readOnly;
  $('save').textContent = fleet.editor ? tr('提交草稿') : fleet.upstreamPolicy === 'smart' ? tr('提交变更') : tr('保存并生效');
  $('jump').hidden = fleet.active && !fleet.owner;
  for (const field of ['host', 'aliases', 'path', 'targets']) {
    fields.namedItem(field).readOnly = fleet.upstreamPolicy === 'existing';
  }
  $('editError').textContent = '';
  $('nodeDetail').replaceChildren(
    ...(r?.targets || []).map((t) => {
      const d = node('div', '');
      d.append(node('b', 'dot ' + t.health), t.addr + ' · ' + tr(statusNames[t.health]));
      return d;
    }),
  );
  $('drawer').showModal();
  fleet.services(!tcpView && !local && !readOnly);
  if (tcpView) fields.namedItem('name').placeholder = tr('例如，内部服务');
  else nameHint();
  if (!readOnly) fields.namedItem(tcpView || r ? 'name' : host ? 'path' : 'host').focus();
  editor.querySelector('.fields').scrollTop = 0;
}
function automaticName(host, path) {
  const base = host.toLowerCase() + (path === '/' ? '' : path);
  // Valid hosts and paths are ASCII. Keep generated names within the 128-byte limit.
  const current = state.routes[index]?.name.trim();
  let candidate = base.slice(0, 128);
  for (let n = 2; candidate !== current && state.names.has(candidate); n++) {
    const suffix = ' #' + n;
    candidate = base.slice(0, 128 - suffix.length) + suffix;
  }
  return candidate;
}
function nameHint() {
  const form = $('editForm').elements;
  const host = form.host.value.trim(), path = form.path.value.trim();
  form.namedItem('name').placeholder = host && path ? tr('自动 · {0}', automaticName(host, path)) : tr('留空自动生成');
}
fields.host.oninput = () => { nameHint(); syncOption(); };
fields.path.oninput = nameHint;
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
      state.validation = { count: res.count, streams: res.stream_count };
      describeDraft();
      return;
    }
    if (inDrawer) $('drawer').close();
    sync(res);
    note(tr('版本 {0} 已生效', res.version));
  } catch (e) {
    if (inDrawer) {
      $('editError').textContent = problem(e.message);
      $('editError').scrollIntoView({ block: 'nearest' });
    } else if (state) {
      state.validation = { error: e.message };
      describeDraft();
    }
  } finally {
    saving = false;
    action.disabled = !inDrawer && !dirty;
  }
}
editor.onsubmit = async (e) => {
  e.preventDefault();
  $('editError').textContent = '';
  const { allow_clients = '', deny = '', ...rule } = Object.fromEntries(new FormData(e.target));
  const access = { allow_clients: lines(allow_clients), deny: lines(deny) };
  const current = !tcpView && state.routes[index]?.rule;
  const unchanged = current && Object.entries(rule).every(([k, v]) => v === fieldText(k, current[k]));
  rule.targets = lines(rule.targets);
  if (tcpView) {
    const previous = state.streams[index]?.name;
    const listen = rule.listen.trim();
    const bind = /^(\d{1,3}(?:\.\d{1,3}){3}|\[[\da-f:.]+(?:%\d+)?\]):(\d{1,5})$/i.exec(listen);
    if (!bind || Number(bind[2]) < 1 || Number(bind[2]) > 65535) {
      $('editError').textContent = tr('请填写本机 IP 和端口，例如 127.0.0.1:9000 或 [::1]:9000。');
      return fields.listen.focus();
    }
    if (!access.allow_clients.length && /^(0\.0\.0\.0|\[[0:.]+(?:%\d+)?\])$/.test(bind[1]) &&
        !(await ask('确认监听范围', '「{0}」将监听所有网络接口，允许列表为空。', '确认发布', listen))) return;
    const stream = { name: previous, rule: {
      name: rule.name.trim(), listen, targets: rule.targets, balance: rule.balance,
      sni: rule.sni?.trim(), ...access, connect_secs: Number(rule.connect_secs),
      timeout_secs: Number(rule.idle), max_connections: Number(rule.max_connections),
    } };
    return update('config', { stream }, true);
  }
  rule.aliases = rule.aliases.trim().split(/\s+/).filter(Boolean);
  for (const k of ['name', 'host', 'path']) rule[k] = rule[k].trim();
  if (!rule.name) rule.name = automaticName(rule.host, rule.path);
  rule.cors = lines(rule.cors);
  for (const k of ['timeout_secs', 'max_body_mib']) rule[k] = Number(rule[k]);
  const edit = { index, rule };
  const sync = $('syncSite').checked;
  const changed = Object.keys(access).some((k) => fieldText(k, access[k]) !== fieldText(k, current?.policy?.[k]));
  if (fleet.owner && (sync || changed)) {
    if (current?.policy?.acme && (access.allow_clients.length || access.deny.length) &&
        !(await ask('ACME 验证', '限制验证路径的来源可能导致证书续期失败。仍要发布吗？', '确认发布'))) return;
    if (sync) {
      const paths = [rule, ...siteRules()].map((r) =>
        [r.path, r.name, ...r.aliases].join(' · '));
      if (!(await ask('同步 IP 访问控制', '将覆盖 {0} 下 {1} 条规则的允许和拒绝列表，包含别名，跳过 ACME 验证。\n{2}\n\n{3}',
        '确认发布', rule.host, paths.length, ipSummary(), paths.join('\n')))) return;
    }
    edit.ip_access = { ...access, sync_site: sync };
    if (unchanged) delete edit.rule;
  }
  update('config', { edit }, true);
};
$('remove').onclick = async () => {
  if (tcpView) {
    const name = state.streams[index].name;
    if (await ask('删除转发', '确定删除「{0}」？已建立的连接将继续转发。', '删除', name))
      update('config', { stream: { name, delete: true } }, true);
    return;
  }
  if (
    await ask(
      '删除路由',
      '确定删除「{0}」？新请求将立即停止匹配这条规则。',
      '删除',
      state.routes[index].name,
    )
  )
    update('config', { edit: { index } }, true);
};
$('jump').onclick = () => {
  $('drawer').close();
  jumpTo(tcpView ? 'streams' : 'routes', index);
};
function jumpTo(section, at) {
  location.hash = 'config';
  if (dirty) return note(tr('请先保存或放弃 TOML 草稿'));
  requestAnimationFrame(() => {
    const raw = $('raw'),
      offset = [...raw.value.matchAll(/^[ \t]*\[\[\s*(routes|streams)\s*\]\]/gm)]
        .filter((m) => m[1] === section)[at]?.index || 0;
    raw.focus();
    raw.setSelectionRange(offset, offset);
    raw.scrollTop = Math.max(
      0,
      (raw.value.slice(0, offset).split('\n').length - 2) * parseFloat(getComputedStyle(raw).lineHeight),
    );
  });
}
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
    note(tr('已复制配置'));
  } catch {
    $('raw').select();
    note(tr('已选中配置，请使用系统复制快捷键'));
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
  describeLogin('');
  try {
    if (sessions) await request('session', null, 'POST', token);
    else auth = token;
    await refresh(true);
  } catch (e) {
    describeLogin(e.message);
  } finally {
    submit.disabled = false;
  }
};
$('logout').onclick = async () => {
  if (dirty && !(await ask('退出管理', '未保存的编辑将丢失。', '退出'))) return;
  try {
    if (fleet.active) await request('session', null, 'DELETE');
    dirty = false;
    auth = '';
    location.reload();
  } catch (e) {
    note(tr('退出失败，请重试。{0}', problem(e.message)));
  }
};
function navigate() {
  fleet.navigate();
  if (state && $('fleet').hidden) describeNode();
  if (state && !$('routes').hidden) metrics();
  window.scrollTo(0, 0);
  if (fleet.active) refresh(true);
}
// The tab strip scrolls natively. Only horizontal touch gestures in the page switch tabs.
function swipeNavigation() {
  const mobile = matchMedia('(max-width: 1100px)');
  let start, suppressUntil = 0;
  document.addEventListener('pointerdown', (e) => {
    start = null;
    suppressUntil = 0;
    if (!mobile.matches || e.pointerType !== 'touch' || !e.isPrimary || !main.contains(e.target)) return;
    if (e.clientX < 24 || e.clientX > innerWidth - 24 || !getSelection().isCollapsed) return;
    if (e.target.closest('a, button:not(.row), label, input, textarea, select, summary, [contenteditable], pre, .editor')) return;
    for (let el = e.target; el !== main; el = el.parentElement) {
      if (el.scrollWidth > el.clientWidth + 1 && /auto|scroll/.test(getComputedStyle(el).overflowX)) return;
    }
    start = { id: e.pointerId, x: e.clientX, y: e.clientY };
  }, { passive: true });
  window.addEventListener('pointercancel', () => { start = null; });
  window.addEventListener('pointerup', (e) => {
    if (start?.id !== e.pointerId) return;
    const dx = e.clientX - start.x, dy = e.clientY - start.y;
    start = null;
    if (Math.abs(dx) < 48 || Math.abs(dx) <= Math.abs(dy) * 1.2 || !getSelection().isCollapsed) return;
    suppressUntil = performance.now() + 500;
    if ((dirty && !$('config').hidden) || saving || document.querySelector('dialog[open]')) return;
    const tabs = [...document.querySelectorAll('nav a:not([hidden])')];
    const at = tabs.findIndex((a) => a.hasAttribute('aria-current'));
    if (at < 0 || tabs.length < 2) return;
    location.hash = tabs[(at + (dx < 0 ? 1 : -1) + tabs.length) % tabs.length].hash;
  });
  // A swipe starting on a route row must never also activate that row.
  document.addEventListener('click', (e) => {
    if (e.detail && performance.now() < suppressUntil) {
      e.preventDefault();
      e.stopPropagation();
    }
  }, true);
}
swipeNavigation();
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
i18n.onChange(() => {
  describeLogin();
  $('toast').hidden = true;
  if (!$('liveDot').classList.contains('pending')) connected($('liveDot').classList.contains('up'));
  if (state) {
    state.rebuildSites = true;
    describeNode();
    if (state.source != null) describeDraft();
    metrics();
  }
  fleet.localize();
});
fleet.init();
navigate();
refresh();
setInterval(refresh, 2000);
