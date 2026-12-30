//! Phase 0D2 HydroGraph IR Import REST endpoints (`/api/v1/imports/...`).
//!
//! Mounted under workspace-owner bearer auth in `server.rs`. Enforces bounded concurrency
//! (429), strict revision CAS (409), safety budget enforcement (413/403), and binary HWG1
//! draft geometry streaming (`application/octet-stream`).

use super::*;
use crate::application::import_session::{
    AddImportSourceRequest, ApplyRepairsRequest, CommitImportRequest, CreateImportSessionRequest,
    ImportIssuesQuery, PreviewExportRequest, PreviewRepairsRequest, ReviewDependenciesRequest,
    RevisionRequest, SetImportCrsRequest, SetImportMappingRequest,
};
use axum::routing::{delete, get, post, put};
use serde_json::json;
use std::sync::OnceLock;
use tokio::sync::Semaphore;

type Shared = State<Arc<ServerState>>;

const MAX_CONCURRENT_IMPORT_OPS: usize = 8;

fn import_semaphore() -> &'static Semaphore {
    static SEM: OnceLock<Semaphore> = OnceLock::new();
    SEM.get_or_init(|| Semaphore::new(MAX_CONCURRENT_IMPORT_OPS))
}

fn import_error_response(error: AppError) -> Response {
    let (status, code) = match &error {
        AppError::InvalidInput(_) => (StatusCode::BAD_REQUEST, "IMPORT_BAD_REQUEST"),
        AppError::Forbidden(_) => (StatusCode::FORBIDDEN, "IMPORT_FORBIDDEN"),
        AppError::NotFound(_) => (StatusCode::NOT_FOUND, "IMPORT_NOT_FOUND"),
        AppError::Conflict(_) => (StatusCode::CONFLICT, "IMPORT_CONFLICT"),
        AppError::PayloadTooLarge(_) => (StatusCode::PAYLOAD_TOO_LARGE, "IMPORT_BUDGET_EXCEEDED"),
        AppError::ValidationBlocked(_) | AppError::Domain(_) => {
            (StatusCode::UNPROCESSABLE_ENTITY, "IMPORT_ENGINEERING_BLOCK")
        }
        AppError::TooManyRequests(_) => (StatusCode::TOO_MANY_REQUESTS, "IMPORT_RATE_LIMITED"),
        _ => (StatusCode::INTERNAL_SERVER_ERROR, "IMPORT_INTERNAL_ERROR"),
    };
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "code": code,
            "error": error.to_string(),
        })),
    )
        .into_response()
}

async fn run_import_json<T, F>(work: F) -> Response
where
    T: Serialize + Send + 'static,
    F: FnOnce() -> Result<T, AppError> + Send + 'static,
{
    let Ok(_permit) = import_semaphore().try_acquire() else {
        return import_error_response(AppError::TooManyRequests(
            "导入并发处理容量已满，请稍后重试".into(),
        ));
    };
    match tokio::task::spawn_blocking(work).await {
        Ok(Ok(value)) => ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response(),
        Ok(Err(err)) => import_error_response(err),
        Err(err) => {
            import_error_response(AppError::InvalidInput(format!("导入任务执行中断: {err}")))
        }
    }
}

async fn create_session(
    State(state): Shared,
    Json(req): Json<CreateImportSessionRequest>,
) -> Response {
    let service = Arc::clone(&state.service);
    run_import_json(move || service.create_import_session(&req)).await
}

async fn add_source(
    State(state): Shared,
    RoutePath(id): RoutePath<String>,
    Json(req): Json<AddImportSourceRequest>,
) -> Response {
    let service = Arc::clone(&state.service);
    run_import_json(move || service.add_import_source(&id, &req)).await
}

async fn get_status(State(state): Shared, RoutePath(id): RoutePath<String>) -> Response {
    let service = Arc::clone(&state.service);
    run_import_json(move || service.get_import_status(&id)).await
}

async fn list_layers(State(state): Shared, RoutePath(id): RoutePath<String>) -> Response {
    let service = Arc::clone(&state.service);
    run_import_json(move || service.list_import_layers(&id)).await
}

async fn set_mapping(
    State(state): Shared,
    RoutePath(id): RoutePath<String>,
    Json(req): Json<SetImportMappingRequest>,
) -> Response {
    let service = Arc::clone(&state.service);
    run_import_json(move || service.set_import_mapping(&id, &req)).await
}

async fn set_crs(
    State(state): Shared,
    RoutePath(id): RoutePath<String>,
    Json(req): Json<SetImportCrsRequest>,
) -> Response {
    let service = Arc::clone(&state.service);
    run_import_json(move || service.set_import_crs(&id, &req)).await
}

