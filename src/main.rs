mod tunnel;

use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tauri::{Manager, State};
use tunnel::{Status, Tunnel};

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "lowercase")]
enum ProxyKind {
    #[default]
    Http,
    Https,
    Socks5,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct LocalProxy {
    kind: ProxyKind,
    host: String,
    port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AppliedChange {
    operation_id: String,
    target: String,
    file: String,
    backup: String,
    before_hash: String,
    after_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct ProxyTestTarget {
    id: String,
    name: String,
    icon: String,
    url: String,
}

fn default_proxy_tests() -> Vec<ProxyTestTarget> {
    vec![
        ProxyTestTarget {
            id: "google".into(),
            name: "Google".into(),
            icon: "G".into(),
            url: "https://www.google.com/generate_204".into(),
        },
        ProxyTestTarget {
            id: "github".into(),
            name: "GitHub".into(),
            icon: "⌘".into(),
            url: "https://github.com/".into(),
        },
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct HostConfig {
    id: String,
    name: String,
    host: String,
    port: u16,
    username: String,
    #[serde(default)]
    identity_file: Option<String>,
    #[serde(default)]
    ssh_config: Option<String>,
    #[serde(default)]
    proxy_jump: Option<String>,
    #[serde(default)]
    docker_registry_mirrors: Vec<String>,
    local_proxy: LocalProxy,
    remote_port: u16,
    #[serde(default = "default_auto_reconnect")]
    auto_reconnect: bool,
    #[serde(default)]
    applied_changes: Vec<AppliedChange>,
    #[serde(default = "default_proxy_tests")]
    proxy_tests: Vec<ProxyTestTarget>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct AppConfig {
    version: u32,
    hosts: Vec<HostConfig>,
}

#[derive(Debug, Clone, Serialize)]
struct HostSummary {
    host: HostConfig,
    status: Status,
    retry_in: Option<u64>,
    error: Option<String>,
}

struct AppState {
    config_path: PathBuf,
    config: Mutex<AppConfig>,
    tunnels: Mutex<HashMap<String, Tunnel>>,
    monitor_running: AtomicBool,
}

fn default_auto_reconnect() -> bool {
    true
}

impl AppState {
    fn new() -> Self {
        let config_path = config_path();
        let config = fs::read_to_string(&config_path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or(AppConfig {
                version: 1,
                hosts: Vec::new(),
            });
        Self {
            config_path,
            config: Mutex::new(config),
            tunnels: Mutex::new(HashMap::new()),
            monitor_running: AtomicBool::new(true),
        }
    }

    fn save_config(&self, config: &AppConfig) -> Result<(), String> {
        let parent = self.config_path.parent().ok_or("无法确定配置目录")?;
        fs::create_dir_all(parent).map_err(|e| format!("创建配置目录失败: {e}"))?;
        let json = serde_json::to_vec_pretty(config).map_err(|e| format!("序列化配置失败: {e}"))?;
        let temp = self.config_path.with_extension("json.tmp");
        fs::write(&temp, json).map_err(|e| format!("写入配置失败: {e}"))?;
        fs::rename(&temp, &self.config_path).map_err(|e| format!("替换配置失败: {e}"))
    }

    fn monitor_tunnels(&self) {
        if let Ok(mut tunnels) = self.tunnels.lock() {
            let now = Instant::now();
            for tunnel in tunnels.values_mut() {
                tunnel.tick(now);
            }
        }
    }

    fn stop_all_tunnels(&self) {
        self.monitor_running.store(false, Ordering::Relaxed);
        if let Ok(mut tunnels) = self.tunnels.lock() {
            tunnels.clear();
        }
    }
}

fn config_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("proxygo")
        .join("config.json")
}

fn now_id(prefix: &str) -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    format!("{prefix}-{millis}")
}

fn expand_home(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(path)
}

fn validate_host(host: &HostConfig) -> Result<(), String> {
    if host.id.is_empty()
        || host.id.len() > 64
        || !host
            .id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("主机 ID 只能包含字母、数字、- 和 _".into());
    }
    if host.name.trim().is_empty() || host.host.trim().is_empty() || host.username.trim().is_empty()
    {
        return Err("主机名称、地址和用户名不能为空".into());
    }
    if host.port == 0 || host.remote_port == 0 || host.local_proxy.port == 0 {
        return Err("端口必须在 1-65535 范围内".into());
    }
    if [&host.username, &host.host].iter().any(|field| {
        field.starts_with('-')
            || field
                .chars()
                .any(|c| !(c.is_ascii_alphanumeric() || "._-:".contains(c)))
    }) {
        return Err("请分别填写有效的 SSH 用户名和主机地址".into());
    }
    if host.local_proxy.host.is_empty()
        || host
            .local_proxy
            .host
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '\'' || c == '"')
    {
        return Err("本地代理地址包含非法字符".into());
    }
    if host
        .ssh_config
        .as_deref()
        .is_some_and(|value| value.chars().any(|c| c.is_control()))
    {
        return Err("SSH config 路径包含非法字符".into());
    }
    if host.proxy_jump.as_deref().is_some_and(|value| {
        value.is_empty()
            || value.starts_with('-')
            || value
                .chars()
                .any(|c| c.is_control() || c.is_whitespace() || c == '\'' || c == '"')
    }) {
        return Err("ProxyJump 地址包含非法字符".into());
    }
    if host.docker_registry_mirrors.iter().any(|mirror| {
        mirror.is_empty()
            || mirror.len() > 512
            || !(mirror.starts_with("http://") || mirror.starts_with("https://"))
            || mirror
                .chars()
                .any(|c| c.is_control() || c.is_whitespace() || c == '"' || c == '\'')
    }) {
        return Err("Docker 镜像代理必须是有效的 http(s) 地址".into());
    }
    if host.proxy_tests.iter().any(|test| {
        test.id.is_empty()
            || test.id.len() > 64
            || !test
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            || test.name.trim().is_empty()
            || test.name.len() > 64
            || test.icon.trim().is_empty()
            || test.icon.len() > 32
            || test.url.len() > 2048
            || !(test.url.starts_with("http://") || test.url.starts_with("https://"))
            || test.name.chars().any(|c| c.is_control())
            || test.icon.chars().any(|c| c.is_control())
            || test
                .url
                .chars()
                .any(|c| c.is_control() || c.is_whitespace() || c == '\'' || c == '"')
    }) {
        return Err("代理测试目标必须包含有效的名称、图标和 http(s) 地址".into());
    }
    let mut test_ids = HashSet::new();
    if host
        .proxy_tests
        .iter()
        .any(|test| !test_ids.insert(test.id.as_str()))
    {
        return Err("代理测试目标 ID 不能重复".into());
    }
    Ok(())
}

fn target(host: &HostConfig) -> String {
    format!("{}@{}", host.username, host.host)
}

fn tunnel_config_changed(old: &HostConfig, new: &HostConfig) -> bool {
    old.host != new.host
        || old.port != new.port
        || old.username != new.username
        || old.identity_file != new.identity_file
        || old.ssh_config != new.ssh_config
        || old.proxy_jump != new.proxy_jump
        || old.local_proxy != new.local_proxy
        || old.remote_port != new.remote_port
}

fn ssh_base_args(host: &HostConfig) -> Vec<String> {
    let mut args = vec![
        "-o".into(),
        "BatchMode=yes".into(),
        "-o".into(),
        "ConnectTimeout=10".into(),
        "-o".into(),
        "ServerAliveInterval=30".into(),
        "-o".into(),
        "ServerAliveCountMax=3".into(),
        "-p".into(),
        host.port.to_string(),
    ];
    if let Some(identity) = &host.identity_file {
        args.push("-i".into());
        args.push(expand_home(identity).to_string_lossy().into_owned());
    }
    if let Some(config) = &host.ssh_config {
        args.push("-F".into());
        args.push(expand_home(config).to_string_lossy().into_owned());
    }
    if let Some(jump) = &host.proxy_jump {
        args.push("-J".into());
        args.push(jump.clone());
    }
    args
}

fn run_ssh(host: &HostConfig, remote_args: &[&str], input: Option<&str>) -> Result<String, String> {
    run_ssh_with_timeout(host, remote_args, input, Duration::from_secs(60))
}

fn run_ssh_with_timeout(
    host: &HostConfig,
    remote_args: &[&str],
    input: Option<&str>,
    timeout: Duration,
) -> Result<String, String> {
    validate_host(host)?;
    let mut command = Command::new("ssh");
    command
        .args(ssh_base_args(host))
        .arg(target(host))
        .args(remote_args);
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = command.spawn().map_err(|e| format!("启动 ssh 失败: {e}"))?;
    if let Some(script) = input {
        child
            .stdin
            .take()
            .ok_or("无法打开 ssh 输入流")?
            .write_all(script.as_bytes())
            .map_err(|e| format!("发送远程脚本失败: {e}"))?;
    }
    wait_for_child(&mut child, timeout)?;
    let output = child
        .wait_with_output()
        .map_err(|e| format!("读取 ssh 输出失败: {e}"))?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if message.is_empty() {
            format!("ssh 退出码 {:?}", output.status.code())
        } else {
            message
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

fn wait_for_child(child: &mut std::process::Child, timeout: Duration) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break Ok(()),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("SSH 命令超时（{} 秒）", timeout.as_secs()));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("检查 ssh 状态失败: {error}"));
            }
        }
    }
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn proxy_url(host: &HostConfig) -> String {
    let scheme = match host.local_proxy.kind {
        ProxyKind::Socks5 => "socks5h",
        ProxyKind::Http => "http",
        ProxyKind::Https => "https",
    };
    format!("{scheme}://127.0.0.1:{}", host.remote_port)
}

