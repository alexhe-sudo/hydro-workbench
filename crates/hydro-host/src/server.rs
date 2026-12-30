//! Standalone single-writer workspace service for phase 0C1.
//!
//! The service owns one workspace through an exclusive OS-level file lock, exposes an
//! Axum control plane guarded by a per-launch bearer token, and streams persisted
//! workspace events over SSE with SQLite-backed catch-up so no event is lost across
//! disconnects, slow consumers or broadcast lag.

mod gateway;
mod import;
mod workbench;
use crate::application::{AppError, WorkspaceService};
use crate::recovery::RecoveryReport;
use crate::retention::{RetentionConfig, RetentionReport};
use crate::storage::{self, EventRecord};
use axum::extract::{Path as RoutePath, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use futures_core::Stream;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::convert::Infallible;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinHandle;

/// Protocol version advertised by `/health` and `/api/v1/status`.
pub const PROTOCOL_VERSION: &str = "0c1-v1";
/// Workspace-relative descriptor file written atomically while the server runs.
pub const SERVER_DESCRIPTOR_FILE: &str = "server.json";
/// Workspace-relative bearer token file written atomically while the server runs.
pub const SERVER_TOKEN_FILE: &str = "server.token";
/// Workspace-relative exclusive single-writer lock file.
pub const SERVER_LOCK_FILE: &str = "server.lock";

const BROADCAST_CAPACITY: usize = 1024;
const SSE_CHANNEL_CAPACITY: usize = 256;
const CATCH_UP_PAGE: usize = 500;
const DEFAULT_EVENT_LIMIT: usize = 200;
const MAX_EVENT_LIMIT: usize = 1000;
const KEEP_ALIVE_SECS: u64 = 15;

type ActiveTasks = Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>;
type CancelTokens = Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>;
/// Upper bound for a caller-supplied per-run cancel token.
pub const MAX_CANCEL_TOKEN_LEN: usize = 256;

/// Errors returned while configuring or launching the standalone server.
#[derive(Debug)]
pub enum ServerError {
    AlreadyRunning(PathBuf),
    BindForbidden(SocketAddr),
    InvalidConfig(String),
    App(AppError),
    Io(io::Error),
    Serialization(serde_json::Error),
}

impl fmt::Display for ServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyRunning(path) => write!(
                f,
                "workspace already has a running hydro-server (lock held: {})",
                path.display()
            ),
            Self::BindForbidden(addr) => write!(
                f,
                "refusing to bind non-loopback address {addr} without allow_lan/--allow-lan"
            ),
            Self::InvalidConfig(message) => write!(f, "invalid configuration: {message}"),
            Self::App(error) => write!(f, "application error: {error}"),
            Self::Io(error) => write!(f, "I/O error: {error}"),
            Self::Serialization(error) => write!(f, "serialization error: {error}"),
        }
    }
}

impl std::error::Error for ServerError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::App(error) => Some(error),
            Self::Io(error) => Some(error),
            Self::Serialization(error) => Some(error),
            _ => None,
        }
    }
}

impl From<AppError> for ServerError {
    fn from(error: AppError) -> Self {
        Self::App(error)
    }
}

impl From<io::Error> for ServerError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for ServerError {
    fn from(error: serde_json::Error) -> Self {
        Self::Serialization(error)
    }
}

/// Zero-`unsafe` exclusive OS lock over `<workspace_root>/server.lock`.
///
/// On Windows the lock file is opened with `share_mode(0)` so any second attempt to
/// open it (from this process or another) fails with `ERROR_SHARING_VIOLATION`.
pub struct WorkspaceLock {
    path: PathBuf,
    _file: File,
}

impl WorkspaceLock {
    /// Acquires the single-writer lock for `workspace_root`.
    pub fn acquire(workspace_root: &Path) -> Result<Self, ServerError> {
        let path = workspace_root.join(SERVER_LOCK_FILE);
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(0);
        }
        match options.open(&path) {
            Ok(mut file) => {
                let _ = file.set_len(0);
                let _ = writeln!(file, "{}", std::process::id());
                let _ = file.flush();
                Ok(Self { path, _file: file })
            }
            Err(error) if is_sharing_violation(&error) => Err(ServerError::AlreadyRunning(path)),
            Err(error) => Err(ServerError::Io(error)),
        }
    }

    /// Path of the lock file held by this guard.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

