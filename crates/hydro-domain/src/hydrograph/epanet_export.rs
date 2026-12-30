//! Deterministic EPANET `.inp` exporter & readback parity verifier.

use crate::hydrograph::export::{
    ExportBinding, ExportDefaultEntry, UnitPolicy, fmt_f64, resolve_export_diameter_mm,
    sorted_active_links, sorted_active_nodes,
};
use crate::hydrograph::identity::ObjectUid;
use crate::hydrograph::semantic::{FieldValue, SemanticLinkKind, SemanticNodeKind, SourcedField};
use crate::hydrograph::topology::{GraphLink, GraphNode, TopologyGraph};
use crate::model::EpanetModel;
use std::collections::BTreeMap;
use std::fmt::Write as _;

fn ensure_no_invalid_or_conflict<T>(
    obj_label: &str,
    engine_id: &str,
    field_name: &str,
    field: &SourcedField<T>,
) -> crate::Result<()> {
    match &field.value {
        FieldValue::Invalid { raw, reason } => Err(format!(
            "{obj_label} {engine_id} {field_name}无效（原文「{raw}」：{reason}），严禁置零或采用默认值"
        )),
        FieldValue::Conflict { candidates } => Err(format!(
            "{obj_label} {engine_id} 存在 {} 处多来源{field_name}冲突，严禁置零或采用默认值",
            candidates.len()
        )),
        _ => Ok(()),
    }
}

fn validate_epanet_node_fields(n: &GraphNode) -> crate::Result<()> {
    let id = n.engine_id.as_str();
    ensure_no_invalid_or_conflict("节点", id, "高程", &n.invert_or_elevation_m)?;
    ensure_no_invalid_or_conflict("节点", id, "地面高程", &n.ground_elevation_m)?;
    ensure_no_invalid_or_conflict("节点", id, "最大水深", &n.max_depth_m)?;
    ensure_no_invalid_or_conflict("节点", id, "基础需水量", &n.base_demand_lps)?;
    ensure_no_invalid_or_conflict("节点", id, "总水头", &n.total_head_m)?;
    ensure_no_invalid_or_conflict("节点", id, "入流", &n.inflow_cms)?;
    Ok(())
}

fn validate_epanet_link_fields(l: &GraphLink) -> crate::Result<()> {
    let id = l.engine_id.as_str();
    ensure_no_invalid_or_conflict("管段", id, "声明管长", &l.declared_length_m)?;
    ensure_no_invalid_or_conflict("管段", id, "糙率", &l.roughness)?;
    ensure_no_invalid_or_conflict("管段", id, "管径", &l.diameter)?;
    ensure_no_invalid_or_conflict("管段", id, "断面类型", &l.shape)?;
    ensure_no_invalid_or_conflict("管段", id, "断面规格", &l.section_spec)?;
    ensure_no_invalid_or_conflict("管段", id, "上游偏移", &l.in_offset)?;
    ensure_no_invalid_or_conflict("管段", id, "下游偏移", &l.out_offset)?;
    Ok(())
}

