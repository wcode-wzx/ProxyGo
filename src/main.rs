#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod desktop;
mod mirrors;
mod ports;
mod relay;
mod tunnel;

use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};
use tauri::{Manager, State};
use tunnel::{Status, Tunnel};
use uuid::Uuid;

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
    #[serde(default)]
    owner_id: Option<Uuid>,
    target: String,
    file: String,
    backup: String,
    before_hash: String,
    after_hash: String,
    #[serde(default)]
    pending: bool,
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
    #[serde(default)]
    auto_connect: bool,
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
    forward_failed: bool,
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
    config: Result<Mutex<AppConfig>, String>,
    shell_busy: Mutex<HashSet<String>>,
    tunnels: Mutex<HashMap<String, Tunnel>>,
    monitor_running: AtomicBool,
}

fn default_auto_reconnect() -> bool {
    true
}

impl AppState {
    fn new(config_path: PathBuf) -> Self {
        let config = match fs::read(&config_path) {
            Ok(bytes) => serde_json::from_slice::<AppConfig>(&bytes)
                .map_err(|error| format!("配置格式错误：{error}")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(AppConfig {
                version: 1,
                hosts: Vec::new(),
            }),
            Err(error) => Err(format!("无法读取配置：{error}")),
        }
        .map_err(|error| {
            format!(
                "{error}。已停用配置写入，请检查 {} 后重启",
                config_path.display()
            )
        });
        Self {
            config_path,
            config: config.map(Mutex::new),
            shell_busy: Mutex::default(),
            tunnels: Mutex::default(),
            monitor_running: AtomicBool::new(true),
        }
    }

    fn lock_config(&self) -> Result<std::sync::MutexGuard<'_, AppConfig>, String> {
        self.config
            .as_ref()
            .map_err(Clone::clone)?
            .lock()
            .map_err(|_| "配置锁已损坏".into())
    }

    // Keep the installation identity separate from portable host configurations.
    fn shell_owner(&self, previous: Option<&AppliedChange>) -> Result<Uuid, String> {
        let path = self.config_path.with_file_name("device-id");
        let id = load_device_id(&path)
            .map_err(|err| format!("无法读取或创建设备标识 {}：{err}", path.display()))?;
        if previous
            .and_then(|c| c.owner_id)
            .is_some_and(|owner| owner != id)
        {
            return Err("配置归属冲突：本地恢复记录属于其他设备。请在原设备上移除配置。".into());
        }
        Ok(id)
    }

    fn commit_config(&self, saved: &mut AppConfig, next: AppConfig) -> Result<(), String> {
        self.save_config(&next)?;
        *saved = next;
        Ok(())
    }

