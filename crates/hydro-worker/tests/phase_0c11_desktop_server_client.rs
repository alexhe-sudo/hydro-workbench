//! Phase 0C11 acceptance tests: independent `hydro-server` auto-discovery /
//! spawn / reconnect through `HydroServerClient`, SSE catch-up, workbench
//! REST endpoints, AI pending-patch review, optimization, standards evidence,
//! project memory review and permission isolation.
#![cfg(windows)]

use hydro_domain::facts::ExecutionStatus;
use hydro_domain::patch::{ElementSelector, PatchOperation, PatchPlan};
use hydro_host::application::{ProjectMemoryProposalRequest, ProjectMemoryReviewRequest};
use hydro_host::client::{HydroServerClient, RunAdminRequest};
use hydro_host::constraints::{ConstraintField, ObjectType, ProjectConstraint};
use hydro_host::knowledge::{EvidenceStatus, PackStatus, StandardsSearchRequest};
use hydro_host::optimizer::{OptimizationBudget, OptimizationRequest};
use hydro_host::storage::EventRecord;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const OPERATOR_POLICY: &str =
    r#"{"max_runs":5,"max_output_bytes":67108864,"max_cost_delta":100000000.0}"#;

fn worker_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_hydro-worker"))
}

fn server_exe() -> PathBuf {
    worker_exe().with_file_name("hydro-server.exe")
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
            .join(format!("e2e-0c11-{case}-{}", std::process::id()));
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

struct ServerGuard {
    root: PathBuf,
    client: Option<HydroServerClient>,
    disarmed: bool,
}

impl ServerGuard {
    fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            client: None,
            disarmed: false,
        }
    }

    fn adopt(&mut self, client: HydroServerClient) {
        self.client = Some(client);
    }

    fn shutdown(&mut self) {
        if self.disarmed {
            return;
        }
        self.disarmed = true;
        if let Some(client) = self.client.take() {
            let _ = client.shutdown_server();
        } else if self.root.join("server.json").exists()
            && let Ok((client, _)) =
                HydroServerClient::connect_or_spawn(&self.root, &server_exe(), &worker_exe())
        {
            let _ = client.shutdown_server();
        }
    }
}

impl Drop for ServerGuard {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn start_client(root: &Path) -> Result<(HydroServerClient, bool), String> {
    assert!(
        server_exe().is_file(),
        "hydro-server.exe not built at {}; run cargo build -p hydro-host -p hydro-worker first",
        server_exe().display()
    );
    HydroServerClient::connect_or_spawn(root, &server_exe(), &worker_exe())
        .map_err(|error| error.to_string())
}

fn find_node<'a>(
    nodes: &'a [hydro_host::application::ScenarioTreeNode],
    scenario_id: &str,
) -> Option<&'a hydro_host::application::ScenarioTreeNode> {
    for node in nodes {
        if node.scenario.scenario_id == scenario_id {
            return Some(node);
        }
        if let Some(found) = find_node(&node.children, scenario_id) {
            return Some(found);
        }
    }
    None
}

struct HttpResponse {
    status: u16,
    body: Vec<u8>,
}

