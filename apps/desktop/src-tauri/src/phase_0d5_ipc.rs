//! Phase 0D5 real Tauri IPC tests for project evidence commands.
//!
//! Drives `list_project_evidence`, `import_project_evidence` and
//! `review_project_evidence` through the production Tauri commands and
//! `MockRuntime` WebView IPC, backed by an isolated temporary workspace and a
//! freshly spawned loopback `hydro-server`. Covers import, stale fingerprint
//! rejection, review, refresh, strict request validation, source size cap,
//! owner-only authorization (read/operator tokens denied), project isolation
//! and confirmation that original bytes are never persisted.

use crate::commands;
use crate::state::AppState;
use hydro_domain::catalog::PipeCatalog;
use hydro_domain::cost::PriceBook;
use hydro_domain::project_evidence::{
    CostRow, CostTablePayload, EvidencePayload, PageTableRef, ReviewStatus, Unit, blake3_hex,
};
use hydro_domain::rules::RuleSet;
use hydro_host::application::evidence::{EvidenceImport, EvidenceReview, EvidenceView};
use hydro_host::client::HydroServerClient;
use serde_json::{Value, json};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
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

struct TempWorkspace {
    path: PathBuf,
}

impl TempWorkspace {
    fn new(name: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let tmp_root = repo_root().join("target").join("tmp").join("d5-C");
        fs::create_dir_all(&tmp_root).expect("create repository target/tmp/d5-C");
        let path = tmp_root.join(format!(
            "d5-C-ipc-{name}-{}-{}",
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
            commands::list_project_evidence,
            commands::import_project_evidence,
            commands::review_project_evidence,
        ])
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .expect("build headless Tauri MockRuntime app");
    let webview = tauri::WebviewWindowBuilder::new(&app, "main", Default::default())
        .build()
        .expect("create mock webview for IPC");
    (app, webview)
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn import_request(project_id: &str, evidence_id: &str, revision: u64) -> EvidenceImport {
    let original = b"PHASE-0D5-ORIGINAL-DOCUMENT-BYTES-MUST-NOT-BE-PERSISTED";
    let row = CostRow::new(
        "C-01",
        "DN300 pipeline installation",
        120.0,
        "m",
        "180.00",
        180.0,
        Unit::Cny,
    )
    .expect("valid cost row");
    EvidenceImport {
        project_id: project_id.to_owned(),
        expected_revision: revision,
        evidence_id: evidence_id.to_owned(),
        file_name: "cost-table.pdf".to_owned(),
        source_hex: hex_lower(original),
        locator: PageTableRef::new(Some(1), Some("BOQ"), Some(4), Some("C-01")),
        base_date: "2026-01-15".to_owned(),
        raw_value: "sample unit price".to_owned(),
        confidence: 0.95,
        payload: EvidencePayload::CostTable(CostTablePayload {
            table_name: "sample BOQ".to_owned(),
            rows: vec![row],
        }),
    }
}

fn review_request(
    project_id: &str,
    revision: u64,
    evidence_id: &str,
    fingerprint: &str,
    decision: &str,
) -> EvidenceReview {
    EvidenceReview {
        project_id: project_id.to_owned(),
        expected_revision: revision,
        evidence_id: evidence_id.to_owned(),
        fingerprint: fingerprint.to_owned(),
        reviewer: "reviewer-a".to_owned(),
        reviewed_on: "2026-06-15".to_owned(),
        note: "checked against original document".to_owned(),
        decision: decision.to_owned(),
    }
}

fn raw_http(
    workspace: &Path,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&Value>,
) -> (u16, String) {
    let descriptor: Value =
        serde_json::from_slice(&fs::read(workspace.join("server.json")).expect("read server.json"))
            .expect("server.json JSON");
    let addr = descriptor["listen_addr"]
        .as_str()
        .expect("listen_addr")
        .to_owned();
    let owner_token = fs::read_to_string(workspace.join("server.token"))
        .expect("read server.token")
        .trim()
        .to_owned();
    let payload = body.map(Value::to_string).unwrap_or_default();
    let mut stream = TcpStream::connect(&addr).expect("connect loopback hydro-server");
    let auth = match token.or(Some(owner_token.as_str())) {
        Some(token) => format!("Authorization: Bearer {token}\r\n"),
        None => String::new(),
    };
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
        payload.len()
    );
    stream
        .write_all(request.as_bytes())
        .expect("write raw HTTP request");
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .expect("read raw HTTP response");
    let text = String::from_utf8_lossy(&response).into_owned();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .expect("HTTP status line");
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, body)| body.to_owned())
        .unwrap_or_default();
    (status, body)
}

fn collect_files(root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, out);
        } else if path.is_file() {
            out.push(path);
        }
    }
}

