use crate::LocalProxy;
use serde::Serialize;
use std::{
    collections::{BTreeMap, VecDeque},
    io,
    pin::Pin,
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        Arc, Mutex,
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};
use tokio::{
    io::{copy_bidirectional, AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpStream},
    task::AbortHandle,
};

#[derive(Default)]
pub struct Traffic {
    up: AtomicU64,
    down: AtomicU64,
    streams: Mutex<BTreeMap<u64, AbortHandle>>,
    error: Mutex<Option<String>>,
    rates: Mutex<RateState>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub up: u64,
    pub down: u64,
    pub streams: Vec<u64>,
    pub error: Option<String>,
    pub up_rate: u64,
    pub down_rate: u64,
    pub samples: Vec<RateSample>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RateSample {
    pub up: u64,
    pub down: u64,
}

#[derive(Default)]
struct RateState {
    at: Option<Instant>,
    up: u64,
    down: u64,
    samples: VecDeque<RateSample>,
}

impl Traffic {
    pub fn reset_rates(&self, now: Instant) {
        *self.rates.lock().unwrap() = RateState {
            at: Some(now),
            up: self.up.load(Relaxed),
            down: self.down.load(Relaxed),
            samples: VecDeque::new(),
        };
        *self.error.lock().unwrap() = None;
    }

    // Sampling belongs to the tunnel monitor. Reading the dashboard is side-effect free.
    pub fn sample(&self, now: Instant) {
        let mut rates = self.rates.lock().unwrap();
        let Some(at) = rates.at else { return };
        let elapsed = now.saturating_duration_since(at);
        if elapsed < Duration::from_secs(1) {
            return;
        }
        let up = self.up.load(Relaxed);
        let down = self.down.load(Relaxed);
        let rate = |bytes: u64| (bytes as f64 / elapsed.as_secs_f64()) as u64;
        let sample = RateSample {
            up: rate(up.saturating_sub(rates.up)),
            down: rate(down.saturating_sub(rates.down)),
        };
        rates.at = Some(now);
        rates.up = up;
        rates.down = down;
        if elapsed >= Duration::from_secs(30) {
            rates.samples.clear();
        }
        rates.samples.push_back(sample);
        if rates.samples.len() > 30 {
            rates.samples.pop_front();
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        let rates = self.rates.lock().unwrap();
        let latest = rates.samples.back();
        Snapshot {
            up: self.up.load(Relaxed),
            down: self.down.load(Relaxed),
            streams: self.streams.lock().unwrap().keys().copied().collect(),
            error: self.error.lock().unwrap().clone(),
            up_rate: latest.map_or(0, |sample| sample.up),
            down_rate: latest.map_or(0, |sample| sample.down),
            samples: rates.samples.iter().cloned().collect(),
        }
    }

    pub fn disconnect(&self, id: u64) -> Result<(), String> {
        self.streams
            .lock()
            .unwrap()
            .get(&id)
            .ok_or("该 TCP 连接已结束")?
            .abort();
        Ok(())
    }
}

// Count successful writes, including partial writes, without inspecting the payload.
struct Metered<'a>(TcpStream, &'a AtomicU64);

impl AsyncRead for Metered<'_> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for Metered<'_> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let n = std::task::ready!(Pin::new(&mut self.0).poll_write(cx, buf))?;
        self.1.fetch_add(n as u64, Relaxed);
        Poll::Ready(Ok(n))
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

struct StreamGuard(Arc<Traffic>, u64);
impl Drop for StreamGuard {
    fn drop(&mut self) {
        self.0.streams.lock().unwrap().remove(&self.1);
    }
}

pub struct Relay {
    pub port: u16,
    listener: tauri::async_runtime::JoinHandle<()>,
    traffic: Arc<Traffic>,
    closed: Arc<std::sync::atomic::AtomicBool>,
}

impl Relay {
    pub fn start(proxy: &LocalProxy, traffic: Arc<Traffic>) -> io::Result<Self> {
        let socket = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        let port = socket.local_addr()?.port();
        if port == proxy.port {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                "中转端口与代理端口冲突",
            ));
        }
        socket.set_nonblocking(true)?;
        let runtime = tauri::async_runtime::handle();
        let _context = runtime.inner().enter();
        let socket = TcpListener::from_std(socket)?;
        let host = proxy.host.trim_matches(['[', ']']).to_owned();
        let proxy_port = proxy.port;
        let stats = traffic.clone();
        let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped = closed.clone();
        let listener = tauri::async_runtime::spawn(async move {
            static NEXT_ID: AtomicU64 = AtomicU64::new(1);
            loop {
                let client = match socket.accept().await {
                    Ok((client, _)) => client,
                    Err(e) => {
                        *stats.error.lock().unwrap() = Some(format!("接收 TCP 连接失败：{e}"));
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        continue;
                    }
                };
                let mut streams = stats.streams.lock().unwrap();
                if stopped.load(Relaxed) {
                    break;
                }
                let id = NEXT_ID.fetch_add(1, Relaxed);
                let guard = StreamGuard(stats.clone(), id);
                let host = host.clone();
                let task = tokio::spawn(async move {
                    let _registration = guard;
                    let stats = &_registration.0;
                    let upstream = TcpStream::connect((host.as_str(), proxy_port));
                    match tokio::time::timeout(Duration::from_secs(10), upstream).await {
                        Ok(Ok(proxy)) => {
                            let _ = client.set_nodelay(true);
                            let _ = proxy.set_nodelay(true);
                            *stats.error.lock().unwrap() = None;
                            let mut remote = Metered(client, &stats.down);
                            let mut local = Metered(proxy, &stats.up);
                            if let Err(e) = copy_bidirectional(&mut remote, &mut local).await {
                                *stats.error.lock().unwrap() = Some(format!("TCP 转发中断：{e}"));
                            }
                        }
                        Ok(Err(e)) => {
                            *stats.error.lock().unwrap() = Some(format!("连接本地代理失败：{e}"))
                        }
                        Err(_) => *stats.error.lock().unwrap() = Some("连接本地代理超时".into()),
                    }
                });
                streams.insert(id, task.abort_handle());
            }
        });
        Ok(Self {
            port,
            listener,
            traffic,
            closed,
        })
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.listener.abort();
        let mut streams = self.traffic.streams.lock().unwrap();
        self.closed.store(true, Relaxed);
        for (_, stream) in std::mem::take(&mut *streams) {
            stream.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        thread,
    };

