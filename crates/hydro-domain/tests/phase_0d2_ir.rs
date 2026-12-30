//! Phase 0D2 Domain Tests — HydroGraph IR Four-Layer Data Model, Schemas,
//! Stable Identities, Provenance, and Non-Zero-Coerced Semantic Parsing.

use hydro_domain::catalog::PipeCatalog;
use hydro_domain::hydrograph::{
    BlockTransform2D, CrsDefinition, DiameterConvention, EngineElementId, FieldValue,
    HydroGraphSnapshot, ImportMappingConfig, LayerMappingRule, LayerRole, LengthUnit,
    MAX_CURVE_SAGITTA_M, Point3D, PolylineVertex, RawEntity, RawGeometry, RawLayer, RawValue,
    SemanticExpansionBudget, SourceEntityId, SourceKind, SourceLocator, SourceRef,
    SourceSnapshotMeta, TopologyGraph, ValueOrigin, build_semantic_layer, bulge_arc_steps,
    derive_object_uid, parse_diameter_text, try_build_semantic_layer,
    try_build_semantic_layer_with_budget,
};
use hydro_domain::model::ModelKind;
use hydro_domain::{domain_schemas, phase_0d_schemas};
use std::collections::BTreeMap;

fn make_source_ref(source_id: &str, hash: &str, locator: SourceLocator) -> SourceRef {
    SourceRef {
        source_id: source_id.to_owned(),
        content_blake3: hash.to_owned(),
        parser_version: "test-v1".to_owned(),
        locator,
    }
}

fn dxf_locator(layer: &str, etype: &str, handle: &str) -> SourceLocator {
    SourceLocator::Dxf {
        layer: layer.to_owned(),
        entity_type: etype.to_owned(),
        handle: Some(handle.to_owned()),
        block_path: Vec::new(),
        byte_offset: 0,
        byte_len: 32,
    }
}

fn xlsx_locator(sheet: &str, cell: &str, row: u32, col: u32) -> SourceLocator {
    SourceLocator::Xlsx {
        sheet: sheet.to_owned(),
        cell_ref: cell.to_owned(),
        row,
        col,
        column_name: None,
    }
}

#[test]
fn schemas_preserve_legacy_8_and_export_phase_0d_ir_contracts() {
    let legacy = domain_schemas();
    assert_eq!(legacy.len(), 8, "existing domain_schemas() must stay 8");

    let phase_0d = phase_0d_schemas();
    for expected in [
        "HydroGraphSnapshot",
        "RawLayer",
        "SemanticLayer",
        "TopologyGraph",
        "CrsDefinition",
        "GraphIssue",
        "RepairAction",
        "RepairPreview",
        "ObjectRemap",
        "DependencyImpact",
        "ExportPlan",
    ] {
        let schema = phase_0d
            .get(expected)
            .unwrap_or_else(|| panic!("missing phase_0d schema {expected}"));
        let serialized = serde_json::to_string(schema).unwrap();
        assert!(
            serialized.contains(expected) || serialized.contains("properties"),
            "schema {expected} should serialize cleanly"
        );
    }
}

#[test]
fn identity_namespaces_prevent_uid_collision_on_reused_engine_id() {
    let engine_id = EngineElementId::new("P12");
    let uid_old = derive_object_uid(
        "link",
        "blake3:src-a",
        "handle:10A|(0,0)-(100,0)",
        engine_id.as_str(),
    );
    let uid_new_same_id = derive_object_uid(
        "link",
        "blake3:src-b",
        "handle:99F|(500,500)-(600,500)",
        engine_id.as_str(),
    );
    assert_ne!(
        uid_old, uid_new_same_id,
        "ObjectUid must never be derived solely from EngineElementId"
    );

    // Deterministic repeatability
    let uid_repeat = derive_object_uid("link", "blake3:src-a", "handle:10A|(0,0)-(100,0)", "P12");
    assert_eq!(uid_old, uid_repeat);
}

#[test]
fn snapshot_hashes_are_deterministic_regardless_of_source_slice_order() {
    let meta_a = SourceSnapshotMeta {
        source_id: "src-a".into(),
        filename: "pipes.dxf".into(),
        kind: SourceKind::Dxf,
        content_blake3: "blake3:aaaa".into(),
        byte_size: 1200,
        encoding: "UTF-8".into(),
        parser_version: "dxf-v1".into(),
        sheets: Vec::new(),
        entity_count: 10,
        unsupported_count: 0,
        warnings: Vec::new(),
    };
    let meta_b = SourceSnapshotMeta {
        source_id: "src-b".into(),
        filename: "nodes.xlsx".into(),
        kind: SourceKind::Xlsx,
        content_blake3: "blake3:bbbb".into(),
        byte_size: 2400,
        encoding: "UTF-8".into(),
        parser_version: "xlsx-v1".into(),
        sheets: vec!["Nodes".into()],
        entity_count: 5,
        unsupported_count: 0,
        warnings: Vec::new(),
    };
    let mapping = ImportMappingConfig::default();
    let crs = CrsDefinition::default();
    let graph = TopologyGraph::default();

    let s1 = HydroGraphSnapshot::from_layers(
        None,
        &[meta_a.clone(), meta_b.clone()],
        &mapping,
        &crs,
        &graph,
        1,
    )
    .unwrap();
    let s2 =
        HydroGraphSnapshot::from_layers(None, &[meta_b, meta_a.clone()], &mapping, &crs, &graph, 1)
            .unwrap();
    assert_eq!(
        s1, s2,
        "source list permutation must yield identical snapshot"
    );

    // Changing revision changes snapshot_id
    let s3 = HydroGraphSnapshot::from_layers(
        Some(s1.snapshot_id.clone()),
        &[meta_a],
        &mapping,
        &crs,
        &graph,
        2,
    )
    .unwrap();
    assert_ne!(s1.snapshot_id, s3.snapshot_id);
    assert_ne!(s1.source_set_hash, s3.source_set_hash);
}

