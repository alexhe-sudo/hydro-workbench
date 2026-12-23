//! Local workbench storage: SQLite metadata plus content-addressed immutable
//! input files. Large model/data files never live in SQLite BLOB columns.

use crate::PROTECTED_PRIVATE_DIR;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    ffi::OsString,
    fmt,
    fs::{self, OpenOptions},
    io::{self, ErrorKind, Write},
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

/// Schema version written into `schema_migrations` by this module.
pub const SCHEMA_VERSION: i64 = 2;

/// Status value stored when a run starts.
pub const RUN_STATUS_RUNNING: &str = "running";
/// Status value recorded for a successful run.
pub const RUN_STATUS_SUCCESS: &str = "success";
/// Status value recorded for a failed run.
pub const RUN_STATUS_FAILED: &str = "failed";

const TERMINAL_STATUSES: [&str; 6] = [
    "success",
    "failed",
    "cancelled",
    "canceled",
    "timed_out",
    "timedout",
];

pub(crate) const SCHEMA_V1: &str = r#"
CREATE TABLE IF NOT EXISTS projects (
    project_id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    engine TEXT NOT NULL,
    base_doc_hash TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    metadata_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS scenarios (
    scenario_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(project_id) ON DELETE CASCADE,
    parent_id TEXT NULL REFERENCES scenarios(scenario_id),
    name TEXT NOT NULL,
    scenario_type TEXT NOT NULL,
    doc_hash TEXT NOT NULL,
    patch_plan_json TEXT NULL,
    patch_preview_json TEXT NULL,
    created_at INTEGER NOT NULL,
    notes TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_scenarios_project_parent
    ON scenarios(project_id, parent_id);

CREATE TABLE IF NOT EXISTS runs (
    run_id TEXT PRIMARY KEY,
    scenario_id TEXT NOT NULL REFERENCES scenarios(scenario_id) ON DELETE CASCADE,
    simulation_key TEXT NULL,
    status TEXT NOT NULL,
    engine_tag TEXT NULL,
    output_plan_json TEXT NULL,
    manifest_json TEXT NULL,
    facts_path TEXT NULL,
    artifact_dir TEXT NULL,
    evaluation_json TEXT NULL,
    cost_estimate_json TEXT NULL,
    started_at INTEGER NOT NULL,
    finished_at INTEGER NULL,
    error_message TEXT NULL
);
CREATE INDEX IF NOT EXISTS idx_runs_scenario
    ON runs(scenario_id, started_at DESC);
CREATE INDEX IF NOT EXISTS idx_runs_sim_key
    ON runs(simulation_key);

CREATE TABLE IF NOT EXISTS events (
    event_id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id TEXT NOT NULL,
    scenario_id TEXT NULL,
    run_id TEXT NULL,
    event_type TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_events_project
    ON events(project_id, event_id);
CREATE INDEX IF NOT EXISTS idx_events_task_lookup
    ON events(
        project_id,
        CASE WHEN json_valid(payload_json)
             THEN json_extract(payload_json, '$.task_id') END,
        event_id
    )
    WHERE event_type IN ('task.submitted', 'task.finished')
      AND CASE WHEN json_valid(payload_json)
               THEN json_type(payload_json, '$.task_id') END = 'text';
CREATE INDEX IF NOT EXISTS idx_events_run_recovered
    ON events(project_id, scenario_id, run_id)
    WHERE event_type = 'run.recovered';
"#;

const TASK_EVENTS_QUERY: &str = r#"
SELECT event_id, project_id, scenario_id, run_id, event_type, payload_json, created_at
FROM events
WHERE project_id = ?1
  AND event_type IN ('task.submitted', 'task.finished')
  AND CASE WHEN json_valid(payload_json)
           THEN json_type(payload_json, '$.task_id') END = 'text'
  AND CASE WHEN json_valid(payload_json)
           THEN json_extract(payload_json, '$.task_id') END = ?2
ORDER BY event_id ASC
LIMIT 3;
"#;

const RUN_RECOVERED_QUERY: &str = r#"
SELECT EXISTS (
    SELECT 1
    FROM events
    WHERE project_id = ?1
      AND scenario_id = ?2
      AND run_id = ?3
      AND event_type = 'run.recovered'
);
"#;

const RUN_V2_COLUMN_MIGRATIONS: [(&str, &str); 5] = [
    (
        "pre_solve_key",
        "ALTER TABLE runs ADD COLUMN pre_solve_key TEXT NULL;",
    ),
    (
        "evaluation_cache_key",
        "ALTER TABLE runs ADD COLUMN evaluation_cache_key TEXT NULL;",
    ),
    (
        "retention_policy",
        "ALTER TABLE runs ADD COLUMN retention_policy TEXT NULL;",
    ),
    (
        "raw_output_pruned_at",
        "ALTER TABLE runs ADD COLUMN raw_output_pruned_at INTEGER NULL;",
    ),
    (
        "cache_hit_source_run_id",
        "ALTER TABLE runs ADD COLUMN cache_hit_source_run_id TEXT NULL;",
    ),
];

const RUN_COLUMNS: &str = "run_id, scenario_id, simulation_key, status, engine_tag, \
    output_plan_json, manifest_json, facts_path, artifact_dir, evaluation_json, \
    cost_estimate_json, started_at, finished_at, error_message, pre_solve_key, \
    evaluation_cache_key, retention_policy, raw_output_pruned_at, cache_hit_source_run_id";

const RUN_COLUMNS_R: &str = "r.run_id, r.scenario_id, r.simulation_key, r.status, r.engine_tag, \
    r.output_plan_json, r.manifest_json, r.facts_path, r.artifact_dir, r.evaluation_json, \
    r.cost_estimate_json, r.started_at, r.finished_at, r.error_message, r.pre_solve_key, \
    r.evaluation_cache_key, r.retention_policy, r.raw_output_pruned_at, r.cache_hit_source_run_id";

/// Errors returned by the storage layer.
#[derive(Debug)]
pub enum StorageError {
    Io(io::Error),
    Sql(rusqlite::Error),
    WalUnavailable(String),
    UnsupportedSchema(i64),
    InvalidPath(String),
    InvalidHash(String),
    CorruptBlob {
        path: PathBuf,
        expected: String,
        actual: String,
    },
    InvalidData(String),
    NotFound(String),
    InvalidTransition(String),
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "storage I/O error: {error}"),
            Self::Sql(error) => write!(f, "SQLite error: {error}"),
            Self::WalUnavailable(mode) => write!(
                f,
                "SQLite journal_mode is {mode:?}, not \"wal\"; use a local volume that supports WAL"
            ),
            Self::UnsupportedSchema(version) => {
                write!(
                    f,
                    "database schema version {version} is newer than supported {SCHEMA_VERSION}"
                )
            }
            Self::InvalidPath(message) => write!(f, "invalid path: {message}"),
            Self::InvalidHash(hash) => write!(
                f,
                "invalid BLAKE3 hash {hash:?}; expected 64 hexadecimal characters"
            ),
            Self::CorruptBlob {
                path,
                expected,
                actual,
            } => write!(
                f,
                "blob {} failed integrity check: expected {expected}, got {actual}",
                path.display()
            ),
            Self::InvalidData(message) => write!(f, "invalid storage record: {message}"),
            Self::NotFound(what) => write!(f, "not found: {what}"),
            Self::InvalidTransition(message) => write!(f, "invalid run transition: {message}"),
        }
    }
}

impl std::error::Error for StorageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Sql(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for StorageError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<rusqlite::Error> for StorageError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sql(error)
    }
}

/// Result type used by the storage module.
pub type Result<T> = std::result::Result<T, StorageError>;

/// Rejects empty paths, parent traversal components, and any path that enters
/// the reserved private directory. The same rule protects external scenario
/// dependencies in `scenario.rs`.
pub fn validate_safe_path(path: &Path) -> io::Result<()> {
    if path.as_os_str().is_empty() {
        return Err(io::Error::new(ErrorKind::InvalidInput, "path is empty"));
    }
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "parent traversal is not allowed",
        ));
    }
    if path
        .components()
        .any(|component| component.as_os_str() == PROTECTED_PRIVATE_DIR)
    {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "protected private directory is not allowed",
        ));
    }
    Ok(())
}

