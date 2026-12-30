//! Phase 0D2 End-to-End Drainage Network Acceptance (`0D2-P0-21`):
//! ASCII DXF + XLSX + GeoJSON -> HydroGraph IR cleaning -> deterministic SWMM INP ->
//! real native SWMM 5.2 Worker execution -> 4-axis engineering evaluation.
#![cfg(windows)]

use hydro_domain::catalog::PipeCatalog;
use hydro_domain::cost::PriceBook;
use hydro_domain::facts::ExecutionStatus;
use hydro_domain::hydrograph::{
    CrsDefinition, FieldMappingConfig, HorizontalCrs, ImportMappingConfig, LayerMappingRule,
    LayerRole, LengthUnit, RepairAction,
};
use hydro_domain::model::ModelKind;
use hydro_domain::rules::RuleSet;
use hydro_domain::units::LinkOffsets;
use hydro_host::application::import_session::{
    AddImportSourceRequest, ApplyRepairsRequest, CommitImportRequest, CreateImportSessionRequest,
    ImportIssuesQuery, PreviewExportRequest, PreviewRepairsRequest, SetImportCrsRequest,
    SetImportMappingRequest,
};
use hydro_host::application::{RunOptions, WorkspaceService};
use std::fs;
use std::path::{Path, PathBuf};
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
            "e2e-0d2-sw-{name}-{}-{}",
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