    fn save_config(&self, config: &AppConfig) -> Result<(), String> {
        self.config.as_ref().map_err(Clone::clone)?;
        let parent = self.config_path.parent().ok_or("无法确定配置目录")?;
        fs::create_dir_all(parent).map_err(|e| format!("创建配置目录失败: {e}"))?;
        let json = serde_json::to_vec_pretty(config).map_err(|e| format!("序列化配置失败: {e}"))?;
        let temp = self
            .config_path
            .with_extension(format!("json.{}.tmp", std::process::id()));
        let mut file = fs::File::create_new(&temp).map_err(|e| format!("创建临时配置失败: {e}"))?;
        let result = (|| {
            file.write_all(&json)
                .and_then(|_| file.sync_all())
                .map_err(|e| format!("写入配置失败: {e}"))?;
            fs::rename(&temp, &self.config_path).map_err(|e| format!("替换配置失败: {e}"))
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }

    fn restore_tunnels(&self) -> Result<(), String> {
        let config = self.lock_config()?;
        let mut tunnels = self.tunnels.lock().map_err(|_| "隧道锁已损坏")?;
        for host in config.hosts.iter().filter(|host| host.auto_connect) {
            // Keep failures visible on the host without blocking other profiles.
            let _ = connect_host(&mut tunnels, host);
        }
        Ok(())
    }

    fn monitor_tunnels(&self) -> (usize, usize) {
        let (mut connected, mut pending) = (0, 0);
        if let Ok(mut tunnels) = self.tunnels.lock() {
            let now = Instant::now();
            for tunnel in tunnels.values_mut() {
                tunnel.tick(now);
                match tunnel.status {
                    Status::Connected => connected += 1,
                    Status::Connecting | Status::Reconnecting => pending += 1,
                    _ => {}
                }
            }
        }
        (connected, pending)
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

fn load_device_id(path: &Path) -> std::io::Result<Uuid> {
    if !path.try_exists()? {
        let id = Uuid::new_v4();
        let temp = path.with_extension(format!("{id}.tmp"));
        // Publish a complete UUID without replacing one created by a concurrent process.
        fs::write(&temp, id.to_string())?;
        let result = fs::hard_link(&temp, path);
        let _ = fs::remove_file(temp);
        if let Err(error) = result {
            if error.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(error);
            }
        }
    }
    fs::read_to_string(path)?
        .trim()
        .parse()
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))
}

fn now_id(prefix: &str) -> String {
    format!("{prefix}-{}", Uuid::new_v4())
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

fn desktop_command(program: &str) -> Command {
    let command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut command = command;
        command.creation_flags(CREATE_NO_WINDOW);
        command
    }
    #[cfg(not(windows))]
    {
        command
    }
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
    let mut command = desktop_command("ssh");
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
        let mut command = desktop_command("reg");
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

fn ssh_target_changed(old: &HostConfig, new: &HostConfig) -> bool {
    old.host != new.host
        || old.port != new.port
        || old.username != new.username
        || old.identity_file != new.identity_file
        || old.ssh_config != new.ssh_config
        || old.ssh_alias != new.ssh_alias
        || old.proxy_jump != new.proxy_jump
}

fn remote_config_changed(old: &HostConfig, new: &HostConfig) -> bool {
    ssh_target_changed(old, new)
        || old.local_proxy.kind != new.local_proxy.kind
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
    let mut command = desktop_command("ssh");
    command
        .args(ssh_base_args(host))
        .arg(target(host))
        .args(remote_args);
    run_piped_command(&mut command, input, timeout)
}

// Keep draining both pipes even when the retained output reaches its limit.
fn read_command_output(mut pipe: impl Read) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    pipe.by_ref().take(64 * 1024).read_to_end(&mut bytes)?;
    std::io::copy(&mut pipe, &mut std::io::sink())?;
    Ok(bytes)
}

fn run_piped_command(
    command: &mut Command,
    input: Option<&str>,
    timeout: Duration,
) -> Result<String, String> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    command.stdin(if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    let mut child = command.spawn().map_err(|e| format!("启动 ssh 失败: {e}"))?;
    let stdout = child.stdout.take().expect("stdout configured as pipe");
    let stderr = child.stderr.take().expect("stderr configured as pipe");
    let output = std::thread::spawn(move || read_command_output(stdout));
    let errors = std::thread::spawn(move || read_command_output(stderr));
    let writer = child.stdin.take().map(|mut stdin| {
        let script = input.unwrap_or_default().to_owned();
        std::thread::spawn(move || stdin.write_all(script.as_bytes()))
    });
    let status = wait_for_child(&mut child, timeout)?;
    let collect = |handle: std::thread::JoinHandle<std::io::Result<Vec<u8>>>| {
        handle
            .join()
            .map_err(|_| "读取 ssh 输出的线程异常")?
            .map_err(|e| format!("读取 ssh 输出失败: {e}"))
    };
    let stdout = collect(output)?;
    let stderr = collect(errors)?;
    if !status.success() {
        let message = String::from_utf8_lossy(&stderr).trim().to_string();
        return Err(if message.is_empty() {
            format!("ssh 退出码 {:?}", status.code())
        } else {
            message
        });
    }
    if let Some(writer) = writer {
        writer
            .join()
            .map_err(|_| "发送远程脚本的线程异常")?
            .map_err(|e| format!("发送远程脚本失败: {e}"))?;
    }
    Ok(String::from_utf8_lossy(&stdout).to_string())
}

fn wait_for_child(
    child: &mut std::process::Child,
    timeout: Duration,
) -> Result<std::process::ExitStatus, String> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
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

fn legacy_proxy_block(host: &HostConfig) -> String {
    let value = shell_quote(&proxy_url(host));
    format!("# >>> proxygo:{} >>>\nexport HTTP_PROXY={value}\nexport HTTPS_PROXY={value}\nexport ALL_PROXY={value}\nexport http_proxy={value}\nexport https_proxy={value}\nexport all_proxy={value}\n# <<< proxygo:{} <<<", host.id, host.id)
}

fn proxy_block(host: &HostConfig, owner: Uuid) -> String {
    let functions =
        include_str!("proxy_functions.bash").replace("__PROXYGO_URL__", &proxy_url(host));
    format!(
        "# >>> proxygo:{id} >>>\n# proxygo-owner: {owner}\n{functions}# <<< proxygo:{id} <<<",
        id = host.id
    )
}

const SHELL_HELPERS: &str = include_str!("shell_helpers.sh");

fn shell_setup(
    host: &HostConfig,
    operation_id: &str,
    owner: Uuid,
    previous: Option<&AppliedChange>,
) -> String {
    let legacy = previous.filter(|change| change.owner_id.is_none());
    format!(
        r#"{SHELL_HELPERS}
operation={operation}
owner={owner}
marker=proxygo:{id}
file="$HOME/.bashrc"
legacy_operation={legacy_operation}
legacy_hash={legacy_hash}
legacy_block={legacy_block}
lock_shell"#,
        operation = shell_quote(operation_id),
        id = host.id,
        legacy_operation = shell_quote(legacy.map_or("", |change| &change.operation_id)),
        legacy_hash = shell_quote(legacy.map_or("", |change| &change.after_hash)),
        legacy_block = shell_quote(&legacy.map(|_| legacy_proxy_block(host)).unwrap_or_default()),
    )
}

fn apply_shell_script(
    host: &HostConfig,
    operation_id: &str,
    previous_change: Option<&AppliedChange>,
    owner: Uuid,
) -> String {
    let setup = shell_setup(host, operation_id, owner, previous_change);
    let block = proxy_block(host, owner);
    let backup_setup = match previous_change {
        Some(change) => format!(
            "backup={}\nbefore={}",
            shell_quote(&change.backup),
            shell_quote(&change.before_hash)
        ),
        None => r#"backup="$HOME/.proxygo/backups/$operation-bashrc"
before=$current
if [ -e "$file" ]; then cp -p "$file" "$backup"; else : > "$backup"; fi"#
            .into(),
    };
    format!(
        r#"{setup}
mode=apply
strip_block
mkdir -p "$HOME/.proxygo/backups" "$HOME/.proxygo/operations"
{backup_setup}
if [ -s "$tmp" ] && [ -n "$(tail -c 1 "$tmp")" ]; then printf '\n' >> "$tmp"; fi
cat >> "$tmp" <<'PROXYGO_BLOCK'
{block}
PROXYGO_BLOCK
write_file
after=$(hash_file "$file")
cat > "$HOME/.proxygo/operations/{operation_id}.json" <<PROXYGO_STATE
{{"version":2,"operation_id":"{operation_id}","owner_id":"{owner}","target":"shell","file":"$HOME/.bashrc","backup":"$backup","before_hash":"$before","after_hash":"$after"}}
PROXYGO_STATE
printf '%s|%s|%s|%s\n' "$file" "$backup" "$before" "$after"
"#,
    )
}

fn remove_shell_script(change: &AppliedChange, host: &HostConfig, owner: Uuid) -> String {
    let setup = shell_setup(host, &change.operation_id, owner, Some(change));
    // If the apply reply was lost, only remove the validated block. We have no
    // verified hash that would permit restoring a complete backup.
    let backup = if change.pending {
        "\"$HOME/.proxygo/backups/$operation-bashrc\"".into()
    } else {
        shell_quote(&change.backup)
    };
    format!(
        r#"{setup}
mode=remove
backup={backup}
strip_block
if [ -n "$range" ]; then
  # A reapply can update the hash even when the user edited unrelated lines.
  # Restore the original bytes only if removing the block yields the same content.
  if [ "$current" = {after} ] && [ -f "$backup" ] && [ {before} = missing ] && [ ! -s "$tmp" ]; then
    check_unchanged
    rm -f "$file"
  else
    if [ "$current" = {after} ] && [ -f "$backup" ] && [ "$(hash_file "$backup")" = {before} ] &&
       awk '{{print}}' "$backup" | cmp -s - "$tmp"; then
      cat "$backup" > "$tmp"
    fi
    write_file
  fi
fi
rm -f "$HOME/.proxygo/operations/$operation.json"
printf '%s\n' removed
"#,
        before = shell_quote(&change.before_hash),
        after = shell_quote(&change.after_hash),
    )
}

fn get_host(state: &AppState, id: &str) -> Result<HostConfig, String> {
    let config = state.lock_config()?;
    config
        .hosts
        .iter()
        .find(|host| host.id == id)
        .cloned()
        .ok_or("主机不存在".into())
}

#[tauri::command]
fn list_hosts(state: State<'_, AppState>) -> Result<Vec<HostSummary>, String> {
    let config = state.lock_config()?;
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
                forward_failed: tunnel.is_some_and(Tunnel::forward_failed),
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
    let config = state.lock_config()?;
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
    let mut saved = state.lock_config()?;
    let mut tunnels = state.tunnels.lock().map_err(|_| "隧道锁已损坏")?;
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
            auto_connect: false,
            auto_reconnect: true,
            applied_changes: Vec::new(),
            proxy_tests: default_proxy_tests(),
        };
        if let Some(old) = existing {
            host.name.clone_from(&old.name);
            host.auto_connect = old.auto_connect;
            host.auto_reconnect = old.auto_reconnect;
            host.applied_changes.clone_from(&old.applied_changes);
            host.proxy_tests.clone_from(&old.proxy_tests);
            host.docker_registry_mirrors
                .clone_from(&old.docker_registry_mirrors);
            check_host_update(state, old, &host, &tunnels)?;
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
        state.commit_config(&mut saved, config)?;
        for host in saved.hosts.iter().filter(|h| changed.contains(&h.id)) {
            if let Some(tunnel) = tunnels.get_mut(&host.id) {
                if remote_config_changed(&tunnel.host, host) {
                    tunnel.error = None;
                }
                tunnel.host.clone_from(host);
            }
        }
    }
    Ok(ImportResult { imported, skipped })
}

