//! Project-scoped hard constraints confirmed explicitly by an engineer.
//!
//! A rejected suggestion is only a scenario comment until management confirms
//! an exact scope. This module contains the pure matching and replay rules; the
//! workspace service persists revisions and enforces them on every patch entry.

use hydro_domain::hydrograph::identity::ObjectUid;
use hydro_domain::hydrograph::lineage::{
    BindingState, DependencyDecision, DependencyImpact, DependencyKind, ObjectRemap, RemapKind,
};
use hydro_domain::model::HydroModel;
use hydro_domain::patch::FieldDiff;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ObjectType {
    Pipe,
    Conduit,
    Junction,
    Pump,
    Valve,
    /// Matches any pipe, conduit, pump or valve.
    Link,
    GlobalOption,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ConstraintField {
    Diameter,
    Length,
    Roughness,
    MinorLoss,
    Demand,
    ManningN,
    Status,
    Option,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectConstraint {
    pub constraint_id: String,
    pub project_id: String,
    /// Project base model version (the immutable project document hash).
    pub model_version: String,
    /// Scenarios explicitly covered; their descendants are covered as well.
    pub scenario_ids: Vec<String>,
    pub object_type: ObjectType,
    pub object_ids: Vec<String>,
    pub fields: Vec<ConstraintField>,
    /// Unix seconds. The constraint is effective only while `expires_at > now`.
    pub expires_at: i64,
}

/// Checks only the shape of a constraint. Ownership, model version, scenario
/// existence and expiry are verified by the service against the workspace.
pub fn validate_shape(constraint: &ProjectConstraint) -> Result<(), String> {
    let id = constraint.constraint_id.trim();
    if id.is_empty() || id.len() > 128 || id.chars().any(char::is_control) {
        return Err(
            "constraint_id must be a non-empty printable string of at most 128 characters".into(),
        );
    }
    if constraint.constraint_id != id {
        return Err("constraint_id must not have surrounding whitespace".into());
    }
    if constraint.project_id.trim().is_empty()
        || constraint.project_id != constraint.project_id.trim()
    {
        return Err("project_id must be a non-empty trimmed string".into());
    }
    if constraint.model_version.trim().is_empty()
        || constraint.model_version != constraint.model_version.trim()
    {
        return Err("model_version must be a non-empty trimmed string".into());
    }
    if constraint.scenario_ids.is_empty() {
        return Err("scenario_ids must not be empty".into());
    }
    let mut scenarios = HashSet::new();
    for scenario in &constraint.scenario_ids {
        if scenario.trim().is_empty() || scenario != scenario.trim() {
            return Err("scenario_ids must contain non-empty trimmed IDs".into());
        }
        if !scenarios.insert(scenario.as_str()) {
            return Err(format!("duplicate scenario_id {scenario}"));
        }
    }
    if constraint.object_ids.is_empty() {
        return Err("object_ids must not be empty".into());
    }
    let mut objects = HashSet::new();
    for object in &constraint.object_ids {
        if object.trim().is_empty() || object != object.trim() {
            return Err("object_ids must contain non-empty trimmed IDs".into());
        }
        if !objects.insert(object.to_ascii_uppercase()) {
            return Err(format!("duplicate object_id {object}"));
        }
    }
    if constraint.fields.is_empty() {
        return Err("fields must not be empty".into());
    }
    let mut fields = HashSet::new();
    for field in &constraint.fields {
        if !fields.insert(*field) {
            return Err(format!("duplicate field {field:?}"));
        }
    }
    if constraint.expires_at <= 0 {
        return Err("expires_at must be a positive Unix timestamp".into());
    }
    Ok(())
}

/// Replays persisted revisions in ascending order. Revisions must be contiguous
/// starting at 1, matching the append-only storage rule; missing entries or
/// malformed actions/payloads are rejected instead of silently relaxing the
/// constraint set.
pub fn replay_revisions<T>(
    rows: &[T],
    revision: impl Fn(&T) -> i64,
    action: impl Fn(&T) -> &str,
    constraint_id: impl Fn(&T) -> &str,
    payload: impl Fn(&T) -> &str,
) -> Result<(i64, Vec<ProjectConstraint>), String> {
    replay_revisions_inner(None, rows, revision, |_| "", action, constraint_id, payload)
}

/// Replays project-scoped revisions and additionally requires every row and
/// every parsed constraint payload to belong to `project_id`.
pub fn replay_revisions_for_project<T>(
    project_id: &str,
    rows: &[T],
    revision: impl Fn(&T) -> i64,
    row_project_id: impl Fn(&T) -> &str,
    action: impl Fn(&T) -> &str,
    constraint_id: impl Fn(&T) -> &str,
    payload: impl Fn(&T) -> &str,
) -> Result<(i64, Vec<ProjectConstraint>), String> {
    replay_revisions_inner(
        Some(project_id),
        rows,
        revision,
        row_project_id,
        action,
        constraint_id,
        payload,
    )
}

fn replay_revisions_inner<T>(
    expected_project: Option<&str>,
    rows: &[T],
    revision: impl Fn(&T) -> i64,
    row_project_id: impl Fn(&T) -> &str,
    action: impl Fn(&T) -> &str,
    constraint_id: impl Fn(&T) -> &str,
    payload: impl Fn(&T) -> &str,
) -> Result<(i64, Vec<ProjectConstraint>), String> {
    let mut active: BTreeMap<String, ProjectConstraint> = BTreeMap::new();
    let mut current = 0i64;
    for row in rows {
        let next = revision(row);
        let expected = current + 1;
        if next != expected {
            return Err(format!(
                "constraint revisions must be contiguous from 1 (expected {expected}, got {next})"
            ));
        }
        current = next;
        if let Some(project_id) = expected_project {
            let actual_project = row_project_id(row);
            if actual_project != project_id {
                return Err(format!(
                    "constraint revision {next} belongs to project {actual_project}, expected {project_id}"
                ));
            }
        }
        let id = constraint_id(row);
        let parse = || -> Result<ProjectConstraint, String> {
            let parsed: ProjectConstraint =
                serde_json::from_str(payload(row)).map_err(|error| {
                    format!("invalid constraint payload at revision {next}: {error}")
                })?;
            validate_shape(&parsed)?;
            if let Some(project_id) = expected_project
                && parsed.project_id != project_id
            {
                return Err(format!(
                    "constraint payload project {} at revision {next} does not match {project_id}",
                    parsed.project_id
                ));
            }
            Ok(parsed)
        };
        match action(row) {
            "confirm" => {
                let constraint = parse()?;
                if constraint.constraint_id != id {
                    return Err(format!(
                        "constraint payload id {} does not match revision id {id}",
                        constraint.constraint_id
                    ));
                }
                if active.contains_key(id) {
                    return Err(format!("constraint {id} is already active"));
                }
                active.insert(id.to_owned(), constraint);
            }
            "revoke" => {
                let raw: serde_json::Value =
                    serde_json::from_str(payload(row)).map_err(|error| {
                        format!("invalid revoke payload at revision {next}: {error}")
                    })?;
                if !raw.as_object().is_some_and(serde_json::Map::is_empty) {
                    return Err(format!(
                        "revoke payload at revision {next} must be an empty JSON object"
                    ));
                }
                if active.remove(id).is_none() {
                    return Err(format!("cannot revoke inactive constraint {id}"));
                }
            }
            "supersede" => {
                let previous = active
                    .remove(id)
                    .ok_or_else(|| format!("cannot supersede inactive constraint {id}"))?;
                let replacement = parse()?;
                if replacement.project_id != previous.project_id {
                    return Err(format!(
                        "supersede at revision {next} changed constraint project_id"
                    ));
                }
                if active.contains_key(&replacement.constraint_id) {
                    return Err(format!(
                        "superseded constraint {} is already active",
                        replacement.constraint_id
                    ));
                }
                active.insert(replacement.constraint_id.clone(), replacement);
            }
            other => return Err(format!("unknown constraint action {other}")),
        }
    }
    Ok((current, active.into_values().collect()))
}

fn object_types(model: &HydroModel) -> HashMap<String, Vec<ObjectType>> {
    let mut map: HashMap<String, Vec<ObjectType>> = HashMap::new();
    let mut push = |id: &str, kind: ObjectType| {
        map.entry(id.to_ascii_uppercase()).or_default().push(kind);
    };
    match model {
        HydroModel::Epanet(m) => {
            for item in &m.junctions {
                push(&item.id, ObjectType::Junction);
            }
            for item in &m.pipes {
                push(&item.id, ObjectType::Pipe);
            }
            for item in &m.pumps {
                push(&item.id, ObjectType::Pump);
            }
            for item in &m.valves {
                push(&item.id, ObjectType::Valve);
            }
        }
        HydroModel::Swmm(m) => {
            for item in &m.junctions {
                push(&item.id, ObjectType::Junction);
            }
            for item in &m.conduits {
                push(&item.id, ObjectType::Conduit);
            }
            for item in &m.pumps {
                push(&item.id, ObjectType::Pump);
            }
        }
    }
    map
}

fn is_link(kind: ObjectType) -> bool {
    matches!(
        kind,
        ObjectType::Pipe | ObjectType::Conduit | ObjectType::Pump | ObjectType::Valve
    )
}

fn diff_object_types(diff: &FieldDiff) -> Vec<ObjectType> {
    match diff.field.as_str() {
        "Demand" => vec![ObjectType::Junction],
        "Status" => vec![
            ObjectType::Pipe,
            ObjectType::Conduit,
            ObjectType::Pump,
            ObjectType::Valve,
        ],
        "Diameter" | "Geom1" | "Length" | "Roughness" | "MinorLoss" => {
            vec![ObjectType::Pipe, ObjectType::Conduit]
        }
        _ => Vec::new(),
    }
}

fn canonical_fields(diff: &FieldDiff) -> Vec<ConstraintField> {
    if diff.element_id.is_none() {
        return vec![ConstraintField::Option];
    }
    match diff.field.as_str() {
        "Diameter" | "Geom1" => vec![ConstraintField::Diameter],
        "Length" => vec![ConstraintField::Length],
        // SWMM Manning n is stored in the same INP roughness column.
        "Roughness" => vec![ConstraintField::Roughness, ConstraintField::ManningN],
        "MinorLoss" => vec![ConstraintField::MinorLoss],
        "Demand" => vec![ConstraintField::Demand],
        "Status" => vec![ConstraintField::Status],
        _ => Vec::new(),
    }
}

/// Verifies actual field differences from a compiled preview against every
/// active constraint that applies to the project, model version, scenario scope
/// and current time. Batch selectors cannot bypass this because every resolved
/// field difference is checked individually.
pub fn check_constraints(
    constraints: &[ProjectConstraint],
    project_base_doc_hash: &str,
    ancestry: &[String],
    now: i64,
    diffs: &[FieldDiff],
    model: &HydroModel,
) -> Result<(), String> {
    if constraints.is_empty() || diffs.is_empty() {
        return Ok(());
    }
    let types = object_types(model);
    for constraint in constraints {
        validate_shape(constraint)?;
        if constraint.model_version != project_base_doc_hash {
            continue;
        }
        if constraint.expires_at <= now {
            continue;
        }
        if !constraint
            .scenario_ids
            .iter()
            .any(|scoped| ancestry.iter().any(|id| id == scoped))
        {
            continue;
        }
        for diff in diffs {
            let fields = canonical_fields(diff);
            if !fields.iter().any(|field| constraint.fields.contains(field)) {
                continue;
            }
            let blocked = match diff.element_id.as_deref() {
                None => {
                    constraint.object_type == ObjectType::GlobalOption
                        && constraint
                            .object_ids
                            .iter()
                            .any(|id| id.eq_ignore_ascii_case(&diff.field))
                }
                Some(element_id) => {
                    if !constraint
                        .object_ids
                        .iter()
                        .any(|id| id.eq_ignore_ascii_case(element_id))
                    {
                        false
                    } else {
                        let actual = types
                            .get(&element_id.to_ascii_uppercase())
                            .map(Vec::as_slice)
                            .unwrap_or(&[]);
                        let allowed = diff_object_types(diff);
                        let matched: Vec<ObjectType> = actual
                            .iter()
                            .copied()
                            .filter(|kind| allowed.contains(kind))
                            .collect();
                        match constraint.object_type {
                            ObjectType::Link => matched.iter().any(|kind| is_link(*kind)),
                            ObjectType::GlobalOption => false,
                            expected => matched.contains(&expected),
                        }
                    }
                }
            };
            if blocked {
                let object = diff.element_id.as_deref().unwrap_or(diff.field.as_str());
                return Err(format!(
                    "constraint {} blocks field {} on {object}",
                    constraint.constraint_id, diff.field
                ));
            }
        }
    }
    Ok(())
}

/// Versioned binding record attaching a [`ProjectConstraint`] to a specific
/// scenario, model version, and persistent [`ObjectUid`] / engine ID target set.
///
/// Kept separate from [`ProjectConstraint`] so historical `ProjectConstraint`
/// JSON payloads remain 100% backward-compatible.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConstraintBinding {
    pub constraint_id: String,
    pub scenario_id: String,
    pub model_version: String,
    pub target_uids: Vec<ObjectUid>,
    pub target_engine_ids: Vec<String>,
    pub binding_state: BindingState,
    #[serde(default)]
    pub source_remap_id: Option<String>,
}

/// Alias kept for storage/API callers referencing the binding record name.
pub type ConstraintBindingRecord = ConstraintBinding;

/// Classification of a constraint violation returned by
/// [`check_constraints_with_bindings`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConstraintViolationKind {
    /// Active hard constraint matched a modified field in the patch diff.
    FieldBlocked,
    /// Hard constraint is in `PendingReview` and blocks all mutating/commit/optimize paths.
    UnresolvedPendingReview,
    /// Hard constraint target was deleted (`TargetMissing`); cannot be silently lifted.
    TargetMissingBlock,
    /// Hard constraint was invalidated (e.g. `IdReused`); cannot auto-inherit or be skipped.
    InvalidatedIdReuseBlock,
    /// Constraint exists for an older `model_version` after re-import without an `Active`/`Superseded` binding.
    UnboundAfterReimport,
}