#[test]
fn raw_layer_preserves_bulge_z_block_transform_and_unsupported_entities() {
    let src = make_source_ref(
        "s1",
        "blake3:1111",
        dxf_locator("WATER", "LWPOLYLINE", "10"),
    );
    let raw = RawLayer {
        entities: vec![
            RawEntity {
                raw_id: SourceEntityId::new("raw-1"),
                source: src.clone(),
                layer: Some("WATER".into()),
                geometry: RawGeometry::Polyline {
                    vertices: vec![
                        PolylineVertex {
                            x: 0.0,
                            y: 0.0,
                            z: Some(12.5),
                            bulge: 0.25,
                        },
                        PolylineVertex {
                            x: 50.0,
                            y: 0.0,
                            z: Some(12.3),
                            bulge: 0.0,
                        },
                    ],
                    closed: false,
                },
                attributes: BTreeMap::new(),
            },
            RawEntity {
                raw_id: SourceEntityId::new("raw-2"),
                source: make_source_ref("s1", "blake3:1111", dxf_locator("WATER", "INSERT", "11")),
                layer: Some("WATER".into()),
                geometry: RawGeometry::BlockReference {
                    block_name: "MANHOLE_STD".into(),
                    transform: BlockTransform2D {
                        insert: Point3D {
                            x: 50.0,
                            y: 0.0,
                            z: Some(12.3),
                        },
                        scale_x: 1.0,
                        scale_y: 1.0,
                        scale_z: 1.0,
                        rotation_deg: 45.0,
                    },
                    attributes: BTreeMap::from([("井号".into(), "MH-1".into())]),
                },
                attributes: BTreeMap::new(),
            },
            RawEntity {
                raw_id: SourceEntityId::new("raw-3"),
                source: make_source_ref("s1", "blake3:1111", dxf_locator("MISC", "SPLINE", "12")),
                layer: Some("MISC".into()),
                geometry: RawGeometry::Unsupported {
                    raw_type: "SPLINE".into(),
                    reason: "样条曲线需离散化或人工确认".into(),
                },
                attributes: BTreeMap::new(),
            },
        ],
    };

    let summaries = raw.summarize_layers();
    assert_eq!(summaries.len(), 2);
    let water = summaries.iter().find(|s| s.layer_name == "WATER").unwrap();
    assert_eq!(water.entity_count, 2);
    assert_eq!(water.geometry_kinds.get("polyline"), Some(&1));
    assert_eq!(water.geometry_kinds.get("block_reference"), Some(&1));
    let misc = summaries.iter().find(|s| s.layer_name == "MISC").unwrap();
    assert_eq!(misc.geometry_kinds.get("unsupported"), Some(&1));
}

#[test]
fn semantic_layer_never_coerces_missing_or_formula_to_zero_and_detects_conflicts() {
    let raw = RawLayer {
        entities: vec![
            // Node with explicit 0.0 elevation
            RawEntity {
                raw_id: SourceEntityId::new("row-zero"),
                source: make_source_ref("xlsx-1", "blake3:x1", xlsx_locator("Nodes", "A2", 2, 1)),
                layer: Some("xlsx:Nodes".into()),
                geometry: RawGeometry::TabularRow,
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("J_ZERO".into())),
                    ("x".into(), RawValue::Number(0.0)),
                    ("y".into(), RawValue::Number(0.0)),
                    ("invert".into(), RawValue::Number(0.0)),
                ]),
            },
            // Node with blank / "-" / "未知" elevation -> MUST stay Missing, NEVER 0.0
            RawEntity {
                raw_id: SourceEntityId::new("row-blank"),
                source: make_source_ref("xlsx-1", "blake3:x1", xlsx_locator("Nodes", "A3", 3, 1)),
                layer: Some("xlsx:Nodes".into()),
                geometry: RawGeometry::TabularRow,
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("J_BLANK".into())),
                    ("x".into(), RawValue::Number(10.0)),
                    ("y".into(), RawValue::Number(0.0)),
                    ("invert".into(), RawValue::Null),
                    ("ground".into(), RawValue::Text("-".into())),
                    ("max_depth".into(), RawValue::Text("未知".into())),
                ]),
            },
            // Node with Excel formula -> MUST become Invalid (never evaluated)
            RawEntity {
                raw_id: SourceEntityId::new("row-formula"),
                source: make_source_ref("xlsx-1", "blake3:x1", xlsx_locator("Nodes", "A4", 4, 1)),
                layer: Some("xlsx:Nodes".into()),
                geometry: RawGeometry::TabularRow,
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("J_FORMULA".into())),
                    ("x".into(), RawValue::Number(20.0)),
                    ("y".into(), RawValue::Number(0.0)),
                    (
                        "invert".into(),
                        RawValue::Formula {
                            expression: "SUM(B2:B3)".into(),
                            cached_text: None,
                        },
                    ),
                ]),
            },
            // Multi-source conflict: same node ID J_CONFLICT in CAD (Z=10.0) and XLSX (invert=11.5)
            RawEntity {
                raw_id: SourceEntityId::new("cad-conflict"),
                source: make_source_ref("dxf-1", "blake3:d1", dxf_locator("NODES", "POINT", "20")),
                layer: Some("NODES".into()),
                geometry: RawGeometry::Point {
                    position: Point3D {
                        x: 30.0,
                        y: 0.0,
                        z: Some(10.0),
                    },
                },
                attributes: BTreeMap::from([("id".into(), RawValue::Text("J_CONFLICT".into()))]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("xlsx-conflict"),
                source: make_source_ref("xlsx-1", "blake3:x1", xlsx_locator("Nodes", "A5", 5, 1)),
                layer: Some("xlsx:Nodes".into()),
                geometry: RawGeometry::TabularRow,
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("J_CONFLICT".into())),
                    ("x".into(), RawValue::Number(30.0)),
                    ("y".into(), RawValue::Number(0.0)),
                    ("invert".into(), RawValue::Number(11.5)),
                ]),
            },
        ],
    };

    let mapping = ImportMappingConfig {
        target_engine: ModelKind::Swmm,
        layers: vec![LayerMappingRule {
            layer_name: "NODES".into(),
            role: LayerRole::NodePoint,
            system_tag: Some("sewer".into()),
            default_material: None,
        }],
        ..ImportMappingConfig::default()
    };
    let crs = CrsDefinition::default();
    let catalog = PipeCatalog::default();
    let sem = build_semantic_layer(&raw, &mapping, &crs, &catalog);

    let j_zero = sem
        .nodes
        .iter()
        .find(|n| n.engine_id.as_str() == "J_ZERO")
        .unwrap();
    assert_eq!(
        j_zero.invert_or_elevation_m.value,
        FieldValue::Known { value: 0.0 }
    );
    assert_eq!(j_zero.invert_or_elevation_m.origin, ValueOrigin::Source);

    let j_blank = sem
        .nodes
        .iter()
        .find(|n| n.engine_id.as_str() == "J_BLANK")
        .unwrap();
    assert!(j_blank.invert_or_elevation_m.value.is_missing());
    assert!(j_blank.ground_elevation_m.value.is_missing());
    assert!(j_blank.max_depth_m.value.is_missing());

    let j_formula = sem
        .nodes
        .iter()
        .find(|n| n.engine_id.as_str() == "J_FORMULA")
        .unwrap();
    assert!(
        matches!(
            j_formula.invert_or_elevation_m.value,
            FieldValue::Invalid { .. }
        ),
        "Excel formula must be marked Invalid, not executed or coerced to 0"
    );

    let j_conflict = sem
        .nodes
        .iter()
        .find(|n| n.engine_id.as_str() == "J_CONFLICT")
        .unwrap();
    match &j_conflict.invert_or_elevation_m.value {
        FieldValue::Conflict { candidates } => {
            assert_eq!(candidates.len(), 2);
            assert!(candidates.contains(&10.0) && candidates.contains(&11.5));
        }
        other => panic!("expected Conflict for multi-source elevation mismatch, got {other:?}"),
    }
}

