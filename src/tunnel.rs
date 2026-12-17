use crate::{
    desktop_command,
    relay::{Relay, Traffic},
    ssh_base_args, target, HostConfig,
};
use serde::Serialize;
use std::{
    collections::VecDeque,
    io::{BufRead, BufReader},
    process::{Child, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Clone, Copy, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Connecting,
    Connected,
    Reconnecting,
    Stopped,
    NeverConnected,
}

#[derive(Debug, Clone, Serialize)]
pub struct Session {
    start: u64,
    end: u64,
    reason: String,
}

#[derive(Default)]
struct Feedback {
    ready: bool,
    error: Option<String>,
}

pub struct Tunnel {
    child: Option<Child>,
    feedback: Arc<Mutex<Feedback>>,
    relay: Option<Relay>,
    pub traffic: Arc<Traffic>,
    pub history: VecDeque<Session>,
    pub host: HostConfig,
    attempts: u32,
    next_retry: Instant,
    pub status: Status,
    pub error: Option<String>,
    pub connected_at: Option<u64>,
    pub disconnected_at: Option<u64>,
    pub reconnect_count: u32,
    pub last_error: Option<String>,
}

impl Tunnel {
    pub fn new(host: HostConfig) -> Self {
        Self {
            child: None,
            feedback: Default::default(),
            relay: None,
            traffic: Default::default(),
            history: VecDeque::new(),
            host,
            attempts: 0,
            next_retry: Instant::now(),
            status: Status::Stopped,
            error: None,
            connected_at: None,
            disconnected_at: None,
            reconnect_count: 0,
            last_error: None,
        }
    }

    pub fn start(&mut self) -> Result<(), String> {
        if self.child.is_some() {
            return Ok(());
        }
        let relay = Relay::start(&self.host.local_proxy, self.traffic.clone())
            .map_err(|e| format!("启动本机中转失败：{e}"))?;
        self.feedback = Default::default();
        self.child = Some(spawn(&self.host, relay.port, self.feedback.clone())?);
        self.relay = Some(relay);
        self.traffic.reset_rates(Instant::now());
        self.status = Status::Connecting;
        self.next_retry = Instant::now() + Duration::from_secs(30);
        self.error = None;
        Ok(())
    }

    fn end_session(&mut self, reason: &str) {
        self.relay = None;
        if let Some(start) = self.connected_at.take() {
            let end = now_seconds();
            self.disconnected_at = Some(end);
            self.history.push_front(Session {
                start,
                end,
                reason: reason.into(),
            });
            self.history.truncate(20);
        }
    }

    fn failed(&mut self, error: String, now: Instant) {
        self.end_session(&error);
        self.status = if self.host.auto_reconnect && should_retry(&error) {
            self.next_retry = now + Duration::from_secs(reconnect_delay(self.attempts));
            self.attempts = self.attempts.saturating_add(1);
            Status::Reconnecting
        } else {
            Status::Stopped
        };
        self.last_error = Some(error.clone());
        self.error = Some(error);
    }

    pub fn tick(&mut self, now: Instant) {
        let Some(child) = self.child.as_mut() else {
            if self.status == Status::Reconnecting && now >= self.next_retry {
                if let Err(error) = self.start() {
                    self.failed(error, now);
                }
            }
            return;
        };
        let error = match child.try_wait() {
            Ok(Some(status)) => self
                .feedback
                .lock()
                .unwrap()
                .error
                .clone()
                .unwrap_or_else(|| format!("SSH 隧道已断开（{status}）")),
            Ok(None) if self.status == Status::Connected => {
                self.traffic.sample(now);
                return;
            }
            Ok(None) if self.feedback.lock().unwrap().ready => {
                if self.disconnected_at.is_some() {
                    self.reconnect_count = self.reconnect_count.saturating_add(1);
                }
                self.attempts = 0;
                self.status = Status::Connected;
                self.connected_at = Some(now_seconds());
                return;
            }
            Ok(None) if now < self.next_retry => return,
            Ok(None) => "等待 SSH 远程转发确认超时".into(),
            Err(e) => format!("检查 SSH 状态失败：{e}"),
        };
        if let Err(e) = self.terminate() {
            self.error = Some(e);
            return;
        }
        self.failed(error, now);
    }

    pub fn forward_failed(&self) -> bool {
        self.status == Status::Stopped && self.error.as_deref().is_some_and(forwarding_failure)
    }

    pub fn retry_in(&self, now: Instant) -> Option<u64> {
        (self.status == Status::Reconnecting)
            .then(|| self.next_retry.saturating_duration_since(now).as_secs())
    }

    fn terminate(&mut self) -> Result<(), String> {
        if let Some(child) = &mut self.child {
            if child.try_wait().ok().flatten().is_none() {
                child
                    .kill()
                    .map_err(|e| format!("停止 SSH 隧道失败: {e}"))?;
            }
            child
                .wait()
                .map_err(|e| format!("回收 SSH 进程失败: {e}"))?;
            self.child = None;
        }
        Ok(())
    }

    pub fn stop(&mut self) -> Result<(), String> {
        self.terminate()?;
        self.end_session("手动停止");
        self.attempts = 0;
        self.status = Status::Stopped;
        self.error = None;
        Ok(())
    }
}

fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn reconnect_delay(attempts: u32) -> u64 {
    (1u64 << attempts.min(6)).min(60)
}

fn forwarding_failure(error: &str) -> bool {
    error.contains("remote port forwarding failed")
}

fn should_retry(error: &str) -> bool {
    !forwarding_failure(error) && !error.contains("administratively prohibited")
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        let _ = self.terminate();
    }
}

fn spawn(host: &HostConfig, port: u16, feedback: Arc<Mutex<Feedback>>) -> Result<Child, String> {
    let forwarding = format!("127.0.0.1:{}:127.0.0.1:{port}", host.remote_port);
    let confirmation = format!(
        "remote forward success for: listen 127.0.0.1:{},",
        host.remote_port
    );
    let mut command = desktop_command("ssh");
    command
        .args(ssh_base_args(host))
        .args([
            "-v",
            "-S",
            "none",
            "-o",
            "ForkAfterAuthentication=no",
            "-o",
            "ExitOnForwardFailure=yes",
            "-N",
            "-R",
            &forwarding,
        ])
        .arg(target(host))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|e| format!("启动 SSH 隧道失败: {e}"))?;
    if let Some(mut stderr) = child.stderr.take() {
        std::thread::spawn(move || {
            for line in BufReader::new(&mut stderr)
                .split(b'\n')
                .map_while(Result::ok)
            {
                let text = String::from_utf8_lossy(&line);
                let text = text.trim();
                if text.contains(&confirmation) {
                    feedback.lock().unwrap().ready = true;
                } else if !text.starts_with("debug") && !text.is_empty() {
                    let mut info = feedback.lock().unwrap();
                    if info.error.as_deref().is_none_or(should_retry) {
                        info.error = Some(text.chars().take(512).collect());
                    }
                }
            }
        });
    }
    Ok(child)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_backoff_is_bounded() {
        assert_eq!(reconnect_delay(0), 1);
        assert_eq!(reconnect_delay(1), 2);
        assert_eq!(reconnect_delay(6), 60);
        assert_eq!(reconnect_delay(12), 60);
    }

    #[test]
    fn permanent_forwarding_failures_do_not_retry() {
        assert!(!should_retry(
            "SSH 隧道建立失败: remote port forwarding failed for listen port 18080"
        ));
        assert!(!should_retry("administratively prohibited"));
        assert!(should_retry("Connection reset by peer"));
    }
}