/// Structured hard-block violation emitted by [`check_constraints_with_bindings`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConstraintViolation {
    pub constraint_id: String,
    pub kind: ConstraintViolationKind,
    pub binding_state: BindingState,
    pub blocking: bool,
    pub target_object: Option<String>,
    pub field: Option<String>,
    pub message: String,
}

/// Reference to a formal engineering standard citation evaluated against
/// re-import / repair invalidations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CitationRef {
    pub citation_id: String,
    pub standard: String,
    pub clause: String,
    #[serde(default)]
    pub scenario_id: Option<String>,
    #[serde(default)]
    pub target_uids: Vec<ObjectUid>,
    #[serde(default)]
    pub target_engine_ids: Vec<String>,
}

/// Result of checking whether a standard citation may enter a formal report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CitationValidityReport {
    pub citation_id: String,
    pub allowed_in_formal_report: bool,
    pub binding_state: BindingState,
    pub reason: String,
}

/// Builds per-scenario [`ConstraintBinding`] records for a re-imported or
/// repaired scenario from [`DependencyImpact`] items.
///
/// Any active constraint untouched by an impact keeps `Active` only when no
/// remap invalidated it; any impacted constraint carries the exact
/// `BindingState` (`PendingReview`, `TargetMissing`, `Invalidated`, or `Active`
/// for pure `Renamed`) and new target UID/engine-ID set.
#[must_use]
pub fn build_constraint_bindings_from_impacts(
    scenario_id: &str,
    model_version: &str,
    constraints: &[ProjectConstraint],
    impacts: &[DependencyImpact],
) -> Vec<ConstraintBinding> {
    build_constraint_bindings_with_effective(
        scenario_id,
        model_version,
        constraints,
        impacts,
        &[],
        &[],
    )
}

