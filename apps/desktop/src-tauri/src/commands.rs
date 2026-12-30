use crate::state::{AppState, BootstrapInfo};
use hydro_domain::cost::CostEstimate;
use hydro_domain::evaluation::ModelCapabilities;
use hydro_domain::hydrograph::{CrsDefinition, ImportMappingConfig, RepairAction};
use hydro_domain::model::ModelKind;
use hydro_domain::patch::{PatchPlan, PatchPreview};
use hydro_domain::rules::ScenarioType;
use hydro_host::application::calibration::{CalibrationRequest, CalibrationResponse};
use hydro_host::application::evidence::{EvidenceImport, EvidenceReview, EvidenceView};
use hydro_host::application::import_session::{
    AddImportSourceRequest, AddImportSourceResponse, ApplyRepairsRequest, CancelImportResponse,
    CommitImportRequest, CreateImportSessionRequest, DependencyDecisionInput,
    ExportPreviewResponse, ImportCommitResult, ImportIssuesQuery, ImportLayersResponse,
    ImportSessionSummary, IssuePageResponse, PreviewExportRequest, PreviewRepairsRequest,
    RemapReviewResponse, RepairPreviewResponse, ReviewDependenciesRequest, SetImportCrsRequest,
    SetImportMappingRequest,
};
use hydro_host::application::{
    PatchPreviewWithCost, ProjectMemoryProposalRequest, ProjectMemoryReviewRequest,
    ProjectMemoryReviewResult, ProjectMemoryView, ReportPreviewPayload, RunResult,
    ScenarioComparison, ScenarioTreeNode,
};
use hydro_host::client::{
    ClientError, CreateProjectResponse, ExportReportPdfResponse, ExportReportResponse,
    HydroServerClient, RunAdminRequest, ServerConnectionInfo, StandardsPackStatus,
};
use hydro_host::constraints::ProjectConstraint;
use hydro_host::knowledge::{RunRuleEvidence, StandardsSearchRequest, StandardsSearchResponse};
use hydro_host::network_binary::NetworkMeta;
use hydro_host::network_view::ScenarioNetworkView;
use hydro_host::optimizer::{OptimizationRequest, OptimizationResult};
use hydro_host::protocol::PdaConfig;
use hydro_host::result_store::{ElementSeriesResponse, ResultMeta};
use hydro_host::storage::{
    EventRecord, ProjectMemoryItem, ProjectRecord, ScenarioRecord,
    validate_canonical_safe_path as host_validate_canonical_path,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use tauri::State;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunScenarioRequest {
    #[serde(default)]
    pub timeout_seconds: Option<u64>,
    pub pda: Option<PdaConfig>,
    pub capabilities: Option<ModelCapabilities>,
    pub default_series: Option<String>,
    #[serde(default)]
    pub force_rerun: bool,
}

fn validate_canonical_safe_path(path: &Path) -> Result<(), String> {
    host_validate_canonical_path(path).map_err(|e| format!("路径不安全: {e}"))
}

fn parse_scenario_type_input(label: &str) -> Result<ScenarioType, String> {
    match label.trim().to_ascii_lowercase().as_str() {
        "normal" => Ok(ScenarioType::Normal),
        "fire" => Ok(ScenarioType::Fire),
        "accident" => Ok(ScenarioType::Accident),
        "designstorm" | "design_storm" => Ok(ScenarioType::DesignStorm),
        "drainagecheck" | "drainage_check" => Ok(ScenarioType::DrainageCheck),
        other => Err(format!("不支持的工况类型: {other}")),
    }
}

async fn run_client<T, F>(app: Arc<AppState>, work: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&HydroServerClient) -> Result<T, ClientError> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(move || work(&app.client).map_err(|e| e.to_string()))
        .await
        .map_err(|e| format!("后台任务中断: {e}"))?
}

#[tauri::command]
pub fn get_bootstrap_info(state: State<'_, Arc<AppState>>) -> BootstrapInfo {
    state.bootstrap_info()
}

#[tauri::command]
pub async fn list_projects(state: State<'_, Arc<AppState>>) -> Result<Vec<ProjectRecord>, String> {
    let app = Arc::clone(state.inner());
    run_client(app, |client| client.list_projects()).await
}

