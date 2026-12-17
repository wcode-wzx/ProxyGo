mod relay;
mod tunnel;

use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tauri::{Manager, State};
use tunnel::{Status, Tunnel};

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
enum ProxyKind {
    #[default]
    Http,
    Https,
    Socks5,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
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

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SshHostCandidate {
    alias: String,
    hostname: String,
    username: String,
    port: u16,
    identity_file: Option<String>,
    proxy_jump: Option<String>,
    ssh_config: String,
    warning: Option<String>,
    existing_id: Option<String>,
    importable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SshImportPreview {
    path: String,
    hosts: Vec<SshHostCandidate>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DetectedProxy {
    proxy: LocalProxy,
    source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ImportResult {
    imported: usize,
    skipped: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SshImportItem {
    candidate: SshHostCandidate,
    proxy: LocalProxy,
    remote_port: u16,
    overwrite: bool,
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
    ssh_alias: Option<String>,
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
    connected_at: Option<u64>,
    disconnected_at: Option<u64>,
    reconnect_count: u32,
    last_error: Option<String>,
    traffic: Option<relay::Snapshot>,
    history: Vec<tunnel::Session>,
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

fn imported_host_id(alias: &str) -> String {
    let safe = alias
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '-' || character == '_' {
                character
            } else {
                '-'
            }
        })
        .collect::<String>();
    format!("ssh-{}", safe.trim_matches('-'))
}

fn expand_home(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(path)
}

fn default_ssh_config_path() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".ssh/config")
}

fn run_command(command: &mut Command, label: &str) -> Result<String, String> {
    let output = command
        .output()
        .map_err(|error| format!("{label}失败: {error}"))?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if detail.is_empty() {
            format!("{label}失败，退出码 {:?}", output.status.code())
        } else {
            format!("{label}失败: {detail}")
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn ssh_config_include_patterns(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let keyword = parts.next()?;
            keyword.eq_ignore_ascii_case("include").then(|| {
                parts
                    .take_while(|value| !value.starts_with('#'))
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
        })
        .flatten()
        .collect()
}

fn wildcard_match(pattern: &str, value: &str) -> bool {
    let (mut pattern_index, mut value_index, mut star, mut checkpoint) = (0, 0, None, 0);
    let pattern = pattern.as_bytes();
    let value = value.as_bytes();
    while value_index < value.len() {
        if pattern_index < pattern.len()
            && (pattern[pattern_index] == value[value_index] || pattern[pattern_index] == b'?')
        {
            pattern_index += 1;
            value_index += 1;
        } else if pattern_index < pattern.len() && pattern[pattern_index] == b'*' {
            star = Some(pattern_index);
            pattern_index += 1;
            checkpoint = value_index;
        } else if let Some(star_index) = star {
            pattern_index = star_index + 1;
            checkpoint += 1;
            value_index = checkpoint;
        } else {
            return false;
        }
    }
    while pattern_index < pattern.len() && pattern[pattern_index] == b'*' {
        pattern_index += 1;
    }
    pattern_index == pattern.len()
}

fn expand_ssh_include(base: &Path, pattern: &str) -> Vec<PathBuf> {
    let pattern = if let Some(rest) = pattern.strip_prefix("~/") {
        dirs::home_dir().map_or_else(|| PathBuf::from(pattern), |home| home.join(rest))
    } else {
        let path = PathBuf::from(pattern);
        if path.is_absolute() {
            path
        } else {
            base.parent()
                .unwrap_or_else(|| std::path::Path::new("."))
                .join(path)
        }
    };
    let mut matches = Vec::new();
    expand_ssh_include_path(&pattern, PathBuf::new(), &mut matches);
    matches
}

fn expand_ssh_include_path(pattern: &Path, current: PathBuf, matches: &mut Vec<PathBuf>) {
    let Some(component) = pattern.components().next() else {
        if current.is_file() {
            matches.push(current);
        }
        return;
    };
    let remainder = pattern
        .strip_prefix(component.as_os_str())
        .unwrap_or(pattern);
    let name = component.as_os_str().to_string_lossy();
    let current = if name == "/" {
        PathBuf::from("/")
    } else if name == "." {
        current
    } else if name == ".." {
        current
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."))
            .to_path_buf()
    } else {
        current.join(component.as_os_str())
    };
    if name.contains('*') || name.contains('?') {
        let parent = if current == component.as_os_str() {
            PathBuf::from(".")
        } else {
            current
                .parent()
                .unwrap_or_else(|| std::path::Path::new("."))
                .to_path_buf()
        };
        if let Ok(entries) = fs::read_dir(parent) {
            for entry in entries.flatten() {
                if wildcard_match(&name, &entry.file_name().to_string_lossy()) {
                    let mut next = entry.path();
                    if !remainder.as_os_str().is_empty() {
                        next.push(remainder);
                    }
                    expand_ssh_include_path(&next, PathBuf::new(), matches);
                }
            }
        }
    } else if remainder.as_os_str().is_empty() {
        if current.is_file() {
            matches.push(current);
        }
    } else {
        expand_ssh_include_path(remainder, current, matches);
    }
}

fn ssh_config_files(path: &Path) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    let mut visited = HashSet::new();
    let mut pending = vec![path.to_path_buf()];
    while let Some(current) = pending.pop() {
        let current = current
            .canonicalize()
            .map_err(|error| format!("读取 SSH config {} 失败: {error}", current.display()))?;
        if !visited.insert(current.clone()) {
            continue;
        }
        let text = fs::read_to_string(&current)
            .map_err(|error| format!("读取 SSH config {} 失败: {error}", current.display()))?;
        for include in ssh_config_include_patterns(&text) {
            pending.extend(expand_ssh_include(&current, &include));
        }
        files.push(current);
    }
    Ok(files)
}

fn ssh_config_aliases(path: &Path) -> Result<Vec<String>, String> {
    let mut aliases = Vec::new();
    for file in ssh_config_files(path)? {
        let text =
            fs::read_to_string(&file).map_err(|error| format!("读取 SSH config 失败: {error}"))?;
        for line in text.lines() {
            let mut parts = line.split_whitespace();
            let Some(keyword) = parts.next() else {
                continue;
            };
            if !keyword.eq_ignore_ascii_case("host") {
                continue;
            }
            for alias in parts.take_while(|value| !value.starts_with('#')) {
                if !alias.contains('*') && !alias.contains('?') && !alias.starts_with('!') {
                    aliases.push(alias.into());
                }
            }
        }
    }
    aliases.sort();
    aliases.dedup();
    Ok(aliases)
}

fn ssh_config_warnings(path: &Path) -> Result<Vec<String>, String> {
    let files = ssh_config_files(path)?;
    let mut includes = Vec::new();
    let mut has_match = false;
    for file in files {
        let text =
            fs::read_to_string(&file).map_err(|error| format!("读取 SSH config 失败: {error}"))?;
        includes.extend(ssh_config_include_patterns(&text));
        has_match |= text.lines().any(|line| {
            line.split_whitespace()
                .next()
                .is_some_and(|keyword| keyword.eq_ignore_ascii_case("match"))
        });
    }
    includes.sort();
    includes.dedup();
    let mut warnings = Vec::new();
    if !includes.is_empty() {
        warnings.push(format!(
            "配置包含 Include（{}），导入后继续使用原 SSH config",
            includes.join(", ")
        ));
    }
    if has_match {
        warnings.push("配置包含 Match 条件，已使用 ssh -G 按当前别名解析".into());
    }
    Ok(warnings)
}

fn ssh_config_values(
    path: &Path,
    alias: &str,
    mut warnings: Vec<String>,
) -> Result<SshHostCandidate, String> {
    if !valid_ssh_field(alias) {
        return Err("SSH 别名包含不支持的字符".into());
    }
    let mut command = Command::new("ssh");
    command.args(["-G", "-F"]).arg(path).arg("--").arg(alias);
    let output = run_command(&mut command, "解析 SSH config")?;
    let mut values: HashMap<&str, Vec<String>> = HashMap::new();
    for line in output.lines() {
        let mut parts = line.splitn(2, char::is_whitespace);
        if let (Some(key), Some(value)) = (parts.next(), parts.next()) {
            values
                .entry(key)
                .or_default()
                .push(value.trim().to_string());
        }
    }
    let hostname = values
        .get("hostname")
        .and_then(|values| values.first())
        .filter(|value| !value.is_empty() && value.as_str() != "none")
        .cloned()
        .ok_or_else(|| format!("主机 {alias} 没有有效的 HostName"))?;
    let username = values
        .get("user")
        .and_then(|values| values.first())
        .filter(|value| !value.is_empty() && value.as_str() != "none")
        .cloned()
        .ok_or_else(|| format!("主机 {alias} 没有有效的 User"))?;
    let port = values
        .get("port")
        .and_then(|values| values.first())
        .and_then(|value| value.parse().ok())
        .unwrap_or(22);
    let identity_files = values
        .get("identityfile")
        .into_iter()
        .flatten()
        .filter(|value| !value.is_empty() && value.as_str() != "none")
        .cloned()
        .collect::<Vec<_>>();
    let identity_file = identity_files.first().cloned();
    let proxy_jump = values
        .get("proxyjump")
        .and_then(|values| values.first())
        .filter(|value| !value.is_empty() && value.as_str() != "none")
        .cloned();
    if identity_files.len() > 1 {
        warnings.push(format!(
            "此主机配置了 {} 个 IdentityFile，导入首个路径：{}",
            identity_files.len(),
            identity_files[0]
        ));
    }
    if values
        .get("proxycommand")
        .and_then(|values| values.first())
        .is_some_and(|value| value != "none")
    {
        warnings.push("此主机使用 ProxyCommand，导入后仍保留 SSH config 路径".into());
    }
    warnings.sort();
    warnings.dedup();
    let warning = (!warnings.is_empty()).then(|| warnings.join("；"));
    Ok(SshHostCandidate {
        alias: alias.into(),
        hostname,
        username,
        port,
        identity_file,
        proxy_jump,
        ssh_config: path.to_string_lossy().into_owned(),
        warning,
        existing_id: None,
        importable: true,
    })
}

fn parse_proxy_url(value: &str, source: &str) -> Option<DetectedProxy> {
    let value = value.trim();
    let (scheme, rest) = value.split_once("://")?;
    let kind = match scheme.to_ascii_lowercase().as_str() {
        "http" => ProxyKind::Http,
        "https" => ProxyKind::Https,
        "socks5" | "socks5h" => ProxyKind::Socks5,
        _ => return None,
    };
    let endpoint = rest.rsplit('@').next().unwrap_or(rest);
    let endpoint = endpoint.split('/').next().unwrap_or(endpoint);
    let (host, port) = endpoint.rsplit_once(':')?;
    let port = port.parse().ok()?;
    if host.is_empty() || port == 0 {
        return None;
    }
    Some(DetectedProxy {
        proxy: LocalProxy {
            kind,
            host: host.trim_matches(['[', ']']).into(),
            port,
        },
        source: source.into(),
    })
}

fn detected_proxy(kind: ProxyKind, host: &str, port: u16, source: &str) -> Option<DetectedProxy> {
    (!host.is_empty() && port > 0).then(|| DetectedProxy {
        proxy: LocalProxy {
            kind,
            host: host.trim_matches(['[', ']']).into(),
            port,
        },
        source: source.into(),
    })
}

fn unquote_command_value(value: &str) -> &str {
    value.trim().trim_matches(['\'', '"'])
}

fn detect_local_proxies() -> Vec<DetectedProxy> {
    let mut proxies = Vec::new();
    for name in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ] {
        if let Ok(value) = std::env::var(name) {
            if let Some(proxy) = parse_proxy_url(&value, &format!("环境变量 {name}")) {
                proxies.push(proxy);
            }
        }
    }
    if cfg!(target_os = "macos") {
        let mut command = Command::new("scutil");
        command.arg("--proxy");
        if let Ok(output) = run_command(&mut command, "读取系统代理") {
            let values = output
                .lines()
                .filter_map(|line| line.split_once(':'))
                .map(|(key, value)| (key.trim(), value.trim()))
                .collect::<HashMap<_, _>>();
            for (enabled, host, port, kind, label) in [
                (
                    "HTTPEnable",
                    "HTTPProxy",
                    "HTTPPort",
                    ProxyKind::Http,
                    "macOS HTTP 代理",
                ),
                (
                    "HTTPSEnable",
                    "HTTPSProxy",
                    "HTTPSPort",
                    ProxyKind::Https,
                    "macOS HTTPS 代理",
                ),
                (
                    "SOCKSEnable",
                    "SOCKSProxy",
                    "SOCKSPort",
                    ProxyKind::Socks5,
                    "macOS SOCKS5 代理",
                ),
            ] {
                if values.get(enabled) == Some(&"1") {
                    if let (Some(host), Some(port)) = (
                        values.get(host),
                        values.get(port).and_then(|value| value.parse().ok()),
                    ) {
                        proxies.push(DetectedProxy {
                            proxy: LocalProxy {
                                kind,
                                host: (*host).into(),
                                port,
                            },
                            source: label.into(),
                        });
                    }
                }
            }
        }
    }
    if cfg!(target_os = "linux") {
        let mut mode_command = Command::new("gsettings");
        mode_command.args(["get", "org.gnome.system.proxy", "mode"]);
        if run_command(&mut mode_command, "读取 Linux 系统代理模式")
            .ok()
            .map(|mode| unquote_command_value(&mode).to_ascii_lowercase())
            .as_deref()
            == Some("manual")
        {
            for (schema, kind, label) in [
                (
                    "org.gnome.system.proxy.http",
                    ProxyKind::Http,
                    "Linux HTTP 代理",
                ),
                (
                    "org.gnome.system.proxy.https",
                    ProxyKind::Https,
                    "Linux HTTPS 代理",
                ),
                (
                    "org.gnome.system.proxy.socks",
                    ProxyKind::Socks5,
                    "Linux SOCKS5 代理",
                ),
            ] {
                let mut host_command = Command::new("gsettings");
                host_command.args(["get", schema, "host"]);
                let mut port_command = Command::new("gsettings");
                port_command.args(["get", schema, "port"]);
                let host = run_command(&mut host_command, "读取 Linux 代理地址")
                    .ok()
                    .map(|value| unquote_command_value(&value).to_string());
                let port = run_command(&mut port_command, "读取 Linux 代理端口")
                    .ok()
                    .and_then(|value| unquote_command_value(&value).parse().ok());
                if let (Some(host), Some(port)) = (host, port) {
                    if let Some(proxy) = detected_proxy(kind, &host, port, label) {
                        proxies.push(proxy);
                    }
                }
            }
        }
    }
    if cfg!(target_os = "windows") {
        let mut command = Command::new("reg");
        command.args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings",
        ]);
        if let Ok(output) = run_command(&mut command, "读取 Windows 系统代理") {
            let mut enabled = false;
            let mut server = None;
            for line in output.lines() {
                let fields = line.split_whitespace().collect::<Vec<_>>();
                if fields.len() >= 3 && fields[0].eq_ignore_ascii_case("ProxyEnable") {
                    enabled = fields.last() == Some(&"0x1");
                } else if fields.len() >= 3 && fields[0].eq_ignore_ascii_case("ProxyServer") {
                    server = fields.last().copied();
                }
            }
            if enabled {
                if let Some(server) = server {
                    for entry in server.split(';') {
                        let (name, endpoint) = entry.split_once('=').unwrap_or(("http", entry));
                        let (host, port) = endpoint.rsplit_once(':').unwrap_or((endpoint, "8080"));
                        let kind = match name.to_ascii_lowercase().as_str() {
                            "https" => ProxyKind::Https,
                            "socks" | "socks5" => ProxyKind::Socks5,
                            _ => ProxyKind::Http,
                        };
                        if let Ok(port) = port.parse() {
                            if let Some(proxy) =
                                detected_proxy(kind, host, port, "Windows 系统代理")
                            {
                                proxies.push(proxy);
                            }
                        }
                    }
                }
            }
        }
    }
    let mut seen = HashSet::new();
    proxies.retain(|item| seen.insert(item.proxy.clone()));
    proxies
}