fn is_sharing_violation(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(32 | 33))
}

/// Configuration for [`start_server`].
#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub workspace_root: PathBuf,
    pub worker_path: PathBuf,
    pub bind_addr: SocketAddr,
    pub allow_lan: bool,
    pub max_concurrency: usize,
    pub retention: RetentionConfig,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            workspace_root: PathBuf::new(),
            worker_path: PathBuf::new(),
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            allow_lan: false,
            max_concurrency: 2,
            retention: RetentionConfig::default(),
        }
    }
}

/// Discovery descriptor written to `<workspace_root>/server.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerDescriptor {
    pub pid: u32,
    pub listen_addr: String,
    pub protocol_version: String,
    pub started_at: i64,
    pub workspace_root: String,
    pub token_file: String,
}

struct StartupGuard {
    workspace_root: PathBuf,
    lock: Option<WorkspaceLock>,
    armed: bool,
}

impl StartupGuard {
    fn new(workspace_root: PathBuf, lock: WorkspaceLock) -> Self {
        Self {
            workspace_root,
            lock: Some(lock),
            armed: true,
        }
    }

    fn disarm(&mut self) -> Option<WorkspaceLock> {
        self.armed = false;
        self.lock.take()
    }
}

impl Drop for StartupGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = remove_if_exists(&self.workspace_root.join(SERVER_DESCRIPTOR_FILE));
            let _ = remove_if_exists(&self.workspace_root.join(SERVER_TOKEN_FILE));
            self.lock.take();
        }
    }
}

struct RunningResources {
    workspace_root: PathBuf,
    lock: Option<Arc<WorkspaceLock>>,
}

fn finalize_shutdown(
    resources: &Mutex<RunningResources>,
    active_tasks: &Mutex<HashMap<String, Arc<AtomicBool>>>,
    cancel_tokens: &Mutex<HashMap<String, Arc<AtomicBool>>>,
) {
    if let Ok(tasks) = active_tasks.lock() {
        for flag in tasks.values() {
            flag.store(true, Ordering::Release);
        }
    }
    if let Ok(mut tokens) = cancel_tokens.lock() {
        tokens.clear();
    }
    if let Ok(mut guard) = resources.lock()
        && guard.lock.is_some()
    {
        let _ = remove_if_exists(&guard.workspace_root.join(SERVER_DESCRIPTOR_FILE));
        let _ = remove_if_exists(&guard.workspace_root.join(SERVER_TOKEN_FILE));
        guard.lock.take();
    }
}

struct ProjectReadGrant {
    token: String,
    expires: std::time::Instant,
}

/// A synchronous run or optimization occupies the same worker capacity as an
/// asynchronous job. Keep the permit inside the blocking closure on disconnect.
struct WorkerPermit {
    tasks: ActiveTasks,
    id: String,
    flag: Arc<AtomicBool>,
    cancel_tokens: CancelTokens,
    token: Option<String>,
}

impl WorkerPermit {
    fn cancel_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.flag)
    }
}

impl Drop for WorkerPermit {
    fn drop(&mut self) {
        if let Ok(mut tasks) = self.tasks.lock() {
            tasks.remove(&self.id);
        }
        if let Some(token) = self.token.as_deref()
            && let Ok(mut tokens) = self.cancel_tokens.lock()
            && tokens
                .get(token)
                .is_some_and(|flag| Arc::ptr_eq(flag, &self.flag))
        {
            tokens.remove(token);
        }
    }
}

impl ServerState {
    fn reserve_worker(&self) -> Result<WorkerPermit, StatusCode> {
        self.reserve_worker_with_token(None)
    }

