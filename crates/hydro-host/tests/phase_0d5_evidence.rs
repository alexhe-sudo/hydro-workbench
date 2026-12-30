//! Phase 0D5 project evidence service integration tests: strict input and
//! review validation, server-rebuilt audit chains, reopen reproducibility,
//! project isolation, run snapshot history (including cache reuse and old
//! runs), tamper detection, concurrency and source capacity boundaries.
#![cfg(windows)]

use hydro_domain::project_evidence::{
    AuditAction, CostRow, CostTablePayload, DrawingReviewCommentPayload, EvidenceItem,
    EvidencePayload, FeasibilityStudyPayload, PageTableRef, PumpCurvePayload, PumpCurvePoint,
    ReviewFlagCode, ReviewStatus, StormFormulaParams, StormFormulaPayload, StormFormulaScope, Unit,
    ValueRecord, blake3_hex,
};
use hydro_domain::rules::ScenarioType;
use hydro_host::application::WorkspaceService;
use hydro_host::application::evidence::{
    EvidenceImport, EvidenceReview, EvidenceView, MAX_EVIDENCE_SOURCE_BYTES,
};
use hydro_host::storage::{EventRecord, RUN_STATUS_RUNNING, RunRecord, WorkspaceStore};
use rusqlite::{Connection, params};
use serde::Serialize;
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

fn repo_root() -> PathBuf {
    fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap()
}

struct TempWorkspace(PathBuf);

