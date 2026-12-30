//! Phase 0D3 real Tauri IPC tests for `compare_observations` and `export_report_pdf`.
//!
//! These tests drive the production Tauri commands through `MockRuntime` WebView IPC,
//! backed by an isolated temporary workspace and a freshly spawned loopback `hydro-server`.
//! They cover real solver output readback, wrong-project rejection, permission/path
//! rejection, PDF error paths, and a real Typst PDF export when `HYDRO_TYPST_CLI` is set.

use crate::commands;
use crate::state::AppState;
use hydro_domain::catalog::PipeCatalog;
use hydro_domain::cost::PriceBook;
use hydro_domain::rules::RuleSet;
use hydro_host::application::calibration::{CalibrationRequest, CalibrationResponse};
use hydro_host::client::{ExportReportPdfResponse, HydroServerClient, RunAdminRequest};
use hydro_host::result_store::{ElementSeriesResponse, ResultMeta};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use tauri::ipc::{CallbackFn, InvokeBody};
use tauri::test::MockRuntime;
use tauri::webview::InvokeRequest;

fn repo_root() -> PathBuf {
    fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.."))
        .expect("repository root must exist")
}

struct TempWorkspace {
    path: PathBuf,
}

impl TempWorkspace {
    fn new(name: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let tmp_root = repo_root().join("target").join("tmp");
        fs::create_dir_all(&tmp_root).expect("create repository target/tmp");
        let path = tmp_root.join(format!(
            "d4-F-ipc-{name}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create isolated temporary workspace");
        Self { path }
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn locate_server_binary(repo_root: &Path) -> PathBuf {
    let exe_name = format!("hydro-server{}", std::env::consts::EXE_SUFFIX);
    let profiles: [&str; 2] = if cfg!(debug_assertions) {
        ["debug", "release"]
    } else {
        ["release", "debug"]
    };
    for profile in profiles {
        let candidate = repo_root.join("target").join(profile).join(&exe_name);
        if candidate.is_file() {
            return candidate;
        }
    }
    panic!(
        "hydro-server binary not found: {}",
        repo_root.join("target/debug").join(exe_name).display()
    );
}

fn build_isolated_app_state(repo_root: &Path, workspace_root: &Path) -> (Arc<AppState>, bool) {
    let rules_path = repo_root.join("templates/rules/cn-gb-baseline.json");
    let rules_text = fs::read_to_string(&rules_path)
        .unwrap_or_else(|error| panic!("read ruleset {}: {error}", rules_path.display()));
    let ruleset = RuleSet::from_json_str(&rules_text).expect("valid baseline ruleset JSON");

    let price_path = repo_root.join("templates/rules/price-book-sample.json");
    let price_text = fs::read_to_string(&price_path)
        .unwrap_or_else(|error| panic!("read price book {}: {error}", price_path.display()));
    let price_book = PriceBook::from_json_str(&price_text).expect("valid sample price book JSON");

    let server_bin = locate_server_binary(repo_root);
    let worker_bin = repo_root
        .join("target")
        .join(if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        })
        .join(format!("hydro-worker{}", std::env::consts::EXE_SUFFIX));

    let (client, spawned) =
        HydroServerClient::connect_or_spawn(workspace_root, &server_bin, &worker_bin)
            .unwrap_or_else(|error| panic!("spawn isolated hydro-server failed: {error}"));

    let state = AppState {
        client: Arc::new(client),
        repo_root: repo_root.to_path_buf(),
        workspace_root: workspace_root.to_path_buf(),
        worker_path: worker_bin,
        template_docx_path: repo_root.join("templates/reports/hydro-calc-book-template.docx"),
        ruleset,
        price_book,
        catalog: PipeCatalog::default(),
    };
    (Arc::new(state), spawned)
}

struct IsolatedServerGuard {
    state: Option<Arc<AppState>>,
}

impl IsolatedServerGuard {
    fn new(state: Arc<AppState>) -> Self {
        Self { state: Some(state) }
    }

    fn shutdown(&mut self) {
        if let Some(state) = self.state.take() {
            state
                .client
                .shutdown_server()
                .expect("shutdown isolated temporary hydro-server");
        }
    }
}

impl Drop for IsolatedServerGuard {
    fn drop(&mut self) {
        if let Some(state) = self.state.take() {
            let _ = state.client.shutdown_server();
        }
    }
}

fn invoke_json<W: AsRef<tauri::Webview<MockRuntime>>>(
    webview: &W,
    cmd: &str,
    body: Value,
) -> Result<Value, Value> {
    let request = InvokeRequest {
        cmd: cmd.to_owned(),
        callback: CallbackFn(0),
        error: CallbackFn(1),
        url: if cfg!(any(windows, target_os = "android")) {
            "http://tauri.localhost"
        } else {
            "tauri://localhost"
        }
        .parse()
        .expect("valid webview origin URL"),
        body: InvokeBody::Json(body),
        headers: Default::default(),
        invoke_key: tauri::test::INVOKE_KEY.to_owned(),
    };
    tauri::test::get_ipc_response(webview, request).map(|response| {
        response
            .deserialize::<Value>()
            .expect("Tauri IPC response must be valid JSON")
    })
}

fn build_ipc_app(
    state: Arc<AppState>,
) -> (tauri::App<MockRuntime>, tauri::WebviewWindow<MockRuntime>) {
    let app = tauri::test::mock_builder()
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            commands::create_project_from_inp,
            commands::run_scenario,
            commands::cancel_scenario_run,
            commands::get_result_meta,
            commands::get_result_series,
            commands::compare_observations,
            commands::export_report_pdf,
        ])
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .expect("build headless Tauri MockRuntime app");
    let webview = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .expect("create mock webview for IPC");
    (app, webview)
}

