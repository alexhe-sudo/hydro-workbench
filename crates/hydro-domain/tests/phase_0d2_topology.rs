//! Phase 0D2 Domain Tests — Spatial Index, Topological Connectivity, and All Mandatory
//! Engineering Cleaning Rules (`MAP-01`..`CRS-01`, non-blind snapping, crossing isolation,
//! SWMM LINK_OFFSETS slope checks, and cleaning-vs-compliance separation).

use hydro_domain::catalog::PipeCatalog;
use hydro_domain::hydrograph::{
    Aabb2D, CrsDefinition, DisjointSet, HorizontalCrs, ImportMappingConfig, IssueSeverity,
    LayerMappingRule, LayerRole, Point2D, Point3D, RawEntity, RawGeometry, RawLayer, RawValue,
    RepairAction, SourceEntityId, SourceLocator, SourceRef, UniformSpatialGrid,
    build_and_analyze_topology, build_semantic_layer, point_to_polyline_distance,
    proper_segment_intersection,
};
use hydro_domain::model::ModelKind;
use hydro_domain::units::LinkOffsets;
use std::collections::BTreeMap;

fn src(id: &str, layer: &str, handle: &str) -> SourceRef {
    SourceRef {
        source_id: id.into(),
        content_blake3: format!("blake3:{id}"),
        parser_version: "test-v1".into(),
        locator: SourceLocator::Dxf {
            layer: layer.into(),
            entity_type: "ENT".into(),
            handle: Some(handle.into()),
            block_path: Vec::new(),
            byte_offset: 0,
            byte_len: 16,
        },
    }
}

fn node_pt(
    raw_id: &str,
    layer: &str,
    id: &str,
    x: f64,
    y: f64,
    z: Option<f64>,
    extra: &[(&str, RawValue)],
) -> RawEntity {
    let mut attributes = BTreeMap::from([("id".into(), RawValue::Text(id.into()))]);
    for (k, v) in extra {
        attributes.insert((*k).to_owned(), v.clone());
    }
    RawEntity {
        raw_id: SourceEntityId::new(raw_id),
        source: src("dxf-1", layer, raw_id),
        layer: Some(layer.into()),
        geometry: RawGeometry::Point {
            position: Point3D { x, y, z },
        },
        attributes,
    }
}

fn line_ent(
    raw_id: &str,
    layer: &str,
    id: &str,
    a: (f64, f64, Option<f64>),
    b: (f64, f64, Option<f64>),
    extra: &[(&str, RawValue)],
) -> RawEntity {
    let mut attributes = BTreeMap::from([("id".into(), RawValue::Text(id.into()))]);
    for (k, v) in extra {
        attributes.insert((*k).to_owned(), v.clone());
    }
    RawEntity {
        raw_id: SourceEntityId::new(raw_id),
        source: src("dxf-1", layer, raw_id),
        layer: Some(layer.into()),
        geometry: RawGeometry::Line {
            start: Point3D {
                x: a.0,
                y: a.1,
                z: a.2,
            },
            end: Point3D {
                x: b.0,
                y: b.1,
                z: b.2,
            },
        },
        attributes,
    }
}

#[test]
fn spatial_primitives_grid_intersection_and_dsu_behave_deterministically() {
    // Shared endpoint is NOT a proper interior crossing
    let shared = proper_segment_intersection(
        Point2D { x: 0.0, y: 0.0 },
        Point2D { x: 10.0, y: 0.0 },
        Point2D { x: 10.0, y: 0.0 },
        Point2D { x: 10.0, y: 10.0 },
    );
    assert!(shared.is_none());

    // Strict interior crossing at (5, 5)
    let cross = proper_segment_intersection(
        Point2D { x: 0.0, y: 5.0 },
        Point2D { x: 10.0, y: 5.0 },
        Point2D { x: 5.0, y: 0.0 },
        Point2D { x: 5.0, y: 10.0 },
    )
    .unwrap();
    assert!((cross.0.x - 5.0).abs() < 1e-9 && (cross.0.y - 5.0).abs() < 1e-9);

    let (dist, seg_idx, _t, proj) = point_to_polyline_distance(
        Point2D { x: 15.0, y: 3.0 },
        &[
            Point2D { x: 0.0, y: 0.0 },
            Point2D { x: 10.0, y: 0.0 },
            Point2D { x: 20.0, y: 0.0 },
        ],
    )
    .unwrap();
    assert_eq!(seg_idx, 1);
    assert!((dist - 3.0).abs() < 1e-9);
    assert!((proj.x - 15.0).abs() < 1e-9);

    // Spatial grid handles normal + huge overflow items safely
    let mut grid = UniformSpatialGrid::new(10.0);
    grid.insert(0, Aabb2D::from_point(Point2D { x: 5.0, y: 5.0 }, 1.0));
    grid.insert(
        1,
        Aabb2D {
            min_x: -1e6,
            min_y: -1e6,
            max_x: 1e6,
            max_y: 1e6,
        },
    );
    let hits = grid.query(Aabb2D::from_point(Point2D { x: 5.0, y: 5.0 }, 1.0), 16);
    assert_eq!(hits, vec![0, 1]);

    let mut dsu = DisjointSet::new(4);
    dsu.union(0, 1);
    dsu.union(2, 3);
    assert_eq!(dsu.find(0), dsu.find(1));
    assert_ne!(dsu.find(0), dsu.find(2));
}

