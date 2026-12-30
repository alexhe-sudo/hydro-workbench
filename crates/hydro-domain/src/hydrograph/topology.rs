//! Layer 3 of HydroGraph IR: Topology Graph & 18-rule engineering cleaning diagnostics engine.
//!
//! Enforces all mandatory 0D2 rules (`MAP-01`..`REF-01`), including:
//! - Non-blind spatial snapping (checks system compatibility + unique candidate + tolerance)
//! - Planar crossings with different or unknown elevations NEVER auto-connected (`TOP-03`)
//! - Strict DN / De / Φ / inner-bore separation (`DIA-02`)
//! - SWMM `LINK_OFFSETS` (`DEPTH` vs `ELEVATION`) slope checking without flipping pressure mains (`SLP-01`)

use crate::hydrograph::crs::{CrsDefinition, HorizontalCrs, validate_and_resolve_crs};
use crate::hydrograph::diagnostics::{DiagnosticsCounts, GraphIssue, IssueSeverity};
use crate::hydrograph::identity::{EngineElementId, IssueId, ObjectUid, SourceEntityId};
use crate::hydrograph::raw::Point2D;
use crate::hydrograph::repair::RepairAction;
use crate::hydrograph::semantic::{
    CrossSectionSpec, DiameterConvention, FieldValue, ImportMappingConfig, ParsedDiameter,
    SemanticLayer, SemanticLinkKind, SemanticNodeKind, SourcedField, ValueOrigin,
};
use crate::hydrograph::source::SourceRef;
use crate::hydrograph::spatial::{
    Aabb2D, DEFAULT_MAX_PAIR_CHECKS, DisjointSet, UniformSpatialGrid, point_to_polyline_distance,
    polyline_length_m, proper_segment_intersection,
};
use crate::model::{ModelKind, Shape};
use crate::units::LinkOffsets;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum FlowDirectionBasis {
    DeclaredFromTo,
    GeometryDigitized,
    InvertSlopeVerified,
    EngineerReversed,
    PressureBidirectional,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AdoptedLengthSource {
    DeclaredTable,
    GeometryComputed,
    EngineerConfirmed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GraphNode {
    pub uid: ObjectUid,
    pub engine_id: EngineElementId,
    pub kind: SemanticNodeKind,
    pub system_tag: Option<String>,
    pub engineering_xy: Option<Point2D>,
    pub source_xy: Option<Point2D>,
    pub invert_or_elevation_m: SourcedField<f64>,
    pub ground_elevation_m: SourcedField<f64>,
    pub max_depth_m: SourcedField<f64>,
    pub base_demand_lps: SourcedField<f64>,
    pub total_head_m: SourcedField<f64>,
    pub inflow_cms: SourcedField<f64>,
    pub source_entities: Vec<SourceEntityId>,
    pub sources: Vec<SourceRef>,
    pub revision: u64,
    pub confirmed: bool,
    pub excluded: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct GraphLink {
    pub uid: ObjectUid,
    pub engine_id: EngineElementId,
    pub kind: SemanticLinkKind,
    pub system_tag: Option<String>,
    pub is_pressure_main: bool,
    pub from_node_uid: Option<ObjectUid>,
    pub to_node_uid: Option<ObjectUid>,
    pub vertices_m: Vec<Point2D>,
    pub raw_z_start_m: Option<f64>,
    pub raw_z_end_m: Option<f64>,
    pub declared_length_m: SourcedField<f64>,
    pub geometric_length_m: Option<f64>,
    pub adopted_length_m: Option<f64>,
    pub adopted_length_source: Option<AdoptedLengthSource>,
    pub direction_basis: FlowDirectionBasis,
    pub diameter: SourcedField<ParsedDiameter>,
    pub shape: SourcedField<Shape>,
    #[serde(default)]
    pub section_spec: SourcedField<CrossSectionSpec>,
    pub roughness: SourcedField<f64>,
    pub in_offset: SourcedField<f64>,
    pub out_offset: SourcedField<f64>,
    pub source_entities: Vec<SourceEntityId>,
    pub sources: Vec<SourceRef>,
    pub revision: u64,
    pub confirmed: bool,
    pub excluded: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TopologyGraph {
    pub target_engine: Option<ModelKind>,
    pub link_offsets_mode: Option<LinkOffsets>,
    pub nodes: Vec<GraphNode>,
    pub links: Vec<GraphLink>,
    pub adjacency: Vec<Vec<usize>>,
    pub components: Vec<u32>,
    pub issues: Vec<GraphIssue>,
    pub counts: DiagnosticsCounts,
}

impl TopologyGraph {
    /// Recomputes deterministic adjacency lists and connected components over active (non-excluded)
    /// nodes and links.
    pub fn rebuild_connectivity(&mut self) {
        let mut node_idx_by_uid: BTreeMap<&str, usize> = BTreeMap::new();
        for (idx, n) in self.nodes.iter().enumerate() {
            node_idx_by_uid.insert(n.uid.as_str(), idx);
        }
        let mut adj = vec![Vec::new(); self.nodes.len()];
        let mut dsu = DisjointSet::new(self.nodes.len());
        for (l_idx, link) in self.links.iter().enumerate() {
            if link.excluded {
                continue;
            }
            let u = link
                .from_node_uid
                .as_ref()
                .and_then(|id| node_idx_by_uid.get(id.as_str()).copied());
            let v = link
                .to_node_uid
                .as_ref()
                .and_then(|id| node_idx_by_uid.get(id.as_str()).copied());
            if let Some(ui) = u {
                adj[ui].push(l_idx);
            }
            if let Some(vi) = v {
                adj[vi].push(l_idx);
            }
            if let (Some(ui), Some(vi)) = (u, v) {
                dsu.union(ui, vi);
            }
        }
        let mut root_to_comp: BTreeMap<usize, u32> = BTreeMap::new();
        let mut next_comp = 1u32;
        let mut components = vec![0u32; self.nodes.len()];
        for i in 0..self.nodes.len() {
            if self.nodes[i].excluded {
                continue;
            }
            let r = dsu.find(i);
            let comp = *root_to_comp.entry(r).or_insert_with(|| {
                let c = next_comp;
                next_comp += 1;
                c
            });
            components[i] = comp;
        }
        self.adjacency = adj;
        self.components = components;
    }

    #[must_use]
    pub fn blocking_issues(&self) -> Vec<&GraphIssue> {
        self.issues.iter().filter(|i| i.blocking).collect()
    }
}

/// Builds Layer 3 [`TopologyGraph`] from Layer 2 [`SemanticLayer`] and runs all 18 cleaning rules.
pub fn build_and_analyze_topology(
    semantic: &SemanticLayer,
    mapping: &ImportMappingConfig,
    crs: &CrsDefinition,
) -> TopologyGraph {
    let mut graph = TopologyGraph {
        target_engine: Some(mapping.target_engine),
        link_offsets_mode: mapping.link_offsets_mode.or(Some(LinkOffsets::Depth)),
        nodes: semantic
            .nodes
            .iter()
            .map(|n| GraphNode {
                uid: n.uid.clone(),
                engine_id: n.engine_id.clone(),
                kind: n.kind,
                system_tag: n.system_tag.clone(),
                engineering_xy: n.engineering_xy,
                source_xy: n.source_xy,
                invert_or_elevation_m: n.invert_or_elevation_m.clone(),
                ground_elevation_m: n.ground_elevation_m.clone(),
                max_depth_m: n.max_depth_m.clone(),
                base_demand_lps: n.base_demand_lps.clone(),
                total_head_m: n.total_head_m.clone(),
                inflow_cms: n.inflow_cms.clone(),
                source_entities: n.source_entities.clone(),
                sources: n.sources.clone(),
                revision: 1,
                confirmed: false,
                excluded: false,
            })
            .collect(),
        links: Vec::with_capacity(semantic.links.len()),
        adjacency: Vec::new(),
        components: Vec::new(),
        issues: Vec::new(),
        counts: DiagnosticsCounts::default(),
    };

    let mut node_by_engine_id: BTreeMap<String, Vec<ObjectUid>> = BTreeMap::new();
    for n in &graph.nodes {
        node_by_engine_id
            .entry(n.engine_id.as_str().to_ascii_uppercase())
            .or_default()
            .push(n.uid.clone());
    }

    // Build spatial grid of nodes for exact endpoint matching (exact match within tiny epsilon 1e-3 m;
    // near-misses within snap_tolerance_m are surfaced as TOP-01 proposed repairs, NOT silently snapped!).
    let cell_size = (mapping.snap_tolerance_m * 4.0).max(2.0);
    let mut node_grid = UniformSpatialGrid::new(cell_size);
    for (idx, n) in graph.nodes.iter().enumerate() {
        if let Some(pt) = n.engineering_xy {
            node_grid.insert(idx, Aabb2D::from_point(pt, 0.0));
        }
    }

    let mut node_xy_by_uid: BTreeMap<&str, Point2D> = BTreeMap::new();
    for n in &graph.nodes {
        if let Some(xy) = n.engineering_xy {
            node_xy_by_uid.insert(n.uid.as_str(), xy);
        }
    }

    for l in &semantic.links {
        let mut from_uid = l.from_id_hint.as_deref().and_then(|id| {
            let matches = node_by_engine_id.get(&id.to_ascii_uppercase())?;
            (matches.len() == 1).then(|| matches[0].clone())
        });
        let mut to_uid = l.to_id_hint.as_deref().and_then(|id| {
            let matches = node_by_engine_id.get(&id.to_ascii_uppercase())?;
            (matches.len() == 1).then(|| matches[0].clone())
        });
        let mut vertices = l.vertices_m.clone();
        if vertices.is_empty()
            && let (Some(fu), Some(tu)) = (&from_uid, &to_uid)
            && let (Some(&a), Some(&b)) = (
                node_xy_by_uid.get(fu.as_str()),
                node_xy_by_uid.get(tu.as_str()),
            )
        {
            vertices = vec![a, b];
        }
        // Only auto-connect exact coincident endpoints (<= 1e-3 m) with compatible system tags.
        if from_uid.is_none()
            && let Some(&p0) = vertices.first()
        {
            from_uid =
                find_exact_coincident_node(&graph.nodes, &node_grid, p0, l.system_tag.as_deref());
        }
        if to_uid.is_none()
            && let Some(&p1) = vertices.last()
        {
            to_uid =
                find_exact_coincident_node(&graph.nodes, &node_grid, p1, l.system_tag.as_deref());
        }

        let geom_len = (vertices.len() >= 2).then(|| polyline_length_m(&vertices));
        let (adopted_len, adopted_src) = match (l.declared_length_m.value.known(), geom_len) {
            (Some(&d), _) if d.is_finite() && d > 0.0 => {
                (Some(d), Some(AdoptedLengthSource::DeclaredTable))
            }
            (_, Some(g)) if g.is_finite() && g > 0.0 => {
                (Some(g), Some(AdoptedLengthSource::GeometryComputed))
            }
            _ => (None, None),
        };
        let direction_basis = if l.is_pressure_main {
            FlowDirectionBasis::PressureBidirectional
        } else if l.from_id_hint.is_some() && l.to_id_hint.is_some() {
            FlowDirectionBasis::DeclaredFromTo
        } else {
            FlowDirectionBasis::GeometryDigitized
        };

        graph.links.push(GraphLink {
            uid: l.uid.clone(),
            engine_id: l.engine_id.clone(),
            kind: l.kind,
            system_tag: l.system_tag.clone(),
            is_pressure_main: l.is_pressure_main,
            from_node_uid: from_uid,
            to_node_uid: to_uid,
            vertices_m: vertices,
            raw_z_start_m: l.raw_z_start_m,
            raw_z_end_m: l.raw_z_end_m,
            declared_length_m: l.declared_length_m.clone(),
            geometric_length_m: geom_len,
            adopted_length_m: adopted_len,
            adopted_length_source: adopted_src,
            direction_basis,
            diameter: l.diameter.clone(),
            shape: l.shape.clone(),
            section_spec: l.section_spec.clone(),
            roughness: l.roughness.clone(),
            in_offset: l.in_offset.clone(),
            out_offset: l.out_offset.clone(),
            source_entities: l.source_entities.clone(),
            sources: l.sources.clone(),
            revision: 1,
            confirmed: false,
            excluded: false,
        });
    }

    run_diagnostics(&mut graph, semantic, mapping, crs);
    graph
}

fn find_exact_coincident_node(
    nodes: &[GraphNode],
    grid: &UniformSpatialGrid,
    pt: Point2D,
    link_system: Option<&str>,
) -> Option<ObjectUid> {
    const EXACT_EPS: f64 = 1e-3;
    let cands = grid.query(Aabb2D::from_point(pt, EXACT_EPS), 16);
    let mut hits: Vec<&GraphNode> = Vec::new();
    for idx in cands {
        let n = &nodes[idx];
        if n.excluded || !systems_compatible(n.system_tag.as_deref(), link_system) {
            continue;
        }
        if let Some(np) = n.engineering_xy
            && (np.x - pt.x).hypot(np.y - pt.y) <= EXACT_EPS
        {
            hits.push(n);
        }
    }
    (hits.len() == 1).then(|| hits[0].uid.clone())
}

#[must_use]
pub fn systems_compatible(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(sa), Some(sb)) => sa.eq_ignore_ascii_case(sb),
        _ => true,
    }
}

pub const MAX_DETAILED_ISSUES: usize = 5_000;

struct BoundedIssueCollector {
    items: Vec<GraphIssue>,
    counts: DiagnosticsCounts,
    problematic_uids: BTreeSet<String>,
    truncated_total: usize,
    truncated_by_rule: BTreeMap<String, usize>,
}

impl BoundedIssueCollector {
    fn new() -> Self {
        Self {
            items: Vec::new(),
            counts: DiagnosticsCounts::default(),
            problematic_uids: BTreeSet::new(),
            truncated_total: 0,
            truncated_by_rule: BTreeMap::new(),
        }
    }

    fn push(&mut self, issue: GraphIssue) {
        match issue.severity {
            IssueSeverity::Red => self.counts.red += 1,
            IssueSeverity::Yellow => self.counts.yellow += 1,
            IssueSeverity::Green => self.counts.green += 1,
        }
        if issue.blocking {
            self.counts.blocking += 1;
        }
        if issue.severity != IssueSeverity::Green {
            for uid in &issue.object_uids {
                self.problematic_uids.insert(uid.as_str().to_owned());
            }
        }
        if self.items.len() < MAX_DETAILED_ISSUES {
            self.items.push(issue);
        } else {
            self.truncated_total += 1;
            *self.truncated_by_rule.entry(issue.rule_id).or_insert(0) += 1;
        }
    }

    fn finish(
        mut self,
        next_id: &mut impl FnMut(&str) -> IssueId,
    ) -> (Vec<GraphIssue>, DiagnosticsCounts) {
        if self.truncated_total > 0 {
            let breakdown = self
                .truncated_by_rule
                .iter()
                .map(|(k, v)| format!("{k}×{v}"))
                .collect::<Vec<_>>()
                .join(", ");
            self.items.push(GraphIssue {
                issue_id: next_id("DIAG-CAP"),
                rule_id: "DIAG-CAP".into(),
                severity: IssueSeverity::Yellow,
                object_uids: Vec::new(),
                sources: Vec::new(),
                message: format!(
                    "为保证大规模清洗内存有界（0D2-P0-22），问题详单已保留前 {MAX_DETAILED_ISSUES} 条，另聚合省略 {} 条（{breakdown}）；红/黄/绿及阻断总数仍为精确全量统计。",
                    self.truncated_total
                ),
                proposed_repairs: Vec::new(),
                blocking: false,
                accepted_reason: None,
            });
            self.counts.yellow += 1;
        }
        (self.items, self.counts)
    }
}

/// Runs all 18 cleaning & topology diagnostic rules deterministically on `graph`.
pub fn run_diagnostics(
    graph: &mut TopologyGraph,
    semantic: &SemanticLayer,
    mapping: &ImportMappingConfig,
    crs: &CrsDefinition,
) {
    graph.rebuild_connectivity();
    let mut issues = BoundedIssueCollector::new();
    let mut seq = 1u64;
    let mut next_id = |rule: &str| {
        let id = IssueId::new(format!("{rule}-{seq:05}"));
        seq += 1;
        id
    };

    // CRS-01: CRS / unit / vertical datum validation
    if matches!(crs.horizontal, HorizontalCrs::Unknown) {
        issues.push(GraphIssue {
            issue_id: next_id("CRS-01"),
            rule_id: "CRS-01".into(),
            severity: IssueSeverity::Red,
            object_uids: Vec::new(),
            sources: Vec::new(),
            message: "水平坐标系为 Unknown，禁止继续执行长度计算与导出，请在步骤③明确坐标与单位"
                .into(),
            proposed_repairs: Vec::new(),
            blocking: true,
            accepted_reason: None,
        });
    } else if let Err(err) = validate_and_resolve_crs(crs) {
        issues.push(GraphIssue {
            issue_id: next_id("CRS-01"),
            rule_id: "CRS-01".into(),
            severity: IssueSeverity::Red,
            object_uids: Vec::new(),
            sources: Vec::new(),
            message: format!("坐标系或控制点配准未通过：{err}"),
            proposed_repairs: Vec::new(),
            blocking: true,
            accepted_reason: None,
        });
    } else if crs.vertical_datum.is_none() && mapping.target_engine == ModelKind::Swmm {
        issues.push(GraphIssue {
            issue_id: next_id("CRS-01"),
            rule_id: "CRS-01".into(),
            severity: IssueSeverity::Yellow,
            object_uids: Vec::new(),
            sources: Vec::new(),
            message: "未指定高程基准（vertical_datum），跨来源高程合并前需人工确认".into(),
            proposed_repairs: Vec::new(),
            blocking: false,
            accepted_reason: None,
        });
    }

    // MAP-01 & MAP-02 & Unsupported entities
    for layer in &semantic.unmapped_layers {
        issues.push(GraphIssue {
            issue_id: next_id("MAP-01"),
            rule_id: "MAP-01".into(),
            severity: IssueSeverity::Yellow,
            object_uids: Vec::new(),
            sources: Vec::new(),
            message: format!("图层「{layer}」尚未指定语义类别（管线/检查井/设备/文字/忽略）"),
            proposed_repairs: Vec::new(),
            blocking: false,
            accepted_reason: None,
        });
    }
    for layer in &semantic.mixed_layers {
        issues.push(GraphIssue {
            issue_id: next_id("MAP-02"),
            rule_id: "MAP-02".into(),
            severity: IssueSeverity::Yellow,
            object_uids: Vec::new(),
            sources: Vec::new(),
            message: format!("图层「{layer}」同时混杂点状与线状图元，建议按实体类型分拆核对"),
            proposed_repairs: Vec::new(),
            blocking: false,
            accepted_reason: None,
        });
    }
    for (raw_id, src, desc) in &semantic.unsupported_entities {
        issues.push(GraphIssue {
            issue_id: next_id("MAP-01"),
            rule_id: "MAP-01".into(),
            severity: IssueSeverity::Yellow,
            object_uids: Vec::new(),
            sources: vec![src.clone()],
            message: format!(
                "原始图元 {raw_id} 不在直接支持范围内（{desc}），已显式登记防静默丢弃"
            ),
            proposed_repairs: Vec::new(),
            blocking: false,
            accepted_reason: None,
        });
    }

    // ID-01: duplicate case-insensitive IDs within nodes or links
    let mut node_id_map: BTreeMap<String, Vec<ObjectUid>> = BTreeMap::new();
    for n in &graph.nodes {
        if n.excluded {
            continue;
        }
        node_id_map
            .entry(n.engine_id.as_str().to_ascii_uppercase())
            .or_default()
            .push(n.uid.clone());
    }
    for (key, uids) in &node_id_map {
        if uids.len() > 1 {
            let mut repairs = Vec::new();
            for (k, uid) in uids.iter().enumerate().skip(1) {
                repairs.push(RepairAction::RenameObject {
                    target_uid: uid.clone(),
                    new_engine_id: EngineElementId::new(format!("{key}_{}", k + 1)),
                });
            }
            issues.push(GraphIssue {
                issue_id: next_id("ID-01"),
                rule_id: "ID-01".into(),
                severity: IssueSeverity::Red,
                object_uids: uids.clone(),
                sources: Vec::new(),
                message: format!("节点编号「{key}」存在 {} 处大小写不敏感重复", uids.len()),
                proposed_repairs: repairs,
                blocking: true,
                accepted_reason: None,
            });
        }
    }
    let mut link_id_map: BTreeMap<String, Vec<ObjectUid>> = BTreeMap::new();
    for l in &graph.links {
        if l.excluded {
            continue;
        }
        link_id_map
            .entry(l.engine_id.as_str().to_ascii_uppercase())
            .or_default()
            .push(l.uid.clone());
    }
    for (key, uids) in &link_id_map {
        if uids.len() > 1 {
            let mut repairs = Vec::new();
            for (k, uid) in uids.iter().enumerate().skip(1) {
                repairs.push(RepairAction::RenameObject {
                    target_uid: uid.clone(),
                    new_engine_id: EngineElementId::new(format!("{key}_{}", k + 1)),
                });
            }
            issues.push(GraphIssue {
                issue_id: next_id("ID-01"),
                rule_id: "ID-01".into(),
                severity: IssueSeverity::Red,
                object_uids: uids.clone(),
                sources: Vec::new(),
                message: format!("管段编号「{key}」存在 {} 处大小写不敏感重复", uids.len()),
                proposed_repairs: repairs,
                blocking: true,
                accepted_reason: None,
            });
        }
    }

    // Build spatial grids for active nodes & links
    let node_cell = (mapping.snap_tolerance_m * 4.0).max(2.0);
    let mut node_grid = UniformSpatialGrid::new(node_cell);
    let mut node_by_uid: BTreeMap<&str, usize> = BTreeMap::new();
    for (idx, n) in graph.nodes.iter().enumerate() {
        node_by_uid.insert(n.uid.as_str(), idx);
        if n.excluded {
            continue;
        }
        if let Some(pt) = n.engineering_xy {
            if pt.x.is_finite() && pt.y.is_finite() {
                node_grid.insert(idx, Aabb2D::from_point(pt, 0.0));
            } else {
                issues.push(GraphIssue {
                    issue_id: next_id("GEO-01"),
                    rule_id: "GEO-01".into(),
                    severity: IssueSeverity::Red,
                    object_uids: vec![n.uid.clone()],
                    sources: n.sources.clone(),
                    message: format!("节点 {} 坐标包含非有限数值", n.engine_id),
                    proposed_repairs: Vec::new(),
                    blocking: true,
                    accepted_reason: None,
                });
            }
        } else {
            issues.push(GraphIssue {
                issue_id: next_id("GEO-01"),
                rule_id: "GEO-01".into(),
                severity: IssueSeverity::Red,
                object_uids: vec![n.uid.clone()],
                sources: n.sources.clone(),
                message: format!("节点 {} 缺少有效工程坐标", n.engine_id),
                proposed_repairs: Vec::new(),
                blocking: true,
                accepted_reason: None,
            });
        }

        // ELE-01: node elevation / ground / depth conflicts or invalid parses
        if let FieldValue::Invalid { raw, reason } = &n.invert_or_elevation_m.value {
            issues.push(GraphIssue {
                issue_id: next_id("ELE-01"),
                rule_id: "ELE-01".into(),
                severity: IssueSeverity::Red,
                object_uids: vec![n.uid.clone()],
                sources: n.invert_or_elevation_m.sources.clone(),
                message: format!("节点 {} 标高无效（原文「{raw}」：{reason}）", n.engine_id),
                proposed_repairs: Vec::new(),
                blocking: true,
                accepted_reason: None,
            });
        } else if let FieldValue::Conflict { candidates } = &n.invert_or_elevation_m.value {
            issues.push(GraphIssue {
                issue_id: next_id("ELE-01"),
                rule_id: "ELE-01".into(),
                severity: IssueSeverity::Red,
                object_uids: vec![n.uid.clone()],
                sources: n.invert_or_elevation_m.sources.clone(),
                message: format!("节点 {} 多来源标高冲突：{candidates:?}", n.engine_id),
                proposed_repairs: Vec::new(),
                blocking: true,
                accepted_reason: None,
            });
        } else if n.invert_or_elevation_m.value.is_missing()
            && !(n.kind == SemanticNodeKind::Reservoir && n.total_head_m.value.known().is_some())
        {
            issues.push(GraphIssue {
                issue_id: next_id("ELE-01"),
                rule_id: "ELE-01".into(),
                severity: IssueSeverity::Red,
                object_uids: vec![n.uid.clone()],
                sources: n.sources.clone(),
                message: format!(
                    "节点 {} 缺失{}（严禁自动按 0 填补，请人工补录或绑定高程表）",
                    n.engine_id,
                    if n.kind == SemanticNodeKind::Reservoir {
                        "水头/高程"
                    } else {
                        "井底/节点高程"
                    }
                ),
                proposed_repairs: Vec::new(),
                blocking: true,
                accepted_reason: None,
            });
        }

        if let (Some(&inv), Some(&gnd)) = (
            n.invert_or_elevation_m.value.known(),
            n.ground_elevation_m.value.known(),
        ) && gnd < inv
        {
            issues.push(GraphIssue {
                issue_id: next_id("ELE-01"),
                rule_id: "ELE-01".into(),
                severity: IssueSeverity::Red,
                object_uids: vec![n.uid.clone()],
                sources: n.sources.clone(),
                message: format!(
                    "节点 {} 地面/井盖标高 ({gnd:.3} m) 低于井底标高 ({inv:.3} m)",
                    n.engine_id
                ),
                proposed_repairs: Vec::new(),
                blocking: true,
                accepted_reason: None,
            });
        }

        // P0-N: Every hydraulic numeric field on a node must block export when Invalid or Conflict
        // (never silently coerced to 0 or skipped).
        check_node_sourced_f64(
            &mut issues,
            &mut next_id,
            n,
            &n.ground_elevation_m,
            "ELE-01",
            "地面/井盖标高",
            false,
        );
        check_node_sourced_f64(
            &mut issues,
            &mut next_id,
            n,
            &n.max_depth_m,
            "ELE-01",
            "最大井深",
            true,
        );
        check_node_sourced_f64(
            &mut issues,
            &mut next_id,
            n,
            &n.base_demand_lps,
            "HYD-01",
            "基础需水量",
            false,
        );
        check_node_sourced_f64(
            &mut issues,
            &mut next_id,
            n,
            &n.total_head_m,
            "ELE-01",
            "水源总水头",
            false,
        );
        check_node_sourced_f64(
            &mut issues,
            &mut next_id,
            n,
            &n.inflow_cms,
            "HYD-01",
            "节点入流",
            true,
        );
    }

    let mut link_grid = UniformSpatialGrid::new((mapping.label_search_radius_m * 2.0).max(10.0));
    let mut link_aabbs: Vec<Option<Aabb2D>> = Vec::with_capacity(graph.links.len());
    for (idx, l) in graph.links.iter().enumerate() {
        let aabb = if l.excluded {
            None
        } else {
            Aabb2D::from_points(&l.vertices_m, mapping.snap_tolerance_m)
        };
        if let Some(b) = aabb {
            link_grid.insert(idx, b);
        }
        link_aabbs.push(aabb);
    }

    // TXT-01 & TXT-02: label ambiguity & format conflict checks
    for lbl in &semantic.labels {
        if lbl.bound_target_uid.is_some() {
            continue;
        }
        let search = Aabb2D::from_point(lbl.engineering_xy, mapping.label_search_radius_m);
        let cands = link_grid.query(search, 32);
        let mut near_links: Vec<(f64, &GraphLink)> = Vec::new();
        for l_idx in cands {
            let l = &graph.links[l_idx];
            if l.excluded {
                continue;
            }
            if let Some((d, _, _, _)) =
                point_to_polyline_distance(lbl.engineering_xy, &l.vertices_m)
                && d <= mapping.label_search_radius_m
            {
                near_links.push((d, l));
            }
        }
        near_links.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.uid.cmp(&b.1.uid)));
        if near_links.len() >= 2 && (near_links[1].0 - near_links[0].0) <= 1.0 {
            let repairs: Vec<RepairAction> = near_links
                .iter()
                .take(4)
                .map(|(_, l)| RepairAction::BindLabel {
                    label_raw_id: lbl.raw_id.clone(),
                    target_uid: l.uid.clone(),
                })
                .collect();
            issues.push(GraphIssue {
                issue_id: next_id("TXT-01"),
                rule_id: "TXT-01".into(),
                severity: IssueSeverity::Yellow,
                object_uids: near_links
                    .iter()
                    .take(4)
                    .map(|(_, l)| l.uid.clone())
                    .collect(),
                sources: vec![lbl.source.clone()],
                message: format!(
                    "文字标注「{}」同时接近 {} 根管道（最近距离 {:.2} m / {:.2} m），需人工绑定",
                    lbl.text,
                    near_links.len(),
                    near_links[0].0,
                    near_links[1].0
                ),
                proposed_repairs: repairs,
                blocking: false,
                accepted_reason: None,
            });
        }
        if let Some(pd) = &lbl.parsed_diameter
            && pd.requires_confirmation
        {
            issues.push(GraphIssue {
                issue_id: next_id("TXT-02"),
                rule_id: "TXT-02".into(),
                severity: IssueSeverity::Yellow,
                object_uids: Vec::new(),
                sources: vec![lbl.source.clone()],
                message: format!("标注「{}」存在口径或单位歧义：{}", lbl.text, pd.note),
                proposed_repairs: Vec::new(),
                blocking: false,
                accepted_reason: None,
            });
        }
    }

    // Per-link checks: GEO-01, TOP-01, TOP-02, DIA-01, DIA-02, LEN-01, SLP-01
    let mut duplicate_pair_seen: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut pair_checks = 0usize;

    for (l_idx, l) in graph.links.iter().enumerate() {
        if l.excluded {
            continue;
        }
        // GEO-01: zero length / invalid geometry
        let eff_len = l.adopted_length_m.unwrap_or(0.0);
        if !eff_len.is_finite() || eff_len <= 1e-4 {
            issues.push(GraphIssue {
                issue_id: next_id("GEO-01"),
                rule_id: "GEO-01".into(),
                severity: IssueSeverity::Red,
                object_uids: vec![l.uid.clone()],
                sources: l.sources.clone(),
                message: format!("管段 {} 长度为零或非有限数值", l.engine_id),
                proposed_repairs: vec![RepairAction::ExcludeEntity {
                    target_uid: l.uid.clone(),
                    reason: "零长度退化线段".into(),
                }],
                blocking: true,
                accepted_reason: None,
            });
        }

        // LEN-01: declared vs geometric length discrepancy
        if let (Some(&decl), Some(geom_l)) =
            (l.declared_length_m.value.known(), l.geometric_length_m)
            && decl > 0.0
            && geom_l > 0.0
        {
            let diff_ratio = (decl - geom_l).abs() / decl.max(geom_l);
            if diff_ratio > mapping.max_length_diff_ratio && !l.confirmed {
                issues.push(GraphIssue {
                    issue_id: next_id("LEN-01"),
                    rule_id: "LEN-01".into(),
                    severity: IssueSeverity::Yellow,
                    object_uids: vec![l.uid.clone()],
                    sources: l.sources.clone(),
                    message: format!(
                        "管段 {} 表格管长 ({decl:.2} m) 与几何长度 ({geom_l:.2} m) 差异 {:.1}% 超过阈值 {:.1}%",
                        l.engine_id,
                        diff_ratio * 100.0,
                        mapping.max_length_diff_ratio * 100.0
                    ),
                    proposed_repairs: Vec::new(),
                    blocking: false,
                    accepted_reason: None,
                });
            }
        }

        // TOP-01: dangling endpoints -> propose SnapEndpoint ONLY for compatible systems within snap_tolerance_m
        for (is_start, end_uid, end_pt) in [
            (true, &l.from_node_uid, l.vertices_m.first().copied()),
            (false, &l.to_node_uid, l.vertices_m.last().copied()),
        ] {
            if end_uid.is_none() {
                let mut repairs = Vec::new();
                let mut note = String::new();
                if let Some(pt) = end_pt {
                    let cands =
                        node_grid.query(Aabb2D::from_point(pt, mapping.snap_tolerance_m), 16);
                    let mut near: Vec<(f64, &GraphNode)> = Vec::new();
                    for n_idx in cands {
                        let n = &graph.nodes[n_idx];
                        if n.excluded
                            || !systems_compatible(n.system_tag.as_deref(), l.system_tag.as_deref())
                        {
                            continue;
                        }
                        if let Some(np) = n.engineering_xy {
                            let d = (np.x - pt.x).hypot(np.y - pt.y);
                            if d <= mapping.snap_tolerance_m {
                                near.push((d, n));
                            }
                        }
                    }
                    near.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.uid.cmp(&b.1.uid)));
                    if !near.is_empty() {
                        note = format!(
                            "；容差 {:.2} m 内有 {} 个同系统候选井（最近 {} 距 {:.3} m）",
                            mapping.snap_tolerance_m,
                            near.len(),
                            near[0].1.engine_id,
                            near[0].0
                        );
                        for (d, n) in near.iter().take(3) {
                            repairs.push(RepairAction::SnapEndpoint {
                                link_uid: l.uid.clone(),
                                is_start,
                                target_node_uid: n.uid.clone(),
                                distance_m: *d,
                            });
                        }
                    }
                }
                issues.push(GraphIssue {
                    issue_id: next_id("TOP-01"),
                    rule_id: "TOP-01".into(),
                    severity: IssueSeverity::Red,
                    object_uids: vec![l.uid.clone()],
                    sources: l.sources.clone(),
                    message: format!(
                        "管段 {} {}悬空未接井{note}",
                        l.engine_id,
                        if is_start { "起点" } else { "终点" }
                    ),
                    proposed_repairs: repairs,
                    blocking: true,
                    accepted_reason: None,
                });
            }
        }

        // Self-loop check
        if let (Some(u), Some(v)) = (&l.from_node_uid, &l.to_node_uid)
            && u == v
        {
            issues.push(GraphIssue {
                issue_id: next_id("GEO-01"),
                rule_id: "GEO-01".into(),
                severity: IssueSeverity::Red,
                object_uids: vec![l.uid.clone(), u.clone()],
                sources: l.sources.clone(),
                message: format!("管段 {} 起终点连接到同一节点（自环）", l.engine_id),
                proposed_repairs: Vec::new(),
                blocking: true,
                accepted_reason: None,
            });
        }

        // TOP-02: pipe passing through a manhole interior without being split
        if let Some(b) = link_aabbs[l_idx] {
            let near_nodes = node_grid.query(b, 64);
            for n_idx in near_nodes {
                let n = &graph.nodes[n_idx];
                if n.excluded
                    || l.from_node_uid.as_ref() == Some(&n.uid)
                    || l.to_node_uid.as_ref() == Some(&n.uid)
                    || !systems_compatible(n.system_tag.as_deref(), l.system_tag.as_deref())
                {
                    continue;
                }
                if let Some(np) = n.engineering_xy
                    && let Some((d, seg_idx, t, _)) = point_to_polyline_distance(np, &l.vertices_m)
                    && d <= mapping.snap_tolerance_m
                {
                    let is_interior = (seg_idx > 0 || t > 0.05)
                        && (seg_idx + 1 < l.vertices_m.len().saturating_sub(1) || t < 0.95);
                    if is_interior {
                        issues.push(GraphIssue {
                            issue_id: next_id("TOP-02"),
                            rule_id: "TOP-02".into(),
                            severity: IssueSeverity::Yellow,
                            object_uids: vec![l.uid.clone(), n.uid.clone()],
                            sources: l.sources.clone(),
                            message: format!(
                                "管段 {} 穿越节点 {} 井位（距 {:.3} m）但未拆管，请确认是否在该井处打断",
                                l.engine_id, n.engine_id, d
                            ),
                            proposed_repairs: vec![RepairAction::SplitLink {
                                link_uid: l.uid.clone(),
                                split_node_uid: n.uid.clone(),
                                new_first_id: EngineElementId::new(format!("{}-A", l.engine_id)),
                                new_second_id: EngineElementId::new(format!("{}-B", l.engine_id)),
                            }],
                            blocking: false,
                            accepted_reason: None,
                        });
                    }
                }
            }
        }

        // P0-N: Invalid or conflicting hydraulic attributes on links must strictly block export.
        check_link_sourced_f64(
            &mut issues,
            &mut next_id,
            l,
            &l.declared_length_m,
            "LEN-01",
            "表格声明管长",
            true,
        );
        check_link_sourced_f64(
            &mut issues,
            &mut next_id,
            l,
            &l.roughness,
            "HYD-01",
            "糙率",
            true,
        );
        check_link_sourced_f64(
            &mut issues,
            &mut next_id,
            l,
            &l.in_offset,
            "ELE-01",
            "上游管底偏移",
            false,
        );
        check_link_sourced_f64(
            &mut issues,
            &mut next_id,
            l,
            &l.out_offset,
            "ELE-01",
            "下游管底偏移",
            false,
        );

        // DIA-01 & DIA-02: diameter & cross-section completeness (P0-M & P0-N)
        let mut section_error_emitted = false;
        match &l.section_spec.value {
            FieldValue::Invalid { raw, reason } => {
                section_error_emitted = true;
                issues.push(GraphIssue {
                    issue_id: next_id("DIA-02"),
                    rule_id: "DIA-02".into(),
                    severity: IssueSeverity::Red,
                    object_uids: vec![l.uid.clone()],
                    sources: l.section_spec.sources.clone(),
                    message: format!("管段 {} 断面几何参数无效（{raw}：{reason}）", l.engine_id),
                    proposed_repairs: Vec::new(),
                    blocking: true,
                    accepted_reason: None,
                });
            }
            FieldValue::Conflict { candidates } => {
                section_error_emitted = true;
                issues.push(GraphIssue {
                    issue_id: next_id("DIA-02"),
                    rule_id: "DIA-02".into(),
                    severity: IssueSeverity::Red,
                    object_uids: vec![l.uid.clone()],
                    sources: l.section_spec.sources.clone(),
                    message: format!(
                        "管段 {} 存在 {} 处多来源断面几何冲突，禁止导出",
                        l.engine_id,
                        candidates.len()
                    ),
                    proposed_repairs: Vec::new(),
                    blocking: true,
                    accepted_reason: None,
                });
            }
            FieldValue::Known { value: spec } => {
                if let Err(err) = validate_section_spec(spec) {
                    section_error_emitted = true;
                    issues.push(GraphIssue {
                        issue_id: next_id("DIA-02"),
                        rule_id: "DIA-02".into(),
                        severity: IssueSeverity::Red,
                        object_uids: vec![l.uid.clone()],
                        sources: l.section_spec.sources.clone(),
                        message: format!("管段 {} 断面几何不完整：{err}", l.engine_id),
                        proposed_repairs: Vec::new(),
                        blocking: true,
                        accepted_reason: None,
                    });
                }
            }
            FieldValue::Missing => {}
        }

        if !section_error_emitted {
            match &l.shape.value {
                FieldValue::Invalid { raw, reason } => {
                    section_error_emitted = true;
                    issues.push(GraphIssue {
                        issue_id: next_id("DIA-02"),
                        rule_id: "DIA-02".into(),
                        severity: IssueSeverity::Red,
                        object_uids: vec![l.uid.clone()],
                        sources: l.shape.sources.clone(),
                        message: format!("管段 {} 断面语义错误（{raw}：{reason}）", l.engine_id),
                        proposed_repairs: Vec::new(),
                        blocking: true,
                        accepted_reason: None,
                    });
                }
                FieldValue::Conflict { candidates } => {
                    section_error_emitted = true;
                    issues.push(GraphIssue {
                        issue_id: next_id("DIA-02"),
                        rule_id: "DIA-02".into(),
                        severity: IssueSeverity::Red,
                        object_uids: vec![l.uid.clone()],
                        sources: l.shape.sources.clone(),
                        message: format!(
                            "管段 {} 存在 {} 处断面类型冲突，禁止导出",
                            l.engine_id,
                            candidates.len()
                        ),
                        proposed_repairs: Vec::new(),
                        blocking: true,
                        accepted_reason: None,
                    });
                }
                FieldValue::Known { value: sh }
                    if *sh != Shape::Circular && l.section_spec.value.known().is_none() =>
                {
                    section_error_emitted = true;
                    issues.push(GraphIssue {
                        issue_id: next_id("DIA-02"),
                        rule_id: "DIA-02".into(),
                        severity: IssueSeverity::Red,
                        object_uids: vec![l.uid.clone()],
                        sources: l.shape.sources.clone(),
                        message: format!(
                            "管段 {} 非圆断面 {:?} 缺少完整几何维度（section_spec），禁止按单一管径填充",
                            l.engine_id, sh
                        ),
                        proposed_repairs: Vec::new(),
                        blocking: true,
                        accepted_reason: None,
                    });
                }
                _ => {}
            }
        }

        let has_valid_non_circular = !section_error_emitted
            && l.section_spec
                .value
                .known()
                .is_some_and(|spec| spec.shape != Shape::Circular);
        let has_valid_circular_spec = !section_error_emitted
            && l.section_spec
                .value
                .known()
                .is_some_and(|spec| spec.shape == Shape::Circular && spec.geom1_m > 0.0);

        if has_valid_non_circular {
            // Even for valid non-circular sections, explicit Invalid/Conflict diameter must still block!
            match &l.diameter.value {
                FieldValue::Invalid { raw, reason } => {
                    issues.push(GraphIssue {
                        issue_id: next_id("DIA-01"),
                        rule_id: "DIA-01".into(),
                        severity: IssueSeverity::Red,
                        object_uids: vec![l.uid.clone()],
                        sources: l.diameter.sources.clone(),
                        message: format!("管段 {} 管径非法（{raw}：{reason}）", l.engine_id),
                        proposed_repairs: Vec::new(),
                        blocking: true,
                        accepted_reason: None,
                    });
                }
                FieldValue::Conflict { candidates } => {
                    issues.push(GraphIssue {
                        issue_id: next_id("DIA-02"),
                        rule_id: "DIA-02".into(),
                        severity: IssueSeverity::Red,
                        object_uids: vec![l.uid.clone()],
                        sources: l.diameter.sources.clone(),
                        message: format!(
                            "管段 {} 存在 {} 处管径冲突，需人工确认",
                            l.engine_id,
                            candidates.len()
                        ),
                        proposed_repairs: Vec::new(),
                        blocking: true,
                        accepted_reason: None,
                    });
                }
                _ => {}
            }
        } else if !section_error_emitted {
            match &l.diameter.value {
                FieldValue::Missing if has_valid_circular_spec => {}
                FieldValue::Missing => {
                    issues.push(GraphIssue {
                        issue_id: next_id("DIA-01"),
                        rule_id: "DIA-01".into(),
                        severity: IssueSeverity::Red,
                        object_uids: vec![l.uid.clone()],
                        sources: l.sources.clone(),
                        message: format!(
                            "管段 {} 缺失管径，禁止导出（严禁猜值或填零）",
                            l.engine_id
                        ),
                        proposed_repairs: Vec::new(),
                        blocking: true,
                        accepted_reason: None,
                    });
                }
                FieldValue::Invalid { raw, reason } => {
                    issues.push(GraphIssue {
                        issue_id: next_id("DIA-01"),
                        rule_id: "DIA-01".into(),
                        severity: IssueSeverity::Red,
                        object_uids: vec![l.uid.clone()],
                        sources: l.diameter.sources.clone(),
                        message: format!("管段 {} 管径非法（{raw}：{reason}）", l.engine_id),
                        proposed_repairs: Vec::new(),
                        blocking: true,
                        accepted_reason: None,
                    });
                }
                FieldValue::Conflict { candidates } => {
                    issues.push(GraphIssue {
                        issue_id: next_id("DIA-02"),
                        rule_id: "DIA-02".into(),
                        severity: IssueSeverity::Red,
                        object_uids: vec![l.uid.clone()],
                        sources: l.diameter.sources.clone(),
                        message: format!(
                            "管段 {} 存在 {} 处管径冲突，需人工确认采用水力内径",
                            l.engine_id,
                            candidates.len()
                        ),
                        proposed_repairs: Vec::new(),
                        blocking: true,
                        accepted_reason: None,
                    });
                }
                FieldValue::Known { value } => {
                    let eff_id = value
                        .inner_diameter_mm
                        .or(value.nominal_dn_mm.map(f64::from));
                    if eff_id.is_none_or(|d| !d.is_finite() || d <= 0.0) {
                        issues.push(GraphIssue {
                            issue_id: next_id("DIA-01"),
                            rule_id: "DIA-01".into(),
                            severity: IssueSeverity::Red,
                            object_uids: vec![l.uid.clone()],
                            sources: l.diameter.sources.clone(),
                            message: format!("管段 {} 管径非正", l.engine_id),
                            proposed_repairs: Vec::new(),
                            blocking: true,
                            accepted_reason: None,
                        });
                    } else if value.requires_confirmation && !l.diameter.confirmed {
                        let is_outer_conflict = matches!(
                            value.convention,
                            DiameterConvention::OuterDe | DiameterConvention::AmbiguousPhiOrD
                        );
                        issues.push(GraphIssue {
                            issue_id: next_id("DIA-02"),
                            rule_id: "DIA-02".into(),
                            severity: if is_outer_conflict && value.inner_diameter_mm.is_none() {
                                IssueSeverity::Red
                            } else {
                                IssueSeverity::Yellow
                            },
                            object_uids: vec![l.uid.clone()],
                            sources: l.diameter.sources.clone(),
                            message: format!(
                                "管段 {} 管径「{}」需确认规格与水力内径（{}）",
                                l.engine_id, value.raw_text, value.note
                            ),
                            proposed_repairs: Vec::new(),
                            blocking: is_outer_conflict && value.inner_diameter_mm.is_none(),
                            accepted_reason: None,
                        });
                    }
                }
            }
        }

        // SLP-01: Gravity pipe slope check (respecting SWMM LINK_OFFSETS; NEVER auto-flip force mains/pumps)
        if !l.is_pressure_main
            && l.kind == SemanticLinkKind::Conduit
            && let (Some(fu), Some(tu)) = (&l.from_node_uid, &l.to_node_uid)
            && let (Some(&fi), Some(&ti)) =
                (node_by_uid.get(fu.as_str()), node_by_uid.get(tu.as_str()))
        {
            let up_inv = graph.nodes[fi].invert_or_elevation_m.value.known().copied();
            let dn_inv = graph.nodes[ti].invert_or_elevation_m.value.known().copied();
            let offsets_mode = graph.link_offsets_mode.unwrap_or(LinkOffsets::Depth);
            let z_up =
                compute_pipe_end_invert(up_inv, l.in_offset.value.known().copied(), offsets_mode);
            let z_dn =
                compute_pipe_end_invert(dn_inv, l.out_offset.value.known().copied(), offsets_mode);
            if let (Some(zu), Some(zd)) = (z_up, z_dn)
                && eff_len > 1e-4
            {
                let slope = (zu - zd) / eff_len;
                if slope <= 0.0 && !l.confirmed {
                    issues.push(GraphIssue {
                        issue_id: next_id("SLP-01"),
                        rule_id: "SLP-01".into(),
                        severity: IssueSeverity::Yellow,
                        object_uids: vec![l.uid.clone(), fu.clone(), tu.clone()],
                        sources: l.sources.clone(),
                        message: format!(
                            "重力管段 {} 出现{}（上游管底 {zu:.3} m → 下游管底 {zd:.3} m，坡度 {:.5}），请复核流向、偏移口径或泵送条件",
                            l.engine_id,
                            if slope < 0.0 { "逆坡" } else { "平坡" },
                            slope
                        ),
                        proposed_repairs: vec![RepairAction::ReverseLink {
                            link_uid: l.uid.clone(),
                        }],
                        blocking: false,
                        accepted_reason: None,
                    });
                }
            }
        }

        // GEO-02 & TOP-03: duplicate links & planar crossings (NEVER auto-connect crossings!)
        if let Some(aabb_i) = link_aabbs[l_idx]
            && pair_checks < DEFAULT_MAX_PAIR_CHECKS
        {
            let cands = link_grid.query(aabb_i, 64);
            for j in cands {
                if j <= l_idx {
                    continue;
                }
                if !duplicate_pair_seen.insert((l_idx, j)) {
                    continue;
                }
                pair_checks += 1;
                if pair_checks >= DEFAULT_MAX_PAIR_CHECKS {
                    break;
                }
                let other = &graph.links[j];
                if other.excluded {
                    continue;
                }
                if let Some(aabb_j) = link_aabbs[j]
                    && !aabb_i.intersects(&aabb_j)
                {
                    continue;
                }
                // GEO-02: duplicate endpoints in same system
                if l.from_node_uid.is_some()
                    && l.to_node_uid.is_some()
                    && ((l.from_node_uid == other.from_node_uid
                        && l.to_node_uid == other.to_node_uid)
                        || (l.from_node_uid == other.to_node_uid
                            && l.to_node_uid == other.from_node_uid))
                    && systems_compatible(l.system_tag.as_deref(), other.system_tag.as_deref())
                {
                    issues.push(GraphIssue {
                        issue_id: next_id("GEO-02"),
                        rule_id: "GEO-02".into(),
                        severity: IssueSeverity::Yellow,
                        object_uids: vec![l.uid.clone(), other.uid.clone()],
                        sources: l.sources.clone(),
                        message: format!(
                            "管段 {} 与 {} 共享相同起止节点，可能为重复管线或并联双管，请人工核对属性后决定保留或剔除",
                            l.engine_id, other.engine_id
                        ),
                        proposed_repairs: Vec::new(),
                        blocking: false,
                        accepted_reason: None,
                    });
                    continue;
                }

                // TOP-03: planar crossing -> warn only, NEVER auto-connect!
                if let Some(cross_pt) =
                    find_first_polyline_crossing(&l.vertices_m, &other.vertices_m)
                {
                    let z_a = l.raw_z_start_m.or(l.raw_z_end_m);
                    let z_b = other.raw_z_start_m.or(other.raw_z_end_m);
                    let z_note = match (z_a, z_b) {
                        (Some(za), Some(zb)) if (za - zb).abs() > 0.05 => {
                            format!("高程不同（{za:.2} m vs {zb:.2} m），立交跨越严禁自动连通")
                        }
                        _ => "高程未知或存在歧义，平面交叉严禁自动连通，需工程师确认是否为立交或检查井".into(),
                    };
                    issues.push(GraphIssue {
                        issue_id: next_id("TOP-03"),
                        rule_id: "TOP-03".into(),
                        severity: IssueSeverity::Yellow,
                        object_uids: vec![l.uid.clone(), other.uid.clone()],
                        sources: l.sources.clone(),
                        message: format!(
                            "管段 {} 与 {} 在 ({:.2}, {:.2}) 处平面交叉：{z_note}",
                            l.engine_id, other.engine_id, cross_pt.x, cross_pt.y
                        ),
                        proposed_repairs: Vec::new(),
                        blocking: false,
                        accepted_reason: None,
                    });
                }
            }
        }
    }

    // TOP-04: disconnected subnetworks / missing source (EPANET) or missing outfall (SWMM)
    let mut comps: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for (idx, &c) in graph.components.iter().enumerate() {
        if c > 0 && !graph.nodes[idx].excluded {
            comps.entry(c).or_default().push(idx);
        }
    }
    for (comp_id, members) in &comps {
        let has_anchor = match mapping.target_engine {
            ModelKind::Epanet => members.iter().any(|&i| {
                matches!(
                    graph.nodes[i].kind,
                    SemanticNodeKind::Reservoir | SemanticNodeKind::Tank
                )
            }),
            ModelKind::Swmm => members
                .iter()
                .any(|&i| graph.nodes[i].kind == SemanticNodeKind::Outfall),
        };
        if !has_anchor {
            issues.push(GraphIssue {
                issue_id: next_id("TOP-04"),
                rule_id: "TOP-04".into(),
                severity: IssueSeverity::Red,
                object_uids: members
                    .iter()
                    .take(8)
                    .map(|&i| graph.nodes[i].uid.clone())
                    .collect(),
                sources: Vec::new(),
                message: format!(
                    "连通子网 #{comp_id}（{} 个节点）缺少{}，无法构成可求解边界",
                    members.len(),
                    if mapping.target_engine == ModelKind::Epanet {
                        "水源/水池（Reservoir/Tank）"
                    } else {
                        "排放口（Outfall）"
                    }
                ),
                proposed_repairs: Vec::new(),
                blocking: true,
                accepted_reason: None,
            });
        }
    }

    // Record Green pass badges ONLY for clean objects (strictly cleaning status, NOT compliance).
    let clean_nodes = graph
        .nodes
        .iter()
        .filter(|n| !n.excluded && !issues.problematic_uids.contains(n.uid.as_str()))
        .count();
    let clean_links = graph
        .links
        .iter()
        .filter(|l| !l.excluded && !issues.problematic_uids.contains(l.uid.as_str()))
        .count();
    if clean_nodes + clean_links > 0 {
        issues.push(GraphIssue {
            issue_id: next_id("CLEAN-OK"),
            rule_id: "CLEAN-OK".into(),
            severity: IssueSeverity::Green,
            object_uids: Vec::new(),
            sources: Vec::new(),
            message: format!(
                "清洗规则自检通过：{clean_nodes} 个节点、{clean_links} 条管段无红/黄清洗项（仅表示底图清洗规则通过，不代表水力可算或国标工程合规）"
            ),
            proposed_repairs: Vec::new(),
            blocking: false,
            accepted_reason: None,
        });
    }

    let (items, counts) = issues.finish(&mut next_id);
    graph.counts = counts;
    graph.issues = items;
}