#[test]
fn diameter_parser_distinguishes_dn_de_phi_wall_inner_and_units() {
    let catalog = PipeCatalog::default();

    let dn = parse_diameter_text("DN300", &catalog).unwrap();
    assert_eq!(dn.convention, DiameterConvention::NominalDn);
    assert_eq!(dn.nominal_dn_mm, Some(300));
    assert_eq!(dn.inner_diameter_mm, None);
    assert!(dn.requires_confirmation);

    let de = parse_diameter_text("De315", &catalog).unwrap();
    assert_eq!(de.convention, DiameterConvention::OuterDe);
    assert_eq!(de.outer_diameter_mm, Some(315.0));
    assert!(
        de.requires_confirmation,
        "De315 without wall/SDR must require confirmation"
    );
    assert_ne!(
        de.inner_diameter_mm,
        Some(315.0),
        "De315 must never be conflated with 315mm inner bore"
    );

    let phi = parse_diameter_text("Φ300", &catalog).unwrap();
    assert_eq!(phi.convention, DiameterConvention::AmbiguousPhiOrD);
    assert_eq!(phi.inner_diameter_mm, None);
    assert!(phi.requires_confirmation);

    let od_wall = parse_diameter_text("外径315×18.7", &catalog).unwrap();
    assert_eq!(od_wall.convention, DiameterConvention::OuterWithWall);
    assert!((od_wall.inner_diameter_mm.unwrap() - 277.6).abs() < 1e-6);
    assert!(!od_wall.requires_confirmation);

    let inner = parse_diameter_text("内径277.6", &catalog).unwrap();
    assert_eq!(inner.convention, DiameterConvention::InnerBore);
    assert!((inner.inner_diameter_mm.unwrap() - 277.6).abs() < 1e-6);
    assert!(!inner.requires_confirmation);

    let meters = parse_diameter_text("0.3 m", &catalog).unwrap();
    assert!((meters.inner_diameter_mm.unwrap() - 300.0).abs() < 1e-6);
    assert!(!meters.requires_confirmation);

    let mm = parse_diameter_text("300 mm", &catalog).unwrap();
    assert!((mm.inner_diameter_mm.unwrap() - 300.0).abs() < 1e-6);
    assert!(!mm.requires_confirmation);

    // Non-positive or empty rejected
    assert!(parse_diameter_text("", &catalog).is_none());
    assert!(parse_diameter_text("DN0", &catalog).is_none());
    assert!(parse_diameter_text("-200", &catalog).is_none());
}

#[test]
fn rectangular_culvert_without_dimensions_is_not_coerced_to_circular() {
    let raw = RawLayer {
        entities: vec![RawEntity {
            raw_id: SourceEntityId::new("culvert-1"),
            source: make_source_ref(
                "csv-1",
                "blake3:c1",
                SourceLocator::Csv {
                    record_index: 1,
                    line_start: 2,
                    line_end: 2,
                    column_name: None,
                },
            ),
            layer: Some("csv:conduits".into()),
            geometry: RawGeometry::TabularRow,
            attributes: BTreeMap::from([
                ("id".into(), RawValue::Text("C_BOX".into())),
                ("from".into(), RawValue::Text("M1".into())),
                ("to".into(), RawValue::Text("M2".into())),
                ("shape".into(), RawValue::Text("矩形暗涵".into())),
                ("length".into(), RawValue::Text("80".into())),
            ]),
        }],
    };

    let mut mapping = ImportMappingConfig {
        target_engine: ModelKind::Swmm,
        ..ImportMappingConfig::default()
    };
    mapping.fields.length_unit = Some(LengthUnit::Meters);
    let sem = build_semantic_layer(
        &raw,
        &mapping,
        &CrsDefinition::default(),
        &PipeCatalog::default(),
    );
    assert_eq!(sem.links.len(), 1);
    assert!(
        matches!(sem.links[0].shape.value, FieldValue::Invalid { .. }),
        "rectangular culvert without WxH must be Invalid, never coerced to Circular"
    );
    assert!(
        matches!(sem.links[0].section_spec.value, FieldValue::Invalid { .. }),
        "rectangular culvert without WxH must also mark section_spec Invalid"
    );
}