/// Builds per-scenario [`ConstraintBinding`] records from impacts while preserving
/// unchanged protected targets and any effective targets carried over from the
/// previous scenario's bindings (`P0-D`).
///
/// Multiple impacts belonging to the same constraint are merged completely:
/// every affected old target is removed and every replacement target (UID and
/// engine ID) is added, so an unchanged target never disappears when only one
/// of several protected objects changes, and a later impact never overwrites an
/// earlier one.
#[must_use]
pub fn build_constraint_bindings_with_effective(
    scenario_id: &str,
    model_version: &str,
    constraints: &[ProjectConstraint],
    impacts: &[DependencyImpact],
    base_bindings: &[ConstraintBinding],
    remaps: &[ObjectRemap],
) -> Vec<ConstraintBinding> {
    let mut bindings = Vec::new();
    for constraint in constraints {
        let base = base_bindings
            .iter()
            .find(|binding| binding.constraint_id == constraint.constraint_id);
        let matched: Vec<&DependencyImpact> = impacts
            .iter()
            .filter(|imp| {
                imp.kind == DependencyKind::HardConstraint
                    && imp.dependency_id == constraint.constraint_id
            })
            .collect();

        let mut chosen_state = base
            .map(|binding| binding.binding_state)
            .unwrap_or(BindingState::Active);
        let mut source_remap_id = base.and_then(|binding| binding.source_remap_id.clone());
        let mut target_engine_ids: Vec<String> = base
            .map(|binding| {
                if binding.target_engine_ids.is_empty() {
                    constraint.object_ids.clone()
                } else {
                    binding.target_engine_ids.clone()
                }
            })
            .unwrap_or_else(|| constraint.object_ids.clone());
        let mut target_uids: Vec<ObjectUid> = base
            .map(|binding| binding.target_uids.clone())
            .unwrap_or_default();

        // A superseded constraint stays superseded across consecutive re-imports;
        // never resurrect its original targets or lift its replacement silently.
        if chosen_state == BindingState::Superseded {
            bindings.push(ConstraintBinding {
                constraint_id: constraint.constraint_id.clone(),
                scenario_id: scenario_id.to_owned(),
                model_version: model_version.to_owned(),
                target_uids,
                target_engine_ids,
                binding_state: chosen_state,
                source_remap_id,
            });
            continue;
        }

        for imp in matched {
            target_engine_ids.retain(|existing| {
                !imp.affected_old_ids
                    .iter()
                    .any(|old| old.eq_ignore_ascii_case(existing))
            });
            if let Some(remap) = remaps.iter().find(|remap| remap.remap_id == imp.remap_id) {
                target_uids.retain(|uid| !remap.old_uids.contains(uid));
            }
            if state_severity(imp.binding_state) > state_severity(chosen_state) {
                chosen_state = imp.binding_state;
                source_remap_id = Some(imp.remap_id.as_str().to_owned());
            } else if source_remap_id.is_none() {
                source_remap_id = Some(imp.remap_id.as_str().to_owned());
            }
            for uid in &imp.affected_new_uids {
                if !target_uids.contains(uid) {
                    target_uids.push(uid.clone());
                }
            }
            for id in &imp.affected_new_ids {
                if !target_engine_ids
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(id))
                {
                    target_engine_ids.push(id.clone());
                }
            }
        }
        bindings.push(ConstraintBinding {
            constraint_id: constraint.constraint_id.clone(),
            scenario_id: scenario_id.to_owned(),
            model_version: model_version.to_owned(),
            target_uids,
            target_engine_ids,
            binding_state: chosen_state,
            source_remap_id,
        });
    }
    bindings
}

