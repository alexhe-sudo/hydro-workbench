//! Phase 0C1 end-to-end acceptance tests for the standalone `hydro-server` service.
//!
//! Every scenario drives real `hydro-worker.exe` processes and, for the CLI/process-level
//! checks, the real `hydro-server.exe` binary. In-process scenarios call `start_server`
//! from a multi-threaded Tokio runtime and talk to the Axum control plane over raw
//! HTTP/1.1 sockets (no extra HTTP client dependencies).
#![cfg(windows)]

use hydro_domain::{
    catalog::{K9, PipeCatalog},
    cost::PriceBook,
    facts::{ExecutionStatus, Metric},
    output_plan::{ElementSelection, OutputMode, OutputPlan, RetentionPolicy},
    patch::{ElementSelector, PatchOperation, PatchPlan},
    rules::{RuleSet, ScenarioType},
    units::DurationSeconds,
};
use hydro_host::{
    application::{RunOptions, RunResult, WorkspaceService},
    recovery::RecoveryReport,
    retention::{RetentionConfig, RetentionReport},
    server::{
        EventsPage, PROTOCOL_VERSION, ServerConfig, ServerDescriptor, ServerError, StatusSnapshot,
        start_server,
    },
    storage::{RUN_STATUS_RUNNING, RunRecord, WorkspaceStore},
};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Fixtures, workspace roots and small helpers
// ---------------------------------------------------------------------------

fn worker_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_hydro-worker"))
}

fn server_exe() -> PathBuf {
    if let Some(dir) = worker_exe().parent() {
        let sibling = dir.join("hydro-server.exe");
        if sibling.is_file() {
            return sibling;
        }
    }
    let target = repo_root().join("target");
    for profile in ["debug", "release"] {
        let candidate = target.join(profile).join("hydro-server.exe");
        if candidate.is_file() {
            return candidate;
        }
    }
    panic!(
        "hydro-server.exe was not found next to hydro-worker.exe or under target/; \
         build it first with `cargo build --offline -p hydro-host --bin hydro-server`"
    );
}

fn repo_root() -> PathBuf {
    fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap()
}

fn fixture(relative: &str) -> PathBuf {
    repo_root().join("fixtures").join(relative)
}

fn load_ruleset() -> RuleSet {
    RuleSet::from_json_str(
        &fs::read_to_string(repo_root().join("templates/rules/cn-gb-baseline.json")).unwrap(),
    )
    .unwrap()
}

fn load_price_book() -> PriceBook {
    PriceBook::from_json_str(
        &fs::read_to_string(repo_root().join("templates/rules/price-book-sample.json")).unwrap(),
    )
    .unwrap()
}

struct Root(PathBuf);