impl TempWorkspace {
    fn new(case: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let tmp_root = repo_root().join("target").join("tmp").join("d5-A");
        fs::create_dir_all(&tmp_root).expect("create target/tmp/d5-A");
        let dir = tmp_root.join(format!(
            "hydro-0d5-evidence-{case}-{}-{}",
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

fn fixture(rel: &str) -> PathBuf {
    repo_root().join("fixtures").join(rel)
}

fn open_service(ws: &TempWorkspace) -> WorkspaceService {
    WorkspaceService::open(ws.path(), PathBuf::from("hydro-worker.exe")).unwrap()
}

fn create_project(service: &WorkspaceService, name: &str) -> (String, String) {
    let (project, scenario) = service
        .create_project_from_inp(
            name,
            &fixture("0a2/Net1.inp"),
            ScenarioType::Normal,
            "phase 0d5 evidence",
        )
        .unwrap();
    (project.project_id, scenario.scenario_id)
}

fn cost_payload(table_name: &str, price: f64) -> EvidencePayload {
    EvidencePayload::CostTable(CostTablePayload {
        table_name: table_name.to_owned(),
        rows: vec![
            CostRow::new(
                "C-01",
                "DN300 管道安装",
                120.0,
                "m",
                format!("{price:.2}"),
                price,
                Unit::Cny,
            )
            .unwrap(),
        ],
    })
}

fn import_request(project_id: &str, evidence_id: &str, revision: u64) -> EvidenceImport {
    EvidenceImport {
        project_id: project_id.to_owned(),
        expected_revision: revision,
        evidence_id: evidence_id.to_owned(),
        file_name: "造价表.pdf".to_owned(),
        source_hex: hex_lower(b"fictional-cost-table-original-bytes"),
        locator: PageTableRef::new(Some(1), Some("工程量清单"), Some(4), Some("C-01")),
        base_date: "2026-01-15".to_owned(),
        raw_value: "含税综合单价（自编样例）".to_owned(),
        confidence: 0.95,
        payload: cost_payload("示例工程量清单（自编）", 180.0),
    }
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

fn review_request(
    project_id: &str,
    revision: u64,
    evidence_id: &str,
    fingerprint: &str,
    decision: &str,
    note: &str,
) -> EvidenceReview {
    EvidenceReview {
        project_id: project_id.to_owned(),
        expected_revision: revision,
        evidence_id: evidence_id.to_owned(),
        fingerprint: fingerprint.to_owned(),
        reviewer: "复核人甲".to_owned(),
        reviewed_on: "2026-06-15".to_owned(),
        note: note.to_owned(),
        decision: decision.to_owned(),
    }
}

fn fingerprint_of(view: &EvidenceView, evidence_id: &str) -> String {
    view.entries
        .iter()
        .find(|entry| entry.item.evidence_id == evidence_id)
        .expect("evidence entry present")
        .fingerprint
        .clone()
}

fn run_record(
    run_id: &str,
    scenario_id: &str,
    started_at: i64,
    cache_source: Option<&str>,
) -> RunRecord {
    RunRecord {
        run_id: run_id.to_owned(),
        scenario_id: scenario_id.to_owned(),
        simulation_key: None,
        status: RUN_STATUS_RUNNING.to_owned(),
        engine_tag: None,
        output_plan_json: None,
        manifest_json: None,
        facts_path: None,
        artifact_dir: None,
        evaluation_json: None,
        cost_estimate_json: None,
        started_at,
        finished_at: None,
        error_message: None,
        pre_solve_key: None,
        evaluation_cache_key: None,
        retention_policy: None,
        raw_output_pruned_at: None,
        cache_hit_source_run_id: cache_source.map(str::to_owned),
    }
}

fn insert_run(ws: &TempWorkspace, project_id: &str, scenario_id: &str, run: RunRecord) {
    let mut store = WorkspaceStore::open(ws.path()).unwrap();
    let event = EventRecord {
        event_id: 0,
        project_id: project_id.to_owned(),
        scenario_id: Some(scenario_id.to_owned()),
        run_id: Some(run.run_id.clone()),
        event_type: "run.started".to_owned(),
        payload_json: json!({ "run_id": run.run_id }).to_string(),
        created_at: run.started_at,
    };
    store.insert_run_with_event(&run, &event).unwrap();
}

fn open_db(ws: &TempWorkspace) -> Connection {
    let conn = Connection::open(ws.path().join("workbench.sqlite3")).unwrap();
    conn.execute_batch("PRAGMA busy_timeout = 5000;").unwrap();
    conn
}

fn collect_files(root: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(root).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, out);
        } else {
            out.push(path);
        }
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn utc_date_from_secs(seconds: i64) -> String {
    let days = seconds.div_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

#[derive(Serialize)]
struct EventHashMaterial<'a> {
    schema: &'static str,
    project_id: &'a str,
    revision: u64,
    action: &'a str,
    evidence_id: &'a str,
    request_json: &'a str,
    fingerprint: &'a str,
    flags_json: &'a str,
    created_at: i64,
    prev_hash: &'a str,
}

fn recompute_evidence_chain(conn: &Connection, project_id: &str) {
    let mut statement = conn
        .prepare(
            "SELECT revision, action, evidence_id, request_json, fingerprint, flags_json, created_at
             FROM project_evidence_revisions WHERE project_id = ?1 ORDER BY revision ASC;",
        )
        .unwrap();
    let rows: Vec<(i64, String, String, String, String, String, i64)> = statement
        .query_map([project_id], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
            ))
        })
        .unwrap()
        .map(|row| row.unwrap())
        .collect();
    let mut prev = "0".repeat(64);
    let mut last_revision = 0i64;
    for (revision, action, evidence_id, request_json, fingerprint, flags_json, created_at) in rows {
        let material = EventHashMaterial {
            schema: "hydro-project-evidence-event-v1",
            project_id,
            revision: revision as u64,
            action: &action,
            evidence_id: &evidence_id,
            request_json: &request_json,
            fingerprint: &fingerprint,
            flags_json: &flags_json,
            created_at,
            prev_hash: &prev,
        };
        let hash = blake3_hex(&serde_json::to_vec(&material).unwrap());
        conn.execute(
            "UPDATE project_evidence_revisions SET prev_hash = ?1, event_hash = ?2
             WHERE project_id = ?3 AND revision = ?4;",
            params![prev, hash, project_id, revision],
        )
        .unwrap();
        prev = hash;
        last_revision = revision;
    }
    conn.execute(
        "UPDATE project_evidence_heads SET revision = ?1, head_hash = ?2 WHERE project_id = ?3;",
        params![last_revision, prev, project_id],
    )
    .unwrap();
}

#[test]
fn import_review_audit_reopen_and_project_isolation() {
    let ws = TempWorkspace::new("flow");
    let service = open_service(&ws);
    let (project_a, scenario_a) = create_project(&service, "0D5 A");
    let (project_b, _scenario_b) = create_project(&service, "0D5 B");

    assert_eq!(
        service.list_project_evidence(&project_a).unwrap(),
        EvidenceView {
            project_id: project_a.clone(),
            revision: 0,
            entries: Vec::new(),
        }
    );

    // Low confidence item triggers LowConfidence flag and requires a note to confirm.
    let mut low = import_request(&project_a, "ev-low", 0);
    low.confidence = 0.5;
    let view = service.import_project_evidence(&low).unwrap();
    assert_eq!(view.revision, 1);
    assert_eq!(view.entries.len(), 1);
    assert_eq!(view.entries[0].status, ReviewStatus::Pending);
    assert!(
        view.entries[0]
            .flags
            .iter()
            .any(|flag| flag.code == ReviewFlagCode::LowConfidence)
    );
    assert_eq!(view.entries[0].item.audit.len(), 1);
    assert_eq!(view.entries[0].item.audit[0].action, AuditAction::Ingested);
    assert_eq!(view.entries[0].item.audit[0].actor, "system:import");
    assert_eq!(
        view.entries[0].item.audit[0].fingerprint,
        view.entries[0].fingerprint
    );

    // Stale expected revision is rejected.
    let stale_import = import_request(&project_a, "ev-other", 0);
    assert!(service.import_project_evidence(&stale_import).is_err());

    // Confirming a flagged item without a note is rejected.
    let fp_low = fingerprint_of(&view, "ev-low");
    let no_note = review_request(&project_a, 1, "ev-low", &fp_low, "confirm", "   ");
    assert!(service.review_project_evidence(&no_note).is_err());
    // Stale fingerprint is rejected.
    let bad_fp = review_request(
        &project_a,
        1,
        "ev-low",
        &"0".repeat(64),
        "confirm",
        "已核对",
    );
    assert!(service.review_project_evidence(&bad_fp).is_err());
    // Invalid decision is rejected.
    let bad_decision = review_request(&project_a, 1, "ev-low", &fp_low, "approve", "已核对");
    assert!(service.review_project_evidence(&bad_decision).is_err());
    // Review before base date is rejected.
    let mut early = review_request(&project_a, 1, "ev-low", &fp_low, "confirm", "已核对");
    early.reviewed_on = "2025-12-31".to_owned();
    assert!(service.review_project_evidence(&early).is_err());

    let confirmed = service
        .review_project_evidence(&review_request(
            &project_a,
            1,
            "ev-low",
            &fp_low,
            "confirm",
            " 已人工核对可研原件 ",
        ))
        .unwrap();
    assert_eq!(confirmed.revision, 2);
    let entry = &confirmed.entries[0];
    assert_eq!(entry.status, ReviewStatus::Confirmed);
    assert_eq!(entry.item.audit.len(), 2);
    assert_eq!(entry.item.audit[1].seq, 2);
    assert_eq!(entry.item.audit[1].action, AuditAction::Confirmed);
    assert_eq!(entry.item.audit[1].actor, "复核人甲");
    assert_eq!(entry.item.audit[1].on, "2026-06-15");
    assert_eq!(entry.item.audit[1].note, "已人工核对可研原件");
    assert_eq!(entry.item.audit[1].fingerprint, fp_low);

    // Duplicate review is rejected.
    assert!(
        service
            .review_project_evidence(&review_request(
                &project_a,
                2,
                "ev-low",
                &fp_low,
                "confirm",
                "再次确认"
            ))
            .is_err()
    );

    // Missing locator triggers MissingEvidence; reject requires a note.
    let mut missing = import_request(&project_a, "ev-missing", 2);
    missing.locator = PageTableRef {
        page: None,
        table: None,
        row: None,
        item: None,
    };
    missing.payload = cost_payload("另一张表", 200.0);
    let view = service.import_project_evidence(&missing).unwrap();
    assert_eq!(view.revision, 3);
    let missing_entry = view
        .entries
        .iter()
        .find(|entry| entry.item.evidence_id == "ev-missing")
        .unwrap();
    assert!(
        missing_entry
            .flags
            .iter()
            .any(|flag| flag.code == ReviewFlagCode::MissingEvidence)
    );
    let fp_missing = missing_entry.fingerprint.clone();
    assert!(
        service
            .review_project_evidence(&review_request(
                &project_a,
                3,
                "ev-missing",
                &fp_missing,
                "reject",
                "   "
            ))
            .is_err()
    );
    let rejected = service
        .review_project_evidence(&review_request(
            &project_a,
            3,
            "ev-missing",
            &fp_missing,
            "reject",
            "缺页表，退回补件",
        ))
        .unwrap();
    assert_eq!(rejected.revision, 4);
    assert_eq!(rejected.entries[1].status, ReviewStatus::Rejected);
    assert_eq!(
        rejected.entries[1].item.audit[1].action,
        AuditAction::Rejected
    );

    // Project isolation: same evidence id in another project is independent.
    let other = service
        .import_project_evidence(&import_request(&project_b, "ev-low", 0))
        .unwrap();
    assert_eq!(other.project_id, project_b);
    assert_eq!(other.revision, 1);
    assert_eq!(other.entries.len(), 1);
    assert_eq!(other.entries[0].status, ReviewStatus::Pending);
    let view_a = service.list_project_evidence(&project_a).unwrap();
    assert_eq!(view_a.revision, 4);
    assert_eq!(view_a.entries.len(), 2);
    assert!(service.list_project_evidence("no-such-project").is_err());
    assert!(
        service
            .import_project_evidence(&import_request("no-such-project", "ev-x", 0))
            .is_err()
    );

    // Reopen reproduces the exact view and audit chain.
    let before = service.list_project_evidence(&project_a).unwrap();
    drop(service);
    let reopened = open_service(&ws);
    let after = reopened.list_project_evidence(&project_a).unwrap();
    assert_eq!(before, after);
    assert_eq!(after.revision, 4);
    assert_eq!(after.entries[0].status, ReviewStatus::Confirmed);
    assert_eq!(after.entries[1].status, ReviewStatus::Rejected);

    // Scenario id unused warning avoidance and basic ownership sanity.
    assert!(!scenario_a.is_empty());
}

#[test]
fn input_and_strict_json_negatives() {
    let ws = TempWorkspace::new("negatives");
    let service = open_service(&ws);
    let (project, _) = create_project(&service, "0D5 negatives");
    let base = import_request(&project, "ev-base", 0);

    // Strict top-level fields: pre-set audit/status/unknown keys are rejected by serde.
    let mut value = serde_json::to_value(&base).unwrap();
    value["audit"] = json!([]);
    assert!(serde_json::from_value::<EvidenceImport>(value.clone()).is_err());
    value.as_object_mut().unwrap().remove("audit");
    value["unexpected"] = json!(true);
    assert!(serde_json::from_value::<EvidenceImport>(value).is_err());

    let review_value = json!({
        "project_id": project,
        "expected_revision": 0,
        "evidence_id": "ev-base",
        "fingerprint": "0".repeat(64),
        "reviewer": "复核人甲",
        "reviewed_on": "2026-06-15",
        "note": "",
        "decision": "confirm",
        "extra": 1
    });
    assert!(serde_json::from_value::<EvidenceReview>(review_value).is_err());

    // source_hex validation.
    for bad_hex in [
        String::new(),
        "6".to_owned(),
        "GG".to_owned(),
        "AB".to_owned(),
        "0a0".to_owned(),
        " 61".to_owned(),
    ] {
        let mut req = base.clone();
        req.source_hex = bad_hex;
        assert!(service.import_project_evidence(&req).is_err());
    }

    // File name validation.
    for bad_name in [
        String::new(),
        "  ".to_owned(),
        " a.pdf".to_owned(),
        "a\n.pdf".to_owned(),
        "a\u{0000}.pdf".to_owned(),
        "../a.pdf".to_owned(),
        "dir/a.pdf".to_owned(),
        "dir\\a.pdf".to_owned(),
        ".".to_owned(),
        "..".to_owned(),
        "x".repeat(501),
    ] {
        let mut req = base.clone();
        req.file_name = bad_name;
        assert!(service.import_project_evidence(&req).is_err());
    }

    // Dates, confidence, raw value, identifiers, locator, payload.
    let mut req = base.clone();
    req.base_date = "2026-02-30".to_owned();
    assert!(service.import_project_evidence(&req).is_err());
    let mut req = base.clone();
    req.base_date = "2026-13-01".to_owned();
    assert!(service.import_project_evidence(&req).is_err());
    let mut req = base.clone();
    req.confidence = f64::NAN;
    assert!(service.import_project_evidence(&req).is_err());
    let mut req = base.clone();
    req.confidence = 1.2;
    assert!(service.import_project_evidence(&req).is_err());
    let mut req = base.clone();
    req.raw_value = "bad\u{0001}value".to_owned();
    assert!(service.import_project_evidence(&req).is_err());
    let mut req = base.clone();
    req.evidence_id = "bad id".to_owned();
    assert!(service.import_project_evidence(&req).is_err());
    let mut req = base.clone();
    req.evidence_id = "x".repeat(129);
    assert!(service.import_project_evidence(&req).is_err());
    let mut req = base.clone();
    req.locator.page = Some(0);
    assert!(service.import_project_evidence(&req).is_err());
    let mut req = base.clone();
    req.payload = EvidencePayload::CostTable(CostTablePayload {
        table_name: "空表".to_owned(),
        rows: Vec::new(),
    });
    assert!(service.import_project_evidence(&req).is_err());

    // None of the rejected imports changed the revision.
    assert_eq!(service.list_project_evidence(&project).unwrap().revision, 0);

    // Import once, then duplicate evidence id and wrong project fail.
    let view = service.import_project_evidence(&base).unwrap();
    assert_eq!(view.revision, 1);
    let mut duplicate = base.clone();
    duplicate.expected_revision = 1;
    assert!(service.import_project_evidence(&duplicate).is_err());
    let fp = fingerprint_of(&view, "ev-base");

    // Review validation negatives.
    for (reviewer, date, note, decision) in [
        ("", "2026-06-15", "说明", "confirm"),
        ("  ", "2026-06-15", "说明", "confirm"),
        ("bad\nreviewer", "2026-06-15", "说明", "confirm"),
        ("复核人甲", "2026-02-30", "说明", "confirm"),
        ("复核人甲", "2026-06-15", "bad\u{0000}note", "confirm"),
        ("复核人甲", "2026-06-15", "说明", "Confirm"),
        ("复核人甲", "2026-06-15", "说明", "reject "),
    ] {
        let mut review = review_request(&project, 1, "ev-base", &fp, decision, note);
        review.reviewer = reviewer.to_owned();
        review.reviewed_on = date.to_owned();
        assert!(
            service.review_project_evidence(&review).is_err(),
            "expected rejection for reviewer={reviewer:?} date={date:?} decision={decision:?}"
        );
    }
    // Unknown evidence id fails.
    let missing = review_request(&project, 1, "ev-nope", &fp, "confirm", "说明");
    assert!(service.review_project_evidence(&missing).is_err());
    // Revision 1 still pending, no audit appended.
    let unchanged = service.list_project_evidence(&project).unwrap();
    assert_eq!(unchanged.revision, 1);
    assert_eq!(unchanged.entries[0].status, ReviewStatus::Pending);
    assert_eq!(unchanged.entries[0].item.audit.len(), 1);
}

#[test]
fn source_capacity_boundaries_and_original_bytes_are_not_persisted() {
    let ws = TempWorkspace::new("capacity");
    let service = open_service(&ws);
    let (project, _) = create_project(&service, "0D5 capacity");

    // One byte is accepted.
    let mut one_byte = import_request(&project, "ev-one-byte", 0);
    one_byte.source_hex = "61".to_owned();
    let view = service.import_project_evidence(&one_byte).unwrap();
    assert_eq!(view.revision, 1);

    // Exactly 768 KiB is accepted; the original bytes are only hashed.
    let marker = b"0d5-original-bytes-must-not-hit-disk-marker";
    let mut max_bytes = vec![b'a'; MAX_EVIDENCE_SOURCE_BYTES];
    max_bytes[..marker.len()].copy_from_slice(marker);
    let mut max_req = import_request(&project, "ev-max", 1);
    max_req.source_hex = hex_lower(&max_bytes);
    let view = service.import_project_evidence(&max_req).unwrap();
    assert_eq!(view.revision, 2);

    // One byte over the limit is rejected before touching state.
    let too_big = vec![b'a'; MAX_EVIDENCE_SOURCE_BYTES + 1];
    let mut over_req = import_request(&project, "ev-over", 2);
    over_req.source_hex = hex_lower(&too_big);
    assert!(service.import_project_evidence(&over_req).is_err());
    assert_eq!(service.list_project_evidence(&project).unwrap().revision, 2);

    // Scan every workspace file: original marker bytes must not be persisted.
    drop(service);
    let mut files = Vec::new();
    collect_files(ws.path(), &mut files);
    for file in files {
        let bytes = fs::read(&file).unwrap();
        assert!(
            !bytes.windows(marker.len()).any(|window| window == marker),
            "original source bytes leaked into {}",
            file.display()
        );
    }
}

#[test]
fn run_snapshots_history_cache_reuse_old_runs_and_cross_project() {
    let ws = TempWorkspace::new("snapshots");
    let service = open_service(&ws);
    let (project_a, scenario_a) = create_project(&service, "0D5 snapshots A");
    let (project_b, scenario_b) = create_project(&service, "0D5 snapshots B");

    // Run before any evidence sees revision 0.
    insert_run(
        &ws,
        &project_a,
        &scenario_a,
        run_record("run-r0", &scenario_a, 100, None),
    );
    let r0 = service
        .project_evidence_for_run(&project_a, "run-r0")
        .unwrap()
        .expect("new run has snapshot");
    assert_eq!(r0.revision, 0);
    assert!(r0.entries.is_empty());

    // Import ev1 (rev1), then create run-r1.
    service
        .import_project_evidence(&import_request(&project_a, "ev-1", 0))
        .unwrap();
    insert_run(
        &ws,
        &project_a,
        &scenario_a,
        run_record("run-r1", &scenario_a, 101, None),
    );
    let r1 = service
        .project_evidence_for_run(&project_a, "run-r1")
        .unwrap()
        .expect("run-r1 snapshot");
    assert_eq!(r1.revision, 1);
    assert_eq!(r1.entries.len(), 1);
    assert_eq!(r1.entries[0].item.evidence_id, "ev-1");

    // Import ev2 (rev2): old snapshots remain unchanged.
    service
        .import_project_evidence(&import_request(&project_a, "ev-2", 1))
        .unwrap();
    let r0_again = service
        .project_evidence_for_run(&project_a, "run-r0")
        .unwrap()
        .unwrap();
    assert_eq!(r0_again, r0);
    let r1_again = service
        .project_evidence_for_run(&project_a, "run-r1")
        .unwrap()
        .unwrap();
    assert_eq!(r1_again, r1);
    let latest = service.list_project_evidence(&project_a).unwrap();
    assert_eq!(latest.revision, 2);
    assert_eq!(latest.entries.len(), 2);

    // Cache reuse run keeps its cache source's old snapshot (rev1, not rev2).
    insert_run(
        &ws,
        &project_a,
        &scenario_a,
        run_record("run-cache", &scenario_a, 102, Some("run-r1")),
    );
    let cached = service
        .project_evidence_for_run(&project_a, "run-cache")
        .unwrap()
        .expect("cache run resolves source snapshot");
    assert_eq!(cached, r1);

    // Cache chain resolves transitively to the original source snapshot.
    insert_run(
        &ws,
        &project_a,
        &scenario_a,
        run_record("run-cache-2", &scenario_a, 103, Some("run-cache")),
    );
    assert_eq!(
        service
            .project_evidence_for_run(&project_a, "run-cache-2")
            .unwrap()
            .unwrap(),
        r1
    );

    // Historical run without snapshot row returns None (never retroactive).
    {
        let conn = open_db(&ws);
        conn.execute(
            "INSERT INTO runs (
                run_id, scenario_id, status, started_at
             ) VALUES (?1, ?2, ?3, ?4);",
            params!["run-legacy", scenario_a, RUN_STATUS_RUNNING, 50i64],
        )
        .unwrap();
    }
    assert!(
        service
            .project_evidence_for_run(&project_a, "run-legacy")
            .unwrap()
            .is_none()
    );

