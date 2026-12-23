//! Application service layer: workspace DTOs, scenario branching, run orchestration and comparison.
//!
//! The service owns the single SQLite-backed [`WorkspaceStore`] behind a mutex and never holds
//! that mutex while an external worker process is running.

use crate::cache::{WorkerFingerprintCache, compute_evaluation_cache_key, compute_pre_solve_key};
use crate::network_view::{ScenarioNetworkView, build_scenario_network_view};
use crate::protocol::{Balance, Engine, Facts, Manifest, PdaConfig, Request, Response, SwmmFacts};
use crate::recovery::RecoveryReport;
use crate::report::builder::{
    ReportBuildInput, build_report_view_model as assemble_report_view_model,
};
use crate::report::{DocxRenderOptions, RenderedReportArtifact, ReportError, ReportRenderer};
use crate::retention::{
    RetentionConfig, RetentionReport, enforce_retention as enforce_workspace_retention,
};
use crate::scenario::{PreparedSimulation, prepare_simulation};
use crate::storage::{
    self, EventRecord, ProjectRecord, RUN_STATUS_FAILED, RUN_STATUS_RUNNING, RUN_STATUS_SUCCESS,
    RunRecord, RunTerminalUpdate, ScenarioRecord, WorkspaceStore,
};
use crate::swmm::SwmmOptions;
use crate::{Execution, epanet, swmm};
use hydro_domain::catalog::PipeCatalog;
use hydro_domain::cost::{
    CostComparison, CostEstimate, PriceBook, compare_costs, estimate_model_cost,
};
use hydro_domain::evaluation::{
    ContinuityReading, EpanetNumericalSnapshot, EvaluationInput, EvaluationReport,
    MetricObservation, ModelCapabilities, NumericalPolicy, SwmmNumericalSnapshot, evaluate,
};
use hydro_domain::facts::{ExecutionStatus, ExtremeSource};
use hydro_domain::inp::{ExternalFileRef, FileAccess, InpDocument};
use hydro_domain::model::{HydroModel, ModelKind, Shape, SwmmModel};
use hydro_domain::output_plan::OutputPlan;
use hydro_domain::patch::{PatchPlan, PatchPreview, apply_preview, preview_patch};
use hydro_domain::report::ReportViewModel;
use hydro_domain::rules::{Discipline, RuleOutcomeStatus, RuleSet, ScenarioType};
use hydro_domain::units::{DiameterMm, FOOT_M, Ratio, SwmmFlowUnit};
use hydro_domain::validation::{ValidationIssue, ValidationSeverity, validate};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock, TryLockError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Default wall-clock budget for one worker invocation when `RunOptions::timeout` is `None`.
pub const DEFAULT_RUN_TIMEOUT: Duration = Duration::from_secs(120);

/// Application-layer error type.
#[derive(Debug)]
pub enum AppError {
    Storage(storage::StorageError),
    Io(io::Error),
    Domain(String),
    Serialization(serde_json::Error),
    Report(ReportError),
    NotFound(String),
    InvalidInput(String),
    Conflict(String),
    ValidationBlocked(String),
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Storage(error) => write!(f, "storage error: {error}"),
            Self::Io(error) => write!(f, "I/O error: {error}"),
            Self::Domain(message) => write!(f, "domain error: {message}"),
            Self::Serialization(error) => write!(f, "serialization error: {error}"),
            Self::Report(error) => write!(f, "report error: {error}"),
            Self::NotFound(what) => write!(f, "not found: {what}"),
            Self::InvalidInput(message) => write!(f, "invalid input: {message}"),
            Self::Conflict(message) => write!(f, "conflict: {message}"),
            Self::ValidationBlocked(message) => write!(f, "validation blocked: {message}"),
        }
    }
}

impl std::error::Error for AppError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(error) => Some(error),
            Self::Io(error) => Some(error),
            Self::Serialization(error) => Some(error),
            Self::Report(error) => Some(error),
            _ => None,
        }
    }
}

impl From<storage::StorageError> for AppError {
    fn from(error: storage::StorageError) -> Self {
        Self::Storage(error)
    }
}

impl From<io::Error> for AppError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for AppError {
    fn from(error: serde_json::Error) -> Self {
        Self::Serialization(error)
    }
}

impl From<ReportError> for AppError {
    fn from(error: ReportError) -> Self {
        Self::Report(error)
    }
}

/// Result alias used by this module.
pub type Result<T> = std::result::Result<T, AppError>;

/// Options that parameterise one `run_scenario` invocation.
///
/// `output_plan` / `max_output_bytes` are the shared request defaults. For SWMM the
/// engine-specific `swmm` fields win when set, otherwise the shared defaults are used.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunOptions {
    pub pda: Option<PdaConfig>,
    pub swmm: SwmmOptions,
    pub output_plan: Option<OutputPlan>,
    pub max_output_bytes: Option<u64>,
    pub capabilities: ModelCapabilities,
    /// Pipe series used for cost estimation. `None` selects `K9` (EPANET) or `RC-II` (SWMM).
    pub default_series: Option<String>,
    pub numerical_policy: NumericalPolicy,
    pub timeout: Option<Duration>,
    /// Cache bypass marker carried into the `run.started` event. Callers that already hold a
    /// worker-computed simulation key resolve reuse through [`WorkspaceService::find_cached_run`].
    pub force_rerun: bool,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            pda: None,
            swmm: SwmmOptions::default(),
            output_plan: None,
            max_output_bytes: None,
            capabilities: ModelCapabilities {
                has_1d_network: true,
                has_surface_2d_coupling: false,
                is_calibrated: false,
                water_quality_enabled: false,
                has_ground_elevation_data: false,
                accident_baseline_demand_m3s: None,
            },
            default_series: None,
            numerical_policy: NumericalPolicy::default(),
            timeout: None,
            force_rerun: false,
        }
    }
}

/// One node of a project's scenario tree with its latest run, evaluation and cost.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScenarioTreeNode {
    pub scenario: ScenarioRecord,
    pub latest_run: Option<RunRecord>,
    pub latest_evaluation: Option<EvaluationReport>,
    pub latest_cost: Option<CostEstimate>,
    pub children: Vec<ScenarioTreeNode>,
}

/// Patch preview enriched with base/target cost estimates and their comparison.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchPreviewWithCost {
    pub preview: PatchPreview,
    pub base_cost: CostEstimate,
    pub target_cost: CostEstimate,
    pub cost_comparison: CostComparison,
}

/// Result of one scenario run: the persisted run row, its four-axis report and cost estimate.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunResult {
    pub run: RunRecord,
    pub evaluation: EvaluationReport,
    pub cost: CostEstimate,
}

/// Scalar change of one fact-derived metric between two scenarios (`delta = target - base`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetricDelta {
    pub metric_key: String,
    pub unit: String,
    pub base_value: Option<f64>,
    pub target_value: Option<f64>,
    pub delta: Option<f64>,
}

/// Compliance status change of one rule between two scenarios.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuleChange {
    pub rule_id: String,
    pub standard: String,
    pub clause: String,
    pub base_status: Option<RuleOutcomeStatus>,
    pub target_status: Option<RuleOutcomeStatus>,
}

/// Side-by-side comparison of two scenarios: runs, evaluations, metric/rule deltas and cost.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScenarioComparison {
    pub base_scenario: ScenarioRecord,
    pub target_scenario: ScenarioRecord,
    pub base_run: Option<RunRecord>,
    pub target_run: Option<RunRecord>,
    pub base_evaluation: Option<EvaluationReport>,
    pub target_evaluation: Option<EvaluationReport>,
    pub metric_deltas: Vec<MetricDelta>,
    pub rule_changes: Vec<RuleChange>,
    pub cost_comparison: CostComparison,
}

/// Options that parameterise one report build/export invocation.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReportExportOptions {
    pub report_title: Option<String>,
    pub author_note: String,
    pub default_series: Option<String>,
    pub render: DocxRenderOptions,
}

/// Rendered SVG figure entry for front-end report preview (same source as exported DOCX).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReportFigureSvg {
    pub figure_id: String,
    pub figure_number: String,
    pub caption: String,
    pub svg: String,
    pub width: u32,
    pub height: u32,
}

/// Preview payload returned to the desktop UI before exporting `.docx`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReportPreviewPayload {
    pub view_model: ReportViewModel,
    pub figures: Vec<ReportFigureSvg>,
}

/// Result of exporting one report: the assembled view model and the rendered artifact index.
#[derive(Debug, Clone)]
pub struct ReportExportResult {
    pub view_model: ReportViewModel,
    pub artifact: RenderedReportArtifact,
}

/// A bounded, run-specific projection. Never expose the raw RunRecord to a project reader.
#[derive(Debug, Serialize)]
pub struct BottleneckSummary {
    pub project_id: String,
    pub scenario_id: String,
    pub run_id: String,
    pub ruleset_id: String,
    pub ruleset_version: String,
    pub summary: hydro_domain::facts::Evaluation,
    pub total: usize,
    pub outcomes: Vec<hydro_domain::evaluation::RuleOutcome>,
}

mod task_history;

/// Only the service can mint an ID that will be used for a run directory.
pub(crate) struct RunReservation(String);

impl RunReservation {
    pub(crate) fn id(&self) -> &str {
        &self.0
    }
}

/// Thread-safe facade over the workspace store and the sandboxed worker executable.
pub struct WorkspaceService {
    store: Mutex<WorkspaceStore>,
    worker_path: PathBuf,
    default_timeout: Duration,
    seq: AtomicU64,
    worker_fingerprint: WorkerFingerprintCache,
    retention_config: Mutex<RetentionConfig>,
    recovery_gate: RwLock<()>,
    active_runs: AtomicUsize,
    #[allow(clippy::type_complexity)]
    event_sink: Mutex<Option<Arc<dyn Fn(EventRecord) + Send + Sync>>>,
}

impl WorkspaceService {
    /// Opens (or creates) a workspace rooted at `root`; workers are launched from `worker_path`.
    pub fn open(root: &Path, worker_path: PathBuf) -> Result<Self> {
        let store = WorkspaceStore::open(root)?;
        Ok(Self {
            store: Mutex::new(store),
            worker_path,
            default_timeout: DEFAULT_RUN_TIMEOUT,
            seq: AtomicU64::new(0),
            worker_fingerprint: WorkerFingerprintCache::default(),
            retention_config: Mutex::new(RetentionConfig::default()),
            recovery_gate: RwLock::new(()),
            active_runs: AtomicUsize::new(0),
            event_sink: Mutex::new(None),
        })
    }

    /// Number of scenario runs currently executing inside this service instance.
    #[must_use]
    pub fn active_run_count(&self) -> usize {
        self.active_runs.load(Ordering::Acquire)
    }

    /// SQLite library version compiled into the bundled dependency.
    pub fn sqlite_version(&self) -> Result<String> {
        Ok(self.lock_store()?.sqlite_version())
    }

    /// Canonical workspace root directory.
    pub fn store_root(&self) -> Result<PathBuf> {
        Ok(self.lock_store()?.root().to_path_buf())
    }

    /// Lists all projects ordered by creation time.
    pub fn list_projects(&self) -> Result<Vec<ProjectRecord>> {
        Ok(self.lock_store()?.list_projects()?)
    }

    /// Fetches one scenario by id, or `None` when it does not exist.
    pub fn get_scenario(&self, scenario_id: &str) -> Result<Option<ScenarioRecord>> {
        Ok(self.lock_store()?.get_scenario(scenario_id)?)
    }

    pub(crate) fn project_exists(&self, project_id: &str) -> Result<bool> {
        Ok(self.lock_store()?.get_project(project_id)?.is_some())
    }

    /// Return violations before unknowns. An exact rule lookup includes any verdict
    /// and uses only the stored snapshot, even when a newer baseline is installed.
    pub fn query_bottlenecks(
        &self,
        project_id: &str,
        run_id: &str,
        rule_id: Option<&str>,
    ) -> Result<Option<BottleneckSummary>> {
        let record = self.lock_store()?.project_evaluation(project_id, run_id)?;
        let Some((scenario_id, json)) = record else {
            return Ok(None);
        };
        let report: EvaluationReport = parse_json(&json)?;
        let mut outcomes = report.rule_outcomes;
        if let Some(id) = rule_id {
            outcomes.retain(|outcome| outcome.rule_id == id);
            if outcomes.len() != 1 {
                return Ok(None);
            }
        } else {
            outcomes.retain(|o| {
                matches!(
                    o.status,
                    RuleOutcomeStatus::Violation | RuleOutcomeStatus::Unknown
                )
            });
            outcomes.sort_by_key(|o| o.status != RuleOutcomeStatus::Violation);
        }
        let total = outcomes.len();
        outcomes.truncate(50);
        Ok(Some(BottleneckSummary {
            project_id: project_id.into(),
            scenario_id,
            run_id: run_id.into(),
            ruleset_id: report.ruleset_id,
            ruleset_version: report.ruleset_version,
            summary: report.summary,
            total,
            outcomes,
        }))
    }

    /// Lists runs of one scenario, newest first.
    pub fn list_runs_by_scenario(&self, scenario_id: &str) -> Result<Vec<RunRecord>> {
        Ok(self.lock_store()?.list_runs_by_scenario(scenario_id)?)
    }

    /// Returns the latest successful run recorded for a simulation key.
    pub fn find_cached_run(&self, simulation_key: &str) -> Result<Option<RunRecord>> {
        Ok(self
            .lock_store()?
            .find_latest_success_run_by_simulation_key(simulation_key)?)
    }

    pub fn retention_config(&self) -> Result<RetentionConfig> {
        self.retention_config
            .lock()
            .map(|guard| guard.clone())
            .map_err(|_| AppError::InvalidInput("retention config lock poisoned".into()))
    }

    pub fn set_retention_config(&self, config: RetentionConfig) -> Result<()> {
        *self
            .retention_config
            .lock()
            .map_err(|_| AppError::InvalidInput("retention config lock poisoned".into()))? = config;
        Ok(())
    }

    pub fn set_event_sink(
        &self,
        sink: Option<Arc<dyn Fn(EventRecord) + Send + Sync>>,
    ) -> Result<()> {
        *self
            .event_sink
            .lock()
            .map_err(|_| AppError::InvalidInput("event sink lock poisoned".into()))? = sink;
        Ok(())
    }