#[test]
fn phase_0d5_ipc_evidence_import_review_refresh_and_access_control() {
    let root = repo_root();
    let workspace = TempWorkspace::new("evidence");
    let (app_state, spawned) = build_isolated_app_state(&root, &workspace.path);
    let mut server_guard = IsolatedServerGuard::new(Arc::clone(&app_state));
    assert!(
        spawned,
        "isolated workspace must spawn its own hydro-server"
    );
    let (_app, webview) = build_ipc_app(Arc::clone(&app_state));

    let inp_path = root.join("fixtures/0a2/Net1.inp");
    let created = invoke_json(
        &webview,
        "create_project_from_inp",
        json!({
            "name": "0D5 IPC Net1",
            "inpPath": inp_path.to_string_lossy(),
            "scenarioType": "Normal",
            "notes": "phase 0d5 ipc",
        }),
    )
    .expect("create_project_from_inp IPC");
    let project_id = created["project"]["project_id"]
        .as_str()
        .expect("project_id")
        .to_owned();

    // Initial list: empty revision 0.
    let initial_value = invoke_json(
        &webview,
        "list_project_evidence",
        json!({ "projectId": project_id }),
    )
    .expect("list_project_evidence IPC");
    let initial: EvidenceView = serde_json::from_value(initial_value).expect("EvidenceView shape");
    assert_eq!(initial.project_id, project_id);
    assert_eq!(initial.revision, 0);
    assert!(initial.entries.is_empty());

    // Import one evidence item.
    let request = import_request(&project_id, "ev-1", 0);
    let request_value = serde_json::to_value(&request).expect("serialize import request");
    let imported_value = invoke_json(
        &webview,
        "import_project_evidence",
        json!({ "request": request_value }),
    )
    .expect("import_project_evidence IPC");
    let imported: EvidenceView =
        serde_json::from_value(imported_value).expect("EvidenceView shape");
    assert_eq!(imported.project_id, project_id);
    assert_eq!(imported.revision, 1);
    assert_eq!(imported.entries.len(), 1);
    let entry = &imported.entries[0];
    assert_eq!(entry.item.evidence_id, "ev-1");
    assert_eq!(entry.item.project_id, project_id);
    assert_eq!(entry.status, ReviewStatus::Pending);
    assert_eq!(entry.fingerprint.len(), 64);
    assert_eq!(
        entry.item.source.content_blake3,
        blake3_hex(b"PHASE-0D5-ORIGINAL-DOCUMENT-BYTES-MUST-NOT-BE-PERSISTED")
    );
    assert!(
        entry
            .item
            .audit
            .iter()
            .all(|record| !record.note.contains("PHASE-0D5"))
    );

    // Strict top-level unknown field is rejected.
    let mut with_extra = request_value.clone();
    with_extra["unexpected_extra"] = json!(true);
    let error = invoke_json(
        &webview,
        "import_project_evidence",
        json!({ "request": with_extra }),
    )
    .expect_err("unknown top-level field must be rejected");
    let error_text = error.to_string();
    assert!(
        error_text.contains("unknown field") || error_text.contains("unexpected_extra"),
        "unexpected strict-field error: {error_text}"
    );

    // Wrong fingerprint review is rejected (409 conflict) and changes nothing.
    let wrong_fp = "0".repeat(64);
    let wrong_review = review_request(&project_id, 1, "ev-1", &wrong_fp, "confirm");
    let error = invoke_json(
        &webview,
        "review_project_evidence",
        json!({ "request": serde_json::to_value(&wrong_review).unwrap() }),
    )
    .expect_err("wrong fingerprint must be rejected");
    let error_text = error.to_string();
    assert!(
        error_text.contains("409") || error_text.contains("指纹"),
        "unexpected wrong-fingerprint error: {error_text}"
    );
    let after_bad_review = invoke_json(
        &webview,
        "list_project_evidence",
        json!({ "projectId": project_id }),
    )
    .expect("refresh after failed review");
    let after_bad_view: EvidenceView = serde_json::from_value(after_bad_review).unwrap();
    assert_eq!(after_bad_view.revision, 1);
    assert_eq!(after_bad_view.entries[0].status, ReviewStatus::Pending);

    // Review with the correct fingerprint confirms the entry.
    let confirm = review_request(&project_id, 1, "ev-1", &entry.fingerprint, "confirm");
    let confirmed_value = invoke_json(
        &webview,
        "review_project_evidence",
        json!({ "request": serde_json::to_value(&confirm).unwrap() }),
    )
    .expect("review_project_evidence IPC");
    let confirmed: EvidenceView =
        serde_json::from_value(confirmed_value).expect("EvidenceView shape");
    assert_eq!(confirmed.revision, 2);
    assert_eq!(confirmed.entries[0].status, ReviewStatus::Confirmed);
    assert_eq!(confirmed.entries[0].fingerprint, entry.fingerprint);

    // Refresh via list returns the same confirmed view.
    let refreshed_value = invoke_json(
        &webview,
        "list_project_evidence",
        json!({ "projectId": project_id }),
    )
    .expect("list_project_evidence refresh IPC");
    let refreshed: EvidenceView = serde_json::from_value(refreshed_value).unwrap();
    assert_eq!(refreshed, confirmed);

    // Unknown project is rejected with 404/not found.
    let error = invoke_json(
        &webview,
        "list_project_evidence",
        json!({ "projectId": "no-such-project" }),
    )
    .expect_err("unknown project must be rejected");
    let error_text = error.to_string();
    assert!(
        error_text.contains("404") || error_text.contains("not found"),
        "unexpected unknown-project error: {error_text}"
    );

    // Source size cap: 768 KiB + 1 byte original is rejected and revision unchanged.
    let oversized = EvidenceImport {
        source_hex: "00".repeat(768 * 1024 + 1),
        ..import_request(&project_id, "ev-too-big", 2)
    };
    let error = invoke_json(
        &webview,
        "import_project_evidence",
        json!({ "request": serde_json::to_value(&oversized).unwrap() }),
    )
    .expect_err("oversized source must be rejected");
    let error_text = error.to_string();
    assert!(
        error_text.contains("超出") || error_text.contains("422"),
        "unexpected oversized error: {error_text}"
    );
    let unchanged = invoke_json(
        &webview,
        "list_project_evidence",
        json!({ "projectId": project_id }),
    )
    .expect("refresh after oversized import");
    let unchanged: EvidenceView = serde_json::from_value(unchanged).unwrap();
    assert_eq!(unchanged.revision, 2);
    assert_eq!(unchanged.entries.len(), 1);

    // Path/body project mismatch is rejected with 403 by the server.
    let mismatch = import_request("other-project", "ev-2", 0);
    let (status, _) = raw_http(
        &workspace.path,
        "POST",
        &format!("/api/v1/projects/{project_id}/evidence/import"),
        None,
        Some(&serde_json::to_value(&mismatch).unwrap()),
    );
    assert_eq!(status, 403, "path/body project mismatch must be forbidden");

    // Read-only project token must be denied on list and write endpoints.
    let (status, token_body) = raw_http(
        &workspace.path,
        "POST",
        &format!("/api/v1/projects/{project_id}/read-token"),
        None,
        Some(&json!({})),
    );
    assert_eq!(status, 200, "owner can issue read token: {token_body}");
    let read_token = serde_json::from_str::<Value>(&token_body)
        .ok()
        .and_then(|value| value["token"].as_str().map(str::to_owned))
        .expect("read token in response");
    let (status, _) = raw_http(
        &workspace.path,
        "GET",
        &format!("/api/v1/projects/{project_id}/evidence"),
        Some(&read_token),
        None,
    );
    assert_eq!(status, 401, "read token must not list evidence");
    let (status, _) = raw_http(
        &workspace.path,
        "POST",
        &format!("/api/v1/projects/{project_id}/evidence/review"),
        Some(&read_token),
        Some(&serde_json::to_value(&confirm).unwrap()),
    );
    assert_eq!(status, 401, "read token must not review evidence");

    // Project operator token (MCP/gateway side) must also be denied.
    let (status, operator_body) = raw_http(
        &workspace.path,
        "POST",
        &format!("/api/v1/projects/{project_id}/operator-token"),
        None,
        Some(&json!({ "max_runs": 1, "max_output_bytes": 1024, "max_cost_delta": 1.0 })),
    );
    assert_eq!(
        status, 200,
        "owner can issue operator token: {operator_body}"
    );
    let operator_token = serde_json::from_str::<Value>(&operator_body)
        .ok()
        .and_then(|value| value["token"].as_str().map(str::to_owned))
        .expect("operator token in response");
    let (status, _) = raw_http(
        &workspace.path,
        "POST",
        &format!("/api/v1/projects/{project_id}/evidence/import"),
        Some(&operator_token),
        Some(&serde_json::to_value(import_request(&project_id, "ev-op", 2)).unwrap()),
    );
    assert_eq!(status, 401, "operator token must not import evidence");

    // Stop the server so SQLite files are unlocked, then verify original
    // document bytes were never persisted anywhere in the workspace.
    server_guard.shutdown();
    let mut files = Vec::new();
    collect_files(&workspace.path, &mut files);
    let marker = b"PHASE-0D5-ORIGINAL-DOCUMENT-BYTES-MUST-NOT-BE-PERSISTED";
    for file in files {
        let bytes = fs::read(&file).expect("read workspace file");
        assert!(
            !bytes.windows(marker.len()).any(|window| window == marker),
            "original document bytes leaked into {}",
            file.display()
        );
    }
}