    /// Reserves one worker slot and, when `token` is present, binds it to a
    /// unique active-run cancel token. Duplicate active tokens are rejected so
    /// a cancellation can never target a different run that reused the token.
    fn reserve_worker_with_token(&self, token: Option<String>) -> Result<WorkerPermit, StatusCode> {
        let id = generate_token().map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let mut tasks = self
            .active_tasks
            .lock()
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        if *self.shutdown_tx.borrow() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        if tasks.len() >= self.max_concurrency {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        let flag = Arc::new(AtomicBool::new(false));
        if let Some(token) = token.as_deref() {
            let mut tokens = self
                .cancel_tokens
                .lock()
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            if tokens.contains_key(token) {
                return Err(StatusCode::CONFLICT);
            }
            tokens.insert(token.to_owned(), Arc::clone(&flag));
        }
        tasks.insert(id.clone(), Arc::clone(&flag));
        Ok(WorkerPermit {
            tasks: Arc::clone(&self.active_tasks),
            id,
            flag,
            cancel_tokens: Arc::clone(&self.cancel_tokens),
            token,
        })
    }

    /// Requests cancellation for the active run bound to `token` without
    /// waiting for the worker to stop. Unknown, finished or invalid tokens
    /// return `false` and affect no other run.
    fn cancel_run_token(&self, token: &str) -> bool {
        let token = token.trim();
        if token.is_empty() || token.len() > MAX_CANCEL_TOKEN_LEN {
            return false;
        }
        let Ok(tokens) = self.cancel_tokens.lock() else {
            return false;
        };
        let Some(flag) = tokens.get(token) else {
            return false;
        };
        flag.store(true, Ordering::Release);
        true
    }
}

struct ServerState {
    gateway: gateway::Gateway,
    _writer: Arc<WorkspaceLock>,
    read_grants: Mutex<HashMap<String, ProjectReadGrant>>,
    service: Arc<WorkspaceService>,
    token: String,
    pid: u32,
    started_at: i64,
    workspace_root: String,
    worker_path: PathBuf,
    max_concurrency: usize,
    slice_semaphore: Arc<tokio::sync::Semaphore>,
    startup_recovery: RecoveryReport,
    active_tasks: ActiveTasks,
    cancel_tokens: CancelTokens,
    broadcast_tx: broadcast::Sender<EventRecord>,
    shutdown_tx: watch::Sender<bool>,
}

/// A running standalone server.
pub struct RunningServer {
    local_addr: SocketAddr,
    token: String,
    service: Arc<WorkspaceService>,
    state: Arc<ServerState>,
    shutdown_tx: watch::Sender<bool>,
    startup_recovery: RecoveryReport,
    resources: Arc<Mutex<RunningResources>>,
    task: Option<JoinHandle<()>>,
}

impl RunningServer {
    /// Actual bound listen address (resolves `:0` ephemeral ports).
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Per-launch bearer token.
    #[must_use]
    pub fn token(&self) -> &str {
        &self.token
    }

    /// Owner-side launch path. The proxy only receives this project grant.
    pub async fn issue_project_read_token(&self, project: &str) -> Result<String, StatusCode> {
        grant_read(&self.state, project).await
    }

    /// Shared workspace service used by the control plane.
    #[must_use]
    pub fn service(&self) -> Arc<WorkspaceService> {
        Arc::clone(&self.service)
    }

    /// Recovery report produced during startup.
    #[must_use]
    pub fn startup_recovery(&self) -> RecoveryReport {
        self.startup_recovery.clone()
    }

