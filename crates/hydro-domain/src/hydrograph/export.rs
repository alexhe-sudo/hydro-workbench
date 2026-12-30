//! Layer 4 of HydroGraph IR: Deterministic EPANET / SWMM export & full readback verification.
//!
//! Enforces:
//! - Red/blocking issues (`0D2-P0-17`) and unresolved hard-constraint dependency impacts
//!   (`0D2-P0-13`) strictly block formal export.
//! - Deterministic `.inp` generation -> `InpDocument::parse` -> `HydroModel::from_document` ->
//!   `validation::validate` -> reject `HardBlock` -> node/link/parameter round-trip parity check
//!   (`0D2-P0-20`).
//! - Strictly separates cleaning status, model parseability, pre-solve validity, solve execution,
//!   and engineering compliance (`0D2-P0-28`).

use crate::hydrograph::epanet_export::{render_epanet_inp, verify_epanet_roundtrip};
use crate::hydrograph::identity::{EngineElementId, IssueId, ObjectUid, canonical_json_hash};
use crate::hydrograph::lineage::DependencyImpact;
use crate::hydrograph::source::SourceRef;
use crate::hydrograph::swmm_export::{render_swmm_inp, verify_swmm_roundtrip};
use crate::hydrograph::topology::{GraphLink, GraphNode, TopologyGraph};
use crate::inp::InpDocument;
use crate::model::{HydroModel, ModelKind};
use crate::units::LinkOffsets;
use crate::validation::{ValidationIssue, ValidationSeverity, validate};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct UnitPolicy {
    pub epanet_flow_unit: String,
    pub swmm_flow_unit: String,
    pub swmm_link_offsets: LinkOffsets,
    pub default_hw_c: f64,
    pub default_swmm_n: f64,
    pub default_junction_max_depth_m: f64,
}

impl Default for UnitPolicy {
    fn default() -> Self {
        Self {
            epanet_flow_unit: "LPS".into(),
            swmm_flow_unit: "CMS".into(),
            swmm_link_offsets: LinkOffsets::Depth,
            default_hw_c: 120.0,
            default_swmm_n: 0.013,
            default_junction_max_depth_m: 3.0,
        }
    }
}

/// Maps one exported engine element back to its persistent `ObjectUid` and source provenance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ExportBinding {
    pub object_uid: ObjectUid,
    pub engine_id: EngineElementId,
    pub object_kind: String, // "node" or "link"
    pub semantic_kind: String,
    pub sources: Vec<SourceRef>,
    pub adopted_length_m: Option<f64>,
    pub adopted_diameter_mm: Option<f64>,
}

/// Explicitly recorded fallback default applied during export (never silent).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExportDefaultEntry {
    pub object_uid: ObjectUid,
    pub engine_id: EngineElementId,
    pub field: String,
    pub adopted_value: String,
    pub reason: String,
}

