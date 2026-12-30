//! Object remapping, lineage tracking, and hard-constraint / standard-citation impact
//! analysis across re-imports and topological repairs.
//!
//! Core architectural redlines (`0D2-P0-12` .. `0D2-P0-14`):
//! - Never auto-inherit hard constraints or standard citations solely because an engine ID matches.
//! - Deleting, splitting, merging, replacing, or reusing an ID marks affected bindings as
//!   `PendingReview` / `TargetMissing` / `Invalidated` — NEVER silently lifting a hard constraint!

use crate::hydrograph::identity::{EngineElementId, ObjectUid, RemapId, canonical_json_hash};
use crate::hydrograph::raw::Point2D;
use crate::hydrograph::semantic::{
    CrossSectionSpec, FieldValue, ParsedDiameter, SemanticLinkKind, SemanticNodeKind,
};
use crate::hydrograph::source::SourceRef;
use crate::hydrograph::topology::{AdoptedLengthSource, GraphLink, GraphNode, TopologyGraph};
use crate::model::Shape;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum RemapKind {
    Unchanged,
    Renamed,
    GeometryChanged,
    Split,
    Merged,
    Deleted,
    Replaced,
    IdReused,
    Ambiguous,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ReviewStatus {
    AutoVerified,
    PendingReview,
    Confirmed,
    Rejected,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum BindingState {
    Active,
    PendingReview,
    Superseded,
    TargetMissing,
    Invalidated,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum DependencyKind {
    HardConstraint,
    StandardCitation,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ObjectRemap {
    pub remap_id: RemapId,
    pub old_uids: Vec<ObjectUid>,
    pub new_uids: Vec<ObjectUid>,
    #[serde(default)]
    pub old_engine_ids: Vec<EngineElementId>,
    #[serde(default)]
    pub new_engine_ids: Vec<EngineElementId>,
    pub kind: RemapKind,
    #[serde(default)]
    pub evidence: Vec<SourceRef>,
    pub review_status: ReviewStatus,
    pub note: String,
}

/// Lightweight fingerprint of an existing scenario's objects used to compute re-import remaps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BaselineObjectSummary {
    pub uid: ObjectUid,
    pub engine_id: EngineElementId,
    pub object_kind: String, // "node" or "link"
    pub centroid_xy: Option<Point2D>,
    pub length_m: Option<f64>,
    pub diameter_mm: Option<f64>,
}

/// Lightweight summary of an existing hard constraint or formal standard citation on a baseline scenario.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExistingDependencyRef {
    pub dependency_id: String,
    pub kind: DependencyKind,
    pub title: String,
    pub target_engine_ids: Vec<String>,
    pub target_uids: Vec<ObjectUid>,
}

/// Review item generated whenever a re-import or repair touches an existing hard constraint or citation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DependencyImpact {
    pub impact_id: String,
    pub dependency_id: String,
    pub kind: DependencyKind,
    pub title: String,
    pub remap_id: RemapId,
    pub remap_kind: RemapKind,
    pub affected_old_ids: Vec<String>,
    pub affected_new_ids: Vec<String>,
    pub affected_new_uids: Vec<ObjectUid>,
    pub binding_state: BindingState,
    pub blocking_commit: bool,
    pub review_note: String,
    #[serde(default)]
    pub reviewer_decision: Option<DependencyDecision>,
    #[serde(default)]
    pub semantic_fingerprint: String,
}

const PROPERTY_CONTEXT_PREFIX: &str = "\n[property-digest=";

/// Deterministically derives a content-addressed batch token from a serializable payload
/// (input graph state, actions, baseline/targets, lineage, etc.) so repeated previews/applies
/// over identical inputs produce identical remap IDs while distinct successive batches differ.
pub(crate) fn content_batch_token<T: Serialize>(payload: &T) -> String {
    let hash = canonical_json_hash(payload)
        .unwrap_or_else(|_| format!("blake3:{}", blake3::hash(b"invalid-batch-payload").to_hex()));
    let hex = hash.strip_prefix("blake3:").unwrap_or(&hash);
    hex.chars().take(32).collect()
}

#[derive(Debug, Serialize)]
struct LinkPropertyView<'a> {
    uid: &'a str,
    engine_id: &'a str,
    revision: u64,
    system_tag: Option<&'a str>,
    kind: &'a SemanticLinkKind,
    is_pressure_main: bool,
    from_node_uid: Option<&'a str>,
    to_node_uid: Option<&'a str>,
    vertices_digest: String,
    declared_length: &'a FieldValue<f64>,
    geometric_length_m: Option<f64>,
    adopted_length_m: Option<f64>,
    adopted_length_source: Option<AdoptedLengthSource>,
    diameter: &'a FieldValue<ParsedDiameter>,
    shape: &'a FieldValue<Shape>,
    section_spec: &'a FieldValue<CrossSectionSpec>,
    roughness: &'a FieldValue<f64>,
    in_offset: &'a FieldValue<f64>,
    out_offset: &'a FieldValue<f64>,
}

