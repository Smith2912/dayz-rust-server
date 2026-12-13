use serde::Serialize;
use std::{
    io::{self, ErrorKind, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

const POLL_SLEEP: Duration = Duration::from_millis(15);
const STREAM_IO_TIMEOUT: Duration = Duration::from_millis(500);
const REQUEST_BUF_BYTES: usize = 4096;

fn serialize_arc_strings<S: serde::Serializer>(
    values: &Arc<[String]>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    values.as_ref().serialize(serializer)
}

#[derive(Debug, Clone, Default, Serialize)]
pub(super) struct LiveMetricsSnapshot {
    pub uptime_secs: u64,
    pub ticks: u64,
    pub p50_tick_us: u64,
    pub p95_tick_us: u64,
    pub p99_tick_us: u64,
    pub max_tick_us: u64,
    pub synthetic_peers: usize,
    pub players_online: usize,
    pub players_spawned: u64,
    pub remote_players_replicated: u64,
    pub creatures_spawned: u64,
    pub world_objects_persisted: u64,
    pub ce_active_loot: u64,
    pub ce_expired_total: u64,
    pub ce_restocked_total: u64,
    pub ce_active_events: u64,
    pub ce_events_expired_total: u64,
    pub verify_signatures: u32,
    pub pbo_verifications_passed: u64,
    pub pbo_verifications_rejected: u64,
    pub rcon_commands_handled: u64,
    pub anticheat_violations: u64,
    #[serde(serialize_with = "serialize_arc_strings")]
    pub mods_loaded: Arc<[String]>,
    pub enforce_hooks_executed: u64,
    pub mod_rpcs_handled: u64,
    pub persistence_backups_enabled: usize,
    pub server_locked: bool,
    pub server_ready: bool,
    pub replication_tick_us_total: u64,
    pub replication_tick_count: u64,
    pub replication_tick_max_us: u64,
    pub replication_dispatch_us_total: u64,
    pub replication_dispatch_count: u64,
    pub replication_dispatch_max_us: u64,
    pub transport_encrypt_us_total: u64,
    pub transport_encrypt_count: u64,
    pub transport_encrypt_max_us: u64,
    pub transport_udp_send_us_total: u64,
    pub transport_udp_send_count: u64,
    pub transport_udp_send_max_us: u64,
    pub persistence_us_total: u64,
    pub persistence_count: u64,
    pub persistence_max_us: u64,
    pub replication_batches_dispatched: u64,
    pub replication_reliable_packets_sent: u64,
    pub replication_unreliable_packets_sent: u64,
    pub replication_wire_bytes_sent: u64,
    pub reliable_packets_acked: u64,
    pub reliable_unacked_inflight: u64,
    pub reliable_overflow_drops: u64,
    pub reliable_retry_exhausted_drops: u64,
}

#[derive(Serialize)]
struct HealthzResponse {
    status: &'static str,
    server_ready: bool,
    uptime_secs: u64,
}

pub(super) struct MetricsHttpServer {
    local_addr: SocketAddr,
    snapshot: Arc<RwLock<LiveMetricsSnapshot>>,
    requests_served: Arc<AtomicU64>,
    shutdown: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl MetricsHttpServer {
    pub(super) fn start(
        bind_addr: SocketAddr,
        initial: LiveMetricsSnapshot,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind(bind_addr)?;
        listener.set_nonblocking(true)?;
        let local_addr = listener.local_addr()?;

        let snapshot = Arc::new(RwLock::new(initial));
        let requests_served = Arc::new(AtomicU64::new(0));
        let shutdown = Arc::new(AtomicBool::new(false));

        let thread_snapshot = Arc::clone(&snapshot);
        let thread_requests = Arc::clone(&requests_served);
        let thread_shutdown = Arc::clone(&shutdown);

        let worker = thread::Builder::new()
            .name("ops-metrics-http".to_owned())
            .spawn(move || {
                serve_loop(listener, thread_snapshot, thread_requests, thread_shutdown);
            })?;

        Ok(Self {
            local_addr,
            snapshot,
            requests_served,
            shutdown,
            worker: Some(worker),
        })
    }

    pub(super) fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub(super) fn requests_served(&self) -> u64 {
        self.requests_served.load(Ordering::Relaxed)
    }

    /// Updates live metrics under `try_write()` so the game loop never stalls on HTTP readers.
    pub(super) fn update_nonblocking<F>(&self, update: F)
    where
        F: FnOnce(&mut LiveMetricsSnapshot),
    {
        if let Ok(mut guard) = self.snapshot.try_write() {
            update(&mut guard);
        }
    }

    pub(super) fn stop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for MetricsHttpServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn serve_loop(
    listener: TcpListener,
    snapshot: Arc<RwLock<LiveMetricsSnapshot>>,
    requests_served: Arc<AtomicU64>,
    shutdown: Arc<AtomicBool>,
) {
    while !shutdown.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((mut stream, _peer)) => {
                handle_connection(&mut stream, &snapshot, &requests_served);
            }
            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                thread::sleep(POLL_SLEEP);
            }
            Err(_) => {
                thread::sleep(POLL_SLEEP);
            }
        }
    }
}

fn handle_connection(
    stream: &mut TcpStream,
    snapshot: &RwLock<LiveMetricsSnapshot>,
    requests_served: &AtomicU64,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(STREAM_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(STREAM_IO_TIMEOUT));

    let mut req_buf = [0u8; REQUEST_BUF_BYTES];
    let mut total_read = 0usize;
    while total_read < req_buf.len() {
        match stream.read(&mut req_buf[total_read..]) {
            Ok(0) => break,
            Ok(n) => {
                total_read += n;
                if req_buf[..total_read]
                    .windows(4)
                    .any(|window| window == b"\r\n\r\n")
                {
                    break;
                }
            }
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                break;
            }
            Err(_) => return,
        }
    }

    if total_read == 0 {
        return;
    }

    let raw = match std::str::from_utf8(&req_buf[..total_read]) {
        Ok(text) => text,
        Err(_) => {
            let _ = write_http_response(
                stream,
                "400 Bad Request",
                "",
                br#"{"error":"invalid_utf8"}"#,
            );
            requests_served.fetch_add(1, Ordering::Relaxed);
            return;
        }
    };
    let request_line = raw.lines().next().unwrap_or_default().trim_end_matches('\r');
    let mut parts = request_line.split_whitespace();
    let (Some(method), Some(raw_target), Some(version)) =
        (parts.next(), parts.next(), parts.next())
    else {
        let _ = write_http_response(
            stream,
            "400 Bad Request",
            "",
            br#"{"error":"malformed_request_line"}"#,
        );
        requests_served.fetch_add(1, Ordering::Relaxed);
        return;
    };
    if !version.starts_with("HTTP/1.") {
        let _ = write_http_response(
            stream,
            "400 Bad Request",
            "",
            br#"{"error":"unsupported_http_version"}"#,
        );
        requests_served.fetch_add(1, Ordering::Relaxed);
        return;
    }

    requests_served.fetch_add(1, Ordering::Relaxed);

    if method != "GET" {
        let _ = write_http_response(
            stream,
            "405 Method Not Allowed",
            "Allow: GET\r\n",
            br#"{"error":"method_not_allowed"}"#,
        );
        return;
    }

    let path = raw_target.split('?').next().unwrap_or(raw_target);
    match path {
        "/healthz" => {
            let (uptime_secs, server_ready) = snapshot
                .read()
                .map(|guard| (guard.uptime_secs, guard.server_ready))
                .unwrap_or((0, false));
            let payload = HealthzResponse {
                status: if server_ready { "ok" } else { "starting" },
                server_ready,
                uptime_secs,
            };
            if let Ok(body) = serde_json::to_vec(&payload) {
                let _ = write_http_response(stream, "200 OK", "", &body);
            } else {
                let _ = write_http_response(
                    stream,
                    "500 Internal Server Error",
                    "",
                    br#"{"error":"serialize_failed"}"#,
                );
            }
        }
        "/metrics.json" => {
            let snap_opt = snapshot.read().ok().map(|guard| guard.clone());
            let body_res = snap_opt.and_then(|s| serde_json::to_vec(&s).ok());
            match body_res {
                Some(body) => {
                    let _ = write_http_response(stream, "200 OK", "", &body);
                }
                None => {
                    let _ = write_http_response(
                        stream,
                        "500 Internal Server Error",
                        "",
                        br#"{"error":"metrics_unavailable"}"#,
                    );
                }
            }
        }
        "/metrics" | "/metrics/prometheus" => {
            let snap_opt = snapshot.read().ok().map(|guard| guard.clone());
            let text_opt = snap_opt.map(|s| {
                format!(
                    "# TYPE dayz_players_online gauge\ndayz_players_online {}\n\
                     # TYPE dayz_synthetic_peers gauge\ndayz_synthetic_peers {}\n\
                     # TYPE dayz_tick_p99_us gauge\ndayz_tick_p99_us {}\n\
                     # TYPE dayz_ticks_total counter\ndayz_ticks_total {}\n\
                     # TYPE dayz_tick_p95_us gauge\ndayz_tick_p95_us {}\n\
                     # TYPE dayz_creatures_spawned gauge\ndayz_creatures_spawned {}\n\
                     # TYPE dayz_world_objects_persisted gauge\ndayz_world_objects_persisted {}\n\
                     # TYPE dayz_ce_active_loot gauge\ndayz_ce_active_loot {}\n\
                     # TYPE dayz_ce_expired_total counter\ndayz_ce_expired_total {}\n\
                     # TYPE dayz_ce_restocked_total counter\ndayz_ce_restocked_total {}\n\
                     # TYPE dayz_ce_active_events gauge\ndayz_ce_active_events {}\n\
                     # TYPE dayz_ce_events_expired_total counter\ndayz_ce_events_expired_total {}\n\
                     # TYPE dayz_rcon_commands_total counter\ndayz_rcon_commands_total {}\n\
                     # TYPE dayz_anticheat_violations_total counter\ndayz_anticheat_violations_total {}\n\
                     # TYPE dayz_replication_batches_dispatched_total counter\ndayz_replication_batches_dispatched_total {}\n\
                     # TYPE dayz_replication_reliable_packets_sent_total counter\ndayz_replication_reliable_packets_sent_total {}\n\
                     # TYPE dayz_replication_unreliable_packets_sent_total counter\ndayz_replication_unreliable_packets_sent_total {}\n\
                     # TYPE dayz_replication_wire_bytes_sent_total counter\ndayz_replication_wire_bytes_sent_total {}\n\
                     # TYPE dayz_reliable_packets_acked_total counter\ndayz_reliable_packets_acked_total {}\n\
                     # TYPE dayz_reliable_unacked_inflight gauge\ndayz_reliable_unacked_inflight {}\n\
                     # TYPE dayz_reliable_overflow_drops_total counter\ndayz_reliable_overflow_drops_total {}\n\
                     # TYPE dayz_reliable_retry_exhausted_drops_total counter\ndayz_reliable_retry_exhausted_drops_total {}\n\
                     # TYPE dayz_replication_tick_us_total counter\ndayz_replication_tick_us_total {}\n\
                     # TYPE dayz_replication_dispatch_us_total counter\ndayz_replication_dispatch_us_total {}\n\
                     # TYPE dayz_transport_encrypt_us_total counter\ndayz_transport_encrypt_us_total {}\n\
                     # TYPE dayz_transport_udp_send_us_total counter\ndayz_transport_udp_send_us_total {}\n\
                     # TYPE dayz_persistence_us_total counter\ndayz_persistence_us_total {}\n",
                    s.players_online,
                    s.synthetic_peers,
                    s.p99_tick_us,
                    s.ticks,
                    s.p95_tick_us,
                    s.creatures_spawned,
                    s.world_objects_persisted,
                    s.ce_active_loot,
                    s.ce_expired_total,
                    s.ce_restocked_total,
                    s.ce_active_events,
                    s.ce_events_expired_total,
                    s.rcon_commands_handled,
                    s.anticheat_violations,
                    s.replication_batches_dispatched,
                    s.replication_reliable_packets_sent,
                    s.replication_unreliable_packets_sent,
                    s.replication_wire_bytes_sent,
                    s.reliable_packets_acked,
                    s.reliable_unacked_inflight,
                    s.reliable_overflow_drops,
                    s.reliable_retry_exhausted_drops,
                    s.replication_tick_us_total,
                    s.replication_dispatch_us_total,
                    s.transport_encrypt_us_total,
                    s.transport_udp_send_us_total,
                    s.persistence_us_total,
                )
            });
            match text_opt {
                Some(text) => {
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/plain; version=0.0.4\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
                        text.len()
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(text.as_bytes());
                    let _ = stream.flush();
                }
                None => {
                    let _ = write_http_response(
                        stream,
                        "500 Internal Server Error",
                        "",
                        br#"{"error":"metrics_unavailable"}"#,
                    );
                }
            }
        }
        _ => {
            let _ = write_http_response(
                stream,
                "404 Not Found",
                "",
                br#"{"error":"not_found"}"#,
            );
        }
    }
}

fn write_http_response(
    stream: &mut TcpStream,
    status: &str,
    extra_headers: &str,
    body: &[u8],
) -> io::Result<()> {
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nCache-Control: no-store\r\n{extra_headers}Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}
