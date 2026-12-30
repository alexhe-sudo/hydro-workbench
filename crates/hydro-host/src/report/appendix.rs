//! Word 与 Typst PDF 共用的证据附录模型。
//!
//! 两个渲染器都从同一个 [`ReportViewModel`] 派生 [`EvidenceAppendix`]，确保同源数值、
//! 四轴状态、造价口径、规范引用、人工复核与缺证清单在 Word 与 PDF 中保持一致。

use crate::application::evidence::EvidenceView;
use hydro_domain::project_evidence::{
    AuditAction, EvidencePayload, PROJECT_EVIDENCE_SCHEMA_VERSION, ReviewFlag, ReviewStatus,
    ValueRecord,
};
use hydro_domain::report::{
    PROJECT_EVIDENCE_REVIEW_DISCLAIMER, ProjectEvidenceAppendix, ProjectEvidenceAppendixRow,
    ReportViewModel, RuleCheckRowView,
};
use serde::{Deserialize, Serialize};

/// 证据附录的来源指纹。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppendixSource {
    pub report_id: String,
    pub project_id: String,
    pub project_name: String,
    pub scenario_id: String,
    pub scenario_name: String,
    pub doc_hash: String,
    pub run_id: String,
    pub simulation_key: String,
    pub ruleset_id: String,
    pub ruleset_version: String,
    pub generated_at: String,
    pub engine_name: String,
    pub engine_tag: String,
}

/// 同源关键指标行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppendixNumericRow {
    pub label: String,
    pub display_value: String,
    pub raw_value: String,
    pub source: String,
}

/// 四轴状态行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppendixAxisRow {
    pub axis_label: String,
    pub status_code: String,
    pub status_label: String,
    pub reasons: String,
}

/// 造价口径条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppendixCostRow {
    pub item: String,
    pub value: String,
}

/// 规范/资料引用行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppendixCitationRow {
    pub rule_id: String,
    pub rule_name: String,
    pub standard_clause: String,
    pub severity: String,
    pub citation_status: String,
    pub source_basis: String,
}

/// 人工复核行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppendixReviewRow {
    pub rule_id: String,
    pub rule_name: String,
    pub standard_clause: String,
    pub status_label: String,
    pub review_label: String,
    pub reason: String,
}

/// 缺证/待补证事项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppendixMissingRow {
    pub category: String,
    pub item: String,
    pub detail: String,
}

/// Word 与 Typst PDF 共享的证据附录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceAppendix {
    pub title: String,
    pub source: AppendixSource,
    pub numeric_rows: Vec<AppendixNumericRow>,
    pub four_axis_rows: Vec<AppendixAxisRow>,
    pub cost_rows: Vec<AppendixCostRow>,
    pub citation_rows: Vec<AppendixCitationRow>,
    pub review_rows: Vec<AppendixReviewRow>,
    pub missing_rows: Vec<AppendixMissingRow>,
    pub missing_summary: String,
    pub human_review_flag: String,
    pub overall_disclaimer: String,
    pub numerical_policy_note: String,
    pub project_evidence: ProjectEvidenceAppendix,
}

fn join_or_none(items: &[String]) -> String {
    if items.is_empty() {
        "无".to_owned()
    } else {
        items.join("；")
    }
}

fn raw_quantity_repr(value: f64, unit: &str) -> String {
    if !value.is_finite() {
        return "N/A".to_owned();
    }
    if unit.trim().is_empty() {
        format!("{value}")
    } else {
        format!("{value} {}", unit.trim())
    }
}

fn display_with_unit(value: &str, unit: &str) -> String {
    if value == "N/A" || unit.trim().is_empty() {
        value.to_owned()
    } else {
        format!("{value} {}", unit.trim())
    }
}

fn standard_clause(row: &RuleCheckRowView) -> String {
    format!("{} {}", row.standard.trim(), row.clause.trim())
        .trim()
        .to_owned()
}

fn citation_status(row: &RuleCheckRowView) -> &'static str {
    let standard = row.standard.as_str();
    if standard.starts_with("待核") || standard.contains("历史依据待核") {
        "待核引用"
    } else if standard.starts_with("项目参考") {
        "项目参考"
    } else if standard.starts_with("软件策略") {
        "软件策略"
    } else {
        "已核验标准"
    }
}