#[tauri::command]
pub async fn create_project_from_inp(
    state: State<'_, Arc<AppState>>,
    name: String,
    inp_path: String,
    scenario_type: String,
    notes: Option<String>,
) -> Result<CreateProjectResponse, String> {
    let _ = parse_scenario_type_input(&scenario_type)?;
    let path = PathBuf::from(inp_path.trim());
    validate_canonical_safe_path(&path)?;
    let inp = path.to_string_lossy().into_owned();
    let app = Arc::clone(state.inner());
    run_client(app, move |client| {
        client.create_project(&name, &inp, &scenario_type, notes.as_deref().unwrap_or(""))
    })
    .await
}

#[tauri::command]
pub async fn list_scenario_tree(
    state: State<'_, Arc<AppState>>,
    project_id: String,
) -> Result<Vec<ScenarioTreeNode>, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| client.list_scenario_tree(&project_id)).await
}

#[tauri::command]
pub async fn get_scenario_network_view(
    state: State<'_, Arc<AppState>>,
    scenario_id: String,
) -> Result<ScenarioNetworkView, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| {
        client.get_scenario_network_view(&scenario_id)
    })
    .await
}

#[tauri::command]
pub async fn get_network_meta(
    state: State<'_, Arc<AppState>>,
    scenario_id: String,
) -> Result<NetworkMeta, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| client.get_network_meta(&scenario_id)).await
}

#[tauri::command]
pub async fn get_network_geometry(
    state: State<'_, Arc<AppState>>,
    scenario_id: String,
) -> Result<tauri::ipc::Response, String> {
    let app = Arc::clone(state.inner());
    let bytes = run_client(app, move |client| client.get_network_geometry(&scenario_id)).await?;
    Ok(tauri::ipc::Response::new(bytes))
}

#[tauri::command]
pub async fn get_result_meta(
    state: State<'_, Arc<AppState>>,
    scenario_id: String,
    run_id: String,
) -> Result<ResultMeta, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| {
        client.get_result_meta(&scenario_id, &run_id)
    })
    .await
}

#[tauri::command]
pub async fn get_result_slice(
    state: State<'_, Arc<AppState>>,
    scenario_id: String,
    run_id: String,
    metric: String,
    start: u32,
    count: u32,
) -> Result<tauri::ipc::Response, String> {
    let app = Arc::clone(state.inner());
    let bytes = run_client(app, move |client| {
        client.get_result_slice(&scenario_id, &run_id, &metric, start, count)
    })
    .await?;
    Ok(tauri::ipc::Response::new(bytes))
}

#[tauri::command]
pub async fn get_result_series(
    state: State<'_, Arc<AppState>>,
    scenario_id: String,
    run_id: String,
    metric: String,
    element: String,
) -> Result<ElementSeriesResponse, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| {
        client.get_result_series(&scenario_id, &run_id, &metric, &element)
    })
    .await
}

#[tauri::command]
pub async fn get_scenario_cost(
    state: State<'_, Arc<AppState>>,
    scenario_id: String,
    default_series: Option<String>,
) -> Result<CostEstimate, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| {
        client.get_scenario_cost(&scenario_id, default_series.as_deref())
    })
    .await
}

#[tauri::command]
pub async fn preview_scenario_patch(
    state: State<'_, Arc<AppState>>,
    parent_scenario_id: String,
    plan: PatchPlan,
    default_series: Option<String>,
) -> Result<PatchPreviewWithCost, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| {
        client.preview_scenario_patch(&parent_scenario_id, &plan, default_series.as_deref())
    })
    .await
}

#[tauri::command]
pub async fn branch_scenario(
    state: State<'_, Arc<AppState>>,
    parent_scenario_id: String,
    name: String,
    scenario_type: String,
    plan: PatchPlan,
    preview: PatchPreview,
    notes: Option<String>,
) -> Result<ScenarioRecord, String> {
    let _ = parse_scenario_type_input(&scenario_type)?;
    let app = Arc::clone(state.inner());
    run_client(app, move |client| {
        client.branch_scenario(
            &parent_scenario_id,
            &name,
            &scenario_type,
            &plan,
            &preview,
            notes.as_deref().unwrap_or(""),
        )
    })
    .await
}