    /// Requests a graceful shutdown. Idempotent.
    pub fn trigger_shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    /// A watch receiver that becomes `true` once shutdown has been requested.
    #[must_use]
    pub fn shutdown_receiver(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    /// Triggers shutdown if needed, waits for the HTTP task to stop, then completes
    /// cleanup (cancel flags, descriptor/token removal, lock release).
    pub async fn wait(mut self) {
        self.trigger_shutdown();
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
        finalize_shutdown(
            &self.resources,
            &self.state.active_tasks,
            &self.state.cancel_tokens,
        );
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(task) = self.task.take() {
            task.abort();
        }
        finalize_shutdown(
            &self.resources,
            &self.state.active_tasks,
            &self.state.cancel_tokens,
        );
    }
}

/// Starts the standalone service with the given configuration.
pub async fn start_server(config: ServerConfig) -> Result<RunningServer, ServerError> {
    if config.max_concurrency < 1 {
        return Err(ServerError::InvalidConfig(
            "max_concurrency must be >= 1".to_owned(),
        ));
    }
    if !config.allow_lan && !config.bind_addr.ip().is_loopback() {
        return Err(ServerError::BindForbidden(config.bind_addr));
    }
    storage::validate_canonical_safe_path(&config.workspace_root).map_err(|error| {
        ServerError::InvalidConfig(format!(
            "unsafe workspace_root {}: {error}",
            config.workspace_root.display()
        ))
    })?;
    storage::validate_canonical_safe_path(&config.worker_path).map_err(|error| {
        ServerError::InvalidConfig(format!(
            "unsafe worker_path {}: {error}",
            config.worker_path.display()
        ))
    })?;

    fs::create_dir_all(&config.workspace_root)?;
    let workspace_root = fs::canonicalize(&config.workspace_root)?;

    let lock = WorkspaceLock::acquire(&workspace_root)?;
    let mut startup_guard = StartupGuard::new(workspace_root.clone(), lock);

    let token = generate_token()?;
    atomic_write(&workspace_root.join(SERVER_TOKEN_FILE), token.as_bytes())?;

    let (broadcast_tx, _) = broadcast::channel::<EventRecord>(BROADCAST_CAPACITY);
    let service = Arc::new(WorkspaceService::open(
        &workspace_root,
        config.worker_path.clone(),
    )?);
    service.set_retention_config(config.retention.clone())?;
    let sink_tx = broadcast_tx.clone();
    service.set_event_sink(Some(Arc::new(move |event: EventRecord| {
        let _ = sink_tx.send(event);
    })))?;

    let startup_recovery = service.recover_workspace()?;

    let listener = tokio::net::TcpListener::bind(config.bind_addr)
        .await
        .map_err(ServerError::Io)?;
    let local_addr = listener.local_addr().map_err(ServerError::Io)?;

    let started_at = unix_seconds();
    let pid = std::process::id();
    let workspace_root_text = workspace_root.to_string_lossy().into_owned();
    let descriptor = ServerDescriptor {
        pid,
        listen_addr: local_addr.to_string(),
        protocol_version: PROTOCOL_VERSION.to_owned(),
        started_at,
        workspace_root: workspace_root_text.clone(),
        token_file: SERVER_TOKEN_FILE.to_owned(),
    };
    let descriptor_json = serde_json::to_vec_pretty(&descriptor)?;
    atomic_write(
        &workspace_root.join(SERVER_DESCRIPTOR_FILE),
        &descriptor_json,
    )?;

    let (shutdown_tx, _) = watch::channel(false);
    let active_tasks: ActiveTasks = Arc::new(Mutex::new(HashMap::new()));
    let cancel_tokens: CancelTokens = Arc::new(Mutex::new(HashMap::new()));
    let writer = Arc::new(
        startup_guard
            .disarm()
            .ok_or_else(|| ServerError::InvalidConfig("missing workspace lock".into()))?,
    );
    let state = Arc::new(ServerState {
        gateway: gateway::Gateway::default(),
        _writer: writer.clone(),
        read_grants: Mutex::new(HashMap::new()),
        service: Arc::clone(&service),
        token: token.clone(),
        pid,
        started_at,
        workspace_root: workspace_root_text,
        worker_path: config.worker_path.clone(),
        max_concurrency: config.max_concurrency,
        slice_semaphore: Arc::new(tokio::sync::Semaphore::new(
            crate::result_store::MAX_CONCURRENT_SLICE_REQUESTS,
        )),
        startup_recovery: startup_recovery.clone(),
        active_tasks: Arc::clone(&active_tasks),
        cancel_tokens: Arc::clone(&cancel_tokens),
        broadcast_tx,
        shutdown_tx: shutdown_tx.clone(),
    });
    let router = build_router(Arc::clone(&state));

    let resources = Arc::new(Mutex::new(RunningResources {
        workspace_root,
        lock: Some(writer),
    }));
    let mut graceful_rx = shutdown_tx.subscribe();
    let server = axum::serve(listener, router).with_graceful_shutdown(async move {
        wait_for_shutdown(&mut graceful_rx).await;
    });
    let task_resources = Arc::clone(&resources);
    let task_active = Arc::clone(&active_tasks);
    let task_cancel_tokens = Arc::clone(&cancel_tokens);
    let task = tokio::spawn(async move {
        if let Err(error) = server.await {
            eprintln!("hydro-server: HTTP server error: {error}");
        }
        if let Ok(tasks) = task_active.lock() {
            for flag in tasks.values() {
                flag.store(true, Ordering::Release);
            }
        }
        while task_active.lock().is_ok_and(|tasks| !tasks.is_empty()) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        finalize_shutdown(&task_resources, &task_active, &task_cancel_tokens);
    });

    Ok(RunningServer {
        local_addr,
        token,
        service,
        state,
        shutdown_tx,
        startup_recovery,
        resources,
        task: Some(task),
    })
}

fn generate_token() -> Result<String, ServerError> {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes).map_err(|error| {
        ServerError::InvalidConfig(format!("OS randomness unavailable: {error}"))
    })?;
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut token = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        token.push(char::from(HEX[usize::from(byte >> 4)]));
        token.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    Ok(token)
}

fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "path has no parent directory")
    })?;
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("file");
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{name}.{}.{}.tmp", std::process::id(), seq));
    fs::write(&tmp, bytes)?;
    match fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(first_error) => {
            // Windows rename does not replace an existing destination file.
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(_) => {
                    let _ = fs::remove_file(&tmp);
                    return Err(first_error);
                }
            }
            match fs::rename(&tmp, path) {
                Ok(()) => Ok(()),
                Err(error) => {
                    let _ = fs::remove_file(&tmp);
                    Err(error)
                }
            }
        }
    }
}