    pub fn recover_workspace(&self) -> Result<RecoveryReport> {
        let _recovery_write_guard = match self.recovery_gate.try_write() {
            Ok(guard) => guard,
            Err(TryLockError::WouldBlock) => {
                return Err(AppError::Conflict(
                    "cannot run crash recovery while scenario runs are active".into(),
                ));
            }
            Err(TryLockError::Poisoned(_)) => {
                return Err(AppError::InvalidInput("recovery gate lock poisoned".into()));
            }
        };
        if self.active_runs.load(Ordering::Acquire) > 0 {
            return Err(AppError::Conflict(
                "cannot run crash recovery while scenario runs are active".into(),
            ));
        }
        let (report, events) = {
            let mut store = self.lock_store()?;
            let after = store.latest_event_id()?;
            let report = crate::recovery::recover_workspace(&mut store)?;
            let events =
                store.list_events_after(after, usize::try_from(i64::MAX).unwrap_or(usize::MAX))?;
            (report, events)
        };
        self.notify_events(events);
        Ok(report)
    }

    pub fn enforce_retention(&self) -> Result<RetentionReport> {
        let config = self.retention_config()?;
        let (report, events) = {
            let mut store = self.lock_store()?;
            let after = store.latest_event_id()?;
            let report = enforce_workspace_retention(&mut store, &config)?;
            let events =
                store.list_events_after(after, usize::try_from(i64::MAX).unwrap_or(usize::MAX))?;
            (report, events)
        };
        self.notify_events(events);
        Ok(report)
    }

