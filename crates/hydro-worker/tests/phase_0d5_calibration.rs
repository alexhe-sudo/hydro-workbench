//! Phase 0D5 calibration acceptance tests with the built-in fixtures and the
//! real local worker: EPANET + SWMM success series, wrong native units, same-id
//! node/pipe distinguished by metric, cross-run identity, 20,000-row long
//! series (real long runs, exact CSV byte/count boundaries and over-limit) and
//! large-magnitude values.
#![cfg(windows)]

use hydro_domain::catalog::PipeCatalog;
use hydro_domain::cost::PriceBook;
use hydro_domain::rules::{RuleSet, ScenarioType};
use hydro_host::application::calibration::{
    CalibrationRequest, MAX_CALIBRATION_CSV_BYTES, MAX_CALIBRATION_OBSERVATIONS,
};
use hydro_host::application::{AppError, RunOptions, WorkspaceService};
use hydro_host::result_store::ResultMeta;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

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
        let base = repo_root()
            .join("target")
            .join("tmp")
            .join("d5-D3")
            .join("work");
        fs::create_dir_all(&base).unwrap();
        let path = base.join(format!(
            "0d5-cal-{case}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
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

fn build_csv(rows: &[(i64, f64)]) -> String {
    let mut text = String::from("time_seconds,value\n");
    for (time, value) in rows {
        text.push_str(&format!("{time},{value:?}\n"));
    }
    text
}

fn request_for(
    meta: &ResultMeta,
    metric: &str,
    element_id: &str,
    unit: &str,
    csv: String,
) -> CalibrationRequest {
    CalibrationRequest {
        project_id: meta.project_id.clone(),
        scenario_id: meta.scenario_id.clone(),
        run_id: meta.run_id.clone(),
        model_hash: meta.model_hash.clone(),
        metric: metric.to_owned(),
        element_id: element_id.to_owned(),
        unit: unit.to_owned(),
        csv,
    }
}

fn approx(actual: f64, expected: f64, tolerance: f64) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "expected {expected}, got {actual} (tolerance {tolerance})"
    );
}

fn expected_stats(observed: &[f64], simulated: &[f64]) -> (f64, f64, Option<f64>) {
    let n = observed.len() as f64;
    let mean_obs = observed.iter().sum::<f64>() / n;
    let errors: Vec<f64> = observed
        .iter()
        .zip(simulated.iter())
        .map(|(o, s)| s - o)
        .collect();
    let bias = errors.iter().sum::<f64>() / n;
    let rmse = (errors.iter().map(|e| e * e).sum::<f64>() / n).sqrt();
    let denom: f64 = observed.iter().map(|o| (o - mean_obs).powi(2)).sum();
    let numer: f64 = errors.iter().map(|e| e * e).sum();
    let nse = if denom == 0.0 {
        None
    } else {
        Some(1.0 - numer / denom)
    };
    (bias, rmse, nse)
}

fn finite_points(series: &hydro_host::result_store::ElementSeriesResponse) -> Vec<(i64, f64)> {
    series
        .points
        .iter()
        .filter_map(|point| point.value.map(|value| (point.time_seconds, value)))
        .collect()
}

fn run_inp(
    service: &WorkspaceService,
    name: &str,
    inp: &Path,
    scenario_type: ScenarioType,
    options: &RunOptions,
) -> (String, String, String) {
    let (project, scenario) = service
        .create_project_from_inp(name, inp, scenario_type, "")
        .unwrap();
    let result = service
        .run_scenario(
            &scenario.scenario_id,
            options,
            &RuleSet::cn_gb_baseline(),
            &PriceBook::sample_reference(),
            &PipeCatalog::default(),
        )
        .unwrap_or_else(|error| panic!("run {name} failed: {error:?}"));
    assert_eq!(
        result.run.status, "success",
        "run {name} status={} error={:?}",
        result.run.status, result.run.error_message
    );
    (project.project_id, scenario.scenario_id, result.run.run_id)
}

fn long_epanet_inp() -> String {
    String::from(
        "[TITLE]\n\
         0D5 long EPANET series (20000 hourly report periods)\n\
         \n\
         [JUNCTIONS]\n\
         J1 0 5 PAT\n\
         \n\
         [RESERVOIRS]\n\
         R1 60\n\
         \n\
         [PIPES]\n\
         P1 R1 J1 1000 150 130 0 Open\n\
         \n\
         [PATTERNS]\n\
         PAT 0.5 0.9 1.3 1.7\n\
         \n\
         [OPTIONS]\n\
          UNITS LPS\n\
          HEADLOSS H-W\n\
          DEMAND MODEL DDA\n\
         \n\
         [TIMES]\n\
          Duration 19999:00\n\
          Hydraulic Timestep 1:00\n\
          Pattern Timestep 1:00\n\
          Pattern Start 0:00\n\
          Report Timestep 1:00\n\
          Report Start 0:00\n\
         \n\
         [COORDINATES]\n\
         R1 0 0\n\
         J1 1000 0\n\
         \n\
         [END]\n",
    )
}

