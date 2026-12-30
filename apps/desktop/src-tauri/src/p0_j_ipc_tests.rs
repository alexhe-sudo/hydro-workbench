//! P0-J real Tauri IPC contract tests for the four shared Vue -> Tauri CRS payloads.
//!
//! These tests run the production `create_import_session`, `set_import_crs`, and
//! `get_import_status` commands through Tauri's headless `MockRuntime` WebView IPC path,
//! backed by an isolated temporary workspace and a freshly spawned loopback `hydro-server`.
//! No real user workspace, user service, or GUI is touched.

use crate::commands;
use crate::state::AppState;
use hydro_domain::catalog::PipeCatalog;
use hydro_domain::cost::PriceBook;
use hydro_domain::hydrograph::{AxisOrder, CrsDefinition, HorizontalCrs, LengthUnit};
use hydro_domain::model::ModelKind;
use hydro_domain::rules::RuleSet;
use hydro_host::application::import_session::ImportSessionSummary;
use hydro_host::client::HydroServerClient;
use hydro_host::storage::WorkspaceStore;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tauri::ipc::{CallbackFn, InvokeBody};
use tauri::test::MockRuntime;
use tauri::webview::InvokeRequest;

fn repo_root() -> PathBuf {
    fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.."))
        .expect("repository root must exist")
}

fn shared_fixture_payloads() -> serde_json::Map<String, Value> {
    let path = repo_root().join("fixtures/0d2/crs-contract/frontend_crs_payloads.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!("cannot read shared CRS fixture {}: {error}", path.display())
    });
    let value: Value = serde_json::from_str(&text).expect("shared CRS fixture must be valid JSON");
    let map = value
        .as_object()
        .expect("shared CRS fixture root must be a JSON object")
        .clone();
    assert_eq!(
        map.len(),
        4,
        "shared CRS fixture must define exactly four payloads"
    );
    map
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
            "p0j-ipc-{name}-{}-{}",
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
        "未找到隔离测试所需的 hydro-server 可执行文件：{}，请先构建 hydro-server",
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

fn run_real_ipc_crs_case(fixture_key: &str) -> CrsDefinition {
    let payloads = shared_fixture_payloads();
    let fixture_payload = payloads
        .get(fixture_key)
        .unwrap_or_else(|| panic!("shared CRS fixture missing key {fixture_key}"))
        .clone();
    let expected_fixture: CrsDefinition = serde_json::from_value(fixture_payload.clone())
        .unwrap_or_else(|error| panic!("fixture {fixture_key} must match CrsDefinition: {error}"));

    let root = repo_root();
    let workspace = TempWorkspace::new(fixture_key);
    let (app_state, spawned) = build_isolated_app_state(&root, &workspace.path);
    let mut server_guard = IsolatedServerGuard::new(Arc::clone(&app_state));
    assert!(
        spawned,
        "isolated temporary workspace must spawn its own hydro-server instead of reusing any existing service"
    );

    let app = tauri::test::mock_builder()
        .manage(Arc::clone(&app_state))
        .invoke_handler(tauri::generate_handler![
            commands::create_import_session,
            commands::set_import_crs,
            commands::get_import_status,
        ])
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .expect("build headless Tauri MockRuntime app");
    let webview = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .expect("create mock webview for IPC");

    let created_value = invoke_json(
        &webview,
        "create_import_session",
        json!({
            "projectId": null,
            "baseScenarioId": null,
            "targetEngine": "Epanet",
            "projectName": format!("P0-J real IPC {fixture_key}"),
        }),
    )
    .unwrap_or_else(|error| panic!("create_import_session IPC failed for {fixture_key}: {error}"));
    let created: ImportSessionSummary =
        serde_json::from_value(created_value).expect("create_import_session response shape");
    assert_eq!(created.revision, 1, "fresh import session must start at r1");
    assert_eq!(created.target_engine, ModelKind::Epanet);

    let updated_value = invoke_json(
        &webview,
        "set_import_crs",
        json!({
            "sessionId": created.session_id,
            "expectedRevision": created.revision,
            "crs": fixture_payload,
        }),
    )
    .unwrap_or_else(|error| panic!("set_import_crs IPC failed for {fixture_key}: {error}"));
    let updated: ImportSessionSummary =
        serde_json::from_value(updated_value).expect("set_import_crs response shape");
    assert_eq!(updated.session_id, created.session_id);
    assert_eq!(
        updated.revision, 2,
        "set_import_crs must increment revision"
    );
    assert_eq!(updated.status, "draft");

    let queried_value = invoke_json(
        &webview,
        "get_import_status",
        json!({ "sessionId": created.session_id }),
    )
    .unwrap_or_else(|error| panic!("get_import_status IPC failed for {fixture_key}: {error}"));
    let queried: ImportSessionSummary =
        serde_json::from_value(queried_value).expect("get_import_status response shape");
    assert_eq!(queried.session_id, created.session_id);
    assert_eq!(queried.revision, 2);
    assert_eq!(queried.status, "draft");
    assert_eq!(queried.target_engine, ModelKind::Epanet);

    server_guard.shutdown();

    let store = WorkspaceStore::open(&workspace.path)
        .expect("open isolated temporary workspace store for CRS readback");
    let record = store
        .get_import_session(&created.session_id)
        .expect("read import session from isolated temporary workspace")
        .expect("import session must be persisted in isolated temporary workspace");
    assert_eq!(record.revision, 2);
    assert_eq!(record.status, "draft");
    let persisted: CrsDefinition = serde_json::from_str(&record.crs_json)
        .unwrap_or_else(|error| panic!("persisted crs_json for {fixture_key} invalid: {error}"));

    assert_eq!(persisted.horizontal, expected_fixture.horizontal);
    assert_eq!(persisted.axis_order, expected_fixture.axis_order);
    assert_eq!(persisted.horizontal_unit, expected_fixture.horizontal_unit);
    assert_eq!(persisted.vertical_datum, expected_fixture.vertical_datum);
    assert_eq!(persisted.vertical_unit, expected_fixture.vertical_unit);
    assert_eq!(persisted.control_points, expected_fixture.control_points);
    assert_eq!(
        persisted.max_allowed_rmse_m,
        expected_fixture.max_allowed_rmse_m
    );
    persisted
}