fn source_basis_for_rule(
    view_model: &ReportViewModel,
    index: usize,
    row: &RuleCheckRowView,
) -> String {
    let offset = view_model.key_metrics.len();
    if let Some(trace) = view_model.evidence_traces.get(offset + index)
        && trace.metric_or_rule == row.rule_id
    {
        return trace.source_basis.clone();
    }
    if let Some(trace) = view_model
        .evidence_traces
        .iter()
        .find(|trace| trace.metric_or_rule == row.rule_id)
    {
        return trace.source_basis.clone();
    }
    let clause = standard_clause(row);
    if clause.is_empty() {
        row.name.clone()
    } else {
        clause
    }
}

/// 清洗并裁剪外部文本，防止文档注入控制字符与长文本溢出。
fn clip_text(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    let mut truncated = false;
    let mut last_space = false;
    for ch in raw.chars() {
        let mapped = if ch.is_control() || ch.is_whitespace() {
            ' '
        } else {
            ch
        };
        if mapped == ' ' {
            if out.is_empty() || last_space {
                continue;
            }
            last_space = true;
        } else {
            last_space = false;
        }
        if count >= max_chars {
            truncated = true;
            break;
        }
        out.push(mapped);
        count += 1;
    }
    let trimmed = out.trim_end();
    if truncated {
        format!("{trimmed}…（已截断）")
    } else {
        trimmed.to_owned()
    }
}

/// 原值文本已自带单位时不再追加单位，避免出现“10 L/s L/s”。
fn raw_text_with_unit(raw_text: &str, unit_symbol: &str) -> String {
    let clipped = clip_text(raw_text, 80);
    let trimmed = clipped.trim_end();
    if unit_symbol.is_empty() || trimmed.ends_with(unit_symbol) {
        clipped
    } else {
        format!("{trimmed} {unit_symbol}")
    }
}

fn value_record_repr(record: &ValueRecord) -> String {
    let original = raw_text_with_unit(&record.raw_text, record.original_unit.symbol());
    if record.original_unit == record.si_unit {
        format!("{original}（SI 同单位）")
    } else {
        format!(
            "{original} → {} {}（换算系数 {}）",
            record.si_value,
            record.si_unit.symbol(),
            record.conversion.factor
        )
    }
}

fn payload_units_and_conversion(payload: &EvidencePayload) -> String {
    match payload {
        EvidencePayload::FeasibilityStudy(payload) => match &payload.design_return_period {
            Some(value) => format!("设计重现期：{}", value_record_repr(value)),
            None => "不适用（未给出设计重现期）".to_owned(),
        },
        EvidencePayload::DrawingReviewComment(_) => "不适用（审图意见无量化值）".to_owned(),
        EvidencePayload::LocalStormFormula(payload) => format!(
            "公式 {}：参数 a 单位 {}；b/t 单位 {}；c、n 无量纲",
            clip_text(&payload.formula_id, 60),
            payload.coefficient_unit.symbol(),
            payload.time_unit.symbol()
        ),
        EvidencePayload::PumpCurve(payload) => {
            let points: Vec<String> = payload
                .points
                .iter()
                .enumerate()
                .map(|(index, point)| {
                    format!(
                        "第{}点 Q={}；H={}",
                        index + 1,
                        value_record_repr(&point.flow),
                        value_record_repr(&point.head)
                    )
                })
                .collect();
            format!(
                "水泵 {}：{}",
                clip_text(&payload.pump_id, 60),
                points.join("；")
            )
        }
        EvidencePayload::CostTable(payload) => {
            let rows: Vec<String> = payload
                .rows
                .iter()
                .map(|row| {
                    format!(
                        "{} {}：数量 {} {}；单价 {}",
                        clip_text(&row.item_code, 60),
                        clip_text(&row.description, 80),
                        row.quantity,
                        clip_text(&row.quantity_unit, 30),
                        value_record_repr(&row.unit_price)
                    )
                })
                .collect();
            format!(
                "造价表 {}：{}",
                clip_text(&payload.table_name, 80),
                rows.join("；")
            )
        }
    }
}

fn payload_kind_label(payload: &EvidencePayload) -> &'static str {
    match payload {
        EvidencePayload::FeasibilityStudy(_) => "可研结论",
        EvidencePayload::DrawingReviewComment(_) => "审图意见",
        EvidencePayload::LocalStormFormula(_) => "地方暴雨强度公式",
        EvidencePayload::PumpCurve(_) => "水泵曲线",
        EvidencePayload::CostTable(_) => "造价表",
    }
}