fn long_swmm_inp() -> String {
    String::from(
        "[TITLE]\n\
         0D5 long SWMM series (20000 five-second report periods)\n\
         \n\
         [OPTIONS]\n\
         FLOW_UNITS CMS\n\
         FLOW_ROUTING STEADY\n\
         START_DATE 01/01/2024\n\
         END_DATE 01/02/2024\n\
         END_TIME 03:46:40\n\
         REPORT_STEP 00:00:05\n\
         ROUTING_STEP 5\n\
         THREADS 1\n\
         \n\
         [JUNCTIONS]\n\
         J1 1 2\n\
         \n\
         [OUTFALLS]\n\
         OUT 0 FREE NO\n\
         \n\
         [CONDUITS]\n\
         C1 J1 OUT 100 0.013 0 0 0 0\n\
         \n\
         [XSECTIONS]\n\
         C1 CIRCULAR 0.6 0 0 0 1\n\
         \n\
         [INFLOWS]\n\
         J1 FLOW TS1 FLOW 1.0 1.0\n\
         \n\
         [TIMESERIES]\n\
         TS1 00:00 0.05\n\
         TS1 06:00 0.15\n\
         TS1 12:00 0.08\n\
         TS1 18:00 0.18\n\
         TS1 24:00 0.05\n\
         TS1 30:00 0.12\n\
         \n\
         [REPORT]\n\
         CONTINUITY YES\n\
         NODES ALL\n\
         LINKS ALL\n",
    )
}