struct SolvedNet1 {
    project_id: String,
    scenario_id: String,
    run_id: String,
    meta: ResultMeta,
    series: ElementSeriesResponse,
}

fn create_and_solve_net1<W: AsRef<tauri::Webview<MockRuntime>>>(
    webview: &W,
    root: &Path,
) -> SolvedNet1 {
    let inp_path = root.join("fixtures/0a2/Net1.inp");
    let created = invoke_json(
        webview,
        "create_project_from_inp",
        json!({
            "name": "0D3 IPC Net1",
            "inpPath": inp_path.to_string_lossy(),
            "scenarioType": "Normal",
            "notes": "phase 0d3 ipc",
        }),
    )
    .expect("create_project_from_inp IPC");
    let project_id = created["project"]["project_id"]
        .as_str()
        .expect("project_id")
        .to_owned();
    let scenario_id = created["root_scenario"]["scenario_id"]
        .as_str()
        .expect("scenario_id")
        .to_owned();

    let run = invoke_json(
        webview,
        "run_scenario",
        json!({ "scenarioId": scenario_id, "request": null }),
    )
    .expect("run_scenario IPC");
    assert_eq!(run["run"]["status"], "success", "Net1 run must succeed");
    let run_id = run["run"]["run_id"].as_str().expect("run_id").to_owned();

    let meta_value = invoke_json(
        webview,
        "get_result_meta",
        json!({ "scenarioId": scenario_id, "runId": run_id }),
    )
    .expect("get_result_meta IPC");
    let meta: ResultMeta = serde_json::from_value(meta_value).expect("ResultMeta response shape");
    assert_eq!(meta.project_id, project_id);
    assert_eq!(meta.scenario_id, scenario_id);
    assert_eq!(meta.run_id, run_id);

    let metric = meta
        .metrics
        .iter()
        .find(|spec| spec.metric == "pressure_mpa" && spec.covered_count > 0)
        .expect("Net1 must expose pressure_mpa");
    let series_value = invoke_json(
        webview,
        "get_result_series",
        json!({
            "scenarioId": scenario_id,
            "runId": run_id,
            "metric": metric.metric,
            "element": "10",
        }),
    )
    .expect("get_result_series IPC");
    let series: ElementSeriesResponse =
        serde_json::from_value(series_value).expect("ElementSeriesResponse shape");
    assert_eq!(series.unit, metric.unit);
    assert!(series.points.len() >= 4);
    SolvedNet1 {
        project_id,
        scenario_id,
        run_id,
        meta,
        series,
    }
}