#[test]
fn p0_k_never_merges_cross_source_links_or_nodes_by_id_alone_and_respects_snap_tolerance() {
    let csv_loc = |rec: u64| SourceLocator::Csv {
        record_index: rec,
        line_start: rec + 1,
        line_end: rec + 1,
        column_name: None,
    };

    // 1. Two independent CAD sources with same link ID "P1" at different locations -> MUST NOT merge
    let raw_two_cad_links = RawLayer {
        entities: vec![
            RawEntity {
                raw_id: SourceEntityId::new("a-p1"),
                source: make_source_ref("dxf-a", "blake3:a", dxf_locator("WATER", "LINE", "1")),
                layer: Some("WATER".into()),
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
                    ("id".into(), RawValue::Text("P1".into())),
                    ("diameter".into(), RawValue::Text("内径300".into())),
                ]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("b-p1"),
                source: make_source_ref("dxf-b", "blake3:b", dxf_locator("WATER", "LINE", "2")),
                layer: Some("WATER".into()),
                geometry: RawGeometry::Line {
                    start: Point3D {
                        x: 500.0,
                        y: 500.0,
                        z: None,
                    },
                    end: Point3D {
                        x: 600.0,
                        y: 500.0,
                        z: None,
                    },
                },
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("P1".into())),
                    ("diameter".into(), RawValue::Text("内径400".into())),
                ]),
            },
        ],
    };
    let mapping = ImportMappingConfig {
        target_engine: ModelKind::Epanet,
        snap_tolerance_m: 0.2,
        layers: vec![
            LayerMappingRule {
                layer_name: "WATER".into(),
                role: LayerRole::WaterPipe,
                system_tag: Some("water".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "SEWER".into(),
                role: LayerRole::DrainageConduit,
                system_tag: Some("sewer".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "WATER_NODE".into(),
                role: LayerRole::NodePoint,
                system_tag: Some("water".into()),
                default_material: None,
            },
        ],
        ..ImportMappingConfig::default()
    };
    let crs = CrsDefinition::default();
    let catalog = PipeCatalog::default();

    let sem_dup = build_semantic_layer(&raw_two_cad_links, &mapping, &crs, &catalog);
    assert_eq!(
        sem_dup.links.len(),
        2,
        "two geometry links sharing ID P1 across sources must NOT be silently merged"
    );

    // 2. Geometry link P1 + tabular row P1 whose from/to nodes are far away or different system -> MUST NOT merge
    let raw_far_table = RawLayer {
        entities: vec![
            RawEntity {
                raw_id: SourceEntityId::new("n-j1"),
                source: make_source_ref("csv-n", "blake3:cn", csv_loc(1)),
                layer: Some("csv:nodes".into()),
                geometry: RawGeometry::TabularRow,
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("J1".into())),
                    ("x".into(), RawValue::Number(500.0)),
                    ("y".into(), RawValue::Number(500.0)),
                    ("invert".into(), RawValue::Number(10.0)),
                ]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("n-j2"),
                source: make_source_ref("csv-n", "blake3:cn", csv_loc(2)),
                layer: Some("csv:nodes".into()),
                geometry: RawGeometry::TabularRow,
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("J2".into())),
                    ("x".into(), RawValue::Number(600.0)),
                    ("y".into(), RawValue::Number(500.0)),
                    ("invert".into(), RawValue::Number(9.0)),
                ]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("cad-p1"),
                source: make_source_ref("dxf-a", "blake3:a", dxf_locator("WATER", "LINE", "10")),
                layer: Some("WATER".into()),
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
                attributes: BTreeMap::from([("id".into(), RawValue::Text("P1".into()))]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("csv-p1"),
                source: make_source_ref("csv-l", "blake3:cl", csv_loc(1)),
                layer: Some("csv:links".into()),
                geometry: RawGeometry::TabularRow,
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("P1".into())),
                    ("from".into(), RawValue::Text("J1".into())),
                    ("to".into(), RawValue::Text("J2".into())),
                    ("diameter".into(), RawValue::Text("内径300".into())),
                ]),
            },
        ],
    };
    let sem_far = build_semantic_layer(&raw_far_table, &mapping, &crs, &catalog);
    assert_eq!(
        sem_far.links.len(),
        2,
        "tabular link with spatially incompatible endpoints must NOT merge with CAD link"
    );

    // 3. Node Pass 1 strictly obeys snap_tol_m = 0.2 (0.5 m apart must NOT merge; 0.15 m apart merges)
    //    AND refuses merging across different systems or two non-tabular CAD sources.
    let raw_nodes = RawLayer {
        entities: vec![
            // J_FAR: CAD at (0,0), CSV at (0.5, 0) -> dist 0.5 > tol 0.2 -> MUST NOT merge
            RawEntity {
                raw_id: SourceEntityId::new("cad-jfar"),
                source: make_source_ref(
                    "dxf-a",
                    "blake3:a",
                    dxf_locator("WATER_NODE", "POINT", "1"),
                ),
                layer: Some("WATER_NODE".into()),
                geometry: RawGeometry::Point {
                    position: Point3D {
                        x: 0.0,
                        y: 0.0,
                        z: Some(10.0),
                    },
                },
                attributes: BTreeMap::from([("id".into(), RawValue::Text("J_FAR".into()))]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("csv-jfar"),
                source: make_source_ref("csv-a", "blake3:ca", csv_loc(1)),
                layer: Some("csv:nodes".into()),
                geometry: RawGeometry::TabularRow,
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("J_FAR".into())),
                    ("x".into(), RawValue::Number(0.5)),
                    ("y".into(), RawValue::Number(0.0)),
                    ("demand".into(), RawValue::Number(2.0)),
                ]),
            },
            // J_SYS: CAD (water) at (10,0), CSV (sewer) at (10,0) -> different systems -> MUST NOT merge
            RawEntity {
                raw_id: SourceEntityId::new("cad-jsys"),
                source: make_source_ref(
                    "dxf-a",
                    "blake3:a",
                    dxf_locator("WATER_NODE", "POINT", "2"),
                ),
                layer: Some("WATER_NODE".into()),
                geometry: RawGeometry::Point {
                    position: Point3D {
                        x: 10.0,
                        y: 0.0,
                        z: Some(10.0),
                    },
                },
                attributes: BTreeMap::from([("id".into(), RawValue::Text("J_SYS".into()))]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("csv-jsys"),
                source: make_source_ref("csv-a", "blake3:ca", csv_loc(2)),
                layer: Some("csv:nodes".into()),
                geometry: RawGeometry::TabularRow,
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("J_SYS".into())),
                    ("system".into(), RawValue::Text("sewer".into())),
                    ("x".into(), RawValue::Number(10.0)),
                    ("y".into(), RawValue::Number(0.0)),
                ]),
            },
            // J_OK: CAD at (20,0), CSV at (20.15, 0) -> dist 0.15 <= tol 0.2 -> MUST merge
            RawEntity {
                raw_id: SourceEntityId::new("cad-jok"),
                source: make_source_ref(
                    "dxf-a",
                    "blake3:a",
                    dxf_locator("WATER_NODE", "POINT", "3"),
                ),
                layer: Some("WATER_NODE".into()),
                geometry: RawGeometry::Point {
                    position: Point3D {
                        x: 20.0,
                        y: 0.0,
                        z: Some(10.0),
                    },
                },
                attributes: BTreeMap::from([("id".into(), RawValue::Text("J_OK".into()))]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("csv-jok"),
                source: make_source_ref("csv-a", "blake3:ca", csv_loc(3)),
                layer: Some("csv:nodes".into()),
                geometry: RawGeometry::TabularRow,
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("J_OK".into())),
                    ("x".into(), RawValue::Number(20.15)),
                    ("y".into(), RawValue::Number(0.0)),
                    ("demand".into(), RawValue::Number(3.5)),
                ]),
            },
        ],
    };
    let sem_nodes = build_semantic_layer(&raw_nodes, &mapping, &crs, &catalog);
    assert_eq!(
        sem_nodes
            .nodes
            .iter()
            .filter(|n| n.engine_id.as_str() == "J_FAR")
            .count(),
        2,
        "0.5 m separation must NOT merge when snap_tolerance_m = 0.2"
    );
    assert_eq!(
        sem_nodes
            .nodes
            .iter()
            .filter(|n| n.engine_id.as_str() == "J_SYS")
            .count(),
        2,
        "different systems must NOT merge even at identical coordinates"
    );
    let jok: Vec<_> = sem_nodes
        .nodes
        .iter()
        .filter(|n| n.engine_id.as_str() == "J_OK")
        .collect();
    assert_eq!(
        jok.len(),
        1,
        "tabular node within 0.2 m tolerance should enrich CAD node"
    );
    assert_eq!(jok[0].base_demand_lps.value.known(), Some(&3.5));
}

