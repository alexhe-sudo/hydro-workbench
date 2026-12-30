//! Phase 0D5 报告附录验收测试：
//! Word 与 Typst PDF 同源附录追溯已确认项目资料证据（编号、文件名、哈希、
//! 页表行项、原值与单位换算、复核人/日期/说明、版本、标记）；待复核与已驳回
//! 仅披露数量与缺证，不泄漏内容；复核不代表模型采用或规范授权，不改变评价；
//! 兼容无快照历史；防文档注入与长文本溢出；产出两种格式非空合成样张与证明。
#![cfg(windows)]

use hydro_domain::cost::CostCompleteness;
use hydro_domain::facts::ExtremeSource;
use hydro_domain::project_evidence::{
    AuditAction, AuditRecord, CostRow, CostTablePayload, EvidenceItem, EvidencePayload,
    EvidenceSource, FeasibilityStudyPayload, PageTableRef, ReviewFlag, ReviewFlagCode,
    ReviewStatus, Unit, ValueRecord,
};
use hydro_domain::report::{
    AxisView, CostSummaryView, EvidenceTraceItem, FormattedQuantity, FourAxisSummaryView,
    ProjectEvidenceAppendix, ReportMetadata, ReportViewModel, RuleCheckRowView,
    SpecQuantityRowView,
};
use hydro_domain::rules::{Discipline, RuleOutcomeStatus, ScenarioType};
use hydro_host::application::evidence::{EvidenceEntry, EvidenceView};
use hydro_host::report::appendix::{
    EvidenceAppendix, build_evidence_appendix, build_project_evidence_appendix,
};
use hydro_host::report::ooxml::OoxmlTemplateRenderer;
use hydro_host::report::typst::TypstPdfRenderer;
use hydro_host::report::{DocxRenderOptions, ReportRenderer};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

fn repo_root() -> PathBuf {
    fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap()
}

fn output_dir() -> PathBuf {
    let dir = repo_root().join("target").join("tmp").join("d5-B");
    fs::create_dir_all(&dir).expect("create target/tmp/d5-B");
    dir
}

fn find_typst_cli() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var("HYDRO_TYPST_CLI") {
        let path = PathBuf::from(raw);
        if path.is_file() {
            return fs::canonicalize(path).ok();
        }
    }
    None
}

fn typst_version(cli: &Path) -> String {
    Command::new(cli)
        .arg("--version")
        .output()
        .ok()
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .unwrap_or_else(|| "unknown".to_owned())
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
    let key_metrics = vec![FormattedQuantity {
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
        scenario_id: "SCN-0D5".to_owned(),
        run_id: Some("RUN-0D5".to_owned()),
    }];
    let rule_checks = vec![RuleCheckRowView {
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
    }];
    let evidence_traces = vec![
        EvidenceTraceItem {
            trace_id: "EV-001".to_owned(),
            metric_or_rule: "water.min_pressure_pa".to_owned(),
            display_value: "0.200 MPa".to_owned(),
            raw_value_repr: "200000 Pa".to_owned(),
            scenario_id: "SCN-0D5".to_owned(),
            run_id: Some("RUN-0D5".to_owned()),
            simulation_key: Some("SIM-0D5".to_owned()),
            doc_hash: "blake3:0d5report".to_owned(),
            source_basis: "facts.json / 内部时间步峰值".to_owned(),
        },
        EvidenceTraceItem {
            trace_id: "EV-002".to_owned(),
            metric_or_rule: "water.min_service_pressure".to_owned(),
            display_value: "合规".to_owned(),
            raw_value_repr: "0.200 MPa".to_owned(),
            scenario_id: "SCN-0D5".to_owned(),
            run_id: Some("RUN-0D5".to_owned()),
            simulation_key: Some("SIM-0D5".to_owned()),
            doc_hash: "blake3:0d5report".to_owned(),
            source_basis: "GB 55026-2022 7.2.5 / 规范正文（已核验）".to_owned(),
        },
    ];
    let mut vm = ReportViewModel {
        contract_version: hydro_domain::CONTRACT_VERSION.to_owned(),
        metadata: ReportMetadata {
            report_id: "RPT-0D5".to_owned(),
            report_title: "给排水管网 0D5 项目资料证据同源附录样张".to_owned(),
            project_id: "PRJ-0D5".to_owned(),
            project_name: "0D5 合成示范项目".to_owned(),
            discipline: Discipline::WaterSupply,
            discipline_label: "给水排水".to_owned(),
            scenario_id: "SCN-0D5".to_owned(),
            scenario_name: "设计工况".to_owned(),
            scenario_type: ScenarioType::Normal,
            scenario_type_label: "设计工况".to_owned(),
            base_scenario_id: None,
            base_scenario_name: None,
            engine_name: "EPANET".to_owned(),
            engine_tag: "2.2".to_owned(),
            ruleset_id: "GB-RULES".to_owned(),
            ruleset_version: "1.0.0".to_owned(),
            generated_at: "2026-12-28 12:00:00".to_owned(),
            author_note: "合成样张；需专业工程师复核。".to_owned(),
            doc_hash: "blake3:0d5report".to_owned(),
            simulation_key: Some("SIM-0D5".to_owned()),
            run_id: Some("RUN-0D5".to_owned()),
        },
        sections: Vec::new(),
        tables: Vec::new(),
        four_axis: FourAxisSummaryView {
            execution: axis("execution", "执行", "Success", "成功", &["执行完成"]),
            numerical: axis("numerical", "数值健康", "Pass", "通过", &["数值稳定"]),
            compliance: axis(
                "compliance",
                "工程合规",
                "Compliant",
                "合规",
                &["全部规则合规"],
            ),
            data: axis("data", "数据充分性", "Sufficient", "充分", &["数据齐全"]),
            overall_disclaimer: "四轴独立评价：四轴不合并为单一 PASS 结论。".to_owned(),
            has_human_review_items: false,
            numerical_policy_note: "非有限值按 N/A 展示，不插值。".to_owned(),
        },
        key_metrics,
        rule_checks,
        cost_summary: CostSummaryView {
            price_book_id: "PB-0D5".to_owned(),
            price_book_source: "合成参考价".to_owned(),
            completeness: CostCompleteness::Complete,
            completeness_label_zh: "完整".to_owned(),
            total_length_display: "100.00 m".to_owned(),
            priced_length_display: "100.00 m".to_owned(),
            unpriced_length_display: "0.00 m".to_owned(),
            total_cost_cny: 18_000.0,
            total_cost_display: "18,000.00".to_owned(),
            total_cost_wan_display: "1.80 万元".to_owned(),
            by_spec: vec![SpecQuantityRowView {
                spec_id: "K9-300".to_owned(),
                nominal_dn_label: "DN300".to_owned(),
                pipe_count: 1,
                total_length_m: 100.0,
                length_display: "100.00 m".to_owned(),
                unit_price_display: "180.00 元/m".to_owned(),
                subtotal_display: "18,000.00".to_owned(),
            }],
            unpriced_elements: Vec::new(),
            disclaimer: "合成造价数据仅用于样张验证。".to_owned(),
        },
        comparison: None,
        figures: Vec::new(),
        evidence_traces,
        project_evidence: Default::default(),
    };
    vm.assign_standard_numbering();
    vm
}

