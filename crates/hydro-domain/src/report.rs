//! 报告视图模型契约：纯领域层的确定性展示格式化与强类型视图结构，不依赖 I/O 或 UI。
use crate::cost::{CostCompleteness, CostEstimate};
use crate::evaluation::{EvaluationReport, RuleOutcome};
use crate::facts::{
    DataSufficiency, EngineeringCompliance, ExecutionStatus, ExtremeSource, NumericalHealth,
};
use crate::rules::{Discipline, RuleOutcomeStatus, RuleSeverity, ScenarioType};
use serde::{Deserialize, Serialize};

const PA_PER_MPA: f64 = 1_000_000.0;

/// 固定小数位格式化：非有限值返回 `N/A`，四舍五入后为零的负数规范化为正零。
pub fn format_fixed(value: f64, decimals: usize) -> String {
    if !value.is_finite() {
        return "N/A".to_owned();
    }
    let rendered = format!("{value:.decimals$}");
    if rendered.starts_with('-') && rendered[1..].chars().all(|ch| ch == '0' || ch == '.') {
        rendered[1..].to_owned()
    } else {
        rendered
    }
}

/// 人民币金额显示：千分位分组并保留 2 位小数；非有限值返回 `N/A`。
pub fn format_currency_cny(value: f64) -> String {
    if !value.is_finite() {
        return "N/A".to_owned();
    }
    let fixed = format_fixed(value, 2);
    let (sign, unsigned) = match fixed.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", fixed.as_str()),
    };
    let (integer, fraction) = unsigned.split_once('.').unwrap_or((unsigned, "00"));
    let mut grouped = String::with_capacity(integer.len() + integer.len() / 3 + 1);
    for (index, ch) in integer.chars().enumerate() {
        if index > 0 && (integer.len() - index) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    format!("{sign}{grouped}.{fraction}")
}

/// 秒数显示为 `HH:MM:SS`（四舍五入到整秒）；非有限值或负值返回 `N/A`。
pub fn format_time_seconds(seconds: f64) -> String {
    if !seconds.is_finite() || seconds < 0.0 {
        return "N/A".to_owned();
    }
    let total = seconds.round() as u64;
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let secs = total % 60;
    format!("{hours:02}:{minutes:02}:{secs:02}")
}

fn pressure_metric_display(
    raw_value: f64,
    raw_unit: &str,
    label_zh: &str,
) -> (String, String, usize, String) {
    let unit = raw_unit.trim();
    if unit.eq_ignore_ascii_case("Pa") {
        (
            format_fixed(raw_value / PA_PER_MPA, 3),
            "MPa".to_owned(),
            3,
            label_zh.to_owned(),
        )
    } else if unit.eq_ignore_ascii_case("kPa") {
        (
            format_fixed(raw_value / 1_000.0, 3),
            "MPa".to_owned(),
            3,
            label_zh.to_owned(),
        )
    } else if unit.eq_ignore_ascii_case("MPa") {
        (
            format_fixed(raw_value, 3),
            "MPa".to_owned(),
            3,
            label_zh.to_owned(),
        )
    } else {
        (
            format_fixed(raw_value, 3),
            raw_unit.to_owned(),
            3,
            label_zh.to_owned(),
        )
    }
}

fn velocity_metric_display(
    raw_value: f64,
    raw_unit: &str,
    label_zh: &str,
) -> (String, String, usize, String) {
    let unit = raw_unit.trim();
    if unit.eq_ignore_ascii_case("m/s") || unit.is_empty() {
        (
            format_fixed(raw_value, 2),
            "m/s".to_owned(),
            2,
            label_zh.to_owned(),
        )
    } else if unit.eq_ignore_ascii_case("ft/s") || unit.eq_ignore_ascii_case("fps") {
        (
            format_fixed(raw_value * 0.3048, 2),
            "m/s".to_owned(),
            2,
            label_zh.to_owned(),
        )
    } else {
        (
            format_fixed(raw_value, 2),
            raw_unit.to_owned(),
            2,
            label_zh.to_owned(),
        )
    }
}