fn valid_ssh_field(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-:".contains(c))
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
    if !valid_ssh_field(&host.username)
        || !valid_ssh_field(&host.host)
        || host
            .ssh_alias
            .as_deref()
            .is_some_and(|alias| !valid_ssh_field(alias))
    {
        return Err("请填写有效的 SSH 用户名、主机地址和别名".into());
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
    format!(
        "{}@{}",
        host.username,
        host.ssh_alias.as_ref().unwrap_or(&host.host)
    )
}

fn tunnel_config_changed(old: &HostConfig, new: &HostConfig) -> bool {
    old.host != new.host
        || old.port != new.port
        || old.username != new.username
        || old.identity_file != new.identity_file
        || old.ssh_config != new.ssh_config
        || old.ssh_alias != new.ssh_alias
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
    if host.ssh_alias.is_some() {
        args.extend(["-o".into(), format!("HostName={}", host.host)]);
    }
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
                status: tunnel.map_or(Status::NeverConnected, |item| item.status),
                retry_in: tunnel.and_then(|item| item.retry_in(Instant::now())),
                error: tunnel.and_then(|item| item.error.clone()),
                connected_at: tunnel.and_then(|item| item.connected_at),
                disconnected_at: tunnel.and_then(|item| item.disconnected_at),
                reconnect_count: tunnel.map_or(0, |item| item.reconnect_count),
                last_error: tunnel.and_then(|item| item.last_error.clone()),
                traffic: tunnel.map(|item| item.traffic.snapshot()),
                history: tunnel
                    .map(|item| item.history.iter().cloned().collect())
                    .unwrap_or_default(),
                host,
            }
        })
        .collect())
}

