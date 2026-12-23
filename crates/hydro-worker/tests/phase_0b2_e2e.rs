//! Phase 0B2 end-to-end report tests: real worker -> SQLite(WAL) -> report view model -> Word.
#![cfg(windows)]

use hydro_domain::{
    catalog::{K9, PipeCatalog, RC_II},
    cost::{CostCompleteness, PriceBook, PriceEntry},
    facts::{DataSufficiency, EngineeringCompliance, ExecutionStatus, NumericalHealth},
    patch::{ElementSelector, PatchOperation, PatchPlan},
    report::{ChartKind, ReportViewModel, format_currency_cny, format_metric_display},
    rules::{RuleOutcomeStatus, RuleSet, ScenarioType},
    units::UnitPriceCnyPerM,
};
use hydro_host::{
    application::{ReportExportOptions, RunOptions, WorkspaceService},
    report::{
        DocxRenderOptions, SidecarReportRenderer, template::build_default_template_docx_bytes,
    },
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn worker() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_hydro-worker"))
}

fn fixture(dir: &str, name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures")
        .join(dir)
        .join(name);
    fs::canonicalize(path).unwrap()
}

struct Root(PathBuf);

impl Root {
    fn new(case: &str) -> Self {
        let path = worker()
            .parent()
            .unwrap()
            .join(format!("e2e-0b2-{case}-{}", std::process::id()));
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

fn epanet_pipe_upgrade_plan() -> PatchPlan {
    PatchPlan {
        operations: vec![PatchOperation::UpgradeDiameter {
            selector: ElementSelector::ByIds(vec!["P".into()]),
            series: K9.into(),
            step: 2,
            use_inner_diameter: false,
            update_roughness: false,
        }],
    }
}

fn swmm_conduit_upgrade_plan() -> PatchPlan {
    PatchPlan {
        operations: vec![PatchOperation::UpgradeDiameter {
            selector: ElementSelector::ByIds(vec!["ROUND".into()]),
            series: RC_II.into(),
            step: 1,
            use_inner_diameter: true,
            update_roughness: false,
        }],
    }
}

fn extended_price_book() -> PriceBook {
    let mut book = PriceBook::sample_reference();
    for (spec_id, material, install) in [("K9-80", 100.0, 40.0), ("RC-II-1200", 700.0, 250.0)] {
        if book.lookup(spec_id).is_none() {
            book.entries.push(PriceEntry {
                spec_id: spec_id.into(),
                material_price_cny_per_m: UnitPriceCnyPerM(material),
                install_price_cny_per_m: UnitPriceCnyPerM(install),
            });
        }
    }
    book
}

fn report_options(
    title: Option<&str>,
    author_note: &str,
    charts_dir: Option<&Path>,
    view_model_json_path: Option<&Path>,
) -> ReportExportOptions {
    ReportExportOptions {
        report_title: title.map(str::to_owned),
        author_note: author_note.to_owned(),
        default_series: None,
        render: DocxRenderOptions {
            template_path: None,
            charts_dir: charts_dir.map(Path::to_path_buf),
            view_model_json_path: view_model_json_path.map(Path::to_path_buf),
            ..DocxRenderOptions::default()
        },
    }
}

fn maybe_preserve_acceptance_file(src: &Path, filename: &str) {
    if let Ok(dir) = std::env::var("HYDRO_0B2_EXPORT_DIR") {
        let dir = PathBuf::from(dir);
        fs::create_dir_all(&dir).unwrap();
        fs::copy(src, dir.join(filename)).unwrap();
    }
}

fn extract_docx(docx: &Path, dest: &Path) -> String {
    if dest.exists() {
        fs::remove_dir_all(dest).unwrap();
    }
    fs::create_dir_all(dest).unwrap();
    let status = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Add-Type -AssemblyName System.IO.Compression.FileSystem; [System.IO.Compression.ZipFile]::ExtractToDirectory($env:HYDRO_DOCX_SRC, $env:HYDRO_DOCX_DST)",
        ])
        .env("HYDRO_DOCX_SRC", docx)
        .env("HYDRO_DOCX_DST", dest)
        .status()
        .unwrap();
    assert!(status.success(), "failed to extract {}", docx.display());
    fs::read_to_string(dest.join("word/document.xml")).unwrap()
}

fn metric<'a>(
    view_model: &'a ReportViewModel,
    key: &str,
) -> &'a hydro_domain::report::FormattedQuantity {
    view_model
        .key_metrics
        .iter()
        .find(|metric| metric.metric_key == key)
        .unwrap_or_else(|| panic!("missing key metric {key}"))
}

fn rule<'a>(
    view_model: &'a ReportViewModel,
    rule_id: &str,
) -> &'a hydro_domain::report::RuleCheckRowView {
    view_model
        .rule_checks
        .iter()
        .find(|rule| rule.rule_id == rule_id)
        .unwrap_or_else(|| panic!("missing rule check {rule_id}"))
}

fn assert_png(path: &Path) {
    let bytes =
        fs::read(path).unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    assert!(bytes.len() > 8, "{} is empty", path.display());
    assert_eq!(
        &bytes[..8],
        b"\x89PNG\r\n\x1a\n",
        "{} is not a PNG",
        path.display()
    );
}

