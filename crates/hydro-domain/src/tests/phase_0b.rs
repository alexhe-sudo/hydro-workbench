use crate::{
    catalog::{K9, PipeCatalog, RC_II},
    cost::{CostChangeKind, CostCompleteness, PriceBook, compare_costs, estimate_model_cost},
    domain_schemas,
    evaluation::{
        ContinuityReading, EpanetNumericalSnapshot, EvaluationInput, EvaluationReport,
        MetricObservation, ModelCapabilities, NumericalPolicy, RuleOutcome, SwmmNumericalSnapshot,
        evaluate,
    },
    facts::{
        DataSufficiency, EngineeringCompliance, ExecutionStatus, ExtremeSource, NumericalHealth,
    },
    inp::InpDocument,
    model::{DemandModel, HydroModel},
    phase_0b_schemas,
    report::{
        ChartKind, ChartReferenceLine, ChartSeries, ComparisonMetricRowView,
        ComparisonRuleChangeRowView, CostSummaryView, EvidenceTraceItem, FigureSpec,
        FormattedQuantity, FourAxisSummaryView, ReportMetadata, ReportViewModel, RuleCheckRowView,
        ScenarioComparisonView, format_currency_cny, format_fixed, format_metric_display,
        format_time_seconds,
    },
    rules::{Discipline, RuleOutcomeStatus, RuleSet, ScenarioType},
    units::{DiameterMm, FlowM3S, LengthM, NominalDnMm, UnitPriceCnyPerM},
};

const RULES_JSON: &str = include_str!("../../../../templates/rules/cn-gb-baseline.json");
const PRICES_JSON: &str = include_str!("../../../../templates/rules/price-book-sample.json");

fn base_input(discipline: Discipline, scenario_type: ScenarioType) -> EvaluationInput {
    EvaluationInput {
        discipline,
        scenario_type,
        execution: ExecutionStatus::Success,
        capabilities: ModelCapabilities {
            has_1d_network: true,
            has_surface_2d_coupling: false,
            is_calibrated: false,
            water_quality_enabled: false,
            has_ground_elevation_data: false,
            accident_baseline_demand_m3s: None,
        },
        epanet_numerical: None,
        swmm_numerical: None,
        observations: Vec::new(),
        missing_circular_depths: None,
    }
}

fn observe(metric_key: &str, value: f64) -> MetricObservation {
    MetricObservation {
        metric_key: metric_key.into(),
        value,
        unit: String::new(),
        element_id: None,
        time_seconds: None,
        source: ExtremeSource::InternalStepPeak,
        diameter_mm: None,
    }
}

fn observe_dn(metric_key: &str, value: f64, diameter_mm: f64) -> MetricObservation {
    let mut observation = observe(metric_key, value);
    observation.diameter_mm = Some(DiameterMm(diameter_mm));
    observation
}

fn epanet_snapshot(emitter_excluded: bool) -> EpanetNumericalSnapshot {
    EpanetNumericalSnapshot {
        demand_model: DemandModel::Dda,
        warnings: Vec::new(),
        has_negative_pressure: false,
        has_unconverged_warning: false,
        emitter_excluded_for_customer_demand: emitter_excluded,
    }
}

fn run(input: &EvaluationInput) -> EvaluationReport {
    evaluate(
        input,
        &RuleSet::cn_gb_baseline(),
        &NumericalPolicy::default(),
    )
}

fn compliant_water_report() -> EvaluationReport {
    let mut input = base_input(Discipline::WaterSupply, ScenarioType::Normal);
    input.capabilities.is_calibrated = true;
    input.epanet_numerical = Some(epanet_snapshot(true));
    input.observations = vec![
        observe("water.min_pressure_pa", 200_000.0),
        observe("water.max_pressure_pa", 500_000.0),
        observe("water.max_velocity_ms", 1.5),
    ];
    run(&input)
}

fn outcome<'a>(report: &'a EvaluationReport, rule_id: &str) -> &'a RuleOutcome {
    report
        .rule_outcomes
        .iter()
        .find(|outcome| outcome.rule_id == rule_id)
        .unwrap_or_else(|| panic!("missing rule outcome {rule_id}"))
}

fn swmm_input(readings: [ContinuityReading; 3]) -> EvaluationInput {
    let [runoff_err, flow_err, qual_err] = readings;
    let mut input = base_input(Discipline::Drainage, ScenarioType::DrainageCheck);
    input.swmm_numerical = Some(SwmmNumericalSnapshot {
        runoff_err,
        flow_err,
        qual_err,
        verification_issue: None,
    });
    input
}

fn model(raw: &str) -> HydroModel {
    HydroModel::from_document(&InpDocument::parse(raw).unwrap()).unwrap()
}

fn price_book_json(material: &str, install: &str) -> String {
    format!(
        r#"{{"price_book_id":"test","currency":"CNY","source":"test","effective_date":"2026-01-01","entries":[{{"spec_id":"X","material_price_cny_per_m":{material},"install_price_cny_per_m":{install}}}]}}"#
    )
}

#[test]
fn baseline_rules_and_price_book_match_templates_round_trip() {
    let baseline = RuleSet::cn_gb_baseline();
    let template_rules = RuleSet::from_json_str(RULES_JSON).unwrap();
    assert_eq!(baseline, template_rules);
    assert_eq!(
        RuleSet::from_json_str(&serde_json::to_string(&baseline).unwrap()).unwrap(),
        baseline
    );
    assert_eq!(
        baseline
            .rules
            .iter()
            .find(|rule| rule.rule_id == "drainage.max_scour_velocity")
            .unwrap()
            .name,
        "排水管道最大设计流速（防冲刷）"
    );

    let prices = PriceBook::sample_reference();
    let template_prices = PriceBook::from_json_str(PRICES_JSON).unwrap();
    assert_eq!(prices, template_prices);
    assert_eq!(
        PriceBook::from_json_str(&serde_json::to_string(&prices).unwrap()).unwrap(),
        prices
    );
    assert_eq!(
        prices.lookup("k9-300").map(|entry| &entry.spec_id),
        Some(&"K9-300".to_string())
    );
}

#[test]
fn price_book_rejects_negative_non_finite_and_non_numeric_prices() {
    for (material, install) in [
        ("-1.0", "1.0"),
        ("1.0", "-1.0"),
        ("NaN", "1.0"),
        ("1.0", "NaN"),
        ("1e999", "1.0"),
        ("1.0", "1e999"),
        ("\"free\"", "1.0"),
        ("1.0", "null"),
    ] {
        assert!(
            PriceBook::from_json_str(&price_book_json(material, install)).is_err(),
            "material={material}, install={install}"
        );
    }
    assert!(PriceBook::from_json_str(&price_book_json("0.0", "1.0")).is_ok());
}

#[test]
fn execution_failure_keeps_numerical_and_compliance_unknown() {
    for execution in [ExecutionStatus::Failed, ExecutionStatus::TimedOut] {
        let mut input = base_input(Discipline::WaterSupply, ScenarioType::Normal);
        input.execution = execution;
        input.epanet_numerical = Some(epanet_snapshot(true));
        input.observations = vec![
            observe("water.min_pressure_pa", 140000.0),
            observe("water.max_pressure_pa", 500000.0),
            observe("water.max_velocity_ms", 1.5),
        ];
        let report = run(&input);
        assert_eq!(report.summary.execution, execution);
        assert_eq!(report.summary.numerical, NumericalHealth::Unknown);
        assert_eq!(report.summary.compliance, EngineeringCompliance::Unknown);
        assert!(report.rule_outcomes.is_empty());
    }
}

