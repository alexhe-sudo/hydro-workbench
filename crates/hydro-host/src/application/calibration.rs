//! Phase 0D3 Observation Calibration Service (`0D3-A`).
//!
//! Read-only comparison between measured observations (CSV) and a verified run's
//! native time series for one element. Never mutates models, runs, or calibration state.

use super::*;
use blake3::Hasher;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Maximum accepted CSV payload size in bytes (1 MiB).
pub const MAX_CALIBRATION_CSV_BYTES: usize = 1024 * 1024;
/// Maximum accepted observation rows in one CSV payload.
pub const MAX_CALIBRATION_OBSERVATIONS: usize = 20_000;
/// Hard cap on the union of observation and simulation timestamps in the response.
const MAX_CALIBRATION_POINTS: usize = 40_000;

/// Frozen request contract for `WorkspaceService::compare_observations`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct CalibrationRequest {
    pub project_id: String,
    pub scenario_id: String,
    pub run_id: String,
    pub model_hash: String,
    pub metric: String,
    pub element_id: String,
    pub unit: String,
    pub csv: String,
}

/// One union timestamp in the calibration response; missing sides are `None`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct CalibrationPoint {
    pub time_seconds: i64,
    pub observed: Option<f64>,
    pub simulated: Option<f64>,
}

/// Frozen response contract for `WorkspaceService::compare_observations`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct CalibrationResponse {
    pub project_id: String,
    pub scenario_id: String,
    pub run_id: String,
    pub model_hash: String,
    pub metric: String,
    pub element_id: String,
    pub unit: String,
    pub source_hash: String,
    pub matched_count: usize,
    pub observation_count: usize,
    pub rmse: f64,
    pub nse: Option<f64>,
    pub bias: f64,
    pub points: Vec<CalibrationPoint>,
}