/// Runs one real long simulation, feeds the 20,000 matching observations with a
/// deterministic 5% perturbation, and checks exact count/byte boundaries plus
/// the 20,001-row over-limit rejection.
fn long_series_acceptance(
    case: &str,
    name: &str,
    inp_text: &str,
    scenario_type: ScenarioType,
    target: (&str, &str, &str),
    expected_periods: usize,
) {
    let (metric, element_id, unit) = target;
    let root = TempWorkspace::new(case);
    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let inp_path = root.path().join(format!("{case}.inp"));
    fs::write(&inp_path, inp_text).unwrap();

    let t_run = Instant::now();
    let (_project_id, scenario_id, run_id) = run_inp(
        &service,
        name,
        &inp_path,
        scenario_type,
        &RunOptions::default(),
    );
    let run_ms = t_run.elapsed().as_secs_f64() * 1000.0;

    let (meta, _) = service.get_run_result_meta(&scenario_id, &run_id).unwrap();
    let t_series = Instant::now();
    let (series, _) = service
        .get_run_result_series(&scenario_id, &run_id, metric, element_id)
        .unwrap();
    let series_ms = t_series.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(series.unit, unit);
    assert_eq!(series.points.len(), expected_periods);
    let finite = finite_points(&series);
    assert_eq!(
        finite.len(),
        expected_periods,
        "all report periods must be finite"
    );
    assert!(
        finite.windows(2).all(|pair| pair[0].0 < pair[1].0),
        "timestamps must be strictly ascending"
    );
    let min_v = finite.iter().map(|(_, v)| *v).fold(f64::INFINITY, f64::min);
    let max_v = finite
        .iter()
        .map(|(_, v)| *v)
        .fold(f64::NEG_INFINITY, f64::max);
    assert!(
        max_v - min_v > 1e-6,
        "long series should not be constant: min={min_v} max={max_v}"
    );

    let mean_sim = finite.iter().map(|(_, v)| *v).sum::<f64>() / expected_periods as f64;
    let rows: Vec<(i64, f64)> = finite
        .iter()
        .map(|(time, sim)| (*time, 0.95 * sim + 0.05 * mean_sim))
        .collect();
    let obs: Vec<f64> = rows.iter().map(|(_, v)| *v).collect();
    let sims: Vec<f64> = finite.iter().map(|(_, v)| *v).collect();
    let (exp_bias, exp_rmse, exp_nse) = expected_stats(&obs, &sims);

    let csv = build_csv(&rows);
    assert!(
        csv.len() < MAX_CALIBRATION_CSV_BYTES,
        "base 20000-row csv {} bytes must fit",
        csv.len()
    );

    let t_compare = Instant::now();
    let response = service
        .compare_observations(&request_for(&meta, metric, element_id, unit, csv.clone()))
        .unwrap();
    let compare_ms = t_compare.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(response.matched_count, MAX_CALIBRATION_OBSERVATIONS);
    assert_eq!(response.observation_count, MAX_CALIBRATION_OBSERVATIONS);
    assert_eq!(response.points.len(), expected_periods);
    assert_eq!(response.metric, metric);
    assert_eq!(response.element_id, element_id);
    assert_eq!(response.unit, unit);
    assert!(response.source_hash.starts_with("blake3:"));
    approx(response.bias, exp_bias, 1e-9);
    approx(response.rmse, exp_rmse, 1e-9);
    approx(
        response.nse.expect("varying series has nse"),
        exp_nse.unwrap(),
        1e-9,
    );
    assert!(response.rmse > 0.0 && response.rmse.is_finite());
    let first = response.points.first().unwrap();
    let last = response.points.last().unwrap();
    assert_eq!(first.time_seconds, finite[0].0);
    assert_eq!(last.time_seconds, finite[expected_periods - 1].0);
    assert!(first.observed.is_some() && first.simulated.is_some());
    assert!(last.observed.is_some() && last.simulated.is_some());

    // Exact 1 MiB CSV boundary: pad the final line with spaces (trimmed by the
    // parser) so csv.len() == MAX_CALIBRATION_CSV_BYTES. Must still succeed and
    // hash the raw bytes differently.
    let mut padded = csv.clone();
    let padding = MAX_CALIBRATION_CSV_BYTES - padded.len();
    assert!(padding > 0);
    let insert_at = padded.len() - 1; // before the trailing newline
    padded.insert_str(insert_at, &" ".repeat(padding));
    assert_eq!(padded.len(), MAX_CALIBRATION_CSV_BYTES);
    let exact_bytes = service
        .compare_observations(&request_for(
            &meta,
            metric,
            element_id,
            unit,
            padded.clone(),
        ))
        .unwrap();
    assert_eq!(exact_bytes.matched_count, MAX_CALIBRATION_OBSERVATIONS);
    assert_ne!(exact_bytes.source_hash, response.source_hash);
    approx(exact_bytes.rmse, response.rmse, 1e-12);
    padded.push(' ');
    assert_eq!(padded.len(), MAX_CALIBRATION_CSV_BYTES + 1);
    assert!(matches!(
        service.compare_observations(&request_for(&meta, metric, element_id, unit, padded)),
        Err(AppError::PayloadTooLarge(_))
    ));

    // One row past the 20,000 observation limit is rejected even though the
    // extra row is a legal unmatched timestamp.
    let mut over_rows = rows.clone();
    over_rows.push((finite[expected_periods - 1].0 + 5, 1.0));
    let over_csv = build_csv(&over_rows);
    assert!(
        matches!(
            service.compare_observations(&request_for(&meta, metric, element_id, unit, over_csv)),
            Err(AppError::PayloadTooLarge(_))
        ),
        "20001 rows must be rejected"
    );

    // Duplicate of the last timestamp inside the 20,000-row window is rejected.
    let mut dup_rows = rows[..MAX_CALIBRATION_OBSERVATIONS - 1].to_vec();
    dup_rows.push((rows[MAX_CALIBRATION_OBSERVATIONS - 2].0, 1.0));
    assert!(matches!(
        service.compare_observations(&request_for(
            &meta,
            metric,
            element_id,
            unit,
            build_csv(&dup_rows)
        )),
        Err(AppError::InvalidInput(_))
    ));

    let (meta_after, _) = service.get_run_result_meta(&scenario_id, &run_id).unwrap();
    assert_eq!(meta, meta_after, "comparison must not mutate run metadata");

    println!(
        "0D5-LONG engine={name} metric={metric} element={element_id} periods={} \
         t_first={} t_last={} value_range=[{min_v:.6e},{max_v:.6e}] \
         rmse={:.6e} bias={:.6e} nse={:.6e} csv_bytes={} \
         run_ms={run_ms:.1} series_ms={series_ms:.1} compare_ms={compare_ms:.1}",
        response.observation_count,
        first.time_seconds,
        last.time_seconds,
        response.rmse,
        response.bias,
        response.nse.unwrap(),
        csv.len()
    );
}

#[test]
fn epanet_long_series_20000_boundary_and_over_limit_real_run() {
    long_series_acceptance(
        "epanet-long",
        "NetLong-Epanet",
        &long_epanet_inp(),
        ScenarioType::Normal,
        ("pressure_mpa", "J1", "MPa"),
        MAX_CALIBRATION_OBSERVATIONS,
    );
}

#[test]
fn swmm_long_series_20000_boundary_and_over_limit_real_run() {
    long_series_acceptance(
        "swmm-long",
        "NetLong-Swmm",
        &long_swmm_inp(),
        ScenarioType::DrainageCheck,
        ("depth_m", "J1", "m"),
        MAX_CALIBRATION_OBSERVATIONS,
    );
}