fn remove_if_exists(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn unix_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

async fn wait_for_shutdown(rx: &mut watch::Receiver<bool>) {
    loop {
        let done = *rx.borrow_and_update();
        if done {
            return;
        }
        if rx.changed().await.is_err() {
            return;
        }
    }
}

fn build_router(state: Arc<ServerState>) -> Router {
    let api = gateway::admin()
        .merge(workbench::admin())
        .merge(import::admin())
        .route(
            "/api/v1/projects/:project_id/read-token",
            post(issue_read_token).delete(revoke_read_token),
        )
        .route("/api/v1/status", get(status_handler))
        .route("/api/v1/events", get(events_handler))
        .route("/api/v1/events/stream", get(stream_handler))
        .route("/api/v1/recovery", post(recovery_handler))
        .route("/api/v1/retention/enforce", post(retention_handler))
        .route("/api/v1/shutdown", post(shutdown_handler))
        .route("/api/v1/*rest", any(api_fallback))
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            require_auth,
        ));
    Router::new()
        .route("/health", get(health_handler))
        .merge(api)
        .merge(gateway::routes())
        // These handlers also accept a restricted project token. The control
        // plane above continues to require the workspace owner token.
        .route(
            "/api/v1/projects/:project_id/runs/:run_id/bottlenecks",
            get(bottlenecks_handler),
        )
        .route(
            "/api/v1/projects/:project_id/runs/:run_id/rules/:rule_id",
            get(rule_handler),
        )
        .route(
            "/api/v1/projects/:project_id/runs/:run_id/rules/:rule_id/evidence",
            get(gateway::evidence_any),
        )
        .with_state(state)
}

async fn health_handler() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "ok": true,
        "service": "hydro-server",
        "version": crate::VERSION,
        "protocol_version": PROTOCOL_VERSION,
    }))
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    let mut diff = u8::from(left.len() != right.len());
    let len = left.len().max(right.len());
    for index in 0..len {
        let a = left.get(index).copied().unwrap_or(0);
        let b = right.get(index).copied().unwrap_or(0);
        diff |= a ^ b;
    }
    diff == 0
}

async fn require_auth(
    State(state): State<Arc<ServerState>>,
    request: Request,
    next: Next,
) -> Response {
    let authorized = bearer_matches(request.headers(), &state.token);
    if authorized {
        next.run(request).await
    } else {
        let mut response = (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "unauthorized" })),
        )
            .into_response();
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        response
    }
}

fn bearer_matches(headers: &HeaderMap, token: &str) -> bool {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|presented| constant_time_eq(presented.as_bytes(), token.as_bytes()))
}

const READ_TTL: Duration = Duration::from_secs(3600);

async fn grant_read(state: &ServerState, project: &str) -> Result<String, StatusCode> {
    let service = Arc::clone(&state.service);
    let id = project.to_owned();
    match tokio::task::spawn_blocking(move || service.project_exists(&id)).await {
        Ok(Ok(true)) => {}
        Ok(Ok(false)) => return Err(StatusCode::NOT_FOUND),
        _ => return Err(StatusCode::INTERNAL_SERVER_ERROR),
    }
    let token = generate_token().map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let mut grants = state
        .read_grants
        .lock()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    grants.insert(
        project.to_owned(),
        ProjectReadGrant {
            token: token.clone(),
            expires: std::time::Instant::now() + READ_TTL,
        },
    );
    Ok(token)
}

