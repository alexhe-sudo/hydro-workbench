//! Deterministic SWMM `.inp` exporter & readback parity verifier.
//!
//! Respects `LINK_OFFSETS` (`DEPTH` vs `ELEVATION`) and cross-section shapes (`CIRCULAR`,
//! `RECT_CLOSED`, `RECT_OPEN`, `TRAPEZOIDAL`, etc.) without silently coercing culverts to circles.

use crate::hydrograph::export::{
    ExportBinding, ExportDefaultEntry, UnitPolicy, fmt_f64, resolve_export_diameter_mm,
    sorted_active_links, sorted_active_nodes,
};
use crate::hydrograph::semantic::{
    CrossSectionSpec, FieldValue, SemanticLinkKind, SemanticNodeKind, SourcedField,
};
use crate::hydrograph::topology::{GraphLink, GraphNode, TopologyGraph, validate_section_spec};
use crate::model::{Geometry, Shape, SwmmModel};
use crate::units::LinkOffsets;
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
            "{obj_label} {engine_id} {field_name}无效（原文「{raw}」：{reason}），严禁置零、跳过或采用默认值"
        )),
        FieldValue::Conflict { candidates } => Err(format!(
            "{obj_label} {engine_id} 存在 {} 处多来源{field_name}冲突，严禁置零、跳过或采用默认值",
            candidates.len()
        )),
        _ => Ok(()),
    }
}

fn validate_swmm_node_fields(n: &GraphNode) -> crate::Result<()> {
    let id = n.engine_id.as_str();
    ensure_no_invalid_or_conflict("节点", id, "井底高程", &n.invert_or_elevation_m)?;
    ensure_no_invalid_or_conflict("节点", id, "地面高程", &n.ground_elevation_m)?;
    ensure_no_invalid_or_conflict("节点", id, "最大井深", &n.max_depth_m)?;
    ensure_no_invalid_or_conflict("节点", id, "基础需水量", &n.base_demand_lps)?;
    ensure_no_invalid_or_conflict("节点", id, "总水头", &n.total_head_m)?;
    ensure_no_invalid_or_conflict("节点", id, "入流", &n.inflow_cms)?;
    Ok(())
}

fn validate_swmm_link_fields(l: &GraphLink) -> crate::Result<()> {
    let id = l.engine_id.as_str();
    ensure_no_invalid_or_conflict("管渠", id, "声明管长", &l.declared_length_m)?;
    ensure_no_invalid_or_conflict("管渠", id, "糙率", &l.roughness)?;
    ensure_no_invalid_or_conflict("管渠", id, "管径", &l.diameter)?;
    ensure_no_invalid_or_conflict("管渠", id, "断面类型", &l.shape)?;
    ensure_no_invalid_or_conflict("管渠", id, "断面几何规格", &l.section_spec)?;
    ensure_no_invalid_or_conflict("管渠", id, "上游偏移", &l.in_offset)?;
    ensure_no_invalid_or_conflict("管渠", id, "下游偏移", &l.out_offset)?;
    Ok(())
}