#[test]
fn epanet_converged_underpressure_is_warn_violation_unverified() {
    let mut input = base_input(Discipline::WaterSupply, ScenarioType::Normal);
    let mut snapshot = epanet_snapshot(true);
    snapshot.warnings = vec!["节点欠压".into()];
    snapshot.has_negative_pressure = true;
    input.epanet_numerical = Some(snapshot);
    input.observations = vec![
        observe("water.min_pressure_pa", 100000.0),
        observe("water.max_pressure_pa", 500000.0),
        observe("water.max_velocity_ms", 1.5),
    ];

    let report = run(&input);
    assert_eq!(report.summary.execution, ExecutionStatus::Success);
    assert_eq!(report.summary.numerical, NumericalHealth::Warn);
    assert_eq!(report.summary.compliance, EngineeringCompliance::Violation);
    assert_eq!(report.summary.data, DataSufficiency::Unverified);
    assert_eq!(
        outcome(&report, "water.min_service_pressure").status,
        RuleOutcomeStatus::Violation
    );
}

#[test]
fn epanet_accident_supply_ratio_requires_emitter_basis_and_baseline() {
    let mut cases = Vec::new();

    let mut compliant = base_input(Discipline::WaterSupply, ScenarioType::Accident);
    compliant.capabilities.accident_baseline_demand_m3s = Some(FlowM3S(1.0));
    compliant.epanet_numerical = Some(epanet_snapshot(true));
    compliant.observations = vec![
        observe("water.accident_supply_ratio", 0.72),
        observe("water.max_pressure_pa", 500000.0),
    ];
    cases.push((
        compliant,
        RuleOutcomeStatus::Compliant,
        EngineeringCompliance::Compliant,
        None,
    ));

    let mut violation = base_input(Discipline::WaterSupply, ScenarioType::Accident);
    violation.capabilities.accident_baseline_demand_m3s = Some(FlowM3S(1.0));
    violation.epanet_numerical = Some(epanet_snapshot(true));
    violation.observations = vec![
        observe("water.accident_supply_ratio", 0.65),
        observe("water.max_pressure_pa", 500000.0),
    ];
    cases.push((
        violation,
        RuleOutcomeStatus::Violation,
        EngineeringCompliance::Violation,
        None,
    ));

    let mut missing_baseline = base_input(Discipline::WaterSupply, ScenarioType::Accident);
    missing_baseline.epanet_numerical = Some(epanet_snapshot(true));
    missing_baseline.observations = vec![
        observe("water.accident_supply_ratio", 0.72),
        observe("water.max_pressure_pa", 500000.0),
    ];
    cases.push((
        missing_baseline,
        RuleOutcomeStatus::Unknown,
        EngineeringCompliance::Unknown,
        Some("事故基准水量"),
    ));

    let mut emitter_unconfirmed = base_input(Discipline::WaterSupply, ScenarioType::Accident);
    emitter_unconfirmed
        .capabilities
        .accident_baseline_demand_m3s = Some(FlowM3S(1.0));
    emitter_unconfirmed.epanet_numerical = Some(epanet_snapshot(false));
    emitter_unconfirmed.observations = vec![
        observe("water.accident_supply_ratio", 0.72),
        observe("water.max_pressure_pa", 500000.0),
    ];
    cases.push((
        emitter_unconfirmed,
        RuleOutcomeStatus::Unknown,
        EngineeringCompliance::Unknown,
        Some("emitter"),
    ));

    for (input, expected_rule, expected_summary, expected_reason) in cases {
        let report = run(&input);
        let accident = outcome(&report, "water.accident_supply_ratio");
        assert_eq!(accident.status, expected_rule);
        assert_eq!(report.summary.compliance, expected_summary);
        if let Some(expected_reason) = expected_reason {
            assert!(
                accident.reason.contains(expected_reason),
                "{}",
                accident.reason
            );
        }
    }
}

#[test]
fn swmm_continuity_error_thresholds_and_missing_data() {
    let pass = run(&swmm_input([
        ContinuityReading::Measured(1.5),
        ContinuityReading::NotApplicable,
        ContinuityReading::NotApplicable,
    ]));
    assert_eq!(pass.summary.numerical, NumericalHealth::Pass);

    let warn = run(&swmm_input([
        ContinuityReading::Measured(3.0),
        ContinuityReading::NotApplicable,
        ContinuityReading::NotApplicable,
    ]));
    assert_eq!(warn.summary.numerical, NumericalHealth::Warn);

    let fail = run(&swmm_input([
        ContinuityReading::Measured(6.0),
        ContinuityReading::NotApplicable,
        ContinuityReading::NotApplicable,
    ]));
    assert_eq!(fail.summary.numerical, NumericalHealth::Fail);

    let unknown = run(&swmm_input([
        ContinuityReading::Unknown,
        ContinuityReading::NotApplicable,
        ContinuityReading::NotApplicable,
    ]));
    assert_eq!(unknown.summary.numerical, NumericalHealth::Unknown);

    let all_not_applicable = run(&swmm_input([
        ContinuityReading::NotApplicable,
        ContinuityReading::NotApplicable,
        ContinuityReading::NotApplicable,
    ]));
    assert_eq!(
        all_not_applicable.summary.numerical,
        NumericalHealth::Unknown
    );
    assert!(
        all_not_applicable
            .numerical
            .reasons
            .iter()
            .any(|reason| reason.contains("NotApplicable"))
    );

    let nan = run(&swmm_input([
        ContinuityReading::Measured(f64::NAN),
        ContinuityReading::NotApplicable,
        ContinuityReading::NotApplicable,
    ]));
    assert_eq!(nan.summary.numerical, NumericalHealth::Fail);
    assert!(
        nan.numerical
            .reasons
            .iter()
            .any(|reason| reason.contains("非有限"))
    );

    let warn_with_unknown = run(&swmm_input([
        ContinuityReading::Measured(3.0),
        ContinuityReading::Unknown,
        ContinuityReading::NotApplicable,
    ]));
    assert_eq!(warn_with_unknown.summary.numerical, NumericalHealth::Warn);
    assert!(
        warn_with_unknown
            .numerical
            .reasons
            .iter()
            .any(|reason| reason.contains("flow_err") && reason.contains("未知"))
    );
}

#[test]
fn swmm_invalid_numerical_policy_is_unknown() {
    let input = swmm_input([
        ContinuityReading::Measured(1.0),
        ContinuityReading::Measured(1.0),
        ContinuityReading::Measured(1.0),
    ]);
    for (warn, fail) in [
        (f64::NAN, 5.0),
        (1.0, f64::NAN),
        (-1.0, 5.0),
        (1.0, -1.0),
        (3.0, 2.0),
        (f64::INFINITY, 5.0),
        (1.0, f64::INFINITY),
    ] {
        let policy = NumericalPolicy {
            swmm_continuity_warn_pct: warn,
            swmm_continuity_fail_pct: fail,
            policy_note: "invalid test policy".into(),
        };
        let report = evaluate(&input, &RuleSet::cn_gb_baseline(), &policy);
        assert_eq!(
            report.summary.numerical,
            NumericalHealth::Unknown,
            "warn={warn:?}, fail={fail:?}"
        );
    }
}

#[test]
fn water_quality_rules_require_water_quality_capability() {
    let mut input = base_input(Discipline::Drainage, ScenarioType::DrainageCheck);
    input.observations = vec![observe("swmm.quality_continuity_err_pct", 1.0)];
    let report = run(&input);
    let quality = outcome(&report, "water_quality.continuity_applicable");
    assert_eq!(quality.status, RuleOutcomeStatus::NotApplicable);
    assert!(quality.reason.contains("未启用水质模块"));
}

#[test]
fn sewer_fill_uses_h_over_d_bands_not_wetted_area_ratio() {
    let mut dn300 = base_input(Discipline::Drainage, ScenarioType::DrainageCheck);
    dn300.observations = vec![
        observe_dn("drainage.max_relative_water_depth", 0.68, 300.0),
        observe_dn("drainage.wetted_area_ratio", 0.50, 300.0),
    ];
    let report = run(&dn300);
    assert_eq!(
        outcome(&report, "drainage.sewer_fill_dn200_300").status,
        RuleOutcomeStatus::Violation
    );

    let mut dn600 = base_input(Discipline::Drainage, ScenarioType::DrainageCheck);
    dn600.observations = vec![
        observe_dn("drainage.max_relative_water_depth", 0.68, 600.0),
        observe_dn("drainage.wetted_area_ratio", 0.95, 600.0),
    ];
    let report = run(&dn600);
    assert_eq!(
        outcome(&report, "drainage.sewer_fill_dn500_900").status,
        RuleOutcomeStatus::Compliant
    );

    let mut wetted_only = base_input(Discipline::Drainage, ScenarioType::DrainageCheck);
    wetted_only.observations = vec![observe_dn("drainage.wetted_area_ratio", 0.99, 300.0)];
    let report = run(&wetted_only);
    let fill = outcome(&report, "drainage.sewer_fill_dn200_300");
    assert_eq!(fill.status, RuleOutcomeStatus::Unknown);
    assert!(fill.reason.contains("drainage.max_relative_water_depth"));
}