async fn issue_read_token(
    State(state): State<Arc<ServerState>>,
    RoutePath(project): RoutePath<String>,
) -> Response {
    let token = match grant_read(&state, &project).await {
        Ok(token) => token,
        Err(StatusCode::NOT_FOUND) => return api_fallback().await,
        Err(status) => return status.into_response(),
    };
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(serde_json::json!({
            "project_id": project, "token":token, "expires_in_seconds": READ_TTL.as_secs()
        })),
    )
        .into_response()
}

async fn revoke_read_token(
    State(state): State<Arc<ServerState>>,
    RoutePath(project): RoutePath<String>,
) -> StatusCode {
    let Ok(mut grants) = state.read_grants.lock() else {
        return StatusCode::INTERNAL_SERVER_ERROR;
    };
    grants.remove(&project);
    StatusCode::NO_CONTENT
}

async fn bottlenecks_handler(
    State(state): State<Arc<ServerState>>,
    RoutePath((project, run)): RoutePath<(String, String)>,
    headers: HeaderMap,
) -> Response {
    read_outcomes(state, headers, project, run, None).await
}

async fn rule_handler(
    State(state): State<Arc<ServerState>>,
    RoutePath((project, run, rule)): RoutePath<(String, String, String)>,
    headers: HeaderMap,
) -> Response {
    read_outcomes(state, headers, project, run, Some(rule)).await
}

fn reader_authorized(state: &ServerState, project: &str, headers: &HeaderMap) -> bool {
    state.read_grants.lock().is_ok_and(|grants| {
        grants.get(project).is_some_and(|grant| {
            grant.expires > std::time::Instant::now() && bearer_matches(headers, &grant.token)
        })
    })
}

async fn read_outcomes(
    state: Arc<ServerState>,
    headers: HeaderMap,
    project: String,
    run: String,
    rule: Option<String>,
) -> Response {
    if !bearer_matches(&headers, &state.token) {
        let granted = reader_authorized(&state, &project, &headers);
        if !granted && !gateway::authorized(&state, &project, &headers) {
            return (
                StatusCode::UNAUTHORIZED,
                [(header::WWW_AUTHENTICATE, "Bearer")],
            )
                .into_response();
        }
    }
    match tokio::task::spawn_blocking(move || {
        state
            .service
            .query_bottlenecks(&project, &run, rule.as_deref())
    })
    .await
    {
        Ok(Ok(Some(summary))) => {
            ([(header::CACHE_CONTROL, "no-store")], Json(summary)).into_response()
        }
        Ok(Ok(None)) => api_fallback().await,
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn api_fallback() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(serde_json::json!({ "error": "not found" })),
    )
        .into_response()
}

fn internal_error(error: AppError) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({ "error": error.to_string() })),
    )
        .into_response()
}

async fn status_handler(State(state): State<Arc<ServerState>>) -> Response {
    let latest_event_id = match state.service.latest_event_id() {
        Ok(value) => value,
        Err(error) => return internal_error(error),
    };
    let active_tasks = state
        .active_tasks
        .lock()
        .map(|tasks| tasks.len())
        .unwrap_or(0)
        .max(state.service.active_run_count());
    Json(StatusSnapshot {
        pid: state.pid,
        version: crate::VERSION.to_owned(),
        protocol_version: PROTOCOL_VERSION.to_owned(),
        started_at: state.started_at,
        workspace_root: state.workspace_root.clone(),
        worker_ready: state.worker_path.is_file(),
        latest_event_id,
        active_tasks,
        max_concurrency: state.max_concurrency,
        startup_recovery: state.startup_recovery.clone(),
    })
    .into_response()
}

#[derive(Debug, Deserialize)]
struct EventsQuery {
    after_event_id: Option<i64>,
    after_seq: Option<i64>,
    project_id: Option<String>,
    limit: Option<usize>,
}