    // Cross-project and missing runs are rejected.
    assert!(
        service
            .project_evidence_for_run(&project_b, "run-r1")
            .is_err()
    );
    assert!(
        service
            .project_evidence_for_run(&project_a, "run-does-not-exist")
            .is_err()
    );
    assert!(
        service
            .project_evidence_for_run(&project_a, &scenario_b)
            .is_err()
    );

    // Cross-project cache source is rejected as corrupt.
    insert_run(
        &ws,
        &project_a,
        &scenario_a,
        run_record("run-bad-cache", &scenario_a, 104, Some("run-b")),
    );
    insert_run(
        &ws,
        &project_b,
        &scenario_b,
        run_record("run-b", &scenario_b, 105, None),
    );
    assert!(
        service
            .project_evidence_for_run(&project_a, "run-bad-cache")
            .is_err()
    );
}

#[test]
fn tampered_records_and_snapshots_are_rejected() {
    // Each tamper case uses a fresh workspace.
    let cases: Vec<(&str, String)> = vec![
        (
            "request_json",
            "UPDATE project_evidence_revisions SET request_json = replace(request_json, '0.95', '0.99') WHERE revision = 1;".to_owned(),
        ),
        (
            "fingerprint",
            format!(
                "UPDATE project_evidence_revisions SET fingerprint = '{}' WHERE revision = 1;",
                "1".repeat(64)
            ),
        ),
        (
            "flags",
            "UPDATE project_evidence_revisions SET flags_json = '[{\"code\":\"conflict\",\"detail\":\"tampered\"}]' WHERE revision = 1;".to_owned(),
        ),
        (
            "action",
            "UPDATE project_evidence_revisions SET action = 'confirm' WHERE revision = 1;".to_owned(),
        ),
        (
            "delete_row",
            "DELETE FROM project_evidence_revisions WHERE revision = 2;".to_owned(),
        ),
        (
            "event_hash",
            format!(
                "UPDATE project_evidence_revisions SET event_hash = '{}' WHERE revision = 1;",
                "2".repeat(64)
            ),
        ),
        (
            "created_at",
            "UPDATE project_evidence_revisions SET created_at = created_at + 86400 WHERE revision = 1;"
                .to_owned(),
        ),
    ];
    for (name, sql) in cases {
        let ws = TempWorkspace::new(&format!("tamper-{name}"));
        let service = open_service(&ws);
        let (project, scenario) = create_project(&service, "0D5 tamper");
        service
            .import_project_evidence(&import_request(&project, "ev-1", 0))
            .unwrap();
        service
            .import_project_evidence(&import_request(&project, "ev-2", 1))
            .unwrap();
        insert_run(
            &ws,
            &project,
            &scenario,
            run_record("run-t", &scenario, 200, None),
        );
        {
            let conn = open_db(&ws);
            conn.execute_batch(&sql).unwrap();
        }
        assert!(
            service.list_project_evidence(&project).is_err(),
            "tampered {name} must fail list"
        );
        assert!(
            service
                .import_project_evidence(&import_request(&project, "ev-3", 2))
                .is_err(),
            "tampered {name} must fail import"
        );
        assert!(
            service.project_evidence_for_run(&project, "run-t").is_err(),
            "tampered {name} must fail run snapshot"
        );
    }

    // Tampered snapshot revision is rejected.
    let ws = TempWorkspace::new("tamper-snapshot");
    let service = open_service(&ws);
    let (project, scenario) = create_project(&service, "0D5 tamper snapshot");
    service
        .import_project_evidence(&import_request(&project, "ev-1", 0))
        .unwrap();
    insert_run(
        &ws,
        &project,
        &scenario,
        run_record("run-t", &scenario, 201, None),
    );
    {
        let conn = open_db(&ws);
        conn.execute(
            "UPDATE project_evidence_run_snapshots SET revision = 0 WHERE run_id = 'run-t';",
            [],
        )
        .unwrap();
    }
    assert!(service.project_evidence_for_run(&project, "run-t").is_err());

    // Tampered review event request fails replay.
    let ws = TempWorkspace::new("tamper-review");
    let service = open_service(&ws);
    let (project, _) = create_project(&service, "0D5 tamper review");
    let view = service
        .import_project_evidence(&import_request(&project, "ev-1", 0))
        .unwrap();
    let fp = fingerprint_of(&view, "ev-1");
    service
        .review_project_evidence(&review_request(
            &project,
            1,
            "ev-1",
            &fp,
            "confirm",
            "已核对",
        ))
        .unwrap();
    {
        let conn = open_db(&ws);
        conn.execute(
            "UPDATE project_evidence_revisions SET request_json = replace(request_json, '复核人甲', '伪造人') WHERE revision = 2;",
            [],
        )
        .unwrap();
    }
    assert!(service.list_project_evidence(&project).is_err());
}