#[tauri::command]
async fn scan_ssh_config(
    path: Option<String>,
    state: State<'_, AppState>,
) -> Result<SshImportPreview, String> {
    let path = path
        .filter(|value| !value.trim().is_empty())
        .map(|value| expand_home(&value))
        .unwrap_or_else(default_ssh_config_path);
    let mut preview = tauri::async_runtime::spawn_blocking(move || scan_candidates(&path))
        .await
        .map_err(|e| e.to_string())??;
    let config = state.config.lock().map_err(|_| "配置锁已损坏")?;
    for candidate in &mut preview.hosts {
        candidate.existing_id =
            matching_host(&config.hosts, &candidate.alias).map(|host| host.id.clone());
    }
    Ok(preview)
}

fn matching_host<'a>(hosts: &'a [HostConfig], alias: &str) -> Option<&'a HostConfig> {
    hosts
        .iter()
        .find(|host| host.ssh_alias.as_deref().unwrap_or(&host.name) == alias)
}

fn scan_candidates(path: &Path) -> Result<SshImportPreview, String> {
    let mut hosts = Vec::new();
    let warnings = ssh_config_warnings(path)?;
    for alias in ssh_config_aliases(path)? {
        match ssh_config_values(path, &alias, warnings.clone()) {
            Ok(candidate) => hosts.push(candidate),
            Err(error) => hosts.push(SshHostCandidate {
                alias,
                hostname: String::new(),
                username: String::new(),
                port: 22,
                identity_file: None,
                proxy_jump: None,
                ssh_config: path.to_string_lossy().into_owned(),
                warning: Some(error),
                existing_id: None,
                importable: false,
            }),
        }
    }
    Ok(SshImportPreview {
        path: path.to_string_lossy().into_owned(),
        hosts,
    })
}