#[tauri::command]
pub async fn run_scenario(
    state: State<'_, Arc<AppState>>,
    scenario_id: String,
    request: Option<RunScenarioRequest>,
    cancel_token: Option<String>,
) -> Result<RunResult, String> {
    let app = Arc::clone(state.inner());
    if !app.worker_path.is_file() {
        return Err(format!(
            "未找到求解器 Worker 可执行文件：{}。请先执行 cargo build -p hydro-worker。",
            app.worker_path.display()
        ));
    }
    let cancel_token = cancel_token
        .as_deref()
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(str::to_owned);
    let request = match request {
        Some(request) => RunAdminRequest {
            timeout_seconds: request.timeout_seconds,
            pda: request.pda,
            capabilities: request.capabilities,
            default_series: request.default_series.filter(|s| !s.trim().is_empty()),
            force_rerun: request.force_rerun,
            output_plan: None,
            max_output_bytes: None,
            cancel_token,
        },
        None => RunAdminRequest {
            cancel_token,
            ..RunAdminRequest::default()
        },
    };
    run_client(app, move |client| {
        client.run_scenario(&scenario_id, &request)
    })
    .await
}

#[tauri::command]
pub async fn cancel_scenario_run(
    state: State<'_, Arc<AppState>>,
    cancel_token: String,
) -> Result<bool, String> {
    let app = Arc::clone(state.inner());
    let token = cancel_token.trim().to_owned();
    if token.is_empty() || token.len() > hydro_host::server::MAX_CANCEL_TOKEN_LEN {
        return Ok(false);
    }
    run_client(app, move |client| client.cancel_scenario_run(&token)).await
}

#[tauri::command]
pub async fn compare_scenarios(
    state: State<'_, Arc<AppState>>,
    base_scenario_id: String,
    target_scenario_id: String,
    default_series: Option<String>,
) -> Result<ScenarioComparison, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| {
        client.compare_scenarios(
            &base_scenario_id,
            &target_scenario_id,
            default_series.as_deref(),
        )
    })
    .await
}

#[tauri::command]
pub async fn preview_report(
    state: State<'_, Arc<AppState>>,
    target_scenario_id: String,
    base_scenario_id: Option<String>,
    report_title: Option<String>,
    author_note: Option<String>,
    default_series: Option<String>,
) -> Result<ReportPreviewPayload, String> {
    let app = Arc::clone(state.inner());
    let template_path = app
        .template_docx_path
        .is_file()
        .then(|| app.template_docx_path.to_string_lossy().into_owned());
    run_client(app, move |client| {
        client.preview_report(
            &target_scenario_id,
            base_scenario_id.as_deref(),
            report_title.as_deref(),
            author_note.as_deref(),
            default_series.as_deref(),
            template_path.as_deref(),
        )
    })
    .await
}

#[tauri::command]
pub async fn export_report_docx(
    state: State<'_, Arc<AppState>>,
    target_scenario_id: String,
    base_scenario_id: Option<String>,
    report_title: Option<String>,
    author_note: Option<String>,
    default_series: Option<String>,
    output_path: Option<String>,
) -> Result<ExportReportResponse, String> {
    let app = Arc::clone(state.inner());
    let template_path = app
        .template_docx_path
        .is_file()
        .then(|| app.template_docx_path.to_string_lossy().into_owned());
    run_client(app, move |client| {
        client.export_report(
            &target_scenario_id,
            base_scenario_id.as_deref(),
            report_title.as_deref(),
            author_note.as_deref(),
            default_series.as_deref(),
            template_path.as_deref(),
            output_path.as_deref(),
        )
    })
    .await
}

#[tauri::command]
pub async fn export_report_pdf(
    state: State<'_, Arc<AppState>>,
    target_scenario_id: String,
    base_scenario_id: Option<String>,
    report_title: Option<String>,
    author_note: Option<String>,
    default_series: Option<String>,
    output_path: Option<String>,
) -> Result<ExportReportPdfResponse, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| {
        client.export_report_pdf(
            &target_scenario_id,
            base_scenario_id.as_deref(),
            report_title.as_deref(),
            author_note.as_deref(),
            default_series.as_deref(),
            None,
            output_path.as_deref(),
        )
    })
    .await
}

#[tauri::command]
pub async fn compare_observations(
    state: State<'_, Arc<AppState>>,
    request: CalibrationRequest,
) -> Result<CalibrationResponse, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| client.compare_observations(&request)).await
}

