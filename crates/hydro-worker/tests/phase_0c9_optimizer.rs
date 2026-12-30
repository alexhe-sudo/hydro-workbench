//! Phase 0C9 acceptance tests: deterministic batch parameter optimization,
//! Pareto front screening and shared project hard-constraint validation.
#![cfg(windows)]

use hydro_domain::{
    catalog::PipeCatalog,
    cost::PriceBook,
    rules::{RuleOutcomeStatus, RuleSet, ScenarioType},
};
use hydro_host::application::{AppError, RunOptions, WorkspaceService};
use hydro_host::constraints::{ConstraintField, ObjectType, ProjectConstraint};
use hydro_host::optimizer::{OptimizationBudget, OptimizationRequest, OptimizationResult};
use hydro_host::server::{RunningServer, ServerConfig, start_server};
use hydro_host::storage;
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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
            .join(format!("e2e-0c9-{case}-{}", std::process::id()));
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

fn optimization_request(
    scenario_id: &str,
    candidate_link_ids: Vec<String>,
    diameter_steps: Vec<u8>,
    max_candidates: usize,
    max_cost_delta_cny: Option<f64>,
) -> OptimizationRequest {
    OptimizationRequest {
        base_scenario_id: scenario_id.to_owned(),
        candidate_link_ids,
        diameter_steps,
        pipe_series: None,
        include_pairwise: false,
        budget: OptimizationBudget {
            max_candidates,
            max_cost_delta_cny,
            max_output_bytes: Some(64 * 1024 * 1024),
        },
        capabilities: None,
        pda: None,
        force_rerun: false,
    }
}

fn leftover_optimize_dirs(root: &Path) -> Vec<String> {
    let runs_dir = root.join("runs");
    fs::read_dir(runs_dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("optimize-"))
        .collect()
}

#[test]
fn epanet_optimization_is_deterministic_and_isolates_scenarios() {
    let root = Root::new("epanet");
    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let catalog = PipeCatalog::default();
    let price_book = PriceBook::sample_reference();
    let ruleset = RuleSet::cn_gb_baseline();
    let (project, scenario) = service
        .create_project_from_inp(
            "epanet-opt",
            &fixture("0a2/low.inp"),
            ScenarioType::Normal,
            "",
        )
        .unwrap();
    let request = optimization_request(&scenario.scenario_id, Vec::new(), vec![1, 2], 2, None);
    let before_events = service.latest_event_id().unwrap();
    let first = service
        .optimize_scenario(&request, &catalog, &price_book, &ruleset)
        .unwrap();
    let second = service
        .optimize_scenario(&request, &catalog, &price_book, &ruleset)
        .unwrap();
    assert_eq!(
        first, second,
        "identical optimization requests must reproduce the full result"
    );
    assert_eq!(first.project_id, project.project_id);
    assert_eq!(first.base_scenario_id, scenario.scenario_id);
    assert_eq!(first.model_version, project.base_doc_hash);
    assert_eq!(first.constraint_revision, 0);
    assert_eq!(first.runs_executed, 2);
    assert_eq!(first.evaluated.len(), 2);
    assert!(first.rejected.is_empty());

    let step1 = first
        .evaluated
        .iter()
        .find(|candidate| candidate.candidate_id == "single-P-step1")
        .expect("step 1 candidate");
    let step2 = first
        .evaluated
        .iter()
        .find(|candidate| candidate.candidate_id == "single-P-step2")
        .expect("step 2 candidate");
    assert!(
        step1.violation_count >= 1,
        "DN100 must still violate the low-pressure rule: {step1:?}"
    );
    assert_eq!(
        step2.violation_count, 0,
        "DN150 must clear the low-pressure rule: {step2:?}"
    );
    assert!(
        step2.min_pressure_pa.unwrap() > step1.min_pressure_pa.unwrap(),
        "larger diameter must raise minimum pressure"
    );
    assert!(step2.hydraulic_penalty < step1.hydraulic_penalty);
    assert!(
        step2.delta_cost_cny > step1.delta_cost_cny,
        "larger diameter must cost more"
    );
    assert!(step1.is_pareto_optimal && step2.is_pareto_optimal);
    assert_eq!(first.pareto_front.len(), 2);
    assert_eq!(first.pareto_front[0].candidate_id, step2.candidate_id);
    assert_eq!(first.pareto_front[1].candidate_id, step1.candidate_id);
    assert!(step1.dominated_by.is_empty() && step2.dominated_by.is_empty());

    let tree = service.list_scenario_tree(&project.project_id).unwrap();
    assert_eq!(tree.len(), 1);
    assert!(
        tree[0].children.is_empty(),
        "optimization must not write unapproved child scenarios"
    );
    assert!(
        service
            .list_runs_by_scenario(&scenario.scenario_id)
            .unwrap()
            .is_empty(),
        "optimization sandboxes must not persist formal runs"
    );
    assert!(
        leftover_optimize_dirs(root.path()).is_empty(),
        "optimization sandbox directories must be cleaned up"
    );

    let events = service
        .list_events_after_filtered(before_events, Some(&project.project_id), 100)
        .unwrap();
    let completed: Vec<_> = events
        .iter()
        .filter(|event| event.event_type == "optimization.completed")
        .collect();
    assert_eq!(completed.len(), 2);
    let payload: Value = serde_json::from_str(&completed[0].payload_json).unwrap();
    assert_eq!(payload["base_scenario_id"], scenario.scenario_id);
    assert_eq!(payload["constraint_revision"], 0);
    assert_eq!(payload["model_version"], project.base_doc_hash);
    assert_eq!(payload["runs_executed"], 2);
    assert_eq!(payload["pareto_count"], 2);
    assert_eq!(payload["rejected_count"], 0);
}

