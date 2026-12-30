//! Workspace-owner workbench REST endpoints used by the desktop application
//! through the standalone `hydro-server` process.
use super::gateway;
use super::*;
use crate::application::calibration::CalibrationRequest;
use crate::application::evidence::{EvidenceImport, EvidenceReview};
use crate::application::{
    AppError, ProjectMemoryProposalRequest, ReportExportOptions, RequestTimings, RunOptions,
};
use crate::knowledge::{
    KNOWLEDGE_PACK_FILENAME, KnowledgeError, PackStatus, StandardKnowledgePack,
    build_sample_standards_pack,
};
use crate::optimizer::OptimizationRequest;
use crate::protocol::PdaConfig;
use crate::report::typst::TypstPdfRenderer;
use crate::report::{DocxRenderOptions, ReportError};
use crate::storage;
use hydro_domain::catalog::PipeCatalog;
use hydro_domain::cost::PriceBook;
use hydro_domain::evaluation::ModelCapabilities;
use hydro_domain::output_plan::OutputPlan;
use hydro_domain::patch::{PatchPlan, PatchPreview};
use hydro_domain::rules::RuleSet;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

type Shared = State<Arc<ServerState>>;
static EXPORT_SEQ: AtomicU64 = AtomicU64::new(1);
static PACK_SEQ: AtomicU64 = AtomicU64::new(0);

fn app_error_response(error: AppError) -> Response {
    let status = match &error {
        AppError::NotFound(_) => StatusCode::NOT_FOUND,
        AppError::Conflict(_) => StatusCode::CONFLICT,
        AppError::Forbidden(_) => StatusCode::FORBIDDEN,
        AppError::PayloadTooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
        AppError::TooManyRequests(_) => StatusCode::TOO_MANY_REQUESTS,
        AppError::Domain(_) | AppError::ValidationBlocked(_) | AppError::InvalidInput(_) => {
            StatusCode::UNPROCESSABLE_ENTITY
        }
        AppError::Report(ReportError::InvalidInput(_) | ReportError::InvalidTemplate(_)) => {
            StatusCode::UNPROCESSABLE_ENTITY
        }
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (status, Json(json!({ "error": error.to_string() }))).into_response()
}

async fn call<T, F>(work: F) -> Response
where
    T: Serialize + Send + 'static,
    F: FnOnce() -> Result<T, AppError> + Send + 'static,
{
    match tokio::task::spawn_blocking(work).await {
        Ok(Ok(value)) => ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response(),
        Ok(Err(error)) => app_error_response(error),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("workbench task failed: {error}") })),
        )
            .into_response(),
    }
}

async fn list_projects(State(state): Shared) -> Response {
    let service = Arc::clone(&state.service);
    call(move || service.list_projects()).await
}

#[derive(Deserialize)]
struct CreateProjectRequest {
    name: String,
    inp_path: String,
    #[serde(default = "default_scenario_type")]
    scenario_type: String,
    #[serde(default)]
    notes: Option<String>,
}

fn default_scenario_type() -> String {
    "Normal".to_owned()
}

async fn create_project(
    State(state): Shared,
    Json(request): Json<CreateProjectRequest>,
) -> Response {
    let service = Arc::clone(&state.service);
    call(move || {
        let kind = crate::application::parse_scenario_type(&request.scenario_type)?;
        let path = PathBuf::from(request.inp_path.trim());
        let (project, root_scenario) = service.create_project_from_inp(
            &request.name,
            &path,
            kind,
            request.notes.as_deref().unwrap_or(""),
        )?;
        Ok(json!({ "project": project, "root_scenario": root_scenario }))
    })
    .await
}

async fn scenario_tree(State(state): Shared, RoutePath(project_id): RoutePath<String>) -> Response {
    let service = Arc::clone(&state.service);
    call(move || service.list_scenario_tree(&project_id)).await
}

fn format_server_timing(queue_ms: f64, timings: RequestTimings, server_total_ms: f64) -> String {
    format!(
        "queue;dur={queue_ms:.3},load;dur={:.3},parse;dur={:.3},assemble;dur={:.3},encode;dur={:.3},server_total;dur={server_total_ms:.3}",
        timings.load_ms, timings.parse_ms, timings.assemble_ms, timings.encode_ms
    )
}