fn compute_pipe_end_invert(
    node_invert: Option<f64>,
    offset: Option<f64>,
    mode: LinkOffsets,
) -> Option<f64> {
    match mode {
        LinkOffsets::Depth => match (node_invert, offset) {
            (Some(inv), Some(off)) => Some(inv + off),
            (Some(inv), None) => Some(inv),
            _ => None,
        },
        LinkOffsets::Elevation => offset.or(node_invert),
    }
}

fn find_first_polyline_crossing(a: &[Point2D], b: &[Point2D]) -> Option<Point2D> {
    for wa in a.windows(2) {
        for wb in b.windows(2) {
            if let Some((pt, _, _)) = proper_segment_intersection(wa[0], wa[1], wb[0], wb[1]) {
                return Some(pt);
            }
        }
    }
    None
}

/// Helper to mark a node/link confirmed field with engineer origin.
pub fn confirm_f64_field(value: f64, sources: Vec<SourceRef>) -> SourcedField<f64> {
    SourcedField {
        value: FieldValue::Known { value },
        sources,
        origin: ValueOrigin::EngineerConfirmed,
        confirmed: true,
    }
}

fn check_node_sourced_f64(
    issues: &mut BoundedIssueCollector,
    next_id: &mut impl FnMut(&str) -> IssueId,
    node: &GraphNode,
    field: &SourcedField<f64>,
    rule_id: &str,
    label: &str,
    forbid_negative: bool,
) {
    match &field.value {
        FieldValue::Invalid { raw, reason } => {
            issues.push(GraphIssue {
                issue_id: next_id(rule_id),
                rule_id: rule_id.into(),
                severity: IssueSeverity::Red,
                object_uids: vec![node.uid.clone()],
                sources: field.sources.clone(),
                message: format!(
                    "节点 {} {label}无效（原文「{raw}」：{reason}），严禁默认置零或跳过",
                    node.engine_id
                ),
                proposed_repairs: Vec::new(),
                blocking: true,
                accepted_reason: None,
            });
        }
        FieldValue::Conflict { candidates } => {
            issues.push(GraphIssue {
                issue_id: next_id(rule_id),
                rule_id: rule_id.into(),
                severity: IssueSeverity::Red,
                object_uids: vec![node.uid.clone()],
                sources: field.sources.clone(),
                message: format!(
                    "节点 {} 多来源{label}冲突：{candidates:?}，严禁默认置零或跳过",
                    node.engine_id
                ),
                proposed_repairs: Vec::new(),
                blocking: true,
                accepted_reason: None,
            });
        }
        FieldValue::Known { value } if !value.is_finite() || (forbid_negative && *value < 0.0) => {
            issues.push(GraphIssue {
                issue_id: next_id(rule_id),
                rule_id: rule_id.into(),
                severity: IssueSeverity::Red,
                object_uids: vec![node.uid.clone()],
                sources: field.sources.clone(),
                message: format!("节点 {} {label}数值非法（{value}）", node.engine_id),
                proposed_repairs: Vec::new(),
                blocking: true,
                accepted_reason: None,
            });
        }
        _ => {}
    }
}

