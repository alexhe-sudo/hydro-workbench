//! Project operators have no access to the workspace control plane. All
//! transports share the same reservations, frozen previews and worker flags.
use super::*;
use crate::application::{
    PatchPreviewWithCost, ProjectMemoryProposalRequest, ProjectMemoryReviewRequest,
    ReportExportOptions, RunOptions,
};
use crate::constraints::{ConstraintField, ObjectType, ProjectConstraint};
use crate::knowledge::StandardsSearchRequest;
use crate::optimizer::OptimizationRequest;
use crate::storage::ScenarioRecord;
use hydro_domain::{
    catalog::PipeCatalog,
    cost::{CostCompleteness, PriceBook},
    patch::PatchPlan,
    rules::RuleSet,
};
use serde_json::{Value, json};
use std::time::Instant;

mod mcp;
type Api<T> = Result<T, StatusCode>;
const BUSY: StatusCode = StatusCode::TOO_MANY_REQUESTS;
const INTERNAL: StatusCode = StatusCode::INTERNAL_SERVER_ERROR;
const INVALID: StatusCode = StatusCode::UNPROCESSABLE_ENTITY;
const TTL: Duration = Duration::from_secs(3600);
const REVIEW_TTL: Duration = Duration::from_secs(900);

#[derive(Deserialize, Serialize, Clone, Copy)]
#[serde(deny_unknown_fields)]
struct Policy {
    max_runs: u32,
    max_output_bytes: u64,
    max_cost_delta: f64,
}

struct Operator {
    token: String,
    expires: Instant,
    policy: Policy,
    remaining: u32,
    proposals: HashMap<String, Proposal>,
    report: Option<(String, axum::body::Bytes)>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Draft {
    name: String,
    plan: PatchPlan,
}

struct Proposal {
    draft_id: i64,
    scenario_id: String,
    draft: Draft,
    frozen: PatchPreviewWithCost,
    expires: Instant,
    approved: bool,
}
impl Proposal {
    fn check(&self, policy: Policy) -> Api<()> {
        if self.expires <= Instant::now() {
            return Err(StatusCode::GONE);
        }
        Self::check_cost(&self.frozen, policy)
    }
    fn check_cost(frozen: &PatchPreviewWithCost, policy: Policy) -> Api<()> {
        let c = &frozen.cost_comparison;
        if c.base_completeness != CostCompleteness::Complete
            || c.target_completeness != CostCompleteness::Complete
            || !c.delta_cost_cny.is_finite()
            || c.delta_cost_cny.abs() > policy.max_cost_delta
        {
            return Err(StatusCode::FORBIDDEN);
        }
        Ok(())
    }
    fn view(&self, handle: &str) -> Value {
        let mut preview = self.frozen.preview.clone();
        preview.preview_token = None;
        json!({"handle":handle,"draft_id":self.draft_id,"scenario_id":self.scenario_id,"name":self.draft.name,
            "plan":self.draft.plan,"preview":preview,
            "cost_comparison":self.frozen.cost_comparison,"approved":self.approved,
            "constraint_revision":self.frozen.constraint_revision,
            "model_version":self.frozen.model_version,
            "expires_in_seconds":self.expires.saturating_duration_since(Instant::now()).as_secs()})
    }
}

#[derive(Serialize)]
struct Job {
    project_id: String,
    scenario_id: String,
    status: &'static str,
    run_id: Option<String>,
    #[serde(skip)]
    submitted: Instant,
}

#[derive(Default)]
pub(super) struct Gateway {
    render: Mutex<()>,
    operators: Mutex<HashMap<String, Operator>>,
    jobs: Mutex<HashMap<String, Job>>,
}

fn map_error(error: AppError) -> StatusCode {
    match error {
        AppError::NotFound(_) => StatusCode::NOT_FOUND,
        AppError::Conflict(_) => StatusCode::CONFLICT,
        AppError::Domain(_) | AppError::ValidationBlocked(_) | AppError::InvalidInput(_) => INVALID,
        _ => INTERNAL,
    }
}

fn id() -> Api<String> {
    generate_token().map_err(|_| INTERNAL)
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Api<T> + Send + 'static) -> Api<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| INTERNAL)?
}

fn reply(v: Value) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(v)).into_response()
}

pub(super) fn authorized(state: &ServerState, project: &str, headers: &HeaderMap) -> bool {
    state.gateway.operators.lock().is_ok_and(|ops| {
        ops.get(project)
            .is_some_and(|op| op.expires > Instant::now() && bearer_matches(headers, &op.token))
    })
}

async fn issue(
    State(s): State<Arc<ServerState>>,
    RoutePath(p): RoutePath<String>,
    Json(policy): Json<Policy>,
) -> Api<Response> {
    if !(1..=1000).contains(&policy.max_runs)
        || policy.max_output_bytes == 0
        || !policy.max_cost_delta.is_finite()
        || policy.max_cost_delta < 0.0
    {
        return Err(INVALID);
    }
    blocking(move||{
        if !s.service.project_exists(&p).map_err(map_error)? {return Err(StatusCode::NOT_FOUND)}
        let token=id()?;
        let mut ops=s.gateway.operators.lock().map_err(|_|INTERNAL)?;
        s.service.gateway_event(&p,None,"operator.issued",json!(policy)).map_err(map_error)?;
        ops.insert(p.clone(),Operator{token:token.clone(),expires:Instant::now()+TTL,policy,
            remaining:policy.max_runs,proposals:HashMap::new(),report:None});
        Ok(reply(json!({"project_id":p,"token":token,"expires_in_seconds":TTL.as_secs(),"policy":policy})))
    }).await
}