fn timed_bytes_response(
    content_type: &'static str,
    bytes: Vec<u8>,
    queue_ms: f64,
    timings: RequestTimings,
    server_total_ms: f64,
) -> Response {
    let timing_header = format_server_timing(queue_ms, timings, server_total_ms);
    (
        [
            (header::CONTENT_TYPE, content_type.to_owned()),
            (header::CACHE_CONTROL, "no-store".to_owned()),
            (
                header::HeaderName::from_static("server-timing"),
                timing_header,
            ),
        ],
        bytes,
    )
        .into_response()
}

async fn network_view(State(state): Shared, RoutePath(scenario_id): RoutePath<String>) -> Response {
    let service = Arc::clone(&state.service);
    let entered = Instant::now();
    match tokio::task::spawn_blocking(move || {
        let queue_ms = entered.elapsed().as_secs_f64() * 1000.0;
        let (view, mut timings) = service.get_scenario_network_view_timed(&scenario_id)?;
        let t_enc = Instant::now();
        let bytes = serde_json::to_vec(&view)?;
        timings.encode_ms = t_enc.elapsed().as_secs_f64() * 1000.0;
        let total_ms = entered.elapsed().as_secs_f64() * 1000.0;
        Ok::<_, AppError>((bytes, queue_ms, timings, total_ms))
    })
    .await
    {
        Ok(Ok((bytes, queue_ms, timings, total_ms))) => {
            timed_bytes_response("application/json", bytes, queue_ms, timings, total_ms)
        }
        Ok(Err(error)) => app_error_response(error),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("workbench task failed: {error}") })),
        )
            .into_response(),
    }
}

async fn network_meta(State(state): Shared, RoutePath(scenario_id): RoutePath<String>) -> Response {
    let service = Arc::clone(&state.service);
    let entered = Instant::now();
    match tokio::task::spawn_blocking(move || {
        let queue_ms = entered.elapsed().as_secs_f64() * 1000.0;
        let (meta, mut timings) = service.get_scenario_network_meta(&scenario_id)?;
        let t_enc = Instant::now();
        let bytes = serde_json::to_vec(&meta)?;
        timings.encode_ms = t_enc.elapsed().as_secs_f64() * 1000.0;
        let total_ms = entered.elapsed().as_secs_f64() * 1000.0;
        Ok::<_, AppError>((bytes, queue_ms, timings, total_ms))
    })
    .await
    {
        Ok(Ok((bytes, queue_ms, timings, total_ms))) => {
            timed_bytes_response("application/json", bytes, queue_ms, timings, total_ms)
        }
        Ok(Err(error)) => app_error_response(error),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("workbench task failed: {error}") })),
        )
            .into_response(),
    }
}

async fn network_geometry(
    State(state): Shared,
    RoutePath(scenario_id): RoutePath<String>,
) -> Response {
    let service = Arc::clone(&state.service);
    let entered = Instant::now();
    match tokio::task::spawn_blocking(move || {
        let queue_ms = entered.elapsed().as_secs_f64() * 1000.0;
        let (bytes, timings) = service.get_scenario_network_geometry(&scenario_id)?;
        let total_ms = entered.elapsed().as_secs_f64() * 1000.0;
        Ok::<_, AppError>((bytes, queue_ms, timings, total_ms))
    })
    .await
    {
        Ok(Ok((bytes, queue_ms, timings, total_ms))) => timed_bytes_response(
            "application/octet-stream",
            bytes,
            queue_ms,
            timings,
            total_ms,
        ),
        Ok(Err(error)) => app_error_response(error),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("workbench task failed: {error}") })),
        )
            .into_response(),
    }
}