fn check_link_sourced_f64(
    issues: &mut BoundedIssueCollector,
    next_id: &mut impl FnMut(&str) -> IssueId,
    link: &GraphLink,
    field: &SourcedField<f64>,
    rule_id: &str,
    label: &str,
    require_positive: bool,
) {
    match &field.value {
        FieldValue::Invalid { raw, reason } => {
            issues.push(GraphIssue {
                issue_id: next_id(rule_id),
                rule_id: rule_id.into(),
                severity: IssueSeverity::Red,
                object_uids: vec![link.uid.clone()],
                sources: field.sources.clone(),
                message: format!(
                    "管段 {} {label}无效（原文「{raw}」：{reason}），严禁默认置零或回退默认值",
                    link.engine_id
                ),
                proposed_repairs: Vec::new(),
                blocking: true,
                accepted_reason: None,
            });
        }
        FieldValue::Conflict { candidates } => {
            issues.push(GraphIssue {
                issue_id: next_id(rule_id),
                rule_id: rule_id.into(),
                severity: IssueSeverity::Red,
                object_uids: vec![link.uid.clone()],
                sources: field.sources.clone(),
                message: format!(
                    "管段 {} 多来源{label}冲突：{candidates:?}，严禁回退默认值",
                    link.engine_id
                ),
                proposed_repairs: Vec::new(),
                blocking: true,
                accepted_reason: None,
            });
        }
        FieldValue::Known { value }
            if !value.is_finite() || (require_positive && *value <= 0.0) =>
        {
            issues.push(GraphIssue {
                issue_id: next_id(rule_id),
                rule_id: rule_id.into(),
                severity: IssueSeverity::Red,
                object_uids: vec![link.uid.clone()],
                sources: field.sources.clone(),
                message: format!("管段 {} {label}数值非法（{value}）", link.engine_id),
                proposed_repairs: Vec::new(),
                blocking: true,
                accepted_reason: None,
            });
        }
        _ => {}
    }
}