fn build_csv(rows: &[(i64, f64)]) -> String {
    let mut text = String::from("time_seconds,value\r\n");
    for (time, value) in rows {
        text.push_str(&format!("{time},{value}\r\n"));
    }
    text
}

#[test]
fn phase_0d3_ipc_compare_observations_real_service_and_wrong_project_rejected() {
    let root = repo_root();
    let workspace = TempWorkspace::new("calibration");
    let (app_state, spawned) = build_isolated_app_state(&root, &workspace.path);
    let mut server_guard = IsolatedServerGuard::new(Arc::clone(&app_state));
    assert!(
        spawned,
        "isolated workspace must spawn its own hydro-server"
    );
    let (_app, webview) = build_ipc_app(Arc::clone(&app_state));

    let solved = create_and_solve_net1(&webview, &root);
    let finite: Vec<(i64, f64)> = solved
        .series
        .points
        .iter()
        .filter_map(|point| point.value.map(|value| (point.time_seconds, value)))
        .collect();
    assert!(finite.len() >= 4);
    let deltas = [0.05_f64, -0.02, 0.01, 0.0];
    let rows: Vec<(i64, f64)> = finite
        .iter()
        .take(4)
        .zip(deltas)
        .map(|((time, simulated), delta)| (*time, *simulated + delta))
        .collect();
    let request = CalibrationRequest {
        project_id: solved.project_id.clone(),
        scenario_id: solved.scenario_id.clone(),
        run_id: solved.run_id.clone(),
        model_hash: solved.meta.model_hash.clone(),
        metric: solved.series.metric.clone(),
        element_id: solved.series.element_id.clone(),
        unit: solved.series.unit.clone(),
        csv: build_csv(&rows),
    };

    let response_value = invoke_json(
        &webview,
        "compare_observations",
        json!({ "request": request }),
    )
    .expect("compare_observations IPC must reach the real service");
    let response: CalibrationResponse =
        serde_json::from_value(response_value).expect("CalibrationResponse shape");
    assert_eq!(response.project_id, solved.project_id);
    assert_eq!(response.scenario_id, solved.scenario_id);
    assert_eq!(response.run_id, solved.run_id);
    assert_eq!(response.model_hash, solved.meta.model_hash);
    assert_eq!(response.metric, solved.series.metric);
    assert_eq!(response.element_id, solved.series.element_id);
    assert_eq!(response.unit, solved.series.unit);
    assert_eq!(response.observation_count, 4);
    assert_eq!(response.matched_count, 4);
    assert!(response.source_hash.starts_with("blake3:"));
    assert_eq!(response.points.len(), solved.series.points.len());

    // Readback: returned simulated values and observation timestamps must match the
    // persisted result series and the submitted CSV.
    let observed: std::collections::BTreeMap<i64, f64> = rows.iter().copied().collect();
    for point in &response.points {
        let persisted = solved
            .series
            .points
            .iter()
            .find(|item| item.time_seconds == point.time_seconds)
            .expect("response time must exist in persisted series");
        assert_eq!(point.simulated, persisted.value);
        assert_eq!(point.observed, observed.get(&point.time_seconds).copied());
    }
    let errors: Vec<f64> = rows
        .iter()
        .map(|(time, value)| {
            let simulated = finite
                .iter()
                .find(|(t, _)| t == time)
                .map(|(_, value)| *value)
                .expect("simulated point");
            simulated - value
        })
        .collect();
    let expected_rmse = (errors.iter().map(|e| e * e).sum::<f64>() / 4.0).sqrt();
    let expected_bias = errors.iter().sum::<f64>() / 4.0;
    assert!((response.rmse - expected_rmse).abs() < 1e-9);
    assert!((response.bias - expected_bias).abs() < 1e-9);

    // Wrong project must be rejected by the real service (403).
    let mut wrong_project = request.clone();
    wrong_project.project_id = "no-such-project".to_owned();
    let error = invoke_json(
        &webview,
        "compare_observations",
        json!({ "request": wrong_project }),
    )
    .expect_err("wrong project must be rejected");
    let error_text = error.to_string();
    assert!(
        error_text.contains("403") || error_text.contains("does not belong to project"),
        "unexpected wrong-project error: {error_text}"
    );

    server_guard.shutdown();
}

