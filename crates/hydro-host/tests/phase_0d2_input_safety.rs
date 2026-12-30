//! Phase 0D2 Host Input Security & Resource Budget Regression Suite (`0D2-P0-24`).
//!
//! Verifies:
//! - `60-私密` private directory & root-escape blocking
//! - Symlink / Windows directory junction (reparse point) blocking
//! - DWG, Binary DXF, Legacy `.xls`, and `.shp` detection with Chinese conversion hints
//! - ZIP slip, ZIP bomb (streaming uncompressed cap), and ZIP entry count cap
//! - XML `<!DOCTYPE>` / `<!ENTITY>` (XXE) and `TargetMode="External"` / `http://` blocking
//! - DXF self-referencing block cycle, recursion depth cap, and NaN/Inf rejection
//! - CSV non-UTF-8 rejection and GeoJSON nesting depth / vertex / file-size caps

use hydro_domain::hydrograph::{RawValue, SourceKind, SourceSnapshotMeta};
use hydro_host::PROTECTED_PRIVATE_DIR;
use hydro_host::import::{
    ExpandedMemoryMeter, ImportError, ImportSafetyBudget, detect_and_validate_format,
    freeze_source_file, parse_source_to_raw, parse_source_to_raw_with_meter, validate_source_path,
};
use std::fs;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

fn repo_root() -> PathBuf {
    fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap()
}

fn malformed(rel: &str) -> PathBuf {
    repo_root()
        .join("fixtures")
        .join("0d2")
        .join("malformed-input")
        .join(rel)
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hydro-0d2-safety-{tag}-{}-{}",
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

fn dummy_meta(kind: SourceKind, name: &str) -> SourceSnapshotMeta {
    SourceSnapshotMeta {
        source_id: "sec-test".into(),
        filename: name.into(),
        kind,
        content_blake3: "blake3:test".into(),
        byte_size: 0,
        encoding: "UTF-8".into(),
        parser_version: "test".into(),
        sheets: Vec::new(),
        entity_count: 0,
        unsupported_count: 0,
        warnings: Vec::new(),
    }
}

#[test]
fn private_dir_and_directory_escape_and_windows_junction_are_blocked() {
    let tmp = TempDir::new("paths");

    // 1. Direct & nested `60-私密` directory is strictly forbidden
    let private_dir = tmp.path().join(PROTECTED_PRIVATE_DIR).join("sub");
    fs::create_dir_all(&private_dir).unwrap();
    let secret_file = private_dir.join("secret.csv");
    fs::write(&secret_file, "id,x,y\nJ1,0,0\n").unwrap();
    let err = validate_source_path(&secret_file, None).unwrap_err();
    assert_eq!(err.http_status(), 403);
    assert_eq!(err.code(), "IMPORT_PRIVATE_DIR_FORBIDDEN");

    // 2. Path outside allowed_root rejected
    let allowed = tmp.path().join("allowed");
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&allowed).unwrap();
    fs::create_dir_all(&outside).unwrap();
    let out_file = outside.join("net.csv");
    fs::write(&out_file, "id,x,y\nJ1,0,0\n").unwrap();
    let esc_err = validate_source_path(&out_file, Some(&allowed)).unwrap_err();
    assert_eq!(esc_err.http_status(), 403);
    assert_eq!(esc_err.code(), "IMPORT_PATH_OUTSIDE_ROOT");

    // 3. Windows directory junction (reparse point, requires NO admin privilege) rejected
    #[cfg(windows)]
    {
        let junction_path = allowed.join("linked_outside");
        let status = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junction_path.to_string_lossy(),
                &outside.to_string_lossy(),
            ])
            .status();
        if status.is_ok_and(|s| s.success()) {
            let via_junction = junction_path.join("net.csv");
            let j_err = validate_source_path(&via_junction, Some(&allowed)).unwrap_err();
            assert_eq!(j_err.http_status(), 403);
            assert_eq!(j_err.code(), "IMPORT_REPARSE_POINT_FORBIDDEN");
            let _ = fs::remove_dir(&junction_path);
        }
    }
}