impl HttpResponse {
    fn text_lossy(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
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

fn decode_json<T: DeserializeOwned>(response: &HttpResponse, what: &str) -> T {
    serde_json::from_slice(&response.body)
        .unwrap_or_else(|error| panic!("{what}: invalid JSON (HTTP {}): {error}", response.status))
}

fn issue_operator_token(addr: SocketAddr, admin: &str, project_id: &str) -> String {
    let response = http_request(
        addr,
        "POST",
        &format!("/api/v1/projects/{project_id}/operator-token"),
        Some(admin),
        Some(OPERATOR_POLICY),
    );
    assert_eq!(
        response.status,
        200,
        "operator-token issue failed with HTTP {} ({})",
        response.status,
        response.text_lossy()
    );
    let value: Value = decode_json(&response, "operator-token");
    value["token"].as_str().expect("token").to_owned()
}

fn issue_read_token(addr: SocketAddr, admin: &str, project_id: &str) -> String {
    let response = http_request(
        addr,
        "POST",
        &format!("/api/v1/projects/{project_id}/read-token"),
        Some(admin),
        None,
    );
    assert_eq!(
        response.status,
        200,
        "read-token issue failed with HTTP {} ({})",
        response.status,
        response.text_lossy()
    );
    let value: Value = decode_json(&response, "read-token");
    value["token"].as_str().expect("token").to_owned()
}

#[test]
fn desktop_client_spawns_and_reuses_independent_server_and_runs_full_workflow() {
    let root = Root::new("desktop-workflow");
    let mut guard = ServerGuard::new(root.path());

    // A stale descriptor/token left by a dead process must not block startup.
    let stale = json!({
        "pid": 999_999,
        "listen_addr": "127.0.0.1:9",
        "protocol_version": "0c1-v1",
        "started_at": 0,
        "workspace_root": root.path().to_string_lossy(),
        "token_file": "server.token",
    });
    fs::write(root.path().join("server.json"), stale.to_string()).unwrap();
    fs::write(root.path().join("server.token"), "stale-token").unwrap();

    let (client, spawned) = start_client(root.path()).expect("connect_or_spawn");
    assert!(spawned, "first client must spawn hydro-server");
    let info = client.connection_info();
    assert!(info.connected);
    assert!(info.pid > 0);
    assert!(info.spawned_by_desktop);
    assert!(!info.protocol_version.is_empty());
    let pid = info.pid;
    let listen_addr = info.listen_addr.clone();

    let created = client
        .create_project(
            "0c11-workflow",
            fixture("0a2/low.inp").to_string_lossy().as_ref(),
            "Normal",
            "desktop workflow",
        )
        .expect("create project");
    assert_eq!(created.project.name, "0c11-workflow");
    let project_id = created.project.project_id.clone();
    let root_scenario = created.root_scenario.scenario_id.clone();

    let projects = client.list_projects().expect("list projects");
    assert!(projects.iter().any(|p| p.project_id == project_id));

    let tree = client
        .list_scenario_tree(&project_id)
        .expect("scenario tree");
    assert_eq!(tree.len(), 1);
    assert_eq!(tree[0].scenario.scenario_id, root_scenario);

    let view = client
        .get_scenario_network_view(&root_scenario)
        .expect("network view");
    assert_eq!(view.engine, "epanet");
    assert!(!view.links.is_empty());

    let cost = client
        .get_scenario_cost(&root_scenario, None)
        .expect("scenario cost");
    assert!(cost.total_cost_cny.is_finite());

    let base_run = client
        .run_scenario(&root_scenario, &RunAdminRequest::default())
        .expect("run base scenario");
    assert_eq!(base_run.run.status, "success");
    assert_eq!(
        base_run.evaluation.execution.status,
        ExecutionStatus::Success
    );

    let link_ids: Vec<String> = view.links.iter().map(|link| link.id.clone()).collect();
    let plan = PatchPlan {
        operations: vec![PatchOperation::UpgradeDiameter {
            selector: ElementSelector::ByIds(link_ids),
            series: "K9".to_owned(),
            step: 1,
            use_inner_diameter: false,
            update_roughness: true,
        }],
    };
    let preview = client
        .preview_scenario_patch(&root_scenario, &plan, None)
        .expect("preview-admin");
    assert!(
        preview.preview.preview_token.is_some(),
        "preview-admin must preserve preview_token for branch-admin validation"
    );
    assert!(!preview.preview.diffs.is_empty());

    let child = client
        .branch_scenario(
            &root_scenario,
            "升径K9+1档",
            "Normal",
            &plan,
            &preview.preview,
            "0c11 desktop",
        )
        .expect("branch-admin");
    assert_eq!(child.parent_id.as_deref(), Some(root_scenario.as_str()));

    let child_run = client
        .run_scenario(&child.scenario_id, &RunAdminRequest::default())
        .expect("run child scenario");
    assert_eq!(child_run.run.status, "success");
    assert_eq!(
        child_run.evaluation.execution.status,
        ExecutionStatus::Success
    );

    let comparison = client
        .compare_scenarios(&root_scenario, &child.scenario_id, None)
        .expect("compare-admin");
    assert_eq!(comparison.base_scenario.scenario_id, root_scenario);
    assert_eq!(comparison.target_scenario.scenario_id, child.scenario_id);
    assert!(!comparison.metric_deltas.is_empty());

    let template = repo_root().join("templates/reports/hydro-calc-book-template.docx");
    let template_text = template.to_string_lossy().into_owned();
    let report_preview = client
        .preview_report(
            &child.scenario_id,
            Some(&root_scenario),
            Some("0C11 计算书"),
            Some("自动生成"),
            None,
            Some(&template_text),
        )
        .expect("report preview");
    assert!(!report_preview.view_model.metadata.report_title.is_empty());
    assert!(!report_preview.figures.is_empty());

    let exported = client
        .export_report(
            &child.scenario_id,
            Some(&root_scenario),
            Some("0C11 计算书"),
            Some("自动生成"),
            None,
            Some(&template_text),
            None,
        )
        .expect("report export");
    assert!(exported.figure_count > 0);
    let exported_path = PathBuf::from(&exported.docx_path);
    assert!(exported_path.is_file());
    assert_eq!(
        exported_path
            .parent()
            .and_then(|parent| parent.file_name())
            .and_then(|name| name.to_str()),
        Some("exports"),
        "default export must be written under <workspace_root>/exports"
    );

    // Simulate desktop exit: dropping the client must not stop the independent server.
    drop(client);
    let (second, spawned_again) = start_client(root.path()).expect("second connect_or_spawn");
    assert!(
        !spawned_again,
        "second client must reuse the running server"
    );
    let second_info = second.connection_info();
    assert!(second_info.connected);
    assert_eq!(second_info.pid, pid);
    assert_eq!(second_info.listen_addr, listen_addr);
    assert!(!second_info.spawned_by_desktop);
    assert_eq!(
        second.list_projects().expect("list after reconnect").len(),
        1
    );

    guard.adopt(second);
    guard.shutdown();
    assert!(!root.path().join("server.json").exists());
    assert!(!root.path().join("server.token").exists());
}

#[test]
fn external_ai_preview_catchup_pending_review_and_commit_run_while_desktop_offline() {
    let root = Root::new("ai-catchup");
    let mut guard = ServerGuard::new(root.path());
    let (client, _) = start_client(root.path()).expect("connect_or_spawn");
    let created = client
        .create_project(
            "0c11-ai",
            fixture("0c2/mixed-diameters.inp")
                .to_string_lossy()
                .as_ref(),
            "DrainageCheck",
            "",
        )
        .expect("create project");
    let project_id = created.project.project_id.clone();
    let root_scenario = created.root_scenario.scenario_id.clone();
    let info = client.connection_info();
    let addr: SocketAddr = info.listen_addr.parse().expect("listen addr");
    let admin_token = fs::read_to_string(root.path().join("server.token"))
        .unwrap()
        .trim()
        .to_owned();
    let operator = issue_operator_token(addr, &admin_token, &project_id);

    let initial: Vec<EventRecord> = client.fetch_events_after(0, 1000).expect("initial events");
    assert!(!initial.is_empty());
    let last_seq = client.last_event_id();
    drop(client);

    let plan_body = json!({
        "name": "AI 升径 SMALL",
        "plan": {"operations": [{"SetAttribute": {
            "selector": {"ByIds": ["SMALL"]},
            "attribute": "Diameter",
            "value": {"Absolute": 0.4}
        }}]}
    })
    .to_string();
    let preview_path = format!("/api/v1/projects/{project_id}/scenarios/{root_scenario}/preview");
    let response = http_request(
        addr,
        "POST",
        &preview_path,
        Some(&operator),
        Some(&plan_body),
    );
    assert_eq!(response.status, 200, "{}", response.text_lossy());
    let approve_view: Value = decode_json(&response, "AI preview approve candidate");
    let handle_approve = approve_view["handle"].as_str().unwrap().to_owned();
    let draft_approve = approve_view["draft_id"].as_i64().unwrap();

    let reject_body = json!({
        "name": "AI 驳回候选",
        "plan": {"operations": [{"SetAttribute": {
            "selector": {"ByIds": ["SMALL"]},
            "attribute": "Diameter",
            "value": {"Absolute": 0.4}
        }}]}
    })
    .to_string();
    let response = http_request(
        addr,
        "POST",
        &preview_path,
        Some(&operator),
        Some(&reject_body),
    );
    assert_eq!(response.status, 200, "{}", response.text_lossy());
    let reject_view: Value = decode_json(&response, "AI preview reject candidate");
    let handle_reject = reject_view["handle"].as_str().unwrap().to_owned();

    let (desktop, spawned) = start_client(root.path()).expect("desktop reconnect");
    assert!(!spawned);
    guard.adopt(desktop);
    let desktop = guard.client.as_ref().unwrap();

    let missed = desktop
        .fetch_events_after(last_seq, 1000)
        .expect("catch-up events");
    assert!(!missed.is_empty());
    for (index, event) in missed.iter().enumerate() {
        assert_eq!(
            event.event_id,
            last_seq + 1 + index as i64,
            "event catch-up must be lossless and contiguous"
        );
    }
    assert!(missed.iter().any(|event| {
        event.event_type == "patch.previewed"
            && event.payload_json.contains(&draft_approve.to_string())
    }));

    let pending = desktop
        .list_pending_ai_patches(&project_id)
        .expect("pending patches");
    let patches = pending["patches"].as_array().expect("patches array");
    assert_eq!(patches.len(), 2);
    assert!(!pending.to_string().contains(&operator));
    for patch in patches {
        assert!(
            patch["preview"].get("preview_token").is_none()
                || patch["preview"]["preview_token"].is_null(),
            "pending patch view must not expose preview tokens"
        );
    }
    assert!(
        patches.iter().any(|patch| {
            patch["handle"] == handle_approve && patch["draft_id"] == draft_approve
        })
    );
    assert!(patches.iter().any(|patch| patch["handle"] == handle_reject));

    let approved = desktop
        .approve_ai_patch(&project_id, &handle_approve)
        .expect("approve patch");
    assert_eq!(approved["approved"], true);
    let rejected = desktop
        .reject_ai_patch(&project_id, &handle_reject)
        .expect("reject patch");
    assert_eq!(rejected["rejected"], true);

    let pending_after = desktop
        .list_pending_ai_patches(&project_id)
        .expect("pending patches after review");
    let remaining = pending_after["patches"].as_array().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0]["handle"], handle_approve);
    assert_eq!(remaining[0]["approved"], true);

