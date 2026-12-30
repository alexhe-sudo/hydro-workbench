//! Phase 0C7 acceptance tests: per-task actual directory quota and fail-closed termination.
#![cfg(windows)]

use hydro_domain::rules::ScenarioType;
use hydro_host::application::WorkspaceService;
use hydro_host::job::{ProcessHandle, child_processes};
use hydro_host::server::{ServerConfig, ServerDescriptor, start_server};
use serde::Deserialize;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const POLL_TIMEOUT: Duration = Duration::from_secs(120);

fn worker_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_hydro-worker"))
}

fn repo_root() -> PathBuf {
    fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap()
}

fn fixture(relative: &str) -> PathBuf {
    repo_root().join("fixtures").join(relative)
}

struct Root(PathBuf);

impl Root {
    fn new(case: &str) -> Self {
        let path = worker_exe()
            .parent()
            .unwrap()
            .join(format!("e2e-0c7-{case}-{}", std::process::id()));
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

struct HttpResponse {
    status: u16,
    body: Vec<u8>,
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
        panic!("malformed HTTP response: missing header terminator");
    };
    let head = String::from_utf8_lossy(&raw[..header_end]);
    let mut lines = head.split("\r\n");
    let status_line = lines.next().expect("status line");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .expect("status code")
        .parse()
        .expect("numeric status code");
    let chunked = lines.any(|line| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.trim().eq_ignore_ascii_case("transfer-encoding")
                && value.to_ascii_lowercase().contains("chunked")
        })
    });
    let raw_body = &raw[header_end + 4..];
    let body = if chunked {
        decode_chunked(raw_body)
    } else {
        raw_body.to_vec()
    };
    HttpResponse { status, body }
}

fn http_request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    json_body: Option<&str>,
) -> HttpResponse {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(10))
        .unwrap_or_else(|error| panic!("connect {addr} failed: {error}"));
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let payload = json_body.unwrap_or("");
    let mut request = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
    if let Some(token) = token {
        request.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    if json_body.is_some() || method == "POST" {
        request.push_str(&format!("Content-Length: {}\r\n", payload.len()));
    }
    if json_body.is_some() {
        request.push_str("Content-Type: application/json\r\n");
    }
    request.push_str("\r\n");
    request.push_str(payload);
    stream.write_all(request.as_bytes()).unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    parse_http_response(&raw)
}

fn decode_json<T: serde::de::DeserializeOwned>(response: &HttpResponse, what: &str) -> T {
    serde_json::from_slice(&response.body)
        .unwrap_or_else(|error| panic!("{what}: invalid JSON (HTTP {}): {error}", response.status))
}

fn project_path(project_id: &str, suffix: &str) -> String {
    format!("/api/v1/projects/{project_id}{suffix}")
}

fn scenario_path(project_id: &str, scenario_id: &str, suffix: &str) -> String {
    project_path(project_id, &format!("/scenarios/{scenario_id}{suffix}"))
}

fn task_path(project_id: &str, task_id: &str, suffix: &str) -> String {
    project_path(project_id, &format!("/tasks/{task_id}{suffix}"))
}

#[derive(Deserialize)]
struct TokenResponse {
    token: String,
}

#[derive(Deserialize)]
struct AcceptedRun {
    task_id: String,
}

#[derive(Deserialize)]
struct TaskState {
    status: String,
    run_id: Option<String>,
}

struct TerminalTask {
    status: String,
    run_id: Option<String>,
}

fn issue_operator_token_with_policy(
    addr: SocketAddr,
    owner: &str,
    project_id: &str,
    policy: &str,
) -> String {
    let path = project_path(project_id, "/operator-token");
    let response = http_request(addr, "POST", &path, Some(owner), Some(policy));
    assert_eq!(
        response.status, 200,
        "operator-token issue failed with HTTP {}",
        response.status
    );
    let decoded: TokenResponse = decode_json(&response, "operator-token response");
    assert!(!decoded.token.is_empty());
    decoded.token
}

async fn submit_run(
    addr: SocketAddr,
    operator: &str,
    project_id: &str,
    scenario_id: &str,
) -> String {
    let path = scenario_path(project_id, scenario_id, "/runs");
    let response = http_request(addr, "POST", &path, Some(operator), Some("{}"));
    assert_eq!(
        response.status, 202,
        "run submission must return 202, got HTTP {}",
        response.status
    );
    let accepted: AcceptedRun = decode_json(&response, "run submission response");
    assert!(!accepted.task_id.is_empty());
    accepted.task_id
}