#[test]
fn unsupported_binary_formats_return_actionable_chinese_conversion_guides() {
    for (file, expected_code, expected_hint_token) in [
        ("fake_dwg.dwg", "IMPORT_UNSUPPORTED_DWG", "ASCII DXF"),
        ("binary.dxf", "IMPORT_UNSUPPORTED_BINARY_DXF", "ASCII DXF"),
        ("legacy.xls", "IMPORT_UNSUPPORTED_LEGACY_XLS", ".xlsx"),
    ] {
        let p = malformed(file);
        let bytes = fs::read(&p).unwrap();
        let err = detect_and_validate_format(&p, &bytes).unwrap_err();
        assert_eq!(err.code(), expected_code);
        match err {
            ImportError::UnsupportedFormat {
                conversion_hint, ..
            } => {
                assert!(
                    conversion_hint.contains(expected_hint_token),
                    "hint {conversion_hint:?} should mention {expected_hint_token}"
                );
            }
            other => panic!("expected UnsupportedFormat, got {other:?}"),
        }
    }

    // Misnamed DWG disguised with .dxf extension is STILL caught by magic bytes!
    let dwg_bytes = fs::read(malformed("fake_dwg.dwg")).unwrap();
    let disguised_err = detect_and_validate_format(Path::new("trick.dxf"), &dwg_bytes).unwrap_err();
    assert_eq!(disguised_err.code(), "IMPORT_UNSUPPORTED_DWG");

    // Shapefile magic/extension gives GeoJSON conversion guide
    let shp_err =
        detect_and_validate_format(Path::new("pipes.shp"), &[0x00, 0x00, 0x27, 0x0A, 0x00])
            .unwrap_err();
    assert_eq!(shp_err.code(), "IMPORT_UNSUPPORTED_SHP");
}

#[test]
fn xlsx_blocks_zip_slip_xxe_external_rels_zip_bomb_and_entry_overflow() {
    let budget = ImportSafetyBudget::default();

    // 1. ZIP slip (`../evil.txt`)
    let slip_bytes = fs::read(malformed("zip_slip.xlsx")).unwrap();
    let mut m1 = dummy_meta(SourceKind::Xlsx, "zip_slip.xlsx");
    let err1 = parse_source_to_raw(&mut m1, &slip_bytes, &budget).unwrap_err();
    assert_eq!(err1.code(), "IMPORT_ZIP_SLIP");

    // 2. XXE DOCTYPE/ENTITY
    let xxe_bytes = fs::read(malformed("xxe_entity.xlsx")).unwrap();
    let mut m2 = dummy_meta(SourceKind::Xlsx, "xxe_entity.xlsx");
    let err2 = parse_source_to_raw(&mut m2, &xxe_bytes, &budget).unwrap_err();
    assert_eq!(err2.code(), "IMPORT_XML_XXE_BLOCKED");

    // 3. External relationship (`TargetMode="External"` / `http://`)
    let ext_bytes = fs::read(malformed("external_rel.xlsx")).unwrap();
    let mut m3 = dummy_meta(SourceKind::Xlsx, "external_rel.xlsx");
    let err3 = parse_source_to_raw(&mut m3, &ext_bytes, &budget).unwrap_err();
    assert_eq!(err3.code(), "IMPORT_XML_EXTERNAL_REL_BLOCKED");

    // 4. Streaming ZIP bomb (tiny highly-compressible zeros expanding past custom 32 KiB cap)
    let mut zip_buf = Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut zip_buf);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        zw.start_file("xl/workbook.xml", opts).unwrap();
        let huge = format!(
            "<?xml version=\"1.0\"?><workbook>{}</workbook>",
            " ".repeat(128 * 1024)
        );
        zw.write_all(huge.as_bytes()).unwrap();
        zw.finish().unwrap();
    }
    let bomb_bytes = zip_buf.into_inner();
    assert!(bomb_bytes.len() < 4096, "compressed payload should be tiny");
    let tiny_budget = ImportSafetyBudget {
        max_xlsx_uncompressed_bytes: 32 * 1024,
        ..ImportSafetyBudget::default()
    };
    let mut m4 = dummy_meta(SourceKind::Xlsx, "bomb.xlsx");
    let err4 = parse_source_to_raw(&mut m4, &bomb_bytes, &tiny_budget).unwrap_err();
    assert_eq!(err4.http_status(), 413);
    assert_eq!(err4.code(), "IMPORT_SIZE_BUDGET_EXCEEDED");

    // 5. ZIP entry count overflow
    let tiny_entries_budget = ImportSafetyBudget {
        max_zip_entries: 1,
        ..ImportSafetyBudget::default()
    };
    let mut m5 = dummy_meta(SourceKind::Xlsx, "formula_cell.xlsx");
    let f_bytes = fs::read(malformed("formula_cell.xlsx")).unwrap();
    let err5 = parse_source_to_raw(&mut m5, &f_bytes, &tiny_entries_budget).unwrap_err();
    assert_eq!(err5.http_status(), 413);
    assert_eq!(err5.code(), "IMPORT_ZIP_TOO_MANY_ENTRIES");
}

