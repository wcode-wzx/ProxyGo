const invoke = window.__TAURI__.core.invoke;
let hosts = [];
let selectedId = null;
let formDirty = false;
let proxyResults = {};
const proxyInFlight = new Set();
let importCandidates = [];
let detectedProxies = [];
let connectionState = 'active';
const $ = (id) => document.getElementById(id);
const value = (id) => $(id).value.trim();
let messageTimer;
const message = (text, error = false) => { $('message-text').textContent = text; $('message').className = `toast ${error ? 'error' : ''}`; $('message').hidden = false; $('message').querySelector('.toast-icon').textContent = error ? '!' : '✓'; clearTimeout(messageTimer); messageTimer = setTimeout(() => { $('message').hidden = true; }, 6000); };
function escapeHtml(text) { const div = document.createElement('div'); div.textContent = text; return div.innerHTML; }
function importProxy() { return { kind: $('import-proxy-kind').value, host: $('import-proxy-host').value.trim(), port: Number($('import-proxy-port').value) }; }
function showImportError(text) { $('import-error').textContent = text; $('import-error').hidden = !text; }
function importItem(index) {
  const row = document.querySelector(`[data-import-index="${index}"]`)?.closest('.import-host-row');
  const candidate = importCandidates[index];
  return { candidate, proxy: { kind: row.querySelector('.import-kind').value, host: row.querySelector('.import-proxy-host').value.trim(), port: Number(row.querySelector('.import-proxy-port').value) }, remote_port: Number(row.querySelector('.import-remote-port').value), overwrite: row.querySelector('.import-overwrite')?.checked || false };
}
function updateImportCount() {
  const selected = document.querySelectorAll('#import-host-list input:checked').length;
  $('import-count').textContent = importCandidates.length ? `已选择 ${selected} / ${importCandidates.length} 台主机` : '尚未扫描主机';
  $('confirm-import').disabled = !selected || !importCandidates.length;
}
function renderImportHosts() {
  $('import-host-list').innerHTML = importCandidates.length ? importCandidates.map((candidate, index) => `<div class="import-host-row"><label class="import-host-select"><input type="checkbox" data-import-index="${index}" ${candidate.importable ? 'checked' : 'disabled'} /><span class="import-host-copy"><strong>${escapeHtml(candidate.alias)}${candidate.existing ? ' · 已存在' : ''}</strong><span>${escapeHtml(candidate.username || '未配置用户')}@${escapeHtml(candidate.hostname || '无法解析')}:${candidate.port}${candidate.proxy_jump ? ` · ProxyJump ${escapeHtml(candidate.proxy_jump)}` : ''}</span>${candidate.warning ? `<small>${escapeHtml(candidate.warning)}</small>` : ''}</span></label><div class="import-host-options"><select class="import-kind"><option value="http">HTTP</option><option value="https">HTTPS</option><option value="socks5">SOCKS5</option></select><input class="import-proxy-host" value="127.0.0.1" aria-label="代理地址" /><input class="import-proxy-port" type="number" min="1" max="65535" value="7890" aria-label="代理端口" /><input class="import-remote-port" type="number" min="1" max="65535" value="${18080 + index}" aria-label="远程端口" /><label class="import-overwrite-label" ${candidate.existing ? '' : 'hidden'}><input class="import-overwrite" type="checkbox" /> 更新已有</label></div></div>`).join('') : '<p class="field-help">没有找到可导入的具体 Host，或配置解析失败。</p>';
  updateImportCount();
}
function renderDetectedProxies() {
  $('detected-proxies').innerHTML = detectedProxies.length ? detectedProxies.map((item, index) => `<button type="button" class="proxy-choice" data-proxy-index="${index}">${escapeHtml(item.proxy.kind.toUpperCase())} ${escapeHtml(item.proxy.host)}:${item.proxy.port} · ${escapeHtml(item.source)}</button>`).join('') : '<span class="field-help">没有检测到本机代理，请手动填写。</span>';
}
function selectImportProxy(item, button) {
  $('import-proxy-kind').value = item.proxy.kind; $('import-proxy-host').value = item.proxy.host; $('import-proxy-port').value = item.proxy.port;
  document.querySelectorAll('.import-host-row').forEach(row => { row.querySelector('.import-kind').value = item.proxy.kind; row.querySelector('.import-proxy-host').value = item.proxy.host; row.querySelector('.import-proxy-port').value = item.proxy.port; });
  document.querySelectorAll('.proxy-choice').forEach(choice => choice.classList.remove('active')); button?.classList.add('active');
}
async function openImport() {
  $('import-modal').hidden = false; $('import-path').value = '~/.ssh/config'; importCandidates = []; showImportError(''); renderImportHosts();
  try { detectedProxies = await invoke('detect_proxies'); renderDetectedProxies(); } catch { detectedProxies = []; renderDetectedProxies(); }
}
function closeImport() { $('import-modal').hidden = true; }
function defaultProxyTests() { return [{ id: 'google', name: 'Google', icon: 'G', url: 'https://www.google.com/generate_204' }, { id: 'github', name: 'GitHub', icon: '⌘', url: 'https://github.com/' }]; }
function proxyEnvironment(host) {
  const scheme = host.local_proxy.kind === 'socks5' ? 'socks5' : host.local_proxy.kind === 'https' ? 'https' : 'http';
  const endpoint = `${scheme}://127.0.0.1:${host.remote_port}`;
  return `export https_proxy=${endpoint} http_proxy=${endpoint} all_proxy=${endpoint}`;
}
async function copyProxyEnvironment(host) {
  const text = proxyEnvironment(host);
  try {
    await navigator.clipboard.writeText(text);
    message('目标环境变量已复制');
  } catch {
    const input = document.createElement('textarea');
    input.value = text; document.body.appendChild(input); input.select(); document.execCommand('copy'); input.remove();
    message('目标环境变量已复制');
  }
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
  container.innerHTML = tests.length ? tests.map((test) => { const testing = proxyInFlight.has(`${selectedId}:${test.id}`); return `<article class="proxy-test-result" data-test-id="${escapeHtml(test.id)}"><span class="proxy-result-icon">${escapeHtml(test.icon)}</span><div class="proxy-result-copy"><strong>${escapeHtml(test.name)}</strong><small>${escapeHtml(test.url)}</small></div><span class="proxy-result-latency">${escapeHtml(proxyResults[test.id] || '未测试')}</span><button type="button" class="secondary-button small proxy-run-test" ${testing ? 'disabled' : ''}>${testing ? '测试中…' : '测试'}</button></article>`; }).join('') : '<p class="field-help">还没有测试目标，请到配置页添加。</p>';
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
  $('welcome').hidden = !overview;
  $('editor').hidden = overview || name === 'connections';
  tabs.forEach(tab => {
    if (tab.dataset.tab === name) tab.setAttribute('aria-current', 'page');
    else tab.removeAttribute('aria-current');
    if (tab.dataset.tab === 'operations') tab.disabled = !selectedId;
  });
  document.querySelectorAll('[data-panel]').forEach((panel) => { panel.hidden = panel.dataset.panel !== name; });
  const tabLabel = document.querySelector(`#dashboard [data-tab="${name}"]`)?.textContent || name;
  $('breadcrumb').textContent = overview ? '工作台' : `${$('editor-title').textContent} · ${tabLabel}`;
  $('workspace').scrollTop = 0;
}
function emptyForm(tab = 'basic') {
  formDirty = false;
  $('docker-config').value = '';
  $('test-ssh').disabled = $('test-proxy').disabled = true;
  selectedId = null; $('host-form').reset(); $('id').value = `host-${Date.now()}`; $('port').value = 22; $('remote-port').value = 18080; $('auto-reconnect').checked = true; $('proxy-host').value = '127.0.0.1'; $('proxy-port').value = 7890;
  proxyResults = {};
  renderProxyTestEditors(defaultProxyTests()); renderProxyTestResults(defaultProxyTests());
  $('editor-title').textContent = '新增主机'; $('editor-subtitle').textContent = '配置 SSH 连接和本地代理来源'; $('connection-badge').className = 'status-badge stopped'; $('connection-status').textContent = '未连接'; $('delete').hidden = true; document.querySelectorAll('.host-item').forEach((item) => item.classList.remove('selected'));
  $('generate-docker').disabled = true;
  setTab(tab);
  updateRoutePreview();
}
function edit(item, tab = 'basic') {
  const {host} = item;
  formDirty = false;
  $('docker-config').value = $('docker-daemon-config').value = '';
  selectedId = host.id; $('id').value = host.id; $('name').value = host.name; $('host').value = host.host; $('username').value = host.username; $('port').value = host.port; $('remote-port').value = host.remote_port; $('auto-reconnect').checked = host.auto_reconnect; $('identity-file').value = host.identity_file || ''; $('ssh-config').value = host.ssh_config || ''; $('proxy-jump').value = host.proxy_jump || ''; $('docker-mirrors').value = (host.docker_registry_mirrors || []).join('\n');
  renderProxyTestEditors(host.proxy_tests || defaultProxyTests()); renderProxyTestResults(host.proxy_tests || defaultProxyTests());
  $('proxy-kind').value = host.local_proxy.kind; $('proxy-host').value = host.local_proxy.host; $('proxy-port').value = host.local_proxy.port; $('editor-title').textContent = host.name; $('editor-subtitle').textContent = `${host.username}@${host.host}:${host.port}`; $('delete').hidden = false;
  setTab(tab);
  updateActions(item);
  document.querySelectorAll('.host-item').forEach((item) => item.classList.toggle('selected', item.dataset.id === host.id));
}
function updateActions({host, status, error}) {
  const running = status === 'connected';
  const reconnecting = status === 'reconnecting';
  const applied = host.applied_changes.some(change => change.target === 'shell');
  $('test-ssh').disabled = formDirty;
  const firstProxyTest = host.proxy_tests?.[0]?.id;
  $('test-proxy').disabled = formDirty || !running || (firstProxyTest && proxyInFlight.has(`${selectedId}:${firstProxyTest}`));
  $('start').disabled = formDirty || running || reconnecting;
  $('stop').disabled = !running && !reconnecting;
  $('apply-shell').disabled = formDirty || !running || applied;
  $('remove-shell').disabled = !applied;
  $('generate-docker').disabled = formDirty;
  $('shell-status').textContent = reconnecting ? '隧道重连中…' : (applied ? (running ? 'Shell 已配置' : 'Shell 已配置 · 隧道已停止，可重新开启或移除配置') : 'Shell 未配置');
  $('shell-status').title = error || '';
  if (error && reconnecting) $('shell-status').textContent += ` · ${error}`;
  const badge = $('connection-badge');
  badge.className = `status-badge ${status}`;
  badge.title = error || '';
  $('connection-status').textContent = status === 'connected' ? '隧道已连接' : status === 'reconnecting' ? '正在重连' : '未连接';
  $('dirty').hidden = !formDirty;
  renderProxyTestResults(host.proxy_tests || defaultProxyTests());
  updateRoutePreview();
}
function updateRoutePreview() { const proxyHost = value('proxy-host') || '127.0.0.1'; const proxyPort = value('proxy-port') || '7890'; const remotePort = value('remote-port') || '18080'; $('route-preview').innerHTML = `${escapeHtml(proxyHost)}:${escapeHtml(proxyPort)} <b>→ SSH →</b> 127.0.0.1:${escapeHtml(remotePort)}`; }
function proxyEndpoint(host) { const scheme = host.local_proxy.kind === 'socks5' ? 'socks5' : host.local_proxy.kind; return `${scheme}://${host.local_proxy.host}:${host.local_proxy.port}`; }
function renderConnections() {
  const active = hosts.filter(item => item.status === 'connected' || item.status === 'reconnecting');
  const closed = hosts.filter(item => item.status === 'stopped');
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
  $('connection-list').innerHTML = filtered.map(item => {
    const host = item.host;
    const status = item.status === 'connected' ? '活跃' : item.status === 'reconnecting' ? `重连中${item.retry_in ? ` · ${item.retry_in}s` : ''}` : '已关闭';
    const statusClass = item.status === 'connected' ? 'online' : item.status === 'reconnecting' ? 'reconnecting' : 'closed';
    return `<button type="button" class="connection-row" data-connection-id="${escapeHtml(host.id)}"><span class="connection-host"><strong>${escapeHtml(host.name)}</strong><small>${escapeHtml(host.username)}@${escapeHtml(host.host)}:${host.port}</small></span><span class="connection-address">${escapeHtml(host.host)}:${host.port}</span><span class="connection-port">127.0.0.1:${host.remote_port}</span><span class="connection-proxy">${escapeHtml(proxyEndpoint(host))}</span><span class="connection-status ${statusClass}"><i></i>${status}</span><span class="connection-arrow">›</span></button>`;
  }).join('');
  $('connection-empty').hidden = filtered.length !== 0;
}
function render() {
  $('hosts').innerHTML = ''; $('empty').hidden = hosts.length !== 0; $('host-count').textContent = hosts.length;
  for (const item of hosts) {
    const card = document.createElement('div');
    card.className = `host-item ${item.host.id === selectedId ? 'selected' : ''}`;
    card.dataset.id = item.host.id;
    const state = item.status === 'reconnecting' ? `重连中…${item.retry_in ? ` ${item.retry_in}s` : ''}` : (item.status === 'connected' ? '隧道运行中' : '已停止');
    card.title = item.error || '';
    const tunnelTip = item.status === 'connected' ? '停止 SSH 隧道' : '开启 SSH 隧道';
    const shellTip = item.host.applied_changes.length ? '移除 Shell 代理' : '应用 Shell 代理';
    card.innerHTML = `<button class="host-summary" type="button"><strong>${escapeHtml(item.host.name)}</strong><span>${escapeHtml(item.host.username)}@${escapeHtml(item.host.host)}</span><em class="${item.status === 'connected' ? 'online' : ''}">${state}${item.host.applied_changes.length ? ' · Shell 已配置' : ''}</em></button><div class="host-quick-actions"><button type="button" data-action="tunnel" data-tooltip="${tunnelTip}" aria-label="${tunnelTip}" title="${tunnelTip}">${item.status === 'connected' ? '■' : '▶'}</button><button type="button" data-action="ssh" data-tooltip="测试 SSH 连接" aria-label="测试 SSH 连接" title="测试 SSH 连接">SSH</button><button type="button" data-action="proxy" data-tooltip="打开代理延迟测试" aria-label="打开代理延迟测试" title="打开代理延迟测试">⇄</button><button type="button" data-action="shell" data-tooltip="${shellTip}" aria-label="${shellTip}" title="${shellTip}">$</button><button type="button" data-action="env" data-tooltip="复制目标环境变量" aria-label="复制目标环境变量" title="复制目标环境变量">⧉</button><button type="button" data-action="docker" data-tooltip="Docker 配置" aria-label="Docker 配置" title="Docker 配置">▣</button><button type="button" data-action="edit" data-tooltip="编辑主机配置" aria-label="编辑主机配置" title="编辑主机配置">⚙</button></div>`;
    card.onclick = async (event) => {
      const action = event.target.closest('[data-action]')?.dataset.action;
      if (!action) return openHost(item, 'operations');
      event.stopPropagation();
      await quickAction(item, action);
    };
    $('hosts').appendChild(card);
  }
  renderConnections();
}
async function openHost(item, tab) {
  if (selectedId === item.host.id) setTab(tab);
  else if (await canSwitch()) edit(item, tab);
}
async function quickAction(item, action) {
  const id = item.host.id;
  if (action === 'env') return copyProxyEnvironment(item.host);
  if (action === 'edit' || action === 'docker') return openHost(item, action === 'edit' ? 'basic' : 'docker');
  try {
    if (action === 'tunnel') await invoke(item.status === 'connected' || item.status === 'reconnecting' ? 'stop_tunnel' : 'start_tunnel', { id });
    if (action === 'ssh') await invoke('test_ssh', { id });
    if (action === 'proxy') { openHost(item, 'operations'); return; }
    if (action === 'shell') {
      if (item.host.applied_changes.length) {
        if (!await confirmAction(`移除「${item.host.name}」的 Shell 代理？`, '将按安全策略恢复远程 Shell 配置。', '移除并恢复')) return;
        await invoke('remove_shell', { id });
      } else {
        await invoke('apply_shell', { id });
      }
    }
    message(action === 'tunnel' ? (item.status === 'connected' || item.status === 'reconnecting' ? 'SSH 隧道已停止' : 'SSH 隧道已开启') : action === 'ssh' ? 'SSH 连接成功' : action === 'proxy' ? '代理访问测试成功' : item.host.applied_changes.length ? 'Shell 代理配置已移除' : 'Shell 代理配置已应用');
    await refresh();
  } catch (error) { message(String(error), true); }
}
async function refresh() {
  try {
    const next = await invoke('list_hosts');
    if (JSON.stringify(next) !== JSON.stringify(hosts)) { hosts = next; render(); }
    else if (activeTab === 'connections') renderConnections();
    $('last-refresh').textContent = `刚刚同步 · ${new Date().toLocaleTimeString([], {hour: '2-digit', minute: '2-digit'})}`;
    const current = hosts.find(item => item.host.id === selectedId);
    if (current) updateActions(current);
  } catch (error) { message(String(error), true); }
}
function formHost() { return { id: value('id'), name: value('name'), host: value('host'), port: Number(value('port')), username: value('username'), identity_file: value('identity-file') || null, ssh_config: value('ssh-config') || null, proxy_jump: value('proxy-jump') || null, docker_registry_mirrors: $('docker-mirrors').value.split('\n').map(item => item.trim()).filter(Boolean), remote_port: Number(value('remote-port')), auto_reconnect: $('auto-reconnect').checked, applied_changes: [], proxy_tests: proxyTestRows(), local_proxy: { kind: value('proxy-kind'), host: value('proxy-host'), port: Number(value('proxy-port')) } }; }
function confirmAction(title, detail, action) {
  const dialog = $('confirm-dialog');
  $('confirm-title').textContent = title;
  $('confirm-detail').textContent = detail;
  $('confirm-action').textContent = action;
  dialog.returnValue = '';
  dialog.showModal();
  return new Promise(resolve => {
    dialog.addEventListener('close', () => resolve(dialog.returnValue === 'accept'), { once: true });
  });
}
function canSwitch() { return !formDirty || confirmAction('放弃未保存的修改？', '切换后，当前主机的修改将丢失。', '放弃修改'); }
$('host-form').addEventListener('input', () => {
  formDirty = true;
  $('docker-config').value = $('docker-daemon-config').value = '';
  const current = hosts.find(item => item.host.id === selectedId);
  if (current) updateActions(current);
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
  try {
    await invoke('save_host', { host });
    await refresh();
    const current = hosts.find(item => item.host.id === host.id);
    if (current && value('id') === host.id && JSON.stringify(host) === JSON.stringify(formHost())) edit(current, activeTab);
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
    $('import-path').value = path; showImportError('');
  } catch (error) { showImportError(String(error)); }
};
$('scan-import').onclick = async () => {
  showImportError(''); $('scan-import').disabled = true;
  try {
    const preview = await invoke('scan_ssh_config', { path: $('import-path').value.trim() });
    $('import-path').value = preview.path; importCandidates = preview.hosts; renderImportHosts();
  } catch (error) { importCandidates = []; renderImportHosts(); showImportError(String(error)); }
  $('scan-import').disabled = false;
};
$('import-host-list').onchange = updateImportCount;
$('import-host-list').oninput = (event) => { if (event.target.matches('.import-proxy-host, .import-proxy-port, .import-remote-port, .import-kind')) updateImportCount(); };
$('detected-proxies').onclick = (event) => { const button = event.target.closest('[data-proxy-index]'); if (button) selectImportProxy(detectedProxies[Number(button.dataset.proxyIndex)], button); };
$('confirm-import').onclick = async () => {
  const selected = [...document.querySelectorAll('#import-host-list input:checked')].map(input => importCandidates[Number(input.dataset.importIndex)]);
  try {
    const items = [...document.querySelectorAll('#import-host-list input[data-import-index]:checked')].map(input => importItem(Number(input.dataset.importIndex)));
    const result = await invoke('import_ssh_hosts', { items });
    closeImport(); await refresh(); message(`已导入 ${result.imported} 台主机，跳过 ${result.skipped} 台`);
  } catch (error) { showImportError(String(error)); }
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
$('refresh-connections').onclick = refresh;
$('connection-list').onclick = (event) => {
  const row = event.target.closest('[data-connection-id]');
  const item = hosts.find(entry => entry.host.id === row?.dataset.connectionId);
  if (item) openHost(item, 'operations');
};
$('stop-all-connections').onclick = async () => {
  const running = hosts.filter(item => item.status === 'connected' || item.status === 'reconnecting');
  if (!running.length) return message('没有运行中的 SSH 隧道');
  for (const item of running) {
    try { await invoke('stop_tunnel', { id: item.host.id }); } catch (error) { message(String(error), true); return; }
  }
  await refresh(); message(`已停止 ${running.length} 条 SSH 隧道`);
};
$('host-form').addEventListener('invalid', event => {
  const panel = event.target.closest('[data-panel]');
  if (panel?.hidden) setTab(panel.dataset.panel);
}, true);
$('close-message').onclick = () => { clearTimeout(messageTimer); $('message').hidden = true; };
$('refresh').onclick = refresh;
$('delete').onclick = async () => {
  const id = selectedId;
  const host = hosts.find(item => item.host.id === id)?.host;
  if (!host) return message('请先选择主机', true);
  if (host.applied_changes.length) return message('请先在「操作」页点击 Shell 环境下的「移除并恢复」，再删除主机。', true);
  if (!await confirmAction(`删除主机「${host.name}」？`, '将停止该主机的隧道并从 ProxyGo 移除记录。本机 SSH Config 文件会保留。', '确认删除')) return;
  $('delete').disabled = true;
  try {
    await invoke('delete_host', { id });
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
  proxyResults[test.id] = '测试中…'; renderProxyTestResults(hosts.find(item => item.host.id === hostId)?.host.proxy_tests || []);
  try {
    const result = await invoke('test_proxy_target', { id: hostId, target: test });
    if (selectedId === hostId) proxyResults[test.id] = `${result.latency_ms} ms`;
  } catch (error) { proxyResults[test.id] = '失败'; message(String(error), true); }
  proxyInFlight.delete(key);
  renderProxyTestResults(hosts.find(item => item.host.id === selectedId)?.host.proxy_tests || []);
}
$('test-all-proxy').onclick = async () => {
  const tests = hosts.find(item => item.host.id === selectedId)?.host.proxy_tests || [];
  for (const test of tests) await runProxyTest(test);
};
$('start').onclick = async () => { try { await invoke('start_tunnel', { id: selectedId }); message('SSH 隧道已开启'); await refresh(); } catch (error) { message(String(error), true); } };
$('stop').onclick = async () => { try { await invoke('stop_tunnel', { id: selectedId }); message('SSH 隧道已停止'); await refresh(); } catch (error) { message(String(error), true); } };
$('apply-shell').onclick = async () => { try { await invoke('apply_shell', { id: selectedId }); message('Shell 代理配置已应用'); await refresh(); } catch (error) { message(String(error), true); } };
$('remove-shell').onclick = async () => { try { message(await invoke('remove_shell', { id: selectedId })); await refresh(); } catch (error) { message(String(error), true); } };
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

