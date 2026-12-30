//! Phase 0D3/0D4 service-level REST integration tests for observation calibration and
//! PDF report export: real `hydro-server` routes, real worker run, client roundtrip,
//! wrong-project and authorization rejection, payload budget, PDF error/success paths,
//! unique default filenames, and report.exported path-field audit evidence.
#![cfg(windows)]

use hydro_host::application::calibration::{CalibrationRequest, MAX_CALIBRATION_OBSERVATIONS};
use hydro_host::client::{ClientError, HydroServerClient, RunAdminRequest};
use hydro_host::result_store::{ElementSeriesResponse, ResultMeta};
use hydro_host::server::{ServerConfig, start_server};
use serde_json::{Value, json};
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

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
        let tmp_root = repo_root().join("target").join("tmp").join("d4-F");
        fs::create_dir_all(&tmp_root).expect("create target/tmp/d4-F");
        let dir = tmp_root.join(format!(
            "hydro-0d3-service-{case}-{}-{}",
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

fn start_client_on(
    ws: &TempWorkspace,
) -> (
    tokio::runtime::Runtime,
    hydro_host::server::RunningServer,
    HydroServerClient,
) {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let cfg = ServerConfig {
        workspace_root: ws.path().to_path_buf(),
        worker_path: locate_worker_binary(),
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        allow_lan: false,
        ..ServerConfig::default()
    };
    let server = rt.block_on(start_server(cfg)).unwrap();
    let (client, spawned) = HydroServerClient::connect_or_spawn(
        ws.path(),
        Path::new("hydro-server.exe"),
        Path::new("hydro-worker.exe"),
    )
    .unwrap();
    assert!(!spawned, "must reuse in-process running server");
    (rt, server, client)
}

struct SolvedNet1 {
    project_id: String,
    scenario_id: String,
    run_id: String,
    meta: ResultMeta,
    series: ElementSeriesResponse,
}

fn create_and_solve_net1(client: &HydroServerClient) -> SolvedNet1 {
    let inp = fixture("0a2/Net1.inp");
    let created = client
        .create_project(
            "0D3 Service Net1",
            &inp.to_string_lossy(),
            "Normal",
            "phase 0d3 service",
        )
        .expect("create project");
    let project_id = created.project.project_id;
    let scenario_id = created.root_scenario.scenario_id;
    let run = client
        .run_scenario(&scenario_id, &RunAdminRequest::default())
        .expect("run Net1");
    assert_eq!(run.run.status, "success");
    let run_id = run.run.run_id;
    let meta = client
        .get_result_meta(&scenario_id, &run_id)
        .expect("result meta");
    let metric = meta
        .metrics
        .iter()
        .find(|spec| spec.metric == "pressure_mpa" && spec.covered_count > 0)
        .expect("Net1 must expose pressure_mpa");
    let series = client
        .get_result_series(&scenario_id, &run_id, &metric.metric, "10")
        .expect("result series");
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

fn valid_request(solved: &SolvedNet1) -> (CalibrationRequest, Vec<(i64, f64)>) {
    let finite: Vec<(i64, f64)> = solved
        .series
        .points
        .iter()
        .filter_map(|point| point.value.map(|value| (point.time_seconds, value)))
        .collect();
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
    (request, rows)
}

#[test]
fn phase_0d3_service_calibration_rest_roundtrip_auth_budget_and_wrong_project() {
    let ws = TempWorkspace::new("calibration");
    let (rt, server, client) = start_client_on(&ws);
    let solved = create_and_solve_net1(&client);
    let (request, rows) = valid_request(&solved);

    let response = client
        .compare_observations(&request)
        .expect("calibration REST roundtrip");
    assert_eq!(response.project_id, solved.project_id);
    assert_eq!(response.scenario_id, solved.scenario_id);
    assert_eq!(response.run_id, solved.run_id);
    assert_eq!(response.model_hash, solved.meta.model_hash);
    assert_eq!(response.metric, "pressure_mpa");
    assert_eq!(response.element_id, "10");
    assert_eq!(response.unit, "MPa");
    assert_eq!(response.matched_count, 4);
    assert_eq!(response.observation_count, 4);
    assert!(response.source_hash.starts_with("blake3:"));
    assert_eq!(response.points.len(), solved.series.points.len());
    for point in &response.points {
        let persisted = solved
            .series
            .points
            .iter()
            .find(|item| item.time_seconds == point.time_seconds)
            .expect("response point must exist in persisted series");
        assert_eq!(point.simulated, persisted.value);
    }
    let expected_obs: std::collections::BTreeMap<i64, f64> = rows.iter().copied().collect();
    for point in &response.points {
        assert_eq!(
            point.observed,
            expected_obs.get(&point.time_seconds).copied()
        );
    }

    // Wrong project is forbidden with a real HTTP 403.
    let mut wrong_project = request.clone();
    wrong_project.project_id = "no-such-project".to_owned();
    match client.compare_observations(&wrong_project) {
        Err(ClientError::Status { status, body }) => {
            assert_eq!(status, 403, "wrong project must map to 403: {body}");
            assert!(body.contains("does not belong to project"), "body: {body}");
        }
        other => panic!("wrong project must be rejected with 403, got {other:?}"),
    }

    // Payload budget: too many observation rows must map to 413.
    let mut oversized = request.clone();
    let mut csv = String::from("time_seconds,value\r\n");
    for index in 0..=MAX_CALIBRATION_OBSERVATIONS {
        csv.push_str(&format!("{index},1.0\r\n"));
    }
    oversized.csv = csv;
    match client.compare_observations(&oversized) {
        Err(ClientError::Status { status, body }) => {
            assert_eq!(status, 413, "oversized csv must map to 413: {body}");
        }
        other => panic!("oversized csv must be rejected with 413, got {other:?}"),
    }

    // Authorization: missing / wrong bearer and project operator token are rejected.
    let addr = server.local_addr();
    let url = format!("http://{addr}/api/v1/calibration/compare-observations");
    let body = serde_json::to_value(&request).unwrap();
    let operator_issue_url = format!(
        "http://{addr}/api/v1/projects/{}/operator-token",
        solved.project_id
    );
    let owner_token = server.token().to_owned();
    let (no_auth_status, wrong_auth_status, issued_status, issued_json, operator_status) = rt
        .block_on(async {
            let http = reqwest::Client::new();
            let no_auth = http.post(&url).json(&body).send().await.unwrap();
            let no_auth_status = no_auth.status().as_u16();
            let wrong_auth = http
                .post(&url)
                .bearer_auth("not-the-owner-token")
                .json(&body)
                .send()
                .await
                .unwrap();
            let wrong_auth_status = wrong_auth.status().as_u16();
            let issued = http
                .post(&operator_issue_url)
                .bearer_auth(&owner_token)
                .json(&json!({
                    "max_runs": 5,
                    "max_output_bytes": 16 * 1024 * 1024,
                    "max_cost_delta": 1000.0,
                }))
                .send()
                .await
                .unwrap();
            let issued_status = issued.status().as_u16();
            let issued_json: Value = issued.json().await.unwrap();
            let operator_token = issued_json["token"].as_str().expect("operator token");
            let operator_call = http
                .post(&url)
                .bearer_auth(operator_token)
                .json(&body)
                .send()
                .await
                .unwrap();
            let operator_status = operator_call.status().as_u16();
            (
                no_auth_status,
                wrong_auth_status,
                issued_status,
                issued_json,
                operator_status,
            )
        });
    assert_eq!(no_auth_status, 401);
    assert_eq!(wrong_auth_status, 401);
    assert_eq!(issued_status, 200);
    assert!(issued_json["token"].is_string());
    assert_eq!(
        operator_status, 401,
        "project operator token must not access owner-only calibration control plane"
    );

    drop(client);
    server.trigger_shutdown();
    rt.block_on(server.wait());
}

fn configured_typst_cli() -> Option<PathBuf> {
    let raw = std::env::var("HYDRO_TYPST_CLI").ok()?;
    let path = PathBuf::from(raw);
    path.is_file().then_some(path)
}

#[test]
fn phase_0d3_service_pdf_export_success_error_and_event_path_fields() {
    let ws = TempWorkspace::new("pdf");
    let (rt, server, client) = start_client_on(&ws);
    let solved = create_and_solve_net1(&client);
    let template = repo_root().join("templates/reports/hydro-calc-book-template.docx");
    let template_text = template.to_string_lossy().into_owned();

    // Error: PDF renderer rejects a custom Word template.
    match client.export_report_pdf(
        &solved.scenario_id,
        None,
        Some("0D3 PDF"),
        Some("service"),
        None,
        Some(&template_text),
        None,
    ) {
        Err(ClientError::Status { status, body }) => {
            assert_eq!(status, 422, "custom template must fail with 422: {body}");
            assert!(
                body.contains("模板固定内置") || body.contains("报告输入无效"),
                "body: {body}"
            );
        }
        other => panic!("custom template must be rejected, got {other:?}"),
    }

    // Error: protected private directory output path is rejected.
    let private_path = ws.path().join("60-私密").join("report.pdf");
    match client.export_report_pdf(
        &solved.scenario_id,
        None,
        Some("0D3 PDF"),
        Some("service"),
        None,
        None,
        Some(&private_path.to_string_lossy()),
    ) {
        Err(ClientError::Status { status, body }) => {
            assert_eq!(status, 422, "unsafe path must fail with 422: {body}");
            assert!(
                body.contains("unsafe") || body.contains("protected private"),
                "body: {body}"
            );
        }
        other => panic!("unsafe path must be rejected, got {other:?}"),
    }
    assert!(!private_path.exists());

    // Error: missing scenario returns 404.
    match client.export_report_pdf(
        "no-such-scenario",
        None,
        Some("0D3 PDF"),
        Some("service"),
        None,
        None,
        None,
    ) {
        Err(ClientError::Status { status, .. }) => assert_eq!(status, 404),
        other => panic!("missing scenario must be rejected, got {other:?}"),
    }

    if configured_typst_cli().is_some() {
        let first = client
            .export_report_pdf(
                &solved.scenario_id,
                None,
                Some("0D3 PDF 计算书"),
                Some("phase 0d3 service"),
                None,
                None,
                None,
            )
            .expect("real Typst PDF export");
        assert_eq!(first.renderer_name, "typst-pdf");
        assert!(first.figure_count > 0);
        let first_path = PathBuf::from(&first.pdf_path);
        assert!(first_path.is_file());
        assert_eq!(first_path.extension().and_then(|e| e.to_str()), Some("pdf"));
        assert_eq!(
            first_path
                .parent()
                .and_then(|parent| parent.file_name())
                .and_then(|name| name.to_str()),
            Some("exports")
        );
        let bytes = fs::read(&first_path).unwrap();
        assert!(bytes.starts_with(b"%PDF-"));
        assert!(bytes.len() > 4096);
        assert!(String::from_utf8_lossy(&bytes).contains("%%EOF"));

        let second = client
            .export_report_pdf(
                &solved.scenario_id,
                None,
                Some("0D3 PDF 计算书"),
                Some("phase 0d3 service"),
                None,
                None,
                None,
            )
            .expect("second real Typst PDF export");
        assert_ne!(first.pdf_path, second.pdf_path);
        assert!(PathBuf::from(&second.pdf_path).is_file());

        let events = client.fetch_events_after(0, 1000).expect("read events");
        let exported = events
            .iter()
            .rev()
            .find(|event| event.event_type == "report.exported")
            .expect("report.exported event");
        let payload: Value = serde_json::from_str(&exported.payload_json).unwrap();
        assert_eq!(payload["pdf_path"], second.pdf_path);
        assert!(payload.get("docx_path").is_none());
        assert_eq!(payload["renderer"], "typst-pdf");
    } else {
        eprintln!("skip: HYDRO_TYPST_CLI not configured; real PDF success skipped");
    }

    // Regression: DOCX export still emits docx_path (never pdf_path).
    let docx = client
        .export_report(
            &solved.scenario_id,
            None,
            Some("0D3 DOCX"),
            Some("phase 0d3 service"),
            None,
            Some(&template_text),
            None,
        )
        .expect("DOCX export regression");
    let docx_path = PathBuf::from(&docx.docx_path);
    assert!(docx_path.is_file());
    assert_eq!(docx_path.extension().and_then(|e| e.to_str()), Some("docx"));
    let events = client.fetch_events_after(0, 1000).expect("read events");
    let exported = events
        .iter()
        .rev()
        .find(|event| {
            event.event_type == "report.exported"
                && serde_json::from_str::<Value>(&event.payload_json)
                    .ok()
                    .is_some_and(|payload| payload["renderer"] == "rust-ooxml-template")
        })
        .expect("DOCX report.exported event");
    let payload: Value = serde_json::from_str(&exported.payload_json).unwrap();
    assert_eq!(payload["docx_path"], docx.docx_path);
    assert!(payload.get("pdf_path").is_none());

    drop(client);
    server.trigger_shutdown();
    rt.block_on(server.wait());
}