#[test]
fn swmm_optimization_improves_small_pipe_and_filters_pareto() {
    let root = Root::new("swmm");
    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let catalog = PipeCatalog::default();
    let price_book = PriceBook::sample_reference();
    let ruleset = RuleSet::cn_gb_baseline();
    let (project, scenario) = service
        .create_project_from_inp(
            "swmm-opt",
            &fixture("0c2/mixed-diameters.inp"),
            ScenarioType::DrainageCheck,
            "",
        )
        .unwrap();
    let baseline = service
        .run_scenario(
            &scenario.scenario_id,
            &RunOptions::default(),
            &ruleset,
            &price_book,
            &catalog,
        )
        .unwrap();
    let baseline_violations = baseline
        .evaluation
        .rule_outcomes
        .iter()
        .filter(|outcome| outcome.status == RuleOutcomeStatus::Violation)
        .count();
    assert!(
        baseline_violations >= 1,
        "fixture must begin with a small-pipe fill violation"
    );
    let baseline_depth = baseline
        .evaluation
        .rule_outcomes
        .iter()
        .find(|outcome| outcome.rule_id == "drainage.sewer_fill_dn200_300")
        .and_then(|outcome| outcome.observed_value)
        .expect("baseline small-pipe h/D");

    let request = optimization_request(
        &scenario.scenario_id,
        vec!["SMALL".into()],
        vec![1, 2],
        2,
        None,
    );
    let result = service
        .optimize_scenario(&request, &catalog, &price_book, &ruleset)
        .unwrap();
    assert_eq!(result.runs_executed, 2);
    assert_eq!(result.evaluated.len(), 2);
    assert!(result.rejected.is_empty());
    let step1 = result
        .evaluated
        .iter()
        .find(|candidate| candidate.candidate_id == "single-SMALL-step1")
        .expect("step 1 candidate");
    assert_eq!(step1.violation_count, 0);
    let step1_depth = step1
        .rule_outcomes_summary
        .iter()
        .find(|outcome| outcome.rule_id == "drainage.sewer_fill_dn350_450")
        .and_then(|outcome| outcome.observed_value)
        .expect("upgraded SMALL conduit h/D");
    assert!(
        step1_depth < baseline_depth,
        "upgraded SMALL conduit must reduce h/D: {step1_depth} vs {baseline_depth}"
    );
    assert!(
        result
            .evaluated
            .iter()
            .all(|candidate| candidate.violation_count < baseline_violations),
        "every priced upgrade must improve the baseline violation count"
    );
    assert!(!result.pareto_front.is_empty());
    for window in result.pareto_front.windows(2) {
        let left = &window[0];
        let right = &window[1];
        let ordering = left
            .violation_count
            .cmp(&right.violation_count)
            .then_with(|| left.delta_cost_cny.total_cmp(&right.delta_cost_cny))
            .then_with(|| left.hydraulic_penalty.total_cmp(&right.hydraulic_penalty))
            .then_with(|| left.candidate_id.cmp(&right.candidate_id));
        assert!(
            ordering.is_le(),
            "Pareto front must follow deterministic ascending order"
        );
    }
    let tree = service.list_scenario_tree(&project.project_id).unwrap();
    assert_eq!(tree.len(), 1);
    assert!(
        tree[0].children.is_empty(),
        "optimization must not create scenarios"
    );
    assert_eq!(
        service
            .list_runs_by_scenario(&scenario.scenario_id)
            .unwrap()
            .len(),
        1,
        "only the explicit baseline run may exist"
    );
    assert!(leftover_optimize_dirs(root.path()).is_empty());
}

