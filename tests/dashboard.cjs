// Run with Node and Playwright. All Tauri calls use in-memory fixtures.
const assert = require('node:assert/strict');
const path = require('node:path');
const { pathToFileURL } = require('node:url');
const { test } = require('node:test');
const playwright = require('playwright');

test('SSH confirmation, recovery, and connection dashboard', async (t) => {
  const engine = process.env.BROWSER || 'webkit';
  const browser = await playwright[engine].launch({ executablePath: process.env.BROWSER_PATH });
  t.after(() => browser.close());
  const page = await browser.newPage({ viewport: { width: 1120, height: 760 } });
  page.setDefaultTimeout(4000);
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.addInitScript(() => {
    window.setInterval = () => 0; // Drive each poll explicitly.
    window.fixture = {
      host: {
        id: 'dev', name: '开发机', host: '127.0.0.1', username: 'dev', port: 22,
        remote_port: 18080, local_proxy: { kind: 'socks5', host: '127.0.0.1', port: 7890 },
        proxy_tests: [{ id: 'qa', name: '测试 "QA"', icon: 'Q', url: 'https://example.test' }],
        applied_changes: [],
      },
      status: 'stopped', traffic: { streams: [], samples: [] },
    };
    window.__TAURI__ = { core: { invoke: async command => {
      if (command === 'list_hosts') return [structuredClone(window.fixture)];
      if (command === 'start_tunnel') {
        window.fixture.status = 'connecting';
        window.fixture.error = null;
      } else if (command === 'stop_tunnel') window.fixture.status = 'stopped';
      else throw Error('unexpected command ' + command);
    } } };
  });
  await page.goto(pathToFileURL(path.resolve(__dirname, '../web/index.html')).href);
  const poll = changes => page.evaluate(async changes => {
    Object.assign(window.fixture, changes);
    await refresh();
  }, changes);
  const text = selector => page.locator(selector).textContent();

  await page.click('[data-action="tunnel"]');
  assert.match(await text('#message-text'), /等待/);
  assert.ok(await page.isDisabled('[data-action="shell"]'));
  await poll({ status: 'stopped', error: '转发失败' });
  assert.match(await text('#message-text'), /转发失败/);
  assert.ok(await page.isVisible('.toast.error'));
  await page.click('.host-summary');
  await page.click('#start');
  assert.match(await text('#message-text'), /等待/);
  assert.ok(await page.isDisabled('#apply-shell'));
  await poll({ status: 'connected', connected_at: Math.floor(Date.now() / 1000) });
  assert.match(await text('#message-text'), /已开启/);
  assert.ok(await page.isEnabled('#apply-shell'));
  assert.ok(await page.isEnabled('[data-action="shell"]'));
  await page.click('#stop');
  await page.click('#start');
  await page.click('#stop');
  await poll({ status: 'connected' });
  assert.doesNotMatch(await text('#message-text'), /已开启/);

  await page.click('[data-tab="connections"]');
  assert.equal(await text('#breadcrumb'), '连接');
  await poll({ traffic: { error: '连接本地代理失败 "A"', streams: [10, 20], samples: [] } });
  assert.match(await text('.connection-issue'), /连接本地代理失败 "A"/);
  assert.equal(await page.getAttribute('.connection-status', 'title'), '连接本地代理失败 "A"');
  await page.focus('[data-stream-id="20"]');
  await poll({ traffic: { up: 1536, streams: [20, 30], samples: [{ up: 256, down: 512 }] } });
  assert.equal(await page.locator('.connection-issue').count(), 0);
  assert.equal(await page.evaluate(() => document.activeElement.dataset.streamId), '20');
  assert.match(await text('.connection-proxy'), /1.50 KB/);
  assert.equal(await page.locator('[data-stream-id="10"]').count(), 0);

  await page.click('[data-action="edit"]');
  assert.equal(await page.inputValue('.proxy-test-name'), '测试 "QA"');
  await page.fill('#name', '草稿');
  await page.click('[data-tab="docker"]');
  await page.click('#confirm-dialog [value="cancel"]');
  assert.equal(await page.inputValue('#name'), '草稿');
  await page.click('[data-tab="docker"]');
  await page.click('#confirm-action');
  await page.waitForSelector('#tab-docker:visible');
  assert.equal(await page.inputValue('#name'), '开发机');
  assert.ok(await page.isEnabled('#generate-docker'));
  await page.click('[data-tab="operations"]');
  await page.evaluate(() => { window.fixture.host.applied_changes = [{target: 'shell', pending: true}]; });
  await poll({ status: 'stopped' });
  assert.match(await text('#shell-status'), /待确认/);
  assert.ok(await page.isEnabled('#remove-shell'));
  assert.ok(await page.isEnabled('[data-action="shell"]'));
  assert.deepEqual(errors, []);
});
