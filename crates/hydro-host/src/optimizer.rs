//! Deterministic batch parameter optimization, Pareto front selection and
//! shared project hard-constraint screening.
//!
//! Candidate generation, screening and ranking are pure and deterministic:
//! no randomness, no unordered map iteration and stable tie-breaking by
//! `candidate_id`. Actual solver execution happens in isolated sandboxes by
//! the application service; this module never writes to the scenario tree.

use crate::constraints::{self, ProjectConstraint};
use crate::protocol::PdaConfig;
use hydro_domain::evaluation::{ModelCapabilities, RuleOutcome};
use hydro_domain::facts::Evaluation;
use hydro_domain::model::HydroModel;
use hydro_domain::patch::{ElementSelector, FieldDiff, PatchOperation, PatchPlan};
use hydro_domain::rules::{ComparisonOperator, RuleOutcomeStatus};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Default diameter upgrade steps when the caller does not supply any.
pub const DEFAULT_DIAMETER_STEPS: [u8; 2] = [1, 2];
/// Hard deterministic safety cap on generated/evaluated candidates so pairwise
/// combinations cannot explode without bound.
pub const MAX_OPTIMIZATION_CANDIDATES: usize = 4096;
/// Stable floating-point comparison tolerance for Pareto dominance.
pub const PARETO_EPSILON: f64 = 1e-9;

/// Deterministic generation and execution limits for one optimization run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OptimizationBudget {
    pub max_candidates: usize,
    #[serde(default)]
    pub max_cost_delta_cny: Option<f64>,
    #[serde(default)]
    pub max_output_bytes: Option<u64>,
}

/// Strongly typed request for deterministic batch parameter optimization.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OptimizationRequest {
    #[serde(default)]
    pub base_scenario_id: String,
    #[serde(default)]
    pub candidate_link_ids: Vec<String>,
    #[serde(default)]
    pub diameter_steps: Vec<u8>,
    #[serde(default)]
    pub pipe_series: Option<String>,
    #[serde(default)]
    pub include_pairwise: bool,
    pub budget: OptimizationBudget,
    #[serde(default)]
    pub capabilities: Option<ModelCapabilities>,
    #[serde(default)]
    pub pda: Option<PdaConfig>,
    #[serde(default)]
    pub force_rerun: bool,
}

/// Compact summary of one evaluated rule outcome.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuleOutcomeSummary {
    pub rule_id: String,
    pub status: RuleOutcomeStatus,
    pub observed_value: Option<f64>,
    pub threshold: f64,
    pub unit: String,
    pub element_id: Option<String>,
}

/// One candidate that passed hard-constraint and cost screening and was solved
/// in an isolated sandbox.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CandidateEvaluation {
    pub candidate_id: String,
    pub name: String,
    pub plan: PatchPlan,
    pub patch_hash: String,
    pub delta_cost_cny: f64,
    pub total_cost_cny: f64,
    pub violation_count: usize,
    pub hydraulic_penalty: f64,
    pub min_pressure_pa: Option<f64>,
    pub max_relative_depth: Option<f64>,
    pub evaluation: Evaluation,
    pub rule_outcomes_summary: Vec<RuleOutcomeSummary>,
    pub is_pareto_optimal: bool,
    pub dominated_by: Vec<String>,
}

/// One candidate rejected before solving.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RejectedCandidate {
    pub candidate_id: String,
    pub plan: PatchPlan,
    /// One of `hard_constraint`, `cost_budget_exceeded`, `invalid_patch`,
    /// `execution_failed` or `quota_exceeded`.
    pub reason: String,
    pub detail: String,
    pub violated_constraint_ids: Vec<String>,
}

/// Complete deterministic optimization outcome. Candidates are only draft
/// recommendations; persisting one still requires preview -> approval -> commit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OptimizationResult {
    pub project_id: String,
    pub base_scenario_id: String,
    pub model_version: String,
    pub constraint_revision: i64,
    pub evaluated: Vec<CandidateEvaluation>,
    pub pareto_front: Vec<CandidateEvaluation>,
    pub rejected: Vec<RejectedCandidate>,
    pub runs_executed: usize,
    pub deterministic_fingerprint: String,
}

