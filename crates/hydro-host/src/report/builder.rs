//! 应用层报告视图模型组装器：把运行事实、评价报告、造价估算与可选方案对比组装为
//! [`ReportViewModel`]。本模块只做确定性格式化与结构映射，不读数据库、不做 Word I/O。

use crate::application::ScenarioComparison;
use crate::protocol::{Facts, Manifest, SwmmFacts};
use crate::storage::{ProjectRecord, RunRecord, ScenarioRecord};
use hydro_domain::cost::{CostCompleteness, CostEstimate};
use hydro_domain::evaluation::{EvaluationReport, MetricObservation};
use hydro_domain::facts::ExtremeSource;
use hydro_domain::report::{
    ChartKind, ChartReferenceLine, ChartSeries, ComparisonMetricRowView,
    ComparisonRuleChangeRowView, CostSummaryView, EvidenceTraceItem, FigureSpec, FormattedQuantity,
    FourAxisSummaryView, ReportMetadata, ReportViewModel, RuleCheckRowView, ScenarioComparisonView,
    format_currency_cny, format_metric_display, format_time_seconds,
};
use hydro_domain::rules::{Discipline, RuleOutcomeStatus, ScenarioType};
use hydro_domain::units::{PressureUnit, Ratio};
use std::collections::BTreeMap;

/// 主图（图 1）的固定标识。
pub const PRIMARY_CHART_ID: &str = "figure.primary_chart";
/// 对比图（图 2）的固定标识。
pub const COMPARISON_CHART_ID: &str = "figure.comparison_chart";

/// 稳定指标顺序：未列出的指标按字典序追加在末尾。
const METRIC_ORDER: &[&str] = &[
    "water.min_pressure_pa",
    "water.max_pressure_pa",
    "water.max_velocity_ms",
    "water.accident_supply_ratio",
    "drainage.max_relative_water_depth",
    "drainage.max_velocity_ms",
    "drainage.max_node_flooding_rate_m3s",
    "swmm.quality_continuity_err_pct",
];

/// 组装一份工程计算书视图模型所需的全部同源输入。
pub struct ReportBuildInput<'a> {
    pub report_id: String,
    pub report_title: Option<String>,
    pub generated_at: String,
    pub author_note: String,
    pub project: &'a ProjectRecord,
    pub scenario: &'a ScenarioRecord,
    pub discipline: Discipline,
    pub scenario_type: ScenarioType,
    pub run: &'a RunRecord,
    pub manifest: Option<&'a Manifest>,
    pub evaluation: &'a EvaluationReport,
    pub cost: &'a CostEstimate,
    pub price_book_source: &'a str,
    pub observations: &'a [MetricObservation],
    pub epanet_facts: Option<&'a Facts>,
    pub epanet_specific_gravity: Ratio,
    pub swmm_facts: Option<&'a SwmmFacts>,
    pub comparison: Option<&'a ScenarioComparison>,
}

/// 由同源事实组装完整的 [`ReportViewModel`]，并统一固化章节、表号与图号。
pub fn build_report_view_model(input: &ReportBuildInput<'_>) -> ReportViewModel {
    let metadata = build_metadata(input);
    let four_axis = FourAxisSummaryView::from_report(input.evaluation);
    let key_metrics = build_key_metrics(input);
    let rule_checks: Vec<RuleCheckRowView> = input
        .evaluation
        .rule_outcomes
        .iter()
        .map(RuleCheckRowView::from_outcome)
        .collect();
    let cost_summary = CostSummaryView::from_estimate(input.cost, input.price_book_source);
    let comparison = input.comparison.map(build_comparison_view);

    let mut figures = vec![primary_figure(input)];
    if input.comparison.is_some() {
        figures.push(comparison_figure(input));
    }

    let evidence_traces = build_evidence_traces(input, &metadata, &key_metrics, &rule_checks);

    let mut view_model = ReportViewModel {
        contract_version: hydro_domain::CONTRACT_VERSION.to_owned(),
        metadata,
        sections: Vec::new(),
        tables: Vec::new(),
        four_axis,
        key_metrics,
        rule_checks,
        cost_summary,
        comparison,
        figures,
        evidence_traces,
        project_evidence: hydro_domain::report::ProjectEvidenceAppendix::default(),
    };
    view_model.assign_standard_numbering();
    view_model
}

