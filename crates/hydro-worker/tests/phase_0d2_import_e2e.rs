//! Phase 0D2 Re-Import, Object Remapping, Hard-Constraint Invalidation & Cache Layering E2E:
//! - Initial water network import -> register project hard constraint on P1
//! - Re-import modified network with P1 split/renamed/reused -> verify dependency impact blocks
//!   export preview & commit until engineer explicitly confirms decision
//! - Verify constraint revision change invalidates frozen preview token (`0D2-P0-15`)
//! - Verify committed child scenario preserves `projects.base_doc_hash` immutability and solves cleanly.
#![cfg(windows)]

use hydro_domain::catalog::PipeCatalog;
use hydro_domain::cost::PriceBook;
use hydro_domain::facts::ExecutionStatus;
use hydro_domain::hydrograph::{
    CrsDefinition, DependencyDecision, DependencyKind, EngineElementId, FieldMappingConfig,
    HorizontalCrs, ImportMappingConfig, LayerMappingRule, LayerRole, LengthUnit, RepairAction,
};
use hydro_domain::model::ModelKind;
use hydro_domain::patch::{Attribute, ElementSelector, PatchOperation, PatchPlan, ValueChange};
use hydro_domain::rules::{RuleSet, ScenarioType};
use hydro_host::application::import_session::{
    AddImportSourceRequest, ApplyRepairsRequest, CommitImportRequest, CreateImportSessionRequest,
    DependencyDecisionInput, PreviewExportRequest, PreviewRepairsRequest,
    ReviewDependenciesRequest, SetImportCrsRequest, SetImportMappingRequest,
};
use hydro_host::application::{
    AppError, ProjectMemoryProposalRequest, ProjectMemoryReviewRequest, ReportExportOptions,
    RunOptions, WorkspaceService,
};
use hydro_host::constraints::{ConstraintField, ObjectType, ProjectConstraint};
use hydro_host::optimizer::{OptimizationBudget, OptimizationRequest};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

