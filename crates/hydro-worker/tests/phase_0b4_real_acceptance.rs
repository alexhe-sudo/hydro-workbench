//! Phase 0B4 real-project end-to-end acceptance tests:
//! 1. Real EPANET municipal looped network (Net1.inp): import -> map view -> multi-pipe marquee
//!    Patch -> branch -> independent Worker solve -> 4-axis audit -> scenario comparison ->
//!    editable Word (.docx) export -> 100% numeric alignment against raw facts.json.
//! 2. Real SWMM urban drainage network (Example1.inp): import -> map view -> multi-conduit
//!    marquee Patch -> branch -> independent Worker solve -> 4-axis boundary checks (1D missing
//!    terrain & disabled water quality) -> comparison -> Word export -> 100% facts.json alignment.
//! 3. Four-axis trap matrix: underpressure / 2D-without-terrain / disabled water quality never
//!    collapse to a false PASS in either service results or exported Word calculation books.
#![cfg(windows)]

use hydro_domain::{
    catalog::{K9, PipeCatalog, RC_II},
    cost::PriceBook,
    evaluation::ModelCapabilities,
    facts::{DataSufficiency, EngineeringCompliance, ExecutionStatus, NumericalHealth},
    patch::{Attribute, ElementSelector, PatchOperation, PatchPlan, ValueChange},
    report::format_fixed,
    rules::{RuleOutcomeStatus, RuleSet, ScenarioType},
    units::{PressureUnit, Ratio},
};
use hydro_host::{
    application::{ReportExportOptions, RunOptions, WorkspaceService},
    network_view::CoordMode,
    protocol::{Facts, SwmmFacts},
    report::DocxRenderOptions,
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const PA_PER_MPA: f64 = 1_000_000.0;
const FOOT_M: f64 = 0.3048;
const CFS_TO_M3S: f64 = 0.028_316_846_592;

fn worker() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_hydro-worker"))
}

fn repo_root() -> PathBuf {
    fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap()
}

fn fixture(dir: &str, name: &str) -> PathBuf {
    repo_root().join("fixtures").join(dir).join(name)
}

fn acceptance_output_dir() -> PathBuf {
    let dir = repo_root().join("target").join("0b4-acceptance");
    fs::create_dir_all(&dir).unwrap();
    dir
}

struct Root(PathBuf);

impl Root {
    fn new(case: &str) -> Self {
        let path = worker()
            .parent()
            .unwrap()
            .join(format!("e2e-0b4-{case}-{}", std::process::id()));
        if path.exists() {
            let _ = fs::remove_dir_all(&path);
        }
        fs::create_dir_all(&path).unwrap();
        assert!(path.to_string_lossy().is_ascii());
        Self(path)
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn read_docx_document_xml(docx_path: &Path, extract_dir: &Path) -> String {
    if extract_dir.exists() {
        let _ = fs::remove_dir_all(extract_dir);
    }
    fs::create_dir_all(extract_dir).unwrap();
    let status = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Add-Type -AssemblyName System.IO.Compression.FileSystem; [System.IO.Compression.ZipFile]::ExtractToDirectory($env:HYDRO_DOCX_SRC, $env:HYDRO_DOCX_DST)",
        ])
        .env("HYDRO_DOCX_SRC", docx_path)
        .env("HYDRO_DOCX_DST", extract_dir)
        .status()
        .unwrap();
    assert!(
        status.success(),
        "failed to extract {}",
        docx_path.display()
    );
    fs::read_to_string(extract_dir.join("word/document.xml")).unwrap()
}

fn assert_docx_tables_unwrapped_with_repeating_headers(document_xml: &str) {
    // 0B4 跨页表头优化：6 张动态表格的外层行级 SDT 均已展开为 <w:tbl> 直接子 <w:tr>
    for row_tag in [
        "table.key_metrics",
        "table.rule_checks",
        "table.cost_summary",
        "table.comparison_metrics",
        "table.comparison_rules",
        "table.evidence_traces",
    ] {
        assert!(
            !document_xml.contains(&format!("w:val=\"{row_tag}\"")),
            "dynamic table wrapper SDT {row_tag} should be unwrapped so Word repeats tblHeader across pages"
        );
    }
    assert!(
        document_xml.matches("<w:tblHeader/>").count() >= 6,
        "all 6 dynamic report tables must keep <w:tblHeader/>"
    );
    assert!(
        document_xml.matches("<w:cantSplit/>").count() >= 12,
        "table rows must keep <w:cantSplit/>"
    );
    assert!(
        !document_xml.contains('〔'),
        "exported document.xml must not contain any unreplaced template placeholder"
    );
}

