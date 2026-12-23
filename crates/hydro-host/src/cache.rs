//! Content-addressed cache fingerprints for pre-solve and evaluation reuse.

use crate::protocol::{self, Engine, PdaConfig};
use crate::scenario::PreparedSimulation;
use hydro_domain::evaluation::{ModelCapabilities, NumericalPolicy};
use hydro_domain::output_plan::ElementSelection;
use hydro_domain::rules::{RuleSet, ScenarioType};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

/// Caches the content hash of the worker binary keyed by path, length and mtime.
#[derive(Default)]
pub struct WorkerFingerprintCache {
    #[allow(clippy::type_complexity)]
    inner: Mutex<Option<(PathBuf, u64, Option<SystemTime>, String)>>,
}

impl WorkerFingerprintCache {
    pub fn hash_for(&self, worker_path: &Path) -> io::Result<String> {
        let canonical = fs::canonicalize(worker_path)?;
        let metadata = fs::metadata(&canonical)?;
        let len = metadata.len();
        let modified = metadata.modified().ok();
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| io::Error::other("worker fingerprint cache lock poisoned"))?;
        if let Some((path, cached_len, cached_modified, hash)) = guard.as_ref()
            && path == &canonical
            && *cached_len == len
            && *cached_modified == modified
        {
            return Ok(hash.clone());
        }
        let hash = protocol::hash(&fs::read(&canonical)?);
        *guard = Some((canonical, len, modified, hash.clone()));
        Ok(hash)
    }
}

/// Builds the deterministic L1 (pre-solve) cache key for a prepared simulation.
pub fn compute_pre_solve_key(
    worker_binary_hash: &str,
    engine: Engine,
    prepared: &PreparedSimulation,
    pda: Option<PdaConfig>,
    threads: Option<u32>,
) -> serde_json::Result<String> {
    let mut normalized_plan = prepared.output_plan.clone();
    if let ElementSelection::Ids(ids) = &mut normalized_plan.selection {
        for id in ids.iter_mut() {
            *id = id.to_ascii_uppercase();
        }
        ids.sort();
        ids.dedup();
    }
    normalized_plan.metrics.sort_by_key(|metric| *metric as u8);
    normalized_plan.metrics.dedup();
    let bytes = serde_json::to_vec(&(
        "hydro-presolve-v1",
        worker_binary_hash,
        engine,
        &prepared.source_model_hash,
        &prepared.materialized_model_hash,
        &prepared.external_dependencies,
        (pda, threads),
        normalized_plan,
    ))?;
    Ok(protocol::hash(&bytes))
}