fn normalize_project_id(project_id: Option<&str>) -> Option<String> {
    project_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

async fn events_handler(
    State(state): State<Arc<ServerState>>,
    Query(query): Query<EventsQuery>,
) -> Response {
    let after_event_id = query.after_event_id.or(query.after_seq).unwrap_or(0);
    let project_id = normalize_project_id(query.project_id.as_deref());
    let limit = query
        .limit
        .unwrap_or(DEFAULT_EVENT_LIMIT)
        .clamp(1, MAX_EVENT_LIMIT);
    let mut events = match state.service.list_events_after_filtered(
        after_event_id,
        project_id.as_deref(),
        limit + 1,
    ) {
        Ok(events) => events,
        Err(error) => return internal_error(error),
    };
    let has_more = events.len() > limit;
    if has_more {
        events.truncate(limit);
    }
    let latest_event_id = match state.service.latest_event_id() {
        Ok(value) => value,
        Err(error) => return internal_error(error),
    };
    Json(EventsPage {
        events,
        latest_event_id,
        has_more,
    })
    .into_response()
}

#[derive(Debug, Deserialize)]
struct StreamQuery {
    after_event_id: Option<i64>,
    after_seq: Option<i64>,
    project_id: Option<String>,
}

struct EventStream {
    rx: mpsc::Receiver<Result<Event, Infallible>>,
    shutdown_rx: watch::Receiver<bool>,
}

impl Stream for EventStream {
    type Item = Result<Event, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if *self.shutdown_rx.borrow() {
            return Poll::Ready(None);
        }
        self.rx.poll_recv(cx)
    }
}

fn sse_event(event: &EventRecord) -> Result<Event, Infallible> {
    let built = Event::default()
        .id(event.event_id.to_string())
        .event(event.event_type.clone())
        .json_data(event);
    Ok(built.unwrap_or_else(|_| {
        Event::default()
            .event("error")
            .data("failed to serialize event")
    }))
}

async fn stream_handler(
    State(state): State<Arc<ServerState>>,
    Query(query): Query<StreamQuery>,
) -> Response {
    let after_event_id = query.after_event_id.or(query.after_seq).unwrap_or(0);
    let project_id = normalize_project_id(query.project_id.as_deref());
    // Subscribe BEFORE any SQLite catch-up query so events emitted while the replay is
    // running are buffered by the broadcast receiver and deduplicated by cursor.
    let broadcast_rx = state.broadcast_tx.subscribe();
    let shutdown_rx = state.shutdown_tx.subscribe();
    let stream_shutdown_rx = state.shutdown_tx.subscribe();
    let (tx, rx) = mpsc::channel::<Result<Event, Infallible>>(SSE_CHANNEL_CAPACITY);
    tokio::spawn(run_sse_pump(
        Arc::clone(&state),
        after_event_id,
        project_id,
        broadcast_rx,
        shutdown_rx,
        tx,
    ));
    Sse::new(EventStream {
        rx,
        shutdown_rx: stream_shutdown_rx,
    })
    .keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(KEEP_ALIVE_SECS))
            .text("keep-alive"),
    )
    .into_response()
}

async fn send_sse_or_shutdown(
    tx: &mpsc::Sender<Result<Event, Infallible>>,
    shutdown_rx: &mut watch::Receiver<bool>,
    item: Result<Event, Infallible>,
) -> bool {
    tokio::select! {
        biased;
        _ = wait_for_shutdown(shutdown_rx) => false,
        result = tx.send(item) => result.is_ok(),
    }
}

