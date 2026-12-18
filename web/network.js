// Shared UI for read-only route checks and explicitly confirmed per-host changes.
function createNetworkViews({esc, request, task, render, modal, scan, labels, sessions, visible, rememberProxy}) {
  const tools = Object.keys(labels);
  const providers = {auto:'自动优选', tuna:'清华大学', ustc:'中国科学技术大学', aliyun:'阿里云', official:'官方源', skip:'保持原状'};
  const storageKey = 'proxygo.environmentTemplates.v1';
  const defaults = [
    {name:'国内 Linux 开发环境', apt:'auto', pip:'tuna'},
    {name:'按服务器自动优选', apt:'auto', pip:'auto'},
    {name:'切换至官方源', apt:'official', pip:'official'},
  ];

  function timing(r, fallback = '未测试') {
    if (!r) return `<span class="net-muted">${fallback}</span>`;
    const retry = r.firstError
      ? `<small class="net-retry" title="首次请求：${esc(r.firstError)}">${r.error ? '已重试 1 次' : '重试成功'}</small>` : '';
    if (r.error) return `<span class="net-bad">${esc(r.error)}</span>${retry}`;
    return `<span class="net-time" title="${esc(r.note || '首字节时间')}">${Number(r.ms)} ms</span>${retry}`;
  }

  function resultLine(row, index, s) {
    const recommendation = {direct:'官方直连', best:row.best?.name, proxy:'使用代理'}[row.choice];
    const selected = row.choice === 'best' ? row.best : row.choice === 'direct' ? row.direct : null;
    const unavailable = row.proxy ? row.proxy.skipped ? '待复测' : '均未通过' : '直连失败';
    const action = row.stale ? '<span class="net-bad">已过期</span>' : row.partial ? '<span class="net-muted">仅测代理</span>' : row.tool && selected && !selected.error
      ? `<button class="mirror-link" data-net="choose" data-tool="${esc(row.tool)}">${esc(recommendation)} →</button>`
      : `<span class="${recommendation ? 'net-advice' : 'net-bad'}">${esc(recommendation || unavailable)}</span>`;
    const testing = s.retesting === row.key;
    const stamp = row.retestedAt ? `<small>${row.partial ? '代理更新' : '复测'} ${esc(row.retestedAt)}</small>` : '';
    return `<div class="net-grid${row.stale ? ' net-expired' : ''}">
      <div><strong>${esc(row.name)}</strong>${stamp}</div>
      <div><span class="net-label">官方直连</span>${timing(row.direct)}</div>
      <div><span class="net-label">通过代理</span>${timing(row.proxy)}</div>
      <div><span class="net-label">最快镜像</span>${row.tool ? row.best ? `${timing(row.best)}<small>${esc(row.best.name)}</small>` : '<span class="net-bad">均不可用</span>' : '—'}</div>
      <div><span class="net-label">建议</span>${action}</div>
      <button type="button" class="mirror-link net-retest" data-net="retest" ${s.quick ? 'disabled' : ''} data-row="${index}"
        aria-label="复测 ${esc(row.name)}" title="仅复测 ${esc(row.name)} 的可用路径">${testing ? '复测中' : '复测'}</button>
    </div>`;
  }

  function health(s) {
    const result = s.report?.health;
    const connected = hosts.find(item => item.host.id === s.id)?.status === 'connected';
    const heading = `<div class="mirror-row">
      <h3>从服务器测试访问路径</h3>
      <button class="primary-button small" data-net="run" ${s.quick ? 'disabled' : ''}>${s.quick ? '代理测速中…' : result ? '重新体检' : '开始体检'}</button>
    </div>`;
    if (!result) {
      const samples = [...s.samples.values()].filter(r => !r.stale);
      return `<article class="mirror-section net-intro">${heading}
        <p class="mirror-note">比较官方直连、ProxyGo 隧道和国内镜像。仅发送测试请求，不会更改软件源。</p>
        <p class="mirror-note">${connected ? '将通过已连接的 SSH 隧道测试代理，无需执行 source 或 pg。' : '隧道未连接，将跳过代理测试。可先在左侧开启 SSH 隧道。'}</p>
        ${samples.length ? `<div class="net-samples"><h3>本次连接的代理测速</h3>
          ${samples.map(r => `<div class="mirror-line"><span>${esc(r.name)}</span><span>${timing(r)}</span></div>`).join('')}</div>` : ''}
        <div class="net-checks">
          <div><b>01</b><strong>常用服务</strong><p>GitHub、Docker Hub、Hugging Face 和主机已保存的常规 HTTPS 测试地址。</p></div>
          <div><b>02</b><strong>软件仓库</strong><p>核验 APT 与 PyPI 索引，比较清华、中科大、阿里云与官方源。</p></div>
          <div><b>03</b><strong>配置冲突</strong><p>检查 pip 环境变量、重复源和配置归属，定位可能覆盖设置的文件。</p></div>
        </div></article>`;
    }
    const rows = result.rows;
    const fresh = rows.filter(r => !r.stale);
    const compared = fresh.filter(r => !r.partial);
    const passed = compared.filter(r => r.choice).length;
    const tested = fresh.filter(r => r.proxy && !r.proxy.skipped);
    const viaProxy = tested.filter(r => !r.proxy.error).length;
    const warnings = tools.flatMap(tool => {
      const data = s.report[tool];
      const notes = [data.error, data.blocked, data.pending && '上次操作中断，请先恢复', ...(data.issues || [])].filter(Boolean);
      return notes.length ? [`<div class="net-conflict"><span><strong>${labels[tool]}</strong>　${notes.map(esc).join(' · ')}</span>
        <button class="mirror-link" data-net="inspect" data-tool="${tool}">查看来源 →</button></div>`] : [];
    });
    const route = tested.length
      ? `SSH 隧道 <code>${esc(result.proxy)}</code> · 体检直接指定代理，无需执行 source 或 pg。`
      : connected ? '隧道已连接，可复测单个目标或重新体检。' : result.tunnel ? '当前隧道已断开，代理列仅供参考。' : '隧道未连接，代理列未测试。';
    const expired = rows.length - fresh.length;
    const summary = [
      compared.length && `${passed} / ${compared.length} 个有效目标有可用路径`,
      tested.length && `代理可达 ${viaProxy} / ${tested.length}`,
    ].filter(Boolean).join(' · ');
    return `<article class="mirror-section">
      ${heading}
      ${expired ? `<div class="mirror-warning net-stale" role="status">${esc(s.expiredBecause)}，${expired} 项体检结果已过期。请复测对应目标或重新体检。</div>` : ''}
      ${summary ? `<p class="mirror-note">${summary}</p>` : ''}
      <p class="mirror-note net-route">${route}</p>
      <div class="net-grid net-head"><span>目标</span><span>官方直连</span><span>通过代理</span><span>最快镜像</span><span>建议</span><span>操作</span></div>
      ${rows.map((row, index) => resultLine(row, index, s)).join('')}
      <p class="mirror-note">按首字节延迟推荐路径。代理请求遇到临时错误会自动重试一次。Docker 注册表返回认证请求也算可达，未测试镜像拉取。</p>
      <div class="net-foot"><button class="mirror-link" data-net="templates">用环境模板批量配置 →</button></div>
    </article>
    <article class="mirror-section"><h3>配置诊断</h3>${warnings.join('') || '<p class="mirror-note">本次 SSH 会话未发现配置冲突。</p>'}</article>`;
  }

  async function retest(s, index) {
    const report = s.report;
    const result = report?.health;
    const row = result?.rows[index];
    if (!row?.key) throw Error('测试目标已变化，请重新体检');
    s.retesting = row.key;
    return task(s, `正在复测 ${row.name}…`, async () => {
      try {
        const generation = s.generation;
        const {health} = await request(s, 'health', {focus: row.key});
        await refresh();
        if (refreshError || generation !== s.generation ||
            health.tunnel !== (hosts.find(item => item.host.id === s.id)?.status === 'connected')) {
          throw Error('复测期间主机或隧道状态发生变化，请重新体检');
        }
        const next = health.rows[0];
        if (report !== s.report || health.rows.length !== 1 || next.key !== row.key ||
            (result.proxy && health.proxy && result.proxy !== health.proxy)) {
          throw Error('配置已变化，请重新体检');
        }
        next.retestedAt = new Date().toLocaleTimeString([], {hour:'2-digit',minute:'2-digit'});
        result.rows[index] = next;
        rememberProxy(s, next);
        result.tunnel = health.tunnel;
        result.proxy = result.tunnel ? health.proxy || result.proxy : '';
        if (next.tool && !s.tunnel) {
          const direct = s.results[next.tool] ||= {};
          for (const sample of [next.direct, ...next.mirrors]) direct[sample.url] = sample;
        }
      } finally {
        s.retesting = null;
      }
    });
  }

  function saved() {
    try {
      const entries = JSON.parse(localStorage.getItem(storageKey) || '[]');
      return entries.filter(item => item && typeof item.name === 'string' &&
        tools.every(tool => Object.prototype.hasOwnProperty.call(providers, item[tool]) || item[tool]?.provider === 'custom'));
    } catch { return []; }
  }
  const templates = () => [...defaults, ...saved()];
  function library(tool, s) {
    const entries = Object.entries(providers).map(([value, label]) => ({value,label}));
    const repo = tool === 'apt' ? s.report?.apt?.repo : 'pypi';
    if (repo) {
      try {
        for (const c of JSON.parse(localStorage.getItem('mirrors:' + repo) || '{}').custom || []) {
          entries.push({value:{provider:'custom',repo,url:c.url}, label:'自定义 · ' + c.name});
        }
      } catch { /* A bad local library must not disable the built-in providers. */ }
    }
    const choice = s.template[tool];
    if (choice?.provider === 'custom' && !entries.some(c => c.value.url === choice.url && c.value.repo === choice.repo)) {
      entries.push({value:choice, label:'自定义 · ' + choice.url});
    }
    return entries;
  }
  function policyControls(s, tool) {
    const entries = library(tool, s);
    const selected = JSON.stringify(s.template[tool]);
    const option = entries.find(c => JSON.stringify(c.value) === selected);
    return `<div class="net-policy"><label for="tpl-${tool}">${labels[tool]}</label>
      <select id="tpl-${tool}" data-policy="${tool}">${entries.map((entry,i) =>
        `<option value="${i}" ${entry === option ? 'selected' : ''}>${esc(entry.label)}</option>`).join('')}</select>
      <small>${option?.value.url ? esc(option.value.url) : tool === 'apt' ? '全系统 · 自动匹配发行版与架构' : '当前账号 · 其他主机使用用户配置'}</small>
    </div>`;
  }
  function profile(s) {
    const list = templates();
    if (!s.template) s.template = {...defaults[0]};
    const selected = list.findIndex(item => item.name === s.template.name);
    if (!s.selectedHosts) s.selectedHosts = new Set([s.id]);
    const picked = hosts.filter(({host}) => s.selectedHosts.has(host.id));
    const disabled = !picked.length || tools.every(tool => s.template[tool] === 'skip');
    return `<article class="mirror-section">
      <div class="mirror-row"><h3>配置方案</h3><div class="mirror-actions">
        <button class="mirror-link" data-net="save">另存为模板</button>
        ${selected >= defaults.length ? '<button class="mirror-link" data-net="update">保存修改</button><button class="mirror-link" data-net="delete">删除模板</button>' : ''}
      </div></div>
      <select id="template-list" aria-label="选择环境模板">
        ${selected < 0 ? '<option value="-1">未保存的模板</option>' : ''}
        ${list.map((item,i) => `<option value="${i}" ${selected === i ? 'selected' : ''}>${esc(item.name)}</option>`).join('')}
      </select>
      <div class="net-policies">${tools.map(tool => policyControls(s,tool)).join('')}</div>
      <p class="mirror-note">自动优选会在每台服务器重新测试官方源和 3 个国内镜像，选择索引有效且直连延迟最低的地址。模板保存在本机。</p>
    </article>
    <article class="mirror-section">
      <div class="mirror-row"><h3>目标主机 · 已选 ${picked.length} 台</h3>
        <button class="mirror-link" data-net="toggle-hosts">${picked.length === hosts.length ? '清空选择' : '全选主机'}</button></div>
      <div class="net-hosts">${hosts.map(({host}) => `<label><input type="checkbox" data-host-pick="${esc(host.id)}" ${s.selectedHosts.has(host.id) ? 'checked' : ''}>
        <span><strong>${esc(host.name)}</strong><small>${esc(host.username)}@${esc(host.host)}:${Number(host.port)}</small></span>
        ${host.id === s.id ? '<span class="mirror-pill">当前主机</span>' : ''}</label>`).join('')}</div>
      ${s.venv && s.selectedHosts.has(s.id) ? `<p class="mirror-warning">当前主机的 pip 将使用 ${esc(s.venv)}，其他主机使用用户配置。</p>` : ''}
      <div class="mirror-row mirror-footer"><span class="mirror-note">先执行只读预检，确认后才会修改配置。</span>
        <button class="primary-button small" data-net="prepare" ${disabled ? 'disabled' : ''}>预检并预览</button></div>
    </article>${s.batch ? batchReport(s.batch) : ''}`;
  }

  function batchReport(batch) {
    return `<article class="mirror-section net-report"><h3>最近一次执行结果</h3>
      ${batch.map(r => `<div class="mirror-line"><span>${esc(r.host.name)} · ${labels[r.tool] || 'SSH'}</span>
        <span class="${r.status === 'success' ? 'net-time' : r.status === 'failed' || r.status === 'blocked' ? 'net-bad' : 'net-muted'}">${esc(r.message || '等待执行')}</span></div>`).join('')}
      <p class="mirror-note">可在各主机的「源配置」中查看历史或恢复原配置。</p></article>`;
  }

  function change(s, el) {
    if (s.busy) return;
    if (el.id === 'template-list') s.template = {...templates()[Number(el.value)]};
    else if (el.dataset.policy) {
      const tool = el.dataset.policy;
      s.template[tool] = library(tool, s)[Number(el.value)].value;
    } else if (el.hasAttribute('data-host-pick')) {
      const key = el.dataset.hostPick;
      if (el.checked) s.selectedHosts.add(key);
      else s.selectedHosts.delete(key);
    } else return;
    render(s);
  }
  async function storeProfile(s, action) {
    const list = saved();
    const name = s.template.name;
    if (action === 'delete') {
      if (!await confirmAction('删除「' + name + '」？', '只删除本机模板，已应用的配置保持不变。', '删除')) return;
      localStorage.setItem(storageKey, JSON.stringify(list.filter(item => item.name !== name)));
      s.template = {...defaults[0]};
    } else {
      if (action === 'save') {
        if (!await modal('另存为环境模板', '保存选源策略，不保存服务器、虚拟环境路径、凭据或测速结果。',
          '<label>模板名称<input id="template-name" maxlength="40" required placeholder="例如：研发机初始化"></label>', '保存模板')) return;
        const next = value('template-name');
        if (!next || templates().some(item => item.name === next)) throw Error('请输入未使用的模板名称');
        s.template = {...s.template, name:next};
        list.push(s.template);
      } else {
        const index = list.findIndex(item => item.name === name);
        if (index < 0) throw Error('该模板已删除，请另存为新模板');
        list[index] = s.template;
      }
      localStorage.setItem(storageKey, JSON.stringify(list));
      s.notice = '已在本机保存「' + s.template.name + '」';
    }
    render(s);
  }

  function previewRows(rows) {
    return rows.map((row, i) => {
      const ready = row.status === 'ready';
      const title = `${row.host.name} · ${labels[row.tool] || 'SSH'}`;
      return `<section class="net-preview">
        <label><input type="checkbox" data-apply-row="${i}" ${ready ? 'checked' : 'disabled'}>
          <span>${esc(title)}<small>${esc(row.host.username)}@${esc(row.host.host)}:${Number(row.host.port)} · ${esc(row.system || '未连接')}</small></span>
        </label>
        ${ready ? `<p>${esc(row.source)} · ${Number(row.ms)} ms · ${esc(row.scope)}</p>
          ${row.changes.map(line => `<p>${esc(line)}</p>`).join('')}`
          : `<p class="net-bad">跳过 · ${esc(row.message)}</p>`}
      </section>`;
    }).join('');
  }

  async function prepare(s) {
    const picked = hosts.filter(({host}) => s.selectedHosts.has(host.id)).map(item => item.host);
    s.batch = null;
    const policies = Object.fromEntries(tools.map(tool => {
      const choice = s.template[tool];
      return [tool, typeof choice === 'string' ? {provider:choice} : choice];
    }));
    const rows = [];
    for (const [index, host] of picked.entries()) {
      if (!visible(s)) return;
      s.busy = `预检 ${index + 1} / ${picked.length} · ${host.name} · 检查系统与镜像可用性…`;
      render(s);
      const venv = host.id === s.id ? s.venv : '';
      try {
        const {plans, info} = await request({id:host.id, venv}, 'preflight', {policies});
        for (const plan of plans) rows.push({...plan, system:info.system, host, venv});
      } catch (error) { rows.push({host,status:'blocked',message:String(error)}); }
    }
    if (!visible(s)) return;
    const ready = rows.filter(row => row.status === 'ready');
    if (!ready.length) {
      s.batch = rows;
      s.notice = '没有待写入的配置，请查看各项预检结果。';
      return;
    }
    const ok = await modal(`确认模板变更 · ${picked.length} 台主机`,
      '仅应用勾选项。APT 影响全部用户并更新索引，需管理员权限。pip 将执行模拟安装。每项独立备份与验证，失败会尝试回滚该项，已经成功的项目保留。',
      previewRows(rows), '应用勾选项');
    if (!ok || !visible(s)) return;
    const chosen = new Set([...document.querySelectorAll('[data-apply-row]:checked')].map(el => Number(el.dataset.applyRow)));
    if (!chosen.size) { s.notice = '未选择变更，未修改配置。'; return; }
    s.batch = rows;
    const stopped = new Set();
    let count = 0;
    for (const [index, row] of rows.entries()) {
      if (row.status !== 'ready') continue;
      const host = row.host;
      if (!chosen.has(index) || stopped.has(host.id)) {
        row.status = 'skipped';
        row.message = chosen.has(index) ? '前一项失败，已停止处理该主机' : '未勾选';
        continue;
      }
      const saved = hosts.find(item => item.host.id === host.id)?.host;
      if (!saved || portKey(saved) !== portKey(host)) {
        row.status = 'blocked';
        row.message = '主机配置已变化，请重新预检';
        continue;
      }
      row.message = '正在应用并验证…';
      s.busy = `正在应用 ${host.name} · ${labels[row.tool]}，并验证实际配置…`;
      render(s);
      try {
        const result = await request({id:host.id, venv:row.venv}, 'apply', {
          tool:row.tool, mode:'set', url:row.url, token:row.token,
        });
        row.status = 'success';
        row.message = result.message;
        count++;
      } catch (error) {
        stopped.add(host.id);
        row.status = 'failed';
        row.message = String(error);
      }
      for (const other of sessions.values()) {
        if (other.id === host.id) {
          other.report = null;
          other.results = {};
          if (other !== s) render(other);
        }
      }
    }
    await refresh();
    if (rows.some(row => row.host.id === s.id && ['success','failed'].includes(row.status))) {
      try { await scan(s); }
      catch { s.error = '已执行模板，当前主机需重新扫描以核对结果。'; }
    }
    const failed = rows.filter(r => r.status === 'failed').length;
    s.notice = `已成功 ${count} 项，失败 ${failed} 项，跳过 ${rows.length-count-failed} 项。`;
  }

  async function click(s, button) {
    const {net, tool} = button.dataset;
    s.error = s.notice = '';
    if (net === 'retest') return retest(s, Number(button.dataset.row));
    if (net === 'run') return task(s, '正在比较直连、代理与国内镜像，可能需要几十秒…', () => scan(s, 'health'));
    if (net === 'inspect' || net === 'choose') {
      if (!tools.includes(tool)) return;
      if (net === 'choose') {
        const row = s.report.health.rows.find(r => r.tool === tool);
        if (row.stale) throw Error('该目标已过期，请先复测');
        const target = row[row.choice];
        if (!s.report[tool].candidates.some(c => c.url === target.url)) return;
        s.choices[tool] = target.url;
        s.notice = '已选中体检推荐源，请检查后点击「预览应用」。';
      }
      s.tool = tool;
      s.view = 'sources';
      $('workspace').scrollTop = 0;
    } else if (net === 'templates') {
      s.view = 'templates';
      $('workspace').scrollTop = 0;
    } else if (net === 'toggle-hosts') {
      s.selectedHosts = hosts.every(item => s.selectedHosts.has(item.host.id))
        ? new Set() : new Set(hosts.map(item => item.host.id));
    } else if (['save','delete','update'].includes(net)) return storeProfile(s, net);
    else if (net === 'prepare') return task(s, '正在预检…', () => prepare(s));
    render(s);
  }
  return {click, change, templates, content:s => s.view === 'health' ? health(s) : profile(s)};
}