pub(crate) fn validate_section_spec(spec: &CrossSectionSpec) -> crate::Result<()> {
    if !spec.geom1_m.is_finite() || spec.geom1_m <= 0.0 {
        return Err("断面主尺寸 geom1_m 必须为正有限数".into());
    }
    match &spec.shape {
        Shape::Circular => Ok(()),
        Shape::RectClosed | Shape::RectOpen => {
            if !spec.geom2_m.is_some_and(|v| v.is_finite() && v > 0.0) {
                return Err("矩形断面必须提供有效的正宽度 geom2_m".into());
            }
            Ok(())
        }
        Shape::Trapezoidal => {
            if !spec.geom2_m.is_some_and(|v| v.is_finite() && v > 0.0) {
                return Err("梯形断面必须提供有效的正底宽 geom2_m".into());
            }
            if !spec.geom3.is_some_and(|v| v.is_finite() && v >= 0.0) {
                return Err("梯形断面必须提供有效的非负左边坡 geom3".into());
            }
            if !spec.geom4.is_some_and(|v| v.is_finite() && v >= 0.0) {
                return Err("梯形断面必须提供有效的非负右边坡 geom4".into());
            }
            Ok(())
        }
        other => Err(format!("断面类型 {other:?} 暂不支持完整几何参数导出")),
    }
}