    pub fn list_events_after_filtered(
        &self,
        after_event_id: i64,
        project_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<EventRecord>> {
        Ok(self
            .lock_store()?
            .list_events_after_filtered(after_event_id, project_id, limit)?)
    }

    pub fn latest_event_id(&self) -> Result<i64> {
        Ok(self.lock_store()?.latest_event_id()?)
    }

    /// Creates a project and its root scenario from one `.inp` file.
    ///
    /// The input is parsed, modelled and validated first; any `HardBlock` issue aborts creation.
    /// The original document is stored as an immutable content-addressed blob. When the
    /// document references external files, the canonical source directory is recorded in
    /// `metadata_json.source_dir` so a later run can materialize the dependencies.
    pub fn create_project_from_inp(
        &self,
        name: &str,
        inp_path: &Path,
        scenario_type: ScenarioType,
        notes: &str,
    ) -> Result<(ProjectRecord, ScenarioRecord)> {
        let name = name.trim();
        if name.is_empty() {
            return Err(AppError::InvalidInput(
                "project name must not be empty".into(),
            ));
        }
        storage::validate_canonical_safe_path(inp_path).map_err(|error| {
            AppError::InvalidInput(format!("unsafe input path {}: {error}", inp_path.display()))
        })?;
        let canonical_input = fs::canonicalize(inp_path).map_err(|error| {
            AppError::InvalidInput(format!(
                "input file {} does not exist or cannot be resolved: {error}",
                inp_path.display()
            ))
        })?;
        storage::validate_safe_path(&canonical_input).map_err(|error| {
            AppError::InvalidInput(format!(
                "unsafe canonical input path {}: {error}",
                canonical_input.display()
            ))
        })?;
        if !canonical_input.is_file() {
            return Err(AppError::InvalidInput(format!(
                "input file {} is not a regular file",
                canonical_input.display()
            )));
        }
        let text = fs::read_to_string(&canonical_input)?;
        let doc = InpDocument::parse(&text).map_err(AppError::Domain)?;
        let model = HydroModel::from_document(&doc).map_err(AppError::Domain)?;
        reject_hard_blocks(&validate(&model))?;

        let kind = model_kind(&model);
        let references = doc.external_file_refs();
        let metadata = if references.is_empty() {
            serde_json::json!({})
        } else {
            let source_dir = canonical_input
                .parent()
                .map(Path::to_path_buf)
                .ok_or_else(|| {
                    AppError::InvalidInput("input file has no parent directory".into())
                })?;
            validate_external_dependencies(&references, &source_dir)?;
            serde_json::json!({ "source_dir": source_dir.to_string_lossy() })
        };

        let now = unix_seconds();
        let project_id = self.next_id("proj");
        let scenario_id = self.next_id("scen");
        let root_name = inp_path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(str::trim)
            .filter(|stem| !stem.is_empty())
            .unwrap_or("基准方案")
            .to_owned();

        let (project, root_scenario, events) = {
            let store = self.lock_store()?;
            let after = store.latest_event_id()?;
            let doc_hash = store.put_inp_blob(text.as_bytes())?;
            let project = ProjectRecord {
                project_id: project_id.clone(),
                name: name.to_owned(),
                engine: engine_name(kind).to_owned(),
                base_doc_hash: doc_hash.clone(),
                created_at: now,
                updated_at: now,
                metadata_json: metadata.to_string(),
            };
            let root_scenario = ScenarioRecord {
                scenario_id: scenario_id.clone(),
                project_id: project_id.clone(),
                parent_id: None,
                name: root_name,
                scenario_type: scenario_type_label(scenario_type).to_owned(),
                doc_hash,
                patch_plan_json: None,
                patch_preview_json: None,
                created_at: now,
                notes: notes.to_owned(),
            };
            let event = EventRecord {
                event_id: 0,
                project_id: project_id.clone(),
                scenario_id: Some(scenario_id.clone()),
                run_id: None,
                event_type: "project.created".into(),
                payload_json: serde_json::json!({
                    "name": project.name.as_str(),
                    "engine": project.engine.as_str(),
                    "doc_hash": project.base_doc_hash.as_str(),
                    "root_scenario_id": scenario_id.as_str(),
                    "scenario_type": root_scenario.scenario_type.as_str(),
                })
                .to_string(),
                created_at: now,
            };
            store.create_project_with_root_scenario(&project, &root_scenario, &[event])?;
            let events =
                store.list_events_after(after, usize::try_from(i64::MAX).unwrap_or(usize::MAX))?;
            (project, root_scenario, events)
        };
        self.notify_events(events);
        Ok((project, root_scenario))
    }

    /// Previews a patch against the parent scenario and estimates both cost states.
    pub fn preview_scenario_patch(
        &self,
        parent_scenario_id: &str,
        plan: &PatchPlan,
        catalog: &PipeCatalog,
        default_series: Option<&str>,
        price_book: &PriceBook,
    ) -> Result<PatchPreviewWithCost> {
        let (doc_hash, bytes) = {
            let store = self.lock_store()?;
            let scenario = require_scenario(&store, parent_scenario_id)?;
            let bytes = store.get_inp_blob(&scenario.doc_hash)?;
            (scenario.doc_hash, bytes)
        };
        let doc = document_from_bytes(&doc_hash, &bytes)?;
        let base_model = HydroModel::from_document(&doc).map_err(AppError::Domain)?;
        let kind = model_kind(&base_model);
        let series = resolve_series(default_series, kind);
        let base_cost = estimate_model_cost(&base_model, catalog, series, price_book);
        let preview = preview_patch(&doc, plan, catalog).map_err(AppError::Domain)?;
        let target_doc = apply_preview(&doc, plan, catalog, &preview).map_err(AppError::Domain)?;
        let target_model = HydroModel::from_document(&target_doc).map_err(AppError::Domain)?;
        if model_kind(&target_model) != kind {
            return Err(AppError::InvalidInput(
                "patch changed the model kind".into(),
            ));
        }
        let target_cost = estimate_model_cost(&target_model, catalog, series, price_book);
        let cost_comparison = compare_costs(&base_cost, &target_cost);
        Ok(PatchPreviewWithCost {
            preview,
            base_cost,
            target_cost,
            cost_comparison,
        })
    }

    /// Creates a child scenario by re-applying a reviewed preview (drift-protected).
    #[allow(clippy::too_many_arguments)]
    pub fn branch_scenario(
        &self,
        parent_scenario_id: &str,
        name: &str,
        scenario_type: ScenarioType,
        plan: &PatchPlan,
        preview: &PatchPreview,
        catalog: &PipeCatalog,
        notes: &str,
    ) -> Result<ScenarioRecord> {
        let name = name.trim();
        if name.is_empty() {
            return Err(AppError::InvalidInput(
                "scenario name must not be empty".into(),
            ));
        }
        let (parent, project, bytes) = {
            let store = self.lock_store()?;
            let parent = require_scenario(&store, parent_scenario_id)?;
            let project = store
                .get_project(&parent.project_id)?
                .ok_or_else(|| AppError::NotFound(format!("project {}", parent.project_id)))?;
            let bytes = store.get_inp_blob(&parent.doc_hash)?;
            (parent, project, bytes)
        };
        let snapshot_doc_hash = parent.doc_hash.clone();
        let doc = document_from_bytes(&snapshot_doc_hash, &bytes)?;
        let target_doc = apply_preview(&doc, plan, catalog, preview).map_err(AppError::Domain)?;
        let target_model = HydroModel::from_document(&target_doc).map_err(AppError::Domain)?;
        let target_kind = model_kind(&target_model);
        if !project
            .engine
            .eq_ignore_ascii_case(engine_name(target_kind))
        {
            return Err(AppError::InvalidInput(format!(
                "branched scenario engine {} mismatches project engine {}",
                engine_name(target_kind),
                project.engine
            )));
        }
        reject_hard_blocks(&validate(&target_model))?;
        let (scenario, event) = {
            let mut store = self.lock_store()?;
            let current_parent = require_scenario(&store, parent_scenario_id)?;
            if current_parent.doc_hash != snapshot_doc_hash {
                return Err(AppError::InvalidInput(format!(
                    "parent scenario {parent_scenario_id} changed while branching"
                )));
            }
            let doc_hash = store.put_inp_blob(target_doc.as_str().as_bytes())?;
            let now = unix_seconds();
            let scenario = ScenarioRecord {
                scenario_id: self.next_id("scen"),
                project_id: parent.project_id.clone(),
                parent_id: Some(parent.scenario_id.clone()),
                name: name.to_owned(),
                scenario_type: scenario_type_label(scenario_type).to_owned(),
                doc_hash,
                patch_plan_json: Some(serde_json::to_string(plan)?),
                patch_preview_json: Some(serde_json::to_string(preview)?),
                created_at: now,
                notes: notes.to_owned(),
            };
            let mut event = EventRecord {
                event_id: 0,
                project_id: parent.project_id.clone(),
                scenario_id: Some(scenario.scenario_id.clone()),
                run_id: None,
                event_type: "scenario.branched".into(),
                payload_json: serde_json::json!({
                    "scenario_id": scenario.scenario_id.as_str(),
                    "parent_scenario_id": parent.scenario_id.as_str(),
                    "name": scenario.name.as_str(),
                    "scenario_type": scenario.scenario_type.as_str(),
                    "doc_hash": scenario.doc_hash.as_str(),
                })
                .to_string(),
                created_at: now,
            };
            let event_id = store.insert_scenario_with_event(&scenario, &event)?;
            event.event_id = event_id;
            (scenario, event)
        };
        self.notify_event(event);
        Ok(scenario)
    }

    /// Builds the scenario forest of a project, attaching the newest run/evaluation/cost per node.
    ///
    /// `latest_run` is the newest run row (which may still be running); `latest_evaluation` and
    /// `latest_cost` are taken from the newest run that actually stored them.
    pub fn list_scenario_tree(&self, project_id: &str) -> Result<Vec<ScenarioTreeNode>> {
        let store = self.lock_store()?;
        if store.get_project(project_id)?.is_none() {
            return Err(AppError::NotFound(format!("project {project_id}")));
        }
        let scenarios = store.list_scenarios_by_project(project_id)?;
        let known: HashSet<&str> = scenarios.iter().map(|s| s.scenario_id.as_str()).collect();
        let mut children: HashMap<&str, Vec<&ScenarioRecord>> = HashMap::new();
        let mut roots: Vec<&ScenarioRecord> = Vec::new();
        for scenario in &scenarios {
            match scenario.parent_id.as_deref() {
                Some(parent) if parent != scenario.scenario_id && known.contains(parent) => {
                    children.entry(parent).or_default().push(scenario);
                }
                _ => roots.push(scenario),
            }
        }
        let mut seen = HashSet::new();
        let mut nodes = Vec::with_capacity(roots.len());
        for root in roots {
            if let Some(node) = build_tree_node(&store, root, &children, &mut seen)? {
                nodes.push(node);
            }
        }
        Ok(nodes)
    }

    /// Runs one scenario through an isolated worker process and persists the full outcome.
    pub fn run_scenario(
        &self,
        scenario_id: &str,
        options: &RunOptions,
        ruleset: &RuleSet,
        price_book: &PriceBook,
        catalog: &PipeCatalog,
    ) -> Result<RunResult> {
        self.run_scenario_cancellable(scenario_id, options, ruleset, price_book, catalog, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn run_scenario_cancellable(
        &self,
        scenario_id: &str,
        options: &RunOptions,
        ruleset: &RuleSet,
        price_book: &PriceBook,
        catalog: &PipeCatalog,
        cancel: Option<&AtomicBool>,
    ) -> Result<RunResult> {
        self.run_reserved(
            self.reserve_run(),
            scenario_id,
            options,
            ruleset,
            price_book,
            catalog,
            cancel,
        )
    }

    pub(crate) fn reserve_run(&self) -> RunReservation {
        RunReservation(self.next_id("run"))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run_reserved(
        &self,
        reservation: RunReservation,
        scenario_id: &str,
        options: &RunOptions,
        ruleset: &RuleSet,
        price_book: &PriceBook,
        catalog: &PipeCatalog,
        cancel: Option<&AtomicBool>,
    ) -> Result<RunResult> {
        let _recovery_read_guard = self
            .recovery_gate
            .read()
            .map_err(|_| AppError::InvalidInput("recovery gate lock poisoned".into()))?;
        let _active_run_guard = ActiveRunGuard::enter(&self.active_runs);
        let RunReservation(run_id) = reservation;
        let started_at = unix_seconds();
        let timeout = options.timeout.unwrap_or(self.default_timeout);

        let (scenario, project, blob_bytes, blobs_dir, runs_dir) = {
            let store = self.lock_store()?;
            let scenario = require_scenario(&store, scenario_id)?;
            let project = store
                .get_project(&scenario.project_id)?
                .ok_or_else(|| AppError::NotFound(format!("project {}", scenario.project_id)))?;
            let blob_bytes = store.get_inp_blob(&scenario.doc_hash)?;
            (
                scenario,
                project,
                blob_bytes,
                store.blobs_dir().to_path_buf(),
                store.runs_dir().to_path_buf(),
            )
        };
        let text = String::from_utf8(blob_bytes).map_err(|_| {
            AppError::InvalidInput(format!(
                "input blob {} is not valid UTF-8",
                scenario.doc_hash
            ))
        })?;
        let doc = InpDocument::parse(&text).map_err(AppError::Domain)?;
        let model = HydroModel::from_document(&doc).map_err(AppError::Domain)?;
        reject_hard_blocks(&validate(&model))?;
        let kind = model_kind(&model);
        if !project.engine.eq_ignore_ascii_case(engine_name(kind)) {
            return Err(AppError::InvalidInput(format!(
                "project {} is recorded as engine {} but the scenario document is {}",
                project.project_id,
                project.engine,
                engine_name(kind)
            )));
        }
        if kind == ModelKind::Swmm && !(1..=64).contains(&options.swmm.threads) {
            return Err(AppError::InvalidInput(format!(
                "SWMM threads must be within 1..=64, got {}",
                options.swmm.threads
            )));
        }
        let scenario_type = parse_scenario_type(&scenario.scenario_type)?;
        let discipline = discipline_for(kind);
        let series = resolve_series(options.default_series.as_deref(), kind);
        let cost = estimate_model_cost(&model, catalog, series, price_book);

        let source_dir = source_dir_from_metadata(&project.metadata_json)?;
        let blob_path = blobs_dir.join(format!("{}.inp", scenario.doc_hash.to_ascii_lowercase()));
        let staging_dir = runs_dir.join(format!("input-{run_id}"));
        let mut staging_guard = StagingGuard(Some(staging_dir.clone()));
        let source = materialize_source(&doc, &blob_path, source_dir.as_deref(), &staging_dir)?;
        if !source.starts_with(&staging_dir) {
            staging_guard.0 = None;
        }

        let engine = match kind {
            ModelKind::Epanet => Engine::Epanet,
            ModelKind::Swmm => Engine::Swmm,
        };
        let (prep_request, pda_for_key, threads_for_key) = match kind {
            ModelKind::Epanet => (
                Request {
                    engine: Engine::Epanet,
                    pda: options.pda,
                    output_plan: options.output_plan.clone(),
                    max_output_bytes: options.max_output_bytes,
                    ..Default::default()
                },
                options.pda,
                None,
            ),
            ModelKind::Swmm => {
                let swmm_options = effective_swmm_options(options);
                (
                    Request {
                        engine: Engine::Swmm,
                        threads: Some(swmm_options.threads),
                        output_plan: swmm_options.output_plan,
                        max_output_bytes: swmm_options.max_output_bytes,
                        ..Default::default()
                    },
                    None,
                    Some(swmm_options.threads),
                )
            }
        };
        let prepared = prepare_simulation(&source, &prep_request)?;
        let pre_solve_key = match self.worker_fingerprint.hash_for(&self.worker_path) {
            Ok(hash) => Some(compute_pre_solve_key(
                &hash,
                engine,
                &prepared,
                pda_for_key,
                threads_for_key,
            )?),
            Err(_) => None,
        };

        let cached_candidate = if options.force_rerun {
            None
        } else if let Some(key) = pre_solve_key.as_deref() {
            let store = self.lock_store()?;
            match store.find_latest_success_run_by_pre_solve_key(key)? {
                Some(run) => match (run.facts_path.as_deref(), run.artifact_dir.as_deref()) {
                    (Some(facts), Some(artifact)) => {
                        match (
                            store.resolve_workspace_path(facts),
                            store.resolve_workspace_path(artifact),
                        ) {
                            (Ok(facts_path), Ok(artifact_dir)) => Some(CacheCandidate {
                                run,
                                facts_path,
                                artifact_dir,
                            }),
                            _ => None,
                        }
                    }
                    _ => None,
                },
                None => None,
            }
        } else {
            None
        };

        let cost_json = serde_json::to_string(&cost)?;
        let run_record = RunRecord {
            run_id: run_id.clone(),
            scenario_id: scenario.scenario_id.clone(),
            simulation_key: None,
            status: RUN_STATUS_RUNNING.to_owned(),
            engine_tag: None,
            output_plan_json: None,
            manifest_json: None,
            facts_path: None,
            artifact_dir: None,
            evaluation_json: None,
            cost_estimate_json: Some(cost_json),
            started_at,
            finished_at: None,
            error_message: None,
            pre_solve_key: pre_solve_key.clone(),
            evaluation_cache_key: None,
            retention_policy: None,
            raw_output_pruned_at: None,
            cache_hit_source_run_id: None,
        };
        let mut start_event = EventRecord {
            event_id: 0,
            project_id: project.project_id.clone(),
            scenario_id: Some(scenario.scenario_id.clone()),
            run_id: Some(run_id.clone()),
            event_type: "run.started".into(),
            payload_json: serde_json::json!({
                "run_id": run_id.as_str(),
                "scenario_id": scenario.scenario_id.as_str(),
                "engine": engine_name(kind),
                "pda": options.pda.is_some(),
                "force_rerun": options.force_rerun,
                "timeout_seconds": timeout.as_secs_f64(),
            })
            .to_string(),
            created_at: started_at,
        };
        {
            let mut store = self.lock_store()?;
            let event_id = store.insert_run_with_event(&run_record, &start_event)?;
            start_event.event_id = event_id;
        }
        self.notify_event(start_event);

        let mut evaluation_cache_key = None;
        let mut cached_source_run_id = None;
        let mut from_cache = false;
        let mut outcome = if let Some(candidate) = cached_candidate.as_ref()
            && let Some(reuse) = try_reuse_cached_run(
                candidate,
                &runs_dir,
                &run_id,
                &model,
                &prepared,
                options,
                ruleset,
                scenario_type,
                discipline,
                &cost,
            ) {
            from_cache = true;
            evaluation_cache_key = Some(reuse.evaluation_cache_key);
            cached_source_run_id = Some(candidate.run.run_id.clone());
            WorkerOutcome {
                execution: ExecutionStatus::Success,
                directory: Some(reuse.directory),
                manifest: Some(reuse.manifest),
                evaluation: reuse.evaluation,
                error_message: None,
            }
        } else {
            execute_worker(
                &self.worker_path,
                &model,
                &source,
                &runs_dir,
                options,
                ruleset,
                timeout,
                cancel,
                scenario_type,
                discipline,
            )
        };
        staging_guard.cleanup_now();

        if !from_cache
            && outcome.execution == ExecutionStatus::Success
            && outcome.error_message.is_none()
        {
            let artifacts = match &outcome.directory {
                Some(directory) => write_run_artifacts(directory, &outcome.evaluation, &cost),
                None => Err(io::Error::other(
                    "successful worker run has no artifact directory",
                )),
            };
            if let Err(error) = artifacts {
                outcome = failed_worker_outcome(
                    ExecutionStatus::Failed,
                    outcome.directory.clone(),
                    format!("failed to write run artifacts: {error}"),
                    discipline,
                    scenario_type,
                    options,
                    ruleset,
                );
            } else if outcome.manifest.is_none() {
                outcome = failed_worker_outcome(
                    ExecutionStatus::Failed,
                    outcome.directory.clone(),
                    "worker reported success without output artifacts".into(),
                    discipline,
                    scenario_type,
                    options,
                    ruleset,
                );
            }
        }
        if !from_cache && let Some(manifest) = &outcome.manifest {
            evaluation_cache_key = Some(compute_evaluation_cache_key(
                &manifest.simulation_key,
                ruleset,
                scenario_type,
                &options.capabilities,
                &options.numerical_policy,
            )?);
        }

        let finished_at = unix_seconds();
        let succeeded =
            outcome.execution == ExecutionStatus::Success && outcome.error_message.is_none();
        let retention_policy = outcome
            .manifest
            .as_ref()
            .map(|manifest| retention_policy_label(manifest.output_plan.retention));
        let mut update = RunTerminalUpdate {
            status: status_label(outcome.execution).to_owned(),
            simulation_key: None,
            engine_tag: None,
            output_plan_json: None,
            manifest_json: None,
            facts_path: None,
            artifact_dir: outcome
                .directory
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
            evaluation_json: Some(serde_json::to_string(&outcome.evaluation)?),
            cost_estimate_json: Some(serde_json::to_string(&cost)?),
            finished_at,
            error_message: outcome.error_message.clone(),
            pre_solve_key,
            evaluation_cache_key,
            retention_policy,
            raw_output_pruned_at: None,
            cache_hit_source_run_id: cached_source_run_id.clone(),
        };
        if let (Some(manifest), Some(directory)) = (&outcome.manifest, &outcome.directory) {
            update.simulation_key = Some(manifest.simulation_key.clone());
            update.engine_tag = Some(manifest.engine_tag.clone());
            update.output_plan_json = Some(serde_json::to_string(&manifest.output_plan)?);
            update.manifest_json = Some(serde_json::to_string(manifest)?);
            update.facts_path = Some(directory.join("facts.json").to_string_lossy().into_owned());
        }

        let (run, finish_event) = {
            let mut store = self.lock_store()?;
            if let Some(path) = update.artifact_dir.clone() {
                update.artifact_dir = Some(store.to_workspace_relative(Path::new(&path))?);
            }
            if let Some(path) = update.facts_path.clone() {
                update.facts_path = Some(store.to_workspace_relative(Path::new(&path))?);
            }
            let mut finish_event = EventRecord {
                event_id: 0,
                project_id: scenario.project_id.clone(),
                scenario_id: Some(scenario.scenario_id.clone()),
                run_id: Some(run_id.clone()),
                event_type: "run.finished".into(),
                payload_json: serde_json::json!({
                    "run_id": run_id.as_str(),
                    "scenario_id": scenario.scenario_id.as_str(),
                    "status": update.status.as_str(),
                    "execution": status_label(outcome.execution),
                    "simulation_key": update.simulation_key.as_deref(),
                    "error": update.error_message.as_deref(),
                    "cached": from_cache,
                    "cache_source_run_id": cached_source_run_id.as_deref(),
                })
                .to_string(),
                created_at: update.finished_at,
            };
            let event_id = store.update_run_terminal_with_event(&run_id, &update, &finish_event)?;
            finish_event.event_id = event_id;
            let run = store
                .get_run(&run_id)?
                .ok_or_else(|| AppError::NotFound(format!("run {run_id}")))?;
            (absolutize_run_paths(&store, run), finish_event)
        };
        self.notify_event(finish_event);
        if succeeded {
            let _ = self.enforce_retention();
        }
        Ok(RunResult {
            run,
            evaluation: outcome.evaluation,
            cost,
        })
    }

    /// Compares two scenarios of the workspace using their latest stored runs/evaluations.
    ///
    /// Metric deltas are recomputed from the recorded `facts.json` of the newest run that has
    /// one, aggregated per metric key to its worst case (`water.min_pressure_pa` and
    /// `water.accident_supply_ratio` use the minimum, every other metric the maximum).
    pub fn compare_scenarios(
        &self,
        base_scenario_id: &str,
        target_scenario_id: &str,
        catalog: &PipeCatalog,
        default_series: Option<&str>,
        price_book: &PriceBook,
    ) -> Result<ScenarioComparison> {
        let (
            base_scenario,
            target_scenario,
            base_hash,
            target_hash,
            base_bytes,
            target_bytes,
            base_runs,
            target_runs,
            workspace_root,
        ) = {
            let store = self.lock_store()?;
            let base_scenario = require_scenario(&store, base_scenario_id)?;
            let target_scenario = require_scenario(&store, target_scenario_id)?;
            let base_bytes = store.get_inp_blob(&base_scenario.doc_hash)?;
            let target_bytes = store.get_inp_blob(&target_scenario.doc_hash)?;
            let base_runs = store.list_runs_by_scenario(base_scenario_id)?;
            let target_runs = store.list_runs_by_scenario(target_scenario_id)?;
            (
                base_scenario.clone(),
                target_scenario.clone(),
                base_scenario.doc_hash.clone(),
                target_scenario.doc_hash.clone(),
                base_bytes,
                target_bytes,
                base_runs,
                target_runs,
                store.root().to_path_buf(),
            )
        };
        if base_scenario.project_id != target_scenario.project_id {
            return Err(AppError::InvalidInput(format!(
                "cannot compare scenarios from different projects: {} vs {}",
                base_scenario.project_id, target_scenario.project_id
            )));
        }
        let base_doc = document_from_bytes(&base_hash, &base_bytes)?;
        let target_doc = document_from_bytes(&target_hash, &target_bytes)?;
        let base_model = HydroModel::from_document(&base_doc).map_err(AppError::Domain)?;
        let target_model = HydroModel::from_document(&target_doc).map_err(AppError::Domain)?;

        let base_kind = model_kind(&base_model);
        let target_kind = model_kind(&target_model);
        if base_kind != target_kind {
            return Err(AppError::InvalidInput(format!(
                "cannot compare scenarios with different engines: {} vs {}",
                engine_name(base_kind),
                engine_name(target_kind)
            )));
        }
        let base_cost = estimate_model_cost(
            &base_model,
            catalog,
            resolve_series(default_series, base_kind),
            price_book,
        );
        let target_cost = estimate_model_cost(
            &target_model,
            catalog,
            resolve_series(default_series, target_kind),
            price_book,
        );
        let cost_comparison = compare_costs(&base_cost, &target_cost);

        let base_run = find_latest_valid_run(base_runs);
        let target_run = find_latest_valid_run(target_runs);
        let base_evaluation = base_run
            .as_ref()
            .and_then(|record| record.evaluation_json.as_deref())
            .map(parse_json::<EvaluationReport>)
            .transpose()?;
        let target_evaluation = target_run
            .as_ref()
            .and_then(|record| record.evaluation_json.as_deref())
            .map(parse_json::<EvaluationReport>)
            .transpose()?;

        let base_type = parse_scenario_type(&base_scenario.scenario_type)?;
        let target_type = parse_scenario_type(&target_scenario.scenario_type)?;
        let base_metrics = aggregate_metrics(&try_observations_from_run(
            &workspace_root,
            base_run.as_ref(),
            base_evaluation.as_ref(),
            &base_model,
            base_type,
        )?);
        let target_metrics = aggregate_metrics(&try_observations_from_run(
            &workspace_root,
            target_run.as_ref(),
            target_evaluation.as_ref(),
            &target_model,
            target_type,
        )?);
        let mut metric_keys: BTreeSet<&str> = BTreeSet::new();
        metric_keys.extend(base_metrics.keys().map(String::as_str));
        metric_keys.extend(target_metrics.keys().map(String::as_str));
        let mut metric_deltas = Vec::with_capacity(metric_keys.len());
        for key in metric_keys {
            let base = base_metrics.get(key);
            let target = target_metrics.get(key);
            let unit = base
                .or(target)
                .map(|(unit, _)| unit.clone())
                .unwrap_or_default();
            let base_value = base.map(|(_, value)| *value);
            let target_value = target.map(|(_, value)| *value);
            let delta = match (base_value, target_value) {
                (Some(base_value), Some(target_value)) => Some(target_value - base_value),
                _ => None,
            };
            metric_deltas.push(MetricDelta {
                metric_key: key.to_owned(),
                unit,
                base_value,
                target_value,
                delta,
            });
        }

        Ok(ScenarioComparison {
            base_scenario,
            target_scenario,
            base_run,
            target_run,
            base_evaluation: base_evaluation.clone(),
            target_evaluation: target_evaluation.clone(),
            metric_deltas,
            rule_changes: build_rule_changes(base_evaluation.as_ref(), target_evaluation.as_ref()),
            cost_comparison,
        })
    }

    /// Assembles the report view model from the latest valid run of the target scenario.
    pub fn build_report_view_model(
        &self,
        target_scenario_id: &str,
        base_scenario_id: Option<&str>,
        catalog: &PipeCatalog,
        price_book: &PriceBook,
        options: &ReportExportOptions,
    ) -> Result<ReportViewModel> {
        let sources = load_report_sources(
            self,
            target_scenario_id,
            base_scenario_id,
            catalog,
            options.default_series.as_deref(),
            price_book,
        )?;
        let input = ReportBuildInput {
            report_id: self.next_id("report"),
            report_title: options.report_title.clone(),
            generated_at: utc_timestamp_string(),
            author_note: options.author_note.clone(),
            project: &sources.project,
            scenario: &sources.scenario,
            discipline: sources.discipline,
            scenario_type: sources.scenario_type,
            run: &sources.run,
            manifest: sources.manifest.as_ref(),
            evaluation: &sources.evaluation,
            cost: &sources.cost,
            price_book_source: &price_book.source,
            observations: &sources.observations,
            epanet_facts: sources.epanet_facts.as_ref(),
            epanet_specific_gravity: sources.epanet_specific_gravity,
            swmm_facts: sources.swmm_facts.as_ref(),
            comparison: sources.comparison.as_ref(),
        };
        Ok(assemble_report_view_model(&input))
    }

    /// Exports the report with the built-in Rust OOXML template renderer.
    pub fn export_report_docx(
        &self,
        target_scenario_id: &str,
        base_scenario_id: Option<&str>,
        catalog: &PipeCatalog,
        price_book: &PriceBook,
        options: &ReportExportOptions,
        output_docx_path: &Path,
    ) -> Result<ReportExportResult> {
        let renderer = crate::report::ooxml::OoxmlTemplateRenderer;
        self.export_report_with_renderer(
            target_scenario_id,
            base_scenario_id,
            catalog,
            price_book,
            options,
            output_docx_path,
            &renderer,
        )
    }

    /// Exports the report through any [`ReportRenderer`], rendering charts and Word I/O
    /// after the workspace store lock has been released.
    #[allow(clippy::too_many_arguments)]
    pub fn export_report_with_renderer<R: ReportRenderer>(
        &self,
        target_scenario_id: &str,
        base_scenario_id: Option<&str>,
        catalog: &PipeCatalog,
        price_book: &PriceBook,
        options: &ReportExportOptions,
        output_docx_path: &Path,
        renderer: &R,
    ) -> Result<ReportExportResult> {
        let view_model = self.build_report_view_model(
            target_scenario_id,
            base_scenario_id,
            catalog,
            price_book,
            options,
        )?;
        let charts = crate::report::charts::render_all_figures(
            &view_model,
            options.render.png_width,
            options.render.png_height,
        )?;
        let artifact =
            renderer.render_docx(&view_model, &charts, &options.render, output_docx_path)?;
        let mut event = EventRecord {
            event_id: 0,
            project_id: view_model.metadata.project_id.clone(),
            scenario_id: Some(view_model.metadata.scenario_id.clone()),
            run_id: view_model.metadata.run_id.clone(),
            event_type: "report.exported".into(),
            payload_json: serde_json::json!({
                "report_id": view_model.metadata.report_id.as_str(),
                "scenario_id": view_model.metadata.scenario_id.as_str(),
                "base_scenario_id": view_model.metadata.base_scenario_id.as_deref(),
                "docx_path": output_docx_path.to_string_lossy(),
                "renderer": artifact.renderer_name.as_str(),
                "doc_hash": view_model.metadata.doc_hash.as_str(),
            })
            .to_string(),
            created_at: unix_seconds(),
        };
        {
            let store = self.lock_store()?;
            event.event_id = store.append_event(&event)?;
        }
        self.notify_event(event);
        Ok(ReportExportResult {
            view_model,
            artifact,
        })
    }

    /// Lists events with `event_id > after_event_id` in ascending order, up to `limit`.
    pub fn list_events_after(&self, after_event_id: i64, limit: usize) -> Result<Vec<EventRecord>> {
        Ok(self
            .lock_store()?
            .list_events_after(after_event_id, limit)?)
    }

    /// Loads one scenario's network topology, coordinate mapping and latest valid hydraulic results.
    pub fn get_scenario_network_view(&self, scenario_id: &str) -> Result<ScenarioNetworkView> {
        let (scenario, doc_hash, bytes, latest_run, workspace_root) = {
            let store = self.lock_store()?;
            let scenario = require_scenario(&store, scenario_id)?;
            let bytes = store.get_inp_blob(&scenario.doc_hash)?;
            let runs = store.list_runs_by_scenario(scenario_id)?;
            let latest_run = find_latest_valid_run(runs);
            (
                scenario.clone(),
                scenario.doc_hash.clone(),
                bytes,
                latest_run,
                store.root().to_path_buf(),
            )
        };
        let doc = document_from_bytes(&doc_hash, &bytes)?;
        let model = HydroModel::from_document(&doc).map_err(AppError::Domain)?;

        let mut epanet_facts: Option<Facts> = None;
        let mut swmm_facts: Option<SwmmFacts> = None;
        let latest_run_id = latest_run.as_ref().map(|r| r.run_id.clone());
        if let Some(run) = &latest_run
            && let Some(facts_path) = run.facts_path.as_deref()
        {
            let path = resolve_workspace_facts_path(&workspace_root, &run.run_id, facts_path)?;
            let bytes = fs::read(path).map_err(|error| {
                AppError::InvalidInput(format!(
                    "运行 {} 的 facts.json 无法读取（{facts_path}）：{error}",
                    run.run_id
                ))
            })?;
            match &model {
                HydroModel::Epanet(_) => {
                    epanet_facts =
                        Some(serde_json::from_slice::<Facts>(&bytes).map_err(|error| {
                            AppError::InvalidInput(format!(
                                "运行 {} 的 facts.json 不是有效的 EPANET 事实文档：{error}",
                                run.run_id
                            ))
                        })?);
                }
                HydroModel::Swmm(_) => {
                    swmm_facts = Some(serde_json::from_slice::<SwmmFacts>(&bytes).map_err(
                        |error| {
                            AppError::InvalidInput(format!(
                                "运行 {} 的 facts.json 不是有效的 SWMM 事实文档：{error}",
                                run.run_id
                            ))
                        },
                    )?);
                }
            }
        }

        Ok(build_scenario_network_view(
            &scenario.project_id,
            &scenario.scenario_id,
            &scenario.name,
            &model,
            latest_run_id.as_deref(),
            epanet_facts.as_ref(),
            swmm_facts.as_ref(),
        ))
    }

    /// Estimates the engineering cost of one scenario without mutating workspace state.
    pub fn estimate_scenario_cost(
        &self,
        scenario_id: &str,
        catalog: &PipeCatalog,
        default_series: Option<&str>,
        price_book: &PriceBook,
    ) -> Result<CostEstimate> {
        let (doc_hash, bytes) = {
            let store = self.lock_store()?;
            let scenario = require_scenario(&store, scenario_id)?;
            let bytes = store.get_inp_blob(&scenario.doc_hash)?;
            (scenario.doc_hash, bytes)
        };
        let doc = document_from_bytes(&doc_hash, &bytes)?;
        let model = HydroModel::from_document(&doc).map_err(AppError::Domain)?;
        let series = resolve_series(default_series, model_kind(&model));
        Ok(estimate_model_cost(&model, catalog, series, price_book))
    }

    /// Renders the report view model and SVG charts for desktop preview (same source as Word export).
    pub fn render_report_preview(
        &self,
        target_scenario_id: &str,
        base_scenario_id: Option<&str>,
        catalog: &PipeCatalog,
        price_book: &PriceBook,
        options: &ReportExportOptions,
    ) -> Result<ReportPreviewPayload> {
        let view_model = self.build_report_view_model(
            target_scenario_id,
            base_scenario_id,
            catalog,
            price_book,
            options,
        )?;
        let charts = crate::report::charts::render_all_figures(
            &view_model,
            options.render.png_width,
            options.render.png_height,
        )?;
        let figures = charts
            .into_iter()
            .map(|c| ReportFigureSvg {
                figure_id: c.figure_id,
                figure_number: c.figure_number,
                caption: c.caption,
                svg: c.svg,
                width: c.width,
                height: c.height,
            })
            .collect();
        Ok(ReportPreviewPayload {
            view_model,
            figures,
        })
    }

    fn lock_store(&self) -> Result<std::sync::MutexGuard<'_, WorkspaceStore>> {
        self.store
            .lock()
            .map_err(|_| AppError::InvalidInput("workspace store lock poisoned".into()))
    }

    fn notify_events(&self, events: impl IntoIterator<Item = EventRecord>) {
        for event in events {
            self.notify_event(event);
        }
    }

    pub(crate) fn gateway_event(
        &self,
        project: &str,
        scenario: Option<&str>,
        kind: &str,
        payload: serde_json::Value,
    ) -> Result<()> {
        let mut event = EventRecord {
            event_id: 0,
            project_id: project.to_owned(),
            scenario_id: scenario.map(str::to_owned),
            run_id: None,
            event_type: kind.to_owned(),
            payload_json: payload.to_string(),
            created_at: unix_seconds(),
        };
        event.event_id = self.lock_store()?.append_event(&event)?;
        self.notify_event(event);
        Ok(())
    }

    fn notify_event(&self, event: EventRecord) {
        let sink = self.event_sink.lock().ok().and_then(|guard| guard.clone());
        if let Some(sink) = sink {
            sink(event);
        }
    }

    fn next_id(&self, prefix: &str) -> String {
        let sequence = self.seq.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        format!("{prefix}-{nanos:x}-{sequence:x}")
    }
}

/// Converts EPANET worker facts into the engine-independent evaluation input.
///
/// Pressure values are converted from `facts.pressure_unit` to Pa using `specific_gravity`.
/// Minimum pressure comes from the internal-step extreme; maximum pressure is the largest
/// junction pressure across `facts.steps`. The max velocity uses the internal velocity extreme
/// (`ft/s` is converted with `FOOT_M`). When `capabilities.accident_baseline_demand_m3s` is
/// provided, the emitter-excluded `delivered_customer_demand` of every step is summed, converted
/// from the model flow unit to m3/s and divided by the baseline to produce the accident supply
/// ratio observations.
pub fn epanet_facts_to_evaluation_input(
    facts: &Facts,
    specific_gravity: Ratio,
    discipline: Discipline,
    scenario_type: ScenarioType,
    execution: ExecutionStatus,
    capabilities: ModelCapabilities,
) -> EvaluationInput {
    let mut observations = Vec::new();
    let pressure_unit = facts.pressure_unit;

    let minimum = &facts.internal.minimum_pressure;
    observations.push(MetricObservation {
        metric_key: "water.min_pressure_pa".into(),
        value: pressure_unit.to_si(minimum.value, specific_gravity).0,
        unit: "Pa".into(),
        element_id: element_at(&facts.node_ids, minimum.index),
        time_seconds: Some(f64::from(minimum.time_seconds)),
        source: ExtremeSource::InternalStepPeak,
        diameter_mm: None,
    });

    let mut maximum: Option<(f64, Option<String>, i32)> = None;
    for step in &facts.steps {
        for (position, junction) in step.junctions.iter().enumerate() {
            let replace = maximum
                .as_ref()
                .is_none_or(|(current, _, _)| junction.pressure.total_cmp(current).is_gt());
            if replace {
                maximum = Some((
                    junction.pressure,
                    element_at(&facts.node_ids, position + 1),
                    step.time_seconds,
                ));
            }
        }
    }
    if let Some((value, element_id, time_seconds)) = maximum {
        observations.push(MetricObservation {
            metric_key: "water.max_pressure_pa".into(),
            value: pressure_unit.to_si(value, specific_gravity).0,
            unit: "Pa".into(),
            element_id,
            time_seconds: Some(f64::from(time_seconds)),
            source: ExtremeSource::ReportStepExtreme,
            diameter_mm: None,
        });
    }

    let velocity = &facts.internal.maximum_velocity;
    observations.push(MetricObservation {
        metric_key: "water.max_velocity_ms".into(),
        value: velocity.value * velocity_scale(&facts.velocity_unit),
        unit: "m/s".into(),
        element_id: element_at(&facts.link_ids, velocity.index),
        time_seconds: Some(f64::from(velocity.time_seconds)),
        source: ExtremeSource::InternalStepPeak,
        diameter_mm: None,
    });

    let baseline = capabilities
        .accident_baseline_demand_m3s
        .filter(|baseline| baseline.0.is_finite() && baseline.0 > 0.0);
    if let Some(baseline) = baseline {
        for step in &facts.steps {
            let delivered: f64 = step
                .junctions
                .iter()
                .map(|junction| {
                    facts
                        .flow_unit
                        .flow_to_si(junction.delivered_customer_demand)
                        .0
                })
                .sum();
            observations.push(MetricObservation {
                metric_key: "water.accident_supply_ratio".into(),
                value: delivered / baseline.0,
                unit: "ratio".into(),
                element_id: None,
                time_seconds: Some(f64::from(step.time_seconds)),
                source: ExtremeSource::InternalStepPeak,
                diameter_mm: None,
            });
        }
    }

    let has_unconverged_warning = facts.warnings.iter().any(|warning| {
        let lower = warning.to_lowercase();
        lower.contains("unbalanced")
            || lower.contains("not converge")
            || lower.contains("cannot solve")
    });
    let epanet_numerical = EpanetNumericalSnapshot {
        demand_model: facts.demand_model,
        warnings: facts.warnings.clone(),
        has_negative_pressure: facts.internal.minimum_pressure.value < 0.0,
        has_unconverged_warning,
        emitter_excluded_for_customer_demand: baseline.is_some(),
    };

    EvaluationInput {
        discipline,
        scenario_type,
        execution,
        capabilities,
        epanet_numerical: Some(epanet_numerical),
        swmm_numerical: None,
        missing_circular_depths: None,
        observations,
    }
}

/// Converts SWMM worker facts into the engine-independent evaluation input.
///
/// The fill ratio uses strictly per-conduit internal step h/D peaks and never
/// `wetted_area_ratio`; circular pipe diameters are looked up from the model cross-sections by
/// link id. Velocity peaks in `ft/s` are converted with `FOOT_M`. The flooding rate peak is
/// converted from the model flow unit to m3/s. Missing peaks are not measured zeros.
/// A measured quality continuity error is exposed when water quality is enabled.
pub fn swmm_facts_to_evaluation_input(
    facts: &SwmmFacts,
    model: &SwmmModel,
    discipline: Discipline,
    scenario_type: ScenarioType,
    execution: ExecutionStatus,
    capabilities: ModelCapabilities,
) -> EvaluationInput {
    let swmm_numerical = SwmmNumericalSnapshot {
        runoff_err: continuity_reading(&facts.continuity.runoff_err),
        flow_err: continuity_reading(&facts.continuity.flow_err),
        qual_err: continuity_reading(&facts.continuity.qual_err),
        verification_issue: facts.continuity.verification_issue.clone(),
    };

    let (mut observations, gaps) = circular_depths(model, facts);

    if let Some(peak) = facts.internal.velocity.as_ref() {
        observations.push(MetricObservation {
            metric_key: "drainage.max_velocity_ms".into(),
            value: peak.value * velocity_scale(&facts.velocity_unit),
            unit: "m/s".into(),
            element_id: Some(peak.id.clone()),
            time_seconds: Some(peak.time_seconds),
            source: ExtremeSource::InternalStepPeak,
            diameter_mm: None,
        });
    }

    if let Some(peak) = facts.internal.flooding_rate.as_ref()
        && let Ok(flow_unit) = facts.flow_unit.parse::<SwmmFlowUnit>()
    {
        observations.push(MetricObservation {
            metric_key: "drainage.max_node_flooding_rate_m3s".into(),
            value: flow_unit.flow_to_si(peak.value).0,
            unit: "m3/s".into(),
            element_id: Some(peak.id.clone()),
            time_seconds: Some(peak.time_seconds),
            source: ExtremeSource::InternalStepPeak,
            diameter_mm: None,
        });
    }

    if capabilities.water_quality_enabled
        && let ContinuityReading::Measured(value) = swmm_numerical.qual_err
    {
        observations.push(MetricObservation {
            metric_key: "swmm.quality_continuity_err_pct".into(),
            value,
            unit: "%".into(),
            element_id: None,
            time_seconds: None,
            source: ExtremeSource::ReportStepExtreme,
            diameter_mm: None,
        });
    }

    EvaluationInput {
        discipline,
        scenario_type,
        execution,
        capabilities,
        epanet_numerical: None,
        swmm_numerical: Some(swmm_numerical),
        missing_circular_depths: Some(gaps),
        observations,
    }
}

/// Outcome of one worker invocation, already reduced to the data the run row needs.
struct WorkerOutcome {
    execution: ExecutionStatus,
    directory: Option<PathBuf>,
    manifest: Option<Manifest>,
    evaluation: EvaluationReport,
    error_message: Option<String>,
}

fn retention_policy_label(policy: hydro_domain::output_plan::RetentionPolicy) -> String {
    match policy {
        hydro_domain::output_plan::RetentionPolicy::R0 => "R0",
        hydro_domain::output_plan::RetentionPolicy::R1 => "R1",
        hydro_domain::output_plan::RetentionPolicy::R2 => "R2",
    }
    .to_owned()
}

#[allow(clippy::too_many_arguments)]
fn execute_worker(
    worker: &Path,
    model: &HydroModel,
    source: &Path,
    runs_root: &Path,
    options: &RunOptions,
    ruleset: &RuleSet,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
    scenario_type: ScenarioType,
    discipline: Discipline,
) -> WorkerOutcome {
    match model {
        HydroModel::Epanet(epanet_model) => {
            let specific_gravity = epanet_model
                .options
                .specific_gravity
                .as_ref()
                .map_or(Ratio(1.0), |reading| reading.si);
            let result = match &options.output_plan {
                Some(plan) => epanet::run_epanet_with_plan_cancellable(
                    worker,
                    runs_root,
                    source,
                    options.pda,
                    plan.clone(),
                    options.max_output_bytes,
                    timeout,
                    cancel,
                ),
                None => epanet::run_epanet_cancellable(
                    worker,
                    runs_root,
                    source,
                    options.pda,
                    timeout,
                    cancel,
                ),
            };
            match result {
                Ok(run) => match run.output {
                    Some(output) => {
                        let input = epanet_facts_to_evaluation_input(
                            &output.facts,
                            specific_gravity,
                            discipline,
                            scenario_type,
                            ExecutionStatus::Success,
                            options.capabilities.clone(),
                        );
                        let evaluation = evaluate(&input, ruleset, &options.numerical_policy);
                        WorkerOutcome {
                            execution: ExecutionStatus::Success,
                            directory: Some(run.directory.clone()),
                            manifest: Some(output.manifest),
                            evaluation,
                            error_message: None,
                        }
                    }
                    None => {
                        let message = worker_failure_message(&run.execution, run.response.as_ref());
                        failed_worker_outcome(
                            run.execution.status,
                            Some(run.directory.clone()),
                            message,
                            discipline,
                            scenario_type,
                            options,
                            ruleset,
                        )
                    }
                },
                Err(error) => {
                    io_failure_outcome(&error, discipline, scenario_type, options, ruleset)
                }
            }
        }
        HydroModel::Swmm(swmm_model) => {
            let swmm_options = effective_swmm_options(options);
            match swmm::run_swmm_cancellable(
                worker,
                runs_root,
                source,
                swmm_options,
                timeout,
                cancel,
            ) {
                Ok(run) => match run.output {
                    Some(output) => {
                        let input = swmm_facts_to_evaluation_input(
                            &output.facts,
                            swmm_model,
                            discipline,
                            scenario_type,
                            ExecutionStatus::Success,
                            options.capabilities.clone(),
                        );
                        let evaluation = evaluate(&input, ruleset, &options.numerical_policy);
                        WorkerOutcome {
                            execution: ExecutionStatus::Success,
                            directory: Some(run.directory.clone()),
                            manifest: Some(output.manifest),
                            evaluation,
                            error_message: None,
                        }
                    }
                    None => {
                        let message = worker_failure_message(&run.execution, run.response.as_ref());
                        failed_worker_outcome(
                            run.execution.status,
                            Some(run.directory.clone()),
                            message,
                            discipline,
                            scenario_type,
                            options,
                            ruleset,
                        )
                    }
                },
                Err(error) => {
                    io_failure_outcome(&error, discipline, scenario_type, options, ruleset)
                }
            }
        }
    }
}

struct CacheCandidate {
    run: RunRecord,
    facts_path: PathBuf,
    artifact_dir: PathBuf,
}

struct CachedReuse {
    directory: PathBuf,
    manifest: Manifest,
    evaluation: EvaluationReport,
    evaluation_cache_key: String,
}

enum CachedFacts {
    Epanet(Box<Facts>),
    Swmm(Box<SwmmFacts>),
}

#[allow(clippy::too_many_arguments)]
fn try_reuse_cached_run(
    candidate: &CacheCandidate,
    runs_dir: &Path,
    run_id: &str,
    model: &HydroModel,
    prepared: &PreparedSimulation,
    options: &RunOptions,
    ruleset: &RuleSet,
    scenario_type: ScenarioType,
    discipline: Discipline,
    cost: &CostEstimate,
) -> Option<CachedReuse> {
    let mut created: Option<PathBuf> = None;
    let result = (|| -> Result<CachedReuse> {
        let manifest_text = candidate
            .run
            .manifest_json
            .as_deref()
            .ok_or_else(|| AppError::InvalidInput("cached run has no manifest_json".into()))?;
        let manifest: Manifest = parse_json(manifest_text)?;
        let facts_bytes = fs::read(&candidate.facts_path)?;
        let parsed_facts = match model {
            HydroModel::Epanet(_) => {
                CachedFacts::Epanet(Box::new(serde_json::from_slice(&facts_bytes)?))
            }
            HydroModel::Swmm(swmm) => {
                let facts = serde_json::from_slice(&facts_bytes)?;
                if !circular_depths(swmm, &facts).1.is_empty() {
                    return Err(AppError::InvalidInput(
                        "缓存缺少逐管充满度或时刻，需补算".into(),
                    ));
                }
                CachedFacts::Swmm(Box::new(facts))
            }
        };
        let manifest_source = candidate.artifact_dir.join("manifest.json");
        if !manifest_source.is_file() {
            return Err(AppError::InvalidInput(
                "cached run artifact has no manifest.json".into(),
            ));
        }
        if prepared.output_plan.preserve_raw_output
            && !candidate.artifact_dir.join("model.out").is_file()
        {
            return Err(AppError::InvalidInput(
                "cached run raw output is no longer available".into(),
            ));
        }
        let mut directory = None;
        for attempt in 0..100 {
            let name = if attempt == 0 {
                format!("Cached-{}", candidate.run.run_id)
            } else {
                format!("Cached-{}-{run_id}-{attempt}", candidate.run.run_id)
            };
            let path = runs_dir.join(name);
            match fs::create_dir(&path) {
                Ok(()) => {
                    directory = Some(path);
                    break;
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            }
        }
        let directory = directory.ok_or_else(|| {
            AppError::InvalidInput("could not allocate cached run directory".into())
        })?;
        created = Some(directory.clone());
        fs::copy(&candidate.facts_path, directory.join("facts.json"))?;
        fs::copy(&manifest_source, directory.join("manifest.json"))?;
        if prepared.output_plan.preserve_raw_output {
            fs::copy(
                candidate.artifact_dir.join("model.out"),
                directory.join("model.out"),
            )?;
            let report = candidate.artifact_dir.join("model.rpt");
            if report.is_file() {
                fs::copy(report, directory.join("model.rpt"))?;
            }
        }
        let evaluation_cache_key = compute_evaluation_cache_key(
            &manifest.simulation_key,
            ruleset,
            scenario_type,
            &options.capabilities,
            &options.numerical_policy,
        )?;
        let reused = if candidate.run.evaluation_cache_key.as_deref()
            == Some(evaluation_cache_key.as_str())
        {
            candidate
                .run
                .evaluation_json
                .as_deref()
                .and_then(|text| serde_json::from_str::<EvaluationReport>(text).ok())
        } else {
            None
        };
        let evaluation = match reused {
            Some(evaluation) => evaluation,
            None => match (model, &parsed_facts) {
                (HydroModel::Epanet(epanet_model), CachedFacts::Epanet(facts)) => {
                    let specific_gravity = epanet_model
                        .options
                        .specific_gravity
                        .as_ref()
                        .map_or(Ratio(1.0), |reading| reading.si);
                    let input = epanet_facts_to_evaluation_input(
                        facts,
                        specific_gravity,
                        discipline,
                        scenario_type,
                        ExecutionStatus::Success,
                        options.capabilities.clone(),
                    );
                    evaluate(&input, ruleset, &options.numerical_policy)
                }
                (HydroModel::Swmm(swmm_model), CachedFacts::Swmm(facts)) => {
                    let input = swmm_facts_to_evaluation_input(
                        facts,
                        swmm_model,
                        discipline,
                        scenario_type,
                        ExecutionStatus::Success,
                        options.capabilities.clone(),
                    );
                    evaluate(&input, ruleset, &options.numerical_policy)
                }
                _ => {
                    return Err(AppError::InvalidInput(
                        "cached facts do not match the model engine".into(),
                    ));
                }
            },
        };
        write_run_artifacts(&directory, &evaluation, cost)?;
        Ok(CachedReuse {
            directory,
            manifest,
            evaluation,
            evaluation_cache_key,
        })
    })();
    match result {
        Ok(reuse) => Some(reuse),
        Err(_) => {
            if let Some(directory) = created {
                let _ = fs::remove_dir_all(directory);
            }
            None
        }
    }
}

fn unix_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn format_utc_seconds(unix_seconds: i64) -> String {
    let days = unix_seconds.div_euclid(86_400);
    let seconds_of_day = unix_seconds.rem_euclid(86_400);
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    let year = if month <= 2 { year + 1 } else { year };
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        seconds_of_day / 3_600,
        (seconds_of_day % 3_600) / 60,
        seconds_of_day % 60
    )
}

fn utc_timestamp_string() -> String {
    format_utc_seconds(unix_seconds())
}

fn status_label(execution: ExecutionStatus) -> &'static str {
    match execution {
        ExecutionStatus::Success => RUN_STATUS_SUCCESS,
        ExecutionStatus::Failed => RUN_STATUS_FAILED,
        ExecutionStatus::TimedOut => "timed_out",
        ExecutionStatus::Cancelled => "cancelled",
    }
}

fn model_kind(model: &HydroModel) -> ModelKind {
    match model {
        HydroModel::Epanet(_) => ModelKind::Epanet,
        HydroModel::Swmm(_) => ModelKind::Swmm,
    }
}

fn engine_name(kind: ModelKind) -> &'static str {
    match kind {
        ModelKind::Epanet => "epanet",
        ModelKind::Swmm => "swmm",
    }
}

fn discipline_for(kind: ModelKind) -> Discipline {
    match kind {
        ModelKind::Epanet => Discipline::WaterSupply,
        ModelKind::Swmm => Discipline::Drainage,
    }
}

fn resolve_series(default_series: Option<&str>, kind: ModelKind) -> &str {
    match default_series {
        Some(series) if !series.trim().is_empty() => series,
        _ => match kind {
            ModelKind::Epanet => "K9",
            ModelKind::Swmm => "RC-II",
        },
    }
}

fn scenario_type_label(scenario_type: ScenarioType) -> &'static str {
    match scenario_type {
        ScenarioType::Normal => "Normal",
        ScenarioType::Fire => "Fire",
        ScenarioType::Accident => "Accident",
        ScenarioType::DesignStorm => "DesignStorm",
        ScenarioType::DrainageCheck => "DrainageCheck",
    }
}