fn build_metadata(input: &ReportBuildInput<'_>) -> ReportMetadata {
    let report_title = input.report_title.clone().unwrap_or_else(|| {
        format!(
            "{} — {} 给水/排水管网水力计算书",
            input.project.name, input.scenario.name
        )
    });
    let (base_scenario_id, base_scenario_name) = match input.comparison {
        Some(comparison) => (
            Some(comparison.base_scenario.scenario_id.clone()),
            Some(comparison.base_scenario.name.clone()),
        ),
        None => (None, None),
    };
    let engine_name = match (input.epanet_facts, input.swmm_facts) {
        (Some(_), _) => "EPANET".to_owned(),
        (None, Some(_)) => "SWMM".to_owned(),
        (None, None) => match input.discipline {
            Discipline::WaterSupply => "EPANET".to_owned(),
            Discipline::Drainage => "SWMM".to_owned(),
        },
    };
    let engine_tag = input
        .manifest
        .map(|manifest| manifest.engine_tag.clone())
        .or_else(|| input.run.engine_tag.clone())
        .filter(|tag| !tag.trim().is_empty())
        .unwrap_or_else(|| "N/A".to_owned());
    let simulation_key = input
        .manifest
        .map(|manifest| manifest.simulation_key.clone())
        .or_else(|| input.run.simulation_key.clone());

    ReportMetadata {
        report_id: input.report_id.clone(),
        report_title,
        project_id: input.project.project_id.clone(),
        project_name: input.project.name.clone(),
        discipline: input.discipline,
        discipline_label: discipline_label(input.discipline).to_owned(),
        scenario_id: input.scenario.scenario_id.clone(),
        scenario_name: input.scenario.name.clone(),
        scenario_type: input.scenario_type,
        scenario_type_label: scenario_type_label(input.scenario_type).to_owned(),
        base_scenario_id,
        base_scenario_name,
        engine_name,
        engine_tag,
        ruleset_id: input.evaluation.ruleset_id.clone(),
        ruleset_version: input.evaluation.ruleset_version.clone(),
        generated_at: input.generated_at.clone(),
        author_note: input.author_note.clone(),
        doc_hash: input.scenario.doc_hash.clone(),
        simulation_key,
        run_id: Some(input.run.run_id.clone()),
    }
}

fn discipline_label(discipline: Discipline) -> &'static str {
    match discipline {
        Discipline::WaterSupply => "给水",
        Discipline::Drainage => "排水",
    }
}

fn scenario_type_label(scenario_type: ScenarioType) -> &'static str {
    match scenario_type {
        ScenarioType::Normal => "设计工况",
        ScenarioType::Fire => "消防工况",
        ScenarioType::Accident => "事故工况",
        ScenarioType::DesignStorm => "设计暴雨",
        ScenarioType::DrainageCheck => "排水管网校核",
    }
}

fn source_label_zh(source: ExtremeSource) -> &'static str {
    match source {
        ExtremeSource::InternalStepPeak => "内部时间步峰值",
        ExtremeSource::ReportStepExtreme => "报告时刻极值",
    }
}

/// 与 `application.rs::aggregate_metrics` 一致的极值口径：压力最小值与事故供水率取最小，
/// 其余指标取最大；保留胜出观测的元素、时刻与来源。
fn worst_observations(observations: &[MetricObservation]) -> Vec<&MetricObservation> {
    let mut worst: BTreeMap<String, &MetricObservation> = BTreeMap::new();
    for observation in observations {
        if !observation.value.is_finite() {
            continue;
        }
        let lower_is_worse = matches!(
            observation.metric_key.as_str(),
            "water.min_pressure_pa" | "water.accident_supply_ratio"
        );
        match worst.get(observation.metric_key.as_str()) {
            None => {
                worst.insert(observation.metric_key.clone(), observation);
            }
            Some(current) => {
                let replace = if lower_is_worse {
                    observation.value < current.value
                } else {
                    observation.value > current.value
                };
                if replace {
                    worst.insert(observation.metric_key.clone(), observation);
                }
            }
        }
    }
    let mut ordered = Vec::with_capacity(worst.len());
    for key in METRIC_ORDER {
        if let Some(observation) = worst.remove(*key) {
            ordered.push(observation);
        }
    }
    ordered.extend(worst.into_values());
    ordered
}

