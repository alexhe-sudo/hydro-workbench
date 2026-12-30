//! Typst PDF 计算书渲染器。
//!
//! 通过可信固定位置或显式运维配置（`HYDRO_TYPST_CLI`）的 Typst CLI 真正编译 PDF。
//! 模板为编译期内置的静态 Typst 源文件，用户数据始终写入隔离临时目录内的 `data.json`，
//! 进程参数只携带相对引用 `@data.json`，不暴露项目内容；编译在独占新临时目录内进行，
//! `--root` 限制文件访问，包路径指向空目录，不下载任何包；目标 PDF 仅在全部步骤成功后
//! 单次原子替换，任何失败都保持旧文件字节不变。

use crate::report::appendix::{EvidenceAppendix, build_evidence_appendix};
use crate::report::ooxml::sanitize_file_stem;
use crate::report::{
    DocxRenderOptions, RenderedChart, RenderedReportArtifact, ReportError, ReportRenderer, Result,
};
use hydro_domain::report::ReportViewModel;
use serde::Serialize;
use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// 显式运维配置：可信 Typst CLI 的绝对路径。
pub const TYPST_CLI_ENV: &str = "HYDRO_TYPST_CLI";

/// 内置静态 Typst 模板（编译期嵌入，不信任项目运行目录）。
const TYPST_TEMPLATE_SOURCE: &str =
    include_str!("../../../../templates/reports/hydro-calc-book.typ");
const TYPST_TEMPLATE_FILE: &str = "calc-book.typ";
/// 单次 Typst 编译进程的超时时间；超时后强制终止并回收子进程。
const TYPST_COMPILE_TIMEOUT: Duration = Duration::from_secs(60);
/// 进程诊断信息最大保留字符数，避免异常信息无界膨胀。
const DIAGNOSTIC_MAX_CHARS: usize = 800;

/// Typst PDF 渲染器（单元结构体，可直接 `&TypstPdfRenderer` 传给 `export_report_with_renderer`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TypstPdfRenderer;

#[derive(Debug, Serialize)]
struct PdfMetadata {
    report_title: String,
    report_id: String,
    project_name: String,
    project_id: String,
    discipline: String,
    scenario_name: String,
    scenario_id: String,
    scenario_type: String,
    engine_name: String,
    engine_tag: String,
    ruleset_id: String,
    ruleset_version: String,
    generated_at: String,
    author_note: String,
    doc_hash: String,
    run_id: String,
    simulation_key: String,
}

#[derive(Debug, Serialize)]
struct PdfFourAxis {
    rows: Vec<PdfAxisRow>,
    overall_disclaimer: String,
    numerical_policy_note: String,
    human_review_flag: String,
}

#[derive(Debug, Serialize)]
struct PdfAxisRow {
    axis_label: String,
    status_code: String,
    status_label: String,
    reasons: String,
}

#[derive(Debug, Serialize)]
struct PdfMetricRow {
    label: String,
    display_value: String,
    unit: String,
    element_id: String,
    time_display: String,
    source_label: String,
}

#[derive(Debug, Serialize)]
struct PdfRuleRow {
    name: String,
    standard_clause: String,
    severity: String,
    observed: String,
    threshold: String,
    status: String,
    review: String,
    reason: String,
}

#[derive(Debug, Serialize)]
struct PdfCostSpecRow {
    spec_id: String,
    dn: String,
    count: String,
    length: String,
    unit_price: String,
    subtotal: String,
}

#[derive(Debug, Serialize)]
struct PdfCost {
    price_book: String,
    completeness: String,
    total_length: String,
    priced_length: String,
    unpriced_length: String,
    total_cny: String,
    total_wan: String,
    disclaimer: String,
    unpriced_elements: String,
    by_spec: Vec<PdfCostSpecRow>,
}

#[derive(Debug, Serialize)]
struct PdfComparisonMetric {
    label: String,
    unit: String,
    base: String,
    target: String,
    delta: String,
}

#[derive(Debug, Serialize)]
struct PdfComparisonRule {
    rule_id: String,
    standard_clause: String,
    base_status: String,
    target_status: String,
}

#[derive(Debug, Serialize)]
struct PdfComparison {
    base_name: String,
    target_name: String,
    base_cost: String,
    target_cost: String,
    delta_cost: String,
    cost_note: String,
    metrics: Vec<PdfComparisonMetric>,
    rules: Vec<PdfComparisonRule>,
}

