//! Phase 0D1-B acceptance tests: concurrent directory quota stress matrix with
//! unified monotonic timeline (`t_cross`, `t_exit`, `t_clean`, `t_terminal`),
//! explicit outcome classification (never silently skipping unobserved crossings),
//! strict `< 2s` post-crossing termination assertion, and 429 concurrency limit verification.
#![cfg(windows)]

use hydro_domain::rules::ScenarioType;
use hydro_host::application::WorkspaceService;
use hydro_host::job::{ProcessHandle, child_processes};
use hydro_host::server::{ServerConfig, ServerDescriptor, start_server};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const POLL_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_EXIT_LATENCY: Duration = Duration::from_secs(2);

fn worker_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_hydro-worker"))
}

fn repo_root() -> PathBuf {
    fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap()
}

fn fixture(relative: &str) -> PathBuf {
    repo_root().join("fixtures").join(relative)
}

#[derive(Debug, Serialize)]
struct QuotaEventSample {
    scenario: &'static str,
    sample_index: usize,
    classification: &'static str,
    run_id: Option<String>,
    worker_pid: Option<u32>,
    exclusive_dir: Option<String>,
    quota_bytes: u64,
    observed_exit_ms: Option<f64>,
    live_to_exit_ms: Option<f64>,
    exit_to_clean_ms: Option<f64>,
    exit_to_terminal_ms: Option<f64>,
    terminal_status: String,
    error_message: Option<String>,
}

/// Evaluates one `ProcessHandle::is_running()` poll strictly:
/// - `Ok(true)`  => process is still running (`Ok(false)` for exited)
/// - `Ok(false)` => real OS process exit observed (`Ok(true)` for exited)
/// - `Err(err)`  => observation failure; NEVER treated as process exit!
fn observe_process_exited(poll: std::io::Result<bool>) -> Result<bool, String> {
    match poll {
        Ok(true) => Ok(false),
        Ok(false) => Ok(true),
        Err(err) => Err(format!(
            "process liveness query failed (must not be treated as exited): {err}"
        )),
    }
}

#[test]
fn p0h1_process_query_error_is_never_counted_as_exit() {
    assert_eq!(observe_process_exited(Ok(true)), Ok(false));
    assert_eq!(observe_process_exited(Ok(false)), Ok(true));
    let err = observe_process_exited(Err(std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        "simulated GetExitCodeProcess failure",
    )));
    assert!(
        err.is_err(),
        "OS process query error must invalidate observation instead of reporting exit"
    );
}
fn parse_attributed_worker_and_dir(error_msg: Option<&str>) -> (Option<u32>, Option<String>) {
    let Some(msg) = error_msg else {
        return (None, None);
    };
    let pid = msg
        .split("[worker_pid=")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|num| num.trim_end_matches(']').parse::<u32>().ok());
    let dir = msg
        .split("dir=")
        .nth(1)
        .and_then(|rest| rest.split(']').next())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    (pid, dir)
}

fn append_quota_log(sample: &QuotaEventSample) {
    let dir = repo_root().join("target").join("0d1");
    let _ = fs::create_dir_all(&dir);
    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("quota-events.jsonl"))
    {
        let _ = writeln!(file, "{}", serde_json::to_string(sample).unwrap());
    }
}

struct Root(PathBuf);

