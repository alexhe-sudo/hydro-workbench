//! Focused P0 regression tests for snapshot guards:
//! - P0-P: semantic expansion budget overflow maps to `PayloadTooLarge` and never freezes
//!   an empty snapshot on analyze or on mapping-change rebuild.
//! - P0-G: legacy analysis snapshots / frozen preview payloads missing the approval citation
//!   hash are rejected with a re-analysis prompt (no silent bypass).
#![cfg(windows)]

use hydro_domain::hydrograph::{
    CrsDefinition, FieldMappingConfig, HorizontalCrs, ImportMappingConfig, LayerMappingRule,
    LayerRole, LengthUnit, RepairAction,
};
use hydro_domain::model::ModelKind;
use hydro_host::application::import_session::{
    AddImportSourceRequest, CommitImportRequest, CreateImportSessionRequest, PreviewExportRequest,
    PreviewRepairsRequest, SetImportCrsRequest, SetImportMappingRequest,
};
use hydro_host::application::{
    AppError, ProjectMemoryProposalRequest, ProjectMemoryReviewRequest, WorkspaceService,
};
use hydro_host::storage::WorkspaceStore;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

fn repo_root() -> PathBuf {
    fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap()
}

fn fixture(rel: &str) -> PathBuf {
    repo_root().join("fixtures").join("0d2").join(rel)
}

