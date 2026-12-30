//! Three-level raw-output retention engine (R0 / R1 / R2).

use crate::storage::{self, EventRecord, RunRecord, StorageError, WorkspaceStore};
use hydro_domain::output_plan::RetentionPolicy;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[cfg(windows)]
use std::os::windows::fs::MetadataExt;

const RAW_OUTPUT_FILES: [&str; 2] = ["model.out", "model.rpt"];
const PRUNE_INTENT_EVENT: &str = "retention.prune_intent";
const PRUNE_INTENT_VERSION: u32 = 1;
const INTENT_EVENT_PAGE_SIZE: usize = 64;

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
}

struct PlannedGroup {
    dir: PathBuf,
    raw_bytes: u64,
    members: Vec<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PruneIntentMember {
    run_id: String,
    project_id: String,
    scenario_id: String,
    policy: String,
    trigger: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PruneIntent {
    version: u32,
    artifact_dir: String,
    pruned_at: i64,
    planned_raw_bytes: u64,
    members: Vec<PruneIntentMember>,
}

/// Summary of interrupted retention intents completed during recovery.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RetentionRecoveryReport {
    pub recovered_runs: Vec<String>,
    pub reclaimed_bytes: u64,
}

/// Enforces R0/R1/R2 raw-output retention for successful unpruned runs.
///
/// Only `model.out` and `model.rpt` are deleted; structured artifacts such as
/// `facts.json`, `manifest.json`, `evaluation.json`, `cost.json`, `results.idx`
/// and `results.bin` stay intact.
pub fn enforce_retention(
    store: &mut WorkspaceStore,
    config: &RetentionConfig,
) -> storage::Result<RetentionReport> {
    enforce_retention_with_active_runs(store, config, &[])
}

/// Same as [`enforce_retention`], additionally protecting any `run_id` currently
/// pinned by active chunk readers so in-flight playback is never disrupted.
///
/// Runs referencing the same trusted artifact directory are handled as one
/// group: R2 runs, active readers and non-candidate references protect the
/// whole group, while a group whose R1 members are all evictable by the window
/// or budget is cleaned once and every associated run is marked pruned.
pub fn enforce_retention_with_active_runs(
    store: &mut WorkspaceStore,
    config: &RetentionConfig,
    active_run_ids: &[String],
) -> storage::Result<RetentionReport> {
    let recovered = recover_interrupted_retention(store, active_run_ids)?;
    let mut report = RetentionReport::default();
    report.pruned_runs.extend(recovered.recovered_runs);
    report.reclaimed_bytes = report
        .reclaimed_bytes
        .saturating_add(recovered.reclaimed_bytes);
    let active: HashSet<&str> = active_run_ids.iter().map(String::as_str).collect();
    let mut protected_dirs: HashSet<PathBuf> = HashSet::new();
    for run_id in active_run_ids {
        if let Some(run) = store.get_run(run_id)?
            && let Some(stored) = run.artifact_dir.as_deref()
            && let Some(dir) = resolve_referenced_dir(store, stored)
        {
            protected_dirs.insert(dir);
        }
    }
    for stored in store.list_unpruned_non_success_artifact_dirs()? {
        if let Some(dir) = resolve_referenced_dir(store, &stored) {
            protected_dirs.insert(dir);
        }
    }

    let mut planned = Vec::new();
    let mut groups: Vec<PlannedGroup> = Vec::new();
    let mut group_by_dir: HashMap<PathBuf, usize> = HashMap::new();
    let mut dir_bytes: HashMap<PathBuf, u64> = HashMap::new();
    for (run, project_id) in store.list_prunable_success_runs()? {
        if active.contains(run.run_id.as_str()) {
            continue;
        }
        let policy = resolve_policy(&run);
        let artifact_dir = run.artifact_dir.clone().ok_or_else(|| {
            StorageError::InvalidData(format!("run {} has no artifact_dir", run.run_id))
        })?;
        let dir = validated_artifact_dir(store, &artifact_dir)?;
        let raw_bytes = match dir_bytes.get(&dir) {
            Some(&bytes) => bytes,
            None => {
                let bytes = raw_output_bytes(&dir)?;
                dir_bytes.insert(dir.clone(), bytes);
                bytes
            }
        };
        let index = planned.len();
        planned.push(PlannedRun {
            run,
            project_id,
            policy,
            artifact_dir,
        });
        if let Some(&group_index) = group_by_dir.get(&dir) {
            groups[group_index].members.push(index);
        } else {
            let group_index = groups.len();
            group_by_dir.insert(dir.clone(), group_index);
            groups.push(PlannedGroup {
                dir,
                raw_bytes,
                members: vec![index],
            });
        }
    }
    if planned.is_empty() {
        return Ok(report);
    }

    let pruned_at = unix_seconds();
    let mut per_scenario_seen: HashMap<String, usize> = HashMap::new();
    let mut member_trigger: Vec<Option<&'static str>> = vec![None; planned.len()];
    for (index, item) in planned.iter().enumerate() {
        match item.policy {
            RetentionPolicy::R0 => member_trigger[index] = Some("policy"),
            RetentionPolicy::R2 => {
                report.protected_r2_runs += 1;
            }
            RetentionPolicy::R1 => {
                let seen = per_scenario_seen
                    .entry(item.run.scenario_id.clone())
                    .or_insert(0);
                if *seen < config.r1_keep_per_scenario {
                    *seen += 1;
                } else {
                    member_trigger[index] = Some("window");
                }
            }
        }
    }

    let mut remaining_dirs: HashSet<PathBuf> = HashSet::new();
    let mut budget_groups: Vec<(usize, i64, String)> = Vec::new();
    for (group_index, group) in groups.iter().enumerate() {
        let has_r2 = group
            .members
            .iter()
            .any(|&index| planned[index].policy == RetentionPolicy::R2);
        if protected_dirs.contains(&group.dir) || has_r2 {
            add_remaining_dir(&mut report, &mut remaining_dirs, group);
            continue;
        }
        let all_evictable = group
            .members
            .iter()
            .all(|&index| member_trigger[index].is_some());
        if all_evictable {
            let triggers: Vec<&'static str> = group
                .members
                .iter()
                .map(|&index| member_trigger[index].expect("evictable member has trigger"))
                .collect();
            prune_group(store, &planned, group, &triggers, pruned_at, &mut report)?;
            continue;
        }
        add_remaining_dir(&mut report, &mut remaining_dirs, group);
        let oldest_kept = group
            .members
            .iter()
            .filter(|&&index| {
                planned[index].policy == RetentionPolicy::R1 && member_trigger[index].is_none()
            })
            .map(|&index| &planned[index].run)
            .min_by(|left, right| {
                left.started_at
                    .cmp(&right.started_at)
                    .then_with(|| left.run_id.cmp(&right.run_id))
            });
        if let Some(run) = oldest_kept {
            budget_groups.push((group_index, run.started_at, run.run_id.clone()));
        }
    }

    let mut remaining_r1_bytes = budget_groups
        .iter()
        .fold(0u64, |total, &(group_index, _, _)| {
            total.saturating_add(groups[group_index].raw_bytes)
        });
    budget_groups.sort_by(|left, right| left.1.cmp(&right.1).then_with(|| left.2.cmp(&right.2)));
    for (group_index, _, _) in budget_groups {
        if remaining_r1_bytes <= config.r1_max_raw_bytes {
            break;
        }
        let group = &groups[group_index];
        let triggers: Vec<&'static str> = group
            .members
            .iter()
            .map(|&index| member_trigger[index].unwrap_or("budget"))
            .collect();
        prune_group(store, &planned, group, &triggers, pruned_at, &mut report)?;
        remaining_r1_bytes = remaining_r1_bytes.saturating_sub(group.raw_bytes);
        if remaining_dirs.remove(&group.dir) {
            report.remaining_raw_bytes = report.remaining_raw_bytes.saturating_sub(group.raw_bytes);
        }
    }
    Ok(report)
}

fn add_remaining_dir(
    report: &mut RetentionReport,
    remaining_dirs: &mut HashSet<PathBuf>,
    group: &PlannedGroup,
) {
    if remaining_dirs.insert(group.dir.clone()) {
        report.remaining_raw_bytes = report.remaining_raw_bytes.saturating_add(group.raw_bytes);
    }
}

fn resolve_referenced_dir(store: &WorkspaceStore, stored: &str) -> Option<PathBuf> {
    let resolved = store.resolve_workspace_path(stored).ok()?;
    let runs_dir = store.runs_dir();
    (resolved != runs_dir && resolved.starts_with(runs_dir)).then_some(resolved)
}

fn prune_group(
    store: &mut WorkspaceStore,
    planned: &[PlannedRun],
    group: &PlannedGroup,
    triggers: &[&'static str],
    pruned_at: i64,
    report: &mut RetentionReport,
) -> storage::Result<()> {
    let dir = validated_artifact_dir(store, &planned[group.members[0]].artifact_dir)?;
    let planned_raw_bytes = raw_output_bytes(&dir)?;
    let intent = PruneIntent {
        version: PRUNE_INTENT_VERSION,
        artifact_dir: planned[group.members[0]].artifact_dir.clone(),
        pruned_at,
        planned_raw_bytes,
        members: group
            .members
            .iter()
            .enumerate()
            .map(|(position, &index)| {
                let item = &planned[index];
                PruneIntentMember {
                    run_id: item.run.run_id.clone(),
                    project_id: item.project_id.clone(),
                    scenario_id: item.run.scenario_id.clone(),
                    policy: policy_label(item.policy).to_owned(),
                    trigger: triggers[position].to_owned(),
                }
            })
            .collect(),
    };
    let intent_event = EventRecord {
        event_id: 0,
        project_id: planned[group.members[0]].project_id.clone(),
        scenario_id: None,
        run_id: None,
        event_type: PRUNE_INTENT_EVENT.to_owned(),
        payload_json: serde_json::to_string(&intent)
            .map_err(|error| StorageError::InvalidData(error.to_string()))?,
        created_at: pruned_at,
    };
    store.append_event(&intent_event)?;
    inject_fault("after_intent")?;
    let reclaimed = remove_raw_output_files(&dir)?;
    inject_fault("after_delete_before_ledger")?;
    let mut first_event = true;
    for (position, &index) in group.members.iter().enumerate() {
        let item = &planned[index];
        let event_reclaimed = if first_event { reclaimed } else { 0 };
        let was_first = first_event;
        first_event = false;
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
                "trigger": triggers[position],
                "reclaimed_bytes": event_reclaimed,
            })
            .to_string(),
            created_at: pruned_at,
        };
        store.mark_run_raw_output_pruned_with_event(&item.run.run_id, pruned_at, &event)?;
        report.pruned_runs.push(item.run.run_id.clone());
        if was_first {
            inject_fault("after_first_ledger")?;
        }
    }
    report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(reclaimed);
    Ok(())
}