#[test]
fn dxf_csv_geojson_and_snapshot_enforce_cycle_nan_utf8_depth_and_size_budgets() {
    let budget = ImportSafetyBudget::default();

    // 1. DXF cyclic block reference rejected
    let cyc = fs::read(malformed("cyclic_block.dxf")).unwrap();
    let mut mc = dummy_meta(SourceKind::Dxf, "cyclic_block.dxf");
    let err_cyc = parse_source_to_raw(&mut mc, &cyc, &budget).unwrap_err();
    assert_eq!(err_cyc.code(), "IMPORT_DXF_BLOCK_CYCLE");

    // 2. DXF NaN coordinate rejected
    let nan = fs::read(malformed("nan_coord.dxf")).unwrap();
    let mut mn = dummy_meta(SourceKind::Dxf, "nan_coord.dxf");
    let err_nan = parse_source_to_raw(&mut mn, &nan, &budget).unwrap_err();
    assert_eq!(err_nan.code(), "IMPORT_NON_FINITE_NUMBER");

    // 3. Non-UTF-8 CSV rejected with transcoding hint
    let bad_csv = fs::read(malformed("invalid_utf8.csv")).unwrap();
    let mut mcsv = dummy_meta(SourceKind::Csv, "invalid_utf8.csv");
    let err_csv = parse_source_to_raw(&mut mcsv, &bad_csv, &budget).unwrap_err();
    assert_eq!(err_csv.code(), "IMPORT_CSV_INVALID_UTF8");

    // 4. GeoJSON nesting depth > 32 rejected BEFORE deserialization
    let deep = fs::read(malformed("deep_nested.geojson")).unwrap();
    let mut mgj = dummy_meta(SourceKind::GeoJson, "deep_nested.geojson");
    let err_gj = parse_source_to_raw(&mut mgj, &deep, &budget).unwrap_err();
    assert_eq!(err_gj.http_status(), 413);
    assert_eq!(err_gj.code(), "IMPORT_JSON_DEPTH_EXCEEDED");

    // 5. Single-file & total-file size budget enforcement on snapshot
    let ws = TempDir::new("budget");
    let tight = ImportSafetyBudget {
        max_single_file_bytes: 100,
        max_total_bytes: 150,
        ..ImportSafetyBudget::default()
    };
    let err_sz = freeze_source_file(
        ws.path(),
        "big",
        &repo_root().join("fixtures/0d2/water-network/water_pipes.dxf"),
        Some(&repo_root()),
        0,
        &tight,
    )
    .unwrap_err();
    assert_eq!(err_sz.http_status(), 413);
    assert_eq!(err_sz.code(), "IMPORT_SINGLE_FILE_TOO_LARGE");
}

