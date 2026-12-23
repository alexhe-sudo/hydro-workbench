//! Three-level raw-output retention engine (R0 / R1 / R2).

use crate::storage::{self, EventRecord, RunRecord, StorageError, WorkspaceStore};
use hydro_domain::output_plan::RetentionPolicy;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[cfg(windows)]
use std::os::windows::fs::MetadataExt;

const RAW_OUTPUT_FILES: [&str; 2] = ["model.out", "model.rpt"];

#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// Tunable limits for the R1 retention tier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionConfig {
    pub r1_keep_per_scenario: usize,
    pub r1_max_raw_bytes: u64,
}

impl Default for RetentionConfig {
    fn default() -> Self {
        Self {
            r1_keep_per_scenario: 2,
            r1_max_raw_bytes: 512 * 1024 * 1024,
        }
    }
}

/// Summary of one retention pass.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionReport {
    pub pruned_runs: Vec<String>,
    pub protected_r2_runs: usize,
    pub reclaimed_bytes: u64,
    pub remaining_raw_bytes: u64,
}

struct PlannedRun {
    run: RunRecord,
    project_id: String,
    policy: RetentionPolicy,
    artifact_dir: String,
    raw_bytes: u64,
}

/// Enforces R0/R1/R2 raw-output retention for successful unpruned runs.
///
/// Only `model.out` and `model.rpt` are deleted; structured artifacts such as
/// `facts.json`, `manifest.json`, `evaluation.json` and `cost.json` stay intact.
pub fn enforce_retention(
    store: &mut WorkspaceStore,
    config: &RetentionConfig,
) -> storage::Result<RetentionReport> {
    let mut planned = Vec::new();
    for (run, project_id) in store.list_prunable_success_runs()? {
        let policy = resolve_policy(&run);
        let artifact_dir = run.artifact_dir.clone().ok_or_else(|| {
            StorageError::InvalidData(format!("run {} has no artifact_dir", run.run_id))
        })?;
        let dir = validated_artifact_dir(store, &artifact_dir)?;
        let raw_bytes = raw_output_bytes(&dir)?;
        planned.push(PlannedRun {
            run,
            project_id,
            policy,
            artifact_dir,
            raw_bytes,
        });
    }

    let pruned_at = unix_seconds();
    let mut report = RetentionReport::default();
    let mut per_scenario_seen: HashMap<String, usize> = HashMap::new();
    let mut kept_r1_indices = Vec::new();
    for (index, item) in planned.iter().enumerate() {
        match item.policy {
            RetentionPolicy::R0 => {
                prune_planned(store, item, "policy", pruned_at, &mut report)?;
            }
            RetentionPolicy::R2 => {
                report.protected_r2_runs += 1;
                report.remaining_raw_bytes =
                    report.remaining_raw_bytes.saturating_add(item.raw_bytes);
            }
            RetentionPolicy::R1 => {
                let seen = per_scenario_seen
                    .entry(item.run.scenario_id.clone())
                    .or_insert(0);
                if *seen < config.r1_keep_per_scenario {
                    *seen += 1;
                    kept_r1_indices.push(index);
                    report.remaining_raw_bytes =
                        report.remaining_raw_bytes.saturating_add(item.raw_bytes);
                } else {
                    prune_planned(store, item, "window", pruned_at, &mut report)?;
                }
            }
        }
    }

    let mut remaining_r1_bytes = kept_r1_indices.iter().fold(0u64, |total, &index| {
        total.saturating_add(planned[index].raw_bytes)
    });
    kept_r1_indices.sort_by(|&left, &right| {
        let left = &planned[left].run;
        let right = &planned[right].run;
        left.started_at
            .cmp(&right.started_at)
            .then_with(|| left.run_id.cmp(&right.run_id))
    });
    for index in kept_r1_indices {
        if remaining_r1_bytes <= config.r1_max_raw_bytes {
            break;
        }
        let raw_bytes = planned[index].raw_bytes;
        prune_planned(store, &planned[index], "budget", pruned_at, &mut report)?;
        remaining_r1_bytes = remaining_r1_bytes.saturating_sub(raw_bytes);
        report.remaining_raw_bytes = report.remaining_raw_bytes.saturating_sub(raw_bytes);
    }
    Ok(report)
}