pub(crate) fn parse_scenario_type(label: &str) -> Result<ScenarioType> {
    match label.trim().to_ascii_lowercase().as_str() {
        "normal" => Ok(ScenarioType::Normal),
        "fire" => Ok(ScenarioType::Fire),
        "accident" => Ok(ScenarioType::Accident),
        "designstorm" | "design_storm" => Ok(ScenarioType::DesignStorm),
        "drainagecheck" | "drainage_check" => Ok(ScenarioType::DrainageCheck),
        other => Err(AppError::InvalidInput(format!(
            "unknown scenario type {other:?}"
        ))),
    }
}

fn reject_hard_blocks(issues: &[ValidationIssue]) -> Result<()> {
    let blocks: Vec<&ValidationIssue> = issues
        .iter()
        .filter(|issue| issue.severity == ValidationSeverity::HardBlock)
        .collect();
    if blocks.is_empty() {
        return Ok(());
    }
    let details = blocks
        .iter()
        .map(|issue| match issue.element_id.as_deref() {
            Some(element_id) => format!("{} ({element_id}): {}", issue.code, issue.message),
            None => format!("{}: {}", issue.code, issue.message),
        })
        .collect::<Vec<_>>()
        .join("; ");
    Err(AppError::ValidationBlocked(details))
}