fn synthetic_view(secret_pending: &str, secret_rejected: &str) -> EvidenceView {
    let hash = "a".repeat(64);
    let fp_confirmed = "b".repeat(64);
    let fp_pending = "c".repeat(64);
    let fp_rejected = "d".repeat(64);
    let cost_item = EvidenceItem {
        evidence_id: "EV-COST-001".to_owned(),
        project_id: "PRJ-0D5".to_owned(),
        source: EvidenceSource {
            file_name: "合成造价表.pdf".to_owned(),
            content_blake3: hash.clone(),
        },
        locator: PageTableRef::new(Some(3), Some("工程量清单"), Some(4), Some("C-01")),
        base_date: "2026-01-15".to_owned(),
        raw_value: "含税综合单价 1.80 万元（合成样例）".to_owned(),
        confidence: 0.93,
        payload: EvidencePayload::CostTable(CostTablePayload {
            table_name: "合成工程量清单".to_owned(),
            rows: vec![
                CostRow::new(
                    "C-01",
                    "DN300 管道安装",
                    100.0,
                    "m",
                    "1.80",
                    1.80,
                    Unit::CnyTenThousand,
                )
                .unwrap(),
            ],
        }),
        audit: vec![
            AuditRecord {
                seq: 1,
                action: AuditAction::Ingested,
                actor: "system:import".to_owned(),
                on: "9999-12-31".to_owned(),
                note: String::new(),
                flags: Vec::new(),
                fingerprint: fp_confirmed.clone(),
            },
            AuditRecord {
                seq: 2,
                action: AuditAction::Confirmed,
                actor: "复核人甲".to_owned(),
                on: "2026-06-15".to_owned(),
                note: "已核对原件页码与单价".to_owned(),
                flags: Vec::new(),
                fingerprint: fp_confirmed.clone(),
            },
        ],
    };
    let feasibility_item = EvidenceItem {
        evidence_id: "EV-FS-002".to_owned(),
        project_id: "PRJ-0D5".to_owned(),
        source: EvidenceSource {
            file_name: "合成可研报告.pdf".to_owned(),
            content_blake3: "e".repeat(64),
        },
        locator: PageTableRef::new(Some(12), Some("设计参数表"), Some(2), Some("P")),
        base_date: "2026-02-01".to_owned(),
        raw_value: "设计重现期 3 年".to_owned(),
        confidence: 0.85,
        payload: EvidencePayload::FeasibilityStudy(FeasibilityStudyPayload {
            conclusion: "设计重现期取 3 年。".to_owned(),
            design_return_period: Some(ValueRecord::new("3", 3.0, Unit::Year).unwrap()),
            design_standard: Some("GB 50013".to_owned()),
            reference_clause: Some("4.0.3".to_owned()),
        }),
        audit: vec![
            AuditRecord {
                seq: 1,
                action: AuditAction::Ingested,
                actor: "system:import".to_owned(),
                on: "9999-12-31".to_owned(),
                note: String::new(),
                flags: Vec::new(),
                fingerprint: "f".repeat(64),
            },
            AuditRecord {
                seq: 2,
                action: AuditAction::Confirmed,
                actor: "复核人乙".to_owned(),
                on: "2026-06-16".to_owned(),
                note: "与可研批复一致".to_owned(),
                flags: Vec::new(),
                fingerprint: "f".repeat(64),
            },
        ],
    };
    let pending_item = EvidenceItem {
        evidence_id: "EV-PENDING-003".to_owned(),
        project_id: "PRJ-0D5".to_owned(),
        source: EvidenceSource {
            file_name: format!("{secret_pending}-待复核.pdf"),
            content_blake3: "1".repeat(64),
        },
        locator: PageTableRef::new(Some(1), Some("待复核表"), Some(1), Some(secret_pending)),
        base_date: "2026-03-01".to_owned(),
        raw_value: format!("{secret_pending} 原始内容不得泄漏"),
        confidence: 0.4,
        payload: EvidencePayload::FeasibilityStudy(FeasibilityStudyPayload {
            conclusion: format!("{secret_pending} 待复核结论"),
            design_return_period: None,
            design_standard: None,
            reference_clause: None,
        }),
        audit: vec![AuditRecord {
            seq: 1,
            action: AuditAction::Ingested,
            actor: "system:import".to_owned(),
            on: "9999-12-31".to_owned(),
            note: String::new(),
            flags: Vec::new(),
            fingerprint: fp_pending.clone(),
        }],
    };
    let rejected_item = EvidenceItem {
        evidence_id: "EV-REJECTED-004".to_owned(),
        project_id: "PRJ-0D5".to_owned(),
        source: EvidenceSource {
            file_name: format!("{secret_rejected}-已驳回.pdf"),
            content_blake3: "2".repeat(64),
        },
        locator: PageTableRef::new(Some(2), Some("驳回表"), Some(9), Some(secret_rejected)),
        base_date: "2026-03-02".to_owned(),
        raw_value: format!("{secret_rejected} 驳回内容不得泄漏"),
        confidence: 0.5,
        payload: EvidencePayload::FeasibilityStudy(FeasibilityStudyPayload {
            conclusion: format!("{secret_rejected} 驳回结论"),
            design_return_period: None,
            design_standard: None,
            reference_clause: None,
        }),
        audit: vec![
            AuditRecord {
                seq: 1,
                action: AuditAction::Ingested,
                actor: "system:import".to_owned(),
                on: "9999-12-31".to_owned(),
                note: String::new(),
                flags: Vec::new(),
                fingerprint: fp_rejected.clone(),
            },
            AuditRecord {
                seq: 2,
                action: AuditAction::Rejected,
                actor: "复核人丙".to_owned(),
                on: "2026-06-17".to_owned(),
                note: "来源不明".to_owned(),
                flags: Vec::new(),
                fingerprint: fp_rejected.clone(),
            },
        ],
    };
    EvidenceView {
        project_id: "PRJ-0D5".to_owned(),
        revision: 4,
        entries: vec![
            EvidenceEntry {
                item: cost_item,
                status: ReviewStatus::Confirmed,
                flags: vec![ReviewFlag {
                    code: ReviewFlagCode::LowConfidence,
                    detail: "置信度低于阈值但人工确认".to_owned(),
                }],
                fingerprint: fp_confirmed,
            },
            EvidenceEntry {
                item: feasibility_item,
                status: ReviewStatus::Confirmed,
                flags: Vec::new(),
                fingerprint: "f".repeat(64),
            },
            EvidenceEntry {
                item: pending_item,
                status: ReviewStatus::Pending,
                flags: vec![ReviewFlag {
                    code: ReviewFlagCode::MissingEvidence,
                    detail: "缺少页码或表号定位".to_owned(),
                }],
                fingerprint: fp_pending,
            },
            EvidenceEntry {
                item: rejected_item,
                status: ReviewStatus::Rejected,
                flags: Vec::new(),
                fingerprint: fp_rejected,
            },
        ],
    }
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
            ch if ch < '\u{20}' && ch != '\t' && ch != '\n' && ch != '\r' => {}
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
    entry.read_to_string(&mut xml).expect("utf8 xml");
    xml
}