impl WorkspaceService {
    /// Compares CSV observations with the verified native series of one successful run.
    ///
    /// The run's project, scenario, run status, model hash, metric, element and native
    /// unit are all verified server-side; simulated values are always read from the
    /// persisted result store and never accepted from the request. Only exact
    /// same-second pairs are scored (no interpolation), and fewer than two matched
    /// pairs are rejected.
    pub fn compare_observations(
        &self,
        request: &CalibrationRequest,
    ) -> Result<CalibrationResponse> {
        if request.csv.len() > MAX_CALIBRATION_CSV_BYTES {
            return Err(AppError::PayloadTooLarge(format!(
                "calibration csv exceeds {MAX_CALIBRATION_CSV_BYTES} bytes"
            )));
        }

        // Server-side provenance and run success checks.
        let (meta, _) = self.get_run_result_meta(&request.scenario_id, &request.run_id)?;
        if meta.project_id != request.project_id {
            return Err(AppError::Forbidden(format!(
                "scenario {} does not belong to project {}",
                request.scenario_id, request.project_id
            )));
        }
        if meta.scenario_id != request.scenario_id {
            return Err(AppError::InvalidInput(format!(
                "run {} metadata scenario {:?} does not match requested scenario {:?}",
                request.run_id, meta.scenario_id, request.scenario_id
            )));
        }
        if meta.run_id != request.run_id {
            return Err(AppError::InvalidInput(format!(
                "run metadata id {:?} does not match requested run {:?}",
                meta.run_id, request.run_id
            )));
        }
        if meta.model_hash != request.model_hash {
            return Err(AppError::InvalidInput(format!(
                "model_hash {:?} does not match verified run model_hash {:?}",
                request.model_hash, meta.model_hash
            )));
        }

        // Real simulated series plus metric/element/unit verification.
        let (series, _) = self.get_run_result_series(
            &request.scenario_id,
            &request.run_id,
            &request.metric,
            &request.element_id,
        )?;
        if series.scenario_id != request.scenario_id || series.run_id != request.run_id {
            return Err(AppError::InvalidInput(
                "result series identity does not match requested scenario/run".into(),
            ));
        }
        if series.metric != request.metric {
            return Err(AppError::InvalidInput(format!(
                "metric {:?} does not match run metric {:?}",
                request.metric, series.metric
            )));
        }
        if !series.element_id.eq_ignore_ascii_case(&request.element_id) {
            return Err(AppError::InvalidInput(format!(
                "element_id {:?} does not match run element {:?}",
                request.element_id, series.element_id
            )));
        }
        if series.unit != request.unit {
            return Err(AppError::InvalidInput(format!(
                "unit {:?} does not exactly match native run unit {:?}",
                request.unit, series.unit
            )));
        }

        let observations = parse_calibration_csv(&request.csv)?;
        let mut simulated: BTreeMap<i64, f64> = BTreeMap::new();
        for point in &series.points {
            if let Some(value) = point.value {
                if !value.is_finite() {
                    return Err(AppError::InvalidInput(format!(
                        "run series contains non-finite value at {} s",
                        point.time_seconds
                    )));
                }
                if simulated.insert(point.time_seconds, value).is_some() {
                    return Err(AppError::InvalidInput(format!(
                        "run series contains duplicate timestamp {} s",
                        point.time_seconds
                    )));
                }
            }
        }

        let mut union_times: BTreeSet<i64> = BTreeSet::new();
        union_times.extend(observations.keys().copied());
        union_times.extend(simulated.keys().copied());
        if union_times.len() > MAX_CALIBRATION_POINTS {
            return Err(AppError::PayloadTooLarge(format!(
                "calibration response would contain {} points (limit {MAX_CALIBRATION_POINTS})",
                union_times.len()
            )));
        }

        let mut points = Vec::with_capacity(union_times.len());
        let mut matched_observed = Vec::new();
        let mut matched_simulated = Vec::new();
        for time_seconds in union_times {
            let observed = observations.get(&time_seconds).copied();
            let sim = simulated.get(&time_seconds).copied();
            if let (Some(obs), Some(sim)) = (observed, sim) {
                matched_observed.push(obs);
                matched_simulated.push(sim);
            }
            points.push(CalibrationPoint {
                time_seconds,
                observed,
                simulated: sim,
            });
        }

        let matched_count = matched_observed.len();
        if matched_count < 2 {
            return Err(AppError::InvalidInput(format!(
                "calibration requires at least two same-second matched pairs, got {matched_count}"
            )));
        }

        let mut errors = Vec::with_capacity(matched_count);
        for (&obs, &sim) in matched_observed.iter().zip(matched_simulated.iter()) {
            let error = sim - obs;
            if !error.is_finite() {
                return Err(AppError::InvalidInput(
                    "numeric overflow while computing simulation-minus-observation residuals"
                        .into(),
                ));
            }
            errors.push(error);
        }

        let bias = finite_mean(&errors)?;
        let rmse = compute_rmse(&errors)?;
        let nse = compute_nse(&matched_observed, &errors)?;

        let source_hash = calibration_source_hash(request, &meta, &series, &observations)?;

        Ok(CalibrationResponse {
            project_id: meta.project_id,
            scenario_id: meta.scenario_id,
            run_id: meta.run_id,
            model_hash: meta.model_hash,
            metric: series.metric,
            element_id: series.element_id,
            unit: series.unit,
            source_hash,
            matched_count,
            observation_count: observations.len(),
            rmse,
            nse,
            bias,
            points,
        })
    }
}