fn epanet_pressure_pa(value: f64, unit: PressureUnit, specific_gravity: f64) -> f64 {
    unit.to_si(value, Ratio(specific_gravity)).0
}

#[test]
fn real_epanet_net1_full_closed_loop_and_docx_facts_alignment() {
    let root = Root::new("net1");
    let service = WorkspaceService::open(&root.0, worker().to_path_buf()).unwrap();
    let catalog = PipeCatalog::default();
    let ruleset = RuleSet::from_json_str(
        &fs::read_to_string(repo_root().join("templates/rules/cn-gb-baseline.json")).unwrap(),
    )
    .unwrap();
    let price_book = PriceBook::from_json_str(
        &fs::read_to_string(repo_root().join("templates/rules/price-book-sample.json")).unwrap(),
    )
    .unwrap();

    // 1. 导入官方真实市政环状给水管网 Net1.inp
    let (project, base_scenario) = service
        .create_project_from_inp(
            "0B4 真实给水工程验收（EPANET Net1）",
            &fixture("0a2", "Net1.inp"),
            ScenarioType::Normal,
            "真实 24h 环状给水管网（含水池、水泵、水箱与需水时变曲线）",
        )
        .unwrap();
    assert_eq!(project.engine, "epanet");

    // 2. 校验管网拓扑地图视图（有真实平面坐标 → NormalizedPlanar）
    let initial_view = service
        .get_scenario_network_view(&base_scenario.scenario_id)
        .unwrap();
    assert_eq!(initial_view.coord_mode, CoordMode::NormalizedPlanar);
    assert_eq!(initial_view.nodes.len(), 11);
    assert_eq!(initial_view.links.len(), 13);
    assert!(!initial_view.has_results);
    assert!(initial_view.nodes.iter().all(|n| n.raw_coord.is_some()));

    // 3. 独立 Worker 求解基准工况
    let run_opts = RunOptions {
        default_series: Some(K9.to_owned()),
        ..RunOptions::default()
    };
    let base_run = service
        .run_scenario(
            &base_scenario.scenario_id,
            &run_opts,
            &ruleset,
            &price_book,
            &catalog,
        )
        .unwrap();
    assert_eq!(
        base_run.evaluation.summary.execution,
        ExecutionStatus::Success
    );
    assert_eq!(base_run.evaluation.summary.numerical, NumericalHealth::Pass);

    let solved_base_view = service
        .get_scenario_network_view(&base_scenario.scenario_id)
        .unwrap();
    assert!(solved_base_view.has_results);
    assert!(
        solved_base_view
            .nodes
            .iter()
            .any(|n| n.pressure_series_mpa.len() >= 25),
        "Net1 24h EPS must populate node pressure time series for ECharts"
    );
    assert!(
        solved_base_view
            .links
            .iter()
            .any(|l| l.max_velocity_ms.is_some()),
        "Net1 solved view must populate per-link max velocity"
    );

    // 4. 模拟地图框选 4 根小管径支管批量升径（UpgradeDiameter）并冻结预览
    let patch_plan = PatchPlan {
        operations: vec![PatchOperation::UpgradeDiameter {
            selector: ElementSelector::ByIds(vec![
                "31".into(),
                "122".into(),
                "113".into(),
                "121".into(),
            ]),
            series: K9.into(),
            step: 1,
            use_inner_diameter: false,
            update_roughness: false,
        }],
    };
    let preview = service
        .preview_scenario_patch(
            &base_scenario.scenario_id,
            &patch_plan,
            &catalog,
            Some(K9),
            &price_book,
        )
        .unwrap();
    assert_eq!(preview.preview.resolved_element_ids.len(), 4);
    assert_eq!(preview.preview.diffs.len(), 4);
    assert!(
        preview.cost_comparison.delta_cost_cny > 0.0,
        "upgrading 4 pipes must increase estimated pipe cost"
    );

    // 5. 分叉子工况并调用独立 Worker 重算
    let upgraded_scenario = service
        .branch_scenario(
            &base_scenario.scenario_id,
            "支管框选批量升径方案（K9+1档）",
            ScenarioType::Normal,
            &patch_plan,
            &preview.preview,
            &catalog,
            "框选 31/122/113/121 四根支管统一升径一档，改善局部水头损失",
        )
        .unwrap();
    let target_run = service
        .run_scenario(
            &upgraded_scenario.scenario_id,
            &run_opts,
            &ruleset,
            &price_book,
            &catalog,
        )
        .unwrap();
    assert_eq!(
        target_run.evaluation.summary.execution,
        ExecutionStatus::Success
    );

    // 6. 工况对比与同源报告预览
    let comparison = service
        .compare_scenarios(
            &base_scenario.scenario_id,
            &upgraded_scenario.scenario_id,
            &catalog,
            Some(K9),
            &price_book,
        )
        .unwrap();
    assert!(comparison.base_run.is_some());
    assert!(comparison.target_run.is_some());
    assert!(comparison.cost_comparison.delta_cost_cny > 0.0);
    assert!(
        comparison
            .metric_deltas
            .iter()
            .any(|m| m.metric_key == "water.min_pressure_pa" && m.delta.is_some())
    );

    // 7. 导出真实工程可编辑 Word 计算书（使用仓内真实母版）
    let out_dir = acceptance_output_dir();
    let docx_path = out_dir.join("real_epanet_net1_comparison.docx");
    let vm_path = out_dir.join("real_epanet_net1_vm.json");
    let charts_dir = out_dir.join("charts-net1");
    let export_opts = ReportExportOptions {
        report_title: Some("0B4 真实给水管网（EPANET Net1）水力计算与支管改造对比计算书".into()),
        author_note: "0B4 阶段端到端真实项目验收生成；含 24h 延时模拟、四轴审计与框选升径对比。"
            .into(),
        default_series: Some(K9.into()),
        render: DocxRenderOptions {
            template_path: Some(
                repo_root().join("templates/reports/hydro-calc-book-template.docx"),
            ),
            view_model_json_path: Some(vm_path.clone()),
            charts_dir: Some(charts_dir),
            ..DocxRenderOptions::default()
        },
    };
    let exported = service
        .export_report_docx(
            &upgraded_scenario.scenario_id,
            Some(&base_scenario.scenario_id),
            &catalog,
            &price_book,
            &export_opts,
            &docx_path,
        )
        .unwrap();
    assert!(docx_path.is_file());
    assert!(vm_path.is_file());
    assert_eq!(exported.view_model.figures.len(), 2);

    // 8. 100% 数值对齐核验：直读落盘 facts.json → 逐项比对 ReportViewModel 与 .docx XML
    let raw_facts_path = target_run
        .run
        .facts_path
        .as_deref()
        .expect("successful EPANET run must persist facts.json");
    let raw_facts: Facts =
        serde_json::from_slice(&fs::read(raw_facts_path).unwrap()).expect("valid EPANET facts");
    let expected_min_p_mpa = format_fixed(
        epanet_pressure_pa(
            raw_facts.internal.minimum_pressure.value,
            raw_facts.pressure_unit,
            1.0,
        ) / PA_PER_MPA,
        3,
    );
    let vel_scale = if raw_facts.velocity_unit.eq_ignore_ascii_case("ft/s") {
        FOOT_M
    } else {
        1.0
    };
    let expected_max_v_ms = format_fixed(raw_facts.internal.maximum_velocity.value * vel_scale, 2);

    let document_xml = read_docx_document_xml(&docx_path, &root.0.join("extract-net1"));
    assert_docx_tables_unwrapped_with_repeating_headers(&document_xml);
    assert!(
        document_xml.contains(&expected_min_p_mpa),
        "Word calculation book must contain exact facts.json min pressure {expected_min_p_mpa} MPa"
    );
    assert!(
        document_xml.contains(&expected_max_v_ms),
        "Word calculation book must contain exact facts.json max velocity {expected_max_v_ms} m/s"
    );
    assert!(document_xml.contains("项目筛查参考") && document_xml.contains("最低服务水压"));
    assert!(!document_xml.contains("GB 50013-2018 7.1.6"));
    assert!(document_xml.contains(&target_run.run.run_id));
}