#[test]
fn phase_0d3_ipc_export_report_pdf_rejects_unsafe_path_and_missing_scenario() {
    let root = repo_root();
    let workspace = TempWorkspace::new("pdf-errors");
    let (app_state, spawned) = build_isolated_app_state(&root, &workspace.path);
    let mut server_guard = IsolatedServerGuard::new(Arc::clone(&app_state));
    assert!(spawned);
    let (_app, webview) = build_ipc_app(Arc::clone(&app_state));
    let solved = create_and_solve_net1(&webview, &root);

    // Path safety / permission: protected private directory must be rejected.
    let private_path = workspace.path.join("60-私密").join("report.pdf");
    let error = invoke_json(
        &webview,
        "export_report_pdf",
        json!({
            "targetScenarioId": solved.scenario_id,
            "baseScenarioId": null,
            "reportTitle": "0D3 PDF",
            "authorNote": "ipc",
            "defaultSeries": null,
            "outputPath": private_path.to_string_lossy(),
        }),
    )
    .expect_err("protected private directory must be rejected");
    let error_text = error.to_string();
    assert!(
        error_text.contains("unsafe") || error_text.contains("protected private"),
        "unexpected unsafe-path error: {error_text}"
    );
    assert!(!private_path.exists());

    // Missing scenario must fail cleanly instead of writing a PDF.
    let error = invoke_json(
        &webview,
        "export_report_pdf",
        json!({
            "targetScenarioId": "no-such-scenario",
            "baseScenarioId": null,
            "reportTitle": "0D3 PDF",
            "authorNote": "ipc",
            "defaultSeries": null,
            "outputPath": null,
        }),
    )
    .expect_err("missing scenario must be rejected");
    let error_text = error.to_string();
    assert!(
        error_text.contains("404") || error_text.contains("not found"),
        "unexpected missing-scenario error: {error_text}"
    );

    server_guard.shutdown();
}

fn configured_typst_cli() -> Option<PathBuf> {
    let raw = std::env::var("HYDRO_TYPST_CLI").ok()?;
    let path = PathBuf::from(raw);
    path.is_file().then_some(path)
}