/// Applies an explicit management review decision to a [`ConstraintBinding`].
///
/// - `CarryForwardToNewTargets`: promotes to `Active` bound to explicit new
///   UIDs/engine IDs (requires non-empty new engine IDs).
/// - `CreateSupersededConstraint`: marks the old binding `Superseded` (the
///   replacement constraint must be confirmed via `project_constraint_revisions`).
/// - `MarkTargetMissingAndRequireAdminRevoke`: preserves `TargetMissing` so the
///   hard constraint stays blocked until an admin explicitly revokes it.
pub fn resolve_constraint_binding(
    binding: &ConstraintBinding,
    decision: DependencyDecision,
    replacement_uids: Vec<ObjectUid>,
    replacement_engine_ids: Vec<String>,
) -> Result<ConstraintBinding, String> {
    let mut updated = binding.clone();
    match decision {
        DependencyDecision::CarryForwardToNewTargets => {
            if replacement_engine_ids.is_empty() {
                return Err(format!(
                    "constraint {} cannot carry forward without explicit replacement target IDs",
                    binding.constraint_id
                ));
            }
            updated.target_uids = replacement_uids;
            updated.target_engine_ids = replacement_engine_ids;
            updated.binding_state = BindingState::Active;
            Ok(updated)
        }
        DependencyDecision::CreateSupersededConstraint => {
            updated.binding_state = BindingState::Superseded;
            Ok(updated)
        }
        DependencyDecision::MarkTargetMissingAndRequireAdminRevoke => {
            updated.binding_state = BindingState::TargetMissing;
            Ok(updated)
        }
        DependencyDecision::MarkCitationNeedsRecheck => Err(format!(
            "decision MarkCitationNeedsRecheck is only valid for standard citations, not hard constraint {}",
            binding.constraint_id
        )),
    }
}