fn build_key_metrics(input: &ReportBuildInput<'_>) -> Vec<FormattedQuantity> {
    worst_observations(input.observations)
        .into_iter()
        .map(|observation| {
            let (display_value, display_unit, decimals, label_zh) = format_metric_display(
                &observation.metric_key,
                observation.value,
                &observation.unit,
            );
            FormattedQuantity {
                metric_key: observation.metric_key.clone(),
                label_zh,
                raw_value: observation.value,
                raw_unit: observation.unit.clone(),
                display_value,
                display_unit,
                decimals,
                element_id: observation.element_id.clone(),
                time_seconds: observation.time_seconds,
                time_display: observation
                    .time_seconds
                    .map_or_else(|| "N/A".to_owned(), format_time_seconds),
                source: observation.source,
                source_label_zh: source_label_zh(observation.source).to_owned(),
                scenario_id: input.scenario.scenario_id.clone(),
                run_id: Some(input.run.run_id.clone()),
            }
        })
        .collect()
}

fn completeness_label_zh(completeness: CostCompleteness) -> &'static str {
    match completeness {
        CostCompleteness::Complete => "完整",
        CostCompleteness::Partial => "部分缺价",
        CostCompleteness::MissingPrices => "全部缺价",
    }
}

fn rule_status_label(status: Option<RuleOutcomeStatus>) -> &'static str {
    match status {
        Some(RuleOutcomeStatus::Compliant) => "合规",
        Some(RuleOutcomeStatus::Violation) => "违规",
        Some(RuleOutcomeStatus::Unknown) => "未知",
        Some(RuleOutcomeStatus::NotApplicable) => "不适用",
        None => "未评价",
    }
}

fn format_signed_currency(delta: f64) -> String {
    let rendered = format_currency_cny(delta);
    if rendered == "N/A" {
        return rendered;
    }
    let is_zero = rendered
        .chars()
        .all(|ch| ch == '0' || ch == '.' || ch == ',' || ch == '-');
    if rendered.starts_with('-') || is_zero {
        format!("{rendered} 元")
    } else {
        format!("+{rendered} 元")
    }
}

fn format_signed_number(display: String) -> String {
    if display == "N/A" || display.starts_with('-') {
        return display;
    }
    let is_zero = display.chars().all(|ch| ch == '0' || ch == '.');
    if is_zero {
        display
    } else {
        format!("+{display}")
    }
}

fn format_currency_with_unit(value: f64) -> String {
    let rendered = format_currency_cny(value);
    if rendered == "N/A" {
        rendered
    } else {
        format!("{rendered} 元")
    }
}

fn build_comparison_view(comparison: &ScenarioComparison) -> ScenarioComparisonView {
    let costs = &comparison.cost_comparison;
    let base_completeness = completeness_label_zh(costs.base_completeness);
    let target_completeness = completeness_label_zh(costs.target_completeness);
    let mut cost_completeness_note = format!(
        "计价完整度：基准方案“{}”为{}，目标方案“{}”为{}；造价差额为目标方案减基准方案。",
        comparison.base_scenario.name,
        base_completeness,
        comparison.target_scenario.name,
        target_completeness
    );
    if matches!(
        costs.base_completeness,
        CostCompleteness::Partial | CostCompleteness::MissingPrices
    ) || matches!(
        costs.target_completeness,
        CostCompleteness::Partial | CostCompleteness::MissingPrices
    ) {
        cost_completeness_note
            .push_str("存在缺价时，对应总造价仅统计已计价部分，不代表完整工程造价，方案间造价差额须结合完整度谨慎解读。");
    }

    let metric_rows = comparison
        .metric_deltas
        .iter()
        .map(|delta| {
            let probe = delta.base_value.or(delta.target_value).unwrap_or(0.0);
            let (_, unit_display, _, label_zh) =
                format_metric_display(&delta.metric_key, probe, &delta.unit);
            let render =
                |value: f64| format_metric_display(&delta.metric_key, value, &delta.unit).0;
            ComparisonMetricRowView {
                metric_key: delta.metric_key.clone(),
                label_zh,
                unit_display,
                base_display: delta.base_value.map_or_else(|| "N/A".to_owned(), render),
                target_display: delta.target_value.map_or_else(|| "N/A".to_owned(), render),
                delta_display: delta.delta.map_or_else(
                    || "N/A".to_owned(),
                    |value| format_signed_number(render(value)),
                ),
            }
        })
        .collect();

    let rule_changes = comparison
        .rule_changes
        .iter()
        .map(|change| ComparisonRuleChangeRowView {
            rule_id: change.rule_id.clone(),
            standard_clause: format!("{} {}", change.standard.trim(), change.clause.trim())
                .trim()
                .to_owned(),
            base_status_zh: rule_status_label(change.base_status).to_owned(),
            target_status_zh: rule_status_label(change.target_status).to_owned(),
        })
        .collect();

    ScenarioComparisonView {
        base_scenario_id: comparison.base_scenario.scenario_id.clone(),
        base_scenario_name: comparison.base_scenario.name.clone(),
        target_scenario_id: comparison.target_scenario.scenario_id.clone(),
        target_scenario_name: comparison.target_scenario.name.clone(),
        base_cost_display: format_currency_with_unit(costs.base_total_cost_cny),
        target_cost_display: format_currency_with_unit(costs.target_total_cost_cny),
        delta_cost_display: format_signed_currency(costs.delta_cost_cny),
        cost_completeness_note,
        metric_rows,
        rule_changes,
    }
}