fn assert_evidence_contract(
    view_model: &ReportViewModel,
    scenario_id: &str,
    run_id: &str,
    simulation_key: Option<&str>,
    doc_hash: &str,
) {
    assert_eq!(
        view_model.evidence_traces.len(),
        view_model.key_metrics.len() + view_model.rule_checks.len(),
        "every key metric and every rule outcome must be traced"
    );
    for trace in &view_model.evidence_traces {
        assert_eq!(trace.scenario_id, scenario_id);
        assert_eq!(trace.run_id.as_deref(), Some(run_id));
        assert_eq!(trace.simulation_key.as_deref(), simulation_key);
        assert_eq!(trace.doc_hash, doc_hash);
        assert!(!trace.display_value.trim().is_empty());
        assert!(!trace.raw_value_repr.trim().is_empty());
        assert!(!trace.source_basis.trim().is_empty());
        assert!(!trace.trace_id.is_empty());
    }
    for metric in &view_model.key_metrics {
        let trace = view_model
            .evidence_traces
            .iter()
            .find(|trace| trace.metric_or_rule == metric.metric_key)
            .unwrap_or_else(|| panic!("missing metric trace {}", metric.metric_key));
        assert_eq!(
            trace.raw_value_repr,
            format!("{} {}", metric.raw_value, metric.raw_unit)
        );
        assert_eq!(
            trace.source_basis,
            format!("facts.json / {}", metric.source_label_zh)
        );
    }
    for outcome in &view_model.rule_checks {
        let trace = view_model
            .evidence_traces
            .iter()
            .find(|trace| trace.metric_or_rule == outcome.rule_id)
            .unwrap_or_else(|| panic!("missing rule trace {}", outcome.rule_id));
        assert_eq!(trace.display_value, outcome.observed_display);
        assert!(
            trace.source_basis.contains(&outcome.standard) || trace.source_basis == outcome.name,
            "rule trace {} has unexpected source basis {}",
            outcome.rule_id,
            trace.source_basis
        );
    }
}

fn assert_traceable_docx_parts(extracted: &Path, xml: &str, chart_count: usize) {
    assert!(
        xml.contains("w:tblHeader"),
        "table headers must repeat across pages"
    );
    assert!(
        xml.contains("w:cantSplit"),
        "table rows must not split across pages"
    );
    assert!(!xml.contains("〔"), "unreplaced placeholder start found");
    assert!(!xml.contains("〕"), "unreplaced placeholder end found");
    let rels = fs::read_to_string(extracted.join("word/_rels/document.xml.rels")).unwrap();
    for index in 1..=chart_count {
        let media = extracted.join(format!("word/media/hydro_chart_{index}.png"));
        assert_png(&media);
        assert!(
            rels.contains(&format!("media/hydro_chart_{index}.png")),
            "missing relationship for chart {index}"
        );
    }
    let blip_count = xml.matches("r:embed=").count();
    assert!(
        blip_count >= chart_count,
        "expected at least {chart_count} embedded images, found {blip_count}"
    );
}