fn is_safe_relative_path(path_text: &str) -> bool {
    if path_text.is_empty() || path_text.starts_with(['\\', '/']) {
        return false;
    }
    let path = Path::new(path_text);
    if path.is_absolute() {
        return false;
    }
    if path.components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) {
        return false;
    }
    !path_text
        .split(['\\', '/'])
        .any(|part| part == crate::PROTECTED_PRIVATE_DIR)
}

fn resolve_dependency(source_dir: &Path, relative: &str) -> Result<PathBuf> {
    let origin = fs::canonicalize(source_dir.join(relative)).map_err(|error| {
        AppError::InvalidInput(format!(
            "external dependency {relative:?} is not readable: {error}"
        ))
    })?;
    if !origin.is_file() {
        return Err(AppError::InvalidInput(format!(
            "external dependency {relative:?} is not a regular file"
        )));
    }
    if !origin.starts_with(source_dir) {
        return Err(AppError::InvalidInput(format!(
            "external dependency {relative:?} escapes the input directory"
        )));
    }
    if origin
        .components()
        .any(|component| component.as_os_str() == crate::PROTECTED_PRIVATE_DIR)
    {
        return Err(AppError::InvalidInput(format!(
            "external dependency {relative:?} enters the protected private directory"
        )));
    }
    Ok(origin)
}

