//! Phase 0D7 control acceptance: a single short SWMM timeout and an explicit
//! cancellation must leave no readable success result, and a subsequent default
//! run on the same scenario must succeed with the real worker and repository fixture.
#![cfg(windows)]

use hydro_domain::catalog::PipeCatalog;
use hydro_domain::cost::PriceBook;
use hydro_domain::rules::{RuleSet, ScenarioType};
use hydro_host::application::{RunOptions, WorkspaceService};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

fn worker_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_hydro-worker"))
}

fn repo_root() -> PathBuf {
    fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap()
}

fn fixture(relative: &str) -> PathBuf {
    repo_root().join("fixtures").join(relative)
}

struct TempWorkspace(PathBuf);

impl TempWorkspace {
    fn new(case: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let base = repo_root().join("target").join("tmp").join("d7-control");
        fs::create_dir_all(&base).unwrap();
        let path = base.join(format!(
            "0d7-control-{case}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        assert!(
            path.to_string_lossy().is_ascii(),
            "workspace must be ASCII: {}",
            path.display()
        );
        Self(path)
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

fn assert_no_readable_success(
    service: &WorkspaceService,
    scenario_id: &str,
    result: &hydro_host::application::RunResult,
    expected_status: &str,
) {
    assert_eq!(
        result.run.status, expected_status,
        "run {} status={} error={:?}",
        result.run.run_id, result.run.status, result.run.error_message
    );
    assert!(
        result.run.error_message.is_some(),
        "controlled run {} must record an error",
        result.run.run_id
    );
    assert!(
        result.run.facts_path.is_none(),
        "controlled run {} must not expose facts.json",
        result.run.run_id
    );
    assert!(
        result.run.manifest_json.is_none(),
        "controlled run {} must not expose a manifest",
        result.run.run_id
    );
    assert!(
        result.run.simulation_key.is_none(),
        "controlled run {} must not publish a simulation key",
        result.run.run_id
    );
    if let Some(artifact_dir) = result.run.artifact_dir.as_deref() {
        let artifact_dir = Path::new(artifact_dir);
        assert!(
            !artifact_dir.join("facts.json").is_file(),
            "controlled run {} left readable facts.json in {}",
            result.run.run_id,
            artifact_dir.display()
        );
        assert!(
            !artifact_dir.join("manifest.json").is_file(),
            "controlled run {} left readable manifest.json in {}",
            result.run.run_id,
            artifact_dir.display()
        );
        if let Ok(response) = fs::read_to_string(artifact_dir.join("response.json")) {
            let response: serde_json::Value =
                serde_json::from_str(&response).expect("worker response must be valid JSON");
            assert_ne!(
                response["status"], "Success",
                "controlled run {} left a successful response.json",
                result.run.run_id
            );
        }
    }
    let error = service
        .get_run_result_meta(scenario_id, &result.run.run_id)
        .expect_err("controlled run must not expose readable result metadata");
    let message = error.to_string();
    assert!(
        message.contains("not a completed successful run"),
        "unexpected metadata error for {}: {message}",
        result.run.run_id
    );
}

#[test]
fn swmm_timeout_and_cancel_leave_no_result_and_default_run_succeeds() {
    let root = TempWorkspace::new("swmm");
    let service = Arc::new(WorkspaceService::open(root.path(), worker_exe()).unwrap());
    // Make the real simulation long enough for both controls on fast machines.
    // Keep the original hourly report interval so output remains small.
    let fixture_path = root.path().join("control.inp");
    let source = fs::read_to_string(fixture("0a4/Example1.inp")).unwrap();
    let slow = source.replace("ROUTING_STEP         0:01:00", "ROUTING_STEP         0.2");
    assert_ne!(slow, source);
    fs::write(&fixture_path, slow).unwrap();
    let (project, scenario) = service
        .create_project_from_inp("0d7-swmm", &fixture_path, ScenarioType::DrainageCheck, "")
        .unwrap();
    assert!(project.engine.eq_ignore_ascii_case("swmm"));
    let scenario_id = scenario.scenario_id.clone();

    // 1. One short wall-clock timeout while the real SWMM solver is running.
    let timeout_options = RunOptions {
        timeout: Some(Duration::from_millis(100)),
        ..RunOptions::default()
    };
    let started = Instant::now();
    let timed_out = service
        .run_scenario(
            &scenario_id,
            &timeout_options,
            &RuleSet::cn_gb_baseline(),
            &PriceBook::sample_reference(),
            &PipeCatalog::default(),
        )
        .expect("short timeout must still return a persisted RunResult");
    let timeout_elapsed = started.elapsed();
    assert_no_readable_success(&service, &scenario_id, &timed_out, "timed_out");
    assert!(
        timeout_elapsed < Duration::from_secs(10),
        "short timeout took too long: {timeout_elapsed:?}"
    );

    // 2. Explicit cancellation of a second run on the same scenario.
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_flag = Arc::clone(&cancel);
    let cancel_service = Arc::clone(&service);
    let cancel_scenario = scenario_id.clone();
    let handle = thread::spawn(move || {
        let options = RunOptions {
            timeout: Some(Duration::from_secs(60)),
            ..RunOptions::default()
        };
        let started = Instant::now();
        let result = cancel_service
            .run_scenario_cancellable(
                &cancel_scenario,
                &options,
                &RuleSet::cn_gb_baseline(),
                &PriceBook::sample_reference(),
                &PipeCatalog::default(),
                Some(cancel_flag.as_ref()),
            )
            .expect("cancelled run must still return a persisted RunResult");
        (result, started.elapsed())
    });
    // Wait for the worker to open its report before requesting cancellation.
    let deadline = Instant::now() + Duration::from_secs(10);
    let runs = root.path().join("runs");
    while !fs::read_dir(&runs).unwrap().flatten().any(|entry| {
        entry.path().join("model.rpt").exists()
            && Some(entry.path().as_path()) != timed_out.run.artifact_dir.as_deref().map(Path::new)
    }) {
        assert!(
            !handle.is_finished() && Instant::now() < deadline,
            "worker never opened its report"
        );
        thread::sleep(Duration::from_millis(5));
    }
    cancel.store(true, Ordering::Release);
    let (cancelled, cancel_elapsed) = handle.join().expect("cancel thread panicked");
    assert_no_readable_success(&service, &scenario_id, &cancelled, "cancelled");
    assert!(
        cancel_elapsed < Duration::from_secs(30),
        "cancellation took too long: {cancel_elapsed:?}"
    );

    // 3. The next default run (no timeout override, no forced rerun) must succeed.
    let default_run = service
        .run_scenario(
            &scenario_id,
            &RunOptions::default(),
            &RuleSet::cn_gb_baseline(),
            &PriceBook::sample_reference(),
            &PipeCatalog::default(),
        )
        .expect("default SWMM run must succeed after controlled failures");
    assert_eq!(
        default_run.run.status, "success",
        "default run failed: {:?}",
        default_run.run.error_message
    );
    assert!(default_run.run.error_message.is_none());
    assert!(default_run.run.simulation_key.is_some());
    assert!(
        default_run
            .run
            .facts_path
            .as_deref()
            .is_some_and(|path| Path::new(path).is_file()),
        "default run must expose readable facts.json"
    );
    assert!(default_run.run.manifest_json.is_some());
    let (meta, _) = service
        .get_run_result_meta(&scenario_id, &default_run.run.run_id)
        .expect("default run must expose readable result metadata");
    assert_eq!(meta.scenario_id, scenario_id);
    assert_eq!(meta.run_id, default_run.run.run_id);
    assert!(meta.frame_count > 0, "default run produced no frames");
    assert_eq!(meta.engine.to_ascii_lowercase(), "swmm");
    assert_eq!(
        meta.frame_count,
        meta.time_seconds.len() as u32,
        "result timeline must be consistent"
    );

    eprintln!(
        "phase_0d7_control: timed_out={} ({} ms), cancelled={} ({} ms), default={} frames={}",
        timed_out.run.run_id,
        timeout_elapsed.as_millis(),
        cancelled.run.run_id,
        cancel_elapsed.as_millis(),
        default_run.run.run_id,
        meta.frame_count
    );
}