#[test]
fn epanet_low_pressure_single_and_comparison_report_docx_e2e() {
    let root = Root::new("epanet-report");
    let catalog = PipeCatalog::default();
    let ruleset = RuleSet::cn_gb_baseline();
    let price_book = extended_price_book();
    let options = RunOptions::default();

    let service = WorkspaceService::open(&root.0, worker().to_path_buf()).unwrap();
    let (project, root_scenario) = service
        .create_project_from_inp(
            "低水压计算书",
            &fixture("0a2", "low.inp"),
            ScenarioType::Normal,
            "0B2 基准工况",
        )
        .unwrap();

    let baseline = service
        .run_scenario(
            &root_scenario.scenario_id,
            &options,
            &ruleset,
            &price_book,
            &catalog,
        )
        .unwrap();
    assert_eq!(
        baseline.evaluation.summary.execution,
        ExecutionStatus::Success
    );
    assert_eq!(baseline.evaluation.summary.numerical, NumericalHealth::Warn);
    assert_eq!(
        baseline.evaluation.summary.compliance,
        EngineeringCompliance::Violation
    );
    assert_eq!(
        baseline.evaluation.summary.data,
        DataSufficiency::Unverified
    );
    let baseline_pressure = baseline
        .evaluation
        .rule_outcomes
        .iter()
        .find(|outcome| outcome.rule_id == "water.min_service_pressure")
        .unwrap();
    assert_eq!(baseline_pressure.status, RuleOutcomeStatus::Violation);
    let baseline_pressure_value = baseline_pressure.observed_value.unwrap();

    let single_charts = root.0.join("charts-single");
    let single_view_model_path = root.0.join("report_view_model.json");
    let single_docx = root.0.join("single_water_low.docx");
    let single_options = report_options(
        Some("低水压基准工况计算书"),
        "0B2 单工况导出",
        Some(&single_charts),
        Some(&single_view_model_path),
    );
    let single = service
        .export_report_docx(
            &root_scenario.scenario_id,
            None,
            &catalog,
            &price_book,
            &single_options,
            &single_docx,
        )
        .unwrap();
    assert_eq!(single.artifact.renderer_name, "rust-ooxml-template");
    assert_eq!(single.artifact.docx_path, single_docx);
    maybe_preserve_acceptance_file(&single_docx, "single_water_low.docx");
    maybe_preserve_acceptance_file(&single_view_model_path, "single_water_low_vm.json");
    assert_eq!(
        single.artifact.view_model_path.as_deref(),
        Some(single_view_model_path.as_path())
    );
    assert!(single_view_model_path.is_file());
    let saved_view_model = fs::read_to_string(&single_view_model_path).unwrap();
    assert_eq!(
        serde_json::from_str::<ReportViewModel>(&saved_view_model).unwrap(),
        single.view_model
    );
    assert_eq!(single.artifact.chart_png_paths.len(), 1);
    assert_eq!(single.artifact.chart_svg_paths.len(), 1);
    assert_png(&single.artifact.chart_png_paths[0]);
    assert!(single.artifact.chart_svg_paths[0].is_file());
    assert!(single_charts.join("figure.primary_chart.png").is_file());
    assert!(single_charts.join("figure.primary_chart.svg").is_file());

    let single_vm = &single.view_model;
    assert_eq!(single_vm.metadata.report_title, "低水压基准工况计算书");
    assert_eq!(single_vm.metadata.author_note, "0B2 单工况导出");
    assert_eq!(single_vm.metadata.project_id, project.project_id);
    assert_eq!(single_vm.metadata.scenario_id, root_scenario.scenario_id);
    assert_eq!(
        single_vm.metadata.run_id.as_deref(),
        Some(baseline.run.run_id.as_str())
    );
    assert_eq!(single_vm.metadata.doc_hash, root_scenario.doc_hash);
    assert_eq!(
        single_vm.metadata.simulation_key,
        baseline.run.simulation_key
    );
    assert_eq!(single_vm.metadata.engine_name, "EPANET");
    assert_eq!(single_vm.metadata.discipline_label, "给水");
    assert!(single_vm.metadata.generated_at.ends_with(" UTC"));
    assert_eq!(single_vm.metadata.generated_at.len(), 23);
    assert_eq!(single_vm.metadata.base_scenario_id, None);
    assert!(single_vm.comparison.is_none());
    assert_eq!(single_vm.figures.len(), 1);
    assert_eq!(single_vm.figures[0].figure_id, "figure.primary_chart");
    assert_eq!(single_vm.figures[0].figure_number, "图 1");
    assert_eq!(single_vm.figures[0].kind, ChartKind::Bar);
    assert_eq!(single_vm.figures[0].y_unit, "MPa");
    assert!(
        single_vm.figures[0]
            .reference_lines
            .iter()
            .any(|line| (line.value - 0.14).abs() < 1e-12)
    );
    assert_eq!(single_vm.four_axis.compliance.status_code, "Violation");

    let pressure = metric(single_vm, "water.min_pressure_pa");
    assert_eq!(pressure.raw_unit, "Pa");
    assert!((pressure.raw_value - baseline_pressure_value).abs() < 1e-3);
    let expected_pressure = format!("{:.3}", pressure.raw_value / 1_000_000.0);
    assert_eq!(pressure.display_value, expected_pressure);
    assert_eq!(pressure.display_unit, "MPa");
    let expected_pressure_display =
        format_metric_display("water.min_pressure_pa", pressure.raw_value, "Pa").0;
    assert_eq!(pressure.display_value, expected_pressure_display);
    assert_evidence_contract(
        single_vm,
        &root_scenario.scenario_id,
        &baseline.run.run_id,
        baseline.run.simulation_key.as_deref(),
        &root_scenario.doc_hash,
    );

    let extracted_single = root.0.join("extracted-single");
    let single_xml = extract_docx(&single_docx, &extracted_single);
    assert!(
        single_xml.contains("违规 (Violation)"),
        "single report must state violation"
    );
    assert!(
        !single_xml.contains("(Pass)"),
        "single low-pressure report must not claim numeric/engineering PASS"
    );
    assert!(
        single_xml.contains(&expected_pressure),
        "minimum pressure MPa missing in docx"
    );
    assert!(single_xml.contains("低水压基准工况计算书"));
    assert!(single_xml.contains("0B2 单工况导出"));
    assert_traceable_docx_parts(&extracted_single, &single_xml, 1);
    assert!(
        !extracted_single
            .join("word/media/hydro_chart_2.png")
            .exists()
    );

    let plan = epanet_pipe_upgrade_plan();
    let preview = service
        .preview_scenario_patch(
            &root_scenario.scenario_id,
            &plan,
            &catalog,
            None,
            &price_book,
        )
        .unwrap();
    assert_eq!(preview.base_cost.completeness, CostCompleteness::Complete);
    assert_eq!(preview.target_cost.completeness, CostCompleteness::Complete);
    let child = service
        .branch_scenario(
            &root_scenario.scenario_id,
            "P 升径 K9 DN150",
            ScenarioType::Normal,
            &plan,
            &preview.preview,
            &catalog,
            "0B2 子工况",
        )
        .unwrap();
    let upgraded = service
        .run_scenario(
            &child.scenario_id,
            &options,
            &ruleset,
            &price_book,
            &catalog,
        )
        .unwrap();
    assert_eq!(
        upgraded.evaluation.summary.execution,
        ExecutionStatus::Success
    );
    assert_eq!(upgraded.evaluation.summary.numerical, NumericalHealth::Pass);
    assert_eq!(
        upgraded.evaluation.summary.compliance,
        EngineeringCompliance::Compliant
    );
    let upgraded_pressure = upgraded
        .evaluation
        .rule_outcomes
        .iter()
        .find(|outcome| outcome.rule_id == "water.min_service_pressure")
        .unwrap();
    assert_eq!(upgraded_pressure.status, RuleOutcomeStatus::Compliant);
    assert!(upgraded_pressure.observed_value.unwrap() > 140_000.0);

    let comparison_charts = root.0.join("charts-comparison");
    let comparison_vm_path = root.0.join("report_comparison_view_model.json");
    let comparison_docx = root.0.join("comparison_water_upgrade.docx");
    let comparison_options = report_options(
        None,
        "0B2 优化 vs 基准",
        Some(&comparison_charts),
        Some(&comparison_vm_path),
    );
    let compared = service
        .export_report_docx(
            &child.scenario_id,
            Some(&root_scenario.scenario_id),
            &catalog,
            &price_book,
            &comparison_options,
            &comparison_docx,
        )
        .unwrap();
    assert!(comparison_vm_path.is_file());
    maybe_preserve_acceptance_file(&comparison_docx, "comparison_water_upgrade.docx");
    maybe_preserve_acceptance_file(&comparison_vm_path, "comparison_water_upgrade_vm.json");
    assert_eq!(compared.artifact.chart_png_paths.len(), 2);
    assert_eq!(compared.artifact.chart_svg_paths.len(), 2);
    for png in &compared.artifact.chart_png_paths {
        assert_png(png);
    }
    assert!(comparison_charts.join("figure.primary_chart.png").is_file());
    assert!(
        comparison_charts
            .join("figure.comparison_chart.png")
            .is_file()
    );
    assert!(
        comparison_charts
            .join("figure.comparison_chart.svg")
            .is_file()
    );

    let compared_vm = &compared.view_model;
    let expected_default_title =
        format!("{} — {} 给水/排水管网水力计算书", project.name, child.name);
    assert_eq!(compared_vm.metadata.report_title, expected_default_title);
    assert_eq!(compared_vm.metadata.scenario_id, child.scenario_id);
    assert_eq!(
        compared_vm.metadata.base_scenario_id.as_deref(),
        Some(root_scenario.scenario_id.as_str())
    );
    assert_eq!(
        compared_vm.metadata.base_scenario_name.as_deref(),
        Some(root_scenario.name.as_str())
    );
    assert_eq!(
        compared_vm.metadata.run_id.as_deref(),
        Some(upgraded.run.run_id.as_str())
    );
    assert_eq!(compared_vm.metadata.doc_hash, child.doc_hash);
    assert_eq!(compared_vm.figures.len(), 2);
    assert_eq!(compared_vm.figures[0].figure_id, "figure.primary_chart");
    assert_eq!(compared_vm.figures[0].figure_number, "图 1");
    assert_eq!(compared_vm.figures[1].figure_id, "figure.comparison_chart");
    assert_eq!(compared_vm.figures[1].figure_number, "图 2");
    assert_eq!(compared_vm.figures[1].kind, ChartKind::GroupedBar);
    assert_eq!(compared_vm.figures[1].y_unit, "MPa");
    assert_eq!(compared_vm.figures[1].series.len(), 2);
    assert!(compared_vm.figures[1].series[0].name.starts_with("基准："));
    assert!(compared_vm.figures[1].series[1].name.starts_with("目标："));
    assert_eq!(compared_vm.four_axis.compliance.status_code, "Compliant");

    let comparison = compared_vm.comparison.as_ref().expect("comparison view");
    let expected_delta = format!(
        "+{} 元",
        format_currency_cny(upgraded.cost.total_cost_cny - baseline.cost.total_cost_cny)
    );
    assert_eq!(comparison.delta_cost_display, expected_delta);
    assert_eq!(
        comparison.base_cost_display,
        format!("{} 元", format_currency_cny(baseline.cost.total_cost_cny))
    );
    assert_eq!(
        comparison.target_cost_display,
        format!("{} 元", format_currency_cny(upgraded.cost.total_cost_cny))
    );
    assert!(comparison.cost_completeness_note.contains("基准方案"));
    assert!(comparison.cost_completeness_note.contains("目标方案"));
    assert!(comparison.cost_completeness_note.contains("完整"));
    let pressure_row = comparison
        .metric_rows
        .iter()
        .find(|row| row.metric_key == "water.min_pressure_pa")
        .unwrap();
    assert_eq!(pressure_row.unit_display, "MPa");
    assert_eq!(
        pressure_row.base_display,
        format_metric_display("water.min_pressure_pa", baseline_pressure_value, "Pa").0
    );
    assert_eq!(
        pressure_row.target_display,
        format_metric_display(
            "water.min_pressure_pa",
            upgraded_pressure.observed_value.unwrap(),
            "Pa"
        )
        .0
    );
    let pressure_change = comparison
        .rule_changes
        .iter()
        .find(|change| change.rule_id == "water.min_service_pressure")
        .unwrap();
    assert_eq!(pressure_change.base_status_zh, "违规");
    assert_eq!(pressure_change.target_status_zh, "合规");
    assert_evidence_contract(
        compared_vm,
        &child.scenario_id,
        &upgraded.run.run_id,
        upgraded.run.simulation_key.as_deref(),
        &child.doc_hash,
    );

    let extracted_comparison = root.0.join("extracted-comparison");
    let comparison_xml = extract_docx(&comparison_docx, &extracted_comparison);
    assert!(comparison_xml.contains("违规 (Violation)") || comparison_xml.contains("违规"));
    assert!(comparison_xml.contains("合规 (Compliant)"));
    assert!(
        comparison_xml.contains(&expected_delta),
        "cost delta missing in docx"
    );
    assert!(comparison_xml.contains(&format!(
        "+{} 元",
        format_currency_cny(upgraded.cost.total_cost_cny - baseline.cost.total_cost_cny)
    )));
    assert!(comparison_xml.contains(&pressure_row.target_display));
    assert!(comparison_xml.contains(&pressure_row.base_display));
    assert!(comparison_xml.contains("违规"));
    assert_traceable_docx_parts(&extracted_comparison, &comparison_xml, 2);

    drop(service);
    let reopened = WorkspaceService::open(&root.0, worker().to_path_buf()).unwrap();
    let events = reopened.list_events_after(0, 500).unwrap();
    let exported: Vec<_> = events
        .iter()
        .filter(|event| event.event_type == "report.exported")
        .collect();
    assert_eq!(exported.len(), 2, "two report exports must be recorded");
    let single_event = exported
        .iter()
        .find(|event| {
            serde_json::from_str::<serde_json::Value>(&event.payload_json)
                .ok()
                .and_then(|payload| payload["report_id"].as_str().map(str::to_owned))
                .as_deref()
                == Some(single_vm.metadata.report_id.as_str())
        })
        .expect("single report export event");
    let single_payload: serde_json::Value =
        serde_json::from_str(&single_event.payload_json).unwrap();
    assert_eq!(single_payload["scenario_id"], root_scenario.scenario_id);
    assert!(single_payload["base_scenario_id"].is_null());
    assert_eq!(single_payload["renderer"], "rust-ooxml-template");
    assert_eq!(single_payload["doc_hash"], root_scenario.doc_hash);
    assert_eq!(
        single_payload["docx_path"],
        single_docx.to_string_lossy().as_ref()
    );
    assert_eq!(
        single_event.scenario_id.as_deref(),
        Some(root_scenario.scenario_id.as_str())
    );
    assert_eq!(
        single_event.run_id.as_deref(),
        Some(baseline.run.run_id.as_str())
    );

    let comparison_event = exported
        .iter()
        .find(|event| {
            serde_json::from_str::<serde_json::Value>(&event.payload_json)
                .ok()
                .and_then(|payload| payload["report_id"].as_str().map(str::to_owned))
                .as_deref()
                == Some(compared_vm.metadata.report_id.as_str())
        })
        .expect("comparison report export event");
    let comparison_payload: serde_json::Value =
        serde_json::from_str(&comparison_event.payload_json).unwrap();
    assert_eq!(comparison_payload["scenario_id"], child.scenario_id);
    assert_eq!(
        comparison_payload["base_scenario_id"],
        root_scenario.scenario_id
    );
    assert_eq!(comparison_payload["renderer"], "rust-ooxml-template");
    assert_eq!(comparison_payload["doc_hash"], child.doc_hash);
    assert_eq!(
        comparison_payload["docx_path"],
        comparison_docx.to_string_lossy().as_ref()
    );
    assert_eq!(
        comparison_event.run_id.as_deref(),
        Some(upgraded.run.run_id.as_str())
    );
}

