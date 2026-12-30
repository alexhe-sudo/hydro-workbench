//! Phase 0D1-D acceptance tests: chunked time-series writer/reader, HWR1 wire slices,
//! mixed-diameter engineering semantics parity, BLAKE3 corruption detection,
//! OutputPlan Summary/preserve_raw_output=false, bounded cache, active-reader retention
//! protection, and legacy non-chunked run fallback.
#![cfg(windows)]

use hydro_domain::catalog::PipeCatalog;
use hydro_domain::cost::PriceBook;
use hydro_domain::facts::{ExtremeSource, Metric};
use hydro_domain::output_plan::{ElementSelection, OutputMode, OutputPlan, RetentionPolicy};
use hydro_domain::rules::{RuleOutcomeStatus, RuleSet, ScenarioType};
use hydro_domain::units::DurationSeconds;
use hydro_host::application::{ReportExportOptions, RunOptions, WorkspaceService};
use hydro_host::protocol::{RESULT_CHUNKS_FILENAME, RESULT_INDEX_FILENAME};
use hydro_host::result_store::decode_slice_v1;
use hydro_host::retention::RetentionConfig;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

fn worker_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_hydro-worker"))
}

fn repo_root() -> PathBuf {
    fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap()
}

fn fixture(relative: &str) -> PathBuf {
    repo_root().join("fixtures").join(relative)
}

struct TempWorkspace(PathBuf);