fn prune_planned(
    store: &mut WorkspaceStore,
    item: &PlannedRun,
    trigger: &'static str,
    pruned_at: i64,
    report: &mut RetentionReport,
) -> storage::Result<()> {
    let dir = validated_artifact_dir(store, &item.artifact_dir)?;
    let reclaimed = remove_raw_output_files(&dir)?;
    let event = EventRecord {
        event_id: 0,
        project_id: item.project_id.clone(),
        scenario_id: Some(item.run.scenario_id.clone()),
        run_id: Some(item.run.run_id.clone()),
        event_type: "retention.pruned".to_owned(),
        payload_json: serde_json::json!({
            "run_id": item.run.run_id.as_str(),
            "scenario_id": item.run.scenario_id.as_str(),
            "policy": policy_label(item.policy),
            "trigger": trigger,
            "reclaimed_bytes": reclaimed,
        })
        .to_string(),
        created_at: pruned_at,
    };
    store.mark_run_raw_output_pruned_with_event(&item.run.run_id, pruned_at, &event)?;
    report.pruned_runs.push(item.run.run_id.clone());
    report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(reclaimed);
    Ok(())
}

fn resolve_policy(run: &RunRecord) -> RetentionPolicy {
    if let Some(policy) = run.retention_policy.as_deref().and_then(parse_policy) {
        return policy;
    }
    if let Some(output_plan_json) = run.output_plan_json.as_deref()
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(output_plan_json)
        && let Some(policy) = value
            .get("retention")
            .and_then(serde_json::Value::as_str)
            .and_then(parse_policy)
    {
        return policy;
    }
    RetentionPolicy::R1
}

fn parse_policy(raw: &str) -> Option<RetentionPolicy> {
    let trimmed = raw.trim();
    let unquoted = if trimmed.starts_with('"') {
        serde_json::from_str::<String>(trimmed).ok()
    } else {
        None
    };
    let label = unquoted.as_deref().unwrap_or(trimmed);
    match label.trim().to_ascii_uppercase().as_str() {
        "R0" => Some(RetentionPolicy::R0),
        "R1" => Some(RetentionPolicy::R1),
        "R2" => Some(RetentionPolicy::R2),
        _ => None,
    }
}

fn policy_label(policy: RetentionPolicy) -> &'static str {
    match policy {
        RetentionPolicy::R0 => "R0",
        RetentionPolicy::R1 => "R1",
        RetentionPolicy::R2 => "R2",
    }
}