#[tauri::command(async)]
fn detect_proxies() -> Vec<DetectedProxy> {
    detect_local_proxies()
}

#[tauri::command(async)]
fn choose_ssh_config() -> Result<String, String> {
    if !cfg!(target_os = "macos") {
        return Err("当前平台暂不支持原生文件选择，请手动填写 SSH config 路径".into());
    }
    let script = r#"POSIX path of (choose file with prompt "选择 SSH config" default location (path to home folder))"#;
    let mut command = Command::new("osascript");
    command.args(["-e", script]);
    run_command(&mut command, "选择 SSH config").map(|path| path.trim().into())
}

#[tauri::command]
fn import_ssh_hosts(
    items: Vec<SshImportItem>,
    state: State<'_, AppState>,
) -> Result<ImportResult, String> {
    import_batch(items, &state)
}

fn import_batch(items: Vec<SshImportItem>, state: &AppState) -> Result<ImportResult, String> {
    if items.is_empty() {
        return Err("请至少选择一台 SSH 主机".into());
    }
    let mut saved = state
        .config
        .lock()
        .map_err(|_| "配置锁已损坏".to_string())?;
    let tunnels = state.tunnels.lock().map_err(|_| "隧道锁已损坏")?;
    let mut config = saved.clone();
    let mut changed = HashSet::new();
    let mut imported = 0;
    let mut skipped = 0;
    for item in items {
        let candidate = item.candidate;
        if !candidate.importable {
            skipped += 1;
            continue;
        }
        let existing = matching_host(&saved.hosts, &candidate.alias);
        if existing.is_some() && !item.overwrite {
            skipped += 1;
            continue;
        }
        if candidate.existing_id.as_deref() != existing.map(|h| h.id.as_str())
            || item.overwrite != existing.is_some()
        {
            return Err(format!("主机 {} 已变化，请重新扫描", candidate.alias));
        }
        let id = existing
            .map(|h| h.id.clone())
            .unwrap_or_else(|| imported_host_id(&candidate.alias));
        if !changed.insert(id.clone())
            || (existing.is_none() && saved.hosts.iter().any(|h| h.id == id))
        {
            return Err(format!("主机 {} 的 ID 冲突，请检查别名", candidate.alias));
        }
        let mut host = HostConfig {
            id,
            name: candidate.alias.clone(),
            ssh_alias: Some(candidate.alias),
            host: candidate.hostname,
            port: candidate.port,
            username: candidate.username,
            identity_file: candidate.identity_file,
            ssh_config: Some(candidate.ssh_config),
            proxy_jump: candidate.proxy_jump,
            docker_registry_mirrors: Vec::new(),
            local_proxy: item.proxy,
            remote_port: item.remote_port,
            auto_reconnect: true,
            applied_changes: Vec::new(),
            proxy_tests: default_proxy_tests(),
        };
        if let Some(old) = existing {
            host.name.clone_from(&old.name);
            host.auto_reconnect = old.auto_reconnect;
            host.applied_changes.clone_from(&old.applied_changes);
            host.proxy_tests.clone_from(&old.proxy_tests);
            host.docker_registry_mirrors
                .clone_from(&old.docker_registry_mirrors);
            if tunnel_config_changed(old, &host) {
                if tunnels
                    .get(&old.id)
                    .is_some_and(|t| t.status != Status::Stopped)
                {
                    return Err(format!("请先停止主机 {} 的隧道", host.name));
                }
                if !old.applied_changes.is_empty() {
                    return Err(format!("请先恢复主机 {} 已应用的远程配置", host.name));
                }
            }
        }
        validate_host(&host)?;
        if let Some(entry) = config.hosts.iter_mut().find(|h| h.id == host.id) {
            *entry = host;
        } else {
            config.hosts.push(host);
        }
        imported += 1;
    }
    for host in config.hosts.iter().filter(|h| changed.contains(&h.id)) {
        if config
            .hosts
            .iter()
            .any(|h| h.id != host.id && h.remote_port == host.remote_port)
        {
            return Err(format!("远程监听端口 {} 已被占用", host.remote_port));
        }
    }
    if imported > 0 {
        state.save_config(&config)?;
        *saved = config;
    }
    Ok(ImportResult { imported, skipped })
}

