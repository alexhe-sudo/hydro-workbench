//! Phase 0D2 Host Parser & HWG1 Polyline Tests — ASCII DXF, OOXML XLSX, RFC-4180 CSV,
//! GeoJSON, Content-Addressed Source Snapshotting, Layer Summary, and HWG1 Sections 16/17.

use hydro_domain::catalog::PipeCatalog;
use hydro_domain::hydrograph::{
    CrsDefinition, ImportMappingConfig, LayerMappingRule, LayerRole, PolylineVertex, RawGeometry,
    RawLayer, RawValue, SourceKind, SourceLocator, SourceSnapshotMeta, build_and_analyze_topology,
    build_semantic_layer,
};
use hydro_domain::inp::InpDocument;
use hydro_domain::model::{HydroModel, ModelKind};
use hydro_host::import::{
    ImportSafetyBudget, encode_draft_geometry_hwg1, freeze_source_file, parse_source_to_raw,
    summarize_import_layers,
};
#[cfg(windows)]
use hydro_host::network_binary::{
    CachedGeometryPayload, decode_geometry_v1, encode_topology_graph_hwg1,
};
#[cfg(windows)]
use hydro_host::network_view::extract_network_geometry_from_doc;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

fn repo_root() -> PathBuf {
    fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap()
}