#[test]
fn swmm_partial_fill_and_missing_terrain_report_docx_e2e() {
    let root = Root::new("swmm-report");
    let catalog = PipeCatalog::default();
    let ruleset = RuleSet::cn_gb_baseline();
    let price_book = extended_price_book();
    let options = RunOptions::default();

    let service = WorkspaceService::open(&root.0, worker().to_path_buf()).unwrap();
    let (project, root_scenario) = service
        .create_project_from_inp(
            "部分充满度与地表边界计算书",
            &fixture("0a3", "partial.inp"),
            ScenarioType::DrainageCheck,
            "0B2 排水基准工况",
        )
        .unwrap();

    let baseline = service
        .run_scenario(
            &root_scenario.scenario_id,
            &options,
            &ruleset,
            &price_book,
            &catalog,
        )
        .unwrap();
    assert_eq!(
        baseline.evaluation.summary.execution,
        ExecutionStatus::Success
    );
    let baseline_fill = baseline
        .evaluation
        .rule_outcomes
        .iter()
        .find(|outcome| outcome.rule_id == "drainage.sewer_fill_dn1000_plus")
        .unwrap();
    let baseline_fill_value = baseline_fill.observed_value.unwrap();
    assert!(
        (baseline_fill_value - 0.750095).abs() < 0.001,
        "expected h/D ~0.7501, got {baseline_fill_value}"
    );
    assert_eq!(baseline_fill.status, RuleOutcomeStatus::Violation);
    let baseline_ponding = baseline
        .evaluation
        .rule_outcomes
        .iter()
        .find(|outcome| outcome.rule_id == "drainage.road_ponding_depth")
        .unwrap();
    assert_eq!(baseline_ponding.status, RuleOutcomeStatus::Unknown);

    let plan = swmm_conduit_upgrade_plan();
    let preview = service
        .preview_scenario_patch(
            &root_scenario.scenario_id,
            &plan,
            &catalog,
            None,
            &price_book,
        )
        .unwrap();
    assert_eq!(preview.base_cost.completeness, CostCompleteness::Complete);
    assert_eq!(preview.target_cost.completeness, CostCompleteness::Complete);
    let child = service
        .branch_scenario(
            &root_scenario.scenario_id,
            "ROUND 升径 RC-II DN1200",
            ScenarioType::DrainageCheck,
            &plan,
            &preview.preview,
            &catalog,
            "0B2 排水子工况",
        )
        .unwrap();
    let upgraded = service
        .run_scenario(
            &child.scenario_id,
            &options,
            &ruleset,
            &price_book,
            &catalog,
        )
        .unwrap();
    assert_eq!(
        upgraded.evaluation.summary.execution,
        ExecutionStatus::Success
    );
    let upgraded_fill = upgraded
        .evaluation
        .rule_outcomes
        .iter()
        .find(|outcome| outcome.rule_id == "drainage.sewer_fill_dn1000_plus")
        .unwrap();
    let upgraded_fill_value = upgraded_fill.observed_value.unwrap();
    assert!(
        (upgraded_fill_value - 0.5354).abs() < 0.002,
        "expected upgraded h/D ~0.5354, got {upgraded_fill_value}"
    );
    assert_eq!(upgraded_fill.status, RuleOutcomeStatus::Compliant);
    assert_eq!(
        upgraded.evaluation.summary.compliance,
        EngineeringCompliance::Unknown
    );
    assert_eq!(
        upgraded.evaluation.summary.data,
        DataSufficiency::Incomplete
    );

    let charts_dir = root.0.join("charts");
    let view_model_path = root.0.join("report_view_model.json");
    let docx = root.0.join("comparison_swmm_dn1200.docx");
    let report_options = report_options(
        Some("排水管网部分充满度对比计算书"),
        "0B2 排水充满度 vs 地表边界",
        Some(&charts_dir),
        Some(&view_model_path),
    );
    let exported = service
        .export_report_docx(
            &child.scenario_id,
            Some(&root_scenario.scenario_id),
            &catalog,
            &price_book,
            &report_options,
            &docx,
        )
        .unwrap();
    assert!(view_model_path.is_file());
    maybe_preserve_acceptance_file(&docx, "comparison_swmm_dn1200.docx");
    maybe_preserve_acceptance_file(&view_model_path, "comparison_swmm_dn1200_vm.json");
    assert_eq!(exported.artifact.chart_png_paths.len(), 2);
    for png in &exported.artifact.chart_png_paths {
        assert_png(png);
    }
    assert!(charts_dir.join("figure.primary_chart.svg").is_file());
    assert!(charts_dir.join("figure.comparison_chart.png").is_file());

    let view_model = &exported.view_model;
    assert_eq!(view_model.metadata.project_id, project.project_id);
    assert_eq!(view_model.metadata.scenario_id, child.scenario_id);
    assert_eq!(
        view_model.metadata.base_scenario_id.as_deref(),
        Some(root_scenario.scenario_id.as_str())
    );
    assert_eq!(view_model.metadata.engine_name, "SWMM");
    assert_eq!(view_model.metadata.discipline_label, "排水");
    assert_eq!(view_model.metadata.doc_hash, child.doc_hash);
    assert_eq!(view_model.four_axis.compliance.status_code, "Unknown");
    assert!(
        view_model
            .four_axis
            .overall_disclaimer
            .contains("工程合规存在未知项")
    );
    assert!(
        view_model
            .four_axis
            .overall_disclaimer
            .contains("不得视为合规")
    );

    let fill_metric = metric(view_model, "drainage.max_relative_water_depth");
    assert_eq!(fill_metric.display_unit, "h/D");
    assert!((fill_metric.raw_value - upgraded_fill_value).abs() < 1e-9);
    let target_fill_display = format_metric_display(
        "drainage.max_relative_water_depth",
        upgraded_fill_value,
        &fill_metric.raw_unit,
    )
    .0;
    let base_fill_display = format_metric_display(
        "drainage.max_relative_water_depth",
        baseline_fill_value,
        &fill_metric.raw_unit,
    )
    .0;
    assert_eq!(fill_metric.display_value, target_fill_display);
    assert_eq!(target_fill_display, "0.535");
    assert_eq!(base_fill_display, "0.750");
    assert!((fill_metric.raw_value - 0.8045).abs() > 0.2);

    let fill_row = rule(view_model, "drainage.sewer_fill_dn1000_plus");
    assert_eq!(fill_row.status, RuleOutcomeStatus::Compliant);
    assert_eq!(
        fill_row.observed_display,
        format!("{target_fill_display} h/D")
    );
    let ponding_row = rule(view_model, "drainage.road_ponding_depth");
    assert_eq!(ponding_row.status, RuleOutcomeStatus::Unknown);
    assert!(ponding_row.observed_display.starts_with("N/A"));
    assert!(ponding_row.reason.contains("缺乏地表地形与二维漫流数据"));
    assert_eq!(
        view_model
            .figures
            .iter()
            .filter(|figure| figure.figure_id == "figure.primary_chart")
            .count(),
        1
    );
    let primary = &view_model.figures[0];
    assert_eq!(primary.figure_id, "figure.primary_chart");
    assert_eq!(primary.kind, ChartKind::Bar);
    assert_eq!(primary.y_unit, "h/D");
    assert_eq!(primary.series.len(), 1);
    assert_eq!(primary.series[0].values.len(), 1);
    assert!((primary.series[0].values[0] - upgraded_fill_value).abs() < 1e-9);
    assert!((primary.series[0].values[0] - 0.8045).abs() > 0.2);
    assert_eq!(primary.reference_lines.len(), 1);
    assert!((primary.reference_lines[0].value - 0.75).abs() < 1e-12);
    assert_eq!(view_model.figures.len(), 2);
    let comparison_figure = &view_model.figures[1];
    assert_eq!(comparison_figure.figure_id, "figure.comparison_chart");
    assert_eq!(comparison_figure.kind, ChartKind::GroupedBar);
    assert_eq!(comparison_figure.y_unit, "h/D");
    assert!(comparison_figure.y_label.contains("充满度"));
    assert!(comparison_figure.series[0].name.starts_with("基准："));
    assert!(comparison_figure.series[1].name.starts_with("目标："));
    assert!((comparison_figure.series[0].values[0] - baseline_fill_value).abs() < 1e-9);
    assert!((comparison_figure.series[1].values[0] - upgraded_fill_value).abs() < 1e-9);

    let comparison = view_model.comparison.as_ref().expect("comparison view");
    let fill_comparison = comparison
        .metric_rows
        .iter()
        .find(|row| row.metric_key == "drainage.max_relative_water_depth")
        .unwrap();
    assert_eq!(fill_comparison.unit_display, "h/D");
    assert_eq!(fill_comparison.base_display, base_fill_display);
    assert_eq!(fill_comparison.target_display, target_fill_display);
    assert!(fill_comparison.delta_display.starts_with('-'));
    let fill_change = comparison
        .rule_changes
        .iter()
        .find(|change| change.rule_id == "drainage.sewer_fill_dn1000_plus")
        .unwrap();
    assert_eq!(fill_change.base_status_zh, "违规");
    assert_eq!(fill_change.target_status_zh, "合规");
    let ponding_change = comparison
        .rule_changes
        .iter()
        .find(|change| change.rule_id == "drainage.road_ponding_depth")
        .unwrap();
    assert_eq!(ponding_change.base_status_zh, "未知");
    assert_eq!(ponding_change.target_status_zh, "未知");
    assert_eq!(
        comparison.base_cost_display,
        format!("{} 元", format_currency_cny(baseline.cost.total_cost_cny))
    );
    assert_eq!(
        comparison.target_cost_display,
        format!("{} 元", format_currency_cny(upgraded.cost.total_cost_cny))
    );
    assert_eq!(
        comparison.delta_cost_display,
        format!(
            "+{} 元",
            format_currency_cny(upgraded.cost.total_cost_cny - baseline.cost.total_cost_cny)
        )
    );
    assert!(comparison.cost_completeness_note.contains("完整"));
    assert_evidence_contract(
        view_model,
        &child.scenario_id,
        &upgraded.run.run_id,
        upgraded.run.simulation_key.as_deref(),
        &child.doc_hash,
    );

    let extracted = root.0.join("extracted");
    let xml = extract_docx(&docx, &extracted);
    let document_text = xml.replace("</w:t>", "");
    assert!(xml.contains("0.535"), "target h/D display missing in docx");
    assert!(
        xml.contains("0.750"),
        "baseline h/D display missing in docx"
    );
    assert!(
        !xml.contains("0.805"),
        "wetted area ratio must not masquerade as h/D"
    );
    assert!(
        !xml.contains("0.804"),
        "wetted area ratio must not appear as fill display"
    );
    assert_eq!(view_model.four_axis.compliance.status_code, "Unknown");
    assert!(
        xml.matches("未知 (Unknown)").count() >= 2,
        "overall compliance and road ponding rule must both be Unknown"
    );
    assert!(
        xml.contains("合规 (Compliant)"),
        "the upgraded fill rule itself should be reported compliant"
    );
    assert!(
        xml.contains("未知 (Unknown)"),
        "unknown status must be explicit"
    );
    assert!(
        xml.contains("工程合规存在未知项"),
        "missing boundary disclaimer"
    );
    assert!(
        xml.contains("缺乏地表地形与二维漫流数据，无法判定道路实际积水深度及退水时间"),
        "missing road ponding unknown explanation"
    );
    assert!(document_text.contains(&format!("{} h/D", target_fill_display)));
    assert!(document_text.contains(&format!("{} h/D", base_fill_display)));
    assert!(xml.contains(&comparison.delta_cost_display));
    assert_traceable_docx_parts(&extracted, &xml, 2);

    drop(service);
    let reopened = WorkspaceService::open(&root.0, worker().to_path_buf()).unwrap();
    let events = reopened.list_events_after(0, 500).unwrap();
    let event = events
        .iter()
        .find(|event| event.event_type == "report.exported")
        .expect("report.exported event");
    let payload: serde_json::Value = serde_json::from_str(&event.payload_json).unwrap();
    assert_eq!(payload["report_id"], view_model.metadata.report_id);
    assert_eq!(payload["scenario_id"], child.scenario_id);
    assert_eq!(payload["base_scenario_id"], root_scenario.scenario_id);
    assert_eq!(payload["renderer"], "rust-ooxml-template");
    assert_eq!(payload["doc_hash"], child.doc_hash);
    assert_eq!(payload["docx_path"], docx.to_string_lossy().as_ref());
    assert_eq!(event.run_id.as_deref(), Some(upgraded.run.run_id.as_str()));
}

