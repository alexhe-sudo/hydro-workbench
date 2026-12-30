//! Phase 0D3 calibration acceptance tests: observation CSV parsing, exact
//! same-second pairing, RMSE/NSE/bias statistics, provenance hash, both real
//! solver engines (EPANET + SWMM), and mismatch/authorization rejection.
#![cfg(windows)]

use hydro_domain::catalog::PipeCatalog;
use hydro_domain::cost::PriceBook;
use hydro_domain::rules::{RuleSet, ScenarioType};
use hydro_host::application::calibration::{
    CalibrationRequest, CalibrationResponse, MAX_CALIBRATION_CSV_BYTES,
    MAX_CALIBRATION_OBSERVATIONS,
};
use hydro_host::application::{AppError, RunOptions, WorkspaceService};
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
            "e2e-0d3-cal-{case}-{}-{}",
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

fn build_csv(rows: &[(i64, f64)], bom: bool, crlf: bool) -> String {
    let newline = if crlf { "\r\n" } else { "\n" };
    let mut text = String::new();
    if bom {
        text.push('\u{feff}');
    }
    text.push_str("time_seconds,value");
    text.push_str(newline);
    text.push_str(newline);
    for (time, value) in rows {
        text.push_str(&format!("{time},{value}"));
        text.push_str(newline);
    }
    text
}

