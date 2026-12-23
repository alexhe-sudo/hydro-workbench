//! 带版本、条文与适用条件的国标基础规则库。仅声明式阈值与受限比较操作符，不执行脚本。
use crate::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub enum Discipline {
    WaterSupply,
    Drainage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub enum ScenarioType {
    Normal,
    Fire,
    Accident,
    DesignStorm,
    DrainageCheck,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub enum RuleStatus {
    Active,
    Superseded,
    Draft,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub enum Jurisdiction {
    National,
    Local,
    Project,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub enum RuleSeverity {
    Mandatory,
    Recommended,
    Advisory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub enum ModelCapability {
    OneDimensionalNetwork,
    Surface2dCoupling,
    GroundElevationData,
    CalibratedModel,
    WaterQualityEnabled,
    AccidentBaselineProvided,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub enum ComparisonOperator {
    Gte,
    Lte,
    Gt,
    Lt,
    Between,
}

impl ComparisonOperator {
    /// 该比较方向下哪个观测值最不利：Lte/Lt 取最大值，Gte/Gt 取最小值。
    pub fn is_upper_bound(self) -> bool {
        matches!(self, Self::Lte | Self::Lt)
    }
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
pub enum RuleOutcomeStatus {
    Compliant,
    Violation,
    #[default]
    Unknown,
    NotApplicable,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RuleDefinition {
    pub rule_id: String,
    pub name: String,
    pub standard: String,
    pub clause: String,
    pub effective_from: String,
    pub status: RuleStatus,
    pub superseded_by: Option<String>,
    pub jurisdiction: Jurisdiction,
    pub discipline: Discipline,
    pub scenario_types: Vec<ScenarioType>,
    pub severity: RuleSeverity,
    pub requires_human_review: bool,
    pub required_capabilities: Vec<ModelCapability>,
    pub metric_key: String,
    pub operator: ComparisonOperator,
    pub threshold: f64,
    pub threshold_max: Option<f64>,
    pub unit: String,
    #[serde(default)]
    pub missing_input_result: RuleOutcomeStatus,
    pub diameter_band_mm: Option<(f64, Option<f64>)>,
    pub note: String,
    pub boundary_disclaimer: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RuleSet {
    pub ruleset_id: String,
    pub version: String,
    pub description: String,
    pub rules: Vec<RuleDefinition>,
}

/// 内置规则的具名字段构造草稿，避免长位置参数并保持每条规则的字段含义清晰。
struct RuleDraft {
    rule_id: &'static str,
    name: &'static str,
    standard: &'static str,
    clause: &'static str,
    effective_from: &'static str,
    jurisdiction: Jurisdiction,
    discipline: Discipline,
    scenario_types: &'static [ScenarioType],
    severity: RuleSeverity,
    requires_human_review: bool,
    required_capabilities: &'static [ModelCapability],
    metric_key: &'static str,
    operator: ComparisonOperator,
    threshold: f64,
    threshold_max: Option<f64>,
    unit: &'static str,
    diameter_band_mm: Option<(f64, Option<f64>)>,
    note: &'static str,
    boundary_disclaimer: Option<&'static str>,
}

impl RuleSet {
    pub fn from_json_str(json: &str) -> Result<Self> {
        let ruleset: Self =
            serde_json::from_str(json).map_err(|e| format!("invalid ruleset JSON: {e}"))?;
        ruleset.validate()?;
        Ok(ruleset)
    }

    /// 校验规则集中所有阈值、区间顺序、管径段和缺失输入结果是否安全有效。
    pub fn validate(&self) -> Result<()> {
        for rule in &self.rules {
            if !rule.threshold.is_finite() {
                return Err(format!(
                    "invalid rule {}: threshold must be finite",
                    rule.rule_id
                ));
            }
            if let Some(max) = rule.threshold_max {
                if !max.is_finite() {
                    return Err(format!(
                        "invalid rule {}: threshold_max must be finite",
                        rule.rule_id
                    ));
                }
                if rule.operator == ComparisonOperator::Between && rule.threshold > max {
                    return Err(format!(
                        "invalid rule {}: threshold ({}) > threshold_max ({max})",
                        rule.rule_id, rule.threshold
                    ));
                }
            } else if rule.operator == ComparisonOperator::Between {
                return Err(format!(
                    "invalid rule {}: Between operator requires threshold_max",
                    rule.rule_id
                ));
            }
            if !matches!(
                rule.missing_input_result,
                RuleOutcomeStatus::Unknown | RuleOutcomeStatus::NotApplicable
            ) {
                return Err(format!(
                    "invalid rule {}: missing_input_result must be Unknown or NotApplicable, got {:?}",
                    rule.rule_id, rule.missing_input_result
                ));
            }
            if let Some((min_d, max_d)) = rule.diameter_band_mm {
                if !min_d.is_finite() || min_d < 0.0 {
                    return Err(format!(
                        "invalid rule {}: diameter_band_mm min must be finite and non-negative",
                        rule.rule_id
                    ));
                }
                if let Some(max_d) = max_d
                    && (!max_d.is_finite() || max_d < min_d)
                {
                    return Err(format!(
                        "invalid rule {}: diameter_band_mm max must be finite and >= min",
                        rule.rule_id
                    ));
                }
            }
        }
        Ok(())
    }

    fn rule(draft: RuleDraft) -> RuleDefinition {
        RuleDefinition {
            rule_id: draft.rule_id.into(),
            name: draft.name.into(),
            standard: draft.standard.into(),
            clause: draft.clause.into(),
            effective_from: draft.effective_from.into(),
            status: RuleStatus::Active,
            superseded_by: None,
            jurisdiction: draft.jurisdiction,
            discipline: draft.discipline,
            scenario_types: draft.scenario_types.to_vec(),
            severity: draft.severity,
            requires_human_review: draft.requires_human_review,
            required_capabilities: draft.required_capabilities.to_vec(),
            metric_key: draft.metric_key.into(),
            operator: draft.operator,
            threshold: draft.threshold,
            threshold_max: draft.threshold_max,
            unit: draft.unit.into(),
            missing_input_result: RuleOutcomeStatus::Unknown,
            diameter_band_mm: draft.diameter_band_mm,
            note: draft.note.into(),
            boundary_disclaimer: draft.boundary_disclaimer.map(String::from),
        }
    }

    /// 内置国标基础规则集，与 `templates/rules/cn-gb-baseline.json` 等价。
    pub fn cn_gb_baseline() -> Self {
        use ComparisonOperator::*;
        use Discipline::*;
        use ScenarioType::*;
        let rules = vec![
            Self::rule(RuleDraft {
                rule_id: "water.min_service_pressure",
                name: "给水系统最小服务水压",
                standard: "项目筛查参考",
                clause: "最低服务水压",
                effective_from: "2026-12-23",
                jurisdiction: Jurisdiction::Project,
                discipline: WaterSupply,
                scenario_types: &[Normal],
                severity: RuleSeverity::Mandatory,
                requires_human_review: true,
                required_capabilities: &[],
                metric_key: "water.min_pressure_pa",
                operator: Gte,
                threshold: 140000.0,
                threshold_max: None,
                unit: "Pa",
                diameter_band_mm: None,
                note: "0.14 MPa 为项目参考值，需确认接管要求、建筑层数和供水条件。",
                boundary_disclaimer: None,
            }),
            Self::rule(RuleDraft {
                rule_id: "water.max_working_pressure",
                name: "给水管网最大工作压力",
                standard: "项目筛查参考",
                clause: "工作压力上限",
                effective_from: "2026-12-23",
                jurisdiction: Jurisdiction::Project,
                discipline: WaterSupply,
                scenario_types: &[Normal, Fire, Accident],
                severity: RuleSeverity::Recommended,
                requires_human_review: true,
                required_capabilities: &[],
                metric_key: "water.max_pressure_pa",
                operator: Lte,
                threshold: 600000.0,
                threshold_max: None,
                unit: "Pa",
                diameter_band_mm: None,
                note: "0.60 MPa 为项目参考值，需复核管材公称压力与实际工况。",
                boundary_disclaimer: None,
            }),
            Self::rule(RuleDraft {
                rule_id: "water.pipe_max_velocity",
                name: "给水管道最大设计流速",
                standard: "项目筛查参考",
                clause: "给水流速上限",
                effective_from: "2026-12-23",
                jurisdiction: Jurisdiction::Project,
                discipline: WaterSupply,
                scenario_types: &[Normal],
                severity: RuleSeverity::Recommended,
                requires_human_review: true,
                required_capabilities: &[],
                metric_key: "water.max_velocity_ms",
                operator: Lte,
                threshold: 2.5,
                threshold_max: None,
                unit: "m/s",
                diameter_band_mm: None,
                note: "2.5 m/s 为常规给水项目参考值，消防等特殊工况另行复核。",
                boundary_disclaimer: None,
            }),
            Self::rule(RuleDraft {
                rule_id: "water.accident_supply_ratio",
                name: "事故工况有效供水保障率",
                standard: "GB 55026-2022",
                clause: "7.2.7",
                effective_from: "2022-10-01",
                jurisdiction: Jurisdiction::National,
                discipline: WaterSupply,
                scenario_types: &[Accident],
                severity: RuleSeverity::Mandatory,
                requires_human_review: true,
                required_capabilities: &[
                    ModelCapability::OneDimensionalNetwork,
                    ModelCapability::AccidentBaselineProvided,
                ],
                metric_key: "water.accident_supply_ratio",
                operator: Gte,
                threshold: 0.70,
                threshold_max: None,
                unit: "ratio",
                diameter_band_mm: None,
                note: "须使用扣除 emitter 流量后的有效用户供水量；事故基准水量与有效供水量口径需人工复核。",
                boundary_disclaimer: None,
            }),
            Self::rule(RuleDraft {
                rule_id: "drainage.sewer_fill_dn200_300",
                name: "污水圆管最大设计充满度（DN200~DN300）",
                standard: "GB 50014-2021",
                clause: "5.2.4",
                effective_from: "2021-10-01",
                jurisdiction: Jurisdiction::National,
                discipline: Drainage,
                scenario_types: &[DrainageCheck],
                severity: RuleSeverity::Mandatory,
                requires_human_review: true,
                required_capabilities: &[],
                metric_key: "drainage.max_relative_water_depth",
                operator: Lte,
                threshold: 0.55,
                threshold_max: None,
                unit: "ratio",
                diameter_band_mm: Some((200.0, Some(300.0))),
                note: "按模型内径分档筛查 h/D。须复核重力流污水用途、设计条件、管径口径和表注。",
                boundary_disclaimer: None,
            }),
            Self::rule(RuleDraft {
                rule_id: "drainage.sewer_fill_dn350_450",
                name: "污水圆管最大设计充满度（DN350~DN450）",
                standard: "GB 50014-2021",
                clause: "5.2.4",
                effective_from: "2021-10-01",
                jurisdiction: Jurisdiction::National,
                discipline: Drainage,
                scenario_types: &[DrainageCheck],
                severity: RuleSeverity::Mandatory,
                requires_human_review: true,
                required_capabilities: &[],
                metric_key: "drainage.max_relative_water_depth",
                operator: Lte,
                threshold: 0.65,
                threshold_max: None,
                unit: "ratio",
                diameter_band_mm: Some((350.0, Some(450.0))),
                note: "按模型内径分档筛查 h/D。须复核重力流污水用途、设计条件、管径口径和表注。",
                boundary_disclaimer: None,
            }),
            Self::rule(RuleDraft {
                rule_id: "drainage.sewer_fill_dn500_900",
                name: "污水圆管最大设计充满度（DN500~DN900）",
                standard: "GB 50014-2021",
                clause: "5.2.4",
                effective_from: "2021-10-01",
                jurisdiction: Jurisdiction::National,
                discipline: Drainage,
                scenario_types: &[DrainageCheck],
                severity: RuleSeverity::Mandatory,
                requires_human_review: true,
                required_capabilities: &[],
                metric_key: "drainage.max_relative_water_depth",
                operator: Lte,
                threshold: 0.70,
                threshold_max: None,
                unit: "ratio",
                diameter_band_mm: Some((500.0, Some(900.0))),
                note: "按模型内径分档筛查 h/D。须复核重力流污水用途、设计条件、管径口径和表注。",
                boundary_disclaimer: None,
            }),
            Self::rule(RuleDraft {
                rule_id: "drainage.sewer_fill_dn1000_plus",
                name: "污水圆管最大设计充满度（DN1000 及以上）",
                standard: "GB 50014-2021",
                clause: "5.2.4",
                effective_from: "2021-10-01",
                jurisdiction: Jurisdiction::National,
                discipline: Drainage,
                scenario_types: &[DrainageCheck],
                severity: RuleSeverity::Mandatory,
                requires_human_review: true,
                required_capabilities: &[],
                metric_key: "drainage.max_relative_water_depth",
                operator: Lte,
                threshold: 0.75,
                threshold_max: None,
                unit: "ratio",
                diameter_band_mm: Some((1000.0, None)),
                note: "按模型内径分档筛查 h/D。须复核重力流污水用途、设计条件、管径口径和表注。",
                boundary_disclaimer: None,
            }),
            Self::rule(RuleDraft {
                rule_id: "drainage.min_self_cleansing_velocity",
                name: "排水管道最小设计流速（自清流速）",
                standard: "GB 50014-2021",
                clause: "5.2.7",
                effective_from: "2021-10-01",
                jurisdiction: Jurisdiction::National,
                discipline: Drainage,
                scenario_types: &[DrainageCheck, DesignStorm],
                severity: RuleSeverity::Recommended,
                requires_human_review: true,
                required_capabilities: &[],
                metric_key: "drainage.min_design_velocity_ms",
                operator: Gte,
                threshold: 0.60,
                threshold_max: None,
                unit: "m/s",
                diameter_band_mm: None,
                note: "污水管道在设计充满度下的最小设计流速基线（0.60 m/s），雨水/合流管及具体管材用途需人工复核。",
                boundary_disclaimer: None,
            }),
            Self::rule(RuleDraft {
                rule_id: "drainage.max_scour_velocity",
                name: "排水管道最大设计流速（防冲刷）",
                standard: "项目筛查参考",
                clause: "排水流速上限",
                effective_from: "2026-12-23",
                jurisdiction: Jurisdiction::Project,
                discipline: Drainage,
                scenario_types: &[DrainageCheck, DesignStorm],
                severity: RuleSeverity::Recommended,
                requires_human_review: true,
                required_capabilities: &[],
                metric_key: "drainage.max_velocity_ms",
                operator: Lte,
                threshold: 5.0,
                threshold_max: None,
                unit: "m/s",
                diameter_band_mm: None,
                note: "5.0 m/s 仅作非金属管道筛查参考，须核实材料、试验及设计条件。",
                boundary_disclaimer: None,
            }),
            Self::rule(RuleDraft {
                rule_id: "drainage.node_flooding_zero",
                name: "设计暴雨下一维管网检查井不溢流",
                standard: "项目筛查参考",
                clause: "节点零溢流",
                effective_from: "2026-12-23",
                jurisdiction: Jurisdiction::Project,
                discipline: Drainage,
                scenario_types: &[DesignStorm],
                severity: RuleSeverity::Mandatory,
                requires_human_review: true,
                required_capabilities: &[ModelCapability::OneDimensionalNetwork],
                metric_key: "drainage.max_node_flooding_rate_m3s",
                operator: Lte,
                threshold: 0.0,
                threshold_max: None,
                unit: "m3/s",
                diameter_band_mm: None,
                note: "设计暴雨下一维节点筛查，不能据此认定地表无积水。",
                boundary_disclaimer: None,
            }),
            Self::rule(RuleDraft {
                rule_id: "drainage.road_ponding_depth",
                name: "道路积水深度限值",
                standard: "项目筛查参考",
                clause: "道路积水深度",
                effective_from: "2026-12-23",
                jurisdiction: Jurisdiction::Project,
                discipline: Drainage,
                scenario_types: &[DesignStorm, DrainageCheck],
                severity: RuleSeverity::Mandatory,
                requires_human_review: true,
                required_capabilities: &[
                    ModelCapability::Surface2dCoupling,
                    ModelCapability::GroundElevationData,
                ],
                metric_key: "drainage.road_ponding_depth_m",
                operator: Lte,
                threshold: 0.15,
                threshold_max: None,
                unit: "m",
                diameter_band_mm: None,
                note: "0.15 m 仅作参考，须确认重现期、车道位置、退水时间、地形与二维耦合。",
                boundary_disclaimer: Some(
                    "当前一维管网模型可识别节点溢流风险，但缺乏地表地形与二维漫流数据，无法判定道路实际积水深度及退水时间。",
                ),
            }),
            Self::rule(RuleDraft {
                rule_id: "water_quality.continuity_applicable",
                name: "水质连续性误差参考区间",
                standard: "SWMM 工程默认策略",
                clause: "连续性检查",
                effective_from: "2026-01-01",
                jurisdiction: Jurisdiction::Project,
                discipline: Drainage,
                scenario_types: &[DesignStorm, DrainageCheck],
                severity: RuleSeverity::Advisory,
                requires_human_review: false,
                required_capabilities: &[ModelCapability::WaterQualityEnabled],
                metric_key: "swmm.quality_continuity_err_pct",
                operator: Between,
                threshold: -5.0,
                threshold_max: Some(5.0),
                unit: "%",
                diameter_band_mm: None,
                note: "启用水质模块时水质连续性误差应在 ±5% 参考区间内；非国家强制规范条文。",
                boundary_disclaimer: None,
            }),
        ];
        Self {
            ruleset_id: "cn-gb-baseline".into(),
            version: "0.2.0".into(),
            description:
                "工程筛查规则库。项目参考值须确认，规范条款与适用条件待核，软件控制级别不代表条文强制性。"
                    .into(),
            rules,
        }
    }

    pub fn matches(&self, discipline: Discipline, scenario: ScenarioType) -> Vec<&RuleDefinition> {
        self.rules
            .iter()
            .filter(|r| {
                r.status == RuleStatus::Active
                    && r.discipline == discipline
                    && r.scenario_types.contains(&scenario)
            })
            .collect()
    }
}
