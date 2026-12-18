const assert = require('node:assert/strict');
const path = require('node:path');
const { pathToFileURL } = require('node:url');
const { test } = require('node:test');
const playwright = require('playwright');

test('mirror scans, custom library, preview, cancellation, rollback and host isolation', async t => {
  const browser = await playwright[process.env.BROWSER || 'webkit'].launch({executablePath: process.env.BROWSER_PATH});
  t.after(() => browser.close());
  const page = await browser.newPage({viewport: {width: 1120, height: 760}});
  page.setDefaultTimeout(4500);
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.addInitScript(() => {
    window.setInterval = () => 0;
    window.calls = [];
    Object.defineProperty(navigator, 'clipboard', {value:{writeText: async text => {window.copied = text;}}});
    const hosts = ['dev', 'lab'].map(id => ({host: {
      id, name:id, host:id + '.example.org', username:'dev', port:22, remote_port:18080,
      local_proxy:{kind:'http',host:'127.0.0.1',port:7890}, applied_changes:[], proxy_tests:[],
    }, status:'stopped'}));
    let managed = false;
    const report = (tool, venv) => ({
      current:tool === 'apt' ? 'https://deb.debian.org/debian' : 'https://pypi.org/simple',
      candidates:['官方源','清华大学','中国科学技术大学','阿里云'].map((name,i) => ({name,url:'https://mirror' + i + '.org/' + tool})),
      layers:[['source','https://example.org/'], ['environment', '<script>bad()</script>']],
      history:managed ? [{event:'已验证',time:1700000000}] : [], managed, pending:false,
      issues:tool === 'apt' ? [] : ['PIP_INDEX_URL 可能覆盖文件设置'], repo:tool,
      scope:tool === 'apt' ? '/etc/apt' : (venv || '/home/dev/.config/pip') + '/pip.conf',
    });
    window.__TAURI__ = {core:{invoke: async (command, args) => {
      if (command === 'list_hosts') return structuredClone(hosts);
      if (command === 'test_ssh') { window.sshChecked = args.id; return 'SSH 连接成功'; }
      if (command !== 'mirror_operation') throw Error(command);
      const r = args.request;
      window.calls.push(structuredClone(args));
      if (r.action === 'scan') {
        if (window.sshDown) throw 'SSH 命令超时';
        const apt = report('apt');
        if (window.recovery) {
          apt.recovery = {kind:window.recovery, path:'/etc/apt/sources.list', expected:'d'.repeat(64), backup:'/var/lib/proxygo/mirrors/apt/backup'};
          apt.managed = window.recovery !== 'owner';
          apt.pending = window.recovery === 'pending';
          apt.blocked = apt.pending ? '' : '禁止覆盖';
        }
        return {info:{system:'Debian 12',arch:'amd64',suite:'bookworm'},apt,pip:report('pip',r.venv)};
      }
      if (r.action === 'test') return {results:r.urls.map((url,i) => i === 2 ? {url,error:'HTTP 404'} : {url,ms:30+i,kbps:560})};
      if (r.action === 'preview' && r.mode === 'reset') {
        if (window.blocked && r.tool === 'apt') throw '配置归属冲突';
        if (window.blocked) return {message:'无需更改', changes:[]};
        return r.tool === 'apt'
          ? {changes:['/etc/apt/sources.list · 切回官方地址'], warnings:['已保留其他仓库 example.org'], url:'https://deb.debian.org/debian', token:'a'.repeat(64)}
          : {changes:[r.venv + '/pip.conf · 移除 global.index-url'], url:'https://pypi.org/simple', token:'b'.repeat(64)};
      }
      if (r.action === 'preview') return {changes:['sources.list · 修改 ' + r.url],token:'a'.repeat(64)};
      if (r.action === 'apply') {
        if (!r.token) throw Error('missing preview');
        if (window.fail || (window.failPip && r.tool === 'pip')) throw '已回滚本次文件修改';
        managed = r.mode !== 'restore';
        return {managed, message:'验证成功'};
      }
      if (r.action === 'manual') {
        if (window.holdCopy) await new Promise(resolve => { window.finishCopy = resolve; });
        return {command:'sudo command'};
      }
      throw Error('unexpected action');
    }}};
  });
  await page.goto(pathToFileURL(path.resolve(__dirname, '../web/index.html')).href);
  const act = name => page.locator('[data-act="' + name + '"]').first().click();
  const tab = page.locator('[data-tab="mirrors"]');
  assert.ok(await tab.isDisabled());
  await page.locator('[data-action="edit"]').first().click();
  await tab.click();
  assert.equal(await page.evaluate(() => window.calls.length), 0);
  await page.evaluate(() => { window.holdCopy = true; });
  await act('reset');
  await page.click('#mirror-manual');
  await page.waitForFunction(() => !!window.finishCopy);
  assert.ok(await page.isDisabled('#mirror-confirm'));
  await page.click('#mirror-dialog [value="cancel"]');
  await act('reset');
  await page.waitForSelector('#mirror-dialog[open]');
  await page.evaluate(() => { window.holdCopy = false; window.finishCopy(); });
  assert.ok(await page.isVisible('#mirror-dialog[open]'));
  assert.ok(await page.isEnabled('#mirror-manual'));
  assert.equal(await page.evaluate(() => window.copied), undefined);
  await page.click('#mirror-dialog [value="cancel"]');
  assert.ok(await page.evaluate(() => window.calls.every(c => ['preview', 'manual'].includes(c.request.action))));
  await page.click('#mirror-scan');
  await page.waitForSelector('.mirror-candidate');
  assert.equal(await page.locator('.mirror-candidate').count(), 4);
  await act('test');
  await page.waitForSelector('text=HTTP 404');
  assert.match(await page.textContent('#mirror-body'), /推荐/);
  await act('recommend');
  assert.ok(await page.isChecked('#mirror-option-0'));
  if (process.env.MIRROR_SCREEN) await page.screenshot({path:process.env.MIRROR_SCREEN});
  await page.setViewportSize({width:900,height:620});
  assert.equal(await page.evaluate(() => {
    const bar = document.querySelector('#dashboard').getBoundingClientRect();
    const actions = document.querySelector('.topbar-actions').getBoundingClientRect();
    return bar.right <= actions.left && document.getElementById('workspace').scrollWidth <= document.getElementById('workspace').clientWidth;
  }),true);
  await act('add');
  await page.fill('#mirror-name','内网源');
  await page.fill('#mirror-url','https://internal.example.org/debian');
  await page.click('#mirror-confirm');
  await page.waitForSelector('text=内网源');
  await page.locator('.mirror-candidate').last().locator('[data-act=star]').click();
  assert.match(await page.locator('.mirror-candidate').first().textContent(),/内网源/);
  await act('set');
  await page.waitForSelector('#mirror-dialog[open]');
  assert.match(await page.textContent('#mirror-dialog-fields'),/internal.example.org/);
  await page.click('#mirror-dialog [value="cancel"]');
  assert.ok(!await page.evaluate(() => window.calls.some(c => c.request.action === 'apply')));
  await act('set');
  await page.click('#mirror-manual');
  await page.waitForFunction(() => window.copied === 'sudo command');
  await act('set');
  await page.click('#mirror-confirm');
  await page.waitForSelector('text=验证成功');
  assert.ok(await page.isEnabled('[data-act=restore]'));
  await act('restore');
  await page.click('#mirror-confirm');
  await page.waitForFunction(() => document.querySelector('[data-act=restore]')?.disabled);
  await act('official');
  await page.waitForSelector('#mirror-dialog[open]');
  assert.match(await page.textContent('#mirror-dialog-fields'),/mirror0.org/);
  await page.click('#mirror-dialog [value="cancel"]');
  await page.click('[data-tool=pip]');
  assert.match(await page.textContent('#mirror-body'), /PIP_INDEX_URL/);
  await act('scope');
  await page.fill('#mirror-venv', '/srv/proj/.venv');
  await page.click('#mirror-confirm');
  await page.getByText('/srv/proj/.venv/pip.conf').waitFor();
  await act('temporary');
  assert.match(await page.evaluate(() => window.copied), /\/srv\/proj\/\.venv\/bin\/python/);
  await page.click('[data-tool=apt]');
  await act('reset');
  await page.waitForSelector('#mirror-dialog[open]');
  assert.match(await page.textContent('#mirror-dialog-note'), /恢复默认/);
  assert.match(await page.textContent('#mirror-dialog-note'), /第三方仓库/);
  assert.equal(await page.locator('[data-reset]:checked').count(),2);
  assert.match(await page.textContent('#mirror-dialog-fields'), /已保留其他仓库/);
  assert.match(await page.textContent('#mirror-dialog-fields'), /\/srv\/proj\/\.venv\/pip.conf/);
  assert.ok(await page.evaluate(() => {
    const modal = document.querySelector('#mirror-dialog');
    return modal.scrollWidth <= modal.clientWidth && document.querySelector('#mirror-confirm').getBoundingClientRect().bottom <= innerHeight;
  }));
  if (process.env.RESET_SCREEN) await page.screenshot({path:process.env.RESET_SCREEN});
  await page.click('#mirror-dialog [value="cancel"]');
  const resets = () => page.evaluate(() => window.calls.filter(c => c.request.mode === 'reset' && c.request.action === 'apply').map(c => c.request));
  assert.deepEqual(await resets(), []);
  await act('reset');
  await page.uncheck('[data-reset=apt]');
  assert.ok(await page.isHidden('#mirror-manual'));
  await page.uncheck('[data-reset=pip]');
  assert.ok(await page.isDisabled('#mirror-confirm'));
  await page.check('[data-reset=pip]');
  await page.click('#mirror-confirm');
  await page.waitForSelector('#mirror-status:has-text("pip · 验证成功")');
  assert.deepEqual((await resets()).map(r => [r.tool,r.venv,r.token]), [['pip','/srv/proj/.venv','b'.repeat(64)]]);
  await page.evaluate(() => {window.failPip=true;});
  await act('reset');
  await page.click('#mirror-confirm');
  await page.waitForSelector('#mirror-status.error');
  assert.match(await page.textContent('#mirror-status'), /APT · 验证成功.*pip · 已回滚/);
  assert.deepEqual((await resets()).slice(1).map(r => [r.tool,r.venv,r.token,r.url]), [
    ['apt','','a'.repeat(64),''], ['pip','/srv/proj/.venv','b'.repeat(64),''],
  ]);
  await page.evaluate(() => {window.blocked=true;});
  await act('reset');
  await page.waitForSelector('#mirror-dialog[open]');
  assert.ok(await page.isHidden('#mirror-confirm'));
  assert.ok(await page.isHidden('#mirror-manual'));
  assert.match(await page.textContent('#mirror-dialog-fields'), /归属冲突/);
  assert.match(await page.textContent('#mirror-dialog-fields'), /无需更改/);
  await page.click('#mirror-dialog [value="cancel"]');
  assert.equal((await resets()).length,3);
  await page.evaluate(() => { window.fail = true; });
  await act('clean');
  await page.click('#mirror-confirm');
  await page.waitForSelector('#mirror-status.error');
  assert.match(await page.textContent('#mirror-status'), /已回滚/);
  const writes = () => page.evaluate(() => window.calls.filter(c => c.request.action === 'apply').length);
  const before = await writes();
  await page.evaluate(() => {window.recovery='owner';});
  await page.click('#mirror-scan');
  await act('handoff');
  assert.match(await page.evaluate(() => window.copied), /原设备.*APT/);
  assert.ok(await page.isDisabled('[data-act=set]'));
  for (const kind of ['modified', 'backup']) {
    await page.evaluate(kind => { window.recovery = kind; }, kind);
    await act('rescan');
    assert.ok(await page.isDisabled('[data-act=restore]'));
    await act('inspect');
    assert.match(await page.textContent('#mirror-dialog-fields'), /SHA-256/);
    await page.click('#mirror-confirm');
    const path = kind === 'backup' ? '/var/lib/proxygo/mirrors/apt/backup' : '/etc/apt/sources.list';
    await page.waitForFunction(path => window.copied === path, path);
  }
  await page.evaluate(() => {window.sshDown=true;});
  await page.click('#mirror-scan');
  await page.waitForSelector('#mirror-reconnect:visible');
  await page.evaluate(() => {window.sshDown=false;window.recovery='pending';});
  await page.click('#mirror-reconnect-button');
  await page.waitForSelector('.mirror-recovery [data-act=restore]:visible');
  assert.equal(await page.evaluate(() => window.sshChecked), 'dev');
  assert.ok(await page.isDisabled('[data-act=clean]'));
  assert.ok(await page.isHidden('#mirror-reconnect'));
  if (process.env.RECOVERY_SCREEN) await page.screenshot({path:'target/recovery-021.png'});
  await act('restore');
  await page.waitForSelector('#mirror-dialog[open]');
  assert.match(await page.textContent('#mirror-dialog-title'), /恢复原配置/);
  await page.click('#mirror-dialog [value="cancel"]');
  assert.equal(await writes(),before);
  await page.locator('[data-action="edit"]').last().click();
  await tab.click();
  assert.equal(await page.locator('.mirror-candidate').count(), 0);
  assert.deepEqual(errors, []);
});
