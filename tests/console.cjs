// Optional browser checks. The parent creates a private host, PKI and one-use test token.
const { chromium } = require('playwright');
const assert = require('node:assert/strict');
const fs = require('node:fs');
(async () => {
  const token = fs.readFileSync(0, 'utf8');
  const domain = 'control.xabcio.internal';
  const url = 'https://' + domain + '/';
  let context, page;
  const problems = [];
  async function openBrowser() {
    context = await chromium.launchPersistentContext(process.argv[3], {
      args: ['--no-proxy-server', '--host-resolver-rules=MAP ' + domain + ' 127.0.0.1:' + process.argv[2]],
      ignoreHTTPSErrors: true,
      locale: 'en-US',
      colorScheme: 'light',
      viewport: { width: 1360, height: 850 },
    });
    page = context.pages()[0] || (await context.newPage());
    page.on('pageerror', (error) => problems.push(error.message));
    page.setDefaultTimeout(7000);
    await page.goto(url);
  }
  const cookie = async () => (await context.cookies(url)).find((c) => c.name === '__Host-xabcio');
  async function fit() {
    const ok = await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth + 1);
    assert(ok, 'page overflows horizontally at ' + page.viewportSize().width);
  }
  async function go(hash) {
    await page.locator('nav a[href="#' + hash + '"]').click();
    await page.locator('nav a[href="#' + hash + '"][aria-current]').waitFor();
    await page
      .locator(['routes', 'config'].includes(hash) ? '#' + hash : '#panel > *')
      .first()
      .waitFor();
    await fit();
  }
  async function checkColumns(zh, en) {
    const headers = page.locator('#panel th');
    assert.deepEqual(await headers.allTextContents(), zh);
    assert.equal(await page.locator('#panel tbody tr:first-child td').count(), zh.length);
    await page.click('header .language');
    assert.deepEqual(await headers.allTextContents(), en);
    await page.click('header .language');
  }
  async function overviewUpdates() {
    const nodes = await page.evaluate(() => request('nodes'));
    const row = page.locator('#panel tbody tr').first();
    const button = row.getByRole('button');
    await button.focus();
    const url = '**/api/nodes';
    const changed = nodes.map((n, i) => i ? { id: n.id, name: n.name, online: false } : {
      ...n, requests: 12345, active: 2, failures: 1,
    });
    await page.route(url, (r) => r.fulfill({ json: changed }));
    await page.evaluate(() => refresh(true));
    await row.getByText('12,345').waitFor();
    assert(await button.evaluate((el) => document.activeElement === el));
    assert.deepEqual(await page.locator('#panel .totals strong').allTextContents(), ['1 / 3', '2', '12,345', '2', '1']);
    assert.equal(await page.locator('#panel tbody button').count(), 1);
    await page.click('header .language');
    assert.equal(await page.locator('#panel .totals strong').nth(2).textContent(), '12,345');
    await page.click('header .language');
    changed.splice(1);
    changed[0].name = 'Renamed';
    await page.click('#sync');
    await row.getByText('Renamed').waitFor();
    assert.deepEqual(await page.locator('#peer option').allTextContents(), ['全部节点', 'Renamed']);
    await page.selectOption('#peer', changed[0].id);
    await page.locator('#caption').getByText(/Renamed/).waitFor();
    await page.selectOption('#peer', '');
    await page.locator('#caption').getByText(/所有在线节点/).waitFor();
    await page.unroute(url);
    await page.click('#sync');
    await page.locator('#panel tbody button').nth(2).waitFor();
  }
  async function pollPage(tab, endpoint) {
    await go(tab);
    const calls = [];
    const record = (r) => calls.push(new URL(r.url()).pathname);
    page.on('request', record);
    // Make the next periodic refresh due without waiting a full interval.
    await page.evaluate(async () => {
      const now = Date.now;
      Date.now = () => now() + 11000;
      try { await refresh(); } finally { Date.now = now; }
    });
    page.off('request', record);
    assert.deepEqual(calls, ['/api/' + endpoint]);
  }
  async function mobileNavigation() {
    const input = await context.newCDPSession(page);
    const strip = page.locator('nav');
    const current = (tab) => page.locator('nav [href="#' + tab + '"][aria-current]').waitFor();
    const swipe = async (x, y, dx, dy = 0) => {
      for (let i = 0; i <= 6; i++) {
        await input.send('Input.dispatchTouchEvent', {
          type: i ? 'touchMove' : 'touchStart',
          touchPoints: [{ x: x + dx * i / 6, y: y + dy * i / 6 }],
        });
      }
      await input.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    };
    await page.setViewportSize({ width: 375, height: 780 });
    await input.send('Emulation.setTouchEmulationEnabled', { enabled: true });
    await current('overview');
    assert.equal(await page.locator('footer').innerText(), '𝐗𝐀𝐁𝐂𝐈𝐎 · Control');
    const box = await strip.boundingBox();
    assert(box.y < 10 && box.height <= 60);
    await swipe(box.x + box.width - 12, box.y + box.height / 2, 24 - box.width);
    await page.waitForFunction(() => document.querySelector('nav').scrollLeft > 0);
    await current('overview');
    await swipe(270, 215, -150);
    await current('nodes');
    await swipe(270, 215, -150);
    await current('routes');
    await page.locator('#rows .row').first().waitFor();
    const row = await page.locator('#rows .row').first().boundingBox();
    await swipe(90, row.y + row.height / 2, 165);
    await current('nodes');
    assert(!(await page.isVisible('#drawer')));
    await swipe(90, 215, 150);
    await current('overview');
    await swipe(90, 215, 150);
    await current('config');
    await page.waitForFunction(() => {
      const nav = document.querySelector('nav').getBoundingClientRect();
      const tab = document.querySelector('nav [aria-current]').getBoundingClientRect();
      return tab.left >= nav.left - 1 && tab.right <= nav.right + 1;
    });
    await page.waitForSelector('#raw');
    const area = await page.locator('#raw').boundingBox();
    await swipe(265, area.y + 50, -165);
    await page.waitForFunction(() => document.getElementById('raw').scrollLeft > 0);
    await current('config');
    const draft = (await page.inputValue('#raw')) + '\n# mobile draft';
    await page.fill('#raw', draft);
    const mutations = await page.evaluate(async () => {
      while (refreshing) await new Promise(requestAnimationFrame);
      let changes = 0;
      const observer = new MutationObserver((records) => { changes += records.length; });
      observer.observe(document.getElementById('routes'), { subtree: true, childList: true, attributes: true });
      await refresh(true);
      observer.disconnect();
      return changes;
    });
    assert.equal(mutations, 0);
    await page.click('header .language');
    assert.equal(await page.textContent('#draftState'), 'Unpublished changes');
    await fit();
    await page.click('#reload');
    assert.match(await page.textContent('#confirmText'), /takes effect immediately/);
    await page.click('#confirm [value=cancel]');
    assert.equal(await page.inputValue('#raw'), draft);
    assert(await page.isEnabled('#publish'));
    await page.click('header .language');
    const heading = await page.locator('#config h1').boundingBox();
    await swipe(240, heading.y + heading.height / 2, -150);
    assert.equal(new URL(page.url()).hash, '#config');
    await go('overview');
    await swipe(270, 215, -150);
    await current('nodes');
    await go('config');
    assert.equal(await page.inputValue('#raw'), draft);
    assert.match(await page.textContent('#footer'), /配置版本/);
    const stale = '**/api/stats?node=alpha';
    await page.route(stale, (route) => route.fulfill({ json: { revision: 'changed' } }));
    await page.evaluate(() => refresh(true));
    await page.locator('#draftState').getByText(/已有新版本/).waitFor();
    await page.unroute(stale);
    assert.equal(await page.inputValue('#raw'), draft);
    await page.click('#discard');
    await page.click('#confirmOk');
    await swipe(240, heading.y + heading.height / 2, -150);
    await current('overview');
    await page.selectOption('#peer', '');
    await page.waitForFunction(() => document.querySelectorAll('#panel tbody tr').length === 3);
    await input.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await input.detach();
    await page.setViewportSize({ width: 1360, height: 850 });
    console.log('browser · single-row nav, tab scroll, content swipes, route rows, editor and draft retention · OK');
  }
  async function shot(id, area = page) {
    if (process.env.SCREENSHOTS) {
      await area.screenshot({ path: process.env.SCREENSHOTS + '/' + id + '.png', animations: 'disabled' });
    }
  }
  async function copyForAgent(key) {
    const field = page.locator('#agentPrompt');
    const preview = await field.inputValue();
    assert(preview.includes(url + 'llms.txt') && preview.includes('GET ' + url + 'api/me'));
    assert(!preview.includes(key) && !preview.includes(token));
    await shot('agent', page.locator('#keyBox'));
    await page.setViewportSize({ width: 375, height: 812 });
    await fit();
    await shot('agent-mobile', page.locator('#keyBox'));
    await page.setViewportSize({ width: 1360, height: 850 });
    // Keep even disposable test credentials off the system clipboard.
    await page.evaluate(() => {
      Object.defineProperty(navigator, 'clipboard', {
        configurable: true,
        value: { writeText: async (text) => (window.copied = text) },
      });
    });
    await page.click('#copyAgent');
    const prompt = await page.evaluate(() => window.copied);
    assert(prompt.includes('Authorization: Bearer ' + key) && prompt.split(key).length === 2);
    assert(prompt.includes(url + 'llms.txt') && prompt.includes('GET ' + url + 'api/me'));
    assert(!prompt.includes(token) && !prompt.includes('#keys'));
    await page.click('#copyKey');
    assert((await page.evaluate(() => window.copied)) === key);
    assert((await field.inputValue()) === preview);
    await page.evaluate(() => {
      delete window.copied;
      navigator.clipboard.writeText = async () => { throw new Error('denied'); };
    });
    for (const [button, text] of [['#copyKey', key], ['#copyAgent', prompt]]) {
      await page.click(button);
      const selected = await field.evaluate((f) => f.value.slice(f.selectionStart, f.selectionEnd));
      assert(selected === text);
    }
    await page.evaluate(() => delete navigator.clipboard);
    await page.click('#issued .plain');
    await page.waitForFunction(() => !document.getElementById('agentPrompt').value);
    assert(!(await page.evaluate(() => JSON.stringify([localStorage, sessionStorage]))).includes(key));
  }
  async function editKey(key) {
    await checkColumns(['名称', '角色', '节点与域名', '有效期', ''], ['Name', 'Role', 'Nodes and domains', 'Expiration', '']);
    assert.equal(await page.textContent('#panel tbody td:first-child'), key.name);
    assert(!(await page.textContent('#panel')).includes(key.id.slice(-8)));
    await page.click('#createKey');
    await page.fill('#keyForm [name=name]', '  browser qa ');
    await page.fill('#keyForm [name=domains]', 'api.alpha.example');
    await page.check('#grants input[value=alpha]');
    await page.click('#saveKey');
    await page.locator('#grantError').getByText('已有同名有效密钥').waitFor();
    await page.click('#cancelKey');
    await page.click('#panel tbody button');
    assert.equal(await page.inputValue('#keyForm [name=days]'), 'keep');
    assert(await page.isEnabled('#keepExpiry'));
    assert.equal(await page.inputValue('#keyForm [name=role]'), 'operator');
    assert.equal(await page.inputValue('#keyForm [name=name]'), key.name);
    await shot('key-edit', page.locator('#keyBox'));
    await page.fill('#keyForm [name=name]', 'Browser Agent');
    await page.click('#restrictions summary');
    await page.fill('#keyForm [name=ips]', '127.0.0.1/32');
    await page.click('#saveKey');
    await page.locator('#panel').getByText('Browser Agent').waitFor();
    const access = () => page.evaluate(async () => (await request('keys'))[0]);
    const saved = await access();
    assert.equal(saved.id, key.id);
    assert.equal(saved.expires_at, key.expires_at);
    assert.equal(saved.revision, key.revision + 1);
    assert.deepEqual(saved.ips, ['127.0.0.1/32']);
    assert(!(await page.isVisible('#issued')));
    await page.click('header .language');
    await page.setViewportSize({ width: 320, height: 690 });
    await page.getByRole('button', { name: 'Edit', exact: true }).click();
    assert.equal(await page.textContent('#keyTitle'), 'Edit API key');
    assert(await page.isVisible('#keyForm [name=ips]'));
    assert(await page.locator('#keyBox').evaluate((box) => box.scrollWidth <= box.clientWidth + 1));
    await shot('key-edit-mobile', page.locator('#keyBox'));
    await page.fill('#keyForm [name=ips]', '');
    await page.click('#saveKey');
    await page.locator('#confirmText').getByText(/Source IP ranges/).waitFor();
    await page.click('#confirm [value=cancel]');
    assert.deepEqual(await access(), saved);
    await page.click('#saveKey');
    await page.click('#confirmOk');
    await page.locator('#keyBox').waitFor({ state: 'hidden' });
    assert.deepEqual((await access()).ips, []);
    await page.setViewportSize({ width: 1360, height: 850 });
    await page.click('header .language');
  }
  async function ownerEdit(fields) {
    await page.evaluate(async ({ owner, fields }) => {
      const { id, revision } = await request('me');
      const response = await fetch('/api/keys/' + id, {
        method: 'PATCH', headers: { Authorization: 'Bearer ' + owner, 'Content-Type': 'application/json' },
        body: JSON.stringify({ revision, ...fields }), credentials: 'omit',
      });
      if (!response.ok) throw new Error('Owner edit failed ' + response.status);
      await refresh(true);
    }, { owner: token, fields });
  }
  async function changeLiveAccess() {
    // Use a separate Owner request while the page remains logged in as the agent.
    await page.locator('#rows .row').first().click();
    await page.fill('#editForm [name=timeout_secs]', '117');
    await ownerEdit({ name: 'Renamed Browser Agent' });
    assert(await page.isVisible('#drawer'));
    assert.equal(await page.inputValue('#editForm [name=timeout_secs]'), '117');
    await ownerEdit({ role: 'viewer', domains: ['hidden.alpha.example'], confirm: true });
    await page.waitForFunction(() => fleet.readOnly && state?.routes.length === 0);
    assert(!(await page.isVisible('#new')));
    assert(!(await page.isVisible('#drawer')));
    assert(!(await page.textContent('#rows')).includes('api.alpha.example'));
    await ownerEdit({ role: 'operator', domains: ['api.alpha.example'], upstream_policy: 'smart', confirm: true });
    await page.waitForFunction(() => !fleet.readOnly && state?.routes.length === 1);
    await page.waitForSelector('#new');
  }
  async function rollbackLatest(checkIp = false) {
    await go('deployments');
    await page.getByRole('button', { name: '详情' }).first().click();
    if (checkIp) {
      await page.locator('#diff small').getByText('拒绝来源').first().waitFor();
      assert(!(await page.textContent('#diff')).includes('public_cache'));
    }
    await page.getByRole('button', { name: '回滚此发布' }).click();
    await page.click('#confirmOk');
    await page.waitForSelector('#details', { state: 'hidden' });
  }
  async function siteRules(original) {
    const extra = [
      ['版本接口', '/v1'],
      ['消息推送', '/v1', 'policy.pattern="^/v1/events"'],
      ['文件下载', '/v1', 'policy.pattern="^/v1/files"'],
      ['历史记录', '/v1/history', 'aliases=["history.example"]'],
      ['健康检查', '/ok', 'policy.exact=true'],
    ];
    const source = extra.map(([name, path, policy = '']) =>
      `\n[[routes]]\nname="${name}"\nhost="API.alpha.example"\npath="${path}"\npolicy.status=204\n${policy}\n`
    ).join('');
    const offline = ['api.alpha.example', 'outside.test'].map((host) =>
      `\n[[routes]]\nname="离线 · ${host}"\nhost="${host}"\npath="/broken"\ntargets=["127.0.0.1:${process.argv[4]}"]\n`
    ).join('');
    await page.fill('#raw', original + source + offline);
    await page.click('#publish');
    await page.locator('#draftState').getByText(/已同步/).waitFor();
    await go('routes');
    const toggle = page.locator('#rows [aria-expanded]').filter({ hasText: 'api.alpha.example' });
    const rules = page.locator('.siteRules .row:visible');
    await toggle.waitFor();
    assert.equal(await page.textContent('#count'), '2 个站点 · 9 条规则');
    assert.equal(await page.locator('#rows .siteLine').count(), 2);
    assert.equal(await rules.count(), 0);
    await toggle.press('Enter');
    assert.deepEqual(await rules.locator('.name > span').evaluateAll((els) =>
      els.map((el) => el.firstChild.textContent)),
      ['健康检查', '历史记录', '离线 · api.alpha.example', '消息推送', '文件下载', '版本接口', 'alpha API']);
    const total = (await rules.locator('.num span').allTextContents()).reduce((s, n) => s + Number(n), 0);
    assert.equal(await toggle.locator('.num span').textContent(), String(total));
    await page.waitForResponse((res) => res.url().includes('/api/stats?node=alpha'));
    assert(await toggle.evaluate((el) => el === document.activeElement));
    assert.equal(await rules.count(), 7);
    await page.selectOption('#peer', 'alpha');
    assert(await toggle.isVisible());
    assert.equal(await rules.count(), 7);
    await toggle.locator('.badge.mixed').waitFor();
    await page.locator('.siteLine [aria-expanded] .badge.down').waitFor();
    await page.waitForSelector('#toast', { state: 'hidden' });
    await toggle.blur();
    const table = page.getByRole('region', { name: '站点路由' });
    await shot('sites', table);
    await page.setViewportSize({ width: 375, height: 812 });
    await fit();
    await shot('sites-mobile', table);
    await page.setViewportSize({ width: 1360, height: 850 });
    await toggle.click();
    await page.fill('#search', 'HISTORY.EXAMPLE');
    assert.equal(await rules.count(), 1);
    await page.click('header .language');
    assert.equal(await page.inputValue('#peer'), 'alpha');
    assert.equal(await page.inputValue('#search'), 'HISTORY.EXAMPLE');
    assert.equal(await page.textContent('#count'), '1 site · 1 rule');
    assert.equal(await toggle.getAttribute('aria-expanded'), 'true');
    assert.match(await rules.first().textContent(), /历史记录/);
    await rules.first().click();
    await page.click('#ipAccess summary');
    assert.match(await page.textContent('#ipAccess'), /IP access control.*No IP restrictions/);
    assert(!(await page.isChecked('#syncSite')));
    await page.click('#cancel');
    await page.click('header .language');
    await rules.first().click();
    assert.equal(await page.inputValue('#editForm [name=name]'), '历史记录');
    await page.click('#cancel');
    await page.fill('#search', '');
    assert.equal(await rules.count(), 0);
    await page.selectOption('#filter', 'local');
    assert.equal(await rules.count(), 6);
    await page.selectOption('#filter', 'down');
    assert.equal(await rules.count(), 2);
    await page.selectOption('#filter', 'mixed');
    assert.equal(await rules.count(), 1);
    assert.match(await rules.first().textContent(), /离线 · api.alpha.example/);
    await toggle.click();
    await page.evaluate(async () => sync(await request('state?node=alpha')));
    assert.equal(await toggle.getAttribute('aria-expanded'), 'false');
    await page.selectOption('#filter', '');
    await page.getByRole('button', { name: '为 api.alpha.example 新增规则', exact: true }).click();
    assert.equal(await page.inputValue('#editForm [name=host]'), 'api.alpha.example');
    assert.equal(await page.inputValue('#editForm [name=aliases]'), '');
    await page.click('#cancel');
    await page.fill('#search', 'HISTORY.EXAMPLE');
    await rules.first().click();
    await page.click('#ipAccess summary');
    assert(!(await page.isChecked('#syncSite')));
    await page.fill('#ipAccess [name=allow_clients]', '127.0.0.1\n2001:db8::1');
    await page.fill('#ipAccess [name=deny]', '192.0.2.1/35');
    await page.click('#save');
    await page.locator('#editError').getByText(/CIDR/).waitFor();
    await page.fill('#ipAccess [name=deny]', '192.0.2.1');
    assert.equal(await page.textContent('#editError'), '');
    await page.check('#syncSite');
    await page.fill('#editForm [name=host]', 'other.example');
    assert(!(await page.isChecked('#syncSite')) && !(await page.isVisible('#syncSiteField')));
    await page.fill('#editForm [name=host]', 'API.alpha.example');
    await page.check('#syncSite');
    await shot('ip-access', page.locator('#drawer'));
    await page.setViewportSize({ width: 375, height: 812 });
    await page.locator('#syncSite').scrollIntoViewIfNeeded();
    await fit();
    await shot('ip-mobile', page.locator('#drawer'));
    await page.click('#save');
    const message = await page.textContent('#confirmText');
    assert.match(message, /7 条规则/);
    assert.match(message, /history.example/);
    assert.match(message, /\/broken/);
    assert(!message.includes('outside.test'));
    await shot('ip-sync', page.locator('#confirm'));
    await page.click('#confirm button[value=cancel]');
    assert(await page.isVisible('#drawer'));
    await page.click('#save');
    const request = page.waitForRequest((r) => r.url().endsWith('/api/changes') && r.method() === 'POST');
    await page.click('#confirmOk');
    const payload = (await request).postDataJSON();
    assert(payload.route_id && payload.ip_access.sync_site && !payload.rule && !payload.delete);
    await page.waitForSelector('#drawer', { state: 'hidden' });
    await page.waitForFunction(() => state.routes.filter((r) => r.rule.policy?.deny?.length).length === 7);
    await page.setViewportSize({ width: 1360, height: 850 });
    await rules.first().click();
    await page.click('#ipAccess summary');
    assert(!(await page.isChecked('#syncSite')));
    assert.equal(await page.inputValue('#ipAccess [name=allow_clients]'), '127.0.0.1/32\n2001:db8::1/128');
    await page.click('#cancel');
    await page.fill('#search', '');
    await rollbackLatest(true);
    await go('config');
    await page.waitForFunction(() => !document.getElementById('raw').value.includes('allow_clients ='));
    await page.fill('#raw', original);
    await page.click('#publish');
    await page.locator('#draftState').getByText(/已同步/).waitFor();
    await page.waitForFunction((src) => document.getElementById('raw').value === src, original);
    console.log('browser · IP access, scope preview, mobile, cancel, publish and rollback · OK');
  }
  try {
    await openBrowser();
    await page.waitForSelector('#token');
    assert.equal(await page.locator('#auth input[type=checkbox]').count(), 0);
    assert(!(await page.isVisible('#authHint')));
    assert.equal(await page.getAttribute('html', 'lang'), 'zh-CN');
    await shot('login');
    await page.click('#auth .language');
    assert.equal(await page.getAttribute('html', 'lang'), 'en');
    assert.match(await page.title(), /Traffic Gateway/);
    assert.equal(
      await page.evaluate(() => problem('services/edge-1.toml · 请检查 api_v2 的 domains')),
      'services/edge-1.toml · Check the domains for service “api_v2”.',
    );
    await page.fill('#token', 'invalid');
    await page.click('#access button');
    await page.waitForSelector('#authError:not(:empty)');
    assert.match(await page.textContent('#authError'), /key/i);
    assert(!(await cookie()));
    await page.fill('#token', token);
    await page.click('#access button');
    await page.waitForSelector('#panel tbody tr');
    const saved = await cookie();
    assert(saved && saved.httpOnly && saved.secure && saved.sameSite === 'Strict');
    assert(saved.value !== token && saved.expires > Date.now() / 1000 + 399 * 86400);
    const storage = await page.evaluate(() =>
      JSON.stringify([localStorage, sessionStorage, document.cookie]),
    );
    assert(!storage.includes(token) && !storage.includes(saved.value));
    await page.reload();
    await page.waitForSelector('#panel tbody tr');
    assert.equal(await page.textContent('#pageTitle'), 'Gateway overview');
    await page.click('header .language');
    assert.equal(await page.textContent('#pageTitle'), '网关概览');
    const loads = await page.evaluate(() =>
      performance.getEntriesByName(location.origin + '/api/nodes').length,
    );
    assert.equal(loads, 1, 'initial overview should load the node list once');
    await context.close();
    await openBrowser();
    await page.waitForSelector('#panel tbody tr');
    assert(!(await page.isVisible('#auth')));
    assert.equal(await page.locator('header a[href*="github.com"]').count(), 0);
    assert.equal(await page.locator('footer').innerText(), '𝐗𝐀𝐁𝐂𝐈𝐎 · Control');
    assert.equal(await page.locator('#panel tbody tr').count(), 3);
    await overviewUpdates();
    await mobileNavigation();
    await shot('overview');
    if (process.env.SCREENSHOTS) {
      await page.click('#theme');
      await shot('overview-dark');
      await page.click('#theme');
    }
    await go('nodes');
    await checkColumns(
      ['节点', '连接', '程序版本', '工作线程', '运行时间'],
      ['Node', 'Connection', 'Version', 'Worker threads', 'Uptime'],
    );
    await go('certificates');
    await page.locator('#panel').getByText(domain).waitFor();
    const certs = '**/api/certificates?node=alpha';
    const now = Math.floor(Date.now() / 1000);
    await page.route(certs, (route) =>
      route.fulfill({
        json: [
          { host: 'expired.example', expires_at: now - 60 },
          { host: 'soon.example', expires_at: now + 3600 },
        ],
      }),
    );
    await page.click('#sync');
    await page.locator('#panel tr', { hasText: 'soon.example' }).getByText('不足 1 天').waitFor();
    await page.locator('#panel tr', { hasText: 'expired.example' }).getByText('已过期').waitFor();
    await page.unroute(certs);
    await pollPage('events', 'events');
    await pollPage('deployments', 'changes');
    await pollPage('keys', 'keys');
    await page.click('header .language');
    assert.match(await page.textContent('#footer'), /Control$/);
    assert.equal(await page.textContent('#createKey'), 'Create key');
    await page.click('header .language');
    await page.click('#createKey');
    assert(await page.isDisabled('#keepExpiry'));
    assert.equal(await page.inputValue('#keyForm [name=days]'), '30');
    await page.fill('#keyForm input[name=name]', 'Browser QA');
    await page.fill('#keyForm input[name=domains]', 'api.alpha.example');
    await page.check('#grants input[value=alpha]');
    await page.selectOption('#keyForm [name=role]', 'operator');
    assert.equal(await page.textContent('#policyLabel'), '智能授权');
    assert(!(await page.isVisible('#exactTargets')));
    await shot('key-smart');
    await page.click('#restrictions summary');
    const policy = '#keyForm [name=upstream_policy]';
    await page.selectOption(policy, 'exact');
    assert(await page.isVisible('#exactTargets'));
    await page.fill('#exactTargets input', '127.0.0.1:1');
    await page.selectOption(policy, 'existing');
    assert(!(await page.isVisible('#exactTargets')));
    await page.selectOption(policy, 'smart');
    const created = page.waitForResponse((r) => r.url() === url + 'api/keys' && r.request().method() === 'POST');
    await page.click('#keyForm .primary');
    await page.waitForSelector('#agentPrompt');
    const { key, token: operator } = await (await created).json();
    assert(operator.startsWith('xio_'));
    await copyForAgent(operator);
    await page.locator('#panel').getByText('智能授权').waitFor();
    await editKey(key);
    await page.click('#logout');
    await page.waitForSelector('#token');
    await page.fill('#token', operator);
    await page.click('#access button');
    await page.waitForSelector('#logout');
    await go('routes');
    assert(!(await page.isVisible('#protocols')));
    assert.equal(await page.locator('#tcpRows tr').count(), 0, 'operator must not see TCP listeners');
    await changeLiveAccess();
    async function submitRoute(prefix) {
      await page.click(prefix ? '#new' : '.addRule');
      assert(!(await page.isVisible('#ipAccess')));
      await page.selectOption('#serviceSelect', { index: 1 });
      const targets = '#editForm [name=targets]';
      const target = await page.inputValue(targets);
      assert.match(target, /^127\.0\.0\.1:\d+$/);
      if (prefix) {
        await page.fill('#editForm [name=name]', 'Browser draft');
        await page.fill('#editForm [name=host]', 'api.alpha.example');
      } else {
        assert.equal(await page.inputValue('#editForm [name=host]'), 'api.alpha.example');
      }
      await page.fill('#editForm [name=path]', '/test');
      if (prefix) await page.fill(targets, prefix + target);
      await page.click('#save');
      await page.waitForSelector('#drawer', { state: 'hidden' });
    }
    await submitRoute();
    await page.locator('#rows [aria-expanded=false]').click();
    await page.locator('#rows').getByText('api.alpha.example/test').waitFor();
    await rollbackLatest();
    await go('routes');
    await page.locator('#rows [aria-expanded]').waitFor({ state: 'hidden' });
    await submitRoute('http://');
    await page.locator('#panel').getByText('待 Owner 审核').waitFor();
    const changes = await page.locator('#panel tbody td:first-child').allTextContents();
    assert.deepEqual(new Set(changes), new Set(['配置发布', '回滚']));
    await page.getByRole('button', { name: '审核' }).click();
    await page.locator('#diff').getByText(/仅通过静态检查/).waitFor();
    assert(!(await page.isVisible('#changeTools .primary')));
    await page.click('#changeTools .plain');
    await ownerEdit({ ips: ['192.0.2.0/24'] });
    await page.waitForSelector('#auth');
    assert(await page.evaluate(() => !state && !fleet.active && !auth));
    assert.equal(await page.textContent('#panel'), '');
    assert(!(await cookie()));
    await page.fill('#token', token);
    await page.click('#access button');
    await page.getByRole('button', { name: '审核' }).click();
    await page.getByRole('button', { name: '批准并发布' }).waitFor();
    assert((await page.textContent('#diff')).includes('api.alpha.example /test'));
    await shot('owner-review');
    await page.getByRole('button', { name: '批准并发布' }).click();
    await page.waitForSelector('#details', { state: 'hidden' });
    await go('routes');
    await page.locator('#rows [aria-expanded=false]').click();
    await page.locator('#rows').getByText('Browser draft').waitFor();
    await rollbackLatest();
    await go('keys');
    await page.locator('#panel').getByText('Renamed Browser Agent').waitFor();
    await page.click('#panel tbody button');
    await page.click('#revokeKey');
    await page.click('#confirmOk');
    await page.locator('#panel').getByText(/暂无有效密钥/).waitFor();
    assert.equal(await page.locator('#panel').getByText('Renamed Browser Agent').count(), 0);
    await go('events');
    await page.locator('#panel').getByText('撤销密钥').waitFor();
    await page.locator('#panel').getByText('更新密钥').first().waitFor();
    await checkColumns(['时间', '操作', '执行者', '节点'], ['Time', 'Action', 'Actor', 'Node']);
    await go('routes');
    assert.equal(await page.evaluate(() => {
      const now = performance.now() / 1000;
      samples = [{ t: now - 61, total: 0, rate: 0 }];
      sample(610, false);
      chart();
      return document.getElementById('rate').textContent;
    }), '10.0');
    assert.equal(await page.textContent('#tcpTotal'), '1');
    await page.click('#tcpTab');
    assert.equal(await page.textContent('#newLabel'), '新建转发');
    assert(!(await page.isVisible('#httpTable')));
    const tcp = page.locator('#tcpRows button').first();
    await tcp.waitFor();
    assert.match(await page.textContent('#tcpRows'), /alpha TCP/);
    assert.match(await page.textContent('#tcpRows'), /最少连接/);
    await page.locator('#tcpRows .badge').getByText('可用').waitFor();
    await tcp.focus();
    await page.evaluate(() => refresh(true));
    assert(await tcp.evaluate((b) => b === document.activeElement));
    await page.click('header .language');
    assert.equal(await tcp.textContent(), 'Edit');
    assert.equal(await page.textContent('#tcpRows .badge'), 'Healthy');
    assert.match(await page.textContent('#tcpRows'), /Least connections/);
    await page.setViewportSize({ width: 375, height: 812 });
    await fit();
    await shot('tcp-mobile');
    await page.click('#new');
    assert.equal(await page.textContent('#editTitle'), 'New TCP rule');
    await page.selectOption('#editForm [name=mode]', 'sni');
    await page.locator('#sniField').waitFor();
    await shot('tcp-drawer-mobile');
    await page.click('#cancel');
    await page.setViewportSize({ width: 1360, height: 850 });
    await page.click('header .language');
    await shot('tcp');
    await page.fill('#search', 'missing');
    await page.locator('#tcpEmpty').waitFor();
    await page.fill('#search', 'alpha');
    await tcp.click();
    const field = (name) => page.locator('#editForm [name=' + name + ']');
    const upstream = await field('targets').inputValue();
    assert.equal(await field('balance').inputValue(), 'least_active');
    assert.equal(await field('idle').inputValue(), '31');
    await page.click('#tcpAdvanced summary');
    await shot('tcp-drawer');
    await page.click('#cancel');
    await page.fill('#search', '');
    await page.click('#new');
    assert(!(await page.isVisible('#sniField')));
    assert(!(await page.isVisible('#editForm [name=host]')));
    await field('name').fill('relay');
    await field('targets').fill(upstream);
    await page.click('#save');
    assert.match(await page.textContent('#editError'), /IP/);
    for (const address of ['0.0.0.0', '[::0]', '[0:0:0:0:0:0:0:0]']) {
      await field('listen').fill(address + ':' + process.argv[5]);
      await page.click('#save');
      await page.locator('#confirm').waitFor();
      assert((await page.textContent('#confirmText')).includes(address));
      await page.click('#confirm button[value=cancel]');
    }
    await field('listen').fill('127.0.0.1:' + process.argv[5]);
    await page.click('#tcpAdvanced summary');
    await field('max_connections').fill('12');
    await page.click('#ipAccess summary');
    assert(!(await page.isVisible('#syncSiteField')));
    await field('allow_clients').fill('127.0.0.1');
    await field('deny').fill('192.0.2.9');
    await page.click('#save');
    const added = page.locator('#tcpRows tr', { hasText: 'relay' });
    await added.waitFor();
    assert.equal(await page.textContent('#tcpTotal'), '2');
    await added.getByRole('button').click();
    assert.equal(await field('max_connections').inputValue(), '12');
    assert.equal(await field('allow_clients').inputValue(), '127.0.0.1/32');
    assert.equal(await field('deny').inputValue(), '192.0.2.9/32');
    await field('mode').selectOption('sni');
    await field('sni').fill('ingress.example.com');
    await page.click('#save');
    await added.getByText('ingress.example.com').waitFor();
    await added.getByRole('button').click();
    await page.click('#remove');
    await page.click('#confirmOk');
    await added.waitFor({ state: 'detached' });
    assert.equal(await page.textContent('#tcpTotal'), '1');
    await tcp.click();
    await page.click('#jump');
    await page.waitForSelector('#raw');
    assert(await page.locator('#raw').evaluate((e) => e.value.slice(e.selectionStart).startsWith('[[streams]]')));
    const streamConfig = await page.inputValue('#raw');
    await page.fill('#raw', streamConfig.replace('timeout_secs=31', 'timeout_secs=45'));
    await page.click('#validate');
    await page.locator('#diff').getByText('TCP · alpha TCP').waitFor();
    await page.locator('#details').getByRole('button', { name: '关闭' }).click();
    await page.fill('#raw', streamConfig);
    await go('routes');
    await page.click('#httpTab');
    await page.click('#diagnostics summary');
    await page.locator('#breakdown td[data-label="上游 429"]', { hasText: /^1$/ }).waitFor();
    assert.equal(await page.locator('#breakdown tr td[data-label="网关 429"]').textContent(), '0');
    await fit();
    await shot('diagnostics');
    await page.locator('#rows .row').first().click();
    await page.fill('[name=timeout_secs]', '65');
    await page.click('#save');
    await page.waitForSelector('#drawer', { state: 'hidden' });
    await rollbackLatest();
    await go('config');
    assert(await page.isVisible('#logout'));
    const original = await page.inputValue('#raw');
    assert(original.includes('timeout_secs=33'));
    await siteRules(original);
    const [gateway, first, second] = original.split('[[routes]]');
    await page.fill('#raw', [gateway, second, first].join('[[routes]]'));
    await page.click('#validate');
    await page.locator('#diff').getByText('路由顺序').waitFor();
    const order = await page.locator('#diff pre').allTextContents();
    assert.match(order[0], /alpha API .* → public /);
    assert.deepEqual(order[0].slice(2).split(' → '), order[1].slice(2).split(' → ').reverse());
    await page.locator('#details').getByRole('button', { name: '关闭' }).click();
    await page.fill('#raw', original.replace('[gateway]', '[gateway]\naccess_log="errors"'));
    await page.click('#validate');
    await page
      .locator('#result')
      .getByText(/校验通过/)
      .waitFor();
    await page.click('#publish');
    await page.locator('#draftState').getByText(/已同步/).waitFor();
    await go('deployments');
    await page.getByRole('button', { name: '详情' }).first().click();
    await page.locator('#diff').getByText('access_log').waitFor();
    await page.locator('#diff .added').getByText(/errors/).waitFor();
    await page.getByRole('button', { name: '回滚此发布' }).click();
    await page.click('#confirmOk');
    await page.waitForSelector('#details', { state: 'hidden' });
    await go('routes');
    await page.selectOption('#peer', 'gamma');
    await page.locator('#rows').getByText('gamma API').waitFor();
    assert(!(await page.isVisible('#tcp')));
    await page.click('#tcpTab');
    assert.equal(await page.textContent('#tcpTotal'), '0');
    await page.locator('#tcpRows .quiet').waitFor();
    assert(await page.isVisible('#new'));
    await page.click('#httpTab');
    await page.setViewportSize({ width: 375, height: 812 });
    await page.locator('#breakdown').getByText('gamma API').waitFor();
    assert(!(await page.locator('#breakdown').textContent()).includes('alpha API'));
    await fit();
    await page.waitForSelector('#toast', { state: 'hidden' });
    await shot('diagnostics-mobile');
    await page.setViewportSize({ width: 320, height: 700 });
    await fit();
    await page.setViewportSize({ width: 375, height: 812 });
    await page.click('#theme');
    await go('overview');
    await shot('mobile');
    await go('deployments');
    await go('keys');
    await page.setViewportSize({ width: 320, height: 700 });
    await fit();
    await page.click('#logout');
    await page.waitForSelector('#token');
    assert(!(await cookie()));
    await fit();
    await shot('login-mobile');
    await context.addCookies([saved]);
    await page.reload();
    await page.waitForSelector('#token');
    assert(!(await cookie()), 'the old cookie was not invalidated');
    await page.fill('#token', token);
    await page.click('#access button');
    await page.waitForSelector('#logout');
    assert(await cookie());
    const [existing, viewer] = await page.evaluate(async () => {
      const grant = {
        name: 'Existing QA',
        role: 'operator',
        nodes: ['alpha', 'beta'],
        domains: ['api.alpha.example'],
        upstream_policy: 'existing',
      };
      return [
        (await request('keys', grant)).token,
        (await request('keys', { ...grant, name: 'Viewer QA', role: 'viewer' })).token,
      ];
    });
    await page.click('#logout');
    await page.waitForSelector('#token');
    console.log('browser · automatic sign-in, reload, Chromium restart, logout, rejected old session · OK');
    await page.fill('#token', existing);
    await page.click('#access button');
    await page.waitForSelector('#logout');
    await go('routes');
    await page.locator('#rows .row').first().click();
    assert(!(await page.isVisible('#new')));
    assert.equal(await page.locator('.addRule').count(), 0);
    for (const field of ['host', 'aliases', 'path', 'targets']) {
      assert(await page.locator('#editForm [name=' + field + ']').evaluate((el) => el.readOnly));
    }
    await page.fill('#editForm [name=timeout_secs]', '92');
    await page.click('#save');
    await page.waitForSelector('#drawer', { state: 'hidden' });
    await rollbackLatest();
    await go('routes');
    await page.selectOption('#peer', 'beta');
    await page.locator('#empty').getByText('当前授权范围内没有路由').waitFor();
    await page.reload();
    await page.waitForSelector('#logout');
    assert(await cookie());
    await page.click('#logout');
    await page.waitForSelector('#token');
    await page.fill('#token', viewer);
    await page.click('#access button');
    await page.locator('#rows .row').first().click();
    assert.equal(await page.locator('.addRule').count(), 0);
    assert(!(await page.isVisible('#new')));
    assert(await page.isDisabled('#editForm [name=host]'));
    assert.deepEqual(problems, []);
    console.log('browser · desktop/mobile, key lifecycle, edit, rollback, nodes, access log diff · OK');
  } catch (e) {
    console.error(
      'view',
      new URL(page.url()).hash,
      'errors',
      problems,
      await page.locator('.error:visible').allTextContents(),
      await page.locator('#toast').textContent(),
    );
    if (!(await page.isVisible('#agentPrompt'))) await shot('failure');
    throw e;
  } finally {
    await context?.close();
  }
})().catch((e) => {
  console.error(e.message);
  process.exitCode = 1;
});