fn pressure_to_mpa(unit: PressureUnit, value: f64, specific_gravity: Ratio) -> f64 {
    unit.to_si(value, specific_gravity).mpa()
}

fn primary_figure(input: &ReportBuildInput<'_>) -> FigureSpec {
    if input.epanet_facts.is_some() || input.swmm_facts.is_some() {
        if let Some(facts) = input.epanet_facts {
            return epanet_primary_figure(facts, input.epanet_specific_gravity, input.evaluation);
        }
        if let Some(facts) = input.swmm_facts {
            return swmm_primary_figure(input, facts);
        }
    }
    match input.discipline {
        Discipline::WaterSupply => epanet_fallback_figure(input),
        Discipline::Drainage => swmm_primary_figure_without_facts(input),
    }
}

fn pressure_references(evaluation: &EvaluationReport) -> Vec<ChartReferenceLine> {
    evaluation
        .rule_outcomes
        .iter()
        .filter(|rule| {
            rule.rule_id == "water.min_service_pressure"
                && rule.unit == "Pa"
                && rule.status != RuleOutcomeStatus::NotApplicable
                && rule.threshold.is_finite()
        })
        .map(|rule| {
            let value = rule.threshold / 1_000_000.0;
            ChartReferenceLine {
                label: format!("项目参考水压 {value} MPa"),
                value,
            }
        })
        .collect()
}

fn epanet_primary_figure(
    facts: &Facts,
    specific_gravity: Ratio,
    evaluation: &EvaluationReport,
) -> FigureSpec {
    let mut figure = FigureSpec {
        figure_id: PRIMARY_CHART_ID.to_owned(),
        figure_number: String::new(),
        caption: "各节点压力分布".to_owned(),
        kind: ChartKind::Bar,
        x_label: "节点".to_owned(),
        y_label: "压力".to_owned(),
        y_unit: "MPa".to_owned(),
        categories: Vec::new(),
        series: Vec::new(),
        reference_lines: pressure_references(evaluation),
    };

    if facts.steps.len() >= 2 {
        let worst_index = facts.internal.minimum_pressure.index.saturating_sub(1);
        let mut categories = Vec::new();
        let mut values = Vec::new();
        for step in &facts.steps {
            let chosen = if worst_index < step.junctions.len() {
                step.junctions.get(worst_index)
            } else {
                step.junctions
                    .iter()
                    .min_by(|left, right| left.pressure.total_cmp(&right.pressure))
            };
            if let Some(junction) = chosen {
                categories.push(format_time_seconds(f64::from(step.time_seconds)));
                values.push(pressure_to_mpa(
                    facts.pressure_unit,
                    junction.pressure,
                    specific_gravity,
                ));
            }
        }
        if values.len() >= 2 {
            let node_id = facts
                .node_ids
                .get(worst_index)
                .map(String::as_str)
                .unwrap_or("N/A");
            figure.kind = ChartKind::Line;
            figure.caption = format!("最不利节点 {node_id} 压力时程");
            figure.x_label = "时刻".to_owned();
            figure.categories = categories;
            figure.series = vec![ChartSeries {
                name: "最不利节点压力".to_owned(),
                values,
            }];
            return figure;
        }
    }

    let mut categories = Vec::new();
    let mut values = Vec::new();
    if let Some(step) = facts.steps.first() {
        for (position, junction) in step.junctions.iter().enumerate() {
            if let Some(node_id) = facts.node_ids.get(position) {
                categories.push(node_id.clone());
                values.push(pressure_to_mpa(
                    facts.pressure_unit,
                    junction.pressure,
                    specific_gravity,
                ));
            }
        }
    }
    if values.is_empty() {
        let index = facts.internal.minimum_pressure.index.saturating_sub(1);
        categories.push(
            facts
                .node_ids
                .get(index)
                .cloned()
                .unwrap_or_else(|| "最不利节点".to_owned()),
        );
        values.push(pressure_to_mpa(
            facts.pressure_unit,
            facts.internal.minimum_pressure.value,
            specific_gravity,
        ));
    }
    figure.categories = categories;
    figure.series = vec![ChartSeries {
        name: "节点压力".to_owned(),
        values,
    }];
    figure
}