#[tauri::command]
pub fn open_path_in_explorer(path: String) -> Result<(), String> {
    let target = PathBuf::from(path.trim());
    validate_canonical_safe_path(&target)?;
    if !target.exists() {
        return Err(format!("目标路径不存在: {}", target.display()));
    }
    let canonical = fs::canonicalize(&target).map_err(|e| format!("规范化路径失败: {e}"))?;
    validate_canonical_safe_path(&canonical)?;
    // 正确还原 Windows 扩展前缀（先处理 \\?\UNC\ 再剥 \\?\），避免破坏 UNC 路径
    let display_path = canonical.to_string_lossy();
    let cleaned = if let Some(unc) = display_path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else {
        display_path
            .strip_prefix(r"\\?\")
            .unwrap_or(&display_path)
            .to_owned()
    };
    Command::new("explorer.exe")
        .arg("/select,")
        .arg(cleaned)
        .spawn()
        .map_err(|e| format!("打开资源管理器失败: {e}"))?;
    Ok(())
}

#[tauri::command]
pub fn get_server_status(state: State<'_, Arc<AppState>>) -> ServerConnectionInfo {
    state.client.connection_info()
}

#[tauri::command]
pub async fn sync_events_since(
    state: State<'_, Arc<AppState>>,
    after_seq: i64,
) -> Result<Vec<EventRecord>, String> {
    let app = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || -> Result<Vec<EventRecord>, String> {
        let mut events = Vec::new();
        let mut cursor = after_seq;
        loop {
            let page = app
                .client
                .fetch_events_after(cursor, 1000)
                .map_err(|e| e.to_string())?;
            if page.is_empty() {
                break;
            }
            let count = page.len();
            if let Some(last) = page.last() {
                cursor = last.event_id;
            }
            events.extend(page);
            if count < 1000 {
                break;
            }
        }
        Ok(events)
    })
    .await
    .map_err(|e| format!("事件补拉任务中断: {e}"))?
}

#[tauri::command]
pub async fn optimize_scenario(
    state: State<'_, Arc<AppState>>,
    request: OptimizationRequest,
) -> Result<OptimizationResult, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| client.optimize_scenario(&request)).await
}

#[tauri::command]
pub async fn get_project_constraints(
    state: State<'_, Arc<AppState>>,
    project_id: String,
) -> Result<Value, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| {
        client.get_project_constraints(&project_id)
    })
    .await
}

#[tauri::command]
pub async fn confirm_project_constraint(
    state: State<'_, Arc<AppState>>,
    project_id: String,
    constraint: ProjectConstraint,
) -> Result<Value, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| {
        client.confirm_project_constraint(&project_id, &constraint)
    })
    .await
}

#[tauri::command]
pub async fn revoke_project_constraint(
    state: State<'_, Arc<AppState>>,
    project_id: String,
    constraint_id: String,
) -> Result<Value, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| {
        client.revoke_project_constraint(&project_id, &constraint_id)
    })
    .await
}

#[tauri::command]
pub async fn supersede_project_constraint(
    state: State<'_, Arc<AppState>>,
    project_id: String,
    constraint_id: String,
    replacement: ProjectConstraint,
) -> Result<Value, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| {
        client.supersede_project_constraint(&project_id, &constraint_id, &replacement)
    })
    .await
}

#[tauri::command]
pub async fn list_pending_ai_patches(
    state: State<'_, Arc<AppState>>,
    project_id: String,
) -> Result<Value, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| {
        client.list_pending_ai_patches(&project_id)
    })
    .await
}

#[tauri::command]
pub async fn approve_ai_patch(
    state: State<'_, Arc<AppState>>,
    project_id: String,
    handle: String,
) -> Result<Value, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| {
        client.approve_ai_patch(&project_id, &handle)
    })
    .await
}

#[tauri::command]
pub async fn reject_ai_patch(
    state: State<'_, Arc<AppState>>,
    project_id: String,
    handle: String,
) -> Result<Value, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| {
        client.reject_ai_patch(&project_id, &handle)
    })
    .await
}

#[tauri::command]
pub async fn list_patch_drafts(
    state: State<'_, Arc<AppState>>,
    project_id: String,
) -> Result<Value, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| client.list_patch_drafts(&project_id)).await
}