pub(crate) fn render_epanet_inp(
    graph: &TopologyGraph,
    title: &str,
    policy: &UnitPolicy,
) -> crate::Result<(String, Vec<ExportBinding>, Vec<ExportDefaultEntry>, f64)> {
    let nodes = sorted_active_nodes(graph);
    let links = sorted_active_links(graph);
    if nodes.is_empty() || links.is_empty() {
        return Err("EPANET 导出至少需要 1 个有效节点与 1 条有效管段".into());
    }

    let mut node_by_uid: BTreeMap<&str, &crate::hydrograph::topology::GraphNode> = BTreeMap::new();
    for n in &nodes {
        validate_epanet_node_fields(n)?;
        node_by_uid.insert(n.uid.as_str(), *n);
    }
    for l in &links {
        validate_epanet_link_fields(l)?;
    }

    let mut out = String::with_capacity(4096);
    let mut bindings = Vec::with_capacity(nodes.len() + links.len());
    let mut defaults = Vec::new();
    let mut total_length_m = 0.0_f64;

    let _ = writeln!(out, "[TITLE]");
    let _ = writeln!(out, "{}", title.replace(['\r', '\n'], " "));
    let _ = writeln!(out);

    let _ = writeln!(out, "[JUNCTIONS]");
    let _ = writeln!(out, ";ID\tElev\tDemand\tPattern");
    for n in &nodes {
        if matches!(n.kind, SemanticNodeKind::Junction) {
            let elev = match n.invert_or_elevation_m.value.known() {
                Some(v) if v.is_finite() => *v,
                _ => {
                    return Err(format!(
                        "节点 {} 缺少有效地面/节点高程（禁止静默置零）",
                        n.engine_id
                    ));
                }
            };
            let demand = match &n.base_demand_lps.value {
                FieldValue::Known { value } if value.is_finite() => *value,
                FieldValue::Missing => {
                    defaults.push(ExportDefaultEntry {
                        object_uid: n.uid.clone(),
                        engine_id: n.engine_id.clone(),
                        field: "base_demand_lps".into(),
                        adopted_value: "0.0000".into(),
                        reason: "无分配需水量节点显式采用 0 L/s".into(),
                    });
                    0.0
                }
                FieldValue::Known { value } => {
                    return Err(format!(
                        "节点 {} 需水量非有限数值（{value}），禁止默认置零",
                        n.engine_id
                    ));
                }
                FieldValue::Invalid { raw, reason } => {
                    return Err(format!(
                        "节点 {} 需水量无效（{raw}：{reason}），禁止默认置零",
                        n.engine_id
                    ));
                }
                FieldValue::Conflict { .. } => {
                    return Err(format!(
                        "节点 {} 存在多来源需水量冲突，禁止默认置零",
                        n.engine_id
                    ));
                }
            };
            let _ = writeln!(
                out,
                "{}\t{}\t{}\t;",
                n.engine_id,
                fmt_f64(elev, 3),
                fmt_f64(demand, 4)
            );
            bindings.push(ExportBinding {
                object_uid: n.uid.clone(),
                engine_id: n.engine_id.clone(),
                object_kind: "node".into(),
                semantic_kind: "junction".into(),
                sources: n.sources.clone(),
                adopted_length_m: None,
                adopted_diameter_mm: None,
            });
        }
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "[RESERVOIRS]");
    let _ = writeln!(out, ";ID\tHead\tPattern");
    for n in &nodes {
        if matches!(n.kind, SemanticNodeKind::Reservoir) {
            let head = n
                .total_head_m
                .value
                .known()
                .or_else(|| n.invert_or_elevation_m.value.known())
                .copied()
                .filter(|v| v.is_finite())
                .ok_or_else(|| format!("水源 {} 缺少有效总水头", n.engine_id))?;
            let _ = writeln!(out, "{}\t{}\t;", n.engine_id, fmt_f64(head, 3));
            bindings.push(ExportBinding {
                object_uid: n.uid.clone(),
                engine_id: n.engine_id.clone(),
                object_kind: "node".into(),
                semantic_kind: "reservoir".into(),
                sources: n.sources.clone(),
                adopted_length_m: None,
                adopted_diameter_mm: None,
            });
        }
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "[TANKS]");
    let _ = writeln!(
        out,
        ";ID\tElevation\tInitLevel\tMinLevel\tMaxLevel\tDiameter\tMinVol\tVolCurve"
    );
    for n in &nodes {
        if matches!(n.kind, SemanticNodeKind::Tank | SemanticNodeKind::Storage) {
            let elev = n
                .invert_or_elevation_m
                .value
                .known()
                .copied()
                .filter(|v| v.is_finite())
                .ok_or_else(|| format!("水池/水塔 {} 缺少有效底高程", n.engine_id))?;
            let max_depth = match &n.max_depth_m.value {
                FieldValue::Known { value } if value.is_finite() && *value > 0.0 => *value,
                FieldValue::Missing => {
                    defaults.push(ExportDefaultEntry {
                        object_uid: n.uid.clone(),
                        engine_id: n.engine_id.clone(),
                        field: "max_depth_m".into(),
                        adopted_value: "5.000".into(),
                        reason: "显式默认调蓄水深 5.0 m".into(),
                    });
                    5.0
                }
                FieldValue::Known { value } => {
                    return Err(format!(
                        "水池/水塔 {} 最大水深必须为正有限数（当前 {value}）",
                        n.engine_id
                    ));
                }
                FieldValue::Invalid { raw, reason } => {
                    return Err(format!(
                        "水池/水塔 {} 最大水深无效（{raw}：{reason}），禁止采用默认值",
                        n.engine_id
                    ));
                }
                FieldValue::Conflict { .. } => {
                    return Err(format!(
                        "水池/水塔 {} 存在多来源水深冲突，禁止采用默认值",
                        n.engine_id
                    ));
                }
            };
            let init_lvl = max_depth * 0.5;
            let _ = writeln!(
                out,
                "{}\t{}\t{}\t0.000\t{}\t10.000\t0.000\t;",
                n.engine_id,
                fmt_f64(elev, 3),
                fmt_f64(init_lvl, 3),
                fmt_f64(max_depth, 3)
            );
            bindings.push(ExportBinding {
                object_uid: n.uid.clone(),
                engine_id: n.engine_id.clone(),
                object_kind: "node".into(),
                semantic_kind: "tank".into(),
                sources: n.sources.clone(),
                adopted_length_m: None,
                adopted_diameter_mm: None,
            });
        }
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "[PIPES]");
    let _ = writeln!(
        out,
        ";ID\tNode1\tNode2\tLength\tDiameter\tRoughness\tMinorLoss\tStatus"
    );
    for l in &links {
        if matches!(l.kind, SemanticLinkKind::Pipe | SemanticLinkKind::Conduit) {
            let from_uid: &ObjectUid = l
                .from_node_uid
                .as_ref()
                .ok_or_else(|| format!("管段 {} 缺少起点节点", l.engine_id))?;
            let to_uid: &ObjectUid = l
                .to_node_uid
                .as_ref()
                .ok_or_else(|| format!("管段 {} 缺少终点节点", l.engine_id))?;
            let from_node = node_by_uid
                .get(from_uid.as_str())
                .ok_or_else(|| format!("管段 {} 起点节点 {} 不存在", l.engine_id, from_uid))?;
            let to_node = node_by_uid
                .get(to_uid.as_str())
                .ok_or_else(|| format!("管段 {} 终点节点 {} 不存在", l.engine_id, to_uid))?;
            let length_m = l
                .adopted_length_m
                .filter(|v| v.is_finite() && *v > 0.0)
                .ok_or_else(|| format!("管段 {} 缺少有效正管长", l.engine_id))?;
            let diam_mm = resolve_export_diameter_mm(l)?;
            let roughness = match &l.roughness.value {
                FieldValue::Known { value } if value.is_finite() && *value > 0.0 => *value,
                FieldValue::Missing => {
                    defaults.push(ExportDefaultEntry {
                        object_uid: l.uid.clone(),
                        engine_id: l.engine_id.clone(),
                        field: "roughness_hw_c".into(),
                        adopted_value: fmt_f64(policy.default_hw_c, 2),
                        reason: "显式默认海曾-威廉系数 C".into(),
                    });
                    policy.default_hw_c
                }
                FieldValue::Known { value } => {
                    return Err(format!(
                        "管段 {} 糙率必须为正有限数（当前 {value}），禁止采用默认值",
                        l.engine_id
                    ));
                }
                FieldValue::Invalid { raw, reason } => {
                    return Err(format!(
                        "管段 {} 糙率无效（{raw}：{reason}），禁止采用默认值",
                        l.engine_id
                    ));
                }
                FieldValue::Conflict { .. } => {
                    return Err(format!(
                        "管段 {} 存在多来源糙率冲突，禁止采用默认值",
                        l.engine_id
                    ));
                }
            };
            total_length_m += length_m;
            let _ = writeln!(
                out,
                "{}\t{}\t{}\t{}\t{}\t{}\t0\tOpen",
                l.engine_id,
                from_node.engine_id,
                to_node.engine_id,
                fmt_f64(length_m, 3),
                fmt_f64(diam_mm, 2),
                fmt_f64(roughness, 2)
            );
            bindings.push(ExportBinding {
                object_uid: l.uid.clone(),
                engine_id: l.engine_id.clone(),
                object_kind: "link".into(),
                semantic_kind: "pipe".into(),
                sources: l.sources.clone(),
                adopted_length_m: Some(length_m),
                adopted_diameter_mm: Some(diam_mm),
            });
        }
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "[PUMPS]");
    let _ = writeln!(out, ";ID\tNode1\tNode2\tParameters");
    for l in &links {
        if matches!(l.kind, SemanticLinkKind::Pump) {
            let from_uid = l
                .from_node_uid
                .as_ref()
                .ok_or_else(|| format!("水泵 {} 缺少起点节点", l.engine_id))?;
            let to_uid = l
                .to_node_uid
                .as_ref()
                .ok_or_else(|| format!("水泵 {} 缺少终点节点", l.engine_id))?;
            let from_node = node_by_uid
                .get(from_uid.as_str())
                .ok_or_else(|| format!("水泵 {} 起点不存在", l.engine_id))?;
            let to_node = node_by_uid
                .get(to_uid.as_str())
                .ok_or_else(|| format!("水泵 {} 终点不存在", l.engine_id))?;
            let _ = writeln!(
                out,
                "{}\t{}\t{}\tPOWER 10.0",
                l.engine_id, from_node.engine_id, to_node.engine_id
            );
            defaults.push(ExportDefaultEntry {
                object_uid: l.uid.clone(),
                engine_id: l.engine_id.clone(),
                field: "pump_power_kw".into(),
                adopted_value: "10.0".into(),
                reason: "显式默认水泵定功率 10.0 kW".into(),
            });
            bindings.push(ExportBinding {
                object_uid: l.uid.clone(),
                engine_id: l.engine_id.clone(),
                object_kind: "link".into(),
                semantic_kind: "pump".into(),
                sources: l.sources.clone(),
                adopted_length_m: l.adopted_length_m,
                adopted_diameter_mm: None,
            });
        }
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "[VALVES]");
    let _ = writeln!(out, ";ID\tNode1\tNode2\tDiameter\tType\tSetting\tMinorLoss");
    for l in &links {
        if matches!(l.kind, SemanticLinkKind::Valve) {
            let from_uid = l
                .from_node_uid
                .as_ref()
                .ok_or_else(|| format!("阀门 {} 缺少起点节点", l.engine_id))?;
            let to_uid = l
                .to_node_uid
                .as_ref()
                .ok_or_else(|| format!("阀门 {} 缺少终点节点", l.engine_id))?;
            let from_node = node_by_uid
                .get(from_uid.as_str())
                .ok_or_else(|| format!("阀门 {} 起点不存在", l.engine_id))?;
            let to_node = node_by_uid
                .get(to_uid.as_str())
                .ok_or_else(|| format!("阀门 {} 终点不存在", l.engine_id))?;
            let diam_mm = if l.diameter.value.is_missing() {
                defaults.push(ExportDefaultEntry {
                    object_uid: l.uid.clone(),
                    engine_id: l.engine_id.clone(),
                    field: "valve_diameter_mm".into(),
                    adopted_value: "200.00".into(),
                    reason: "阀门缺失口径显式采用默认 200 mm".into(),
                });
                200.0
            } else {
                resolve_export_diameter_mm(l)?
            };
            let _ = writeln!(
                out,
                "{}\t{}\t{}\t{}\tTCV\t0.0\t0.0",
                l.engine_id,
                from_node.engine_id,
                to_node.engine_id,
                fmt_f64(diam_mm, 2)
            );
            bindings.push(ExportBinding {
                object_uid: l.uid.clone(),
                engine_id: l.engine_id.clone(),
                object_kind: "link".into(),
                semantic_kind: "valve".into(),
                sources: l.sources.clone(),
                adopted_length_m: l.adopted_length_m,
                adopted_diameter_mm: Some(diam_mm),
            });
        }
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "[TIMES]");
    let _ = writeln!(out, "Duration\t0:00");
    let _ = writeln!(out, "Hydraulic Timestep\t1:00");
    let _ = writeln!(out, "Report Timestep\t1:00");
    let _ = writeln!(out, "Report Start\t0:00");
    let _ = writeln!(out);

    let _ = writeln!(out, "[REPORT]");
    let _ = writeln!(out, "Status\tNo");
    let _ = writeln!(out, "Summary\tNo");
    let _ = writeln!(out);

    let _ = writeln!(out, "[OPTIONS]");
    let _ = writeln!(out, "Units\t{}", policy.epanet_flow_unit);
    let _ = writeln!(out, "Headloss\tH-W");
    let _ = writeln!(out, "Specific Gravity\t1.0");
    let _ = writeln!(out, "Viscosity\t1.0");
    let _ = writeln!(out, "Trials\t40");
    let _ = writeln!(out, "Accuracy\t0.001");
    let _ = writeln!(out, "Demand Model\tDDA");
    let _ = writeln!(out);

    let _ = writeln!(out, "[COORDINATES]");
    let _ = writeln!(out, ";Node\tX-Coord\tY-Coord");
    for n in &nodes {
        if let Some(pt) = n.engineering_xy {
            let _ = writeln!(
                out,
                "{}\t{}\t{}",
                n.engine_id,
                fmt_f64(pt.x, 3),
                fmt_f64(pt.y, 3)
            );
        }
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "[VERTICES]");
    let _ = writeln!(out, ";Link\tX-Coord\tY-Coord");
    for l in &links {
        if l.vertices_m.len() > 2 {
            for pt in &l.vertices_m[1..l.vertices_m.len() - 1] {
                let _ = writeln!(
                    out,
                    "{}\t{}\t{}",
                    l.engine_id,
                    fmt_f64(pt.x, 3),
                    fmt_f64(pt.y, 3)
                );
            }
        }
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "[END]");

    Ok((out, bindings, defaults, total_length_m))
}