/// Verifies hard constraints with versioned [`ConstraintBinding`] records and
/// re-import [`ObjectRemap`] lineage across preview, branch, optimize, and
/// commit paths.
///
/// Architectural guarantees (`0D2-P0-12`, `0D2-P0-13`, `0D2-P0-16`):
/// 1. Any constraint in `PendingReview`, `TargetMissing`, or `Invalidated` on
///    `scenario_id` (or inherited from `ancestry`) ALWAYS produces a blocking
///    [`ConstraintViolation`], even when `diffs` is empty or targets other objects.
/// 2. Deleting, splitting, merging, renaming, or replacing objects NEVER skips
///    an older `model_version` constraint when re-import remaps exist without an
///    explicit `Active` or `Superseded` binding.
/// 3. Same-name ID reuse (`RemapKind::IdReused`) NEVER silently inherits old
///    constraints and NEVER silently skips them — it blocks until explicitly
///    resolved by an administrator.
/// 4. Old scenarios whose `model_version` equals `constraint.model_version`
///    continue enforcing their original constraints undisturbed.
#[allow(clippy::too_many_arguments)]
pub fn check_constraints_with_bindings(
    constraints: &[ProjectConstraint],
    bindings: &[ConstraintBinding],
    remaps: &[ObjectRemap],
    scenario_id: &str,
    model_version: &str,
    ancestry: &[String],
    now: i64,
    diffs: &[FieldDiff],
    model: &HydroModel,
) -> Result<(), Vec<ConstraintViolation>> {
    if constraints.is_empty() {
        return Ok(());
    }

    let types = object_types(model);
    let mut violations = Vec::new();

    for constraint in constraints {
        if let Err(err) = validate_shape(constraint) {
            violations.push(ConstraintViolation {
                constraint_id: constraint.constraint_id.clone(),
                kind: ConstraintViolationKind::UnresolvedPendingReview,
                binding_state: BindingState::Invalidated,
                blocking: true,
                target_object: None,
                field: None,
                message: format!(
                    "constraint {} failed shape validation: {err}",
                    constraint.constraint_id
                ),
            });
            continue;
        }
        if constraint.expires_at <= now {
            continue;
        }
        let in_scope = constraint
            .scenario_ids
            .iter()
            .any(|scoped| scoped == scenario_id || ancestry.iter().any(|id| id == scoped));
        if !in_scope {
            continue;
        }

        let binding =
            resolve_effective_binding(bindings, &constraint.constraint_id, scenario_id, ancestry);
        let touching_remaps: Vec<&ObjectRemap> = remaps
            .iter()
            .filter(|remap| remap_touches_constraint(remap, constraint, binding))
            .collect();

        // Check explicit binding state first.
        if let Some(bound) = binding {
            match bound.binding_state {
                BindingState::PendingReview => {
                    violations.push(ConstraintViolation {
                        constraint_id: constraint.constraint_id.clone(),
                        kind: ConstraintViolationKind::UnresolvedPendingReview,
                        binding_state: BindingState::PendingReview,
                        blocking: true,
                        target_object: bound.target_engine_ids.first().cloned(),
                        field: None,
                        message: format!(
                            "硬约束 {} 处于 PendingReview 状态（来源映射 {:?}），须经管理权限工程师确认后方可放行",
                            constraint.constraint_id, bound.source_remap_id
                        ),
                    });
                    continue;
                }
                BindingState::TargetMissing => {
                    violations.push(ConstraintViolation {
                        constraint_id: constraint.constraint_id.clone(),
                        kind: ConstraintViolationKind::TargetMissingBlock,
                        binding_state: BindingState::TargetMissing,
                        blocking: true,
                        target_object: constraint.object_ids.first().cloned(),
                        field: None,
                        message: format!(
                            "硬约束 {} 目标已删除（TargetMissing）：严禁借删除对象绕过硬约束，须经管理权限工程师显式撤销或替代",
                            constraint.constraint_id
                        ),
                    });
                    continue;
                }
                BindingState::Invalidated => {
                    violations.push(ConstraintViolation {
                        constraint_id: constraint.constraint_id.clone(),
                        kind: ConstraintViolationKind::InvalidatedIdReuseBlock,
                        binding_state: BindingState::Invalidated,
                        blocking: true,
                        target_object: constraint.object_ids.first().cloned(),
                        field: None,
                        message: format!(
                            "硬约束 {} 已因对象重用或失效标记为 Invalidated：严禁自动继承或跳过，须人工复核确认",
                            constraint.constraint_id
                        ),
                    });
                    continue;
                }
                BindingState::Superseded => {
                    // Explicitly superseded by a management revision; the replacement constraint governs.
                    continue;
                }
                BindingState::Active => {
                    // Guard against stale Active binding if an unresolved IdReused/Deleted/Split/Merged
                    // remap hits this binding in the current model version.
                    if let Some(blocking_remap) = touching_remaps.iter().find(|r| {
                        r.kind != RemapKind::Unchanged
                            && r.kind != RemapKind::Renamed
                            && bound.model_version != model_version
                    }) {
                        violations.push(violation_from_remap(constraint, blocking_remap));
                        continue;
                    }
                    let effective_ids = if bound.target_engine_ids.is_empty() {
                        &constraint.object_ids
                    } else {
                        &bound.target_engine_ids
                    };
                    collect_diff_violations(
                        constraint,
                        effective_ids,
                        diffs,
                        &types,
                        &mut violations,
                    );
                    continue;
                }
            }
        }

        // No explicit binding record for this scenario.
        if constraint.model_version == model_version {
            // Even within the same version, if an explicit IdReused/Deleted/Split/Merged remap
            // exists for this object, block rather than silently inheriting/skipping.
            if let Some(blocking_remap) = touching_remaps.iter().find(|r| {
                matches!(
                    r.kind,
                    RemapKind::IdReused
                        | RemapKind::Deleted
                        | RemapKind::Split
                        | RemapKind::Merged
                        | RemapKind::Replaced
                        | RemapKind::Ambiguous
                )
            }) {
                violations.push(violation_from_remap(constraint, blocking_remap));
                continue;
            }
            // Legacy/historical scenario: enforce original constraint as before.
            collect_diff_violations(
                constraint,
                &constraint.object_ids,
                diffs,
                &types,
                &mut violations,
            );
        } else if !remaps.is_empty() {
            // Re-imported model_version changed and no Active/Superseded binding exists:
            // NEVER silently skip due to model_version mismatch!
            if let Some(blocking_remap) = touching_remaps
                .iter()
                .find(|r| r.kind != RemapKind::Unchanged)
            {
                violations.push(violation_from_remap(constraint, blocking_remap));
            } else {
                violations.push(ConstraintViolation {
                    constraint_id: constraint.constraint_id.clone(),
                    kind: ConstraintViolationKind::UnboundAfterReimport,
                    binding_state: BindingState::PendingReview,
                    blocking: true,
                    target_object: constraint.object_ids.first().cloned(),
                    field: None,
                    message: format!(
                        "硬约束 {} 属于旧模型版本 {}，在新版本 {} 下缺少 Active/Superseded 绑定，严禁因版本变化静默跳过",
                        constraint.constraint_id, constraint.model_version, model_version
                    ),
                });
            }
        }
    }

    if violations.is_empty() {
        Ok(())
    } else {
        violations.sort_by(|a, b| {
            a.constraint_id
                .cmp(&b.constraint_id)
                .then_with(|| a.message.cmp(&b.message))
        });
        Err(violations)
    }
}

