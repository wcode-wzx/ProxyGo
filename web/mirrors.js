// Keep previews and in-flight results tied to the exact saved SSH host.
const mirrors = (() => {
  const panel = document.getElementById('mirror-body');
  const scanButton = document.getElementById('mirror-scan');
  const resetButton = document.getElementById('mirror-reset');
  const dialog = document.getElementById('mirror-dialog');
  const sessions = new Map();
  const labels = {apt: 'APT', pip: 'pip'};
  const esc = text => escapeHtml(String(text));
  const q = text => "'" + text.replaceAll("'", "'\\''") + "'";
  let current;
  const views = document.getElementById('mirror-views');
  const network = createNetworkViews({esc, request, task, render, modal, scan, labels, sessions, rememberProxy,
    visible: s => s === current && activeTab === 'mirrors' && selectedId === s.id});

  function sessionKey(host) {
    return JSON.stringify([portKey(host), host.local_proxy, host.proxy_tests]);
  }

  function expire(s, reason) {
    s.generation++;
    s.expiredBecause = reason;
    for (const row of s.report?.health?.rows || []) row.stale = true;
    for (const sample of s.samples.values()) sample.stale = true;
    s.results = {};
  }

  function selectHost(id) {
    if (current && current.id !== id) {
      expire(current, '已切换主机');
      current = null;
    }
    if (!current && id) open(hosts.find(item => item.host.id === id));
  }

  function updateTunnel(item) {
    if (!current || item.host.id !== current.id) return;
    if (current.key !== sessionKey(item.host)) {
      expire(current, '主机配置已更改');
      current = null;
      open(item);
      return;
    }
    const signature = JSON.stringify([item.status, item.connected_at, item.disconnected_at, item.reconnect_count]);
    current.host = item.host;
    if (current.tunnelState === signature) return;
    if (current.tunnelState) {
      expire(current, item.status === 'connected' ? '隧道已连接或重连' : '当前隧道已断开');
    }
    current.tunnelState = signature;
    if (activeTab === 'mirrors' && !current.busy) render(current);
  }

  function selectView(view) {
    if (!current || current.busy) return;
    current.view = view;
    current.error = current.notice = '';
    render(current);
  }
  views.onclick = event => {
    const view = event.target.closest('[data-view]')?.dataset.view;
    if (view) selectView(view);
  };

  function open(item) {
    if (!item) return;
    const key = sessionKey(item.host);
    if (!sessions.has(key)) {
      sessions.set(key, {generation: 0, id: item.host.id, key, tool: 'apt', venv: '', choices: {}, results: {}, samples: new Map(), tunnel: false});
    }
    current = sessions.get(key);
    updateTunnel(item);
    if (activeTab === 'mirrors') render(current);
  }

  // Only bare origins have an optional trailing slash. Paths may denote different resources.
  function siteKey(url) {
    return /^https?:\/\/[^/?#]+$/.test(url) ? url + '/' : url;
  }
  function proxyState(url) {
    const key = siteKey(url);
    return {sample: current?.samples.get(key), testing: current?.quick === key};
  }
  function rememberProxy(s, row) {
    if (row.url && row.proxy && !row.proxy.skipped) {
      s.samples.set(siteKey(row.url), {...row.proxy, name:row.name});
    }
  }
  async function quickTest(targetId) {
    const s = current;
    const connected = () => hosts.some(item => item.host.id === s.id && item.status === 'connected');
    if (!s || s.busy || s.quick || formDirty || !connected()) return;
    const generation = s.generation;
    const valid = () => current === s && s.generation === generation && connected();
    const tested = new Set();
    try {
      for (const target of s.host.proxy_tests) {
        if (!valid()) break;
        const key = siteKey(target.url);
        if ((targetId && target.id !== targetId) || tested.has(key)) continue;
        tested.add(key);
        s.quick = key;
        renderProxyTestResults();
        render(s);
        let sample;
        try { sample = await invoke('test_proxy_target', {id:s.id, targetId:target.id}); }
        catch (error) { sample = {error:String(error)}; }
        await refresh();
        if (!valid() || refreshError) break;
        rememberProxy(s, {url:target.url, name:target.name, proxy:sample});
        const row = s.report?.health?.rows.find(r => r.url && siteKey(r.url) === key);
        if (!row) continue;
        s.report.health.tunnel = true;
        s.report.health.proxy = remoteProxyUrl(s.host);
        row.proxy = sample;
        row.retestedAt = new Date().toLocaleTimeString([], {hour:'2-digit', minute:'2-digit'});
        if (row.stale || row.partial) {
          // A proxy-only check cannot revalidate an old direct measurement.
          Object.assign(row, {stale:false, partial:true, direct:null, choice:null});
        } else {
          const direct = !row.direct.error;
          row.choice = !sample.error && (!direct || sample.ms < row.direct.ms) ? 'proxy' : direct ? 'direct' : null;
        }
      }
    } finally {
      s.quick = '';
      if (current === s) {
        renderProxyTestResults();
        render(s);
      }
    }
  }

  function settings(data) {
    try {
      return JSON.parse(localStorage.getItem('mirrors:' + data.repo)) || {custom: [], stars: []};
    } catch { return {custom: [], stars: []}; }
  }
  function persist(data, prefs) {
    localStorage.setItem('mirrors:' + data.repo, JSON.stringify(prefs));
  }
  function sources(data) {
    const {custom, stars} = settings(data);
    return [...data.candidates, ...custom].map((src, i) => ({
      ...src, custom: i >= data.candidates.length, star: stars.includes(src.url),
    })).sort((a, b) => Number(b.star) - Number(a.star));
  }
  async function request(s, action, fields = {}) {
    try {
      return await invoke('mirror_operation', {id: s.id, request: {action, tool: s.tool, venv: s.venv, ...fields}});
    } catch (error) {
      if (/ssh[:： ]+(?:命令超时|退出码|connect|could not resolve)|连接中断|远端未返回完整|connection (closed|reset|timed out)|broken pipe|permission denied \(publickey/i.test(String(error))) {
        s.interrupted = true;
      }
      throw error;
    }
  }
  async function task(s, status, fn) {
    if (s.busy) return;
    s.busy = status;
    s.error = s.notice = '';
    render(s);
    try { await fn(); }
    catch (error) { s.error = String(error); }
    finally {
      s.busy = '';
      render(s);
      if (current === s && activeTab === 'operations') renderProxyTestResults();
    }
  }
  async function scan(s, action = 'scan') {
    if (action !== 'health') {
      s.report = null;
      s.results = {};
    }
    const generation = s.generation;
    const report = await request(s, action);
    s.interrupted = false;
    s.report = report;
    s.results = {};
    if (s.report.health) {
      s.tunnel = false;
      for (const row of s.report.health.rows) rememberProxy(s, row);
      for (const row of s.report.health.rows.filter(row => row.tool)) {
        s.results[row.tool] = Object.fromEntries([row.direct, ...row.mirrors].map(r => [r.url, r]));
      }
      s.expiredBecause = '';
    }
    s.scannedAt = new Date().toLocaleTimeString([], {hour: '2-digit', minute: '2-digit'});
    await refresh();
    s.host = hosts.find(entry => entry.host.id === s.id)?.host || s.host;
    if (report.health && (generation !== s.generation || refreshError ||
        report.health.tunnel !== (hosts.find(entry => entry.host.id === s.id)?.status === 'connected'))) {
      expire(s, '体检期间主机或隧道状态发生变化');
    }
  }
  scanButton.onclick = () => {
    const s = current;
    task(s, '正在读取 APT 和 pip 配置…', () => scan(s));
  };

  function cards(s) {
    return Object.keys(labels).map(tool => {
      const data = s.report[tool];
      const warn = data.error || data.blocked || data.pending || data.issues?.length;
      const state = data.error ? '不可用' : data.blocked ? '已保护' : data.pending ? '待恢复'
        : warn ? '需检查' : data.managed ? '本机管理' : '已扫描';
      return `<button data-tool="${tool}" aria-pressed="${tool === s.tool}">
        <span class="mirror-row"><strong>${labels[tool]}</strong><span class="mirror-pill ${warn ? 'warn' : 'good'}">● ${state}</span></span>
        <span class="mirror-truncate" title="${esc(data.current || data.error)}">${esc(data.current || data.error)}</span>
      </button>`;
    }).join('');
  }
  function scope(s) {
    if (s.tool !== 'pip') return '';
    const saved = s.host.applied_changes.filter(c => c.target.startsWith('mirror:pip:'))
      .map(c => c.target.slice('mirror:pip:'.length));
    return `<div class="mirror-row">
      <h3>${s.venv ? '虚拟环境 · ' + esc(s.venv) : '当前用户 · pip install'}</h3>
      <button class="mirror-link" data-act="scope">切换环境</button></div>
      ${saved.filter(v => v !== s.venv).map(v => `<button class="mirror-link" data-venv="${esc(v)}">查看已管理的 ${esc(v)}</button>`).join('')}
      <p class="mirror-note">根据本次 SSH 会话检测。其他终端的临时变量可能不同。</p>`;
  }

  function diagnostics(s, data) {
    const warnings = [!data.recovery && data.blocked, ...data.issues].filter(Boolean);
    return `<article class="mirror-section">
      ${scope(s) || '<h3>系统软件源 · 全部用户</h3>'}
      <p class="mirror-note">写入范围 · ${esc(data.scope)}${s.tool === 'apt' ? '　保留安全更新源与第三方仓库' : ''}</p>
      ${recoveryPanel(data)}
      ${data.origins?.length ? `<details open><summary>可能设置环境变量的位置</summary>
        ${data.origins.map(o => `<div class="mirror-line"><span>${esc(o.key)}</span><span>${esc(o.file)} · 第 ${Number(o.line)} 行</span></div>`).join('')}
      </details>` : ''}
      ${data.overrides?.length ? '<button class="mirror-link" data-act="unset">复制当前终端解除覆盖命令</button>' : ''}
      ${warnings.length ? `<div class="mirror-warning">${warnings.map(esc).join('<br>')}</div>` : ''}
      <details ${warnings.length ? 'open' : ''}><summary>配置来源（${data.layers.length}）</summary>
      ${data.layers.map(([key, val]) => `<div class="mirror-line"><span>${esc(key)}</span><span>${esc(val)}</span></div>`).join('') || '<p class="mirror-note">没有检测到显式配置</p>'}
      </details>
      ${data.history.length ? `<details><summary>配置历史（${data.history.length}）</summary>
        ${data.history.map(row => `<div class="mirror-line"><span>${esc(new Date(row.time * 1000).toLocaleString())}</span><span>${esc(row.event)}</span></div>`).join('')}
        </details>` : ''}
    </article>`;
  }

  function recoveryPanel(data) {
    const kind = data.recovery?.kind || (data.pending && !data.blocked && 'pending');
    if (!kind) return '';
    const actions = {
      owner: ['配置由其他设备管理', '请原设备或原主机条目先恢复，再重新扫描。', 'handoff', '复制交接说明'],
      modified: ['检测到外部修改', '请核对当前文件和上次记录，保留其他人的更改。', 'inspect', '查看文件与校验值'],
      backup: ['首次备份无法通过校验', '请从可信副本找回首次备份，校验通过前不能覆盖当前文件。', 'inspect', '查看备份位置'],
      pending: ['上次操作未完成', '先预览首次备份涉及的文件，确认后再恢复。', 'restore', '预览恢复原配置'],
    };
    const [title, detail, action, label] = actions[kind];
    return `<div class="mirror-warning mirror-recovery" role="status"><strong>${title}</strong>
      <p>${esc(detail)}</p><div class="mirror-actions">
      <button class="secondary-button small" data-act="${action}">${label}</button>
      <button class="mirror-link" data-act="rescan">重新核对</button></div></div>`;
  }

  async function inspectRecovery(s, data) {
    const rec = data.recovery;
    const backup = rec.kind === 'backup';
    const path = backup ? rec.backup || rec.directory : rec.path;
    const fields = [['配置文件',rec.path], ['备份位置',backup && path],
      rec.expected === 'missing' ? ['记录的状态', '文件不存在'] : ['记录的 SHA-256',rec.expected]];
    const copy = await modal(`${labels[s.tool]} · ${backup ? '核对首次备份' : '核对外部修改'}`,
      backup ? '请管理员核对备份。找回原始副本后重新扫描，请勿用当前配置覆盖备份。'
        : '在远程终端核对文件和校验值，再与修改者确认。ProxyGo 不会强制覆盖。',
      fields.filter(([,v]) => v).map(([k,v]) => `<p>${k}<br><code>${esc(v)}</code></p>`).join(''),
      '复制核对路径');
    if (copy && current === s) await copyText(path, '已复制远程路径。');
  }

  function candidateRow(c, i, choice, result, best) {
    const status = !result ? '未测试' : result.error ? esc(result.error)
      : `${Number(result.ms)} ms ${best ? '· 推荐' : ''}<br>${Number(result.kbps)} KB/s`;
    return `<div class="mirror-candidate">
      <input type="radio" id="mirror-option-${i}" name="mirror-option" value="${i}" ${choice === c.url ? 'checked' : ''}>
      <label for="mirror-option-${i}">${esc(c.name)}<span class="mirror-truncate" title="${esc(c.url)}">${esc(c.url)}</span></label>
      <span class="mirror-pill ${result ? result.error ? 'warn' : 'good' : ''}">${status}</span>
      <div><button class="mirror-link star" aria-label="收藏 ${esc(c.name)}" aria-pressed="${c.star}" data-act="star" data-i="${i}">${c.star ? '★' : '☆'}</button>
        ${c.custom ? `<button class="mirror-link" data-act="edit" data-i="${i}">编辑</button><button class="mirror-link" data-act="remove" data-i="${i}">删除</button>` : ''}
        <button class="mirror-link" data-act="test" data-i="${i}">测试</button></div>
    </div>`;
  }

  function library(s, data) {
    const list = sources(data);
    const results = s.results[s.tool] || {};
    const best = list.map(c => results[c.url]).filter(r => r && !r.error).sort((a,b) => a.ms - b.ms || b.kbps - a.kbps)[0];
    if (!list.some(c => c.url === s.choices[s.tool])) {
      s.choices[s.tool] = list.find(c => c.url === data.current.replace(/\/$/, ''))?.url || data.candidates[1].url;
    }
    return `<article class="mirror-section">
      <div class="mirror-row"><div class="mirror-actions"><h3>镜像地址</h3><button data-act="add" class="mirror-link">＋ 自定义</button></div>
      <div class="mirror-actions">
        <select id="mirror-route" aria-label="测速路径"><option value="direct">服务器直连</option><option value="tunnel" ${s.tunnel ? 'selected' : ''}>ProxyGo 隧道</option></select>
        ${best ? `<button class="mirror-link" data-act="recommend" data-i="${list.findIndex(c => c.url === best.url)}">选用推荐</button>` : ''}
        <button class="secondary-button small" data-act="test">全部测速</button>
      </div></div>
      <p class="mirror-note">首字节延迟与索引样本速率。${s.tunnel ? '仅测速走隧道，写入前会单独检查直连。' : '按成功请求的延迟推荐，应用前会再次验证。'}</p>
      <div class="mirror-candidates">${list.map((c,i) => candidateRow(c,i,s.choices[s.tool],results[c.url],best?.url === c.url)).join('')}</div>
      <div class="mirror-row mirror-footer">
        <div class="mirror-actions">
          <button data-act="clean" class="mirror-link" ${data.blocked || data.pending ? 'disabled' : ''}>${s.tool === 'apt' ? '清理重复项' : '清理索引设置'}</button>
          <button data-act="official" class="mirror-link" ${data.blocked || data.pending ? 'disabled' : ''}>恢复官方源</button>
          <button data-act="restore" class="mirror-link" ${data.pending ? 'hidden' : ''} ${!data.managed || data.blocked ? 'disabled' : ''}>恢复原配置</button>
        </div>
        <div class="mirror-actions">
          <button data-act="temporary" class="secondary-button small">复制临时命令</button>
          <button data-act="set" class="primary-button small" ${data.blocked || data.pending ? 'disabled' : ''}>预览应用</button>
        </div>
      </div></article>`;
  }

  function render(s) {
    if (current !== s) return;
    const status = $('mirror-status');
    status.hidden = !s.error && !s.busy && !s.notice;
    status.classList.toggle('error', !!s.error);
    status.textContent = s.error || s.busy || s.notice || '';
    const pending = !s.report && s.host.applied_changes.some(change => change.pending && change.target.startsWith('mirror:'));
    const interrupted = s.interrupted || pending;
    $('mirror-reconnect').hidden = !interrupted || !!s.busy;
    $('mirror-reconnect-note').textContent = s.interrupted ? 'SSH 通信中断，操作结果可能未确认。' : '本机有待确认的镜像源操作。';
    resetButton.disabled = scanButton.disabled = !!s.busy;
    resetButton.hidden = scanButton.hidden = (s.view || 'sources') !== 'sources';
    for (const button of views.querySelectorAll('button')) {
      button.setAttribute('aria-pressed', String((s.view || 'sources') === button.dataset.view));
      button.disabled = !!s.busy;
    }
    scanButton.textContent = s.report ? '重新扫描' : '扫描配置';
    const info = s.report?.info;
    $('mirror-system').textContent = info ? `${info.system} · ${info.arch} · ${s.host.username} · ${s.scannedAt} 扫描` : '通过 SSH 检测远程 Linux 环境';
    if (s.view === 'health' || s.view === 'templates') {
      panel.innerHTML = network.content(s);
      if (s.busy) panel.querySelectorAll('button,input,select').forEach(el => { el.disabled = true; });
      return;
    }
    if (!s.report) {
      panel.innerHTML = `<div class="mirror-empty"><strong>APT　 /　 pip</strong><h3>先检查当前生效的源</h3>
        <p class="mirror-note">扫描只读取配置，无需开启代理隧道。远端需安装 Python 3.8+。</p></div>`;
      return;
    }
    const data = s.report[s.tool];
    panel.innerHTML = `<div class="mirror-summary">${cards(s)}</div>` + (data.error
      ? `<article class="mirror-section">${scope(s)}<div class="mirror-warning">${esc(data.error)}</div></article>`
      : diagnostics(s,data) + library(s,data));
    if (s.busy) panel.querySelectorAll('button,input,select').forEach(el => {el.disabled = true;});
  }
  document.getElementById('mirror-reconnect-button').onclick = () => {
    const s = current;
    task(s, '正在检查 SSH 并重新读取远程记录…', async () => {
      await invoke('test_ssh', {id:s.id});
      if (current !== s) return;
      s.view = 'sources';
      await scan(s);
      s.tool = Object.keys(labels).find(tool => s.report[tool].recovery) || s.tool;
      s.notice = 'SSH 已连通，已重新扫描。未重试写入。';
    });
  };
  panel.onchange = event => {
    const s = current;
    if (s.view === 'templates') return network.change(s, event.target);
    if (event.target.name === 'mirror-option') {
      s.choices[s.tool] = sources(s.report[s.tool])[Number(event.target.value)].url;
    } else if (event.target.id === 'mirror-route') {
      s.tunnel = event.target.value === 'tunnel';
      s.results = {};
      render(s);
    }
  };

  function modal(title, note, fields, confirm, manual) {
    $('mirror-dialog-title').textContent = title;
    $('mirror-dialog-note').textContent = note;
    $('mirror-dialog-fields').innerHTML = fields;
    $('mirror-confirm').textContent = confirm || '';
    $('mirror-confirm').hidden = !confirm;
    $('mirror-confirm').disabled = !confirm;
    $('mirror-manual').textContent = '复制管理员命令';
    $('mirror-manual').hidden = !manual;
    $('mirror-manual').disabled = !manual;
    $('mirror-manual').onclick = manual || null;
    dialog.returnValue = '';
    dialog.showModal();
    return new Promise(resolve => dialog.addEventListener('close', () => resolve(dialog.returnValue === 'confirm'), {once:true}));
  }
  async function editLibrary(s, data, act, item) {
    const prefs = settings(data);
    const url = item?.url;
    if (act === 'star') {
      prefs.stars = item.star ? prefs.stars.filter(v => v !== url) : [...prefs.stars, url];
    } else if (act === 'remove') {
      if (!await confirmAction('删除自定义镜像？', '仅从本地镜像库移除，服务器配置保持不变。', '删除')) return;
      prefs.custom = prefs.custom.filter(v => v.url !== url);
      prefs.stars = prefs.stars.filter(v => v !== url);
    } else {
      if (!item && prefs.custom.length >= 8) throw Error('每类镜像最多保存 8 个自定义地址');
      if (!await modal(item ? '编辑镜像' : '添加自定义镜像',
        `仅保存在本机的 ${data.repo} 镜像库。请填写受信任的 HTTPS 地址，不要包含凭据或令牌。`,
        `<label>名称<input id="mirror-name" required maxlength="32" value="${esc(item?.name || '')}"></label>
        <label>仓库根地址<input type="url" required maxlength="512" id="mirror-url" placeholder="https://example.org/${s.tool === 'pip' ? 'simple' : data.repo}" value="${esc(url || '')}"></label>`, '保存')) return;
      const name = value('mirror-name');
      const next = value('mirror-url').replace(/\/+$/, '');
      if (!name || !/^https:\/\/[a-zA-Z0-9.-]+(?::\d{1,5})?(?:\/[a-zA-Z0-9_~.+/-]*)?$/.test(next) ||
          next.includes('..') || !new URL(next).hostname) throw Error('请检查镜像名称及 HTTPS 地址，不支持凭据和查询参数');
      if (sources(data).some(v => v.url === next && next !== url)) throw Error('镜像地址已存在');
      prefs.custom = [...prefs.custom.filter(v => v.url !== url), {name, url:next}];
      prefs.stars = prefs.stars.map(v => v === url ? next : v);
      s.choices[s.tool] = next;
    }
    persist(data, prefs);
    render(s);
  }

  async function copyAdmin(s, fields) {
    const confirm = $('mirror-confirm');
    const manual = $('mirror-manual');
    const handler = manual.onclick;
    const stillOpen = () => dialog.open && manual.onclick === handler && current === s;
    confirm.disabled = manual.disabled = true;
    dialog.querySelectorAll('[data-reset]').forEach(input => { input.disabled = true; });
    try {
      const {command} = await request(s, 'manual', fields);
      if (!stillOpen()) return;
      const copied = await copyText(command, '已复制，请在远程终端审阅执行，完成后重新扫描。');
      if (copied && stillOpen()) s.notice = '仅复制了 APT 脚本，未自动写入。请在管理员终端审阅执行，再重新扫描。';
    } catch (error) {
      if (stillOpen()) s.error = String(error);
    } finally {
      if (stillOpen()) dialog.close('cancel');
    }
  }

  resetButton.onclick = () => {
    const s = current;
    task(s, '正在检查当前主机可恢复的默认源…', () => resetDefaults(s));
  };

  async function resetDefaults(s) {
    const rows = [];
    const visible = () => current === s && activeTab === 'mirrors' && selectedId === s.id;
    const fields = tool => ({tool, mode:'reset', url:'', venv: tool === 'pip' ? s.venv : ''});
    // Keep APT privileged writes and unprivileged pip operations in separate transactions.
    for (const tool of Object.keys(labels)) {
      if (!visible()) return;
      try {
        const plan = await request(s, 'preview', fields(tool));
        rows.push({...plan, tool});
      } catch (error) { rows.push({tool, message:String(error)}); }
    }
    if (!visible()) return;
    const apt = rows.find(row => row.tool === 'apt' && row.token);
    const ready = rows.some(row => row.token);
    const content = rows.map(row => {
      const scope = row.tool === 'apt' ? '全机 · 需要管理员权限' : s.venv || '当前用户';
      return `<section class="net-preview">
        <label><input type="checkbox" data-reset="${row.tool}" ${row.token ? 'checked' : 'disabled'}>
          <span>${labels[row.tool]} · ${esc(scope)}<small>${row.token ? esc(row.url) : '跳过 · ' + esc(row.message)}</small></span>
        </label>
        ${(row.changes || []).map(change => `<p>${esc(change)}</p>`).join('')}
        ${(row.warnings || []).map(warning => `<p class="net-bad">${esc(warning)}</p>`).join('')}
      </section>`;
    }).join('');
    const note = '恢复默认仅处理软件源，不修改 Shell 或环境变量。APT 切回官方源并注释重复项，保留安全更新、签名和第三方仓库。pip 清除所选范围的索引设置。各项先直连官方源，无法访问时不写入。备份后更新 APT 索引或模拟 pip 安装，验证失败只回滚该项。';
    const choice = modal(`恢复默认软件源 · ${s.host.name}`, note, content,
      ready ? '确认恢复默认' : '', apt ? () => copyAdmin(s, {...fields('apt'), token:apt.token}) : null);
    const selected = tool => dialog.querySelector(`[data-reset="${tool}"]`).checked;
    if (apt) $('mirror-manual').textContent = '仅复制 APT 管理员命令';
    for (const input of dialog.querySelectorAll('[data-reset]')) {
      input.onchange = () => {
        $('mirror-confirm').disabled = !rows.some(row => row.token && selected(row.tool));
        $('mirror-manual').hidden = !apt || !selected('apt');
      };
    }
    if (!await choice || !visible()) return;
    const chosen = rows.filter(row => row.token && selected(row.tool));
    if (!chosen.length) return;
    const results = [];
    let failed = false;
    for (const row of chosen) {
      const host = hosts.find(item => item.host.id === s.id)?.host;
      if (!visible() || !host || sessionKey(host) !== s.key) {
        results.push('主机已切换，后续项目未执行');
        failed = true;
        break;
      }
      const label = labels[row.tool];
      s.busy = `正在恢复并验证 ${label} 默认源…`;
      render(s);
      try {
        const result = await request(s, 'apply', {...fields(row.tool), token:row.token});
        results.push(label + ' · ' + result.message);
        delete s.choices[row.tool];
      } catch (error) {
        failed = true;
        results.push(label + ' · ' + String(error));
      }
    }
    try { if (visible()) await scan(s); }
    catch { failed = true; results.push('请重新扫描以核对结果'); }
    s[failed ? 'error' : 'notice'] = results.join('。');
  }

  async function preview(s, mode) {
    const name = {set: '应用镜像', clean: '清理配置', restore: '恢复原配置'}[mode];
    const apt = s.tool === 'apt';
    const fields = {mode, url: mode === 'set' ? s.choices[s.tool] : ''};
    const plan = await request(s, 'preview', fields);
    if (s !== current || activeTab !== 'mirrors') return;
    fields.token = plan.token;
    const note = (apt ? '影响整台服务器，需要管理员权限。' : '影响当前所选 pip 配置。') +
      (mode === 'restore' ? '恢复首次修改前的文件。' + (apt ? '恢复后请重新运行 apt-get update。' : '')
        : '先备份再写入，验证失败会回滚文件。' + (apt ? '将运行 apt-get update，不升级软件。'
          : mode === 'clean' ? '将移除所列索引设置，保留其他选项。' : '将使用 pip 模拟安装。'));
    const answer = await modal(`${labels[s.tool]} · ${name} · ${s.host.name}`, note,
      plan.changes.map(line => `<p>${esc(line)}</p>`).join(''), '确认' + name,
      apt ? () => copyAdmin(s, fields) : null);
    if (!answer || current !== s || activeTab !== 'mirrors') return;
    s.busy = '正在处理并核验远程配置，请勿关闭应用…';
    render(s);
    try {
      const result = await request(s, 'apply', fields);
      s.notice = result.message + (apt && mode === 'restore' ? '。请重新运行 apt-get update。' : '');
    } finally {
      try { await scan(s); } catch { s.notice = '操作结果待核实，请重新扫描。'; }
    }
  }

  function temporary(s, url) {
    const py = s.venv ? q(s.venv + '/bin/python') : 'python3';
    if (s.tool === 'pip') {
      return copyText(`${py} -m pip install --index-url ${q(url)} 包名`, '已复制单次安装命令，请把「包名」替换为要安装的包。');
    }
    // Only download a package, using an isolated list directory and no root privileges.
    const suite = s.report.info.suite;
    if (!/^[a-z0-9]+$/.test(suite)) throw Error('系统发行代号无效');
    const script = `python3 - 包名 <<'PROXYGO_APT'
import pathlib, subprocess, sys, tempfile
with tempfile.TemporaryDirectory() as tmp:
    source = pathlib.Path(tmp) / "mirror.list"
    source.write_text(${JSON.stringify('deb ' + url + ' ' + suite + ' main\n')})
    (pathlib.Path(tmp) / "lists/partial").mkdir(parents=True)
    apt = ["apt-get", "-o", "Dir::Etc::sourcelist=" + str(source), "-o", "Dir::Etc::sourceparts=-",
           "-o", "Dir::State::lists=" + tmp + "/lists", "-o", "Dir::Cache=" + tmp]
    subprocess.run(apt + ["update"], check=True)
    subprocess.run(apt + ["download", "--", sys.argv[1]], check=True)
PROXYGO_APT`;
    return copyText(script, '已复制隔离下载命令，替换「包名」即可下载 main 仓库的包，不安装软件。');
  }

  panel.onclick = async event => {
    const button = event.target.closest('button');
    const s = current;
    if (!button || s.busy) return;
    if (['health','templates'].includes(s.view)) {
      try { await network.click(s, button); }
      catch (error) { s.error = String(error); render(s); }
      return;
    }
    const {tool, act, i, venv} = button.dataset;
    if (tool) { s.tool = tool; s.error = s.notice = ''; render(s); return; }
    try {
      if (act === 'scope' || venv !== undefined) {
        if (venv === undefined && !await modal('pip 环境', '留空使用当前用户。仅选择你信任的虚拟环境，扫描时会运行其中的 Python。',
          `<label>远程虚拟环境绝对目录<input id="mirror-venv" value="${esc(s.venv)}" placeholder="/home/dev/project/.venv" maxlength="512"></label>`,
          '重新扫描')) return;
        s.venv = venv ?? value('mirror-venv').replace(/\/+$/, '');
        return task(s, '正在检查所选环境…', () => scan(s));
      }
      const data = s.report[s.tool];
      if (act === 'rescan') return task(s, '正在核对远程文件与恢复记录…', () => scan(s));
      if (act === 'inspect') return await inspectRecovery(s, data);
      if (act === 'handoff') {
        const note = `请在原设备的 ProxyGo 中检查「${s.host.name}」的 ${labels[s.tool]} 配置（${data.scope}），确认后使用「恢复原配置」。完成后请通知我重新扫描。`;
        return copyText(note, '已复制交接说明，未发送给其他人。');
      }
      if (act === 'unset') {
        const keys = data.overrides.filter(key => /^PIP_(INDEX_URL|EXTRA_INDEX_URL|NO_INDEX|CONFIG_FILE)$/.test(key));
        if (keys.length) await copyText('unset ' + keys.join(' '), '仅影响执行命令的终端，重新登录后可能再次生效。');
        return;
      }
      const list = sources(data);
      if (act === 'recommend') {
        s.choices[s.tool] = list[i].url;
        render(s);
        return;
      }
      if (act === 'test') {
        return task(s, '正在从服务器请求索引并校验内容…', async () => {
          const urls = i === undefined ? list.map(v => v.url) : [list[i].url];
          const generation = s.generation;
          const {results} = await request(s, 'test', {urls, tunnel: s.tunnel});
          if (generation !== s.generation) throw Error('主机或隧道状态已变化，请重新测速');
          const saved = s.results[s.tool] ||= {};
          for (const result of results) saved[result.url] = result;
        });
      }
      if (act === 'official') {
        s.choices[s.tool] = data.candidates[0].url;
        return task(s, '正在预览切换至官方源…', () => preview(s, 'set'));
      }
      if (['set','restore','clean'].includes(act)) return task(s, '正在生成变更预览…', () => preview(s, act));
      if (act === 'temporary') return await temporary(s, s.choices[s.tool]);
      await editLibrary(s, data, act, list[i]);
    } catch (error) { s.error = String(error); render(s); }
  };
  function initialize(name) {
    const template = network.templates().find(item => item.name === name);
    if (!template) return message('主机已保存，所选模板已不存在。', true);
    current.template = {...template};
    current.selectedHosts = new Set([current.id]);
    selectView('templates');
    return network.click(current, {dataset:{net:'prepare'}});
  }
  return {open, selectView, selectHost, initialize, updateTunnel, templates:network.templates,
    quickTest, proxyState, testing:() => !!(current?.quick || current?.busy)};
})();