fn docker_compose_snippet(host: &HostConfig) -> String {
    let url = proxy_url(host);
    format!(
        "services:\n  app:\n    build:\n      context: .\n      args:\n        HTTP_PROXY: \"{url}\"\n        HTTPS_PROXY: \"{url}\"\n        ALL_PROXY: \"{url}\"\n        http_proxy: \"{url}\"\n        https_proxy: \"{url}\"\n        all_proxy: \"{url}\"\n        NO_PROXY: \"localhost,127.0.0.1\"\n        no_proxy: \"localhost,127.0.0.1\"\n    network_mode: host\n    environment:\n      HTTP_PROXY: \"{url}\"\n      HTTPS_PROXY: \"{url}\"\n      ALL_PROXY: \"{url}\"\n      http_proxy: \"{url}\"\n      https_proxy: \"{url}\"\n      all_proxy: \"{url}\"\n      NO_PROXY: \"localhost,127.0.0.1\"\n      no_proxy: \"localhost,127.0.0.1\"\n"
    )
}

fn docker_daemon_snippet(host: &HostConfig) -> String {
    if host.docker_registry_mirrors.is_empty() {
        return "{}\n".into();
    }
    let mirrors = host
        .docker_registry_mirrors
        .iter()
        .map(|mirror| format!("    \"{mirror}\""))
        .collect::<Vec<_>>()
        .join(",\n");
    format!("{{\n  \"registry-mirrors\": [\n{mirrors}\n  ]\n}}\n")
}