async fn result_meta(
    State(state): Shared,
    RoutePath((scenario_id, run_id)): RoutePath<(String, String)>,
) -> Response {
    let service = Arc::clone(&state.service);
    let entered = Instant::now();
    match tokio::task::spawn_blocking(move || {
        let queue_ms = entered.elapsed().as_secs_f64() * 1000.0;
        let (meta, mut timings) = service.get_run_result_meta(&scenario_id, &run_id)?;
        let t_enc = Instant::now();
        let bytes = serde_json::to_vec(&meta)?;
        timings.encode_ms = t_enc.elapsed().as_secs_f64() * 1000.0;
        let total_ms = entered.elapsed().as_secs_f64() * 1000.0;
        Ok::<_, AppError>((bytes, queue_ms, timings, total_ms))
    })
    .await
    {
        Ok(Ok((bytes, queue_ms, timings, total_ms))) => {
            timed_bytes_response("application/json", bytes, queue_ms, timings, total_ms)
        }
        Ok(Err(error)) => app_error_response(error),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("workbench task failed: {error}") })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct ResultSliceQuery {
    metric: String,
    #[serde(default)]
    start: u32,
    #[serde(default = "default_slice_count")]
    count: u32,
}

fn default_slice_count() -> u32 {
    8
}

async fn result_slice(
    State(state): Shared,
    RoutePath((scenario_id, run_id)): RoutePath<(String, String)>,
    Query(query): Query<ResultSliceQuery>,
) -> Response {
    let Ok(_permit) = Arc::clone(&state.slice_semaphore).try_acquire_owned() else {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": "result slice concurrency budget exceeded; retry after active reads complete" })),
        )
            .into_response();
    };
    let service = Arc::clone(&state.service);
    let entered = Instant::now();
    match tokio::task::spawn_blocking(move || {
        let _keep = _permit;
        let queue_ms = entered.elapsed().as_secs_f64() * 1000.0;
        let (bytes, timings) = service.get_run_result_slice(
            &scenario_id,
            &run_id,
            query.metric.trim(),
            query.start,
            query.count,
        )?;
        let total_ms = entered.elapsed().as_secs_f64() * 1000.0;
        Ok::<_, AppError>((bytes, queue_ms, timings, total_ms))
    })
    .await
    {
        Ok(Ok((bytes, queue_ms, timings, total_ms))) => timed_bytes_response(
            "application/octet-stream",
            bytes,
            queue_ms,
            timings,
            total_ms,
        ),
        Ok(Err(error)) => app_error_response(error),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("workbench task failed: {error}") })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct ResultSeriesQuery {
    metric: String,
    element: String,
}

async fn result_series(
    State(state): Shared,
    RoutePath((scenario_id, run_id)): RoutePath<(String, String)>,
    Query(query): Query<ResultSeriesQuery>,
) -> Response {
    let service = Arc::clone(&state.service);
    let entered = Instant::now();
    match tokio::task::spawn_blocking(move || {
        let queue_ms = entered.elapsed().as_secs_f64() * 1000.0;
        let (series, mut timings) = service.get_run_result_series(
            &scenario_id,
            &run_id,
            query.metric.trim(),
            query.element.trim(),
        )?;
        let t_enc = Instant::now();
        let bytes = serde_json::to_vec(&series)?;
        timings.encode_ms = t_enc.elapsed().as_secs_f64() * 1000.0;
        let total_ms = entered.elapsed().as_secs_f64() * 1000.0;
        Ok::<_, AppError>((bytes, queue_ms, timings, total_ms))
    })
    .await
    {
        Ok(Ok((bytes, queue_ms, timings, total_ms))) => {
            timed_bytes_response("application/json", bytes, queue_ms, timings, total_ms)
        }
        Ok(Err(error)) => app_error_response(error),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("workbench task failed: {error}") })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct LoopbackBenchQuery {
    bytes: usize,
}

async fn bench_loopback_bytes(Query(query): Query<LoopbackBenchQuery>) -> Response {
    const MAX_LOOPBACK_BYTES: usize = 80 * 1024 * 1024;
    if query.bytes > MAX_LOOPBACK_BYTES {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": "bytes exceeds 80 MiB loopback benchmark cap" })),
        )
            .into_response();
    }
    let entered = Instant::now();
    let payload = vec![0x5Au8; query.bytes];
    let total_ms = entered.elapsed().as_secs_f64() * 1000.0;
    timed_bytes_response(
        "application/octet-stream",
        payload,
        0.0,
        RequestTimings::default(),
        total_ms,
    )
}