/// One generated candidate plan before screening.
#[derive(Debug, Clone, PartialEq)]
pub struct GeneratedCandidate {
    pub candidate_id: String,
    pub name: String,
    pub plan: PatchPlan,
}

/// Returns the model's pipe/conduit IDs in stable lexicographic order when the
/// caller did not specify candidate links.
pub fn resolve_candidate_links(model: &HydroModel, requested: &[String]) -> Vec<String> {
    if !requested.is_empty() {
        let mut ids: Vec<String> = requested.to_vec();
        ids.sort();
        ids.dedup();
        return ids;
    }
    let mut ids: Vec<String> = match model {
        HydroModel::Epanet(m) => m.pipes.iter().map(|pipe| pipe.id.clone()).collect(),
        HydroModel::Swmm(m) => m
            .conduits
            .iter()
            .map(|conduit| conduit.id.clone())
            .collect(),
    };
    ids.sort();
    ids.dedup();
    ids
}

fn normalized_steps(steps: &[u8]) -> Vec<u8> {
    let source: Vec<u8> = if steps.is_empty() {
        DEFAULT_DIAMETER_STEPS.to_vec()
    } else {
        steps.to_vec()
    };
    let mut seen = BTreeSet::new();
    source
        .into_iter()
        .filter(|step| seen.insert(*step))
        .collect()
}

fn upgrade_operation(link_id: &str, series: &str, step: u8) -> PatchOperation {
    PatchOperation::UpgradeDiameter {
        selector: ElementSelector::ByIds(vec![link_id.to_owned()]),
        series: series.to_owned(),
        step: i32::from(step),
        use_inner_diameter: false,
        update_roughness: false,
    }
}

/// Deterministically generates single-link upgrades and optional two-link
/// combinations in lexicographic order, truncated to `max_candidates` and the
/// hard safety cap.
pub fn generate_candidates(
    model: &HydroModel,
    candidate_link_ids: &[String],
    diameter_steps: &[u8],
    pipe_series: &str,
    include_pairwise: bool,
    max_candidates: usize,
) -> Vec<GeneratedCandidate> {
    let limit = max_candidates.min(MAX_OPTIMIZATION_CANDIDATES);
    if limit == 0 {
        return Vec::new();
    }
    let steps = normalized_steps(diameter_steps);
    let mut links = resolve_candidate_links(model, candidate_link_ids);
    links.truncate(limit);
    let mut out = Vec::new();
    for link in &links {
        for &step in &steps {
            if out.len() >= limit {
                return out;
            }
            out.push(GeneratedCandidate {
                candidate_id: format!("single-{link}-step{step}"),
                name: format!("升档 {link} 步长 {step}"),
                plan: PatchPlan {
                    operations: vec![upgrade_operation(link, pipe_series, step)],
                },
            });
        }
    }
    if include_pairwise {
        for left in 0..links.len() {
            for right in (left + 1)..links.len() {
                for &left_step in &steps {
                    for &right_step in &steps {
                        if out.len() >= limit {
                            return out;
                        }
                        out.push(GeneratedCandidate {
                            candidate_id: format!(
                                "pair-{}-{}-step{left_step}-{right_step}",
                                links[left], links[right]
                            ),
                            name: format!(
                                "升档 {} 步长 {left_step} + {} 步长 {right_step}",
                                links[left], links[right]
                            ),
                            plan: PatchPlan {
                                operations: vec![
                                    upgrade_operation(&links[left], pipe_series, left_step),
                                    upgrade_operation(&links[right], pipe_series, right_step),
                                ],
                            },
                        });
                    }
                }
            }
        }
    }
    out
}