fn proxy_block(host: &HostConfig) -> String {
    let value = shell_quote(&proxy_url(host));
    format!("# >>> proxygo:{} >>>\nexport HTTP_PROXY={value}\nexport HTTPS_PROXY={value}\nexport ALL_PROXY={value}\nexport http_proxy={value}\nexport https_proxy={value}\nexport all_proxy={value}\n# <<< proxygo:{} <<<", host.id, host.id)
}

fn hash_function() -> &'static str {
    r#"hash_file() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | awk '{print $1}';
  elif command -v shasum >/dev/null 2>&1; then shasum -a 256 "$1" | awk '{print $1}';
  else cksum "$1" | awk '{print $1}'; fi
}"#
}

fn apply_shell_script(
    host: &HostConfig,
    operation_id: &str,
    previous_change: Option<&AppliedChange>,
) -> String {
    let marker = format!("proxygo:{}", host.id);
    let block = proxy_block(host);
    let backup_setup = match previous_change {
        Some(change) => format!(
            "backup={}\nbefore={}",
            shell_quote(&change.backup),
            shell_quote(&change.before_hash)
        ),
        None => format!(
            "backup=\"$HOME/.proxygo/backups/{operation_id}-bashrc\"\nif [ -e \"$file\" ]; then cp -p \"$file\" \"$backup\"; before=$(hash_file \"$file\"); else : > \"$backup\"; before=missing; fi"
        ),
    };
    format!(
        r#"set -eu
{}
mkdir -p "$HOME/.proxygo/backups" "$HOME/.proxygo/operations"
file="$HOME/.bashrc"
{}
tmp="$file.proxygo.$$"
if [ -f "$file" ]; then
  awk 'BEGIN {{skip=0}} /# >>> {marker} >>>/ {{skip=1; next}} /# <<< {marker} <<</ {{skip=0; next}} !skip {{print}}' "$file" > "$tmp"
else
  : > "$tmp"
fi
cat >> "$tmp" <<'PROXYGO_BLOCK'
{block}
PROXYGO_BLOCK
if [ -e "$file" ]; then cat "$tmp" > "$file"; rm -f "$tmp"; else mv "$tmp" "$file"; fi
after=$(hash_file "$file")
cat > "$HOME/.proxygo/operations/{operation_id}.json" <<PROXYGO_STATE
{{"version":1,"operation_id":"{operation_id}","target":"shell","file":"$HOME/.bashrc","backup":"$backup","before_hash":"$before","after_hash":"$after"}}
PROXYGO_STATE
printf '%s|%s|%s|%s\n' "$file" "$backup" "$before" "$after"
"#,
        hash_function(),
        backup_setup,
        marker = marker,
        block = block,
        operation_id = operation_id
    )
}

