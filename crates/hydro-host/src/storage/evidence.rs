//! Phase 0D5: append-only project evidence event log and immutable per-run
//! evidence snapshots.
//!
//! Original document bytes are never persisted here: callers only provide the
//! BLAKE3 fingerprint inside the normalized evidence item. Every append carries
//! a revision number and a hash-chain link so truncated or edited rows are
//! rejected on read instead of silently changing historical views.

use super::{Result, RunRecord, StorageError, WorkspaceStore};
use hydro_domain::project_evidence::{ReviewFlag, blake3_hex};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use std::collections::HashSet;

const GENESIS_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";
const EVENT_SCHEMA: &str = "hydro-project-evidence-event-v1";
const SNAPSHOT_SCHEMA: &str = "hydro-project-evidence-run-snapshot-v1";

/// Idempotent schema for project evidence revisions and per-run snapshots.
pub(crate) const EVIDENCE_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS project_evidence_revisions (
    project_id TEXT NOT NULL REFERENCES projects(project_id) ON DELETE CASCADE,
    revision INTEGER NOT NULL CHECK(revision > 0),
    action TEXT NOT NULL CHECK(action IN ('import', 'confirm', 'reject')),
    evidence_id TEXT NOT NULL,
    request_json TEXT NOT NULL CHECK(json_valid(request_json)),
    fingerprint TEXT NOT NULL,
    flags_json TEXT NOT NULL CHECK(json_valid(flags_json)),
    created_at INTEGER NOT NULL,
    prev_hash TEXT NOT NULL,
    event_hash TEXT NOT NULL,
    PRIMARY KEY(project_id, revision)
);
CREATE INDEX IF NOT EXISTS idx_project_evidence_revisions_project
    ON project_evidence_revisions(project_id, revision);

CREATE TABLE IF NOT EXISTS project_evidence_heads (
    project_id TEXT PRIMARY KEY REFERENCES projects(project_id) ON DELETE CASCADE,
    revision INTEGER NOT NULL CHECK(revision >= 0),
    head_hash TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS project_evidence_run_snapshots (
    run_id TEXT PRIMARY KEY REFERENCES runs(run_id) ON DELETE CASCADE,
    project_id TEXT NOT NULL REFERENCES projects(project_id) ON DELETE CASCADE,
    revision INTEGER NOT NULL CHECK(revision >= 0),
    created_at INTEGER NOT NULL,
    snapshot_hash TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_project_evidence_run_snapshots_project
    ON project_evidence_run_snapshots(project_id, revision);
"#;

/// One append-only project evidence event row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceEventRecord {
    pub project_id: String,
    pub revision: u64,
    pub action: String,
    pub evidence_id: String,
    pub request_json: String,
    pub fingerprint: String,
    pub flags_json: String,
    pub created_at: i64,
    pub prev_hash: String,
    pub event_hash: String,
}

/// One frozen run evidence snapshot row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceRunSnapshotRecord {
    pub run_id: String,
    pub project_id: String,
    pub revision: u64,
    pub created_at: i64,
    pub snapshot_hash: String,
}

#[derive(Serialize)]
struct EventHashMaterial<'a> {
    schema: &'static str,
    project_id: &'a str,
    revision: u64,
    action: &'a str,
    evidence_id: &'a str,
    request_json: &'a str,
    fingerprint: &'a str,
    flags_json: &'a str,
    created_at: i64,
    prev_hash: &'a str,
}

#[derive(Serialize)]
struct SnapshotHashMaterial<'a> {
    schema: &'static str,
    project_id: &'a str,
    run_id: &'a str,
    revision: u64,
    created_at: i64,
}

fn compute_event_hash(material: &EventHashMaterial<'_>) -> Result<String> {
    let bytes = serde_json::to_vec(material).map_err(|error| {
        StorageError::InvalidData(format!("cannot hash evidence event: {error}"))
    })?;
    Ok(blake3_hex(&bytes))
}

fn compute_snapshot_hash(
    project_id: &str,
    run_id: &str,
    revision: u64,
    created_at: i64,
) -> Result<String> {
    let material = SnapshotHashMaterial {
        schema: SNAPSHOT_SCHEMA,
        project_id,
        run_id,
        revision,
        created_at,
    };
    let bytes = serde_json::to_vec(&material).map_err(|error| {
        StorageError::InvalidData(format!("cannot hash evidence run snapshot: {error}"))
    })?;
    Ok(blake3_hex(&bytes))
}