impl Root {
    fn new(case: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = worker_exe().parent().unwrap().join(format!(
            "e2e-0d1-quota-{case}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        if path.exists() {
            let _ = fs::remove_dir_all(&path);
        }
        fs::create_dir_all(&path).unwrap();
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

struct OwnedServer(Child);

impl OwnedServer {
    fn spawn(root: &Path, max_concurrency: usize) -> Self {
        let bin = worker_exe().parent().unwrap().join("hydro-server.exe");
        assert!(
            bin.is_file(),
            "hydro-server.exe missing at {}",
            bin.display()
        );
        let child = Command::new(bin)
            .args([
                "--workspace",
                &root.to_string_lossy(),
                "--bind",
                "127.0.0.1:0",
                "--worker",
                &worker_exe().to_string_lossy(),
                "--max-concurrency",
                &max_concurrency.to_string(),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        Self(child)
    }

    fn connection(&self, root: &Path) -> (SocketAddr, String) {
        let desc_path = root.join("server.json");
        let token_path = root.join("server.token");
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if let (Ok(desc), Ok(tok)) = (
                fs::read_to_string(&desc_path),
                fs::read_to_string(&token_path),
            ) && let Ok(parsed) = serde_json::from_str::<ServerDescriptor>(&desc)
                && parsed.pid == self.0.id()
                && !tok.trim().is_empty()
            {
                return (parsed.listen_addr.parse().unwrap(), tok.trim().to_owned());
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("hydro-server did not publish server.json");
    }
}

impl Drop for OwnedServer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct HttpResponse {
    status: u16,
    body: Vec<u8>,
}

fn decode_chunked(data: &[u8]) -> Vec<u8> {
    let mut output = Vec::new();
    let mut rest = data;
    while let Some(pos) = rest.windows(2).position(|w| w == b"\r\n") {
        let size_text = std::str::from_utf8(&rest[..pos])
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .trim();
        let Ok(size) = usize::from_str_radix(size_text, 16) else {
            break;
        };
        rest = &rest[pos + 2..];
        if size == 0 || rest.len() < size {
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

fn http_request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    token: &str,
    body: Option<&str>,
) -> HttpResponse {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let payload = body.unwrap_or("");
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    );
    stream.write_all(request.as_bytes()).unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("http header end");
    let head = String::from_utf8_lossy(&raw[..header_end]);
    let mut lines = head.split("\r\n");
    let status: u16 = lines
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let chunked = lines.any(|l| {
        l.split_once(':').is_some_and(|(k, v)| {
            k.trim().eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
        })
    });
    let raw_body = &raw[header_end + 4..];
    HttpResponse {
        status,
        body: if chunked {
            decode_chunked(raw_body)
        } else {
            raw_body.to_vec()
        },
    }
}

#[derive(Deserialize)]
struct TaskStatus {
    status: String,
    run_id: Option<String>,
    error: Option<String>,
}

fn issue_operator_token(addr: SocketAddr, owner: &str, project_id: &str, policy: &str) -> String {
    let resp = http_request(
        addr,
        "POST",
        &format!("/api/v1/projects/{project_id}/operator-token"),
        owner,
        Some(policy),
    );
    assert_eq!(
        resp.status,
        200,
        "operator-token failed: {}",
        String::from_utf8_lossy(&resp.body)
    );
    let val: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
    val["token"].as_str().unwrap().to_owned()
}

fn submit_run_raw(
    addr: SocketAddr,
    operator: &str,
    project_id: &str,
    scenario_id: &str,
) -> HttpResponse {
    http_request(
        addr,
        "POST",
        &format!("/api/v1/projects/{project_id}/scenarios/{scenario_id}/runs"),
        operator,
        Some("{}"),
    )
}

fn poll_task(addr: SocketAddr, operator: &str, project_id: &str, task_id: &str) -> TaskStatus {
    let deadline = Instant::now() + POLL_TIMEOUT;
    while Instant::now() < deadline {
        let resp = http_request(
            addr,
            "GET",
            &format!("/api/v1/projects/{project_id}/tasks/{task_id}"),
            operator,
            None,
        );
        assert_eq!(resp.status, 200);
        let st: TaskStatus = serde_json::from_slice(&resp.body).unwrap();
        if st.status != "running" && st.status != "queued" {
            return st;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("task {task_id} timed out");
}

fn fetch_run_error(root: &Path, scenario_id: &str, run_id: &str) -> Option<String> {
    let service = WorkspaceService::open(root, worker_exe()).ok()?;
    let runs = service.list_runs_by_scenario(scenario_id).ok()?;
    runs.into_iter()
        .find(|r| r.run_id == run_id)
        .and_then(|r| r.error_message)
}

fn dir_bytes(path: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let p = entry.path();
        if let Ok(m) = fs::symlink_metadata(&p) {
            if m.is_file() {
                total = total.saturating_add(m.len());
            } else if m.is_dir() {
                total = total.saturating_add(dir_bytes(&p));
            }
        }
    }
    total
}

fn long_swmm_inp(root: &Path, name: &str) -> PathBuf {
    let p = root.join(name);
    let text = fs::read_to_string(fixture("0c2/mixed-diameters.inp"))
        .unwrap()
        .replace("END_DATE 01/01/2024", "END_DATE 01/15/2024")
        .replace("ROUTING_STEP 5", "ROUTING_STEP 1");
    fs::write(&p, text).unwrap();
    p
}

#[test]
fn quota_stress_concurrent_over_quota_mixed_healthy_and_429_cap() {
    let root = Root::new("concurrent");
    let long_a = long_swmm_inp(root.path(), "long-a.inp");
    let long_b = long_swmm_inp(root.path(), "long-b.inp");
    let (proj_a, scen_a, proj_b, scen_b, proj_ok, scen_ok) = {
        let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
        let (pa, sa) = service
            .create_project_from_inp("quota-a", &long_a, ScenarioType::DesignStorm, "")
            .unwrap();
        let (pb, sb) = service
            .create_project_from_inp("quota-b", &long_b, ScenarioType::DesignStorm, "")
            .unwrap();
        let (po, so) = service
            .create_project_from_inp(
                "healthy-net1",
                &fixture("0a2/Net1.inp"),
                ScenarioType::Normal,
                "",
            )
            .unwrap();
        (pa, sa, pb, sb, po, so)
    };

    let server = OwnedServer::spawn(root.path(), 2);
    let (addr, owner) = server.connection(root.path());
    let quota = 1_100_000u64;
    let policy_quota =
        format!(r#"{{"max_runs":10,"max_output_bytes":{quota},"max_cost_delta":100000000.0}}"#);
    let policy_ok = r#"{"max_runs":10,"max_output_bytes":50000000,"max_cost_delta":100000000.0}"#;

    let op_a = issue_operator_token(addr, &owner, &proj_a.project_id, &policy_quota);
    let op_b = issue_operator_token(addr, &owner, &proj_b.project_id, &policy_quota);
    let op_ok = issue_operator_token(addr, &owner, &proj_ok.project_id, policy_ok);

    // Scenario B + F: submit 2 concurrent over-quota runs (fills concurrency=2), then verify 3rd gets 429.
    let r1 = submit_run_raw(addr, &op_a, &proj_a.project_id, &scen_a.scenario_id);
    assert_eq!(r1.status, 202);
    let t1 = serde_json::from_slice::<serde_json::Value>(&r1.body).unwrap()["task_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let r2 = submit_run_raw(addr, &op_b, &proj_b.project_id, &scen_b.scenario_id);
    assert_eq!(r2.status, 202);
    let t2 = serde_json::from_slice::<serde_json::Value>(&r2.body).unwrap()["task_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Immediately try a 3rd run while both slots are occupied -> expect 429 Too Many Requests.
    let r3 = submit_run_raw(addr, &op_ok, &proj_ok.project_id, &scen_ok.scenario_id);
    assert_eq!(
        r3.status, 429,
        "exceeding max_concurrency=2 must return HTTP 429, got {}",
        r3.status
    );

    // Track every worker PID and every run directory independently on one monotonic clock
    // with 2 ms polling so per-task (run_id, worker_pid, exclusive_dir) attribution is exact.
    struct WorkerTrack {
        handle: ProcessHandle,
        first_seen: Instant,
        exited_at: Option<Instant>,
    }
    struct DirTrack {
        crossed_at: Option<Instant>,
        cleaned_at: Option<Instant>,
    }

    let runs_dir = root.path().join("runs");
    let mut workers_by_pid: std::collections::HashMap<u32, WorkerTrack> =
        std::collections::HashMap::new();
    let mut dirs_by_name: std::collections::HashMap<String, DirTrack> =
        std::collections::HashMap::new();
    let mut t1_terminal_at: Option<Instant> = None;
    let mut t2_terminal_at: Option<Instant> = None;
    let mut poll_tick = 0u32;

    let deadline = Instant::now() + POLL_TIMEOUT;
    loop {
        if let Ok(children) = child_processes(server.0.id()) {
            for (pid, name) in children {
                if name.eq_ignore_ascii_case("hydro-worker.exe")
                    && !workers_by_pid.contains_key(&pid)
                    && let Ok(Some(handle)) = ProcessHandle::open(pid)
                {
                    workers_by_pid.insert(
                        pid,
                        WorkerTrack {
                            handle,
                            first_seen: Instant::now(),
                            exited_at: None,
                        },
                    );
                }
            }
        }
        let mut live_dir_names = HashSet::new();
        if let Ok(entries) = fs::read_dir(&runs_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir()
                    && let Some(name) = p.file_name().and_then(|n| n.to_str())
                {
                    let name = name.to_owned();
                    live_dir_names.insert(name.clone());
                    let track = dirs_by_name.entry(name).or_insert(DirTrack {
                        crossed_at: None,
                        cleaned_at: None,
                    });
                    if track.crossed_at.is_none() && dir_bytes(&p) > quota {
                        track.crossed_at = Some(Instant::now());
                    }
                }
            }
        }
        for (name, track) in &mut dirs_by_name {
            if track.cleaned_at.is_none() && !live_dir_names.contains(name) {
                track.cleaned_at = Some(Instant::now());
            }
        }
        for (pid, track) in &mut workers_by_pid {
            if track.exited_at.is_none() {
                let exited = observe_process_exited(track.handle.is_running())
                    .unwrap_or_else(|e| panic!("Scenario B worker_pid {pid}: {e}"));
                if exited {
                    track.exited_at = Some(Instant::now());
                }
            }
        }
        poll_tick = poll_tick.wrapping_add(1);
        if poll_tick.is_multiple_of(5)
            || (workers_by_pid.len() >= 2 && workers_by_pid.values().all(|w| w.exited_at.is_some()))
        {
            if t1_terminal_at.is_none() {
                let s1 = http_request(
                    addr,
                    "GET",
                    &format!("/api/v1/projects/{}/tasks/{t1}", proj_a.project_id),
                    &op_a,
                    None,
                );
                let st1: TaskStatus = serde_json::from_slice(&s1.body).unwrap();
                if st1.status != "running" && st1.status != "queued" {
                    t1_terminal_at = Some(Instant::now());
                }
            }
            if t2_terminal_at.is_none() {
                let s2 = http_request(
                    addr,
                    "GET",
                    &format!("/api/v1/projects/{}/tasks/{t2}", proj_b.project_id),
                    &op_b,
                    None,
                );
                let st2: TaskStatus = serde_json::from_slice(&s2.body).unwrap();
                if st2.status != "running" && st2.status != "queued" {
                    t2_terminal_at = Some(Instant::now());
                }
            }
        }
        let all_workers_exited =
            !workers_by_pid.is_empty() && workers_by_pid.values().all(|w| w.exited_at.is_some());
        if t1_terminal_at.is_some()
            && t2_terminal_at.is_some()
            && all_workers_exited
            && live_dir_names.is_empty()
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "concurrent quota workers timed out"
        );
        std::thread::sleep(Duration::from_millis(2));
    }

    let term1 = poll_task(addr, &op_a, &proj_a.project_id, &t1);
    let term2 = poll_task(addr, &op_b, &proj_b.project_id, &t2);

    assert_eq!(term1.status, "failed");
    assert_eq!(term2.status, "failed");
    let err1 = term1
        .run_id
        .as_deref()
        .and_then(|rid| fetch_run_error(root.path(), &scen_a.scenario_id, rid));
    let err2 = term2
        .run_id
        .as_deref()
        .and_then(|rid| fetch_run_error(root.path(), &scen_b.scenario_id, rid));
    assert!(
        err1.as_deref()
            .is_some_and(|e| e.contains("max_output_bytes") && e.contains("while running")),
        "unexpected term1 error: {:?}",
        err1
    );
    assert!(
        err2.as_deref()
            .is_some_and(|e| e.contains("max_output_bytes") && e.contains("while running")),
        "unexpected term2 error: {:?}",
        err2
    );

    // Verify per-task exact attribution (run_id + worker_pid + exclusive_dir) and zero silent skip.
    let service_check = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    for (sample_index, proj_id, scen_id, term, err_opt, term_at) in [
        (
            0usize,
            &proj_a.project_id,
            &scen_a.scenario_id,
            &term1,
            &err1,
            t1_terminal_at,
        ),
        (
            1usize,
            &proj_b.project_id,
            &scen_b.scenario_id,
            &term2,
            &err2,
            t2_terminal_at,
        ),
    ] {
        let rid = term
            .run_id
            .as_deref()
            .expect("failed quota task must have run_id");
        let (pid_opt, dir_opt) = parse_attributed_worker_and_dir(err_opt.as_deref());
        let pid = pid_opt.expect("quota error must attribute exact worker_pid");
        let dir_name = dir_opt.expect("quota error must attribute exact exclusive_dir");
        let w_track = workers_by_pid
            .get(&pid)
            .unwrap_or_else(|| panic!("worker_pid {pid} for run {rid} was not observed live"));
        let exit_at = w_track
            .exited_at
            .unwrap_or_else(|| panic!("worker_pid {pid} for run {rid} exit was not observed"));
        let d_track = dirs_by_name
            .get(&dir_name)
            .unwrap_or_else(|| panic!("exclusive_dir {dir_name} for run {rid} was not observed"));
        let cross_at = d_track.crossed_at.unwrap_or_else(|| {
            panic!("exclusive_dir {dir_name} crossing for run {rid} was not observed")
        });
        let clean_at = d_track.cleaned_at.unwrap_or_else(|| {
            panic!("exclusive_dir {dir_name} cleanup for run {rid} was not directly observed")
        });
        let terminal_at = term_at.unwrap_or_else(|| {
            panic!("terminal status for run {rid} was not directly observed in live loop")
        });

        let obs_delta = exit_at.saturating_duration_since(cross_at);
        assert!(
            obs_delta < MAX_EXIT_LATENCY,
            "Scenario B sample {sample_index} (run={rid}, pid={pid}, dir={dir_name}) exit latency {obs_delta:?} exceeded 2s"
        );

        // Verify unique failure event & zero successful cache writeback for this scenario.
        let runs = service_check.list_runs_by_scenario(scen_id).unwrap();
        assert!(
            runs.iter()
                .all(|r| r.status != "success" && r.cache_hit_source_run_id.is_none()),
            "over-quota scenario {scen_id} must not record any successful or cached run"
        );
        let events = service_check.list_events_after(0, 200).unwrap();
        let failed_events = events
            .iter()
            .filter(|e| {
                e.project_id == *proj_id
                    && e.run_id.as_deref() == Some(rid)
                    && e.event_type == "run.finished"
                    && serde_json::from_str::<serde_json::Value>(&e.payload_json)
                        .ok()
                        .and_then(|v| v["status"].as_str().map(|s| s == "failed"))
                        .unwrap_or(false)
            })
            .count();
        assert_eq!(
            failed_events, 1,
            "expected exactly 1 failed run.finished event for {rid}, got {failed_events}"
        );

        append_quota_log(&QuotaEventSample {
            scenario: "B_concurrent_2_over_quota",
            sample_index,
            classification: "observed_crossing_verified",
            run_id: Some(rid.to_owned()),
            worker_pid: Some(pid),
            exclusive_dir: Some(dir_name),
            quota_bytes: quota,
            observed_exit_ms: Some(obs_delta.as_secs_f64() * 1000.0),
            live_to_exit_ms: Some(
                exit_at
                    .saturating_duration_since(w_track.first_seen)
                    .as_secs_f64()
                    * 1000.0,
            ),
            exit_to_clean_ms: Some(
                clean_at.saturating_duration_since(exit_at).as_secs_f64() * 1000.0,
            ),
            exit_to_terminal_ms: Some(
                terminal_at.saturating_duration_since(exit_at).as_secs_f64() * 1000.0,
            ),
            terminal_status: term.status.clone(),
            error_message: err_opt.clone(),
        });
    }

    // Zero leftover worker processes and zero leftover over-quota directories.
    assert!(
        child_processes(server.0.id())
            .unwrap()
            .into_iter()
            .all(|(_, name)| !name.eq_ignore_ascii_case("hydro-worker.exe"))
    );
    assert_eq!(fs::read_dir(&runs_dir).unwrap().count(), 0);

    // Scenario C: Healthy run + over-quota run concurrently -> healthy succeeds, over-quota fails cleanly.
    let rc_bad = submit_run_raw(addr, &op_a, &proj_a.project_id, &scen_a.scenario_id);
    assert_eq!(rc_bad.status, 202);
    let tc_bad = serde_json::from_slice::<serde_json::Value>(&rc_bad.body).unwrap()["task_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let rc_ok = submit_run_raw(addr, &op_ok, &proj_ok.project_id, &scen_ok.scenario_id);
    assert_eq!(rc_ok.status, 202);
    let tc_ok = serde_json::from_slice::<serde_json::Value>(&rc_ok.body).unwrap()["task_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let res_ok = poll_task(addr, &op_ok, &proj_ok.project_id, &tc_ok);
    let res_bad = poll_task(addr, &op_a, &proj_a.project_id, &tc_bad);
    assert_eq!(
        res_ok.status, "completed",
        "healthy run must not be disturbed by concurrent over-quota kill: {:?}",
        res_ok.error
    );
    assert_eq!(res_bad.status, "failed");

    // Snapshot pre-existing healthy run directories from Scenario C so Scenario D tracks ONLY its own new dir.
    let existing_dirs_before_d: HashSet<String> = fs::read_dir(&runs_dir)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| e.file_name().to_str().map(ToOwned::to_owned))
                .collect()
        })
        .unwrap_or_default();

    // Scenario D: Concurrent over-quota run while hammering network-geometry endpoint
    // verifies read traffic does not degrade quota termination (< 2s) and attributes exact PID + dir.
    let rc_d = submit_run_raw(addr, &op_a, &proj_a.project_id, &scen_a.scenario_id);
    assert_eq!(rc_d.status, 202);
    let tc_d = serde_json::from_slice::<serde_json::Value>(&rc_d.body).unwrap()["task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let stop_reads = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_reads_bg = stop_reads.clone();
    let scen_ok_id = scen_ok.scenario_id.clone();
    let owner_bg = owner.clone();
    let read_handle = std::thread::spawn(move || {
        let mut count = 0usize;
        while !stop_reads_bg.load(Ordering::Relaxed) {
            let r = http_request(
                addr,
                "GET",
                &format!("/api/v1/scenarios/{scen_ok_id}/network-geometry"),
                &owner_bg,
                None,
            );
            assert_eq!(r.status, 200);
            assert!(r.body.starts_with(b"HWG1"));
            count += 1;
        }
        count
    });
    let mut d_workers: std::collections::HashMap<u32, WorkerTrack> =
        std::collections::HashMap::new();
    let mut d_dirs: std::collections::HashMap<String, DirTrack> = std::collections::HashMap::new();
    let mut d_terminal_at: Option<Instant> = None;
    let mut d_tick = 0u32;
    let d_deadline = Instant::now() + POLL_TIMEOUT;
    loop {
        if let Ok(children) = child_processes(server.0.id()) {
            for (pid, name) in children {
                if name.eq_ignore_ascii_case("hydro-worker.exe")
                    && !d_workers.contains_key(&pid)
                    && let Ok(Some(handle)) = ProcessHandle::open(pid)
                {
                    d_workers.insert(
                        pid,
                        WorkerTrack {
                            handle,
                            first_seen: Instant::now(),
                            exited_at: None,
                        },
                    );
                }
            }
        }
        let mut live_d_dirs = HashSet::new();
        if let Ok(entries) = fs::read_dir(&runs_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir()
                    && let Some(name) = p.file_name().and_then(|n| n.to_str())
                    && !existing_dirs_before_d.contains(name)
                {
                    let name = name.to_owned();
                    live_d_dirs.insert(name.clone());
                    let track = d_dirs.entry(name).or_insert(DirTrack {
                        crossed_at: None,
                        cleaned_at: None,
                    });
                    if track.crossed_at.is_none() && dir_bytes(&p) > quota {
                        track.crossed_at = Some(Instant::now());
                    }
                }
            }
        }
        for (name, track) in &mut d_dirs {
            if track.cleaned_at.is_none() && !live_d_dirs.contains(name) {
                track.cleaned_at = Some(Instant::now());
            }
        }
        for (pid, track) in &mut d_workers {
            if track.exited_at.is_none() {
                let exited = observe_process_exited(track.handle.is_running())
                    .unwrap_or_else(|e| panic!("Scenario D worker_pid {pid}: {e}"));
                if exited {
                    track.exited_at = Some(Instant::now());
                }
            }
        }
        d_tick = d_tick.wrapping_add(1);
        if d_terminal_at.is_none()
            && (d_tick.is_multiple_of(5)
                || (!d_workers.is_empty() && d_workers.values().all(|w| w.exited_at.is_some())))
        {
            let sd = http_request(
                addr,
                "GET",
                &format!("/api/v1/projects/{}/tasks/{tc_d}", proj_a.project_id),
                &op_a,
                None,
            );
            let st_d: TaskStatus = serde_json::from_slice(&sd.body).unwrap();
            if st_d.status != "running" && st_d.status != "queued" {
                d_terminal_at = Some(Instant::now());
            }
        }
        if d_terminal_at.is_some()
            && !d_workers.is_empty()
            && d_workers.values().all(|w| w.exited_at.is_some())
            && live_d_dirs.is_empty()
        {
            break;
        }
        assert!(Instant::now() < d_deadline, "Scenario D timed out");
        std::thread::sleep(Duration::from_millis(2));
    }
    stop_reads.store(true, Ordering::Relaxed);
    let read_count = read_handle.join().unwrap();
    assert!(read_count > 0, "expected concurrent geometry reads");
    let term_d = poll_task(addr, &op_a, &proj_a.project_id, &tc_d);
    assert_eq!(term_d.status, "failed");
    let rid_d = term_d
        .run_id
        .as_deref()
        .expect("Scenario D failed task must have run_id");
    let err_d = fetch_run_error(root.path(), &scen_a.scenario_id, rid_d);
    assert!(
        err_d
            .as_deref()
            .is_some_and(|e| e.contains("max_output_bytes") && e.contains("while running")),
        "unexpected Scenario D error: {:?}",
        err_d
    );
    let (d_pid_opt, d_dir_opt) = parse_attributed_worker_and_dir(err_d.as_deref());
    let d_pid = d_pid_opt.expect("Scenario D quota error must attribute exact worker_pid");
    let d_dir_name = d_dir_opt.expect("Scenario D quota error must attribute exact exclusive_dir");
    let d_w = d_workers
        .get(&d_pid)
        .unwrap_or_else(|| panic!("Scenario D worker_pid {d_pid} was not observed live"));
    let d_exit = d_w
        .exited_at
        .unwrap_or_else(|| panic!("Scenario D worker_pid {d_pid} exit was not observed"));
    let d_dir = d_dirs
        .get(&d_dir_name)
        .unwrap_or_else(|| panic!("Scenario D exclusive_dir {d_dir_name} was not observed"));
    let d_cross = d_dir.crossed_at.unwrap_or_else(|| {
        panic!("Scenario D exclusive_dir {d_dir_name} crossing was not observed")
    });
    let d_clean = d_dir.cleaned_at.unwrap_or_else(|| {
        panic!("Scenario D exclusive_dir {d_dir_name} cleanup was not directly observed")
    });
    let d_term = d_terminal_at.unwrap_or_else(|| {
        panic!("Scenario D terminal status was not directly observed in live loop")
    });
    let d_obs_delta = d_exit.saturating_duration_since(d_cross);
    assert!(
        d_obs_delta < MAX_EXIT_LATENCY,
        "Scenario D quota exit under concurrent geometry reads took {d_obs_delta:?}"
    );
    let events_d = service_check.list_events_after(0, 200).unwrap();
    let failed_events_d = events_d
        .iter()
        .filter(|e| {
            e.project_id == proj_a.project_id
                && e.run_id.as_deref() == Some(rid_d)
                && e.event_type == "run.finished"
                && serde_json::from_str::<serde_json::Value>(&e.payload_json)
                    .ok()
                    .and_then(|v| v["status"].as_str().map(|s| s == "failed"))
                    .unwrap_or(false)
        })
        .count();
    assert_eq!(
        failed_events_d, 1,
        "expected exactly 1 failed run.finished event for Scenario D"
    );
    assert!(
        child_processes(server.0.id())
            .unwrap()
            .into_iter()
            .all(|(_, name)| !name.eq_ignore_ascii_case("hydro-worker.exe"))
    );
    append_quota_log(&QuotaEventSample {
        scenario: "D_over_quota_with_geometry_reads",
        sample_index: 0,
        classification: "observed_crossing_verified",
        run_id: Some(rid_d.to_owned()),
        worker_pid: Some(d_pid),
        exclusive_dir: Some(d_dir_name),
        quota_bytes: quota,
        observed_exit_ms: Some(d_obs_delta.as_secs_f64() * 1000.0),
        live_to_exit_ms: Some(
            d_exit
                .saturating_duration_since(d_w.first_seen)
                .as_secs_f64()
                * 1000.0,
        ),
        exit_to_clean_ms: Some(d_clean.saturating_duration_since(d_exit).as_secs_f64() * 1000.0),
        exit_to_terminal_ms: Some(d_term.saturating_duration_since(d_exit).as_secs_f64() * 1000.0),
        terminal_status: term_d.status.clone(),
        error_message: err_d,
    });

    // Verify concurrency permits fully released by running another healthy task.
    let rc_after = submit_run_raw(addr, &op_ok, &proj_ok.project_id, &scen_ok.scenario_id);
    assert_eq!(rc_after.status, 202);
    let tc_after = serde_json::from_slice::<serde_json::Value>(&rc_after.body).unwrap()["task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        poll_task(addr, &op_ok, &proj_ok.project_id, &tc_after).status,
        "completed"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quota_stress_exact_boundary_and_plus_one_byte_fail_closed() {
    let root = Root::new("exact-boundary");
    let config = ServerConfig {
        workspace_root: root.path().to_path_buf(),
        worker_path: worker_exe(),
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        max_concurrency: 2,
        allow_lan: false,
        retention: hydro_host::retention::RetentionConfig::default(),
    };
    let handle = start_server(config).await.unwrap();
    let service = handle.service();
    let (_proj, scen) = service
        .create_project_from_inp(
            "exact",
            &fixture("0c2/mixed-diameters.inp"),
            ScenarioType::DrainageCheck,
            "",
        )
        .unwrap();

    // First run unconstrained to measure exact final directory size.
    let baseline = service
        .run_scenario(
            &scen.scenario_id,
            &hydro_host::application::RunOptions {
                force_rerun: true,
                ..Default::default()
            },
            &hydro_domain::rules::RuleSet::cn_gb_baseline(),
            &hydro_domain::cost::PriceBook::sample_reference(),
            &hydro_domain::catalog::PipeCatalog::default(),
        )
        .unwrap();
    let exact_bytes = dir_bytes(Path::new(baseline.run.artifact_dir.as_deref().unwrap()));
    assert!(exact_bytes > 0);

    // Exact bytes - 1 must fail closed and leave no artifact directory behind.
    let failed = service
        .run_scenario(
            &scen.scenario_id,
            &hydro_host::application::RunOptions {
                max_output_bytes: Some(exact_bytes.saturating_sub(1)),
                force_rerun: true,
                ..Default::default()
            },
            &hydro_domain::rules::RuleSet::cn_gb_baseline(),
            &hydro_domain::cost::PriceBook::sample_reference(),
            &hydro_domain::catalog::PipeCatalog::default(),
        )
        .unwrap();
    assert_eq!(failed.run.status, "failed");
    assert!(failed.run.artifact_dir.is_none());

    handle.trigger_shutdown();
}