fn remove_shell_script(change: &AppliedChange, host: &HostConfig) -> String {
    let marker = format!("proxygo:{}", host.id);
    format!(
        r#"set -eu
{}
file={file}
backup={backup}
current=missing
if [ -e "$file" ]; then current=$(hash_file "$file"); fi
if [ "$current" = {after} ] && [ -e "$backup" ]; then
  if [ {before} = missing ]; then rm -f "$file"; else cat "$backup" > "$file"; fi
else
  if [ -e "$file" ]; then
    tmp="$file.proxygo.$$"
    awk 'BEGIN {{skip=0}} /# >>> {marker} >>>/ {{skip=1; next}} /# <<< {marker} <<</ {{skip=0; next}} !skip {{print}}' "$file" > "$tmp"
    cat "$tmp" > "$file"
    rm -f "$tmp"
  fi
fi
rm -f "$HOME/.proxygo/operations/{operation_id}.json"
printf '%s\n' removed
"#,
        hash_function(),
        file = shell_quote(&change.file),
        backup = shell_quote(&change.backup),
        before = shell_quote(&change.before_hash),
        after = shell_quote(&change.after_hash),
        marker = marker,
        operation_id = change.operation_id
    )
}

fn get_host(state: &State<'_, AppState>, id: &str) -> Result<HostConfig, String> {
    let config = state
        .config
        .lock()
        .map_err(|_| "配置锁已损坏".to_string())?;
    config
        .hosts
        .iter()
        .find(|host| host.id == id)
        .cloned()
        .ok_or("主机不存在".into())
}