fn validated_artifact_dir(store: &WorkspaceStore, stored: &str) -> storage::Result<PathBuf> {
    let resolved = store.resolve_workspace_path(stored)?;
    let runs_dir = store.runs_dir();
    if !resolved.starts_with(runs_dir) || resolved == runs_dir {
        return Err(StorageError::InvalidPath(format!(
            "artifact_dir {stored:?} is not strictly inside runs directory"
        )));
    }
    let raw = Path::new(stored);
    let entry = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        store.root().join(raw)
    };
    match fs::symlink_metadata(&entry) {
        Ok(metadata) => {
            if is_link_like(&metadata) {
                return Err(StorageError::InvalidPath(format!(
                    "artifact_dir {stored:?} is a symlink or reparse point"
                )));
            }
            if !metadata.file_type().is_dir() {
                return Err(StorageError::InvalidPath(format!(
                    "artifact_dir {stored:?} is not a directory"
                )));
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(resolved)
}

fn raw_output_bytes(dir: &Path) -> storage::Result<u64> {
    let mut total = 0u64;
    for name in RAW_OUTPUT_FILES {
        let path = dir.join(name);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if !is_link_like(&metadata) && metadata.file_type().is_file() => {
                total = total.saturating_add(metadata.len());
            }
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(total)
}

fn remove_raw_output_files(dir: &Path) -> storage::Result<u64> {
    let mut reclaimed = 0u64;
    for name in RAW_OUTPUT_FILES {
        let path = dir.join(name);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if !is_link_like(&metadata) && metadata.file_type().is_file() => {
                let bytes = metadata.len();
                fs::remove_file(&path)?;
                reclaimed = reclaimed.saturating_add(bytes);
            }
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(reclaimed)
}

fn is_link_like(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn unix_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{ProjectRecord, RUN_STATUS_SUCCESS, ScenarioRecord};
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempWorkspace {
        path: PathBuf,
    }

    impl TempWorkspace {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "hydro-retention-{}-{}-{}",
                std::process::id(),
                unix_seconds(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn root(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempWorkspace {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn seed(store: &WorkspaceStore) {
        store
            .insert_project(&ProjectRecord {
                project_id: "p1".to_owned(),
                name: "Retention project".to_owned(),
                engine: "swmm".to_owned(),
                base_doc_hash: "a".repeat(64),
                created_at: 1_700_000_000,
                updated_at: 1_700_000_000,
                metadata_json: "{}".to_owned(),
            })
            .unwrap();
        for scenario_id in ["s1", "s2"] {
            store
                .insert_scenario(&ScenarioRecord {
                    scenario_id: scenario_id.to_owned(),
                    project_id: "p1".to_owned(),
                    parent_id: None,
                    name: format!("Scenario {scenario_id}"),
                    scenario_type: "root".to_owned(),
                    doc_hash: "b".repeat(64),
                    patch_plan_json: None,
                    patch_preview_json: None,
                    created_at: 1_700_000_000,
                    notes: String::new(),
                })
                .unwrap();
        }
    }

    fn add_run(
        store: &WorkspaceStore,
        run_id: &str,
        scenario_id: &str,
        started_at: i64,
        retention_policy: Option<&str>,
        output_plan_json: Option<&str>,
        files: &[(&str, usize)],
    ) -> PathBuf {
        let dir = store.runs_dir().join(run_id);
        fs::create_dir_all(&dir).unwrap();
        for (name, size) in files {
            fs::write(dir.join(name), vec![b'x'; *size]).unwrap();
        }
        let artifact_dir = store.to_workspace_relative(&dir).unwrap();
        store
            .insert_run(&RunRecord {
                run_id: run_id.to_owned(),
                scenario_id: scenario_id.to_owned(),
                simulation_key: None,
                status: RUN_STATUS_SUCCESS.to_owned(),
                engine_tag: None,
                output_plan_json: output_plan_json.map(str::to_owned),
                manifest_json: None,
                facts_path: None,
                artifact_dir: Some(artifact_dir),
                evaluation_json: None,
                cost_estimate_json: None,
                started_at,
                finished_at: Some(started_at + 1),
                error_message: None,
                pre_solve_key: None,
                evaluation_cache_key: None,
                retention_policy: retention_policy.map(str::to_owned),
                raw_output_pruned_at: None,
                cache_hit_source_run_id: None,
            })
            .unwrap();
        dir
    }

    #[test]
    fn r0_prunes_only_raw_outputs_and_records_event() {
        let temp = TempWorkspace::new();
        let mut store = WorkspaceStore::open(temp.root()).unwrap();
        seed(&store);
        let dir = add_run(
            &store,
            "r0-run",
            "s1",
            100,
            Some("R0"),
            None,
            &[
                ("model.out", 5),
                ("model.rpt", 7),
                ("facts.json", 11),
                ("manifest.json", 2),
                ("evaluation.json", 3),
                ("cost.json", 4),
            ],
        );
        let report = enforce_retention(&mut store, &RetentionConfig::default()).unwrap();
        assert_eq!(report.pruned_runs, vec!["r0-run"]);
        assert_eq!(report.protected_r2_runs, 0);
        assert_eq!(report.reclaimed_bytes, 12);
        assert_eq!(report.remaining_raw_bytes, 0);

        assert!(!dir.join("model.out").exists());
        assert!(!dir.join("model.rpt").exists());
        for (name, size) in [
            ("facts.json", 11),
            ("manifest.json", 2),
            ("evaluation.json", 3),
            ("cost.json", 4),
        ] {
            let path = dir.join(name);
            assert!(path.is_file(), "{name} must be preserved");
            assert_eq!(fs::read(path).unwrap().len(), size);
        }

        let events = store.list_events_after_filtered(0, Some("p1"), 10).unwrap();
        assert_eq!(events.len(), 1);
        let event = &events[0];
        assert_eq!(event.event_type, "retention.pruned");
        assert_eq!(event.project_id, "p1");
        assert_eq!(event.scenario_id.as_deref(), Some("s1"));
        assert_eq!(event.run_id.as_deref(), Some("r0-run"));
        let payload: serde_json::Value = serde_json::from_str(&event.payload_json).unwrap();
        assert_eq!(payload["run_id"], "r0-run");
        assert_eq!(payload["scenario_id"], "s1");
        assert_eq!(payload["policy"], "R0");
        assert_eq!(payload["trigger"], "policy");
        assert_eq!(payload["reclaimed_bytes"], 12);
        let run = store.get_run("r0-run").unwrap().unwrap();
        assert_eq!(run.raw_output_pruned_at, Some(event.created_at));
        assert_eq!(store.latest_event_id().unwrap(), event.event_id);

        let second = enforce_retention(&mut store, &RetentionConfig::default()).unwrap();
        assert_eq!(second, RetentionReport::default());
        assert_eq!(store.latest_event_id().unwrap(), event.event_id);
    }

    #[test]
    fn r1_window_keeps_newest_runs_per_scenario() {
        let temp = TempWorkspace::new();
        let mut store = WorkspaceStore::open(temp.root()).unwrap();
        seed(&store);
        let old = add_run(
            &store,
            "s1-old",
            "s1",
            100,
            None,
            Some("{\"retention\":\"R1\"}"),
            &[("model.out", 4), ("model.rpt", 6)],
        );
        let new = add_run(
            &store,
            "s1-new",
            "s1",
            300,
            Some("R1"),
            None,
            &[("model.out", 20)],
        );
        let other = add_run(
            &store,
            "s2-only",
            "s2",
            200,
            None,
            None,
            &[("model.rpt", 30)],
        );
        let config = RetentionConfig {
            r1_keep_per_scenario: 1,
            r1_max_raw_bytes: 1000,
        };
        let report = enforce_retention(&mut store, &config).unwrap();
        assert_eq!(report.pruned_runs, vec!["s1-old"]);
        assert_eq!(report.protected_r2_runs, 0);
        assert_eq!(report.reclaimed_bytes, 10);
        assert_eq!(report.remaining_raw_bytes, 50);
        assert!(!old.join("model.out").exists());
        assert!(!old.join("model.rpt").exists());
        assert!(new.join("model.out").is_file());
        assert!(other.join("model.rpt").is_file());
        assert!(
            store
                .get_run("s1-old")
                .unwrap()
                .unwrap()
                .raw_output_pruned_at
                .is_some()
        );
        assert_eq!(
            store
                .get_run("s1-new")
                .unwrap()
                .unwrap()
                .raw_output_pruned_at,
            None
        );
        assert_eq!(
            store
                .get_run("s2-only")
                .unwrap()
                .unwrap()
                .raw_output_pruned_at,
            None
        );

        let events = store.list_events_after_filtered(0, Some("p1"), 10).unwrap();
        assert_eq!(events.len(), 1);
        let payload: serde_json::Value = serde_json::from_str(&events[0].payload_json).unwrap();
        assert_eq!(payload["policy"], "R1");
        assert_eq!(payload["trigger"], "window");
        assert_eq!(payload["reclaimed_bytes"], 10);
    }

    #[test]
    fn r1_budget_prunes_globally_oldest_first() {
        let temp = TempWorkspace::new();
        let mut store = WorkspaceStore::open(temp.root()).unwrap();
        seed(&store);
        let oldest_a = add_run(
            &store,
            "a",
            "s1",
            100,
            Some("R1"),
            None,
            &[("model.out", 10)],
        );
        let oldest_b = add_run(
            &store,
            "b",
            "s2",
            100,
            Some("R1"),
            None,
            &[("model.out", 10)],
        );
        let newest = add_run(
            &store,
            "c",
            "s1",
            200,
            Some("R1"),
            None,
            &[("model.out", 10)],
        );
        let config = RetentionConfig {
            r1_keep_per_scenario: 5,
            r1_max_raw_bytes: 20,
        };
        let report = enforce_retention(&mut store, &config).unwrap();
        assert_eq!(report.pruned_runs, vec!["a"]);
        assert_eq!(report.reclaimed_bytes, 10);
        assert_eq!(report.remaining_raw_bytes, 20);
        assert!(!oldest_a.join("model.out").exists());
        assert!(oldest_b.join("model.out").is_file());
        assert!(newest.join("model.out").is_file());
        let events = store.list_events_after_filtered(0, Some("p1"), 10).unwrap();
        assert_eq!(events.len(), 1);
        let payload: serde_json::Value = serde_json::from_str(&events[0].payload_json).unwrap();
        assert_eq!(payload["run_id"], "a");
        assert_eq!(payload["policy"], "R1");
        assert_eq!(payload["trigger"], "budget");
    }

    #[test]
    fn r2_is_permanently_protected_and_excluded_from_r1_budget() {
        let temp = TempWorkspace::new();
        let mut store = WorkspaceStore::open(temp.root()).unwrap();
        seed(&store);
        let r2_dir = add_run(
            &store,
            "r2-run",
            "s1",
            100,
            Some("R2"),
            None,
            &[("model.out", 50), ("model.rpt", 30), ("facts.json", 5)],
        );
        let r1_dir = add_run(
            &store,
            "r1-run",
            "s1",
            200,
            Some("R1"),
            None,
            &[("model.out", 10), ("facts.json", 1)],
        );
        let config = RetentionConfig {
            r1_keep_per_scenario: 1,
            r1_max_raw_bytes: 10,
        };
        let report = enforce_retention(&mut store, &config).unwrap();
        assert!(report.pruned_runs.is_empty());
        assert_eq!(report.protected_r2_runs, 1);
        assert_eq!(report.reclaimed_bytes, 0);
        assert_eq!(report.remaining_raw_bytes, 90);
        assert!(r2_dir.join("model.out").is_file());
        assert!(r2_dir.join("model.rpt").is_file());
        assert!(r2_dir.join("facts.json").is_file());
        assert!(r1_dir.join("model.out").is_file());
        assert_eq!(
            store
                .get_run("r2-run")
                .unwrap()
                .unwrap()
                .raw_output_pruned_at,
            None
        );
        assert_eq!(
            store
                .get_run("r1-run")
                .unwrap()
                .unwrap()
                .raw_output_pruned_at,
            None
        );
        assert_eq!(store.latest_event_id().unwrap(), 0);

        let repeated = enforce_retention(&mut store, &config).unwrap();
        assert_eq!(repeated.protected_r2_runs, 1);
        assert_eq!(repeated.remaining_raw_bytes, 90);
        assert!(r2_dir.join("model.out").is_file());
    }

    #[test]
    fn outside_artifact_dir_is_rejected_without_deleting_files() {
        let temp = TempWorkspace::new();
        let workspace = temp.root().join("workspace");
        let outside = temp.root().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("model.out"), b"must-survive").unwrap();
        let mut store = WorkspaceStore::open(&workspace).unwrap();
        seed(&store);
        store
            .insert_run(&RunRecord {
                run_id: "escape".to_owned(),
                scenario_id: "s1".to_owned(),
                simulation_key: None,
                status: RUN_STATUS_SUCCESS.to_owned(),
                engine_tag: None,
                output_plan_json: None,
                manifest_json: None,
                facts_path: None,
                artifact_dir: Some(outside.to_string_lossy().into_owned()),
                evaluation_json: None,
                cost_estimate_json: None,
                started_at: 100,
                finished_at: Some(101),
                error_message: None,
                pre_solve_key: None,
                evaluation_cache_key: None,
                retention_policy: Some("R0".to_owned()),
                raw_output_pruned_at: None,
                cache_hit_source_run_id: None,
            })
            .unwrap();
        let result = enforce_retention(&mut store, &RetentionConfig::default());
        assert!(matches!(result, Err(StorageError::InvalidPath(_))));
        assert!(outside.join("model.out").is_file());
        assert_eq!(
            store
                .get_run("escape")
                .unwrap()
                .unwrap()
                .raw_output_pruned_at,
            None
        );
        assert_eq!(store.latest_event_id().unwrap(), 0);
    }
}