/// Performs lexical safety validation plus canonical / symlink-aware checks across
/// the path itself, any dangling symlink target, and the nearest existing ancestor.
pub fn validate_canonical_safe_path(path: &Path) -> io::Result<()> {
    validate_safe_path(path)?;
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    validate_safe_path(&absolute)?;

    // Walk every existing prefix to catch symlinks (including dangling ones)
    // before any caller follows them on read or write.
    let mut probe = absolute.as_path();
    loop {
        match fs::symlink_metadata(probe) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    let link_target = fs::read_link(probe)?;
                    let resolved = if link_target.is_absolute() {
                        link_target
                    } else {
                        probe
                            .parent()
                            .unwrap_or_else(|| Path::new("."))
                            .join(link_target)
                    };
                    validate_safe_path(&resolved)?;
                    if resolved.exists() {
                        let canonical_target = fs::canonicalize(&resolved)?;
                        validate_safe_path(&canonical_target)?;
                    } else if let Some(parent) = resolved.parent()
                        && parent.exists()
                    {
                        let canonical_parent = fs::canonicalize(parent)?;
                        validate_safe_path(&canonical_parent)?;
                    }
                }
                if probe.exists() {
                    let canonical = fs::canonicalize(probe)?;
                    validate_safe_path(&canonical)?;
                }
                break;
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                let Some(parent) = probe.parent() else {
                    break;
                };
                if parent.as_os_str().is_empty() || parent == probe {
                    break;
                }
                probe = parent;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectRecord {
    pub project_id: String,
    pub name: String,
    pub engine: String,
    pub base_doc_hash: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub metadata_json: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScenarioRecord {
    pub scenario_id: String,
    pub project_id: String,
    pub parent_id: Option<String>,
    pub name: String,
    pub scenario_type: String,
    pub doc_hash: String,
    pub patch_plan_json: Option<String>,
    pub patch_preview_json: Option<String>,
    pub created_at: i64,
    pub notes: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunRecord {
    pub run_id: String,
    pub scenario_id: String,
    pub simulation_key: Option<String>,
    pub status: String,
    pub engine_tag: Option<String>,
    pub output_plan_json: Option<String>,
    pub manifest_json: Option<String>,
    pub facts_path: Option<String>,
    pub artifact_dir: Option<String>,
    pub evaluation_json: Option<String>,
    pub cost_estimate_json: Option<String>,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub error_message: Option<String>,
    #[serde(default)]
    pub pre_solve_key: Option<String>,
    #[serde(default)]
    pub evaluation_cache_key: Option<String>,
    #[serde(default)]
    pub retention_policy: Option<String>,
    #[serde(default)]
    pub raw_output_pruned_at: Option<i64>,
    #[serde(default)]
    pub cache_hit_source_run_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventRecord {
    /// Ignored on insertion; SQLite assigns the monotonically increasing id.
    pub event_id: i64,
    pub project_id: String,
    pub scenario_id: Option<String>,
    pub run_id: Option<String>,
    pub event_type: String,
    pub payload_json: String,
    pub created_at: i64,
}

/// Fields written by the single allowed terminal transition of a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunTerminalUpdate {
    pub status: String,
    pub simulation_key: Option<String>,
    pub engine_tag: Option<String>,
    pub output_plan_json: Option<String>,
    pub manifest_json: Option<String>,
    pub facts_path: Option<String>,
    pub artifact_dir: Option<String>,
    pub evaluation_json: Option<String>,
    pub cost_estimate_json: Option<String>,
    pub finished_at: i64,
    pub error_message: Option<String>,
    #[serde(default)]
    pub pre_solve_key: Option<String>,
    #[serde(default)]
    pub evaluation_cache_key: Option<String>,
    #[serde(default)]
    pub retention_policy: Option<String>,
    #[serde(default)]
    pub raw_output_pruned_at: Option<i64>,
    #[serde(default)]
    pub cache_hit_source_run_id: Option<String>,
}

impl RunTerminalUpdate {
    /// Convenience constructor for a failed/cancelled run without artifacts.
    pub fn failed(message: impl Into<String>, finished_at: i64) -> Self {
        Self {
            status: RUN_STATUS_FAILED.to_owned(),
            simulation_key: None,
            engine_tag: None,
            output_plan_json: None,
            manifest_json: None,
            facts_path: None,
            artifact_dir: None,
            evaluation_json: None,
            cost_estimate_json: None,
            finished_at,
            error_message: Some(message.into()),
            pre_solve_key: None,
            evaluation_cache_key: None,
            retention_policy: None,
            raw_output_pruned_at: None,
            cache_hit_source_run_id: None,
        }
    }
}

/// A SQLite metadata store rooted in one workbench directory.
pub struct WorkspaceStore {
    conn: Connection,
    root: PathBuf,
    blobs_dir: PathBuf,
    runs_dir: PathBuf,
    db_path: PathBuf,
}

impl WorkspaceStore {
    /// Opens (or creates) a workbench directory. Initialization is idempotent;
    /// WAL is mandatory and foreign keys are verified after being enabled.
    pub fn open(root: &Path) -> Result<Self> {
        validate_canonical_safe_path(root)
            .map_err(|error| StorageError::InvalidPath(error.to_string()))?;
        fs::create_dir_all(root)?;
        let root = fs::canonicalize(root)?;
        validate_safe_path(&root).map_err(|error| StorageError::InvalidPath(error.to_string()))?;

        let blobs_dir = root.join("blobs");
        let runs_dir = root.join("runs");
        let db_path = root.join("workbench.sqlite3");
        fs::create_dir_all(&blobs_dir)?;
        fs::create_dir_all(&runs_dir)?;
        let blobs_dir = fs::canonicalize(&blobs_dir)?;
        let runs_dir = fs::canonicalize(&runs_dir)?;
        if !blobs_dir.starts_with(&root) || !runs_dir.starts_with(&root) {
            return Err(StorageError::InvalidPath(
                "workspace subdirectories must reside inside workspace root".to_owned(),
            ));
        }
        validate_safe_path(&blobs_dir)
            .map_err(|error| StorageError::InvalidPath(error.to_string()))?;
        validate_safe_path(&runs_dir)
            .map_err(|error| StorageError::InvalidPath(error.to_string()))?;

        let conn = Connection::open(&db_path)?;
        conn.execute_batch("PRAGMA busy_timeout = 5000;")?;
        let mode: String = conn.query_row("PRAGMA journal_mode = WAL;", [], |row| row.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(StorageError::WalUnavailable(mode));
        }
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA synchronous = NORMAL;",
        )?;
        let foreign_keys: i64 = conn.query_row("PRAGMA foreign_keys;", [], |row| row.get(0))?;
        if foreign_keys != 1 {
            return Err(StorageError::InvalidData(
                "PRAGMA foreign_keys could not be enabled".to_owned(),
            ));
        }

        let store = Self {
            conn,
            root,
            blobs_dir,
            runs_dir,
            db_path,
        };
        store.initialize_schema()?;
        Ok(store)
    }

    /// Returns the SQLite library version compiled into the bundled dependency.
    #[must_use]
    pub fn sqlite_version(&self) -> String {
        rusqlite::version().to_owned()
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    #[must_use]
    pub fn blobs_dir(&self) -> &Path {
        &self.blobs_dir
    }

    #[must_use]
    pub fn runs_dir(&self) -> &Path {
        &self.runs_dir
    }

    #[must_use]
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Converts a path inside the workspace into a stable `/`-separated
    /// workspace-relative string. Missing tails are resolved through the
    /// nearest existing ancestor so callers may persist paths before creating
    /// the final files or directories.
    pub fn to_workspace_relative(&self, path: &Path) -> Result<String> {
        validate_canonical_safe_path(path)
            .map_err(|error| StorageError::InvalidPath(error.to_string()))?;
        let candidate = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.root.join(path)
        };
        validate_canonical_safe_path(&candidate)
            .map_err(|error| StorageError::InvalidPath(error.to_string()))?;
        let resolved = canonicalize_with_missing_tail(&candidate)
            .map_err(|error| StorageError::InvalidPath(error.to_string()))?;
        if !resolved.starts_with(&self.root) {
            return Err(StorageError::InvalidPath(format!(
                "path {} is outside workspace root {}",
                path.display(),
                self.root.display()
            )));
        }
        let relative = resolved
            .strip_prefix(&self.root)
            .map_err(|error| StorageError::InvalidPath(error.to_string()))?;
        let mut parts = Vec::new();
        for component in relative.components() {
            match component {
                Component::Normal(part) => {
                    let part = part.to_str().ok_or_else(|| {
                        StorageError::InvalidPath(format!(
                            "path {} is not valid UTF-8",
                            path.display()
                        ))
                    })?;
                    parts.push(part);
                }
                Component::CurDir => {}
                _ => {
                    return Err(StorageError::InvalidPath(format!(
                        "path {} contains an unsupported component",
                        path.display()
                    )));
                }
            }
        }
        Ok(parts.join("/"))
    }

    /// Resolves a stored workspace-relative path (or a legacy absolute path)
    /// and proves that its canonical location remains inside the workspace.
    pub fn resolve_workspace_path(&self, stored: &str) -> Result<PathBuf> {
        let raw = Path::new(stored);
        validate_safe_path(raw).map_err(|error| StorageError::InvalidPath(error.to_string()))?;
        let candidate = if raw.is_absolute() {
            raw.to_path_buf()
        } else {
            self.root.join(raw)
        };
        validate_canonical_safe_path(&candidate)
            .map_err(|error| StorageError::InvalidPath(error.to_string()))?;
        let resolved = canonicalize_with_missing_tail(&candidate)
            .map_err(|error| StorageError::InvalidPath(error.to_string()))?;
        if !resolved.starts_with(&self.root) {
            return Err(StorageError::InvalidPath(format!(
                "stored path {stored:?} resolves outside workspace root {}",
                self.root.display()
            )));
        }
        Ok(resolved)
    }

    fn initialize_schema(&self) -> Result<()> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_migrations (
                version INTEGER PRIMARY KEY,
                applied_at INTEGER NOT NULL
            );",
        )?;
        let current: Option<i64> =
            self.conn
                .query_row("SELECT MAX(version) FROM schema_migrations;", [], |row| {
                    row.get(0)
                })?;
        if let Some(version) = current
            && version > SCHEMA_VERSION
        {
            return Err(StorageError::UnsupportedSchema(version));
        }

        let tx = self.conn.unchecked_transaction()?;
        tx.execute_batch(SCHEMA_V1)?;
        let existing_columns: HashSet<String> = {
            let mut statement = tx.prepare("PRAGMA table_info(runs);")?;
            let rows = statement.query_map([], |row| row.get::<_, String>(1))?;
            let mut columns = HashSet::new();
            for row in rows {
                columns.insert(row?);
            }
            columns
        };
        for (column, migration) in RUN_V2_COLUMN_MIGRATIONS {
            if !existing_columns.contains(column) {
                tx.execute_batch(migration)?;
            }
        }
        tx.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_runs_pre_solve_key
                ON runs(pre_solve_key);
             CREATE INDEX IF NOT EXISTS idx_runs_eval_cache_key
                ON runs(evaluation_cache_key);",
        )?;
        let applied_at = unix_seconds();
        tx.execute(
            "INSERT OR IGNORE INTO schema_migrations(version, applied_at) VALUES (1, ?1);",
            params![applied_at],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO schema_migrations(version, applied_at) VALUES (?1, ?2);",
            params![SCHEMA_VERSION, applied_at],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Stores an `.inp` document under its BLAKE3 hex digest. Existing content
    /// is verified and reused; it is never silently overwritten.
    pub fn put_inp_blob(&self, bytes: &[u8]) -> Result<String> {
        let hash = blake3::hash(bytes).to_hex().to_string();
        let target = self.blob_path(&hash)?;
        if target.exists() {
            read_verified_blob(&target, &hash)?;
            return Ok(hash);
        }

        for attempt in 0..1000u32 {
            let temp = self.blobs_dir.join(format!(
                ".tmp.{}.{}",
                std::process::id(),
                unix_nanos().saturating_add(u128::from(attempt))
            ));
            let mut file = match OpenOptions::new().write(true).create_new(true).open(&temp) {
                Ok(file) => file,
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            };
            let write_result = file.write_all(bytes).and_then(|()| file.sync_all());
            drop(file);
            if let Err(error) = write_result {
                let _ = fs::remove_file(&temp);
                return Err(error.into());
            }

            match fs::rename(&temp, &target) {
                Ok(()) => return Ok(hash),
                Err(error) => {
                    let _ = fs::remove_file(&temp);
                    if target.exists() {
                        read_verified_blob(&target, &hash)?;
                        return Ok(hash);
                    }
                    return Err(error.into());
                }
            }
        }
        Err(StorageError::Io(io::Error::new(
            ErrorKind::AlreadyExists,
            "could not allocate a unique blob temporary file",
        )))
    }

    /// Reads a blob and verifies that its bytes still match the requested hash.
    pub fn get_inp_blob(&self, doc_hash: &str) -> Result<Vec<u8>> {
        let hash = validate_blob_hash(doc_hash)?;
        let path = self.blobs_dir.join(format!("{hash}.inp"));
        read_verified_blob(&path, &hash)
    }

    fn blob_path(&self, doc_hash: &str) -> Result<PathBuf> {
        let hash = validate_blob_hash(doc_hash)?;
        Ok(self.blobs_dir.join(format!("{hash}.inp")))
    }

    pub fn insert_project(&self, project: &ProjectRecord) -> Result<()> {
        insert_project_row(&self.conn, project)
    }

    pub fn get_project(&self, project_id: &str) -> Result<Option<ProjectRecord>> {
        self.conn
            .query_row(
                "SELECT project_id, name, engine, base_doc_hash, created_at, updated_at,
                        metadata_json
                 FROM projects WHERE project_id = ?1;",
                [project_id],
                project_from_row,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn list_projects(&self) -> Result<Vec<ProjectRecord>> {
        let mut statement = self.conn.prepare(
            "SELECT project_id, name, engine, base_doc_hash, created_at, updated_at,
                    metadata_json
             FROM projects ORDER BY created_at ASC, project_id ASC;",
        )?;
        let rows = statement.query_map([], project_from_row)?;
        collect_rows(rows)
    }

    /// Inserts a scenario after proving that its parent exists in the same
    /// project. Self-parenting is rejected explicitly.
    pub fn insert_scenario(&self, scenario: &ScenarioRecord) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        insert_scenario_row(&tx, scenario)?;
        tx.commit()?;
        Ok(())
    }

    pub fn get_scenario(&self, scenario_id: &str) -> Result<Option<ScenarioRecord>> {
        self.conn
            .query_row(
                "SELECT scenario_id, project_id, parent_id, name, scenario_type, doc_hash,
                        patch_plan_json, patch_preview_json, created_at, notes
                 FROM scenarios WHERE scenario_id = ?1;",
                [scenario_id],
                scenario_from_row,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn list_scenarios_by_project(&self, project_id: &str) -> Result<Vec<ScenarioRecord>> {
        let mut statement = self.conn.prepare(
            "SELECT scenario_id, project_id, parent_id, name, scenario_type, doc_hash,
                    patch_plan_json, patch_preview_json, created_at, notes
             FROM scenarios WHERE project_id = ?1
             ORDER BY created_at ASC, scenario_id ASC;",
        )?;
        let rows = statement.query_map([project_id], scenario_from_row)?;
        collect_rows(rows)
    }

    /// Appends a run. History is append-only; a repeated `run_id` fails the
    /// primary-key constraint instead of replacing the old row.
    pub fn insert_run(&self, run: &RunRecord) -> Result<()> {
        insert_run_row(&self.conn, run)
    }

    /// Performs the only permitted status transition: non-terminal -> terminal.
    /// A conditional UPDATE makes the transition atomic, so a terminal row can
    /// never be rewritten even by a concurrent caller.
    pub fn update_run_terminal(&self, run_id: &str, update: &RunTerminalUpdate) -> Result<()> {
        if !is_terminal_status(&update.status) {
            return Err(StorageError::InvalidTransition(format!(
                "{} is not a terminal status",
                update.status
            )));
        }
        let changed = apply_terminal_update(&self.conn, run_id, update)?;
        if changed == 1 {
            return Ok(());
        }
        match self.get_run(run_id)? {
            None => Err(StorageError::NotFound(format!("run {run_id}"))),
            Some(run) if is_terminal_status(&run.status) => {
                Err(StorageError::InvalidTransition(format!(
                    "run {run_id} is already terminal with status {}",
                    run.status
                )))
            }
            Some(_) => Err(StorageError::InvalidTransition(format!(
                "run {run_id} could not enter terminal state"
            ))),
        }
    }

    /// Scope before loading any evaluation. No artifact paths or source metadata are selected.
    pub(crate) fn project_evaluation(
        &self,
        project_id: &str,
        run_id: &str,
    ) -> Result<Option<(String, String)>> {
        self.conn
            .query_row(
                "SELECT r.scenario_id, r.evaluation_json FROM runs r
             INNER JOIN scenarios s ON s.scenario_id = r.scenario_id
             WHERE s.project_id = ?1 AND r.run_id = ?2 AND r.evaluation_json IS NOT NULL",
                params![project_id, run_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn get_run(&self, run_id: &str) -> Result<Option<RunRecord>> {
        let sql = format!("SELECT {RUN_COLUMNS} FROM runs WHERE run_id = ?1;");
        self.conn
            .query_row(&sql, [run_id], run_from_row)
            .optional()
            .map_err(Into::into)
    }

    pub fn insert_scenario_with_event(
        &mut self,
        scenario: &ScenarioRecord,
        event: &EventRecord,
    ) -> Result<i64> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO scenarios (
                scenario_id, project_id, parent_id, name, scenario_type, doc_hash,
                patch_plan_json, patch_preview_json, created_at, notes
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10);",
            params![
                scenario.scenario_id,
                scenario.project_id,
                scenario.parent_id,
                scenario.name,
                scenario.scenario_type,
                scenario.doc_hash,
                scenario.patch_plan_json,
                scenario.patch_preview_json,
                scenario.created_at,
                scenario.notes,
            ],
        )?;
        let event_id = insert_event_row(&tx, event)?;
        tx.commit()?;
        Ok(event_id)
    }

    pub fn insert_run_with_event(&mut self, run: &RunRecord, event: &EventRecord) -> Result<i64> {
        let tx = self.conn.transaction()?;
        insert_run_row(&tx, run)?;
        let event_id = insert_event_row(&tx, event)?;
        tx.commit()?;
        Ok(event_id)
    }

    pub fn update_run_terminal_with_event(
        &mut self,
        run_id: &str,
        update: &RunTerminalUpdate,
        event: &EventRecord,
    ) -> Result<i64> {
        if !is_terminal_status(&update.status) {
            return Err(StorageError::InvalidTransition(format!(
                "{} is not a terminal status",
                update.status
            )));
        }
        let tx = self.conn.transaction()?;
        let changed = apply_terminal_update(&tx, run_id, update)?;
        if changed != 1 {
            drop(tx);
            return match self.get_run(run_id)? {
                None => Err(StorageError::NotFound(format!("run {run_id}"))),
                Some(run) if is_terminal_status(&run.status) => {
                    Err(StorageError::InvalidTransition(format!(
                        "run {run_id} is already terminal with status {}",
                        run.status
                    )))
                }
                Some(_) => Err(StorageError::InvalidTransition(format!(
                    "run {run_id} could not enter terminal state"
                ))),
            };
        }
        let event_id = insert_event_row(&tx, event)?;
        tx.commit()?;
        Ok(event_id)
    }

    pub fn list_runs_by_scenario(&self, scenario_id: &str) -> Result<Vec<RunRecord>> {
        let sql = format!(
            "SELECT {RUN_COLUMNS} FROM runs WHERE scenario_id = ?1
             ORDER BY started_at DESC, run_id DESC;"
        );
        let mut statement = self.conn.prepare(&sql)?;
        let rows = statement.query_map([scenario_id], run_from_row)?;
        collect_rows(rows)
    }

    pub fn list_non_terminal_runs(&self) -> Result<Vec<(RunRecord, String)>> {
        let sql = format!(
            "SELECT {RUN_COLUMNS_R}, s.project_id
             FROM runs r
             JOIN scenarios s ON s.scenario_id = r.scenario_id
             WHERE LOWER(r.status) NOT IN
                 ('success', 'failed', 'cancelled', 'canceled', 'timed_out', 'timedout')
             ORDER BY r.started_at ASC, r.run_id ASC;"
        );
        let mut statement = self.conn.prepare(&sql)?;
        let rows = statement.query_map([], |row| {
            Ok((run_from_row(row)?, row.get::<_, String>(19)?))
        })?;
        collect_rows(rows)
    }

    pub fn list_all_referenced_artifact_dirs(&self) -> Result<Vec<String>> {
        let mut statement = self.conn.prepare(
            "SELECT DISTINCT artifact_dir FROM runs
             WHERE artifact_dir IS NOT NULL AND TRIM(artifact_dir) != ''
             ORDER BY artifact_dir ASC;",
        )?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        collect_rows(rows)
    }

    pub fn list_prunable_success_runs(&self) -> Result<Vec<(RunRecord, String)>> {
        let sql = format!(
            "SELECT {RUN_COLUMNS_R}, s.project_id
             FROM runs r
             JOIN scenarios s ON s.scenario_id = r.scenario_id
             WHERE LOWER(r.status) = 'success'
               AND r.raw_output_pruned_at IS NULL
               AND r.artifact_dir IS NOT NULL
             ORDER BY r.started_at DESC, r.run_id DESC;"
        );
        let mut statement = self.conn.prepare(&sql)?;
        let rows = statement.query_map([], |row| {
            Ok((run_from_row(row)?, row.get::<_, String>(19)?))
        })?;
        collect_rows(rows)
    }

    pub fn find_latest_success_run_by_simulation_key(
        &self,
        simulation_key: &str,
    ) -> Result<Option<RunRecord>> {
        let sql = format!(
            "SELECT {RUN_COLUMNS}
             FROM runs
             WHERE simulation_key = ?1 AND LOWER(status) = 'success'
             ORDER BY started_at DESC, run_id DESC
             LIMIT 1;"
        );
        self.conn
            .query_row(&sql, [simulation_key], run_from_row)
            .optional()
            .map_err(Into::into)
    }

    pub fn find_latest_success_run_by_pre_solve_key(
        &self,
        pre_solve_key: &str,
    ) -> Result<Option<RunRecord>> {
        let sql = format!(
            "SELECT {RUN_COLUMNS}
             FROM runs
             WHERE pre_solve_key = ?1 AND LOWER(status) = 'success'
             ORDER BY (raw_output_pruned_at IS NOT NULL) ASC,
                      started_at DESC, run_id DESC
             LIMIT 1;"
        );
        self.conn
            .query_row(&sql, [pre_solve_key], run_from_row)
            .optional()
            .map_err(Into::into)
    }

    pub fn find_latest_success_run_by_eval_key(
        &self,
        evaluation_cache_key: &str,
    ) -> Result<Option<RunRecord>> {
        let sql = format!(
            "SELECT {RUN_COLUMNS}
             FROM runs
             WHERE evaluation_cache_key = ?1 AND LOWER(status) = 'success'
             ORDER BY started_at DESC, run_id DESC
             LIMIT 1;"
        );
        self.conn
            .query_row(&sql, [evaluation_cache_key], run_from_row)
            .optional()
            .map_err(Into::into)
    }

    pub fn mark_run_raw_output_pruned_with_event(
        &mut self,
        run_id: &str,
        pruned_at: i64,
        event: &EventRecord,
    ) -> Result<i64> {
        let tx = self.conn.transaction()?;
        let changed = tx.execute(
            "UPDATE runs SET raw_output_pruned_at = ?1 WHERE run_id = ?2;",
            params![pruned_at, run_id],
        )?;
        if changed == 0 {
            return Err(StorageError::NotFound(format!("run {run_id}")));
        }
        let event_id = insert_event_row(&tx, event)?;
        tx.commit()?;
        Ok(event_id)
    }

    /// Appends an event and returns its database-assigned monotonic id.
    pub fn append_event(&self, event: &EventRecord) -> Result<i64> {
        insert_event_row(&self.conn, event)
    }

    pub fn list_events_after(&self, after_event_id: i64, limit: usize) -> Result<Vec<EventRecord>> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut statement = self.conn.prepare(
            "SELECT event_id, project_id, scenario_id, run_id, event_type, payload_json,
                    created_at
             FROM events WHERE event_id > ?1
             ORDER BY event_id ASC LIMIT ?2;",
        )?;
        let rows = statement.query_map(params![after_event_id, limit], event_from_row)?;
        collect_rows(rows)
    }

    pub fn list_events_after_filtered(
        &self,
        after_event_id: i64,
        project_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<EventRecord>> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut statement = self.conn.prepare(
            "SELECT event_id, project_id, scenario_id, run_id, event_type, payload_json,
                    created_at
             FROM events
             WHERE event_id > ?1 AND (?2 IS NULL OR project_id = ?2)
             ORDER BY event_id ASC LIMIT ?3;",
        )?;
        let rows =
            statement.query_map(params![after_event_id, project_id, limit], event_from_row)?;
        collect_rows(rows)
    }

    /// Returns at most three task lifecycle events whose payload has an exact
    /// string `task_id`. Invalid JSON rows are excluded by the SQL predicate.
    pub(crate) fn task_events(&self, project: &str, task: &str) -> Result<Vec<EventRecord>> {
        let mut statement = self.conn.prepare(TASK_EVENTS_QUERY)?;
        let rows = statement.query_map(params![project, task], event_from_row)?;
        collect_rows(rows)
    }

    /// Checks for a recovery event bound to the exact project, scenario, and run.
    pub(crate) fn was_run_recovered(
        &self,
        project: &str,
        scenario: &str,
        run: &str,
    ) -> Result<bool> {
        self.conn
            .query_row(
                RUN_RECOVERED_QUERY,
                params![project, scenario, run],
                |row| row.get(0),
            )
            .map_err(Into::into)
    }

    pub fn latest_event_id(&self) -> Result<i64> {
        self.conn
            .query_row(
                "SELECT COALESCE(MAX(event_id), 0) FROM events;",
                [],
                |row| row.get(0),
            )
            .map_err(Into::into)
    }

    /// Atomically creates a project, its root scenario, and initial events.
    /// Any validation failure or SQLite error rolls the whole transaction back.
    pub fn create_project_with_root_scenario(
        &self,
        project: &ProjectRecord,
        root_scenario: &ScenarioRecord,
        initial_events: &[EventRecord],
    ) -> Result<()> {
        if root_scenario.project_id != project.project_id {
            return Err(StorageError::InvalidData(format!(
                "root scenario {} belongs to project {}, expected {}",
                root_scenario.scenario_id, root_scenario.project_id, project.project_id
            )));
        }
        if root_scenario.parent_id.is_some() {
            return Err(StorageError::InvalidData(
                "root scenario must not have a parent_id".to_owned(),
            ));
        }
        for event in initial_events {
            if event.project_id != project.project_id {
                return Err(StorageError::InvalidData(format!(
                    "initial event belongs to project {}, expected {}",
                    event.project_id, project.project_id
                )));
            }
        }

        let tx = self.conn.unchecked_transaction()?;
        insert_project_row(&tx, project)?;
        insert_scenario_row(&tx, root_scenario)?;
        for event in initial_events {
            insert_event_row(&tx, event)?;
        }
        tx.commit()?;
        Ok(())
    }
}

fn canonicalize_with_missing_tail(path: &Path) -> io::Result<PathBuf> {
    let mut suffix: Vec<OsString> = Vec::new();
    let mut probe = path.to_path_buf();
    loop {
        match fs::canonicalize(&probe) {
            Ok(mut base) => {
                for component in suffix.iter().rev() {
                    base.push(component);
                }
                return Ok(base);
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                let Some(name) = probe.file_name() else {
                    return Err(error);
                };
                suffix.push(name.to_os_string());
                let Some(parent) = probe.parent() else {
                    return Err(error);
                };
                if parent == probe {
                    return Err(error);
                }
                probe = parent.to_path_buf();
            }
            Err(error) => return Err(error),
        }
    }
}

fn unix_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn unix_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}

/// A run status is terminal exactly when it is one of the recognized final
/// states. Matching is case-insensitive so serialized PascalCase statuses work.
#[must_use]
pub fn is_terminal_status(status: &str) -> bool {
    TERMINAL_STATUSES
        .iter()
        .any(|terminal| status.eq_ignore_ascii_case(terminal))
}

fn validate_blob_hash(doc_hash: &str) -> Result<String> {
    if doc_hash.len() != 64 || !doc_hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(StorageError::InvalidHash(doc_hash.to_owned()));
    }
    Ok(doc_hash.to_ascii_lowercase())
}

fn read_verified_blob(path: &Path, expected: &str) -> Result<Vec<u8>> {
    let bytes = fs::read(path)?;
    let actual = blake3::hash(&bytes).to_hex().to_string();
    if actual != expected {
        return Err(StorageError::CorruptBlob {
            path: path.to_path_buf(),
            expected: expected.to_owned(),
            actual,
        });
    }
    Ok(bytes)
}

fn insert_project_row(conn: &Connection, project: &ProjectRecord) -> Result<()> {
    conn.execute(
        "INSERT INTO projects (
            project_id, name, engine, base_doc_hash, created_at, updated_at, metadata_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7);",
        params![
            project.project_id,
            project.name,
            project.engine,
            project.base_doc_hash,
            project.created_at,
            project.updated_at,
            project.metadata_json,
        ],
    )?;
    Ok(())
}

fn insert_run_row(conn: &Connection, run: &RunRecord) -> Result<()> {
    conn.execute(
        "INSERT INTO runs (
            run_id, scenario_id, simulation_key, status, engine_tag, output_plan_json,
            manifest_json, facts_path, artifact_dir, evaluation_json, cost_estimate_json,
            started_at, finished_at, error_message, pre_solve_key, evaluation_cache_key,
            retention_policy, raw_output_pruned_at, cache_hit_source_run_id
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
            ?17, ?18, ?19
         );",
        params![
            run.run_id,
            run.scenario_id,
            run.simulation_key,
            run.status,
            run.engine_tag,
            run.output_plan_json,
            run.manifest_json,
            run.facts_path,
            run.artifact_dir,
            run.evaluation_json,
            run.cost_estimate_json,
            run.started_at,
            run.finished_at,
            run.error_message,
            run.pre_solve_key,
            run.evaluation_cache_key,
            run.retention_policy,
            run.raw_output_pruned_at,
            run.cache_hit_source_run_id,
        ],
    )?;
    Ok(())
}

