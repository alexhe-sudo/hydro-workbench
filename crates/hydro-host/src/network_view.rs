//! 桌面端地图与属性面板所需的只读管网拓扑与水力结果视图组装。
//!
//! 坐标系处理原则：
//! 1. 原始工程坐标始终保留在 `raw_coord` 中，悬停和检查面板直接展示真实坐标；
//! 2. `map_coord` 面向 MapLibre GL：真实城市 WGS84 坐标直接沿用；平面工程坐标保形线性
//!    归一化到赤道附近 `[-0.12, 0.12]`（墨卡托无拉伸畸变）；缺少 `[COORDINATES]` 的模型
//!    按源节点 BFS 分层生成确定性拓扑布局，并显式标示 `SyntheticLayout`。

use crate::protocol::{Facts, SwmmFacts};
use hydro_domain::model::{Coordinate, EpanetModel, HydroModel, PipeStatus, Shape, SwmmModel};
use hydro_domain::units::{FOOT_M, Ratio, SwmmFlowUnit};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

/// 地图坐标系来源模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoordMode {
    Geographic,
    NormalizedPlanar,
    SyntheticLayout,
}

/// 节点水力时程采样点。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimePoint {
    pub time_seconds: i32,
    pub value: f64,
}

/// 单个管网节点的地图与结果视图。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NetworkNodeView {
    pub id: String,
    pub kind: String,
    pub map_coord: [f64; 2],
    pub raw_coord: Option<[f64; 2]>,
    pub elevation_m: Option<f64>,
    pub base_demand_raw: Option<String>,
    pub base_demand_m3s: Option<f64>,
    pub max_depth_m: Option<f64>,
    pub tags: Vec<String>,
    pub min_pressure_mpa: Option<f64>,
    pub max_pressure_mpa: Option<f64>,
    pub min_delivered_demand_m3s: Option<f64>,
    pub max_depth_result_m: Option<f64>,
    pub max_flooding_m3s: Option<f64>,
    pub is_extreme_target: bool,
    pub pressure_series_mpa: Vec<TimePoint>,
}

/// 单个管段/连接的地图与结果视图。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NetworkLinkView {
    pub id: String,
    pub kind: String,
    pub from: String,
    pub to: String,
    pub coordinates: Vec<[f64; 2]>,
    pub length_m: Option<f64>,
    pub diameter_mm: Option<f64>,
    pub shape: Option<String>,
    pub roughness_raw: Option<String>,
    pub status: Option<String>,
    pub tags: Vec<String>,
    pub max_velocity_ms: Option<f64>,
    /// SWMM 严格相对水深充满度 h/D（永不混用 wetted_area_ratio）。
    pub max_relative_depth: Option<f64>,
    pub is_extreme_target: bool,
}

/// 完整工况管网视图。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScenarioNetworkView {
    pub project_id: String,
    pub scenario_id: String,
    pub scenario_name: String,
    pub engine: String,
    pub unit_system: String,
    pub flow_unit: String,
    pub headloss_or_routing: String,
    pub coord_mode: CoordMode,
    pub coord_note: String,
    pub bounds: [[f64; 2]; 2],
    pub has_results: bool,
    pub latest_run_id: Option<String>,
    pub extreme_source_label: Option<String>,
    pub nodes: Vec<NetworkNodeView>,
    pub links: Vec<NetworkLinkView>,
    pub warnings: Vec<String>,
}

struct RawNode {
    id: String,
    kind: &'static str,
    is_source: bool,
    elevation_m: Option<f64>,
    base_demand_raw: Option<String>,
    base_demand_m3s: Option<f64>,
    max_depth_m: Option<f64>,
}

struct RawLink {
    id: String,
    kind: &'static str,
    from: String,
    to: String,
    length_m: Option<f64>,
    diameter_mm: Option<f64>,
    shape: Option<String>,
    roughness_raw: Option<String>,
    status: Option<String>,
}