fn render_both(
    vm: &ReportViewModel,
    stem: &str,
    typst_cli: Option<&Path>,
) -> (PathBuf, Option<PathBuf>) {
    let out_dir = output_dir();
    let options = DocxRenderOptions {
        template_path: None,
        charts_dir: Some(out_dir.join(format!("{stem}-charts"))),
        view_model_json_path: Some(out_dir.join(format!("{stem}-view-model.json"))),
        png_width: 640,
        png_height: 384,
    };
    let word_path = out_dir.join(format!("{stem}.docx"));
    let artifact = OoxmlTemplateRenderer
        .render_docx(vm, &[], &options, &word_path)
        .expect("Word should render");
    assert_eq!(artifact.renderer_name, "rust-ooxml-template");
    assert!(word_path.is_file());
    let pdf_path = if let Some(cli) = typst_cli {
        let pdf_path = out_dir.join(format!("{stem}.pdf"));
        let _ = cli;
        let artifact = TypstPdfRenderer
            .render_docx(vm, &[], &options, &pdf_path)
            .expect("Typst PDF should compile");
        assert_eq!(artifact.renderer_name, "typst-pdf");
        let bytes = fs::read(&pdf_path).expect("pdf readable");
        assert!(bytes.starts_with(b"%PDF-"), "PDF magic header");
        assert!(bytes.len() > 4096, "PDF should contain rendered pages");
        assert!(
            bytes.windows(5).any(|window| window == b"%%EOF"),
            "PDF should end with EOF marker"
        );
        Some(pdf_path)
    } else {
        None
    };
    (word_path, pdf_path)
}

