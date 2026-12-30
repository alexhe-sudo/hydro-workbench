//! Phase 0D3 Typst PDF 验收测试：
//! 真实 Typst CLI 编译中文 PDF；Word 与 PDF 共享同一证据附录模型；
//! 核对同源数值、四轴状态、造价口径、规范引用、人工复核与缺证清单；
//! 校验输出后缀、可信 CLI 配置与失败安全（不产生伪成功产物）。
#![cfg(windows)]

use hydro_domain::cost::CostCompleteness;
use hydro_domain::facts::ExtremeSource;
use hydro_domain::report::{
    AxisView, ChartKind, ChartSeries, ComparisonMetricRowView, ComparisonRuleChangeRowView,
    CostSummaryView, EvidenceTraceItem, FigureSpec, FormattedQuantity, FourAxisSummaryView,
    ReportMetadata, ReportViewModel, RuleCheckRowView, ScenarioComparisonView, SpecQuantityRowView,
};
use hydro_domain::rules::{Discipline, RuleOutcomeStatus, ScenarioType};
use hydro_host::report::appendix::{EvidenceAppendix, build_evidence_appendix};
use hydro_host::report::charts::render_all_figures;
use hydro_host::report::ooxml::OoxmlTemplateRenderer;
use hydro_host::report::typst::TypstPdfRenderer;
use hydro_host::report::{DocxRenderOptions, ReportRenderer};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn repo_root() -> PathBuf {
    fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap()
}

fn output_dir() -> PathBuf {
    let dir = repo_root().join("target").join("tmp").join("d4-C");
    fs::create_dir_all(&dir).expect("create target/tmp/d4-C");
    dir
}

fn axis(
    axis_key: &str,
    axis_label_zh: &str,
    status_code: &str,
    status_label_zh: &str,
    reasons: &[&str],
) -> AxisView {
    AxisView {
        axis_key: axis_key.to_owned(),
        axis_label_zh: axis_label_zh.to_owned(),
        status_code: status_code.to_owned(),
        status_label_zh: status_label_zh.to_owned(),
        reasons: reasons.iter().map(|reason| (*reason).to_owned()).collect(),
    }
}

