//! 工程计算书报告导出：高清图表、Word 母版与后续 OOXML 渲染抽象。

pub mod appendix;
pub mod builder;
pub mod charts;
pub mod ooxml;
pub mod template;
pub mod typst;

use serde::Serialize;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

/// 报告生成链路的统一错误类型。
#[derive(Debug)]
pub enum ReportError {
    Io(std::io::Error),
    Zip(zip::result::ZipError),
    Xml(quick_xml::Error),
    Json(serde_json::Error),
    InvalidTemplate(String),
    InvalidInput(String),
    Sidecar(String),
}

impl fmt::Display for ReportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "报告 I/O 错误：{error}"),
            Self::Zip(error) => write!(f, "报告 ZIP 容器错误：{error}"),
            Self::Xml(error) => write!(f, "报告 XML 错误：{error}"),
            Self::Json(error) => write!(f, "报告 JSON 错误：{error}"),
            Self::InvalidTemplate(message) => write!(f, "Word 母版无效：{message}"),
            Self::InvalidInput(message) => write!(f, "报告输入无效：{message}"),
            Self::Sidecar(message) => write!(f, "伴生文件处理失败：{message}"),
        }
    }
}

impl std::error::Error for ReportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Zip(error) => Some(error),
            Self::Xml(error) => Some(error),
            Self::Json(error) => Some(error),
            Self::InvalidTemplate(_) | Self::InvalidInput(_) | Self::Sidecar(_) => None,
        }
    }
}

impl From<std::io::Error> for ReportError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<zip::result::ZipError> for ReportError {
    fn from(error: zip::result::ZipError) -> Self {
        Self::Zip(error)
    }
}

impl From<quick_xml::Error> for ReportError {
    fn from(error: quick_xml::Error) -> Self {
        Self::Xml(error)
    }
}

impl From<serde_json::Error> for ReportError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

/// 报告生成函数使用的统一结果别名。
pub type Result<T> = std::result::Result<T, ReportError>;

/// Word 计算书渲染选项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocxRenderOptions {
    /// 自定义母版路径；`None` 时使用仓库内或内置默认母版。
    pub template_path: Option<PathBuf>,
    /// 可选：同步保存每张图的 `.svg` 与 `.png`。
    pub charts_dir: Option<PathBuf>,
    /// 可选：同步保存 `report_view_model.json`。
    pub view_model_json_path: Option<PathBuf>,
    /// PNG 画布宽度（默认 1600，按 300 DPI 输出）。
    pub png_width: u32,
    /// PNG 画布高度（默认 960，按 300 DPI 输出）。
    pub png_height: u32,
}

impl Default for DocxRenderOptions {
    fn default() -> Self {
        Self {
            template_path: None,
            charts_dir: None,
            view_model_json_path: None,
            png_width: 1600,
            png_height: 960,
        }
    }
}

/// 单张已渲染的工程图表：矢量 SVG 与高清 PNG 同步产出。
#[derive(Debug, Clone, PartialEq)]
pub struct RenderedChart {
    pub figure_id: String,
    pub figure_number: String,
    pub caption: String,
    pub svg: String,
    pub png_bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Word 报告落盘后的产物索引。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedReportArtifact {
    pub docx_path: PathBuf,
    pub view_model_path: Option<PathBuf>,
    pub chart_svg_paths: Vec<PathBuf>,
    pub chart_png_paths: Vec<PathBuf>,
    pub renderer_name: String,
}

/// 可替换的 Word 计算书渲染器抽象。
pub trait ReportRenderer {
    fn name(&self) -> &'static str;
    fn render_docx(
        &self,
        view_model: &hydro_domain::report::ReportViewModel,
        charts: &[RenderedChart],
        options: &DocxRenderOptions,
        output_docx_path: &Path,
    ) -> Result<RenderedReportArtifact>;
}

/// 预留的 `.NET Open XML SDK` 侧车渲染器接口。
///
/// 宿主把视图模型、母版与图表整理为 `sidecar-manifest.json` 协议载荷后启动
/// 外部可执行程序，由侧车完成 `.docx` 渲染；宿主负责路径校验、退出码与产物校验。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidecarReportRenderer {
    pub executable: PathBuf,
    pub extra_args: Vec<String>,
}

/// 侧车协议中的单张图表明细。
#[derive(Debug, Serialize)]
struct SidecarChartEntry {
    figure_id: String,
    figure_number: String,
    caption: String,
    png_path: String,
    width: u32,
    height: u32,
}