fn fixture_0d2(rel: &str) -> PathBuf {
    repo_root().join("fixtures").join("0d2").join(rel)
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hydro-0d2-parsers-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn dxf_parser_handles_line_lwpolyline_bulge_polyline_vertex_text_mtext_insert_attrib_and_unsupported()
 {
    let ws = TempDir::new("dxf");
    let budget = ImportSafetyBudget::default();

    let mut snap = freeze_source_file(
        ws.path(),
        "water-dxf",
        &fixture_0d2("water-network/water_pipes.dxf"),
        Some(&repo_root()),
        0,
        &budget,
    )
    .unwrap();
    assert_eq!(snap.meta.kind, SourceKind::Dxf);
    assert!(snap.blob_path.is_file());
    assert!(snap.meta.content_blake3.starts_with("blake3:"));

    let raw = parse_source_to_raw(&mut snap.meta, &snap.bytes, &budget).unwrap();
    // 1 INSERT + 1 expanded CIRCLE from RESERVOIR_SYM + 3 POINT + 1 LWPOLYLINE + 1 LINE + 1 POLYLINE + 1 TEXT + 1 MTEXT = 10
    assert_eq!(raw.entities.len(), 10);
    assert_eq!(snap.meta.entity_count, 10);
    assert_eq!(snap.meta.unsupported_count, 0);

    // BlockReference preserves ATTRIB ID=R1
    let insert_ent = raw
        .entities
        .iter()
        .find(|e| matches!(e.geometry, RawGeometry::BlockReference { .. }))
        .expect("expected INSERT BlockReference");
    match &insert_ent.geometry {
        RawGeometry::BlockReference {
            block_name,
            attributes,
            ..
        } => {
            assert_eq!(block_name, "RESERVOIR_SYM");
            assert_eq!(attributes.get("ID").map(String::as_str), Some("R1"));
        }
        _ => unreachable!(),
    }

    // Expanded block child records block_path = ["RESERVOIR_SYM"]
    let expanded_circle = raw
        .entities
        .iter()
        .find(|e| matches!(e.geometry, RawGeometry::Circle { .. }))
        .expect("expected expanded block CIRCLE");
    match &expanded_circle.source.locator {
        SourceLocator::Dxf { block_path, .. } => {
            assert_eq!(block_path, &vec!["RESERVOIR_SYM".to_owned()]);
        }
        other => panic!("expected Dxf locator, got {other:?}"),
    }

    // LWPOLYLINE preserves bulge (0.15) and elevation Z (12.0)
    let lwpoly = raw
        .entities
        .iter()
        .find(|e| {
            matches!(&e.source.locator, SourceLocator::Dxf { entity_type, .. } if entity_type == "LWPOLYLINE")
        })
        .unwrap();
    match &lwpoly.geometry {
        RawGeometry::Polyline { vertices, closed } => {
            assert!(!closed);
            assert_eq!(vertices.len(), 3);
            assert!((vertices[0].bulge - 0.15).abs() < 1e-9);
            assert_eq!(vertices[0].z, Some(12.0));
        }
        other => panic!("expected Polyline, got {other:?}"),
    }

    // MTEXT stripped control codes cleanly
    let mtext = raw
        .entities
        .iter()
        .find(|e| {
            matches!(&e.source.locator, SourceLocator::Dxf { entity_type, .. } if entity_type == "MTEXT")
        })
        .unwrap();
    match &mtext.geometry {
        RawGeometry::Text { content, .. } => {
            assert!(content.contains("DN250"));
            assert!(!content.contains("\\fSimSun"));
        }
        other => panic!("expected Text, got {other:?}"),
    }

    // Unsupported SPLINE/ELLIPSE in mixed.dxf are explicitly preserved (never dropped)
    let mut mixed_snap = freeze_source_file(
        ws.path(),
        "mixed-dxf",
        &fixture_0d2("mixed-layers/mixed.dxf"),
        Some(&repo_root()),
        0,
        &budget,
    )
    .unwrap();
    let mixed_raw = parse_source_to_raw(&mut mixed_snap.meta, &mixed_snap.bytes, &budget).unwrap();
    assert_eq!(mixed_snap.meta.unsupported_count, 2);
    assert!(mixed_raw.entities.iter().any(|e| matches!(
        &e.geometry,
        RawGeometry::Unsupported { raw_type, .. } if raw_type == "SPLINE"
    )));
}

#[test]
fn xlsx_parser_reads_multi_sheet_shared_strings_distinguishes_zero_vs_blank_and_preserves_formula()
{
    let ws = TempDir::new("xlsx");
    let budget = ImportSafetyBudget::default();

    let mut snap = freeze_source_file(
        ws.path(),
        "water-xlsx",
        &fixture_0d2("water-network/water_nodes.xlsx"),
        Some(&repo_root()),
        0,
        &budget,
    )
    .unwrap();
    assert_eq!(snap.meta.kind, SourceKind::Xlsx);

    let raw = parse_source_to_raw(&mut snap.meta, &snap.bytes, &budget).unwrap();
    assert_eq!(
        snap.meta.sheets,
        vec!["Nodes".to_owned(), "Meta".to_owned()]
    );
    let node_rows: Vec<_> = raw
        .entities
        .iter()
        .filter(|e| e.layer.as_deref() == Some("xlsx:Nodes"))
        .collect();
    assert_eq!(node_rows.len(), 4);

    // R1 has blank demand -> RawValue::Null; J3 has explicit 0 demand -> RawValue::Number(0.0)
    let r1 = node_rows
        .iter()
        .find(|e| e.attributes.get("id") == Some(&RawValue::Text("R1".into())))
        .unwrap();
    assert_eq!(r1.attributes.get("demand"), Some(&RawValue::Null));

    let j3 = node_rows
        .iter()
        .find(|e| e.attributes.get("id") == Some(&RawValue::Text("J3".into())))
        .unwrap();
    assert_eq!(j3.attributes.get("demand"), Some(&RawValue::Number(0.0)));

    // Formula cell workbook: NEVER executes formula, distinguishes 0 vs blank vs Formula
    let mut f_snap = freeze_source_file(
        ws.path(),
        "formula-xlsx",
        &fixture_0d2("malformed-input/formula_cell.xlsx"),
        Some(&repo_root()),
        0,
        &budget,
    )
    .unwrap();
    let f_raw = parse_source_to_raw(&mut f_snap.meta, &f_snap.bytes, &budget).unwrap();
    assert_eq!(f_raw.entities.len(), 3);
    assert_eq!(
        f_raw.entities[0].attributes.get("invert"),
        Some(&RawValue::Number(0.0))
    );
    assert_eq!(
        f_raw.entities[1].attributes.get("invert"),
        Some(&RawValue::Null)
    );
    assert!(matches!(
        f_raw.entities[2].attributes.get("invert"),
        Some(RawValue::Formula {
            expression,
            cached_text: None
        }) if expression == "SUM(B2:B3)"
    ));
}

#[test]
fn csv_parser_handles_bom_quotes_multiline_records_and_semicolon_tab_delimiters() {
    let ws = TempDir::new("csv");
    let budget = ImportSafetyBudget::default();

    // 1. Comma-delimited with UTF-8 BOM, quoted comma, escaped "", and embedded newline
    let mut snap = freeze_source_file(
        ws.path(),
        "water-csv",
        &fixture_0d2("water-network/water_pipes.csv"),
        Some(&repo_root()),
        0,
        &budget,
    )
    .unwrap();
    let raw = parse_source_to_raw(&mut snap.meta, &snap.bytes, &budget).unwrap();
    assert_eq!(snap.meta.encoding, "UTF-8-BOM");
    assert_eq!(raw.entities.len(), 3);
    assert_eq!(
        raw.entities[0].attributes.get("note"),
        Some(&RawValue::Text("主干管,含折点".into()))
    );
    // Record 2 spans physical lines 3..=4 because of embedded newline in quotes!
    match &raw.entities[1].source.locator {
        SourceLocator::Csv {
            record_index,
            line_start,
            line_end,
            ..
        } => {
            assert_eq!(*record_index, 2);
            assert_eq!(*line_start, 3);
            assert_eq!(*line_end, 4);
        }
        other => panic!("expected Csv locator, got {other:?}"),
    }
    let note2 = raw.entities[1].attributes.get("note").unwrap();
    assert!(
        matches!(note2, RawValue::Text(s) if s.contains("\"北线\"") && s.contains("第二行备注"))
    );

    // 2. Semicolon-delimited CSV
    let mut semi = freeze_source_file(
        ws.path(),
        "dia-csv",
        &fixture_0d2("diameter-conflict/diameters.csv"),
        Some(&repo_root()),
        0,
        &budget,
    )
    .unwrap();
    let semi_raw = parse_source_to_raw(&mut semi.meta, &semi.bytes, &budget).unwrap();
    assert_eq!(semi_raw.entities.len(), 8);
    assert_eq!(
        semi_raw.entities[7].attributes.get("diameter"),
        Some(&RawValue::Null)
    );

    // 3. Tab-delimited CSV distinguishing explicit "0" vs blank cell
    let mut tsv = freeze_source_file(
        ws.path(),
        "elev-csv",
        &fixture_0d2("elevation-offsets/drainage_offsets.csv"),
        Some(&repo_root()),
        0,
        &budget,
    )
    .unwrap();
    let tsv_raw = parse_source_to_raw(&mut tsv.meta, &tsv.bytes, &budget).unwrap();
    assert_eq!(tsv_raw.entities.len(), 4);
    assert_eq!(
        tsv_raw.entities[0].attributes.get("invert"),
        Some(&RawValue::Text("0".into()))
    );
    assert_eq!(
        tsv_raw.entities[1].attributes.get("invert"),
        Some(&RawValue::Null)
    );
}

#[test]
fn geojson_parser_handles_point_linestring_multilinestring_json_pointer_and_unsupported_polygon() {
    let ws = TempDir::new("geojson");
    let budget = ImportSafetyBudget::default();

    let mut snap = freeze_source_file(
        ws.path(),
        "drain-gj",
        &fixture_0d2("drainage-network/drainage_extra.geojson"),
        Some(&repo_root()),
        0,
        &budget,
    )
    .unwrap();
    assert_eq!(snap.meta.kind, SourceKind::GeoJson);

    let raw = parse_source_to_raw(&mut snap.meta, &snap.bytes, &budget).unwrap();
    // 1 Point + 1 LineString + 2 MultiLineString parts + 1 Unsupported Polygon = 5
    assert_eq!(raw.entities.len(), 5);
    assert_eq!(snap.meta.unsupported_count, 1);

    // MultiLineString records sub_geometry_index 0 & 1 and RFC 6901 pointer /features/2/geometry
    let multi_parts: Vec<_> = raw
        .entities
        .iter()
        .filter(|e| {
            matches!(
                &e.source.locator,
                SourceLocator::GeoJson { feature_id: Some(fid), .. } if fid == "C_MULTI"
            )
        })
        .collect();
    assert_eq!(multi_parts.len(), 2);
    match &multi_parts[1].source.locator {
        SourceLocator::GeoJson {
            feature_index,
            json_pointer,
            sub_geometry_index,
            ..
        } => {
            assert_eq!(*feature_index, 2);
            assert_eq!(json_pointer, "/features/2/geometry");
            assert_eq!(*sub_geometry_index, Some(1));
        }
        _ => unreachable!(),
    }

    // Layer summary suggests expected roles and returns sorted attribute columns
    let (layers, cols) = summarize_import_layers(&raw);
    assert!(
        layers
            .iter()
            .any(|l| l.layer_name == "SEWER_CONDUIT"
                && l.suggested_role == LayerRole::DrainageConduit)
    );
    assert!(cols.contains(&"diameter".to_owned()));
    assert!(cols.contains(&"invert".to_owned()));
}

#[cfg(windows)]
#[test]
fn hwg1_polyline_extension_roundtrips_sections_16_17_and_keeps_15_section_compat() {
    let ws = TempDir::new("hwg1-poly");
    let budget = ImportSafetyBudget::default();

    // 1. Parse water DXF + XLSX into TopologyGraph with polyline intermediate vertices
    let mut dxf_snap = freeze_source_file(
        ws.path(),
        "w-dxf",
        &fixture_0d2("water-network/water_pipes.dxf"),
        Some(&repo_root()),
        0,
        &budget,
    )
    .unwrap();
    let dxf_raw = parse_source_to_raw(&mut dxf_snap.meta, &dxf_snap.bytes, &budget).unwrap();
    let mut combined = RawLayer::default();
    combined.entities.extend(dxf_raw.entities);

    let mapping = ImportMappingConfig {
        target_engine: ModelKind::Epanet,
        layers: vec![
            LayerMappingRule {
                layer_name: "WATER_SOURCE".into(),
                role: LayerRole::ReservoirOrSource,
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
                layer_name: "WATER_PIPE".into(),
                role: LayerRole::WaterPipe,
                system_tag: Some("water".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "WATER_LABEL".into(),
                role: LayerRole::LabelText,
                system_tag: Some("water".into()),
                default_material: None,
            },
        ],
        ..ImportMappingConfig::default()
    };
    let crs = CrsDefinition::default();
    let sem = build_semantic_layer(&combined, &mapping, &crs, &PipeCatalog::default());
    let graph = build_and_analyze_topology(&sem, &mapping, &crs);

    let wire = encode_topology_graph_hwg1("sess-42", 3, &graph, &crs).unwrap();
    let wire_via_preview = encode_draft_geometry_hwg1("sess-42", 3, &graph, &crs).unwrap();
    assert_eq!(wire, wire_via_preview);

    let decoded = decode_geometry_v1(&wire).unwrap();
    assert_eq!(decoded.meta.scenario_id, "import-draft:sess-42:r3");
    assert_eq!(decoded.meta.project_id, "import-draft");
    let offsets = decoded
        .link_vertex_offsets
        .as_ref()
        .expect("polyline draft must emit SEC_LINK_VERTEX_OFFSETS (16)");
    let verts = decoded
        .link_vertex_xy
        .as_ref()
        .expect("polyline draft must emit SEC_LINK_VERTEX_XY (17)");
    assert_eq!(offsets.len(), decoded.meta.link_count as usize + 1);
    // P0-L: LWPOLYLINE carries non-zero bulge (0.15) which is discretized into curved arc vertices,
    // plus POLYLINE intermediate vertex -> strictly more than the 2 straight-chord vertices!
    assert!(
        verts.len() >= 10,
        "bulge=0.15 arc discretization must emit curved intermediate vertices, got {}",
        verts.len()
    );

    // 2. INP with [VERTICES] emits 17 sections; INP without [VERTICES] emits strictly 15 sections!
    let straight_inp = "[OPTIONS]\nUNITS LPS\n[JUNCTIONS]\nJ1 10 2\n[RESERVOIRS]\nR1 50\n[PIPES]\nP1 R1 J1 100 200 130\n[COORDINATES]\nR1 0 0\nJ1 100 0\n[END]\n";
    let doc_straight = InpDocument::parse(straight_inp).unwrap();
    let model_straight = HydroModel::from_document(&doc_straight).unwrap();
    let ext_straight = extract_network_geometry_from_doc(&doc_straight, &model_straight);
    let payload_straight =
        CachedGeometryPayload::from_extracted("h-straight", &ext_straight).unwrap();
    assert_eq!(
        payload_straight.sections.len(),
        15,
        "straight network with no intermediate vertices must stay 15-section HWG1"
    );
    let wire_straight = payload_straight
        .assemble_wire("p", "s", "base", "h-straight")
        .unwrap();
    let dec_straight = decode_geometry_v1(&wire_straight).unwrap();
    assert!(dec_straight.link_vertex_offsets.is_none());
    assert!(dec_straight.link_vertex_xy.is_none());

    let bent_inp = "[OPTIONS]\nUNITS LPS\n[JUNCTIONS]\nJ1 10 2\n[RESERVOIRS]\nR1 50\n[PIPES]\nP1 R1 J1 110 200 130\n[COORDINATES]\nR1 0 0\nJ1 100 0\n[VERTICES]\nP1 50 20\n[END]\n";
    let doc_bent = InpDocument::parse(bent_inp).unwrap();
    let model_bent = HydroModel::from_document(&doc_bent).unwrap();
    let ext_bent = extract_network_geometry_from_doc(&doc_bent, &model_bent);
    let payload_bent = CachedGeometryPayload::from_extracted("h-bent", &ext_bent).unwrap();
    assert_eq!(payload_bent.sections.len(), 17);
    let wire_bent = payload_bent
        .assemble_wire("p", "s", "base", "h-bent")
        .unwrap();
    let dec_bent = decode_geometry_v1(&wire_bent).unwrap();
    assert_eq!(dec_bent.link_vertex_offsets, Some(vec![0, 1]));
    assert_eq!(dec_bent.link_vertex_xy.as_ref().unwrap().len(), 1);
}

#[test]
fn p0_l_nested_non_uniform_and_mirrored_block_curves_keep_sagitta_and_true_length() {
    let dxf = r#"0
SECTION
2
BLOCKS
0
BLOCK
8
0
2
INNER
10
0.0
20
0.0
30
0.0
0
LWPOLYLINE
8
0
90
2
70
0
10
0.0
20
0.0
42
1.0
10
100.0
20
0.0
0
ARC
8
0
10
0.0
20
0.0
30
0.0
40
50.0
50
0.0
51
180.0
0
ENDBLK
0
BLOCK
8
0
2
OUTER
10
0.0
20
0.0
30
0.0
0
INSERT
8
0
2
INNER
10
0.0
20
0.0
30
0.0
41
2.0
42
1.0
43
1.0
50
0.0
0
ENDBLK
0
ENDSEC
0
SECTION
2
ENTITIES
0
INSERT
8
0
2
OUTER
10
0.0
20
0.0
30
0.0
41
1.0
42
-1.0
43
1.0
50
0.0
0
ENDSEC
0
EOF
"#;
    let budget = ImportSafetyBudget::default();
    let mut meta = SourceSnapshotMeta {
        source_id: "dxf-affine".into(),
        filename: "nested_affine.dxf".into(),
        kind: SourceKind::Dxf,
        content_blake3: "blake3:affine".into(),
        byte_size: dxf.len() as u64,
        encoding: "UTF-8".into(),
        parser_version: "test".into(),
        sheets: Vec::new(),
        entity_count: 0,
        unsupported_count: 0,
        warnings: Vec::new(),
    };
    let raw = parse_source_to_raw(&mut meta, dxf.as_bytes(), &budget).unwrap();
    let polylines: Vec<&Vec<PolylineVertex>> = raw
        .entities
        .iter()
        .filter_map(|ent| match &ent.geometry {
            RawGeometry::Polyline { vertices, closed } => {
                assert!(!*closed, "pre-discretized block curve must stay open");
                Some(vertices)
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        polylines.len(),
        2,
        "nested block must emit discretized LWPOLYLINE and ARC polylines"
    );
    // Combined transform = diag(2, -1): local semicircle R=50 -> world semi-ellipse a=100, b=50.
    let expected_half_ellipse = 242.21120551368486_f64;
    for (verts, local_center_x) in [
        (
            *polylines.iter().find(|v| v[0].x.abs() < 1e-6).unwrap(),
            50.0_f64,
        ),
        (
            *polylines
                .iter()
                .find(|v| (v[0].x - 100.0).abs() < 1e-6)
                .unwrap(),
            0.0_f64,
        ),
    ] {
        assert!(
            verts.len() >= 112,
            "post-transform sagitta <= 0.01 m requires >=112 segments, got {}",
            verts.len()
        );
        assert!(
            verts.iter().all(|v| v.bulge.abs() < 1e-12),
            "pre-discretized vertices must have bulge cleared after affine mapping"
        );
        let len: f64 = verts
            .windows(2)
            .map(|w| (w[1].x - w[0].x).hypot(w[1].y - w[0].y))
            .sum();
        assert!(
            (len - expected_half_ellipse).abs() < 0.05,
            "semi-ellipse length expected {expected_half_ellipse:.4}, got {len:.4}"
        );
        for w in verts.windows(2) {
            // Invert diag(2, -1) to recover local circle points, then map the arc midpoint back.
            let a = (w[0].x / 2.0, -w[0].y);
            let b = (w[1].x / 2.0, -w[1].y);
            let ax = a.0 - local_center_x;
            let bx = b.0 - local_center_x;
            let la = ax.hypot(a.1);
            let lb = bx.hypot(b.1);
            assert!((la - 50.0).abs() < 1e-6 && (lb - 50.0).abs() < 1e-6);
            let mx = ax / la + bx / lb;
            let my = a.1 / la + b.1 / lb;
            let lm = mx.hypot(my);
            let curve_local = (local_center_x + 50.0 * mx / lm, 50.0 * my / lm);
            let curve_world = (2.0 * curve_local.0, -curve_local.1);
            let chord_mid = (0.5 * (w[0].x + w[1].x), 0.5 * (w[0].y + w[1].y));
            let sagitta = (curve_world.0 - chord_mid.0).hypot(curve_world.1 - chord_mid.1);
            assert!(
                sagitta <= 0.01 + 1e-6,
                "post-transform sagitta {sagitta:.6} m exceeds 0.01 m"
            );
        }
    }
}

#[test]
fn p0_l_nested_mirror_pair_arc_uses_effective_matrix_rotation() {
    let dxf = r#"0
SECTION
2
BLOCKS
0
BLOCK
8
0
2
A
10
0.0
20
0.0
30
0.0
0
ARC
8
0
10
0.0
20
0.0
30
0.0
40
10.0
50
0.0
51
90.0
0
ENDBLK
0
BLOCK
8
0
2
B
10
0.0
20
0.0
30
0.0
0
INSERT
8
0
2
A
10
0.0
20
0.0
30
0.0
41
1.0
42
-1.0
43
1.0
50
30.0
0
ENDBLK
0
ENDSEC
0
SECTION
2
ENTITIES
0
INSERT
8
0
2
B
10
0.0
20
0.0
30
0.0
41
1.0
42
-1.0
43
1.0
50
10.0
0
ENDSEC
0
EOF
"#;
    let budget = ImportSafetyBudget::default();
    let mut meta = SourceSnapshotMeta {
        source_id: "dxf-mirror".into(),
        filename: "mirror_pair.dxf".into(),
        kind: SourceKind::Dxf,
        content_blake3: "blake3:mirror".into(),
        byte_size: dxf.len() as u64,
        encoding: "UTF-8".into(),
        parser_version: "test".into(),
        sheets: Vec::new(),
        entity_count: 0,
        unsupported_count: 0,
        warnings: Vec::new(),
    };
    let raw = parse_source_to_raw(&mut meta, dxf.as_bytes(), &budget).unwrap();
    let arc = raw
        .entities
        .iter()
        .find_map(|ent| match &ent.geometry {
            RawGeometry::Arc {
                center,
                radius,
                start_angle_deg,
                end_angle_deg,
            } => Some((*center, *radius, *start_angle_deg, *end_angle_deg)),
            _ => None,
        })
        .expect("double mirror combined is a rotation, ARC must stay an ARC");
    assert!(arc.0.x.abs() < 1e-9 && arc.0.y.abs() < 1e-9);
    assert!((arc.1 - 10.0).abs() < 1e-9);
    // R(10)M * R(30)M = R(10 - 30) = R(-20), not the naive sum 10 + 30 = 40.
    assert!(
        (arc.2 - (-20.0)).abs() < 1e-6 && (arc.3 - 70.0).abs() < 1e-6,
        "effective rotation must be derived from matrix, got start={} end={}",
        arc.2,
        arc.3
    );
}