/// 指标显示映射：返回 `(display_value, display_unit, decimals, chinese_label)`。
pub fn format_metric_display(
    metric_key: &str,
    raw_value: f64,
    raw_unit: &str,
) -> (String, String, usize, String) {
    let unit = raw_unit.trim();
    match metric_key {
        "water.min_pressure_pa" => pressure_metric_display(raw_value, raw_unit, "最不利节点压力"),
        "water.max_pressure_pa" => pressure_metric_display(raw_value, raw_unit, "节点最高压力"),
        "water.max_velocity_ms" => velocity_metric_display(raw_value, raw_unit, "管段最大流速"),
        "drainage.max_velocity_ms" => {
            velocity_metric_display(raw_value, raw_unit, "排水管段最大流速")
        }
        "water.accident_supply_ratio" => {
            if unit.eq_ignore_ascii_case("ratio") || unit.is_empty() {
                (
                    format_fixed(raw_value * 100.0, 1),
                    "%".to_owned(),
                    1,
                    "事故工况有效供水率（扣emitter）".to_owned(),
                )
            } else if unit == "%" {
                (
                    format_fixed(raw_value, 1),
                    "%".to_owned(),
                    1,
                    "事故工况有效供水率（扣emitter）".to_owned(),
                )
            } else {
                (
                    format_fixed(raw_value, 3),
                    raw_unit.to_owned(),
                    3,
                    "事故工况有效供水率（扣emitter）".to_owned(),
                )
            }
        }
        "drainage.max_relative_water_depth" => {
            let display_unit = if unit.eq_ignore_ascii_case("ratio")
                || unit.eq_ignore_ascii_case("h/D")
                || unit.is_empty()
            {
                "h/D".to_owned()
            } else {
                raw_unit.to_owned()
            };
            (
                format_fixed(raw_value, 3),
                display_unit,
                3,
                "管段最大充满度（h/D）".to_owned(),
            )
        }
        "drainage.max_flooding_rate_m3s" | "drainage.max_node_flooding_rate_m3s" => {
            let display_unit =
                if unit.eq_ignore_ascii_case("m3/s") || unit == "m³/s" || unit.is_empty() {
                    "m³/s".to_owned()
                } else {
                    raw_unit.to_owned()
                };
            (
                format_fixed(raw_value, 3),
                display_unit,
                3,
                "节点最大溢流流量".to_owned(),
            )
        }
        "drainage.max_node_depth_m" => {
            let (val, du) = if unit.eq_ignore_ascii_case("m") || unit.is_empty() {
                (raw_value, "m".to_owned())
            } else if unit.eq_ignore_ascii_case("ft") {
                (raw_value * 0.3048, "m".to_owned())
            } else {
                (raw_value, raw_unit.to_owned())
            };
            (format_fixed(val, 2), du, 2, "节点最大水深".to_owned())
        }
        "drainage.road_ponding_depth_m" => {
            let (val, du) = if unit.eq_ignore_ascii_case("m") || unit.is_empty() {
                (raw_value, "m".to_owned())
            } else if unit.eq_ignore_ascii_case("mm") {
                (raw_value / 1_000.0, "m".to_owned())
            } else {
                (raw_value, raw_unit.to_owned())
            };
            (format_fixed(val, 3), du, 3, "道路积水深度".to_owned())
        }
        "drainage.qual_continuity_err_pct" | "swmm.quality_continuity_err_pct" => {
            let display_unit = if unit == "%" || unit.is_empty() {
                "%".to_owned()
            } else {
                raw_unit.to_owned()
            };
            (
                format_fixed(raw_value, 2),
                display_unit,
                2,
                "水质连续性误差".to_owned(),
            )
        }
        _ => (
            format_fixed(raw_value, 3),
            raw_unit.to_owned(),
            3,
            metric_key.to_owned(),
        ),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ReportMetadata {
    pub report_id: String,
    pub report_title: String,
    pub project_id: String,
    pub project_name: String,
    pub discipline: Discipline,
    pub discipline_label: String,
    pub scenario_id: String,
    pub scenario_name: String,
    pub scenario_type: ScenarioType,
    pub scenario_type_label: String,
    pub base_scenario_id: Option<String>,
    pub base_scenario_name: Option<String>,
    pub engine_name: String,
    pub engine_tag: String,
    pub ruleset_id: String,
    pub ruleset_version: String,
    pub generated_at: String,
    pub author_note: String,
    pub doc_hash: String,
    pub simulation_key: Option<String>,
    pub run_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct FormattedQuantity {
    pub metric_key: String,
    pub label_zh: String,
    pub raw_value: f64,
    pub raw_unit: String,
    pub display_value: String,
    pub display_unit: String,
    pub decimals: usize,
    pub element_id: Option<String>,
    pub time_seconds: Option<f64>,
    pub time_display: String,
    pub source: ExtremeSource,
    pub source_label_zh: String,
    pub scenario_id: String,
    pub run_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AxisView {
    pub axis_key: String,
    pub axis_label_zh: String,
    pub status_code: String,
    pub status_label_zh: String,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct FourAxisSummaryView {
    pub execution: AxisView,
    pub numerical: AxisView,
    pub compliance: AxisView,
    pub data: AxisView,
    pub overall_disclaimer: String,
    pub has_human_review_items: bool,
    pub numerical_policy_note: String,
}

fn execution_status_code(status: ExecutionStatus) -> &'static str {
    match status {
        ExecutionStatus::Success => "Success",
        ExecutionStatus::Failed => "Failed",
        ExecutionStatus::Cancelled => "Cancelled",
        ExecutionStatus::TimedOut => "TimedOut",
    }
}

fn execution_status_label(status: ExecutionStatus) -> &'static str {
    match status {
        ExecutionStatus::Success => "成功",
        ExecutionStatus::Failed => "失败",
        ExecutionStatus::Cancelled => "已取消",
        ExecutionStatus::TimedOut => "超时",
    }
}

fn numerical_status_code(status: NumericalHealth) -> &'static str {
    match status {
        NumericalHealth::Pass => "Pass",
        NumericalHealth::Warn => "Warn",
        NumericalHealth::Fail => "Fail",
        NumericalHealth::Unknown => "Unknown",
    }
}

fn numerical_status_label(status: NumericalHealth) -> &'static str {
    match status {
        NumericalHealth::Pass => "通过",
        NumericalHealth::Warn => "警告",
        NumericalHealth::Fail => "失败",
        NumericalHealth::Unknown => "未知",
    }
}

fn compliance_status_code(status: EngineeringCompliance) -> &'static str {
    match status {
        EngineeringCompliance::Compliant => "Compliant",
        EngineeringCompliance::Violation => "Violation",
        EngineeringCompliance::Unknown => "Unknown",
    }
}