#[tauri::command]
fn list_hosts(state: State<'_, AppState>) -> Result<Vec<HostSummary>, String> {
    let config = state
        .config
        .lock()
        .map_err(|_| "配置锁已损坏".to_string())?;
    let tunnels = state
        .tunnels
        .lock()
        .map_err(|_| "隧道锁已损坏".to_string())?;
    Ok(config
        .hosts
        .iter()
        .cloned()
        .map(|host| {
            let tunnel = tunnels.get(&host.id);
            HostSummary {
                status: tunnel.map_or(Status::Stopped, |item| item.status),
                retry_in: tunnel.and_then(|item| item.retry_in(Instant::now())),
                error: tunnel.and_then(|item| item.error.clone()),
                host,
            }
        })
        .collect())
}

#[tauri::command]
fn save_host(host: HostConfig, state: State<'_, AppState>) -> Result<(), String> {
    validate_host(&host)?;
    let mut config = state
        .config
        .lock()
        .map_err(|_| "配置锁已损坏".to_string())?;
    if let Some(existing) = config.hosts.iter_mut().find(|item| item.id == host.id) {
        let old = existing.clone();
        let mut tunnels = state
            .tunnels
            .lock()
            .map_err(|_| "隧道锁已损坏".to_string())?;
        if tunnels
            .get(&host.id)
            .is_some_and(|tunnel| tunnel.status != Status::Stopped)
            && tunnel_config_changed(&old, &host)
        {
            return Err("隧道运行中，请先停止隧道后再修改连接或代理参数".into());
        }
        let mut updated = host;
        if updated.applied_changes.is_empty() {
            updated.applied_changes = existing.applied_changes.clone();
        }
        if let Some(tunnel) = tunnels.get_mut(&updated.id) {
            tunnel.host = updated.clone();
            if !updated.auto_reconnect && tunnel.child.is_none() {
                tunnel.status = Status::Stopped;
                tunnel.error = Some("自动重连已关闭".into());
            }
        }
        *existing = updated;
    } else {
        config.hosts.push(host);
    }
    config.version = 1;
    state.save_config(&config)
}