async fn revoke(
    State(s): State<Arc<ServerState>>,
    RoutePath(p): RoutePath<String>,
) -> Api<StatusCode> {
    blocking(move || {
        if s.gateway
            .operators
            .lock()
            .map_err(|_| INTERNAL)?
            .remove(&p)
            .is_some()
        {
            s.service
                .gateway_event(&p, None, "operator.revoked", json!({}))
                .map_err(map_error)?;
        }
        Ok(StatusCode::NO_CONTENT)
    })
    .await
}

async fn patch_drafts(State(s): Shared, RoutePath(p): RoutePath<String>) -> Api<Response> {
    blocking(move || {
        let drafts = s.service.patch_drafts(&p).map_err(map_error)?;
        Ok(reply(json!({"project_id": p, "drafts": drafts})))
    })
    .await
}

async fn patch_draft(
    State(s): Shared,
    RoutePath((p, id)): RoutePath<(String, i64)>,
) -> Api<Response> {
    blocking(move || {
        let snapshot = s.service.patch_draft(&p, id).map_err(map_error)?;
        Ok(reply(json!({
            "project_id": p, "draft_id": id, "review_only": true,
            "snapshot": snapshot
        })))
    })
    .await
}

async fn review(
    State(s): State<Arc<ServerState>>,
    RoutePath((p, h)): RoutePath<(String, String)>,
    method: axum::http::Method,
) -> Api<Response> {
    blocking(move||{
        let mut ops=s.gateway.operators.lock().map_err(|_|INTERNAL)?;
        let op=ops.get_mut(&p).filter(|o|o.expires>Instant::now()).ok_or(StatusCode::NOT_FOUND)?;
        let prop=op.proposals.get_mut(&h).ok_or(StatusCode::NOT_FOUND)?;
        prop.check(op.policy)?;
        if method==axum::http::Method::POST && !prop.approved {
            s.service.gateway_event(&p,Some(&prop.scenario_id),"patch.approved",json!({
                "draft_id":prop.draft_id,
                "patch_hash":prop.frozen.preview.patch_hash, "doc_hash":prop.frozen.preview.base_document_hash,
                "resolved_elements_hash":prop.frozen.preview.resolved_elements_hash,
                "delta_cost_cny":prop.frozen.cost_comparison.delta_cost_cny,
                "constraint_revision":prop.frozen.constraint_revision,
                "model_version":prop.frozen.model_version,
                "name":prop.draft.name
            })).map_err(map_error)?;
            prop.approved=true;
        }
        Ok(reply(prop.view(&h)))
    }).await
}

#[derive(Clone)]
struct Access {
    state: Arc<ServerState>,
    project: String,
    headers: HeaderMap,
}
impl Access {
    fn new(state: Arc<ServerState>, project: String, headers: HeaderMap) -> Api<Self> {
        if !authorized(&state, &project, &headers) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        Ok(Self {
            state,
            project,
            headers,
        })
    }

    fn with_operator<T>(&self, f: impl FnOnce(&mut Operator) -> Api<T>) -> Api<T> {
        let mut grants = self.state.gateway.operators.lock().map_err(|_| INTERNAL)?;
        let op = grants
            .get_mut(&self.project)
            .filter(|op| op.expires > Instant::now() && bearer_matches(&self.headers, &op.token))
            .ok_or(StatusCode::UNAUTHORIZED)?;
        f(op)
    }

    fn scenario(&self, sc: &str) -> Api<ScenarioRecord> {
        self.state
            .service
            .get_scenario(sc)
            .map_err(map_error)?
            .filter(|r| r.project_id == self.project)
            .ok_or(StatusCode::NOT_FOUND)
    }
    fn overview(&self, sc: &str) -> Api<Value> {
        let record = self.scenario(sc)?;
        let v = self
            .state
            .service
            .get_scenario_network_view(sc)
            .map_err(map_error)?;
        Ok(
            json!({"project_id":v.project_id,"scenario_id":sc,"name":v.scenario_name,
            "doc_hash":record.doc_hash,"engine":v.engine,"flow_unit":v.flow_unit,
            "nodes":v.nodes.len(),"links":v.links.len(),"latest_run_id":v.latest_run_id}),
        )
    }
    fn compare(&self, base: &str, sc: &str) -> Api<Value> {
        self.scenario(base)?;
        self.scenario(sc)?;
        let c = self
            .state
            .service
            .compare_scenarios(
                base,
                sc,
                &PipeCatalog::default(),
                None,
                &PriceBook::sample_reference(),
            )
            .map_err(map_error)?;
        Ok(json!({"base_scenario_id":base,"scenario_id":sc,
            "base_run_id":c.base_run.map(|r|r.run_id),"target_run_id":c.target_run.map(|r|r.run_id),
            "metric_deltas":c.metric_deltas,"rule_changes":c.rule_changes,
            "price_book_id":c.cost_comparison.base_price_book_id,
            "base_completeness":c.cost_comparison.base_completeness,
            "target_completeness":c.cost_comparison.target_completeness,
            "delta_cost_cny":c.cost_comparison.delta_cost_cny}))
    }
    fn preview(&self, sc: &str, draft: Draft) -> Api<Value> {
        self.scenario(sc)?;
        if draft.name.trim().is_empty()
            || draft.name.len() > 256
            || !(1..=64).contains(&draft.plan.operations.len())
        {
            return Err(INVALID);
        }
        let frozen = self
            .state
            .service
            .preview_scenario_patch(
                sc,
                &draft.plan,
                &PipeCatalog::default(),
                None,
                &PriceBook::sample_reference(),
            )
            .map_err(map_error)?;
        if frozen.preview.diffs.is_empty() || frozen.preview.diffs.len() > 2000 {
            return Err(INVALID);
        }
        let h = id()?;
        self.with_operator(|op| {
            op.proposals.retain(|_, p| p.expires > Instant::now());
            if op.proposals.len() >= storage::MAX_PATCH_DRAFTS {
                return Err(BUSY);
            }
            Proposal::check_cost(&frozen, op.policy)?;
            let draft_id = self
                .state
                .service
                .save_patch_draft(&self.project, sc, &draft.name, &draft.plan, &frozen)
                .map_err(map_error)?;
            let expires = op.expires.min(Instant::now() + REVIEW_TTL);
            let prop = Proposal {
                draft_id,
                scenario_id: sc.to_owned(),
                draft,
                frozen,
                approved: false,
                expires,
            };
            if let Some(token) = prop.frozen.preview.preview_token.as_deref() {
                self.state.service.protect_preview_token(token, expires);
            }
            let view = prop.view(&h);
            op.proposals.insert(h, prop);
            Ok(view)
        })
    }
    fn commit(&self, h: &str) -> Api<Value> {
        // Consume under the same lock as rotation and approval. No caller-supplied
        // plan, name, price book, scenario type or field diff is accepted here.
        let prop = self.with_operator(|op| {
            let prop = op.proposals.get(h).ok_or(StatusCode::NOT_FOUND)?;
            prop.check(op.policy)?;
            if !prop.approved {
                return Err(StatusCode::CONFLICT);
            }
            op.proposals.remove(h).ok_or(StatusCode::NOT_FOUND)
        })?;
        let parent = self.scenario(&prop.scenario_id)?;
        if parent.doc_hash != prop.frozen.preview.base_document_hash {
            return Err(StatusCode::CONFLICT);
        }
        let kind =
            crate::application::parse_scenario_type(&parent.scenario_type).map_err(map_error)?;
        let child = self
            .state
            .service
            .branch_with_review(
                &prop.scenario_id,
                &prop.draft.name,
                kind,
                &prop.draft.plan,
                &prop.frozen.preview,
                &PipeCatalog::default(),
                "approved project patch",
                Some(prop.draft_id),
                Some(prop.frozen.constraint_revision),
                Some(prop.frozen.model_version.as_str()),
            )
            .map_err(map_error)?;
        if let Some(token) = prop.frozen.preview.preview_token.as_deref() {
            self.state.service.release_preview_token(token);
        }
        Ok(
            json!({"scenario_id":child.scenario_id,"doc_hash":child.doc_hash,"parent_id":child.parent_id}),
        )
    }