fn resolve_swmm_xsection(link: &GraphLink) -> crate::Result<(CrossSectionSpec, Option<f64>)> {
    let shape = match &link.shape.value {
        FieldValue::Known { value } => value.clone(),
        FieldValue::Missing => match &link.section_spec.value {
            FieldValue::Known { value } => value.shape.clone(),
            FieldValue::Missing => Shape::Circular,
            FieldValue::Invalid { raw, reason } => {
                return Err(format!(
                    "管渠 {} 断面几何规格无效（{raw}：{reason}）",
                    link.engine_id
                ));
            }
            FieldValue::Conflict { .. } => {
                return Err(format!("管渠 {} 存在多来源断面几何冲突", link.engine_id));
            }
        },
        FieldValue::Invalid { raw, reason } => {
            return Err(format!(
                "管渠 {} 断面类型无效（{raw}：{reason}）",
                link.engine_id
            ));
        }
        FieldValue::Conflict { .. } => {
            return Err(format!("管渠 {} 存在多来源断面类型冲突", link.engine_id));
        }
    };

    match shape {
        Shape::Circular => {
            let diam_mm = if !link.diameter.value.is_missing() {
                resolve_export_diameter_mm(link)?
            } else if let Some(spec) = link.section_spec.value.known()
                && spec.shape == Shape::Circular
                && spec.geom1_m.is_finite()
                && spec.geom1_m > 0.0
            {
                spec.geom1_m * 1000.0
            } else {
                return Err(format!("圆管 {} 缺少已确认管径", link.engine_id));
            };
            let barrels = link
                .section_spec
                .value
                .known()
                .and_then(|s| s.barrels)
                .unwrap_or(1);
            Ok((
                CrossSectionSpec {
                    shape: Shape::Circular,
                    geom1_m: diam_mm / 1000.0,
                    geom2_m: None,
                    geom3: None,
                    geom4: None,
                    barrels: Some(barrels),
                    raw_text: String::new(),
                },
                Some(diam_mm),
            ))
        }
        Shape::RectClosed | Shape::RectOpen | Shape::Trapezoidal => {
            let spec = link
                .section_spec
                .value
                .known()
                .ok_or_else(|| {
                    format!(
                        "管渠 {} 非圆断面 {:?} 缺少完整几何维度（section_spec），禁止按单一管径填充或硬编码边坡",
                        link.engine_id, shape
                    )
                })?;
            if spec.shape != shape {
                return Err(format!(
                    "管渠 {} 断面类型 {:?} 与断面规格 {:?} 不一致",
                    link.engine_id, shape, spec.shape
                ));
            }
            validate_section_spec(spec)
                .map_err(|e| format!("管渠 {} 非圆断面参数不合法：{e}", link.engine_id))?;
            Ok((spec.clone(), None))
        }
        other => Err(format!(
            "管渠 {} 断面类型 {:?} 尚未配置几何参数，禁止误映射为圆管",
            link.engine_id, other
        )),
    }
}

