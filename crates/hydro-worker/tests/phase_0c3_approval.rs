//! Phase 0C3 acceptance tests for frozen patch approval and the project MCP endpoint.
#![cfg(windows)]

use hydro_domain::rules::ScenarioType;
use hydro_host::server::{RunningServer, ServerConfig, start_server};
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

const OPERATOR_POLICY: &str =
    r#"{"max_runs":2,"max_output_bytes":67108864,"max_cost_delta":100000000.0}"#;
const ZERO_COST_POLICY: &str = r#"{"max_runs":2,"max_output_bytes":67108864,"max_cost_delta":0.0}"#;
const PREVIEW_NAME: &str = "test";
const PREVIEW_BODY: &str = r#"{"name":"test","plan":{"operations":[{"SetAttribute":{"selector":{"ByIds":["SMALL"]},"attribute":"Diameter","value":{"Absolute":0.4}}}]}}"#;
const MCP_ACCEPT: &str = "application/json, text/event-stream";
const MCP_PROTOCOL_VERSION: &str = "2025-06-18";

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
            .join(format!("e2e-0c3-approval-{case}-{}", std::process::id()));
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
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl HttpResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .rev()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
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
    let mut headers = Vec::new();
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
    }
    let chunked = headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("transfer-encoding")
            && value.to_ascii_lowercase().contains("chunked")
    });
    let raw_body = &raw[header_end + 4..];
    let body = if chunked {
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

fn http_request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    json_body: Option<&str>,
    extra_headers: &[(&str, &str)],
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
        request.push_str("Authorization: Bearer ");
        request.push_str(token);
        request.push_str("\r\n");
    }
    if json_body.is_some() || method == "POST" {
        request.push_str(&format!("Content-Length: {}\r\n", payload.len()));
    }
    if json_body.is_some() {
        request.push_str("Content-Type: application/json\r\n");
    }
    for (name, value) in extra_headers {
        request.push_str(name);
        request.push_str(": ");
        request.push_str(value);
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    request.push_str(payload);
    stream.write_all(request.as_bytes()).unwrap();
    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .unwrap_or_else(|error| panic!("failed to read HTTP response: {error}"));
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

#[derive(Deserialize)]
struct TokenResponse {
    token: String,
}

#[derive(Deserialize)]
struct PreviewResponse {
    handle: String,
    preview: Value,
}

#[derive(Deserialize)]
struct CommitResponse {
    scenario_id: String,
}

struct Harness {
    running: RunningServer,
    _root: Root,
    addr: SocketAddr,
    admin: String,
    project_id: String,
    root_scenario_id: String,
}

impl Harness {
    async fn start(case: &str) -> Self {
        let root = Root::new(case);
        let running = start_server(ServerConfig {
            workspace_root: root.path().to_path_buf(),
            worker_path: worker_exe(),
            ..ServerConfig::default()
        })
        .await
        .unwrap();
        let addr = running.local_addr();
        let admin = running.token().to_owned();
        let inp = fixture("0c2/mixed-diameters.inp");
        let (project, scenario) = running
            .service()
            .create_project_from_inp(
                &format!("approval-{case}"),
                &inp,
                ScenarioType::DesignStorm,
                "",
            )
            .unwrap();
        Self {
            running,
            _root: root,
            addr,
            admin,
            project_id: project.project_id,
            root_scenario_id: scenario.scenario_id,
        }
    }

    async fn restart(mut self) -> Self {
        self.running.wait().await;
        self.running = start_server(ServerConfig {
            workspace_root: self._root.path().to_owned(),
            worker_path: worker_exe(),
            ..Default::default()
        })
        .await
        .unwrap();
        self.addr = self.running.local_addr();
        self.admin = self.running.token().to_owned();
        self
    }

    fn stop(&self) {
        self.running.trigger_shutdown();
    }
}

fn issue_operator_token(harness: &Harness, policy: &str) -> String {
    let path = project_path(&harness.project_id, "/operator-token");
    let response = http_request(
        harness.addr,
        "POST",
        &path,
        Some(&harness.admin),
        Some(policy),
        &[],
    );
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

fn preview(harness: &Harness, scenario_id: &str, token: &str) -> HttpResponse {
    let path = scenario_path(&harness.project_id, scenario_id, "/preview");
    http_request(
        harness.addr,
        "POST",
        &path,
        Some(token),
        Some(PREVIEW_BODY),
        &[],
    )
}

fn commit(harness: &Harness, handle: &str, token: &str) -> HttpResponse {
    let path = project_path(&harness.project_id, &format!("/patches/{handle}/commit"));
    http_request(harness.addr, "POST", &path, Some(token), Some("{}"), &[])
}

fn mcp_post(harness: &Harness, token: &str, body: String) -> HttpResponse {
    let path = project_path(&harness.project_id, "/mcp");
    http_request(
        harness.addr,
        "POST",
        &path,
        Some(token),
        Some(&body),
        &[
            ("Accept", MCP_ACCEPT),
            ("MCP-Protocol-Version", MCP_PROTOCOL_VERSION),
        ],
    )
}

fn parse_sse_response(body: &[u8], expected_id: u64, what: &str) -> Value {
    let text = std::str::from_utf8(body)
        .unwrap_or_else(|_| panic!("{what}: SSE payload is not valid UTF-8"));
    let mut data_lines: Vec<&str> = Vec::new();
    for line in text.lines().chain(std::iter::once("")) {
        if line.is_empty() {
            if data_lines.is_empty() {
                continue;
            }
            let data = data_lines.join("\n");
            data_lines.clear();
            if let Ok(value) = serde_json::from_str::<Value>(&data)
                && value.get("id") == Some(&json!(expected_id))
            {
                return value;
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.strip_prefix(' ').unwrap_or(rest));
        }
    }
    panic!("{what}: SSE stream did not contain a JSON-RPC response with the requested id");
}

fn mcp_json(response: &HttpResponse, expected_id: u64, what: &str) -> Value {
    assert_eq!(
        response.status, 200,
        "{what}: expected HTTP 200, got HTTP {}",
        response.status
    );
    let content_type = response.header("content-type").unwrap_or("");
    let media_type = content_type.split(';').next().unwrap_or("").trim();
    let value = if media_type.eq_ignore_ascii_case("text/event-stream") {
        parse_sse_response(&response.body, expected_id, what)
    } else if media_type.eq_ignore_ascii_case("application/json") {
        decode_json(response, what)
    } else {
        panic!("{what}: unexpected MCP response content type {media_type:?}");
    };
    assert!(
        value.get("jsonrpc").and_then(Value::as_str) == Some("2.0"),
        "{what}: response is not JSON-RPC 2.0"
    );
    assert!(
        value.get("id") == Some(&json!(expected_id)),
        "{what}: response id does not match the request id"
    );
    assert!(
        value.get("error").is_none(),
        "{what}: JSON-RPC error returned"
    );
    value
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn frozen_patch_requires_admin_approval_and_commits_once() {
    let harness = Harness::start("frozen").await;
    let service = harness.running.service();
    let operator = issue_operator_token(&harness, OPERATOR_POLICY);

    let parent_before = service
        .get_scenario(&harness.root_scenario_id)
        .unwrap()
        .expect("root scenario must exist");
    assert_eq!(parent_before.project_id, harness.project_id);
    assert!(parent_before.parent_id.is_none());
    let parent_hash = parent_before.doc_hash.clone();
    let roots = service.list_scenario_tree(&harness.project_id).unwrap();
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0].children.len(), 0);

    let preview_response = preview(&harness, &harness.root_scenario_id, &operator);
    assert_eq!(
        preview_response.status, 200,
        "operator preview failed with HTTP {}",
        preview_response.status
    );
    let reviewed: PreviewResponse = decode_json(&preview_response, "preview response");
    assert!(
        !reviewed.handle.is_empty(),
        "preview response must contain a non-empty handle"
    );
    assert!(
        reviewed.preview.is_object(),
        "preview response must contain the preview object"
    );
    let handle = reviewed.handle;
    let patch_path = project_path(&harness.project_id, &format!("/patches/{handle}"));
    let approve_path = format!("{patch_path}/approve");

    let pending = commit(&harness, &handle, &operator);
    assert_eq!(
        pending.status, 409,
        "operator commit before approval must return 409, got HTTP {}",
        pending.status
    );
    let roots = service.list_scenario_tree(&harness.project_id).unwrap();
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0].children.len(), 0);

    let operator_get = http_request(harness.addr, "GET", &patch_path, Some(&operator), None, &[]);
    assert_eq!(
        operator_get.status, 401,
        "operator GET of a patch must return 401, got HTTP {}",
        operator_get.status
    );
    let operator_approve = http_request(
        harness.addr,
        "POST",
        &approve_path,
        Some(&operator),
        Some("{}"),
        &[],
    );
    assert_eq!(
        operator_approve.status, 401,
        "operator approval must return 401, got HTTP {}",
        operator_approve.status
    );
    let still_pending = commit(&harness, &handle, &operator);
    assert_eq!(
        still_pending.status, 409,
        "a rejected operator approval must leave the patch pending, got HTTP {}",
        still_pending.status
    );

    let admin_get = http_request(
        harness.addr,
        "GET",
        &patch_path,
        Some(&harness.admin),
        None,
        &[],
    );
    assert_eq!(
        admin_get.status, 200,
        "admin GET of a patch must return 200, got HTTP {}",
        admin_get.status
    );
    let approved = http_request(
        harness.addr,
        "POST",
        &approve_path,
        Some(&harness.admin),
        Some("{}"),
        &[],
    );
    assert_eq!(
        approved.status, 200,
        "admin approval must return 200, got HTTP {}",
        approved.status
    );
    let approved_get = http_request(
        harness.addr,
        "GET",
        &patch_path,
        Some(&harness.admin),
        None,
        &[],
    );
    assert_eq!(
        approved_get.status, 200,
        "admin GET after approval must return 200, got HTTP {}",
        approved_get.status
    );
    let operator_get_approved =
        http_request(harness.addr, "GET", &patch_path, Some(&operator), None, &[]);
    assert_eq!(
        operator_get_approved.status, 401,
        "operator GET of an approved patch must still return 401, got HTTP {}",
        operator_get_approved.status
    );

    let committed = commit(&harness, &handle, &operator);
    assert_eq!(
        committed.status, 200,
        "operator commit after approval must return 200, got HTTP {}",
        committed.status
    );
    let accepted: CommitResponse = decode_json(&committed, "commit response");
    assert!(
        !accepted.scenario_id.is_empty(),
        "commit response must contain a non-empty scenario_id"
    );
    assert!(
        accepted.scenario_id != harness.root_scenario_id,
        "commit must create a child rather than reuse the root scenario_id"
    );

    let duplicate = commit(&harness, &handle, &operator);
    assert_eq!(
        duplicate.status, 404,
        "a repeated commit of the same handle must return 404, got HTTP {}",
        duplicate.status
    );

    let parent_after = service
        .get_scenario(&harness.root_scenario_id)
        .unwrap()
        .expect("root scenario must remain readable");
    assert_eq!(parent_after.project_id, harness.project_id);
    assert!(parent_after.parent_id.is_none());
    assert!(
        parent_after.doc_hash == parent_hash,
        "committing a patch must not mutate the parent's document hash"
    );
    let child = service
        .get_scenario(&accepted.scenario_id)
        .unwrap()
        .expect("committed scenario must be persisted");
    assert_eq!(child.project_id, harness.project_id);
    assert!(
        child.parent_id.as_deref() == Some(harness.root_scenario_id.as_str()),
        "committed scenario must record the previewed root as its parent"
    );
    assert_eq!(child.name, PREVIEW_NAME);
    assert!(
        !child.doc_hash.is_empty(),
        "committed scenario must have a non-empty document hash"
    );
    assert!(
        child.doc_hash != parent_hash,
        "committed scenario must have a different document hash from its parent"
    );
    let roots = service.list_scenario_tree(&harness.project_id).unwrap();
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0].children.len(), 1);

    harness.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_retains_review_material_but_never_restores_approval() {
    let h = Harness::start("review-restart").await;
    let (other, _) = h
        .running
        .service()
        .create_project_from_inp(
            "other",
            &fixture("0c2/mixed-diameters.inp"),
            ScenarioType::DesignStorm,
            "",
        )
        .unwrap();
    let old = issue_operator_token(&h, OPERATOR_POLICY);
    let pending: Value = decode_json(&preview(&h, &h.root_scenario_id, &old), "pending");
    let approved: Value = decode_json(&preview(&h, &h.root_scenario_id, &old), "approved");
    let handle = approved["handle"].as_str().unwrap();
    let approve = project_path(&h.project_id, &format!("/patches/{handle}/approve"));
    assert_eq!(
        http_request(h.addr, "POST", &approve, Some(&h.admin), Some("{}"), &[]).status,
        200
    );
    let list = project_path(&h.project_id, "/patch-drafts");
    let old_admin = h.admin.clone();
    let h = h.restart().await;
    let get = |path: &str, token: &str| http_request(h.addr, "GET", path, Some(token), None, &[]);
    assert_eq!(get(&list, &old_admin).status, 401);
    let response = get(&list, &h.admin);
    assert_eq!(response.status, 200);
    assert_eq!(response.header("cache-control"), Some("no-store"));
    let page: Value = decode_json(&response, "draft list");
    let drafts = page["drafts"].as_array().unwrap();
    assert_eq!(drafts.len(), 2);
    assert_eq!(drafts[0]["draft_id"], approved["draft_id"]);
    assert_eq!(drafts[1]["draft_id"], pending["draft_id"]);
    let operator = issue_operator_token(&h, OPERATOR_POLICY);
    let reader = h
        .running
        .issue_project_read_token(&h.project_id)
        .await
        .unwrap();
    assert_eq!(get(&list, &operator).status, 401);
    assert_eq!(get(&list, &reader).status, 401);
    assert_eq!(commit(&h, handle, &old).status, 401);
    assert_eq!(
        http_request(h.addr, "POST", &approve, Some(&h.admin), Some("{}"), &[]).status,
        404
    );
    for original in [&pending, &approved] {
        let id = original["draft_id"].as_i64().unwrap();
        let suffix = format!("/patch-drafts/{id}");
        let path = project_path(&h.project_id, &suffix);
        assert_eq!(
            get(&project_path(&other.project_id, &suffix), &h.admin).status,
            404
        );
        assert_eq!(get(&path, &operator).status, 401);
        let copy: Value = decode_json(&get(&path, &h.admin), "review copy");
        assert_eq!(copy["review_only"], true);
        let snapshot = &copy["snapshot"];
        for key in ["scenario_id", "name", "plan", "preview", "cost_comparison"] {
            assert_eq!(snapshot[key], original[key]);
        }
        assert_eq!(snapshot.as_object().unwrap().len(), 5);
        assert_eq!(
            commit(&h, original["handle"].as_str().unwrap(), &operator).status,
            404
        );
        assert_eq!(commit(&h, &id.to_string(), &operator).status, 404);
    }

    // Send the saved inputs through the normal preview path, including the new budget.
    let path = format!("{list}/{}", approved["draft_id"]);
    let copy: Value = decode_json(&get(&path, &h.admin), "review copy");
    let saved = &copy["snapshot"];
    let request = json!({"name":saved["name"], "plan":saved["plan"]}).to_string();
    let preview_path = scenario_path(
        &h.project_id,
        saved["scenario_id"].as_str().unwrap(),
        "/preview",
    );
    let replay = |token: &str| {
        http_request(
            h.addr,
            "POST",
            &preview_path,
            Some(token),
            Some(&request),
            &[],
        )
    };
    let limited = issue_operator_token(&h, ZERO_COST_POLICY);
    assert_eq!(replay(&limited).status, 403);
    let operator = issue_operator_token(&h, OPERATOR_POLICY);
    let fresh: Value = decode_json(&replay(&operator), "new preview");
    assert_eq!(fresh["approved"], false);
    let new_handle = fresh["handle"].as_str().unwrap();
    assert!(new_handle != handle);
    assert_eq!(commit(&h, new_handle, &operator).status, 409);
    let approve = project_path(&h.project_id, &format!("/patches/{new_handle}/approve"));
    assert_eq!(
        http_request(h.addr, "POST", &approve, Some(&h.admin), Some("{}"), &[]).status,
        200
    );
    assert_eq!(commit(&h, new_handle, &operator).status, 200);
    let h = h.restart().await;
    let committed_path = format!("{list}/{}", fresh["draft_id"]);
    assert_eq!(
        http_request(h.addr, "GET", &committed_path, Some(&h.admin), None, &[]).status,
        404
    );
    let tree = h
        .running
        .service()
        .list_scenario_tree(&h.project_id)
        .unwrap();
    assert_eq!(tree[0].children.len(), 1);
    h.running.wait().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rotating_operator_token_invalidates_a_previously_approved_handle() {
    let harness = Harness::start("rotation").await;
    let service = harness.running.service();
    let original = issue_operator_token(&harness, OPERATOR_POLICY);

    let preview_response = preview(&harness, &harness.root_scenario_id, &original);
    assert_eq!(
        preview_response.status, 200,
        "operator preview failed with HTTP {}",
        preview_response.status
    );
    let reviewed: PreviewResponse = decode_json(&preview_response, "preview response");
    assert!(!reviewed.handle.is_empty());
    assert!(reviewed.preview.is_object());
    let handle = reviewed.handle;

    let approve_path = project_path(&harness.project_id, &format!("/patches/{handle}/approve"));
    let approved = http_request(
        harness.addr,
        "POST",
        &approve_path,
        Some(&harness.admin),
        Some("{}"),
        &[],
    );
    assert_eq!(
        approved.status, 200,
        "admin approval must return 200, got HTTP {}",
        approved.status
    );

    let replacement = issue_operator_token(&harness, OPERATOR_POLICY);
    assert!(
        replacement != original,
        "reissuing an operator token must produce a new credential"
    );
    let fresh_response = preview(&harness, &harness.root_scenario_id, &replacement);
    assert_eq!(
        fresh_response.status, 200,
        "the replacement operator token must be usable for a fresh preview, got HTTP {}",
        fresh_response.status
    );
    let fresh: PreviewResponse = decode_json(&fresh_response, "fresh preview response");
    assert!(
        !fresh.handle.is_empty(),
        "fresh preview must also return a non-empty handle"
    );

    let stale = commit(&harness, &handle, &replacement);
    assert!(
        (400..500).contains(&stale.status),
        "a replacement token must not redeem an approved handle, got HTTP {}",
        stale.status
    );
    let roots = service.list_scenario_tree(&harness.project_id).unwrap();
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0].children.len(), 0);
    let parent = service
        .get_scenario(&harness.root_scenario_id)
        .unwrap()
        .expect("root scenario must remain readable");
    assert!(parent.parent_id.is_none());

    harness.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn zero_cost_delta_budget_cannot_persist_a_patch() {
    let harness = Harness::start("zero-cost").await;
    let service = harness.running.service();
    let parent_before = service
        .get_scenario(&harness.root_scenario_id)
        .unwrap()
        .expect("root scenario must exist");
    let parent_hash = parent_before.doc_hash.clone();
    let operator = issue_operator_token(&harness, ZERO_COST_POLICY);

    let preview_response = preview(&harness, &harness.root_scenario_id, &operator);
    assert_eq!(preview_response.status, 403);
    let roots = service.list_scenario_tree(&harness.project_id).unwrap();
    assert_eq!(roots.len(), 1);
    assert!(roots[0].children.is_empty());
    let parent_after = service
        .get_scenario(&harness.root_scenario_id)
        .unwrap()
        .expect("root scenario must remain readable");
    assert!(parent_after.parent_id.is_none());
    assert!(
        parent_after.doc_hash == parent_hash,
        "a rejected over-budget patch must not mutate the root scenario"
    );

    harness.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn operator_mcp_is_stateless_lists_plan_tools_and_reads_the_model_overview() {
    let harness = Harness::start("mcp").await;
    let operator = issue_operator_token(&harness, OPERATOR_POLICY);
    let list_request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/list",
        "params": {}
    })
    .to_string();

    let admin_attempt = mcp_post(&harness, &harness.admin, list_request.clone());
    assert_eq!(
        admin_attempt.status, 401,
        "the workspace admin token must not call the project MCP endpoint, got HTTP {}",
        admin_attempt.status
    );

    let list_response = mcp_post(&harness, &operator, list_request);
    let listed = mcp_json(&list_response, 1, "tools/list");
    let tools = listed
        .pointer("/result/tools")
        .and_then(Value::as_array)
        .expect("tools/list result must contain a tools array");
    let mut names: Vec<&str> = tools
        .iter()
        .map(|tool| {
            tool.get("name")
                .and_then(Value::as_str)
                .expect("each listed tool must have a string name")
        })
        .collect();
    assert_eq!(
        names.len(),
        13,
        "tools/list must expose nine planning tools plus get_task, search_standards, project_memory and diagnose_and_suggest"
    );
    let total = names.len();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), total, "listed tool names must be unique");
    assert_eq!(
        tools
            .iter()
            .filter(|tool| tool["name"] == "diagnose_and_suggest")
            .count(),
        1,
        "tools/list must contain exactly one diagnose_and_suggest"
    );
    assert!(
        names.contains(&"diagnose_and_suggest"),
        "tools/list must include diagnose_and_suggest"
    );
    assert!(
        names.contains(&"get_task"),
        "tools/list must include get_task"
    );
    assert!(
        names.contains(&"get_model_overview"),
        "tools/list must include get_model_overview"
    );

    let call_request = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "get_model_overview",
            "arguments": {"scenario_id": harness.root_scenario_id}
        }
    })
    .to_string();
    let call_response = mcp_post(&harness, &operator, call_request);
    let called = mcp_json(&call_response, 2, "tools/call get_model_overview");
    assert!(
        called.pointer("/result/isError").and_then(Value::as_bool) != Some(true),
        "get_model_overview must not return an MCP tool error"
    );
    let returned_scenario_id = called
        .pointer("/result/structuredContent/scenario_id")
        .and_then(Value::as_str)
        .expect("get_model_overview must return result.structuredContent.scenario_id");
    assert_eq!(
        returned_scenario_id,
        harness.root_scenario_id.as_str(),
        "model overview must describe the requested scenario"
    );

    harness.stop();
}