    let response = http_request(
        addr,
        "POST",
        &format!("/api/v1/projects/{project_id}/patches/{handle_approve}/commit"),
        Some(&operator),
        Some("{}"),
    );
    assert_eq!(response.status, 200, "{}", response.text_lossy());
    let committed: Value = decode_json(&response, "AI commit");
    let child_id = committed["scenario_id"].as_str().unwrap().to_owned();

    let response = http_request(
        addr,
        "POST",
        &format!("/api/v1/projects/{project_id}/scenarios/{child_id}/runs"),
        Some(&operator),
        Some("{}"),
    );
    assert_eq!(response.status, 202, "{}", response.text_lossy());
    let submitted: Value = decode_json(&response, "AI run submit");
    let task_id = submitted["task_id"].as_str().unwrap().to_owned();

    let deadline = Instant::now() + Duration::from_secs(120);
    let task = loop {
        let response = http_request(
            addr,
            "GET",
            &format!("/api/v1/projects/{project_id}/tasks/{task_id}"),
            Some(&operator),
            None,
        );
        assert_eq!(response.status, 200, "{}", response.text_lossy());
        let value: Value = decode_json(&response, "AI task");
        match value["status"].as_str() {
            Some("completed") => break value,
            Some("failed" | "cancelled" | "interrupted") => {
                panic!("AI task did not complete: {value}")
            }
            _ => {}
        }
        assert!(Instant::now() < deadline, "timed out waiting for AI task");
        thread::sleep(Duration::from_millis(100));
    };
    let run_id = task["run_id"].as_str().expect("task run_id").to_owned();