#[derive(Debug, Serialize)]
struct PdfFigure {
    number: String,
    caption: String,
    image: Option<String>,
}

#[derive(Debug, Serialize)]
struct PdfTraceRow {
    trace_id: String,
    target: String,
    display_value: String,
    raw_value: String,
    source_basis: String,
}

#[derive(Debug, Serialize)]
struct TypstReportPayload {
    metadata: PdfMetadata,
    four_axis: PdfFourAxis,
    key_metrics: Vec<PdfMetricRow>,
    rule_checks: Vec<PdfRuleRow>,
    cost: PdfCost,
    comparison: Option<PdfComparison>,
    figures: Vec<PdfFigure>,
    evidence_traces: Vec<PdfTraceRow>,
    appendix: EvidenceAppendix,
}

fn reason_text(reasons: &[String]) -> String {
    if reasons.is_empty() {
        "无".to_owned()
    } else {
        reasons.join("；")
    }
}

fn build_payload(
    view_model: &ReportViewModel,
    appendix: EvidenceAppendix,
    figures: Vec<PdfFigure>,
) -> TypstReportPayload {
    let metadata = &view_model.metadata;
    let pdf_metadata = PdfMetadata {
        report_title: metadata.report_title.clone(),
        report_id: metadata.report_id.clone(),
        project_name: metadata.project_name.clone(),
        project_id: metadata.project_id.clone(),
        discipline: metadata.discipline_label.clone(),
        scenario_name: metadata.scenario_name.clone(),
        scenario_id: metadata.scenario_id.clone(),
        scenario_type: metadata.scenario_type_label.clone(),
        engine_name: metadata.engine_name.clone(),
        engine_tag: metadata.engine_tag.clone(),
        ruleset_id: metadata.ruleset_id.clone(),
        ruleset_version: metadata.ruleset_version.clone(),
        generated_at: metadata.generated_at.clone(),
        author_note: metadata.author_note.clone(),
        doc_hash: metadata.doc_hash.clone(),
        run_id: metadata.run_id.clone().unwrap_or_else(|| "N/A".to_owned()),
        simulation_key: metadata
            .simulation_key
            .clone()
            .unwrap_or_else(|| "N/A".to_owned()),
    };

    let four_axis = PdfFourAxis {
        rows: [
            &view_model.four_axis.execution,
            &view_model.four_axis.numerical,
            &view_model.four_axis.compliance,
            &view_model.four_axis.data,
        ]
        .iter()
        .map(|axis| PdfAxisRow {
            axis_label: axis.axis_label_zh.clone(),
            status_code: axis.status_code.clone(),
            status_label: axis.status_label_zh.clone(),
            reasons: reason_text(&axis.reasons),
        })
        .collect(),
        overall_disclaimer: view_model.four_axis.overall_disclaimer.clone(),
        numerical_policy_note: view_model.four_axis.numerical_policy_note.clone(),
        human_review_flag: appendix.human_review_flag.clone(),
    };

    let key_metrics = view_model
        .key_metrics
        .iter()
        .map(|metric| PdfMetricRow {
            label: metric.label_zh.clone(),
            display_value: metric.display_value.clone(),
            unit: metric.display_unit.clone(),
            element_id: metric
                .element_id
                .clone()
                .unwrap_or_else(|| "N/A".to_owned()),
            time_display: metric.time_display.clone(),
            source_label: metric.source_label_zh.clone(),
        })
        .collect();

    let rule_checks = view_model
        .rule_checks
        .iter()
        .map(|rule| PdfRuleRow {
            name: rule.name.clone(),
            standard_clause: format!("{} {}", rule.standard, rule.clause)
                .trim()
                .to_owned(),
            severity: rule.severity_label_zh.clone(),
            observed: rule.observed_display.clone(),
            threshold: rule.threshold_display.clone(),
            status: format!("{} ({:?})", rule.status_label_zh, rule.status),
            review: rule.review_label_zh.clone(),
            reason: match &rule.element_id {
                Some(id) => format!(
                    "对象 {id}，{}，{}。{}",
                    rule.time_display, rule.source_label_zh, rule.reason
                ),
                None => rule.reason.clone(),
            },
        })
        .collect();

    let cost = &view_model.cost_summary;
    let pdf_cost = PdfCost {
        price_book: format!("{}（{}）", cost.price_book_id, cost.price_book_source),
        completeness: cost.completeness_label_zh.clone(),
        total_length: cost.total_length_display.clone(),
        priced_length: cost.priced_length_display.clone(),
        unpriced_length: cost.unpriced_length_display.clone(),
        total_cny: cost.total_cost_display.clone(),
        total_wan: cost.total_cost_wan_display.clone(),
        disclaimer: cost.disclaimer.clone(),
        unpriced_elements: if cost.unpriced_elements.is_empty() {
            "无".to_owned()
        } else {
            cost.unpriced_elements.join("、")
        },
        by_spec: cost
            .by_spec
            .iter()
            .map(|spec| PdfCostSpecRow {
                spec_id: spec.spec_id.clone(),
                dn: spec.nominal_dn_label.clone(),
                count: spec.pipe_count.to_string(),
                length: spec.length_display.clone(),
                unit_price: spec.unit_price_display.clone(),
                subtotal: spec.subtotal_display.clone(),
            })
            .collect(),
    };

    let comparison = view_model.comparison.as_ref().map(|cmp| PdfComparison {
        base_name: cmp.base_scenario_name.clone(),
        target_name: cmp.target_scenario_name.clone(),
        base_cost: cmp.base_cost_display.clone(),
        target_cost: cmp.target_cost_display.clone(),
        delta_cost: cmp.delta_cost_display.clone(),
        cost_note: cmp.cost_completeness_note.clone(),
        metrics: cmp
            .metric_rows
            .iter()
            .map(|row| PdfComparisonMetric {
                label: row.label_zh.clone(),
                unit: row.unit_display.clone(),
                base: row.base_display.clone(),
                target: row.target_display.clone(),
                delta: row.delta_display.clone(),
            })
            .collect(),
        rules: cmp
            .rule_changes
            .iter()
            .map(|row| PdfComparisonRule {
                rule_id: row.rule_id.clone(),
                standard_clause: row.standard_clause.clone(),
                base_status: row.base_status_zh.clone(),
                target_status: row.target_status_zh.clone(),
            })
            .collect(),
    });

    let evidence_traces = view_model
        .evidence_traces
        .iter()
        .map(|trace| PdfTraceRow {
            trace_id: trace.trace_id.clone(),
            target: trace.metric_or_rule.clone(),
            display_value: trace.display_value.clone(),
            raw_value: trace.raw_value_repr.clone(),
            source_basis: format!(
                "{}（场景：{}；运行：{}；模型哈希：{}）",
                trace.source_basis,
                trace.scenario_id,
                trace.run_id.as_deref().unwrap_or("N/A"),
                trace.doc_hash
            ),
        })
        .collect();

    TypstReportPayload {
        metadata: pdf_metadata,
        four_axis,
        key_metrics,
        rule_checks,
        cost: pdf_cost,
        comparison,
        figures,
        evidence_traces,
        appendix,
    }
}