#[test]
fn top01_proposes_same_system_snap_and_never_suggests_closer_cross_system_node() {
    // Sewer pipe end at (100.0, 0.0):
    // - Water node W1 is only 0.05 m away (WRONG system!)
    // - Sewer manhole MH2 is 0.30 m away (SAME system, within 0.5 m tolerance)
    let raw = RawLayer {
        entities: vec![
            node_pt("n1", "SEWER_NODE", "MH1", 0.0, 0.0, Some(10.0), &[]),
            node_pt(
                "n2",
                "SEWER_NODE",
                "MH2",
                100.30,
                0.0,
                Some(9.0),
                &[("kind", RawValue::Text("OUTFALL".into()))],
            ),
            node_pt("n3", "WATER_NODE", "W1", 100.05, 0.0, Some(10.0), &[]),
            line_ent(
                "l1",
                "SEWER_PIPE",
                "C1",
                (0.0, 0.0, None),
                (100.0, 0.0, None),
                &[("diameter", RawValue::Text("内径400".into()))],
            ),
        ],
    };
    let mapping = ImportMappingConfig {
        target_engine: ModelKind::Swmm,
        layers: vec![
            LayerMappingRule {
                layer_name: "SEWER_NODE".into(),
                role: LayerRole::NodePoint,
                system_tag: Some("sewer".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "WATER_NODE".into(),
                role: LayerRole::NodePoint,
                system_tag: Some("water".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "SEWER_PIPE".into(),
                role: LayerRole::DrainageConduit,
                system_tag: Some("sewer".into()),
                default_material: None,
            },
        ],
        snap_tolerance_m: 0.5,
        ..ImportMappingConfig::default()
    };
    let crs = CrsDefinition {
        vertical_datum: Some("1985国家高程基准".into()),
        ..CrsDefinition::default()
    };
    let sem = build_semantic_layer(&raw, &mapping, &crs, &PipeCatalog::default());
    let graph = build_and_analyze_topology(&sem, &mapping, &crs);

    let top01 = graph
        .issues
        .iter()
        .find(|i| i.rule_id == "TOP-01")
        .expect("expected TOP-01 dangling endpoint issue");
    assert_eq!(top01.severity, IssueSeverity::Red);
    assert!(top01.blocking);
    assert_eq!(top01.proposed_repairs.len(), 1);
    let mh2_uid = &graph
        .nodes
        .iter()
        .find(|n| n.engine_id.as_str() == "MH2")
        .unwrap()
        .uid;
    match &top01.proposed_repairs[0] {
        RepairAction::SnapEndpoint {
            target_node_uid, ..
        } => {
            assert_eq!(
                target_node_uid, mh2_uid,
                "must only propose same-system MH2, never closer water node W1"
            );
        }
        other => panic!("expected SnapEndpoint proposal, got {other:?}"),
    }
}

#[test]
fn top03_planar_crossing_with_different_elevations_warns_and_never_auto_connects() {
    let raw = RawLayer {
        entities: vec![
            node_pt(
                "n1",
                "PIPE_NODE",
                "R1",
                0.0,
                50.0,
                Some(30.0),
                &[("kind", RawValue::Text("RESERVOIR".into()))],
            ),
            node_pt("n2", "PIPE_NODE", "J1", 100.0, 50.0, Some(20.0), &[]),
            node_pt("n3", "PIPE_NODE", "J2", 50.0, 0.0, Some(22.0), &[]),
            node_pt("n4", "PIPE_NODE", "J3", 50.0, 100.0, Some(22.0), &[]),
            line_ent(
                "l1",
                "WATER",
                "P1",
                (0.0, 50.0, Some(10.0)),
                (100.0, 50.0, Some(10.0)),
                &[("diameter", RawValue::Text("内径300".into()))],
            ),
            line_ent(
                "l2",
                "WATER",
                "P2",
                (50.0, 0.0, Some(12.5)),
                (50.0, 100.0, Some(12.5)),
                &[("diameter", RawValue::Text("内径200".into()))],
            ),
        ],
    };
    let mapping = ImportMappingConfig {
        target_engine: ModelKind::Epanet,
        layers: vec![
            LayerMappingRule {
                layer_name: "PIPE_NODE".into(),
                role: LayerRole::NodePoint,
                system_tag: Some("water".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "WATER".into(),
                role: LayerRole::WaterPipe,
                system_tag: Some("water".into()),
                default_material: None,
            },
        ],
        ..ImportMappingConfig::default()
    };
    let crs = CrsDefinition::default();
    let sem = build_semantic_layer(&raw, &mapping, &crs, &PipeCatalog::default());
    let graph = build_and_analyze_topology(&sem, &mapping, &crs);

    // Must keep exactly 4 nodes (no synthetic crossing junction created!) and 2 disconnected components!
    assert_eq!(graph.nodes.len(), 4);
    assert_ne!(graph.components[0], graph.components[2]);
    let top03 = graph
        .issues
        .iter()
        .find(|i| i.rule_id == "TOP-03")
        .expect("expected TOP-03 crossing warning");
    assert_eq!(top03.severity, IssueSeverity::Yellow);
    assert!(top03.message.contains("严禁自动连通"));
    assert!(top03.proposed_repairs.is_empty());
    // Component without reservoir triggers TOP-04
    assert!(
        graph
            .issues
            .iter()
            .any(|i| i.rule_id == "TOP-04" && i.blocking)
    );
}

#[test]
fn diagnostics_trigger_slp01_for_adverse_gravity_conduit_and_skip_pressure_main() {
    let raw = RawLayer {
        entities: vec![
            node_pt("m1", "MH", "M1", 0.0, 0.0, Some(8.0), &[]),
            node_pt(
                "m2",
                "MH",
                "M2",
                100.0,
                0.0,
                Some(9.5),
                &[("kind", RawValue::Text("OUTFALL".into()))],
            ),
            // Gravity conduit flowing uphill (8.0 -> 9.5)
            line_ent(
                "c_grav",
                "GRAVITY",
                "C_UPHILL",
                (0.0, 0.0, None),
                (100.0, 0.0, None),
                &[("diameter", RawValue::Text("内径500".into()))],
            ),
            // Pressure force main flowing uphill -> must NOT trigger SLP-01
            line_ent(
                "c_force",
                "FORCE_MAIN",
                "FM_UPHILL",
                (0.0, 0.0, None),
                (100.0, 0.0, None),
                &[("diameter", RawValue::Text("内径300".into()))],
            ),
        ],
    };
    let mapping = ImportMappingConfig {
        target_engine: ModelKind::Swmm,
        link_offsets_mode: Some(LinkOffsets::Depth),
        layers: vec![
            LayerMappingRule {
                layer_name: "MH".into(),
                role: LayerRole::NodePoint,
                system_tag: Some("sewer".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "GRAVITY".into(),
                role: LayerRole::DrainageConduit,
                system_tag: Some("sewer".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "FORCE_MAIN".into(),
                role: LayerRole::DrainageConduit,
                system_tag: Some("压力管".into()),
                default_material: None,
            },
        ],
        ..ImportMappingConfig::default()
    };
    let crs = CrsDefinition {
        vertical_datum: Some("1985国家高程基准".into()),
        ..CrsDefinition::default()
    };
    let sem = build_semantic_layer(&raw, &mapping, &crs, &PipeCatalog::default());
    let graph = build_and_analyze_topology(&sem, &mapping, &crs);

    let slp_issues: Vec<_> = graph
        .issues
        .iter()
        .filter(|i| i.rule_id == "SLP-01")
        .collect();
    assert_eq!(
        slp_issues.len(),
        1,
        "only gravity conduit should trigger SLP-01"
    );
    assert!(slp_issues[0].message.contains("C_UPHILL"));
    assert!(matches!(
        slp_issues[0].proposed_repairs.first(),
        Some(RepairAction::ReverseLink { .. })
    ));
}

#[test]
fn diagnostics_cover_map_txt_id_geo_top02_dia_ele_len_crs_and_green_disclaimer() {
    let raw = RawLayer {
        entities: vec![
            // Duplicate case-insensitive node IDs (ID-01) + ground < invert (ELE-01)
            node_pt(
                "n1",
                "MIXED",
                "J1",
                0.0,
                0.0,
                Some(10.0),
                &[("ground", RawValue::Number(9.0))],
            ),
            node_pt("n2", "MIXED", "j1", 50.0, 0.0, Some(10.0), &[]),
            // Explicit zero elevation (valid!) vs missing elevation (ELE-01 Red)
            node_pt("n3", "MIXED", "J_ZERO", 100.0, 0.0, Some(0.0), &[]),
            node_pt("n4", "MIXED", "J_MISS", 150.0, 0.0, None, &[]),
            // Pipe passing through J1(50,0) interior (TOP-02) + length mismatch (LEN-01) + missing diameter (DIA-01)
            line_ent(
                "l1",
                "MIXED",
                "P1",
                (0.0, 0.0, None),
                (100.0, 0.0, None),
                &[("length", RawValue::Number(180.0))],
            ),
            // Parallel pipe near same label (for TXT-01) + Φ300 (DIA-02 Red)
            line_ent(
                "l2",
                "UNMAPPED_PIPE",
                "P2",
                (0.0, 1.0, None),
                (100.0, 1.0, None),
                &[("diameter", RawValue::Text("Φ300".into()))],
            ),
            // Zero-length pipe (GEO-01)
            line_ent(
                "l3",
                "MIXED",
                "P_ZERO",
                (0.0, 0.0, None),
                (0.0, 0.0, None),
                &[("diameter", RawValue::Text("内径200".into()))],
            ),
            // Ambiguous label right between P1 (y=0) and P2 (y=1)
            RawEntity {
                raw_id: SourceEntityId::new("txt-1"),
                source: src("dxf-1", "LABELS", "T1"),
                layer: Some("LABELS".into()),
                geometry: RawGeometry::Text {
                    position: Point3D {
                        x: 50.0,
                        y: 0.5,
                        z: None,
                    },
                    content: "DN300".into(),
                    height: Some(1.0),
                    rotation_deg: 0.0,
                },
                attributes: BTreeMap::new(),
            },
            // Unsupported SPLINE
            RawEntity {
                raw_id: SourceEntityId::new("u1"),
                source: src("dxf-1", "LABELS", "U1"),
                layer: Some("LABELS".into()),
                geometry: RawGeometry::Unsupported {
                    raw_type: "SPLINE".into(),
                    reason: "unsupported".into(),
                },
                attributes: BTreeMap::new(),
            },
        ],
    };

    let mapping = ImportMappingConfig {
        target_engine: ModelKind::Epanet,
        layers: vec![
            LayerMappingRule {
                layer_name: "MIXED".into(),
                role: LayerRole::WaterPipe,
                system_tag: Some("water".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "LABELS".into(),
                role: LayerRole::LabelText,
                system_tag: Some("water".into()),
                default_material: None,
            },
        ],
        ..ImportMappingConfig::default()
    };

    // Unknown CRS triggers CRS-01
    let bad_crs = CrsDefinition {
        horizontal: HorizontalCrs::Unknown,
        ..CrsDefinition::default()
    };
    let sem_bad = build_semantic_layer(&raw, &mapping, &bad_crs, &PipeCatalog::default());
    let graph_bad = build_and_analyze_topology(&sem_bad, &mapping, &bad_crs);
    assert!(
        graph_bad
            .issues
            .iter()
            .any(|i| i.rule_id == "CRS-01" && i.blocking)
    );

    // Valid CRS triggers all domain cleaning rules
    let ok_crs = CrsDefinition::default();
    let sem = build_semantic_layer(&raw, &mapping, &ok_crs, &PipeCatalog::default());
    let graph = build_and_analyze_topology(&sem, &mapping, &ok_crs);

    let rules: Vec<&str> = graph.issues.iter().map(|i| i.rule_id.as_str()).collect();
    for required in [
        "MAP-01", "MAP-02", "ID-01", "ELE-01", "TXT-01", "TXT-02", "GEO-01", "LEN-01", "TOP-02",
        "DIA-01", "DIA-02", "TOP-04",
    ] {
        assert!(
            rules.contains(&required),
            "expected rule {required} to fire; got {rules:?}"
        );
    }

    // Explicit zero elevation J_ZERO must NOT trigger ELE-01 missing error
    assert!(
        !graph
            .issues
            .iter()
            .any(|i| i.rule_id == "ELE-01" && i.message.contains("J_ZERO")),
        "explicit 0.0 elevation must be treated as valid known zero"
    );
    assert!(
        graph
            .issues
            .iter()
            .any(|i| i.rule_id == "ELE-01" && i.message.contains("J_MISS")),
        "missing elevation must trigger ELE-01"
    );
}

#[test]
fn p0_n_invalid_or_conflicting_hydraulic_fields_emit_blocking_red_diagnostics() {
    let raw = RawLayer {
        entities: vec![
            node_pt(
                "r1",
                "NODE",
                "R1",
                0.0,
                0.0,
                Some(40.0),
                &[
                    ("kind", RawValue::Text("RESERVOIR".into())),
                    (
                        "head",
                        RawValue::Formula {
                            expression: "A1+10".into(),
                            cached_text: None,
                        },
                    ),
                ],
            ),
            node_pt(
                "j1",
                "NODE",
                "J1",
                100.0,
                0.0,
                Some(10.0),
                &[
                    (
                        "demand",
                        RawValue::Formula {
                            expression: "SUM(B2:B5)".into(),
                            cached_text: None,
                        },
                    ),
                    ("inflow", RawValue::Text("bad_inflow".into())),
                    ("max_depth", RawValue::Text("oops".into())),
                ],
            ),
            line_ent(
                "p1",
                "PIPE",
                "P1",
                (0.0, 0.0, None),
                (100.0, 0.0, None),
                &[
                    ("diameter", RawValue::Text("内径300".into())),
                    (
                        "roughness",
                        RawValue::Formula {
                            expression: "C1*1.1".into(),
                            cached_text: None,
                        },
                    ),
                    ("in_offset", RawValue::Text("not_a_number".into())),
                    ("out_offset", RawValue::Text("bad_off".into())),
                ],
            ),
        ],
    };
    let mapping = ImportMappingConfig {
        target_engine: ModelKind::Epanet,
        layers: vec![
            LayerMappingRule {
                layer_name: "NODE".into(),
                role: LayerRole::NodePoint,
                system_tag: Some("water".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "PIPE".into(),
                role: LayerRole::WaterPipe,
                system_tag: Some("water".into()),
                default_material: None,
            },
        ],
        ..ImportMappingConfig::default()
    };
    let crs = CrsDefinition::default();
    let sem = build_semantic_layer(&raw, &mapping, &crs, &PipeCatalog::default());
    let mut graph = build_and_analyze_topology(&sem, &mapping, &crs);

    // Every invalid field must emit a Red blocking issue
    for expected_substr in [
        "水源总水头",
        "基础需水量",
        "节点入流",
        "最大井深",
        "糙率",
        "上游管底偏移",
        "下游管底偏移",
    ] {
        assert!(
            graph.issues.iter().any(|i| i.severity == IssueSeverity::Red
                && i.blocking
                && i.message.contains(expected_substr)),
            "expected Red blocking issue mentioning {expected_substr}; got: {:?}",
            graph.issues
        );
    }

    // Also test Conflict roughness emits Red blocking issue
    graph.links[0].roughness.value = hydro_domain::hydrograph::FieldValue::Conflict {
        candidates: vec![110.0, 130.0],
    };
    hydro_domain::hydrograph::run_diagnostics(&mut graph, &sem, &mapping, &crs);
    assert!(graph.issues.iter().any(|i| i.severity == IssueSeverity::Red
        && i.blocking
        && i.message.contains("多来源糙率冲突")));
}