fn tool_call(h: &Harness, token: &str, name: &str, arguments: Value) -> Value {
    let resp = mcp_post(
        h,
        token,
        json!({"jsonrpc":"2.0","id":11,"method":"tools/call",
        "params":{"name":name,"arguments":arguments}})
        .to_string(),
    );
    let v = mcp_json(&resp, 11, name);
    assert_ne!(
        v["result"]["isError"], true,
        "{name} failed with status {}",
        v["result"]["structuredContent"]["status"]
    );
    v["result"]["structuredContent"].clone()
}

fn poll_task(h: &Harness, token: &str, task: &Value) -> Value {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let data = tool_call(h, token, "get_task", json!({"task_id":task["task_id"]}));
        if data["status"] != "running" {
            return data;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn stdio_and_http_share_review_budget_results_and_report() {
    use std::process::{Command, Stdio};
    let h = Harness::start("stdio").await;
    let op = issue_operator_token(&h, OPERATOR_POLICY);
    let proxy = worker_exe().with_file_name("hydro-mcp-stdio.exe");
    let mut child = Command::new(&proxy)
        .env("HYDRO_SERVER_ADDR", h.addr.to_string())
        .env("HYDRO_PROJECT_ID", &h.project_id)
        .env("HYDRO_PROJECT_TOKEN", &op)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut draft: Value = serde_json::from_str(PREVIEW_BODY).unwrap();
    draft["scenario_id"] = json!(h.root_scenario_id);
    for msg in [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18",
            "capabilities":{},"clientInfo":{"name":"hydro-test","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"preview_patch","arguments":draft}}),
    ] {
        write!(input, "{msg}\r\n").unwrap();
    }
    drop(input);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success() && out.stderr.is_empty());
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(!text.contains(&op) && !text.contains(&h.admin));
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0]["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(lines[1]["result"]["tools"].as_array().unwrap().len(), 13);
    assert!(
        lines[1]["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "diagnose_and_suggest")
    );
    let frozen = &lines[2]["result"]["structuredContent"];
    let handle = frozen["handle"].as_str().expect("stdio preview");
    let path = project_path(&h.project_id, &format!("/patches/{handle}/approve"));
    assert_eq!(
        http_request(h.addr, "POST", &path, Some(&h.admin), Some("{}"), &[]).status,
        200
    );
    let committed = tool_call(&h, &op, "commit_patch", json!({"handle":handle}));
    let sc = &committed["scenario_id"];
    for scenario in [&json!(h.root_scenario_id), sc] {
        let submitted = tool_call(&h, &op, "run_scenario", json!({"scenario_id":scenario}));
        let finished = poll_task(&h, &op, &submitted);
        assert_eq!(finished["status"], "completed");
        let summary = tool_call(
            &h,
            &op,
            "query_bottlenecks",
            json!({"run_id":finished["run_id"]}),
        );
        assert_eq!(summary["scenario_id"], *scenario);
    }
    let path = scenario_path(&h.project_id, &h.root_scenario_id, "/runs");
    assert_eq!(
        http_request(h.addr, "POST", &path, Some(&op), Some("{}"), &[]).status,
        429
    );
    let issue = project_path(&h.project_id, "/read-token");
    let issued = http_request(h.addr, "POST", &issue, Some(&h.admin), None, &[]);
    let reader: TokenResponse = decode_json(&issued, "read grant");
    let list = mcp_post(
        &h,
        &reader.token,
        json!({"jsonrpc":"2.0","id":4,"method":"tools/list","params":{}}).to_string(),
    );
    let listed = mcp_json(&list, 4, "reader");
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "query_bottlenecks");
    let denied = mcp_post(
        &h,
        &reader.token,
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call",
        "params":{"name":"run_scenario","arguments":{"scenario_id":sc}}})
        .to_string(),
    );
    assert_eq!(
        mcp_json(&denied, 5, "reader denied")["result"]["isError"],
        true
    );
    let comparison = tool_call(
        &h,
        &op,
        "compare_scenarios",
        json!({"base_scenario_id":h.root_scenario_id,"scenario_id":sc}),
    );
    assert_eq!(
        comparison["delta_cost_cny"],
        frozen["cost_comparison"]["delta_cost_cny"]
    );
    let base = &comparison["base_run_id"];
    let summary = tool_call(
        &h,
        &reader.token,
        "query_bottlenecks",
        json!({"run_id":base}),
    );
    let rule = summary["outcomes"][0]["rule_id"]
        .as_str()
        .expect("known violation");
    let evidence = tool_call(
        &h,
        &reader.token,
        "query_bottlenecks",
        json!({"run_id":base,"rule_id":rule}),
    );
    assert_eq!(evidence["total"], 1);
    assert_eq!(evidence["outcomes"][0], summary["outcomes"][0]);

    // Real stdio call regression for the 13th operator tool diagnose_and_suggest.
    let mut diagnose_child = Command::new(&proxy)
        .env("HYDRO_SERVER_ADDR", h.addr.to_string())
        .env("HYDRO_PROJECT_ID", &h.project_id)
        .env("HYDRO_PROJECT_TOKEN", &op)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut diagnose_input = diagnose_child.stdin.take().unwrap();
    for msg in [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18",
            "capabilities":{},"clientInfo":{"name":"hydro-test-diagnose","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
            "name":"diagnose_and_suggest",
            "arguments":{"scenario_id":h.root_scenario_id,"run_id":base}
        }}),
    ] {
        write!(diagnose_input, "{msg}\r\n").unwrap();
    }
    drop(diagnose_input);
    let diagnose_out = diagnose_child.wait_with_output().unwrap();
    assert!(diagnose_out.status.success() && diagnose_out.stderr.is_empty());
    let diagnose_text = String::from_utf8(diagnose_out.stdout).unwrap();
    assert!(!diagnose_text.contains(&op) && !diagnose_text.contains(&h.admin));
    let diagnose_lines: Vec<Value> = diagnose_text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(diagnose_lines.len(), 3);
    let stdio_tools = diagnose_lines[1]["result"]["tools"]
        .as_array()
        .expect("stdio tools array");
    assert_eq!(stdio_tools.len(), 13);
    assert_eq!(
        stdio_tools
            .iter()
            .filter(|tool| tool["name"] == "diagnose_and_suggest")
            .count(),
        1
    );
    let diagnosis = &diagnose_lines[2]["result"]["structuredContent"];
    assert_ne!(diagnose_lines[2]["result"]["isError"], true);
    assert_eq!(diagnosis["tool"], "diagnose_and_suggest");
    assert_eq!(diagnosis["read_only"], true);
    assert!(diagnosis["simulation_result_coverage"].is_object());
    assert!(
        diagnosis["simulation_result_coverage_note"]
            .as_str()
            .is_some_and(
                |note| note.contains("无现场观测输入") && note.contains("不提升数据充分性")
            )
    );
    let report = tool_call(&h, &op, "export_report", json!({"scenario_id":sc}));
    let url = report["download_path"].as_str().unwrap();
    let doc = http_request(h.addr, "GET", url, Some(&op), None, &[]);
    assert_eq!(doc.status, 200);
    assert!(doc.body.starts_with(b"PK"));
    assert_eq!(report["bytes"], doc.body.len());
    let events = h.running.service().list_events_after(0, 100).unwrap();
    for name in [
        "patch.approved",
        "scenario.branched",
        "task.submitted",
        "task.finished",
        "report.exported",
    ] {
        assert!(events.iter().any(|e| e.event_type == name), "{name}");
    }
    assert!(
        events
            .iter()
            .all(|e| !e.payload_json.contains(&op) && !e.payload_json.contains(&h.admin))
    );
    let revoke = project_path(&h.project_id, "/operator-token");
    assert_eq!(
        http_request(h.addr, "DELETE", &revoke, Some(&h.admin), None, &[]).status,
        204
    );
    assert_eq!(
        http_request(h.addr, "GET", url, Some(&op), None, &[]).status,
        401
    );
    h.running.wait().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn undersized_output_budget_stops_before_worker_launch() {
    let h = Harness::start("output-limit").await;
    let op = issue_operator_token(
        &h,
        r#"{"max_runs":1,"max_output_bytes":1,"max_cost_delta":1}"#,
    );
    let submitted = tool_call(
        &h,
        &op,
        "run_scenario",
        json!({"scenario_id":h.root_scenario_id}),
    );
    let task = poll_task(&h, &op, &submitted);
    assert_eq!(task["status"], "failed");
    assert!(task["run_id"].is_null());
    assert!(
        h.running
            .service()
            .list_runs_by_scenario(&h.root_scenario_id)
            .unwrap()
            .is_empty()
    );
    h.running.wait().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn in_flight_cancel_and_concurrent_admission() {
    let root = Root::new("cancel");
    let running = start_server(ServerConfig {
        workspace_root: root.path().to_owned(),
        worker_path: worker_exe(),
        max_concurrency: 1,
        ..Default::default()
    })
    .await
    .unwrap();
    let source = root.path().join("long.inp");
    let text = fs::read_to_string(fixture("0c2/mixed-diameters.inp"))
        .unwrap()
        .replace("END_DATE 01/01/2024", "END_DATE 04/01/2024")
        .replace("ROUTING_STEP 5", "ROUTING_STEP 1");
    fs::write(&source, text).unwrap();
    let (p, sc) = running
        .service()
        .create_project_from_inp("cancel", &source, ScenarioType::DesignStorm, "")
        .unwrap();
    let h = Harness {
        addr: running.local_addr(),
        admin: running.token().to_owned(),
        running,
        _root: root,
        project_id: p.project_id,
        root_scenario_id: sc.scenario_id,
    };
    let op = issue_operator_token(&h, OPERATOR_POLICY);
    let submitted = tool_call(
        &h,
        &op,
        "run_scenario",
        json!({"scenario_id":h.root_scenario_id}),
    );
    let path = scenario_path(&h.project_id, &h.root_scenario_id, "/runs");
    assert_eq!(
        http_request(h.addr, "POST", &path, Some(&op), Some("{}"), &[]).status,
        429
    );
    tool_call(
        &h,
        &op,
        "cancel_task",
        json!({"task_id":submitted["task_id"]}),
    );
    let cancelled = poll_task(&h, &op, &submitted);
    assert_eq!(cancelled["status"], "cancelled");
    assert!(cancelled["run_id"].is_string());
    h.running.wait().await;
}