#[test]
fn real_swmm_example1_full_closed_loop_and_docx_facts_alignment() {
    let root = Root::new("example1");
    let service = WorkspaceService::open(&root.0, worker().to_path_buf()).unwrap();
    let catalog = PipeCatalog::default();
    let ruleset = RuleSet::from_json_str(
        &fs::read_to_string(repo_root().join("templates/rules/cn-gb-baseline.json")).unwrap(),
    )
    .unwrap();
    let price_book = PriceBook::from_json_str(
        &fs::read_to_string(repo_root().join("templates/rules/price-book-sample.json")).unwrap(),
    )
    .unwrap();

    // 1. 导入 USEPA 官方真实排水管网算例 Example1.inp
    let (project, base_scenario) = service
        .create_project_from_inp(
            "0B4 真实排水工程验收（USEPA Example1）",
            &fixture("0a4", "Example1.inp"),
            ScenarioType::DesignStorm,
            "USEPA SWMM 官方 14 节点 13 管段 36h 设计暴雨演进基准",
        )
        .unwrap();
    assert_eq!(project.engine, "swmm");

    let initial_view = service
        .get_scenario_network_view(&base_scenario.scenario_id)
        .unwrap();
    assert_eq!(initial_view.coord_mode, CoordMode::NormalizedPlanar);
    assert_eq!(initial_view.nodes.len(), 14);
    assert_eq!(initial_view.links.len(), 13);

    // 2. 独立 Worker 求解基准工况（一维缺地表地形 + 未启用水质模块）
    let run_opts = RunOptions {
        default_series: Some(RC_II.to_owned()),
        capabilities: ModelCapabilities {
            has_1d_network: true,
            has_surface_2d_coupling: false,
            is_calibrated: false,
            water_quality_enabled: false,
            has_ground_elevation_data: false,
            accident_baseline_demand_m3s: None,
        },
        ..RunOptions::default()
    };
    let base_run = service
        .run_scenario(
            &base_scenario.scenario_id,
            &run_opts,
            &ruleset,
            &price_book,
            &catalog,
        )
        .unwrap();
    assert_eq!(
        base_run.evaluation.summary.execution,
        ExecutionStatus::Success
    );
    assert_eq!(base_run.evaluation.summary.numerical, NumericalHealth::Pass);
    // 一维缺地表地形必须拒绝给道路积水合规结论，且未启用水质时水质规则为 NotApplicable
    let road_rule = base_run
        .evaluation
        .rule_outcomes
        .iter()
        .find(|r| r.rule_id == "drainage.road_ponding_depth")
        .unwrap();
    assert_eq!(road_rule.status, RuleOutcomeStatus::Unknown);
    assert!(road_rule.reason.contains("地表地形"));
    let wq_rule = base_run
        .evaluation
        .rule_outcomes
        .iter()
        .find(|r| r.rule_id == "water_quality.continuity_applicable")
        .unwrap();
    assert_eq!(wq_rule.status, RuleOutcomeStatus::NotApplicable);
    assert_eq!(
        base_run.evaluation.summary.data,
        DataSufficiency::Incomplete
    );
    assert_ne!(
        base_run.evaluation.summary.compliance,
        EngineeringCompliance::Compliant
    );

    // 3. 模拟框选 5 根主干排水管批量扩径（Multiplier 1.5）并冻结预览
    let patch_plan = PatchPlan {
        operations: vec![PatchOperation::SetAttribute {
            selector: ElementSelector::ByIds(vec![
                "7".into(),
                "8".into(),
                "10".into(),
                "15".into(),
                "16".into(),
            ]),
            attribute: Attribute::Diameter,
            value: ValueChange::Multiplier(1.5),
        }],
    };
    let preview = service
        .preview_scenario_patch(
            &base_scenario.scenario_id,
            &patch_plan,
            &catalog,
            Some(RC_II),
            &price_book,
        )
        .unwrap();
    assert_eq!(preview.preview.resolved_element_ids.len(), 5);
    assert_eq!(preview.preview.diffs.len(), 5);

    // 4. 分叉子工况并调用独立 Worker 重算
    let upgraded_scenario = service
        .branch_scenario(
            &base_scenario.scenario_id,
            "干管框选扩径1.5倍方案",
            ScenarioType::DesignStorm,
            &patch_plan,
            &preview.preview,
            &catalog,
            "扩径 7/8/10/15/16 五根主干圆管，对比设计暴雨工况溢流与流速响应",
        )
        .unwrap();
    let target_run = service
        .run_scenario(
            &upgraded_scenario.scenario_id,
            &run_opts,
            &ruleset,
            &price_book,
            &catalog,
        )
        .unwrap();
    assert_eq!(
        target_run.evaluation.summary.execution,
        ExecutionStatus::Success
    );

    let solved_target_view = service
        .get_scenario_network_view(&upgraded_scenario.scenario_id)
        .unwrap();
    assert!(solved_target_view.has_results);
    assert!(
        solved_target_view
            .links
            .iter()
            .all(|l| l.max_relative_depth.is_some()),
        "all 13 circular conduits in Example1 must expose strict h/D max_relative_depth"
    );

    // 5. 导出真实排水工程可编辑 Word 计算书
    let out_dir = acceptance_output_dir();
    let docx_path = out_dir.join("real_swmm_example1_comparison.docx");
    let vm_path = out_dir.join("real_swmm_example1_vm.json");
    let charts_dir = out_dir.join("charts-example1");
    let export_opts = ReportExportOptions {
        report_title: Some("0B4 真实排水管网（USEPA Example1）暴雨演进与扩径对比计算书".into()),
        author_note: "0B4 阶段端到端真实排水验收；一维缺地形道路积水严格保留 UNKNOWN 边界声明。"
            .into(),
        default_series: Some(RC_II.into()),
        render: DocxRenderOptions {
            template_path: Some(
                repo_root().join("templates/reports/hydro-calc-book-template.docx"),
            ),
            view_model_json_path: Some(vm_path.clone()),
            charts_dir: Some(charts_dir),
            ..DocxRenderOptions::default()
        },
    };
    let exported = service
        .export_report_docx(
            &upgraded_scenario.scenario_id,
            Some(&base_scenario.scenario_id),
            &catalog,
            &price_book,
            &export_opts,
            &docx_path,
        )
        .unwrap();
    assert!(docx_path.is_file());
    assert!(vm_path.is_file());
    assert_eq!(exported.view_model.figures.len(), 2);

    // 6. 100% 数值对齐核验：直读落盘 SWMM facts.json 与 .docx XML 逐项核对
    let raw_facts_path = target_run
        .run
        .facts_path
        .as_deref()
        .expect("successful SWMM run must persist facts.json");
    let raw_facts: SwmmFacts =
        serde_json::from_slice(&fs::read(raw_facts_path).unwrap()).expect("valid SWMM facts");
    let expected_hd = format_fixed(
        raw_facts
            .internal
            .relative_water_depth
            .as_ref()
            .unwrap()
            .value,
        3,
    );
    let vel_scale = if raw_facts.velocity_unit.eq_ignore_ascii_case("ft/s") {
        FOOT_M
    } else {
        1.0
    };
    let expected_vel = format_fixed(
        raw_facts.internal.velocity.as_ref().unwrap().value * vel_scale,
        2,
    );
    let flow_scale = if raw_facts.flow_unit.eq_ignore_ascii_case("CFS") {
        CFS_TO_M3S
    } else {
        1.0
    };
    let expected_flood = format_fixed(
        raw_facts.internal.flooding_rate.as_ref().unwrap().value * flow_scale,
        3,
    );

    let document_xml = read_docx_document_xml(&docx_path, &root.0.join("extract-example1"));
    assert_docx_tables_unwrapped_with_repeating_headers(&document_xml);
    assert!(
        document_xml.contains(&expected_hd),
        "Word report must contain exact facts.json h/D = {expected_hd}"
    );
    assert!(
        document_xml.contains(&expected_vel),
        "Word report must contain exact facts.json max velocity = {expected_vel} m/s"
    );
    assert!(
        document_xml.contains(&expected_flood),
        "Word report must contain exact facts.json max flooding = {expected_flood} m³/s"
    );
    assert!(document_xml.contains("项目筛查参考") && document_xml.contains("道路积水深度"));
    assert!(!document_xml.contains("GB 55027-2022 4.1.6"));
    assert!(document_xml.contains("缺乏地表地形"));
    assert!(document_xml.contains(&target_run.run.run_id));
}