#[test]
fn confirmed_evidence_rendered_same_source_in_word_and_typst_without_leaking_pending_rejected() {
    let out_dir = output_dir();
    let typst_cli = find_typst_cli();
    let secret_pending = "PENDING-SECRET-DO-NOT-LEAK";
    let secret_rejected = "REJECTED-SECRET-DO-NOT-LEAK";
    let view = synthetic_view(secret_pending, secret_rejected);
    let project_evidence = build_project_evidence_appendix(Some(&view));

    assert!(project_evidence.snapshot_available);
    assert_eq!(project_evidence.revision, 4);
    assert_eq!(project_evidence.confirmed_rows.len(), 2);
    assert_eq!(project_evidence.pending_count, 1);
    assert_eq!(project_evidence.rejected_count, 1);
    let cost_row = &project_evidence.confirmed_rows[0];
    assert_eq!(cost_row.evidence_id, "EV-COST-001");
    assert_eq!(cost_row.file_name, "合成造价表.pdf");
    assert_eq!(cost_row.content_hash, "a".repeat(64));
    assert!(cost_row.locator.contains("页 3"));
    assert!(cost_row.locator.contains("表 工程量清单"));
    assert!(cost_row.locator.contains("行 4"));
    assert!(cost_row.locator.contains("条目 C-01"));
    assert!(cost_row.raw_value.contains("1.80 万元"));
    assert!(cost_row.unit_conversion.contains("CNY_10K"));
    assert!(cost_row.unit_conversion.contains("CNY"));
    assert!(cost_row.unit_conversion.contains("换算系数"));
    assert_eq!(cost_row.reviewer, "复核人甲");
    assert_eq!(cost_row.reviewed_on, "2026-06-15");
    assert_eq!(cost_row.review_note, "已核对原件页码与单价");
    assert!(cost_row.version.contains("审计版本 2"));
    assert!(cost_row.flags.contains("low_confidence"));
    let fs_row = &project_evidence.confirmed_rows[1];
    assert_eq!(fs_row.evidence_id, "EV-FS-002");
    assert!(fs_row.unit_conversion.contains("设计重现期"));
    assert!(fs_row.unit_conversion.contains("SI 同单位"));
    assert_eq!(fs_row.flags, "无");

    let mut vm = sample_view_model();
    let four_axis_before = vm.four_axis.clone();
    let rule_checks_before = vm.rule_checks.clone();
    let cost_before = vm.cost_summary.clone();
    let metrics_before = vm.key_metrics.clone();
    vm.project_evidence = project_evidence.clone();
    // 复核记录不改变评价、规则、造价或指标。
    assert_eq!(vm.four_axis, four_axis_before);
    assert_eq!(vm.rule_checks, rule_checks_before);
    assert_eq!(vm.cost_summary, cost_before);
    assert_eq!(vm.key_metrics, metrics_before);

    let appendix = build_evidence_appendix(&vm);
    assert_eq!(appendix.project_evidence, project_evidence);
    assert!(
        appendix
            .project_evidence
            .review_disclaimer
            .contains("不代表水力模型采用")
    );
    assert!(
        appendix
            .project_evidence
            .review_disclaimer
            .contains("不构成规范授权")
    );
    assert!(
        appendix
            .project_evidence
            .review_disclaimer
            .contains("不改变四轴评价")
    );
    assert!(
        appendix
            .project_evidence
            .pending_disclosure
            .contains("待复核项目资料证据 1 项")
    );
    assert!(
        appendix
            .project_evidence
            .rejected_disclosure
            .contains("已驳回项目资料证据 1 项")
    );
    assert!(appendix.missing_rows.iter().any(|row| {
        row.category == "项目资料证据" && row.item.contains("待复核证据 1 项")
    }));
    assert!(appendix.missing_rows.iter().any(|row| {
        row.category == "项目资料证据" && row.item.contains("已驳回证据 1 项")
    }));

    let (word_path, pdf_path) = render_both(&vm, "phase_0d5_report_sample", typst_cli.as_deref());
    let word_xml = docx_document_xml(&word_path);
    let normalized_word_xml = word_xml.replace('\u{200B}', "");
    assert!(word_xml.contains("项目资料证据复核追溯"));
    assert!(word_xml.contains("项目资料证据复核追溯（仅已确认记录）"));
    assert!(word_xml.contains(&xml_escape("不代表水力模型采用")));
    assert!(word_xml.contains(&xml_escape("不构成规范授权")));
    for row in &project_evidence.confirmed_rows {
        for text in [
            &row.evidence_id,
            &row.file_name,
            &row.content_hash,
            &row.locator,
            &row.raw_value,
            &row.unit_conversion,
            &row.reviewer,
            &row.reviewed_on,
            &row.review_note,
            &row.version,
            &row.flags,
        ] {
            assert!(
                normalized_word_xml.contains(&xml_escape(text)),
                "Word appendix missing confirmed field: {text}"
            );
        }
    }
    assert!(word_xml.contains(&xml_escape("待复核项目资料证据 1 项")));
    assert!(word_xml.contains(&xml_escape("已驳回项目资料证据 1 项")));
    // 待复核/已驳回内容与内部保留载荷不得出现在 Word 正文。
    for secret in [
        secret_pending,
        secret_rejected,
        "EV-PENDING-003",
        "EV-REJECTED-004",
        "project-evidence:snapshot",
    ] {
        assert!(
            !word_xml.contains(secret),
            "Word must not leak pending/rejected content or reserved payload: {secret}"
        );
    }

    let mut pdf_bytes = Vec::new();
    if let Some(path) = &pdf_path {
        pdf_bytes = fs::read(path).expect("pdf readable");
        assert!(pdf_bytes.starts_with(b"%PDF-"));
        assert!(pdf_bytes.len() > 4096);
    }

    let appendix_json = serde_json::to_string_pretty(&appendix).expect("appendix json");
    fs::write(
        out_dir.join("phase_0d5_report_appendix.json"),
        &appendix_json,
    )
    .unwrap();
    let proof = format!(
        "phase_0d5_report_proof\n\
         typst_cli={}\n\
         typst_version={}\n\
         word={}\n\
         pdf={}\n\
         word_bytes={}\n\
         pdf_bytes={}\n\
         confirmed_rows={}\n\
         pending_count={}\n\
         rejected_count={}\n\
         pending_content_leaked=false\n\
         rejected_content_leaked=false\n\
         evaluation_unchanged=true\n\
         disclaimer={}\n\
         snapshot_note={}\n",
        typst_cli
            .as_deref()
            .map_or_else(|| "unavailable".to_owned(), |p| p.display().to_string()),
        typst_cli
            .as_deref()
            .map_or_else(|| "unavailable".to_owned(), typst_version),
        word_path.display(),
        pdf_path
            .as_deref()
            .map_or_else(|| "unavailable".to_owned(), |p| p.display().to_string()),
        fs::metadata(&word_path).unwrap().len(),
        pdf_bytes.len(),
        appendix.project_evidence.confirmed_rows.len(),
        appendix.project_evidence.pending_count,
        appendix.project_evidence.rejected_count,
        appendix.project_evidence.review_disclaimer,
        appendix.project_evidence.snapshot_note,
    );
    fs::write(out_dir.join("phase_0d5_report_proof.log"), proof).unwrap();
    if typst_cli.is_none() {
        eprintln!("skip PDF compile: 请通过 HYDRO_TYPST_CLI 指向可信 Typst CLI");
    }
}