#[test]
fn epanet_builtin_sample_same_name_node_pipe_metric_and_wrong_unit() {
    let root = TempWorkspace::new("epanet-metric");
    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let (_project_id, scenario_id, run_id) = run_inp(
        &service,
        "Net1-0D5",
        &fixture("0a2/Net1.inp"),
        ScenarioType::Normal,
        &RunOptions::default(),
    );
    let (meta, _) = service.get_run_result_meta(&scenario_id, &run_id).unwrap();

    // Net1 has both junction "10" and pipe "10": the metric selects the kind.
    let (pressure, _) = service
        .get_run_result_series(&scenario_id, &run_id, "pressure_mpa", "10")
        .unwrap();
    let (velocity, _) = service
        .get_run_result_series(&scenario_id, &run_id, "velocity_ms", "10")
        .unwrap();
    assert_eq!(pressure.element_id, "10");
    assert_eq!(velocity.element_id, "10");
    assert_eq!(
        serde_json::to_value(&pressure).unwrap()["element_kind"],
        "node"
    );
    assert_eq!(
        serde_json::to_value(&velocity).unwrap()["element_kind"],
        "link"
    );
    assert_eq!(pressure.unit, "MPa");
    assert_eq!(velocity.unit, "m/s");
    let pressure_f = finite_points(&pressure);
    let velocity_f = finite_points(&velocity);
    assert!(pressure_f.len() >= 4 && velocity_f.len() >= 4);
    assert_ne!(
        pressure_f[0].1, velocity_f[0].1,
        "same id under different metrics must expose different physical series"
    );

    let p_rows: Vec<(i64, f64)> = pressure_f
        .iter()
        .take(4)
        .enumerate()
        .map(|(i, (t, v))| (*t, *v + if i % 2 == 0 { 0.01 } else { -0.01 }))
        .collect();
    let v_rows: Vec<(i64, f64)> = velocity_f
        .iter()
        .take(4)
        .enumerate()
        .map(|(i, (t, v))| (*t, *v + if i % 2 == 0 { 0.05 } else { -0.03 }))
        .collect();
    let p_csv = build_csv(&p_rows);
    let v_csv = build_csv(&v_rows);

    let p_resp = service
        .compare_observations(&request_for(
            &meta,
            "pressure_mpa",
            "10",
            "MPa",
            p_csv.clone(),
        ))
        .unwrap();
    let v_resp = service
        .compare_observations(&request_for(
            &meta,
            "velocity_ms",
            "10",
            "m/s",
            v_csv.clone(),
        ))
        .unwrap();
    assert_eq!(p_resp.metric, "pressure_mpa");
    assert_eq!(p_resp.unit, "MPa");
    assert_eq!(v_resp.metric, "velocity_ms");
    assert_eq!(v_resp.unit, "m/s");
    assert_eq!(p_resp.element_id, "10");
    assert_eq!(v_resp.element_id, "10");
    assert_eq!(p_resp.matched_count, 4);
    assert_eq!(v_resp.matched_count, 4);
    assert_ne!(p_resp.source_hash, v_resp.source_hash);
    approx(p_resp.rmse, 0.01, 1e-9);
    approx(p_resp.bias, 0.0, 1e-9);

    // Wrong native units are rejected for the same element id.
    for bad_unit in ["Pa", "kPa", "bar", "mpa", "MPa ", " m"] {
        assert!(
            matches!(
                service.compare_observations(&request_for(
                    &meta,
                    "pressure_mpa",
                    "10",
                    bad_unit,
                    p_csv.clone()
                )),
                Err(AppError::InvalidInput(_))
            ),
            "pressure unit {bad_unit:?} must be rejected"
        );
    }
    for bad_unit in ["m/s ", "m/s2", "km/h", "MPa"] {
        assert!(
            matches!(
                service.compare_observations(&request_for(
                    &meta,
                    "velocity_ms",
                    "10",
                    bad_unit,
                    v_csv.clone()
                )),
                Err(AppError::InvalidInput(_))
            ),
            "velocity unit {bad_unit:?} must be rejected"
        );
    }
    // Swapping the unit across the same-id node/link is also rejected.
    assert!(matches!(
        service.compare_observations(&request_for(&meta, "velocity_ms", "10", "MPa", v_csv)),
        Err(AppError::InvalidInput(_))
    ));
    assert!(matches!(
        service.compare_observations(&request_for(&meta, "pressure_mpa", "10", "m/s", p_csv)),
        Err(AppError::InvalidInput(_))
    ));
    println!(
        "0D5-METRIC engine=epanet element=10 node_unit={} link_unit={} \
         node_first={:.6} link_first={:.6}",
        pressure.unit, velocity.unit, pressure_f[0].1, velocity_f[0].1
    );
}

