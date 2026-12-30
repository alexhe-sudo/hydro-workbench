//! 基于 `zip` + `quick-xml` 事件树的 OOXML 局部母版填充引擎。
//!
//! 渲染器只对带 `<w:sdt>` 内容控件的节点做结构化局部替换，其余 XML 节点、
//! 命名空间、样式、页眉页脚域代码以及未触碰的 ZIP 部件全部原样保留。

use crate::report::template::build_default_template_docx_bytes;
use crate::report::{
    DocxRenderOptions, RenderedChart, RenderedReportArtifact, ReportError, ReportRenderer, Result,
};
use hydro_domain::report::ReportViewModel;
use quick_xml::escape::escape as escape_attr;
use quick_xml::events::{BytesCData, BytesDecl, BytesEnd, BytesPI, BytesStart, BytesText, Event};
use quick_xml::{Reader, Writer};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

/// 主图最大宽度（EMU，约 5.9 英寸）。
const MAX_CHART_WIDTH_EMU: i64 = 5_400_000;
/// 主图最大高度（EMU，约 8.3 英寸），避免纵向长图跨页溢出。
const MAX_CHART_HEIGHT_EMU: i64 = 7_620_000;
const IMAGE_REL_TYPE: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/image";
const RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const CONTENT_TYPES_NS: &str = "http://schemas.openxmlformats.org/package/2006/content-types";
const DOCUMENT_PART: &str = "word/document.xml";
const DOCUMENT_RELS_PART: &str = "word/_rels/document.xml.rels";
const CONTENT_TYPES_PART: &str = "[Content_Types].xml";
const PRIMARY_CHART_TAG: &str = "figure.primary_chart";
const COMPARISON_CHART_TAG: &str = "figure.comparison_chart";

/// 从视图模型映射得到的模板填充上下文。
#[derive(Debug, Clone, PartialEq)]
pub struct TemplateBindings<'a> {
    /// 标量 SDT 标签到最终文本值的映射。
    pub scalars: BTreeMap<String, String>,
    /// 动态表格行 SDT 标签到行数据的映射。
    pub tables: BTreeMap<String, Vec<BTreeMap<String, String>>>,
    /// 图片 SDT 标签到已渲染图表的映射。
    pub images: BTreeMap<String, &'a RenderedChart>,
}

fn make_row(pairs: Vec<(&str, String)>) -> BTreeMap<String, String> {
    pairs
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

fn placeholder_row(
    columns: &[&str],
    label_column: &str,
    label: &str,
    value: &str,
) -> BTreeMap<String, String> {
    columns
        .iter()
        .map(|column| {
            let text = if *column == label_column {
                label.to_owned()
            } else {
                value.to_owned()
            };
            ((*column).to_owned(), text)
        })
        .collect()
}

fn reason_text(reasons: &[String]) -> String {
    if reasons.is_empty() {
        "无".to_owned()
    } else {
        reasons.join("；")
    }
}

fn figure_caption_text(figure: &hydro_domain::report::FigureSpec) -> String {
    format!("{} {}", figure.figure_number, figure.caption)
}

impl<'a> TemplateBindings<'a> {
    /// 按固定字段契约把 `ReportViewModel` 与已渲染图表映射为填充上下文。
    pub fn from_view_model(view_model: &ReportViewModel, charts: &'a [RenderedChart]) -> Self {
        let mut scalars = BTreeMap::new();
        let metadata = &view_model.metadata;
        let mut insert = |key: &str, value: String| {
            scalars.insert(key.to_owned(), value);
        };

        insert("header.project_name", metadata.project_name.clone());
        insert("report.title", metadata.report_title.clone());
        insert("report.id", metadata.report_id.clone());
        insert("report.generated_at", metadata.generated_at.clone());
        insert("project.name", metadata.project_name.clone());
        insert("project.id", metadata.project_id.clone());
        insert("project.discipline", metadata.discipline_label.clone());
        insert("scenario.name", metadata.scenario_name.clone());
        insert("scenario.id", metadata.scenario_id.clone());
        insert("scenario.type", metadata.scenario_type_label.clone());
        insert("engine.name", metadata.engine_name.clone());
        insert("engine.tag", metadata.engine_tag.clone());
        insert("ruleset.id", metadata.ruleset_id.clone());
        insert("ruleset.version", metadata.ruleset_version.clone());
        insert("model.doc_hash", metadata.doc_hash.clone());
        insert(
            "run.id",
            metadata.run_id.as_deref().unwrap_or("N/A").to_owned(),
        );
        insert(
            "run.simulation_key",
            metadata
                .simulation_key
                .as_deref()
                .unwrap_or("N/A")
                .to_owned(),
        );
        insert("report.author_note", metadata.author_note.clone());

        let axes = [
            ("execution", &view_model.four_axis.execution),
            ("numerical", &view_model.four_axis.numerical),
            ("compliance", &view_model.four_axis.compliance),
            ("data", &view_model.four_axis.data),
        ];
        for (axis_key, axis) in axes {
            insert(
                &format!("eval.{axis_key}.status"),
                format!("{} ({})", axis.status_label_zh, axis.status_code),
            );
            insert(
                &format!("eval.{axis_key}.reasons"),
                reason_text(&axis.reasons),
            );
        }
        insert(
            "eval.overall_disclaimer",
            view_model.four_axis.overall_disclaimer.clone(),
        );
        insert(
            "eval.numerical_policy_note",
            view_model.four_axis.numerical_policy_note.clone(),
        );
        insert(
            "eval.human_review_flag",
            if view_model.four_axis.has_human_review_items {
                "存在需人工复核条文，请专业工程师逐条签字确认。".to_owned()
            } else {
                "当前无强制人工复核标注项，仍须执行常规校审。".to_owned()
            },
        );

        let cost = &view_model.cost_summary;
        insert(
            "cost.price_book",
            format!("{}（{}）", cost.price_book_id, cost.price_book_source),
        );
        insert("cost.completeness", cost.completeness_label_zh.clone());
        insert("cost.total_length", cost.total_length_display.clone());
        insert("cost.priced_length", cost.priced_length_display.clone());
        insert("cost.unpriced_length", cost.unpriced_length_display.clone());
        insert("cost.total_cny", cost.total_cost_display.clone());
        insert("cost.total_wan", cost.total_cost_wan_display.clone());
        insert("cost.disclaimer", cost.disclaimer.clone());

        match &view_model.comparison {
            Some(comparison) => {
                insert(
                    "comparison.summary",
                    format!(
                        "对比基准“{}”与目标“{}”：{} 项指标、{} 项规则状态变化。",
                        comparison.base_scenario_name,
                        comparison.target_scenario_name,
                        comparison.metric_rows.len(),
                        comparison.rule_changes.len()
                    ),
                );
                insert("comparison.base_cost", comparison.base_cost_display.clone());
                insert(
                    "comparison.target_cost",
                    comparison.target_cost_display.clone(),
                );
                insert(
                    "comparison.delta_cost",
                    comparison.delta_cost_display.clone(),
                );
                insert(
                    "comparison.cost_note",
                    comparison.cost_completeness_note.clone(),
                );
            }
            None => {
                insert(
                    "comparison.summary",
                    "本报告为单工况计算书，未指定对比基准工况（不适用）。".to_owned(),
                );
                for key in [
                    "comparison.base_cost",
                    "comparison.target_cost",
                    "comparison.delta_cost",
                    "comparison.cost_note",
                ] {
                    insert(key, "不适用".to_owned());
                }
            }
        }

        let primary_figure = view_model
            .figures
            .iter()
            .find(|figure| figure.figure_id == PRIMARY_CHART_TAG)
            .or_else(|| view_model.figures.first());
        insert(
            "figure.primary_chart.caption",
            primary_figure.map_or_else(|| "图 1 暂无可绘制计算图".to_owned(), figure_caption_text),
        );
        let comparison_figure = view_model
            .figures
            .iter()
            .find(|figure| figure.figure_id == COMPARISON_CHART_TAG)
            .or_else(|| {
                if view_model.figures.len() >= 2 {
                    view_model.figures.get(1)
                } else {
                    None
                }
            });
        insert(
            "figure.comparison_chart.caption",
            comparison_figure.map_or_else(
                || "图 2 单工况模式无对比图（不适用）".to_owned(),
                figure_caption_text,
            ),
        );

        let mut tables = BTreeMap::new();

        let key_metric_rows = if view_model.key_metrics.is_empty() {
            vec![placeholder_row(
                &[
                    "col.label",
                    "col.value",
                    "col.unit",
                    "col.element_id",
                    "col.time",
                    "col.source",
                ],
                "col.label",
                "无关键指标数据",
                "N/A",
            )]
        } else {
            view_model
                .key_metrics
                .iter()
                .map(|metric| {
                    make_row(vec![
                        ("col.label", metric.label_zh.clone()),
                        ("col.value", metric.display_value.clone()),
                        ("col.unit", metric.display_unit.clone()),
                        (
                            "col.element_id",
                            metric
                                .element_id
                                .clone()
                                .unwrap_or_else(|| "N/A".to_owned()),
                        ),
                        ("col.time", metric.time_display.clone()),
                        ("col.source", metric.source_label_zh.clone()),
                    ])
                })
                .collect()
        };
        tables.insert("table.key_metrics".to_owned(), key_metric_rows);

        let rule_rows = if view_model.rule_checks.is_empty() {
            vec![placeholder_row(
                &[
                    "col.rule_name",
                    "col.standard_clause",
                    "col.severity",
                    "col.observed",
                    "col.threshold",
                    "col.status",
                    "col.review",
                    "col.reason",
                ],
                "col.rule_name",
                "无规范规则核查数据",
                "N/A",
            )]
        } else {
            view_model
                .rule_checks
                .iter()
                .map(|rule| {
                    make_row(vec![
                        ("col.rule_name", rule.name.clone()),
                        (
                            "col.standard_clause",
                            format!("{} {}", rule.standard, rule.clause)
                                .trim()
                                .to_owned(),
                        ),
                        ("col.severity", rule.severity_label_zh.clone()),
                        ("col.observed", rule.observed_display.clone()),
                        ("col.threshold", rule.threshold_display.clone()),
                        (
                            "col.status",
                            format!("{} ({:?})", rule.status_label_zh, rule.status),
                        ),
                        ("col.review", rule.review_label_zh.clone()),
                        (
                            "col.reason",
                            match &rule.element_id {
                                Some(id) => format!(
                                    "对象 {id}，{}，{}。{}",
                                    rule.time_display, rule.source_label_zh, rule.reason
                                ),
                                None => rule.reason.clone(),
                            },
                        ),
                    ])
                })
                .collect()
        };
        tables.insert("table.rule_checks".to_owned(), rule_rows);

        let cost_rows = if cost.by_spec.is_empty() {
            vec![placeholder_row(
                &[
                    "col.spec_id",
                    "col.dn",
                    "col.count",
                    "col.length",
                    "col.unit_price",
                    "col.subtotal",
                ],
                "col.spec_id",
                "无管材工程量数据",
                "N/A",
            )]
        } else {
            cost.by_spec
                .iter()
                .map(|spec| {
                    make_row(vec![
                        ("col.spec_id", spec.spec_id.clone()),
                        ("col.dn", spec.nominal_dn_label.clone()),
                        ("col.count", spec.pipe_count.to_string()),
                        ("col.length", spec.length_display.clone()),
                        ("col.unit_price", spec.unit_price_display.clone()),
                        ("col.subtotal", spec.subtotal_display.clone()),
                    ])
                })
                .collect()
        };
        tables.insert("table.cost_summary".to_owned(), cost_rows);

        let comparison_metric_rows = match &view_model.comparison {
            Some(comparison) if !comparison.metric_rows.is_empty() => comparison
                .metric_rows
                .iter()
                .map(|metric| {
                    make_row(vec![
                        ("col.label", metric.label_zh.clone()),
                        ("col.unit", metric.unit_display.clone()),
                        ("col.base", metric.base_display.clone()),
                        ("col.target", metric.target_display.clone()),
                        ("col.delta", metric.delta_display.clone()),
                    ])
                })
                .collect(),
            Some(_) => vec![placeholder_row(
                &[
                    "col.label",
                    "col.unit",
                    "col.base",
                    "col.target",
                    "col.delta",
                ],
                "col.label",
                "不适用（无可比指标）",
                "不适用",
            )],
            None => vec![placeholder_row(
                &[
                    "col.label",
                    "col.unit",
                    "col.base",
                    "col.target",
                    "col.delta",
                ],
                "col.label",
                "不适用（单工况）",
                "不适用",
            )],
        };
        tables.insert(
            "table.comparison_metrics".to_owned(),
            comparison_metric_rows,
        );

        let comparison_rule_rows = match &view_model.comparison {
            Some(comparison) if !comparison.rule_changes.is_empty() => comparison
                .rule_changes
                .iter()
                .map(|change| {
                    make_row(vec![
                        ("col.rule_id", change.rule_id.clone()),
                        ("col.standard_clause", change.standard_clause.clone()),
                        ("col.base_status", change.base_status_zh.clone()),
                        ("col.target_status", change.target_status_zh.clone()),
                    ])
                })
                .collect(),
            Some(_) => vec![placeholder_row(
                &[
                    "col.rule_id",
                    "col.standard_clause",
                    "col.base_status",
                    "col.target_status",
                ],
                "col.rule_id",
                "无规则状态变化",
                "不适用",
            )],
            None => vec![placeholder_row(
                &[
                    "col.rule_id",
                    "col.standard_clause",
                    "col.base_status",
                    "col.target_status",
                ],
                "col.rule_id",
                "不适用（单工况）",
                "不适用",
            )],
        };
        tables.insert("table.comparison_rules".to_owned(), comparison_rule_rows);

        let evidence_rows = if view_model.evidence_traces.is_empty() {
            vec![placeholder_row(
                &[
                    "col.trace_id",
                    "col.target",
                    "col.display_value",
                    "col.raw_value",
                    "col.source_basis",
                ],
                "col.trace_id",
                "无证据溯源数据",
                "N/A",
            )]
        } else {
            view_model
                .evidence_traces
                .iter()
                .map(|trace| {
                    let source_basis = format!(
                        "{}（场景：{}；运行：{}；模型哈希：{}）",
                        trace.source_basis,
                        trace.scenario_id,
                        trace.run_id.as_deref().unwrap_or("N/A"),
                        trace.doc_hash
                    );
                    make_row(vec![
                        ("col.trace_id", trace.trace_id.clone()),
                        ("col.target", trace.metric_or_rule.clone()),
                        ("col.display_value", trace.display_value.clone()),
                        ("col.raw_value", trace.raw_value_repr.clone()),
                        ("col.source_basis", source_basis),
                    ])
                })
                .collect()
        };
        tables.insert("table.evidence_traces".to_owned(), evidence_rows);

        let mut images = BTreeMap::new();
        for chart in charts {
            if chart.figure_id.starts_with("figure.") {
                images.insert(chart.figure_id.clone(), chart);
            }
        }
        let primary_chart = charts
            .iter()
            .find(|chart| chart.figure_id == PRIMARY_CHART_TAG)
            .or_else(|| charts.first());
        if let Some(chart) = primary_chart {
            images.insert(PRIMARY_CHART_TAG.to_owned(), chart);
        }
        let comparison_chart = charts
            .iter()
            .find(|chart| chart.figure_id == COMPARISON_CHART_TAG)
            .or_else(|| {
                if charts.len() >= 2 {
                    charts.get(1)
                } else {
                    None
                }
            });
        if let Some(chart) = comparison_chart {
            images.insert(COMPARISON_CHART_TAG.to_owned(), chart);
        }

        Self {
            scalars,
            tables,
            images,
        }
    }
}

/// Rust 原生 OOXML 局部母版填充渲染器。
#[derive(Debug, Clone, Copy, Default)]
pub struct OoxmlTemplateRenderer;

impl ReportRenderer for OoxmlTemplateRenderer {
    fn name(&self) -> &'static str {
        "rust-ooxml-template"
    }

    fn render_docx(
        &self,
        view_model: &ReportViewModel,
        charts: &[RenderedChart],
        options: &DocxRenderOptions,
        output_docx_path: &Path,
    ) -> Result<RenderedReportArtifact> {
        ensure_safe_path(output_docx_path, "输出文档")?;
        if let Some(path) = &options.template_path {
            ensure_safe_path(path, "Word 母版")?;
        }
        if let Some(path) = &options.charts_dir {
            ensure_safe_path(path, "图表输出目录")?;
        }
        if let Some(path) = &options.view_model_json_path {
            ensure_safe_path(path, "视图模型 JSON")?;
        }

        let template_bytes = match &options.template_path {
            Some(path) => fs::read(path).map_err(|error| {
                ReportError::InvalidInput(format!("Word 母版读取失败 {}：{error}", path.display()))
            })?,
            None => build_default_template_docx_bytes()?,
        };
        let bindings = TemplateBindings::from_view_model(view_model, charts);
        let appendix = crate::report::appendix::build_evidence_appendix(view_model);
        let docx_bytes = fill_template_docx(&template_bytes, &bindings, &appendix)?;
        let (view_model_path, chart_svg_paths, chart_png_paths) =
            write_companion_outputs(view_model, charts, options)?;
        atomic_write_bytes(output_docx_path, &docx_bytes)?;

        Ok(RenderedReportArtifact {
            docx_path: output_docx_path.to_path_buf(),
            view_model_path,
            chart_svg_paths,
            chart_png_paths,
            renderer_name: self.name().to_owned(),
        })
    }
}