fn epanet_fallback_figure(input: &ReportBuildInput<'_>) -> FigureSpec {
    let mut categories = Vec::new();
    let mut values = Vec::new();
    for observation in worst_observations(input.observations) {
        if matches!(
            observation.metric_key.as_str(),
            "water.min_pressure_pa" | "water.max_pressure_pa"
        ) {
            let (display_value, display_unit, _, label_zh) = format_metric_display(
                &observation.metric_key,
                observation.value,
                &observation.unit,
            );
            let numeric = if observation.unit == "Pa" {
                observation.value / 1_000_000.0
            } else if observation.unit == "MPa" {
                observation.value
            } else {
                display_value.parse::<f64>().unwrap_or(f64::NAN)
            };
            if display_unit == "MPa" && numeric.is_finite() {
                categories.push(label_zh);
                values.push(numeric);
            }
        }
    }
    FigureSpec {
        figure_id: PRIMARY_CHART_ID.to_owned(),
        figure_number: String::new(),
        caption: "关键压力指标分布".to_owned(),
        kind: ChartKind::Bar,
        x_label: "指标".to_owned(),
        y_label: "压力".to_owned(),
        y_unit: "MPa".to_owned(),
        categories,
        series: vec![ChartSeries {
            name: "压力".to_owned(),
            values,
        }],
        reference_lines: pressure_references(input.evaluation),
    }
}

// Pair each circular conduit with its own band. A global threshold line is
// valid only if the chart contains a single evaluated band.
fn swmm_primary_figure(input: &ReportBuildInput<'_>, facts: &SwmmFacts) -> FigureSpec {
    let mut figure = swmm_primary_figure_without_facts(input);
    if figure.categories.is_empty()
        && let Some(peak) = &facts.internal.relative_water_depth
    {
        figure.categories.push(peak.id.clone());
        figure.series[0].values.push(peak.value);
        figure.caption = "全网最大相对水深（无分档判定）".into();
    }
    figure
}

fn swmm_primary_figure_without_facts(input: &ReportBuildInput<'_>) -> FigureSpec {
    let mut categories = Vec::new();
    let mut values = Vec::new();
    let mut limits = Vec::new();
    for rule in &input.evaluation.rule_outcomes {
        if rule.rule_id.starts_with("drainage.sewer_fill_")
            && matches!(
                rule.status,
                RuleOutcomeStatus::Compliant | RuleOutcomeStatus::Violation
            )
            && let (Some(value), Some(id)) = (rule.observed_value, &rule.element_id)
            && value.is_finite()
            && rule.threshold.is_finite()
        {
            categories.push(id.clone());
            values.push(value);
            limits.push(rule.threshold);
        }
    }
    let mut series = vec![ChartSeries {
        name: "最大充满度 h/D".into(),
        values,
    }];
    let mut reference_lines = Vec::new();
    let kind = if limits.len() > 1 {
        series.push(ChartSeries {
            name: "本档筛查限值".into(),
            values: limits,
        });
        ChartKind::GroupedBar
    } else {
        if let Some(&value) = limits.first() {
            reference_lines.push(ChartReferenceLine {
                label: "本档筛查限值".into(),
                value,
            });
        } else if let Some(obs) = input
            .observations
            .iter()
            .filter(|o| o.metric_key == "drainage.max_relative_water_depth" && o.value.is_finite())
            .max_by(|a, b| a.value.total_cmp(&b.value))
        {
            categories.push(obs.element_id.clone().unwrap_or_else(|| "圆管".into()));
            series[0].values.push(obs.value);
        }
        ChartKind::Bar
    };
    FigureSpec {
        figure_id: PRIMARY_CHART_ID.to_owned(),
        figure_number: String::new(),
        caption: if reference_lines.is_empty() && series.len() == 1 {
            "圆管最大相对水深（无分档判定）".into()
        } else {
            "各管径档最不利管段充满度（h/D）".into()
        },
        kind,
        x_label: "管段".to_owned(),
        y_label: "充满度".to_owned(),
        y_unit: "h/D".to_owned(),
        categories,
        series,
        reference_lines,
    }
}