fn check_shell_idle(state: &AppState, id: &str) -> Result<(), String> {
    if state
        .shell_busy
        .lock()
        .map_err(|_| "Shell 操作锁已损坏")?
        .contains(id)
    {
        return Err("正在处理该主机的远程配置，请稍后重试".into());
    }
    Ok(())
}

fn check_host_update(
    state: &AppState,
    old: &HostConfig,
    new: &HostConfig,
    tunnels: &HashMap<String, Tunnel>,
) -> Result<(), String> {
    check_shell_idle(state, &old.id)?;
    let remote_changed = remote_config_changed(old, new);
    let ssh_changed = ssh_target_changed(old, new);
    if remote_changed
        && old
            .applied_changes
            .iter()
            .any(|c| ssh_changed || c.target == "shell")
    {
        return Err(format!(
            "请先在原主机「{}」上移除并恢复已应用的远程配置",
            old.name
        ));
    }
    if (remote_changed || old.local_proxy != new.local_proxy)
        && tunnels
            .get(&old.id)
            .is_some_and(|t| t.status != Status::Stopped)
    {
        return Err(format!(
            "请先停止主机「{}」的隧道，再修改连接或代理参数",
            old.name
        ));
    }
    Ok(())
}

#[tauri::command]
fn save_host(host: HostConfig, state: State<'_, AppState>) -> Result<(), String> {
    save_host_config(host, &state)
}

fn save_host_config(mut host: HostConfig, state: &AppState) -> Result<(), String> {
    let mut saved = state.lock_config()?;
    let mut tunnels = state.tunnels.lock().map_err(|_| "隧道锁已损坏")?;
    let mut next = saved.clone();
    // Recovery records belong to the backend, never to an editable form.
    host.applied_changes.clear();
    if let Some(existing) = next.hosts.iter_mut().find(|item| item.id == host.id) {
        if host.ssh_config == existing.ssh_config {
            host.ssh_alias.clone_from(&existing.ssh_alias);
        }
        check_host_update(state, existing, &host, &tunnels)?;
        host.applied_changes.clone_from(&existing.applied_changes);
        *existing = host.clone();
    } else {
        next.hosts.push(host.clone());
    }
    validate_host(&host)?;
    next.version = 1;
    state.commit_config(&mut saved, next)?;
    if let Some(tunnel) = tunnels.get_mut(&host.id) {
        if !host.auto_reconnect && tunnel.status == Status::Reconnecting {
            tunnel.status = Status::Stopped;
            tunnel.error = Some("自动重连已关闭".into());
        }
        if remote_config_changed(&tunnel.host, &host) {
            tunnel.error = None;
        }
        tunnel.host = host;
    }
    Ok(())
}

#[tauri::command]
fn delete_host(id: String, state: State<'_, AppState>) -> Result<(), String> {
    delete_host_config(&id, &state)
}

fn delete_host_config(id: &str, state: &AppState) -> Result<(), String> {
    let mut saved = state.lock_config()?;
    check_shell_idle(state, id)?;
    let mut next = saved.clone();
    let index = next
        .hosts
        .iter()
        .position(|host| host.id == id)
        .ok_or("主机不存在")?;
    if !next.hosts[index].applied_changes.is_empty() {
        return Err("该主机仍有已应用的远程配置，请先恢复 Shell 或镜像源配置".into());
    }
    next.hosts.remove(index);
    let mut tunnels = state.tunnels.lock().map_err(|_| "隧道锁已损坏")?;
    state.commit_config(&mut saved, next)?;
    // Dropping the tunnel stops SSH and its relay only after a successful write.
    tunnels.remove(id);
    Ok(())
}

#[tauri::command]
fn start_tunnel(id: String, state: State<'_, AppState>) -> Result<(), String> {
    let config = state.lock_config()?;
    let host = config
        .hosts
        .iter()
        .find(|host| host.id == id)
        .ok_or("主机不存在")?;
    let mut tunnels = state.tunnels.lock().map_err(|_| "隧道锁已损坏")?;
    connect_host(&mut tunnels, host)
}

fn connect_host(tunnels: &mut HashMap<String, Tunnel>, host: &HostConfig) -> Result<(), String> {
    let tunnel = tunnels
        .entry(host.id.clone())
        .or_insert_with(|| Tunnel::new(host.clone()));
    tunnel.host.clone_from(host);
    let result = validate_host(host).and_then(|_| tunnel.start());
    if let Err(error) = &result {
        tunnel.status = Status::Stopped;
        tunnel.error = Some(error.clone());
        tunnel.last_error = Some(error.clone());
    }
    result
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

// Reserve a single host without holding a configuration or tunnel lock across SSH.
struct ShellOperation<'a> {
    state: &'a AppState,
    id: &'a str,
}

impl<'a> ShellOperation<'a> {
    fn begin(state: &'a AppState, id: &'a str) -> Result<Self, String> {
        if !state
            .shell_busy
            .lock()
            .map_err(|_| "Shell 操作锁已损坏")?
            .insert(id.to_owned())
        {
            return Err("该主机正在执行远程配置操作，请稍后再试".into());
        }
        Ok(Self { state, id })
    }