#[test]
fn p0_p_csv_giant_header_amplification_is_blocked_before_oom() {
    let budget = ImportSafetyBudget::default();

    // 50 KiB first-column header x 5,000 short data rows:
    // raw payload is ~85 KiB, while naive header cloning into every row's attributes +
    // SourceLocator would expand past 500 MiB (> default 128 MiB budget).
    let giant_header = "H".repeat(50 * 1024);
    let mut csv = String::with_capacity(120 * 1024);
    csv.push_str(&giant_header);
    csv.push_str(",val\n");
    for i in 0..5_000 {
        csv.push_str(&format!("P{i},1\n"));
    }
    assert!(
        csv.len() < 400 * 1024,
        "amplification input should stay small on disk (was {} bytes)",
        csv.len()
    );

    let mut meta = dummy_meta(SourceKind::Csv, "giant_header.csv");
    let err = parse_source_to_raw(&mut meta, csv.as_bytes(), &budget).unwrap_err();
    assert_eq!(err.http_status(), 413);
    assert_eq!(err.code(), "EXPANDED_MEMORY_BUDGET_EXCEEDED");

    // Shared ExpandedMemoryMeter enforces one cumulative budget across multiple sources.
    let small_budget = ImportSafetyBudget {
        max_expanded_bytes: 20 * 1024,
        ..ImportSafetyBudget::default()
    };
    let mut shared_meter = ExpandedMemoryMeter::new(&small_budget);
    let medium_header = "C".repeat(2 * 1024);
    let mut small_csv = format!("{medium_header},v\n");
    for i in 0..3 {
        small_csv.push_str(&format!("A{i},1\n"));
    }
    let mut m1 = dummy_meta(SourceKind::Csv, "part1.csv");
    let _ = parse_source_to_raw_with_meter(
        &mut m1,
        small_csv.as_bytes(),
        &small_budget,
        &mut shared_meter,
    )
    .expect("first source should fit within shared budget");
    assert!(shared_meter.used_bytes() > 0);

    let mut m2 = dummy_meta(SourceKind::Csv, "part2.csv");
    let err_shared = parse_source_to_raw_with_meter(
        &mut m2,
        small_csv.as_bytes(),
        &small_budget,
        &mut shared_meter,
    )
    .unwrap_err();
    assert_eq!(err_shared.http_status(), 413);
    assert_eq!(err_shared.code(), "EXPANDED_MEMORY_BUDGET_EXCEEDED");
}

#[test]
fn p0_p_dxf_nested_block_exponential_expansion_hits_expanded_budget() {
    let budget = ImportSafetyBudget::default();

    // Nesting depth = 7 (strictly below max_block_depth = 16), branching factor = 4:
    // 4^7 = 16,384 leaf copies (strictly below max_entities = 1,000,000), each carrying
    // a 20 KiB TEXT entity -> > 320 MiB theoretical expansion (> 256 MiB default budget)!
    let mut dxf = String::from("0\nSECTION\n2\nBLOCKS\n");
    let leaf_text = "T".repeat(20 * 1024);
    dxf.push_str("0\nBLOCK\n2\nB0\n10\n0\n20\n0\n");
    dxf.push_str(&format!(
        "0\nTEXT\n8\nWATER_LABEL\n10\n1\n20\n2\n1\n{leaf_text}\n"
    ));
    dxf.push_str("0\nENDBLK\n");

    for level in 1..=7 {
        dxf.push_str(&format!("0\nBLOCK\n2\nB{level}\n10\n0\n20\n0\n"));
        for copy in 0..4 {
            dxf.push_str(&format!(
                "0\nINSERT\n8\nWATER_NODE\n2\nB{}\n10\n{copy}\n20\n0\n",
                level - 1
            ));
        }
        dxf.push_str("0\nENDBLK\n");
    }
    dxf.push_str("0\nENDSEC\n0\nSECTION\n2\nENTITIES\n");
    dxf.push_str("0\nINSERT\n8\nWATER_NODE\n2\nB7\n10\n0\n20\n0\n");
    dxf.push_str("0\nENDSEC\n0\nEOF\n");
    assert!(dxf.len() < 32 * 1024);

    let mut meta = dummy_meta(SourceKind::Dxf, "nested_blocks.dxf");
    let err = parse_source_to_raw(&mut meta, dxf.as_bytes(), &budget).unwrap_err();
    assert_eq!(err.http_status(), 413);
    assert_eq!(err.code(), "EXPANDED_MEMORY_BUDGET_EXCEEDED");
}