/// 侧车协议载荷 `sidecar-manifest.json`。
#[derive(Debug, Serialize)]
struct SidecarManifest {
    view_model_path: String,
    template_path: String,
    output_docx_path: String,
    charts: Vec<SidecarChartEntry>,
}

fn ensure_safe_sidecar_path(path: &Path, label: &str) -> Result<()> {
    crate::storage::validate_canonical_safe_path(path)
        .map_err(|error| ReportError::InvalidInput(format!("{label}路径不安全：{error}")))
}

impl SidecarReportRenderer {
    fn render_in_temp_dir(
        &self,
        view_model: &hydro_domain::report::ReportViewModel,
        charts: &[RenderedChart],
        options: &DocxRenderOptions,
        output_docx_path: &Path,
        temp_dir: &Path,
    ) -> Result<RenderedReportArtifact> {
        let view_model_path = temp_dir.join("report_view_model.json");
        let view_model_json = serde_json::to_string_pretty(view_model)?;
        fs::write(&view_model_path, view_model_json.as_bytes())?;

        let template_path = match &options.template_path {
            Some(path) => path.clone(),
            None => {
                let default_template_path = temp_dir.join("template.docx");
                fs::write(
                    &default_template_path,
                    template::build_default_template_docx_bytes()?,
                )?;
                default_template_path
            }
        };

        let charts_dir = temp_dir.join("charts");
        fs::create_dir_all(&charts_dir)?;
        let mut chart_entries = Vec::with_capacity(charts.len());
        let mut used_stems = std::collections::BTreeSet::new();
        for chart in charts {
            let base = ooxml::sanitize_file_stem(&chart.figure_id);
            let mut stem = base.clone();
            let mut suffix = 1_u32;
            while !used_stems.insert(stem.clone()) {
                stem = format!("{base}_{suffix}");
                suffix += 1;
            }
            let png_path = charts_dir.join(format!("{stem}.png"));
            fs::write(&png_path, &chart.png_bytes)?;
            chart_entries.push(SidecarChartEntry {
                figure_id: chart.figure_id.clone(),
                figure_number: chart.figure_number.clone(),
                caption: chart.caption.clone(),
                png_path: png_path.to_string_lossy().into_owned(),
                width: chart.width,
                height: chart.height,
            });
        }

        let manifest = SidecarManifest {
            view_model_path: view_model_path.to_string_lossy().into_owned(),
            template_path: template_path.to_string_lossy().into_owned(),
            output_docx_path: output_docx_path.to_string_lossy().into_owned(),
            charts: chart_entries,
        };
        let manifest_path = temp_dir.join("sidecar-manifest.json");
        fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest)?.as_bytes(),
        )?;

        if let Some(parent) = output_docx_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        // 清理旧产物，确保随后校验的“已生成有效 .docx”确实来自本次侧车执行。
        match fs::remove_file(output_docx_path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }

        let output = Command::new(&self.executable)
            .arg("--manifest")
            .arg(&manifest_path)
            .args(&self.extra_args)
            .output()
            .map_err(|error| {
                ReportError::Sidecar(format!(
                    "无法启动侧车程序 {}：{error}",
                    self.executable.display()
                ))
            })?;
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if !output.status.success() {
            let code = output
                .status
                .code()
                .map_or_else(|| "未知".to_owned(), |code| code.to_string());
            let diagnostic = if stderr.is_empty() { &stdout } else { &stderr };
            return Err(ReportError::Sidecar(format!(
                "侧车程序退出失败（退出码 {code}）：{diagnostic}"
            )));
        }
        let docx_bytes = fs::read(output_docx_path).map_err(|_| {
            let diagnostic = if stderr.is_empty() { &stdout } else { &stderr };
            ReportError::Sidecar(format!(
                "侧车程序未生成有效 .docx 输出：{}；stderr：{diagnostic}",
                output_docx_path.display()
            ))
        })?;
        if docx_bytes.is_empty() {
            let _ = fs::remove_file(output_docx_path);
            return Err(ReportError::Sidecar(format!(
                "侧车程序未生成有效 .docx 输出：{}",
                output_docx_path.display()
            )));
        }
        // 校验侧车输出是合法 ZIP/OOXML 包（必须含 word/document.xml），非法则清理并报错。
        let valid_zip = zip::ZipArchive::new(std::io::Cursor::new(&docx_bytes))
            .ok()
            .is_some_and(|mut archive| archive.by_name("word/document.xml").is_ok());
        if !valid_zip {
            let _ = fs::remove_file(output_docx_path);
            return Err(ReportError::Sidecar(
                "侧车程序输出不是合法 ZIP/OOXML 容器或缺少 word/document.xml".to_owned(),
            ));
        }

        let (companion_view_model_path, chart_svg_paths, chart_png_paths) =
            ooxml::write_companion_outputs(view_model, charts, options)?;
        Ok(RenderedReportArtifact {
            docx_path: output_docx_path.to_path_buf(),
            view_model_path: companion_view_model_path,
            chart_svg_paths,
            chart_png_paths,
            renderer_name: self.name().to_owned(),
        })
    }
}