#[test]
fn swmm_builtin_example1_same_name_node_link_metric_and_wrong_unit() {
    let root = TempWorkspace::new("swmm-metric");
    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let (_project_id, scenario_id, run_id) = run_inp(
        &service,
        "Example1-0D5",
        &fixture("0a4/Example1.inp"),
        ScenarioType::DrainageCheck,
        &RunOptions::default(),
    );
    let (meta, _) = service.get_run_result_meta(&scenario_id, &run_id).unwrap();

    // Official Example1 has nodes and links sharing ids 10/13/14/15/16.
    let (depth, _) = service
        .get_run_result_series(&scenario_id, &run_id, "depth_m", "10")
        .unwrap();
    let (flow, _) = service
        .get_run_result_series(&scenario_id, &run_id, "flow_m3s", "10")
        .unwrap();
    let (fill, _) = service
        .get_run_result_series(&scenario_id, &run_id, "fill_ratio", "10")
        .unwrap();
    assert_eq!(depth.element_id, "10");
    assert_eq!(flow.element_id, "10");
    assert_eq!(depth.unit, "m");
    assert_eq!(flow.unit, "m3/s");
    assert_eq!(fill.unit, "ratio");
    assert_eq!(
        serde_json::to_value(&depth).unwrap()["element_kind"],
        "node"
    );
    assert_eq!(serde_json::to_value(&flow).unwrap()["element_kind"], "link");

    let depth_f = finite_points(&depth);
    let flow_f = finite_points(&flow);
    assert!(
        depth_f.len() >= 3,
        "node depth finite points {}",
        depth_f.len()
    );
    assert!(
        flow_f.len() >= 3,
        "link flow finite points {}",
        flow_f.len()
    );
    assert!(
        depth_f
            .iter()
            .zip(flow_f.iter())
            .any(|((t_d, d), (t_f, q))| t_d == t_f && d != q),
        "same id under different metrics must expose different physical series"
    );

    let d_rows: Vec<(i64, f64)> = depth_f
        .iter()
        .take(3)
        .map(|(t, v)| (*t, *v + 0.002))
        .collect();
    let f_rows: Vec<(i64, f64)> = flow_f
        .iter()
        .take(3)
        .map(|(t, v)| (*t, *v * 1.01))
        .collect();
    let d_csv = build_csv(&d_rows);
    let f_csv = build_csv(&f_rows);

    let d_resp = service
        .compare_observations(&request_for(&meta, "depth_m", "10", "m", d_csv.clone()))
        .unwrap();
    let f_resp = service
        .compare_observations(&request_for(&meta, "flow_m3s", "10", "m3/s", f_csv.clone()))
        .unwrap();
    assert_eq!(d_resp.metric, "depth_m");
    assert_eq!(f_resp.metric, "flow_m3s");
    assert_eq!(d_resp.unit, "m");
    assert_eq!(f_resp.unit, "m3/s");
    assert_eq!(d_resp.element_id, "10");
    assert_eq!(f_resp.element_id, "10");
    assert_eq!(d_resp.matched_count, 3);
    assert_eq!(f_resp.matched_count, 3);
    approx(d_resp.bias, -0.002, 1e-9);
    approx(d_resp.rmse, 0.002, 1e-9);
    assert_ne!(d_resp.source_hash, f_resp.source_hash);

    for bad_unit in ["mm", "cm", "ft", "M", "m "] {
        assert!(
            matches!(
                service.compare_observations(&request_for(
                    &meta,
                    "depth_m",
                    "10",
                    bad_unit,
                    d_csv.clone()
                )),
                Err(AppError::InvalidInput(_))
            ),
            "depth unit {bad_unit:?} must be rejected"
        );
    }
    for bad_unit in ["L/s", "CMS", "m3/s ", "ratio", "M3/S"] {
        assert!(
            matches!(
                service.compare_observations(&request_for(
                    &meta,
                    "flow_m3s",
                    "10",
                    bad_unit,
                    f_csv.clone()
                )),
                Err(AppError::InvalidInput(_))
            ),
            "flow unit {bad_unit:?} must be rejected"
        );
    }
    assert!(
        service
            .compare_observations(&request_for(&meta, "flow_m3s", "10", "m3/s", f_csv))
            .is_ok()
    );
    let depth_peak = depth_f.iter().map(|(_, v)| *v).fold(0.0_f64, f64::max);
    let flow_peak = flow_f.iter().map(|(_, v)| *v).fold(0.0_f64, f64::max);
    assert!(depth_peak > 0.0 && flow_peak > 0.0);
    println!(
        "0D5-METRIC engine=swmm element=10 node_unit={} link_unit={} \
         node_peak={:.6} link_peak={:.6}",
        depth.unit, flow.unit, depth_peak, flow_peak
    );
}

