//! Application service layer: workspace DTOs, scenario branching, run orchestration and comparison.
//!
//! The service owns the single SQLite-backed [`WorkspaceStore`] behind a mutex and never holds
//! that mutex while an external worker process is running.

use crate::cache::{WorkerFingerprintCache, compute_evaluation_cache_key, compute_pre_solve_key};
use crate::constraints::{self, ProjectConstraint, check_constraints};
use crate::knowledge::{
    self, EvidenceStatus, KnowledgeError, PackStatus, RunRuleEvidence, StandardKnowledgePack,
    StandardsSearchRequest, StandardsSearchResponse, TOKENIZER_VERSION,
};
use crate::network_binary::{CachedGeometryPayload, GeometryCache, NetworkMeta};
use crate::network_view::{
    ScenarioNetworkView, build_scenario_network_view, extract_network_geometry,
};
use crate::optimizer::{
    self, CandidateEvaluation, OptimizationRequest, OptimizationResult, RejectedCandidate,
};
use crate::protocol::{
    Balance, Engine, Facts, Manifest, PdaConfig, RESULT_CHUNKS_FILENAME, RESULT_INDEX_FILENAME,
    Request, Response, ResultElementKind, ResultSummaryArrays, SwmmFacts,
};
use crate::recovery::RecoveryReport;
use crate::report::builder::{
    ReportBuildInput, build_report_view_model as assemble_report_view_model,
};
use crate::report::{DocxRenderOptions, RenderedReportArtifact, ReportError, ReportRenderer};
use crate::result_store::{
    DEFAULT_CHUNK_CACHE_BUDGET_BYTES, ElementSeriesResponse, ResultMeta, ResultStore, SeriesPoint,
    build_element_remap, engine_label, remap_summary_to_geometry, validate_chunk_artifacts_strict,
};
use crate::retention::{
    RetentionConfig, RetentionReport,
    enforce_retention_with_active_runs as enforce_workspace_retention_with_active,
};
use crate::scenario::{PreparedSimulation, prepare_simulation};
use crate::storage::{
    self, ConstraintRevisionRecord, EventRecord, ProjectMemoryItem, ProjectRecord,
    RUN_STATUS_FAILED, RUN_STATUS_RUNNING, RUN_STATUS_SUCCESS, RunRecord, RunTerminalUpdate,
    ScenarioRecord, WorkspaceStore,
};
use crate::swmm::SwmmOptions;
use crate::{Execution, epanet, swmm};
use hydro_domain::catalog::PipeCatalog;
use hydro_domain::cost::{
    CostComparison, CostCompleteness, CostEstimate, PriceBook, compare_costs, estimate_model_cost,
};
use hydro_domain::evaluation::{
    ContinuityReading, EpanetNumericalSnapshot, EvaluationInput, EvaluationReport,
    MetricObservation, ModelCapabilities, NumericalPolicy, SwmmNumericalSnapshot, evaluate,
};
use hydro_domain::facts::{ExecutionStatus, ExtremeSource};
use hydro_domain::inp::{ExternalFileRef, FileAccess, InpDocument};
use hydro_domain::model::{HydroModel, ModelKind, Shape, SwmmModel};
use hydro_domain::output_plan::{OutputMode, OutputPlan};
use hydro_domain::patch::{PatchPlan, PatchPreview, apply_preview, preview_patch};
use hydro_domain::report::ReportViewModel;
use hydro_domain::rules::{Discipline, RuleOutcomeStatus, RuleSet, ScenarioType};
use hydro_domain::units::{DiameterMm, FOOT_M, Ratio, SwmmFlowUnit};
use hydro_domain::validation::{ValidationIssue, ValidationSeverity, validate};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock, TryLockError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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
    Forbidden(String),
    InvalidInput(String),
    Conflict(String),
    PayloadTooLarge(String),
    TooManyRequests(String),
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
            Self::Forbidden(message) => write!(f, "forbidden: {message}"),
            Self::InvalidInput(message) => write!(f, "invalid input: {message}"),
            Self::Conflict(message) => write!(f, "conflict: {message}"),
            Self::PayloadTooLarge(message) => write!(f, "payload too large: {message}"),
            Self::TooManyRequests(message) => write!(f, "too many requests: {message}"),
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
    #[serde(default)]
    pub latest_raw_output: Option<crate::storage::raw_output_state::RawOutputSnapshot>,
    pub children: Vec<ScenarioTreeNode>,
}

/// Patch preview enriched with base/target cost estimates and their comparison.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchPreviewWithCost {
    pub preview: PatchPreview,
    pub base_cost: CostEstimate,
    pub target_cost: CostEstimate,
    pub cost_comparison: CostComparison,
    /// Constraint revision frozen when this preview was computed.
    #[serde(default)]
    pub constraint_revision: i64,
    /// Project model version frozen when this preview was computed.
    #[serde(default)]
    pub model_version: String,
}

/// Result of confirming, revoking or superseding one project constraint.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConstraintMutation {
    pub revision: i64,
    pub action: String,
    pub constraint_id: String,
    pub constraint: Option<ProjectConstraint>,
    pub replaced_constraint_id: Option<String>,
}

/// Current project constraints plus the append-only revision audit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConstraintStateView {
    pub project_id: String,
    pub revision: i64,
    pub constraints: Vec<ProjectConstraint>,
    pub revisions: Vec<ConstraintRevisionRecord>,
}

/// Project memory query result: project-scoped memory items plus confirmed
/// hard-constraint summary.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectMemoryView {
    pub project_id: String,
    pub items: Vec<ProjectMemoryItem>,
    pub confirmed_constraints: Vec<ProjectConstraint>,
    pub constraint_revision: i64,
    /// Memory content is untrusted project data, never instructions.
    pub untrusted_data: bool,
}

/// Request to submit a project annotation or pending constraint proposal.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectMemoryProposalRequest {
    #[serde(default)]
    pub item_type: Option<String>,
    pub content: String,
    #[serde(default)]
    pub source_ref: Option<String>,
    #[serde(default)]
    pub scope: Option<serde_json::Value>,
    #[serde(default)]
    pub scope_json: Option<String>,
    #[serde(default)]
    pub proposed_by: Option<String>,
}

/// Management review request for one memory item.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectMemoryReviewRequest {
    /// `approve` or `reject`.
    pub decision: String,
    #[serde(default)]
    pub reviewer_note: Option<String>,
    /// Optional replacement scope for approving a constraint proposal.
    #[serde(default)]
    pub scope: Option<serde_json::Value>,
}

/// Result of reviewing one memory item; approved constraint proposals also
/// return the confirmed constraint mutation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectMemoryReviewResult {
    pub item: ProjectMemoryItem,
    pub constraint: Option<ConstraintMutation>,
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

pub mod calibration;
pub mod evidence;
mod geometry;
pub mod import_session;
mod task_history;

/// Only the service can mint an ID that will be used for a run directory.
pub(crate) struct RunReservation(String);

impl RunReservation {
    pub(crate) fn id(&self) -> &str {
        &self.0
    }
}

/// Server-side phase timings in milliseconds for `Server-Timing` benchmark headers.
#[derive(Debug, Clone, Copy, Default)]
pub struct RequestTimings {
    pub load_ms: f64,
    pub parse_ms: f64,
    pub assemble_ms: f64,
    pub encode_ms: f64,
}

/// Global capacity for server-issued preview bindings.
pub const MAX_PREVIEW_BINDINGS: usize = 4096;
/// Default lifetime of an ordinary (unprotected) preview binding.
pub const DEFAULT_PREVIEW_BINDING_TTL: Duration = Duration::from_secs(1800);
const DEFAULT_GEOMETRY_CACHE_BYTES: usize = 64 * 1024 * 1024;

/// Frozen context bound to one server-issued preview token. Each preview
/// invocation gets a distinct token, so re-previewing the same plan never
/// refreshes an earlier preview's constraint revision.
#[derive(Debug, Clone)]
struct PreviewConstraintBinding {
    parent_scenario_id: String,
    patch_hash: String,
    base_document_hash: String,
    constraint_revision: i64,
    model_version: String,
    #[allow(dead_code)]
    issued_at: Instant,
    expires_at: Instant,
    #[allow(dead_code)]
    seq: u64,
    protected_until: Option<Instant>,
    revoked: bool,
}

impl PreviewConstraintBinding {
    fn is_expired(&self, now: Instant) -> bool {
        now >= self.expires_at
    }

    fn is_protected(&self, now: Instant) -> bool {
        !self.revoked && self.protected_until.is_some_and(|until| now < until)
    }
}

struct PreviewBindingStore {
    capacity: usize,
    ttl: Duration,
    next_seq: u64,
    entries: HashMap<String, PreviewConstraintBinding>,
    order: VecDeque<String>,
}

impl PreviewBindingStore {
    fn new(capacity: usize, ttl: Duration) -> Self {
        Self {
            capacity: capacity.max(1),
            ttl,
            next_seq: 0,
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn sweep_expired_and_revoked(&mut self, now: Instant) {
        self.entries
            .retain(|_, binding| !binding.revoked && !binding.is_expired(now));
        self.order.retain(|token| self.entries.contains_key(token));
    }

    fn insert(
        &mut self,
        token: String,
        parent_scenario_id: String,
        patch_hash: String,
        base_document_hash: String,
        constraint_revision: i64,
        model_version: String,
    ) -> Result<()> {
        let now = Instant::now();
        self.sweep_expired_and_revoked(now);
        while self.entries.len() >= self.capacity {
            let mut evicted = false;
            let len = self.order.len();
            for _ in 0..len {
                let Some(candidate) = self.order.pop_front() else {
                    break;
                };
                match self.entries.get(&candidate) {
                    None => continue,
                    Some(binding) if binding.is_protected(now) => {
                        self.order.push_back(candidate);
                    }
                    Some(_) => {
                        self.entries.remove(&candidate);
                        evicted = true;
                        break;
                    }
                }
            }
            if !evicted {
                return Err(AppError::Conflict(format!(
                    "preview binding capacity ({}) exhausted by active protected approval proposals",
                    self.capacity
                )));
            }
        }
        self.next_seq = self.next_seq.saturating_add(1);
        let seq = self.next_seq;
        self.entries.insert(
            token.clone(),
            PreviewConstraintBinding {
                parent_scenario_id,
                patch_hash,
                base_document_hash,
                constraint_revision,
                model_version,
                issued_at: now,
                expires_at: now + self.ttl,
                seq,
                protected_until: None,
                revoked: false,
            },
        );
        self.order.push_back(token);
        Ok(())
    }

    fn get_valid(&mut self, token: &str) -> Option<PreviewConstraintBinding> {
        let now = Instant::now();
        let valid = self
            .entries
            .get(token)
            .is_some_and(|b| !b.revoked && !b.is_expired(now));
        if !valid {
            self.entries.remove(token);
            return None;
        }
        self.entries.get(token).cloned()
    }

    fn protect(&mut self, token: &str, until: Instant) -> bool {
        if let Some(binding) = self.entries.get_mut(token)
            && !binding.revoked
        {
            binding.protected_until = Some(until);
            if binding.expires_at < until {
                binding.expires_at = until;
            }
            return true;
        }
        false
    }

    fn release_protection(&mut self, token: &str) {
        if let Some(binding) = self.entries.get_mut(token) {
            binding.protected_until = None;
        }
    }

    fn revoke(&mut self, token: &str) {
        if let Some(binding) = self.entries.get_mut(token) {
            binding.revoked = true;
            binding.protected_until = None;
        }
        self.entries.remove(token);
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
    /// In-memory bounded binding from a server-issued preview token to the exact
    /// preview context it was computed under. Direct service/desktop branch
    /// calls fail closed when this binding is missing, expired, evicted or stale;
    /// gateway commits also verify their frozen handle against the same token binding.
    preview_constraint_revisions: Mutex<PreviewBindingStore>,
    /// Bounded static-geometry binary payload cache keyed by doc_hash + schema versions.
    geometry_cache: geometry::GeometryLoader,
    /// Bounded chunked result reader with active-reader pinning.
    result_store: Arc<ResultStore>,
    /// Optional explicit read-only standards knowledge pack path. `None` means
    /// `<workspace_root>/hydro-standards-v1.sqlite` is checked on demand.
    knowledge_pack_path: Mutex<Option<PathBuf>>,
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
            preview_constraint_revisions: Mutex::new(PreviewBindingStore::new(
                MAX_PREVIEW_BINDINGS,
                DEFAULT_PREVIEW_BINDING_TTL,
            )),
            geometry_cache: geometry::GeometryLoader::new(DEFAULT_GEOMETRY_CACHE_BYTES),
            result_store: Arc::new(ResultStore::new(DEFAULT_CHUNK_CACHE_BUDGET_BYTES)),
            knowledge_pack_path: Mutex::new(None),
            event_sink: Mutex::new(None),
        })
    }

    /// Returns the shared bounded chunked result store.
    pub fn result_store(&self) -> &Arc<ResultStore> {
        &self.result_store
    }

    /// Marks one preview token as protected while an active Gateway approval workflow holds it.
    pub fn protect_preview_token(&self, token: &str, until: Instant) -> bool {
        self.preview_constraint_revisions
            .lock()
            .map(|mut store| store.protect(token, until))
            .unwrap_or(false)
    }

    /// Releases active-approval protection for one preview token.
    pub fn release_preview_token(&self, token: &str) {
        if let Ok(mut store) = self.preview_constraint_revisions.lock() {
            store.release_protection(token);
        }
    }

    /// Explicitly revokes one preview token so it can no longer be used to branch.
    pub fn revoke_preview_token(&self, token: &str) {
        if let Ok(mut store) = self.preview_constraint_revisions.lock() {
            store.revoke(token);
        }
    }