fn flag_code_label(code: hydro_domain::project_evidence::ReviewFlagCode) -> &'static str {
    use hydro_domain::project_evidence::ReviewFlagCode;
    match code {
        ReviewFlagCode::LowConfidence => "low_confidence",
        ReviewFlagCode::Conflict => "conflict",
        ReviewFlagCode::MissingEvidence => "missing_evidence",
        ReviewFlagCode::OutOfApplicability => "out_of_applicability",
    }
}

fn flags_repr(flags: &[ReviewFlag]) -> String {
    use hydro_domain::project_evidence::ReviewFlagCode;
    if flags.is_empty() {
        return "无".to_owned();
    }
    flags
        .iter()
        .map(|flag| match flag.code {
            // 冲突详情可能包含其他条目编号（含待复核/已驳回），报告只输出中文标记。
            ReviewFlagCode::Conflict => "冲突（同一事实键存在不同取值条目）".to_owned(),
            _ => {
                let detail = clip_text(&flag.detail, 120);
                if detail.is_empty() {
                    flag_code_label(flag.code).to_owned()
                } else {
                    format!("{}：{}", flag_code_label(flag.code), detail)
                }
            }
        })
        .collect::<Vec<_>>()
        .join("；")
}

fn table_locator_repr(table: &str) -> String {
    let clipped = clip_text(table, 80);
    if clipped.starts_with('表') {
        clipped
    } else {
        format!("表 {clipped}")
    }
}

fn locator_repr(locator: &hydro_domain::project_evidence::PageTableRef) -> String {
    let mut parts = Vec::new();
    if let Some(page) = locator.page {
        parts.push(format!("页 {page}"));
    }
    if let Some(table) = &locator.table {
        parts.push(table_locator_repr(table));
    }
    if let Some(row) = locator.row {
        parts.push(format!("行 {row}"));
    }
    if let Some(item) = &locator.item {
        parts.push(format!("条目 {}", clip_text(item, 80)));
    }
    if parts.is_empty() {
        "缺定位（未提供页/表/行/项）".to_owned()
    } else {
        parts.join(" / ")
    }
}

/// 由本次运行冻结的证据快照构建项目资料证据附录。
/// 仅已确认记录进入追溯明细；待复核与已驳回仅披露数量与缺证，不泄漏任何内容。
pub fn build_project_evidence_appendix(view: Option<&EvidenceView>) -> ProjectEvidenceAppendix {
    let Some(view) = view else {
        return ProjectEvidenceAppendix::default();
    };
    let mut confirmed_rows = Vec::new();
    let mut pending_count = 0usize;
    let mut rejected_count = 0usize;
    for entry in &view.entries {
        match entry.status {
            ReviewStatus::Pending => pending_count += 1,
            ReviewStatus::Rejected => rejected_count += 1,
            ReviewStatus::Confirmed => {
                let item = &entry.item;
                let review = item
                    .audit
                    .iter()
                    .rev()
                    .find(|record| record.action == AuditAction::Confirmed);
                let (reviewer, reviewed_on, review_note, audit_seq) = match review {
                    Some(record) => (
                        clip_text(&record.actor, 120),
                        clip_text(&record.on, 32),
                        clip_text(&record.note, 300),
                        record.seq,
                    ),
                    None => ("未知".to_owned(), "未知".to_owned(), String::new(), 0),
                };
                let review_note = if review_note.is_empty() {
                    "无".to_owned()
                } else {
                    review_note
                };
                let raw_value = clip_text(&item.raw_value, 300);
                let raw_value = if raw_value.is_empty() {
                    "（空）".to_owned()
                } else {
                    raw_value
                };
                confirmed_rows.push(ProjectEvidenceAppendixRow {
                    evidence_id: clip_text(&item.evidence_id, 128),
                    kind: payload_kind_label(&item.payload).to_owned(),
                    file_name: clip_text(&item.source.file_name, 200),
                    content_hash: clip_text(&item.source.content_blake3, 80),
                    locator: clip_text(&locator_repr(&item.locator), 200),
                    base_date: clip_text(&item.base_date, 32),
                    raw_value,
                    unit_conversion: clip_text(&payload_units_and_conversion(&item.payload), 400),
                    reviewer,
                    reviewed_on,
                    review_note,
                    version: format!(
                        "证据格式 v{PROJECT_EVIDENCE_SCHEMA_VERSION} / 审计版本 {audit_seq}"
                    ),
                    flags: clip_text(&flags_repr(&entry.flags), 300),
                    fingerprint: clip_text(&entry.fingerprint, 80),
                });
            }
        }
    }
    let pending_disclosure = if pending_count == 0 {
        "无待复核项目资料证据。".to_owned()
    } else {
        format!(
            "待复核项目资料证据 {pending_count} 项：尚未确认，不纳入本报告证据追溯，不披露其内容。"
        )
    };
    let rejected_disclosure = if rejected_count == 0 {
        "无已驳回项目资料证据。".to_owned()
    } else {
        format!(
            "已驳回项目资料证据 {rejected_count} 项：未通过复核，不纳入本报告证据追溯，不披露其内容。"
        )
    };
    ProjectEvidenceAppendix {
        snapshot_available: true,
        revision: view.revision,
        snapshot_note: format!(
            "已读取本次运行冻结的项目资料证据快照（修订号 {}），仅纳入已确认记录；{}",
            view.revision, PROJECT_EVIDENCE_REVIEW_DISCLAIMER
        ),
        confirmed_rows,
        pending_count,
        rejected_count,
        pending_disclosure,
        rejected_disclosure,
        review_disclaimer: PROJECT_EVIDENCE_REVIEW_DISCLAIMER.to_owned(),
    }
}