fn apply_terminal_update(
    conn: &Connection,
    run_id: &str,
    update: &RunTerminalUpdate,
) -> Result<usize> {
    Ok(conn.execute(
        "UPDATE runs SET
            status = ?1,
            simulation_key = COALESCE(simulation_key, ?2),
            engine_tag = COALESCE(?3, engine_tag),
            output_plan_json = COALESCE(?4, output_plan_json),
            manifest_json = ?5,
            facts_path = ?6,
            artifact_dir = ?7,
            evaluation_json = ?8,
            cost_estimate_json = ?9,
            finished_at = ?10,
            error_message = ?11,
            pre_solve_key = COALESCE(?12, pre_solve_key),
            evaluation_cache_key = COALESCE(?13, evaluation_cache_key),
            retention_policy = COALESCE(?14, retention_policy),
            raw_output_pruned_at = COALESCE(?15, raw_output_pruned_at),
            cache_hit_source_run_id = COALESCE(?16, cache_hit_source_run_id)
         WHERE run_id = ?17
           AND LOWER(status) NOT IN
               ('success', 'failed', 'cancelled', 'canceled', 'timed_out', 'timedout');",
        params![
            update.status,
            update.simulation_key,
            update.engine_tag,
            update.output_plan_json,
            update.manifest_json,
            update.facts_path,
            update.artifact_dir,
            update.evaluation_json,
            update.cost_estimate_json,
            update.finished_at,
            update.error_message,
            update.pre_solve_key,
            update.evaluation_cache_key,
            update.retention_policy,
            update.raw_output_pruned_at,
            update.cache_hit_source_run_id,
            run_id,
        ],
    )?)
}