fn worker_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_hydro-worker"))
}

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
        let dir = worker_exe().parent().unwrap().join(format!(
            "e2e-0d2-reimp-{name}-{}-{}",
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

#[test]
fn reimport_with_hard_constraint_blocks_until_reviewed_and_preserves_base_hash() {
    let ws = TempWorkspace::new("reimport");
    let svc = WorkspaceService::open(ws.path(), worker_exe()).unwrap();

    // Step 1: Initial water import -> creates project + root scenario
    let s0 = svc
        .create_import_session(&CreateImportSessionRequest {
            project_id: None,
            base_scenario_id: None,
            target_engine: ModelKind::Epanet,
            project_name: Some("Reimport Constraint Test".into()),
        })
        .unwrap();
    let a1 = svc
        .add_import_source(
            &s0.session_id,
            &AddImportSourceRequest {
                expected_revision: s0.revision,
                path: fixture("water-network/water_pipes.dxf")
                    .to_string_lossy()
                    .into_owned(),
                kind_hint: None,
            },
        )
        .unwrap();
    let a2 = svc
        .add_import_source(
            &s0.session_id,
            &AddImportSourceRequest {
                expected_revision: a1.session.revision,
                path: fixture("water-network/water_nodes.xlsx")
                    .to_string_lossy()
                    .into_owned(),
                kind_hint: None,
            },
        )
        .unwrap();
    let a3 = svc
        .add_import_source(
            &s0.session_id,
            &AddImportSourceRequest {
                expected_revision: a2.session.revision,
                path: fixture("water-network/water_pipes.csv")
                    .to_string_lossy()
                    .into_owned(),
                kind_hint: None,
            },
        )
        .unwrap();
    let m0 = svc
        .set_import_mapping(
            &s0.session_id,
            &SetImportMappingRequest {
                expected_revision: a3.session.revision,
                mapping: water_mapping(),
            },
        )
        .unwrap();
    let c0 = svc
        .set_import_crs(
            &s0.session_id,
            &SetImportCrsRequest {
                expected_revision: m0.revision,
                crs: CrsDefinition {
                    horizontal: HorizontalCrs::LocalEngineering,
                    horizontal_unit: LengthUnit::Meters,
                    ..CrsDefinition::default()
                },
            },
        )
        .unwrap();
    let an0 = svc.analyze_import(&s0.session_id, c0.revision).unwrap();
    let pv0 = svc
        .preview_import_export(
            &s0.session_id,
            &PreviewExportRequest {
                expected_revision: an0.revision,
                title: Some("Initial Root".into()),
            },
        )
        .unwrap();
    let root_commit = svc
        .commit_import(
            &s0.session_id,
            &CommitImportRequest {
                expected_revision: pv0.revision,
                preview_token: pv0.preview_token,
                project_name: Some("Reimport Constraint Test".into()),
                scenario_name: Some("初始底图".into()),
                scenario_type: Some("Normal".into()),
                notes: None,
            },
        )
        .unwrap();
    let orig_base_doc_hash = svc
        .list_projects()
        .unwrap()
        .into_iter()
        .find(|p| p.project_id == root_commit.project_id)
        .unwrap()
        .base_doc_hash;

    // Step 2: Confirm a hard constraint on P1 (lock diameter) + approve a REAL project memory citation on P1 (`P0-G`)
    let constraint = ProjectConstraint {
        constraint_id: "hc-p1-nodown".into(),
        project_id: root_commit.project_id.clone(),
        model_version: orig_base_doc_hash.clone(),
        scenario_ids: vec![root_commit.scenario_id.clone()],
        object_type: ObjectType::Link,
        object_ids: vec!["P1".into()],
        fields: vec![ConstraintField::Diameter],
        expires_at: 4_102_444_800, // 2100-01-01
    };
    svc.confirm_constraint(&root_commit.project_id, constraint)
        .unwrap();

    let proposed_mem = svc
        .propose_project_memory(
            &root_commit.project_id,
            &ProjectMemoryProposalRequest {
                item_type: Some("annotation".into()),
                content: "P1 主干管按 GB 50013-2018 第 7.1.3 条校核流速与管径".into(),
                source_ref: None,
                scope: Some(serde_json::json!({
                    "object_ids": ["P1"],
                    "rule_id": "water.pipe_max_velocity",
                    "standard": "GB 50013-2018",
                    "clause": "7.1.3"
                })),
                scope_json: None,
                proposed_by: Some("design_lead".into()),
            },
        )
        .unwrap();
    let approved_mem = svc
        .review_project_memory(
            &root_commit.project_id,
            &proposed_mem.memory_id,
            &ProjectMemoryReviewRequest {
                decision: "approve".into(),
                reviewer_note: Some("审批通过作为基准工况引文依据".into()),
                scope: None,
            },
        )
        .unwrap();
    assert_eq!(approved_mem.item.status, "approved");

    // Step 3: Create modified CSV where P1 diameter/length ACTUALLY changed (fixes Codex gap #1)
    let mod_csv = ws.path().join("water_pipes.csv");
    let orig_csv = fs::read_to_string(fixture("water-network/water_pipes.csv")).unwrap();
    assert_eq!(orig_csv.matches("内径300").count(), 1);
    assert_eq!(orig_csv.matches("104.4").count(), 1);
    let updated_csv = orig_csv
        .replace("内径300", "内径400")
        .replace("104.4", "115.0");
    assert_ne!(
        updated_csv, orig_csv,
        "re-import CSV mutation MUST actually change P1 diameter and length"
    );
    assert!(updated_csv.contains("内径400"));
    assert!(!updated_csv.contains("内径300"));
    assert!(updated_csv.contains("115.0"));
    assert!(!updated_csv.contains("104.4"));
    let updated_p1_line = updated_csv
        .lines()
        .find(|line| line.trim_start_matches('\u{feff}').starts_with("P1,"))
        .expect("updated CSV must keep the P1 pipe row");
    assert!(
        updated_p1_line.contains(",内径400,115.0,"),
        "P1 row must carry the new diameter 400 and length 115.0, got: {updated_p1_line}"
    );
    fs::write(&mod_csv, updated_csv).unwrap();

    // Step 4: Start re-import session on existing project
    let s1 = svc
        .create_import_session(&CreateImportSessionRequest {
            project_id: Some(root_commit.project_id.clone()),
            base_scenario_id: Some(root_commit.scenario_id.clone()),
            target_engine: ModelKind::Epanet,
            project_name: None,
        })
        .unwrap();
    let r1 = svc
        .add_import_source(
            &s1.session_id,
            &AddImportSourceRequest {
                expected_revision: s1.revision,
                path: fixture("water-network/water_pipes.dxf")
                    .to_string_lossy()
                    .into_owned(),
                kind_hint: None,
            },
        )
        .unwrap();
    let r2 = svc
        .add_import_source(
            &s1.session_id,
            &AddImportSourceRequest {
                expected_revision: r1.session.revision,
                path: fixture("water-network/water_nodes.xlsx")
                    .to_string_lossy()
                    .into_owned(),
                kind_hint: None,
            },
        )
        .unwrap();
    let r3 = svc
        .add_import_source(
            &s1.session_id,
            &AddImportSourceRequest {
                expected_revision: r2.session.revision,
                path: mod_csv.to_string_lossy().into_owned(),
                kind_hint: None,
            },
        )
        .unwrap();
    let m1 = svc
        .set_import_mapping(
            &s1.session_id,
            &SetImportMappingRequest {
                expected_revision: r3.session.revision,
                mapping: water_mapping(),
            },
        )
        .unwrap();
    let c1 = svc
        .set_import_crs(
            &s1.session_id,
            &SetImportCrsRequest {
                expected_revision: m1.revision,
                crs: CrsDefinition {
                    horizontal: HorizontalCrs::LocalEngineering,
                    horizontal_unit: LengthUnit::Meters,
                    ..CrsDefinition::default()
                },
            },
        )
        .unwrap();
    let an1 = svc.analyze_import(&s1.session_id, c1.revision).unwrap();
    let remap_view = svc.list_import_remaps(&s1.session_id).unwrap();

    // Unconditionally assert BOTH hard constraint impact AND approved standard citation impact exist!
    let mut cur_rev = an1.revision;
    let blocking_impacts: Vec<_> = remap_view
        .dependency_impacts
        .iter()
        .filter(|i| i.blocking_commit)
        .collect();
    assert!(
        blocking_impacts
            .iter()
            .any(|i| i.kind == DependencyKind::HardConstraint && i.dependency_id == "hc-p1-nodown"),
        "hard constraint hc-p1-nodown MUST produce a blocking dependency impact"
    );
    let citation_impact = remap_view
        .dependency_impacts
        .iter()
        .find(|i| {
            i.kind == DependencyKind::StandardCitation
                && i.dependency_id == approved_mem.item.memory_id
        })
        .expect("approved project memory citation MUST produce a StandardCitation dependency impact (P0-G)");
    assert!(matches!(
        citation_impact.binding_state,
        hydro_domain::hydrograph::BindingState::PendingReview
            | hydro_domain::hydrograph::BindingState::Invalidated
    ));

    // Export preview MUST block before review
    let blocked = svc.preview_import_export(
        &s1.session_id,
        &PreviewExportRequest {
            expected_revision: cur_rev,
            title: Some("Must Block".into()),
        },
    );
    assert!(matches!(blocked, Err(AppError::ValidationBlocked(_))));

    // P0-E: CreateSupersededConstraint without a real replacement_constraint_id MUST be rejected!
    let hc_impact = blocking_impacts
        .iter()
        .find(|i| i.kind == DependencyKind::HardConstraint)
        .unwrap();
    let fake_supersede = svc.review_import_dependencies(
        &s1.session_id,
        &ReviewDependenciesRequest {
            expected_revision: cur_rev,
            decisions: vec![DependencyDecisionInput {
                impact_id: hc_impact.impact_id.clone(),
                decision: DependencyDecision::CreateSupersededConstraint,
                note: Some("attempting empty replacement".into()),
                replacement_constraint_id: None,
            }],
        },
    );
    assert!(matches!(
        fake_supersede,
        Err(AppError::ValidationBlocked(_))
    ));

    // Properly review both hard constraint (CarryForward) and citation (MarkCitationNeedsRecheck)
    let mut decisions: Vec<DependencyDecisionInput> = blocking_impacts
        .iter()
        .map(|imp| DependencyDecisionInput {
            impact_id: imp.impact_id.clone(),
            decision: DependencyDecision::CarryForwardToNewTargets,
            note: Some("管理员确认硬约束延续".into()),
            replacement_constraint_id: None,
        })
        .collect();
    decisions.push(DependencyDecisionInput {
        impact_id: citation_impact.impact_id.clone(),
        decision: DependencyDecision::MarkCitationNeedsRecheck,
        note: Some("标定原规范引文失效需人工复核".into()),
        replacement_constraint_id: None,
    });
    let reviewed = svc
        .review_import_dependencies(
            &s1.session_id,
            &ReviewDependenciesRequest {
                expected_revision: cur_rev,
                decisions,
            },
        )
        .unwrap();
    assert_eq!(reviewed.pending_dependency_reviews, 0);
    cur_rev = reviewed.revision;

    // P0-C: Confirm a NEW hard constraint AFTER analyze -> export preview without re-analyze MUST fail (409)!
    svc.confirm_constraint(
        &root_commit.project_id,
        ProjectConstraint {
            constraint_id: "hc-p2-post-analyze".into(),
            project_id: root_commit.project_id.clone(),
            model_version: orig_base_doc_hash.clone(),
            scenario_ids: vec![root_commit.scenario_id.clone()],
            object_type: ObjectType::Link,
            object_ids: vec!["P2".into()],
            fields: vec![ConstraintField::Diameter],
            expires_at: 4_102_444_800,
        },
    )
    .unwrap();
    let post_analyze_bypass = svc.preview_import_export(
        &s1.session_id,
        &PreviewExportRequest {
            expected_revision: cur_rev,
            title: Some("Must Fail Stale Constraint Revision".into()),
        },
    );
    assert!(
        matches!(post_analyze_bypass, Err(AppError::Conflict(_))),
        "P0-C: constraint added after analyze MUST reject export preview until re-analyzed"
    );

    // Re-analyze so the new constraint revision is captured, then re-review because constraint revision changed (P0-F)!
    let an_re = svc.analyze_import(&s1.session_id, cur_rev).unwrap();
    let remap_re = svc.list_import_remaps(&s1.session_id).unwrap();
    let blocking_re: Vec<_> = remap_re
        .dependency_impacts
        .iter()
        .filter(|i| i.blocking_commit)
        .collect();
    assert!(
        !blocking_re.is_empty(),
        "P0-F: changing constraint revision MUST reset prior review decisions to pending"
    );
    let reviewed2 = svc
        .review_import_dependencies(
            &s1.session_id,
            &ReviewDependenciesRequest {
                expected_revision: an_re.revision,
                decisions: blocking_re
                    .iter()
                    .map(|imp| DependencyDecisionInput {
                        impact_id: imp.impact_id.clone(),
                        decision: match imp.kind {
                            DependencyKind::HardConstraint => {
                                DependencyDecision::CarryForwardToNewTargets
                            }
                            DependencyKind::StandardCitation => {
                                DependencyDecision::MarkCitationNeedsRecheck
                            }
                        },
                        note: Some("约束升级后重新复核确认".into()),
                        replacement_constraint_id: None,
                    })
                    .collect(),
            },
        )
        .unwrap();
    assert_eq!(reviewed2.pending_dependency_reviews, 0);
    cur_rev = reviewed2.revision;

    // Export preview -> commit child scenario
    let pv1 = svc
        .preview_import_export(
            &s1.session_id,
            &PreviewExportRequest {
                expected_revision: cur_rev,
                title: Some("Reimported Child".into()),
            },
        )
        .unwrap();
    let child_commit = svc
        .commit_import(
            &s1.session_id,
            &CommitImportRequest {
                expected_revision: pv1.revision,
                preview_token: pv1.preview_token,
                project_name: None,
                scenario_name: Some("底图更新子工况".into()),
                scenario_type: Some("Normal".into()),
                notes: Some("验证重导入保留 base_doc_hash".into()),
            },
        )
        .unwrap();

    // Verify projects.base_doc_hash stayed immutable!
    let after_base_doc_hash = svc
        .list_projects()
        .unwrap()
        .into_iter()
        .find(|p| p.project_id == root_commit.project_id)
        .unwrap()
        .base_doc_hash;
    assert_eq!(after_base_doc_hash, orig_base_doc_hash);
    assert_ne!(child_commit.scenario_id, root_commit.scenario_id);

    // Explicitly verify the committed old/new models actually carry P1 diameter 300 -> 400 mm
    // and length 104.4 -> 115.0 m (not merely a text diff of the CSV).
    let old_view = svc
        .get_scenario_network_view(&root_commit.scenario_id)
        .unwrap();
    let old_p1 = old_view
        .links
        .iter()
        .find(|link| link.id == "P1")
        .expect("old baseline scenario must contain P1");
    assert!(
        (old_p1.diameter_mm.unwrap() - 300.0).abs() < 1e-6,
        "old baseline P1 diameter must be 300 mm, got {:?}",
        old_p1.diameter_mm
    );
    assert!(
        (old_p1.length_m.unwrap() - 104.4).abs() < 1e-6,
        "old baseline P1 length must be 104.4 m, got {:?}",
        old_p1.length_m
    );
    let new_view = svc
        .get_scenario_network_view(&child_commit.scenario_id)
        .unwrap();
    let new_p1 = new_view
        .links
        .iter()
        .find(|link| link.id == "P1")
        .expect("new re-imported scenario must contain P1");
    assert!(
        (new_p1.diameter_mm.unwrap() - 400.0).abs() < 1e-6,
        "new re-imported P1 diameter must be 400 mm, got {:?}",
        new_p1.diameter_mm
    );
    assert!(
        (new_p1.length_m.unwrap() - 115.0).abs() < 1e-6,
        "new re-imported P1 length must be 115.0 m, got {:?}",
        new_p1.length_m
    );

    // Solve BOTH old root scenario and new re-imported scenario with real native worker
    let ruleset = RuleSet::cn_gb_baseline();
    let price_book = PriceBook::sample_reference();
    let catalog = PipeCatalog::default();
    let r_old = svc
        .run_scenario(
            &root_commit.scenario_id,
            &RunOptions::default(),
            &ruleset,
            &price_book,
            &catalog,
        )
        .unwrap();
    let r_new = svc
        .run_scenario(
            &child_commit.scenario_id,
            &RunOptions::default(),
            &ruleset,
            &price_book,
            &catalog,
        )
        .unwrap();
    assert_eq!(r_old.evaluation.execution.status, ExecutionStatus::Success);
    assert_eq!(r_new.evaluation.execution.status, ExecutionStatus::Success);

    // Verify the real solver run attached results to both scenarios and the new model still
    // reads back P1 diameter 400 mm / length 115.0 m after solving.
    let old_solved = svc
        .get_scenario_network_view(&root_commit.scenario_id)
        .unwrap();
    assert!(
        old_solved.has_results,
        "old baseline scenario must have solver results"
    );
    let new_solved = svc
        .get_scenario_network_view(&child_commit.scenario_id)
        .unwrap();
    assert!(
        new_solved.has_results,
        "new re-imported scenario must have solver results"
    );
    let solved_p1 = new_solved
        .links
        .iter()
        .find(|link| link.id == "P1")
        .expect("solved new scenario must contain P1");
    assert!((solved_p1.diameter_mm.unwrap() - 400.0).abs() < 1e-6);
    assert!((solved_p1.length_m.unwrap() - 115.0).abs() < 1e-6);

    // P0-G: Formal ReportViewModel & Word DOCX export MUST exclude invalidated citation in new scenario
    // while keeping the approved citation intact in the old baseline scenario report!
    let old_docx = ws.path().join("old_baseline_report.docx");
    let new_docx = ws.path().join("new_reimported_report.docx");
    let old_report = svc
        .export_report_docx(
            &root_commit.scenario_id,
            None,
            &catalog,
            &price_book,
            &ReportExportOptions::default(),
            &old_docx,
        )
        .unwrap();
    let new_report = svc
        .export_report_docx(
            &child_commit.scenario_id,
            Some(&root_commit.scenario_id),
            &catalog,
            &price_book,
            &ReportExportOptions::default(),
            &new_docx,
        )
        .unwrap();
    assert!(old_docx.exists());
    assert!(new_docx.exists());

    let expected_trace_id = format!("citation:{}", approved_mem.item.memory_id);
    assert!(
        old_report
            .view_model
            .evidence_traces
            .iter()
            .any(|t| t.trace_id == expected_trace_id),
        "old baseline formal report MUST keep the approved citation trace"
    );
    assert!(
        !new_report
            .view_model
            .evidence_traces
            .iter()
            .any(|t| t.trace_id == expected_trace_id),
        "P0-G: invalidated citation MUST NOT enter new re-imported formal report"
    );
    let new_vel_rule = new_report
        .view_model
        .rule_checks
        .iter()
        .find(|r| r.rule_id == "water.pipe_max_velocity")
        .expect("new report must include water.pipe_max_velocity rule row");
    assert!(new_vel_rule.requires_human_review);
    assert!(new_vel_rule.standard.contains("已失效待复核"));
    assert!(new_vel_rule.clause.is_empty());

    // Decompress the actual DOCX packages and assert the formal word/document.xml body:
    // the old baseline keeps the approved citation, while the new re-imported report carries
    // explicit invalidation evidence and omits the invalidated citation trace.
    let old_xml = extract_docx_document_xml(&old_docx, &ws.path().join("old_docx_extracted"));
    let new_xml = extract_docx_document_xml(&new_docx, &ws.path().join("new_docx_extracted"));
    assert!(
        old_xml.contains(&expected_trace_id),
        "old baseline DOCX body must retain citation trace {expected_trace_id}"
    );
    assert!(
        old_xml.contains("P1 主干管按 GB 50013-2018 第 7.1.3 条校核流速与管径"),
        "old baseline DOCX body must retain the approved citation content"
    );
    assert!(
        !new_xml.contains(&expected_trace_id),
        "new re-imported DOCX body must not contain invalidated citation trace {expected_trace_id}"
    );
    assert!(
        new_xml.contains("引用已失效（需复核）"),
        "new DOCX body must mark the invalidated rule as requiring human review"
    );
    assert!(
        new_xml.contains("已失效待复核（不得作为正式引文）"),
        "new DOCX body must replace the invalidated standard citation"
    );
    assert!(
        new_xml.contains("【引用已因底图重导入失效，需人工复核，不得作为正式引文】"),
        "new DOCX body must carry the re-import invalidation reason"
    );
    assert!(
        new_xml.contains("本工况因底图重导入存在"),
        "new DOCX body disclaimer must record invalidated citation count"
    );
}

fn extract_docx_document_xml(docx: &Path, dest: &Path) -> String {
    if dest.exists() {
        fs::remove_dir_all(dest).unwrap();
    }
    fs::create_dir_all(dest).unwrap();
    let status = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Add-Type -AssemblyName System.IO.Compression.FileSystem; [System.IO.Compression.ZipFile]::ExtractToDirectory($env:HYDRO_DOCX_SRC, $env:HYDRO_DOCX_DST)",
        ])
        .env("HYDRO_DOCX_SRC", docx)
        .env("HYDRO_DOCX_DST", dest)
        .status()
        .unwrap();
    assert!(status.success(), "failed to extract {}", docx.display());
    fs::read_to_string(dest.join("word/document.xml")).unwrap()
}