#[test]
fn hard_constraints_block_explicit_auto_and_pairwise_candidates_and_revoke_restores() {
    let root = Root::new("constraints");
    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let catalog = PipeCatalog::default();
    let price_book = PriceBook::sample_reference();
    let ruleset = RuleSet::cn_gb_baseline();
    let (project, scenario) = service
        .create_project_from_inp(
            "constraint-opt",
            &fixture("0a2/low.inp"),
            ScenarioType::Normal,
            "",
        )
        .unwrap();
    let constraint = ProjectConstraint {
        constraint_id: "c-p-diameter".into(),
        project_id: project.project_id.clone(),
        model_version: project.base_doc_hash.clone(),
        scenario_ids: vec![scenario.scenario_id.clone()],
        object_type: ObjectType::Pipe,
        object_ids: vec!["P".into()],
        fields: vec![ConstraintField::Diameter],
        expires_at: now_secs() + 3600,
    };
    let confirmed = service
        .confirm_constraint(&project.project_id, constraint)
        .unwrap();
    assert_eq!(confirmed.revision, 1);

    let explicit = optimization_request(
        &scenario.scenario_id,
        vec!["P".into()],
        vec![1],
        1,
        Some(1_000_000_000.0),
    );
    let explicit_result = service
        .optimize_scenario(&explicit, &catalog, &price_book, &ruleset)
        .unwrap();
    assert_eq!(explicit_result.constraint_revision, 1);
    assert!(explicit_result.evaluated.is_empty());
    assert_eq!(explicit_result.runs_executed, 0);
    assert_eq!(explicit_result.rejected.len(), 1);
    assert_eq!(explicit_result.rejected[0].reason, "hard_constraint");
    assert_eq!(
        explicit_result.rejected[0].violated_constraint_ids,
        vec!["c-p-diameter"]
    );

    let automatic = optimization_request(
        &scenario.scenario_id,
        Vec::new(),
        vec![1, 2],
        2,
        Some(1_000_000_000.0),
    );
    let automatic_result = service
        .optimize_scenario(&automatic, &catalog, &price_book, &ruleset)
        .unwrap();
    assert_eq!(automatic_result.constraint_revision, 1);
    assert!(automatic_result.evaluated.is_empty());
    assert_eq!(automatic_result.runs_executed, 0);
    assert_eq!(automatic_result.rejected.len(), 2);
    assert!(automatic_result.rejected.iter().all(|candidate| {
        candidate.reason == "hard_constraint"
            && candidate.violated_constraint_ids == vec!["c-p-diameter"]
    }));

    let revoked = service
        .revoke_constraint(&project.project_id, "c-p-diameter")
        .unwrap();
    assert_eq!(revoked.revision, 2);
    let restored = service
        .optimize_scenario(&explicit, &catalog, &price_book, &ruleset)
        .unwrap();
    assert_eq!(restored.constraint_revision, 2);
    assert_eq!(restored.evaluated.len(), 1);
    assert!(restored.rejected.is_empty());
    assert_eq!(restored.runs_executed, 1);

    // Pairwise upgrades must also be blocked when either link is constrained.
    let (pair_project, pair_scenario) = service
        .create_project_from_inp(
            "constraint-pair",
            &fixture("0c2/mixed-diameters.inp"),
            ScenarioType::DrainageCheck,
            "",
        )
        .unwrap();
    let pair_constraint = ProjectConstraint {
        constraint_id: "c-small-diameter".into(),
        project_id: pair_project.project_id.clone(),
        model_version: pair_project.base_doc_hash.clone(),
        scenario_ids: vec![pair_scenario.scenario_id.clone()],
        object_type: ObjectType::Conduit,
        object_ids: vec!["SMALL".into()],
        fields: vec![ConstraintField::Diameter],
        expires_at: now_secs() + 3600,
    };
    service
        .confirm_constraint(&pair_project.project_id, pair_constraint)
        .unwrap();
    let mut pairwise = optimization_request(
        &pair_scenario.scenario_id,
        vec!["LARGE".into(), "SMALL".into()],
        vec![1],
        4,
        None,
    );
    pairwise.include_pairwise = true;
    let pairwise_result = service
        .optimize_scenario(&pairwise, &catalog, &price_book, &ruleset)
        .unwrap();
    assert_eq!(pairwise_result.constraint_revision, 1);
    assert_eq!(pairwise_result.evaluated.len(), 1);
    assert_eq!(
        pairwise_result.evaluated[0].candidate_id,
        "single-LARGE-step1"
    );
    assert_eq!(pairwise_result.rejected.len(), 2);
    assert!(
        pairwise_result
            .rejected
            .iter()
            .all(|candidate| candidate.reason == "hard_constraint"
                && candidate.violated_constraint_ids == vec!["c-small-diameter"])
    );
    assert!(
        pairwise_result
            .rejected
            .iter()
            .any(|candidate| candidate.candidate_id.starts_with("pair-"))
    );
    assert_eq!(pairwise_result.runs_executed, 1);
    assert!(leftover_optimize_dirs(root.path()).is_empty());
}