#[test]
fn p0_k_merge_requires_coordinates_tabular_evidence_and_unified_snap_tolerance() {
    let csv_loc = |rec: u64| SourceLocator::Csv {
        record_index: rec,
        line_start: rec + 1,
        line_end: rec + 1,
        column_name: None,
    };
    let mapping = ImportMappingConfig {
        target_engine: ModelKind::Epanet,
        snap_tolerance_m: 0.2,
        layers: vec![
            LayerMappingRule {
                layer_name: "WATER".into(),
                role: LayerRole::WaterPipe,
                system_tag: Some("water".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "WATER_NODE".into(),
                role: LayerRole::NodePoint,
                system_tag: Some("water".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "csv:nodes".into(),
                role: LayerRole::NodePoint,
                system_tag: Some("water".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "csv:links".into(),
                role: LayerRole::WaterPipe,
                system_tag: Some("water".into()),
                default_material: None,
            },
        ],
        ..ImportMappingConfig::default()
    };
    let crs = CrsDefinition::default();
    let catalog = PipeCatalog::default();

    // 1. Node with missing coordinates on one side must NOT merge with CAD node sharing ID.
    // 2. Two CAD nodes with same ID/coords from different sources must NOT merge (no tabular evidence).
    // 3. Auto-ID CAD node and named tabular node 0.15 m apart must merge with tol=0.2,
    //    and must NOT merge with tol=0.05 (no hard-coded 1e-3 m fallback).
    let raw_nodes = RawLayer {
        entities: vec![
            RawEntity {
                raw_id: SourceEntityId::new("cad-noc"),
                source: make_source_ref(
                    "dxf-a",
                    "blake3:a",
                    dxf_locator("WATER_NODE", "POINT", "1"),
                ),
                layer: Some("WATER_NODE".into()),
                geometry: RawGeometry::Point {
                    position: Point3D {
                        x: 0.0,
                        y: 0.0,
                        z: Some(10.0),
                    },
                },
                attributes: BTreeMap::from([("id".into(), RawValue::Text("J_NOC".into()))]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("csv-noc"),
                source: make_source_ref("csv-a", "blake3:ca", csv_loc(1)),
                layer: Some("csv:nodes".into()),
                geometry: RawGeometry::TabularRow,
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("J_NOC".into())),
                    ("invert".into(), RawValue::Number(5.0)),
                ]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("cad-a"),
                source: make_source_ref(
                    "dxf-a",
                    "blake3:a",
                    dxf_locator("WATER_NODE", "POINT", "2"),
                ),
                layer: Some("WATER_NODE".into()),
                geometry: RawGeometry::Point {
                    position: Point3D {
                        x: 10.0,
                        y: 10.0,
                        z: Some(10.0),
                    },
                },
                attributes: BTreeMap::from([("id".into(), RawValue::Text("J_CAD".into()))]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("cad-b"),
                source: make_source_ref(
                    "dxf-b",
                    "blake3:b",
                    dxf_locator("WATER_NODE", "POINT", "3"),
                ),
                layer: Some("WATER_NODE".into()),
                geometry: RawGeometry::Point {
                    position: Point3D {
                        x: 10.0,
                        y: 10.0,
                        z: Some(10.0),
                    },
                },
                attributes: BTreeMap::from([("id".into(), RawValue::Text("J_CAD".into()))]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("cad-auto"),
                source: make_source_ref(
                    "dxf-a",
                    "blake3:a",
                    dxf_locator("WATER_NODE", "POINT", "4"),
                ),
                layer: Some("WATER_NODE".into()),
                geometry: RawGeometry::Point {
                    position: Point3D {
                        x: 20.0,
                        y: 0.0,
                        z: Some(10.0),
                    },
                },
                attributes: BTreeMap::new(),
            },
            RawEntity {
                raw_id: SourceEntityId::new("csv-near"),
                source: make_source_ref("csv-a", "blake3:ca", csv_loc(2)),
                layer: Some("csv:nodes".into()),
                geometry: RawGeometry::TabularRow,
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("J_NEAR".into())),
                    ("x".into(), RawValue::Number(20.15)),
                    ("y".into(), RawValue::Number(0.0)),
                    ("demand".into(), RawValue::Number(4.0)),
                ]),
            },
        ],
    };
    let sem_nodes = build_semantic_layer(&raw_nodes, &mapping, &crs, &catalog);
    assert_eq!(
        sem_nodes
            .nodes
            .iter()
            .filter(|n| n.engine_id.as_str() == "J_NOC")
            .count(),
        2,
        "tabular node missing x/y has no coordinate evidence and must not merge"
    );
    assert_eq!(
        sem_nodes
            .nodes
            .iter()
            .filter(|n| n.engine_id.as_str() == "J_CAD")
            .count(),
        2,
        "two non-tabular CAD nodes must not merge by ID/coords alone"
    );
    assert_eq!(
        sem_nodes
            .nodes
            .iter()
            .filter(|n| n.engine_id.as_str() == "J_NEAR")
            .count(),
        1,
        "auto CAD node within 0.2 m should merge into named tabular node"
    );
    assert!(
        sem_nodes.nodes.iter().all(|n| n.engine_id.as_str() != "N1"),
        "merged auto node N1 should be absorbed into J_NEAR"
    );

    let mut tight_mapping = mapping.clone();
    tight_mapping.snap_tolerance_m = 0.05;
    let sem_tight = build_semantic_layer(&raw_nodes, &tight_mapping, &crs, &catalog);
    assert_eq!(
        sem_tight
            .nodes
            .iter()
            .filter(|n| n.engine_id.as_str() == "J_NEAR")
            .count(),
        1,
        "J_NEAR must remain as named node"
    );
    assert_eq!(
        sem_tight
            .nodes
            .iter()
            .filter(|n| n.engine_id.as_str() == "N1")
            .count(),
        1,
        "0.15 m separation must not merge when configured tolerance is 0.05 m"
    );

    // 4. Link pass 2 must obey configured tolerance (0.15 m merge at 0.2, not at 0.05).
    // 5. Link pass 1 must reject unresolved from/to hints instead of merging by ID alone.
    let raw_links = RawLayer {
        entities: vec![
            RawEntity {
                raw_id: SourceEntityId::new("csv-j1"),
                source: make_source_ref("csv-a", "blake3:ca", csv_loc(10)),
                layer: Some("csv:nodes".into()),
                geometry: RawGeometry::TabularRow,
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("J1".into())),
                    ("x".into(), RawValue::Number(0.15)),
                    ("y".into(), RawValue::Number(0.0)),
                ]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("csv-j2"),
                source: make_source_ref("csv-a", "blake3:ca", csv_loc(11)),
                layer: Some("csv:nodes".into()),
                geometry: RawGeometry::TabularRow,
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("J2".into())),
                    ("x".into(), RawValue::Number(100.15)),
                    ("y".into(), RawValue::Number(0.0)),
                ]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("cad-ptol"),
                source: make_source_ref("dxf-a", "blake3:a", dxf_locator("WATER", "LINE", "20")),
                layer: Some("WATER".into()),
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
                attributes: BTreeMap::from([("id".into(), RawValue::Text("P_TOL".into()))]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("csv-ptol"),
                source: make_source_ref("csv-a", "blake3:ca", csv_loc(12)),
                layer: Some("csv:links".into()),
                geometry: RawGeometry::TabularRow,
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("P_TOL_ROW".into())),
                    ("from".into(), RawValue::Text("J1".into())),
                    ("to".into(), RawValue::Text("J2".into())),
                    ("diameter".into(), RawValue::Text("内径300".into())),
                ]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("cad-unres"),
                source: make_source_ref("dxf-a", "blake3:a", dxf_locator("WATER", "LINE", "21")),
                layer: Some("WATER".into()),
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
                attributes: BTreeMap::from([("id".into(), RawValue::Text("P_UNRES".into()))]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("csv-unres"),
                source: make_source_ref("csv-a", "blake3:ca", csv_loc(13)),
                layer: Some("csv:links".into()),
                geometry: RawGeometry::TabularRow,
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("P_UNRES".into())),
                    ("from".into(), RawValue::Text("GHOST_A".into())),
                    ("to".into(), RawValue::Text("GHOST_B".into())),
                ]),
            },
        ],
    };
    let sem_links = build_semantic_layer(&raw_links, &mapping, &crs, &catalog);
    assert_eq!(
        sem_links
            .links
            .iter()
            .filter(|l| l.engine_id.as_str() == "P_TOL")
            .count(),
        1,
        "CAD link and tabular row endpoints 0.15 m away must merge at tol=0.2"
    );
    assert!(
        sem_links
            .links
            .iter()
            .all(|l| l.engine_id.as_str() != "P_TOL_ROW"),
        "merged tabular link row should be absorbed into geometry link"
    );
    assert_eq!(
        sem_links
            .links
            .iter()
            .filter(|l| l.engine_id.as_str() == "P_UNRES")
            .count(),
        2,
        "unresolved from/to hints must keep both links instead of merging by ID alone"
    );
    let sem_links_tight = build_semantic_layer(&raw_links, &tight_mapping, &crs, &catalog);
    assert_eq!(
        sem_links_tight
            .links
            .iter()
            .filter(|l| l.engine_id.as_str() == "P_TOL")
            .count(),
        1
    );
    assert_eq!(
        sem_links_tight
            .links
            .iter()
            .filter(|l| l.engine_id.as_str() == "P_TOL_ROW")
            .count(),
        1,
        "0.15 m endpoint offset must not merge when tolerance is 0.05 m"
    );
}