#[test]
fn cross_run_and_cross_engine_identity_is_strict() {
    let root = TempWorkspace::new("identity");
    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let epanet_inp = fixture("0a2/Net1.inp");
    let (project_a, scenario_a, run_a1) = run_inp(
        &service,
        "Net1-A",
        &epanet_inp,
        ScenarioType::Normal,
        &RunOptions::default(),
    );
    let force_rerun = RunOptions {
        force_rerun: true,
        ..RunOptions::default()
    };
    let result_a2 = service
        .run_scenario(
            &scenario_a,
            &force_rerun,
            &RuleSet::cn_gb_baseline(),
            &PriceBook::sample_reference(),
            &PipeCatalog::default(),
        )
        .unwrap();
    let run_a2 = result_a2.run.run_id;
    assert_ne!(
        run_a1, run_a2,
        "forced rerun must allocate a distinct run id"
    );

    let swmm_inp = fixture("0a4/Example1.inp");
    let (project_b, scenario_b, run_b) = run_inp(
        &service,
        "Example1-B",
        &swmm_inp,
        ScenarioType::DrainageCheck,
        &RunOptions::default(),
    );
    assert_ne!(project_a, project_b);

    let (meta_a1, _) = service.get_run_result_meta(&scenario_a, &run_a1).unwrap();
    let (meta_a2, _) = service.get_run_result_meta(&scenario_a, &run_a2).unwrap();
    let (meta_b, _) = service.get_run_result_meta(&scenario_b, &run_b).unwrap();
    assert_eq!(meta_a1.run_id, run_a1);
    assert_eq!(meta_a2.run_id, run_a2);
    assert_eq!(meta_a1.model_hash, meta_a2.model_hash);

    let (series_a1, _) = service
        .get_run_result_series(&scenario_a, &run_a1, "pressure_mpa", "10")
        .unwrap();
    let (series_a2, _) = service
        .get_run_result_series(&scenario_a, &run_a2, "pressure_mpa", "10")
        .unwrap();
    let f1 = finite_points(&series_a1);
    let f2 = finite_points(&series_a2);
    assert!(f1.len() >= 2 && f2.len() >= 2);
    let csv_from_run1 = build_csv(&[(f1[0].0, f1[0].1), (f1[1].0, f1[1].1)]);

    let ok_a1 = service
        .compare_observations(&request_for(
            &meta_a1,
            "pressure_mpa",
            "10",
            "MPa",
            csv_from_run1.clone(),
        ))
        .unwrap();
    let ok_a2 = service
        .compare_observations(&request_for(
            &meta_a2,
            "pressure_mpa",
            "10",
            "MPa",
            csv_from_run1.clone(),
        ))
        .unwrap();
    assert_eq!(ok_a1.run_id, run_a1);
    assert_eq!(ok_a2.run_id, run_a2);
    assert_ne!(
        ok_a1.source_hash, ok_a2.source_hash,
        "source hash binds the verified run id even for identical models"
    );

    // A different run of the same model is addressed only through its own run
    // id; metadata/model hash from another engine never crosses over.
    let mut swmm_model_hash_on_epanet =
        request_for(&meta_a1, "pressure_mpa", "10", "MPa", csv_from_run1.clone());
    swmm_model_hash_on_epanet.model_hash = meta_b.model_hash.clone();
    assert!(matches!(
        service.compare_observations(&swmm_model_hash_on_epanet),
        Err(AppError::InvalidInput(_))
    ));
    let mut epanet_model_hash_on_swmm = request_for(
        &meta_b,
        "depth_m",
        "10",
        "m",
        String::from("time_seconds,value\n0,0.1\n60,0.2\n"),
    );
    epanet_model_hash_on_swmm.model_hash = meta_a1.model_hash.clone();
    assert!(matches!(
        service.compare_observations(&epanet_model_hash_on_swmm),
        Err(AppError::InvalidInput(_))
    ));

    // Cross-engine: a SWMM run id inside an EPANET request and vice versa.
    let mut epanet_with_swmm_run =
        request_for(&meta_a1, "pressure_mpa", "10", "MPa", csv_from_run1.clone());
    epanet_with_swmm_run.scenario_id = scenario_b.clone();
    epanet_with_swmm_run.run_id = run_b.clone();
    assert!(matches!(
        service.compare_observations(&epanet_with_swmm_run),
        Err(AppError::Forbidden(_)) | Err(AppError::InvalidInput(_))
    ));

    let mut swmm_meta_with_epanet_run = request_for(
        &meta_b,
        "depth_m",
        "10",
        "m",
        String::from("time_seconds,value\n0,0.1\n60,0.2\n"),
    );
    swmm_meta_with_epanet_run.project_id = project_a.clone();
    swmm_meta_with_epanet_run.scenario_id = scenario_a.clone();
    swmm_meta_with_epanet_run.run_id = run_a1.clone();
    assert!(
        service
            .compare_observations(&swmm_meta_with_epanet_run)
            .is_err()
    );

    // SWMM metric requested against the EPANET run's own metadata fails.
    let swmm_metric_on_epanet = request_for(
        &meta_a1,
        "depth_m",
        "10",
        "m",
        String::from("time_seconds,value\n0,0.1\n3600,0.2\n"),
    );
    assert!(
        service
            .compare_observations(&swmm_metric_on_epanet)
            .is_err()
    );

    // EPANET pressure metric requested against the SWMM run's own metadata fails.
    let epanet_metric_on_swmm = request_for(
        &meta_b,
        "pressure_mpa",
        "10",
        "MPa",
        String::from("time_seconds,value\n0,0.1\n60,0.2\n"),
    );
    assert!(
        service
            .compare_observations(&epanet_metric_on_swmm)
            .is_err()
    );

    // SWMM run with EPANET's project id + its own scenario/run fails provenance.
    let mut wrong_project_for_swmm = request_for(
        &meta_b,
        "depth_m",
        "10",
        "m",
        String::from("time_seconds,value\n0,0.1\n60,0.2\n"),
    );
    wrong_project_for_swmm.project_id = project_a;
    assert!(matches!(
        service.compare_observations(&wrong_project_for_swmm),
        Err(AppError::Forbidden(_))
    ));

    // Cross-scenario swap on the same service.
    let mut cross_scenario = request_for(&meta_a1, "pressure_mpa", "10", "MPa", csv_from_run1);
    cross_scenario.scenario_id = scenario_b;
    assert!(service.compare_observations(&cross_scenario).is_err());

    println!(
        "0D5-IDENTITY epanet_run1={} epanet_run2={} swmm_run={} hashes_differ={}",
        ok_a1.run_id,
        ok_a2.run_id,
        meta_b.run_id,
        ok_a1.source_hash != ok_a2.source_hash
    );
}

