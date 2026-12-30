//! Phase 0D2 End-to-End Water Network Acceptance (`0D2-P0-21`):
//! ASCII DXF + XLSX + CSV -> HydroGraph IR cleaning -> deterministic EPANET INP ->
//! real native EPANET 2.2 Worker execution -> 4-axis engineering evaluation.
#![cfg(windows)]

use hydro_domain::catalog::PipeCatalog;
use hydro_domain::cost::PriceBook;
use hydro_domain::facts::ExecutionStatus;
use hydro_domain::hydrograph::{
    CrsDefinition, FieldMappingConfig, HorizontalCrs, ImportMappingConfig, LayerMappingRule,
    LayerRole, LengthUnit,
};
use hydro_domain::model::ModelKind;
use hydro_domain::rules::RuleSet;
use hydro_host::application::import_session::{
    AddImportSourceRequest, CommitImportRequest, CreateImportSessionRequest, PreviewExportRequest,
    SetImportCrsRequest, SetImportMappingRequest,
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
            "e2e-0d2-ep-{name}-{}-{}",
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
fn water_dxf_xlsx_csv_imports_and_solves_with_real_epanet_worker() {
    let ws = TempWorkspace::new("water");
    let svc = WorkspaceService::open(ws.path(), worker_exe()).unwrap();

    let s = svc
        .create_import_session(&CreateImportSessionRequest {
            project_id: None,
            base_scenario_id: None,
            target_engine: ModelKind::Epanet,
            project_name: Some("给水多源清洗工程".into()),
        })
        .unwrap();
    let a1 = svc
        .add_import_source(
            &s.session_id,
            &AddImportSourceRequest {
                expected_revision: s.revision,
                path: fixture("water-network/water_pipes.dxf")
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
                path: fixture("water-network/water_nodes.xlsx")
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
                path: fixture("water-network/water_pipes.csv")
                    .to_string_lossy()
                    .into_owned(),
                kind_hint: None,
            },
        )
        .unwrap();

    let mapped = svc
        .set_import_mapping(
            &s.session_id,
            &SetImportMappingRequest {
                expected_revision: a3.session.revision,
                mapping: ImportMappingConfig {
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
    let analyzed = svc.analyze_import(&s.session_id, crs_ok.revision).unwrap();
    assert_eq!(
        analyzed.counts.blocking, 0,
        "water fixture should have 0 blocking issues"
    );

    let preview = svc
        .preview_import_export(
            &s.session_id,
            &PreviewExportRequest {
                expected_revision: analyzed.revision,
                title: Some("给水多源清洗 E2E".into()),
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
                project_name: Some("给水多源清洗 E2E".into()),
                scenario_name: Some("清洗根工况".into()),
                scenario_type: Some("Normal".into()),
                notes: Some("DXF+XLSX+CSV 端到端".into()),
            },
        )
        .unwrap();

    // Real native EPANET 2.2 solver run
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
    assert!(run.cost.total_cost_cny.is_finite() && run.cost.total_cost_cny >= 0.0);
}
