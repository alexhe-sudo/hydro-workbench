//! Phase 0D2 Domain Tests — Deterministic EPANET & SWMM Export, Readback Parity,
//! Blocker & Dependency-Review Gates, and Four-State Readiness Separation.

use hydro_domain::catalog::PipeCatalog;
use hydro_domain::hydrograph::{
    AxisOrder, BindingState, CrsDefinition, DependencyDecision, DependencyImpact, DependencyKind,
    FieldValue, ImportMappingConfig, LayerMappingRule, LayerRole, MAX_CURVE_SAGITTA_M, Point3D,
    PolylineVertex, RawEntity, RawGeometry, RawLayer, RawValue, RemapId, RemapKind, SourceEntityId,
    SourceLocator, SourceRef, UnitPolicy, build_and_analyze_topology, build_semantic_layer,
    bulge_arc_steps, compute_dependency_impact_fingerprint, curve_discretization_steps,
    export_topology_to_inp, polyline_length_m,
};
use hydro_domain::inp::InpDocument;
use hydro_domain::model::{Geometry, HydroModel, ModelKind, Shape};
use hydro_domain::units::LinkOffsets;
use std::collections::BTreeMap;

fn src(id: &str, layer: &str, handle: &str) -> SourceRef {
    SourceRef {
        source_id: id.into(),
        content_blake3: format!("blake3:{id}"),
        parser_version: "dxf-v1".into(),
        locator: SourceLocator::Dxf {
            layer: layer.into(),
            entity_type: "ENT".into(),
            handle: Some(handle.into()),
            block_path: Vec::new(),
            byte_offset: 0,
            byte_len: 32,
        },
    }
}