/// Completes retention prune intents left pending by an interrupted process.
///
/// Intents are only acted on when the original group is still safe to prune:
/// the run records still point inside the runs directory, all members are
/// successful non-R2 runs, and no active reader, unpruned non-success run,
/// R2 run or unrelated success run shares the artifact directory.
pub(crate) fn recover_interrupted_retention(
    store: &mut WorkspaceStore,
    active_run_ids: &[String],
) -> storage::Result<RetentionRecoveryReport> {
    let mut report = RetentionRecoveryReport::default();
    let mut unpruned_success: HashSet<String> = store
        .list_prunable_success_runs()?
        .into_iter()
        .map(|(run, _project_id)| run.run_id)
        .collect();
    if unpruned_success.is_empty() {
        return Ok(report);
    }
    let mut cursor = 0i64;
    loop {
        let page =
            store.list_events_by_type_after(cursor, PRUNE_INTENT_EVENT, INTENT_EVENT_PAGE_SIZE)?;
        let Some(last) = page.last() else {
            break;
        };
        let last_event_id = last.event_id;
        let page_len = page.len();
        for event in page {
            let Ok(intent) = serde_json::from_str::<PruneIntent>(&event.payload_json) else {
                continue;
            };
            if intent.version != PRUNE_INTENT_VERSION {
                continue;
            }
            if !intent
                .members
                .iter()
                .any(|member| unpruned_success.contains(&member.run_id))
            {
                continue;
            }
            recover_prune_intent(
                store,
                active_run_ids,
                event.event_id,
                &intent,
                &mut unpruned_success,
                &mut report,
            )?;
        }
        cursor = last_event_id;
        if page_len < INTENT_EVENT_PAGE_SIZE {
            break;
        }
    }
    report.recovered_runs.sort();
    report.recovered_runs.dedup();
    Ok(report)
}

fn recover_prune_intent(
    store: &mut WorkspaceStore,
    active_run_ids: &[String],
    _intent_event_id: i64,
    intent: &PruneIntent,
    unpruned_success: &mut HashSet<String>,
    report: &mut RetentionRecoveryReport,
) -> storage::Result<()> {
    let Ok(dir) = validated_artifact_dir(store, &intent.artifact_dir) else {
        return Ok(());
    };
    let mut members = Vec::new();
    for member in &intent.members {
        if let Some(run) = store.get_run(&member.run_id)? {
            members.push((member, run));
        }
    }
    if members.is_empty() {
        return Ok(());
    }
    let mut pending = Vec::new();
    let mut any_audited = false;
    for (member, run) in members {
        let Some(stored) = run.artifact_dir.as_deref() else {
            return Ok(());
        };
        let Ok(member_dir) = validated_artifact_dir(store, stored) else {
            return Ok(());
        };
        if member_dir != dir {
            return Ok(());
        }
        if resolve_policy(&run) == RetentionPolicy::R2 {
            return Ok(());
        }
        if !run.status.eq_ignore_ascii_case("success") {
            return Ok(());
        }
        if let Some(pruned_at) = run.raw_output_pruned_at {
            if pruned_at == intent.pruned_at {
                any_audited = true;
            }
            continue;
        }
        pending.push((member, run));
    }
    if pending.is_empty() {
        return Ok(());
    }
    if recovery_dir_is_protected(store, active_run_ids, &dir, intent)? {
        return Ok(());
    }
    let reclaimed_now = remove_raw_output_files(&dir)?;
    inject_fault("recovery_after_delete_before_ledger")?;
    let mut first_event = !any_audited;
    for (member, run) in pending {
        let event_reclaimed = if first_event {
            intent.planned_raw_bytes
        } else {
            0
        };
        let was_first = first_event;
        first_event = false;
        let project_id = store
            .get_scenario(&run.scenario_id)?
            .map(|scenario| scenario.project_id)
            .unwrap_or_else(|| member.project_id.clone());
        let policy = resolve_policy(&run);
        let event = EventRecord {
            event_id: 0,
            project_id,
            scenario_id: Some(run.scenario_id.clone()),
            run_id: Some(run.run_id.clone()),
            event_type: "retention.pruned".to_owned(),
            payload_json: serde_json::json!({
                "run_id": run.run_id.as_str(),
                "scenario_id": run.scenario_id.as_str(),
                "policy": policy_label(policy),
                "trigger": member.trigger.as_str(),
                "reclaimed_bytes": event_reclaimed,
            })
            .to_string(),
            created_at: intent.pruned_at,
        };
        store.mark_run_raw_output_pruned_with_event(&run.run_id, intent.pruned_at, &event)?;
        unpruned_success.remove(&run.run_id);
        report.recovered_runs.push(run.run_id.clone());
        if was_first {
            inject_fault("recovery_after_first_ledger")?;
        }
    }
    report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(reclaimed_now);
    Ok(())
}