pub(crate) fn verify_epanet_roundtrip(
    graph: &TopologyGraph,
    ep: &EpanetModel,
    bindings: &[ExportBinding],
) -> (usize, usize, usize, usize, Vec<String>) {
    let expected_nodes = bindings.iter().filter(|b| b.object_kind == "node").count();
    let expected_links = bindings.iter().filter(|b| b.object_kind == "link").count();
    let readback_nodes = ep.junctions.len() + ep.reservoirs.len() + ep.tanks.len();
    let readback_links = ep.pipes.len() + ep.pumps.len() + ep.valves.len();
    let mut mismatches = Vec::new();

    if expected_nodes != readback_nodes {
        mismatches.push(format!(
            "节点数量不一致: 导出预期 {expected_nodes} vs 回读 {readback_nodes}"
        ));
    }
    if expected_links != readback_links {
        mismatches.push(format!(
            "管段数量不一致: 导出预期 {expected_links} vs 回读 {readback_links}"
        ));
    }

    let mut pipe_by_id: BTreeMap<String, &crate::model::Pipe> = BTreeMap::new();
    for p in &ep.pipes {
        pipe_by_id.insert(p.id.to_ascii_uppercase(), p);
    }
    let mut node_by_uid: BTreeMap<&str, &crate::hydrograph::topology::GraphNode> = BTreeMap::new();
    for n in &graph.nodes {
        node_by_uid.insert(n.uid.as_str(), n);
    }

    for l in graph.links.iter().filter(|l| !l.excluded) {
        if !matches!(l.kind, SemanticLinkKind::Pipe | SemanticLinkKind::Conduit) {
            continue;
        }
        let key = l.engine_id.as_str().to_ascii_uppercase();
        let Some(p) = pipe_by_id.get(&key) else {
            mismatches.push(format!("回读缺少管段 {}", l.engine_id));
            continue;
        };
        if let Some(exp_len) = l.adopted_length_m
            && (p.length.si.0 - exp_len).abs() > 1e-2
        {
            mismatches.push(format!(
                "管段 {} 管长回读偏差: 预期 {:.3}m vs 回读 {:.3}m",
                l.engine_id, exp_len, p.length.si.0
            ));
        }
        if let Ok(exp_d) = resolve_export_diameter_mm(l)
            && (p.diameter.si.0 - exp_d).abs() > 0.1
        {
            mismatches.push(format!(
                "管段 {} 管径回读偏差: 预期 {:.2}mm vs 回读 {:.2}mm",
                l.engine_id, exp_d, p.diameter.si.0
            ));
        }
        if let Some(fu) = &l.from_node_uid
            && let Some(fn_node) = node_by_uid.get(fu.as_str())
            && !p.from.eq_ignore_ascii_case(fn_node.engine_id.as_str())
        {
            mismatches.push(format!(
                "管段 {} 起点回读不一致: 预期 {} vs 回读 {}",
                l.engine_id, fn_node.engine_id, p.from
            ));
        }
        if let Some(tu) = &l.to_node_uid
            && let Some(tn_node) = node_by_uid.get(tu.as_str())
            && !p.to.eq_ignore_ascii_case(tn_node.engine_id.as_str())
        {
            mismatches.push(format!(
                "管段 {} 终点回读不一致: 预期 {} vs 回读 {}",
                l.engine_id, tn_node.engine_id, p.to
            ));
        }
    }

    (
        expected_nodes,
        readback_nodes,
        expected_links,
        readback_links,
        mismatches,
    )
}