/// Checks every frozen active constraint against the compiled field diffs and
/// target model, honoring versioned re-import [`constraints::ConstraintBinding`] records
/// so remapped/split targets (`P1A`/`P1B`) and unresolved bindings cannot be bypassed (`P0-D`).
#[allow(clippy::too_many_arguments)]
pub fn violated_constraints_with_bindings(
    constraints: &[ProjectConstraint],
    bindings: &[constraints::ConstraintBinding],
    remaps: &[hydro_domain::hydrograph::ObjectRemap],
    scenario_id: &str,
    project_model_version: &str,
    scenario_model_version: &str,
    ancestry: &[String],
    now: i64,
    diffs: &[FieldDiff],
    target_model: &HydroModel,
) -> Vec<(String, String)> {
    let mut violations = Vec::new();
    if !bindings.is_empty() || !remaps.is_empty() {
        if let Err(binding_violations) = constraints::check_constraints_with_bindings(
            constraints,
            bindings,
            remaps,
            scenario_id,
            scenario_model_version,
            ancestry,
            now,
            diffs,
            target_model,
        ) {
            for v in binding_violations {
                violations.push((v.constraint_id, v.message));
            }
        }
        let bound_ids: std::collections::BTreeSet<&str> =
            bindings.iter().map(|b| b.constraint_id.as_str()).collect();
        let unbound: Vec<ProjectConstraint> = constraints
            .iter()
            .filter(|c| !bound_ids.contains(c.constraint_id.as_str()))
            .cloned()
            .collect();
        if !unbound.is_empty() {
            violations.extend(violated_constraints(
                &unbound,
                project_model_version,
                ancestry,
                now,
                diffs,
                target_model,
            ));
        }
    } else {
        violations = violated_constraints(
            constraints,
            project_model_version,
            ancestry,
            now,
            diffs,
            target_model,
        );
    }
    violations.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    violations.dedup();
    violations
}

/// Checks every frozen active constraint against the compiled field diffs and
/// target model. Returns `(constraint_id, message)` pairs sorted by constraint
/// id, so every violating constraint is reported deterministically.
pub fn violated_constraints(
    constraints: &[ProjectConstraint],
    project_model_version: &str,
    ancestry: &[String],
    now: i64,
    diffs: &[FieldDiff],
    target_model: &HydroModel,
) -> Vec<(String, String)> {
    let mut violations = Vec::new();
    for constraint in constraints {
        if let Err(message) = constraints::check_constraints(
            std::slice::from_ref(constraint),
            project_model_version,
            ancestry,
            now,
            diffs,
            target_model,
        ) {
            violations.push((constraint.constraint_id.clone(), message));
        }
    }
    violations.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    violations.dedup();
    violations
}

/// Counts rule outcomes in the violation state.
pub fn violation_count(outcomes: &[RuleOutcome]) -> usize {
    outcomes
        .iter()
        .filter(|outcome| outcome.status == RuleOutcomeStatus::Violation)
        .count()
}

fn normalized_exceedance(outcome: &RuleOutcome, observed: f64) -> f64 {
    let threshold = outcome.threshold;
    if !threshold.is_finite() {
        return 0.0;
    }
    let scale = threshold.abs().max(1.0);
    let Some(operator) = outcome.operator else {
        return 0.0;
    };
    let raw = match operator {
        ComparisonOperator::Lte | ComparisonOperator::Lt => observed - threshold,
        ComparisonOperator::Gte | ComparisonOperator::Gt => threshold - observed,
        ComparisonOperator::Between => {
            let upper = outcome.threshold_max.unwrap_or(threshold);
            if !upper.is_finite() || upper < threshold {
                return 0.0;
            }
            if observed < threshold {
                threshold - observed
            } else if observed > upper {
                observed - upper
            } else {
                0.0
            }
        }
    };
    if raw.is_finite() && raw > 0.0 {
        raw / scale
    } else {
        0.0
    }
}

/// Continuous hydraulic penalty: sum of normalized threshold exceedances.
/// Zero means every evaluated rule is within its threshold; larger values mean
/// a more severe hydraulic shortfall.
pub fn hydraulic_penalty(outcomes: &[RuleOutcome]) -> f64 {
    let mut total = 0.0;
    for outcome in outcomes {
        let Some(observed) = outcome.observed_value.filter(|value| value.is_finite()) else {
            continue;
        };
        total += normalized_exceedance(outcome, observed);
    }
    if total.is_finite() { total } else { 0.0 }
}

