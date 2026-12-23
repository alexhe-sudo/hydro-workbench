//! Phase 0B1 end-to-end application-service tests through the real worker binary.
#![cfg(windows)]

use hydro_domain::{
    catalog::{K9, PipeCatalog, RC_II},
    cost::{CostCompleteness, PriceBook, PriceEntry},
    evaluation::{EvaluationReport, ModelCapabilities, RuleOutcome},
    facts::{DataSufficiency, EngineeringCompliance, ExecutionStatus, NumericalHealth},
    patch::{ElementSelector, PatchOperation, PatchPlan},
    rules::{RuleOutcomeStatus, RuleSet, ScenarioType},
    units::UnitPriceCnyPerM,
};
use hydro_host::application::{RunOptions, ScenarioComparison, WorkspaceService};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn worker() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_hydro-worker"))
}

fn fixture(dir: &str, name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures")
        .join(dir)
        .join(name);
    fs::canonicalize(path).unwrap()
}

struct Root(PathBuf);

impl Root {
    fn new(case: &str) -> Self {
        let path = worker()
            .parent()
            .unwrap()
            .join(format!("e2e-0b1-{case}-{}", std::process::id()));
        if path.exists() {
            let _ = fs::remove_dir_all(&path);
        }
        fs::create_dir_all(&path).unwrap();
        assert!(path.to_string_lossy().is_ascii());
        Self(path)
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn outcome<'a>(report: &'a EvaluationReport, rule_id: &str) -> &'a RuleOutcome {
    report
        .rule_outcomes
        .iter()
        .find(|outcome| outcome.rule_id == rule_id)
        .unwrap_or_else(|| panic!("missing rule outcome {rule_id}"))
}

fn metric_delta<'a>(
    comparison: &'a ScenarioComparison,
    key: &str,
) -> &'a hydro_host::application::MetricDelta {
    comparison
        .metric_deltas
        .iter()
        .find(|delta| delta.metric_key == key)
        .unwrap_or_else(|| panic!("missing metric delta {key}"))
}

fn epanet_pipe_upgrade_plan() -> PatchPlan {
    PatchPlan {
        operations: vec![PatchOperation::UpgradeDiameter {
            selector: ElementSelector::ByIds(vec!["P".into()]),
            series: K9.into(),
            step: 2,
            use_inner_diameter: false,
            update_roughness: false,
        }],
    }
}

fn swmm_conduit_upgrade_plan() -> PatchPlan {
    PatchPlan {
        operations: vec![PatchOperation::UpgradeDiameter {
            selector: ElementSelector::ByIds(vec!["ROUND".into()]),
            series: RC_II.into(),
            step: 1,
            use_inner_diameter: true,
            update_roughness: false,
        }],
    }
}

fn extended_price_book() -> PriceBook {
    let mut book = PriceBook::sample_reference();
    for (spec_id, material, install) in [("K9-80", 100.0, 40.0), ("RC-II-1200", 700.0, 250.0)] {
        if book.lookup(spec_id).is_none() {
            book.entries.push(PriceEntry {
                spec_id: spec_id.into(),
                material_price_cny_per_m: UnitPriceCnyPerM(material),
                install_price_cny_per_m: UnitPriceCnyPerM(install),
            });
        }
    }
    book
}