fn sample_view_model() -> ReportViewModel {
    let key_metrics = vec![
        FormattedQuantity {
            metric_key: "water.min_pressure_pa".to_owned(),
            label_zh: "最不利节点压力".to_owned(),
            raw_value: 200_000.0,
            raw_unit: "Pa".to_owned(),
            display_value: "0.200".to_owned(),
            display_unit: "MPa".to_owned(),
            decimals: 3,
            element_id: Some("J1".to_owned()),
            time_seconds: Some(28_800.0),
            time_display: "08:00:00".to_owned(),
            source: ExtremeSource::InternalStepPeak,
            source_label_zh: "内部时间步峰值".to_owned(),
            scenario_id: "SCN-0D3".to_owned(),
            run_id: Some("RUN-0D3".to_owned()),
        },
        FormattedQuantity {
            metric_key: "water.max_velocity_ms".to_owned(),
            label_zh: "管段最大流速".to_owned(),
            raw_value: f64::NAN,
            raw_unit: "m/s".to_owned(),
            display_value: "N/A".to_owned(),
            display_unit: "m/s".to_owned(),
            decimals: 2,
            element_id: Some("P2".to_owned()),
            time_seconds: None,
            time_display: "N/A".to_owned(),
            source: ExtremeSource::InternalStepPeak,
            source_label_zh: "时间步峰值".to_owned(),
            scenario_id: "SCN-0D3".to_owned(),
            run_id: Some("RUN-0D3".to_owned()),
        },
    ];

    let rule_checks = vec![
        RuleCheckRowView {
            rule_id: "water.min_service_pressure".to_owned(),
            name: "最小服务水压".to_owned(),
            standard: "GB 55026-2022".to_owned(),
            clause: "7.2.5".to_owned(),
            severity_label_zh: "软件必检".to_owned(),
            status: RuleOutcomeStatus::Compliant,
            status_label_zh: "合规".to_owned(),
            observed_display: "0.200 MPa".to_owned(),
            threshold_display: "≥ 0.140 MPa".to_owned(),
            element_id: Some("J1".to_owned()),
            time_display: "08:00:00".to_owned(),
            source_label_zh: "内部时间步峰值".to_owned(),
            requires_human_review: false,
            review_label_zh: "无需人工复核".to_owned(),
            reason: "满足最小服务水压要求。".to_owned(),
        },
        RuleCheckRowView {
            rule_id: "drainage.sewer_fill".to_owned(),
            name: "排水充满度".to_owned(),
            standard: "待核 · GB 50014-2021".to_owned(),
            clause: "5.2.3".to_owned(),
            severity_label_zh: "推荐".to_owned(),
            status: RuleOutcomeStatus::Violation,
            status_label_zh: "违规".to_owned(),
            observed_display: "1.050 h/D".to_owned(),
            threshold_display: "≤ 1.000 h/D".to_owned(),
            element_id: Some("P7".to_owned()),
            time_display: "N/A".to_owned(),
            source_label_zh: "时间步峰值".to_owned(),
            requires_human_review: true,
            review_label_zh: "需人工复核".to_owned(),
            reason: "充满度超限，须人工复核并复算。".to_owned(),
        },
        RuleCheckRowView {
            rule_id: "water.accident_supply_ratio".to_owned(),
            name: "事故供水保障率".to_owned(),
            standard: "GB 55026-2022".to_owned(),
            clause: "3.0.9".to_owned(),
            severity_label_zh: "建议".to_owned(),
            status: RuleOutcomeStatus::Unknown,
            status_label_zh: "未知".to_owned(),
            observed_display: "N/A".to_owned(),
            threshold_display: "≥ 70.0 %".to_owned(),
            element_id: None,
            time_display: "N/A".to_owned(),
            source_label_zh: "N/A".to_owned(),
            requires_human_review: false,
            review_label_zh: "无需人工复核".to_owned(),
            reason: "缺少事故工况观测数据。".to_owned(),
        },
    ];

    let evidence_traces = vec![
        EvidenceTraceItem {
            trace_id: "EV-001".to_owned(),
            metric_or_rule: "water.min_pressure_pa".to_owned(),
            display_value: "0.200 MPa".to_owned(),
            raw_value_repr: "200000.0 Pa".to_owned(),
            scenario_id: "SCN-0D3".to_owned(),
            run_id: Some("RUN-0D3".to_owned()),
            simulation_key: Some("SIM-0D3".to_owned()),
            doc_hash: "blake3:0d3pdf".to_owned(),
            source_basis: "facts.json / 内部时间步峰值".to_owned(),
        },
        EvidenceTraceItem {
            trace_id: "EV-002".to_owned(),
            metric_or_rule: "water.max_velocity_ms".to_owned(),
            display_value: "N/A m/s".to_owned(),
            raw_value_repr: "N/A".to_owned(),
            scenario_id: "SCN-0D3".to_owned(),
            run_id: Some("RUN-0D3".to_owned()),
            simulation_key: Some("SIM-0D3".to_owned()),
            doc_hash: "blake3:0d3pdf".to_owned(),
            source_basis: "facts.json / 时间步峰值".to_owned(),
        },
        EvidenceTraceItem {
            trace_id: "EV-003".to_owned(),
            metric_or_rule: "water.min_service_pressure".to_owned(),
            display_value: "0.200 MPa".to_owned(),
            raw_value_repr: "200000.0 Pa".to_owned(),
            scenario_id: "SCN-0D3".to_owned(),
            run_id: Some("RUN-0D3".to_owned()),
            simulation_key: Some("SIM-0D3".to_owned()),
            doc_hash: "blake3:0d3pdf".to_owned(),
            source_basis: "GB 55026-2022 7.2.5 / 规范正文（已核验）".to_owned(),
        },
        EvidenceTraceItem {
            trace_id: "EV-004".to_owned(),
            metric_or_rule: "drainage.sewer_fill".to_owned(),
            display_value: "1.050 h/D".to_owned(),
            raw_value_repr: "1.05 ratio".to_owned(),
            scenario_id: "SCN-0D3".to_owned(),
            run_id: Some("RUN-0D3".to_owned()),
            simulation_key: Some("SIM-0D3".to_owned()),
            doc_hash: "blake3:0d3pdf".to_owned(),
            source_basis: "待核 · GB 50014-2021 5.2.3 / 待核来源".to_owned(),
        },
        EvidenceTraceItem {
            trace_id: "EV-005".to_owned(),
            metric_or_rule: "water.accident_supply_ratio".to_owned(),
            display_value: "N/A".to_owned(),
            raw_value_repr: "N/A".to_owned(),
            scenario_id: "SCN-0D3".to_owned(),
            run_id: Some("RUN-0D3".to_owned()),
            simulation_key: Some("SIM-0D3".to_owned()),
            doc_hash: "blake3:0d3pdf".to_owned(),
            source_basis: "GB 55026-2022 3.0.9 / 规范正文（已核验）".to_owned(),
        },
    ];

    let mut vm = ReportViewModel {
        contract_version: hydro_domain::CONTRACT_VERSION.to_owned(),
        metadata: ReportMetadata {
            report_id: "RPT-0D3-PDF".to_owned(),
            report_title: "给排水管网 0D3 中文计算书（Word / Typst PDF 同源对照）".to_owned(),
            project_id: "PRJ-0D3".to_owned(),
            project_name: "0D3 示范给排水项目".to_owned(),
            discipline: Discipline::WaterSupply,
            discipline_label: "给水排水".to_owned(),
            scenario_id: "SCN-0D3".to_owned(),
            scenario_name: "设计工况（高日高时）".to_owned(),
            scenario_type: ScenarioType::Normal,
            scenario_type_label: "设计工况".to_owned(),
            base_scenario_id: None,
            base_scenario_name: None,
            engine_name: "EPANET".to_owned(),
            engine_tag: "2.2".to_owned(),
            ruleset_id: "GB-RULES".to_owned(),
            ruleset_version: "1.0.0".to_owned(),
            generated_at: "2026-12-28 10:00:00".to_owned(),
            author_note: "自动生成；需专业工程师复核。".to_owned(),
            doc_hash: "blake3:0d3pdf".to_owned(),
            simulation_key: Some("SIM-0D3".to_owned()),
            run_id: Some("RUN-0D3".to_owned()),
        },
        sections: Vec::new(),
        tables: Vec::new(),
        four_axis: FourAxisSummaryView {
            execution: axis(
                "execution",
                "执行",
                "Success",
                "成功",
                &["执行完成，退出码 0"],
            ),
            numerical: axis(
                "numerical",
                "数值健康",
                "Warn",
                "警告",
                &["存在非有限值，已按 N/A 处理"],
            ),
            compliance: axis(
                "compliance",
                "工程合规",
                "Violation",
                "违规",
                &["1 项规则违规"],
            ),
            data: axis(
                "data",
                "数据充分性",
                "Incomplete",
                "不完整",
                &["缺少事故工况观测数据"],
            ),
            overall_disclaimer: "四轴独立评价：执行成功、数值健康警告、工程合规违规、数据充分性不完整；四轴不合并为单一 PASS 结论。".to_owned(),
            has_human_review_items: true,
            numerical_policy_note: "非有限值按 N/A 展示，不插值。".to_owned(),
        },
        key_metrics,
        rule_checks,
        cost_summary: CostSummaryView {
            price_book_id: "PB-0D3".to_owned(),
            price_book_source: "示例参考价".to_owned(),
            completeness: CostCompleteness::Partial,
            completeness_label_zh: "部分缺价".to_owned(),
            total_length_display: "150.00 m".to_owned(),
            priced_length_display: "100.00 m".to_owned(),
            unpriced_length_display: "50.00 m".to_owned(),
            total_cost_cny: 33_000.0,
            total_cost_display: "33,000.00".to_owned(),
            total_cost_wan_display: "3.30 万元".to_owned(),
            by_spec: vec![
                SpecQuantityRowView {
                    spec_id: "K9-300".to_owned(),
                    nominal_dn_label: "DN300".to_owned(),
                    pipe_count: 1,
                    total_length_m: 100.0,
                    length_display: "100.00 m".to_owned(),
                    unit_price_display: "330.00 元/m".to_owned(),
                    subtotal_display: "33,000.00".to_owned(),
                },
                SpecQuantityRowView {
                    spec_id: "K9-350".to_owned(),
                    nominal_dn_label: "DN350".to_owned(),
                    pipe_count: 1,
                    total_length_m: 50.0,
                    length_display: "50.00 m".to_owned(),
                    unit_price_display: "N/A".to_owned(),
                    subtotal_display: "N/A".to_owned(),
                },
            ],
            unpriced_elements: vec!["P2".to_owned()],
            disclaimer: "本造价为基础估算，部分管段缺价，总造价仅为已计价部分合计。".to_owned(),
        },
        comparison: None,
        figures: vec![FigureSpec {
            figure_id: "figure.primary_chart".to_owned(),
            figure_number: "图 1".to_owned(),
            caption: "主计算图：节点压力分布".to_owned(),
            kind: ChartKind::Bar,
            x_label: "管段".to_owned(),
            y_label: "压力".to_owned(),
            y_unit: "MPa".to_owned(),
            categories: vec!["P1".to_owned(), "P2".to_owned(), "P3".to_owned()],
            series: vec![ChartSeries {
                name: "压力".to_owned(),
                values: vec![0.18, 0.20, 0.16],
            }],
            reference_lines: Vec::new(),
        }],
        evidence_traces,
        project_evidence: Default::default(),
    };
    vm.assign_standard_numbering();
    vm
}