async fn analyze(
    State(state): Shared,
    RoutePath(id): RoutePath<String>,
    Json(req): Json<RevisionRequest>,
) -> Response {
    let service = Arc::clone(&state.service);
    run_import_json(move || service.analyze_import(&id, req.expected_revision)).await
}

async fn list_issues(
    State(state): Shared,
    RoutePath(id): RoutePath<String>,
    Query(query): Query<ImportIssuesQuery>,
) -> Response {
    let service = Arc::clone(&state.service);
    run_import_json(move || service.list_import_issues(&id, &query)).await
}

async fn get_geometry(State(state): Shared, RoutePath(id): RoutePath<String>) -> Response {
    let Ok(_permit) = import_semaphore().try_acquire() else {
        return import_error_response(AppError::TooManyRequests("导入几何请求并发容量已满".into()));
    };
    let service = Arc::clone(&state.service);
    match tokio::task::spawn_blocking(move || service.get_import_geometry(&id)).await {
        Ok(Ok(bytes)) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "application/octet-stream"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            bytes,
        )
            .into_response(),
        Ok(Err(err)) => import_error_response(err),
        Err(err) => {
            import_error_response(AppError::InvalidInput(format!("导入几何读取失败: {err}")))
        }
    }
}

async fn preview_repairs(
    State(state): Shared,
    RoutePath(id): RoutePath<String>,
    Json(req): Json<PreviewRepairsRequest>,
) -> Response {
    let service = Arc::clone(&state.service);
    run_import_json(move || service.preview_import_repairs(&id, &req)).await
}

async fn apply_repairs(
    State(state): Shared,
    RoutePath(id): RoutePath<String>,
    Json(req): Json<ApplyRepairsRequest>,
) -> Response {
    let service = Arc::clone(&state.service);
    run_import_json(move || service.apply_import_repairs(&id, &req)).await
}

async fn undo_repair(
    State(state): Shared,
    RoutePath(id): RoutePath<String>,
    Json(req): Json<RevisionRequest>,
) -> Response {
    let service = Arc::clone(&state.service);
    run_import_json(move || service.undo_import_repair(&id, req.expected_revision)).await
}

async fn list_remaps(State(state): Shared, RoutePath(id): RoutePath<String>) -> Response {
    let service = Arc::clone(&state.service);
    run_import_json(move || service.list_import_remaps(&id)).await
}

async fn review_dependencies(
    State(state): Shared,
    RoutePath(id): RoutePath<String>,
    Json(req): Json<ReviewDependenciesRequest>,
) -> Response {
    let service = Arc::clone(&state.service);
    run_import_json(move || service.review_import_dependencies(&id, &req)).await
}

async fn preview_export(
    State(state): Shared,
    RoutePath(id): RoutePath<String>,
    Json(req): Json<PreviewExportRequest>,
) -> Response {
    let service = Arc::clone(&state.service);
    run_import_json(move || service.preview_import_export(&id, &req)).await
}

async fn commit(
    State(state): Shared,
    RoutePath(id): RoutePath<String>,
    Json(req): Json<CommitImportRequest>,
) -> Response {
    let service = Arc::clone(&state.service);
    run_import_json(move || service.commit_import(&id, &req)).await
}

async fn cancel(State(state): Shared, RoutePath(id): RoutePath<String>) -> Response {
    let service = Arc::clone(&state.service);
    run_import_json(move || service.cancel_import(&id)).await
}

pub(super) fn admin() -> Router<Arc<ServerState>> {
    Router::new()
        .route("/api/v1/imports", post(create_session))
        .route("/api/v1/imports/:id/sources", post(add_source))
        .route("/api/v1/imports/:id", get(get_status).delete(cancel))
        .route("/api/v1/imports/:id/layers", get(list_layers))
        .route("/api/v1/imports/:id/mapping", put(set_mapping))
        .route("/api/v1/imports/:id/crs", put(set_crs))
        .route("/api/v1/imports/:id/analyze", post(analyze))
        .route("/api/v1/imports/:id/issues", get(list_issues))
        .route("/api/v1/imports/:id/geometry", get(get_geometry))
        .route("/api/v1/imports/:id/repairs/preview", post(preview_repairs))
        .route("/api/v1/imports/:id/repairs/apply", post(apply_repairs))
        .route("/api/v1/imports/:id/undo", post(undo_repair))
        .route("/api/v1/imports/:id/remaps", get(list_remaps))
        .route("/api/v1/imports/:id/reviews", post(review_dependencies))
        .route("/api/v1/imports/:id/export-preview", post(preview_export))
        .route("/api/v1/imports/:id/commit", post(commit))
}

#[allow(dead_code)]
fn _keep_delete_import() {
    let _ = delete(cancel);
}
