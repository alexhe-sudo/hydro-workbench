//! Local workbench storage: SQLite metadata plus content-addressed immutable
//! input files. Large model/data files never live in SQLite BLOB columns.

use crate::PROTECTED_PRIVATE_DIR;
use hydro_domain::hydrograph::canonical_json_hash;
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
pub const SCHEMA_VERSION: i64 = 6;

pub mod evidence;
pub mod raw_output_state;

pub(crate) const MAX_PATCH_DRAFTS: usize = 16;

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

// Keep the potentially large diff out of the event feed. The preview event's
// sequence number identifies a review copy, never an executable handle.
const SCHEMA_V3: &str = r#"
CREATE TABLE IF NOT EXISTS patch_drafts (
    draft_id INTEGER PRIMARY KEY REFERENCES events(event_id) ON DELETE CASCADE,
    project_id TEXT NOT NULL REFERENCES projects(project_id) ON DELETE CASCADE,
    snapshot_json TEXT NOT NULL CHECK(json_valid(snapshot_json))
);
CREATE INDEX IF NOT EXISTS idx_patch_drafts_project ON patch_drafts(project_id, draft_id);
"#;

// Append-only project constraint revisions. Each row records the management
// action and its full constraint payload; active constraints are derived by
// replaying rows in revision order.
const SCHEMA_V4: &str = r#"
CREATE TABLE IF NOT EXISTS project_constraint_revisions (
    project_id TEXT NOT NULL REFERENCES projects(project_id) ON DELETE CASCADE,
    revision INTEGER NOT NULL CHECK(revision > 0),
    action TEXT NOT NULL CHECK(action IN ('confirm', 'revoke', 'supersede')),
    constraint_id TEXT NOT NULL,
    payload_json TEXT NOT NULL CHECK(json_valid(payload_json)),
    created_at INTEGER NOT NULL,
    PRIMARY KEY(project_id, revision)
);
CREATE INDEX IF NOT EXISTS idx_constraint_revisions_project
    ON project_constraint_revisions(project_id, revision);
"#;

// Project-level annotations and pending constraint proposals. A proposal is
// never a hard constraint until management approves it through the same
// revision/audit transaction as explicit confirmation.
const SCHEMA_V5: &str = r#"
CREATE TABLE IF NOT EXISTS project_memory_items (
    memory_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(project_id) ON DELETE CASCADE,
    item_type TEXT NOT NULL CHECK(item_type IN ('annotation', 'constraint_proposal')),
    content TEXT NOT NULL,
    status TEXT NOT NULL CHECK(status IN ('open', 'approved', 'rejected')),
    source_ref TEXT NULL,
    scope_json TEXT NULL,
    proposed_by TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    reviewed_at INTEGER NULL,
    reviewer_note TEXT NULL
);
CREATE INDEX IF NOT EXISTS idx_project_memory_project
    ON project_memory_items(project_id, created_at, memory_id);
"#;