fn xml_escape(input: &str) -> String {
    let mut escaped = String::with_capacity(input.len() + 8);
    for ch in input.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            ch => escaped.push(ch),
        }
    }
    escaped
}

fn docx_document_xml(path: &Path) -> String {
    let bytes = fs::read(path).expect("docx should be readable");
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).expect("valid zip");
    let mut entry = archive
        .by_name("word/document.xml")
        .expect("word/document.xml");
    let mut xml = String::new();
    use std::io::Read;
    entry.read_to_string(&mut xml).expect("utf8 xml");
    xml
}

fn appendix_texts(appendix: &EvidenceAppendix) -> Vec<String> {
    let mut values = vec![
        appendix.title.clone(),
        appendix.source.report_id.clone(),
        appendix.source.project_id.clone(),
        appendix.source.project_name.clone(),
        appendix.source.scenario_id.clone(),
        appendix.source.scenario_name.clone(),
        appendix.source.doc_hash.clone(),
        appendix.source.run_id.clone(),
        appendix.source.simulation_key.clone(),
        appendix.source.ruleset_id.clone(),
        appendix.source.ruleset_version.clone(),
        appendix.missing_summary.clone(),
        appendix.human_review_flag.clone(),
        appendix.overall_disclaimer.clone(),
        appendix.numerical_policy_note.clone(),
    ];
    for row in &appendix.numeric_rows {
        values.extend([
            row.label.clone(),
            row.display_value.clone(),
            row.raw_value.clone(),
            row.source.clone(),
        ]);
    }
    for row in &appendix.four_axis_rows {
        values.extend([
            row.axis_label.clone(),
            row.status_code.clone(),
            row.status_label.clone(),
            row.reasons.clone(),
        ]);
    }
    for row in &appendix.cost_rows {
        values.extend([row.item.clone(), row.value.clone()]);
    }
    for row in &appendix.citation_rows {
        values.extend([
            row.rule_id.clone(),
            row.rule_name.clone(),
            row.standard_clause.clone(),
            row.severity.clone(),
            row.citation_status.clone(),
            row.source_basis.clone(),
        ]);
    }
    for row in &appendix.review_rows {
        values.extend([
            row.rule_id.clone(),
            row.rule_name.clone(),
            row.standard_clause.clone(),
            row.status_label.clone(),
            row.review_label.clone(),
            row.reason.clone(),
        ]);
    }
    for row in &appendix.missing_rows {
        values.extend([row.category.clone(), row.item.clone(), row.detail.clone()]);
    }
    values
}