#[test]
fn drainage_dxf_xlsx_geojson_imports_and_solves_with_real_swmm_worker() {
    let ws = TempWorkspace::new("drainage");
    let svc = WorkspaceService::open(ws.path(), worker_exe()).unwrap();

    let s = svc
        .create_import_session(&CreateImportSessionRequest {
            project_id: None,
            base_scenario_id: None,
            target_engine: ModelKind::Swmm,
            project_name: Some("排水多源清洗工程".into()),
        })
        .unwrap();

    let a1 = svc
        .add_import_source(
            &s.session_id,
            &AddImportSourceRequest {
                expected_revision: s.revision,
                path: fixture("drainage-network/drainage_conduits.dxf")
                    .to_string_lossy()
                    .into_owned(),
                kind_hint: None,
            },
        )
        .unwrap();
    let a2 = svc
        .add_import_source(
            &s.session_id,
            &AddImportSourceRequest {
                expected_revision: a1.session.revision,
                path: fixture("drainage-network/drainage_manholes.xlsx")
                    .to_string_lossy()
                    .into_owned(),
                kind_hint: None,
            },
        )
        .unwrap();
    let a3 = svc
        .add_import_source(
            &s.session_id,
            &AddImportSourceRequest {
                expected_revision: a2.session.revision,
                path: fixture("drainage-network/drainage_extra.geojson")
                    .to_string_lossy()
                    .into_owned(),
                kind_hint: None,
            },
        )
        .unwrap();

    let layers = svc.list_import_layers(&s.session_id).unwrap();
    let mut layer_rules = Vec::new();
    for l in &layers.layers {
        let role = match l.layer_name.as_str() {
            "SEWER_CONDUIT" | "DRAIN_CONDUIT" => LayerRole::DrainageConduit,
            "SEWER_MH" | "DRAIN_MH" | "Manholes" => LayerRole::NodePoint,
            "SEWER_OUT" | "DRAIN_OUT" | "OUTFALL" => LayerRole::Outfall,
            "SEWER_LABEL" => LayerRole::LabelText,
            "geojson" => LayerRole::DrainageConduit,
            _ => l.suggested_role,
        };
        layer_rules.push(LayerMappingRule {
            layer_name: l.layer_name.clone(),
            role,
            system_tag: Some("drainage".into()),
            default_material: None,
        });
    }

    let mapped = svc
        .set_import_mapping(
            &s.session_id,
            &SetImportMappingRequest {
                expected_revision: a3.session.revision,
                mapping: ImportMappingConfig {
                    target_engine: ModelKind::Swmm,
                    link_offsets_mode: Some(LinkOffsets::Depth),
                    layers: layer_rules,
                    fields: FieldMappingConfig::default(),
                    snap_tolerance_m: 2.0,
                    label_search_radius_m: 25.0,
                    max_length_diff_ratio: 0.35,
                },
            },
        )
        .unwrap();

    let crs_ok = svc
        .set_import_crs(
            &s.session_id,
            &SetImportCrsRequest {
                expected_revision: mapped.revision,
                crs: CrsDefinition {
                    horizontal: HorizontalCrs::LocalEngineering,
                    horizontal_unit: LengthUnit::Meters,
                    vertical_datum: Some("1985国家高程基准".into()),
                    vertical_unit: Some(LengthUnit::Meters),
                    ..CrsDefinition::default()
                },
            },
        )
        .unwrap();
    let mut status = svc.analyze_import(&s.session_id, crs_ok.revision).unwrap();

    // If any blocking issues (e.g., unsupported Polygon from GeoJSON or unconfirmed DN),
    // resolve explicitly via engineer-confirmed repair actions (never silent drop!)
    let issues = svc
        .list_import_issues(&s.session_id, &ImportIssuesQuery::default())
        .unwrap();
    let mut actions = Vec::new();
    for iss in &issues.items {
        if iss.blocking {
            if let Some(first_repair) = iss.proposed_repairs.first() {
                actions.push(first_repair.clone());
            } else if (iss.rule_id == "DIA-01" || iss.rule_id == "DIA-02")
                && !iss.object_uids.is_empty()
            {
                actions.push(RepairAction::SetField {
                    target_uid: iss.object_uids[0].clone(),
                    field: "diameter_mm".into(),
                    value: "内径600".into(),
                });
            } else if !iss.object_uids.is_empty()
                && (iss.rule_id == "GEO-01" || iss.rule_id == "TOP-01" || iss.rule_id == "TOP-04")
            {
                actions.push(RepairAction::ExcludeEntity {
                    target_uid: iss.object_uids[0].clone(),
                    reason: "确认排除补充辅助图元".into(),
                });
            }
        }
    }
    if !actions.is_empty() {
        let preview = svc
            .preview_import_repairs(
                &s.session_id,
                &PreviewRepairsRequest {
                    expected_revision: status.revision,
                    actions: actions.clone(),
                },
            )
            .unwrap();
        status = svc
            .apply_import_repairs(
                &s.session_id,
                &ApplyRepairsRequest {
                    expected_revision: status.revision,
                    actions,
                    reason: Some("工程师确认排水清洗修复".into()),
                    expected_preview_hash: preview.preview_hash,
                },
            )
            .unwrap();
    }

    assert_eq!(
        status.counts.blocking,
        0,
        "drainage blocking issues must be cleared before export: {:?}",
        svc.list_import_issues(&s.session_id, &ImportIssuesQuery::default())
            .unwrap()
            .items
    );

    let preview = svc
        .preview_import_export(
            &s.session_id,
            &PreviewExportRequest {
                expected_revision: status.revision,
                title: Some("排水多源清洗 E2E".into()),
            },
        )
        .unwrap();
    assert!(preview.readiness.model_parseable);
    assert!(preview.readiness.pre_solve_valid);

    let committed = svc
        .commit_import(
            &s.session_id,
            &CommitImportRequest {
                expected_revision: preview.revision,
                preview_token: preview.preview_token,
                project_name: Some("排水多源清洗 E2E".into()),
                scenario_name: Some("排水清洗根工况".into()),
                scenario_type: Some("DrainageCheck".into()),
                notes: Some("DXF+XLSX+GeoJSON 端到端".into()),
            },
        )
        .unwrap();

    // Real native SWMM 5.2 solver run
    let ruleset = RuleSet::cn_gb_baseline();
    let price_book = PriceBook::sample_reference();
    let catalog = PipeCatalog::default();
    let run = svc
        .run_scenario(
            &committed.scenario_id,
            &RunOptions::default(),
            &ruleset,
            &price_book,
            &catalog,
        )
        .unwrap();
    assert_eq!(run.evaluation.execution.status, ExecutionStatus::Success);
}