fn compliance_status_label(status: EngineeringCompliance) -> &'static str {
    match status {
        EngineeringCompliance::Compliant => "合规",
        EngineeringCompliance::Violation => "违规",
        EngineeringCompliance::Unknown => "未知",
    }
}

fn data_status_code(status: DataSufficiency) -> &'static str {
    match status {
        DataSufficiency::Sufficient => "Sufficient",
        DataSufficiency::Incomplete => "Incomplete",
        DataSufficiency::Unverified => "Unverified",
    }
}

fn data_status_label(status: DataSufficiency) -> &'static str {
    match status {
        DataSufficiency::Sufficient => "充分",
        DataSufficiency::Incomplete => "不完整",
        DataSufficiency::Unverified => "未验证",
    }
}

fn overall_disclaimer_notes(report: &EvaluationReport) -> Vec<String> {
    let mut notes = Vec::new();
    match report.execution.status {
        ExecutionStatus::Success => {}
        ExecutionStatus::Failed => {
            notes.push("执行状态为失败，数值健康与工程合规均未评价，不得据此判定通过。".to_owned())
        }
        ExecutionStatus::Cancelled => {
            notes.push("执行已取消，结果不完整，不得据此判定通过。".to_owned())
        }
        ExecutionStatus::TimedOut => {
            notes.push("执行超时，结果不完整，不得据此判定通过。".to_owned())
        }
    }
    match report.numerical.status {
        NumericalHealth::Pass => {}
        NumericalHealth::Warn => {
            notes.push("数值健康为警告，结果存在数值风险，需人工复核后使用。".to_owned())
        }
        NumericalHealth::Fail => {
            notes.push("数值健康为失败，当前数值结果不可作为工程结论依据。".to_owned())
        }
        NumericalHealth::Unknown => {
            notes.push("数值健康未知，缺少充分数值依据，不得视为通过。".to_owned())
        }
    }
    match report.compliance.status {
        EngineeringCompliance::Compliant => {}
        EngineeringCompliance::Violation => {
            notes.push("工程合规存在违规项，须逐条整改并人工复核。".to_owned())
        }
        EngineeringCompliance::Unknown => notes.push(
            "工程合规存在未知项（缺失输入、模型能力不足或执行未成功），不得视为合规。".to_owned(),
        ),
    }
    match report.data.status {
        DataSufficiency::Sufficient => {}
        DataSufficiency::Incomplete => {
            notes.push("数据充分性为不完整，缺失输入或模型能力不足导致结论不完整。".to_owned())
        }
        DataSufficiency::Unverified => {
            notes.push("数据充分性未验证（模型未标定），结论仅供参考。".to_owned())
        }
    }
    notes
}