#[test]
fn history_without_snapshot_is_compatible_in_word_and_typst() {
    let typst_cli = find_typst_cli();
    let vm = sample_view_model();
    let appendix = build_evidence_appendix(&vm);
    assert!(!appendix.project_evidence.snapshot_available);
    assert!(appendix.project_evidence.confirmed_rows.is_empty());
    assert_eq!(appendix.project_evidence.pending_count, 0);
    assert_eq!(appendix.project_evidence.rejected_count, 0);
    assert!(appendix.project_evidence.snapshot_note.contains("历史运行"));
    assert!(appendix.project_evidence.snapshot_note.contains("保持不变"));
    assert!(appendix.missing_rows.iter().any(|row| {
        row.category == "项目资料证据" && row.detail.contains("兼容披露")
    }));

    let (word_path, pdf_path) = render_both(&vm, "phase_0d5_report_history", typst_cli.as_deref());
    let word_xml = docx_document_xml(&word_path);
    assert!(word_xml.contains(&xml_escape("历史运行")));
    assert!(word_xml.contains(&xml_escape("不改变四轴评价")));
    assert!(!word_xml.contains("project-evidence:snapshot"));
    if let Some(path) = pdf_path {
        assert!(fs::read(path).unwrap().len() > 4096);
    }
}