#[test]
fn concurrent_imports_serialize_by_revision() {
    let ws = TempWorkspace::new("concurrent");
    let service = Arc::new(open_service(&ws));
    let (project, _) = create_project(&service, "0D5 concurrent");

    let handles: Vec<_> = ["ev-a", "ev-b", "ev-c", "ev-d"]
        .into_iter()
        .map(|evidence_id| {
            let service = Arc::clone(&service);
            let project = project.clone();
            std::thread::spawn(move || {
                let request = import_request(&project, evidence_id, 0);
                service.import_project_evidence(&request)
            })
        })
        .collect();
    let mut successes = 0usize;
    let mut failures = 0usize;
    for handle in handles {
        match handle.join().unwrap() {
            Ok(view) => {
                assert_eq!(view.revision, 1);
                successes += 1;
            }
            Err(_) => failures += 1,
        }
    }
    assert_eq!(successes, 1);
    assert_eq!(failures, 3);

    let view = service.list_project_evidence(&project).unwrap();
    assert_eq!(view.revision, 1);
    assert_eq!(view.entries.len(), 1);
    let fp = view.entries[0].fingerprint.clone();
    let evidence_id = view.entries[0].item.evidence_id.clone();

    // Concurrent reviews of the same pending item: exactly one wins.
    let review_handles: Vec<_> = (0..3)
        .map(|index| {
            let service = Arc::clone(&service);
            let project = project.clone();
            let evidence_id = evidence_id.clone();
            let fp = fp.clone();
            std::thread::spawn(move || {
                let request = review_request(
                    &project,
                    1,
                    &evidence_id,
                    &fp,
                    "confirm",
                    &format!("并发复核说明 {index}"),
                );
                service.review_project_evidence(&request)
            })
        })
        .collect();
    let mut review_successes = 0usize;
    for handle in review_handles {
        if handle.join().unwrap().is_ok() {
            review_successes += 1;
        }
    }
    assert_eq!(review_successes, 1);
    let final_view = service.list_project_evidence(&project).unwrap();
    assert_eq!(final_view.revision, 2);
    assert_eq!(final_view.entries[0].status, ReviewStatus::Confirmed);
    assert_eq!(final_view.entries[0].item.audit.len(), 2);
}