    fn submit(&self, sc: &str) -> Api<Value> {
        self.scenario(sc)?;
        let task = id()?;
        let reservation = self.state.service.reserve_run();
        let flag = Arc::new(AtomicBool::new(false));
        let limit = self.with_operator(|op| {
            let mut jobs = self.state.gateway.jobs.lock().map_err(|_| INTERNAL)?;
            let mut active = self.state.active_tasks.lock().map_err(|_| INTERNAL)?;
            if *self.state.shutdown_tx.borrow() {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            if op.remaining == 0 || active.len() >= self.state.max_concurrency {
                return Err(BUSY);
            }
            if jobs.len() >= 1024
                && let Some(key) = jobs
                    .iter()
                    .filter(|(_, j)| j.status != "running")
                    .min_by_key(|(_, j)| j.submitted)
                    .map(|(k, _)| k.clone())
            {
                jobs.remove(&key);
            }
            self.state
                .service
                .gateway_event(
                    &self.project,
                    Some(sc),
                    "task.submitted",
                    json!({
                        "task_id": task,
                        "reserved_run_id": reservation.id(),
                        "max_output_bytes": op.policy.max_output_bytes,
                        "remaining": op.remaining - 1,
                    }),
                )
                .map_err(map_error)?;
            op.remaining -= 1;
            active.insert(task.clone(), flag.clone());
            jobs.insert(
                task.clone(),
                Job {
                    project_id: self.project.clone(),
                    scenario_id: sc.to_owned(),
                    status: "running",
                    run_id: None,
                    submitted: Instant::now(),
                },
            );
            Ok(op.policy.max_output_bytes)
        })?;
        let s = self.state.clone();
        let project = self.project.clone();
        let scenario = sc.to_owned();
        let response = json!({"task_id":task,"status":"running"});
        tokio::task::spawn_blocking(move || {
            let options = RunOptions {
                max_output_bytes: Some(limit),
                ..Default::default()
            };
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                s.service.run_reserved(
                    reservation,
                    &scenario,
                    &options,
                    &RuleSet::cn_gb_baseline(),
                    &PriceBook::sample_reference(),
                    &PipeCatalog::default(),
                    Some(&flag),
                )
            }));
            let (status, run) = match result {
                Ok(Ok(r)) => (
                    match r.run.status.as_str() {
                        storage::RUN_STATUS_SUCCESS => "completed",
                        "cancelled" => "cancelled",
                        _ => "failed",
                    },
                    Some(r.run.run_id),
                ),
                _ => ("failed", None),
            };
            if let Ok(mut jobs) = s.gateway.jobs.lock()
                && let Some(job) = jobs.get_mut(&task)
            {
                job.status = status;
                job.run_id = run.clone();
            }
            let _ = s.service.gateway_event(
                &project,
                Some(&scenario),
                "task.finished",
                json!({"task_id":task,"status":status,"run_id":run}),
            );
            if let Ok(mut active) = s.active_tasks.lock() {
                active.remove(&task);
            }
        });
        Ok(response)
    }
    fn task(&self, task: &str, cancel: bool) -> Api<Value> {
        self.with_operator(|_| {
            let jobs = self.state.gateway.jobs.lock().map_err(|_| INTERNAL)?;
            let Some(job) = jobs.get(task).filter(|j| j.project_id == self.project) else {
                drop(jobs);
                let saved = self
                    .state
                    .service
                    .task_history(&self.project, task)
                    .map_err(map_error)?
                    .ok_or(StatusCode::NOT_FOUND)?;
                return if cancel {
                    Err(StatusCode::CONFLICT)
                } else {
                    Ok(saved)
                };
            };
            if cancel {
                if job.status != "running" {
                    return Err(StatusCode::CONFLICT);
                }
                let active = self.state.active_tasks.lock().map_err(|_| INTERNAL)?;
                let flag = active.get(task).ok_or(StatusCode::CONFLICT)?;
                self.state
                    .service
                    .gateway_event(
                        &self.project,
                        Some(&job.scenario_id),
                        "task.cancel_requested",
                        json!({"task_id":task}),
                    )
                    .map_err(map_error)?;
                flag.store(true, Ordering::Release);
            }
            let mut v = json!(job);
            v["task_id"] = json!(task);
            Ok(v)
        })
    }
    fn render(&self, sc: &str) -> Api<(String, axum::body::Bytes, Option<String>)> {
        self.scenario(sc)?;
        let _permit = self.state.gateway.render.try_lock().map_err(|_| BUSY)?;
        let key = id()?;
        let path = Path::new(&self.state.workspace_root).join(format!("report-{key}.docx"));
        let result = self
            .state
            .service
            .export_report_docx(
                sc,
                None,
                &PipeCatalog::default(),
                &PriceBook::sample_reference(),
                &ReportExportOptions::default(),
                &path,
            )
            .map_err(map_error)
            .and_then(|report| {
                if fs::metadata(&path).map_err(|_| INTERNAL)?.len() > 32 * 1024 * 1024 {
                    return Err(StatusCode::PAYLOAD_TOO_LARGE);
                }
                let bytes = fs::read(&path).map_err(|_| INTERNAL)?;
                Ok((key, bytes.into(), report.view_model.metadata.run_id))
            });
        remove_if_exists(&path).map_err(|_| INTERNAL)?;
        result
    }
    fn export(&self, sc: &str) -> Api<Value> {
        let (key, bytes, run) = self.render(sc)?;
        let result = json!({"download_path":format!("/api/v1/projects/{}/reports/{key}",self.project),
            "bytes":bytes.len(),"run_id":run,"scenario_id":sc});
        self.with_operator(|op| {
            op.report = Some((key, bytes));
            Ok(result)
        })
    }

    fn diagnose(&self, request: &crate::diagnosis::DiagnosisRequest) -> Api<Value> {
        use crate::diagnosis::{
            CoverageSummary, DiagnosisContext, MetricCoverage, ObjectSummary, TopologySummary,
            diagnose,
        };

        // The route project and operator grant are already authorized. Resolve the
        // scenario inside that project, then require the run to belong to this scenario.
        let record = self.scenario(&request.scenario_id)?;
        let run = self
            .state
            .service
            .list_runs_by_scenario(&record.scenario_id)
            .map_err(map_error)?
            .into_iter()
            .find(|run| run.run_id == request.run_id)
            .ok_or(StatusCode::NOT_FOUND)?;
        let bottlenecks = self
            .state
            .service
            .query_bottlenecks(&self.project, &request.run_id, None)
            .map_err(map_error)?
            .ok_or(StatusCode::NOT_FOUND)?;
        if bottlenecks.project_id != self.project || bottlenecks.scenario_id != record.scenario_id {
            return Err(StatusCode::NOT_FOUND);
        }
        let mut outcomes = bottlenecks.outcomes;
        if let Some(rule_id) = request.rule_id.as_deref() {
            let exact = self
                .state
                .service
                .query_bottlenecks(&self.project, &request.run_id, Some(rule_id))
                .map_err(map_error)?
                .ok_or(StatusCode::NOT_FOUND)?;
            if exact.project_id != self.project || exact.scenario_id != record.scenario_id {
                return Err(StatusCode::NOT_FOUND);
            }
            outcomes = exact.outcomes;
        }
        let view = self
            .state
            .service
            .get_scenario_network_view(&record.scenario_id)
            .map_err(map_error)?;
        if view.project_id != self.project || view.scenario_id != record.scenario_id {
            return Err(StatusCode::NOT_FOUND);
        }

        // Measured coverage comes from the verified run result metadata. A missing
        // metadata index is reported as missing coverage, never filled with defaults.
        let (mut coverage, summary_arrays) = match self
            .state
            .service
            .get_run_result_meta(&record.scenario_id, &request.run_id)
        {
            Ok((meta, _)) => {
                if meta.project_id != self.project
                    || meta.scenario_id != record.scenario_id
                    || meta.run_id != request.run_id
                {
                    return Err(StatusCode::NOT_FOUND);
                }
                let metrics: Vec<MetricCoverage> = meta
                    .metrics
                    .iter()
                    .map(|metric| MetricCoverage {
                        metric: metric.metric.clone(),
                        unit: metric.unit.clone(),
                        element_kind: format!("{:?}", metric.element_kind),
                        element_count: metric.element_count,
                        covered_count: metric.covered_count,
                        applicable_count: metric.applicable_count,
                    })
                    .collect();
                let total_covered = metrics
                    .iter()
                    .map(|metric| u64::from(metric.covered_count))
                    .sum();
                let total_applicable = metrics
                    .iter()
                    .map(|metric| u64::from(metric.applicable_count))
                    .sum();
                let available = !metrics.is_empty();
                (
                    CoverageSummary {
                        available,
                        reason: if available {
                            None
                        } else {
                            Some("run result metadata has no metric coverage entries".to_owned())
                        },
                        metrics,
                        total_covered,
                        total_applicable,
                        object_covered: None,
                    },
                    Some(meta.summary),
                )
            }
            Err(_error) => (
                CoverageSummary {
                    available: false,
                    // Never expose raw system error text (which may contain paths).
                    reason: Some("运行结果元数据不可用，无法读取模拟结果覆盖".to_owned()),
                    metrics: Vec::new(),
                    total_covered: 0,
                    total_applicable: 0,
                    object_covered: None,
                },
                None,
            ),
        };

        let object_id = request.normalized_object_id().map(str::to_owned);
        let mut object = None;
        if let Some(id) = object_id.as_deref() {
            let node_index = view
                .nodes
                .iter()
                .position(|node| node.id.eq_ignore_ascii_case(id));
            let link_index = view
                .links
                .iter()
                .position(|link| link.id.eq_ignore_ascii_case(id));
            match (node_index, link_index) {
                // Node and link share one ID namespace in EPANET/SWMM input, but the
                // diagnosis request has only one object selector. Never silently pick
                // the node: reject the ambiguous selector instead.
                (Some(_), Some(_)) => return Err(StatusCode::CONFLICT),
                (Some(index), None) => {
                    let node = &view.nodes[index];
                    let (primary, secondary) = summary_arrays
                        .as_ref()
                        .map(|summary| {
                            (
                                summary.node_primary.get(index).copied().flatten(),
                                summary.node_secondary.get(index).copied().flatten(),
                            )
                        })
                        .unwrap_or((None, None));
                    if summary_arrays.is_some() {
                        coverage.object_covered = Some(primary.is_some() || secondary.is_some());
                    }
                    object = Some(ObjectSummary {
                        id: node.id.clone(),
                        kind: node.kind.clone(),
                        element_type: "node".to_owned(),
                        from: None,
                        to: None,
                        length_m: None,
                        diameter_mm: None,
                        shape: None,
                        roughness_raw: None,
                        status: None,
                        summary_primary: primary,
                        summary_secondary: secondary,
                    });
                }
                (None, Some(index)) => {
                    let link = &view.links[index];
                    let (primary, secondary) = summary_arrays
                        .as_ref()
                        .map(|summary| {
                            (
                                summary.link_primary.get(index).copied().flatten(),
                                summary.link_secondary.get(index).copied().flatten(),
                            )
                        })
                        .unwrap_or((None, None));
                    if summary_arrays.is_some() {
                        coverage.object_covered = Some(primary.is_some() || secondary.is_some());
                    }
                    object = Some(ObjectSummary {
                        id: link.id.clone(),
                        kind: link.kind.clone(),
                        element_type: "link".to_owned(),
                        from: Some(link.from.clone()),
                        to: Some(link.to.clone()),
                        length_m: link.length_m,
                        diameter_mm: link.diameter_mm,
                        shape: link.shape.clone(),
                        roughness_raw: link.roughness_raw.clone(),
                        status: link.status.clone(),
                        summary_primary: primary,
                        summary_secondary: secondary,
                    });
                }
                (None, None) => return Err(StatusCode::NOT_FOUND),
            }
            outcomes.retain(|outcome| {
                outcome
                    .element_id
                    .as_deref()
                    .is_none_or(|element| element.eq_ignore_ascii_case(id))
            });
        }

        let mut tags = Vec::new();
        if !view.nodes.is_empty() {
            tags.push("has_nodes".to_owned());
        }
        if !view.links.is_empty() {
            tags.push("has_links".to_owned());
        }
        if view
            .links
            .iter()
            .any(|link| matches!(link.kind.as_str(), "pipe" | "conduit"))
        {
            tags.push("has_pipes".to_owned());
        }
        if view.links.iter().any(|link| link.kind == "pump") {
            tags.push("has_pumps".to_owned());
        }
        if view.links.iter().any(|link| link.kind == "valve") {
            tags.push("has_valves".to_owned());
        }
        if view
            .nodes
            .iter()
            .any(|node| matches!(node.kind.as_str(), "tank" | "storage" | "reservoir"))
        {
            tags.push("has_storage".to_owned());
        }
        if view.nodes.iter().any(|node| node.kind == "outfall") {
            tags.push("has_outfalls".to_owned());
        }
        if !view.links.is_empty() && !view.links.iter().any(|link| link.kind == "pump") {
            tags.push("gravity_links".to_owned());
        }

        let ctx = DiagnosisContext {
            project_id: self.project.clone(),
            scenario_id: record.scenario_id.clone(),
            run_id: request.run_id.clone(),
            engine: view.engine.clone(),
            condition: record.scenario_type.clone(),
            run_status: Some(run.status.clone()),
            evaluation_summary: bottlenecks.summary,
            outcomes,
            topology: TopologySummary {
                node_count: view.nodes.len(),
                link_count: view.links.len(),
                tags,
            },
            object,
            coverage,
        };
        Ok(json!(diagnose(&ctx)))
    }

    fn optimize(&self, sc: &str, mut request: OptimizationRequest) -> Api<Value> {
        self.scenario(sc)?;
        if request.base_scenario_id.is_empty() {
            request.base_scenario_id = sc.to_owned();
        } else if request.base_scenario_id != sc {
            return Err(INVALID);
        }
        if request.budget.max_candidates == 0 {
            return Err(INVALID);
        }
        // Reserve the worst-case run budget before solving so concurrent
        // requests cannot overspend the operator grant. The unused remainder is
        // refunded after the actual executed count is known.
        let _permit = self.state.reserve_worker()?;
        let (reserved, policy) = self.with_operator(|op| {
            if op.remaining == 0 || request.budget.max_candidates > op.remaining as usize {
                return Err(BUSY);
            }
            let reserved = request.budget.max_candidates;
            op.remaining -= reserved as u32;
            Ok((reserved, op.policy))
        })?;
        request.budget.max_cost_delta_cny = Some(
            request
                .budget
                .max_cost_delta_cny
                .unwrap_or(policy.max_cost_delta)
                .min(policy.max_cost_delta),
        );
        request.budget.max_output_bytes = Some(
            request
                .budget
                .max_output_bytes
                .unwrap_or(policy.max_output_bytes)
                .min(policy.max_output_bytes),
        );
        let mut executed = 0;
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.state.service.optimize_metered(
                &request,
                &mut executed,
                &PipeCatalog::default(),
                &PriceBook::sample_reference(),
                &RuleSet::cn_gb_baseline(),
            )
        }));
        // A panic leaves the in-flight worker count uncertain. Fail closed.
        if outcome.is_err() {
            executed = reserved;
        }
        let refund = reserved.saturating_sub(executed);
        if refund > 0 {
            let _ = self.with_operator(|op| {
                op.remaining = op
                    .remaining
                    .saturating_add(u32::try_from(refund).unwrap_or(u32::MAX))
                    .min(op.policy.max_runs);
                Ok(())
            });
        }
        let outcome = match outcome {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => return Err(map_error(error)),
            Err(_) => return Err(INTERNAL),
        };
        Ok(json!(outcome))
    }
}
fn download(bytes: axum::body::Bytes) -> Response {
    (
        [
            (
                header::CONTENT_TYPE,
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            ),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=hydro-report.docx",
            ),
            (header::CACHE_CONTROL, "no-store"),
        ],
        bytes,
    )
        .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