fn build_clean_epanet_graph() -> hydro_domain::hydrograph::TopologyGraph {
    let raw = RawLayer {
        entities: vec![
            RawEntity {
                raw_id: SourceEntityId::new("r1"),
                source: src("water", "SRC", "1"),
                layer: Some("SRC".into()),
                geometry: RawGeometry::Point {
                    position: Point3D {
                        x: 0.0,
                        y: 0.0,
                        z: Some(45.0),
                    },
                },
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("R1".into())),
                    ("head".into(), RawValue::Number(45.0)),
                ]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("j1"),
                source: src("water", "NODE", "2"),
                layer: Some("NODE".into()),
                geometry: RawGeometry::Point {
                    position: Point3D {
                        x: 100.0,
                        y: 0.0,
                        z: Some(12.0),
                    },
                },
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("J1".into())),
                    ("demand".into(), RawValue::Number(5.0)),
                ]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("j2"),
                source: src("water", "NODE", "3"),
                layer: Some("NODE".into()),
                geometry: RawGeometry::Point {
                    position: Point3D {
                        x: 200.0,
                        y: 50.0,
                        z: Some(10.0),
                    },
                },
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("J2".into())),
                    ("demand".into(), RawValue::Number(8.0)),
                ]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("p1"),
                source: src("water", "PIPE", "10"),
                layer: Some("PIPE".into()),
                geometry: RawGeometry::Polyline {
                    vertices: vec![
                        PolylineVertex {
                            x: 0.0,
                            y: 0.0,
                            z: None,
                            bulge: 0.0,
                        },
                        PolylineVertex {
                            x: 50.0,
                            y: 15.0,
                            z: None,
                            bulge: 0.0,
                        },
                        PolylineVertex {
                            x: 100.0,
                            y: 0.0,
                            z: None,
                            bulge: 0.0,
                        },
                    ],
                    closed: false,
                },
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("P1".into())),
                    ("diameter".into(), RawValue::Text("内径300".into())),
                    ("roughness".into(), RawValue::Number(130.0)),
                ]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("p2"),
                source: src("water", "PIPE", "11"),
                layer: Some("PIPE".into()),
                geometry: RawGeometry::Line {
                    start: Point3D {
                        x: 100.0,
                        y: 0.0,
                        z: None,
                    },
                    end: Point3D {
                        x: 200.0,
                        y: 50.0,
                        z: None,
                    },
                },
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("P2".into())),
                    ("diameter".into(), RawValue::Text("外径315×18.7".into())),
                ]),
            },
        ],
    };

    let mapping = ImportMappingConfig {
        target_engine: ModelKind::Epanet,
        layers: vec![
            LayerMappingRule {
                layer_name: "SRC".into(),
                role: LayerRole::ReservoirOrSource,
                system_tag: Some("water".into()),
                default_material: None,
            },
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
    build_and_analyze_topology(&sem, &mapping, &crs)
}

#[test]
fn epanet_export_is_deterministic_preserves_vertices_and_passes_roundtrip_parity() {
    let graph = build_clean_epanet_graph();
    assert!(
        graph.blocking_issues().is_empty(),
        "issues: {:?}",
        graph.issues
    );

    let policy = UnitPolicy::default();
    let out1 =
        export_topology_to_inp(&graph, ModelKind::Epanet, "Water Test", &policy, &[]).unwrap();
    let out2 =
        export_topology_to_inp(&graph, ModelKind::Epanet, "Water Test", &policy, &[]).unwrap();

    assert_eq!(out1.inp_text, out2.inp_text);
    assert_eq!(out1.plan.inp_hash, out2.plan.inp_hash);
    assert!(out1.plan.roundtrip.parsed_ok);
    assert_eq!(out1.plan.roundtrip.hard_block_count, 0);
    assert!(out1.plan.roundtrip.mismatches.is_empty());
    assert_eq!(out1.plan.roundtrip.readback_node_count, 3);
    assert_eq!(out1.plan.roundtrip.readback_link_count, 2);
    assert!((out1.plan.source_coverage_ratio - 1.0).abs() < 1e-9);

    // Intermediate vertex of P1 emitted under [VERTICES]
    assert!(out1.inp_text.contains("[VERTICES]"));
    assert!(out1.inp_text.contains("P1\t50.000\t15.000"));

    // Strict separation of readiness states (0D2-P0-28)
    assert!(out1.plan.readiness.cleaning_rules_clear);
    assert!(out1.plan.readiness.model_parseable);
    assert!(out1.plan.readiness.pre_solve_valid);
    assert_eq!(out1.plan.readiness.solve_status, "not_run");
    assert_eq!(out1.plan.readiness.compliance_status, "not_evaluated");

    // Explicit defaults recorded for P2 roughness (P1 had explicit 130.0)
    assert!(
        out1.plan
            .explicit_defaults
            .iter()
            .any(|d| d.engine_id.as_str() == "P2" && d.field == "roughness_hw_c")
    );
}

#[test]
fn swmm_export_preserves_link_offsets_and_rectangular_culvert_shape() {
    let raw = RawLayer {
        entities: vec![
            RawEntity {
                raw_id: SourceEntityId::new("mh1"),
                source: src("swmm", "MH", "1"),
                layer: Some("MH".into()),
                geometry: RawGeometry::Point {
                    position: Point3D {
                        x: 0.0,
                        y: 0.0,
                        z: Some(10.0),
                    },
                },
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("MH1".into())),
                    ("ground".into(), RawValue::Number(13.2)),
                    ("inflow".into(), RawValue::Number(0.05)),
                ]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("mh2"),
                source: src("swmm", "MH", "2"),
                layer: Some("MH".into()),
                geometry: RawGeometry::Point {
                    position: Point3D {
                        x: 80.0,
                        y: 0.0,
                        z: Some(9.4),
                    },
                },
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("MH2".into())),
                    ("max_depth".into(), RawValue::Number(3.5)),
                ]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("out1"),
                source: src("swmm", "OUT", "3"),
                layer: Some("OUT".into()),
                geometry: RawGeometry::Point {
                    position: Point3D {
                        x: 160.0,
                        y: 20.0,
                        z: Some(8.8),
                    },
                },
                attributes: BTreeMap::from([("id".into(), RawValue::Text("OUT1".into()))]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("c1"),
                source: src("swmm", "COND", "10"),
                layer: Some("COND".into()),
                geometry: RawGeometry::Line {
                    start: Point3D {
                        x: 0.0,
                        y: 0.0,
                        z: None,
                    },
                    end: Point3D {
                        x: 80.0,
                        y: 0.0,
                        z: None,
                    },
                },
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("C1".into())),
                    ("diameter".into(), RawValue::Text("内径600".into())),
                    ("in_offset".into(), RawValue::Number(10.05)),
                    ("out_offset".into(), RawValue::Number(9.45)),
                ]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("c2"),
                source: src("swmm", "COND", "11"),
                layer: Some("COND".into()),
                geometry: RawGeometry::Polyline {
                    vertices: vec![
                        PolylineVertex {
                            x: 80.0,
                            y: 0.0,
                            z: None,
                            bulge: 0.0,
                        },
                        PolylineVertex {
                            x: 120.0,
                            y: 12.0,
                            z: None,
                            bulge: 0.0,
                        },
                        PolylineVertex {
                            x: 160.0,
                            y: 20.0,
                            z: None,
                            bulge: 0.0,
                        },
                    ],
                    closed: false,
                },
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("C2".into())),
                    ("diameter".into(), RawValue::Text("内径1000".into())),
                    ("shape".into(), RawValue::Text("RECT 1000x1000".into())),
                    ("in_offset".into(), RawValue::Number(9.40)),
                    ("out_offset".into(), RawValue::Number(8.80)),
                ]),
            },
        ],
    };

    let mapping = ImportMappingConfig {
        target_engine: ModelKind::Swmm,
        link_offsets_mode: Some(LinkOffsets::Elevation),
        layers: vec![
            LayerMappingRule {
                layer_name: "MH".into(),
                role: LayerRole::NodePoint,
                system_tag: Some("storm".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "OUT".into(),
                role: LayerRole::Outfall,
                system_tag: Some("storm".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "COND".into(),
                role: LayerRole::DrainageConduit,
                system_tag: Some("storm".into()),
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
    assert!(
        graph.blocking_issues().is_empty(),
        "issues: {:?}",
        graph.issues
    );

    let policy = UnitPolicy {
        swmm_link_offsets: LinkOffsets::Elevation,
        ..UnitPolicy::default()
    };
    let out = export_topology_to_inp(&graph, ModelKind::Swmm, "Storm Test", &policy, &[]).unwrap();
    assert!(out.inp_text.contains("LINK_OFFSETS\tELEVATION"));
    assert!(out.inp_text.contains("C2\tRECT_CLOSED"));
    assert!(out.inp_text.contains("[INFLOWS]"));
    assert!(out.inp_text.contains("C2\t120.000\t12.000"));

    // Readback verify RECT_CLOSED is preserved in SwmmModel
    let doc = InpDocument::parse(&out.inp_text).unwrap();
    let HydroModel::Swmm(sw) = HydroModel::from_document(&doc).unwrap() else {
        panic!("expected SWMM model");
    };
    let c2_xsec = sw.xsections.iter().find(|x| x.id == "C2").unwrap();
    assert_eq!(c2_xsec.shape, Shape::RectClosed);
    assert_eq!(sw.options.link_offsets, LinkOffsets::Elevation);
}

#[test]
fn unresolved_red_issues_and_unreviewed_hard_constraint_impacts_block_export() {
    let mut graph = build_clean_epanet_graph();
    let policy = UnitPolicy::default();

    // 1. Unreviewed blocking hard-constraint impact MUST block export (0D2-P0-13)
    let mut impact = DependencyImpact {
        impact_id: "impact-0001".into(),
        dependency_id: "hard-c1".into(),
        kind: DependencyKind::HardConstraint,
        title: "禁止缩径".into(),
        remap_id: RemapId::new("remap-0001"),
        remap_kind: RemapKind::Split,
        affected_old_ids: vec!["P1".into()],
        affected_new_ids: vec!["P1-A".into(), "P1-B".into()],
        affected_new_uids: Vec::new(),
        binding_state: BindingState::PendingReview,
        blocking_commit: true,
        review_note: "需确认".into(),
        reviewer_decision: None,
        semantic_fingerprint: compute_dependency_impact_fingerprint(
            "hard-c1",
            DependencyKind::HardConstraint,
            RemapKind::Split,
            &[],
            &[],
            &["P1".into()],
            &["P1-A".into(), "P1-B".into()],
        ),
    };
    assert!(
        export_topology_to_inp(
            &graph,
            ModelKind::Epanet,
            "Blocked",
            &policy,
            &[impact.clone()]
        )
        .is_err()
    );

    // Once reviewed, export succeeds
    impact.reviewer_decision = Some(DependencyDecision::CarryForwardToNewTargets);
    assert!(
        export_topology_to_inp(&graph, ModelKind::Epanet, "Unblocked", &policy, &[impact]).is_ok()
    );

    // 2. Unresolved Red blocking issue MUST block export (0D2-P0-17)
    graph.issues.push(hydro_domain::hydrograph::GraphIssue {
        issue_id: hydro_domain::hydrograph::IssueId::new("DIA-01-99999"),
        rule_id: "DIA-01".into(),
        severity: hydro_domain::hydrograph::IssueSeverity::Red,
        object_uids: Vec::new(),
        sources: Vec::new(),
        message: "管径缺失".into(),
        proposed_repairs: Vec::new(),
        blocking: true,
        accepted_reason: None,
    });
    assert!(export_topology_to_inp(&graph, ModelKind::Epanet, "Blocked", &policy, &[]).is_err());
}

#[test]
fn p0_l_bulge_polyline_and_arc_export_exact_arc_length_for_epanet_and_swmm() {
    // Semicircle chord 100 m with bulge = +1.0 and bulge = -1.0 -> exact arc length = 50*pi ≈ 157.080 m
    let make_bulge_raw = |bulge: f64, is_swmm: bool| RawLayer {
        entities: vec![
            RawEntity {
                raw_id: SourceEntityId::new("n1"),
                source: src("arc", "N", "1"),
                layer: Some("N".into()),
                geometry: RawGeometry::Point {
                    position: Point3D {
                        x: 0.0,
                        y: 0.0,
                        z: Some(20.0),
                    },
                },
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("N1".into())),
                    (
                        "kind".into(),
                        RawValue::Text(if is_swmm { "JUNCTION" } else { "RESERVOIR" }.into()),
                    ),
                ]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("n2"),
                source: src("arc", "N", "2"),
                layer: Some("N".into()),
                geometry: RawGeometry::Point {
                    position: Point3D {
                        x: 100.0,
                        y: 0.0,
                        z: Some(15.0),
                    },
                },
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("N2".into())),
                    (
                        "kind".into(),
                        RawValue::Text(if is_swmm { "OUTFALL" } else { "JUNCTION" }.into()),
                    ),
                ]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("p_bulge"),
                source: src("arc", "L", "10"),
                layer: Some("L".into()),
                geometry: RawGeometry::Polyline {
                    vertices: vec![
                        PolylineVertex {
                            x: 0.0,
                            y: 0.0,
                            z: None,
                            bulge,
                        },
                        PolylineVertex {
                            x: 100.0,
                            y: 0.0,
                            z: None,
                            bulge: 0.0,
                        },
                    ],
                    closed: false,
                },
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("P_ARC".into())),
                    ("diameter".into(), RawValue::Text("内径400".into())),
                ]),
            },
        ],
    };

    let expected_arc_len = 50.0 * std::f64::consts::PI; // 157.0796...
    let mut mid_ys = Vec::new();
    for bulge in [1.0_f64, -1.0_f64] {
        // EPANET
        let raw_ep = make_bulge_raw(bulge, false);
        let map_ep = ImportMappingConfig {
            target_engine: ModelKind::Epanet,
            layers: vec![
                LayerMappingRule {
                    layer_name: "N".into(),
                    role: LayerRole::NodePoint,
                    system_tag: Some("water".into()),
                    default_material: None,
                },
                LayerMappingRule {
                    layer_name: "L".into(),
                    role: LayerRole::WaterPipe,
                    system_tag: Some("water".into()),
                    default_material: None,
                },
            ],
            ..ImportMappingConfig::default()
        };
        let crs = CrsDefinition::default();
        let sem_ep = build_semantic_layer(&raw_ep, &map_ep, &crs, &PipeCatalog::default());
        let g_ep = build_and_analyze_topology(&sem_ep, &map_ep, &crs);
        assert!(g_ep.blocking_issues().is_empty(), "{:?}", g_ep.issues);
        let verts = &g_ep.links[0].vertices_m;
        assert!(
            verts.len() >= 9,
            "bulge arc must be discretized into >= 8 segments"
        );
        mid_ys.push(verts[verts.len() / 2].y);

        let out_ep = export_topology_to_inp(
            &g_ep,
            ModelKind::Epanet,
            "Bulge EP",
            &UnitPolicy::default(),
            &[],
        )
        .unwrap();
        let doc_ep = InpDocument::parse(&out_ep.inp_text).unwrap();
        let HydroModel::Epanet(ep) = HydroModel::from_document(&doc_ep).unwrap() else {
            panic!("expected EPANET");
        };
        let rb_len = ep.pipes[0].length.si.0;
        assert!(
            (rb_len - expected_arc_len).abs() < 0.2,
            "EPANET bulge={bulge} expected ~157.08 m, got {rb_len:.4} m"
        );

        // SWMM
        let raw_sw = make_bulge_raw(bulge, true);
        let map_sw = ImportMappingConfig {
            target_engine: ModelKind::Swmm,
            layers: vec![
                LayerMappingRule {
                    layer_name: "N".into(),
                    role: LayerRole::NodePoint,
                    system_tag: Some("storm".into()),
                    default_material: None,
                },
                LayerMappingRule {
                    layer_name: "L".into(),
                    role: LayerRole::DrainageConduit,
                    system_tag: Some("storm".into()),
                    default_material: None,
                },
            ],
            ..ImportMappingConfig::default()
        };
        let crs_sw = CrsDefinition {
            vertical_datum: Some("1985国家高程基准".into()),
            ..CrsDefinition::default()
        };
        let sem_sw = build_semantic_layer(&raw_sw, &map_sw, &crs_sw, &PipeCatalog::default());
        let g_sw = build_and_analyze_topology(&sem_sw, &map_sw, &crs_sw);
        assert!(g_sw.blocking_issues().is_empty(), "{:?}", g_sw.issues);
        let out_sw = export_topology_to_inp(
            &g_sw,
            ModelKind::Swmm,
            "Bulge SW",
            &UnitPolicy::default(),
            &[],
        )
        .unwrap();
        let doc_sw = InpDocument::parse(&out_sw.inp_text).unwrap();
        let HydroModel::Swmm(sw) = HydroModel::from_document(&doc_sw).unwrap() else {
            panic!("expected SWMM");
        };
        let sw_len = sw.conduits[0].length.si.0;
        assert!(
            (sw_len - expected_arc_len).abs() < 0.2,
            "SWMM bulge={bulge} expected ~157.08 m, got {sw_len:.4} m"
        );
    }
    // +1.0 and -1.0 must bulge to opposite sides of the chord (-50 vs +50)
    assert!(
        mid_ys[0] < -49.0 && mid_ys[1] > 49.0,
        "opposite bulge signs must curve to opposite sides: {mid_ys:?}"
    );

    // NorthEast axis swap preserves geometric handedness of bulge (+1.0 from (0,0)->(0,100) curves to North=+50)
    let raw_ne = RawLayer {
        entities: vec![RawEntity {
            raw_id: SourceEntityId::new("ne-arc"),
            source: src("ne", "L", "20"),
            layer: Some("L".into()),
            geometry: RawGeometry::Polyline {
                vertices: vec![
                    PolylineVertex {
                        x: 0.0,
                        y: 0.0,
                        z: None,
                        bulge: 1.0,
                    },
                    PolylineVertex {
                        x: 0.0,
                        y: 100.0,
                        z: None,
                        bulge: 0.0,
                    },
                ],
                closed: false,
            },
            attributes: BTreeMap::from([("id".into(), RawValue::Text("P_NE".into()))]),
        }],
    };
    let crs_ne = CrsDefinition {
        axis_order: AxisOrder::NorthEast,
        ..CrsDefinition::default()
    };
    let sem_ne = build_semantic_layer(
        &raw_ne,
        &ImportMappingConfig::default(),
        &crs_ne,
        &PipeCatalog::default(),
    );
    let ne_mid = sem_ne.links[0].vertices_m[sem_ne.links[0].vertices_m.len() / 2];
    assert!(
        ne_mid.y > 49.0,
        "NorthEast axis swap must invert engineering bulge sign so arc still bows +North; got {ne_mid:?}"
    );

    // RawGeometry::Arc also achieves < 0.1% arc-length accuracy
    let raw_arc = RawLayer {
        entities: vec![RawEntity {
            raw_id: SourceEntityId::new("raw-arc"),
            source: src("a", "L", "30"),
            layer: Some("L".into()),
            geometry: RawGeometry::Arc {
                center: Point3D {
                    x: 50.0,
                    y: 0.0,
                    z: None,
                },
                radius: 50.0,
                start_angle_deg: 0.0,
                end_angle_deg: 180.0,
            },
            attributes: BTreeMap::from([("id".into(), RawValue::Text("A1".into()))]),
        }],
    };
    let sem_arc = build_semantic_layer(
        &raw_arc,
        &ImportMappingConfig::default(),
        &CrsDefinition::default(),
        &PipeCatalog::default(),
    );
    let arc_len = hydro_domain::hydrograph::polyline_length_m(&sem_arc.links[0].vertices_m);
    assert!(
        (arc_len - expected_arc_len).abs() < 0.2,
        "RawGeometry::Arc semicircle length expected ~157.08 m, got {arc_len:.4} m"
    );
}