/// Strictly separated four-state readiness report (`0D2-P0-28`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReadinessStates {
    pub cleaning_rules_clear: bool,
    pub model_parseable: bool,
    pub pre_solve_valid: bool,
    pub solve_status: String,      // "not_run" until worker executes
    pub compliance_status: String, // "not_evaluated" until formal evaluation runs
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RoundTripParity {
    pub parsed_ok: bool,
    pub hard_block_count: usize,
    pub warning_count: usize,
    pub expected_node_count: usize,
    pub readback_node_count: usize,
    pub expected_link_count: usize,
    pub readback_link_count: usize,
    pub mismatches: Vec<String>,
    pub validation_issues: Vec<ValidationIssue>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ExportPlan {
    pub engine: ModelKind,
    pub graph_hash: String,
    pub unit_policy: UnitPolicy,
    pub object_bindings: Vec<ExportBinding>,
    pub explicit_defaults: Vec<ExportDefaultEntry>,
    pub unresolved_blockers: Vec<IssueId>,
    pub unresolved_dependency_impacts: Vec<String>,
    pub inp_hash: String,
    pub source_coverage_ratio: f64,
    pub total_length_m: f64,
    pub readiness: ReadinessStates,
    pub roundtrip: RoundTripParity,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ExportOutput {
    pub plan: ExportPlan,
    pub inp_text: String,
}

/// Validates blockers, renders deterministic INP, runs full readback + `validation::validate`,
/// and enforces zero `HardBlock` and zero parity mismatches.
pub fn export_topology_to_inp(
    graph: &TopologyGraph,
    engine: ModelKind,
    title: &str,
    unit_policy: &UnitPolicy,
    dependency_impacts: &[DependencyImpact],
) -> crate::Result<ExportOutput> {
    let graph_hash = canonical_json_hash(graph)?;
    let unresolved_blockers: Vec<IssueId> = graph
        .issues
        .iter()
        .filter(|i| i.blocking)
        .map(|i| i.issue_id.clone())
        .collect();
    let unresolved_dependency_impacts: Vec<String> = dependency_impacts
        .iter()
        .filter(|imp| imp.blocking_commit && imp.reviewer_decision.is_none())
        .map(|imp| imp.impact_id.clone())
        .collect();

    if !unresolved_blockers.is_empty() {
        return Err(format!(
            "存在 {} 项未解决红色阻断问题，禁止正式导出: {:?}",
            unresolved_blockers.len(),
            unresolved_blockers
        ));
    }
    if !unresolved_dependency_impacts.is_empty() {
        return Err(format!(
            "存在 {} 项未确认硬约束/规范引用依赖影响，禁止正式导出: {:?}",
            unresolved_dependency_impacts.len(),
            unresolved_dependency_impacts
        ));
    }

    let (inp_text, object_bindings, explicit_defaults, total_length_m) = match engine {
        ModelKind::Epanet => render_epanet_inp(graph, title, unit_policy)?,
        ModelKind::Swmm => render_swmm_inp(graph, title, unit_policy)?,
    };

    let inp_hash = format!("blake3:{}", blake3::hash(inp_text.as_bytes()).to_hex());

    // Readback round-trip: parse -> HydroModel -> validation::validate -> parity check
    let doc = InpDocument::parse(&inp_text)
        .map_err(|e| format!("导出 INP 回读解析失败 (0D2-P0-20): {e}"))?;
    let model = HydroModel::from_document(&doc)
        .map_err(|e| format!("导出 INP 模型构建失败 (0D2-P0-20): {e}"))?;
    let validation_issues = validate(&model);
    let hard_block_count = validation_issues
        .iter()
        .filter(|i| i.severity == ValidationSeverity::HardBlock)
        .count();
    let warning_count = validation_issues
        .iter()
        .filter(|i| i.severity == ValidationSeverity::EngineeringWarning)
        .count();

    let (
        expected_node_count,
        readback_node_count,
        expected_link_count,
        readback_link_count,
        mismatches,
    ) = match (&engine, &model) {
        (ModelKind::Epanet, HydroModel::Epanet(ep)) => {
            verify_epanet_roundtrip(graph, ep, &object_bindings)
        }
        (ModelKind::Swmm, HydroModel::Swmm(sw)) => {
            verify_swmm_roundtrip(graph, sw, &object_bindings)
        }
        _ => {
            return Err("导出引擎与回读识别的 ModelKind 不一致".into());
        }
    };

    let roundtrip = RoundTripParity {
        parsed_ok: true,
        hard_block_count,
        warning_count,
        expected_node_count,
        readback_node_count,
        expected_link_count,
        readback_link_count,
        mismatches: mismatches.clone(),
        validation_issues,
    };

    if hard_block_count > 0 {
        return Err(format!(
            "导出 INP 算前校验存在 {hard_block_count} 项 HardBlock，已阻断提交: {:?}",
            roundtrip
                .validation_issues
                .iter()
                .filter(|i| i.severity == ValidationSeverity::HardBlock)
                .map(|i| format!("{}:{}", i.code, i.message))
                .collect::<Vec<_>>()
        ));
    }
    if !mismatches.is_empty() {
        return Err(format!(
            "导出 INP 回读核对存在 {} 项拓扑/参数不一致 (0D2-P0-20): {:?}",
            mismatches.len(),
            mismatches
        ));
    }

    let sourced_objects = object_bindings
        .iter()
        .filter(|b| !b.sources.is_empty())
        .count();
    let source_coverage_ratio = if object_bindings.is_empty() {
        0.0
    } else {
        sourced_objects as f64 / object_bindings.len() as f64
    };

    let plan = ExportPlan {
        engine,
        graph_hash,
        unit_policy: unit_policy.clone(),
        object_bindings,
        explicit_defaults,
        unresolved_blockers,
        unresolved_dependency_impacts,
        inp_hash,
        source_coverage_ratio,
        total_length_m,
        readiness: ReadinessStates {
            cleaning_rules_clear: true,
            model_parseable: true,
            pre_solve_valid: true,
            solve_status: "not_run".into(),
            compliance_status: "not_evaluated".into(),
        },
        roundtrip,
    };

    Ok(ExportOutput { plan, inp_text })
}

/// Resolves the adopted hydraulic inner diameter (mm) for a link during export.
pub(crate) fn resolve_export_diameter_mm(link: &GraphLink) -> crate::Result<f64> {
    let parsed = match &link.diameter.value {
        crate::hydrograph::semantic::FieldValue::Known { value } => value,
        crate::hydrograph::semantic::FieldValue::Missing => {
            return Err(format!("管段 {} 缺少已确认管径", link.engine_id));
        }
        crate::hydrograph::semantic::FieldValue::Invalid { raw, reason } => {
            return Err(format!(
                "管段 {} 管径无效（{raw}：{reason}），禁止导出",
                link.engine_id
            ));
        }
        crate::hydrograph::semantic::FieldValue::Conflict { candidates } => {
            return Err(format!(
                "管段 {} 存在 {} 处多来源管径冲突，禁止导出",
                link.engine_id,
                candidates.len()
            ));
        }
    };
    if let Some(id_mm) = parsed.inner_diameter_mm
        && id_mm.is_finite()
        && id_mm > 0.0
    {
        return Ok(id_mm);
    }
    if !parsed.requires_confirmation
        && let Some(dn) = parsed.nominal_dn_mm
        && dn > 0
    {
        return Ok(f64::from(dn));
    }
    Err(format!(
        "管段 {} 管径 '{}' 尚未确认水力内径",
        link.engine_id, parsed.raw_text
    ))
}

/// Deterministically sorts active nodes by engine_id then uid.
pub(crate) fn sorted_active_nodes(graph: &TopologyGraph) -> Vec<&GraphNode> {
    let mut nodes: Vec<&GraphNode> = graph.nodes.iter().filter(|n| !n.excluded).collect();
    nodes.sort_by(|a, b| a.engine_id.cmp(&b.engine_id).then(a.uid.cmp(&b.uid)));
    nodes
}

/// Deterministically sorts active links by engine_id then uid.
pub(crate) fn sorted_active_links(graph: &TopologyGraph) -> Vec<&GraphLink> {
    let mut links: Vec<&GraphLink> = graph.links.iter().filter(|l| !l.excluded).collect();
    links.sort_by(|a, b| a.engine_id.cmp(&b.engine_id).then(a.uid.cmp(&b.uid)));
    links
}

/// Formats floating point numbers deterministically without `-0.0000`.
pub(crate) fn fmt_f64(v: f64, decimals: usize) -> String {
    let clean = if v.abs() < 1e-12 { 0.0 } else { v };
    format!("{clean:.decimals$}")
}
