const invoke = window.__TAURI__.core.invoke;
let hosts = [];
let selectedId = null;
let formDirty = false;
const proxyResults = new Map();
const proxyInFlight = new Set();
const startingTunnels = new Set();
const shellInFlight = new Set();
const portChecks = new Map();
let refreshVersion = 0;
let refreshError = '';
let importCandidates = [];
let detectedProxies = [];
let scanVersion = 0;
let connectionState = 'active';
const $ = (id) => document.getElementById(id);
const value = (id) => $(id).value.trim();
let messageTimer;
function message(text, error = false, pending = false) {
  $('message-text').textContent = text;
  $('message').className = error ? 'toast error' : pending ? 'toast pending' : 'toast';
  $('message').hidden = false;
  $('message').querySelector('.toast-icon').textContent = error ? '!' : pending ? '…' : '✓';
  clearTimeout(messageTimer);
  messageTimer = setTimeout(() => { $('message').hidden = true; }, 6000);
}
function escapeHtml(text) {
  const div = document.createElement('div');
  div.textContent = text;
  return div.innerHTML.replaceAll('"', '&quot;');
}
function importProxy() { return { kind: $('import-proxy-kind').value, host: $('import-proxy-host').value.trim(), port: Number($('import-proxy-port').value) }; }
function showImportError(text) { $('import-error').textContent = text; $('import-error').hidden = !text; }
function importItem(index) {
  const row = document.querySelector(`[data-import-index="${index}"]`)?.closest('.import-host-row');
  const candidate = importCandidates[index];
  return { candidate, proxy: { kind: row.querySelector('.import-kind').value, host: row.querySelector('.import-proxy-host').value.trim(), port: Number(row.querySelector('.import-proxy-port').value) }, remote_port: Number(row.querySelector('.import-remote-port').value), overwrite: row.querySelector('.import-overwrite')?.checked || false };
}
function updateImportCount() {
  const selected = [...document.querySelectorAll('#import-host-list [data-import-index]:checked')];
  const used = new Set(hosts.map(item => item.host.remote_port));
  const pending = [];
  let invalid = false;
  for (const check of selected) {
    const row = check.closest('.import-host-row');
    const port = row.querySelector('.import-remote-port');
    if (port.dataset.fixed) used.add(Number(port.value));
    else pending.push(port);
  }
  let next = Number(value('import-remote-port'));
  for (const port of pending) {
    while (used.has(next)) next++;
    port.value = Number.isInteger(next) && next > 0 && next <= 65535 ? next++ : '';
    if (!port.value) invalid = true;
  }
  $('import-count').textContent = invalid ? '没有可用端口，请调整起始端口' : importCandidates.length ? `已选择 ${selected.length} / ${importCandidates.length} 台主机` : '尚未扫描主机';
  $('confirm-import').disabled = invalid || !selected.length;
}
function setRowProxy(row, proxy) {
  row.querySelector('.import-kind').value = proxy.kind;
  row.querySelector('.import-proxy-host').value = proxy.host;
  row.querySelector('.import-proxy-port').value = proxy.port || '';
}
function renderImportHosts() {
  $('import-host-list').innerHTML = importCandidates.length ? importCandidates.map((candidate, index) => `
    <div class="import-host-row"><label class="import-host-select">
      <input type="checkbox" data-import-index="${index}" ${!candidate.importable ? 'disabled' : candidate.existing_id ? '' : 'checked'} />
      <span class="import-host-copy"><strong>${escapeHtml(candidate.alias)}${candidate.existing_id ? ' · 已存在，勾选更新' : ''}</strong>
      <span>${escapeHtml(candidate.username || '未配置用户')}@${escapeHtml(candidate.hostname || '无法解析')}:${candidate.port}${candidate.proxy_jump ? ` · ProxyJump ${escapeHtml(candidate.proxy_jump)}` : ''}</span>
      ${candidate.warning ? `<small>${escapeHtml(candidate.warning)}</small>` : ''}</span></label>
      <div class="import-host-options" ${candidate.importable ? '' : 'hidden'}>
        <select class="import-kind" aria-label="代理类型"><option value="http">HTTP</option><option value="https">HTTPS</option><option value="socks5">SOCKS5</option></select>
        <input class="import-proxy-host" aria-label="代理地址" /><input class="import-proxy-port" type="number" min="1" max="65535" aria-label="代理端口" />
        <input class="import-remote-port" type="number" min="1" max="65535" aria-label="远程端口" />
        <label class="import-overwrite-label" ${candidate.existing_id ? '' : 'hidden'}><input class="import-overwrite" type="checkbox" /> 更新已有</label></div></div>`).join('') : '<p class="field-help">请扫描配置文件，选择要导入的主机。</p>';
  document.querySelectorAll('.import-host-row').forEach((row, i) => {
    const existing = hosts.find(item => item.host.id === importCandidates[i].existing_id)?.host;
    setRowProxy(row, existing?.local_proxy || importProxy());
    if (existing) {
      const port = row.querySelector('.import-remote-port');
      port.value = existing.remote_port;
      port.dataset.fixed = 'true';
    }
  });
  updateImportCount();
}
function renderDetectedProxies() {
  $('detected-proxies').innerHTML = detectedProxies.length ? detectedProxies.map((item, index) => `<button type="button" class="proxy-choice" data-proxy-index="${index}">${escapeHtml(item.proxy.kind.toUpperCase())} ${escapeHtml(item.proxy.host)}:${item.proxy.port} · ${escapeHtml(item.source)}</button>`).join('') : '<span class="field-help">没有检测到本机代理，请手动填写。</span>';
}
function selectImportProxy(item, button) {
  $('import-proxy-kind').value = item.proxy.kind; $('import-proxy-host').value = item.proxy.host; $('import-proxy-port').value = item.proxy.port;
  document.querySelectorAll('.import-host-row').forEach(row => {
    if (row.querySelector('[data-import-index]').checked) setRowProxy(row, item.proxy);
  });
  document.querySelectorAll('.proxy-choice').forEach(choice => choice.classList.remove('active')); button?.classList.add('active');
}
async function openImport() {
  $('import-modal').hidden = false; $('import-path').value = '~/.ssh/config'; importCandidates = []; showImportError(''); renderImportHosts();
  try { detectedProxies = await invoke('detect_proxies'); renderDetectedProxies(); } catch { detectedProxies = []; renderDetectedProxies(); }
}
function closeImport() { scanVersion++; $('scan-import').disabled = false; $('import-modal').hidden = true; }
function defaultProxyTests() { return [{ id: 'google', name: 'Google', icon: 'G', url: 'https://www.google.com/generate_204' }, { id: 'github', name: 'GitHub', icon: '⌘', url: 'https://github.com/' }]; }
function proxyEnvironment(host) {
  const scheme = host.local_proxy.kind === 'socks5' ? 'socks5h' : host.local_proxy.kind === 'https' ? 'https' : 'http';
  const endpoint = `${scheme}://127.0.0.1:${host.remote_port}`;
  return `export https_proxy=${endpoint} http_proxy=${endpoint} all_proxy=${endpoint}`;
}
async function copyText(text, success) {
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    const input = document.createElement('textarea');
    input.value = text;
    document.body.appendChild(input);
    input.select();
    try {
      if (!document.execCommand('copy')) throw Error();
    } catch {
      message('无法写入剪贴板，请手动复制 ' + text, true);
      return false;
    } finally { input.remove(); }
  }
  message(success);
  return true;
}
function copyProxyEnvironment(host) {
  return copyText(proxyEnvironment(host), '目标环境变量已复制');
}
function proxyTestRows() { return [...document.querySelectorAll('.proxy-test-editor')].map((row) => ({ id: row.dataset.id, name: row.querySelector('.proxy-test-name').value.trim(), icon: row.querySelector('.proxy-test-icon').value.trim(), url: row.querySelector('.proxy-test-url').value.trim() })); }
function renderProxyTestEditors(tests) {
  const container = $('proxy-test-editors');
  container.innerHTML = '';
  for (const test of tests) {
    const row = document.createElement('div');
    row.className = 'proxy-test-editor'; row.dataset.id = test.id;
    row.innerHTML = `<label class="proxy-test-icon-field">图标<input class="proxy-test-icon" maxlength="8" value="${escapeHtml(test.icon)}" /></label><label>名称<input class="proxy-test-name" maxlength="64" value="${escapeHtml(test.name)}" /></label><label class="proxy-test-url-field">测试地址<input class="proxy-test-url" type="url" maxlength="2048" value="${escapeHtml(test.url)}" /></label><button type="button" class="text-button small proxy-test-remove" title="删除测试目标">删除</button>`;
    container.appendChild(row);
  }
}
function renderProxyTestResults(tests) {
  const container = $('proxy-test-results');
  const busy = tests.some(test => proxyInFlight.has(`${selectedId}:${test.id}`));
  $('test-all-proxy').disabled = !tests.length || busy;
  container.innerHTML = tests.length ? tests.map((test) => { const key = `${selectedId}:${test.id}`; const testing = proxyInFlight.has(key); return `<article class="proxy-test-result" data-test-id="${escapeHtml(test.id)}"><span class="proxy-result-icon">${escapeHtml(test.icon)}</span><div class="proxy-result-copy"><strong>${escapeHtml(test.name)}</strong><small>${escapeHtml(test.url)}</small></div><span class="proxy-result-latency">${escapeHtml(proxyResults.get(key) || '未测试')}</span><button type="button" class="secondary-button small proxy-run-test" ${testing ? 'disabled' : ''}>${testing ? '测试中…' : '测试'}</button></article>`; }).join('') : '<p class="field-help">还没有测试目标，请到配置页添加。</p>';
}
const tabs = document.querySelectorAll('#dashboard [data-tab]');
let activeTab = 'overview';
function setTab(name) {
  activeTab = name;
  const overview = name === 'overview';
  if (overview) {
    selectedId = null;
    $('id').value = '';
    document.querySelectorAll('.host-item').forEach((item) => item.classList.remove('selected'));
  }
  mirrors.selectHost(selectedId);
  $('welcome').hidden = !overview;
  $('editor').hidden = overview || name === 'connections';
  tabs.forEach(tab => {
    if (tab.dataset.tab === name) tab.setAttribute('aria-current', 'page');
    else tab.removeAttribute('aria-current');
    if (['operations', 'mirrors'].includes(tab.dataset.tab)) tab.disabled = !selectedId;
  });
  document.querySelectorAll('[data-panel]').forEach((panel) => { panel.hidden = panel.dataset.panel !== name; });
  const tabLabel = document.querySelector(`#dashboard [data-tab="${name}"]`)?.textContent || name;
  $('breadcrumb').textContent = overview ? '工作台' : name === 'connections' ? tabLabel : `${$('editor-title').textContent} · ${tabLabel}`;
  $('host-form').hidden = name === 'mirrors';
  if (name === 'mirrors') mirrors.open(hosts.find(entry => entry.host.id === selectedId));
  $('workspace').scrollTop = 0;
}
function emptyForm(tab = 'basic') {
  formDirty = false;
  $('new-template-card').hidden = false;
  $('new-template').replaceChildren(new Option('仅保存主机', ''),
    ...mirrors.templates().map(t => new Option(t.name, t.name)));
  $('docker-config').value = '';
  $('test-ssh').disabled = $('test-proxy').disabled = true;
  selectedId = null; $('host-form').reset(); $('id').value = `host-${Date.now()}`; $('port').value = 22; $('remote-port').value = 18080; $('auto-reconnect').checked = true; $('proxy-host').value = '127.0.0.1'; $('proxy-port').value = 7890;
  renderProxyTestEditors(defaultProxyTests()); renderProxyTestResults(defaultProxyTests());
  $('editor-title').textContent = '新增主机'; $('editor-subtitle').textContent = '配置 SSH 连接和本地代理来源'; $('connection-badge').className = 'status-badge stopped'; $('connection-status').textContent = '未连接'; $('delete').hidden = true; document.querySelectorAll('.host-item').forEach((item) => item.classList.remove('selected'));
  $('generate-docker').disabled = true;
  setTab(tab);
  updateRoutePreview();
  renderPortCheck();
}
function edit(item, tab = 'basic') {
  const {host} = item;
  $('new-template-card').hidden = true;
  formDirty = false;
  $('docker-config').value = $('docker-daemon-config').value = '';
  selectedId = host.id; $('id').value = host.id; $('name').value = host.name; $('host').value = host.host; $('username').value = host.username; $('port').value = host.port; $('remote-port').value = host.remote_port; $('auto-connect').checked = !!host.auto_connect; $('auto-reconnect').checked = host.auto_reconnect; $('identity-file').value = host.identity_file || ''; $('ssh-config').value = host.ssh_config || ''; $('proxy-jump').value = host.proxy_jump || ''; $('docker-mirrors').value = (host.docker_registry_mirrors || []).join('\n');
  renderProxyTestEditors(host.proxy_tests || defaultProxyTests()); renderProxyTestResults(host.proxy_tests || defaultProxyTests());
  $('proxy-kind').value = host.local_proxy.kind; $('proxy-host').value = host.local_proxy.host; $('proxy-port').value = host.local_proxy.port; $('editor-title').textContent = host.name; $('editor-subtitle').textContent = `${host.username}@${host.host}:${host.port}`; $('delete').hidden = false;
  setTab(tab);
  updateActions(item);
  document.querySelectorAll('.host-item').forEach((item) => item.classList.toggle('selected', item.dataset.id === host.id));
}
function isLegacyShell(change) {
  return !!change && !change.pending && !change.owner_id;
}
function updateActions({host, status, error, traffic, forward_failed}) {
  const running = status === 'connected';
  const connecting = status === 'connecting';
  const reconnecting = status === 'reconnecting';
  const applied = host.applied_changes.find(change => change.target === 'shell');
  const busy = shellInFlight.has(host.id);
  $('test-ssh').disabled = formDirty;
  const firstProxyTest = host.proxy_tests?.[0]?.id;
  $('test-proxy').disabled = formDirty || !running || (firstProxyTest && proxyInFlight.has(`${selectedId}:${firstProxyTest}`));
  $('start').disabled = formDirty || running || connecting || reconnecting;
  $('stop').disabled = !running && !connecting && !reconnecting;
  const legacy = isLegacyShell(applied);
  $('apply-shell').textContent = legacy ? '升级为命令模式' : '应用到 Shell';
  $('apply-shell').disabled = formDirty || !running || (!!applied && !legacy) || busy;
  $('shell-description').textContent = legacy ? '旧版会自动设置代理，升级后可手动启停'
    : applied && !applied.pending ? '仅当前终端生效，关闭代理保留隧道' : '安装 Bash 命令，按需开启当前终端代理';
  $('shell-usage').hidden = legacy || !!applied?.pending;
  $('apply-shell').setAttribute('aria-describedby', $('shell-usage').hidden ? 'shell-description' : 'shell-usage');
  $('copy-activate').hidden = !applied || legacy || !!applied.pending;
  $('copy-activate').disabled = busy || !running || formDirty;
  $('remove-shell').disabled = !applied || busy;
  $('generate-docker').disabled = formDirty;
  const shellStatus = busy ? '正在处理 Shell 配置…' : applied?.pending ? 'Shell 结果待确认，请移除并恢复'
    : !applied ? 'Shell 未配置' : legacy ? '旧版 Shell 自动代理'
    : running ? 'Shell 命令已安装' : 'Shell 命令已安装，隧道未连接';
  const issue = running ? traffic?.error : error;
  const issueLabel = forward_failed ? '远程端口转发失败' : issue;
  $('shell-status').textContent = issueLabel ? `${shellStatus} · ${issueLabel}` : shellStatus;
  $('shell-status').title = issue || '';
  $('shell-status').classList.toggle('warning', !!issue || !!applied?.pending || legacy);
  const badge = $('connection-badge');
  badge.className = `status-badge ${status}`;
  badge.title = error || '';
  $('connection-status').textContent = status === 'connected' ? '隧道已连接' : status === 'connecting' ? '正在连接' : status === 'reconnecting' ? '正在重连' : '未连接';
  $('dirty').hidden = !formDirty;
  renderProxyTestResults(host.proxy_tests || defaultProxyTests());
  updateRoutePreview();
  renderPortCheck();
}
function updateRoutePreview() { const proxyHost = value('proxy-host') || '127.0.0.1'; const proxyPort = value('proxy-port') || '7890'; const remotePort = value('remote-port') || '18080'; $('route-preview').innerHTML = `${escapeHtml(proxyHost)}:${escapeHtml(proxyPort)} <b>→ SSH →</b> 127.0.0.1:${escapeHtml(remotePort)}`; }
function proxyEndpoint(host) { const scheme = host.local_proxy.kind === 'socks5' ? 'socks5' : host.local_proxy.kind; return `${scheme}://${host.local_proxy.host}:${host.local_proxy.port}`; }
function formatBytes(bytes = 0) { if (bytes < 1024) return `${bytes} B`; const units = ['KB', 'MB', 'GB', 'TB']; let value = bytes; let unit = -1; do { value /= 1024; unit++; } while (value >= 1024 && unit < units.length - 1); return `${value.toFixed(value >= 10 ? 1 : 2)} ${units[unit]}`; }
function trafficChart(traffic = {}) { const samples = traffic.samples || []; if (!samples.length) return ''; const max = Math.max(1, ...samples.flatMap(sample => [sample.up, sample.down])); return `<span class="traffic-chart" title="最近 30 秒吞吐"><i class="traffic-up">${samples.map(sample => `<b style="height:${Math.max(2, Math.round(sample.up / max * 18))}px"></b>`).join('')}</i><i class="traffic-down">${samples.map(sample => `<b style="height:${Math.max(2, Math.round(sample.down / max * 18))}px"></b>`).join('')}</i></span>`; }
function formatDuration(start) { if (!start) return '—'; const seconds = Math.max(0, Math.floor(Date.now() / 1000 - start)); const hours = Math.floor(seconds / 3600); const minutes = Math.floor(seconds % 3600 / 60); return `${hours ? `${hours}h ` : ''}${minutes}m ${seconds % 60}s`; }
function formatTimestamp(value) { return value ? new Date(value * 1000).toLocaleString([], { month: 'numeric', day: 'numeric', hour: '2-digit', minute: '2-digit' }) : '—'; }
function updateStreams(container, ids) {
  const remaining = new Set(ids.map(String));
  for (const button of [...container.children]) {
    if (!remaining.delete(button.dataset.streamId)) button.remove();
  }
  for (const id of remaining) {
    const button = document.createElement('button');
    button.type = 'button';
    button.className = 'stream-close';
    button.dataset.streamId = id;
    button.title = `断开 TCP ${id}`;
    button.textContent = `×${id}`;
    container.appendChild(button);
  }
}