    fn record(&self, change: Option<AppliedChange>) -> Result<(), String> {
        self.record_target("shell", change)
    }

    fn record_target(&self, target: &str, change: Option<AppliedChange>) -> Result<(), String> {
        let mut saved = self.state.lock_config()?;
        let mut next = saved.clone();
        let host = next
            .hosts
            .iter_mut()
            .find(|host| host.id == self.id)
            .ok_or("主机不存在")?;
        host.applied_changes.retain(|item| item.target != target);
        host.applied_changes.extend(change);
        self.state.commit_config(&mut saved, next)
    }
}

impl Drop for ShellOperation<'_> {
    fn drop(&mut self) {
        if let Ok(mut busy) = self.state.shell_busy.lock() {
            busy.remove(self.id);
        }
    }
}

#[tauri::command]
async fn apply_shell(id: String, app: tauri::AppHandle) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        apply_shell_with(&app.state::<AppState>(), &id, |host, script| {
            run_ssh(host, &["sh", "-s"], Some(script))
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

fn rejected_shell_write<'a>(error: &'a str, operation: &str) -> Option<&'a str> {
    let prefix = format!("proxygo-blocked:{operation}:");
    error.lines().find_map(|line| line.strip_prefix(&prefix))
}

fn apply_shell_with(
    state: &AppState,
    id: &str,
    execute: impl FnOnce(&HostConfig, &str) -> Result<String, String>,
) -> Result<String, String> {
    let operation = ShellOperation::begin(state, id)?;
    let host = get_host(state, id)?;
    validate_host(&host)?;
    if !state
        .tunnels
        .lock()
        .map_err(|_| "隧道锁已损坏")?
        .get(id)
        .is_some_and(|t| t.status == Status::Connected)
    {
        return Err("请先等待 SSH 隧道连接成功，再应用 Shell 代理".into());
    }
    let previous = host
        .applied_changes
        .iter()
        .find(|item| item.target == "shell");
    if previous.is_some_and(|change| change.pending) {
        return Err("上次应用结果待确认，请先移除并恢复 Shell 配置".into());
    }
    let owner = state.shell_owner(previous)?;
    let operation_id = now_id(&format!("{}-shell", host.id));
    // A lost reply or failed local write must not orphan a remote change.
    if previous.is_none() {
        operation.record(Some(AppliedChange {
            operation_id: operation_id.clone(),
            owner_id: Some(owner),
            target: "shell".into(),
            file: String::new(),
            backup: String::new(),
            before_hash: String::new(),
            after_hash: String::new(),
            pending: true,
        }))?;
    }
    let script = apply_shell_script(&host, &operation_id, previous, owner);
    let output = match execute(&host, &script) {
        Ok(output) => output,
        Err(error) => {
            if let Some(reason) = rejected_shell_write(&error, &operation_id) {
                if previous.is_none() {
                    operation.record(None).map_err(|err| {
                        format!("{reason} 远程文件未修改，但本地待确认记录清理失败：{err}")
                    })?;
                }
                return Err(reason.into());
            }
            return Err(format!("{error}。请检查远程配置，必要时执行「移除并恢复」"));
        }
    };
    let parts: Vec<&str> = output
        .lines()
        .last()
        .unwrap_or_default()
        .split('|')
        .collect();
    if parts.len() != 4
        || !parts[0].ends_with("/.bashrc")
        || parts
            .iter()
            .any(|part| part.is_empty() || part.contains(['\r', '\n']))
    {
        return Err(format!(
            "未收到完整的 Shell 状态，请检查远程操作记录 {operation_id} 并执行「移除并恢复」"
        ));
    }
    let change = AppliedChange {
        operation_id: operation_id.clone(),
        owner_id: Some(owner),
        target: "shell".into(),
        file: parts[0].into(),
        backup: parts[1].into(),
        before_hash: parts[2].into(),
        after_hash: parts[3].into(),
        pending: false,
    };
    operation.record(Some(change)).map_err(|error| {
        format!("Shell 已应用，但本地保存失败：{error}。请保留远程记录 {operation_id}，并执行「移除并恢复」")
    })?;
    Ok(operation_id)
}