#[test]
fn p0_m_swmm_non_circular_sections_preserve_all_dimensions_and_block_missing_dims() {
    let raw = RawLayer {
        entities: vec![
            RawEntity {
                raw_id: SourceEntityId::new("m1"),
                source: src("sw", "MH", "1"),
                layer: Some("MH".into()),
                geometry: RawGeometry::Point {
                    position: Point3D {
                        x: 0.0,
                        y: 0.0,
                        z: Some(12.0),
                    },
                },
                attributes: BTreeMap::from([("id".into(), RawValue::Text("M1".into()))]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("m2"),
                source: src("sw", "MH", "2"),
                layer: Some("MH".into()),
                geometry: RawGeometry::Point {
                    position: Point3D {
                        x: 100.0,
                        y: 0.0,
                        z: Some(11.0),
                    },
                },
                attributes: BTreeMap::from([("id".into(), RawValue::Text("M2".into()))]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("m3"),
                source: src("sw", "MH", "3"),
                layer: Some("MH".into()),
                geometry: RawGeometry::Point {
                    position: Point3D {
                        x: 200.0,
                        y: 0.0,
                        z: Some(10.0),
                    },
                },
                attributes: BTreeMap::from([("id".into(), RawValue::Text("M3".into()))]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("out1"),
                source: src("sw", "OUT", "4"),
                layer: Some("OUT".into()),
                geometry: RawGeometry::Point {
                    position: Point3D {
                        x: 300.0,
                        y: 0.0,
                        z: Some(9.0),
                    },
                },
                attributes: BTreeMap::from([("id".into(), RawValue::Text("OUT1".into()))]),
            },
            // Non-square closed box culvert: RECT 1200x800 -> geom1=1.2m, geom2=0.8m
            RawEntity {
                raw_id: SourceEntityId::new("c_rect"),
                source: src("sw", "COND", "10"),
                layer: Some("COND".into()),
                geometry: RawGeometry::Line {
                    start: Point3D {
                        x: 0.0,
                        y: 0.0,
                        z: None,
                    },
                    end: Point3D {
                        x: 100.0,
                        y: 0.0,
                        z: None,
                    },
                },
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("C_RECT".into())),
                    ("shape".into(), RawValue::Text("RECT 1200x800".into())),
                ]),
            },
            // Open rectangular channel: RECT_OPEN 1000x1500 -> geom1=1.0m, geom2=1.5m
            RawEntity {
                raw_id: SourceEntityId::new("c_open"),
                source: src("sw", "COND", "11"),
                layer: Some("COND".into()),
                geometry: RawGeometry::Line {
                    start: Point3D {
                        x: 100.0,
                        y: 0.0,
                        z: None,
                    },
                    end: Point3D {
                        x: 200.0,
                        y: 0.0,
                        z: None,
                    },
                },
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("C_OPEN".into())),
                    ("shape".into(), RawValue::Text("RECT_OPEN 1000x1500".into())),
                ]),
            },
            // Asymmetric trapezoid: TRAP 1.2x2.0x1.5x2.5 -> geom1=1.2, geom2=2.0, geom3=1.5, geom4=2.5
            RawEntity {
                raw_id: SourceEntityId::new("c_trap"),
                source: src("sw", "COND", "12"),
                layer: Some("COND".into()),
                geometry: RawGeometry::Line {
                    start: Point3D {
                        x: 200.0,
                        y: 0.0,
                        z: None,
                    },
                    end: Point3D {
                        x: 300.0,
                        y: 0.0,
                        z: None,
                    },
                },
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("C_TRAP".into())),
                    (
                        "shape".into(),
                        RawValue::Text("TRAP 1.2x2.0x1.5x2.5".into()),
                    ),
                ]),
            },
        ],
    };

    let mapping = ImportMappingConfig {
        target_engine: ModelKind::Swmm,
        layers: vec![
            LayerMappingRule {
                layer_name: "MH".into(),
                role: LayerRole::NodePoint,
                system_tag: Some("storm".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "OUT".into(),
                role: LayerRole::Outfall,
                system_tag: Some("storm".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "COND".into(),
                role: LayerRole::DrainageConduit,
                system_tag: Some("storm".into()),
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
    assert!(
        graph.blocking_issues().is_empty(),
        "unexpected blocking issues: {:?}",
        graph.issues
    );

    let out = export_topology_to_inp(
        &graph,
        ModelKind::Swmm,
        "Sections",
        &UnitPolicy::default(),
        &[],
    )
    .unwrap();
    assert!(out.plan.roundtrip.mismatches.is_empty());

    let doc = InpDocument::parse(&out.inp_text).unwrap();
    let HydroModel::Swmm(sw) = HydroModel::from_document(&doc).unwrap() else {
        panic!("expected SWMM");
    };

    let rect = sw.xsections.iter().find(|x| x.id == "C_RECT").unwrap();
    assert_eq!(rect.shape, Shape::RectClosed);
    assert!(matches!(rect.geom1.si, Geometry::Length(l) if (l.0 - 1.2).abs() < 1e-4));
    assert!(
        matches!(rect.geom2.as_ref().unwrap().si, Geometry::Length(l) if (l.0 - 0.8).abs() < 1e-4)
    );

    let open = sw.xsections.iter().find(|x| x.id == "C_OPEN").unwrap();
    assert_eq!(open.shape, Shape::RectOpen);
    assert!(matches!(open.geom1.si, Geometry::Length(l) if (l.0 - 1.0).abs() < 1e-4));
    assert!(
        matches!(open.geom2.as_ref().unwrap().si, Geometry::Length(l) if (l.0 - 1.5).abs() < 1e-4)
    );

    let trap = sw.xsections.iter().find(|x| x.id == "C_TRAP").unwrap();
    assert_eq!(trap.shape, Shape::Trapezoidal);
    assert!(matches!(trap.geom1.si, Geometry::Length(l) if (l.0 - 1.2).abs() < 1e-4));
    assert!(
        matches!(trap.geom2.as_ref().unwrap().si, Geometry::Length(l) if (l.0 - 2.0).abs() < 1e-4)
    );
    assert!(
        matches!(trap.geom3.as_ref().unwrap().si, Geometry::Slope(s) if (s.0 - 1.5).abs() < 1e-4)
    );
    assert!(
        matches!(trap.geom4.as_ref().unwrap().si, Geometry::Slope(s) if (s.0 - 2.5).abs() < 1e-4)
    );

    // Missing required dimensions (e.g. TRAP without side slopes) MUST mark Invalid and block export
    // even if a separate diameter attribute is provided!
    let mut bad_raw = raw;
    bad_raw.entities.last_mut().unwrap().attributes = BTreeMap::from([
        ("id".into(), RawValue::Text("C_TRAP".into())),
        ("diameter".into(), RawValue::Text("内径1200".into())),
        ("shape".into(), RawValue::Text("TRAP 1.2x2.0".into())),
    ]);
    let bad_sem = build_semantic_layer(&bad_raw, &mapping, &crs, &PipeCatalog::default());
    let mut bad_graph = build_and_analyze_topology(&bad_sem, &mapping, &crs);
    assert!(
        !bad_graph.blocking_issues().is_empty(),
        "trapezoid without side slopes must trigger blocking issue"
    );
    assert!(
        export_topology_to_inp(
            &bad_graph,
            ModelKind::Swmm,
            "Bad",
            &UnitPolicy::default(),
            &[]
        )
        .is_err()
    );
    // Even if issues are cleared, swmm_export itself MUST refuse missing section_spec dimensions
    bad_graph.issues.clear();
    assert!(
        export_topology_to_inp(
            &bad_graph,
            ModelKind::Swmm,
            "Bad",
            &UnitPolicy::default(),
            &[]
        )
        .is_err(),
        "exporter must never synthesize default 1.0 slopes or duplicate diam_m"
    );
}

#[test]
fn p0_n_invalid_demand_inflow_and_conflicting_roughness_block_export_without_zeroing() {
    let policy = UnitPolicy::default();

    // 1. EPANET: invalid base_demand_lps (Excel formula) must NOT silently export as 0.0
    let mut ep_graph = build_clean_epanet_graph();
    let j1 = ep_graph
        .nodes
        .iter_mut()
        .find(|n| n.engine_id.as_str() == "J1")
        .unwrap();
    j1.base_demand_lps.value = FieldValue::Invalid {
        raw: "=SUM(B2:B3)".into(),
        reason: "包含 Excel 公式".into(),
    };
    assert!(
        export_topology_to_inp(&ep_graph, ModelKind::Epanet, "BadDemand", &policy, &[]).is_err(),
        "invalid demand must block EPANET export instead of defaulting to 0.0"
    );

    // 2. EPANET: conflicting roughness must NOT fall back to default_hw_c
    let mut ep_conflict = build_clean_epanet_graph();
    ep_conflict.links[0].roughness.value = FieldValue::Conflict {
        candidates: vec![110.0, 130.0],
    };
    assert!(
        export_topology_to_inp(&ep_conflict, ModelKind::Epanet, "ConflictC", &policy, &[]).is_err(),
        "conflicting roughness must block EPANET export instead of falling back to default"
    );

    // 3. SWMM: invalid inflow_cms must NOT be skipped/zeroed; conflicting roughness must NOT fall back
    let raw_sw = RawLayer {
        entities: vec![
            RawEntity {
                raw_id: SourceEntityId::new("mh1"),
                source: src("sw", "MH", "1"),
                layer: Some("MH".into()),
                geometry: RawGeometry::Point {
                    position: Point3D {
                        x: 0.0,
                        y: 0.0,
                        z: Some(10.0),
                    },
                },
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("MH1".into())),
                    (
                        "inflow".into(),
                        RawValue::Formula {
                            expression: "C2*0.01".into(),
                            cached_text: None,
                        },
                    ),
                ]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("out1"),
                source: src("sw", "OUT", "2"),
                layer: Some("OUT".into()),
                geometry: RawGeometry::Point {
                    position: Point3D {
                        x: 80.0,
                        y: 0.0,
                        z: Some(9.0),
                    },
                },
                attributes: BTreeMap::from([("id".into(), RawValue::Text("OUT1".into()))]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("c1"),
                source: src("sw", "COND", "10"),
                layer: Some("COND".into()),
                geometry: RawGeometry::Line {
                    start: Point3D {
                        x: 0.0,
                        y: 0.0,
                        z: None,
                    },
                    end: Point3D {
                        x: 80.0,
                        y: 0.0,
                        z: None,
                    },
                },
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("C1".into())),
                    ("diameter".into(), RawValue::Text("内径500".into())),
                ]),
            },
        ],
    };
    let map_sw = ImportMappingConfig {
        target_engine: ModelKind::Swmm,
        layers: vec![
            LayerMappingRule {
                layer_name: "MH".into(),
                role: LayerRole::NodePoint,
                system_tag: Some("storm".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "OUT".into(),
                role: LayerRole::Outfall,
                system_tag: Some("storm".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "COND".into(),
                role: LayerRole::DrainageConduit,
                system_tag: Some("storm".into()),
                default_material: None,
            },
        ],
        ..ImportMappingConfig::default()
    };
    let crs_sw = CrsDefinition {
        vertical_datum: Some("1985国家高程基准".into()),
        ..CrsDefinition::default()
    };
    let sem_sw = build_semantic_layer(&raw_sw, &map_sw, &crs_sw, &PipeCatalog::default());
    let mut sw_graph = build_and_analyze_topology(&sem_sw, &map_sw, &crs_sw);
    assert!(
        !sw_graph.blocking_issues().is_empty(),
        "formula inflow must emit Red blocking diagnostic"
    );
    assert!(export_topology_to_inp(&sw_graph, ModelKind::Swmm, "BadInflow", &policy, &[]).is_err());

    // Even if issues are bypassed, exporter itself MUST reject Invalid inflow
    sw_graph.issues.clear();
    assert!(
        export_topology_to_inp(&sw_graph, ModelKind::Swmm, "BadInflow", &policy, &[]).is_err(),
        "SWMM exporter must reject Invalid inflow instead of skipping it"
    );

    // Fix inflow, inject Conflict roughness -> exporter MUST reject instead of falling back to default_swmm_n
    sw_graph.nodes[0].inflow_cms.value = FieldValue::Missing;
    sw_graph.links[0].roughness.value = FieldValue::Conflict {
        candidates: vec![0.013, 0.015],
    };
    assert!(
        export_topology_to_inp(&sw_graph, ModelKind::Swmm, "ConflictN", &policy, &[]).is_err(),
        "SWMM exporter must reject Conflict roughness"
    );
}

#[test]
fn p0_l_sagitta_is_honored_without_64_segment_truncation() {
    let pi = std::f64::consts::PI;
    // R=50 m semicircle: sagitta <= 0.01 m requires ~79 segments; old clamp(8, 64) gave 64 (0.0151 m).
    let steps = curve_discretization_steps(pi, 50.0, MAX_CURVE_SAGITTA_M);
    assert!(steps > 64, "must not truncate at 64 segments, got {steps}");
    let theoretical_sagitta = 50.0 * (1.0 - (pi / (2.0 * steps as f64)).cos());
    assert!(
        theoretical_sagitta <= MAX_CURVE_SAGITTA_M + 1e-12,
        "theoretical sagitta {theoretical_sagitta} exceeds 0.01 m"
    );
    assert_eq!(bulge_arc_steps(100.0, 1.0, MAX_CURVE_SAGITTA_M), steps);
    assert_eq!(bulge_arc_steps(100.0, -1.0, MAX_CURVE_SAGITTA_M), steps);

    // Very large radius must also scale segment count instead of being silently capped.
    let huge_steps = curve_discretization_steps(2.0 * pi, 1_000_000.0, MAX_CURVE_SAGITTA_M);
    assert!(
        huge_steps > 10_000,
        "large radius must not be clamped, got {huge_steps}"
    );

    let raw = RawLayer {
        entities: vec![RawEntity {
            raw_id: SourceEntityId::new("sag"),
            source: src("arc", "L", "40"),
            layer: Some("L".into()),
            geometry: RawGeometry::Polyline {
                vertices: vec![
                    PolylineVertex {
                        x: 0.0,
                        y: 0.0,
                        z: None,
                        bulge: 1.0,
                    },
                    PolylineVertex {
                        x: 100.0,
                        y: 0.0,
                        z: None,
                        bulge: 0.0,
                    },
                ],
                closed: false,
            },
            attributes: BTreeMap::from([("id".into(), RawValue::Text("P_SAG".into()))]),
        }],
    };
    let mapping = ImportMappingConfig {
        target_engine: ModelKind::Epanet,
        layers: vec![LayerMappingRule {
            layer_name: "L".into(),
            role: LayerRole::WaterPipe,
            system_tag: Some("water".into()),
            default_material: None,
        }],
        ..ImportMappingConfig::default()
    };
    let sem = build_semantic_layer(
        &raw,
        &mapping,
        &CrsDefinition::default(),
        &PipeCatalog::default(),
    );
    let verts = &sem.links[0].vertices_m;
    assert_eq!(
        verts.len(),
        steps + 1,
        "discretization must emit steps+1 vertices"
    );
    for w in verts.windows(2) {
        let mid_x = 0.5 * (w[0].x + w[1].x);
        let mid_y = 0.5 * (w[0].y + w[1].y);
        let sagitta = 50.0 - (mid_x - 50.0).hypot(mid_y);
        assert!(
            sagitta <= MAX_CURVE_SAGITTA_M + 1e-6,
            "segment sagitta {sagitta:.6} m exceeds 0.01 m"
        );
    }
    let arc_len = polyline_length_m(verts);
    assert!(
        (arc_len - 50.0 * pi).abs() < 0.02,
        "R=50 semicircle length expected ~157.0796, got {arc_len:.4}"
    );
}

#[test]
fn p0_m_section_parser_is_strict_and_never_rewrites_negative_or_ambiguous_dimensions() {
    let mapping = ImportMappingConfig {
        target_engine: ModelKind::Swmm,
        layers: vec![LayerMappingRule {
            layer_name: "COND".into(),
            role: LayerRole::DrainageConduit,
            system_tag: Some("storm".into()),
            default_material: None,
        }],
        ..ImportMappingConfig::default()
    };
    let crs = CrsDefinition::default();
    let catalog = PipeCatalog::default();
    let parse = |shape_text: &str| {
        let raw = RawLayer {
            entities: vec![RawEntity {
                raw_id: SourceEntityId::new("sec"),
                source: src("sw", "COND", "50"),
                layer: Some("COND".into()),
                geometry: RawGeometry::Line {
                    start: Point3D {
                        x: 0.0,
                        y: 0.0,
                        z: None,
                    },
                    end: Point3D {
                        x: 100.0,
                        y: 0.0,
                        z: None,
                    },
                },
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("C1".into())),
                    ("shape".into(), RawValue::Text(shape_text.into())),
                ]),
            }],
        };
        let sem = build_semantic_layer(&raw, &mapping, &crs, &catalog);
        sem.links[0].section_spec.value.clone()
    };
    let assert_known =
        |shape_text: &str, g1: f64, g2: Option<f64>, g3: Option<f64>, g4: Option<f64>| match parse(
            shape_text,
        ) {
            FieldValue::Known { value } => {
                assert!(
                    (value.geom1_m - g1).abs() < 1e-9,
                    "{shape_text}: geom1={}",
                    value.geom1_m
                );
                let close = |a: Option<f64>, b: Option<f64>| match (a, b) {
                    (Some(x), Some(y)) => (x - y).abs() < 1e-9,
                    (None, None) => true,
                    _ => false,
                };
                assert!(
                    close(value.geom2_m, g2),
                    "{shape_text}: geom2={:?}",
                    value.geom2_m
                );
                assert!(
                    close(value.geom3, g3),
                    "{shape_text}: geom3={:?}",
                    value.geom3
                );
                assert!(
                    close(value.geom4, g4),
                    "{shape_text}: geom4={:?}",
                    value.geom4
                );
            }
            other => panic!("{shape_text} expected Known section, got {other:?}"),
        };
    let assert_invalid = |shape_text: &str| match parse(shape_text) {
        FieldValue::Invalid { .. } => {}
        other => panic!("{shape_text} expected Invalid section, got {other:?}"),
    };

    // Explicit-unit and mixed-unit-size valid inputs must preserve real engineering values.
    assert_known("RECT 120cmx80cm", 1.2, Some(0.8), None, None);
    assert_known("RECT 1200x800", 1.2, Some(0.8), None, None);
    assert_known("RECT 1.2m x 0.8m", 1.2, Some(0.8), None, None);
    assert_known("RECT_OPEN 1000x1500", 1.0, Some(1.5), None, None);
    assert_known("TRAP 1.2x2.0x1.5x2.5", 1.2, Some(2.0), Some(1.5), Some(2.5));
    assert_known("CIRC 1200", 1.2, None, None, None);

    // Negative/zero dimensions and negative slopes must never be rewritten as positive.
    assert_invalid("RECT -1200x800");
    assert_invalid("RECT 1200x-800");
    assert_invalid("RECT 0x800");
    assert_invalid("RECT -1.2x0.8");
    assert_invalid("TRAP 1.2x2.0x-1.5x2.5");
    assert_invalid("TRAP 1.2x2.0x1.5x-2.5");
    assert_invalid("TRAP -1.2x2.0x1.5x2.5");
    // Trapezoid side slopes are dimensionless; units on slopes are invalid.
    assert_invalid("TRAP 1.2x2.0x1.5mx2.5");
    // Mixed explicit/implicit units and ambiguous magnitude mixes are rejected.
    assert_invalid("RECT 1200x0.8m");
    assert_invalid("RECT 120cmx80");
    assert_invalid("RECT 1200x1.2m");
    // Wrong parameter count, trailing garbage, bad units, and trailing separators.
    assert_invalid("RECT 1200");
    assert_invalid("RECT 1200x800x500");
    assert_invalid("RECT 1200x800abc");
    assert_invalid("RECT 1200xfoo");
    assert_invalid("RECT 1200x800x");
    assert_invalid("TRAP 1.2x2.0x1.5");
    assert_invalid("TRAP 1.2x2.0x1.5x2.5x1.0");
    assert_invalid("CIRC 1200x800");
    assert_invalid("RECT 120cmx80cmx");
}