function createConnectionRow(id) {
  const row = document.createElement('div');
  row.className = 'connection-row';
  row.setAttribute('role', 'button');
  row.tabIndex = 0;
  row.dataset.connectionId = id;
  row.innerHTML = `
    <span class="connection-host"><strong></strong><small></small></span>
    <span class="connection-address"></span><span class="connection-port"></span>
    <span class="connection-proxy"><b></b><small></small><span class="chart-slot"></span><span class="streams"></span></span>
    <span class="connection-status"><i></i><span></span></span><span class="connection-arrow">›</span>`;
  return row;
}

function setText(element, text) {
  if (element.textContent !== text) element.textContent = text;
}

function renderConnections() {
  const active = hosts.filter(item => item.status === 'connected' || item.status === 'connecting' || item.status === 'reconnecting');
  const closed = hosts.filter(item => item.status === 'stopped' || item.status === 'neverconnected');
  $('active-connection-count').textContent = active.length;
  $('closed-connection-count').textContent = closed.length;
  const stateHosts = connectionState === 'active' ? active : closed;
  const kind = $('connection-kind-filter').value;
  const query = $('connection-search').value.trim().toLowerCase();
  const filtered = stateHosts.filter(item => {
    const host = item.host;
    const matchesKind = kind === 'all' || item.status === kind;
    const haystack = `${host.name} ${host.host} ${host.username} ${host.remote_port} ${host.local_proxy.host} ${host.local_proxy.port}`.toLowerCase();
    return matchesKind && (!query || haystack.includes(query));
  });
  const list = $('connection-list');
  const rows = new Map([...list.children].map(row => [row.dataset.connectionId, row]));
  const visible = new Set(filtered.map(item => item.host.id));
  for (const [id, row] of rows) if (!visible.has(id)) row.remove();
  filtered.forEach((item, index) => {
    const host = item.host;
    const status = item.status === 'connected' ? '活跃' : item.status === 'connecting' ? '连接中' : item.status === 'reconnecting' ? `重连中${item.retry_in ? ` · ${item.retry_in}s` : ''}` : item.status === 'neverconnected' ? '未连接' : '已关闭';
    const statusClass = item.status === 'connected' ? 'online' : item.status === 'connecting' ? 'connecting' : item.status === 'reconnecting' ? 'reconnecting' : 'closed';
    const traffic = item.traffic || {};
    const issue = item.status === 'connected' ? traffic.error : item.error;
    const details = item.status === 'connected'
      ? [formatDuration(item.connected_at), `↑${formatBytes(traffic.up)} ↓${formatBytes(traffic.down)}`, `↑${formatBytes(traffic.up_rate)}/s ↓${formatBytes(traffic.down_rate)}/s`]
      : [`${item.reconnect_count || 0} 次重连`, `上次断开 ${formatTimestamp(item.disconnected_at)}`];
    details.push(`${traffic.streams?.length || 0} TCP`);
    const row = rows.get(host.id) || createConnectionRow(host.id);
    if (list.children[index] !== row) list.insertBefore(row, list.children[index] || null);
    setText(row.querySelector('.connection-host strong'), host.name);
    setText(row.querySelector('.connection-host small'), item.history?.length
      ? `${item.history.length} 次历史会话 · ${item.history[0].reason}` : `${item.reconnect_count || 0} 次重连`);
    setText(row.querySelector('.connection-address'), `${host.host}:${host.port}`);
    setText(row.querySelector('.connection-port'), `127.0.0.1:${host.remote_port}`);
    const proxy = row.querySelector('.connection-proxy');
    setText(proxy.firstElementChild, proxyEndpoint(host));
    const stats = proxy.querySelector('small');
    while (stats.children.length > details.length) stats.lastElementChild.remove();
    details.forEach((text, i) => setText(stats.children[i] || stats.appendChild(document.createElement('span')), text));
    let warning = proxy.querySelector('.connection-issue');
    if (issue) {
      if (!warning) {
        warning = document.createElement('span');
        warning.className = 'connection-issue';
        stats.after(warning);
      }
      setText(warning, issue);
    } else warning?.remove();
    const chart = proxy.querySelector('.chart-slot');
    const samples = JSON.stringify(traffic.samples || []);
    if (chart.dataset.samples !== samples) {
      chart.dataset.samples = samples;
      chart.innerHTML = trafficChart(traffic);
    }
    updateStreams(proxy.querySelector('.streams'), traffic.streams || []);
    const badge = row.querySelector('.connection-status');
    badge.className = `connection-status ${statusClass}`;
    badge.title = issue || '';
    setText(badge.lastElementChild, status);
  });
  $('connection-empty').hidden = filtered.length !== 0;
}
function render() {
  $('hosts').innerHTML = ''; $('empty').hidden = hosts.length !== 0; $('host-count').textContent = hosts.length;
  for (const item of hosts) {
    const card = document.createElement('div');
    card.className = `host-item ${item.host.id === selectedId ? 'selected' : ''}`;
    card.dataset.id = item.host.id;
    const state = item.status === 'reconnecting' ? `重连中…${item.retry_in ? ` ${item.retry_in}s` : ''}` : item.status === 'connecting' ? '连接中…' : item.status === 'neverconnected' ? '未连接' : (item.status === 'connected' ? '隧道运行中' : '已停止');
    card.title = item.error || '';
    const tunnelRunning = item.status === 'connected' || item.status === 'connecting' || item.status === 'reconnecting';
    const tunnelTip = tunnelRunning ? '停止 SSH 隧道' : '开启 SSH 隧道';
    const applied = item.host.applied_changes.find(change => change.target === 'shell');
    const busy = shellInFlight.has(item.host.id);
    const shellTip = applied ? '移除 Shell 配置' : '安装 Shell 代理命令';
    const shellLabel = busy ? ' · Shell 处理中' : applied?.pending ? ' · Shell 待确认'
      : isLegacyShell(applied) ? ' · 旧版 Shell' : applied ? ' · 命令已安装' : '';
    card.innerHTML = `<button class="host-summary" type="button"><strong>${escapeHtml(item.host.name)}</strong><span>${escapeHtml(item.host.username)}@${escapeHtml(item.host.host)}</span><em class="${item.status === 'connected' ? 'online' : ''}">${state}${shellLabel}</em></button><div class="host-quick-actions"><button type="button" data-action="tunnel" data-tooltip="${tunnelTip}" aria-label="${tunnelTip}" title="${tunnelTip}">${tunnelRunning ? '■' : '▶'}</button><button type="button" data-action="ssh" data-tooltip="测试 SSH 连接" aria-label="测试 SSH 连接" title="测试 SSH 连接">SSH</button><button type="button" data-action="proxy" data-tooltip="打开代理延迟测试" aria-label="打开代理延迟测试" title="打开代理延迟测试">⇄</button><button type="button" data-action="shell" ${busy || (!applied && item.status !== 'connected') ? 'disabled' : ''} data-tooltip="${shellTip}" aria-label="${shellTip}" title="${shellTip}">$</button><button type="button" data-action="env" data-tooltip="复制目标环境变量" aria-label="复制目标环境变量" title="复制目标环境变量">⧉</button><button type="button" data-action="docker" data-tooltip="Docker 配置" aria-label="Docker 配置" title="Docker 配置">▣</button><button type="button" data-action="edit" data-tooltip="编辑主机配置" aria-label="编辑主机配置" title="编辑主机配置">⚙</button></div>`;
    card.onclick = async (event) => {
      const action = event.target.closest('[data-action]')?.dataset.action;
      if (!action) return openHost(item, 'operations');
      event.stopPropagation();
      await quickAction(item, action);
    };
    $('hosts').appendChild(card);
  }
  if (activeTab === 'connections') renderConnections();
}
async function openHost(item, tab) {
  if (selectedId === item.host.id && activeTab === tab) return;
  if (await canSwitch()) edit(hosts.find(entry => entry.host.id === item.host.id) || item, tab);
}

