//! Focused P0 regression tests for import-session host integration:
//! P0-O mandatory repair preview hash + cumulative preview/apply,
//! P0-A consecutive repair remap identity,
//! P0-B/P0-I mapping rebuild + atomic parent mapping undo,
//! P0-D multi-target / consecutive re-import effective bindings,
//! P0-E supersede scope/type/field/cycle validation,
//! P0-G approval citation set freeze across snapshot/freeze/commit.
#![cfg(windows)]

use hydro_domain::catalog::PipeCatalog;
use hydro_domain::cost::PriceBook;
use hydro_domain::hydrograph::{
    CrsDefinition, DependencyDecision, EngineElementId, FieldMappingConfig, HorizontalCrs,
    ImportMappingConfig, LayerMappingRule, LayerRole, LengthUnit, RepairAction,
};
use hydro_domain::model::ModelKind;
use hydro_domain::patch::{Attribute, ElementSelector, PatchOperation, PatchPlan, ValueChange};
use hydro_domain::rules::ScenarioType;
use hydro_host::application::import_session::{
    AddImportSourceRequest, ApplyRepairsRequest, CommitImportRequest, CreateImportSessionRequest,
    DependencyDecisionInput, ImportIssuesQuery, PreviewExportRequest, PreviewRepairsRequest,
    ReviewDependenciesRequest, SetImportCrsRequest, SetImportMappingRequest,
};
use hydro_host::application::{
    AppError, ProjectMemoryProposalRequest, ProjectMemoryReviewRequest, WorkspaceService,
};
use hydro_host::constraints::{ConstraintField, ObjectType, ProjectConstraint};
use hydro_host::network_binary::decode_geometry_v1;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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
            "hydro-0d2-sess-p0-{name}-{}-{}",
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