fn validate_external_dependencies(references: &[ExternalFileRef], source_dir: &Path) -> Result<()> {
    for reference in references
        .iter()
        .filter(|reference| reference.access == FileAccess::Read)
    {
        if !is_safe_relative_path(&reference.path) {
            return Err(AppError::InvalidInput(format!(
                "invalid external dependency path {:?} at line {}",
                reference.path, reference.locator.line
            )));
        }
        resolve_dependency(source_dir, &reference.path)?;
    }
    Ok(())
}

fn source_dir_from_metadata(metadata_json: &str) -> Result<Option<PathBuf>> {
    if metadata_json.trim().is_empty() {
        return Ok(None);
    }
    let value: serde_json::Value = serde_json::from_str(metadata_json)?;
    Ok(value
        .get("source_dir")
        .and_then(serde_json::Value::as_str)
        .filter(|directory| !directory.is_empty())
        .map(PathBuf::from))
}

/// Materializes the `.inp` handed to the worker. Without external read dependencies the
/// content-addressed blob is used directly; otherwise the document and every referenced file
/// are copied into `staging_dir`, preserving relative paths.
fn materialize_source(
    doc: &InpDocument,
    blob_path: &Path,
    source_dir: Option<&Path>,
    staging_dir: &Path,
) -> Result<PathBuf> {
    let references: Vec<_> = doc
        .external_file_refs()
        .into_iter()
        .filter(|reference| reference.access == FileAccess::Read)
        .collect();
    if references.is_empty() {
        return Ok(blob_path.to_path_buf());
    }
    let source_dir = source_dir.ok_or_else(|| {
        AppError::InvalidInput(
            "input references external files but the project metadata has no source_dir".into(),
        )
    })?;
    let source_dir = fs::canonicalize(source_dir).map_err(|error| {
        AppError::InvalidInput(format!("input source directory is not readable: {error}"))
    })?;
    storage::validate_safe_path(&source_dir).map_err(|error| {
        AppError::InvalidInput(format!(
            "input source directory {} is not safe: {error}",
            source_dir.display()
        ))
    })?;
    fs::create_dir_all(staging_dir)?;
    let source = staging_dir.join("model.inp");
    fs::write(&source, doc.as_str().as_bytes())?;
    for reference in references {
        if !is_safe_relative_path(&reference.path) {
            return Err(AppError::InvalidInput(format!(
                "invalid external dependency path {:?}",
                reference.path
            )));
        }
        let origin = resolve_dependency(&source_dir, &reference.path)?;
        let destination = staging_dir.join(&reference.path);
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&origin, &destination)?;
    }
    Ok(source)
}

fn require_scenario(store: &WorkspaceStore, scenario_id: &str) -> Result<ScenarioRecord> {
    store
        .get_scenario(scenario_id)?
        .ok_or_else(|| AppError::NotFound(format!("scenario {scenario_id}")))
}

fn document_from_bytes(doc_hash: &str, bytes: &[u8]) -> Result<InpDocument> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| AppError::InvalidInput(format!("input blob {doc_hash} is not valid UTF-8")))?;
    InpDocument::parse(text).map_err(AppError::Domain)
}

