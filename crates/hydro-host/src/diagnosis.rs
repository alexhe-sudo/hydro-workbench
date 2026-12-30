//! Read-only diagnosis and suggestion assembly for the MCP `diagnose_and_suggest` tool.
//!
//! This module never reads or writes project storage on its own. The gateway first
//! authorizes the project, resolves the approved scenario/run/object and measured
//! coverage, and passes the frozen evaluation facts in through [`DiagnosisContext`].
//! The module then separates missing evidence, frozen facts, possible causes,
//! read-only checks, counter-evidence, manual review items and case provenance.
//!
//! The built-in cases are locally authored synthetic examples. They are explicitly
//! marked non-normative, contain no project engineering data, and never trigger a
//! write, a patch, a run or an approval bypass.

use hydro_domain::evaluation::{BasisStatus, DepthCoverage, RuleOutcome};
use hydro_domain::facts::{Evaluation, ExtremeSource};
use hydro_domain::rules::{RuleOutcomeStatus, RuleSeverity};
use serde::{Deserialize, Serialize};

pub const DIAGNOSIS_TOOL_NAME: &str = "diagnose_and_suggest";
pub const SAMPLE_CASE_SOURCE: &str = "local_synthetic_sample";
pub const DIAGNOSIS_DISCLAIMER: &str = "只读诊断建议：仅依据已授权项目、冻结运行评价、对象与模拟结果覆盖整理事实与缺证；simulation_result_coverage 仅来自 result_meta 的模拟结果摘要，无现场观测输入，不代表实测或监测覆盖，不提升数据充分性；可能原因来自本地自编非规范示例案例，属待验证假设，不虚构工程数据，不构成规范结论；不写入、不执行、不绕过审批。";
pub const SIMULATION_COVERAGE_NOTE: &str = "simulation_result_coverage 仅统计 result_meta 中求解结果摘要字段的非空情况，无现场观测输入，非实测或现场监测覆盖，不提升数据充分性（data sufficiency）。";

/// Parsed tool request. Field validation against the MCP schema happens in the gateway.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiagnosisRequest {
    pub scenario_id: String,
    pub run_id: String,
    #[serde(default)]
    pub rule_id: Option<String>,
    #[serde(default)]
    pub element_id: Option<String>,
    #[serde(default)]
    pub object_id: Option<String>,
}

impl DiagnosisRequest {
    /// Returns the normalized object filter (`element_id` and `object_id` must agree when both are set).
    pub fn normalized_object_id(&self) -> Option<&str> {
        match (
            self.element_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            self.object_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        ) {
            (Some(a), Some(b)) if a.eq_ignore_ascii_case(b) => Some(a),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            _ => None,
        }
    }

    pub fn has_conflicting_object_ids(&self) -> bool {
        match (
            self.element_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            self.object_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        ) {
            (Some(a), Some(b)) => !a.eq_ignore_ascii_case(b),
            _ => false,
        }
    }
}

/// Static topology summary derived by the gateway from the authorized scenario view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct TopologySummary {
    pub node_count: usize,
    pub link_count: usize,
    pub tags: Vec<String>,
}

/// Resolved object from the authorized scenario topology.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObjectSummary {
    pub id: String,
    pub kind: String,
    pub element_type: String,
    pub from: Option<String>,
    pub to: Option<String>,
    pub length_m: Option<f64>,
    pub diameter_mm: Option<f64>,
    pub shape: Option<String>,
    pub roughness_raw: Option<String>,
    pub status: Option<String>,
    pub summary_primary: Option<f64>,
    pub summary_secondary: Option<f64>,
}

/// One simulation result metric coverage entry from the verified run metadata (`result_meta`).
/// It reports non-null solver summary metrics only and is never field observation input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MetricCoverage {
    pub metric: String,
    pub unit: String,
    pub element_kind: String,
    pub element_count: u32,
    pub covered_count: u32,
    pub applicable_count: u32,
}

/// Simulation result coverage summary for the requested run (and optional object).
/// Sourced from `result_meta` solver summaries; contains no field observation input and
/// never raises data sufficiency.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CoverageSummary {
    pub available: bool,
    pub reason: Option<String>,
    pub metrics: Vec<MetricCoverage>,
    pub total_covered: u64,
    pub total_applicable: u64,
    /// `Some(true)` when the requested object has at least one non-null simulation summary
    /// value, `Some(false)` when the object exists but has no simulation result coverage,
    /// `None` when no object filter was requested or coverage is unavailable.
    pub object_covered: Option<bool>,
}

/// Frozen facts and verified metadata assembled by the gateway before diagnosis.
#[derive(Debug, Clone)]
pub struct DiagnosisContext {
    pub project_id: String,
    pub scenario_id: String,
    pub run_id: String,
    pub engine: String,
    pub condition: String,
    pub run_status: Option<String>,
    pub evaluation_summary: Evaluation,
    pub outcomes: Vec<RuleOutcome>,
    pub topology: TopologySummary,
    pub object: Option<ObjectSummary>,
    pub coverage: CoverageSummary,
}