/// 由受控视图模型派生共享证据附录。所有展示文本均直接取自视图模型，不二次推算数值。
pub fn build_evidence_appendix(view_model: &ReportViewModel) -> EvidenceAppendix {
    let metadata = &view_model.metadata;
    let source = AppendixSource {
        report_id: metadata.report_id.clone(),
        project_id: metadata.project_id.clone(),
        project_name: metadata.project_name.clone(),
        scenario_id: metadata.scenario_id.clone(),
        scenario_name: metadata.scenario_name.clone(),
        doc_hash: metadata.doc_hash.clone(),
        run_id: metadata.run_id.clone().unwrap_or_else(|| "N/A".to_owned()),
        simulation_key: metadata
            .simulation_key
            .clone()
            .unwrap_or_else(|| "N/A".to_owned()),
        ruleset_id: metadata.ruleset_id.clone(),
        ruleset_version: metadata.ruleset_version.clone(),
        generated_at: metadata.generated_at.clone(),
        engine_name: metadata.engine_name.clone(),
        engine_tag: metadata.engine_tag.clone(),
    };

    let numeric_rows: Vec<AppendixNumericRow> = view_model
        .key_metrics
        .iter()
        .map(|metric| AppendixNumericRow {
            label: metric.label_zh.clone(),
            display_value: display_with_unit(&metric.display_value, &metric.display_unit),
            raw_value: raw_quantity_repr(metric.raw_value, &metric.raw_unit),
            source: metric.source_label_zh.clone(),
        })
        .collect();

    let axes = [
        &view_model.four_axis.execution,
        &view_model.four_axis.numerical,
        &view_model.four_axis.compliance,
        &view_model.four_axis.data,
    ];
    let four_axis_rows: Vec<AppendixAxisRow> = axes
        .iter()
        .map(|axis| AppendixAxisRow {
            axis_label: axis.axis_label_zh.clone(),
            status_code: axis.status_code.clone(),
            status_label: axis.status_label_zh.clone(),
            reasons: join_or_none(&axis.reasons),
        })
        .collect();

    let cost = &view_model.cost_summary;
    let cost_rows = vec![
        AppendixCostRow {
            item: "价目表".to_owned(),
            value: format!("{}（{}）", cost.price_book_id, cost.price_book_source),
        },
        AppendixCostRow {
            item: "造价完整性".to_owned(),
            value: cost.completeness_label_zh.clone(),
        },
        AppendixCostRow {
            item: "总长度".to_owned(),
            value: cost.total_length_display.clone(),
        },
        AppendixCostRow {
            item: "已计价长度".to_owned(),
            value: cost.priced_length_display.clone(),
        },
        AppendixCostRow {
            item: "未计价长度".to_owned(),
            value: cost.unpriced_length_display.clone(),
        },
        AppendixCostRow {
            item: "总造价".to_owned(),
            value: cost.total_cost_display.clone(),
        },
        AppendixCostRow {
            item: "总造价（万元）".to_owned(),
            value: cost.total_cost_wan_display.clone(),
        },
        AppendixCostRow {
            item: "未计价构件".to_owned(),
            value: if cost.unpriced_elements.is_empty() {
                "无".to_owned()
            } else {
                cost.unpriced_elements.join("、")
            },
        },
        AppendixCostRow {
            item: "造价口径说明".to_owned(),
            value: cost.disclaimer.clone(),
        },
    ];

    let citation_rows: Vec<AppendixCitationRow> = view_model
        .rule_checks
        .iter()
        .enumerate()
        .map(|(index, row)| AppendixCitationRow {
            rule_id: row.rule_id.clone(),
            rule_name: row.name.clone(),
            standard_clause: standard_clause(row),
            severity: row.severity_label_zh.clone(),
            citation_status: citation_status(row).to_owned(),
            source_basis: source_basis_for_rule(view_model, index, row),
        })
        .collect();

    let review_rows: Vec<AppendixReviewRow> = view_model
        .rule_checks
        .iter()
        .filter(|row| row.requires_human_review)
        .map(|row| AppendixReviewRow {
            rule_id: row.rule_id.clone(),
            rule_name: row.name.clone(),
            standard_clause: standard_clause(row),
            status_label: row.status_label_zh.clone(),
            review_label: row.review_label_zh.clone(),
            reason: row.reason.clone(),
        })
        .collect();

    let mut missing_rows = Vec::new();
    if view_model.key_metrics.is_empty() {
        missing_rows.push(AppendixMissingRow {
            category: "关键指标".to_owned(),
            item: "关键指标".to_owned(),
            detail: "无关键指标数据".to_owned(),
        });
    }
    for metric in &view_model.key_metrics {
        if metric.display_value == "N/A" || !metric.raw_value.is_finite() {
            missing_rows.push(AppendixMissingRow {
                category: "关键指标".to_owned(),
                item: metric.label_zh.clone(),
                detail: "展示值或原始值为 N/A".to_owned(),
            });
        }
    }
    if view_model.rule_checks.is_empty() {
        missing_rows.push(AppendixMissingRow {
            category: "规范核查".to_owned(),
            item: "规范规则核查".to_owned(),
            detail: "无规范规则核查数据".to_owned(),
        });
    }
    for row in &view_model.rule_checks {
        if row.status == hydro_domain::rules::RuleOutcomeStatus::Unknown {
            missing_rows.push(AppendixMissingRow {
                category: "规范核查".to_owned(),
                item: row.name.clone(),
                detail: "规则状态未知，缺少判定依据".to_owned(),
            });
        }
        let status = citation_status(row);
        if status == "待核引用" {
            missing_rows.push(AppendixMissingRow {
                category: "规范引用".to_owned(),
                item: format!("{} {}", row.rule_id, row.name),
                detail: "引用依据待核验".to_owned(),
            });
        }
    }
    if cost.by_spec.is_empty() {
        missing_rows.push(AppendixMissingRow {
            category: "工程量".to_owned(),
            item: "管材工程量".to_owned(),
            detail: "无管材工程量数据".to_owned(),
        });
    }
    if cost.completeness != hydro_domain::cost::CostCompleteness::Complete
        || !cost.unpriced_elements.is_empty()
    {
        missing_rows.push(AppendixMissingRow {
            category: "造价".to_owned(),
            item: "未计价管段".to_owned(),
            detail: format!(
                "完整性：{}；未计价长度：{}；缺价构件：{}",
                cost.completeness_label_zh,
                cost.unpriced_length_display,
                if cost.unpriced_elements.is_empty() {
                    "无".to_owned()
                } else {
                    cost.unpriced_elements.join("、")
                }
            ),
        });
    }
    if metadata.run_id.is_none() {
        missing_rows.push(AppendixMissingRow {
            category: "运行证据".to_owned(),
            item: "run_id".to_owned(),
            detail: "缺少运行编号".to_owned(),
        });
    }
    if metadata.simulation_key.is_none() {
        missing_rows.push(AppendixMissingRow {
            category: "运行证据".to_owned(),
            item: "simulation_key".to_owned(),
            detail: "缺少模拟键".to_owned(),
        });
    }
    if metadata.doc_hash.trim().is_empty() {
        missing_rows.push(AppendixMissingRow {
            category: "模型基线".to_owned(),
            item: "doc_hash".to_owned(),
            detail: "缺少模型文档哈希".to_owned(),
        });
    }
    if view_model.evidence_traces.is_empty() {
        missing_rows.push(AppendixMissingRow {
            category: "证据溯源".to_owned(),
            item: "证据溯源记录".to_owned(),
            detail: "无证据溯源记录".to_owned(),
        });
    }
    for trace in &view_model.evidence_traces {
        if trace.raw_value_repr == "N/A" {
            missing_rows.push(AppendixMissingRow {
                category: "证据溯源".to_owned(),
                item: format!("{} {}", trace.trace_id, trace.metric_or_rule),
                detail: "原始值为 N/A".to_owned(),
            });
        }
    }
    if view_model.figures.is_empty() {
        missing_rows.push(AppendixMissingRow {
            category: "图表".to_owned(),
            item: "工程图表".to_owned(),
            detail: "无工程图表数据".to_owned(),
        });
    }

    let project_evidence = view_model.project_evidence.clone();
    if !project_evidence.snapshot_available {
        missing_rows.push(AppendixMissingRow {
            category: "项目资料证据".to_owned(),
            item: "冻结证据快照".to_owned(),
            detail: "历史运行无项目资料证据快照（兼容披露，不视为缺证）".to_owned(),
        });
    } else {
        if project_evidence.pending_count > 0 {
            missing_rows.push(AppendixMissingRow {
                category: "项目资料证据".to_owned(),
                item: format!("待复核证据 {} 项", project_evidence.pending_count),
                detail: "待复核资料尚未确认，不披露内容，不纳入证据追溯".to_owned(),
            });
        }
        if project_evidence.rejected_count > 0 {
            missing_rows.push(AppendixMissingRow {
                category: "项目资料证据".to_owned(),
                item: format!("已驳回证据 {} 项", project_evidence.rejected_count),
                detail: "已驳回资料未通过复核，不披露内容，不纳入证据追溯".to_owned(),
            });
        }
    }
    let missing_summary = if missing_rows.is_empty() {
        "无缺证项（全部证据齐全）".to_owned()
    } else {
        format!("共 {} 项缺证/待补证事项", missing_rows.len())
    };
    let human_review_flag = if view_model.four_axis.has_human_review_items {
        "存在需人工复核条文，请专业工程师逐条签字确认。".to_owned()
    } else {
        "当前无强制人工复核标注项，仍须执行常规校审。".to_owned()
    };

    EvidenceAppendix {
        title: "共享证据附录".to_owned(),
        source,
        numeric_rows,
        four_axis_rows,
        cost_rows,
        citation_rows,
        review_rows,
        missing_rows,
        missing_summary,
        human_review_flag,
        overall_disclaimer: view_model.four_axis.overall_disclaimer.clone(),
        numerical_policy_note: view_model.four_axis.numerical_policy_note.clone(),
        project_evidence,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hydro_domain::project_evidence::PageTableRef;

    #[test]
    fn locator_table_with_existing_prefix_does_not_duplicate_表() {
        let locator = PageTableRef::new(Some(3), Some("表3-1"), Some(4), Some("C-01"));
        assert_eq!(locator_repr(&locator), "页 3 / 表3-1 / 行 4 / 条目 C-01");

        let spaced = PageTableRef::new(None, Some(" 表 2 "), None, None::<&str>);
        assert_eq!(locator_repr(&spaced), "表 2");
    }

    #[test]
    fn locator_table_preserves_plain_number_and_other_locators() {
        let numeric = PageTableRef::new(Some(1), Some("3-2"), Some(5), Some("P-1"));
        assert_eq!(locator_repr(&numeric), "页 1 / 表 3-2 / 行 5 / 条目 P-1");

        let named = PageTableRef::new(None, Some("工程量清单"), None, None::<&str>);
        assert_eq!(locator_repr(&named), "表 工程量清单");

        let suffix = PageTableRef::new(Some(2), Some("设计参数表"), None, None::<&str>);
        assert_eq!(locator_repr(&suffix), "页 2 / 表 设计参数表");

        let missing = PageTableRef::new(None, None::<&str>, None, None::<&str>);
        assert_eq!(locator_repr(&missing), "缺定位（未提供页/表/行/项）");
    }
}