fn find_configured_typst_cli() -> Option<PathBuf> {
    let raw = std::env::var("HYDRO_TYPST_CLI").ok()?;
    let path = PathBuf::from(raw);
    if path.is_file() {
        Some(fs::canonicalize(path).ok()?)
    } else {
        None
    }
}

#[test]
fn typst_pdf_real_compile_and_word_shared_evidence_appendix() {
    let Some(typst_cli) = find_configured_typst_cli() else {
        eprintln!("skip: 请通过 HYDRO_TYPST_CLI 指向可信 Typst CLI 后运行真实 PDF 编译验收");
        return;
    };

    let out_dir = output_dir();
    let vm = sample_view_model();
    let appendix = build_evidence_appendix(&vm);
    let charts = render_all_figures(&vm, 640, 384).expect("charts should render");
    let options = DocxRenderOptions {
        template_path: None,
        charts_dir: Some(out_dir.join("companion-charts")),
        view_model_json_path: Some(out_dir.join("report_view_model.json")),
        png_width: 640,
        png_height: 384,
    };

    let word_path = out_dir.join("phase_0d3_report.docx");
    let word_artifact = OoxmlTemplateRenderer
        .render_docx(&vm, &charts, &options, &word_path)
        .expect("Word should render");
    assert_eq!(word_artifact.renderer_name, "rust-ooxml-template");
    assert!(word_path.is_file());

    let pdf_path = out_dir.join("phase_0d3_report.pdf");
    let pdf_artifact = TypstPdfRenderer
        .render_docx(&vm, &charts, &options, &pdf_path)
        .expect("Typst PDF should compile");
    assert_eq!(pdf_artifact.renderer_name, "typst-pdf");
    assert_eq!(TypstPdfRenderer.name(), "typst-pdf");
    assert_eq!(pdf_artifact.docx_path, pdf_path);
    let pdf_bytes = fs::read(&pdf_path).expect("PDF should be readable");
    assert!(pdf_bytes.starts_with(b"%PDF-"), "PDF magic header");
    assert!(pdf_bytes.len() > 4096, "PDF should contain rendered pages");
    let pdf_text = String::from_utf8_lossy(&pdf_bytes);
    assert!(
        pdf_text.contains("%%EOF"),
        "PDF should be complete with EOF marker"
    );
    assert!(
        pdf_text.contains("/FontFile")
            || pdf_text.contains("/FontFile2")
            || pdf_text.contains("/FontFile3"),
        "PDF should embed CJK fonts"
    );
    assert!(
        pdf_text.contains("/ToUnicode"),
        "PDF should carry ToUnicode maps for Chinese text extraction"
    );
    assert!(
        pdf_text.matches("/Type /Page").count() >= 2 || pdf_text.matches("/Type/Page").count() >= 2,
        "PDF should be a multi-page report"
    );

    // Word 共享证据附录必须逐项包含同一证据模型的全部字段（同源数值/四轴/造价/引用/复核/缺证）。
    let word_xml = docx_document_xml(&word_path);
    assert!(
        word_xml.contains("共享证据附录"),
        "Word must contain shared evidence appendix section"
    );
    let mut missing_in_word = Vec::new();
    for text in appendix_texts(&appendix) {
        let escaped = xml_escape(&text);
        if !word_xml.contains(&escaped) {
            missing_in_word.push(text);
        }
    }
    assert!(
        missing_in_word.is_empty(),
        "Word appendix missing values: {missing_in_word:?}"
    );

    // 分类核对关键共享事实。
    assert!(
        appendix
            .numeric_rows
            .iter()
            .any(|r| r.label == "最不利节点压力")
    );
    assert!(appendix.four_axis_rows.len() == 4);
    assert!(
        appendix
            .cost_rows
            .iter()
            .any(|r| r.item == "总造价" && r.value == "33,000.00")
    );
    assert!(
        appendix
            .citation_rows
            .iter()
            .any(|r| r.citation_status == "待核引用")
    );
    assert!(
        appendix
            .review_rows
            .iter()
            .any(|r| r.rule_id == "drainage.sewer_fill")
    );
    assert!(appendix.missing_rows.iter().any(|r| r.category == "造价"));
    assert!(
        appendix
            .missing_rows
            .iter()
            .any(|r| r.category == "规范核查")
    );

    let appendix_json = serde_json::to_string_pretty(&appendix).expect("appendix json");
    fs::write(out_dir.join("phase_0d3_appendix.json"), &appendix_json).unwrap();
    let compare_log = format!(
        "phase_0d3_pdf_compare\n\
         typst_cli={}\n\
         typst_version={}\n\
         word={}\n\
         pdf={}\n\
         pdf_bytes={}\n\
         word_appendix_all_fields_present={}\n\
         appendix_sha256={}\n\
         numeric_rows={}\n\
         four_axis_rows={}\n\
         cost_rows={}\n\
         citation_rows={}\n\
         review_rows={}\n\
         missing_rows={}\n\
         missing_summary={}\n",
        typst_cli.display(),
        typst_version(&typst_cli),
        word_path.display(),
        pdf_path.display(),
        pdf_bytes.len(),
        missing_in_word.is_empty(),
        blake3::hash(appendix_json.as_bytes()).to_hex(),
        appendix.numeric_rows.len(),
        appendix.four_axis_rows.len(),
        appendix.cost_rows.len(),
        appendix.citation_rows.len(),
        appendix.review_rows.len(),
        appendix.missing_rows.len(),
        appendix.missing_summary,
    );
    fs::write(out_dir.join("phase_0d3_pdf_compare.log"), &compare_log).unwrap();
    eprintln!("{compare_log}");
}