#[test]
fn p0_d_split_pipe_hard_constraint_enforced_in_patch_branch_and_optimizer() {
    let ws = TempWorkspace::new("p0d-split");
    let svc = WorkspaceService::open(ws.path(), worker_exe()).unwrap();

    // 1. Create baseline project from water-network fixtures
    let s0 = svc
        .create_import_session(&CreateImportSessionRequest {
            project_id: None,
            base_scenario_id: None,
            target_engine: ModelKind::Epanet,
            project_name: Some("Split P1 Hard Constraint Test".into()),
        })
        .unwrap();
    let a1 = svc
        .add_import_source(
            &s0.session_id,
            &AddImportSourceRequest {
                expected_revision: s0.revision,
                path: fixture("water-network/water_pipes.dxf")
                    .to_string_lossy()
                    .into_owned(),
                kind_hint: None,
            },
        )
        .unwrap();
    let a2 = svc
        .add_import_source(
            &s0.session_id,
            &AddImportSourceRequest {
                expected_revision: a1.session.revision,
                path: fixture("water-network/water_nodes.xlsx")
                    .to_string_lossy()
                    .into_owned(),
                kind_hint: None,
            },
        )
        .unwrap();
    let a3 = svc
        .add_import_source(
            &s0.session_id,
            &AddImportSourceRequest {
                expected_revision: a2.session.revision,
                path: fixture("water-network/water_pipes.csv")
                    .to_string_lossy()
                    .into_owned(),
                kind_hint: None,
            },
        )
        .unwrap();
    let m0 = svc
        .set_import_mapping(
            &s0.session_id,
            &SetImportMappingRequest {
                expected_revision: a3.session.revision,
                mapping: water_mapping(),
            },
        )
        .unwrap();
    let an0 = svc.analyze_import(&s0.session_id, m0.revision).unwrap();
    let pv0 = svc
        .preview_import_export(
            &s0.session_id,
            &PreviewExportRequest {
                expected_revision: an0.revision,
                title: Some("Base Split".into()),
            },
        )
        .unwrap();
    let root = svc
        .commit_import(
            &s0.session_id,
            &CommitImportRequest {
                expected_revision: pv0.revision,
                preview_token: pv0.preview_token,
                project_name: Some("Split P1 Hard Constraint Test".into()),
                scenario_name: Some("基准工况".into()),
                scenario_type: Some("Normal".into()),
                notes: None,
            },
        )
        .unwrap();
    let base_doc_hash = svc
        .list_projects()
        .unwrap()
        .into_iter()
        .find(|p| p.project_id == root.project_id)
        .unwrap()
        .base_doc_hash;

    // 2. Lock P1 diameter with a project hard constraint
    svc.confirm_constraint(
        &root.project_id,
        ProjectConstraint {
            constraint_id: "hc-p1-split-lock".into(),
            project_id: root.project_id.clone(),
            model_version: base_doc_hash,
            scenario_ids: vec![root.scenario_id.clone()],
            object_type: ObjectType::Link,
            object_ids: vec!["P1".into()],
            fields: vec![ConstraintField::Diameter],
            expires_at: 4_102_444_800,
        },
    )
    .unwrap();

    // 3. Re-import with an intermediate node on P1 at (50.0, 15.0) and apply a real SplitLink repair P1 -> P1A + P1B
    let orig_dxf = fs::read_to_string(fixture("water-network/water_pipes.dxf")).unwrap();
    let extra_node_dxf =
        "0\nPOINT\n5\n199\n8\nWATER_NODE\n10\n50.0\n20\n15.0\n30\n12.0\n0\nENDSEC\n";
    let mod_dxf_content = orig_dxf.replacen("0\nENDSEC\n", extra_node_dxf, 2);
    // Replace the second ENDSEC (which closes ENTITIES; first closes BLOCKS)
    let split_dxf_path = ws.path().join("water_pipes_split_node.dxf");
    let entities_end_pos = orig_dxf.rfind("0\nENDSEC").unwrap();
    let mut final_dxf = String::with_capacity(orig_dxf.len() + 64);
    final_dxf.push_str(&orig_dxf[..entities_end_pos]);
    final_dxf.push_str("0\nPOINT\n5\n199\n8\nWATER_NODE\n10\n50.0\n20\n15.0\n30\n12.0\n");
    final_dxf.push_str(&orig_dxf[entities_end_pos..]);
    let _ = mod_dxf_content;
    fs::write(&split_dxf_path, final_dxf).unwrap();

    let s1 = svc
        .create_import_session(&CreateImportSessionRequest {
            project_id: Some(root.project_id.clone()),
            base_scenario_id: Some(root.scenario_id.clone()),
            target_engine: ModelKind::Epanet,
            project_name: None,
        })
        .unwrap();
    let b1 = svc
        .add_import_source(
            &s1.session_id,
            &AddImportSourceRequest {
                expected_revision: s1.revision,
                path: split_dxf_path.to_string_lossy().into_owned(),
                kind_hint: None,
            },
        )
        .unwrap();
    let b2 = svc
        .add_import_source(
            &s1.session_id,
            &AddImportSourceRequest {
                expected_revision: b1.session.revision,
                path: fixture("water-network/water_nodes.xlsx")
                    .to_string_lossy()
                    .into_owned(),
                kind_hint: None,
            },
        )
        .unwrap();
    let b3 = svc
        .add_import_source(
            &s1.session_id,
            &AddImportSourceRequest {
                expected_revision: b2.session.revision,
                path: fixture("water-network/water_pipes.csv")
                    .to_string_lossy()
                    .into_owned(),
                kind_hint: None,
            },
        )
        .unwrap();
    let m1 = svc
        .set_import_mapping(
            &s1.session_id,
            &SetImportMappingRequest {
                expected_revision: b3.session.revision,
                mapping: water_mapping(),
            },
        )
        .unwrap();
    let an1 = svc.analyze_import(&s1.session_id, m1.revision).unwrap();
    let issues_an1 = svc
        .list_import_issues(
            &s1.session_id,
            &hydro_host::application::import_session::ImportIssuesQuery::default(),
        )
        .unwrap();
    // Locate the proposed SplitLink action emitted for the new intermediate node on P1
    let split_act = issues_an1
        .items
        .iter()
        .flat_map(|i| i.proposed_repairs.iter())
        .find_map(|act| match act {
            RepairAction::SplitLink {
                link_uid,
                split_node_uid,
                ..
            } => Some(RepairAction::SplitLink {
                link_uid: link_uid.clone(),
                split_node_uid: split_node_uid.clone(),
                new_first_id: EngineElementId::new("P1A"),
                new_second_id: EngineElementId::new("P1B"),
            }),
            _ => None,
        })
        .expect("intermediate node on P1 at (50,15) MUST emit a SplitLink repair proposal");
    let pv_rep = svc
        .preview_import_repairs(
            &s1.session_id,
            &PreviewRepairsRequest {
                expected_revision: an1.revision,
                actions: vec![split_act.clone()],
            },
        )
        .unwrap();
    let applied = svc
        .apply_import_repairs(
            &s1.session_id,
            &ApplyRepairsRequest {
                expected_revision: an1.revision,
                actions: vec![split_act],
                reason: Some("将 P1 拆分为 P1A 与 P1B".into()),
                expected_preview_hash: pv_rep.preview_hash,
            },
        )
        .unwrap();

    let rem_after = svc.list_import_remaps(&s1.session_id).unwrap();
    let split_impact = rem_after
        .dependency_impacts
        .iter()
        .find(|i| i.dependency_id == "hc-p1-split-lock")
        .expect("splitting P1 MUST generate a hard-constraint impact");
    assert!(split_impact.blocking_commit);
    assert!(split_impact.affected_new_ids.iter().any(|id| id == "P1A"));
    assert!(split_impact.affected_new_ids.iter().any(|id| id == "P1B"));

    // Confirm CarryForwardToNewTargets so P1A and P1B inherit hc-p1-split-lock
    let reviewed = svc
        .review_import_dependencies(
            &s1.session_id,
            &ReviewDependenciesRequest {
                expected_revision: applied.revision,
                decisions: vec![DependencyDecisionInput {
                    impact_id: split_impact.impact_id.clone(),
                    decision: DependencyDecision::CarryForwardToNewTargets,
                    note: Some("确认 P1A 与 P1B 延续原禁改径硬约束".into()),
                    replacement_constraint_id: None,
                }],
            },
        )
        .unwrap();
    let pv1 = svc
        .preview_import_export(
            &s1.session_id,
            &PreviewExportRequest {
                expected_revision: reviewed.revision,
                title: Some("Split Child".into()),
            },
        )
        .unwrap();
    let child = svc
        .commit_import(
            &s1.session_id,
            &CommitImportRequest {
                expected_revision: pv1.revision,
                preview_token: pv1.preview_token,
                project_name: None,
                scenario_name: Some("P1拆分重导入工况".into()),
                scenario_type: Some("Normal".into()),
                notes: None,
            },
        )
        .unwrap();

    // 4. Production Patch preview on P1A MUST be blocked by carried-forward constraint (`P0-D`)!
    let catalog = PipeCatalog::default();
    let price_book = PriceBook::sample_reference();
    let ruleset = RuleSet::cn_gb_baseline();
    let plan_p1a = PatchPlan {
        operations: vec![PatchOperation::SetAttribute {
            selector: ElementSelector::ByIds(vec!["P1A".into()]),
            attribute: Attribute::Diameter,
            value: ValueChange::Absolute(400.0),
        }],
    };
    let patch_p1a =
        svc.preview_scenario_patch(&child.scenario_id, &plan_p1a, &catalog, None, &price_book);
    assert!(
        matches!(patch_p1a, Err(AppError::ValidationBlocked(_))),
        "P0-D: preview_scenario_patch MUST block diameter edit on split target P1A, got {patch_p1a:?}"
    );

    // 4b. Actually invoke the production branch commit path. A patch on the unconstrained P2
    // must branch cleanly, and the carried-forward hard constraint must still block P1A edits
    // in the resulting branched scenario.
    let plan_p2 = PatchPlan {
        operations: vec![PatchOperation::SetAttribute {
            selector: ElementSelector::ByIds(vec!["P2".into()]),
            attribute: Attribute::Diameter,
            value: ValueChange::Absolute(400.0),
        }],
    };
    let preview_p2 = svc
        .preview_scenario_patch(&child.scenario_id, &plan_p2, &catalog, None, &price_book)
        .expect("non-constrained P2 diameter patch must preview cleanly");
    let branched = svc
        .branch_scenario(
            &child.scenario_id,
            "P2 非约束字段分支",
            ScenarioType::Normal,
            &plan_p2,
            &preview_p2.preview,
            &catalog,
            "验证真实分支提交路径",
        )
        .unwrap();
    assert_eq!(
        branched.parent_id.as_deref(),
        Some(child.scenario_id.as_str())
    );
    let branched_patch_p1a = svc.preview_scenario_patch(
        &branched.scenario_id,
        &plan_p1a,
        &catalog,
        None,
        &price_book,
    );
    assert!(
        matches!(branched_patch_p1a, Err(AppError::ValidationBlocked(_))),
        "P0-D: carried-forward constraint must also block P1A diameter edits in branched scenario, got {branched_patch_p1a:?}"
    );

    // 5. Production Optimizer candidate mutating P1B MUST be rejected as hard_constraint (`P0-D`)!
    let opt = svc
        .optimize_scenario(
            &OptimizationRequest {
                base_scenario_id: child.scenario_id.clone(),
                candidate_link_ids: vec!["P1B".into()],
                diameter_steps: vec![1],
                include_pairwise: false,
                pipe_series: None,
                budget: OptimizationBudget {
                    max_candidates: 4,
                    max_cost_delta_cny: None,
                    max_output_bytes: None,
                },
                capabilities: None,
                pda: None,
                force_rerun: false,
            },
            &catalog,
            &price_book,
            &ruleset,
        )
        .unwrap();
    assert!(
        opt.rejected.iter().any(|r| r.reason == "hard_constraint"
            && r.violated_constraint_ids
                .iter()
                .any(|id| id == "hc-p1-split-lock")),
        "P0-D: optimizer MUST reject candidates mutating split target P1B, got rejected={:?}",
        opt.rejected
    );
}