#[derive(Deserialize, Default)]
struct CostQuery {
    #[serde(default)]
    default_series: Option<String>,
}

async fn scenario_cost(
    State(state): Shared,
    RoutePath(scenario_id): RoutePath<String>,
    Query(query): Query<CostQuery>,
) -> Response {
    let service = Arc::clone(&state.service);
    let series = query
        .default_series
        .filter(|value| !value.trim().is_empty());
    call(move || {
        service.estimate_scenario_cost(
            &scenario_id,
            &PipeCatalog::default(),
            series.as_deref(),
            &PriceBook::sample_reference(),
        )
    })
    .await
}

#[derive(Deserialize)]
struct PreviewAdminRequest {
    plan: PatchPlan,
    #[serde(default)]
    default_series: Option<String>,
}

async fn preview_admin(
    State(state): Shared,
    RoutePath(scenario_id): RoutePath<String>,
    Json(request): Json<PreviewAdminRequest>,
) -> Response {
    let service = Arc::clone(&state.service);
    let series = request
        .default_series
        .filter(|value| !value.trim().is_empty());
    call(move || {
        service.preview_scenario_patch(
            &scenario_id,
            &request.plan,
            &PipeCatalog::default(),
            series.as_deref(),
            &PriceBook::sample_reference(),
        )
    })
    .await
}

#[derive(Deserialize)]
struct BranchAdminRequest {
    name: String,
    scenario_type: String,
    plan: PatchPlan,
    preview: PatchPreview,
    #[serde(default)]
    notes: Option<String>,
}

async fn branch_admin(
    State(state): Shared,
    RoutePath(scenario_id): RoutePath<String>,
    Json(request): Json<BranchAdminRequest>,
) -> Response {
    let service = Arc::clone(&state.service);
    call(move || {
        let kind = crate::application::parse_scenario_type(&request.scenario_type)?;
        service.branch_scenario(
            &scenario_id,
            &request.name,
            kind,
            &request.plan,
            &request.preview,
            &PipeCatalog::default(),
            request.notes.as_deref().unwrap_or(""),
        )
    })
    .await
}

#[derive(Deserialize, Default)]
struct RunAdminRequest {
    #[serde(default)]
    timeout_seconds: Option<u64>,
    #[serde(default)]
    pda: Option<PdaConfig>,
    #[serde(default)]
    capabilities: Option<ModelCapabilities>,
    #[serde(default)]
    default_series: Option<String>,
    #[serde(default)]
    force_rerun: bool,
    #[serde(default)]
    output_plan: Option<OutputPlan>,
    #[serde(default)]
    max_output_bytes: Option<u64>,
    #[serde(default)]
    cancel_token: Option<String>,
}

async fn run_admin(
    State(state): Shared,
    RoutePath(scenario_id): RoutePath<String>,
    Json(request): Json<RunAdminRequest>,
) -> Response {
    let timeout = match request.timeout_seconds {
        None => None,
        Some(seconds @ 1..=900) => Some(std::time::Duration::from_secs(seconds)),
        Some(_) => {
            return app_error_response(AppError::InvalidInput(
                "timeout_seconds must be between 1 and 900".into(),
            ));
        }
    };
    let cancel_token = request
        .cancel_token
        .as_deref()
        .map(str::trim)
        .filter(|token| !token.is_empty());
    if cancel_token.is_some_and(|token| token.len() > MAX_CANCEL_TOKEN_LEN) {
        return app_error_response(AppError::InvalidInput(format!(
            "cancel_token must be at most {MAX_CANCEL_TOKEN_LEN} bytes"
        )));
    }
    let permit = match state.reserve_worker_with_token(cancel_token.map(str::to_owned)) {
        Ok(permit) => permit,
        Err(StatusCode::CONFLICT) => {
            return (
                StatusCode::CONFLICT,
                Json(json!({ "error": "cancel_token is already used by an active run" })),
            )
                .into_response();
        }
        Err(status) => return status.into_response(),
    };
    let cancel_flag = permit.cancel_flag();
    let service = Arc::clone(&state.service);
    call(move || {
        let _permit = permit;
        let mut options = RunOptions {
            timeout,
            pda: request.pda,
            output_plan: request.output_plan,
            max_output_bytes: request.max_output_bytes,
            ..RunOptions::default()
        };
        if let Some(capabilities) = request.capabilities {
            options.capabilities = capabilities;
        }
        options.default_series = request
            .default_series
            .filter(|value| !value.trim().is_empty());
        options.force_rerun = request.force_rerun;
        service.run_scenario_cancellable(
            &scenario_id,
            &options,
            &RuleSet::cn_gb_baseline(),
            &PriceBook::sample_reference(),
            &PipeCatalog::default(),
            Some(cancel_flag.as_ref()),
        )
    })
    .await
}