#[test]
fn conflict_flags_are_rebuilt_and_require_review_note() {
    let ws = TempWorkspace::new("conflict");
    let service = open_service(&ws);
    let (project, _) = create_project(&service, "0D5 conflict");

    let first = import_request(&project, "ev-c1", 0);
    service.import_project_evidence(&first).unwrap();
    let mut second = import_request(&project, "ev-c2", 1);
    // Same conflict key (table name) with a different row signature.
    second.payload = cost_payload("示例工程量清单（自编）", 260.0);
    let view = service.import_project_evidence(&second).unwrap();
    assert_eq!(view.revision, 2);
    for entry in &view.entries {
        assert!(
            entry
                .flags
                .iter()
                .any(|flag| flag.code == ReviewFlagCode::Conflict),
            "{} should have conflict flag",
            entry.item.evidence_id
        );
    }
    let fp = fingerprint_of(&view, "ev-c1");
    assert!(
        service
            .review_project_evidence(&review_request(&project, 2, "ev-c1", &fp, "confirm", ""))
            .is_err()
    );
    let confirmed = service
        .review_project_evidence(&review_request(
            &project,
            2,
            "ev-c1",
            &fp,
            "confirm",
            "已核对冲突条目并选择本表",
        ))
        .unwrap();
    let entry = confirmed
        .entries
        .iter()
        .find(|entry| entry.item.evidence_id == "ev-c1")
        .unwrap();
    assert_eq!(entry.status, ReviewStatus::Confirmed);
    assert_eq!(entry.item.audit[1].note, "已核对冲突条目并选择本表");
    assert!(
        entry.item.audit[1]
            .flags
            .iter()
            .any(|flag| flag.code == ReviewFlagCode::Conflict)
    );
}