#[test]
fn p0_n_cross_source_merge_preserves_invalid_and_conflict_fields() {
    let csv_loc = |rec: u64| SourceLocator::Csv {
        record_index: rec,
        line_start: rec + 1,
        line_end: rec + 1,
        column_name: None,
    };
    let mapping = ImportMappingConfig {
        target_engine: ModelKind::Epanet,
        snap_tolerance_m: 0.2,
        layers: vec![
            LayerMappingRule {
                layer_name: "WATER".into(),
                role: LayerRole::WaterPipe,
                system_tag: Some("water".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "WATER_NODE".into(),
                role: LayerRole::NodePoint,
                system_tag: Some("water".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "csv:nodes".into(),
                role: LayerRole::NodePoint,
                system_tag: Some("water".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "csv:links".into(),
                role: LayerRole::WaterPipe,
                system_tag: Some("water".into()),
                default_material: None,
            },
        ],
        ..ImportMappingConfig::default()
    };
    let raw = RawLayer {
        entities: vec![
            RawEntity {
                raw_id: SourceEntityId::new("cad-j1"),
                source: make_source_ref(
                    "dxf-a",
                    "blake3:a",
                    dxf_locator("WATER_NODE", "POINT", "1"),
                ),
                layer: Some("WATER_NODE".into()),
                geometry: RawGeometry::Point {
                    position: Point3D {
                        x: 0.0,
                        y: 0.0,
                        z: Some(10.0),
                    },
                },
                attributes: BTreeMap::from([("id".into(), RawValue::Text("J1".into()))]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("cad-j2"),
                source: make_source_ref(
                    "dxf-a",
                    "blake3:a",
                    dxf_locator("WATER_NODE", "POINT", "2"),
                ),
                layer: Some("WATER_NODE".into()),
                geometry: RawGeometry::Point {
                    position: Point3D {
                        x: 100.0,
                        y: 0.0,
                        z: Some(9.0),
                    },
                },
                attributes: BTreeMap::from([("id".into(), RawValue::Text("J2".into()))]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("csv-j1"),
                source: make_source_ref("csv-a", "blake3:ca", csv_loc(1)),
                layer: Some("csv:nodes".into()),
                geometry: RawGeometry::TabularRow,
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("J1".into())),
                    ("x".into(), RawValue::Number(0.0)),
                    ("y".into(), RawValue::Number(0.0)),
                    (
                        "invert".into(),
                        RawValue::Formula {
                            expression: "=A2+1".into(),
                            cached_text: None,
                        },
                    ),
                ]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("csv-j2"),
                source: make_source_ref("csv-a", "blake3:ca", csv_loc(2)),
                layer: Some("csv:nodes".into()),
                geometry: RawGeometry::TabularRow,
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("J2".into())),
                    ("x".into(), RawValue::Number(100.0)),
                    ("y".into(), RawValue::Number(0.0)),
                ]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("cad-p1"),
                source: make_source_ref("dxf-a", "blake3:a", dxf_locator("WATER", "LINE", "10")),
                layer: Some("WATER".into()),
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
                    ("id".into(), RawValue::Text("P1".into())),
                    ("diameter".into(), RawValue::Text("内径300".into())),
                    ("roughness".into(), RawValue::Number(0.013)),
                    ("length".into(), RawValue::Number(100.0)),
                ]),
            },
            RawEntity {
                raw_id: SourceEntityId::new("csv-p1"),
                source: make_source_ref("csv-a", "blake3:ca", csv_loc(3)),
                layer: Some("csv:links".into()),
                geometry: RawGeometry::TabularRow,
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("P1".into())),
                    ("from".into(), RawValue::Text("J1".into())),
                    ("to".into(), RawValue::Text("J2".into())),
                    ("diameter".into(), RawValue::Text("内径400".into())),
                    (
                        "roughness".into(),
                        RawValue::Formula {
                            expression: "=0.013".into(),
                            cached_text: Some("0.013".into()),
                        },
                    ),
                    ("length".into(), RawValue::Text("abc".into())),
                ]),
            },
        ],
    };
    let sem = build_semantic_layer(
        &raw,
        &mapping,
        &CrsDefinition::default(),
        &PipeCatalog::default(),
    );
    assert_eq!(sem.nodes.len(), 2, "nodes should merge pairwise");
    let j1 = sem
        .nodes
        .iter()
        .find(|n| n.engine_id.as_str() == "J1")
        .unwrap();
    assert!(
        matches!(j1.invert_or_elevation_m.value, FieldValue::Invalid { .. }),
        "Known CAD elevation + Excel formula invert must stay Invalid after merge, got {:?}",
        j1.invert_or_elevation_m.value
    );
    assert_eq!(sem.links.len(), 1, "CAD link + tabular row should merge");
    let link = &sem.links[0];
    assert!(
        matches!(link.roughness.value, FieldValue::Invalid { .. }),
        "Known roughness + formula roughness must stay Invalid, got {:?}",
        link.roughness.value
    );
    assert!(
        matches!(link.declared_length_m.value, FieldValue::Invalid { .. }),
        "Known length + invalid text must stay Invalid, got {:?}",
        link.declared_length_m.value
    );
    match &link.diameter.value {
        FieldValue::Conflict { candidates } => {
            assert_eq!(
                candidates.len(),
                2,
                "two distinct diameters must be Conflict"
            );
        }
        other => panic!("expected diameter Conflict after merge, got {other:?}"),
    }
    assert_eq!(
        link.sources.len(),
        2,
        "merged link must keep dual provenance"
    );
    assert!(!link.roughness.confirmed);
}