#[test]
fn epanet_low_pressure_branch_upgrade_eval_and_cost_comparison_e2e() {
    let root = Root::new("epanet-low");
    let catalog = PipeCatalog::default();
    let ruleset = RuleSet::cn_gb_baseline();
    let price_book = PriceBook::sample_reference();
    let options = RunOptions::default();

    let service = WorkspaceService::open(&root.0, worker().to_path_buf()).unwrap();
    let (project, root_scenario) = service
        .create_project_from_inp(
            "低水压管段升径",
            &fixture("0a2", "low.inp"),
            ScenarioType::Normal,
            "0B1 基准工况",
        )
        .unwrap();

    let baseline = service
        .run_scenario(
            &root_scenario.scenario_id,
            &options,
            &ruleset,
            &price_book,
            &catalog,
        )
        .unwrap();
    assert_eq!(
        baseline.evaluation.summary.execution,
        ExecutionStatus::Success
    );
    assert_eq!(baseline.evaluation.summary.numerical, NumericalHealth::Warn);
    assert_eq!(
        baseline.evaluation.summary.compliance,
        EngineeringCompliance::Violation
    );
    assert_eq!(
        baseline.evaluation.summary.data,
        DataSufficiency::Unverified
    );
    let baseline_pressure = outcome(&baseline.evaluation, "water.min_service_pressure");
    assert_eq!(baseline_pressure.status, RuleOutcomeStatus::Violation);
    assert!(baseline_pressure.observed_value.unwrap() < 0.0);

    let plan = epanet_pipe_upgrade_plan();
    let preview = service
        .preview_scenario_patch(
            &root_scenario.scenario_id,
            &plan,
            &catalog,
            None,
            &price_book,
        )
        .unwrap();
    assert_eq!(
        preview.base_cost.completeness,
        CostCompleteness::MissingPrices
    );
    assert_eq!(preview.target_cost.completeness, CostCompleteness::Complete);
    assert!(preview.cost_comparison.delta_cost_cny > 0.0);

    let mut tampered = preview.preview.clone();
    tampered.base_document_hash.push_str("-tampered");
    let drift_error = service
        .branch_scenario(
            &root_scenario.scenario_id,
            "篡改预览",
            ScenarioType::Normal,
            &plan,
            &tampered,
            &catalog,
            "应被漂移拦截",
        )
        .unwrap_err()
        .to_string();
    assert!(
        drift_error.contains("base document drift"),
        "unexpected drift error: {drift_error}"
    );

    let child = service
        .branch_scenario(
            &root_scenario.scenario_id,
            "P 升径 K9 DN150",
            ScenarioType::Normal,
            &plan,
            &preview.preview,
            &catalog,
            "0B1 子工况",
        )
        .unwrap();
    let upgraded = service
        .run_scenario(
            &child.scenario_id,
            &options,
            &ruleset,
            &price_book,
            &catalog,
        )
        .unwrap();
    assert_eq!(
        upgraded.evaluation.summary.execution,
        ExecutionStatus::Success
    );
    assert_eq!(upgraded.evaluation.summary.numerical, NumericalHealth::Pass);
    assert_eq!(
        upgraded.evaluation.summary.compliance,
        EngineeringCompliance::Compliant
    );
    let upgraded_pressure = outcome(&upgraded.evaluation, "water.min_service_pressure");
    assert_eq!(upgraded_pressure.status, RuleOutcomeStatus::Compliant);
    let min_pressure = upgraded_pressure.observed_value.unwrap();
    assert!(
        min_pressure > 140_000.0,
        "minimum pressure {min_pressure} Pa must exceed 140000 Pa"
    );

    let comparison = service
        .compare_scenarios(
            &root_scenario.scenario_id,
            &child.scenario_id,
            &catalog,
            None,
            &price_book,
        )
        .unwrap();
    assert!(
        metric_delta(&comparison, "water.min_pressure_pa")
            .delta
            .unwrap()
            > 0.0
    );
    let pressure_change = comparison
        .rule_changes
        .iter()
        .find(|change| change.rule_id == "water.min_service_pressure")
        .expect("pressure rule change");
    assert_eq!(
        pressure_change.base_status,
        Some(RuleOutcomeStatus::Violation)
    );
    assert_eq!(
        pressure_change.target_status,
        Some(RuleOutcomeStatus::Compliant)
    );
    assert!(comparison.cost_comparison.delta_cost_cny > 0.0);
    assert_eq!(
        comparison.cost_comparison.base_completeness,
        CostCompleteness::MissingPrices
    );
    assert_eq!(
        comparison.cost_comparison.target_completeness,
        CostCompleteness::Complete
    );

    drop(service);
    let reopened = WorkspaceService::open(&root.0, worker().to_path_buf()).unwrap();
    assert!(!reopened.sqlite_version().unwrap().is_empty());
    let projects = reopened.list_projects().unwrap();
    assert!(
        projects
            .iter()
            .any(|candidate| candidate.project_id == project.project_id)
    );

    let tree = reopened.list_scenario_tree(&project.project_id).unwrap();
    assert_eq!(tree.len(), 1);
    let root_node = &tree[0];
    assert_eq!(root_node.scenario.scenario_id, root_scenario.scenario_id);
    assert!(root_node.latest_run.is_some());
    assert!(root_node.latest_evaluation.is_some());
    assert!(root_node.latest_cost.is_some());
    assert_eq!(root_node.children.len(), 1);
    let child_node = &root_node.children[0];
    assert_eq!(child_node.scenario.scenario_id, child.scenario_id);
    let latest = child_node
        .latest_evaluation
        .as_ref()
        .expect("restored child evaluation");
    assert_eq!(latest.summary.execution, ExecutionStatus::Success);
    assert_eq!(latest.summary.numerical, NumericalHealth::Pass);
    assert_eq!(latest.summary.compliance, EngineeringCompliance::Compliant);
    assert_eq!(latest.summary.data, DataSufficiency::Unverified);
    let latest_cost = child_node
        .latest_cost
        .as_ref()
        .expect("restored child cost");
    assert_eq!(latest_cost.completeness, CostCompleteness::Complete);
    assert!(latest_cost.total_cost_cny > 0.0);

    let events = reopened.list_events_after(0, 100).unwrap();
    assert!(!events.is_empty());
    assert!(
        events
            .windows(2)
            .all(|pair| pair[0].event_id < pair[1].event_id)
    );
    for event_type in [
        "project.created",
        "scenario.branched",
        "run.started",
        "run.finished",
    ] {
        assert!(
            events.iter().any(|event| event.event_type == event_type),
            "missing event {event_type}"
        );
    }
}

