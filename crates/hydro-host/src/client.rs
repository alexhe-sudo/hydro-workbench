//! Client for the standalone `hydro-server` process.
//!
//! The desktop application and integration tests use this synchronous facade
//! (implemented over `reqwest::Client`'s async API on an owned Tokio runtime)
//! to discover, spawn, reuse and reconnect to the single-writer workspace server.
use crate::application::calibration::{CalibrationRequest, CalibrationResponse};
use crate::application::evidence::{EvidenceImport, EvidenceReview, EvidenceView};
use crate::application::import_session::{
    AddImportSourceRequest, AddImportSourceResponse, ApplyRepairsRequest, CancelImportResponse,
    CommitImportRequest, CreateImportSessionRequest, ExportPreviewResponse, ImportCommitResult,
    ImportIssuesQuery, ImportLayersResponse, ImportSessionSummary, IssuePageResponse,
    PreviewExportRequest, PreviewRepairsRequest, RemapReviewResponse, RepairPreviewResponse,
    ReviewDependenciesRequest, RevisionRequest, SetImportCrsRequest, SetImportMappingRequest,
};
use crate::application::{
    ProjectMemoryProposalRequest, ProjectMemoryReviewRequest, ProjectMemoryReviewResult,
    ProjectMemoryView, ReportPreviewPayload, RunResult, ScenarioComparison, ScenarioTreeNode,
};
use crate::constraints::ProjectConstraint;
use crate::knowledge::{
    PackManifest, RunRuleEvidence, StandardsSearchRequest, StandardsSearchResponse,
};
use crate::network_binary::NetworkMeta;
use crate::network_view::ScenarioNetworkView;
use crate::optimizer::{OptimizationRequest, OptimizationResult};
use crate::protocol::PdaConfig;
use crate::result_store::{ElementSeriesResponse, ResultMeta};
use crate::server::{
    EventsPage, PROTOCOL_VERSION, SERVER_DESCRIPTOR_FILE, SERVER_TOKEN_FILE, ServerDescriptor,
    StatusSnapshot,
};
use crate::storage::{EventRecord, ProjectMemoryItem, ProjectRecord, ScenarioRecord};
use hydro_domain::cost::CostEstimate;
use hydro_domain::evaluation::ModelCapabilities;
use hydro_domain::output_plan::OutputPlan;
use hydro_domain::patch::{PatchPlan, PatchPreview};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const SPAWN_TIMEOUT: Duration = Duration::from_secs(15);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(20);

static SPAWN_LOCK: Mutex<()> = Mutex::new(());

/// Errors returned by [`HydroServerClient`].
#[derive(Debug)]
pub enum ClientError {
    Io(io::Error),
    Serialization(serde_json::Error),
    Http(String),
    Status { status: u16, body: String },
    Protocol(String),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "client I/O error: {error}"),
            Self::Serialization(error) => write!(f, "client serialization error: {error}"),
            Self::Http(message) => write!(f, "client HTTP error: {message}"),
            Self::Status { status, body } => {
                if body.trim().is_empty() {
                    write!(f, "server returned HTTP {status}")
                } else {
                    write!(f, "server returned HTTP {status}: {body}")
                }
            }
            Self::Protocol(message) => write!(f, "client protocol error: {message}"),
        }
    }
}

impl std::error::Error for ClientError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Serialization(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for ClientError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for ClientError {
    fn from(error: serde_json::Error) -> Self {
        Self::Serialization(error)
    }
}

/// Connection status exposed to the desktop UI and event bridge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerConnectionInfo {
    pub connected: bool,
    pub listen_addr: String,
    pub pid: u32,
    pub protocol_version: String,
    pub workspace_root: String,
    pub spawned_by_desktop: bool,
    pub last_event_id: i64,
    pub standards_status: String,
}

/// Standards knowledge pack status returned by `/api/v1/standards/status`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StandardsPackStatus {
    pub status: String,
    pub detail: Option<String>,
    pub pack_path: String,
    pub manifest: Option<PackManifest>,
}

/// Result of importing one `.inp` model through the workbench API.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateProjectResponse {
    pub project: ProjectRecord,
    pub root_scenario: ScenarioRecord,
}

/// Options accepted by the admin run endpoint.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RunAdminRequest {
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
    #[serde(default)]
    pub pda: Option<PdaConfig>,
    #[serde(default)]
    pub capabilities: Option<ModelCapabilities>,
    #[serde(default)]
    pub default_series: Option<String>,
    #[serde(default)]
    pub force_rerun: bool,
    #[serde(default)]
    pub output_plan: Option<OutputPlan>,
    #[serde(default)]
    pub max_output_bytes: Option<u64>,
    /// Optional per-run cancellation token. Only an active run bound to the
    /// exact same token is cancelled; tokens are released when the run ends.
    #[serde(default)]
    pub cancel_token: Option<String>,
}

/// Result of exporting one report through the workbench API.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportReportResponse {
    pub docx_path: String,
    pub report_id: String,
    pub report_title: String,
    pub renderer_name: String,
    pub figure_count: usize,
}

/// Result of exporting one PDF report through the workbench API.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportReportPdfResponse {
    pub pdf_path: String,
    pub report_id: String,
    pub report_title: String,
    pub renderer_name: String,
    pub figure_count: usize,
}

struct ConnectionState {
    descriptor: ServerDescriptor,
    token: String,
    spawned_by_desktop: bool,
    child: Option<Child>,
}

/// Synchronous client for the standalone `hydro-server` process.
pub struct HydroServerClient {
    runtime: tokio::runtime::Runtime,
    http: reqwest::Client,
    workspace_root: PathBuf,
    server_bin: PathBuf,
    worker_bin: PathBuf,
    state: Mutex<Option<ConnectionState>>,
    last_event_id: AtomicI64,
    last_standards_status: Mutex<String>,
}