fn ensure_safe_path(path: &Path, label: &str) -> Result<()> {
    crate::storage::validate_canonical_safe_path(path)
        .map_err(|error| ReportError::InvalidInput(format!("{label}路径不安全：{error}")))
}

/// 同目录 `.tmp` 写入后原子重命名覆盖目标文件。
pub(crate) fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<()> {
    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
    ensure_safe_path(path, "输出文件")?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            ReportError::InvalidInput(format!("输出路径缺少合法文件名：{}", path.display()))
        })?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp_path = parent.join(format!(
        ".{file_name}.{}.{}.{:x}.tmp",
        std::process::id(),
        counter,
        nonce
    ));

    let write_result = (|| -> std::io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp_path);
        return Err(error.into());
    }
    if let Err(error) = fs::rename(&temp_path, path) {
        let _ = fs::remove_file(&temp_path);
        return Err(error.into());
    }
    Ok(())
}

fn is_windows_reserved_stem(stem: &str) -> bool {
    let base = stem.split('.').next().unwrap_or(stem);
    let upper = base.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// 生成可安全用作伴生文件名的标识：仅保留 ASCII 字母数字、`_`、`-`、`.`，并规避 Windows 保留名。
pub(crate) fn sanitize_file_stem(stem: &str) -> String {
    let mut sanitized = String::with_capacity(stem.len());
    for ch in stem.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
            sanitized.push(ch);
        } else {
            sanitized.push('_');
        }
    }
    let trimmed = sanitized.trim_matches('.');
    if trimmed.is_empty() {
        "chart".to_owned()
    } else if is_windows_reserved_stem(trimmed) {
        format!("chart_{trimmed}")
    } else {
        trimmed.to_owned()
    }
}

/// 写出可选的视图模型 JSON 与图表伴生文件，返回产物路径。
pub(crate) fn write_companion_outputs(
    view_model: &ReportViewModel,
    charts: &[RenderedChart],
    options: &DocxRenderOptions,
) -> Result<(Option<PathBuf>, Vec<PathBuf>, Vec<PathBuf>)> {
    let view_model_path = match &options.view_model_json_path {
        Some(path) => {
            let json = serde_json::to_string_pretty(view_model)?;
            atomic_write_bytes(path, json.as_bytes())?;
            Some(path.clone())
        }
        None => None,
    };

    let mut chart_svg_paths = Vec::new();
    let mut chart_png_paths = Vec::new();
    if let Some(directory) = &options.charts_dir {
        fs::create_dir_all(directory)?;
        let mut used_stems = BTreeSet::new();
        for chart in charts {
            let base = sanitize_file_stem(&chart.figure_id);
            let mut stem = base.clone();
            let mut suffix = 1_u32;
            while !used_stems.insert(stem.clone()) {
                stem = format!("{base}_{suffix}");
                suffix += 1;
            }
            let svg_path = directory.join(format!("{stem}.svg"));
            let png_path = directory.join(format!("{stem}.png"));
            atomic_write_bytes(&svg_path, chart.svg.as_bytes())?;
            atomic_write_bytes(&png_path, &chart.png_bytes)?;
            chart_svg_paths.push(svg_path);
            chart_png_paths.push(png_path);
        }
    }
    Ok((view_model_path, chart_svg_paths, chart_png_paths))
}

// ---------------------------------------------------------------------------
// 轻量 XML 节点树：保留元素名、属性顺序、文本、CDATA、注释与空标签。
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct XmlElement {
    name: String,
    attrs: Vec<(String, String)>,
    children: Vec<XmlNode>,
    self_closing: bool,
}

#[derive(Debug, Clone)]
enum XmlNode {
    Element(XmlElement),
    Text(String),
    CData(String),
    Comment(String),
    Decl {
        version: String,
        encoding: Option<String>,
        standalone: Option<String>,
    },
    Pi(String),
    DocType(String),
}

impl XmlNode {
    fn as_element(&self) -> Option<&XmlElement> {
        match self {
            Self::Element(element) => Some(element),
            _ => None,
        }
    }

    fn as_element_mut(&mut self) -> Option<&mut XmlElement> {
        match self {
            Self::Element(element) => Some(element),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
struct XmlDocument {
    nodes: Vec<XmlNode>,
}

impl XmlDocument {
    fn new_relationships() -> Self {
        Self {
            nodes: vec![
                default_declaration(),
                XmlNode::Element(XmlElement {
                    name: "Relationships".to_owned(),
                    attrs: vec![("xmlns".to_owned(), RELS_NS.to_owned())],
                    children: Vec::new(),
                    self_closing: false,
                }),
            ],
        }
    }

    fn new_content_types() -> Self {
        Self {
            nodes: vec![
                default_declaration(),
                XmlNode::Element(XmlElement {
                    name: "Types".to_owned(),
                    attrs: vec![("xmlns".to_owned(), CONTENT_TYPES_NS.to_owned())],
                    children: Vec::new(),
                    self_closing: false,
                }),
            ],
        }
    }

    fn root(&self) -> Option<&XmlElement> {
        self.nodes.iter().find_map(XmlNode::as_element)
    }

    fn root_mut(&mut self) -> Option<&mut XmlElement> {
        self.nodes.iter_mut().find_map(XmlNode::as_element_mut)
    }
}

fn default_declaration() -> XmlNode {
    XmlNode::Decl {
        version: "1.0".to_owned(),
        encoding: Some("UTF-8".to_owned()),
        standalone: Some("yes".to_owned()),
    }
}

fn parse_xml(xml: &str) -> std::result::Result<XmlDocument, String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut stack: Vec<XmlElement> = Vec::new();
    let mut nodes: Vec<XmlNode> = Vec::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(start)) => {
                let element = XmlElement {
                    name: name_of(start.name().as_ref())?,
                    attrs: parse_attributes(&start)?,
                    children: Vec::new(),
                    self_closing: false,
                };
                stack.push(element);
            }
            Ok(Event::Empty(start)) => {
                let element = XmlElement {
                    name: name_of(start.name().as_ref())?,
                    attrs: parse_attributes(&start)?,
                    children: Vec::new(),
                    self_closing: true,
                };
                push_xml_node(&mut stack, &mut nodes, XmlNode::Element(element));
            }
            Ok(Event::End(end)) => {
                let name = name_of(end.name().as_ref())?;
                let Some(element) = stack.pop() else {
                    return Err(format!("多余的结束标签：{name}"));
                };
                if element.name != name {
                    return Err(format!(
                        "结束标签不匹配：期望 </{}>，实际 </{}>",
                        element.name, name
                    ));
                }
                push_xml_node(&mut stack, &mut nodes, XmlNode::Element(element));
            }
            Ok(Event::Text(text)) => {
                let value = text
                    .unescape()
                    .map_err(|error| error.to_string())?
                    .into_owned();
                push_xml_node(&mut stack, &mut nodes, XmlNode::Text(value));
            }
            Ok(Event::CData(data)) => {
                let value = String::from_utf8(data.into_inner().into_owned())
                    .map_err(|error| error.to_string())?;
                push_xml_node(&mut stack, &mut nodes, XmlNode::CData(value));
            }
            Ok(Event::Comment(comment)) => {
                let value = String::from_utf8(comment.into_inner().into_owned())
                    .map_err(|error| error.to_string())?;
                push_xml_node(&mut stack, &mut nodes, XmlNode::Comment(value));
            }
            Ok(Event::Decl(decl)) => {
                let version = String::from_utf8(
                    decl.version()
                        .map_err(|error| error.to_string())?
                        .into_owned(),
                )
                .map_err(|error| error.to_string())?;
                let encoding = match decl.encoding() {
                    Some(Ok(value)) => Some(
                        String::from_utf8(value.into_owned()).map_err(|error| error.to_string())?,
                    ),
                    Some(Err(error)) => return Err(error.to_string()),
                    None => None,
                };
                let standalone = match decl.standalone() {
                    Some(Ok(value)) => Some(
                        String::from_utf8(value.into_owned()).map_err(|error| error.to_string())?,
                    ),
                    Some(Err(error)) => return Err(error.to_string()),
                    None => None,
                };
                push_xml_node(
                    &mut stack,
                    &mut nodes,
                    XmlNode::Decl {
                        version,
                        encoding,
                        standalone,
                    },
                );
            }
            Ok(Event::PI(pi)) => {
                let value =
                    String::from_utf8(pi.into_inner().into_owned()).map_err(|e| e.to_string())?;
                push_xml_node(&mut stack, &mut nodes, XmlNode::Pi(value));
            }
            Ok(Event::DocType(doc_type)) => {
                let value = String::from_utf8(doc_type.into_inner().into_owned())
                    .map_err(|error| error.to_string())?;
                push_xml_node(&mut stack, &mut nodes, XmlNode::DocType(value));
            }
            Ok(Event::Eof) => break,
            Err(error) => return Err(error.to_string()),
        }
    }

    if let Some(unclosed) = stack.last() {
        return Err(format!("元素未闭合：{}", unclosed.name));
    }
    if !nodes.iter().any(|node| matches!(node, XmlNode::Element(_))) {
        return Err("XML 缺少根元素".to_owned());
    }
    Ok(XmlDocument { nodes })
}