#[test]
fn import_and_review_enforce_real_utc_dates_text_and_nested_controls() {
    let ws = TempWorkspace::new("dates-text");
    let service = open_service(&ws);
    let (project, _) = create_project(&service, "0D5 dates");

    let now = unix_now();
    let today = utc_date_from_secs(now);
    let tomorrow = utc_date_from_secs(now + 86_400);
    assert_ne!(today, "9999-12-31");

    // Future base date is rejected; blank/control/invalid-XML raw text is rejected.
    let mut req = import_request(&project, "ev-bad", 0);
    req.base_date = tomorrow.clone();
    assert!(service.import_project_evidence(&req).is_err());
    req.base_date = "2024-12-01".to_owned();
    for bad_raw in [
        String::new(),
        "   ".to_owned(),
        "bad\u{0001}value".to_owned(),
        "bad\u{0000}value".to_owned(),
        "bad\u{FFFE}value".to_owned(),
        "bad\u{FFFF}value".to_owned(),
        "x".repeat(8001),
    ] {
        let mut bad = req.clone();
        bad.raw_value = bad_raw;
        assert!(service.import_project_evidence(&bad).is_err());
    }

    // Nested strings are checked too (description control, pump id invalid XML, oversized raw_text).
    let mut nested = req.clone();
    let price = ValueRecord::new("1", 1.0, Unit::Cny).unwrap();
    nested.payload = EvidencePayload::CostTable(CostTablePayload {
        table_name: "嵌套检查".to_owned(),
        rows: vec![CostRow {
            item_code: "C-01".to_owned(),
            description: "bad\u{0001}description".to_owned(),
            quantity: 1.0,
            quantity_unit: "m".to_owned(),
            unit_price: price.clone(),
        }],
    });
    assert!(service.import_project_evidence(&nested).is_err());

    let mut long_text = req.clone();
    long_text.payload = EvidencePayload::CostTable(CostTablePayload {
        table_name: "超长原值".to_owned(),
        rows: vec![CostRow {
            item_code: "C-01".to_owned(),
            description: "ok".to_owned(),
            quantity: 1.0,
            quantity_unit: "m".to_owned(),
            unit_price: ValueRecord {
                raw_text: "x".repeat(501),
                ..price.clone()
            },
        }],
    });
    assert!(service.import_project_evidence(&long_text).is_err());

    let mut bad_pump = req.clone();
    bad_pump.payload = EvidencePayload::PumpCurve(PumpCurvePayload {
        pump_id: "P\u{FFFE}1".to_owned(),
        rated_speed_rpm: None,
        points: vec![
            PumpCurvePoint::new("0", 0.0, Unit::LiterPerSecond, "32", 32.0, Unit::Meter).unwrap(),
            PumpCurvePoint::new("18", 18.0, Unit::LiterPerSecond, "28", 28.0, Unit::Meter).unwrap(),
        ],
    });
    assert!(service.import_project_evidence(&bad_pump).is_err());

    // Revision untouched by all rejected imports.
    assert_eq!(service.list_project_evidence(&project).unwrap().revision, 0);

    // Multiline raw text with legal Unicode is accepted; import audit uses real UTC date.
    let mut ok = req.clone();
    ok.evidence_id = "ev-ok".to_owned();
    ok.base_date = today.clone();
    ok.raw_value = "多行原文第一行\n第二行\t保留 ✓".to_owned();
    let view = service.import_project_evidence(&ok).unwrap();
    assert_eq!(view.revision, 1);
    let entry = &view.entries[0];
    assert_eq!(entry.item.audit[0].on, today);
    assert_eq!(entry.item.audit[0].note, "结构化导入，等待人工复核");
    assert_eq!(entry.item.raw_value, "多行原文第一行\n第二行\t保留 ✓");
    let fp = entry.fingerprint.clone();

    // Confirm/reject both require non-empty notes; future review date rejected.
    let review_today = |revision: u64, id: &str, fp: &str, decision: &str, note: &str| {
        let mut request = review_request(&project, revision, id, fp, decision, note);
        request.reviewed_on = today.clone();
        request
    };
    for note in ["", "   "] {
        assert!(
            service
                .review_project_evidence(&review_today(1, "ev-ok", &fp, "confirm", note))
                .is_err()
        );
        assert!(
            service
                .review_project_evidence(&review_today(1, "ev-ok", &fp, "reject", note))
                .is_err()
        );
    }
    let mut future = review_today(1, "ev-ok", &fp, "confirm", "说明");
    future.reviewed_on = tomorrow.clone();
    assert!(service.review_project_evidence(&future).is_err());
    for bad_note in [
        "bad\u{0000}note".to_owned(),
        "bad\u{FFFE}note".to_owned(),
        "x".repeat(4001),
    ] {
        let review = review_today(1, "ev-ok", &fp, "confirm", &bad_note);
        assert!(service.review_project_evidence(&review).is_err());
    }
    let mut bad_reviewer = review_today(1, "ev-ok", &fp, "confirm", "说明");
    bad_reviewer.reviewer = "bad\u{FFFE}复核人".to_owned();
    assert!(service.review_project_evidence(&bad_reviewer).is_err());
    let mut long_reviewer = review_today(1, "ev-ok", &fp, "confirm", "说明");
    long_reviewer.reviewer = "复".repeat(400);
    assert!(service.review_project_evidence(&long_reviewer).is_err());

    // Multiline note is allowed and preserved (trimmed).
    let confirmed = service
        .review_project_evidence(&review_today(
            1,
            "ev-ok",
            &fp,
            "confirm",
            "  已核对原件\n第二行 ✓  ",
        ))
        .unwrap();
    assert_eq!(confirmed.revision, 2);
    assert_eq!(
        confirmed.entries[0].item.audit[1].note,
        "已核对原件\n第二行 ✓"
    );
    assert_eq!(confirmed.entries[0].item.audit[0].on, today);

    // Reject also accepts multiline reason; empty rejected earlier.
    let mut second = req.clone();
    second.evidence_id = "ev-reject".to_owned();
    second.expected_revision = 2;
    second.base_date = today.clone();
    let second_view = service.import_project_evidence(&second).unwrap();
    let fp2 = fingerprint_of(&second_view, "ev-reject");
    let rejected = service
        .review_project_evidence(&review_today(
            3,
            "ev-reject",
            &fp2,
            "reject",
            "来源不清\n退回补件",
        ))
        .unwrap();
    let rej = rejected
        .entries
        .iter()
        .find(|entry| entry.item.evidence_id == "ev-reject")
        .unwrap();
    assert_eq!(rej.status, ReviewStatus::Rejected);
    assert_eq!(rej.item.audit[1].note, "来源不清\n退回补件");
    assert_eq!(rej.item.audit[0].on, today);

    // Reopen reproduces identical audit dates and notes.
    let before = service.list_project_evidence(&project).unwrap();
    drop(service);
    let reopened = open_service(&ws);
    assert_eq!(reopened.list_project_evidence(&project).unwrap(), before);
}