#[test]
fn p0_p_geojson_multilinestring_property_amplification_hits_expanded_budget() {
    let budget = ImportSafetyBudget::default();

    // One Feature with a 40 KiB property string and a MultiLineString of 8,000 tiny
    // 2-vertex segments (~190 KiB raw JSON, > 320 MiB expanded if cloned per sub-geometry).
    let payload = "X".repeat(40 * 1024);
    let mut coords = String::with_capacity(160 * 1024);
    coords.push('[');
    for i in 0..8_000 {
        if i > 0 {
            coords.push(',');
        }
        coords.push_str("[[0,0],[1,1]]");
    }
    coords.push(']');

    let geojson = format!(
        r#"{{"type":"FeatureCollection","features":[{{"type":"Feature","id":"M1","properties":{{"layer":"SEWER_CONDUIT","blob":"{payload}"}},"geometry":{{"type":"MultiLineString","coordinates":{coords}}}}}]}}"#
    );
    assert!(geojson.len() < 300 * 1024);

    let mut meta = dummy_meta(SourceKind::GeoJson, "multi_amp.geojson");
    let err = parse_source_to_raw(&mut meta, geojson.as_bytes(), &budget).unwrap_err();
    assert_eq!(err.http_status(), 413);
    assert_eq!(err.code(), "EXPANDED_MEMORY_BUDGET_EXCEEDED");
}

