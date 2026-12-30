//! Phase 0D3/0D4 read-only diagnosis integration tests:
//! real MCP `diagnose_and_suggest` entry, gateway authorization, approved
//! project/run/object/coverage reads, cross-project and wrong-run rejection,
//! no-coverage reporting, dual EPANET/SWMM engines and no writes/approval bypass.
#![cfg(windows)]

use hydro_domain::catalog::PipeCatalog;
use hydro_domain::cost::PriceBook;
use hydro_domain::rules::{RuleSet, ScenarioType};
use hydro_host::application::{RunOptions, WorkspaceService};
use hydro_host::server::{ServerConfig, start_server};
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const OPERATOR_POLICY: &str =
    r#"{"max_runs":20,"max_output_bytes":67108864,"max_cost_delta":100000000.0}"#;
const MCP_ACCEPT: &str = "application/json, text/event-stream";
const MCP_PROTOCOL_VERSION: &str = "2025-06-18";

fn repo_root() -> PathBuf {
    fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap()
}

fn fixture(relative: &str) -> PathBuf {
    repo_root().join("fixtures").join(relative)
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
    let mut target_roots = vec![repo_root().join("target")];
    if let Ok(target) = std::env::var("CARGO_TARGET_DIR") {
        let target = PathBuf::from(target);
        let target = if target.is_absolute() {
            target
        } else {
            repo_root().join(target)
        };
        target_roots.insert(0, target);
    }
    for root in target_roots {
        for profile in profiles {
            let candidate = root.join(profile).join(&exe_name);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    panic!(
        "hydro-worker binary not found under {}",
        repo_root().join("target/debug").join(exe_name).display()
    );
}

struct TempWorkspace(PathBuf);

impl TempWorkspace {
    fn new(case: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let tmp_root = repo_root().join("target").join("tmp");
        fs::create_dir_all(&tmp_root).expect("create repository target/tmp");
        let dir = tmp_root.join(format!(
            "hydro-0d3-diagnosis-{case}-{}-{}",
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

struct HttpResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl HttpResponse {
    fn text_lossy(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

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
        request.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    for (name, value) in extra_headers {
        request.push_str(&format!("{name}: {value}\r\n"));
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

#[derive(Deserialize)]
struct TokenResponse {
    token: String,
}

fn project_path(project_id: &str, suffix: &str) -> String {
    format!("/api/v1/projects/{project_id}{suffix}")
}

fn issue_operator_token(addr: SocketAddr, admin: &str, project_id: &str) -> String {
    let path = project_path(project_id, "/operator-token");
    let response = http_request(addr, "POST", &path, Some(admin), Some(OPERATOR_POLICY), &[]);
    assert_eq!(
        response.status,
        200,
        "operator-token issue failed with HTTP {} ({})",
        response.status,
        response.text_lossy()
    );
    decode_json::<TokenResponse>(&response, "operator-token response").token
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

fn mcp_post(addr: SocketAddr, project_id: &str, token: &str, body: String) -> HttpResponse {
    let path = project_path(project_id, "/mcp");
    http_request(
        addr,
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

fn mcp_json(response: &HttpResponse, expected_id: u64, what: &str) -> Value {
    assert_eq!(
        response.status,
        200,
        "{what}: expected HTTP 200, got HTTP {} ({})",
        response.status,
        response.text_lossy()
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
    assert_eq!(
        value.get("jsonrpc").and_then(Value::as_str),
        Some("2.0"),
        "{what}: response is not JSON-RPC 2.0"
    );
    assert!(
        value.get("error").is_none(),
        "{what}: JSON-RPC error returned: {value}"
    );
    value
}

fn mcp_list_tools(addr: SocketAddr, project_id: &str, token: &str) -> Vec<String> {
    let response = mcp_post(
        addr,
        project_id,
        token,
        json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}).to_string(),
    );
    let value = mcp_json(&response, 1, "tools/list");
    value["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|tool| tool["name"].as_str().expect("tool name").to_owned())
        .collect()
}

fn mcp_call_raw(
    addr: SocketAddr,
    project_id: &str,
    token: &str,
    name: &str,
    arguments: Value,
) -> Value {
    let response = mcp_post(
        addr,
        project_id,
        token,
        json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments}
        })
        .to_string(),
    );
    mcp_json(&response, 11, name)
}

fn mcp_tool(
    addr: SocketAddr,
    project_id: &str,
    token: &str,
    name: &str,
    arguments: Value,
) -> Value {
    let value = mcp_call_raw(addr, project_id, token, name, arguments);
    assert_ne!(
        value["result"]["isError"], true,
        "{name} failed: {}",
        value["result"]["structuredContent"]
    );
    value["result"]["structuredContent"].clone()
}

fn solve(service: &WorkspaceService, scenario_id: &str) -> String {
    let result = service
        .run_scenario(
            scenario_id,
            &RunOptions::default(),
            &RuleSet::cn_gb_baseline(),
            &PriceBook::sample_reference(),
            &PipeCatalog::default(),
        )
        .unwrap_or_else(|error| panic!("run_scenario failed: {error}"));
    result.run.run_id
}

fn assert_report_shape(
    report: &Value,
    engine: &str,
    project_id: &str,
    scenario_id: &str,
    run_id: &str,
) {
    assert_eq!(report["tool"], "diagnose_and_suggest");
    assert_eq!(report["read_only"], true);
    assert_eq!(report["non_normative_cases"], true);
    assert_eq!(report["untrusted_data"], true);
    assert_eq!(report["project_id"], project_id);
    assert_eq!(report["scenario_id"], scenario_id);
    assert_eq!(report["run_id"], run_id);
    assert_eq!(report["engine"], engine);
    for field in [
        "facts",
        "missing_evidence",
        "possible_causes",
        "checks",
        "counter_evidence",
        "manual_review",
        "case_sources",
        "symptoms",
    ] {
        assert!(
            report[field].is_array(),
            "diagnosis response must contain array field {field}: {report}"
        );
    }
    assert!(report["simulation_result_coverage"].is_object());
    assert!(
        report["simulation_result_coverage_note"]
            .as_str()
            .is_some_and(|note| note.contains("无现场观测输入")
                && note.contains("不提升数据充分性")
                && note.contains("result_meta"))
    );
    assert!(report["evaluation_summary"].is_object());
    assert!(
        report["disclaimer"]
            .as_str()
            .is_some_and(|text| text.contains("只读") && text.contains("不绕过审批"))
    );
    for check in report["checks"].as_array().unwrap() {
        assert_eq!(check["read_only"], true);
        assert_eq!(check["executed"], false);
        assert_eq!(check["requires_human_approval_for_change"], true);
    }
    for manual in report["manual_review"].as_array().unwrap() {
        assert_eq!(manual["approval_bypassed"], false);
    }
    for source in report["case_sources"].as_array().unwrap() {
        assert_eq!(source["non_normative"], true);
        assert_eq!(source["source"], "local_synthetic_sample");
        assert!(
            source["note"]
                .as_str()
                .is_some_and(|note| note.contains("自编非规范"))
        );
    }
    for cause in report["possible_causes"].as_array().unwrap() {
        assert_eq!(cause["status"], "possible_hypothesis");
        assert_eq!(cause["non_normative"], true);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn diagnose_and_suggest_is_read_only_scoped_and_dual_engine() {
    let ws = TempWorkspace::new("mcp");
    let server = start_server(ServerConfig {
        workspace_root: ws.path().to_path_buf(),
        worker_path: locate_worker_binary(),
        ..ServerConfig::default()
    })
    .await
    .unwrap();
    let addr = server.local_addr();
    let admin = server.token().to_owned();
    let service = server.service();

    let (project_a, scenario_a) = service
        .create_project_from_inp(
            "diagnosis-epanet",
            &fixture("0a2/Net1.inp"),
            ScenarioType::Normal,
            "",
        )
        .unwrap();
    let (project_b, scenario_b) = service
        .create_project_from_inp(
            "diagnosis-swmm",
            &fixture("0c2/mixed-diameters.inp"),
            ScenarioType::DrainageCheck,
            "",
        )
        .unwrap();
    let run_a = solve(&service, &scenario_a.scenario_id);
    let run_b = solve(&service, &scenario_b.scenario_id);
    let project_a_id = project_a.project_id.clone();
    let project_b_id = project_b.project_id.clone();
    let scenario_a_id = scenario_a.scenario_id.clone();
    let scenario_b_id = scenario_b.scenario_id.clone();

    let operator_a = issue_operator_token(addr, &admin, &project_a_id);
    let operator_b = issue_operator_token(addr, &admin, &project_b_id);
    let reader_a = server
        .issue_project_read_token(&project_a_id)
        .await
        .unwrap();

    // Existing read-only whitelist remains exactly query_bottlenecks; operator sees the new tool.
    let operator_tools = mcp_list_tools(addr, &project_a_id, &operator_a);
    assert!(
        operator_tools
            .iter()
            .any(|name| name == "diagnose_and_suggest"),
        "operator tool list must expose diagnose_and_suggest: {operator_tools:?}"
    );
    for forbidden in ["approve", "approve_patch", "confirm", "confirm_constraint"] {
        assert!(
            !operator_tools.iter().any(|name| name == forbidden),
            "{forbidden} must not be exposed"
        );
    }
    let reader_tools = mcp_list_tools(addr, &project_a_id, &reader_a);
    assert_eq!(reader_tools, vec!["query_bottlenecks".to_owned()]);
    let reader_call = mcp_call_raw(
        addr,
        &project_a_id,
        &reader_a,
        "diagnose_and_suggest",
        json!({"scenario_id": scenario_a_id, "run_id": run_a}),
    );
    assert_eq!(
        reader_call["result"]["isError"], true,
        "read-only token must not call diagnose_and_suggest"
    );

    // No writes/events from read-only diagnosis.
    let events_before = service.latest_event_id().unwrap();
    let runs_a_before = service.list_runs_by_scenario(&scenario_a_id).unwrap().len();
    let report_a = mcp_tool(
        addr,
        &project_a_id,
        &operator_a,
        "diagnose_and_suggest",
        json!({"scenario_id": scenario_a_id, "run_id": run_a}),
    );
    assert_report_shape(&report_a, "epanet", &project_a_id, &scenario_a_id, &run_a);
    let bottlenecks_a = service
        .query_bottlenecks(&project_a_id, &run_a, None)
        .unwrap()
        .unwrap();
    assert_eq!(
        report_a["evaluation_summary"]["data"],
        serde_json::to_value(bottlenecks_a.summary.data).unwrap(),
        "simulation result coverage must never raise frozen data sufficiency"
    );
    assert_eq!(service.latest_event_id().unwrap(), events_before);
    assert_eq!(
        service.list_runs_by_scenario(&scenario_a_id).unwrap().len(),
        runs_a_before
    );
    assert!(
        report_a["facts"]
            .as_array()
            .unwrap()
            .iter()
            .all(|fact| fact["source"] == "frozen_run_evaluation"),
        "facts must come from the frozen run evaluation: {report_a}"
    );
    assert!(
        report_a["case_sources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|source| source["case_id"]
                .as_str()
                .is_some_and(|id| id.starts_with("sample-epanet-"))),
        "EPANET run must match an EPANET sample case: {report_a}"
    );
    assert!(
        report_a["case_sources"]
            .as_array()
            .unwrap()
            .iter()
            .all(|source| source["case_id"]
                .as_str()
                .is_some_and(|id| id.starts_with("sample-epanet-"))),
        "EPANET run must not match SWMM sample cases: {report_a}"
    );

    let report_b = mcp_tool(
        addr,
        &project_b_id,
        &operator_b,
        "diagnose_and_suggest",
        json!({"scenario_id": scenario_b_id, "run_id": run_b}),
    );
    assert_report_shape(&report_b, "swmm", &project_b_id, &scenario_b_id, &run_b);
    assert!(
        report_b["case_sources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|source| source["case_id"] == "sample-swmm-sewer-fill"),
        "SWMM fill violation must match the SWMM fill sample case: {report_b}"
    );
    assert!(
        report_b["case_sources"]
            .as_array()
            .unwrap()
            .iter()
            .all(|source| source["case_id"]
                .as_str()
                .is_some_and(|id| id.starts_with("sample-swmm-"))),
        "SWMM run must not match EPANET sample cases: {report_b}"
    );

    // Object-filtered diagnosis uses the verified topology and summary coverage.
    let object_report = mcp_tool(
        addr,
        &project_b_id,
        &operator_b,
        "diagnose_and_suggest",
        json!({"scenario_id": scenario_b_id, "run_id": run_b, "object_id": "SMALL"}),
    );
    assert_eq!(object_report["object"]["id"], "SMALL");
    assert_eq!(object_report["object"]["element_type"], "link");
    assert_eq!(object_report["object"]["kind"], "conduit");
    assert_eq!(object_report["object"]["diameter_mm"], 300.0);
    assert_eq!(object_report["object"]["from"], "J3");
    assert_eq!(object_report["object"]["to"], "O3");
    // Object results must come from the same run's verified summary for this object only.
    let (meta_b, _) = service.get_run_result_meta(&scenario_b_id, &run_b).unwrap();
    let view_b = service.get_scenario_network_view(&scenario_b_id).unwrap();
    let small_index = view_b
        .links
        .iter()
        .position(|link| link.id == "SMALL")
        .unwrap();
    assert_eq!(
        object_report["object"]["summary_primary"],
        json!(meta_b.summary.link_primary[small_index])
    );
    for fact in object_report["facts"].as_array().unwrap() {
        if let Some(element_id) = fact["element_id"].as_str() {
            assert_eq!(
                element_id, "SMALL",
                "object-filtered facts must not attribute other objects: {fact}"
            );
        }
    }

    // Real same-ID ambiguity: Net1 has both junction "10" and pipe "10". The gateway
    // must reject the ambiguous selector instead of silently choosing the node.
    for field in ["object_id", "element_id"] {
        let mut args = json!({"scenario_id": scenario_a_id, "run_id": run_a});
        args[field] = json!("10");
        let ambiguous = mcp_call_raw(
            addr,
            &project_a_id,
            &operator_a,
            "diagnose_and_suggest",
            args,
        );
        assert_eq!(ambiguous["result"]["isError"], true, "{ambiguous}");
        assert_eq!(
            ambiguous["result"]["structuredContent"]["status"], 409,
            "ambiguous node/link ID must be rejected explicitly: {ambiguous}"
        );
        assert!(
            ambiguous["result"]["structuredContent"]
                .get("object")
                .is_none(),
            "ambiguous selector must not return an object: {ambiguous}"
        );
    }

    // Cross-project scenario/run/object under project A path is rejected, never leaked.
    let cross = mcp_call_raw(
        addr,
        &project_a_id,
        &operator_a,
        "diagnose_and_suggest",
        json!({"scenario_id": scenario_b_id, "run_id": run_b}),
    );
    assert_eq!(cross["result"]["isError"], true, "{cross}");
    assert_eq!(
        cross["result"]["structuredContent"]["status"], 404,
        "{cross}"
    );
    let cross_object = mcp_call_raw(
        addr,
        &project_a_id,
        &operator_a,
        "diagnose_and_suggest",
        json!({"scenario_id": scenario_a_id, "run_id": run_a, "object_id": "SMALL"}),
    );
    assert_eq!(cross_object["result"]["isError"], true, "{cross_object}");
    assert_eq!(
        cross_object["result"]["structuredContent"]["status"], 404,
        "{cross_object}"
    );
    let cross_text = cross.to_string();
    assert!(
        !cross_text.contains(&ws.path().to_string_lossy().to_string())
            && !cross_text.contains(&repo_root().to_string_lossy().to_string()),
        "cross-project rejection must not leak filesystem paths: {cross_text}"
    );

    // Token A presented to project B path is rejected by the existing gateway auth.
    let cross_token = mcp_post(
        addr,
        &project_b_id,
        &operator_a,
        json!({
            "jsonrpc":"2.0","id":11,"method":"tools/call",
            "params":{"name":"diagnose_and_suggest","arguments":{"scenario_id":scenario_b_id,"run_id":run_b}}
        })
        .to_string(),
    );
    assert_eq!(cross_token.status, 401);

    // Wrong run: run from another scenario/project or nonexistent run under A is rejected.
    for run_id in [run_b.as_str(), "missing-run-id"] {
        let wrong_run = mcp_call_raw(
            addr,
            &project_a_id,
            &operator_a,
            "diagnose_and_suggest",
            json!({"scenario_id": scenario_a_id, "run_id": run_id}),
        );
        assert_eq!(wrong_run["result"]["isError"], true, "{wrong_run}");
        assert_eq!(
            wrong_run["result"]["structuredContent"]["status"], 404,
            "{wrong_run}"
        );
    }

    // Missing/unknown object is rejected rather than invented.
    let unknown_object = mcp_call_raw(
        addr,
        &project_b_id,
        &operator_b,
        "diagnose_and_suggest",
        json!({"scenario_id": scenario_b_id, "run_id": run_b, "object_id": "NOT-A-REAL-OBJECT"}),
    );
    assert_eq!(unknown_object["result"]["isError"], true);
    assert_eq!(unknown_object["result"]["structuredContent"]["status"], 404);

    // Extra fields that could try to trigger a write/approval are rejected.
    for extra in [
        json!({"scenario_id": scenario_b_id, "run_id": run_b, "auto_apply": true}),
        json!({"scenario_id": scenario_b_id, "run_id": run_b, "approved": true}),
        json!({"scenario_id": scenario_b_id, "run_id": run_b, "element_id": "SMALL", "object_id": "LARGE"}),
    ] {
        let rejected = mcp_call_raw(
            addr,
            &project_b_id,
            &operator_b,
            "diagnose_and_suggest",
            extra,
        );
        assert_eq!(rejected["result"]["isError"], true, "{rejected}");
        assert_eq!(
            rejected["result"]["structuredContent"]["status"], 422,
            "{rejected}"
        );
    }

    // Real no-coverage path: EPANET summary only covers junctions, so the Net1 tank/
    // reservoir node has no simulation result coverage. It must be reported as missing
    // evidence and must not produce an affirmative diagnosis.
    let (meta_a, _) = service.get_run_result_meta(&scenario_a_id, &run_a).unwrap();
    let view_a = service.get_scenario_network_view(&scenario_a_id).unwrap();
    let uncovered_a = view_a
        .nodes
        .iter()
        .enumerate()
        .find(|(index, node)| {
            meta_a
                .summary
                .node_primary
                .get(*index)
                .copied()
                .flatten()
                .is_none()
                && meta_a
                    .summary
                    .node_secondary
                    .get(*index)
                    .copied()
                    .flatten()
                    .is_none()
                && !view_a
                    .links
                    .iter()
                    .any(|link| link.id.eq_ignore_ascii_case(&node.id))
        })
        .map(|(_, node)| node.id.clone())
        .expect("Net1 must contain a node without simulation summary coverage");
    let uncovered_report = mcp_tool(
        addr,
        &project_a_id,
        &operator_a,
        "diagnose_and_suggest",
        json!({"scenario_id": scenario_a_id, "run_id": run_a, "object_id": uncovered_a}),
    );
    assert_eq!(uncovered_report["object"]["id"], uncovered_a.as_str());
    assert_eq!(
        uncovered_report["simulation_result_coverage"]["object_covered"],
        false
    );
    assert!(
        uncovered_report["missing_evidence"]
            .as_array()
            .unwrap()
            .iter()
            .any(|gap| gap["code"] == "no_simulation_result_coverage_for_object"),
        "uncovered object must be reported as missing simulation coverage: {uncovered_report}"
    );
    assert!(
        uncovered_report["possible_causes"]
            .as_array()
            .unwrap()
            .is_empty()
            && uncovered_report["case_sources"]
                .as_array()
                .unwrap()
                .is_empty(),
        "missing coverage must not produce an affirmative diagnosis: {uncovered_report}"
    );
    assert_eq!(
        uncovered_report["evaluation_summary"]["data"],
        serde_json::to_value(bottlenecks_a.summary.data).unwrap(),
        "missing coverage must never raise data sufficiency"
    );
    assert!(
        uncovered_report["manual_review"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["item_id"] == "global:insufficient_evidence_no_affirmative_diagnosis")
    );

    // No-coverage path on the SWMM fixture: find an element whose verified summary has no coverage value.
    let (meta, _) = service.get_run_result_meta(&scenario_b_id, &run_b).unwrap();
    let view = service.get_scenario_network_view(&scenario_b_id).unwrap();
    let uncovered_node = meta
        .summary
        .node_primary
        .iter()
        .enumerate()
        .find(|(_, value)| value.is_none())
        .map(|(index, _)| view.nodes[index].id.clone());
    let uncovered_link = meta
        .summary
        .link_primary
        .iter()
        .enumerate()
        .find(|(_, value)| value.is_none())
        .map(|(index, _)| view.links[index].id.clone());
    if let Some(id) = uncovered_node.or(uncovered_link) {
        let no_coverage = mcp_tool(
            addr,
            &project_b_id,
            &operator_b,
            "diagnose_and_suggest",
            json!({"scenario_id": scenario_b_id, "run_id": run_b, "object_id": id}),
        );
        assert!(
            no_coverage["missing_evidence"]
                .as_array()
                .unwrap()
                .iter()
                .any(|gap| gap["code"] == "no_simulation_result_coverage_for_object"),
            "uncovered object must be reported as missing evidence: {no_coverage}"
        );
        assert_eq!(no_coverage["object"]["summary_primary"], Value::Null);
        assert_eq!(no_coverage["object"]["summary_secondary"], Value::Null);
        assert!(
            no_coverage["possible_causes"]
                .as_array()
                .unwrap()
                .is_empty(),
            "uncovered object must not produce affirmative causes: {no_coverage}"
        );
    } else {
        // The fixture currently covers every element; keep an explicit rule-level
        // no-observation assertion so the no-coverage contract is still exercised.
        let missing_rule = mcp_tool(
            addr,
            &project_b_id,
            &operator_b,
            "diagnose_and_suggest",
            json!({"scenario_id": scenario_b_id, "run_id": run_b, "rule_id": "drainage.road_ponding_depth"}),
        );
        assert!(
            missing_rule["missing_evidence"]
                .as_array()
                .unwrap()
                .iter()
                .any(|gap| gap["code"]
                    .as_str()
                    .is_some_and(|code| code.starts_with("no_") || code.starts_with("missing_"))),
            "missing coverage/observation must be explicit evidence gaps: {missing_rule}"
        );
    }

    server.wait().await;
}