impl HydroServerClient {
    /// Reuses a healthy server described by `<workspace_root>/server.json`, or
    /// spawns an independent background `hydro-server` process and waits for it.
    pub fn connect_or_spawn(
        workspace_root: &Path,
        server_bin: &Path,
        worker_bin: &Path,
    ) -> Result<(Self, bool), ClientError> {
        fs::create_dir_all(workspace_root)?;
        let canonical_root = fs::canonicalize(workspace_root)?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|error| {
                ClientError::Protocol(format!("cannot build client runtime: {error}"))
            })?;
        let http = {
            let _guard = runtime.enter();
            reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .build()
                .map_err(|error| ClientError::Http(error.to_string()))?
        };
        let client = Self {
            runtime,
            http,
            workspace_root: canonical_root,
            server_bin: server_bin.to_path_buf(),
            worker_bin: worker_bin.to_path_buf(),
            state: Mutex::new(None),
            last_event_id: AtomicI64::new(0),
            last_standards_status: Mutex::new("Unknown".to_owned()),
        };

        if client.try_attach_existing(true)? {
            return Ok((client, false));
        }
        let spawned = {
            let _guard = SPAWN_LOCK
                .lock()
                .map_err(|_| ClientError::Protocol("spawn lock poisoned".into()))?;
            if client.try_attach_existing(true)? {
                false
            } else {
                client.spawn_and_connect(true)?
            }
        };
        Ok((client, spawned))
    }

    /// Re-reads `server.json`/`server.token` and reconnects when the current
    /// connection is stale, or restarts the server when it is no longer running.
    pub fn reconnect_if_needed(&self) -> Result<(), ClientError> {
        if let Some((addr, token, _, _)) = self.current_snapshot()
            && self
                .probe_status(&addr, &token, Duration::from_secs(2))
                .is_ok()
        {
            return Ok(());
        }
        if self.try_attach_existing(false)? {
            return Ok(());
        }
        let _guard = SPAWN_LOCK
            .lock()
            .map_err(|_| ClientError::Protocol("spawn lock poisoned".into()))?;
        if self.try_attach_existing(false)? {
            return Ok(());
        }
        let _ = self.spawn_and_connect(false)?;
        Ok(())
    }

    /// Gracefully stops the connected server and waits until it has exited.
    /// Desktop shutdown deliberately does not call this: long-running jobs stay alive.
    pub fn shutdown_server(&self) -> Result<(), ClientError> {
        let Some((addr, token)) = self.current_connection() else {
            return Ok(());
        };
        let url = format!("http://{addr}/api/v1/shutdown");
        let request = self
            .http
            .post(&url)
            .bearer_auth(&token)
            .timeout(Duration::from_secs(5));
        let _ = self.runtime.block_on(async { request.send().await });
        let pid = self
            .state
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(|state| state.descriptor.pid));
        let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
        loop {
            let exited = {
                let mut guard = self
                    .state
                    .lock()
                    .map_err(|_| ClientError::Protocol("connection lock poisoned".into()))?;
                if let Some(state) = guard.as_mut() {
                    if let Some(child) = state.child.as_mut() {
                        matches!(child.try_wait(), Ok(Some(_)))
                    } else if let Some(pid) = pid {
                        !process_is_alive(pid)
                    } else {
                        true
                    }
                } else {
                    true
                }
            };
            let descriptor_gone = !self.workspace_root.join(SERVER_DESCRIPTOR_FILE).exists();
            if exited && descriptor_gone {
                if let Ok(mut guard) = self.state.lock()
                    && let Some(state) = guard.as_mut()
                    && let Some(mut child) = state.child.take()
                {
                    let _ = child.wait();
                }
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(ClientError::Protocol(format!(
                    "timed out waiting for hydro-server shutdown (pid {:?})",
                    pid
                )));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Current server connection info. Never fails; returns `connected: false`
    /// with the last known descriptor fields when the server is unreachable.
    pub fn connection_info(&self) -> ServerConnectionInfo {
        let cursor = self.last_event_id.load(Ordering::Acquire);
        if let Some((addr, token, _descriptor, spawned)) = self.current_snapshot()
            && let Ok(status) = self.probe_status(&addr, &token, Duration::from_secs(2))
        {
            let standards = self
                .probe_standards_status(&addr, &token)
                .unwrap_or_else(|| self.cached_standards_status());
            return ServerConnectionInfo {
                connected: true,
                listen_addr: addr,
                pid: status.pid,
                protocol_version: status.protocol_version,
                workspace_root: status.workspace_root,
                spawned_by_desktop: spawned,
                last_event_id: cursor,
                standards_status: standards,
            };
        }
        let snapshot = self.current_snapshot();
        ServerConnectionInfo {
            connected: false,
            listen_addr: snapshot
                .as_ref()
                .map(|(addr, _, _, _)| addr.clone())
                .unwrap_or_default(),
            pid: snapshot
                .as_ref()
                .map(|(_, _, descriptor, _)| descriptor.pid)
                .unwrap_or(0),
            protocol_version: snapshot
                .as_ref()
                .map(|(_, _, descriptor, _)| descriptor.protocol_version.clone())
                .unwrap_or_else(|| PROTOCOL_VERSION.to_owned()),
            workspace_root: self.workspace_root.to_string_lossy().into_owned(),
            spawned_by_desktop: snapshot.as_ref().is_some_and(|(_, _, _, spawned)| *spawned),
            last_event_id: cursor,
            standards_status: self.cached_standards_status(),
        }
    }

    /// Last persisted event id observed by this client.
    pub fn last_event_id(&self) -> i64 {
        self.last_event_id.load(Ordering::Acquire)
    }

    /// Fetches persisted events after `after_seq` (used for zero-loss catch-up).
    pub fn fetch_events_after(
        &self,
        after_seq: i64,
        limit: usize,
    ) -> Result<Vec<EventRecord>, ClientError> {
        let query = vec![
            ("after_event_id", after_seq.to_string()),
            ("limit", limit.clamp(1, 1000).to_string()),
        ];
        let page: EventsPage =
            self.send_json(reqwest::Method::GET, "/api/v1/events", &query, None)?;
        if let Some(last) = page.events.last() {
            self.last_event_id
                .fetch_max(last.event_id, Ordering::AcqRel);
        }
        Ok(page.events)
    }

    /// Streams SSE events until `stop` becomes true, automatically reconnecting
    /// and catching up via [`Self::fetch_events_after`] after disconnects.
    pub fn stream_events_until<F>(
        &self,
        stop: Arc<AtomicBool>,
        mut on_event: F,
    ) -> Result<(), ClientError>
    where
        F: FnMut(EventRecord),
    {
        while !stop.load(Ordering::Acquire) {
            if self.current_connection().is_none() {
                let _ = self.reconnect_if_needed();
            }
            let Some((addr, token)) = self.current_connection() else {
                std::thread::sleep(Duration::from_millis(250));
                continue;
            };
            let cursor = self.last_event_id();
            let url = format!("http://{addr}/api/v1/events/stream?after_seq={cursor}");
            let request = self
                .http
                .get(&url)
                .bearer_auth(&token)
                .header(reqwest::header::ACCEPT, "text/event-stream");
            let response = self.runtime.block_on(async { request.send().await });
            match response {
                Ok(mut response) if response.status().is_success() => {
                    let mut parser = SseParser::default();
                    while !stop.load(Ordering::Acquire) {
                        match self.runtime.block_on(response.chunk()) {
                            Ok(Some(chunk)) => parser.push(&chunk, |event| {
                                if event.event_id > self.last_event_id.load(Ordering::Acquire) {
                                    self.last_event_id.store(event.event_id, Ordering::Release);
                                    on_event(event);
                                }
                            }),
                            Ok(None) => break,
                            Err(_) => break,
                        }
                    }
                }
                _ => {
                    let _ = self.reconnect_if_needed();
                }
            }
            if stop.load(Ordering::Acquire) {
                break;
            }
            let _ = self.reconnect_if_needed();
            loop {
                let cursor = self.last_event_id();
                match self.fetch_events_after(cursor, 500) {
                    Ok(events) if events.is_empty() => break,
                    Ok(events) => {
                        let count = events.len();
                        for event in events {
                            if event.event_id > cursor {
                                on_event(event);
                            }
                        }
                        if count < 500 {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Ok(())
    }

    /// Lists projects in the workspace.
    pub fn list_projects(&self) -> Result<Vec<ProjectRecord>, ClientError> {
        self.send_json(reqwest::Method::GET, "/api/v1/projects", &[], None)
    }

    /// Creates a project and root scenario from one `.inp` file.
    pub fn create_project(
        &self,
        name: &str,
        inp_path: &str,
        scenario_type: &str,
        notes: &str,
    ) -> Result<CreateProjectResponse, ClientError> {
        let body = json!({
            "name": name,
            "inp_path": inp_path,
            "scenario_type": scenario_type,
            "notes": notes,
        });
        self.send_json(reqwest::Method::POST, "/api/v1/projects", &[], Some(&body))
    }

    /// Lists the scenario forest of one project.
    pub fn list_scenario_tree(
        &self,
        project_id: &str,
    ) -> Result<Vec<ScenarioTreeNode>, ClientError> {
        self.send_json(
            reqwest::Method::GET,
            &format!("/api/v1/projects/{project_id}/scenarios/tree"),
            &[],
            None,
        )
    }

    /// Loads one scenario's network view.
    pub fn get_scenario_network_view(
        &self,
        scenario_id: &str,
    ) -> Result<ScenarioNetworkView, ClientError> {
        self.send_json(
            reqwest::Method::GET,
            &format!("/api/v1/scenarios/{scenario_id}/network-view"),
            &[],
            None,
        )
    }

    /// Estimates one scenario's engineering cost.
    pub fn get_scenario_cost(
        &self,
        scenario_id: &str,
        default_series: Option<&str>,
    ) -> Result<CostEstimate, ClientError> {
        let query = query_opt("default_series", default_series);
        self.send_json(
            reqwest::Method::GET,
            &format!("/api/v1/scenarios/{scenario_id}/cost"),
            &query,
            None,
        )
    }

    /// Previews a patch through the admin workbench endpoint (keeps `preview_token`).
    pub fn preview_scenario_patch(
        &self,
        parent_scenario_id: &str,
        plan: &PatchPlan,
        default_series: Option<&str>,
    ) -> Result<crate::application::PatchPreviewWithCost, ClientError> {
        let body = json!({
            "plan": plan,
            "default_series": default_series,
        });
        self.send_json(
            reqwest::Method::POST,
            &format!("/api/v1/scenarios/{parent_scenario_id}/preview-admin"),
            &[],
            Some(&body),
        )
    }

    /// Branches a scenario through the admin workbench endpoint.
    #[allow(clippy::too_many_arguments)]
    pub fn branch_scenario(
        &self,
        parent_scenario_id: &str,
        name: &str,
        scenario_type: &str,
        plan: &PatchPlan,
        preview: &PatchPreview,
        notes: &str,
    ) -> Result<ScenarioRecord, ClientError> {
        let body = json!({
            "name": name,
            "scenario_type": scenario_type,
            "plan": plan,
            "preview": preview,
            "notes": notes,
        });
        self.send_json(
            reqwest::Method::POST,
            &format!("/api/v1/scenarios/{parent_scenario_id}/branch-admin"),
            &[],
            Some(&body),
        )
    }

    /// Runs one scenario synchronously on the server.
    pub fn run_scenario(
        &self,
        scenario_id: &str,
        request: &RunAdminRequest,
    ) -> Result<RunResult, ClientError> {
        let body = serde_json::to_value(request)?;
        self.send_json(
            reqwest::Method::POST,
            &format!("/api/v1/scenarios/{scenario_id}/run-admin"),
            &[],
            Some(&body),
        )
    }

    /// Requests cancellation of the active admin run bound to `cancel_token`.
    /// Returns `false` when no active run owns that token.
    pub fn cancel_scenario_run(&self, cancel_token: &str) -> Result<bool, ClientError> {
        let body = json!({ "cancel_token": cancel_token });
        self.send_json(
            reqwest::Method::POST,
            "/api/v1/runs/cancel",
            &[],
            Some(&body),
        )
    }

    /// Compares target against base using their latest stored runs.
    pub fn compare_scenarios(
        &self,
        base_scenario_id: &str,
        target_scenario_id: &str,
        default_series: Option<&str>,
    ) -> Result<ScenarioComparison, ClientError> {
        let query = query_opt("default_series", default_series);
        self.send_json(
            reqwest::Method::GET,
            &format!("/api/v1/scenarios/{target_scenario_id}/compare-admin/{base_scenario_id}"),
            &query,
            None,
        )
    }

    /// Renders the report preview payload (view model plus SVG figures).
    #[allow(clippy::too_many_arguments)]
    pub fn preview_report(
        &self,
        target_scenario_id: &str,
        base_scenario_id: Option<&str>,
        report_title: Option<&str>,
        author_note: Option<&str>,
        default_series: Option<&str>,
        template_path: Option<&str>,
    ) -> Result<ReportPreviewPayload, ClientError> {
        let body = json!({
            "base_scenario_id": base_scenario_id,
            "report_title": report_title,
            "author_note": author_note,
            "default_series": default_series,
            "template_path": template_path,
        });
        self.send_json(
            reqwest::Method::POST,
            &format!("/api/v1/scenarios/{target_scenario_id}/report/preview"),
            &[],
            Some(&body),
        )
    }

    /// Exports the report to `.docx` on the server.
    #[allow(clippy::too_many_arguments)]
    pub fn export_report(
        &self,
        target_scenario_id: &str,
        base_scenario_id: Option<&str>,
        report_title: Option<&str>,
        author_note: Option<&str>,
        default_series: Option<&str>,
        template_path: Option<&str>,
        output_path: Option<&str>,
    ) -> Result<ExportReportResponse, ClientError> {
        let body = json!({
            "base_scenario_id": base_scenario_id,
            "report_title": report_title,
            "author_note": author_note,
            "default_series": default_series,
            "template_path": template_path,
            "output_path": output_path,
        });
        self.send_json(
            reqwest::Method::POST,
            &format!("/api/v1/scenarios/{target_scenario_id}/report/export"),
            &[],
            Some(&body),
        )
    }

    /// Exports the report to `.pdf` on the server using the built-in Typst renderer.
    #[allow(clippy::too_many_arguments)]
    pub fn export_report_pdf(
        &self,
        target_scenario_id: &str,
        base_scenario_id: Option<&str>,
        report_title: Option<&str>,
        author_note: Option<&str>,
        default_series: Option<&str>,
        template_path: Option<&str>,
        output_path: Option<&str>,
    ) -> Result<ExportReportPdfResponse, ClientError> {
        let body = json!({
            "base_scenario_id": base_scenario_id,
            "report_title": report_title,
            "author_note": author_note,
            "default_series": default_series,
            "template_path": template_path,
            "output_path": output_path,
        });
        self.send_json(
            reqwest::Method::POST,
            &format!("/api/v1/scenarios/{target_scenario_id}/report/export-pdf"),
            &[],
            Some(&body),
        )
    }

    /// Compares measured CSV observations with a verified run's persisted series.
    pub fn compare_observations(
        &self,
        request: &CalibrationRequest,
    ) -> Result<CalibrationResponse, ClientError> {
        let body = serde_json::to_value(request)?;
        self.send_json(
            reqwest::Method::POST,
            "/api/v1/calibration/compare-observations",
            &[],
            Some(&body),
        )
    }

    /// Runs deterministic optimization through the admin endpoint.
    pub fn optimize_scenario(
        &self,
        request: &OptimizationRequest,
    ) -> Result<OptimizationResult, ClientError> {
        if request.base_scenario_id.trim().is_empty() {
            return Err(ClientError::Protocol(
                "optimization request base_scenario_id must not be empty".into(),
            ));
        }
        let body = serde_json::to_value(request)?;
        self.send_json(
            reqwest::Method::POST,
            &format!(
                "/api/v1/scenarios/{}/optimize-admin",
                request.base_scenario_id
            ),
            &[],
            Some(&body),
        )
    }

    /// Lists unexpired pending AI patch handles for a project.
    pub fn list_pending_ai_patches(&self, project_id: &str) -> Result<Value, ClientError> {
        self.send_json(
            reqwest::Method::GET,
            &format!("/api/v1/projects/{project_id}/patches"),
            &[],
            None,
        )
    }

    /// Approves one pending AI patch handle.
    pub fn approve_ai_patch(&self, project_id: &str, handle: &str) -> Result<Value, ClientError> {
        let body = json!({});
        self.send_json(
            reqwest::Method::POST,
            &format!("/api/v1/projects/{project_id}/patches/{handle}/approve"),
            &[],
            Some(&body),
        )
    }

    /// Rejects and removes one pending AI patch handle.
    pub fn reject_ai_patch(&self, project_id: &str, handle: &str) -> Result<Value, ClientError> {
        let body = json!({});
        self.send_json(
            reqwest::Method::POST,
            &format!("/api/v1/projects/{project_id}/patches/{handle}/reject"),
            &[],
            Some(&body),
        )
    }

    /// Lists unsubmitted patch review drafts.
    pub fn list_patch_drafts(&self, project_id: &str) -> Result<Value, ClientError> {
        self.send_json(
            reqwest::Method::GET,
            &format!("/api/v1/projects/{project_id}/patch-drafts"),
            &[],
            None,
        )
    }

    /// Returns the current project constraints and revision audit.
    pub fn get_project_constraints(&self, project_id: &str) -> Result<Value, ClientError> {
        self.send_json(
            reqwest::Method::GET,
            &format!("/api/v1/projects/{project_id}/constraints"),
            &[],
            None,
        )
    }

    /// Confirms one explicit project hard constraint.
    pub fn confirm_project_constraint(
        &self,
        project_id: &str,
        constraint: &ProjectConstraint,
    ) -> Result<Value, ClientError> {
        let body = serde_json::to_value(constraint)?;
        self.send_json(
            reqwest::Method::POST,
            &format!("/api/v1/projects/{project_id}/constraints/confirm"),
            &[],
            Some(&body),
        )
    }

    /// Revokes one active project hard constraint.
    pub fn revoke_project_constraint(
        &self,
        project_id: &str,
        constraint_id: &str,
    ) -> Result<Value, ClientError> {
        let body = json!({});
        self.send_json(
            reqwest::Method::POST,
            &format!("/api/v1/projects/{project_id}/constraints/{constraint_id}/revoke"),
            &[],
            Some(&body),
        )
    }

    /// Replaces one active project hard constraint.
    pub fn supersede_project_constraint(
        &self,
        project_id: &str,
        constraint_id: &str,
        replacement: &ProjectConstraint,
    ) -> Result<Value, ClientError> {
        let body = serde_json::to_value(replacement)?;
        self.send_json(
            reqwest::Method::POST,
            &format!("/api/v1/projects/{project_id}/constraints/{constraint_id}/supersede"),
            &[],
            Some(&body),
        )
    }

    /// Searches the read-only standards knowledge pack.
    pub fn search_standards(
        &self,
        request: &StandardsSearchRequest,
    ) -> Result<StandardsSearchResponse, ClientError> {
        let body = serde_json::to_value(request)?;
        self.send_json(
            reqwest::Method::POST,
            "/api/v1/standards/search",
            &[],
            Some(&body),
        )
    }

    /// Resolves frozen run evidence for one rule against the current pack.
    pub fn resolve_run_rule_evidence(
        &self,
        project_id: &str,
        run_id: &str,
        rule_id: &str,
    ) -> Result<RunRuleEvidence, ClientError> {
        self.send_json(
            reqwest::Method::GET,
            &format!("/api/v1/projects/{project_id}/runs/{run_id}/rules/{rule_id}/evidence"),
            &[],
            None,
        )
    }

    /// Returns current standards knowledge pack status.
    pub fn standards_status(&self) -> Result<StandardsPackStatus, ClientError> {
        let status: StandardsPackStatus =
            self.send_json(reqwest::Method::GET, "/api/v1/standards/status", &[], None)?;
        self.update_standards_cache(&status.status);
        Ok(status)
    }

    /// Atomically installs the offline sample standards pack in the workspace.
    pub fn install_sample_standards_pack(&self) -> Result<StandardsPackStatus, ClientError> {
        let status: StandardsPackStatus = self.send_json(
            reqwest::Method::POST,
            "/api/v1/standards/pack/install-sample",
            &[],
            Some(&json!({})),
        )?;
        self.update_standards_cache(&status.status);
        Ok(status)
    }

    /// Lists all project evidence entries and the current evidence revision.
    pub fn list_project_evidence(&self, project_id: &str) -> Result<EvidenceView, ClientError> {
        self.send_json(
            reqwest::Method::GET,
            &format!("/api/v1/projects/{project_id}/evidence"),
            &[],
            None,
        )
    }

    /// Imports one structured evidence item through the admin endpoint.
    pub fn import_project_evidence(
        &self,
        request: &EvidenceImport,
    ) -> Result<EvidenceView, ClientError> {
        let body = serde_json::to_value(request)?;
        self.send_json(
            reqwest::Method::POST,
            &format!("/api/v1/projects/{}/evidence/import", request.project_id),
            &[],
            Some(&body),
        )
    }

    /// Confirms or rejects one pending evidence item through the admin endpoint.
    pub fn review_project_evidence(
        &self,
        request: &EvidenceReview,
    ) -> Result<EvidenceView, ClientError> {
        let body = serde_json::to_value(request)?;
        self.send_json(
            reqwest::Method::POST,
            &format!("/api/v1/projects/{}/evidence/review", request.project_id),
            &[],
            Some(&body),
        )
    }

    /// Lists project memory items and confirmed constraint summaries.
    pub fn list_project_memory(&self, project_id: &str) -> Result<ProjectMemoryView, ClientError> {
        self.send_json(
            reqwest::Method::GET,
            &format!("/api/v1/projects/{project_id}/memory"),
            &[],
            None,
        )
    }

    /// Submits a project annotation or pending constraint proposal as admin.
    pub fn propose_project_memory(
        &self,
        project_id: &str,
        request: &ProjectMemoryProposalRequest,
    ) -> Result<ProjectMemoryItem, ClientError> {
        let body = serde_json::to_value(request)?;
        self.send_json(
            reqwest::Method::POST,
            &format!("/api/v1/projects/{project_id}/memory/propose-admin"),
            &[],
            Some(&body),
        )
    }

    /// Reviews (approves or rejects) one open project memory item.
    pub fn review_project_memory(
        &self,
        project_id: &str,
        memory_id: &str,
        request: &ProjectMemoryReviewRequest,
    ) -> Result<ProjectMemoryReviewResult, ClientError> {
        let body = serde_json::to_value(request)?;
        self.send_json(
            reqwest::Method::POST,
            &format!("/api/v1/projects/{project_id}/memory/{memory_id}/review"),
            &[],
            Some(&body),
        )
    }

    fn try_attach_existing(&self, reset_cursor: bool) -> Result<bool, ClientError> {
        let Some((descriptor, token)) = self.read_descriptor() else {
            return Ok(false);
        };
        let status =
            match self.probe_status(&descriptor.listen_addr, &token, Duration::from_secs(2)) {
                Ok(status) => status,
                Err(_) => return Ok(false),
            };
        let spawned = self
            .state
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(|state| state.spawned_by_desktop))
            .unwrap_or(false)
            && self
                .state
                .lock()
                .ok()
                .and_then(|guard| guard.as_ref().map(|state| state.descriptor.pid))
                == Some(descriptor.pid);
        self.install_connection(descriptor, token, spawned, None, &status, reset_cursor)?;
        Ok(true)
    }

    fn spawn_and_connect(&self, reset_cursor: bool) -> Result<bool, ClientError> {
        if !self.server_bin.is_file() {
            return Err(ClientError::Protocol(format!(
                "hydro-server executable not found: {}",
                self.server_bin.display()
            )));
        }
        let mut command = Command::new(&self.server_bin);
        command
            .arg("--workspace")
            .arg(&self.workspace_root)
            .arg("--bind")
            .arg("127.0.0.1:0")
            .arg("--worker")
            .arg(&self.worker_bin)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
        let mut child = command.spawn()?;
        let child_pid = child.id();
        let deadline = Instant::now() + SPAWN_TIMEOUT;
        loop {
            if let Some((descriptor, token)) = self.read_descriptor()
                && let Ok(status) =
                    self.probe_status(&descriptor.listen_addr, &token, Duration::from_millis(500))
            {
                let spawned = descriptor.pid == child_pid;
                let stored_child = if spawned {
                    Some(child)
                } else {
                    match child.try_wait() {
                        Ok(Some(_)) => {}
                        _ => {
                            let _ = child.kill();
                            let _ = child.wait();
                        }
                    }
                    None
                };
                self.install_connection(
                    descriptor,
                    token,
                    spawned,
                    stored_child,
                    &status,
                    reset_cursor,
                )?;
                return Ok(spawned);
            }
            if Instant::now() >= deadline {
                if child.try_wait().ok().flatten().is_none() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                return Err(ClientError::Protocol(format!(
                    "timed out waiting for hydro-server to start in {}",
                    self.workspace_root.display()
                )));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn install_connection(
        &self,
        descriptor: ServerDescriptor,
        token: String,
        spawned: bool,
        child: Option<Child>,
        status: &StatusSnapshot,
        reset_cursor: bool,
    ) -> Result<(), ClientError> {
        if reset_cursor {
            self.last_event_id
                .store(status.latest_event_id, Ordering::Release);
        }
        let _ = self.probe_standards_status(&descriptor.listen_addr, &token);
        let mut guard = self
            .state
            .lock()
            .map_err(|_| ClientError::Protocol("connection lock poisoned".into()))?;
        *guard = Some(ConnectionState {
            descriptor,
            token,
            spawned_by_desktop: spawned,
            child,
        });
        Ok(())
    }

    fn read_descriptor(&self) -> Option<(ServerDescriptor, String)> {
        let bytes = fs::read(self.workspace_root.join(SERVER_DESCRIPTOR_FILE)).ok()?;
        let descriptor: ServerDescriptor = serde_json::from_slice(&bytes).ok()?;
        if descriptor.listen_addr.trim().is_empty() {
            return None;
        }
        let token = fs::read_to_string(self.workspace_root.join(SERVER_TOKEN_FILE)).ok()?;
        let token = token.trim().to_owned();
        if token.is_empty() {
            return None;
        }
        Some((descriptor, token))
    }

    fn probe_status(
        &self,
        addr: &str,
        token: &str,
        timeout: Duration,
    ) -> Result<StatusSnapshot, ClientError> {
        let url = format!("http://{addr}/api/v1/status");
        let request = self.http.get(&url).bearer_auth(token).timeout(timeout);
        let (status, bytes) = self.runtime.block_on(async {
            let response = request
                .send()
                .await
                .map_err(|error| ClientError::Http(error.to_string()))?;
            let status = response.status().as_u16();
            let bytes = response
                .bytes()
                .await
                .map_err(|error| ClientError::Http(error.to_string()))?;
            Ok::<_, ClientError>((status, bytes))
        })?;
        if status != 200 {
            return Err(ClientError::Status {
                status,
                body: String::from_utf8_lossy(&bytes).into_owned(),
            });
        }
        let snapshot: StatusSnapshot = serde_json::from_slice(&bytes)?;
        if !same_workspace(&snapshot.workspace_root, &self.workspace_root) {
            return Err(ClientError::Protocol(
                "discovered server belongs to a different workspace".into(),
            ));
        }
        Ok(snapshot)
    }

    fn probe_standards_status(&self, addr: &str, token: &str) -> Option<String> {
        let url = format!("http://{addr}/api/v1/standards/status");
        let request = self
            .http
            .get(&url)
            .bearer_auth(token)
            .timeout(Duration::from_secs(2));
        let bytes = self.runtime.block_on(async {
            let response = request.send().await.ok()?;
            if !response.status().is_success() {
                return None;
            }
            response.bytes().await.ok()
        })?;
        let value: Value = serde_json::from_slice(&bytes).ok()?;
        let status = value.get("status").and_then(Value::as_str)?.to_owned();
        self.update_standards_cache(&status);
        Some(status)
    }

    fn update_standards_cache(&self, status: &str) {
        if let Ok(mut cache) = self.last_standards_status.lock() {
            *cache = status.to_owned();
        }
    }

    fn cached_standards_status(&self) -> String {
        self.last_standards_status
            .lock()
            .map(|cache| cache.clone())
            .unwrap_or_else(|_| "Unknown".to_owned())
    }

    fn current_connection(&self) -> Option<(String, String)> {
        let guard = self.state.lock().ok()?;
        let state = guard.as_ref()?;
        Some((state.descriptor.listen_addr.clone(), state.token.clone()))
    }

    fn current_snapshot(&self) -> Option<(String, String, ServerDescriptor, bool)> {
        let guard = self.state.lock().ok()?;
        let state = guard.as_ref()?;
        Some((
            state.descriptor.listen_addr.clone(),
            state.token.clone(),
            state.descriptor.clone(),
            state.spawned_by_desktop,
        ))
    }

    fn send_json<T: DeserializeOwned>(
        &self,
        method: reqwest::Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
    ) -> Result<T, ClientError> {
        let bytes = self.send_raw(method, path, query, body)?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    pub fn get_network_meta(&self, scenario_id: &str) -> Result<NetworkMeta, ClientError> {
        self.send_json(
            reqwest::Method::GET,
            &format!("/api/v1/scenarios/{scenario_id}/network-meta"),
            &[],
            None,
        )
    }

    pub fn get_network_geometry(&self, scenario_id: &str) -> Result<Vec<u8>, ClientError> {
        self.send_raw(
            reqwest::Method::GET,
            &format!("/api/v1/scenarios/{scenario_id}/network-geometry"),
            &[],
            None,
        )
    }

    pub fn get_result_meta(
        &self,
        scenario_id: &str,
        run_id: &str,
    ) -> Result<ResultMeta, ClientError> {
        self.send_json(
            reqwest::Method::GET,
            &format!("/api/v1/scenarios/{scenario_id}/runs/{run_id}/result-meta"),
            &[],
            None,
        )
    }

    pub fn get_result_slice(
        &self,
        scenario_id: &str,
        run_id: &str,
        metric: &str,
        start: u32,
        count: u32,
    ) -> Result<Vec<u8>, ClientError> {
        self.send_raw(
            reqwest::Method::GET,
            &format!("/api/v1/scenarios/{scenario_id}/runs/{run_id}/result-slice"),
            &[
                ("metric", metric.to_owned()),
                ("start", start.to_string()),
                ("count", count.to_string()),
            ],
            None,
        )
    }

    pub fn get_result_series(
        &self,
        scenario_id: &str,
        run_id: &str,
        metric: &str,
        element: &str,
    ) -> Result<ElementSeriesResponse, ClientError> {
        self.send_json(
            reqwest::Method::GET,
            &format!("/api/v1/scenarios/{scenario_id}/runs/{run_id}/result-series"),
            &[
                ("metric", metric.to_owned()),
                ("element", element.to_owned()),
            ],
            None,
        )
    }

    // ---- Phase 0D2 HydroGraph IR Import API (17 endpoints) ----

    pub fn create_import_session(
        &self,
        req: &CreateImportSessionRequest,
    ) -> Result<ImportSessionSummary, ClientError> {
        let body = serde_json::to_value(req)?;
        self.send_json(reqwest::Method::POST, "/api/v1/imports", &[], Some(&body))
    }

    pub fn add_import_source(
        &self,
        session_id: &str,
        req: &AddImportSourceRequest,
    ) -> Result<AddImportSourceResponse, ClientError> {
        let body = serde_json::to_value(req)?;
        self.send_json(
            reqwest::Method::POST,
            &format!("/api/v1/imports/{session_id}/sources"),
            &[],
            Some(&body),
        )
    }

    pub fn get_import_status(&self, session_id: &str) -> Result<ImportSessionSummary, ClientError> {
        self.send_json(
            reqwest::Method::GET,
            &format!("/api/v1/imports/{session_id}"),
            &[],
            None,
        )
    }

    pub fn list_import_layers(
        &self,
        session_id: &str,
    ) -> Result<ImportLayersResponse, ClientError> {
        self.send_json(
            reqwest::Method::GET,
            &format!("/api/v1/imports/{session_id}/layers"),
            &[],
            None,
        )
    }

    pub fn set_import_mapping(
        &self,
        session_id: &str,
        req: &SetImportMappingRequest,
    ) -> Result<ImportSessionSummary, ClientError> {
        let body = serde_json::to_value(req)?;
        self.send_json(
            reqwest::Method::PUT,
            &format!("/api/v1/imports/{session_id}/mapping"),
            &[],
            Some(&body),
        )
    }

    pub fn set_import_crs(
        &self,
        session_id: &str,
        req: &SetImportCrsRequest,
    ) -> Result<ImportSessionSummary, ClientError> {
        let body = serde_json::to_value(req)?;
        self.send_json(
            reqwest::Method::PUT,
            &format!("/api/v1/imports/{session_id}/crs"),
            &[],
            Some(&body),
        )
    }

    pub fn analyze_import(
        &self,
        session_id: &str,
        expected_revision: i64,
    ) -> Result<ImportSessionSummary, ClientError> {
        let body = serde_json::to_value(RevisionRequest { expected_revision })?;
        self.send_json(
            reqwest::Method::POST,
            &format!("/api/v1/imports/{session_id}/analyze"),
            &[],
            Some(&body),
        )
    }

    pub fn list_import_issues(
        &self,
        session_id: &str,
        query: &ImportIssuesQuery,
    ) -> Result<IssuePageResponse, ClientError> {
        let mut params: Vec<(&str, String)> = Vec::new();
        if let Some(ref s) = query.severity {
            params.push(("severity", s.clone()));
        }
        if let Some(ref r) = query.rule_id {
            params.push(("rule_id", r.clone()));
        }
        if let Some(p) = query.page {
            params.push(("page", p.to_string()));
        }
        if let Some(ps) = query.page_size {
            params.push(("page_size", ps.to_string()));
        }
        self.send_json(
            reqwest::Method::GET,
            &format!("/api/v1/imports/{session_id}/issues"),
            &params,
            None,
        )
    }

    pub fn get_import_geometry(&self, session_id: &str) -> Result<Vec<u8>, ClientError> {
        self.send_raw(
            reqwest::Method::GET,
            &format!("/api/v1/imports/{session_id}/geometry"),
            &[],
            None,
        )
    }

    pub fn preview_import_repairs(
        &self,
        session_id: &str,
        req: &PreviewRepairsRequest,
    ) -> Result<RepairPreviewResponse, ClientError> {
        let body = serde_json::to_value(req)?;
        self.send_json(
            reqwest::Method::POST,
            &format!("/api/v1/imports/{session_id}/repairs/preview"),
            &[],
            Some(&body),
        )
    }

    pub fn apply_import_repairs(
        &self,
        session_id: &str,
        req: &ApplyRepairsRequest,
    ) -> Result<ImportSessionSummary, ClientError> {
        let body = serde_json::to_value(req)?;
        self.send_json(
            reqwest::Method::POST,
            &format!("/api/v1/imports/{session_id}/repairs/apply"),
            &[],
            Some(&body),
        )
    }

    pub fn undo_import_repair(
        &self,
        session_id: &str,
        expected_revision: i64,
    ) -> Result<ImportSessionSummary, ClientError> {
        let body = serde_json::to_value(RevisionRequest { expected_revision })?;
        self.send_json(
            reqwest::Method::POST,
            &format!("/api/v1/imports/{session_id}/undo"),
            &[],
            Some(&body),
        )
    }

    pub fn list_import_remaps(&self, session_id: &str) -> Result<RemapReviewResponse, ClientError> {
        self.send_json(
            reqwest::Method::GET,
            &format!("/api/v1/imports/{session_id}/remaps"),
            &[],
            None,
        )
    }

    pub fn review_import_dependencies(
        &self,
        session_id: &str,
        req: &ReviewDependenciesRequest,
    ) -> Result<ImportSessionSummary, ClientError> {
        let body = serde_json::to_value(req)?;
        self.send_json(
            reqwest::Method::POST,
            &format!("/api/v1/imports/{session_id}/reviews"),
            &[],
            Some(&body),
        )
    }

    pub fn preview_import_export(
        &self,
        session_id: &str,
        req: &PreviewExportRequest,
    ) -> Result<ExportPreviewResponse, ClientError> {
        let body = serde_json::to_value(req)?;
        self.send_json(
            reqwest::Method::POST,
            &format!("/api/v1/imports/{session_id}/export-preview"),
            &[],
            Some(&body),
        )
    }

    pub fn commit_import(
        &self,
        session_id: &str,
        req: &CommitImportRequest,
    ) -> Result<ImportCommitResult, ClientError> {
        let body = serde_json::to_value(req)?;
        self.send_json(
            reqwest::Method::POST,
            &format!("/api/v1/imports/{session_id}/commit"),
            &[],
            Some(&body),
        )
    }

    pub fn cancel_import(&self, session_id: &str) -> Result<CancelImportResponse, ClientError> {
        self.send_json(
            reqwest::Method::DELETE,
            &format!("/api/v1/imports/{session_id}"),
            &[],
            None,
        )
    }

    fn send_raw(
        &self,
        method: reqwest::Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
    ) -> Result<Vec<u8>, ClientError> {
        // A disconnected POST may still be running on the server. Never replay
        // that solve on a transport error. Allow time to persist and return it.
        let solve = method == reqwest::Method::POST && path.ends_with("/run-admin");
        let wait_seconds = if solve {
            body.and_then(|v| v.get("timeout_seconds")?.as_u64())
                .unwrap_or(0)
                .min(900)
                .saturating_add(180)
                .max(300)
        } else {
            300
        };
        let mut retried = false;
        loop {
            let Some((addr, token)) = self.current_connection() else {
                if retried {
                    return Err(ClientError::Protocol(
                        "not connected to hydro-server".into(),
                    ));
                }
                retried = true;
                self.reconnect_if_needed()?;
                continue;
            };
            let mut url = reqwest::Url::parse(&format!("http://{addr}{path}"))
                .map_err(|error| ClientError::Protocol(format!("invalid server URL: {error}")))?;
            if !query.is_empty() {
                let mut pairs = url.query_pairs_mut();
                for (key, value) in query {
                    pairs.append_pair(key, value);
                }
                drop(pairs);
            }
            let mut builder = self
                .http
                .request(method.clone(), url)
                .bearer_auth(&token)
                .timeout(Duration::from_secs(wait_seconds));
            if let Some(body) = body {
                builder = builder.json(body);
            }
            let result = self.runtime.block_on(async {
                let response = builder
                    .send()
                    .await
                    .map_err(|error| ClientError::Http(error.to_string()))?;
                let status = response.status().as_u16();
                let bytes = response
                    .bytes()
                    .await
                    .map_err(|error| ClientError::Http(error.to_string()))?;
                Ok::<_, ClientError>((status, bytes))
            });
            match result {
                Ok((200 | 201 | 202 | 204, bytes)) => {
                    return Ok(bytes.to_vec());
                }
                Ok((401, _)) if !retried => {
                    retried = true;
                    self.reconnect_if_needed()?;
                }
                Ok((status, bytes)) => {
                    return Err(ClientError::Status {
                        status,
                        body: String::from_utf8_lossy(&bytes).into_owned(),
                    });
                }
                Err(_) if !retried && !solve => {
                    retried = true;
                    self.reconnect_if_needed()?;
                }
                Err(error) => return Err(error),
            }
        }
    }
}

fn query_opt<'a>(key: &'a str, value: Option<&str>) -> Vec<(&'a str, String)> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| vec![(key, value.to_owned())])
        .unwrap_or_default()
}

fn same_workspace(status_root: &str, expected: &Path) -> bool {
    let path = Path::new(status_root);
    if path == expected {
        return true;
    }
    match (fs::canonicalize(path), fs::canonicalize(expected)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

#[cfg(windows)]
fn process_is_alive(pid: u32) -> bool {
    let output = Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    match output {
        Ok(output) => String::from_utf8_lossy(&output.stdout)
            .to_ascii_lowercase()
            .contains("hydro-server.exe"),
        Err(_) => false,
    }
}

#[cfg(not(windows))]
fn process_is_alive(_pid: u32) -> bool {
    false
}

#[derive(Default)]
struct SseParser {
    buffer: Vec<u8>,
    data: String,
}

impl SseParser {
    fn push<F: FnMut(EventRecord)>(&mut self, chunk: &[u8], mut on_event: F) {
        self.buffer.extend_from_slice(chunk);
        while let Some(position) = self.buffer.iter().position(|byte| *byte == b'\n') {
            let mut line: Vec<u8> = self.buffer.drain(..=position).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let line = String::from_utf8_lossy(&line).into_owned();
            if line.is_empty() {
                if !self.data.is_empty() {
                    let data = std::mem::take(&mut self.data);
                    if let Ok(event) = serde_json::from_str::<EventRecord>(&data) {
                        on_event(event);
                    }
                }
            } else if let Some(rest) = line.strip_prefix("data:") {
                let value = rest.strip_prefix(' ').unwrap_or(rest);
                if !self.data.is_empty() {
                    self.data.push('\n');
                }
                self.data.push_str(value);
            }
        }
    }
}