#[test]
fn four_axis_trap_scenarios_never_produce_false_pass_in_service_and_report() {
    let root = Root::new("traps");
    let service = WorkspaceService::open(&root.0, worker().to_path_buf()).unwrap();
    let catalog = PipeCatalog::default();
    let ruleset = RuleSet::cn_gb_baseline();
    let price_book = PriceBook::sample_reference();

    // 陷阱 A：EPANET 收敛但严重欠压/负压 → Execution=Success, Numerical=Warn, Compliance=Violation, Data=Unverified
    let (_p_low, s_low) = service
        .create_project_from_inp(
            "陷阱A-给水欠压",
            &fixture("0a2", "low.inp"),
            ScenarioType::Normal,
            "",
        )
        .unwrap();
    let low_res = service
        .run_scenario(
            &s_low.scenario_id,
            &RunOptions::default(),
            &ruleset,
            &price_book,
            &catalog,
        )
        .unwrap();
    assert_eq!(
        low_res.evaluation.summary.execution,
        ExecutionStatus::Success
    );
    assert_eq!(low_res.evaluation.summary.numerical, NumericalHealth::Warn);
    assert_eq!(
        low_res.evaluation.summary.compliance,
        EngineeringCompliance::Violation
    );
    assert_eq!(low_res.evaluation.summary.data, DataSufficiency::Unverified);

    // 陷阱 B：SWMM 勾选了 2D 耦合但缺失地表高程地形（surface2d=true, ground=false）+ 未启水质
    let (_p_swmm, s_swmm) = service
        .create_project_from_inp(
            "陷阱B-二维缺地形与未启水质",
            &fixture("0a3", "partial.inp"),
            ScenarioType::DesignStorm,
            "",
        )
        .unwrap();
    let trap_opts = RunOptions {
        capabilities: ModelCapabilities {
            has_1d_network: true,
            has_surface_2d_coupling: true,
            is_calibrated: true,
            water_quality_enabled: false,
            has_ground_elevation_data: false,
            accident_baseline_demand_m3s: None,
        },
        ..RunOptions::default()
    };
    let swmm_res = service
        .run_scenario(
            &s_swmm.scenario_id,
            &trap_opts,
            &ruleset,
            &price_book,
            &catalog,
        )
        .unwrap();
    assert_eq!(
        swmm_res.evaluation.summary.execution,
        ExecutionStatus::Success
    );
    assert_eq!(
        swmm_res.evaluation.summary.data,
        DataSufficiency::Incomplete
    );
    assert_ne!(
        swmm_res.evaluation.summary.compliance,
        EngineeringCompliance::Compliant
    );
    let road = swmm_res
        .evaluation
        .rule_outcomes
        .iter()
        .find(|r| r.rule_id == "drainage.road_ponding_depth")
        .unwrap();
    assert_eq!(road.status, RuleOutcomeStatus::Unknown);
    let wq = swmm_res
        .evaluation
        .rule_outcomes
        .iter()
        .find(|r| r.rule_id == "water_quality.continuity_applicable")
        .unwrap();
    assert_eq!(wq.status, RuleOutcomeStatus::NotApplicable);

    // 导出陷阱 B 计算书并确认报告四轴同样拒绝虚假 PASS
    let trap_docx = root.0.join("trap_b_report.docx");
    let exported = service
        .export_report_docx(
            &s_swmm.scenario_id,
            None,
            &catalog,
            &price_book,
            &ReportExportOptions::default(),
            &trap_docx,
        )
        .unwrap();
    assert_eq!(
        exported.view_model.four_axis.execution.status_code,
        "Success"
    );
    assert_ne!(
        exported.view_model.four_axis.compliance.status_code,
        "Compliant"
    );
    assert_eq!(exported.view_model.four_axis.data.status_code, "Incomplete");
    let xml = read_docx_document_xml(&trap_docx, &root.0.join("extract-trap"));
    assert_docx_tables_unwrapped_with_repeating_headers(&xml);
    assert!(xml.contains("未知 (Unknown)"));
    assert!(xml.contains("不适用 (NotApplicable)"));
}