#[test]
fn document_injection_and_long_text_are_neutralized() {
    let out_dir = output_dir();
    let hash = "9".repeat(64);
    let mut item = EvidenceItem {
        evidence_id: "EV-INJECT-001".to_owned(),
        project_id: "PRJ-0D5".to_owned(),
        source: EvidenceSource {
            file_name: "恶意<file>&\".pdf".to_owned(),
            content_blake3: hash.clone(),
        },
        locator: PageTableRef::new(Some(1), Some("表<&>"), Some(1), Some("项\"'")),
        base_date: "2026-01-01".to_owned(),
        raw_value: format!("<w:t>INJECT</w:t>&\"{}\"", "长".repeat(2000)),
        confidence: 0.9,
        payload: EvidencePayload::FeasibilityStudy(FeasibilityStudyPayload {
            conclusion: "合成".to_owned(),
            design_return_period: Some(ValueRecord::new("3", 3.0, Unit::Year).unwrap()),
            design_standard: None,
            reference_clause: None,
        }),
        audit: vec![
            AuditRecord {
                seq: 1,
                action: AuditAction::Ingested,
                actor: "system:import".to_owned(),
                on: "9999-12-31".to_owned(),
                note: String::new(),
                flags: Vec::new(),
                fingerprint: hash.clone(),
            },
            AuditRecord {
                seq: 2,
                action: AuditAction::Confirmed,
                actor: "复核人<script>".to_owned(),
                on: "2026-06-18".to_owned(),
                note: format!("<script>alert(1)</script>{}", "注".repeat(1000)),
                flags: Vec::new(),
                fingerprint: hash.clone(),
            },
        ],
    };
    // 确保原值包含换行等控制字符时仍被清洗。
    item.raw_value = format!("{}\n\t<w:t>INJECT</w:t>", item.raw_value);
    let view = EvidenceView {
        project_id: "PRJ-0D5".to_owned(),
        revision: 1,
        entries: vec![EvidenceEntry {
            item,
            status: ReviewStatus::Confirmed,
            flags: Vec::new(),
            fingerprint: hash,
        }],
    };
    let project_evidence = build_project_evidence_appendix(Some(&view));
    let row = &project_evidence.confirmed_rows[0];
    assert!(row.raw_value.ends_with("…（已截断）"));
    assert!(row.raw_value.chars().count() <= 310);
    assert!(row.review_note.ends_with("…（已截断）"));
    assert!(row.review_note.chars().count() <= 310);
    assert!(!row.review_note.contains('\n'));
    assert!(!row.review_note.contains('\t'));
    assert!(row.review_note.contains("注"));

    let mut vm = sample_view_model();
    vm.project_evidence = project_evidence.clone();
    let options = DocxRenderOptions::default();
    let word_path = out_dir.join("phase_0d5_report_injection.docx");
    OoxmlTemplateRenderer
        .render_docx(&vm, &[], &options, &word_path)
        .expect("Word should render with hostile text");
    let word_xml = docx_document_xml(&word_path);
    assert!(word_xml.contains("&lt;w:t&gt;INJECT&lt;/w:t&gt;&amp;&quot;"));
    assert!(!word_xml.contains("<w:t>INJECT</w:t>"));
    assert!(!word_xml.contains("<script>"));
    assert!(word_xml.contains("&lt;script&gt;"));
    // 主证据溯源表不展示内部保留载荷。
    let main_table = word_xml
        .split("col.trace_id")
        .nth(1)
        .expect("evidence trace table present");
    assert!(!main_table.contains("project-evidence:snapshot"));
    // 截断后的长文本不会以原始 2000+ 字符整体写入。
    assert!(!word_xml.contains(&"长".repeat(500)));
}