async fn run_sse_pump(
    state: Arc<ServerState>,
    mut cursor: i64,
    project_id: Option<String>,
    mut broadcast_rx: broadcast::Receiver<EventRecord>,
    mut shutdown_rx: watch::Receiver<bool>,
    tx: mpsc::Sender<Result<Event, Infallible>>,
) {
    if !catch_up(
        &state,
        &mut cursor,
        project_id.as_deref(),
        &mut shutdown_rx,
        &tx,
    )
    .await
    {
        return;
    }
    loop {
        tokio::select! {
            biased;
            _ = wait_for_shutdown(&mut shutdown_rx) => break,
            message = broadcast_rx.recv() => match message {
                Ok(event) => {
                    if event.event_id <= cursor {
                        continue;
                    }
                    // Always replay from SQLite in ascending event_id order so concurrent
                    // post-commit notifications arriving out of order never drop lower IDs.
                    if !catch_up(
                        &state,
                        &mut cursor,
                        project_id.as_deref(),
                        &mut shutdown_rx,
                        &tx,
                    )
                    .await
                    {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    if !catch_up(
                        &state,
                        &mut cursor,
                        project_id.as_deref(),
                        &mut shutdown_rx,
                        &tx,
                    )
                    .await
                    {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Closed) => break,
            },
        }
    }
}

async fn catch_up(
    state: &ServerState,
    cursor: &mut i64,
    project_id: Option<&str>,
    shutdown_rx: &mut watch::Receiver<bool>,
    tx: &mpsc::Sender<Result<Event, Infallible>>,
) -> bool {
    loop {
        if *shutdown_rx.borrow() {
            return false;
        }
        let page =
            match state
                .service
                .list_events_after_filtered(*cursor, project_id, CATCH_UP_PAGE)
            {
                Ok(page) => page,
                Err(_) => return false,
            };
        let fetched = page.len();
        if fetched == 0 {
            return true;
        }
        for event in page {
            if *shutdown_rx.borrow() {
                return false;
            }
            if event.event_id <= *cursor {
                continue;
            }
            *cursor = event.event_id;
            if !send_sse_or_shutdown(tx, shutdown_rx, sse_event(&event)).await {
                return false;
            }
        }
        if fetched < CATCH_UP_PAGE {
            return true;
        }
    }
}

async fn recovery_handler(State(state): State<Arc<ServerState>>) -> Response {
    let has_active_tasks = state
        .active_tasks
        .lock()
        .map(|tasks| !tasks.is_empty())
        .unwrap_or(false);
    if has_active_tasks || state.service.active_run_count() > 0 {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "cannot run crash recovery while scenario runs are active"
            })),
        )
            .into_response();
    }
    let service = Arc::clone(&state.service);
    match tokio::task::spawn_blocking(move || service.recover_workspace()).await {
        Ok(Ok(report)) => Json(report).into_response(),
        Ok(Err(AppError::Conflict(message))) => (
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": message })),
        )
            .into_response(),
        Ok(Err(error)) => internal_error(error),
        Err(join_error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("recovery task failed: {join_error}") })),
        )
            .into_response(),
    }
}

async fn retention_handler(State(state): State<Arc<ServerState>>) -> Response {
    let service = Arc::clone(&state.service);
    match tokio::task::spawn_blocking(move || service.enforce_retention()).await {
        Ok(Ok(report)) => Json(report).into_response(),
        Ok(Err(error)) => internal_error(error),
        Err(join_error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("retention task failed: {join_error}") })),
        )
            .into_response(),
    }
}

async fn shutdown_handler(State(state): State<Arc<ServerState>>) -> impl IntoResponse {
    let _ = state.shutdown_tx.send(true);
    (
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "shutting_down": true })),
    )
}

/// Response of `GET /api/v1/events` (also useful for typed clients and tests).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventsPage {
    pub events: Vec<EventRecord>,
    pub latest_event_id: i64,
    pub has_more: bool,
}

/// Response of `GET /api/v1/status`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusSnapshot {
    pub pid: u32,
    pub version: String,
    pub protocol_version: String,
    pub started_at: i64,
    pub workspace_root: String,
    pub worker_ready: bool,
    pub latest_event_id: i64,
    pub active_tasks: usize,
    pub max_concurrency: usize,
    pub startup_recovery: RecoveryReport,
}

/// Response of `POST /api/v1/retention/enforce`.
pub type RetentionResponse = RetentionReport;

#[cfg(test)]
mod capacity_tests {
    use super::*;

    #[tokio::test]
    async fn review_0c13_sync_work_competes_with_async_jobs_and_releases_capacity() {
        let workspace = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .join(format!("permit-{}", generate_token().unwrap()));
        let running = start_server(ServerConfig {
            workspace_root: workspace.clone(),
            worker_path: std::env::current_exe().unwrap(),
            max_concurrency: 1,
            ..Default::default()
        })
        .await
        .unwrap();
        let state = &running.state;
        state
            .active_tasks
            .lock()
            .unwrap()
            .insert("async".into(), Arc::new(AtomicBool::new(false)));
        assert!(matches!(
            state.reserve_worker(),
            Err(StatusCode::TOO_MANY_REQUESTS)
        ));
        state.active_tasks.lock().unwrap().remove("async");
        let permit = state.reserve_worker().unwrap();
        assert_eq!(state.active_tasks.lock().unwrap().len(), 1);
        assert!(matches!(
            state.reserve_worker(),
            Err(StatusCode::TOO_MANY_REQUESTS)
        ));
        drop(permit);
        assert!(state.active_tasks.lock().unwrap().is_empty());
        running.trigger_shutdown();
        running.wait().await;
        fs::remove_dir_all(workspace).unwrap();
    }
}