fn mapping_without_csv() -> ImportMappingConfig {
    let mut mapping = water_mapping();
    for layer in &mut mapping.layers {
        if layer.layer_name == "water_pipes.csv" {
            layer.role = LayerRole::Ignore;
            layer.system_tag = None;
        }
    }
    mapping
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

fn add_standard_sources(svc: &WorkspaceService, sid: &str, rev: i64) -> i64 {
    let rev = add_source(svc, sid, rev, &fixture("water-network/water_pipes.dxf"));
    let rev = add_source(svc, sid, rev, &fixture("water-network/water_nodes.xlsx"));
    add_source(svc, sid, rev, &fixture("water-network/water_pipes.csv"))
}

fn analyze_with_mapping(
    svc: &WorkspaceService,
    sid: &str,
    rev: i64,
    mapping: ImportMappingConfig,
) -> hydro_host::application::import_session::ImportSessionSummary {
    let mapped = svc
        .set_import_mapping(
            sid,
            &SetImportMappingRequest {
                expected_revision: rev,
                mapping,
            },
        )
        .unwrap();
    let crs = svc
        .set_import_crs(
            sid,
            &SetImportCrsRequest {
                expected_revision: mapped.revision,
                crs: CrsDefinition {
                    horizontal: HorizontalCrs::LocalEngineering,
                    horizontal_unit: LengthUnit::Meters,
                    ..CrsDefinition::default()
                },
            },
        )
        .unwrap();
    svc.analyze_import(sid, crs.revision).unwrap()
}

fn preview_and_commit_new_project(
    svc: &WorkspaceService,
    sid: &str,
    rev: i64,
    project_name: &str,
    scenario_name: &str,
) -> hydro_host::application::import_session::ImportCommitResult {
    let preview = svc
        .preview_import_export(
            sid,
            &PreviewExportRequest {
                expected_revision: rev,
                title: Some(project_name.into()),
            },
        )
        .unwrap();
    svc.commit_import(
        sid,
        &CommitImportRequest {
            expected_revision: preview.revision,
            preview_token: preview.preview_token,
            project_name: Some(project_name.into()),
            scenario_name: Some(scenario_name.into()),
            scenario_type: Some("Normal".into()),
            notes: None,
        },
    )
    .unwrap()
}

fn preview_and_commit_reimport(
    svc: &WorkspaceService,
    sid: &str,
    rev: i64,
    scenario_name: &str,
) -> hydro_host::application::import_session::ImportCommitResult {
    let preview = svc
        .preview_import_export(
            sid,
            &PreviewExportRequest {
                expected_revision: rev,
                title: Some(scenario_name.into()),
            },
        )
        .unwrap();
    svc.commit_import(
        sid,
        &CommitImportRequest {
            expected_revision: preview.revision,
            preview_token: preview.preview_token,
            project_name: None,
            scenario_name: Some(scenario_name.into()),
            scenario_type: Some("Normal".into()),
            notes: None,
        },
    )
    .unwrap()
}

fn create_base_project(
    svc: &WorkspaceService,
    name: &str,
) -> (
    hydro_host::application::import_session::ImportCommitResult,
    String,
) {
    let s = svc
        .create_import_session(&CreateImportSessionRequest {
            project_id: None,
            base_scenario_id: None,
            target_engine: ModelKind::Epanet,
            project_name: Some(name.into()),
        })
        .unwrap();
    let rev = add_standard_sources(svc, &s.session_id, s.revision);
    let analyzed = analyze_with_mapping(svc, &s.session_id, rev, water_mapping());
    let committed =
        preview_and_commit_new_project(svc, &s.session_id, analyzed.revision, name, "Base");
    let project = svc
        .list_projects()
        .unwrap()
        .into_iter()
        .find(|p| p.project_id == committed.project_id)
        .unwrap();
    (committed, project.base_doc_hash)
}

fn create_reimport_session(
    svc: &WorkspaceService,
    project_id: &str,
    base_scenario_id: &str,
    dxf: &Path,
    csv: &Path,
) -> (String, i64) {
    let s = svc
        .create_import_session(&CreateImportSessionRequest {
            project_id: Some(project_id.to_owned()),
            base_scenario_id: Some(base_scenario_id.to_owned()),
            target_engine: ModelKind::Epanet,
            project_name: None,
        })
        .unwrap();
    let rev = add_source(svc, &s.session_id, s.revision, dxf);
    let rev = add_source(
        svc,
        &s.session_id,
        rev,
        &fixture("water-network/water_nodes.xlsx"),
    );
    let rev = add_source(svc, &s.session_id, rev, csv);
    (s.session_id, rev)
}

fn split_actions(svc: &WorkspaceService, sid: &str) -> Vec<RepairAction> {
    let issues = svc
        .list_import_issues(sid, &ImportIssuesQuery::default())
        .unwrap();
    let mut actions = Vec::new();
    for issue in &issues.items {
        for action in &issue.proposed_repairs {
            if let RepairAction::SplitLink {
                link_uid,
                split_node_uid,
                ..
            } = action
            {
                let idx = actions.len();
                let (a, b) = if idx == 0 {
                    ("P1A", "P1B")
                } else {
                    ("P2A", "P2B")
                };
                actions.push(RepairAction::SplitLink {
                    link_uid: link_uid.clone(),
                    split_node_uid: split_node_uid.clone(),
                    new_first_id: EngineElementId::new(a),
                    new_second_id: EngineElementId::new(b),
                });
            }
        }
    }
    actions
}

fn apply_repair(
    svc: &WorkspaceService,
    sid: &str,
    rev: i64,
    action: RepairAction,
) -> hydro_host::application::import_session::ImportSessionSummary {
    let preview = svc
        .preview_import_repairs(
            sid,
            &PreviewRepairsRequest {
                expected_revision: rev,
                actions: vec![action.clone()],
            },
        )
        .unwrap();
    svc.apply_import_repairs(
        sid,
        &ApplyRepairsRequest {
            expected_revision: rev,
            actions: vec![action],
            reason: Some("p0 test repair".into()),
            expected_preview_hash: preview.preview_hash,
        },
    )
    .unwrap()
}

fn patch_diameter_plan(id: &str, value: f64) -> PatchPlan {
    PatchPlan {
        operations: vec![PatchOperation::SetAttribute {
            selector: ElementSelector::ByIds(vec![id.into()]),
            attribute: Attribute::Diameter,
            value: ValueChange::Absolute(value),
        }],
    }
}

#[test]
fn p0_o_expected_preview_hash_required_nonblank_and_rejects_stale_or_wrong() {
    let missing: Result<ApplyRepairsRequest, _> =
        serde_json::from_str(r#"{"expected_revision":1,"actions":[]}"#);
    assert!(missing.is_err(), "missing expected_preview_hash must fail");
    let null: Result<ApplyRepairsRequest, _> = serde_json::from_str(
        r#"{"expected_revision":1,"actions":[],"expected_preview_hash":null}"#,
    );
    assert!(null.is_err(), "null expected_preview_hash must fail");

    let ws = TempWorkspace::new("p0o");
    let svc = WorkspaceService::open(ws.path(), PathBuf::from("hydro-worker.exe")).unwrap();
    let s = svc
        .create_import_session(&CreateImportSessionRequest {
            project_id: None,
            base_scenario_id: None,
            target_engine: ModelKind::Epanet,
            project_name: Some("P0-O".into()),
        })
        .unwrap();
    let rev = add_standard_sources(&svc, &s.session_id, s.revision);
    let analyzed = analyze_with_mapping(&svc, &s.session_id, rev, water_mapping());
    let preview = svc
        .preview_import_repairs(
            &s.session_id,
            &PreviewRepairsRequest {
                expected_revision: analyzed.revision,
                actions: Vec::new(),
            },
        )
        .unwrap();
    let blank = svc.apply_import_repairs(
        &s.session_id,
        &ApplyRepairsRequest {
            expected_revision: analyzed.revision,
            actions: Vec::new(),
            reason: None,
            expected_preview_hash: "   ".into(),
        },
    );
    assert!(matches!(blank, Err(AppError::InvalidInput(_))));
    let wrong = svc.apply_import_repairs(
        &s.session_id,
        &ApplyRepairsRequest {
            expected_revision: analyzed.revision,
            actions: Vec::new(),
            reason: None,
            expected_preview_hash: "blake3:deadbeef".into(),
        },
    );
    assert!(matches!(wrong, Err(AppError::Conflict(_))));
    let applied = svc
        .apply_import_repairs(
            &s.session_id,
            &ApplyRepairsRequest {
                expected_revision: analyzed.revision,
                actions: Vec::new(),
                reason: Some("valid empty repair".into()),
                expected_preview_hash: preview.preview_hash.clone(),
            },
        )
        .unwrap();
    assert!(applied.can_undo);
    let stale = svc.apply_import_repairs(
        &s.session_id,
        &ApplyRepairsRequest {
            expected_revision: analyzed.revision,
            actions: Vec::new(),
            reason: None,
            expected_preview_hash: preview.preview_hash,
        },
    );
    assert!(matches!(stale, Err(AppError::Conflict(_))));
}

#[test]
fn p0_b_p0_i_assign_layer_rebuilds_graph_and_undo_restores_parent_mapping() {
    let ws = TempWorkspace::new("p0bi-ignore");
    let svc = WorkspaceService::open(ws.path(), PathBuf::from("hydro-worker.exe")).unwrap();
    let s = svc
        .create_import_session(&CreateImportSessionRequest {
            project_id: None,
            base_scenario_id: None,
            target_engine: ModelKind::Epanet,
            project_name: Some("P0-B Ignore".into()),
        })
        .unwrap();
    let rev = add_standard_sources(&svc, &s.session_id, s.revision);
    let analyzed = analyze_with_mapping(&svc, &s.session_id, rev, mapping_without_csv());
    let before = decode_geometry_v1(&svc.get_import_geometry(&s.session_id).unwrap()).unwrap();
    assert!(before.meta.link_count >= 3);
    assert!(!before.link_ids.is_empty());

    let ignore_action = RepairAction::AssignLayer {
        layer_name: "WATER_PIPE".into(),
        role: LayerRole::Ignore,
        system_tag: None,
    };
    let preview = svc
        .preview_import_repairs(
            &s.session_id,
            &PreviewRepairsRequest {
                expected_revision: analyzed.revision,
                actions: vec![ignore_action.clone()],
            },
        )
        .unwrap();
    let applied = svc
        .apply_import_repairs(
            &s.session_id,
            &ApplyRepairsRequest {
                expected_revision: analyzed.revision,
                actions: vec![ignore_action],
                reason: Some("ignore pipes".into()),
                expected_preview_hash: preview.preview_hash,
            },
        )
        .unwrap();
    let after_ignore =
        decode_geometry_v1(&svc.get_import_geometry(&s.session_id).unwrap()).unwrap();
    assert_eq!(
        after_ignore.meta.link_count, 0,
        "AssignLayer Ignore must rebuild graph and remove old pipe objects"
    );

    let undone = svc
        .undo_import_repair(&s.session_id, applied.revision)
        .unwrap();
    let after_undo = decode_geometry_v1(&svc.get_import_geometry(&s.session_id).unwrap()).unwrap();
    assert_eq!(after_undo.meta.link_count, before.meta.link_count);
    assert_eq!(after_undo.link_ids, before.link_ids);
    // Export preview re-checks live session mapping hash against the restored parent snapshot:
    // a stale mapping would surface as Conflict (config hash mismatch), while restored parent
    // mapping either exports or stops at unresolved blocking diagnostics.
    let restored_preview = svc.preview_import_export(
        &s.session_id,
        &PreviewExportRequest {
            expected_revision: undone.revision,
            title: Some("Restored Parent".into()),
        },
    );
    assert!(
        !matches!(restored_preview, Err(AppError::Conflict(_))),
        "undo must restore parent mapping config hash, got {restored_preview:?}"
    );
}

#[test]
fn p0_b_mapping_change_preserves_prior_repaired_content() {
    let ws = TempWorkspace::new("p0b-preserve");
    let svc = WorkspaceService::open(ws.path(), PathBuf::from("hydro-worker.exe")).unwrap();
    let s = svc
        .create_import_session(&CreateImportSessionRequest {
            project_id: None,
            base_scenario_id: None,
            target_engine: ModelKind::Epanet,
            project_name: Some("P0-B Preserve".into()),
        })
        .unwrap();
    let rev = add_standard_sources(&svc, &s.session_id, s.revision);
    let analyzed = analyze_with_mapping(&svc, &s.session_id, rev, mapping_without_csv());
    let issues = svc
        .list_import_issues(&s.session_id, &ImportIssuesQuery::default())
        .unwrap();
    let target_uid = issues
        .items
        .iter()
        .find(|iss| !iss.object_uids.is_empty())
        .map(|iss| iss.object_uids[0].clone())
        .expect("fixture must expose at least one issue with an object UID");
    let repaired = apply_repair(
        &svc,
        &s.session_id,
        analyzed.revision,
        RepairAction::RenameObject {
            target_uid,
            new_engine_id: EngineElementId::new("RENAMED_REPAIR"),
        },
    );
    let before = decode_geometry_v1(&svc.get_import_geometry(&s.session_id).unwrap()).unwrap();
    assert!(
        before
            .node_ids
            .iter()
            .chain(before.link_ids.iter())
            .any(|id| id == "RENAMED_REPAIR")
    );

    let mapped = apply_repair(
        &svc,
        &s.session_id,
        repaired.revision,
        RepairAction::AssignLayer {
            layer_name: "WATER_LABEL".into(),
            role: LayerRole::Ignore,
            system_tag: None,
        },
    );
    let after_mapping =
        decode_geometry_v1(&svc.get_import_geometry(&s.session_id).unwrap()).unwrap();
    assert!(
        after_mapping
            .node_ids
            .iter()
            .chain(after_mapping.link_ids.iter())
            .any(|id| id == "RENAMED_REPAIR"),
        "mapping rebuild must preserve prior repaired object rename"
    );

    let undone = svc
        .undo_import_repair(&s.session_id, mapped.revision)
        .unwrap();
    let after_undo = decode_geometry_v1(&svc.get_import_geometry(&s.session_id).unwrap()).unwrap();
    assert!(
        after_undo
            .node_ids
            .iter()
            .chain(after_undo.link_ids.iter())
            .any(|id| id == "RENAMED_REPAIR"),
        "undo must restore parent snapshot that still contains the earlier repair"
    );
    assert!(undone.can_undo);
}

fn write_modified_csv(ws: &TempWorkspace, name: &str) -> PathBuf {
    let orig = fs::read_to_string(fixture("water-network/water_pipes.csv")).unwrap();
    let updated = orig.replace("内径300", "内径400").replace("104.4", "115.0");
    let path = ws.path().join(name);
    fs::write(&path, updated).unwrap();
    path
}

fn create_project_with_constraint(
    svc: &WorkspaceService,
    name: &str,
    constraint_id: &str,
) -> (
    hydro_host::application::import_session::ImportCommitResult,
    String,
) {
    let (root, base_doc_hash) = create_base_project(svc, name);
    svc.confirm_constraint(
        &root.project_id,
        ProjectConstraint {
            constraint_id: constraint_id.into(),
            project_id: root.project_id.clone(),
            model_version: base_doc_hash.clone(),
            scenario_ids: vec![root.scenario_id.clone()],
            object_type: ObjectType::Link,
            object_ids: vec!["P1".into()],
            fields: vec![ConstraintField::Diameter],
            expires_at: 4_102_444_800,
        },
    )
    .unwrap();
    (root, base_doc_hash)
}

fn find_impact_id(svc: &WorkspaceService, sid: &str, dependency_id: &str) -> String {
    svc.list_import_remaps(sid)
        .unwrap()
        .dependency_impacts
        .into_iter()
        .find(|imp| imp.dependency_id == dependency_id)
        .unwrap_or_else(|| panic!("missing dependency impact for {dependency_id}"))
        .impact_id
}

fn try_supersede_decision(
    svc: &WorkspaceService,
    sid: &str,
    rev: i64,
    dependency_id: &str,
    replacement_id: &str,
) -> Result<hydro_host::application::import_session::ImportSessionSummary, AppError> {
    let impact_id = find_impact_id(svc, sid, dependency_id);
    svc.review_import_dependencies(
        sid,
        &ReviewDependenciesRequest {
            expected_revision: rev,
            decisions: vec![DependencyDecisionInput {
                impact_id,
                decision: DependencyDecision::CreateSupersededConstraint,
                note: Some("try supersede".into()),
                replacement_constraint_id: Some(replacement_id.into()),
            }],
        },
    )
}

#[test]
fn p0_e_supersede_validation_rejects_scope_type_field_expired_and_cycle() {
    // 1. Valid replacement succeeds.
    {
        let ws = TempWorkspace::new("p0e-valid");
        let svc = WorkspaceService::open(ws.path(), PathBuf::from("hydro-worker.exe")).unwrap();
        let (root, base_doc_hash) = create_project_with_constraint(&svc, "E Valid", "hc-old");
        svc.confirm_constraint(
            &root.project_id,
            ProjectConstraint {
                constraint_id: "hc-rep".into(),
                project_id: root.project_id.clone(),
                model_version: base_doc_hash.clone(),
                scenario_ids: vec![root.scenario_id.clone()],
                object_type: ObjectType::Link,
                object_ids: vec!["P1".into()],
                fields: vec![ConstraintField::Diameter],
                expires_at: 4_102_444_800,
            },
        )
        .unwrap();
        let csv = write_modified_csv(&ws, "valid.csv");
        let (sid, rev) = create_reimport_session(
            &svc,
            &root.project_id,
            &root.scenario_id,
            &fixture("water-network/water_pipes.dxf"),
            &csv,
        );
        let analyzed = analyze_with_mapping(&svc, &sid, rev, water_mapping());
        assert!(try_supersede_decision(&svc, &sid, analyzed.revision, "hc-old", "hc-rep").is_ok());
    }

    // 2. Field mismatch rejected.
    {
        let ws = TempWorkspace::new("p0e-field");
        let svc = WorkspaceService::open(ws.path(), PathBuf::from("hydro-worker.exe")).unwrap();
        let (root, base_doc_hash) = create_project_with_constraint(&svc, "E Field", "hc-old");
        svc.confirm_constraint(
            &root.project_id,
            ProjectConstraint {
                constraint_id: "hc-rep".into(),
                project_id: root.project_id.clone(),
                model_version: base_doc_hash.clone(),
                scenario_ids: vec![root.scenario_id.clone()],
                object_type: ObjectType::Link,
                object_ids: vec!["P1".into()],
                fields: vec![ConstraintField::Roughness],
                expires_at: 4_102_444_800,
            },
        )
        .unwrap();
        let csv = write_modified_csv(&ws, "field.csv");
        let (sid, rev) = create_reimport_session(
            &svc,
            &root.project_id,
            &root.scenario_id,
            &fixture("water-network/water_pipes.dxf"),
            &csv,
        );
        let analyzed = analyze_with_mapping(&svc, &sid, rev, water_mapping());
        let err =
            try_supersede_decision(&svc, &sid, analyzed.revision, "hc-old", "hc-rep").unwrap_err();
        assert!(
            matches!(err, AppError::ValidationBlocked(ref msg) if msg.contains("字段")),
            "field mismatch must be rejected, got {err:?}"
        );
    }

    // 3. Object type mismatch rejected.
    {
        let ws = TempWorkspace::new("p0e-type");
        let svc = WorkspaceService::open(ws.path(), PathBuf::from("hydro-worker.exe")).unwrap();
        let (root, base_doc_hash) = create_project_with_constraint(&svc, "E Type", "hc-old");
        svc.confirm_constraint(
            &root.project_id,
            ProjectConstraint {
                constraint_id: "hc-rep".into(),
                project_id: root.project_id.clone(),
                model_version: base_doc_hash.clone(),
                scenario_ids: vec![root.scenario_id.clone()],
                object_type: ObjectType::Junction,
                object_ids: vec!["P1".into()],
                fields: vec![ConstraintField::Diameter],
                expires_at: 4_102_444_800,
            },
        )
        .unwrap();
        let csv = write_modified_csv(&ws, "type.csv");
        let (sid, rev) = create_reimport_session(
            &svc,
            &root.project_id,
            &root.scenario_id,
            &fixture("water-network/water_pipes.dxf"),
            &csv,
        );
        let analyzed = analyze_with_mapping(&svc, &sid, rev, water_mapping());
        let err =
            try_supersede_decision(&svc, &sid, analyzed.revision, "hc-old", "hc-rep").unwrap_err();
        assert!(
            matches!(err, AppError::ValidationBlocked(ref msg) if msg.contains("类型")),
            "type mismatch must be rejected, got {err:?}"
        );
    }

    // 4. Sibling-scenario replacement rejected because it does not cover the target ancestry.
    {
        let ws = TempWorkspace::new("p0e-scope");
        let svc = WorkspaceService::open(ws.path(), PathBuf::from("hydro-worker.exe")).unwrap();
        let (root, base_doc_hash) = create_project_with_constraint(&svc, "E Scope", "hc-old");
        let catalog = PipeCatalog::default();
        let price_book = PriceBook::sample_reference();
        let plan_p3 = patch_diameter_plan("P3", 250.0);
        let preview_p3 = svc
            .preview_scenario_patch(&root.scenario_id, &plan_p3, &catalog, None, &price_book)
            .expect("unconstrained P3 patch must preview cleanly");
        let sibling = svc
            .branch_scenario(
                &root.scenario_id,
                "Sibling",
                ScenarioType::Normal,
                &plan_p3,
                &preview_p3.preview,
                &catalog,
                "sibling scenario",
            )
            .unwrap();
        svc.confirm_constraint(
            &root.project_id,
            ProjectConstraint {
                constraint_id: "hc-rep".into(),
                project_id: root.project_id.clone(),
                model_version: base_doc_hash.clone(),
                scenario_ids: vec![sibling.scenario_id.clone()],
                object_type: ObjectType::Link,
                object_ids: vec!["P1".into()],
                fields: vec![ConstraintField::Diameter],
                expires_at: 4_102_444_800,
            },
        )
        .unwrap();
        let csv = write_modified_csv(&ws, "scope.csv");
        let (sid, rev) = create_reimport_session(
            &svc,
            &root.project_id,
            &root.scenario_id,
            &fixture("water-network/water_pipes.dxf"),
            &csv,
        );
        let analyzed = analyze_with_mapping(&svc, &sid, rev, water_mapping());
        let err =
            try_supersede_decision(&svc, &sid, analyzed.revision, "hc-old", "hc-rep").unwrap_err();
        assert!(
            matches!(err, AppError::ValidationBlocked(ref msg) if msg.contains("范围")),
            "sibling scenario replacement must be rejected, got {err:?}"
        );
    }

    // 5. Expired replacement rejected.
    {
        let ws = TempWorkspace::new("p0e-expired");
        let svc = WorkspaceService::open(ws.path(), PathBuf::from("hydro-worker.exe")).unwrap();
        let (root, base_doc_hash) = create_project_with_constraint(&svc, "E Expired", "hc-old");
        let soon = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
            + 1;
        svc.confirm_constraint(
            &root.project_id,
            ProjectConstraint {
                constraint_id: "hc-rep".into(),
                project_id: root.project_id.clone(),
                model_version: base_doc_hash.clone(),
                scenario_ids: vec![root.scenario_id.clone()],
                object_type: ObjectType::Link,
                object_ids: vec!["P1".into()],
                fields: vec![ConstraintField::Diameter],
                expires_at: soon,
            },
        )
        .unwrap();
        let csv = write_modified_csv(&ws, "expired.csv");
        let (sid, rev) = create_reimport_session(
            &svc,
            &root.project_id,
            &root.scenario_id,
            &fixture("water-network/water_pipes.dxf"),
            &csv,
        );
        let analyzed = analyze_with_mapping(&svc, &sid, rev, water_mapping());
        std::thread::sleep(Duration::from_secs(2));
        let err =
            try_supersede_decision(&svc, &sid, analyzed.revision, "hc-old", "hc-rep").unwrap_err();
        assert!(
            matches!(err, AppError::ValidationBlocked(ref msg) if msg.contains("过期")),
            "expired replacement must be rejected, got {err:?}"
        );
    }

    // 6. Cyclic supersede chain rejected across sessions.
    {
        let ws = TempWorkspace::new("p0e-cycle");
        let svc = WorkspaceService::open(ws.path(), PathBuf::from("hydro-worker.exe")).unwrap();
        let (root, base_doc_hash) = create_project_with_constraint(&svc, "E Cycle", "hc-a");
        svc.confirm_constraint(
            &root.project_id,
            ProjectConstraint {
                constraint_id: "hc-b".into(),
                project_id: root.project_id.clone(),
                model_version: base_doc_hash.clone(),
                scenario_ids: vec![root.scenario_id.clone()],
                object_type: ObjectType::Link,
                object_ids: vec!["P1".into()],
                fields: vec![ConstraintField::Diameter],
                expires_at: 4_102_444_800,
            },
        )
        .unwrap();
        let csv = write_modified_csv(&ws, "cycle.csv");
        let (sid1, rev1) = create_reimport_session(
            &svc,
            &root.project_id,
            &root.scenario_id,
            &fixture("water-network/water_pipes.dxf"),
            &csv,
        );
        let an1 = analyze_with_mapping(&svc, &sid1, rev1, water_mapping());
        try_supersede_decision(&svc, &sid1, an1.revision, "hc-a", "hc-b").unwrap();
        let (sid2, rev2) = create_reimport_session(
            &svc,
            &root.project_id,
            &root.scenario_id,
            &fixture("water-network/water_pipes.dxf"),
            &csv,
        );
        let an2 = analyze_with_mapping(&svc, &sid2, rev2, water_mapping());
        let err = try_supersede_decision(&svc, &sid2, an2.revision, "hc-b", "hc-a").unwrap_err();
        assert!(
            matches!(err, AppError::ValidationBlocked(ref msg) if msg.contains("循环")),
            "cyclic supersede chain must be rejected, got {err:?}"
        );
    }
}

#[test]
fn p0_g_approval_citation_freeze_blocks_post_analysis_changes() {
    let ws = TempWorkspace::new("p0g-freeze");
    let svc = WorkspaceService::open(ws.path(), PathBuf::from("hydro-worker.exe")).unwrap();
    let (root, _) = create_base_project(&svc, "P0-G Freeze");
    let propose_citation = |content: &str, object_id: &str| {
        let proposed = svc
            .propose_project_memory(
                &root.project_id,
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
            &root.project_id,
            &proposed.memory_id,
            &ProjectMemoryReviewRequest {
                decision: "approve".into(),
                reviewer_note: Some("approved citation".into()),
                scope: None,
            },
        )
        .unwrap();
    };
    propose_citation("P1 citation frozen at analysis", "P1");

    let (sid, rev) = create_reimport_session(
        &svc,
        &root.project_id,
        &root.scenario_id,
        &fixture("water-network/water_pipes.dxf"),
        &fixture("water-network/water_pipes.csv"),
    );
    let analyzed = analyze_with_mapping(&svc, &sid, rev, water_mapping());
    let preview = svc
        .preview_import_export(
            &sid,
            &PreviewExportRequest {
                expected_revision: analyzed.revision,
                title: Some("Frozen Approval".into()),
            },
        )
        .unwrap();

    // Approve a new citation AFTER analysis/export-preview; old frozen credential must be rejected.
    propose_citation("P2 citation approved after analysis", "P2");
    let stale_commit = svc.commit_import(
        &sid,
        &CommitImportRequest {
            expected_revision: preview.revision,
            preview_token: preview.preview_token.clone(),
            project_name: None,
            scenario_name: Some("Should Fail".into()),
            scenario_type: Some("Normal".into()),
            notes: None,
        },
    );
    assert!(
        matches!(stale_commit, Err(AppError::Conflict(ref msg)) if msg.contains("审批引用")),
        "approval set change after freeze must block commit, got {stale_commit:?}"
    );

    // Re-analysis captures the full updated approval set; then preview + commit succeed.
    let reanalyzed = svc.analyze_import(&sid, preview.revision).unwrap();
    let preview2 = svc
        .preview_import_export(
            &sid,
            &PreviewExportRequest {
                expected_revision: reanalyzed.revision,
                title: Some("Frozen Approval v2".into()),
            },
        )
        .unwrap();
    let committed = svc
        .commit_import(
            &sid,
            &CommitImportRequest {
                expected_revision: preview2.revision,
                preview_token: preview2.preview_token,
                project_name: None,
                scenario_name: Some("Frozen Child".into()),
                scenario_type: Some("Normal".into()),
                notes: None,
            },
        )
        .unwrap();
    assert_eq!(committed.project_id, root.project_id);
    assert_ne!(committed.scenario_id, root.scenario_id);
}

#[test]
fn p0_a_p0_d_consecutive_splits_merge_targets_and_consecutive_reimport_uses_effective_bindings() {
    let ws = TempWorkspace::new("p0ad-splits");
    let svc = WorkspaceService::open(ws.path(), PathBuf::from("hydro-worker.exe")).unwrap();
    let (root, base_doc_hash) = create_base_project(&svc, "P0-AD Multi Target");
    for constraint_id in ["hc-multi-a", "hc-multi-b"] {
        svc.confirm_constraint(
            &root.project_id,
            ProjectConstraint {
                constraint_id: constraint_id.into(),
                project_id: root.project_id.clone(),
                model_version: base_doc_hash.clone(),
                scenario_ids: vec![root.scenario_id.clone()],
                object_type: ObjectType::Link,
                object_ids: vec!["P1".into(), "P2".into()],
                fields: vec![ConstraintField::Diameter],
                expires_at: 4_102_444_800,
            },
        )
        .unwrap();
    }

    // Modified DXF with intermediate nodes on P1 (50,15) and P2 (150,25).
    let orig_dxf = fs::read_to_string(fixture("water-network/water_pipes.dxf")).unwrap();
    let entities_end_pos = orig_dxf.rfind("0\nENDSEC").unwrap();
    let mut final_dxf = String::with_capacity(orig_dxf.len() + 160);
    final_dxf.push_str(&orig_dxf[..entities_end_pos]);
    final_dxf.push_str("0\nPOINT\n5\n199\n8\nWATER_NODE\n10\n50.0\n20\n15.0\n30\n12.0\n");
    final_dxf.push_str("0\nPOINT\n5\n198\n8\nWATER_NODE\n10\n150.0\n20\n25.0\n30\n11.0\n");
    final_dxf.push_str(&orig_dxf[entities_end_pos..]);
    let split_dxf = ws.path().join("water_pipes_two_splits.dxf");
    fs::write(&split_dxf, final_dxf).unwrap();
    let csv = fixture("water-network/water_pipes.csv");

    let (sid, rev) =
        create_reimport_session(&svc, &root.project_id, &root.scenario_id, &split_dxf, &csv);
    let analyzed = analyze_with_mapping(&svc, &sid, rev, water_mapping());
    let actions = split_actions(&svc, &sid);
    assert!(
        actions.len() >= 2,
        "two intermediate nodes must emit two SplitLink proposals, got {}",
        actions.len()
    );
    let first = actions[0].clone();
    let second = actions[1].clone();

    let first_preview = svc
        .preview_import_repairs(
            &sid,
            &PreviewRepairsRequest {
                expected_revision: analyzed.revision,
                actions: vec![first.clone()],
            },
        )
        .unwrap();
    let first_split_remaps: Vec<_> = first_preview
        .remaps
        .iter()
        .filter(|r| r.kind == hydro_domain::hydrograph::RemapKind::Split)
        .collect();
    assert_eq!(first_split_remaps.len(), 1);
    let first_remap_id = first_split_remaps[0].remap_id.clone();
    let first_old = first_split_remaps[0].old_engine_ids[0].clone();
    let first_after = svc
        .apply_import_repairs(
            &sid,
            &ApplyRepairsRequest {
                expected_revision: analyzed.revision,
                actions: vec![first.clone()],
                reason: Some("split batch 1".into()),
                expected_preview_hash: first_preview.preview_hash,
            },
        )
        .unwrap();

    let second_preview = svc
        .preview_import_repairs(
            &sid,
            &PreviewRepairsRequest {
                expected_revision: first_after.revision,
                actions: vec![second.clone()],
            },
        )
        .unwrap();
    let split_remaps: Vec<_> = second_preview
        .remaps
        .iter()
        .filter(|r| r.kind == hydro_domain::hydrograph::RemapKind::Split)
        .collect();
    assert_eq!(
        split_remaps.len(),
        2,
        "preview must expose cumulative split lineage across consecutive batches"
    );
    assert_ne!(
        split_remaps[0].remap_id.as_str(),
        split_remaps[1].remap_id.as_str(),
        "consecutive repair batches must have distinct remap IDs"
    );
    assert_eq!(split_remaps[0].remap_id, first_remap_id);
    assert_eq!(split_remaps[0].old_engine_ids[0], first_old);
    for imp in second_preview
        .dependency_impacts
        .iter()
        .filter(|imp| imp.dependency_id == "hc-multi-a")
    {
        let remap = split_remaps
            .iter()
            .find(|r| r.remap_id == imp.remap_id)
            .expect("impact remap_id must resolve to a cumulative remap");
        let remap_old: Vec<String> = remap
            .old_engine_ids
            .iter()
            .map(|id| id.as_str().to_owned())
            .collect();
        let remap_new: Vec<String> = remap
            .new_engine_ids
            .iter()
            .map(|id| id.as_str().to_owned())
            .collect();
        assert_eq!(imp.affected_old_ids, remap_old);
        assert_eq!(imp.affected_new_ids, remap_new);
    }

    let second_after = svc
        .apply_import_repairs(
            &sid,
            &ApplyRepairsRequest {
                expected_revision: first_after.revision,
                actions: vec![second],
                reason: Some("split batch 2".into()),
                expected_preview_hash: second_preview.preview_hash,
            },
        )
        .unwrap();

    // Verify persisted impact rows still map each remap ID to the exact original/target IDs.
    let remap_view = svc.list_import_remaps(&sid).unwrap();
    let split_db_remaps: Vec<_> = remap_view
        .remaps
        .iter()
        .filter(|r| r.kind == hydro_domain::hydrograph::RemapKind::Split)
        .collect();
    assert_eq!(split_db_remaps.len(), 2);
    for imp in remap_view
        .dependency_impacts
        .iter()
        .filter(|imp| imp.dependency_id == "hc-multi-a")
    {
        let remap = split_db_remaps
            .iter()
            .find(|r| r.remap_id == imp.remap_id)
            .expect("persisted impact must point at its own split remap");
        let remap_old: Vec<String> = remap
            .old_engine_ids
            .iter()
            .map(|id| id.as_str().to_owned())
            .collect();
        let remap_new: Vec<String> = remap
            .new_engine_ids
            .iter()
            .map(|id| id.as_str().to_owned())
            .collect();
        assert_eq!(imp.affected_old_ids, remap_old);
        assert_eq!(imp.affected_new_ids, remap_new);
    }
    let blocking_impacts: Vec<_> = remap_view
        .dependency_impacts
        .iter()
        .filter(|imp| {
            (imp.dependency_id == "hc-multi-a" || imp.dependency_id == "hc-multi-b")
                && imp.blocking_commit
        })
        .cloned()
        .collect();
    assert_eq!(
        blocking_impacts.len(),
        4,
        "each of two constraints must have one blocking impact per split remap"
    );
    let decisions: Vec<DependencyDecisionInput> = blocking_impacts
        .iter()
        .map(|imp| DependencyDecisionInput {
            impact_id: imp.impact_id.clone(),
            decision: DependencyDecision::CarryForwardToNewTargets,
            note: Some("carry forward merged targets".into()),
            replacement_constraint_id: None,
        })
        .collect();
    let reviewed = svc
        .review_import_dependencies(
            &sid,
            &ReviewDependenciesRequest {
                expected_revision: second_after.revision,
                decisions,
            },
        )
        .unwrap();
    let child = preview_and_commit_reimport(&svc, &sid, reviewed.revision, "Split Child");

    let catalog = PipeCatalog::default();
    let price_book = PriceBook::sample_reference();
    for protected in ["P1A", "P1B", "P2A", "P2B"] {
        let plan = patch_diameter_plan(protected, 400.0);
        let blocked =
            svc.preview_scenario_patch(&child.scenario_id, &plan, &catalog, None, &price_book);
        assert!(
            matches!(blocked, Err(AppError::ValidationBlocked(_))),
            "multi-target constraint must block diameter edit on {protected}, got {blocked:?}"
        );
    }

    // Consecutive re-import: start from the child's effective bindings (P1A/P1B/P2A/P2B),
    // not the original constraint.object_ids (P1/P2).
    let (sid2, rev2) =
        create_reimport_session(&svc, &root.project_id, &child.scenario_id, &split_dxf, &csv);
    let analyzed2 = analyze_with_mapping(&svc, &sid2, rev2, water_mapping());
    let actions2 = split_actions(&svc, &sid2);
    assert!(actions2.len() >= 2);
    let mut cur_rev = analyzed2.revision;
    for action in actions2.into_iter().take(2) {
        let applied = apply_repair(&svc, &sid2, cur_rev, action);
        cur_rev = applied.revision;
    }
    let remaps2 = svc.list_import_remaps(&sid2).unwrap();
    let blocking2: Vec<_> = remaps2
        .dependency_impacts
        .iter()
        .filter(|imp| {
            (imp.dependency_id == "hc-multi-a" || imp.dependency_id == "hc-multi-b")
                && imp.blocking_commit
        })
        .cloned()
        .collect();
    assert!(
        !blocking2.is_empty(),
        "effective bindings must produce impacts for the split target IDs"
    );
    let split_target_ids = ["P1A", "P1B", "P2A", "P2B"];
    for imp in &blocking2 {
        assert!(
            imp.affected_old_ids
                .iter()
                .all(|id| split_target_ids.contains(&id.as_str())),
            "consecutive re-import impacts must target effective split IDs, got {imp:?}"
        );
    }
    let decisions2: Vec<DependencyDecisionInput> = blocking2
        .iter()
        .map(|imp| DependencyDecisionInput {
            impact_id: imp.impact_id.clone(),
            decision: DependencyDecision::CarryForwardToNewTargets,
            note: Some("carry effective split targets".into()),
            replacement_constraint_id: None,
        })
        .collect();
    let reviewed2 = svc
        .review_import_dependencies(
            &sid2,
            &ReviewDependenciesRequest {
                expected_revision: cur_rev,
                decisions: decisions2,
            },
        )
        .unwrap();
    let grandchild =
        preview_and_commit_reimport(&svc, &sid2, reviewed2.revision, "Split Grandchild");
    let grandchild_blocked = svc.preview_scenario_patch(
        &grandchild.scenario_id,
        &patch_diameter_plan("P1A", 400.0),
        &catalog,
        None,
        &price_book,
    );
    assert!(matches!(
        grandchild_blocked,
        Err(AppError::ValidationBlocked(_))
    ));

    // branch_scenario from the grandchild must create a child scenario that still inherits
    // the effective constraint binding through its ancestry.
    let plan_p3 = patch_diameter_plan("P3", 250.0);
    let preview_p3 = svc
        .preview_scenario_patch(
            &grandchild.scenario_id,
            &plan_p3,
            &catalog,
            None,
            &price_book,
        )
        .expect("P3 is not protected and must preview cleanly");
    let branched = svc
        .branch_scenario(
            &grandchild.scenario_id,
            "Grandchild Branch",
            ScenarioType::Normal,
            &plan_p3,
            &preview_p3.preview,
            &catalog,
            "branch from grandchild",
        )
        .unwrap();
    assert_eq!(
        branched.parent_id.as_deref(),
        Some(grandchild.scenario_id.as_str())
    );
    let branched_blocked = svc.preview_scenario_patch(
        &branched.scenario_id,
        &patch_diameter_plan("P1A", 400.0),
        &catalog,
        None,
        &price_book,
    );
    assert!(
        matches!(branched_blocked, Err(AppError::ValidationBlocked(_))),
        "branched child of grandchild must inherit effective re-import bindings, got {branched_blocked:?}"
    );
}
