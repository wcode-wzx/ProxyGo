use crate::{
    get_host, proxy_url, run_ssh_with_timeout, AppState, AppliedChange, ShellOperation, Status,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;
use tauri::Manager;
use uuid::Uuid;

const AGENT: &str = include_str!("mirror_agent.py");
const RUN: &str = "python3 -I -S -";
const ADMIN: &str = "if [ \"$(id -u)\" = 0 ]; then exec python3 -I -S -; else exec sudo -n -- /usr/bin/python3 -I -S -; fi";

fn health_site(url: &str) -> bool {
    url.starts_with("https://")
        && url.len() <= 512
        && !url.contains("..")
        && url
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b":/.-_~+".contains(&b))
}

/// Share the health probe without sending a direct request or reading package settings.
/// Retain the curl-only path for older servers and custom HTTP or private URLs.
pub(crate) fn proxy_script(proxy: &str, url: &str) -> String {
    let fallback = format!(
        "set -- {} {}\n{}",
        crate::shell_quote(proxy),
        crate::shell_quote(url),
        include_str!("proxy_check.sh")
    );
    if !health_site(url) {
        return fallback;
    }
    let argument = json!(json!({"action":"quick", "proxy":proxy, "url":url}).to_string());
    format!(
        "if python3 -I -S -c 'import sys; sys.exit(sys.version_info < (3, 8))' 2>/dev/null; then\n\
         exec {RUN} <<'PROXYGO_QUICK'\n{AGENT}\nmain(json.loads({argument}))\nPROXYGO_QUICK\nfi\n{fallback}"
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Action {
    Scan,
    Health,
    Preflight,
    Test,
    Preview,
    Apply,
    Manual,
}

#[derive(Debug, Deserialize, Serialize)]
struct Policy {
    provider: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    repo: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct Request {
    action: Action,
    #[serde(default)]
    tool: String,
    #[serde(default)]
    mode: String,
    #[serde(default)]
    venv: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    urls: Vec<String>,
    #[serde(default)]
    token: String,
    #[serde(default)]
    tunnel: bool,
    #[serde(default)]
    focus: String,
    #[serde(default)]
    policies: std::collections::BTreeMap<String, Policy>,
    #[serde(skip_deserializing)]
    targets: Vec<crate::ProxyTestTarget>,
}

impl Request {
    fn validate(&self) -> Result<(), String> {
        if matches!(
            self.action,
            Action::Preview | Action::Apply | Action::Manual
        ) && (!matches!(self.mode.as_str(), "set" | "clean" | "restore" | "reset")
            || (self.mode == "reset" && !self.url.is_empty()))
        {
            return Err("镜像源操作或目标地址无效，请重新预览".into());
        }
        if !self.focus.is_empty()
            && (self.action != Action::Health
                || !(matches!(self.focus.as_str(), "apt" | "pip")
                    || (self.focus.len() == 64
                        && self.focus.bytes().all(|b| b.is_ascii_hexdigit()))))
        {
            return Err("无效的复测目标，请重新体检".into());
        }
        if !matches!(
            self.action,
            Action::Scan | Action::Health | Action::Preflight
        ) && !matches!(self.tool.as_str(), "apt" | "pip")
        {
            return Err("请选择 APT 或 pip".into());
        }
        if self.action == Action::Preflight
            && (self.policies.is_empty()
                || self.policies.iter().any(|(name, policy)| {
                    !matches!(name.as_str(), "apt" | "pip")
                        || !matches!(
                            policy.provider.as_str(),
                            "tuna" | "ustc" | "aliyun" | "official" | "skip" | "auto" | "custom"
                        )
                        || policy.url.len() > 512
                        || policy.repo.len() > 32
                }))
        {
            return Err("模板包含不支持的工具或镜像策略".into());
        }
        if self.venv.len() > 512
            || (!self.venv.is_empty() && !self.venv.starts_with('/'))
            || self.venv.chars().any(char::is_control)
            || self.urls.len() > 12
            || self.urls.iter().any(|u| u.len() > 512)
            || self.url.len() > 512
        {
            return Err("请检查镜像地址和虚拟环境绝对路径".into());
        }
        if matches!(self.action, Action::Apply | Action::Manual)
            && (self.token.len() != 64 || !self.token.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err("请先重新预览变更".into());
        }
        if self.action == Action::Manual && self.tool != "apt" {
            return Err("仅 APT 支持管理员终端操作".into());
        }
        Ok(())
    }

    fn target(&self, tool: &str) -> String {
        if tool == "pip" && !self.venv.is_empty() {
            format!("mirror:pip:{}", self.venv)
        } else {
            format!("mirror:{tool}")
        }
    }

    fn script(&self, device: Uuid, id: &str, proxy: &str) -> String {
        let mut data = json!(self);
        data["device"] = json!(device);
        data["host"] = json!(id);
        data["proxy"] = json!(proxy);
        if self.action == Action::Manual {
            data["action"] = json!("apply");
        }
        // The whole JSON request is one quoted Python string, never a shell argument.
        let argument = json!(data.to_string());
        format!("{AGENT}\nmain(json.loads({argument}))\n")
    }
}

fn operation(
    state: &AppState,
    id: &str,
    mut request: Request,
    run: impl FnOnce(&crate::HostConfig, &str, &str) -> Result<String, String>,
) -> Result<Value, String> {
    request.validate()?;
    let guard = ShellOperation::begin(state, id)?;
    let host = get_host(state, id)?;
    let target = request.target(&request.tool);
    let previous = host.applied_changes.iter().find(|c| c.target == target);
    let device = state.shell_owner(previous)?;
    if request.action == Action::Health {
        request.targets = host
            .proxy_tests
            .iter()
            .filter(|target| health_site(&target.url))
            .take(8)
            .cloned()
            .collect();
    }
    let mut proxy = String::new();
    if request.action == Action::Health || (request.action == Action::Test && request.tunnel) {
        let connected = state
            .tunnels
            .lock()
            .map_err(|_| "隧道锁已损坏")?
            .get(id)
            .is_some_and(|t| t.status == Status::Connected);
        if connected {
            proxy = proxy_url(&host);
        } else if request.action == Action::Test {
            return Err("请先开启 SSH 隧道，或选择服务器直连".into());
        }
    }
    let script = request.script(device, id, &proxy);
    if request.action == Action::Manual {
        return Ok(
            json!({"command": format!("sudo -- /usr/bin/python3 -I -S - <<'PROXYGO_MIRROR_SCRIPT'\n{script}PROXYGO_MIRROR_SCRIPT\n")}),
        );
    }
    let receipt = |target: &str, pending| AppliedChange {
        target: target.into(),
        owner_id: Some(device),
        operation_id: Uuid::new_v4().to_string(),
        file: String::new(),
        backup: String::new(),
        before_hash: String::new(),
        after_hash: String::new(),
        pending,
    };
    let applying = request.action == Action::Apply;
    if applying {
        guard.record_target(&target, Some(receipt(&target, true)))?;
    }
    let admin = applying && request.tool == "apt";
    let output = run(&host, if admin { ADMIN } else { RUN }, &script).map_err(|error| {
        if admin && error.contains("sudo:") {
            "APT 需要管理员权限，请复制预览中的管理员命令到远程终端执行，再重新扫描".into()
        } else if error.contains("python3:") {
            "远程镜像源管理需要 Python 3.8 或更高版本".into()
        } else {
            error
        }
    })?;
    let result: Value = serde_json::from_str(output.trim())
        .map_err(|_| "远端未返回完整的镜像源结果，请重新扫描")?;
    if let Some(error) = result["error"].as_str() {
        return Err(error.to_owned());
    }
    // Remote journals are authoritative after disconnects or a manual APT operation.
    for tool in ["apt", "pip"] {
        let report = match request.action {
            Action::Scan | Action::Health => &result[tool],
            Action::Apply if tool == request.tool => &result,
            _ => continue,
        };
        let Some(managed) = report["managed"].as_bool() else {
            continue;
        };
        let key = request.target(tool);
        let old = host.applied_changes.iter().find(|c| c.target == key);
        let pending = report["pending"].as_bool().unwrap_or(false);
        if old.is_some_and(|c| c.owner_id != Some(device))
            || (!applying && old.map(|c| c.pending) == managed.then_some(pending))
        {
            continue;
        }
        guard.record_target(&key, managed.then(|| receipt(&key, pending)))?;
    }
    Ok(result)
}

#[tauri::command]
pub(crate) async fn mirror_operation(
    id: String,
    request: Request,
    app: tauri::AppHandle,
) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        operation(
            &app.state::<AppState>(),
            &id,
            request,
            |host, command, script| {
                run_ssh_with_timeout(host, &[command], Some(script), Duration::from_secs(180))
            },
        )
    })
    .await
    .map_err(|error| error.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{delete_host_config, now_id, save_host_config, tests::host};

    fn request(action: &str, tool: &str) -> Request {
        serde_json::from_value(json!({
            "action": action, "tool": tool, "mode": "set", "url": "https://example.org/simple",
            "token": "a".repeat(64)
        }))
        .unwrap()
    }

    #[test]
    fn quick_tests_share_the_health_agent_only_for_public_https_targets() {
        let proxy = "http://127.0.0.1:18080";
        let script = proxy_script(proxy, "https://www.google.com/generate_204");
        assert!(script.contains(AGENT));
        assert!(script.contains(r#"\"action\":\"quick\""#));
        for url in [
            "http://example.org/",
            "https://example.org/?token=private",
            "https://user:secret@example.org",
        ] {
            let script = proxy_script(proxy, url);
            assert!(!script.contains(AGENT));
            assert!(script.ends_with(include_str!("proxy_check.sh")));
        }
    }

    #[cfg(unix)]
    #[test]
    fn embedded_quick_check_runs_with_and_without_python() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(now_id("proxy-check"));
        std::fs::create_dir_all(&root).unwrap();
        let curl = root.join("curl");
        std::fs::write(
            &curl,
            r#"#!/bin/sh
case "$*" in
    *'--proxy http://127.0.0.1:18080 --noproxy  '*) ;;
    *) exit 60 ;;
esac
case "$*" in
    *time_total*) printf '\n204 0.25 0.3 200 0.01 0.02' ;;
    *) printf '204 0.25 200 0.01 0.02' ;;
esac
"#,
        )
        .unwrap();
        std::fs::set_permissions(&curl, std::fs::Permissions::from_mode(0o700)).unwrap();
        let script = proxy_script("http://127.0.0.1:18080", "https://example.org/");
        for python in [false, true] {
            let mut paths = vec![root.clone()];
            if python {
                paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
            }
            let mut command = std::process::Command::new("/bin/sh");
            command
                .arg("-s")
                .env("PATH", std::env::join_paths(paths).unwrap());
            let result =
                crate::run_piped_command(&mut command, Some(&script), Duration::from_secs(10))
                    .unwrap();
            let value: Value = serde_json::from_str(&result).unwrap();
            assert_eq!(
                value,
                if python {
                    json!({"ms":250})
                } else {
                    json!(0.25)
                }
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mirror_recovery_is_scoped_and_survives_disconnection() {
        let root = std::env::temp_dir().join(now_id("mirror-record"));
        let state = AppState::new(root.join("config.json"));
        let h = host();
        save_host_config(h.clone(), &state).unwrap();
        let id = &h.id;
        let result = operation(&state, id, request("apply", "apt"), |_, cmd, script| {
            assert_eq!(cmd, ADMIN);
            assert!(script.starts_with(AGENT));
            assert!(delete_host_config(id, &state).is_err());
            Err("连接中断".into())
        });
        assert!(result.is_err());
        let state = AppState::new(state.config_path.clone());
        assert!(get_host(&state, id).unwrap().applied_changes[0].pending);
        operation(&state, id, request("scan", "apt"), |_, cmd, _| {
            assert_eq!(cmd, RUN);
            Ok(json!({"apt":{"managed":true},"pip":{"managed":false}}).to_string())
        })
        .unwrap();
        let mut pip = request("apply", "pip");
        pip.venv = "/srv/a".into();
        operation(&state, id, pip, |_, cmd, _| {
            assert_eq!(cmd, RUN);
            Ok(json!({"managed":true}).to_string())
        })
        .unwrap();
        let saved = get_host(&state, id).unwrap();
        assert_eq!(saved.applied_changes.len(), 2);
        assert!(saved.applied_changes.iter().all(|c| !c.pending));
        assert_eq!(saved.applied_changes[1].target, "mirror:pip:/srv/a");
        let mut update = h.clone();
        update.remote_port += 1;
        save_host_config(update.clone(), &state).unwrap();
        update.username = "new-user".into();
        assert!(save_host_config(update, &state).is_err());
        operation(&state, id, request("scan", "apt"), |_, _, _| {
            Ok(json!({"apt":{"managed":false},"pip":{"managed":false}}).to_string())
        })
        .unwrap();
        assert_eq!(get_host(&state, id).unwrap().applied_changes.len(), 1);
        assert!(delete_host_config(id, &state).is_err());
        let mut scan = request("scan", "pip");
        scan.venv = "/srv/a".into();
        operation(&state, id, scan, |_, _, _| {
            Ok(json!({"pip":{"managed":false}}).to_string())
        })
        .unwrap();
        delete_host_config(id, &state).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn health_uses_saved_targets_and_does_not_require_or_start_a_tunnel() {
        let root = std::env::temp_dir().join(now_id("network-check"));
        let state = AppState::new(root.join("config.json"));
        let mut h = host();
        h.proxy_tests[0].url = "https://example.org/?token=private".into();
        save_host_config(h.clone(), &state).unwrap();
        let health: Request = serde_json::from_value(json!({
            "action":"health", "targets":[{"name":"untrusted","url":"https://injected.example"}]
        }))
        .unwrap();
        operation(&state, &h.id, health, |_, cmd, script| {
            assert_eq!(cmd, RUN);
            let line = script.lines().last().unwrap();
            let encoded = line
                .strip_prefix("main(json.loads(")
                .unwrap()
                .strip_suffix("))")
                .unwrap();
            let payload: String = serde_json::from_str(encoded).unwrap();
            let data: Value = serde_json::from_str(&payload).unwrap();
            assert_eq!(data["proxy"], "");
            assert_eq!(data["targets"].as_array().unwrap().len(), 1);
            assert_eq!(data["targets"][0]["name"], "GitHub");
            assert!(!payload.contains("private") && !payload.contains("injected"));
            Ok("{}".into())
        })
        .unwrap();
        assert!(state.tunnels.lock().unwrap().is_empty());
        assert!(get_host(&state, &h.id).unwrap().applied_changes.is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn health_retest_only_selects_a_known_kind_of_target() {
        let mut req = request("health", "");
        for key in ["apt", "pip", &"a".repeat(64)] {
            req.focus = key.into();
            assert!(req.validate().is_ok());
        }
        req.focus = "https://untrusted.example/".into();
        assert!(req.validate().is_err());
        let mut other = request("apply", "pip");
        other.focus = "pip".into();
        assert!(other.validate().is_err());
    }

    #[test]
    fn template_preflight_validates_policies_and_never_uses_sudo() {
        let root = std::env::temp_dir().join(now_id("template-preflight"));
        let state = AppState::new(root.join("config.json"));
        let h = host();
        save_host_config(h.clone(), &state).unwrap();
        for (tool, provider, valid) in [
            ("apt", "auto", true),
            ("pip", "skip", true),
            ("unknown", "auto", false),
            ("apt", "invalid", false),
        ] {
            let req: Request = serde_json::from_value(json!({
                "action":"preflight", "policies":{(tool):{"provider":provider}}
            }))
            .unwrap();
            let outcome = operation(&state, &h.id, req, |_, cmd, _| {
                assert!(valid);
                assert_eq!(cmd, RUN);
                Ok("{}".into())
            });
            assert_eq!(outcome.is_ok(), valid);
        }
        assert!(get_host(&state, &h.id).unwrap().applied_changes.is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reset_requires_a_preview_and_only_apt_writes_use_admin() {
        let root = std::env::temp_dir().join(now_id("mirror-reset"));
        let state = AppState::new(root.join("config.json"));
        let h = host();
        save_host_config(h.clone(), &state).unwrap();
        for (action, tool, expected) in [
            ("preview", "apt", RUN),
            ("preview", "pip", RUN),
            ("apply", "apt", ADMIN),
            ("apply", "pip", RUN),
        ] {
            let mut req = request(action, tool);
            req.mode = "reset".into();
            assert!(req.validate().is_err(), "custom URL accepted for reset");
            req.url.clear();
            req.token.clear();
            if action == "apply" {
                assert!(req.validate().is_err());
                req.token = "a".repeat(64);
            }
            operation(&state, &h.id, req, |_, cmd, _| {
                assert_eq!(cmd, expected);
                Ok(json!({"managed":false}).to_string())
            })
            .unwrap();
        }
        assert!(get_host(&state, &h.id).unwrap().applied_changes.is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn invalid_and_unconfirmed_requests_cannot_write() {
        let mut apply = request("apply", "apt");
        apply.token.clear();
        assert!(apply.validate().is_err());
        assert!(request("manual", "pip").validate().is_err());
        assert!(request("preview", "unknown").validate().is_err());
        let mut req = request("scan", "pip");
        req.venv = "/srv/test\nPROXYGO_MIRROR_SCRIPT".into();
        assert!(req.validate().is_err());
        let script = req.script(Uuid::nil(), "host'\n", "");
        assert_eq!(script[AGENT.len()..].trim().lines().count(), 1);
    }
}