#[test]
fn phase_0d3_ipc_export_report_pdf_success_unique_defaults_and_readback() {
    let Some(_typst_cli) = configured_typst_cli() else {
        eprintln!(
            "skip: set HYDRO_TYPST_CLI to a trusted Typst CLI to run real PDF export IPC success"
        );
        return;
    };
    let root = repo_root();
    let workspace = TempWorkspace::new("pdf-success");
    let (app_state, spawned) = build_isolated_app_state(&root, &workspace.path);
    let mut server_guard = IsolatedServerGuard::new(Arc::clone(&app_state));
    assert!(spawned);
    let (_app, webview) = build_ipc_app(Arc::clone(&app_state));
    let solved = create_and_solve_net1(&webview, &root);

    let first_value = invoke_json(
        &webview,
        "export_report_pdf",
        json!({
            "targetScenarioId": solved.scenario_id,
            "baseScenarioId": null,
            "reportTitle": "0D3 PDF 计算书",
            "authorNote": "phase 0d3 ipc",
            "defaultSeries": null,
            "outputPath": null,
        }),
    )
    .expect("export_report_pdf IPC success");
    let first: ExportReportPdfResponse =
        serde_json::from_value(first_value).expect("ExportReportPdfResponse shape");
    assert_eq!(first.renderer_name, "typst-pdf");
    assert!(first.figure_count > 0);
    assert_eq!(first.report_title, "0D3 PDF 计算书");
    let first_path = PathBuf::from(&first.pdf_path);
    assert!(
        first_path.is_file(),
        "PDF must exist at {}",
        first_path.display()
    );
    assert_eq!(first_path.extension().and_then(|e| e.to_str()), Some("pdf"));
    assert_eq!(
        first_path
            .parent()
            .and_then(|parent| parent.file_name())
            .and_then(|name| name.to_str()),
        Some("exports"),
        "default PDF export must be written under <workspace_root>/exports"
    );
    let bytes = fs::read(&first_path).expect("read exported PDF");
    assert!(bytes.starts_with(b"%PDF-"), "PDF magic header");
    assert!(bytes.len() > 4096, "PDF should contain rendered pages");
    assert!(
        String::from_utf8_lossy(&bytes).contains("%%EOF"),
        "PDF should be complete"
    );

    // Readback: report.exported event must distinguish pdf_path and not docx_path.
    let events = app_state
        .client
        .fetch_events_after(0, 1000)
        .expect("read back workspace events");
    let exported_event = events
        .iter()
        .rev()
        .find(|event| event.event_type == "report.exported")
        .expect("report.exported event must be persisted");
    let payload: Value =
        serde_json::from_str(&exported_event.payload_json).expect("event payload JSON");
    assert_eq!(payload["pdf_path"], first.pdf_path);
    assert!(payload.get("docx_path").is_none());
    assert_eq!(payload["renderer"], "typst-pdf");
    assert_eq!(payload["report_id"], first.report_id);

    // Default file names must be unique across repeated exports.
    let second_value = invoke_json(
        &webview,
        "export_report_pdf",
        json!({
            "targetScenarioId": solved.scenario_id,
            "baseScenarioId": null,
            "reportTitle": "0D3 PDF 计算书",
            "authorNote": "phase 0d3 ipc",
            "defaultSeries": null,
            "outputPath": null,
        }),
    )
    .expect("second export_report_pdf IPC success");
    let second: ExportReportPdfResponse =
        serde_json::from_value(second_value).expect("ExportReportPdfResponse shape");
    assert_ne!(first.pdf_path, second.pdf_path);
    assert!(PathBuf::from(&second.pdf_path).is_file());

    // Explicit non-pdf suffix is constrained to `.pdf`.
    let explicit = workspace.path.join("explicit-report.txt");
    let third_value = invoke_json(
        &webview,
        "export_report_pdf",
        json!({
            "targetScenarioId": solved.scenario_id,
            "baseScenarioId": null,
            "reportTitle": "0D3 PDF 计算书",
            "authorNote": "phase 0d3 ipc",
            "defaultSeries": null,
            "outputPath": explicit.to_string_lossy(),
        }),
    )
    .expect("explicit output_path export_report_pdf IPC success");
    let third: ExportReportPdfResponse =
        serde_json::from_value(third_value).expect("ExportReportPdfResponse shape");
    let third_path = PathBuf::from(&third.pdf_path);
    assert_eq!(third_path.extension().and_then(|e| e.to_str()), Some("pdf"));
    assert!(third_path.is_file());
    assert!(!explicit.exists(), "non-pdf path must not be written");

    server_guard.shutdown();
}

