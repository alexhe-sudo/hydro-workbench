//! Targeted performance + correctness checks for `get_run_result_slice` on a
//! 100k-element chunked result. The heavy benchmark is `#[ignore]` so normal
//! test runs stay fast; run it with `--ignored --nocapture` to record timings.
#![cfg(windows)]

use hydro_domain::facts::ExtremeSource;
use hydro_domain::rules::ScenarioType;
use hydro_host::application::WorkspaceService;
use hydro_host::network_binary::decode_geometry_v1;
use hydro_host::protocol::{
    CHUNK_CODEC_RAW_LE_F32, Engine, RESULT_CHUNKS_FILENAME, RESULT_INDEX_FILENAME,
    RESULT_INDEX_SCHEMA_VERSION, ResultChunkEntry, ResultElementKind, ResultIndex,
    ResultMetricSpec, ResultSummaryArrays, hash,
};
use hydro_host::result_store::decode_slice_v1;
use hydro_host::storage::{RunRecord, WorkspaceStore};
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

struct TempWorkspace(PathBuf);

impl TempWorkspace {
    fn new(case: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "hydro-slice-perf-{case}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        if path.exists() {
            let _ = fs::remove_dir_all(&path);
        }
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn synthetic_comb_inp(nodes: usize) -> String {
    let mut out = String::with_capacity(nodes * 64);
    out.push_str("[JUNCTIONS]\n");
    for i in 0..nodes {
        out.push_str(&format!("J{i} 0 0.001\n"));
    }
    out.push_str("[RESERVOIRS]\nR 50\n[PIPES]\n");
    for i in 0..nodes {
        let y = i % 100;
        let parent = if i == 0 {
            "R".to_owned()
        } else {
            format!("J{}", i - if y != 0 { 1 } else { 100 })
        };
        let dia = if y != 0 { 150 } else { 600 };
        out.push_str(&format!("P{i} {parent} J{i} 100 {dia} 120\n"));
    }
    out.push_str("[COORDINATES]\nR 0 0\n");
    for i in 0..nodes {
        let x = (i / 100 + 1) * 100;
        let y = (i % 100) * 100;
        out.push_str(&format!("J{i} {x} {y}\n"));
    }
    out.push_str("[OPTIONS]\nUNITS LPS\nHEADLOSS H-W\n[TIMES]\nDURATION 0\n[END]\n");
    out
}

fn write_synthetic_run(
    root: &Path,
    scenario_id: &str,
    doc_hash: &str,
    engine: &str,
    result_node_ids: Vec<String>,
    link_ids: Vec<String>,
    total_frames: u32,
) -> String {
    let run_id = "run-perf-1".to_owned();
    let artifact_rel = format!("runs/{run_id}");
    let artifact_dir = root.join(&artifact_rel);
    fs::create_dir_all(&artifact_dir).unwrap();

    let time_chunk_frames = 16u32;
    let spatial_chunk_elements = 8192u32;
    let node_count = result_node_ids.len() as u32;
    let mut entries = Vec::new();
    let bin_path = artifact_dir.join(RESULT_CHUNKS_FILENAME);
    let mut writer = BufWriter::with_capacity(1 << 20, File::create(&bin_path).unwrap());
    let mut offset = 0u64;
    let mut f_start = 0u32;
    while f_start < total_frames {
        let f_count = (total_frames - f_start).min(time_chunk_frames);
        let mut e_start = 0u32;
        while e_start < node_count {
            let e_count = (node_count - e_start).min(spatial_chunk_elements);
            let cells = (f_count as usize) * (e_count as usize);
            let bitmap_bytes = cells.div_ceil(8);
            let aligned_bitmap = (bitmap_bytes + 3) & !3;
            let mut payload = vec![0u8; aligned_bitmap + cells * 4];
            for f in 0..f_count as usize {
                for e in 0..e_count as usize {
                    let cell = f * (e_count as usize) + e;
                    let global_f = f_start as usize + f;
                    let global_e = e_start as usize + e;
                    let valid = !global_e.is_multiple_of(13) && !global_f.is_multiple_of(5);
                    if valid {
                        payload[cell >> 3] |= 1u8 << (cell & 7);
                        let v = (global_e as f32) * 0.001 + global_f as f32;
                        payload[aligned_bitmap + cell * 4..aligned_bitmap + cell * 4 + 4]
                            .copy_from_slice(&v.to_le_bytes());
                    } else {
                        payload[aligned_bitmap + cell * 4..aligned_bitmap + cell * 4 + 4]
                            .copy_from_slice(&f32::NAN.to_le_bytes());
                    }
                }
            }
            let digest = hash(&payload);
            writer.write_all(&payload).unwrap();
            entries.push(ResultChunkEntry {
                metric: "pressure_mpa".to_owned(),
                element_kind: ResultElementKind::Node,
                frame_start: f_start,
                frame_count: f_count,
                element_start: e_start,
                element_count: e_count,
                offset,
                stored_length: payload.len() as u64,
                decoded_length: payload.len() as u64,
                codec: CHUNK_CODEC_RAW_LE_F32.to_owned(),
                blake3: digest,
                covered_count: e_count,
                applicable_count: e_count,
            });
            offset += payload.len() as u64;
            e_start += e_count;
        }
        f_start += f_count;
    }
    writer.flush().unwrap();
    drop(writer);

    let index = ResultIndex {
        schema_version: RESULT_INDEX_SCHEMA_VERSION,
        engine: Engine::Epanet,
        model_hash: doc_hash.to_owned(),
        report_start_seconds: 0,
        report_step_seconds: 3600,
        time_seconds: (0..total_frames).map(|i| i64::from(i) * 3600).collect(),
        time_chunk_frames,
        spatial_chunk_elements,
        node_ids: result_node_ids,
        link_ids,
        metrics: vec![ResultMetricSpec {
            metric: "pressure_mpa".to_owned(),
            unit: "MPa".to_owned(),
            element_kind: ResultElementKind::Node,
            source: ExtremeSource::InternalStepPeak,
            element_count: node_count,
            covered_count: node_count,
            applicable_count: node_count,
        }],
        chunks: entries,
        summary: ResultSummaryArrays::default(),
    };
    let idx_bytes = serde_json::to_vec(&index).unwrap();
    let idx_hash = hash(&idx_bytes);
    fs::write(artifact_dir.join(RESULT_INDEX_FILENAME), &idx_bytes).unwrap();

    let manifest = serde_json::json!({
        "engine_name": engine,
        "engine_tag": "perf-engine",
        "engine_runtime_version": 1,
        "engine_source_commit": "perf",
        "engine_binary_hash": "blake3:perf",
        "compiler_version": "perf",
        "build_options": {},
        "output_format_adapter": "raw",
        "output_header_version": 1,
        "model_hash": doc_hash,
        "materialized_model_hash": doc_hash,
        "external_dependencies": [],
        "output_plan": {
            "mode": "Summary",
            "metrics": [],
            "selection": "All",
            "report_interval": 3600.0,
            "retention": "R0",
            "preserve_raw_output": false
        },
        "estimated_output_bytes": 0,
        "raw_output_bytes": 0,
        "raw_output_preserved": false,
        "threads_requested": null,
        "threads_effective": null,
        "simulation_key": "perf",
        "pda": null,
        "has_result_chunks": true,
        "result_chunks_bytes": offset + idx_bytes.len() as u64,
        "result_index_blake3": idx_hash
    })
    .to_string();

    let store = WorkspaceStore::open(root).unwrap();
    store
        .insert_run(&RunRecord {
            run_id: run_id.clone(),
            scenario_id: scenario_id.to_owned(),
            simulation_key: Some("perf".to_owned()),
            status: "success".to_owned(),
            engine_tag: Some("perf-engine".to_owned()),
            output_plan_json: None,
            manifest_json: Some(manifest),
            facts_path: None,
            artifact_dir: Some(artifact_rel),
            evaluation_json: None,
            cost_estimate_json: None,
            started_at: 1,
            finished_at: Some(2),
            error_message: None,
            pre_solve_key: None,
            evaluation_cache_key: None,
            retention_policy: None,
            raw_output_pruned_at: None,
            cache_hit_source_run_id: None,
        })
        .unwrap();
    run_id
}

fn assert_expected_slice(bytes: &[u8], node_count: usize, start: u32, count: u32) {
    let decoded = decode_slice_v1(bytes).unwrap();
    assert_eq!(decoded.meta.frame_start, start);
    assert_eq!(decoded.meta.frame_count, count);
    assert_eq!(decoded.meta.element_count as usize, node_count);
    assert_eq!(decoded.time_seconds[0], start as i32 * 3600);
    for f in 0..count as usize {
        let global_f = start as usize + f;
        for e in [0usize, 1, 12, 13, node_count - 1] {
            let expected = if e % 13 != 0 && !global_f.is_multiple_of(5) {
                Some((e as f32) * 0.001 + global_f as f32)
            } else {
                None
            };
            let actual = decoded.get(f, e);
            match (expected, actual) {
                (Some(a), Some(b)) => assert!((a - b).abs() < 1e-5, "f={f} e={e} a={a} b={b}"),
                (None, None) => {}
                other => panic!("mismatch f={f} e={e}: {other:?}"),
            }
        }
    }
}

#[test]
#[ignore = "100k-element performance benchmark; run with --ignored --nocapture"]
fn perf_100k_repeated_result_slice_reads() {
    const NODES: usize = 100_000;
    const TOTAL_FRAMES: u32 = 64;
    const SLICE_START: u32 = 16;
    const SLICE_COUNT: u32 = 32;

    let root = TempWorkspace::new("100k");
    let service = WorkspaceService::open(root.path(), PathBuf::from("unused-worker")).unwrap();
    let inp_path = root.path().join("comb-100k.inp");
    fs::write(&inp_path, synthetic_comb_inp(NODES)).unwrap();
    let (_project, scenario) = service
        .create_project_from_inp("comb-100k", &inp_path, ScenarioType::Normal, "")
        .unwrap();
    let (wire, _) = service
        .get_scenario_network_geometry(&scenario.scenario_id)
        .unwrap();
    let decoded_geom = decode_geometry_v1(&wire).unwrap();
    assert_eq!(decoded_geom.node_ids.len(), NODES + 1);
    let engine = match decoded_geom.meta.engine.as_str() {
        "epanet" => "EPANET",
        "swmm" => "SWMM",
        other => panic!("unexpected engine {other}"),
    };
    let root_canonical = service.store_root().unwrap();
    let run_id = write_synthetic_run(
        &root_canonical,
        &scenario.scenario_id,
        &scenario.doc_hash,
        engine,
        decoded_geom.node_ids.clone(),
        decoded_geom.link_ids.clone(),
        TOTAL_FRAMES,
    );

    // Cold read: includes first-time chunk load + verification.
    let t_cold = Instant::now();
    let (cold_bytes, cold_timings) = service
        .get_run_result_slice(
            &scenario.scenario_id,
            &run_id,
            "pressure_mpa",
            SLICE_START,
            SLICE_COUNT,
        )
        .unwrap();
    let cold_ms = t_cold.elapsed().as_secs_f64() * 1000.0;
    assert_expected_slice(&cold_bytes, NODES + 1, SLICE_START, SLICE_COUNT);
    assert!(cold_timings.load_ms >= 0.0 && cold_timings.encode_ms >= 0.0);

    // Warm repeated reads: same slice, everything should be in bounded caches.
    let iterations = 10usize;
    let mut total_load_ms = 0.0;
    let mut total_encode_ms = 0.0;
    let t_warm = Instant::now();
    let mut warm_bytes = Vec::new();
    for _ in 0..iterations {
        let (bytes, timings) = service
            .get_run_result_slice(
                &scenario.scenario_id,
                &run_id,
                "pressure_mpa",
                SLICE_START,
                SLICE_COUNT,
            )
            .unwrap();
        total_load_ms += timings.load_ms;
        total_encode_ms += timings.encode_ms;
        warm_bytes = bytes;
    }
    let warm_ms = t_warm.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(
        warm_bytes, cold_bytes,
        "repeated reads must be byte-identical"
    );
    assert!(service.result_store().cached_bytes() <= service.result_store().budget_bytes());

    println!(
        "PERF nodes={} frames={} slice={}x{} cold_ms={cold_ms:.3} warm_avg_ms={:.3} warm_load_avg_ms={:.3} warm_encode_avg_ms={:.3} wire_bytes={}",
        NODES + 1,
        TOTAL_FRAMES,
        SLICE_START,
        SLICE_COUNT,
        warm_ms / iterations as f64,
        total_load_ms / iterations as f64,
        total_encode_ms / iterations as f64,
        warm_bytes.len()
    );
}

fn decode_geometry_for(
    service: &WorkspaceService,
    scenario_id: &str,
) -> (String, Vec<String>, Vec<String>) {
    let (wire, _) = service.get_scenario_network_geometry(scenario_id).unwrap();
    let decoded = decode_geometry_v1(&wire).unwrap();
    let engine = match decoded.meta.engine.as_str() {
        "epanet" => "EPANET",
        "swmm" => "SWMM",
        other => panic!("unexpected engine {other}"),
    };
    (engine.to_owned(), decoded.node_ids, decoded.link_ids)
}

#[test]
fn remap_cache_handles_reversed_result_order_and_repeated_reads_are_identical() {
    const NODES: usize = 32;
    let root = TempWorkspace::new("reversed");
    let service = WorkspaceService::open(root.path(), PathBuf::from("unused-worker")).unwrap();
    let inp_path = root.path().join("comb-reversed.inp");
    fs::write(&inp_path, synthetic_comb_inp(NODES)).unwrap();
    let (_project, scenario) = service
        .create_project_from_inp("comb-reversed", &inp_path, ScenarioType::Normal, "")
        .unwrap();
    let (engine, geom_nodes, geom_links) = decode_geometry_for(&service, &scenario.scenario_id);
    let node_count = geom_nodes.len();
    let mut result_nodes = geom_nodes.clone();
    result_nodes.reverse();
    let root_canonical = service.store_root().unwrap();
    let run_id = write_synthetic_run(
        &root_canonical,
        &scenario.scenario_id,
        &scenario.doc_hash,
        &engine,
        result_nodes,
        geom_links,
        32,
    );

    let start = 0u32;
    let count = 20u32;
    let (first, _) = service
        .get_run_result_slice(&scenario.scenario_id, &run_id, "pressure_mpa", start, count)
        .unwrap();
    let (second, _) = service
        .get_run_result_slice(&scenario.scenario_id, &run_id, "pressure_mpa", start, count)
        .unwrap();
    assert_eq!(first, second, "repeated reads must be byte-identical");
    let decoded = decode_slice_v1(&first).unwrap();
    assert_eq!(decoded.meta.element_count as usize, node_count);
    for f in 0..count as usize {
        for geom_e in [0usize, 1, 12, 13, node_count - 1] {
            let result_idx = node_count - 1 - geom_e;
            let expected = if result_idx % 13 != 0 && f % 5 != 0 {
                Some((result_idx as f32) * 0.001 + f as f32)
            } else {
                None
            };
            let actual = decoded.get(f, geom_e);
            match (expected, actual) {
                (Some(a), Some(b)) => {
                    assert!((a - b).abs() < 1e-5, "f={f} geom_e={geom_e} a={a} b={b}")
                }
                (None, None) => {}
                other => panic!("mismatch f={f} geom_e={geom_e}: {other:?}"),
            }
        }
    }
}

#[test]
fn corrupted_chunk_fails_closed_and_is_not_cached_until_verified() {
    const NODES: usize = 32;
    let root = TempWorkspace::new("corrupt");
    let service = WorkspaceService::open(root.path(), PathBuf::from("unused-worker")).unwrap();
    let inp_path = root.path().join("comb-corrupt.inp");
    fs::write(&inp_path, synthetic_comb_inp(NODES)).unwrap();
    let (_project, scenario) = service
        .create_project_from_inp("comb-corrupt", &inp_path, ScenarioType::Normal, "")
        .unwrap();
    let (engine, geom_nodes, geom_links) = decode_geometry_for(&service, &scenario.scenario_id);
    let root_canonical = service.store_root().unwrap();
    let run_id = write_synthetic_run(
        &root_canonical,
        &scenario.scenario_id,
        &scenario.doc_hash,
        &engine,
        geom_nodes,
        geom_links,
        16,
    );
    let bin_path = root_canonical
        .join("runs")
        .join(&run_id)
        .join(RESULT_CHUNKS_FILENAME);
    let original = fs::read(&bin_path).unwrap();
    let mut corrupted = original.clone();
    corrupted[100] ^= 0x01;
    fs::write(&bin_path, &corrupted).unwrap();
    let failed = service.get_run_result_slice(&scenario.scenario_id, &run_id, "pressure_mpa", 0, 4);
    assert!(failed.is_err(), "corrupted chunk must fail closed");
    fs::write(&bin_path, &original).unwrap();
    let (bytes, _) = service
        .get_run_result_slice(&scenario.scenario_id, &run_id, "pressure_mpa", 0, 4)
        .unwrap();
    let decoded = decode_slice_v1(&bytes).unwrap();
    assert_eq!(decoded.meta.frame_count, 4);
    assert_eq!(decoded.meta.element_count as usize, NODES + 1);
}

#[test]
#[ignore = "100k-element random-jump performance benchmark; run with --ignored --nocapture"]
fn perf_100k_random_jump_miss_slice_reads() {
    const NODES: usize = 100_000;
    const TOTAL_FRAMES: u32 = 160;
    const SLICE_COUNT: u32 = 32;

    let root = TempWorkspace::new("100k-random");
    let service = WorkspaceService::open(root.path(), PathBuf::from("unused-worker")).unwrap();
    let inp_path = root.path().join("comb-100k-random.inp");
    fs::write(&inp_path, synthetic_comb_inp(NODES)).unwrap();
    let (_project, scenario) = service
        .create_project_from_inp("comb-100k-random", &inp_path, ScenarioType::Normal, "")
        .unwrap();
    let (engine, geom_nodes, geom_links) = decode_geometry_for(&service, &scenario.scenario_id);
    let root_canonical = service.store_root().unwrap();
    let run_id = write_synthetic_run(
        &root_canonical,
        &scenario.scenario_id,
        &scenario.doc_hash,
        &engine,
        geom_nodes,
        geom_links,
        TOTAL_FRAMES,
    );

    let starts = [0u32, 96, 16, 112, 32, 128, 48, 80, 0, 96, 16, 112];
    let mut latencies = Vec::new();
    let mut total_load = 0.0;
    let mut total_encode = 0.0;
    let mut last_bytes = Vec::new();
    for &start in &starts {
        let t = Instant::now();
        let (bytes, timings) = service
            .get_run_result_slice(
                &scenario.scenario_id,
                &run_id,
                "pressure_mpa",
                start,
                SLICE_COUNT,
            )
            .unwrap();
        let elapsed = t.elapsed().as_secs_f64() * 1000.0;
        assert_expected_slice(&bytes, NODES + 1, start, SLICE_COUNT);
        latencies.push(elapsed);
        total_load += timings.load_ms;
        total_encode += timings.encode_ms;
        last_bytes = bytes;
        assert!(service.result_store().cached_bytes() <= service.result_store().budget_bytes());
    }
    assert!(!last_bytes.is_empty());
    let n = latencies.len() as f64;
    let avg = latencies.iter().sum::<f64>() / n;
    let max = latencies.iter().cloned().fold(0.0f64, f64::max);
    let min = latencies.iter().cloned().fold(f64::INFINITY, f64::min);
    println!(
        "PERF_RANDOM nodes={} frames={} slice={}x{} reads={} avg_ms={avg:.3} min_ms={min:.3} max_ms={max:.3} avg_load_ms={:.3} avg_encode_ms={:.3} latencies={:?}",
        NODES + 1,
        TOTAL_FRAMES,
        SLICE_COUNT,
        SLICE_COUNT,
        latencies.len(),
        total_load / n,
        total_encode / n,
        latencies
    );
}
