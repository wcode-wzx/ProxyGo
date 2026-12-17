use crate::{ssh_base_args, target, HostConfig};
use serde::Serialize;
use std::{
    io::Read,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Connected,
    Reconnecting,
    Stopped,
}

pub struct Tunnel {
    pub child: Option<Child>,
    pub host: HostConfig,
    attempts: u32,
    next_retry: Instant,
    pub status: Status,
    pub error: Option<String>,
}

impl Tunnel {
    pub fn connect(host: HostConfig) -> Result<Self, String> {
        Ok(Self {
            child: Some(spawn(&host)?),
            host,
            attempts: 0,
            next_retry: Instant::now(),
            status: Status::Connected,
            error: None,
        })
    }

    pub fn tick(&mut self, now: Instant) {
        let exited = match self.child.as_mut() {
            Some(child) => match child.try_wait() {
                Ok(Some(_)) => true,
                Ok(None) => false,
                Err(_) => {
                    if let Some(mut child) = self.child.take() {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                    true
                }
            },
            None => false,
        };
        if exited {
            self.child = None;
            self.error = Some("SSH 隧道已断开".into());
            self.status = if self.host.auto_reconnect {
                Status::Reconnecting
            } else {
                Status::Stopped
            };
            self.attempts = 0;
            self.next_retry = now + Duration::from_secs(reconnect_delay(0));
        }
        if self.child.is_some() || self.status != Status::Reconnecting || self.next_retry > now {
            return;
        }
        match spawn(&self.host) {
            Ok(child) => {
                self.child = Some(child);
                self.attempts = 0;
                self.status = Status::Connected;
                self.error = None;
            }
            Err(error) => {
                if !should_retry(&error) {
                    self.status = Status::Stopped;
                    self.error = Some(error);
                    self.next_retry = now;
                    return;
                }
                self.attempts = self.attempts.saturating_add(1);
                let seconds = reconnect_delay(self.attempts);
                self.next_retry = now + Duration::from_secs(seconds);
                self.error = Some(format!("自动重连失败（{seconds}s 后重试）：{error}"));
            }
        }
    }

    pub fn retry_in(&self, now: Instant) -> Option<u64> {
        (self.status == Status::Reconnecting)
            .then(|| self.next_retry.saturating_duration_since(now).as_secs())
    }
}

fn reconnect_delay(attempts: u32) -> u64 {
    (1u64 << attempts.min(6)).min(60)
}

fn should_retry(error: &str) -> bool {
    !error.contains("remote port forwarding failed")
        && !error.contains("administratively prohibited")
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn spawn(host: &HostConfig) -> Result<Child, String> {
    let local_host =
        if host.local_proxy.host.contains(':') && !host.local_proxy.host.starts_with('[') {
            format!("[{}]", host.local_proxy.host)
        } else {
            host.local_proxy.host.clone()
        };
    let forwarding = format!(
        "127.0.0.1:{}:{}:{}",
        host.remote_port, local_host, host.local_proxy.port
    );
    let mut command = Command::new("ssh");
    command
        .args(ssh_base_args(host))
        .args(["-o", "ExitOnForwardFailure=yes", "-N", "-R", &forwarding])
        .arg(target(host))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|e| format!("启动 SSH 隧道失败: {e}"))?;
    // Give the server time to report ExitOnForwardFailure before monitoring starts.
    std::thread::sleep(Duration::from_millis(1000));
    if let Some(status) = child
        .try_wait()
        .map_err(|e| format!("检查 SSH 隧道失败: {e}"))?
    {
        let output = child
            .wait_with_output()
            .map_err(|e| format!("读取 SSH 错误信息失败: {e}"))?;
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if detail.is_empty() {
            format!("SSH 隧道建立失败，退出码 {:?}", status.code())
        } else {
            format!("SSH 隧道建立失败: {detail}")
        });
    }
    if let Some(mut stderr) = child.stderr.take() {
        std::thread::spawn(move || {
            let mut buffer = [0_u8; 4096];
            loop {
                match stderr.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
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
