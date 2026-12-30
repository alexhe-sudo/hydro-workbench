//! Phase 0D2 Import Session Application Service (`0D2-F`).
//!
//! Orchestrates the full multi-source HydroGraph IR pipeline:
//! - Session lifecycle with optimistic locking (`expected_revision`)
//! - Safe multi-format source snapshotting & content-addressed blob storage
//! - Layer/field mapping, CRS & control-point registration, 18-rule topology analysis
//! - Preview/apply/undo semi-automatic repairs without mutating RawLayer
//! - Re-import object remapping & hard-constraint / standard-citation dependency review
//! - Frozen 15-field preview token issuance & atomic new-project / re-import commits

use super::*;
use crate::constraints::{
    ConstraintBinding, ConstraintField, ObjectType, ProjectConstraint,
    build_constraint_bindings_with_effective, check_constraints_with_bindings,
    resolve_constraint_binding,
};
use crate::import::{
    ExpandedMemoryMeter, ImportError, ImportSafetyBudget, LayerSummaryItem,
    encode_draft_geometry_hwg1, freeze_source_file, parse_source_to_raw_with_meter,
    summarize_import_layers,
};
use crate::storage::{
    ApprovedCitationSnapshot, ConstraintBindingRow, DependencyReviewRecord,
    DependencyReviewUpdateItem, HydroGraphBindingRecord, HydroGraphSnapshotRecord,
    ImportRepairRecord, ImportSessionRecord, ImportSessionUpdate, ImportSourceRecord,
    ObjectRemapRecord, ScenarioGraphBindingRecord, StorageError, approved_citations_hash_of,
};
use hydro_domain::hydrograph::{
    BaselineObjectSummary, BindingState, CrsDefinition, DependencyDecision, DependencyImpact,
    DependencyKind, DiagnosticsCounts, ExistingDependencyRef, ExportDefaultEntry, ExportPlan,
    GraphIssue, HydroGraphSnapshot, ImportMappingConfig, ObjectRemap, ObjectUid, Point2D, RawLayer,
    ReadinessStates, RemapKind, RepairAction, RepairPreview, ReviewStatus, SemanticLayer,
    SourceKind, SourceSnapshotMeta, TopologyGraph, UnitPolicy, build_and_analyze_topology,
    canonical_json_hash, compute_dependency_impact_fingerprint, compute_reimport_remaps,
    derive_object_uid, evaluate_dependency_impacts, export_topology_to_inp,
    preview_and_apply_repairs, try_build_semantic_layer, validate_and_resolve_crs,
};
use hydro_domain::inp::InpDocument;
use hydro_domain::model::{HydroModel, ModelKind};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