async fn wait_for_terminal(
    addr: SocketAddr,
    operator: &str,
    project_id: &str,
    task_id: &str,
) -> TerminalTask {
    let path = task_path(project_id, task_id, "");
    let poll_deadline = Instant::now() + POLL_TIMEOUT;
    loop {
        let response = http_request(addr, "GET", &path, Some(operator), None);
        assert_eq!(
            response.status, 200,
            "task poll must return 200, got HTTP {}",
            response.status
        );
        let state: TaskState = decode_json(&response, "task response");
        match state.status.as_str() {
            "running" => {}
            "completed" | "failed" | "cancelled" => {
                return TerminalTask {
                    status: state.status,
                    run_id: state.run_id,
                };
            }
            other => panic!("task returned unexpected status {other}"),
        }
        assert!(
            Instant::now() < poll_deadline,
            "task did not reach a terminal state within {} seconds",
            POLL_TIMEOUT.as_secs()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn wait_for_completed(
    addr: SocketAddr,
    operator: &str,
    project_id: &str,
    task_id: &str,
) -> TerminalTask {
    let terminal = wait_for_terminal(addr, operator, project_id, task_id).await;
    assert_eq!(
        terminal.status, "completed",
        "task ended with status {}",
        terminal.status
    );
    assert!(terminal.run_id.as_deref().is_some_and(|id| !id.is_empty()));
    terminal
}

struct OwnedServer(Child);

impl OwnedServer {
    fn spawn(workspace: &Path) -> Self {
        let child = Command::new(worker_exe().with_file_name("hydro-server.exe"))
            .arg("--workspace")
            .arg(workspace)
            .arg("--bind")
            .arg("127.0.0.1:0")
            .env_remove("HYDRO_WORKSPACE_DIR")
            .env_remove("HYDRO_WORKER_PATH")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .expect("spawn real same-directory hydro-server.exe");
        Self(child)
    }

    fn connection(&mut self, workspace: &Path) -> (SocketAddr, String) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            assert!(
                self.0.try_wait().unwrap().is_none(),
                "server exited during startup"
            );
            if let Ok(text) = fs::read_to_string(workspace.join("server.json"))
                && let Ok(d) = serde_json::from_str::<ServerDescriptor>(&text)
                && d.pid == self.0.id()
            {
                let addr: SocketAddr = d.listen_addr.parse().unwrap();
                assert!(addr.ip().is_loopback() && addr.port() != 0);
                let token = fs::read_to_string(workspace.join("server.token")).unwrap();
                return (addr, token.trim().to_owned());
            }
            assert!(Instant::now() < deadline, "missing server descriptor");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for OwnedServer {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn solving_worker(workspace: &Path, server_pid: u32) -> ProcessHandle {
    let runs = workspace.join("runs");
    let prefix = format!("Swmm-{server_pid}-");
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut previous_size = 0;
    loop {
        if let Some(entry) = fs::read_dir(&runs)
            .unwrap()
            .flatten()
            .find(|e| e.file_name().to_string_lossy().starts_with(&prefix))
            && let Ok(meta) = fs::metadata(entry.path().join("model.out"))
        {
            if previous_size > 0 && meta.len() > previous_size {
                let (pid, _) = child_processes(server_pid)
                    .unwrap()
                    .into_iter()
                    .find(|(_, name)| name.eq_ignore_ascii_case("hydro-worker.exe"))
                    .expect("live solver process");
                return ProcessHandle::open(pid).unwrap().expect("open solver");
            }
            previous_size = meta.len();
        }
        assert!(
            Instant::now() < deadline,
            "no growing runs/{prefix}*/model.out"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn directory_bytes(path: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if metadata.is_dir() {
                stack.push(entry.path());
            } else if metadata.is_file() {
                total = total.saturating_add(metadata.len());
            }
        }
    }
    total
}

fn run_dir_with_prefix(runs: &Path, prefix: &str) -> Option<PathBuf> {
    fs::read_dir(runs).ok()?.flatten().find_map(|entry| {
        let name = entry.file_name().to_string_lossy().into_owned();
        name.starts_with(prefix).then(|| entry.path())
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn gateway_directory_quota_terminates_running_worker_without_writeback() {
    let root = Root::new("gateway-quota");
    let long_inp = root.path().join("long-quota.inp");
    let long_text = fs::read_to_string(fixture("0c2/mixed-diameters.inp"))
        .unwrap()
        .replace("END_DATE 01/01/2024", "END_DATE 01/15/2024")
        .replace("ROUTING_STEP 5", "ROUTING_STEP 1");
    fs::write(&long_inp, long_text).unwrap();
    let (project, scenario) = {
        let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
        service
            .create_project_from_inp("gateway-quota", &long_inp, ScenarioType::DesignStorm, "")
            .unwrap()
    };

    let mut server = OwnedServer::spawn(root.path());
    let (addr, owner) = server.connection(root.path());
    let quota = 1_100_000u64;
    let policy =
        format!(r#"{{"max_runs":1,"max_output_bytes":{quota},"max_cost_delta":100000000.0}}"#);
    let operator = issue_operator_token_with_policy(addr, &owner, &project.project_id, &policy);
    let task_id = submit_run(addr, &operator, &project.project_id, &scenario.scenario_id).await;

    let worker = solving_worker(root.path(), server.0.id());
    let captured_at = Instant::now();
    let runs_dir = root.path().join("runs");
    let prefix = format!("Swmm-{}-", server.0.id());
    // Generating 14 days of output can take longer under parallel compilation.
    // Use the normal task deadline for producing data. Keep the independent
    // post-crossing latency assertions below, including the two-second limit.
    let deadline = captured_at + POLL_TIMEOUT;
    let mut crossed_at = None;
    loop {
        if let Some(directory) = run_dir_with_prefix(&runs_dir, &prefix)
            && let Ok(metadata) = fs::metadata(&directory)
            && metadata.is_dir()
        {
            let size = directory_bytes(&directory);
            if size > quota && crossed_at.is_none() {
                crossed_at = Some(Instant::now());
            }
        }
        if !worker.is_running().unwrap() {
            break;
        }
        if let Some(instant) = crossed_at {
            assert!(
                instant.elapsed() < Duration::from_secs(5),
                "worker did not exit promptly after exceeding the task directory quota"
            );
        }
        assert!(Instant::now() < deadline, "worker did not terminate");
        std::thread::sleep(Duration::from_millis(10));
    }
    let exited_at = Instant::now();
    if let Some(instant) = crossed_at {
        let after_crossing = instant.elapsed();
        eprintln!(
            "quota worker exited {:?} after quota was observed exceeded",
            after_crossing
        );
        assert!(
            after_crossing < Duration::from_secs(2),
            "worker must exit promptly after exceeding the quota, took {after_crossing:?}"
        );
    }
    eprintln!(
        "quota worker exited {:?} after live output capture; crossed_observed={}",
        exited_at.duration_since(captured_at),
        crossed_at.is_some()
    );
    let terminal = wait_for_terminal(addr, &operator, &project.project_id, &task_id).await;
    assert_eq!(terminal.status, "failed");
    let run_id = terminal
        .run_id
        .clone()
        .expect("failed task must retain its reserved run_id");
    assert!(worker.wait_timeout(Duration::from_secs(5)).unwrap());
    assert!(!worker.is_running().unwrap());
    assert!(
        child_processes(server.0.id())
            .unwrap()
            .into_iter()
            .all(|(_, name)| !name.eq_ignore_ascii_case("hydro-worker.exe")),
        "no worker process may remain after quota termination"
    );
    assert_eq!(
        fs::read_dir(&runs_dir).unwrap().count(),
        0,
        "over-quota run directory must be removed"
    );

    server.0.kill().expect("stop test server");
    let _ = server.0.wait();
    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let runs = service
        .list_runs_by_scenario(&scenario.scenario_id)
        .unwrap();
    assert_eq!(runs.len(), 1);
    let run = &runs[0];
    assert_eq!(run.run_id, run_id);
    assert_eq!(run.status, "failed");
    let message = run.error_message.as_deref().unwrap_or_default();
    assert!(
        message.contains("max_output_bytes") && message.contains("while running"),
        "unexpected quota error: {message}"
    );
    assert!(run.manifest_json.is_none());
    assert!(run.facts_path.is_none());
    assert!(run.artifact_dir.is_none());
    assert!(run.simulation_key.is_none());
    assert!(run.cache_hit_source_run_id.is_none());
    let events = service.list_events_after(0, 1000).unwrap();
    let finished: Vec<serde_json::Value> = events
        .iter()
        .filter(|event| {
            event.run_id.as_deref() == Some(run_id.as_str()) && event.event_type == "run.finished"
        })
        .map(|event| serde_json::from_str(&event.payload_json).unwrap())
        .collect();
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0]["status"], "failed");
    assert_eq!(finished[0]["cached"], false);
    assert!(
        finished[0]["error"]
            .as_str()
            .is_some_and(|error| error.contains("max_output_bytes"))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn gateway_directory_quota_allows_exact_final_size_boundary() {
    let root = Root::new("gateway-quota-boundary");
    let source = root.path().join("boundary.inp");
    let text = fs::read_to_string(fixture("0c2/mixed-diameters.inp"))
        .unwrap()
        .replace("END_DATE 01/01/2024", "END_DATE 01/15/2024")
        .replace("ROUTING_STEP 5", "ROUTING_STEP 1");
    fs::write(&source, text).unwrap();
    let running = start_server(ServerConfig {
        workspace_root: root.path().to_path_buf(),
        worker_path: worker_exe(),
        ..ServerConfig::default()
    })
    .await
    .unwrap();
    let addr = running.local_addr();
    let owner = running.token().to_owned();
    let (project, scenario) = running
        .service()
        .create_project_from_inp(
            "gateway-quota-boundary",
            &source,
            ScenarioType::DesignStorm,
            "",
        )
        .unwrap();
    let baseline_operator = issue_operator_token_with_policy(
        addr,
        &owner,
        &project.project_id,
        r#"{"max_runs":2,"max_output_bytes":67108864,"max_cost_delta":100000000.0}"#,
    );
    let baseline_task = submit_run(
        addr,
        &baseline_operator,
        &project.project_id,
        &scenario.scenario_id,
    )
    .await;
    let baseline = wait_for_completed(
        addr,
        &baseline_operator,
        &project.project_id,
        &baseline_task,
    )
    .await;
    let baseline_run = running
        .service()
        .list_runs_by_scenario(&scenario.scenario_id)
        .unwrap()
        .into_iter()
        .find(|run| run.run_id == baseline.run_id.as_deref().unwrap())
        .unwrap();
    let artifact_dir = baseline_run.artifact_dir.as_deref().unwrap();
    let baseline_size = directory_bytes(&root.path().join(artifact_dir));
    let manifest: serde_json::Value =
        serde_json::from_str(baseline_run.manifest_json.as_deref().unwrap()).unwrap();
    let estimated = manifest["estimated_output_bytes"].as_u64().unwrap();
    assert!(
        estimated <= baseline_size,
        "baseline estimate {estimated} must fit under final directory size {baseline_size}"
    );
    let evaluation_bytes = fs::metadata(root.path().join(artifact_dir).join("evaluation.json"))
        .unwrap()
        .len();
    let cost_bytes = fs::metadata(root.path().join(artifact_dir).join("cost.json"))
        .unwrap()
        .len();
    let worker_only_size = baseline_size - evaluation_bytes - cost_bytes;
    assert!(
        estimated <= worker_only_size,
        "baseline estimate {estimated} must fit under worker-only size {worker_only_size}"
    );

    let boundary_operator = issue_operator_token_with_policy(
        addr,
        &owner,
        &project.project_id,
        &format!(
            r#"{{"max_runs":1,"max_output_bytes":{baseline_size},"max_cost_delta":100000000.0}}"#
        ),
    );
    let boundary_task = submit_run(
        addr,
        &boundary_operator,
        &project.project_id,
        &scenario.scenario_id,
    )
    .await;
    let boundary = wait_for_completed(
        addr,
        &boundary_operator,
        &project.project_id,
        &boundary_task,
    )
    .await;
    let boundary_run = running
        .service()
        .list_runs_by_scenario(&scenario.scenario_id)
        .unwrap()
        .into_iter()
        .find(|run| run.run_id == boundary.run_id.as_deref().unwrap())
        .unwrap();
    let final_dir = root
        .path()
        .join(boundary_run.artifact_dir.as_deref().unwrap());
    let final_size = directory_bytes(&final_dir);
    assert!(
        final_size <= baseline_size,
        "run at exact quota {baseline_size} must stay within it, got {final_size}"
    );
    assert_eq!(boundary_run.status, "success");

    let before_over_artifact = fs::read_dir(root.path().join("runs")).unwrap().count();
    let artifact_operator = issue_operator_token_with_policy(
        addr,
        &owner,
        &project.project_id,
        &format!(
            r#"{{"max_runs":1,"max_output_bytes":{worker_only_size},"max_cost_delta":100000000.0}}"#
        ),
    );
    let artifact_task = submit_run(
        addr,
        &artifact_operator,
        &project.project_id,
        &scenario.scenario_id,
    )
    .await;
    let artifact_terminal = wait_for_terminal(
        addr,
        &artifact_operator,
        &project.project_id,
        &artifact_task,
    )
    .await;
    assert_eq!(artifact_terminal.status, "failed");
    let artifact_run_id = artifact_terminal
        .run_id
        .expect("post-artifact quota failure must keep its run_id");
    let artifact_run = running
        .service()
        .list_runs_by_scenario(&scenario.scenario_id)
        .unwrap()
        .into_iter()
        .find(|run| run.run_id == artifact_run_id)
        .unwrap();
    assert_eq!(artifact_run.status, "failed");
    let message = artifact_run.error_message.as_deref().unwrap_or_default();
    assert!(
        message.contains("max_output_bytes") && message.contains("after writing artifacts"),
        "unexpected post-artifact quota error: {message}"
    );
    assert!(artifact_run.manifest_json.is_none());
    assert!(artifact_run.facts_path.is_none());
    assert!(artifact_run.artifact_dir.is_none());
    assert!(artifact_run.simulation_key.is_none());
    assert_eq!(
        fs::read_dir(root.path().join("runs")).unwrap().count(),
        before_over_artifact,
        "post-artifact quota failure must remove its run directory"
    );

    running.trigger_shutdown();
    running.wait().await;
}