#[derive(Debug, Serialize)]
struct NodePropertyView<'a> {
    uid: &'a str,
    engine_id: &'a str,
    revision: u64,
    system_tag: Option<&'a str>,
    kind: &'a SemanticNodeKind,
    engineering_xy: Option<Point2D>,
    source_xy: Option<Point2D>,
    invert_or_elevation_m: &'a FieldValue<f64>,
    ground_elevation_m: &'a FieldValue<f64>,
    max_depth_m: &'a FieldValue<f64>,
    base_demand_lps: &'a FieldValue<f64>,
    total_head_m: &'a FieldValue<f64>,
    inflow_cms: &'a FieldValue<f64>,
}

#[derive(Serialize)]
struct PropertyContextPayload<'a> {
    before: &'a str,
    after: &'a str,
}

#[derive(Serialize)]
struct ReimportBatchIdentity<'a> {
    baseline: &'a [BaselineObjectSummary],
    new_graph: &'a TopologyGraph,
    repair_remaps: &'a [ObjectRemap],
    spatial_match_tol_m: f64,
}

fn vertices_digest(vertices: &[Point2D]) -> String {
    serde_json::to_vec(vertices)
        .map(|bytes| format!("blake3:{}", blake3::hash(&bytes).to_hex()))
        .unwrap_or_else(|_| {
            format!(
                "blake3:{}",
                blake3::hash(format!("{vertices:?}").as_bytes()).to_hex()
            )
        })
}

/// Canonical digest over every engineering property of a link, including endpoints, geometry,
/// diameter, lengths, section spec, roughness and object revision (`P0-F`).
pub(crate) fn link_property_digest(link: &GraphLink) -> String {
    let view = LinkPropertyView {
        uid: link.uid.as_str(),
        engine_id: link.engine_id.as_str(),
        revision: link.revision,
        system_tag: link.system_tag.as_deref(),
        kind: &link.kind,
        is_pressure_main: link.is_pressure_main,
        from_node_uid: link.from_node_uid.as_ref().map(ObjectUid::as_str),
        to_node_uid: link.to_node_uid.as_ref().map(ObjectUid::as_str),
        vertices_digest: vertices_digest(&link.vertices_m),
        declared_length: &link.declared_length_m.value,
        geometric_length_m: link.geometric_length_m,
        adopted_length_m: link.adopted_length_m,
        adopted_length_source: link.adopted_length_source,
        diameter: &link.diameter.value,
        shape: &link.shape.value,
        section_spec: &link.section_spec.value,
        roughness: &link.roughness.value,
        in_offset: &link.in_offset.value,
        out_offset: &link.out_offset.value,
    };
    canonical_json_hash(&view).unwrap_or_else(|_| {
        format!(
            "blake3:{}",
            blake3::hash(format!("{view:?}").as_bytes()).to_hex()
        )
    })
}

/// Canonical digest over every engineering property of a node and its object revision (`P0-F`).
pub(crate) fn node_property_digest(node: &GraphNode) -> String {
    let view = NodePropertyView {
        uid: node.uid.as_str(),
        engine_id: node.engine_id.as_str(),
        revision: node.revision,
        system_tag: node.system_tag.as_deref(),
        kind: &node.kind,
        engineering_xy: node.engineering_xy,
        source_xy: node.source_xy,
        invert_or_elevation_m: &node.invert_or_elevation_m.value,
        ground_elevation_m: &node.ground_elevation_m.value,
        max_depth_m: &node.max_depth_m.value,
        base_demand_lps: &node.base_demand_lps.value,
        total_head_m: &node.total_head_m.value,
        inflow_cms: &node.inflow_cms.value,
    };
    canonical_json_hash(&view).unwrap_or_else(|_| {
        format!(
            "blake3:{}",
            blake3::hash(format!("{view:?}").as_bytes()).to_hex()
        )
    })
}