/// Compact deterministic rule outcome list for API responses.
pub fn summarize_rule_outcomes(outcomes: &[RuleOutcome]) -> Vec<RuleOutcomeSummary> {
    outcomes
        .iter()
        .map(|outcome| RuleOutcomeSummary {
            rule_id: outcome.rule_id.clone(),
            status: outcome.status,
            observed_value: outcome.observed_value,
            threshold: outcome.threshold,
            unit: outcome.unit.clone(),
            element_id: outcome.element_id.clone(),
        })
        .collect()
}

fn objective_values(candidate: &CandidateEvaluation) -> [f64; 3] {
    [
        candidate.violation_count as f64,
        candidate.hydraulic_penalty,
        candidate.delta_cost_cny,
    ]
}

/// True when `left` is no worse in all three minimized objectives and strictly
/// better in at least one beyond the stable tolerance.
pub fn dominates(left: &CandidateEvaluation, right: &CandidateEvaluation) -> bool {
    let left_values = objective_values(left);
    let right_values = objective_values(right);
    if !left_values.iter().all(|value| value.is_finite())
        || !right_values.iter().all(|value| value.is_finite())
    {
        return false;
    }
    let mut strictly_better = false;
    for (a, b) in left_values.into_iter().zip(right_values) {
        if a > b + PARETO_EPSILON {
            return false;
        }
        if a + PARETO_EPSILON < b {
            strictly_better = true;
        }
    }
    strictly_better
}

/// Computes non-dominated candidates, populates `is_pareto_optimal` and
/// `dominated_by`, and returns the Pareto front sorted by
/// `(violation_count, delta_cost_cny, hydraulic_penalty, candidate_id)`.
pub fn compute_pareto_front(evaluated: &mut [CandidateEvaluation]) -> Vec<CandidateEvaluation> {
    let count = evaluated.len();
    let mut dominators: Vec<Vec<String>> = vec![Vec::new(); count];
    for i in 0..count {
        for j in 0..count {
            if i != j && dominates(&evaluated[j], &evaluated[i]) {
                dominators[i].push(evaluated[j].candidate_id.clone());
            }
        }
    }
    for (index, candidate) in evaluated.iter_mut().enumerate() {
        let mut list = std::mem::take(&mut dominators[index]);
        list.sort();
        list.dedup();
        candidate.is_pareto_optimal = list.is_empty();
        candidate.dominated_by = list;
    }
    let mut front: Vec<CandidateEvaluation> = evaluated
        .iter()
        .filter(|candidate| candidate.is_pareto_optimal)
        .cloned()
        .collect();
    front.sort_by(|a, b| {
        a.violation_count
            .cmp(&b.violation_count)
            .then_with(|| a.delta_cost_cny.total_cmp(&b.delta_cost_cny))
            .then_with(|| a.hydraulic_penalty.total_cmp(&b.hydraulic_penalty))
            .then_with(|| a.candidate_id.cmp(&b.candidate_id))
    });
    front
}

