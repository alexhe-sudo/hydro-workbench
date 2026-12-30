//! Startup recovery for interrupted runs and abandoned workspace artifacts.

use crate::storage::{self, EventRecord, RUN_STATUS_FAILED, RunTerminalUpdate, WorkspaceStore};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[cfg(windows)]
use std::os::windows::fs::MetadataExt;

const INTERRUPTED_MESSAGE: &str = "interrupted: hydro-server restarted before worker completed";

#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// Summary of the workspace repairs performed during startup recovery.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryReport {
    pub recovered_runs: Vec<String>,
    pub removed_staging_dirs: Vec<String>,
    pub removed_orphan_run_dirs: Vec<String>,
    pub removed_temp_blobs: Vec<String>,
    pub reclaimed_bytes: u64,
    #[serde(default)]
    pub recovered_retention_runs: Vec<String>,
}

/// Repairs the workspace after an unclean server shutdown.
///
/// Non-terminal runs are moved atomically to `failed` with a recovery event.
/// Pending retention prune intents are validated and completed idempotently.
/// Temporary blob files, `input-*` staging directories and unreferenced run
/// directories are removed without following links or reparse points.
pub fn recover_workspace(store: &mut WorkspaceStore) -> storage::Result<RecoveryReport> {
    recover_workspace_with_active_runs(store, &[])
}

/// Same as [`recover_workspace`], additionally protecting any artifact
/// directory pinned by an active chunk reader while completing retention
/// intents.
pub fn recover_workspace_with_active_runs(
    store: &mut WorkspaceStore,
    active_run_ids: &[String],
) -> storage::Result<RecoveryReport> {
    let mut report = RecoveryReport::default();
    let now = unix_seconds();

    for (run, project_id) in store.list_non_terminal_runs()? {
        let update = RunTerminalUpdate::failed(INTERRUPTED_MESSAGE, now);
        let event = EventRecord {
            event_id: 0,
            project_id,
            scenario_id: Some(run.scenario_id.clone()),
            run_id: Some(run.run_id.clone()),
            event_type: "run.recovered".to_owned(),
            payload_json: serde_json::json!({
                "run_id": run.run_id.as_str(),
                "scenario_id": run.scenario_id.as_str(),
                "previous_status": run.status.as_str(),
                "status": RUN_STATUS_FAILED,
                "reason": "crash_recovery",
            })
            .to_string(),
            created_at: now,
        };
        store.update_run_terminal_with_event(&run.run_id, &update, &event)?;
        report.recovered_runs.push(run.run_id);
    }

    let retention_recovery =
        crate::retention::recover_interrupted_retention(store, active_run_ids)?;
    report.recovered_retention_runs = retention_recovery.recovered_runs;
    report.reclaimed_bytes = report
        .reclaimed_bytes
        .saturating_add(retention_recovery.reclaimed_bytes);

    for entry in fs::read_dir(store.blobs_dir())? {
        let entry = entry?;
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with(".tmp.") {
            continue;
        }
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)?;
        if is_link_like(&metadata) || !metadata.file_type().is_file() {
            continue;
        }
        let bytes = metadata.len();
        fs::remove_file(&path)?;
        report
            .removed_temp_blobs
            .push(name.to_string_lossy().into_owned());
        report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(bytes);
    }

    let referenced_dirs: HashSet<PathBuf> = store
        .list_all_referenced_artifact_dirs()?
        .into_iter()
        .filter_map(|stored| store.resolve_workspace_path(&stored).ok())
        .filter(|path| path.exists())
        .collect();

    for entry in fs::read_dir(store.runs_dir())? {
        let entry = entry?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)?;
        if is_link_like(&metadata) || !metadata.file_type().is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("input-") {
            let bytes = directory_size(&path)?;
            fs::remove_dir_all(&path)?;
            report.removed_staging_dirs.push(name);
            report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(bytes);
            continue;
        }
        let Ok(canonical) = fs::canonicalize(&path) else {
            continue;
        };
        if referenced_dirs.contains(&canonical) {
            continue;
        }
        let bytes = directory_size(&path)?;
        fs::remove_dir_all(&path)?;
        report.removed_orphan_run_dirs.push(name);
        report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(bytes);
    }

    report.recovered_runs.sort();
    report.recovered_retention_runs.sort();
    report.removed_staging_dirs.sort();
    report.removed_orphan_run_dirs.sort();
    report.removed_temp_blobs.sort();
    Ok(report)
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