    let cursor = desktop.last_event_id();
    let new_events = desktop
        .fetch_events_after(cursor, 1000)
        .expect("catch-up after AI commit and run");
    assert!(!new_events.is_empty());
    assert!(new_events.iter().any(|event| {
        event.event_type == "patch.rejected" && event.payload_json.contains(&handle_reject)
    }));
    assert!(new_events.iter().any(|event| {
        event.event_type == "scenario.branched" && event.payload_json.contains(&child_id)
    }));
    assert!(new_events.iter().any(|event| {
        event.event_type == "run.completed" || event.event_type == "task.finished"
    }));

    let tree = desktop.list_scenario_tree(&project_id).expect("tree");
    let node = find_node(&tree, &child_id).expect("branched scenario in tree");
    assert_eq!(
        node.latest_run.as_ref().map(|run| run.run_id.as_str()),
        Some(run_id.as_str())
    );
    let child_view = desktop
        .get_scenario_network_view(&child_id)
        .expect("child network view");
    assert_eq!(child_view.latest_run_id.as_deref(), Some(run_id.as_str()));
    assert!(child_view.has_results);

    guard.shutdown();
}

#[test]
fn desktop_client_optimization_standards_evidence_and_memory_review() {
    let root = Root::new("opt-standards-memory");
    let mut guard = ServerGuard::new(root.path());
    let (client, _) = start_client(root.path()).expect("connect_or_spawn");
    guard.adopt(client);
    let client = guard.client.as_ref().unwrap();

    let created = client
        .create_project(
            "0c11-opt",
            fixture("0c2/mixed-diameters.inp")
                .to_string_lossy()
                .as_ref(),
            "DrainageCheck",
            "",
        )
        .expect("create project");
    let project_id = created.project.project_id.clone();
    let scenario_id = created.root_scenario.scenario_id.clone();
    let model_version = created.project.base_doc_hash.clone();

    let run = client
        .run_scenario(&scenario_id, &RunAdminRequest::default())
        .expect("run base scenario");
    assert_eq!(run.run.status, "success");
    let run_id = run.run.run_id.clone();

    let constraint = ProjectConstraint {
        constraint_id: "c-ai-small".into(),
        project_id: project_id.clone(),
        model_version: model_version.clone(),
        scenario_ids: vec![scenario_id.clone()],
        object_type: ObjectType::Conduit,
        object_ids: vec!["SMALL".into()],
        fields: vec![ConstraintField::Diameter],
        expires_at: now_secs() + 3600,
    };
    let confirmed = client
        .confirm_project_constraint(&project_id, &constraint)
        .expect("confirm constraint");
    assert_eq!(confirmed["revision"], 1);
    assert_eq!(confirmed["action"], "confirm");
    let state = client
        .get_project_constraints(&project_id)
        .expect("constraints");
    assert_eq!(state["revision"], 1);
    assert_eq!(state["constraints"].as_array().unwrap().len(), 1);

    let request = OptimizationRequest {
        base_scenario_id: scenario_id.clone(),
        candidate_link_ids: vec!["SMALL".into()],
        diameter_steps: vec![1],
        pipe_series: None,
        include_pairwise: false,
        budget: OptimizationBudget {
            max_candidates: 1,
            max_cost_delta_cny: Some(1_000_000_000.0),
            max_output_bytes: Some(64 * 1024 * 1024),
        },
        capabilities: None,
        pda: None,
        force_rerun: false,
    };
    let blocked = client
        .optimize_scenario(&request)
        .expect("blocked optimize");
    assert_eq!(blocked.constraint_revision, 1);
    assert_eq!(blocked.runs_executed, 0);
    assert_eq!(blocked.rejected.len(), 1);
    assert_eq!(blocked.rejected[0].reason, "hard_constraint");
    assert_eq!(
        blocked.rejected[0].violated_constraint_ids,
        vec!["c-ai-small".to_owned()]
    );

    let revoked = client
        .revoke_project_constraint(&project_id, "c-ai-small")
        .expect("revoke constraint");
    assert_eq!(revoked["revision"], 2);
    assert_eq!(revoked["action"], "revoke");
    let allowed = client
        .optimize_scenario(&request)
        .expect("allowed optimize");
    assert_eq!(allowed.constraint_revision, 2);
    assert_eq!(allowed.evaluated.len(), 1);
    assert_eq!(allowed.runs_executed, 1);
    assert!(!allowed.pareto_front.is_empty());
    assert!(!allowed.deterministic_fingerprint.is_empty());

    let before = client.standards_status().expect("standards status");
    assert_eq!(before.status, "NotInstalled");
    assert!(before.manifest.is_none());
    let installed = client
        .install_sample_standards_pack()
        .expect("install sample pack");
    assert_eq!(installed.status, "Ready");
    let manifest = installed.manifest.expect("manifest");
    assert_eq!(manifest.pack_version, "1.0.0");
    assert!(Path::new(&installed.pack_path).is_file());
    let after = client.standards_status().expect("standards status ready");
    assert_eq!(after.status, "Ready");

    let search_request = StandardsSearchRequest {
        query_text: Some("充满度".into()),
        ..StandardsSearchRequest::default()
    };
    let hits = client
        .search_standards(&search_request)
        .expect("standards search");
    assert_eq!(hits.pack_status, PackStatus::Ready);
    assert!(hits.total > 0);
    assert!(hits.untrusted_data);
    assert!(
        hits.results
            .iter()
            .any(|hit| { hit.clause.standard_code.contains("GB 50014") && hit.untrusted_data })
    );

    let evidence = client
        .resolve_run_rule_evidence(&project_id, &run_id, "drainage.sewer_fill_dn200_300")
        .expect("run evidence");
    assert_eq!(evidence.status, EvidenceStatus::Verified);
    assert_eq!(evidence.matched_clauses[0].clause_uid, "GB50014-2021-5.2.4");
    assert!(evidence.untrusted_data);

    let annotation = client
        .propose_project_memory(
            &project_id,
            &ProjectMemoryProposalRequest {
                item_type: Some("annotation".into()),
                content: "人工备注：复核充满度".into(),
                source_ref: Some(run_id.clone()),
                scope: None,
                scope_json: None,
                proposed_by: Some("desktop-test".into()),
            },
        )
        .expect("propose annotation");
    assert_eq!(annotation.status, "open");

    let scope = json!({
        "object_type": "Conduit",
        "object_ids": ["LARGE"],
        "fields": ["Diameter"],
        "scenario_ids": [scenario_id.clone()],
        "expires_at": now_secs() + 3600,
    });
    let proposal = client
        .propose_project_memory(
            &project_id,
            &ProjectMemoryProposalRequest {
                item_type: Some("constraint_proposal".into()),
                content: "建议限制 LARGE 管径".into(),
                source_ref: Some(run_id.clone()),
                scope: Some(scope),
                scope_json: None,
                proposed_by: Some("desktop-test".into()),
            },
        )
        .expect("propose constraint");
    assert_eq!(proposal.status, "open");
    assert_eq!(proposal.item_type, "constraint_proposal");

    let reviewed = client
        .review_project_memory(
            &project_id,
            &proposal.memory_id,
            &ProjectMemoryReviewRequest {
                decision: "approve".into(),
                reviewer_note: Some("核对通过".into()),
                scope: None,
            },
        )
        .expect("approve proposal");
    assert_eq!(reviewed.item.status, "approved");
    let mutation = reviewed.constraint.expect("constraint mutation");
    assert_eq!(mutation.action, "confirm");
    assert_eq!(mutation.constraint_id, proposal.memory_id);
    assert_eq!(mutation.revision, 3);

    let memory = client
        .list_project_memory(&project_id)
        .expect("list memory");
    assert_eq!(memory.constraint_revision, 3);
    assert!(memory.untrusted_data);
    assert!(
        memory
            .confirmed_constraints
            .iter()
            .any(|item| item.constraint_id == proposal.memory_id)
    );
    assert!(
        memory
            .items
            .iter()
            .any(|item| item.memory_id == proposal.memory_id && item.status == "approved")
    );

    let rejected = client
        .review_project_memory(
            &project_id,
            &annotation.memory_id,
            &ProjectMemoryReviewRequest {
                decision: "reject".into(),
                reviewer_note: Some("不需要".into()),
                scope: None,
            },
        )
        .expect("reject annotation");
    assert_eq!(rejected.item.status, "rejected");
    assert!(rejected.constraint.is_none());

    let replacement = ProjectConstraint {
        constraint_id: "c-large-v2".into(),
        project_id: project_id.clone(),
        model_version: model_version.clone(),
        scenario_ids: vec![scenario_id.clone()],
        object_type: ObjectType::Conduit,
        object_ids: vec!["LARGE".into()],
        fields: vec![ConstraintField::Diameter],
        expires_at: now_secs() + 7200,
    };
    let superseded = client
        .supersede_project_constraint(&project_id, &proposal.memory_id, &replacement)
        .expect("supersede constraint");
    assert_eq!(superseded["action"], "supersede");
    assert_eq!(superseded["revision"], 4);
    assert_eq!(superseded["replaced_constraint_id"], proposal.memory_id);
    let final_state = client
        .get_project_constraints(&project_id)
        .expect("constraints after supersede");
    assert_eq!(final_state["revision"], 4);
    assert_eq!(final_state["constraints"].as_array().unwrap().len(), 1);
    assert_eq!(final_state["constraints"][0]["constraint_id"], "c-large-v2");

    guard.shutdown();
}