#[test]
fn p0_j_real_tauri_ipc_set_import_crs_local_engineering_default() {
    let persisted = run_real_ipc_crs_case("local_engineering_default");
    assert_eq!(persisted.horizontal, HorizontalCrs::LocalEngineering);
    assert_eq!(persisted.axis_order, AxisOrder::EastNorth);
    assert_eq!(persisted.horizontal_unit, LengthUnit::Meters);
    assert_eq!(persisted.vertical_datum, None);
    assert_eq!(persisted.vertical_unit, Some(LengthUnit::Meters));
    assert!(persisted.control_points.is_empty());
    assert!(persisted.similarity_transform.is_none());
}

#[test]
fn p0_j_real_tauri_ipc_set_import_crs_surveying_north_east_with_control_points() {
    let persisted = run_real_ipc_crs_case("surveying_north_east_with_control_points");
    assert_eq!(persisted.horizontal, HorizontalCrs::LocalEngineering);
    assert_eq!(persisted.axis_order, AxisOrder::NorthEast);
    assert_eq!(persisted.horizontal_unit, LengthUnit::Millimeters);
    assert_eq!(
        persisted.vertical_datum.as_deref(),
        Some("1985国家高程基准")
    );
    assert_eq!(persisted.vertical_unit, Some(LengthUnit::Meters));
    assert_eq!(persisted.control_points.len(), 2);
    assert_eq!(persisted.control_points[0].label, "CP-1");
    assert_eq!(persisted.control_points[1].label, "CP-2");
    let transform = persisted
        .similarity_transform
        .as_ref()
        .expect("host must resolve control points into a similarity transform");
    assert!((transform.scale - 1.0).abs() < 1e-9);
    assert!(transform.rotation_deg.abs() < 1e-9);
    assert!((transform.tx - 100.0).abs() < 1e-9);
    assert!((transform.ty - 200.0).abs() < 1e-9);
    assert!(transform.rmse_m < 1e-9);
    assert!(!transform.independent_check_valid);
}

#[test]
fn p0_j_real_tauri_ipc_set_import_crs_geographic_cgcs2000() {
    let persisted = run_real_ipc_crs_case("geographic_cgcs2000");
    assert_eq!(
        persisted.horizontal,
        HorizontalCrs::Geographic { epsg: 4490 }
    );
    assert_eq!(persisted.axis_order, AxisOrder::EastNorth);
    assert_eq!(persisted.horizontal_unit, LengthUnit::Meters);
    assert_eq!(persisted.vertical_datum, None);
    assert_eq!(persisted.vertical_unit, Some(LengthUnit::Meters));
    assert!(persisted.control_points.is_empty());
    assert!(persisted.similarity_transform.is_none());
}

#[test]
fn p0_j_real_tauri_ipc_set_import_crs_projected_cgcs2000_3deg() {
    let persisted = run_real_ipc_crs_case("projected_cgcs2000_3deg");
    assert_eq!(
        persisted.horizontal,
        HorizontalCrs::Projected {
            epsg: 4526,
            central_meridian_deg: Some(114),
            false_easting_m: Some(38_500_000),
            zone_width_deg: Some(3),
        }
    );
    assert_eq!(persisted.axis_order, AxisOrder::EastNorth);
    assert_eq!(persisted.horizontal_unit, LengthUnit::Meters);
    assert_eq!(persisted.vertical_datum, None);
    assert_eq!(persisted.vertical_unit, Some(LengthUnit::Meters));
    assert!(persisted.control_points.is_empty());
    assert!(persisted.similarity_transform.is_none());
}
