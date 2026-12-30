//! Service-level tests for per-run cancellation tokens on the admin run endpoint:
//! token-scoped cancellation, non-blocking concurrent cancel, duplicate-token
//! rejection, cleanup after completion, and preserved timeout behavior.
#![cfg(windows)]

use hydro_host::client::{ClientError, HydroServerClient, RunAdminRequest};
use hydro_host::server::{ServerConfig, start_server};
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

fn repo_root() -> PathBuf {
    fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap()
}

fn fixture(rel: &str) -> PathBuf {
    repo_root().join("fixtures").join(rel)
}

fn locate_worker_binary() -> PathBuf {
    let exe_name = format!("hydro-worker{}", std::env::consts::EXE_SUFFIX);
    if let Ok(raw) = std::env::var("HYDRO_WORKER_PATH") {
        let candidate = PathBuf::from(raw);
        if candidate.is_file() {
            return candidate;
        }
    }
    let profiles: [&str; 2] = if cfg!(debug_assertions) {
        ["debug", "release"]
    } else {
        ["release", "debug"]
    };
    for profile in profiles {
        let candidate = repo_root().join("target").join(profile).join(&exe_name);
        if candidate.is_file() {
            return candidate;
        }
    }
    panic!(
        "hydro-worker binary not found: {}",
        repo_root().join("target/debug").join(exe_name).display()
    );
}

struct TempWorkspace(PathBuf);