#[derive(Deserialize)]
struct CancelRunRequest {
    cancel_token: String,
}

async fn cancel_run(State(state): Shared, Json(request): Json<CancelRunRequest>) -> Response {
    let cancelled = state.cancel_run_token(&request.cancel_token);
    ([(header::CACHE_CONTROL, "no-store")], Json(cancelled)).into_response()
}

#[derive(Deserialize, Default)]
struct CompareQuery {
    #[serde(default)]
    default_series: Option<String>,
}

async fn compare_admin(
    State(state): Shared,
    RoutePath((target_scenario_id, base_scenario_id)): RoutePath<(String, String)>,
    Query(query): Query<CompareQuery>,
) -> Response {
    let service = Arc::clone(&state.service);
    let series = query
        .default_series
        .filter(|value| !value.trim().is_empty());
    call(move || {
        service.compare_scenarios(
            &base_scenario_id,
            &target_scenario_id,
            &PipeCatalog::default(),
            series.as_deref(),
            &PriceBook::sample_reference(),
        )
    })
    .await
}

#[derive(Deserialize, Default)]
struct ReportRequest {
    #[serde(default)]
    base_scenario_id: Option<String>,
    #[serde(default)]
    report_title: Option<String>,
    #[serde(default)]
    author_note: Option<String>,
    #[serde(default)]
    default_series: Option<String>,
    #[serde(default)]
    template_path: Option<String>,
    #[serde(default)]
    output_path: Option<String>,
}

fn report_options(request: &ReportRequest) -> Result<ReportExportOptions, AppError> {
    let template_path = match request
        .template_path
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(raw) => {
            let path = PathBuf::from(raw);
            storage::validate_canonical_safe_path(&path).map_err(|error| {
                AppError::InvalidInput(format!(
                    "unsafe report template_path {}: {error}",
                    path.display()
                ))
            })?;
            if !path.is_file() {
                return Err(AppError::InvalidInput(format!(
                    "report template_path {} is not a regular file",
                    path.display()
                )));
            }
            Some(path)
        }
        None => None,
    };
    Ok(ReportExportOptions {
        report_title: request
            .report_title
            .clone()
            .filter(|value| !value.trim().is_empty()),
        author_note: request.author_note.clone().unwrap_or_default(),
        default_series: request
            .default_series
            .clone()
            .filter(|value| !value.trim().is_empty()),
        render: DocxRenderOptions {
            template_path,
            ..DocxRenderOptions::default()
        },
    })
}

fn optional_id(value: &Option<String>) -> Option<&str> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

async fn report_preview(
    State(state): Shared,
    RoutePath(target_scenario_id): RoutePath<String>,
    Json(request): Json<ReportRequest>,
) -> Response {
    let service = Arc::clone(&state.service);
    call(move || {
        let options = report_options(&request)?;
        let base = optional_id(&request.base_scenario_id).map(str::to_owned);
        service.render_report_preview(
            &target_scenario_id,
            base.as_deref(),
            &PipeCatalog::default(),
            &PriceBook::sample_reference(),
            &options,
        )
    })
    .await
}