#[test]
fn sidecar_renderer_consumes_workspace_report_view_model_e2e() {
    let root = Root::new("sidecar-report");
    let catalog = PipeCatalog::default();
    let ruleset = RuleSet::cn_gb_baseline();
    let price_book = extended_price_book();
    let options = RunOptions::default();

    let service = WorkspaceService::open(&root.0, worker().to_path_buf()).unwrap();
    let (_project, scenario) = service
        .create_project_from_inp(
            "侧车渲染契约",
            &fixture("0a2", "low.inp"),
            ScenarioType::Normal,
            "0B2 侧车基准",
        )
        .unwrap();
    let baseline = service
        .run_scenario(
            &scenario.scenario_id,
            &options,
            &ruleset,
            &price_book,
            &catalog,
        )
        .unwrap();
    assert_eq!(
        baseline.evaluation.summary.execution,
        ExecutionStatus::Success
    );

    let payload_dir = root.0.join("payload");
    let render_ps1 = root.0.join("render.ps1");
    let render_cmd = root.0.join("render.cmd");
    let script = [
        "param([string]$ManifestPath, [string]$PayloadDir)",
        "$ErrorActionPreference = 'Stop'",
        "$m = Get-Content -LiteralPath $ManifestPath -Raw -Encoding UTF8 | ConvertFrom-Json",
        "New-Item -ItemType Directory -Force -Path $PayloadDir | Out-Null",
        "Copy-Item -LiteralPath $m.view_model_path -Destination (Join-Path $PayloadDir 'view_model.json') -Force",
        "Copy-Item -LiteralPath $m.template_path -Destination (Join-Path $PayloadDir 'template.docx') -Force",
        "Copy-Item -LiteralPath $ManifestPath -Destination (Join-Path $PayloadDir 'sidecar-manifest.json') -Force",
        "$chartsOut = Join-Path $PayloadDir 'charts'",
        "New-Item -ItemType Directory -Force -Path $chartsOut | Out-Null",
        "foreach ($chart in $m.charts) { Copy-Item -LiteralPath $chart.png_path -Destination (Join-Path $chartsOut (Split-Path -Leaf $chart.png_path)) -Force }",
        "$outParent = Split-Path -Parent $m.output_docx_path",
        "if ($outParent -and -not (Test-Path $outParent)) { New-Item -ItemType Directory -Force -Path $outParent | Out-Null }",
        "Copy-Item -LiteralPath $m.template_path -Destination $m.output_docx_path -Force",
    ]
    .join("\r\n");
    fs::write(&render_ps1, script).unwrap();
    fs::write(
        &render_cmd,
        [
            "@echo off",
            "powershell.exe -NoProfile -ExecutionPolicy Bypass -File \"%~dp0render.ps1\" \"%~2\" \"%~4\"",
            "exit /b %errorlevel%",
        ]
        .join("\r\n"),
    )
    .unwrap();

    let renderer = SidecarReportRenderer {
        executable: render_cmd.clone(),
        extra_args: vec![
            "--payload-dir".to_owned(),
            payload_dir.to_string_lossy().into_owned(),
        ],
    };
    let output_docx = root.0.join("sidecar_water_low.docx");
    let export_options = ReportExportOptions {
        report_title: Some("侧车渲染低水压计算书".to_owned()),
        author_note: "0B2 sidecar".to_owned(),
        default_series: None,
        render: DocxRenderOptions::default(),
    };
    let exported = service
        .export_report_with_renderer(
            &scenario.scenario_id,
            None,
            &catalog,
            &price_book,
            &export_options,
            &output_docx,
            &renderer,
        )
        .unwrap();

    assert_eq!(exported.artifact.renderer_name, "external-sidecar-ooxml");
    assert_eq!(exported.artifact.docx_path, output_docx);
    assert_eq!(exported.artifact.view_model_path, None);
    assert!(exported.artifact.chart_svg_paths.is_empty());
    assert!(exported.artifact.chart_png_paths.is_empty());
    let output_bytes = fs::read(&output_docx).unwrap();
    let default_template = build_default_template_docx_bytes().unwrap();
    assert_eq!(
        output_bytes, default_template,
        "sidecar must emit the default template bytes"
    );
    let payload_view_model = fs::read_to_string(payload_dir.join("view_model.json")).unwrap();
    let consumed: ReportViewModel = serde_json::from_str(&payload_view_model).unwrap();
    assert_eq!(
        consumed, exported.view_model,
        "sidecar must consume the same view model contract"
    );
    assert_eq!(
        consumed.metadata.report_id,
        exported.view_model.metadata.report_id
    );
    assert_eq!(consumed.metadata.scenario_id, scenario.scenario_id);
    assert_eq!(
        consumed.metadata.run_id.as_deref(),
        Some(baseline.run.run_id.as_str())
    );
    assert_eq!(consumed.metadata.doc_hash, scenario.doc_hash);
    assert_eq!(
        fs::read(payload_dir.join("template.docx")).unwrap(),
        default_template
    );
    assert!(payload_dir.join("sidecar-manifest.json").is_file());
    assert_png(&payload_dir.join("charts").join("figure.primary_chart.png"));
    let payload_manifest: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(payload_dir.join("sidecar-manifest.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        payload_manifest["output_docx_path"],
        output_docx.to_string_lossy().as_ref()
    );
    assert_eq!(payload_manifest["charts"].as_array().unwrap().len(), 1);
    assert_eq!(
        payload_manifest["charts"][0]["figure_id"],
        "figure.primary_chart"
    );

    let view_model = &exported.view_model;
    assert_eq!(view_model.metadata.report_title, "侧车渲染低水压计算书");
    assert_eq!(view_model.figures.len(), 1);
    assert_eq!(view_model.four_axis.compliance.status_code, "Violation");
    assert_evidence_contract(
        view_model,
        &scenario.scenario_id,
        &baseline.run.run_id,
        baseline.run.simulation_key.as_deref(),
        &scenario.doc_hash,
    );

    let events = service.list_events_after(0, 500).unwrap();
    let report_event = events
        .iter()
        .find(|event| event.event_type == "report.exported")
        .expect("report.exported event");
    let payload: serde_json::Value = serde_json::from_str(&report_event.payload_json).unwrap();
    assert_eq!(payload["report_id"], view_model.metadata.report_id);
    assert_eq!(payload["scenario_id"], scenario.scenario_id);
    assert!(payload["base_scenario_id"].is_null());
    assert_eq!(payload["docx_path"], output_docx.to_string_lossy().as_ref());
    assert_eq!(payload["renderer"], "external-sidecar-ooxml");
    assert_eq!(payload["doc_hash"], scenario.doc_hash);
    assert_eq!(
        report_event.run_id.as_deref(),
        Some(baseline.run.run_id.as_str())
    );
}

#[test]
fn mixed_diameter_internal_peaks_survive_cache_and_word_export() {
    let root = Root::new("mixed-diameters");
    let service = WorkspaceService::open(&root.0, worker().to_path_buf()).unwrap();
    let (_, scenario) = service
        .create_project_from_inp(
            "混合管径回归",
            &fixture("0c2", "mixed-diameters.inp"),
            ScenarioType::DrainageCheck,
            "混合管径",
        )
        .unwrap();
    let catalog = PipeCatalog::default();
    let price = PriceBook::sample_reference();
    let run = || {
        service
            .run_scenario(
                &scenario.scenario_id,
                &RunOptions::default(),
                &RuleSet::cn_gb_baseline(),
                &price,
                &catalog,
            )
            .unwrap()
    };
    let first = run();
    assert_eq!(
        first.evaluation.summary.execution,
        ExecutionStatus::Success,
        "{:?}",
        first.run.error_message
    );
    let path = root.0.join(first.run.facts_path.as_ref().unwrap());
    let mut facts: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(facts["internal"]["relative_water_depth"]["id"], "LARGE");
    assert_eq!(facts["report_link_ids"], serde_json::json!(["LARGE"]));
    let cached = run();
    assert_eq!(
        cached.run.cache_hit_source_run_id.as_ref(),
        Some(&first.run.run_id)
    );
    assert_eq!(
        cached.evaluation.summary.compliance,
        EngineeringCompliance::Violation
    );
    let docx = root.0.join("mixed.docx");
    let result = service
        .export_report_docx(
            &scenario.scenario_id,
            None,
            &catalog,
            &price,
            &ReportExportOptions::default(),
            &docx,
        )
        .unwrap();
    let view = &result.view_model;
    let small = rule(view, "drainage.sewer_fill_dn200_300");
    let large = rule(view, "drainage.sewer_fill_dn500_900");
    assert_eq!(small.status, RuleOutcomeStatus::Violation);
    assert_eq!(small.element_id.as_deref(), Some("SMALL"));
    assert_eq!(large.status, RuleOutcomeStatus::Compliant);
    assert_eq!(large.element_id.as_deref(), Some("LARGE"));
    assert_eq!(
        rule(view, "drainage.sewer_fill_dn350_450").status,
        RuleOutcomeStatus::NotApplicable
    );
    assert_eq!(
        rule(view, "drainage.min_self_cleansing_velocity").status,
        RuleOutcomeStatus::Unknown
    );
    let figure = &view.figures[0];
    assert_eq!(figure.categories, ["SMALL", "LARGE"]);
    assert!(figure.reference_lines.is_empty());
    assert_eq!(figure.series[1].values, [0.55, 0.70]);
    let hd = &figure.series[0].values;
    eprintln!(
        "SMALL={} LARGE={} time={}",
        hd[0], hd[1], small.time_display
    );
    assert!((hd[0] - 0.60).abs() < 0.005 && (hd[1] - 0.68).abs() < 0.005);
    let xml = extract_docx(&docx, &root.0.join("xml"));
    assert!(
        xml.contains("对象 SMALL")
            && xml.contains("模型内径 300 mm")
            && xml.contains("本档圆管覆盖 1/1")
    );
    assert!(
        view.evidence_traces
            .iter()
            .any(|t| t.metric_or_rule == small.rule_id && t.source_basis.contains("SMALL"))
    );
    maybe_preserve_acceptance_file(&docx, "mixed-diameters.docx");
    // Simulate a historic facts file under an otherwise matching cache key.
    facts
        .as_object_mut()
        .unwrap()
        .remove("link_max_relative_depth_time_seconds");
    let legacy = serde_json::to_vec(&facts).unwrap();
    fs::write(path, &legacy).unwrap();
    fs::write(root.0.join(cached.run.facts_path.unwrap()), legacy).unwrap();
    let refreshed = run();
    assert!(refreshed.run.cache_hit_source_run_id.is_none());
    assert_eq!(
        refreshed.evaluation.summary.compliance,
        EngineeringCompliance::Violation
    );
}
