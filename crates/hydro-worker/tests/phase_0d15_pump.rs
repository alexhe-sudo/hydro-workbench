//! Phase 0D15: SWMM pump result coverage.
//! A pump link must expose its flow in `flow_m3s` (including in coverage counts),
//! while `fill_ratio` and `velocity_ms` must exclude it.
#![cfg(windows)]

use hydro_domain::catalog::PipeCatalog;
use hydro_domain::cost::PriceBook;
use hydro_domain::facts::ExecutionStatus;
use hydro_domain::rules::{RuleSet, ScenarioType};
use hydro_host::application::{RunOptions, WorkspaceService};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

fn worker_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_hydro-worker"))
}

struct TempWorkspace(PathBuf);

impl TempWorkspace {
    fn new(case: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = worker_exe().parent().unwrap().join(format!(
            "e2e-0d15-pump-{case}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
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

const PUMP_MODEL: &str = r#"[TITLE]
Single conduit plus a ideal pump between two junctions.

[OPTIONS]
FLOW_UNITS LPS
FLOW_ROUTING DYNWAVE
START_DATE 01/01/2024
END_DATE 01/01/2024
END_TIME 00:30:00
REPORT_STEP 00:05:00
ROUTING_STEP 1
VARIABLE_STEP 0

[JUNCTIONS]
J1 0 3
J2 0 3
[OUTFALLS]
O1 -0.5 FREE NO
[CONDUITS]
C1 J2 O1 50 0.013 0 0 0 0
[PUMPS]
P1 J1 J2 * ON
[XSECTIONS]
C1 CIRCULAR 0.30 0 0 0 1
[DWF]
J1 FLOW 20
[REPORT]
CONTINUITY YES
NODES ALL
LINKS ALL
"#;

#[test]
fn swmm_pump_flow_is_reported_and_excluded_from_fill_and_velocity() {
    check_flow("running", PUMP_MODEL, 0.02);
}

#[test]
fn zero_pump_flow_is_covered() {
    check_flow("idle", &PUMP_MODEL.replace("FLOW 20", "FLOW 0"), 0.0);
}

fn check_flow(case: &str, model: &str, expected: f64) {
    let root = TempWorkspace::new(case);
    let inp_path = root.path().join("pump.inp");
    fs::write(&inp_path, model).unwrap();

    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let (_project, scenario) = service
        .create_project_from_inp("Pump-0D15", &inp_path, ScenarioType::DrainageCheck, "")
        .unwrap();
    let run = service
        .run_scenario(
            &scenario.scenario_id,
            &RunOptions::default(),
            &RuleSet::cn_gb_baseline(),
            &PriceBook::sample_reference(),
            &PipeCatalog::default(),
        )
        .unwrap();
    assert_eq!(run.evaluation.execution.status, ExecutionStatus::Success);

    let (meta, _) = service
        .get_run_result_meta(&scenario.scenario_id, &run.run.run_id)
        .unwrap();
    assert!(meta.has_chunks);
    assert!(!meta.time_seconds.is_empty());

    let metric = |name: &str| {
        meta.metrics
            .iter()
            .find(|m| m.metric == name)
            .unwrap_or_else(|| panic!("missing metric {name}"))
    };

    // Links are C1 (conduit) and P1 (pump): both are applicable and covered for flow.
    let flow_spec = metric("flow_m3s");
    assert_eq!(flow_spec.element_count, 2);
    assert_eq!(flow_spec.applicable_count, 2);
    assert_eq!(flow_spec.covered_count, 2);

    // Fill and velocity apply only to the conduit, never to the pump.
    for name in ["fill_ratio", "velocity_ms"] {
        let spec = metric(name);
        assert_eq!(spec.element_count, 2, "{name} element_count");
        assert_eq!(
            spec.applicable_count, 1,
            "{name} applicable_count excludes pump"
        );
        assert_eq!(spec.covered_count, 1, "{name} covered_count excludes pump");
    }

    // L/s to m³/s, including zero flow at idle.
    let (pump_flow, _) = service
        .get_run_result_series(&scenario.scenario_id, &run.run.run_id, "flow_m3s", "P1")
        .unwrap();
    assert_eq!(pump_flow.element_id, "P1");
    assert_eq!(pump_flow.points.len(), meta.time_seconds.len());
    assert!(
        pump_flow
            .points
            .iter()
            .all(|p| p.value.is_some_and(|v| (v - expected).abs() < 1e-6)),
        "expected {expected} m³/s: {:?}",
        pump_flow.points
    );

    // Pump has no fill or velocity samples.
    for name in ["fill_ratio", "velocity_ms"] {
        let (series, _) = service
            .get_run_result_series(&scenario.scenario_id, &run.run.run_id, name, "P1")
            .unwrap();
        assert!(
            series.points.iter().all(|p| p.value.is_none()),
            "pump must have no {name} samples: {:?}",
            series.points
        );
    }
}