fn directory_size(path: &Path) -> io::Result<u64> {
    let metadata = fs::symlink_metadata(path)?;
    if is_link_like(&metadata) || !metadata.file_type().is_dir() {
        return Ok(0);
    }
    let mut total = 0u64;
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let child = entry.path();
        let metadata = fs::symlink_metadata(&child)?;
        if is_link_like(&metadata) {
            continue;
        }
        if metadata.file_type().is_dir() {
            total = total.saturating_add(directory_size(&child)?);
        } else if metadata.file_type().is_file() {
            total = total.saturating_add(metadata.len());
        }
    }
    Ok(total)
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
    use crate::storage::{
        ProjectRecord, RUN_STATUS_RUNNING, RUN_STATUS_SUCCESS, RunRecord, SCHEMA_V1, ScenarioRecord,
    };
    use rusqlite::{Connection, params};
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempWorkspace {
        path: PathBuf,
    }

    impl TempWorkspace {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "hydro-recovery-{}-{}-{}",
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

    fn project(id: &str) -> ProjectRecord {
        ProjectRecord {
            project_id: id.to_owned(),
            name: format!("Project {id}"),
            engine: "swmm".to_owned(),
            base_doc_hash: "a".repeat(64),
            created_at: 1_700_000_000,
            updated_at: 1_700_000_000,
            metadata_json: "{}".to_owned(),
        }
    }

    fn scenario(id: &str, project_id: &str) -> ScenarioRecord {
        ScenarioRecord {
            scenario_id: id.to_owned(),
            project_id: project_id.to_owned(),
            parent_id: None,
            name: format!("Scenario {id}"),
            scenario_type: "root".to_owned(),
            doc_hash: "b".repeat(64),
            patch_plan_json: None,
            patch_preview_json: None,
            created_at: 1_700_000_000,
            notes: String::new(),
        }
    }

    fn seed_project(store: &WorkspaceStore) {
        store.insert_project(&project("p1")).unwrap();
        store.insert_scenario(&scenario("s1", "p1")).unwrap();
    }

    fn run(
        id: &str,
        scenario_id: &str,
        status: &str,
        started_at: i64,
        artifact_dir: Option<String>,
    ) -> RunRecord {
        RunRecord {
            run_id: id.to_owned(),
            scenario_id: scenario_id.to_owned(),
            simulation_key: None,
            status: status.to_owned(),
            engine_tag: None,
            output_plan_json: None,
            manifest_json: None,
            facts_path: None,
            artifact_dir,
            evaluation_json: None,
            cost_estimate_json: None,
            started_at,
            finished_at: None,
            error_message: None,
            pre_solve_key: None,
            evaluation_cache_key: None,
            retention_policy: None,
            raw_output_pruned_at: None,
            cache_hit_source_run_id: None,
        }
    }

    #[test]
    fn v1_database_upgrades_to_v5_without_losing_runs() {
        let temp = TempWorkspace::new();
        let db_path = temp.root().join("workbench.sqlite3");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE schema_migrations (
                    version INTEGER PRIMARY KEY,
                    applied_at INTEGER NOT NULL
                );
                INSERT INTO schema_migrations(version, applied_at) VALUES (1, 1);",
            )
            .unwrap();
            conn.execute_batch(SCHEMA_V1).unwrap();
            conn.execute(
                "INSERT INTO projects (
                    project_id, name, engine, base_doc_hash, created_at, updated_at, metadata_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7);",
                params!["p1", "Legacy", "swmm", "a".repeat(64), 1, 1, "{}"],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO scenarios (
                    scenario_id, project_id, parent_id, name, scenario_type, doc_hash,
                    patch_plan_json, patch_preview_json, created_at, notes
                 ) VALUES (?1, ?2, NULL, ?3, ?4, ?5, NULL, NULL, ?6, ?7);",
                params!["s1", "p1", "Legacy root", "root", "b".repeat(64), 1, ""],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO runs (
                    run_id, scenario_id, simulation_key, status, engine_tag, output_plan_json,
                    manifest_json, facts_path, artifact_dir, evaluation_json, cost_estimate_json,
                    started_at, finished_at, error_message
                 ) VALUES (?1, ?2, ?3, ?4, NULL, NULL, NULL, NULL, NULL, NULL, NULL, ?5, NULL, NULL);",
                params!["legacy-run", "s1", "legacy-sim", "running", 42],
            )
            .unwrap();
        }

        let store = WorkspaceStore::open(temp.root()).unwrap();
        let legacy = store.get_run("legacy-run").unwrap().unwrap();
        assert_eq!(legacy.status, RUN_STATUS_RUNNING);
        assert_eq!(legacy.simulation_key.as_deref(), Some("legacy-sim"));
        assert_eq!(legacy.started_at, 42);
        assert_eq!(legacy.pre_solve_key, None);
        assert_eq!(legacy.evaluation_cache_key, None);
        assert_eq!(legacy.retention_policy, None);
        assert_eq!(legacy.raw_output_pruned_at, None);
        assert_eq!(legacy.cache_hit_source_run_id, None);

        let conn = Connection::open(store.db_path()).unwrap();
        let mut statement = conn.prepare("PRAGMA table_info(runs);").unwrap();
        let columns: HashSet<String> = statement
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        for column in [
            "pre_solve_key",
            "evaluation_cache_key",
            "retention_policy",
            "raw_output_pruned_at",
            "cache_hit_source_run_id",
        ] {
            assert!(columns.contains(column), "missing migrated column {column}");
        }
        let versions: Vec<i64> = conn
            .prepare("SELECT version FROM schema_migrations ORDER BY version;")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(versions, vec![1, 2, 3, 4, 5, 6]);
        assert!(store.patch_drafts("p1").unwrap().is_empty());
        let index_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'index'
                   AND name IN ('idx_runs_pre_solve_key', 'idx_runs_eval_cache_key');",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(index_count, 2);
        drop(statement);
        drop(conn);
        drop(store);

        {
            let reopened = WorkspaceStore::open(temp.root()).unwrap();
            assert_eq!(
                reopened.get_run("legacy-run").unwrap().unwrap().run_id,
                "legacy-run"
            );
            let conn = Connection::open(reopened.db_path()).unwrap();
            let mut statement = conn
                .prepare("SELECT version FROM schema_migrations ORDER BY version;")
                .unwrap();
            let versions: Vec<i64> = statement
                .query_map([], |row| row.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            assert_eq!(versions, vec![1, 2, 3, 4, 5, 6]);
        }
    }

    #[test]
    fn interrupted_tasks_keep_exact_run_identity_across_repeated_recovery() {
        use crate::application::WorkspaceService;
        use serde_json::json;
        let temp = TempWorkspace::new();
        {
            let store = WorkspaceStore::open(temp.root()).unwrap();
            seed_project(&store);
            store.insert_scenario(&scenario("s2", "p1")).unwrap();
            for (id, sc, status) in [
                ("zombie", "s1", RUN_STATUS_RUNNING),
                ("done", "s1", RUN_STATUS_SUCCESS),
                ("cancel", "s1", "cancelled"),
                ("other", "s2", RUN_STATUS_SUCCESS),
            ] {
                store.insert_run(&run(id, sc, status, 10, None)).unwrap();
            }
        }
        let open = || WorkspaceService::open(temp.root(), "unused".into()).unwrap();
        {
            let svc = open();
            let event = |kind, data| svc.gateway_event("p1", Some("s1"), kind, data).unwrap();
            for id in [
                "zombie", "done", "cancel", "other", "pending", "conflict", "early",
            ] {
                event("task.submitted", json!({"task_id":id,"reserved_run_id":id}));
            }
            event(
                "task.finished",
                json!({"task_id":"conflict","run_id":"done","status":"completed"}),
            );
            event(
                "task.finished",
                json!({"task_id":"early","run_id":null,"status":"failed"}),
            );
            event("task.submitted", json!({"task_id":"old"}));
            event("task.submitted", json!({"task_id":"legacy"}));
            event(
                "task.finished",
                json!({"task_id":"legacy","run_id":"done","status":"completed"}),
            );
        }
        for _ in 0..2 {
            let svc = open();
            svc.recover_workspace().unwrap();
            let read = |task| svc.task_history("p1", task).unwrap();
            for (task, status, id) in [
                ("zombie", "interrupted", Some("zombie")),
                ("done", "completed", Some("done")),
                ("cancel", "cancelled", Some("cancel")),
                ("pending", "interrupted", None),
                ("early", "failed", None),
                ("old", "interrupted", None),
                ("legacy", "completed", Some("done")),
            ] {
                let saved = read(task).unwrap();
                assert_eq!(saved["status"], status, "{task}");
                assert_eq!(saved["run_id"], json!(id), "{task}");
            }
            for id in ["other", "conflict", "missing"] {
                assert!(read(id).is_none());
            }
        }
    }

    #[test]
    fn zombie_running_run_is_failed_with_recovery_event() {
        let temp = TempWorkspace::new();
        let mut store = WorkspaceStore::open(temp.root()).unwrap();
        seed_project(&store);
        store
            .insert_run(&run("zombie", "s1", RUN_STATUS_RUNNING, 10, None))
            .unwrap();
        store
            .insert_run(&run("done", "s1", RUN_STATUS_SUCCESS, 20, None))
            .unwrap();

        let report = recover_workspace(&mut store).unwrap();
        assert_eq!(report.recovered_runs, vec!["zombie"]);
        let recovered = store.get_run("zombie").unwrap().unwrap();
        assert_eq!(recovered.status, RUN_STATUS_FAILED);
        assert_eq!(
            recovered.error_message.as_deref(),
            Some(INTERRUPTED_MESSAGE)
        );
        assert!(recovered.finished_at.is_some());
        let done = store.get_run("done").unwrap().unwrap();
        assert_eq!(done.status, RUN_STATUS_SUCCESS);
        assert_eq!(done.error_message, None);
        assert_eq!(done.finished_at, None);

        let events = store.list_events_after_filtered(0, Some("p1"), 10).unwrap();
        assert_eq!(events.len(), 1);
        let event = &events[0];
        assert_eq!(event.event_type, "run.recovered");
        assert_eq!(event.project_id, "p1");
        assert_eq!(event.scenario_id.as_deref(), Some("s1"));
        assert_eq!(event.run_id.as_deref(), Some("zombie"));
        let payload: serde_json::Value = serde_json::from_str(&event.payload_json).unwrap();
        assert_eq!(payload["run_id"], "zombie");
        assert_eq!(payload["scenario_id"], "s1");
        assert_eq!(payload["previous_status"], "running");
        assert_eq!(payload["status"], "failed");
        assert_eq!(payload["reason"], "crash_recovery");
        assert_eq!(store.latest_event_id().unwrap(), event.event_id);
        assert!(
            store
                .list_events_after_filtered(0, Some("other-project"), 10)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn recovery_precisely_cleans_workspace_and_keeps_referenced_runs() {
        let temp = TempWorkspace::new();
        let mut store = WorkspaceStore::open(temp.root()).unwrap();
        seed_project(&store);
        let runs_dir = store.runs_dir().to_path_buf();
        let blobs_dir = store.blobs_dir().to_path_buf();

        let valid = runs_dir.join("valid-relative");
        fs::create_dir_all(&valid).unwrap();
        fs::write(valid.join("facts.json"), b"facts").unwrap();
        fs::write(valid.join("model.out"), b"raw-output").unwrap();
        let stored_valid = store.to_workspace_relative(&valid).unwrap();
        assert_eq!(stored_valid, "runs/valid-relative");
        store
            .insert_run(&run(
                "valid-relative",
                "s1",
                RUN_STATUS_SUCCESS,
                10,
                Some(stored_valid),
            ))
            .unwrap();

        let valid_absolute = runs_dir.join("valid-absolute");
        fs::create_dir_all(&valid_absolute).unwrap();
        fs::write(valid_absolute.join("facts.json"), b"legacy-absolute").unwrap();
        store
            .insert_run(&run(
                "valid-absolute",
                "s1",
                RUN_STATUS_SUCCESS,
                20,
                Some(valid_absolute.to_string_lossy().into_owned()),
            ))
            .unwrap();

        let staging = runs_dir.join("input-dead-run");
        fs::create_dir_all(staging.join("nested")).unwrap();
        fs::write(staging.join("nested").join("input.inp"), b"12345").unwrap();
        let orphan = runs_dir.join("orphan-run");
        fs::create_dir_all(&orphan).unwrap();
        fs::write(orphan.join("model.out"), b"orphan-output").unwrap();
        let loose_file = runs_dir.join("loose.txt");
        fs::write(&loose_file, b"keep-me").unwrap();

        let temp_blob = blobs_dir.join(".tmp.123.0");
        fs::write(&temp_blob, b"temp-blob").unwrap();
        let good_blob = blobs_dir.join("good.inp");
        fs::write(&good_blob, b"good-blob").unwrap();
        let tmp_directory = blobs_dir.join(".tmp.directory");
        fs::create_dir_all(&tmp_directory).unwrap();
        fs::write(tmp_directory.join("keep.txt"), b"keep").unwrap();

        let expected_reclaimed = 5 + 13 + 9;
        let report = recover_workspace(&mut store).unwrap();
        assert!(report.recovered_runs.is_empty());
        assert_eq!(report.removed_staging_dirs, vec!["input-dead-run"]);
        assert_eq!(report.removed_orphan_run_dirs, vec!["orphan-run"]);
        assert_eq!(report.removed_temp_blobs, vec![".tmp.123.0"]);
        assert_eq!(report.reclaimed_bytes, expected_reclaimed);

        assert!(valid.join("facts.json").is_file());
        assert!(valid.join("model.out").is_file());
        assert!(valid_absolute.join("facts.json").is_file());
        assert!(!staging.exists());
        assert!(!orphan.exists());
        assert!(!temp_blob.exists());
        assert!(good_blob.is_file());
        assert!(loose_file.is_file());
        assert!(tmp_directory.join("keep.txt").is_file());
    }

    #[test]
    fn repeated_recovery_is_idempotent() {
        let temp = TempWorkspace::new();
        let mut store = WorkspaceStore::open(temp.root()).unwrap();
        seed_project(&store);
        let staging = store.runs_dir().join("input-orphan");
        fs::create_dir_all(&staging).unwrap();
        fs::write(staging.join("file.inp"), b"abc").unwrap();
        fs::write(store.blobs_dir().join(".tmp.42.0"), b"defg").unwrap();

        let first = recover_workspace(&mut store).unwrap();
        assert_eq!(first.reclaimed_bytes, 7);
        let second = recover_workspace(&mut store).unwrap();
        assert_eq!(second, RecoveryReport::default());
        assert!(!staging.exists());
        assert!(!store.blobs_dir().join(".tmp.42.0").exists());
    }
}