fn is_blake3_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn current_evidence_revision_in(tx: &Connection, project_id: &str) -> Result<u64> {
    let (count, max): (i64, Option<i64>) = tx.query_row(
        "SELECT COUNT(*), MAX(revision) FROM project_evidence_revisions WHERE project_id = ?1;",
        [project_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let max = max.unwrap_or(0);
    if count < 0 || max < 0 || count != max {
        return Err(StorageError::InvalidData(format!(
            "evidence revision history for {project_id} is not contiguous ({count} rows, max {max})"
        )));
    }
    let head: Option<(i64, String)> = tx
        .query_row(
            "SELECT revision, head_hash FROM project_evidence_heads WHERE project_id = ?1;",
            [project_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    match head {
        None => {
            if max != 0 {
                return Err(StorageError::InvalidData(format!(
                    "evidence head for {project_id} is missing while revisions exist"
                )));
            }
        }
        Some((head_revision, head_hash)) => {
            if head_revision != max {
                return Err(StorageError::InvalidData(format!(
                    "evidence head revision {head_revision} for {project_id} does not match history max {max}"
                )));
            }
            if max > 0 {
                let last_hash: Option<String> = tx
                    .query_row(
                        "SELECT event_hash FROM project_evidence_revisions
                         WHERE project_id = ?1 AND revision = ?2;",
                        params![project_id, max],
                        |row| row.get(0),
                    )
                    .optional()?;
                if last_hash.as_deref() != Some(head_hash.as_str()) {
                    return Err(StorageError::InvalidData(format!(
                        "evidence head hash for {project_id} does not match the last event"
                    )));
                }
            }
        }
    }
    u64::try_from(max).map_err(|_| {
        StorageError::InvalidData(format!(
            "evidence revision for {project_id} is out of range"
        ))
    })
}

impl WorkspaceStore {
    /// Lists project evidence events in ascending revision order. The stored
    /// hash chain and revision contiguity are verified before returning rows.
    pub fn list_evidence_events(
        &self,
        project_id: &str,
        up_to_revision: Option<u64>,
    ) -> Result<Vec<EvidenceEventRecord>> {
        let mut events = Vec::new();
        match up_to_revision {
            Some(target) => {
                let target = i64::try_from(target).map_err(|_| {
                    StorageError::InvalidData(format!(
                        "evidence revision {target} for {project_id} is out of range"
                    ))
                })?;
                let mut statement = self.conn.prepare(
                    "SELECT project_id, revision, action, evidence_id, request_json,
                            fingerprint, flags_json, created_at, prev_hash, event_hash
                     FROM project_evidence_revisions
                     WHERE project_id = ?1 AND revision <= ?2
                     ORDER BY revision ASC;",
                )?;
                let rows = statement.query_map(params![project_id, target], |row| {
                    Ok(EvidenceEventRecord {
                        project_id: row.get(0)?,
                        revision: row.get::<_, i64>(1)?.try_into().unwrap_or(0),
                        action: row.get(2)?,
                        evidence_id: row.get(3)?,
                        request_json: row.get(4)?,
                        fingerprint: row.get(5)?,
                        flags_json: row.get(6)?,
                        created_at: row.get(7)?,
                        prev_hash: row.get(8)?,
                        event_hash: row.get(9)?,
                    })
                })?;
                for row in rows {
                    events.push(row?);
                }
            }
            None => {
                let mut statement = self.conn.prepare(
                    "SELECT project_id, revision, action, evidence_id, request_json,
                            fingerprint, flags_json, created_at, prev_hash, event_hash
                     FROM project_evidence_revisions
                     WHERE project_id = ?1
                     ORDER BY revision ASC;",
                )?;
                let rows = statement.query_map([project_id], |row| {
                    Ok(EvidenceEventRecord {
                        project_id: row.get(0)?,
                        revision: row.get::<_, i64>(1)?.try_into().unwrap_or(0),
                        action: row.get(2)?,
                        evidence_id: row.get(3)?,
                        request_json: row.get(4)?,
                        fingerprint: row.get(5)?,
                        flags_json: row.get(6)?,
                        created_at: row.get(7)?,
                        prev_hash: row.get(8)?,
                        event_hash: row.get(9)?,
                    })
                })?;
                for row in rows {
                    events.push(row?);
                }
            }
        }

        let mut expected_revision = 1u64;
        let mut expected_prev = GENESIS_HASH.to_owned();
        for event in &events {
            if event.project_id != project_id {
                return Err(StorageError::InvalidData(
                    "evidence event project does not match requested project".to_owned(),
                ));
            }
            if event.revision != expected_revision {
                return Err(StorageError::InvalidData(format!(
                    "evidence revision history for {project_id} is not contiguous at revision {}",
                    event.revision
                )));
            }
            if !matches!(event.action.as_str(), "import" | "confirm" | "reject") {
                return Err(StorageError::InvalidData(format!(
                    "unknown evidence action {:?} at revision {}",
                    event.action, event.revision
                )));
            }
            if event.evidence_id.is_empty() || !is_blake3_hex(&event.fingerprint) {
                return Err(StorageError::InvalidData(format!(
                    "evidence event at revision {} has invalid identity or fingerprint",
                    event.revision
                )));
            }
            if event.prev_hash != expected_prev {
                return Err(StorageError::InvalidData(format!(
                    "evidence hash chain is broken at revision {}",
                    event.revision
                )));
            }
            let expected_hash = compute_event_hash(&EventHashMaterial {
                schema: EVENT_SCHEMA,
                project_id: &event.project_id,
                revision: event.revision,
                action: &event.action,
                evidence_id: &event.evidence_id,
                request_json: &event.request_json,
                fingerprint: &event.fingerprint,
                flags_json: &event.flags_json,
                created_at: event.created_at,
                prev_hash: &event.prev_hash,
            })?;
            if expected_hash != event.event_hash {
                return Err(StorageError::InvalidData(format!(
                    "evidence event hash mismatch at revision {}",
                    event.revision
                )));
            }
            expected_prev = event.event_hash.clone();
            expected_revision = expected_revision.checked_add(1).ok_or_else(|| {
                StorageError::InvalidData("evidence revision overflow".to_owned())
            })?;
        }

        let max = events.last().map(|event| event.revision).unwrap_or(0);
        let head: Option<(i64, String)> = self
            .conn
            .query_row(
                "SELECT revision, head_hash FROM project_evidence_heads WHERE project_id = ?1;",
                [project_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        match up_to_revision {
            None => {
                let Some((head_revision, head_hash)) = head else {
                    if max != 0 {
                        return Err(StorageError::InvalidData(format!(
                            "evidence head for {project_id} is missing while revisions exist"
                        )));
                    }
                    return Ok(events);
                };
                let head_revision = u64::try_from(head_revision).map_err(|_| {
                    StorageError::InvalidData(format!(
                        "evidence head revision for {project_id} is invalid"
                    ))
                })?;
                if head_revision != max {
                    return Err(StorageError::InvalidData(format!(
                        "evidence history for {project_id} is truncated: head is {head_revision}, rows end at {max}"
                    )));
                }
                if max > 0 {
                    let last_hash = events
                        .last()
                        .map(|event| event.event_hash.as_str())
                        .unwrap_or("");
                    if head_hash != last_hash {
                        return Err(StorageError::InvalidData(format!(
                            "evidence head hash for {project_id} does not match the last event"
                        )));
                    }
                }
            }
            Some(target) => {
                if max != target {
                    return Err(StorageError::InvalidData(format!(
                        "evidence revision {target} for {project_id} is missing or history is truncated (max {max})"
                    )));
                }
                if let Some((head_revision, head_hash)) = head {
                    let head_revision = u64::try_from(head_revision).map_err(|_| {
                        StorageError::InvalidData(format!(
                            "evidence head revision for {project_id} is invalid"
                        ))
                    })?;
                    if head_revision < target {
                        return Err(StorageError::InvalidData(format!(
                            "evidence head revision {head_revision} for {project_id} is behind requested revision {target}"
                        )));
                    }
                    if head_revision == target && target > 0 {
                        let last_hash = events
                            .last()
                            .map(|event| event.event_hash.as_str())
                            .unwrap_or("");
                        if head_hash != last_hash {
                            return Err(StorageError::InvalidData(format!(
                                "evidence head hash for {project_id} does not match revision {target}"
                            )));
                        }
                    }
                } else if target > 0 {
                    return Err(StorageError::InvalidData(format!(
                        "evidence head for {project_id} is missing while revisions exist"
                    )));
                }
            }
        }
        Ok(events)
    }

    /// Appends one evidence import/review event after optimistic revision and
    /// hash-chain checks inside an immediate SQLite transaction.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn append_evidence_event(
        &mut self,
        project_id: &str,
        expected_revision: u64,
        action: &str,
        evidence_id: &str,
        request_json: &str,
        fingerprint: &str,
        flags: &[ReviewFlag],
        created_at: i64,
    ) -> Result<u64> {
        if !matches!(action, "import" | "confirm" | "reject") {
            return Err(StorageError::InvalidData(format!(
                "unknown evidence action {action:?}"
            )));
        }
        if evidence_id.is_empty() || !is_blake3_hex(fingerprint) {
            return Err(StorageError::InvalidData(
                "evidence event requires an id and a valid BLAKE3 fingerprint".to_owned(),
            ));
        }
        let flags_json = serde_json::to_string(flags).map_err(|error| {
            StorageError::InvalidData(format!("cannot serialize evidence flags: {error}"))
        })?;
        if created_at <= 0 {
            return Err(StorageError::InvalidData(
                "evidence event requires a positive server timestamp".to_owned(),
            ));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let project_exists: i64 = tx.query_row(
            "SELECT COUNT(*) FROM projects WHERE project_id = ?1;",
            [project_id],
            |row| row.get(0),
        )?;
        if project_exists == 0 {
            return Err(StorageError::NotFound(format!("project {project_id}")));
        }
        let actual = current_evidence_revision_in(&tx, project_id)?;
        if actual != expected_revision {
            return Err(StorageError::EvidenceRevisionConflict {
                expected: expected_revision,
                actual,
            });
        }
        let prev_hash = if expected_revision == 0 {
            GENESIS_HASH.to_owned()
        } else {
            let revision_i64 = i64::try_from(expected_revision).map_err(|_| {
                StorageError::InvalidData("evidence revision is out of range".to_owned())
            })?;
            let hash: Option<String> = tx
                .query_row(
                    "SELECT event_hash FROM project_evidence_revisions
                     WHERE project_id = ?1 AND revision = ?2;",
                    params![project_id, revision_i64],
                    |row| row.get(0),
                )
                .optional()?;
            hash.ok_or_else(|| {
                StorageError::InvalidData(format!(
                    "evidence revision {expected_revision} for {project_id} is missing"
                ))
            })?
        };
        let revision = expected_revision
            .checked_add(1)
            .ok_or_else(|| StorageError::InvalidData("evidence revision overflow".to_owned()))?;
        let revision_i64 = i64::try_from(revision).map_err(|_| {
            StorageError::InvalidData("evidence revision is out of range".to_owned())
        })?;
        let event_hash = compute_event_hash(&EventHashMaterial {
            schema: EVENT_SCHEMA,
            project_id,
            revision,
            action,
            evidence_id,
            request_json,
            fingerprint,
            flags_json: &flags_json,
            created_at,
            prev_hash: &prev_hash,
        })?;
        tx.execute(
            "INSERT INTO project_evidence_revisions (
                project_id, revision, action, evidence_id, request_json,
                fingerprint, flags_json, created_at, prev_hash, event_hash
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10);",
            params![
                project_id,
                revision_i64,
                action,
                evidence_id,
                request_json,
                fingerprint,
                flags_json,
                created_at,
                prev_hash,
                event_hash,
            ],
        )?;
        tx.execute(
            "INSERT INTO project_evidence_heads (project_id, revision, head_hash)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(project_id) DO UPDATE SET
                 revision = excluded.revision,
                 head_hash = excluded.head_hash;",
            params![project_id, revision_i64, event_hash],
        )?;
        tx.commit()?;
        Ok(revision)
    }

    /// Resolves the frozen evidence revision for a run without holding any
    /// application cache. Cache-reused runs keep their cache source's old
    /// snapshot. `Ok(None)` means the run predates snapshots.
    pub fn evidence_snapshot_for_run(&self, project_id: &str, run_id: &str) -> Result<Option<u64>> {
        let run_row: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT r.cache_hit_source_run_id
                 FROM runs r
                 INNER JOIN scenarios s ON s.scenario_id = r.scenario_id
                 WHERE r.run_id = ?1 AND s.project_id = ?2;",
                params![run_id, project_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(mut source) = run_row else {
            return Err(StorageError::NotFound(format!(
                "run {run_id} in project {project_id}"
            )));
        };
        let mut current_run = run_id.to_owned();
        let mut visited = HashSet::new();
        visited.insert(current_run.clone());
        while let Some(source_run_id) = source {
            if !visited.insert(source_run_id.clone()) || visited.len() > 64 {
                return Err(StorageError::InvalidData(format!(
                    "cache source chain for run {run_id} is cyclic or too deep"
                )));
            }
            let next: Option<Option<String>> = self
                .conn
                .query_row(
                    "SELECT r.cache_hit_source_run_id
                     FROM runs r
                     INNER JOIN scenarios s ON s.scenario_id = r.scenario_id
                     WHERE r.run_id = ?1 AND s.project_id = ?2;",
                    params![source_run_id, project_id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(next_source) = next else {
                return Err(StorageError::InvalidData(format!(
                    "cache source run {source_run_id} does not belong to project {project_id}"
                )));
            };
            current_run = source_run_id;
            source = next_source;
        }

        let snapshot: Option<(String, i64, i64, String)> = self
            .conn
            .query_row(
                "SELECT project_id, revision, created_at, snapshot_hash
                 FROM project_evidence_run_snapshots
                 WHERE run_id = ?1;",
                [&current_run],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let Some((snapshot_project, revision_i64, created_at, snapshot_hash)) = snapshot else {
            return Ok(None);
        };
        if snapshot_project != project_id {
            return Err(StorageError::InvalidData(format!(
                "evidence snapshot for run {current_run} belongs to project {snapshot_project}, not {project_id}"
            )));
        }
        if revision_i64 < 0 {
            return Err(StorageError::InvalidData(format!(
                "evidence snapshot revision for run {current_run} is negative"
            )));
        }
        let revision = u64::try_from(revision_i64).map_err(|_| {
            StorageError::InvalidData(format!(
                "evidence snapshot revision for run {current_run} is out of range"
            ))
        })?;
        let expected_hash = compute_snapshot_hash(project_id, &current_run, revision, created_at)?;
        if expected_hash != snapshot_hash {
            return Err(StorageError::InvalidData(format!(
                "evidence snapshot hash mismatch for run {current_run}"
            )));
        }
        Ok(Some(revision))
    }

    /// Reads one run snapshot row for diagnostics/tests.
    pub fn evidence_run_snapshot(&self, run_id: &str) -> Result<Option<EvidenceRunSnapshotRecord>> {
        let snapshot: Option<(String, String, i64, i64, String)> = self
            .conn
            .query_row(
                "SELECT run_id, project_id, revision, created_at, snapshot_hash
                 FROM project_evidence_run_snapshots
                 WHERE run_id = ?1;",
                [run_id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .optional()?;
        let Some((run_id, project_id, revision_i64, created_at, snapshot_hash)) = snapshot else {
            return Ok(None);
        };
        if revision_i64 < 0 {
            return Err(StorageError::InvalidData(
                "evidence run snapshot revision is negative".to_owned(),
            ));
        }
        let revision = u64::try_from(revision_i64).map_err(|_| {
            StorageError::InvalidData("evidence run snapshot revision is out of range".to_owned())
        })?;
        let expected_hash = compute_snapshot_hash(&project_id, &run_id, revision, created_at)?;
        if expected_hash != snapshot_hash {
            return Err(StorageError::InvalidData(
                "evidence run snapshot hash mismatch".to_owned(),
            ));
        }
        Ok(Some(EvidenceRunSnapshotRecord {
            run_id,
            project_id,
            revision,
            created_at,
            snapshot_hash,
        }))
    }
}

/// Freezes the project's current evidence revision for a newly inserted run in
/// the caller's transaction. Corrupt evidence history aborts the run insert.
pub(crate) fn freeze_evidence_snapshot_for_run(tx: &Connection, run: &RunRecord) -> Result<()> {
    let project_id: Option<String> = tx
        .query_row(
            "SELECT project_id FROM scenarios WHERE scenario_id = ?1;",
            [&run.scenario_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(project_id) = project_id else {
        return Err(StorageError::NotFound(format!(
            "scenario {}",
            run.scenario_id
        )));
    };
    let revision = current_evidence_revision_in(tx, &project_id)?;
    let revision_i64 = i64::try_from(revision)
        .map_err(|_| StorageError::InvalidData("evidence revision is out of range".to_owned()))?;
    let created_at = run.started_at;
    let snapshot_hash = compute_snapshot_hash(&project_id, &run.run_id, revision, created_at)?;
    tx.execute(
        "INSERT INTO project_evidence_run_snapshots (
            run_id, project_id, revision, created_at, snapshot_hash
         ) VALUES (?1, ?2, ?3, ?4, ?5);",
        params![
            run.run_id,
            project_id,
            revision_i64,
            created_at,
            snapshot_hash,
        ],
    )?;
    Ok(())
}