async function changeTunnel(id, start) {
  if (!id) return;
  try {
    await invoke(start ? 'start_tunnel' : 'stop_tunnel', { id });
    if (start) {
      portChecks.delete(id);
      startingTunnels.add(id);
      message('正在等待 SSH 远程转发确认…', false, true);
    } else {
      startingTunnels.delete(id);
      message('SSH 隧道已停止');
    }
    await refresh();
  } catch (error) { message(String(error), true); }
}

function reportTunnelStarts(next) {
  for (const id of startingTunnels) {
    const item = next.find(entry => entry.host.id === id);
    if (item?.status === 'connecting') continue;
    startingTunnels.delete(id);
    if (!item) continue;
    const name = item.host.name;
    if (item.status === 'connected') message(`「${name}」SSH 隧道已开启`);
    else if (item.error || item.status === 'reconnecting') {
      const action = item.status === 'reconnecting' ? '正在重连' : '连接失败';
      message(`「${name}」${action} · ${item.error || '未收到远程转发确认'}`, true);
    }
  }
}

async function changeShell(id, apply) {
  if (!id || shellInFlight.has(id)) return;
  const item = hosts.find(entry => entry.host.id === id);
  if (!item) return;
  if (apply && (item.status !== 'connected' || (id === selectedId && formDirty))) {
    return message('请先保存配置并等待 SSH 隧道连接成功', true);
  }
  const applied = item.host.applied_changes.find(change => change.target === 'shell');
  const upgrade = apply && isLegacyShell(applied);
  if (upgrade && !await confirmAction('升级为命令模式？',
    '将核对原操作记录，并把旧版自动代理替换为 Bash 函数。已有终端会保留旧的代理变量，升级后请重新登录服务器。', '确认升级', false)) return;
  if (!apply && !await confirmAction(`移除「${item.host.name}」的 Shell 配置？`,
    '将检查配置归属并保留外部修改。已打开的终端不受影响。', '移除并恢复')) return;
  shellInFlight.add(id);
  render();
  if (id === selectedId) updateActions(item);
  try {
    const result = await invoke(apply ? 'apply_shell' : 'remove_shell', { id });
    message(upgrade ? '已升级。请重新登录服务器，再用 pg 开启代理，upg 关闭。'
      : apply ? '命令已安装。新终端直接用 pg 开启、upg 关闭。已有终端请先执行一次 source ~/.bashrc。' : result);
  } catch (error) {
    const detail = String(error);
    if (detail.startsWith('Shell 配置冲突：') && !$('confirm-dialog').open) {
      confirmAction(`「${item.host.name}」的 Shell 配置冲突`, detail.slice('Shell 配置冲突：'.length),
        '复制环境变量', false).then(copy => { if (copy) return copyProxyEnvironment(item.host); });
    } else message(detail, true);
  }
  finally {
    shellInFlight.delete(id);
    await refresh();
    render();
  }
}