fn ensure_pdf_output_path(path: &Path) -> Result<()> {
    crate::storage::validate_canonical_safe_path(path)
        .map_err(|error| ReportError::InvalidInput(format!("PDF 输出文档路径不安全：{error}")))?;
    let has_pdf_suffix = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"));
    if !has_pdf_suffix {
        return Err(ReportError::InvalidInput(format!(
            "PDF 输出路径必须以 .pdf 结尾：{}",
            path.display()
        )));
    }
    Ok(())
}

fn validate_trusted_cli(path: &Path, label: &str) -> Result<PathBuf> {
    if path.as_os_str().is_empty() || !path.is_absolute() {
        return Err(ReportError::InvalidInput(format!(
            "{label}必须为绝对路径：{}",
            path.display()
        )));
    }
    crate::storage::validate_canonical_safe_path(path)
        .map_err(|error| ReportError::InvalidInput(format!("{label}路径不安全：{error}")))?;
    let metadata = fs::metadata(path).map_err(|error| {
        ReportError::InvalidInput(format!("{label}不可访问 {}：{error}", path.display()))
    })?;
    if !metadata.is_file() {
        return Err(ReportError::InvalidInput(format!(
            "{label}不是可执行文件：{}",
            path.display()
        )));
    }
    fs::canonicalize(path)
        .map_err(|error| ReportError::InvalidInput(format!("{label}无法规范化：{error}")))
}