// Phase 0D2: HydroGraph IR import sessions, frozen sources, immutable snapshots,
// object bindings, typed repairs, object remaps, dependency reviews, formal
// scenario graph bindings, and per-scenario versioned constraint bindings.
pub(crate) const SCHEMA_V6: &str = r#"
CREATE TABLE IF NOT EXISTS import_sessions (
    session_id TEXT PRIMARY KEY,
    project_id TEXT NULL REFERENCES projects(project_id) ON DELETE CASCADE,
    base_scenario_id TEXT NULL REFERENCES scenarios(scenario_id) ON DELETE SET NULL,
    target_engine TEXT NOT NULL,
    status TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK(revision >= 0),
    owner_role TEXT NOT NULL,
    mapping_json TEXT NOT NULL CHECK(json_valid(mapping_json)),
    crs_json TEXT NOT NULL CHECK(json_valid(crs_json)),
    snapshot_id TEXT NULL,
    preview_token TEXT NULL,
    preview_payload_json TEXT NULL CHECK(preview_payload_json IS NULL OR json_valid(preview_payload_json)),
    preview_expires_at TEXT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_import_sessions_project
    ON import_sessions(project_id, updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_import_sessions_preview_token
    ON import_sessions(preview_token) WHERE preview_token IS NOT NULL;

CREATE TABLE IF NOT EXISTS import_sources (
    source_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES import_sessions(session_id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    display_name TEXT NOT NULL,
    content_blake3 TEXT NOT NULL,
    byte_len INTEGER NOT NULL CHECK(byte_len >= 0),
    parser_version TEXT NOT NULL,
    blob_relpath TEXT NOT NULL,
    meta_json TEXT NOT NULL CHECK(json_valid(meta_json)),
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_import_sources_session
    ON import_sources(session_id, created_at ASC, source_id ASC);
CREATE INDEX IF NOT EXISTS idx_import_sources_hash
    ON import_sources(content_blake3);

CREATE TABLE IF NOT EXISTS hydrograph_snapshots (
    snapshot_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES import_sessions(session_id) ON DELETE CASCADE,
    parent_snapshot_id TEXT NULL REFERENCES hydrograph_snapshots(snapshot_id),
    revision INTEGER NOT NULL CHECK(revision >= 0),
    source_set_hash TEXT NOT NULL,
    mapping_hash TEXT NOT NULL,
    crs_hash TEXT NOT NULL,
    graph_hash TEXT NOT NULL,
    blob_relpath TEXT NOT NULL,
    summary_json TEXT NOT NULL CHECK(json_valid(summary_json)),
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_hydrograph_snapshots_session
    ON hydrograph_snapshots(session_id, revision DESC);
CREATE INDEX IF NOT EXISTS idx_hydrograph_snapshots_graph_hash
    ON hydrograph_snapshots(graph_hash);

CREATE TABLE IF NOT EXISTS hydrograph_bindings (
    binding_id TEXT PRIMARY KEY,
    snapshot_id TEXT NOT NULL REFERENCES hydrograph_snapshots(snapshot_id) ON DELETE CASCADE,
    object_uid TEXT NOT NULL,
    engine_id TEXT NOT NULL,
    object_kind TEXT NOT NULL,
    semantic_kind TEXT NOT NULL,
    sources_json TEXT NOT NULL CHECK(json_valid(sources_json)),
    UNIQUE(snapshot_id, object_uid)
);
CREATE INDEX IF NOT EXISTS idx_hydrograph_bindings_snapshot_engine
    ON hydrograph_bindings(snapshot_id, engine_id);
CREATE INDEX IF NOT EXISTS idx_hydrograph_bindings_uid
    ON hydrograph_bindings(object_uid);

CREATE TABLE IF NOT EXISTS import_repairs (
    repair_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES import_sessions(session_id) ON DELETE CASCADE,
    base_revision INTEGER NOT NULL CHECK(base_revision >= 0),
    new_revision INTEGER NOT NULL CHECK(new_revision > base_revision),
    actions_json TEXT NOT NULL CHECK(json_valid(actions_json)),
    before_graph_hash TEXT NOT NULL,
    after_graph_hash TEXT NOT NULL,
    reason TEXT NULL,
    applied_by TEXT NOT NULL,
    created_at TEXT NOT NULL,
    undone INTEGER NOT NULL DEFAULT 0 CHECK(undone IN (0, 1))
);
CREATE INDEX IF NOT EXISTS idx_import_repairs_session
    ON import_repairs(session_id, new_revision DESC);

CREATE TABLE IF NOT EXISTS object_remaps (
    remap_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES import_sessions(session_id) ON DELETE CASCADE,
    revision INTEGER NOT NULL CHECK(revision >= 0),
    old_uids_json TEXT NOT NULL CHECK(json_valid(old_uids_json)),
    new_uids_json TEXT NOT NULL CHECK(json_valid(new_uids_json)),
    old_engine_ids_json TEXT NOT NULL CHECK(json_valid(old_engine_ids_json)),
    new_engine_ids_json TEXT NOT NULL CHECK(json_valid(new_engine_ids_json)),
    remap_kind TEXT NOT NULL,
    evidence_json TEXT NOT NULL CHECK(json_valid(evidence_json)),
    review_status TEXT NOT NULL,
    note TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_object_remaps_session
    ON object_remaps(session_id, revision DESC);

CREATE TABLE IF NOT EXISTS dependency_reviews (
    impact_id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES import_sessions(session_id) ON DELETE CASCADE,
    project_id TEXT NULL REFERENCES projects(project_id) ON DELETE CASCADE,
    dependency_id TEXT NOT NULL,
    dependency_kind TEXT NOT NULL CHECK(dependency_kind IN ('hard_constraint', 'standard_citation')),
    title TEXT NOT NULL,
    remap_id TEXT NOT NULL,
    remap_kind TEXT NOT NULL,
    binding_state TEXT NOT NULL CHECK(binding_state IN ('active', 'pending_review', 'superseded', 'target_missing', 'invalidated')),
    blocking_commit INTEGER NOT NULL CHECK(blocking_commit IN (0, 1)),
    affected_old_ids_json TEXT NOT NULL CHECK(json_valid(affected_old_ids_json)),
    affected_new_ids_json TEXT NOT NULL CHECK(json_valid(affected_new_ids_json)),
    affected_new_uids_json TEXT NOT NULL CHECK(json_valid(affected_new_uids_json)),
    decision TEXT NULL,
    review_note TEXT NOT NULL,
    reviewed_by TEXT NULL,
    reviewed_at TEXT NULL
);
CREATE INDEX IF NOT EXISTS idx_dependency_reviews_session
    ON dependency_reviews(session_id, dependency_kind, binding_state);
CREATE INDEX IF NOT EXISTS idx_dependency_reviews_project
    ON dependency_reviews(project_id, dependency_id);

CREATE TABLE IF NOT EXISTS scenario_graph_bindings (
    scenario_id TEXT PRIMARY KEY REFERENCES scenarios(scenario_id) ON DELETE CASCADE,
    project_id TEXT NOT NULL REFERENCES projects(project_id) ON DELETE CASCADE,
    session_id TEXT NOT NULL REFERENCES import_sessions(session_id),
    snapshot_id TEXT NOT NULL REFERENCES hydrograph_snapshots(snapshot_id),
    graph_hash TEXT NOT NULL,
    doc_hash TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_scenario_graph_bindings_project
    ON scenario_graph_bindings(project_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_scenario_graph_bindings_snapshot
    ON scenario_graph_bindings(snapshot_id);

CREATE TABLE IF NOT EXISTS constraint_bindings (
    binding_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(project_id) ON DELETE CASCADE,
    scenario_id TEXT NOT NULL REFERENCES scenarios(scenario_id) ON DELETE CASCADE,
    constraint_id TEXT NOT NULL,
    model_version TEXT NOT NULL,
    target_uids_json TEXT NOT NULL CHECK(json_valid(target_uids_json)),
    target_engine_ids_json TEXT NOT NULL CHECK(json_valid(target_engine_ids_json)),
    binding_state TEXT NOT NULL CHECK(binding_state IN ('active', 'pending_review', 'superseded', 'target_missing', 'invalidated')),
    source_remap_id TEXT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(scenario_id, constraint_id)
);
CREATE INDEX IF NOT EXISTS idx_constraint_bindings_scenario
    ON constraint_bindings(project_id, scenario_id, binding_state);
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
    ConstraintRevisionConflict {
        expected: i64,
        actual: i64,
    },
    SessionRevisionConflict {
        session_id: String,
        expected: i64,
        actual: i64,
    },
    PreviewTokenInvalid(String),
    UnresolvedDependencyBlock(String),
    ApprovalCitationConflict {
        expected: String,
        actual: String,
    },
    EvidenceRevisionConflict {
        expected: u64,
        actual: u64,
    },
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
            Self::ConstraintRevisionConflict { expected, actual } => {
                write!(f, "constraint revision changed from {expected} to {actual}")
            }
            Self::SessionRevisionConflict {
                session_id,
                expected,
                actual,
            } => write!(
                f,
                "import session {session_id} revision changed from {expected} to {actual}"
            ),
            Self::PreviewTokenInvalid(message) => {
                write!(f, "import preview token invalid: {message}")
            }
            Self::UnresolvedDependencyBlock(message) => {
                write!(f, "unresolved hard constraint dependency block: {message}")
            }
            Self::ApprovalCitationConflict { expected, actual } => write!(
                f,
                "approved project citation set changed from {expected} to {actual}"
            ),
            Self::EvidenceRevisionConflict { expected, actual } => write!(
                f,
                "project evidence revision changed from {expected} to {actual}"
            ),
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

#[derive(Serialize)]
pub(crate) struct PatchDraftSummary {
    draft_id: i64,
    scenario_id: String,
    name: String,
    created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConstraintRevisionRecord {
    pub project_id: String,
    pub revision: i64,
    pub action: String,
    pub constraint_id: String,
    pub payload_json: String,
    pub created_at: i64,
}

/// Project-level annotation or pending constraint proposal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectMemoryItem {
    pub memory_id: String,
    pub project_id: String,
    pub item_type: String,
    pub content: String,
    pub status: String,
    pub source_ref: Option<String>,
    pub scope_json: Option<String>,
    pub proposed_by: String,
    pub created_at: i64,
    pub reviewed_at: Option<i64>,
    pub reviewer_note: Option<String>,
}

/// Full frozen snapshot of one approved project-memory item used for the
/// approval citation version hash (`P0-G`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ApprovedCitationSnapshot {
    pub memory_id: String,
    pub item_type: String,
    pub content: String,
    pub source_ref: Option<String>,
    pub scope_json: Option<String>,
    pub proposed_by: String,
    pub reviewed_at: Option<i64>,
    pub reviewer_note: Option<String>,
}

pub(crate) fn approved_citations_hash_of(items: &[ApprovedCitationSnapshot]) -> Result<String> {
    let mut sorted = items.to_vec();
    sorted.sort_by(|a, b| a.memory_id.cmp(&b.memory_id));
    canonical_json_hash(&sorted).map_err(|error| {
        StorageError::InvalidData(format!("approval citation hash error: {error}"))
    })
}

/// Phase 0D2 import session row persisted in `import_sessions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportSessionRecord {
    pub session_id: String,
    pub project_id: Option<String>,
    pub base_scenario_id: Option<String>,
    pub target_engine: String,
    pub status: String,
    pub revision: i64,
    pub owner_role: String,
    pub mapping_json: String,
    pub crs_json: String,
    pub snapshot_id: Option<String>,
    pub preview_token: Option<String>,
    pub preview_payload_json: Option<String>,
    pub preview_expires_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Optimistic CAS update payload for `import_sessions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportSessionUpdate {
    pub status: String,
    pub mapping_json: String,
    pub crs_json: String,
    pub snapshot_id: Option<String>,
    pub preview_token: Option<String>,
    pub preview_payload_json: Option<String>,
    pub preview_expires_at: Option<String>,
    pub updated_at: String,
}

/// Frozen source file metadata persisted in `import_sources`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportSourceRecord {
    pub source_id: String,
    pub session_id: String,
    pub kind: String,
    pub display_name: String,
    pub content_blake3: String,
    pub byte_len: i64,
    pub parser_version: String,
    pub blob_relpath: String,
    pub meta_json: String,
    pub created_at: String,
}

/// Immutable HydroGraph IR snapshot metadata persisted in `hydrograph_snapshots`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HydroGraphSnapshotRecord {
    pub snapshot_id: String,
    pub session_id: String,
    pub parent_snapshot_id: Option<String>,
    pub revision: i64,
    pub source_set_hash: String,
    pub mapping_hash: String,
    pub crs_hash: String,
    pub graph_hash: String,
    pub blob_relpath: String,
    pub summary_json: String,
    pub created_at: String,
}

/// Object-level binding connecting `object_uid`, `engine_id`, and frozen source locators.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HydroGraphBindingRecord {
    pub binding_id: String,
    pub snapshot_id: String,
    pub object_uid: String,
    pub engine_id: String,
    pub object_kind: String,
    pub semantic_kind: String,
    pub sources_json: String,
}

/// Applied repair audit record persisted in `import_repairs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportRepairRecord {
    pub repair_id: String,
    pub session_id: String,
    pub base_revision: i64,
    pub new_revision: i64,
    pub actions_json: String,
    pub before_graph_hash: String,
    pub after_graph_hash: String,
    pub reason: Option<String>,
    pub applied_by: String,
    pub created_at: String,
    pub undone: bool,
}

/// Object remapping record persisted in `object_remaps`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectRemapRecord {
    pub remap_id: String,
    pub session_id: String,
    pub revision: i64,
    pub old_uids_json: String,
    pub new_uids_json: String,
    pub old_engine_ids_json: String,
    pub new_engine_ids_json: String,
    pub remap_kind: String,
    pub evidence_json: String,
    pub review_status: String,
    pub note: String,
}

/// Hard-constraint / standard-citation impact review row persisted in `dependency_reviews`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DependencyReviewRecord {
    pub impact_id: String,
    pub session_id: String,
    pub project_id: Option<String>,
    pub dependency_id: String,
    pub dependency_kind: String,
    pub title: String,
    pub remap_id: String,
    pub remap_kind: String,
    pub binding_state: String,
    pub blocking_commit: bool,
    pub affected_old_ids_json: String,
    pub affected_new_ids_json: String,
    pub affected_new_uids_json: String,
    pub decision: Option<String>,
    pub review_note: String,
    pub reviewed_by: Option<String>,
    pub reviewed_at: Option<String>,
}

/// Single dependency review decision update applied atomically inside
/// [`WorkspaceStore::apply_dependency_reviews_cas_tx`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DependencyReviewUpdateItem {
    pub impact_id: String,
    pub decision: String,
    pub binding_state: String,
    pub blocking_commit: bool,
    pub review_note: String,
    pub reviewed_by: String,
    pub reviewed_at: String,
}

/// Formal scenario-to-HydroGraph snapshot binding persisted in `scenario_graph_bindings`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioGraphBindingRecord {
    pub scenario_id: String,
    pub project_id: String,
    pub session_id: String,
    pub snapshot_id: String,
    pub graph_hash: String,
    pub doc_hash: String,
    pub created_at: String,
}

/// Per-scenario versioned hard-constraint binding persisted in `constraint_bindings`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConstraintBindingRow {
    pub binding_id: String,
    pub project_id: String,
    pub scenario_id: String,
    pub constraint_id: String,
    pub model_version: String,
    pub target_uids_json: String,
    pub target_engine_ids_json: String,
    pub binding_state: String,
    pub source_remap_id: Option<String>,
    pub updated_at: String,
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
        tx.execute_batch(SCHEMA_V3)?;
        tx.execute_batch(SCHEMA_V4)?;
        tx.execute_batch(SCHEMA_V5)?;
        tx.execute_batch(SCHEMA_V6)?;
        tx.execute_batch(evidence::EVIDENCE_SCHEMA)?;
        let applied_at = unix_seconds();
        for version in 1..=SCHEMA_VERSION {
            tx.execute(
                "INSERT OR IGNORE INTO schema_migrations(version, applied_at) VALUES (?1, ?2);",
                params![version, applied_at],
            )?;
        }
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
        let tx = self.conn.unchecked_transaction()?;
        insert_run_row(&tx, run)?;
        evidence::freeze_evidence_snapshot_for_run(&tx, run)?;
        tx.commit()?;
        Ok(())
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
        self.insert_branch(scenario, event, None)
    }

    pub(crate) fn insert_branch(
        &mut self,
        scenario: &ScenarioRecord,
        event: &EventRecord,
        draft_id: Option<i64>,
    ) -> Result<i64> {
        self.insert_branch_at_constraint_revision(scenario, event, draft_id, None)
    }

    /// Inserts the branch and retires its review copy in one transaction. When
    /// a frozen constraint revision is supplied, the transaction verifies that
    /// the project revision is unchanged so a concurrent constraint update can
    /// never be bypassed by a commit that started earlier.
    pub(crate) fn insert_branch_at_constraint_revision(
        &mut self,
        scenario: &ScenarioRecord,
        event: &EventRecord,
        draft_id: Option<i64>,
        expected_constraint_revision: Option<i64>,
    ) -> Result<i64> {
        let tx = self.conn.transaction()?;
        if let Some(expected) = expected_constraint_revision {
            let (count, max): (i64, Option<i64>) = tx.query_row(
                "SELECT COUNT(*), MAX(revision) FROM project_constraint_revisions WHERE project_id = ?1;",
                [&scenario.project_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            let actual = max.unwrap_or(0);
            if count != actual {
                return Err(StorageError::InvalidData(format!(
                    "constraint revision history for {} is not contiguous ({count} rows, max {actual})",
                    scenario.project_id
                )));
            }
            if actual != expected {
                return Err(StorageError::ConstraintRevisionConflict { expected, actual });
            }
        }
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
        if let Some(id) = draft_id {
            tx.execute(
                "DELETE FROM patch_drafts WHERE project_id = ?1 AND draft_id = ?2",
                params![scenario.project_id, id],
            )?;
        }
        tx.commit()?;
        Ok(event_id)
    }

    /// Returns the scenario and its ancestors (child first) within the project.
    pub(crate) fn scenario_ancestor_ids(&self, scenario_id: &str) -> Result<Vec<String>> {
        let mut result = Vec::new();
        let mut seen = HashSet::new();
        let mut current = Some(scenario_id.to_owned());
        while let Some(id) = current {
            if result.len() >= 1000 || !seen.insert(id.clone()) {
                return Err(StorageError::InvalidData(format!(
                    "scenario ancestry for {scenario_id} is cyclic or too deep"
                )));
            }
            let parent: Option<Option<String>> = self
                .conn
                .query_row(
                    "SELECT parent_id FROM scenarios WHERE scenario_id = ?1;",
                    [&id],
                    |row| row.get(0),
                )
                .optional()?;
            match parent {
                None => return Err(StorageError::NotFound(format!("scenario {id}"))),
                Some(parent) => {
                    result.push(id);
                    current = parent;
                }
            }
        }
        Ok(result)
    }

    /// Returns the latest project constraint revision, or zero before any.
    pub(crate) fn constraint_revision(&self, project_id: &str) -> Result<i64> {
        let revision: Option<i64> = self.conn.query_row(
            "SELECT MAX(revision) FROM project_constraint_revisions WHERE project_id = ?1;",
            [project_id],
            |row| row.get(0),
        )?;
        Ok(revision.unwrap_or(0))
    }

    /// Lists project constraint revisions in ascending order for audit replay.
    pub(crate) fn list_constraint_revisions(
        &self,
        project_id: &str,
    ) -> Result<Vec<ConstraintRevisionRecord>> {
        let mut statement = self.conn.prepare(
            "SELECT project_id, revision, action, constraint_id, payload_json, created_at
             FROM project_constraint_revisions
             WHERE project_id = ?1
             ORDER BY revision ASC;",
        )?;
        let rows = statement.query_map([project_id], |row| {
            Ok(ConstraintRevisionRecord {
                project_id: row.get(0)?,
                revision: row.get(1)?,
                action: row.get(2)?,
                constraint_id: row.get(3)?,
                payload_json: row.get(4)?,
                created_at: row.get(5)?,
            })
        })?;
        collect_rows(rows)
    }

    /// Appends one constraint revision and its audit event atomically.
    pub(crate) fn append_constraint_revision(
        &mut self,
        project_id: &str,
        action: &str,
        constraint_id: &str,
        payload_json: &str,
        event: &EventRecord,
    ) -> Result<(i64, i64)> {
        let tx = self.conn.transaction()?;
        let result =
            Self::append_revision_in(&tx, project_id, action, constraint_id, payload_json, event)?;
        tx.commit()?;
        Ok(result)
    }

    fn append_revision_in(
        tx: &Connection,
        project_id: &str,
        action: &str,
        constraint_id: &str,
        payload_json: &str,
        event: &EventRecord,
    ) -> Result<(i64, i64)> {
        let (count, current): (i64, Option<i64>) = tx.query_row(
            "SELECT COUNT(*), MAX(revision) FROM project_constraint_revisions WHERE project_id = ?1;",
            [project_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let current = current.unwrap_or(0);
        if count != current {
            return Err(StorageError::InvalidData(format!(
                "constraint revision history for {project_id} is not contiguous ({count} rows, max {current})"
            )));
        }
        let revision = current + 1;
        tx.execute(
            "INSERT INTO project_constraint_revisions (
                project_id, revision, action, constraint_id, payload_json, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6);",
            params![
                project_id,
                revision,
                action,
                constraint_id,
                payload_json,
                event.created_at,
            ],
        )?;
        let event_id = insert_event_row(tx, event)?;
        Ok((revision, event_id))
    }

    /// Verifies that a run belongs to the given project before it is used as a
    /// memory source reference.
    pub(crate) fn run_belongs_to_project(&self, project_id: &str, run_id: &str) -> Result<bool> {
        let found: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM runs r
             INNER JOIN scenarios s ON s.scenario_id = r.scenario_id
             WHERE s.project_id = ?1 AND r.run_id = ?2;",
            params![project_id, run_id],
            |row| row.get(0),
        )?;
        Ok(found > 0)
    }

    #[cfg(test)]
    pub(crate) fn insert_memory_item(&self, item: &ProjectMemoryItem) -> Result<()> {
        self.conn.execute(
            "INSERT INTO project_memory_items (
                memory_id, project_id, item_type, content, status, source_ref,
                scope_json, proposed_by, created_at, reviewed_at, reviewer_note
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11);",
            params![
                item.memory_id,
                item.project_id,
                item.item_type,
                item.content,
                item.status,
                item.source_ref,
                item.scope_json,
                item.proposed_by,
                item.created_at,
                item.reviewed_at,
                item.reviewer_note,
            ],
        )?;
        Ok(())
    }

    /// Inserts one memory item and its audit event atomically.
    pub(crate) fn insert_memory_item_with_event(
        &mut self,
        item: &ProjectMemoryItem,
        event: &EventRecord,
    ) -> Result<i64> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO project_memory_items (
                memory_id, project_id, item_type, content, status, source_ref,
                scope_json, proposed_by, created_at, reviewed_at, reviewer_note
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11);",
            params![
                item.memory_id,
                item.project_id,
                item.item_type,
                item.content,
                item.status,
                item.source_ref,
                item.scope_json,
                item.proposed_by,
                item.created_at,
                item.reviewed_at,
                item.reviewer_note,
            ],
        )?;
        let event_id = insert_event_row(&tx, event)?;
        tx.commit()?;
        Ok(event_id)
    }

    fn memory_item_from_row(row: &Row<'_>) -> rusqlite::Result<ProjectMemoryItem> {
        Ok(ProjectMemoryItem {
            memory_id: row.get(0)?,
            project_id: row.get(1)?,
            item_type: row.get(2)?,
            content: row.get(3)?,
            status: row.get(4)?,
            source_ref: row.get(5)?,
            scope_json: row.get(6)?,
            proposed_by: row.get(7)?,
            created_at: row.get(8)?,
            reviewed_at: row.get(9)?,
            reviewer_note: row.get(10)?,
        })
    }

    /// Lists project memory items strictly scoped by `project_id` before any
    /// limit is applied.
    pub(crate) fn list_memory_items(
        &self,
        project_id: &str,
        limit: usize,
    ) -> Result<Vec<ProjectMemoryItem>> {
        let mut statement = self.conn.prepare(
            "SELECT memory_id, project_id, item_type, content, status, source_ref,
                    scope_json, proposed_by, created_at, reviewed_at, reviewer_note
             FROM project_memory_items
             WHERE project_id = ?1
             ORDER BY created_at DESC, memory_id DESC
             LIMIT ?2;",
        )?;
        let rows = statement.query_map(
            params![project_id, limit as i64],
            Self::memory_item_from_row,
        )?;
        collect_rows(rows)
    }

    /// Lists the complete approved citation snapshot set for `project_id`.
    pub(crate) fn list_approved_citations(
        &self,
        project_id: &str,
    ) -> Result<Vec<ApprovedCitationSnapshot>> {
        list_approved_citations_in(&self.conn, project_id)
    }

    /// Canonical hash over the complete approved citation set of `project_id`.
    pub(crate) fn approved_citations_hash(&self, project_id: &str) -> Result<String> {
        approved_citations_hash_in(&self.conn, project_id)
    }

    pub(crate) fn get_memory_item(
        &self,
        project_id: &str,
        memory_id: &str,
    ) -> Result<Option<ProjectMemoryItem>> {
        self.conn
            .query_row(
                "SELECT memory_id, project_id, item_type, content, status, source_ref,
                        scope_json, proposed_by, created_at, reviewed_at, reviewer_note
                 FROM project_memory_items
                 WHERE project_id = ?1 AND memory_id = ?2;",
                params![project_id, memory_id],
                Self::memory_item_from_row,
            )
            .optional()
            .map_err(Into::into)
    }

    /// Updates an open memory item and appends its audit event atomically.
    pub(crate) fn review_memory_item(
        &mut self,
        project_id: &str,
        memory_id: &str,
        status: &str,
        reviewer_note: Option<&str>,
        event: &EventRecord,
        confirmation: Option<(&str, &str, &mut EventRecord)>,
    ) -> Result<(ProjectMemoryItem, i64)> {
        let tx = self.conn.transaction()?;
        let reviewed_at = event.created_at;
        let changed = tx.execute(
            "UPDATE project_memory_items
             SET status = ?1, reviewed_at = ?2, reviewer_note = ?3
             WHERE project_id = ?4 AND memory_id = ?5 AND status = 'open';",
            params![status, reviewed_at, reviewer_note, project_id, memory_id],
        )?;
        if changed != 1 {
            let existing: Option<String> = tx
                .query_row(
                    "SELECT status FROM project_memory_items
                     WHERE project_id = ?1 AND memory_id = ?2;",
                    params![project_id, memory_id],
                    |row| row.get(0),
                )
                .optional()?;
            return match existing {
                None => Err(StorageError::NotFound(format!(
                    "memory item {memory_id} in project {project_id}"
                ))),
                Some(current) => Err(StorageError::InvalidTransition(format!(
                    "memory item {memory_id} is already {current}"
                ))),
            };
        }
        if let Some((id, payload, confirmed)) = confirmation {
            let (_, event_id) =
                Self::append_revision_in(&tx, project_id, "confirm", id, payload, confirmed)?;
            confirmed.event_id = event_id;
        }
        let event_id = insert_event_row(&tx, event)?;
        let item = tx.query_row(
            "SELECT memory_id, project_id, item_type, content, status, source_ref,
                    scope_json, proposed_by, created_at, reviewed_at, reviewer_note
             FROM project_memory_items
             WHERE project_id = ?1 AND memory_id = ?2;",
            params![project_id, memory_id],
            Self::memory_item_from_row,
        )?;
        tx.commit()?;
        Ok((item, event_id))
    }

    pub fn insert_run_with_event(&mut self, run: &RunRecord, event: &EventRecord) -> Result<i64> {
        let tx = self.conn.transaction()?;
        insert_run_row(&tx, run)?;
        evidence::freeze_evidence_snapshot_for_run(&tx, run)?;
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

    pub fn list_unpruned_non_success_artifact_dirs(&self) -> Result<Vec<String>> {
        let mut statement = self.conn.prepare(
            "SELECT DISTINCT artifact_dir FROM runs
             WHERE raw_output_pruned_at IS NULL
               AND LOWER(status) != 'success'
               AND artifact_dir IS NOT NULL AND TRIM(artifact_dir) != ''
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

    pub(crate) fn save_patch_draft(&mut self, event: &EventRecord, snapshot: &str) -> Result<i64> {
        let tx = self.conn.transaction()?;
        let id = insert_event_row(&tx, event)?;
        tx.execute(
            "INSERT INTO patch_drafts(draft_id, project_id, snapshot_json) VALUES (?1, ?2, ?3)",
            params![id, event.project_id, snapshot],
        )?;
        tx.execute(
            "DELETE FROM patch_drafts WHERE draft_id IN (
                SELECT draft_id FROM patch_drafts WHERE project_id = ?1
                ORDER BY draft_id DESC LIMIT -1 OFFSET ?2
            )",
            params![event.project_id, MAX_PATCH_DRAFTS],
        )?;
        tx.commit()?;
        Ok(id)
    }

    pub(crate) fn patch_drafts(&self, project: &str) -> Result<Vec<PatchDraftSummary>> {
        let mut query = self.conn.prepare(
            "SELECT d.draft_id, e.scenario_id, json_extract(d.snapshot_json, '$.name'), e.created_at
             FROM patch_drafts d JOIN events e ON e.event_id = d.draft_id
             WHERE d.project_id = ?1 AND e.project_id = ?1 AND e.event_type = 'patch.previewed'
             ORDER BY d.draft_id DESC",
        )?;
        collect_rows(query.query_map([project], |row| {
            Ok(PatchDraftSummary {
                draft_id: row.get(0)?,
                scenario_id: row.get(1)?,
                name: row.get(2)?,
                created_at: row.get(3)?,
            })
        })?)
    }

    pub(crate) fn patch_draft(&self, project: &str, id: i64) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT d.snapshot_json FROM patch_drafts d JOIN events e ON e.event_id = d.draft_id
                 WHERE d.project_id = ?1 AND e.project_id = ?1 AND e.event_type = 'patch.previewed'
                   AND d.draft_id = ?2",
                params![project, id],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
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

    pub fn list_events_by_type_after(
        &self,
        after_event_id: i64,
        event_type: &str,
        limit: usize,
    ) -> Result<Vec<EventRecord>> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut statement = self.conn.prepare(
            "SELECT event_id, project_id, scenario_id, run_id, event_type, payload_json,
                    created_at
             FROM events
             WHERE event_id > ?1 AND event_type = ?2
             ORDER BY event_id ASC LIMIT ?3;",
        )?;
        let rows =
            statement.query_map(params![after_event_id, event_type, limit], event_from_row)?;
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

    // =========================================================================
    // Phase 0D2: Content-addressed import blobs & V6 HydroGraph persistence
    // =========================================================================

    /// Stores an immutable import artifact (raw source file or serialized IR
    /// snapshot) under `blobs/imports/<category>/<blake3>.<ext>`.
    ///
    /// Existing files are integrity-checked and reused rather than overwritten,
    /// preventing silent same-filename content replacement.
    /// Returns `(content_blake3_hex, workspace_relative_path)`.
    pub fn write_import_blob(
        &self,
        category: &str,
        ext: &str,
        bytes: &[u8],
    ) -> Result<(String, String)> {
        validate_blob_segment(category, "category")?;
        validate_blob_segment(ext, "ext")?;

        let hash = blake3::hash(bytes).to_hex().to_string();
        let dir = self.blobs_dir.join("imports").join(category);
        fs::create_dir_all(&dir)?;
        let target = dir.join(format!("{hash}.{ext}"));
        let relpath = format!("blobs/imports/{category}/{hash}.{ext}");

        if target.exists() {
            read_verified_blob(&target, &hash)?;
            return Ok((hash, relpath));
        }

        for attempt in 0..1000u32 {
            let temp = dir.join(format!(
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
                Ok(()) => return Ok((hash, relpath)),
                Err(error) => {
                    let _ = fs::remove_file(&temp);
                    if target.exists() {
                        read_verified_blob(&target, &hash)?;
                        return Ok((hash, relpath));
                    }
                    return Err(error.into());
                }
            }
        }
        Err(StorageError::Io(io::Error::new(
            ErrorKind::AlreadyExists,
            "could not allocate a unique import blob temporary file",
        )))
    }

    /// Reads a content-addressed import blob and verifies that its bytes match
    /// `expected_blake3` (accepting either raw 64-hex or `blake3:<64-hex>`).
    pub fn read_import_blob(&self, blob_relpath: &str, expected_blake3: &str) -> Result<Vec<u8>> {
        let expected = normalize_blake3_hash(expected_blake3)?;
        let resolved = self.resolve_workspace_path(blob_relpath)?;
        if !resolved.starts_with(&self.blobs_dir) {
            return Err(StorageError::InvalidPath(format!(
                "import blob path {blob_relpath:?} must reside under blobs/"
            )));
        }
        read_verified_blob(&resolved, &expected)
    }

    /// Inserts a new import session row.
    pub fn create_import_session(&self, session: &ImportSessionRecord) -> Result<()> {
        self.conn.execute(
            "INSERT INTO import_sessions (
                session_id, project_id, base_scenario_id, target_engine, status, revision,
                owner_role, mapping_json, crs_json, snapshot_id, preview_token,
                preview_payload_json, preview_expires_at, created_at, updated_at
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15
             );",
            params![
                session.session_id,
                session.project_id,
                session.base_scenario_id,
                session.target_engine,
                session.status,
                session.revision,
                session.owner_role,
                session.mapping_json,
                session.crs_json,
                session.snapshot_id,
                session.preview_token,
                session.preview_payload_json,
                session.preview_expires_at,
                session.created_at,
                session.updated_at,
            ],
        )?;
        Ok(())
    }

    /// Fetches an import session by ID.
    pub fn get_import_session(&self, session_id: &str) -> Result<Option<ImportSessionRecord>> {
        self.conn
            .query_row(
                "SELECT session_id, project_id, base_scenario_id, target_engine, status, revision,
                        owner_role, mapping_json, crs_json, snapshot_id, preview_token,
                        preview_payload_json, preview_expires_at, created_at, updated_at
                 FROM import_sessions
                 WHERE session_id = ?1;",
                [session_id],
                import_session_from_row,
            )
            .optional()
            .map_err(Into::into)
    }

    /// Lists import sessions, optionally filtered to one project.
    pub fn list_import_sessions(
        &self,
        project_id: Option<&str>,
    ) -> Result<Vec<ImportSessionRecord>> {
        let mut statement = self.conn.prepare(
            "SELECT session_id, project_id, base_scenario_id, target_engine, status, revision,
                    owner_role, mapping_json, crs_json, snapshot_id, preview_token,
                    preview_payload_json, preview_expires_at, created_at, updated_at
             FROM import_sessions
             WHERE (?1 IS NULL OR project_id = ?1)
             ORDER BY updated_at DESC, session_id DESC;",
        )?;
        let rows = statement.query_map([project_id], import_session_from_row)?;
        collect_rows(rows)
    }

    /// Optimistic-concurrency update for an import session. Increments
    /// `revision` by 1 only when the stored revision equals `expected_revision`.
    pub fn update_import_session_cas(
        &self,
        session_id: &str,
        expected_revision: i64,
        update: &ImportSessionUpdate,
    ) -> Result<ImportSessionRecord> {
        update_import_session_cas_in(&self.conn, session_id, expected_revision, update)
    }

    /// Atomically verifies/updates `import_sessions` via optimistic CAS and inserts
    /// one frozen source row into `import_sources` within a single SQLite transaction.
    ///
    /// On revision conflict or any insert/validation error, the transaction rolls back
    /// so no orphan `import_sources` record persists.
    pub fn add_import_source_cas_tx(
        &mut self,
        session_id: &str,
        expected_revision: i64,
        source: &ImportSourceRecord,
        session_update: &ImportSessionUpdate,
    ) -> Result<ImportSessionRecord> {
        if source.session_id != session_id {
            return Err(StorageError::InvalidData(format!(
                "import source {} belongs to session {}, expected {session_id}",
                source.source_id, source.session_id
            )));
        }
        let _ = normalize_blake3_hash(&source.content_blake3)?;
        validate_safe_path(Path::new(&source.blob_relpath))
            .map_err(|error| StorageError::InvalidPath(error.to_string()))?;

        let tx = self.conn.transaction()?;
        let updated =
            update_import_session_cas_in(&tx, session_id, expected_revision, session_update)?;
        tx.execute(
            "INSERT INTO import_sources (
                source_id, session_id, kind, display_name, content_blake3, byte_len,
                parser_version, blob_relpath, meta_json, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10);",
            params![
                source.source_id,
                source.session_id,
                source.kind,
                source.display_name,
                source.content_blake3,
                source.byte_len,
                source.parser_version,
                source.blob_relpath,
                source.meta_json,
                source.created_at,
            ],
        )?;
        tx.commit()?;
        Ok(updated)
    }

    /// Atomically applies a batch of dependency review decisions and bumps the
    /// session revision via optimistic CAS in a single SQLite transaction.
    ///
    /// If the session revision conflicts or any `impact_id` is missing (0 rows affected),
    /// the entire transaction rolls back cleanly with zero partial decisions persisted.
    pub fn apply_dependency_reviews_cas_tx(
        &mut self,
        session_id: &str,
        expected_revision: i64,
        updates: &[DependencyReviewUpdateItem],
        session_update: &ImportSessionUpdate,
    ) -> Result<ImportSessionRecord> {
        let tx = self.conn.transaction()?;
        let updated =
            update_import_session_cas_in(&tx, session_id, expected_revision, session_update)?;
        for item in updates {
            let changed = tx.execute(
                "UPDATE dependency_reviews
                 SET decision = ?1,
                     binding_state = ?2,
                     blocking_commit = ?3,
                     review_note = ?4,
                     reviewed_by = ?5,
                     reviewed_at = ?6
                 WHERE session_id = ?7 AND impact_id = ?8;",
                params![
                    item.decision,
                    item.binding_state,
                    i64::from(item.blocking_commit),
                    item.review_note,
                    item.reviewed_by,
                    item.reviewed_at,
                    session_id,
                    item.impact_id,
                ],
            )?;
            if changed != 1 {
                return Err(StorageError::NotFound(format!(
                    "dependency review {} in session {session_id}",
                    item.impact_id
                )));
            }
        }
        tx.commit()?;
        Ok(updated)
    }

    /// Atomically persists an analysis, repair, or undo snapshot together with its
    /// object bindings, object remaps, dependency reviews, optional repair insert/undo
    /// marker, and optimistic-CAS session revision bump in one SQLite transaction.
    ///
    /// Any CAS conflict, missing repair to undo, foreign-key error, or constraint error
    /// rolls back every change cleanly.
    #[allow(clippy::too_many_arguments)]
    pub fn commit_session_snapshot_cas_tx(
        &mut self,
        session_id: &str,
        expected_revision: i64,
        snapshot: &HydroGraphSnapshotRecord,
        bindings: &[HydroGraphBindingRecord],
        remaps: &[ObjectRemapRecord],
        reviews: &[DependencyReviewRecord],
        repair_to_insert: Option<&ImportRepairRecord>,
        repair_id_to_mark_undone: Option<&str>,
        session_update: &ImportSessionUpdate,
    ) -> Result<ImportSessionRecord> {
        if snapshot.session_id != session_id {
            return Err(StorageError::InvalidData(format!(
                "snapshot {} belongs to session {}, expected {session_id}",
                snapshot.snapshot_id, snapshot.session_id
            )));
        }
        validate_safe_path(Path::new(&snapshot.blob_relpath))
            .map_err(|error| StorageError::InvalidPath(error.to_string()))?;
        for binding in bindings {
            if binding.snapshot_id != snapshot.snapshot_id {
                return Err(StorageError::InvalidData(format!(
                    "binding {} belongs to snapshot {}, expected {}",
                    binding.binding_id, binding.snapshot_id, snapshot.snapshot_id
                )));
            }
        }
        for remap in remaps {
            if remap.session_id != session_id {
                return Err(StorageError::InvalidData(format!(
                    "object remap {} belongs to session {}, expected {session_id}",
                    remap.remap_id, remap.session_id
                )));
            }
        }
        for review in reviews {
            if review.session_id != session_id {
                return Err(StorageError::InvalidData(format!(
                    "dependency review {} belongs to session {}, expected {session_id}",
                    review.impact_id, review.session_id
                )));
            }
        }
        if let Some(repair) = repair_to_insert
            && repair.session_id != session_id
        {
            return Err(StorageError::InvalidData(format!(
                "import repair {} belongs to session {}, expected {session_id}",
                repair.repair_id, repair.session_id
            )));
        }

        let tx = self.conn.transaction()?;
        let updated =
            update_import_session_cas_in(&tx, session_id, expected_revision, session_update)?;

        if let Some(existing_owner) = tx
            .query_row(
                "SELECT session_id FROM hydrograph_snapshots WHERE snapshot_id = ?1;",
                [&snapshot.snapshot_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            && existing_owner != session_id
        {
            return Err(StorageError::InvalidData(format!(
                "snapshot {} already belongs to session {existing_owner}, not {session_id}",
                snapshot.snapshot_id
            )));
        }

        tx.execute(
            "INSERT INTO hydrograph_snapshots (
                snapshot_id, session_id, parent_snapshot_id, revision, source_set_hash,
                mapping_hash, crs_hash, graph_hash, blob_relpath, summary_json, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(snapshot_id) DO UPDATE SET
                parent_snapshot_id = excluded.parent_snapshot_id,
                revision = excluded.revision,
                source_set_hash = excluded.source_set_hash,
                mapping_hash = excluded.mapping_hash,
                crs_hash = excluded.crs_hash,
                graph_hash = excluded.graph_hash,
                blob_relpath = excluded.blob_relpath,
                summary_json = excluded.summary_json,
                created_at = excluded.created_at;",
            params![
                snapshot.snapshot_id,
                snapshot.session_id,
                snapshot.parent_snapshot_id,
                snapshot.revision,
                snapshot.source_set_hash,
                snapshot.mapping_hash,
                snapshot.crs_hash,
                snapshot.graph_hash,
                snapshot.blob_relpath,
                snapshot.summary_json,
                snapshot.created_at,
            ],
        )?;

        tx.execute(
            "DELETE FROM hydrograph_bindings WHERE snapshot_id = ?1;",
            [&snapshot.snapshot_id],
        )?;
        for binding in bindings {
            tx.execute(
                "INSERT INTO hydrograph_bindings (
                    binding_id, snapshot_id, object_uid, engine_id, object_kind,
                    semantic_kind, sources_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7);",
                params![
                    binding.binding_id,
                    binding.snapshot_id,
                    binding.object_uid,
                    binding.engine_id,
                    binding.object_kind,
                    binding.semantic_kind,
                    binding.sources_json,
                ],
            )?;
        }

        tx.execute(
            "DELETE FROM object_remaps WHERE session_id = ?1;",
            [session_id],
        )?;
        for remap in remaps {
            tx.execute(
                "INSERT INTO object_remaps (
                    remap_id, session_id, revision, old_uids_json, new_uids_json,
                    old_engine_ids_json, new_engine_ids_json, remap_kind, evidence_json,
                    review_status, note
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11);",
                params![
                    remap.remap_id,
                    remap.session_id,
                    remap.revision,
                    remap.old_uids_json,
                    remap.new_uids_json,
                    remap.old_engine_ids_json,
                    remap.new_engine_ids_json,
                    remap.remap_kind,
                    remap.evidence_json,
                    remap.review_status,
                    remap.note,
                ],
            )?;
        }

        tx.execute(
            "DELETE FROM dependency_reviews WHERE session_id = ?1;",
            [session_id],
        )?;
        for review in reviews {
            tx.execute(
                "INSERT INTO dependency_reviews (
                    impact_id, session_id, project_id, dependency_id, dependency_kind, title,
                    remap_id, remap_kind, binding_state, blocking_commit,
                    affected_old_ids_json, affected_new_ids_json, affected_new_uids_json,
                    decision, review_note, reviewed_by, reviewed_at
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17
                 );",
                params![
                    review.impact_id,
                    review.session_id,
                    review.project_id,
                    review.dependency_id,
                    review.dependency_kind,
                    review.title,
                    review.remap_id,
                    review.remap_kind,
                    review.binding_state,
                    i64::from(review.blocking_commit),
                    review.affected_old_ids_json,
                    review.affected_new_ids_json,
                    review.affected_new_uids_json,
                    review.decision,
                    review.review_note,
                    review.reviewed_by,
                    review.reviewed_at,
                ],
            )?;
        }

        if let Some(repair) = repair_to_insert {
            tx.execute(
                "INSERT INTO import_repairs (
                    repair_id, session_id, base_revision, new_revision, actions_json,
                    before_graph_hash, after_graph_hash, reason, applied_by, created_at, undone
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11);",
                params![
                    repair.repair_id,
                    repair.session_id,
                    repair.base_revision,
                    repair.new_revision,
                    repair.actions_json,
                    repair.before_graph_hash,
                    repair.after_graph_hash,
                    repair.reason,
                    repair.applied_by,
                    repair.created_at,
                    i64::from(repair.undone),
                ],
            )?;
        }

        if let Some(repair_id) = repair_id_to_mark_undone {
            let changed = tx.execute(
                "UPDATE import_repairs
                 SET undone = 1
                 WHERE session_id = ?1 AND repair_id = ?2 AND undone = 0;",
                params![session_id, repair_id],
            )?;
            if changed != 1 {
                return Err(StorageError::NotFound(format!(
                    "active import repair {repair_id} in session {session_id}"
                )));
            }
        }

        tx.commit()?;
        Ok(updated)
    }

    /// Deletes an uncommitted import session and cascades its draft child rows.
    pub fn delete_import_session(&self, session_id: &str) -> Result<bool> {
        let changed = self.conn.execute(
            "DELETE FROM import_sessions WHERE session_id = ?1;",
            [session_id],
        )?;
        Ok(changed > 0)
    }

    /// Records one frozen source file belonging to an import session.
    pub fn insert_import_source(&self, source: &ImportSourceRecord) -> Result<()> {
        let _ = normalize_blake3_hash(&source.content_blake3)?;
        validate_safe_path(Path::new(&source.blob_relpath))
            .map_err(|error| StorageError::InvalidPath(error.to_string()))?;
        self.conn.execute(
            "INSERT INTO import_sources (
                source_id, session_id, kind, display_name, content_blake3, byte_len,
                parser_version, blob_relpath, meta_json, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10);",
            params![
                source.source_id,
                source.session_id,
                source.kind,
                source.display_name,
                source.content_blake3,
                source.byte_len,
                source.parser_version,
                source.blob_relpath,
                source.meta_json,
                source.created_at,
            ],
        )?;
        Ok(())
    }

    /// Lists frozen source files attached to an import session in deterministic order.
    pub fn list_import_sources(&self, session_id: &str) -> Result<Vec<ImportSourceRecord>> {
        let mut statement = self.conn.prepare(
            "SELECT source_id, session_id, kind, display_name, content_blake3, byte_len,
                    parser_version, blob_relpath, meta_json, created_at
             FROM import_sources
             WHERE session_id = ?1
             ORDER BY created_at ASC, source_id ASC;",
        )?;
        let rows = statement.query_map([session_id], import_source_from_row)?;
        collect_rows(rows)
    }

    /// Records one immutable HydroGraph IR snapshot header.
    pub fn insert_hydrograph_snapshot(&self, snapshot: &HydroGraphSnapshotRecord) -> Result<()> {
        validate_safe_path(Path::new(&snapshot.blob_relpath))
            .map_err(|error| StorageError::InvalidPath(error.to_string()))?;
        self.conn.execute(
            "INSERT INTO hydrograph_snapshots (
                snapshot_id, session_id, parent_snapshot_id, revision, source_set_hash,
                mapping_hash, crs_hash, graph_hash, blob_relpath, summary_json, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11);",
            params![
                snapshot.snapshot_id,
                snapshot.session_id,
                snapshot.parent_snapshot_id,
                snapshot.revision,
                snapshot.source_set_hash,
                snapshot.mapping_hash,
                snapshot.crs_hash,
                snapshot.graph_hash,
                snapshot.blob_relpath,
                snapshot.summary_json,
                snapshot.created_at,
            ],
        )?;
        Ok(())
    }

    /// Fetches one HydroGraph snapshot header by ID.
    pub fn get_hydrograph_snapshot(
        &self,
        snapshot_id: &str,
    ) -> Result<Option<HydroGraphSnapshotRecord>> {
        self.conn
            .query_row(
                "SELECT snapshot_id, session_id, parent_snapshot_id, revision, source_set_hash,
                        mapping_hash, crs_hash, graph_hash, blob_relpath, summary_json, created_at
                 FROM hydrograph_snapshots
                 WHERE snapshot_id = ?1;",
                [snapshot_id],
                hydrograph_snapshot_from_row,
            )
            .optional()
            .map_err(Into::into)
    }

    /// Lists snapshots created within an import session in ascending revision order.
    pub fn list_hydrograph_snapshots(
        &self,
        session_id: &str,
    ) -> Result<Vec<HydroGraphSnapshotRecord>> {
        let mut statement = self.conn.prepare(
            "SELECT snapshot_id, session_id, parent_snapshot_id, revision, source_set_hash,
                    mapping_hash, crs_hash, graph_hash, blob_relpath, summary_json, created_at
             FROM hydrograph_snapshots
             WHERE session_id = ?1
             ORDER BY revision ASC, snapshot_id ASC;",
        )?;
        let rows = statement.query_map([session_id], hydrograph_snapshot_from_row)?;
        collect_rows(rows)
    }

    /// Atomically replaces all object bindings for a snapshot.
    pub fn replace_hydrograph_bindings(
        &mut self,
        snapshot_id: &str,
        bindings: &[HydroGraphBindingRecord],
    ) -> Result<()> {
        for binding in bindings {
            if binding.snapshot_id != snapshot_id {
                return Err(StorageError::InvalidData(format!(
                    "binding {} belongs to snapshot {}, expected {snapshot_id}",
                    binding.binding_id, binding.snapshot_id
                )));
            }
        }
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM hydrograph_bindings WHERE snapshot_id = ?1;",
            [snapshot_id],
        )?;
        for binding in bindings {
            tx.execute(
                "INSERT INTO hydrograph_bindings (
                    binding_id, snapshot_id, object_uid, engine_id, object_kind,
                    semantic_kind, sources_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7);",
                params![
                    binding.binding_id,
                    binding.snapshot_id,
                    binding.object_uid,
                    binding.engine_id,
                    binding.object_kind,
                    binding.semantic_kind,
                    binding.sources_json,
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Lists object bindings for a snapshot in deterministic order.
    pub fn list_hydrograph_bindings(
        &self,
        snapshot_id: &str,
    ) -> Result<Vec<HydroGraphBindingRecord>> {
        let mut statement = self.conn.prepare(
            "SELECT binding_id, snapshot_id, object_uid, engine_id, object_kind,
                    semantic_kind, sources_json
             FROM hydrograph_bindings
             WHERE snapshot_id = ?1
             ORDER BY object_kind ASC, engine_id ASC, object_uid ASC;",
        )?;
        let rows = statement.query_map([snapshot_id], hydrograph_binding_from_row)?;
        collect_rows(rows)
    }

    /// Looks up one object binding within a snapshot by persistent `object_uid`.
    pub fn find_hydrograph_binding_by_uid(
        &self,
        snapshot_id: &str,
        object_uid: &str,
    ) -> Result<Option<HydroGraphBindingRecord>> {
        self.conn
            .query_row(
                "SELECT binding_id, snapshot_id, object_uid, engine_id, object_kind,
                        semantic_kind, sources_json
                 FROM hydrograph_bindings
                 WHERE snapshot_id = ?1 AND object_uid = ?2;",
                params![snapshot_id, object_uid],
                hydrograph_binding_from_row,
            )
            .optional()
            .map_err(Into::into)
    }

    /// Looks up object bindings within a snapshot by case-insensitive `engine_id`.
    pub fn find_hydrograph_binding_by_engine_id(
        &self,
        snapshot_id: &str,
        engine_id: &str,
    ) -> Result<Vec<HydroGraphBindingRecord>> {
        let mut statement = self.conn.prepare(
            "SELECT binding_id, snapshot_id, object_uid, engine_id, object_kind,
                    semantic_kind, sources_json
             FROM hydrograph_bindings
             WHERE snapshot_id = ?1 AND LOWER(engine_id) = LOWER(?2)
             ORDER BY object_kind ASC, object_uid ASC;",
        )?;
        let rows =
            statement.query_map(params![snapshot_id, engine_id], hydrograph_binding_from_row)?;
        collect_rows(rows)
    }

    /// Appends one repair audit record to `import_repairs`.
    pub fn insert_import_repair(&self, repair: &ImportRepairRecord) -> Result<()> {
        self.conn.execute(
            "INSERT INTO import_repairs (
                repair_id, session_id, base_revision, new_revision, actions_json,
                before_graph_hash, after_graph_hash, reason, applied_by, created_at, undone
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11);",
            params![
                repair.repair_id,
                repair.session_id,
                repair.base_revision,
                repair.new_revision,
                repair.actions_json,
                repair.before_graph_hash,
                repair.after_graph_hash,
                repair.reason,
                repair.applied_by,
                repair.created_at,
                i64::from(repair.undone),
            ],
        )?;
        Ok(())
    }

    /// Lists all repair records for an import session ordered by `new_revision` ascending.
    pub fn list_import_repairs(&self, session_id: &str) -> Result<Vec<ImportRepairRecord>> {
        let mut statement = self.conn.prepare(
            "SELECT repair_id, session_id, base_revision, new_revision, actions_json,
                    before_graph_hash, after_graph_hash, reason, applied_by, created_at, undone
             FROM import_repairs
             WHERE session_id = ?1
             ORDER BY new_revision ASC, repair_id ASC;",
        )?;
        let rows = statement.query_map([session_id], import_repair_from_row)?;
        collect_rows(rows)
    }

    /// Marks the most recent non-undone repair in `session_id` as undone in one transaction.
    pub fn mark_last_repair_undone(
        &mut self,
        session_id: &str,
    ) -> Result<Option<ImportRepairRecord>> {
        let tx = self.conn.transaction()?;
        let latest: Option<ImportRepairRecord> = tx
            .query_row(
                "SELECT repair_id, session_id, base_revision, new_revision, actions_json,
                        before_graph_hash, after_graph_hash, reason, applied_by, created_at, undone
                 FROM import_repairs
                 WHERE session_id = ?1 AND undone = 0
                 ORDER BY new_revision DESC, repair_id DESC
                 LIMIT 1;",
                [session_id],
                import_repair_from_row,
            )
            .optional()?;
        let Some(mut repair) = latest else {
            tx.commit()?;
            return Ok(None);
        };
        tx.execute(
            "UPDATE import_repairs SET undone = 1 WHERE repair_id = ?1;",
            [&repair.repair_id],
        )?;
        tx.commit()?;
        repair.undone = true;
        Ok(Some(repair))
    }

    /// Atomically replaces all `object_remaps` rows for a session.
    pub fn replace_object_remaps(
        &mut self,
        session_id: &str,
        remaps: &[ObjectRemapRecord],
    ) -> Result<()> {
        for remap in remaps {
            if remap.session_id != session_id {
                return Err(StorageError::InvalidData(format!(
                    "object remap {} belongs to session {}, expected {session_id}",
                    remap.remap_id, remap.session_id
                )));
            }
        }
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM object_remaps WHERE session_id = ?1;",
            [session_id],
        )?;
        for remap in remaps {
            tx.execute(
                "INSERT INTO object_remaps (
                    remap_id, session_id, revision, old_uids_json, new_uids_json,
                    old_engine_ids_json, new_engine_ids_json, remap_kind, evidence_json,
                    review_status, note
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11);",
                params![
                    remap.remap_id,
                    remap.session_id,
                    remap.revision,
                    remap.old_uids_json,
                    remap.new_uids_json,
                    remap.old_engine_ids_json,
                    remap.new_engine_ids_json,
                    remap.remap_kind,
                    remap.evidence_json,
                    remap.review_status,
                    remap.note,
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Lists object remaps for a session ordered by revision and remap_id.
    pub fn list_object_remaps(&self, session_id: &str) -> Result<Vec<ObjectRemapRecord>> {
        let mut statement = self.conn.prepare(
            "SELECT remap_id, session_id, revision, old_uids_json, new_uids_json,
                    old_engine_ids_json, new_engine_ids_json, remap_kind, evidence_json,
                    review_status, note
             FROM object_remaps
             WHERE session_id = ?1
             ORDER BY revision ASC, remap_id ASC;",
        )?;
        let rows = statement.query_map([session_id], object_remap_from_row)?;
        collect_rows(rows)
    }

    /// Atomically replaces all `dependency_reviews` rows for a session.
    pub fn replace_dependency_reviews(
        &mut self,
        session_id: &str,
        reviews: &[DependencyReviewRecord],
    ) -> Result<()> {
        for review in reviews {
            if review.session_id != session_id {
                return Err(StorageError::InvalidData(format!(
                    "dependency review {} belongs to session {}, expected {session_id}",
                    review.impact_id, review.session_id
                )));
            }
        }
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM dependency_reviews WHERE session_id = ?1;",
            [session_id],
        )?;
        for review in reviews {
            tx.execute(
                "INSERT INTO dependency_reviews (
                    impact_id, session_id, project_id, dependency_id, dependency_kind, title,
                    remap_id, remap_kind, binding_state, blocking_commit,
                    affected_old_ids_json, affected_new_ids_json, affected_new_uids_json,
                    decision, review_note, reviewed_by, reviewed_at
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17
                 );",
                params![
                    review.impact_id,
                    review.session_id,
                    review.project_id,
                    review.dependency_id,
                    review.dependency_kind,
                    review.title,
                    review.remap_id,
                    review.remap_kind,
                    review.binding_state,
                    i64::from(review.blocking_commit),
                    review.affected_old_ids_json,
                    review.affected_new_ids_json,
                    review.affected_new_uids_json,
                    review.decision,
                    review.review_note,
                    review.reviewed_by,
                    review.reviewed_at,
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Lists dependency review items for a session.
    pub fn list_dependency_reviews(&self, session_id: &str) -> Result<Vec<DependencyReviewRecord>> {
        let mut statement = self.conn.prepare(
            "SELECT impact_id, session_id, project_id, dependency_id, dependency_kind, title,
                    remap_id, remap_kind, binding_state, blocking_commit,
                    affected_old_ids_json, affected_new_ids_json, affected_new_uids_json,
                    decision, review_note, reviewed_by, reviewed_at
             FROM dependency_reviews
             WHERE session_id = ?1
             ORDER BY impact_id ASC;",
        )?;
        let rows = statement.query_map([session_id], dependency_review_from_row)?;
        collect_rows(rows)
    }

    /// Lists dependency review items belonging to one project across all
    /// import sessions (used for supersede-chain cycle detection).
    pub(crate) fn list_dependency_reviews_by_project(
        &self,
        project_id: &str,
    ) -> Result<Vec<DependencyReviewRecord>> {
        let mut statement = self.conn.prepare(
            "SELECT impact_id, session_id, project_id, dependency_id, dependency_kind, title,
                    remap_id, remap_kind, binding_state, blocking_commit,
                    affected_old_ids_json, affected_new_ids_json, affected_new_uids_json,
                    decision, review_note, reviewed_by, reviewed_at
             FROM dependency_reviews
             WHERE project_id = ?1
             ORDER BY impact_id ASC;",
        )?;
        let rows = statement.query_map([project_id], dependency_review_from_row)?;
        collect_rows(rows)
    }

    /// Records an engineer's explicit review decision for one dependency impact.
    #[allow(clippy::too_many_arguments)]
    pub fn update_dependency_review_decision(
        &self,
        session_id: &str,
        impact_id: &str,
        decision: &str,
        binding_state: &str,
        blocking_commit: bool,
        review_note: &str,
        reviewed_by: &str,
        reviewed_at: &str,
    ) -> Result<DependencyReviewRecord> {
        let changed = self.conn.execute(
            "UPDATE dependency_reviews
             SET decision = ?1,
                 binding_state = ?2,
                 blocking_commit = ?3,
                 review_note = ?4,
                 reviewed_by = ?5,
                 reviewed_at = ?6
             WHERE session_id = ?7 AND impact_id = ?8;",
            params![
                decision,
                binding_state,
                i64::from(blocking_commit),
                review_note,
                reviewed_by,
                reviewed_at,
                session_id,
                impact_id,
            ],
        )?;
        if changed != 1 {
            return Err(StorageError::NotFound(format!(
                "dependency review {impact_id} in session {session_id}"
            )));
        }
        self.conn
            .query_row(
                "SELECT impact_id, session_id, project_id, dependency_id, dependency_kind, title,
                        remap_id, remap_kind, binding_state, blocking_commit,
                        affected_old_ids_json, affected_new_ids_json, affected_new_uids_json,
                        decision, review_note, reviewed_by, reviewed_at
                 FROM dependency_reviews
                 WHERE session_id = ?1 AND impact_id = ?2;",
                params![session_id, impact_id],
                dependency_review_from_row,
            )
            .map_err(Into::into)
    }

    /// Atomically upserts per-scenario versioned constraint bindings.
    pub fn upsert_constraint_bindings(&mut self, bindings: &[ConstraintBindingRow]) -> Result<()> {
        let tx = self.conn.transaction()?;
        upsert_constraint_bindings_in(&tx, bindings)?;
        tx.commit()?;
        Ok(())
    }

    /// Lists persisted per-scenario constraint binding rows.
    pub fn list_constraint_bindings_by_scenario(
        &self,
        project_id: &str,
        scenario_id: &str,
    ) -> Result<Vec<ConstraintBindingRow>> {
        let mut statement = self.conn.prepare(
            "SELECT binding_id, project_id, scenario_id, constraint_id, model_version,
                    target_uids_json, target_engine_ids_json, binding_state, source_remap_id,
                    updated_at
             FROM constraint_bindings
             WHERE project_id = ?1 AND scenario_id = ?2
             ORDER BY constraint_id ASC;",
        )?;
        let rows = statement.query_map(
            params![project_id, scenario_id],
            constraint_binding_from_row,
        )?;
        collect_rows(rows)
    }

    /// Fetches the formal scenario-to-HydroGraph snapshot binding, if any.
    pub fn get_scenario_graph_binding(
        &self,
        scenario_id: &str,
    ) -> Result<Option<ScenarioGraphBindingRecord>> {
        self.conn
            .query_row(
                "SELECT scenario_id, project_id, session_id, snapshot_id, graph_hash,
                        doc_hash, created_at
                 FROM scenario_graph_bindings
                 WHERE scenario_id = ?1;",
                [scenario_id],
                scenario_graph_binding_from_row,
            )
            .optional()
            .map_err(Into::into)
    }

    /// Lists all scenario-to-HydroGraph bindings belonging to one project.
    pub fn list_scenario_graph_bindings_by_project(
        &self,
        project_id: &str,
    ) -> Result<Vec<ScenarioGraphBindingRecord>> {
        let mut statement = self.conn.prepare(
            "SELECT scenario_id, project_id, session_id, snapshot_id, graph_hash,
                    doc_hash, created_at
             FROM scenario_graph_bindings
             WHERE project_id = ?1
             ORDER BY created_at ASC, scenario_id ASC;",
        )?;
        let rows = statement.query_map([project_id], scenario_graph_binding_from_row)?;
        collect_rows(rows)
    }

    /// Lists unresolved hard-constraint blocks for a scenario by inspecting both
    /// `scenario_graph_bindings -> dependency_reviews` and persisted
    /// `constraint_bindings` in `pending_review`, `target_missing`, or `invalidated`.
    pub fn list_unresolved_scenario_constraint_blocks(
        &self,
        project_id: &str,
        scenario_id: &str,
    ) -> Result<Vec<DependencyReviewRecord>> {
        let mut statement = self.conn.prepare(
            "SELECT d.impact_id, d.session_id, d.project_id, d.dependency_id, d.dependency_kind,
                    d.title, d.remap_id, d.remap_kind, d.binding_state, d.blocking_commit,
                    d.affected_old_ids_json, d.affected_new_ids_json, d.affected_new_uids_json,
                    d.decision, d.review_note, d.reviewed_by, d.reviewed_at
             FROM scenario_graph_bindings sgb
             INNER JOIN dependency_reviews d ON d.session_id = sgb.session_id
             WHERE sgb.project_id = ?1
               AND sgb.scenario_id = ?2
               AND d.dependency_kind = 'hard_constraint'
               AND (
                   d.blocking_commit = 1
                   OR d.binding_state IN ('pending_review', 'target_missing', 'invalidated')
               )
               AND (d.decision IS NULL OR d.binding_state IN ('pending_review', 'target_missing', 'invalidated'))
             ORDER BY d.impact_id ASC;",
        )?;
        let mut blocks = collect_rows(
            statement.query_map(params![project_id, scenario_id], dependency_review_from_row)?,
        )?;

        let existing_ids: HashSet<String> = blocks
            .iter()
            .map(|item| item.dependency_id.clone())
            .collect();
        let binding_rows = self.list_constraint_bindings_by_scenario(project_id, scenario_id)?;
        for row in binding_rows {
            if matches!(
                row.binding_state.as_str(),
                "pending_review" | "target_missing" | "invalidated"
            ) && !existing_ids.contains(&row.constraint_id)
            {
                blocks.push(DependencyReviewRecord {
                    impact_id: format!("binding:{}", row.binding_id),
                    session_id: String::new(),
                    project_id: Some(row.project_id),
                    dependency_id: row.constraint_id,
                    dependency_kind: "hard_constraint".to_owned(),
                    title: format!("Unresolved constraint binding ({})", row.binding_state),
                    remap_id: row.source_remap_id.unwrap_or_default(),
                    remap_kind: "ambiguous".to_owned(),
                    binding_state: row.binding_state,
                    blocking_commit: true,
                    affected_old_ids_json: "[]".to_owned(),
                    affected_new_ids_json: row.target_engine_ids_json,
                    affected_new_uids_json: row.target_uids_json,
                    decision: None,
                    review_note: "硬约束绑定尚未复核确认，禁止绕过".to_owned(),
                    reviewed_by: None,
                    reviewed_at: None,
                });
            }
        }
        Ok(blocks)
    }

    /// Atomically commits a new-project import: validates session revision,
    /// preview token, and zero unresolved blocking dependency reviews; inserts
    /// the project, root scenario, `scenario_graph_bindings`, optional
    /// `constraint_bindings`, and audit event; consumes `preview_token`.
    /// Any failure rolls back the entire SQLite transaction.
    #[allow(clippy::too_many_arguments)]
    pub fn commit_import_new_project_tx(
        &mut self,
        session_id: &str,
        expected_revision: i64,
        expected_preview_token: &str,
        project: &ProjectRecord,
        root_scenario: &ScenarioRecord,
        graph_binding: &ScenarioGraphBindingRecord,
        constraint_bindings: &[ConstraintBindingRow],
        event: &EventRecord,
        committed_at: &str,
    ) -> Result<i64> {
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
        if graph_binding.project_id != project.project_id
            || graph_binding.scenario_id != root_scenario.scenario_id
            || graph_binding.session_id != session_id
        {
            return Err(StorageError::InvalidData(
                "scenario_graph_binding identifiers do not match committed project/scenario/session"
                    .to_owned(),
            ));
        }
        if event.project_id != project.project_id {
            return Err(StorageError::InvalidData(format!(
                "commit event belongs to project {}, expected {}",
                event.project_id, project.project_id
            )));
        }

        let tx = self.conn.transaction()?;
        verify_session_ready_for_commit_in(
            &tx,
            session_id,
            None,
            expected_revision,
            expected_preview_token,
        )?;
        verify_no_unresolved_blocking_reviews_in(&tx, session_id)?;

        insert_project_row(&tx, project)?;
        insert_scenario_row(&tx, root_scenario)?;
        insert_scenario_graph_binding_in(&tx, graph_binding)?;
        upsert_constraint_bindings_in(&tx, constraint_bindings)?;
        let event_id = insert_event_row(&tx, event)?;
        consume_import_session_commit_in(
            &tx,
            session_id,
            expected_revision,
            Some(&project.project_id),
            committed_at,
        )?;
        tx.commit()?;
        Ok(event_id)
    }

    /// Atomically commits a re-import into an existing project as a new child
    /// scenario.
    ///
    /// **CRITICAL INVARIANT**: `projects.base_doc_hash` is NEVER modified, so
    /// historical scenarios, runs, reports, and constraints remain intact.
    /// Consumes `preview_token` and rolls back completely on any error.
    #[allow(clippy::too_many_arguments)]
    pub fn commit_import_reimport_scenario_tx(
        &mut self,
        session_id: &str,
        expected_revision: i64,
        expected_preview_token: &str,
        expected_constraint_revision: Option<i64>,
        new_scenario: &ScenarioRecord,
        graph_binding: &ScenarioGraphBindingRecord,
        constraint_bindings: &[ConstraintBindingRow],
        event: &EventRecord,
        committed_at: &str,
    ) -> Result<i64> {
        self.commit_import_reimport_scenario_tx_with_approval_hash(
            session_id,
            expected_revision,
            expected_preview_token,
            expected_constraint_revision,
            None,
            new_scenario,
            graph_binding,
            constraint_bindings,
            event,
            committed_at,
        )
    }

    /// Same as [`Self::commit_import_reimport_scenario_tx`] but additionally verifies
    /// inside the SQLite transaction that the project's full approved citation set
    /// still matches the frozen version hash (`P0-G` concurrency guard).
    #[allow(clippy::too_many_arguments)]
    pub fn commit_import_reimport_scenario_tx_with_approval_hash(
        &mut self,
        session_id: &str,
        expected_revision: i64,
        expected_preview_token: &str,
        expected_constraint_revision: Option<i64>,
        expected_approval_citation_hash: Option<&str>,
        new_scenario: &ScenarioRecord,
        graph_binding: &ScenarioGraphBindingRecord,
        constraint_bindings: &[ConstraintBindingRow],
        event: &EventRecord,
        committed_at: &str,
    ) -> Result<i64> {
        if new_scenario.parent_id.is_none() {
            return Err(StorageError::InvalidData(
                "re-import scenario must specify a parent_id (base scenario)".to_owned(),
            ));
        }
        if graph_binding.project_id != new_scenario.project_id
            || graph_binding.scenario_id != new_scenario.scenario_id
            || graph_binding.session_id != session_id
        {
            return Err(StorageError::InvalidData(
                "scenario_graph_binding identifiers do not match committed scenario/session"
                    .to_owned(),
            ));
        }
        if event.project_id != new_scenario.project_id {
            return Err(StorageError::InvalidData(format!(
                "commit event belongs to project {}, expected {}",
                event.project_id, new_scenario.project_id
            )));
        }

        let tx = self.conn.transaction()?;
        verify_session_ready_for_commit_in(
            &tx,
            session_id,
            Some(&new_scenario.project_id),
            expected_revision,
            expected_preview_token,
        )?;

        let existing_project: Option<String> = tx
            .query_row(
                "SELECT base_doc_hash FROM projects WHERE project_id = ?1;",
                [&new_scenario.project_id],
                |row| row.get(0),
            )
            .optional()?;
        if existing_project.is_none() {
            return Err(StorageError::NotFound(format!(
                "project {}",
                new_scenario.project_id
            )));
        }

        if let Some(expected) = expected_constraint_revision {
            let (count, max): (i64, Option<i64>) = tx.query_row(
                "SELECT COUNT(*), MAX(revision) FROM project_constraint_revisions WHERE project_id = ?1;",
                [&new_scenario.project_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            let actual = max.unwrap_or(0);
            if count != actual {
                return Err(StorageError::InvalidData(format!(
                    "constraint revision history for {} is not contiguous ({count} rows, max {actual})",
                    new_scenario.project_id
                )));
            }
            if actual != expected {
                return Err(StorageError::ConstraintRevisionConflict { expected, actual });
            }
        }
        if let Some(expected) = expected_approval_citation_hash {
            let actual = approved_citations_hash_in(&tx, &new_scenario.project_id)?;
            if actual != expected {
                return Err(StorageError::ApprovalCitationConflict {
                    expected: expected.to_owned(),
                    actual,
                });
            }
        }

        verify_no_unresolved_blocking_reviews_in(&tx, session_id)?;

        // Insert new child scenario without mutating projects.base_doc_hash.
        insert_scenario_row(&tx, new_scenario)?;
        insert_scenario_graph_binding_in(&tx, graph_binding)?;
        upsert_constraint_bindings_in(&tx, constraint_bindings)?;
        let event_id = insert_event_row(&tx, event)?;
        consume_import_session_commit_in(
            &tx,
            session_id,
            expected_revision,
            Some(&new_scenario.project_id),
            committed_at,
        )?;
        tx.commit()?;
        Ok(event_id)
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

fn normalize_blake3_hash(hash: &str) -> Result<String> {
    let raw = hash.strip_prefix("blake3:").unwrap_or(hash);
    validate_blob_hash(raw)
}

fn validate_blob_segment(segment: &str, field: &str) -> Result<()> {
    if segment.is_empty()
        || segment.len() > 64
        || !segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err(StorageError::InvalidPath(format!(
            "import blob {field} {segment:?} must contain only ASCII alphanumeric, '-' or '_'"
        )));
    }
    Ok(())
}

fn update_import_session_cas_in(
    conn: &Connection,
    session_id: &str,
    expected_revision: i64,
    update: &ImportSessionUpdate,
) -> Result<ImportSessionRecord> {
    let next_revision = expected_revision
        .checked_add(1)
        .ok_or_else(|| StorageError::InvalidData("import session revision overflow".to_owned()))?;
    let changed = conn.execute(
        "UPDATE import_sessions
         SET status = ?1,
             revision = ?2,
             mapping_json = ?3,
             crs_json = ?4,
             snapshot_id = ?5,
             preview_token = ?6,
             preview_payload_json = ?7,
             preview_expires_at = ?8,
             updated_at = ?9
         WHERE session_id = ?10 AND revision = ?11;",
        params![
            update.status,
            next_revision,
            update.mapping_json,
            update.crs_json,
            update.snapshot_id,
            update.preview_token,
            update.preview_payload_json,
            update.preview_expires_at,
            update.updated_at,
            session_id,
            expected_revision,
        ],
    )?;
    let existing = conn
        .query_row(
            "SELECT session_id, project_id, base_scenario_id, target_engine, status, revision,
                    owner_role, mapping_json, crs_json, snapshot_id, preview_token,
                    preview_payload_json, preview_expires_at, created_at, updated_at
             FROM import_sessions
             WHERE session_id = ?1;",
            [session_id],
            import_session_from_row,
        )
        .optional()?;
    if changed == 1 {
        return existing
            .ok_or_else(|| StorageError::NotFound(format!("import session {session_id}")));
    }
    match existing {
        None => Err(StorageError::NotFound(format!(
            "import session {session_id}"
        ))),
        Some(session) => Err(StorageError::SessionRevisionConflict {
            session_id: session_id.to_owned(),
            expected: expected_revision,
            actual: session.revision,
        }),
    }
}

fn verify_session_ready_for_commit_in(
    tx: &Connection,
    session_id: &str,
    expected_project_id: Option<&str>,
    expected_revision: i64,
    expected_preview_token: &str,
) -> Result<ImportSessionRecord> {
    if expected_preview_token.trim().is_empty() {
        return Err(StorageError::PreviewTokenInvalid(
            "preview token must not be empty".to_owned(),
        ));
    }
    let session = tx
        .query_row(
            "SELECT session_id, project_id, base_scenario_id, target_engine, status, revision,
                    owner_role, mapping_json, crs_json, snapshot_id, preview_token,
                    preview_payload_json, preview_expires_at, created_at, updated_at
             FROM import_sessions
             WHERE session_id = ?1;",
            [session_id],
            import_session_from_row,
        )
        .optional()?
        .ok_or_else(|| StorageError::NotFound(format!("import session {session_id}")))?;

    if session.status == "committed" {
        return Err(StorageError::PreviewTokenInvalid(format!(
            "import session {session_id} has already been committed"
        )));
    }
    if session.revision != expected_revision {
        return Err(StorageError::SessionRevisionConflict {
            session_id: session_id.to_owned(),
            expected: expected_revision,
            actual: session.revision,
        });
    }
    if let Some(expected_project) = expected_project_id
        && session.project_id.as_deref() != Some(expected_project)
    {
        return Err(StorageError::InvalidData(format!(
            "import session {session_id} belongs to project {:?}, expected {expected_project:?}",
            session.project_id
        )));
    }
    if session.preview_token.as_deref() != Some(expected_preview_token) {
        return Err(StorageError::PreviewTokenInvalid(format!(
            "preview token mismatch or already consumed for session {session_id}"
        )));
    }
    Ok(session)
}

fn list_approved_citations_in(
    conn: &Connection,
    project_id: &str,
) -> Result<Vec<ApprovedCitationSnapshot>> {
    let mut statement = conn.prepare(
        "SELECT memory_id, item_type, content, source_ref, scope_json, proposed_by,
                reviewed_at, reviewer_note
         FROM project_memory_items
         WHERE project_id = ?1 AND status = 'approved'
         ORDER BY memory_id ASC;",
    )?;
    let rows = statement.query_map([project_id], |row| {
        Ok(ApprovedCitationSnapshot {
            memory_id: row.get(0)?,
            item_type: row.get(1)?,
            content: row.get(2)?,
            source_ref: row.get(3)?,
            scope_json: row.get(4)?,
            proposed_by: row.get(5)?,
            reviewed_at: row.get(6)?,
            reviewer_note: row.get(7)?,
        })
    })?;
    collect_rows(rows)
}

fn approved_citations_hash_in(conn: &Connection, project_id: &str) -> Result<String> {
    let items = list_approved_citations_in(conn, project_id)?;
    approved_citations_hash_of(&items)
}

fn verify_no_unresolved_blocking_reviews_in(tx: &Connection, session_id: &str) -> Result<()> {
    let unresolved: Vec<String> = {
        let mut statement = tx.prepare(
            "SELECT impact_id
             FROM dependency_reviews
             WHERE session_id = ?1
               AND (
                   (blocking_commit = 1 AND (decision IS NULL OR TRIM(decision) = ''))
                   OR (
                       dependency_kind = 'hard_constraint'
                       AND binding_state IN ('pending_review', 'target_missing', 'invalidated')
                   )
               )
             ORDER BY impact_id ASC;",
        )?;
        let rows = statement.query_map([session_id], |row| row.get::<_, String>(0))?;
        collect_rows(rows)?
    };
    if !unresolved.is_empty() {
        return Err(StorageError::UnresolvedDependencyBlock(format!(
            "session {session_id} still has {} unresolved hard-constraint review(s): {}",
            unresolved.len(),
            unresolved.join(", ")
        )));
    }
    Ok(())
}

fn insert_scenario_graph_binding_in(
    tx: &Connection,
    binding: &ScenarioGraphBindingRecord,
) -> Result<()> {
    tx.execute(
        "INSERT INTO scenario_graph_bindings (
            scenario_id, project_id, session_id, snapshot_id, graph_hash, doc_hash, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7);",
        params![
            binding.scenario_id,
            binding.project_id,
            binding.session_id,
            binding.snapshot_id,
            binding.graph_hash,
            binding.doc_hash,
            binding.created_at,
        ],
    )?;
    Ok(())
}

fn upsert_constraint_bindings_in(tx: &Connection, bindings: &[ConstraintBindingRow]) -> Result<()> {
    for binding in bindings {
        tx.execute(
            "INSERT INTO constraint_bindings (
                binding_id, project_id, scenario_id, constraint_id, model_version,
                target_uids_json, target_engine_ids_json, binding_state, source_remap_id,
                updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(scenario_id, constraint_id) DO UPDATE SET
                binding_id = excluded.binding_id,
                model_version = excluded.model_version,
                target_uids_json = excluded.target_uids_json,
                target_engine_ids_json = excluded.target_engine_ids_json,
                binding_state = excluded.binding_state,
                source_remap_id = excluded.source_remap_id,
                updated_at = excluded.updated_at;",
            params![
                binding.binding_id,
                binding.project_id,
                binding.scenario_id,
                binding.constraint_id,
                binding.model_version,
                binding.target_uids_json,
                binding.target_engine_ids_json,
                binding.binding_state,
                binding.source_remap_id,
                binding.updated_at,
            ],
        )?;
    }
    Ok(())
}

fn consume_import_session_commit_in(
    tx: &Connection,
    session_id: &str,
    expected_revision: i64,
    project_id: Option<&str>,
    committed_at: &str,
) -> Result<()> {
    let next_revision = expected_revision
        .checked_add(1)
        .ok_or_else(|| StorageError::InvalidData("import session revision overflow".to_owned()))?;
    let changed = tx.execute(
        "UPDATE import_sessions
         SET project_id = COALESCE(?1, project_id),
             status = 'committed',
             revision = ?2,
             preview_token = NULL,
             preview_expires_at = NULL,
             updated_at = ?3
         WHERE session_id = ?4 AND revision = ?5;",
        params![
            project_id,
            next_revision,
            committed_at,
            session_id,
            expected_revision,
        ],
    )?;
    if changed != 1 {
        return Err(StorageError::SessionRevisionConflict {
            session_id: session_id.to_owned(),
            expected: expected_revision,
            actual: expected_revision,
        });
    }
    Ok(())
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

fn import_session_from_row(row: &Row<'_>) -> rusqlite::Result<ImportSessionRecord> {
    Ok(ImportSessionRecord {
        session_id: row.get(0)?,
        project_id: row.get(1)?,
        base_scenario_id: row.get(2)?,
        target_engine: row.get(3)?,
        status: row.get(4)?,
        revision: row.get(5)?,
        owner_role: row.get(6)?,
        mapping_json: row.get(7)?,
        crs_json: row.get(8)?,
        snapshot_id: row.get(9)?,
        preview_token: row.get(10)?,
        preview_payload_json: row.get(11)?,
        preview_expires_at: row.get(12)?,
        created_at: row.get(13)?,
        updated_at: row.get(14)?,
    })
}

fn import_source_from_row(row: &Row<'_>) -> rusqlite::Result<ImportSourceRecord> {
    Ok(ImportSourceRecord {
        source_id: row.get(0)?,
        session_id: row.get(1)?,
        kind: row.get(2)?,
        display_name: row.get(3)?,
        content_blake3: row.get(4)?,
        byte_len: row.get(5)?,
        parser_version: row.get(6)?,
        blob_relpath: row.get(7)?,
        meta_json: row.get(8)?,
        created_at: row.get(9)?,
    })
}

fn hydrograph_snapshot_from_row(row: &Row<'_>) -> rusqlite::Result<HydroGraphSnapshotRecord> {
    Ok(HydroGraphSnapshotRecord {
        snapshot_id: row.get(0)?,
        session_id: row.get(1)?,
        parent_snapshot_id: row.get(2)?,
        revision: row.get(3)?,
        source_set_hash: row.get(4)?,
        mapping_hash: row.get(5)?,
        crs_hash: row.get(6)?,
        graph_hash: row.get(7)?,
        blob_relpath: row.get(8)?,
        summary_json: row.get(9)?,
        created_at: row.get(10)?,
    })
}

fn hydrograph_binding_from_row(row: &Row<'_>) -> rusqlite::Result<HydroGraphBindingRecord> {
    Ok(HydroGraphBindingRecord {
        binding_id: row.get(0)?,
        snapshot_id: row.get(1)?,
        object_uid: row.get(2)?,
        engine_id: row.get(3)?,
        object_kind: row.get(4)?,
        semantic_kind: row.get(5)?,
        sources_json: row.get(6)?,
    })
}

fn import_repair_from_row(row: &Row<'_>) -> rusqlite::Result<ImportRepairRecord> {
    Ok(ImportRepairRecord {
        repair_id: row.get(0)?,
        session_id: row.get(1)?,
        base_revision: row.get(2)?,
        new_revision: row.get(3)?,
        actions_json: row.get(4)?,
        before_graph_hash: row.get(5)?,
        after_graph_hash: row.get(6)?,
        reason: row.get(7)?,
        applied_by: row.get(8)?,
        created_at: row.get(9)?,
        undone: row.get::<_, i64>(10)? != 0,
    })
}

fn object_remap_from_row(row: &Row<'_>) -> rusqlite::Result<ObjectRemapRecord> {
    Ok(ObjectRemapRecord {
        remap_id: row.get(0)?,
        session_id: row.get(1)?,
        revision: row.get(2)?,
        old_uids_json: row.get(3)?,
        new_uids_json: row.get(4)?,
        old_engine_ids_json: row.get(5)?,
        new_engine_ids_json: row.get(6)?,
        remap_kind: row.get(7)?,
        evidence_json: row.get(8)?,
        review_status: row.get(9)?,
        note: row.get(10)?,
    })
}

fn dependency_review_from_row(row: &Row<'_>) -> rusqlite::Result<DependencyReviewRecord> {
    Ok(DependencyReviewRecord {
        impact_id: row.get(0)?,
        session_id: row.get(1)?,
        project_id: row.get(2)?,
        dependency_id: row.get(3)?,
        dependency_kind: row.get(4)?,
        title: row.get(5)?,
        remap_id: row.get(6)?,
        remap_kind: row.get(7)?,
        binding_state: row.get(8)?,
        blocking_commit: row.get::<_, i64>(9)? != 0,
        affected_old_ids_json: row.get(10)?,
        affected_new_ids_json: row.get(11)?,
        affected_new_uids_json: row.get(12)?,
        decision: row.get(13)?,
        review_note: row.get(14)?,
        reviewed_by: row.get(15)?,
        reviewed_at: row.get(16)?,
    })
}

fn scenario_graph_binding_from_row(row: &Row<'_>) -> rusqlite::Result<ScenarioGraphBindingRecord> {
    Ok(ScenarioGraphBindingRecord {
        scenario_id: row.get(0)?,
        project_id: row.get(1)?,
        session_id: row.get(2)?,
        snapshot_id: row.get(3)?,
        graph_hash: row.get(4)?,
        doc_hash: row.get(5)?,
        created_at: row.get(6)?,
    })
}

fn constraint_binding_from_row(row: &Row<'_>) -> rusqlite::Result<ConstraintBindingRow> {
    Ok(ConstraintBindingRow {
        binding_id: row.get(0)?,
        project_id: row.get(1)?,
        scenario_id: row.get(2)?,
        constraint_id: row.get(3)?,
        model_version: row.get(4)?,
        target_uids_json: row.get(5)?,
        target_engine_ids_json: row.get(6)?,
        binding_state: row.get(7)?,
        source_remap_id: row.get(8)?,
        updated_at: row.get(9)?,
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
    fn draft_snapshots_are_bounded_per_project_and_atomic_with_events() {
        let temp = TempWorkspace::new();
        let mut store = WorkspaceStore::open(temp.root()).unwrap();
        let preview = |project: &str| EventRecord {
            scenario_id: Some(format!("{project}-root")),
            ..event(0, project, "patch.previewed")
        };
        for id in ["a", "b"] {
            store.insert_project(&project(id)).unwrap();
            store
                .insert_scenario(&scenario(&format!("{id}-root"), id, None, 1))
                .unwrap();
        }
        let snapshot = r#"{"name":"test"}"#;
        let b = store.save_patch_draft(&preview("b"), snapshot).unwrap();
        let first = store.save_patch_draft(&preview("a"), snapshot).unwrap();
        for _ in 0..MAX_PATCH_DRAFTS {
            store.save_patch_draft(&preview("a"), snapshot).unwrap();
        }
        let drafts = store.patch_drafts("a").unwrap();
        assert_eq!(drafts.len(), MAX_PATCH_DRAFTS);
        assert_eq!(store.patch_draft("a", first).unwrap(), None);
        assert_eq!(store.patch_draft("a", b).unwrap(), None);
        assert_eq!(
            store.patch_draft("b", b).unwrap().as_deref(),
            Some(snapshot)
        );

        let latest = drafts[0].draft_id;
        assert!(store.save_patch_draft(&preview("a"), "invalid").is_err());
        assert_eq!(store.latest_event_id().unwrap(), latest);
        let duplicate = scenario("a-root", "a", None, 2);
        let branch = event(0, "a", "scenario.branched");
        assert!(
            store
                .insert_branch(&duplicate, &branch, Some(latest))
                .is_err()
        );
        assert!(store.patch_draft("a", latest).unwrap().is_some());
        assert_eq!(store.latest_event_id().unwrap(), latest);
    }

    #[test]
    fn v3_database_upgrades_to_v5_preserving_drafts_and_constraint_revisions() {
        let temp = TempWorkspace::new();
        let db_path = temp.root().join("workbench.sqlite3");
        let draft_id;
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE schema_migrations (
                    version INTEGER PRIMARY KEY,
                    applied_at INTEGER NOT NULL
                );
                INSERT INTO schema_migrations(version, applied_at) VALUES (1, 1);
                INSERT INTO schema_migrations(version, applied_at) VALUES (2, 1);
                INSERT INTO schema_migrations(version, applied_at) VALUES (3, 1);",
            )
            .unwrap();
            conn.execute_batch(SCHEMA_V1).unwrap();
            conn.execute_batch(SCHEMA_V3).unwrap();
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
                "INSERT INTO events (
                    project_id, scenario_id, run_id, event_type, payload_json, created_at
                 ) VALUES (?1, ?2, NULL, ?3, ?4, ?5);",
                params!["p1", "s1", "patch.previewed", "{}", 2],
            )
            .unwrap();
            draft_id = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO patch_drafts(draft_id, project_id, snapshot_json) VALUES (?1, ?2, ?3);",
                params![draft_id, "p1", r#"{"name":"legacy-draft"}"#],
            )
            .unwrap();
        }

        let mut store = WorkspaceStore::open(temp.root()).unwrap();
        assert_eq!(store.constraint_revision("p1").unwrap(), 0);
        assert!(
            store
                .patch_draft("p1", draft_id)
                .unwrap()
                .as_deref()
                .is_some_and(|data| data.contains("legacy-draft"))
        );
        let revision_event = EventRecord {
            project_id: "p1".into(),
            event_type: "constraint.confirmed".into(),
            payload_json: r#"{"revision":1}"#.into(),
            ..event(0, "p1", "constraint.confirmed")
        };
        let (revision, _) = store
            .append_constraint_revision(
                "p1",
                "confirm",
                "c1",
                r#"{"constraint_id":"c1"}"#,
                &revision_event,
            )
            .unwrap();
        assert_eq!(revision, 1);
        assert_eq!(store.constraint_revision("p1").unwrap(), 1);
        assert_eq!(store.list_constraint_revisions("p1").unwrap().len(), 1);
        drop(store);

        let reopened = WorkspaceStore::open(temp.root()).unwrap();
        assert_eq!(reopened.constraint_revision("p1").unwrap(), 1);
        assert!(reopened.patch_draft("p1", draft_id).unwrap().is_some());
        let conn = Connection::open(reopened.db_path()).unwrap();
        let versions: Vec<i64> = conn
            .prepare("SELECT version FROM schema_migrations ORDER BY version;")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(|row| row.unwrap())
            .collect::<Vec<i64>>();
        assert_eq!(versions, vec![1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn v4_database_upgrades_to_v5_preserving_constraints_and_adding_memory() {
        let temp = TempWorkspace::new();
        let db_path = temp.root().join("workbench.sqlite3");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE schema_migrations (
                    version INTEGER PRIMARY KEY,
                    applied_at INTEGER NOT NULL
                );
                INSERT INTO schema_migrations(version, applied_at) VALUES (1, 1);
                INSERT INTO schema_migrations(version, applied_at) VALUES (2, 1);
                INSERT INTO schema_migrations(version, applied_at) VALUES (3, 1);
                INSERT INTO schema_migrations(version, applied_at) VALUES (4, 1);",
            )
            .unwrap();
            conn.execute_batch(SCHEMA_V1).unwrap();
            conn.execute_batch(SCHEMA_V3).unwrap();
            conn.execute_batch(SCHEMA_V4).unwrap();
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
                "INSERT INTO events (
                    project_id, scenario_id, run_id, event_type, payload_json, created_at
                 ) VALUES (?1, ?2, NULL, ?3, ?4, ?5);",
                params!["p1", "s1", "constraint.confirmed", "{}", 2],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO project_constraint_revisions (
                    project_id, revision, action, constraint_id, payload_json, created_at
                 ) VALUES (?1, 1, 'confirm', 'c1', ?2, 2);",
                params!["p1", r#"{"constraint_id":"c1"}"#],
            )
            .unwrap();
        }

        let store = WorkspaceStore::open(temp.root()).unwrap();
        assert_eq!(store.constraint_revision("p1").unwrap(), 1);
        assert_eq!(store.list_constraint_revisions("p1").unwrap().len(), 1);
        assert!(store.list_memory_items("p1", 10).unwrap().is_empty());
        let item = ProjectMemoryItem {
            memory_id: "mem-1".into(),
            project_id: "p1".into(),
            item_type: "annotation".into(),
            content: "保留历史批注".into(),
            status: "open".into(),
            source_ref: None,
            scope_json: None,
            proposed_by: "operator".into(),
            created_at: 3,
            reviewed_at: None,
            reviewer_note: None,
        };
        store.insert_memory_item(&item).unwrap();
        let conn = Connection::open(store.db_path()).unwrap();
        let versions: Vec<i64> = conn
            .prepare("SELECT version FROM schema_migrations ORDER BY version;")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(|row| row.unwrap())
            .collect::<Vec<i64>>();
        assert_eq!(versions, vec![1, 2, 3, 4, 5, 6]);
        drop(conn);
        drop(store);
        let reopened = WorkspaceStore::open(temp.root()).unwrap();
        assert_eq!(
            reopened
                .get_memory_item("p1", "mem-1")
                .unwrap()
                .unwrap()
                .content,
            "保留历史批注"
        );
    }

    #[test]
    fn branch_transaction_rejects_stale_constraint_revision_without_writeback() {
        let temp = TempWorkspace::new();
        let mut store = WorkspaceStore::open(temp.root()).unwrap();
        store.insert_project(&project("p1")).unwrap();
        store
            .insert_scenario(&scenario("root", "p1", None, 1))
            .unwrap();
        let constraint_event = event(0, "p1", "constraint.confirmed");
        let (revision, _) = store
            .append_constraint_revision("p1", "confirm", "c1", "{}", &constraint_event)
            .unwrap();
        assert_eq!(revision, 1);
        let before = store.latest_event_id().unwrap();
        let child = scenario("child", "p1", Some("root"), 2);
        let branch_event = event(0, "p1", "scenario.branched");
        let error = store
            .insert_branch_at_constraint_revision(&child, &branch_event, None, Some(0))
            .unwrap_err();
        assert!(matches!(
            error,
            StorageError::ConstraintRevisionConflict {
                expected: 0,
                actual: 1
            }
        ));
        assert!(store.get_scenario("child").unwrap().is_none());
        assert_eq!(store.latest_event_id().unwrap(), before);
        let event_id = store
            .insert_branch_at_constraint_revision(&child, &branch_event, None, Some(1))
            .unwrap();
        assert!(event_id > before);
        assert!(store.get_scenario("child").unwrap().is_some());
    }

    #[test]
    fn constraint_history_corruption_is_rejected_on_append_and_branch() {
        let temp = TempWorkspace::new();
        let mut store = WorkspaceStore::open(temp.root()).unwrap();
        store.insert_project(&project("p1")).unwrap();
        store
            .insert_scenario(&scenario("root", "p1", None, 1))
            .unwrap();
        for index in 0..2 {
            let constraint_event = event(index, "p1", "constraint.confirmed");
            store
                .append_constraint_revision(
                    "p1",
                    "confirm",
                    &format!("c{index}"),
                    "{}",
                    &constraint_event,
                )
                .unwrap();
        }
        store
            .conn
            .execute(
                "DELETE FROM project_constraint_revisions WHERE project_id = 'p1' AND revision = 1;",
                [],
            )
            .unwrap();
        let before_events = store.latest_event_id().unwrap();
        let append_error = store
            .append_constraint_revision(
                "p1",
                "confirm",
                "c9",
                "{}",
                &event(0, "p1", "constraint.confirmed"),
            )
            .unwrap_err();
        assert!(matches!(append_error, StorageError::InvalidData(_)));
        let child = scenario("child", "p1", Some("root"), 2);
        let branch_event = event(0, "p1", "scenario.branched");
        let branch_error = store
            .insert_branch_at_constraint_revision(&child, &branch_event, None, Some(2))
            .unwrap_err();
        assert!(matches!(branch_error, StorageError::InvalidData(_)));
        assert!(store.get_scenario("child").unwrap().is_none());
        assert_eq!(store.latest_event_id().unwrap(), before_events);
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
