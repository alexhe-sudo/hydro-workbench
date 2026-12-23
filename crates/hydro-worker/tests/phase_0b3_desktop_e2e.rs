#![cfg(windows)]

use hydro_domain::catalog::PipeCatalog;
use hydro_domain::cost::PriceBook;
use hydro_domain::facts::ExecutionStatus;
use hydro_domain::patch::{ElementSelector, PatchOperation, PatchPlan};
use hydro_domain::rules::{RuleOutcomeStatus, RuleSet, ScenarioType};
use hydro_host::application::{ReportExportOptions, RunOptions, WorkspaceService};
use hydro_host::network_view::CoordMode;
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .to_path_buf()
}

fn worker_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_hydro-worker"))
}

fn temp_workspace(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = repo_root()
        .join("target")
        .join(format!("test-0b3-{label}-{nanos:x}"));
    fs::create_dir_all(&dir).expect("create temp workspace");
    dir
}

fn load_baseline_assets() -> (RuleSet, PriceBook, PipeCatalog) {
    let root = repo_root();
    let rules_text =
        fs::read_to_string(root.join("templates/rules/cn-gb-baseline.json")).expect("read rules");
    let ruleset: RuleSet = serde_json::from_str(&rules_text).expect("parse rules");
    let price_text = fs::read_to_string(root.join("templates/rules/price-book-sample.json"))
        .expect("read price");
    let price_book: PriceBook = serde_json::from_str(&price_text).expect("parse price");
    (ruleset, price_book, PipeCatalog::default())
}

#[test]
fn desktop_epanet_network_view_patch_and_report_preview_e2e() {
    let root = repo_root();
    let ws = temp_workspace("epanet");
    let (ruleset, price_book, catalog) = load_baseline_assets();
    let service = WorkspaceService::open(&ws, worker_exe()).expect("open workspace");

    let inp = root.join("fixtures/0a2/low.inp");
    let (_project, base) = service
        .create_project_from_inp("0B3给水测试", &inp, ScenarioType::Normal, "桌面闭环验证")
        .expect("import low.inp");

    // 运行前视图：无 [COORDINATES] 时自动拓扑布局，且无水力结果
    let pre_view = service
        .get_scenario_network_view(&base.scenario_id)
        .expect("pre network view");
    assert_eq!(pre_view.engine, "epanet");
    assert_eq!(pre_view.coord_mode, CoordMode::SyntheticLayout);
    assert!(!pre_view.has_results);
    assert!(!pre_view.nodes.is_empty());
    assert!(!pre_view.links.is_empty());

    // 独立 Worker 求解基准工况
    let base_run = service
        .run_scenario(
            &base.scenario_id,
            &RunOptions::default(),
            &ruleset,
            &price_book,
            &catalog,
        )
        .expect("run base");
    assert_eq!(
        base_run.evaluation.execution.status,
        ExecutionStatus::Success
    );

    // 运行后视图：应挂载逐节点压力与逐管段最大流速（零估算，源自内部步峰值）
    let post_view = service
        .get_scenario_network_view(&base.scenario_id)
        .expect("post network view");
    assert!(post_view.has_results);
    assert!(
        post_view
            .nodes
            .iter()
            .any(|n| n.min_pressure_mpa.is_some() && !n.pressure_series_mpa.is_empty())
    );
    assert!(
        post_view
            .links
            .iter()
            .all(|l| l.max_velocity_ms.is_some_and(|v| v.is_finite() && v >= 0.0))
    );

    // 模拟桌面端选中管段生成 Patch 预览 -> 分叉 -> 重算 -> 对比 -> 报告预览
    let pipe_ids: Vec<String> = post_view.links.iter().map(|l| l.id.clone()).collect();
    let plan = PatchPlan {
        operations: vec![PatchOperation::UpgradeDiameter {
            selector: ElementSelector::ByIds(pipe_ids),
            series: "K9".to_owned(),
            step: 1,
            use_inner_diameter: false,
            update_roughness: true,
        }],
    };
    let preview = service
        .preview_scenario_patch(&base.scenario_id, &plan, &catalog, None, &price_book)
        .expect("preview patch");
    assert!(!preview.preview.diffs.is_empty());

    let upgraded = service
        .branch_scenario(
            &base.scenario_id,
            "升径K9+1档",
            ScenarioType::Normal,
            &plan,
            &preview.preview,
            &catalog,
            "0B3桌面端测试",
        )
        .expect("branch scenario");

    let upgraded_run = service
        .run_scenario(
            &upgraded.scenario_id,
            &RunOptions::default(),
            &ruleset,
            &price_book,
            &catalog,
        )
        .expect("run upgraded");
    assert_eq!(
        upgraded_run.evaluation.execution.status,
        ExecutionStatus::Success
    );

    let cmp = service
        .compare_scenarios(
            &base.scenario_id,
            &upgraded.scenario_id,
            &catalog,
            None,
            &price_book,
        )
        .expect("compare scenarios");
    assert!(!cmp.metric_deltas.is_empty());

    let report_preview = service
        .render_report_preview(
            &upgraded.scenario_id,
            Some(&base.scenario_id),
            &catalog,
            &price_book,
            &ReportExportOptions::default(),
        )
        .expect("render report preview");
    assert!(!report_preview.figures.is_empty());
    assert!(
        report_preview
            .figures
            .iter()
            .all(|f| f.svg.contains("<svg"))
    );

    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn desktop_swmm_network_view_exposes_true_h_over_d_and_unknown_road_ponding_e2e() {
    let root = repo_root();
    let ws = temp_workspace("swmm");
    let (ruleset, price_book, catalog) = load_baseline_assets();
    let service = WorkspaceService::open(&ws, worker_exe()).expect("open workspace");

    let inp = root.join("fixtures/0a3/partial.inp");
    let (_project, base) = service
        .create_project_from_inp(
            "0B3排水测试",
            &inp,
            ScenarioType::DrainageCheck,
            "SWMM桌面视图验证",
        )
        .expect("import partial.inp");

    let run = service
        .run_scenario(
            &base.scenario_id,
            &RunOptions::default(),
            &ruleset,
            &price_book,
            &catalog,
        )
        .expect("run swmm");
    assert_eq!(run.evaluation.execution.status, ExecutionStatus::Success);
    // 默认无 2D 地表耦合时，道路积水必须保持 Unknown，绝不给虚假合规
    let ponding = run
        .evaluation
        .rule_outcomes
        .iter()
        .find(|r| r.rule_id == "drainage.road_ponding_depth")
        .expect("road ponding rule");
    assert_eq!(ponding.status, RuleOutcomeStatus::Unknown);

    let view = service
        .get_scenario_network_view(&base.scenario_id)
        .expect("swmm network view");
    assert_eq!(view.engine, "swmm");
    assert!(view.has_results);
    let conduit = view
        .links
        .iter()
        .find(|l| l.kind == "conduit")
        .expect("conduit link");
    let hd = conduit
        .max_relative_depth
        .expect("per-link relative depth h/D");
    // partial.inp 的真实 h/D ≈ 0.750（明显高于 wetted_area_ratio ≈ 0.804 或其它混淆口径，须落在 (0.70, 0.78)）
    assert!(
        (0.70..0.78).contains(&hd),
        "expected h/D around 0.750, got {hd}"
    );
    assert!(conduit.max_velocity_ms.is_some_and(|v| v > 0.0));

    let _ = fs::remove_dir_all(&ws);
}