#[test]
fn swmm_partial_fill_uses_h_over_d_and_refuses_1d_road_ponding_e2e() {
    let root = Root::new("swmm-partial");
    let catalog = PipeCatalog::default();
    let ruleset = RuleSet::cn_gb_baseline();
    let price_book = extended_price_book();
    let options = RunOptions::default();

    let service = WorkspaceService::open(&root.0, worker().to_path_buf()).unwrap();
    let (_project, root_scenario) = service
        .create_project_from_inp(
            "部分充满度与地表边界",
            &fixture("0a3", "partial.inp"),
            ScenarioType::DrainageCheck,
            "0B1 基准工况",
        )
        .unwrap();

    let baseline = service
        .run_scenario(
            &root_scenario.scenario_id,
            &options,
            &ruleset,
            &price_book,
            &catalog,
        )
        .unwrap();
    assert_eq!(
        baseline.evaluation.summary.execution,
        ExecutionStatus::Success
    );
    let fill = outcome(&baseline.evaluation, "drainage.sewer_fill_dn1000_plus");
    let fill_value = fill.observed_value.unwrap();
    assert!(
        (0.74..0.76).contains(&fill_value),
        "expected h/D around 0.7501, got {fill_value}"
    );
    assert!(
        (fill_value - 0.750095).abs() < 0.001,
        "must use h/D rather than area ratio 0.8045, got {fill_value}"
    );
    assert_eq!(fill.status, RuleOutcomeStatus::Violation);
    let ponding = outcome(&baseline.evaluation, "drainage.road_ponding_depth");
    assert_eq!(ponding.status, RuleOutcomeStatus::Unknown);
    assert!(
        ponding.reason.contains("缺乏地表地形") || ponding.reason.contains("无法判定"),
        "unexpected ponding reason: {}",
        ponding.reason
    );
    assert_eq!(
        outcome(&baseline.evaluation, "water_quality.continuity_applicable").status,
        RuleOutcomeStatus::NotApplicable
    );

    let plan = swmm_conduit_upgrade_plan();
    let preview = service
        .preview_scenario_patch(
            &root_scenario.scenario_id,
            &plan,
            &catalog,
            None,
            &price_book,
        )
        .unwrap();
    assert_eq!(preview.base_cost.completeness, CostCompleteness::Complete);
    assert_eq!(preview.target_cost.completeness, CostCompleteness::Complete);
    let child = service
        .branch_scenario(
            &root_scenario.scenario_id,
            "ROUND 升径 RC-II DN1200",
            ScenarioType::DrainageCheck,
            &plan,
            &preview.preview,
            &catalog,
            "0B1 子工况",
        )
        .unwrap();
    let upgraded = service
        .run_scenario(
            &child.scenario_id,
            &options,
            &ruleset,
            &price_book,
            &catalog,
        )
        .unwrap();
    assert_eq!(
        upgraded.evaluation.summary.execution,
        ExecutionStatus::Success
    );
    let upgraded_fill = outcome(&upgraded.evaluation, "drainage.sewer_fill_dn1000_plus");
    let upgraded_value = upgraded_fill.observed_value.unwrap();
    assert!(
        (0.52..0.55).contains(&upgraded_value),
        "expected upgraded h/D around 0.5354, got {upgraded_value}"
    );
    assert_eq!(upgraded_fill.status, RuleOutcomeStatus::Compliant);
    assert_eq!(
        outcome(&upgraded.evaluation, "drainage.road_ponding_depth").status,
        RuleOutcomeStatus::Unknown
    );
    assert_eq!(
        upgraded.evaluation.summary.compliance,
        EngineeringCompliance::Unknown
    );
    assert_eq!(
        upgraded.evaluation.summary.data,
        DataSufficiency::Incomplete
    );

    let comparison = service
        .compare_scenarios(
            &root_scenario.scenario_id,
            &child.scenario_id,
            &catalog,
            None,
            &price_book,
        )
        .unwrap();
    assert!(
        metric_delta(&comparison, "drainage.max_relative_water_depth")
            .delta
            .unwrap()
            < 0.0
    );
    assert!(comparison.cost_comparison.delta_cost_cny > 0.0);
    assert_eq!(
        comparison.cost_comparison.base_completeness,
        CostCompleteness::Complete
    );
    assert_eq!(
        comparison.cost_comparison.target_completeness,
        CostCompleteness::Complete
    );
}