async function quickAction(item, action) {
  const id = item.host.id;
  if (action === 'env') return copyProxyEnvironment(item.host);
  if (action === 'edit' || action === 'docker') return openHost(item, action === 'edit' ? 'basic' : 'docker');
  if (action === 'proxy') return openHost(item, 'operations');
  if (action === 'tunnel') return changeTunnel(id, !['connected', 'connecting', 'reconnecting'].includes(item.status));
  if (action === 'shell') {
    const applied = item.host.applied_changes.some(change => change.target === 'shell');
    return changeShell(id, !applied);
  }
  if (action === 'ssh') {
    try { message(await invoke('test_ssh', { id })); }
    catch (error) { message(String(error), true); }
  }
}

async function refresh() {
  const version = ++refreshVersion;
  try {
    const next = await invoke('list_hosts');
    if (version !== refreshVersion) return;
    refreshError = '';
    reportTunnelStarts(next);
    const sidebarChanged = next.length !== hosts.length || next.some((item, index) => {
      const old = hosts[index];
      return item.status !== old.status || item.error !== old.error || item.retry_in !== old.retry_in
        || JSON.stringify(item.host) !== JSON.stringify(old.host);
    });
    hosts = next;
    for (const item of hosts) {
      const id = item.host.id;
      if (tunnelActive(item)) portChecks.delete(id);
      if (item.forward_failed && !portChecks.has(id)) checkPort(item.host, true);
    }
    if (sidebarChanged) render();
    else if (activeTab === 'connections') renderConnections();
    $('last-refresh').textContent = `刚刚同步 · ${new Date().toLocaleTimeString([], {hour: '2-digit', minute: '2-digit'})}`;
    const current = hosts.find(item => item.host.id === selectedId);
    if (current) updateActions(current);
    if (current) mirrors.updateTunnel(current);
  } catch (error) {
    if (version !== refreshVersion) return;
    $('last-refresh').textContent = '同步失败';
    if (refreshError !== String(error)) message(String(error), true);
    refreshError = String(error);
  }
}
function formHost() { return { id: value('id'), name: value('name'), host: value('host'), port: Number(value('port')), username: value('username'), identity_file: value('identity-file') || null, ssh_config: value('ssh-config') || null, proxy_jump: value('proxy-jump') || null, docker_registry_mirrors: $('docker-mirrors').value.split('\n').map(item => item.trim()).filter(Boolean), remote_port: Number(value('remote-port')), auto_connect: $('auto-connect').checked, auto_reconnect: $('auto-reconnect').checked, applied_changes: [], proxy_tests: proxyTestRows(), local_proxy: { kind: value('proxy-kind'), host: value('proxy-host'), port: Number(value('proxy-port')) } }; }
function tunnelActive(item) {
  return ['connected', 'connecting', 'reconnecting'].includes(item?.status);
}
function portKey(host) {
  return JSON.stringify([host.id, host.host, host.username, host.port, host.remote_port,
    host.ssh_config || '', host.identity_file || '', host.proxy_jump || '']);
}
function portDescription(check) {
  if (check.pending) return '正在通过 SSH 检测远程端口…';
  if (check.error) return '端口检测失败 · ' + check.error;
  const {port, state, suggestion, verified} = check.result;
  const reason = {
    available: verified ? '可以绑定' : '未发现监听',
    busy: '已被占用', denied: '没有绑定权限', reserved: '已由同一服务器的其他主机配置使用',
  }[state];
  let text = `远程端口 ${port} ${reason}。`;
  if (suggestion) text += `建议使用 ${suggestion}。`;
  if (check.automatic && state === 'available') text += '请检查 SSH 服务端的转发权限。';
  if (!verified) text += '仅检查监听列表，结果供参考。';
  return text;
}
function renderPortCheck() {
  const item = hosts.find(entry => entry.host.id === selectedId);
  const host = formHost();
  const check = portChecks.get(host.id);
  const active = tunnelActive(item);
  const matches = !active && check?.key === portKey(host);
  $('check-port').disabled = active || !!(matches && check.pending);
  $('check-port').title = active ? '请先停止本机隧道，再检测端口' : '通过 SSH 检测远程 127.0.0.1 上的端口';
  for (const id of ['port-report', 'tunnel-port-report']) {
    const report = $(id);
    report.hidden = !matches || (id === 'tunnel-port-report' && !item);
    if (report.hidden) continue;
    const suggested = check.result?.suggestion;
    const protectedShell = item?.host.applied_changes.some(change => change.target === 'shell');
    let text = portDescription(check);
    if (suggested && protectedShell) text += '更换端口前请先移除并恢复 Shell 配置。';
    setText(report.querySelector('span'), text);
    report.classList.toggle('warning', !check.pending && (check.automatic || check.result?.state !== 'available'));
    const button = report.querySelector('button');
    button.hidden = !suggested || protectedShell;
    if (!button.hidden) setText(button, id === 'port-report' ? `填入端口 ${suggested}` : `填入 ${suggested} 并查看配置`);
  }
}
async function checkPort(host, automatic = false) {
  const check = {key: portKey(host), automatic, pending: true};
  portChecks.set(host.id, check);
  if (value('id') === host.id) renderPortCheck();
  try {
    check.result = await invoke('check_remote_port', { host });
  } catch (error) { check.error = String(error); }
  check.pending = false;
  if (portChecks.get(host.id) !== check) return;
  if (value('id') === host.id) renderPortCheck();
  if (automatic) message(`「${host.name}」${portDescription(check)}`, true);
}
$('check-port').onclick = () => checkPort(formHost());
for (const button of document.querySelectorAll('.port-report button')) {
  button.onclick = () => {
    const host = formHost();
    const check = portChecks.get(host.id);
    if (check?.key !== portKey(host) || !check.result?.suggestion) return;
    setTab('basic');
    const field = $('remote-port');
    field.value = check.result.suggestion;
    field.dispatchEvent(new Event('input', {bubbles: true}));
    field.focus();
    message('已填入建议端口，请确认并保存主机后再启动隧道。');
  };
}
function showStartupSettings(settings) {
  $('autostart').checked = settings.autostart;
  $('autostart').disabled = false;
  $('tray-status').textContent = settings.tray
    ? '隧道将在后台继续运行。从系统托盘或菜单栏打开 ProxyGo，或选择「退出并停止全部隧道」。'
    : '系统托盘不可用。关闭窗口会退出应用并停止隧道。';
}
let startupVersion = 0;
async function syncStartup(enabled) {
  const version = ++startupVersion;
  const toggle = $('autostart');
  toggle.disabled = true;
  $('startup-error').hidden = true;
  try {
    const settings = enabled === undefined ? await invoke('startup_settings')
      : await invoke('set_autostart', { enabled });
    if (version === startupVersion) showStartupSettings(settings);
  } catch (error) {
    if (version !== startupVersion) return;
    if (enabled !== undefined) {
      toggle.checked = !enabled;
      toggle.disabled = false;
    } else {
      $('tray-status').textContent = '暂时无法获取托盘状态。';
    }
    $('startup-error').textContent = String(error);
    $('startup-error').hidden = false;
  }
}
$('open-startup').onclick = () => {
  const names = hosts.filter(item => item.host.auto_connect).map(item => item.host.name);
  $('startup-hosts').textContent = names.length ? names.join('、') : '暂未选择主机';
  $('tray-status').textContent = '正在读取托盘状态…';
  $('startup-dialog').showModal();
  syncStartup();
};
$('autostart').onchange = () => syncStartup($('autostart').checked);
$('close-startup').onclick = () => $('startup-dialog').close();
$('copy-activate').onclick = () => copyText('source ~/.bashrc && pg', '激活命令已复制，请在远程 Bash 中粘贴执行。');