fn name_of(bytes: &[u8]) -> std::result::Result<String, String> {
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|error| error.to_string())
}

fn parse_attributes(start: &BytesStart<'_>) -> std::result::Result<Vec<(String, String)>, String> {
    let mut attrs = Vec::new();
    for attribute in start.attributes() {
        let attribute = attribute.map_err(|error| error.to_string())?;
        let key = name_of(attribute.key.as_ref())?;
        let value = attribute
            .unescape_value()
            .map_err(|error| error.to_string())?
            .into_owned();
        attrs.push((key, value));
    }
    Ok(attrs)
}

fn push_xml_node(stack: &mut [XmlElement], nodes: &mut Vec<XmlNode>, node: XmlNode) {
    if let Some(parent) = stack.last_mut() {
        parent.children.push(node);
    } else {
        nodes.push(node);
    }
}

fn serialize_xml(document: &XmlDocument) -> Result<Vec<u8>> {
    let mut writer = Writer::new(Vec::with_capacity(4096));
    for node in &document.nodes {
        write_xml_node(&mut writer, node)?;
    }
    Ok(writer.into_inner())
}

fn is_valid_xml_char(ch: char) -> bool {
    matches!(ch, '\t' | '\n' | '\r' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}')
}

/// 剔除 XML 1.0 §2.2 禁止的控制字符与非字符，避免 Word/WPS 报“文件损坏”。
fn strip_invalid_xml_chars(input: &str) -> std::borrow::Cow<'_, str> {
    if input.chars().all(is_valid_xml_char) {
        std::borrow::Cow::Borrowed(input)
    } else {
        std::borrow::Cow::Owned(input.chars().filter(|&ch| is_valid_xml_char(ch)).collect())
    }
}

fn write_xml_node<W: Write>(writer: &mut Writer<W>, node: &XmlNode) -> std::io::Result<()> {
    match node {
        XmlNode::Element(element) => write_xml_element(writer, element),
        XmlNode::Text(text) => {
            let cleaned = strip_invalid_xml_chars(text);
            writer.write_event(Event::Text(BytesText::new(cleaned.as_ref())))
        }
        XmlNode::CData(text) => {
            let cleaned = strip_invalid_xml_chars(text);
            for chunk in BytesCData::escaped(cleaned.as_ref()) {
                writer.write_event(Event::CData(chunk))?;
            }
            Ok(())
        }
        XmlNode::Comment(text) => writer.write_event(Event::Comment(BytesText::from_escaped(text))),
        XmlNode::Decl {
            version,
            encoding,
            standalone,
        } => writer.write_event(Event::Decl(BytesDecl::new(
            version,
            encoding.as_deref(),
            standalone.as_deref(),
        ))),
        XmlNode::Pi(raw) => writer.write_event(Event::PI(BytesPI::new(raw.as_str()))),
        XmlNode::DocType(raw) => writer.write_event(Event::DocType(BytesText::from_escaped(raw))),
    }
}

fn write_xml_element<W: Write>(
    writer: &mut Writer<W>,
    element: &XmlElement,
) -> std::io::Result<()> {
    let mut start = BytesStart::new(element.name.as_str());
    for (key, value) in &element.attrs {
        let cleaned = strip_invalid_xml_chars(value);
        let escaped = escape_attr(cleaned.as_ref());
        start.push_attribute((key.as_str(), escaped.as_ref()));
    }
    if element.self_closing && element.children.is_empty() {
        writer.write_event(Event::Empty(start))
    } else {
        writer.write_event(Event::Start(start))?;
        for child in &element.children {
            write_xml_node(writer, child)?;
        }
        writer.write_event(Event::End(BytesEnd::new(element.name.as_str())))
    }
}

// ---------------------------------------------------------------------------
// 节点树查询与结构化替换。
// ---------------------------------------------------------------------------

fn local_name(name: &str) -> &str {
    name.rsplit_once(':').map_or(name, |(_, local)| local)
}

fn prefix_of(name: &str) -> &str {
    name.split_once(':').map_or("", |(prefix, _)| prefix)
}

fn qualify(prefix: &str, local: &str) -> String {
    if prefix.is_empty() {
        local.to_owned()
    } else {
        format!("{prefix}:{local}")
    }
}

fn is_element(element: &XmlElement, local: &str) -> bool {
    local_name(&element.name) == local
}

fn find_child<'a>(element: &'a XmlElement, local: &str) -> Option<&'a XmlElement> {
    element
        .children
        .iter()
        .filter_map(XmlNode::as_element)
        .find(|child| is_element(child, local))
}

fn find_child_mut<'a>(element: &'a mut XmlElement, local: &str) -> Option<&'a mut XmlElement> {
    element
        .children
        .iter_mut()
        .filter_map(XmlNode::as_element_mut)
        .find(|child| is_element(child, local))
}

fn find_descendant<'a>(element: &'a XmlElement, local: &str) -> Option<&'a XmlElement> {
    for child in element.children.iter().filter_map(XmlNode::as_element) {
        if is_element(child, local) {
            return Some(child);
        }
        if let Some(found) = find_descendant(child, local) {
            return Some(found);
        }
    }
    None
}

fn find_descendant_mut<'a>(element: &'a mut XmlElement, local: &str) -> Option<&'a mut XmlElement> {
    for child in element
        .children
        .iter_mut()
        .filter_map(XmlNode::as_element_mut)
    {
        if is_element(child, local) {
            return Some(child);
        }
        if let Some(found) = find_descendant_mut(child, local) {
            return Some(found);
        }
    }
    None
}

fn collect_descendants_mut<'a>(
    element: &'a mut XmlElement,
    local: &str,
    output: &mut Vec<&'a mut XmlElement>,
) {
    for child in element
        .children
        .iter_mut()
        .filter_map(XmlNode::as_element_mut)
    {
        if is_element(child, local) {
            output.push(child);
        } else {
            collect_descendants_mut(child, local, output);
        }
    }
}

fn get_attr<'a>(element: &'a XmlElement, local: &str) -> Option<&'a str> {
    element
        .attrs
        .iter()
        .find(|(key, _)| local_name(key) == local)
        .map(|(_, value)| value.as_str())
}

fn set_attr(element: &mut XmlElement, local: &str, value: &str, fallback_key: &str) {
    if let Some((_, existing)) = element
        .attrs
        .iter_mut()
        .find(|(key, _)| local_name(key) == local)
    {
        *existing = value.to_owned();
    } else {
        element
            .attrs
            .push((fallback_key.to_owned(), value.to_owned()));
    }
}

fn new_element(
    name: impl Into<String>,
    attrs: Vec<(String, String)>,
    children: Vec<XmlNode>,
    self_closing: bool,
) -> XmlNode {
    XmlNode::Element(XmlElement {
        name: name.into(),
        attrs,
        children,
        self_closing,
    })
}

fn sdt_tag(sdt: &XmlElement) -> Option<String> {
    let props = find_child(sdt, "sdtPr")?;
    let tag = find_child(props, "tag")?;
    get_attr(tag, "val").map(str::to_owned)
}

fn first_run_rpr(element: &XmlElement) -> Option<XmlElement> {
    for child in element.children.iter().filter_map(XmlNode::as_element) {
        if is_element(child, "r")
            && let Some(rpr) = find_child(child, "rPr")
        {
            return Some(rpr.clone());
        }
        if let Some(found) = first_run_rpr(child) {
            return Some(found);
        }
    }
    None
}

fn clean_run(run_name: &str, rpr: Option<XmlElement>, value: &str) -> XmlElement {
    let prefix = prefix_of(run_name).to_owned();
    let mut children = Vec::new();
    if let Some(rpr) = rpr {
        children.push(XmlNode::Element(rpr));
    }
    let normalized = value.replace("\r\n", "\n").replace('\r', "\n");
    for (index, line) in normalized.split('\n').enumerate() {
        if index > 0 {
            children.push(new_element(
                qualify(&prefix, "br"),
                Vec::new(),
                Vec::new(),
                true,
            ));
        }
        children.push(new_element(
            qualify(&prefix, "t"),
            vec![("xml:space".to_owned(), "preserve".to_owned())],
            vec![XmlNode::Text(line.to_owned())],
            false,
        ));
    }
    XmlElement {
        name: run_name.to_owned(),
        attrs: Vec::new(),
        children,
        self_closing: false,
    }
}

fn replace_scalar_sdt(sdt: &mut XmlElement, value: &str) -> bool {
    let Some(content) = find_child_mut(sdt, "sdtContent") else {
        return false;
    };
    let has_paragraph = content
        .children
        .iter()
        .filter_map(XmlNode::as_element)
        .any(|child| is_element(child, "p"));
    if has_paragraph {
        let Some(paragraph) = content
            .children
            .iter()
            .filter_map(XmlNode::as_element)
            .find(|child| is_element(child, "p"))
            .cloned()
        else {
            return false;
        };
        let mut paragraph = paragraph;
        let ppr = find_child(&paragraph, "pPr").cloned();
        let rpr = first_run_rpr(&paragraph);
        let run_name = find_descendant(&paragraph, "r")
            .map(|run| run.name.clone())
            .unwrap_or_else(|| qualify(prefix_of(&paragraph.name), "r"));
        let run = clean_run(&run_name, rpr, value);
        paragraph.children.clear();
        if let Some(ppr) = ppr {
            paragraph.children.push(XmlNode::Element(ppr));
        }
        paragraph.children.push(XmlNode::Element(run));
        paragraph.self_closing = false;
        content.children = vec![XmlNode::Element(paragraph)];
        content.self_closing = false;
        true
    } else {
        let first_run = find_descendant(content, "r");
        let run_name = first_run
            .map(|run| run.name.clone())
            .unwrap_or_else(|| qualify(prefix_of(&content.name), "r"));
        let rpr = first_run.and_then(|run| find_child(run, "rPr")).cloned();
        let run = clean_run(&run_name, rpr, value);
        content.children = vec![XmlNode::Element(run)];
        content.self_closing = false;
        true
    }
}

fn fresh_clone_id(
    remap: &mut BTreeMap<String, String>,
    next_id: &mut u64,
    original: &str,
) -> String {
    if let Some(existing) = remap.get(original) {
        return existing.clone();
    }
    let fresh = next_id.to_string();
    *next_id += 1;
    remap.insert(original.to_owned(), fresh.clone());
    fresh
}

fn reassign_clone_ids(element: &mut XmlElement, next_id: &mut u64) {
    fn walk(element: &mut XmlElement, remap: &mut BTreeMap<String, String>, next_id: &mut u64) {
        for (key, value) in &mut element.attrs {
            if key == "w:id" || (local_name(key) == "id" && prefix_of(key) == "w") {
                *value = fresh_clone_id(remap, next_id, value);
            }
        }
        for node in &mut element.children {
            if let XmlNode::Element(child) = node {
                if is_element(child, "id")
                    && let Some((_, value)) = child
                        .attrs
                        .iter_mut()
                        .find(|(key, _)| local_name(key) == "val")
                {
                    *value = fresh_clone_id(remap, next_id, value);
                }
                walk(child, remap, next_id);
            }
        }
    }
    let mut remap = BTreeMap::new();
    walk(element, &mut remap, next_id);
}

struct RenderContext<'a, 'b> {
    bindings: &'a TemplateBindings<'b>,
    rels: Option<XmlDocument>,
    content_types: Option<XmlDocument>,
    next_rid: u32,
    next_media: u32,
    existing_parts: BTreeSet<String>,
    next_doc_pr_id: u32,
    next_clone_id: u64,
    media: Vec<(String, Vec<u8>)>,
    used_media: BTreeSet<String>,
}

fn process_children(
    children: &mut Vec<XmlNode>,
    context: &mut RenderContext<'_, '_>,
    row: Option<&BTreeMap<String, String>>,
    allow_images: bool,
    changed: &mut bool,
) {
    let mut index = 0;
    while index < children.len() {
        // 对位于表格中的行级动态 SDT（table.*），直接展开为 <w:tbl> 下的原生 <w:tr> 行序列：
        // 既保留单元格内全部 <w:sdt> 控件与 <w:cantSplit/>，又使 Microsoft Word / WPS
        // 在跨页长表（如表 6 证据溯源）上 100% 自动重复 <w:tblHeader/> 表头行。
        let expand_rows = if row.is_none()
            && let XmlNode::Element(element) = &children[index]
            && is_element(element, "sdt")
            && let Some(tag) = sdt_tag(element)
            && let Some(rows) = context.bindings.tables.get(&tag).cloned()
        {
            expand_table_sdt_rows(element, &rows, context)
        } else {
            None
        };
        if let Some(expanded_nodes) = expand_rows {
            let inserted = expanded_nodes.len();
            children.splice(index..=index, expanded_nodes);
            *changed = true;
            index += inserted;
            continue;
        }

        if let XmlNode::Element(element) = &mut children[index] {
            if is_element(element, "sdt") {
                process_sdt(element, context, row, allow_images, changed);
            } else {
                process_children(&mut element.children, context, row, allow_images, changed);
            }
        }
        index += 1;
    }
}