#[test]
fn missing_surface_2d_keeps_road_ponding_unknown_with_disclaimer() {
    let mut input = base_input(Discipline::Drainage, ScenarioType::DesignStorm);
    input.observations = vec![
        observe("drainage.min_design_velocity_ms", 1.0),
        observe("drainage.max_velocity_ms", 1.0),
        observe("drainage.max_node_flooding_rate_m3s", 0.0),
        observe("drainage.road_ponding_depth_m", 0.10),
    ];

    let report = run(&input);
    let ponding = outcome(&report, "drainage.road_ponding_depth");
    assert_eq!(ponding.status, RuleOutcomeStatus::Unknown);
    assert!(ponding.reason.contains("缺乏地表地形与二维漫流数据"));
    assert!(ponding.requires_human_review);
    assert_eq!(report.summary.compliance, EngineeringCompliance::Unknown);
}

#[test]
fn non_finite_observation_is_rejected_as_unknown() {
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut input = base_input(Discipline::WaterSupply, ScenarioType::Normal);
        input.epanet_numerical = Some(epanet_snapshot(true));
        input.observations = vec![
            observe("water.min_pressure_pa", value),
            observe("water.max_pressure_pa", 500000.0),
            observe("water.max_velocity_ms", 1.5),
        ];

        let report = run(&input);
        let pressure = outcome(&report, "water.min_service_pressure");
        assert_eq!(pressure.status, RuleOutcomeStatus::Unknown, "{value}");
        assert!(pressure.reason.contains("非有限"), "{}", pressure.reason);
        assert_ne!(report.summary.compliance, EngineeringCompliance::Compliant);
    }
}

#[test]
fn cost_estimate_complete_and_partial_pricing_never_zeroes_missing() {
    let catalog = PipeCatalog::default();
    let prices = PriceBook::sample_reference();

    let complete_model = model("[OPTIONS]\nUNITS LPS\n[PIPES]\nP1 A B 100 300 120\n");
    let complete = estimate_model_cost(&complete_model, &catalog, K9, &prices);
    assert_eq!(complete.completeness, CostCompleteness::Complete);
    assert_eq!(complete.total_length_m, LengthM(100.0));
    assert_eq!(complete.priced_length_m, LengthM(100.0));
    assert_eq!(complete.unpriced_length_m, LengthM(0.0));
    assert_eq!(complete.total_cost_cny, 33000.0);
    assert!(complete.unpriced_elements.is_empty());
    let item = &complete.items[0];
    assert_eq!(item.matched_spec_id.as_deref(), Some("K9-300"));
    assert_eq!(item.nominal_dn_mm, Some(NominalDnMm(300)));
    assert_eq!(item.unit_price_cny_per_m, Some(UnitPriceCnyPerM(330.0)));
    assert_eq!(item.total_cny, Some(33000.0));
    assert_eq!(complete.by_spec.len(), 1);
    assert_eq!(complete.by_spec[0].pipe_count, 1);
    assert_eq!(complete.by_spec[0].total_length_m, LengthM(100.0));
    assert_eq!(complete.by_spec[0].subtotal_cny, Some(33000.0));

    let partial_model =
        model("[OPTIONS]\nUNITS LPS\n[PIPES]\nP1 A B 100 300 120\nP2 B C 50 350 120\n");
    let partial = estimate_model_cost(&partial_model, &catalog, K9, &prices);
    assert_eq!(partial.completeness, CostCompleteness::Partial);
    assert_eq!(partial.total_length_m, LengthM(150.0));
    assert_eq!(partial.priced_length_m, LengthM(100.0));
    assert_eq!(partial.unpriced_length_m, LengthM(50.0));
    assert_eq!(partial.total_cost_cny, 33000.0);
    assert_eq!(partial.unpriced_elements, vec!["P2".to_string()]);
    assert_eq!(partial.items[1].matched_spec_id.as_deref(), Some("K9-350"));
    assert_eq!(partial.items[1].unit_price_cny_per_m, None);
    assert_eq!(partial.items[1].total_cny, None);
    let missing = partial
        .by_spec
        .iter()
        .find(|summary| summary.spec_id == "K9-350")
        .unwrap();
    assert_eq!(missing.subtotal_cny, None);
}

#[test]
fn cost_estimates_swmm_non_circular_sections_and_parallel_barrels() {
    let swmm_model = model(
        "[OPTIONS]\nFLOW_UNITS CMS\n[CONDUITS]\nC1 J1 J2 10 0.013\nC2 J1 J2 20 0.013\n[XSECTIONS]\nC1 CIRCULAR 0.3 0 0 0 2\nC2 RECT_CLOSED 0.3 1 0 0 2\n",
    );
    let estimate = estimate_model_cost(
        &swmm_model,
        &PipeCatalog::default(),
        RC_II,
        &PriceBook::sample_reference(),
    );

    assert_eq!(estimate.completeness, CostCompleteness::Partial);
    assert_eq!(estimate.total_length_m, LengthM(60.0));
    assert_eq!(estimate.priced_length_m, LengthM(20.0));
    assert_eq!(estimate.unpriced_length_m, LengthM(40.0));
    assert_eq!(estimate.total_cost_cny, 3200.0);
    assert_eq!(estimate.unpriced_elements, vec!["C2".to_string()]);

    let circular = &estimate.items[0];
    assert_eq!(circular.element_id, "C1");
    assert_eq!(circular.length_m, LengthM(20.0));
    assert_eq!(circular.matched_spec_id.as_deref(), Some("RC-II-300"));
    assert_eq!(circular.unit_price_cny_per_m, Some(UnitPriceCnyPerM(160.0)));
    assert_eq!(circular.total_cny, Some(3200.0));

    let rectangular = &estimate.items[1];
    assert_eq!(rectangular.element_id, "C2");
    assert_eq!(rectangular.length_m, LengthM(40.0));
    assert_eq!(rectangular.matched_spec_id, None);
    assert_eq!(rectangular.total_cny, None);
    assert!(
        rectangular
            .unpriced_reason
            .as_deref()
            .unwrap()
            .contains("非圆形断面")
    );
}

#[test]
fn cost_comparison_after_diameter_upgrade_is_exact() {
    let catalog = PipeCatalog::default();
    let prices = PriceBook::sample_reference();
    let base = estimate_model_cost(
        &model("[OPTIONS]\nUNITS LPS\n[PIPES]\nP1 A B 100 300 120\n"),
        &catalog,
        K9,
        &prices,
    );
    let target = estimate_model_cost(
        &model("[OPTIONS]\nUNITS LPS\n[PIPES]\nP1 A B 100 400 120\n"),
        &catalog,
        K9,
        &prices,
    );

    assert_eq!(base.total_cost_cny, 33000.0);
    assert_eq!(target.total_cost_cny, 41500.0);
    let comparison = compare_costs(&base, &target);
    assert_eq!(comparison.base_total_cost_cny, 33000.0);
    assert_eq!(comparison.target_total_cost_cny, 41500.0);
    assert_eq!(comparison.delta_cost_cny, 8500.0);
    assert_eq!(comparison.delta_length_m, LengthM(0.0));
    assert_eq!(comparison.delta_priced_length_m, LengthM(0.0));
    assert_eq!(comparison.delta_unpriced_length_m, LengthM(0.0));
    assert_eq!(comparison.changes.len(), 1);

    let change = &comparison.changes[0];
    assert_eq!(change.element_id, "P1");
    assert_eq!(change.kind, CostChangeKind::Changed);
    assert_eq!(change.base_length_m, Some(LengthM(100.0)));
    assert_eq!(change.target_length_m, Some(LengthM(100.0)));
    assert_eq!(change.delta_length_m, Some(LengthM(0.0)));
    assert_eq!(change.base_spec_id.as_deref(), Some("K9-300"));
    assert_eq!(change.target_spec_id.as_deref(), Some("K9-400"));
    assert_eq!(
        change.base_unit_price_cny_per_m,
        Some(UnitPriceCnyPerM(330.0))
    );
    assert_eq!(
        change.target_unit_price_cny_per_m,
        Some(UnitPriceCnyPerM(415.0))
    );
    assert_eq!(change.base_total_cny, Some(33000.0));
    assert_eq!(change.target_total_cny, Some(41500.0));
    assert_eq!(change.delta_cost_cny, Some(8500.0));
}