#[test]
fn p0_p_semantic_expansion_budget_is_cumulative_and_fails_explicitly() {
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
    let crs = CrsDefinition::default();
    let catalog = PipeCatalog::default();

    let bulge_polyline = |raw_id: &str| RawEntity {
        raw_id: SourceEntityId::new(raw_id),
        source: make_source_ref("dxf-a", "blake3:a", dxf_locator("L", "LWPOLYLINE", raw_id)),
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
        attributes: BTreeMap::new(),
    };

    let steps = bulge_arc_steps(100.0, 1.0, MAX_CURVE_SAGITTA_M);
    assert!(
        steps > 64,
        "semicircle R=50 must need >64 segments, got {steps}"
    );
    let expected_vertices = steps + 1;

    let raw_one = RawLayer {
        entities: vec![bulge_polyline("p1")],
    };
    let mut too_small = SemanticExpansionBudget::new(expected_vertices - 1);
    let err =
        try_build_semantic_layer_with_budget(&raw_one, &mapping, &crs, &catalog, &mut too_small)
            .unwrap_err();
    assert_eq!(err.code(), "SEMANTIC_VERTEX_BUDGET_EXCEEDED");
    assert!(err.to_string().contains("SEMANTIC_VERTEX_BUDGET_EXCEEDED"));
    assert_eq!(
        too_small.used_vertices(),
        0,
        "failed charge must not partially consume budget"
    );

    let mut exact = SemanticExpansionBudget::new(expected_vertices);
    let layer =
        try_build_semantic_layer_with_budget(&raw_one, &mapping, &crs, &catalog, &mut exact)
            .unwrap();
    assert_eq!(layer.links.len(), 1);
    assert_eq!(layer.links[0].vertices_m.len(), expected_vertices);
    assert_eq!(exact.used_vertices(), expected_vertices);

    // Cumulative across multiple entities: two links each requiring expected_vertices.
    let raw_two = RawLayer {
        entities: vec![bulge_polyline("p1"), bulge_polyline("p2")],
    };
    let mut one_and_half = SemanticExpansionBudget::new(expected_vertices + expected_vertices / 2);
    let err2 =
        try_build_semantic_layer_with_budget(&raw_two, &mapping, &crs, &catalog, &mut one_and_half)
            .unwrap_err();
    assert_eq!(err2.code(), "SEMANTIC_VERTEX_BUDGET_EXCEEDED");
    assert_eq!(one_and_half.used_vertices(), expected_vertices);

    let mut enough = SemanticExpansionBudget::new(expected_vertices * 2);
    let layer_two =
        try_build_semantic_layer_with_budget(&raw_two, &mapping, &crs, &catalog, &mut enough)
            .unwrap();
    assert_eq!(layer_two.links.len(), 2);
    assert_eq!(enough.used_vertices(), expected_vertices * 2);

    // 70,000-vertex bulge polyline: old 64-step cap expansion would allocate ~5.5M vertices.
    // The default hard budget must fail before allocation and record an explicit diagnostic.
    let n = 70_000usize;
    let mut vertices = Vec::with_capacity(n);
    for i in 0..n {
        vertices.push(PolylineVertex {
            x: (i as f64) * 100.0,
            y: 0.0,
            z: None,
            bulge: if i + 1 < n { 1.0 } else { 0.0 },
        });
    }
    let huge_raw = RawLayer {
        entities: vec![RawEntity {
            raw_id: SourceEntityId::new("huge"),
            source: make_source_ref("dxf-a", "blake3:a", dxf_locator("L", "LWPOLYLINE", "huge")),
            layer: Some("L".into()),
            geometry: RawGeometry::Polyline {
                vertices,
                closed: false,
            },
            attributes: BTreeMap::new(),
        }],
    };
    let err_huge = try_build_semantic_layer(&huge_raw, &mapping, &crs, &catalog).unwrap_err();
    assert_eq!(err_huge.code(), "SEMANTIC_VERTEX_BUDGET_EXCEEDED");
    let legacy = build_semantic_layer(&huge_raw, &mapping, &crs, &catalog);
    assert!(
        legacy.links.is_empty(),
        "overflow must not return partial links"
    );
    assert_eq!(legacy.unsupported_entities.len(), 1);
    assert!(
        legacy.unsupported_entities[0]
            .2
            .contains("SEMANTIC_VERTEX_BUDGET_EXCEEDED"),
        "legacy infallible entry point must record explicit budget code, got {:?}",
        legacy.unsupported_entities[0].2
    );
}