/// Stable content fingerprint over every deterministic result field except the
/// fingerprint itself.
pub fn compute_deterministic_fingerprint(
    result: &OptimizationResult,
) -> serde_json::Result<String> {
    let payload = serde_json::json!({
        "project_id": &result.project_id,
        "base_scenario_id": &result.base_scenario_id,
        "model_version": &result.model_version,
        "constraint_revision": result.constraint_revision,
        "evaluated": &result.evaluated,
        "pareto_front": &result.pareto_front,
        "rejected": &result.rejected,
        "runs_executed": result.runs_executed,
    });
    let bytes = serde_json::to_vec(&payload)?;
    Ok(format!("blake3:{}", blake3::hash(&bytes).to_hex()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hydro_domain::facts::{
        DataSufficiency, EngineeringCompliance, Evaluation, ExecutionStatus, NumericalHealth,
    };
    use hydro_domain::inp::InpDocument;
    use hydro_domain::model::HydroModel;

    fn candidate(id: &str, violations: usize, penalty: f64, cost: f64) -> CandidateEvaluation {
        CandidateEvaluation {
            candidate_id: id.into(),
            name: id.into(),
            plan: PatchPlan {
                operations: vec![upgrade_operation("P", "K9", 1)],
            },
            patch_hash: format!("hash-{id}"),
            delta_cost_cny: cost,
            total_cost_cny: cost + 1000.0,
            violation_count: violations,
            hydraulic_penalty: penalty,
            min_pressure_pa: Some(150000.0),
            max_relative_depth: None,
            evaluation: Evaluation {
                execution: ExecutionStatus::Success,
                numerical: NumericalHealth::Pass,
                compliance: if violations == 0 {
                    EngineeringCompliance::Compliant
                } else {
                    EngineeringCompliance::Violation
                },
                data: DataSufficiency::Unverified,
            },
            rule_outcomes_summary: Vec::new(),
            is_pareto_optimal: false,
            dominated_by: Vec::new(),
        }
    }

    #[test]
    fn pareto_marks_dominated_and_keeps_tradeoff_front_sorted() {
        let mut evaluated = vec![
            candidate("c-expensive-feasible", 0, 0.0, 300.0),
            candidate("b-cheap-violating", 1, 0.8, 100.0),
            candidate("a-cheap-feasible", 0, 0.0, 200.0),
        ];
        let front = compute_pareto_front(&mut evaluated);
        let ids: Vec<&str> = front.iter().map(|c| c.candidate_id.as_str()).collect();
        assert_eq!(ids, vec!["a-cheap-feasible", "b-cheap-violating"]);
        let dominated = evaluated
            .iter()
            .find(|c| c.candidate_id == "c-expensive-feasible")
            .unwrap();
        assert!(!dominated.is_pareto_optimal);
        assert_eq!(dominated.dominated_by, vec!["a-cheap-feasible"]);
        let violating = evaluated
            .iter()
            .find(|c| c.candidate_id == "b-cheap-violating")
            .unwrap();
        assert!(violating.is_pareto_optimal);
        assert!(violating.dominated_by.is_empty());
    }

    #[test]
    fn pareto_equal_objectives_and_tolerance_boundary_are_non_dominating() {
        let mut evaluated = vec![
            candidate("b", 0, 0.0, 100.0),
            candidate("a", 0, 0.0, 100.0),
            candidate("c", 0, 5e-10, 100.0),
        ];
        let front = compute_pareto_front(&mut evaluated);
        let ids: Vec<&str> = front.iter().map(|c| c.candidate_id.as_str()).collect();
        assert_eq!(ids, vec!["a", "b", "c"]);
        assert!(evaluated.iter().all(|c| c.is_pareto_optimal));
        assert!(evaluated.iter().all(|c| c.dominated_by.is_empty()));

        let mut evaluated = vec![
            candidate("strict", 0, 0.0, 100.0),
            candidate("worse", 0, 1e-6, 100.0),
        ];
        let front = compute_pareto_front(&mut evaluated);
        assert_eq!(front.len(), 1);
        assert_eq!(front[0].candidate_id, "strict");
        let worse = evaluated
            .iter()
            .find(|c| c.candidate_id == "worse")
            .unwrap();
        assert_eq!(worse.dominated_by, vec!["strict"]);
    }

    #[test]
    fn pareto_front_breaks_ties_deterministically_by_candidate_id() {
        let mut evaluated = vec![
            candidate("z", 0, 0.0, 100.0),
            candidate("a", 0, 0.0, 100.0),
            candidate("m", 0, 0.0, 100.0),
        ];
        let first = compute_pareto_front(&mut evaluated);
        let first_ids: Vec<&str> = first.iter().map(|c| c.candidate_id.as_str()).collect();
        assert_eq!(first_ids, vec!["a", "m", "z"]);

        let mut evaluated_reversed = vec![
            candidate("m", 0, 0.0, 100.0),
            candidate("z", 0, 0.0, 100.0),
            candidate("a", 0, 0.0, 100.0),
        ];
        let second = compute_pareto_front(&mut evaluated_reversed);
        let second_ids: Vec<&str> = second.iter().map(|c| c.candidate_id.as_str()).collect();
        assert_eq!(first_ids, second_ids);
    }

    #[test]
    fn fingerprint_is_stable_for_identical_results() {
        let mut evaluated = vec![candidate("a", 0, 0.0, 100.0), candidate("b", 1, 0.5, 50.0)];
        let front = compute_pareto_front(&mut evaluated);
        let mut result = OptimizationResult {
            project_id: "p1".into(),
            base_scenario_id: "s1".into(),
            model_version: "hash".into(),
            constraint_revision: 2,
            evaluated: evaluated.clone(),
            pareto_front: front.clone(),
            rejected: vec![RejectedCandidate {
                candidate_id: "r".into(),
                plan: PatchPlan {
                    operations: vec![upgrade_operation("P", "K9", 2)],
                },
                reason: "hard_constraint".into(),
                detail: "blocked".into(),
                violated_constraint_ids: vec!["c1".into()],
            }],
            runs_executed: 2,
            deterministic_fingerprint: String::new(),
        };
        let first = compute_deterministic_fingerprint(&result).unwrap();
        result.deterministic_fingerprint = first.clone();
        let second = compute_deterministic_fingerprint(&result).unwrap();
        assert_eq!(first, second);
        result.runs_executed = 3;
        let changed = compute_deterministic_fingerprint(&result).unwrap();
        assert_ne!(first, changed);
    }

    #[test]
    fn candidate_generation_is_lexicographic_and_respects_budget() {
        let text = "[JUNCTIONS]\n J 0 10\n[RESERVOIRS]\n R 20\n[PIPES]\n B R J 1000 80 100\n A R J 1000 80 100\n[OPTIONS]\n UNITS LPS\n[TIMES]\n DURATION 0\n[END]\n";
        let doc = InpDocument::parse(text).unwrap();
        let model = HydroModel::from_document(&doc).unwrap();
        let all = generate_candidates(&model, &[], &[], "K9", true, 100);
        let ids: Vec<&str> = all.iter().map(|c| c.candidate_id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "single-A-step1",
                "single-A-step2",
                "single-B-step1",
                "single-B-step2",
                "pair-A-B-step1-1",
                "pair-A-B-step1-2",
                "pair-A-B-step2-1",
                "pair-A-B-step2-2",
            ]
        );
        let truncated = generate_candidates(&model, &[], &[], "K9", true, 3);
        assert_eq!(truncated.len(), 3);
        assert_eq!(truncated[2].candidate_id, "single-B-step1");
        assert_eq!(
            generate_candidates(&model, &[], &[], "K9", false, 0).len(),
            0
        );
    }

    #[test]
    fn hydraulic_penalty_sums_normalized_exceedance() {
        let outcome = |rule_id: &str,
                       operator: ComparisonOperator,
                       observed: f64,
                       threshold: f64,
                       status: RuleOutcomeStatus| RuleOutcome {
            basis: None,
            diameter_mm: None,
            depth_coverage: None,
            rule_id: rule_id.into(),
            name: rule_id.into(),
            standard: "test".into(),
            clause: "test".into(),
            severity: hydro_domain::rules::RuleSeverity::Mandatory,
            status,
            operator: Some(operator),
            observed_value: Some(observed),
            threshold,
            threshold_max: None,
            unit: "ratio".into(),
            element_id: None,
            time_seconds: None,
            source: None,
            requires_human_review: false,
            reason: String::new(),
        };
        let outcomes = vec![
            outcome(
                "pressure",
                ComparisonOperator::Gte,
                70000.0,
                140000.0,
                RuleOutcomeStatus::Violation,
            ),
            outcome(
                "depth",
                ComparisonOperator::Lte,
                0.6,
                0.55,
                RuleOutcomeStatus::Violation,
            ),
            outcome(
                "velocity",
                ComparisonOperator::Lte,
                1.0,
                2.5,
                RuleOutcomeStatus::Compliant,
            ),
        ];
        assert_eq!(violation_count(&outcomes), 2);
        let penalty = hydraulic_penalty(&outcomes);
        let expected = 0.5 + (0.05 / 1.0);
        assert!(
            (penalty - expected).abs() < 1e-12,
            "{penalty} != {expected}"
        );
        assert_eq!(hydraulic_penalty(&outcomes[2..]), 0.0);
    }
}
