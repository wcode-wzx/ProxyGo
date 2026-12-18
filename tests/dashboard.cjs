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
    Object.defineProperty(navigator, 'clipboard', {value: {writeText: async text => { window.copied = text; }}});
    window.fixture = {
      host: {
        id: 'dev', name: '开发机', host: '127.0.0.1', username: 'dev', port: 22,
        remote_port: 18080, local_proxy: { kind: 'socks5', host: '127.0.0.1', port: 7890 },
        proxy_tests: [{ id: 'qa', name: '测试 "QA"', icon: 'Q', url: 'https://example.test' }],
        applied_changes: [],
      },
      status: 'stopped', traffic: { streams: [], samples: [] },
    };
    window.autostart = false;
    window.portChecks = 0;
    window.__TAURI__ = { core: { invoke: async (command, args) => {
      if (command === 'startup_settings') return {autostart: window.autostart, tray: true};
      if (command === 'set_autostart') {
        if (window.lockedStartup) throw '登录项不可写';
        window.autostart = args.enabled;
        return {autostart: window.autostart, tray: true};
      }
      if (command === 'check_remote_port') {
        window.portChecks++;
        const port = args.host.remote_port;
        return {port, state: 'busy', suggestion: port + 1, verified: true};
      }
      if (command === 'save_host') {
        window.fixture.host = structuredClone(args.host);
        window.fixture.error = null;
        window.fixture.forward_failed = false;
        return;
      }
      if (command === 'list_hosts') return [structuredClone(window.fixture)];
      if (command === 'start_tunnel') {
        window.fixture.forward_failed = false;
        window.fixture.status = 'connecting';
        window.fixture.error = null;
      } else if (command === 'stop_tunnel') window.fixture.status = 'stopped';
      else if (command === 'apply_shell') {
        if (window.shellConflict) throw 'Shell 配置冲突：其他设备已为此账号配置代理。';
        window.fixture.host.applied_changes = [{target: 'shell', owner_id: 'device'}];
      } else if (command === 'remove_shell') {
        window.fixture.host.applied_changes = [];
        return '已移除 Shell 配置';
      }
      else throw Error('unexpected command ' + command);
    } } };
  });
  await page.goto(pathToFileURL(path.resolve(__dirname, '../web/index.html')).href);
  const poll = changes => page.evaluate(async changes => {
    Object.assign(window.fixture, changes);
    await refresh();
  }, changes);
  const text = selector => page.locator(selector).textContent();

  await page.click('#open-startup');
  assert.match(await text('#tray-status'), /后台继续运行/);
  assert.match(await text('#startup-hosts'), /暂未选择/);
  assert.ok(!await page.isChecked('#autostart'));
  await page.click('label:has(#autostart)');
  assert.ok(await page.isChecked('#autostart'));
  await page.evaluate(() => { window.lockedStartup = true; });
  await page.click('label:has(#autostart)');
  await page.waitForSelector('#startup-error:visible');
  assert.ok(await page.isChecked('#autostart'));
  assert.match(await text('#startup-error'), /不可写/);
  await page.click('#close-startup');
  await page.click('[data-action="edit"]');
  assert.ok(!await page.isChecked('#auto-connect'));
  await page.click('label:has(#auto-connect)');
  await page.click('#check-port');
  await page.waitForSelector('#port-report:visible');
  assert.match(await text('#port-report'), /18080.*占用.*18081/);
  assert.equal(await page.inputValue('#remote-port'), '18080');
  await page.fill('#remote-port', '19000');
  assert.ok(await page.isHidden('#port-report'));
  await page.click('#check-port');
  await page.click('#port-report button');
  assert.equal(await page.inputValue('#remote-port'), '19001');
  assert.equal(await page.evaluate(() => window.fixture.host.remote_port), 18080);
  await page.fill('#remote-port', '18080');
  await page.click('#save-host');
  await page.waitForFunction(() => window.fixture.host.auto_connect);
  await page.click('#open-startup');
  assert.match(await text('#startup-hosts'), /开发机/);
  await page.click('#close-startup');
  await page.click('[data-tab="operations"]');
  await poll({status: 'stopped', error: 'remote port forwarding failed', forward_failed: true});
  await page.waitForSelector('#tunnel-port-report button:visible');
  await poll({});
  assert.equal(await page.evaluate(() => window.portChecks), 3);
  assert.match(await text('#tunnel-port-report'), /18081/);
  await page.click('[data-action="tunnel"]');
  assert.ok(await page.isHidden('#tunnel-port-report'));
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
  assert.ok(await page.isVisible('#shell-usage'));
  assert.match(await text('#shell-usage'), /新终端.*自动加载 .*\.bashrc.*直接执行 pg/);
  assert.match(await text('#shell-usage'), /已有终端.*先执行一次 source ~\/\.bashrc/);
  assert.ok(await page.isHidden('#copy-activate'));
  await page.evaluate(() => { window.shellConflict = true; });
  await page.click('#apply-shell');
  await page.waitForSelector('#confirm-dialog:visible');
  assert.match(await text('#confirm-title'), /配置冲突/);
  assert.match(await text('#confirm-detail'), /其他设备/);
  assert.equal(await text('#confirm-action'), '复制环境变量');
  await page.click('#confirm-action');
  await page.waitForFunction(() => window.copied?.includes('socks5h://127.0.0.1:18080'));
  assert.ok(await page.isEnabled('#apply-shell'));
  assert.ok(await page.isDisabled('#remove-shell'));

  await page.evaluate(() => { window.shellConflict = false; });
  await page.click('#apply-shell');
  await page.waitForSelector('#remove-shell:enabled');
  assert.match(await text('#shell-status'), /命令已安装/);
  assert.match(await text('#message-text'), /新终端.*pg.*upg.*已有终端.*一次 source ~\/\.bashrc/);
  assert.ok(await page.isVisible('#shell-usage'));
  assert.match(await text('.shell-usage'), /proxygo.*pg.*unproxygo.*upg/);
  assert.match(await text('.shell-usage'), /source ~\/.bashrc/);
  assert.ok(await page.isDisabled('#apply-shell'));
  await page.click('#copy-activate');
  assert.equal(await page.evaluate(() => window.copied), 'source ~/.bashrc && pg');
  await poll({status: 'stopped', error: 'remote port forwarding failed', forward_failed: true});
  assert.ok(await page.isDisabled('#copy-activate'));
  assert.match(await text('#tunnel-port-report'), /先移除/);
  assert.ok(await page.isHidden('#tunnel-port-report button'));
  await poll({status: 'connected', error: null, forward_failed: false});
  await page.click('#remove-shell');
  await page.click('#confirm-action');
  await page.waitForSelector('#apply-shell:enabled');
  await page.evaluate(() => { window.fixture.host.applied_changes = [{target: 'shell'}]; });
  await poll({ status: 'connected' });
  assert.match(await text('#apply-shell'), /升级/);
  assert.ok(await page.isHidden('#shell-usage'));
  await page.click('#apply-shell');
  assert.match(await text('#confirm-detail'), /旧版自动代理/);
  await page.click('#confirm-dialog [value="cancel"]');
  assert.match(await text('#shell-status'), /旧版/);
  await page.click('#apply-shell');
  await page.click('#confirm-action');
  await page.waitForFunction(() => document.querySelector('#shell-status').textContent.includes('命令已安装'));
  assert.match(await text('#message-text'), /重新登录服务器/);
  assert.ok(await page.isVisible('#shell-usage'));
  await page.evaluate(() => { window.fixture.host.applied_changes = [{target: 'shell', pending: true}]; });
  await poll({ status: 'stopped' });
  assert.match(await text('#shell-status'), /待确认/);
  assert.ok(await page.isHidden('#shell-usage'));
  assert.ok(await page.isEnabled('#remove-shell'));
  assert.ok(await page.isEnabled('[data-action="shell"]'));
  assert.ok(await page.isHidden('#apply-shell'));
  assert.match(await text('#remove-shell'), /核对并移除/);
  await page.click('#remove-shell');
  assert.match(await text('#confirm-detail'), /仅移除本机标记完整的配置块/);
  await page.click('#confirm-dialog [value="cancel"]');
  assert.equal(await page.evaluate(() => window.fixture.host.applied_changes[0].pending), true);
  assert.deepEqual(errors, []);
});