/// 公共几何提取产物：供 JSON `network-view` 与二进制 `network-geometry` 共享同一套
/// 坐标投影、拓扑顺序与对象索引，避免双套实现漂移。
#[derive(Debug, Clone)]
pub struct ExtractedNode {
    pub id: String,
    pub kind: &'static str,
    pub map_coord: [f64; 2],
    pub raw_coord: Option<[f64; 2]>,
    pub elevation_m: Option<f64>,
    pub base_demand_raw: Option<String>,
    pub base_demand_m3s: Option<f64>,
    pub max_depth_m: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct ExtractedLink {
    pub id: String,
    pub kind: &'static str,
    pub from: String,
    pub to: String,
    pub from_index: u32,
    pub to_index: u32,
    pub length_m: Option<f64>,
    pub diameter_mm: Option<f64>,
    pub shape: Option<String>,
    pub roughness_raw: Option<String>,
    pub status: Option<String>,
    pub is_circular: bool,
}

#[derive(Debug, Clone)]
pub struct ExtractedNetworkGeometry {
    pub engine: &'static str,
    pub unit_system: String,
    pub flow_unit: String,
    pub headloss_or_routing: String,
    pub coord_mode: CoordMode,
    pub coord_note: String,
    pub bounds: [[f64; 2]; 2],
    pub nodes: Vec<ExtractedNode>,
    pub links: Vec<ExtractedLink>,
    /// Optional per-link intermediate polyline vertices in `map_coord` space (1:1 with `links`).
    pub link_vertices: Vec<Vec<[f64; 2]>>,
}

/// 从 `HydroModel` 直接提取确定性顺序的静态几何与拓扑索引（绝不依赖 `HashMap` 遍历顺序，
/// 也不读取 `facts.json`）。
pub fn extract_network_geometry(model: &HydroModel) -> ExtractedNetworkGeometry {
    extract_network_geometry_inner(model, None)
}

/// 从 `InpDocument` + `HydroModel` 提取静态几何、拓扑索引以及 `[VERTICES]` 中间折线顶点。
pub fn extract_network_geometry_from_doc(
    doc: &hydro_domain::inp::InpDocument,
    model: &HydroModel,
) -> ExtractedNetworkGeometry {
    let mut raw_vertices: HashMap<String, Vec<[f64; 2]>> = HashMap::new();
    for row in doc.rows("VERTICES") {
        let Some(link_id) = row.field(0) else {
            continue;
        };
        let (Some(xs), Some(ys)) = (row.field(1), row.field(2)) else {
            continue;
        };
        if let (Ok(x), Ok(y)) = (xs.parse::<f64>(), ys.parse::<f64>())
            && x.is_finite()
            && y.is_finite()
        {
            raw_vertices
                .entry(link_id.to_ascii_uppercase())
                .or_default()
                .push([x, y]);
        }
    }
    extract_network_geometry_inner(model, Some(&raw_vertices))
}

fn extract_network_geometry_inner(
    model: &HydroModel,
    raw_link_vertices: Option<&HashMap<String, Vec<[f64; 2]>>>,
) -> ExtractedNetworkGeometry {
    match model {
        HydroModel::Epanet(epanet) => {
            let mut raw_nodes = Vec::with_capacity(
                epanet.junctions.len() + epanet.reservoirs.len() + epanet.tanks.len(),
            );
            for j in &epanet.junctions {
                raw_nodes.push(RawNode {
                    id: j.id.clone(),
                    kind: "junction",
                    is_source: false,
                    elevation_m: Some(j.elevation.si.0),
                    base_demand_raw: j.demand.as_ref().map(|d| d.raw.clone()),
                    base_demand_m3s: j.demand.as_ref().map(|d| d.si.0),
                    max_depth_m: None,
                });
            }
            for r in &epanet.reservoirs {
                raw_nodes.push(RawNode {
                    id: r.id.clone(),
                    kind: "reservoir",
                    is_source: true,
                    elevation_m: Some(r.head.si.0),
                    base_demand_raw: None,
                    base_demand_m3s: None,
                    max_depth_m: None,
                });
            }
            for t in &epanet.tanks {
                raw_nodes.push(RawNode {
                    id: t.id.clone(),
                    kind: "tank",
                    is_source: true,
                    elevation_m: Some(t.elevation.si.0),
                    base_demand_raw: None,
                    base_demand_m3s: None,
                    max_depth_m: Some(t.max_level.si.0),
                });
            }
            let mut raw_links =
                Vec::with_capacity(epanet.pipes.len() + epanet.pumps.len() + epanet.valves.len());
            for p in &epanet.pipes {
                raw_links.push(RawLink {
                    id: p.id.clone(),
                    kind: "pipe",
                    from: p.from.clone(),
                    to: p.to.clone(),
                    length_m: Some(p.length.si.0),
                    diameter_mm: Some(p.diameter.si.0),
                    shape: Some("CIRCULAR".to_owned()),
                    roughness_raw: Some(p.roughness.raw.clone()),
                    status: Some(match p.status {
                        Some(PipeStatus::Closed) => "CLOSED".to_owned(),
                        Some(PipeStatus::CheckValve) => "CV".to_owned(),
                        Some(PipeStatus::Open) | None => "OPEN".to_owned(),
                    }),
                });
            }
            for p in &epanet.pumps {
                raw_links.push(RawLink {
                    id: p.id.clone(),
                    kind: "pump",
                    from: p.from.clone(),
                    to: p.to.clone(),
                    length_m: None,
                    diameter_mm: None,
                    shape: None,
                    roughness_raw: p.head_curve.clone(),
                    status: None,
                });
            }
            for v in &epanet.valves {
                raw_links.push(RawLink {
                    id: v.id.clone(),
                    kind: "valve",
                    from: v.from.clone(),
                    to: v.to.clone(),
                    length_m: None,
                    diameter_mm: Some(v.diameter.si.0),
                    shape: Some(format!("{:?}", v.kind).to_ascii_uppercase()),
                    roughness_raw: Some(v.setting.raw.clone()),
                    status: None,
                });
            }
            finalize_extracted_geometry(
                "epanet",
                format!("{:?}", epanet.options.units.system()),
                format!("{:?}", epanet.options.units),
                format!("{:?}", epanet.options.headloss),
                raw_nodes,
                raw_links,
                &epanet.coordinates,
                raw_link_vertices,
            )
        }
        HydroModel::Swmm(swmm) => {
            let mut raw_nodes =
                Vec::with_capacity(swmm.junctions.len() + swmm.storage.len() + swmm.outfalls.len());
            for j in &swmm.junctions {
                raw_nodes.push(RawNode {
                    id: j.id.clone(),
                    kind: "junction",
                    is_source: false,
                    elevation_m: Some(j.invert.si.0),
                    base_demand_raw: None,
                    base_demand_m3s: None,
                    max_depth_m: j.max_depth.as_ref().map(|d| d.si.0),
                });
            }
            for s in &swmm.storage {
                raw_nodes.push(RawNode {
                    id: s.id.clone(),
                    kind: "storage",
                    is_source: false,
                    elevation_m: Some(s.invert.si.0),
                    base_demand_raw: None,
                    base_demand_m3s: None,
                    max_depth_m: Some(s.max_depth.si.0),
                });
            }
            for o in &swmm.outfalls {
                raw_nodes.push(RawNode {
                    id: o.id.clone(),
                    kind: "outfall",
                    is_source: false,
                    elevation_m: Some(o.invert.si.0),
                    base_demand_raw: None,
                    base_demand_m3s: None,
                    max_depth_m: None,
                });
            }
            let xsec_by_id: HashMap<String, (&Shape, Option<f64>)> = swmm
                .xsections
                .iter()
                .map(|x| {
                    (
                        x.id.to_ascii_uppercase(),
                        (&x.shape, x.diameter().map(|d| d.0)),
                    )
                })
                .collect();
            let mut raw_links = Vec::with_capacity(
                swmm.conduits.len() + swmm.pumps.len() + swmm.orifices.len() + swmm.weirs.len(),
            );
            for c in &swmm.conduits {
                let key = c.id.to_ascii_uppercase();
                let (shape, diameter_mm) = xsec_by_id
                    .get(&key)
                    .map(|(s, d)| (Some(format!("{s:?}")), *d))
                    .unwrap_or((None, None));
                raw_links.push(RawLink {
                    id: c.id.clone(),
                    kind: "conduit",
                    from: c.from.clone(),
                    to: c.to.clone(),
                    length_m: Some(c.length.si.0),
                    diameter_mm,
                    shape,
                    roughness_raw: Some(c.roughness.raw.clone()),
                    status: None,
                });
            }
            for p in &swmm.pumps {
                raw_links.push(RawLink {
                    id: p.id.clone(),
                    kind: "pump",
                    from: p.from.clone(),
                    to: p.to.clone(),
                    length_m: None,
                    diameter_mm: None,
                    shape: None,
                    roughness_raw: Some(p.curve.clone()),
                    status: p.status.clone(),
                });
            }
            for o in &swmm.orifices {
                raw_links.push(RawLink {
                    id: o.id.clone(),
                    kind: "orifice",
                    from: o.from.clone(),
                    to: o.to.clone(),
                    length_m: None,
                    diameter_mm: None,
                    shape: Some(o.kind.clone()),
                    roughness_raw: None,
                    status: None,
                });
            }
            for w in &swmm.weirs {
                raw_links.push(RawLink {
                    id: w.id.clone(),
                    kind: "weir",
                    from: w.from.clone(),
                    to: w.to.clone(),
                    length_m: None,
                    diameter_mm: None,
                    shape: Some(w.kind.clone()),
                    roughness_raw: None,
                    status: None,
                });
            }
            finalize_extracted_geometry(
                "swmm",
                format!("{:?}", swmm.options.flow_units.system()),
                format!("{:?}", swmm.options.flow_units),
                swmm.options
                    .flow_routing
                    .clone()
                    .unwrap_or_else(|| "KINWAVE".to_owned()),
                raw_nodes,
                raw_links,
                &swmm.coordinates,
                raw_link_vertices,
            )
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn finalize_extracted_geometry(
    engine: &'static str,
    unit_system: String,
    flow_unit: String,
    headloss_or_routing: String,
    raw_nodes: Vec<RawNode>,
    raw_links: Vec<RawLink>,
    coordinates: &[Coordinate],
    raw_link_vertices: Option<&HashMap<String, Vec<[f64; 2]>>>,
) -> ExtractedNetworkGeometry {
    let (coord_mode, coord_note, raw_coords, map_coords, mut bounds, transform) =
        resolve_coordinates_with_transform(&raw_nodes, &raw_links, coordinates);
    let mut node_index_by_key: HashMap<String, u32> = HashMap::with_capacity(raw_nodes.len());
    let mut nodes = Vec::with_capacity(raw_nodes.len());
    for (idx, n) in raw_nodes.into_iter().enumerate() {
        let key = n.id.to_ascii_uppercase();
        node_index_by_key.entry(key.clone()).or_insert(idx as u32);
        nodes.push(ExtractedNode {
            id: n.id,
            kind: n.kind,
            map_coord: map_coords.get(&key).copied().unwrap_or([0.0, 0.0]),
            raw_coord: raw_coords.get(&key).copied(),
            elevation_m: n.elevation_m,
            base_demand_raw: n.base_demand_raw,
            base_demand_m3s: n.base_demand_m3s,
            max_depth_m: n.max_depth_m,
        });
    }
    let mut links = Vec::with_capacity(raw_links.len());
    let mut link_vertices = Vec::with_capacity(raw_links.len());
    let mut all_vertex_coords: Vec<[f64; 2]> = Vec::new();
    for l in raw_links {
        let key = l.id.to_ascii_uppercase();
        let from_index = node_index_by_key
            .get(&l.from.to_ascii_uppercase())
            .copied()
            .unwrap_or(u32::MAX);
        let to_index = node_index_by_key
            .get(&l.to.to_ascii_uppercase())
            .copied()
            .unwrap_or(u32::MAX);
        let is_circular = l
            .shape
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("CIRCULAR"));
        let projected_verts: Vec<[f64; 2]> = raw_link_vertices
            .and_then(|m| m.get(&key))
            .map(|pts| {
                pts.iter()
                    .filter_map(|&pt| transform.project(pt))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        all_vertex_coords.extend_from_slice(&projected_verts);
        link_vertices.push(projected_verts);
        links.push(ExtractedLink {
            id: l.id,
            kind: l.kind,
            from: l.from,
            to: l.to,
            from_index,
            to_index,
            length_m: l.length_m,
            diameter_mm: l.diameter_mm,
            shape: l.shape,
            roughness_raw: l.roughness_raw,
            status: l.status,
            is_circular,
        });
    }
    if !all_vertex_coords.is_empty() {
        bounds = compute_bounds(nodes.iter().map(|n| n.map_coord).chain(all_vertex_coords));
    }
    ExtractedNetworkGeometry {
        engine,
        unit_system,
        flow_unit,
        headloss_or_routing,
        coord_mode,
        coord_note,
        bounds,
        nodes,
        links,
        link_vertices,
    }
}

/// 组装给水或排水工况的完整管网视图与水力结果挂载。
#[allow(clippy::too_many_arguments)]
pub fn build_scenario_network_view(
    project_id: &str,
    scenario_id: &str,
    scenario_name: &str,
    model: &HydroModel,
    latest_run_id: Option<&str>,
    epanet_facts: Option<&Facts>,
    swmm_facts: Option<&SwmmFacts>,
) -> ScenarioNetworkView {
    match model {
        HydroModel::Epanet(epanet) => build_epanet_view(
            project_id,
            scenario_id,
            scenario_name,
            epanet,
            latest_run_id,
            epanet_facts,
        ),
        HydroModel::Swmm(swmm) => build_swmm_view(
            project_id,
            scenario_id,
            scenario_name,
            swmm,
            latest_run_id,
            swmm_facts,
        ),
    }
}

fn build_epanet_view(
    project_id: &str,
    scenario_id: &str,
    scenario_name: &str,
    model: &EpanetModel,
    latest_run_id: Option<&str>,
    facts: Option<&Facts>,
) -> ScenarioNetworkView {
    let mut raw_nodes = Vec::new();
    for j in &model.junctions {
        raw_nodes.push(RawNode {
            id: j.id.clone(),
            kind: "junction",
            is_source: false,
            elevation_m: Some(j.elevation.si.0),
            base_demand_raw: j.demand.as_ref().map(|d| d.raw.clone()),
            base_demand_m3s: j.demand.as_ref().map(|d| d.si.0),
            max_depth_m: None,
        });
    }
    for r in &model.reservoirs {
        raw_nodes.push(RawNode {
            id: r.id.clone(),
            kind: "reservoir",
            is_source: true,
            elevation_m: Some(r.head.si.0),
            base_demand_raw: None,
            base_demand_m3s: None,
            max_depth_m: None,
        });
    }
    for t in &model.tanks {
        raw_nodes.push(RawNode {
            id: t.id.clone(),
            kind: "tank",
            is_source: true,
            elevation_m: Some(t.elevation.si.0),
            base_demand_raw: None,
            base_demand_m3s: None,
            max_depth_m: Some(t.max_level.si.0),
        });
    }

    let mut raw_links = Vec::new();
    for p in &model.pipes {
        raw_links.push(RawLink {
            id: p.id.clone(),
            kind: "pipe",
            from: p.from.clone(),
            to: p.to.clone(),
            length_m: Some(p.length.si.0),
            diameter_mm: Some(p.diameter.si.0),
            shape: Some("CIRCULAR".to_owned()),
            roughness_raw: Some(p.roughness.raw.clone()),
            status: Some(match p.status {
                Some(PipeStatus::Closed) => "CLOSED".to_owned(),
                Some(PipeStatus::CheckValve) => "CV".to_owned(),
                Some(PipeStatus::Open) | None => "OPEN".to_owned(),
            }),
        });
    }
    for p in &model.pumps {
        raw_links.push(RawLink {
            id: p.id.clone(),
            kind: "pump",
            from: p.from.clone(),
            to: p.to.clone(),
            length_m: None,
            diameter_mm: None,
            shape: None,
            roughness_raw: p.head_curve.clone(),
            status: None,
        });
    }
    for v in &model.valves {
        raw_links.push(RawLink {
            id: v.id.clone(),
            kind: "valve",
            from: v.from.clone(),
            to: v.to.clone(),
            length_m: None,
            diameter_mm: Some(v.diameter.si.0),
            shape: Some(format!("{:?}", v.kind).to_ascii_uppercase()),
            roughness_raw: Some(v.setting.raw.clone()),
            status: None,
        });
    }

    let (coord_mode, coord_note, raw_coords, map_coords, bounds) =
        resolve_coordinates(&raw_nodes, &raw_links, &model.coordinates);

    let (node_tags, link_tags) = collect_tags(&model.tags);
    let sg = model
        .options
        .specific_gravity
        .as_ref()
        .map_or(Ratio(1.0), |r| r.si);

    // 聚合 EPANET 水力结果
    let mut node_min_p: HashMap<String, f64> = HashMap::new();
    let mut node_max_p: HashMap<String, f64> = HashMap::new();
    let mut node_min_deliv: HashMap<String, f64> = HashMap::new();
    let mut node_series: HashMap<String, Vec<TimePoint>> = HashMap::new();
    let mut link_vel_ms: HashMap<String, f64> = HashMap::new();
    let mut extreme_node_id: Option<String> = None;
    let mut extreme_link_id: Option<String> = None;
    let mut warnings = Vec::new();

    if let Some(f) = facts {
        warnings = f.warnings.clone();
        let vel_scale = velocity_scale(&f.velocity_unit);
        if f.internal.minimum_pressure.index > 0 {
            extreme_node_id = f
                .node_ids
                .get(f.internal.minimum_pressure.index - 1)
                .map(|id| id.to_ascii_uppercase());
        }
        if f.internal.maximum_velocity.index > 0 {
            extreme_link_id = f
                .link_ids
                .get(f.internal.maximum_velocity.index - 1)
                .map(|id| id.to_ascii_uppercase());
        }
        for step in &f.steps {
            for (idx, j) in step.junctions.iter().enumerate() {
                let Some(id) = f.node_ids.get(idx) else {
                    continue;
                };
                let key = id.to_ascii_uppercase();
                let p_mpa = f.pressure_unit.to_si(j.pressure, sg).0 / 1_000_000.0;
                if p_mpa.is_finite() {
                    node_min_p
                        .entry(key.clone())
                        .and_modify(|cur| {
                            if p_mpa < *cur {
                                *cur = p_mpa;
                            }
                        })
                        .or_insert(p_mpa);
                    node_max_p
                        .entry(key.clone())
                        .and_modify(|cur| {
                            if p_mpa > *cur {
                                *cur = p_mpa;
                            }
                        })
                        .or_insert(p_mpa);
                    node_series.entry(key.clone()).or_default().push(TimePoint {
                        time_seconds: step.time_seconds,
                        value: p_mpa,
                    });
                }
                let deliv = f.flow_unit.flow_to_si(j.delivered_customer_demand).0;
                if deliv.is_finite() {
                    node_min_deliv
                        .entry(key)
                        .and_modify(|cur| {
                            if deliv < *cur {
                                *cur = deliv;
                            }
                        })
                        .or_insert(deliv);
                }
            }
        }
        // 优先使用逐管段最大流速；兼容旧版 facts.json 时回退挂载极值管段。
        if !f.link_max_velocity.is_empty() {
            for (idx, id) in f.link_ids.iter().enumerate() {
                if let Some(Some(v)) = f.link_max_velocity.get(idx)
                    && v.is_finite()
                {
                    link_vel_ms.insert(id.to_ascii_uppercase(), v.abs() * vel_scale);
                }
            }
        } else if f.internal.maximum_velocity.index > 0
            && let Some(id) = f.link_ids.get(f.internal.maximum_velocity.index - 1)
            && f.internal.maximum_velocity.value.is_finite()
        {
            link_vel_ms.insert(
                id.to_ascii_uppercase(),
                f.internal.maximum_velocity.value.abs() * vel_scale,
            );
        }
    }

    let nodes = raw_nodes
        .into_iter()
        .map(|n| {
            let key = n.id.to_ascii_uppercase();
            let map_coord = map_coords.get(&key).copied().unwrap_or([0.0, 0.0]);
            NetworkNodeView {
                id: n.id,
                kind: n.kind.to_owned(),
                map_coord,
                raw_coord: raw_coords.get(&key).copied(),
                elevation_m: n.elevation_m,
                base_demand_raw: n.base_demand_raw,
                base_demand_m3s: n.base_demand_m3s,
                max_depth_m: n.max_depth_m,
                tags: node_tags.get(&key).cloned().unwrap_or_default(),
                min_pressure_mpa: node_min_p.get(&key).copied(),
                max_pressure_mpa: node_max_p.get(&key).copied(),
                min_delivered_demand_m3s: node_min_deliv.get(&key).copied(),
                max_depth_result_m: None,
                max_flooding_m3s: None,
                is_extreme_target: extreme_node_id.as_deref() == Some(key.as_str()),
                pressure_series_mpa: node_series.remove(&key).unwrap_or_default(),
            }
        })
        .collect();

    let links = raw_links
        .into_iter()
        .map(|l| {
            let key = l.id.to_ascii_uppercase();
            let from_c = map_coords
                .get(&l.from.to_ascii_uppercase())
                .copied()
                .unwrap_or([0.0, 0.0]);
            let to_c = map_coords
                .get(&l.to.to_ascii_uppercase())
                .copied()
                .unwrap_or([0.0, 0.0]);
            NetworkLinkView {
                id: l.id,
                kind: l.kind.to_owned(),
                from: l.from,
                to: l.to,
                coordinates: vec![from_c, to_c],
                length_m: l.length_m,
                diameter_mm: l.diameter_mm,
                shape: l.shape,
                roughness_raw: l.roughness_raw,
                status: l.status,
                tags: link_tags.get(&key).cloned().unwrap_or_default(),
                max_velocity_ms: link_vel_ms.get(&key).copied(),
                max_relative_depth: None,
                is_extreme_target: extreme_link_id.as_deref() == Some(key.as_str()),
            }
        })
        .collect();

    ScenarioNetworkView {
        project_id: project_id.to_owned(),
        scenario_id: scenario_id.to_owned(),
        scenario_name: scenario_name.to_owned(),
        engine: "epanet".to_owned(),
        unit_system: format!("{:?}", model.options.units.system()),
        flow_unit: format!("{:?}", model.options.units),
        headloss_or_routing: format!("{:?}", model.options.headloss),
        coord_mode,
        coord_note,
        bounds,
        has_results: facts.is_some(),
        latest_run_id: latest_run_id.map(str::to_owned),
        extreme_source_label: facts.map(|_| "求解器内部步峰值 (InternalStepPeak)".to_owned()),
        nodes,
        links,
        warnings,
    }
}

fn build_swmm_view(
    project_id: &str,
    scenario_id: &str,
    scenario_name: &str,
    model: &SwmmModel,
    latest_run_id: Option<&str>,
    facts: Option<&SwmmFacts>,
) -> ScenarioNetworkView {
    let mut raw_nodes = Vec::new();
    for j in &model.junctions {
        raw_nodes.push(RawNode {
            id: j.id.clone(),
            kind: "junction",
            is_source: false,
            elevation_m: Some(j.invert.si.0),
            base_demand_raw: None,
            base_demand_m3s: None,
            max_depth_m: j.max_depth.as_ref().map(|d| d.si.0),
        });
    }
    for s in &model.storage {
        raw_nodes.push(RawNode {
            id: s.id.clone(),
            kind: "storage",
            is_source: false,
            elevation_m: Some(s.invert.si.0),
            base_demand_raw: None,
            base_demand_m3s: None,
            max_depth_m: Some(s.max_depth.si.0),
        });
    }
    for o in &model.outfalls {
        raw_nodes.push(RawNode {
            id: o.id.clone(),
            kind: "outfall",
            is_source: false,
            elevation_m: Some(o.invert.si.0),
            base_demand_raw: None,
            base_demand_m3s: None,
            max_depth_m: None,
        });
    }

    let xsec_by_id: HashMap<String, (&Shape, Option<f64>)> = model
        .xsections
        .iter()
        .map(|x| {
            (
                x.id.to_ascii_uppercase(),
                (&x.shape, x.diameter().map(|d| d.0)),
            )
        })
        .collect();

    let mut raw_links = Vec::new();
    for c in &model.conduits {
        let key = c.id.to_ascii_uppercase();
        let (shape, diameter_mm) = xsec_by_id
            .get(&key)
            .map(|(s, d)| (Some(format!("{s:?}")), *d))
            .unwrap_or((None, None));
        raw_links.push(RawLink {
            id: c.id.clone(),
            kind: "conduit",
            from: c.from.clone(),
            to: c.to.clone(),
            length_m: Some(c.length.si.0),
            diameter_mm,
            shape,
            roughness_raw: Some(c.roughness.raw.clone()),
            status: None,
        });
    }
    for p in &model.pumps {
        raw_links.push(RawLink {
            id: p.id.clone(),
            kind: "pump",
            from: p.from.clone(),
            to: p.to.clone(),
            length_m: None,
            diameter_mm: None,
            shape: None,
            roughness_raw: Some(p.curve.clone()),
            status: p.status.clone(),
        });
    }
    for o in &model.orifices {
        raw_links.push(RawLink {
            id: o.id.clone(),
            kind: "orifice",
            from: o.from.clone(),
            to: o.to.clone(),
            length_m: None,
            diameter_mm: None,
            shape: Some(o.kind.clone()),
            roughness_raw: None,
            status: None,
        });
    }
    for w in &model.weirs {
        raw_links.push(RawLink {
            id: w.id.clone(),
            kind: "weir",
            from: w.from.clone(),
            to: w.to.clone(),
            length_m: None,
            diameter_mm: None,
            shape: Some(w.kind.clone()),
            roughness_raw: None,
            status: None,
        });
    }

    let (coord_mode, coord_note, raw_coords, map_coords, bounds) =
        resolve_coordinates(&raw_nodes, &raw_links, &model.coordinates);
    let (node_tags, link_tags) = collect_tags(&model.tags);

    let mut node_depth_m: HashMap<String, f64> = HashMap::new();
    let mut node_flood_m3s: HashMap<String, f64> = HashMap::new();
    let mut link_rel_depth: HashMap<String, f64> = HashMap::new();
    let mut link_vel_ms: HashMap<String, f64> = HashMap::new();
    let mut extreme_node_id: Option<String> = None;
    let mut extreme_link_id: Option<String> = None;
    let mut warnings = Vec::new();

    if let Some(f) = facts {
        if let Some(issue) = &f.continuity.verification_issue {
            warnings.push(issue.clone());
        }
        let len_scale = if f.length_unit.eq_ignore_ascii_case("ft") {
            FOOT_M
        } else {
            1.0
        };
        let vel_scale = velocity_scale(&f.velocity_unit);
        let flow_unit = f.flow_unit.parse::<SwmmFlowUnit>().ok();

        if let Some(peak) = &f.internal.flooding_rate
            && peak.value > 0.0
        {
            extreme_node_id = Some(peak.id.to_ascii_uppercase());
        } else if let Some(peak) = &f.internal.node_depth {
            extreme_node_id = Some(peak.id.to_ascii_uppercase());
        }
        if let Some(peak) = &f.internal.relative_water_depth {
            extreme_link_id = Some(peak.id.to_ascii_uppercase());
        }

        if !f.node_max_depth.is_empty() {
            for (idx, id) in f.node_ids.iter().enumerate() {
                if let Some(Some(d)) = f.node_max_depth.get(idx)
                    && d.is_finite()
                {
                    node_depth_m.insert(id.to_ascii_uppercase(), d * len_scale);
                }
                if let Some(Some(q)) = f.node_max_flooding.get(idx)
                    && q.is_finite()
                    && let Some(u) = flow_unit
                {
                    node_flood_m3s.insert(id.to_ascii_uppercase(), u.flow_to_si(*q).0);
                }
            }
        } else {
            if let Some(peak) = &f.internal.node_depth {
                node_depth_m.insert(peak.id.to_ascii_uppercase(), peak.value * len_scale);
            }
            if let Some(peak) = &f.internal.flooding_rate
                && let Some(u) = flow_unit
            {
                node_flood_m3s.insert(peak.id.to_ascii_uppercase(), u.flow_to_si(peak.value).0);
            }
        }

        if !f.link_max_relative_depth.is_empty() || !f.link_max_velocity.is_empty() {
            for (idx, link) in f.links.iter().enumerate() {
                let key = link.id.to_ascii_uppercase();
                if let Some(Some(hd)) = f.link_max_relative_depth.get(idx)
                    && hd.is_finite()
                {
                    link_rel_depth.insert(key.clone(), *hd);
                }
                if let Some(Some(v)) = f.link_max_velocity.get(idx)
                    && v.is_finite()
                {
                    link_vel_ms.insert(key, v.abs() * vel_scale);
                }
            }
        } else {
            if let Some(peak) = &f.internal.relative_water_depth {
                link_rel_depth.insert(peak.id.to_ascii_uppercase(), peak.value);
            }
            if let Some(peak) = &f.internal.velocity {
                link_vel_ms.insert(peak.id.to_ascii_uppercase(), peak.value.abs() * vel_scale);
            }
        }
    }

    let nodes = raw_nodes
        .into_iter()
        .map(|n| {
            let key = n.id.to_ascii_uppercase();
            let map_coord = map_coords.get(&key).copied().unwrap_or([0.0, 0.0]);
            NetworkNodeView {
                id: n.id,
                kind: n.kind.to_owned(),
                map_coord,
                raw_coord: raw_coords.get(&key).copied(),
                elevation_m: n.elevation_m,
                base_demand_raw: None,
                base_demand_m3s: None,
                max_depth_m: n.max_depth_m,
                tags: node_tags.get(&key).cloned().unwrap_or_default(),
                min_pressure_mpa: None,
                max_pressure_mpa: None,
                min_delivered_demand_m3s: None,
                max_depth_result_m: node_depth_m.get(&key).copied(),
                max_flooding_m3s: node_flood_m3s.get(&key).copied(),
                is_extreme_target: extreme_node_id.as_deref() == Some(key.as_str()),
                pressure_series_mpa: Vec::new(),
            }
        })
        .collect();

    let links = raw_links
        .into_iter()
        .map(|l| {
            let key = l.id.to_ascii_uppercase();
            let from_c = map_coords
                .get(&l.from.to_ascii_uppercase())
                .copied()
                .unwrap_or([0.0, 0.0]);
            let to_c = map_coords
                .get(&l.to.to_ascii_uppercase())
                .copied()
                .unwrap_or([0.0, 0.0]);
            NetworkLinkView {
                id: l.id,
                kind: l.kind.to_owned(),
                from: l.from,
                to: l.to,
                coordinates: vec![from_c, to_c],
                length_m: l.length_m,
                diameter_mm: l.diameter_mm,
                shape: l.shape,
                roughness_raw: l.roughness_raw,
                status: l.status,
                tags: link_tags.get(&key).cloned().unwrap_or_default(),
                max_velocity_ms: link_vel_ms.get(&key).copied(),
                max_relative_depth: link_rel_depth.get(&key).copied(),
                is_extreme_target: extreme_link_id.as_deref() == Some(key.as_str()),
            }
        })
        .collect();

    ScenarioNetworkView {
        project_id: project_id.to_owned(),
        scenario_id: scenario_id.to_owned(),
        scenario_name: scenario_name.to_owned(),
        engine: "swmm".to_owned(),
        unit_system: format!("{:?}", model.options.flow_units.system()),
        flow_unit: format!("{:?}", model.options.flow_units),
        headloss_or_routing: model
            .options
            .flow_routing
            .clone()
            .unwrap_or_else(|| "KINWAVE".to_owned()),
        coord_mode,
        coord_note,
        bounds,
        has_results: facts.is_some(),
        latest_run_id: latest_run_id.map(str::to_owned),
        extreme_source_label: facts.map(|_| "求解器内部步峰值 (InternalStepPeak)".to_owned()),
        nodes,
        links,
        warnings,
    }
}

fn collect_tags(
    tags: &[hydro_domain::model::Tag],
) -> (HashMap<String, Vec<String>>, HashMap<String, Vec<String>>) {
    let mut nodes: HashMap<String, Vec<String>> = HashMap::new();
    let mut links: HashMap<String, Vec<String>> = HashMap::new();
    for tag in tags {
        let id = tag.id.to_ascii_uppercase();
        if tag.kind.eq_ignore_ascii_case("NODE") {
            nodes.entry(id).or_default().push(tag.tag.clone());
        } else {
            links.entry(id).or_default().push(tag.tag.clone());
        }
    }
    (nodes, links)
}

fn velocity_scale(unit: &str) -> f64 {
    if unit.eq_ignore_ascii_case("ft/s") {
        FOOT_M
    } else {
        1.0
    }
}

#[derive(Debug, Clone, Copy)]
enum CoordTransform {
    Geographic,
    NormalizedPlanar { cx: f64, cy: f64, scale: f64 },
    None,
}

impl CoordTransform {
    fn project(self, raw: [f64; 2]) -> Option<[f64; 2]> {
        if !raw[0].is_finite() || !raw[1].is_finite() {
            return None;
        }
        match self {
            Self::Geographic => Some(raw),
            Self::NormalizedPlanar { cx, cy, scale } => {
                let mx = (raw[0] - cx) * scale;
                let my = (raw[1] - cy) * scale;
                (mx.is_finite() && my.is_finite()).then_some([mx, my])
            }
            Self::None => None,
        }
    }
}

#[allow(clippy::type_complexity)]
fn resolve_coordinates(
    raw_nodes: &[RawNode],
    raw_links: &[RawLink],
    coordinates: &[Coordinate],
) -> (
    CoordMode,
    String,
    HashMap<String, [f64; 2]>,
    HashMap<String, [f64; 2]>,
    [[f64; 2]; 2],
) {
    let (mode, note, raw_map, map_coords, bounds, _) =
        resolve_coordinates_with_transform(raw_nodes, raw_links, coordinates);
    (mode, note, raw_map, map_coords, bounds)
}

#[allow(clippy::type_complexity)]
fn resolve_coordinates_with_transform(
    raw_nodes: &[RawNode],
    raw_links: &[RawLink],
    coordinates: &[Coordinate],
) -> (
    CoordMode,
    String,
    HashMap<String, [f64; 2]>,
    HashMap<String, [f64; 2]>,
    [[f64; 2]; 2],
    CoordTransform,
) {
    let mut raw_map: HashMap<String, [f64; 2]> = HashMap::new();
    for c in coordinates {
        if c.x.si.0.is_finite() && c.y.si.0.is_finite() {
            raw_map.insert(c.id.to_ascii_uppercase(), [c.x.si.0, c.y.si.0]);
        }
    }

    let existing_keys: Vec<String> = raw_nodes
        .iter()
        .map(|n| n.id.to_ascii_uppercase())
        .filter(|k| raw_map.contains_key(k))
        .collect();

    if existing_keys.is_empty() {
        let synthetic = compute_synthetic_layout(raw_nodes, raw_links);
        let bounds = compute_bounds(synthetic.values().copied());
        return (
            CoordMode::SyntheticLayout,
            "原 .inp 未提供 [COORDINATES]，已按管网拓扑自动分层布局（仅用于交互展示）".to_owned(),
            raw_map,
            synthetic,
            bounds,
            CoordTransform::None,
        );
    }

    // 统计已有坐标范围
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for k in &existing_keys {
        let [x, y] = raw_map[k];
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    let span_x = (max_x - min_x).abs();
    let span_y = (max_y - min_y).abs();

    // 粗判是否真实城市 WGS84 经纬度（支持单节点及小跨度真实城市场景，避免把 10..90 的图纸坐标误判为经纬度）
    let looks_geographic = min_x >= -180.0
        && max_x <= 180.0
        && min_y >= -85.0
        && max_y <= 85.0
        && (min_x.abs() > 1.0 || min_y.abs() > 1.0)
        && span_x < 5.0
        && span_y < 5.0
        && (existing_keys.len() == 1 || (span_x > 1e-6 || span_y > 1e-6));

    let mut map_coords: HashMap<String, [f64; 2]> = HashMap::new();
    let (mode, note, transform) = if looks_geographic {
        for k in &existing_keys {
            map_coords.insert(k.clone(), raw_map[k]);
        }
        (
            CoordMode::Geographic,
            "使用模型原始地理经纬度坐标 (WGS84)".to_owned(),
            CoordTransform::Geographic,
        )
    } else {
        // 保形线性归一化到赤道附近 [-0.10, 0.10]（用 min + (max - min) * 0.5 防止极大坐标溢出 Inf）
        let max_span = span_x.max(span_y).max(1.0);
        let cx = min_x + (max_x - min_x) * 0.5;
        let cy = min_y + (max_y - min_y) * 0.5;
        let scale = 0.20 / max_span;
        let valid_projection =
            max_span.is_finite() && cx.is_finite() && cy.is_finite() && scale.is_finite();
        if !valid_projection {
            let synthetic = compute_synthetic_layout(raw_nodes, raw_links);
            let bounds = compute_bounds(synthetic.values().copied());
            return (
                CoordMode::SyntheticLayout,
                "原始坐标跨度溢出，已安全回退为拓扑分层布局（仅用于交互展示）".to_owned(),
                raw_map,
                synthetic,
                bounds,
                CoordTransform::None,
            );
        }
        for k in &existing_keys {
            let [x, y] = raw_map[k];
            let mx = (x - cx) * scale;
            let my = (y - cy) * scale;
            if !mx.is_finite() || !my.is_finite() {
                let synthetic = compute_synthetic_layout(raw_nodes, raw_links);
                let bounds = compute_bounds(synthetic.values().copied());
                return (
                    CoordMode::SyntheticLayout,
                    "原始坐标投影后出现非有限值，已安全回退为拓扑分层布局（仅用于交互展示）"
                        .to_owned(),
                    raw_map,
                    synthetic,
                    bounds,
                    CoordTransform::None,
                );
            }
            map_coords.insert(k.clone(), [mx, my]);
        }
        (
            CoordMode::NormalizedPlanar,
            "已对平面工程坐标进行等比保形投影（悬停仍展示原始 X/Y 工程坐标）".to_owned(),
            CoordTransform::NormalizedPlanar { cx, cy, scale },
        )
    };

    // 若有少量节点缺少坐标，补放到已定位邻居均值处或底部边缘，防止折线拉回原点
    let missing_keys: Vec<String> = raw_nodes
        .iter()
        .map(|n| n.id.to_ascii_uppercase())
        .filter(|k| !map_coords.contains_key(k))
        .collect();
    if !missing_keys.is_empty() {
        let mut adj: HashMap<String, Vec<String>> = HashMap::new();
        for l in raw_links {
            let a = l.from.to_ascii_uppercase();
            let b = l.to.to_ascii_uppercase();
            adj.entry(a.clone()).or_default().push(b.clone());
            adj.entry(b).or_default().push(a);
        }
        let base_bounds = compute_bounds(map_coords.values().copied());
        let step = ((base_bounds[1][0] - base_bounds[0][0]).abs() / 10.0).max(0.01);
        for (idx, k) in missing_keys.iter().enumerate() {
            let mut sum = [0.0, 0.0];
            let mut count = 0.0;
            if let Some(neighbors) = adj.get(k) {
                for nb in neighbors {
                    if let Some(c) = map_coords.get(nb) {
                        sum[0] += c[0];
                        sum[1] += c[1];
                        count += 1.0;
                    }
                }
            }
            let pos = if count > 0.0 {
                [sum[0] / count + step * 0.35, sum[1] / count - step * 0.35]
            } else {
                [
                    base_bounds[0][0] + (idx as f64) * step,
                    base_bounds[0][1] - step * 1.5,
                ]
            };
            map_coords.insert(k.clone(), pos);
        }
    }

    let bounds = compute_bounds(map_coords.values().copied());
    (mode, note, raw_map, map_coords, bounds, transform)
}

fn compute_synthetic_layout(
    raw_nodes: &[RawNode],
    raw_links: &[RawLink],
) -> HashMap<String, [f64; 2]> {
    let mut adj: HashMap<String, Vec<String>> = HashMap::new();
    let mut indegree: HashMap<String, usize> = HashMap::new();
    for n in raw_nodes {
        let k = n.id.to_ascii_uppercase();
        adj.entry(k.clone()).or_default();
        indegree.insert(k, 0);
    }
    for l in raw_links {
        let a = l.from.to_ascii_uppercase();
        let b = l.to.to_ascii_uppercase();
        adj.entry(a.clone()).or_default().push(b.clone());
        adj.entry(b.clone()).or_default().push(a);
        *indegree.entry(b).or_insert(0) += 1;
    }

    let mut seeds: Vec<String> = raw_nodes
        .iter()
        .filter(|n| n.is_source)
        .map(|n| n.id.to_ascii_uppercase())
        .collect();
    if seeds.is_empty() {
        seeds = raw_nodes
            .iter()
            .filter(|n| {
                indegree
                    .get(&n.id.to_ascii_uppercase())
                    .copied()
                    .unwrap_or(0)
                    == 0
            })
            .map(|n| n.id.to_ascii_uppercase())
            .collect();
    }
    if seeds.is_empty()
        && let Some(first) = raw_nodes.first()
    {
        seeds.push(first.id.to_ascii_uppercase());
    }

    let mut depth_map: HashMap<String, usize> = HashMap::new();
    let mut queue = VecDeque::new();
    for s in seeds {
        if depth_map.insert(s.clone(), 0).is_none() {
            queue.push_back(s);
        }
    }
    while let Some(u) = queue.pop_front() {
        let d = depth_map[&u];
        if let Some(nbs) = adj.get(&u) {
            for nb in nbs {
                if !depth_map.contains_key(nb) {
                    depth_map.insert(nb.clone(), d + 1);
                    queue.push_back(nb.clone());
                }
            }
        }
    }
    let fallback_layer = depth_map.values().copied().max().unwrap_or(0) + 1;
    for n in raw_nodes {
        let k = n.id.to_ascii_uppercase();
        depth_map.entry(k).or_insert(fallback_layer);
    }

    let mut layers: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    let mut seen = HashSet::new();
    for n in raw_nodes {
        let k = n.id.to_ascii_uppercase();
        if seen.insert(k.clone()) {
            layers.entry(depth_map[&k]).or_default().push(k);
        }
    }

    let layer_count = layers.len().max(1);
    let max_per_layer = layers.values().map(Vec::len).max().unwrap_or(1);
    let dx = 0.16 / (layer_count.max(2) as f64);
    let dy = 0.12 / (max_per_layer.max(2) as f64);

    let mut result = HashMap::new();
    for (col_idx, (_layer, items)) in layers.into_iter().enumerate() {
        let x = -0.08 + (col_idx as f64) * dx;
        let total_h = ((items.len().saturating_sub(1)) as f64) * dy;
        for (row_idx, id) in items.into_iter().enumerate() {
            let y = total_h * 0.5 - (row_idx as f64) * dy;
            result.insert(id, [x, y]);
        }
    }
    result
}

fn compute_bounds(coords: impl Iterator<Item = [f64; 2]>) -> [[f64; 2]; 2] {
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut any = false;
    for [x, y] in coords {
        if x.is_finite() && y.is_finite() {
            min_x = min_x.min(x);
            max_x = max_x.max(x);
            min_y = min_y.min(y);
            max_y = max_y.max(y);
            any = true;
        }
    }
    if !any {
        return [[-0.05, -0.05], [0.05, 0.05]];
    }
    let pad_x = ((max_x - min_x) * 0.12).max(0.004);
    let pad_y = ((max_y - min_y) * 0.12).max(0.004);
    [
        [min_x - pad_x, min_y - pad_y],
        [max_x + pad_x, max_y + pad_y],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use hydro_domain::inp::InpDocument;

    #[test]
    fn synthetic_layout_generates_finite_distinct_coords_without_coordinates_section() {
        let doc = InpDocument::parse(
            "[OPTIONS]\nUNITS LPS\n[JUNCTIONS]\nJ1 10 2\nJ2 10 3\n[RESERVOIRS]\nR1 50\n[PIPES]\nP1 R1 J1 100 150 130\nP2 J1 J2 120 100 130\n",
        )
        .unwrap();
        let model = HydroModel::from_document(&doc).unwrap();
        let view = build_scenario_network_view("p1", "s1", "base", &model, None, None, None);
        assert_eq!(view.coord_mode, CoordMode::SyntheticLayout);
        assert_eq!(view.nodes.len(), 3);
        assert_eq!(view.links.len(), 2);
        for node in &view.nodes {
            assert!(node.map_coord[0].is_finite() && node.map_coord[1].is_finite());
            assert!(node.raw_coord.is_none());
        }
        assert_ne!(view.links[0].coordinates[0], view.links[0].coordinates[1]);
    }

    #[test]
    fn planar_coordinates_normalize_conformally_and_preserve_raw_coords() {
        let doc = InpDocument::parse(
            "[OPTIONS]\nUNITS LPS\n[JUNCTIONS]\nJ1 10 2\nJ2 10 3\n[RESERVOIRS]\nR1 50\n[PIPES]\nP1 R1 J1 100 150 130\nP2 J1 J2 120 100 130\n[COORDINATES]\nR1 1000 2000\nJ1 1500 2000\nJ2 1500 2500\n",
        )
        .unwrap();
        let model = HydroModel::from_document(&doc).unwrap();
        let view = build_scenario_network_view("p1", "s1", "base", &model, None, None, None);
        assert_eq!(view.coord_mode, CoordMode::NormalizedPlanar);
        let j1 = view.nodes.iter().find(|n| n.id == "J1").unwrap();
        assert_eq!(j1.raw_coord, Some([1500.0, 2000.0]));
        assert!(j1.map_coord[0].abs() <= 0.15 && j1.map_coord[1].abs() <= 0.15);
    }
}