fn resolve_export_path(
    workspace_root: &str,
    output_path: Option<&str>,
    extension: &str,
) -> Result<PathBuf, AppError> {
    if let Some(raw) = output_path.map(str::trim).filter(|value| !value.is_empty()) {
        let mut path = PathBuf::from(raw);
        if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_none_or(|ext| !ext.eq_ignore_ascii_case(extension))
        {
            path.set_extension(extension);
        }
        storage::validate_canonical_safe_path(&path).map_err(|error| {
            AppError::InvalidInput(format!("unsafe output_path {}: {error}", path.display()))
        })?;
        return Ok(path);
    }
    let exports_dir = Path::new(workspace_root).join("exports");
    fs::create_dir_all(&exports_dir)?;
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    let seq = EXPORT_SEQ.fetch_add(1, Ordering::Relaxed);
    let path = exports_dir.join(format!("hydro-calc-book-{millis}-{seq}.{extension}"));
    storage::validate_canonical_safe_path(&path).map_err(|error| {
        AppError::InvalidInput(format!(
            "unsafe default output_path {}: {error}",
            path.display()
        ))
    })?;
    Ok(path)
}

async fn report_export(
    State(state): Shared,
    RoutePath(target_scenario_id): RoutePath<String>,
    Json(request): Json<ReportRequest>,
) -> Response {
    let service = Arc::clone(&state.service);
    let workspace_root = state.workspace_root.clone();
    call(move || {
        let options = report_options(&request)?;
        let base = optional_id(&request.base_scenario_id).map(str::to_owned);
        let dest = resolve_export_path(&workspace_root, request.output_path.as_deref(), "docx")?;
        let exported = service.export_report_docx(
            &target_scenario_id,
            base.as_deref(),
            &PipeCatalog::default(),
            &PriceBook::sample_reference(),
            &options,
            &dest,
        )?;
        Ok(json!({
            "docx_path": exported.artifact.docx_path.to_string_lossy(),
            "report_id": exported.view_model.metadata.report_id,
            "report_title": exported.view_model.metadata.report_title,
            "renderer_name": exported.artifact.renderer_name,
            "figure_count": exported.view_model.figures.len(),
        }))
    })
    .await
}

async fn report_export_pdf(
    State(state): Shared,
    RoutePath(target_scenario_id): RoutePath<String>,
    Json(request): Json<ReportRequest>,
) -> Response {
    let service = Arc::clone(&state.service);
    let workspace_root = state.workspace_root.clone();
    call(move || {
        let options = report_options(&request)?;
        let base = optional_id(&request.base_scenario_id).map(str::to_owned);
        let dest = resolve_export_path(&workspace_root, request.output_path.as_deref(), "pdf")?;
        let exported = service.export_report_with_renderer(
            &target_scenario_id,
            base.as_deref(),
            &PipeCatalog::default(),
            &PriceBook::sample_reference(),
            &options,
            &dest,
            &TypstPdfRenderer,
        )?;
        Ok(json!({
            "pdf_path": exported.artifact.docx_path.to_string_lossy(),
            "report_id": exported.view_model.metadata.report_id,
            "report_title": exported.view_model.metadata.report_title,
            "renderer_name": exported.artifact.renderer_name,
            "figure_count": exported.view_model.figures.len(),
        }))
    })
    .await
}

async fn compare_observations_admin(
    State(state): Shared,
    Json(request): Json<CalibrationRequest>,
) -> Response {
    let service = Arc::clone(&state.service);
    call(move || service.compare_observations(&request)).await
}

async fn optimize_admin(
    State(state): Shared,
    RoutePath(scenario_id): RoutePath<String>,
    Json(mut request): Json<OptimizationRequest>,
) -> Response {
    if request.base_scenario_id.trim().is_empty() {
        request.base_scenario_id = scenario_id.clone();
    } else if request.base_scenario_id != scenario_id {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": "base_scenario_id must match the path scenario_id" })),
        )
            .into_response();
    }
    let permit = match state.reserve_worker() {
        Ok(permit) => permit,
        Err(status) => return status.into_response(),
    };
    let service = Arc::clone(&state.service);
    call(move || {
        let _permit = permit;
        service.optimize_scenario(
            &request,
            &PipeCatalog::default(),
            &PriceBook::sample_reference(),
            &RuleSet::cn_gb_baseline(),
        )
    })
    .await
}

async fn project_exists(state: &ServerState, project_id: &str) -> Result<bool, Response> {
    let service = Arc::clone(&state.service);
    let id = project_id.to_owned();
    match tokio::task::spawn_blocking(move || service.project_exists(&id)).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(app_error_response(error)),
        Err(error) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("project lookup task failed: {error}") })),
        )
            .into_response()),
    }
}