fn process_sdt(
    sdt: &mut XmlElement,
    context: &mut RenderContext<'_, '_>,
    row: Option<&BTreeMap<String, String>>,
    allow_images: bool,
    changed: &mut bool,
) {
    let Some(tag) = sdt_tag(sdt) else {
        recurse_into_sdt_content(sdt, context, row, allow_images, changed);
        return;
    };
    if let Some(row_map) = row {
        let value = row_map.get(&tag).cloned();
        if let Some(value) = value {
            if replace_scalar_sdt(sdt, &value) {
                *changed = true;
            }
        } else {
            recurse_into_sdt_content(sdt, context, row, allow_images, changed);
        }
        return;
    }

    let table_rows = context.bindings.tables.get(&tag).cloned();
    if let Some(rows) = table_rows {
        if replace_table_sdt(sdt, &rows, context) {
            *changed = true;
        }
        return;
    }

    let has_image = context.bindings.images.contains_key(&tag);
    if allow_images && has_image {
        if context.apply_image_sdt(sdt, &tag) {
            *changed = true;
        }
        return;
    }

    let scalar = context.bindings.scalars.get(&tag).cloned();
    if let Some(value) = scalar {
        if replace_scalar_sdt(sdt, &value) {
            *changed = true;
        }
        return;
    }

    recurse_into_sdt_content(sdt, context, row, allow_images, changed);
}

fn recurse_into_sdt_content(
    sdt: &mut XmlElement,
    context: &mut RenderContext<'_, '_>,
    row: Option<&BTreeMap<String, String>>,
    allow_images: bool,
    changed: &mut bool,
) {
    if let Some(content) = find_child_mut(sdt, "sdtContent") {
        process_children(&mut content.children, context, row, allow_images, changed);
    }
}

fn expand_table_sdt_rows(
    sdt: &XmlElement,
    rows: &[BTreeMap<String, String>],
    context: &mut RenderContext<'_, '_>,
) -> Option<Vec<XmlNode>> {
    let content = find_child(sdt, "sdtContent")?;
    let template_row = find_child(content, "tr")?;
    let mut new_rows = Vec::with_capacity(rows.len());
    for row_map in rows {
        let mut cloned = template_row.clone();
        reassign_clone_ids(&mut cloned, &mut context.next_clone_id);
        let mut row_changed = false;
        process_children(
            &mut cloned.children,
            context,
            Some(row_map),
            false,
            &mut row_changed,
        );
        new_rows.push(XmlNode::Element(cloned));
    }
    Some(new_rows)
}

fn replace_table_sdt(
    sdt: &mut XmlElement,
    rows: &[BTreeMap<String, String>],
    context: &mut RenderContext<'_, '_>,
) -> bool {
    let Some(new_rows) = expand_table_sdt_rows(sdt, rows, context) else {
        return false;
    };
    let Some(content) = find_child_mut(sdt, "sdtContent") else {
        return false;
    };
    content.children = new_rows;
    content.self_closing = false;
    true
}

fn measure_max_ids(element: &XmlElement, max_doc_pr: &mut u32, max_w_id: &mut u64) {
    if is_element(element, "docPr")
        && let Some(value) = get_attr(element, "id")
        && let Ok(parsed) = value.parse::<u32>()
    {
        *max_doc_pr = (*max_doc_pr).max(parsed);
    }
    for (key, value) in &element.attrs {
        if (key == "w:id" || (local_name(key) == "id" && prefix_of(key) == "w"))
            && let Ok(parsed) = value.parse::<u64>()
        {
            *max_w_id = (*max_w_id).max(parsed);
        }
    }
    if is_element(element, "id")
        && let Some(value) = get_attr(element, "val")
        && let Ok(parsed) = value.parse::<u64>()
    {
        *max_w_id = (*max_w_id).max(parsed);
    }
    for child in element.children.iter().filter_map(XmlNode::as_element) {
        measure_max_ids(child, max_doc_pr, max_w_id);
    }
}

fn max_relationship_id(document: &XmlDocument) -> u32 {
    fn walk(element: &XmlElement, maximum: &mut u32) {
        if is_element(element, "Relationship")
            && let Some(id) = get_attr(element, "Id")
            && let Some(number) = id.strip_prefix("rId")
            && let Ok(parsed) = number.parse::<u32>()
        {
            *maximum = (*maximum).max(parsed);
        }
        for child in element.children.iter().filter_map(XmlNode::as_element) {
            walk(child, maximum);
        }
    }
    let mut maximum = 0;
    if let Some(root) = document.root() {
        walk(root, &mut maximum);
    }
    maximum
}

fn compute_chart_extent(width: u32, height: u32) -> (i64, i64) {
    if width == 0 || height == 0 {
        return (MAX_CHART_WIDTH_EMU, 3_240_000);
    }
    let width_f = f64::from(width);
    let height_f = f64::from(height);
    let mut cx = MAX_CHART_WIDTH_EMU;
    let mut cy = (MAX_CHART_WIDTH_EMU as f64 * height_f / width_f).round() as i64;
    if cy > MAX_CHART_HEIGHT_EMU {
        cy = MAX_CHART_HEIGHT_EMU;
        cx = (MAX_CHART_HEIGHT_EMU as f64 * width_f / height_f).round() as i64;
        cx = cx.clamp(1, MAX_CHART_WIDTH_EMU);
    }
    (cx.max(1), cy.max(1))
}

fn update_drawing_geometry(content: &mut XmlElement, cx: i64, cy: i64) {
    if let Some(extent) = find_descendant_mut(content, "extent") {
        set_attr(extent, "cx", &cx.to_string(), "cx");
        set_attr(extent, "cy", &cy.to_string(), "cy");
    }
    let mut extents = Vec::new();
    collect_descendants_mut(content, "ext", &mut extents);
    for ext in extents {
        // 仅更新图形变换节点上的 `<a:ext cx cy>`；`<a:extLst>` 里的扩展节点（只有 uri）不能加 cx/cy。
        if get_attr(ext, "cx").is_none() && get_attr(ext, "cy").is_none() {
            continue;
        }
        set_attr(ext, "cx", &cx.to_string(), "cx");
        set_attr(ext, "cy", &cy.to_string(), "cy");
    }
}

fn ensure_png_content_type(content_types: &mut Option<XmlDocument>) {
    if content_types.is_none() {
        *content_types = Some(XmlDocument::new_content_types());
    }
    let Some(document) = content_types else {
        return;
    };
    let Some(root) = document.root_mut() else {
        return;
    };
    let existing = root
        .children
        .iter_mut()
        .filter_map(XmlNode::as_element_mut)
        .find(|child| {
            is_element(child, "Default")
                && get_attr(child, "Extension")
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("png"))
        });
    if let Some(existing) = existing {
        set_attr(existing, "ContentType", "image/png", "ContentType");
    } else {
        root.children.push(new_element(
            "Default",
            vec![
                ("Extension".to_owned(), "png".to_owned()),
                ("ContentType".to_owned(), "image/png".to_owned()),
            ],
            Vec::new(),
            true,
        ));
    }
}

impl RenderContext<'_, '_> {
    fn apply_image_sdt(&mut self, sdt: &mut XmlElement, tag: &str) -> bool {
        let Some(chart) = self.bindings.images.get(tag).copied() else {
            return false;
        };
        let Some(content) = find_child_mut(sdt, "sdtContent") else {
            return false;
        };
        if find_descendant_mut(content, "blip").is_none() {
            return false;
        }

        let mut number = self.next_media;
        let media_path = loop {
            let candidate = format!("word/media/hydro_chart_{number}.png");
            if !self.existing_parts.contains(&candidate) && !self.used_media.contains(&candidate) {
                break candidate;
            }
            number += 1;
        };
        self.next_media = number + 1;
        self.used_media.insert(media_path.clone());
        self.media
            .push((media_path.clone(), chart.png_bytes.clone()));

        let relationship_id = format!("rId{}", self.next_rid);
        self.next_rid += 1;
        if self.rels.is_none() {
            self.rels = Some(XmlDocument::new_relationships());
        }
        if let Some(document) = &mut self.rels
            && let Some(root) = document.root_mut()
        {
            root.children.push(new_element(
                "Relationship",
                vec![
                    ("Id".to_owned(), relationship_id.clone()),
                    ("Type".to_owned(), IMAGE_REL_TYPE.to_owned()),
                    (
                        "Target".to_owned(),
                        format!("media/hydro_chart_{number}.png"),
                    ),
                ],
                Vec::new(),
                true,
            ));
        }
        ensure_png_content_type(&mut self.content_types);

        if let Some(blip) = find_descendant_mut(content, "blip") {
            set_attr(blip, "embed", &relationship_id, "r:embed");
        }
        let (cx, cy) = compute_chart_extent(chart.width, chart.height);
        update_drawing_geometry(content, cx, cy);

        let caption = format!("{} {}", chart.figure_number, chart.caption)
            .trim()
            .to_owned();
        let doc_pr_id = self.next_doc_pr_id;
        self.next_doc_pr_id += 1;
        if let Some(doc_pr) = find_descendant_mut(content, "docPr") {
            set_attr(doc_pr, "id", &doc_pr_id.to_string(), "id");
            set_attr(doc_pr, "name", &format!("hydro_chart_{number}"), "name");
            set_attr(doc_pr, "descr", &caption, "descr");
        }
        if let Some(c_nv_pr) = find_descendant_mut(content, "cNvPr") {
            set_attr(
                c_nv_pr,
                "name",
                &format!("hydro_chart_{number}.png"),
                "name",
            );
        }
        true
    }
}

fn is_fillable_part(name: &str) -> bool {
    if name == DOCUMENT_PART {
        return true;
    }
    let is_header = name
        .strip_prefix("word/header")
        .is_some_and(|rest| rest.ends_with(".xml") && !rest.contains('/'));
    let is_footer = name
        .strip_prefix("word/footer")
        .is_some_and(|rest| rest.ends_with(".xml") && !rest.contains('/'));
    is_header || is_footer
}

fn append_evidence_appendix(
    document: &mut XmlDocument,
    appendix: &crate::report::appendix::EvidenceAppendix,
) -> Result<()> {
    let fragment = crate::report::template::evidence_appendix_xml(appendix);
    let wrapped = format!("<w:appendixRoot>{fragment}</w:appendixRoot>");
    let parsed = parse_xml(&wrapped)
        .map_err(|error| ReportError::InvalidTemplate(format!("共享证据附录 XML 无效：{error}")))?;
    let Some(fragment_root) = parsed.root() else {
        return Ok(());
    };
    let nodes: Vec<XmlNode> = fragment_root.children.clone();
    let Some(root) = document.root_mut() else {
        return Ok(());
    };
    let Some(body) = root
        .children
        .iter_mut()
        .filter_map(XmlNode::as_element_mut)
        .find(|element| element.name == "w:body" || element.name == "body")
    else {
        return Ok(());
    };
    let insert_at = body
        .children
        .iter()
        .position(|node| {
            node.as_element()
                .is_some_and(|element| element.name == "w:sectPr" || element.name == "sectPr")
        })
        .unwrap_or(body.children.len());
    for (offset, node) in nodes.into_iter().enumerate() {
        body.children.insert(insert_at + offset, node);
    }
    Ok(())
}