impl FourAxisSummaryView {
    /// 从评价报告构造四轴摘要：四轴各自保留原始状态，绝不压扁为单一 PASS。
    pub fn from_report(report: &EvaluationReport) -> Self {
        let execution_status = report.execution.status;
        let numerical_status = report.numerical.status;
        let compliance_status = report.compliance.status;
        let data_status = report.data.status;

        let notes = overall_disclaimer_notes(report);
        let overall_disclaimer = if notes.is_empty() {
            "四轴独立评价：执行成功、数值健康通过、工程合规、数据充分；四轴不合并为单一 PASS 结论，结论仅对应当前模型、规则版本与假设条件，仍需人工审查。".to_owned()
        } else {
            format!("四轴独立评价提示：{}", notes.join(" "))
        };

        let has_human_review_items = report.rule_outcomes.iter().any(|outcome| {
            outcome.requires_human_review && outcome.status != RuleOutcomeStatus::NotApplicable
        });

        Self {
            execution: AxisView {
                axis_key: "execution".to_owned(),
                axis_label_zh: "执行".to_owned(),
                status_code: execution_status_code(execution_status).to_owned(),
                status_label_zh: execution_status_label(execution_status).to_owned(),
                reasons: report.execution.reasons.clone(),
            },
            numerical: AxisView {
                axis_key: "numerical".to_owned(),
                axis_label_zh: "数值健康".to_owned(),
                status_code: numerical_status_code(numerical_status).to_owned(),
                status_label_zh: numerical_status_label(numerical_status).to_owned(),
                reasons: report.numerical.reasons.clone(),
            },
            compliance: AxisView {
                axis_key: "compliance".to_owned(),
                axis_label_zh: "工程合规".to_owned(),
                status_code: compliance_status_code(compliance_status).to_owned(),
                status_label_zh: compliance_status_label(compliance_status).to_owned(),
                reasons: report.compliance.reasons.clone(),
            },
            data: AxisView {
                axis_key: "data".to_owned(),
                axis_label_zh: "数据充分性".to_owned(),
                status_code: data_status_code(data_status).to_owned(),
                status_label_zh: data_status_label(data_status).to_owned(),
                reasons: report.data.reasons.clone(),
            },
            overall_disclaimer,
            has_human_review_items,
            numerical_policy_note: report.numerical_policy.policy_note.clone(),
        }
    }
}

fn severity_label_zh(severity: RuleSeverity) -> &'static str {
    match severity {
        RuleSeverity::Mandatory => "软件必检",
        RuleSeverity::Recommended => "推荐",
        RuleSeverity::Advisory => "建议",
    }
}

fn rule_status_label_zh(status: RuleOutcomeStatus) -> &'static str {
    match status {
        RuleOutcomeStatus::Compliant => "合规",
        RuleOutcomeStatus::Violation => "违规",
        RuleOutcomeStatus::Unknown => "未知",
        RuleOutcomeStatus::NotApplicable => "不适用",
    }
}

fn extreme_source_label_zh(source: ExtremeSource) -> &'static str {
    match source {
        ExtremeSource::InternalStepPeak => "内部时间步峰值",
        ExtremeSource::ReportStepExtreme => "报告时刻极值",
    }
}

/// 规则显示规格：`(display_unit, decimals, scale)`。
fn rule_display_spec(rule_id: &str, unit: &str) -> (String, usize, f64) {
    if rule_id.contains("pressure") || unit == "Pa" || unit == "MPa" {
        return match unit {
            "MPa" => ("MPa".to_owned(), 3, 1.0),
            "Pa" | "" => ("MPa".to_owned(), 3, 1.0 / PA_PER_MPA),
            other => (other.to_owned(), 3, 1.0),
        };
    }
    if rule_id == "water.accident_supply_ratio" {
        return ("%".to_owned(), 1, 100.0);
    }
    if rule_id.starts_with("drainage.sewer_fill_") {
        return ("h/D".to_owned(), 3, 1.0);
    }
    match unit {
        "ratio" => ("%".to_owned(), 1, 100.0),
        "m3/s" => ("m³/s".to_owned(), 3, 1.0),
        "m/s" => ("m/s".to_owned(), 2, 1.0),
        "m" => ("m".to_owned(), 3, 1.0),
        "%" => ("%".to_owned(), 2, 1.0),
        other => (other.to_owned(), 3, 1.0),
    }
}

fn threshold_operator(rule_id: &str) -> Option<&'static str> {
    match rule_id {
        "water.min_service_pressure"
        | "water.accident_supply_ratio"
        | "drainage.min_self_cleansing_velocity" => Some("≥"),
        "water.max_working_pressure"
        | "water.pipe_max_velocity"
        | "drainage.max_scour_velocity"
        | "drainage.node_flooding_zero"
        | "drainage.road_ponding_depth" => Some("≤"),
        id if id.starts_with("drainage.sewer_fill_") => Some("≤"),
        _ => None,
    }
}

fn display_value_with_unit(value: f64, decimals: usize, unit: &str) -> String {
    let rendered = format_fixed(value, decimals);
    if rendered == "N/A" || unit.is_empty() {
        rendered
    } else {
        format!("{rendered} {unit}")
    }
}

fn operator_symbol(outcome: &RuleOutcome) -> Option<&'static str> {
    if let Some(op) = outcome.operator {
        return match op {
            crate::rules::ComparisonOperator::Gte => Some("≥"),
            crate::rules::ComparisonOperator::Lte => Some("≤"),
            crate::rules::ComparisonOperator::Gt => Some(">"),
            crate::rules::ComparisonOperator::Lt => Some("<"),
            crate::rules::ComparisonOperator::Between => None,
        };
    }
    threshold_operator(&outcome.rule_id)
}

