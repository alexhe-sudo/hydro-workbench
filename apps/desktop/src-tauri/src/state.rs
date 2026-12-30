use hydro_domain::catalog::{HDPE, K9, PE100, PipeCatalog, PipeSpecification, RC_II};
use hydro_domain::cost::PriceBook;
use hydro_domain::rules::RuleSet;
use hydro_host::client::HydroServerClient;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SampleModelInfo {
    pub id: String,
    pub label: String,
    pub engine: String,
    pub scenario_type: String,
    pub description: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipeSeriesInfo {
    pub series: String,
    pub material: String,
    pub standard: String,
    pub discipline: String,
    pub nominal_dns: Vec<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BootstrapInfo {
    pub workspace_root: String,
    pub worker_path: String,
    pub worker_ready: bool,
    pub template_docx_path: String,
    pub template_ready: bool,
    pub ruleset_id: String,
    pub ruleset_version: String,
    pub rule_count: usize,
    pub price_book_id: String,
    pub price_book_source: String,
    pub pipe_series: Vec<PipeSeriesInfo>,
    pub sample_models: Vec<SampleModelInfo>,
}

pub struct AppState {
    pub client: Arc<HydroServerClient>,
    pub repo_root: PathBuf,
    pub workspace_root: PathBuf,
    pub worker_path: PathBuf,
    pub template_docx_path: PathBuf,
    pub ruleset: RuleSet,
    pub price_book: PriceBook,
    pub catalog: PipeCatalog,
}

impl AppState {
    pub fn initialize() -> Result<Arc<Self>, String> {
        let repo_root = resolve_repo_root()?;
        let worker_path = resolve_worker_path(&repo_root);
        let server_path = resolve_server_path(&repo_root)?;
        let workspace_root = resolve_workspace_root(&repo_root)?;
        hydro_host::storage::validate_canonical_safe_path(&workspace_root)
            .map_err(|e| format!("工作区路径不安全 {}: {e}", workspace_root.display()))?;
        fs::create_dir_all(&workspace_root)
            .map_err(|e| format!("无法创建工作区目录 {}: {e}", workspace_root.display()))?;

        let rules_path = repo_root
            .join("templates")
            .join("rules")
            .join("cn-gb-baseline.json");
        let rules_text = fs::read_to_string(&rules_path)
            .map_err(|e| format!("读取国标规则库失败 {}: {e}", rules_path.display()))?;
        let ruleset = RuleSet::from_json_str(&rules_text)
            .map_err(|e| format!("解析或校验国标规则库 JSON 失败: {e}"))?;

        let price_path = repo_root
            .join("templates")
            .join("rules")
            .join("price-book-sample.json");
        let price_text = fs::read_to_string(&price_path)
            .map_err(|e| format!("读取参考价目表失败 {}: {e}", price_path.display()))?;
        let price_book = PriceBook::from_json_str(&price_text)
            .map_err(|e| format!("解析或校验参考价目表 JSON 失败: {e}"))?;

        let template_docx_path = repo_root
            .join("templates")
            .join("reports")
            .join("hydro-calc-book-template.docx");

        let (client, _spawned) =
            HydroServerClient::connect_or_spawn(&workspace_root, &server_path, &worker_path)
                .map_err(|e| {
                    format!(
                        "无法连接或启动独立主服务 hydro-server（{}）: {e}",
                        server_path.display()
                    )
                })?;

        Ok(Arc::new(Self {
            client: Arc::new(client),
            repo_root,
            workspace_root,
            worker_path,
            template_docx_path,
            ruleset,
            price_book,
            catalog: PipeCatalog::default(),
        }))
    }

    pub fn bootstrap_info(&self) -> BootstrapInfo {
        BootstrapInfo {
            workspace_root: self.workspace_root.to_string_lossy().into_owned(),
            worker_path: self.worker_path.to_string_lossy().into_owned(),
            worker_ready: self.worker_path.is_file(),
            template_docx_path: self.template_docx_path.to_string_lossy().into_owned(),
            template_ready: self.template_docx_path.is_file(),
            ruleset_id: self.ruleset.ruleset_id.clone(),
            ruleset_version: self.ruleset.version.clone(),
            rule_count: self.ruleset.rules.len(),
            price_book_id: self.price_book.price_book_id.clone(),
            price_book_source: self.price_book.source.clone(),
            pipe_series: build_pipe_series_info(&self.catalog),
            sample_models: collect_sample_models(&self.repo_root),
        }
    }
}

fn build_pipe_series_info(catalog: &PipeCatalog) -> Vec<PipeSeriesInfo> {
    let entries = [
        (K9, "球墨铸铁管 (K9)", "GB/T 13295-2019", "epanet"),
        (PE100, "PE100-SDR17 实壁管", "GB/T 13663.2-2018", "epanet"),
        (RC_II, "II 级钢筋混凝土排水管", "GB/T 11836-2023", "swmm"),
        (HDPE, "HDPE 双壁波纹管", "GB/T 19472.1-2019", "swmm"),
    ];
    entries
        .into_iter()
        .map(|(series, material, standard, discipline)| {
            let specs: Vec<&PipeSpecification> = catalog.by_series(series);
            let nominal_dns = specs.into_iter().map(|s| s.nominal_dn_mm.0).collect();
            PipeSeriesInfo {
                series: series.to_owned(),
                material: material.to_owned(),
                standard: standard.to_owned(),
                discipline: discipline.to_owned(),
                nominal_dns,
            }
        })
        .collect()
}

fn collect_sample_models(repo_root: &Path) -> Vec<SampleModelInfo> {
    let candidates = [
        (
            "epanet-municipal-si",
            "市政给水环状管网（SI 基准）",
            "epanet",
            "Normal",
            "含完整坐标、球墨铸铁/PE管网与常规需水，适合演示压力着色与框选升径",
            "fixtures/0a1/epanet_municipal_si.inp",
        ),
        (
            "epanet-low-pressure",
            "给水欠压改造算例（low.inp）",
            "epanet",
            "Normal",
            "基准工况存在节点低于 0.14 MPa 欠压告警，升径 DN150 后可直观对比合规改善",
            "fixtures/0a2/low.inp",
        ),
        (
            "epanet-net1",
            "EPANET 官方 Net1 环状网",
            "epanet",
            "Normal",
            "含水厂、水塔、水泵与多时段延展模拟，可查看节点压力时程曲线",
            "fixtures/0a2/Net1.inp",
        ),
        (
            "swmm-urban-drainage",
            "城市排水管网（SWMM 基准）",
            "swmm",
            "DrainageCheck",
            "含真实平面坐标与多条排水管段，适合演示充满度 h/D 着色与一维边界提示",
            "fixtures/0a1/swmm_urban_drainage.inp",
        ),
        (
            "swmm-partial-overfill",
            "排水超充满度改造算例（partial.inp）",
            "swmm",
            "DrainageCheck",
            "基准工况充满度 h/D≈0.750 超限，扩径至 DN1200 后降至 0.535 并生成对比计算书",
            "fixtures/0a3/partial.inp",
        ),
        (
            "swmm-example1",
            "USEPA SWMM 官方 Example1 暴雨算例",
            "swmm",
            "DesignStorm",
            "14 节点 13 管段 36h 暴雨演进官方基准，验证检查井溢流与一维道路积水边界",
            "fixtures/0a4/Example1.inp",
        ),
    ];

    candidates
        .into_iter()
        .filter_map(|(id, label, engine, scenario_type, description, rel)| {
            let full = repo_root.join(rel);
            full.is_file().then(|| SampleModelInfo {
                id: id.to_owned(),
                label: label.to_owned(),
                engine: engine.to_owned(),
                scenario_type: scenario_type.to_owned(),
                description: description.to_owned(),
                path: full.to_string_lossy().into_owned(),
            })
        })
        .collect()
}

fn resolve_repo_root() -> Result<PathBuf, String> {
    if let Ok(env_root) = std::env::var("HYDRO_REPO_ROOT") {
        let p = PathBuf::from(env_root);
        hydro_host::storage::validate_canonical_safe_path(&p)
            .map_err(|e| format!("HYDRO_REPO_ROOT 路径不安全 {}: {e}", p.display()))?;
        if p.join("templates").join("rules").is_dir() {
            return Ok(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors() {
            if ancestor.join("templates").join("rules").is_dir() {
                return Ok(ancestor.to_path_buf());
            }
        }
    }
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for ancestor in manifest.ancestors() {
        if ancestor.join("templates").join("rules").is_dir() {
            return Ok(ancestor.to_path_buf());
        }
    }
    Err("无法定位 templates/rules 资产目录，请设置 HYDRO_REPO_ROOT".to_owned())
}

fn resolve_worker_path(repo_root: &Path) -> PathBuf {
    let worker_bin = format!("hydro-worker{}", std::env::consts::EXE_SUFFIX);
    if let Ok(env_worker) = std::env::var("HYDRO_WORKER_PATH") {
        let p = PathBuf::from(env_worker);
        if hydro_host::storage::validate_canonical_safe_path(&p).is_ok() && p.is_file() {
            return p;
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(&worker_bin);
        if sibling.is_file() {
            return sibling;
        }
    }
    let debug_bin = repo_root.join("target").join("debug").join(&worker_bin);
    let release_bin = repo_root.join("target").join("release").join(&worker_bin);
    let (primary, fallback) = if cfg!(debug_assertions) {
        (debug_bin, release_bin)
    } else {
        (release_bin, debug_bin)
    };
    if primary.is_file() {
        return primary;
    }
    if fallback.is_file() {
        return fallback;
    }
    primary
}

fn resolve_server_path(repo_root: &Path) -> Result<PathBuf, String> {
    let server_bin = format!("hydro-server{}", std::env::consts::EXE_SUFFIX);
    if let Ok(env_server) = std::env::var("HYDRO_SERVER_PATH") {
        let p = PathBuf::from(env_server);
        if hydro_host::storage::validate_canonical_safe_path(&p).is_ok() && p.is_file() {
            return Ok(p);
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(&server_bin);
        if sibling.is_file() {
            return Ok(sibling);
        }
    }
    let debug_bin = repo_root.join("target").join("debug").join(&server_bin);
    let release_bin = repo_root.join("target").join("release").join(&server_bin);
    let (primary, fallback) = if cfg!(debug_assertions) {
        (debug_bin, release_bin)
    } else {
        (release_bin, debug_bin)
    };
    if primary.is_file() {
        return Ok(primary);
    }
    if fallback.is_file() {
        return Ok(fallback);
    }
    Err(format!(
        "未找到独立主服务可执行文件：{}。请先执行 cargo build -p hydro-host。",
        primary.display()
    ))
}

fn resolve_workspace_root(repo_root: &Path) -> Result<PathBuf, String> {
    if let Ok(env_ws) = std::env::var("HYDRO_WORKSPACE_DIR") {
        let p = PathBuf::from(env_ws);
        hydro_host::storage::validate_canonical_safe_path(&p)
            .map_err(|e| format!("工作区路径不安全 {}: {e}", p.display()))?;
        return Ok(p);
    }
    Ok(repo_root.join("target").join("desktop-workspace"))
}