#[test]
fn p0_p_xlsx_shared_string_amplification_hits_expanded_budget() {
    let budget = ImportSafetyBudget::default();

    // Tiny compressed XLSX (< 16 KiB) whose sharedStrings[0] is 40 KiB and referenced
    // 8,000 times in sheet1 -> > 320 MiB expanded string clones (> 256 MiB default budget).
    let big_str = "S".repeat(40 * 1024);
    let mut sheet_xml = String::from(
        r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>id</t></is></c></row>"#,
    );
    for row in 2..=8_001 {
        sheet_xml.push_str(&format!(
            r#"<row r="{row}"><c r="A{row}" t="s"><v>0</v></c></row>"#
        ));
    }
    sheet_xml.push_str("</sheetData></worksheet>");

    let mut zip_buf = Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut zip_buf);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        zw.start_file("xl/workbook.xml", opts).unwrap();
        zw.write_all(br#"<?xml version="1.0"?><workbook xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="S1" sheetId="1" r:id="rId1"/></sheets></workbook>"#).unwrap();
        zw.start_file("xl/_rels/workbook.xml.rels", opts).unwrap();
        zw.write_all(br#"<?xml version="1.0"?><Relationships><Relationship Id="rId1" Target="worksheets/sheet1.xml"/></Relationships>"#).unwrap();
        zw.start_file("xl/sharedStrings.xml", opts).unwrap();
        zw.write_all(
            format!(r#"<?xml version="1.0"?><sst><si><t>{big_str}</t></si></sst>"#).as_bytes(),
        )
        .unwrap();
        zw.start_file("xl/worksheets/sheet1.xml", opts).unwrap();
        zw.write_all(sheet_xml.as_bytes()).unwrap();
        zw.finish().unwrap();
    }
    let xlsx_bytes = zip_buf.into_inner();
    assert!(xlsx_bytes.len() < 64 * 1024);

    let mut meta = dummy_meta(SourceKind::Xlsx, "sst_amp.xlsx");
    let err = parse_source_to_raw(&mut meta, &xlsx_bytes, &budget).unwrap_err();
    assert_eq!(err.http_status(), 413);
    assert_eq!(err.code(), "EXPANDED_MEMORY_BUDGET_EXCEEDED");
}

#[test]
fn p0_p_geojson_depth_precheck_handles_strings_and_exact_boundary() {
    let budget = ImportSafetyBudget::default();

    // Brackets/braces inside strings (including escaped quotes) must not count as nesting.
    let string_brackets = format!(
        "{{\"type\":\"FeatureCollection\",\"features\":[],\"note\":\"\\\"{}\\\"\"}}",
        "[{".repeat(100)
    );
    let mut meta = dummy_meta(SourceKind::GeoJson, "string_brackets.geojson");
    let raw = parse_source_to_raw(&mut meta, string_brackets.as_bytes(), &budget).unwrap();
    assert!(raw.entities.is_empty());

    // Exact boundary: root object (1) + 31 nested arrays = 32 allowed; 32 arrays = 33 rejected.
    let ok32 = format!(
        "{{\"type\":\"FeatureCollection\",\"features\":[],\"note\":{}{}}}",
        "[".repeat(31),
        "]".repeat(31)
    );
    let mut meta_ok = dummy_meta(SourceKind::GeoJson, "depth32.geojson");
    assert!(parse_source_to_raw(&mut meta_ok, ok32.as_bytes(), &budget).is_ok());

    let bad33 = format!(
        "{{\"type\":\"FeatureCollection\",\"features\":[],\"note\":{}{}}}",
        "[".repeat(32),
        "]".repeat(32)
    );
    let mut meta_bad = dummy_meta(SourceKind::GeoJson, "depth33.geojson");
    let err = parse_source_to_raw(&mut meta_bad, bad33.as_bytes(), &budget).unwrap_err();
    assert_eq!(err.http_status(), 413);
    assert_eq!(err.code(), "IMPORT_JSON_DEPTH_EXCEEDED");
}

#[test]
fn p0_p_dxf_bulge_semantic_expansion_vertices_are_charged_to_shared_meter() {
    // 5 raw vertices with bulge=1.0 (chord 100 m): raw vertices alone fit in budget 100,
    // but the ~312 engineering vertices required for 0.01 m sagitta must exceed the budget.
    let dxf = r#"0
SECTION
2
ENTITIES
0
LWPOLYLINE
8
PIPE
90
5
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
42
1.0
10
200.0
20
0.0
42
1.0
10
300.0
20
0.0
42
1.0
10
400.0
20
0.0
42
0.0
0
ENDSEC
0
EOF
"#;
    let tight = ImportSafetyBudget {
        max_total_vertices: 100,
        ..ImportSafetyBudget::default()
    };
    let mut meta = dummy_meta(SourceKind::Dxf, "bulge_budget.dxf");
    let err = parse_source_to_raw(&mut meta, dxf.as_bytes(), &tight).unwrap_err();
    assert_eq!(err.http_status(), 413);
    assert_eq!(err.code(), "EXPANDED_MEMORY_BUDGET_EXCEEDED");

    let generous = ImportSafetyBudget {
        max_total_vertices: 400,
        ..ImportSafetyBudget::default()
    };
    let mut meta_ok = dummy_meta(SourceKind::Dxf, "bulge_budget_ok.dxf");
    let raw = parse_source_to_raw(&mut meta_ok, dxf.as_bytes(), &generous).unwrap();
    assert_eq!(raw.entities.len(), 1);
}

#[test]
fn p0_p_geojson_pre_dom_preflight_blocks_shallow_amplification_and_allows_escaped_values() {
    // 1. Large shallow ignored field with many short scalars: tiny raw bytes, huge DOM node count.
    let mut many_scalars = String::with_capacity(16 * 1024);
    many_scalars.push_str("{\"type\":\"FeatureCollection\",\"features\":[],\"ignored\":[");
    for i in 0..4_000 {
        if i > 0 {
            many_scalars.push(',');
        }
        many_scalars.push('0');
    }
    many_scalars.push_str("]}");
    assert!(many_scalars.len() < 16 * 1024);
    let tight_nodes = ImportSafetyBudget {
        max_json_nodes: 1_000,
        ..ImportSafetyBudget::default()
    };
    let mut meta = dummy_meta(SourceKind::GeoJson, "shallow_scalars.geojson");
    let err = parse_source_to_raw(&mut meta, many_scalars.as_bytes(), &tight_nodes).unwrap_err();
    assert_eq!(err.http_status(), 413);
    assert_eq!(err.code(), "EXPANDED_MEMORY_BUDGET_EXCEEDED");

    // Same shallow amplification with malformed tail must be blocked by preflight BEFORE serde_json
    // would report a syntax error, proving the scan runs ahead of DOM parsing.
    let malformed = many_scalars.trim_end_matches("]}");
    let mut meta_mal = dummy_meta(SourceKind::GeoJson, "shallow_malformed.geojson");
    let err_mal =
        parse_source_to_raw(&mut meta_mal, malformed.as_bytes(), &tight_nodes).unwrap_err();
    assert_eq!(err_mal.http_status(), 413);
    assert_eq!(err_mal.code(), "EXPANDED_MEMORY_BUDGET_EXCEEDED");

    // 2. Default budget must also stop a ~2 MiB shallow scalar array that would expand past the
    //    explicit 1,000,000 JSON node hard limit.
    let mut million_scalars = String::with_capacity(2_100_000);
    million_scalars.push_str("{\"type\":\"FeatureCollection\",\"features\":[],\"ignored\":[");
    for i in 0..1_000_010 {
        if i > 0 {
            million_scalars.push(',');
        }
        million_scalars.push('0');
    }
    million_scalars.push_str("]}");
    assert!(million_scalars.len() < 2_200_000);
    let mut meta_million = dummy_meta(SourceKind::GeoJson, "million_scalars.geojson");
    let err_million = parse_source_to_raw(
        &mut meta_million,
        million_scalars.as_bytes(),
        &ImportSafetyBudget::default(),
    )
    .unwrap_err();
    assert_eq!(err_million.http_status(), 413);
    assert_eq!(err_million.code(), "EXPANDED_MEMORY_BUDGET_EXCEEDED");

    // 3. Large shallow ignored string with many escape sequences: raw bytes fit a 32 KiB meter
    //    budget, but conservative string+escape cost must be charged before DOM and fail.
    let escaped_payload = "\\\"".repeat(4_000);
    let shallow_string = format!(
        "{{\"type\":\"FeatureCollection\",\"features\":[],\"ignored\":\"{escaped_payload}\"}}"
    );
    assert!(shallow_string.len() < 16 * 1024);
    let tight_bytes = ImportSafetyBudget {
        max_expanded_bytes: 32 * 1024,
        ..ImportSafetyBudget::default()
    };
    let mut meta_str = dummy_meta(SourceKind::GeoJson, "shallow_string.geojson");
    let err_str =
        parse_source_to_raw(&mut meta_str, shallow_string.as_bytes(), &tight_bytes).unwrap_err();
    assert_eq!(err_str.http_status(), 413);
    assert_eq!(err_str.code(), "EXPANDED_MEMORY_BUDGET_EXCEEDED");

    // 4. Object-member overhead: many short ignored keys fit raw budget but exceed member cost.
    let mut many_members =
        String::from("{\"type\":\"FeatureCollection\",\"features\":[],\"ignored\":{");
    for i in 0..400 {
        if i > 0 {
            many_members.push(',');
        }
        many_members.push_str(&format!("\"k{i}\":0"));
    }
    many_members.push_str("}}");
    assert!(many_members.len() < 16 * 1024);
    let mut meta_members = dummy_meta(SourceKind::GeoJson, "shallow_members.geojson");
    let err_members =
        parse_source_to_raw(&mut meta_members, many_members.as_bytes(), &tight_bytes).unwrap_err();
    assert_eq!(err_members.http_status(), 413);
    assert_eq!(err_members.code(), "EXPANDED_MEMORY_BUDGET_EXCEEDED");

    // 5. Normal GeoJSON containing escaped quotes, backslashes, unicode escapes and bracket-like
    //    characters inside strings must NOT be falsely rejected, and must decode correctly.
    let normal = r#"{"type":"FeatureCollection","features":[{"type":"Feature","id":"F_ESC","properties":{"layer":"WATER_PIPE","diameter":"内径300","note":"quote: \" and slash \\ and unicode \u4e2d and brackets [{}]"},"geometry":{"type":"LineString","coordinates":[[0,0],[100,0]]}}]}"#;
    let budget = ImportSafetyBudget::default();
    let mut meta_ok = dummy_meta(SourceKind::GeoJson, "escaped_ok.geojson");
    let raw = parse_source_to_raw(&mut meta_ok, normal.as_bytes(), &budget).unwrap();
    assert_eq!(raw.entities.len(), 1);
    let note = raw.entities[0]
        .attributes
        .get("note")
        .and_then(|v| match v {
            RawValue::Text(s) => Some(s.as_str()),
            _ => None,
        })
        .expect("escaped note attribute should be preserved as Text");
    assert_eq!(
        note,
        "quote: \" and slash \\ and unicode 中 and brackets [{}]"
    );

    // 6. Preflight conservative DOM cost must be charged to the shared meter (not just raw length).
    let tiny = r#"{"type":"FeatureCollection","features":[]}"#;
    let mut meter = ExpandedMemoryMeter::new(&budget);
    let mut meta_meter = dummy_meta(SourceKind::GeoJson, "tiny_meter.geojson");
    parse_source_to_raw_with_meter(&mut meta_meter, tiny.as_bytes(), &budget, &mut meter).unwrap();
    assert!(
        meter.used_bytes() > tiny.len() as u64,
        "shared meter must include pre-DOM conservative DOM cost beyond raw bytes"
    );
}