fn canonicalize_with_missing_tail(path: &Path) -> io::Result<PathBuf> {
    let mut suffix = Vec::new();
    let mut probe = path.to_path_buf();
    loop {
        match fs::canonicalize(&probe) {
            Ok(mut base) => {
                for component in suffix.iter().rev() {
                    base.push(component);
                }
                return Ok(base);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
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

/// Resolves a stored run path against a canonical workspace root, accepting legacy absolute
/// paths while rejecting traversal, links or absolute paths escaping the workspace.
fn resolve_workspace_facts_path(
    workspace_root: &Path,
    run_id: &str,
    stored: &str,
) -> Result<PathBuf> {
    let unsafe_path = |error: &dyn fmt::Display| {
        AppError::InvalidInput(format!("运行 {run_id} 的 facts_path 路径不安全：{error}"))
    };
    let raw = Path::new(stored);
    storage::validate_safe_path(raw).map_err(|error| unsafe_path(&error))?;
    let candidate = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        workspace_root.join(raw)
    };
    storage::validate_canonical_safe_path(&candidate).map_err(|error| unsafe_path(&error))?;
    let resolved =
        canonicalize_with_missing_tail(&candidate).map_err(|error| unsafe_path(&error))?;
    if resolved == workspace_root || !resolved.starts_with(workspace_root) {
        return Err(unsafe_path(&format!(
            "{} is outside workspace root {}",
            resolved.display(),
            workspace_root.display()
        )));
    }
    Ok(resolved)
}

/// Keeps the legacy public `RunResult` shape (absolute in-workspace paths) while the
/// database and every lookup API continue to store workspace-relative paths.
fn absolutize_run_paths(store: &WorkspaceStore, mut run: RunRecord) -> RunRecord {
    if let Some(path) = run.facts_path.as_deref()
        && let Ok(resolved) = store.resolve_workspace_path(path)
    {
        run.facts_path = Some(resolved.to_string_lossy().into_owned());
    }
    if let Some(path) = run.artifact_dir.as_deref()
        && let Ok(resolved) = store.resolve_workspace_path(path)
    {
        run.artifact_dir = Some(resolved.to_string_lossy().into_owned());
    }
    run
}

fn parse_json<T: serde::de::DeserializeOwned>(text: &str) -> Result<T> {
    serde_json::from_str(text).map_err(AppError::Serialization)
}

/// Same-source records loaded from the workspace for one report build.
struct LoadedReportSources {
    project: ProjectRecord,
    scenario: ScenarioRecord,
    discipline: Discipline,
    scenario_type: ScenarioType,
    run: RunRecord,
    manifest: Option<Manifest>,
    evaluation: EvaluationReport,
    cost: CostEstimate,
    epanet_facts: Option<Facts>,
    epanet_specific_gravity: Ratio,
    swmm_facts: Option<SwmmFacts>,
    observations: Vec<MetricObservation>,
    comparison: Option<ScenarioComparison>,
}

fn find_latest_valid_run(runs: Vec<RunRecord>) -> Option<RunRecord> {
    runs.into_iter().find(|run| {
        run.status.eq_ignore_ascii_case(RUN_STATUS_SUCCESS)
            && run.facts_path.is_some()
            && run.evaluation_json.is_some()
    })
}

fn build_metric_deltas(
    base_observations: &[MetricObservation],
    target_observations: &[MetricObservation],
) -> Vec<MetricDelta> {
    let base_metrics = aggregate_metrics(base_observations);
    let target_metrics = aggregate_metrics(target_observations);
    let mut metric_keys: BTreeSet<&str> = BTreeSet::new();
    metric_keys.extend(base_metrics.keys().map(String::as_str));
    metric_keys.extend(target_metrics.keys().map(String::as_str));
    let mut metric_deltas = Vec::with_capacity(metric_keys.len());
    for key in metric_keys {
        let base = base_metrics.get(key);
        let target = target_metrics.get(key);
        let unit = base
            .or(target)
            .map(|(unit, _)| unit.clone())
            .unwrap_or_default();
        let base_value = base.map(|(_, value)| *value);
        let target_value = target.map(|(_, value)| *value);
        let delta = match (base_value, target_value) {
            (Some(base_value), Some(target_value)) => Some(target_value - base_value),
            _ => None,
        };
        metric_deltas.push(MetricDelta {
            metric_key: key.to_owned(),
            unit,
            base_value,
            target_value,
            delta,
        });
    }
    metric_deltas
}

fn load_report_sources(
    service: &WorkspaceService,
    target_scenario_id: &str,
    base_scenario_id: Option<&str>,
    catalog: &PipeCatalog,
    default_series: Option<&str>,
    price_book: &PriceBook,
) -> Result<LoadedReportSources> {
    let (
        scenario,
        project,
        base_scenario,
        target_hash,
        target_bytes,
        base_snapshot,
        runs,
        base_runs,
        workspace_root,
    ) = {
        let store = service.lock_store()?;
        let scenario = require_scenario(&store, target_scenario_id)?;
        let project = store
            .get_project(&scenario.project_id)?
            .ok_or_else(|| AppError::NotFound(format!("project {}", scenario.project_id)))?;
        let base_scenario = match base_scenario_id {
            Some(base_id) => {
                let base = store.get_scenario(base_id)?.ok_or_else(|| {
                    AppError::InvalidInput(format!(
                        "对比基准工况 {base_id} 不存在，无法生成对比报告"
                    ))
                })?;
                if base.project_id != scenario.project_id {
                    return Err(AppError::InvalidInput(format!(
                        "对比基准工况 {base_id}（项目 {}）与目标工况 {target_scenario_id}（项目 {}）不属于同一项目",
                        base.project_id, scenario.project_id
                    )));
                }
                Some(base)
            }
            None => None,
        };
        let target_bytes = store.get_inp_blob(&scenario.doc_hash)?;
        let base_snapshot = match &base_scenario {
            Some(base) => Some((base.doc_hash.clone(), store.get_inp_blob(&base.doc_hash)?)),
            None => None,
        };
        let runs = store.list_runs_by_scenario(target_scenario_id)?;
        let base_runs = match &base_scenario {
            Some(base) => Some(store.list_runs_by_scenario(&base.scenario_id)?),
            None => None,
        };
        (
            scenario.clone(),
            project,
            base_scenario,
            scenario.doc_hash.clone(),
            target_bytes,
            base_snapshot,
            runs,
            base_runs,
            store.root().to_path_buf(),
        )
    };
    let doc = document_from_bytes(&target_hash, &target_bytes)?;
    let model = HydroModel::from_document(&doc).map_err(AppError::Domain)?;
    let kind = model_kind(&model);
    let discipline = discipline_for(kind);
    let scenario_type = parse_scenario_type(&scenario.scenario_type)?;
    // 第 5 节与第 6 节统一使用本次传入的管材库、系列与价目表估算造价，保持同源一致。
    let cost = estimate_model_cost(
        &model,
        catalog,
        resolve_series(default_series, kind),
        price_book,
    );

    let run = find_latest_valid_run(runs).ok_or_else(|| {
        AppError::InvalidInput(format!(
            "目标工况 {target_scenario_id} 尚无有效运行记录与评估报告，无法生成计算书报告"
        ))
    })?;
    let evaluation: EvaluationReport = run
        .evaluation_json
        .as_deref()
        .map(parse_json)
        .transpose()?
        .ok_or_else(|| {
            AppError::InvalidInput(format!(
                "目标工况 {target_scenario_id} 的有效运行 {} 缺少评估报告",
                run.run_id
            ))
        })?;
    let manifest: Option<Manifest> = run.manifest_json.as_deref().map(parse_json).transpose()?;
    let facts_path = run.facts_path.as_deref().ok_or_else(|| {
        AppError::InvalidInput(format!(
            "目标工况 {target_scenario_id} 的有效运行 {} 缺少 facts.json",
            run.run_id
        ))
    })?;
    let resolved_facts = resolve_workspace_facts_path(&workspace_root, &run.run_id, facts_path)?;
    let bytes = fs::read(&resolved_facts).map_err(|error| {
        AppError::InvalidInput(format!(
            "无法读取有效运行 {} 的 facts.json（{facts_path}）：{error}",
            run.run_id
        ))
    })?;

    let mut epanet_facts = None;
    let mut epanet_specific_gravity = Ratio(1.0);
    let mut swmm_facts = None;
    let mut observations = match &model {
        HydroModel::Epanet(epanet_model) => {
            let facts: Facts = serde_json::from_slice(&bytes).map_err(|error| {
                AppError::InvalidInput(format!(
                    "运行 {} 的 facts.json 不是有效的 EPANET 事实文档：{error}",
                    run.run_id
                ))
            })?;
            let specific_gravity = epanet_model
                .options
                .specific_gravity
                .as_ref()
                .map_or(Ratio(1.0), |reading| reading.si);
            epanet_specific_gravity = specific_gravity;
            let observations = epanet_facts_to_evaluation_input(
                &facts,
                specific_gravity,
                discipline,
                scenario_type,
                ExecutionStatus::Success,
                descriptive_capabilities(),
            )
            .observations;
            epanet_facts = Some(facts);
            observations
        }
        HydroModel::Swmm(swmm_model) => {
            let facts: SwmmFacts = serde_json::from_slice(&bytes).map_err(|error| {
                AppError::InvalidInput(format!(
                    "运行 {} 的 facts.json 不是有效的 SWMM 事实文档：{error}",
                    run.run_id
                ))
            })?;
            let mut capabilities = descriptive_capabilities();
            capabilities.water_quality_enabled = evaluation_used_water_quality(&evaluation)
                && matches!(&facts.continuity.qual_err, Balance::Measured(_));
            let mut observations = swmm_facts_to_evaluation_input(
                &facts,
                swmm_model,
                discipline,
                scenario_type,
                ExecutionStatus::Success,
                capabilities,
            )
            .observations;
            preserve_legacy_depth(&facts, &mut observations);
            swmm_facts = Some(facts);
            observations
        }
    };
    supplement_stored_observations(&mut observations, Some(&evaluation));

    let comparison = match base_scenario {
        Some(base_scenario) => {
            let (base_hash, base_bytes) = base_snapshot.ok_or_else(|| {
                AppError::InvalidInput(format!(
                    "对比基准工况 {} 缺少输入文档",
                    base_scenario.scenario_id
                ))
            })?;
            let base_doc = document_from_bytes(&base_hash, &base_bytes)?;
            let base_model = HydroModel::from_document(&base_doc).map_err(AppError::Domain)?;
            let base_kind = model_kind(&base_model);
            let base_cost = estimate_model_cost(
                &base_model,
                catalog,
                resolve_series(default_series, base_kind),
                price_book,
            );
            let cost_comparison = compare_costs(&base_cost, &cost);

            let base_run = find_latest_valid_run(base_runs.unwrap_or_default());
            let base_evaluation = base_run
                .as_ref()
                .and_then(|record| record.evaluation_json.as_deref())
                .map(parse_json::<EvaluationReport>)
                .transpose()?;
            let base_type = parse_scenario_type(&base_scenario.scenario_type)?;
            let base_observations = try_observations_from_run(
                &workspace_root,
                base_run.as_ref(),
                base_evaluation.as_ref(),
                &base_model,
                base_type,
            )?;
            let metric_deltas = build_metric_deltas(&base_observations, &observations);
            let rule_changes = build_rule_changes(base_evaluation.as_ref(), Some(&evaluation));
            Some(ScenarioComparison {
                base_scenario,
                target_scenario: scenario.clone(),
                base_run,
                target_run: Some(run.clone()),
                base_evaluation,
                target_evaluation: Some(evaluation.clone()),
                metric_deltas,
                rule_changes,
                cost_comparison,
            })
        }
        None => None,
    };

    Ok(LoadedReportSources {
        project,
        scenario,
        discipline,
        scenario_type,
        run,
        manifest,
        evaluation,
        cost,
        epanet_facts,
        epanet_specific_gravity,
        swmm_facts,
        observations,
        comparison,
    })
}

/// Latest run plus the newest stored evaluation/cost among the scenario's runs.
fn latest_artifacts(
    runs: &[RunRecord],
) -> Result<(
    Option<RunRecord>,
    Option<EvaluationReport>,
    Option<CostEstimate>,
)> {
    let latest_run = runs.first().cloned();
    let latest_evaluation = runs
        .iter()
        .find_map(|run| run.evaluation_json.as_deref())
        .map(parse_json::<EvaluationReport>)
        .transpose()?;
    let latest_cost = runs
        .iter()
        .find_map(|run| run.cost_estimate_json.as_deref())
        .map(parse_json::<CostEstimate>)
        .transpose()?;
    Ok((latest_run, latest_evaluation, latest_cost))
}

fn build_tree_node(
    store: &WorkspaceStore,
    scenario: &ScenarioRecord,
    children: &HashMap<&str, Vec<&ScenarioRecord>>,
    seen: &mut HashSet<String>,
) -> Result<Option<ScenarioTreeNode>> {
    if !seen.insert(scenario.scenario_id.clone()) {
        return Ok(None);
    }
    let runs = store.list_runs_by_scenario(&scenario.scenario_id)?;
    let (latest_run, latest_evaluation, latest_cost) = latest_artifacts(&runs)?;
    let mut node_children = Vec::new();
    if let Some(list) = children.get(scenario.scenario_id.as_str()) {
        for child in list {
            if let Some(node) = build_tree_node(store, child, children, seen)? {
                node_children.push(node);
            }
        }
    }
    Ok(Some(ScenarioTreeNode {
        scenario: scenario.clone(),
        latest_run,
        latest_evaluation,
        latest_cost,
        children: node_children,
    }))
}

fn effective_swmm_options(options: &RunOptions) -> SwmmOptions {
    let mut swmm = options.swmm.clone();
    if swmm.output_plan.is_none() {
        swmm.output_plan = options.output_plan.clone();
    }
    if swmm.max_output_bytes.is_none() {
        swmm.max_output_bytes = options.max_output_bytes;
    }
    swmm
}

fn write_run_artifacts(
    directory: &Path,
    evaluation: &EvaluationReport,
    cost: &CostEstimate,
) -> io::Result<()> {
    let evaluation_json = serde_json::to_vec_pretty(evaluation).map_err(io::Error::other)?;
    let cost_json = serde_json::to_vec_pretty(cost).map_err(io::Error::other)?;
    fs::write(directory.join("evaluation.json"), evaluation_json)?;
    fs::write(directory.join("cost.json"), cost_json)
}

fn failure_evaluation(
    discipline: Discipline,
    scenario_type: ScenarioType,
    execution: ExecutionStatus,
    capabilities: ModelCapabilities,
    ruleset: &RuleSet,
    policy: &NumericalPolicy,
) -> EvaluationReport {
    let input = EvaluationInput {
        discipline,
        scenario_type,
        execution,
        capabilities,
        epanet_numerical: None,
        swmm_numerical: None,
        missing_circular_depths: None,
        observations: Vec::new(),
    };
    evaluate(&input, ruleset, policy)
}

fn failed_worker_outcome(
    execution: ExecutionStatus,
    directory: Option<PathBuf>,
    error_message: String,
    discipline: Discipline,
    scenario_type: ScenarioType,
    options: &RunOptions,
    ruleset: &RuleSet,
) -> WorkerOutcome {
    let execution = match execution {
        ExecutionStatus::Success => ExecutionStatus::Failed,
        other => other,
    };
    let evaluation = failure_evaluation(
        discipline,
        scenario_type,
        execution,
        options.capabilities.clone(),
        ruleset,
        &options.numerical_policy,
    );
    WorkerOutcome {
        execution,
        directory,
        manifest: None,
        evaluation,
        error_message: Some(error_message),
    }
}

fn io_failure_outcome(
    error: &io::Error,
    discipline: Discipline,
    scenario_type: ScenarioType,
    options: &RunOptions,
    ruleset: &RuleSet,
) -> WorkerOutcome {
    let execution = if error.kind() == io::ErrorKind::TimedOut {
        ExecutionStatus::TimedOut
    } else {
        ExecutionStatus::Failed
    };
    let evaluation = failure_evaluation(
        discipline,
        scenario_type,
        execution,
        options.capabilities.clone(),
        ruleset,
        &options.numerical_policy,
    );
    WorkerOutcome {
        execution,
        directory: None,
        manifest: None,
        evaluation,
        error_message: Some(format!("worker invocation failed: {error}")),
    }
}

fn worker_failure_message(execution: &Execution, response: Option<&Response>) -> String {
    if let Some(message) = response
        .and_then(|response| response.error.as_deref())
        .map(str::trim)
        .filter(|message| !message.is_empty())
    {
        return message.to_owned();
    }
    match execution.status {
        ExecutionStatus::TimedOut => {
            format!("worker timed out (exit code {})", execution.exit_code)
        }
        ExecutionStatus::Cancelled => {
            format!("worker was cancelled (exit code {})", execution.exit_code)
        }
        _ => format!("worker failed (exit code {})", execution.exit_code),
    }
}

fn continuity_reading(balance: &Balance) -> ContinuityReading {
    match balance {
        Balance::Measured(value) => ContinuityReading::Measured(*value),
        Balance::NotApplicable => ContinuityReading::NotApplicable,
        Balance::Unknown => ContinuityReading::Unknown,
    }
}

fn velocity_scale(velocity_unit: &str) -> f64 {
    if velocity_unit.eq_ignore_ascii_case("ft/s") || velocity_unit.eq_ignore_ascii_case("fps") {
        FOOT_M
    } else {
        1.0
    }
}

fn element_at(ids: &[String], one_based_index: usize) -> Option<String> {
    one_based_index
        .checked_sub(1)
        .and_then(|index| ids.get(index))
        .cloned()
}

/// The model (not the set of reported links) defines the denominator.
/// Do not substitute a global peak, a report frame or A/Afull for a missing h/D.
fn circular_depths(
    model: &SwmmModel,
    facts: &SwmmFacts,
) -> (Vec<MetricObservation>, Vec<Option<DiameterMm>>) {
    let sections: HashMap<_, _> = model
        .xsections
        .iter()
        .map(|x| (x.id.to_ascii_uppercase(), x))
        .collect();
    let mut indices = HashMap::new();
    for (index, link) in facts.links.iter().enumerate() {
        indices
            .entry(link.id.to_ascii_uppercase())
            .and_modify(|slot| *slot = None)
            .or_insert(Some(index));
    }
    let mut observations = Vec::new();
    let mut gaps = Vec::new();
    for pipe in &model.conduits {
        let key = pipe.id.to_ascii_uppercase();
        let Some(section) = sections.get(&key) else {
            gaps.push(None);
            continue;
        };
        if section.shape != Shape::Circular {
            continue;
        }
        let Some(diameter) = section.diameter().filter(|d| d.0.is_finite() && d.0 > 0.0) else {
            gaps.push(None);
            continue;
        };
        let sample = indices.get(&key).copied().flatten().and_then(|index| {
            let geometry = facts.links[index].conduit.as_ref()?;
            let value = facts
                .link_max_relative_depth
                .get(index)
                .copied()
                .flatten()?;
            let time = facts
                .link_max_relative_depth_time_seconds
                .get(index)
                .copied()
                .flatten()?;
            (geometry.section == "CIRCULAR"
                && geometry.y_full > 0.0
                && value.is_finite()
                && value >= 0.0
                && time.is_finite()
                && time > 0.0)
                .then_some((value, time))
        });
        if let Some((value, time)) = sample {
            observations.push(MetricObservation {
                metric_key: "drainage.max_relative_water_depth".into(),
                value,
                unit: "ratio".into(),
                element_id: Some(pipe.id.clone()),
                time_seconds: Some(time),
                source: ExtremeSource::InternalStepPeak,
                diameter_mm: Some(diameter),
            });
        } else {
            gaps.push(Some(diameter));
        }
    }
    (observations, gaps)
}

fn descriptive_capabilities() -> ModelCapabilities {
    ModelCapabilities {
        has_1d_network: true,
        has_surface_2d_coupling: false,
        is_calibrated: false,
        water_quality_enabled: false,
        has_ground_elevation_data: false,
        accident_baseline_demand_m3s: None,
    }
}

struct ActiveRunGuard<'a> {
    counter: &'a AtomicUsize,
}

impl<'a> ActiveRunGuard<'a> {
    fn enter(counter: &'a AtomicUsize) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self { counter }
    }
}

impl Drop for ActiveRunGuard<'_> {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

struct StagingGuard(Option<PathBuf>);

impl StagingGuard {
    fn cleanup_now(&mut self) {
        if let Some(directory) = self.0.take() {
            let _ = fs::remove_dir_all(directory);
        }
    }
}

impl Drop for StagingGuard {
    fn drop(&mut self) {
        self.cleanup_now();
    }
}

fn evaluation_used_water_quality(evaluation: &EvaluationReport) -> bool {
    evaluation
        .rule_outcomes
        .iter()
        .find(|o| o.rule_id == "water_quality.continuity_applicable")
        .is_some_and(|o| o.status != hydro_domain::rules::RuleOutcomeStatus::NotApplicable)
}

fn supplement_stored_observations(
    observations: &mut Vec<MetricObservation>,
    evaluation: Option<&EvaluationReport>,
) {
    let Some(evaluation) = evaluation else {
        return;
    };
    if observations
        .iter()
        .any(|o| o.metric_key == "water.accident_supply_ratio")
    {
        return;
    }
    if let Some(outcome) = evaluation
        .rule_outcomes
        .iter()
        .find(|o| o.rule_id == "water.accident_supply_ratio")
        && let Some(value) = outcome.observed_value
        && value.is_finite()
    {
        observations.push(MetricObservation {
            metric_key: "water.accident_supply_ratio".to_owned(),
            value,
            unit: outcome.unit.clone(),
            element_id: outcome.element_id.clone(),
            time_seconds: outcome.time_seconds,
            source: outcome.source.unwrap_or(ExtremeSource::InternalStepPeak),
            diameter_mm: None,
        });
    }
}

/// Preserve the descriptive whole-network metric in historical reports/comparisons.
/// It is never passed to the per-band evaluator or used for a new run.
fn preserve_legacy_depth(facts: &SwmmFacts, observations: &mut Vec<MetricObservation>) {
    if facts.link_max_relative_depth_time_seconds.is_empty()
        && let Some(peak) = &facts.internal.relative_water_depth
    {
        observations.push(MetricObservation {
            metric_key: "drainage.max_relative_water_depth".into(),
            value: peak.value,
            unit: "ratio".into(),
            element_id: Some(peak.id.clone()),
            time_seconds: Some(peak.time_seconds),
            source: ExtremeSource::InternalStepPeak,
            diameter_mm: None,
        });
    }
}

/// Strictly recomputes metric observations from the `facts.json` recorded by a valid run.
fn try_observations_from_run(
    workspace_root: &Path,
    run: Option<&RunRecord>,
    evaluation: Option<&EvaluationReport>,
    model: &HydroModel,
    scenario_type: ScenarioType,
) -> Result<Vec<MetricObservation>> {
    let Some(run) = run else {
        return Ok(Vec::new());
    };
    let Some(facts_path) = run.facts_path.as_deref() else {
        return Ok(Vec::new());
    };
    let path = resolve_workspace_facts_path(workspace_root, &run.run_id, facts_path)?;
    let bytes = fs::read(&path).map_err(|error| {
        AppError::InvalidInput(format!(
            "运行 {} 的 facts.json 无法读取（{facts_path}）：{error}",
            run.run_id
        ))
    })?;
    let kind = model_kind(model);
    let discipline = discipline_for(kind);
    let mut observations = match model {
        HydroModel::Epanet(epanet_model) => {
            let facts = serde_json::from_slice::<Facts>(&bytes).map_err(|error| {
                AppError::InvalidInput(format!(
                    "运行 {} 的 facts.json 不是有效的 EPANET 事实文档：{error}",
                    run.run_id
                ))
            })?;
            let specific_gravity = epanet_model
                .options
                .specific_gravity
                .as_ref()
                .map_or(Ratio(1.0), |reading| reading.si);
            epanet_facts_to_evaluation_input(
                &facts,
                specific_gravity,
                discipline,
                scenario_type,
                ExecutionStatus::Success,
                descriptive_capabilities(),
            )
            .observations
        }
        HydroModel::Swmm(swmm_model) => {
            let facts = serde_json::from_slice::<SwmmFacts>(&bytes).map_err(|error| {
                AppError::InvalidInput(format!(
                    "运行 {} 的 facts.json 不是有效的 SWMM 事实文档：{error}",
                    run.run_id
                ))
            })?;
            let mut capabilities = descriptive_capabilities();
            capabilities.water_quality_enabled = evaluation.map_or_else(
                || matches!(&facts.continuity.qual_err, Balance::Measured(_)),
                |eval| {
                    evaluation_used_water_quality(eval)
                        && matches!(&facts.continuity.qual_err, Balance::Measured(_))
                },
            );
            let mut observations = swmm_facts_to_evaluation_input(
                &facts,
                swmm_model,
                discipline,
                scenario_type,
                ExecutionStatus::Success,
                capabilities,
            )
            .observations;
            preserve_legacy_depth(&facts, &mut observations);
            observations
        }
    };
    supplement_stored_observations(&mut observations, evaluation);
    Ok(observations)
}

/// Collapses per-step observations of one metric to its worst case: the minimum for
/// `water.min_pressure_pa` / `water.accident_supply_ratio`, the maximum for everything else.
fn aggregate_metrics(observations: &[MetricObservation]) -> BTreeMap<String, (String, f64)> {
    let mut metrics: BTreeMap<String, (String, f64)> = BTreeMap::new();
    for observation in observations {
        if !observation.value.is_finite() {
            continue;
        }
        let lower_is_worse = matches!(
            observation.metric_key.as_str(),
            "water.min_pressure_pa" | "water.accident_supply_ratio"
        );
        match metrics.entry(observation.metric_key.clone()) {
            std::collections::btree_map::Entry::Vacant(slot) => {
                slot.insert((observation.unit.clone(), observation.value));
            }
            std::collections::btree_map::Entry::Occupied(mut slot) => {
                let current = slot.get().1;
                let replace = if lower_is_worse {
                    observation.value < current
                } else {
                    observation.value > current
                };
                if replace {
                    slot.insert((observation.unit.clone(), observation.value));
                }
            }
        }
    }
    metrics
}

fn build_rule_changes(
    base: Option<&EvaluationReport>,
    target: Option<&EvaluationReport>,
) -> Vec<RuleChange> {
    let base_outcomes = base
        .map(|report| report.rule_outcomes.as_slice())
        .unwrap_or_default();
    let target_outcomes = target
        .map(|report| report.rule_outcomes.as_slice())
        .unwrap_or_default();
    let mut seen: HashSet<&str> = HashSet::new();
    let mut changes = Vec::new();
    for outcome in base_outcomes.iter().chain(target_outcomes.iter()) {
        if !seen.insert(outcome.rule_id.as_str()) {
            continue;
        }
        let base_status = base_outcomes
            .iter()
            .find(|candidate| candidate.rule_id == outcome.rule_id)
            .map(|candidate| candidate.status);
        let target_status = target_outcomes
            .iter()
            .find(|candidate| candidate.rule_id == outcome.rule_id)
            .map(|candidate| candidate.status);
        changes.push(RuleChange {
            rule_id: outcome.rule_id.clone(),
            standard: outcome.standard.clone(),
            clause: outcome.clause.clone(),
            base_status,
            target_status,
        });
    }
    changes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{
        Continuity, Engine, Extreme, Extremes, Junction, Peak, Step, SwmmExtremes,
    };
    use hydro_domain::model::DemandModel;
    use hydro_domain::units::{EpanetFlowUnit, FlowM3S, PSI_PA, PressureUnit};

    fn junction(pressure: f64, delivered: f64) -> Junction {
        Junction {
            pressure,
            required_demand: delivered,
            total_demand: delivered,
            delivered_customer_demand: delivered,
            emitter_flow: 0.0,
            demand_deficit: 0.0,
        }
    }

    #[test]
    fn epanet_facts_convert_pressure_velocity_and_accident_ratio() {
        let facts = Facts {
            engine: Engine::Epanet,
            demand_model: DemandModel::Dda,
            pressure_unit: PressureUnit::Psi,
            flow_unit: EpanetFlowUnit::GPM,
            velocity_unit: "ft/s".into(),
            warnings: vec!["WARNING: System Unbalanced after 3 trials".into()],
            node_ids: vec!["J1".into(), "J2".into()],
            link_ids: vec!["P1".into()],
            steps: vec![
                Step {
                    time_seconds: 0,
                    junctions: vec![junction(50.0, 100.0), junction(60.0, 200.0)],
                },
                Step {
                    time_seconds: 3600,
                    junctions: vec![junction(40.0, 100.0), junction(70.0, 200.0)],
                },
            ],
            report_start_seconds: 0,
            report_step_seconds: 3600,
            report_periods: 2,
            internal: Extremes {
                source: ExtremeSource::InternalStepPeak,
                minimum_pressure: Extreme {
                    index: 1,
                    time_seconds: 3600,
                    value: -1.0,
                },
                maximum_velocity: Extreme {
                    index: 1,
                    time_seconds: 1800,
                    value: 10.0,
                },
            },
            report: Extremes {
                source: ExtremeSource::ReportStepExtreme,
                minimum_pressure: Extreme {
                    index: 1,
                    time_seconds: 0,
                    value: 40.0,
                },
                maximum_velocity: Extreme {
                    index: 1,
                    time_seconds: 0,
                    value: 8.0,
                },
            },
            link_max_velocity: vec![Some(10.0)],
        };
        let capabilities = ModelCapabilities {
            has_1d_network: true,
            has_surface_2d_coupling: false,
            is_calibrated: false,
            water_quality_enabled: false,
            has_ground_elevation_data: false,
            accident_baseline_demand_m3s: Some(FlowM3S(0.05)),
        };
        let input = epanet_facts_to_evaluation_input(
            &facts,
            Ratio(1.0),
            Discipline::WaterSupply,
            ScenarioType::Accident,
            ExecutionStatus::Success,
            capabilities,
        );
        let observation = |key: &str| {
            input
                .observations
                .iter()
                .find(|observation| observation.metric_key == key)
                .unwrap()
        };

        let minimum = observation("water.min_pressure_pa");
        assert_eq!(minimum.value, -PSI_PA);
        assert_eq!(minimum.element_id.as_deref(), Some("J1"));
        assert_eq!(minimum.source, ExtremeSource::InternalStepPeak);

        let maximum = observation("water.max_pressure_pa");
        assert_eq!(maximum.value, 70.0 * PSI_PA);
        assert_eq!(maximum.element_id.as_deref(), Some("J2"));
        assert_eq!(maximum.time_seconds, Some(3600.0));
        assert_eq!(maximum.source, ExtremeSource::ReportStepExtreme);

        let velocity = observation("water.max_velocity_ms");
        assert_eq!(velocity.value, 10.0 * FOOT_M);
        assert_eq!(velocity.element_id.as_deref(), Some("P1"));

        let gallon = 0.003785411784;
        let expected_ratio = (100.0 * gallon / 60.0 + 200.0 * gallon / 60.0) / 0.05;
        let ratios: Vec<f64> = input
            .observations
            .iter()
            .filter(|observation| observation.metric_key == "water.accident_supply_ratio")
            .map(|observation| observation.value)
            .collect();
        assert_eq!(ratios.len(), 2);
        for ratio in ratios {
            assert!((ratio - expected_ratio).abs() < 1e-12);
        }

        let numerical = input.epanet_numerical.as_ref().unwrap();
        assert!(numerical.has_negative_pressure);
        assert!(numerical.has_unconverged_warning);
        assert!(numerical.emitter_excluded_for_customer_demand);
        assert!(input.swmm_numerical.is_none());
    }

    #[test]
    fn swmm_facts_use_relative_depth_and_convert_units() {
        let document = InpDocument::parse(
            "[OPTIONS]\nFLOW_UNITS CFS\n[CONDUITS]\nC1 J1 J2 1000 0.013\n[XSECTIONS]\nC1 CIRCULAR 1.0 0 0 0\n",
        )
        .unwrap();
        let model = SwmmModel::from_document(&document).unwrap();
        assert_eq!(model.xsections.len(), 1);
        let expected_diameter = SwmmFlowUnit::CFS.diameter_to_si(1.0);

        let facts = SwmmFacts {
            engine: Engine::Swmm,
            length_unit: "ft".into(),
            flow_unit: "CFS".into(),
            velocity_unit: "ft/s".into(),
            node_ids: vec!["J1".into(), "J2".into()],
            links: vec![crate::protocol::SwmmLink {
                id: "c1".into(),
                kind: crate::protocol::LinkKind::Conduit,
                conduit: Some(crate::protocol::Geometry {
                    section: "CIRCULAR".into(),
                    y_full: 1.0,
                    a_full: 0.785,
                    barrels: 1,
                    q_full: 2.0,
                }),
            }],
            report_node_ids: Vec::new(),
            report_link_ids: Vec::new(),
            report_periods: 0,
            report_step_seconds: 3600,
            internal_steps: 1,
            internal: SwmmExtremes {
                source: ExtremeSource::InternalStepPeak,
                node_depth: None,
                flooding_rate: None,
                relative_water_depth: Some(Peak {
                    id: "C1".into(),
                    index: 0,
                    time_seconds: 3600.0,
                    value: 0.9,
                }),
                wetted_area_ratio: Some(Peak {
                    id: "C1".into(),
                    index: 0,
                    time_seconds: 3600.0,
                    value: 0.42,
                }),
                flow_capacity_ratio: None,
                velocity: Some(Peak {
                    id: "C1".into(),
                    index: 0,
                    time_seconds: 1800.0,
                    value: 5.0,
                }),
                flow: None,
            },
            report: SwmmExtremes {
                source: ExtremeSource::ReportStepExtreme,
                node_depth: None,
                flooding_rate: None,
                relative_water_depth: None,
                wetted_area_ratio: None,
                flow_capacity_ratio: None,
                velocity: None,
                flow: None,
            },
            continuity: Continuity {
                verification_issue: None,
                runoff_err: Balance::Measured(1.5),
                flow_err: Balance::NotApplicable,
                qual_err: Balance::Measured(-0.25),
                report_runoff: None,
                report_flow: None,
                report_quality: Vec::new(),
                flooding_loss_million: None,
                volume_unit: "MG".into(),
            },
            threads_effective: 1,
            node_max_depth: vec![],
            node_max_flooding: vec![],
            link_max_relative_depth: vec![Some(0.9)],
            link_max_relative_depth_time_seconds: vec![Some(3600.0)],
            link_max_velocity: vec![],
        };
        let capabilities = ModelCapabilities {
            has_1d_network: true,
            has_surface_2d_coupling: false,
            is_calibrated: false,
            water_quality_enabled: true,
            has_ground_elevation_data: false,
            accident_baseline_demand_m3s: None,
        };
        let input = swmm_facts_to_evaluation_input(
            &facts,
            &model,
            Discipline::Drainage,
            ScenarioType::DrainageCheck,
            ExecutionStatus::Success,
            capabilities,
        );
        let observation = |key: &str| {
            input
                .observations
                .iter()
                .find(|observation| observation.metric_key == key)
                .unwrap()
        };

        let depth = observation("drainage.max_relative_water_depth");
        assert_eq!(depth.value, 0.9, "must report h/D, never A/A_full");
        assert_eq!(depth.diameter_mm, Some(expected_diameter));
        assert_eq!(depth.source, ExtremeSource::InternalStepPeak);
        assert!(
            !input
                .observations
                .iter()
                .any(|observation| observation.value == 0.42),
            "wetted area ratio must not be used"
        );

        let velocity = observation("drainage.max_velocity_ms");
        assert_eq!(velocity.value, 5.0 * FOOT_M);

        assert!(
            !input
                .observations
                .iter()
                .any(|o| o.metric_key == "drainage.max_node_flooding_rate_m3s")
        );

        let quality = observation("swmm.quality_continuity_err_pct");
        assert_eq!(quality.value, -0.25);

        let numerical = input.swmm_numerical.as_ref().unwrap();
        assert_eq!(numerical.runoff_err, ContinuityReading::Measured(1.5));
        assert_eq!(numerical.flow_err, ContinuityReading::NotApplicable);
        assert_eq!(numerical.qual_err, ContinuityReading::Measured(-0.25));
        assert!(input.epanet_numerical.is_none());
    }
}