async fn list_patches(State(state): Shared, RoutePath(project_id): RoutePath<String>) -> Response {
    match project_exists(&state, &project_id).await {
        Ok(true) => {}
        Ok(false) => return api_fallback().await,
        Err(response) => return response,
    }
    match gateway::list_pending_patches(&state, &project_id) {
        Ok(value) => ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response(),
        Err(status) => status_response(status),
    }
}

async fn reject_patch(
    State(state): Shared,
    RoutePath((project_id, handle)): RoutePath<(String, String)>,
) -> Response {
    match gateway::reject_patch(&state, &project_id, &handle) {
        Ok(value) => ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response(),
        Err(status) => status_response(status),
    }
}

fn status_response(status: StatusCode) -> Response {
    (
        status,
        Json(json!({ "error": status.canonical_reason().unwrap_or("request failed") })),
    )
        .into_response()
}

async fn memory_propose_admin(
    State(state): Shared,
    RoutePath(project_id): RoutePath<String>,
    Json(request): Json<ProjectMemoryProposalRequest>,
) -> Response {
    let service = Arc::clone(&state.service);
    call(move || service.propose_project_memory(&project_id, &request)).await
}

async fn project_evidence_list(
    State(state): Shared,
    RoutePath(project_id): RoutePath<String>,
) -> Response {
    let service = Arc::clone(&state.service);
    call(move || service.list_project_evidence(&project_id)).await
}

async fn project_evidence_import(
    State(state): Shared,
    RoutePath(project_id): RoutePath<String>,
    Json(request): Json<EvidenceImport>,
) -> Response {
    if request.project_id != project_id {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "project_id must match the path project_id" })),
        )
            .into_response();
    }
    let service = Arc::clone(&state.service);
    call(move || service.import_project_evidence(&request)).await
}

async fn project_evidence_review(
    State(state): Shared,
    RoutePath(project_id): RoutePath<String>,
    Json(request): Json<EvidenceReview>,
) -> Response {
    if request.project_id != project_id {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "project_id must match the path project_id" })),
        )
            .into_response();
    }
    let service = Arc::clone(&state.service);
    call(move || service.review_project_evidence(&request)).await
}

fn standards_status_value(path: &Path) -> Value {
    let pack_path = path.to_string_lossy().into_owned();
    match StandardKnowledgePack::open_read_only(path) {
        Ok(pack) => json!({
            "status": PackStatus::Ready.as_str(),
            "detail": Value::Null,
            "pack_path": pack_path,
            "manifest": pack.manifest(),
        }),
        Err(KnowledgeError::NotInstalled) => json!({
            "status": PackStatus::NotInstalled.as_str(),
            "detail": "standards knowledge pack is not installed",
            "pack_path": pack_path,
            "manifest": Value::Null,
        }),
        Err(error) => json!({
            "status": "Corrupted",
            "detail": error.to_string(),
            "pack_path": pack_path,
            "manifest": Value::Null,
        }),
    }
}

async fn standards_status(State(state): Shared) -> Response {
    let path = PathBuf::from(&state.workspace_root).join(KNOWLEDGE_PACK_FILENAME);
    match tokio::task::spawn_blocking(move || standards_status_value(&path)).await {
        Ok(value) => ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("standards status task failed: {error}") })),
        )
            .into_response(),
    }
}

fn atomic_replace_file(tmp: &Path, target: &Path) -> io::Result<()> {
    match fs::rename(tmp, target) {
        Ok(()) => Ok(()),
        Err(first_error) => {
            match fs::remove_file(target) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(_) => return Err(first_error),
            }
            fs::rename(tmp, target)
        }
    }
}