pub(crate) fn render_swmm_inp(
    graph: &TopologyGraph,
    title: &str,
    policy: &UnitPolicy,
) -> crate::Result<(String, Vec<ExportBinding>, Vec<ExportDefaultEntry>, f64)> {
    let nodes = sorted_active_nodes(graph);
    let links = sorted_active_links(graph);
    if nodes.is_empty() || links.is_empty() {
        return Err("SWMM 导出至少需要 1 个有效节点与 1 条有效管渠".into());
    }

    let offsets_mode = graph.link_offsets_mode.unwrap_or(policy.swmm_link_offsets);
    let mut node_by_uid: BTreeMap<&str, &crate::hydrograph::topology::GraphNode> = BTreeMap::new();
    for n in &nodes {
        validate_swmm_node_fields(n)?;
        node_by_uid.insert(n.uid.as_str(), *n);
    }
    for l in &links {
        validate_swmm_link_fields(l)?;
    }

    let mut out = String::with_capacity(4096);
    let mut bindings = Vec::with_capacity(nodes.len() + links.len());
    let mut defaults = Vec::new();
    let mut total_length_m = 0.0_f64;

    let _ = writeln!(out, "[TITLE]");
    let _ = writeln!(out, "{}", title.replace(['\r', '\n'], " "));
    let _ = writeln!(out);

    let _ = writeln!(out, "[OPTIONS]");
    let _ = writeln!(out, "FLOW_UNITS\t{}", policy.swmm_flow_unit);
    let _ = writeln!(out, "INFILTRATION\tHORTON");
    let _ = writeln!(out, "FLOW_ROUTING\tDYNWAVE");
    let _ = writeln!(
        out,
        "LINK_OFFSETS\t{}",
        match offsets_mode {
            LinkOffsets::Depth => "DEPTH",
            LinkOffsets::Elevation => "ELEVATION",
        }
    );
    let _ = writeln!(out, "MIN_SLOPE\t0");
    let _ = writeln!(out, "ALLOW_PONDING\tNO");
    let _ = writeln!(out, "SKIP_STEADY_STATE\tNO");
    let _ = writeln!(out, "START_DATE\t01/01/2026");
    let _ = writeln!(out, "START_TIME\t00:00:00");
    let _ = writeln!(out, "REPORT_START_DATE\t01/01/2026");
    let _ = writeln!(out, "REPORT_START_TIME\t00:00:00");
    let _ = writeln!(out, "END_DATE\t01/01/2026");
    let _ = writeln!(out, "END_TIME\t02:00:00");
    let _ = writeln!(out, "REPORT_STEP\t00:15:00");
    let _ = writeln!(out, "WET_STEP\t00:05:00");
    let _ = writeln!(out, "DRY_STEP\t01:00:00");
    let _ = writeln!(out, "ROUTING_STEP\t0:00:10");
    let _ = writeln!(out);

    let _ = writeln!(out, "[EVAPORATION]");
    let _ = writeln!(out, "CONSTANT\t0.0");
    let _ = writeln!(out, "DRY_ONLY\tNO");
    let _ = writeln!(out);

    let _ = writeln!(out, "[JUNCTIONS]");
    let _ = writeln!(
        out,
        ";;Name\tElevation\tMaxDepth\tInitDepth\tSurDepth\tAponded"
    );
    for n in &nodes {
        if matches!(n.kind, SemanticNodeKind::Junction) {
            let invert = n
                .invert_or_elevation_m
                .value
                .known()
                .copied()
                .filter(|v| v.is_finite())
                .ok_or_else(|| {
                    format!("检查井 {} 缺少有效井底高程（禁止静默置零）", n.engine_id)
                })?;
            let max_depth = match &n.max_depth_m.value {
                FieldValue::Known { value } => {
                    if !value.is_finite() || *value <= 0.0 {
                        return Err(format!(
                            "检查井 {} 最大井深必须为正有限数（当前 {value}）",
                            n.engine_id
                        ));
                    }
                    *value
                }
                FieldValue::Missing => match &n.ground_elevation_m.value {
                    FieldValue::Known { value: g } => {
                        if !g.is_finite() || *g <= invert {
                            return Err(format!(
                                "检查井 {} 地面标高 ({g}) 不大于井底标高 ({invert})",
                                n.engine_id
                            ));
                        }
                        *g - invert
                    }
                    FieldValue::Missing => {
                        defaults.push(ExportDefaultEntry {
                            object_uid: n.uid.clone(),
                            engine_id: n.engine_id.clone(),
                            field: "max_depth_m".into(),
                            adopted_value: fmt_f64(policy.default_junction_max_depth_m, 3),
                            reason: "无井深或地面高程，显式采用默认井深".into(),
                        });
                        policy.default_junction_max_depth_m
                    }
                    FieldValue::Invalid { raw, reason } => {
                        return Err(format!(
                            "检查井 {} 地面高程无效（{raw}：{reason}）",
                            n.engine_id
                        ));
                    }
                    FieldValue::Conflict { .. } => {
                        return Err(format!("检查井 {} 地面高程冲突", n.engine_id));
                    }
                },
                FieldValue::Invalid { raw, reason } => {
                    return Err(format!(
                        "检查井 {} 井深无效（{raw}：{reason}），禁止采用默认井深",
                        n.engine_id
                    ));
                }
                FieldValue::Conflict { .. } => {
                    return Err(format!("检查井 {} 井深冲突，禁止采用默认井深", n.engine_id));
                }
            };
            let _ = writeln!(
                out,
                "{}\t{}\t{}\t0\t0\t0",
                n.engine_id,
                fmt_f64(invert, 3),
                fmt_f64(max_depth, 3)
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

    let _ = writeln!(out, "[OUTFALLS]");
    let _ = writeln!(out, ";;Name\tElevation\tType\tStageData\tGated\tRouteTo");
    for n in &nodes {
        if matches!(
            n.kind,
            SemanticNodeKind::Outfall | SemanticNodeKind::Reservoir
        ) {
            let invert = n
                .invert_or_elevation_m
                .value
                .known()
                .copied()
                .filter(|v| v.is_finite())
                .ok_or_else(|| format!("排放口 {} 缺少有效高程", n.engine_id))?;
            let _ = writeln!(out, "{}\t{}\tFREE\t\tNO", n.engine_id, fmt_f64(invert, 3));
            bindings.push(ExportBinding {
                object_uid: n.uid.clone(),
                engine_id: n.engine_id.clone(),
                object_kind: "node".into(),
                semantic_kind: "outfall".into(),
                sources: n.sources.clone(),
                adopted_length_m: None,
                adopted_diameter_mm: None,
            });
        }
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "[STORAGE]");
    let _ = writeln!(
        out,
        ";;Name\tElev.\tMaxDepth\tInitDepth\tShape\tCurveName/Params"
    );
    for n in &nodes {
        if matches!(n.kind, SemanticNodeKind::Storage | SemanticNodeKind::Tank) {
            let invert = n
                .invert_or_elevation_m
                .value
                .known()
                .copied()
                .filter(|v| v.is_finite())
                .ok_or_else(|| format!("调蓄池 {} 缺少有效底高程", n.engine_id))?;
            let max_depth = match &n.max_depth_m.value {
                FieldValue::Known { value } if value.is_finite() && *value > 0.0 => *value,
                FieldValue::Missing => {
                    defaults.push(ExportDefaultEntry {
                        object_uid: n.uid.clone(),
                        engine_id: n.engine_id.clone(),
                        field: "max_depth_m".into(),
                        adopted_value: fmt_f64(policy.default_junction_max_depth_m, 3),
                        reason: "调蓄池缺失水深，显式采用默认井深".into(),
                    });
                    policy.default_junction_max_depth_m
                }
                FieldValue::Known { value } => {
                    return Err(format!(
                        "调蓄池 {} 最大水深必须为正有限数（当前 {value}）",
                        n.engine_id
                    ));
                }
                FieldValue::Invalid { raw, reason } => {
                    return Err(format!(
                        "调蓄池 {} 最大水深无效（{raw}：{reason}）",
                        n.engine_id
                    ));
                }
                FieldValue::Conflict { .. } => {
                    return Err(format!("调蓄池 {} 存在多来源水深冲突", n.engine_id));
                }
            };
            let _ = writeln!(
                out,
                "{}\t{}\t{}\t0\tFUNCTIONAL\t0\t0\t100",
                n.engine_id,
                fmt_f64(invert, 3),
                fmt_f64(max_depth, 3)
            );
            bindings.push(ExportBinding {
                object_uid: n.uid.clone(),
                engine_id: n.engine_id.clone(),
                object_kind: "node".into(),
                semantic_kind: "storage".into(),
                sources: n.sources.clone(),
                adopted_length_m: None,
                adopted_diameter_mm: None,
            });
        }
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "[CONDUITS]");
    let _ = writeln!(
        out,
        ";;Name\tFromNode\tToNode\tLength\tRoughness\tInOffset\tOutOffset\tInitFlow\tMaxFlow"
    );
    let mut xsections_lines: Vec<String> = Vec::new();
    for l in &links {
        if matches!(l.kind, SemanticLinkKind::Conduit | SemanticLinkKind::Pipe) {
            let from_uid = l
                .from_node_uid
                .as_ref()
                .ok_or_else(|| format!("管渠 {} 缺少上游节点", l.engine_id))?;
            let to_uid = l
                .to_node_uid
                .as_ref()
                .ok_or_else(|| format!("管渠 {} 缺少下游节点", l.engine_id))?;
            let from_node = node_by_uid
                .get(from_uid.as_str())
                .ok_or_else(|| format!("管渠 {} 上游节点不存在", l.engine_id))?;
            let to_node = node_by_uid
                .get(to_uid.as_str())
                .ok_or_else(|| format!("管渠 {} 下游节点不存在", l.engine_id))?;
            let length_m = l
                .adopted_length_m
                .filter(|v| v.is_finite() && *v > 0.0)
                .ok_or_else(|| format!("管渠 {} 缺少有效正管长", l.engine_id))?;
            let (xsec_spec, adopted_diam_mm) = resolve_swmm_xsection(l)?;
            let roughness = match &l.roughness.value {
                FieldValue::Known { value } if value.is_finite() && *value > 0.0 => *value,
                FieldValue::Missing => {
                    defaults.push(ExportDefaultEntry {
                        object_uid: l.uid.clone(),
                        engine_id: l.engine_id.clone(),
                        field: "roughness_manning_n".into(),
                        adopted_value: fmt_f64(policy.default_swmm_n, 4),
                        reason: "显式默认曼宁糙率 n".into(),
                    });
                    policy.default_swmm_n
                }
                FieldValue::Known { value } => {
                    return Err(format!(
                        "管渠 {} 曼宁糙率必须为正有限数（当前 {value}），禁止采用默认值",
                        l.engine_id
                    ));
                }
                FieldValue::Invalid { raw, reason } => {
                    return Err(format!(
                        "管渠 {} 曼宁糙率无效（{raw}：{reason}），禁止采用默认值",
                        l.engine_id
                    ));
                }
                FieldValue::Conflict { .. } => {
                    return Err(format!(
                        "管渠 {} 存在多来源糙率冲突，禁止采用默认值",
                        l.engine_id
                    ));
                }
            };
            let in_off = match &l.in_offset.value {
                FieldValue::Known { value } if value.is_finite() => fmt_f64(*value, 3),
                FieldValue::Missing => match offsets_mode {
                    LinkOffsets::Depth => "0.000".into(),
                    LinkOffsets::Elevation => from_node
                        .invert_or_elevation_m
                        .value
                        .known()
                        .map(|v| fmt_f64(*v, 3))
                        .unwrap_or_else(|| "*".into()),
                },
                FieldValue::Known { value } => {
                    return Err(format!(
                        "管渠 {} 上游偏移非有限数值（{value}），禁止置零",
                        l.engine_id
                    ));
                }
                FieldValue::Invalid { raw, reason } => {
                    return Err(format!(
                        "管渠 {} 上游偏移无效（{raw}：{reason}），禁止置零",
                        l.engine_id
                    ));
                }
                FieldValue::Conflict { .. } => {
                    return Err(format!("管渠 {} 上游偏移冲突，禁止置零", l.engine_id));
                }
            };
            let out_off = match &l.out_offset.value {
                FieldValue::Known { value } if value.is_finite() => fmt_f64(*value, 3),
                FieldValue::Missing => match offsets_mode {
                    LinkOffsets::Depth => "0.000".into(),
                    LinkOffsets::Elevation => to_node
                        .invert_or_elevation_m
                        .value
                        .known()
                        .map(|v| fmt_f64(*v, 3))
                        .unwrap_or_else(|| "*".into()),
                },
                FieldValue::Known { value } => {
                    return Err(format!(
                        "管渠 {} 下游偏移非有限数值（{value}），禁止置零",
                        l.engine_id
                    ));
                }
                FieldValue::Invalid { raw, reason } => {
                    return Err(format!(
                        "管渠 {} 下游偏移无效（{raw}：{reason}），禁止置零",
                        l.engine_id
                    ));
                }
                FieldValue::Conflict { .. } => {
                    return Err(format!("管渠 {} 下游偏移冲突，禁止置零", l.engine_id));
                }
            };
            total_length_m += length_m;
            let _ = writeln!(
                out,
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t0\t0",
                l.engine_id,
                from_node.engine_id,
                to_node.engine_id,
                fmt_f64(length_m, 3),
                fmt_f64(roughness, 4),
                in_off,
                out_off
            );

            let barrels = xsec_spec.barrels.unwrap_or(1);
            let xsec_line = match &xsec_spec.shape {
                Shape::Circular => format!(
                    "{}\tCIRCULAR\t{}\t0\t0\t0\t{}",
                    l.engine_id,
                    fmt_f64(xsec_spec.geom1_m, 4),
                    barrels
                ),
                Shape::RectClosed => format!(
                    "{}\tRECT_CLOSED\t{}\t{}\t0\t0\t{}",
                    l.engine_id,
                    fmt_f64(xsec_spec.geom1_m, 4),
                    fmt_f64(xsec_spec.geom2_m.unwrap_or(0.0), 4),
                    barrels
                ),
                Shape::RectOpen => format!(
                    "{}\tRECT_OPEN\t{}\t{}\t0\t0\t{}",
                    l.engine_id,
                    fmt_f64(xsec_spec.geom1_m, 4),
                    fmt_f64(xsec_spec.geom2_m.unwrap_or(0.0), 4),
                    barrels
                ),
                Shape::Trapezoidal => format!(
                    "{}\tTRAPEZOIDAL\t{}\t{}\t{}\t{}\t{}",
                    l.engine_id,
                    fmt_f64(xsec_spec.geom1_m, 4),
                    fmt_f64(xsec_spec.geom2_m.unwrap_or(0.0), 4),
                    fmt_f64(xsec_spec.geom3.unwrap_or(0.0), 4),
                    fmt_f64(xsec_spec.geom4.unwrap_or(0.0), 4),
                    barrels
                ),
                other => {
                    return Err(format!(
                        "管渠 {} 断面类型 {:?} 尚未配置几何参数，禁止误映射为圆管",
                        l.engine_id, other
                    ));
                }
            };
            xsections_lines.push(xsec_line);
            bindings.push(ExportBinding {
                object_uid: l.uid.clone(),
                engine_id: l.engine_id.clone(),
                object_kind: "link".into(),
                semantic_kind: "conduit".into(),
                sources: l.sources.clone(),
                adopted_length_m: Some(length_m),
                adopted_diameter_mm: adopted_diam_mm,
            });
        }
    }
    let _ = writeln!(out);

    let _ = writeln!(out, "[XSECTIONS]");
    let _ = writeln!(out, ";;Link\tShape\tGeom1\tGeom2\tGeom3\tGeom4\tBarrels");
    for line in &xsections_lines {
        let _ = writeln!(out, "{line}");
    }
    let _ = writeln!(out);

    let mut inflow_entries: Vec<(&GraphNode, f64)> = Vec::new();
    for n in &nodes {
        match &n.inflow_cms.value {
            FieldValue::Missing => {}
            FieldValue::Known { value } if value.is_finite() && *value >= 0.0 => {
                if *value > 0.0 {
                    inflow_entries.push((n, *value));
                }
            }
            FieldValue::Known { value } => {
                return Err(format!(
                    "节点 {} 入流数值非法（{value}），禁止跳过或置零",
                    n.engine_id
                ));
            }
            FieldValue::Invalid { raw, reason } => {
                return Err(format!(
                    "节点 {} 入流无效（{raw}：{reason}），禁止跳过或置零",
                    n.engine_id
                ));
            }
            FieldValue::Conflict { .. } => {
                return Err(format!(
                    "节点 {} 存在多来源入流冲突，禁止跳过或置零",
                    n.engine_id
                ));
            }
        }
    }
    if !inflow_entries.is_empty() {
        let _ = writeln!(out, "[INFLOWS]");
        let _ = writeln!(
            out,
            ";;Node\tConstituent\tTimeSeries\tType\tMfactor\tSfactor\tBaseline"
        );
        for (n, q) in inflow_entries {
            let _ = writeln!(
                out,
                "{}\tFLOW\t\"\"\tFLOW\t1.0\t1.0\t{}",
                n.engine_id,
                fmt_f64(q, 5)
            );
        }
        let _ = writeln!(out);
    }

    let _ = writeln!(out, "[REPORT]");
    let _ = writeln!(out, "INPUT\tNO");
    let _ = writeln!(out, "CONTROLS\tNO");
    let _ = writeln!(out, "SUBCATCHMENTS\tALL");
    let _ = writeln!(out, "NODES\tALL");
    let _ = writeln!(out, "LINKS\tALL");
    let _ = writeln!(out);

    let _ = writeln!(out, "[COORDINATES]");
    let _ = writeln!(out, ";;Node\tX-Coord\tY-Coord");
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
    let _ = writeln!(out, ";;Link\tX-Coord\tY-Coord");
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

    Ok((out, bindings, defaults, total_length_m))
}

pub(crate) fn verify_swmm_roundtrip(
    graph: &TopologyGraph,
    sw: &SwmmModel,
    bindings: &[ExportBinding],
) -> (usize, usize, usize, usize, Vec<String>) {
    let expected_nodes = bindings.iter().filter(|b| b.object_kind == "node").count();
    let expected_links = bindings.iter().filter(|b| b.object_kind == "link").count();
    let readback_nodes = sw.junctions.len() + sw.outfalls.len() + sw.storage.len();
    let readback_links = sw.conduits.len() + sw.pumps.len() + sw.orifices.len() + sw.weirs.len();
    let mut mismatches = Vec::new();

    if expected_nodes != readback_nodes {
        mismatches.push(format!(
            "节点数量不一致: 导出预期 {expected_nodes} vs 回读 {readback_nodes}"
        ));
    }
    if expected_links != readback_links {
        mismatches.push(format!(
            "管渠数量不一致: 导出预期 {expected_links} vs 回读 {readback_links}"
        ));
    }

    let mut conduit_by_id: BTreeMap<String, &crate::model::Conduit> = BTreeMap::new();
    for c in &sw.conduits {
        conduit_by_id.insert(c.id.to_ascii_uppercase(), c);
    }
    let mut xsec_by_id: BTreeMap<String, &crate::model::CrossSection> = BTreeMap::new();
    for x in &sw.xsections {
        xsec_by_id.insert(x.id.to_ascii_uppercase(), x);
    }
    let mut node_by_uid: BTreeMap<&str, &crate::hydrograph::topology::GraphNode> = BTreeMap::new();
    for n in &graph.nodes {
        node_by_uid.insert(n.uid.as_str(), n);
    }

    for l in graph.links.iter().filter(|l| !l.excluded) {
        if !matches!(l.kind, SemanticLinkKind::Conduit | SemanticLinkKind::Pipe) {
            continue;
        }
        let key = l.engine_id.as_str().to_ascii_uppercase();
        let Some(c) = conduit_by_id.get(&key) else {
            mismatches.push(format!("回读缺少管渠 {}", l.engine_id));
            continue;
        };
        if let Some(exp_len) = l.adopted_length_m
            && (c.length.si.0 - exp_len).abs() > 1e-2
        {
            mismatches.push(format!(
                "管渠 {} 管长回读偏差: 预期 {:.3}m vs 回读 {:.3}m",
                l.engine_id, exp_len, c.length.si.0
            ));
        }
        let Some(xsec) = xsec_by_id.get(&key) else {
            mismatches.push(format!("管渠 {} 缺少回读断面 XSECTIONS", l.engine_id));
            continue;
        };
        match resolve_swmm_xsection(l) {
            Ok((exp_spec, _)) => {
                if xsec.shape != exp_spec.shape {
                    mismatches.push(format!(
                        "管渠 {} 断面类型回读不一致: 预期 {:?} vs 回读 {:?}",
                        l.engine_id, exp_spec.shape, xsec.shape
                    ));
                }
                match &exp_spec.shape {
                    Shape::Circular => {
                        let exp_mm = exp_spec.geom1_m * 1000.0;
                        let rb_mm = match xsec.geom1.si {
                            Geometry::Diameter(d) => Some(d.0),
                            Geometry::Length(len_m) => Some(len_m.0 * 1000.0),
                            _ => None,
                        };
                        match rb_mm {
                            Some(rb) if (rb - exp_mm).abs() <= 0.5 => {}
                            Some(rb) => mismatches.push(format!(
                                "管渠 {} 圆管直径回读偏差: 预期 {:.2}mm vs 回读 {:.2}mm",
                                l.engine_id, exp_mm, rb
                            )),
                            None => mismatches.push(format!(
                                "管渠 {} 圆管 geom1 回读类型不匹配: {:?}",
                                l.engine_id, xsec.geom1.si
                            )),
                        }
                    }
                    Shape::RectClosed | Shape::RectOpen => {
                        verify_xsec_length(
                            &mut mismatches,
                            l.engine_id.as_str(),
                            "geom1",
                            &xsec.geom1.si,
                            exp_spec.geom1_m,
                        );
                        let exp_g2 = exp_spec.geom2_m.unwrap_or(0.0);
                        match &xsec.geom2 {
                            Some(r2) => verify_xsec_length(
                                &mut mismatches,
                                l.engine_id.as_str(),
                                "geom2",
                                &r2.si,
                                exp_g2,
                            ),
                            None => mismatches.push(format!(
                                "管渠 {} 矩形断面缺少回读 geom2（预期 {:.4}m）",
                                l.engine_id, exp_g2
                            )),
                        }
                        verify_xsec_optional_scalar(
                            &mut mismatches,
                            l.engine_id.as_str(),
                            "geom3",
                            xsec.geom3.as_ref().map(|r| &r.si),
                            exp_spec.geom3.unwrap_or(0.0),
                        );
                        verify_xsec_optional_scalar(
                            &mut mismatches,
                            l.engine_id.as_str(),
                            "geom4",
                            xsec.geom4.as_ref().map(|r| &r.si),
                            exp_spec.geom4.unwrap_or(0.0),
                        );
                    }
                    Shape::Trapezoidal => {
                        verify_xsec_length(
                            &mut mismatches,
                            l.engine_id.as_str(),
                            "geom1",
                            &xsec.geom1.si,
                            exp_spec.geom1_m,
                        );
                        let exp_g2 = exp_spec.geom2_m.unwrap_or(0.0);
                        match &xsec.geom2 {
                            Some(r2) => verify_xsec_length(
                                &mut mismatches,
                                l.engine_id.as_str(),
                                "geom2",
                                &r2.si,
                                exp_g2,
                            ),
                            None => mismatches.push(format!(
                                "管渠 {} 梯形断面缺少回读 geom2（预期 {:.4}m）",
                                l.engine_id, exp_g2
                            )),
                        }
                        let exp_g3 = exp_spec.geom3.unwrap_or(0.0);
                        match &xsec.geom3 {
                            Some(r3) => verify_xsec_slope(
                                &mut mismatches,
                                l.engine_id.as_str(),
                                "geom3",
                                &r3.si,
                                exp_g3,
                            ),
                            None => mismatches.push(format!(
                                "管渠 {} 梯形断面缺少回读 geom3（预期 {:.4}）",
                                l.engine_id, exp_g3
                            )),
                        }
                        let exp_g4 = exp_spec.geom4.unwrap_or(0.0);
                        match &xsec.geom4 {
                            Some(r4) => verify_xsec_slope(
                                &mut mismatches,
                                l.engine_id.as_str(),
                                "geom4",
                                &r4.si,
                                exp_g4,
                            ),
                            None => mismatches.push(format!(
                                "管渠 {} 梯形断面缺少回读 geom4（预期 {:.4}）",
                                l.engine_id, exp_g4
                            )),
                        }
                    }
                    _ => {}
                }
            }
            Err(err) => mismatches.push(err),
        }
        if let Some(fu) = &l.from_node_uid
            && let Some(fn_node) = node_by_uid.get(fu.as_str())
            && !c.from.eq_ignore_ascii_case(fn_node.engine_id.as_str())
        {
            mismatches.push(format!(
                "管渠 {} 上游节点回读不一致: 预期 {} vs 回读 {}",
                l.engine_id, fn_node.engine_id, c.from
            ));
        }
        if let Some(tu) = &l.to_node_uid
            && let Some(tn_node) = node_by_uid.get(tu.as_str())
            && !c.to.eq_ignore_ascii_case(tn_node.engine_id.as_str())
        {
            mismatches.push(format!(
                "管渠 {} 下游节点回读不一致: 预期 {} vs 回读 {}",
                l.engine_id, tn_node.engine_id, c.to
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

fn verify_xsec_length(
    mismatches: &mut Vec<String>,
    engine_id: &str,
    field: &str,
    geom: &Geometry,
    expected_m: f64,
) {
    match geom {
        Geometry::Length(len_m) => {
            if (len_m.0 - expected_m).abs() > 1e-3 {
                mismatches.push(format!(
                    "管渠 {} 断面 {field} 回读偏差: 预期 {:.4}m vs 回读 {:.4}m",
                    engine_id, expected_m, len_m.0
                ));
            }
        }
        other => mismatches.push(format!(
            "管渠 {} 断面 {field} 回读类型非 Length: {:?}",
            engine_id, other
        )),
    }
}

fn verify_xsec_slope(
    mismatches: &mut Vec<String>,
    engine_id: &str,
    field: &str,
    geom: &Geometry,
    expected: f64,
) {
    match geom {
        Geometry::Slope(r) | Geometry::Scalar(r) => {
            if (r.0 - expected).abs() > 1e-3 {
                mismatches.push(format!(
                    "管渠 {} 断面 {field} 回读偏差: 预期 {:.4} vs 回读 {:.4}",
                    engine_id, expected, r.0
                ));
            }
        }
        other => mismatches.push(format!(
            "管渠 {} 断面 {field} 回读类型非 Slope: {:?}",
            engine_id, other
        )),
    }
}

fn verify_xsec_optional_scalar(
    mismatches: &mut Vec<String>,
    engine_id: &str,
    field: &str,
    geom: Option<&Geometry>,
    expected: f64,
) {
    if let Some(g) = geom {
        let actual = match g {
            Geometry::Scalar(r) | Geometry::Slope(r) => Some(r.0),
            Geometry::Length(l) => Some(l.0),
            _ => None,
        };
        if let Some(val) = actual
            && (val - expected).abs() > 1e-3
        {
            mismatches.push(format!(
                "管渠 {} 断面 {field} 回读偏差: 预期 {:.4} vs 回读 {:.4}",
                engine_id, expected, val
            ));
        }
    } else if expected.abs() > 1e-3 {
        mismatches.push(format!(
            "管渠 {} 断面缺少回读 {field}（预期 {:.4}）",
            engine_id, expected
        ));
    }
}