impl ReportRenderer for SidecarReportRenderer {
    fn name(&self) -> &'static str {
        "external-sidecar-ooxml"
    }

    fn render_docx(
        &self,
        view_model: &hydro_domain::report::ReportViewModel,
        charts: &[RenderedChart],
        options: &DocxRenderOptions,
        output_docx_path: &Path,
    ) -> Result<RenderedReportArtifact> {
        ensure_safe_sidecar_path(&self.executable, "侧车可执行文件")?;
        ensure_safe_sidecar_path(output_docx_path, "输出文档")?;
        if let Some(path) = &options.template_path {
            ensure_safe_sidecar_path(path, "Word 母版")?;
        }
        if let Some(path) = &options.charts_dir {
            ensure_safe_sidecar_path(path, "图表输出目录")?;
        }
        if let Some(path) = &options.view_model_json_path {
            ensure_safe_sidecar_path(path, "视图模型 JSON")?;
        }

        static SIDECAR_COUNTER: AtomicU64 = AtomicU64::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let temp_dir = std::env::temp_dir().join(format!(
            "hydro-sidecar-{}-{}-{:x}",
            std::process::id(),
            SIDECAR_COUNTER.fetch_add(1, Ordering::Relaxed),
            nonce
        ));
        fs::create_dir(&temp_dir)?;
        let result =
            self.render_in_temp_dir(view_model, charts, options, output_docx_path, &temp_dir);
        let _ = fs::remove_dir_all(&temp_dir);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::ooxml::{sample_charts_for_tests, sample_view_model_for_tests};
    use hydro_domain::report::ReportViewModel;

    fn unique_temp_dir(tag: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let directory = std::env::temp_dir().join(format!(
            "hydro-report-{tag}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&directory).expect("临时目录应可创建");
        directory
    }

    #[test]
    fn sidecar_rejects_unsafe_paths_and_reports_spawn_failure() {
        let view_model = sample_view_model_for_tests(false);
        let charts = sample_charts_for_tests(&view_model);
        let directory = unique_temp_dir("sidecar-unsafe");
        let safe_output = directory.join("out.docx");
        let safe_executable = directory.join("missing-sidecar.exe");
        let traversal = PathBuf::from("../evil.docx");
        let protected = PathBuf::from(format!("safe/{}/file.docx", crate::PROTECTED_PRIVATE_DIR));

        let mut renderer = SidecarReportRenderer {
            executable: traversal.clone(),
            extra_args: Vec::new(),
        };
        let options = DocxRenderOptions::default();
        assert!(matches!(
            renderer.render_docx(&view_model, &charts, &options, &safe_output),
            Err(ReportError::InvalidInput(_))
        ));
        renderer.executable = protected.clone();
        assert!(matches!(
            renderer.render_docx(&view_model, &charts, &options, &safe_output),
            Err(ReportError::InvalidInput(_))
        ));

        renderer.executable = safe_executable.clone();
        assert!(matches!(
            renderer.render_docx(&view_model, &charts, &options, &traversal),
            Err(ReportError::InvalidInput(_))
        ));
        assert!(matches!(
            renderer.render_docx(&view_model, &charts, &options, &protected),
            Err(ReportError::InvalidInput(_))
        ));

        let unsafe_template = DocxRenderOptions {
            template_path: Some(traversal.clone()),
            ..DocxRenderOptions::default()
        };
        assert!(matches!(
            renderer.render_docx(&view_model, &charts, &unsafe_template, &safe_output),
            Err(ReportError::InvalidInput(_))
        ));
        let unsafe_charts = DocxRenderOptions {
            charts_dir: Some(protected.clone()),
            ..DocxRenderOptions::default()
        };
        assert!(matches!(
            renderer.render_docx(&view_model, &charts, &unsafe_charts, &safe_output),
            Err(ReportError::InvalidInput(_))
        ));
        let unsafe_json = DocxRenderOptions {
            view_model_json_path: Some(traversal),
            ..DocxRenderOptions::default()
        };
        assert!(matches!(
            renderer.render_docx(&view_model, &charts, &unsafe_json, &safe_output),
            Err(ReportError::InvalidInput(_))
        ));

        let options = DocxRenderOptions::default();
        match renderer.render_docx(&view_model, &charts, &options, &safe_output) {
            Err(ReportError::Sidecar(message)) => {
                assert!(message.contains("无法启动侧车程序"), "{message}");
            }
            other => panic!("缺少可执行文件应返回 Sidecar 错误：{other:?}"),
        }
        let _ = fs::remove_dir_all(&directory);
    }

    #[cfg(windows)]
    fn write_cmd_helper(directory: &Path, name: &str, body: &str) -> PathBuf {
        let path = directory.join(format!("{name}.cmd"));
        let script = body.replace("\r\n", "\n").replace('\n', "\r\n");
        fs::write(&path, script).expect("辅助脚本应可写");
        path
    }

    #[cfg(windows)]
    #[test]
    fn sidecar_protocol_payload_and_success_contract() {
        let view_model = sample_view_model_for_tests(true);
        let charts = sample_charts_for_tests(&view_model);
        let directory = unique_temp_dir("sidecar-ok");
        let helper = write_cmd_helper(
            &directory,
            "sidecar-ok",
            r#"@echo off
copy /Y "%~2" "%~dp0captured-manifest.json" >nul
powershell -NoProfile -ExecutionPolicy Bypass -Command "$m = Get-Content -Raw -LiteralPath '%~2' | ConvertFrom-Json; $p = '%~dp0payload'; New-Item -ItemType Directory -Path $p -Force | Out-Null; Copy-Item -LiteralPath $m.view_model_path -Destination (Join-Path $p 'report_view_model.json') -Force; Copy-Item -LiteralPath $m.template_path -Destination (Join-Path $p 'template.docx') -Force; for ($i = 0; $i -lt $m.charts.Count; $i++) { Copy-Item -LiteralPath $m.charts[$i].png_path -Destination (Join-Path $p ('chart_' + $i + '.png')) -Force }; Copy-Item -LiteralPath $m.template_path -Destination $m.output_docx_path -Force"
exit /b %errorlevel%
"#,
        );
        let renderer = SidecarReportRenderer {
            executable: helper,
            extra_args: vec!["--extra-sidecar-arg".to_owned()],
        };
        let output_path = directory.join("rendered.docx");
        let view_model_json = directory.join("saved-view-model.json");
        let charts_dir = directory.join("companion-charts");
        let options = DocxRenderOptions {
            template_path: None,
            charts_dir: Some(charts_dir.clone()),
            view_model_json_path: Some(view_model_json.clone()),
            png_width: 640,
            png_height: 384,
        };
        let artifact = renderer
            .render_docx(&view_model, &charts, &options, &output_path)
            .expect("可控侧车应渲染成功");
        assert_eq!(renderer.name(), "external-sidecar-ooxml");
        assert_eq!(artifact.renderer_name, "external-sidecar-ooxml");
        assert_eq!(artifact.docx_path, output_path);
        assert_eq!(artifact.view_model_path, Some(view_model_json.clone()));
        assert!(view_model_json.is_file());
        assert_eq!(artifact.chart_svg_paths.len(), charts.len());
        assert_eq!(artifact.chart_png_paths.len(), charts.len());
        let output_bytes = fs::read(&output_path).expect("侧车输出应可读");
        assert!(!output_bytes.is_empty());
        let default_template = template::build_default_template_docx_bytes().expect("母版应生成");
        assert_eq!(
            output_bytes, default_template,
            "侧车复制的是宿主提供的默认母版"
        );

        let manifest_path = directory.join("captured-manifest.json");
        let manifest_text = fs::read_to_string(&manifest_path).expect("应捕获 manifest");
        let manifest: serde_json::Value =
            serde_json::from_str(&manifest_text).expect("manifest 应为合法 JSON");
        assert!(
            manifest["view_model_path"]
                .as_str()
                .is_some_and(|path| path.ends_with("report_view_model.json"))
        );
        assert!(
            manifest["template_path"]
                .as_str()
                .is_some_and(|path| path.ends_with("template.docx"))
        );
        // 侧车在运行期间把临时载荷复制到持久目录，宿主渲染结束即清理临时目录。
        let payload_dir = directory.join("payload");
        let payload_vm_path = payload_dir.join("report_view_model.json");
        let manifest_vm: ReportViewModel = serde_json::from_str(
            &fs::read_to_string(&payload_vm_path).expect("侧车应捕获载荷视图模型"),
        )
        .expect("载荷视图模型应可解析");
        assert_eq!(manifest_vm, view_model);
        let payload_template_path = payload_dir.join("template.docx");
        assert_eq!(
            fs::read(&payload_template_path).expect("侧车应捕获载荷母版"),
            default_template
        );
        assert_eq!(
            manifest["output_docx_path"].as_str(),
            Some(output_path.to_string_lossy().as_ref())
        );
        let manifest_charts = manifest["charts"].as_array().expect("charts 应为数组");
        assert_eq!(manifest_charts.len(), charts.len());
        for (index, chart) in charts.iter().enumerate() {
            let entry = &manifest_charts[index];
            assert_eq!(entry["figure_id"].as_str(), Some(chart.figure_id.as_str()));
            assert_eq!(
                entry["figure_number"].as_str(),
                Some(chart.figure_number.as_str())
            );
            assert_eq!(entry["caption"].as_str(), Some(chart.caption.as_str()));
            assert_eq!(entry["width"].as_u64(), Some(u64::from(chart.width)));
            assert_eq!(entry["height"].as_u64(), Some(u64::from(chart.height)));
            let manifest_png_path = entry["png_path"].as_str().expect("应含 png_path");
            assert!(manifest_png_path.ends_with(".png"), "{manifest_png_path}");
            let png_path = payload_dir.join(format!("chart_{index}.png"));
            assert_eq!(
                fs::read(&png_path).expect("侧车应捕获载荷 PNG"),
                chart.png_bytes
            );
        }
        assert!(
            manifest["charts"]
                .as_array()
                .expect("charts 应为数组")
                .iter()
                .all(|entry| entry["png_path"]
                    .as_str()
                    .is_some_and(|path| path.contains("charts")))
        );
        let _ = fs::remove_dir_all(&directory);
    }

    #[cfg(windows)]
    #[test]
    fn sidecar_surfaces_exit_code_and_stderr_diagnostics() {
        let view_model = sample_view_model_for_tests(false);
        let charts = sample_charts_for_tests(&view_model);
        let directory = unique_temp_dir("sidecar-fail");
        let helper = write_cmd_helper(
            &directory,
            "sidecar-fail",
            "@echo off\necho sidecar exploded 1>&2\nexit /b 7\n",
        );
        let renderer = SidecarReportRenderer {
            executable: helper,
            extra_args: Vec::new(),
        };
        let output_path = directory.join("failed.docx");
        match renderer.render_docx(
            &view_model,
            &charts,
            &DocxRenderOptions::default(),
            &output_path,
        ) {
            Err(ReportError::Sidecar(message)) => {
                assert!(message.contains('7'), "应包含退出码：{message}");
                assert!(
                    message.contains("sidecar exploded"),
                    "应包含 stderr：{message}"
                );
            }
            other => panic!("侧车非零退出应返回 Sidecar 错误：{other:?}"),
        }
        assert!(!output_path.exists());
        let _ = fs::remove_dir_all(&directory);
    }

    #[cfg(windows)]
    #[test]
    fn sidecar_rejects_zero_exit_without_nonempty_docx() {
        let view_model = sample_view_model_for_tests(false);
        let charts = sample_charts_for_tests(&view_model);
        let directory = unique_temp_dir("sidecar-empty");
        let helper = write_cmd_helper(&directory, "sidecar-empty", "@echo off\nexit /b 0\n");
        let renderer = SidecarReportRenderer {
            executable: helper,
            extra_args: Vec::new(),
        };
        let output_path = directory.join("empty.docx");
        // 预置一个陈旧的同名产物，侧车本次未写出任何内容时不得误判成功。
        fs::write(&output_path, b"stale docx from previous run").expect("陈旧产物应可写");
        match renderer.render_docx(
            &view_model,
            &charts,
            &DocxRenderOptions::default(),
            &output_path,
        ) {
            Err(ReportError::Sidecar(message)) => {
                assert!(message.contains("未生成有效 .docx 输出"), "{message}");
            }
            other => panic!("侧车退出 0 但无产物应返回 Sidecar 错误：{other:?}"),
        }
        assert!(
            !output_path.exists(),
            "陈旧产物应已被清理，不能冒充本次输出"
        );
        let _ = fs::remove_dir_all(&directory);
    }
}