async fn install_sample_pack(State(state): Shared) -> Response {
    let workspace_root = PathBuf::from(&state.workspace_root);
    let result = tokio::task::spawn_blocking(move || -> Result<Value, AppError> {
        fs::create_dir_all(&workspace_root)?;
        let target = workspace_root.join(KNOWLEDGE_PACK_FILENAME);
        let seq = PACK_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = workspace_root.join(format!(
            ".{KNOWLEDGE_PACK_FILENAME}.{}.{}.tmp",
            std::process::id(),
            seq
        ));
        let _ = fs::remove_file(&tmp);
        if let Err(error) = build_sample_standards_pack(&tmp) {
            let _ = fs::remove_file(&tmp);
            return Err(AppError::InvalidInput(format!(
                "failed to build sample standards pack: {error}"
            )));
        }
        if let Err(error) = StandardKnowledgePack::open_read_only(&tmp) {
            let _ = fs::remove_file(&tmp);
            return Err(AppError::InvalidInput(format!(
                "built sample standards pack failed validation: {error}"
            )));
        }
        if let Err(error) = atomic_replace_file(&tmp, &target) {
            let _ = fs::remove_file(&tmp);
            return Err(AppError::Io(error));
        }
        Ok(standards_status_value(&target))
    })
    .await;
    match result {
        Ok(Ok(value)) => ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response(),
        Ok(Err(error)) => app_error_response(error),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("standards pack install task failed: {error}") })),
        )
            .into_response(),
    }
}

pub(super) fn admin() -> Router<Arc<ServerState>> {
    Router::new()
        .route("/api/v1/projects", get(list_projects).post(create_project))
        .route(
            "/api/v1/projects/:project_id/scenarios/tree",
            get(scenario_tree),
        )
        .route(
            "/api/v1/scenarios/:scenario_id/network-view",
            get(network_view),
        )
        .route(
            "/api/v1/scenarios/:scenario_id/network-meta",
            get(network_meta),
        )
        .route(
            "/api/v1/scenarios/:scenario_id/network-geometry",
            get(network_geometry),
        )
        .route(
            "/api/v1/scenarios/:scenario_id/runs/:run_id/result-meta",
            get(result_meta),
        )
        .route(
            "/api/v1/scenarios/:scenario_id/runs/:run_id/result-slice",
            get(result_slice),
        )
        .route(
            "/api/v1/scenarios/:scenario_id/runs/:run_id/result-series",
            get(result_series),
        )
        .route("/api/v1/bench/loopback-bytes", get(bench_loopback_bytes))
        .route("/api/v1/scenarios/:scenario_id/cost", get(scenario_cost))
        .route(
            "/api/v1/scenarios/:scenario_id/preview-admin",
            post(preview_admin),
        )
        .route(
            "/api/v1/scenarios/:scenario_id/branch-admin",
            post(branch_admin),
        )
        .route("/api/v1/scenarios/:scenario_id/run-admin", post(run_admin))
        .route("/api/v1/runs/cancel", post(cancel_run))
        .route(
            "/api/v1/scenarios/:scenario_id/optimize-admin",
            post(optimize_admin),
        )
        .route(
            "/api/v1/scenarios/:target_scenario_id/compare-admin/:base_scenario_id",
            get(compare_admin),
        )
        .route(
            "/api/v1/scenarios/:target_scenario_id/report/preview",
            post(report_preview),
        )
        .route(
            "/api/v1/scenarios/:target_scenario_id/report/export",
            post(report_export),
        )
        .route(
            "/api/v1/scenarios/:target_scenario_id/report/export-pdf",
            post(report_export_pdf),
        )
        .route(
            "/api/v1/calibration/compare-observations",
            post(compare_observations_admin),
        )
        .route("/api/v1/projects/:project_id/patches", get(list_patches))
        .route(
            "/api/v1/projects/:project_id/patches/:handle/reject",
            post(reject_patch),
        )
        .route(
            "/api/v1/projects/:project_id/memory/propose-admin",
            post(memory_propose_admin),
        )
        .route(
            "/api/v1/projects/:project_id/evidence",
            get(project_evidence_list),
        )
        .route(
            "/api/v1/projects/:project_id/evidence/import",
            post(project_evidence_import),
        )
        .route(
            "/api/v1/projects/:project_id/evidence/review",
            post(project_evidence_review),
        )
        .route("/api/v1/standards/status", get(standards_status))
        .route(
            "/api/v1/standards/pack/install-sample",
            post(install_sample_pack),
        )
}
