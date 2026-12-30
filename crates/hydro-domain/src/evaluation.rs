//! 引擎无关的四轴结果评价与规则执行器。各轴独立，缺失数据不给虚假通过。
use crate::facts::{
    DataSufficiency, EngineeringCompliance, Evaluation, ExecutionStatus, ExtremeSource,
    NumericalHealth,
};
use crate::model::DemandModel;
use crate::rules::{
    ComparisonOperator, Discipline, Jurisdiction, ModelCapability, RuleDefinition,
    RuleOutcomeStatus, RuleSet, RuleSeverity, RuleSourceCategory, ScenarioType, VerificationStatus,
};
use crate::units::{DiameterMm, FlowM3S};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ModelCapabilities {
    pub has_1d_network: bool,
    pub has_surface_2d_coupling: bool,
    pub is_calibrated: bool,
    pub water_quality_enabled: bool,
    pub has_ground_elevation_data: bool,
    pub accident_baseline_demand_m3s: Option<FlowM3S>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub enum ContinuityReading {
    Measured(f64),
    NotApplicable,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct SwmmNumericalSnapshot {
    pub runoff_err: ContinuityReading,
    pub flow_err: ContinuityReading,
    pub qual_err: ContinuityReading,
    pub verification_issue: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct EpanetNumericalSnapshot {
    pub demand_model: DemandModel,
    pub warnings: Vec<String>,
    pub has_negative_pressure: bool,
    pub has_unconverged_warning: bool,
    pub emitter_excluded_for_customer_demand: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct NumericalPolicy {
    /// SWMM 连续性误差警告阈值（百分比，绝对值比较）。
    pub swmm_continuity_warn_pct: f64,
    /// SWMM 连续性误差失败阈值（百分比，绝对值比较）。
    pub swmm_continuity_fail_pct: f64,
    pub policy_note: String,
}

impl Default for NumericalPolicy {
    fn default() -> Self {
        Self {
            swmm_continuity_warn_pct: 2.0,
            swmm_continuity_fail_pct: 5.0,
            policy_note: "默认保守工程策略（连续性误差警告 2%、失败 5%），非国家强制规范。".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct MetricObservation {
    pub metric_key: String,
    pub value: f64,
    pub unit: String,
    pub element_id: Option<String>,
    pub time_seconds: Option<f64>,
    pub source: ExtremeSource,
    pub diameter_mm: Option<DiameterMm>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct EvaluationInput {
    pub discipline: Discipline,
    pub scenario_type: ScenarioType,
    pub execution: ExecutionStatus,
    pub capabilities: ModelCapabilities,
    pub epanet_numerical: Option<EpanetNumericalSnapshot>,
    pub swmm_numerical: Option<SwmmNumericalSnapshot>,
    pub observations: Vec<MetricObservation>,
    /// Some means the model inventory was checked. One entry per unobserved
    /// circular conduit, None inside the list means the diameter is unknown.
    #[serde(default)]
    pub missing_circular_depths: Option<Vec<Option<DiameterMm>>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub enum BasisStatus {
    /// 已独立审校的规范正文条款。
    VerifiedStandard,
    PendingReview,
    ProjectReference,
    EngineeringPolicy,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RuleBasis {
    pub status: BasisStatus,
    pub jurisdiction: Jurisdiction,
    pub effective_from: String,
    #[serde(default)]
    pub effective_until: Option<String>,
    pub scenario_types: Vec<ScenarioType>,
    pub diameter_band_mm: Option<(f64, Option<f64>)>,
    pub note: String,
    /// 规范强制性条文属性，独立于软件控制级别 `severity`；None 表示未核验。
    #[serde(default)]
    pub normative_mandatory: Option<bool>,
    #[serde(default)]
    pub source_category: RuleSourceCategory,
    #[serde(default)]
    pub verification_status: VerificationStatus,
    #[serde(default)]
    pub authority_source: String,
    #[serde(default)]
    pub applicable_conditions: String,
}

impl From<&RuleDefinition> for RuleBasis {
    fn from(rule: &RuleDefinition) -> Self {
        let status = if rule.verification_status == VerificationStatus::Verified
            && rule.source_category == RuleSourceCategory::StandardClause
        {
            BasisStatus::VerifiedStandard
        } else if rule.source_category == RuleSourceCategory::SoftwareStrategy
            || rule.verification_status == VerificationStatus::EngineeringStrategy
            || rule.standard == "SWMM 工程默认策略"
        {
            BasisStatus::EngineeringPolicy
        } else if rule.source_category == RuleSourceCategory::ProjectReference
            || rule.verification_status == VerificationStatus::ProjectSpecific
            || rule.jurisdiction == Jurisdiction::Project
        {
            BasisStatus::ProjectReference
        } else {
            BasisStatus::PendingReview
        };
        Self {
            status,
            jurisdiction: rule.jurisdiction,
            effective_from: rule.effective_from.clone(),
            effective_until: rule.effective_until.clone(),
            scenario_types: rule.scenario_types.clone(),
            diameter_band_mm: rule.diameter_band_mm,
            note: rule.note.clone(),
            normative_mandatory: rule.normative_mandatory,
            source_category: rule.source_category,
            verification_status: rule.verification_status,
            authority_source: rule.authority_source.clone(),
            applicable_conditions: rule.applicable_conditions.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct DepthCoverage {
    pub observed: usize,
    pub missing: usize,
    pub unclassified: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RuleOutcome {
    /// Frozen with the run. Absent on historic records, never filled from today's rules.
    #[serde(default)]
    pub basis: Option<RuleBasis>,
    #[serde(default)]
    pub diameter_mm: Option<DiameterMm>,
    #[serde(default)]
    pub depth_coverage: Option<DepthCoverage>,
    pub rule_id: String,
    pub name: String,
    pub standard: String,
    pub clause: String,
    pub severity: RuleSeverity,
    pub status: RuleOutcomeStatus,
    #[serde(default)]
    pub operator: Option<ComparisonOperator>,
    pub observed_value: Option<f64>,
    pub threshold: f64,
    pub threshold_max: Option<f64>,
    pub unit: String,
    pub element_id: Option<String>,
    pub time_seconds: Option<f64>,
    pub source: Option<ExtremeSource>,
    pub requires_human_review: bool,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AxisAssessment<T> {
    pub status: T,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct EvaluationReport {
    pub summary: Evaluation,
    pub execution: AxisAssessment<ExecutionStatus>,
    pub numerical: AxisAssessment<NumericalHealth>,
    pub compliance: AxisAssessment<EngineeringCompliance>,
    pub data: AxisAssessment<DataSufficiency>,
    pub ruleset_id: String,
    pub ruleset_version: String,
    pub numerical_policy: NumericalPolicy,
    pub rule_outcomes: Vec<RuleOutcome>,
}

fn capability_missing(cap: ModelCapability, caps: &ModelCapabilities) -> bool {
    match cap {
        ModelCapability::OneDimensionalNetwork => !caps.has_1d_network,
        ModelCapability::Surface2dCoupling => !caps.has_surface_2d_coupling,
        ModelCapability::GroundElevationData => !caps.has_ground_elevation_data,
        ModelCapability::CalibratedModel => !caps.is_calibrated,
        ModelCapability::WaterQualityEnabled => !caps.water_quality_enabled,
        ModelCapability::AccidentBaselineProvided => caps.accident_baseline_demand_m3s.is_none(),
    }
}

fn capability_label(cap: ModelCapability) -> &'static str {
    match cap {
        ModelCapability::OneDimensionalNetwork => "一维管网模型",
        ModelCapability::Surface2dCoupling => "二维地表耦合模型",
        ModelCapability::GroundElevationData => "地表高程地形数据",
        ModelCapability::CalibratedModel => "已标定模型",
        ModelCapability::WaterQualityEnabled => "水质模块",
        ModelCapability::AccidentBaselineProvided => "事故基准水量",
    }
}

fn operator_label(op: ComparisonOperator) -> &'static str {
    match op {
        ComparisonOperator::Gte => ">=",
        ComparisonOperator::Lte => "<=",
        ComparisonOperator::Gt => ">",
        ComparisonOperator::Lt => "<",
        ComparisonOperator::Between => "∈",
    }
}

fn with_band_reason(
    rule: &RuleDefinition,
    status: RuleOutcomeStatus,
    reason: String,
) -> RuleOutcome {
    RuleOutcome {
        basis: Some(rule.into()),
        rule_id: rule.rule_id.clone(),
        name: rule.name.clone(),
        standard: rule.standard.clone(),
        clause: rule.clause.clone(),
        severity: rule.severity,
        status,
        operator: Some(rule.operator),
        diameter_mm: None,
        depth_coverage: None,
        observed_value: None,
        threshold: rule.threshold,
        threshold_max: rule.threshold_max,
        unit: rule.unit.clone(),
        element_id: None,
        time_seconds: None,
        source: None,
        requires_human_review: rule.requires_human_review,
        reason,
    }
}

fn band_contains(band: (f64, Option<f64>), diameter: DiameterMm) -> bool {
    let d = diameter.0;
    d >= band.0 && band.1.is_none_or(|max| d <= max)
}

fn band_label(band: (f64, Option<f64>)) -> String {
    match band.1 {
        Some(max) => format!("DN{}~DN{}", band.0, max),
        None => format!("DN{} 及以上", band.0),
    }
}

fn violate(rule: &RuleDefinition, value: f64) -> bool {
    match rule.operator {
        ComparisonOperator::Lte => value > rule.threshold,
        ComparisonOperator::Lt => value >= rule.threshold,
        ComparisonOperator::Gte => value < rule.threshold,
        ComparisonOperator::Gt => value <= rule.threshold,
        ComparisonOperator::Between => {
            value < rule.threshold || rule.threshold_max.is_some_and(|max| value > max)
        }
    }
}

/// 越界距离；在阈值内返回 0。用于在多个观测中挑选最不利者。
fn exceedance(rule: &RuleDefinition, value: f64) -> f64 {
    match rule.operator {
        ComparisonOperator::Lte | ComparisonOperator::Lt => (value - rule.threshold).max(0.0),
        ComparisonOperator::Gte | ComparisonOperator::Gt => (rule.threshold - value).max(0.0),
        ComparisonOperator::Between => {
            if value < rule.threshold {
                rule.threshold - value
            } else if let Some(max) = rule.threshold_max {
                (value - max).max(0.0)
            } else {
                0.0
            }
        }
    }
}

fn safe_missing_status(rule: &RuleDefinition) -> RuleOutcomeStatus {
    match rule.missing_input_result {
        RuleOutcomeStatus::NotApplicable => RuleOutcomeStatus::NotApplicable,
        _ => RuleOutcomeStatus::Unknown,
    }
}

fn normalize_unit_token(unit: &str) -> String {
    unit.trim().replace("m³", "m3").to_ascii_lowercase()
}

/// 将观测值从 `obs_unit` 归一化为 `rule_unit`；单位不兼容或未知时返回 `None`。
/// 若调用方未填写观测单位（空串），按规则原单位直通以兼容旧版/简写观测构造。
fn convert_to_rule_unit(value: f64, obs_unit: &str, rule_unit: &str) -> Option<f64> {
    let from = normalize_unit_token(obs_unit);
    let to = normalize_unit_token(rule_unit);
    if from.is_empty() || from == to {
        return Some(value);
    }
    match (from.as_str(), to.as_str()) {
        // 压力
        ("kpa", "pa") => Some(value * 1_000.0),
        ("mpa", "pa") => Some(value * 1_000_000.0),
        ("pa", "kpa") => Some(value / 1_000.0),
        ("mpa", "kpa") => Some(value * 1_000.0),
        ("pa", "mpa") => Some(value / 1_000_000.0),
        ("kpa", "mpa") => Some(value / 1_000.0),
        // 流速
        ("ft/s", "m/s") | ("fps", "m/s") => Some(value * 0.3048),
        ("m/s", "ft/s") | ("m/s", "fps") => Some(value / 0.3048),
        // 长度
        ("mm", "m") => Some(value / 1_000.0),
        ("m", "mm") => Some(value * 1_000.0),
        ("ft", "m") => Some(value * 0.3048),
        ("m", "ft") => Some(value / 0.3048),
        // 比例与百分比
        ("h/d", "ratio") | ("ratio", "h/d") => Some(value),
        ("%", "ratio") => Some(value / 100.0),
        ("ratio", "%") => Some(value * 100.0),
        // 流量
        ("l/s", "m3/s") | ("lps", "m3/s") => Some(value / 1_000.0),
        ("m3/s", "l/s") | ("m3/s", "lps") => Some(value * 1_000.0),
        ("cfs", "m3/s") => Some(value * 0.028_316_846_592),
        ("m3/s", "cfs") => Some(value / 0.028_316_846_592),
        _ => None,
    }
}

fn evaluate_rule(rule: &RuleDefinition, input: &EvaluationInput) -> RuleOutcome {
    let caps = &input.capabilities;

    if !rule.threshold.is_finite()
        || rule.threshold_max.is_some_and(|max| !max.is_finite())
        || (rule.operator == ComparisonOperator::Between
            && rule.threshold_max.is_none_or(|max| rule.threshold > max))
    {
        return with_band_reason(
            rule,
            RuleOutcomeStatus::Unknown,
            "规则阈值非有限或区间顺序无效，无法判定。".into(),
        );
    }

    if rule
        .required_capabilities
        .contains(&ModelCapability::WaterQualityEnabled)
        && !caps.water_quality_enabled
    {
        return with_band_reason(
            rule,
            RuleOutcomeStatus::NotApplicable,
            "未启用水质模块，该规则不适用。".into(),
        );
    }

    for cap in &rule.required_capabilities {
        if capability_missing(*cap, caps) {
            let reason = rule.boundary_disclaimer.clone().unwrap_or_else(|| {
                format!("模型缺少所需能力：{}，无法判定。", capability_label(*cap))
            });
            return with_band_reason(rule, RuleOutcomeStatus::Unknown, reason);
        }
    }

    if rule.rule_id == "drainage.road_ponding_depth"
        && (!caps.has_surface_2d_coupling || !caps.has_ground_elevation_data)
    {
        let reason = rule.boundary_disclaimer.clone().unwrap_or_else(|| {
            "道路积水深度判定需同时具备二维地表漫流耦合与地表高程地形数据，当前模型条件不足，无法判定。"
                .into()
        });
        return with_band_reason(rule, RuleOutcomeStatus::Unknown, reason);
    }

    if rule.rule_id == "water.accident_supply_ratio" {
        let admitted = input
            .epanet_numerical
            .as_ref()
            .is_some_and(|s| s.emitter_excluded_for_customer_demand);
        if !admitted {
            return with_band_reason(
                rule,
                RuleOutcomeStatus::Unknown,
                "事故供水率须采用扣除 emitter 流量后的有效用户供水量，当前快照未确认已扣除 emitter 流量。".into(),
            );
        }
    }

    let missing_status = safe_missing_status(rule);
    let same_metric: Vec<&MetricObservation> = input
        .observations
        .iter()
        .filter(|o| o.metric_key == rule.metric_key)
        .collect();

    let mut has_incomplete_diameter = false;
    let matching: Vec<&MetricObservation> = match rule.diameter_band_mm {
        None => same_metric.clone(),
        Some(band) => {
            if !band.0.is_finite() || band.1.is_some_and(|max| !max.is_finite() || max < band.0) {
                return with_band_reason(
                    rule,
                    RuleOutcomeStatus::Unknown,
                    "规则管径分段定义无效，无法判定。".into(),
                );
            }
            let mut valid_diameter_count = 0usize;
            let mut hit: Vec<&MetricObservation> = Vec::new();
            for &o in &same_metric {
                match o.diameter_mm {
                    Some(d) if d.0.is_finite() && d.0 > 0.0 => {
                        valid_diameter_count += 1;
                        if band_contains(band, d) {
                            hit.push(o);
                        }
                    }
                    _ => {
                        has_incomplete_diameter = true;
                    }
                }
            }
            if hit.is_empty() {
                if same_metric.is_empty() {
                    return with_band_reason(
                        rule,
                        missing_status,
                        format!("缺少指标 {} 的观测值。", rule.metric_key),
                    );
                }
                if has_incomplete_diameter {
                    return with_band_reason(
                        rule,
                        missing_status,
                        format!(
                            "指标 {} 存在缺少有效管径信息的观测值，无法确认管径段 {} 的合规状态。",
                            rule.metric_key,
                            band_label(band)
                        ),
                    );
                }
                if valid_diameter_count > 0 {
                    return with_band_reason(
                        rule,
                        RuleOutcomeStatus::NotApplicable,
                        format!(
                            "没有落在适用管径段 {} 的观测值（存在其他管径的同类观测）。",
                            band_label(band)
                        ),
                    );
                }
                return with_band_reason(
                    rule,
                    missing_status,
                    format!("缺少指标 {} 的观测值。", rule.metric_key),
                );
            }
            hit
        }
    };

    if matching.is_empty() {
        return with_band_reason(
            rule,
            missing_status,
            format!("缺少指标 {} 的观测值。", rule.metric_key),
        );
    }

    let mut normalized: Vec<(&MetricObservation, f64)> = Vec::with_capacity(matching.len());
    for obs in matching {
        if !obs.value.is_finite() {
            return with_band_reason(
                rule,
                RuleOutcomeStatus::Unknown,
                format!(
                    "指标 {} 的匹配观测值包含非有限数（NaN/Infinity），无法判定。",
                    rule.metric_key
                ),
            );
        }
        let Some(converted) = convert_to_rule_unit(obs.value, &obs.unit, &rule.unit) else {
            return with_band_reason(
                rule,
                RuleOutcomeStatus::Unknown,
                format!(
                    "指标 {} 的观测单位 {:?} 与规则单位 {:?} 不一致且无法安全换算，无法判定。",
                    rule.metric_key, obs.unit, rule.unit
                ),
            );
        };
        if !converted.is_finite() {
            return with_band_reason(
                rule,
                RuleOutcomeStatus::Unknown,
                format!(
                    "指标 {} 单位换算后溢出为非有限数，无法判定。",
                    rule.metric_key
                ),
            );
        }
        normalized.push((obs, converted));
    }

    let worst = normalized
        .iter()
        .copied()
        .max_by(|(_, a), (_, b)| match rule.operator {
            ComparisonOperator::Lte | ComparisonOperator::Lt => a.total_cmp(b),
            ComparisonOperator::Gte | ComparisonOperator::Gt => b.total_cmp(a),
            ComparisonOperator::Between => exceedance(rule, *a)
                .total_cmp(&exceedance(rule, *b))
                .then(a.total_cmp(b)),
        });
    let Some((obs, obs_value)) = worst else {
        return with_band_reason(
            rule,
            missing_status,
            format!("缺少指标 {} 的观测值。", rule.metric_key),
        );
    };

    let is_violation = violate(rule, obs_value);
    if !is_violation && has_incomplete_diameter {
        return with_band_reason(
            rule,
            RuleOutcomeStatus::Unknown,
            format!(
                "指标 {} 存在缺少有效管径信息的观测值，虽已匹配样本未超标但无法排除未标注管径管段的超标风险。",
                rule.metric_key
            ),
        );
    }
    let status = if is_violation {
        RuleOutcomeStatus::Violation
    } else {
        RuleOutcomeStatus::Compliant
    };
    let threshold_text = match (rule.operator, rule.threshold_max) {
        (ComparisonOperator::Between, Some(max)) => {
            format!("[{}, {}]", rule.threshold, max)
        }
        (op, _) => format!("{} {}", operator_label(op), rule.threshold),
    };
    let reason = if is_violation {
        format!(
            "最不利观测值 {} {} {} 阈值 {}。",
            obs_value,
            rule.unit,
            if rule.operator == ComparisonOperator::Between {
                "超出"
            } else {
                "违反"
            },
            threshold_text
        )
    } else {
        format!(
            "最不利观测值 {} {} 满足阈值 {}。",
            obs_value, rule.unit, threshold_text
        )
    };

    RuleOutcome {
        basis: Some(rule.into()),
        rule_id: rule.rule_id.clone(),
        name: rule.name.clone(),
        standard: rule.standard.clone(),
        clause: rule.clause.clone(),
        severity: rule.severity,
        status,
        operator: Some(rule.operator),
        diameter_mm: obs.diameter_mm,
        depth_coverage: None,
        observed_value: Some(obs_value),
        threshold: rule.threshold,
        threshold_max: rule.threshold_max,
        unit: rule.unit.clone(),
        element_id: obs.element_id.clone(),
        time_seconds: obs.time_seconds,
        source: Some(obs.source),
        requires_human_review: rule.requires_human_review,
        reason,
    }
}

fn swmm_numerical(
    snapshot: &SwmmNumericalSnapshot,
    policy: &NumericalPolicy,
    water_quality_enabled: bool,
) -> AxisAssessment<NumericalHealth> {
    let policy_valid = policy.swmm_continuity_warn_pct.is_finite()
        && policy.swmm_continuity_fail_pct.is_finite()
        && policy.swmm_continuity_warn_pct >= 0.0
        && policy.swmm_continuity_fail_pct >= 0.0
        && policy.swmm_continuity_warn_pct <= policy.swmm_continuity_fail_pct;
    if !policy_valid {
        return AxisAssessment {
            status: NumericalHealth::Unknown,
            reasons: vec![format!(
                "SWMM 连续性误差策略无效：警告阈值 {:?}%、失败阈值 {:?}%，需为有限非负数且警告阈值不高于失败阈值。",
                policy.swmm_continuity_warn_pct, policy.swmm_continuity_fail_pct
            )],
        };
    }

    if let Some(issue) = snapshot
        .verification_issue
        .as_ref()
        .filter(|s| !s.trim().is_empty())
    {
        return AxisAssessment {
            status: NumericalHealth::Fail,
            reasons: vec![format!("SWMM 验证问题：{issue}")],
        };
    }

    let mut readings = vec![
        ("runoff_err", snapshot.runoff_err),
        ("flow_err", snapshot.flow_err),
    ];
    if water_quality_enabled {
        readings.push(("qual_err", snapshot.qual_err));
    }

    let mut measured_count = 0usize;
    let mut fail_reasons = Vec::new();
    let mut warn_reasons = Vec::new();
    let mut unknown_reasons = Vec::new();
    for (name, reading) in readings {
        match reading {
            ContinuityReading::Measured(e) => {
                measured_count += 1;
                if !e.is_finite() {
                    fail_reasons.push(format!("{name} = {e} 为非有限连续性误差，判定失败。"));
                    continue;
                }
                let a = e.abs();
                if a > policy.swmm_continuity_fail_pct {
                    fail_reasons.push(format!(
                        "{name} = {e:.3}%，绝对值超过失败阈值 {}%。",
                        policy.swmm_continuity_fail_pct
                    ));
                } else if a > policy.swmm_continuity_warn_pct {
                    warn_reasons.push(format!(
                        "{name} = {e:.3}%，绝对值超过警告阈值 {}%。",
                        policy.swmm_continuity_warn_pct
                    ));
                }
            }
            ContinuityReading::Unknown => {
                unknown_reasons.push(format!("{name} 连续性误差未知。"));
            }
            ContinuityReading::NotApplicable => {
                if name == "qual_err" && water_quality_enabled {
                    unknown_reasons.push("已启用水质模块但缺少 qual_err 连续性误差读数。".into());
                }
            }
        }
    }

    if !fail_reasons.is_empty() {
        return AxisAssessment {
            status: NumericalHealth::Fail,
            reasons: fail_reasons,
        };
    }
    if !warn_reasons.is_empty() {
        let mut reasons = warn_reasons;
        reasons.extend(unknown_reasons);
        return AxisAssessment {
            status: NumericalHealth::Warn,
            reasons,
        };
    }
    if !unknown_reasons.is_empty() {
        return AxisAssessment {
            status: NumericalHealth::Unknown,
            reasons: unknown_reasons,
        };
    }
    if measured_count == 0 {
        return AxisAssessment {
            status: NumericalHealth::Unknown,
            reasons: vec!["SWMM 三项连续性误差均为 NotApplicable，缺少可评价的连续性误差。".into()],
        };
    }
    AxisAssessment {
        status: NumericalHealth::Pass,
        reasons: vec![format!(
            "SWMM 已测连续性误差绝对值均不超过警告阈值 {}%。",
            policy.swmm_continuity_warn_pct
        )],
    }
}

fn epanet_numerical(snapshot: &EpanetNumericalSnapshot) -> AxisAssessment<NumericalHealth> {
    if snapshot.has_unconverged_warning {
        return AxisAssessment {
            status: NumericalHealth::Fail,
            reasons: vec!["EPANET 出现未收敛警告。".into()],
        };
    }
    let mut reasons = Vec::new();
    if snapshot.has_negative_pressure {
        reasons.push("EPANET 存在负压节点。".to_string());
    }
    if !snapshot.warnings.is_empty() {
        reasons.push(format!("EPANET 警告：{}", snapshot.warnings.join("；")));
    }
    if !reasons.is_empty() {
        return AxisAssessment {
            status: NumericalHealth::Warn,
            reasons,
        };
    }
    AxisAssessment {
        status: NumericalHealth::Pass,
        reasons: vec!["EPANET 收敛且无警告。".into()],
    }
}

fn numerical_health(
    input: &EvaluationInput,
    policy: &NumericalPolicy,
) -> AxisAssessment<NumericalHealth> {
    match input.discipline {
        Discipline::WaterSupply => {
            if let Some(snapshot) = &input.epanet_numerical {
                epanet_numerical(snapshot)
            } else if input.swmm_numerical.is_some() {
                AxisAssessment {
                    status: NumericalHealth::Unknown,
                    reasons: vec![
                        "给水工况仅提供了 SWMM 数值快照，引擎与学科不匹配，无法判定。".into(),
                    ],
                }
            } else {
                AxisAssessment {
                    status: NumericalHealth::Unknown,
                    reasons: vec!["缺少 EPANET 数值求解快照，数值健康无法判定。".into()],
                }
            }
        }
        Discipline::Drainage => {
            if let Some(snapshot) = &input.swmm_numerical {
                swmm_numerical(snapshot, policy, input.capabilities.water_quality_enabled)
            } else if input.epanet_numerical.is_some() {
                AxisAssessment {
                    status: NumericalHealth::Unknown,
                    reasons: vec![
                        "排水工况仅提供了 EPANET 数值快照，引擎与学科不匹配，无法判定。".into(),
                    ],
                }
            } else {
                AxisAssessment {
                    status: NumericalHealth::Unknown,
                    reasons: vec!["缺少 SWMM 数值求解快照，数值健康无法判定。".into()],
                }
            }
        }
    }
}

/// Only a checked inventory can distinguish an absent band from missing samples.
/// A measured violation remains conclusive even when another pipe is unobserved.
fn assess_depth_coverage(
    rule: &RuleDefinition,
    input: &EvaluationInput,
    outcome: &mut RuleOutcome,
) {
    let (Some(band), Some(gaps)) = (rule.diameter_band_mm, &input.missing_circular_depths) else {
        return;
    };
    if rule.metric_key != "drainage.max_relative_water_depth"
        || !band.0.is_finite()
        || band.1.is_some_and(|max| !max.is_finite() || max < band.0)
    {
        return;
    }
    let observed = input
        .observations
        .iter()
        .filter(|o| {
            o.metric_key == rule.metric_key && o.diameter_mm.is_some_and(|d| band_contains(band, d))
        })
        .count();
    let missing = gaps
        .iter()
        .flatten()
        .filter(|d| band_contains(band, **d))
        .count();
    let unclassified = gaps
        .iter()
        .copied()
        .chain(
            input
                .observations
                .iter()
                .filter(|o| o.metric_key == rule.metric_key)
                .map(|o| o.diameter_mm),
        )
        .filter(|diameter| diameter.is_none_or(|d| !d.0.is_finite() || d.0 <= 0.0))
        .count();
    if missing + unclassified > 0 && outcome.status != RuleOutcomeStatus::Violation {
        *outcome = with_band_reason(
            rule,
            RuleOutcomeStatus::Unknown,
            "逐管峰值或时刻缺失，需补算后判定。".into(),
        );
    } else if observed + missing + unclassified == 0
        && rule
            .required_capabilities
            .iter()
            .all(|cap| !capability_missing(*cap, &input.capabilities))
    {
        *outcome = with_band_reason(
            rule,
            RuleOutcomeStatus::NotApplicable,
            format!("模型中无 {} 圆管。", band_label(band)),
        );
    }
    outcome.reason.push_str(&format!(
        " 本档圆管覆盖 {observed}/{}，管径未明 {unclassified}。",
        observed + missing
    ));
    if let Some(d) = outcome.diameter_mm {
        outcome.reason.push_str(&format!(" 模型内径 {} mm。", d.0));
    }
    outcome.depth_coverage = Some(DepthCoverage {
        observed,
        missing,
        unclassified,
    });
}

/// 四轴评价入口。
pub fn evaluate(
    input: &EvaluationInput,
    ruleset: &RuleSet,
    policy: &NumericalPolicy,
) -> EvaluationReport {
    let execution = AxisAssessment {
        status: input.execution,
        reasons: vec![format!("执行状态：{:?}。", input.execution)],
    };

    let numerical = if input.execution == ExecutionStatus::Success {
        numerical_health(input, policy)
    } else {
        AxisAssessment {
            status: NumericalHealth::Unknown,
            reasons: vec!["执行未成功，数值健康无法评价，不给通过结论。".into()],
        }
    };

    let mut rule_outcomes = Vec::new();
    let compliance = if input.execution != ExecutionStatus::Success {
        AxisAssessment {
            status: EngineeringCompliance::Unknown,
            reasons: vec!["执行未成功，工程合规无法评价。".into()],
        }
    } else {
        for rule in ruleset.matches(input.discipline, input.scenario_type) {
            let mut outcome = evaluate_rule(rule, input);
            assess_depth_coverage(rule, input, &mut outcome);
            rule_outcomes.push(outcome);
        }
        let mut reasons = rule_outcomes
            .iter()
            .filter(|o| o.status != RuleOutcomeStatus::NotApplicable)
            .map(|o| format!("{}: {:?} — {}", o.rule_id, o.status, o.reason))
            .collect::<Vec<_>>();
        let has_violation = rule_outcomes
            .iter()
            .any(|o| o.status == RuleOutcomeStatus::Violation);
        let has_unknown = rule_outcomes
            .iter()
            .any(|o| o.status == RuleOutcomeStatus::Unknown);
        let has_compliant = rule_outcomes
            .iter()
            .any(|o| o.status == RuleOutcomeStatus::Compliant);
        let status = if has_violation {
            EngineeringCompliance::Violation
        } else if has_unknown {
            EngineeringCompliance::Unknown
        } else if has_compliant {
            EngineeringCompliance::Compliant
        } else {
            reasons.push("没有适用的已评价规则，合规状态未知。".into());
            EngineeringCompliance::Unknown
        };
        AxisAssessment { status, reasons }
    };

    let data = {
        let mut reasons = Vec::new();
        let unknown_rules: Vec<&str> = rule_outcomes
            .iter()
            .filter(|o| o.status == RuleOutcomeStatus::Unknown)
            .map(|o| o.rule_id.as_str())
            .collect();
        let mut incomplete = false;
        if input
            .missing_circular_depths
            .as_ref()
            .is_some_and(|gaps| !gaps.is_empty())
        {
            incomplete = true;
            reasons.push("圆管充满度逐管观测不完整，需要补算。".into());
        }
        if !unknown_rules.is_empty() {
            incomplete = true;
            reasons.push(format!(
                "存在因缺失输入或模型能力不足而无法判定的规则：{}。",
                unknown_rules.join("、")
            ));
        }
        if input.discipline == Discipline::Drainage && !input.capabilities.has_ground_elevation_data
        {
            incomplete = true;
            reasons.push("排水场景缺少地表高程数据，数据充分性不足。".into());
        }
        if incomplete {
            AxisAssessment {
                status: DataSufficiency::Incomplete,
                reasons,
            }
        } else if !input.capabilities.is_calibrated {
            AxisAssessment {
                status: DataSufficiency::Unverified,
                reasons: vec!["模型未标定，数据充分性未经率定验证。".into()],
            }
        } else {
            AxisAssessment {
                status: DataSufficiency::Sufficient,
                reasons: vec!["关键输入、模型能力与标定状态均满足评价需要。".into()],
            }
        }
    };

    let mut compliance = compliance;
    match numerical.status {
        NumericalHealth::Fail | NumericalHealth::Unknown => {
            compliance.reasons.push(format!(
                "警告：数值健康为 {:?}，工程合规结论需结合数值结果谨慎解读（四轴独立，不覆盖已检出的工程违规）。",
                numerical.status
            ));
        }
        _ => {}
    }

    let summary = Evaluation {
        execution: execution.status,
        numerical: numerical.status,
        compliance: compliance.status,
        data: data.status,
    };

    EvaluationReport {
        summary,
        execution,
        numerical,
        compliance,
        data,
        ruleset_id: ruleset.ruleset_id.clone(),
        ruleset_version: ruleset.version.clone(),
        numerical_policy: policy.clone(),
        rule_outcomes,
    }
}