pub(crate) fn baseline_property_digest(summary: &BaselineObjectSummary) -> String {
    canonical_json_hash(summary).unwrap_or_else(|_| {
        format!(
            "blake3:{}",
            blake3::hash(format!("{summary:?}").as_bytes()).to_hex()
        )
    })
}

/// Combines before/after engineering property digests into one review-fingerprint context.
pub(crate) fn combine_property_context(before: &str, after: &str) -> String {
    let payload = PropertyContextPayload { before, after };
    canonical_json_hash(&payload).unwrap_or_else(|_| {
        format!(
            "blake3:{}",
            blake3::hash(format!("{before}|{after}").as_bytes()).to_hex()
        )
    })
}

pub(crate) fn append_property_context(note: String, digest: &str) -> String {
    format!("{note}{PROPERTY_CONTEXT_PREFIX}{digest}]")
}

fn extract_property_context(note: &str) -> Option<&str> {
    let start = note.rfind(PROPERTY_CONTEXT_PREFIX)?;
    let rest = &note[start + PROPERTY_CONTEXT_PREFIX.len()..];
    let end = rest.find(']')?;
    Some(&rest[..end])
}

fn attach_reimport_property_context(
    base: String,
    old: &BaselineObjectSummary,
    new_summary: Option<&BaselineObjectSummary>,
    new_full_digest: Option<String>,
) -> String {
    let before = baseline_property_digest(old);
    let after = new_full_digest.unwrap_or_else(|| {
        new_summary
            .map(baseline_property_digest)
            .unwrap_or_else(|| "blake3:absent".to_owned())
    });
    let context = combine_property_context(&before, &after);
    append_property_context(base, &context)
}

#[derive(Serialize)]
struct DependencyImpactFingerprintPayload<'a> {
    dependency_id: &'a str,
    kind: DependencyKind,
    remap_kind: RemapKind,
    old_uids: Vec<&'a str>,
    new_uids: Vec<&'a str>,
    old_engine_ids: Vec<&'a str>,
    new_engine_ids: Vec<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    property_context: Option<&'a str>,
}

struct DependencyImpactFingerprintInput<'a> {
    dependency_id: &'a str,
    kind: DependencyKind,
    remap_kind: RemapKind,
    old_uids: &'a [ObjectUid],
    new_uids: &'a [ObjectUid],
    old_engine_ids: &'a [String],
    new_engine_ids: &'a [String],
    property_context: Option<&'a str>,
}

fn compute_dependency_impact_fingerprint_inner(
    input: DependencyImpactFingerprintInput<'_>,
) -> String {
    let mut s_old_uids: Vec<&str> = input.old_uids.iter().map(ObjectUid::as_str).collect();
    s_old_uids.sort_unstable();
    let mut s_new_uids: Vec<&str> = input.new_uids.iter().map(ObjectUid::as_str).collect();
    s_new_uids.sort_unstable();
    let mut s_old_ids: Vec<&str> = input.old_engine_ids.iter().map(String::as_str).collect();
    s_old_ids.sort_unstable();
    let mut s_new_ids: Vec<&str> = input.new_engine_ids.iter().map(String::as_str).collect();
    s_new_ids.sort_unstable();

    let payload = DependencyImpactFingerprintPayload {
        dependency_id: input.dependency_id,
        kind: input.kind,
        remap_kind: input.remap_kind,
        old_uids: s_old_uids,
        new_uids: s_new_uids,
        old_engine_ids: s_old_ids,
        new_engine_ids: s_new_ids,
        property_context: input.property_context,
    };
    canonical_json_hash(&payload).unwrap_or_else(|_| {
        format!(
            "blake3:{}",
            blake3::hash(input.dependency_id.as_bytes()).to_hex()
        )
    })
}