/// Parses `time_seconds,value` CSV with optional UTF-8 BOM and blank lines.
fn parse_calibration_csv(csv: &str) -> Result<BTreeMap<i64, f64>> {
    if csv.len() > MAX_CALIBRATION_CSV_BYTES {
        return Err(AppError::PayloadTooLarge(format!(
            "calibration csv exceeds {MAX_CALIBRATION_CSV_BYTES} bytes"
        )));
    }
    let text = csv.strip_prefix('\u{feff}').unwrap_or(csv);
    let mut header_seen = false;
    let mut observations = BTreeMap::new();
    for raw_line in text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if !header_seen {
            if line != "time_seconds,value" {
                return Err(AppError::InvalidInput(
                    "calibration csv header must be exactly `time_seconds,value`".into(),
                ));
            }
            header_seen = true;
            continue;
        }
        let mut columns = line.split(',');
        let time_field = columns.next().unwrap_or("").trim();
        let value_field = match columns.next() {
            Some(field) => field.trim(),
            None => {
                return Err(AppError::InvalidInput(format!(
                    "calibration csv row `{line}` must have two columns"
                )));
            }
        };
        if columns.next().is_some() {
            return Err(AppError::InvalidInput(format!(
                "calibration csv row `{line}` has more than two columns"
            )));
        }
        if time_field.is_empty() || !time_field.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(AppError::InvalidInput(format!(
                "calibration time_seconds `{time_field}` must be a non-negative integer"
            )));
        }
        let time_seconds: i64 = time_field.parse().map_err(|_| {
            AppError::InvalidInput(format!(
                "calibration time_seconds `{time_field}` is out of range"
            ))
        })?;
        if value_field.is_empty() {
            return Err(AppError::InvalidInput(format!(
                "calibration value at {time_seconds} s is missing"
            )));
        }
        let value: f64 = value_field.parse().map_err(|_| {
            AppError::InvalidInput(format!(
                "calibration value `{value_field}` at {time_seconds} s is not a number"
            ))
        })?;
        if !value.is_finite() {
            return Err(AppError::InvalidInput(format!(
                "calibration value at {time_seconds} s must be finite"
            )));
        }
        if observations.contains_key(&time_seconds) {
            return Err(AppError::InvalidInput(format!(
                "duplicate observation time_seconds {time_seconds}"
            )));
        }
        if observations.len() >= MAX_CALIBRATION_OBSERVATIONS {
            return Err(AppError::PayloadTooLarge(format!(
                "calibration csv exceeds {MAX_CALIBRATION_OBSERVATIONS} observations"
            )));
        }
        observations.insert(time_seconds, value);
    }
    if !header_seen {
        return Err(AppError::InvalidInput(
            "calibration csv is missing the `time_seconds,value` header".into(),
        ));
    }
    Ok(observations)
}

/// Overflow-safe arithmetic mean of finite values using max-abs scaling.
fn finite_mean(values: &[f64]) -> Result<f64> {
    if values.is_empty() {
        return Err(AppError::InvalidInput(
            "cannot compute mean of an empty series".into(),
        ));
    }
    let max_abs = values
        .iter()
        .fold(0.0_f64, |acc, value| acc.max(value.abs()));
    if max_abs == 0.0 {
        return Ok(0.0);
    }
    let mut scaled_sum = 0.0_f64;
    for &value in values {
        scaled_sum += value / max_abs;
        if !scaled_sum.is_finite() {
            return Err(AppError::InvalidInput(
                "numeric overflow while computing mean".into(),
            ));
        }
    }
    let mean = max_abs * (scaled_sum / values.len() as f64);
    if mean.is_finite() {
        Ok(mean)
    } else {
        Err(AppError::InvalidInput(
            "numeric overflow while computing mean".into(),
        ))
    }
}

/// Overflow-safe RMSE using max-abs scaling of squared residuals.
fn compute_rmse(errors: &[f64]) -> Result<f64> {
    if errors.is_empty() {
        return Err(AppError::InvalidInput(
            "cannot compute rmse of an empty series".into(),
        ));
    }
    let max_abs = errors
        .iter()
        .fold(0.0_f64, |acc, error| acc.max(error.abs()));
    if max_abs == 0.0 {
        return Ok(0.0);
    }
    let mut scaled_sq_sum = 0.0_f64;
    for &error in errors {
        let scaled = error / max_abs;
        scaled_sq_sum += scaled * scaled;
        if !scaled_sq_sum.is_finite() {
            return Err(AppError::InvalidInput(
                "numeric overflow while computing rmse".into(),
            ));
        }
    }
    let rmse = max_abs * (scaled_sq_sum / errors.len() as f64).sqrt();
    if rmse.is_finite() {
        Ok(rmse)
    } else {
        Err(AppError::InvalidInput(
            "numeric overflow while computing rmse".into(),
        ))
    }
}

