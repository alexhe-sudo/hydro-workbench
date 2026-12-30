//! Typed semi-automatic repair actions, preview diffing, and non-chaining snap execution
//! for HydroGraph IR.
//!
//! Guarantees:
//! - Never modifies Layer 1 (`RawLayer`).
//! - Never blindly merges multiple candidate nodes by distance or chains snaps across tolerance.
//! - Split / Merge / Reverse / Rename maintain full endpoint, offset, and `ObjectRemap` lineage.

use crate::Result;
use crate::catalog::PipeCatalog;
use crate::hydrograph::crs::CrsDefinition;
use crate::hydrograph::diagnostics::DiagnosticsCounts;
use crate::hydrograph::identity::{
    EngineElementId, ObjectUid, RemapId, SourceEntityId, derive_object_uid,
};
use crate::hydrograph::lineage::{
    ObjectRemap, RemapKind, ReviewStatus, append_property_context, combine_property_context,
    content_batch_token, link_property_digest, node_property_digest,
};
use crate::hydrograph::semantic::{
    FieldValue, ImportMappingConfig, LayerRole, SemanticLabel, SemanticLayer, SourcedField,
    ValueOrigin, parse_diameter_text,
};
use crate::hydrograph::spatial::{point_to_polyline_distance, polyline_length_m};
use crate::hydrograph::topology::{
    AdoptedLengthSource, FlowDirectionBasis, GraphLink, TopologyGraph, run_diagnostics,
    systems_compatible,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum RepairAction {
    AssignLayer {
        layer_name: String,
        role: LayerRole,
        system_tag: Option<String>,
    },
    BindLabel {
        label_raw_id: SourceEntityId,
        target_uid: ObjectUid,
    },
    SetField {
        target_uid: ObjectUid,
        field: String,
        value: String,
    },
    SnapEndpoint {
        link_uid: ObjectUid,
        is_start: bool,
        target_node_uid: ObjectUid,
        distance_m: f64,
    },
    SplitLink {
        link_uid: ObjectUid,
        split_node_uid: ObjectUid,
        new_first_id: EngineElementId,
        new_second_id: EngineElementId,
    },
    MergeNodes {
        keep_uid: ObjectUid,
        merge_uids: Vec<ObjectUid>,
    },
    ReverseLink {
        link_uid: ObjectUid,
    },
    RenameObject {
        target_uid: ObjectUid,
        new_engine_id: EngineElementId,
    },
    ExcludeEntity {
        target_uid: ObjectUid,
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RepairPreview {
    pub action_count: usize,
    pub before_counts: DiagnosticsCounts,
    pub after_counts: DiagnosticsCounts,
    pub resolved_issue_ids: Vec<String>,
    pub new_issue_ids: Vec<String>,
    pub remaps: Vec<ObjectRemap>,
    pub summary_lines: Vec<String>,
}

#[derive(Serialize)]
struct RepairBatchIdentity<'a> {
    graph: &'a TopologyGraph,
    semantic_labels: &'a [SemanticLabel],
    mapping: &'a ImportMappingConfig,
    crs: &'a CrsDefinition,
    actions: &'a [RepairAction],
}

/// Applies a batch of typed [`RepairAction`]s to a cloned [`TopologyGraph`] atomically,
/// returning `(next_graph, next_semantic, next_mapping, preview)`.
///
/// Prevents chained cross-tolerance merges within a batch by rejecting attempts to merge a node
/// that was already absorbed or snapped by a previous action in the same batch.
pub fn preview_and_apply_repairs(
    graph: &TopologyGraph,
    semantic: &SemanticLayer,
    mapping: &ImportMappingConfig,
    crs: &CrsDefinition,
    catalog: &PipeCatalog,
    actions: &[RepairAction],
) -> Result<(
    TopologyGraph,
    SemanticLayer,
    ImportMappingConfig,
    RepairPreview,
)> {
    let before_counts = graph.counts.clone();
    let before_ids: BTreeSet<String> = graph
        .issues
        .iter()
        .map(|i| format!("{}:{:?}:{}", i.rule_id, i.object_uids, i.message))
        .collect();

    let mut next_graph = graph.clone();
    let mut next_semantic = semantic.clone();
    let mut next_mapping = mapping.clone();
    let mut remaps: Vec<ObjectRemap> = Vec::new();
    let mut summary_lines: Vec<String> = Vec::new();
    let mut absorbed_nodes: BTreeSet<String> = BTreeSet::new();
    let mut remap_seq = 1u64;
    let batch_token = content_batch_token(&RepairBatchIdentity {
        graph,
        semantic_labels: &semantic.labels,
        mapping,
        crs,
        actions,
    });

    for action in actions {
        match action {
            RepairAction::AssignLayer {
                layer_name,
                role,
                system_tag,
            } => {
                if let Some(existing) = next_mapping
                    .layers
                    .iter_mut()
                    .find(|l| l.layer_name == *layer_name)
                {
                    existing.role = *role;
                    existing.system_tag.clone_from(system_tag);
                } else {
                    next_mapping
                        .layers
                        .push(crate::hydrograph::semantic::LayerMappingRule {
                            layer_name: layer_name.clone(),
                            role: *role,
                            system_tag: system_tag.clone(),
                            default_material: None,
                        });
                }
                next_semantic.unmapped_layers.retain(|l| l != layer_name);
                summary_lines.push(format!("图层「{layer_name}」已映射为 {role:?}"));
            }
            RepairAction::BindLabel {
                label_raw_id,
                target_uid,
            } => {
                let lbl = next_semantic
                    .labels
                    .iter_mut()
                    .find(|l| l.raw_id == *label_raw_id)
                    .ok_or_else(|| format!("未找到文字标注 {label_raw_id}"))?;
                let link = next_graph
                    .links
                    .iter_mut()
                    .find(|l| l.uid == *target_uid && !l.excluded)
                    .ok_or_else(|| format!("未找到目标管段 {target_uid}"))?;
                let before_digest = link_property_digest(link);
                lbl.bound_target_uid = Some(target_uid.clone());
                if let Some(pd) = parse_diameter_text(&lbl.text, catalog) {
                    link.diameter = SourcedField {
                        value: FieldValue::Known { value: pd },
                        sources: vec![lbl.source.clone()],
                        origin: ValueOrigin::EngineerConfirmed,
                        confirmed: true,
                    };
                }
                link.revision += 1;
                let after_digest = link_property_digest(link);
                let engine_id = link.engine_id.clone();
                let sources = link.sources.clone();
                if before_digest != after_digest {
                    let property_context = combine_property_context(&before_digest, &after_digest);
                    remaps.push(ObjectRemap {
                        remap_id: remap_id_for_batch(&batch_token, remap_seq),
                        old_uids: vec![target_uid.clone()],
                        new_uids: vec![target_uid.clone()],
                        old_engine_ids: vec![engine_id.clone()],
                        new_engine_ids: vec![engine_id.clone()],
                        kind: RemapKind::GeometryChanged,
                        evidence: sources,
                        review_status: ReviewStatus::PendingReview,
                        note: append_property_context(
                            format!("标注绑定更新了管段 {engine_id} 的工程属性，须复核既有约束"),
                            &property_context,
                        ),
                    });
                    remap_seq += 1;
                }
                summary_lines.push(format!(
                    "标注「{}」已人工绑定至管段 {}",
                    lbl.text, link.engine_id
                ));
            }
            RepairAction::SetField {
                target_uid,
                field,
                value,
            } => {
                if let Some(node) = next_graph.nodes.iter_mut().find(|n| n.uid == *target_uid) {
                    let v: f64 = value
                        .trim()
                        .parse()
                        .map_err(|_| format!("节点字段 {field} 值 {value:?} 不是有效数字"))?;
                    if !v.is_finite() {
                        return Err(format!("节点字段 {field} 必须为有限数值"));
                    }
                    let before_digest = node_property_digest(node);
                    let sf = SourcedField {
                        value: FieldValue::Known { value: v },
                        sources: node.sources.clone(),
                        origin: ValueOrigin::EngineerConfirmed,
                        confirmed: true,
                    };
                    match field.as_str() {
                        "invert_or_elevation_m" | "elevation" | "invert" => {
                            node.invert_or_elevation_m = sf
                        }
                        "ground_elevation_m" | "ground" => node.ground_elevation_m = sf,
                        "max_depth_m" | "max_depth" => node.max_depth_m = sf,
                        "base_demand_lps" | "demand" => node.base_demand_lps = sf,
                        "total_head_m" | "head" => node.total_head_m = sf,
                        "inflow_cms" | "inflow" => node.inflow_cms = sf,
                        other => return Err(format!("不支持的节点字段 {other}")),
                    }
                    node.revision += 1;
                    node.confirmed = true;
                    let after_digest = node_property_digest(node);
                    let property_context = combine_property_context(&before_digest, &after_digest);
                    remaps.push(ObjectRemap {
                        remap_id: remap_id_for_batch(&batch_token, remap_seq),
                        old_uids: vec![target_uid.clone()],
                        new_uids: vec![target_uid.clone()],
                        old_engine_ids: vec![node.engine_id.clone()],
                        new_engine_ids: vec![node.engine_id.clone()],
                        kind: RemapKind::GeometryChanged,
                        evidence: node.sources.clone(),
                        review_status: ReviewStatus::PendingReview,
                        note: append_property_context(
                            format!(
                                "节点 {} 字段 {field} 已由人工确认更新，须复核既有约束",
                                node.engine_id
                            ),
                            &property_context,
                        ),
                    });
                    remap_seq += 1;
                    summary_lines.push(format!(
                        "节点 {} 字段 {field} 已确认更新为 {v}",
                        node.engine_id
                    ));
                } else if let Some(link) =
                    next_graph.links.iter_mut().find(|l| l.uid == *target_uid)
                {
                    let before_digest = link_property_digest(link);
                    match field.as_str() {
                        "diameter" | "diameter_mm" => {
                            let mut parsed = parse_diameter_text(value, catalog)
                                .ok_or_else(|| format!("无法解析管径 {value:?}"))?;
                            if parsed.inner_diameter_mm.is_none() {
                                parsed.inner_diameter_mm = parsed.nominal_dn_mm.map(f64::from);
                            }
                            parsed.requires_confirmation = false;
                            link.diameter = SourcedField {
                                value: FieldValue::Known { value: parsed },
                                sources: link.sources.clone(),
                                origin: ValueOrigin::EngineerConfirmed,
                                confirmed: true,
                            };
                        }
                        "length" | "length_m" => {
                            let v: f64 = value
                                .trim()
                                .parse()
                                .map_err(|_| format!("管长 {value:?} 无效"))?;
                            if !v.is_finite() || v <= 0.0 {
                                return Err("管长必须为正有限数".into());
                            }
                            link.declared_length_m = SourcedField {
                                value: FieldValue::Known { value: v },
                                sources: link.sources.clone(),
                                origin: ValueOrigin::EngineerConfirmed,
                                confirmed: true,
                            };
                            link.adopted_length_m = Some(v);
                            link.adopted_length_source =
                                Some(AdoptedLengthSource::EngineerConfirmed);
                        }
                        "roughness" => {
                            let v: f64 = value
                                .trim()
                                .parse()
                                .map_err(|_| format!("糙率 {value:?} 无效"))?;
                            if !v.is_finite() || v <= 0.0 {
                                return Err("糙率必须为正有限数".into());
                            }
                            link.roughness = SourcedField {
                                value: FieldValue::Known { value: v },
                                sources: link.sources.clone(),
                                origin: ValueOrigin::EngineerConfirmed,
                                confirmed: true,
                            };
                        }
                        "confirm_slope" | "confirm_length" => {
                            link.confirmed = true;
                        }
                        other => return Err(format!("不支持的管段字段 {other}")),
                    }
                    link.revision += 1;
                    link.confirmed = true;
                    let after_digest = link_property_digest(link);
                    let property_context = combine_property_context(&before_digest, &after_digest);
                    remaps.push(ObjectRemap {
                        remap_id: remap_id_for_batch(&batch_token, remap_seq),
                        old_uids: vec![target_uid.clone()],
                        new_uids: vec![target_uid.clone()],
                        old_engine_ids: vec![link.engine_id.clone()],
                        new_engine_ids: vec![link.engine_id.clone()],
                        kind: RemapKind::GeometryChanged,
                        evidence: link.sources.clone(),
                        review_status: ReviewStatus::PendingReview,
                        note: append_property_context(
                            format!(
                                "管段 {} 字段 {field} 已由人工确认更新，须复核既有约束",
                                link.engine_id
                            ),
                            &property_context,
                        ),
                    });
                    remap_seq += 1;
                    summary_lines.push(format!(
                        "管段 {} 字段 {field} 已确认更新为 {value}",
                        link.engine_id
                    ));
                } else {
                    return Err(format!("未找到对象 {target_uid}"));
                }
            }
            RepairAction::SnapEndpoint {
                link_uid,
                is_start,
                target_node_uid,
                distance_m,
            } => {
                if absorbed_nodes.contains(target_node_uid.as_str()) {
                    return Err(format!(
                        "节点 {target_node_uid} 已在本批修复中被合并，禁止链式吸附"
                    ));
                }
                let node = next_graph
                    .nodes
                    .iter()
                    .find(|n| n.uid == *target_node_uid && !n.excluded)
                    .ok_or_else(|| format!("目标节点 {target_node_uid} 不存在"))?
                    .clone();
                let node_xy = node
                    .engineering_xy
                    .ok_or_else(|| format!("目标节点 {} 无工程坐标", node.engine_id))?;
                let link = next_graph
                    .links
                    .iter_mut()
                    .find(|l| l.uid == *link_uid && !l.excluded)
                    .ok_or_else(|| format!("目标管段 {link_uid} 不存在"))?;
                if !systems_compatible(node.system_tag.as_deref(), link.system_tag.as_deref()) {
                    return Err(format!(
                        "禁止跨系统盲目吸附：管段 {} ({:?}) 与节点 {} ({:?}) 属于不同系统",
                        link.engine_id, link.system_tag, node.engine_id, node.system_tag
                    ));
                }
                let end_pt = if *is_start {
                    link.vertices_m.first().copied()
                } else {
                    link.vertices_m.last().copied()
                };
                if let Some(ep) = end_pt {
                    let actual_d = (ep.x - node_xy.x).hypot(ep.y - node_xy.y);
                    if actual_d > next_mapping.snap_tolerance_m + 1e-6 {
                        return Err(format!(
                            "端点距节点 {:.3} m 超出允许容差 {:.3} m（请求声明 {:.3} m），已阻断",
                            actual_d, next_mapping.snap_tolerance_m, distance_m
                        ));
                    }
                }
                if *is_start {
                    link.from_node_uid = Some(node.uid.clone());
                    if let Some(first) = link.vertices_m.first_mut() {
                        *first = node_xy;
                    }
                } else {
                    link.to_node_uid = Some(node.uid.clone());
                    if let Some(last) = link.vertices_m.last_mut() {
                        *last = node_xy;
                    }
                }
                if link.vertices_m.len() >= 2 {
                    let g = polyline_length_m(&link.vertices_m);
                    link.geometric_length_m = Some(g);
                    if link.adopted_length_source != Some(AdoptedLengthSource::DeclaredTable)
                        && link.adopted_length_source
                            != Some(AdoptedLengthSource::EngineerConfirmed)
                    {
                        link.adopted_length_m = Some(g);
                        link.adopted_length_source = Some(AdoptedLengthSource::GeometryComputed);
                    }
                }
                link.revision += 1;
                summary_lines.push(format!(
                    "管段 {} {}已吸附连接至节点 {}",
                    link.engine_id,
                    if *is_start { "起点" } else { "终点" },
                    node.engine_id
                ));
            }
            RepairAction::SplitLink {
                link_uid,
                split_node_uid,
                new_first_id,
                new_second_id,
            } => {
                let split_node = next_graph
                    .nodes
                    .iter()
                    .find(|n| n.uid == *split_node_uid && !n.excluded)
                    .ok_or_else(|| format!("拆分井 {split_node_uid} 不存在"))?
                    .clone();
                let split_xy = split_node
                    .engineering_xy
                    .ok_or_else(|| format!("拆分井 {} 无工程坐标", split_node.engine_id))?;
                let pos = next_graph
                    .links
                    .iter()
                    .position(|l| l.uid == *link_uid && !l.excluded)
                    .ok_or_else(|| format!("待拆管段 {link_uid} 不存在"))?;
                let orig = next_graph.links[pos].clone();
                if !systems_compatible(split_node.system_tag.as_deref(), orig.system_tag.as_deref())
                {
                    return Err(format!(
                        "禁止跨系统拆管：管段 {} ({:?}) 与拆分节点 {} ({:?}) 属于不同系统",
                        orig.engine_id,
                        orig.system_tag,
                        split_node.engine_id,
                        split_node.system_tag
                    ));
                }
                if orig.from_node_uid.as_ref() == Some(&split_node.uid)
                    || orig.to_node_uid.as_ref() == Some(&split_node.uid)
                {
                    return Err(format!(
                        "拆分节点 {} 已是管段 {} 的端点，禁止重复拆管",
                        split_node.engine_id, orig.engine_id
                    ));
                }
                if orig.vertices_m.len() < 2 {
                    return Err(format!(
                        "管段 {} 缺少足够几何顶点，禁止拆管",
                        orig.engine_id
                    ));
                }
                let (dist, seg_idx, t, _proj) =
                    point_to_polyline_distance(split_xy, &orig.vertices_m)
                        .ok_or_else(|| format!("管段 {} 无法计算拆分投影", orig.engine_id))?;
                if dist > next_mapping.snap_tolerance_m + 1e-9 {
                    return Err(format!(
                        "拆分节点 {} 距管段 {} 为 {:.3} m，超出允许容差 {:.3} m，禁止拆管",
                        split_node.engine_id, orig.engine_id, dist, next_mapping.snap_tolerance_m
                    ));
                }
                let last_seg = orig.vertices_m.len() - 2;
                let is_interior = (seg_idx > 0 || t > 0.05) && (seg_idx < last_seg || t < 0.95);
                if !is_interior {
                    return Err(format!(
                        "拆分节点 {} 在管段 {} 上的投影位于端点附近（贴边），禁止拆管",
                        split_node.engine_id, orig.engine_id
                    ));
                }
                let (first_verts, second_verts) =
                    split_polyline_at(&orig.vertices_m, split_xy, seg_idx);
                debug_assert_eq!(first_verts.last(), Some(&split_xy));
                debug_assert_eq!(second_verts.first(), Some(&split_xy));
                let len_a = polyline_length_m(&first_verts);
                let len_b = polyline_length_m(&second_verts);
                let src_fp = orig
                    .sources
                    .first()
                    .map_or("split", |s| s.content_blake3.as_str());
                let uid_a = derive_object_uid("link", src_fp, orig.uid.as_str(), "split-a");
                let uid_b = derive_object_uid("link", src_fp, orig.uid.as_str(), "split-b");

                let mut link_a = GraphLink {
                    uid: uid_a.clone(),
                    engine_id: new_first_id.clone(),
                    to_node_uid: Some(split_node.uid.clone()),
                    vertices_m: first_verts,
                    geometric_length_m: Some(len_a),
                    adopted_length_m: Some(len_a),
                    adopted_length_source: Some(AdoptedLengthSource::GeometryComputed),
                    out_offset: SourcedField::missing(),
                    revision: orig.revision + 1,
                    ..orig.clone()
                };
                let mut link_b = GraphLink {
                    uid: uid_b.clone(),
                    engine_id: new_second_id.clone(),
                    from_node_uid: Some(split_node.uid.clone()),
                    vertices_m: second_verts,
                    geometric_length_m: Some(len_b),
                    adopted_length_m: Some(len_b),
                    adopted_length_source: Some(AdoptedLengthSource::GeometryComputed),
                    in_offset: SourcedField::missing(),
                    revision: orig.revision + 1,
                    ..orig.clone()
                };
                link_a.declared_length_m = SourcedField::missing();
                link_b.declared_length_m = SourcedField::missing();

                next_graph.links[pos].excluded = true;
                next_graph.links.push(link_a);
                next_graph.links.push(link_b);

                remaps.push(ObjectRemap {
                    remap_id: remap_id_for_batch(&batch_token, remap_seq),
                    old_uids: vec![orig.uid.clone()],
                    new_uids: vec![uid_a.clone(), uid_b.clone()],
                    old_engine_ids: vec![orig.engine_id.clone()],
                    new_engine_ids: vec![new_first_id.clone(), new_second_id.clone()],
                    kind: RemapKind::Split,
                    evidence: orig.sources.clone(),
                    review_status: ReviewStatus::PendingReview,
                    note: format!(
                        "管段 {} 在节点 {} 处拆分为 {} 与 {}，既有硬约束与引用须人工确认范围",
                        orig.engine_id, split_node.engine_id, new_first_id, new_second_id
                    ),
                });
                remap_seq += 1;
                summary_lines.push(format!(
                    "管段 {} 已拆分为 {} ({len_a:.2} m) 与 {} ({len_b:.2} m)",
                    orig.engine_id, new_first_id, new_second_id
                ));
            }
            RepairAction::MergeNodes {
                keep_uid,
                merge_uids,
            } => {
                if merge_uids.is_empty() {
                    return Err("MergeNodes 至少需要 1 个被合并节点".into());
                }
                if absorbed_nodes.contains(keep_uid.as_str()) {
                    return Err("禁止链式合并：保留节点已被前序动作吸收".into());
                }
                let keep_node = next_graph
                    .nodes
                    .iter()
                    .find(|n| n.uid == *keep_uid && !n.excluded)
                    .ok_or_else(|| format!("保留节点 {keep_uid} 不存在"))?
                    .clone();
                let keep_xy = keep_node
                    .engineering_xy
                    .ok_or_else(|| format!("保留节点 {} 无坐标", keep_node.engine_id))?;

                let mut old_uids = vec![keep_uid.clone()];
                let mut old_engine_ids = vec![keep_node.engine_id.clone()];
                let mut evidence = keep_node.sources.clone();
                for m_uid in merge_uids {
                    if m_uid == keep_uid {
                        continue;
                    }
                    if absorbed_nodes.contains(m_uid.as_str()) {
                        return Err(format!("节点 {m_uid} 已被合并，禁止重复或链式合并"));
                    }
                    let m_idx = next_graph
                        .nodes
                        .iter()
                        .position(|n| n.uid == *m_uid && !n.excluded)
                        .ok_or_else(|| format!("被合并节点 {m_uid} 不存在"))?;
                    let m_node = next_graph.nodes[m_idx].clone();
                    if !systems_compatible(
                        keep_node.system_tag.as_deref(),
                        m_node.system_tag.as_deref(),
                    ) {
                        return Err(format!(
                            "禁止合并不同系统的节点：{} vs {}",
                            keep_node.engine_id, m_node.engine_id
                        ));
                    }
                    if let Some(m_xy) = m_node.engineering_xy {
                        let dist = (m_xy.x - keep_xy.x).hypot(m_xy.y - keep_xy.y);
                        if dist > next_mapping.snap_tolerance_m + 1e-6 {
                            return Err(format!(
                                "节点 {} 与 {} 相距 {:.3} m 超过容差 {:.3} m，禁止跨容差合并",
                                keep_node.engine_id,
                                m_node.engine_id,
                                dist,
                                next_mapping.snap_tolerance_m
                            ));
                        }
                    }
                    next_graph.nodes[m_idx].excluded = true;
                    absorbed_nodes.insert(m_uid.as_str().to_owned());
                    old_uids.push(m_uid.clone());
                    old_engine_ids.push(m_node.engine_id.clone());
                    evidence.extend(m_node.sources);

                    // Re-point every incident link to keep_uid
                    for link in &mut next_graph.links {
                        if link.from_node_uid.as_ref() == Some(m_uid) {
                            link.from_node_uid = Some(keep_uid.clone());
                            if let Some(first) = link.vertices_m.first_mut() {
                                *first = keep_xy;
                            }
                            link.revision += 1;
                        }
                        if link.to_node_uid.as_ref() == Some(m_uid) {
                            link.to_node_uid = Some(keep_uid.clone());
                            if let Some(last) = link.vertices_m.last_mut() {
                                *last = keep_xy;
                            }
                            link.revision += 1;
                        }
                    }
                }
                remaps.push(ObjectRemap {
                    remap_id: remap_id_for_batch(&batch_token, remap_seq),
                    old_uids,
                    new_uids: vec![keep_uid.clone()],
                    old_engine_ids,
                    new_engine_ids: vec![keep_node.engine_id.clone()],
                    kind: RemapKind::Merged,
                    evidence,
                    review_status: ReviewStatus::PendingReview,
                    note: format!("多节点已合并至 {}，需检查既有约束冲突", keep_node.engine_id),
                });
                remap_seq += 1;
                summary_lines.push(format!(
                    "已将 {} 个重复节点合并至 {}",
                    merge_uids.len(),
                    keep_node.engine_id
                ));
            }
            RepairAction::ReverseLink { link_uid } => {
                let link = next_graph
                    .links
                    .iter_mut()
                    .find(|l| l.uid == *link_uid && !l.excluded)
                    .ok_or_else(|| format!("管段 {link_uid} 不存在"))?;
                if link.is_pressure_main {
                    return Err(format!(
                        "管段 {} 属于压力/泵送管段，禁止按重力流向自动反向",
                        link.engine_id
                    ));
                }
                std::mem::swap(&mut link.from_node_uid, &mut link.to_node_uid);
                std::mem::swap(&mut link.raw_z_start_m, &mut link.raw_z_end_m);
                std::mem::swap(&mut link.in_offset, &mut link.out_offset);
                link.vertices_m.reverse();
                link.direction_basis = FlowDirectionBasis::EngineerReversed;
                link.revision += 1;
                link.confirmed = true;
                summary_lines.push(format!(
                    "管段 {} 已翻转流向并同步交换起止偏移",
                    link.engine_id
                ));
            }
            RepairAction::RenameObject {
                target_uid,
                new_engine_id,
            } => {
                let clean_id = new_engine_id.as_str().trim();
                if clean_id.is_empty() || clean_id.contains(char::is_whitespace) {
                    return Err(format!("新编号 {clean_id:?} 为空或含空白字符"));
                }
                if let Some(node) = next_graph.nodes.iter_mut().find(|n| n.uid == *target_uid) {
                    let old_id = node.engine_id.clone();
                    node.engine_id = EngineElementId::new(clean_id);
                    node.revision += 1;
                    remaps.push(ObjectRemap {
                        remap_id: remap_id_for_batch(&batch_token, remap_seq),
                        old_uids: vec![target_uid.clone()],
                        new_uids: vec![target_uid.clone()],
                        old_engine_ids: vec![old_id.clone()],
                        new_engine_ids: vec![node.engine_id.clone()],
                        kind: RemapKind::Renamed,
                        evidence: node.sources.clone(),
                        review_status: ReviewStatus::Confirmed,
                        note: format!("节点重命名：{old_id} → {clean_id}"),
                    });
                    remap_seq += 1;
                    summary_lines.push(format!("节点 {old_id} 重命名为 {clean_id}"));
                } else if let Some(link) =
                    next_graph.links.iter_mut().find(|l| l.uid == *target_uid)
                {
                    let old_id = link.engine_id.clone();
                    link.engine_id = EngineElementId::new(clean_id);
                    link.revision += 1;
                    remaps.push(ObjectRemap {
                        remap_id: remap_id_for_batch(&batch_token, remap_seq),
                        old_uids: vec![target_uid.clone()],
                        new_uids: vec![target_uid.clone()],
                        old_engine_ids: vec![old_id.clone()],
                        new_engine_ids: vec![link.engine_id.clone()],
                        kind: RemapKind::Renamed,
                        evidence: link.sources.clone(),
                        review_status: ReviewStatus::Confirmed,
                        note: format!("管段重命名：{old_id} → {clean_id}"),
                    });
                    remap_seq += 1;
                    summary_lines.push(format!("管段 {old_id} 重命名为 {clean_id}"));
                } else {
                    return Err(format!("未找到重命名目标 {target_uid}"));
                }
            }
            RepairAction::ExcludeEntity { target_uid, reason } => {
                if let Some(node) = next_graph.nodes.iter_mut().find(|n| n.uid == *target_uid) {
                    node.excluded = true;
                    node.revision += 1;
                    remaps.push(ObjectRemap {
                        remap_id: remap_id_for_batch(&batch_token, remap_seq),
                        old_uids: vec![target_uid.clone()],
                        new_uids: Vec::new(),
                        old_engine_ids: vec![node.engine_id.clone()],
                        new_engine_ids: Vec::new(),
                        kind: RemapKind::Deleted,
                        evidence: node.sources.clone(),
                        review_status: ReviewStatus::PendingReview,
                        note: format!("节点 {} 已排除（{reason}）", node.engine_id),
                    });
                    remap_seq += 1;
                    summary_lines.push(format!("节点 {} 已排除：{reason}", node.engine_id));
                } else if let Some(link) =
                    next_graph.links.iter_mut().find(|l| l.uid == *target_uid)
                {
                    link.excluded = true;
                    link.revision += 1;
                    remaps.push(ObjectRemap {
                        remap_id: remap_id_for_batch(&batch_token, remap_seq),
                        old_uids: vec![target_uid.clone()],
                        new_uids: Vec::new(),
                        old_engine_ids: vec![link.engine_id.clone()],
                        new_engine_ids: Vec::new(),
                        kind: RemapKind::Deleted,
                        evidence: link.sources.clone(),
                        review_status: ReviewStatus::PendingReview,
                        note: format!("管段 {} 已排除（{reason}）", link.engine_id),
                    });
                    remap_seq += 1;
                    summary_lines.push(format!("管段 {} 已排除：{reason}", link.engine_id));
                } else {
                    return Err(format!("未找到待排除对象 {target_uid}"));
                }
            }
        }
    }

    run_diagnostics(&mut next_graph, &next_semantic, &next_mapping, crs);
    let after_counts = next_graph.counts.clone();
    let after_ids: BTreeSet<String> = next_graph
        .issues
        .iter()
        .map(|i| format!("{}:{:?}:{}", i.rule_id, i.object_uids, i.message))
        .collect();
    let resolved_issue_ids: Vec<String> = before_ids.difference(&after_ids).cloned().collect();
    let new_issue_ids: Vec<String> = after_ids.difference(&before_ids).cloned().collect();

    Ok((
        next_graph,
        next_semantic,
        next_mapping,
        RepairPreview {
            action_count: actions.len(),
            before_counts,
            after_counts,
            resolved_issue_ids,
            new_issue_ids,
            remaps,
            summary_lines,
        },
    ))
}

fn remap_id_for_batch(batch_token: &str, seq: u64) -> RemapId {
    RemapId::new(format!("remap-{batch_token}-{seq:04}"))
}

fn split_polyline_at(
    vertices: &[crate::hydrograph::raw::Point2D],
    split_pt: crate::hydrograph::raw::Point2D,
    seg_idx: usize,
) -> (
    Vec<crate::hydrograph::raw::Point2D>,
    Vec<crate::hydrograph::raw::Point2D>,
) {
    let mut first = vertices[..=seg_idx].to_vec();
    if first.last() != Some(&split_pt) {
        first.push(split_pt);
    }
    let mut second = vec![split_pt];
    let tail = &vertices[seg_idx + 1..];
    if tail.first() == Some(&split_pt) {
        second.extend_from_slice(&tail[1..]);
    } else {
        second.extend_from_slice(tail);
    }
    (first, second)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hydrograph::crs::CrsDefinition;
    use crate::hydrograph::lineage::{
        DependencyKind, ExistingDependencyRef, evaluate_dependency_impacts,
    };
    use crate::hydrograph::raw::Point2D;
    use crate::hydrograph::semantic::{
        CrossSectionSpec, DiameterConvention, ImportMappingConfig, ParsedDiameter, SemanticLayer,
        SemanticLinkKind, SemanticNodeKind,
    };
    use crate::hydrograph::source::{SourceLocator, SourceRef};
    use crate::hydrograph::topology::{
        AdoptedLengthSource, FlowDirectionBasis, GraphLink, GraphNode, TopologyGraph,
    };
    use crate::model::Shape;

    fn src() -> SourceRef {
        SourceRef {
            source_id: "src-1".into(),
            content_blake3: "blake3:src1".into(),
            parser_version: "dxf-v1".into(),
            locator: SourceLocator::Dxf {
                layer: "PIPE".into(),
                entity_type: "LINE".into(),
                handle: Some("1".into()),
                block_path: Vec::new(),
                byte_offset: 0,
                byte_len: 16,
            },
        }
    }

    fn node(id: &str, x: f64, y: f64, system: Option<&str>) -> GraphNode {
        GraphNode {
            uid: ObjectUid::new(format!("uid-{id}")),
            engine_id: EngineElementId::new(id),
            kind: SemanticNodeKind::Junction,
            system_tag: system.map(str::to_owned),
            engineering_xy: Some(Point2D { x, y }),
            source_xy: None,
            invert_or_elevation_m: SourcedField::missing(),
            ground_elevation_m: SourcedField::missing(),
            max_depth_m: SourcedField::missing(),
            base_demand_lps: SourcedField::missing(),
            total_head_m: SourcedField::missing(),
            inflow_cms: SourcedField::missing(),
            source_entities: Vec::new(),
            sources: vec![src()],
            revision: 1,
            confirmed: false,
            excluded: false,
        }
    }

    fn link(
        id: &str,
        from: &str,
        to: &str,
        vertices: Vec<Point2D>,
        system: Option<&str>,
    ) -> GraphLink {
        let len = polyline_length_m(&vertices);
        GraphLink {
            uid: ObjectUid::new(format!("uid-{id}")),
            engine_id: EngineElementId::new(id),
            kind: SemanticLinkKind::Conduit,
            system_tag: system.map(str::to_owned),
            is_pressure_main: false,
            from_node_uid: Some(ObjectUid::new(format!("uid-{from}"))),
            to_node_uid: Some(ObjectUid::new(format!("uid-{to}"))),
            vertices_m: vertices,
            raw_z_start_m: None,
            raw_z_end_m: None,
            declared_length_m: SourcedField::missing(),
            geometric_length_m: Some(len),
            adopted_length_m: Some(len),
            adopted_length_source: Some(AdoptedLengthSource::GeometryComputed),
            direction_basis: FlowDirectionBasis::DeclaredFromTo,
            diameter: SourcedField {
                value: FieldValue::Known {
                    value: ParsedDiameter {
                        raw_text: "内径300".into(),
                        convention: DiameterConvention::InnerBore,
                        nominal_dn_mm: None,
                        outer_diameter_mm: None,
                        wall_thickness_mm: None,
                        inner_diameter_mm: Some(300.0),
                        material_hint: None,
                        spec_series: None,
                        requires_confirmation: false,
                        note: String::new(),
                    },
                },
                sources: vec![src()],
                origin: ValueOrigin::Source,
                confirmed: false,
            },
            shape: SourcedField {
                value: FieldValue::Known {
                    value: Shape::Circular,
                },
                sources: vec![src()],
                origin: ValueOrigin::Source,
                confirmed: false,
            },
            section_spec: SourcedField::<CrossSectionSpec>::missing(),
            roughness: SourcedField::missing(),
            in_offset: SourcedField::missing(),
            out_offset: SourcedField::missing(),
            source_entities: Vec::new(),
            sources: vec![src()],
            revision: 1,
            confirmed: false,
            excluded: false,
        }
    }

    fn split_fixture() -> (
        TopologyGraph,
        SemanticLayer,
        ImportMappingConfig,
        CrsDefinition,
    ) {
        let mut graph = TopologyGraph {
            nodes: vec![
                node("M1", 0.0, 0.0, Some("sewer")),
                node("M2", 50.0, 0.0, Some("sewer")),
                node("M3", 100.0, 0.0, Some("sewer")),
                node("FAR", 50.0, 1000.0, Some("sewer")),
                node("GAS", 50.0, 0.0, Some("gas")),
                node("EDGE", 0.5, 0.0, Some("sewer")),
                node("OFFLINE", 50.0, 0.2, Some("sewer")),
                node("MID25", 25.0, 0.0, Some("sewer")),
                node("MID75", 75.0, 0.0, Some("sewer")),
            ],
            links: vec![link(
                "P12",
                "M1",
                "M3",
                vec![Point2D { x: 0.0, y: 0.0 }, Point2D { x: 100.0, y: 0.0 }],
                Some("sewer"),
            )],
            ..TopologyGraph::default()
        };
        graph.rebuild_connectivity();
        let mapping = ImportMappingConfig {
            snap_tolerance_m: 0.5,
            ..ImportMappingConfig::default()
        };
        (
            graph,
            SemanticLayer::default(),
            mapping,
            CrsDefinition::default(),
        )
    }

    fn split_action(node_uid: &str, first: &str, second: &str) -> RepairAction {
        RepairAction::SplitLink {
            link_uid: ObjectUid::new("uid-P12"),
            split_node_uid: ObjectUid::new(node_uid),
            new_first_id: EngineElementId::new(first),
            new_second_id: EngineElementId::new(second),
        }
    }

    #[test]
    fn p0_q_split_link_rejects_far_wrong_system_and_edge_nodes() {
        let (graph, sem, mapping, crs) = split_fixture();
        let catalog = PipeCatalog::default();
        for (node_uid, label) in [
            ("uid-FAR", "far point"),
            ("uid-GAS", "wrong system"),
            ("uid-EDGE", "near-edge"),
            ("uid-M1", "existing endpoint"),
        ] {
            let action = split_action(node_uid, "P12-A", "P12-B");
            let result =
                preview_and_apply_repairs(&graph, &sem, &mapping, &crs, &catalog, &[action]);
            assert!(result.is_err(), "{label} split must be rejected");
        }
    }

    #[test]
    fn p0_q_split_link_endpoints_equal_real_split_node_and_remap_ids_are_unique() {
        let (graph, sem, mapping, crs) = split_fixture();
        let catalog = PipeCatalog::default();
        let action = split_action("uid-OFFLINE", "P12-A", "P12-B");
        let (next_graph, _, _, preview) = preview_and_apply_repairs(
            &graph,
            &sem,
            &mapping,
            &crs,
            &catalog,
            std::slice::from_ref(&action),
        )
        .unwrap();
        let split_node_xy = Point2D { x: 50.0, y: 0.2 };
        let a = next_graph
            .links
            .iter()
            .find(|l| l.engine_id.as_str() == "P12-A")
            .unwrap();
        let b = next_graph
            .links
            .iter()
            .find(|l| l.engine_id.as_str() == "P12-B")
            .unwrap();
        assert_eq!(a.to_node_uid, Some(ObjectUid::new("uid-OFFLINE")));
        assert_eq!(b.from_node_uid, Some(ObjectUid::new("uid-OFFLINE")));
        assert_eq!(a.vertices_m.last().copied(), Some(split_node_xy));
        assert_eq!(b.vertices_m.first().copied(), Some(split_node_xy));
        assert_eq!(preview.remaps.len(), 1);

        // Deterministic: identical input graph + actions always yield identical remap_id
        // across repeated previews/applies.
        let (_, _, _, preview_repeat) =
            preview_and_apply_repairs(&graph, &sem, &mapping, &crs, &catalog, &[action]).unwrap();
        assert_eq!(
            preview.remaps[0].remap_id,
            preview_repeat.remaps[0].remap_id
        );

        // Two genuinely consecutive batches over different input graph states: first split P12
        // at M2, then split the resulting P12-A at MID25. IDs must differ and each impact must
        // map back to its own batch's old/new UIDs and remap_id (`P0-A`).
        let (graph, sem, mapping, crs) = split_fixture();
        let action1 = split_action("uid-M2", "P12-A", "P12-B");
        let (graph1, sem1, map1, preview1) = preview_and_apply_repairs(
            &graph,
            &sem,
            &mapping,
            &crs,
            &catalog,
            std::slice::from_ref(&action1),
        )
        .unwrap();
        let p12a_uid = graph1
            .links
            .iter()
            .find(|l| l.engine_id.as_str() == "P12-A")
            .unwrap()
            .uid
            .clone();
        let action2 = RepairAction::SplitLink {
            link_uid: p12a_uid.clone(),
            split_node_uid: ObjectUid::new("uid-MID25"),
            new_first_id: EngineElementId::new("P12-A1"),
            new_second_id: EngineElementId::new("P12-A2"),
        };
        let (_, _, _, preview2) = preview_and_apply_repairs(
            &graph1,
            &sem1,
            &map1,
            &crs,
            &catalog,
            std::slice::from_ref(&action2),
        )
        .unwrap();
        let (_, _, _, preview2_repeat) =
            preview_and_apply_repairs(&graph1, &sem1, &map1, &crs, &catalog, &[action2]).unwrap();
        assert_eq!(
            preview2.remaps[0].remap_id,
            preview2_repeat.remaps[0].remap_id
        );
        assert_ne!(
            preview1.remaps[0].remap_id, preview2.remaps[0].remap_id,
            "successive splits over different input graph states must not reuse remap_id"
        );

        let dep1 = ExistingDependencyRef {
            dependency_id: "c-p12".into(),
            kind: DependencyKind::HardConstraint,
            title: "P12 禁止缩径".into(),
            target_engine_ids: vec!["P12".into()],
            target_uids: vec![ObjectUid::new("uid-P12")],
        };
        let dep2 = ExistingDependencyRef {
            dependency_id: "c-p12a".into(),
            kind: DependencyKind::HardConstraint,
            title: "P12-A 禁止缩径".into(),
            target_engine_ids: vec!["P12-A".into()],
            target_uids: vec![p12a_uid],
        };
        let impacts1 = evaluate_dependency_impacts(&[dep1], &preview1.remaps);
        let impacts2 = evaluate_dependency_impacts(&[dep2], &preview2.remaps);
        assert_eq!(impacts1.len(), 1);
        assert_eq!(impacts2.len(), 1);
        assert_eq!(impacts1[0].remap_id, preview1.remaps[0].remap_id);
        assert_eq!(impacts2[0].remap_id, preview2.remaps[0].remap_id);
        assert_ne!(impacts1[0].remap_id, impacts2[0].remap_id);
        assert_eq!(impacts1[0].affected_new_uids, preview1.remaps[0].new_uids);
        assert_eq!(impacts2[0].affected_new_uids, preview2.remaps[0].new_uids);
        assert_eq!(impacts2[0].affected_old_ids, vec!["P12-A".to_owned()]);
        assert_eq!(
            impacts2[0].affected_new_ids,
            vec!["P12-A1".to_owned(), "P12-A2".to_owned()]
        );
    }

    #[test]
    fn p0_f_set_field_diameter_change_alters_review_fingerprint() {
        let (graph, sem, mapping, crs) = split_fixture();
        let catalog = PipeCatalog::default();
        let base_actions = vec![RepairAction::SetField {
            target_uid: ObjectUid::new("uid-P12"),
            field: "diameter".into(),
            value: "内径400".into(),
        }];
        let (graph_400, sem_400, map_400, preview_400) =
            preview_and_apply_repairs(&graph, &sem, &mapping, &crs, &catalog, &base_actions)
                .unwrap();
        let second_actions = vec![RepairAction::SetField {
            target_uid: ObjectUid::new("uid-P12"),
            field: "diameter".into(),
            value: "内径500".into(),
        }];
        let (_, _, _, preview_500) = preview_and_apply_repairs(
            &graph_400,
            &sem_400,
            &map_400,
            &crs,
            &catalog,
            &second_actions,
        )
        .unwrap();
        let dep = ExistingDependencyRef {
            dependency_id: "c-p12".into(),
            kind: DependencyKind::HardConstraint,
            title: "P12 禁止改径".into(),
            target_engine_ids: vec!["P12".into()],
            target_uids: vec![ObjectUid::new("uid-P12")],
        };
        let impacts_400 =
            evaluate_dependency_impacts(std::slice::from_ref(&dep), &preview_400.remaps);
        let impacts_500 = evaluate_dependency_impacts(&[dep], &preview_500.remaps);
        assert_eq!(impacts_400.len(), 1);
        assert_eq!(impacts_500.len(), 1);
        assert!(impacts_400[0].blocking_commit);
        assert!(impacts_500[0].blocking_commit);
        assert_ne!(
            impacts_400[0].semantic_fingerprint, impacts_500[0].semantic_fingerprint,
            "same UID / same remap kind / same constraint must still change fingerprint when engineering property values change"
        );
    }
}