impl TempWorkspace {
    fn new(case: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let tmp_root = repo_root().join("target").join("tmp").join("cancel-run");
        fs::create_dir_all(&tmp_root).expect("create target/tmp/cancel-run");
        let dir = tmp_root.join(format!(
            "hydro-cancel-run-{case}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn attach_client(ws: &TempWorkspace) -> HydroServerClient {
    let (client, spawned) = HydroServerClient::connect_or_spawn(
        ws.path(),
        Path::new("hydro-server.exe"),
        Path::new("hydro-worker.exe"),
    )
    .unwrap();
    assert!(!spawned, "must reuse in-process running server");
    client
}

fn slow_fixture_text() -> String {
    let source = fs::read_to_string(fixture("0c2/mixed-diameters.inp")).unwrap();
    let slow = source
        .replace("END_DATE 01/01/2024", "END_DATE 04/01/2024")
        .replace("ROUTING_STEP 5", "ROUTING_STEP 1");
    assert_ne!(
        slow, source,
        "slow fixture must change duration/routing step"
    );
    slow
}

fn wait_for_report<T>(ws: &TempWorkspace, handle: &thread::JoinHandle<T>, deadline: Instant) {
    let runs = ws.path().join("runs");
    while !fs::read_dir(&runs).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|entry| entry.path().join("model.rpt").exists())
    }) {
        assert!(
            !handle.is_finished() && Instant::now() < deadline,
            "worker never opened its report"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn cancel_scenario_run_scoped_nonblocking_no_leak_and_timeout_preserved() {
    let ws = TempWorkspace::new("service");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let cfg = ServerConfig {
        workspace_root: ws.path().to_path_buf(),
        worker_path: locate_worker_binary(),
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        allow_lan: false,
        max_concurrency: 2,
        ..ServerConfig::default()
    };
    let running = rt.block_on(start_server(cfg)).unwrap();
    let client = Arc::new(attach_client(&ws));
    let cancel_client = Arc::new(attach_client(&ws));

    let source = ws.path().join("long.inp");
    fs::write(&source, slow_fixture_text()).unwrap();
    let created = client
        .create_project(
            "cancel-token",
            &source.to_string_lossy(),
            "DesignStorm",
            "cancel token test",
        )
        .expect("create slow project");
    let scenario_id = created.root_scenario.scenario_id;

    // Unknown, empty, whitespace and oversized tokens must be harmless no-ops.
    assert!(!cancel_client.cancel_scenario_run("no-such-token").unwrap());
    assert!(!cancel_client.cancel_scenario_run("").unwrap());
    assert!(!cancel_client.cancel_scenario_run("   ").unwrap());
    assert!(!cancel_client.cancel_scenario_run(&"x".repeat(257)).unwrap());

    // 1. Start an in-flight run bound to a cancel token.
    let token = "window-1-run-1";
    let run_client = Arc::new(attach_client(&ws));
    let run_scenario = scenario_id.clone();
    let handle = thread::spawn(move || {
        let request = RunAdminRequest {
            timeout_seconds: Some(60),
            cancel_token: Some(token.to_owned()),
            ..RunAdminRequest::default()
        };
        let started = Instant::now();
        let result = run_client.run_scenario(&run_scenario, &request);
        (result, started.elapsed())
    });
    wait_for_report(&ws, &handle, Instant::now() + Duration::from_secs(20));

    // 2. A second active run cannot reuse the same cancel token (prevents mis-kill).
    let duplicate = client
        .run_scenario(
            &scenario_id,
            &RunAdminRequest {
                cancel_token: Some(token.to_owned()),
                ..RunAdminRequest::default()
            },
        )
        .unwrap_err();
    match duplicate {
        ClientError::Status { status, .. } => assert_eq!(status, 409),
        other => panic!("duplicate active token must be rejected with 409, got {other}"),
    }

    // 3. Concurrent cancellation requests are non-blocking and both succeed.
    let started_cancel = Instant::now();
    let c1 = Arc::clone(&cancel_client);
    let c2 = Arc::clone(&cancel_client);
    let t1 = thread::spawn(move || {
        let started = Instant::now();
        (c1.cancel_scenario_run(token).unwrap(), started.elapsed())
    });
    let t2 = thread::spawn(move || {
        let started = Instant::now();
        (c2.cancel_scenario_run(token).unwrap(), started.elapsed())
    });
    let (first, first_elapsed) = t1.join().unwrap();
    let (second, second_elapsed) = t2.join().unwrap();
    assert!(first && second, "both concurrent cancels must find the run");
    assert!(
        first_elapsed < Duration::from_secs(5) && second_elapsed < Duration::from_secs(5),
        "cancel must not block on the worker: {first_elapsed:?}/{second_elapsed:?}"
    );
    let cancel_elapsed = started_cancel.elapsed();
    assert!(
        cancel_elapsed < Duration::from_secs(5),
        "concurrent cancel took too long: {cancel_elapsed:?}"
    );

    // 4. The run finishes as cancelled and releases its token (no leak / late mis-kill).
    let (result, run_elapsed) = handle.join().expect("run thread panicked");
    let cancelled = result.expect("cancelled run must still return a persisted RunResult");
    assert_eq!(
        cancelled.run.status, "cancelled",
        "run must report cancelled, error={:?}",
        cancelled.run.error_message
    );
    assert!(
        run_elapsed < Duration::from_secs(30),
        "cancellation took too long: {run_elapsed:?}"
    );
    assert!(
        !cancel_client.cancel_scenario_run(token).unwrap(),
        "finished run must release its cancel token"
    );

    // 5. Timeout behavior is preserved for admin runs.
    let timeout_started = Instant::now();
    let timed_out = client
        .run_scenario(
            &scenario_id,
            &RunAdminRequest {
                timeout_seconds: Some(1),
                ..RunAdminRequest::default()
            },
        )
        .expect("timed out run must still return a persisted RunResult");
    assert_eq!(
        timed_out.run.status, "timed_out",
        "timeout must still terminate the run, error={:?}",
        timed_out.run.error_message
    );
    assert!(
        timeout_started.elapsed() < Duration::from_secs(20),
        "timeout took too long: {:?}",
        timeout_started.elapsed()
    );

    // 6. Two active runs with distinct tokens: cancelling one token leaves the other alive.
    let second_source = ws.path().join("long-b.inp");
    fs::write(&second_source, slow_fixture_text()).unwrap();
    let created_b = client
        .create_project(
            "cancel-token-b",
            &second_source.to_string_lossy(),
            "DesignStorm",
            "cancel token isolation",
        )
        .expect("create second slow project");
    let scenario_b = created_b.root_scenario.scenario_id;
    let token_a = "window-a-run";
    let token_b = "window-b-run";
    let client_a = Arc::new(attach_client(&ws));
    let scenario_a_run = scenario_id.clone();
    let handle_a = thread::spawn(move || {
        client_a
            .run_scenario(
                &scenario_a_run,
                &RunAdminRequest {
                    timeout_seconds: Some(60),
                    cancel_token: Some(token_a.to_owned()),
                    ..RunAdminRequest::default()
                },
            )
            .expect("run A result")
    });
    let client_b = Arc::new(attach_client(&ws));
    let scenario_b_run = scenario_b.clone();
    let handle_b = thread::spawn(move || {
        client_b
            .run_scenario(
                &scenario_b_run,
                &RunAdminRequest {
                    timeout_seconds: Some(60),
                    cancel_token: Some(token_b.to_owned()),
                    ..RunAdminRequest::default()
                },
            )
            .expect("run B result")
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    while running.service().active_run_count() < 2 {
        assert!(Instant::now() < deadline, "two runs never became active");
        thread::sleep(Duration::from_millis(10));
    }
    // Give both workers time to open their report files before cancelling A.
    thread::sleep(Duration::from_millis(500));
    assert!(
        cancel_client.cancel_scenario_run(token_a).unwrap(),
        "token A must cancel run A"
    );
    let result_a = handle_a.join().expect("run A thread panicked");
    assert_eq!(result_a.run.status, "cancelled");
    assert!(
        !handle_b.is_finished(),
        "cancelling token A must not cancel the unrelated run B"
    );
    assert!(
        cancel_client.cancel_scenario_run(token_b).unwrap(),
        "run B must still be cancellable by its own token"
    );
    let result_b = handle_b.join().expect("run B thread panicked");
    assert_eq!(result_b.run.status, "cancelled");
    assert!(!cancel_client.cancel_scenario_run(token_a).unwrap());
    assert!(!cancel_client.cancel_scenario_run(token_b).unwrap());

    running.trigger_shutdown();
    rt.block_on(running.wait());
}
