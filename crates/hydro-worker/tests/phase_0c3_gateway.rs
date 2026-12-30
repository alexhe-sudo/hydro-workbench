//! Phase 0C3 gateway acceptance test: real server, real worker, fixed HTTP contract.
#![cfg(windows)]

use hydro_domain::rules::ScenarioType;
use hydro_host::application::WorkspaceService;
use hydro_host::job::{ProcessHandle, child_processes};
use hydro_host::server::{EventsPage, ServerConfig, ServerDescriptor, start_server};
use serde::Deserialize;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const OPERATOR_POLICY: &str =
    r#"{"max_runs":1,"max_output_bytes":67108864,"max_cost_delta":100000000.0}"#;
const TWO_RUN_POLICY: &str =
    r#"{"max_runs":2,"max_output_bytes":67108864,"max_cost_delta":100000000.0}"#;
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
            .join(format!("e2e-0c3-{case}-{}", std::process::id()));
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
    task_id: String,
    status: String,
    run_id: Option<String>,
}

fn issue_operator_token(addr: SocketAddr, owner: &str, project_id: &str) -> String {
    issue_operator_token_with_policy(addr, owner, project_id, OPERATOR_POLICY)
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
    assert!(
        !decoded.token.is_empty(),
        "operator-token response must contain a non-empty token"
    );
    decoded.token
}