#[test]
fn pipe_catalog_iter_series_is_lazy_and_matches_collected_series() {
    let catalog = PipeCatalog::default();
    let mut iter = catalog.iter_series("k9");
    let first = iter.next().unwrap();
    assert_eq!(first.spec_id, "K9-80");
    assert_eq!(iter.count(), 14);
    assert_eq!(catalog.iter_series("k9").count(), 15);

    let by_series = catalog
        .by_series("K9")
        .into_iter()
        .map(|spec| spec.spec_id.as_str())
        .collect::<Vec<_>>();
    let iterated = catalog
        .iter_series("k9")
        .map(|spec| spec.spec_id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(iterated, by_series);
}

fn assert_schema_refs(value: &serde_json::Value, root: &serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            if let Some(reference) = map.get("$ref") {
                let reference = reference.as_str().unwrap();
                let pointer = reference.strip_prefix('#').unwrap();
                assert!(root.pointer(pointer).is_some(), "{reference}");
            }
            for child in map.values() {
                assert_schema_refs(child, root);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                assert_schema_refs(item, root);
            }
        }
        _ => {}
    }
}

#[test]
fn phase_0b_schemas_export_valid_json_objects() {
    let schemas = phase_0b_schemas();
    assert_eq!(schemas.len(), 9);
    for (name, schema) in schemas {
        let tree = serde_json::to_value(schema).unwrap();
        assert!(tree.is_object(), "schema {name} must be an object");
        assert_eq!(tree["title"], name);
        assert_eq!(
            tree["$schema"],
            "https://json-schema.org/draft/2020-12/schema"
        );
        assert_schema_refs(&tree, &tree);
    }
}

#[test]
fn report_formatting_helpers_are_finite_safe_and_normalize_negative_zero() {
    assert_eq!(format_fixed(140_000.0 / 1_000_000.0, 3), "0.140");
    assert_eq!(format_fixed(0.0, 2), "0.00");
    assert_eq!(format_fixed(-0.0, 2), "0.00");
    assert_eq!(format_fixed(-0.004, 2), "0.00");
    assert_eq!(format_fixed(-0.006, 2), "-0.01");
    assert_eq!(format_fixed(12.3456, 2), "12.35");
    assert_eq!(format_fixed(f64::NAN, 3), "N/A");
    assert_eq!(format_fixed(f64::INFINITY, 3), "N/A");
    assert_eq!(format_fixed(f64::NEG_INFINITY, 3), "N/A");

    assert_eq!(format_currency_cny(12_345.67), "12,345.67");
    assert_eq!(format_currency_cny(1_234_567.891), "1,234,567.89");
    assert_eq!(format_currency_cny(1_000_000.0), "1,000,000.00");
    assert_eq!(format_currency_cny(-1_234.5), "-1,234.50");
    assert_eq!(format_currency_cny(-0.001), "0.00");
    assert_eq!(format_currency_cny(f64::NAN), "N/A");
    assert_eq!(format_currency_cny(f64::INFINITY), "N/A");
    assert_eq!(format_currency_cny(f64::NEG_INFINITY), "N/A");

    assert_eq!(format_time_seconds(28_800.0), "08:00:00");
    assert_eq!(format_time_seconds(3_661.0), "01:01:01");
    assert_eq!(format_time_seconds(0.0), "00:00:00");
    assert_eq!(format_time_seconds(3_599.6), "01:00:00");
    assert_eq!(format_time_seconds(-0.1), "N/A");
    assert_eq!(format_time_seconds(-1.0), "N/A");
    assert_eq!(format_time_seconds(f64::NAN), "N/A");
    assert_eq!(format_time_seconds(f64::INFINITY), "N/A");
}

#[test]
fn report_metric_display_maps_units_labels_and_unknown_fallback() {
    fn expected(
        value: &str,
        unit: &str,
        decimals: usize,
        label: &str,
    ) -> (String, String, usize, String) {
        (
            value.to_owned(),
            unit.to_owned(),
            decimals,
            label.to_owned(),
        )
    }

    assert_eq!(
        format_metric_display("water.min_pressure_pa", 140_000.0, "Pa"),
        expected("0.140", "MPa", 3, "最不利节点压力")
    );
    assert_eq!(
        format_metric_display("water.max_pressure_pa", 600_000.0, "Pa"),
        expected("0.600", "MPa", 3, "节点最高压力")
    );
    assert_eq!(
        format_metric_display("water.max_pressure_pa", 0.5, "MPa"),
        expected("0.500", "MPa", 3, "节点最高压力")
    );
    assert_eq!(
        format_metric_display("water.max_velocity_ms", 2.456, "m/s"),
        expected("2.46", "m/s", 2, "管段最大流速")
    );
    assert_eq!(
        format_metric_display("drainage.max_velocity_ms", 5.0, "m/s"),
        expected("5.00", "m/s", 2, "排水管段最大流速")
    );
    assert_eq!(
        format_metric_display("water.accident_supply_ratio", 0.712, ""),
        expected("71.2", "%", 1, "事故工况有效供水率（扣emitter）")
    );
    assert_eq!(
        format_metric_display("drainage.max_relative_water_depth", 0.657, "ratio"),
        expected("0.657", "h/D", 3, "管段最大充满度（h/D）")
    );
    assert_eq!(
        format_metric_display("drainage.max_flooding_rate_m3s", 0.1234, "m3/s"),
        expected("0.123", "m³/s", 3, "节点最大溢流流量")
    );
    assert_eq!(
        format_metric_display("drainage.max_node_depth_m", 3.456, "m"),
        expected("3.46", "m", 2, "节点最大水深")
    );
    assert_eq!(
        format_metric_display("drainage.road_ponding_depth_m", 0.15, "m"),
        expected("0.150", "m", 3, "道路积水深度")
    );
    assert_eq!(
        format_metric_display("drainage.qual_continuity_err_pct", -5.0, "%"),
        expected("-5.00", "%", 2, "水质连续性误差")
    );
    assert_eq!(
        format_metric_display("custom.metric", 1.23456, "kPa"),
        expected("1.235", "kPa", 3, "custom.metric")
    );
    assert_eq!(
        format_metric_display("water.min_pressure_pa", f64::NAN, "Pa"),
        expected("N/A", "MPa", 3, "最不利节点压力")
    );
    assert_eq!(
        format_metric_display("water.accident_supply_ratio", f64::INFINITY, "ratio"),
        expected("N/A", "%", 1, "事故工况有效供水率（扣emitter）")
    );
    assert_eq!(
        format_metric_display("custom.metric", f64::NEG_INFINITY, "kPa"),
        expected("N/A", "kPa", 3, "custom.metric")
    );
}