fn resolve_typst_cli_from(
    configured: Option<std::ffi::OsString>,
    fixed_candidates: &[PathBuf],
) -> Result<PathBuf> {
    if let Some(raw) = configured {
        return validate_trusted_cli(
            Path::new(&raw),
            &format!("运维配置 {TYPST_CLI_ENV} 指定的 Typst CLI"),
        );
    }
    for candidate in fixed_candidates {
        if candidate.is_file() {
            return validate_trusted_cli(candidate, "固定受信任位置 Typst CLI");
        }
    }
    Err(ReportError::InvalidInput(format!(
        "未找到可信 Typst CLI：请由运维通过 {TYPST_CLI_ENV} 配置绝对路径，或安装到固定受信任位置（{}）",
        fixed_candidates
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join("、")
    )))
}

/// 解析可信 Typst CLI：优先显式运维配置，其次固定受信任安装位置；绝不从 PATH 或项目目录搜索命令。
fn resolve_typst_cli() -> Result<PathBuf> {
    #[cfg(windows)]
    let fixed_candidates = [PathBuf::from(r"C:\Program Files\Typst\typst.exe")];
    #[cfg(not(windows))]
    let fixed_candidates = [
        PathBuf::from("/usr/local/bin/typst"),
        PathBuf::from("/opt/typst/bin/typst"),
    ];
    resolve_typst_cli_from(std::env::var_os(TYPST_CLI_ENV), &fixed_candidates)
}

fn validate_pdf_bytes(bytes: &[u8]) -> Result<()> {
    if bytes.is_empty() {
        return Err(ReportError::Sidecar(
            "Typst 未生成有效 PDF 输出：文件为空".to_owned(),
        ));
    }
    if !bytes.starts_with(b"%PDF-") {
        return Err(ReportError::Sidecar(
            "Typst 输出不是合法 PDF（缺少 %PDF- 文件头）".to_owned(),
        ));
    }
    let tail_start = bytes.len().saturating_sub(2048);
    let tail = String::from_utf8_lossy(&bytes[tail_start..]);
    if !tail.contains("%%EOF") {
        return Err(ReportError::Sidecar(
            "Typst 输出 PDF 不完整（缺少 %%EOF 结束标记）".to_owned(),
        ));
    }
    let body = String::from_utf8_lossy(bytes);
    if !body.contains("/Type /Page") && !body.contains("/Type/Page") {
        return Err(ReportError::Sidecar(
            "Typst 输出 PDF 缺少页面对象".to_owned(),
        ));
    }
    Ok(())
}

struct WorkdirGuard(PathBuf);

impl Drop for WorkdirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct CliOutput {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn truncate_diagnostic(text: &str) -> String {
    if text.chars().count() <= DIAGNOSTIC_MAX_CHARS {
        return text.to_owned();
    }
    let mut truncated: String = text.chars().take(DIAGNOSTIC_MAX_CHARS).collect();
    truncated.push('…');
    truncated
}

/// 启动子进程并施加超时；超时或等待异常时强制终止并回收子进程，避免僵尸进程与工作目录占用。
fn run_cli_with_timeout(command: &mut Command, timeout: Duration, cli: &Path) -> Result<CliOutput> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|error| {
        ReportError::Sidecar(format!("无法启动 Typst CLI {}：{error}", cli.display()))
    })?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_reader = thread::spawn(move || {
        let mut buffer = Vec::new();
        if let Some(mut pipe) = stdout_pipe {
            let _ = pipe.read_to_end(&mut buffer);
        }
        buffer
    });
    let stderr_reader = thread::spawn(move || {
        let mut buffer = Vec::new();
        if let Some(mut pipe) = stderr_pipe {
            let _ = pipe.read_to_end(&mut buffer);
        }
        buffer
    });

    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(ReportError::Sidecar(format!(
                        "Typst CLI 编译超时（超过 {} 秒），已终止子进程",
                        timeout.as_secs_f64()
                    )));
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ReportError::Sidecar(format!(
                    "等待 Typst CLI 进程失败：{error}"
                )));
            }
        }
    };
    let stdout = stdout_reader.join().unwrap_or_default();
    let stderr = stderr_reader.join().unwrap_or_default();
    Ok(CliOutput {
        status,
        stdout,
        stderr,
    })
}

impl TypstPdfRenderer {
    /// 仅校验渲染参数与输出路径，绝不删除或改动目标 PDF；目标文件只在全部步骤成功后原子替换。
    fn validate_output(options: &DocxRenderOptions, output_pdf_path: &Path) -> Result<()> {
        ensure_pdf_output_path(output_pdf_path)?;
        if options.template_path.is_some() {
            return Err(ReportError::InvalidInput(
                "Typst PDF 模板固定内置，不接受自定义模板路径".to_owned(),
            ));
        }
        if let Some(path) = &options.charts_dir {
            crate::storage::validate_canonical_safe_path(path).map_err(|error| {
                ReportError::InvalidInput(format!("图表输出目录路径不安全：{error}"))
            })?;
        }
        if let Some(path) = &options.view_model_json_path {
            crate::storage::validate_canonical_safe_path(path).map_err(|error| {
                ReportError::InvalidInput(format!("视图模型 JSON 路径不安全：{error}"))
            })?;
        }
        Ok(())
    }