#[tauri::command]
fn delete_host(id: String, state: State<'_, AppState>) -> Result<(), String> {
    {
        let config = state
            .config
            .lock()
            .map_err(|_| "配置锁已损坏".to_string())?;
        if config
            .hosts
            .iter()
            .any(|host| host.id == id && !host.applied_changes.is_empty())
        {
            return Err("该主机仍有已应用的远程配置，请先移除代理配置".into());
        }
    }
    let mut tunnels = state
        .tunnels
        .lock()
        .map_err(|_| "隧道锁已损坏".to_string())?;
    if let Some(mut tunnel) = tunnels.remove(&id) {
        if let Some(mut child) = tunnel.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
    drop(tunnels);
    let mut config = state
        .config
        .lock()
        .map_err(|_| "配置锁已损坏".to_string())?;
    config.hosts.retain(|host| host.id != id);
    state.save_config(&config)
}

#[tauri::command]
fn start_tunnel(id: String, state: State<'_, AppState>) -> Result<(), String> {
    let host = get_host(&state, &id)?;
    validate_host(&host)?;
    let mut tunnels = state
        .tunnels
        .lock()
        .map_err(|_| "隧道锁已损坏".to_string())?;
    if let Some(tunnel) = tunnels.get(&id) {
        if tunnel.status == Status::Connected {
            return Ok(());
        }
    }
    tunnels.remove(&id);
    tunnels.insert(id, Tunnel::connect(host)?);
    Ok(())
}

#[tauri::command]
fn stop_tunnel(id: String, state: State<'_, AppState>) -> Result<(), String> {
    let mut tunnels = state
        .tunnels
        .lock()
        .map_err(|_| "隧道锁已损坏".to_string())?;
    if let Some(mut tunnel) = tunnels.remove(&id) {
        if let Some(mut child) = tunnel.child.take() {
            child
                .kill()
                .map_err(|e| format!("停止 SSH 隧道失败: {e}"))?;
            let _ = child.wait();
        }
    }
    Ok(())
}

#[tauri::command]
fn test_ssh(id: String, state: State<'_, AppState>) -> Result<String, String> {
    let host = get_host(&state, &id)?;
    run_ssh(&host, &["true"], None).map(|_| "SSH 连接成功".into())
}

#[derive(Debug, Serialize)]
struct ProxyTestResult {
    latency_ms: u64,
}

#[tauri::command]
fn test_proxy_target(
    id: String,
    target: ProxyTestTarget,
    state: State<'_, AppState>,
) -> Result<ProxyTestResult, String> {
    let host = get_host(&state, &id)?;
    validate_host(&host)?;
    validate_host(&HostConfig {
        proxy_tests: vec![target.clone()],
        ..host.clone()
    })?;
    let url = proxy_url(&host);
    let command = format!(
        "curl -q -gfsS --proxy {proxy} --noproxy '' -o /dev/null -w '%{{time_total}}\\n' --connect-timeout 15 --max-time 20 -- {target}",
        proxy = shell_quote(&url),
        target = shell_quote(&target.url)
    );
    let output = run_ssh_with_timeout(
        &host,
        &["sh", "-s"],
        Some(&command),
        Duration::from_secs(30),
    )?;
    let seconds = output
        .trim()
        .parse::<f64>()
        .map_err(|_| "代理测试未返回有效延迟".to_string())?;
    if !seconds.is_finite() || seconds < 0.0 {
        return Err("代理测试未返回有效延迟".into());
    }
    Ok(ProxyTestResult {
        latency_ms: (seconds * 1000.0).round() as u64,
    })
}

#[tauri::command]
fn test_proxy(id: String, state: State<'_, AppState>) -> Result<String, String> {
    let host = get_host(&state, &id)?;
    let target = host
        .proxy_tests
        .first()
        .cloned()
        .ok_or("没有配置代理测试目标")?;
    let result = test_proxy_target(id, target, state)?;
    Ok(format!("代理访问成功，延迟 {} ms", result.latency_ms))
}

#[tauri::command]
fn docker_compose_config(id: String, state: State<'_, AppState>) -> Result<String, String> {
    let host = get_host(&state, &id)?;
    Ok(docker_compose_snippet(&host))
}

#[derive(Debug, Serialize)]
struct DockerConfigOutput {
    compose: String,
    daemon: String,
}

#[tauri::command]
fn docker_config(id: String, state: State<'_, AppState>) -> Result<DockerConfigOutput, String> {
    let host = get_host(&state, &id)?;
    Ok(DockerConfigOutput {
        compose: docker_compose_snippet(&host),
        daemon: docker_daemon_snippet(&host),
    })
}

#[tauri::command]
fn apply_shell(id: String, state: State<'_, AppState>) -> Result<String, String> {
    let host = get_host(&state, &id)?;
    let operation_id = now_id(&format!("{}-shell", host.id));
    let previous_change = host
        .applied_changes
        .iter()
        .find(|item| item.target == "shell");
    let output = run_ssh(
        &host,
        &["sh", "-s"],
        Some(&apply_shell_script(&host, &operation_id, previous_change)),
    )?;
    let parts: Vec<&str> = output.trim().split('|').collect();
    if parts.len() != 4 {
        return Err("远程配置已执行，但没有收到完整状态信息".into());
    }
    let change = AppliedChange {
        operation_id,
        target: "shell".into(),
        file: parts[0].into(),
        backup: parts[1].into(),
        before_hash: parts[2].into(),
        after_hash: parts[3].into(),
    };
    let mut config = state
        .config
        .lock()
        .map_err(|_| "配置锁已损坏".to_string())?;
    let current = config
        .hosts
        .iter_mut()
        .find(|item| item.id == id)
        .ok_or("主机不存在")?;
    current
        .applied_changes
        .retain(|item| item.target != "shell");
    current.applied_changes.push(change.clone());
    state.save_config(&config)?;
    Ok(change.operation_id)
}

#[tauri::command]
fn remove_shell(id: String, state: State<'_, AppState>) -> Result<String, String> {
    let host = get_host(&state, &id)?;
    let change = host
        .applied_changes
        .iter()
        .find(|item| item.target == "shell")
        .cloned()
        .ok_or("该主机没有 ProxyGo Shell 配置")?;
    run_ssh(
        &host,
        &["sh", "-s"],
        Some(&remove_shell_script(&change, &host)),
    )?;
    let mut config = state
        .config
        .lock()
        .map_err(|_| "配置锁已损坏".to_string())?;
    if let Some(current) = config.hosts.iter_mut().find(|item| item.id == id) {
        current
            .applied_changes
            .retain(|item| item.operation_id != change.operation_id);
    }
    state.save_config(&config)?;
    Ok("已移除 Shell 代理；检测到外部修改时仅删除 ProxyGo 配置块".into())
}

fn main() {
    let app = tauri::Builder::default()
        .manage(AppState::new())
        .invoke_handler(tauri::generate_handler![
            list_hosts,
            save_host,
            delete_host,
            start_tunnel,
            stop_tunnel,
            test_ssh,
            test_proxy,
            test_proxy_target,
            docker_compose_config,
            docker_config,
            apply_shell,
            remove_shell
        ])
        .build(tauri::generate_context!())
        .expect("启动 ProxyGo 失败");
    let monitor = app.handle().clone();
    std::thread::spawn(move || loop {
        if !monitor
            .state::<AppState>()
            .monitor_running
            .load(Ordering::Relaxed)
        {
            break;
        }
        monitor.state::<AppState>().monitor_tunnels();
        std::thread::sleep(Duration::from_millis(500));
    });
    app.run(|app, event| {
        if let tauri::RunEvent::Exit = event {
            app.state::<AppState>().stop_all_tunnels();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;

    fn host() -> HostConfig {
        HostConfig {
            id: "dev-1".into(),
            name: "开发机".into(),
            host: "server.example.com".into(),
            port: 22,
            username: "dev".into(),
            identity_file: None,
            ssh_config: None,
            proxy_jump: None,
            docker_registry_mirrors: Vec::new(),
            local_proxy: LocalProxy {
                kind: ProxyKind::Socks5,
                host: "127.0.0.1".into(),
                port: 7890,
            },
            remote_port: 18080,
            auto_reconnect: true,
            applied_changes: Vec::new(),
            proxy_tests: default_proxy_tests(),
        }
    }

    #[test]
    fn shell_block_uses_remote_port_and_is_marked() {
        let value = proxy_block(&host());
        assert!(value.contains("proxygo:dev-1"));
        assert!(value.contains("socks5h://127.0.0.1:18080"));
        assert!(apply_shell_script(&host(), "dev-1-shell-1", None)
            .contains("operations/dev-1-shell-1.json"));
    }

    #[test]
    fn invalid_proxy_host_is_rejected() {
        let mut value = host();
        value.local_proxy.host = "bad host".into();
        assert!(validate_host(&value).is_err());
    }

    #[test]
    fn default_proxy_tests_include_google_and_github() {
        let tests = default_proxy_tests();
        assert_eq!(tests.len(), 2);
        assert_eq!(tests[0].id, "google");
        assert_eq!(tests[1].id, "github");
    }

    #[test]
    fn duplicate_proxy_test_ids_are_rejected() {
        let mut value = host();
        value.proxy_tests = vec![
            ProxyTestTarget {
                id: "same".into(),
                name: "A".into(),
                icon: "A".into(),
                url: "https://a.example".into(),
            },
            ProxyTestTarget {
                id: "same".into(),
                name: "B".into(),
                icon: "B".into(),
                url: "https://b.example".into(),
            },
        ];
        assert!(validate_host(&value).is_err());
    }

    #[test]
    fn ssh_timeout_is_reported() {
        let mut child = Command::new("sh")
            .args(["-c", "sleep 1"])
            .spawn()
            .expect("启动超时测试命令失败");
        assert!(wait_for_child(&mut child, Duration::from_millis(10))
            .expect_err("命令应超时")
            .contains("SSH 命令超时"));
    }

    #[test]
    fn docker_config_uses_host_network() {
        let value = docker_compose_snippet(&host());
        assert!(value.contains("network_mode: host"));
        assert!(value.contains("build:"));
        assert!(value.contains("HTTP_PROXY: \"socks5h://127.0.0.1:18080\""));
        assert!(value.contains("socks5h://127.0.0.1:18080"));
        assert!(value.contains("NO_PROXY: \"localhost,127.0.0.1\""));
    }

    #[test]
    fn invalid_ssh_identity_is_rejected() {
        let mut value = host();
        value.username = "dev user".into();
        assert!(validate_host(&value).is_err());
    }

    #[test]
    fn docker_daemon_config_uses_registry_mirrors() {
        let mut value = host();
        value.docker_registry_mirrors = vec!["https://mirror.example.com".into()];
        let snippet = docker_daemon_snippet(&value);
        assert!(snippet.contains("registry-mirrors"));
        assert!(snippet.contains("https://mirror.example.com"));
    }

    #[test]
    fn invalid_registry_mirror_is_rejected() {
        let mut value = host();
        value.docker_registry_mirrors = vec!["mirror.example.com".into()];
        assert!(validate_host(&value).is_err());
    }

    fn run_script(script: &str, home: &std::path::Path) -> String {
        let mut child = Command::new("sh")
            .arg("-s")
            .env("HOME", home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("启动测试 shell 失败");
        child
            .stdin
            .take()
            .expect("打开测试 shell 输入失败")
            .write_all(script.as_bytes())
            .expect("写入测试 shell 失败");
        let output = child.wait_with_output().expect("等待测试 shell 失败");
        assert!(
            output.status.success(),
            "shell failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("测试 shell 输出不是 UTF-8")
    }

    #[test]
    fn shell_reapply_keeps_original_backup_and_external_edits() {
        let home = std::env::temp_dir().join(now_id("proxygo-test"));
        fs::create_dir_all(&home).expect("创建测试目录失败");
        let bashrc = home.join(".bashrc");
        let original = "export LANG=C\n";
        fs::write(&bashrc, original).expect("写入测试 bashrc 失败");

        let first_id = "dev-1-shell-first";
        let first_output = run_script(&apply_shell_script(&host(), first_id, None), &home);
        let first_parts: Vec<&str> = first_output.trim().split('|').collect();
        assert_eq!(first_parts.len(), 4);
        let first = AppliedChange {
            operation_id: first_id.into(),
            target: "shell".into(),
            file: first_parts[0].into(),
            backup: first_parts[1].into(),
            before_hash: first_parts[2].into(),
            after_hash: first_parts[3].into(),
        };

        let second_output = run_script(
            &apply_shell_script(&host(), "dev-1-shell-second", Some(&first)),
            &home,
        );
        let second_parts: Vec<&str> = second_output.trim().split('|').collect();
        assert_eq!(second_parts.len(), 4);
        assert_eq!(second_parts[1], first.backup);
        assert_eq!(second_parts[2], first.before_hash);

        fs::OpenOptions::new()
            .append(true)
            .open(&bashrc)
            .expect("打开测试 bashrc 失败")
            .write_all(b"export USER_EDIT=1\n")
            .expect("写入外部修改失败");
        let second = AppliedChange {
            operation_id: "dev-1-shell-second".into(),
            target: "shell".into(),
            file: second_parts[0].into(),
            backup: second_parts[1].into(),
            before_hash: second_parts[2].into(),
            after_hash: second_parts[3].into(),
        };
        run_script(&remove_shell_script(&second, &host()), &home);
        let restored = fs::read_to_string(&bashrc).expect("读取恢复 bashrc 失败");
        assert_eq!(restored, format!("{original}export USER_EDIT=1\n"));
        assert!(!restored.contains("proxygo:dev-1"));
        fs::remove_dir_all(home).expect("清理测试目录失败");
    }
}