/// Checks whether a standard citation is invalidated and therefore forbidden from
/// entering a new scenario's formal engineering report (`0D2-P0-14`).
#[must_use]
pub fn check_citation_validity(
    citation_ref: &CitationRef,
    invalidated_ids: &HashSet<String>,
) -> CitationValidityReport {
    if invalidated_ids.contains(&citation_ref.citation_id) {
        CitationValidityReport {
            citation_id: citation_ref.citation_id.clone(),
            allowed_in_formal_report: false,
            binding_state: BindingState::Invalidated,
            reason: format!(
                "规范引用 {}（{} {}）已失效，不得继续作为新工况正式引文；历史报告快照不受影响",
                citation_ref.citation_id, citation_ref.standard, citation_ref.clause
            ),
        }
    } else {
        CitationValidityReport {
            citation_id: citation_ref.citation_id.clone(),
            allowed_in_formal_report: true,
            binding_state: BindingState::Active,
            reason: format!(
                "规范引用 {}（{} {}）有效，可进入正式报告",
                citation_ref.citation_id, citation_ref.standard, citation_ref.clause
            ),
        }
    }
}

/// Evaluates whether a standard citation may enter a formal report given the
/// scenario's [`DependencyImpact`] review records.
#[must_use]
pub fn check_citation_validity_with_impacts(
    citation_ref: &CitationRef,
    impacts: &[DependencyImpact],
) -> CitationValidityReport {
    let matched: Vec<&DependencyImpact> = impacts
        .iter()
        .filter(|imp| {
            imp.kind == DependencyKind::StandardCitation
                && imp.dependency_id == citation_ref.citation_id
        })
        .collect();
    if matched.is_empty() {
        return check_citation_validity(citation_ref, &HashSet::new());
    }
    for imp in &matched {
        if matches!(
            imp.binding_state,
            BindingState::Invalidated | BindingState::TargetMissing
        ) || imp.reviewer_decision == Some(DependencyDecision::MarkCitationNeedsRecheck)
        {
            return CitationValidityReport {
                citation_id: citation_ref.citation_id.clone(),
                allowed_in_formal_report: false,
                binding_state: BindingState::Invalidated,
                reason: format!(
                    "规范引用 {}（{} {}）因 {:?} 已失效或标记待重检，不得作为新工况正式引文",
                    citation_ref.citation_id,
                    citation_ref.standard,
                    citation_ref.clause,
                    imp.remap_kind
                ),
            };
        }
    }
    for imp in &matched {
        if imp.binding_state == BindingState::PendingReview
            && imp.reviewer_decision != Some(DependencyDecision::CarryForwardToNewTargets)
        {
            return CitationValidityReport {
                citation_id: citation_ref.citation_id.clone(),
                allowed_in_formal_report: false,
                binding_state: BindingState::PendingReview,
                reason: format!(
                    "规范引用 {}（{} {}）处于 PendingReview，须人工复核确认后方可进入正式报告",
                    citation_ref.citation_id, citation_ref.standard, citation_ref.clause
                ),
            };
        }
    }
    CitationValidityReport {
        citation_id: citation_ref.citation_id.clone(),
        allowed_in_formal_report: true,
        binding_state: BindingState::Active,
        reason: format!(
            "规范引用 {}（{} {}）已完成人工复核，可进入新工况正式报告",
            citation_ref.citation_id, citation_ref.standard, citation_ref.clause
        ),
    }
}

fn state_severity(state: BindingState) -> u8 {
    match state {
        BindingState::Active | BindingState::Superseded => 0,
        BindingState::PendingReview => 1,
        BindingState::TargetMissing => 2,
        BindingState::Invalidated => 3,
    }
}

fn resolve_effective_binding<'a>(
    bindings: &'a [ConstraintBinding],
    constraint_id: &str,
    scenario_id: &str,
    ancestry: &[String],
) -> Option<&'a ConstraintBinding> {
    if let Some(exact) = bindings
        .iter()
        .find(|b| b.constraint_id == constraint_id && b.scenario_id == scenario_id)
    {
        return Some(exact);
    }
    for ancestor in ancestry {
        if let Some(found) = bindings
            .iter()
            .find(|b| b.constraint_id == constraint_id && b.scenario_id == *ancestor)
        {
            return Some(found);
        }
    }
    None
}

fn remap_touches_constraint(
    remap: &ObjectRemap,
    constraint: &ProjectConstraint,
    binding: Option<&ConstraintBinding>,
) -> bool {
    if let Some(bound) = binding
        && !bound.target_uids.is_empty()
        && bound
            .target_uids
            .iter()
            .any(|uid| remap.old_uids.contains(uid))
    {
        return true;
    }
    let ids = binding
        .filter(|b| !b.target_engine_ids.is_empty())
        .map(|b| &b.target_engine_ids)
        .unwrap_or(&constraint.object_ids);
    ids.iter().any(|id| {
        remap
            .old_engine_ids
            .iter()
            .any(|old| old.as_str().eq_ignore_ascii_case(id))
    })
}