#[test]
fn swmm_example1_design_storm_and_continuity_health_e2e() {
    let root = Root::new("swmm-example1");
    let catalog = PipeCatalog::default();
    let ruleset = RuleSet::cn_gb_baseline();
    let price_book = PriceBook::sample_reference();
    let options = RunOptions {
        capabilities: ModelCapabilities {
            has_1d_network: true,
            has_surface_2d_coupling: false,
            is_calibrated: false,
            water_quality_enabled: true,
            has_ground_elevation_data: false,
            accident_baseline_demand_m3s: None,
        },
        ..RunOptions::default()
    };

    let service = WorkspaceService::open(&root.0, worker().to_path_buf()).unwrap();
    let (_project, scenario) = service
        .create_project_from_inp(
            "Example1 设计暴雨",
            &fixture("0a4", "Example1.inp"),
            ScenarioType::DesignStorm,
            "0B1 设计暴雨工况",
        )
        .unwrap();
    let run = service
        .run_scenario(
            &scenario.scenario_id,
            &options,
            &ruleset,
            &price_book,
            &catalog,
        )
        .unwrap();
    assert_eq!(run.evaluation.summary.execution, ExecutionStatus::Success);
    assert_eq!(run.evaluation.summary.numerical, NumericalHealth::Pass);
    assert_eq!(
        outcome(&run.evaluation, "water_quality.continuity_applicable").status,
        RuleOutcomeStatus::Compliant
    );
    assert_eq!(
        outcome(&run.evaluation, "drainage.road_ponding_depth").status,
        RuleOutcomeStatus::Unknown
    );
    assert_eq!(run.evaluation.summary.data, DataSufficiency::Incomplete);
}

#[test]
fn failed_run_evidence_is_preserved_and_not_overwritten_e2e() {
    let root = Root::new("failed-run");
    let catalog = PipeCatalog::default();
    let ruleset = RuleSet::cn_gb_baseline();
    let price_book = PriceBook::sample_reference();
    let options = RunOptions::default();

    let missing_worker = root.0.join("missing-worker.exe");
    let failing_service = WorkspaceService::open(&root.0, missing_worker).unwrap();
    let (_project, scenario) = failing_service
        .create_project_from_inp(
            "失败证据保留",
            &fixture("0a2", "low.inp"),
            ScenarioType::Normal,
            "0B1 失败运行",
        )
        .unwrap();
    let failed = failing_service
        .run_scenario(
            &scenario.scenario_id,
            &options,
            &ruleset,
            &price_book,
            &catalog,
        )
        .unwrap();
    assert_eq!(failed.run.status, "failed");
    assert_eq!(failed.evaluation.summary.execution, ExecutionStatus::Failed);
    assert_eq!(
        failed.evaluation.summary.numerical,
        NumericalHealth::Unknown
    );
    assert_eq!(
        failed.evaluation.summary.compliance,
        EngineeringCompliance::Unknown
    );
    assert!(failed.run.error_message.is_some());
    drop(failing_service);

    let reopened = WorkspaceService::open(&root.0, worker().to_path_buf()).unwrap();
    let succeeded = reopened
        .run_scenario(
            &scenario.scenario_id,
            &options,
            &ruleset,
            &price_book,
            &catalog,
        )
        .unwrap();
    assert_eq!(succeeded.run.status, "success");
    assert_ne!(succeeded.run.run_id, failed.run.run_id);

    let runs = reopened
        .list_runs_by_scenario(&scenario.scenario_id)
        .unwrap();
    assert_eq!(runs.len(), 2);
    assert!(runs.iter().any(|run| {
        run.run_id == failed.run.run_id && run.status == "failed" && run.error_message.is_some()
    }));
    assert!(
        runs.iter()
            .any(|run| run.run_id == succeeded.run.run_id && run.status == "success")
    );
}