#[test]
fn phase_0d3_ipc_cancel_scenario_run_scoped_nonblocking_and_timeout_preserved() {
    let root = repo_root();
    let workspace = TempWorkspace::new("cancel-run");
    let (app_state, spawned) = build_isolated_app_state(&root, &workspace.path);
    let mut server_guard = IsolatedServerGuard::new(Arc::clone(&app_state));
    assert!(spawned);
    let (_app, webview) = build_ipc_app(Arc::clone(&app_state));

    // Build a deliberately slow SWMM project in the isolated workspace.
    let source = fs::read_to_string(root.join("fixtures/0c2/mixed-diameters.inp"))
        .expect("read slow fixture source");
    let slow = source
        .replace("END_DATE 01/01/2024", "END_DATE 04/01/2024")
        .replace("ROUTING_STEP 5", "ROUTING_STEP 1");
    assert_ne!(slow, source);
    let slow_path = workspace.path.join("long.inp");
    fs::write(&slow_path, slow).expect("write slow fixture");
    let created = invoke_json(
        &webview,
        "create_project_from_inp",
        json!({
            "name": "IPC cancel token",
            "inpPath": slow_path.to_string_lossy(),
            "scenarioType": "DesignStorm",
            "notes": "phase 0d3 ipc cancel",
        }),
    )
    .expect("create_project_from_inp IPC");
    let scenario_id = created["root_scenario"]["scenario_id"]
        .as_str()
        .expect("scenario_id")
        .to_owned();

    // 1. Top-level cancelToken is accepted and the existing timeout still applies.
    let timed_out = invoke_json(
        &webview,
        "run_scenario",
        json!({
            "scenarioId": scenario_id,
            "request": { "timeout_seconds": 1 },
            "cancelToken": "ipc-timeout-token",
        }),
    )
    .expect("run_scenario with top-level cancelToken IPC");
    assert_eq!(timed_out["run"]["status"], "timed_out");
    let after_timeout = invoke_json(
        &webview,
        "cancel_scenario_run",
        json!({ "cancelToken": "ipc-timeout-token" }),
    )
    .expect("cancel_scenario_run after timeout IPC");
    assert_eq!(after_timeout, json!(false));

    // 2. Cancel an in-flight run through IPC by its own token.
    let runs_dir = workspace.path.join("runs");
    let existing_reports: std::collections::HashSet<PathBuf> = fs::read_dir(&runs_dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.join("model.rpt").exists())
                .collect()
        })
        .unwrap_or_default();
    let run_client = Arc::clone(&app_state.client);
    let run_scenario = scenario_id.clone();
    let token = "ipc-cancel-token";
    let handle = thread::spawn(move || {
        run_client.run_scenario(
            &run_scenario,
            &RunAdminRequest {
                timeout_seconds: Some(60),
                cancel_token: Some(token.to_owned()),
                ..RunAdminRequest::default()
            },
        )
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    while !fs::read_dir(&runs_dir).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            let path = entry.path();
            !existing_reports.contains(&path) && path.join("model.rpt").exists()
        })
    }) {
        assert!(
            !handle.is_finished() && Instant::now() < deadline,
            "worker never opened its report"
        );
        thread::sleep(Duration::from_millis(10));
    }

    let unknown = invoke_json(
        &webview,
        "cancel_scenario_run",
        json!({ "cancelToken": "no-such-token" }),
    )
    .expect("unknown cancel token IPC");
    assert_eq!(unknown, json!(false));
    let empty = invoke_json(
        &webview,
        "cancel_scenario_run",
        json!({ "cancelToken": "   " }),
    )
    .expect("empty cancel token IPC");
    assert_eq!(empty, json!(false));

    let cancel_started = Instant::now();
    let cancelled = invoke_json(
        &webview,
        "cancel_scenario_run",
        json!({ "cancelToken": token }),
    )
    .expect("cancel_scenario_run IPC");
    assert_eq!(cancelled, json!(true));
    assert!(
        cancel_started.elapsed() < Duration::from_secs(5),
        "cancel IPC must not block on the worker: {:?}",
        cancel_started.elapsed()
    );
    let result = handle
        .join()
        .expect("run thread panicked")
        .expect("cancelled run must return a persisted RunResult");
    assert_eq!(result.run.status, "cancelled");
    let late = invoke_json(
        &webview,
        "cancel_scenario_run",
        json!({ "cancelToken": token }),
    )
    .expect("late cancel_scenario_run IPC");
    assert_eq!(late, json!(false), "finished run must release its token");

    server_guard.shutdown();
}