#[test]
fn four_axis_summary_preserves_independent_axes_for_compliant_and_violation() {
    let compliant_report = compliant_water_report();
    let compliant = FourAxisSummaryView::from_report(&compliant_report);
    assert_eq!(compliant.execution.status_code, "Success");
    assert_eq!(compliant.execution.status_label_zh, "成功");
    assert_eq!(compliant.numerical.status_code, "Pass");
    assert_eq!(compliant.numerical.status_label_zh, "通过");
    assert_eq!(compliant.compliance.status_code, "Compliant");
    assert_eq!(compliant.compliance.status_label_zh, "合规");
    assert_eq!(compliant.data.status_code, "Sufficient");
    assert_eq!(compliant.data.status_label_zh, "充分");
    assert_eq!(
        compliant.numerical_policy_note,
        compliant_report.numerical_policy.policy_note
    );
    assert!(compliant.has_human_review_items);
    assert!(compliant.overall_disclaimer.contains("不合并为单一 PASS"));
    assert!(!compliant.overall_disclaimer.contains("违规"));

    let mut input = base_input(Discipline::WaterSupply, ScenarioType::Normal);
    input.capabilities.is_calibrated = true;
    input.epanet_numerical = Some(epanet_snapshot(true));
    input.observations = vec![
        observe("water.min_pressure_pa", 100_000.0),
        observe("water.max_pressure_pa", 500_000.0),
        observe("water.max_velocity_ms", 1.5),
    ];
    let violation_report = run(&input);
    let violation = FourAxisSummaryView::from_report(&violation_report);
    assert_eq!(violation.execution.status_label_zh, "成功");
    assert_eq!(violation.numerical.status_label_zh, "通过");
    assert_eq!(violation.compliance.status_code, "Violation");
    assert_eq!(violation.compliance.status_label_zh, "违规");
    assert_eq!(violation.data.status_label_zh, "充分");
    assert!(violation.overall_disclaimer.contains("违规"));
    assert!(violation.overall_disclaimer.contains("整改"));
}

#[test]
fn four_axis_summary_marks_swmm_missing_terrain_unknown_and_incomplete() {
    let input = swmm_input([
        ContinuityReading::Measured(0.5),
        ContinuityReading::Measured(1.0),
        ContinuityReading::Measured(0.0),
    ]);
    assert!(!input.capabilities.has_ground_elevation_data);
    let report = run(&input);
    assert_eq!(report.summary.compliance, EngineeringCompliance::Unknown);
    assert_eq!(report.summary.data, DataSufficiency::Incomplete);
    assert_eq!(
        outcome(&report, "drainage.road_ponding_depth").status,
        RuleOutcomeStatus::Unknown
    );

    let view = FourAxisSummaryView::from_report(&report);
    assert_eq!(view.execution.status_code, "Success");
    assert_eq!(view.numerical.status_code, "Pass");
    assert_eq!(view.compliance.status_code, "Unknown");
    assert_eq!(view.compliance.status_label_zh, "未知");
    assert_ne!(view.compliance.status_label_zh, "合规");
    assert_ne!(view.compliance.status_label_zh, "通过");
    assert_eq!(view.data.status_code, "Incomplete");
    assert_eq!(view.data.status_label_zh, "不完整");
    assert_ne!(view.data.status_label_zh, "充分");
    assert!(view.has_human_review_items);
    assert!(view.overall_disclaimer.contains("未知"));
    assert!(view.overall_disclaimer.contains("不完整"));
}

#[test]
fn four_axis_summary_marks_non_success_execution_unknown_without_false_pass() {
    for (execution, code, label, disclaimer_fragment) in [
        (ExecutionStatus::Failed, "Failed", "失败", "执行状态为失败"),
        (ExecutionStatus::TimedOut, "TimedOut", "超时", "执行超时"),
        (
            ExecutionStatus::Cancelled,
            "Cancelled",
            "已取消",
            "执行已取消",
        ),
    ] {
        let mut input = base_input(Discipline::WaterSupply, ScenarioType::Normal);
        input.execution = execution;
        input.epanet_numerical = Some(epanet_snapshot(true));
        input.observations = vec![
            observe("water.min_pressure_pa", 200_000.0),
            observe("water.max_pressure_pa", 500_000.0),
            observe("water.max_velocity_ms", 1.5),
        ];
        let report = run(&input);
        let view = FourAxisSummaryView::from_report(&report);
        assert_eq!(view.execution.status_code, code);
        assert_eq!(view.execution.status_label_zh, label);
        assert_eq!(view.numerical.status_code, "Unknown");
        assert_eq!(view.numerical.status_label_zh, "未知");
        assert_eq!(view.compliance.status_code, "Unknown");
        assert_eq!(view.compliance.status_label_zh, "未知");
        assert_eq!(view.data.status_code, "Unverified");
        assert_eq!(view.data.status_label_zh, "未验证");
        assert!(!view.has_human_review_items);
        assert!(view.overall_disclaimer.contains(disclaimer_fragment));
        assert!(view.overall_disclaimer.contains("不得据此判定通过"));
        assert!(!view.overall_disclaimer.contains("数值健康通过"));
    }
}

#[test]
fn rule_check_rows_convert_pressure_ratio_fill_and_mark_human_review() {
    let mut input = base_input(Discipline::WaterSupply, ScenarioType::Normal);
    input.epanet_numerical = Some(epanet_snapshot(true));
    input.observations = vec![
        observe("water.min_pressure_pa", 100_000.0),
        observe("water.max_pressure_pa", 500_000.0),
        observe("water.max_velocity_ms", 1.5),
    ];
    let report = run(&input);

    let min_pressure =
        RuleCheckRowView::from_outcome(outcome(&report, "water.min_service_pressure"));
    assert_eq!(min_pressure.severity_label_zh, "软件必检");
    assert_eq!(min_pressure.status, RuleOutcomeStatus::Violation);
    assert_eq!(min_pressure.status_label_zh, "违规");
    assert_eq!(min_pressure.observed_display, "0.100 MPa");
    assert_eq!(min_pressure.threshold_display, "≥ 0.140 MPa");
    assert_eq!(min_pressure.time_display, "N/A");
    assert_eq!(min_pressure.source_label_zh, "内部时间步峰值");
    assert!(min_pressure.requires_human_review);
    assert_eq!(min_pressure.review_label_zh, "需人工复核");

    let max_pressure =
        RuleCheckRowView::from_outcome(outcome(&report, "water.max_working_pressure"));
    assert_eq!(max_pressure.severity_label_zh, "推荐");
    assert_eq!(max_pressure.status, RuleOutcomeStatus::Compliant);
    assert_eq!(max_pressure.status_label_zh, "合规");
    assert_eq!(max_pressure.observed_display, "0.500 MPa");
    assert_eq!(max_pressure.threshold_display, "≤ 0.600 MPa");
    assert!(max_pressure.requires_human_review);
    assert_eq!(max_pressure.review_label_zh, "需人工复核");

    let mut accident = base_input(Discipline::WaterSupply, ScenarioType::Accident);
    accident.capabilities.accident_baseline_demand_m3s = Some(FlowM3S(1.0));
    accident.epanet_numerical = Some(epanet_snapshot(true));
    accident.observations = vec![
        observe("water.accident_supply_ratio", 0.65),
        observe("water.max_pressure_pa", 500_000.0),
    ];
    let accident_report = run(&accident);
    let ratio =
        RuleCheckRowView::from_outcome(outcome(&accident_report, "water.accident_supply_ratio"));
    assert_eq!(ratio.observed_display, "65.0 %");
    assert_eq!(ratio.threshold_display, "≥ 70.0 %");
    assert_eq!(ratio.status, RuleOutcomeStatus::Violation);
    assert_eq!(ratio.status_label_zh, "违规");
    assert!(ratio.requires_human_review);
    assert_eq!(ratio.review_label_zh, "需人工复核");

    let mut drainage = swmm_input([
        ContinuityReading::Measured(0.5),
        ContinuityReading::Measured(0.5),
        ContinuityReading::Measured(0.0),
    ]);
    drainage.observations = vec![observe_dn("drainage.max_relative_water_depth", 0.6, 200.0)];
    let drainage_report = run(&drainage);
    let fill =
        RuleCheckRowView::from_outcome(outcome(&drainage_report, "drainage.sewer_fill_dn200_300"));
    assert_eq!(fill.observed_display, "0.600 h/D");
    assert_eq!(fill.threshold_display, "≤ 0.550 h/D");
    assert_eq!(fill.status, RuleOutcomeStatus::Violation);

    let mut quality = swmm_input([
        ContinuityReading::Measured(0.5),
        ContinuityReading::Measured(0.5),
        ContinuityReading::Measured(6.5),
    ]);
    quality.capabilities.water_quality_enabled = true;
    quality.observations = vec![observe("swmm.quality_continuity_err_pct", 6.5)];
    let quality_report = run(&quality);
    let continuity = RuleCheckRowView::from_outcome(outcome(
        &quality_report,
        "water_quality.continuity_applicable",
    ));
    assert_eq!(continuity.severity_label_zh, "建议");
    assert_eq!(continuity.observed_display, "6.50 %");
    assert_eq!(continuity.threshold_display, "[-5.00, 5.00] %");
    assert_eq!(continuity.status, RuleOutcomeStatus::Violation);
}