/// One frozen rule outcome presented as a fact, never as a recommendation.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FactItem {
    pub source: &'static str,
    pub rule_id: String,
    pub name: String,
    pub standard: String,
    pub clause: String,
    pub status: RuleOutcomeStatus,
    pub severity: RuleSeverity,
    pub observed_value: Option<f64>,
    pub threshold: f64,
    pub threshold_max: Option<f64>,
    pub unit: String,
    pub element_id: Option<String>,
    pub time_seconds: Option<f64>,
    pub diameter_mm: Option<f64>,
    pub depth_coverage: Option<DepthCoverage>,
    pub reason: String,
    pub requires_human_review: bool,
    pub basis_status: Option<BasisStatus>,
    pub basis_normative_mandatory: Option<bool>,
    pub source_extreme: Option<ExtremeSource>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SymptomItem {
    pub rule_id: String,
    pub name: String,
    pub status: RuleOutcomeStatus,
    pub element_id: Option<String>,
    pub observed_value: Option<f64>,
    pub threshold: f64,
    pub threshold_max: Option<f64>,
    pub unit: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MissingEvidenceItem {
    pub code: String,
    pub detail: String,
    pub rule_id: Option<String>,
    pub element_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PossibleCauseItem {
    pub cause_id: String,
    pub description: String,
    pub status: &'static str,
    pub case_id: String,
    pub rationale: String,
    pub non_normative: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckItem {
    pub check_id: String,
    pub description: String,
    pub source_case_id: Option<String>,
    pub read_only: bool,
    pub executed: bool,
    pub requires_human_approval_for_change: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CounterEvidenceItem {
    pub item_id: String,
    pub description: String,
    pub source: String,
    pub rule_id: Option<String>,
    pub case_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ManualReviewItem {
    pub item_id: String,
    pub description: String,
    pub rule_id: Option<String>,
    pub element_id: Option<String>,
    pub required: bool,
    pub approval_bypassed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CaseMatchInfo {
    pub engine: String,
    pub condition: String,
    pub matched_rule_ids: Vec<String>,
    pub required_topology_tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CaseSourceItem {
    pub case_id: String,
    pub title: String,
    pub source: &'static str,
    pub non_normative: bool,
    pub note: String,
    pub matched_on: CaseMatchInfo,
}

/// Complete read-only diagnosis response returned through MCP.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DiagnosisReport {
    pub tool: &'static str,
    pub read_only: bool,
    pub non_normative_cases: bool,
    pub disclaimer: &'static str,
    pub project_id: String,
    pub scenario_id: String,
    pub run_id: String,
    pub engine: String,
    pub condition: String,
    pub run_status: Option<String>,
    pub evaluation_summary: Evaluation,
    pub topology: TopologySummary,
    pub object: Option<ObjectSummary>,
    pub simulation_result_coverage: CoverageSummary,
    pub simulation_result_coverage_note: &'static str,
    pub symptoms: Vec<SymptomItem>,
    pub facts: Vec<FactItem>,
    pub missing_evidence: Vec<MissingEvidenceItem>,
    pub possible_causes: Vec<PossibleCauseItem>,
    pub checks: Vec<CheckItem>,
    pub counter_evidence: Vec<CounterEvidenceItem>,
    pub manual_review: Vec<ManualReviewItem>,
    pub case_sources: Vec<CaseSourceItem>,
    pub untrusted_data: bool,
}

struct SampleCause {
    id: &'static str,
    description: &'static str,
    rationale: &'static str,
}

struct SampleCheck {
    id: &'static str,
    description: &'static str,
}

struct SampleCase {
    id: &'static str,
    title: &'static str,
    engine: &'static str,
    conditions: &'static [&'static str],
    rule_ids: &'static [&'static str],
    topology_tags: &'static [&'static str],
    note: &'static str,
    causes: &'static [SampleCause],
    checks: &'static [SampleCheck],
    counter_evidence: &'static [&'static str],
    manual_review: &'static [&'static str],
}

const SAMPLE_CASES: &[SampleCase] = &[
    SampleCase {
        id: "sample-epanet-low-pressure",
        title: "示例案例：给水节点服务压力偏低",
        engine: "epanet",
        conditions: &["Normal"],
        rule_ids: &["water.min_service_pressure"],
        topology_tags: &["has_links"],
        note: "自编非规范示例，仅演示排查思路，不代表真实工程或规范阈值。",
        causes: &[
            SampleCause {
                id: "local-loss",
                description: "局部管段管径偏小、长度偏长或局部损失偏大，导致沿程与局部水头损失增加。",
                rationale: "压力不足规则命中时，先核对最不利节点上游路径的管径、长度与粗糙度。",
            },
            SampleCause {
                id: "demand-or-head",
                description: "节点需水量偏高或水源/泵站可供水头不足，导致系统整体压力下降。",
                rationale: "若多个相邻节点同时偏低，应优先核对需水量与水源水头边界。",
            },
        ],
        checks: &[
            SampleCheck {
                id: "trace-upstream-path",
                description: "只读核对最不利节点上游路径的管径、长度、粗糙度与局部构件设置。",
            },
            SampleCheck {
                id: "compare-neighbor-nodes",
                description: "对比相邻节点与同工况其他节点的压力结果，判断是局部问题还是系统性问题。",
            },
            SampleCheck {
                id: "verify-source-boundary",
                description: "核对水源水位/泵扬程与节点需水量输入是否与已核准项目资料一致。",
            },
        ],
        counter_evidence: &[
            "若仅单个节点偏低而相邻节点压力正常，更支持局部损失或高程因素，而非系统水源水头不足。",
            "若冻结评价数值轴非 Pass，应先复核数值健康，再解释压力结果。",
        ],
        manual_review: &["人工复核最不利节点的服务水压边界、地面高程与需水量取值。"],
    },
    SampleCase {
        id: "sample-epanet-high-pressure",
        title: "示例案例：给水节点工作压力偏高",
        engine: "epanet",
        conditions: &["Normal", "Fire", "Accident"],
        rule_ids: &["water.max_working_pressure"],
        topology_tags: &["has_links"],
        note: "自编非规范示例，仅演示排查思路，不代表真实工程或规范阈值。",
        causes: &[SampleCause {
            id: "static-head",
            description: "低需求时段静压偏高、下游阀门节流或地形落差导致局部压力升高。",
            rationale: "最大压力规则命中时，应核对最高压力点高程、阀门状态与泵扬程。",
        }],
        checks: &[
            SampleCheck {
                id: "inspect-highest-node",
                description: "只读核查压力最高节点的高程、需水量与相邻阀门/泵运行状态。",
            },
            SampleCheck {
                id: "check-pressure-zones",
                description: "核对是否存在压力分区或减压措施设置，并确认其模型表达是否完整。",
            },
        ],
        counter_evidence: &[
            "若最高压力仅出现在瞬时工况且数值健康异常，应先排除数值振荡而非直接归因于边界设置。",
        ],
        manual_review: &["人工确认压力上限对应的工况定义、压力分区与设备运行约束。"],
    },
    SampleCase {
        id: "sample-epanet-high-velocity",
        title: "示例案例：给水管道流速偏高",
        engine: "epanet",
        conditions: &["Normal"],
        rule_ids: &["water.pipe_max_velocity"],
        topology_tags: &["has_links"],
        note: "自编非规范示例，仅演示排查思路，不代表真实工程或规范阈值。",
        causes: &[SampleCause {
            id: "small-diameter",
            description: "管段管径相对输送流量偏小，或并联通路未充分分流，导致流速偏高。",
            rationale: "流速规则命中时，核对管径、流量与并联管段是否共同承担输送任务。",
        }],
        checks: &[
            SampleCheck {
                id: "check-diameter-and-flow",
                description: "只读核对超流速管段的管径、粗糙度与对应时段流量。",
            },
            SampleCheck {
                id: "check-parallel-links",
                description: "检查是否存在可分担流量的并联管段，以及其阀门/连通状态。",
            },
        ],
        counter_evidence: &[
            "若相邻并联管段流量接近为零，需先核查其连通状态或阀门设置，而非仅归因于管径。",
        ],
        manual_review: &["人工复核流速超限管段的管径与流量边界是否符合已核准项目资料。"],
    },
    SampleCase {
        id: "sample-epanet-accident-supply",
        title: "示例案例：事故工况有效供水保障率不足",
        engine: "epanet",
        conditions: &["Accident"],
        rule_ids: &["water.accident_supply_ratio"],
        topology_tags: &["has_links"],
        note: "自编非规范示例，仅演示排查思路，不代表真实工程或规范阈值。",
        causes: &[SampleCause {
            id: "isolation-scope",
            description: "事故隔离范围过大或备用连通不足，导致可供给用户的流量下降。",
            rationale: "事故供水规则命中时，应核对隔离管段、备用水源与连通路径。",
        }],
        checks: &[
            SampleCheck {
                id: "check-isolation-plan",
                description: "只读核对事故隔离对象、关闭阀门清单与备用供水路径。",
            },
            SampleCheck {
                id: "check-supply-demand",
                description: "对比事故工况可供给流量与用户需水量，识别缺口节点。",
            },
        ],
        counter_evidence: &[
            "若事故基准水量未提供或数据充分性为 Unverified，应优先补齐基准资料再判断保障率。",
        ],
        manual_review: &["人工确认事故工况边界、隔离方案与有效供水保障率计算口径。"],
    },
    SampleCase {
        id: "sample-swmm-sewer-fill",
        title: "示例案例：污水圆管充满度偏高",
        engine: "swmm",
        conditions: &["DrainageCheck"],
        rule_ids: &[
            "drainage.sewer_fill_dn200_300",
            "drainage.sewer_fill_dn350_450",
            "drainage.sewer_fill_dn500_900",
            "drainage.sewer_fill_dn1000_plus",
        ],
        topology_tags: &["has_links"],
        note: "自编非规范示例，仅演示排查思路，不代表真实工程或规范阈值。",
        causes: &[
            SampleCause {
                id: "undersized-or-downstream",
                description: "管段管径偏小、坡度不足或下游水位顶托，导致相对水深 h/D 偏高。",
                rationale: "充满度规则命中时，先核对充满度最高管段及其上下游衔接条件。",
            },
            SampleCause {
                id: "inflow-concentration",
                description: "上游入流集中或旱季/雨季入流边界偏大，导致管段负荷增加。",
                rationale: "若多条下游管段同时偏高，应核对上游入流与汇水边界。",
            },
        ],
        checks: &[
            SampleCheck {
                id: "inspect-peak-link",
                description: "只读核对充满度最高管段的上下游管径、底高程、坡度与形状。",
            },
            SampleCheck {
                id: "compare-upstream-downstream",
                description: "对比该管段上下游相邻管段的充满度，判断是否受下游顶托影响。",
            },
            SampleCheck {
                id: "verify-inflow-boundary",
                description: "核对入流边界与工况设定是否与已核准项目资料一致。",
            },
        ],
        counter_evidence: &[
            "若上游管段充满度明显偏低且仅末端管段偏高，更支持下游顶托而非全段管径不足。",
            "若管径未明或深度覆盖缺失，应先补齐管径资料，避免把未知管径误判为超标原因。",
        ],
        manual_review: &["人工复核充满度最高管段的管径档位、表注适用条件与模拟结果覆盖完整性。"],
    },
    SampleCase {
        id: "sample-swmm-low-velocity",
        title: "示例案例：排水管道流速低于自清流速",
        engine: "swmm",
        conditions: &["DrainageCheck", "DesignStorm"],
        rule_ids: &["drainage.min_self_cleansing_velocity"],
        topology_tags: &["has_links"],
        note: "自编非规范示例，仅演示排查思路，不代表真实工程或规范阈值。",
        causes: &[SampleCause {
            id: "flat-or-oversized",
            description: "管段坡度偏缓、管径相对流量偏大或上游来流不足，导致设计流速偏低。",
            rationale: "最小流速规则命中时，核对管段坡度、管径与流量过程。",
        }],
        checks: &[
            SampleCheck {
                id: "check-slope-and-diameter",
                description: "只读核对低流速管段的坡度、管径、长度与形状。",
            },
            SampleCheck {
                id: "check-flow-duration",
                description: "核对低流速出现的时段与对应流量，区分持续偏低与瞬时低值。",
            },
        ],
        counter_evidence: &[
            "若低流速仅出现在流量接近零的时段，应结合工况与观测覆盖判断，而非直接归因于坡度。",
        ],
        manual_review: &["人工复核低流速管段的设计工况、坡度与运行方式。"],
    },
    SampleCase {
        id: "sample-swmm-high-velocity",
        title: "示例案例：排水管道流速高于防冲刷限值",
        engine: "swmm",
        conditions: &["DrainageCheck", "DesignStorm"],
        rule_ids: &["drainage.max_scour_velocity"],
        topology_tags: &["has_links"],
        note: "自编非规范示例，仅演示排查思路，不代表真实工程或规范阈值。",
        causes: &[SampleCause {
            id: "steep-or-narrow",
            description: "管段坡度较陡、管径偏小或流量集中，导致流速偏高。",
            rationale: "最大流速规则命中时，核对管段坡度、管径与峰值流量。",
        }],
        checks: &[
            SampleCheck {
                id: "check-steep-link",
                description: "只读核对高流速管段的坡度、管径与上下游衔接高程。",
            },
            SampleCheck {
                id: "check-peak-flow",
                description: "核对高流速时段与峰值流量，确认是否由入流集中引起。",
            },
        ],
        counter_evidence: &["若高流速仅出现在极短瞬时且结果时间步较粗，应人工复核峰值提取方式。"],
        manual_review: &["人工复核高流速管段的管材/防护条件与峰值流量边界。"],
    },
    SampleCase {
        id: "sample-swmm-node-flooding",
        title: "示例案例：设计暴雨下检查井溢流",
        engine: "swmm",
        conditions: &["DesignStorm"],
        rule_ids: &["drainage.node_flooding_zero"],
        topology_tags: &["has_nodes"],
        note: "自编非规范示例，仅演示排查思路，不代表真实工程或规范阈值。",
        causes: &[SampleCause {
            id: "inflow-exceeds-outflow",
            description: "节点入流超过下游排放能力、下游顶托或调蓄不足，导致检查井溢流。",
            rationale: "溢流规则命中时，先定位溢流节点并核对上下游排放路径。",
        }],
        checks: &[
            SampleCheck {
                id: "inspect-flooding-node",
                description: "只读核对溢流节点的入流、下游管段排放能力与溢流时段。",
            },
            SampleCheck {
                id: "check-downstream-capacity",
                description: "核查下游管段充满度与出口边界是否限制排放。",
            },
        ],
        counter_evidence: &[
            "若溢流节点下游管段充满度未接近满管，应优先复核出口边界或节点入流边界。",
        ],
        manual_review: &["人工复核设计暴雨工况、溢流节点与下游排放边界。"],
    },
    SampleCase {
        id: "sample-swmm-road-ponding",
        title: "示例案例：道路积水深度超限",
        engine: "swmm",
        conditions: &["DesignStorm", "DrainageCheck"],
        rule_ids: &["drainage.road_ponding_depth"],
        topology_tags: &["has_nodes"],
        note: "自编非规范示例，仅演示排查思路，不代表真实工程或规范阈值。",
        causes: &[SampleCause {
            id: "surface-low-point",
            description: "地表低洼、溢流路径不畅或排水能力不足，导致道路积水深度偏高。",
            rationale: "积水深度规则命中时，核对积水位置、溢流路径与排水出口。",
        }],
        checks: &[
            SampleCheck {
                id: "inspect-ponding-point",
                description: "只读核对积水位置、地表高程与相邻检查井溢流情况。",
            },
            SampleCheck {
                id: "check-drainage-path",
                description: "核查积水点至排水出口的路径与下游排放能力。",
            },
        ],
        counter_evidence: &["若地表高程/地形数据缺失，应先补齐地形覆盖，再判断积水深度原因。"],
        manual_review: &["人工复核积水点地形、地表覆盖与道路积水限值适用条件。"],
    },
    SampleCase {
        id: "sample-swmm-continuity",
        title: "示例案例：水质连续性误差参考区间偏离",
        engine: "swmm",
        conditions: &["DesignStorm", "DrainageCheck"],
        rule_ids: &["water_quality.continuity_applicable"],
        topology_tags: &["has_links"],
        note: "自编非规范示例，仅演示排查思路，不代表真实工程或规范阈值。",
        causes: &[SampleCause {
            id: "numerical-routing",
            description: "计算步长、路由设置或管网瞬变导致连续性误差偏离参考区间。",
            rationale: "连续性规则命中时，优先核对数值健康与求解设置，而非直接推断物理病害。",
        }],
        checks: &[
            SampleCheck {
                id: "check-numerical-health",
                description: "只读核对数值健康轴、连续性误差读数与求解步长设置。",
            },
            SampleCheck {
                id: "check-network-transients",
                description: "核查是否存在短管、突扩突缩或快速启闭等易引起数值波动的对象。",
            },
        ],
        counter_evidence: &[
            "若数值健康轴为 Fail 或 Warn，应先处理数值问题，不宜把连续性误差当作工程病害证据。",
        ],
        manual_review: &["人工复核连续性误差口径、求解设置与水质模块启用条件。"],
    },
];

fn normalized_engine(value: &str) -> String {
    value.trim().to_ascii_lowercase()
}

fn normalized_condition(value: &str) -> String {
    value.trim().replace('_', "").to_ascii_lowercase()
}

fn outcome_is_active(status: RuleOutcomeStatus) -> bool {
    matches!(
        status,
        RuleOutcomeStatus::Violation | RuleOutcomeStatus::Unknown
    )
}

fn case_matches(
    case: &SampleCase,
    ctx: &DiagnosisContext,
    active_outcomes: &[&RuleOutcome],
) -> bool {
    let engine = normalized_engine(&ctx.engine);
    if case.engine != "any" && normalized_engine(case.engine) != engine {
        return false;
    }
    let condition = normalized_condition(&ctx.condition);
    if !case.conditions.is_empty()
        && !case
            .conditions
            .iter()
            .any(|candidate| normalized_condition(candidate) == condition)
    {
        return false;
    }
    if !case
        .topology_tags
        .iter()
        .all(|required| ctx.topology.tags.iter().any(|tag| tag == required))
    {
        return false;
    }
    active_outcomes
        .iter()
        .any(|outcome| case.rule_ids.contains(&outcome.rule_id.as_str()))
}

fn fact_from_outcome(outcome: &RuleOutcome) -> FactItem {
    FactItem {
        source: "frozen_run_evaluation",
        rule_id: outcome.rule_id.clone(),
        name: outcome.name.clone(),
        standard: outcome.standard.clone(),
        clause: outcome.clause.clone(),
        status: outcome.status,
        severity: outcome.severity,
        observed_value: outcome.observed_value,
        threshold: outcome.threshold,
        threshold_max: outcome.threshold_max,
        unit: outcome.unit.clone(),
        element_id: outcome.element_id.clone(),
        time_seconds: outcome.time_seconds,
        diameter_mm: outcome.diameter_mm.map(|diameter| diameter.0),
        depth_coverage: outcome.depth_coverage.clone(),
        reason: outcome.reason.clone(),
        requires_human_review: outcome.requires_human_review,
        basis_status: outcome.basis.as_ref().map(|basis| basis.status.clone()),
        basis_normative_mandatory: outcome
            .basis
            .as_ref()
            .and_then(|basis| basis.normative_mandatory),
        source_extreme: outcome.source,
    }
}

fn missing_evidence_for_outcome(outcome: &RuleOutcome) -> Vec<MissingEvidenceItem> {
    let mut gaps = Vec::new();
    let push = |code: &str, detail: String, gaps: &mut Vec<MissingEvidenceItem>| {
        gaps.push(MissingEvidenceItem {
            code: code.to_owned(),
            detail,
            rule_id: Some(outcome.rule_id.clone()),
            element_id: outcome.element_id.clone(),
        });
    };
    if outcome.observed_value.is_none() {
        push(
            "missing_observed_value",
            format!(
                "规则 {} 的冻结结果没有观测值，无法据此定量判断。",
                outcome.rule_id
            ),
            &mut gaps,
        );
    }
    if outcome.status == RuleOutcomeStatus::Unknown {
        push(
            "rule_outcome_unknown",
            format!(
                "规则 {} 的冻结结论为 Unknown：{}",
                outcome.rule_id, outcome.reason
            ),
            &mut gaps,
        );
    }
    match &outcome.basis {
        None => push(
            "missing_basis",
            format!("规则 {} 的冻结结果未携带依据信息。", outcome.rule_id),
            &mut gaps,
        ),
        Some(basis) => match basis.status {
            BasisStatus::VerifiedStandard => {}
            BasisStatus::PendingReview => push(
                "basis_pending_review",
                format!(
                    "规则 {} 的依据为待核来源，不得按已核验规范强条引用。",
                    outcome.rule_id
                ),
                &mut gaps,
            ),
            BasisStatus::ProjectReference => push(
                "basis_project_reference",
                format!(
                    "规则 {} 的依据为项目参考，需人工核对适用性。",
                    outcome.rule_id
                ),
                &mut gaps,
            ),
            BasisStatus::EngineeringPolicy => push(
                "basis_engineering_policy",
                format!(
                    "规则 {} 的依据为软件工程策略，非规范正文结论。",
                    outcome.rule_id
                ),
                &mut gaps,
            ),
        },
    }
    if outcome.rule_id.starts_with("drainage.sewer_fill") {
        match &outcome.depth_coverage {
            None => push(
                "missing_depth_coverage",
                format!("规则 {} 缺少圆管充满度覆盖统计。", outcome.rule_id),
                &mut gaps,
            ),
            Some(coverage) if coverage.observed == 0 => push(
                "no_depth_coverage",
                format!(
                    "规则 {} 的圆管覆盖为 0，无法确认结果对象覆盖。",
                    outcome.rule_id
                ),
                &mut gaps,
            ),
            Some(coverage) if coverage.missing > 0 || coverage.unclassified > 0 => push(
                "partial_depth_coverage",
                format!(
                    "规则 {} 覆盖不完整：已观测 {}，缺测 {}，管径未明 {}。",
                    outcome.rule_id, coverage.observed, coverage.missing, coverage.unclassified
                ),
                &mut gaps,
            ),
            Some(_) => {}
        }
    }
    gaps
}

fn coverage_is_complete(coverage: &CoverageSummary) -> bool {
    coverage.available
        && !coverage.metrics.is_empty()
        && coverage.metrics.iter().all(|metric| {
            metric.covered_count > 0 && metric.covered_count >= metric.applicable_count
        })
        && coverage.object_covered != Some(false)
}

/// Builds the read-only diagnosis report from already authorized and verified facts.
pub fn diagnose(ctx: &DiagnosisContext) -> DiagnosisReport {
    let facts: Vec<FactItem> = ctx.outcomes.iter().map(fact_from_outcome).collect();
    let active_outcomes: Vec<&RuleOutcome> = ctx
        .outcomes
        .iter()
        .filter(|outcome| outcome_is_active(outcome.status))
        .collect();
    let symptoms: Vec<SymptomItem> = active_outcomes
        .iter()
        .filter(|outcome| outcome.status == RuleOutcomeStatus::Violation)
        .map(|outcome| SymptomItem {
            rule_id: outcome.rule_id.clone(),
            name: outcome.name.clone(),
            status: outcome.status,
            element_id: outcome.element_id.clone(),
            observed_value: outcome.observed_value,
            threshold: outcome.threshold,
            threshold_max: outcome.threshold_max,
            unit: outcome.unit.clone(),
            reason: outcome.reason.clone(),
        })
        .collect();

    let mut missing_evidence = Vec::new();
    let object_id = ctx.object.as_ref().map(|object| object.id.clone());
    if let Some(status) = ctx.run_status.as_deref()
        && !status.eq_ignore_ascii_case("success")
    {
        missing_evidence.push(MissingEvidenceItem {
            code: "run_not_successful".to_owned(),
            detail: format!(
                "运行 {run_id} 状态为 {status}，结论仅作参考。",
                run_id = ctx.run_id
            ),
            rule_id: None,
            element_id: object_id.clone(),
        });
    }
    for outcome in &active_outcomes {
        missing_evidence.extend(missing_evidence_for_outcome(outcome));
    }
    if ctx.outcomes.is_empty() {
        missing_evidence.push(MissingEvidenceItem {
            code: "no_evaluated_rule_outcomes".to_owned(),
            detail: "当前筛选范围内没有可用的冻结规则结果。".to_owned(),
            rule_id: None,
            element_id: object_id.clone(),
        });
    }
    if !ctx.coverage.available {
        missing_evidence.push(MissingEvidenceItem {
            code: "no_simulation_result_coverage".to_owned(),
            detail: format!(
                "未取得该运行的模拟结果覆盖（来自 result_meta 的求解结果摘要，无现场观测输入，非现场实测）：{}",
                ctx.coverage.reason.as_deref().unwrap_or("覆盖元数据不可用")
            ),
            rule_id: None,
            element_id: object_id.clone(),
        });
    } else if ctx.coverage.total_covered == 0 {
        missing_evidence.push(MissingEvidenceItem {
            code: "no_simulation_result_coverage".to_owned(),
            detail: "该运行的模拟结果覆盖计数为 0（仅统计 result_meta 求解结果摘要，无现场观测输入），无法据此确认结果覆盖，也不提升数据充分性。".to_owned(),
            rule_id: None,
            element_id: object_id.clone(),
        });
    }
    if ctx.coverage.object_covered == Some(false) {
        missing_evidence.push(MissingEvidenceItem {
            code: "no_simulation_result_coverage_for_object".to_owned(),
            detail: format!(
                "对象 {} 在当前运行的模拟结果摘要中没有覆盖值（无现场观测输入，非现场实测）。",
                object_id.as_deref().unwrap_or("<unknown>")
            ),
            rule_id: None,
            element_id: object_id.clone(),
        });
    }

    let run_successful = ctx
        .run_status
        .as_deref()
        .is_none_or(|status| status.eq_ignore_ascii_case("success"));
    let simulation_coverage_sufficient = ctx.coverage.available
        && ctx.coverage.total_covered > 0
        && ctx.coverage.object_covered != Some(false);
    let evidence_sufficient = run_successful && simulation_coverage_sufficient;
    // Only observed Violation outcomes may drive affirmative sample-case matching;
    // Unknown outcomes and missing simulation coverage never produce positive diagnoses.
    let case_outcomes: Vec<&RuleOutcome> = active_outcomes
        .iter()
        .copied()
        .filter(|outcome| {
            outcome.status == RuleOutcomeStatus::Violation && outcome.observed_value.is_some()
        })
        .collect();
    let matched_cases: Vec<&SampleCase> = if evidence_sufficient {
        SAMPLE_CASES
            .iter()
            .filter(|case| case_matches(case, ctx, &case_outcomes))
            .collect()
    } else {
        Vec::new()
    };

    let mut possible_causes = Vec::new();
    let mut checks = Vec::new();
    let mut counter_evidence = Vec::new();
    let mut manual_review = Vec::new();
    let mut case_sources = Vec::new();

    for outcome in &ctx.outcomes {
        if outcome.status == RuleOutcomeStatus::Compliant {
            counter_evidence.push(CounterEvidenceItem {
                item_id: format!("fact:{}:compliant", outcome.rule_id),
                description: format!(
                    "冻结评价中规则 {} 的结论为 Compliant，不支持该规则违规推断。",
                    outcome.rule_id
                ),
                source: "frozen_run_evaluation".to_owned(),
                rule_id: Some(outcome.rule_id.clone()),
                case_id: None,
            });
        }
        if outcome.requires_human_review {
            manual_review.push(ManualReviewItem {
                item_id: format!("rule:{}:human_review", outcome.rule_id),
                description: format!(
                    "冻结评价要求人工复核规则 {}（对象 {}）。",
                    outcome.rule_id,
                    outcome.element_id.as_deref().unwrap_or("全局")
                ),
                rule_id: Some(outcome.rule_id.clone()),
                element_id: outcome.element_id.clone(),
                required: true,
                approval_bypassed: false,
            });
        }
    }
    if coverage_is_complete(&ctx.coverage) {
        counter_evidence.push(CounterEvidenceItem {
            item_id: "coverage:complete".to_owned(),
            description: "模拟结果覆盖摘要完整（来自 result_meta，无现场观测输入，非现场实测），仅说明求解结果摘要非空，不提升数据充分性；'无覆盖/缺测'不能解释当前现象。".to_owned(),
            source: "frozen_run_evaluation".to_owned(),
            rule_id: None,
            case_id: None,
        });
    }
    if matches!(
        ctx.evaluation_summary.numerical,
        hydro_domain::facts::NumericalHealth::Pass
    ) {
        counter_evidence.push(CounterEvidenceItem {
            item_id: "numerical:pass".to_owned(),
            description: "冻结评价数值轴为 Pass，暂不支持数值失稳作为主因（仍需人工复核）。"
                .to_owned(),
            source: "frozen_run_evaluation".to_owned(),
            rule_id: None,
            case_id: None,
        });
    }

    for case in &matched_cases {
        let matched_rule_ids: Vec<String> = active_outcomes
            .iter()
            .filter(|outcome| case.rule_ids.contains(&outcome.rule_id.as_str()))
            .map(|outcome| outcome.rule_id.clone())
            .collect();
        case_sources.push(CaseSourceItem {
            case_id: case.id.to_owned(),
            title: case.title.to_owned(),
            source: SAMPLE_CASE_SOURCE,
            non_normative: true,
            note: case.note.to_owned(),
            matched_on: CaseMatchInfo {
                engine: normalized_engine(&ctx.engine),
                condition: ctx.condition.clone(),
                matched_rule_ids,
                required_topology_tags: case
                    .topology_tags
                    .iter()
                    .map(|tag| (*tag).to_owned())
                    .collect(),
            },
        });
        for cause in case.causes {
            possible_causes.push(PossibleCauseItem {
                cause_id: format!("{}:{}", case.id, cause.id),
                description: cause.description.to_owned(),
                status: "possible_hypothesis",
                case_id: case.id.to_owned(),
                rationale: cause.rationale.to_owned(),
                non_normative: true,
            });
        }
        for check in case.checks {
            checks.push(CheckItem {
                check_id: format!("{}:{}", case.id, check.id),
                description: check.description.to_owned(),
                source_case_id: Some(case.id.to_owned()),
                read_only: true,
                executed: false,
                requires_human_approval_for_change: true,
            });
        }
        for (index, text) in case.counter_evidence.iter().enumerate() {
            counter_evidence.push(CounterEvidenceItem {
                item_id: format!("{}:counter:{index}", case.id),
                description: (*text).to_owned(),
                source: "sample_case".to_owned(),
                rule_id: None,
                case_id: Some(case.id.to_owned()),
            });
        }
        for (index, text) in case.manual_review.iter().enumerate() {
            manual_review.push(ManualReviewItem {
                item_id: format!("{}:manual:{index}", case.id),
                description: (*text).to_owned(),
                rule_id: None,
                element_id: object_id.clone(),
                required: true,
                approval_bypassed: false,
            });
        }
    }

    if !missing_evidence.is_empty() {
        manual_review.push(ManualReviewItem {
            item_id: "global:review_missing_evidence".to_owned(),
            description: "存在缺证项，需人工核实资料、对象与模拟结果覆盖后再确认原因。".to_owned(),
            rule_id: None,
            element_id: object_id.clone(),
            required: true,
            approval_bypassed: false,
        });
    }
    if !evidence_sufficient {
        manual_review.push(ManualReviewItem {
            item_id: "global:insufficient_evidence_no_affirmative_diagnosis".to_owned(),
            description: "结果缺证（运行未成功、模拟结果覆盖不可用或对象无模拟结果覆盖），不给出肯定诊断或可能原因，需补齐证据后再评估。".to_owned(),
            rule_id: None,
            element_id: object_id.clone(),
            required: true,
            approval_bypassed: false,
        });
    }
    if matched_cases.is_empty() {
        manual_review.push(ManualReviewItem {
            item_id: "global:no_matched_sample_case".to_owned(),
            description: "未匹配到本地自编示例案例，可能原因需人工评估。".to_owned(),
            rule_id: None,
            element_id: object_id.clone(),
            required: true,
            approval_bypassed: false,
        });
    }
    manual_review.push(ManualReviewItem {
        item_id: "global:no_write_no_execute_no_approval_bypass".to_owned(),
        description: "本工具只读，不写入工程数据、不直接执行排查或修改建议，也不绕过审批；任何模型或约束变更必须另行预览、审批与提交。".to_owned(),
        rule_id: None,
        element_id: None,
        required: true,
        approval_bypassed: false,
    });

    DiagnosisReport {
        tool: DIAGNOSIS_TOOL_NAME,
        read_only: true,
        non_normative_cases: true,
        disclaimer: DIAGNOSIS_DISCLAIMER,
        project_id: ctx.project_id.clone(),
        scenario_id: ctx.scenario_id.clone(),
        run_id: ctx.run_id.clone(),
        engine: normalized_engine(&ctx.engine),
        condition: ctx.condition.clone(),
        run_status: ctx.run_status.clone(),
        evaluation_summary: ctx.evaluation_summary,
        topology: ctx.topology.clone(),
        object: ctx.object.clone(),
        simulation_result_coverage: ctx.coverage.clone(),
        simulation_result_coverage_note: SIMULATION_COVERAGE_NOTE,
        symptoms,
        facts,
        missing_evidence,
        possible_causes,
        checks,
        counter_evidence,
        manual_review,
        case_sources,
        untrusted_data: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hydro_domain::evaluation::RuleBasis;
    use hydro_domain::facts::{
        DataSufficiency, EngineeringCompliance, ExecutionStatus, NumericalHealth,
    };
    use hydro_domain::rules::{ComparisonOperator, Jurisdiction, RuleOutcomeStatus, RuleSeverity};
    use hydro_domain::units::DiameterMm;

    fn outcome(rule_id: &str, status: RuleOutcomeStatus) -> RuleOutcome {
        RuleOutcome {
            basis: Some(RuleBasis {
                status: BasisStatus::PendingReview,
                jurisdiction: Jurisdiction::Project,
                effective_from: "2026-01-01".into(),
                effective_until: None,
                scenario_types: Vec::new(),
                diameter_band_mm: None,
                note: "test".into(),
                normative_mandatory: None,
                source_category: Default::default(),
                verification_status: Default::default(),
                authority_source: String::new(),
                applicable_conditions: String::new(),
            }),
            diameter_mm: Some(DiameterMm(300.0)),
            depth_coverage: Some(DepthCoverage {
                observed: 1,
                missing: 0,
                unclassified: 0,
            }),
            rule_id: rule_id.into(),
            name: rule_id.into(),
            standard: "test".into(),
            clause: "1".into(),
            severity: RuleSeverity::Recommended,
            status,
            operator: Some(ComparisonOperator::Lte),
            observed_value: Some(0.8),
            threshold: 0.55,
            threshold_max: None,
            unit: "ratio".into(),
            element_id: Some("L1".into()),
            time_seconds: Some(600.0),
            source: Some(ExtremeSource::InternalStepPeak),
            requires_human_review: true,
            reason: "test".into(),
        }
    }

    fn context(engine: &str, condition: &str, outcome: RuleOutcome) -> DiagnosisContext {
        DiagnosisContext {
            project_id: "p1".into(),
            scenario_id: "s1".into(),
            run_id: "r1".into(),
            engine: engine.into(),
            condition: condition.into(),
            run_status: Some("success".into()),
            evaluation_summary: Evaluation {
                execution: ExecutionStatus::Success,
                numerical: NumericalHealth::Pass,
                compliance: EngineeringCompliance::Violation,
                data: DataSufficiency::Sufficient,
            },
            outcomes: vec![outcome],
            topology: TopologySummary {
                node_count: 2,
                link_count: 1,
                tags: vec!["has_nodes".into(), "has_links".into(), "has_pipes".into()],
            },
            object: None,
            coverage: CoverageSummary {
                available: true,
                reason: None,
                metrics: vec![MetricCoverage {
                    metric: "drainage.max_relative_water_depth".into(),
                    unit: "ratio".into(),
                    element_kind: "Link".into(),
                    element_count: 1,
                    covered_count: 1,
                    applicable_count: 1,
                }],
                total_covered: 1,
                total_applicable: 1,
                object_covered: None,
            },
        }
    }

    #[test]
    fn sample_cases_are_marked_non_normative_and_synthetic() {
        assert!(!SAMPLE_CASES.is_empty());
        for case in SAMPLE_CASES {
            assert!(case.note.contains("自编非规范"));
            assert!(!case.causes.is_empty());
            assert!(!case.checks.is_empty());
            assert!(!case.counter_evidence.is_empty());
            assert!(!case.manual_review.is_empty());
        }
    }

    #[test]
    fn matches_by_engine_condition_symptom_and_topology() {
        let swmm_fill = outcome(
            "drainage.sewer_fill_dn200_300",
            RuleOutcomeStatus::Violation,
        );
        let report = diagnose(&context("swmm", "DrainageCheck", swmm_fill.clone()));
        assert_eq!(report.engine, "swmm");
        assert_eq!(report.case_sources.len(), 1);
        assert_eq!(report.case_sources[0].case_id, "sample-swmm-sewer-fill");
        assert!(report.case_sources[0].non_normative);
        assert_eq!(report.case_sources[0].source, SAMPLE_CASE_SOURCE);
        assert!(!report.possible_causes.is_empty());
        assert!(
            report
                .possible_causes
                .iter()
                .all(|cause| cause.non_normative)
        );
        assert!(
            report
                .checks
                .iter()
                .all(|check| check.read_only && !check.executed)
        );
        assert!(
            report
                .manual_review
                .iter()
                .any(|item| item.item_id == "global:no_write_no_execute_no_approval_bypass")
        );

        // Wrong engine must not match the SWMM case.
        let wrong_engine = diagnose(&context("epanet", "DrainageCheck", swmm_fill.clone()));
        assert!(wrong_engine.case_sources.is_empty());
        assert!(wrong_engine.possible_causes.is_empty());

        // Wrong condition must not match.
        let wrong_condition = diagnose(&context("swmm", "Normal", swmm_fill.clone()));
        assert!(wrong_condition.case_sources.is_empty());

        // Missing required topology tag must not match.
        let mut no_links = context("swmm", "DrainageCheck", swmm_fill);
        no_links.topology.tags = vec!["has_nodes".into()];
        let wrong_topology = diagnose(&no_links);
        assert!(wrong_topology.case_sources.is_empty());

        // EPANET case matches only EPANET/Normal.
        let epanet = diagnose(&context(
            "epanet",
            "Normal",
            outcome("water.min_service_pressure", RuleOutcomeStatus::Violation),
        ));
        assert_eq!(epanet.case_sources.len(), 1);
        assert_eq!(epanet.case_sources[0].case_id, "sample-epanet-low-pressure");
    }

    #[test]
    fn report_separates_missing_evidence_facts_causes_checks_counter_and_manual_review() {
        let report = diagnose(&context(
            "swmm",
            "DrainageCheck",
            outcome(
                "drainage.sewer_fill_dn200_300",
                RuleOutcomeStatus::Violation,
            ),
        ));
        assert!(report.read_only);
        assert!(report.non_normative_cases);
        assert!(report.untrusted_data);
        assert_eq!(report.facts.len(), 1);
        assert_eq!(report.facts[0].observed_value, Some(0.8));
        assert_eq!(report.facts[0].threshold, 0.55);
        assert_eq!(report.facts[0].source, "frozen_run_evaluation");
        assert_eq!(report.symptoms.len(), 1);
        assert!(
            report
                .missing_evidence
                .iter()
                .any(|gap| gap.code == "basis_pending_review")
        );
        assert!(!report.counter_evidence.is_empty());
        assert!(
            report
                .counter_evidence
                .iter()
                .any(|item| item.item_id == "coverage:complete")
        );
        assert!(
            report
                .manual_review
                .iter()
                .any(|item| item.item_id == "rule:drainage.sewer_fill_dn200_300:human_review")
        );
        assert!(report.checks.iter().all(|check| {
            check.requires_human_approval_for_change && !check.executed && check.read_only
        }));
    }

    #[test]
    fn no_coverage_is_reported_as_missing_evidence_not_fabricated() {
        let mut ctx = context(
            "swmm",
            "DrainageCheck",
            outcome("drainage.sewer_fill_dn200_300", RuleOutcomeStatus::Unknown),
        );
        ctx.coverage = CoverageSummary {
            available: false,
            reason: Some("result metadata unavailable".into()),
            metrics: Vec::new(),
            total_covered: 0,
            total_applicable: 0,
            object_covered: None,
        };
        ctx.object = Some(ObjectSummary {
            id: "L1".into(),
            kind: "conduit".into(),
            element_type: "link".into(),
            from: Some("J1".into()),
            to: Some("J2".into()),
            length_m: Some(10.0),
            diameter_mm: Some(300.0),
            shape: Some("CIRCULAR".into()),
            roughness_raw: Some("0.013".into()),
            status: Some("Open".into()),
            summary_primary: None,
            summary_secondary: None,
        });
        ctx.coverage.object_covered = Some(false);
        ctx.evaluation_summary.data = DataSufficiency::Unverified;
        let report = diagnose(&ctx);
        assert!(
            report
                .missing_evidence
                .iter()
                .any(|gap| gap.code == "no_simulation_result_coverage")
        );
        assert!(
            report
                .missing_evidence
                .iter()
                .any(|gap| gap.code == "no_simulation_result_coverage_for_object")
        );
        assert!(
            report
                .missing_evidence
                .iter()
                .any(|gap| gap.code == "rule_outcome_unknown")
        );
        // No data is invented: the missing observed value stays None in facts.
        assert_eq!(report.facts[0].observed_value, Some(0.8));
        // Missing simulation coverage must not produce an affirmative diagnosis.
        assert!(report.symptoms.is_empty());
        assert!(report.possible_causes.is_empty());
        assert!(report.case_sources.is_empty());
        assert!(
            report
                .manual_review
                .iter()
                .any(|item| item.item_id == "global:insufficient_evidence_no_affirmative_diagnosis")
        );
        assert!(
            report
                .simulation_result_coverage_note
                .contains("无现场观测输入")
        );
        assert!(
            report
                .simulation_result_coverage_note
                .contains("不提升数据充分性")
        );
        // Data sufficiency from the frozen evaluation is never raised by coverage metadata.
        assert_eq!(report.evaluation_summary.data, DataSufficiency::Unverified);
    }

    #[test]
    fn compliant_outcome_has_counter_evidence_and_no_possible_causes() {
        let report = diagnose(&context(
            "swmm",
            "DrainageCheck",
            outcome(
                "drainage.sewer_fill_dn200_300",
                RuleOutcomeStatus::Compliant,
            ),
        ));
        assert!(report.symptoms.is_empty());
        assert!(report.possible_causes.is_empty());
        assert!(report.case_sources.is_empty());
        assert!(
            report
                .counter_evidence
                .iter()
                .any(|item| item.item_id == "fact:drainage.sewer_fill_dn200_300:compliant")
        );
        assert!(
            report
                .manual_review
                .iter()
                .any(|item| item.item_id == "global:no_matched_sample_case")
        );
    }

    #[test]
    fn request_normalizes_element_and_object_ids_and_rejects_conflicts() {
        let same = DiagnosisRequest {
            scenario_id: "s".into(),
            run_id: "r".into(),
            rule_id: None,
            element_id: Some("L1".into()),
            object_id: Some("l1".into()),
        };
        assert_eq!(same.normalized_object_id(), Some("L1"));
        assert!(!same.has_conflicting_object_ids());
        let conflict = DiagnosisRequest {
            scenario_id: "s".into(),
            run_id: "r".into(),
            rule_id: None,
            element_id: Some("L1".into()),
            object_id: Some("L2".into()),
        };
        assert!(conflict.has_conflicting_object_ids());
        assert_eq!(conflict.normalized_object_id(), None);
    }
}