#[tauri::command]
pub async fn search_standards(
    state: State<'_, Arc<AppState>>,
    request: StandardsSearchRequest,
) -> Result<StandardsSearchResponse, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| client.search_standards(&request)).await
}

#[tauri::command]
pub async fn resolve_run_rule_evidence(
    state: State<'_, Arc<AppState>>,
    project_id: String,
    run_id: String,
    rule_id: String,
) -> Result<RunRuleEvidence, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| {
        client.resolve_run_rule_evidence(&project_id, &run_id, &rule_id)
    })
    .await
}

#[tauri::command]
pub async fn install_sample_standards_pack(
    state: State<'_, Arc<AppState>>,
) -> Result<StandardsPackStatus, String> {
    let app = Arc::clone(state.inner());
    run_client(app, |client| client.install_sample_standards_pack()).await
}

#[tauri::command]
pub async fn list_project_memory(
    state: State<'_, Arc<AppState>>,
    project_id: String,
) -> Result<ProjectMemoryView, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| client.list_project_memory(&project_id)).await
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn propose_project_memory(
    state: State<'_, Arc<AppState>>,
    project_id: String,
    scenario_id: Option<String>,
    kind: String,
    title: String,
    content: String,
    source_ref: String,
    scope_json: Option<String>,
) -> Result<ProjectMemoryItem, String> {
    let app = Arc::clone(state.inner());
    let title = title.trim();
    let merged_content = if title.is_empty() {
        content
    } else if content.trim().is_empty() {
        title.to_owned()
    } else {
        format!("{title}\n{content}")
    };
    let source_ref = source_ref.trim();
    let scope_json = scope_json.and_then(|value| {
        let trimmed = value.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    });
    let scope_json = match (scope_json, scenario_id) {
        (Some(value), _) => Some(value),
        (None, Some(scenario_id)) if !scenario_id.trim().is_empty() => {
            Some(json!({ "scenario_id": scenario_id.trim() }).to_string())
        }
        _ => None,
    };
    let request = ProjectMemoryProposalRequest {
        item_type: Some(kind),
        content: merged_content,
        source_ref: (!source_ref.is_empty()).then(|| source_ref.to_owned()),
        scope: None,
        scope_json,
        proposed_by: Some("desktop_workspace_admin".to_owned()),
    };
    run_client(app, move |client| {
        client.propose_project_memory(&project_id, &request)
    })
    .await
}

#[tauri::command]
pub async fn review_project_memory(
    state: State<'_, Arc<AppState>>,
    project_id: String,
    memory_id: String,
    decision: String,
    reviewer_note: Option<String>,
    constraint: Option<ProjectConstraint>,
) -> Result<ProjectMemoryReviewResult, String> {
    let app = Arc::clone(state.inner());
    let scope = match constraint {
        Some(constraint) => Some(serde_json::to_value(constraint).map_err(|e| e.to_string())?),
        None => None,
    };
    let request = ProjectMemoryReviewRequest {
        decision,
        reviewer_note,
        scope,
    };
    run_client(app, move |client| {
        client.review_project_memory(&project_id, &memory_id, &request)
    })
    .await
}

#[tauri::command]
pub async fn list_project_evidence(
    state: State<'_, Arc<AppState>>,
    project_id: String,
) -> Result<EvidenceView, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| client.list_project_evidence(&project_id)).await
}

#[tauri::command]
pub async fn import_project_evidence(
    state: State<'_, Arc<AppState>>,
    request: EvidenceImport,
) -> Result<EvidenceView, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| client.import_project_evidence(&request)).await
}

#[tauri::command]
pub async fn review_project_evidence(
    state: State<'_, Arc<AppState>>,
    request: EvidenceReview,
) -> Result<EvidenceView, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| client.review_project_evidence(&request)).await
}

// ---- Phase 0D2 HydroGraph IR Import Tauri IPC Commands (17 commands) ----

#[tauri::command]
pub async fn create_import_session(
    state: State<'_, Arc<AppState>>,
    project_id: Option<String>,
    base_scenario_id: Option<String>,
    target_engine: ModelKind,
    project_name: Option<String>,
) -> Result<ImportSessionSummary, String> {
    let req = CreateImportSessionRequest {
        project_id,
        base_scenario_id,
        target_engine,
        project_name,
    };
    let app = Arc::clone(state.inner());
    run_client(app, move |client| client.create_import_session(&req)).await
}