#[test]
fn cost_summary_view_reports_complete_partial_and_missing_prices_with_disclaimer() {
    let catalog = PipeCatalog::default();
    let prices = PriceBook::sample_reference();
    let source = prices.source.as_str();

    let complete_estimate = estimate_model_cost(
        &model("[OPTIONS]\nUNITS LPS\n[PIPES]\nP1 A B 100 300 120\n"),
        &catalog,
        K9,
        &prices,
    );
    let complete = CostSummaryView::from_estimate(&complete_estimate, source);
    assert_eq!(complete.price_book_id, "sample-reference-cny");
    assert_eq!(complete.price_book_source, source);
    assert_eq!(complete.completeness, CostCompleteness::Complete);
    assert_eq!(complete.completeness_label_zh, "完整");
    assert_eq!(complete.total_length_display, "100.00 m");
    assert_eq!(complete.priced_length_display, "100.00 m");
    assert_eq!(complete.unpriced_length_display, "0.00 m");
    assert_eq!(complete.total_cost_cny, 33_000.0);
    assert_eq!(complete.total_cost_display, "33,000.00");
    assert_eq!(complete.total_cost_wan_display, "3.30 万元");
    assert!(complete.unpriced_elements.is_empty());
    assert_eq!(complete.by_spec.len(), 1);
    let row = &complete.by_spec[0];
    assert_eq!(row.spec_id, "K9-300");
    assert_eq!(row.nominal_dn_label, "DN300");
    assert_eq!(row.pipe_count, 1);
    assert_eq!(row.total_length_m, 100.0);
    assert_eq!(row.length_display, "100.00 m");
    assert_eq!(row.unit_price_display, "330.00 元/m");
    assert_eq!(row.subtotal_display, "33,000.00");
    assert!(complete.disclaimer.contains("全部管段均已计价"));
    assert!(complete.disclaimer.contains("示例参考价"));
    assert!(complete.disclaimer.contains("非国家定额"));
    assert!(complete.disclaimer.contains("不得作为正式计价依据"));

    let partial_estimate = estimate_model_cost(
        &model("[OPTIONS]\nUNITS LPS\n[PIPES]\nP1 A B 100 300 120\nP2 B C 50 350 120\n"),
        &catalog,
        K9,
        &prices,
    );
    let partial = CostSummaryView::from_estimate(&partial_estimate, source);
    assert_eq!(partial.completeness, CostCompleteness::Partial);
    assert_eq!(partial.completeness_label_zh, "部分缺价");
    assert_eq!(partial.total_length_display, "150.00 m");
    assert_eq!(partial.priced_length_display, "100.00 m");
    assert_eq!(partial.unpriced_length_display, "50.00 m");
    assert_eq!(partial.total_cost_cny, 33_000.0);
    assert_eq!(partial.total_cost_display, "33,000.00");
    assert_eq!(partial.unpriced_elements, vec!["P2".to_string()]);
    let missing = partial
        .by_spec
        .iter()
        .find(|row| row.spec_id == "K9-350")
        .unwrap();
    assert_eq!(missing.nominal_dn_label, "DN350");
    assert_eq!(missing.length_display, "50.00 m");
    assert_eq!(missing.unit_price_display, "N/A");
    assert_eq!(missing.subtotal_display, "N/A");
    assert!(partial.disclaimer.contains("部分管段缺价"));
    assert!(partial.disclaimer.contains("未计价部分未计入总价"));
    assert!(partial.disclaimer.contains("不代表完整工程造价"));
    assert!(partial.disclaimer.contains("示例参考价"));

    let missing_estimate = estimate_model_cost(
        &model("[OPTIONS]\nUNITS LPS\n[PIPES]\nP1 A B 100 350 120\n"),
        &catalog,
        K9,
        &prices,
    );
    assert_eq!(
        missing_estimate.completeness,
        CostCompleteness::MissingPrices
    );
    let all_missing = CostSummaryView::from_estimate(&missing_estimate, source);
    assert_eq!(all_missing.completeness, CostCompleteness::MissingPrices);
    assert_eq!(all_missing.completeness_label_zh, "全部缺价");
    assert_eq!(all_missing.total_length_display, "100.00 m");
    assert_eq!(all_missing.priced_length_display, "0.00 m");
    assert_eq!(all_missing.unpriced_length_display, "100.00 m");
    assert_eq!(all_missing.total_cost_cny, 0.0);
    assert_eq!(all_missing.total_cost_display, "0.00");
    assert_eq!(all_missing.total_cost_wan_display, "0.00 万元");
    assert_eq!(all_missing.unpriced_elements, vec!["P1".to_string()]);
    assert_eq!(all_missing.by_spec.len(), 1);
    assert_eq!(all_missing.by_spec[0].spec_id, "K9-350");
    assert_eq!(all_missing.by_spec[0].subtotal_display, "N/A");
    assert!(all_missing.disclaimer.contains("全部管段缺价"));
    assert!(all_missing.disclaimer.contains("不代表实际造价"));
    assert!(all_missing.disclaimer.contains("补充有效价目表"));
    assert!(all_missing.disclaimer.contains("示例参考价"));

    let mut custom_prices = PriceBook::sample_reference();
    custom_prices.price_book_id = "project-custom-cny".into();
    custom_prices.source = "项目专用价目表".into();
    let custom_estimate = estimate_model_cost(
        &model("[OPTIONS]\nUNITS LPS\n[PIPES]\nP1 A B 100 300 120\n"),
        &catalog,
        K9,
        &custom_prices,
    );
    let custom = CostSummaryView::from_estimate(&custom_estimate, &custom_prices.source);
    assert!(custom.disclaimer.contains("价目表来源：项目专用价目表"));
    assert!(!custom.disclaimer.contains("示例参考价"));

    // 示例参考价即使调用方传空来源字符串，仍应强制保留示例参考价免责声明。
    let sample_hidden = CostSummaryView::from_estimate(&complete_estimate, "");
    assert!(sample_hidden.disclaimer.contains("示例参考价"));
}