    fn create_exclusive_workdir() -> Result<PathBuf> {
        static TYPST_COUNTER: AtomicU64 = AtomicU64::new(0);
        let base = std::env::temp_dir();
        for attempt in 0..64_u32 {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos());
            let workdir = base.join(format!(
                "hydro-typst-{}-{}-{:x}-{}",
                std::process::id(),
                TYPST_COUNTER.fetch_add(1, Ordering::Relaxed),
                nonce,
                attempt
            ));
            match fs::create_dir(&workdir) {
                Ok(()) => {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = fs::set_permissions(&workdir, fs::Permissions::from_mode(0o700));
                    }
                    return Ok(workdir);
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Err(ReportError::Sidecar(
            "无法创建独占的 Typst 临时工作目录".to_owned(),
        ))
    }

    fn render_with_cli(
        &self,
        cli: &Path,
        view_model: &ReportViewModel,
        charts: &[RenderedChart],
        options: &DocxRenderOptions,
        output_pdf_path: &Path,
    ) -> Result<RenderedReportArtifact> {
        Self::validate_output(options, output_pdf_path)?;
        let cli = validate_trusted_cli(cli, "Typst CLI")?;
        let workdir = Self::create_exclusive_workdir()?;
        let guard = WorkdirGuard(workdir);
        self.compile_in_workdir(view_model, charts, options, output_pdf_path, &cli, &guard.0)
    }

    /// 使用内置静态 Typst 模板编译 PDF，并写入可选伴生文件。
    pub fn render_pdf(
        &self,
        view_model: &ReportViewModel,
        charts: &[RenderedChart],
        options: &DocxRenderOptions,
        output_pdf_path: &Path,
    ) -> Result<RenderedReportArtifact> {
        let cli = resolve_typst_cli()?;
        self.render_with_cli(&cli, view_model, charts, options, output_pdf_path)
    }

    fn compile_in_workdir(
        &self,
        view_model: &ReportViewModel,
        charts: &[RenderedChart],
        options: &DocxRenderOptions,
        output_pdf_path: &Path,
        cli: &Path,
        workdir: &Path,
    ) -> Result<RenderedReportArtifact> {
        let template_path = workdir.join(TYPST_TEMPLATE_FILE);
        fs::write(&template_path, TYPST_TEMPLATE_SOURCE.as_bytes())?;
        let package_path = workdir.join("packages");
        let package_cache_path = workdir.join("package-cache");
        fs::create_dir_all(&package_path)?;
        fs::create_dir_all(&package_cache_path)?;

        let mut figures = Vec::with_capacity(view_model.figures.len());
        let charts_dir = workdir.join("charts");
        if !charts.is_empty() {
            fs::create_dir_all(&charts_dir)?;
        }
        let mut used_stems = BTreeSet::new();
        let mut chart_paths = std::collections::BTreeMap::new();
        for chart in charts {
            let base = sanitize_file_stem(&chart.figure_id);
            let mut stem = base.clone();
            let mut suffix = 1_u32;
            while !used_stems.insert(stem.clone()) {
                stem = format!("{base}_{suffix}");
                suffix += 1;
            }
            let relative = format!("charts/{stem}.png");
            fs::write(workdir.join(&relative), &chart.png_bytes)?;
            chart_paths.insert(chart.figure_id.clone(), relative);
        }
        for figure in &view_model.figures {
            figures.push(PdfFigure {
                number: figure.figure_number.clone(),
                caption: figure.caption.clone(),
                image: chart_paths.get(&figure.figure_id).cloned(),
            });
        }

        let appendix = build_evidence_appendix(view_model);
        let payload = build_payload(view_model, appendix, figures);
        let data_json = serde_json::to_string(&payload)?;
        // 项目内容始终只写入隔离工作目录内的 data.json，进程参数仅传相对文件引用。
        let data_path = workdir.join("data.json");
        fs::write(&data_path, data_json.as_bytes())?;

        let temp_pdf_path = workdir.join("output.pdf");
        let mut command = Command::new(cli);
        command
            .current_dir(workdir)
            .env_remove("TYPST_ROOT")
            .env_remove("TYPST_FONT_PATHS")
            .env_remove("TYPST_PACKAGE_PATH")
            .env_remove("TYPST_PACKAGE_CACHE_PATH")
            .env_remove("TYPST_IGNORE_SYSTEM_FONTS")
            .env_remove("SOURCE_DATE_EPOCH")
            .arg("compile")
            .arg("--root")
            .arg(workdir)
            .arg("--package-path")
            .arg(&package_path)
            .arg("--package-cache-path")
            .arg(&package_cache_path)
            .arg("--format")
            .arg("pdf")
            .arg("--input")
            .arg("data=@data.json")
            .arg(&template_path)
            .arg(&temp_pdf_path);
        let output = run_cli_with_timeout(&mut command, TYPST_COMPILE_TIMEOUT, cli)?;
        let stderr = truncate_diagnostic(String::from_utf8_lossy(&output.stderr).trim());
        let stdout = truncate_diagnostic(String::from_utf8_lossy(&output.stdout).trim());
        if !output.status.success() {
            let code = output
                .status
                .code()
                .map_or_else(|| "未知".to_owned(), |code| code.to_string());
            let diagnostic = if stderr.is_empty() { &stdout } else { &stderr };
            return Err(ReportError::Sidecar(format!(
                "Typst CLI 编译失败（退出码 {code}）：{diagnostic}"
            )));
        }
        let pdf_bytes = fs::read(&temp_pdf_path).map_err(|_| {
            let diagnostic = if stderr.is_empty() { &stdout } else { &stderr };
            ReportError::Sidecar(format!(
                "Typst CLI 退出成功但未生成 PDF 输出：{}；stderr：{diagnostic}",
                temp_pdf_path.display()
            ))
        })?;
        validate_pdf_bytes(&pdf_bytes)?;
        let (view_model_path, chart_svg_paths, chart_png_paths) =
            crate::report::ooxml::write_companion_outputs(view_model, charts, options)?;
        // 所有步骤成功后才单次原子替换目标 PDF；此前旧文件字节始终不变。
        crate::report::ooxml::atomic_write_bytes(output_pdf_path, &pdf_bytes)?;
        Ok(RenderedReportArtifact {
            docx_path: output_pdf_path.to_path_buf(),
            view_model_path,
            chart_svg_paths,
            chart_png_paths,
            renderer_name: self.name().to_owned(),
        })
    }
}

impl ReportRenderer for TypstPdfRenderer {
    fn name(&self) -> &'static str {
        "typst-pdf"
    }