/// Builds the deterministic L2 (evaluation) cache key for a solved simulation.
pub fn compute_evaluation_cache_key(
    simulation_key: &str,
    ruleset: &RuleSet,
    scenario_type: ScenarioType,
    capabilities: &ModelCapabilities,
    numerical_policy: &NumericalPolicy,
) -> serde_json::Result<String> {
    let ruleset_hash = protocol::hash(&serde_json::to_vec(ruleset)?);
    let bytes = serde_json::to_vec(&(
        "hydro-eval-v2-per-conduit-depth",
        simulation_key,
        &ruleset.ruleset_id,
        &ruleset.version,
        ruleset_hash,
        scenario_type,
        capabilities,
        numerical_policy,
    ))?;
    Ok(protocol::hash(&bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Dependency;
    use hydro_domain::facts::Metric;
    use hydro_domain::inp::FileAccess;
    use hydro_domain::output_plan::{OutputMode, OutputPlan, RetentionPolicy};
    use hydro_domain::units::{DurationSeconds, PressureUnit};

    fn capabilities() -> ModelCapabilities {
        ModelCapabilities {
            has_1d_network: true,
            has_surface_2d_coupling: false,
            is_calibrated: false,
            water_quality_enabled: false,
            has_ground_elevation_data: false,
            accident_baseline_demand_m3s: None,
        }
    }

    fn prepared() -> PreparedSimulation {
        PreparedSimulation {
            source_model_hash: "blake3:source".into(),
            materialized_model_hash: "blake3:materialized".into(),
            external_dependencies: vec![Dependency {
                section: "TIMESERIES".into(),
                line: 3,
                original_path: "rain.dat".into(),
                sandbox_path: "deps/dep_001.dat".into(),
                access: FileAccess::Read,
                hash: "blake3:dependency".into(),
            }],
            output_plan: OutputPlan {
                mode: OutputMode::Summary,
                metrics: vec![Metric::Pressure, Metric::Flow],
                selection: ElementSelection::Ids(vec!["J1".into(), "j2".into()]),
                report_interval: DurationSeconds(60.0),
                retention: RetentionPolicy::R1,
                preserve_raw_output: true,
            },
            estimated_output_bytes: 4096,
        }
    }

    fn key(prepared: &PreparedSimulation) -> String {
        compute_pre_solve_key("blake3:worker", Engine::Epanet, prepared, None, Some(1)).unwrap()
    }

    #[test]
    fn pre_solve_key_changes_with_dependency_bytes() {
        let mut changed = prepared();
        changed.external_dependencies[0].hash = "blake3:changed".into();
        assert_ne!(key(&prepared()), key(&changed));
    }

    #[test]
    fn pre_solve_key_changes_with_worker_binary() {
        let base = prepared();
        let first =
            compute_pre_solve_key("blake3:worker-a", Engine::Epanet, &base, None, Some(1)).unwrap();
        let second =
            compute_pre_solve_key("blake3:worker-b", Engine::Epanet, &base, None, Some(1)).unwrap();
        assert_ne!(first, second);
    }

    #[test]
    fn pre_solve_key_changes_with_output_plan() {
        let mut changed = prepared();
        changed.output_plan.report_interval = DurationSeconds(120.0);
        assert_ne!(key(&prepared()), key(&changed));
        let mut changed = prepared();
        changed.output_plan.retention = RetentionPolicy::R2;
        assert_ne!(key(&prepared()), key(&changed));
        let mut changed = prepared();
        changed.output_plan.preserve_raw_output = false;
        assert_ne!(key(&prepared()), key(&changed));
    }

    #[test]
    fn pre_solve_key_changes_with_pda_or_threads() {
        let base = prepared();
        let pda = Some(PdaConfig {
            minimum_pressure: 0.0,
            required_pressure: 20.0,
            pressure_exponent: 1.5,
            pressure_unit: PressureUnit::Psi,
        });
        assert_ne!(
            key(&base),
            compute_pre_solve_key("blake3:worker", Engine::Epanet, &base, pda, Some(1)).unwrap()
        );
        assert_ne!(
            key(&base),
            compute_pre_solve_key("blake3:worker", Engine::Epanet, &base, None, Some(4)).unwrap()
        );
    }

    #[test]
    fn pre_solve_key_normalizes_id_selection() {
        let base = prepared();
        let mut reordered = prepared();
        reordered.output_plan.selection =
            ElementSelection::Ids(vec!["j2".into(), "J1".into(), "J1".into()]);
        assert_eq!(key(&base), key(&reordered));
    }

    #[test]
    fn evaluation_key_changes_with_ruleset() {
        let ruleset = RuleSet::cn_gb_baseline();
        let base = compute_evaluation_cache_key(
            "blake3:simulation",
            &ruleset,
            ScenarioType::Normal,
            &capabilities(),
            &NumericalPolicy::default(),
        )
        .unwrap();
        let mut changed = ruleset.clone();
        changed.version = "changed".into();
        let other = compute_evaluation_cache_key(
            "blake3:simulation",
            &changed,
            ScenarioType::Normal,
            &capabilities(),
            &NumericalPolicy::default(),
        )
        .unwrap();
        assert_ne!(base, other);
    }

    #[test]
    fn worker_fingerprint_cache_recomputes_when_file_changes() {
        let path = std::env::temp_dir().join(format!(
            "hydro-worker-fingerprint-{}.bin",
            std::process::id()
        ));
        fs::write(&path, b"worker-one").unwrap();
        let cache = WorkerFingerprintCache::default();
        let first = cache.hash_for(&path).unwrap();
        assert_eq!(first, cache.hash_for(&path).unwrap());
        fs::write(&path, b"worker-two-longer").unwrap();
        let second = cache.hash_for(&path).unwrap();
        assert_ne!(first, second);
        let _ = fs::remove_file(path);
    }
}