fn violation_from_remap(
    constraint: &ProjectConstraint,
    remap: &ObjectRemap,
) -> ConstraintViolation {
    match remap.kind {
        RemapKind::Deleted => ConstraintViolation {
            constraint_id: constraint.constraint_id.clone(),
            kind: ConstraintViolationKind::TargetMissingBlock,
            binding_state: BindingState::TargetMissing,
            blocking: true,
            target_object: constraint.object_ids.first().cloned(),
            field: None,
            message: format!(
                "硬约束 {} 关联对象已删除（remap {}）：标记 TargetMissing 并阻断，严禁绕过",
                constraint.constraint_id, remap.remap_id
            ),
        },
        RemapKind::IdReused => ConstraintViolation {
            constraint_id: constraint.constraint_id.clone(),
            kind: ConstraintViolationKind::InvalidatedIdReuseBlock,
            binding_state: BindingState::Invalidated,
            blocking: true,
            target_object: constraint.object_ids.first().cloned(),
            field: None,
            message: format!(
                "硬约束 {} 命中同名 ID 重用（remap {}）：严禁自动继承或静默跳过，须人工确认",
                constraint.constraint_id, remap.remap_id
            ),
        },
        _ => ConstraintViolation {
            constraint_id: constraint.constraint_id.clone(),
            kind: ConstraintViolationKind::UnresolvedPendingReview,
            binding_state: BindingState::PendingReview,
            blocking: true,
            target_object: constraint.object_ids.first().cloned(),
            field: None,
            message: format!(
                "硬约束 {} 受对象 {:?} 变更影响（remap {}），进入 PendingReview 阻断状态",
                constraint.constraint_id, remap.kind, remap.remap_id
            ),
        },
    }
}