#[test]
fn large_values_real_large_series_and_f64_extremes() {
    let root = TempWorkspace::new("large");
    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();

    // Real EPANET run with a very high reservoir head so native MPa pressures
    // themselves are large (order 1e8..1e10 MPa).
    let high_head_inp = root.path().join("high_head.inp");
    fs::write(
        &high_head_inp,
        "[TITLE]\n0D5 high magnitude EPANET\n\
         [JUNCTIONS]\nJ1 0 5 PAT\n\
         [RESERVOIRS]\nR1 1e12\n\
         [PIPES]\nP1 R1 J1 1000 150 130 0 Open\n\
         [PATTERNS]\nPAT 0.7 1.0 1.4\n\
         [OPTIONS]\n UNITS LPS\n HEADLOSS H-W\n DEMAND MODEL DDA\n\
         [TIMES]\n Duration 2:00\n Hydraulic Timestep 1:00\n Pattern Timestep 1:00\n Report Timestep 1:00\n\
         [COORDINATES]\nR1 0 0\nJ1 1000 0\n[END]\n",
    )
    .unwrap();
    let t_high = Instant::now();
    let (_p, high_scen, high_run) = run_inp(
        &service,
        "HighHead-0D5",
        &high_head_inp,
        ScenarioType::Normal,
        &RunOptions::default(),
    );
    let high_run_ms = t_high.elapsed().as_secs_f64() * 1000.0;
    let (high_meta, _) = service.get_run_result_meta(&high_scen, &high_run).unwrap();
    let (high_series, _) = service
        .get_run_result_series(&high_scen, &high_run, "pressure_mpa", "J1")
        .unwrap();
    let high_f = finite_points(&high_series);
    assert!(
        high_f.len() >= 3,
        "high-head series points {}",
        high_f.len()
    );
    let high_max = high_f.iter().map(|(_, v)| *v).fold(0.0_f64, f64::max);
    assert!(
        high_max > 1e6,
        "expected large native MPa pressures above 1e6, got {high_max}"
    );
    let high_rows: Vec<(i64, f64)> = high_f
        .iter()
        .enumerate()
        .map(|(i, (t, v))| (*t, *v * if i % 2 == 0 { 1.0 + 1e-6 } else { 1.0 - 1e-6 }))
        .collect();
    let t_high_cmp = Instant::now();
    let high_resp = service
        .compare_observations(&request_for(
            &high_meta,
            "pressure_mpa",
            "J1",
            "MPa",
            build_csv(&high_rows),
        ))
        .unwrap();
    let high_cmp_ms = t_high_cmp.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(high_resp.matched_count, high_f.len());
    assert!(high_resp.rmse.is_finite() && high_resp.rmse > 0.0);
    assert!(high_resp.bias.is_finite());
    assert!(high_resp.nse.is_some_and(f64::is_finite));
    assert!(high_resp.rmse < high_max * 1e-4);

    // Extreme finite observations near f64::MAX against a normal built-in run.
    let (_p2, scen, run) = run_inp(
        &service,
        "Net1-Large",
        &fixture("0a2/Net1.inp"),
        ScenarioType::Normal,
        &RunOptions::default(),
    );
    let (meta, _) = service.get_run_result_meta(&scen, &run).unwrap();
    let (series, _) = service
        .get_run_result_series(&scen, &run, "pressure_mpa", "10")
        .unwrap();
    let finite = finite_points(&series);
    assert!(finite.len() >= 2);
    let s0 = finite[0].1;
    let s1 = finite[1].1;

    // Opposite 1e308 observations cancel in the mean; all statistics must stay finite.
    let extreme_csv = format!(
        "time_seconds,value\n{},1e308\n{},-1e308\n",
        finite[0].0, finite[1].0
    );
    let extreme = service
        .compare_observations(&request_for(
            &meta,
            "pressure_mpa",
            "10",
            "MPa",
            extreme_csv,
        ))
        .unwrap();
    assert_eq!(extreme.matched_count, 2);
    assert!(extreme.rmse.is_finite() && extreme.rmse > 1e307);
    let e0 = s0 - 1e308_f64;
    let e1 = s1 + 1e308_f64;
    let max_error = e0.abs().max(e1.abs());
    let expected_rmse =
        max_error * (((e0 / max_error).powi(2) + (e1 / max_error).powi(2)) / 2.0).sqrt();
    approx(extreme.rmse, expected_rmse, 1e295);
    assert!(extreme.bias.is_finite());
    assert!(
        extreme.bias.abs() < 1e-290,
        "bias should cancel, got {}",
        extreme.bias
    );
    assert!(extreme.nse.is_some_and(f64::is_finite));
    let extreme_nse = extreme.nse.unwrap();
    assert!(extreme_nse.is_finite() && extreme_nse.abs() < 1e-12);

    // Values just above f64::MAX are non-finite after parse and rejected.
    let overflow_csv = format!(
        "time_seconds,value\n{},1.7976931348623159e308\n{},1.0\n",
        finite[0].0, finite[1].0
    );
    assert!(matches!(
        service.compare_observations(&request_for(
            &meta,
            "pressure_mpa",
            "10",
            "MPa",
            overflow_csv
        )),
        Err(AppError::InvalidInput(_))
    ));

    // Large integer timestamps: i64::MAX is accepted as an unmatched point,
    // i64::MAX + 1 is rejected as out of range.
    let max_time_csv = format!(
        "time_seconds,value\n{},1e300\n{},-1e300\n{},5.0\n",
        finite[0].0,
        finite[1].0,
        i64::MAX
    );
    let with_max_time = service
        .compare_observations(&request_for(
            &meta,
            "pressure_mpa",
            "10",
            "MPa",
            max_time_csv,
        ))
        .unwrap();
    assert_eq!(with_max_time.observation_count, 3);
    assert_eq!(with_max_time.matched_count, 2);
    let last = with_max_time.points.last().unwrap();
    assert_eq!(last.time_seconds, i64::MAX);
    assert_eq!(last.observed, Some(5.0));
    assert_eq!(last.simulated, None);

    let out_of_range_csv = format!(
        "time_seconds,value\n{},1.0\n{},2.0\n9223372036854775808,3.0\n",
        finite[0].0, finite[1].0
    );
    assert!(matches!(
        service.compare_observations(&request_for(
            &meta,
            "pressure_mpa",
            "10",
            "MPa",
            out_of_range_csv
        )),
        Err(AppError::InvalidInput(_))
    ));

    println!(
        "0D5-LARGE high_head_max_mpa={high_max:.6e} high_head_rmse={:.6e} \
         high_head_bias={:.6e} high_head_nse={:.6} run_ms={high_run_ms:.1} cmp_ms={high_cmp_ms:.1} \
         extreme_rmse={:.6e} extreme_bias={:.6e} extreme_nse={:.6e}",
        high_resp.rmse,
        high_resp.bias,
        high_resp.nse.unwrap(),
        extreme.rmse,
        extreme.bias,
        extreme_nse
    );
}