#[tauri::command]
async fn remove_shell(id: String, app: tauri::AppHandle) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        remove_shell_with(&app.state::<AppState>(), &id, |host, script| {
            run_ssh(host, &["sh", "-s"], Some(script))
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

fn remove_shell_with(
    state: &AppState,
    id: &str,
    execute: impl FnOnce(&HostConfig, &str) -> Result<String, String>,
) -> Result<String, String> {
    let operation = ShellOperation::begin(state, id)?;
    let host = get_host(state, id)?;
    validate_host(&host)?;
    let change = host
        .applied_changes
        .iter()
        .find(|item| item.target == "shell")
        .ok_or("该主机没有 ProxyGo Shell 配置")?;
    let owner = state.shell_owner(Some(change))?;
    let result = execute(&host, &remove_shell_script(change, &host, owner)).map_err(|err| {
        rejected_shell_write(&err, &change.operation_id)
            .unwrap_or(&err)
            .to_owned()
    })?;
    if result.lines().last() != Some("removed") {
        return Err("未确认远程 Shell 配置已移除，已保留恢复记录".into());
    }
    operation.record(None).map_err(|error| {
        format!("远程 Shell 已移除，但本地保存失败：{error}。请重试移除以更新记录")
    })?;
    Ok("已移除 Shell 配置，已保留外部修改".into())
}

fn main() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, _| {
            if !args.iter().any(|arg| arg == "--autostart") {
                desktop::show_main(app);
            }
        }))
        .plugin(
            tauri_plugin_autostart::Builder::new()
                .arg("--autostart")
                .build(),
        )
        .manage(AppState::new(config_path()))
        .setup(desktop::setup)
        .on_window_event(desktop::on_window_event)
        .invoke_handler(tauri::generate_handler![
            desktop::startup_settings,
            desktop::set_autostart,
            ports::check_remote_port,
            mirrors::mirror_operation,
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
    app.run(|app, event| match event {
        #[cfg(target_os = "macos")]
        tauri::RunEvent::Reopen { .. } => desktop::show_main(app),
        tauri::RunEvent::Exit => app.state::<AppState>().stop_all_tunnels(),
        _ => {}
    });
}

#[cfg(test)]
mod tests {
    const OWNER: Uuid = Uuid::from_u128(1);
    use super::*;
    use std::process::Stdio;

    pub(super) fn host() -> HostConfig {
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
            auto_connect: false,
            auto_reconnect: true,
            applied_changes: Vec::new(),
            proxy_tests: default_proxy_tests(),
        }
    }

    #[test]
    fn startup_only_restores_opted_in_profiles_and_isolates_failures() {
        let root = std::env::temp_dir().join(now_id("proxygo-startup"));
        fs::create_dir_all(&root).unwrap();
        let mut old = serde_json::to_value(host()).unwrap();
        old.as_object_mut().unwrap().remove("auto_connect");
        let mut opted_in = host();
        opted_in.auto_connect = true;
        opted_in.id = "auto".into();
        // Invalid profiles must never run SSH, and should still show up as failed.
        opted_in.port = 0;
        let mut other = opted_in.clone();
        other.id = "second".into();
        fs::write(
            root.join("config.json"),
            serde_json::to_vec(&serde_json::json!({
                "version":1, "hosts":[old, opted_in, other]
            }))
            .unwrap(),
        )
        .unwrap();
        let state = AppState::new(root.join("config.json"));
        state.restore_tunnels().unwrap();
        assert_eq!(state.monitor_tunnels(), (0, 0));
        {
            let tunnels = state.tunnels.lock().unwrap();
            assert_eq!(tunnels.len(), 2);
            assert!(!tunnels.contains_key(&host().id));
            for id in ["auto", "second"] {
                assert_eq!(tunnels[id].status, Status::Stopped);
                assert!(tunnels[id].error.as_ref().unwrap().contains("端口"));
            }
        }
        state.stop_all_tunnels();
        assert!(state.tunnels.lock().unwrap().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn forwarding_conflict_clears_when_saved_port_changes() {
        let root = std::env::temp_dir().join(now_id("proxygo-port-retry"));
        let state = AppState::new(root.join("config.json"));
        let mut profile = host();
        save_host_config(profile.clone(), &state).unwrap();
        let mut tunnel = Tunnel::new(profile.clone());
        tunnel.error = Some("Error: remote port forwarding failed for listen port 18080".into());
        assert!(tunnel.forward_failed());
        state
            .tunnels
            .lock()
            .unwrap()
            .insert(profile.id.clone(), tunnel);
        profile.remote_port = 18081;
        save_host_config(profile.clone(), &state).unwrap();
        assert!(!state.tunnels.lock().unwrap()[&profile.id].forward_failed());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn shell_block_uses_remote_port_and_is_marked() {
        let value = proxy_block(&host(), OWNER);
        assert!(value.contains("proxygo:dev-1"));
        assert!(value.contains("socks5h://127.0.0.1:18080"));
        assert!(apply_shell_script(&host(), "dev-1-shell-1", None, OWNER)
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
    fn ssh_drains_large_output_while_writing_input() {
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "head -c 1048576 /dev/zero >&2; head -c 1048576 /dev/zero; cat >/dev/null",
        ]);
        let result = run_piped_command(
            &mut command,
            Some(&"x".repeat(1048576)),
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(result.len(), 64 * 1024);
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
    fn invalid_or_unreadable_config_stays_protected() {
        let root = std::env::temp_dir().join(now_id("proxygo-invalid"));
        fs::create_dir(&root).unwrap();
        let path = root.join("config.json");
        fs::write(&path, b"{bad json").unwrap();
        let state = AppState::new(path.clone());
        assert!(save_host_config(host(), &state)
            .unwrap_err()
            .contains("config.json"));
        assert_eq!(fs::read(&path).unwrap(), b"{bad json");
        assert!(AppState::new(root.clone()).lock_config().is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_writes_preserve_hosts_and_running_tunnel_state() {
        let root = std::env::temp_dir().join(now_id("proxygo-commit"));
        let state = AppState::new(root.join("config.json"));
        let original = host();
        save_host_config(original.clone(), &state).unwrap();
        let mut tunnel = Tunnel::new(original.clone());
        tunnel.status = Status::Reconnecting;
        state
            .tunnels
            .lock()
            .unwrap()
            .insert(original.id.clone(), tunnel);
        let original_bytes = fs::read(&state.config_path).unwrap();
        let blocked = state
            .config_path
            .with_extension(format!("json.{}.tmp", std::process::id()));
        fs::create_dir(&blocked).unwrap();
        let mut updated = original.clone();
        updated.name = "尚未保存".into();
        updated.auto_reconnect = false;
        assert!(save_host_config(updated, &state).is_err());
        assert!(delete_host_config(&original.id, &state).is_err());
        assert_eq!(get_host(&state, &original.id).unwrap().name, original.name);
        assert_eq!(fs::read(&state.config_path).unwrap(), original_bytes);
        {
            let tunnels = state.tunnels.lock().unwrap();
            let tunnel = &tunnels[&original.id];
            assert!(tunnel.host.auto_reconnect);
            assert_eq!(tunnel.status, Status::Reconnecting);
        }
        fs::remove_dir(blocked).unwrap();
        delete_host_config(&original.id, &state).unwrap();
        assert!(state.tunnels.lock().unwrap().is_empty());
        assert!(AppState::new(state.config_path.clone())
            .lock_config()
            .unwrap()
            .hosts
            .is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn edits_and_import_cannot_retarget_shell_recovery() {
        let root = std::env::temp_dir().join(now_id("proxygo-recovery"));
        let state = AppState::new(root.join("config.json"));
        let mut original = host();
        original.ssh_alias = Some("work".into());
        save_host_config(original.clone(), &state).unwrap();
        let recovered = apply_in(&root, "original", None);
        let operation = ShellOperation::begin(&state, &original.id).unwrap();
        assert!(ShellOperation::begin(&state, &original.id).is_err());
        assert!(save_host_config(original.clone(), &state).is_err());
        assert!(delete_host_config(&original.id, &state).is_err());
        operation.record(Some(recovered)).unwrap();
        drop(operation);
        let mut updated = original.clone();
        updated.host = "other.example.com".into();
        assert!(save_host_config(updated.clone(), &state)
            .unwrap_err()
            .contains("恢复"));
        let item = SshImportItem {
            candidate: SshHostCandidate {
                alias: "work".into(),
                hostname: updated.host,
                port: 22,
                username: original.username.clone(),
                identity_file: None,
                proxy_jump: None,
                ssh_config: "new-config".into(),
                warning: None,
                existing_id: Some(original.id.clone()),
                importable: true,
            },
            remote_port: original.remote_port,
            proxy: original.local_proxy.clone(),
            overwrite: true,
        };
        assert!(import_batch(vec![item], &state)
            .unwrap_err()
            .contains("恢复"));
        assert!(delete_host_config(&original.id, &state).is_err());
        original.name = "重命名".into();
        original.local_proxy.port = 7897; // Does not change the URL in .bashrc.
        original.ssh_alias = None;
        save_host_config(original.clone(), &state).unwrap();
        let saved = get_host(&AppState::new(state.config_path.clone()), &original.id).unwrap();
        assert_eq!(saved.name, original.name);
        assert_eq!(saved.local_proxy.port, 7897);
        assert_eq!(saved.host, original.host);
        assert_eq!(saved.ssh_alias.as_deref(), Some("work"));
        assert_eq!(saved.applied_changes[0].operation_id, "original");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn confirmed_shell_record_survives_failed_removal_save_and_is_retryable() {
        let root = std::env::temp_dir().join(now_id("proxygo-confirmed"));
        let state = AppState::new(root.join("config.json"));
        let original = host();
        let id = &original.id;
        save_host_config(original.clone(), &state).unwrap();
        let mut tunnel = Tunnel::new(original.clone());
        tunnel.status = Status::Connected;
        state.tunnels.lock().unwrap().insert(id.clone(), tunnel);
        fs::write(root.join(".bashrc"), "export KEEP=1\n").unwrap();
        let op = apply_shell_with(&state, id, |_, script| {
            Ok(format!("welcome\n{}", run_script(script, &root)))
        })
        .unwrap();
        let state = AppState::new(state.config_path.clone());
        let saved = get_host(&state, id).unwrap();
        let change = &saved.applied_changes[0];
        assert_eq!(change.operation_id, op);
        assert!(!change.pending);
        let operation = ShellOperation::begin(&state, id).unwrap();
        let script = remove_shell_script(change, &saved, change.owner_id.unwrap());
        assert_eq!(run_script(&script, &root), "removed\n");
        let blocked = state
            .config_path
            .with_extension(format!("json.{}.tmp", std::process::id()));
        fs::create_dir(&blocked).unwrap();
        assert!(operation.record(None).is_err());
        assert_eq!(
            get_host(&state, id).unwrap().applied_changes[0].operation_id,
            op
        );
        fs::remove_dir(blocked).unwrap();
        assert_eq!(run_script(&script, &root), "removed\n");
        operation.record(None).unwrap();
        assert!(get_host(&state, id).unwrap().applied_changes.is_empty());
        assert_eq!(
            fs::read_to_string(root.join(".bashrc")).unwrap(),
            "export KEEP=1\n"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn shell_needs_a_confirmed_tunnel_and_recovers_from_lost_replies_or_writes() {
        for lose_reply in [true, false] {
            let root = std::env::temp_dir().join(now_id("proxygo-pending"));
            let state = AppState::new(root.join("config.json"));
            let original = host();
            let id = &original.id;
            save_host_config(original.clone(), &state).unwrap();
            let mut tunnel = Tunnel::new(original.clone());
            tunnel.status = Status::Connecting;
            state.tunnels.lock().unwrap().insert(id.clone(), tunnel);
            assert!(apply_shell_with(&state, id, |_, _| panic!("SSH must not run")).is_err());
            assert!(get_host(&state, id).unwrap().applied_changes.is_empty());
            state.tunnels.lock().unwrap().get_mut(id).unwrap().status = Status::Connected;
            fs::write(root.join(".bashrc"), "export KEEP=1\n").unwrap();
            let result = apply_shell_with(&state, id, |_, script| {
                let output = run_script(script, &root);
                if lose_reply {
                    return Err("连接已断开".into());
                }
                fs::create_dir(
                    state
                        .config_path
                        .with_extension(format!("json.{}.tmp", std::process::id())),
                )
                .unwrap();
                Ok(output)
            });
            assert!(result.is_err());
            let restarted = AppState::new(state.config_path.clone());
            let saved = get_host(&restarted, id).unwrap();
            let change = &saved.applied_changes[0];
            assert!(change.pending);
            assert!(delete_host_config(id, &restarted).is_err());
            run_script(
                &remove_shell_script(change, &saved, change.owner_id.unwrap()),
                &root,
            );
            assert_eq!(
                fs::read_to_string(root.join(".bashrc")).unwrap(),
                "export KEEP=1\n"
            );
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn batch_import_is_atomic_and_preserves_alias_and_preferences() {
        let root = std::env::temp_dir().join(now_id("proxygo-batch"));
        fs::create_dir(&root).unwrap();
        let path = root.join("config");
        fs::write(&path, "Host work\n HostName server.example.com\n User dev\n ProxyCommand false\nHost second\n HostName other.example.com\n").unwrap();
        let state = AppState::new(root.join("config.json"));
        let item = |alias, remote_port| SshImportItem {
            candidate: ssh_config_values(&path, alias, vec![]).unwrap(),
            proxy: host().local_proxy,
            remote_port,
            overwrite: false,
        };
        let mut first = item("work", 18080);
        let second = item("second", 18080);
        assert!(import_batch(vec![first.clone(), second.clone()], &state).is_err());
        assert!(state.lock_config().unwrap().hosts.is_empty());
        assert!(!state.config_path.exists());
        fs::create_dir(&state.config_path).unwrap();
        assert!(import_batch(vec![first.clone()], &state).is_err());
        assert!(state.lock_config().unwrap().hosts.is_empty());
        fs::remove_dir(&state.config_path).unwrap();
        import_batch(vec![first.clone()], &state).unwrap();
        assert_eq!(
            import_batch(vec![first.clone()], &state).unwrap().skipped,
            1
        );
        {
            let mut cfg = state.lock_config().unwrap();
            let current = &mut cfg.hosts[0];
            current.name = "renamed".into();
            current.auto_connect = true;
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
        assert!(cfg.hosts[0].auto_connect);
        assert!(!cfg.hosts[1].auto_connect);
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

    fn script_output(script: &str, home: &Path) -> std::process::Output {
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
        child.wait_with_output().expect("等待测试 shell 失败")
    }

    fn run_script(script: &str, home: &Path) -> String {
        let output = script_output(script, home);
        assert!(
            output.status.success(),
            "shell failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("测试 shell 输出不是 UTF-8")
    }

    fn apply_in(home: &Path, id: &str, previous: Option<&AppliedChange>) -> AppliedChange {
        let output = run_script(&apply_shell_script(&host(), id, previous, OWNER), home);
        let fields: Vec<_> = output.trim().split('|').collect();
        assert_eq!(fields.len(), 4);
        AppliedChange {
            operation_id: id.into(),
            owner_id: Some(OWNER),
            target: "shell".into(),
            file: fields[0].into(),
            backup: fields[1].into(),
            before_hash: fields[2].into(),
            after_hash: fields[3].into(),
            pending: false,
        }
    }

    fn run_remote(script: &str, home: &Path) -> Result<String, String> {
        run_piped_command(
            Command::new("sh").arg("-s").env("HOME", home),
            Some(script),
            Duration::from_secs(5),
        )
    }

    fn connected_state(directory: &Path, host: &HostConfig) -> AppState {
        let state = AppState::new(directory.join("config.json"));
        save_host_config(host.clone(), &state).unwrap();
        let mut tunnel = Tunnel::new(host.clone());
        tunnel.status = Status::Connected;
        state
            .tunnels
            .lock()
            .unwrap()
            .insert(host.id.clone(), tunnel);
        state
    }

    #[test]
    fn bash_commands_are_opt_in_idempotent_and_restore_the_terminal() {
        let home = std::env::temp_dir().join(now_id("proxygo-bash"));
        fs::create_dir(&home).unwrap();
        apply_in(&home, "install", None);
        let output = Command::new("bash")
            .env_clear()
            .env("HOME", &home)
            .env("PATH", "/bin:/usr/bin")
            .args(["--noprofile", "--norc", "-euc", r#"
                export HTTP_PROXY='keep $value ; "quotes"' https_proxy=''
                http_proxy=local
                source "$HOME/.bashrc"
                for cmd in proxygo unproxygo pg upg; do [[ $(type -t "$cmd") == function ]] || exit 10; done
                original() {
                  [[ $HTTP_PROXY == 'keep $value ; "quotes"' && $http_proxy == local ]] || exit 11
                  [[ $https_proxy == '' && -z ${ALL_PROXY+x} && -z ${all_proxy+x} && -z ${HTTPS_PROXY+x} ]] || exit 12
                  if env | grep -q '^http_proxy='; then exit 13; fi
                  env | grep -q '^https_proxy=$' || exit 14
                }
                original
                upg
                original
                pg
                source "$HOME/.bashrc"
                proxygo
                for name in HTTP_PROXY HTTPS_PROXY ALL_PROXY http_proxy https_proxy all_proxy; do
                  [[ $(printenv "$name") == socks5h://127.0.0.1:18080 ]] || exit 15
                done
                upg
                original
                proxygo
                [[ $HTTP_PROXY == socks5h://127.0.0.1:18080 ]] || exit 15
                unproxygo
                unproxygo
                original
                (pg; [[ $HTTP_PROXY == socks5h://127.0.0.1:18080 ]] || exit 15)
                original
                shopt -s expand_aliases
                alias pg='echo prior'
                source "$HOME/.bashrc"
                [[ $(pg) == prior ]] || exit 16
            "#])
            .output().unwrap();
        assert!(
            output.status.success(),
            "{} {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn shell_refuses_other_devices_and_stale_removals_even_with_identical_aliases() {
        let home = std::env::temp_dir().join(now_id("proxygo-owners"));
        let original = host();
        let a = connected_state(&home.join("a"), &original);
        let b = connected_state(&home.join("b"), &original);
        let id = &original.id;
        let run = |_: &HostConfig, script: &str| run_remote(script, &home);
        let operation = apply_shell_with(&a, id, run).unwrap();
        let change = get_host(&a, id).unwrap().applied_changes.pop().unwrap();
        let owner = change.owner_id.unwrap();
        assert_eq!(
            AppState::new(a.config_path.clone())
                .shell_owner(None)
                .unwrap(),
            owner
        );
        assert_ne!(b.shell_owner(None).unwrap(), owner);
        let file = home.join(".bashrc");
        let installed = fs::read_to_string(&file).unwrap();
        assert!(installed.contains(&format!("# proxygo-owner: {owner}")));
        for other in [
            original.clone(),
            HostConfig {
                id: "different".into(),
                ..original.clone()
            },
        ] {
            let state = connected_state(&home.join("b"), &other);
            let error = apply_shell_with(&state, &other.id, run).unwrap_err();
            assert!(error.contains("其他设备"), "{error}");
            assert!(get_host(&state, &other.id)
                .unwrap()
                .applied_changes
                .is_empty());
            assert_eq!(fs::read_to_string(&file).unwrap(), installed);
        }
        assert_eq!(
            fs::read_dir(home.join(".proxygo/backups")).unwrap().count(),
            1
        );
        assert_eq!(
            fs::read_dir(home.join(".proxygo/operations"))
                .unwrap()
                .count(),
            1
        );

        // Copying config.json is not enough to claim the original device's identity.
        fs::copy(&a.config_path, &b.config_path).unwrap();
        let copied = AppState::new(b.config_path);
        assert!(
            remove_shell_with(&copied, id, |_, _| panic!("must not run SSH"))
                .unwrap_err()
                .contains("其他设备")
        );

        let replaced = installed.replace(&owner.to_string(), &Uuid::new_v4().to_string());
        fs::write(&file, &replaced).unwrap();
        assert!(remove_shell_with(&a, id, run)
            .unwrap_err()
            .contains("其他设备"));
        assert_eq!(
            get_host(&a, id).unwrap().applied_changes[0].operation_id,
            operation
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), replaced);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn shell_lock_and_existing_commands_prevent_writes_without_leaving_pending_state() {
        let home = std::env::temp_dir().join(now_id("proxygo-refused"));
        let state = connected_state(&home, &host());
        let id = host().id;
        let file = home.join(".bashrc");
        let lock = home.join(".proxygo/shell.lock");
        fs::create_dir_all(&lock).unwrap();
        let apply = || apply_shell_with(&state, &id, |_, script| run_remote(script, &home));
        assert!(apply().unwrap_err().contains("锁"));
        assert!(lock.is_dir());
        assert!(!file.exists());
        fs::remove_dir(&lock).unwrap();
        for existing in [
            "alias pg='something'",
            "  upg () { :; }",
            "function proxygo { :; }",
        ] {
            fs::write(&file, existing).unwrap();
            assert!(apply().unwrap_err().contains("同名"));
            assert_eq!(fs::read_to_string(&file).unwrap(), existing);
            assert!(!lock.exists());
            assert!(get_host(&state, &id).unwrap().applied_changes.is_empty());
        }
        assert!(!home.join(".proxygo/backups").exists());
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn shell_only_upgrades_a_recognized_legacy_installation() {
        let home = std::env::temp_dir().join(now_id("proxygo-legacy"));
        let state = connected_state(&home, &host());
        let id = host().id;
        let file = home.join(".bashrc");
        let legacy = format!("{}\n", legacy_proxy_block(&host()));
        fs::write(&file, &legacy).unwrap();
        let run = |_: &HostConfig, script: &str| run_remote(script, &home);
        let apply = || apply_shell_with(&state, &id, run);
        assert!(apply().unwrap_err().contains("归属"));
        assert!(get_host(&state, &id).unwrap().applied_changes.is_empty());
        let backup = home.join(".proxygo/backups/old-bashrc");
        fs::create_dir_all(backup.parent().unwrap()).unwrap();
        fs::write(&backup, "").unwrap();
        let old: AppliedChange = serde_json::from_value(serde_json::json!({
            "operation_id":"old", "target":"shell", "file":file, "backup":backup,
            "before_hash":"missing", "after_hash":"previous"
        }))
        .unwrap();
        ShellOperation::begin(&state, &id)
            .unwrap()
            .record(Some(old))
            .unwrap();
        assert!(apply().unwrap_err().contains("归属"));
        let record = home.join(".proxygo/operations/old.json");
        fs::create_dir_all(record.parent().unwrap()).unwrap();
        let metadata =
            r#"{"version":1,"operation_id":"old","target":"shell","after_hash":"previous"}"#;
        fs::write(&record, metadata.replace("previous", "unrelated")).unwrap();
        assert!(apply().unwrap_err().contains("归属"));
        assert_eq!(fs::read_to_string(&file).unwrap(), legacy);
        fs::write(&record, metadata).unwrap();
        fs::write(&file, legacy.replace("18080", "12345")).unwrap();
        assert!(apply().unwrap_err().contains("归属"));
        assert!(remove_shell_with(&state, &id, run)
            .unwrap_err()
            .contains("归属"));
        assert!(record.exists());
        fs::write(&file, &legacy).unwrap();
        apply().unwrap();
        let upgraded = get_host(&state, &id)
            .unwrap()
            .applied_changes
            .pop()
            .unwrap();
        assert_eq!(upgraded.owner_id, Some(state.shell_owner(None).unwrap()));
        assert_eq!(Path::new(&upgraded.backup), backup);
        let contents = fs::read_to_string(&file).unwrap();
        assert!(contents.contains("proxygo()"));
        assert!(!contents.contains("export HTTP_PROXY="));
        remove_shell_with(&state, &id, run).unwrap();
        assert!(!file.exists());
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn shell_rejects_incomplete_reversed_duplicate_and_nested_markers() {
        let home = std::env::temp_dir().join(now_id("proxygo-bad-markers"));
        fs::create_dir(&home).unwrap();
        let file = home.join(".bashrc");
        let change = apply_in(&home, "first", None);
        let begin = "# >>> proxygo:dev-1 >>>";
        let end = "# <<< proxygo:dev-1 <<<";
        for block in [
            begin.into(),
            end.into(),
            format!("{end}\n{begin}"),
            format!("{begin}\n{end}\n{begin}\n{end}"),
            format!("{begin}\n# >>> proxygo:other >>>\n# <<< proxygo:other <<<\n{end}"),
            format!("{begin}\n{end} extra"),
        ] {
            let contents = format!("export BEFORE=1\n{block}\nexport KEEP=1");
            fs::write(&file, &contents).unwrap();
            for script in [
                apply_shell_script(&host(), "second", Some(&change), OWNER),
                remove_shell_script(&change, &host(), OWNER),
            ] {
                let output = script_output(&script, &home);
                assert!(!output.status.success());
                assert!(String::from_utf8_lossy(&output.stderr).contains("标记"));
                assert_eq!(fs::read_to_string(&file).unwrap(), contents);
                assert!(home.join(".proxygo/operations/first.json").exists());
            }
        }
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn shell_restores_original_bytes_or_removes_new_file() {
        let home = std::env::temp_dir().join(now_id("proxygo-original"));
        fs::create_dir(&home).unwrap();
        let file = home.join(".bashrc");
        let change = apply_in(&home, "missing", None);
        run_script(&remove_shell_script(&change, &host(), OWNER), &home);
        assert!(!file.exists());
        let original = "# 我的配置\nexport OTHER=1\nexport LANG=C";
        fs::write(&file, original).unwrap();
        let change = apply_in(&home, "existing", None);
        run_script(&remove_shell_script(&change, &host(), OWNER), &home);
        assert_eq!(fs::read_to_string(file).unwrap(), original);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn shell_removal_preserves_another_hosts_block_added_later() {
        let home = std::env::temp_dir().join(now_id("proxygo-neighbor"));
        fs::create_dir(&home).unwrap();
        let change = apply_in(&home, "ours", None);
        let file = home.join(".bashrc");
        let other =
            "# >>> proxygo:other >>>\nexport OTHER=1\n# <<< proxygo:other <<<\nexport LANG=C";
        let contents = fs::read_to_string(&file).unwrap() + other;
        fs::write(&file, &contents).unwrap();
        let apply = apply_shell_script(&host(), "again", Some(&change), OWNER);
        assert!(run_remote(&apply, &home).unwrap_err().contains("其他主机"));
        assert_eq!(fs::read_to_string(&file).unwrap(), contents);
        run_script(&remove_shell_script(&change, &host(), OWNER), &home);
        assert_eq!(fs::read_to_string(file).unwrap(), other);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn shell_reapply_keeps_original_backup_and_external_edits() {
        let home = std::env::temp_dir().join(now_id("proxygo-reapply"));
        fs::create_dir(&home).unwrap();
        let file = home.join(".bashrc");
        let original = "export LANG=C\n";
        for (i, before_reapply) in [true, false].into_iter().enumerate() {
            fs::write(&file, original).unwrap();
            let first = apply_in(&home, &format!("first-{i}"), None);
            let append = || {
                fs::OpenOptions::new()
                    .append(true)
                    .open(&file)
                    .unwrap()
                    .write_all(b"export USER_EDIT=1\n")
                    .unwrap()
            };
            if before_reapply {
                append();
            }
            let second = apply_in(&home, &format!("second-{i}"), Some(&first));
            assert_eq!(second.backup, first.backup);
            assert_eq!(second.before_hash, first.before_hash);
            if !before_reapply {
                append();
            }
            run_script(&remove_shell_script(&second, &host(), OWNER), &home);
            assert_eq!(
                fs::read_to_string(&file).unwrap(),
                format!("{original}export USER_EDIT=1\n")
            );
        }
        fs::remove_dir_all(home).unwrap();
    }
}
