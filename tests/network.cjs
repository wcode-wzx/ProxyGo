const assert = require('node:assert/strict');
const path = require('node:path');
const {pathToFileURL} = require('node:url');
const {test} = require('node:test');
const playwright = require('playwright');

test('health, template persistence, preview and independent multi-host application', async t => {
  const browser = await playwright[process.env.BROWSER || 'webkit'].launch({executablePath: process.env.BROWSER_PATH});
  t.after(() => browser.close());
  const page = await browser.newPage({viewport: {width:1120, height:760}});
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  page.setDefaultTimeout(5000);
  await page.addInitScript(() => {
    window.calls = [];
    window.setInterval = () => 0;
    Object.defineProperty(navigator, 'clipboard', {value:{writeText:async text => {window.copy = text;}}});
    const fixtures = ['dev','lab'].map(id => ({status:'stopped', host:{
      id, name:id === 'dev' ? '研发服务器' : '测试服务器', username:'developer', host:id+'.example.org', port:22,
      remote_port:18080, local_proxy:{kind:'http',host:'127.0.0.1',port:7890}, applied_changes:[],
      proxy_tests:[{id:'google',name:'搜索',icon:'G',url:'https://www.google.com/generate_204'},
        {id:'github',name:'GitHub',icon:'H',url:'https://github.com'}],
    }}));
    const data = tool => ({
      candidates:['官方源','清华大学','中国科学技术大学','阿里云'].map((name,i) => ({name,url:'https://mirror'+i+'.org/'+tool})),
      issues:tool === 'pip' ? ['PIP_INDEX_URL 可能覆盖文件设置'] : [],
      layers:[], origins:tool === 'pip' ? [{file:'/home/dev/.bashrc',line:13,key:'PIP_INDEX_URL'}] : [],
      overrides:tool === 'pip' ? ['PIP_INDEX_URL','UNSAFE; echo oops'] : [],
      history:[], current:'https://mirror0.org/'+tool, repo:tool, scope:'/'+tool, managed:false,
    });
    window.__TAURI__ = {core:{invoke: async (command,args) => {
      if (command === 'list_hosts') {
        fixtures[0].status = window.tunnel ? 'connected' : 'stopped';
        fixtures[0].connected_at = window.tunnel ? window.startedAt || 1 : null;
        return structuredClone(fixtures);
      }
      if (command === 'save_host') {
        fixtures.push({host: structuredClone(args.host), status:'stopped'});
        return;
      }
      if (command === 'test_proxy_target') {
        (window.quickCalls ||= []).push(structuredClone(args));
        if (window.waitQuick) await new Promise(resolve => {window.finishQuick = resolve;});
        return {ms:args.targetId === 'google' ? 99 : 111};
      }
      if (command !== 'mirror_operation') throw Error(command);
      window.calls.push(structuredClone(args));
      const {id, request:r} = args;
      const info = {system:'Debian 13',arch:'amd64',suite:'trixie'};
      if (r.action === 'scan') return {info,apt:data('apt'),pip:data('pip')};
      if (r.action === 'health') {
        if (window.hold) await new Promise(resolve => {window.release = resolve;});
        const best = {...data('apt').candidates[2],ms:28,kbps:123};
        if (r.focus && window.retestError) throw 'SSH 命令超时';
        const rows = [
          {key:'apt',tool:'apt',name:'APT',direct:{ms:200,url:'https://mirror0.org/apt'},proxy:window.tunnel?{ms:80}:null,mirrors:[best],best,choice:'best'},
          {key:'1'.repeat(64),name:'GitHub',url:'https://github.com/',direct:{error:'连接超时'},proxy:window.tunnel?{ms:64}:null,mirrors:[],choice:window.tunnel?'proxy':null},
          {key:'2'.repeat(64),name:'Docker Hub',direct:{ms:300},proxy:window.tunnel?{ms:350}:null,mirrors:[],choice:'direct'},
          {key:'3'.repeat(64),name:'Hugging Face',direct:{error:'DNS 解析失败'},proxy:window.tunnel?{ms:200}:null,mirrors:[],choice:window.tunnel?'proxy':null},
          {key:'4'.repeat(64),name:'Google',url:'https://www.google.com/generate_204',direct:{error:'TLS 握手失败'},proxy:!window.tunnel?null:r.focus?
            {ms:777,firstError:'代理或 TLS 握手超时'}:{error:'等待响应超时',firstError:'代理连接超时'},mirrors:[],choice:window.tunnel && r.focus?'proxy':null},
        ];
        const health = {tunnel:!!window.tunnel,proxy:window.tunnel?'http://127.0.0.1:18080':'',
          rows:r.focus?rows.filter(item => item.key === r.focus):rows};
        return r.focus ? {health} : {info,apt:data('apt'),pip:data('pip'),health};
      }
      if (r.action === 'preflight') {
        const plans = Object.entries(r.policies).filter(([,p]) => p.provider !== 'skip').map(([tool]) => ({
          tool, url:'https://mirror1.org/'+tool, status:'ready', ms:21, source:'清华大学', scope:'/'+tool,
          changes:[id+' · 预览 '+tool], token:(id === 'dev'?'a':'b').repeat(64),
        }));
        return {info,plans};
      }
      if (r.action === 'apply') {
        if (window.fail && id === 'dev') throw '配置已变化，请重新预览';
        return {message:id+' 已验证 '+r.tool};
      }
      throw Error('unexpected ' + r.action);
    }}};
  });
  await page.goto(pathToFileURL(path.resolve(__dirname,'../web/index.html')).href);
  const net = action => page.locator('[data-net="'+action+'"]').first().click();
  const writes = () => page.evaluate(() => window.calls.filter(c => c.request.action === 'apply'));
  const view = name => page.click('[data-view="'+name+'"]');
  await page.locator('.host-summary').first().click();
  const quick = page.locator('[data-test-id=google]');
  assert.ok(await quick.locator('button').isDisabled());
  assert.equal(await page.locator('#test-proxy').count(),0);
  await page.evaluate(async () => {window.tunnel=true; await refresh();});
  await quick.locator('button').click();
  await quick.getByText('99 ms').waitFor();
  assert.deepEqual(await page.evaluate(() => window.quickCalls), [{id:'dev',targetId:'google'}]);
  await page.click('#open-health');
  assert.match(await page.textContent('.net-samples'), /搜索.*99 ms/s);
  await page.evaluate(async () => {window.tunnel=false; await refresh();});
  assert.ok(await page.isHidden('.net-samples'));
  assert.equal(await page.evaluate(() => window.calls.length),0);
  await net('run');
  await page.waitForSelector('.net-head');
  assert.match(await page.textContent('#mirror-body'),/隧道未连接/);
  const google = page.locator('.net-grid').filter({hasText:'Google'});
  const retest = () => page.getByRole('button',{name:'复测 Google'}).click();
  await page.evaluate(async () => {window.tunnel=true; await refresh();});
  assert.match(await page.textContent('.net-route'),/隧道已连接，可复测/);
  assert.equal(await page.locator('.net-expired').count(),5);
  assert.equal(await page.locator('[data-net=choose]').count(),0);
  await retest();
  await page.waitForSelector('text=重试成功');
  assert.match(await page.textContent('.net-route'),/127.0.0.1:18080/);
  assert.match(await page.textContent('#mirror-body'),/代理可达 1 \/ 1/);
  assert.equal(await page.locator('.net-expired').count(),4);
  assert.match(await page.locator('.net-grid').filter({hasText:'GitHub'}).textContent(),/未测试/);
  await net('run');
  await page.waitForSelector('text=已重试 1 次');
  assert.match(await google.textContent(), /等待响应超时/);
  assert.match(await page.textContent('#mirror-body'), /代理可达 4 \/ 5/);
  assert.match(await page.textContent('.net-route'), /无需执行 source 或 pg/);
  await page.evaluate(() => {window.retestError = true;});
  await retest();
  await page.waitForSelector('text=SSH 命令超时');
  assert.match(await google.textContent(), /等待响应超时/);
  await page.evaluate(() => {window.retestError = false;});
  await retest();
  await page.waitForSelector('text=重试成功');
  assert.match(await google.textContent(), /777 ms/);
  assert.match(await page.textContent('#mirror-body'), /代理可达 5 \/ 5/);
  assert.match(await page.locator('.net-grid').filter({hasText:'GitHub'}).textContent(),/64 ms/);
  const last = await page.evaluate(() => window.calls.at(-1));
  assert.equal(last.id, 'dev');
  assert.equal(last.request.focus, '4'.repeat(64));
  assert.equal(last.request.action, 'health');
  assert.equal(last.request.url, undefined);
  await page.click('[data-tab=operations]');
  assert.match(await quick.textContent(), /777 ms/);
  assert.match(await page.textContent('[data-test-id=github]'), /64 ms/);
  await quick.locator('button').click();
  await quick.getByText('99 ms').waitFor();
  await page.click('#open-health');
  assert.match(await google.textContent(), /99 ms/);
  assert.match(await google.textContent(), /TLS 握手失败/);
  await page.evaluate(async () => {window.tunnel=false; await refresh();});
  assert.match(await page.textContent('.net-route'),/当前隧道已断开/);
  await page.evaluate(async () => {window.tunnel=true; await refresh();});
  assert.match(await page.textContent('.net-stale'), /结果已过期/);
  assert.doesNotMatch(await page.textContent('#mirror-body'), /代理可达/);
  assert.equal(await page.locator('[data-net=choose]').count(),0);
  await page.click('[data-tab=operations]');
  assert.match(await quick.textContent(), /已过期/);
  await quick.locator('button').click();
  await quick.getByText('99 ms').waitFor();
  await page.click('#open-health');
  assert.match(await google.textContent(), /仅测代理/);
  assert.doesNotMatch(await google.textContent(), /TLS 握手失败/);
  await net('run');
  await page.waitForSelector('[data-net=choose]');
  await page.evaluate(async () => {window.startedAt = 2; await refresh();});
  assert.equal(await page.locator('.net-expired').count(),5);
  await page.evaluate(() => {window.hold = true;});
  await net('run');
  await page.waitForFunction(() => !!window.release);
  await page.evaluate(async () => {window.startedAt = 3; await refresh(); window.hold=false; window.release();});
  await page.waitForSelector('[data-net=run]:enabled');
  assert.equal(await page.locator('.net-expired').count(),5);
  await net('run');
  await page.waitForSelector('[data-net=choose]');
  await page.locator('.host-summary').last().click();
  await page.click('#open-health');
  assert.equal(await page.locator('.net-grid').count(),0);
  await page.locator('.host-summary').first().click();
  await page.click('#open-health');
  assert.match(await page.textContent('.net-stale'), /切换主机/);
  await page.getByRole('button',{name:'复测 APT'}).click();
  await page.waitForSelector('[data-net=choose]');
  assert.equal(await page.locator('.net-expired').count(),4);
  await net('run');
  await page.waitForSelector('.net-stale',{state:'detached'});
  await page.setViewportSize({width:900,height:620});
  assert.ok(await page.isHidden('.net-head'));
  assert.ok(await google.locator('.net-label').first().isVisible());
  assert.equal(await google.evaluate(el => getComputedStyle(el).fontSize), '13px');
  assert.ok(await page.evaluate(() => [...document.querySelectorAll('.net-grid, #workspace')].every(el => el.scrollWidth <= el.clientWidth)));
  if (process.env.NET_SCREEN) {
    await page.evaluate(() => {document.getElementById('workspace').scrollTop = 0;});
    await page.screenshot({path:'target/health-narrow.png'});
  }
  await page.setViewportSize({width:1120,height:760});
  assert.ok(await page.isVisible('.net-head'));
  assert.ok(await google.locator('.net-label').first().isHidden());
  await page.click('[data-tab=operations]');
  await page.evaluate(() => { window.waitQuick = true; window.quickCalls = []; });
  await page.click('#test-all-proxy');
  await page.waitForFunction(() => !!window.finishQuick);
  await page.evaluate(async () => { window.startedAt = 4; await refresh(); window.finishQuick(); });
  await page.waitForSelector('#test-all-proxy:enabled');
  assert.equal(await page.evaluate(() => window.quickCalls.length),1);
  assert.match(await quick.textContent(), /已过期/);
  await page.click('#open-health');
  await net('run');
  await page.waitForSelector('[data-net=choose]');
  if (process.env.NET_SCREEN) await page.locator('#mirror-body').screenshot({path:'target/health-screen.png'});
  await net('choose');
  assert.ok(await page.isChecked('#mirror-option-2'));
  assert.equal((await writes()).length,0);
  await view('health');
  await net('inspect');
  assert.match(await page.textContent('#mirror-body'),/\.bashrc · 第 13 行/);
  await page.click('[data-act=unset]');
  assert.equal(await page.evaluate(() => window.copy),'unset PIP_INDEX_URL');
  await page.click('#close-message');
  await view('templates');
  await page.selectOption('#tpl-pip',{label:'保持原状'});
  await net('save');
  await page.fill('#template-name','研发默认');
  await page.click('#mirror-confirm');
  await page.waitForSelector('text=已在本机保存',{state:'visible'});
  await page.reload();
  await page.locator('[data-action=edit]').first().click();
  await page.click('[data-tab=mirrors]');
  await view('templates');
  await page.selectOption('#template-list',{label:'研发默认'});
  assert.equal(await page.locator('#tpl-pip option:checked').textContent(),'保持原状');
  assert.equal(await page.locator('[data-host-pick]:checked').count(),1);
  await page.selectOption('#tpl-pip',{label:'清华大学'});
  await net('update');
  await net('toggle-hosts');
  assert.equal(await page.locator('[data-host-pick]:checked').count(),2);
  if (process.env.NET_SCREEN) await page.screenshot({path:'target/templates-screen.png'});
  await page.setViewportSize({width:900,height:620});
  assert.ok(await page.evaluate(() => document.querySelector('#workspace').scrollWidth <= document.querySelector('#workspace').clientWidth));
  await net('prepare');
  await page.waitForSelector('#mirror-dialog[open]');
  assert.equal(await page.locator('.net-preview').count(),4);
  assert.equal((await writes()).length,0);
  await page.click('#mirror-dialog [value=cancel]');
  assert.equal((await writes()).length,0);
  await net('prepare');
  await page.uncheck('[data-apply-row="1"]');
  await page.click('#mirror-confirm');
  await page.waitForSelector('text=已成功 3 项',{state:'visible'});
  const applied = await writes();
  assert.deepEqual(applied.map(call=>[call.id,call.request.tool]),[['dev','apt'],['lab','apt'],['lab','pip']]);
  assert.ok(applied.every(call=>call.request.token===(call.id==='dev'?'a':'b').repeat(64)));
  await page.evaluate(() => {window.fail = true; window.calls=[];});
  await net('prepare');
  await page.click('#mirror-confirm');
  await page.waitForSelector('text=已成功 2 项',{state:'visible'});
  assert.match(await page.textContent('.net-report'),/前一项失败/);
  assert.deepEqual((await writes()).map(call=>call.id),['dev','lab','lab']);
  await net('delete');
  await page.click('#confirm-action');
  await page.waitForFunction(() => !document.querySelector('#template-list')?.textContent.includes('研发默认'));
  await page.evaluate(() => {window.calls=[];});
  await page.click('#new-host');
  assert.equal(await page.inputValue('#new-template'), '');
  await page.fill('#name','新主机');
  await page.fill('#host','new.example.org');
  await page.fill('#username','demo');
  await page.fill('#remote-port','19001');
  await page.selectOption('#new-template',{label:'国内 Linux 开发环境'});
  await page.click('#save-host');
  await page.waitForSelector('#mirror-dialog[open]');
  assert.equal(await page.locator('.net-preview').count(),2);
  assert.match(await page.textContent('#mirror-dialog-fields'),/新主机/);
  await page.click('#mirror-dialog [value=cancel]');
  assert.equal((await writes()).length,0);
  assert.equal(await page.evaluate(() => window.calls.length),1);
  assert.deepEqual(errors,[]);
});