/// NSE is `None` when the observed series is constant (zero variance).
fn compute_nse(observed: &[f64], errors: &[f64]) -> Result<Option<f64>> {
    let mean_observed = finite_mean(observed)?;
    let mut deviations = Vec::with_capacity(observed.len());
    let mut max_deviation = 0.0_f64;
    for &value in observed {
        let deviation = value - mean_observed;
        if !deviation.is_finite() {
            return Err(AppError::InvalidInput(
                "numeric overflow while computing nse deviations".into(),
            ));
        }
        max_deviation = max_deviation.max(deviation.abs());
        deviations.push(deviation);
    }
    if max_deviation == 0.0 {
        return Ok(None);
    }
    let mut scaled_dev_sq_sum = 0.0_f64;
    for &deviation in &deviations {
        let scaled = deviation / max_deviation;
        scaled_dev_sq_sum += scaled * scaled;
        if !scaled_dev_sq_sum.is_finite() {
            return Err(AppError::InvalidInput(
                "numeric overflow while computing nse".into(),
            ));
        }
    }
    if scaled_dev_sq_sum == 0.0 {
        return Ok(None);
    }

    let max_error = errors
        .iter()
        .fold(0.0_f64, |acc, error| acc.max(error.abs()));
    let mut scaled_err_sq_sum = 0.0_f64;
    if max_error > 0.0 {
        for &error in errors {
            let scaled = error / max_error;
            scaled_err_sq_sum += scaled * scaled;
            if !scaled_err_sq_sum.is_finite() {
                return Err(AppError::InvalidInput(
                    "numeric overflow while computing nse".into(),
                ));
            }
        }
    }

    let ratio = if scaled_err_sq_sum == 0.0 {
        0.0
    } else {
        let scale = max_error / max_deviation;
        if !scale.is_finite() {
            return Err(AppError::InvalidInput(
                "numeric overflow while computing nse".into(),
            ));
        }
        let ratio = scale * scale * (scaled_err_sq_sum / scaled_dev_sq_sum);
        if !ratio.is_finite() {
            return Err(AppError::InvalidInput(
                "numeric overflow while computing nse".into(),
            ));
        }
        ratio
    };
    let nse = 1.0 - ratio;
    if nse.is_finite() {
        Ok(Some(nse))
    } else {
        Err(AppError::InvalidInput(
            "numeric overflow while computing nse".into(),
        ))
    }
}

fn hash_field(hasher: &mut Hasher, tag: &str, bytes: &[u8]) {
    hasher.update(tag.as_bytes());
    hasher.update(b":");
    hasher.update(bytes.len().to_string().as_bytes());
    hasher.update(b":");
    hasher.update(bytes);
    hasher.update(b"\n");
}

/// Deterministic provenance hash covering request identity, raw CSV, and the actual series.
fn calibration_source_hash(
    request: &CalibrationRequest,
    meta: &ResultMeta,
    series: &ElementSeriesResponse,
    observations: &BTreeMap<i64, f64>,
) -> Result<String> {
    let mut hasher = Hasher::new();
    hash_field(&mut hasher, "project_id", request.project_id.as_bytes());
    hash_field(&mut hasher, "scenario_id", request.scenario_id.as_bytes());
    hash_field(&mut hasher, "run_id", request.run_id.as_bytes());
    hash_field(&mut hasher, "model_hash", meta.model_hash.as_bytes());
    hash_field(&mut hasher, "engine", meta.engine.as_bytes());
    hash_field(&mut hasher, "geometry_hash", meta.geometry_hash.as_bytes());
    hash_field(&mut hasher, "metric", series.metric.as_bytes());
    hash_field(&mut hasher, "element_id", series.element_id.as_bytes());
    hash_field(&mut hasher, "unit", series.unit.as_bytes());
    hash_field(&mut hasher, "csv", request.csv.as_bytes());

    let mut obs_hasher = Hasher::new();
    for (&time_seconds, &value) in observations {
        obs_hasher.update(&time_seconds.to_le_bytes());
        obs_hasher.update(&value.to_le_bytes());
    }
    hash_field(
        &mut hasher,
        "observations",
        obs_hasher.finalize().as_bytes(),
    );

    let mut sim_hasher = Hasher::new();
    for point in &series.points {
        sim_hasher.update(&point.time_seconds.to_le_bytes());
        match point.value {
            Some(value) => {
                sim_hasher.update(&[1u8]);
                sim_hasher.update(&value.to_le_bytes());
            }
            None => {
                sim_hasher.update(&[0u8]);
            }
        }
    }
    hash_field(&mut hasher, "simulated", sim_hasher.finalize().as_bytes());

    Ok(format!("blake3:{}", hasher.finalize().to_hex()))
}