/// Deterministically computes a semantic fingerprint over full dependency identity, remap kind,
/// sorted old/new persistent UIDs, and sorted old/new engine IDs so review decisions can never
/// be erroneously inherited across distinct constraints or object versions.
#[must_use]
pub fn compute_dependency_impact_fingerprint(
    dependency_id: &str,
    kind: DependencyKind,
    remap_kind: RemapKind,
    old_uids: &[ObjectUid],
    new_uids: &[ObjectUid],
    old_engine_ids: &[String],
    new_engine_ids: &[String],
) -> String {
    compute_dependency_impact_fingerprint_inner(DependencyImpactFingerprintInput {
        dependency_id,
        kind,
        remap_kind,
        old_uids,
        new_uids,
        old_engine_ids,
        new_engine_ids,
        property_context: None,
    })
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum DependencyDecision {
    CarryForwardToNewTargets,
    CreateSupersededConstraint,
    MarkTargetMissingAndRequireAdminRevoke,
    MarkCitationNeedsRecheck,
}

/// Compares a baseline scenario's objects against a new cleaned [`TopologyGraph`] (plus any
/// intra-session repair remaps), strictly refusing to equate two unrelated objects that merely
/// share an `EngineElementId` (`RemapKind::IdReused`).
#[must_use]
pub fn compute_reimport_remaps(
    baseline: &[BaselineObjectSummary],
    new_graph: &TopologyGraph,
    repair_remaps: &[ObjectRemap],
    spatial_match_tol_m: f64,
) -> Vec<ObjectRemap> {
    let mut remaps: Vec<ObjectRemap> = repair_remaps.to_vec();
    if baseline.is_empty() {
        return remaps;
    }
    let batch_token = content_batch_token(&ReimportBatchIdentity {
        baseline,
        new_graph,
        repair_remaps,
        spatial_match_tol_m,
    });

    let mut new_objects: Vec<BaselineObjectSummary> = Vec::new();
    let mut new_link_by_uid: BTreeMap<&str, &GraphLink> = BTreeMap::new();
    let mut new_node_by_uid: BTreeMap<&str, &GraphNode> = BTreeMap::new();
    for n in &new_graph.nodes {
        if n.excluded {
            continue;
        }
        new_node_by_uid.insert(n.uid.as_str(), n);
        new_objects.push(BaselineObjectSummary {
            uid: n.uid.clone(),
            engine_id: n.engine_id.clone(),
            object_kind: "node".into(),
            centroid_xy: n.engineering_xy,
            length_m: None,
            diameter_mm: None,
        });
    }
    for l in &new_graph.links {
        if l.excluded {
            continue;
        }
        new_link_by_uid.insert(l.uid.as_str(), l);
        let centroid = centroid_of(&l.vertices_m);
        let diam = l.diameter.value.known().and_then(|d| {
            d.inner_diameter_mm
                .or(d.nominal_dn_mm.map(f64::from))
                .or(d.outer_diameter_mm)
        });
        new_objects.push(BaselineObjectSummary {
            uid: l.uid.clone(),
            engine_id: l.engine_id.clone(),
            object_kind: "link".into(),
            centroid_xy: centroid,
            length_m: l.adopted_length_m,
            diameter_mm: diam,
        });
    }

    let full_digest_for = |uid: &ObjectUid, object_kind: &str| -> Option<String> {
        match object_kind {
            "link" => new_link_by_uid
                .get(uid.as_str())
                .map(|l| link_property_digest(l)),
            "node" => new_node_by_uid
                .get(uid.as_str())
                .map(|n| node_property_digest(n)),
            _ => None,
        }
    };

    let mut new_by_uid: BTreeMap<&str, &BaselineObjectSummary> = BTreeMap::new();
    let mut new_by_kind_and_id: BTreeMap<(&str, String), Vec<&BaselineObjectSummary>> =
        BTreeMap::new();
    for obj in &new_objects {
        new_by_uid.insert(obj.uid.as_str(), obj);
        new_by_kind_and_id
            .entry((
                obj.object_kind.as_str(),
                obj.engine_id.as_str().to_ascii_uppercase(),
            ))
            .or_default()
            .push(obj);
    }

    let mut seq = (remaps.len() as u64) + 1;
    let tol = spatial_match_tol_m.max(1.0);

    for old in baseline {
        // Skip objects already covered by an explicit intra-session Split/Merge/Delete remap.
        if repair_remaps
            .iter()
            .any(|r| r.old_uids.contains(&old.uid) || r.old_engine_ids.contains(&old.engine_id))
        {
            continue;
        }

        // Case 1: Exact same persistent ObjectUid survived
        if let Some(matched) = new_by_uid.get(old.uid.as_str()) {
            let geom_changed = has_significant_change(old, matched);
            let renamed = !old
                .engine_id
                .as_str()
                .eq_ignore_ascii_case(matched.engine_id.as_str());
            let (kind, status, note) = if geom_changed {
                let base = format!(
                    "对象 {} 几何或关键管径/管长/断面/端点已变化，受影响约束需复核",
                    old.engine_id
                );
                let full_digest = full_digest_for(&matched.uid, &matched.object_kind);
                (
                    RemapKind::GeometryChanged,
                    ReviewStatus::PendingReview,
                    attach_reimport_property_context(base, old, Some(*matched), full_digest),
                )
            } else if renamed {
                (
                    RemapKind::Renamed,
                    ReviewStatus::Confirmed,
                    format!("对象重命名：{} → {}", old.engine_id, matched.engine_id),
                )
            } else {
                (
                    RemapKind::Unchanged,
                    ReviewStatus::AutoVerified,
                    format!("对象 {} 身份与语义一致", old.engine_id),
                )
            };
            remaps.push(ObjectRemap {
                remap_id: RemapId::new(format!("reimport-{batch_token}-{seq:04}")),
                old_uids: vec![old.uid.clone()],
                new_uids: vec![matched.uid.clone()],
                old_engine_ids: vec![old.engine_id.clone()],
                new_engine_ids: vec![matched.engine_id.clone()],
                kind,
                evidence: Vec::new(),
                review_status: status,
                note,
            });
            seq += 1;
            continue;
        }

        // Case 2: Same engine_id appears in new graph with a DIFFERENT ObjectUid -> verify spatial & semantic consistency!
        // NEVER auto-inherit solely because engine_id is identical!
        let key = (
            old.object_kind.as_str(),
            old.engine_id.as_str().to_ascii_uppercase(),
        );
        if let Some(candidates) = new_by_kind_and_id.get(&key) {
            if candidates.len() > 1 {
                remaps.push(ObjectRemap {
                    remap_id: RemapId::new(format!("reimport-{batch_token}-{seq:04}")),
                    old_uids: vec![old.uid.clone()],
                    new_uids: candidates.iter().map(|c| c.uid.clone()).collect(),
                    old_engine_ids: vec![old.engine_id.clone()],
                    new_engine_ids: candidates.iter().map(|c| c.engine_id.clone()).collect(),
                    kind: RemapKind::Ambiguous,
                    evidence: Vec::new(),
                    review_status: ReviewStatus::PendingReview,
                    note: format!(
                        "新底图中存在多个同名对象 {}，无法唯一匹配，严禁自动继承",
                        old.engine_id
                    ),
                });
                seq += 1;
                continue;
            }
            let cand = candidates[0];
            let spatially_far = match (old.centroid_xy, cand.centroid_xy) {
                (Some(a), Some(b)) => (a.x - b.x).hypot(a.y - b.y) > tol * 5.0,
                _ => true,
            };
            let diam_far = match (old.diameter_mm, cand.diameter_mm) {
                (Some(a), Some(b)) => (a - b).abs() > (a * 0.25).max(50.0),
                _ => false,
            };
            let full_digest = full_digest_for(&cand.uid, &cand.object_kind);
            if spatially_far || diam_far {
                // Explicitly classify as IdReused — forbidden to auto-inherit constraints/citations!
                let base = format!(
                    "检测到同名 ID 重用（{}）：新对象与原对象空间位置或管径差异过大，严禁按同名 ID 自动继承原硬约束与规范引用",
                    old.engine_id
                );
                remaps.push(ObjectRemap {
                    remap_id: RemapId::new(format!("reimport-{batch_token}-{seq:04}")),
                    old_uids: vec![old.uid.clone()],
                    new_uids: vec![cand.uid.clone()],
                    old_engine_ids: vec![old.engine_id.clone()],
                    new_engine_ids: vec![cand.engine_id.clone()],
                    kind: RemapKind::IdReused,
                    evidence: Vec::new(),
                    review_status: ReviewStatus::PendingReview,
                    note: attach_reimport_property_context(base, old, Some(cand), full_digest),
                });
            } else {
                // Even if close, because UID changed across re-import, require explicit confirmation
                // when geometry/attributes shifted, or mark GeometryChanged/PendingReview.
                let changed = has_significant_change(old, cand);
                let base = format!(
                    "重导入来源更换导致对象 {} UID 变化，须经工程师复核确认延续或替代既有约束",
                    old.engine_id
                );
                remaps.push(ObjectRemap {
                    remap_id: RemapId::new(format!("reimport-{batch_token}-{seq:04}")),
                    old_uids: vec![old.uid.clone()],
                    new_uids: vec![cand.uid.clone()],
                    old_engine_ids: vec![old.engine_id.clone()],
                    new_engine_ids: vec![cand.engine_id.clone()],
                    kind: if changed {
                        RemapKind::GeometryChanged
                    } else {
                        RemapKind::Replaced
                    },
                    evidence: Vec::new(),
                    review_status: ReviewStatus::PendingReview,
                    note: attach_reimport_property_context(base, old, Some(cand), full_digest),
                });
            }
            seq += 1;
            continue;
        }

        // Case 3: Old object disappeared completely -> Deleted (NEVER silently lift constraints!)
        remaps.push(ObjectRemap {
            remap_id: RemapId::new(format!("reimport-{batch_token}-{seq:04}")),
            old_uids: vec![old.uid.clone()],
            new_uids: Vec::new(),
            old_engine_ids: vec![old.engine_id.clone()],
            new_engine_ids: Vec::new(),
            kind: RemapKind::Deleted,
            evidence: Vec::new(),
            review_status: ReviewStatus::PendingReview,
            note: format!(
                "原对象 {} 在新底图中已消失，关联硬约束标记为 TargetMissing（严禁借删除对象绕过硬约束）",
                old.engine_id
            ),
        });
        seq += 1;
    }

    remaps
}

/// Evaluates hard-constraint and standard-citation impacts from `remaps`.
/// Any unresolved `HardConstraint` impact on Split / Merged / Deleted / Replaced / IdReused /
/// Ambiguous / GeometryChanged sets `blocking_commit = true`.
#[must_use]
pub fn evaluate_dependency_impacts(
    dependencies: &[ExistingDependencyRef],
    remaps: &[ObjectRemap],
) -> Vec<DependencyImpact> {
    let mut impacts = Vec::new();
    let mut seq = 1u64;

    for dep in dependencies {
        for remap in remaps {
            if remap.kind == RemapKind::Unchanged {
                continue;
            }
            let hits_uid = !dep.target_uids.is_empty()
                && dep.target_uids.iter().any(|u| remap.old_uids.contains(u));
            let hits_id = dep.target_engine_ids.iter().any(|id| {
                remap
                    .old_engine_ids
                    .iter()
                    .any(|oid| oid.as_str().eq_ignore_ascii_case(id))
            });
            if !hits_uid && !hits_id {
                continue;
            }
            let (state, blocking, note) = match (dep.kind, remap.kind) {
                (DependencyKind::HardConstraint, RemapKind::Renamed) => (
                    BindingState::Active,
                    false,
                    "对象仅单纯重命名，记录旧新映射并延续约束".into(),
                ),
                (DependencyKind::HardConstraint, RemapKind::Deleted) => (
                    BindingState::TargetMissing,
                    true,
                    "约束目标已删除（TargetMissing）：严禁自动解除硬约束，须具管理权限工程师确认处理或显式撤销".into(),
                ),
                (DependencyKind::HardConstraint, RemapKind::IdReused) => (
                    BindingState::Invalidated,
                    true,
                    "检测到同名 ID 重用（IdReused）：禁止自动继承至新对象，须人工确认新旧约束归属".into(),
                ),
                (DependencyKind::HardConstraint, _) => (
                    BindingState::PendingReview,
                    true,
                    format!(
                        "对象发生 {:?} 变更，受影响硬约束进入 PendingReview，人工确认前阻断正式提交",
                        remap.kind
                    ),
                ),
                (DependencyKind::StandardCitation, RemapKind::IdReused | RemapKind::Deleted) => (
                    BindingState::Invalidated,
                    false,
                    "原规范引用已失效（Invalidated），不得继续作为新工况正式引文，历史报告快照不受影响".into(),
                ),
                (DependencyKind::StandardCitation, _) => (
                    BindingState::PendingReview,
                    false,
                    format!(
                        "关联对象发生 {:?}，对应规范引用标记为 PendingReview，须复核后方可进入正式报告",
                        remap.kind
                    ),
                ),
            };
            let affected_old_ids: Vec<String> = remap
                .old_engine_ids
                .iter()
                .map(|e| e.as_str().to_owned())
                .collect();
            let affected_new_ids: Vec<String> = remap
                .new_engine_ids
                .iter()
                .map(|e| e.as_str().to_owned())
                .collect();
            let property_context = extract_property_context(&remap.note);
            let semantic_fingerprint =
                compute_dependency_impact_fingerprint_inner(DependencyImpactFingerprintInput {
                    dependency_id: &dep.dependency_id,
                    kind: dep.kind,
                    remap_kind: remap.kind,
                    old_uids: &remap.old_uids,
                    new_uids: &remap.new_uids,
                    old_engine_ids: &affected_old_ids,
                    new_engine_ids: &affected_new_ids,
                    property_context,
                });
            impacts.push(DependencyImpact {
                impact_id: format!("impact-{seq:04}"),
                dependency_id: dep.dependency_id.clone(),
                kind: dep.kind,
                title: dep.title.clone(),
                remap_id: remap.remap_id.clone(),
                remap_kind: remap.kind,
                affected_old_ids,
                affected_new_ids,
                affected_new_uids: remap.new_uids.clone(),
                binding_state: state,
                blocking_commit: blocking,
                review_note: note,
                reviewer_decision: None,
                semantic_fingerprint,
            });
            seq += 1;
        }
    }
    impacts
}

fn has_significant_change(old: &BaselineObjectSummary, new_obj: &BaselineObjectSummary) -> bool {
    const EPS: f64 = 1e-6;
    match (old.centroid_xy, new_obj.centroid_xy) {
        (Some(a), Some(b)) => {
            if (a.x - b.x).abs() > EPS || (a.y - b.y).abs() > EPS {
                return true;
            }
        }
        (None, None) => {}
        _ => return true,
    }
    match (old.length_m, new_obj.length_m) {
        (Some(la), Some(lb)) => {
            if (la - lb).abs() > EPS {
                return true;
            }
        }
        (None, None) => {}
        _ => return true,
    }
    match (old.diameter_mm, new_obj.diameter_mm) {
        (Some(da), Some(db)) => {
            if (da - db).abs() > EPS {
                return true;
            }
        }
        (None, None) => {}
        _ => return true,
    }
    false
}

fn centroid_of(pts: &[Point2D]) -> Option<Point2D> {
    if pts.is_empty() {
        return None;
    }
    let n = pts.len() as f64;
    let sx: f64 = pts.iter().map(|p| p.x).sum();
    let sy: f64 = pts.iter().map(|p| p.y).sum();
    Some(Point2D {
        x: sx / n,
        y: sy / n,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hydrograph::semantic::{
        CrossSectionSpec, DiameterConvention, ParsedDiameter, SemanticLinkKind, SourcedField,
        ValueOrigin,
    };
    use crate::hydrograph::topology::{
        AdoptedLengthSource, FlowDirectionBasis, GraphLink, TopologyGraph,
    };
    use crate::model::Shape;

    fn graph_with_link(diameter_mm: f64, length_m: f64, y_end: f64) -> TopologyGraph {
        let link = GraphLink {
            uid: ObjectUid::new("uid-P1"),
            engine_id: EngineElementId::new("P1"),
            kind: SemanticLinkKind::Pipe,
            system_tag: Some("water".into()),
            is_pressure_main: true,
            from_node_uid: None,
            to_node_uid: None,
            vertices_m: vec![Point2D { x: 0.0, y: 0.0 }, Point2D { x: 100.0, y: y_end }],
            raw_z_start_m: None,
            raw_z_end_m: None,
            declared_length_m: SourcedField::missing(),
            geometric_length_m: Some(100.0),
            adopted_length_m: Some(length_m),
            adopted_length_source: Some(AdoptedLengthSource::GeometryComputed),
            direction_basis: FlowDirectionBasis::PressureBidirectional,
            diameter: SourcedField {
                value: FieldValue::Known {
                    value: ParsedDiameter {
                        raw_text: format!("内径{diameter_mm}"),
                        convention: DiameterConvention::InnerBore,
                        nominal_dn_mm: None,
                        outer_diameter_mm: None,
                        wall_thickness_mm: None,
                        inner_diameter_mm: Some(diameter_mm),
                        material_hint: None,
                        spec_series: None,
                        requires_confirmation: false,
                        note: String::new(),
                    },
                },
                sources: Vec::new(),
                origin: ValueOrigin::EngineerConfirmed,
                confirmed: true,
            },
            shape: SourcedField {
                value: FieldValue::Known {
                    value: Shape::Circular,
                },
                sources: Vec::new(),
                origin: ValueOrigin::EngineerConfirmed,
                confirmed: true,
            },
            section_spec: SourcedField::<CrossSectionSpec>::missing(),
            roughness: SourcedField::missing(),
            in_offset: SourcedField::missing(),
            out_offset: SourcedField::missing(),
            source_entities: Vec::new(),
            sources: Vec::new(),
            revision: 1,
            confirmed: true,
            excluded: false,
        };
        TopologyGraph {
            links: vec![link],
            ..TopologyGraph::default()
        }
    }

    fn baseline_link() -> BaselineObjectSummary {
        BaselineObjectSummary {
            uid: ObjectUid::new("uid-P1"),
            engine_id: EngineElementId::new("P1"),
            object_kind: "link".into(),
            centroid_xy: Some(Point2D { x: 50.0, y: 0.0 }),
            length_m: Some(100.0),
            diameter_mm: Some(300.0),
        }
    }

    fn dep_p1() -> ExistingDependencyRef {
        ExistingDependencyRef {
            dependency_id: "c-p1".into(),
            kind: DependencyKind::HardConstraint,
            title: "P1 禁止改径".into(),
            target_engine_ids: vec!["P1".into()],
            target_uids: vec![ObjectUid::new("uid-P1")],
        }
    }

    #[test]
    fn p0_f_same_uid_property_changes_change_fingerprint_and_block() {
        let baseline = vec![baseline_link()];
        let graph_400 = graph_with_link(400.0, 100.0, 0.0);
        let remaps_400 = compute_reimport_remaps(&baseline, &graph_400, &[], 2.0);
        assert_eq!(remaps_400.len(), 1);
        assert_eq!(remaps_400[0].kind, RemapKind::GeometryChanged);
        let impacts_400 = evaluate_dependency_impacts(&[dep_p1()], &remaps_400);
        assert_eq!(impacts_400.len(), 1);
        assert!(impacts_400[0].blocking_commit);

        let graph_500 = graph_with_link(500.0, 100.0, 0.0);
        let remaps_500 = compute_reimport_remaps(&baseline, &graph_500, &[], 2.0);
        assert_eq!(remaps_500[0].kind, RemapKind::GeometryChanged);
        let impacts_500 = evaluate_dependency_impacts(&[dep_p1()], &remaps_500);
        assert_ne!(
            impacts_400[0].semantic_fingerprint, impacts_500[0].semantic_fingerprint,
            "300→400 and 300→500 must not share a review fingerprint"
        );

        let graph_len = graph_with_link(300.0, 100.5, 0.0);
        let remaps_len = compute_reimport_remaps(&baseline, &graph_len, &[], 2.0);
        assert_eq!(remaps_len[0].kind, RemapKind::GeometryChanged);
        let impacts_len = evaluate_dependency_impacts(&[dep_p1()], &remaps_len);
        assert_ne!(
            impacts_400[0].semantic_fingerprint,
            impacts_len[0].semantic_fingerprint
        );

        let graph_geom = graph_with_link(300.0, 100.0, 0.05);
        let remaps_geom = compute_reimport_remaps(&baseline, &graph_geom, &[], 2.0);
        assert_eq!(remaps_geom[0].kind, RemapKind::GeometryChanged);
        let impacts_geom = evaluate_dependency_impacts(&[dep_p1()], &remaps_geom);
        assert_ne!(
            impacts_len[0].semantic_fingerprint,
            impacts_geom[0].semantic_fingerprint
        );
    }

    #[test]
    fn p0_a_reimport_remap_ids_are_deterministic_and_unique_across_distinct_batches() {
        let baseline = vec![baseline_link()];
        let graph_400 = graph_with_link(400.0, 100.0, 0.0);
        let r1 = compute_reimport_remaps(&baseline, &graph_400, &[], 2.0);
        let r1_repeat = compute_reimport_remaps(&baseline, &graph_400, &[], 2.0);
        assert_eq!(r1.len(), 1);
        assert_eq!(r1_repeat.len(), 1);
        assert_eq!(
            r1[0].remap_id, r1_repeat[0].remap_id,
            "identical reimport inputs must yield deterministic remap_id"
        );

        // Consecutive reimport over a genuinely different target graph state (diameter 500 vs 400)
        // must receive a different remap_id and keep impact bindings aligned with its own batch.
        let graph_500 = graph_with_link(500.0, 100.0, 0.0);
        let r2 = compute_reimport_remaps(&baseline, &graph_500, &[], 2.0);
        assert_eq!(r2.len(), 1);
        assert_eq!(r2[0].kind, RemapKind::GeometryChanged);
        assert_ne!(r1[0].remap_id, r2[0].remap_id);

        let impacts1 = evaluate_dependency_impacts(&[dep_p1()], &r1);
        let impacts2 = evaluate_dependency_impacts(&[dep_p1()], &r2);
        assert_eq!(impacts1.len(), 1);
        assert_eq!(impacts2.len(), 1);
        assert_eq!(impacts1[0].remap_id, r1[0].remap_id);
        assert_eq!(impacts2[0].remap_id, r2[0].remap_id);
        assert_eq!(impacts1[0].affected_new_uids, r1[0].new_uids);
        assert_eq!(impacts2[0].affected_new_uids, r2[0].new_uids);
    }
}