fn insert_scenario_row(conn: &Connection, scenario: &ScenarioRecord) -> Result<()> {
    if let Some(parent_id) = &scenario.parent_id {
        if parent_id.as_str() == scenario.scenario_id {
            return Err(StorageError::InvalidData(format!(
                "scenario {} cannot be its own parent",
                scenario.scenario_id
            )));
        }
        let parent_project: Option<String> = conn
            .query_row(
                "SELECT project_id FROM scenarios WHERE scenario_id = ?1;",
                [parent_id],
                |row| row.get(0),
            )
            .optional()?;
        match parent_project {
            Some(project_id) if project_id == scenario.project_id => {}
            Some(project_id) => {
                return Err(StorageError::InvalidData(format!(
                    "parent scenario {parent_id} belongs to project {project_id}, not {}",
                    scenario.project_id
                )));
            }
            None => {
                return Err(StorageError::InvalidData(format!(
                    "parent scenario {parent_id} does not exist"
                )));
            }
        }
    }
    conn.execute(
        "INSERT INTO scenarios (
            scenario_id, project_id, parent_id, name, scenario_type, doc_hash,
            patch_plan_json, patch_preview_json, created_at, notes
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10);",
        params![
            scenario.scenario_id,
            scenario.project_id,
            scenario.parent_id,
            scenario.name,
            scenario.scenario_type,
            scenario.doc_hash,
            scenario.patch_plan_json,
            scenario.patch_preview_json,
            scenario.created_at,
            scenario.notes,
        ],
    )?;
    Ok(())
}