fn collect_diff_violations(
    constraint: &ProjectConstraint,
    effective_object_ids: &[String],
    diffs: &[FieldDiff],
    types: &HashMap<String, Vec<ObjectType>>,
    violations: &mut Vec<ConstraintViolation>,
) {
    for diff in diffs {
        let fields = canonical_fields(diff);
        if !fields.iter().any(|field| constraint.fields.contains(field)) {
            continue;
        }
        let blocked = match diff.element_id.as_deref() {
            None => {
                constraint.object_type == ObjectType::GlobalOption
                    && effective_object_ids
                        .iter()
                        .any(|id| id.eq_ignore_ascii_case(&diff.field))
            }
            Some(element_id) => {
                if !effective_object_ids
                    .iter()
                    .any(|id| id.eq_ignore_ascii_case(element_id))
                {
                    false
                } else {
                    let actual = types
                        .get(&element_id.to_ascii_uppercase())
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    let allowed = diff_object_types(diff);
                    let matched: Vec<ObjectType> = actual
                        .iter()
                        .copied()
                        .filter(|kind| allowed.contains(kind))
                        .collect();
                    match constraint.object_type {
                        ObjectType::Link => matched.iter().any(|kind| is_link(*kind)),
                        ObjectType::GlobalOption => false,
                        expected => matched.contains(&expected),
                    }
                }
            }
        };
        if blocked {
            let object = diff.element_id.as_deref().unwrap_or(diff.field.as_str());
            violations.push(ConstraintViolation {
                constraint_id: constraint.constraint_id.clone(),
                kind: ConstraintViolationKind::FieldBlocked,
                binding_state: BindingState::Active,
                blocking: true,
                target_object: Some(object.to_owned()),
                field: Some(diff.field.clone()),
                message: format!(
                    "constraint {} blocks field {} on {object}",
                    constraint.constraint_id, diff.field
                ),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn constraint(id: &str, fields: Vec<ConstraintField>) -> ProjectConstraint {
        ProjectConstraint {
            constraint_id: id.into(),
            project_id: "p1".into(),
            model_version: "a".repeat(64),
            scenario_ids: vec!["s1".into()],
            object_type: ObjectType::Pipe,
            object_ids: vec!["P1".into()],
            fields,
            expires_at: 100,
        }
    }

    #[test]
    fn shape_validation_rejects_empty_and_duplicate_scope() {
        let valid = constraint("c1", vec![ConstraintField::Diameter]);
        assert!(validate_shape(&valid).is_ok());
        let mut empty_fields = valid.clone();
        empty_fields.fields.clear();
        assert!(validate_shape(&empty_fields).is_err());
        let mut duplicate_ids = valid.clone();
        duplicate_ids.object_ids.push("p1".into());
        assert!(validate_shape(&duplicate_ids).is_err());
        let mut empty_scenarios = valid.clone();
        empty_scenarios.scenario_ids.clear();
        assert!(validate_shape(&empty_scenarios).is_err());
    }

    #[test]
    fn revision_replay_handles_confirm_revoke_and_supersede() {
        struct Row {
            revision: i64,
            action: &'static str,
            constraint_id: &'static str,
            payload: String,
        }
        let a = constraint("c1", vec![ConstraintField::Diameter]);
        let b = constraint("c2", vec![ConstraintField::Length]);
        let rows = vec![
            Row {
                revision: 1,
                action: "confirm",
                constraint_id: "c1",
                payload: serde_json::to_string(&a).unwrap(),
            },
            Row {
                revision: 2,
                action: "supersede",
                constraint_id: "c1",
                payload: serde_json::to_string(&b).unwrap(),
            },
            Row {
                revision: 3,
                action: "revoke",
                constraint_id: "c2",
                payload: "{}".into(),
            },
        ];
        let (revision, active) = replay_revisions(
            &rows,
            |r| r.revision,
            |r| r.action,
            |r| r.constraint_id,
            |r| &r.payload,
        )
        .unwrap();
        assert_eq!(revision, 3);
        assert!(active.is_empty());
        let mut broken = rows;
        broken.push(Row {
            revision: 4,
            action: "revoke",
            constraint_id: "missing",
            payload: "{}".into(),
        });
        assert!(
            replay_revisions(
                &broken,
                |r| r.revision,
                |r| r.action,
                |r| r.constraint_id,
                |r| &r.payload,
            )
            .is_err()
        );
        let malformed = vec![Row {
            revision: 1,
            action: "confirm",
            constraint_id: "c1",
            payload: "{broken".into(),
        }];
        assert!(
            replay_revisions(
                &malformed,
                |r| r.revision,
                |r| r.action,
                |r| r.constraint_id,
                |r| &r.payload,
            )
            .is_err()
        );
    }

    #[test]
    fn revision_replay_rejects_missing_entries_and_invalid_events() {
        struct Row {
            project_id: &'static str,
            revision: i64,
            action: &'static str,
            constraint_id: &'static str,
            payload: String,
        }
        let a = constraint("c1", vec![ConstraintField::Diameter]);
        let b = constraint("c2", vec![ConstraintField::Length]);
        let row = |project_id, revision, action, constraint_id, payload: String| Row {
            project_id,
            revision,
            action,
            constraint_id,
            payload,
        };
        let replay = |rows: &[Row]| {
            replay_revisions(
                rows,
                |r| r.revision,
                |r| r.action,
                |r| r.constraint_id,
                |r| &r.payload,
            )
        };
        let replay_scoped = |project_id: &str, rows: &[Row]| {
            replay_revisions_for_project(
                project_id,
                rows,
                |r| r.revision,
                |r| r.project_id,
                |r| r.action,
                |r| r.constraint_id,
                |r| &r.payload,
            )
        };

        let missing_first = vec![row(
            "p1",
            2,
            "confirm",
            "c1",
            serde_json::to_string(&a).unwrap(),
        )];
        assert!(replay(&missing_first).is_err());
        assert!(replay_scoped("p1", &missing_first).is_err());

        let gap = vec![
            row("p1", 1, "confirm", "c1", serde_json::to_string(&a).unwrap()),
            row("p1", 3, "confirm", "c2", serde_json::to_string(&b).unwrap()),
        ];
        assert!(replay(&gap).is_err());
        assert!(replay_scoped("p1", &gap).is_err());

        let duplicate = vec![
            row("p1", 1, "confirm", "c1", serde_json::to_string(&a).unwrap()),
            row("p1", 1, "confirm", "c2", serde_json::to_string(&b).unwrap()),
        ];
        assert!(replay(&duplicate).is_err());

        let wrong_row_project = vec![row(
            "p2",
            1,
            "confirm",
            "c1",
            serde_json::to_string(&a).unwrap(),
        )];
        assert!(replay(&wrong_row_project).is_ok());
        assert!(replay_scoped("p1", &wrong_row_project).is_err());

        let mut foreign = a.clone();
        foreign.project_id = "p2".into();
        let wrong_payload_project = vec![row(
            "p1",
            1,
            "confirm",
            "c1",
            serde_json::to_string(&foreign).unwrap(),
        )];
        assert!(replay(&wrong_payload_project).is_ok());
        assert!(replay_scoped("p1", &wrong_payload_project).is_err());

        let valid_confirm = row("p1", 1, "confirm", "c1", serde_json::to_string(&a).unwrap());
        let bad_revoke_payload = vec![
            row("p1", 1, "confirm", "c1", serde_json::to_string(&a).unwrap()),
            row("p1", 2, "revoke", "c1", r#"{"unexpected":true}"#.into()),
        ];
        assert!(replay(&bad_revoke_payload).is_err());
        assert!(replay_scoped("p1", &bad_revoke_payload).is_err());

        let bad_revoke_json = vec![
            row("p1", 1, "confirm", "c1", serde_json::to_string(&a).unwrap()),
            row("p1", 2, "revoke", "c1", "{broken".into()),
        ];
        assert!(replay(&bad_revoke_json).is_err());

        let wrong_supersede_project = vec![
            valid_confirm,
            row(
                "p1",
                2,
                "supersede",
                "c1",
                serde_json::to_string(&foreign).unwrap(),
            ),
        ];
        assert!(replay(&wrong_supersede_project).is_err());
        assert!(replay_scoped("p1", &wrong_supersede_project).is_err());
    }

    #[test]
    fn check_constraints_matches_option_and_status_fields() {
        use hydro_domain::inp::InpDocument;
        use hydro_domain::patch::FieldDiff;
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/0a2/low.inp"
        ))
        .unwrap();
        let doc = InpDocument::parse(&text).unwrap();
        let model = HydroModel::from_document(&doc).unwrap();
        let mut option = constraint("c-opt", vec![ConstraintField::Option]);
        option.object_type = ObjectType::GlobalOption;
        option.object_ids = vec!["HEADLOSS".into()];
        let option_diff = FieldDiff {
            element_id: None,
            line: 1,
            column: 1,
            field: "HEADLOSS".into(),
            old_raw: "\"H-W\"".into(),
            new_raw: "\"D-W\"".into(),
        };
        assert!(
            check_constraints(
                &[option],
                &"a".repeat(64),
                &["s1".into()],
                50,
                &[option_diff],
                &model,
            )
            .is_err()
        );
        let mut status = constraint("c-status", vec![ConstraintField::Status]);
        status.object_type = ObjectType::Link;
        status.object_ids = vec!["P".into()];
        let status_diff = FieldDiff {
            element_id: Some("P".into()),
            line: 5,
            column: 7,
            field: "Status".into(),
            old_raw: "Open".into(),
            new_raw: "Closed".into(),
        };
        assert!(
            check_constraints(
                &[status],
                &"a".repeat(64),
                &["s1".into()],
                50,
                &[status_diff],
                &model,
            )
            .is_err()
        );
    }
}