fn request_for(
    meta: &hydro_host::result_store::ResultMeta,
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

fn epanet_run(service: &WorkspaceService, name: &str) -> (String, String, String) {
    let (project, scen) = service
        .create_project_from_inp(name, &fixture("0a2/Net1.inp"), ScenarioType::Normal, "")
        .unwrap();
    let result = service
        .run_scenario(
            &scen.scenario_id,
            &RunOptions::default(),
            &RuleSet::cn_gb_baseline(),
            &PriceBook::sample_reference(),
            &PipeCatalog::default(),
        )
        .unwrap();
    (project.project_id, scen.scenario_id, result.run.run_id)
}

fn swmm_run(service: &WorkspaceService) -> (String, String, String) {
    let (project, scen) = service
        .create_project_from_inp(
            "Mixed-0D3",
            &fixture("0c2/mixed-diameters.inp"),
            ScenarioType::DrainageCheck,
            "",
        )
        .unwrap();
    let result = service
        .run_scenario(
            &scen.scenario_id,
            &RunOptions::default(),
            &RuleSet::cn_gb_baseline(),
            &PriceBook::sample_reference(),
            &PipeCatalog::default(),
        )
        .unwrap();
    (project.project_id, scen.scenario_id, result.run.run_id)
}

#[test]
fn epanet_compare_observations_matches_real_series_with_union_points_and_provenance() {
    let root = TempWorkspace::new("epanet");
    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let (_project_id, scenario_id, run_id) = epanet_run(&service, "Net1-Cal");

    let (meta_before, _) = service.get_run_result_meta(&scenario_id, &run_id).unwrap();
    let (series, _) = service
        .get_run_result_series(&scenario_id, &run_id, "pressure_mpa", "10")
        .unwrap();
    assert_eq!(series.unit, "MPa");
    assert!(series.points.len() >= 6);

    let finite: Vec<_> = series
        .points
        .iter()
        .filter_map(|point| point.value.map(|value| (point.time_seconds, value)))
        .collect();
    assert!(finite.len() >= 5, "need at least five finite series points");

    let matched = &finite[..4];
    let deltas = [0.05_f64, -0.02, 0.01, 0.0];
    let mut rows: Vec<(i64, f64)> = matched
        .iter()
        .zip(deltas)
        .map(|((time, sim), delta)| (*time, *sim + delta))
        .collect();
    // Unmatched observation timestamp (not present in hourly series).
    let extra_time = 1_i64;
    assert!(series.points.iter().all(|p| p.time_seconds != extra_time));
    rows.push((extra_time, 0.5));
    // Unsorted input must still produce ascending output points.
    rows.reverse();
    let csv = build_csv(&rows, true, true);

    let request = request_for(&meta_before, "pressure_mpa", "10", "MPa", csv);
    let response = service.compare_observations(&request).unwrap();

    assert_eq!(response.project_id, meta_before.project_id);
    assert_eq!(response.scenario_id, scenario_id);
    assert_eq!(response.run_id, run_id);
    assert_eq!(response.model_hash, meta_before.model_hash);
    assert_eq!(response.metric, "pressure_mpa");
    assert_eq!(response.element_id, "10");
    assert_eq!(response.unit, "MPa");
    assert_eq!(response.observation_count, 5);
    assert_eq!(response.matched_count, 4);
    assert!(response.source_hash.starts_with("blake3:"));
    assert_eq!(response.source_hash.len(), "blake3:".len() + 64);

    // Statistics are computed only on the four same-second pairs.
    let obs: Vec<f64> = matched
        .iter()
        .zip(deltas)
        .map(|((_, s), d)| *s + d)
        .collect();
    let sims: Vec<f64> = matched.iter().map(|(_, s)| *s).collect();
    let expected_bias = obs
        .iter()
        .zip(&sims)
        .map(|(o, s)| (s - o) / 4.0)
        .sum::<f64>();
    let expected_rmse = (obs
        .iter()
        .zip(&sims)
        .map(|(o, s)| (s - o).powi(2))
        .sum::<f64>()
        / 4.0)
        .sqrt();
    let mean_obs = obs.iter().sum::<f64>() / 4.0;
    let denom: f64 = obs.iter().map(|o| (o - mean_obs).powi(2)).sum();
    let numer: f64 = obs.iter().zip(&sims).map(|(o, s)| (s - o).powi(2)).sum();
    let expected_nse = 1.0 - numer / denom;
    approx(response.bias, expected_bias, 1e-9);
    approx(response.rmse, expected_rmse, 1e-9);
    approx(response.nse.expect("nse defined"), expected_nse, 1e-9);

    // Points are the sorted union with nulls for missing sides.
    assert_eq!(response.points.len(), series.points.len() + 1);
    assert!(
        response
            .points
            .windows(2)
            .all(|pair| pair[0].time_seconds < pair[1].time_seconds)
    );
    let extra = response
        .points
        .iter()
        .find(|point| point.time_seconds == extra_time)
        .unwrap();
    assert_eq!(extra.observed, Some(0.5));
    assert_eq!(extra.simulated, None);
    for ((time, sim), delta) in matched.iter().zip(deltas) {
        let point = response
            .points
            .iter()
            .find(|point| point.time_seconds == *time)
            .unwrap();
        assert_eq!(point.observed, Some(*sim + delta));
        assert_eq!(point.simulated, Some(*sim));
    }
    // A simulation timestamp outside the matched subset carries observed = null.
    let sim_only_time = finite
        .iter()
        .find(|(time, _)| matched.iter().all(|(matched_time, _)| matched_time != time))
        .map(|(time, _)| *time)
        .unwrap();
    let sim_only = response
        .points
        .iter()
        .find(|point| point.time_seconds == sim_only_time)
        .unwrap();
    assert_eq!(sim_only.observed, None);
    assert_eq!(
        sim_only.simulated,
        Some(
            series
                .points
                .iter()
                .find(|p| p.time_seconds == sim_only_time)
                .and_then(|p| p.value)
                .unwrap()
        )
    );

    // Deterministic hash and content sensitivity.
    let repeat = service.compare_observations(&request).unwrap();
    assert_eq!(response, repeat);
    let mut changed_csv = request.clone();
    changed_csv.csv = build_csv(&rows[..rows.len() - 1], true, true);
    let changed = service.compare_observations(&changed_csv).unwrap();
    assert_ne!(response.source_hash, changed.source_hash);

    // Serde contract: snake_case fields round-trip.
    let json = serde_json::to_value(&response).unwrap();
    for key in [
        "project_id",
        "scenario_id",
        "run_id",
        "model_hash",
        "metric",
        "element_id",
        "unit",
        "source_hash",
        "matched_count",
        "observation_count",
        "rmse",
        "nse",
        "bias",
        "points",
    ] {
        assert!(json.get(key).is_some(), "missing response key {key}");
    }
    assert!(json["points"][0].get("time_seconds").is_some());
    assert!(json["points"][0].get("observed").is_some());
    assert!(json["points"][0].get("simulated").is_some());
    let roundtrip: CalibrationResponse = serde_json::from_value(json).unwrap();
    assert_eq!(roundtrip, response);

    let request_json = serde_json::to_value(&request).unwrap();
    for key in [
        "project_id",
        "scenario_id",
        "run_id",
        "model_hash",
        "metric",
        "element_id",
        "unit",
        "csv",
    ] {
        assert!(request_json.get(key).is_some(), "missing request key {key}");
    }
    let request_roundtrip: CalibrationRequest = serde_json::from_value(request_json).unwrap();
    assert_eq!(request_roundtrip, request);

    // Read-only: verified run metadata is unchanged after comparisons.
    let (meta_after, _) = service.get_run_result_meta(&scenario_id, &run_id).unwrap();
    assert_eq!(meta_before, meta_after);
}

#[test]
fn swmm_compare_observations_supports_node_and_link_native_units() {
    let root = TempWorkspace::new("swmm");
    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let (_project_id, scenario_id, run_id) = swmm_run(&service);
    let (meta, _) = service.get_run_result_meta(&scenario_id, &run_id).unwrap();

    // Node depth series in native metres.
    let (depth, _) = service
        .get_run_result_series(&scenario_id, &run_id, "depth_m", "J6")
        .unwrap();
    assert_eq!(depth.unit, "m");
    let finite_depth: Vec<_> = depth
        .points
        .iter()
        .filter_map(|point| point.value.map(|value| (point.time_seconds, value)))
        .collect();
    assert!(finite_depth.len() >= 3);
    let depth_rows: Vec<(i64, f64)> = finite_depth
        .iter()
        .take(3)
        .enumerate()
        .map(|(idx, (time, sim))| {
            let delta = match idx {
                0 => 0.01,
                1 => -0.02,
                _ => 0.0,
            };
            (*time, *sim + delta)
        })
        .collect();
    let request = request_for(
        &meta,
        "depth_m",
        "J6",
        "m",
        build_csv(&depth_rows, false, false),
    );
    let response = service.compare_observations(&request).unwrap();
    assert_eq!(response.metric, "depth_m");
    assert_eq!(response.unit, "m");
    assert_eq!(response.element_id, "J6");
    assert_eq!(response.matched_count, 3);
    assert_eq!(response.observation_count, 3);
    assert_eq!(response.points.len(), depth.points.len());
    assert!(response.rmse.is_finite() && response.rmse > 0.0);
    assert!(response.bias.is_finite());
    assert!(response.nse.is_some_and(f64::is_finite));

    // Link velocity series in native m/s.
    let (velocity, _) = service
        .get_run_result_series(&scenario_id, &run_id, "velocity_ms", "LARGE")
        .unwrap();
    assert_eq!(velocity.unit, "m/s");
    let finite_velocity: Vec<_> = velocity
        .points
        .iter()
        .filter_map(|point| point.value.map(|value| (point.time_seconds, value)))
        .collect();
    assert!(finite_velocity.len() >= 2);
    let velocity_rows: Vec<(i64, f64)> = finite_velocity
        .iter()
        .take(2)
        .map(|(time, sim)| (*time, *sim + 0.1))
        .collect();
    let request = request_for(
        &meta,
        "velocity_ms",
        "LARGE",
        "m/s",
        build_csv(&velocity_rows, true, false),
    );
    let response = service.compare_observations(&request).unwrap();
    assert_eq!(response.metric, "velocity_ms");
    assert_eq!(response.unit, "m/s");
    assert_eq!(response.matched_count, 2);

    // Non-native unit must be rejected even for the same physical dimension.
    let bad_unit = request_for(
        &meta,
        "velocity_ms",
        "LARGE",
        "m/s ",
        build_csv(&velocity_rows, true, false),
    );
    assert!(matches!(
        service.compare_observations(&bad_unit),
        Err(AppError::InvalidInput(_))
    ));
}

#[test]
fn csv_validation_statistics_and_overflow_guards() {
    let root = TempWorkspace::new("csv-edge");
    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let (_project_id, scenario_id, run_id) = epanet_run(&service, "Net1-Edge");
    let (meta, _) = service.get_run_result_meta(&scenario_id, &run_id).unwrap();
    let (series, _) = service
        .get_run_result_series(&scenario_id, &run_id, "pressure_mpa", "10")
        .unwrap();
    let finite: Vec<_> = series
        .points
        .iter()
        .filter_map(|point| point.value.map(|value| (point.time_seconds, value)))
        .collect();
    assert!(finite.len() >= 4);

    let base = |csv: String| request_for(&meta, "pressure_mpa", "10", "MPa", csv);

    // Fewer than two matched pairs rejected.
    let one_pair = build_csv(&[(finite[0].0, finite[0].1)], false, false);
    assert!(matches!(
        service.compare_observations(&base(one_pair)),
        Err(AppError::InvalidInput(_))
    ));
    let one_matched_one_unmatched =
        build_csv(&[(finite[0].0, finite[0].1), (1, 0.5)], false, false);
    assert!(matches!(
        service.compare_observations(&base(one_matched_one_unmatched)),
        Err(AppError::InvalidInput(_))
    ));

    // Malformed CSV cases.
    let bad_csvs = [
        String::new(),
        "time_seconds,value".to_string(),
        "time,value\n0,1\n".to_string(),
        "time_seconds,value\n-1,1.0\n".to_string(),
        "time_seconds,value\n1.5,1.0\n".to_string(),
        "time_seconds,value\nabc,1.0\n".to_string(),
        "time_seconds,value\n+1,1.0\n".to_string(),
        "time_seconds,value\n0,NaN\n".to_string(),
        "time_seconds,value\n0,inf\n".to_string(),
        "time_seconds,value\n0,1e999\n".to_string(),
        "time_seconds,value\n0,\n".to_string(),
        "time_seconds,value\n0,1,2\n".to_string(),
        "time_seconds,value\n0\n".to_string(),
        format!(
            "time_seconds,value\n{},{}\n{},{}\n",
            finite[0].0, finite[0].1, finite[0].0, finite[0].1
        ),
    ];
    for csv in bad_csvs {
        let result = service.compare_observations(&base(csv.clone()));
        assert!(result.is_err(), "expected rejection for csv {csv:?}");
    }

    // Duplicate timestamps with different values also rejected.
    let duplicate = format!(
        "time_seconds,value\n{},{}\n{},{}\n",
        finite[0].0,
        finite[0].1,
        finite[0].0,
        finite[0].1 + 1.0
    );
    assert!(matches!(
        service.compare_observations(&base(duplicate)),
        Err(AppError::InvalidInput(_))
    ));

    // Observation count limit (20000 accepted, 20001 rejected).
    let mut many = String::from("time_seconds,value\n");
    for time in 0..MAX_CALIBRATION_OBSERVATIONS {
        many.push_str(&format!("{time},1.0\n"));
    }
    let too_many = format!("{many}{},1.0\n", MAX_CALIBRATION_OBSERVATIONS);
    assert!(matches!(
        service.compare_observations(&base(too_many)),
        Err(AppError::PayloadTooLarge(_))
    ));

    // CSV byte limit (1 MiB).
    let oversized = format!(
        "time_seconds,value\n{}",
        "0,1.0\n".repeat(MAX_CALIBRATION_CSV_BYTES / 6 + 1)
    );
    assert!(oversized.len() > MAX_CALIBRATION_CSV_BYTES);
    assert!(matches!(
        service.compare_observations(&base(oversized)),
        Err(AppError::PayloadTooLarge(_))
    ));

    // Constant observed series -> NSE undefined (null), RMSE/bias still numeric.
    let constant_rows: Vec<(i64, f64)> = finite
        .iter()
        .take(3)
        .map(|(time, _)| (*time, 1.0))
        .collect();
    let constant = service
        .compare_observations(&base(build_csv(&constant_rows, true, true)))
        .unwrap();
    assert_eq!(constant.matched_count, 3);
    assert_eq!(constant.nse, None);
    assert!(constant.rmse.is_finite());
    assert!(constant.bias.is_finite());
    let expected_bias = finite
        .iter()
        .take(3)
        .map(|(_, sim)| (sim - 1.0) / 3.0)
        .sum::<f64>();
    approx(constant.bias, expected_bias, 1e-9);

    // Bias sign convention: bias = simulated - observed.
    let signed_rows: Vec<(i64, f64)> = finite
        .iter()
        .take(2)
        .map(|(time, sim)| (*time, *sim - 2.0))
        .collect();
    let signed = service
        .compare_observations(&base(build_csv(&signed_rows, false, false)))
        .unwrap();
    approx(signed.bias, 2.0, 1e-9);
    approx(signed.rmse, 2.0, 1e-9);

    // Only exact same-second pairs are matched; a nearby timestamp never interpolates.
    let same_second_rows = [
        (finite[0].0, finite[0].1),
        (finite[0].0 + 1, finite[1].1),
        (finite[1].0, finite[1].1),
    ];
    let same_second = service
        .compare_observations(&base(build_csv(&same_second_rows, false, false)))
        .unwrap();
    assert_eq!(same_second.observation_count, 3);
    assert_eq!(same_second.matched_count, 2);
    let nearby = same_second
        .points
        .iter()
        .find(|point| point.time_seconds == finite[0].0 + 1)
        .unwrap();
    assert_eq!(nearby.observed, Some(finite[1].1));
    assert_eq!(nearby.simulated, None);

    // Huge finite observations stay finite through scaled RMSE/bias/NSE arithmetic.
    let nonzero: Vec<_> = finite.iter().filter(|(_, sim)| *sim != 0.0).collect();
    assert!(nonzero.len() >= 2);
    let large_csv = format!(
        "time_seconds,value\n{},1e307\n{},1.1e307\n",
        nonzero[0].0, nonzero[1].0
    );
    let large = service.compare_observations(&base(large_csv)).unwrap();
    assert_eq!(large.matched_count, 2);
    assert!(large.rmse.is_finite() && large.rmse > 0.0);
    assert!(large.bias.is_finite() && large.bias < 0.0);
    assert!(large.nse.is_some_and(f64::is_finite));
    let e0 = nonzero[0].1 - 1.0e307_f64;
    let e1 = nonzero[1].1 - 1.1e307_f64;
    let expected_bias = (e0 + e1) / 2.0;
    let max_error = e0.abs().max(e1.abs());
    let expected_rmse =
        max_error * (((e0 / max_error).powi(2) + (e1 / max_error).powi(2)) / 2.0).sqrt();
    let max_deviation = 5.0e305_f64;
    let scale = max_error / max_deviation;
    let expected_nse =
        1.0 - scale * scale * (((e0 / max_error).powi(2) + (e1 / max_error).powi(2)) / 2.0);
    approx(large.bias, expected_bias, 1e293);
    approx(large.rmse, expected_rmse, 1e293);
    approx(large.nse.unwrap(), expected_nse, 1e-6);

    // NSE scale overflow rejected rather than returning NaN/inf.
    let tiny_dev = format!(
        "time_seconds,value\n{},1e-300\n{},2e-300\n",
        finite[0].0, finite[1].0
    );
    assert!(matches!(
        service.compare_observations(&base(tiny_dev)),
        Err(AppError::InvalidInput(_))
    ));
}

#[test]
fn mismatched_identity_model_metric_element_and_unit_are_rejected() {
    let root = TempWorkspace::new("mismatch");
    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let (project_id, scenario_id, run_id) = epanet_run(&service, "Net1-Auth");
    let (other_project_id, other_scenario_id, other_run_id) = epanet_run(&service, "Net1-Other");

    let (meta, _) = service.get_run_result_meta(&scenario_id, &run_id).unwrap();
    let (series, _) = service
        .get_run_result_series(&scenario_id, &run_id, "pressure_mpa", "10")
        .unwrap();
    let finite: Vec<_> = series
        .points
        .iter()
        .filter_map(|point| point.value.map(|value| (point.time_seconds, value)))
        .collect();
    let valid_csv = build_csv(
        &[(finite[0].0, finite[0].1), (finite[1].0, finite[1].1)],
        false,
        false,
    );
    let valid = request_for(&meta, "pressure_mpa", "10", "MPa", valid_csv.clone());
    assert!(service.compare_observations(&valid).is_ok());

    // Wrong project (even with valid scenario/run) is forbidden.
    let mut wrong_project = valid.clone();
    wrong_project.project_id = other_project_id.clone();
    assert!(matches!(
        service.compare_observations(&wrong_project),
        Err(AppError::Forbidden(_))
    ));
    let mut nonexistent_project = valid.clone();
    nonexistent_project.project_id = "no-such-project".to_string();
    assert!(matches!(
        service.compare_observations(&nonexistent_project),
        Err(AppError::Forbidden(_))
    ));

    // Cross-scenario run / wrong run id fail closed.
    let mut wrong_scenario = valid.clone();
    wrong_scenario.scenario_id = other_scenario_id.clone();
    assert!(service.compare_observations(&wrong_scenario).is_err());
    let mut wrong_run = valid.clone();
    wrong_run.run_id = other_run_id.clone();
    assert!(service.compare_observations(&wrong_run).is_err());

    // Model hash mismatch.
    let mut wrong_model = valid.clone();
    wrong_model.model_hash = format!("{}x", meta.model_hash);
    assert!(matches!(
        service.compare_observations(&wrong_model),
        Err(AppError::InvalidInput(_))
    ));

    // Metric mismatch / unknown metric.
    let mut wrong_metric = valid.clone();
    wrong_metric.metric = "depth_m".to_string();
    assert!(service.compare_observations(&wrong_metric).is_err());
    let mut unknown_metric = valid.clone();
    unknown_metric.metric = "no_such_metric".to_string();
    assert!(service.compare_observations(&unknown_metric).is_err());

    // Element mismatch.
    let mut wrong_element = valid.clone();
    wrong_element.element_id = "no-such-node".to_string();
    assert!(service.compare_observations(&wrong_element).is_err());

    // Unit must match the native unit exactly.
    for unit in ["kPa", "mpa", "MPa ", " m", "Pa"] {
        let mut wrong_unit = valid.clone();
        wrong_unit.unit = unit.to_string();
        assert!(
            matches!(
                service.compare_observations(&wrong_unit),
                Err(AppError::InvalidInput(_))
            ),
            "unit {unit:?} must be rejected"
        );
    }

    // Correct other project works independently (and its IDs differ).
    assert_ne!(project_id, other_project_id);
    let (other_meta, _) = service
        .get_run_result_meta(&other_scenario_id, &other_run_id)
        .unwrap();
    let (other_series, _) = service
        .get_run_result_series(&other_scenario_id, &other_run_id, "pressure_mpa", "10")
        .unwrap();
    let other_finite: Vec<_> = other_series
        .points
        .iter()
        .filter_map(|point| point.value.map(|value| (point.time_seconds, value)))
        .collect();
    let other_csv = build_csv(
        &[
            (other_finite[0].0, other_finite[0].1),
            (other_finite[1].0, other_finite[1].1),
        ],
        false,
        false,
    );
    let other_request = request_for(&other_meta, "pressure_mpa", "10", "MPa", other_csv);
    assert!(service.compare_observations(&other_request).is_ok());
}
