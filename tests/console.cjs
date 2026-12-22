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
    await page
      .locator(['routes', 'config'].includes(hash) ? '#' + hash : '#panel > *')
      .first()
      .waitFor();
    await fit();
  }
  async function shot(id, area = page) {
    if (process.env.SCREENSHOTS) {
      await area.screenshot({ path: process.env.SCREENSHOTS + '/' + id + '.png', animations: 'disabled' });
    }
  }
  async function rollbackLatest() {
    await go('deployments');
    await page.getByRole('button', { name: '详情' }).first().click();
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
    await rollbackLatest();
    await go('config');
    await page.waitForFunction((src) => document.getElementById('raw').value === src, original);
  }
  try {
    await openBrowser();
    await page.waitForSelector('#remember');
    assert(await page.isChecked('#remember'));
    await shot('login');
    await page.fill('#token', 'invalid');
    await page.click('#access button');
    await page.waitForSelector('#authError:not(:empty)');
    assert(!(await cookie()));
    await page.fill('#token', token);
    await page.click('#access button');
    await page.waitForSelector('#panel tbody tr');
    const saved = await cookie();
    assert(saved && saved.httpOnly && saved.secure && saved.sameSite === 'Strict');
    assert(saved.value !== token && saved.expires > Date.now() / 1000 + 29 * 86400);
    const storage = await page.evaluate(() =>
      JSON.stringify([localStorage, sessionStorage, document.cookie]),
    );
    assert(!storage.includes(token) && !storage.includes(saved.value));
    await page.reload();
    await page.waitForSelector('#panel tbody tr');
    const loads = await page.evaluate(() =>
      performance.getEntriesByName(location.origin + '/api/nodes').length,
    );
    assert.equal(loads, 1, 'initial overview should load the node list once');
    await context.close();
    await openBrowser();
    await page.waitForSelector('#panel tbody tr');
    assert(!(await page.isVisible('#auth')));
    assert.equal(await page.locator('#panel tbody tr').count(), 3);
    await shot('overview');
    if (process.env.SCREENSHOTS) {
      await page.click('#theme');
      await shot('overview-dark');
      await page.click('#theme');
    }
    await go('nodes');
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
    await go('keys');
    await page.click('#createKey');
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
    await page.click('#keyForm .primary');
    await page.waitForSelector('#secret');
    const operator = await page.inputValue('#secret');
    assert(operator.startsWith('xio_'));
    await page.click('#issued .primary');
    await page.locator('#panel').getByText('智能授权').waitFor();
    await page.click('#logout');
    await page.waitForSelector('#remember');
    await page.uncheck('#remember');
    await page.fill('#token', operator);
    await page.click('#access button');
    await page.waitForSelector('#logout');
    await go('routes');
    async function submitRoute(prefix) {
      await page.click(prefix ? '#new' : '.addRule');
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
    await page.getByRole('button', { name: '审核' }).click();
    await page.locator('#diff').getByText(/仅通过静态检查/).waitFor();
    assert(!(await page.isVisible('#changeTools .primary')));
    await page.click('#changeTools .plain');
    await page.click('#logout');
    await page.waitForSelector('#remember');
    await page.check('#remember');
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
    await page.getByRole('button', { name: '撤销' }).click();
    await page.click('#confirmOk');
    await page.locator('#panel').getByText('已撤销').waitFor();
    await go('events');
    await go('routes');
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
    await page.waitForSelector('#remember');
    assert(!(await cookie()));
    await fit();
    await shot('login-mobile');
    await context.addCookies([saved]);
    await page.reload();
    await page.waitForSelector('#remember');
    assert(!(await cookie()), 'the old cookie was not invalidated');
    await page.uncheck('#remember');
    await page.fill('#token', token);
    await page.click('#access button');
    await page.waitForSelector('#logout');
    assert(!(await cookie()));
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
    await page.reload();
    await page.waitForSelector('#remember');
    console.log('browser · reload, Chromium restart, logout, rejected old session, opt-out · OK');
    await page.uncheck('#remember');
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
    await page.waitForSelector('#remember');
    await page.uncheck('#remember');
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
    if (!(await page.isVisible('#secret'))) await shot('failure');
    throw e;
  } finally {
    await context?.close();
  }
})().catch((e) => {
  console.error(e.message);
  process.exitCode = 1;
});