#[test]
fn pump_curve_and_multi_kind_restart_preserve_float_fingerprints() {
    let ws = TempWorkspace::new("float-restart");
    let service = open_service(&ws);
    let (project, scenario) = create_project(&service, "0D5 float restart");

    // Actual pump curve with arbitrary decimals in both flow and head.
    let mut pump_req = import_request(&project, "ev-pump", 0);
    pump_req.raw_value =
        "水泵样本曲线：0.1/18.3/36.7 L/s；32.1/28.37/22.123456789012345 m".to_owned();
    pump_req.payload = EvidencePayload::PumpCurve(PumpCurvePayload {
        pump_id: "P-0D5-小数".to_owned(),
        rated_speed_rpm: Some(1450.1234567890123),
        points: vec![
            PumpCurvePoint::new("0.1", 0.1, Unit::LiterPerSecond, "32.1", 32.1, Unit::Meter)
                .unwrap(),
            PumpCurvePoint::new(
                "18.3",
                18.3,
                Unit::LiterPerSecond,
                "28.37",
                28.37,
                Unit::Meter,
            )
            .unwrap(),
            PumpCurvePoint::new(
                "36.7",
                36.7,
                Unit::LiterPerSecond,
                "22.123456789012345",
                22.123456789012345,
                Unit::Meter,
            )
            .unwrap(),
        ],
    });
    let view = service.import_project_evidence(&pump_req).unwrap();
    let pump_entry = &view.entries[0];
    pump_entry.item.validate().unwrap();
    let EvidencePayload::PumpCurve(pump) = &pump_entry.item.payload else {
        panic!("expected pump curve");
    };
    for point in &pump.points {
        for value in [&point.flow, &point.head] {
            value.validate().unwrap();
            value.conversion.validate().unwrap();
            assert_eq!(value.si_value, value.conversion.converted_value);
            assert_eq!(value.raw_value, value.conversion.original_value);
        }
    }
    let pump_fp = pump_entry.fingerprint.clone();

    // Direct JSON roundtrip preserves exact f64 bits and fingerprint.
    let pump_item: EvidenceItem =
        serde_json::from_str(&serde_json::to_string(&pump_entry.item).unwrap()).unwrap();
    assert_eq!(pump_item, pump_entry.item);
    assert_eq!(pump_item.fingerprint().unwrap(), pump_fp);

    // Multiple other payload kinds with arbitrary decimals.
    let mut storm_req = import_request(&project, "ev-storm", 1);
    storm_req.base_date = "2026-01-15".to_owned();
    storm_req.raw_value = "地方暴雨强度公式（自编测试）".to_owned();
    storm_req.payload = EvidencePayload::LocalStormFormula(
        StormFormulaPayload::new(
            "demo-formula-decimal",
            StormFormulaScope::new(
                "示例区（虚构）",
                1.0,
                50.0,
                5.0,
                120.0,
                "2025-01-01",
                Some("2030-12-31"),
            )
            .unwrap(),
            StormFormulaParams {
                a: 12.345678901234567,
                b: 5.123456789,
                c: 0.8765432109876543,
                n: 0.7123456789012345,
            },
            Unit::MillimeterPerMinute,
            Unit::Minute,
            "自编虚构测试来源\n第二行 ✓",
        )
        .unwrap(),
    );
    service.import_project_evidence(&storm_req).unwrap();

    let mut cost_req = import_request(&project, "ev-cost", 2);
    cost_req.raw_value = "任意小数造价（自编）".to_owned();
    cost_req.payload = EvidencePayload::CostTable(CostTablePayload {
        table_name: "小数清单（自编）".to_owned(),
        rows: vec![
            CostRow::new(
                "C-02",
                "任意小数单价\n多行描述",
                12.345678901234567,
                "m",
                "123.45678901234567",
                123.45678901234567,
                Unit::CnyTenThousand,
            )
            .unwrap(),
        ],
    });
    service.import_project_evidence(&cost_req).unwrap();

    let mut fs_req = import_request(&project, "ev-fs", 3);
    fs_req.raw_value = "可研结论（自编）".to_owned();
    fs_req.payload = EvidencePayload::FeasibilityStudy(FeasibilityStudyPayload {
        conclusion: "设计重现期取 3.141592653589793 年\n自编样例 ✓".to_owned(),
        design_return_period: Some(
            ValueRecord::new("3.141592653589793", std::f64::consts::PI, Unit::Year).unwrap(),
        ),
        design_standard: Some("GB 50013".to_owned()),
        reference_clause: Some("4.0.3".to_owned()),
    });
    service.import_project_evidence(&fs_req).unwrap();

    let mut review_req = import_request(&project, "ev-review", 4);
    review_req.raw_value = "审图意见（自编）".to_owned();
    review_req.payload = EvidencePayload::DrawingReviewComment(DrawingReviewCommentPayload {
        comment_no: "TY-0D5".to_owned(),
        target: "泵站平面\n第二行".to_owned(),
        requirement: "补充水泵曲线与设计重现期依据".to_owned(),
        response: Some("已补充，见附件".to_owned()),
        closed: true,
    });
    service.import_project_evidence(&review_req).unwrap();

    let before = service.list_project_evidence(&project).unwrap();
    assert_eq!(before.revision, 5);
    assert_eq!(before.entries.len(), 5);
    assert_eq!(fingerprint_of(&before, "ev-pump"), pump_fp);

    // Freeze a run snapshot at revision 5, then restart and compare everything.
    insert_run(
        &ws,
        &project,
        &scenario,
        run_record("run-float", &scenario, 300, None),
    );
    let snapshot_before = service
        .project_evidence_for_run(&project, "run-float")
        .unwrap()
        .unwrap();
    assert_eq!(snapshot_before.revision, 5);
    drop(service);
    let reopened = open_service(&ws);
    let after = reopened.list_project_evidence(&project).unwrap();
    assert_eq!(before, after);
    assert_eq!(fingerprint_of(&after, "ev-pump"), pump_fp);
    for entry in &after.entries {
        entry.item.validate().unwrap();
        assert_eq!(entry.item.fingerprint().unwrap(), entry.fingerprint);
    }
    let snapshot_after = reopened
        .project_evidence_for_run(&project, "run-float")
        .unwrap()
        .unwrap();
    assert_eq!(snapshot_before, snapshot_after);
}