fn display_threshold(outcome: &RuleOutcome, unit: &str, decimals: usize, scale: f64) -> String {
    if let Some(max) = outcome.threshold_max {
        let low = format_fixed(outcome.threshold * scale, decimals);
        let high = format_fixed(max * scale, decimals);
        if low == "N/A" || high == "N/A" {
            return "N/A".to_owned();
        }
        if unit.is_empty() {
            format!("[{low}, {high}]")
        } else {
            format!("[{low}, {high}] {unit}")
        }
    } else {
        let threshold = format_fixed(outcome.threshold * scale, decimals);
        if threshold == "N/A" {
            return "N/A".to_owned();
        }
        let body = if unit.is_empty() {
            threshold
        } else {
            format!("{threshold} {unit}")
        };
        match operator_symbol(outcome) {
            Some(operator) => format!("{operator} {body}"),
            None => body,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RuleCheckRowView {
    pub rule_id: String,
    pub name: String,
    pub standard: String,
    pub clause: String,
    pub severity_label_zh: String,
    pub status: RuleOutcomeStatus,
    pub status_label_zh: String,
    pub observed_display: String,
    pub threshold_display: String,
    pub element_id: Option<String>,
    pub time_display: String,
    pub source_label_zh: String,
    pub requires_human_review: bool,
    pub review_label_zh: String,
    pub reason: String,
}

impl RuleCheckRowView {
    /// 由规则结果构造核查行：压力 Pa→MPa、占比→%、充满度 h/D 均与展示单位一致。
    pub fn from_outcome(outcome: &RuleOutcome) -> Self {
        let (display_unit, decimals, scale) = rule_display_spec(&outcome.rule_id, &outcome.unit);
        let observed_display = match outcome.observed_value {
            Some(value) => display_value_with_unit(value * scale, decimals, &display_unit),
            None => "N/A".to_owned(),
        };
        let threshold_display = display_threshold(outcome, &display_unit, decimals, scale);
        let time_display = outcome
            .time_seconds
            .map_or_else(|| "N/A".to_owned(), format_time_seconds);
        let source_label_zh = outcome.source.map_or_else(
            || "N/A".to_owned(),
            |s| extreme_source_label_zh(s).to_owned(),
        );
        let review_label_zh = if outcome.requires_human_review {
            "需人工复核".to_owned()
        } else {
            "无需人工复核".to_owned()
        };
        Self {
            rule_id: outcome.rule_id.clone(),
            name: outcome.name.clone(),
            standard: match outcome.basis.as_ref().map(|basis| &basis.status) {
                Some(crate::evaluation::BasisStatus::PendingReview) => {
                    format!("待核 · {}", outcome.standard)
                }
                Some(crate::evaluation::BasisStatus::ProjectReference) => {
                    format!("项目参考 · {}", outcome.standard)
                }
                Some(crate::evaluation::BasisStatus::EngineeringPolicy) => {
                    format!("软件策略 · {}", outcome.standard)
                }
                Some(crate::evaluation::BasisStatus::VerifiedStandard) => outcome.standard.clone(),
                None => format!("历史依据待核 · {}", outcome.standard),
            },
            clause: outcome.clause.clone(),
            severity_label_zh: severity_label_zh(outcome.severity).to_owned(),
            status: outcome.status,
            status_label_zh: rule_status_label_zh(outcome.status).to_owned(),
            observed_display,
            threshold_display,
            element_id: outcome.element_id.clone(),
            time_display,
            source_label_zh,
            requires_human_review: outcome.requires_human_review,
            review_label_zh,
            reason: outcome.reason.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct SpecQuantityRowView {
    pub spec_id: String,
    pub nominal_dn_label: String,
    pub pipe_count: usize,
    pub total_length_m: f64,
    pub length_display: String,
    pub unit_price_display: String,
    pub subtotal_display: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct CostSummaryView {
    pub price_book_id: String,
    pub price_book_source: String,
    pub completeness: CostCompleteness,
    pub completeness_label_zh: String,
    pub total_length_display: String,
    pub priced_length_display: String,
    pub unpriced_length_display: String,
    pub total_cost_cny: f64,
    pub total_cost_display: String,
    pub total_cost_wan_display: String,
    pub by_spec: Vec<SpecQuantityRowView>,
    pub unpriced_elements: Vec<String>,
    pub disclaimer: String,
}

fn display_length(length_m: f64) -> String {
    let rendered = format_fixed(length_m, 2);
    if rendered == "N/A" {
        rendered
    } else {
        format!("{rendered} m")
    }
}

fn display_money(value: f64, suffix: &str) -> String {
    let rendered = format_currency_cny(value);
    if rendered == "N/A" || suffix.is_empty() {
        rendered
    } else {
        format!("{rendered} {suffix}")
    }
}

fn completeness_label_zh(completeness: CostCompleteness) -> &'static str {
    match completeness {
        CostCompleteness::Complete => "完整",
        CostCompleteness::Partial => "部分缺价",
        CostCompleteness::MissingPrices => "全部缺价",
    }
}

fn is_sample_reference(price_book_source: &str) -> bool {
    price_book_source.contains("示例") || price_book_source.contains("参考价")
}

impl CostSummaryView {
    /// 由造价估算构造显示视图；缺价与示例参考价均显式声明，不静默归零。
    pub fn from_estimate(estimate: &CostEstimate, price_book_source: &str) -> Self {
        let unpriced_list = if estimate.unpriced_elements.is_empty() {
            "无".to_owned()
        } else {
            estimate.unpriced_elements.join("、")
        };
        let mut disclaimer_parts = vec![
            "本造价为基础估算，仅按管材与安装综合单价乘以管长计算，不含阀门、构筑物、土方、措施费、税费等其他费用。".to_owned(),
        ];
        match estimate.completeness {
            CostCompleteness::Complete => {
                disclaimer_parts.push("工程量计价完整，全部管段均已计价。".to_owned());
            }
            CostCompleteness::Partial => disclaimer_parts.push(format!(
                "部分管段缺价：未计价长度 {}，缺价构件 {} 项（{}）；未计价部分未计入总价，总造价仅为已计价部分合计，不代表完整工程造价。",
                display_length(estimate.unpriced_length_m.0),
                estimate.unpriced_elements.len(),
                unpriced_list
            )),
            CostCompleteness::MissingPrices => {
                if estimate.items.is_empty() {
                    disclaimer_parts.push(
                        "没有可计价管段，总造价为 0 不代表实际造价，请补充有效价目表后重新估算。"
                            .to_owned(),
                    );
                } else {
                    disclaimer_parts.push(format!(
                        "全部管段缺价：未计价长度 {}，缺价构件 {} 项（{}）；总造价 0 仅为占位，不代表实际造价，请补充有效价目表后重新估算。",
                        display_length(estimate.unpriced_length_m.0),
                        estimate.unpriced_elements.len(),
                        unpriced_list
                    ));
                }
            }
        }
        if estimate.is_sample_reference || is_sample_reference(price_book_source) {
            disclaimer_parts.push(
                "价目表为示例参考价，非国家定额，仅用于测试与流程演示，不得作为正式计价依据。"
                    .to_owned(),
            );
        } else if !price_book_source.trim().is_empty() {
            disclaimer_parts.push(format!("价目表来源：{}。", price_book_source.trim()));
        }

        let by_spec = estimate
            .by_spec
            .iter()
            .map(|summary| SpecQuantityRowView {
                spec_id: summary.spec_id.clone(),
                nominal_dn_label: format!("DN{}", summary.nominal_dn_mm.0),
                pipe_count: summary.pipe_count,
                total_length_m: summary.total_length_m.0,
                length_display: display_length(summary.total_length_m.0),
                unit_price_display: summary
                    .unit_price_cny_per_m
                    .map_or_else(|| "N/A".to_owned(), |price| display_money(price.0, "元/m")),
                subtotal_display: summary
                    .subtotal_cny
                    .map_or_else(|| "N/A".to_owned(), format_currency_cny),
            })
            .collect();

        Self {
            price_book_id: estimate.price_book_id.clone(),
            price_book_source: price_book_source.to_owned(),
            completeness: estimate.completeness,
            completeness_label_zh: completeness_label_zh(estimate.completeness).to_owned(),
            total_length_display: display_length(estimate.total_length_m.0),
            priced_length_display: display_length(estimate.priced_length_m.0),
            unpriced_length_display: display_length(estimate.unpriced_length_m.0),
            total_cost_cny: estimate.total_cost_cny,
            total_cost_display: format_currency_cny(estimate.total_cost_cny),
            total_cost_wan_display: format!(
                "{} 万元",
                format_fixed(estimate.total_cost_cny / 10_000.0, 2)
            ),
            by_spec,
            unpriced_elements: estimate.unpriced_elements.clone(),
            disclaimer: disclaimer_parts.join(" "),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ComparisonMetricRowView {
    pub metric_key: String,
    pub label_zh: String,
    pub unit_display: String,
    pub base_display: String,
    pub target_display: String,
    pub delta_display: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ComparisonRuleChangeRowView {
    pub rule_id: String,
    pub standard_clause: String,
    pub base_status_zh: String,
    pub target_status_zh: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ScenarioComparisonView {
    pub base_scenario_id: String,
    pub base_scenario_name: String,
    pub target_scenario_id: String,
    pub target_scenario_name: String,
    pub base_cost_display: String,
    pub target_cost_display: String,
    pub delta_cost_display: String,
    pub cost_completeness_note: String,
    pub metric_rows: Vec<ComparisonMetricRowView>,
    pub rule_changes: Vec<ComparisonRuleChangeRowView>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub enum ChartKind {
    Bar,
    GroupedBar,
    Line,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ChartReferenceLine {
    pub label: String,
    pub value: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ChartSeries {
    pub name: String,
    pub values: Vec<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct FigureSpec {
    pub figure_id: String,
    pub figure_number: String,
    pub caption: String,
    pub kind: ChartKind,
    pub x_label: String,
    pub y_label: String,
    pub y_unit: String,
    pub categories: Vec<String>,
    pub series: Vec<ChartSeries>,
    pub reference_lines: Vec<ChartReferenceLine>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct TableIndexEntry {
    pub table_id: String,
    pub table_number: String,
    pub caption: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct SectionEntry {
    pub section_number: String,
    pub title: String,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct EvidenceTraceItem {
    pub trace_id: String,
    pub metric_or_rule: String,
    pub display_value: String,
    pub raw_value_repr: String,
    pub scenario_id: String,
    pub run_id: Option<String>,
    pub simulation_key: Option<String>,
    pub doc_hash: String,
    pub source_basis: String,
}

/// 复核记录免责声明：复核不代表模型采用、规范授权，也不改变评价结论。
pub const PROJECT_EVIDENCE_REVIEW_DISCLAIMER: &str = "复核记录仅表示项目资料已由复核人确认，不代表水力模型采用该资料，也不构成规范授权或合规依据，不改变四轴评价、规则核查、造价估算及既有结论。";
/// 历史运行缺少冻结证据快照时的兼容说明。
pub const PROJECT_EVIDENCE_HISTORY_NOTE: &str = "本次运行未关联项目资料证据冻结快照（历史运行或无快照数据），不附已复核项目资料证据追溯；报告评价与结论保持不变。";

/// 已复核确认的项目资料证据追溯行（仅确认记录进入此结构）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, schemars::JsonSchema)]
pub struct ProjectEvidenceAppendixRow {
    pub evidence_id: String,
    pub kind: String,
    pub file_name: String,
    pub content_hash: String,
    pub locator: String,
    pub base_date: String,
    pub raw_value: String,
    pub unit_conversion: String,
    pub reviewer: String,
    pub reviewed_on: String,
    pub review_note: String,
    pub version: String,
    pub flags: String,
    pub fingerprint: String,
}

/// 冻结在本次运行快照上的项目资料证据附录模型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ProjectEvidenceAppendix {
    pub snapshot_available: bool,
    pub revision: u64,
    pub snapshot_note: String,
    pub confirmed_rows: Vec<ProjectEvidenceAppendixRow>,
    pub pending_count: usize,
    pub rejected_count: usize,
    pub pending_disclosure: String,
    pub rejected_disclosure: String,
    pub review_disclaimer: String,
}

impl Default for ProjectEvidenceAppendix {
    fn default() -> Self {
        Self {
            snapshot_available: false,
            revision: 0,
            snapshot_note: PROJECT_EVIDENCE_HISTORY_NOTE.to_owned(),
            confirmed_rows: Vec::new(),
            pending_count: 0,
            rejected_count: 0,
            pending_disclosure: "无待复核项目资料证据。".to_owned(),
            rejected_disclosure: "无已驳回项目资料证据。".to_owned(),
            review_disclaimer: PROJECT_EVIDENCE_REVIEW_DISCLAIMER.to_owned(),
        }
    }
}

fn default_contract_version() -> String {
    crate::CONTRACT_VERSION.to_owned()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ReportViewModel {
    #[serde(default = "default_contract_version")]
    pub contract_version: String,
    pub metadata: ReportMetadata,
    pub sections: Vec<SectionEntry>,
    pub tables: Vec<TableIndexEntry>,
    pub four_axis: FourAxisSummaryView,
    pub key_metrics: Vec<FormattedQuantity>,
    pub rule_checks: Vec<RuleCheckRowView>,
    pub cost_summary: CostSummaryView,
    pub comparison: Option<ScenarioComparisonView>,
    pub figures: Vec<FigureSpec>,
    pub evidence_traces: Vec<EvidenceTraceItem>,
    /// 本次运行冻结的项目资料证据附录；独立字段保存，不再编码进 evidence_traces。
    #[serde(default)]
    pub project_evidence: ProjectEvidenceAppendix,
}

impl ReportViewModel {
    /// 按固定章节顺位统一生成 1–7 节、表 1–表 6，并按顺序重排图 1、图 2…。
    pub fn assign_standard_numbering(&mut self) {
        let compliant_count = self
            .rule_checks
            .iter()
            .filter(|row| row.status == RuleOutcomeStatus::Compliant)
            .count();
        let violation_count = self
            .rule_checks
            .iter()
            .filter(|row| row.status == RuleOutcomeStatus::Violation)
            .count();
        let unknown_count = self
            .rule_checks
            .iter()
            .filter(|row| row.status == RuleOutcomeStatus::Unknown)
            .count();
        let not_applicable_count = self
            .rule_checks
            .iter()
            .filter(|row| row.status == RuleOutcomeStatus::NotApplicable)
            .count();
        let review_count = self
            .rule_checks
            .iter()
            .filter(|row| row.requires_human_review)
            .count();
        let comparison_summary = match &self.comparison {
            Some(comparison) => format!(
                "对比基准“{}”与目标“{}”：{} 项指标、{} 项规则状态变化。",
                comparison.base_scenario_name,
                comparison.target_scenario_name,
                comparison.metric_rows.len(),
                comparison.rule_changes.len()
            ),
            None => "未提供方案对比。".to_owned(),
        };

        self.sections = vec![
            SectionEntry {
                section_number: "1".to_owned(),
                title: "项目与场景概况".to_owned(),
                summary: format!(
                    "项目：{}（{}）；学科：{}；场景：{}（{}）；引擎：{} {}。",
                    self.metadata.project_name,
                    self.metadata.project_id,
                    self.metadata.discipline_label,
                    self.metadata.scenario_name,
                    self.metadata.scenario_type_label,
                    self.metadata.engine_name,
                    self.metadata.engine_tag
                ),
            },
            SectionEntry {
                section_number: "2".to_owned(),
                title: "四轴评价结论".to_owned(),
                summary: format!(
                    "执行：{}；数值健康：{}；工程合规：{}；数据充分性：{}。",
                    self.four_axis.execution.status_label_zh,
                    self.four_axis.numerical.status_label_zh,
                    self.four_axis.compliance.status_label_zh,
                    self.four_axis.data.status_label_zh
                ),
            },
            SectionEntry {
                section_number: "3".to_owned(),
                title: "关键指标".to_owned(),
                summary: format!("共 {} 项关键指标。", self.key_metrics.len()),
            },
            SectionEntry {
                section_number: "4".to_owned(),
                title: "规范规则核查".to_owned(),
                summary: format!(
                    "共 {} 项规则核查：合规 {} 项、违规 {} 项、未知 {} 项、不适用 {} 项；需人工复核 {} 项。",
                    self.rule_checks.len(),
                    compliant_count,
                    violation_count,
                    unknown_count,
                    not_applicable_count,
                    review_count
                ),
            },
            SectionEntry {
                section_number: "5".to_owned(),
                title: "工程量与造价估算".to_owned(),
                summary: format!(
                    "造价完整性：{}；总造价 {}（{}）。",
                    self.cost_summary.completeness_label_zh,
                    self.cost_summary.total_cost_display,
                    self.cost_summary.total_cost_wan_display
                ),
            },
            SectionEntry {
                section_number: "6".to_owned(),
                title: "方案对比".to_owned(),
                summary: comparison_summary,
            },
            SectionEntry {
                section_number: "7".to_owned(),
                title: "证据溯源".to_owned(),
                summary: format!(
                    "共 {} 条证据溯源记录；文档哈希：{}。",
                    self.evidence_traces.len(),
                    self.metadata.doc_hash
                ),
            },
        ];

        self.tables = vec![
            TableIndexEntry {
                table_id: "table.key_metrics".to_owned(),
                table_number: "表 1".to_owned(),
                caption: "关键指标汇总表".to_owned(),
            },
            TableIndexEntry {
                table_id: "table.rule_checks".to_owned(),
                table_number: "表 2".to_owned(),
                caption: "规范规则核查表".to_owned(),
            },
            TableIndexEntry {
                table_id: "table.cost_summary".to_owned(),
                table_number: "表 3".to_owned(),
                caption: "管材规格工程量与造价汇总表".to_owned(),
            },
            TableIndexEntry {
                table_id: "table.comparison_metrics".to_owned(),
                table_number: "表 4".to_owned(),
                caption: "方案关键指标对比表".to_owned(),
            },
            TableIndexEntry {
                table_id: "table.comparison_rules".to_owned(),
                table_number: "表 5".to_owned(),
                caption: "方案规则状态变化表".to_owned(),
            },
            TableIndexEntry {
                table_id: "table.evidence_traces".to_owned(),
                table_number: "表 6".to_owned(),
                caption: "证据溯源表".to_owned(),
            },
        ];

        for (index, figure) in self.figures.iter_mut().enumerate() {
            figure.figure_number = format!("图 {}", index + 1);
        }
    }
}