#[tauri::command]
fn save_host(mut host: HostConfig, state: State<'_, AppState>) -> Result<(), String> {
    validate_host(&host)?;
    let mut config = state
        .config
        .lock()
        .map_err(|_| "配置锁已损坏".to_string())?;
    if let Some(existing) = config.hosts.iter_mut().find(|item| item.id == host.id) {
        let old = existing.clone();
        if host.ssh_config == existing.ssh_config {
            host.ssh_alias.clone_from(&existing.ssh_alias);
        }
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
            if !updated.auto_reconnect && tunnel.status == Status::Reconnecting {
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
    if let Some(tunnel) = tunnels.get_mut(&id) {
        tunnel.stop()?;
    }
    tunnels.remove(&id);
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
    let tunnel = tunnels
        .entry(id)
        .or_insert_with(|| Tunnel::new(host.clone()));
    tunnel.host = host;
    tunnel.start()
}

#[tauri::command]
fn close_stream(id: String, stream: u64, state: State<'_, AppState>) -> Result<(), String> {
    let tunnels = state.tunnels.lock().map_err(|_| "隧道锁已损坏")?;
    tunnels
        .get(&id)
        .ok_or("隧道不存在")?
        .traffic
        .disconnect(stream)
}

#[tauri::command]
fn stop_tunnel(id: String, state: State<'_, AppState>) -> Result<(), String> {
    let mut tunnels = state
        .tunnels
        .lock()
        .map_err(|_| "隧道锁已损坏".to_string())?;
    if let Some(tunnel) = tunnels.get_mut(&id) {
        tunnel.stop()?;
    }
    Ok(())
}

#[tauri::command]
async fn test_ssh(id: String, state: State<'_, AppState>) -> Result<String, String> {
    let host = get_host(&state, &id)?;
    tauri::async_runtime::spawn_blocking(move || run_ssh(&host, &["true"], None))
        .await
        .map_err(|e| e.to_string())??;
    Ok("SSH 连接成功".into())
}

#[derive(Debug, Serialize)]
struct ProxyTestResult {
    latency_ms: u64,
}

#[tauri::command]
async fn test_proxy_target(
    id: String,
    target: ProxyTestTarget,
    state: State<'_, AppState>,
) -> Result<ProxyTestResult, String> {
    let host = get_host(&state, &id)?;
    tauri::async_runtime::spawn_blocking(move || probe_proxy(host, target))
        .await
        .map_err(|e| e.to_string())?
}

fn probe_proxy(host: HostConfig, target: ProxyTestTarget) -> Result<ProxyTestResult, String> {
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
async fn test_proxy(id: String, state: State<'_, AppState>) -> Result<String, String> {
    let host = get_host(&state, &id)?;
    let target = host
        .proxy_tests
        .first()
        .cloned()
        .ok_or("没有配置代理测试目标")?;
    let result = test_proxy_target(id, target, state).await?;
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
            scan_ssh_config,
            detect_proxies,
            choose_ssh_config,
            import_ssh_hosts,
            save_host,
            delete_host,
            start_tunnel,
            stop_tunnel,
            close_stream,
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
            ssh_alias: None,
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
    fn batch_import_is_atomic_and_preserves_alias_and_preferences() {
        let root = std::env::temp_dir().join(now_id("proxygo-batch"));
        fs::create_dir(&root).unwrap();
        let path = root.join("config");
        fs::write(&path, "Host work\n HostName server.example.com\n User dev\n ProxyCommand false\nHost second\n HostName other.example.com\n").unwrap();
        let state = AppState {
            config_path: root.join("config.json"),
            config: Mutex::new(AppConfig {
                version: 1,
                hosts: vec![],
            }),
            tunnels: Mutex::default(),
            monitor_running: AtomicBool::new(false),
        };
        let item = |alias, remote_port| SshImportItem {
            candidate: ssh_config_values(&path, alias, vec![]).unwrap(),
            proxy: host().local_proxy,
            remote_port,
            overwrite: false,
        };
        let mut first = item("work", 18080);
        let second = item("second", 18080);
        assert!(import_batch(vec![first.clone(), second.clone()], &state).is_err());
        assert!(state.config.lock().unwrap().hosts.is_empty());
        assert!(!state.config_path.exists());
        fs::create_dir(&state.config_path).unwrap();
        assert!(import_batch(vec![first.clone()], &state).is_err());
        assert!(state.config.lock().unwrap().hosts.is_empty());
        fs::remove_dir(&state.config_path).unwrap();
        import_batch(vec![first.clone()], &state).unwrap();
        assert_eq!(
            import_batch(vec![first.clone()], &state).unwrap().skipped,
            1
        );
        {
            let mut cfg = state.config.lock().unwrap();
            let current = &mut cfg.hosts[0];
            current.name = "renamed".into();
            current.auto_reconnect = false;
            first.candidate.existing_id = Some(current.id.clone());
            first.overwrite = true;
            first.remote_port = 18081;
            let values = run_command(
                Command::new("ssh")
                    .arg("-G")
                    .args(ssh_base_args(current))
                    .arg(target(current)),
                "测试别名",
            )
            .unwrap();
            assert!(values.contains("proxycommand false"));
        }
        import_batch(vec![second, first], &state).unwrap();
        let cfg: AppConfig =
            serde_json::from_slice(&fs::read(&state.config_path).unwrap()).unwrap();
        assert_eq!(cfg.hosts[0].name, "renamed");
        assert!(!cfg.hosts[0].auto_reconnect);
        assert_eq!(cfg.hosts[0].remote_port, 18081);
        assert_eq!(cfg.hosts[1].remote_port, 18080);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ssh_alias_parser_ignores_patterns_and_comments() {
        let path = std::env::temp_dir().join(now_id("proxygo-ssh-config"));
        fs::write(
            &path,
            "Host *\nHost Dev staging # concrete hosts\nHost ?\nHost !excluded\n",
        )
        .expect("写入 SSH config 测试文件失败");
        let aliases = ssh_config_aliases(&path).expect("解析 SSH config 失败");
        fs::remove_file(path).ok();
        assert_eq!(aliases, ["Dev", "staging"]);
    }

    #[test]
    fn ssh_config_diagnostics_detect_include_and_match() {
        let path = std::env::temp_dir().join(now_id("proxygo-ssh-diagnostics"));
        fs::write(
            &path,
            "Include ~/.ssh/conf.d/*\nMatch host *.example.com\nHost dev\n  HostName 192.0.2.10\n",
        )
        .expect("写入 SSH diagnostics 测试文件失败");
        let warnings = ssh_config_warnings(&path).expect("读取 SSH diagnostics 失败");
        fs::remove_file(path).ok();
        assert!(warnings.iter().any(|warning| warning.contains("Include")));
        assert!(warnings.iter().any(|warning| warning.contains("Match")));
    }

    #[test]
    fn ssh_alias_parser_reads_included_files() {
        let root = std::env::temp_dir().join(now_id("proxygo-ssh-include"));
        let included_dir = root.join("conf.d");
        fs::create_dir_all(&included_dir).expect("创建 SSH Include 测试目录失败");
        fs::write(
            root.join("config"),
            "Include conf.d/*.conf\nHost main\n  HostName 192.0.2.1\n",
        )
        .expect("写入主 SSH config 测试文件失败");
        fs::write(
            included_dir.join("work.conf"),
            "Host included\n  HostName 192.0.2.2\n",
        )
        .expect("写入 Include SSH config 测试文件失败");
        let aliases = ssh_config_aliases(&root.join("config")).expect("解析 Include 失败");
        fs::remove_dir_all(root).ok();
        assert_eq!(aliases, ["included", "main"]);
    }

    #[test]
    fn ssh_candidate_warns_about_multiple_identity_files() {
        let path = std::env::temp_dir().join(now_id("proxygo-ssh-identities"));
        fs::write(
            &path,
            "Host dev\n  HostName 192.0.2.10\n  User deploy\n  IdentityFile ~/.ssh/first\n  IdentityFile ~/.ssh/second\n",
        )
        .expect("写入 IdentityFile 测试配置失败");
        let candidate = ssh_config_values(&path, "dev", vec![]).expect("解析 IdentityFile 失败");
        fs::remove_file(path).ok();
        assert_eq!(candidate.identity_file.as_deref(), Some("~/.ssh/first"));
        assert!(candidate
            .warning
            .as_deref()
            .is_some_and(|warning| warning.contains("2 个 IdentityFile")));
    }

    #[test]
    fn proxy_url_parser_supports_credentials_and_socks5h() {
        let detected = parse_proxy_url("socks5h://user:secret@[::1]:1080", "test")
            .expect("解析 SOCKS5 代理失败");
        assert_eq!(detected.proxy.kind, ProxyKind::Socks5);
        assert_eq!(detected.proxy.host, "::1");
        assert_eq!(detected.proxy.port, 1080);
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