fn recovery_dir_is_protected(
    store: &WorkspaceStore,
    active_run_ids: &[String],
    dir: &Path,
    intent: &PruneIntent,
) -> storage::Result<bool> {
    for run_id in active_run_ids {
        if let Some(run) = store.get_run(run_id)?
            && let Some(stored) = run.artifact_dir.as_deref()
            && validated_artifact_dir(store, stored)
                .map(|other| other == dir)
                .unwrap_or(false)
        {
            return Ok(true);
        }
    }
    for stored in store.list_unpruned_non_success_artifact_dirs()? {
        if let Some(other) = resolve_referenced_dir(store, &stored)
            && other == dir
        {
            return Ok(true);
        }
    }
    let intent_members: HashSet<&str> = intent
        .members
        .iter()
        .map(|member| member.run_id.as_str())
        .collect();
    for (run, _project_id) in store.list_prunable_success_runs()? {
        let Some(stored) = run.artifact_dir.as_deref() else {
            continue;
        };
        let same_dir = validated_artifact_dir(store, stored)
            .map(|other| other == dir)
            .unwrap_or(false);
        if !same_dir {
            continue;
        }
        if resolve_policy(&run) == RetentionPolicy::R2 {
            return Ok(true);
        }
        if !intent_members.contains(run.run_id.as_str()) {
            return Ok(true);
        }
    }
    Ok(false)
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
                #[cfg(test)]
                inject_fault(&format!("after_remove:{name}"))?;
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
thread_local! {
    static ARMED_TEST_FAULT: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn arm_test_fault(point: &str) {
    ARMED_TEST_FAULT.with(|slot| *slot.borrow_mut() = Some(point.to_owned()));
}

#[cfg(test)]
pub(crate) fn clear_test_fault() {
    ARMED_TEST_FAULT.with(|slot| *slot.borrow_mut() = None);
}

fn inject_fault(point: &str) -> storage::Result<()> {
    #[cfg(test)]
    {
        let hit = ARMED_TEST_FAULT.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.as_deref() == Some(point) {
                *slot = None;
                true
            } else {
                false
            }
        });
        if hit {
            return Err(StorageError::Io(std::io::Error::other(format!(
                "injected retention fault at {point}"
            ))));
        }
    }
    #[cfg(not(test))]
    {
        let _ = point;
    }
    Ok(())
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

    #[allow(clippy::too_many_arguments)]
    fn insert_run_with_artifact(
        store: &WorkspaceStore,
        run_id: &str,
        scenario_id: &str,
        started_at: i64,
        retention_policy: Option<&str>,
        artifact_dir: &str,
        cache_hit_source_run_id: Option<&str>,
    ) {
        insert_run_with_artifact_status(
            store,
            run_id,
            scenario_id,
            RUN_STATUS_SUCCESS,
            started_at,
            retention_policy,
            artifact_dir,
            cache_hit_source_run_id,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_run_with_artifact_status(
        store: &WorkspaceStore,
        run_id: &str,
        scenario_id: &str,
        status: &str,
        started_at: i64,
        retention_policy: Option<&str>,
        artifact_dir: &str,
        cache_hit_source_run_id: Option<&str>,
    ) {
        store
            .insert_run(&RunRecord {
                run_id: run_id.to_owned(),
                scenario_id: scenario_id.to_owned(),
                simulation_key: None,
                status: status.to_owned(),
                engine_tag: None,
                output_plan_json: None,
                manifest_json: None,
                facts_path: None,
                artifact_dir: Some(artifact_dir.to_owned()),
                evaluation_json: None,
                cost_estimate_json: None,
                started_at,
                finished_at: Some(started_at + 1),
                error_message: None,
                pre_solve_key: None,
                evaluation_cache_key: None,
                retention_policy: retention_policy.map(str::to_owned),
                raw_output_pruned_at: None,
                cache_hit_source_run_id: cache_hit_source_run_id.map(str::to_owned),
            })
            .unwrap();
    }

    fn project_events(store: &WorkspaceStore, event_type: &str) -> Vec<EventRecord> {
        store
            .list_events_after_filtered(0, Some("p1"), 10_000)
            .unwrap()
            .into_iter()
            .filter(|event| event.event_type == event_type)
            .collect()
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

        let events = project_events(&store, "retention.pruned");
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

        let events = project_events(&store, "retention.pruned");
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
        let events = project_events(&store, "retention.pruned");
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

    #[test]
    fn shared_r1_group_with_kept_member_is_kept_and_bytes_count_once() {
        let temp = TempWorkspace::new();
        let mut store = WorkspaceStore::open(temp.root()).unwrap();
        seed(&store);
        let shared = store.runs_dir().join("shared-cache");
        fs::create_dir_all(&shared).unwrap();
        for (name, size) in [("model.out", 8), ("model.rpt", 12), ("facts.json", 4)] {
            fs::write(shared.join(name), vec![b'x'; size]).unwrap();
        }
        let artifact = store.to_workspace_relative(&shared).unwrap();
        insert_run_with_artifact(&store, "source", "s1", 100, Some("R1"), &artifact, None);
        insert_run_with_artifact(
            &store,
            "cached",
            "s1",
            200,
            Some("R1"),
            &artifact,
            Some("source"),
        );

        let config = RetentionConfig {
            r1_keep_per_scenario: 1,
            r1_max_raw_bytes: 1000,
        };
        let report = enforce_retention(&mut store, &config).unwrap();
        assert!(report.pruned_runs.is_empty());
        assert_eq!(report.protected_r2_runs, 0);
        assert_eq!(report.reclaimed_bytes, 0);
        assert_eq!(report.remaining_raw_bytes, 20);
        for name in ["model.out", "model.rpt", "facts.json"] {
            assert!(shared.join(name).is_file(), "{name} must survive");
        }
        for run_id in ["source", "cached"] {
            assert_eq!(
                store.get_run(run_id).unwrap().unwrap().raw_output_pruned_at,
                None
            );
        }
        assert_eq!(store.latest_event_id().unwrap(), 0);

        let repeated = enforce_retention(&mut store, &config).unwrap();
        assert_eq!(repeated, report);
        assert_eq!(store.latest_event_id().unwrap(), 0);
    }

    #[test]
    fn shared_r1_cache_group_is_pruned_once_when_budget_requires() {
        let temp = TempWorkspace::new();
        let mut store = WorkspaceStore::open(temp.root()).unwrap();
        seed(&store);
        let shared = store.runs_dir().join("shared-budget");
        fs::create_dir_all(&shared).unwrap();
        for (name, size) in [("model.out", 8), ("model.rpt", 12), ("facts.json", 4)] {
            fs::write(shared.join(name), vec![b'x'; size]).unwrap();
        }
        let artifact = store.to_workspace_relative(&shared).unwrap();
        insert_run_with_artifact(&store, "source", "s1", 100, Some("R1"), &artifact, None);
        insert_run_with_artifact(
            &store,
            "cached",
            "s1",
            200,
            Some("R1"),
            &artifact,
            Some("source"),
        );

        let config = RetentionConfig {
            r1_keep_per_scenario: 1,
            r1_max_raw_bytes: 15,
        };
        let report = enforce_retention(&mut store, &config).unwrap();
        assert_eq!(report.pruned_runs, vec!["cached", "source"]);
        assert_eq!(report.protected_r2_runs, 0);
        assert_eq!(report.reclaimed_bytes, 20);
        assert_eq!(report.remaining_raw_bytes, 0);
        assert!(!shared.join("model.out").exists());
        assert!(!shared.join("model.rpt").exists());
        assert!(shared.join("facts.json").is_file());
        for run_id in ["source", "cached"] {
            assert!(
                store
                    .get_run(run_id)
                    .unwrap()
                    .unwrap()
                    .raw_output_pruned_at
                    .is_some()
            );
        }
        let events = project_events(&store, "retention.pruned");
        assert_eq!(events.len(), 2);
        let mut triggers = Vec::new();
        let mut event_reclaimed = 0u64;
        for event in &events {
            let payload: serde_json::Value = serde_json::from_str(&event.payload_json).unwrap();
            assert_eq!(payload["policy"], "R1");
            triggers.push(payload["trigger"].as_str().unwrap().to_owned());
            event_reclaimed += payload["reclaimed_bytes"].as_u64().unwrap();
        }
        assert!(triggers.contains(&"window".to_owned()));
        assert!(triggers.contains(&"budget".to_owned()));
        assert_eq!(event_reclaimed, 20);
        let latest = store.latest_event_id().unwrap();

        let repeated = enforce_retention(&mut store, &config).unwrap();
        assert_eq!(repeated, RetentionReport::default());
        assert_eq!(store.latest_event_id().unwrap(), latest);
    }

    #[test]
    fn shared_r1_group_all_window_evictable_is_pruned_once_and_marks_all() {
        let temp = TempWorkspace::new();
        let mut store = WorkspaceStore::open(temp.root()).unwrap();
        seed(&store);
        let shared = store.runs_dir().join("shared-window");
        fs::create_dir_all(&shared).unwrap();
        fs::write(shared.join("model.out"), vec![b'x'; 9]).unwrap();
        fs::write(shared.join("model.rpt"), vec![b'x'; 6]).unwrap();
        let artifact = store.to_workspace_relative(&shared).unwrap();
        insert_run_with_artifact(&store, "old", "s1", 100, Some("R1"), &artifact, None);
        insert_run_with_artifact(&store, "mid", "s1", 200, Some("R1"), &artifact, None);
        insert_run_with_artifact(&store, "new", "s1", 300, Some("R1"), &artifact, None);

        let config = RetentionConfig {
            r1_keep_per_scenario: 0,
            r1_max_raw_bytes: 1000,
        };
        let report = enforce_retention(&mut store, &config).unwrap();
        assert_eq!(report.pruned_runs, vec!["new", "mid", "old"]);
        assert_eq!(report.protected_r2_runs, 0);
        assert_eq!(report.reclaimed_bytes, 15);
        assert_eq!(report.remaining_raw_bytes, 0);
        assert!(!shared.join("model.out").exists());
        assert!(!shared.join("model.rpt").exists());
        for run_id in ["old", "mid", "new"] {
            assert!(
                store
                    .get_run(run_id)
                    .unwrap()
                    .unwrap()
                    .raw_output_pruned_at
                    .is_some()
            );
        }
        let events = project_events(&store, "retention.pruned");
        assert_eq!(events.len(), 3);
        for event in &events {
            let payload: serde_json::Value = serde_json::from_str(&event.payload_json).unwrap();
            assert_eq!(payload["trigger"], "window");
        }
        let latest = store.latest_event_id().unwrap();
        let repeated = enforce_retention(&mut store, &config).unwrap();
        assert_eq!(repeated, RetentionReport::default());
        assert_eq!(store.latest_event_id().unwrap(), latest);
    }

    #[test]
    fn active_reader_protects_shared_artifact_group() {
        let temp = TempWorkspace::new();
        let mut store = WorkspaceStore::open(temp.root()).unwrap();
        seed(&store);
        let shared = store.runs_dir().join("shared-active");
        fs::create_dir_all(&shared).unwrap();
        fs::write(shared.join("model.out"), vec![b'x'; 11]).unwrap();
        fs::write(shared.join("model.rpt"), vec![b'x'; 4]).unwrap();
        let artifact = store.to_workspace_relative(&shared).unwrap();
        insert_run_with_artifact(&store, "source", "s1", 100, Some("R1"), &artifact, None);
        insert_run_with_artifact(
            &store,
            "cached",
            "s1",
            200,
            Some("R1"),
            &artifact,
            Some("source"),
        );

        let config = RetentionConfig {
            r1_keep_per_scenario: 0,
            r1_max_raw_bytes: 0,
        };
        let active = vec!["cached".to_owned()];
        let report = enforce_retention_with_active_runs(&mut store, &config, &active).unwrap();
        assert!(report.pruned_runs.is_empty());
        assert_eq!(report.reclaimed_bytes, 0);
        assert_eq!(report.remaining_raw_bytes, 15);
        assert!(shared.join("model.out").is_file());
        assert!(shared.join("model.rpt").is_file());
        for run_id in ["source", "cached"] {
            assert_eq!(
                store.get_run(run_id).unwrap().unwrap().raw_output_pruned_at,
                None
            );
        }
        assert_eq!(store.latest_event_id().unwrap(), 0);
        let repeated = enforce_retention_with_active_runs(&mut store, &config, &active).unwrap();
        assert_eq!(repeated, report);
        assert_eq!(store.latest_event_id().unwrap(), 0);

        let unpinned = enforce_retention(&mut store, &config).unwrap();
        assert_eq!(unpinned.pruned_runs, vec!["cached", "source"]);
        assert_eq!(unpinned.reclaimed_bytes, 15);
        assert!(!shared.join("model.out").exists());
    }

    #[test]
    fn non_candidate_non_terminal_reference_protects_shared_group() {
        use crate::storage::RUN_STATUS_RUNNING;
        let temp = TempWorkspace::new();
        let mut store = WorkspaceStore::open(temp.root()).unwrap();
        seed(&store);
        let shared = store.runs_dir().join("shared-running");
        fs::create_dir_all(&shared).unwrap();
        fs::write(shared.join("model.out"), vec![b'x'; 10]).unwrap();
        fs::write(shared.join("model.rpt"), vec![b'x'; 5]).unwrap();
        let artifact = store.to_workspace_relative(&shared).unwrap();
        insert_run_with_artifact(&store, "done", "s1", 100, Some("R1"), &artifact, None);
        insert_run_with_artifact_status(
            &store,
            "in-flight",
            "s2",
            RUN_STATUS_RUNNING,
            200,
            Some("R1"),
            &artifact,
            None,
        );

        let config = RetentionConfig {
            r1_keep_per_scenario: 0,
            r1_max_raw_bytes: 0,
        };
        let report = enforce_retention(&mut store, &config).unwrap();
        assert!(report.pruned_runs.is_empty());
        assert_eq!(report.reclaimed_bytes, 0);
        assert_eq!(report.remaining_raw_bytes, 15);
        assert!(shared.join("model.out").is_file());
        assert!(shared.join("model.rpt").is_file());
        assert_eq!(
            store.get_run("done").unwrap().unwrap().raw_output_pruned_at,
            None
        );
        assert_eq!(
            store
                .get_run("in-flight")
                .unwrap()
                .unwrap()
                .raw_output_pruned_at,
            None
        );
        assert_eq!(store.latest_event_id().unwrap(), 0);
        let repeated = enforce_retention(&mut store, &config).unwrap();
        assert_eq!(repeated, report);
        assert_eq!(store.latest_event_id().unwrap(), 0);
    }

    #[test]
    fn failed_and_cancelled_same_path_references_protect_group_and_pruned_history_does_not() {
        use crate::storage::RUN_STATUS_FAILED;
        let temp = TempWorkspace::new();
        let mut store = WorkspaceStore::open(temp.root()).unwrap();
        seed(&store);

        let failed_shared = store.runs_dir().join("shared-failed");
        fs::create_dir_all(&failed_shared).unwrap();
        fs::write(failed_shared.join("model.out"), vec![b'x'; 10]).unwrap();
        fs::write(failed_shared.join("model.rpt"), vec![b'x'; 5]).unwrap();
        let failed_artifact = store.to_workspace_relative(&failed_shared).unwrap();
        insert_run_with_artifact(
            &store,
            "failed-group-done",
            "s1",
            100,
            Some("R1"),
            &failed_artifact,
            None,
        );
        insert_run_with_artifact_status(
            &store,
            "failed-ref",
            "s2",
            RUN_STATUS_FAILED,
            200,
            Some("R1"),
            &failed_artifact,
            None,
        );

        let cancelled_shared = store.runs_dir().join("shared-cancelled");
        fs::create_dir_all(&cancelled_shared).unwrap();
        fs::write(cancelled_shared.join("model.out"), vec![b'x'; 7]).unwrap();
        let cancelled_artifact = store.to_workspace_relative(&cancelled_shared).unwrap();
        insert_run_with_artifact(
            &store,
            "cancelled-group-done",
            "s1",
            300,
            Some("R1"),
            &cancelled_artifact,
            None,
        );
        insert_run_with_artifact_status(
            &store,
            "cancelled-ref",
            "s2",
            "cancelled",
            350,
            Some("R1"),
            &cancelled_artifact,
            None,
        );

        let history_shared = store.runs_dir().join("shared-history");
        fs::create_dir_all(&history_shared).unwrap();
        fs::write(history_shared.join("model.out"), vec![b'x'; 9]).unwrap();
        fs::write(history_shared.join("facts.json"), vec![b'x'; 3]).unwrap();
        let history_artifact = store.to_workspace_relative(&history_shared).unwrap();
        insert_run_with_artifact(
            &store,
            "history-candidate",
            "s1",
            400,
            Some("R1"),
            &history_artifact,
            None,
        );
        store
            .insert_run(&RunRecord {
                run_id: "history-pruned".to_owned(),
                scenario_id: "s2".to_owned(),
                simulation_key: None,
                status: RUN_STATUS_FAILED.to_owned(),
                engine_tag: None,
                output_plan_json: None,
                manifest_json: None,
                facts_path: None,
                artifact_dir: Some(history_artifact.clone()),
                evaluation_json: None,
                cost_estimate_json: None,
                started_at: 450,
                finished_at: Some(451),
                error_message: None,
                pre_solve_key: None,
                evaluation_cache_key: None,
                retention_policy: Some("R1".to_owned()),
                raw_output_pruned_at: Some(123),
                cache_hit_source_run_id: None,
            })
            .unwrap();

        let protected = store.list_unpruned_non_success_artifact_dirs().unwrap();
        assert!(protected.contains(&failed_artifact));
        assert!(protected.contains(&cancelled_artifact));
        assert!(!protected.contains(&history_artifact));

        let config = RetentionConfig {
            r1_keep_per_scenario: 0,
            r1_max_raw_bytes: 0,
        };
        let report = enforce_retention(&mut store, &config).unwrap();
        assert_eq!(report.pruned_runs, vec!["history-candidate"]);
        assert_eq!(report.protected_r2_runs, 0);
        assert_eq!(report.reclaimed_bytes, 9);
        assert_eq!(report.remaining_raw_bytes, 22);
        assert!(failed_shared.join("model.out").is_file());
        assert!(failed_shared.join("model.rpt").is_file());
        assert!(cancelled_shared.join("model.out").is_file());
        assert!(!history_shared.join("model.out").exists());
        assert!(history_shared.join("facts.json").is_file());
        assert_eq!(
            store
                .get_run("failed-group-done")
                .unwrap()
                .unwrap()
                .raw_output_pruned_at,
            None
        );
        assert_eq!(
            store
                .get_run("cancelled-group-done")
                .unwrap()
                .unwrap()
                .raw_output_pruned_at,
            None
        );
        assert_eq!(
            store
                .get_run("failed-ref")
                .unwrap()
                .unwrap()
                .raw_output_pruned_at,
            None
        );
        assert_eq!(
            store
                .get_run("cancelled-ref")
                .unwrap()
                .unwrap()
                .raw_output_pruned_at,
            None
        );
        assert!(
            store
                .get_run("history-candidate")
                .unwrap()
                .unwrap()
                .raw_output_pruned_at
                .is_some()
        );
        assert_eq!(
            store
                .get_run("history-pruned")
                .unwrap()
                .unwrap()
                .raw_output_pruned_at,
            Some(123)
        );
        let events = project_events(&store, "retention.pruned");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].run_id.as_deref(), Some("history-candidate"));
        let latest = store.latest_event_id().unwrap();

        let repeated = enforce_retention(&mut store, &config).unwrap();
        assert!(repeated.pruned_runs.is_empty());
        assert_eq!(repeated.reclaimed_bytes, 0);
        assert_eq!(repeated.remaining_raw_bytes, 22);
        assert_eq!(store.latest_event_id().unwrap(), latest);
        assert!(failed_shared.join("model.out").is_file());
        assert!(cancelled_shared.join("model.out").is_file());
    }

    #[test]
    fn shared_missing_and_partial_outputs_prune_once_and_mark_all() {
        let temp = TempWorkspace::new();
        let mut store = WorkspaceStore::open(temp.root()).unwrap();
        seed(&store);
        let partial = store.runs_dir().join("shared-partial");
        fs::create_dir_all(&partial).unwrap();
        fs::write(partial.join("model.rpt"), vec![b'x'; 7]).unwrap();
        fs::write(partial.join("facts.json"), vec![b'x'; 3]).unwrap();
        fs::write(partial.join("manifest.json"), vec![b'x'; 2]).unwrap();
        let partial_artifact = store.to_workspace_relative(&partial).unwrap();
        insert_run_with_artifact(
            &store,
            "partial-a",
            "s1",
            100,
            Some("R0"),
            &partial_artifact,
            None,
        );
        insert_run_with_artifact(
            &store,
            "partial-b",
            "s1",
            110,
            Some("R0"),
            &partial_artifact,
            None,
        );
        insert_run_with_artifact(
            &store,
            "missing-a",
            "s1",
            120,
            Some("R0"),
            "runs/shared-missing",
            None,
        );
        insert_run_with_artifact(
            &store,
            "missing-b",
            "s1",
            130,
            Some("R0"),
            "runs/shared-missing",
            None,
        );

        let report = enforce_retention(&mut store, &RetentionConfig::default()).unwrap();
        assert_eq!(
            report.pruned_runs,
            vec!["missing-b", "missing-a", "partial-b", "partial-a"]
        );
        assert_eq!(report.reclaimed_bytes, 7);
        assert_eq!(report.remaining_raw_bytes, 0);
        assert!(!partial.join("model.rpt").exists());
        for (name, size) in [("facts.json", 3), ("manifest.json", 2)] {
            let path = partial.join(name);
            assert!(path.is_file(), "{name} must be preserved");
            assert_eq!(fs::read(path).unwrap().len(), size);
        }
        for run_id in ["partial-a", "partial-b", "missing-a", "missing-b"] {
            assert!(
                store
                    .get_run(run_id)
                    .unwrap()
                    .unwrap()
                    .raw_output_pruned_at
                    .is_some()
            );
        }
        let events = project_events(&store, "retention.pruned");
        assert_eq!(events.len(), 4);
        let latest = store.latest_event_id().unwrap();
        let repeated = enforce_retention(&mut store, &RetentionConfig::default()).unwrap();
        assert_eq!(repeated, RetentionReport::default());
        assert_eq!(store.latest_event_id().unwrap(), latest);
    }

    #[test]
    fn shared_r2_artifact_directory_stays_protected() {
        let temp = TempWorkspace::new();
        let mut store = WorkspaceStore::open(temp.root()).unwrap();
        seed(&store);
        let shared = store.runs_dir().join("shared-r2");
        fs::create_dir_all(&shared).unwrap();
        fs::write(shared.join("model.out"), vec![b'x'; 9]).unwrap();
        fs::write(shared.join("model.rpt"), vec![b'x'; 6]).unwrap();
        let artifact = store.to_workspace_relative(&shared).unwrap();
        insert_run_with_artifact(&store, "r2", "s1", 100, Some("R2"), &artifact, None);
        insert_run_with_artifact(&store, "r1", "s1", 200, Some("R1"), &artifact, None);

        let config = RetentionConfig {
            r1_keep_per_scenario: 0,
            r1_max_raw_bytes: 0,
        };
        let report = enforce_retention(&mut store, &config).unwrap();
        assert!(report.pruned_runs.is_empty());
        assert_eq!(report.protected_r2_runs, 1);
        assert_eq!(report.reclaimed_bytes, 0);
        assert_eq!(report.remaining_raw_bytes, 15);
        assert!(shared.join("model.out").is_file());
        assert!(shared.join("model.rpt").is_file());
        assert_eq!(
            store.get_run("r2").unwrap().unwrap().raw_output_pruned_at,
            None
        );
        assert_eq!(
            store.get_run("r1").unwrap().unwrap().raw_output_pruned_at,
            None
        );
        assert_eq!(store.latest_event_id().unwrap(), 0);
    }

    #[test]
    fn missing_and_partial_raw_outputs_mark_once_and_keep_structured_files() {
        let temp = TempWorkspace::new();
        let mut store = WorkspaceStore::open(temp.root()).unwrap();
        seed(&store);
        let partial = add_run(
            &store,
            "partial-r0",
            "s1",
            100,
            Some("R0"),
            None,
            &[("model.rpt", 7), ("facts.json", 3), ("manifest.json", 2)],
        );
        insert_run_with_artifact(
            &store,
            "missing-r0",
            "s1",
            110,
            Some("R0"),
            "runs/missing-r0",
            None,
        );

        let report = enforce_retention(&mut store, &RetentionConfig::default()).unwrap();
        assert_eq!(report.pruned_runs, vec!["missing-r0", "partial-r0"]);
        assert_eq!(report.protected_r2_runs, 0);
        assert_eq!(report.reclaimed_bytes, 7);
        assert_eq!(report.remaining_raw_bytes, 0);
        assert!(!partial.join("model.rpt").exists());
        for (name, size) in [("facts.json", 3), ("manifest.json", 2)] {
            let path = partial.join(name);
            assert!(path.is_file(), "{name} must be preserved");
            assert_eq!(fs::read(path).unwrap().len(), size);
        }
        for run_id in ["partial-r0", "missing-r0"] {
            let run = store.get_run(run_id).unwrap().unwrap();
            assert!(run.raw_output_pruned_at.is_some());
        }
        let events = project_events(&store, "retention.pruned");
        assert_eq!(events.len(), 2);
        let first = store.get_run("partial-r0").unwrap().unwrap();
        assert_eq!(
            first.raw_output_pruned_at,
            Some(events.iter().map(|e| e.created_at).min().unwrap())
        );
        let latest = store.latest_event_id().unwrap();

        let repeated = enforce_retention(&mut store, &RetentionConfig::default()).unwrap();
        assert_eq!(repeated, RetentionReport::default());
        assert_eq!(store.latest_event_id().unwrap(), latest);
        assert_eq!(project_events(&store, "retention.pruned").len(), 2);
    }

    fn seed_shared_r1_crash_group(temp: &TempWorkspace) -> (WorkspaceStore, PathBuf, String) {
        let store = WorkspaceStore::open(temp.root()).unwrap();
        seed(&store);
        let shared = store.runs_dir().join("shared-crash");
        fs::create_dir_all(&shared).unwrap();
        for (name, size) in [("model.out", 8), ("model.rpt", 12), ("facts.json", 4)] {
            fs::write(shared.join(name), vec![b'x'; size]).unwrap();
        }
        let artifact = store.to_workspace_relative(&shared).unwrap();
        insert_run_with_artifact(&store, "source", "s1", 100, Some("R1"), &artifact, None);
        insert_run_with_artifact(
            &store,
            "cached",
            "s1",
            200,
            Some("R1"),
            &artifact,
            Some("source"),
        );
        (store, shared, artifact)
    }

    fn crash_shared_r1_group(store: &mut WorkspaceStore, point: &str) {
        let config = RetentionConfig {
            r1_keep_per_scenario: 1,
            r1_max_raw_bytes: 15,
        };
        arm_test_fault(point);
        let result = enforce_retention(store, &config);
        clear_test_fault();
        assert!(result.is_err(), "fault at {point} must interrupt prune");
    }

    #[test]
    fn interrupted_shared_r1_intent_recovers_before_delete() {
        let temp = TempWorkspace::new();
        let (mut store, shared, _artifact) = seed_shared_r1_crash_group(&temp);
        crash_shared_r1_group(&mut store, "after_intent");
        assert_eq!(project_events(&store, "retention.prune_intent").len(), 1);
        assert_eq!(project_events(&store, "retention.pruned").len(), 0);
        assert!(shared.join("model.out").is_file());
        assert!(shared.join("model.rpt").is_file());
        for run_id in ["source", "cached"] {
            assert!(
                store
                    .get_run(run_id)
                    .unwrap()
                    .unwrap()
                    .raw_output_pruned_at
                    .is_none()
            );
        }

        let report = crate::recovery::recover_workspace(&mut store).unwrap();
        assert_eq!(report.recovered_retention_runs, vec!["cached", "source"]);
        assert_eq!(report.reclaimed_bytes, 20);
        assert!(!shared.join("model.out").exists());
        assert!(!shared.join("model.rpt").exists());
        assert!(shared.join("facts.json").is_file());
        let events = project_events(&store, "retention.pruned");
        assert_eq!(events.len(), 2);
        let mut reclaimed = 0u64;
        let mut triggers = Vec::new();
        for event in &events {
            let payload: serde_json::Value = serde_json::from_str(&event.payload_json).unwrap();
            reclaimed += payload["reclaimed_bytes"].as_u64().unwrap();
            triggers.push(payload["trigger"].as_str().unwrap().to_owned());
            let run = store
                .get_run(event.run_id.as_deref().unwrap())
                .unwrap()
                .unwrap();
            assert_eq!(run.raw_output_pruned_at, Some(event.created_at));
        }
        assert_eq!(reclaimed, 20);
        assert!(triggers.contains(&"window".to_owned()));
        assert!(triggers.contains(&"budget".to_owned()));

        let latest = store.latest_event_id().unwrap();
        let repeated = crate::recovery::recover_workspace(&mut store).unwrap();
        assert!(repeated.recovered_retention_runs.is_empty());
        assert_eq!(repeated.reclaimed_bytes, 0);
        assert_eq!(store.latest_event_id().unwrap(), latest);
    }

    #[test]
    fn interrupted_shared_r1_partial_delete_is_completed_idempotently() {
        let temp = TempWorkspace::new();
        let (mut store, shared, _artifact) = seed_shared_r1_crash_group(&temp);
        crash_shared_r1_group(&mut store, "after_remove:model.out");
        assert!(!shared.join("model.out").exists());
        assert!(shared.join("model.rpt").is_file());
        assert_eq!(project_events(&store, "retention.pruned").len(), 0);

        let report = crate::recovery::recover_workspace(&mut store).unwrap();
        assert_eq!(report.recovered_retention_runs, vec!["cached", "source"]);
        assert_eq!(report.reclaimed_bytes, 12);
        assert!(!shared.join("model.rpt").exists());
        assert!(shared.join("facts.json").is_file());
        let events = project_events(&store, "retention.pruned");
        assert_eq!(events.len(), 2);
        let reclaimed: u64 = events
            .iter()
            .map(|event| {
                serde_json::from_str::<serde_json::Value>(&event.payload_json).unwrap()
                    ["reclaimed_bytes"]
                    .as_u64()
                    .unwrap()
            })
            .sum();
        assert_eq!(reclaimed, 20);
        for run_id in ["source", "cached"] {
            assert!(
                store
                    .get_run(run_id)
                    .unwrap()
                    .unwrap()
                    .raw_output_pruned_at
                    .is_some()
            );
        }
        let latest = store.latest_event_id().unwrap();
        let repeated = crate::recovery::recover_workspace(&mut store).unwrap();
        assert!(repeated.recovered_retention_runs.is_empty());
        assert_eq!(store.latest_event_id().unwrap(), latest);
        assert_eq!(project_events(&store, "retention.pruned").len(), 2);
    }

    #[test]
    fn interrupted_shared_r1_after_delete_before_ledger_records_once() {
        let temp = TempWorkspace::new();
        let (mut store, shared, _artifact) = seed_shared_r1_crash_group(&temp);
        crash_shared_r1_group(&mut store, "after_delete_before_ledger");
        assert!(!shared.join("model.out").exists());
        assert!(!shared.join("model.rpt").exists());
        assert_eq!(project_events(&store, "retention.pruned").len(), 0);

        let report = crate::recovery::recover_workspace(&mut store).unwrap();
        assert_eq!(report.recovered_retention_runs, vec!["cached", "source"]);
        assert_eq!(report.reclaimed_bytes, 0);
        let events = project_events(&store, "retention.pruned");
        assert_eq!(events.len(), 2);
        let reclaimed: u64 = events
            .iter()
            .map(|event| {
                serde_json::from_str::<serde_json::Value>(&event.payload_json).unwrap()
                    ["reclaimed_bytes"]
                    .as_u64()
                    .unwrap()
            })
            .sum();
        assert_eq!(reclaimed, 20);
        for run_id in ["source", "cached"] {
            assert!(
                store
                    .get_run(run_id)
                    .unwrap()
                    .unwrap()
                    .raw_output_pruned_at
                    .is_some()
            );
        }
        let latest = store.latest_event_id().unwrap();
        let repeated = crate::recovery::recover_workspace(&mut store).unwrap();
        assert!(repeated.recovered_retention_runs.is_empty());
        assert_eq!(store.latest_event_id().unwrap(), latest);
        assert_eq!(project_events(&store, "retention.pruned").len(), 2);
    }

    #[test]
    fn interrupted_shared_r1_partial_ledger_skips_already_pruned_run() {
        let temp = TempWorkspace::new();
        let (mut store, shared, _artifact) = seed_shared_r1_crash_group(&temp);
        crash_shared_r1_group(&mut store, "after_first_ledger");
        assert!(!shared.join("model.out").exists());
        assert!(!shared.join("model.rpt").exists());
        let first_events = project_events(&store, "retention.pruned");
        assert_eq!(first_events.len(), 1);
        let first_run_id = first_events[0].run_id.clone().unwrap();
        let first_payload: serde_json::Value =
            serde_json::from_str(&first_events[0].payload_json).unwrap();
        assert_eq!(first_payload["reclaimed_bytes"], 20);

        let report = crate::recovery::recover_workspace(&mut store).unwrap();
        let remaining = if first_run_id == "cached" {
            "source"
        } else {
            "cached"
        };
        assert_eq!(report.recovered_retention_runs, vec![remaining]);
        let events = project_events(&store, "retention.pruned");
        assert_eq!(events.len(), 2);
        let mut seen = HashSet::new();
        for event in &events {
            let run_id = event.run_id.clone().unwrap();
            assert!(seen.insert(run_id), "duplicate audit event");
        }
        let recovered_event = events
            .iter()
            .find(|event| event.run_id.as_deref() == Some(remaining))
            .unwrap();
        let payload: serde_json::Value =
            serde_json::from_str(&recovered_event.payload_json).unwrap();
        assert_eq!(payload["reclaimed_bytes"], 0);
        let latest = store.latest_event_id().unwrap();
        let repeated = crate::recovery::recover_workspace(&mut store).unwrap();
        assert!(repeated.recovered_retention_runs.is_empty());
        assert_eq!(store.latest_event_id().unwrap(), latest);
    }

    #[test]
    fn interrupted_shared_r1_recovery_itself_is_resumable_without_duplicate_audit() {
        let temp = TempWorkspace::new();
        let (mut store, shared, _artifact) = seed_shared_r1_crash_group(&temp);
        crash_shared_r1_group(&mut store, "after_delete_before_ledger");
        arm_test_fault("recovery_after_first_ledger");
        let interrupted = crate::recovery::recover_workspace(&mut store);
        clear_test_fault();
        assert!(interrupted.is_err());
        assert_eq!(project_events(&store, "retention.pruned").len(), 1);
        assert!(!shared.join("model.out").exists());

        let report = crate::recovery::recover_workspace(&mut store).unwrap();
        assert_eq!(report.recovered_retention_runs.len(), 1);
        let events = project_events(&store, "retention.pruned");
        assert_eq!(events.len(), 2);
        let mut seen = HashSet::new();
        for event in &events {
            assert!(seen.insert(event.run_id.clone().unwrap()));
        }
        let recovered_payload: serde_json::Value = serde_json::from_str(
            &events
                .iter()
                .find(|event| {
                    serde_json::from_str::<serde_json::Value>(&event.payload_json).unwrap()
                        ["reclaimed_bytes"]
                        == 0
                })
                .unwrap()
                .payload_json,
        )
        .unwrap();
        assert_eq!(recovered_payload["reclaimed_bytes"], 0);
        let latest = store.latest_event_id().unwrap();
        let repeated = crate::recovery::recover_workspace(&mut store).unwrap();
        assert!(repeated.recovered_retention_runs.is_empty());
        assert_eq!(store.latest_event_id().unwrap(), latest);
    }

    #[test]
    fn interrupted_shared_r1_protects_active_reader_until_unpinned() {
        let temp = TempWorkspace::new();
        let (mut store, shared, _artifact) = seed_shared_r1_crash_group(&temp);
        crash_shared_r1_group(&mut store, "after_intent");
        let active = vec!["cached".to_owned()];
        let protected =
            crate::recovery::recover_workspace_with_active_runs(&mut store, &active).unwrap();
        assert!(protected.recovered_retention_runs.is_empty());
        assert!(shared.join("model.out").is_file());
        assert!(shared.join("model.rpt").is_file());
        assert_eq!(project_events(&store, "retention.pruned").len(), 0);

        let report = crate::recovery::recover_workspace(&mut store).unwrap();
        assert_eq!(report.recovered_retention_runs, vec!["cached", "source"]);
        assert!(!shared.join("model.out").exists());
    }

    #[test]
    fn interrupted_shared_r1_protects_r2_reference() {
        let temp = TempWorkspace::new();
        let (mut store, shared, artifact) = seed_shared_r1_crash_group(&temp);
        crash_shared_r1_group(&mut store, "after_intent");
        insert_run_with_artifact(&store, "r2-new", "s2", 300, Some("R2"), &artifact, None);
        let report = crate::recovery::recover_workspace(&mut store).unwrap();
        assert!(report.recovered_retention_runs.is_empty());
        assert!(shared.join("model.out").is_file());
        assert!(shared.join("model.rpt").is_file());
        assert_eq!(project_events(&store, "retention.pruned").len(), 0);
        for run_id in ["source", "cached", "r2-new"] {
            assert!(
                store
                    .get_run(run_id)
                    .unwrap()
                    .unwrap()
                    .raw_output_pruned_at
                    .is_none()
            );
        }
        let repeated = crate::recovery::recover_workspace(&mut store).unwrap();
        assert!(repeated.recovered_retention_runs.is_empty());
        assert!(shared.join("model.out").is_file());
    }

    #[test]
    fn interrupted_shared_r1_protects_unpruned_non_success_reference() {
        use crate::storage::RUN_STATUS_FAILED;
        let temp = TempWorkspace::new();
        let (mut store, shared, artifact) = seed_shared_r1_crash_group(&temp);
        crash_shared_r1_group(&mut store, "after_intent");
        insert_run_with_artifact_status(
            &store,
            "failed-new",
            "s2",
            RUN_STATUS_FAILED,
            300,
            Some("R1"),
            &artifact,
            None,
        );
        let report = crate::recovery::recover_workspace(&mut store).unwrap();
        assert!(report.recovered_retention_runs.is_empty());
        assert!(shared.join("model.out").is_file());
        assert!(shared.join("model.rpt").is_file());
        assert_eq!(project_events(&store, "retention.pruned").len(), 0);
        for run_id in ["source", "cached", "failed-new"] {
            assert!(
                store
                    .get_run(run_id)
                    .unwrap()
                    .unwrap()
                    .raw_output_pruned_at
                    .is_none()
            );
        }
    }

    #[test]
    fn interrupted_intent_outside_runs_dir_is_rejected_without_deleting() {
        let temp = TempWorkspace::new();
        let workspace = temp.root().join("workspace");
        let outside = temp.root().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("model.out"), b"must-survive").unwrap();
        let mut store = WorkspaceStore::open(&workspace).unwrap();
        seed(&store);
        let outside_text = outside.to_string_lossy().into_owned();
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
                artifact_dir: Some(outside_text.clone()),
                evaluation_json: None,
                cost_estimate_json: None,
                started_at: 100,
                finished_at: Some(101),
                error_message: None,
                pre_solve_key: None,
                evaluation_cache_key: None,
                retention_policy: Some("R1".to_owned()),
                raw_output_pruned_at: None,
                cache_hit_source_run_id: None,
            })
            .unwrap();
        let intent = PruneIntent {
            version: PRUNE_INTENT_VERSION,
            artifact_dir: outside_text,
            pruned_at: 500,
            planned_raw_bytes: 12,
            members: vec![PruneIntentMember {
                run_id: "escape".to_owned(),
                project_id: "p1".to_owned(),
                scenario_id: "s1".to_owned(),
                policy: "R1".to_owned(),
                trigger: "window".to_owned(),
            }],
        };
        store
            .append_event(&EventRecord {
                event_id: 0,
                project_id: "p1".to_owned(),
                scenario_id: None,
                run_id: None,
                event_type: PRUNE_INTENT_EVENT.to_owned(),
                payload_json: serde_json::to_string(&intent).unwrap(),
                created_at: 500,
            })
            .unwrap();

        let report = crate::recovery::recover_workspace(&mut store).unwrap();
        assert!(report.recovered_retention_runs.is_empty());
        assert!(outside.join("model.out").is_file());
        assert_eq!(
            store
                .get_run("escape")
                .unwrap()
                .unwrap()
                .raw_output_pruned_at,
            None
        );
        assert_eq!(project_events(&store, "retention.pruned").len(), 0);
    }

    #[test]
    fn recovery_paginates_prune_intents_across_unrelated_events_and_is_repeatable() {
        let temp = TempWorkspace::new();
        let (mut store, shared, _artifact) = seed_shared_r1_crash_group(&temp);
        for index in 0..70 {
            store
                .append_event(&EventRecord {
                    event_id: 0,
                    project_id: "p1".to_owned(),
                    scenario_id: None,
                    run_id: None,
                    event_type: "unrelated.audit".to_owned(),
                    payload_json: serde_json::json!({"index": index}).to_string(),
                    created_at: 1_000 + index,
                })
                .unwrap();
            let ledgered = PruneIntent {
                version: PRUNE_INTENT_VERSION,
                artifact_dir: format!("runs/already-ledgered-{index}"),
                pruned_at: 2_000 + index,
                planned_raw_bytes: 1,
                members: vec![PruneIntentMember {
                    run_id: format!("ledgered-{index}"),
                    project_id: "p1".to_owned(),
                    scenario_id: "s1".to_owned(),
                    policy: "R1".to_owned(),
                    trigger: "window".to_owned(),
                }],
            };
            store
                .append_event(&EventRecord {
                    event_id: 0,
                    project_id: "p1".to_owned(),
                    scenario_id: None,
                    run_id: None,
                    event_type: PRUNE_INTENT_EVENT.to_owned(),
                    payload_json: serde_json::to_string(&ledgered).unwrap(),
                    created_at: 2_000 + index,
                })
                .unwrap();
        }
        crash_shared_r1_group(&mut store, "after_intent");
        assert!(
            store
                .list_events_by_type_after(0, PRUNE_INTENT_EVENT, 100)
                .unwrap()
                .len()
                > INTENT_EVENT_PAGE_SIZE
        );

        let report = crate::recovery::recover_workspace(&mut store).unwrap();
        assert_eq!(report.recovered_retention_runs, vec!["cached", "source"]);
        assert_eq!(report.reclaimed_bytes, 20);
        assert!(!shared.join("model.out").exists());
        assert!(!shared.join("model.rpt").exists());
        assert_eq!(project_events(&store, "retention.pruned").len(), 2);

        let latest = store.latest_event_id().unwrap();
        let repeated = crate::recovery::recover_workspace(&mut store).unwrap();
        assert!(repeated.recovered_retention_runs.is_empty());
        assert_eq!(repeated.reclaimed_bytes, 0);
        assert_eq!(store.latest_event_id().unwrap(), latest);
        assert_eq!(project_events(&store, "retention.pruned").len(), 2);
    }

    #[test]
    fn recovery_does_not_mistake_ordinary_missing_raw_files_for_interrupted_prune() {
        let temp = TempWorkspace::new();
        let mut store = WorkspaceStore::open(temp.root()).unwrap();
        seed(&store);
        let dir = store.runs_dir().join("ordinary-missing");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("facts.json"), b"facts").unwrap();
        let artifact = store.to_workspace_relative(&dir).unwrap();
        insert_run_with_artifact(&store, "ordinary", "s1", 100, Some("R1"), &artifact, None);

        let report = crate::recovery::recover_workspace(&mut store).unwrap();
        assert!(report.recovered_retention_runs.is_empty());
        assert_eq!(project_events(&store, "retention.pruned").len(), 0);
        assert_eq!(project_events(&store, "retention.prune_intent").len(), 0);
        assert_eq!(
            store
                .get_run("ordinary")
                .unwrap()
                .unwrap()
                .raw_output_pruned_at,
            None
        );
        assert!(dir.join("facts.json").is_file());
    }
}