impl TempWorkspace {
    fn new(case: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = worker_exe().parent().unwrap().join(format!(
            "e2e-0d1-chunks-{case}-{}-{}",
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

#[test]
fn epanet_net1_chunks_slices_series_and_peak_provenance() {
    let root = TempWorkspace::new("epanet-net1");
    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let (_proj, scen) = service
        .create_project_from_inp("Net1", &fixture("0a2/Net1.inp"), ScenarioType::Normal, "")
        .unwrap();
    let res = service
        .run_scenario(
            &scen.scenario_id,
            &RunOptions::default(),
            &RuleSet::cn_gb_baseline(),
            &PriceBook::sample_reference(),
            &PipeCatalog::default(),
        )
        .unwrap();

    // Verify water.max_pressure_pa reports InternalStepPeak provenance (0D1-D audit fix).
    let max_p_rule = res
        .evaluation
        .rule_outcomes
        .iter()
        .find(|o| o.rule_id == "water.max_working_pressure")
        .expect("max pressure rule outcome present");
    assert_eq!(max_p_rule.source, Some(ExtremeSource::InternalStepPeak));

    let run_id = &res.run.run_id;
    let (rmeta, _) = service
        .get_run_result_meta(&scen.scenario_id, run_id)
        .unwrap();
    assert!(rmeta.has_chunks);
    assert_eq!(rmeta.frame_count, 25);
    assert_eq!(rmeta.time_seconds.len(), 25);
    assert!(rmeta.metrics.iter().any(|m| m.metric == "pressure_mpa"));
    assert!(rmeta.metrics.iter().any(|m| m.metric == "velocity_ms"));

    // Read a slice spanning across chunk boundary (time_chunk_frames = 16 -> frames 12..22).
    let (slice_wire, _) = service
        .get_run_result_slice(&scen.scenario_id, run_id, "pressure_mpa", 12, 10)
        .unwrap();
    let decoded = decode_slice_v1(&slice_wire).unwrap();
    assert_eq!(decoded.meta.frame_start, 12);
    assert_eq!(decoded.meta.frame_count, 10);
    assert_eq!(decoded.time_seconds[0], 12 * 3600);
    assert_eq!(decoded.time_seconds[9], 21 * 3600);
    // Junction 0 ("10") has finite pressure; last node (Tank/Reservoir) is invalid (not coerced to 0).
    assert!(decoded.get(0, 0).is_some());
    assert!(
        decoded
            .get(0, decoded.meta.element_count as usize - 1)
            .is_none()
    );

    // Single-element series matches slice values at overlapping frames.
    let (series, _) = service
        .get_run_result_series(&scen.scenario_id, run_id, "pressure_mpa", "10")
        .unwrap();
    assert_eq!(series.points.len(), 25);
    for local_f in 0..10 {
        let from_slice = f64::from(decoded.get(local_f, 0).unwrap());
        let from_series = series.points[12 + local_f].value.unwrap();
        assert!((from_slice - from_series).abs() < 1e-6);
    }

    // Out-of-bounds / invalid requests fail closed.
    assert!(
        service
            .get_run_result_slice(&scen.scenario_id, run_id, "pressure_mpa", 25, 1)
            .is_err()
    );
    assert!(
        service
            .get_run_result_slice(&scen.scenario_id, run_id, "pressure_mpa", 0, 0)
            .is_err()
    );
    assert!(
        service
            .get_run_result_slice(&scen.scenario_id, run_id, "no_such_metric", 0, 1)
            .is_err()
    );

    // Bounded cache budget respected.
    assert!(service.result_store().cached_bytes() <= service.result_store().budget_bytes());

    // Cross-scenario isolation: another scenario cannot read this run_id.
    let (_proj2, scen2) = service
        .create_project_from_inp("Other", &fixture("0a2/Net1.inp"), ScenarioType::Normal, "")
        .unwrap();
    assert!(
        service
            .get_run_result_meta(&scen2.scenario_id, run_id)
            .is_err()
    );
    assert!(
        service
            .get_run_result_slice(&scen2.scenario_id, run_id, "pressure_mpa", 0, 1)
            .is_err()
    );
}

#[test]
fn mixed_diameter_swmm_chunks_preserve_internal_violations_and_missing_bitmap() {
    let root = TempWorkspace::new("swmm-mixed");
    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let (_proj, scen) = service
        .create_project_from_inp(
            "Mixed-0D1",
            &fixture("0c2/mixed-diameters.inp"),
            ScenarioType::DrainageCheck,
            "",
        )
        .unwrap();

    let run1 = service
        .run_scenario(
            &scen.scenario_id,
            &RunOptions::default(),
            &RuleSet::cn_gb_baseline(),
            &PriceBook::sample_reference(),
            &PipeCatalog::default(),
        )
        .unwrap();
    let run2_cached = service
        .run_scenario(
            &scen.scenario_id,
            &RunOptions::default(),
            &RuleSet::cn_gb_baseline(),
            &PriceBook::sample_reference(),
            &PipeCatalog::default(),
        )
        .unwrap();
    assert_eq!(
        run2_cached.run.cache_hit_source_run_id.as_deref(),
        Some(run1.run.run_id.as_str())
    );

    // Engineering parity check: original run, cached run, and Word ReportViewModel agree 100%.
    let check_eval = |outcomes: &[hydro_domain::evaluation::RuleOutcome]| {
        let small_rule = outcomes
            .iter()
            .find(|o| o.rule_id == "drainage.sewer_fill_dn200_300")
            .unwrap();
        let mid_rule = outcomes
            .iter()
            .find(|o| o.rule_id == "drainage.sewer_fill_dn350_450")
            .unwrap();
        let large_rule = outcomes
            .iter()
            .find(|o| o.rule_id == "drainage.sewer_fill_dn500_900")
            .unwrap();
        assert_eq!(small_rule.status, RuleOutcomeStatus::Violation);
        assert_eq!(small_rule.element_id.as_deref(), Some("SMALL"));
        assert_eq!(small_rule.source, Some(ExtremeSource::InternalStepPeak));
        assert!(small_rule.time_seconds.is_some());
        assert_eq!(mid_rule.status, RuleOutcomeStatus::NotApplicable);
        assert_eq!(large_rule.status, RuleOutcomeStatus::Compliant);
        assert_eq!(large_rule.element_id.as_deref(), Some("LARGE"));
    };
    check_eval(&run1.evaluation.rule_outcomes);
    check_eval(&run2_cached.evaluation.rule_outcomes);

    let report_preview = service
        .render_report_preview(
            &scen.scenario_id,
            None,
            &PipeCatalog::default(),
            &PriceBook::sample_reference(),
            &ReportExportOptions::default(),
        )
        .unwrap();
    let vm_small = report_preview
        .view_model
        .rule_checks
        .iter()
        .find(|r| r.rule_id == "drainage.sewer_fill_dn200_300")
        .unwrap();
    let vm_mid = report_preview
        .view_model
        .rule_checks
        .iter()
        .find(|r| r.rule_id == "drainage.sewer_fill_dn350_450")
        .unwrap();
    let vm_large = report_preview
        .view_model
        .rule_checks
        .iter()
        .find(|r| r.rule_id == "drainage.sewer_fill_dn500_900")
        .unwrap();
    assert_eq!(vm_small.status, RuleOutcomeStatus::Violation);
    assert_eq!(vm_small.element_id.as_deref(), Some("SMALL"));
    assert_eq!(vm_mid.status, RuleOutcomeStatus::NotApplicable);
    assert_eq!(vm_large.status, RuleOutcomeStatus::Compliant);
    assert_eq!(vm_large.element_id.as_deref(), Some("LARGE"));

    // Chunks on BOTH run1 and cached run2 must mark unreported SMALL as missing (validity bit = 0)
    // while LARGE is valid (validity bit = 1).
    for run_id in [&run1.run.run_id, &run2_cached.run.run_id] {
        let (rmeta, _) = service
            .get_run_result_meta(&scen.scenario_id, run_id)
            .unwrap();
        assert!(rmeta.has_chunks);
        let fill_spec = rmeta
            .metrics
            .iter()
            .find(|m| m.metric == "fill_ratio")
            .unwrap();
        assert_eq!(fill_spec.applicable_count, 2);
        assert_eq!(fill_spec.covered_count, 1);

        let (slice_wire, _) = service
            .get_run_result_slice(&scen.scenario_id, run_id, "fill_ratio", 0, 1)
            .unwrap();
        let slice = decode_slice_v1(&slice_wire).unwrap();
        // In [CONDUITS]: LARGE is index 0 (reported), SMALL is index 1 (unreported).
        let (geom_wire, _) = service
            .get_scenario_network_geometry(&scen.scenario_id)
            .unwrap();
        let geom = hydro_host::network_binary::decode_geometry_v1(&geom_wire).unwrap();
        let large_idx = geom.link_ids.iter().position(|id| id == "LARGE").unwrap();
        let small_idx = geom.link_ids.iter().position(|id| id == "SMALL").unwrap();
        assert!(
            slice.get(0, small_idx).is_none(),
            "unreported SMALL (idx={small_idx}) must have validity bit 0, never coerced to 0.0"
        );
        assert!(
            slice.get(0, large_idx).is_some(),
            "reported LARGE (idx={large_idx}) must be valid"
        );
    }

    // Tampering with results.bin must fail closed via BLAKE3 checksum verification.
    let artifact_dir = PathBuf::from(run1.run.artifact_dir.as_deref().unwrap());
    let bin_path = artifact_dir.join(RESULT_CHUNKS_FILENAME);
    let mut raw = fs::read(&bin_path).unwrap();
    // Byte 0 sits inside the first chunk (depth_m); flipping it must fail depth_m.
    raw[0] ^= 0xFF;
    fs::write(&bin_path, &raw).unwrap();
    let fresh = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let err_depth = fresh
        .get_run_result_slice(&scen.scenario_id, &run1.run.run_id, "depth_m", 0, 1)
        .unwrap_err();
    assert!(
        err_depth.to_string().contains("checksum"),
        "expected depth_m checksum error, got: {err_depth}"
    );
    // Corrupting the entire payload must also fail fill_ratio.
    for b in &mut raw {
        *b ^= 0xFF;
    }
    fs::write(&bin_path, &raw).unwrap();
    let fresh2 = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let err = fresh2
        .get_run_result_slice(&scen.scenario_id, &run1.run.run_id, "fill_ratio", 0, 1)
        .unwrap_err();
    assert!(
        err.to_string().contains("checksum"),
        "expected fill_ratio checksum error, got: {err}"
    );
}

#[test]
fn summary_mode_skips_chunks_and_preserve_raw_false_still_publishes_chunks_and_legacy_fallback() {
    let root = TempWorkspace::new("modes-and-legacy");
    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let (_proj, scen) = service
        .create_project_from_inp("Net1", &fixture("0a2/Net1.inp"), ScenarioType::Normal, "")
        .unwrap();

    // 1. Summary mode skips results.bin / results.idx, yet legacy fallback result-meta & result-series still work.
    let summary_opts = RunOptions {
        output_plan: Some(OutputPlan {
            mode: OutputMode::Summary,
            selection: ElementSelection::All,
            retention: RetentionPolicy::R1,
            preserve_raw_output: false,
            report_interval: DurationSeconds(3600.0),
            metrics: vec![Metric::Pressure],
        }),
        ..RunOptions::default()
    };
    let summary_run = service
        .run_scenario(
            &scen.scenario_id,
            &summary_opts,
            &RuleSet::cn_gb_baseline(),
            &PriceBook::sample_reference(),
            &PipeCatalog::default(),
        )
        .unwrap();
    let sum_dir = PathBuf::from(summary_run.run.artifact_dir.as_deref().unwrap());
    assert!(!sum_dir.join(RESULT_INDEX_FILENAME).exists());
    assert!(!sum_dir.join(RESULT_CHUNKS_FILENAME).exists());
    assert!(!sum_dir.join("model.out").exists());
    let (legacy_meta, _) = service
        .get_run_result_meta(&scen.scenario_id, &summary_run.run.run_id)
        .unwrap();
    assert!(!legacy_meta.has_chunks);
    let (legacy_series, _) = service
        .get_run_result_series(
            &scen.scenario_id,
            &summary_run.run.run_id,
            "pressure_mpa",
            "10",
        )
        .unwrap();
    assert!(!legacy_series.points.is_empty());

    // 2. Interactive mode with preserve_raw_output=false writes chunks BEFORE deleting model.out.
    let interactive_opts = RunOptions {
        output_plan: Some(OutputPlan {
            mode: OutputMode::Interactive,
            selection: ElementSelection::All,
            retention: RetentionPolicy::R0,
            preserve_raw_output: false,
            report_interval: DurationSeconds(3600.0),
            metrics: vec![Metric::Pressure, Metric::Velocity],
        }),
        force_rerun: true,
        ..RunOptions::default()
    };
    let inter_run = service
        .run_scenario(
            &scen.scenario_id,
            &interactive_opts,
            &RuleSet::cn_gb_baseline(),
            &PriceBook::sample_reference(),
            &PipeCatalog::default(),
        )
        .unwrap();
    let inter_dir = PathBuf::from(inter_run.run.artifact_dir.as_deref().unwrap());
    assert!(inter_dir.join(RESULT_INDEX_FILENAME).is_file());
    assert!(inter_dir.join(RESULT_CHUNKS_FILENAME).is_file());
    assert!(!inter_dir.join("model.out").exists());

    // 3. Active reader pinning prevents retention from touching pinned run.
    let _pin = service.result_store().pin_run(&inter_run.run.run_id);
    service
        .set_retention_config(RetentionConfig {
            r1_keep_per_scenario: 0,
            r1_max_raw_bytes: 0,
        })
        .unwrap();
    let report = service.enforce_retention().unwrap();
    assert!(!report.pruned_runs.contains(&inter_run.run.run_id));

    // 4. Corrupted results.idx (mismatched chunk kind/length) fails closed on read AND forces cache miss.
    drop(_pin);
    let idx_path = inter_dir.join(RESULT_INDEX_FILENAME);
    let mut idx_val: serde_json::Value =
        serde_json::from_slice(&fs::read(&idx_path).unwrap()).unwrap();
    idx_val["chunks"][0]["element_kind"] = serde_json::json!("link");
    fs::write(&idx_path, serde_json::to_vec(&idx_val).unwrap()).unwrap();
    let fresh = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    assert!(
        fresh
            .get_run_result_slice(
                &scen.scenario_id,
                &inter_run.run.run_id,
                "pressure_mpa",
                0,
                1
            )
            .is_err(),
        "corrupted results.idx element_kind must fail closed"
    );
    let rerun = fresh
        .run_scenario(
            &scen.scenario_id,
            &RunOptions {
                force_rerun: false,
                ..interactive_opts
            },
            &RuleSet::cn_gb_baseline(),
            &PriceBook::sample_reference(),
            &PipeCatalog::default(),
        )
        .unwrap();
    assert!(
        rerun.run.cache_hit_source_run_id.is_none(),
        "corrupted cached chunks must be treated as cache miss, not copied"
    );
    assert!(
        fresh
            .get_run_result_slice(&scen.scenario_id, &rerun.run.run_id, "pressure_mpa", 0, 1)
            .is_ok()
    );
}

#[test]
fn p0a_swmm_reordered_outfall_storage_maps_1_to_1_to_hwg1() {
    let root = TempWorkspace::new("p0a-swmm-order");
    // Construct a self-contained runnable SWMM model where [OUTFALLS] appears BEFORE [STORAGE],
    // creating an exact native-vs-HWG1 node index inversion:
    //   SWMM native order: [MH1, MH2, MH3, OUT1, ST1]
    //   HWG1 kind order:   [MH1, MH2, MH3, ST1, OUT1]
    // with distinct hydraulic depth on ST1 vs OUT1 so misalignment is immediately detectable.
    let reordered_inp = root.path().join("swmm_outfall_before_storage.inp");
    let content = "\
[TITLE]
SWMM outfall-before-storage index remap regression

[OPTIONS]
FLOW_UNITS           CMS
INFILTRATION         HORTON
FLOW_ROUTING         DYNWAVE
START_DATE           01/01/2024
START_TIME           00:00:00
REPORT_START_DATE    01/01/2024
REPORT_START_TIME    00:00:00
END_DATE             01/01/2024
END_TIME             02:00:00
REPORT_STEP          00:15:00
WET_STEP             00:05:00
DRY_STEP             00:05:00
ROUTING_STEP         10

[JUNCTIONS]
MH1   10.0  3.0  0  0  0
MH2   9.2   3.0  0  0  0
MH3   8.4   3.0  0  0  0

[OUTFALLS]
OUT1  6.0   FREE

[STORAGE]
ST1   7.4   4.0  0.5  FUNCTIONAL  100  0  0  0  0

[CONDUITS]
C1    MH1   MH2   100  0.013  0  0  0  0
C2    MH2   MH3   100  0.013  0  0  0  0
C3    MH3   ST1   100  0.013  0  0  0  0
C4    ST1   OUT1  100  0.013  0  0  0  0

[XSECTIONS]
C1    CIRCULAR  0.6  0  0  0  1
C2    CIRCULAR  0.6  0  0  0  1
C3    CIRCULAR  0.6  0  0  0  1
C4    CIRCULAR  0.6  0  0  0  1

[INFLOWS]
MH1   FLOW  \"\"  FLOW  1.0  1.0  0.12

[COORDINATES]
MH1   0     0
MH2   100   0
MH3   200   0
ST1   300   0
OUT1  400   0

[REPORT]
INPUT      NO
CONTROLS   NO
SUBCATCHMENTS NONE
NODES ALL
LINKS ALL
";
    fs::write(&reordered_inp, content).unwrap();
    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let (_, scen) = service
        .create_project_from_inp(
            "swmm-urban-order",
            &reordered_inp,
            ScenarioType::DrainageCheck,
            "",
        )
        .unwrap();

    // HWG1 orders nodes by kind (Junction -> Storage -> Outfall): [MH1, MH2, MH3, ST1, OUT1],
    // while SWMM native order in swmm_urban_drainage.inp is [MH1, MH2, MH3, OUT1, ST1].
    let (geom_bytes, _) = service
        .get_scenario_network_geometry(&scen.scenario_id)
        .unwrap();
    let decoded_geom = hydro_host::network_binary::decode_geometry_v1(&geom_bytes).unwrap();
    let st1_geom_idx = decoded_geom
        .node_ids
        .iter()
        .position(|id| id == "ST1")
        .expect("ST1 in HWG1");
    let out1_geom_idx = decoded_geom
        .node_ids
        .iter()
        .position(|id| id == "OUT1")
        .expect("OUT1 in HWG1");
    assert_eq!(st1_geom_idx, 3);
    assert_eq!(out1_geom_idx, 4);

    let run = service
        .run_scenario(
            &scen.scenario_id,
            &RunOptions {
                force_rerun: true,
                ..RunOptions::default()
            },
            &RuleSet::cn_gb_baseline(),
            &PriceBook::sample_reference(),
            &PipeCatalog::default(),
        )
        .unwrap();

    let (rmeta, _) = service
        .get_run_result_meta(&scen.scenario_id, &run.run.run_id)
        .unwrap();
    assert!(rmeta.has_chunks);
    assert_eq!(rmeta.node_count as usize, decoded_geom.node_ids.len());

    // Read raw SwmmFacts directly and verify native order indeed differs from HWG1 order.
    let facts_path = PathBuf::from(run.run.facts_path.as_deref().unwrap());
    let raw_facts: hydro_host::protocol::SwmmFacts =
        serde_json::from_slice(&fs::read(&facts_path).unwrap()).unwrap();
    let st1_native_idx = raw_facts
        .node_ids
        .iter()
        .position(|id| id == "ST1")
        .unwrap();
    let out1_native_idx = raw_facts
        .node_ids
        .iter()
        .position(|id| id == "OUT1")
        .unwrap();
    assert_eq!(out1_native_idx, 3);
    assert_eq!(st1_native_idx, 4);

    let len_scale = if raw_facts.length_unit.eq_ignore_ascii_case("ft") {
        hydro_domain::units::FOOT_M
    } else {
        1.0
    };
    let expected_st1_depth = raw_facts.node_max_depth[st1_native_idx].map(|v| v * len_scale);
    let expected_out1_depth = raw_facts.node_max_depth[out1_native_idx].map(|v| v * len_scale);
    assert_eq!(rmeta.summary.node_primary[st1_geom_idx], expected_st1_depth);
    assert_eq!(
        rmeta.summary.node_primary[out1_geom_idx],
        expected_out1_depth
    );

    // Verify HWR1 slice values at HWG1 indices match result-series for EVERY node across ALL frames.
    let (slice_bytes, _) = service
        .get_run_result_slice(
            &scen.scenario_id,
            &run.run.run_id,
            "depth_m",
            0,
            rmeta.frame_count,
        )
        .unwrap();
    let slice = decode_slice_v1(&slice_bytes).unwrap();
    assert_eq!(
        slice.meta.element_count as usize,
        decoded_geom.node_ids.len()
    );
    for (g_idx, id) in decoded_geom.node_ids.iter().enumerate() {
        let (series, _) = service
            .get_run_result_series(&scen.scenario_id, &run.run.run_id, "depth_m", id)
            .unwrap();
        assert_eq!(series.points.len(), rmeta.frame_count as usize);
        for (f, pt) in series.points.iter().enumerate() {
            let sv = slice.get(f, g_idx);
            match (sv, pt.value) {
                (None, None) => {}
                (Some(a), Some(b)) => assert!(
                    (f64::from(a) - b).abs() < 1e-5,
                    "node {id} (geom_idx={g_idx}) frame {f}: slice={a} vs series={b}"
                ),
                other => panic!("node {id} frame {f} validity mismatch: {other:?}"),
            }
        }
    }
}

#[test]
fn p0b_same_length_corrupt_bin_and_bad_index_variants_fail_closed() {
    let root = TempWorkspace::new("p0b-corrupt-cache");
    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let (_, scen) = service
        .create_project_from_inp(
            "p0b-net1",
            &fixture("0a2/Net1.inp"),
            ScenarioType::Normal,
            "",
        )
        .unwrap();
    let opts = RunOptions {
        force_rerun: true,
        ..RunOptions::default()
    };
    let run1 = service
        .run_scenario(
            &scen.scenario_id,
            &opts,
            &RuleSet::cn_gb_baseline(),
            &PriceBook::sample_reference(),
            &PipeCatalog::default(),
        )
        .unwrap();
    let art_dir = PathBuf::from(run1.run.artifact_dir.as_deref().unwrap());
    let bin_path = art_dir.join(RESULT_CHUNKS_FILENAME);
    let idx_path = art_dir.join(RESULT_INDEX_FILENAME);
    let orig_bin = fs::read(&bin_path).unwrap();
    let orig_idx = fs::read(&idx_path).unwrap();

    // 1. Same-length bit flip in results.bin MUST cause cache miss (NOT reused).
    let mut flipped = orig_bin.clone();
    flipped[0] ^= 0xFF;
    assert_eq!(flipped.len(), orig_bin.len());
    fs::write(&bin_path, &flipped).unwrap();

    let fresh = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let run2 = fresh
        .run_scenario(
            &scen.scenario_id,
            &RunOptions {
                force_rerun: false,
                ..opts.clone()
            },
            &RuleSet::cn_gb_baseline(),
            &PriceBook::sample_reference(),
            &PipeCatalog::default(),
        )
        .unwrap();
    assert!(
        run2.run.cache_hit_source_run_id.is_none(),
        "same-length corrupted results.bin must NOT hit cache"
    );
    assert!(
        fresh
            .get_run_result_slice(&scen.scenario_id, &run2.run.run_id, "pressure_mpa", 0, 1)
            .is_ok()
    );

    // 2. Negative index variants: duplicate chunk, hole (missing chunk), overlapping range, wrong model_hash.
    let base_idx: hydro_host::protocol::ResultIndex = serde_json::from_slice(&orig_idx).unwrap();
    let bin_len = orig_bin.len() as u64;

    // 2a. Duplicate chunk
    let mut dup_idx = base_idx.clone();
    dup_idx.chunks.push(dup_idx.chunks[0].clone());
    assert!(
        hydro_host::result_store::validate_result_index(&dup_idx, bin_len).is_err(),
        "duplicate chunk must be rejected"
    );

    // 2b. Hole (missing chunk)
    let mut hole_idx = base_idx.clone();
    hole_idx.chunks.remove(0);
    assert!(
        hydro_host::result_store::validate_result_index(&hole_idx, bin_len).is_err(),
        "coverage hole must be rejected"
    );

    // 2c. Wrong model_hash fails closed
    fs::write(&bin_path, &orig_bin).unwrap();
    let mut wrong_model = base_idx.clone();
    wrong_model.model_hash =
        "blake3:0000000000000000000000000000000000000000000000000000000000000000".to_owned();
    fs::write(&idx_path, serde_json::to_vec(&wrong_model).unwrap()).unwrap();
    let fresh2 = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    assert!(
        fresh2
            .get_run_result_meta(&scen.scenario_id, &run1.run.run_id)
            .is_err(),
        "mismatched model_hash in results.idx must fail closed"
    );
}

#[test]
fn p0e_specific_gravity_non_unity_matches_across_legacy_json_and_chunks() {
    let root = TempWorkspace::new("p0e-sg");
    let sg_inp = root.path().join("net1_sg12.inp");
    // Use LPS (pressure in Meters of head) + SPECIFIC GRAVITY 1.2 so pressure_mpa scales by 1.2x.
    let content = "\
[TITLE]
SG 1.2 test
[JUNCTIONS]
J1 0 10
[RESERVOIRS]
R1 50
[PIPES]
P1 R1 J1 100 300 120 0 Open
[COORDINATES]
R1 0 0
J1 100 0
[OPTIONS]
UNITS LPS
HEADLOSS H-W
SPECIFIC GRAVITY 1.2
[TIMES]
DURATION 2:00
HYDRAULIC TIMESTEP 1:00
REPORT TIMESTEP 1:00
[END]
";
    fs::write(&sg_inp, content).unwrap();
    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let (_, scen) = service
        .create_project_from_inp("sg-12", &sg_inp, ScenarioType::Normal, "")
        .unwrap();

    // 1. Run with Interactive (generates chunks)
    let chunk_run = service
        .run_scenario(
            &scen.scenario_id,
            &RunOptions {
                force_rerun: true,
                ..RunOptions::default()
            },
            &RuleSet::cn_gb_baseline(),
            &PriceBook::sample_reference(),
            &PipeCatalog::default(),
        )
        .unwrap();

    // 2. Run with Summary (legacy facts.json path without chunks)
    let legacy_run = service
        .run_scenario(
            &scen.scenario_id,
            &RunOptions {
                output_plan: Some(OutputPlan {
                    mode: OutputMode::Summary,
                    selection: ElementSelection::All,
                    retention: RetentionPolicy::R0,
                    preserve_raw_output: false,
                    report_interval: DurationSeconds(3600.0),
                    metrics: vec![Metric::Pressure],
                }),
                force_rerun: true,
                ..RunOptions::default()
            },
            &RuleSet::cn_gb_baseline(),
            &PriceBook::sample_reference(),
            &PipeCatalog::default(),
        )
        .unwrap();

    let (chunk_meta, _) = service
        .get_run_result_meta(&scen.scenario_id, &chunk_run.run.run_id)
        .unwrap();
    let (legacy_meta, _) = service
        .get_run_result_meta(&scen.scenario_id, &legacy_run.run.run_id)
        .unwrap();
    assert!(chunk_meta.has_chunks);
    assert!(!legacy_meta.has_chunks);

    // JSON network-view path
    let (json_view, _) = service
        .get_scenario_network_view_timed(&scen.scenario_id)
        .unwrap();
    let j1_json_min_p = json_view
        .nodes
        .iter()
        .find(|n| n.id == "J1")
        .and_then(|n| n.min_pressure_mpa)
        .expect("J1 pressure in JSON view");

    // Expected ~50 m head * 1.2 SG * 9.80665 kPa/m / 1000 ≈ 0.588 MPa (NOT ~0.490 MPa for SG=1.0).
    assert!(
        j1_json_min_p > 0.55,
        "expected SG=1.2 pressure > 0.55 MPa, got {j1_json_min_p}"
    );
    let chunk_j1 = chunk_meta.summary.node_primary[0].unwrap();
    let legacy_j1 = legacy_meta.summary.node_primary[0].unwrap();
    assert!(
        (chunk_j1 - j1_json_min_p).abs() < 1e-4,
        "chunk summary {chunk_j1} != JSON {j1_json_min_p}"
    );
    assert!(
        (legacy_j1 - j1_json_min_p).abs() < 1e-4,
        "legacy summary {legacy_j1} != JSON {j1_json_min_p}"
    );

    let (chunk_series, _) = service
        .get_run_result_series(
            &scen.scenario_id,
            &chunk_run.run.run_id,
            "pressure_mpa",
            "J1",
        )
        .unwrap();
    let (legacy_series, _) = service
        .get_run_result_series(
            &scen.scenario_id,
            &legacy_run.run.run_id,
            "pressure_mpa",
            "J1",
        )
        .unwrap();
    assert_eq!(chunk_series.points.len(), legacy_series.points.len());
    for (cp, lp) in chunk_series.points.iter().zip(&legacy_series.points) {
        let a = cp.value.unwrap();
        let b = lp.value.unwrap();
        assert!(
            (a - b).abs() < 1e-4,
            "SG=1.2 series mismatch at t={}: chunk={a} vs legacy={b}",
            cp.time_seconds
        );
    }
}

#[test]
fn p0b1_swapped_dda_and_pda_chunk_artifacts_fail_closed_on_read_and_cache() {
    let root = TempWorkspace::new("p0b1-swap-dda-pda");
    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let (_, scen) = service
        .create_project_from_inp(
            "swap-dda-pda",
            &fixture("0a2/Net1.inp"),
            ScenarioType::Normal,
            "",
        )
        .unwrap();

    // Run 1: DDA
    let dda_opts = RunOptions {
        force_rerun: true,
        pda: None,
        ..RunOptions::default()
    };
    let dda_run = service
        .run_scenario(
            &scen.scenario_id,
            &dda_opts,
            &RuleSet::cn_gb_baseline(),
            &PriceBook::sample_reference(),
            &PipeCatalog::default(),
        )
        .unwrap();

    // Run 2: same model_hash, different PDA parameters -> distinct simulation_key & distinct results.idx digest
    let pda_opts = RunOptions {
        force_rerun: true,
        pda: Some(hydro_host::protocol::PdaConfig {
            minimum_pressure: 0.0,
            required_pressure: 500.0,
            pressure_exponent: 0.5,
            pressure_unit: hydro_domain::units::PressureUnit::Psi,
        }),
        ..RunOptions::default()
    };
    let pda_run = service
        .run_scenario(
            &scen.scenario_id,
            &pda_opts,
            &RuleSet::cn_gb_baseline(),
            &PriceBook::sample_reference(),
            &PipeCatalog::default(),
        )
        .unwrap();

    let dda_dir = PathBuf::from(dda_run.run.artifact_dir.as_deref().unwrap());
    let pda_dir = PathBuf::from(pda_run.run.artifact_dir.as_deref().unwrap());
    let dda_manifest: hydro_host::protocol::Manifest =
        serde_json::from_str(dda_run.run.manifest_json.as_deref().unwrap()).unwrap();
    let pda_manifest: hydro_host::protocol::Manifest =
        serde_json::from_str(pda_run.run.manifest_json.as_deref().unwrap()).unwrap();
    assert_eq!(dda_manifest.model_hash, pda_manifest.model_hash);
    assert_ne!(dda_manifest.simulation_key, pda_manifest.simulation_key);
    assert_ne!(
        dda_manifest.result_index_blake3,
        pda_manifest.result_index_blake3
    );

    // Swap BOTH valid results.idx + results.bin from PDA run into DDA run's directory.
    fs::copy(
        pda_dir.join(RESULT_INDEX_FILENAME),
        dda_dir.join(RESULT_INDEX_FILENAME),
    )
    .unwrap();
    fs::copy(
        pda_dir.join(RESULT_CHUNKS_FILENAME),
        dda_dir.join(RESULT_CHUNKS_FILENAME),
    )
    .unwrap();

    let fresh = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    assert!(
        fresh
            .get_run_result_meta(&scen.scenario_id, &dda_run.run.run_id)
            .is_err(),
        "swapped PDA results.idx+results.bin under DDA run must fail closed on result-meta"
    );
    assert!(
        fresh
            .get_run_result_slice(&scen.scenario_id, &dda_run.run.run_id, "pressure_mpa", 0, 1)
            .is_err(),
        "swapped PDA results.idx+results.bin under DDA run must fail closed on result-slice"
    );

    // Attempting cache reuse for DDA must treat swapped artifacts as cache miss and re-solve cleanly.
    let rerun = fresh
        .run_scenario(
            &scen.scenario_id,
            &RunOptions {
                force_rerun: false,
                ..dda_opts
            },
            &RuleSet::cn_gb_baseline(),
            &PriceBook::sample_reference(),
            &PipeCatalog::default(),
        )
        .unwrap();
    assert!(
        rerun.run.cache_hit_source_run_id.is_none(),
        "swapped PDA chunks in DDA cache candidate must force cache miss"
    );
    assert!(
        fresh
            .get_run_result_slice(&scen.scenario_id, &rerun.run.run_id, "pressure_mpa", 0, 1)
            .is_ok()
    );
}

#[test]
fn p0d8_long_series_single_element_read_streams_column_and_keeps_checksum() {
    use hydro_host::protocol::{
        CHUNK_CODEC_RAW_LE_F32, Engine, RESULT_INDEX_SCHEMA_VERSION, ResultChunkEntry,
        ResultElementKind, ResultIndex, ResultMetricSpec, ResultSummaryArrays, hash,
    };
    use hydro_host::result_store::ResultStore;

    let root = TempWorkspace::new("p0d8-long-series");
    let frames = 256usize;
    let elements = 512usize;
    let time_chunk_frames = 16u32;
    let target_elem = 123usize;
    let target_id = format!("N{target_elem}");
    let metric_names = ["pressure_mpa", "velocity_ms"];

    let expected = |metric_idx: usize, frame: usize, elem: usize| -> Option<f32> {
        let key = frame * 31 + elem * 17 + metric_idx * 7;
        if key.is_multiple_of(23) || key.is_multiple_of(31) {
            // First case: validity bit 0 + NaN. Second case: validity bit 1 + NaN
            // must also be treated as missing (never coerced or returned non-finite).
            None
        } else {
            Some(frame as f32 * 0.5 + elem as f32 * 0.25 + metric_idx as f32)
        }
    };

    let mut bin = Vec::new();
    let mut chunks = Vec::new();
    let mut window_start = 0usize;
    while window_start < frames {
        let frame_count = (frames - window_start).min(time_chunk_frames as usize);
        for (metric_idx, metric) in metric_names.iter().enumerate() {
            let cells = frame_count * elements;
            let bitmap_bytes = cells.div_ceil(8);
            let aligned_bitmap = (bitmap_bytes + 3) & !3;
            let mut payload = vec![0u8; aligned_bitmap + cells * 4];
            let mut cursor = aligned_bitmap;
            for f in 0..frame_count {
                for e in 0..elements {
                    let cell = f * elements + e;
                    let frame = window_start + f;
                    let value = match expected(metric_idx, frame, e) {
                        Some(v) => {
                            payload[cell >> 3] |= 1u8 << (cell & 7);
                            v
                        }
                        None => {
                            if (frame * 31 + e * 17 + metric_idx * 7).is_multiple_of(31) {
                                payload[cell >> 3] |= 1u8 << (cell & 7);
                            }
                            f32::NAN
                        }
                    };
                    payload[cursor..cursor + 4].copy_from_slice(&value.to_le_bytes());
                    cursor += 4;
                }
            }
            let offset = bin.len() as u64;
            let stored_length = payload.len() as u64;
            let digest = hash(&payload);
            bin.extend_from_slice(&payload);
            chunks.push(ResultChunkEntry {
                metric: (*metric).to_owned(),
                element_kind: ResultElementKind::Node,
                frame_start: window_start as u32,
                frame_count: frame_count as u32,
                element_start: 0,
                element_count: elements as u32,
                offset,
                stored_length,
                decoded_length: stored_length,
                codec: CHUNK_CODEC_RAW_LE_F32.to_owned(),
                blake3: digest,
                covered_count: elements as u32,
                applicable_count: elements as u32,
            });
        }
        window_start += frame_count;
    }
    fs::write(root.path().join(RESULT_CHUNKS_FILENAME), &bin).unwrap();
    let index = ResultIndex {
        schema_version: RESULT_INDEX_SCHEMA_VERSION,
        engine: Engine::Epanet,
        model_hash: "blake3:p0d8".to_owned(),
        report_start_seconds: 0,
        report_step_seconds: 3600,
        time_seconds: (0..frames).map(|i| i as i64 * 3600).collect(),
        time_chunk_frames,
        spatial_chunk_elements: elements as u32,
        node_ids: (0..elements).map(|i| format!("N{i}")).collect(),
        link_ids: Vec::new(),
        metrics: metric_names
            .iter()
            .map(|metric| ResultMetricSpec {
                metric: (*metric).to_owned(),
                unit: "u".to_owned(),
                element_kind: ResultElementKind::Node,
                source: ExtremeSource::ReportStepExtreme,
                element_count: elements as u32,
                covered_count: elements as u32,
                applicable_count: elements as u32,
            })
            .collect(),
        chunks,
        summary: ResultSummaryArrays::default(),
    };
    fs::write(
        root.path().join(RESULT_INDEX_FILENAME),
        serde_json::to_vec(&index).unwrap(),
    )
    .unwrap();

    let check_series = |series: &hydro_host::result_store::ElementSeriesResponse| {
        assert_eq!(series.points.len(), frames);
        assert_eq!(series.element_id, target_id);
        for (f, point) in series.points.iter().enumerate() {
            let want = expected(0, f, target_elem).map(f64::from);
            match (point.value, want) {
                (None, None) => {}
                (Some(a), Some(b)) => assert!((a - b).abs() < 1e-6, "frame {f}: {a} vs {b}"),
                other => panic!("frame {f} validity mismatch: {other:?}"),
            }
        }
    };

    // Cold single-element read streams and verifies chunks without caching full decoded chunks.
    let store = ResultStore::new(64 * 1024 * 1024);
    let cold = store
        .read_element_series(
            "p0d8-scenario",
            "p0d8-run",
            root.path(),
            None,
            None,
            None,
            "pressure_mpa",
            &target_id,
        )
        .unwrap();
    check_series(&cold);
    let cached_after_cold = store.cached_bytes();
    let expected_cached_bytes = frames * 8 * std::mem::size_of::<Option<f32>>()
        + frames.div_ceil(time_chunk_frames as usize) * 64;
    let one_time_chunk_raw_f32_bytes = time_chunk_frames as usize * elements * 4;
    // Each time chunk holds eight columns plus 64 bytes of cache accounting.
    assert_eq!(
        cached_after_cold, expected_cached_bytes,
        "single-element series must cache exactly one 8-column group per time chunk: cached={cached_after_cold}, expected={expected_cached_bytes}"
    );
    assert!(
        cached_after_cold < one_time_chunk_raw_f32_bytes,
        "cached column groups must stay smaller than one full time chunk of raw floats: cached={cached_after_cold}, one_chunk={one_time_chunk_raw_f32_bytes}"
    );

    // Warm repeated read uses the compact column cache and matches the cold result.
    let warm = store
        .read_element_series(
            "p0d8-scenario",
            "p0d8-run",
            root.path(),
            None,
            None,
            None,
            "pressure_mpa",
            &target_id,
        )
        .unwrap();
    check_series(&warm);
    assert_eq!(warm.points, cold.points);
    assert_eq!(store.cached_bytes(), cached_after_cold);

    // Mixing a cached full chunk (from slice read) with streamed chunks stays consistent.
    let mixed_store = ResultStore::new(64 * 1024 * 1024);
    let geom_nodes: Vec<String> = (0..elements).map(|i| format!("N{i}")).collect();
    let slice_wire = mixed_store
        .read_slice_v1(
            "p0d8-scenario",
            "p0d8-run",
            "geom-hash",
            root.path(),
            None,
            None,
            None,
            &geom_nodes,
            &[],
            false,
            "pressure_mpa",
            0,
            1,
        )
        .unwrap();
    let decoded_slice = decode_slice_v1(&slice_wire).unwrap();
    assert_eq!(
        decoded_slice.get(0, target_elem),
        expected(0, 0, target_elem)
    );
    let mixed = mixed_store
        .read_element_series(
            "p0d8-scenario",
            "p0d8-run",
            root.path(),
            None,
            None,
            None,
            "pressure_mpa",
            &target_id,
        )
        .unwrap();
    check_series(&mixed);

    // Any payload byte tampering must still fail closed via BLAKE3 checksum verification.
    let bin_path = root.path().join(RESULT_CHUNKS_FILENAME);
    let mut tampered = fs::read(&bin_path).unwrap();
    let first_chunk_payload_byte = (index.chunks[0].offset as usize) + 4;
    tampered[first_chunk_payload_byte] ^= 0xFF;
    fs::write(&bin_path, &tampered).unwrap();
    let fresh = ResultStore::new(64 * 1024 * 1024);
    let err = fresh
        .read_element_series(
            "p0d8-scenario",
            "p0d8-run",
            root.path(),
            None,
            None,
            None,
            "pressure_mpa",
            &target_id,
        )
        .unwrap_err();
    assert!(
        err.to_string().contains("checksum"),
        "expected checksum error, got: {err}"
    );
}