#[tauri::command]
pub async fn add_import_source(
    state: State<'_, Arc<AppState>>,
    session_id: String,
    expected_revision: i64,
    path: String,
    kind_hint: Option<String>,
) -> Result<AddImportSourceResponse, String> {
    let pb = PathBuf::from(path.trim());
    // Dual path safety check (desktop side + host side)
    validate_canonical_safe_path(&pb)?;
    hydro_host::import::validate_source_path(&pb, None).map_err(|e| e.to_string())?;
    let req = AddImportSourceRequest {
        expected_revision,
        path: pb.to_string_lossy().into_owned(),
        kind_hint,
    };
    let app = Arc::clone(state.inner());
    run_client(app, move |client| {
        client.add_import_source(&session_id, &req)
    })
    .await
}

#[tauri::command]
pub async fn get_import_status(
    state: State<'_, Arc<AppState>>,
    session_id: String,
) -> Result<ImportSessionSummary, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| client.get_import_status(&session_id)).await
}

#[tauri::command]
pub async fn list_import_layers(
    state: State<'_, Arc<AppState>>,
    session_id: String,
) -> Result<ImportLayersResponse, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| client.list_import_layers(&session_id)).await
}

#[tauri::command]
pub async fn set_import_mapping(
    state: State<'_, Arc<AppState>>,
    session_id: String,
    expected_revision: i64,
    mapping: ImportMappingConfig,
) -> Result<ImportSessionSummary, String> {
    let req = SetImportMappingRequest {
        expected_revision,
        mapping,
    };
    let app = Arc::clone(state.inner());
    run_client(app, move |client| {
        client.set_import_mapping(&session_id, &req)
    })
    .await
}

#[tauri::command]
pub async fn set_import_crs(
    state: State<'_, Arc<AppState>>,
    session_id: String,
    expected_revision: i64,
    crs: CrsDefinition,
) -> Result<ImportSessionSummary, String> {
    let req = SetImportCrsRequest {
        expected_revision,
        crs,
    };
    let app = Arc::clone(state.inner());
    run_client(app, move |client| client.set_import_crs(&session_id, &req)).await
}

#[tauri::command]
pub async fn analyze_import(
    state: State<'_, Arc<AppState>>,
    session_id: String,
    expected_revision: i64,
) -> Result<ImportSessionSummary, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| {
        client.analyze_import(&session_id, expected_revision)
    })
    .await
}

#[tauri::command]
pub async fn list_import_issues(
    state: State<'_, Arc<AppState>>,
    session_id: String,
    severity: Option<String>,
    rule_id: Option<String>,
    page: Option<usize>,
    page_size: Option<usize>,
) -> Result<IssuePageResponse, String> {
    let query = ImportIssuesQuery {
        severity,
        rule_id,
        page,
        page_size,
    };
    let app = Arc::clone(state.inner());
    run_client(app, move |client| {
        client.list_import_issues(&session_id, &query)
    })
    .await
}

#[tauri::command]
pub async fn get_import_geometry(
    state: State<'_, Arc<AppState>>,
    session_id: String,
) -> Result<tauri::ipc::Response, String> {
    let app = Arc::clone(state.inner());
    let bytes = run_client(app, move |client| client.get_import_geometry(&session_id)).await?;
    Ok(tauri::ipc::Response::new(bytes))
}

#[tauri::command]
pub async fn preview_import_repairs(
    state: State<'_, Arc<AppState>>,
    session_id: String,
    expected_revision: i64,
    actions: Vec<RepairAction>,
) -> Result<RepairPreviewResponse, String> {
    let req = PreviewRepairsRequest {
        expected_revision,
        actions,
    };
    let app = Arc::clone(state.inner());
    run_client(app, move |client| {
        client.preview_import_repairs(&session_id, &req)
    })
    .await
}

