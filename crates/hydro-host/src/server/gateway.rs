//! Project operators have no access to the workspace control plane. All
//! transports share the same reservations, frozen previews and worker flags.
use super::*;
use crate::application::{PatchPreviewWithCost, ReportExportOptions, RunOptions};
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
        let c = &self.frozen.cost_comparison;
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
        json!({"handle":handle,"scenario_id":self.scenario_id,"name":self.draft.name,
            "plan":self.draft.plan,"preview":self.frozen.preview,
            "cost_comparison":self.frozen.cost_comparison,"approved":self.approved,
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
                "patch_hash":prop.frozen.preview.patch_hash, "doc_hash":prop.frozen.preview.base_document_hash,
                "resolved_elements_hash":prop.frozen.preview.resolved_elements_hash,
                "delta_cost_cny":prop.frozen.cost_comparison.delta_cost_cny,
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
        self.with_operator(|op|{
            op.proposals.retain(|_,p|p.expires>Instant::now());
            if op.proposals.len()>=16 {return Err(BUSY)}
            let prop=Proposal{scenario_id:sc.to_owned(),draft,frozen,approved:false,expires:op.expires.min(Instant::now()+REVIEW_TTL)};
            prop.check(op.policy)?;
            let view=prop.view(&h);
            self.state.service.gateway_event(&self.project,Some(sc),"patch.previewed",json!({
                "patch_hash":prop.frozen.preview.patch_hash,"doc_hash":prop.frozen.preview.base_document_hash,
                "delta_cost_cny":prop.frozen.cost_comparison.delta_cost_cny})).map_err(map_error)?;
            op.proposals.insert(h,prop);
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
            .branch_scenario(
                &prop.scenario_id,
                &prop.draft.name,
                kind,
                &prop.draft.plan,
                &prop.frozen.preview,
                &PipeCatalog::default(),
                "approved project patch",
            )
            .map_err(map_error)?;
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

pub(super) fn admin() -> Router<Arc<ServerState>> {
    Router::new()
        .route(
            "/api/v1/projects/:project_id/operator-token",
            post(issue).delete(revoke),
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
        .route("/api/v1/projects/:project_id/mcp", any(mcp::serve))
        .layer(axum::extract::DefaultBodyLimit::max(1024 * 1024))
}