#[test]
fn corrupted_constraint_history_fails_closed_for_optimizer() {
    let root = Root::new("corrupt");
    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let (project, scenario) = service
        .create_project_from_inp(
            "corrupt-opt",
            &fixture("0a2/low.inp"),
            ScenarioType::Normal,
            "",
        )
        .unwrap();
    let constraint = |id: &str| ProjectConstraint {
        constraint_id: id.into(),
        project_id: project.project_id.clone(),
        model_version: project.base_doc_hash.clone(),
        scenario_ids: vec![scenario.scenario_id.clone()],
        object_type: ObjectType::Pipe,
        object_ids: vec!["P".into()],
        fields: vec![ConstraintField::Diameter],
        expires_at: now_secs() + 3600,
    };
    service
        .confirm_constraint(&project.project_id, constraint("c-p-diameter"))
        .unwrap();
    service
        .confirm_constraint(&project.project_id, constraint("c-p-diameter-2"))
        .unwrap();
    service
        .confirm_constraint(&project.project_id, constraint("c-p-diameter-3"))
        .unwrap();
    drop(service);

    let db_path = root.path().join("workbench.sqlite3");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let deleted = conn
            .execute(
                "DELETE FROM project_constraint_revisions WHERE project_id = ?1 AND revision = 2;",
                rusqlite::params![project.project_id],
            )
            .unwrap();
        assert_eq!(deleted, 1);
    }
    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let catalog = PipeCatalog::default();
    let price_book = PriceBook::sample_reference();
    let ruleset = RuleSet::cn_gb_baseline();
    let request = optimization_request(
        &scenario.scenario_id,
        vec!["P".into()],
        vec![1],
        1,
        Some(1_000_000_000.0),
    );
    let error = service
        .optimize_scenario(&request, &catalog, &price_book, &ruleset)
        .unwrap_err();
    assert!(
        matches!(
            error,
            AppError::Storage(storage::StorageError::InvalidData(_))
        ),
        "corrupted constraint history must fail closed: {error}"
    );
    let events = service
        .list_events_after_filtered(0, Some(&project.project_id), 100)
        .unwrap();
    assert!(
        events
            .iter()
            .all(|event| event.event_type != "optimization.completed"),
        "fail-closed optimization must not append a completion event"
    );
    let scenarios: i64 = {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.query_row(
            "SELECT COUNT(*) FROM scenarios WHERE project_id = ?1;",
            [&project.project_id],
            |row| row.get(0),
        )
        .unwrap()
    };
    assert_eq!(scenarios, 1);
    assert!(leftover_optimize_dirs(root.path()).is_empty());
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
        .set_read_timeout(Some(Duration::from_secs(60)))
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
    for (name, value) in extra_headers {
        request.push_str(&format!("{name}: {value}\r\n"));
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
        let (project, scenario) = running
            .service()
            .create_project_from_inp(
                &format!("optimizer-{case}"),
                &fixture("0a2/low.inp"),
                ScenarioType::Normal,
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

    fn stop(&self) {
        self.running.trigger_shutdown();
    }
}

fn issue_operator_token(h: &Harness, policy: &str) -> String {
    let path = project_path(&h.project_id, "/operator-token");
    let response = http_request(h.addr, "POST", &path, Some(&h.admin), Some(policy), &[]);
    assert_eq!(
        response.status, 200,
        "operator-token issue failed with HTTP {}",
        response.status
    );
    let decoded: TokenResponse = decode_json(&response, "operator-token response");
    decoded.token
}

fn optimize_body(h: &Harness, max_candidates: usize, steps: Vec<u8>) -> String {
    json!({
        "base_scenario_id": h.root_scenario_id,
        "candidate_link_ids": [],
        "diameter_steps": steps,
        "budget": {"max_candidates": max_candidates}
    })
    .to_string()
}

fn post_optimize(h: &Harness, token: &str, body: &str) -> HttpResponse {
    let path = scenario_path(&h.project_id, &h.root_scenario_id, "/optimize");
    http_request(h.addr, "POST", &path, Some(token), Some(body), &[])
}

fn post_optimize_admin(h: &Harness, token: &str, body: &str) -> HttpResponse {
    let path = scenario_path(&h.project_id, &h.root_scenario_id, "/optimize-admin");
    http_request(h.addr, "POST", &path, Some(token), Some(body), &[])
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

fn mcp_post(h: &Harness, token: &str, body: String) -> HttpResponse {
    let path = project_path(&h.project_id, "/mcp");
    http_request(
        h.addr,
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
    panic!("{what}: SSE stream did not contain the expected JSON-RPC response");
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
    } else {
        decode_json(response, what)
    };
    assert_eq!(value["jsonrpc"], "2.0", "{what}: not JSON-RPC 2.0");
    assert_eq!(value["id"], json!(expected_id), "{what}: id mismatch");
    value
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gateway_and_mcp_optimization_enforce_budget_permissions_and_determinism() {
    let h = Harness::start("gateway").await;
    let reader = h
        .running
        .issue_project_read_token(&h.project_id)
        .await
        .unwrap();
    let operator_one = issue_operator_token(
        &h,
        r#"{"max_runs":1,"max_output_bytes":67108864,"max_cost_delta":100000000.0}"#,
    );
    let body_one = optimize_body(&h, 1, vec![1]);
    let body_two = optimize_body(&h, 2, vec![1, 2]);

    assert_eq!(post_optimize(&h, &reader, &body_one).status, 401);
    assert_eq!(post_optimize(&h, &h.admin, &body_one).status, 401);
    assert_eq!(
        post_optimize_admin(&h, &operator_one, &body_one).status,
        401
    );
    assert_eq!(post_optimize_admin(&h, &reader, &body_one).status, 401);
    assert_eq!(
        post_optimize(&h, &operator_one, &body_two).status,
        429,
        "max_candidates above remaining quota must be rejected"
    );

    let admin_response = post_optimize_admin(&h, &h.admin, &body_one);
    assert_eq!(admin_response.status, 200);
    let admin_json: Value = decode_json(&admin_response, "admin optimization");
    assert_eq!(admin_json["runs_executed"], 1);
    assert_eq!(admin_json["evaluated"].as_array().unwrap().len(), 1);
    assert_eq!(tree_children(&h, &h.root_scenario_id), 0);

    let operator_response = post_optimize(&h, &operator_one, &body_one);
    assert_eq!(operator_response.status, 200);
    let operator_json: Value = decode_json(&operator_response, "operator optimization");
    assert_eq!(operator_json["runs_executed"], 1);
    assert_eq!(post_optimize(&h, &operator_one, &body_one).status, 429);
    assert_eq!(tree_children(&h, &h.root_scenario_id), 0);

    // Policy max_cost_delta rejects the pricier candidate, and only the actual
    // executed count is deducted (reserved remainder is refunded).
    let operator_cost = issue_operator_token(
        &h,
        r#"{"max_runs":2,"max_output_bytes":67108864,"max_cost_delta":180000.0}"#,
    );
    let cost_response = post_optimize(&h, &operator_cost, &body_two);
    assert_eq!(cost_response.status, 200);
    let cost_json: Value = decode_json(&cost_response, "cost-capped optimization");
    assert_eq!(cost_json["runs_executed"], 1);
    assert_eq!(cost_json["evaluated"].as_array().unwrap().len(), 1);
    let rejected = cost_json["rejected"].as_array().unwrap();
    assert_eq!(rejected.len(), 1);
    assert_eq!(rejected[0]["reason"], "cost_budget_exceeded");
    assert_eq!(
        post_optimize(&h, &operator_cost, &body_two).status,
        429,
        "remaining quota after refund is one, so max_candidates two must fail"
    );
    assert_eq!(post_optimize(&h, &operator_cost, &body_one).status, 200);
    assert_eq!(post_optimize(&h, &operator_cost, &body_one).status, 429);

    // Identical requests reproduce identical results and fingerprints.
    let operator_repeat = issue_operator_token(
        &h,
        r#"{"max_runs":4,"max_output_bytes":67108864,"max_cost_delta":100000000.0}"#,
    );
    let first_response = post_optimize(&h, &operator_repeat, &body_two);
    assert_eq!(first_response.status, 200);
    let first_json: Value = decode_json(&first_response, "first repeated optimization");
    let second_response = post_optimize(&h, &operator_repeat, &body_two);
    assert_eq!(second_response.status, 200);
    let second_json: Value = decode_json(&second_response, "second repeated optimization");
    assert_eq!(first_json, second_json);
    assert_eq!(
        first_json["deterministic_fingerprint"],
        second_json["deterministic_fingerprint"]
    );
    let typed: OptimizationResult = decode_json(&first_response, "typed optimization result");
    assert_eq!(typed.runs_executed, 2);

    // MCP visibility: operators see optimize_scenario; read tokens still only
    // see and can call query_bottlenecks.
    let operator_tools = mcp_post(
        &h,
        &operator_repeat,
        json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}).to_string(),
    );
    let listed = mcp_json(&operator_tools, 1, "operator tools/list");
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), 13);
    assert!(names.contains(&"optimize_scenario"));
    assert_eq!(
        names
            .iter()
            .filter(|name| **name == "diagnose_and_suggest")
            .count(),
        1,
        "operator tools/list must expose exactly one diagnose_and_suggest"
    );

    let reader_tools = mcp_post(
        &h,
        &reader,
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}).to_string(),
    );
    let listed_reader = mcp_json(&reader_tools, 2, "reader tools/list");
    let reader_tools = listed_reader["result"]["tools"].as_array().unwrap();
    assert_eq!(reader_tools.len(), 1);
    assert_eq!(reader_tools[0]["name"], "query_bottlenecks");

    let denied = mcp_post(
        &h,
        &reader,
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
            "name":"optimize_scenario",
            "arguments":{"scenario_id":h.root_scenario_id}
        }})
        .to_string(),
    );
    let denied_json = mcp_json(&denied, 3, "reader optimize denied");
    assert_eq!(denied_json["result"]["isError"], true);

    let operator_mcp = issue_operator_token(
        &h,
        r#"{"max_runs":1,"max_output_bytes":67108864,"max_cost_delta":100000000.0}"#,
    );
    let called = mcp_post(
        &h,
        &operator_mcp,
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{
            "name":"optimize_scenario",
            "arguments":{
                "scenario_id":h.root_scenario_id,
                "diameter_steps":[1],
                "budget":{"max_candidates":1}
            }
        }})
        .to_string(),
    );
    let called_json = mcp_json(&called, 4, "operator optimize MCP");
    assert_ne!(called_json["result"]["isError"], true);
    assert_eq!(
        called_json["result"]["structuredContent"]["runs_executed"],
        1
    );
    assert_eq!(
        called_json["result"]["structuredContent"]["pareto_front"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(tree_children(&h, &h.root_scenario_id), 0);
    h.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_0c13_operator_honors_tighter_request_limits() {
    let h = Harness::start("review-limits").await;
    let op = issue_operator_token(
        &h,
        r#"{"max_runs":1,"max_output_bytes":67108864,"max_cost_delta":100000000.0}"#,
    );
    let plain = optimize_body(&h, 1, vec![1]);
    for (field, reason) in [
        ("max_cost_delta_cny", "cost_budget_exceeded"),
        ("max_output_bytes", "quota_exceeded"),
    ] {
        let mut request: Value = serde_json::from_str(&plain).unwrap();
        request["budget"][field] = json!(1);
        let response = post_optimize(&h, &op, &request.to_string());
        assert_eq!(response.status, 200);
        let body: Value = decode_json(&response, field);
        assert_eq!(body["runs_executed"], 0, "{field}");
        assert_eq!(body["rejected"][0]["reason"], reason);
    }
    assert_eq!(post_optimize(&h, &op, &plain).status, 200);
    assert_eq!(post_optimize(&h, &op, &plain).status, 429);
    h.stop();
}

#[test]
fn review_0c13_optimizer_excludes_future_rules() {
    let root = Root::new("review-optimizer");
    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let (_, scenario) = service
        .create_project_from_inp("review", &fixture("0a2/low.inp"), ScenarioType::Normal, "")
        .unwrap();
    let mut rules = RuleSet::cn_gb_baseline();
    for r in &mut rules.rules {
        r.effective_from = "2999-01-01".into();
    }
    let request = optimization_request(&scenario.scenario_id, Vec::new(), vec![1], 1, None);
    let result = service
        .optimize_scenario(
            &request,
            &PipeCatalog::default(),
            &PriceBook::sample_reference(),
            &rules,
        )
        .unwrap();
    assert_eq!(result.evaluated.len(), 1);
    assert!(result.evaluated[0].rule_outcomes_summary.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn review_0c13_optimizer_charges_completed_work_on_audit_failure() {
    let h = Harness::start("review-audit").await;
    let op = issue_operator_token(
        &h,
        r#"{"max_runs":1,"max_output_bytes":67108864,"max_cost_delta":100000000.0}"#,
    );
    let body = optimize_body(&h, 1, vec![1]);
    let db = rusqlite::Connection::open(h._root.path().join("workbench.sqlite3")).unwrap();
    db.execute_batch("CREATE TRIGGER fail_opt BEFORE INSERT ON events WHEN NEW.event_type = 'optimization.completed' BEGIN SELECT RAISE(ABORT, 'audit error'); END;").unwrap();
    assert_eq!(post_optimize(&h, &op, &body).status, 500);
    db.execute_batch("DROP TRIGGER fail_opt;").unwrap();
    assert_eq!(post_optimize(&h, &op, &body).status, 429);
    h.stop();
}