fn insert_event_row(conn: &Connection, event: &EventRecord) -> Result<i64> {
    conn.execute(
        "INSERT INTO events (
            project_id, scenario_id, run_id, event_type, payload_json, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6);",
        params![
            event.project_id,
            event.scenario_id,
            event.run_id,
            event.event_type,
            event.payload_json,
            event.created_at,
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

fn collect_rows<T>(
    rows: rusqlite::MappedRows<'_, impl FnMut(&Row<'_>) -> rusqlite::Result<T>>,
) -> Result<Vec<T>> {
    let mut records = Vec::new();
    for row in rows {
        records.push(row?);
    }
    Ok(records)
}

fn project_from_row(row: &Row<'_>) -> rusqlite::Result<ProjectRecord> {
    Ok(ProjectRecord {
        project_id: row.get(0)?,
        name: row.get(1)?,
        engine: row.get(2)?,
        base_doc_hash: row.get(3)?,
        created_at: row.get(4)?,
        updated_at: row.get(5)?,
        metadata_json: row.get(6)?,
    })
}

fn scenario_from_row(row: &Row<'_>) -> rusqlite::Result<ScenarioRecord> {
    Ok(ScenarioRecord {
        scenario_id: row.get(0)?,
        project_id: row.get(1)?,
        parent_id: row.get(2)?,
        name: row.get(3)?,
        scenario_type: row.get(4)?,
        doc_hash: row.get(5)?,
        patch_plan_json: row.get(6)?,
        patch_preview_json: row.get(7)?,
        created_at: row.get(8)?,
        notes: row.get(9)?,
    })
}

fn run_from_row(row: &Row<'_>) -> rusqlite::Result<RunRecord> {
    Ok(RunRecord {
        run_id: row.get(0)?,
        scenario_id: row.get(1)?,
        simulation_key: row.get(2)?,
        status: row.get(3)?,
        engine_tag: row.get(4)?,
        output_plan_json: row.get(5)?,
        manifest_json: row.get(6)?,
        facts_path: row.get(7)?,
        artifact_dir: row.get(8)?,
        evaluation_json: row.get(9)?,
        cost_estimate_json: row.get(10)?,
        started_at: row.get(11)?,
        finished_at: row.get(12)?,
        error_message: row.get(13)?,
        pre_solve_key: row.get(14)?,
        evaluation_cache_key: row.get(15)?,
        retention_policy: row.get(16)?,
        raw_output_pruned_at: row.get(17)?,
        cache_hit_source_run_id: row.get(18)?,
    })
}

fn event_from_row(row: &Row<'_>) -> rusqlite::Result<EventRecord> {
    Ok(EventRecord {
        event_id: row.get(0)?,
        project_id: row.get(1)?,
        scenario_id: row.get(2)?,
        run_id: row.get(3)?,
        event_type: row.get(4)?,
        payload_json: row.get(5)?,
        created_at: row.get(6)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempWorkspace {
        path: PathBuf,
    }

    impl TempWorkspace {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "hydro-storage-{}-{}-{}",
                std::process::id(),
                unix_nanos(),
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

    fn scenario(
        id: &str,
        project_id: &str,
        parent_id: Option<&str>,
        created_at: i64,
    ) -> ScenarioRecord {
        ScenarioRecord {
            scenario_id: id.to_owned(),
            project_id: project_id.to_owned(),
            parent_id: parent_id.map(str::to_owned),
            name: format!("Scenario {id}"),
            scenario_type: if parent_id.is_some() { "child" } else { "root" }.to_owned(),
            doc_hash: "b".repeat(64),
            patch_plan_json: None,
            patch_preview_json: None,
            created_at,
            notes: String::new(),
        }
    }

    fn event(id: i64, project_id: &str, event_type: &str) -> EventRecord {
        EventRecord {
            event_id: id,
            project_id: project_id.to_owned(),
            scenario_id: None,
            run_id: None,
            event_type: event_type.to_owned(),
            payload_json: "{}".to_owned(),
            created_at: 1_700_000_100 + id,
        }
    }

    fn run(id: &str, scenario_id: &str, simulation_key: &str, started_at: i64) -> RunRecord {
        RunRecord {
            run_id: id.to_owned(),
            scenario_id: scenario_id.to_owned(),
            simulation_key: Some(simulation_key.to_owned()),
            status: RUN_STATUS_RUNNING.to_owned(),
            engine_tag: Some("worker-test".to_owned()),
            output_plan_json: Some("{\"selection\":\"all\"}".to_owned()),
            manifest_json: None,
            facts_path: None,
            artifact_dir: None,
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
    fn sqlite_setup_uses_wal_and_foreign_keys() {
        let temp = TempWorkspace::new();
        let store = WorkspaceStore::open(temp.root()).unwrap();
        let mode: String = store
            .conn
            .query_row("PRAGMA journal_mode;", [], |row| row.get(0))
            .unwrap();
        let foreign_keys: i64 = store
            .conn
            .query_row("PRAGMA foreign_keys;", [], |row| row.get(0))
            .unwrap();
        let busy_timeout: i64 = store
            .conn
            .query_row("PRAGMA busy_timeout;", [], |row| row.get(0))
            .unwrap();
        let synchronous: i64 = store
            .conn
            .query_row("PRAGMA synchronous;", [], |row| row.get(0))
            .unwrap();
        let version = store.sqlite_version();
        eprintln!("bundled SQLite version: {version}");
        assert_eq!(mode, "wal");
        assert_eq!(foreign_keys, 1);
        assert_eq!(busy_timeout, 5000);
        assert_eq!(synchronous, 1, "NORMAL synchronous mode");
        assert!(!version.is_empty());
        assert!(store.blobs_dir().is_dir());
        assert!(store.runs_dir().is_dir());
        assert!(store.db_path().is_file());
    }

    #[test]
    fn inp_blobs_are_immutable_verified_and_path_safe() {
        let temp = TempWorkspace::new();
        let store = WorkspaceStore::open(temp.root()).unwrap();
        let bytes = b"[TITLE]\nimmutable fixture\n";
        let expected = blake3::hash(bytes).to_hex().to_string();

        let first = store.put_inp_blob(bytes).unwrap();
        let blob_path = temp.root().join("blobs").join(format!("{expected}.inp"));
        let modified = fs::metadata(&blob_path).unwrap().modified().unwrap();
        assert_eq!(first, expected);
        assert_eq!(store.put_inp_blob(bytes).unwrap(), expected);
        assert_eq!(
            fs::metadata(&blob_path).unwrap().modified().unwrap(),
            modified
        );
        assert_eq!(store.get_inp_blob(&first).unwrap(), bytes);
        assert_eq!(
            store.get_inp_blob(&first.to_ascii_uppercase()).unwrap(),
            bytes
        );

        let entries: Vec<_> = fs::read_dir(temp.root().join("blobs"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries.len(), 1, "no temporary blob files may remain");

        for invalid in ["../escape", "deadbeef/..", "not-a-hash", ""] {
            assert!(validate_blob_hash(invalid).is_err());
            assert!(matches!(
                store.get_inp_blob(invalid),
                Err(StorageError::InvalidHash(_))
            ));
        }

        fs::write(&blob_path, b"tampered").unwrap();
        assert!(matches!(
            store.get_inp_blob(&first),
            Err(StorageError::CorruptBlob { .. })
        ));
        assert!(matches!(
            store.put_inp_blob(bytes),
            Err(StorageError::CorruptBlob { .. })
        ));
    }

    #[test]
    fn scenario_tree_runs_events_and_reopen_round_trip() {
        let temp = TempWorkspace::new();
        let expected_version;
        {
            let store = WorkspaceStore::open(temp.root()).unwrap();
            expected_version = store.sqlite_version();
            let project = project("p1");
            let root = scenario("root", "p1", None, 10);
            let initial = vec![
                event(0, "p1", "project_created"),
                event(0, "p1", "scenario_created"),
            ];
            store
                .create_project_with_root_scenario(&project, &root, &initial)
                .unwrap();
            assert_eq!(store.get_project("p1").unwrap(), Some(project.clone()));
            assert_eq!(store.list_projects().unwrap(), vec![project]);
            assert_eq!(store.get_scenario("root").unwrap(), Some(root));

            let child = ScenarioRecord {
                patch_plan_json: Some("[{\"op\":\"set_option\"}]".to_owned()),
                patch_preview_json: Some("{\"changes\":[{\"line\":1}]}".to_owned()),
                ..scenario("child", "p1", Some("root"), 20)
            };
            store.insert_scenario(&child).unwrap();
            assert_eq!(store.get_scenario("child").unwrap(), Some(child.clone()));
            let listed = store.list_scenarios_by_project("p1").unwrap();
            assert_eq!(listed.len(), 2);
            assert_eq!(listed[0].scenario_id, "root");
            assert_eq!(listed[1], child);

            let failed = run("run-failed", "child", "sim-1", 100);
            store.insert_run(&failed).unwrap();
            store
                .update_run_terminal(
                    "run-failed",
                    &RunTerminalUpdate::failed("solver exited nonzero", 110),
                )
                .unwrap();

            let success = run("run-success", "child", "sim-1", 200);
            store.insert_run(&success).unwrap();
            let update = RunTerminalUpdate {
                status: RUN_STATUS_SUCCESS.to_owned(),
                simulation_key: Some("sim-key-success".to_owned()),
                engine_tag: Some("worker-test".to_owned()),
                output_plan_json: Some("{\"selection\":\"all\"}".to_owned()),
                manifest_json: Some("{\"model_hash\":\"b\"}".to_owned()),
                facts_path: Some("runs/run-success/facts.json".to_owned()),
                artifact_dir: Some("runs/run-success".to_owned()),
                evaluation_json: Some("{\"score\":0.9}".to_owned()),
                cost_estimate_json: Some("{\"total\":12.5}".to_owned()),
                finished_at: 250,
                error_message: None,
                pre_solve_key: Some("pre-key".to_owned()),
                evaluation_cache_key: Some("eval-key".to_owned()),
                retention_policy: Some("R1".to_owned()),
                raw_output_pruned_at: None,
                cache_hit_source_run_id: Some("run-cache-source".to_owned()),
            };
            store.update_run_terminal("run-success", &update).unwrap();
            assert!(store.update_run_terminal("run-success", &update).is_err());

            let failed_after = store.get_run("run-failed").unwrap().unwrap();
            assert_eq!(failed.status, RUN_STATUS_RUNNING);
            assert_eq!(failed_after.status, RUN_STATUS_FAILED);
            assert_eq!(
                failed_after.error_message.as_deref(),
                Some("solver exited nonzero")
            );
            assert_eq!(failed_after.finished_at, Some(110));
            let runs = store.list_runs_by_scenario("child").unwrap();
            assert_eq!(runs.len(), 2);
            assert_eq!(runs[0].run_id, "run-success");
            assert_eq!(runs[0].manifest_json, update.manifest_json);
            assert_eq!(runs[0].evaluation_json, update.evaluation_json);
            assert_eq!(runs[0].cost_estimate_json, update.cost_estimate_json);
            assert_eq!(runs[0].facts_path, update.facts_path);
            assert_eq!(runs[0].artifact_dir, update.artifact_dir);
            assert_eq!(runs[0].finished_at, Some(250));
            assert_eq!(
                store
                    .find_latest_success_run_by_simulation_key("sim-1")
                    .unwrap(),
                Some(runs[0].clone())
            );

            let before = store.list_events_after(0, 10).unwrap();
            assert_eq!(before.len(), 2);
            assert!(before[0].event_id < before[1].event_id);
            let first_id = store.append_event(&event(999, "p1", "run_failed")).unwrap();
            let second_id = store
                .append_event(&event(0, "p1", "run_succeeded"))
                .unwrap();
            assert_eq!(second_id, first_id + 1);
            assert!(second_id > before[1].event_id);
            let incremental = store.list_events_after(before[1].event_id, 10).unwrap();
            assert_eq!(
                incremental
                    .iter()
                    .map(|item| item.event_id)
                    .collect::<Vec<_>>(),
                vec![first_id, second_id]
            );
            assert_eq!(
                store
                    .list_events_after(before[1].event_id, 1)
                    .unwrap()
                    .len(),
                1
            );
        }

        let reopened = WorkspaceStore::open(temp.root()).unwrap();
        assert_eq!(reopened.sqlite_version(), expected_version);
        assert_eq!(
            reopened.get_project("p1").unwrap().unwrap().name,
            "Project p1"
        );
        let root = reopened.get_scenario("root").unwrap().unwrap();
        let child = reopened.get_scenario("child").unwrap().unwrap();
        assert_eq!(child.parent_id.as_deref(), Some("root"));
        assert!(child.patch_plan_json.is_some());
        assert!(child.patch_preview_json.is_some());
        assert!(root.patch_plan_json.is_none());
        let runs = reopened.list_runs_by_scenario("child").unwrap();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].status, RUN_STATUS_SUCCESS);
        assert_eq!(runs[1].status, RUN_STATUS_FAILED);
        assert_eq!(
            reopened
                .find_latest_success_run_by_simulation_key("sim-1")
                .unwrap()
                .unwrap()
                .run_id,
            "run-success"
        );
        assert_eq!(reopened.list_events_after(0, 10).unwrap().len(), 4);
    }

    #[test]
    fn unsafe_parent_links_and_protected_paths_are_rejected() {
        let temp = TempWorkspace::new();
        let store = WorkspaceStore::open(temp.root()).unwrap();
        store.insert_project(&project("p1")).unwrap();
        store.insert_project(&project("p2")).unwrap();
        store
            .insert_scenario(&scenario("root-1", "p1", None, 10))
            .unwrap();
        let cross_project = scenario("bad-cross", "p2", Some("root-1"), 20);
        assert!(matches!(
            store.insert_scenario(&cross_project),
            Err(StorageError::InvalidData(_))
        ));
        let self_parent = scenario("loop", "p1", Some("loop"), 20);
        assert!(store.insert_scenario(&self_parent).is_err());
        assert!(store.get_scenario("bad-cross").unwrap().is_none());
        assert!(store.get_scenario("loop").unwrap().is_none());

        assert!(validate_safe_path(Path::new("")).is_err());
        assert!(validate_safe_path(Path::new("a/../b")).is_err());
        assert!(validate_safe_path(Path::new("safe/60-私密/file.inp")).is_err());
        assert!(validate_safe_path(Path::new("60-私密")).is_err());
        assert!(validate_safe_path(Path::new("safe/input.inp")).is_ok());

        let protected_root = temp.root().join(PROTECTED_PRIVATE_DIR).join("workspace");
        assert!(matches!(
            WorkspaceStore::open(&protected_root),
            Err(StorageError::InvalidPath(_))
        ));
        let dotdot_root = temp.root().join("child").join("..").join("workspace");
        assert!(matches!(
            WorkspaceStore::open(&dotdot_root),
            Err(StorageError::InvalidPath(_))
        ));
        assert!(!protected_root.exists());
    }

    #[test]
    fn workspace_paths_are_relative_bounded_and_round_trip() {
        let temp = TempWorkspace::new();
        let workspace = temp.root().join("workspace");
        let store = WorkspaceStore::open(&workspace).unwrap();

        let existing = store.runs_dir().join("run-a").join("facts.json");
        fs::create_dir_all(existing.parent().unwrap()).unwrap();
        fs::write(&existing, b"facts").unwrap();
        let canonical_existing = fs::canonicalize(&existing).unwrap();
        assert_eq!(
            store.to_workspace_relative(&existing).unwrap(),
            "runs/run-a/facts.json"
        );
        assert_eq!(
            store
                .to_workspace_relative(Path::new("runs/run-a/facts.json"))
                .unwrap(),
            "runs/run-a/facts.json"
        );
        assert_eq!(
            store
                .resolve_workspace_path("runs/run-a/facts.json")
                .unwrap(),
            canonical_existing
        );
        assert_eq!(
            store
                .resolve_workspace_path(&existing.to_string_lossy())
                .unwrap(),
            canonical_existing
        );

        let missing = store.runs_dir().join("future-run").join("facts.json");
        assert_eq!(
            store.to_workspace_relative(&missing).unwrap(),
            "runs/future-run/facts.json"
        );
        assert_eq!(
            store
                .resolve_workspace_path("runs/future-run/facts.json")
                .unwrap(),
            missing
        );

        let outside = temp.root().join("outside");
        fs::create_dir_all(&outside).unwrap();
        let outside_file = outside.join("secret.txt");
        fs::write(&outside_file, b"outside").unwrap();
        assert!(matches!(
            store.to_workspace_relative(&outside),
            Err(StorageError::InvalidPath(_))
        ));
        assert!(matches!(
            store.to_workspace_relative(&outside_file),
            Err(StorageError::InvalidPath(_))
        ));
        assert!(matches!(
            store.resolve_workspace_path(&outside_file.to_string_lossy()),
            Err(StorageError::InvalidPath(_))
        ));
        for invalid in [
            "",
            "../escape",
            "runs/../escape",
            "runs/60-私密/file.txt",
            "60-私密",
            "runs/escape/..",
        ] {
            assert!(
                matches!(
                    store.resolve_workspace_path(invalid),
                    Err(StorageError::InvalidPath(_))
                ),
                "stored path {invalid:?} must be rejected"
            );
        }
        assert!(matches!(
            store.to_workspace_relative(Path::new("../escape")),
            Err(StorageError::InvalidPath(_))
        ));
        assert!(matches!(
            store.to_workspace_relative(&store.root().join(PROTECTED_PRIVATE_DIR).join("x")),
            Err(StorageError::InvalidPath(_))
        ));
    }

    #[test]
    fn cache_lookups_and_event_return_ids_follow_contract() {
        let temp = TempWorkspace::new();
        let mut store = WorkspaceStore::open(temp.root()).unwrap();
        store.insert_project(&project("p1")).unwrap();
        let root = scenario("root", "p1", None, 10);
        let first_event = store
            .insert_scenario_with_event(&root, &event(0, "p1", "scenario_created"))
            .unwrap();
        assert_eq!(first_event, store.latest_event_id().unwrap());

        let mut old = run("r-old", "root", "sim-old", 100);
        old.status = RUN_STATUS_SUCCESS.to_owned();
        old.pre_solve_key = Some("pk".to_owned());
        old.evaluation_cache_key = Some("ek".to_owned());
        let inserted_event = store
            .insert_run_with_event(&old, &event(0, "p1", "run_created"))
            .unwrap();
        assert_eq!(inserted_event, first_event + 1);
        assert_eq!(inserted_event, store.latest_event_id().unwrap());

        let mut newer_pruned = run("r-newer-pruned", "root", "sim-pruned", 300);
        newer_pruned.status = RUN_STATUS_SUCCESS.to_owned();
        newer_pruned.pre_solve_key = Some("pk".to_owned());
        newer_pruned.evaluation_cache_key = Some("ek".to_owned());
        newer_pruned.raw_output_pruned_at = Some(350);
        store.insert_run(&newer_pruned).unwrap();
        assert_eq!(
            store
                .find_latest_success_run_by_pre_solve_key("pk")
                .unwrap()
                .unwrap()
                .run_id,
            "r-old"
        );
        assert_eq!(
            store
                .find_latest_success_run_by_eval_key("ek")
                .unwrap()
                .unwrap()
                .run_id,
            "r-newer-pruned"
        );

        let mut newer_unpruned = run("r-newer-clean", "root", "sim-clean", 200);
        newer_unpruned.status = RUN_STATUS_SUCCESS.to_owned();
        newer_unpruned.pre_solve_key = Some("pk".to_owned());
        newer_unpruned.evaluation_cache_key = Some("ek".to_owned());
        store.insert_run(&newer_unpruned).unwrap();
        assert_eq!(
            store
                .find_latest_success_run_by_pre_solve_key("pk")
                .unwrap()
                .unwrap()
                .run_id,
            "r-newer-clean"
        );
        assert_eq!(
            store
                .find_latest_success_run_by_eval_key("ek")
                .unwrap()
                .unwrap()
                .run_id,
            "r-newer-pruned"
        );
        assert!(
            store
                .find_latest_success_run_by_pre_solve_key("missing")
                .unwrap()
                .is_none()
        );

        let mut pending = run("r-pending", "root", "sim-pending", 400);
        pending.pre_solve_key = Some("pk-preset".to_owned());
        pending.retention_policy = Some("R2".to_owned());
        let pending_event = store
            .insert_run_with_event(&pending, &event(0, "p1", "run_started"))
            .unwrap();
        let update = RunTerminalUpdate::failed("boom", 450);
        let terminal_event = EventRecord {
            event_id: 0,
            project_id: "p1".to_owned(),
            scenario_id: Some("root".to_owned()),
            run_id: Some("r-pending".to_owned()),
            event_type: "run.failed".to_owned(),
            payload_json: "{}".to_owned(),
            created_at: 450,
        };
        let terminal_id = store
            .update_run_terminal_with_event("r-pending", &update, &terminal_event)
            .unwrap();
        assert_eq!(terminal_id, pending_event + 1);
        assert_eq!(terminal_id, store.latest_event_id().unwrap());
        let stored = store.get_run("r-pending").unwrap().unwrap();
        assert_eq!(stored.pre_solve_key.as_deref(), Some("pk-preset"));
        assert_eq!(stored.retention_policy.as_deref(), Some("R2"));
        assert_eq!(stored.error_message.as_deref(), Some("boom"));

        let clear = run("r-set", "root", "sim-set", 500);
        store.insert_run(&clear).unwrap();
        let mut update = RunTerminalUpdate::failed("stop", 550);
        update.pre_solve_key = Some("pk-new".to_owned());
        update.evaluation_cache_key = Some("ek-new".to_owned());
        update.retention_policy = Some("R1".to_owned());
        update.raw_output_pruned_at = Some(555);
        update.cache_hit_source_run_id = Some("r-old".to_owned());
        let terminal_event = EventRecord {
            event_id: 0,
            project_id: "p1".to_owned(),
            scenario_id: Some("root".to_owned()),
            run_id: Some("r-set".to_owned()),
            event_type: "run.failed".to_owned(),
            payload_json: "{}".to_owned(),
            created_at: 550,
        };
        let terminal_id = store
            .update_run_terminal_with_event("r-set", &update, &terminal_event)
            .unwrap();
        assert_eq!(terminal_id, store.latest_event_id().unwrap());
        let stored = store.get_run("r-set").unwrap().unwrap();
        assert_eq!(stored.pre_solve_key.as_deref(), Some("pk-new"));
        assert_eq!(stored.evaluation_cache_key.as_deref(), Some("ek-new"));
        assert_eq!(stored.retention_policy.as_deref(), Some("R1"));
        assert_eq!(stored.raw_output_pruned_at, Some(555));
        assert_eq!(stored.cache_hit_source_run_id.as_deref(), Some("r-old"));
    }

    #[test]
    fn task_events_filter_exactly_and_cap_results_in_event_order() {
        let temp = TempWorkspace::new();
        let store = WorkspaceStore::open(temp.root()).unwrap();
        let payload_event = |project_id: &str, event_type: &str, payload_json: &str| EventRecord {
            project_id: project_id.to_owned(),
            event_type: event_type.to_owned(),
            payload_json: payload_json.to_owned(),
            ..event(0, project_id, event_type)
        };
        let append = |event: EventRecord| store.append_event(&event).unwrap();

        append(payload_event("p2", "task.submitted", r#"{"task_id":"t1"}"#));
        append(payload_event("p1", "task.started", r#"{"task_id":"t1"}"#));
        append(payload_event("p1", "task.submitted", r#"{"task_id":"t2"}"#));
        append(payload_event("p1", "task.submitted", r#"{"task_id":123}"#));
        append(payload_event(
            "p1",
            "task.submitted",
            r#"{"task_id":"t10"}"#,
        ));
        append(payload_event(
            "p1",
            "task.submitted",
            r#"{"task_id":["t1"]}"#,
        ));
        append(payload_event(
            "p1",
            "task.submitted",
            r#"{"other":{"task_id":"t1"}}"#,
        ));
        append(payload_event("p1", "task.submitted", r#"{"task_id":"t1""#));
        append(payload_event("p1", "task.finished", "not json"));
        append(payload_event("p1", "task.submitted", "[]"));

        let mut expected = Vec::new();
        expected.push(append(payload_event(
            "p1",
            "task.submitted",
            r#"{"task_id":"t1","seq":1}"#,
        )));
        append(payload_event("p1", "task.failed", r#"{"task_id":"t1"}"#));
        expected.push(append(payload_event(
            "p1",
            "task.finished",
            r#"{ "task_id" : "t\u0031", "seq": 2 }"#,
        )));
        append(payload_event("p2", "task.finished", r#"{"task_id":"t1"}"#));
        expected.push(append(payload_event(
            "p1",
            "task.submitted",
            r#"{"task_id":"t1","seq":3}"#,
        )));
        let fourth = append(payload_event(
            "p1",
            "task.finished",
            r#"{"task_id":"t1","seq":4}"#,
        ));
        assert!(fourth > expected[2]);

        let events = store.task_events("p1", "t1").unwrap();
        assert_eq!(
            events
                .iter()
                .map(|event| event.event_id)
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(
            events
                .iter()
                .map(|event| event.event_type.as_str())
                .collect::<Vec<_>>(),
            ["task.submitted", "task.finished", "task.submitted"]
        );

        let project_two = store.task_events("p2", "t1").unwrap();
        assert_eq!(project_two.len(), 2);
        assert!(project_two.iter().all(|event| event.project_id == "p2"));

        let task_two = store.task_events("p1", "t2").unwrap();
        assert_eq!(task_two.len(), 1);
        assert_eq!(task_two[0].payload_json, r#"{"task_id":"t2"}"#);

        assert!(store.task_events("p1", "t1' OR 1=1 --").unwrap().is_empty());
        assert!(store.task_events("p1' OR '1'='1", "t1").unwrap().is_empty());
    }

    #[test]
    fn run_recovered_requires_exact_project_scenario_run_and_type() {
        let temp = TempWorkspace::new();
        let store = WorkspaceStore::open(temp.root()).unwrap();
        let recovered =
            |project_id: &str, scenario_id: &str, run_id: &str, event_type: &str| EventRecord {
                project_id: project_id.to_owned(),
                scenario_id: Some(scenario_id.to_owned()),
                run_id: Some(run_id.to_owned()),
                event_type: event_type.to_owned(),
                payload_json: r#"{"run_id":"payload-run","scenario_id":"payload-scenario"}"#
                    .to_owned(),
                ..event(0, project_id, event_type)
            };

        store
            .append_event(&recovered("p1", "s1", "r1", "run.recovered"))
            .unwrap();
        store
            .append_event(&recovered("p1", "s1", "r1", "run.recovered"))
            .unwrap();
        store
            .append_event(&recovered("p1", "s1", "r3", "run.recovered"))
            .unwrap();
        store
            .append_event(&recovered("p1", "s3", "r2", "run.recovered"))
            .unwrap();
        store
            .append_event(&recovered("p3", "s1", "r2", "run.recovered"))
            .unwrap();
        for event_type in [
            "run.recovered.extra",
            "run.recovery",
            "run.failed",
            "run.recovered ",
            "Run.recovered",
        ] {
            store
                .append_event(&recovered("p1", "s1", "r2", event_type))
                .unwrap();
        }
        store
            .append_event(&EventRecord {
                project_id: "p1".to_owned(),
                scenario_id: Some("s1".to_owned()),
                run_id: None,
                payload_json: r#"{"run_id":"r4","scenario_id":"s1"}"#.to_owned(),
                ..event(0, "p1", "run.recovered")
            })
            .unwrap();

        assert!(store.was_run_recovered("p1", "s1", "r1").unwrap());
        assert!(store.was_run_recovered("p1", "s1", "r3").unwrap());
        assert!(store.was_run_recovered("p1", "s3", "r2").unwrap());
        assert!(store.was_run_recovered("p3", "s1", "r2").unwrap());
        assert!(!store.was_run_recovered("p1", "s1", "r2").unwrap());
        assert!(!store.was_run_recovered("p1", "s1", "r10").unwrap());
        assert!(!store.was_run_recovered("p1", "s2", "r1").unwrap());
        assert!(!store.was_run_recovered("p1", "s1", "r4").unwrap());
        assert!(!store.was_run_recovered("p2", "s1", "r1").unwrap());
    }

    #[test]
    fn reopening_existing_database_backfills_indexes_and_skips_malformed_json() {
        let temp = TempWorkspace::new();
        let first_good;
        let second_good;
        {
            let store = WorkspaceStore::open(temp.root()).unwrap();
            store
                .conn
                .execute_batch(
                    "DROP INDEX idx_events_task_lookup;
                     DROP INDEX idx_events_run_recovered;",
                )
                .unwrap();
            let version: i64 = store
                .conn
                .query_row("SELECT MAX(version) FROM schema_migrations;", [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(version, SCHEMA_VERSION);

            let append = |event: EventRecord| store.append_event(&event).unwrap();
            append(EventRecord {
                project_id: "p1".to_owned(),
                event_type: "task.submitted".to_owned(),
                payload_json: r#"{"task_id":"t1""#.to_owned(),
                ..event(0, "p1", "task.submitted")
            });
            append(EventRecord {
                project_id: "p1".to_owned(),
                event_type: "task.finished".to_owned(),
                payload_json: "{broken".to_owned(),
                ..event(0, "p1", "task.finished")
            });
            append(EventRecord {
                project_id: "p1".to_owned(),
                event_type: "task.submitted".to_owned(),
                payload_json: r#"{"task_id":7}"#.to_owned(),
                ..event(0, "p1", "task.submitted")
            });
            first_good = append(EventRecord {
                project_id: "p1".to_owned(),
                event_type: "task.submitted".to_owned(),
                payload_json: r#"{"task_id":"t1","legacy":true}"#.to_owned(),
                ..event(0, "p1", "task.submitted")
            });
            append(EventRecord {
                project_id: "p1".to_owned(),
                event_type: "task.started".to_owned(),
                payload_json: r#"{"task_id":"t1"}"#.to_owned(),
                ..event(0, "p1", "task.started")
            });
            second_good = append(EventRecord {
                project_id: "p1".to_owned(),
                event_type: "task.finished".to_owned(),
                payload_json: r#"{"task_id":"t1","legacy":true}"#.to_owned(),
                ..event(0, "p1", "task.finished")
            });
            append(EventRecord {
                project_id: "p1".to_owned(),
                scenario_id: Some("s1".to_owned()),
                run_id: Some("r1".to_owned()),
                event_type: "run.recovered".to_owned(),
                payload_json: r#"{"run_id":"r1","scenario_id":"s1"}"#.to_owned(),
                ..event(0, "p1", "run.recovered")
            });
            let missing_indexes: i64 = store
                .conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master
                     WHERE type = 'index'
                       AND name IN ('idx_events_task_lookup', 'idx_events_run_recovered');",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(missing_indexes, 0);
        }

        let store = WorkspaceStore::open(temp.root()).unwrap();
        let index_count: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'index'
                   AND name IN ('idx_events_task_lookup', 'idx_events_run_recovered');",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(index_count, 2);

        let events = store.task_events("p1", "t1").unwrap();
        assert_eq!(
            events
                .iter()
                .map(|event| event.event_id)
                .collect::<Vec<_>>(),
            vec![first_good, second_good]
        );
        assert!(store.was_run_recovered("p1", "s1", "r1").unwrap());
        assert!(!store.was_run_recovered("p1", "s1", "r2").unwrap());

        store
            .conn
            .execute_batch("PRAGMA trusted_schema = OFF;")
            .unwrap();
        let trusted_schema: i64 = store
            .conn
            .query_row("PRAGMA trusted_schema;", [], |row| row.get(0))
            .unwrap();
        assert_eq!(trusted_schema, 0);
        assert_eq!(
            store
                .task_events("p1", "t1")
                .unwrap()
                .iter()
                .map(|event| event.event_id)
                .collect::<Vec<_>>(),
            vec![first_good, second_good]
        );
        assert!(store.was_run_recovered("p1", "s1", "r1").unwrap());

        let task_plan: Vec<String> = {
            let mut statement = store
                .conn
                .prepare(&format!("EXPLAIN QUERY PLAN {TASK_EVENTS_QUERY}"))
                .unwrap();
            let rows = statement
                .query_map(params!["p1", "t1"], |row| row.get::<_, String>(3))
                .unwrap();
            rows.map(|row| row.unwrap()).collect()
        };
        assert!(
            task_plan
                .iter()
                .any(|line| line.contains("USING INDEX idx_events_task_lookup")),
            "{task_plan:?}"
        );
        assert!(
            task_plan.iter().all(|line| !line.contains("SCAN events")),
            "{task_plan:?}"
        );
        assert!(
            task_plan.iter().all(|line| !line.contains("TEMP B-TREE")),
            "{task_plan:?}"
        );

        let recovered_plan: Vec<String> = {
            let mut statement = store
                .conn
                .prepare(&format!("EXPLAIN QUERY PLAN {RUN_RECOVERED_QUERY}"))
                .unwrap();
            let rows = statement
                .query_map(params!["p1", "s1", "r1"], |row| row.get::<_, String>(3))
                .unwrap();
            rows.map(|row| row.unwrap()).collect()
        };
        assert!(
            recovered_plan
                .iter()
                .any(|line| line.contains("idx_events_run_recovered")),
            "{recovered_plan:?}"
        );
        assert!(
            recovered_plan
                .iter()
                .all(|line| !line.contains("SCAN events")),
            "{recovered_plan:?}"
        );
        assert!(
            recovered_plan
                .iter()
                .all(|line| !line.contains("TEMP B-TREE")),
            "{recovered_plan:?}"
        );
    }
}
