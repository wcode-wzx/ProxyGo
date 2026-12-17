use crate::{run_ssh_with_timeout, validate_host, AppState, HostConfig, Status};
use serde::Serialize;
use std::time::Duration;
use tauri::State;

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum PortState {
    Available,
    Busy,
    Denied,
    Reserved,
}

#[derive(Debug, Serialize)]
pub struct PortCheck {
    port: u16,
    state: PortState,
    suggestion: Option<u16>,
    verified: bool,
}

fn reserved_ports(host: &HostConfig, hosts: &[HostConfig]) -> Vec<u16> {
    hosts
        .iter()
        .filter(|other| {
            other.id != host.id
                && other.host.eq_ignore_ascii_case(&host.host)
                && other.port == host.port
                && other.proxy_jump == host.proxy_jump
        })
        .map(|other| other.remote_port)
        .collect()
}

fn check_script(port: u16, reserved: &[u16]) -> String {
    let args = reserved
        .iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(" ");
    format!("set -- {port} {args}\n{}", include_str!("port_check.sh"))
}

fn parse_check(output: &str, port: u16, reserved: &[u16]) -> Result<PortCheck, String> {
    let invalid = "未收到有效的远程端口检测结果";
    let fields: Vec<_> = output
        .lines()
        .last()
        .unwrap_or_default()
        .split('|')
        .collect();
    let ["proxygo-port", reason, suggestion, method] = fields.as_slice() else {
        return Err(invalid.into());
    };
    let state = match *reason {
        "available" if !reserved.contains(&port) => PortState::Available,
        "busy" => PortState::Busy,
        "denied" => PortState::Denied,
        "reserved" if reserved.contains(&port) => PortState::Reserved,
        _ => return Err(invalid.into()),
    };
    let suggestion = match suggestion.parse::<u16>().map_err(|_| invalid)? {
        0 => None,
        value
            if value >= 1024
                && value != port
                && !reserved.contains(&value)
                && state != PortState::Available =>
        {
            Some(value)
        }
        _ => return Err(invalid.into()),
    };
    let verified = match *method {
        "bind" => true,
        "ss" => false,
        _ => return Err(invalid.into()),
    };
    Ok(PortCheck {
        port,
        state,
        suggestion,
        verified,
    })
}

#[tauri::command]
pub async fn check_remote_port(
    mut host: HostConfig,
    state: State<'_, AppState>,
) -> Result<PortCheck, String> {
    let reserved = {
        let config = state.lock_config()?;
        if let Some(saved) = config.hosts.iter().find(|other| other.id == host.id) {
            if host.ssh_config == saved.ssh_config {
                host.ssh_alias.clone_from(&saved.ssh_alias);
            }
        }
        validate_host(&host)?;
        if state
            .tunnels
            .lock()
            .map_err(|_| "隧道锁已损坏")?
            .get(&host.id)
            .is_some_and(|tunnel| tunnel.status != Status::Stopped)
        {
            return Err("本机隧道正在运行，请先停止再检测端口".into());
        }
        reserved_ports(&host, &config.hosts)
    };
    tauri::async_runtime::spawn_blocking(move || {
        let script = check_script(host.remote_port, &reserved);
        let output =
            run_ssh_with_timeout(&host, &["sh", "-s"], Some(&script), Duration::from_secs(15))?;
        parse_check(&output, host.remote_port, &reserved)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run_piped_command;
    use std::{net::TcpListener, process::Command};

    #[test]
    fn checks_real_loopback_bindings_and_skips_reserved_candidates() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let next = port.saturating_add(1);
        let probe = |reserved: &[u16]| {
            let output = run_piped_command(
                Command::new("sh").arg("-s"),
                Some(&check_script(port, reserved)),
                Duration::from_secs(5),
            )
            .unwrap();
            parse_check(&output, port, reserved).unwrap()
        };
        let result = probe(&[next]);
        assert_eq!(result.state, PortState::Busy);
        assert!(result.verified);
        let suggestion = result.suggestion.unwrap();
        assert_ne!(suggestion, next);
        assert_ne!(suggestion, port);
        TcpListener::bind(("127.0.0.1", suggestion)).unwrap();
        drop(listener);
        assert_eq!(probe(&[]).state, PortState::Available);
        assert_eq!(probe(&[port]).state, PortState::Reserved);
    }

    #[test]
    fn port_reports_reject_unusable_or_unexpected_suggestions() {
        for output in [
            "proxygo-port|busy|22|bind",
            "proxygo-port|busy|65536|bind",
            "proxygo-port|available|18081|bind",
            "proxygo-port|busy|18080|ss",
            "proxygo-port|busy|18082|bind",
            "partial output",
        ] {
            assert!(parse_check(output, 18080, &[18082]).is_err());
        }
        let result = parse_check("banner\nproxygo-port|busy|18081|ss\n", 18080, &[]).unwrap();
        assert!(!result.verified);
        assert_eq!(result.suggestion, Some(18081));
    }

    #[cfg(unix)]
    #[test]
    fn fallback_reads_listeners_without_claiming_verified_availability() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let root = std::env::temp_dir().join(crate::now_id("proxygo-ss"));
        fs::create_dir(&root).unwrap();
        let ss = root.join("ss");
        fs::write(
            &ss,
            "#!/bin/sh\necho 'LISTEN 0 128 0.0.0.0:18080 0.0.0.0:*'\n",
        )
        .unwrap();
        fs::set_permissions(&ss, fs::Permissions::from_mode(0o755)).unwrap();
        let awk = if std::path::Path::new("/usr/bin/awk").exists() {
            "/usr/bin/awk"
        } else {
            "/bin/awk"
        };
        std::os::unix::fs::symlink(awk, root.join("awk")).unwrap();
        let output = run_piped_command(
            Command::new("/bin/sh").arg("-s").env("PATH", &root),
            Some(&check_script(18080, &[18081])),
            Duration::from_secs(5),
        )
        .unwrap();
        let report = parse_check(&output, 18080, &[18081]).unwrap();
        assert_eq!(report.state, PortState::Busy);
        assert_eq!(report.suggestion, Some(18082));
        assert!(!report.verified);
        fs::remove_dir_all(root).unwrap();
    }
}