type Pair = RoutePath<(String, String)>;
type Shared = State<Arc<ServerState>>;

async fn overview(State(s): Shared, RoutePath((p, sc)): Pair, h: HeaderMap) -> Api<Response> {
    let a = Access::new(s, p, h)?;
    blocking(move || a.overview(&sc)).await.map(reply)
}
async fn report(State(s): Shared, RoutePath((p, sc)): Pair, h: HeaderMap) -> Api<Response> {
    let a = Access::new(s, p, h)?;
    blocking(move || a.render(&sc))
        .await
        .map(|(_, b, _)| download(b))
}
async fn artifact(State(s): Shared, RoutePath((p, key)): Pair, h: HeaderMap) -> Api<Response> {
    Access::new(s, p, h)?.with_operator(|op| {
        op.report
            .as_ref()
            .filter(|(k, _)| *k == key)
            .map(|(_, b)| download(b.clone()))
            .ok_or(StatusCode::NOT_FOUND)
    })
}
async fn compare(
    State(s): Shared,
    RoutePath((p, sc, base)): RoutePath<(String, String, String)>,
    h: HeaderMap,
) -> Api<Response> {
    let a = Access::new(s, p, h)?;
    blocking(move || a.compare(&base, &sc)).await.map(reply)
}
async fn preview(
    State(s): Shared,
    RoutePath((p, sc)): Pair,
    h: HeaderMap,
    Json(draft): Json<Draft>,
) -> Api<Response> {
    let a = Access::new(s, p, h)?;
    blocking(move || a.preview(&sc, draft)).await.map(reply)
}
async fn commit(
    State(s): Shared,
    RoutePath((p, key)): Pair,
    h: HeaderMap,
    Json(_): Json<Empty>,
) -> Api<Response> {
    let a = Access::new(s, p, h)?;
    blocking(move || a.commit(&key)).await.map(reply)
}
async fn submit(
    State(s): Shared,
    RoutePath((p, sc)): Pair,
    h: HeaderMap,
    Json(_): Json<Empty>,
) -> Api<Response> {
    let a = Access::new(s, p, h)?;
    let v = blocking(move || a.submit(&sc)).await?;
    Ok((StatusCode::ACCEPTED, reply(v)).into_response())
}
async fn task(
    State(s): Shared,
    RoutePath((p, key)): Pair,
    h: HeaderMap,
    method: axum::http::Method,
) -> Api<Response> {
    let a = Access::new(s, p, h)?;
    let cancel = method == axum::http::Method::POST;
    let v = blocking(move || a.task(&key, cancel)).await?;
    Ok((
        if cancel {
            StatusCode::ACCEPTED
        } else {
            StatusCode::OK
        },
        reply(v),
    )
        .into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConstraintBody {
    constraint_id: String,
    project_id: String,
    model_version: String,
    scenario_ids: Vec<String>,
    object_type: ObjectType,
    object_ids: Vec<String>,
    fields: Vec<ConstraintField>,
    expires_at: i64,
}

impl ConstraintBody {
    fn into_constraint(self) -> ProjectConstraint {
        ProjectConstraint {
            constraint_id: self.constraint_id,
            project_id: self.project_id,
            model_version: self.model_version,
            scenario_ids: self.scenario_ids,
            object_type: self.object_type,
            object_ids: self.object_ids,
            fields: self.fields,
            expires_at: self.expires_at,
        }
    }
}

async fn list_constraints(State(s): Shared, RoutePath(p): RoutePath<String>) -> Api<Response> {
    blocking(move || {
        let state = s.service.constraint_state(&p).map_err(map_error)?;
        Ok(reply(json!({
            "project_id": state.project_id,
            "revision": state.revision,
            "constraints": state.constraints,
            "revisions": state.revisions,
        })))
    })
    .await
}

async fn confirm_constraint(
    State(s): Shared,
    RoutePath(p): RoutePath<String>,
    Json(body): Json<ConstraintBody>,
) -> Api<Response> {
    blocking(move || {
        let mutation = s
            .service
            .confirm_constraint(&p, body.into_constraint())
            .map_err(map_error)?;
        Ok(reply(json!({
            "project_id": p,
            "revision": mutation.revision,
            "action": mutation.action,
            "constraint_id": mutation.constraint_id,
            "constraint": mutation.constraint,
        })))
    })
    .await
}

async fn revoke_constraint(
    State(s): Shared,
    RoutePath((p, id)): RoutePath<(String, String)>,
    Json(_): Json<Empty>,
) -> Api<Response> {
    blocking(move || {
        let mutation = s.service.revoke_constraint(&p, &id).map_err(map_error)?;
        Ok(reply(json!({
            "project_id": p,
            "revision": mutation.revision,
            "action": mutation.action,
            "constraint_id": mutation.constraint_id,
        })))
    })
    .await
}

async fn supersede_constraint(
    State(s): Shared,
    RoutePath((p, id)): RoutePath<(String, String)>,
    Json(body): Json<ConstraintBody>,
) -> Api<Response> {
    blocking(move || {
        let mutation = s
            .service
            .supersede_constraint(&p, &id, body.into_constraint())
            .map_err(map_error)?;
        Ok(reply(json!({
            "project_id": p,
            "revision": mutation.revision,
            "action": mutation.action,
            "constraint_id": mutation.constraint_id,
            "replaced_constraint_id": mutation.replaced_constraint_id,
            "constraint": mutation.constraint,
        })))
    })
    .await
}

async fn optimize_admin(
    State(s): Shared,
    RoutePath((p, sc)): Pair,
    Json(mut request): Json<OptimizationRequest>,
) -> Api<Response> {
    if request.base_scenario_id.is_empty() {
        request.base_scenario_id = sc.clone();
    } else if request.base_scenario_id != sc {
        return Err(INVALID);
    }
    blocking(move || {
        let scenario = s
            .service
            .get_scenario(&sc)
            .map_err(map_error)?
            .filter(|record| record.project_id == p)
            .ok_or(StatusCode::NOT_FOUND)?;
        let _ = scenario;
        let _permit = s.reserve_worker()?;
        let outcome = s
            .service
            .optimize_scenario(
                &request,
                &PipeCatalog::default(),
                &PriceBook::sample_reference(),
                &RuleSet::cn_gb_baseline(),
            )
            .map_err(map_error)?;
        Ok(reply(json!(outcome)))
    })
    .await
}

async fn optimize(
    State(s): Shared,
    RoutePath((p, sc)): Pair,
    h: HeaderMap,
    Json(request): Json<OptimizationRequest>,
) -> Api<Response> {
    let a = Access::new(s, p, h)?;
    let value = blocking(move || a.optimize(&sc, request)).await?;
    Ok(reply(value))
}

async fn standards_search_admin(
    State(s): Shared,
    Json(request): Json<StandardsSearchRequest>,
) -> Api<Response> {
    blocking(move || {
        let response = s.service.search_standards(&request).map_err(map_error)?;
        Ok(reply(json!(response)))
    })
    .await
}

async fn memory_list_admin(State(s): Shared, RoutePath(p): RoutePath<String>) -> Api<Response> {
    blocking(move || {
        let view = s.service.query_project_memory(&p).map_err(map_error)?;
        Ok(reply(json!(view)))
    })
    .await
}

async fn memory_review_admin(
    State(s): Shared,
    RoutePath((p, memory_id)): RoutePath<(String, String)>,
    Json(request): Json<ProjectMemoryReviewRequest>,
) -> Api<Response> {
    blocking(move || {
        let result = s
            .service
            .review_project_memory(&p, &memory_id, &request)
            .map_err(map_error)?;
        Ok(reply(json!(result)))
    })
    .await
}

async fn standards_search(
    State(s): Shared,
    RoutePath(p): RoutePath<String>,
    h: HeaderMap,
    Json(request): Json<StandardsSearchRequest>,
) -> Api<Response> {
    let a = Access::new(s, p, h)?;
    blocking(move || {
        let response = a
            .state
            .service
            .search_standards(&request)
            .map_err(map_error)?;
        Ok(reply(json!(response)))
    })
    .await
}

/// Evidence lookup shared by the workspace owner token and a project operator
/// token; the route is mounted outside the owner-only control-plane layer.
pub(super) async fn evidence_any(
    State(s): Shared,
    RoutePath((p, run, rule)): RoutePath<(String, String, String)>,
    h: HeaderMap,
) -> Result<Response, StatusCode> {
    if !super::bearer_matches(&h, &s.token) && !authorized(&s, &p, &h) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    blocking(move || {
        let evidence = s
            .service
            .resolve_run_rule_evidence(&p, &run, &rule)
            .map_err(map_error)?;
        Ok(reply(json!(evidence)))
    })
    .await
}

async fn memory_query(
    State(s): Shared,
    RoutePath(p): RoutePath<String>,
    h: HeaderMap,
    Json(_): Json<Empty>,
) -> Api<Response> {
    let a = Access::new(s, p, h)?;
    blocking(move || {
        let view = a
            .state
            .service
            .query_project_memory(&a.project)
            .map_err(map_error)?;
        Ok(reply(json!(view)))
    })
    .await
}

async fn memory_propose(
    State(s): Shared,
    RoutePath(p): RoutePath<String>,
    h: HeaderMap,
    Json(request): Json<ProjectMemoryProposalRequest>,
) -> Api<Response> {
    let a = Access::new(s, p, h)?;
    blocking(move || {
        let item = a
            .state
            .service
            .propose_project_memory(&a.project, &request)
            .map_err(map_error)?;
        Ok(reply(json!(item)))
    })
    .await
}

/// Lists all unexpired in-memory AI patch preview handles for one project.
/// The returned views never include operator tokens or server-issued preview tokens.
pub(super) fn list_pending_patches(state: &ServerState, project: &str) -> Api<Value> {
    let now = Instant::now();
    let mut ops = state.gateway.operators.lock().map_err(|_| INTERNAL)?;
    let Some(op) = ops.get_mut(project).filter(|op| op.expires > now) else {
        return Ok(json!({ "project_id": project, "patches": [] }));
    };
    op.proposals.retain(|_, prop| prop.expires > now);
    let mut views: Vec<Value> = op
        .proposals
        .iter()
        .map(|(handle, prop)| prop.view(handle))
        .collect();
    views.sort_by_key(|view| {
        view.get("draft_id")
            .and_then(Value::as_i64)
            .unwrap_or_default()
    });
    Ok(json!({ "project_id": project, "patches": views }))
}

/// Rejects and removes one pending AI preview handle, recording a
/// `patch.rejected` audit event. Rejection never promotes anything to a hard constraint.
pub(super) fn reject_patch(state: &ServerState, project: &str, handle: &str) -> Api<Value> {
    let now = Instant::now();
    let prop = {
        let mut ops = state.gateway.operators.lock().map_err(|_| INTERNAL)?;
        let op = ops
            .get_mut(project)
            .filter(|op| op.expires > now)
            .ok_or(StatusCode::NOT_FOUND)?;
        let Some(prop) = op.proposals.get(handle) else {
            return Err(StatusCode::NOT_FOUND);
        };
        if prop.expires <= now {
            if let Some(removed) = op.proposals.remove(handle)
                && let Some(token) = removed.frozen.preview.preview_token.as_deref()
            {
                state.service.release_preview_token(token);
            }
            return Err(StatusCode::GONE);
        }
        op.proposals.remove(handle).ok_or(StatusCode::NOT_FOUND)?
    };
    if let Some(token) = prop.frozen.preview.preview_token.as_deref() {
        state.service.revoke_preview_token(token);
    }
    state
        .service
        .gateway_event(
            project,
            Some(&prop.scenario_id),
            "patch.rejected",
            json!({
                "handle": handle,
                "draft_id": prop.draft_id,
                "scenario_id": prop.scenario_id,
                "name": prop.draft.name,
                "patch_hash": prop.frozen.preview.patch_hash,
                "doc_hash": prop.frozen.preview.base_document_hash,
                "resolved_elements_hash": prop.frozen.preview.resolved_elements_hash,
                "delta_cost_cny": prop.frozen.cost_comparison.delta_cost_cny,
                "constraint_revision": prop.frozen.constraint_revision,
                "model_version": prop.frozen.model_version,
                "reason": "rejected by workspace admin",
            }),
        )
        .map_err(map_error)?;
    Ok(json!({
        "project_id": project,
        "handle": handle,
        "rejected": true,
        "draft_id": prop.draft_id,
        "scenario_id": prop.scenario_id,
        "name": prop.draft.name,
    }))
}

pub(super) fn admin() -> Router<Arc<ServerState>> {
    Router::new()
        .route("/api/v1/standards/search", post(standards_search_admin))
        .route(
            "/api/v1/projects/:project_id/memory",
            get(memory_list_admin),
        )
        .route(
            "/api/v1/projects/:project_id/memory/:memory_id/review",
            post(memory_review_admin),
        )
        .route(
            "/api/v1/projects/:project_id/operator-token",
            post(issue).delete(revoke),
        )
        .route(
            "/api/v1/projects/:project_id/constraints",
            get(list_constraints),
        )
        .route(
            "/api/v1/projects/:project_id/constraints/confirm",
            post(confirm_constraint),
        )
        .route(
            "/api/v1/projects/:project_id/constraints/:constraint_id/revoke",
            post(revoke_constraint),
        )
        .route(
            "/api/v1/projects/:project_id/constraints/:constraint_id/supersede",
            post(supersede_constraint),
        )
        .route(
            "/api/v1/projects/:project_id/scenarios/:scenario_id/optimize-admin",
            post(optimize_admin),
        )
        .route(
            "/api/v1/projects/:project_id/patch-drafts",
            get(patch_drafts),
        )
        .route(
            "/api/v1/projects/:project_id/patch-drafts/:draft_id",
            get(patch_draft),
        )
        .route("/api/v1/projects/:project_id/patches/:handle", get(review))
        .route(
            "/api/v1/projects/:project_id/patches/:handle/approve",
            post(review),
        )
}
pub(super) fn routes() -> Router<Arc<ServerState>> {
    Router::new()
        .route(
            "/api/v1/projects/:project_id/scenarios/:scenario_id/overview",
            get(overview),
        )
        .route(
            "/api/v1/projects/:project_id/scenarios/:scenario_id/report",
            get(report),
        )
        .route(
            "/api/v1/projects/:project_id/scenarios/:scenario_id/compare/:base",
            get(compare),
        )
        .route(
            "/api/v1/projects/:project_id/scenarios/:scenario_id/preview",
            post(preview),
        )
        .route(
            "/api/v1/projects/:project_id/scenarios/:scenario_id/optimize",
            post(optimize),
        )
        .route(
            "/api/v1/projects/:project_id/patches/:handle/commit",
            post(commit),
        )
        .route(
            "/api/v1/projects/:project_id/scenarios/:scenario_id/runs",
            post(submit),
        )
        .route("/api/v1/projects/:project_id/tasks/:task_id", get(task))
        .route(
            "/api/v1/projects/:project_id/tasks/:task_id/cancel",
            post(task),
        )
        .route("/api/v1/projects/:project_id/reports/:key", get(artifact))
        .route(
            "/api/v1/projects/:project_id/standards/search",
            post(standards_search),
        )
        .route(
            "/api/v1/projects/:project_id/memory/query",
            post(memory_query),
        )
        .route(
            "/api/v1/projects/:project_id/memory/propose",
            post(memory_propose),
        )
        .route("/api/v1/projects/:project_id/mcp", any(mcp::serve))
        .layer(axum::extract::DefaultBodyLimit::max(1024 * 1024))
}