#[tauri::command]
pub async fn apply_import_repairs(
    state: State<'_, Arc<AppState>>,
    session_id: String,
    expected_revision: i64,
    actions: Vec<RepairAction>,
    expected_preview_hash: String,
    reason: Option<String>,
) -> Result<ImportSessionSummary, String> {
    let req = ApplyRepairsRequest {
        expected_revision,
        actions,
        reason,
        expected_preview_hash,
    };
    let app = Arc::clone(state.inner());
    run_client(app, move |client| {
        client.apply_import_repairs(&session_id, &req)
    })
    .await
}

#[tauri::command]
pub async fn undo_import_repair(
    state: State<'_, Arc<AppState>>,
    session_id: String,
    expected_revision: i64,
) -> Result<ImportSessionSummary, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| {
        client.undo_import_repair(&session_id, expected_revision)
    })
    .await
}

#[tauri::command]
pub async fn list_import_remaps(
    state: State<'_, Arc<AppState>>,
    session_id: String,
) -> Result<RemapReviewResponse, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| client.list_import_remaps(&session_id)).await
}

#[tauri::command]
pub async fn review_import_dependencies(
    state: State<'_, Arc<AppState>>,
    session_id: String,
    expected_revision: i64,
    decisions: Vec<DependencyDecisionInput>,
) -> Result<ImportSessionSummary, String> {
    let req = ReviewDependenciesRequest {
        expected_revision,
        decisions,
    };
    let app = Arc::clone(state.inner());
    run_client(app, move |client| {
        client.review_import_dependencies(&session_id, &req)
    })
    .await
}

#[tauri::command]
pub async fn preview_import_export(
    state: State<'_, Arc<AppState>>,
    session_id: String,
    expected_revision: i64,
    title: Option<String>,
) -> Result<ExportPreviewResponse, String> {
    let req = PreviewExportRequest {
        expected_revision,
        title,
    };
    let app = Arc::clone(state.inner());
    run_client(app, move |client| {
        client.preview_import_export(&session_id, &req)
    })
    .await
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn commit_import(
    state: State<'_, Arc<AppState>>,
    session_id: String,
    expected_revision: i64,
    preview_token: String,
    project_name: Option<String>,
    scenario_name: Option<String>,
    scenario_type: Option<String>,
    notes: Option<String>,
) -> Result<ImportCommitResult, String> {
    let req = CommitImportRequest {
        expected_revision,
        preview_token,
        project_name,
        scenario_name,
        scenario_type,
        notes,
    };
    let app = Arc::clone(state.inner());
    run_client(app, move |client| client.commit_import(&session_id, &req)).await
}

#[tauri::command]
pub async fn cancel_import(
    state: State<'_, Arc<AppState>>,
    session_id: String,
) -> Result<CancelImportResponse, String> {
    let app = Arc::clone(state.inner());
    run_client(app, move |client| client.cancel_import(&session_id)).await
}

#[cfg(test)]
mod tauri_0d2_contract_tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn p0_j_tauri_deserializes_all_4_vue_crs_contract_payloads() {
        let fixture_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../fixtures/0d2/crs-contract/frontend_crs_payloads.json");
        let text = std::fs::read_to_string(&fixture_path)
            .expect("shared Vue->Tauri CRS contract fixture must exist");
        let map: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&text).expect("valid JSON object");
        assert_eq!(map.len(), 4);
        for (name, val) in map {
            let crs: CrsDefinition = serde_json::from_value(val).unwrap_or_else(|e| {
                panic!("Tauri command CrsDefinition deserialization failed for {name}: {e}")
            });
            let roundtrip = serde_json::to_value(&crs).expect("serialize CrsDefinition");
            let _: CrsDefinition = serde_json::from_value(roundtrip)
                .unwrap_or_else(|e| panic!("roundtrip failed for {name}: {e}"));
        }
    }

    #[test]
    fn p0_o_apply_repairs_request_requires_non_null_expected_preview_hash() {
        let missing_hash = serde_json::json!({
            "expected_revision": 2,
            "actions": [],
            "reason": "omit preview hash"
        });
        assert!(
            serde_json::from_value::<ApplyRepairsRequest>(missing_hash).is_err(),
            "omitting expected_preview_hash must fail deserialization"
        );
        let null_hash = serde_json::json!({
            "expected_revision": 2,
            "actions": [],
            "expected_preview_hash": null
        });
        assert!(
            serde_json::from_value::<ApplyRepairsRequest>(null_hash).is_err(),
            "null expected_preview_hash must fail deserialization"
        );
    }
}