    #[test]
    fn traffic_snapshot_starts_empty() {
        let snapshot = Traffic::default().snapshot();
        assert_eq!(snapshot.up, 0);
        assert_eq!(snapshot.down, 0);
        assert!(snapshot.streams.is_empty());
        assert!(snapshot.error.is_none());
        assert_eq!(snapshot.up_rate, 0);
        assert_eq!(snapshot.down_rate, 0);
        assert!(snapshot.samples.is_empty());
    }

    #[test]
    fn snapshots_do_not_change_the_sampling_interval() {
        let traffic = Traffic::default();
        let now = Instant::now();
        traffic.reset_rates(now);
        traffic.up.store(150, Relaxed);
        traffic.sample(now + Duration::from_millis(500));
        for _ in 0..40 {
            assert!(traffic.snapshot().samples.is_empty());
        }
        traffic.up.store(256, Relaxed);
        traffic.down.store(512, Relaxed);
        traffic.sample(now + Duration::from_secs(1));
        for _ in 0..40 {
            let snapshot = traffic.snapshot();
            assert_eq!((snapshot.up_rate, snapshot.down_rate), (256, 512));
            assert_eq!(snapshot.samples.len(), 1);
        }
        for tick in 2..=32 {
            traffic.sample(now + Duration::from_secs(tick));
        }
        assert_eq!(traffic.snapshot().samples.len(), 30);
        assert_eq!(traffic.snapshot().up_rate, 0);
        traffic.reset_rates(now + Duration::from_secs(33));
        assert!(traffic.snapshot().samples.is_empty());
        assert_eq!(traffic.snapshot().up, 256);
    }

    #[test]
    fn relay_forwards_bytes_in_both_directions() {
        let upstream = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let upstream_port = upstream.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut socket, _) = upstream.accept().unwrap();
            let mut input = [0; 5];
            socket.read_exact(&mut input).unwrap();
            assert_eq!(&input, b"hello");
            socket.write_all(b"world").unwrap();
        });
        let traffic = Arc::new(Traffic::default());
        let relay = Relay::start(
            &LocalProxy {
                kind: crate::ProxyKind::Http,
                host: "127.0.0.1".into(),
                port: upstream_port,
            },
            traffic.clone(),
        )
        .unwrap();
        let mut client = std::net::TcpStream::connect(("127.0.0.1", relay.port)).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        client.write_all(b"hello").unwrap();
        let mut output = [0; 5];
        client.read_exact(&mut output).unwrap();
        assert_eq!(&output, b"world");
        server.join().unwrap();
        let snapshot = traffic.snapshot();
        assert!(snapshot.up >= 5);
        assert!(snapshot.down >= 5);
    }
}