fn fill_template_docx(
    template_bytes: &[u8],
    bindings: &TemplateBindings<'_>,
    appendix: &crate::report::appendix::EvidenceAppendix,
) -> Result<Vec<u8>> {
    const MAX_ZIP_ENTRIES: usize = 2048;
    const MAX_ZIP_ENTRY_BYTES: u64 = 32 * 1024 * 1024;
    const MAX_ZIP_TOTAL_BYTES: u64 = 128 * 1024 * 1024;

    let mut archive = ZipArchive::new(Cursor::new(template_bytes))
        .map_err(|error| ReportError::InvalidTemplate(format!("母版 ZIP 无效：{error}")))?;
    if archive.len() > MAX_ZIP_ENTRIES {
        return Err(ReportError::InvalidTemplate(format!(
            "母版 ZIP 部件数量超过上限：{}",
            archive.len()
        )));
    }
    let names: Vec<String> = archive.file_names().map(str::to_owned).collect();
    let mut seen = BTreeSet::new();
    for name in &names {
        if !seen.insert(name.clone()) {
            return Err(ReportError::InvalidTemplate(format!(
                "ZIP 部件重复：{name}"
            )));
        }
    }
    for required in [DOCUMENT_PART, CONTENT_TYPES_PART, "_rels/.rels"] {
        if !seen.contains(required) {
            return Err(ReportError::InvalidTemplate(format!(
                "缺少必需部件：{required}"
            )));
        }
    }

    let mut entries: Vec<(String, Vec<u8>)> = Vec::with_capacity(names.len());
    let mut total_uncompressed: u64 = 0;
    for index in 0..archive.len() {
        let entry = archive.by_index(index)?;
        let name = entry.name().to_owned();
        if entry.size() > MAX_ZIP_ENTRY_BYTES {
            return Err(ReportError::InvalidTemplate(format!(
                "母版 ZIP 部件 {name} 声明解压大小超过上限"
            )));
        }
        let mut limited = entry.take(MAX_ZIP_ENTRY_BYTES + 1);
        let mut bytes = Vec::new();
        limited.read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_ZIP_ENTRY_BYTES {
            return Err(ReportError::InvalidTemplate(format!(
                "母版 ZIP 部件 {name} 实际解压大小超过上限"
            )));
        }
        total_uncompressed = total_uncompressed.saturating_add(bytes.len() as u64);
        if total_uncompressed > MAX_ZIP_TOTAL_BYTES {
            return Err(ReportError::InvalidTemplate(
                "母版 ZIP 总解压体积超过上限".to_owned(),
            ));
        }
        entries.push((name, bytes));
    }

    let rels_document = match entries.iter().find(|(name, _)| name == DOCUMENT_RELS_PART) {
        Some((_, bytes)) => {
            let text = std::str::from_utf8(bytes).map_err(|error| {
                ReportError::InvalidTemplate(format!(
                    "{DOCUMENT_RELS_PART} 不是合法 UTF-8：{error}"
                ))
            })?;
            let document = parse_xml(text).map_err(|error| {
                ReportError::InvalidTemplate(format!("{DOCUMENT_RELS_PART} 解析失败：{error}"))
            })?;
            Some(document)
        }
        None => None,
    };
    let content_types_document = match entries.iter().find(|(name, _)| name == CONTENT_TYPES_PART) {
        Some((_, bytes)) => {
            let text = std::str::from_utf8(bytes).map_err(|error| {
                ReportError::InvalidTemplate(format!(
                    "{CONTENT_TYPES_PART} 不是合法 UTF-8：{error}"
                ))
            })?;
            let document = parse_xml(text).map_err(|error| {
                ReportError::InvalidTemplate(format!("{CONTENT_TYPES_PART} 解析失败：{error}"))
            })?;
            Some(document)
        }
        None => None,
    };
    let next_rid = rels_document
        .as_ref()
        .map_or(1, |document| max_relationship_id(document) + 1);

    // 预解析全部可填充 XML 部件，并全包扫描最大 docPr id 与最大 w:id，杜绝跨部件重号。
    let mut parsed_parts: Vec<(String, XmlDocument)> = Vec::new();
    let mut max_doc_pr_id: u32 = 0;
    let mut max_w_id: u64 = 0;
    for (name, bytes) in &entries {
        if !is_fillable_part(name) {
            continue;
        }
        let text = std::str::from_utf8(bytes).map_err(|error| {
            ReportError::InvalidTemplate(format!("{name} 不是合法 UTF-8 XML：{error}"))
        })?;
        let document = parse_xml(text)
            .map_err(|error| ReportError::InvalidTemplate(format!("{name} 解析失败：{error}")))?;
        if let Some(root) = document.root() {
            measure_max_ids(root, &mut max_doc_pr_id, &mut max_w_id);
        }
        parsed_parts.push((name.clone(), document));
    }

    let mut context = RenderContext {
        bindings,
        rels: rels_document,
        content_types: content_types_document,
        next_rid,
        next_media: 1,
        existing_parts: seen.clone(),
        next_doc_pr_id: max_doc_pr_id.saturating_add(1).max(1),
        next_clone_id: max_w_id.saturating_add(1).max(900_000),
        media: Vec::new(),
        used_media: BTreeSet::new(),
    };
    let mut replacements: BTreeMap<String, Vec<u8>> = BTreeMap::new();

    for (name, mut document) in parsed_parts {
        let allow_images = name == DOCUMENT_PART;
        let mut changed = false;
        if let Some(root) = document.root_mut() {
            process_children(
                &mut root.children,
                &mut context,
                None,
                allow_images,
                &mut changed,
            );
        }
        if name == DOCUMENT_PART {
            append_evidence_appendix(&mut document, appendix)?;
            changed = true;
        }
        if changed {
            replacements.insert(name, serialize_xml(&document)?);
        }
    }

    if !context.media.is_empty() {
        if context.rels.is_none() {
            context.rels = Some(XmlDocument::new_relationships());
        }
        if let Some(document) = &context.rels {
            replacements.insert(DOCUMENT_RELS_PART.to_owned(), serialize_xml(document)?);
        }
        ensure_png_content_type(&mut context.content_types);
        if let Some(document) = &context.content_types {
            replacements.insert(CONTENT_TYPES_PART.to_owned(), serialize_xml(document)?);
        }
    }

    let mut source = ZipArchive::new(Cursor::new(template_bytes))?;
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let mut written = BTreeSet::new();
    for index in 0..source.len() {
        let entry = source.by_index(index)?;
        let name = entry.name().to_owned();
        written.insert(name.clone());
        if let Some(new_bytes) = replacements.get(&name) {
            let options = SimpleFileOptions::default().compression_method(entry.compression());
            writer.start_file(name.as_str(), options)?;
            writer.write_all(new_bytes)?;
        } else {
            writer.raw_copy_file(entry)?;
        }
    }
    for (name, new_bytes) in &replacements {
        if written.contains(name) {
            continue;
        }
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        writer.start_file(name.as_str(), options)?;
        writer.write_all(new_bytes)?;
    }
    for (name, bytes) in &context.media {
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        writer.start_file(name.as_str(), options)?;
        writer.write_all(bytes)?;
    }
    let cursor = writer.finish()?;
    Ok(cursor.into_inner())
}

// ---------------------------------------------------------------------------
// 测试夹具（ooxml.rs 与 mod.rs 的侧车测试共用）。
// ---------------------------------------------------------------------------

#[cfg(test)]
pub(crate) fn sample_view_model_for_tests(dual: bool) -> ReportViewModel {
    use hydro_domain::cost::CostCompleteness;
    use hydro_domain::facts::ExtremeSource;
    use hydro_domain::report::{
        AxisView, ChartKind, ChartReferenceLine, ChartSeries, ComparisonMetricRowView,
        ComparisonRuleChangeRowView, CostSummaryView, EvidenceTraceItem, FigureSpec,
        FormattedQuantity, FourAxisSummaryView, ReportMetadata, RuleCheckRowView,
        ScenarioComparisonView, SpecQuantityRowView,
    };
    use hydro_domain::rules::{Discipline, RuleOutcomeStatus, ScenarioType};

    let axis = |axis_key: &str,
                axis_label_zh: &str,
                status_code: &str,
                status_label_zh: &str,
                reasons: &[&str]| AxisView {
        axis_key: axis_key.to_owned(),
        axis_label_zh: axis_label_zh.to_owned(),
        status_code: status_code.to_owned(),
        status_label_zh: status_label_zh.to_owned(),
        reasons: reasons.iter().map(|reason| (*reason).to_owned()).collect(),
    };

    let figures = vec![
        FigureSpec {
            figure_id: PRIMARY_CHART_TAG.to_owned(),
            figure_number: "图 1".to_owned(),
            caption: "主计算图 & 压力 <分布>".to_owned(),
            kind: ChartKind::Bar,
            x_label: "管段".to_owned(),
            y_label: "压力".to_owned(),
            y_unit: "MPa".to_owned(),
            categories: vec!["P1".to_owned(), "P2".to_owned(), "P3".to_owned()],
            series: vec![ChartSeries {
                name: "压力".to_owned(),
                values: vec![0.18, 0.20, 0.16],
            }],
            reference_lines: vec![ChartReferenceLine {
                label: "最小服务水压".to_owned(),
                value: 0.14,
            }],
        },
        FigureSpec {
            figure_id: COMPARISON_CHART_TAG.to_owned(),
            figure_number: "图 2".to_owned(),
            caption: "方案对比图 <双工况>".to_owned(),
            kind: ChartKind::GroupedBar,
            x_label: "管段".to_owned(),
            y_label: "压力".to_owned(),
            y_unit: "MPa".to_owned(),
            categories: vec!["P1".to_owned(), "P2".to_owned()],
            series: vec![
                ChartSeries {
                    name: "基准".to_owned(),
                    values: vec![0.18, 0.17],
                },
                ChartSeries {
                    name: "目标".to_owned(),
                    values: vec![0.20, 0.19],
                },
            ],
            reference_lines: Vec::new(),
        },
    ];

    let rule_checks = if dual {
        vec![
            RuleCheckRowView {
                rule_id: "R-001".to_owned(),
                name: "最小服务水压".to_owned(),
                standard: "GB 55026-2022".to_owned(),
                clause: "7.2.5".to_owned(),
                severity_label_zh: "严重".to_owned(),
                status: RuleOutcomeStatus::Compliant,
                status_label_zh: "合规".to_owned(),
                observed_display: "0.200 MPa".to_owned(),
                threshold_display: ">= 0.140 MPa".to_owned(),
                element_id: Some("J1".to_owned()),
                time_display: "08:00:00".to_owned(),
                source_label_zh: "内部时间步峰值".to_owned(),
                requires_human_review: false,
                review_label_zh: "无需人工复核".to_owned(),
                reason: "满足要求 & 留有裕量 < 0.06 > \"安全\" 'ok'".to_owned(),
            },
            RuleCheckRowView {
                rule_id: "R-002".to_owned(),
                name: "排水充满度".to_owned(),
                standard: "GB 50014-2021".to_owned(),
                clause: "5.2.3".to_owned(),
                severity_label_zh: "中".to_owned(),
                status: RuleOutcomeStatus::Violation,
                status_label_zh: "违规".to_owned(),
                observed_display: "1.050 h/D".to_owned(),
                threshold_display: "<= 1.000 h/D".to_owned(),
                element_id: Some("P7".to_owned()),
                time_display: "N/A".to_owned(),
                source_label_zh: "时间步峰值".to_owned(),
                requires_human_review: true,
                review_label_zh: "需人工复核".to_owned(),
                reason: "第一行：超限 & <告警>\n第二行：需复算 \"管段\" 'P7'".to_owned(),
            },
        ]
    } else {
        vec![RuleCheckRowView {
            rule_id: "R-001".to_owned(),
            name: "最小服务水压".to_owned(),
            standard: "GB 55026-2022".to_owned(),
            clause: "7.2.5".to_owned(),
            severity_label_zh: "严重".to_owned(),
            status: RuleOutcomeStatus::Compliant,
            status_label_zh: "合规".to_owned(),
            observed_display: "0.200 MPa".to_owned(),
            threshold_display: ">= 0.140 MPa".to_owned(),
            element_id: Some("J1".to_owned()),
            time_display: "08:00:00".to_owned(),
            source_label_zh: "内部时间步峰值".to_owned(),
            requires_human_review: false,
            review_label_zh: "无需人工复核".to_owned(),
            reason: "满足要求。".to_owned(),
        }]
    };

    let key_metrics = if dual {
        vec![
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
                scenario_id: "SCN-001".to_owned(),
                run_id: Some("RUN-001".to_owned()),
            },
            FormattedQuantity {
                metric_key: "water.max_velocity_ms".to_owned(),
                label_zh: "管段最大流速".to_owned(),
                raw_value: 1.25,
                raw_unit: "m/s".to_owned(),
                display_value: "1.25".to_owned(),
                display_unit: "m/s".to_owned(),
                decimals: 2,
                element_id: Some("P7".to_owned()),
                time_seconds: None,
                time_display: "N/A".to_owned(),
                source: ExtremeSource::InternalStepPeak,
                source_label_zh: "时间步峰值".to_owned(),
                scenario_id: "SCN-001".to_owned(),
                run_id: Some("RUN-001".to_owned()),
            },
        ]
    } else {
        Vec::new()
    };

    let cost_summary = CostSummaryView {
        price_book_id: "PB-2026".to_owned(),
        price_book_source: "示例参考价 <测试> & A".to_owned(),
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
        disclaimer: "估算免责声明 <仅参考> & 不含税费\n次行".to_owned(),
    };

    let comparison = if dual {
        Some(ScenarioComparisonView {
            base_scenario_id: "SCN-000".to_owned(),
            base_scenario_name: "基准方案 & A".to_owned(),
            target_scenario_id: "SCN-001".to_owned(),
            target_scenario_name: "目标方案 <B>".to_owned(),
            base_cost_display: "30,000.00".to_owned(),
            target_cost_display: "33,000.00".to_owned(),
            delta_cost_display: "+3,000.00".to_owned(),
            cost_completeness_note: "基准完整；目标部分缺价。".to_owned(),
            metric_rows: vec![
                ComparisonMetricRowView {
                    metric_key: "water.min_pressure_pa".to_owned(),
                    label_zh: "最不利节点压力".to_owned(),
                    unit_display: "MPa".to_owned(),
                    base_display: "0.180".to_owned(),
                    target_display: "0.200".to_owned(),
                    delta_display: "+0.020".to_owned(),
                },
                ComparisonMetricRowView {
                    metric_key: "water.max_velocity_ms".to_owned(),
                    label_zh: "管段最大流速".to_owned(),
                    unit_display: "m/s".to_owned(),
                    base_display: "1.10".to_owned(),
                    target_display: "1.25".to_owned(),
                    delta_display: "+0.15".to_owned(),
                },
            ],
            rule_changes: vec![ComparisonRuleChangeRowView {
                rule_id: "R-002".to_owned(),
                standard_clause: "GB 50014-2021 5.2.3".to_owned(),
                base_status_zh: "合规".to_owned(),
                target_status_zh: "违规".to_owned(),
            }],
        })
    } else {
        None
    };

    let evidence_traces = vec![EvidenceTraceItem {
        trace_id: "T-001".to_owned(),
        metric_or_rule: "water.min_pressure_pa".to_owned(),
        display_value: "0.200 MPa".to_owned(),
        raw_value_repr: "200000.0 Pa".to_owned(),
        scenario_id: "SCN-001".to_owned(),
        run_id: Some("RUN-001".to_owned()),
        simulation_key: Some("SIM-001&<x>".to_owned()),
        doc_hash: "blake3:abc123".to_owned(),
        source_basis: "内部时间步峰值".to_owned(),
    }];

    ReportViewModel {
        contract_version: hydro_domain::CONTRACT_VERSION.to_owned(),
        metadata: ReportMetadata {
            report_id: "RPT-2026-001".to_owned(),
            report_title: "给排水管网 <水力> 计算书 & 评价".to_owned(),
            project_id: "PRJ-001".to_owned(),
            project_name: "给排水 A&B <示范> \"一期\" '改'".to_owned(),
            discipline: Discipline::WaterSupply,
            discipline_label: "给水排水".to_owned(),
            scenario_id: "SCN-001".to_owned(),
            scenario_name: "设计工况 <高日高时>".to_owned(),
            scenario_type: ScenarioType::Normal,
            scenario_type_label: "设计工况".to_owned(),
            base_scenario_id: dual.then(|| "SCN-000".to_owned()),
            base_scenario_name: dual.then(|| "基准方案 & A".to_owned()),
            engine_name: "EPANET".to_owned(),
            engine_tag: "2.2 <v>".to_owned(),
            ruleset_id: "GB-RULES".to_owned(),
            ruleset_version: "1.0.0".to_owned(),
            generated_at: "2026-12-21 20:00:00".to_owned(),
            author_note: "自动生成；需人工复核。\n第二行备注 & <xml>".to_owned(),
            doc_hash: "blake3:abc123".to_owned(),
            simulation_key: Some("SIM-001&<x>".to_owned()),
            run_id: Some("RUN-001".to_owned()),
        },
        sections: Vec::new(),
        tables: Vec::new(),
        four_axis: FourAxisSummaryView {
            execution: axis("execution", "执行完整性", "Success", "成功", &["执行完成"]),
            numerical: axis(
                "numerical",
                "数值健康",
                "Warn",
                "警告",
                &["数值偏差 < 1e-3 & 收敛 > 0.01", "已复核"],
            ),
            compliance: axis("compliance", "工程合规", "Compliant", "合规", &[]),
            data: axis(
                "data",
                "数据充分性",
                "Pass",
                "充分",
                &["数据完整 \"OK\" 'Y'"],
            ),
            overall_disclaimer: "本报告结论仅适用于 <测试> & \"演示\" '场景'。".to_owned(),
            has_human_review_items: true,
            numerical_policy_note: "数值异常按 N/A 处理；不插值。".to_owned(),
        },
        key_metrics,
        rule_checks,
        cost_summary,
        comparison,
        figures,
        evidence_traces,
        project_evidence: hydro_domain::report::ProjectEvidenceAppendix::default(),
    }
}