fn typst_version(cli: &Path) -> String {
    Command::new(cli)
        .arg("--version")
        .output()
        .ok()
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .unwrap_or_else(|| "unknown".to_owned())
}

fn evidence_dir() -> PathBuf {
    let dir = repo_root().join("target").join("tmp").join("d4-P2");
    fs::create_dir_all(&dir).expect("create target/tmp/d4-P2");
    dir
}

#[test]
fn typst_pdf_long_identifiers_and_dynamic_table_numbering_regression() {
    let Some(typst_cli) = find_configured_typst_cli() else {
        eprintln!("skip: 请通过 HYDRO_TYPST_CLI 指向可信 Typst CLI 后运行长字段回归");
        return;
    };

    let mut vm = sample_view_model();
    let long_id = "water.accident_supply_ratio_with_very_long_identifier_segment_2026";
    let long_clause = "GB-55026-2022-SPECIAL-LONG-CLAUSE-7.2.5.12";
    let long_basis = "facts.json / 内部时间步峰值 / 极长来源依据字段用于验证自动断行与列宽不会覆盖相邻数值单元格 / 复核记录 2026-12-28";
    vm.metadata.report_title =
        "给排水管网超长标题回归样张（长英文标识、跨页表题粘连与单工况连续表号）".to_owned();
    vm.metadata.project_name =
        "超长项目名称用于验证封面表格换行 water_accident_supply_ratio_2026_very_long_segment"
            .to_owned();
    vm.rule_checks[0].rule_id = long_id.to_owned();
    vm.rule_checks[0].name = "超长规则名称：事故供水保障率与最小服务水压联合复核规则".to_owned();
    vm.rule_checks[0].standard = "GB 55026-2022 超长标准标识".to_owned();
    vm.rule_checks[0].clause = "7.2.5.12-2026-LONG".to_owned();
    vm.rule_checks[0].reason = long_basis.to_owned();
    for (index, trace) in vm.evidence_traces.iter_mut().enumerate() {
        trace.metric_or_rule = format!("{long_id}.segment_{index}");
        trace.source_basis = format!("{long_basis} / trace-{index}");
    }
    vm.comparison = Some(ScenarioComparisonView {
        base_scenario_id: "SCN-BASE-LONG".to_owned(),
        base_scenario_name: "基准工况（超长名称 water_supply_base_scenario_very_long_segment）"
            .to_owned(),
        target_scenario_id: "SCN-TARGET-LONG".to_owned(),
        target_scenario_name: "目标工况（超长名称 water_supply_target_scenario_very_long_segment）"
            .to_owned(),
        base_cost_display: "33,000.00".to_owned(),
        target_cost_display: "45,000.00".to_owned(),
        delta_cost_display: "+12,000.00".to_owned(),
        cost_completeness_note: "基准与目标造价口径一致，部分管段缺价。".to_owned(),
        metric_rows: vec![ComparisonMetricRowView {
            metric_key: "water.min_pressure_pa".to_owned(),
            label_zh: "最不利节点压力".to_owned(),
            unit_display: "MPa".to_owned(),
            base_display: "0.200".to_owned(),
            target_display: "0.210".to_owned(),
            delta_display: "+0.010".to_owned(),
        }],
        rule_changes: vec![ComparisonRuleChangeRowView {
            rule_id: format!("{long_id}.rule_change"),
            standard_clause: long_clause.to_owned(),
            base_status_zh: "违规".to_owned(),
            target_status_zh: "合规".to_owned(),
        }],
    });
    vm.assign_standard_numbering();

    let out_dir = evidence_dir();
    let charts = render_all_figures(&vm, 640, 384).expect("charts should render");
    let options = DocxRenderOptions {
        template_path: None,
        charts_dir: Some(out_dir.join("long-charts")),
        view_model_json_path: Some(out_dir.join("long_report_view_model.json")),
        png_width: 640,
        png_height: 384,
    };
    let pdf_path = out_dir.join("phase_0d4_long_fields.pdf");
    let artifact = TypstPdfRenderer
        .render_docx(&vm, &charts, &options, &pdf_path)
        .expect("long field regression PDF should compile");
    assert_eq!(artifact.renderer_name, "typst-pdf");
    let pdf_bytes = fs::read(&pdf_path).expect("PDF should be readable");
    assert!(pdf_bytes.starts_with(b"%PDF-"));
    assert!(pdf_bytes.len() > 4096);
    let pdf_text = String::from_utf8_lossy(&pdf_bytes);
    assert!(pdf_text.contains("%%EOF"));
    let page_count =
        pdf_text.matches("/Type /Page").count() + pdf_text.matches("/Type/Page").count();
    assert!(page_count >= 2, "long report should span multiple pages");

    let log = format!(
        "phase_0d4_long_fields_regression\n\
         typst_cli={}\n\
         typst_version={}\n\
         pdf={}\n\
         pdf_bytes={}\n\
         pages_approx={}\n\
         long_identifier_preserved_in_view_model=true\n",
        typst_cli.display(),
        typst_version(&typst_cli),
        pdf_path.display(),
        pdf_bytes.len(),
        page_count,
    );
    fs::write(out_dir.join("phase_0d4_long_fields.log"), &log).unwrap();
    eprintln!("{log}");
}