#[test]
fn cross_day_replay_and_forged_events_are_rejected() {
    // Cross-day replay: event created_at is a past UTC date; audit and snapshots stay stable.
    let ws = TempWorkspace::new("cross-day");
    let service = open_service(&ws);
    let (project, scenario) = create_project(&service, "0D5 cross day");
    let mut first = import_request(&project, "ev-old", 0);
    first.base_date = "2024-12-01".to_owned();
    service.import_project_evidence(&first).unwrap();
    insert_run(
        &ws,
        &project,
        &scenario,
        run_record("run-old", &scenario, 310, None),
    );
    {
        let conn = open_db(&ws);
        // 2025-01-01T00:00:00Z
        conn.execute(
            "UPDATE project_evidence_revisions SET created_at = 1735689600 WHERE revision = 1;",
            [],
        )
        .unwrap();
        recompute_evidence_chain(&conn, &project);
    }
    let old_view = service.list_project_evidence(&project).unwrap();
    assert_eq!(old_view.entries[0].item.audit[0].on, "2025-01-01");
    let old_snapshot = service
        .project_evidence_for_run(&project, "run-old")
        .unwrap()
        .unwrap();
    assert_eq!(old_snapshot, old_view);

    // New events use today's real UTC date; old snapshot remains unchanged.
    let today = utc_date_from_secs(unix_now());
    let mut second = import_request(&project, "ev-new", 1);
    second.base_date = "2024-12-01".to_owned();
    service.import_project_evidence(&second).unwrap();
    let latest = service.list_project_evidence(&project).unwrap();
    assert_eq!(latest.revision, 2);
    assert_eq!(latest.entries[0].item.audit[0].on, "2025-01-01");
    assert_eq!(latest.entries[1].item.audit[0].on, today);
    assert_eq!(
        service
            .project_evidence_for_run(&project, "run-old")
            .unwrap()
            .unwrap(),
        old_view
    );
    drop(service);
    let reopened = open_service(&ws);
    assert_eq!(reopened.list_project_evidence(&project).unwrap(), latest);
    assert_eq!(
        reopened
            .project_evidence_for_run(&project, "run-old")
            .unwrap()
            .unwrap(),
        old_view
    );

    // Forged review event with valid hash chain but empty note is rejected.
    let ws = TempWorkspace::new("forged-empty-note");
    let service = open_service(&ws);
    let (project, _) = create_project(&service, "0D5 forged empty note");
    let view = service
        .import_project_evidence(&import_request(&project, "ev-1", 0))
        .unwrap();
    let fp = fingerprint_of(&view, "ev-1");
    service
        .review_project_evidence(&review_request(
            &project,
            1,
            "ev-1",
            &fp,
            "confirm",
            "已核对",
        ))
        .unwrap();
    {
        let conn = open_db(&ws);
        let forged = json!({
            "reviewer": "复核人甲",
            "reviewed_on": "2026-06-15",
            "note": ""
        })
        .to_string();
        conn.execute(
            "UPDATE project_evidence_revisions SET request_json = ?1 WHERE revision = 2;",
            params![forged],
        )
        .unwrap();
        recompute_evidence_chain(&conn, &project);
    }
    assert!(service.list_project_evidence(&project).is_err());

    // Forged review event with future reviewed_on and valid hash chain is rejected.
    let ws = TempWorkspace::new("forged-future-review");
    let service = open_service(&ws);
    let (project, _) = create_project(&service, "0D5 forged future review");
    let view = service
        .import_project_evidence(&import_request(&project, "ev-1", 0))
        .unwrap();
    let fp = fingerprint_of(&view, "ev-1");
    service
        .review_project_evidence(&review_request(
            &project,
            1,
            "ev-1",
            &fp,
            "confirm",
            "已核对",
        ))
        .unwrap();
    {
        let conn = open_db(&ws);
        let forged = json!({
            "reviewer": "复核人甲",
            "reviewed_on": "2999-01-01",
            "note": "已核对"
        })
        .to_string();
        conn.execute(
            "UPDATE project_evidence_revisions SET request_json = ?1 WHERE revision = 2;",
            params![forged],
        )
        .unwrap();
        recompute_evidence_chain(&conn, &project);
    }
    assert!(service.list_project_evidence(&project).is_err());

    // Forged import event with future created_at and valid hash chain is rejected.
    let ws = TempWorkspace::new("forged-future-import");
    let service = open_service(&ws);
    let (project, _) = create_project(&service, "0D5 forged future import");
    service
        .import_project_evidence(&import_request(&project, "ev-1", 0))
        .unwrap();
    {
        let conn = open_db(&ws);
        let future = unix_now() + 2 * 86_400;
        conn.execute(
            "UPDATE project_evidence_revisions SET created_at = ?1 WHERE revision = 1;",
            params![future],
        )
        .unwrap();
        recompute_evidence_chain(&conn, &project);
    }
    assert!(service.list_project_evidence(&project).is_err());
}