#[cfg(test)]
pub(crate) fn sample_charts_for_tests(view_model: &ReportViewModel) -> Vec<RenderedChart> {
    crate::report::charts::render_all_figures(view_model, 640, 384).expect("测试图表应可真实渲染")
}

#[cfg(test)]
mod tests {
    use super::*;
    use quick_xml::Reader as RawReader;
    use quick_xml::events::Event as RawEvent;

    fn unique_temp_dir(tag: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let directory = std::env::temp_dir().join(format!(
            "hydro-ooxml-{tag}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&directory).expect("临时目录应可创建");
        directory
    }

    fn zip_entry_bytes(docx: &[u8], name: &str) -> Vec<u8> {
        let mut archive = ZipArchive::new(Cursor::new(docx)).expect("docx 应可读取");
        let mut entry = archive
            .by_name(name)
            .unwrap_or_else(|_| panic!("缺少部件 {name}"));
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).expect("部件应可读取");
        bytes
    }

    fn zip_entry_text(docx: &[u8], name: &str) -> String {
        String::from_utf8(zip_entry_bytes(docx, name)).expect("部件应为 UTF-8")
    }

    fn strict_parse_all_xml_parts(docx: &[u8]) -> BTreeSet<String> {
        let mut archive = ZipArchive::new(Cursor::new(docx)).expect("docx 应可读取");
        let mut checked = BTreeSet::new();
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index).expect("条目应可读取");
            let name = entry.name().to_owned();
            if !(name.ends_with(".xml") || name.ends_with(".rels")) {
                continue;
            }
            let mut text = String::new();
            entry.read_to_string(&mut text).expect("XML 部件应为 UTF-8");
            let mut reader = RawReader::from_str(&text);
            loop {
                match reader.read_event() {
                    Ok(RawEvent::Eof) => break,
                    Ok(_) => {}
                    Err(error) => panic!("{name} XML 解析失败：{error}"),
                }
            }
            checked.insert(name);
        }
        checked
    }

    fn element_children(element: &XmlElement) -> impl Iterator<Item = &XmlElement> {
        element.children.iter().filter_map(XmlNode::as_element)
    }

    fn find_sdt<'a>(element: &'a XmlElement, tag: &str) -> Option<&'a XmlElement> {
        if is_element(element, "sdt") && sdt_tag(element).as_deref() == Some(tag) {
            return Some(element);
        }
        for child in element_children(element) {
            if let Some(found) = find_sdt(child, tag) {
                return Some(found);
            }
        }
        None
    }

    fn find_sdt_in_table<'a>(table: &'a XmlElement, tag: &str) -> Option<&'a XmlElement> {
        find_sdt(table, tag)
    }

    fn table_containing_sdt<'a>(element: &'a XmlElement, tag: &str) -> Option<&'a XmlElement> {
        if is_element(element, "tbl") && find_sdt_in_table(element, tag).is_some() {
            return Some(element);
        }
        for child in element_children(element) {
            if let Some(found) = table_containing_sdt(child, tag) {
                return Some(found);
            }
        }
        None
    }

    fn sdt_content_text(sdt: &XmlElement) -> String {
        fn collect(element: &XmlElement, output: &mut String) {
            for node in &element.children {
                match node {
                    XmlNode::Element(child) => {
                        if is_element(child, "t") {
                            for text_node in &child.children {
                                if let XmlNode::Text(text) = text_node {
                                    output.push_str(text);
                                }
                            }
                        } else if is_element(child, "br") {
                            output.push('\n');
                        } else {
                            collect(child, output);
                        }
                    }
                    XmlNode::Text(text) => output.push_str(text),
                    _ => {}
                }
            }
        }
        let mut output = String::new();
        if let Some(content) = find_child(sdt, "sdtContent") {
            collect(content, &mut output);
        }
        output
    }

    fn count_descendants(element: &XmlElement, local: &str) -> usize {
        let mut count = 0;
        for child in element_children(element) {
            if is_element(child, local) {
                count += 1;
            }
            count += count_descendants(child, local);
        }
        count
    }

    fn collect_named<'a>(element: &'a XmlElement, local: &str, output: &mut Vec<&'a XmlElement>) {
        for child in element_children(element) {
            if is_element(child, local) {
                output.push(child);
            }
            collect_named(child, local, output);
        }
    }

    #[test]
    fn fills_default_template_with_full_view_model_and_two_real_charts() {
        let view_model = sample_view_model_for_tests(true);
        let charts = sample_charts_for_tests(&view_model);
        assert_eq!(charts.len(), 2);
        let directory = unique_temp_dir("full");
        let output_path = directory.join("report.docx");
        let charts_dir = directory.join("charts");
        let view_model_path = directory.join("report_view_model.json");
        let options = DocxRenderOptions {
            template_path: None,
            charts_dir: Some(charts_dir.clone()),
            view_model_json_path: Some(view_model_path.clone()),
            png_width: 640,
            png_height: 384,
        };
        let artifact = OoxmlTemplateRenderer
            .render_docx(&view_model, &charts, &options, &output_path)
            .expect("默认母版应渲染成功");
        assert_eq!(OoxmlTemplateRenderer.name(), "rust-ooxml-template");
        assert_eq!(artifact.renderer_name, "rust-ooxml-template");
        assert_eq!(artifact.docx_path, output_path);
        assert_eq!(artifact.view_model_path, Some(view_model_path.clone()));
        assert_eq!(artifact.chart_svg_paths.len(), 2);
        assert_eq!(artifact.chart_png_paths.len(), 2);
        for path in artifact
            .chart_svg_paths
            .iter()
            .chain(artifact.chart_png_paths.iter())
        {
            assert!(path.exists(), "伴生文件应存在：{}", path.display());
        }
        assert!(view_model_path.exists());
        let saved_model: ReportViewModel =
            serde_json::from_str(&fs::read_to_string(&view_model_path).expect("JSON 应可读"))
                .expect("视图模型 JSON 应可回读");
        assert_eq!(saved_model, view_model);

        let docx = fs::read(&output_path).expect("docx 应可读");
        let checked = strict_parse_all_xml_parts(&docx);
        assert!(checked.contains("word/document.xml"));
        assert!(checked.contains("word/header1.xml"));
        assert!(checked.contains("word/footer1.xml"));
        assert!(checked.contains("word/_rels/document.xml.rels"));
        assert!(checked.contains("[Content_Types].xml"));

        let document_xml = zip_entry_text(&docx, "word/document.xml");
        let header_xml = zip_entry_text(&docx, "word/header1.xml");
        let footer_xml = zip_entry_text(&docx, "word/footer1.xml");
        assert!(!document_xml.contains("〔"));
        assert!(!document_xml.contains("〕"));
        assert!(!header_xml.contains("〔"));
        assert!(header_xml.contains("给排水 A&amp;B &lt;示范&gt; &quot;一期&quot; &apos;改&apos;"));
        assert!(footer_xml.contains("PAGE"));
        assert!(footer_xml.contains("NUMPAGES"));
        assert!(footer_xml.contains("fldCharType=\"begin\""));
        assert!(footer_xml.contains("fldCharType=\"end\""));

        let document = parse_xml(&document_xml).expect("渲染后的 document.xml 应合法");
        let root = document.root().expect("应有根元素");

        let expected_scalars = [
            "给排水 A&amp;B &lt;示范&gt; &quot;一期&quot; &apos;改&apos;",
            "给排水管网 &lt;水力&gt; 计算书 &amp; 评价",
            "RPT-2026-001",
            "2026-12-21 20:00:00",
            "PRJ-001",
            "给水排水",
            "设计工况 &lt;高日高时&gt;",
            "SCN-001",
            "设计工况",
            "EPANET",
            "2.2 &lt;v&gt;",
            "GB-RULES",
            "1.0.0",
            "blake3:abc123",
            "RUN-001",
            "SIM-001&amp;&lt;x&gt;",
            "自动生成；需人工复核。",
            "第二行备注 &amp; &lt;xml&gt;",
            "成功 (Success)",
            "警告 (Warn)",
            "合规 (Compliant)",
            "充分 (Pass)",
            "数值偏差 &lt; 1e-3 &amp; 收敛 &gt; 0.01；已复核",
            "本报告结论仅适用于 &lt;测试&gt; &amp; &quot;演示&quot; &apos;场景&apos;。",
            "数值异常按 N/A 处理；不插值。",
            "存在需人工复核条文，请专业工程师逐条签字确认。",
            "PB-2026（示例参考价 &lt;测试&gt; &amp; A）",
            "部分缺价",
            "150.00 m",
            "100.00 m",
            "50.00 m",
            "33,000.00",
            "3.30 万元",
            "估算免责声明 &lt;仅参考&gt; &amp; 不含税费",
            "对比基准“基准方案 &amp; A”与目标“目标方案 &lt;B&gt;”：2 项指标、1 项规则状态变化。",
            "30,000.00",
            "33,000.00",
            "+3,000.00",
            "基准完整；目标部分缺价。",
            "图 1 主计算图 &amp; 压力 &lt;分布&gt;",
            "图 2 方案对比图 &lt;双工况&gt;",
        ];
        for expected in expected_scalars {
            assert!(
                document_xml.contains(expected),
                "document.xml 应包含期望文本：{expected}"
            );
        }
        // 四轴 reasons 的空列表与其余三条状态、原因。
        assert!(document_xml.contains("执行完成"));
        assert!(document_xml.contains("数据完整 &quot;OK&quot; &apos;Y&apos;"));
        for tag in [
            "eval.compliance.reasons",
            "eval.execution.status",
            "eval.numerical.reasons",
        ] {
            assert!(find_sdt(root, tag).is_some(), "应保留 SDT 标签 {tag}");
        }
        let compliance_reasons = find_sdt(root, "eval.compliance.reasons").expect("应存在");
        assert_eq!(sdt_content_text(compliance_reasons), "无");
        let author_note = find_sdt(root, "report.author_note").expect("应存在");
        assert_eq!(
            sdt_content_text(author_note),
            "自动生成；需人工复核。\n第二行备注 & <xml>"
        );

        // 6 张动态表格已展开为 <w:tbl> 原生直接子 <w:tr>（确保 Word/WPS 跨页自动重复表头），
        // 核对表头 tblHeader、数据行数与每行 cantSplit。
        let expected_tables: [(&str, &str, usize); 6] = [
            ("table.key_metrics", "col.source", 2),
            ("table.rule_checks", "col.review", 2),
            ("table.cost_summary", "col.subtotal", 2),
            ("table.comparison_metrics", "col.delta", 2),
            ("table.comparison_rules", "col.target_status", 1),
            ("table.evidence_traces", "col.source_basis", 1),
        ];
        for (tag, cell_marker, expected_rows) in expected_tables {
            assert!(
                find_sdt(root, tag).is_none(),
                "{tag} 外层行 SDT 应已展开以支持跨页重复表头"
            );
            let table = table_containing_sdt(root, cell_marker)
                .unwrap_or_else(|| panic!("应找到包含 {cell_marker} ({tag}) 的表格"));
            let rows: Vec<&XmlElement> = element_children(table)
                .filter(|child| is_element(child, "tr"))
                .collect();
            assert!(!rows.is_empty(), "{tag} 所在表格应有表头行");
            let header_row = rows[0];
            assert!(
                header_row
                    .children
                    .iter()
                    .filter_map(XmlNode::as_element)
                    .any(|child| {
                        is_element(child, "trPr")
                            && child
                                .children
                                .iter()
                                .filter_map(XmlNode::as_element)
                                .any(|prop| is_element(prop, "tblHeader"))
                    }),
                "{tag} 所在表格表头应保留 tblHeader"
            );
            let data_rows = &rows[1..];
            assert_eq!(data_rows.len(), expected_rows, "{tag} 行数不符");
            for cloned in data_rows {
                let has_cant_split = cloned
                    .children
                    .iter()
                    .filter_map(XmlNode::as_element)
                    .filter(|child| is_element(child, "trPr"))
                    .any(|tr_pr| {
                        tr_pr
                            .children
                            .iter()
                            .filter_map(XmlNode::as_element)
                            .any(|prop| is_element(prop, "cantSplit"))
                    });
                assert!(has_cant_split, "{tag} 克隆行应保留 cantSplit");
            }
        }

        // 规则表两行文本、特殊字符与换行。
        let rule_table = table_containing_sdt(root, "col.review").expect("规则表应存在");
        let rule_rows: Vec<&XmlElement> = element_children(rule_table)
            .filter(|child| is_element(child, "tr"))
            .skip(1)
            .collect();
        assert_eq!(rule_rows.len(), 2);
        let reason_cell = find_sdt(rule_rows[1], "col.reason").expect("第二行应有 col.reason");
        assert_eq!(
            sdt_content_text(reason_cell),
            "对象 P7，N/A，时间步峰值。第一行：超限 & <告警>\n第二行：需复算 \"管段\" 'P7'"
        );
        assert_eq!(count_descendants(reason_cell, "br"), 1);
        let status_cell = find_sdt(rule_rows[1], "col.status").expect("应存在状态");
        assert_eq!(sdt_content_text(status_cell), "违规 (Violation)");
        let clause_cell = find_sdt(rule_rows[0], "col.standard_clause").expect("应存在条款");
        assert_eq!(sdt_content_text(clause_cell), "GB 55026-2022 7.2.5");
        let review_cell = find_sdt(rule_rows[1], "col.review").expect("应存在复核");
        assert_eq!(sdt_content_text(review_cell), "需人工复核");

        // 关键指标表首行。
        let metric_table = table_containing_sdt(root, "col.source").expect("指标表应存在");
        let metric_rows: Vec<&XmlElement> = element_children(metric_table)
            .filter(|child| is_element(child, "tr"))
            .skip(1)
            .collect();
        assert_eq!(
            sdt_content_text(find_sdt(metric_rows[0], "col.label").expect("应存在 col.label")),
            "最不利节点压力"
        );
        assert_eq!(
            sdt_content_text(find_sdt(metric_rows[0], "col.source").expect("应存在 col.source")),
            "内部时间步峰值"
        );

        // 证据溯源来源依据包含 scenario_id / run_id / doc_hash 摘要。
        let trace_table = table_containing_sdt(root, "col.source_basis").expect("溯源表应存在");
        let trace_rows: Vec<&XmlElement> = element_children(trace_table)
            .filter(|child| is_element(child, "tr"))
            .skip(1)
            .collect();
        let source_basis =
            sdt_content_text(find_sdt(trace_rows[0], "col.source_basis").expect("应存在来源依据"));
        assert!(source_basis.contains("场景：SCN-001"));
        assert!(source_basis.contains("运行：RUN-001"));
        assert!(source_basis.contains("模型哈希：blake3:abc123"));

        // 两张图片：媒体、rId 关系、blip 引用、Content_Types、docPr 唯一。
        let rels_bytes = zip_entry_bytes(&docx, "word/_rels/document.xml.rels");
        let rels_text = String::from_utf8(rels_bytes.clone()).expect("rels 应为 UTF-8");
        let rels_doc = parse_xml(&rels_text).expect("rels 应合法");
        let rels_root = rels_doc.root().expect("应有根");
        let mut relationships = Vec::new();
        collect_named(rels_root, "Relationship", &mut relationships);
        let mut new_rids = Vec::new();
        for relationship in &relationships {
            if get_attr(relationship, "Type") == Some(IMAGE_REL_TYPE)
                && get_attr(relationship, "Target")
                    .is_some_and(|target| target.starts_with("media/hydro_chart_"))
            {
                new_rids.push((
                    get_attr(relationship, "Id").expect("应有 Id").to_owned(),
                    get_attr(relationship, "Target")
                        .expect("应有 Target")
                        .to_owned(),
                ));
            }
        }
        assert_eq!(new_rids.len(), 2, "应新增两条图表关系");
        assert_eq!(new_rids[0].0, "rId6");
        assert_eq!(new_rids[1].0, "rId7");
        assert_eq!(new_rids[0].1, "media/hydro_chart_1.png");
        assert_eq!(new_rids[1].1, "media/hydro_chart_2.png");
        for (index, chart) in charts.iter().enumerate() {
            let media_name = format!("word/media/hydro_chart_{}.png", index + 1);
            let stored = zip_entry_bytes(&docx, &media_name);
            assert_eq!(stored, chart.png_bytes, "{media_name} 应与渲染 PNG 一致");
            assert!(stored.starts_with(b"\x89PNG\r\n\x1a\n"));
        }
        let content_types_xml = zip_entry_text(&docx, "[Content_Types].xml");
        assert!(content_types_xml.contains("Extension=\"png\""));
        assert!(content_types_xml.contains("ContentType=\"image/png\""));

        let mut blips = Vec::new();
        collect_named(root, "blip", &mut blips);
        assert_eq!(blips.len(), 2);
        let embeds: Vec<&str> = blips
            .iter()
            .map(|blip| get_attr(blip, "embed").expect("blip 应有 r:embed"))
            .collect();
        assert_eq!(embeds, vec!["rId6", "rId7"]);
        let mut doc_prs = Vec::new();
        collect_named(root, "docPr", &mut doc_prs);
        assert_eq!(doc_prs.len(), 2);
        let mut ids = BTreeSet::new();
        for doc_pr in &doc_prs {
            let id = get_attr(doc_pr, "id").expect("docPr 应有 id");
            let parsed: u32 = id.parse().expect("docPr id 应为正整数");
            assert!(parsed > 0);
            assert!(ids.insert(parsed), "docPr id 必须全局唯一");
            assert!(get_attr(doc_pr, "descr").is_some_and(|text| !text.is_empty()));
        }
        let mut extents = Vec::new();
        collect_named(root, "extent", &mut extents);
        assert_eq!(extents.len(), 2);
        for extent in &extents {
            assert_eq!(get_attr(extent, "cx"), Some("5400000"));
            assert_eq!(get_attr(extent, "cy"), Some("3240000"));
        }
        let mut graphic_extents = Vec::new();
        collect_named(root, "ext", &mut graphic_extents);
        assert_eq!(graphic_extents.len(), 2);
        for extent in &graphic_extents {
            assert_eq!(get_attr(extent, "cx"), Some("5400000"));
            assert_eq!(get_attr(extent, "cy"), Some("3240000"));
        }
        // pic:cNvPr 名称应更新为 hydro_chart_N.png。
        let mut c_nv_prs = Vec::new();
        collect_named(root, "cNvPr", &mut c_nv_prs);
        assert_eq!(c_nv_prs.len(), 2);
        for (index, item) in c_nv_prs.iter().enumerate() {
            assert_eq!(
                get_attr(item, "name").expect("cNvPr 应有 name"),
                format!("hydro_chart_{}.png", index + 1)
            );
        }

        // 再次渲染同一输出路径应可原子覆盖且结果仍有效。
        let mut single_model = sample_view_model_for_tests(false);
        single_model.metadata.report_id = "RPT-OVERWRITE".to_owned();
        let single_charts = sample_charts_for_tests(&single_model);
        let second = OoxmlTemplateRenderer
            .render_docx(&single_model, &single_charts, &options, &output_path)
            .expect("覆盖已有 docx 应成功");
        assert_eq!(second.docx_path, output_path);
        let overwritten = zip_entry_text(
            &fs::read(&output_path).expect("docx 应可读"),
            "word/document.xml",
        );
        assert!(overwritten.contains("RPT-OVERWRITE"));
        assert!(!overwritten.contains("RPT-2026-001"));
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn preserves_custom_zip_parts_and_custom_header_style_bytes() {
        let default_bytes = build_default_template_docx_bytes().expect("默认母版应生成");
        let custom_part = "\u{FEFF}<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n<custom:root xmlns:custom=\"urn:hydro:custom\"><!-- keep me --><custom:item id=\"1\">A &amp; B &lt;原样&gt;</custom:item><![CDATA[raw <cdata> & 数据]]></custom:root>\r\n"
            .as_bytes()
            .to_vec();
        let mut custom_styles = zip_entry_text(&default_bytes, "word/styles.xml");
        let marker = "<w:style w:type=\"paragraph\" w:styleId=\"HydroCustomHeaderStyle\"><w:name w:val=\"Hydro Custom Header\"/></w:style>";
        custom_styles = custom_styles.replace("</w:styles>", &format!("{marker}</w:styles>"));
        let custom_header = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<w:hdr xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:p><w:pPr><w:pStyle w:val=\"HydroCustomHeaderStyle\"/></w:pPr><w:r><w:t xml:space=\"preserve\">自定义页眉 RAW &amp; 保留</w:t></w:r></w:p></w:hdr>"
            .as_bytes()
            .to_vec();

        let mut source = ZipArchive::new(Cursor::new(default_bytes.clone())).expect("ZIP 应可读");
        let mut template_bytes = Vec::new();
        {
            let mut writer = ZipWriter::new(Cursor::new(&mut template_bytes));
            for index in 0..source.len() {
                let mut entry = source.by_index(index).expect("条目应可读");
                let name = entry.name().to_owned();
                let mut bytes = Vec::new();
                entry.read_to_end(&mut bytes).expect("条目应可读");
                if name == "word/styles.xml" {
                    bytes = custom_styles.clone().into_bytes();
                }
                let options =
                    SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
                writer.start_file(name.as_str(), options).expect("应可写");
                writer.write_all(&bytes).expect("应可写");
            }
            for (name, bytes) in [
                ("customXml/item1.xml", custom_part.as_slice()),
                ("word/header2.xml", custom_header.as_slice()),
            ] {
                let options =
                    SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
                writer.start_file(name, options).expect("应可写");
                writer.write_all(bytes).expect("应可写");
            }
            writer.finish().expect("ZIP 应完成");
        }

        let directory = unique_temp_dir("custom");
        let template_path = directory.join("custom-template.docx");
        let output_path = directory.join("custom-output.docx");
        fs::write(&template_path, &template_bytes).expect("母版应可写");

        let view_model = sample_view_model_for_tests(true);
        let charts = sample_charts_for_tests(&view_model);
        let options = DocxRenderOptions {
            template_path: Some(template_path),
            charts_dir: None,
            view_model_json_path: None,
            png_width: 640,
            png_height: 384,
        };
        OoxmlTemplateRenderer
            .render_docx(&view_model, &charts, &options, &output_path)
            .expect("自定义母版应渲染成功");
        let rendered = fs::read(&output_path).expect("docx 应可读");
        assert_eq!(
            zip_entry_bytes(&rendered, "customXml/item1.xml"),
            custom_part,
            "自定义 ZIP 部件应逐字节保留"
        );
        assert_eq!(
            zip_entry_bytes(&rendered, "word/styles.xml"),
            custom_styles.as_bytes(),
            "自定义页眉样式所在 styles.xml 应逐字节保留"
        );
        assert_eq!(
            zip_entry_bytes(&rendered, "word/header2.xml"),
            custom_header,
            "无 SDT 命中的自定义 header2.xml 应逐字节保留"
        );
        // 默认母版里未修改的占位 PNG 也应保留。
        assert_eq!(
            zip_entry_bytes(&rendered, "word/media/placeholder_chart.png"),
            zip_entry_bytes(&default_bytes, "word/media/placeholder_chart.png")
        );
        let document_xml = zip_entry_text(&rendered, "word/document.xml");
        assert!(document_xml.contains("RPT-2026-001"));
        assert!(document_xml.contains("hydro_chart_1.png"));
        assert!(document_xml.contains("hydro_chart_2.png"));
        let rels_xml = zip_entry_text(&rendered, "word/_rels/document.xml.rels");
        assert!(rels_xml.contains("media/hydro_chart_1.png"));
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn single_scenario_renders_placeholders_instead_of_empty_tables() {
        let view_model = sample_view_model_for_tests(false);
        assert!(view_model.key_metrics.is_empty());
        let charts = sample_charts_for_tests(&view_model);
        let directory = unique_temp_dir("single");
        let output_path = directory.join("single.docx");
        let options = DocxRenderOptions::default();
        OoxmlTemplateRenderer
            .render_docx(&view_model, &charts, &options, &output_path)
            .expect("单工况应渲染成功");
        let docx = fs::read(&output_path).expect("docx 应可读");
        let _ = strict_parse_all_xml_parts(&docx);
        let document_xml = zip_entry_text(&docx, "word/document.xml");
        assert!(document_xml.contains("本报告为单工况计算书，未指定对比基准工况（不适用）。"));
        assert!(document_xml.contains("不适用（单工况）"));
        assert!(!document_xml.contains("〔"));
        let document = parse_xml(&document_xml).expect("document.xml 应合法");
        let root = document.root().expect("应有根");
        let expected_rows: [(&str, &str, usize); 6] = [
            ("table.key_metrics", "col.source", 1),
            ("table.rule_checks", "col.review", 1),
            ("table.cost_summary", "col.subtotal", 2),
            ("table.comparison_metrics", "col.delta", 1),
            ("table.comparison_rules", "col.target_status", 1),
            ("table.evidence_traces", "col.source_basis", 1),
        ];
        for (tag, cell_marker, expected) in expected_rows {
            let table = table_containing_sdt(root, cell_marker).expect("应存在动态表");
            let rows: Vec<&XmlElement> = element_children(table)
                .filter(|child| is_element(child, "tr"))
                .skip(1)
                .collect();
            assert_eq!(rows.len(), expected, "{tag} 不应为空表");
        }
        let key_metrics = table_containing_sdt(root, "col.source").expect("应存在");
        let row = element_children(key_metrics)
            .filter(|child| is_element(child, "tr"))
            .nth(1)
            .expect("应有占位行");
        assert_eq!(
            sdt_content_text(find_sdt(row, "col.label").expect("应有 col.label")),
            "无关键指标数据"
        );
        assert_eq!(
            sdt_content_text(find_sdt(row, "col.value").expect("应有 col.value")),
            "N/A"
        );
        let comparison_metrics = table_containing_sdt(root, "col.delta").expect("应存在");
        let row = element_children(comparison_metrics)
            .filter(|child| is_element(child, "tr"))
            .nth(1)
            .expect("应有占位行");
        assert_eq!(
            sdt_content_text(find_sdt(row, "col.label").expect("应有 col.label")),
            "不适用（单工况）"
        );
        assert_eq!(
            sdt_content_text(find_sdt(row, "col.base").expect("应有 col.base")),
            "不适用"
        );
        // 无第二张对比图时 caption 使用约定文案（本夹具仍有 2 个 FigureSpec，故只检查图片替换）。
        assert!(!charts.is_empty());
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn captions_fall_back_when_figures_are_missing_or_single() {
        let mut view_model = sample_view_model_for_tests(false);
        view_model.figures.truncate(1);
        view_model.figures[0].figure_id = "figure.other".to_owned();
        view_model.figures[0].figure_number = "图 1".to_owned();
        view_model.figures[0].caption = "唯一图".to_owned();
        let bindings = TemplateBindings::from_view_model(&view_model, &[]);
        assert_eq!(
            bindings
                .scalars
                .get("figure.primary_chart.caption")
                .map(String::as_str),
            Some("图 1 唯一图")
        );
        assert_eq!(
            bindings
                .scalars
                .get("figure.comparison_chart.caption")
                .map(String::as_str),
            Some("图 2 单工况模式无对比图（不适用）")
        );
        let mut empty_model = view_model.clone();
        empty_model.figures.clear();
        let empty_bindings = TemplateBindings::from_view_model(&empty_model, &[]);
        assert_eq!(
            empty_bindings
                .scalars
                .get("figure.primary_chart.caption")
                .map(String::as_str),
            Some("图 1 暂无可绘制计算图")
        );
        assert_eq!(
            empty_bindings
                .scalars
                .get("figure.comparison_chart.caption")
                .map(String::as_str),
            Some("图 2 单工况模式无对比图（不适用）")
        );
    }

    #[test]
    fn rejects_unsafe_paths_for_template_and_companion_outputs() {
        let view_model = sample_view_model_for_tests(false);
        let charts = sample_charts_for_tests(&view_model);
        let directory = unique_temp_dir("unsafe");
        let safe_output = directory.join("out.docx");
        let safe_template_bytes = build_default_template_docx_bytes().expect("母版应生成");
        let safe_template_path = directory.join("template.docx");
        fs::write(&safe_template_path, &safe_template_bytes).expect("母版应可写");

        let traversal = PathBuf::from("../evil.docx");
        let protected = PathBuf::from(format!("safe/{}/file.docx", crate::PROTECTED_PRIVATE_DIR));

        let mut options = DocxRenderOptions {
            template_path: Some(traversal.clone()),
            ..DocxRenderOptions::default()
        };
        assert!(matches!(
            OoxmlTemplateRenderer.render_docx(&view_model, &charts, &options, &safe_output),
            Err(ReportError::InvalidInput(_))
        ));
        options.template_path = Some(protected.clone());
        assert!(matches!(
            OoxmlTemplateRenderer.render_docx(&view_model, &charts, &options, &safe_output),
            Err(ReportError::InvalidInput(_))
        ));

        let mut options = DocxRenderOptions::default();
        assert!(matches!(
            OoxmlTemplateRenderer.render_docx(&view_model, &charts, &options, &traversal),
            Err(ReportError::InvalidInput(_))
        ));
        assert!(matches!(
            OoxmlTemplateRenderer.render_docx(&view_model, &charts, &options, &protected),
            Err(ReportError::InvalidInput(_))
        ));

        options.charts_dir = Some(traversal.clone());
        assert!(matches!(
            OoxmlTemplateRenderer.render_docx(&view_model, &charts, &options, &safe_output),
            Err(ReportError::InvalidInput(_))
        ));
        options.charts_dir = None;
        options.view_model_json_path = Some(protected.clone());
        assert!(matches!(
            OoxmlTemplateRenderer.render_docx(&view_model, &charts, &options, &safe_output),
            Err(ReportError::InvalidInput(_))
        ));

        // 安全路径应正常渲染成功。
        let options = DocxRenderOptions {
            template_path: Some(safe_template_path),
            ..DocxRenderOptions::default()
        };
        assert!(
            OoxmlTemplateRenderer
                .render_docx(&view_model, &charts, &options, &safe_output)
                .is_ok()
        );
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn rejects_zip_without_document_xml_and_accepts_partial_custom_template() {
        let view_model = sample_view_model_for_tests(false);
        let directory = unique_temp_dir("partial");
        let minimal_path = directory.join("minimal.docx");
        let minimal_xml = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body><w:p><w:sdt><w:sdtPr><w:tag w:val=\"report.title\"/></w:sdtPr><w:sdtContent><w:r><w:rPr><w:b/></w:rPr><w:t>〔旧标题〕</w:t></w:r></w:sdtContent></w:sdt></w:p></w:body></w:document>";
        let write_zip = |path: &Path, parts: &[(&str, &[u8])]| {
            let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
            for (name, bytes) in parts {
                let options =
                    SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
                writer.start_file(*name, options).expect("应可写");
                writer.write_all(bytes).expect("应可写");
            }
            let bytes = writer.finish().expect("应完成").into_inner();
            fs::write(path, bytes).expect("应可写文件");
        };
        write_zip(
            &minimal_path,
            &[("custom.txt", b"only custom part".as_slice())],
        );
        let output_path = directory.join("missing-doc.docx");
        let options = DocxRenderOptions {
            template_path: Some(minimal_path.clone()),
            ..DocxRenderOptions::default()
        };
        assert!(matches!(
            OoxmlTemplateRenderer.render_docx(&view_model, &[], &options, &output_path),
            Err(ReportError::InvalidTemplate(_))
        ));

        let missing_ct_path = directory.join("missing-ct.docx");
        write_zip(
            &missing_ct_path,
            &[("word/document.xml", minimal_xml.as_bytes())],
        );
        let missing_ct_opts = DocxRenderOptions {
            template_path: Some(missing_ct_path),
            ..DocxRenderOptions::default()
        };
        assert!(matches!(
            OoxmlTemplateRenderer.render_docx(
                &view_model,
                &[],
                &missing_ct_opts,
                &directory.join("missing-ct-out.docx")
            ),
            Err(ReportError::InvalidTemplate(_))
        ));

        let min_content_types = concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>",
            "<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">",
            "<Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>",
            "<Default Extension=\"xml\" ContentType=\"application/xml\"/>",
            "</Types>"
        );
        let min_root_rels = concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>",
            "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">",
            "<Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/>",
            "</Relationships>"
        );
        let partial_path = directory.join("partial.docx");
        write_zip(
            &partial_path,
            &[
                ("[Content_Types].xml", min_content_types.as_bytes()),
                ("_rels/.rels", min_root_rels.as_bytes()),
                ("word/document.xml", minimal_xml.as_bytes()),
                ("custom.txt", b"only custom part".as_slice()),
            ],
        );
        let options = DocxRenderOptions {
            template_path: Some(partial_path),
            ..DocxRenderOptions::default()
        };
        let output_path = directory.join("partial-out.docx");
        OoxmlTemplateRenderer
            .render_docx(&view_model, &[], &options, &output_path)
            .expect("仅含部分 SDT 标签的自定义母版应渲染成功");
        let rendered = fs::read(&output_path).expect("docx 应可读");
        let document_xml = zip_entry_text(&rendered, "word/document.xml");
        assert!(document_xml.contains("给排水管网 &lt;水力&gt; 计算书 &amp; 评价"));
        assert!(document_xml.contains("<w:b/>"), "原 w:rPr 应保留");
        assert!(!document_xml.contains("〔旧标题〕"));
        assert_eq!(
            zip_entry_bytes(&rendered, "custom.txt"),
            b"only custom part"
        );
        let _ = strict_parse_all_xml_parts(&rendered);
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn rejects_malformed_xml_in_template() {
        let view_model = sample_view_model_for_tests(false);
        let directory = unique_temp_dir("badxml");
        let template_path = directory.join("bad.docx");
        {
            let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
            let options =
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            writer
                .start_file("word/document.xml", options)
                .expect("应可写");
            writer
                .write_all(b"<w:document><w:body></w:document>")
                .expect("应可写");
            let bytes = writer.finish().expect("应完成").into_inner();
            fs::write(&template_path, bytes).expect("应可写");
        }
        let options = DocxRenderOptions {
            template_path: Some(template_path),
            ..DocxRenderOptions::default()
        };
        assert!(matches!(
            OoxmlTemplateRenderer.render_docx(
                &view_model,
                &[],
                &options,
                &directory.join("out.docx")
            ),
            Err(ReportError::InvalidTemplate(_))
        ));
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn strips_invalid_xml_control_chars_in_text_and_attributes() {
        let mut view_model = sample_view_model_for_tests(false);
        view_model.metadata.author_note =
            "含换页符\u{000C}与空字节\u{0000}及非字符\u{FFFF}正常文本".to_owned();
        view_model.figures[0].caption = "图题\u{000B}含非法控制符\u{0007}测试".to_owned();
        let charts = crate::report::charts::render_all_figures(&view_model, 640, 360)
            .expect("图表应渲染成功");
        let directory = unique_temp_dir("ctrlchars");
        let output = directory.join("clean.docx");
        OoxmlTemplateRenderer
            .render_docx(&view_model, &charts, &DocxRenderOptions::default(), &output)
            .expect("应剔除非法 XML 控制字符并成功渲染");
        let bytes = fs::read(&output).expect("应可读回");
        let document = zip_entry_text(&bytes, DOCUMENT_PART);
        assert!(
            document.chars().all(is_valid_xml_char),
            "word/document.xml 不得包含 XML 1.0 非法控制字符"
        );
        assert!(document.contains("含换页符与空字节及非字符正常文本"));
        assert!(document.contains("图题含非法控制符测试"));
        let _ = fs::remove_dir_all(&directory);
    }
}