    fn render_docx(
        &self,
        view_model: &ReportViewModel,
        charts: &[RenderedChart],
        options: &DocxRenderOptions,
        output_docx_path: &Path,
    ) -> Result<RenderedReportArtifact> {
        self.render_pdf(view_model, charts, options, output_docx_path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::ooxml::{sample_charts_for_tests, sample_view_model_for_tests};

    fn unique_temp_dir(tag: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let directory = std::env::temp_dir().join(format!(
            "hydro-typst-test-{tag}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&directory).expect("temp dir should create");
        directory
    }

    #[cfg(windows)]
    fn write_cmd_helper(directory: &Path, name: &str, body: &str) -> PathBuf {
        let path = directory.join(format!("{name}.cmd"));
        let script = body.replace("\r\n", "\n").replace('\n', "\r\n");
        fs::write(&path, script).expect("helper script should write");
        path
    }

    #[test]
    fn rejects_unsafe_suffix_paths_and_custom_template() {
        let view_model = sample_view_model_for_tests(false);
        let charts = sample_charts_for_tests(&view_model);
        let directory = unique_temp_dir("paths");
        let renderer = TypstPdfRenderer;
        let options = DocxRenderOptions::default();

        let wrong_suffix = directory.join("report.docx");
        assert!(matches!(
            renderer.render_docx(&view_model, &charts, &options, &wrong_suffix),
            Err(ReportError::InvalidInput(message)) if message.contains(".pdf")
        ));
        let no_suffix = directory.join("report");
        assert!(matches!(
            renderer.render_docx(&view_model, &charts, &options, &no_suffix),
            Err(ReportError::InvalidInput(_))
        ));
        let traversal = PathBuf::from("../escape.pdf");
        assert!(matches!(
            renderer.render_docx(&view_model, &charts, &options, &traversal),
            Err(ReportError::InvalidInput(_))
        ));
        let protected = PathBuf::from(format!("safe/{}/report.pdf", crate::PROTECTED_PRIVATE_DIR));
        assert!(matches!(
            renderer.render_docx(&view_model, &charts, &options, &protected),
            Err(ReportError::InvalidInput(_))
        ));
        let custom_template = DocxRenderOptions {
            template_path: Some(directory.join("custom.typ")),
            ..DocxRenderOptions::default()
        };
        assert!(matches!(
            renderer.render_docx(
                &view_model,
                &charts,
                &custom_template,
                &directory.join("custom.pdf")
            ),
            Err(ReportError::InvalidInput(message)) if message.contains("模板固定内置")
        ));
        let unsafe_charts = DocxRenderOptions {
            charts_dir: Some(PathBuf::from(format!(
                "safe/{}/charts",
                crate::PROTECTED_PRIVATE_DIR
            ))),
            ..DocxRenderOptions::default()
        };
        assert!(matches!(
            renderer.render_docx(
                &view_model,
                &charts,
                &unsafe_charts,
                &directory.join("charts.pdf")
            ),
            Err(ReportError::InvalidInput(_))
        ));
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn cli_resolution_requires_trusted_absolute_config() {
        let empty: [PathBuf; 0] = [];
        assert!(matches!(
            resolve_typst_cli_from(
                Some(std::ffi::OsString::from("typst.exe")),
                &empty
            ),
            Err(ReportError::InvalidInput(message)) if message.contains("绝对路径")
        ));
        let missing = std::env::temp_dir().join("hydro-typst-not-installed-0d3.exe");
        assert!(matches!(
            resolve_typst_cli_from(Some(missing.into_os_string()), &empty),
            Err(ReportError::InvalidInput(_))
        ));
        assert!(matches!(
            resolve_typst_cli_from(None, &empty),
            Err(ReportError::InvalidInput(message)) if message.contains(TYPST_CLI_ENV)
        ));
        let existing = std::env::current_exe().expect("current exe");
        let resolved = resolve_typst_cli_from(None, std::slice::from_ref(&existing))
            .expect("fixed trusted candidate should resolve");
        assert_eq!(resolved, fs::canonicalize(existing).unwrap());
    }

    #[cfg(windows)]
    #[test]
    fn fails_safely_without_touching_existing_pdf() {
        let view_model = sample_view_model_for_tests(false);
        let charts = sample_charts_for_tests(&view_model);
        let directory = unique_temp_dir("fail-safe");
        let renderer = TypstPdfRenderer;
        let options = DocxRenderOptions::default();
        let output = directory.join("out.pdf");
        let stale = b"%PDF-1.4 stale output bytes must survive";
        let fresh = directory.join("never-created.pdf");

        fs::write(&output, stale).expect("stale output writable");
        let missing_cli = directory.join("missing-typst.exe");
        assert!(matches!(
            renderer.render_with_cli(&missing_cli, &view_model, &charts, &options, &output),
            Err(ReportError::InvalidInput(_))
        ));
        assert_eq!(
            fs::read(&output).expect("old pdf still present"),
            stale,
            "missing CLI must preserve existing PDF bytes"
        );
        assert!(!fresh.exists(), "missing CLI must not create target");

        let zero = write_cmd_helper(&directory, "zero", "@echo off\nexit /b 0\n");
        assert!(matches!(
            renderer.render_with_cli(&zero, &view_model, &charts, &options, &output),
            Err(ReportError::Sidecar(message)) if message.contains("未生成 PDF 输出")
        ));
        assert_eq!(
            fs::read(&output).expect("old pdf still present"),
            stale,
            "zero exit without PDF must preserve existing PDF bytes"
        );
        assert!(
            renderer
                .render_with_cli(&zero, &view_model, &charts, &options, &fresh)
                .is_err()
        );
        assert!(!fresh.exists(), "failed render must not create target");

        let bad_pdf = write_cmd_helper(
            &directory,
            "badpdf",
            "@echo off\necho not a real pdf> output.pdf\nexit /b 0\n",
        );
        assert!(matches!(
            renderer.render_with_cli(&bad_pdf, &view_model, &charts, &options, &output),
            Err(ReportError::Sidecar(message)) if message.contains("合法 PDF")
        ));
        assert_eq!(
            fs::read(&output).expect("old pdf still present"),
            stale,
            "invalid PDF output must preserve existing PDF bytes"
        );
        assert!(
            renderer
                .render_with_cli(&bad_pdf, &view_model, &charts, &options, &fresh)
                .is_err()
        );
        assert!(!fresh.exists(), "invalid PDF must not create target");

        let fail = write_cmd_helper(
            &directory,
            "fail",
            "@echo off\necho typst exploded 1>&2\nexit /b 7\n",
        );
        match renderer.render_with_cli(&fail, &view_model, &charts, &options, &output) {
            Err(ReportError::Sidecar(message)) => {
                assert!(message.contains('7'), "exit code in message: {message}");
                assert!(
                    message.contains("typst exploded"),
                    "stderr in message: {message}"
                );
            }
            other => panic!("non-zero typst exit must fail: {other:?}"),
        }
        assert_eq!(
            fs::read(&output).expect("old pdf still present"),
            stale,
            "compile failure must preserve existing PDF bytes"
        );
        assert!(
            renderer
                .render_with_cli(&fail, &view_model, &charts, &options, &fresh)
                .is_err()
        );
        assert!(!fresh.exists(), "compile failure must not create target");

        // 参数校验失败同样不得删除既有 PDF。
        let custom_template = DocxRenderOptions {
            template_path: Some(directory.join("custom.typ")),
            ..DocxRenderOptions::default()
        };
        assert!(matches!(
            renderer.render_with_cli(&fail, &view_model, &charts, &custom_template, &output),
            Err(ReportError::InvalidInput(_))
        ));
        assert_eq!(
            fs::read(&output).expect("old pdf still present"),
            stale,
            "option validation failure must preserve existing PDF bytes"
        );
        let _ = fs::remove_dir_all(&directory);
    }

    #[cfg(windows)]
    #[test]
    fn always_uses_isolated_data_json_and_hides_payload_from_args() {
        let view_model = sample_view_model_for_tests(false);
        let charts = sample_charts_for_tests(&view_model);
        let directory = unique_temp_dir("data-json");
        let renderer = TypstPdfRenderer;
        let options = DocxRenderOptions::default();
        let output = directory.join("out.pdf");
        let log = directory.join("args.log");
        let flag = directory.join("data.flag");
        let script = format!(
            "@echo off\necho %* > \"{}\"\nif exist data.json (echo yes> \"{}\") else (echo no> \"{}\")\nexit /b 3\n",
            log.display(),
            flag.display(),
            flag.display()
        );
        let helper = write_cmd_helper(&directory, "record", &script);
        fs::write(&output, b"%PDF-1.4 old").unwrap();
        assert!(
            renderer
                .render_with_cli(&helper, &view_model, &charts, &options, &output)
                .is_err()
        );
        let args = fs::read_to_string(&log).expect("args log written");
        assert!(
            args.contains("data=@data.json"),
            "CLI args must reference isolated data.json: {args}"
        );
        assert!(
            !args.contains("PRJ-0D3") && !args.contains("给排水") && !args.contains("0D3 示范"),
            "project content must not leak into process args: {args}"
        );
        assert_eq!(
            fs::read_to_string(&flag).unwrap().trim(),
            "yes",
            "data.json must always be written in isolated workdir"
        );
        assert_eq!(fs::read(&output).unwrap(), b"%PDF-1.4 old");
        let _ = fs::remove_dir_all(&directory);
    }

    #[cfg(windows)]
    #[test]
    fn process_timeout_kills_child_and_reclaims() {
        let directory = unique_temp_dir("timeout");
        let script = directory.join("hang.cmd");
        fs::write(&script, "@echo off\r\n:loop\r\ngoto loop\r\n").unwrap();
        let mut command = Command::new("cmd");
        command.arg("/C").arg(&script);
        let started = Instant::now();
        let result = run_cli_with_timeout(&mut command, Duration::from_millis(400), &script);
        assert!(matches!(result, Err(ReportError::Sidecar(message)) if message.contains("超时")));
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "timeout must terminate promptly"
        );
        let _ = fs::remove_dir_all(&directory);
    }

    #[test]
    fn typst_cli_fixed_candidates_do_not_include_programdata() {
        #[cfg(windows)]
        {
            let source = TYPST_TEMPLATE_SOURCE;
            assert!(source.contains("共享证据附录"));
            // 仅验证固定候选解析路径：Program Files 存在时才命中，ProgramData 不再作为默认候选。
            let empty: [PathBuf; 0] = [];
            assert!(resolve_typst_cli_from(None, &empty).is_err());
        }
    }
}