struct TempWorkspace(PathBuf);
impl TempWorkspace {
    fn new(name: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hydro-0d2-guards-{name}-{}-{}",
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

fn single_layer_mapping(role: LayerRole, system_tag: Option<&str>) -> ImportMappingConfig {
    ImportMappingConfig {
        target_engine: ModelKind::Epanet,
        link_offsets_mode: None,
        layers: vec![LayerMappingRule {
            layer_name: "WATER_PIPE".into(),
            role,
            system_tag: system_tag.map(str::to_owned),
            default_material: None,
        }],
        fields: FieldMappingConfig::default(),
        snap_tolerance_m: 2.0,
        label_search_radius_m: 25.0,
        max_length_diff_ratio: 0.35,
    }
}

fn water_mapping() -> ImportMappingConfig {
    ImportMappingConfig {
        target_engine: ModelKind::Epanet,
        link_offsets_mode: None,
        layers: vec![
            LayerMappingRule {
                layer_name: "WATER_SOURCE".into(),
                role: LayerRole::ReservoirOrSource,
                system_tag: Some("water".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "WATER_NODE".into(),
                role: LayerRole::NodePoint,
                system_tag: Some("water".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "WATER_PIPE".into(),
                role: LayerRole::WaterPipe,
                system_tag: Some("water".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "WATER_LABEL".into(),
                role: LayerRole::LabelText,
                system_tag: Some("water".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "Nodes".into(),
                role: LayerRole::NodePoint,
                system_tag: Some("water".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "Meta".into(),
                role: LayerRole::Ignore,
                system_tag: None,
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "water_pipes.csv".into(),
                role: LayerRole::WaterPipe,
                system_tag: Some("water".into()),
                default_material: None,
            },
        ],
        fields: FieldMappingConfig::default(),
        snap_tolerance_m: 2.0,
        label_search_radius_m: 25.0,
        max_length_diff_ratio: 0.35,
    }
}

fn add_source(svc: &WorkspaceService, sid: &str, rev: i64, path: &Path) -> i64 {
    svc.add_import_source(
        sid,
        &AddImportSourceRequest {
            expected_revision: rev,
            path: path.to_string_lossy().into_owned(),
            kind_hint: None,
        },
    )
    .unwrap()
    .session
    .revision
}

fn set_mapping_and_crs(
    svc: &WorkspaceService,
    sid: &str,
    rev: i64,
    mapping: ImportMappingConfig,
    horizontal_unit: LengthUnit,
) -> i64 {
    let mapped = svc
        .set_import_mapping(
            sid,
            &SetImportMappingRequest {
                expected_revision: rev,
                mapping,
            },
        )
        .unwrap();
    svc.set_import_crs(
        sid,
        &SetImportCrsRequest {
            expected_revision: mapped.revision,
            crs: CrsDefinition {
                horizontal: HorizontalCrs::LocalEngineering,
                horizontal_unit,
                ..CrsDefinition::default()
            },
        },
    )
    .unwrap()
    .revision
}

/// Writes an ASCII DXF containing one open LWPOLYLINE on WATER_PIPE whose 2,999 active
/// bulge segments have raw chord 100. Under a Kilometers CRS the parser's expansion estimate
/// stays well below the 5M parser budget, while semantic discretization expands each arc in
/// engineering metres and exceeds the 5M semantic vertex budget.
fn write_huge_bulge_dxf(ws: &TempWorkspace) -> PathBuf {
    let path = ws.path().join("huge_bulge_pipe.dxf");
    let vertex_count = 3_000usize;
    let mut dxf = String::new();
    dxf.push_str("0\nSECTION\n2\nENTITIES\n0\nLWPOLYLINE\n5\nHUGE1\n8\nWATER_PIPE\n70\n0\n");
    for i in 0..vertex_count {
        dxf.push_str(&format!("10\n{:.1}\n20\n0.0\n", i as f64 * 100.0));
        if i + 1 < vertex_count {
            dxf.push_str("42\n1.0\n");
        }
    }
    dxf.push_str("0\nENDSEC\n0\nEOF\n");
    fs::write(&path, dxf).unwrap();
    path
}

fn create_base_project(
    svc: &WorkspaceService,
    name: &str,
) -> hydro_host::application::import_session::ImportCommitResult {
    let s = svc
        .create_import_session(&CreateImportSessionRequest {
            project_id: None,
            base_scenario_id: None,
            target_engine: ModelKind::Epanet,
            project_name: Some(name.into()),
        })
        .unwrap();
    let rev = add_source(
        svc,
        &s.session_id,
        s.revision,
        &fixture("water-network/water_pipes.dxf"),
    );
    let rev = add_source(
        svc,
        &s.session_id,
        rev,
        &fixture("water-network/water_nodes.xlsx"),
    );
    let rev = add_source(
        svc,
        &s.session_id,
        rev,
        &fixture("water-network/water_pipes.csv"),
    );
    let rev = set_mapping_and_crs(svc, &s.session_id, rev, water_mapping(), LengthUnit::Meters);
    let analyzed = svc.analyze_import(&s.session_id, rev).unwrap();
    let preview = svc
        .preview_import_export(
            &s.session_id,
            &PreviewExportRequest {
                expected_revision: analyzed.revision,
                title: Some(name.into()),
            },
        )
        .unwrap();
    svc.commit_import(
        &s.session_id,
        &CommitImportRequest {
            expected_revision: preview.revision,
            preview_token: preview.preview_token,
            project_name: Some(name.into()),
            scenario_name: Some("Base".into()),
            scenario_type: Some("Normal".into()),
            notes: None,
        },
    )
    .unwrap()
}

fn create_reimport_session(
    svc: &WorkspaceService,
    project_id: &str,
    base_scenario_id: &str,
) -> (String, i64) {
    let s = svc
        .create_import_session(&CreateImportSessionRequest {
            project_id: Some(project_id.to_owned()),
            base_scenario_id: Some(base_scenario_id.to_owned()),
            target_engine: ModelKind::Epanet,
            project_name: None,
        })
        .unwrap();
    let rev = add_source(
        svc,
        &s.session_id,
        s.revision,
        &fixture("water-network/water_pipes.dxf"),
    );
    let rev = add_source(
        svc,
        &s.session_id,
        rev,
        &fixture("water-network/water_nodes.xlsx"),
    );
    let rev = add_source(
        svc,
        &s.session_id,
        rev,
        &fixture("water-network/water_pipes.csv"),
    );
    (s.session_id, rev)
}

fn analyze_with_mapping(
    svc: &WorkspaceService,
    sid: &str,
    rev: i64,
    mapping: ImportMappingConfig,
) -> hydro_host::application::import_session::ImportSessionSummary {
    let rev = set_mapping_and_crs(svc, sid, rev, mapping, LengthUnit::Meters);
    svc.analyze_import(sid, rev).unwrap()
}

fn rewrite_session_snapshot_blob<F>(ws: &TempWorkspace, session_id: &str, mutate: F)
where
    F: FnOnce(&mut serde_json::Value),
{
    let store = WorkspaceStore::open(ws.path()).unwrap();
    let session = store.get_import_session(session_id).unwrap().unwrap();
    let snapshot_id = session.snapshot_id.expect("session must have snapshot");
    let snapshot = store
        .get_hydrograph_snapshot(&snapshot_id)
        .unwrap()
        .unwrap();
    let summary: serde_json::Value = serde_json::from_str(&snapshot.summary_json).unwrap();
    let old_hash = summary.get("blob_blake3").and_then(|v| v.as_str()).unwrap();
    let bytes = store
        .read_import_blob(&snapshot.blob_relpath, old_hash)
        .unwrap();
    let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    mutate(&mut value);
    let new_bytes = serde_json::to_vec(&value).unwrap();
    let (new_hash, new_relpath) = store
        .write_import_blob("snapshots", "json", &new_bytes)
        .unwrap();
    let mut new_summary = summary;
    new_summary["blob_blake3"] = serde_json::Value::String(new_hash);
    let new_summary_json = serde_json::to_string(&new_summary).unwrap();
    drop(store);

    let conn = rusqlite::Connection::open(ws.path().join("workbench.sqlite3")).unwrap();
    conn.busy_timeout(Duration::from_secs(5)).unwrap();
    conn.execute(
        "UPDATE hydrograph_snapshots SET blob_relpath = ?1, summary_json = ?2 WHERE snapshot_id = ?3;",
        rusqlite::params![new_relpath, new_summary_json, snapshot_id],
    )
    .unwrap();
}

fn strip_legacy_approval_fields(value: &mut serde_json::Value) {
    let obj = value.as_object_mut().expect("blob must be a JSON object");
    obj.remove("approval_citation_hash");
    obj.remove("frozen_approved_citations");
}

fn rewrite_preview_payload<F>(ws: &TempWorkspace, session_id: &str, mutate: F)
where
    F: FnOnce(&mut serde_json::Value),
{
    let store = WorkspaceStore::open(ws.path()).unwrap();
    let session = store.get_import_session(session_id).unwrap().unwrap();
    let payload = session
        .preview_payload_json
        .expect("preview payload missing");
    let mut value: serde_json::Value = serde_json::from_str(&payload).unwrap();
    mutate(&mut value);
    let new_payload = serde_json::to_string(&value).unwrap();
    drop(store);
    let conn = rusqlite::Connection::open(ws.path().join("workbench.sqlite3")).unwrap();
    conn.busy_timeout(Duration::from_secs(5)).unwrap();
    conn.execute(
        "UPDATE import_sessions SET preview_payload_json = ?1 WHERE session_id = ?2;",
        rusqlite::params![new_payload, session_id],
    )
    .unwrap();
}

fn approve_citation(svc: &WorkspaceService, project_id: &str, content: &str, object_id: &str) {
    let proposed = svc
        .propose_project_memory(
            project_id,
            &ProjectMemoryProposalRequest {
                item_type: Some("annotation".into()),
                content: content.into(),
                source_ref: None,
                scope: Some(serde_json::json!({
                    "object_ids": [object_id],
                    "rule_id": "water.pipe_max_velocity",
                    "standard": "GB 50013-2018",
                    "clause": "7.1.3"
                })),
                scope_json: None,
                proposed_by: Some("tester".into()),
            },
        )
        .unwrap();
    svc.review_project_memory(
        project_id,
        &proposed.memory_id,
        &ProjectMemoryReviewRequest {
            decision: "approve".into(),
            reviewer_note: Some("approved citation".into()),
            scope: None,
        },
    )
    .unwrap();
}

#[test]
fn p0_p_analyze_import_semantic_budget_returns_payload_too_large_without_freezing() {
    let ws = TempWorkspace::new("p0p-analyze");
    let svc = WorkspaceService::open(ws.path(), PathBuf::from("hydro-worker.exe")).unwrap();
    let dxf = write_huge_bulge_dxf(&ws);
    let s = svc
        .create_import_session(&CreateImportSessionRequest {
            project_id: None,
            base_scenario_id: None,
            target_engine: ModelKind::Epanet,
            project_name: Some("P0-P Analyze".into()),
        })
        .unwrap();
    let rev = add_source(&svc, &s.session_id, s.revision, &dxf);
    let rev = set_mapping_and_crs(
        &svc,
        &s.session_id,
        rev,
        single_layer_mapping(LayerRole::WaterPipe, Some("water")),
        LengthUnit::Kilometers,
    );

    let err = svc.analyze_import(&s.session_id, rev).unwrap_err();
    assert!(
        matches!(err, AppError::PayloadTooLarge(ref msg) if msg.contains("SEMANTIC_VERTEX_BUDGET_EXCEEDED")),
        "semantic budget overflow must map to PayloadTooLarge, got {err:?}"
    );

    let status = svc.get_import_status(&s.session_id).unwrap();
    assert_eq!(
        status.revision, rev,
        "failed analysis must not advance revision"
    );
    assert_eq!(status.status, "draft");
    assert!(
        status.snapshot_id.is_none(),
        "overflow must not freeze any snapshot"
    );
    let store = WorkspaceStore::open(ws.path()).unwrap();
    assert!(
        store
            .list_hydrograph_snapshots(&s.session_id)
            .unwrap()
            .is_empty(),
        "overflow must not persist a snapshot row"
    );
}

#[test]
fn p0_p_mapping_change_rebuild_semantic_budget_returns_payload_too_large_without_commit() {
    let ws = TempWorkspace::new("p0p-mapping");
    let svc = WorkspaceService::open(ws.path(), PathBuf::from("hydro-worker.exe")).unwrap();
    let dxf = write_huge_bulge_dxf(&ws);
    let s = svc
        .create_import_session(&CreateImportSessionRequest {
            project_id: None,
            base_scenario_id: None,
            target_engine: ModelKind::Epanet,
            project_name: Some("P0-P Mapping".into()),
        })
        .unwrap();
    let rev = add_source(&svc, &s.session_id, s.revision, &dxf);
    // Ignore the huge layer so the initial analyze succeeds without semantic expansion.
    let rev = set_mapping_and_crs(
        &svc,
        &s.session_id,
        rev,
        single_layer_mapping(LayerRole::Ignore, None),
        LengthUnit::Kilometers,
    );
    let analyzed = svc.analyze_import(&s.session_id, rev).unwrap();
    assert_eq!(analyzed.status, "analyzed");

    let action = RepairAction::AssignLayer {
        layer_name: "WATER_PIPE".into(),
        role: LayerRole::WaterPipe,
        system_tag: Some("water".into()),
    };
    let err = svc
        .preview_import_repairs(
            &s.session_id,
            &PreviewRepairsRequest {
                expected_revision: analyzed.revision,
                actions: vec![action.clone()],
            },
        )
        .unwrap_err();
    assert!(
        matches!(err, AppError::PayloadTooLarge(ref msg) if msg.contains("SEMANTIC_VERTEX_BUDGET_EXCEEDED")),
        "mapping-change semantic rebuild overflow must map to PayloadTooLarge, got {err:?}"
    );

    let status = svc.get_import_status(&s.session_id).unwrap();
    assert_eq!(status.revision, analyzed.revision);
    assert_eq!(status.snapshot_id, analyzed.snapshot_id);
    assert_eq!(status.status, "analyzed");
}

#[test]
fn p0_g_legacy_snapshot_missing_approval_hash_rejected_on_preview_and_commit() {
    let ws = TempWorkspace::new("p0g-legacy-snapshot");
    let svc = WorkspaceService::open(ws.path(), PathBuf::from("hydro-worker.exe")).unwrap();
    let root = create_base_project(&svc, "P0-G Legacy Snapshot");
    approve_citation(&svc, &root.project_id, "P1 legacy guard citation", "P1");
    let (sid, rev) = create_reimport_session(&svc, &root.project_id, &root.scenario_id);
    let analyzed = analyze_with_mapping(&svc, &sid, rev, water_mapping());

    // Simulate an old-version analysis snapshot that predates approval_citation_hash.
    rewrite_session_snapshot_blob(&ws, &sid, strip_legacy_approval_fields);
    let preview_err = svc
        .preview_import_export(
            &sid,
            &PreviewExportRequest {
                expected_revision: analyzed.revision,
                title: Some("Legacy Snapshot Preview".into()),
            },
        )
        .unwrap_err();
    assert!(
        matches!(preview_err, AppError::Conflict(ref msg) if msg.contains("审批引用") && msg.contains("重新运行体检分析")),
        "legacy snapshot missing approval hash must block preview with re-analysis prompt, got {preview_err:?}"
    );
    let status = svc.get_import_status(&sid).unwrap();
    assert_eq!(status.revision, analyzed.revision);
    assert_eq!(status.status, "analyzed");

    // Re-analyze to produce a modern snapshot, preview it, then simulate the same legacy
    // snapshot during commit; commit must reject instead of silently bypassing.
    let reanalyzed = svc.analyze_import(&sid, analyzed.revision).unwrap();
    let preview = svc
        .preview_import_export(
            &sid,
            &PreviewExportRequest {
                expected_revision: reanalyzed.revision,
                title: Some("Legacy Snapshot Commit".into()),
            },
        )
        .unwrap();
    rewrite_session_snapshot_blob(&ws, &sid, strip_legacy_approval_fields);
    let commit_err = svc
        .commit_import(
            &sid,
            &CommitImportRequest {
                expected_revision: preview.revision,
                preview_token: preview.preview_token,
                project_name: None,
                scenario_name: Some("Legacy Snapshot Child".into()),
                scenario_type: Some("Normal".into()),
                notes: None,
            },
        )
        .unwrap_err();
    assert!(
        matches!(commit_err, AppError::Conflict(ref msg) if msg.contains("审批引用") && msg.contains("重新运行体检分析")),
        "legacy snapshot missing approval hash must block commit with re-analysis prompt, got {commit_err:?}"
    );
    let status = svc.get_import_status(&sid).unwrap();
    assert_eq!(status.status, "previewed");
}

#[test]
fn p0_g_legacy_frozen_payload_missing_or_changed_approval_hash_rejected_on_commit() {
    let ws = TempWorkspace::new("p0g-legacy-frozen");
    let svc = WorkspaceService::open(ws.path(), PathBuf::from("hydro-worker.exe")).unwrap();
    let root = create_base_project(&svc, "P0-G Legacy Frozen");
    approve_citation(&svc, &root.project_id, "P1 legacy frozen citation", "P1");
    let (sid, rev) = create_reimport_session(&svc, &root.project_id, &root.scenario_id);
    let analyzed = analyze_with_mapping(&svc, &sid, rev, water_mapping());
    let preview = svc
        .preview_import_export(
            &sid,
            &PreviewExportRequest {
                expected_revision: analyzed.revision,
                title: Some("Legacy Frozen Payload".into()),
            },
        )
        .unwrap();

    // Old-version frozen payload without approval_citation_hash must be rejected.
    rewrite_preview_payload(&ws, &sid, |value| {
        value
            .as_object_mut()
            .expect("frozen payload must be an object")
            .remove("approval_citation_hash");
    });
    let missing_err = svc
        .commit_import(
            &sid,
            &CommitImportRequest {
                expected_revision: preview.revision,
                preview_token: preview.preview_token.clone(),
                project_name: None,
                scenario_name: Some("Missing Frozen Hash".into()),
                scenario_type: Some("Normal".into()),
                notes: None,
            },
        )
        .unwrap_err();
    assert!(
        matches!(missing_err, AppError::Conflict(ref msg) if msg.contains("审批引用") && msg.contains("重新")),
        "legacy frozen payload missing approval hash must block commit, got {missing_err:?}"
    );

    // A changed frozen approval hash must also be rejected with re-freeze guidance.
    rewrite_preview_payload(&ws, &sid, |value| {
        value["approval_citation_hash"] = serde_json::Value::String("blake3:stale".into());
    });
    let changed_err = svc
        .commit_import(
            &sid,
            &CommitImportRequest {
                expected_revision: preview.revision,
                preview_token: preview.preview_token,
                project_name: None,
                scenario_name: Some("Changed Frozen Hash".into()),
                scenario_type: Some("Normal".into()),
                notes: None,
            },
        )
        .unwrap_err();
    assert!(
        matches!(changed_err, AppError::Conflict(ref msg) if msg.contains("审批引用") && msg.contains("重新生成冻结预览")),
        "changed frozen approval hash must block commit, got {changed_err:?}"
    );
    let status = svc.get_import_status(&sid).unwrap();
    assert_eq!(status.status, "previewed");
}

#[test]
fn p0_g_changed_snapshot_approval_hash_rejected_on_preview() {
    let ws = TempWorkspace::new("p0g-changed-snapshot");
    let svc = WorkspaceService::open(ws.path(), PathBuf::from("hydro-worker.exe")).unwrap();
    let root = create_base_project(&svc, "P0-G Changed Snapshot");
    approve_citation(&svc, &root.project_id, "P1 changed citation", "P1");
    let (sid, rev) = create_reimport_session(&svc, &root.project_id, &root.scenario_id);
    let analyzed = analyze_with_mapping(&svc, &sid, rev, water_mapping());
    rewrite_session_snapshot_blob(&ws, &sid, |value| {
        value["approval_citation_hash"] = serde_json::Value::String("blake3:stale".into());
    });
    let err = svc
        .preview_import_export(
            &sid,
            &PreviewExportRequest {
                expected_revision: analyzed.revision,
                title: Some("Changed Snapshot Hash".into()),
            },
        )
        .unwrap_err();
    assert!(
        matches!(err, AppError::Conflict(ref msg) if msg.contains("审批引用") && msg.contains("重新运行体检分析")),
        "changed snapshot approval hash must block preview, got {err:?}"
    );
}