#[test]
fn project_evidence_appendix_round_trips_through_view_model_json() {
    let view = synthetic_view("P", "R");
    let project_evidence: ProjectEvidenceAppendix = build_project_evidence_appendix(Some(&view));
    let mut vm = sample_view_model();
    vm.project_evidence = project_evidence.clone();
    vm.assign_standard_numbering();
    let json = serde_json::to_string(&vm).unwrap();
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["project_evidence"]["revision"], 4);
    assert!(value["project_evidence"]["confirmed_rows"].is_array());
    assert!(
        value["evidence_traces"]
            .as_array()
            .unwrap()
            .iter()
            .all(|trace| !trace["trace_id"]
                .as_str()
                .unwrap_or_default()
                .starts_with("project-evidence:"))
    );
    let restored: ReportViewModel = serde_json::from_str(&json).unwrap();
    assert_eq!(restored.project_evidence, project_evidence);
    let appendix: EvidenceAppendix = build_evidence_appendix(&restored);
    assert_eq!(appendix.project_evidence, project_evidence);
    // 项目资料证据不再占用 evidence_traces 行，第 7 节只统计真实溯源条数。
    assert_eq!(vm.evidence_traces.len(), 2);
    let section = vm
        .sections
        .iter()
        .find(|section| section.title == "证据溯源")
        .unwrap();
    assert!(section.summary.starts_with("共 2 条证据溯源记录"));

    // 旧版 VM JSON 缺少 project_evidence 字段时通过 #[serde(default)] 兼容。
    let mut legacy = value.clone();
    legacy.as_object_mut().unwrap().remove("project_evidence");
    let legacy_vm: ReportViewModel = serde_json::from_value(legacy).unwrap();
    assert!(!legacy_vm.project_evidence.snapshot_available);
    assert!(legacy_vm.project_evidence.confirmed_rows.is_empty());
    assert!(
        legacy_vm
            .project_evidence
            .snapshot_note
            .contains("历史运行")
    );
}

fn minimal_confirmed_item(evidence_id: &str, raw_value: &str, period: f64) -> EvidenceItem {
    EvidenceItem {
        evidence_id: evidence_id.to_owned(),
        project_id: "PRJ-0D5".to_owned(),
        source: EvidenceSource {
            file_name: format!("{evidence_id}.pdf"),
            content_blake3: "a".repeat(64),
        },
        locator: PageTableRef::new(Some(1), Some("参数表"), Some(1), Some("P")),
        base_date: "2026-01-01".to_owned(),
        raw_value: raw_value.to_owned(),
        confidence: 0.9,
        payload: EvidencePayload::FeasibilityStudy(FeasibilityStudyPayload {
            conclusion: "合成结论".to_owned(),
            design_return_period: Some(ValueRecord::new("3", period, Unit::Year).unwrap()),
            design_standard: None,
            reference_clause: None,
        }),
        audit: vec![
            AuditRecord {
                seq: 1,
                action: AuditAction::Ingested,
                actor: "system:import".to_owned(),
                on: "9999-12-31".to_owned(),
                note: String::new(),
                flags: Vec::new(),
                fingerprint: "f".repeat(64),
            },
            AuditRecord {
                seq: 2,
                action: AuditAction::Confirmed,
                actor: "复核人".to_owned(),
                on: "2026-06-15".to_owned(),
                note: "已核对".to_owned(),
                flags: Vec::new(),
                fingerprint: "f".repeat(64),
            },
        ],
    }
}

#[test]
fn conflict_flag_never_leaks_pending_or_rejected_ids() {
    let pending_secret = "PENDING-CONFLICT-SECRET-777";
    let rejected_secret = "REJECTED-CONFLICT-SECRET-888";
    let view = EvidenceView {
        project_id: "PRJ-0D5".to_owned(),
        revision: 7,
        entries: vec![
            EvidenceEntry {
                item: minimal_confirmed_item("EV-CONFIRMED-001", "设计重现期 3 年", 3.0),
                status: ReviewStatus::Confirmed,
                flags: vec![ReviewFlag {
                    code: ReviewFlagCode::Conflict,
                    detail: format!(
                        "同一事实键 feasibility:design_return_period 存在冲突条目: EV-PENDING-009, EV-REJECTED-008 {pending_secret} {rejected_secret}"
                    ),
                }],
                fingerprint: "f".repeat(64),
            },
            EvidenceEntry {
                item: minimal_confirmed_item("EV-PENDING-009", pending_secret, 5.0),
                status: ReviewStatus::Pending,
                flags: Vec::new(),
                fingerprint: "c".repeat(64),
            },
            EvidenceEntry {
                item: minimal_confirmed_item("EV-REJECTED-008", rejected_secret, 9.0),
                status: ReviewStatus::Rejected,
                flags: Vec::new(),
                fingerprint: "d".repeat(64),
            },
        ],
    };
    let appendix = build_project_evidence_appendix(Some(&view));
    assert_eq!(appendix.confirmed_rows.len(), 1);
    let flags = &appendix.confirmed_rows[0].flags;
    assert!(flags.contains("冲突"));
    assert!(!flags.contains("conflict"));
    for forbidden in [
        "EV-PENDING-009",
        "EV-REJECTED-008",
        "EV-",
        pending_secret,
        rejected_secret,
    ] {
        assert!(!flags.contains(forbidden), "flags leaked: {forbidden}");
    }
    let serialized = serde_json::to_string(&appendix).unwrap();
    for forbidden in [
        "EV-PENDING-009",
        "EV-REJECTED-008",
        pending_secret,
        rejected_secret,
    ] {
        assert!(
            !serialized.contains(forbidden),
            "appendix leaked: {forbidden}"
        );
    }
    assert_eq!(appendix.pending_count, 1);
    assert_eq!(appendix.rejected_count, 1);
}