const PREVIEW_TOKEN_TTL_SECS: i64 = 1800; // 30 min
const MAX_ISSUES_PAGE_SIZE: usize = 500;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateImportSessionRequest {
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub base_scenario_id: Option<String>,
    pub target_engine: ModelKind,
    #[serde(default)]
    pub project_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddImportSourceRequest {
    pub expected_revision: i64,
    pub path: String,
    #[serde(default)]
    pub kind_hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddImportSourceResponse {
    pub session: ImportSessionSummary,
    pub source: SourceSnapshotMeta,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportLayersResponse {
    pub session_id: String,
    pub revision: i64,
    pub layers: Vec<LayerSummaryItem>,
    pub columns: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetImportMappingRequest {
    pub expected_revision: i64,
    pub mapping: ImportMappingConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetImportCrsRequest {
    pub expected_revision: i64,
    pub crs: CrsDefinition,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RevisionRequest {
    pub expected_revision: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ImportIssuesQuery {
    #[serde(default)]
    pub severity: Option<String>,
    #[serde(default)]
    pub rule_id: Option<String>,
    #[serde(default)]
    pub page: Option<usize>,
    #[serde(default)]
    pub page_size: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IssuePageResponse {
    pub session_id: String,
    pub revision: i64,
    pub total: usize,
    pub page: usize,
    pub page_size: usize,
    pub counts: DiagnosticsCounts,
    pub items: Vec<GraphIssue>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewRepairsRequest {
    pub expected_revision: i64,
    pub actions: Vec<RepairAction>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepairPreviewResponse {
    pub session_id: String,
    pub base_revision: i64,
    pub before_graph_hash: String,
    pub after_graph_hash: String,
    pub preview_hash: String,
    pub actions: Vec<RepairAction>,
    pub resolved_issue_ids: Vec<String>,
    pub introduced_issues: Vec<GraphIssue>,
    pub remaps: Vec<ObjectRemap>,
    pub dependency_impacts: Vec<DependencyImpact>,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplyRepairsRequest {
    pub expected_revision: i64,
    pub actions: Vec<RepairAction>,
    #[serde(default)]
    pub reason: Option<String>,
    /// Mandatory non-empty preview credential returned by `preview_import_repairs` (`P0-O`).
    /// Missing or null fields are rejected during deserialization; blank values are rejected
    /// by the service.
    pub expected_preview_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemapReviewResponse {
    pub session_id: String,
    pub revision: i64,
    pub remaps: Vec<ObjectRemap>,
    pub dependency_impacts: Vec<DependencyImpact>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DependencyDecisionInput {
    pub impact_id: String,
    pub decision: DependencyDecision,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub replacement_constraint_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewDependenciesRequest {
    pub expected_revision: i64,
    pub decisions: Vec<DependencyDecisionInput>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewExportRequest {
    pub expected_revision: i64,
    #[serde(default)]
    pub title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportPreviewResponse {
    pub session_id: String,
    pub revision: i64,
    pub preview_token: String,
    pub expires_at: String,
    pub engine: ModelKind,
    pub graph_hash: String,
    pub inp_hash: String,
    pub node_count: usize,
    pub link_count: usize,
    pub total_length_m: f64,
    pub source_coverage_ratio: f64,
    pub unresolved_blockers: Vec<String>,
    pub unresolved_dependency_impacts: Vec<String>,
    pub explicit_defaults: Vec<ExportDefaultEntry>,
    pub readiness: ReadinessStates,
    pub inp_preview_lines: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitImportRequest {
    pub expected_revision: i64,
    pub preview_token: String,
    #[serde(default)]
    pub project_name: Option<String>,
    #[serde(default)]
    pub scenario_name: Option<String>,
    #[serde(default)]
    pub scenario_type: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportCommitResult {
    pub project_id: String,
    pub scenario_id: String,
    pub graph_snapshot_id: String,
    pub doc_hash: String,
    pub object_count: usize,
    pub event_id: i64,
    pub unresolved_blockers: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CancelImportResponse {
    pub cancelled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportSessionSummary {
    pub session_id: String,
    pub project_id: Option<String>,
    pub base_scenario_id: Option<String>,
    pub target_engine: ModelKind,
    pub status: String,
    pub revision: i64,
    pub source_count: usize,
    pub sources: Vec<SourceSnapshotMeta>,
    pub snapshot_id: Option<String>,
    pub node_count: usize,
    pub link_count: usize,
    pub counts: DiagnosticsCounts,
    pub pending_dependency_reviews: usize,
    pub export_token_valid: bool,
    pub readiness: Option<ReadinessStates>,
    pub can_undo: bool,
}

/// Complete 15-field server-side frozen export preview token binding (`0D2-P0-15`).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct FrozenImportPreviewPayload {
    project_id: Option<String>,
    base_scenario_id: Option<String>,
    base_doc_hash: Option<String>,
    import_session_id: String,
    session_revision: i64,
    source_set_hash: String,
    mapping_hash: String,
    crs_hash: String,
    graph_hash: String,
    repair_plan_hash: String,
    remap_hash: String,
    dependency_review_hash: String,
    constraint_revision: Option<i64>,
    export_inp_hash: String,
    expires_at: i64,
    /// Content-addressed blob relpath of the exact verified INP text frozen at preview time.
    inp_blob_relpath: String,
    inp_blob_blake3: String,
    snapshot_id: String,
    object_count: usize,
    engine: ModelKind,
    /// Full approved project-citation set hash frozen at export preview time (`P0-G`).
    #[serde(default)]
    approval_citation_hash: Option<String>,
}

/// One approved project-memory citation frozen with its resolved scenario/object
/// UID/version binding so reports never read later approvals (`P0-G`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FrozenCitationBinding {
    pub citation: ApprovedCitationSnapshot,
    pub scenario_id: Option<String>,
    pub model_version: Option<String>,
    pub target_engine_ids: Vec<String>,
    pub target_uids: Vec<ObjectUid>,
}

/// Full serialized snapshot blob stored in content-addressed files (not bloated inside SQLite).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedGraphBlob {
    snapshot: HydroGraphSnapshot,
    semantic: SemanticLayer,
    graph: TopologyGraph,
    /// Cumulative active repair remaps belonging to this snapshot so undo restores exact lineage (`P0-I`).
    #[serde(default)]
    repair_remaps: Vec<ObjectRemap>,
    /// Project hard-constraint revision actually evaluated when this snapshot was analyzed (`P0-C`).
    #[serde(default)]
    analyzed_constraint_revision: Option<i64>,
    /// Mapping configuration active when this snapshot was produced, restored atomically on undo (`P0-I`).
    #[serde(default)]
    mapping: Option<ImportMappingConfig>,
    /// Hash over the complete approved citation set evaluated for this snapshot (`P0-G`).
    #[serde(default)]
    approval_citation_hash: Option<String>,
    /// Frozen approved citations with resolved scenario/object UID/version binding (`P0-G`).
    #[serde(default)]
    frozen_approved_citations: Vec<FrozenCitationBinding>,
}

/// Invalidated standard/project-memory citation details collected for a scenario's report (`P0-G`).
#[derive(Debug, Clone, Default)]
pub(crate) struct InvalidatedCitationSummary {
    pub memory_ids: BTreeSet<String>,
    pub rule_ids: BTreeSet<String>,
    pub descriptions: Vec<String>,
}

const SUPERSEDED_REPLACEMENT_PREFIX: &str = "[replacement_constraint:";

fn encode_replacement_note(note: &str, replacement_id: &str) -> String {
    format!("{SUPERSEDED_REPLACEMENT_PREFIX}{replacement_id}] {note}")
}

fn extract_replacement_constraint_id(note: &str) -> Option<String> {
    let rest = note.strip_prefix(SUPERSEDED_REPLACEMENT_PREFIX)?;
    let end = rest.find(']')?;
    let id = rest[..end].trim();
    if id.is_empty() {
        None
    } else {
        Some(id.to_owned())
    }
}

fn compute_repair_preview_hash(
    session_id: &str,
    base_revision: i64,
    before_graph_hash: &str,
    after_graph_hash: &str,
    actions: &[RepairAction],
) -> Result<String> {
    #[derive(Serialize)]
    struct RepairPreviewHashPayload<'a> {
        session_id: &'a str,
        base_revision: i64,
        before_graph_hash: &'a str,
        after_graph_hash: &'a str,
        actions: &'a [RepairAction],
    }
    canonical_json_hash(&RepairPreviewHashPayload {
        session_id,
        base_revision,
        before_graph_hash,
        after_graph_hash,
        actions,
    })
    .map_err(AppError::Domain)
}

fn compute_session_config_hashes(
    store: &WorkspaceStore,
    session: &ImportSessionRecord,
) -> Result<(String, String, String, Vec<SourceSnapshotMeta>)> {
    let source_rows = store
        .list_import_sources(&session.session_id)
        .map_err(map_storage_err)?;
    let mut metas: Vec<SourceSnapshotMeta> = source_rows
        .iter()
        .map(|r| serde_json::from_str(&r.meta_json))
        .collect::<std::result::Result<_, _>>()?;
    let mut sorted = metas.clone();
    sorted.sort_by(|a, b| {
        a.source_id
            .cmp(&b.source_id)
            .then(a.content_blake3.cmp(&b.content_blake3))
    });
    let source_set_hash = canonical_json_hash(&sorted).map_err(AppError::Domain)?;
    let mapping: ImportMappingConfig = serde_json::from_str(&session.mapping_json)?;
    let crs: CrsDefinition = serde_json::from_str(&session.crs_json)?;
    let mapping_hash = canonical_json_hash(&mapping).map_err(AppError::Domain)?;
    let crs_hash = canonical_json_hash(&crs).map_err(AppError::Domain)?;
    // Keep metas in source_rows order for deterministic source listing
    metas.sort_by(|a, b| {
        a.source_id
            .cmp(&b.source_id)
            .then(a.content_blake3.cmp(&b.content_blake3))
    });
    Ok((source_set_hash, mapping_hash, crs_hash, metas))
}

fn object_type_covers(replacement: ObjectType, original: ObjectType) -> bool {
    if replacement == original {
        return true;
    }
    replacement == ObjectType::Link
        && matches!(
            original,
            ObjectType::Pipe | ObjectType::Conduit | ObjectType::Pump | ObjectType::Valve
        )
}

fn field_covers(replacement: &[ConstraintField], original: ConstraintField) -> bool {
    if replacement.contains(&original) {
        return true;
    }
    matches!(
        original,
        ConstraintField::Roughness | ConstraintField::ManningN
    ) && (replacement.contains(&ConstraintField::Roughness)
        || replacement.contains(&ConstraintField::ManningN))
}

fn collect_supersede_edges(
    store: &WorkspaceStore,
    project_id: &str,
) -> Result<BTreeMap<String, Vec<String>>> {
    let mut edges: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for row in store
        .list_constraint_revisions(project_id)
        .map_err(map_storage_err)?
    {
        if row.action != "supersede" {
            continue;
        }
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&row.payload_json)
            && let Some(new_id) = value.get("constraint_id").and_then(|v| v.as_str())
        {
            edges
                .entry(row.constraint_id)
                .or_default()
                .push(new_id.to_owned());
        }
    }
    for review in store
        .list_dependency_reviews_by_project(project_id)
        .map_err(map_storage_err)?
    {
        if review.decision.as_deref() != Some("create_superseded_constraint") {
            continue;
        }
        if let Some(replacement) = extract_replacement_constraint_id(&review.review_note) {
            edges
                .entry(review.dependency_id)
                .or_default()
                .push(replacement);
        }
    }
    Ok(edges)
}

fn ensure_no_supersede_cycle(
    store: &WorkspaceStore,
    project_id: &str,
    extra_edges: &[(String, String)],
) -> Result<()> {
    let mut edges = collect_supersede_edges(store, project_id)?;
    for (from, to) in extra_edges {
        edges.entry(from.clone()).or_default().push(to.clone());
    }
    for start in edges.keys() {
        let mut stack: Vec<String> = edges.get(start).cloned().unwrap_or_default();
        let mut visited: BTreeSet<String> = BTreeSet::new();
        while let Some(node) = stack.pop() {
            if node == *start {
                return Err(AppError::ValidationBlocked(format!(
                    "替代约束链存在循环（约束 {start} 经替代链回到自身），禁止生成循环替代"
                )));
            }
            if !visited.insert(node.clone()) {
                continue;
            }
            if let Some(next) = edges.get(&node) {
                stack.extend(next.iter().cloned());
            }
        }
    }
    Ok(())
}

fn session_target_scenario_ancestry(
    store: &WorkspaceStore,
    session: &ImportSessionRecord,
) -> Result<Vec<String>> {
    if let Some(base_id) = session.base_scenario_id.as_deref() {
        return store
            .scenario_ancestor_ids(base_id)
            .map_err(map_storage_err);
    }
    if let Some(project_id) = session.project_id.as_deref() {
        let scenarios = store
            .list_scenarios_by_project(project_id)
            .map_err(map_storage_err)?;
        if let Some(root) = scenarios
            .into_iter()
            .find(|s| s.parent_id.is_none())
            .map(|s| s.scenario_id)
        {
            return store.scenario_ancestor_ids(&root).map_err(map_storage_err);
        }
    }
    Ok(Vec::new())
}

fn effective_target_ids_for_constraint(
    store: &WorkspaceStore,
    session: &ImportSessionRecord,
    dependency_id: &str,
    active_constraints: &[ProjectConstraint],
    review_rows: &[DependencyReviewRecord],
) -> Result<Vec<String>> {
    let mut ids: Vec<String> = if let (Some(pid), Some(bsid)) = (
        session.project_id.as_deref(),
        session.base_scenario_id.as_deref(),
    ) {
        let base_bindings = load_effective_bindings_for_scenario(store, pid, bsid)?;
        if let Some(binding) = base_bindings
            .iter()
            .find(|binding| binding.constraint_id == dependency_id)
        {
            if !binding.target_engine_ids.is_empty() {
                binding.target_engine_ids.clone()
            } else {
                active_constraints
                    .iter()
                    .find(|constraint| constraint.constraint_id == dependency_id)
                    .map(|constraint| constraint.object_ids.clone())
                    .unwrap_or_default()
            }
        } else {
            active_constraints
                .iter()
                .find(|constraint| constraint.constraint_id == dependency_id)
                .map(|constraint| constraint.object_ids.clone())
                .unwrap_or_default()
        }
    } else {
        active_constraints
            .iter()
            .find(|constraint| constraint.constraint_id == dependency_id)
            .map(|constraint| constraint.object_ids.clone())
            .unwrap_or_default()
    };
    for row in review_rows
        .iter()
        .filter(|row| row.dependency_id == dependency_id)
    {
        let old_ids: Vec<String> = serde_json::from_str(&row.affected_old_ids_json)?;
        let new_ids: Vec<String> = serde_json::from_str(&row.affected_new_ids_json)?;
        ids.retain(|id| !old_ids.iter().any(|old| old.eq_ignore_ascii_case(id)));
        for id in new_ids {
            if !ids
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&id))
            {
                ids.push(id);
            }
        }
    }
    Ok(ids)
}

fn validate_superseded_replacement_constraint(
    store: &WorkspaceStore,
    project_id: &str,
    old_constraint_id: &str,
    replacement_id: &str,
    required_target_ids: &[String],
    scenario_ancestry: &[String],
    now: i64,
) -> Result<()> {
    let trimmed = replacement_id.trim();
    if trimmed.is_empty() {
        return Err(AppError::ValidationBlocked(format!(
            "硬约束 {old_constraint_id} 选择替代约束（CreateSupersededConstraint）时必须提供真实的替代约束编号 replacement_constraint_id"
        )));
    }
    if trimmed == old_constraint_id {
        return Err(AppError::ValidationBlocked(format!(
            "替代约束编号 {trimmed} 不能与原硬约束 {old_constraint_id} 相同"
        )));
    }
    if required_target_ids.is_empty() {
        return Err(AppError::ValidationBlocked(format!(
            "硬约束 {old_constraint_id} 无有效目标对象，无法生成替代约束"
        )));
    }
    let project = store
        .get_project(project_id)
        .map_err(map_storage_err)?
        .ok_or_else(|| AppError::NotFound(format!("project {project_id}")))?;
    let (_, active_constraints) = load_constraints(store, project_id)?;
    let Some(old) = active_constraints
        .iter()
        .find(|c| c.constraint_id == old_constraint_id)
    else {
        return Err(AppError::ValidationBlocked(format!(
            "原硬约束 {old_constraint_id} 不存在或未在项目硬约束修订中生效"
        )));
    };
    let Some(rep) = active_constraints
        .iter()
        .find(|c| c.constraint_id == trimmed)
    else {
        return Err(AppError::ValidationBlocked(format!(
            "替代约束 {trimmed} 不存在或未在项目硬约束修订中生效，禁止解除原约束 {old_constraint_id} 阻断"
        )));
    };
    if rep.expires_at <= now {
        return Err(AppError::ValidationBlocked(format!(
            "替代约束 {trimmed} 已过期，无法替代原硬约束 {old_constraint_id}"
        )));
    }
    if rep.model_version != project.base_doc_hash {
        return Err(AppError::ValidationBlocked(format!(
            "替代约束 {trimmed} 的模型版本 {} 与项目当前基础版本 {} 不一致，无法作用于当前对象版本",
            rep.model_version, project.base_doc_hash
        )));
    }
    if scenario_ancestry.is_empty()
        || !rep
            .scenario_ids
            .iter()
            .any(|scoped| scenario_ancestry.iter().any(|sid| sid == scoped))
    {
        return Err(AppError::ValidationBlocked(format!(
            "替代约束 {trimmed} 的实际适用范围 {:?} 未覆盖当前工况祖先链 {:?}，禁止解除原约束 {old_constraint_id} 阻断",
            rep.scenario_ids, scenario_ancestry
        )));
    }
    if !object_type_covers(rep.object_type, old.object_type) {
        return Err(AppError::ValidationBlocked(format!(
            "替代约束 {trimmed} 的对象类型 {:?} 未覆盖原约束 {old_constraint_id} 的类型 {:?}",
            rep.object_type, old.object_type
        )));
    }
    let missing_fields: Vec<&ConstraintField> = old
        .fields
        .iter()
        .filter(|field| !field_covers(&rep.fields, **field))
        .collect();
    if !missing_fields.is_empty() {
        return Err(AppError::ValidationBlocked(format!(
            "替代约束 {trimmed} 的受保护字段 {:?} 未覆盖原约束 {old_constraint_id} 的字段（缺失 {:?}），禁止解除阻断",
            rep.fields, missing_fields
        )));
    }
    let missing: Vec<&String> = required_target_ids
        .iter()
        .filter(|target| {
            !rep.object_ids
                .iter()
                .any(|oid| oid.eq_ignore_ascii_case(target))
        })
        .collect();
    if !missing.is_empty() {
        return Err(AppError::ValidationBlocked(format!(
            "替代约束 {trimmed} 未覆盖全部有效目标对象（缺失 {:?}），禁止解除原硬约束 {old_constraint_id} 阻断",
            missing
        )));
    }
    ensure_no_supersede_cycle(
        store,
        project_id,
        &[(old_constraint_id.to_owned(), trimmed.to_owned())],
    )?;
    Ok(())
}

fn validate_superseded_review_rows(
    store: &WorkspaceStore,
    session: &ImportSessionRecord,
    project_id: &str,
    review_rows: &[DependencyReviewRecord],
    now: i64,
) -> Result<()> {
    let (_, active_constraints) = load_constraints(store, project_id)?;
    let scenario_ancestry = session_target_scenario_ancestry(store, session)?;
    for row in review_rows {
        if row.decision.as_deref() != Some("create_superseded_constraint") {
            continue;
        }
        let rep_id = extract_replacement_constraint_id(&row.review_note).unwrap_or_default();
        let required_targets = effective_target_ids_for_constraint(
            store,
            session,
            &row.dependency_id,
            &active_constraints,
            review_rows,
        )?;
        validate_superseded_replacement_constraint(
            store,
            project_id,
            &row.dependency_id,
            &rep_id,
            &required_targets,
            &scenario_ancestry,
            now,
        )?;
    }
    Ok(())
}

fn source_kind_str(kind: SourceKind) -> &'static str {
    match kind {
        SourceKind::Dxf => "dxf",
        SourceKind::Xlsx => "xlsx",
        SourceKind::Csv => "csv",
        SourceKind::GeoJson => "geojson",
        SourceKind::Inp => "inp",
        SourceKind::Standard => "standard",
    }
}

fn map_import_error(err: ImportError) -> AppError {
    match err {
        ImportError::ForbiddenPath { code, message } => {
            AppError::Forbidden(format!("[{code}] {message}"))
        }
        ImportError::BudgetExceeded { code, message } => {
            AppError::PayloadTooLarge(format!("[{code}] {message}"))
        }
        ImportError::UnsupportedFormat {
            code,
            message,
            conversion_hint,
        } => AppError::InvalidInput(format!("[{code}] {message}。建议：{conversion_hint}")),
        ImportError::BadInput { code, message } => {
            AppError::InvalidInput(format!("[{code}] {message}"))
        }
        ImportError::Io { code, message } => AppError::InvalidInput(format!("[{code}] {message}")),
    }
}

fn map_storage_err(err: StorageError) -> AppError {
    match err {
        StorageError::SessionRevisionConflict {
            session_id,
            expected,
            actual,
        } => AppError::Conflict(format!(
            "导入会话 {session_id} 修订号冲突（预期 r{expected}，实际 r{actual}），请刷新草稿状态"
        )),
        StorageError::PreviewTokenInvalid(msg) => {
            AppError::Conflict(format!("冻结预览凭据已失效：{msg}"))
        }
        StorageError::UnresolvedDependencyBlock(msg) => AppError::ValidationBlocked(msg),
        StorageError::ApprovalCitationConflict { expected, actual } => AppError::Conflict(format!(
            "项目审批引用集合已在冻结后变更（预期 {expected}，实际 {actual}），请重新运行体检分析并复核受影响依赖"
        )),
        StorageError::NotFound(msg) => AppError::NotFound(msg),
        other => AppError::Storage(other),
    }
}

fn parse_engine_label(label: &str) -> Result<ModelKind> {
    match label.trim().to_ascii_lowercase().as_str() {
        "epanet" => Ok(ModelKind::Epanet),
        "swmm" => Ok(ModelKind::Swmm),
        other => Err(AppError::InvalidInput(format!(
            "不支持的目标求解引擎: {other}"
        ))),
    }
}

fn engine_to_label(kind: ModelKind) -> &'static str {
    match kind {
        ModelKind::Epanet => "epanet",
        ModelKind::Swmm => "swmm",
    }
}

fn default_mapping_for_engine(engine: ModelKind) -> ImportMappingConfig {
    ImportMappingConfig {
        target_engine: engine,
        link_offsets_mode: match engine {
            ModelKind::Swmm => Some(hydro_domain::units::LinkOffsets::Depth),
            ModelKind::Epanet => None,
        },
        ..ImportMappingConfig::default()
    }
}

fn now_iso_and_epoch() -> (String, i64) {
    let secs = unix_seconds();
    (format!("{secs}"), secs)
}

fn parse_binding_state(s: &str) -> BindingState {
    match s {
        "active" => BindingState::Active,
        "pending_review" => BindingState::PendingReview,
        "superseded" => BindingState::Superseded,
        "target_missing" => BindingState::TargetMissing,
        "invalidated" => BindingState::Invalidated,
        _ => BindingState::PendingReview,
    }
}

fn binding_state_str(state: BindingState) -> &'static str {
    match state {
        BindingState::Active => "active",
        BindingState::PendingReview => "pending_review",
        BindingState::Superseded => "superseded",
        BindingState::TargetMissing => "target_missing",
        BindingState::Invalidated => "invalidated",
    }
}

fn remap_kind_str(kind: RemapKind) -> &'static str {
    match kind {
        RemapKind::Unchanged => "unchanged",
        RemapKind::Renamed => "renamed",
        RemapKind::GeometryChanged => "geometry_changed",
        RemapKind::Split => "split",
        RemapKind::Merged => "merged",
        RemapKind::Deleted => "deleted",
        RemapKind::Replaced => "replaced",
        RemapKind::IdReused => "id_reused",
        RemapKind::Ambiguous => "ambiguous",
    }
}

fn parse_remap_kind(s: &str) -> RemapKind {
    match s {
        "unchanged" => RemapKind::Unchanged,
        "renamed" => RemapKind::Renamed,
        "geometry_changed" => RemapKind::GeometryChanged,
        "split" => RemapKind::Split,
        "merged" => RemapKind::Merged,
        "deleted" => RemapKind::Deleted,
        "replaced" => RemapKind::Replaced,
        "id_reused" => RemapKind::IdReused,
        _ => RemapKind::Ambiguous,
    }
}

fn parse_review_status(s: &str) -> ReviewStatus {
    match s {
        "auto_verified" => ReviewStatus::AutoVerified,
        "confirmed" => ReviewStatus::Confirmed,
        "rejected" => ReviewStatus::Rejected,
        _ => ReviewStatus::PendingReview,
    }
}

fn review_status_str(s: ReviewStatus) -> &'static str {
    match s {
        ReviewStatus::AutoVerified => "auto_verified",
        ReviewStatus::PendingReview => "pending_review",
        ReviewStatus::Confirmed => "confirmed",
        ReviewStatus::Rejected => "rejected",
    }
}

fn parse_decision_str(s: &str) -> Option<DependencyDecision> {
    match s {
        "carry_forward_to_new_targets" => Some(DependencyDecision::CarryForwardToNewTargets),
        "create_superseded_constraint" => Some(DependencyDecision::CreateSupersededConstraint),
        "mark_target_missing_and_require_admin_revoke" => {
            Some(DependencyDecision::MarkTargetMissingAndRequireAdminRevoke)
        }
        "mark_citation_needs_recheck" => Some(DependencyDecision::MarkCitationNeedsRecheck),
        _ => None,
    }
}

fn decision_str(d: DependencyDecision) -> &'static str {
    match d {
        DependencyDecision::CarryForwardToNewTargets => "carry_forward_to_new_targets",
        DependencyDecision::CreateSupersededConstraint => "create_superseded_constraint",
        DependencyDecision::MarkTargetMissingAndRequireAdminRevoke => {
            "mark_target_missing_and_require_admin_revoke"
        }
        DependencyDecision::MarkCitationNeedsRecheck => "mark_citation_needs_recheck",
    }
}

fn load_session_or_404(store: &WorkspaceStore, session_id: &str) -> Result<ImportSessionRecord> {
    store
        .get_import_session(session_id)
        .map_err(map_storage_err)?
        .ok_or_else(|| AppError::NotFound(format!("import session {session_id}")))
}

/// Loads the effective versioned [`ConstraintBinding`] records for one scenario
/// by walking its ancestry from root to the scenario itself, so nearer bindings
/// override older ones (`P0-D` consecutive re-imports).
fn load_effective_bindings_for_scenario(
    store: &WorkspaceStore,
    project_id: &str,
    scenario_id: &str,
) -> Result<Vec<ConstraintBinding>> {
    let ancestry = store
        .scenario_ancestor_ids(scenario_id)
        .map_err(map_storage_err)?;
    let mut by_constraint: BTreeMap<String, ConstraintBinding> = BTreeMap::new();
    for sid in ancestry.iter().rev() {
        for row in store
            .list_constraint_bindings_by_scenario(project_id, sid)
            .map_err(map_storage_err)?
        {
            by_constraint.insert(
                row.constraint_id.clone(),
                ConstraintBinding {
                    constraint_id: row.constraint_id,
                    scenario_id: row.scenario_id,
                    model_version: row.model_version,
                    target_uids: serde_json::from_str(&row.target_uids_json)?,
                    target_engine_ids: serde_json::from_str(&row.target_engine_ids_json)?,
                    binding_state: parse_binding_state(&row.binding_state),
                    source_remap_id: row.source_remap_id,
                },
            );
        }
    }
    Ok(by_constraint.into_values().collect())
}

/// Loads effective constraint bindings for a parent scenario and fills in any
/// missing target UIDs from the parent snapshot's object bindings, synthesizing
/// `Active` base bindings for root constraints that have no binding rows yet (`P0-D`).
fn load_base_bindings_with_resolved_uids(
    store: &WorkspaceStore,
    project_id: &str,
    scenario_id: &str,
    active_constraints: &[ProjectConstraint],
) -> Result<Vec<ConstraintBinding>> {
    let mut bindings = load_effective_bindings_for_scenario(store, project_id, scenario_id)?;
    let mut uid_by_engine_id: BTreeMap<String, ObjectUid> = BTreeMap::new();
    if let Some(graph_binding) = store
        .get_scenario_graph_binding(scenario_id)
        .map_err(map_storage_err)?
    {
        for binding in store
            .list_hydrograph_bindings(&graph_binding.snapshot_id)
            .map_err(map_storage_err)?
        {
            uid_by_engine_id.insert(
                binding.engine_id.to_ascii_uppercase(),
                ObjectUid::new(binding.object_uid),
            );
        }
    }
    for binding in &mut bindings {
        for id in &binding.target_engine_ids {
            if let Some(uid) = uid_by_engine_id.get(&id.to_ascii_uppercase())
                && !binding.target_uids.contains(uid)
            {
                binding.target_uids.push(uid.clone());
            }
        }
    }
    let base_doc_hash = store
        .get_project(project_id)
        .map_err(map_storage_err)?
        .map(|project| project.base_doc_hash)
        .unwrap_or_default();
    for constraint in active_constraints {
        if bindings
            .iter()
            .any(|binding| binding.constraint_id == constraint.constraint_id)
        {
            continue;
        }
        let target_uids = constraint
            .object_ids
            .iter()
            .filter_map(|id| uid_by_engine_id.get(&id.to_ascii_uppercase()).cloned())
            .collect();
        bindings.push(ConstraintBinding {
            constraint_id: constraint.constraint_id.clone(),
            scenario_id: scenario_id.to_owned(),
            model_version: base_doc_hash.clone(),
            target_uids,
            target_engine_ids: constraint.object_ids.clone(),
            binding_state: BindingState::Active,
            source_remap_id: None,
        });
    }
    Ok(bindings)
}

fn ensure_session_mutable(session: &ImportSessionRecord) -> Result<()> {
    if session.status == "committed" || session.status == "cancelled" {
        return Err(AppError::Conflict(format!(
            "导入会话 {} 已处于终态 ({})，不可修改",
            session.session_id, session.status
        )));
    }
    Ok(())
}

fn load_merged_raw_layer(
    store: &WorkspaceStore,
    sources: &[ImportSourceRecord],
    budget: &ImportSafetyBudget,
) -> Result<(RawLayer, Vec<SourceSnapshotMeta>)> {
    let mut merged = RawLayer::default();
    let mut metas = Vec::with_capacity(sources.len());
    // Share a single cumulative expanded-memory budget across ALL sources in the session (`P0-P`).
    let mut meter = ExpandedMemoryMeter::new(budget);
    for rec in sources {
        let mut meta: SourceSnapshotMeta = serde_json::from_str(&rec.meta_json)?;
        let bytes = store
            .read_import_blob(&rec.blob_relpath, &rec.content_blake3)
            .map_err(map_storage_err)?;
        let part = parse_source_to_raw_with_meter(&mut meta, &bytes, budget, &mut meter)
            .map_err(map_import_error)?;
        merged.entities.extend(part.entities);
        metas.push(meta);
    }
    Ok((merged, metas))
}

fn load_graph_blob_by_snapshot_record(
    store: &WorkspaceStore,
    rec: &HydroGraphSnapshotRecord,
) -> Result<PersistedGraphBlob> {
    let summary: serde_json::Value = serde_json::from_str(&rec.summary_json)?;
    let blob_blake3 = summary
        .get("blob_blake3")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AppError::InvalidInput("snapshot summary missing blob_blake3".into()))?;
    let bytes = store
        .read_import_blob(&rec.blob_relpath, blob_blake3)
        .map_err(map_storage_err)?;
    let parsed: PersistedGraphBlob = serde_json::from_slice(&bytes)?;
    Ok(parsed)
}

fn load_current_graph_blob(
    store: &WorkspaceStore,
    session: &ImportSessionRecord,
) -> Result<Option<PersistedGraphBlob>> {
    let Some(snap_id) = session.snapshot_id.as_deref() else {
        return Ok(None);
    };
    let Some(rec) = store
        .get_hydrograph_snapshot(snap_id)
        .map_err(map_storage_err)?
    else {
        return Ok(None);
    };
    Ok(Some(load_graph_blob_by_snapshot_record(store, &rec)?))
}

type BaselineDepsTuple = (
    Vec<BaselineObjectSummary>,
    Vec<ExistingDependencyRef>,
    Option<String>,
    Option<i64>,
);

fn mapping_with_assigned_layers(
    mapping: &ImportMappingConfig,
    actions: &[RepairAction],
) -> ImportMappingConfig {
    let mut next = mapping.clone();
    for action in actions {
        if let RepairAction::AssignLayer {
            layer_name,
            role,
            system_tag,
        } = action
        {
            if let Some(existing) = next
                .layers
                .iter_mut()
                .find(|layer| layer.layer_name == *layer_name)
            {
                existing.role = *role;
                existing.system_tag.clone_from(system_tag);
            } else {
                next.layers
                    .push(hydro_domain::hydrograph::LayerMappingRule {
                        layer_name: layer_name.clone(),
                        role: *role,
                        system_tag: system_tag.clone(),
                        default_material: None,
                    });
            }
        }
    }
    next
}

/// Gives every remap in a new repair batch a globally unique ID before batches
/// are accumulated (`P0-A`), so `remap_id_map` never collapses two batches that
/// both restarted at `remap-0001`.
fn assign_unique_repair_remap_ids(existing: &[ObjectRemap], batch: &mut [ObjectRemap]) {
    let mut used: BTreeSet<String> = existing
        .iter()
        .map(|remap| remap.remap_id.as_str().to_owned())
        .collect();
    let mut seq = existing.len() + 1;
    for remap in batch.iter_mut() {
        loop {
            let candidate = format!("remap-{seq:04}");
            seq += 1;
            if used.insert(candidate.clone()) {
                remap.remap_id = hydro_domain::hydrograph::RemapId::new(candidate);
                break;
            }
        }
    }
}

struct RepairApplicationPlan {
    next_graph: TopologyGraph,
    next_semantic: SemanticLayer,
    next_mapping: ImportMappingConfig,
    preview: RepairPreview,
    cumulative_repair_remaps: Vec<ObjectRemap>,
}

/// Shared repair calculation for both preview and apply (`P0-O` cumulative lineage,
/// `P0-B` mapping semantics rebuild, `P0-A` unique remap identity).
fn plan_repair_application(
    store: &WorkspaceStore,
    session: &ImportSessionRecord,
    blob: &PersistedGraphBlob,
    mapping: &ImportMappingConfig,
    crs: &CrsDefinition,
    catalog: &PipeCatalog,
    actions: &[RepairAction],
) -> Result<RepairApplicationPlan> {
    let target_mapping = mapping_with_assigned_layers(mapping, actions);
    if target_mapping == *mapping {
        let (next_graph, next_semantic, next_mapping, preview) =
            preview_and_apply_repairs(&blob.graph, &blob.semantic, mapping, crs, catalog, actions)
                .map_err(AppError::Domain)?;
        let mut cumulative = blob.repair_remaps.clone();
        let mut new_remaps = preview.remaps.clone();
        assign_unique_repair_remap_ids(&cumulative, &mut new_remaps);
        cumulative.extend(new_remaps);
        return Ok(RepairApplicationPlan {
            next_graph,
            next_semantic,
            next_mapping,
            preview,
            cumulative_repair_remaps: cumulative,
        });
    }

    // Layer semantics changed: rebuild the semantic/topology graph from the frozen
    // raw sources with the new mapping, then replay active prior repairs so already
    // repaired content is preserved rather than silently lost (`P0-B`).
    let sources = store
        .list_import_sources(&session.session_id)
        .map_err(map_storage_err)?;
    let budget = ImportSafetyBudget::default();
    let (raw, _) = load_merged_raw_layer(store, &sources, &budget)?;
    let rebuilt_semantic = try_build_semantic_layer(&raw, &target_mapping, crs, catalog)
        .map_err(|err| AppError::PayloadTooLarge(err.to_string()))?;
    let rebuilt_graph = build_and_analyze_topology(&rebuilt_semantic, &target_mapping, crs);

    let prior_records = store
        .list_import_repairs(&session.session_id)
        .map_err(map_storage_err)?;
    let mut prior_actions: Vec<RepairAction> = Vec::new();
    for rec in prior_records.iter().filter(|rec| !rec.undone) {
        let parsed: Vec<RepairAction> = serde_json::from_str(&rec.actions_json)?;
        // Current mapping already incorporates prior AssignLayer effects; only replay
        // repairs that mutate graph/semantic content.
        prior_actions.extend(
            parsed
                .into_iter()
                .filter(|action| !matches!(action, RepairAction::AssignLayer { .. })),
        );
    }

    let (base_graph, base_semantic, base_mapping, prior_remaps) = if prior_actions.is_empty() {
        (
            rebuilt_graph,
            rebuilt_semantic,
            target_mapping.clone(),
            Vec::new(),
        )
    } else {
        let (graph, semantic, next_mapping, prior_preview) = preview_and_apply_repairs(
            &rebuilt_graph,
            &rebuilt_semantic,
            &target_mapping,
            crs,
            catalog,
            &prior_actions,
        )
        .map_err(|err| {
            AppError::Conflict(format!(
                "映射变更后重建语义图时无法保留既有修复内容：{err}；请先撤销冲突修复后再修改图层语义"
            ))
        })?;
        (graph, semantic, next_mapping, prior_preview.remaps)
    };

    let (next_graph, next_semantic, next_mapping, preview) = preview_and_apply_repairs(
        &base_graph,
        &base_semantic,
        &base_mapping,
        crs,
        catalog,
        actions,
    )
    .map_err(AppError::Domain)?;

    let mut cumulative: Vec<ObjectRemap> = Vec::new();
    let mut prior_remaps = prior_remaps;
    assign_unique_repair_remap_ids(&cumulative, &mut prior_remaps);
    cumulative.extend(prior_remaps);
    let mut current_remaps = preview.remaps.clone();
    assign_unique_repair_remap_ids(&cumulative, &mut current_remaps);
    cumulative.extend(current_remaps);

    Ok(RepairApplicationPlan {
        next_graph,
        next_semantic,
        next_mapping,
        preview,
        cumulative_repair_remaps: cumulative,
    })
}

fn load_baseline_objects_and_deps(
    store: &WorkspaceStore,
    project_id: &str,
    base_scenario_id: Option<&str>,
) -> Result<BaselineDepsTuple> {
    let project = store
        .get_project(project_id)
        .map_err(map_storage_err)?
        .ok_or_else(|| AppError::NotFound(format!("project {project_id}")))?;
    let target_sid = if let Some(sid) = base_scenario_id {
        sid.to_owned()
    } else {
        let scenarios = store
            .list_scenarios_by_project(project_id)
            .map_err(map_storage_err)?;
        scenarios
            .into_iter()
            .find(|s| s.parent_id.is_none())
            .map(|s| s.scenario_id)
            .ok_or_else(|| AppError::NotFound(format!("root scenario for project {project_id}")))?
    };
    let scenario = store
        .get_scenario(&target_sid)
        .map_err(map_storage_err)?
        .ok_or_else(|| AppError::NotFound(format!("scenario {target_sid}")))?;
    if scenario.project_id != project_id {
        return Err(AppError::Forbidden(format!(
            "基准工况 {target_sid} 不属于项目 {project_id}"
        )));
    }

    // Build baseline UID lookup from prior scenario_graph_bindings if available
    let mut uid_by_key: BTreeMap<(String, String), ObjectUid> = BTreeMap::new();
    if let Some(binding) = store
        .get_scenario_graph_binding(&target_sid)
        .map_err(map_storage_err)?
    {
        for b in store
            .list_hydrograph_bindings(&binding.snapshot_id)
            .map_err(map_storage_err)?
        {
            uid_by_key.insert(
                (b.object_kind.clone(), b.engine_id.to_ascii_uppercase()),
                ObjectUid::new(b.object_uid),
            );
        }
    }

    let inp_bytes = store
        .get_inp_blob(&scenario.doc_hash)
        .map_err(map_storage_err)?;
    let inp_text = String::from_utf8(inp_bytes)
        .map_err(|e| AppError::InvalidInput(format!("baseline INP UTF-8 error: {e}")))?;
    let doc = InpDocument::parse(&inp_text).map_err(AppError::Domain)?;
    let model = HydroModel::from_document(&doc).map_err(AppError::Domain)?;

    let mut baseline = Vec::new();
    match &model {
        HydroModel::Epanet(ep) => {
            let mut coords: BTreeMap<String, Point2D> = BTreeMap::new();
            for c in &ep.coordinates {
                coords.insert(
                    c.id.to_ascii_uppercase(),
                    Point2D {
                        x: c.x.si.0,
                        y: c.y.si.0,
                    },
                );
            }
            for id in ep
                .junctions
                .iter()
                .map(|j| j.id.as_str())
                .chain(ep.reservoirs.iter().map(|r| r.id.as_str()))
                .chain(ep.tanks.iter().map(|t| t.id.as_str()))
            {
                let key = ("node".to_owned(), id.to_ascii_uppercase());
                let uid = uid_by_key.get(&key).cloned().unwrap_or_else(|| {
                    derive_object_uid("node", &scenario.doc_hash, &format!("ep-node:{id}"), "")
                });
                baseline.push(BaselineObjectSummary {
                    uid,
                    engine_id: hydro_domain::hydrograph::EngineElementId::new(id),
                    object_kind: "node".into(),
                    centroid_xy: coords.get(&id.to_ascii_uppercase()).copied(),
                    length_m: None,
                    diameter_mm: None,
                });
            }
            for p in &ep.pipes {
                let key = ("link".to_owned(), p.id.to_ascii_uppercase());
                let uid = uid_by_key.get(&key).cloned().unwrap_or_else(|| {
                    derive_object_uid("link", &scenario.doc_hash, &format!("ep-pipe:{}", p.id), "")
                });
                let c = match (
                    coords.get(&p.from.to_ascii_uppercase()),
                    coords.get(&p.to.to_ascii_uppercase()),
                ) {
                    (Some(a), Some(b)) => Some(Point2D {
                        x: (a.x + b.x) * 0.5,
                        y: (a.y + b.y) * 0.5,
                    }),
                    _ => None,
                };
                baseline.push(BaselineObjectSummary {
                    uid,
                    engine_id: hydro_domain::hydrograph::EngineElementId::new(&p.id),
                    object_kind: "link".into(),
                    centroid_xy: c,
                    length_m: Some(p.length.si.0),
                    diameter_mm: Some(p.diameter.si.0),
                });
            }
        }
        HydroModel::Swmm(sw) => {
            let mut coords: BTreeMap<String, Point2D> = BTreeMap::new();
            for c in &sw.coordinates {
                coords.insert(
                    c.id.to_ascii_uppercase(),
                    Point2D {
                        x: c.x.si.0,
                        y: c.y.si.0,
                    },
                );
            }
            let mut diams: BTreeMap<String, f64> = BTreeMap::new();
            for x in &sw.xsections {
                if let Some(d) = x.diameter() {
                    diams.insert(x.id.to_ascii_uppercase(), d.0);
                }
            }
            for id in sw
                .junctions
                .iter()
                .map(|j| j.id.as_str())
                .chain(sw.outfalls.iter().map(|o| o.id.as_str()))
                .chain(sw.storage.iter().map(|s| s.id.as_str()))
            {
                let key = ("node".to_owned(), id.to_ascii_uppercase());
                let uid = uid_by_key.get(&key).cloned().unwrap_or_else(|| {
                    derive_object_uid("node", &scenario.doc_hash, &format!("sw-node:{id}"), "")
                });
                baseline.push(BaselineObjectSummary {
                    uid,
                    engine_id: hydro_domain::hydrograph::EngineElementId::new(id),
                    object_kind: "node".into(),
                    centroid_xy: coords.get(&id.to_ascii_uppercase()).copied(),
                    length_m: None,
                    diameter_mm: None,
                });
            }
            for c in &sw.conduits {
                let key = ("link".to_owned(), c.id.to_ascii_uppercase());
                let uid = uid_by_key.get(&key).cloned().unwrap_or_else(|| {
                    derive_object_uid("link", &scenario.doc_hash, &format!("sw-cond:{}", c.id), "")
                });
                let cent = match (
                    coords.get(&c.from.to_ascii_uppercase()),
                    coords.get(&c.to.to_ascii_uppercase()),
                ) {
                    (Some(a), Some(b)) => Some(Point2D {
                        x: (a.x + b.x) * 0.5,
                        y: (a.y + b.y) * 0.5,
                    }),
                    _ => None,
                };
                baseline.push(BaselineObjectSummary {
                    uid,
                    engine_id: hydro_domain::hydrograph::EngineElementId::new(&c.id),
                    object_kind: "link".into(),
                    centroid_xy: cent,
                    length_m: Some(c.length.si.0),
                    diameter_mm: diams.get(&c.id.to_ascii_uppercase()).copied(),
                });
            }
        }
    }

    let (constraint_rev, active_constraints) = load_constraints(store, project_id)?;
    let base_bindings = load_effective_bindings_for_scenario(store, project_id, &target_sid)?;
    let mut deps = Vec::new();
    let baseline_uid_by_id: BTreeMap<String, ObjectUid> = baseline
        .iter()
        .map(|b| (b.engine_id.as_str().to_ascii_uppercase(), b.uid.clone()))
        .collect();
    for c in &active_constraints {
        let base_binding = base_bindings
            .iter()
            .find(|binding| binding.constraint_id == c.constraint_id);
        // A superseded constraint on the base lineage stays superseded and must not
        // be resurrected as a new blocking dependency (`P0-D`).
        if let Some(binding) = base_binding
            && binding.binding_state == BindingState::Superseded
        {
            continue;
        }
        let target_engine_ids: Vec<String> = match base_binding {
            Some(binding) if !binding.target_engine_ids.is_empty() => {
                binding.target_engine_ids.clone()
            }
            _ => c.object_ids.clone(),
        };
        let mut target_uids = base_binding
            .map(|binding| binding.target_uids.clone())
            .unwrap_or_default();
        for id in &target_engine_ids {
            if let Some(uid) = baseline_uid_by_id.get(&id.to_ascii_uppercase())
                && !target_uids.contains(uid)
            {
                target_uids.push(uid.clone());
            }
        }
        deps.push(ExistingDependencyRef {
            dependency_id: c.constraint_id.clone(),
            kind: DependencyKind::HardConstraint,
            title: format!("硬约束 {} ({:?})", c.constraint_id, c.object_type),
            target_engine_ids,
            target_uids,
        });
    }

    // Also include ALL active (`approved`) project memory citations / standard evidence
    // references bound to objects with no 500-row truncation (`P0-G`).
    let approved_citations = store
        .list_approved_citations(project_id)
        .map_err(map_storage_err)?;
    for mem in approved_citations {
        let Some(scope_str) = mem.scope_json.as_deref() else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<serde_json::Value>(scope_str) else {
            continue;
        };
        let Some(arr) = val.get("object_ids").and_then(|v| v.as_array()) else {
            continue;
        };
        let ids: Vec<String> = arr
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        if ids.is_empty() {
            continue;
        }
        let uids = ids
            .iter()
            .filter_map(|id| baseline_uid_by_id.get(&id.to_ascii_uppercase()).cloned())
            .collect();
        let rule_hint = val
            .get("rule_id")
            .and_then(|v| v.as_str())
            .or_else(|| val.get("standard").and_then(|v| v.as_str()))
            .unwrap_or("project_memory");
        deps.push(ExistingDependencyRef {
            dependency_id: mem.memory_id.clone(),
            kind: DependencyKind::StandardCitation,
            title: format!("项目规范/证据引用 {} ({rule_hint})", mem.memory_id),
            target_engine_ids: ids,
            target_uids: uids,
        });
    }

    Ok((
        baseline,
        deps,
        Some(project.base_doc_hash),
        Some(constraint_rev),
    ))
}

fn records_to_remaps(records: &[ObjectRemapRecord]) -> Result<Vec<ObjectRemap>> {
    let mut out = Vec::with_capacity(records.len());
    for r in records {
        out.push(ObjectRemap {
            remap_id: hydro_domain::hydrograph::RemapId::new(&r.remap_id),
            old_uids: serde_json::from_str(&r.old_uids_json)?,
            new_uids: serde_json::from_str(&r.new_uids_json)?,
            old_engine_ids: serde_json::from_str(&r.old_engine_ids_json)?,
            new_engine_ids: serde_json::from_str(&r.new_engine_ids_json)?,
            kind: parse_remap_kind(&r.remap_kind),
            evidence: serde_json::from_str(&r.evidence_json)?,
            review_status: parse_review_status(&r.review_status),
            note: r.note.clone(),
        });
    }
    Ok(out)
}

fn records_to_impacts(
    records: &[DependencyReviewRecord],
    remaps: &[ObjectRemap],
    fingerprints_by_impact: Option<&BTreeMap<String, String>>,
) -> Result<Vec<DependencyImpact>> {
    let remap_by_id: BTreeMap<&str, &ObjectRemap> =
        remaps.iter().map(|rm| (rm.remap_id.as_str(), rm)).collect();
    let mut out = Vec::with_capacity(records.len());
    for r in records {
        let kind = match r.dependency_kind.as_str() {
            "standard_citation" => DependencyKind::StandardCitation,
            _ => DependencyKind::HardConstraint,
        };
        let remap_kind = parse_remap_kind(&r.remap_kind);
        let affected_old_ids: Vec<String> = serde_json::from_str(&r.affected_old_ids_json)?;
        let affected_new_ids: Vec<String> = serde_json::from_str(&r.affected_new_ids_json)?;
        let affected_new_uids: Vec<ObjectUid> = serde_json::from_str(&r.affected_new_uids_json)?;
        let semantic_fingerprint = fingerprints_by_impact
            .and_then(|m| m.get(&r.impact_id).cloned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                let old_uids: Vec<ObjectUid> = remap_by_id
                    .get(r.remap_id.as_str())
                    .map(|rm| rm.old_uids.clone())
                    .unwrap_or_default();
                compute_dependency_impact_fingerprint(
                    &r.dependency_id,
                    kind,
                    remap_kind,
                    &old_uids,
                    &affected_new_uids,
                    &affected_old_ids,
                    &affected_new_ids,
                )
            });
        out.push(DependencyImpact {
            impact_id: r.impact_id.clone(),
            dependency_id: r.dependency_id.clone(),
            kind,
            title: r.title.clone(),
            remap_id: hydro_domain::hydrograph::RemapId::new(&r.remap_id),
            remap_kind,
            affected_old_ids,
            affected_new_ids,
            affected_new_uids,
            binding_state: parse_binding_state(&r.binding_state),
            blocking_commit: r.blocking_commit,
            review_note: r.review_note.clone(),
            reviewer_decision: r.decision.as_deref().and_then(parse_decision_str),
            semantic_fingerprint,
        });
    }
    Ok(out)
}

fn load_prior_impact_fingerprints(
    store: &WorkspaceStore,
    session: &ImportSessionRecord,
) -> (Option<i64>, BTreeMap<String, String>) {
    let snapshots = store
        .list_hydrograph_snapshots(&session.session_id)
        .unwrap_or_default();
    let target = session
        .snapshot_id
        .as_deref()
        .and_then(|sid| snapshots.iter().find(|s| s.snapshot_id == sid))
        .or_else(|| snapshots.last());
    let Some(rec) = target else {
        return (None, BTreeMap::new());
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&rec.summary_json) else {
        return (None, BTreeMap::new());
    };
    let crev = v
        .get("analyzed_constraint_revision")
        .and_then(|x| x.as_i64());
    let mut map = BTreeMap::new();
    if let Some(obj) = v.get("impact_fingerprints").and_then(|x| x.as_object()) {
        for (k, val) in obj {
            if let Some(s) = val.as_str() {
                map.insert(k.clone(), s.to_owned());
            }
        }
    }
    (crev, map)
}

fn build_session_summary(
    store: &WorkspaceStore,
    session: &ImportSessionRecord,
) -> Result<ImportSessionSummary> {
    let source_rows = store
        .list_import_sources(&session.session_id)
        .map_err(map_storage_err)?;
    let mut sources = Vec::with_capacity(source_rows.len());
    for row in &source_rows {
        let meta: SourceSnapshotMeta = serde_json::from_str(&row.meta_json)?;
        sources.push(meta);
    }

    let (node_count, link_count, counts) = if let Some(snap_id) = session.snapshot_id.as_deref()
        && let Some(rec) = store
            .get_hydrograph_snapshot(snap_id)
            .map_err(map_storage_err)?
    {
        let v: serde_json::Value = serde_json::from_str(&rec.summary_json)?;
        let nc = v.get("node_count").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
        let lc = v.get("link_count").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
        let cnt: DiagnosticsCounts = v
            .get("counts")
            .cloned()
            .and_then(|c| serde_json::from_value(c).ok())
            .unwrap_or_default();
        (nc, lc, cnt)
    } else {
        (0, 0, DiagnosticsCounts::default())
    };

    let reviews = store
        .list_dependency_reviews(&session.session_id)
        .map_err(map_storage_err)?;
    let pending_dependency_reviews = reviews.iter().filter(|r| r.blocking_commit).count();

    let repairs = store
        .list_import_repairs(&session.session_id)
        .map_err(map_storage_err)?;
    let can_undo = repairs.iter().any(|r| !r.undone);

    let now = unix_seconds();
    let export_token_valid = session.preview_token.is_some()
        && session
            .preview_expires_at
            .as_deref()
            .and_then(|s| s.parse::<i64>().ok())
            .is_some_and(|exp| exp > now);

    let readiness = if session.snapshot_id.is_some() {
        Some(ReadinessStates {
            cleaning_rules_clear: counts.blocking == 0 && pending_dependency_reviews == 0,
            model_parseable: export_token_valid,
            pre_solve_valid: export_token_valid,
            solve_status: "not_run".into(),
            compliance_status: "not_evaluated".into(),
        })
    } else {
        None
    };

    Ok(ImportSessionSummary {
        session_id: session.session_id.clone(),
        project_id: session.project_id.clone(),
        base_scenario_id: session.base_scenario_id.clone(),
        target_engine: parse_engine_label(&session.target_engine)?,
        status: session.status.clone(),
        revision: session.revision,
        source_count: sources.len(),
        sources,
        snapshot_id: session.snapshot_id.clone(),
        node_count,
        link_count,
        counts,
        pending_dependency_reviews,
        export_token_valid,
        readiness,
        can_undo,
    })
}

struct PreparedSnapshotBundle {
    snapshot: HydroGraphSnapshot,
    snapshot_record: HydroGraphSnapshotRecord,
    bindings: Vec<HydroGraphBindingRecord>,
    remap_rows: Vec<ObjectRemapRecord>,
    review_rows: Vec<DependencyReviewRecord>,
}

/// Prepares a session-and-revision-isolated HydroGraph snapshot blob + DB rows for atomic
/// commit via `commit_session_snapshot_cas_tx` (`P0-A`, `P0-C`, `P0-F`, `P0-H`, `P0-I`).
#[allow(clippy::too_many_arguments)]
fn prepare_graph_snapshot_bundle(
    store: &WorkspaceStore,
    session: &ImportSessionRecord,
    new_revision: i64,
    parent_snapshot_id_override: Option<Option<String>>,
    metas: &[SourceSnapshotMeta],
    mapping: &ImportMappingConfig,
    crs: &CrsDefinition,
    semantic: &SemanticLayer,
    graph: &TopologyGraph,
    repair_remaps: &[ObjectRemap],
    prior_reviews: &[DependencyReviewRecord],
    prior_analyzed_constraint_revision: Option<i64>,
    prior_fingerprints: &BTreeMap<String, String>,
) -> Result<PreparedSnapshotBundle> {
    let parent_snap_id = match parent_snapshot_id_override {
        Some(opt) => opt.map(hydro_domain::hydrograph::SnapshotId::new),
        None => session
            .snapshot_id
            .as_deref()
            .map(hydro_domain::hydrograph::SnapshotId::new),
    };
    let mut snapshot = HydroGraphSnapshot::from_layers(
        parent_snap_id,
        metas,
        mapping,
        crs,
        graph,
        new_revision as u64,
    )
    .map_err(AppError::Domain)?;
    // P0-A: Namespace snapshot_id by session + revision so parallel/re-import sessions never collide.
    let scoped_snapshot_id = format!(
        "{}:r{}:{}",
        session.session_id,
        new_revision,
        snapshot.snapshot_id.as_str()
    );
    snapshot.snapshot_id = hydro_domain::hydrograph::SnapshotId::new(&scoped_snapshot_id);

    // Compute re-import remaps, dependency impacts, exact analyzed constraint revision (`P0-C`),
    // and freeze the complete approved citation set with resolved scenario/object/version bindings (`P0-G`).
    let (
        mut remaps,
        mut impacts,
        analyzed_constraint_revision,
        approval_citation_hash,
        frozen_approved_citations,
    ) = if let Some(pid) = session.project_id.as_deref() {
        let (baseline, deps, base_doc_hash, crev) =
            load_baseline_objects_and_deps(store, pid, session.base_scenario_id.as_deref())?;
        let remaps = compute_reimport_remaps(&baseline, graph, repair_remaps, 2.0);
        let impacts = evaluate_dependency_impacts(&deps, &remaps);
        let approved = store
            .list_approved_citations(pid)
            .map_err(map_storage_err)?;
        let hash = approved_citations_hash_of(&approved)?;
        let scenario_id = if let Some(bsid) = session.base_scenario_id.clone() {
            Some(bsid)
        } else {
            store
                .list_scenarios_by_project(pid)
                .map_err(map_storage_err)?
                .into_iter()
                .find(|scenario| scenario.parent_id.is_none())
                .map(|scenario| scenario.scenario_id)
        };
        let uid_by_engine_id: BTreeMap<String, ObjectUid> = baseline
            .iter()
            .map(|obj| (obj.engine_id.as_str().to_ascii_uppercase(), obj.uid.clone()))
            .collect();
        let mut frozen = Vec::with_capacity(approved.len());
        for citation in &approved {
            let mut target_engine_ids: Vec<String> = Vec::new();
            let mut target_uids: Vec<ObjectUid> = Vec::new();
            if let Some(scope_str) = citation.scope_json.as_deref()
                && let Ok(value) = serde_json::from_str::<serde_json::Value>(scope_str)
                && let Some(arr) = value.get("object_ids").and_then(|v| v.as_array())
            {
                for id in arr.iter().filter_map(|v| v.as_str()) {
                    if !target_engine_ids
                        .iter()
                        .any(|existing| existing.eq_ignore_ascii_case(id))
                    {
                        target_engine_ids.push(id.to_owned());
                    }
                    if let Some(uid) = uid_by_engine_id.get(&id.to_ascii_uppercase())
                        && !target_uids.contains(uid)
                    {
                        target_uids.push(uid.clone());
                    }
                }
            }
            frozen.push(FrozenCitationBinding {
                citation: citation.clone(),
                scenario_id: scenario_id.clone(),
                model_version: base_doc_hash.clone(),
                target_engine_ids,
                target_uids,
            });
        }
        (remaps, impacts, crev, Some(hash), frozen)
    } else {
        (repair_remaps.to_vec(), Vec::new(), None, None, Vec::new())
    };

    // P0-A: Namespace every remap_id and impact_id by session + revision and keep impact.remap_id in sync.
    let mut remap_id_map: BTreeMap<String, String> = BTreeMap::new();
    for (idx, r) in remaps.iter_mut().enumerate() {
        let old_id = r.remap_id.as_str().to_owned();
        let scoped_id = format!("{}:r{}:rm-{:04}", session.session_id, new_revision, idx + 1);
        remap_id_map.insert(old_id, scoped_id.clone());
        r.remap_id = hydro_domain::hydrograph::RemapId::new(scoped_id);
    }
    let remap_by_scoped_id: BTreeMap<&str, &ObjectRemap> =
        remaps.iter().map(|rm| (rm.remap_id.as_str(), rm)).collect();
    for (idx, imp) in impacts.iter_mut().enumerate() {
        let scoped_remap_id = remap_id_map
            .get(imp.remap_id.as_str())
            .cloned()
            .unwrap_or_else(|| {
                format!("{}:r{}:{}", session.session_id, new_revision, imp.remap_id)
            });
        imp.remap_id = hydro_domain::hydrograph::RemapId::new(&scoped_remap_id);
        imp.impact_id = format!(
            "{}:r{}:imp-{:04}",
            session.session_id,
            new_revision,
            idx + 1
        );
        if imp.semantic_fingerprint.is_empty() {
            let old_uids: Vec<ObjectUid> = remap_by_scoped_id
                .get(scoped_remap_id.as_str())
                .map(|rm| rm.old_uids.clone())
                .unwrap_or_default();
            imp.semantic_fingerprint = compute_dependency_impact_fingerprint(
                &imp.dependency_id,
                imp.kind,
                imp.remap_kind,
                &old_uids,
                &imp.affected_new_uids,
                &imp.affected_old_ids,
                &imp.affected_new_ids,
            );
        }
    }

    // P0-F: Preserve prior explicit reviewer decisions ONLY when full dependency identity,
    // semantic_fingerprint (UIDs + IDs + kind + remap_kind), AND constraint revision ALL match!
    let mut prior_by_identity: BTreeMap<(String, String), &DependencyReviewRecord> =
        BTreeMap::new();
    if prior_analyzed_constraint_revision == analyzed_constraint_revision {
        for prev in prior_reviews {
            if let Some(fp) = prior_fingerprints.get(&prev.impact_id)
                && !fp.is_empty()
                && prev.decision.is_some()
            {
                prior_by_identity.insert((prev.dependency_id.clone(), fp.clone()), prev);
            }
        }
    }

    let mut matched_prev_meta: BTreeMap<String, (Option<String>, Option<String>)> = BTreeMap::new();
    for imp in &mut impacts {
        if let Some(prev) =
            prior_by_identity.get(&(imp.dependency_id.clone(), imp.semantic_fingerprint.clone()))
            && let Some(dec) = prev.decision.as_deref().and_then(parse_decision_str)
        {
            imp.reviewer_decision = Some(dec);
            imp.binding_state = parse_binding_state(&prev.binding_state);
            imp.blocking_commit = prev.blocking_commit;
            imp.review_note = prev.review_note.clone();
            matched_prev_meta.insert(
                imp.impact_id.clone(),
                (prev.reviewed_by.clone(), prev.reviewed_at.clone()),
            );
        }
    }

    // Store lightweight semantic metadata (labels & layer diagnostics) without duplicating
    // 100k nodes/links already stored in `graph` (`0D2-P0-22` bounded memory), while persisting
    // cumulative `repair_remaps` (`P0-I`) and `analyzed_constraint_revision` (`P0-C`).
    let light_semantic = SemanticLayer {
        nodes: Vec::new(),
        links: Vec::new(),
        labels: semantic.labels.clone(),
        unmapped_layers: semantic.unmapped_layers.clone(),
        mixed_layers: semantic.mixed_layers.clone(),
        unsupported_entities: semantic.unsupported_entities.clone(),
    };
    let blob_payload = PersistedGraphBlob {
        snapshot: snapshot.clone(),
        semantic: light_semantic,
        graph: graph.clone(),
        repair_remaps: repair_remaps.to_vec(),
        analyzed_constraint_revision,
        mapping: Some(mapping.clone()),
        approval_citation_hash: approval_citation_hash.clone(),
        frozen_approved_citations,
    };
    let blob_bytes = serde_json::to_vec(&blob_payload)?;
    let (blob_blake3, blob_relpath) = store
        .write_import_blob("snapshots", "json", &blob_bytes)
        .map_err(map_storage_err)?;

    let (now_str, _) = now_iso_and_epoch();
    let active_nodes = graph.nodes.iter().filter(|n| !n.excluded).count();
    let active_links = graph.links.iter().filter(|l| !l.excluded).count();
    let impact_fingerprints: BTreeMap<&str, &str> = impacts
        .iter()
        .map(|imp| (imp.impact_id.as_str(), imp.semantic_fingerprint.as_str()))
        .collect();
    let summary_json = serde_json::json!({
        "blob_blake3": blob_blake3,
        "node_count": active_nodes,
        "link_count": active_links,
        "counts": graph.counts,
        "analyzed_constraint_revision": analyzed_constraint_revision,
        "approval_citation_hash": approval_citation_hash,
        "impact_fingerprints": impact_fingerprints,
    })
    .to_string();

    let snapshot_record = HydroGraphSnapshotRecord {
        snapshot_id: snapshot.snapshot_id.as_str().to_owned(),
        session_id: session.session_id.clone(),
        parent_snapshot_id: snapshot
            .parent_snapshot_id
            .as_ref()
            .map(|s| s.as_str().to_owned()),
        revision: new_revision,
        source_set_hash: snapshot.source_set_hash.clone(),
        mapping_hash: snapshot.mapping_hash.clone(),
        crs_hash: snapshot.crs_hash.clone(),
        graph_hash: snapshot.graph_hash.clone(),
        blob_relpath,
        summary_json,
        created_at: now_str,
    };

    // Persist object-level source bindings
    let mut bindings = Vec::with_capacity(active_nodes + active_links);
    for n in graph.nodes.iter().filter(|n| !n.excluded) {
        bindings.push(HydroGraphBindingRecord {
            binding_id: format!("hb-{}-{}", snapshot.snapshot_id, n.uid),
            snapshot_id: snapshot.snapshot_id.as_str().to_owned(),
            object_uid: n.uid.as_str().to_owned(),
            engine_id: n.engine_id.as_str().to_owned(),
            object_kind: "node".into(),
            semantic_kind: format!("{:?}", n.kind).to_ascii_lowercase(),
            sources_json: serde_json::to_string(&n.sources)?,
        });
    }
    for l in graph.links.iter().filter(|l| !l.excluded) {
        bindings.push(HydroGraphBindingRecord {
            binding_id: format!("hb-{}-{}", snapshot.snapshot_id, l.uid),
            snapshot_id: snapshot.snapshot_id.as_str().to_owned(),
            object_uid: l.uid.as_str().to_owned(),
            engine_id: l.engine_id.as_str().to_owned(),
            object_kind: "link".into(),
            semantic_kind: format!("{:?}", l.kind).to_ascii_lowercase(),
            sources_json: serde_json::to_string(&l.sources)?,
        });
    }

    let remap_rows: Vec<ObjectRemapRecord> = remaps
        .iter()
        .map(|r| {
            Ok(ObjectRemapRecord {
                remap_id: r.remap_id.as_str().to_owned(),
                session_id: session.session_id.clone(),
                revision: new_revision,
                old_uids_json: serde_json::to_string(&r.old_uids)?,
                new_uids_json: serde_json::to_string(&r.new_uids)?,
                old_engine_ids_json: serde_json::to_string(&r.old_engine_ids)?,
                new_engine_ids_json: serde_json::to_string(&r.new_engine_ids)?,
                remap_kind: remap_kind_str(r.kind).to_owned(),
                evidence_json: serde_json::to_string(&r.evidence)?,
                review_status: review_status_str(r.review_status).to_owned(),
                note: r.note.clone(),
            })
        })
        .collect::<Result<_>>()?;

    let review_rows: Vec<DependencyReviewRecord> = impacts
        .iter()
        .map(|imp| {
            let (reviewed_by, reviewed_at) = matched_prev_meta
                .get(&imp.impact_id)
                .cloned()
                .unwrap_or((None, None));
            Ok(DependencyReviewRecord {
                impact_id: imp.impact_id.clone(),
                session_id: session.session_id.clone(),
                project_id: session.project_id.clone(),
                dependency_id: imp.dependency_id.clone(),
                dependency_kind: match imp.kind {
                    DependencyKind::HardConstraint => "hard_constraint".into(),
                    DependencyKind::StandardCitation => "standard_citation".into(),
                },
                title: imp.title.clone(),
                remap_id: imp.remap_id.as_str().to_owned(),
                remap_kind: remap_kind_str(imp.remap_kind).to_owned(),
                binding_state: binding_state_str(imp.binding_state).to_owned(),
                blocking_commit: imp.blocking_commit,
                affected_old_ids_json: serde_json::to_string(&imp.affected_old_ids)?,
                affected_new_ids_json: serde_json::to_string(&imp.affected_new_ids)?,
                affected_new_uids_json: serde_json::to_string(&imp.affected_new_uids)?,
                decision: imp.reviewer_decision.map(|d| decision_str(d).to_owned()),
                review_note: imp.review_note.clone(),
                reviewed_by,
                reviewed_at,
            })
        })
        .collect::<Result<_>>()?;

    Ok(PreparedSnapshotBundle {
        snapshot,
        snapshot_record,
        bindings,
        remap_rows,
        review_rows,
    })
}

impl WorkspaceService {
    /// 1. `POST /api/v1/imports`
    pub fn create_import_session(
        &self,
        req: &CreateImportSessionRequest,
    ) -> Result<ImportSessionSummary> {
        let store = self
            .store
            .lock()
            .map_err(|_| AppError::InvalidInput("store lock poisoned".into()))?;
        if let Some(pid) = req.project_id.as_deref() {
            let project = store
                .get_project(pid)
                .map_err(map_storage_err)?
                .ok_or_else(|| AppError::NotFound(format!("project {pid}")))?;
            let proj_engine = parse_engine_label(&project.engine)?;
            if proj_engine != req.target_engine {
                return Err(AppError::InvalidInput(format!(
                    "重导入引擎 ({:?}) 必须与既有项目引擎 ({:?}) 一致",
                    req.target_engine, proj_engine
                )));
            }
            if let Some(bsid) = req.base_scenario_id.as_deref() {
                let sc = store
                    .get_scenario(bsid)
                    .map_err(map_storage_err)?
                    .ok_or_else(|| AppError::NotFound(format!("scenario {bsid}")))?;
                if sc.project_id != pid {
                    return Err(AppError::Forbidden(format!(
                        "基准工况 {bsid} 不属于项目 {pid}"
                    )));
                }
            }
        }
        let session_id = self.next_id("imp");
        let (now_str, _) = now_iso_and_epoch();
        let mapping = default_mapping_for_engine(req.target_engine);
        let crs = CrsDefinition::default();
        let rec = ImportSessionRecord {
            session_id: session_id.clone(),
            project_id: req.project_id.clone(),
            base_scenario_id: req.base_scenario_id.clone(),
            target_engine: engine_to_label(req.target_engine).to_owned(),
            status: "draft".into(),
            revision: 1,
            owner_role: "workspace_admin".into(),
            mapping_json: serde_json::to_string(&mapping)?,
            crs_json: serde_json::to_string(&crs)?,
            snapshot_id: None,
            preview_token: None,
            preview_payload_json: None,
            preview_expires_at: None,
            created_at: now_str.clone(),
            updated_at: now_str,
        };
        store.create_import_session(&rec).map_err(map_storage_err)?;
        build_session_summary(&store, &rec)
    }

    /// 2. `POST /api/v1/imports/:id/sources`
    pub fn add_import_source(
        &self,
        session_id: &str,
        req: &AddImportSourceRequest,
    ) -> Result<AddImportSourceResponse> {
        let budget = ImportSafetyBudget::default();
        let (workspace_root, existing_total_bytes, current_session) = {
            let store = self
                .store
                .lock()
                .map_err(|_| AppError::InvalidInput("store lock poisoned".into()))?;
            let session = load_session_or_404(&store, session_id)?;
            ensure_session_mutable(&session)?;
            if session.revision != req.expected_revision {
                return Err(AppError::Conflict(format!(
                    "导入会话 {session_id} 修订号冲突（预期 r{}，实际 r{}）",
                    req.expected_revision, session.revision
                )));
            }
            let sources = store
                .list_import_sources(session_id)
                .map_err(map_storage_err)?;
            let total: u64 = sources.iter().map(|s| s.byte_len.max(0) as u64).sum();
            (store.root().to_path_buf(), total, session)
        };

        // Read, validate path/format/budget, and parse OUTSIDE the SQLite lock!
        let source_id = self.next_id("src");
        let path = PathBuf::from(req.path.trim());
        let mut frozen = freeze_source_file(
            &workspace_root,
            &source_id,
            &path,
            None,
            existing_total_bytes,
            &budget,
        )
        .map_err(map_import_error)?;
        let mut single_meter = ExpandedMemoryMeter::new(&budget);
        let _raw_check = parse_source_to_raw_with_meter(
            &mut frozen.meta,
            &frozen.bytes,
            &budget,
            &mut single_meter,
        )
        .map_err(map_import_error)?;

        let mut store = self
            .store
            .lock()
            .map_err(|_| AppError::InvalidInput("store lock poisoned".into()))?;
        // Re-check cumulative byte budget under lock in case concurrent add_source succeeded (`P0-H`/`P0-P`)
        let latest_sources = store
            .list_import_sources(session_id)
            .map_err(map_storage_err)?;
        let latest_total: u64 = latest_sources
            .iter()
            .map(|s| s.byte_len.max(0) as u64)
            .sum();
        if latest_total.saturating_add(frozen.meta.byte_size) > budget.max_total_bytes {
            return Err(AppError::PayloadTooLarge(format!(
                "[IMP-BUDGET-TOTAL] 会话总来源大小超限（上限 {} 字节）",
                budget.max_total_bytes
            )));
        }

        let kind_label = source_kind_str(frozen.meta.kind);
        let (blob_blake3, blob_relpath) = store
            .write_import_blob("sources", kind_label, &frozen.bytes)
            .map_err(map_storage_err)?;
        frozen.meta.content_blake3 = blob_blake3.clone();

        let (now_str, _) = now_iso_and_epoch();
        let source_rec = ImportSourceRecord {
            source_id: frozen.meta.source_id.clone(),
            session_id: session_id.to_owned(),
            kind: kind_label.to_owned(),
            display_name: frozen.meta.filename.clone(),
            content_blake3: blob_blake3,
            byte_len: frozen.meta.byte_size as i64,
            parser_version: frozen.meta.parser_version.clone(),
            blob_relpath,
            meta_json: serde_json::to_string(&frozen.meta)?,
            created_at: now_str.clone(),
        };

        // P0-H + P0-B: Atomically insert source AND bump session revision with snapshot_id/token cleared.
        let updated = store
            .add_import_source_cas_tx(
                session_id,
                req.expected_revision,
                &source_rec,
                &ImportSessionUpdate {
                    status: "draft".into(),
                    mapping_json: current_session.mapping_json,
                    crs_json: current_session.crs_json,
                    snapshot_id: None,
                    preview_token: None,
                    preview_payload_json: None,
                    preview_expires_at: None,
                    updated_at: now_str,
                },
            )
            .map_err(map_storage_err)?;

        Ok(AddImportSourceResponse {
            session: build_session_summary(&store, &updated)?,
            source: frozen.meta,
        })
    }

    /// 3. `GET /api/v1/imports/:id`
    pub fn get_import_status(&self, session_id: &str) -> Result<ImportSessionSummary> {
        let store = self
            .store
            .lock()
            .map_err(|_| AppError::InvalidInput("store lock poisoned".into()))?;
        let session = load_session_or_404(&store, session_id)?;
        build_session_summary(&store, &session)
    }

    /// 4. `GET /api/v1/imports/:id/layers`
    pub fn list_import_layers(&self, session_id: &str) -> Result<ImportLayersResponse> {
        let budget = ImportSafetyBudget::default();
        let store = self
            .store
            .lock()
            .map_err(|_| AppError::InvalidInput("store lock poisoned".into()))?;
        let session = load_session_or_404(&store, session_id)?;
        let sources = store
            .list_import_sources(session_id)
            .map_err(map_storage_err)?;
        let (raw, _) = load_merged_raw_layer(&store, &sources, &budget)?;
        let (layers, columns) = summarize_import_layers(&raw);
        Ok(ImportLayersResponse {
            session_id: session.session_id,
            revision: session.revision,
            layers,
            columns,
        })
    }

    /// 5. `PUT /api/v1/imports/:id/mapping`
    pub fn set_import_mapping(
        &self,
        session_id: &str,
        req: &SetImportMappingRequest,
    ) -> Result<ImportSessionSummary> {
        let store = self
            .store
            .lock()
            .map_err(|_| AppError::InvalidInput("store lock poisoned".into()))?;
        let session = load_session_or_404(&store, session_id)?;
        ensure_session_mutable(&session)?;
        let expected_engine = parse_engine_label(&session.target_engine)?;
        if req.mapping.target_engine != expected_engine {
            return Err(AppError::InvalidInput(
                "映射目标引擎与会话引擎不一致".into(),
            ));
        }
        let (now_str, _) = now_iso_and_epoch();
        // P0-B: Invalidate BOTH stale snapshot_id AND preview token on mapping change.
        let updated = store
            .update_import_session_cas(
                session_id,
                req.expected_revision,
                &ImportSessionUpdate {
                    status: "draft".into(),
                    mapping_json: serde_json::to_string(&req.mapping)?,
                    crs_json: session.crs_json,
                    snapshot_id: None,
                    preview_token: None,
                    preview_payload_json: None,
                    preview_expires_at: None,
                    updated_at: now_str,
                },
            )
            .map_err(map_storage_err)?;
        build_session_summary(&store, &updated)
    }

    /// 6. `PUT /api/v1/imports/:id/crs`
    pub fn set_import_crs(
        &self,
        session_id: &str,
        req: &SetImportCrsRequest,
    ) -> Result<ImportSessionSummary> {
        let crs = validate_and_resolve_crs(&req.crs).unwrap_or_else(|_| req.crs.clone());

        let store = self
            .store
            .lock()
            .map_err(|_| AppError::InvalidInput("store lock poisoned".into()))?;
        let session = load_session_or_404(&store, session_id)?;
        ensure_session_mutable(&session)?;
        let (now_str, _) = now_iso_and_epoch();
        // P0-B: Invalidate BOTH stale snapshot_id AND preview token on CRS change.
        let updated = store
            .update_import_session_cas(
                session_id,
                req.expected_revision,
                &ImportSessionUpdate {
                    status: "draft".into(),
                    mapping_json: session.mapping_json,
                    crs_json: serde_json::to_string(&crs)?,
                    snapshot_id: None,
                    preview_token: None,
                    preview_payload_json: None,
                    preview_expires_at: None,
                    updated_at: now_str,
                },
            )
            .map_err(map_storage_err)?;
        build_session_summary(&store, &updated)
    }

    /// 7. `POST /api/v1/imports/:id/analyze`
    pub fn analyze_import(
        &self,
        session_id: &str,
        expected_revision: i64,
    ) -> Result<ImportSessionSummary> {
        let budget = ImportSafetyBudget::default();
        let mut store = self
            .store
            .lock()
            .map_err(|_| AppError::InvalidInput("store lock poisoned".into()))?;
        let session = load_session_or_404(&store, session_id)?;
        ensure_session_mutable(&session)?;
        if session.revision != expected_revision {
            return Err(AppError::Conflict(format!(
                "导入会话 {session_id} 修订号冲突（预期 r{expected_revision}，实际 r{}）",
                session.revision
            )));
        }
        let sources = store
            .list_import_sources(session_id)
            .map_err(map_storage_err)?;
        if sources.is_empty() {
            return Err(AppError::InvalidInput(
                "请先至少添加 1 份工程来源文件".into(),
            ));
        }

        let (raw, _parsed_metas) = load_merged_raw_layer(&store, &sources, &budget)?;
        let stored_metas: Vec<SourceSnapshotMeta> = sources
            .iter()
            .map(|r| serde_json::from_str(&r.meta_json))
            .collect::<std::result::Result<_, _>>()?;
        let mapping: ImportMappingConfig = serde_json::from_str(&session.mapping_json)?;
        let raw_crs: CrsDefinition = serde_json::from_str(&session.crs_json)?;
        let crs = validate_and_resolve_crs(&raw_crs).unwrap_or(raw_crs);

        let catalog = PipeCatalog::default();
        let semantic = try_build_semantic_layer(&raw, &mapping, &crs, &catalog)
            .map_err(|err| AppError::PayloadTooLarge(err.to_string()))?;
        let graph = build_and_analyze_topology(&semantic, &mapping, &crs);

        let prior_reviews = store
            .list_dependency_reviews(session_id)
            .map_err(map_storage_err)?;
        let (prior_crev, prior_fps) = load_prior_impact_fingerprints(&store, &session);

        let new_revision = session.revision + 1;
        let bundle = prepare_graph_snapshot_bundle(
            &store,
            &session,
            new_revision,
            None,
            &stored_metas,
            &mapping,
            &crs,
            &semantic,
            &graph,
            &[],
            &prior_reviews,
            prior_crev,
            &prior_fps,
        )?;

        let (now_str, _) = now_iso_and_epoch();
        let updated = store
            .commit_session_snapshot_cas_tx(
                session_id,
                expected_revision,
                &bundle.snapshot_record,
                &bundle.bindings,
                &bundle.remap_rows,
                &bundle.review_rows,
                None,
                None,
                &ImportSessionUpdate {
                    status: "analyzed".into(),
                    mapping_json: serde_json::to_string(&mapping)?,
                    crs_json: serde_json::to_string(&crs)?,
                    snapshot_id: Some(bundle.snapshot.snapshot_id.as_str().to_owned()),
                    preview_token: None,
                    preview_payload_json: None,
                    preview_expires_at: None,
                    updated_at: now_str,
                },
            )
            .map_err(map_storage_err)?;

        build_session_summary(&store, &updated)
    }

    /// 8. `GET /api/v1/imports/:id/issues`
    pub fn list_import_issues(
        &self,
        session_id: &str,
        query: &ImportIssuesQuery,
    ) -> Result<IssuePageResponse> {
        let store = self
            .store
            .lock()
            .map_err(|_| AppError::InvalidInput("store lock poisoned".into()))?;
        let session = load_session_or_404(&store, session_id)?;
        let Some(blob) = load_current_graph_blob(&store, &session)? else {
            return Ok(IssuePageResponse {
                session_id: session.session_id,
                revision: session.revision,
                total: 0,
                page: 1,
                page_size: query
                    .page_size
                    .unwrap_or(100)
                    .clamp(1, MAX_ISSUES_PAGE_SIZE),
                counts: DiagnosticsCounts::default(),
                items: Vec::new(),
            });
        };

        let page = query.page.unwrap_or(1).max(1);
        let page_size = query
            .page_size
            .unwrap_or(100)
            .clamp(1, MAX_ISSUES_PAGE_SIZE);
        let sev_filter = query
            .severity
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty() && s != "all");
        let rule_filter = query
            .rule_id
            .as_deref()
            .map(|s| s.trim().to_ascii_uppercase())
            .filter(|s| !s.is_empty());

        let filtered: Vec<GraphIssue> = blob
            .graph
            .issues
            .into_iter()
            .filter(|iss| {
                if let Some(ref sf) = sev_filter {
                    let s = match iss.severity {
                        hydro_domain::hydrograph::IssueSeverity::Red => "red",
                        hydro_domain::hydrograph::IssueSeverity::Yellow => "yellow",
                        hydro_domain::hydrograph::IssueSeverity::Green => "green",
                    };
                    if s != sf {
                        return false;
                    }
                }
                if let Some(ref rf) = rule_filter
                    && !iss.rule_id.eq_ignore_ascii_case(rf)
                {
                    return false;
                }
                true
            })
            .collect();

        let total = filtered.len();
        let start = (page - 1).saturating_mul(page_size);
        let items = if start >= total {
            Vec::new()
        } else {
            filtered[start..(start + page_size).min(total)].to_vec()
        };

        Ok(IssuePageResponse {
            session_id: session.session_id,
            revision: session.revision,
            total,
            page,
            page_size,
            counts: blob.graph.counts,
            items,
        })
    }

    /// 9. `GET /api/v1/imports/:id/geometry` (binary HWG1 draft preview with polylines)
    pub fn get_import_geometry(&self, session_id: &str) -> Result<Vec<u8>> {
        let store = self
            .store
            .lock()
            .map_err(|_| AppError::InvalidInput("store lock poisoned".into()))?;
        let session = load_session_or_404(&store, session_id)?;
        let blob = load_current_graph_blob(&store, &session)?
            .ok_or_else(|| AppError::InvalidInput("当前会话尚未执行体检分析，无草稿几何".into()))?;
        let crs: CrsDefinition = serde_json::from_str(&session.crs_json)?;
        encode_draft_geometry_hwg1(
            &session.session_id,
            session.revision as u64,
            &blob.graph,
            &crs,
        )
        .map_err(AppError::InvalidInput)
    }

    /// 10. `POST /api/v1/imports/:id/repairs/preview`
    pub fn preview_import_repairs(
        &self,
        session_id: &str,
        req: &PreviewRepairsRequest,
    ) -> Result<RepairPreviewResponse> {
        let store = self
            .store
            .lock()
            .map_err(|_| AppError::InvalidInput("store lock poisoned".into()))?;
        let session = load_session_or_404(&store, session_id)?;
        ensure_session_mutable(&session)?;
        if session.revision != req.expected_revision {
            return Err(AppError::Conflict(format!(
                "修订号冲突（预期 r{}，实际 r{}）",
                req.expected_revision, session.revision
            )));
        }
        let blob = load_current_graph_blob(&store, &session)?
            .ok_or_else(|| AppError::InvalidInput("请先运行规则体检后再预览修复".into()))?;
        let mapping: ImportMappingConfig = serde_json::from_str(&session.mapping_json)?;
        let crs: CrsDefinition = serde_json::from_str(&session.crs_json)?;
        let catalog = PipeCatalog::default();

        let plan = plan_repair_application(
            &store,
            &session,
            &blob,
            &mapping,
            &crs,
            &catalog,
            &req.actions,
        )?;

        // Preview and apply MUST use the exact same cumulative repair lineage (`P0-O`).
        let (remaps, dependency_impacts) = if let Some(pid) = session.project_id.as_deref() {
            let (baseline, deps, _, _) =
                load_baseline_objects_and_deps(&store, pid, session.base_scenario_id.as_deref())?;
            let remaps = compute_reimport_remaps(
                &baseline,
                &plan.next_graph,
                &plan.cumulative_repair_remaps,
                2.0,
            );
            let impacts = evaluate_dependency_impacts(&deps, &remaps);
            (remaps, impacts)
        } else {
            (plan.cumulative_repair_remaps.clone(), Vec::new())
        };

        let before_graph_hash = canonical_json_hash(&blob.graph).map_err(AppError::Domain)?;
        let after_graph_hash = canonical_json_hash(&plan.next_graph).map_err(AppError::Domain)?;
        let preview_hash = compute_repair_preview_hash(
            &session.session_id,
            session.revision,
            &before_graph_hash,
            &after_graph_hash,
            &req.actions,
        )?;
        let new_issue_set: BTreeSet<&str> = plan
            .preview
            .new_issue_ids
            .iter()
            .map(String::as_str)
            .collect();
        let introduced_issues: Vec<GraphIssue> = plan
            .next_graph
            .issues
            .iter()
            .filter(|i| new_issue_set.contains(i.issue_id.as_str()))
            .cloned()
            .collect();

        Ok(RepairPreviewResponse {
            session_id: session.session_id,
            base_revision: session.revision,
            before_graph_hash,
            after_graph_hash,
            preview_hash,
            actions: req.actions.clone(),
            resolved_issue_ids: plan.preview.resolved_issue_ids,
            introduced_issues,
            remaps,
            dependency_impacts,
            summary: plan.preview.summary_lines.join("；"),
        })
    }

    /// 11. `POST /api/v1/imports/:id/repairs/apply`
    pub fn apply_import_repairs(
        &self,
        session_id: &str,
        req: &ApplyRepairsRequest,
    ) -> Result<ImportSessionSummary> {
        let mut store = self
            .store
            .lock()
            .map_err(|_| AppError::InvalidInput("store lock poisoned".into()))?;
        let session = load_session_or_404(&store, session_id)?;
        ensure_session_mutable(&session)?;
        if session.revision != req.expected_revision {
            return Err(AppError::Conflict(format!(
                "修订号冲突（预期 r{}，实际 r{}）",
                req.expected_revision, session.revision
            )));
        }
        // P0-O: The preview credential is mandatory and must be a non-empty trimmed hash.
        let expected_preview_hash = req.expected_preview_hash.trim();
        if expected_preview_hash.is_empty() {
            return Err(AppError::InvalidInput(
                "expected_preview_hash 不能为空，必须先调用修复预览获取有效凭据".into(),
            ));
        }
        let blob = load_current_graph_blob(&store, &session)?
            .ok_or_else(|| AppError::InvalidInput("请先运行规则体检后再应用修复".into()))?;
        let mapping: ImportMappingConfig = serde_json::from_str(&session.mapping_json)?;
        let crs: CrsDefinition = serde_json::from_str(&session.crs_json)?;
        let catalog = PipeCatalog::default();

        let plan = plan_repair_application(
            &store,
            &session,
            &blob,
            &mapping,
            &crs,
            &catalog,
            &req.actions,
        )?;

        let before_graph_hash = canonical_json_hash(&blob.graph).map_err(AppError::Domain)?;
        let after_graph_hash = canonical_json_hash(&plan.next_graph).map_err(AppError::Domain)?;
        // P0-O: Verify frozen repair preview hash matches exact actions + base_revision + graphs
        let actual_hash = compute_repair_preview_hash(
            &session.session_id,
            session.revision,
            &before_graph_hash,
            &after_graph_hash,
            &req.actions,
        )?;
        if expected_preview_hash != actual_hash {
            return Err(AppError::Conflict(format!(
                "修复预览哈希不匹配（提交动作或图状态已偏离已预览方案），已阻断应用（预期 {expected_preview_hash}，实际 {actual_hash}）"
            )));
        }

        let source_rows = store
            .list_import_sources(session_id)
            .map_err(map_storage_err)?;
        let metas: Vec<SourceSnapshotMeta> = source_rows
            .iter()
            .map(|r| serde_json::from_str(&r.meta_json))
            .collect::<std::result::Result<_, _>>()?;

        let prior_reviews = store
            .list_dependency_reviews(session_id)
            .map_err(map_storage_err)?;
        let (prior_crev, prior_fps) = load_prior_impact_fingerprints(&store, &session);

        let new_revision = session.revision + 1;
        let bundle = prepare_graph_snapshot_bundle(
            &store,
            &session,
            new_revision,
            None,
            &metas,
            &plan.next_mapping,
            &crs,
            &plan.next_semantic,
            &plan.next_graph,
            &plan.cumulative_repair_remaps,
            &prior_reviews,
            prior_crev,
            &prior_fps,
        )?;

        let (now_str, _) = now_iso_and_epoch();
        let repair_rec = ImportRepairRecord {
            repair_id: self.next_id("rep"),
            session_id: session_id.to_owned(),
            base_revision: session.revision,
            new_revision,
            actions_json: serde_json::to_string(&req.actions)?,
            before_graph_hash,
            after_graph_hash,
            reason: req.reason.clone(),
            applied_by: "workspace_admin".into(),
            created_at: now_str.clone(),
            undone: false,
        };

        // P0-H: Single atomic SQLite transaction for snapshot + bindings + remaps + reviews + repair + CAS
        let updated = store
            .commit_session_snapshot_cas_tx(
                session_id,
                req.expected_revision,
                &bundle.snapshot_record,
                &bundle.bindings,
                &bundle.remap_rows,
                &bundle.review_rows,
                Some(&repair_rec),
                None,
                &ImportSessionUpdate {
                    status: "analyzed".into(),
                    mapping_json: serde_json::to_string(&plan.next_mapping)?,
                    crs_json: session.crs_json,
                    snapshot_id: Some(bundle.snapshot.snapshot_id.as_str().to_owned()),
                    preview_token: None,
                    preview_payload_json: None,
                    preview_expires_at: None,
                    updated_at: now_str,
                },
            )
            .map_err(map_storage_err)?;

        build_session_summary(&store, &updated)
    }

    /// 12. `POST /api/v1/imports/:id/undo`
    pub fn undo_import_repair(
        &self,
        session_id: &str,
        expected_revision: i64,
    ) -> Result<ImportSessionSummary> {
        let mut store = self
            .store
            .lock()
            .map_err(|_| AppError::InvalidInput("store lock poisoned".into()))?;
        let session = load_session_or_404(&store, session_id)?;
        ensure_session_mutable(&session)?;
        if session.revision != expected_revision {
            return Err(AppError::Conflict(format!(
                "修订号冲突（预期 r{expected_revision}，实际 r{}）",
                session.revision
            )));
        }

        // P0-I: Locate latest active repair WITHOUT mutating DB before full validation.
        let repairs = store
            .list_import_repairs(session_id)
            .map_err(map_storage_err)?;
        let Some(target_repair) = repairs.iter().rev().find(|r| !r.undone).cloned() else {
            return Err(AppError::InvalidInput("当前没有可撤销的修复记录".into()));
        };

        // P0-I: Require active current snapshot and strict parent_snapshot_id lineage!
        let current_snap_id = session.snapshot_id.as_deref().ok_or_else(|| {
            AppError::Conflict(
                "来源、映射或坐标系已变更导致当前拓扑快照失效，禁止跨配置代际撤销旧修复".into(),
            )
        })?;
        let current_snap = store
            .get_hydrograph_snapshot(current_snap_id)
            .map_err(map_storage_err)?
            .ok_or_else(|| AppError::NotFound("当前快照记录缺失".into()))?;

        // Ensure current snapshot actually corresponds to the repair being undone (or its direct chain)
        if current_snap.graph_hash != target_repair.after_graph_hash {
            return Err(AppError::Conflict(
                "当前图拓扑已偏离待撤销修复的产物（可能已重新分析或修改配置），禁止跨代撤销".into(),
            ));
        }

        let parent_snap_id = current_snap
            .parent_snapshot_id
            .as_deref()
            .ok_or_else(|| AppError::Conflict("当前快照缺少父快照链，禁止执行跨代撤销".into()))?;
        let parent_snap = store
            .get_hydrograph_snapshot(parent_snap_id)
            .map_err(map_storage_err)?
            .ok_or_else(|| AppError::NotFound("未找到可恢复的修复前父快照".into()))?;

        // P0-I: Verify current sources + mapping + CRS match the current snapshot,
        // and sources + CRS match parent snapshot's config hashes.
        let (cur_source_hash, cur_mapping_hash, cur_crs_hash, metas) =
            compute_session_config_hashes(&store, &session)?;
        if current_snap.source_set_hash != cur_source_hash
            || current_snap.crs_hash != cur_crs_hash
            || current_snap.mapping_hash != cur_mapping_hash
        {
            return Err(AppError::Conflict(
                "当前来源、映射或坐标系与待撤销修复产物不一致，禁止跨配置代际撤销修复".into(),
            ));
        }
        if parent_snap.source_set_hash != cur_source_hash || parent_snap.crs_hash != cur_crs_hash {
            return Err(AppError::Conflict(
                "当前来源集合或坐标系与修复前父快照不一致，禁止跨配置代际撤销修复".into(),
            ));
        }

        let restored_blob = load_graph_blob_by_snapshot_record(&store, &parent_snap)?;
        let current_mapping: ImportMappingConfig = serde_json::from_str(&session.mapping_json)?;
        let parent_mapping: ImportMappingConfig = match restored_blob.mapping.clone() {
            Some(mapping) => mapping,
            None => current_mapping.clone(),
        };
        let parent_mapping_hash = canonical_json_hash(&parent_mapping).map_err(AppError::Domain)?;
        if parent_mapping_hash != parent_snap.mapping_hash {
            return Err(AppError::Conflict(
                "父快照映射配置缺失或与父快照配置哈希不一致，禁止执行跨配置代际撤销".into(),
            ));
        }
        let crs: CrsDefinition = serde_json::from_str(&session.crs_json)?;

        let prior_reviews = store
            .list_dependency_reviews(session_id)
            .map_err(map_storage_err)?;
        let (prior_crev, prior_fps) = load_prior_impact_fingerprints(&store, &session);

        // Preserve grandparent pointer so consecutive undos walk cleanly back along the parent chain!
        let grandparent_id = parent_snap.parent_snapshot_id.clone();
        let new_revision = session.revision + 1;
        let bundle = prepare_graph_snapshot_bundle(
            &store,
            &session,
            new_revision,
            Some(grandparent_id),
            &metas,
            &parent_mapping,
            &crs,
            &restored_blob.semantic,
            &restored_blob.graph,
            &restored_blob.repair_remaps,
            &prior_reviews,
            prior_crev,
            &prior_fps,
        )?;

        let (now_str, _) = now_iso_and_epoch();
        // P0-H + P0-I: Atomically mark repair undone AND restore parent graph,
        // parent mapping configuration, parent remaps and config hashes in one SQLite TX.
        let updated = store
            .commit_session_snapshot_cas_tx(
                session_id,
                expected_revision,
                &bundle.snapshot_record,
                &bundle.bindings,
                &bundle.remap_rows,
                &bundle.review_rows,
                None,
                Some(&target_repair.repair_id),
                &ImportSessionUpdate {
                    status: "analyzed".into(),
                    mapping_json: serde_json::to_string(&parent_mapping)?,
                    crs_json: session.crs_json,
                    snapshot_id: Some(bundle.snapshot.snapshot_id.as_str().to_owned()),
                    preview_token: None,
                    preview_payload_json: None,
                    preview_expires_at: None,
                    updated_at: now_str,
                },
            )
            .map_err(map_storage_err)?;
        build_session_summary(&store, &updated)
    }

    /// 13. `GET /api/v1/imports/:id/remaps`
    pub fn list_import_remaps(&self, session_id: &str) -> Result<RemapReviewResponse> {
        let store = self
            .store
            .lock()
            .map_err(|_| AppError::InvalidInput("store lock poisoned".into()))?;
        let session = load_session_or_404(&store, session_id)?;
        let remaps = records_to_remaps(
            &store
                .list_object_remaps(session_id)
                .map_err(map_storage_err)?,
        )?;
        let (_, fps) = load_prior_impact_fingerprints(&store, &session);
        let dependency_impacts = records_to_impacts(
            &store
                .list_dependency_reviews(session_id)
                .map_err(map_storage_err)?,
            &remaps,
            Some(&fps),
        )?;
        Ok(RemapReviewResponse {
            session_id: session.session_id,
            revision: session.revision,
            remaps,
            dependency_impacts,
        })
    }

    /// 14. `POST /api/v1/imports/:id/reviews`
    pub fn review_import_dependencies(
        &self,
        session_id: &str,
        req: &ReviewDependenciesRequest,
    ) -> Result<ImportSessionSummary> {
        let mut store = self
            .store
            .lock()
            .map_err(|_| AppError::InvalidInput("store lock poisoned".into()))?;
        let session = load_session_or_404(&store, session_id)?;
        ensure_session_mutable(&session)?;
        if session.revision != req.expected_revision {
            return Err(AppError::Conflict(format!(
                "修订号冲突（预期 r{}，实际 r{}）",
                req.expected_revision, session.revision
            )));
        }
        let existing = store
            .list_dependency_reviews(session_id)
            .map_err(map_storage_err)?;
        let by_id: BTreeMap<&str, &DependencyReviewRecord> =
            existing.iter().map(|r| (r.impact_id.as_str(), r)).collect();

        let (now_str, now_epoch) = now_iso_and_epoch();
        let (active_constraints, scenario_ancestry) =
            if let Some(pid) = session.project_id.as_deref() {
                let (_, active) = load_constraints(&store, pid)?;
                let ancestry = session_target_scenario_ancestry(&store, &session)?;
                (active, ancestry)
            } else {
                (Vec::new(), Vec::new())
            };
        // P0-H: Validate ALL decisions completely before writing anything, then commit atomically.
        let mut updates = Vec::with_capacity(req.decisions.len());
        for item in &req.decisions {
            let rec = by_id.get(item.impact_id.as_str()).ok_or_else(|| {
                AppError::NotFound(format!("dependency impact {}", item.impact_id))
            })?;
            let new_ids: Vec<String> = serde_json::from_str(&rec.affected_new_ids_json)?;
            let mut final_note = item
                .note
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("工程师已复核")
                .to_owned();

            // Enforce redline: cannot carry forward onto empty targets; CreateSupersededConstraint requires real verified replacement (`P0-E`)
            let (new_state, still_blocking) = match item.decision {
                DependencyDecision::CarryForwardToNewTargets => {
                    if new_ids.is_empty() {
                        return Err(AppError::ValidationBlocked(format!(
                            "依赖 {} 无新目标对象，禁止延续至空目标（须管理员撤销原约束）",
                            rec.dependency_id
                        )));
                    }
                    (BindingState::Active, false)
                }
                DependencyDecision::CreateSupersededConstraint => {
                    if rec.dependency_kind != "hard_constraint" {
                        return Err(AppError::ValidationBlocked(
                            "仅硬约束支持替代约束决定".into(),
                        ));
                    }
                    let pid = session.project_id.as_deref().ok_or_else(|| {
                        AppError::ValidationBlocked("当前会话未绑定项目，无法核验替代约束".into())
                    })?;
                    let rep_id = item.replacement_constraint_id.as_deref().unwrap_or("");
                    let required_targets = effective_target_ids_for_constraint(
                        &store,
                        &session,
                        &rec.dependency_id,
                        &active_constraints,
                        &existing,
                    )?;
                    validate_superseded_replacement_constraint(
                        &store,
                        pid,
                        &rec.dependency_id,
                        rep_id,
                        &required_targets,
                        &scenario_ancestry,
                        now_epoch,
                    )?;
                    final_note = encode_replacement_note(&final_note, rep_id.trim());
                    (BindingState::Superseded, false)
                }
                DependencyDecision::MarkTargetMissingAndRequireAdminRevoke => {
                    // Deletion / missing target NEVER silently lifts a hard constraint!
                    (BindingState::TargetMissing, true)
                }
                DependencyDecision::MarkCitationNeedsRecheck => {
                    if rec.dependency_kind != "standard_citation" {
                        return Err(AppError::ValidationBlocked(
                            "硬约束不得使用规范引文复核选项绕过".into(),
                        ));
                    }
                    (BindingState::Invalidated, false)
                }
            };
            updates.push(DependencyReviewUpdateItem {
                impact_id: item.impact_id.clone(),
                decision: decision_str(item.decision).to_owned(),
                binding_state: binding_state_str(new_state).to_owned(),
                blocking_commit: still_blocking,
                review_note: final_note,
                reviewed_by: "workspace_admin".to_owned(),
                reviewed_at: now_str.clone(),
            });
        }

        // P0-H: Single atomic SQLite TX for ALL review updates + CAS revision bump + preview invalidation
        let updated = store
            .apply_dependency_reviews_cas_tx(
                session_id,
                req.expected_revision,
                &updates,
                &ImportSessionUpdate {
                    status: session.status,
                    mapping_json: session.mapping_json,
                    crs_json: session.crs_json,
                    snapshot_id: session.snapshot_id,
                    preview_token: None,
                    preview_payload_json: None,
                    preview_expires_at: None,
                    updated_at: now_str,
                },
            )
            .map_err(map_storage_err)?;

        build_session_summary(&store, &updated)
    }

    /// 15. `POST /api/v1/imports/:id/export-preview`
    pub fn preview_import_export(
        &self,
        session_id: &str,
        req: &PreviewExportRequest,
    ) -> Result<ExportPreviewResponse> {
        let store = self
            .store
            .lock()
            .map_err(|_| AppError::InvalidInput("store lock poisoned".into()))?;
        let session = load_session_or_404(&store, session_id)?;
        ensure_session_mutable(&session)?;
        if session.revision != req.expected_revision {
            return Err(AppError::Conflict(format!(
                "修订号冲突（预期 r{}，实际 r{}）",
                req.expected_revision, session.revision
            )));
        }
        let blob = load_current_graph_blob(&store, &session)?.ok_or_else(|| {
            AppError::Conflict("来源、映射或坐标系已变化且尚未重新分析，禁止导出旧图预览".into())
        })?;

        // P0-B: Recompute current source_set / mapping / crs hashes and verify against snapshot
        let (cur_source_hash, cur_mapping_hash, cur_crs_hash, _) =
            compute_session_config_hashes(&store, &session)?;
        if blob.snapshot.source_set_hash != cur_source_hash
            || blob.snapshot.mapping_hash != cur_mapping_hash
            || blob.snapshot.crs_hash != cur_crs_hash
        {
            return Err(AppError::Conflict(
                "当前来源、映射或坐标系与最近一次分析快照不一致，请重新运行规则体检后再导出预览"
                    .into(),
            ));
        }

        let engine = parse_engine_label(&session.target_engine)?;
        let remaps_rows = store
            .list_object_remaps(session_id)
            .map_err(map_storage_err)?;
        let remaps_domain = records_to_remaps(&remaps_rows)?;
        let review_rows = store
            .list_dependency_reviews(session_id)
            .map_err(map_storage_err)?;
        let (analyzed_crev, fps) = load_prior_impact_fingerprints(&store, &session);
        let effective_analyzed_crev = blob.analyzed_constraint_revision.or(analyzed_crev);
        let impacts = records_to_impacts(&review_rows, &remaps_domain, Some(&fps))?;

        let (now_str, now_epoch) = now_iso_and_epoch();
        // P0-C: Verify project hard-constraint revision has not changed since analysis!
        let (base_doc_hash, constraint_revision, approval_citation_hash) = if let Some(pid) =
            session.project_id.as_deref()
        {
            let proj = store
                .get_project(pid)
                .map_err(map_storage_err)?
                .ok_or_else(|| AppError::NotFound(format!("project {pid}")))?;
            let (cur_crev, _) = load_constraints(&store, pid)?;
            if effective_analyzed_crev != Some(cur_crev) {
                return Err(AppError::Conflict(format!(
                    "项目硬约束修订已在分析后变更（分析时 {:?}，当前 {cur_crev}），请重新运行体检分析并复核受影响依赖",
                    effective_analyzed_crev
                )));
            }
            // P0-E: Re-verify every CreateSupersededConstraint decision still points to a valid
            // active replacement covering its effective scope/ancestry/type/fields without cycles.
            validate_superseded_review_rows(&store, &session, pid, &review_rows, now_epoch)?;

            // P0-G: Freeze the complete approved citation set version and reject stale snapshots.
            let current_approval_hash = store
                .approved_citations_hash(pid)
                .map_err(map_storage_err)?;
            match blob.approval_citation_hash.as_deref() {
                Some(analyzed_hash) if analyzed_hash != current_approval_hash => {
                    return Err(AppError::Conflict(format!(
                        "项目审批引用集合已在分析后变更（分析时 {analyzed_hash}，当前 {current_approval_hash}），请重新运行体检分析并复核受影响依赖"
                    )));
                }
                Some(_) => {}
                None => {
                    return Err(AppError::Conflict(
                        "当前分析快照缺少项目审批引用集合版本（旧版快照无法证明审批集合），请重新运行体检分析并复核受影响依赖"
                            .into(),
                    ));
                }
            }
            (
                Some(proj.base_doc_hash),
                Some(cur_crev),
                Some(current_approval_hash),
            )
        } else {
            (None, None, None)
        };

        // Check unresolved blocking dependency impacts even if a decision marked TargetMissing
        let still_blocking_deps: Vec<String> = review_rows
            .iter()
            .filter(|r| r.blocking_commit)
            .map(|r| format!("{}({})", r.dependency_id, r.binding_state))
            .collect();
        if !still_blocking_deps.is_empty() {
            return Err(AppError::ValidationBlocked(format!(
                "存在 {} 项未解除的硬约束/依赖阻断，禁止生成正式导出凭据: {:?}",
                still_blocking_deps.len(),
                still_blocking_deps
            )));
        }

        let unit_policy = UnitPolicy::default();
        let title = req
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Hydro-Workbench 0D2 Export");
        let export_out = export_topology_to_inp(&blob.graph, engine, title, &unit_policy, &impacts)
            .map_err(AppError::ValidationBlocked)?;

        // Freeze the verified INP text in content-addressed blob storage
        let (inp_blob_blake3, inp_blob_relpath) = store
            .write_import_blob("exports", "inp", export_out.inp_text.as_bytes())
            .map_err(map_storage_err)?;

        let repairs = store
            .list_import_repairs(session_id)
            .map_err(map_storage_err)?;
        let repair_plan_hash = canonical_json_hash(&repairs).map_err(AppError::Domain)?;
        let remap_hash = canonical_json_hash(&remaps_rows).map_err(AppError::Domain)?;
        let dependency_review_hash = canonical_json_hash(&review_rows).map_err(AppError::Domain)?;

        let expires_at = now_epoch + PREVIEW_TOKEN_TTL_SECS;
        let preview_token = self.next_id("impv");
        let next_revision = session.revision + 1;

        let frozen_payload = FrozenImportPreviewPayload {
            project_id: session.project_id.clone(),
            base_scenario_id: session.base_scenario_id.clone(),
            base_doc_hash,
            import_session_id: session.session_id.clone(),
            session_revision: next_revision,
            source_set_hash: blob.snapshot.source_set_hash.clone(),
            mapping_hash: blob.snapshot.mapping_hash.clone(),
            crs_hash: blob.snapshot.crs_hash.clone(),
            graph_hash: blob.snapshot.graph_hash.clone(),
            repair_plan_hash,
            remap_hash,
            dependency_review_hash,
            constraint_revision,
            export_inp_hash: export_out.plan.inp_hash.clone(),
            expires_at,
            inp_blob_relpath,
            inp_blob_blake3,
            snapshot_id: blob.snapshot.snapshot_id.as_str().to_owned(),
            object_count: export_out.plan.object_bindings.len(),
            engine,
            approval_citation_hash,
        };

        let updated = store
            .update_import_session_cas(
                session_id,
                req.expected_revision,
                &ImportSessionUpdate {
                    status: "previewed".into(),
                    mapping_json: session.mapping_json,
                    crs_json: session.crs_json,
                    snapshot_id: session.snapshot_id,
                    preview_token: Some(preview_token.clone()),
                    preview_payload_json: Some(serde_json::to_string(&frozen_payload)?),
                    preview_expires_at: Some(expires_at.to_string()),
                    updated_at: now_str,
                },
            )
            .map_err(map_storage_err)?;

        let ExportPlan {
            engine,
            graph_hash,
            explicit_defaults,
            unresolved_blockers,
            unresolved_dependency_impacts,
            inp_hash,
            source_coverage_ratio,
            total_length_m,
            readiness,
            roundtrip,
            ..
        } = export_out.plan;

        let inp_preview_lines: Vec<String> = export_out
            .inp_text
            .lines()
            .take(120)
            .map(str::to_owned)
            .collect();

        Ok(ExportPreviewResponse {
            session_id: updated.session_id,
            revision: updated.revision,
            preview_token,
            expires_at: expires_at.to_string(),
            engine,
            graph_hash,
            inp_hash,
            node_count: roundtrip.readback_node_count,
            link_count: roundtrip.readback_link_count,
            total_length_m,
            source_coverage_ratio,
            unresolved_blockers: unresolved_blockers.into_iter().map(|i| i.0).collect(),
            unresolved_dependency_impacts,
            explicit_defaults,
            readiness,
            inp_preview_lines,
        })
    }

    /// 16. `POST /api/v1/imports/:id/commit`
    pub fn commit_import(
        &self,
        session_id: &str,
        req: &CommitImportRequest,
    ) -> Result<ImportCommitResult> {
        let mut store = self
            .store
            .lock()
            .map_err(|_| AppError::InvalidInput("store lock poisoned".into()))?;
        let session = load_session_or_404(&store, session_id)?;
        ensure_session_mutable(&session)?;
        if session.revision != req.expected_revision {
            return Err(AppError::Conflict(format!(
                "提交修订号冲突（预期 r{}，实际 r{}），请重新预览",
                req.expected_revision, session.revision
            )));
        }
        let stored_token = session
            .preview_token
            .as_deref()
            .ok_or_else(|| AppError::Conflict("尚未生成冻结导出预览凭据或凭据已失效".into()))?;
        if stored_token != req.preview_token.trim() {
            return Err(AppError::Conflict(
                "提供的预览凭据与当前冻结版本不匹配，禁止跨版本或跨会话提交".into(),
            ));
        }
        let payload_json = session
            .preview_payload_json
            .as_deref()
            .ok_or_else(|| AppError::Conflict("缺少冻结预览载荷".into()))?;
        let frozen: FrozenImportPreviewPayload = serde_json::from_str(payload_json)?;

        // Re-verify ALL 15 frozen token fields server-side (`0D2-P0-15`)
        let (now_str, now_epoch) = now_iso_and_epoch();
        if frozen.expires_at <= now_epoch {
            return Err(AppError::Conflict(
                "冻结导出预览凭据已过期，请重新预览".into(),
            ));
        }
        if frozen.import_session_id != session.session_id
            || frozen.session_revision != session.revision
            || frozen.project_id != session.project_id
            || frozen.base_scenario_id != session.base_scenario_id
        {
            return Err(AppError::Conflict(
                "冻结预览凭据与当前会话/项目上下文不匹配".into(),
            ));
        }

        let current_blob = load_current_graph_blob(&store, &session)?
            .ok_or_else(|| AppError::Conflict("当前会话快照已缺失或配置已变更".into()))?;
        // P0-B: Recompute live config hashes at commit time too
        let (cur_source_hash, cur_mapping_hash, cur_crs_hash, _) =
            compute_session_config_hashes(&store, &session)?;
        if current_blob.snapshot.source_set_hash != frozen.source_set_hash
            || current_blob.snapshot.mapping_hash != frozen.mapping_hash
            || current_blob.snapshot.crs_hash != frozen.crs_hash
            || current_blob.snapshot.graph_hash != frozen.graph_hash
            || cur_source_hash != frozen.source_set_hash
            || cur_mapping_hash != frozen.mapping_hash
            || cur_crs_hash != frozen.crs_hash
        {
            return Err(AppError::Conflict(
                "来源、映射、坐标系或图拓扑已变化，旧预览凭据已失效".into(),
            ));
        }
        if current_blob.graph.counts.blocking > 0 {
            return Err(AppError::ValidationBlocked(
                "存在未解决红色阻断，禁止提交".into(),
            ));
        }
        // P0-G: Verify the complete approved citation set has not changed since snapshot/freeze.
        if let Some(pid) = session.project_id.as_deref() {
            let current_approval_hash = store
                .approved_citations_hash(pid)
                .map_err(map_storage_err)?;
            match current_blob.approval_citation_hash.as_deref() {
                Some(analyzed_hash) if analyzed_hash != current_approval_hash => {
                    return Err(AppError::Conflict(format!(
                        "项目审批引用集合已在分析后变更（分析时 {analyzed_hash}，当前 {current_approval_hash}），请重新运行体检分析并复核受影响依赖"
                    )));
                }
                Some(_) => {}
                None => {
                    return Err(AppError::Conflict(
                        "当前分析快照缺少项目审批引用集合版本（旧版快照无法证明审批集合），请重新运行体检分析并复核受影响依赖"
                            .into(),
                    ));
                }
            }
            match frozen.approval_citation_hash.as_deref() {
                Some(frozen_hash) if frozen_hash != current_approval_hash => {
                    return Err(AppError::Conflict(format!(
                        "项目审批引用集合已在冻结后变更（冻结 {frozen_hash}，当前 {current_approval_hash}），请重新生成冻结预览"
                    )));
                }
                Some(_) => {}
                None => {
                    return Err(AppError::Conflict(
                        "冻结预览缺少项目审批引用集合版本（旧版冻结载荷无法证明审批集合），请重新运行体检分析并生成冻结预览"
                            .into(),
                    ));
                }
            }
        }

        let repairs = store
            .list_import_repairs(session_id)
            .map_err(map_storage_err)?;
        let remaps = store
            .list_object_remaps(session_id)
            .map_err(map_storage_err)?;
        let reviews = store
            .list_dependency_reviews(session_id)
            .map_err(map_storage_err)?;
        if canonical_json_hash(&repairs).map_err(AppError::Domain)? != frozen.repair_plan_hash
            || canonical_json_hash(&remaps).map_err(AppError::Domain)? != frozen.remap_hash
            || canonical_json_hash(&reviews).map_err(AppError::Domain)?
                != frozen.dependency_review_hash
        {
            return Err(AppError::Conflict(
                "修复记录、重映射或依赖复核状态已变化，请重新生成冻结预览".into(),
            ));
        }
        if reviews.iter().any(|r| r.blocking_commit) {
            return Err(AppError::ValidationBlocked(
                "仍存在未解除阻断的硬约束或规范引用依赖".into(),
            ));
        }

        // Read back the server-frozen INP blob and verify exact digest
        let inp_bytes = store
            .read_import_blob(&frozen.inp_blob_relpath, &frozen.inp_blob_blake3)
            .map_err(map_storage_err)?;
        let actual_inp_hash = format!("blake3:{}", blake3::hash(&inp_bytes).to_hex());
        if actual_inp_hash != frozen.export_inp_hash {
            return Err(AppError::Conflict(
                "冻结 INP Blob 摘要校验失败，已阻断提交".into(),
            ));
        }
        let doc_hash = store.put_inp_blob(&inp_bytes).map_err(map_storage_err)?;
        let scenario_type_enum =
            parse_scenario_type(req.scenario_type.as_deref().unwrap_or("Normal"))?;
        let scenario_type_str = scenario_type_label(scenario_type_enum).to_owned();

        // Atomic commit: either new project or re-import child scenario
        if let Some(pid) = session.project_id.as_deref() {
            let project = store
                .get_project(pid)
                .map_err(map_storage_err)?
                .ok_or_else(|| AppError::NotFound(format!("project {pid}")))?;
            if frozen.base_doc_hash.as_deref() != Some(project.base_doc_hash.as_str()) {
                return Err(AppError::Conflict("项目基础文档哈希已变化".into()));
            }
            let (cur_crev, active_constraints) = load_constraints(&store, pid)?;
            let (analyzed_crev_summary, fps) = load_prior_impact_fingerprints(&store, &session);
            let analyzed_crev = current_blob
                .analyzed_constraint_revision
                .or(analyzed_crev_summary);
            if frozen.constraint_revision != Some(cur_crev) || analyzed_crev != Some(cur_crev) {
                return Err(AppError::Conflict(format!(
                    "项目硬约束修订已从 {:?}（分析时 {:?}）变更为 {cur_crev}，旧导出预览凭据已失效",
                    frozen.constraint_revision, analyzed_crev
                )));
            }
            // P0-E: Re-verify superseded replacement constraints at commit time inside lock
            validate_superseded_review_rows(&store, &session, pid, &reviews, now_epoch)?;

            let parent_id = if let Some(bsid) = session.base_scenario_id.clone() {
                bsid
            } else {
                store
                    .list_scenarios_by_project(pid)
                    .map_err(map_storage_err)?
                    .into_iter()
                    .find(|s| s.parent_id.is_none())
                    .map(|s| s.scenario_id)
                    .ok_or_else(|| AppError::NotFound("project root scenario".into()))?
            };

            let new_scenario_id = self.next_id("scen");
            let remaps_domain = records_to_remaps(&remaps)?;
            let impacts = records_to_impacts(&reviews, &remaps_domain, Some(&fps))?;
            // P0-D: Start from the parent scenario's effective bindings and merge every
            // impact belonging to one constraint, preserving unchanged protected targets.
            let base_bindings = load_base_bindings_with_resolved_uids(
                &store,
                pid,
                &parent_id,
                &active_constraints,
            )?;
            let mut bindings = build_constraint_bindings_with_effective(
                &new_scenario_id,
                &doc_hash,
                &active_constraints,
                &impacts,
                &base_bindings,
                &remaps_domain,
            );
            // Apply reviewer decisions to constraint bindings, merging ALL impacts per dependency
            // instead of letting the last impact overwrite previously merged targets (`P0-D`).
            let mut impacts_by_dep: BTreeMap<&str, Vec<&DependencyImpact>> = BTreeMap::new();
            for imp in impacts
                .iter()
                .filter(|imp| imp.kind == DependencyKind::HardConstraint)
            {
                impacts_by_dep
                    .entry(imp.dependency_id.as_str())
                    .or_default()
                    .push(imp);
            }
            for b in &mut bindings {
                let Some(dep_impacts) = impacts_by_dep.get(b.constraint_id.as_str()) else {
                    continue;
                };
                let decisions: Vec<DependencyDecision> = dep_impacts
                    .iter()
                    .filter_map(|imp| imp.reviewer_decision)
                    .collect();
                if decisions.is_empty() {
                    continue;
                }
                let decision =
                    if decisions.contains(&DependencyDecision::CreateSupersededConstraint) {
                        DependencyDecision::CreateSupersededConstraint
                    } else if decisions
                        .contains(&DependencyDecision::MarkTargetMissingAndRequireAdminRevoke)
                    {
                        DependencyDecision::MarkTargetMissingAndRequireAdminRevoke
                    } else if decisions.contains(&DependencyDecision::CarryForwardToNewTargets) {
                        DependencyDecision::CarryForwardToNewTargets
                    } else {
                        continue;
                    };
                let merged_uids = b.target_uids.clone();
                let merged_ids = b.target_engine_ids.clone();
                *b = resolve_constraint_binding(b, decision, merged_uids, merged_ids)
                    .map_err(AppError::ValidationBlocked)?;
            }
            let constraint_binding_rows: Vec<ConstraintBindingRow> = bindings
                .iter()
                .map(|b| {
                    Ok(ConstraintBindingRow {
                        binding_id: format!("cb-{}-{}", new_scenario_id, b.constraint_id),
                        project_id: pid.to_owned(),
                        scenario_id: new_scenario_id.clone(),
                        constraint_id: b.constraint_id.clone(),
                        model_version: doc_hash.clone(),
                        target_uids_json: serde_json::to_string(&b.target_uids)?,
                        target_engine_ids_json: serde_json::to_string(&b.target_engine_ids)?,
                        binding_state: binding_state_str(b.binding_state).to_owned(),
                        source_remap_id: b.source_remap_id.clone(),
                        updated_at: now_str.clone(),
                    })
                })
                .collect::<Result<_>>()?;

            let scenario = ScenarioRecord {
                scenario_id: new_scenario_id.clone(),
                project_id: pid.to_owned(),
                parent_id: Some(parent_id),
                name: req
                    .scenario_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("重导入清洗工况")
                    .to_owned(),
                scenario_type: scenario_type_str,
                doc_hash: doc_hash.clone(),
                patch_plan_json: None,
                patch_preview_json: None,
                notes: req.notes.clone().unwrap_or_default(),
                created_at: now_epoch,
            };
            let graph_binding = ScenarioGraphBindingRecord {
                scenario_id: new_scenario_id.clone(),
                project_id: pid.to_owned(),
                session_id: session.session_id.clone(),
                snapshot_id: frozen.snapshot_id.clone(),
                graph_hash: frozen.graph_hash.clone(),
                doc_hash: doc_hash.clone(),
                created_at: now_str.clone(),
            };
            let event = EventRecord {
                event_id: 0,
                project_id: pid.to_owned(),
                scenario_id: Some(new_scenario_id.clone()),
                run_id: None,
                event_type: "import.reimported".into(),
                payload_json: serde_json::json!({
                    "session_id": session.session_id,
                    "snapshot_id": frozen.snapshot_id,
                    "graph_hash": frozen.graph_hash,
                    "doc_hash": doc_hash,
                    "object_count": frozen.object_count,
                })
                .to_string(),
                created_at: now_epoch,
            };

            let event_id = store
                .commit_import_reimport_scenario_tx_with_approval_hash(
                    session_id,
                    req.expected_revision,
                    &req.preview_token,
                    frozen.constraint_revision,
                    frozen.approval_citation_hash.as_deref(),
                    &scenario,
                    &graph_binding,
                    &constraint_binding_rows,
                    &event,
                    &now_str,
                )
                .map_err(map_storage_err)?;

            let emitted = EventRecord { event_id, ..event };
            drop(store);
            self.notify_event(emitted);

            Ok(ImportCommitResult {
                project_id: pid.to_owned(),
                scenario_id: new_scenario_id,
                graph_snapshot_id: frozen.snapshot_id,
                doc_hash,
                object_count: frozen.object_count,
                event_id,
                unresolved_blockers: 0,
            })
        } else {
            let new_project_id = self.next_id("proj");
            let root_scenario_id = self.next_id("scen");
            let proj_name = req
                .project_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("底图清洗新建管网工程")
                .to_owned();
            let scen_name = req
                .scenario_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("清洗基准工况")
                .to_owned();

            let project = ProjectRecord {
                project_id: new_project_id.clone(),
                name: proj_name,
                engine: engine_to_label(frozen.engine).to_owned(),
                base_doc_hash: doc_hash.clone(),
                created_at: now_epoch,
                updated_at: now_epoch,
                metadata_json: serde_json::json!({
                    "import_session_id": session.session_id,
                    "graph_snapshot_id": frozen.snapshot_id,
                    "source_set_hash": frozen.source_set_hash,
                })
                .to_string(),
            };
            let root_scenario = ScenarioRecord {
                scenario_id: root_scenario_id.clone(),
                project_id: new_project_id.clone(),
                parent_id: None,
                name: scen_name,
                scenario_type: scenario_type_str,
                doc_hash: doc_hash.clone(),
                patch_plan_json: None,
                patch_preview_json: None,
                notes: req.notes.clone().unwrap_or_default(),
                created_at: now_epoch,
            };
            let graph_binding = ScenarioGraphBindingRecord {
                scenario_id: root_scenario_id.clone(),
                project_id: new_project_id.clone(),
                session_id: session.session_id.clone(),
                snapshot_id: frozen.snapshot_id.clone(),
                graph_hash: frozen.graph_hash.clone(),
                doc_hash: doc_hash.clone(),
                created_at: now_str.clone(),
            };
            let event = EventRecord {
                event_id: 0,
                project_id: new_project_id.clone(),
                scenario_id: Some(root_scenario_id.clone()),
                run_id: None,
                event_type: "import.committed".into(),
                payload_json: serde_json::json!({
                    "session_id": session.session_id,
                    "snapshot_id": frozen.snapshot_id,
                    "graph_hash": frozen.graph_hash,
                    "doc_hash": doc_hash,
                    "object_count": frozen.object_count,
                })
                .to_string(),
                created_at: now_epoch,
            };

            let event_id = store
                .commit_import_new_project_tx(
                    session_id,
                    req.expected_revision,
                    &req.preview_token,
                    &project,
                    &root_scenario,
                    &graph_binding,
                    &[],
                    &event,
                    &now_str,
                )
                .map_err(map_storage_err)?;

            let emitted = EventRecord { event_id, ..event };
            drop(store);
            self.notify_event(emitted);

            Ok(ImportCommitResult {
                project_id: new_project_id,
                scenario_id: root_scenario_id,
                graph_snapshot_id: frozen.snapshot_id,
                doc_hash,
                object_count: frozen.object_count,
                event_id,
                unresolved_blockers: 0,
            })
        }
    }

    /// 17. `DELETE /api/v1/imports/:id`
    pub fn cancel_import(&self, session_id: &str) -> Result<CancelImportResponse> {
        let store = self
            .store
            .lock()
            .map_err(|_| AppError::InvalidInput("store lock poisoned".into()))?;
        let Some(session) = store
            .get_import_session(session_id)
            .map_err(map_storage_err)?
        else {
            return Err(AppError::NotFound(format!("import session {session_id}")));
        };
        if session.status == "committed" {
            return Err(AppError::Conflict("已提交的导入会话不可取消删除".into()));
        }
        let deleted = store
            .delete_import_session(session_id)
            .map_err(map_storage_err)?;
        Ok(CancelImportResponse { cancelled: deleted })
    }

    /// Shared guard enforcing `0D2-P0-13` / `0D2-P0-16`: rejects any scenario (or its ancestry)
    /// that carries unresolved `PendingReview` / `TargetMissing` / `Invalidated` hard-constraint bindings.
    pub(crate) fn ensure_no_unresolved_constraint_blocks(
        store: &WorkspaceStore,
        project_id: &str,
        scenario_id: &str,
    ) -> Result<()> {
        let ancestry = store
            .scenario_ancestor_ids(scenario_id)
            .unwrap_or_else(|_| vec![scenario_id.to_owned()]);
        for sid in &ancestry {
            let blocks = store
                .list_unresolved_scenario_constraint_blocks(project_id, sid)
                .map_err(map_storage_err)?;
            if !blocks.is_empty() {
                let names: Vec<String> = blocks
                    .iter()
                    .map(|b| format!("{}({})", b.dependency_id, b.binding_state))
                    .collect();
                return Err(AppError::ValidationBlocked(format!(
                    "工况 {scenario_id}（沿祖先链 {sid}）存在 {} 项未决硬约束阻断，禁止绕过: {}",
                    names.len(),
                    names.join(", ")
                )));
            }
            let rows = store
                .list_constraint_bindings_by_scenario(project_id, sid)
                .map_err(map_storage_err)?;
            let blocked_rows: Vec<String> = rows
                .iter()
                .filter(|r| {
                    matches!(
                        r.binding_state.as_str(),
                        "pending_review" | "target_missing" | "invalidated"
                    )
                })
                .map(|r| format!("{}({})", r.constraint_id, r.binding_state))
                .collect();
            if !blocked_rows.is_empty() {
                return Err(AppError::ValidationBlocked(format!(
                    "工况 {scenario_id}（沿祖先链 {sid}）存在未复核或目标缺失的项目硬约束: {}",
                    blocked_rows.join(", ")
                )));
            }
        }
        Ok(())
    }

    /// Loads effective versioned [`ConstraintBinding`] records and re-import [`ObjectRemap`]s
    /// across the scenario and its ancestry for `P0-D` enforcement in Patch/Branch/Optimize.
    pub(crate) fn load_effective_bindings_and_remaps(
        store: &WorkspaceStore,
        project_id: &str,
        ancestry: &[String],
    ) -> Result<(Vec<ConstraintBinding>, Vec<ObjectRemap>)> {
        let mut bindings = Vec::new();
        let mut remaps = Vec::new();
        let mut seen_sessions = BTreeSet::new();
        for sid in ancestry {
            for row in store
                .list_constraint_bindings_by_scenario(project_id, sid)
                .map_err(map_storage_err)?
            {
                bindings.push(ConstraintBinding {
                    constraint_id: row.constraint_id,
                    scenario_id: row.scenario_id,
                    model_version: row.model_version,
                    target_uids: serde_json::from_str(&row.target_uids_json)?,
                    target_engine_ids: serde_json::from_str(&row.target_engine_ids_json)?,
                    binding_state: parse_binding_state(&row.binding_state),
                    source_remap_id: row.source_remap_id,
                });
            }
            if let Some(sgb) = store
                .get_scenario_graph_binding(sid)
                .map_err(map_storage_err)?
                && seen_sessions.insert(sgb.session_id.clone())
            {
                let recs = store
                    .list_object_remaps(&sgb.session_id)
                    .map_err(map_storage_err)?;
                remaps.extend(records_to_remaps(&recs)?);
            }
        }
        Ok((bindings, remaps))
    }

    /// Unified production hard-constraint gate (`P0-D`): enforces both legacy project constraints
    /// AND re-imported versioned `ConstraintBinding` targets (e.g., split pipes `P1A`/`P1B`,
    /// renamed targets, child scenarios inheriting bindings, and unresolved blocks).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn enforce_scenario_constraints_with_bindings(
        store: &WorkspaceStore,
        project_id: &str,
        scenario_id: &str,
        scenario_doc_hash: &str,
        project_base_doc_hash: &str,
        ancestry: &[String],
        active: &[ProjectConstraint],
        now: i64,
        diffs: &[hydro_domain::patch::FieldDiff],
        target_model: &HydroModel,
    ) -> Result<()> {
        Self::ensure_no_unresolved_constraint_blocks(store, project_id, scenario_id)?;
        let (bindings, remaps) =
            Self::load_effective_bindings_and_remaps(store, project_id, ancestry)?;
        if !bindings.is_empty() || !remaps.is_empty() {
            check_constraints_with_bindings(
                active,
                &bindings,
                &remaps,
                scenario_id,
                scenario_doc_hash,
                ancestry,
                now,
                diffs,
                target_model,
            )
            .map_err(|violations| {
                let msg = violations
                    .into_iter()
                    .map(|v| format!("[{}] {}", v.constraint_id, v.message))
                    .collect::<Vec<_>>()
                    .join("；");
                AppError::ValidationBlocked(msg)
            })?;
            // Also enforce any non-bound constraints against original project_base_doc_hash
            // (skipping constraints that already have an explicit binding record on this lineage).
            let bound_ids: BTreeSet<&str> =
                bindings.iter().map(|b| b.constraint_id.as_str()).collect();
            let unbound: Vec<ProjectConstraint> = active
                .iter()
                .filter(|c| !bound_ids.contains(c.constraint_id.as_str()))
                .cloned()
                .collect();
            if !unbound.is_empty() {
                check_constraints(
                    &unbound,
                    project_base_doc_hash,
                    ancestry,
                    now,
                    diffs,
                    target_model,
                )
                .map_err(AppError::ValidationBlocked)?;
            }
            return Ok(());
        }
        check_constraints(
            active,
            project_base_doc_hash,
            ancestry,
            now,
            diffs,
            target_model,
        )
        .map_err(AppError::ValidationBlocked)
    }

    /// Returns invalidated standard / project-memory citations along the scenario ancestry (`P0-G`),
    /// resolving both `memory_id` and any bound `rule_id` / `rule_ids` from `scope_json`.
    pub(crate) fn invalidated_citations_for_scenario(
        store: &WorkspaceStore,
        project_id: &str,
        scenario_id: &str,
    ) -> Result<InvalidatedCitationSummary> {
        let ancestry = store
            .scenario_ancestor_ids(scenario_id)
            .unwrap_or_else(|_| vec![scenario_id.to_owned()]);
        let mut summary = InvalidatedCitationSummary::default();
        let mut seen_sessions = BTreeSet::new();
        for sid in &ancestry {
            let Some(binding) = store
                .get_scenario_graph_binding(sid)
                .map_err(map_storage_err)?
            else {
                continue;
            };
            if !seen_sessions.insert(binding.session_id.clone()) {
                continue;
            }
            let reviews = store
                .list_dependency_reviews(&binding.session_id)
                .map_err(map_storage_err)?;
            for r in reviews {
                if r.dependency_kind != "standard_citation" {
                    continue;
                }
                if !matches!(
                    r.binding_state.as_str(),
                    "invalidated" | "pending_review" | "target_missing"
                ) {
                    continue;
                }
                summary.memory_ids.insert(r.dependency_id.clone());
                let mut desc = format!("{}({})", r.dependency_id, r.binding_state);
                if let Ok(Some(mem)) = store.get_memory_item(project_id, &r.dependency_id)
                    && let Some(scope_str) = mem.scope_json.as_deref()
                    && let Ok(val) = serde_json::from_str::<serde_json::Value>(scope_str)
                {
                    if let Some(rid) = val.get("rule_id").and_then(|v| v.as_str()) {
                        summary.rule_ids.insert(rid.to_owned());
                        desc.push_str(&format!("->{rid}"));
                    }
                    if let Some(arr) = val.get("rule_ids").and_then(|v| v.as_array()) {
                        for item in arr {
                            if let Some(rid) = item.as_str() {
                                summary.rule_ids.insert(rid.to_owned());
                            }
                        }
                    }
                    if let Some(cid) = val.get("citation_id").and_then(|v| v.as_str()) {
                        summary.memory_ids.insert(cid.to_owned());
                    }
                }
                summary.descriptions.push(desc);
            }
        }
        Ok(summary)
    }

    /// Collects still-valid `approved` project memory citations bound to objects so formal reports
    /// include valid approved project references and exclude any invalidated citations (`P0-G`).
    pub(crate) fn valid_approved_citation_traces_for_scenario(
        store: &WorkspaceStore,
        project_id: &str,
        scenario_id: &str,
        doc_hash: &str,
        run_id: Option<&str>,
        simulation_key: Option<&str>,
        invalidated: &InvalidatedCitationSummary,
    ) -> Result<Vec<hydro_domain::report::EvidenceTraceItem>> {
        let mut traces = Vec::new();
        let mut citations: Vec<ApprovedCitationSnapshot> = Vec::new();
        let mut used_frozen = false;
        // P0-G: Walk this project's scenario ancestry (child first) to locate the nearest
        // re-import snapshot (a non-root scenario carrying a formal graph binding, including
        // through ordinary branch descendants without their own snapshot). That snapshot is
        // authoritative: if it predates frozen approval citations it proves nothing, so we
        // emit no approved citations rather than falling back to the live list (which could
        // inject post-approval content). Root projects without any re-import ancestor keep
        // their existing behavior.
        if let Some(scenario) = store.get_scenario(scenario_id).map_err(map_storage_err)?
            && scenario.parent_id.is_some()
        {
            let ancestry = store
                .scenario_ancestor_ids(scenario_id)
                .unwrap_or_else(|_| vec![scenario_id.to_owned()]);
            let mut nearest_reimport: Option<Option<PersistedGraphBlob>> = None;
            for sid in &ancestry {
                let Some(ancestor) = store.get_scenario(sid).map_err(map_storage_err)? else {
                    continue;
                };
                if ancestor.parent_id.is_none() {
                    continue;
                }
                let Some(binding) = store
                    .get_scenario_graph_binding(sid)
                    .map_err(map_storage_err)?
                else {
                    continue;
                };
                let blob = match store
                    .get_hydrograph_snapshot(&binding.snapshot_id)
                    .map_err(map_storage_err)?
                {
                    Some(snapshot) => Some(load_graph_blob_by_snapshot_record(store, &snapshot)?),
                    None => None,
                };
                nearest_reimport = Some(blob);
                break;
            }
            if let Some(blob_opt) = nearest_reimport {
                used_frozen = true;
                if let Some(blob) = blob_opt
                    && blob.approval_citation_hash.is_some()
                {
                    citations = blob
                        .frozen_approved_citations
                        .into_iter()
                        .map(|binding| binding.citation)
                        .collect();
                }
            } else {
                // No re-import ancestor: preserve legacy behavior for branches of the
                // original root project (use an ancestor bound snapshot when it carries a
                // frozen approval set, otherwise fall through to live approved citations).
                for sid in ancestry {
                    let Some(binding) = store
                        .get_scenario_graph_binding(&sid)
                        .map_err(map_storage_err)?
                    else {
                        continue;
                    };
                    let Some(snapshot) = store
                        .get_hydrograph_snapshot(&binding.snapshot_id)
                        .map_err(map_storage_err)?
                    else {
                        continue;
                    };
                    let blob = load_graph_blob_by_snapshot_record(store, &snapshot)?;
                    if blob.approval_citation_hash.is_some() {
                        citations = blob
                            .frozen_approved_citations
                            .into_iter()
                            .map(|binding| binding.citation)
                            .collect();
                        used_frozen = true;
                        break;
                    }
                }
            }
        }
        if !used_frozen {
            citations = store
                .list_approved_citations(project_id)
                .map_err(map_storage_err)?;
        }
        for mem in citations
            .into_iter()
            .filter(|m| m.item_type == "annotation")
        {
            if invalidated.memory_ids.contains(&mem.memory_id) {
                continue;
            }
            let Some(scope_str) = mem.scope_json.as_deref() else {
                continue;
            };
            let Ok(val) = serde_json::from_str::<serde_json::Value>(scope_str) else {
                continue;
            };
            let Some(arr) = val.get("object_ids").and_then(|v| v.as_array()) else {
                continue;
            };
            let object_ids: Vec<&str> = arr.iter().filter_map(|v| v.as_str()).collect();
            if object_ids.is_empty() {
                continue;
            }
            if let Some(rid) = val.get("rule_id").and_then(|v| v.as_str())
                && invalidated.rule_ids.contains(rid)
            {
                continue;
            }
            let standard = val
                .get("standard")
                .and_then(|v| v.as_str())
                .unwrap_or("项目审批依据");
            let clause = val.get("clause").and_then(|v| v.as_str()).unwrap_or("");
            let rule_label = val
                .get("rule_id")
                .and_then(|v| v.as_str())
                .unwrap_or(&mem.memory_id);
            traces.push(hydro_domain::report::EvidenceTraceItem {
                trace_id: format!("citation:{}", mem.memory_id),
                metric_or_rule: format!("citation:{rule_label}"),
                display_value: mem.content.clone(),
                raw_value_repr: format!(
                    "memory_id={}, objects=[{}]",
                    mem.memory_id,
                    object_ids.join(",")
                ),
                scenario_id: scenario_id.to_owned(),
                run_id: run_id.map(str::to_owned),
                simulation_key: simulation_key.map(str::to_owned),
                doc_hash: doc_hash.to_owned(),
                source_basis: format!(
                    "项目审批规范引用 {} {} ({})",
                    standard, clause, mem.memory_id
                )
                .trim()
                .to_owned(),
            });
        }
        Ok(traces)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{
        HydroGraphSnapshotRecord, ImportSessionRecord, ProjectRecord, ScenarioRecord,
    };
    use hydro_domain::hydrograph::SnapshotId;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempRoot(PathBuf);
    impl TempRoot {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "hydro-0d2-guards-unit-{tag}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn citation_scope() -> String {
        serde_json::json!({
            "object_ids": ["P1"],
            "rule_id": "water.pipe_max_velocity",
            "standard": "GB 50013-2018",
            "clause": "7.1.3"
        })
        .to_string()
    }

    fn frozen_binding(memory_id: &str) -> FrozenCitationBinding {
        FrozenCitationBinding {
            citation: ApprovedCitationSnapshot {
                memory_id: memory_id.into(),
                item_type: "annotation".into(),
                content: format!("{memory_id} frozen citation"),
                source_ref: None,
                scope_json: Some(citation_scope()),
                proposed_by: "tester".into(),
                reviewed_at: Some(1),
                reviewer_note: None,
            },
            scenario_id: None,
            model_version: None,
            target_engine_ids: vec!["P1".into()],
            target_uids: Vec::new(),
        }
    }

    fn insert_snapshot(
        store: &WorkspaceStore,
        session_id: &str,
        snapshot_id: &str,
        approval_hash: Option<&str>,
        frozen_memory_id: Option<&str>,
    ) {
        let blob = PersistedGraphBlob {
            snapshot: HydroGraphSnapshot {
                schema_version: 1,
                snapshot_id: SnapshotId::new(snapshot_id),
                parent_snapshot_id: None,
                source_set_hash: "source".into(),
                mapping_hash: "mapping".into(),
                crs_hash: "crs".into(),
                graph_hash: "graph".into(),
                revision: 1,
            },
            semantic: SemanticLayer::default(),
            graph: TopologyGraph::default(),
            repair_remaps: Vec::new(),
            analyzed_constraint_revision: None,
            mapping: None,
            approval_citation_hash: approval_hash.map(str::to_owned),
            frozen_approved_citations: frozen_memory_id
                .map(|id| vec![frozen_binding(id)])
                .unwrap_or_default(),
        };
        let bytes = serde_json::to_vec(&blob).unwrap();
        let (hash, relpath) = store
            .write_import_blob("snapshots", "json", &bytes)
            .unwrap();
        let summary = serde_json::json!({ "blob_blake3": hash }).to_string();
        store
            .insert_hydrograph_snapshot(&HydroGraphSnapshotRecord {
                snapshot_id: snapshot_id.into(),
                session_id: session_id.into(),
                parent_snapshot_id: None,
                revision: 1,
                source_set_hash: "source".into(),
                mapping_hash: "mapping".into(),
                crs_hash: "crs".into(),
                graph_hash: "graph".into(),
                blob_relpath: relpath,
                summary_json: summary,
                created_at: "t".into(),
            })
            .unwrap();
    }

    fn insert_graph_binding(
        db_path: &Path,
        scenario_id: &str,
        project_id: &str,
        session_id: &str,
        snapshot_id: &str,
    ) {
        let conn = rusqlite::Connection::open(db_path).unwrap();
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        conn.execute(
            "INSERT INTO scenario_graph_bindings (
                scenario_id, project_id, session_id, snapshot_id, graph_hash, doc_hash, created_at
             ) VALUES (?1, ?2, ?3, ?4, 'graph', 'doc', 't');",
            rusqlite::params![scenario_id, project_id, session_id, snapshot_id],
        )
        .unwrap();
    }

    fn insert_approved_live_citation(db_path: &Path, project_id: &str, memory_id: &str) {
        let conn = rusqlite::Connection::open(db_path).unwrap();
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        conn.execute(
            "INSERT INTO project_memory_items (
                memory_id, project_id, item_type, content, status, source_ref, scope_json,
                proposed_by, created_at, reviewed_at, reviewer_note
             ) VALUES (?1, ?2, 'annotation', ?3, 'approved', NULL, ?4, 'tester', 1, 1, NULL);",
            rusqlite::params![
                memory_id,
                project_id,
                format!("{memory_id} live citation"),
                citation_scope()
            ],
        )
        .unwrap();
    }

    fn scenario_record(
        project_id: &str,
        scenario_id: &str,
        parent_id: Option<&str>,
    ) -> ScenarioRecord {
        ScenarioRecord {
            scenario_id: scenario_id.into(),
            project_id: project_id.into(),
            parent_id: parent_id.map(str::to_owned),
            name: scenario_id.into(),
            scenario_type: "Normal".into(),
            doc_hash: "doc".into(),
            patch_plan_json: None,
            patch_preview_json: None,
            created_at: 1,
            notes: String::new(),
        }
    }

    fn setup_store(root: &Path, project_id: &str) -> WorkspaceStore {
        let store = WorkspaceStore::open(root).unwrap();
        store
            .insert_project(&ProjectRecord {
                project_id: project_id.into(),
                name: project_id.into(),
                engine: "epanet".into(),
                base_doc_hash: "doc".into(),
                created_at: 1,
                updated_at: 1,
                metadata_json: "{}".into(),
            })
            .unwrap();
        store
            .create_import_session(&ImportSessionRecord {
                session_id: "sess-guard".into(),
                project_id: Some(project_id.into()),
                base_scenario_id: None,
                target_engine: "epanet".into(),
                status: "committed".into(),
                revision: 1,
                owner_role: "workspace_admin".into(),
                mapping_json: "{}".into(),
                crs_json: "{}".into(),
                snapshot_id: None,
                preview_token: None,
                preview_payload_json: None,
                preview_expires_at: None,
                created_at: "t".into(),
                updated_at: "t".into(),
            })
            .unwrap();
        store
    }

    fn trace_ids(store: &WorkspaceStore, project_id: &str, scenario_id: &str) -> Vec<String> {
        WorkspaceService::valid_approved_citation_traces_for_scenario(
            store,
            project_id,
            scenario_id,
            "doc",
            None,
            None,
            &InvalidatedCitationSummary::default(),
        )
        .unwrap()
        .into_iter()
        .map(|trace| trace.trace_id)
        .collect()
    }

    #[test]
    fn p0_g_citation_ancestry_uses_nearest_reimport_snapshot_and_blocks_legacy_unverified() {
        let temp = TempRoot::new("legacy-ancestor");
        let project_id = "proj-legacy";
        let store = setup_store(temp.path(), project_id);
        for (sid, parent) in [
            ("root", None),
            ("child", Some("root")),
            ("branch", Some("child")),
            ("grand", Some("branch")),
            ("root_branch", Some("root")),
        ] {
            store
                .insert_scenario(&scenario_record(project_id, sid, parent))
                .unwrap();
        }
        insert_snapshot(
            &store,
            "sess-guard",
            "snap-root",
            Some("hash-root"),
            Some("mem-root"),
        );
        // Legacy re-import snapshot that predates approval_citation_hash.
        insert_snapshot(&store, "sess-guard", "snap-child", None, None);
        drop(store);

        let db = temp.path().join("workbench.sqlite3");
        insert_graph_binding(&db, "root", project_id, "sess-guard", "snap-root");
        insert_graph_binding(&db, "child", project_id, "sess-guard", "snap-child");
        insert_approved_live_citation(&db, project_id, "mem-live");

        let store = WorkspaceStore::open(temp.path()).unwrap();
        for sid in ["child", "branch", "grand"] {
            assert!(
                trace_ids(&store, project_id, sid).is_empty(),
                "legacy re-import snapshot cannot prove approvals; {sid} must not receive older frozen or live citations"
            );
        }
        assert_eq!(
            trace_ids(&store, project_id, "root"),
            vec!["citation:mem-live".to_owned()],
            "root project without re-import ancestor keeps live citation behavior"
        );
        assert_eq!(
            trace_ids(&store, project_id, "root_branch"),
            vec!["citation:mem-root".to_owned()],
            "branch of original root project keeps legacy frozen-root behavior"
        );
    }

    #[test]
    fn p0_g_citation_ancestry_prefers_nearest_reimport_snapshot_over_older_reimport() {
        let temp = TempRoot::new("nearest-ancestor");
        let project_id = "proj-nearest";
        let store = setup_store(temp.path(), project_id);
        for (sid, parent) in [
            ("root", None),
            ("child1", Some("root")),
            ("branch1", Some("child1")),
            ("child2", Some("child1")),
            ("branch2", Some("child2")),
            ("grand2", Some("branch2")),
        ] {
            store
                .insert_scenario(&scenario_record(project_id, sid, parent))
                .unwrap();
        }
        insert_snapshot(
            &store,
            "sess-guard",
            "snap-root",
            Some("hash-root"),
            Some("mem-root"),
        );
        insert_snapshot(
            &store,
            "sess-guard",
            "snap-child1",
            Some("hash-c1"),
            Some("mem-c1"),
        );
        insert_snapshot(
            &store,
            "sess-guard",
            "snap-child2",
            Some("hash-c2"),
            Some("mem-c2"),
        );
        drop(store);

        let db = temp.path().join("workbench.sqlite3");
        insert_graph_binding(&db, "root", project_id, "sess-guard", "snap-root");
        insert_graph_binding(&db, "child1", project_id, "sess-guard", "snap-child1");
        insert_graph_binding(&db, "child2", project_id, "sess-guard", "snap-child2");
        insert_approved_live_citation(&db, project_id, "mem-live");

        let store = WorkspaceStore::open(temp.path()).unwrap();
        assert_eq!(
            trace_ids(&store, project_id, "child1"),
            vec!["citation:mem-c1".to_owned()]
        );
        assert_eq!(
            trace_ids(&store, project_id, "branch1"),
            vec!["citation:mem-c1".to_owned()],
            "ordinary branch must resolve nearest re-import ancestor snapshot"
        );
        assert_eq!(
            trace_ids(&store, project_id, "grand2"),
            vec!["citation:mem-c2".to_owned()],
            "branch grandchild must use the nearest re-import snapshot, not an older one or live list"
        );
        assert_eq!(
            trace_ids(&store, project_id, "root"),
            vec!["citation:mem-live".to_owned()]
        );
    }
}