function confirmAction(title, detail, action, destructive = true) {
  const dialog = $('confirm-dialog');
  $('confirm-title').textContent = title;
  $('confirm-detail').textContent = detail;
  $('confirm-action').textContent = action;
  $('confirm-action').className = destructive ? 'delete-button' : 'primary-button small';
  dialog.returnValue = '';
  dialog.showModal();
  return new Promise(resolve => {
    dialog.addEventListener('close', () => resolve(dialog.returnValue === 'accept'), { once: true });
  });
}
async function canSwitch() {
  if (!formDirty) return true;
  if (!await confirmAction('放弃未保存的修改？', '切换后，当前主机的修改将丢失。', '放弃修改')) return false;
  const current = hosts.find(item => item.host.id === selectedId);
  if (current) edit(current, activeTab);
  else emptyForm(activeTab);
  return true;
}
$('host-form').addEventListener('input', () => {
  formDirty = true;
  $('docker-config').value = $('docker-daemon-config').value = '';
  const current = hosts.find(item => item.host.id === selectedId);
  if (current) updateActions(current);
  else renderPortCheck();
  updateRoutePreview();
});
$('add-proxy-test').onclick = () => {
  const tests = proxyTestRows();
  tests.push({ id: `test-${Date.now()}`, name: '新测试', icon: '●', url: 'https://' });
  renderProxyTestEditors(tests);
  formDirty = true;
};
$('proxy-test-editors').onclick = (event) => {
  if (!event.target.closest('.proxy-test-remove')) return;
  event.target.closest('.proxy-test-editor').remove();
  formDirty = true;
};
$('host-form').onsubmit = async (event) => {
  event.preventDefault();
  const host = formHost();
  const template = !selectedId && value('new-template');
  try {
    await invoke('save_host', { host });
    portChecks.delete(host.id);
    await refresh();
    const current = hosts.find(item => item.host.id === host.id);
    if (current && value('id') === host.id && JSON.stringify(host) === JSON.stringify(formHost())) {
      if (template && template === value('new-template')) {
        edit(current, 'mirrors');
        return mirrors.initialize(template);
      }
      edit(current, activeTab);
    }
    message('主机已保存');
  } catch (error) { message(String(error), true); }
};
$('new-host').onclick = $('top-new').onclick = $('welcome-add').onclick = async () => { if (await canSwitch()) emptyForm(); };
$('import-hosts').onclick = async () => { if (await canSwitch()) openImport(); };
$('close-import').onclick = $('cancel-import').onclick = closeImport;
$('import-modal').onclick = (event) => { if (event.target === $('import-modal')) closeImport(); };
$('choose-import').onclick = async () => {
  try {
    const path = await invoke('choose_ssh_config');
    $('import-path').value = path; $('import-path').oninput();
  } catch (error) { showImportError(String(error)); }
};
$('import-path').oninput = () => {
  scanVersion++; importCandidates = []; renderImportHosts(); showImportError(''); $('scan-import').disabled = false;
};
$('scan-import').onclick = async () => {
  const version = ++scanVersion;
  importCandidates = []; renderImportHosts();
  showImportError(''); $('scan-import').disabled = true;
  try {
    const preview = await invoke('scan_ssh_config', { path: $('import-path').value.trim() });
    if (version !== scanVersion) return;
    $('import-path').value = preview.path; importCandidates = preview.hosts; renderImportHosts();
    if (!importCandidates.length) showImportError('未找到具体的 Host 别名');
  } catch (error) { if (version !== scanVersion) return; showImportError(String(error)); }
  $('scan-import').disabled = false;
};
$('import-remote-port').oninput = updateImportCount;
$('import-host-list').oninput = ({target}) => {
  if (target.matches('.import-remote-port')) target.dataset.fixed = 'true';
  updateImportCount();
};
for (const id of ['import-proxy-kind','import-proxy-host','import-proxy-port']) {
  $(id).oninput = () => selectImportProxy({proxy: importProxy()});
}
$('detected-proxies').onclick = (event) => { const button = event.target.closest('[data-proxy-index]'); if (button) selectImportProxy(detectedProxies[Number(button.dataset.proxyIndex)], button); };
$('confirm-import').onclick = async () => {
  $('confirm-import').disabled = true;
  try {
    const items = [...document.querySelectorAll('#import-host-list input[data-import-index]:checked')].map(input => importItem(Number(input.dataset.importIndex)));
    const result = await invoke('import_ssh_hosts', { items });
    closeImport(); await refresh();
    const current = hosts.find(item => item.host.id === selectedId);
    if (current && items.some(item => item.candidate.existing_id === selectedId)) edit(current, activeTab);
    message(`已导入 ${result.imported} 台主机，跳过 ${result.skipped} 台`);
  } catch (error) { showImportError(String(error)); updateImportCount(); }
};
$('open-health').onclick = async () => {
  if (!selectedId || !await canSwitch()) return;
  setTab('mirrors');
  mirrors.selectView('health');
};
$('home-button').onclick = async () => { if (await canSwitch()) setTab('overview'); };
tabs.forEach(tab => {
  tab.onclick = async () => {
    const name = tab.dataset.tab;
    if (name === activeTab) return;
    if (!await canSwitch()) return;
    if (!selectedId) emptyForm(name);
    else setTab(name);
  };
});
document.querySelector('[data-tab="connections"]').onclick = async () => {
  if (activeTab === 'connections') return;
  if (!await canSwitch()) return;
  setTab('connections'); renderConnections();
};
document.querySelectorAll('[data-connection-state]').forEach(button => {
  button.onclick = () => { connectionState = button.dataset.connectionState; document.querySelectorAll('[data-connection-state]').forEach(item => item.classList.toggle('active', item === button)); renderConnections(); };
});
$('connection-kind-filter').onchange = $('connection-search').oninput = renderConnections;
$('refresh-connections').onclick = () => { refreshError = ''; return refresh(); };
$('connection-list').onkeydown = event => {
  if (event.target.matches('.connection-row') && ['Enter', ' '].includes(event.key)) {
    event.preventDefault();
    event.target.click();
  }
};
$('connection-list').onclick = (event) => {
  const row = event.target.closest('[data-connection-id]');
  const item = hosts.find(entry => entry.host.id === row?.dataset.connectionId);
  const stream = event.target.closest('[data-stream-id]');
  if (stream && item) {
    event.stopPropagation();
    invoke('close_stream', { id: item.host.id, stream: Number(stream.dataset.streamId) }).then(refresh).catch(error => message(String(error), true));
    return;
  }
  if (item) openHost(item, 'operations');
};
$('stop-all-connections').onclick = async () => {
  const running = hosts.filter(item => item.status === 'connected' || item.status === 'connecting' || item.status === 'reconnecting');
  if (!running.length) return message('没有运行中的 SSH 隧道');
  if (!await confirmAction('停止全部 SSH 隧道？', `将停止当前 ${running.length} 条隧道及其 TCP 转发连接。`, '停止全部')) return;
  for (const item of running) {
    try { await invoke('stop_tunnel', { id: item.host.id }); startingTunnels.delete(item.host.id); } catch (error) { message(String(error), true); return; }
  }
  await refresh(); message(`已停止 ${running.length} 条 SSH 隧道`);
};
$('host-form').addEventListener('invalid', event => {
  const panel = event.target.closest('[data-panel]');
  if (panel?.hidden) setTab(panel.dataset.panel);
}, true);
$('close-message').onclick = () => { clearTimeout(messageTimer); $('message').hidden = true; };
$('refresh').onclick = () => { refreshError = ''; return refresh(); };
$('delete').onclick = async () => {
  const id = selectedId;
  const host = hosts.find(item => item.host.id === id)?.host;
  if (!host) return message('请先选择主机', true);
  if (host.applied_changes.some(change => change.target.startsWith('mirror:'))) return message('请先在「镜像源」页扫描并恢复已管理的源，再删除主机。', true);
  if (host.applied_changes.length) return message('请先在「操作」页点击 Shell 环境下的「移除并恢复」，再删除主机。', true);
  if (!await confirmAction(`删除主机「${host.name}」？`, '将停止该主机的隧道并从 ProxyGo 移除记录。本机 SSH Config 文件会保留。', '确认删除')) return;
  $('delete').disabled = true;
  try {
    await invoke('delete_host', { id });
    portChecks.delete(id);
    if (selectedId === id) {
      selectedId = null;
      formDirty = false;
      $('host-form').reset();
      $('id').value = '';
      setTab('overview');
    }
    await refresh();
    message('主机已删除');
  } catch (error) { message(String(error), true); }
  finally { $('delete').disabled = false; }
};
$('test-ssh').onclick = async () => { if (!selectedId) return message('请先保存并选择主机', true); try { message(await invoke('test_ssh', { id: selectedId })); } catch (error) { message(String(error), true); } };
$('test-proxy').onclick = async () => { const item = hosts.find(entry => entry.host.id === selectedId); const test = item?.host.proxy_tests?.[0]; if (!test) return message('没有配置代理测试目标', true); await runProxyTest(test); };
$('proxy-test-results').onclick = async (event) => {
  const button = event.target.closest('.proxy-run-test');
  if (!button) return;
  const item = hosts.find(entry => entry.host.id === selectedId);
  const test = item?.host.proxy_tests?.find(entry => entry.id === button.closest('[data-test-id]')?.dataset.testId);
  if (test) await runProxyTest(test);
};
async function runProxyTest(test) {
  if (!selectedId) return;
  const hostId = selectedId;
  const key = `${hostId}:${test.id}`;
  if (proxyInFlight.has(key)) return;
  proxyInFlight.add(key);
  proxyResults.set(key, '测试中…'); renderProxyTestResults(hosts.find(item => item.host.id === hostId)?.host.proxy_tests || []);
  try {
    const result = await invoke('test_proxy_target', { id: hostId, target: test });
    proxyResults.set(key, `${result.latency_ms} ms`);
  } catch (error) { proxyResults.set(key, '失败'); if (selectedId === hostId) message(String(error), true); }
  proxyInFlight.delete(key);
  renderProxyTestResults(hosts.find(item => item.host.id === selectedId)?.host.proxy_tests || []);
}
$('test-all-proxy').onclick = async () => {
  const id = selectedId;
  const tests = hosts.find(item => item.host.id === id)?.host.proxy_tests || [];
  for (const test of tests) {
    if (selectedId !== id) break;
    await runProxyTest(test);
  }
};
$('start').onclick = () => changeTunnel(selectedId, true);
$('stop').onclick = () => changeTunnel(selectedId, false);
$('apply-shell').onclick = () => changeShell(selectedId, true);
$('remove-shell').onclick = () => changeShell(selectedId, false);
async function generateDocker() {
  const id = selectedId;
  try {
    const config = await invoke('docker_config', { id });
    if (selectedId !== id || formDirty) return;
    $('docker-config').value = config.compose;
    $('docker-daemon-config').value = config.daemon;
    message('Docker runtime、build 和镜像加速配置已生成');
  } catch (error) { message(String(error), true); }
}
async function copyValue(id) { const text = $(id).value || $('docker-build-config').textContent; try { await navigator.clipboard.writeText(text); message('配置已复制'); } catch { $(id).focus(); $(id).select(); message('已选中配置，请按 ⌘C 或 Ctrl+C 复制'); } }
$('generate-docker').onclick = generateDocker;
$('copy-docker').onclick = () => copyValue('docker-config');
$('copy-daemon').onclick = () => copyValue('docker-daemon-config');
$('copy-build').onclick = () => copyValue('docker-build-config');
setTab('overview'); refresh();
setInterval(refresh, 1000);

