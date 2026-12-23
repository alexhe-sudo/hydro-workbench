use crate::state::{AppState, BootstrapInfo};
use hydro_domain::cost::CostEstimate;
use hydro_domain::evaluation::ModelCapabilities;
use hydro_domain::patch::{PatchPlan, PatchPreview};
use hydro_domain::rules::ScenarioType;
use hydro_host::application::{
    PatchPreviewWithCost, ReportExportOptions, ReportPreviewPayload, RunOptions, RunResult,
    ScenarioComparison, ScenarioTreeNode,
};
use hydro_host::network_view::ScenarioNetworkView;
use hydro_host::protocol::PdaConfig;
use hydro_host::report::DocxRenderOptions;
use hydro_host::storage::{
    ProjectRecord, ScenarioRecord, validate_canonical_safe_path as host_validate_canonical_path,
};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tauri::State;

static EXPORT_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateProjectResponse {
    pub project: ProjectRecord,
    pub root_scenario: ScenarioRecord,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunScenarioRequest {
    pub pda: Option<PdaConfig>,
    pub capabilities: Option<ModelCapabilities>,
    pub default_series: Option<String>,
    #[serde(default)]
    pub force_rerun: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportReportResponse {
    pub docx_path: String,
    pub report_id: String,
    pub report_title: String,
    pub renderer_name: String,
    pub figure_count: usize,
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

fn build_report_options(
    state: &AppState,
    report_title: Option<String>,
    author_note: Option<String>,
    default_series: Option<String>,
) -> ReportExportOptions {
    let render = DocxRenderOptions {
        template_path: if state.template_docx_path.is_file() {
            Some(state.template_docx_path.clone())
        } else {
            None
        },
        ..DocxRenderOptions::default()
    };
    ReportExportOptions {
        report_title: report_title.filter(|s| !s.trim().is_empty()),
        author_note: author_note.unwrap_or_default(),
        default_series: default_series.filter(|s| !s.trim().is_empty()),
        render,
    }
}

#[tauri::command]
pub fn get_bootstrap_info(state: State<'_, Arc<AppState>>) -> BootstrapInfo {
    state.bootstrap_info()
}

#[tauri::command]
pub async fn list_projects(state: State<'_, Arc<AppState>>) -> Result<Vec<ProjectRecord>, String> {
    let app = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || {
        app.service.list_projects().map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("读取项目列表任务中断: {e}"))?
}

#[tauri::command]
pub async fn create_project_from_inp(
    state: State<'_, Arc<AppState>>,
    name: String,
    inp_path: String,
    scenario_type: String,
    notes: Option<String>,
) -> Result<CreateProjectResponse, String> {
    let app = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || {
        let st = parse_scenario_type_input(&scenario_type)?;
        let path = PathBuf::from(inp_path.trim());
        validate_canonical_safe_path(&path)?;
        let (project, root_scenario) = app
            .service
            .create_project_from_inp(&name, &path, st, notes.as_deref().unwrap_or(""))
            .map_err(|e| e.to_string())?;
        Ok(CreateProjectResponse {
            project,
            root_scenario,
        })
    })
    .await
    .map_err(|e| format!("导入模型任务中断: {e}"))?
}

#[tauri::command]
pub async fn list_scenario_tree(
    state: State<'_, Arc<AppState>>,
    project_id: String,
) -> Result<Vec<ScenarioTreeNode>, String> {
    let app = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || {
        app.service
            .list_scenario_tree(&project_id)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("加载工况树任务中断: {e}"))?
}

#[tauri::command]
pub async fn get_scenario_network_view(
    state: State<'_, Arc<AppState>>,
    scenario_id: String,
) -> Result<ScenarioNetworkView, String> {
    let app = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || {
        app.service
            .get_scenario_network_view(&scenario_id)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("加载管网视图任务中断: {e}"))?
}

#[tauri::command]
pub async fn get_scenario_cost(
    state: State<'_, Arc<AppState>>,
    scenario_id: String,
    default_series: Option<String>,
) -> Result<CostEstimate, String> {
    let app = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || {
        app.service
            .estimate_scenario_cost(
                &scenario_id,
                &app.catalog,
                default_series.as_deref(),
                &app.price_book,
            )
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("估算工程造价任务中断: {e}"))?
}

#[tauri::command]
pub async fn preview_scenario_patch(
    state: State<'_, Arc<AppState>>,
    parent_scenario_id: String,
    plan: PatchPlan,
    default_series: Option<String>,
) -> Result<PatchPreviewWithCost, String> {
    let app = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || {
        app.service
            .preview_scenario_patch(
                &parent_scenario_id,
                &plan,
                &app.catalog,
                default_series.as_deref(),
                &app.price_book,
            )
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("预览 Patch 任务中断: {e}"))?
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
    let app = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || {
        let st = parse_scenario_type_input(&scenario_type)?;
        app.service
            .branch_scenario(
                &parent_scenario_id,
                &name,
                st,
                &plan,
                &preview,
                &app.catalog,
                notes.as_deref().unwrap_or(""),
            )
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("分叉工况任务中断: {e}"))?
}

#[tauri::command]
pub async fn run_scenario(
    state: State<'_, Arc<AppState>>,
    scenario_id: String,
    request: Option<RunScenarioRequest>,
) -> Result<RunResult, String> {
    let app = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || {
        if !app.worker_path.is_file() {
            return Err(format!(
                "未找到求解器 Worker 可执行文件：{}。请先执行 cargo build -p hydro-worker。",
                app.worker_path.display()
            ));
        }
        let mut options = RunOptions::default();
        if let Some(req) = request {
            options.pda = req.pda;
            if let Some(caps) = req.capabilities {
                options.capabilities = caps;
            }
            options.default_series = req.default_series.filter(|s| !s.trim().is_empty());
            options.force_rerun = req.force_rerun;
        }
        app.service
            .run_scenario(
                &scenario_id,
                &options,
                &app.ruleset,
                &app.price_book,
                &app.catalog,
            )
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("后台求解任务异常中断: {e}"))?
}

#[tauri::command]
pub async fn compare_scenarios(
    state: State<'_, Arc<AppState>>,
    base_scenario_id: String,
    target_scenario_id: String,
    default_series: Option<String>,
) -> Result<ScenarioComparison, String> {
    let app = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || {
        app.service
            .compare_scenarios(
                &base_scenario_id,
                &target_scenario_id,
                &app.catalog,
                default_series.as_deref(),
                &app.price_book,
            )
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("对比工况任务中断: {e}"))?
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
    tauri::async_runtime::spawn_blocking(move || {
        let options = build_report_options(&app, report_title, author_note, default_series);
        app.service
            .render_report_preview(
                &target_scenario_id,
                base_scenario_id.as_deref(),
                &app.catalog,
                &app.price_book,
                &options,
            )
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("生成报告预览失败: {e}"))?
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
    tauri::async_runtime::spawn_blocking(move || {
        let dest_path = match output_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => {
                let mut p = PathBuf::from(raw);
                if p.extension()
                    .and_then(|e| e.to_str())
                    .is_none_or(|ext| !ext.eq_ignore_ascii_case("docx"))
                {
                    p.set_extension("docx");
                }
                validate_canonical_safe_path(&p).map_err(|e| format!("导出{e}"))?;
                p
            }
            None => {
                let exports_dir = app.workspace_root.join("exports");
                fs::create_dir_all(&exports_dir)
                    .map_err(|e| format!("创建默认导出目录失败: {e}"))?;
                let ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0);
                let seq = EXPORT_SEQ.fetch_add(1, Ordering::Relaxed);
                exports_dir.join(format!("hydro-calc-book-{ms}-{seq}.docx"))
            }
        };
        let options = build_report_options(&app, report_title, author_note, default_series);
        let exported = app
            .service
            .export_report_docx(
                &target_scenario_id,
                base_scenario_id.as_deref(),
                &app.catalog,
                &app.price_book,
                &options,
                &dest_path,
            )
            .map_err(|e| e.to_string())?;
        Ok(ExportReportResponse {
            docx_path: exported.artifact.docx_path.to_string_lossy().into_owned(),
            report_id: exported.view_model.metadata.report_id,
            report_title: exported.view_model.metadata.report_title,
            renderer_name: exported.artifact.renderer_name,
            figure_count: exported.view_model.figures.len(),
        })
    })
    .await
    .map_err(|e| format!("导出 Word 计算书任务异常中断: {e}"))?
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