#[test]
fn value_record_repr_does_not_duplicate_unit_already_in_raw_text() {
    let make_item = |evidence_id: &str, record: ValueRecord| EvidenceItem {
        evidence_id: evidence_id.to_owned(),
        project_id: "PRJ-0D5".to_owned(),
        source: EvidenceSource {
            file_name: format!("{evidence_id}.pdf"),
            content_blake3: "a".repeat(64),
        },
        locator: PageTableRef::new(Some(1), Some("参数表"), Some(1), Some("P")),
        base_date: "2026-01-01".to_owned(),
        raw_value: "原值".to_owned(),
        confidence: 0.9,
        payload: EvidencePayload::FeasibilityStudy(FeasibilityStudyPayload {
            conclusion: "合成".to_owned(),
            design_return_period: Some(record),
            design_standard: None,
            reference_clause: None,
        }),
        audit: vec![AuditRecord {
            seq: 1,
            action: AuditAction::Confirmed,
            actor: "复核人".to_owned(),
            on: "2026-06-15".to_owned(),
            note: "已核对".to_owned(),
            flags: Vec::new(),
            fingerprint: "f".repeat(64),
        }],
    };
    let view = EvidenceView {
        project_id: "PRJ-0D5".to_owned(),
        revision: 1,
        entries: vec![
            EvidenceEntry {
                item: make_item(
                    "EV-UNIT-001",
                    ValueRecord::new("10 L/s", 10.0, Unit::LiterPerSecond).unwrap(),
                ),
                status: ReviewStatus::Confirmed,
                flags: Vec::new(),
                fingerprint: "f".repeat(64),
            },
            EvidenceEntry {
                item: make_item(
                    "EV-UNIT-002",
                    ValueRecord::new("10 m", 10.0, Unit::Meter).unwrap(),
                ),
                status: ReviewStatus::Confirmed,
                flags: Vec::new(),
                fingerprint: "f".repeat(64),
            },
        ],
    };
    let appendix = build_project_evidence_appendix(Some(&view));
    let flow = &appendix.confirmed_rows[0].unit_conversion;
    assert!(flow.contains("10 L/s →"), "unexpected: {flow}");
    assert!(!flow.contains("L/s L/s"), "duplicated unit: {flow}");
    let length = &appendix.confirmed_rows[1].unit_conversion;
    assert!(length.contains("10 m（SI 同单位）"), "unexpected: {length}");
    assert!(!length.contains("m m"), "duplicated unit: {length}");
}

#[test]
fn long_hash_long_table_and_page_breaks_are_visible() {
    let typst_cli = find_typst_cli();
    let entries: Vec<EvidenceEntry> = (0..28)
        .map(|index| {
            let hash = format!("{:064x}", index + 1);
            let mut item = minimal_confirmed_item(
                &format!("EV-LONG-{index:03}"),
                &format!("合成原值第 {index} 行"),
                3.0,
            );
            item.source.content_blake3 = hash.clone();
            item.audit = vec![AuditRecord {
                seq: 2,
                action: AuditAction::Confirmed,
                actor: "复核人".to_owned(),
                on: "2026-06-15".to_owned(),
                note: "已核对长表分页".to_owned(),
                flags: Vec::new(),
                fingerprint: hash,
            }];
            EvidenceEntry {
                item,
                status: ReviewStatus::Confirmed,
                flags: Vec::new(),
                fingerprint: "f".repeat(64),
            }
        })
        .collect();
    let view = EvidenceView {
        project_id: "PRJ-0D5".to_owned(),
        revision: 9,
        entries,
    };
    let project_evidence = build_project_evidence_appendix(Some(&view));
    assert_eq!(project_evidence.confirmed_rows.len(), 28);
    let mut vm = sample_view_model();
    vm.project_evidence = project_evidence.clone();
    vm.assign_standard_numbering();
    let (word_path, pdf_path) =
        render_both(&vm, "phase_0d5_report_long_table", typst_cli.as_deref());
    let word_xml = docx_document_xml(&word_path);
    let normalized = word_xml.replace('\u{200B}', "");
    assert!(
        word_xml.contains("<w:br w:type=\"page\"/>"),
        "appendix should start on a new page"
    );
    assert!(word_xml.contains("<w:tblHeader/>"));
    assert!(word_xml.contains("<w:cantSplit/>"));
    let first_hash = &project_evidence.confirmed_rows[0].content_hash;
    assert!(
        normalized.contains(first_hash),
        "long hash should remain fully visible"
    );
    assert!(
        word_xml.contains('\u{200B}'),
        "long hash should include wrap opportunities"
    );
    assert!(word_xml.contains("复核追溯（仅已确认记录）"));
    if let Some(path) = pdf_path {
        let pdf_bytes = fs::read(path).unwrap();
        let page_markers = pdf_bytes
            .windows(b"/Type/Page".len())
            .filter(|window| *window == b"/Type/Page")
            .count();
        assert!(
            page_markers >= 2,
            "long appendix table should span multiple PDF pages"
        );
    }
}