fn comparison_metric_chart_spec(key: &str, raw_unit: &str) -> (f64, String, String, String) {
    let (_, display_unit, _, label) = format_metric_display(key, 0.0, raw_unit);
    let scale = match key {
        "water.min_pressure_pa" | "water.max_pressure_pa" if raw_unit == "Pa" => 1.0e-6,
        "water.accident_supply_ratio" => 100.0,
        _ => 1.0,
    };
    let (y_unit, y_label) = match key {
        "water.min_pressure_pa" | "water.max_pressure_pa" if raw_unit == "Pa" => {
            ("MPa".to_owned(), "压力".to_owned())
        }
        "drainage.max_relative_water_depth" => ("h/D".to_owned(), "充满度 h/D".to_owned()),
        key if key.ends_with("velocity_ms") => ("m/s".to_owned(), "流速".to_owned()),
        _ => (display_unit.clone(), label.clone()),
    };
    (scale, y_unit, label, y_label)
}

fn comparison_figure(input: &ReportBuildInput<'_>) -> FigureSpec {
    let Some(comparison) = input.comparison else {
        return FigureSpec {
            figure_id: COMPARISON_CHART_ID.to_owned(),
            figure_number: String::new(),
            caption: "方案对比".to_owned(),
            kind: ChartKind::GroupedBar,
            x_label: String::new(),
            y_label: String::new(),
            y_unit: String::new(),
            categories: Vec::new(),
            series: Vec::new(),
            reference_lines: Vec::new(),
        };
    };
    let base_name = comparison.base_scenario.name.clone();
    let target_name = comparison.target_scenario.name.clone();
    let hydraulic_keys: &[&str] = match input.discipline {
        Discipline::WaterSupply => &["water.min_pressure_pa", "water.max_pressure_pa"],
        Discipline::Drainage => &[
            "drainage.max_relative_water_depth",
            "drainage.max_velocity_ms",
        ],
    };
    for key in hydraulic_keys {
        let Some(delta) = comparison
            .metric_deltas
            .iter()
            .find(|delta| delta.metric_key == *key)
        else {
            continue;
        };
        let (Some(base_value), Some(target_value)) = (delta.base_value, delta.target_value) else {
            continue;
        };
        if !base_value.is_finite() || !target_value.is_finite() {
            continue;
        }
        let (scale, y_unit, label, y_label) = comparison_metric_chart_spec(key, &delta.unit);
        return FigureSpec {
            figure_id: COMPARISON_CHART_ID.to_owned(),
            figure_number: String::new(),
            caption: format!("{base_name} vs {target_name}：核心水力指标对比"),
            kind: ChartKind::GroupedBar,
            x_label: "水力指标".to_owned(),
            y_label,
            y_unit,
            categories: vec![label],
            series: vec![
                ChartSeries {
                    name: format!("基准：{base_name}"),
                    values: vec![base_value * scale],
                },
                ChartSeries {
                    name: format!("目标：{target_name}"),
                    values: vec![target_value * scale],
                },
            ],
            reference_lines: Vec::new(),
        };
    }

    let costs = &comparison.cost_comparison;
    FigureSpec {
        figure_id: COMPARISON_CHART_ID.to_owned(),
        figure_number: String::new(),
        caption: format!("{base_name} vs {target_name}：工程造价对比"),
        kind: ChartKind::GroupedBar,
        x_label: "对比项".to_owned(),
        y_label: "工程造价".to_owned(),
        y_unit: "元".to_owned(),
        categories: vec!["工程造价".to_owned()],
        series: vec![
            ChartSeries {
                name: format!("基准：{base_name}"),
                values: vec![costs.base_total_cost_cny],
            },
            ChartSeries {
                name: format!("目标：{target_name}"),
                values: vec![costs.target_total_cost_cny],
            },
        ],
        reference_lines: Vec::new(),
    }
}