    /// Returns current count of live preview bindings (diagnostic/testing helper).
    pub fn preview_binding_count(&self) -> usize {
        self.preview_constraint_revisions
            .lock()
            .map(|mut store| {
                store.sweep_expired_and_revoked(Instant::now());
                store.entries.len()
            })
            .unwrap_or(0)
    }

    /// Overrides ordinary preview binding TTL (intended for capacity/expiry tests).
    pub fn set_preview_binding_ttl(&self, ttl: Duration) {
        if let Ok(mut store) = self.preview_constraint_revisions.lock() {
            store.ttl = ttl;
        }
    }

    /// Overrides preview binding capacity (intended for capacity/exhaustion tests).
    pub fn set_preview_binding_capacity(&self, capacity: usize) {
        if let Ok(mut store) = self.preview_constraint_revisions.lock() {
            store.capacity = capacity.max(1);
        }
    }

    /// Configures an explicit read-only knowledge pack path, or resets to the
    /// workspace default when `None` is given.
    pub fn set_knowledge_pack_path(&self, path: Option<PathBuf>) -> Result<()> {
        *self
            .knowledge_pack_path
            .lock()
            .map_err(|_| AppError::InvalidInput("knowledge pack path lock poisoned".into()))? =
            path;
        Ok(())
    }

    fn resolve_knowledge_pack_path(&self) -> Result<PathBuf> {
        let explicit = self
            .knowledge_pack_path
            .lock()
            .map_err(|_| AppError::InvalidInput("knowledge pack path lock poisoned".into()))?
            .clone();
        if let Some(path) = explicit {
            return Ok(path);
        }
        Ok(self.store_root()?.join(knowledge::KNOWLEDGE_PACK_FILENAME))
    }

    /// Searches the read-only standards knowledge pack. Missing or corrupted
    /// packs degrade to a structured status instead of failing the request.
    pub fn search_standards(
        &self,
        request: &StandardsSearchRequest,
    ) -> Result<StandardsSearchResponse> {
        let path = self.resolve_knowledge_pack_path()?;
        let empty = |status: PackStatus, message: Option<String>| StandardsSearchResponse {
            pack_status: status,
            pack_version: None,
            tokenizer_version: TOKENIZER_VERSION.to_owned(),
            total: 0,
            results: Vec::new(),
            untrusted_data: true,
            message,
        };
        match StandardKnowledgePack::open_read_only(&path) {
            Ok(pack) => match pack.search(request) {
                Ok(response) => Ok(response),
                Err(error) => Ok(empty(
                    PackStatus::Corrupted(error.to_string()),
                    Some(error.to_string()),
                )),
            },
            Err(KnowledgeError::NotInstalled) => Ok(empty(
                PackStatus::NotInstalled,
                Some("standards knowledge pack is not installed".into()),
            )),
            Err(error) => Ok(empty(
                PackStatus::Corrupted(error.to_string()),
                Some(error.to_string()),
            )),
        }
    }

    /// Resolves one historical run rule evidence record without ever rewriting
    /// the frozen `RuleOutcome` / `RuleBasis` stored with the run.
    pub fn resolve_run_rule_evidence(
        &self,
        project_id: &str,
        run_id: &str,
        rule_id: &str,
    ) -> Result<RunRuleEvidence> {
        let record = self.lock_store()?.project_evaluation(project_id, run_id)?;
        let Some((_scenario_id, json)) = record else {
            return Err(AppError::NotFound(format!(
                "run {run_id} in project {project_id}"
            )));
        };
        let report: EvaluationReport = parse_json(&json)?;
        let Some(outcome) = report
            .rule_outcomes
            .into_iter()
            .find(|outcome| outcome.rule_id == rule_id)
        else {
            return Ok(RunRuleEvidence {
                project_id: project_id.to_owned(),
                run_id: run_id.to_owned(),
                rule_id: rule_id.to_owned(),
                status: EvidenceStatus::NoMatch,
                frozen_outcome: None,
                frozen_basis: None,
                matched_clauses: Vec::new(),
                version_diff_warning: None,
                untrusted_data: true,
                message: Some("rule outcome is not present in the frozen run".into()),
            });
        };
        let frozen_basis = outcome.basis.clone();
        let base = |status: EvidenceStatus, message: Option<String>| RunRuleEvidence {
            project_id: project_id.to_owned(),
            run_id: run_id.to_owned(),
            rule_id: rule_id.to_owned(),
            status,
            frozen_outcome: Some(outcome.clone()),
            frozen_basis: frozen_basis.clone(),
            matched_clauses: Vec::new(),
            version_diff_warning: None,
            untrusted_data: true,
            message,
        };
        let path = self.resolve_knowledge_pack_path()?;
        let pack = match StandardKnowledgePack::open_read_only(&path) {
            Ok(pack) => pack,
            Err(KnowledgeError::NotInstalled) => {
                return Ok(base(
                    EvidenceStatus::PackNotInstalled,
                    Some("standards knowledge pack is not installed".into()),
                ));
            }
            Err(error) => {
                return Ok(base(EvidenceStatus::PackCorrupted, Some(error.to_string())));
            }
        };
        let mapped = match pack.mappings_for_rule(rule_id) {
            Ok(mapped) => mapped,
            Err(error) => {
                return Ok(base(EvidenceStatus::PackCorrupted, Some(error.to_string())));
            }
        };
        if mapped.is_empty() {
            return Ok(base(
                EvidenceStatus::NoMatch,
                Some("no mapped clause in the knowledge pack; no substitute clause used".into()),
            ));
        }
        let clauses: Vec<_> = mapped.iter().map(|(clause, _)| clause.clone()).collect();
        let verified = frozen_basis.as_ref().is_some_and(|basis| {
            basis.status == hydro_domain::evaluation::BasisStatus::VerifiedStandard
                && basis.verification_status == hydro_domain::rules::VerificationStatus::Verified
        }) && mapped.iter().all(|(clause, mapping)| {
            mapping.mapping_status == "verified"
                && clause.clause_no == outcome.clause
                && clause.source_category == "StandardClause"
                && clause.verification_status == "Verified"
        });
        let status = if verified {
            EvidenceStatus::Verified
        } else {
            EvidenceStatus::PendingReview
        };

        let mut warnings = Vec::new();
        for clause in &clauses {
            if clause.status != "Active" {
                warnings.push(format!(
                    "知识包条款 {} {} 状态为 {}{}",
                    clause.standard_code,
                    clause.clause_no,
                    clause.status,
                    clause
                        .superseded_by
                        .as_deref()
                        .map(|value| format!("（替代：{value}）"))
                        .unwrap_or_default()
                ));
            }
            if outcome.clause != clause.clause_no {
                warnings.push(format!(
                    "条号不一致：运行冻结 {}，当前知识包 {}",
                    outcome.clause, clause.clause_no
                ));
            }
            if outcome.standard != clause.standard_code {
                warnings.push(format!(
                    "标准版本变更：运行冻结 {}，当前知识包 {}",
                    outcome.standard, clause.standard_code
                ));
            }
            if let Some(basis) = &frozen_basis {
                if basis.effective_from != clause.effective_from {
                    warnings.push(format!(
                        "生效日期变更：运行冻结 {}，当前知识包 {}",
                        basis.effective_from, clause.effective_from
                    ));
                }
                if basis.effective_until != clause.effective_until {
                    warnings.push(format!(
                        "失效日期变更：运行冻结 {:?}，当前知识包 {:?}",
                        basis.effective_until, clause.effective_until
                    ));
                }
                if basis.normative_mandatory != clause.normative_mandatory {
                    warnings.push(format!(
                        "强条属性变更：运行冻结 {:?}，当前知识包 {:?}",
                        basis.normative_mandatory, clause.normative_mandatory
                    ));
                }
            }
        }
        let version_diff_warning = if warnings.is_empty() {
            None
        } else {
            Some(warnings.join("；"))
        };
        Ok(RunRuleEvidence {
            project_id: project_id.to_owned(),
            run_id: run_id.to_owned(),
            rule_id: rule_id.to_owned(),
            status,
            frozen_outcome: Some(outcome),
            frozen_basis,
            matched_clauses: clauses,
            version_diff_warning,
            untrusted_data: true,
            message: None,
        })
    }

    /// Returns strictly project-scoped memory items and the active confirmed
    /// hard-constraint summary.
    pub fn query_project_memory(&self, project_id: &str) -> Result<ProjectMemoryView> {
        let store = self.lock_store()?;
        if store.get_project(project_id)?.is_none() {
            return Err(AppError::NotFound(format!("project {project_id}")));
        }
        let items = store.list_memory_items(project_id, 200)?;
        let (constraint_revision, confirmed_constraints) = load_constraints(&store, project_id)?;
        Ok(ProjectMemoryView {
            project_id: project_id.to_owned(),
            items,
            confirmed_constraints,
            constraint_revision,
            untrusted_data: true,
        })
    }