#[test]
fn typst_pdf_failure_preserves_existing_file_at_integration_level() {
    let Some(typst_cli) = find_configured_typst_cli() else {
        eprintln!("skip: 请通过 HYDRO_TYPST_CLI 指向可信 Typst CLI 后运行失败保护验收");
        return;
    };
    let out_dir = evidence_dir();
    let vm = sample_view_model();
    let charts = render_all_figures(&vm, 640, 384).expect("charts should render");
    let target = out_dir.join("phase_0d4_preserve_existing.pdf");
    let stale = b"%PDF-1.4 existing user file must stay byte-identical".to_vec();
    fs::write(&target, &stale).expect("write stale file");
    // 参数校验失败必须保持既有目标文件字节不变。
    let bad_options = DocxRenderOptions {
        template_path: Some(out_dir.join("custom.typ")),
        ..DocxRenderOptions::default()
    };
    assert!(matches!(
        TypstPdfRenderer.render_docx(&vm, &charts, &bad_options, &target),
        Err(hydro_host::report::ReportError::InvalidInput(_))
    ));
    assert_eq!(fs::read(&target).unwrap(), stale);
    let options = DocxRenderOptions::default();
    // 用普通文件占据父目录位置，确保原子写入在创建父目录阶段确定失败。
    let blocking_parent = out_dir.join("phase_0d4_blocking_parent");
    fs::write(&blocking_parent, b"blocking regular file").expect("write blocking file");
    let blocked_target = blocking_parent.join("out.pdf");
    assert!(matches!(
        TypstPdfRenderer.render_docx(&vm, &charts, &options, &blocked_target),
        Err(hydro_host::report::ReportError::Io(_))
    ));
    assert!(!blocked_target.exists());
    assert_eq!(
        fs::read(&blocking_parent).unwrap(),
        b"blocking regular file",
        "blocking parent file must stay untouched"
    );
    assert_eq!(fs::read(&target).unwrap(), stale);
    // 编译成功后伴生文件写入失败时，旧 PDF 仍必须保持字节不变。
    let companion_fail_options = DocxRenderOptions {
        view_model_json_path: Some(blocking_parent.join("view_model.json")),
        ..DocxRenderOptions::default()
    };
    assert!(matches!(
        TypstPdfRenderer.render_docx(&vm, &charts, &companion_fail_options, &target),
        Err(hydro_host::report::ReportError::Io(_))
    ));
    assert_eq!(
        fs::read(&target).unwrap(),
        stale,
        "companion output failure must preserve existing PDF bytes"
    );
    // 正常编译覆盖后旧内容被单次原子替换。
    let artifact = TypstPdfRenderer
        .render_docx(&vm, &charts, &options, &target)
        .expect("valid compile replaces target");
    assert_eq!(artifact.docx_path, target);
    let replaced = fs::read(&target).unwrap();
    assert!(replaced.starts_with(b"%PDF-"));
    assert_ne!(replaced, stale);
    let log = format!(
        "phase_0d4_preserve_existing\n\
         typst_cli={}\n\
         preserved_bytes={}\n\
         replaced_bytes={}\n\
         blocked_parent_failure_reliable=true\n\
         companion_failure_preserved_old=true\n",
        typst_cli.display(),
        stale.len(),
        replaced.len(),
    );
    fs::write(out_dir.join("phase_0d4_preserve_existing.log"), &log).unwrap();
    eprintln!("{log}");
}
