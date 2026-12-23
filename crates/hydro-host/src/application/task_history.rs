//! Read-only reconstruction after a restart or eviction from the live job map.
//! Never infer a task's run from scenario order, time, or a cache source.
use super::{RUN_STATUS_FAILED, RUN_STATUS_SUCCESS, Result, WorkspaceService};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
struct Submission {
    // Pre-0C5 submissions only recorded a run ID in the finish event.
    reserved_run_id: Option<String>,
}

#[derive(Deserialize)]
struct Finish {
    status: String,
    run_id: Option<String>,
}

impl WorkspaceService {
    pub(crate) fn task_history(&self, project: &str, task: &str) -> Result<Option<Value>> {
        let store = self.lock_store()?;
        let events = store.task_events(project, task)?;
        let (start, finish) = match events.as_slice() {
            [start] => (start, None),
            [start, end]
                if end.event_type == "task.finished" && end.scenario_id == start.scenario_id =>
            {
                (
                    start,
                    Some(serde_json::from_str::<Finish>(&end.payload_json)?),
                )
            }
            _ => return Ok(None),
        };
        let Some(sc) = start.scenario_id.as_deref() else {
            return Ok(None);
        };
        if start.event_type != "task.submitted"
            || !store
                .get_scenario(sc)?
                .is_some_and(|s| s.project_id == project)
        {
            return Ok(None);
        }
        let start: Submission = serde_json::from_str(&start.payload_json)?;
        let reserved = start.reserved_run_id.as_deref();
        let finished = finish.as_ref().and_then(|f| f.run_id.as_deref());
        if matches!((reserved, finished), (Some(a), Some(b)) if a != b) {
            return Ok(None);
        }
        let run = match reserved.or(finished) {
            Some(id) => store.get_run(id)?,
            None => None,
        };
        let (status, run_id) = if let Some(run) = run {
            if run.scenario_id != sc {
                return Ok(None);
            }
            // The run and its terminal event commit together. A crash can
            // occur between that commit and the separate task.finished write.
            let status = match run.status.as_str() {
                RUN_STATUS_SUCCESS => "completed",
                "cancelled" => "cancelled",
                RUN_STATUS_FAILED if store.was_run_recovered(project, sc, &run.run_id)? => {
                    "interrupted"
                }
                RUN_STATUS_FAILED | "timed_out" => "failed",
                _ => return Ok(None),
            };
            if finish.as_ref().is_some_and(|f| f.status != status) {
                return Ok(None);
            }
            (status, Some(run.run_id))
        } else {
            match finish {
                None => ("interrupted", None),
                Some(f) if f.status == "failed" && f.run_id.is_none() => ("failed", None),
                _ => return Ok(None),
            }
        };
        Ok(Some(json!({
            "project_id": project, "task_id": task, "scenario_id": sc,
            "status": status, "run_id": run_id
        })))
    }
}