fn issue_read_token(addr: SocketAddr, owner: &str, project_id: &str) -> String {
    let path = project_path(project_id, "/read-token");
    let response = http_request(addr, "POST", &path, Some(owner), None);
    assert_eq!(
        response.status, 200,
        "read-token issue failed with HTTP {}",
        response.status
    );
    let decoded: TokenResponse = decode_json(&response, "read-token response");
    assert!(
        !decoded.token.is_empty(),
        "read-token response must contain a non-empty token"
    );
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
    assert!(
        !accepted.task_id.is_empty(),
        "run submission must return a non-empty task_id"
    );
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
                    task_id: task_id.to_owned(),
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
        tokio::time::sleep(Duration::from_millis(100)).await;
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
        "task {} ended with status {}",
        terminal.task_id, terminal.status
    );
    let run_id = terminal
        .run_id
        .as_deref()
        .expect("completed task must include run_id");
    assert!(
        !run_id.is_empty(),
        "completed task run_id must be non-empty"
    );
    terminal
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn gateway_persists_tasks_and_run_ids_across_restart() {
    let root = Root::new("gateway-restart");
    let inp = fixture("0a2/Net1.inp");
    let running = start_server(ServerConfig {
        workspace_root: root.path().to_path_buf(),
        worker_path: worker_exe(),
        ..ServerConfig::default()
    })
    .await
    .unwrap();
    let addr = running.local_addr();
    let owner = running.token().to_owned();
    let service = running.service();
    let (project_a, scenario_a) = service
        .create_project_from_inp("gateway-restart-a", &inp, ScenarioType::Normal, "")
        .unwrap();
    let (project_b, _scenario_b) = service
        .create_project_from_inp("gateway-restart-b", &inp, ScenarioType::Normal, "")
        .unwrap();

    // Keep one in-flight job long enough to reach the cancelled terminal state.
    let long_inp = root.path().join("long.inp");
    let long_text = fs::read_to_string(fixture("0c2/mixed-diameters.inp"))
        .unwrap()
        .replace("END_DATE 01/01/2024", "END_DATE 04/01/2024")
        .replace("ROUTING_STEP 5", "ROUTING_STEP 1");
    fs::write(&long_inp, long_text).unwrap();
    let (project_c, scenario_c) = service
        .create_project_from_inp(
            "gateway-restart-c",
            &long_inp,
            ScenarioType::DesignStorm,
            "",
        )
        .unwrap();
    drop(service);

    // Keep every runtime credential local and never include it in assertion output.
    let operator_a =
        issue_operator_token_with_policy(addr, &owner, &project_a.project_id, TWO_RUN_POLICY);
    let operator_c = issue_operator_token(addr, &owner, &project_c.project_id);

    let first_task_id = submit_run(
        addr,
        &operator_a,
        &project_a.project_id,
        &scenario_a.scenario_id,
    )
    .await;
    let first = wait_for_completed(addr, &operator_a, &project_a.project_id, &first_task_id).await;
    let second_task_id = submit_run(
        addr,
        &operator_a,
        &project_a.project_id,
        &scenario_a.scenario_id,
    )
    .await;
    let second =
        wait_for_completed(addr, &operator_a, &project_a.project_id, &second_task_id).await;
    assert_eq!(first.task_id, first_task_id);
    assert_eq!(second.task_id, second_task_id);
    assert_ne!(
        first.task_id, second.task_id,
        "each submission needs its own task_id"
    );
    assert_ne!(
        first.run_id, second.run_id,
        "two submissions of one scenario need distinct run_ids"
    );

    let cancelled_task_id = submit_run(
        addr,
        &operator_c,
        &project_c.project_id,
        &scenario_c.scenario_id,
    )
    .await;
    let cancel_path = task_path(&project_c.project_id, &cancelled_task_id, "/cancel");
    let cancel = http_request(addr, "POST", &cancel_path, Some(&operator_c), Some("{}"));
    assert!(
        matches!(cancel.status, 200 | 202),
        "in-flight cancellation must be accepted, got HTTP {}",
        cancel.status
    );
    let cancelled =
        wait_for_terminal(addr, &operator_c, &project_c.project_id, &cancelled_task_id).await;
    assert_eq!(
        cancelled.status, "cancelled",
        "cancelled task did not reach cancelled terminal state"
    );
    assert_eq!(cancelled.task_id, cancelled_task_id);
    assert!(
        cancelled
            .run_id
            .as_deref()
            .is_some_and(|run_id| !run_id.is_empty()),
        "cancelled task must retain its run_id"
    );
    // Let the background job finish recording its terminal event before shutdown.
    tokio::time::sleep(Duration::from_millis(250)).await;

    running.trigger_shutdown();
    running.wait().await;

    let old_operator = operator_a;
    // A restarted service invalidates old project grants; issue fresh ones.
    let running = start_server(ServerConfig {
        workspace_root: root.path().to_path_buf(),
        worker_path: worker_exe(),
        ..ServerConfig::default()
    })
    .await
    .unwrap();
    let addr = running.local_addr();
    let owner = running.token().to_owned();
    let operator_a = issue_operator_token(addr, &owner, &project_a.project_id);
    let operator_b = issue_operator_token(addr, &owner, &project_b.project_id);
    let operator_c = issue_operator_token(addr, &owner, &project_c.project_id);

    assert_eq!(
        http_request(
            addr,
            "GET",
            &task_path(&project_a.project_id, &first.task_id, ""),
            Some(&old_operator),
            None
        )
        .status,
        401
    );
    for expected in [&first, &second] {
        let response = http_request(
            addr,
            "GET",
            &task_path(&project_a.project_id, &expected.task_id, ""),
            Some(&operator_a),
            None,
        );
        assert_eq!(
            response.status, 200,
            "recovered task GET must return 200, got HTTP {}",
            response.status
        );
        let saved: serde_json::Value = decode_json(&response, "recovered task response");
        assert_eq!(saved["task_id"], expected.task_id);
        assert_eq!(saved["scenario_id"], scenario_a.scenario_id);
        let state: TaskState = decode_json(&response, "recovered task response");
        assert_eq!(state.status, "completed");
        assert_eq!(state.run_id, expected.run_id);

        let cancel_path = task_path(&project_a.project_id, &expected.task_id, "/cancel");
        let cancel = http_request(addr, "POST", &cancel_path, Some(&operator_a), Some("{}"));
        assert_eq!(
            cancel.status, 409,
            "cancelling a recovered completed task must return 409, got HTTP {}",
            cancel.status
        );
    }

    let foreign_task = http_request(
        addr,
        "GET",
        &task_path(&project_b.project_id, &first.task_id, ""),
        Some(&operator_b),
        None,
    );
    assert_eq!(
        foreign_task.status, 404,
        "another project's operator must get 404 for the original task, got HTTP {}",
        foreign_task.status
    );
    let response = http_request(
        addr,
        "GET",
        &task_path(&project_c.project_id, &cancelled.task_id, ""),
        Some(&operator_c),
        None,
    );
    assert_eq!(
        response.status, 200,
        "recovered cancelled task GET must return 200, got HTTP {}",
        response.status
    );
    let state: TaskState = decode_json(&response, "recovered cancelled task response");
    assert_eq!(state.status, "cancelled");
    assert_eq!(state.run_id, cancelled.run_id);
    let cancel_path = task_path(&project_c.project_id, &cancelled.task_id, "/cancel");
    let cancel = http_request(addr, "POST", &cancel_path, Some(&operator_c), Some("{}"));
    assert_eq!(
        cancel.status, 409,
        "cancelling a recovered cancelled task must return 409, got HTTP {}",
        cancel.status
    );

    running.trigger_shutdown();
    running.wait().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gateway_operator_contract_quota_cancel_report_and_isolation() {
    let root = Root::new("gateway");
    let running = start_server(ServerConfig {
        workspace_root: root.path().to_path_buf(),
        worker_path: worker_exe(),
        ..ServerConfig::default()
    })
    .await
    .unwrap();
    let addr = running.local_addr();
    let owner = running.token().to_owned();
    let service = running.service();
    let inp = fixture("0a2/Net1.inp");
    let (project_a, scenario_a) = service
        .create_project_from_inp("gateway-a", &inp, ScenarioType::Normal, "")
        .unwrap();
    let (project_b, scenario_b) = service
        .create_project_from_inp("gateway-b", &inp, ScenarioType::Normal, "")
        .unwrap();

    // Keep every runtime credential local and never include it in assertion output.
    let operator_a = issue_operator_token(addr, &owner, &project_a.project_id);
    let operator_b = issue_operator_token(addr, &owner, &project_b.project_id);
    let read_a = issue_read_token(addr, &owner, &project_a.project_id);

    // A read token cannot submit runs.
    let submit_a_path = scenario_path(&project_a.project_id, &scenario_a.scenario_id, "/runs");
    let read_submit = http_request(addr, "POST", &submit_a_path, Some(&read_a), Some("{}"));
    assert!(
        matches!(read_submit.status, 401 | 403),
        "read token submission must be rejected with 401 or 403, got HTTP {}",
        read_submit.status
    );

    // A project token cannot cross project boundaries.
    let submit_b_path = scenario_path(&project_b.project_id, &scenario_b.scenario_id, "/runs");
    let cross_project = http_request(addr, "POST", &submit_b_path, Some(&operator_a), Some("{}"));
    assert!(
        matches!(cross_project.status, 401 | 403),
        "cross-project token must be rejected with 401 or 403, got HTTP {}",
        cross_project.status
    );

    // A valid token for this project still cannot address another project's scenario.
    let foreign_scenario_path =
        scenario_path(&project_b.project_id, &scenario_a.scenario_id, "/runs");
    let foreign_scenario = http_request(
        addr,
        "POST",
        &foreign_scenario_path,
        Some(&operator_b),
        Some("{}"),
    );
    assert_eq!(
        foreign_scenario.status, 404,
        "foreign scenario_id under the token's project must return 404, got HTTP {}",
        foreign_scenario.status
    );

    // Normal submission succeeds and reaches completed within the bounded poll window.
    let submit = http_request(addr, "POST", &submit_a_path, Some(&operator_a), Some("{}"));
    assert_eq!(
        submit.status, 202,
        "run submission must return 202, got HTTP {}",
        submit.status
    );
    let accepted: AcceptedRun = decode_json(&submit, "run submission response");
    assert!(
        !accepted.task_id.is_empty(),
        "run submission must return a non-empty task_id"
    );

    let task = task_path(&project_a.project_id, &accepted.task_id, "");
    let poll_deadline = Instant::now() + POLL_TIMEOUT;
    let _run_id = loop {
        let response = http_request(addr, "GET", &task, Some(&operator_a), None);
        assert_eq!(
            response.status, 200,
            "task poll must return 200, got HTTP {}",
            response.status
        );
        let state: TaskState = decode_json(&response, "task response");
        match state.status.as_str() {
            "running" => {}
            "completed" => {
                let run_id = state.run_id.expect("completed task must include run_id");
                assert!(
                    !run_id.is_empty(),
                    "completed task run_id must be non-empty"
                );
                break run_id;
            }
            "failed" | "cancelled" => panic!("task ended with status {}", state.status),
            other => panic!("task returned unexpected status {other}"),
        }
        assert!(
            Instant::now() < poll_deadline,
            "task did not complete within {} seconds",
            POLL_TIMEOUT.as_secs()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert!(
        Instant::now() <= poll_deadline,
        "task did not complete within {} seconds",
        POLL_TIMEOUT.as_secs()
    );
    // Completed tasks cannot be cancelled again.
    let cancel_path = task_path(&project_a.project_id, &accepted.task_id, "/cancel");
    let cancel = http_request(addr, "POST", &cancel_path, Some(&operator_a), Some("{}"));
    assert_eq!(
        cancel.status, 409,
        "cancelling a completed task must return 409, got HTTP {}",
        cancel.status
    );

    // The single-run quota is exhausted by the completed run.
    let exhausted = http_request(addr, "POST", &submit_a_path, Some(&operator_a), Some("{}"));
    assert_eq!(
        exhausted.status, 429,
        "quota-exhausted submission must return 429, got HTTP {}",
        exhausted.status
    );

    let overview_path = scenario_path(&project_a.project_id, &scenario_a.scenario_id, "/overview");
    let overview = http_request(addr, "GET", &overview_path, Some(&operator_a), None);
    assert_eq!(
        overview.status, 200,
        "scenario overview must return 200, got HTTP {}",
        overview.status
    );

    let report_path = scenario_path(&project_a.project_id, &scenario_a.scenario_id, "/report");
    let report = http_request(addr, "GET", &report_path, Some(&operator_a), None);
    assert_eq!(
        report.status, 200,
        "Word report download must return 200, got HTTP {}",
        report.status
    );
    assert!(
        report.body.starts_with(b"PK"),
        "Word report download must be a DOCX/ZIP payload starting with PK"
    );

    running.trigger_shutdown();
    running.wait().await;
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

fn reserved_run_id(addr: SocketAddr, owner: &str, project_id: &str, task_id: &str) -> String {
    let path = format!("/api/v1/events?after_event_id=0&project_id={project_id}&limit=1000");
    let response = http_request(addr, "GET", &path, Some(owner), None);
    assert_eq!(
        response.status, 200,
        "event query failed with HTTP {}",
        response.status
    );
    let page: EventsPage = decode_json(&response, "events response");
    let payload = page
        .events
        .iter()
        .filter(|event| event.event_type == "task.submitted")
        .map(|event| serde_json::from_str::<serde_json::Value>(&event.payload_json).unwrap())
        .find(|payload| payload["task_id"] == task_id)
        .expect("submitted task event must exist");
    let run_id = payload["reserved_run_id"]
        .as_str()
        .expect("submitted task event must include reserved_run_id")
        .to_owned();
    assert!(!run_id.is_empty(), "reserved run_id must be non-empty");
    run_id
}

fn solving_worker(workspace: &Path, server_pid: u32) -> ProcessHandle {
    let runs = workspace.join("runs");
    let prefix = format!("Swmm-{server_pid}-");
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut previous_size = 0;
    loop {
        // A running task alone could still be staging inputs. Wait for two
        // distinct non-zero SWMM output sizes before capturing the child.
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

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn gateway_unclean_shutdown_kills_worker_and_recovers_interrupted_without_rerun() {
    let root = Root::new("gateway-interrupted");
    let long_inp = root.path().join("long.inp");
    let long_text = fs::read_to_string(fixture("0c2/mixed-diameters.inp"))
        .unwrap()
        .replace("END_DATE 01/01/2024", "END_DATE 04/01/2024")
        .replace("ROUTING_STEP 5", "ROUTING_STEP 1");
    fs::write(&long_inp, long_text).unwrap();
    let (project, scenario) = {
        let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
        service
            .create_project_from_inp(
                "gateway-interrupted",
                &long_inp,
                ScenarioType::DesignStorm,
                "",
            )
            .unwrap()
    };

    let mut server = OwnedServer::spawn(root.path());
    let (addr, owner) = server.connection(root.path());

    let operator = issue_operator_token(addr, &owner, &project.project_id);
    let task_id = submit_run(addr, &operator, &project.project_id, &scenario.scenario_id).await;

    let reserved_run_id = reserved_run_id(addr, &owner, &project.project_id, &task_id);
    let worker = solving_worker(root.path(), server.0.id());
    let running_response = http_request(
        addr,
        "GET",
        &task_path(&project.project_id, &task_id, ""),
        Some(&operator),
        None,
    );
    assert_eq!(
        running_response.status, 200,
        "running task GET must return 200, got HTTP {}",
        running_response.status
    );
    let running_state: TaskState = decode_json(&running_response, "running task response");
    assert_eq!(
        running_state.status, "running",
        "task must still be running after live output growth was observed"
    );

    assert!(worker.is_running().unwrap());
    server.0.kill().expect("terminate only the test server");
    assert!(!server.0.wait().unwrap().success());
    assert!(
        worker
            .wait_timeout(Duration::from_secs(5))
            .expect("wait for child worker exit"),
        "hydro-worker.exe must exit after its server is killed"
    );
    assert!(
        !worker.is_running().expect("query exited child worker"),
        "the original worker handle must report exited"
    );

    let restarted = start_server(ServerConfig {
        workspace_root: root.path().to_path_buf(),
        worker_path: worker_exe(),
        ..ServerConfig::default()
    })
    .await
    .unwrap();
    let restarted_addr = restarted.local_addr();
    let restarted_owner = restarted.token().to_owned();
    let stale = http_request(
        restarted_addr,
        "GET",
        &task_path(&project.project_id, &task_id, ""),
        Some(&operator),
        None,
    );
    assert_eq!(
        stale.status, 401,
        "old operator token must be rejected after restart, got HTTP {}",
        stale.status
    );

    let new_operator = issue_operator_token(restarted_addr, &restarted_owner, &project.project_id);
    let recovered_response = http_request(
        restarted_addr,
        "GET",
        &task_path(&project.project_id, &task_id, ""),
        Some(&new_operator),
        None,
    );
    assert_eq!(
        recovered_response.status, 200,
        "recovered task GET must return 200, got HTTP {}",
        recovered_response.status
    );
    let recovered: TaskState = decode_json(&recovered_response, "recovered task response");
    assert_eq!(recovered.status, "interrupted");
    assert_eq!(recovered.run_id.as_deref(), Some(reserved_run_id.as_str()));

    assert_eq!(fs::read_dir(root.path().join("runs")).unwrap().count(), 0);
    let runs = restarted
        .service()
        .list_runs_by_scenario(&scenario.scenario_id)
        .unwrap();
    assert_eq!(runs.len(), 1, "restart must not add a rerun record");
    assert_eq!(runs[0].run_id, reserved_run_id);
    assert_eq!(runs[0].status, "failed");
    assert_eq!(restarted.service().active_run_count(), 0);

    restarted.trigger_shutdown();
    restarted.wait().await;
}