#[test]
fn operator_and_read_tokens_are_denied_workbench_admin_endpoints() {
    let root = Root::new("permissions");
    let mut guard = ServerGuard::new(root.path());
    let (client, _) = start_client(root.path()).expect("connect_or_spawn");
    guard.adopt(client);
    let client = guard.client.as_ref().unwrap();
    let created = client
        .create_project(
            "0c11-perm",
            fixture("0a2/low.inp").to_string_lossy().as_ref(),
            "Normal",
            "",
        )
        .expect("create project");
    let project_id = created.project.project_id.clone();
    let scenario_id = created.root_scenario.scenario_id.clone();
    let info = client.connection_info();
    let addr: SocketAddr = info.listen_addr.parse().expect("listen addr");
    let admin_token = fs::read_to_string(root.path().join("server.token"))
        .unwrap()
        .trim()
        .to_owned();
    let operator = issue_operator_token(addr, &admin_token, &project_id);
    let reader = issue_read_token(addr, &admin_token, &project_id);

    let admin_projects = http_request(addr, "GET", "/api/v1/projects", Some(&admin_token), None);
    assert_eq!(admin_projects.status, 200);
    let admin_status = http_request(
        addr,
        "GET",
        "/api/v1/standards/status",
        Some(&admin_token),
        None,
    );
    assert_eq!(admin_status.status, 200);

    let preview_body = json!({
        "plan": {"operations": [{"SetAttribute": {
            "selector": {"ByIds": ["P"]},
            "attribute": "Diameter",
            "value": {"Absolute": 0.2}
        }}]}
    })
    .to_string();
    let branch_body = json!({
        "name": "x",
        "scenario_type": "Normal",
        "plan": {"operations": []},
        "preview": {
            "base_document_hash": "x",
            "patch_hash": "x",
            "resolved_element_ids": [],
            "resolved_elements_hash": "x",
            "diffs": [],
            "diagnostics": []
        },
        "notes": ""
    })
    .to_string();
    let endpoints: Vec<(&str, String, Option<&str>)> = vec![
        ("GET", "/api/v1/projects".to_owned(), None),
        (
            "GET",
            format!("/api/v1/projects/{project_id}/patches"),
            None,
        ),
        (
            "POST",
            format!("/api/v1/projects/{project_id}/patches/handle-x/reject"),
            Some("{}"),
        ),
        (
            "POST",
            format!("/api/v1/scenarios/{scenario_id}/preview-admin"),
            Some(preview_body.as_str()),
        ),
        (
            "POST",
            format!("/api/v1/scenarios/{scenario_id}/branch-admin"),
            Some(branch_body.as_str()),
        ),
        (
            "POST",
            format!("/api/v1/scenarios/{scenario_id}/run-admin"),
            Some("{}"),
        ),
        (
            "POST",
            "/api/v1/standards/pack/install-sample".to_owned(),
            Some("{}"),
        ),
    ];

    for (method, path, body) in &endpoints {
        for (label, token) in [("operator", &operator), ("read", &reader)] {
            let response = http_request(addr, method, path, Some(token), *body);
            assert_eq!(
                response.status,
                401,
                "{label} token must be denied {method} {path}, got HTTP {} ({})",
                response.status,
                response.text_lossy()
            );
        }
    }
    assert!(
        !root.path().join("hydro-standards-v1.sqlite").exists(),
        "unauthorized install-sample must not create a knowledge pack"
    );
    assert!(
        http_request(
            addr,
            "GET",
            &format!("/api/v1/projects/{project_id}/patches"),
            Some(&admin_token),
            None
        )
        .status
            == 200
    );

    guard.shutdown();
}