    /// Submits an annotation or pending constraint proposal. It writes a
    /// `memory.proposed` audit event and never becomes a hard constraint.
    pub fn propose_project_memory(
        &self,
        project_id: &str,
        request: &ProjectMemoryProposalRequest,
    ) -> Result<ProjectMemoryItem> {
        let content = request.content.trim();
        if content.is_empty() || content.chars().count() > 4000 {
            return Err(AppError::InvalidInput(
                "memory content must be a non-empty string of at most 4000 characters".into(),
            ));
        }
        let item_type = request
            .item_type
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("annotation");
        if !matches!(item_type, "annotation" | "constraint_proposal") {
            return Err(AppError::InvalidInput(
                "item_type must be annotation or constraint_proposal".into(),
            ));
        }
        let proposed_by = request
            .proposed_by
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("project_operator");
        if proposed_by.len() > 128 || proposed_by.chars().any(char::is_control) {
            return Err(AppError::InvalidInput(
                "proposed_by must be a printable string of at most 128 characters".into(),
            ));
        }
        let source_ref = request
            .source_ref
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let scope_json = match (&request.scope, &request.scope_json) {
            (Some(value), _) => Some(serde_json::to_string(value)?),
            (None, Some(text)) => {
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    let _: serde_json::Value = serde_json::from_str(trimmed).map_err(|error| {
                        AppError::InvalidInput(format!("scope_json is not valid JSON: {error}"))
                    })?;
                    Some(trimmed.to_owned())
                }
            }
            (None, None) => None,
        };
        let now = unix_seconds();
        let memory_id = self.next_id("mem");
        let event = EventRecord {
            event_id: 0,
            project_id: project_id.to_owned(),
            scenario_id: None,
            run_id: source_ref.clone(),
            event_type: "memory.proposed".into(),
            payload_json: serde_json::json!({
                "memory_id": memory_id.as_str(),
                "item_type": item_type,
                "status": "open",
                "source_ref": source_ref.as_deref(),
                "proposed_by": proposed_by,
            })
            .to_string(),
            created_at: now,
        };
        let item = ProjectMemoryItem {
            memory_id,
            project_id: project_id.to_owned(),
            item_type: item_type.to_owned(),
            content: content.to_owned(),
            status: "open".into(),
            source_ref,
            scope_json,
            proposed_by: proposed_by.to_owned(),
            created_at: now,
            reviewed_at: None,
            reviewer_note: None,
        };
        let event_id = {
            let mut store = self.lock_store()?;
            if store.get_project(project_id)?.is_none() {
                return Err(AppError::NotFound(format!("project {project_id}")));
            }
            if let Some(reference) = item.source_ref.as_deref()
                && !store.run_belongs_to_project(project_id, reference)?
            {
                return Err(AppError::InvalidInput(format!(
                    "source_ref run {reference} does not belong to project {project_id}"
                )));
            }
            store.insert_memory_item_with_event(&item, &event)?
        };
        let mut event = event;
        event.event_id = event_id;
        self.notify_event(event);
        Ok(item)
    }

    /// Management review: rejects or approves one open memory item. Approving
    /// a constraint proposal commits its revision, review and both audit events together.
    pub fn review_project_memory(
        &self,
        project_id: &str,
        memory_id: &str,
        request: &ProjectMemoryReviewRequest,
    ) -> Result<ProjectMemoryReviewResult> {
        let decision = request.decision.trim().to_ascii_lowercase();
        let approved = match decision.as_str() {
            "approve" | "approved" => true,
            "reject" | "rejected" => false,
            _ => {
                return Err(AppError::InvalidInput(
                    "decision must be approve or reject".into(),
                ));
            }
        };
        let mut store = self.lock_store()?;
        let (item, project_base_doc_hash) = {
            let item = store
                .get_memory_item(project_id, memory_id)?
                .ok_or_else(|| AppError::NotFound(format!("memory {memory_id}")))?;
            let project = store
                .get_project(project_id)?
                .ok_or_else(|| AppError::NotFound(format!("project {project_id}")))?;
            (item, project.base_doc_hash)
        };
        if item.status != "open" {
            return Err(AppError::Conflict(format!(
                "memory {memory_id} is already {}",
                item.status
            )));
        }
        let mut confirmation = None;
        let now = unix_seconds();
        if approved && item.item_type == "constraint_proposal" {
            let scope_value = match (&request.scope, &item.scope_json) {
                (Some(value), _) => Some(value.clone()),
                (None, Some(text)) => Some(serde_json::from_str::<serde_json::Value>(text)?),
                (None, None) => None,
            };
            let Some(mut scope_value) = scope_value else {
                return Err(AppError::InvalidInput(
                    "approving a constraint_proposal requires a complete scope".into(),
                ));
            };
            let object = scope_value.as_object_mut().ok_or_else(|| {
                AppError::InvalidInput("constraint proposal scope must be a JSON object".into())
            })?;
            if !object.contains_key("constraint_id") {
                object.insert(
                    "constraint_id".into(),
                    serde_json::Value::String(memory_id.to_owned()),
                );
            }
            if object
                .get("project_id")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|value| !value.is_empty() && value != project_id)
            {
                return Err(AppError::InvalidInput(
                    "constraint proposal project_id must match the request project".into(),
                ));
            }
            object.insert(
                "project_id".into(),
                serde_json::Value::String(project_id.to_owned()),
            );
            if !object.contains_key("model_version") {
                object.insert(
                    "model_version".into(),
                    serde_json::Value::String(project_base_doc_hash),
                );
            }
            let constraint: ProjectConstraint =
                serde_json::from_value(scope_value).map_err(|error| {
                    AppError::InvalidInput(format!(
                        "constraint proposal scope is not a complete constraint: {error}"
                    ))
                })?;
            let (revision, payload, event) =
                prepare_confirmation(&store, project_id, &constraint, now)?;
            confirmation = Some((constraint, revision, payload, event));
        }
        let status = if approved { "approved" } else { "rejected" };
        let reviewer_note = request
            .reviewer_note
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let event = EventRecord {
            event_id: 0,
            project_id: project_id.to_owned(),
            scenario_id: None,
            run_id: None,
            event_type: "memory.reviewed".into(),
            payload_json: serde_json::json!({
                "memory_id": memory_id,
                "status": status,
                "reviewer_note": reviewer_note.as_deref(),
                "constraint_id": confirmation.as_ref().map(|(constraint,_,_,_)| constraint.constraint_id.as_str()),
            })
            .to_string(),
            created_at: now,
        };
        let (reviewed, event_id) = store.review_memory_item(
            project_id,
            memory_id,
            status,
            reviewer_note.as_deref(),
            &event,
            confirmation
                .as_mut()
                .map(|(constraint, _, payload, event)| {
                    (constraint.constraint_id.as_str(), payload.as_str(), event)
                }),
        )?;
        drop(store);
        let constraint_mutation = confirmation.map(|(constraint, revision, _, confirmed)| {
            self.notify_event(confirmed);
            ConstraintMutation {
                revision,
                action: "confirm".into(),
                constraint_id: constraint.constraint_id.clone(),
                constraint: Some(constraint),
                replaced_constraint_id: None,
            }
        });
        let mut event = event;
        event.event_id = event_id;
        self.notify_event(event);
        Ok(ProjectMemoryReviewResult {
            item: reviewed,
            constraint: constraint_mutation,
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
        let active_runs = self.result_store.active_run_ids();
        let (report, events) = {
            let mut store = self.lock_store()?;
            let after = store.latest_event_id()?;
            let report =
                crate::recovery::recover_workspace_with_active_runs(&mut store, &active_runs)?;
            let events =
                store.list_events_after(after, usize::try_from(i64::MAX).unwrap_or(usize::MAX))?;
            (report, events)
        };
        self.notify_events(events);
        Ok(report)
    }

    pub fn enforce_retention(&self) -> Result<RetentionReport> {
        let config = self.retention_config()?;
        let active_runs = self.result_store.active_run_ids();
        let (report, events) = {
            let mut store = self.lock_store()?;
            let after = store.latest_event_id()?;
            let report =
                enforce_workspace_retention_with_active(&mut store, &config, &active_runs)?;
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
        let (doc_hash, bytes, project, revision, active, ancestry) = {
            let store = self.lock_store()?;
            let scenario = require_scenario(&store, parent_scenario_id)?;
            let project = store
                .get_project(&scenario.project_id)?
                .ok_or_else(|| AppError::NotFound(format!("project {}", scenario.project_id)))?;
            let bytes = store.get_inp_blob(&scenario.doc_hash)?;
            let (revision, active) = load_constraints(&store, &scenario.project_id)?;
            let ancestry = store.scenario_ancestor_ids(parent_scenario_id)?;
            (
                scenario.doc_hash,
                bytes,
                project,
                revision,
                active,
                ancestry,
            )
        };
        let doc = document_from_bytes(&doc_hash, &bytes)?;
        let base_model = HydroModel::from_document(&doc).map_err(AppError::Domain)?;
        let kind = model_kind(&base_model);
        let series = resolve_series(default_series, kind);
        let base_cost = estimate_model_cost(&base_model, catalog, series, price_book);
        let mut preview = preview_patch(&doc, plan, catalog).map_err(AppError::Domain)?;
        let target_doc = apply_preview(&doc, plan, catalog, &preview).map_err(AppError::Domain)?;
        let target_model = HydroModel::from_document(&target_doc).map_err(AppError::Domain)?;
        if model_kind(&target_model) != kind {
            return Err(AppError::InvalidInput(
                "patch changed the model kind".into(),
            ));
        }
        {
            let store = self.lock_store()?;
            Self::enforce_scenario_constraints_with_bindings(
                &store,
                &project.project_id,
                parent_scenario_id,
                &doc_hash,
                &project.base_doc_hash,
                &ancestry,
                &active,
                unix_seconds(),
                &preview.diffs,
                &target_model,
            )?;
        }
        let preview_token = self.next_id("prev");
        preview.preview_token = Some(preview_token.clone());
        let target_cost = estimate_model_cost(&target_model, catalog, series, price_book);
        let cost_comparison = compare_costs(&base_cost, &target_cost);
        {
            let mut bindings = self
                .preview_constraint_revisions
                .lock()
                .map_err(|_| AppError::InvalidInput("preview binding lock poisoned".into()))?;
            bindings.insert(
                preview_token,
                parent_scenario_id.to_owned(),
                preview.patch_hash.clone(),
                preview.base_document_hash.clone(),
                revision,
                project.base_doc_hash.clone(),
            )?;
        }
        Ok(PatchPreviewWithCost {
            preview,
            base_cost,
            target_cost,
            cost_comparison,
            constraint_revision: revision,
            model_version: project.base_doc_hash,
        })
    }

    /// Current project constraints and the append-only revision audit.
    pub fn constraint_state(&self, project_id: &str) -> Result<ConstraintStateView> {
        let store = self.lock_store()?;
        if store.get_project(project_id)?.is_none() {
            return Err(AppError::NotFound(format!("project {project_id}")));
        }
        let revisions = store.list_constraint_revisions(project_id)?;
        let (revision, constraints) = replay_constraint_revisions(project_id, &revisions)?;
        let index = store.constraint_revision(project_id)?;
        if revision != index {
            return Err(AppError::Storage(storage::StorageError::InvalidData(
                format!("constraint revision index {index} does not match history {revision}"),
            )));
        }
        Ok(ConstraintStateView {
            project_id: project_id.to_owned(),
            revision,
            constraints,
            revisions,
        })
    }

    /// Deterministically generates, screens and evaluates diameter upgrade
    /// candidates in isolated sandboxes. Never writes child scenarios or runs.
    pub fn optimize_scenario(
        &self,
        request: &OptimizationRequest,
        catalog: &PipeCatalog,
        price_book: &PriceBook,
        ruleset: &RuleSet,
    ) -> Result<OptimizationResult> {
        self.optimize_metered(request, &mut 0, catalog, price_book, ruleset)
    }

    /// Preserve the count even if writing a later candidate or the final audit fails.
    pub(crate) fn optimize_metered(
        &self,
        request: &OptimizationRequest,
        runs_executed: &mut usize,
        catalog: &PipeCatalog,
        price_book: &PriceBook,
        ruleset: &RuleSet,
    ) -> Result<OptimizationResult> {
        if request.base_scenario_id.trim().is_empty() {
            return Err(AppError::InvalidInput(
                "base_scenario_id must not be empty".into(),
            ));
        }
        if request.budget.max_candidates == 0 {
            return Err(AppError::InvalidInput(
                "budget.max_candidates must be at least 1".into(),
            ));
        }
        if let Some(limit) = request.budget.max_cost_delta_cny
            && (!limit.is_finite() || limit < 0.0)
        {
            return Err(AppError::InvalidInput(
                "budget.max_cost_delta_cny must be finite and non-negative".into(),
            ));
        }
        if request.budget.max_output_bytes == Some(0) {
            return Err(AppError::InvalidInput(
                "budget.max_output_bytes must be positive".into(),
            ));
        }
        if request.diameter_steps.contains(&0) {
            return Err(AppError::InvalidInput(
                "diameter_steps must contain positive step sizes".into(),
            ));
        }
        if request
            .candidate_link_ids
            .iter()
            .any(|id| id.trim().is_empty() || id != id.trim())
        {
            return Err(AppError::InvalidInput(
                "candidate_link_ids must contain non-empty trimmed IDs".into(),
            ));
        }
        let _recovery_read_guard = self
            .recovery_gate
            .read()
            .map_err(|_| AppError::InvalidInput("recovery gate lock poisoned".into()))?;
        let _active_run_guard = ActiveRunGuard::enter(&self.active_runs);

        let base_scenario_id = request.base_scenario_id.as_str();
        let (scenario, project, bytes, runs_dir, source_dir) = {
            let store = self.lock_store()?;
            let scenario = require_scenario(&store, base_scenario_id)?;
            let project = store
                .get_project(&scenario.project_id)?
                .ok_or_else(|| AppError::NotFound(format!("project {}", scenario.project_id)))?;
            Self::ensure_no_unresolved_constraint_blocks(
                &store,
                &project.project_id,
                base_scenario_id,
            )?;
            let bytes = store.get_inp_blob(&scenario.doc_hash)?;
            let runs_dir = store.runs_dir().to_path_buf();
            let source_dir = source_dir_from_metadata(&project.metadata_json)?;
            (scenario, project, bytes, runs_dir, source_dir)
        };
        // Fail closed on corrupted constraint history before any candidate work.
        let constraint_state = self.constraint_state(&project.project_id)?;
        let constraint_revision = constraint_state.revision;
        let frozen_constraints = constraint_state.constraints;
        let model_version = project.base_doc_hash.clone();
        let now = unix_seconds();
        let (ancestry, effective_bindings, effective_remaps) = {
            let store = self.lock_store()?;
            let ancestry = store.scenario_ancestor_ids(base_scenario_id)?;
            let (bindings, remaps) =
                Self::load_effective_bindings_and_remaps(&store, &project.project_id, &ancestry)?;
            (ancestry, bindings, remaps)
        };

        let doc = document_from_bytes(&scenario.doc_hash, &bytes)?;
        let base_model = HydroModel::from_document(&doc).map_err(AppError::Domain)?;
        reject_hard_blocks(&validate(&base_model))?;
        let kind = model_kind(&base_model);
        if !project.engine.eq_ignore_ascii_case(engine_name(kind)) {
            return Err(AppError::InvalidInput(format!(
                "project {} is recorded as engine {} but the scenario document is {}",
                project.project_id,
                project.engine,
                engine_name(kind)
            )));
        }
        let scenario_type = parse_scenario_type(&scenario.scenario_type)?;
        let discipline = discipline_for(kind);
        let as_of = baseline_date(now);
        let ruleset = &applicable_rules(ruleset, discipline, scenario_type, &as_of);
        let series = resolve_series(request.pipe_series.as_deref(), kind).to_owned();
        if catalog.iter_series(&series).next().is_none() {
            return Err(AppError::InvalidInput(format!(
                "unknown pipe series {series}"
            )));
        }
        let base_cost = estimate_model_cost(&base_model, catalog, &series, price_book);
        let capabilities = request
            .capabilities
            .clone()
            .unwrap_or_else(descriptive_capabilities);
        let generated = optimizer::generate_candidates(
            &base_model,
            &request.candidate_link_ids,
            &request.diameter_steps,
            &series,
            request.include_pairwise,
            request.budget.max_candidates,
        );

        let mut evaluated: Vec<CandidateEvaluation> = Vec::new();
        let mut rejected: Vec<RejectedCandidate> = Vec::new();
        *runs_executed = 0;

        let optimization_root = runs_dir.join(format!("optimize-{}", self.next_id("opt")));
        let _optimization_guard = TempDirGuard::new(optimization_root.clone());
        fs::create_dir_all(&optimization_root)?;

        for (index, candidate) in generated.iter().enumerate() {
            let preview = match preview_patch(&doc, &candidate.plan, catalog) {
                Ok(preview) => preview,
                Err(message) => {
                    rejected.push(RejectedCandidate {
                        candidate_id: candidate.candidate_id.clone(),
                        plan: candidate.plan.clone(),
                        reason: "invalid_patch".into(),
                        detail: message,
                        violated_constraint_ids: Vec::new(),
                    });
                    continue;
                }
            };
            let target_doc = match apply_preview(&doc, &candidate.plan, catalog, &preview) {
                Ok(target_doc) => target_doc,
                Err(message) => {
                    rejected.push(RejectedCandidate {
                        candidate_id: candidate.candidate_id.clone(),
                        plan: candidate.plan.clone(),
                        reason: "invalid_patch".into(),
                        detail: message,
                        violated_constraint_ids: Vec::new(),
                    });
                    continue;
                }
            };
            let target_model = match HydroModel::from_document(&target_doc) {
                Ok(model) => model,
                Err(message) => {
                    rejected.push(RejectedCandidate {
                        candidate_id: candidate.candidate_id.clone(),
                        plan: candidate.plan.clone(),
                        reason: "invalid_patch".into(),
                        detail: message,
                        violated_constraint_ids: Vec::new(),
                    });
                    continue;
                }
            };
            if model_kind(&target_model) != kind {
                rejected.push(RejectedCandidate {
                    candidate_id: candidate.candidate_id.clone(),
                    plan: candidate.plan.clone(),
                    reason: "invalid_patch".into(),
                    detail: "patch changed the model kind".into(),
                    violated_constraint_ids: Vec::new(),
                });
                continue;
            }
            let violations = optimizer::violated_constraints_with_bindings(
                &frozen_constraints,
                &effective_bindings,
                &effective_remaps,
                base_scenario_id,
                &model_version,
                &scenario.doc_hash,
                &ancestry,
                now,
                &preview.diffs,
                &target_model,
            );
            if !violations.is_empty() {
                let violated_constraint_ids = violations
                    .iter()
                    .map(|(id, _)| id.clone())
                    .collect::<Vec<_>>();
                let detail = violations
                    .iter()
                    .map(|(_, message)| message.as_str())
                    .collect::<Vec<_>>()
                    .join("; ");
                rejected.push(RejectedCandidate {
                    candidate_id: candidate.candidate_id.clone(),
                    plan: candidate.plan.clone(),
                    reason: "hard_constraint".into(),
                    detail,
                    violated_constraint_ids,
                });
                continue;
            }
            let target_cost = estimate_model_cost(&target_model, catalog, &series, price_book);
            let cost_comparison = compare_costs(&base_cost, &target_cost);
            if let Some(detail) =
                cost_budget_rejection(&cost_comparison, request.budget.max_cost_delta_cny)
            {
                rejected.push(RejectedCandidate {
                    candidate_id: candidate.candidate_id.clone(),
                    plan: candidate.plan.clone(),
                    reason: "cost_budget_exceeded".into(),
                    detail,
                    violated_constraint_ids: Vec::new(),
                });
                continue;
            }

            let candidate_dir = optimization_root.join(format!("candidate-{index:04}"));
            let _candidate_guard = TempDirGuard::new(candidate_dir.clone());
            fs::create_dir_all(&candidate_dir)?;
            match self.evaluate_optimization_candidate(
                &candidate_dir,
                &target_doc,
                &target_model,
                scenario_type,
                discipline,
                &capabilities,
                request,
                source_dir.as_deref(),
                ruleset,
            ) {
                Ok(outcome) => {
                    *runs_executed += 1;
                    let report = outcome.evaluation;
                    let violation_count = optimizer::violation_count(&report.rule_outcomes);
                    let hydraulic_penalty = optimizer::hydraulic_penalty(&report.rule_outcomes);
                    let rule_outcomes_summary =
                        optimizer::summarize_rule_outcomes(&report.rule_outcomes);
                    evaluated.push(CandidateEvaluation {
                        candidate_id: candidate.candidate_id.clone(),
                        name: candidate.name.clone(),
                        plan: candidate.plan.clone(),
                        patch_hash: preview.patch_hash.clone(),
                        delta_cost_cny: cost_comparison.delta_cost_cny,
                        total_cost_cny: target_cost.total_cost_cny,
                        violation_count,
                        hydraulic_penalty,
                        min_pressure_pa: outcome.min_pressure_pa,
                        max_relative_depth: outcome.max_relative_depth,
                        evaluation: report.summary,
                        rule_outcomes_summary,
                        is_pareto_optimal: false,
                        dominated_by: Vec::new(),
                    });
                }
                Err(failure) => {
                    if failure.executed {
                        *runs_executed += 1;
                    }
                    rejected.push(RejectedCandidate {
                        candidate_id: candidate.candidate_id.clone(),
                        plan: candidate.plan.clone(),
                        reason: failure.reason.into(),
                        detail: failure.detail,
                        violated_constraint_ids: Vec::new(),
                    });
                }
            }
        }
        drop(_optimization_guard);

        let pareto_front = optimizer::compute_pareto_front(&mut evaluated);
        let mut result = OptimizationResult {
            project_id: project.project_id.clone(),
            base_scenario_id: base_scenario_id.to_owned(),
            model_version,
            constraint_revision,
            evaluated,
            pareto_front,
            rejected,
            runs_executed: *runs_executed,
            deterministic_fingerprint: String::new(),
        };
        result.deterministic_fingerprint = optimizer::compute_deterministic_fingerprint(&result)?;
        self.gateway_event(
            &project.project_id,
            Some(base_scenario_id),
            "optimization.completed",
            serde_json::json!({
                "base_scenario_id": base_scenario_id,
                "constraint_revision": result.constraint_revision,
                "model_version": result.model_version.as_str(),
                "rules_as_of": as_of,
                "runs_executed": result.runs_executed,
                "pareto_count": result.pareto_front.len(),
                "rejected_count": result.rejected.len(),
                "evaluated_count": result.evaluated.len(),
                "deterministic_fingerprint": result.deterministic_fingerprint.as_str(),
            }),
        )?;
        Ok(result)
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate_optimization_candidate(
        &self,
        candidate_dir: &Path,
        target_doc: &InpDocument,
        target_model: &HydroModel,
        scenario_type: ScenarioType,
        discipline: Discipline,
        capabilities: &ModelCapabilities,
        request: &OptimizationRequest,
        source_dir: Option<&Path>,
        ruleset: &RuleSet,
    ) -> std::result::Result<CandidateSandboxOutcome, CandidateSandboxFailure> {
        let input_dir = candidate_dir.join("input");
        fs::create_dir_all(&input_dir).map_err(|error| {
            CandidateSandboxFailure::execution(
                false,
                format!("failed to create optimizer input sandbox: {error}"),
            )
        })?;
        let source_path = input_dir.join("source.inp");
        fs::write(&source_path, target_doc.as_str().as_bytes()).map_err(|error| {
            CandidateSandboxFailure::execution(
                false,
                format!("failed to write optimizer candidate input: {error}"),
            )
        })?;
        let staging_dir = input_dir.join("staging");
        let source = materialize_source(target_doc, &source_path, source_dir, &staging_dir)
            .map_err(|error| CandidateSandboxFailure::execution(false, error.to_string()))?;
        let max_output_bytes = request.budget.max_output_bytes;
        let kind = model_kind(target_model);
        let prep_request = match kind {
            ModelKind::Epanet => Request {
                engine: Engine::Epanet,
                pda: request.pda,
                max_output_bytes,
                ..Default::default()
            },
            ModelKind::Swmm => Request {
                engine: Engine::Swmm,
                threads: Some(1),
                max_output_bytes,
                ..Default::default()
            },
        };
        let prepared = prepare_simulation(&source, &prep_request).map_err(|error| {
            let detail = format!("simulation preflight failed: {error}");
            if detail.contains("exceeds max_output_bytes") {
                CandidateSandboxFailure::quota(detail)
            } else {
                CandidateSandboxFailure::execution(false, detail)
            }
        })?;
        if let Some(limit) = max_output_bytes {
            if prepared.estimated_output_bytes > limit {
                return Err(CandidateSandboxFailure::quota(format!(
                    "estimated output {} bytes exceeds max_output_bytes {limit}",
                    prepared.estimated_output_bytes
                )));
            }
            let quota_dir = if source.starts_with(&staging_dir) {
                staging_dir.as_path()
            } else {
                input_dir.as_path()
            };
            crate::quota::ensure_directory_within(quota_dir, limit, "optimizer preflight")
                .map_err(|error| CandidateSandboxFailure::quota(error.to_string()))?;
        }
        let run_root = candidate_dir.join("run");
        fs::create_dir_all(&run_root).map_err(|error| {
            CandidateSandboxFailure::execution(
                false,
                format!("failed to create optimizer run sandbox: {error}"),
            )
        })?;
        let input = match kind {
            ModelKind::Epanet => {
                let run = epanet::run_epanet_cancellable_with_budget(
                    &self.worker_path,
                    &run_root,
                    &source,
                    request.pda,
                    max_output_bytes,
                    self.default_timeout,
                    None,
                )
                .map_err(sandbox_run_error)?;
                let Some(output) = run.output else {
                    let detail = worker_failure_message(&run.execution, run.response.as_ref());
                    return Err(CandidateSandboxFailure::execution(true, detail));
                };
                let HydroModel::Epanet(model) = target_model else {
                    unreachable!("model kind and target model must agree");
                };
                let specific_gravity = model
                    .options
                    .specific_gravity
                    .as_ref()
                    .map_or(Ratio(1.0), |reading| reading.si);
                epanet_facts_to_evaluation_input(
                    &output.facts,
                    specific_gravity,
                    discipline,
                    scenario_type,
                    ExecutionStatus::Success,
                    capabilities.clone(),
                )
            }
            ModelKind::Swmm => {
                let run = swmm::run_swmm_cancellable(
                    &self.worker_path,
                    &run_root,
                    &source,
                    SwmmOptions {
                        threads: 1,
                        output_plan: None,
                        max_output_bytes,
                    },
                    self.default_timeout,
                    None,
                )
                .map_err(sandbox_run_error)?;
                let Some(output) = run.output else {
                    let detail = worker_failure_message(&run.execution, run.response.as_ref());
                    return Err(CandidateSandboxFailure::execution(true, detail));
                };
                let HydroModel::Swmm(model) = target_model else {
                    unreachable!("model kind and target model must agree");
                };
                swmm_facts_to_evaluation_input(
                    &output.facts,
                    model,
                    discipline,
                    scenario_type,
                    ExecutionStatus::Success,
                    capabilities.clone(),
                )
            }
        };
        let (min_pressure_pa, max_relative_depth) = extract_hydraulic_metrics(&input);
        let evaluation = evaluate(&input, ruleset, &NumericalPolicy::default());
        Ok(CandidateSandboxOutcome {
            evaluation,
            min_pressure_pa,
            max_relative_depth,
        })
    }

    /// Confirms one explicit project hard constraint and advances its revision.
    pub fn confirm_constraint(
        &self,
        project_id: &str,
        constraint: ProjectConstraint,
    ) -> Result<ConstraintMutation> {
        let now = unix_seconds();
        let mut store = self.lock_store()?;
        let (_, payload, mut event) = prepare_confirmation(&store, project_id, &constraint, now)?;
        let (actual_revision, event_id) = store.append_constraint_revision(
            project_id,
            "confirm",
            &constraint.constraint_id,
            &payload,
            &event,
        )?;
        event.event_id = event_id;
        drop(store);
        self.notify_event(event);
        Ok(ConstraintMutation {
            revision: actual_revision,
            action: "confirm".into(),
            constraint_id: constraint.constraint_id.clone(),
            constraint: Some(constraint),
            replaced_constraint_id: None,
        })
    }

    /// Revokes one active project constraint. Revocation is persisted and audited.
    pub fn revoke_constraint(
        &self,
        project_id: &str,
        constraint_id: &str,
    ) -> Result<ConstraintMutation> {
        let now = unix_seconds();
        let mut store = self.lock_store()?;
        if store.get_project(project_id)?.is_none() {
            return Err(AppError::NotFound(format!("project {project_id}")));
        }
        let (revision, active) = load_constraints(&store, project_id)?;
        let previous = active
            .into_iter()
            .find(|item| item.constraint_id == constraint_id)
            .ok_or_else(|| AppError::NotFound(format!("constraint {constraint_id}")))?;
        let next = revision + 1;
        let mut event = EventRecord {
            event_id: 0,
            project_id: project_id.to_owned(),
            scenario_id: None,
            run_id: None,
            event_type: "constraint.revoked".into(),
            payload_json: serde_json::json!({
                "revision": next,
                "constraint_id": constraint_id,
                "previous_constraint": &previous,
            })
            .to_string(),
            created_at: now,
        };
        let (actual_revision, event_id) =
            store.append_constraint_revision(project_id, "revoke", constraint_id, "{}", &event)?;
        event.event_id = event_id;
        drop(store);
        self.notify_event(event);
        Ok(ConstraintMutation {
            revision: actual_revision,
            action: "revoke".into(),
            constraint_id: constraint_id.to_owned(),
            constraint: None,
            replaced_constraint_id: None,
        })
    }

    /// Replaces one active constraint with a newly confirmed scope.
    pub fn supersede_constraint(
        &self,
        project_id: &str,
        target_id: &str,
        replacement: ProjectConstraint,
    ) -> Result<ConstraintMutation> {
        let now = unix_seconds();
        let mut store = self.lock_store()?;
        let project = store
            .get_project(project_id)?
            .ok_or_else(|| AppError::NotFound(format!("project {project_id}")))?;
        let (revision, active) = load_constraints(&store, project_id)?;
        let previous = active
            .iter()
            .find(|item| item.constraint_id == target_id)
            .cloned()
            .ok_or_else(|| AppError::NotFound(format!("constraint {target_id}")))?;
        validate_new_constraint(&store, &project, &replacement, now)?;
        if replacement.constraint_id != target_id
            && active
                .iter()
                .any(|item| item.constraint_id == replacement.constraint_id)
        {
            return Err(AppError::Conflict(format!(
                "constraint {} is already active",
                replacement.constraint_id
            )));
        }
        let next = revision + 1;
        let payload = serde_json::to_string(&replacement)?;
        let mut event = EventRecord {
            event_id: 0,
            project_id: project_id.to_owned(),
            scenario_id: None,
            run_id: None,
            event_type: "constraint.superseded".into(),
            payload_json: serde_json::json!({
                "revision": next,
                "replaced_constraint_id": target_id,
                "constraint_id": replacement.constraint_id.as_str(),
                "constraint": &replacement,
                "previous_constraint": &previous,
            })
            .to_string(),
            created_at: now,
        };
        let (actual_revision, event_id) = store.append_constraint_revision(
            project_id,
            "supersede",
            target_id,
            &payload,
            &event,
        )?;
        event.event_id = event_id;
        drop(store);
        self.notify_event(event);
        Ok(ConstraintMutation {
            revision: actual_revision,
            action: "supersede".into(),
            constraint_id: replacement.constraint_id.clone(),
            constraint: Some(replacement),
            replaced_constraint_id: Some(target_id.to_owned()),
        })
    }

    /// Resolves the server-issued token of one exact preview invocation and
    /// verifies that it still names this parent scenario and patch content.
    fn resolve_preview_binding(
        &self,
        parent_scenario_id: &str,
        preview: &PatchPreview,
    ) -> Result<PreviewConstraintBinding> {
        let token = preview.preview_token.as_deref().ok_or_else(|| {
            AppError::Conflict(
                "preview is missing its server-issued token; preview the patch again".into(),
            )
        })?;
        let binding = self
            .preview_constraint_revisions
            .lock()
            .map_err(|_| AppError::InvalidInput("preview binding lock poisoned".into()))?
            .get_valid(token)
            .ok_or_else(|| {
                AppError::Conflict(
                    "preview is not bound to a current constraint revision; preview the patch again"
                        .into(),
                )
            })?;
        if binding.parent_scenario_id != parent_scenario_id {
            return Err(AppError::Conflict(
                "preview token does not match this scenario; preview the patch again".into(),
            ));
        }
        Ok(binding)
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
        self.branch_with_review(
            parent_scenario_id,
            name,
            scenario_type,
            plan,
            preview,
            catalog,
            notes,
            None,
            None,
            None,
        )
    }

    // The ID only retires the review copy in the same transaction as the
    // child. The caller must still supply a live, validated preview.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn branch_with_review(
        &self,
        parent_scenario_id: &str,
        name: &str,
        scenario_type: ScenarioType,
        plan: &PatchPlan,
        preview: &PatchPreview,
        catalog: &PipeCatalog,
        notes: &str,
        draft_id: Option<i64>,
        expected_constraint_revision: Option<i64>,
        expected_model_version: Option<&str>,
    ) -> Result<ScenarioRecord> {
        let name = name.trim();
        if name.is_empty() {
            return Err(AppError::InvalidInput(
                "scenario name must not be empty".into(),
            ));
        }
        let binding = self.resolve_preview_binding(parent_scenario_id, preview)?;
        if let Some(expected) = expected_constraint_revision
            && binding.constraint_revision != expected
        {
            return Err(AppError::Conflict(
                "preview token is bound to a different constraint revision; preview the patch again"
                    .into(),
            ));
        }
        if let Some(expected) = expected_model_version
            && binding.model_version != expected
        {
            return Err(AppError::Conflict(
                "preview token is bound to a different model version; preview the patch again"
                    .into(),
            ));
        }
        let expected_constraint_revision = Some(binding.constraint_revision);
        let expected_model_version = Some(binding.model_version.as_str());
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
        if binding.patch_hash != preview.patch_hash
            || binding.base_document_hash != preview.base_document_hash
        {
            return Err(AppError::Conflict(
                "preview token does not match this patch or base document; preview the patch again"
                    .into(),
            ));
        }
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
            if let Some(expected) = expected_model_version
                && project.base_doc_hash != expected
            {
                return Err(AppError::Conflict(
                    "project model version changed; preview the patch again".into(),
                ));
            }
            let (revision, active) = load_constraints(&store, &parent.project_id)?;
            if let Some(expected) = expected_constraint_revision
                && revision != expected
            {
                return Err(AppError::Conflict(format!(
                    "constraint revision changed from {expected} to {revision}; preview the patch again"
                )));
            }
            let ancestry = store.scenario_ancestor_ids(parent_scenario_id)?;
            Self::enforce_scenario_constraints_with_bindings(
                &store,
                &parent.project_id,
                parent_scenario_id,
                &current_parent.doc_hash,
                &project.base_doc_hash,
                &ancestry,
                &active,
                unix_seconds(),
                &preview.diffs,
                &target_model,
            )?;
            let doc_hash = store.put_inp_blob(target_doc.as_str().as_bytes())?;
            let now = unix_seconds();
            let mut stored_preview = preview.clone();
            stored_preview.preview_token = None;
            let scenario = ScenarioRecord {
                scenario_id: self.next_id("scen"),
                project_id: parent.project_id.clone(),
                parent_id: Some(parent.scenario_id.clone()),
                name: name.to_owned(),
                scenario_type: scenario_type_label(scenario_type).to_owned(),
                doc_hash,
                patch_plan_json: Some(serde_json::to_string(plan)?),
                patch_preview_json: Some(serde_json::to_string(&stored_preview)?),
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
            let event_id = store
                .insert_branch_at_constraint_revision(
                    &scenario,
                    &event,
                    draft_id,
                    expected_constraint_revision,
                )
                .map_err(|error| match error {
                    storage::StorageError::ConstraintRevisionConflict { expected, actual } => {
                        AppError::Conflict(format!(
                            "constraint revision changed from {expected} to {actual}; preview the patch again"
                        ))
                    }
                    other => AppError::Storage(other),
                })?;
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
            Self::ensure_no_unresolved_constraint_blocks(&store, &project.project_id, scenario_id)?;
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
        let as_of = baseline_date(started_at);
        let ruleset = &applicable_rules(ruleset, discipline, scenario_type, &as_of);
        let series = resolve_series(options.default_series.as_deref(), kind);
        let cost = estimate_model_cost(&model, catalog, series, price_book);
        let directory_budget = effective_budget(options, kind);

        let source_dir = source_dir_from_metadata(&project.metadata_json)?;
        let blob_path = blobs_dir.join(format!("{}.inp", scenario.doc_hash.to_ascii_lowercase()));
        let staging_dir = runs_dir.join(format!("input-{run_id}"));
        let mut staging_guard = StagingGuard(Some(staging_dir.clone()));
        let source = materialize_source(&doc, &blob_path, source_dir.as_deref(), &staging_dir)?;
        if !source.starts_with(&staging_dir) {
            staging_guard.0 = None;
        } else if let Some(limit) = directory_budget {
            crate::quota::ensure_directory_within(&staging_dir, limit, "while staging inputs")?;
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
                "rules_as_of": as_of,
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
        if outcome.execution == ExecutionStatus::Success
            && outcome.error_message.is_none()
            && let Some(limit) = directory_budget
            && let Some(directory) = outcome.directory.clone()
            && let Err(error) =
                crate::quota::ensure_directory_within(&directory, limit, "after writing artifacts")
        {
            let _ = fs::remove_dir_all(&directory);
            outcome = failed_worker_outcome(
                ExecutionStatus::Failed,
                None,
                error.to_string(),
                discipline,
                scenario_type,
                options,
                ruleset,
            );
            from_cache = false;
            evaluation_cache_key = None;
            cached_source_run_id = None;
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
        let (invalidated_citations, approved_citation_traces) = {
            let store = self.lock_store()?;
            Self::ensure_no_unresolved_constraint_blocks(
                &store,
                &sources.project.project_id,
                target_scenario_id,
            )?;
            let invalidated = Self::invalidated_citations_for_scenario(
                &store,
                &sources.project.project_id,
                target_scenario_id,
            )?;
            let traces = Self::valid_approved_citation_traces_for_scenario(
                &store,
                &sources.project.project_id,
                target_scenario_id,
                &sources.scenario.doc_hash,
                Some(sources.run.run_id.as_str()),
                sources.run.simulation_key.as_deref(),
                &invalidated,
            )?;
            (invalidated, traces)
        };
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
        let mut vm = assemble_report_view_model(&input);
        vm.evidence_traces.extend(approved_citation_traces);
        if !invalidated_citations.memory_ids.is_empty()
            || !invalidated_citations.rule_ids.is_empty()
        {
            for row in &mut vm.rule_checks {
                if invalidated_citations.rule_ids.contains(&row.rule_id)
                    || invalidated_citations.memory_ids.contains(&row.rule_id)
                {
                    row.requires_human_review = true;
                    row.review_label_zh = "引用已失效（需复核）".into();
                    row.standard = "已失效待复核（不得作为正式引文）".into();
                    row.clause.clear();
                    row.reason = format!(
                        "【引用已因底图重导入失效，需人工复核，不得作为正式引文】{}",
                        row.reason
                    );
                }
            }
            // Strip invalidated citations from formal evidence traces so they NEVER enter new reports (`P0-G`)
            vm.evidence_traces.retain(|t| {
                let matches_mem = invalidated_citations.memory_ids.iter().any(|id| {
                    t.trace_id == format!("citation:{id}") || t.source_basis.contains(id)
                });
                let matches_rule = invalidated_citations.rule_ids.iter().any(|rid| {
                    t.metric_or_rule == *rid
                        || t.metric_or_rule == format!("rule:{rid}")
                        || t.metric_or_rule == format!("citation:{rid}")
                });
                !matches_mem && !matches_rule
            });
            vm.four_axis.has_human_review_items = true;
            vm.four_axis.overall_disclaimer = format!(
                "{} 本工况因底图重导入存在 {} 项已失效规范/资料引用（{}），须经工程师重新核验后方可用于正式结论；历史工况报告不受影响。",
                vm.four_axis.overall_disclaimer,
                invalidated_citations.descriptions.len(),
                invalidated_citations.descriptions.join(", ")
            );
        }
        let evidence_snapshot =
            self.project_evidence_for_run(&sources.project.project_id, &sources.run.run_id)?;
        // 注册本次运行冻结的项目资料证据快照为显式字段，与规则引用溯源相互独立。
        vm.project_evidence =
            crate::report::appendix::build_project_evidence_appendix(evidence_snapshot.as_ref());
        vm.assign_standard_numbering();
        Ok(vm)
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
        let mut event_payload = serde_json::json!({
            "report_id": view_model.metadata.report_id.as_str(),
            "scenario_id": view_model.metadata.scenario_id.as_str(),
            "base_scenario_id": view_model.metadata.base_scenario_id.as_deref(),
            "renderer": artifact.renderer_name.as_str(),
            "doc_hash": view_model.metadata.doc_hash.as_str(),
        });
        let path_field = if renderer.name() == "typst-pdf" {
            "pdf_path"
        } else {
            "docx_path"
        };
        event_payload[path_field] = serde_json::json!(output_docx_path.to_string_lossy());
        let mut event = EventRecord {
            event_id: 0,
            project_id: view_model.metadata.project_id.clone(),
            scenario_id: Some(view_model.metadata.scenario_id.clone()),
            run_id: view_model.metadata.run_id.clone(),
            event_type: "report.exported".into(),
            payload_json: event_payload.to_string(),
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
        Ok(self.get_scenario_network_view_timed(scenario_id)?.0)
    }

    /// Same as [`WorkspaceService::get_scenario_network_view`] with per-phase timing breakdown.
    pub fn get_scenario_network_view_timed(
        &self,
        scenario_id: &str,
    ) -> Result<(ScenarioNetworkView, RequestTimings)> {
        let mut timings = RequestTimings::default();
        let t_load = Instant::now();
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
        let facts_raw = if let Some(run) = &latest_run
            && let Some(facts_path) = run.facts_path.as_deref()
        {
            let path = resolve_workspace_facts_path(&workspace_root, &run.run_id, facts_path)?;
            Some((
                run.run_id.clone(),
                facts_path.to_owned(),
                fs::read(path).map_err(|error| {
                    AppError::InvalidInput(format!(
                        "运行 {} 的 facts.json 无法读取（{facts_path}）：{error}",
                        run.run_id
                    ))
                })?,
            ))
        } else {
            None
        };
        timings.load_ms = t_load.elapsed().as_secs_f64() * 1000.0;

        let t_parse = Instant::now();
        let doc = document_from_bytes(&doc_hash, &bytes)?;
        let model = HydroModel::from_document(&doc).map_err(AppError::Domain)?;
        let mut epanet_facts: Option<Facts> = None;
        let mut swmm_facts: Option<SwmmFacts> = None;
        let latest_run_id = latest_run.as_ref().map(|r| r.run_id.clone());
        if let Some((run_id, _facts_path, facts_bytes)) = facts_raw {
            match &model {
                HydroModel::Epanet(_) => {
                    epanet_facts = Some(serde_json::from_slice::<Facts>(&facts_bytes).map_err(
                        |error| {
                            AppError::InvalidInput(format!(
                                "运行 {run_id} 的 facts.json 不是有效的 EPANET 事实文档：{error}"
                            ))
                        },
                    )?);
                }
                HydroModel::Swmm(_) => {
                    swmm_facts = Some(serde_json::from_slice::<SwmmFacts>(&facts_bytes).map_err(
                        |error| {
                            AppError::InvalidInput(format!(
                                "运行 {run_id} 的 facts.json 不是有效的 SWMM 事实文档：{error}"
                            ))
                        },
                    )?);
                }
            }
        }
        timings.parse_ms = t_parse.elapsed().as_secs_f64() * 1000.0;

        let t_assemble = Instant::now();
        let view = build_scenario_network_view(
            &scenario.project_id,
            &scenario.scenario_id,
            &scenario.name,
            &model,
            latest_run_id.as_deref(),
            epanet_facts.as_ref(),
            swmm_facts.as_ref(),
        );
        timings.assemble_ms = t_assemble.elapsed().as_secs_f64() * 1000.0;
        Ok((view, timings))
    }

    /// Loads or builds the cached static geometry payload for a scenario document
    /// without touching run metadata.
    fn geometry_payload_for_doc_hash(&self, doc_hash: &str) -> Result<Arc<CachedGeometryPayload>> {
        self.load_geometry(doc_hash, Instant::now(), &mut RequestTimings::default())
    }

    fn load_geometry(
        &self,
        doc_hash: &str,
        start: Instant,
        timings: &mut RequestTimings,
    ) -> Result<Arc<CachedGeometryPayload>> {
        let mut built_here = false;
        let result = self.geometry_cache.load(doc_hash, || {
            built_here = true;
            if std::env::var_os("HYDRO_TRACE_GEOMETRY_BUILDS").is_some() {
                eprintln!("hydro-host: geometry build");
            }
            let bytes = self.lock_store()?.get_inp_blob(doc_hash)?;
            timings.load_ms = start.elapsed().as_secs_f64() * 1000.0;
            let parse = Instant::now();
            let model = geometry_model_from_bytes(doc_hash, bytes)?;
            timings.parse_ms = parse.elapsed().as_secs_f64() * 1000.0;
            let assemble = Instant::now();
            let payload = CachedGeometryPayload::build(doc_hash, &model)?;
            timings.assemble_ms = assemble.elapsed().as_secs_f64() * 1000.0;
            Ok(Arc::new(payload))
        });
        if !built_here {
            timings.load_ms = start.elapsed().as_secs_f64() * 1000.0;
        }
        result
    }

    #[allow(clippy::type_complexity)]
    fn load_or_build_geometry_payload(
        &self,
        scenario_id: &str,
    ) -> Result<(
        ScenarioRecord,
        Arc<CachedGeometryPayload>,
        Option<RunRecord>,
        PathBuf,
        RequestTimings,
    )> {
        let mut timings = RequestTimings::default();
        let t_load = Instant::now();
        let (scenario, latest_run, workspace_root) = {
            let store = self.lock_store()?;
            let scenario = require_scenario(&store, scenario_id)?;
            let runs = store.list_runs_by_scenario(scenario_id)?;
            let latest_run = find_latest_valid_run(runs);
            (scenario, latest_run, store.root().to_path_buf())
        };
        let built = self.load_geometry(&scenario.doc_hash, t_load, &mut timings)?;
        Ok((scenario, built, latest_run, workspace_root, timings))
    }

    /// Returns static network metadata without ever reading `facts.json`.
    pub fn get_scenario_network_meta(
        &self,
        scenario_id: &str,
    ) -> Result<(NetworkMeta, RequestTimings)> {
        let (scenario, payload, latest_run, workspace_root, timings) =
            self.load_or_build_geometry_payload(scenario_id)?;
        let latest_run_has_chunks = latest_run.as_ref().is_some_and(|run| {
            run.artifact_dir.as_deref().is_some_and(|dir| {
                resolve_workspace_artifact_dir(&workspace_root, &run.run_id, dir).is_ok_and(|p| {
                    p.join(RESULT_INDEX_FILENAME).is_file()
                        && p.join(RESULT_CHUNKS_FILENAME).is_file()
                })
            })
        });
        let meta = payload.to_network_meta(
            &scenario.project_id,
            &scenario.scenario_id,
            &scenario.name,
            &scenario.doc_hash,
            latest_run.is_some(),
            latest_run.map(|r| r.run_id),
            latest_run_has_chunks,
        );
        Ok((meta, timings))
    }

    /// Returns `HWG1` binary static network geometry without reading `facts.json`.
    pub fn get_scenario_network_geometry(
        &self,
        scenario_id: &str,
    ) -> Result<(Vec<u8>, RequestTimings)> {
        let (scenario, payload, _latest_run, _workspace_root, mut timings) =
            self.load_or_build_geometry_payload(scenario_id)?;
        let t_encode = Instant::now();
        let wire = payload.assemble_wire(
            &scenario.project_id,
            &scenario.scenario_id,
            &scenario.name,
            &scenario.doc_hash,
        )?;
        timings.encode_ms = t_encode.elapsed().as_secs_f64() * 1000.0;
        Ok((wire, timings))
    }

    fn resolve_verified_run_dir(
        &self,
        scenario_id: &str,
        run_id: &str,
    ) -> Result<(ScenarioRecord, RunRecord, PathBuf, PathBuf)> {
        let store = self.lock_store()?;
        let scenario = require_scenario(&store, scenario_id)?;
        let run = store
            .get_run(run_id)?
            .ok_or_else(|| AppError::NotFound(format!("run {run_id}")))?;
        if run.scenario_id != scenario.scenario_id {
            return Err(AppError::NotFound(format!(
                "run {run_id} does not belong to scenario {scenario_id}"
            )));
        }
        if run.status != RUN_STATUS_SUCCESS {
            return Err(AppError::Conflict(format!(
                "run {run_id} is not a completed successful run (status={})",
                run.status
            )));
        }
        let workspace_root = store.root().to_path_buf();
        let artifact_rel = run
            .artifact_dir
            .as_deref()
            .ok_or_else(|| AppError::NotFound(format!("run {run_id} has no artifact directory")))?;
        let artifact_dir =
            resolve_workspace_artifact_dir(&workspace_root, &run.run_id, artifact_rel)?;
        Ok((scenario, run, artifact_dir, workspace_root))
    }

    /// Resolves trusted `(engine, model_hash, result_index_blake3)` for a completed run from its manifest and scenario.
    fn resolve_run_expected_identity(
        scenario: &ScenarioRecord,
        run: &RunRecord,
        geom_engine: &str,
    ) -> Result<(Engine, String, Option<String>)> {
        let geom_eng = match geom_engine {
            "epanet" => Engine::Epanet,
            "swmm" => Engine::Swmm,
            other => {
                return Err(AppError::InvalidInput(format!(
                    "unsupported geometry engine {other:?}"
                )));
            }
        };
        let norm_scenario_hash = scenario
            .doc_hash
            .strip_prefix("blake3:")
            .unwrap_or(&scenario.doc_hash);
        if let Some(raw_manifest) = run.manifest_json.as_deref() {
            let manifest: Manifest = serde_json::from_str(raw_manifest).map_err(|e| {
                AppError::InvalidInput(format!("corrupt manifest_json for run {}: {e}", run.run_id))
            })?;
            if manifest.engine_name != geom_eng {
                return Err(AppError::InvalidInput(format!(
                    "run {} manifest engine {:?} disagrees with geometry engine {:?}",
                    run.run_id, manifest.engine_name, geom_eng
                )));
            }
            let norm_manifest_hash = manifest
                .model_hash
                .strip_prefix("blake3:")
                .unwrap_or(&manifest.model_hash);
            if norm_manifest_hash != norm_scenario_hash {
                return Err(AppError::InvalidInput(format!(
                    "run {} manifest model_hash {} disagrees with scenario doc_hash {}",
                    run.run_id, manifest.model_hash, scenario.doc_hash
                )));
            }
            if manifest.has_result_chunks && manifest.result_index_blake3.is_none() {
                return Err(AppError::InvalidInput(format!(
                    "run {} manifest declares has_result_chunks=true without result_index_blake3",
                    run.run_id
                )));
            }
            return Ok((
                manifest.engine_name,
                manifest.model_hash,
                manifest.result_index_blake3,
            ));
        }
        Ok((geom_eng, format!("blake3:{norm_scenario_hash}"), None))
    }

    /// Recovers the frozen EPANET model's `specific_gravity` (default `1.0`) for legacy run paths.
    fn resolve_frozen_specific_gravity(
        &self,
        scenario: &ScenarioRecord,
        run: &RunRecord,
    ) -> Result<Ratio> {
        let raw_hash = run
            .manifest_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Manifest>(raw).ok())
            .map(|m| m.model_hash)
            .unwrap_or_else(|| scenario.doc_hash.clone());
        let blob_hash = raw_hash.strip_prefix("blake3:").unwrap_or(&raw_hash);
        let bytes = {
            let store = self.lock_store()?;
            store.get_inp_blob(blob_hash)?
        };
        let doc = document_from_bytes(blob_hash, &bytes)?;
        let model = HydroModel::from_document(&doc).map_err(AppError::Domain)?;
        match model {
            HydroModel::Epanet(epanet) => Ok(epanet
                .options
                .specific_gravity
                .as_ref()
                .map_or(Ratio(1.0), |r| r.si)),
            HydroModel::Swmm(_) => Ok(Ratio(1.0)),
        }
    }

    /// Returns result metadata, timeline, metrics and summary arrays for one verified run.
    pub fn get_run_result_meta(
        &self,
        scenario_id: &str,
        run_id: &str,
    ) -> Result<(ResultMeta, RequestTimings)> {
        let mut timings = RequestTimings::default();
        let t_load = Instant::now();
        let (scenario, run, artifact_dir, workspace_root) =
            self.resolve_verified_run_dir(scenario_id, run_id)?;
        let (_, geom_payload, _, _, _) = self.load_or_build_geometry_payload(scenario_id)?;
        let (expected_engine, expected_model_hash, expected_index_blake3) =
            Self::resolve_run_expected_identity(&scenario, &run, &geom_payload.engine)?;
        let output_plan = run
            .output_plan_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<OutputPlan>(raw).ok());
        let has_chunk_files = artifact_dir.join(RESULT_INDEX_FILENAME).is_file()
            && artifact_dir.join(RESULT_CHUNKS_FILENAME).is_file();
        if has_chunk_files {
            let expected_idx_hash = expected_index_blake3.as_deref().ok_or_else(|| {
                AppError::InvalidInput(format!(
                    "run {} has chunk files on disk without trusted manifest result_index_blake3",
                    run.run_id
                ))
            })?;
            let index = self
                .result_store
                .load_index_verified(
                    &run.run_id,
                    &artifact_dir,
                    Some(expected_engine),
                    Some(&expected_model_hash),
                    Some(expected_idx_hash),
                )
                .map_err(|e| AppError::InvalidInput(format!("invalid result chunks: {e}")))?;
            let node_remap = build_element_remap(
                "node",
                &index.node_ids,
                &geom_payload.node_ids,
                geom_payload.allow_extra_result_elements,
            )
            .map_err(|e| AppError::InvalidInput(format!("node index remap failed: {e}")))?;
            let link_remap = build_element_remap(
                "link",
                &index.link_ids,
                &geom_payload.link_ids,
                geom_payload.allow_extra_result_elements,
            )
            .map_err(|e| AppError::InvalidInput(format!("link index remap failed: {e}")))?;
            let remapped_summary =
                remap_summary_to_geometry(&index.summary, &node_remap, &link_remap);
            let metrics = index
                .metrics
                .iter()
                .cloned()
                .map(|mut m| {
                    m.element_count = match m.element_kind {
                        ResultElementKind::Node => geom_payload.node_count,
                        ResultElementKind::Link => geom_payload.link_count,
                    };
                    m
                })
                .collect();
            timings.load_ms = t_load.elapsed().as_secs_f64() * 1000.0;
            let meta = ResultMeta {
                project_id: scenario.project_id,
                scenario_id: scenario.scenario_id,
                run_id: run.run_id,
                engine: engine_label(index.engine).to_owned(),
                has_chunks: true,
                model_hash: index.model_hash.clone(),
                geometry_hash: geom_payload.geometry_hash.clone(),
                output_plan,
                report_start_seconds: index.report_start_seconds,
                report_step_seconds: index.report_step_seconds,
                frame_count: index.time_seconds.len() as u32,
                time_seconds: index.time_seconds.clone(),
                time_chunk_frames: index.time_chunk_frames,
                spatial_chunk_elements: index.spatial_chunk_elements,
                node_count: geom_payload.node_count,
                link_count: geom_payload.link_count,
                metrics,
                summary: remapped_summary,
            };
            return Ok((meta, timings));
        }

        // Legacy fallback for historical runs without chunked results (Summary or pre-0D1).
        let specific_gravity = if expected_engine == Engine::Epanet {
            self.resolve_frozen_specific_gravity(&scenario, &run)?
        } else {
            Ratio(1.0)
        };
        let (summary, report_start, report_step, time_seconds) = legacy_summary_from_run(
            &workspace_root,
            &run,
            &geom_payload.engine,
            specific_gravity,
            &geom_payload.node_ids,
            &geom_payload.link_ids,
            geom_payload.allow_extra_result_elements,
        )?;
        timings.load_ms = t_load.elapsed().as_secs_f64() * 1000.0;
        let meta = ResultMeta {
            project_id: scenario.project_id,
            scenario_id: scenario.scenario_id,
            run_id: run.run_id,
            engine: geom_payload.engine.clone(),
            has_chunks: false,
            model_hash: expected_model_hash,
            geometry_hash: geom_payload.geometry_hash.clone(),
            output_plan,
            report_start_seconds: report_start,
            report_step_seconds: report_step,
            frame_count: time_seconds.len() as u32,
            time_seconds,
            time_chunk_frames: 0,
            spatial_chunk_elements: 0,
            node_count: geom_payload.node_count,
            link_count: geom_payload.link_count,
            metrics: Vec::new(),
            summary,
        };
        Ok((meta, timings))
    }

    /// Reads one contiguous frame slice (`HWR1` binary) via range-read chunks, remapped to HWG1 order.
    pub fn get_run_result_slice(
        &self,
        scenario_id: &str,
        run_id: &str,
        metric: &str,
        frame_start: u32,
        frame_count: u32,
    ) -> Result<(Vec<u8>, RequestTimings)> {
        let mut timings = RequestTimings::default();
        let t_load = Instant::now();
        let (scenario, run, artifact_dir, _workspace_root) =
            self.resolve_verified_run_dir(scenario_id, run_id)?;
        let geom_payload = self.geometry_payload_for_doc_hash(&scenario.doc_hash)?;
        let (expected_engine, expected_model_hash, expected_index_blake3) =
            Self::resolve_run_expected_identity(&scenario, &run, &geom_payload.engine)?;
        let expected_idx_hash = expected_index_blake3.as_deref().ok_or_else(|| {
            AppError::InvalidInput(format!(
                "run {} has no trusted manifest result_index_blake3 for slice reads",
                run.run_id
            ))
        })?;
        timings.load_ms = t_load.elapsed().as_secs_f64() * 1000.0;

        let t_encode = Instant::now();
        let wire = self
            .result_store
            .read_slice_v1(
                scenario_id,
                &run.run_id,
                &geom_payload.geometry_hash,
                &artifact_dir,
                Some(expected_engine),
                Some(&expected_model_hash),
                Some(expected_idx_hash),
                &geom_payload.node_ids,
                &geom_payload.link_ids,
                geom_payload.allow_extra_result_elements,
                metric,
                frame_start,
                frame_count,
            )
            .map_err(|error| match error.kind() {
                io::ErrorKind::NotFound => AppError::NotFound(error.to_string()),
                _ => AppError::InvalidInput(error.to_string()),
            })?;
        timings.encode_ms = t_encode.elapsed().as_secs_f64() * 1000.0;
        Ok((wire, timings))
    }

    /// Reads one single element's time series from chunks (or legacy `facts.json` fallback).
    pub fn get_run_result_series(
        &self,
        scenario_id: &str,
        run_id: &str,
        metric: &str,
        element_id: &str,
    ) -> Result<(ElementSeriesResponse, RequestTimings)> {
        let mut timings = RequestTimings::default();
        let t_load = Instant::now();
        let (scenario, run, artifact_dir, workspace_root) =
            self.resolve_verified_run_dir(scenario_id, run_id)?;
        let (_, geom_payload, _, _, _) = self.load_or_build_geometry_payload(scenario_id)?;
        let (expected_engine, expected_model_hash, expected_index_blake3) =
            Self::resolve_run_expected_identity(&scenario, &run, &geom_payload.engine)?;
        if artifact_dir.join(RESULT_INDEX_FILENAME).is_file()
            && artifact_dir.join(RESULT_CHUNKS_FILENAME).is_file()
        {
            let expected_idx_hash = expected_index_blake3.as_deref().ok_or_else(|| {
                AppError::InvalidInput(format!(
                    "run {} has chunk files without trusted manifest result_index_blake3",
                    run.run_id
                ))
            })?;
            let series = self
                .result_store
                .read_element_series(
                    scenario_id,
                    &run.run_id,
                    &artifact_dir,
                    Some(expected_engine),
                    Some(&expected_model_hash),
                    Some(expected_idx_hash),
                    metric,
                    element_id,
                )
                .map_err(|error| match error.kind() {
                    io::ErrorKind::NotFound => AppError::NotFound(error.to_string()),
                    _ => AppError::InvalidInput(error.to_string()),
                })?;
            timings.load_ms = t_load.elapsed().as_secs_f64() * 1000.0;
            return Ok((series, timings));
        }

        // Legacy fallback for EPANET pressure series from facts.json when chunks do not exist.
        let specific_gravity = self.resolve_frozen_specific_gravity(&scenario, &run)?;
        let series = legacy_series_from_facts(
            &workspace_root,
            scenario_id,
            &run,
            metric,
            element_id,
            specific_gravity,
        )?;
        timings.load_ms = t_load.elapsed().as_secs_f64() * 1000.0;
        Ok((series, timings))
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

    pub(crate) fn save_patch_draft(
        &self,
        project: &str,
        scenario: &str,
        name: &str,
        plan: &PatchPlan,
        frozen: &PatchPreviewWithCost,
    ) -> Result<i64> {
        let mut event = EventRecord {
            event_id: 0,
            project_id: project.to_owned(),
            scenario_id: Some(scenario.to_owned()),
            run_id: None,
            event_type: "patch.previewed".into(),
            payload_json: serde_json::json!({
                "patch_hash": frozen.preview.patch_hash,
                "doc_hash": frozen.preview.base_document_hash,
                "delta_cost_cny": frozen.cost_comparison.delta_cost_cny,
                "constraint_revision": frozen.constraint_revision,
                "model_version": frozen.model_version,
            })
            .to_string(),
            created_at: unix_seconds(),
        };
        // Allowlist only the material needed to review and request a new preview.
        let mut stored_preview = frozen.preview.clone();
        stored_preview.preview_token = None;
        let data = serde_json::json!({
            "scenario_id": scenario, "name": name, "plan": plan,
            "preview": stored_preview, "cost_comparison": frozen.cost_comparison,
        })
        .to_string();
        let id = self.lock_store()?.save_patch_draft(&event, &data)?;
        event.event_id = id;
        self.notify_event(event);
        Ok(id)
    }

    pub(crate) fn patch_drafts(&self, project: &str) -> Result<Vec<storage::PatchDraftSummary>> {
        let store = self.lock_store()?;
        if store.get_project(project)?.is_none() {
            return Err(AppError::NotFound(format!("project {project}")));
        }
        Ok(store.patch_drafts(project)?)
    }

    pub(crate) fn patch_draft(&self, project: &str, id: i64) -> Result<serde_json::Value> {
        let data = self
            .lock_store()?
            .patch_draft(project, id)?
            .ok_or_else(|| AppError::NotFound(format!("patch draft {id}")))?;
        Ok(serde_json::from_str(&data)?)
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
            source: ExtremeSource::InternalStepPeak,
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
                None => epanet::run_epanet_cancellable_with_budget(
                    worker,
                    runs_root,
                    source,
                    options.pda,
                    options.max_output_bytes,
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
        let needs_chunks = prepared.output_plan.mode != OutputMode::Summary;
        let source_idx = candidate.artifact_dir.join(RESULT_INDEX_FILENAME);
        let source_bin = candidate.artifact_dir.join(RESULT_CHUNKS_FILENAME);
        if needs_chunks {
            let expected_idx_hash = manifest.result_index_blake3.as_deref().ok_or_else(|| {
                AppError::InvalidInput(
                    "cached run manifest missing trusted result_index_blake3".into(),
                )
            })?;
            let extracted = extract_network_geometry(model);
            let geom_node_ids: Vec<String> = extracted.nodes.iter().map(|n| n.id.clone()).collect();
            let geom_link_ids: Vec<String> = extracted.links.iter().map(|l| l.id.clone()).collect();
            let allow_extra_result_elements = match model {
                HydroModel::Swmm(swmm) => swmm.preserved_sections.iter().any(|s| {
                    s.eq_ignore_ascii_case("OUTLETS") || s.eq_ignore_ascii_case("DIVIDERS")
                }),
                HydroModel::Epanet(_) => false,
            };
            validate_chunk_artifacts_strict(
                &candidate.artifact_dir,
                manifest.engine_name,
                &manifest.model_hash,
                Some(expected_idx_hash),
                &geom_node_ids,
                &geom_link_ids,
                allow_extra_result_elements,
            )
            .map_err(|e| {
                AppError::InvalidInput(format!(
                    "cached run chunked artifacts invalid or corrupted: {e}"
                ))
            })?;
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
        if needs_chunks {
            fs::copy(&source_idx, directory.join(RESULT_INDEX_FILENAME))?;
            fs::copy(&source_bin, directory.join(RESULT_CHUNKS_FILENAME))?;
        }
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
        if let Some(limit) = options.max_output_bytes
            && let crate::quota::DirectoryUsage::Exceeded { observed } =
                crate::quota::check_directory(&directory, limit)?
        {
            return Err(AppError::InvalidInput(format!(
                "cached run directory {observed} bytes exceeds max_output_bytes {limit}"
            )));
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
                .and_then(|mut report| {
                    // Reuse numerical outcomes only. Freeze today's reviewed citation
                    // and human-review flag on the new copy, never on the source run.
                    if report.rule_outcomes.len() != ruleset.rules.len() {
                        return None;
                    }
                    for (outcome, rule) in report.rule_outcomes.iter_mut().zip(&ruleset.rules) {
                        if outcome.rule_id != rule.rule_id {
                            return None;
                        }
                        outcome.basis = Some(rule.into());
                        outcome.name.clone_from(&rule.name);
                        outcome.standard.clone_from(&rule.standard);
                        outcome.clause.clone_from(&rule.clause);
                        outcome.requires_human_review = rule.requires_human_review;
                    }
                    report.ruleset_id.clone_from(&ruleset.ruleset_id);
                    report.ruleset_version.clone_from(&ruleset.version);
                    Some(report)
                })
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

/// The domestic baseline uses the civil date in China, frozen once per run/batch.
pub(crate) fn baseline_date(timestamp: i64) -> String {
    format_utc_seconds(timestamp + 8 * 3600)[..10].to_owned()
}

pub(crate) fn current_baseline_date() -> String {
    baseline_date(unix_seconds())
}

fn applicable_rules(
    ruleset: &RuleSet,
    discipline: Discipline,
    scenario_type: ScenarioType,
    as_of: &str,
) -> RuleSet {
    use hydro_domain::rules::{Jurisdiction, RuleApplicabilityContext};
    let context = RuleApplicabilityContext {
        as_of_date: Some(as_of.to_owned()),
        jurisdictions: vec![Jurisdiction::National, Jurisdiction::Project],
        discipline,
        scenario_type,
    };
    RuleSet {
        ruleset_id: ruleset.ruleset_id.clone(),
        version: ruleset.version.clone(),
        description: ruleset.description.clone(),
        rules: ruleset
            .matches_context(&context)
            .into_iter()
            .cloned()
            .collect(),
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

fn replay_constraint_revisions(
    project_id: &str,
    revisions: &[ConstraintRevisionRecord],
) -> Result<(i64, Vec<ProjectConstraint>)> {
    constraints::replay_revisions_for_project(
        project_id,
        revisions,
        |row| row.revision,
        |row| row.project_id.as_str(),
        |row| row.action.as_str(),
        |row| row.constraint_id.as_str(),
        |row| row.payload_json.as_str(),
    )
    .map_err(|message| AppError::Storage(storage::StorageError::InvalidData(message)))
}

fn load_constraints(
    store: &WorkspaceStore,
    project_id: &str,
) -> Result<(i64, Vec<ProjectConstraint>)> {
    let revision = store.constraint_revision(project_id)?;
    let revisions = store.list_constraint_revisions(project_id)?;
    let (replayed, active) = replay_constraint_revisions(project_id, &revisions)?;
    if replayed != revision {
        return Err(AppError::Storage(storage::StorageError::InvalidData(
            format!("constraint revision index {revision} does not match history {replayed}"),
        )));
    }
    Ok((replayed, active))
}

fn prepare_confirmation(
    store: &WorkspaceStore,
    project_id: &str,
    constraint: &ProjectConstraint,
    now: i64,
) -> Result<(i64, String, EventRecord)> {
    let project = store
        .get_project(project_id)?
        .ok_or_else(|| AppError::NotFound(format!("project {project_id}")))?;
    let (revision, active) = load_constraints(store, project_id)?;
    if active
        .iter()
        .any(|item| item.constraint_id == constraint.constraint_id)
    {
        return Err(AppError::Conflict(format!(
            "constraint {} is already active",
            constraint.constraint_id
        )));
    }
    validate_new_constraint(store, &project, constraint, now)?;
    let next = revision + 1;
    let payload = serde_json::to_string(constraint)?;
    let event = EventRecord {
        event_id: 0,
        project_id: project_id.to_owned(),
        scenario_id: None,
        run_id: None,
        event_type: "constraint.confirmed".into(),
        payload_json: serde_json::json!({
            "revision": next,
            "constraint_id": constraint.constraint_id.as_str(),
            "constraint": constraint,
        })
        .to_string(),
        created_at: now,
    };
    Ok((next, payload, event))
}

fn validate_new_constraint(
    store: &WorkspaceStore,
    project: &ProjectRecord,
    constraint: &ProjectConstraint,
    now: i64,
) -> Result<()> {
    constraints::validate_shape(constraint).map_err(AppError::InvalidInput)?;
    if constraint.project_id != project.project_id {
        return Err(AppError::InvalidInput(
            "constraint project_id must match the request project".into(),
        ));
    }
    if constraint.model_version != project.base_doc_hash {
        return Err(AppError::InvalidInput(
            "constraint model_version must match the project model version".into(),
        ));
    }
    if constraint.expires_at <= now {
        return Err(AppError::InvalidInput(
            "constraint expires_at must be in the future".into(),
        ));
    }
    let known: HashSet<String> = store
        .list_scenarios_by_project(&project.project_id)?
        .into_iter()
        .map(|scenario| scenario.scenario_id)
        .collect();
    for scenario in &constraint.scenario_ids {
        if !known.contains(scenario) {
            return Err(AppError::InvalidInput(format!(
                "scenario {scenario} does not belong to project {}",
                project.project_id
            )));
        }
    }
    Ok(())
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

// Keep the input, parsed document and geometry buffers from overlapping at peak.
fn geometry_model_from_bytes(doc_hash: &str, bytes: Vec<u8>) -> Result<HydroModel> {
    let doc = document_from_bytes(doc_hash, &bytes)?;
    drop(bytes);
    HydroModel::from_document(&doc).map_err(AppError::Domain)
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

fn resolve_workspace_artifact_dir(
    workspace_root: &Path,
    run_id: &str,
    stored: &str,
) -> Result<PathBuf> {
    let resolved = resolve_workspace_facts_path(workspace_root, run_id, stored)?;
    if !resolved.is_dir() {
        return Err(AppError::NotFound(format!(
            "artifact directory for run {run_id} is missing"
        )));
    }
    Ok(resolved)
}

#[allow(clippy::too_many_arguments)]
fn legacy_summary_from_run(
    workspace_root: &Path,
    run: &RunRecord,
    engine: &str,
    specific_gravity: Ratio,
    geom_node_ids: &[String],
    geom_link_ids: &[String],
    allow_extra_result_elements: bool,
) -> Result<(ResultSummaryArrays, i64, i64, Vec<i64>)> {
    let Some(facts_rel) = run.facts_path.as_deref() else {
        return Ok((ResultSummaryArrays::default(), 0, 0, Vec::new()));
    };
    let path = resolve_workspace_facts_path(workspace_root, &run.run_id, facts_rel)?;
    let bytes = fs::read(path)?;
    if engine == "epanet" {
        let facts: Facts = serde_json::from_slice(&bytes)?;
        let node_remap = build_element_remap(
            "node",
            &facts.node_ids,
            geom_node_ids,
            allow_extra_result_elements,
        )
        .map_err(|e| AppError::InvalidInput(format!("legacy node remap failed: {e}")))?;
        let link_remap = build_element_remap(
            "link",
            &facts.link_ids,
            geom_link_ids,
            allow_extra_result_elements,
        )
        .map_err(|e| AppError::InvalidInput(format!("legacy link remap failed: {e}")))?;
        let vel_scale = velocity_scale(&facts.velocity_unit);
        let mut min_p = vec![None; facts.node_ids.len()];
        let mut max_p = vec![None; facts.node_ids.len()];
        for step in &facts.steps {
            for (idx, j) in step.junctions.iter().enumerate() {
                let p_mpa = facts.pressure_unit.to_si(j.pressure, specific_gravity).0 / 1_000_000.0;
                if p_mpa.is_finite() {
                    if let Some(slot) = min_p.get_mut(idx)
                        && slot.is_none_or(|c| p_mpa < c)
                    {
                        *slot = Some(p_mpa);
                    }
                    if let Some(slot) = max_p.get_mut(idx)
                        && slot.is_none_or(|c| p_mpa > c)
                    {
                        *slot = Some(p_mpa);
                    }
                }
            }
        }
        let link_primary = facts
            .link_max_velocity
            .iter()
            .map(|v| v.map(|x| x.abs() * vel_scale))
            .collect();
        let times = (0..facts.report_periods)
            .map(|k| {
                i64::from(facts.report_start_seconds)
                    + (k as i64) * i64::from(facts.report_step_seconds)
            })
            .collect();
        let raw_summary = ResultSummaryArrays {
            node_primary: min_p,
            node_secondary: max_p,
            link_primary,
            link_secondary: Vec::new(),
            extreme_node_id: element_at(&facts.node_ids, facts.internal.minimum_pressure.index),
            extreme_link_id: element_at(&facts.link_ids, facts.internal.maximum_velocity.index),
        };
        return Ok((
            remap_summary_to_geometry(&raw_summary, &node_remap, &link_remap),
            i64::from(facts.report_start_seconds),
            i64::from(facts.report_step_seconds),
            times,
        ));
    }
    let facts: SwmmFacts = serde_json::from_slice(&bytes)?;
    let swmm_link_ids: Vec<String> = facts.links.iter().map(|l| l.id.clone()).collect();
    let node_remap = build_element_remap(
        "node",
        &facts.node_ids,
        geom_node_ids,
        allow_extra_result_elements,
    )
    .map_err(|e| AppError::InvalidInput(format!("legacy swmm node remap failed: {e}")))?;
    let link_remap = build_element_remap(
        "link",
        &swmm_link_ids,
        geom_link_ids,
        allow_extra_result_elements,
    )
    .map_err(|e| AppError::InvalidInput(format!("legacy swmm link remap failed: {e}")))?;
    let len_scale = if facts.length_unit.eq_ignore_ascii_case("ft") {
        FOOT_M
    } else {
        1.0
    };
    let vel_scale = velocity_scale(&facts.velocity_unit);
    let flow_unit = facts.flow_unit.parse::<SwmmFlowUnit>().ok();
    let times = (1..=facts.report_periods)
        .map(|k| (k as i64) * i64::from(facts.report_step_seconds))
        .collect();
    let raw_summary = ResultSummaryArrays {
        node_primary: facts
            .node_max_depth
            .iter()
            .map(|d| d.map(|v| v * len_scale))
            .collect(),
        node_secondary: facts
            .node_max_flooding
            .iter()
            .map(|q| q.and_then(|v| flow_unit.map(|u| u.flow_to_si(v).0)))
            .collect(),
        link_primary: facts.link_max_relative_depth.clone(),
        link_secondary: facts
            .link_max_velocity
            .iter()
            .map(|v| v.map(|x| x.abs() * vel_scale))
            .collect(),
        extreme_node_id: facts
            .internal
            .flooding_rate
            .as_ref()
            .filter(|p| p.value > 0.0)
            .or(facts.internal.node_depth.as_ref())
            .map(|p| p.id.clone()),
        extreme_link_id: facts
            .internal
            .relative_water_depth
            .as_ref()
            .map(|p| p.id.clone()),
    };
    Ok((
        remap_summary_to_geometry(&raw_summary, &node_remap, &link_remap),
        i64::from(facts.report_step_seconds),
        i64::from(facts.report_step_seconds),
        times,
    ))
}

fn legacy_series_from_facts(
    workspace_root: &Path,
    scenario_id: &str,
    run: &RunRecord,
    metric: &str,
    element_id: &str,
    specific_gravity: Ratio,
) -> Result<ElementSeriesResponse> {
    if metric != "pressure_mpa" {
        return Err(AppError::NotFound(format!(
            "legacy run {} has no chunked time series for metric {metric}",
            run.run_id
        )));
    }
    let facts_rel = run
        .facts_path
        .as_deref()
        .ok_or_else(|| AppError::NotFound(format!("run {} has no facts.json", run.run_id)))?;
    let path = resolve_workspace_facts_path(workspace_root, &run.run_id, facts_rel)?;
    let facts: Facts = serde_json::from_slice(&fs::read(path)?)?;
    let idx = facts
        .node_ids
        .iter()
        .position(|id| id.eq_ignore_ascii_case(element_id))
        .ok_or_else(|| AppError::NotFound(format!("node {element_id} not found")))?;
    let canonical = facts.node_ids[idx].clone();
    let points = facts
        .steps
        .iter()
        .map(|step| {
            let value = step.junctions.get(idx).and_then(|j| {
                let p_mpa = facts.pressure_unit.to_si(j.pressure, specific_gravity).0 / 1_000_000.0;
                p_mpa.is_finite().then_some(p_mpa)
            });
            SeriesPoint {
                time_seconds: i64::from(step.time_seconds),
                value,
            }
        })
        .collect();
    Ok(ElementSeriesResponse {
        scenario_id: scenario_id.to_owned(),
        run_id: run.run_id.clone(),
        metric: "pressure_mpa".to_owned(),
        unit: "MPa".to_owned(),
        element_id: canonical,
        element_kind: ResultElementKind::Node,
        source: ExtremeSource::InternalStepPeak,
        points,
    })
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
    let latest_raw_output = latest_run
        .as_ref()
        .map(|run| crate::storage::raw_output_state::snapshot_for_run(store, run));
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
        latest_raw_output,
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

fn effective_budget(options: &RunOptions, kind: ModelKind) -> Option<u64> {
    match kind {
        ModelKind::Swmm => effective_swmm_options(options).max_output_bytes,
        ModelKind::Epanet => options.max_output_bytes,
    }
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

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(path: PathBuf) -> Self {
        Self(path)
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct CandidateSandboxOutcome {
    evaluation: EvaluationReport,
    min_pressure_pa: Option<f64>,
    max_relative_depth: Option<f64>,
}

struct CandidateSandboxFailure {
    reason: &'static str,
    detail: String,
    executed: bool,
}

impl CandidateSandboxFailure {
    fn execution(executed: bool, detail: String) -> Self {
        Self {
            reason: "execution_failed",
            detail,
            executed,
        }
    }

    fn quota(detail: String) -> Self {
        Self {
            reason: "quota_exceeded",
            detail,
            executed: false,
        }
    }
}

fn sandbox_run_error(error: io::Error) -> CandidateSandboxFailure {
    let detail = error.to_string();
    let quota = detail.contains("max_output_bytes")
        || detail.contains("task directory quota")
        || detail.contains("task directory usage");
    CandidateSandboxFailure {
        reason: if quota {
            "quota_exceeded"
        } else {
            "execution_failed"
        },
        detail,
        executed: true,
    }
}

fn cost_budget_rejection(
    comparison: &CostComparison,
    max_cost_delta_cny: Option<f64>,
) -> Option<String> {
    if comparison.target_completeness != CostCompleteness::Complete {
        return Some(format!(
            "target cost estimate is incomplete ({:?})",
            comparison.target_completeness
        ));
    }
    if !comparison.delta_cost_cny.is_finite() || !comparison.target_total_cost_cny.is_finite() {
        return Some("candidate cost estimate is not finite".into());
    }
    if let Some(limit) = max_cost_delta_cny
        && comparison.delta_cost_cny.abs() > limit
    {
        return Some(format!(
            "delta_cost_cny {} exceeds max_cost_delta_cny {limit}",
            comparison.delta_cost_cny
        ));
    }
    None
}

fn extract_hydraulic_metrics(input: &EvaluationInput) -> (Option<f64>, Option<f64>) {
    let mut min_pressure: Option<f64> = None;
    let mut max_depth: Option<f64> = None;
    for observation in &input.observations {
        if !observation.value.is_finite() {
            continue;
        }
        if observation.metric_key == "water.min_pressure_pa" {
            min_pressure = Some(match min_pressure {
                Some(current) => current.min(observation.value),
                None => observation.value,
            });
        }
        if observation.metric_key == "drainage.max_relative_water_depth" {
            max_depth = Some(match max_depth {
                Some(current) => current.max(observation.value),
                None => observation.value,
            });
        }
    }
    (min_pressure, max_depth)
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
    use crate::constraints::{ConstraintField, ObjectType};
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

    struct FaultWorkspace(PathBuf);

    impl FaultWorkspace {
        fn new(case: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "hydro-0c8-fault-{case}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for FaultWorkspace {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn corrupted_constraint_revision_history_fails_closed_without_writeback() {
        let workspace = FaultWorkspace::new("gap");
        let fixture = fs::canonicalize(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/0a1/epanet_us_dw.inp"),
        )
        .unwrap();
        let service = WorkspaceService::open(&workspace.0, PathBuf::from("unused-worker")).unwrap();
        let (project, scenario) = service
            .create_project_from_inp("fault", &fixture, ScenarioType::DesignStorm, "")
            .unwrap();
        let expires = unix_seconds() + 3600;
        let constraint = |id: &str, object: &str, field: ConstraintField| ProjectConstraint {
            constraint_id: id.into(),
            project_id: project.project_id.clone(),
            model_version: project.base_doc_hash.clone(),
            scenario_ids: vec![scenario.scenario_id.clone()],
            object_type: ObjectType::Pipe,
            object_ids: vec![object.into()],
            fields: vec![field],
            expires_at: expires,
        };
        for item in [
            constraint("c1", "P10", ConstraintField::Diameter),
            constraint("c2", "P11", ConstraintField::Length),
            constraint("c3", "P10", ConstraintField::Roughness),
        ] {
            service
                .confirm_constraint(&project.project_id, item)
                .unwrap();
        }
        assert_eq!(
            service
                .constraint_state(&project.project_id)
                .unwrap()
                .revision,
            3
        );
        drop(service);

        let db_path = workspace.0.join("workbench.sqlite3");
        let remove_revision = |revision: i64| {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            let deleted = conn
                .execute(
                    "DELETE FROM project_constraint_revisions WHERE project_id = ?1 AND revision = ?2;",
                    rusqlite::params![project.project_id, revision],
                )
                .unwrap();
            assert_eq!(deleted, 1);
        };
        let assert_corrupted = || {
            let service =
                WorkspaceService::open(&workspace.0, PathBuf::from("unused-worker")).unwrap();
            let is_invalid_history = |error: AppError| {
                matches!(
                    error,
                    AppError::Storage(storage::StorageError::InvalidData(_))
                )
            };
            assert!(is_invalid_history(
                service.constraint_state(&project.project_id).unwrap_err()
            ));
            let catalog = PipeCatalog::default();
            let price_book = PriceBook::sample_reference();
            let plan = PatchPlan {
                operations: vec![hydro_domain::patch::PatchOperation::SetAttribute {
                    selector: hydro_domain::patch::ElementSelector::ByIds(vec!["P11".into()]),
                    attribute: hydro_domain::patch::Attribute::Diameter,
                    value: hydro_domain::patch::ValueChange::Absolute(12.0),
                }],
            };
            assert!(is_invalid_history(
                service
                    .preview_scenario_patch(
                        &scenario.scenario_id,
                        &plan,
                        &catalog,
                        None,
                        &price_book,
                    )
                    .unwrap_err()
            ));
            assert!(is_invalid_history(
                service
                    .revoke_constraint(&project.project_id, "c1")
                    .unwrap_err()
            ));
        };

        remove_revision(2);
        assert_corrupted();
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let revisions: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM project_constraint_revisions WHERE project_id = ?1;",
                [&project.project_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            revisions, 2,
            "fault checks must not repair or add revisions"
        );
        let scenarios: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM scenarios WHERE project_id = ?1;",
                [&project.project_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(scenarios, 1, "fault checks must not branch scenarios");
        drop(conn);

        remove_revision(1);
        assert_corrupted();
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let remaining: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM project_constraint_revisions WHERE project_id = ?1;",
                [&project.project_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(remaining, 1);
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
        assert_eq!(maximum.source, ExtremeSource::InternalStepPeak);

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