#[test]
fn phase_0b4_audit_guards_terrain_units_mismatch_and_invalid_cost() {
    // 1. P0：surface2d=true 但缺地表高程地形时，道路积水深度必须返回 Unknown
    let mut road = base_input(Discipline::Drainage, ScenarioType::DesignStorm);
    road.capabilities.has_surface_2d_coupling = true;
    road.capabilities.has_ground_elevation_data = false;
    road.swmm_numerical = Some(SwmmNumericalSnapshot {
        runoff_err: ContinuityReading::Measured(0.1),
        flow_err: ContinuityReading::Measured(0.1),
        qual_err: ContinuityReading::NotApplicable,
        verification_issue: None,
    });
    road.observations = vec![observe("drainage.road_ponding_depth_m", 0.10)];
    let road_report = run(&road);
    assert_eq!(
        outcome(&road_report, "drainage.road_ponding_depth").status,
        RuleOutcomeStatus::Unknown
    );
    assert_ne!(
        road_report.summary.compliance,
        EngineeringCompliance::Compliant
    );

    // 2. P1：给水输入只传 SWMM 快照时，数值健康返回 Unknown
    let mut mismatch = base_input(Discipline::WaterSupply, ScenarioType::Normal);
    mismatch.swmm_numerical = Some(SwmmNumericalSnapshot {
        runoff_err: ContinuityReading::Measured(0.2),
        flow_err: ContinuityReading::Measured(0.2),
        qual_err: ContinuityReading::NotApplicable,
        verification_issue: None,
    });
    assert_eq!(run(&mismatch).summary.numerical, NumericalHealth::Unknown);

    // 3. P1：未启用水质时忽略 qual_err，启用水质且缺测时返回 Unknown
    let mut no_wq = swmm_input([
        ContinuityReading::Measured(0.2),
        ContinuityReading::Measured(0.3),
        ContinuityReading::Measured(9.5),
    ]);
    no_wq.capabilities.water_quality_enabled = false;
    assert_eq!(run(&no_wq).summary.numerical, NumericalHealth::Pass);

    let mut wq_missing = swmm_input([
        ContinuityReading::Measured(0.2),
        ContinuityReading::Measured(0.3),
        ContinuityReading::NotApplicable,
    ]);
    wq_missing.capabilities.water_quality_enabled = true;
    assert_eq!(run(&wq_missing).summary.numerical, NumericalHealth::Unknown);

    // 4. P1：单位自动换算（140 kPa == 140000 Pa）与不兼容单位返回 Unknown
    let mut kpa_input = base_input(Discipline::WaterSupply, ScenarioType::Normal);
    kpa_input.epanet_numerical = Some(epanet_snapshot(true));
    let mut obs_kpa = observe("water.min_pressure_pa", 150.0);
    obs_kpa.unit = "kPa".into();
    kpa_input.observations = vec![obs_kpa];
    assert_eq!(
        outcome(&run(&kpa_input), "water.min_service_pressure").status,
        RuleOutcomeStatus::Compliant
    );

    let mut bad_unit = base_input(Discipline::WaterSupply, ScenarioType::Normal);
    bad_unit.epanet_numerical = Some(epanet_snapshot(true));
    let mut obs_bad = observe("water.max_velocity_ms", 3.6);
    obs_bad.unit = "km/h".into();
    bad_unit.observations = vec![obs_bad];
    assert_eq!(
        outcome(&run(&bad_unit), "water.pipe_max_velocity").status,
        RuleOutcomeStatus::Unknown
    );

    // 5. P1：存在缺少有效管径的同类观测时，不判 Compliant 漏掉最不利管段
    let mut mixed_dia = base_input(Discipline::Drainage, ScenarioType::DrainageCheck);
    mixed_dia.observations = vec![
        observe_dn("drainage.max_relative_water_depth", 0.45, 300.0),
        observe("drainage.max_relative_water_depth", 0.99),
    ];
    assert_eq!(
        outcome(&run(&mixed_dia), "drainage.sewer_fill_dn200_300").status,
        RuleOutcomeStatus::Unknown
    );

    // 6. P1：非法规则 JSON 拒收
    let bad_rules = RULES_JSON.replace(
        "\"missing_input_result\": \"Unknown\"",
        "\"missing_input_result\": \"Compliant\"",
    );
    assert!(RuleSet::from_json_str(&bad_rules).is_err());

    // 7. P1：格式显示校验单位，不将 % 再乘 100
    let (v_pct, u_pct, _, _) = format_metric_display("water.accident_supply_ratio", 85.0, "%");
    assert_eq!(v_pct, "85.0");
    assert_eq!(u_pct, "%");

    // 8. P1：非正/NaN 管段长度不计价且不标 Complete
    let mut m = model("[OPTIONS]\nUNITS LPS\n[PIPES]\nP1 A B 100 300 120\n");
    if let HydroModel::Epanet(ref mut ep) = m {
        ep.pipes[0].length.si = LengthM(0.0);
    }
    let bad_cost = estimate_model_cost(
        &m,
        &PipeCatalog::default(),
        K9,
        &PriceBook::sample_reference(),
    );
    assert_eq!(bad_cost.completeness, CostCompleteness::MissingPrices);
    assert!(bad_cost.items[0].total_cny.is_none());
}

#[test]
fn report_view_model_round_trips_json_and_assigns_standard_numbering() {
    let report = compliant_water_report();
    let prices = PriceBook::sample_reference();
    let estimate = estimate_model_cost(
        &model("[OPTIONS]\nUNITS LPS\n[PIPES]\nP1 A B 100 300 120\n"),
        &PipeCatalog::default(),
        K9,
        &prices,
    );
    let cost_summary = CostSummaryView::from_estimate(&estimate, &prices.source);
    let (display_value, display_unit, decimals, label_zh) =
        format_metric_display("water.min_pressure_pa", 200_000.0, "Pa");

    let figure = |figure_id: &str, caption: &str, kind: ChartKind| FigureSpec {
        figure_id: figure_id.to_owned(),
        figure_number: String::new(),
        caption: caption.to_owned(),
        kind,
        x_label: "管段".to_owned(),
        y_label: "压力".to_owned(),
        y_unit: "MPa".to_owned(),
        categories: vec!["P1".to_owned()],
        series: vec![ChartSeries {
            name: "基准方案".to_owned(),
            values: vec![0.2],
        }],
        reference_lines: vec![ChartReferenceLine {
            label: "最小服务水压".to_owned(),
            value: 0.14,
        }],
    };

    let mut view_model = ReportViewModel {
        contract_version: crate::CONTRACT_VERSION.to_owned(),
        metadata: ReportMetadata {
            report_id: "report-001".to_owned(),
            report_title: "给水管网水力评价报告".to_owned(),
            project_id: "project-001".to_owned(),
            project_name: "示例给水项目".to_owned(),
            discipline: Discipline::WaterSupply,
            discipline_label: "给水管网".to_owned(),
            scenario_id: "scenario-normal".to_owned(),
            scenario_name: "正常工况".to_owned(),
            scenario_type: ScenarioType::Normal,
            scenario_type_label: "正常工况".to_owned(),
            base_scenario_id: Some("scenario-base".to_owned()),
            base_scenario_name: Some("基准方案".to_owned()),
            engine_name: "EPANET".to_owned(),
            engine_tag: "2.2".to_owned(),
            ruleset_id: report.ruleset_id.clone(),
            ruleset_version: report.ruleset_version.clone(),
            generated_at: "2026-12-21T19:53:41+08:00".to_owned(),
            author_note: "自动生成，需人工复核。".to_owned(),
            doc_hash: "blake3:deadbeef".to_owned(),
            simulation_key: Some("sim-key-001".to_owned()),
            run_id: Some("run-001".to_owned()),
        },
        sections: Vec::new(),
        tables: Vec::new(),
        four_axis: FourAxisSummaryView::from_report(&report),
        key_metrics: vec![FormattedQuantity {
            metric_key: "water.min_pressure_pa".to_owned(),
            label_zh,
            raw_value: 200_000.0,
            raw_unit: "Pa".to_owned(),
            display_value,
            display_unit,
            decimals,
            element_id: Some("J1".to_owned()),
            time_seconds: Some(28_800.0),
            time_display: format_time_seconds(28_800.0),
            source: ExtremeSource::InternalStepPeak,
            source_label_zh: "内部时间步峰值".to_owned(),
            scenario_id: "scenario-normal".to_owned(),
            run_id: Some("run-001".to_owned()),
        }],
        rule_checks: report
            .rule_outcomes
            .iter()
            .map(RuleCheckRowView::from_outcome)
            .collect(),
        cost_summary,
        comparison: Some(ScenarioComparisonView {
            base_scenario_id: "scenario-base".to_owned(),
            base_scenario_name: "基准方案".to_owned(),
            target_scenario_id: "scenario-normal".to_owned(),
            target_scenario_name: "正常工况".to_owned(),
            base_cost_display: "33,000.00".to_owned(),
            target_cost_display: "33,000.00".to_owned(),
            delta_cost_display: "0.00".to_owned(),
            cost_completeness_note: "两侧造价均完整。".to_owned(),
            metric_rows: vec![ComparisonMetricRowView {
                metric_key: "water.min_pressure_pa".to_owned(),
                label_zh: "最不利节点压力".to_owned(),
                unit_display: "MPa".to_owned(),
                base_display: "0.200".to_owned(),
                target_display: "0.200".to_owned(),
                delta_display: "0.000".to_owned(),
            }],
            rule_changes: vec![ComparisonRuleChangeRowView {
                rule_id: "water.min_service_pressure".to_owned(),
                standard_clause: "GB 55026-2022 7.2.5".to_owned(),
                base_status_zh: "未知".to_owned(),
                target_status_zh: "合规".to_owned(),
            }],
        }),
        figures: vec![
            figure("figure.primary_chart", "关键指标图", ChartKind::Bar),
            figure(
                "figure.comparison_chart",
                "方案对比图",
                ChartKind::GroupedBar,
            ),
        ],
        evidence_traces: vec![
            EvidenceTraceItem {
                trace_id: "trace-001".to_owned(),
                metric_or_rule: "water.min_pressure_pa".to_owned(),
                display_value: "0.200 MPa".to_owned(),
                raw_value_repr: "200000.0 Pa".to_owned(),
                scenario_id: "scenario-normal".to_owned(),
                run_id: Some("run-001".to_owned()),
                simulation_key: Some("sim-key-001".to_owned()),
                doc_hash: "blake3:deadbeef".to_owned(),
                source_basis: "内部时间步峰值".to_owned(),
            },
            EvidenceTraceItem {
                trace_id: "trace-002".to_owned(),
                metric_or_rule: "water.min_service_pressure".to_owned(),
                display_value: "合规".to_owned(),
                raw_value_repr: "0.200 MPa >= 0.140 MPa".to_owned(),
                scenario_id: "scenario-normal".to_owned(),
                run_id: Some("run-001".to_owned()),
                simulation_key: Some("sim-key-001".to_owned()),
                doc_hash: "blake3:deadbeef".to_owned(),
                source_basis: "规则 water.min_service_pressure".to_owned(),
            },
        ],
        project_evidence: Default::default(),
    };
    assert_eq!(serde_json::to_value(ChartKind::Line).unwrap(), "Line");

    view_model.assign_standard_numbering();
    assert_eq!(view_model.sections.len(), 7);
    for (index, section) in view_model.sections.iter().enumerate() {
        assert_eq!(section.section_number, (index + 1).to_string());
    }
    assert_eq!(view_model.sections[0].title, "项目与场景概况");
    assert_eq!(view_model.sections[6].title, "证据溯源");

    assert_eq!(view_model.tables.len(), 6);
    let expected_table_ids = [
        "table.key_metrics",
        "table.rule_checks",
        "table.cost_summary",
        "table.comparison_metrics",
        "table.comparison_rules",
        "table.evidence_traces",
    ];
    for (index, table) in view_model.tables.iter().enumerate() {
        assert_eq!(table.table_id, expected_table_ids[index]);
        assert_eq!(table.table_number, format!("表 {}", index + 1));
    }

    assert_eq!(view_model.figures.len(), 2);
    assert_eq!(view_model.figures[0].figure_id, "figure.primary_chart");
    assert_eq!(view_model.figures[0].figure_number, "图 1");
    assert_eq!(view_model.figures[1].figure_id, "figure.comparison_chart");
    assert_eq!(view_model.figures[1].figure_number, "图 2");

    let json = serde_json::to_string(&view_model).unwrap();
    let restored: ReportViewModel = serde_json::from_str(&json).unwrap();
    assert_eq!(restored, view_model);

    let mut value = serde_json::to_value(&view_model).unwrap();
    value.as_object_mut().unwrap().remove("contract_version");
    let defaulted: ReportViewModel = serde_json::from_value(value).unwrap();
    assert_eq!(defaulted.contract_version, crate::CONTRACT_VERSION);
    assert_eq!(defaulted, view_model);
}