impl Root {
    fn new(case: &str) -> Self {
        let path = worker_exe()
            .parent()
            .unwrap()
            .join(format!("e2e-0c1-{case}-{}", std::process::id()));
        if path.exists() {
            let _ = fs::remove_dir_all(&path);
        }
        fs::create_dir_all(&path).unwrap();
        assert!(
            path.to_string_lossy().is_ascii(),
            "test workspace must be ASCII: {}",
            path.display()
        );
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn server_config(root: &Root) -> ServerConfig {
    ServerConfig {
        workspace_root: root.path().to_path_buf(),
        worker_path: worker_exe(),
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        allow_lan: false,
        max_concurrency: 2,
        retention: RetentionConfig::default(),
    }
}

fn epanet_plan(retention: RetentionPolicy) -> OutputPlan {
    OutputPlan {
        mode: OutputMode::Diagnostic,
        retention,
        metrics: vec![
            Metric::Pressure,
            Metric::Velocity,
            Metric::RequiredDemand,
            Metric::DeliveredCustomerDemand,
            Metric::EmitterFlow,
            Metric::DemandDeficit,
        ],
        selection: ElementSelection::All,
        report_interval: DurationSeconds(3600.0),
        preserve_raw_output: true,
    }
}

async fn solve(
    service: &Arc<WorkspaceService>,
    scenario_id: &str,
    options: RunOptions,
    ruleset: RuleSet,
) -> RunResult {
    let service = Arc::clone(service);
    let scenario_id = scenario_id.to_owned();
    tokio::task::spawn_blocking(move || {
        let catalog = PipeCatalog::default();
        let price_book = load_price_book();
        service
            .run_scenario(&scenario_id, &options, &ruleset, &price_book, &catalog)
            .unwrap_or_else(|error| panic!("run_scenario failed: {error}"))
    })
    .await
    .expect("scenario task panicked")
}

fn stored_run(service: &WorkspaceService, scenario_id: &str, run_id: &str) -> RunRecord {
    service
        .list_runs_by_scenario(scenario_id)
        .unwrap()
        .into_iter()
        .find(|run| run.run_id == run_id)
        .unwrap_or_else(|| panic!("run {run_id} not found in scenario {scenario_id}"))
}

fn event_payloads(
    service: &WorkspaceService,
    run_id: &str,
    event_type: &str,
) -> Vec<serde_json::Value> {
    service
        .list_events_after_filtered(0, None, 10_000)
        .unwrap()
        .into_iter()
        .filter(|event| event.run_id.as_deref() == Some(run_id) && event.event_type == event_type)
        .map(|event| serde_json::from_str(&event.payload_json).unwrap())
        .collect()
}

// ---------------------------------------------------------------------------
// Raw HTTP/1.1 client (sync) and SSE reader
// ---------------------------------------------------------------------------

struct HttpResponse {
    status: u16,
    #[allow(dead_code)]
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl HttpResponse {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    fn json<T: serde::de::DeserializeOwned>(&self) -> T {
        serde_json::from_slice(&self.body).unwrap_or_else(|error| {
            panic!(
                "invalid JSON response (status {}): {error}: {}",
                self.status,
                self.text()
            )
        })
    }
}

fn decode_chunked(data: &[u8]) -> Vec<u8> {
    let mut output = Vec::new();
    let mut rest = data;
    while let Some(position) = rest.windows(2).position(|window| window == b"\r\n") {
        let size_text = std::str::from_utf8(&rest[..position])
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .trim();
        let Ok(size) = usize::from_str_radix(size_text, 16) else {
            break;
        };
        rest = &rest[position + 2..];
        if size == 0 {
            break;
        }
        if rest.len() < size {
            break;
        }
        output.extend_from_slice(&rest[..size]);
        rest = &rest[size..];
        if rest.starts_with(b"\r\n") {
            rest = &rest[2..];
        }
    }
    output
}

fn parse_http_response(raw: &[u8]) -> HttpResponse {
    let Some(header_end) = raw.windows(4).position(|window| window == b"\r\n\r\n") else {
        panic!(
            "malformed HTTP response: {:?}",
            String::from_utf8_lossy(raw)
        );
    };
    let head = String::from_utf8_lossy(&raw[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let status_line = lines.next().expect("status line");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .expect("status code")
        .parse()
        .expect("numeric status code");
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }
    let raw_body = &raw[header_end + 4..];
    let body = if headers
        .get("transfer-encoding")
        .is_some_and(|value| value.to_ascii_lowercase().contains("chunked"))
    {
        decode_chunked(raw_body)
    } else {
        raw_body.to_vec()
    };
    HttpResponse {
        status,
        headers,
        body,
    }
}

fn http_request(addr: SocketAddr, method: &str, path: &str, token: Option<&str>) -> HttpResponse {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(10))
        .unwrap_or_else(|error| panic!("connect {addr} failed: {error}"));
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let mut request = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
    if let Some(token) = token {
        request.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    if method == "POST" {
        request.push_str("Content-Length: 0\r\n");
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    parse_http_response(&raw)
}

#[derive(Debug, Clone, Default)]
struct SseEvent {
    id: Option<String>,
    event: Option<String>,
    data: Option<String>,
}

impl SseEvent {
    fn json(&self) -> serde_json::Value {
        serde_json::from_str(self.data.as_deref().expect("SSE event without data"))
            .expect("SSE data must be valid JSON")
    }
}

struct SseClient {
    reader: BufReader<TcpStream>,
    chunked: bool,
    pending: Vec<u8>,
    eof: bool,
    current: SseEvent,
}

impl SseClient {
    fn connect(addr: SocketAddr, path: &str, token: &str) -> Self {
        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(10))
            .unwrap_or_else(|error| panic!("SSE connect {addr} failed: {error}"));
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nAccept: text/event-stream\r\n\r\n"
        );
        (&stream).write_all(request.as_bytes()).unwrap();
        let mut reader = BufReader::new(stream);
        let mut status_line = String::new();
        reader.read_line(&mut status_line).unwrap();
        assert!(
            status_line.contains(" 200 "),
            "SSE connect {path} failed: {}",
            status_line.trim()
        );
        let mut chunked = false;
        loop {
            let mut line = String::new();
            let read = reader.read_line(&mut line).unwrap();
            assert!(read > 0, "unexpected EOF in SSE response headers");
            if line == "\r\n" || line == "\n" {
                break;
            }
            let lower = line.to_ascii_lowercase();
            if lower.starts_with("transfer-encoding:") && lower.contains("chunked") {
                chunked = true;
            }
        }
        Self {
            reader,
            chunked,
            pending: Vec::new(),
            eof: false,
            current: SseEvent::default(),
        }
    }

    fn fill_chunk(&mut self) -> bool {
        loop {
            let mut size_line = String::new();
            let read = self
                .reader
                .read_line(&mut size_line)
                .unwrap_or_else(|error| panic!("SSE chunk size read failed: {error}"));
            if read == 0 {
                self.eof = true;
                return false;
            }
            let hex = size_line.trim().split(';').next().unwrap_or("").trim();
            let Ok(size) = usize::from_str_radix(hex, 16) else {
                continue;
            };
            if size == 0 {
                loop {
                    let mut trailer = String::new();
                    match self.reader.read_line(&mut trailer) {
                        Ok(0) => break,
                        Ok(_) if trailer == "\r\n" || trailer == "\n" => break,
                        Ok(_) => {}
                        Err(_) => break,
                    }
                }
                self.eof = true;
                return false;
            }
            let mut chunk = vec![0u8; size];
            self.reader
                .read_exact(&mut chunk)
                .unwrap_or_else(|error| panic!("SSE chunk body read failed: {error}"));
            let mut terminator = [0u8; 2];
            self.reader
                .read_exact(&mut terminator)
                .unwrap_or_else(|error| panic!("SSE chunk terminator read failed: {error}"));
            self.pending.extend_from_slice(&chunk);
            return true;
        }
    }

    fn next_line(&mut self) -> Option<String> {
        if self.chunked {
            loop {
                if let Some(position) = self.pending.iter().position(|byte| *byte == b'\n') {
                    let mut line: Vec<u8> = self.pending.drain(..=position).collect();
                    line.pop();
                    if line.last() == Some(&b'\r') {
                        line.pop();
                    }
                    return Some(String::from_utf8_lossy(&line).into_owned());
                }
                if self.eof || !self.fill_chunk() {
                    return None;
                }
            }
        }
        let mut line = String::new();
        let read = self
            .reader
            .read_line(&mut line)
            .unwrap_or_else(|error| panic!("SSE read failed: {error}"));
        if read == 0 {
            self.eof = true;
            return None;
        }
        while line.ends_with('\n') || line.ends_with('\r') {
            line.pop();
        }
        Some(line)
    }

    fn next_event(&mut self) -> Option<SseEvent> {
        loop {
            let line = self.next_line()?;
            if line.is_empty() {
                if self.current.id.is_some()
                    || self.current.event.is_some()
                    || self.current.data.is_some()
                {
                    return Some(std::mem::take(&mut self.current));
                }
                continue;
            }
            if line.starts_with(':') {
                continue;
            }
            if let Some(rest) = line.strip_prefix("id:") {
                self.current.id = Some(rest.trim().to_owned());
            } else if let Some(rest) = line.strip_prefix("event:") {
                self.current.event = Some(rest.trim().to_owned());
            } else if let Some(rest) = line.strip_prefix("data:") {
                let value = rest.strip_prefix(' ').unwrap_or(rest);
                match &mut self.current.data {
                    Some(existing) => {
                        existing.push('\n');
                        existing.push_str(value);
                    }
                    None => self.current.data = Some(value.to_owned()),
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Child-process helpers for hydro-server.exe
// ---------------------------------------------------------------------------

fn wait_child_exit(child: &mut Child, timeout: Duration, label: &str) -> std::process::ExitStatus {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait().expect("try_wait") {
            Some(status) => return status,
            None => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("{label} did not exit within {timeout:?}");
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }
}

fn collect_child_output(child: &mut Child) -> (String, String) {
    let mut stdout = String::new();
    let mut stderr = String::new();
    if let Some(pipe) = child.stdout.take() {
        let _ = BufReader::new(pipe).read_to_string(&mut stdout);
    }
    if let Some(pipe) = child.stderr.take() {
        let _ = BufReader::new(pipe).read_to_string(&mut stderr);
    }
    (stdout, stderr)
}

fn wait_for_descriptor(workspace: &Path, timeout: Duration) -> ServerDescriptor {
    let path = workspace.join("server.json");
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(text) = fs::read_to_string(&path)
            && let Ok(descriptor) = serde_json::from_str::<ServerDescriptor>(&text)
        {
            return descriptor;
        }
        assert!(
            Instant::now() < deadline,
            "server.json was not written within {timeout:?}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn spawn_server_expect_exit(
    workspace: &Path,
    extra_args: &[&str],
) -> (std::process::ExitStatus, String, String) {
    let mut child = Command::new(server_exe())
        .arg("--workspace")
        .arg(workspace)
        .arg("--worker")
        .arg(worker_exe())
        .args(extra_args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn hydro-server.exe");
    let status = wait_child_exit(&mut child, Duration::from_secs(20), "hydro-server.exe");
    let (stdout, stderr) = collect_child_output(&mut child);
    (status, stdout, stderr)
}

// ---------------------------------------------------------------------------
// 1. Single-writer lock, token auth, LAN guard and graceful shutdown
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn single_writer_lock_auth_lan_guard_and_graceful_shutdown() {
    let root = Root::new("single-writer");
    let config = server_config(&root);
    let running = start_server(config.clone())
        .await
        .expect("in-process server must start");
    let addr = running.local_addr();
    let token = running.token().to_owned();
    assert!(addr.ip().is_loopback());
    assert_ne!(addr.port(), 0);

    // Descriptor and token files exist with the exact documented shape.
    let descriptor_text = fs::read_to_string(root.path().join("server.json")).unwrap();
    let descriptor: ServerDescriptor = serde_json::from_str(&descriptor_text).unwrap();
    assert_eq!(descriptor.pid, std::process::id());
    assert_eq!(descriptor.listen_addr, addr.to_string());
    assert_eq!(descriptor.protocol_version, PROTOCOL_VERSION);
    assert_eq!(descriptor.token_file, "server.token");
    assert_eq!(
        PathBuf::from(&descriptor.workspace_root),
        fs::canonicalize(root.path()).unwrap()
    );
    assert!(descriptor.started_at > 0);
    assert!(
        !descriptor_text.contains(&token),
        "descriptor must not leak the token"
    );

    let token_text = fs::read_to_string(root.path().join("server.token")).unwrap();
    assert_eq!(token_text, token);
    assert_eq!(
        token.len(),
        64,
        "bearer token must be 32 random bytes as hex"
    );
    assert!(
        token
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "token must be lowercase hex: {token}"
    );
    assert!(root.path().join("server.lock").is_file());

    // /health is public and never exposes the token.
    let health = http_request(addr, "GET", "/health", None);
    assert_eq!(health.status, 200);
    let health_json: serde_json::Value = health.json();
    assert_eq!(health_json["ok"], true);
    assert_eq!(health_json["service"], "hydro-server");
    assert_eq!(health_json["version"], hydro_host::VERSION);
    assert_eq!(health_json["protocol_version"], PROTOCOL_VERSION);
    assert!(!health.text().contains(&token));

    // Every /api/v1 route requires the Bearer token.
    for path in [
        "/api/v1/status",
        "/api/v1/events",
        "/api/v1/events/stream",
        "/api/v1/unknown",
    ] {
        let response = http_request(addr, "GET", path, None);
        assert_eq!(response.status, 401, "GET {path} without token must be 401");
    }
    for path in [
        "/api/v1/recovery",
        "/api/v1/retention/enforce",
        "/api/v1/shutdown",
    ] {
        let response = http_request(addr, "POST", path, None);
        assert_eq!(
            response.status, 401,
            "POST {path} without token must be 401"
        );
    }
    assert_eq!(
        http_request(addr, "GET", "/api/v1/status", Some("wrong-token")).status,
        401
    );
    assert_eq!(
        http_request(
            addr,
            "GET",
            "/api/v1/status",
            Some(&"0".repeat(token.len() - 1))
        )
        .status,
        401
    );

    // Correct token returns the full status snapshot.
    let status: StatusSnapshot = http_request(addr, "GET", "/api/v1/status", Some(&token)).json();
    assert_eq!(status.pid, std::process::id());
    assert_eq!(status.version, hydro_host::VERSION);
    assert_eq!(status.protocol_version, PROTOCOL_VERSION);
    assert_eq!(
        status.workspace_root,
        fs::canonicalize(root.path()).unwrap().to_string_lossy()
    );
    assert!(status.worker_ready);
    assert_eq!(status.latest_event_id, 0);
    assert_eq!(status.active_tasks, 0);
    assert_eq!(status.max_concurrency, 2);
    assert_eq!(status.startup_recovery, RecoveryReport::default());
    assert!(status.started_at > 0);

    // Second in-process start on the same workspace is rejected by the OS lock.
    match start_server(config.clone()).await {
        Err(ServerError::AlreadyRunning(path)) => {
            assert_eq!(path.file_name().unwrap(), "server.lock");
        }
        other => panic!(
            "expected AlreadyRunning for a second writer, got {:?}",
            other.err().map(|error| error.to_string())
        ),
    }
    assert_eq!(
        fs::read_to_string(root.path().join("server.token")).unwrap(),
        token,
        "rejected second writer must not clobber the token"
    );
    assert_eq!(
        fs::read_to_string(root.path().join("server.json")).unwrap(),
        descriptor_text,
        "rejected second writer must not clobber the descriptor"
    );

    // LAN guard: non-loopback bind without allow_lan is rejected before touching the lock.
    let forbidden_addr: SocketAddr = "0.0.0.0:0".parse().unwrap();
    match start_server(ServerConfig {
        bind_addr: forbidden_addr,
        allow_lan: false,
        ..config.clone()
    })
    .await
    {
        Err(ServerError::BindForbidden(addr)) => assert_eq!(addr, forbidden_addr),
        other => panic!(
            "expected BindForbidden, got {:?}",
            other.err().map(|error| error.to_string())
        ),
    }
    // Invalid max_concurrency is rejected.
    match start_server(ServerConfig {
        max_concurrency: 0,
        ..config.clone()
    })
    .await
    {
        Err(ServerError::InvalidConfig(message)) => assert!(message.contains("max_concurrency")),
        other => panic!(
            "expected InvalidConfig, got {:?}",
            other.err().map(|error| error.to_string())
        ),
    }
    // allow_lan=true genuinely permits a non-loopback bind.
    let lan_root = Root::new("lan-ok");
    let lan_running = start_server(ServerConfig {
        workspace_root: lan_root.path().to_path_buf(),
        worker_path: worker_exe(),
        bind_addr: forbidden_addr,
        allow_lan: true,
        max_concurrency: 1,
        retention: RetentionConfig::default(),
    })
    .await
    .expect("allow_lan must permit 0.0.0.0 bind");
    assert_eq!(lan_running.local_addr().ip().to_string(), "0.0.0.0");
    lan_running.trigger_shutdown();
    lan_running.wait().await;

    // Unauthenticated shutdown never stops the server.
    assert_eq!(
        http_request(addr, "POST", "/api/v1/shutdown", None).status,
        401
    );
    assert_eq!(http_request(addr, "GET", "/health", None).status, 200);

    // Authenticated shutdown is graceful and cleans up runtime files.
    let shutdown = http_request(addr, "POST", "/api/v1/shutdown", Some(&token));
    assert_eq!(shutdown.status, 202);
    let shutdown_json: serde_json::Value = shutdown.json();
    assert_eq!(shutdown_json["shutting_down"], true);
    running.wait().await;

    assert!(
        !root.path().join("server.json").exists(),
        "server.json must be removed"
    );
    assert!(
        !root.path().join("server.token").exists(),
        "server.token must be removed"
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok() {
        assert!(
            Instant::now() < deadline,
            "server still accepting TCP connections after graceful shutdown"
        );
        std::thread::sleep(Duration::from_millis(25));
    }

    // Lock was released: the same workspace can be served again.
    let restarted = start_server(config.clone())
        .await
        .expect("workspace must be restartable after graceful shutdown");
    assert_eq!(
        http_request(restarted.local_addr(), "GET", "/health", None).status,
        200
    );
    restarted.trigger_shutdown();
    restarted.wait().await;

    // ---- Process-level checks with the real hydro-server.exe binary ----
    let help = Command::new(server_exe()).arg("--help").output().unwrap();
    assert!(help.status.success(), "--help must exit 0");
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(help_text.contains("--workspace"));
    assert!(help_text.contains("--allow-lan"));

    let proc_root = Root::new("proc-server");
    let mut child = Command::new(server_exe())
        .arg("--workspace")
        .arg(proc_root.path())
        .arg("--worker")
        .arg(worker_exe())
        .args(["--bind", "127.0.0.1:0", "--max-concurrency", "3"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn hydro-server.exe");
    let proc_descriptor = wait_for_descriptor(proc_root.path(), Duration::from_secs(20));
    let proc_addr: SocketAddr = proc_descriptor.listen_addr.parse().unwrap();
    let proc_token =
        fs::read_to_string(proc_root.path().join(&proc_descriptor.token_file)).unwrap();
    assert_eq!(proc_token.len(), 64);
    assert_eq!(proc_descriptor.pid, child.id());
    assert_eq!(proc_descriptor.protocol_version, PROTOCOL_VERSION);
    assert_eq!(
        PathBuf::from(&proc_descriptor.workspace_root),
        fs::canonicalize(proc_root.path()).unwrap()
    );

    let health = http_request(proc_addr, "GET", "/health", None);
    assert_eq!(health.status, 200);
    assert!(!health.text().contains(&proc_token));
    assert_eq!(
        http_request(proc_addr, "GET", "/api/v1/status", None).status,
        401
    );
    let proc_status: StatusSnapshot =
        http_request(proc_addr, "GET", "/api/v1/status", Some(&proc_token)).json();
    assert_eq!(proc_status.pid, child.id());
    assert!(proc_status.worker_ready);
    assert_eq!(proc_status.max_concurrency, 3);

    // A second hydro-server.exe on the same workspace is hard-blocked by the lock.
    let (second_status, _, second_stderr) = spawn_server_expect_exit(
        proc_root.path(),
        &["--bind", "127.0.0.1:0", "--max-concurrency", "3"],
    );
    assert!(
        !second_status.success(),
        "second hydro-server.exe must fail"
    );
    let second_lower = second_stderr.to_lowercase();
    assert!(
        second_lower.contains("already") && second_lower.contains("running"),
        "second process stderr must explain the lock: {second_stderr}"
    );
    assert_eq!(
        fs::read_to_string(proc_root.path().join(&proc_descriptor.token_file)).unwrap(),
        proc_token,
        "rejected process must not clobber server.token"
    );
    assert_eq!(http_request(proc_addr, "GET", "/health", None).status, 200);

    // Process-level LAN guard.
    let lan_guard_root = Root::new("proc-lan-guard");
    let (lan_status, _, lan_stderr) =
        spawn_server_expect_exit(lan_guard_root.path(), &["--bind", "0.0.0.0:0"]);
    assert!(
        !lan_status.success(),
        "non-loopback bind without --allow-lan must fail"
    );
    let lan_lower = lan_stderr.to_lowercase();
    assert!(
        lan_lower.contains("non-loopback") || lan_lower.contains("allow-lan"),
        "LAN guard stderr must mention the loopback guard: {lan_stderr}"
    );
    assert!(!lan_guard_root.path().join("server.json").exists());
    assert!(!lan_guard_root.path().join("server.token").exists());

    // Process-level graceful shutdown via API; logs must never contain the token.
    let proc_shutdown = http_request(proc_addr, "POST", "/api/v1/shutdown", Some(&proc_token));
    assert_eq!(proc_shutdown.status, 202);
    let exit = wait_child_exit(&mut child, Duration::from_secs(20), "hydro-server.exe");
    assert!(exit.success(), "hydro-server.exe exit status: {exit:?}");
    let (stdout, stderr) = collect_child_output(&mut child);
    assert!(stdout.contains("listen_addr="), "startup log: {stdout}");
    assert!(stdout.contains(&proc_descriptor.listen_addr));
    assert!(stdout.contains("recovered_runs=0"));
    assert!(
        !stdout.contains(&proc_token),
        "stdout must never print the token"
    );
    assert!(
        !stderr.contains(&proc_token),
        "stderr must never print the token"
    );
    assert!(!proc_root.path().join("server.json").exists());
    assert!(!proc_root.path().join("server.token").exists());
}

// ---------------------------------------------------------------------------
// 2. Crash recovery: zombie running row, staging dirs, orphan runs, temp blobs
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn crash_recovery_reclaims_zombie_running_and_orphans() {
    let root = Root::new("recovery");
    let ruleset = load_ruleset();
    let price_book = load_price_book();
    let catalog = PipeCatalog::default();

    // Seed a real workspace with one valid successful run (default R1 plan keeps raw output).
    let (project, scenario, valid_run_id, valid_run_dir) = {
        let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
        let (project, scenario) = service
            .create_project_from_inp(
                "recovery-seed",
                &fixture("0a2/Net1.inp"),
                ScenarioType::Normal,
                "",
            )
            .unwrap();
        let result = service
            .run_scenario(
                &scenario.scenario_id,
                &RunOptions::default(),
                &ruleset,
                &price_book,
                &catalog,
            )
            .unwrap();
        assert_eq!(
            result.run.status, "success",
            "seed run failed: {:?}",
            result.run.error_message
        );
        let dir = PathBuf::from(result.run.artifact_dir.clone().expect("artifact dir"));
        assert!(dir.join("facts.json").is_file());
        assert!(dir.join("model.out").is_file());
        (project, scenario, result.run.run_id, dir)
    };

    // Inject a zombie `running` row that no live worker owns.
    let zombie_id = "run-zombie-0c1";
    {
        let store = WorkspaceStore::open(root.path()).unwrap();
        let zombie = RunRecord {
            run_id: zombie_id.to_owned(),
            scenario_id: scenario.scenario_id.clone(),
            simulation_key: None,
            status: RUN_STATUS_RUNNING.to_owned(),
            engine_tag: None,
            output_plan_json: None,
            manifest_json: None,
            facts_path: None,
            artifact_dir: None,
            evaluation_json: None,
            cost_estimate_json: None,
            started_at: 1,
            finished_at: None,
            error_message: None,
            pre_solve_key: None,
            evaluation_cache_key: None,
            retention_policy: None,
            raw_output_pruned_at: None,
            cache_hit_source_run_id: None,
        };
        store.insert_run(&zombie).unwrap();
    }

    // Inject abandoned filesystem artifacts.
    let runs_dir = root.path().join("runs");
    let staging_contents = b"staging leftovers";
    let staging_dir = runs_dir.join("input-dead");
    fs::create_dir_all(&staging_dir).unwrap();
    fs::write(staging_dir.join("partial.inp"), staging_contents).unwrap();
    let orphan_dir = runs_dir.join("Epanet-orphan");
    fs::create_dir_all(&orphan_dir).unwrap();
    fs::write(orphan_dir.join("model.out"), vec![7u8; 4096]).unwrap();
    let temp_blob = root.path().join("blobs").join(".tmp.1");
    fs::write(&temp_blob, vec![9u8; 128]).unwrap();

    let running = start_server(server_config(&root))
        .await
        .expect("server must recover the dirty workspace and start");
    let addr = running.local_addr();
    let token = running.token().to_owned();
    let service = running.service();

    let report = running.startup_recovery();
    assert_eq!(report.recovered_runs, vec![zombie_id.to_owned()]);
    assert_eq!(report.removed_staging_dirs, vec!["input-dead".to_owned()]);
    assert_eq!(
        report.removed_orphan_run_dirs,
        vec!["Epanet-orphan".to_owned()]
    );
    assert_eq!(report.removed_temp_blobs, vec![".tmp.1".to_owned()]);
    assert_eq!(
        report.reclaimed_bytes,
        staging_contents.len() as u64 + 4096 + 128,
        "reclaimed bytes must account for staging dir, orphan run and temp blob only"
    );

    assert!(!staging_dir.exists(), "staging dir must be removed");
    assert!(!orphan_dir.exists(), "orphan run dir must be removed");
    assert!(!temp_blob.exists(), "temp blob must be removed");
    assert!(valid_run_dir.is_dir(), "valid run directory must be intact");
    assert!(valid_run_dir.join("model.out").is_file());
    let facts_bytes = fs::read(valid_run_dir.join("facts.json")).unwrap();
    let facts_json: serde_json::Value =
        serde_json::from_slice(&facts_bytes).expect("valid run facts.json must stay readable");
    assert!(facts_json.is_object());

    let runs = service
        .list_runs_by_scenario(&scenario.scenario_id)
        .unwrap();
    let zombie = runs.iter().find(|run| run.run_id == zombie_id).unwrap();
    assert_eq!(zombie.status, "failed");
    assert!(zombie.finished_at.is_some());
    assert!(
        zombie
            .error_message
            .as_deref()
            .is_some_and(|message| message.contains("interrupted")),
        "zombie error message: {:?}",
        zombie.error_message
    );
    let valid = runs.iter().find(|run| run.run_id == valid_run_id).unwrap();
    assert_eq!(
        valid.status, "success",
        "valid run must not be recovered as zombie"
    );
    assert!(valid.raw_output_pruned_at.is_none());

    // run.recovered event is persisted and visible through the HTTP events API.
    let page: EventsPage = http_request(
        addr,
        "GET",
        &format!(
            "/api/v1/events?after_event_id=0&project_id={}&limit=1000",
            project.project_id
        ),
        Some(&token),
    )
    .json();
    let recovered = page
        .events
        .iter()
        .find(|event| event.event_type == "run.recovered")
        .expect("run.recovered event must be persisted");
    assert_eq!(recovered.run_id.as_deref(), Some(zombie_id));
    assert_eq!(
        recovered.scenario_id.as_deref(),
        Some(scenario.scenario_id.as_str())
    );
    let payload: serde_json::Value = serde_json::from_str(&recovered.payload_json).unwrap();
    assert_eq!(payload["run_id"], zombie_id);
    assert_eq!(payload["previous_status"], "running");
    assert_eq!(payload["status"], "failed");
    assert_eq!(payload["reason"], "crash_recovery");
    assert!(
        page.events
            .iter()
            .filter(|event| event.event_type == "run.recovered")
            .count()
            == 1,
        "exactly one zombie run must be recovered"
    );
    assert!(!page.events.iter().any(|event| event.run_id.as_deref()
        == Some(valid_run_id.as_str())
        && event.event_type == "run.recovered"));

    let status: StatusSnapshot = http_request(addr, "GET", "/api/v1/status", Some(&token)).json();
    assert_eq!(status.startup_recovery, report);
    assert_eq!(status.latest_event_id, page.latest_event_id);

    // POST /api/v1/recovery on a clean workspace is a no-op.
    let recovery: RecoveryReport =
        http_request(addr, "POST", "/api/v1/recovery", Some(&token)).json();
    assert_eq!(recovery, RecoveryReport::default());

    running.wait().await;
}

// ---------------------------------------------------------------------------
// 3. Lossless SSE, cursor replay, filters, live delivery and broadcast lag
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sse_and_cursor_replay_deliver_monotonic_events_without_loss() {
    let root = Root::new("sse");
    let running = start_server(server_config(&root)).await.unwrap();
    let addr = running.local_addr();
    let token = running.token().to_owned();
    let service = running.service();

    let (project, scenario) = service
        .create_project_from_inp("sse", &fixture("0a2/Net1.inp"), ScenarioType::Normal, "")
        .unwrap();
    let project_id = project.project_id.clone();

    // 1. Initial SSE connection receives the already-persisted project.created event.
    let mut sse1 = SseClient::connect(addr, "/api/v1/events/stream?after_event_id=0", &token);
    let first = sse1.next_event().expect("initial SSE event");
    assert_eq!(first.id.as_deref(), Some("1"));
    assert_eq!(first.event.as_deref(), Some("project.created"));
    let first_json = first.json();
    assert_eq!(first_json["event_id"], 1);
    assert_eq!(first_json["project_id"], project_id.as_str());
    let first_id: i64 = first.id.as_deref().unwrap().parse().unwrap();
    drop(sse1); // Disconnect while the workspace is idle.

    // 2. While disconnected: branch the scenario and execute a real worker solve.
    let catalog = PipeCatalog::default();
    let ruleset = load_ruleset();
    let price_book = load_price_book();
    let patch_plan = PatchPlan {
        operations: vec![PatchOperation::UpgradeDiameter {
            selector: ElementSelector::ByIds(vec!["10".to_owned()]),
            series: K9.into(),
            step: 1,
            use_inner_diameter: false,
            update_roughness: false,
        }],
    };
    let preview = service
        .preview_scenario_patch(
            &scenario.scenario_id,
            &patch_plan,
            &catalog,
            Some(K9),
            &price_book,
        )
        .unwrap();
    let child = service
        .branch_scenario(
            &scenario.scenario_id,
            "0C1 SSE branch",
            ScenarioType::Normal,
            &patch_plan,
            &preview.preview,
            &catalog,
            "",
        )
        .unwrap();
    let run_result = solve(
        &service,
        &child.scenario_id,
        RunOptions::default(),
        ruleset.clone(),
    )
    .await;
    assert_eq!(
        run_result.run.status, "success",
        "branch solve failed: {:?}",
        run_result.run.error_message
    );

    let latest_after_disconnect = service.latest_event_id().unwrap();
    assert!(latest_after_disconnect > first_id);
    let expected_count = usize::try_from(latest_after_disconnect - first_id).unwrap();
    assert!(
        expected_count >= 3,
        "disconnected period must emit scenario.branched + run.started + run.finished, got {expected_count}"
    );

    // 3. REST cursor replay with limit=1 walks every missed event exactly once.
    let mut rest_ids = Vec::new();
    let mut cursor = first_id;
    loop {
        let page: EventsPage = http_request(
            addr,
            "GET",
            &format!("/api/v1/events?after_event_id={cursor}&limit=1"),
            Some(&token),
        )
        .json();
        assert_eq!(page.latest_event_id, latest_after_disconnect);
        if page.events.is_empty() {
            assert!(!page.has_more);
            break;
        }
        assert_eq!(page.events.len(), 1);
        let event_id = page.events[0].event_id;
        assert!(
            event_id > cursor,
            "replayed event ids must strictly increase"
        );
        rest_ids.push(event_id);
        cursor = event_id;
        if !page.has_more {
            break;
        }
    }
    let expected_ids: Vec<i64> = ((first_id + 1)..=latest_after_disconnect).collect();
    assert_eq!(
        rest_ids, expected_ids,
        "cursor replay must be lossless, duplicate-free and contiguous"
    );
    assert_eq!(rest_ids.len(), expected_count);

    // Full replay payload sanity: branch + run events with cached=false.
    let full_page: EventsPage = http_request(
        addr,
        "GET",
        &format!("/api/v1/events?after_event_id={first_id}&project_id=&limit=99999"),
        Some(&token),
    )
    .json();
    assert_eq!(
        full_page.events.len(),
        expected_count,
        "limit must clamp to 1000 but cover this backlog"
    );
    assert!(!full_page.has_more);
    assert_eq!(full_page.latest_event_id, latest_after_disconnect);
    let types: Vec<&str> = full_page
        .events
        .iter()
        .map(|event| event.event_type.as_str())
        .collect();
    assert!(types.contains(&"scenario.branched"), "types: {types:?}");
    assert!(types.contains(&"run.started"), "types: {types:?}");
    assert!(types.contains(&"run.finished"), "types: {types:?}");
    let finished = full_page
        .events
        .iter()
        .find(|event| event.event_type == "run.finished")
        .expect("run.finished event");
    let finished_payload: serde_json::Value = serde_json::from_str(&finished.payload_json).unwrap();
    assert_eq!(finished_payload["status"], "success");
    assert_eq!(finished_payload["cached"], false);
    assert_eq!(finished_payload["scenario_id"], child.scenario_id.as_str());

    // Limit clamping: limit=0 behaves as 1; limit=2 reports has_more while more remain.
    let zero_limit: EventsPage = http_request(
        addr,
        "GET",
        &format!("/api/v1/events?after_event_id={first_id}&limit=0"),
        Some(&token),
    )
    .json();
    assert_eq!(zero_limit.events.len(), 1);
    assert_eq!(zero_limit.events[0].event_id, first_id + 1);
    assert_eq!(zero_limit.has_more, expected_count > 1);
    let two_limit: EventsPage = http_request(
        addr,
        "GET",
        &format!("/api/v1/events?after_event_id={first_id}&limit=2"),
        Some(&token),
    )
    .json();
    assert_eq!(two_limit.events.len(), 2);
    assert_eq!(two_limit.has_more, expected_count > 2);
    let filtered_empty: EventsPage = http_request(
        addr,
        "GET",
        "/api/v1/events?after_event_id=0&project_id=no-such-project&limit=50",
        Some(&token),
    )
    .json();
    assert!(filtered_empty.events.is_empty());
    assert!(!filtered_empty.has_more);
    assert_eq!(filtered_empty.latest_event_id, latest_after_disconnect);

    // 4. Reconnect SSE with the last seen event_id: identical replay, strict monotonic ids.
    let mut sse2 = SseClient::connect(
        addr,
        &format!("/api/v1/events/stream?after_event_id={first_id}"),
        &token,
    );
    let mut sse_ids = Vec::new();
    let mut sse_types = Vec::new();
    for _ in 0..expected_count {
        let event = sse2.next_event().expect("replayed SSE event");
        let id: i64 = event.id.as_deref().expect("SSE id").parse().unwrap();
        let data = event.json();
        assert_eq!(
            data["event_id"], id,
            "SSE id field must equal payload event_id"
        );
        assert_eq!(
            event.event.as_deref(),
            Some(data["event_type"].as_str().unwrap()),
            "SSE event field must equal payload event_type"
        );
        assert_eq!(data["project_id"], project_id.as_str());
        assert!(data["payload_json"].as_str().is_some());
        sse_ids.push(id);
        sse_types.push(event.event.clone().unwrap_or_default());
    }
    assert_eq!(
        sse_ids, rest_ids,
        "SSE replay must match REST cursor replay exactly"
    );
    assert!(sse_ids.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(sse_ids.iter().all(|id| *id > first_id));
    assert!(sse_types.contains(&"scenario.branched".to_owned()));
    assert!(sse_types.contains(&"run.started".to_owned()));
    assert!(sse_types.contains(&"run.finished".to_owned()));

    // 5. Live delivery: a new event arrives on the already-open SSE connection.
    let (live_project, _) = service
        .create_project_from_inp(
            "live-project",
            &fixture("0a2/Net1.inp"),
            ScenarioType::Normal,
            "",
        )
        .unwrap();
    let live_latest = service.latest_event_id().unwrap();
    let live_event = sse2.next_event().expect("live SSE event");
    let live_id: i64 = live_event.id.as_deref().unwrap().parse().unwrap();
    assert_eq!(live_id, live_latest);
    assert!(live_id > latest_after_disconnect);
    assert_eq!(live_event.event.as_deref(), Some("project.created"));
    assert_eq!(
        live_event.json()["project_id"],
        live_project.project_id.as_str()
    );
    drop(sse2);

    // 6. project_id filter on SSE: replay only target events, skip non-target live events.
    let mut sse3 = SseClient::connect(
        addr,
        &format!("/api/v1/events/stream?after_event_id={first_id}&project_id={project_id}"),
        &token,
    );
    for expected in &rest_ids {
        let event = sse3.next_event().expect("filtered replay event");
        let data = event.json();
        assert_eq!(data["project_id"], project_id.as_str());
        assert_eq!(data["event_id"], *expected);
    }
    let (other_project, _) = service
        .create_project_from_inp(
            "other-project",
            &fixture("0a2/Net1.inp"),
            ScenarioType::Normal,
            "",
        )
        .unwrap();
    assert_ne!(other_project.project_id, project_id);
    let other_event_id = service.latest_event_id().unwrap();
    let second_child = service
        .branch_scenario(
            &scenario.scenario_id,
            "0C1 SSE branch 2",
            ScenarioType::Normal,
            &patch_plan,
            &preview.preview,
            &catalog,
            "",
        )
        .unwrap();
    let target_event_id = service.latest_event_id().unwrap();
    assert!(target_event_id > other_event_id);
    let filtered_live = sse3.next_event().expect("filtered live target event");
    let filtered_json = filtered_live.json();
    assert_eq!(filtered_json["event_id"], target_event_id);
    assert_eq!(filtered_json["project_id"], project_id.as_str());
    assert_eq!(filtered_live.event.as_deref(), Some("scenario.branched"));
    assert!(
        filtered_json["payload_json"]
            .as_str()
            .is_some_and(|payload| payload.contains(&second_child.scenario_id)),
        "filtered live event must be the target project's scenario.branched event"
    );
    drop(sse3);

    // 7. Broadcast-lag recovery: a slow consumer that stops reading while 1400 events
    //    (more than broadcast 1024 + channel 256 capacity) are produced must still see
    //    every event exactly once via SQLite catch-up.
    let lag_cursor = service.latest_event_id().unwrap();
    let mut slow = SseClient::connect(
        addr,
        &format!("/api/v1/events/stream?after_event_id={lag_cursor}"),
        &token,
    );
    std::thread::sleep(Duration::from_millis(100));
    let burst = 1400usize;
    for index in 0..burst {
        service
            .branch_scenario(
                &scenario.scenario_id,
                &format!("lag-branch-{index}"),
                ScenarioType::Normal,
                &patch_plan,
                &preview.preview,
                &catalog,
                "",
            )
            .unwrap();
    }
    let burst_latest = service.latest_event_id().unwrap();
    assert_eq!(burst_latest - lag_cursor, burst as i64);
    let mut slow_ids = Vec::with_capacity(burst);
    for _ in 0..burst {
        let event = slow.next_event().expect("slow consumer event after lag");
        let id: i64 = event.id.as_deref().expect("SSE id").parse().unwrap();
        slow_ids.push(id);
    }
    for (offset, id) in slow_ids.iter().enumerate() {
        assert_eq!(
            *id,
            lag_cursor + 1 + offset as i64,
            "lag catch-up must be lossless, duplicate-free and strictly monotonic"
        );
    }
    drop(slow);

    running.trigger_shutdown();
    running.wait().await;
}

// ---------------------------------------------------------------------------
// 4. Layered cache: L1/L2 hit, external dependency invalidation, ruleset L2 miss, force_rerun
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn layered_cache_hits_and_invalidates_on_external_dep_or_ruleset_change() {
    let root = Root::new("cache");

    // A model with an external read-only dependency (SWMM TIMESERIES file) in its own source dir.
    let source_dir = root.path().join("source");
    fs::create_dir_all(&source_dir).unwrap();
    let dep_name = "边界 （脉冲）.dat";
    let dep_path = source_dir.join(dep_name);
    let inp_path = source_dir.join("external.inp");
    fs::copy(fixture("0a3/external.inp"), &inp_path).unwrap();
    fs::copy(fixture(&format!("0a3/{dep_name}")), &dep_path).unwrap();
    let inp_original = fs::read(&inp_path).unwrap();
    let dep_original = fs::read(&dep_path).unwrap();

    let running = start_server(server_config(&root)).await.unwrap();
    let addr = running.local_addr();
    let token = running.token().to_owned();
    let service = running.service();

    let (project, scenario) = service
        .create_project_from_inp("cache-model", &inp_path, ScenarioType::Normal, "")
        .unwrap();
    assert!(project.engine.eq_ignore_ascii_case("SWMM"));
    let _ = addr;
    let _ = token;

    let ruleset_v1 = load_ruleset();
    let ruleset_v2 = {
        let mut ruleset = ruleset_v1.clone();
        ruleset.version = format!("{}-l1l2-probe", ruleset.version);
        ruleset
    };
    assert_eq!(ruleset_v1.ruleset_id, ruleset_v2.ruleset_id);
    assert_eq!(ruleset_v1.rules, ruleset_v2.rules);
    assert_ne!(ruleset_v1.version, ruleset_v2.version);

    // Worker default plan: R1 + preserve_raw_output=true.
    let options = RunOptions::default();

    // Run 1: cold worker solve.
    let run1 = solve(
        &service,
        &scenario.scenario_id,
        options.clone(),
        ruleset_v1.clone(),
    )
    .await;
    assert_eq!(
        run1.run.status, "success",
        "cold run failed: {:?}",
        run1.run.error_message
    );
    assert_eq!(run1.run.cache_hit_source_run_id, None);
    let run1_id = run1.run.run_id.clone();
    let stored1 = stored_run(&service, &scenario.scenario_id, &run1_id);
    let facts1_path = stored1.facts_path.clone().expect("facts_path");
    assert!(
        !Path::new(&facts1_path).is_absolute(),
        "stored facts_path must be workspace-relative, got {facts1_path}"
    );
    assert!(facts1_path.contains("facts.json"));
    assert!(
        root.path().join(&facts1_path).is_file(),
        "relative facts_path must resolve inside the workspace"
    );
    let facts1: serde_json::Value =
        serde_json::from_slice(&fs::read(root.path().join(&facts1_path)).unwrap()).unwrap();
    let key1 = stored1.simulation_key.clone().expect("simulation_key 1");
    let eval_key1 = stored1
        .evaluation_cache_key
        .clone()
        .expect("evaluation_cache_key 1");
    let pre_key1 = stored1.pre_solve_key.clone().expect("pre_solve_key 1");
    let finished1 = &event_payloads(&service, &run1_id, "run.finished")[0];
    assert_eq!(finished1["cached"], false);
    assert_eq!(finished1["status"], "success");
    assert!(finished1["cache_source_run_id"].is_null());

    // Run 2: identical inputs → L1 (pre-solve) + L2 (evaluation) cache hits.
    let run2 = solve(
        &service,
        &scenario.scenario_id,
        options.clone(),
        ruleset_v1.clone(),
    )
    .await;
    assert_eq!(run2.run.status, "success");
    let run2_id = run2.run.run_id.clone();
    assert_eq!(
        run2.run.cache_hit_source_run_id.as_deref(),
        Some(run1_id.as_str()),
        "second identical run must hit the L1 pre-solve cache"
    );
    let stored2 = stored_run(&service, &scenario.scenario_id, &run2_id);
    assert_eq!(stored2.pre_solve_key.as_deref(), Some(pre_key1.as_str()));
    assert_eq!(stored2.simulation_key.as_deref(), Some(key1.as_str()));
    assert_eq!(
        stored2.evaluation_cache_key.as_deref(),
        Some(eval_key1.as_str()),
        "unchanged ruleset must hit the L2 evaluation cache key"
    );
    assert!(
        stored2
            .facts_path
            .as_deref()
            .is_some_and(|path| !Path::new(path).is_absolute()),
        "cached run facts_path must also be workspace-relative: {:?}",
        stored2.facts_path
    );
    let artifact2 = stored2.artifact_dir.clone().expect("artifact_dir 2");
    assert!(
        artifact2.contains("Cached-"),
        "L1 cache hit must reuse via a Cached-* directory, got {artifact2}"
    );
    assert!(root.path().join(&artifact2).join("facts.json").is_file());
    let finished2 = &event_payloads(&service, &run2_id, "run.finished")[0];
    assert_eq!(
        finished2["cached"], true,
        "run.finished must report cached=true"
    );
    assert_eq!(finished2["cache_source_run_id"], run1_id.as_str());
    let eval1: serde_json::Value =
        serde_json::from_str(stored1.evaluation_json.as_deref().unwrap()).unwrap();
    let eval2: serde_json::Value =
        serde_json::from_str(stored2.evaluation_json.as_deref().unwrap()).unwrap();
    assert_eq!(eval1, eval2, "L2 hit must reuse the stored evaluation");

    // Run 3: modify exactly one byte of the external dependency → L1 key changes, worker re-solves.
    let needle = b"00:15 1";
    let position = dep_original
        .windows(needle.len())
        .position(|window| window == needle)
        .expect("timeseries row 00:15 1 must exist in the dependency");
    let mut mutated_dep = dep_original.clone();
    mutated_dep[position + needle.len() - 1] = b'6';
    assert_eq!(
        mutated_dep
            .iter()
            .zip(dep_original.iter())
            .filter(|(left, right)| left != right)
            .count(),
        1,
        "exactly one byte of the external dependency must change"
    );
    fs::write(&dep_path, &mutated_dep).unwrap();

    let run3 = solve(
        &service,
        &scenario.scenario_id,
        options.clone(),
        ruleset_v1.clone(),
    )
    .await;
    assert_eq!(
        run3.run.status, "success",
        "run with modified dependency failed: {:?}",
        run3.run.error_message
    );
    let run3_id = run3.run.run_id.clone();
    assert_eq!(
        run3.run.cache_hit_source_run_id, None,
        "external dependency change must bypass the L1 cache"
    );
    let stored3 = stored_run(&service, &scenario.scenario_id, &run3_id);
    assert_ne!(
        stored3.pre_solve_key.as_deref(),
        Some(pre_key1.as_str()),
        "pre-solve key must include the external dependency content hash"
    );
    let key3 = stored3.simulation_key.clone().expect("simulation_key 3");
    assert_ne!(
        key3, key1,
        "external dependency change must change the simulation key"
    );
    let finished3 = &event_payloads(&service, &run3_id, "run.finished")[0];
    assert_eq!(
        finished3["cached"], false,
        "invalidated run must not be served from cache"
    );
    assert!(!stored3.artifact_dir.as_deref().unwrap().contains("Cached-"));
    let facts3_path = stored3.facts_path.clone().expect("facts_path 3");
    let facts3: serde_json::Value =
        serde_json::from_slice(&fs::read(root.path().join(&facts3_path)).unwrap()).unwrap();
    assert_ne!(
        facts1, facts3,
        "re-solve after dependency change must produce new facts"
    );
    assert_eq!(
        fs::read(&inp_path).unwrap(),
        inp_original,
        "host must never modify the source .inp"
    );
    assert_eq!(fs::read(&dep_path).unwrap(), mutated_dep);

    // Run 4: only ruleset.version changes → L1 still hits and the L2 evaluation cache key is
    // unchanged (version is metadata, not a rule core field), so the stored evaluation is reused.
    let run4 = solve(
        &service,
        &scenario.scenario_id,
        options.clone(),
        ruleset_v2.clone(),
    )
    .await;
    assert_eq!(run4.run.status, "success");
    let run4_id = run4.run.run_id.clone();
    assert_eq!(
        run4.run.cache_hit_source_run_id.as_deref(),
        Some(run3_id.as_str()),
        "ruleset.version change must still hit the L1 pre-solve cache"
    );
    let stored4 = stored_run(&service, &scenario.scenario_id, &run4_id);
    assert_eq!(
        stored4.simulation_key.as_deref(),
        Some(key3.as_str()),
        "L1 hit must reuse the worker simulation_key without re-solving"
    );
    assert_eq!(
        stored4.evaluation_cache_key.as_deref(),
        stored3.evaluation_cache_key.as_deref(),
        "ruleset.version-only change must keep the L2 evaluation cache key stable"
    );
    assert_ne!(
        stored4.evaluation_cache_key.as_deref(),
        stored1.evaluation_cache_key.as_deref()
    );
    let artifact4 = stored4.artifact_dir.clone().expect("artifact_dir 4");
    assert!(
        artifact4.contains(&format!("Cached-{run3_id}")),
        "L1 hit must come from a Cached-* copy of run 3, got {artifact4}"
    );
    assert!(
        root.path()
            .join(&artifact4)
            .join("evaluation.json")
            .is_file()
    );
    let finished4 = &event_payloads(&service, &run4_id, "run.finished")[0];
    assert_eq!(
        finished4["cached"], true,
        "L1 hit still reports cached=true"
    );
    assert_eq!(finished4["cache_source_run_id"], run3_id.as_str());

    // Run 5: force_rerun bypasses both cache layers and executes a fresh worker solve.
    let forced = RunOptions {
        force_rerun: true,
        ..options.clone()
    };
    let run5 = solve(&service, &scenario.scenario_id, forced, ruleset_v2.clone()).await;
    assert_eq!(run5.run.status, "success");
    let run5_id = run5.run.run_id.clone();
    assert_eq!(
        run5.run.cache_hit_source_run_id, None,
        "force_rerun must bypass L1/L2 caches"
    );
    let stored5 = stored_run(&service, &scenario.scenario_id, &run5_id);
    let artifact5 = stored5.artifact_dir.clone().expect("artifact_dir 5");
    assert!(
        !artifact5.contains("Cached-"),
        "forced run must execute in a fresh worker directory, got {artifact5}"
    );
    assert_ne!(artifact5, artifact4);
    let finished5 = &event_payloads(&service, &run5_id, "run.finished")[0];
    assert_eq!(finished5["cached"], false);
    let started5 = &event_payloads(&service, &run5_id, "run.started")[0];
    assert_eq!(started5["force_rerun"], true);

    assert_eq!(fs::read(&inp_path).unwrap(), inp_original);
    assert_eq!(fs::read(&dep_path).unwrap(), mutated_dep);

    running.trigger_shutdown();
    running.wait().await;
}

// ---------------------------------------------------------------------------
// 5. Retention R0 / R1 / R2 end to end against a real EPANET solve
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retention_r0_r1_r2_end_to_end() {
    let root = Root::new("retention");
    let config = ServerConfig {
        retention: RetentionConfig {
            r1_keep_per_scenario: 1,
            r1_max_raw_bytes: 512 * 1024 * 1024,
        },
        ..server_config(&root)
    };
    let running = start_server(config).await.unwrap();
    let addr = running.local_addr();
    let token = running.token().to_owned();
    let service = running.service();

    let (project, scenario) = service
        .create_project_from_inp(
            "retention",
            &fixture("0a2/Net1.inp"),
            ScenarioType::Normal,
            "",
        )
        .unwrap();
    assert!(project.engine.eq_ignore_ascii_case("EPANET"));
    let ruleset = load_ruleset();

    // ---- R0: raw outputs are pruned automatically right after the solve ----
    let r0_options = RunOptions {
        output_plan: Some(epanet_plan(RetentionPolicy::R0)),
        ..RunOptions::default()
    };
    let r0 = solve(&service, &scenario.scenario_id, r0_options, ruleset.clone()).await;
    assert_eq!(
        r0.run.status, "success",
        "R0 run failed: {:?}",
        r0.run.error_message
    );
    assert_eq!(r0.run.retention_policy.as_deref(), Some("R0"));
    let r0_id = r0.run.run_id.clone();
    let r0_stored = stored_run(&service, &scenario.scenario_id, &r0_id);
    assert!(
        r0_stored.raw_output_pruned_at.is_some(),
        "R0 run must be pruned automatically after solving"
    );
    let r0_dir = root.path().join(r0_stored.artifact_dir.as_deref().unwrap());
    assert!(
        !r0_dir.join("model.out").exists(),
        "R0 must prune model.out"
    );
    assert!(
        !r0_dir.join("model.rpt").exists(),
        "R0 must prune model.rpt"
    );
    assert!(r0_dir.join("manifest.json").is_file());
    let r0_facts_bytes =
        fs::read(r0_dir.join("facts.json")).expect("R0 must keep facts.json readable");
    let r0_facts: serde_json::Value =
        serde_json::from_slice(&r0_facts_bytes).expect("R0 facts.json must stay valid JSON");
    assert!(r0_facts.is_object());
    let r0_prune = event_payloads(&service, &r0_id, "retention.pruned");
    assert_eq!(
        r0_prune.len(),
        1,
        "R0 run must emit exactly one retention.pruned event"
    );
    assert_eq!(r0_prune[0]["policy"], "R0");
    assert_eq!(r0_prune[0]["trigger"], "policy");
    assert!(
        r0_prune[0]["reclaimed_bytes"].as_u64().unwrap() > 0,
        "R0 prune must reclaim the real raw output bytes: {:?}",
        r0_prune[0]
    );
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(r0_dir.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["raw_output_preserved"], true);
    assert!(
        manifest["raw_output_bytes"].as_u64().unwrap() > 0,
        "worker must have produced raw output before retention pruned it"
    );

    // ---- R1: window keeps only the newest raw output per scenario (keep = 1) ----
    let r1_options = RunOptions {
        force_rerun: true,
        ..RunOptions::default()
    };
    let mut r1_ids = Vec::new();
    for index in 0..3 {
        let result = solve(
            &service,
            &scenario.scenario_id,
            r1_options.clone(),
            ruleset.clone(),
        )
        .await;
        assert_eq!(
            result.run.status, "success",
            "R1 run {index} failed: {:?}",
            result.run.error_message
        );
        assert_eq!(result.run.retention_policy.as_deref(), Some("R1"));
        r1_ids.push(result.run.run_id);
    }
    let r1_rows: Vec<RunRecord> = r1_ids
        .iter()
        .map(|run_id| stored_run(&service, &scenario.scenario_id, run_id))
        .collect();
    assert!(
        r1_rows[0].raw_output_pruned_at.is_some(),
        "oldest R1 run must be pruned by the window"
    );
    assert!(
        r1_rows[1].raw_output_pruned_at.is_some(),
        "second R1 run must be pruned by the window"
    );
    assert!(
        r1_rows[2].raw_output_pruned_at.is_none(),
        "newest R1 run must be kept"
    );
    for pruned in [&r1_rows[0], &r1_rows[1]] {
        let dir = root.path().join(pruned.artifact_dir.as_deref().unwrap());
        assert!(!dir.join("model.out").exists(), "old R1 run lost model.out");
        assert!(!dir.join("model.rpt").exists(), "old R1 run lost model.rpt");
        assert!(
            dir.join("facts.json").is_file(),
            "old R1 run keeps facts.json"
        );
        let prune = event_payloads(&service, &pruned.run_id, "retention.pruned");
        assert_eq!(prune.len(), 1, "old R1 run emits exactly one prune event");
        assert_eq!(prune[0]["policy"], "R1");
        assert_eq!(prune[0]["trigger"], "window");
        assert!(prune[0]["reclaimed_bytes"].as_u64().unwrap() > 0);
    }
    let newest_r1_dir = root
        .path()
        .join(r1_rows[2].artifact_dir.as_deref().unwrap());
    assert!(
        newest_r1_dir.join("model.out").is_file(),
        "newest R1 run must keep model.out"
    );
    assert!(
        newest_r1_dir.join("model.rpt").is_file(),
        "newest R1 run must keep model.rpt"
    );
    assert!(fs::metadata(newest_r1_dir.join("model.out")).unwrap().len() > 0);
    assert!(
        event_payloads(&service, &r1_rows[2].run_id, "retention.pruned").is_empty(),
        "kept R1 run must not have a prune event"
    );

    // ---- R2: raw output is permanently protected, even after later runs + HTTP enforcement ----
    let r2_options = RunOptions {
        output_plan: Some(epanet_plan(RetentionPolicy::R2)),
        force_rerun: true,
        ..RunOptions::default()
    };
    let r2 = solve(&service, &scenario.scenario_id, r2_options, ruleset.clone()).await;
    assert_eq!(
        r2.run.status, "success",
        "R2 run failed: {:?}",
        r2.run.error_message
    );
    assert_eq!(r2.run.retention_policy.as_deref(), Some("R2"));
    let r2_id = r2.run.run_id.clone();
    // A further R1 run prunes the previous R1 window entry but must not touch R2.
    let extra_r1 = solve(
        &service,
        &scenario.scenario_id,
        r1_options.clone(),
        ruleset.clone(),
    )
    .await;
    assert_eq!(extra_r1.run.status, "success");
    let enforce = http_request(addr, "POST", "/api/v1/retention/enforce", Some(&token));
    assert_eq!(enforce.status, 200);
    let report: RetentionReport = enforce.json();
    assert!(
        report.protected_r2_runs >= 1,
        "R2 run must be counted as protected: {report:?}"
    );
    assert!(
        report.pruned_runs.iter().all(|run_id| run_id != &r2_id),
        "R2 run must never be pruned: {report:?}"
    );
    let r2_stored = stored_run(&service, &scenario.scenario_id, &r2_id);
    assert!(
        r2_stored.raw_output_pruned_at.is_none(),
        "R2 raw output must never be marked pruned"
    );
    let r2_dir = root.path().join(r2_stored.artifact_dir.as_deref().unwrap());
    let r2_out_len = fs::metadata(r2_dir.join("model.out"))
        .expect("R2 must keep model.out")
        .len();
    assert!(r2_out_len > 0);
    assert!(r2_dir.join("model.rpt").is_file(), "R2 must keep model.rpt");
    assert!(r2_dir.join("facts.json").is_file());
    assert!(
        event_payloads(&service, &r2_id, "retention.pruned").is_empty(),
        "R2 run must never emit retention.pruned"
    );

    // The previous R1 window entry was pruned once the extra R1 run arrived.
    let previous_newest = stored_run(&service, &scenario.scenario_id, &r1_rows[2].run_id);
    assert!(
        previous_newest.raw_output_pruned_at.is_some(),
        "the R1 window must slide forward with the extra R1 run"
    );
    assert!(
        !newest_r1_dir.join("model.out").exists(),
        "slid R1 window must prune the previous R1 raw output"
    );
    let extra_stored = stored_run(&service, &scenario.scenario_id, &extra_r1.run.run_id);
    assert!(extra_stored.raw_output_pruned_at.is_none());
    assert!(
        root.path()
            .join(extra_stored.artifact_dir.as_deref().unwrap())
            .join("model.out")
            .is_file()
    );

    running.trigger_shutdown();
    running.wait().await;
}

// ---------------------------------------------------------------------------
// 6. Cancellable worker terminates the whole Job Object tree
// ---------------------------------------------------------------------------

#[test]
fn cancellable_worker_terminates_job_object_tree() {
    let root = Root::new("cancel");
    let pid_file = root.path().join("child pid.txt");
    let cancel = Arc::new(AtomicBool::new(false));
    let worker = worker_exe();
    let dir = root.path().to_path_buf();
    let pid_file_arg = pid_file.to_string_lossy().into_owned();
    let cancel_for_thread = Arc::clone(&cancel);
    let handle = std::thread::spawn(move || {
        hydro_host::job::run_worker_cancellable(
            &worker,
            &dir,
            &[
                "test-hang",
                "--spawn-child",
                "--child-pid-file",
                &pid_file_arg,
            ],
            Duration::from_secs(30),
            Some(&cancel_for_thread),
        )
    });

    let deadline = Instant::now() + Duration::from_secs(15);
    let child_pid = loop {
        if let Ok(text) = fs::read_to_string(&pid_file)
            && let Ok(pid) = text.trim().parse::<u32>()
        {
            break pid;
        }
        assert!(
            Instant::now() < deadline,
            "worker never wrote the child PID file"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    // Pin the grandchild before cancellation. Reopening a numeric PID after
    // the job drains can observe an unrelated process in a parallel test.
    let grandchild = hydro_host::job::ProcessHandle::open(child_pid)
        .unwrap()
        .expect("grandchild must exist before cancellation");
    assert!(grandchild.is_running().unwrap());
    let cancelled_at = Instant::now();
    cancel.store(true, Ordering::Release);

    let execution = handle
        .join()
        .expect("worker thread panicked")
        .expect("run_worker_cancellable must return Ok");
    assert_eq!(
        execution.status,
        ExecutionStatus::Cancelled,
        "cancelled worker must report ExecutionStatus::Cancelled"
    );
    assert_ne!(execution.pid, child_pid);
    let limit = Duration::from_secs(5);
    assert!(
        grandchild
            .wait_timeout(limit.saturating_sub(cancelled_at.elapsed()))
            .unwrap(),
        "grandchild PID {child_pid} must be terminated by the Job Object"
    );
    let elapsed = cancelled_at.elapsed();
    assert!(
        elapsed < limit,
        "cancellation must return promptly, took {elapsed:?}"
    );
    assert!(
        !hydro_host::job::is_running(execution.pid).unwrap(),
        "worker PID {} must be terminated",
        execution.pid
    );
}

// ---------------------------------------------------------------------------
// 7. P0 regressions: slow SSE client shutdown & active-run recovery conflict
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slow_sse_client_does_not_block_graceful_shutdown() {
    let root = Root::new("slow-sse-shutdown");
    let running = start_server(server_config(&root)).await.unwrap();
    let addr = running.local_addr();
    let token = running.token().to_owned();
    let service = running.service();

    // Open an SSE client and intentionally stop reading so its 256-slot channel fills up.
    let mut stalled_socket = TcpStream::connect(addr).unwrap();
    stalled_socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    write!(
        stalled_socket,
        "GET /api/v1/events/stream?after_event_id=0 HTTP/1.1\r\n\
         Host: {addr}\r\n\
         Authorization: Bearer {token}\r\n\
         Accept: text/event-stream\r\n\
         Connection: keep-alive\r\n\r\n"
    )
    .unwrap();
    stalled_socket.flush().unwrap();

    // Emit >300 persisted events to overflow the 256-slot per-client SSE mpsc channel.
    let fixture_path = fixture("0a2/low.inp");
    for idx in 0..300 {
        let name = format!("slow-sse-proj-{idx}");
        service
            .create_project_from_inp(&name, &fixture_path, ScenarioType::Normal, "")
            .unwrap();
    }

    // Trigger shutdown via API while the slow client stays connected without draining.
    let shutdown_resp = http_request(addr, "POST", "/api/v1/shutdown", Some(&token));
    assert_eq!(shutdown_resp.status, 202);
    tokio::time::timeout(Duration::from_secs(5), running.wait())
        .await
        .expect("slow SSE client must not hang graceful shutdown");

    assert!(!root.path().join("server.json").exists());
    assert!(!root.path().join("server.token").exists());
    // Lock must already be released so a new server can immediately acquire the workspace.
    let restarted = start_server(server_config(&root))
        .await
        .expect("workspace lock must be released after slow-SSE shutdown");
    restarted.trigger_shutdown();
    restarted.wait().await;
    drop(stalled_socket);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recovery_is_rejected_with_conflict_while_scenario_run_is_active() {
    let root = Root::new("recovery-conflict");
    let running = start_server(server_config(&root)).await.unwrap();
    let addr = running.local_addr();
    let token = running.token().to_owned();
    let service = running.service();

    let (_, scenario) = service
        .create_project_from_inp(
            "active-recovery-guard",
            &fixture("0a4/Example1.inp"),
            ScenarioType::DesignStorm,
            "",
        )
        .unwrap();

    let run_service = Arc::clone(&service);
    let scenario_id = scenario.scenario_id.clone();
    let run_handle = std::thread::spawn(move || {
        let ruleset = load_ruleset();
        let price_book = load_price_book();
        let catalog = PipeCatalog::default();
        let options = RunOptions {
            force_rerun: true,
            ..RunOptions::default()
        };
        run_service.run_scenario(&scenario_id, &options, &ruleset, &price_book, &catalog)
    });

    // Poll until the scenario run enters active state, then call POST /api/v1/recovery.
    let mut observed_conflict = false;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && !run_handle.is_finished() {
        if service.active_run_count() > 0 {
            let resp = http_request(addr, "POST", "/api/v1/recovery", Some(&token));
            assert_eq!(
                resp.status,
                409,
                "recovery during active run must return 409 Conflict, got {} ({})",
                resp.status,
                resp.text()
            );
            observed_conflict = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }

    let result = run_handle.join().unwrap().unwrap();
    assert_eq!(
        result.run.status, "success",
        "active run must complete cleanly without recovery deleting its sandbox"
    );
    assert!(
        observed_conflict,
        "expected to observe 409 Conflict while SWMM Example1 run was active"
    );

    // Once idle, POST /api/v1/recovery succeeds with 200 OK.
    let idle_resp = http_request(addr, "POST", "/api/v1/recovery", Some(&token));
    assert_eq!(idle_resp.status, 200);

    running.trigger_shutdown();
    running.wait().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn project_reader_is_bound_to_the_run_and_cannot_administer_the_workspace() {
    let root = Root::new("read-grants");
    let running = start_server(server_config(&root)).await.unwrap();
    let addr = running.local_addr();
    let owner = running.token();
    let service = running.service();
    let create = |name: &str, threshold: f64| {
        let (project, scenario) = service
            .create_project_from_inp(
                name,
                &fixture("0c2/mixed-diameters.inp"),
                ScenarioType::DrainageCheck,
                "混合管径",
            )
            .unwrap();
        let mut rules = load_ruleset();
        rules
            .rules
            .iter_mut()
            .find(|r| r.rule_id == "drainage.sewer_fill_dn200_300")
            .unwrap()
            .threshold = threshold;
        rules.version = format!("project-{name}");
        let result = service
            .run_scenario(
                &scenario.scenario_id,
                &RunOptions::default(),
                &rules,
                &load_price_book(),
                &PipeCatalog::default(),
            )
            .unwrap();
        assert_eq!(
            result.evaluation.summary.execution,
            ExecutionStatus::Success
        );
        (project.project_id, result.run.run_id)
    };
    let (p1, r1) = create("a", 0.55);
    let (p2, r2) = create("b", 0.65);
    let grants = format!("/api/v1/projects/{p1}/read-token");
    let issue = || {
        let response = http_request(addr, "POST", &grants, Some(owner));
        assert_eq!(response.status, 200);
        assert_eq!(response.headers["cache-control"], "no-store");
        response.json::<serde_json::Value>()["token"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let old = issue();
    let reader = issue();
    let get = |path: &str, token: &str| http_request(addr, "GET", path, Some(token));
    let prefix = format!("/api/v1/projects/{p1}/runs/{r1}");
    let url = format!("{prefix}/bottlenecks");
    assert_eq!(get(&url, &old).status, 401);
    assert_eq!(http_request(addr, "GET", &url, None).status, 401);
    assert_eq!(get("/api/v1/events", &reader).status, 401);
    assert_eq!(
        http_request(addr, "POST", &grants, Some(&reader)).status,
        401
    );
    assert_eq!(
        get(
            &format!("/api/v1/projects/{p2}/runs/{r2}/bottlenecks"),
            &reader
        )
        .status,
        401
    );
    assert_eq!(
        get(
            &format!("/api/v1/projects/{p1}/runs/{r2}/bottlenecks"),
            &reader
        )
        .status,
        404
    );
    assert_eq!(
        get(
            &format!("{prefix}/rules/drainage.sewer_fill_dn200"),
            &reader
        )
        .status,
        404
    );
    let response = get(&url, &reader);
    assert_eq!(response.status, 200, "{}", response.text());
    assert!(!response.text().contains("facts_path"));
    let original_body = response.body.clone();
    let body = response.json::<serde_json::Value>();
    assert_eq!(body["ruleset_version"], "project-a");
    assert_eq!(body["summary"]["compliance"], "Violation");
    let first = &body["outcomes"][0];
    assert_eq!(first["element_id"], "SMALL");
    assert_eq!(first["diameter_mm"], 300.0);
    assert_eq!(first["time_seconds"], 5.0);
    assert_eq!(first["depth_coverage"]["observed"], 1);
    assert_eq!(first["basis"]["status"], "VerifiedStandard");
    assert_eq!(first["basis"]["normative_mandatory"], false);
    assert_eq!(first["basis"]["source_category"], "StandardClause");
    assert_eq!(first["basis"]["verification_status"], "Verified");
    let lookup = format!("{prefix}/rules/drainage.sewer_fill_dn500_900");
    let large = get(&lookup, &reader).json::<serde_json::Value>();
    assert_eq!(large["outcomes"][0]["status"], "Compliant");
    assert_eq!(large["outcomes"][0]["element_id"], "LARGE");
    assert_eq!(
        http_request(addr, "DELETE", &grants, Some(owner)).status,
        204
    );
    assert_eq!(get(&url, &reader).status, 401);
    assert_eq!(get(&url, owner).status, 200);
    let temporary_reader = running
        .issue_project_read_token(&p1)
        .await
        .expect("temporary project read grant must be issued");
    let original = get(&url, &temporary_reader);
    assert_eq!(original.status, 200);
    assert_eq!(original.body, original_body);
    drop(service);
    let old_owner = running.token().to_owned();
    running.trigger_shutdown();
    running.wait().await;

    let restarted = start_server(server_config(&root))
        .await
        .expect("workspace must be restartable after releasing the service and shutting down");
    let new_addr = restarted.local_addr();
    for stale in [
        temporary_reader.as_str(),
        reader.as_str(),
        old_owner.as_str(),
    ] {
        let response = http_request(new_addr, "GET", &url, Some(stale));
        assert_eq!(response.status, 401);
    }
    let renewed = restarted
        .issue_project_read_token(&p1)
        .await
        .expect("project read grant must be reissued after restart");
    let replay = http_request(new_addr, "GET", &url, Some(&renewed));
    assert_eq!(replay.status, 200);
    assert_eq!(replay.body, original_body);
    restarted.trigger_shutdown();
    restarted.wait().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_0c13_current_rule_window_and_cached_evidence() {
    let root = Root::new("review-window");
    let running = start_server(server_config(&root)).await.unwrap();
    let service = running.service();
    let (_, scenario) = service
        .create_project_from_inp("review", &fixture("0a2/low.inp"), ScenarioType::Normal, "")
        .unwrap();
    let run = |rules| {
        solve(
            &service,
            &scenario.scenario_id,
            RunOptions::default(),
            rules,
        )
    };
    let mut rules = load_ruleset();
    rules
        .rules
        .retain(|r| r.rule_id == "water.min_service_pressure");
    assert_eq!(rules.rules.len(), 1);
    let first = run(rules.clone()).await;
    assert_eq!(first.evaluation.rule_outcomes.len(), 1);
    rules.version = "reviewed".into();
    rules.rules[0].authority_source = "revision B".into();
    rules.rules[0].requires_human_review = false;
    let second = run(rules.clone()).await;
    assert_eq!(
        second.run.evaluation_cache_key,
        first.run.evaluation_cache_key
    );
    assert_eq!(
        second.run.cache_hit_source_run_id.as_ref(),
        Some(&first.run.run_id)
    );
    assert_eq!(second.evaluation.ruleset_version, "reviewed");
    let outcome = &second.evaluation.rule_outcomes[0];
    assert_eq!(
        outcome.basis.as_ref().unwrap().authority_source,
        "revision B"
    );
    assert!(!outcome.requires_human_review);
    assert_ne!(first.evaluation.rule_outcomes[0].basis, outcome.basis);
    rules.rules[0].effective_until = Some("2001-01-01".into());
    rules.rules[0].effective_from = "2000-01-01".into();
    let expired = run(rules.clone()).await;
    assert!(expired.evaluation.rule_outcomes.is_empty());
    rules.rules[0].effective_until = None;
    rules.rules[0].effective_from = "2999-01-01".into();
    assert!(run(rules).await.evaluation.rule_outcomes.is_empty());
    running.trigger_shutdown();
    running.wait().await;
}
