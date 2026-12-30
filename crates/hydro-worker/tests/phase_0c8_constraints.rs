//! Phase 0C8 acceptance tests: explicit project hard constraints, revision
//! freezing, commit revalidation and all-entry enforcement.
#![cfg(windows)]

use hydro_domain::{
    catalog::PipeCatalog,
    cost::PriceBook,
    patch::{Attribute, ElementSelector, PatchOperation, PatchPlan, ValueChange},
    rules::ScenarioType,
};
use hydro_host::application::{AppError, WorkspaceService};
use hydro_host::constraints::{ConstraintField, ObjectType, ProjectConstraint};
use hydro_host::server::{RunningServer, ServerConfig, start_server};
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const OPERATOR_POLICY: &str =
    r#"{"max_runs":2,"max_output_bytes":67108864,"max_cost_delta":100000000.0}"#;

fn worker_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_hydro-worker"))
}

fn repo_root() -> PathBuf {
    fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap()
}

fn fixture(relative: &str) -> PathBuf {
    repo_root().join("fixtures").join(relative)
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

struct Root(PathBuf);

impl Root {
    fn new(case: &str) -> Self {
        let path = worker_exe()
            .parent()
            .unwrap()
            .join(format!("e2e-0c8-{case}-{}", std::process::id()));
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

#[derive(Deserialize)]
struct TokenResponse {
    token: String,
}

struct Harness {
    running: RunningServer,
    _root: Root,
    addr: SocketAddr,
    admin: String,
    project_id: String,
    root_scenario_id: String,
    model_version: String,
}

impl Harness {
    async fn start(case: &str, fixture_relative: &str) -> Self {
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
        let inp = fixture(fixture_relative);
        let (project, scenario) = running
            .service()
            .create_project_from_inp(
                &format!("constraints-{case}"),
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
            model_version: project.base_doc_hash,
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
    );
    assert_eq!(
        response.status, 200,
        "operator-token issue failed with HTTP {}",
        response.status
    );
    let decoded: TokenResponse = decode_json(&response, "operator-token response");
    decoded.token
}

#[allow(clippy::too_many_arguments)]
fn constraint_value(
    project_id: &str,
    constraint_id: &str,
    model_version: &str,
    scenario_ids: &[&str],
    object_type: &str,
    object_ids: &[&str],
    fields: &[&str],
    expires_at: i64,
) -> Value {
    json!({
        "constraint_id": constraint_id,
        "project_id": project_id,
        "model_version": model_version,
        "scenario_ids": scenario_ids,
        "object_type": object_type,
        "object_ids": object_ids,
        "fields": fields,
        "expires_at": expires_at,
    })
}

fn confirm_to(h: &Harness, project_id: &str, body: &str) -> HttpResponse {
    let path = project_path(project_id, "/constraints/confirm");
    http_request(h.addr, "POST", &path, Some(&h.admin), Some(body))
}

fn confirm(h: &Harness, body: &str) -> HttpResponse {
    confirm_to(h, &h.project_id, body)
}

fn revoke_to(h: &Harness, project_id: &str, id: &str) -> HttpResponse {
    let path = project_path(project_id, &format!("/constraints/{id}/revoke"));
    http_request(h.addr, "POST", &path, Some(&h.admin), Some("{}"))
}

fn revoke(h: &Harness, id: &str) -> HttpResponse {
    revoke_to(h, &h.project_id, id)
}

fn supersede(h: &Harness, id: &str, body: &str) -> HttpResponse {
    let path = project_path(&h.project_id, &format!("/constraints/{id}/supersede"));
    http_request(h.addr, "POST", &path, Some(&h.admin), Some(body))
}

fn get_constraints_to(h: &Harness, project_id: &str, token: &str) -> HttpResponse {
    let path = project_path(project_id, "/constraints");
    http_request(h.addr, "GET", &path, Some(token), None)
}

fn get_constraints(h: &Harness, token: &str) -> HttpResponse {
    get_constraints_to(h, &h.project_id, token)
}

fn by_ids(id: &str) -> Value {
    json!({"ByIds":[id]})
}

fn set_attr(selector: Value, attribute: &str, value: f64) -> Value {
    json!({"SetAttribute":{
        "selector":selector,"attribute":attribute,"value":{"Absolute":value}
    }})
}

fn upgrade(selector: Value, series: &str, step: i32) -> Value {
    json!({"UpgradeDiameter":{
        "selector":selector,"series":series,"step":step,
        "use_inner_diameter":false,"update_roughness":false
    }})
}

fn preview_with_ops(
    h: &Harness,
    scenario_id: &str,
    token: &str,
    operations: Vec<Value>,
) -> HttpResponse {
    let body = json!({"name":"test","plan":{"operations":operations}}).to_string();
    let path = scenario_path(&h.project_id, scenario_id, "/preview");
    http_request(h.addr, "POST", &path, Some(token), Some(&body))
}

fn approve(h: &Harness, handle: &str) -> HttpResponse {
    let path = project_path(&h.project_id, &format!("/patches/{handle}/approve"));
    http_request(h.addr, "POST", &path, Some(&h.admin), Some("{}"))
}

fn commit(h: &Harness, handle: &str, token: &str) -> HttpResponse {
    let path = project_path(&h.project_id, &format!("/patches/{handle}/commit"));
    http_request(h.addr, "POST", &path, Some(token), Some("{}"))
}

fn tree_children(h: &Harness, scenario_id: &str) -> usize {
    fn find(nodes: &[hydro_host::application::ScenarioTreeNode], id: &str) -> Option<usize> {
        for node in nodes {
            if node.scenario.scenario_id == id {
                return Some(node.children.len());
            }
            if let Some(found) = find(&node.children, id) {
                return Some(found);
            }
        }
        None
    }
    let tree = h
        .running
        .service()
        .list_scenario_tree(&h.project_id)
        .unwrap();
    find(&tree, scenario_id).unwrap_or(0)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn constraint_admin_scope_validation_permissions_audit_and_cross_project() {
    let h = Harness::start("admin", "0a1/epanet_us_dw.inp").await;
    let operator = issue_operator_token(&h, OPERATOR_POLICY);
    let reader = h
        .running
        .issue_project_read_token(&h.project_id)
        .await
        .unwrap();
    let (other, other_scenario) = h
        .running
        .service()
        .create_project_from_inp(
            "other",
            &fixture("0a1/epanet_us_dw.inp"),
            ScenarioType::DesignStorm,
            "",
        )
        .unwrap();
    let expires = now_secs() + 3600;
    let valid = |id: &str| {
        constraint_value(
            &h.project_id,
            id,
            &h.model_version,
            &[&h.root_scenario_id],
            "Pipe",
            &["P10"],
            &["Diameter"],
            expires,
        )
        .to_string()
    };

    for token in [&operator, &reader] {
        assert_eq!(get_constraints(&h, token).status, 401);
        assert_eq!(
            http_request(
                h.addr,
                "POST",
                &project_path(&h.project_id, "/constraints/confirm"),
                Some(token),
                Some(&valid("c-perm")),
            )
            .status,
            401
        );
        assert_eq!(
            http_request(
                h.addr,
                "POST",
                &project_path(&h.project_id, "/constraints/c-perm/revoke"),
                Some(token),
                Some("{}"),
            )
            .status,
            401
        );
        assert_eq!(
            http_request(
                h.addr,
                "POST",
                &project_path(&h.project_id, "/constraints/c-perm/supersede"),
                Some(token),
                Some(&valid("c-perm")),
            )
            .status,
            401
        );
    }

    let empty = get_constraints(&h, &h.admin);
    assert_eq!(empty.status, 200);
    assert_eq!(empty.header("cache-control"), Some("no-store"));
    let state: Value = decode_json(&empty, "empty constraint state");
    assert_eq!(state["revision"], 0);
    assert_eq!(state["constraints"].as_array().unwrap().len(), 0);
    assert_eq!(state["revisions"].as_array().unwrap().len(), 0);

    let invalids = [
        constraint_value(
            "wrong-project",
            "c-bad",
            &h.model_version,
            &[&h.root_scenario_id],
            "Pipe",
            &["P10"],
            &["Diameter"],
            expires,
        )
        .to_string(),
        constraint_value(
            &h.project_id,
            "c-bad",
            &"0".repeat(64),
            &[&h.root_scenario_id],
            "Pipe",
            &["P10"],
            &["Diameter"],
            expires,
        )
        .to_string(),
        constraint_value(
            &h.project_id,
            "c-bad",
            &h.model_version,
            &[],
            "Pipe",
            &["P10"],
            &["Diameter"],
            expires,
        )
        .to_string(),
        constraint_value(
            &h.project_id,
            "c-bad",
            &h.model_version,
            &["missing-scenario"],
            "Pipe",
            &["P10"],
            &["Diameter"],
            expires,
        )
        .to_string(),
        constraint_value(
            &h.project_id,
            "c-bad",
            &h.model_version,
            &[&other_scenario.scenario_id],
            "Pipe",
            &["P10"],
            &["Diameter"],
            expires,
        )
        .to_string(),
        constraint_value(
            &h.project_id,
            "c-bad",
            &h.model_version,
            &[&h.root_scenario_id],
            "Pipe",
            &[],
            &["Diameter"],
            expires,
        )
        .to_string(),
        constraint_value(
            &h.project_id,
            "c-bad",
            &h.model_version,
            &[&h.root_scenario_id],
            "Pipe",
            &["P10"],
            &[],
            expires,
        )
        .to_string(),
        constraint_value(
            &h.project_id,
            "c-bad",
            &h.model_version,
            &[&h.root_scenario_id],
            "Pipe",
            &["P10"],
            &["Diameter"],
            now_secs() - 1,
        )
        .to_string(),
    ];
    for body in invalids {
        let response = confirm(&h, &body);
        assert_eq!(
            response.status, 422,
            "invalid constraint {body} returned HTTP {}",
            response.status
        );
    }

    let before = h.running.service().latest_event_id().unwrap();
    let response = confirm(&h, &valid("c-1"));
    assert_eq!(response.status, 200);
    let mutation: Value = decode_json(&response, "confirm");
    assert_eq!(mutation["revision"], 1);
    assert_eq!(mutation["action"], "confirm");
    assert_eq!(mutation["constraint_id"], "c-1");
    assert_eq!(mutation["constraint"]["object_type"], "Pipe");
    assert_eq!(confirm(&h, &valid("c-1")).status, 409);

    let state: Value = decode_json(&get_constraints(&h, &h.admin), "state");
    assert_eq!(state["revision"], 1);
    assert_eq!(state["constraints"].as_array().unwrap().len(), 1);
    assert_eq!(state["constraints"][0]["constraint_id"], "c-1");
    assert_eq!(state["revisions"].as_array().unwrap().len(), 1);
    assert_eq!(state["revisions"][0]["action"], "confirm");

    let events = h
        .running
        .service()
        .list_events_after_filtered(before, Some(&h.project_id), 100)
        .unwrap();
    let confirmed: Vec<_> = events
        .iter()
        .filter(|event| event.event_type == "constraint.confirmed")
        .collect();
    assert_eq!(confirmed.len(), 1);
    let payload: Value = serde_json::from_str(&confirmed[0].payload_json).unwrap();
    assert_eq!(payload["revision"], 1);
    assert_eq!(payload["constraint_id"], "c-1");

    let other_state: Value = decode_json(
        &get_constraints_to(&h, &other.project_id, &h.admin),
        "other state",
    );
    assert_eq!(other_state["revision"], 0);
    assert_eq!(revoke_to(&h, &other.project_id, "c-1").status, 404);
    let other_body = constraint_value(
        &other.project_id,
        "c-other",
        &other.base_doc_hash,
        &[&other_scenario.scenario_id],
        "Pipe",
        &["P10"],
        &["Diameter"],
        expires,
    )
    .to_string();
    assert_eq!(confirm_to(&h, &other.project_id, &other_body).status, 200);
    let other_state: Value = decode_json(
        &get_constraints_to(&h, &other.project_id, &h.admin),
        "other state",
    );
    assert_eq!(other_state["revision"], 1);
    assert_eq!(other_state["constraints"][0]["constraint_id"], "c-other");
    let mismatch = constraint_value(
        &h.project_id,
        "c-mismatch",
        &h.model_version,
        &[&h.root_scenario_id],
        "Pipe",
        &["P10"],
        &["Diameter"],
        expires,
    )
    .to_string();
    assert_eq!(confirm_to(&h, &other.project_id, &mismatch).status, 422);

    assert_eq!(revoke(&h, "missing").status, 404);
    let response = revoke(&h, "c-1");
    assert_eq!(response.status, 200);
    let mutation: Value = decode_json(&response, "revoke");
    assert_eq!(mutation["revision"], 2);
    assert_eq!(mutation["action"], "revoke");
    let state: Value = decode_json(&get_constraints(&h, &h.admin), "state");
    assert_eq!(state["revision"], 2);
    assert_eq!(state["constraints"].as_array().unwrap().len(), 0);

    assert_eq!(confirm(&h, &valid("c-2")).status, 200);
    let replacement = constraint_value(
        &h.project_id,
        "c-3",
        &h.model_version,
        &[&h.root_scenario_id],
        "Pipe",
        &["P10"],
        &["Length"],
        expires,
    )
    .to_string();
    let response = supersede(&h, "c-2", &replacement);
    assert_eq!(response.status, 200);
    let mutation: Value = decode_json(&response, "supersede");
    assert_eq!(mutation["revision"], 4);
    assert_eq!(mutation["action"], "supersede");
    assert_eq!(mutation["constraint_id"], "c-3");
    assert_eq!(mutation["replaced_constraint_id"], "c-2");
    let state: Value = decode_json(&get_constraints(&h, &h.admin), "state");
    assert_eq!(state["revision"], 4);
    assert_eq!(state["constraints"].as_array().unwrap().len(), 1);
    assert_eq!(state["constraints"][0]["constraint_id"], "c-3");
    assert_eq!(supersede(&h, "c-2", &replacement).status, 404);

    let events = h
        .running
        .service()
        .list_events_after_filtered(before, Some(&h.project_id), 100)
        .unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event_type == "constraint.confirmed")
            .count(),
        2
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event_type == "constraint.revoked")
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event.event_type == "constraint.superseded")
            .count(),
        1
    );
    h.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn preview_and_commit_enforce_hits_fields_revision_freeze_and_restart() {
    let h = Harness::start("enforce", "0a1/epanet_us_dw.inp").await;
    let operator = issue_operator_token(&h, OPERATOR_POLICY);
    let expires = now_secs() + 3600;
    let c_diam = constraint_value(
        &h.project_id,
        "c-diam",
        &h.model_version,
        &[&h.root_scenario_id],
        "Pipe",
        &["P10"],
        &["Diameter"],
        expires,
    )
    .to_string();
    assert_eq!(confirm(&h, &c_diam).status, 200);

    let blocked = vec![
        vec![set_attr(by_ids("P10"), "Diameter", 16.0)],
        vec![upgrade(by_ids("P10"), "K9", 1)],
        vec![set_attr(json!({"ByPrefix":"P"}), "Diameter", 16.0)],
        vec![set_attr(
            json!({"ByDiameterRangeMm":{"min":0.0,"max":1000.0}}),
            "Diameter",
            16.0,
        )],
        vec![set_attr(json!("AllPipesOrConduits"), "Diameter", 16.0)],
    ];
    for operations in blocked {
        let response = preview_with_ops(&h, &h.root_scenario_id, &operator, operations);
        assert_eq!(
            response.status, 422,
            "batch/selector bypass must be rejected, got HTTP {}",
            response.status
        );
    }
    assert_eq!(tree_children(&h, &h.root_scenario_id), 0);
    let drafts_response = http_request(
        h.addr,
        "GET",
        &project_path(&h.project_id, "/patch-drafts"),
        Some(&h.admin),
        None,
    );
    let drafts: Value = decode_json(&drafts_response, "drafts");
    assert_eq!(drafts["drafts"].as_array().unwrap().len(), 0);

    let allowed_field = preview_with_ops(
        &h,
        &h.root_scenario_id,
        &operator,
        vec![set_attr(by_ids("P10"), "Length", 1500.0)],
    );
    assert_eq!(allowed_field.status, 200);
    let view: Value = decode_json(&allowed_field, "length preview");
    assert_eq!(view["constraint_revision"], 1);
    assert_eq!(view["model_version"], h.model_version);

    let allowed_id = preview_with_ops(
        &h,
        &h.root_scenario_id,
        &operator,
        vec![set_attr(by_ids("P11"), "Diameter", 12.0)],
    );
    assert_eq!(allowed_id.status, 200);
    let view: Value = decode_json(&allowed_id, "p2 preview");
    assert_eq!(view["constraint_revision"], 1);
    let handle = view["handle"].as_str().unwrap().to_owned();
    assert_eq!(approve(&h, &handle).status, 200);

    let c_len = constraint_value(
        &h.project_id,
        "c-len",
        &h.model_version,
        &[&h.root_scenario_id],
        "Pipe",
        &["P11"],
        &["Length"],
        expires,
    )
    .to_string();
    assert_eq!(confirm(&h, &c_len).status, 200);
    let before_branch = h.running.service().latest_event_id().unwrap();
    let stale = commit(&h, &handle, &operator);
    assert_eq!(
        stale.status, 409,
        "approved handle must be invalidated by a constraint revision change"
    );
    assert_eq!(commit(&h, &handle, &operator).status, 404);
    assert_eq!(tree_children(&h, &h.root_scenario_id), 0);
    let events = h
        .running
        .service()
        .list_events_after_filtered(before_branch, Some(&h.project_id), 100)
        .unwrap();
    assert!(
        events
            .iter()
            .all(|event| event.event_type != "scenario.branched")
    );

    let fresh = preview_with_ops(
        &h,
        &h.root_scenario_id,
        &operator,
        vec![set_attr(by_ids("P11"), "Diameter", 12.0)],
    );
    assert_eq!(fresh.status, 200);
    let view: Value = decode_json(&fresh, "fresh preview");
    assert_eq!(view["constraint_revision"], 2);
    let handle = view["handle"].as_str().unwrap().to_owned();
    assert_eq!(approve(&h, &handle).status, 200);
    let committed = commit(&h, &handle, &operator);
    assert_eq!(committed.status, 200);
    let child: Value = decode_json(&committed, "commit");
    assert_ne!(child["scenario_id"].as_str().unwrap(), h.root_scenario_id);
    assert_eq!(tree_children(&h, &h.root_scenario_id), 1);
    let parent = h
        .running
        .service()
        .get_scenario(&h.root_scenario_id)
        .unwrap()
        .unwrap();
    assert!(parent.parent_id.is_none());

    let len_preview = preview_with_ops(
        &h,
        &h.root_scenario_id,
        &operator,
        vec![set_attr(by_ids("P11"), "Diameter", 12.0)],
    );
    assert_eq!(len_preview.status, 200);
    let view: Value = decode_json(&len_preview, "len preview");
    let stale_handle = view["handle"].as_str().unwrap().to_owned();
    assert_eq!(approve(&h, &stale_handle).status, 200);
    let replacement = constraint_value(
        &h.project_id,
        "c-rough",
        &h.model_version,
        &[&h.root_scenario_id],
        "Pipe",
        &["P11"],
        &["Roughness"],
        expires,
    )
    .to_string();
    assert_eq!(supersede(&h, "c-len", &replacement).status, 200);
    assert_eq!(
        commit(&h, &stale_handle, &operator).status,
        409,
        "superseding a constraint must invalidate an earlier approval"
    );
    assert_eq!(tree_children(&h, &h.root_scenario_id), 1);
    assert_eq!(
        preview_with_ops(
            &h,
            &h.root_scenario_id,
            &operator,
            vec![set_attr(by_ids("P11"), "Length", 900.0)],
        )
        .status,
        200
    );
    assert_eq!(
        preview_with_ops(
            &h,
            &h.root_scenario_id,
            &operator,
            vec![set_attr(by_ids("P11"), "Roughness", 0.001)],
        )
        .status,
        422
    );

    assert_eq!(revoke(&h, "c-diam").status, 200);
    let response = preview_with_ops(
        &h,
        &h.root_scenario_id,
        &operator,
        vec![set_attr(by_ids("P10"), "Diameter", 16.0)],
    );
    assert_eq!(response.status, 200);
    let view: Value = decode_json(&response, "revoked preview");
    assert_eq!(view["constraint_revision"], 4);

    let c_restart = constraint_value(
        &h.project_id,
        "c-restart",
        &h.model_version,
        &[&h.root_scenario_id],
        "Pipe",
        &["P10"],
        &["Diameter"],
        expires,
    )
    .to_string();
    assert_eq!(confirm(&h, &c_restart).status, 200);
    let h = h.restart().await;
    let state: Value = decode_json(&get_constraints(&h, &h.admin), "state after restart");
    assert_eq!(state["revision"], 5);
    let active = state["constraints"].as_array().unwrap();
    assert_eq!(active.len(), 2);
    assert!(active.iter().any(|item| item["constraint_id"] == "c-rough"));
    assert!(
        active
            .iter()
            .any(|item| item["constraint_id"] == "c-restart")
    );
    assert_eq!(state["revisions"].as_array().unwrap().len(), 5);
    let operator = issue_operator_token(&h, OPERATOR_POLICY);
    assert_eq!(
        preview_with_ops(
            &h,
            &h.root_scenario_id,
            &operator,
            vec![set_attr(by_ids("P10"), "Diameter", 16.0)],
        )
        .status,
        422
    );
    assert_eq!(
        preview_with_ops(
            &h,
            &h.root_scenario_id,
            &operator,
            vec![set_attr(by_ids("P11"), "Diameter", 12.0)],
        )
        .status,
        200
    );
    assert_eq!(
        preview_with_ops(
            &h,
            &h.root_scenario_id,
            &operator,
            vec![set_attr(by_ids("P11"), "Roughness", 0.001)],
        )
        .status,
        422
    );
    assert_eq!(
        preview_with_ops(
            &h,
            &h.root_scenario_id,
            &operator,
            vec![set_attr(by_ids("P11"), "Length", 900.0)],
        )
        .status,
        200
    );
    h.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn swmm_field_mapping_object_type_and_constraint_expiry() {
    let h = Harness::start("swmm", "0c2/mixed-diameters.inp").await;
    let operator = issue_operator_token(&h, OPERATOR_POLICY);
    let short_expiry = now_secs() + 2;
    let c_geom = constraint_value(
        &h.project_id,
        "c-geom",
        &h.model_version,
        &[&h.root_scenario_id],
        "Conduit",
        &["SMALL"],
        &["Diameter"],
        short_expiry,
    )
    .to_string();
    assert_eq!(confirm(&h, &c_geom).status, 200);

    assert_eq!(
        preview_with_ops(
            &h,
            &h.root_scenario_id,
            &operator,
            vec![set_attr(by_ids("SMALL"), "Diameter", 0.4)],
        )
        .status,
        422,
        "SWMM XSECTIONS Geom1 diff must match restricted Diameter"
    );
    assert_eq!(
        preview_with_ops(
            &h,
            &h.root_scenario_id,
            &operator,
            vec![set_attr(by_ids("SMALL"), "Length", 120.0)],
        )
        .status,
        200
    );
    assert_eq!(
        preview_with_ops(
            &h,
            &h.root_scenario_id,
            &operator,
            vec![set_attr(by_ids("LARGE"), "Diameter", 0.4)],
        )
        .status,
        200
    );

    let c_pipe = constraint_value(
        &h.project_id,
        "c-pipe",
        &h.model_version,
        &[&h.root_scenario_id],
        "Pipe",
        &["SMALL"],
        &["Diameter"],
        now_secs() + 3600,
    )
    .to_string();
    assert_eq!(confirm(&h, &c_pipe).status, 200);
    let c_manning = constraint_value(
        &h.project_id,
        "c-manning",
        &h.model_version,
        &[&h.root_scenario_id],
        "Conduit",
        &["SMALL"],
        &["ManningN"],
        now_secs() + 3600,
    )
    .to_string();
    assert_eq!(confirm(&h, &c_manning).status, 200);
    assert_eq!(
        preview_with_ops(
            &h,
            &h.root_scenario_id,
            &operator,
            vec![set_attr(by_ids("SMALL"), "ManningN", 0.02)],
        )
        .status,
        422,
        "SWMM Manning n diff must match restricted ManningN"
    );

    let deadline = Instant::now() + Duration::from_secs(6);
    while now_secs() <= short_expiry {
        assert!(Instant::now() < deadline, "waiting for constraint expiry");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let response = preview_with_ops(
        &h,
        &h.root_scenario_id,
        &operator,
        vec![set_attr(by_ids("SMALL"), "Diameter", 0.4)],
    );
    assert_eq!(
        response.status, 200,
        "expired constraint must stop blocking, and Pipe must not match Conduit"
    );
    let view: Value = decode_json(&response, "after expiry");
    assert_eq!(view["constraint_revision"], 3);
    assert_eq!(
        preview_with_ops(
            &h,
            &h.root_scenario_id,
            &operator,
            vec![set_attr(by_ids("SMALL"), "ManningN", 0.02)],
        )
        .status,
        422
    );
    let state: Value = decode_json(&get_constraints(&h, &h.admin), "state");
    assert_eq!(state["revision"], 3);
    h.stop();
}

fn service_plan(attribute: Attribute, id: &str, value: f64) -> PatchPlan {
    PatchPlan {
        operations: vec![PatchOperation::SetAttribute {
            selector: ElementSelector::ByIds(vec![id.into()]),
            attribute,
            value: ValueChange::Absolute(value),
        }],
    }
}

#[test]
fn direct_preview_token_binding_does_not_refresh_old_preview() {
    let root = Root::new("token-service");
    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let catalog = PipeCatalog::default();
    let price_book = PriceBook::sample_reference();
    let (project, root_scenario) = service
        .create_project_from_inp(
            "token-service",
            &fixture("0a1/epanet_us_dw.inp"),
            ScenarioType::DesignStorm,
            "",
        )
        .unwrap();
    let plan = service_plan(Attribute::Diameter, "P11", 12.0);
    let preview_a = service
        .preview_scenario_patch(
            &root_scenario.scenario_id,
            &plan,
            &catalog,
            None,
            &price_book,
        )
        .unwrap();
    assert_eq!(preview_a.constraint_revision, 0);
    let token_a = preview_a
        .preview
        .preview_token
        .clone()
        .expect("preview A must carry a server token");

    let unrelated = ProjectConstraint {
        constraint_id: "c-unrelated".into(),
        project_id: project.project_id.clone(),
        model_version: project.base_doc_hash.clone(),
        scenario_ids: vec![root_scenario.scenario_id.clone()],
        object_type: ObjectType::Pipe,
        object_ids: vec!["P10".into()],
        fields: vec![ConstraintField::Diameter],
        expires_at: now_secs() + 3600,
    };
    assert_eq!(
        service
            .confirm_constraint(&project.project_id, unrelated)
            .unwrap()
            .revision,
        1
    );

    let preview_b = service
        .preview_scenario_patch(
            &root_scenario.scenario_id,
            &plan,
            &catalog,
            None,
            &price_book,
        )
        .unwrap();
    assert_eq!(preview_b.constraint_revision, 1);
    assert_eq!(preview_b.preview.patch_hash, preview_a.preview.patch_hash);
    let token_b = preview_b
        .preview
        .preview_token
        .clone()
        .expect("preview B must carry a server token");
    assert_ne!(token_a, token_b);

    let before = service.latest_event_id().unwrap();
    let error = service
        .branch_scenario(
            &root_scenario.scenario_id,
            "child-a",
            ScenarioType::Normal,
            &plan,
            &preview_a.preview,
            &catalog,
            "",
        )
        .unwrap_err();
    assert!(
        matches!(error, AppError::Conflict(_)),
        "old preview A must not borrow preview B's revision: {error}"
    );
    assert_eq!(
        service.list_scenario_tree(&project.project_id).unwrap()[0]
            .children
            .len(),
        0
    );
    let events = service
        .list_events_after_filtered(before, Some(&project.project_id), 100)
        .unwrap();
    assert!(
        events
            .iter()
            .all(|event| event.event_type != "scenario.branched"),
        "rejected commit must not write branch events"
    );

    let child_b = service
        .branch_scenario(
            &root_scenario.scenario_id,
            "child-b",
            ScenarioType::Normal,
            &plan,
            &preview_b.preview,
            &catalog,
            "",
        )
        .unwrap();
    assert_eq!(
        child_b.parent_id.as_deref(),
        Some(root_scenario.scenario_id.as_str())
    );
    assert_eq!(
        service.list_scenario_tree(&project.project_id).unwrap()[0]
            .children
            .len(),
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gateway_handle_binding_does_not_refresh_old_preview() {
    let h = Harness::start("token-gateway", "0a1/epanet_us_dw.inp").await;
    let operator = issue_operator_token(&h, OPERATOR_POLICY);
    let operations = vec![set_attr(by_ids("P11"), "Diameter", 12.0)];

    let response_a = preview_with_ops(&h, &h.root_scenario_id, &operator, operations.clone());
    assert_eq!(response_a.status, 200);
    let view_a: Value = decode_json(&response_a, "preview A");
    assert_eq!(view_a["constraint_revision"], 0);
    let handle_a = view_a["handle"].as_str().unwrap().to_owned();
    assert_eq!(approve(&h, &handle_a).status, 200);

    let unrelated = constraint_value(
        &h.project_id,
        "c-unrelated",
        &h.model_version,
        &[&h.root_scenario_id],
        "Pipe",
        &["P10"],
        &["Diameter"],
        now_secs() + 3600,
    )
    .to_string();
    assert_eq!(confirm(&h, &unrelated).status, 200);

    let response_b = preview_with_ops(&h, &h.root_scenario_id, &operator, operations);
    assert_eq!(response_b.status, 200);
    let view_b: Value = decode_json(&response_b, "preview B");
    assert_eq!(view_b["constraint_revision"], 1);
    assert_eq!(
        view_b["preview"]["patch_hash"],
        view_a["preview"]["patch_hash"]
    );
    let handle_b = view_b["handle"].as_str().unwrap().to_owned();
    assert_eq!(approve(&h, &handle_b).status, 200);

    let before = h.running.service().latest_event_id().unwrap();
    assert_eq!(
        commit(&h, &handle_a, &operator).status,
        409,
        "old approved handle A must not borrow preview B's revision"
    );
    assert_eq!(commit(&h, &handle_a, &operator).status, 404);
    assert_eq!(tree_children(&h, &h.root_scenario_id), 0);
    let events = h
        .running
        .service()
        .list_events_after_filtered(before, Some(&h.project_id), 100)
        .unwrap();
    assert!(
        events
            .iter()
            .all(|event| event.event_type != "scenario.branched"),
        "rejected commit must not write branch events"
    );

    let committed = commit(&h, &handle_b, &operator);
    assert_eq!(committed.status, 200);
    let child: Value = decode_json(&committed, "commit B");
    assert_ne!(child["scenario_id"].as_str().unwrap(), h.root_scenario_id);
    assert_eq!(tree_children(&h, &h.root_scenario_id), 1);
    h.stop();
}

#[test]
fn service_patch_entrypoints_share_constraints_and_isolate_projects() {
    let root = Root::new("service");
    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let catalog = PipeCatalog::default();
    let price_book = PriceBook::sample_reference();
    let (project_a, root_a) = service
        .create_project_from_inp(
            "a",
            &fixture("0a1/epanet_us_dw.inp"),
            ScenarioType::DesignStorm,
            "",
        )
        .unwrap();
    let (project_b, root_b) = service
        .create_project_from_inp(
            "b",
            &fixture("0a1/epanet_us_dw.inp"),
            ScenarioType::DesignStorm,
            "",
        )
        .unwrap();
    let plan_p1 = service_plan(Attribute::Diameter, "P10", 16.0);
    let plan_p1_alt = service_plan(Attribute::Diameter, "P10", 20.0);
    let preview_a_before = service
        .preview_scenario_patch(&root_a.scenario_id, &plan_p1, &catalog, None, &price_book)
        .unwrap();
    let constraint = ProjectConstraint {
        constraint_id: "c-p1".into(),
        project_id: project_a.project_id.clone(),
        model_version: project_a.base_doc_hash.clone(),
        scenario_ids: vec![root_a.scenario_id.clone()],
        object_type: ObjectType::Pipe,
        object_ids: vec!["P10".into()],
        fields: vec![ConstraintField::Diameter],
        expires_at: now_secs() + 3600,
    };
    let mutation = service
        .confirm_constraint(&project_a.project_id, constraint)
        .unwrap();
    assert_eq!(mutation.revision, 1);

    assert!(matches!(
        service
            .preview_scenario_patch(&root_a.scenario_id, &plan_p1, &catalog, None, &price_book)
            .unwrap_err(),
        AppError::ValidationBlocked(_)
    ));
    assert!(matches!(
        service
            .branch_scenario(
                &root_a.scenario_id,
                "child-a",
                ScenarioType::Normal,
                &plan_p1,
                &preview_a_before.preview,
                &catalog,
                "",
            )
            .unwrap_err(),
        AppError::Conflict(_)
    ));
    let tree = service.list_scenario_tree(&project_a.project_id).unwrap();
    assert_eq!(tree[0].children.len(), 0);

    let preview_b = service
        .preview_scenario_patch(&root_b.scenario_id, &plan_p1, &catalog, None, &price_book)
        .unwrap();
    assert_eq!(preview_b.constraint_revision, 0);
    assert_eq!(
        service
            .constraint_state(&project_b.project_id)
            .unwrap()
            .revision,
        0
    );
    let child_b = service
        .branch_scenario(
            &root_b.scenario_id,
            "child-b",
            ScenarioType::Normal,
            &plan_p1,
            &preview_b.preview,
            &catalog,
            "",
        )
        .unwrap();
    assert_eq!(
        child_b.parent_id.as_deref(),
        Some(root_b.scenario_id.as_str())
    );

    service
        .revoke_constraint(&project_a.project_id, "c-p1")
        .unwrap();
    assert!(matches!(
        service
            .branch_scenario(
                &root_a.scenario_id,
                "child-a",
                ScenarioType::Normal,
                &plan_p1,
                &preview_a_before.preview,
                &catalog,
                "",
            )
            .unwrap_err(),
        AppError::Conflict(_)
    ));
    let preview_a_after = service
        .preview_scenario_patch(&root_a.scenario_id, &plan_p1, &catalog, None, &price_book)
        .unwrap();
    assert_eq!(preview_a_after.constraint_revision, 2);
    let child_a = service
        .branch_scenario(
            &root_a.scenario_id,
            "child-a",
            ScenarioType::Normal,
            &plan_p1,
            &preview_a_after.preview,
            &catalog,
            "",
        )
        .unwrap();
    assert_eq!(
        child_a.parent_id.as_deref(),
        Some(root_a.scenario_id.as_str())
    );

    let child_scope = ProjectConstraint {
        constraint_id: "c-child".into(),
        project_id: project_a.project_id.clone(),
        model_version: project_a.base_doc_hash.clone(),
        scenario_ids: vec![child_a.scenario_id.clone()],
        object_type: ObjectType::Pipe,
        object_ids: vec!["P10".into()],
        fields: vec![ConstraintField::Diameter],
        expires_at: now_secs() + 3600,
    };
    service
        .confirm_constraint(&project_a.project_id, child_scope)
        .unwrap();
    assert!(matches!(
        service
            .preview_scenario_patch(
                &child_a.scenario_id,
                &plan_p1_alt,
                &catalog,
                None,
                &price_book
            )
            .unwrap_err(),
        AppError::ValidationBlocked(_)
    ));
    assert!(
        service
            .preview_scenario_patch(
                &root_a.scenario_id,
                &plan_p1_alt,
                &catalog,
                None,
                &price_book
            )
            .is_ok(),
        "a constraint scoped to a child scenario must not affect its parent"
    );
    service
        .revoke_constraint(&project_a.project_id, "c-child")
        .unwrap();
    let root_scope = ProjectConstraint {
        constraint_id: "c-root".into(),
        project_id: project_a.project_id.clone(),
        model_version: project_a.base_doc_hash.clone(),
        scenario_ids: vec![root_a.scenario_id.clone()],
        object_type: ObjectType::Pipe,
        object_ids: vec!["P10".into()],
        fields: vec![ConstraintField::Diameter],
        expires_at: now_secs() + 3600,
    };
    service
        .confirm_constraint(&project_a.project_id, root_scope)
        .unwrap();
    assert!(matches!(
        service
            .preview_scenario_patch(
                &child_a.scenario_id,
                &plan_p1_alt,
                &catalog,
                None,
                &price_book
            )
            .unwrap_err(),
        AppError::ValidationBlocked(_)
    ));
    assert!(matches!(
        service
            .preview_scenario_patch(
                &root_a.scenario_id,
                &plan_p1_alt,
                &catalog,
                None,
                &price_book
            )
            .unwrap_err(),
        AppError::ValidationBlocked(_)
    ));

    let (project_c, root_c) = service
        .create_project_from_inp("c", &fixture("0a2/Net1.inp"), ScenarioType::DesignStorm, "")
        .unwrap();
    let junction_demand = service_plan(Attribute::Demand, "12", 100.0);
    let pipe_diameter = service_plan(Attribute::Diameter, "12", 12.0);
    let junction_scope = ProjectConstraint {
        constraint_id: "c-junction".into(),
        project_id: project_c.project_id.clone(),
        model_version: project_c.base_doc_hash.clone(),
        scenario_ids: vec![root_c.scenario_id.clone()],
        object_type: ObjectType::Junction,
        object_ids: vec!["12".into()],
        fields: vec![ConstraintField::Demand],
        expires_at: now_secs() + 3600,
    };
    service
        .confirm_constraint(&project_c.project_id, junction_scope)
        .unwrap();
    assert!(matches!(
        service
            .preview_scenario_patch(
                &root_c.scenario_id,
                &junction_demand,
                &catalog,
                None,
                &price_book
            )
            .unwrap_err(),
        AppError::ValidationBlocked(_)
    ));
    assert!(
        service
            .preview_scenario_patch(
                &root_c.scenario_id,
                &pipe_diameter,
                &catalog,
                None,
                &price_book
            )
            .is_ok(),
        "junction 12 constraint must not block pipe 12 diameter"
    );
    let pipe_scope = ProjectConstraint {
        constraint_id: "c-pipe-12".into(),
        project_id: project_c.project_id.clone(),
        model_version: project_c.base_doc_hash.clone(),
        scenario_ids: vec![root_c.scenario_id.clone()],
        object_type: ObjectType::Pipe,
        object_ids: vec!["12".into()],
        fields: vec![ConstraintField::Diameter],
        expires_at: now_secs() + 3600,
    };
    service
        .confirm_constraint(&project_c.project_id, pipe_scope)
        .unwrap();
    assert!(matches!(
        service
            .preview_scenario_patch(
                &root_c.scenario_id,
                &pipe_diameter,
                &catalog,
                None,
                &price_book
            )
            .unwrap_err(),
        AppError::ValidationBlocked(_)
    ));
    assert!(matches!(
        service
            .preview_scenario_patch(
                &root_c.scenario_id,
                &junction_demand,
                &catalog,
                None,
                &price_book
            )
            .unwrap_err(),
        AppError::ValidationBlocked(_)
    ));
    assert!(
        service
            .preview_scenario_patch(&root_b.scenario_id, &plan_p1, &catalog, None, &price_book)
            .is_ok()
    );
}