#[test]
fn phase_0b_schemas_include_report_view_model_and_domain_schemas_remain_eight() {
    let phase_0b = phase_0b_schemas();
    assert_eq!(phase_0b.len(), 9);
    let schema = phase_0b
        .get("ReportViewModel")
        .expect("phase_0b_schemas must include ReportViewModel");
    let tree = serde_json::to_value(schema).unwrap();
    assert_eq!(tree["title"], "ReportViewModel");
    assert!(tree["properties"].get("four_axis").is_some());
    assert!(tree["properties"].get("contract_version").is_some());
    assert_schema_refs(&tree, &tree);

    let domain = domain_schemas();
    assert_eq!(domain.len(), 8);
    let keys = domain.keys().copied().collect::<Vec<_>>();
    assert_eq!(
        keys,
        vec![
            "EpanetModel",
            "Evaluation",
            "OutputPlan",
            "PatchPlan",
            "PatchPreview",
            "PipeSpecification",
            "SwmmModel",
            "ValidationPolicy",
        ]
    );
}

#[test]
fn missing_depth_is_not_an_absent_band_or_a_false_pass() {
    let mut input = swmm_input([ContinuityReading::NotApplicable; 3]);
    let key = "drainage.max_relative_water_depth";
    let small = "drainage.sewer_fill_dn200_300";
    let large = "drainage.sewer_fill_dn500_900";
    input.observations = vec![observe_dn(key, 0.68, 600.0)];
    input.missing_circular_depths = Some(vec![Some(DiameterMm(300.0))]);
    let result = run(&input);
    assert_eq!(outcome(&result, small).status, RuleOutcomeStatus::Unknown);
    assert_eq!(outcome(&result, large).status, RuleOutcomeStatus::Compliant);
    assert_eq!(
        outcome(&result, "drainage.sewer_fill_dn350_450").status,
        RuleOutcomeStatus::NotApplicable
    );
    input.observations.push(observe_dn(key, 0.5, 300.0));
    assert_eq!(
        outcome(&run(&input), small).status,
        RuleOutcomeStatus::Unknown
    );
    input.observations.push(observe_dn(key, 0.6, 300.0));
    let partial = run(&input);
    assert_eq!(
        outcome(&partial, small).status,
        RuleOutcomeStatus::Violation
    );
    assert_eq!(
        outcome(&partial, small)
            .depth_coverage
            .as_ref()
            .unwrap()
            .missing,
        1
    );
    assert_eq!(partial.summary.data, DataSufficiency::Incomplete);
    input.missing_circular_depths = Some(vec![None]);
    assert_eq!(
        outcome(&run(&input), large).status,
        RuleOutcomeStatus::Unknown
    );
    input.observations.clear();
    input.missing_circular_depths = Some(vec![]);
    assert_eq!(
        outcome(&run(&input), large).status,
        RuleOutcomeStatus::NotApplicable
    );
}

#[test]
fn baseline_quarantines_unverified_limits_and_preserves_legacy_snapshots() {
    use crate::rules::Jurisdiction;
    let rules = RuleSet::cn_gb_baseline();
    assert_eq!(rules.rules.len(), 13);
    for id in [
        "water.min_service_pressure",
        "water.max_working_pressure",
        "water.pipe_max_velocity",
        "drainage.max_scour_velocity",
        "drainage.node_flooding_zero",
        "drainage.road_ponding_depth",
    ] {
        let rule = rules.rules.iter().find(|r| r.rule_id == id).unwrap();
        assert_eq!(rule.jurisdiction, Jurisdiction::Project);
        assert!(rule.requires_human_review);
        assert_eq!(rule.standard, "项目筛查参考");
    }
    let mut legacy = serde_json::to_value(compliant_water_report()).unwrap();
    let first = legacy["rule_outcomes"][0].as_object_mut().unwrap();
    for key in ["basis", "diameter_mm", "depth_coverage"] {
        first.remove(key);
    }
    let report: EvaluationReport = serde_json::from_value(legacy).unwrap();
    assert!(report.rule_outcomes[0].basis.is_none());
    assert!(
        RuleCheckRowView::from_outcome(&report.rule_outcomes[0])
            .standard
            .contains("历史依据待核")
    );
}