fn display_with_unit(value: &str, unit: &str) -> String {
    if value == "N/A" || unit.trim().is_empty() {
        value.to_owned()
    } else {
        format!("{value} {}", unit.trim())
    }
}

fn raw_quantity_repr(value: f64, unit: &str) -> String {
    if !value.is_finite() {
        return "N/A".to_owned();
    }
    let number = format!("{value}");
    if unit.trim().is_empty() {
        number
    } else {
        format!("{number} {}", unit.trim())
    }
}

fn build_evidence_traces(
    input: &ReportBuildInput<'_>,
    metadata: &ReportMetadata,
    key_metrics: &[FormattedQuantity],
    rule_checks: &[RuleCheckRowView],
) -> Vec<EvidenceTraceItem> {
    let mut traces = Vec::with_capacity(key_metrics.len() + rule_checks.len());
    for metric in key_metrics {
        traces.push(EvidenceTraceItem {
            trace_id: format!("EV-{:03}", traces.len() + 1),
            metric_or_rule: metric.metric_key.clone(),
            display_value: display_with_unit(&metric.display_value, &metric.display_unit),
            raw_value_repr: raw_quantity_repr(metric.raw_value, &metric.raw_unit),
            scenario_id: metadata.scenario_id.clone(),
            run_id: metadata.run_id.clone(),
            simulation_key: metadata.simulation_key.clone(),
            doc_hash: metadata.doc_hash.clone(),
            source_basis: format!("facts.json / {}", metric.source_label_zh),
        });
    }
    for (row, outcome) in rule_checks
        .iter()
        .zip(input.evaluation.rule_outcomes.iter())
    {
        let standard_clause = format!("{} {}", row.standard.trim(), row.clause.trim())
            .trim()
            .to_owned();
        let mut source_basis = if standard_clause.is_empty() {
            row.name.clone()
        } else {
            standard_clause
        };
        if let Some(basis) = &outcome.basis {
            let source_kind = match basis.status {
                hydro_domain::evaluation::BasisStatus::VerifiedStandard => "规范正文（已核验）",
                hydro_domain::evaluation::BasisStatus::PendingReview => "待核来源",
                hydro_domain::evaluation::BasisStatus::ProjectReference => "项目参考",
                hydro_domain::evaluation::BasisStatus::EngineeringPolicy => "软件策略",
            };
            source_basis.push_str(&format!(" / {source_kind}"));
            if !basis.note.trim().is_empty() {
                source_basis.push_str(&format!(" / {}", basis.note));
            }
            if !basis.applicable_conditions.trim().is_empty() {
                source_basis.push_str(&format!(" / 适用条件：{}", basis.applicable_conditions));
            }
            if !basis.authority_source.trim().is_empty() {
                source_basis.push_str(&format!(" / 权威来源：{}", basis.authority_source));
            }
            if let Some(mandatory) = basis.normative_mandatory {
                source_basis.push_str(&format!(
                    " / 规范强条：{}",
                    if mandatory { "是" } else { "否" }
                ));
            } else {
                source_basis.push_str(" / 规范强条：未核验");
            }
        }
        if let Some(id) = &row.element_id {
            source_basis.push_str(&format!(
                " / {id} / {} / {}",
                row.time_display, row.source_label_zh
            ));
        }
        traces.push(EvidenceTraceItem {
            trace_id: format!("EV-{:03}", traces.len() + 1),
            metric_or_rule: outcome.rule_id.clone(),
            display_value: row.observed_display.clone(),
            raw_value_repr: outcome.observed_value.map_or_else(
                || "N/A".to_owned(),
                |value| raw_quantity_repr(value, &outcome.unit),
            ),
            scenario_id: metadata.scenario_id.clone(),
            run_id: metadata.run_id.clone(),
            simulation_key: metadata.simulation_key.clone(),
            doc_hash: metadata.doc_hash.clone(),
            source_basis,
        });
    }
    traces
}
