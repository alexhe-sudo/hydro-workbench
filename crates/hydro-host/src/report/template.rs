//! 给排水工程计算书 Word 母版：严格按 WordprocessingML Schema 生成标准 OOXML。
//!
//! 母版所有可填充区域均由内容控件 `<w:sdt>` 标记，便于 Batch 2b 在不破坏
//! 版式与样式的前提下做受控填充。

use crate::report::charts::render_placeholder_png;
use crate::report::{ReportError, Result};
use quick_xml::Reader;
use quick_xml::events::Event;
use std::collections::BTreeSet;
use std::io::{Cursor, Read, Write};
use std::path::Path;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

/// 母版必须包含的全部唯一 SDT 标签。
pub const REQUIRED_TEMPLATE_TAGS: &[&str] = &[
    // 页眉、封面与概况
    "header.project_name",
    "report.title",
    "report.id",
    "report.generated_at",
    "project.name",
    "project.id",
    "project.discipline",
    "scenario.name",
    "scenario.id",
    "scenario.type",
    "engine.name",
    "engine.tag",
    "ruleset.id",
    "ruleset.version",
    "model.doc_hash",
    "run.id",
    "run.simulation_key",
    "report.author_note",
    // 第 2 节 四轴评价
    "eval.execution.status",
    "eval.execution.reasons",
    "eval.numerical.status",
    "eval.numerical.reasons",
    "eval.compliance.status",
    "eval.compliance.reasons",
    "eval.data.status",
    "eval.data.reasons",
    "eval.overall_disclaimer",
    "eval.numerical_policy_note",
    "eval.human_review_flag",
    // 第 3 节 关键水力指标与主计算图
    "table.key_metrics",
    "col.label",
    "col.value",
    "col.unit",
    "col.element_id",
    "col.time",
    "col.source",
    "figure.primary_chart.caption",
    "figure.primary_chart",
    // 第 4 节 项目与规范规则筛查
    "table.rule_checks",
    "col.rule_name",
    "col.standard_clause",
    "col.severity",
    "col.observed",
    "col.threshold",
    "col.status",
    "col.review",
    "col.reason",
    // 第 5 节 管材工程量与造价估算
    "cost.price_book",
    "cost.completeness",
    "cost.total_length",
    "cost.priced_length",
    "cost.unpriced_length",
    "cost.total_cny",
    "cost.total_wan",
    "cost.disclaimer",
    "table.cost_summary",
    "col.spec_id",
    "col.dn",
    "col.count",
    "col.length",
    "col.unit_price",
    "col.subtotal",
    // 第 6 节 方案比选
    "comparison.summary",
    "comparison.base_cost",
    "comparison.target_cost",
    "comparison.delta_cost",
    "comparison.cost_note",
    "table.comparison_metrics",
    "col.base",
    "col.target",
    "col.delta",
    "table.comparison_rules",
    "col.rule_id",
    "col.base_status",
    "col.target_status",
    "figure.comparison_chart.caption",
    "figure.comparison_chart",
    // 第 7 节 工程证据溯源
    "table.evidence_traces",
    "col.trace_id",
    // `col.target` 在方案比选表与证据溯源表中复用，唯一标签集合中只登记一次。
    "col.display_value",
    "col.raw_value",
    "col.source_basis",
];

const REQUIRED_PARTS: [&str; 11] = [
    "[Content_Types].xml",
    "_rels/.rels",
    "docProps/core.xml",
    "docProps/app.xml",
    "word/styles.xml",
    "word/settings.xml",
    "word/header1.xml",
    "word/footer1.xml",
    "word/media/placeholder_chart.png",
    "word/_rels/document.xml.rels",
    "word/document.xml",
];

const W_NS: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const R_NS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const WP_NS: &str = "http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing";
const A_NS: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
const PIC_NS: &str = "http://schemas.openxmlformats.org/drawingml/2006/picture";

/// 生成默认工程计算书母版 `.docx` 字节流。
pub fn build_default_template_docx_bytes() -> Result<Vec<u8>> {
    let placeholder_png = render_placeholder_png(1600, 960)?;
    let parts: [(&str, Vec<u8>); 11] = [
        ("[Content_Types].xml", content_types_xml().into_bytes()),
        ("_rels/.rels", root_rels_xml().into_bytes()),
        ("docProps/core.xml", core_properties_xml().into_bytes()),
        ("docProps/app.xml", app_properties_xml().into_bytes()),
        ("word/styles.xml", styles_xml().into_bytes()),
        ("word/settings.xml", settings_xml().into_bytes()),
        ("word/header1.xml", header_xml().into_bytes()),
        ("word/footer1.xml", footer_xml().into_bytes()),
        (
            "word/_rels/document.xml.rels",
            document_rels_xml().into_bytes(),
        ),
        ("word/document.xml", document_xml().into_bytes()),
        ("word/media/placeholder_chart.png", placeholder_png),
    ];

    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, payload) in parts {
        writer.start_file(name, options)?;
        writer.write_all(&payload)?;
    }
    let cursor = writer.finish()?;
    Ok(cursor.into_inner())
}

const MAX_TEMPLATE_ZIP_ENTRIES: usize = 2048;
const MAX_TEMPLATE_ENTRY_BYTES: u64 = 32 * 1024 * 1024;
const MAX_TEMPLATE_TOTAL_BYTES: u64 = 128 * 1024 * 1024;

fn read_bounded_zip_entry<R: Read>(
    entry: &mut zip::read::ZipFile<'_, R>,
    name: &str,
    total_bytes: &mut u64,
) -> Result<Vec<u8>> {
    if entry.size() > MAX_TEMPLATE_ENTRY_BYTES {
        return Err(ReportError::InvalidTemplate(format!(
            "ZIP 部件 {name} 声明解压大小超过上限（{} 字节）",
            entry.size()
        )));
    }
    let mut limited = entry.take(MAX_TEMPLATE_ENTRY_BYTES + 1);
    let mut bytes = Vec::new();
    limited.read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_TEMPLATE_ENTRY_BYTES {
        return Err(ReportError::InvalidTemplate(format!(
            "ZIP 部件 {name} 实际解压大小超过上限"
        )));
    }
    *total_bytes = total_bytes.saturating_add(bytes.len() as u64);
    if *total_bytes > MAX_TEMPLATE_TOTAL_BYTES {
        return Err(ReportError::InvalidTemplate(
            "ZIP 母版总解压体积超过上限".to_owned(),
        ));
    }
    Ok(bytes)
}

/// 将默认母版写入指定路径（先做规范化路径安全校验，再经临时文件原子落盘）。
pub fn write_default_template_docx(path: &Path) -> Result<()> {
    crate::storage::validate_canonical_safe_path(path)
        .map_err(|error| ReportError::InvalidInput(format!("Word 母版路径不安全：{error}")))?;
    let bytes = build_default_template_docx_bytes()?;
    crate::report::ooxml::atomic_write_bytes(path, &bytes)
}

/// 扫描 `word/document.xml` 及页眉/页脚中的全部 `w:tag/@w:val`。
pub fn inspect_template_sdt_tags(docx_bytes: &[u8]) -> Result<BTreeSet<String>> {
    let mut archive = ZipArchive::new(Cursor::new(docx_bytes))?;
    if archive.len() > MAX_TEMPLATE_ZIP_ENTRIES {
        return Err(ReportError::InvalidTemplate(format!(
            "ZIP 部件数量超过上限：{}",
            archive.len()
        )));
    }
    let names: Vec<String> = archive
        .file_names()
        .filter(|name| is_sdt_scan_part(name))
        .map(str::to_owned)
        .collect();
    let mut tags = BTreeSet::new();
    let mut total_bytes = 0u64;
    for name in names {
        let mut entry = archive.by_name(&name)?;
        let bytes = read_bounded_zip_entry(&mut entry, &name, &mut total_bytes)?;
        let xml = String::from_utf8(bytes).map_err(|error| {
            ReportError::InvalidTemplate(format!("{name} 不是合法 UTF-8 XML：{error}"))
        })?;
        collect_sdt_tags(&xml, &mut tags)
            .map_err(|error| ReportError::InvalidTemplate(format!("{name} 解析失败：{error}")))?;
    }
    Ok(tags)
}

/// 校验 ZIP 完整性、核心部件、XML 良构性与全部必需 SDT 标签。
pub fn validate_template_docx(docx_bytes: &[u8]) -> Result<BTreeSet<String>> {
    if !docx_bytes.starts_with(b"PK\x03\x04") {
        return Err(ReportError::InvalidTemplate(
            "文件不是标准 ZIP/OOXML 容器".to_owned(),
        ));
    }
    let tags = inspect_template_sdt_tags(docx_bytes)?;
    let mut archive = ZipArchive::new(Cursor::new(docx_bytes))?;
    if archive.len() > MAX_TEMPLATE_ZIP_ENTRIES {
        return Err(ReportError::InvalidTemplate(format!(
            "ZIP 部件数量超过上限：{}",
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
    for required in REQUIRED_PARTS {
        if !seen.contains(required) {
            return Err(ReportError::InvalidTemplate(format!(
                "缺少核心部件：{required}"
            )));
        }
    }
    let mut total_bytes = 0u64;
    for name in &names {
        if name.ends_with(".xml") || name.ends_with(".rels") {
            let mut entry = archive.by_name(name)?;
            let bytes = read_bounded_zip_entry(&mut entry, name, &mut total_bytes)?;
            let xml = String::from_utf8(bytes).map_err(|error| {
                ReportError::InvalidTemplate(format!("{name} 不是合法 UTF-8 XML：{error}"))
            })?;
            check_xml_well_formed(&xml).map_err(|error| {
                ReportError::InvalidTemplate(format!("{name} XML 无效：{error}"))
            })?;
        }
    }
    let mut png_header = [0u8; 8];
    archive
        .by_name("word/media/placeholder_chart.png")?
        .read_exact(&mut png_header)
        .map_err(|error| ReportError::InvalidTemplate(format!("占位图读取失败：{error}")))?;
    if png_header != *b"\x89PNG\r\n\x1a\n" {
        return Err(ReportError::InvalidTemplate(
            "word/media/placeholder_chart.png 不是合法 PNG".to_owned(),
        ));
    }
    let missing: Vec<&str> = REQUIRED_TEMPLATE_TAGS
        .iter()
        .filter(|tag| !tags.contains(**tag))
        .copied()
        .collect();
    if !missing.is_empty() {
        return Err(ReportError::InvalidTemplate(format!(
            "缺少必需 SDT 标签：{}",
            missing.join(", ")
        )));
    }
    Ok(tags)
}

fn is_sdt_scan_part(name: &str) -> bool {
    name == "word/document.xml"
        || ((name.starts_with("word/header") || name.starts_with("word/footer"))
            && name.ends_with(".xml"))
}

fn collect_sdt_tags(xml: &str, tags: &mut BTreeSet<String>) -> std::result::Result<(), String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) | Ok(Event::Empty(event)) => {
                if event.name().as_ref() == b"w:tag" {
                    for attribute in event.attributes() {
                        let attribute = attribute.map_err(|error| error.to_string())?;
                        if attribute.key.as_ref() == b"w:val" {
                            let value = attribute
                                .decode_and_unescape_value(reader.decoder())
                                .map_err(|error| error.to_string())?;
                            tags.insert(value.into_owned());
                        }
                    }
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(())
}

fn check_xml_well_formed(xml: &str) -> std::result::Result<(), String> {
    let mut reader = Reader::from_str(xml);
    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(())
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

fn xml_header() -> &'static str {
    "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n"
}

fn content_types_xml() -> String {
    [
        xml_header(),
        "<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">",
        "<Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>",
        "<Default Extension=\"xml\" ContentType=\"application/xml\"/>",
        "<Default Extension=\"png\" ContentType=\"image/png\"/>",
        "<Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/>",
        "<Override PartName=\"/word/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml\"/>",
        "<Override PartName=\"/word/settings.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.settings+xml\"/>",
        "<Override PartName=\"/word/header1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.header+xml\"/>",
        "<Override PartName=\"/word/footer1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.footer+xml\"/>",
        "<Override PartName=\"/docProps/core.xml\" ContentType=\"application/vnd.openxmlformats-package.core-properties+xml\"/>",
        "<Override PartName=\"/docProps/app.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.extended-properties+xml\"/>",
        "</Types>",
    ]
    .concat()
}

fn root_rels_xml() -> String {
    [
        xml_header(),
        "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">",
        "<Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/>",
        "<Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties\" Target=\"docProps/core.xml\"/>",
        "<Relationship Id=\"rId3\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/extended-properties\" Target=\"docProps/app.xml\"/>",
        "</Relationships>",
    ]
    .concat()
}

fn document_rels_xml() -> String {
    [
        xml_header(),
        "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">",
        "<Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/>",
        "<Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings\" Target=\"settings.xml\"/>",
        "<Relationship Id=\"rId3\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/header\" Target=\"header1.xml\"/>",
        "<Relationship Id=\"rId4\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/footer\" Target=\"footer1.xml\"/>",
        "<Relationship Id=\"rId5\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/image\" Target=\"media/placeholder_chart.png\"/>",
        "</Relationships>",
    ]
    .concat()
}

fn core_properties_xml() -> String {
    [
        xml_header(),
        "<cp:coreProperties xmlns:cp=\"http://schemas.openxmlformats.org/package/2006/metadata/core-properties\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:dcterms=\"http://purl.org/dc/terms/\" xmlns:dcmitype=\"http://purl.org/dc/dcmitype/\" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">",
        "<dc:title>给排水管网水力计算书母版</dc:title>",
        "<dc:subject>给排水管网工程计算书</dc:subject>",
        "<dc:creator>hydro-workbench</dc:creator>",
        "<cp:lastModifiedBy>hydro-workbench</cp:lastModifiedBy>",
        "<cp:revision>1</cp:revision>",
        "<dcterms:created xsi:type=\"dcterms:W3CDTF\">2026-12-21T00:00:00Z</dcterms:created>",
        "<dcterms:modified xsi:type=\"dcterms:W3CDTF\">2026-12-21T00:00:00Z</dcterms:modified>",
        "</cp:coreProperties>",
    ]
    .concat()
}

fn app_properties_xml() -> String {
    [
        xml_header(),
        "<Properties xmlns=\"http://schemas.openxmlformats.org/officeDocument/2006/extended-properties\" xmlns:vt=\"http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes\">",
        "<Application>hydro-workbench</Application>",
        "<DocSecurity>0</DocSecurity>",
        "<ScaleCrop>false</ScaleCrop>",
        "<Company></Company>",
        "<LinksUpToDate>false</LinksUpToDate>",
        "<SharedDoc>false</SharedDoc>",
        "<HyperlinksChanged>false</HyperlinksChanged>",
        "<AppVersion>16.0000</AppVersion>",
        "</Properties>",
    ]
    .concat()
}

fn settings_xml() -> String {
    [
        xml_header(),
        &format!("<w:settings xmlns:w=\"{W_NS}\">"),
        "<w:zoom w:percent=\"100\"/>",
        "<w:defaultTabStop w:val=\"420\"/>",
        "<w:characterSpacingControl w:val=\"doNotCompress\"/>",
        "<w:compat>",
        "<w:compatSetting w:name=\"compatibilityMode\" w:uri=\"http://schemas.microsoft.com/office/word\" w:val=\"15\"/>",
        "</w:compat>",
        "</w:settings>",
    ]
    .concat()
}

fn styles_xml() -> String {
    let header = format!("{}<w:styles xmlns:w=\"{W_NS}\">", xml_header());
    let doc_defaults = r#"
<w:docDefaults>
  <w:rPrDefault>
    <w:rPr>
      <w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="宋体" w:cs="Calibri"/>
      <w:sz w:val="21"/>
      <w:szCs w:val="21"/>
      <w:lang w:val="en-US" w:eastAsia="zh-CN"/>
    </w:rPr>
  </w:rPrDefault>
  <w:pPrDefault>
    <w:pPr>
      <w:spacing w:after="80" w:line="360" w:lineRule="auto"/>
      <w:jc w:val="both"/>
    </w:pPr>
  </w:pPrDefault>
</w:docDefaults>
"#;
    let styles = r#"
<w:style w:type="paragraph" w:default="1" w:styleId="Normal">
  <w:name w:val="Normal"/>
  <w:qFormat/>
  <w:pPr>
    <w:spacing w:after="80" w:line="360" w:lineRule="auto"/>
    <w:jc w:val="both"/>
  </w:pPr>
  <w:rPr>
    <w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="宋体" w:cs="Calibri"/>
    <w:sz w:val="21"/>
    <w:szCs w:val="21"/>
    <w:lang w:val="en-US" w:eastAsia="zh-CN"/>
  </w:rPr>
</w:style>
<w:style w:type="paragraph" w:styleId="Title">
  <w:name w:val="Title"/>
  <w:basedOn w:val="Normal"/>
  <w:next w:val="Normal"/>
  <w:qFormat/>
  <w:pPr>
    <w:spacing w:before="1400" w:after="240" w:line="560" w:lineRule="auto"/>
    <w:jc w:val="center"/>
  </w:pPr>
  <w:rPr>
    <w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="黑体" w:cs="Calibri"/>
    <w:b/>
    <w:bCs/>
    <w:color w:val="1F3864"/>
    <w:sz w:val="52"/>
    <w:szCs w:val="52"/>
  </w:rPr>
</w:style>
<w:style w:type="paragraph" w:styleId="Subtitle">
  <w:name w:val="Subtitle"/>
  <w:basedOn w:val="Normal"/>
  <w:next w:val="Normal"/>
  <w:qFormat/>
  <w:pPr>
    <w:spacing w:before="0" w:after="1100" w:line="320" w:lineRule="auto"/>
    <w:jc w:val="center"/>
  </w:pPr>
  <w:rPr>
    <w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="仿宋" w:cs="Calibri"/>
    <w:color w:val="2E75B6"/>
    <w:sz w:val="24"/>
    <w:szCs w:val="24"/>
  </w:rPr>
</w:style>
<w:style w:type="paragraph" w:styleId="CoverKicker">
  <w:name w:val="Cover Kicker"/>
  <w:basedOn w:val="Normal"/>
  <w:next w:val="Normal"/>
  <w:pPr>
    <w:spacing w:before="1000" w:after="160" w:line="320" w:lineRule="auto"/>
    <w:jc w:val="center"/>
  </w:pPr>
  <w:rPr>
    <w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="宋体" w:cs="Calibri"/>
    <w:b/>
    <w:color w:val="2E75B6"/>
    <w:sz w:val="20"/>
    <w:szCs w:val="20"/>
  </w:rPr>
</w:style>
<w:style w:type="paragraph" w:styleId="CoverMeta">
  <w:name w:val="Cover Meta"/>
  <w:basedOn w:val="Normal"/>
  <w:next w:val="CoverMeta"/>
  <w:pPr>
    <w:spacing w:before="50" w:after="50" w:line="320" w:lineRule="auto"/>
    <w:jc w:val="center"/>
  </w:pPr>
  <w:rPr>
    <w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="宋体" w:cs="Calibri"/>
    <w:color w:val="333F4F"/>
    <w:sz w:val="21"/>
    <w:szCs w:val="21"/>
  </w:rPr>
</w:style>
<w:style w:type="paragraph" w:styleId="CoverNote">
  <w:name w:val="Cover Note"/>
  <w:basedOn w:val="Normal"/>
  <w:next w:val="Normal"/>
  <w:pPr>
    <w:spacing w:before="560" w:after="80" w:line="340" w:lineRule="auto"/>
    <w:ind w:left="900" w:right="900"/>
    <w:jc w:val="center"/>
  </w:pPr>
  <w:rPr>
    <w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="仿宋" w:cs="Calibri"/>
    <w:color w:val="5B6B7C"/>
    <w:sz w:val="20"/>
    <w:szCs w:val="20"/>
  </w:rPr>
</w:style>
<w:style w:type="paragraph" w:styleId="Heading1">
  <w:name w:val="heading 1"/>
  <w:basedOn w:val="Normal"/>
  <w:next w:val="BodyText"/>
  <w:qFormat/>
  <w:pPr>
    <w:keepNext/>
    <w:keepLines/>
    <w:pBdr>
      <w:bottom w:val="single" w:sz="10" w:space="5" w:color="1F5A92"/>
    </w:pBdr>
    <w:spacing w:before="320" w:after="160" w:line="360" w:lineRule="auto"/>
    <w:jc w:val="left"/>
    <w:outlineLvl w:val="0"/>
  </w:pPr>
  <w:rPr>
    <w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="黑体" w:cs="Calibri"/>
    <w:b/>
    <w:bCs/>
    <w:color w:val="1F3864"/>
    <w:sz w:val="32"/>
    <w:szCs w:val="32"/>
  </w:rPr>
</w:style>
<w:style w:type="paragraph" w:styleId="Heading2">
  <w:name w:val="heading 2"/>
  <w:basedOn w:val="Normal"/>
  <w:next w:val="BodyText"/>
  <w:qFormat/>
  <w:pPr>
    <w:keepNext/>
    <w:keepLines/>
    <w:spacing w:before="240" w:after="100" w:line="320" w:lineRule="auto"/>
    <w:jc w:val="left"/>
    <w:outlineLvl w:val="1"/>
  </w:pPr>
  <w:rPr>
    <w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="黑体" w:cs="Calibri"/>
    <w:b/>
    <w:bCs/>
    <w:color w:val="1F5A92"/>
    <w:sz w:val="26"/>
    <w:szCs w:val="26"/>
  </w:rPr>
</w:style>
<w:style w:type="paragraph" w:styleId="BodyText">
  <w:name w:val="Body Text"/>
  <w:basedOn w:val="Normal"/>
  <w:next w:val="BodyText"/>
  <w:qFormat/>
  <w:pPr>
    <w:spacing w:after="120" w:line="360" w:lineRule="auto"/>
    <w:ind w:firstLineChars="200" w:firstLine="420"/>
    <w:jc w:val="both"/>
  </w:pPr>
  <w:rPr>
    <w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="宋体" w:cs="Calibri"/>
    <w:sz w:val="21"/>
    <w:szCs w:val="21"/>
  </w:rPr>
</w:style>
<w:style w:type="paragraph" w:styleId="Caption">
  <w:name w:val="caption"/>
  <w:basedOn w:val="Normal"/>
  <w:next w:val="Normal"/>
  <w:qFormat/>
  <w:pPr>
    <w:spacing w:before="80" w:after="200" w:line="280" w:lineRule="auto"/>
    <w:jc w:val="center"/>
  </w:pPr>
  <w:rPr>
    <w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="仿宋" w:cs="Calibri"/>
    <w:color w:val="333F4F"/>
    <w:sz w:val="20"/>
    <w:szCs w:val="20"/>
  </w:rPr>
</w:style>
<w:style w:type="paragraph" w:styleId="TableText">
  <w:name w:val="Table Text"/>
  <w:basedOn w:val="Normal"/>
  <w:next w:val="TableText"/>
  <w:pPr>
    <w:spacing w:before="0" w:after="0" w:line="260" w:lineRule="auto"/>
    <w:jc w:val="left"/>
  </w:pPr>
  <w:rPr>
    <w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="宋体" w:cs="Calibri"/>
    <w:color w:val="1F2933"/>
    <w:sz w:val="18"/>
    <w:szCs w:val="18"/>
  </w:rPr>
</w:style>
<w:style w:type="paragraph" w:styleId="TableHeader">
  <w:name w:val="Table Header"/>
  <w:basedOn w:val="TableText"/>
  <w:next w:val="TableText"/>
  <w:pPr>
    <w:spacing w:before="0" w:after="0" w:line="260" w:lineRule="auto"/>
    <w:jc w:val="center"/>
  </w:pPr>
  <w:rPr>
    <w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="黑体" w:cs="Calibri"/>
    <w:b/>
    <w:bCs/>
    <w:color w:val="1F3864"/>
    <w:sz w:val="18"/>
    <w:szCs w:val="18"/>
  </w:rPr>
</w:style>
<w:style w:type="paragraph" w:styleId="MetaLabel">
  <w:name w:val="Meta Label"/>
  <w:basedOn w:val="TableText"/>
  <w:next w:val="MetaValue"/>
  <w:pPr>
    <w:spacing w:before="0" w:after="0" w:line="280" w:lineRule="auto"/>
    <w:jc w:val="left"/>
  </w:pPr>
  <w:rPr>
    <w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="黑体" w:cs="Calibri"/>
    <w:b/>
    <w:color w:val="1F3864"/>
    <w:sz w:val="19"/>
    <w:szCs w:val="19"/>
  </w:rPr>
</w:style>
<w:style w:type="paragraph" w:styleId="MetaValue">
  <w:name w:val="Meta Value"/>
  <w:basedOn w:val="TableText"/>
  <w:next w:val="MetaValue"/>
  <w:pPr>
    <w:spacing w:before="0" w:after="0" w:line="280" w:lineRule="auto"/>
    <w:jc w:val="left"/>
  </w:pPr>
  <w:rPr>
    <w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="宋体" w:cs="Calibri"/>
    <w:color w:val="1F2933"/>
    <w:sz w:val="19"/>
    <w:szCs w:val="19"/>
  </w:rPr>
</w:style>
<w:style w:type="paragraph" w:styleId="Callout">
  <w:name w:val="Engineering Callout"/>
  <w:basedOn w:val="Normal"/>
  <w:next w:val="BodyText"/>
  <w:pPr>
    <w:pBdr>
      <w:left w:val="single" w:sz="18" w:space="8" w:color="2E75B6"/>
    </w:pBdr>
    <w:shd w:val="clear" w:color="auto" w:fill="F2F6FA"/>
    <w:spacing w:before="120" w:after="120" w:line="330" w:lineRule="auto"/>
    <w:ind w:left="260" w:right="140"/>
    <w:jc w:val="both"/>
  </w:pPr>
  <w:rPr>
    <w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="宋体" w:cs="Calibri"/>
    <w:color w:val="243B53"/>
    <w:sz w:val="20"/>
    <w:szCs w:val="20"/>
  </w:rPr>
</w:style>
<w:style w:type="paragraph" w:styleId="Header">
  <w:name w:val="header"/>
  <w:basedOn w:val="Normal"/>
  <w:next w:val="Normal"/>
  <w:pPr>
    <w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="auto"/>
    <w:jc w:val="center"/>
  </w:pPr>
  <w:rPr>
    <w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="宋体" w:cs="Calibri"/>
    <w:color w:val="5B6B7C"/>
    <w:sz w:val="18"/>
    <w:szCs w:val="18"/>
  </w:rPr>
</w:style>
<w:style w:type="paragraph" w:styleId="Footer">
  <w:name w:val="footer"/>
  <w:basedOn w:val="Normal"/>
  <w:next w:val="Normal"/>
  <w:pPr>
    <w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="auto"/>
    <w:jc w:val="center"/>
  </w:pPr>
  <w:rPr>
    <w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:eastAsia="宋体" w:cs="Calibri"/>
    <w:color w:val="5B6B7C"/>
    <w:sz w:val="18"/>
    <w:szCs w:val="18"/>
  </w:rPr>
</w:style>
"#;
    format!("{header}{doc_defaults}{styles}</w:styles>")
}

fn header_xml() -> String {
    let project_sdt = inline_sdt("header.project_name", "〔项目名称〕");
    format!(
        "{}<w:hdr xmlns:w=\"{W_NS}\" xmlns:r=\"{R_NS}\"><w:p><w:pPr><w:pStyle w:val=\"Header\"/><w:pBdr><w:bottom w:val=\"single\" w:sz=\"8\" w:space=\"4\" w:color=\"2E75B6\"/></w:pBdr></w:pPr>{project_sdt}<w:r><w:t xml:space=\"preserve\">　·　给排水管网水力计算书</w:t></w:r></w:p></w:hdr>",
        xml_header()
    )
}

fn field_run(instr: &str, cached: &str) -> String {
    format!(
        "<w:r><w:fldChar w:fldCharType=\"begin\"/></w:r><w:r><w:instrText xml:space=\"preserve\"> {instr} </w:instrText></w:r><w:r><w:fldChar w:fldCharType=\"separate\"/></w:r><w:r><w:t>{cached}</w:t></w:r><w:r><w:fldChar w:fldCharType=\"end\"/></w:r>"
    )
}

fn footer_xml() -> String {
    let page = field_run("PAGE", "1");
    let pages = field_run("NUMPAGES", "1");
    format!(
        "{}<w:ftr xmlns:w=\"{W_NS}\" xmlns:r=\"{R_NS}\"><w:p><w:pPr><w:pStyle w:val=\"Footer\"/></w:pPr><w:r><w:t xml:space=\"preserve\">第 </w:t></w:r>{page}<w:r><w:t xml:space=\"preserve\"> 页 / 共 </w:t></w:r>{pages}<w:r><w:t xml:space=\"preserve\"> 页</w:t></w:r></w:p></w:ftr>",
        xml_header()
    )
}

fn styled_paragraph(style: &str, text: &str) -> String {
    format!(
        "<w:p><w:pPr><w:pStyle w:val=\"{style}\"/></w:pPr><w:r><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
        xml_escape(text)
    )
}

/// 表题位于表格上方，使用 `keepNext` 防止表题与表格被分页拆散。
fn table_caption(text: &str) -> String {
    format!(
        "<w:p><w:pPr><w:pStyle w:val=\"Caption\"/><w:keepNext/></w:pPr><w:r><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
        xml_escape(text)
    )
}

fn inline_sdt(tag: &str, placeholder: &str) -> String {
    format!(
        "<w:sdt><w:sdtPr><w:tag w:val=\"{tag}\"/></w:sdtPr><w:sdtContent><w:r><w:t xml:space=\"preserve\">{}</w:t></w:r></w:sdtContent></w:sdt>",
        xml_escape(placeholder)
    )
}

fn block_sdt(tag: &str, style: &str, placeholder: &str) -> String {
    format!(
        "<w:sdt><w:sdtPr><w:tag w:val=\"{tag}\"/></w:sdtPr><w:sdtContent>{}</w:sdtContent></w:sdt>",
        styled_paragraph(style, placeholder)
    )
}

fn labelled_sdt_paragraph(style: &str, label: &str, tag: &str, placeholder: &str) -> String {
    let control = inline_sdt(tag, placeholder);
    format!(
        "<w:p><w:pPr><w:pStyle w:val=\"{style}\"/></w:pPr><w:r><w:t xml:space=\"preserve\">{}</w:t></w:r>{control}</w:p>",
        xml_escape(label)
    )
}

fn tc_props(width: u32, grid_span: Option<u32>, fill: Option<&str>) -> String {
    let mut props = format!("<w:tcPr><w:tcW w:w=\"{width}\" w:type=\"dxa\"/>");
    if let Some(span) = grid_span {
        props.push_str(&format!("<w:gridSpan w:val=\"{span}\"/>"));
    }
    if let Some(fill) = fill {
        props.push_str(&format!(
            "<w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"{fill}\"/>"
        ));
    }
    props.push_str("<w:vAlign w:val=\"center\"/></w:tcPr>");
    props
}

fn static_cell(width: u32, style: &str, text: &str, fill: Option<&str>) -> String {
    format!(
        "<w:tc>{}<w:p><w:pPr><w:pStyle w:val=\"{style}\"/></w:pPr><w:r><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p></w:tc>",
        tc_props(width, None, fill),
        xml_escape(text)
    )
}

fn sdt_cell(width: u32, style: &str, tag: &str, placeholder: &str, fill: Option<&str>) -> String {
    let control = inline_sdt(tag, placeholder);
    format!(
        "<w:tc>{}<w:p><w:pPr><w:pStyle w:val=\"{style}\"/></w:pPr>{control}</w:p></w:tc>",
        tc_props(width, None, fill)
    )
}

fn table_start(widths: &[u32]) -> String {
    let total: u32 = widths.iter().sum();
    let grid: String = widths
        .iter()
        .map(|width| format!("<w:gridCol w:w=\"{width}\"/>"))
        .collect();
    format!(
        concat!(
            "<w:tbl><w:tblPr>",
            "<w:tblW w:w=\"{total}\" w:type=\"dxa\"/>",
            "<w:jc w:val=\"center\"/>",
            "<w:tblBorders>",
            "<w:top w:val=\"single\" w:sz=\"6\" w:space=\"0\" w:color=\"8EA9C1\"/>",
            "<w:left w:val=\"single\" w:sz=\"6\" w:space=\"0\" w:color=\"8EA9C1\"/>",
            "<w:bottom w:val=\"single\" w:sz=\"6\" w:space=\"0\" w:color=\"8EA9C1\"/>",
            "<w:right w:val=\"single\" w:sz=\"6\" w:space=\"0\" w:color=\"8EA9C1\"/>",
            "<w:insideH w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"B7C9D9\"/>",
            "<w:insideV w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"B7C9D9\"/>",
            "</w:tblBorders>",
            "<w:tblLayout w:type=\"fixed\"/>",
            "<w:tblCellMar>",
            "<w:top w:w=\"60\" w:type=\"dxa\"/>",
            "<w:left w:w=\"90\" w:type=\"dxa\"/>",
            "<w:bottom w:w=\"60\" w:type=\"dxa\"/>",
            "<w:right w:w=\"90\" w:type=\"dxa\"/>",
            "</w:tblCellMar>",
            "<w:tblLook w:val=\"04A0\" w:firstRow=\"1\" w:lastRow=\"0\" w:firstColumn=\"1\" w:lastColumn=\"0\" w:noHBand=\"0\" w:noVBand=\"1\"/>",
            "</w:tblPr><w:tblGrid>{grid}</w:tblGrid>"
        ),
        total = total,
        grid = grid
    )
}

fn row_open(cant_split: bool, header: bool) -> &'static str {
    match (cant_split, header) {
        (true, true) => "<w:tr><w:trPr><w:cantSplit/><w:tblHeader/></w:trPr>",
        (true, false) => "<w:tr><w:trPr><w:cantSplit/></w:trPr>",
        (false, true) => "<w:tr><w:trPr><w:tblHeader/></w:trPr>",
        (false, false) => "<w:tr>",
    }
}

fn header_row(widths: &[u32], headers: &[&str]) -> String {
    let mut row = row_open(true, true).to_owned();
    for (width, header) in widths.iter().zip(headers.iter()) {
        row.push_str(&static_cell(*width, "TableHeader", header, Some("DCE6F1")));
    }
    row.push_str("</w:tr>");
    row
}

/// 为超长连续 ASCII 标识（如 64 位哈希）插入零宽断行机会，避免窄列溢出遮挡。
fn wrap_long_tokens(text: &str) -> String {
    const RUN_THRESHOLD: usize = 32;
    const CHUNK: usize = 8;
    let mut out = String::with_capacity(text.len() + text.len() / CHUNK);
    let mut run: Vec<char> = Vec::new();
    let flush = |run: &mut Vec<char>, out: &mut String| {
        if run.len() >= RUN_THRESHOLD {
            for (index, ch) in run.iter().enumerate() {
                out.push(*ch);
                if (index + 1) % CHUNK == 0 {
                    out.push('\u{200B}');
                }
            }
        } else {
            out.extend(run.iter());
        }
        run.clear();
    };
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '/' | ':' | '_' | '-' | '+' | '=') {
            run.push(ch);
        } else {
            flush(&mut run, &mut out);
            out.push(ch);
        }
    }
    flush(&mut run, &mut out);
    out
}

fn appendix_table(widths: &[u32], headers: &[&str], rows: &[Vec<String>]) -> String {
    let mut table = table_start(widths);
    table.push_str(&header_row(widths, headers));
    if rows.is_empty() {
        let mut row = row_open(true, false).to_owned();
        for width in widths {
            row.push_str(&static_cell(*width, "TableText", "无", None));
        }
        row.push_str("</w:tr>");
        table.push_str(&row);
    } else {
        for cells in rows {
            let mut row = row_open(true, false).to_owned();
            for (index, width) in widths.iter().enumerate() {
                let text = cells.get(index).map_or("N/A", String::as_str);
                row.push_str(&static_cell(
                    *width,
                    "TableText",
                    &wrap_long_tokens(text),
                    None,
                ));
            }
            row.push_str("</w:tr>");
            table.push_str(&row);
        }
    }
    table.push_str("</w:tbl>");
    table
}

/// 生成 Word 共享证据附录 XML 片段；内容与 Typst PDF 共用同一 [`EvidenceAppendix`]。
pub(crate) fn evidence_appendix_xml(
    appendix: &crate::report::appendix::EvidenceAppendix,
) -> String {
    let source = &appendix.source;
    let mut body = String::new();
    // 共享证据附录另起一页，长表跨页时配合重复表头与页脚页码保持可见。
    body.push_str("<w:p><w:r><w:br w:type=\"page\"/></w:r></w:p>");
    body.push_str(&styled_paragraph("Heading1", "8 共享证据附录"));
    body.push_str(&styled_paragraph(
        "BodyText",
        "本附录由 Word 与 Typst PDF 共用同一证据模型生成，逐项核对同源数值、四轴状态、造价口径、规范引用、人工复核、缺证清单与项目资料证据复核追溯。",
    ));
    body.push_str(&styled_paragraph(
        "BodyText",
        &format!(
            "来源：报告 {}；项目 {}（{}）；场景 {}（{}）；模型哈希 {}；运行 {}；模拟键 {}；规则集 {} {}；引擎 {} {}。",
            source.report_id,
            source.project_name,
            source.project_id,
            source.scenario_name,
            source.scenario_id,
            source.doc_hash,
            source.run_id,
            source.simulation_key,
            source.ruleset_id,
            source.ruleset_version,
            source.engine_name,
            source.engine_tag
        ),
    ));
    body.push_str(&styled_paragraph(
        "BodyText",
        &format!(
            "人工复核标记：{} 综合声明：{} 数值策略说明：{}",
            appendix.human_review_flag, appendix.overall_disclaimer, appendix.numerical_policy_note
        ),
    ));
    body.push_str(&styled_paragraph(
        "BodyText",
        &format!("缺证摘要：{}。", appendix.missing_summary),
    ));

    body.push_str(&styled_paragraph("Heading2", "8.1 同源数值"));
    body.push_str(&table_caption("表 7 共享证据附录：同源数值摘要"));
    let numeric_rows: Vec<Vec<String>> = appendix
        .numeric_rows
        .iter()
        .map(|row| {
            vec![
                row.label.clone(),
                row.display_value.clone(),
                row.raw_value.clone(),
                row.source.clone(),
            ]
        })
        .collect();
    body.push_str(&appendix_table(
        &[2000, 1800, 1800, 3000],
        &["指标名称", "展示值", "原始值", "来源"],
        &numeric_rows,
    ));

    body.push_str(&styled_paragraph("Heading2", "8.2 四轴状态"));
    body.push_str(&table_caption("表 8 共享证据附录：四轴状态"));
    let axis_rows: Vec<Vec<String>> = appendix
        .four_axis_rows
        .iter()
        .map(|row| {
            vec![
                row.axis_label.clone(),
                row.status_code.clone(),
                row.status_label.clone(),
                row.reasons.clone(),
            ]
        })
        .collect();
    body.push_str(&appendix_table(
        &[1400, 1400, 1200, 4600],
        &["评价轴", "状态码", "状态", "原因"],
        &axis_rows,
    ));

    body.push_str(&styled_paragraph("Heading2", "8.3 造价口径"));
    body.push_str(&table_caption("表 9 共享证据附录：造价口径"));
    let cost_rows: Vec<Vec<String>> = appendix
        .cost_rows
        .iter()
        .map(|row| vec![row.item.clone(), row.value.clone()])
        .collect();
    body.push_str(&appendix_table(
        &[1800, 6800],
        &["项目", "内容"],
        &cost_rows,
    ));

    body.push_str(&styled_paragraph("Heading2", "8.4 规范引用"));
    body.push_str(&table_caption("表 10 共享证据附录：规范引用"));
    let citation_rows: Vec<Vec<String>> = appendix
        .citation_rows
        .iter()
        .map(|row| {
            vec![
                row.rule_id.clone(),
                row.rule_name.clone(),
                row.standard_clause.clone(),
                row.severity.clone(),
                row.citation_status.clone(),
                row.source_basis.clone(),
            ]
        })
        .collect();
    body.push_str(&appendix_table(
        &[1300, 1300, 1500, 1000, 1100, 2400],
        &[
            "规则编号",
            "规则名称",
            "标准条款",
            "级别",
            "引用状态",
            "来源依据",
        ],
        &citation_rows,
    ));

    body.push_str(&styled_paragraph("Heading2", "8.5 人工复核"));
    body.push_str(&table_caption("表 11 共享证据附录：人工复核清单"));
    let review_rows: Vec<Vec<String>> = appendix
        .review_rows
        .iter()
        .map(|row| {
            vec![
                row.rule_id.clone(),
                row.rule_name.clone(),
                row.standard_clause.clone(),
                row.status_label.clone(),
                row.review_label.clone(),
                row.reason.clone(),
            ]
        })
        .collect();
    body.push_str(&appendix_table(
        &[1200, 1300, 1600, 1000, 1100, 2400],
        &[
            "规则编号",
            "规则名称",
            "标准条款",
            "状态",
            "复核标记",
            "判定依据",
        ],
        &review_rows,
    ));

    body.push_str(&styled_paragraph("Heading2", "8.6 缺证清单"));
    body.push_str(&table_caption("表 12 共享证据附录：缺证清单"));
    let missing_rows: Vec<Vec<String>> = appendix
        .missing_rows
        .iter()
        .map(|row| vec![row.category.clone(), row.item.clone(), row.detail.clone()])
        .collect();
    body.push_str(&appendix_table(
        &[1400, 2400, 4800],
        &["类别", "条目", "缺证说明"],
        &missing_rows,
    ));

    let project_evidence = &appendix.project_evidence;
    body.push_str(&styled_paragraph("Heading2", "8.7 项目资料证据复核追溯"));
    body.push_str(&styled_paragraph(
        "BodyText",
        &project_evidence.snapshot_note,
    ));
    body.push_str(&table_caption("表 13 项目资料证据复核追溯（仅已确认记录）"));
    let project_evidence_rows: Vec<Vec<String>> = project_evidence
        .confirmed_rows
        .iter()
        .map(|row| {
            vec![
                row.evidence_id.clone(),
                row.file_name.clone(),
                row.content_hash.clone(),
                row.locator.clone(),
                format!("{}；{}", row.raw_value, row.unit_conversion),
                format!(
                    "{} / {} / {}",
                    row.reviewer, row.reviewed_on, row.review_note
                ),
                row.version.clone(),
                row.flags.clone(),
            ]
        })
        .collect();
    body.push_str(&appendix_table(
        &[800, 1100, 1300, 1000, 1800, 1800, 700, 500],
        &[
            "编号",
            "文件名",
            "哈希",
            "页表行项",
            "原值与单位/换算",
            "复核人/日期/说明",
            "版本",
            "标记",
        ],
        &project_evidence_rows,
    ));

    body.push_str(&styled_paragraph("Heading2", "8.8 待复核与已驳回披露"));
    body.push_str(&styled_paragraph(
        "BodyText",
        &format!(
            "待复核披露：{} 已驳回披露：{}",
            project_evidence.pending_disclosure, project_evidence.rejected_disclosure
        ),
    ));
    body.push_str(&styled_paragraph(
        "BodyText",
        &project_evidence.review_disclaimer,
    ));
    body.push_str(&styled_paragraph(
        "BodyText",
        "以上附录由共享证据模型自动生成；未提供的比选或造价信息以明确的缺省说明呈现。",
    ));
    body
}

fn template_table(
    widths: &[u32],
    headers: &[&str],
    placeholders: &[&str],
    row_tag: &str,
    cell_tags: &[&str],
) -> String {
    let mut table = table_start(widths);
    table.push_str(&header_row(widths, headers));
    table.push_str(&format!(
        "<w:sdt><w:sdtPr><w:tag w:val=\"{row_tag}\"/></w:sdtPr><w:sdtContent>{}",
        row_open(true, false)
    ));
    for ((width, tag), placeholder) in widths.iter().zip(cell_tags.iter()).zip(placeholders.iter())
    {
        table.push_str(&sdt_cell(*width, "TableText", tag, placeholder, None));
    }
    table.push_str("</w:tr></w:sdtContent></w:sdt></w:tbl>");
    table
}

fn pair_row(
    label1: &str,
    tag1: &str,
    placeholder1: &str,
    label2: &str,
    tag2: Option<&str>,
    placeholder2: &str,
    widths: [u32; 4],
) -> String {
    let mut row = row_open(true, false).to_owned();
    row.push_str(&static_cell(widths[0], "MetaLabel", label1, Some("EDF2F7")));
    row.push_str(&sdt_cell(widths[1], "MetaValue", tag1, placeholder1, None));
    row.push_str(&static_cell(widths[2], "MetaLabel", label2, Some("EDF2F7")));
    if let Some(tag) = tag2 {
        row.push_str(&sdt_cell(widths[3], "MetaValue", tag, placeholder2, None));
    } else {
        row.push_str(&static_cell(widths[3], "MetaValue", placeholder2, None));
    }
    row.push_str("</w:tr>");
    row
}

fn span_row(label: &str, tag: &str, placeholder: &str, widths: [u32; 4]) -> String {
    let value_width: u32 = widths[1..].iter().sum();
    let label_cell = static_cell(widths[0], "MetaLabel", label, Some("EDF2F7"));
    let value_control = inline_sdt(tag, placeholder);
    format!(
        "{}{}<w:tc>{}<w:p><w:pPr><w:pStyle w:val=\"MetaValue\"/></w:pPr>{value_control}</w:p></w:tc></w:tr>",
        row_open(true, false),
        label_cell,
        tc_props(value_width, Some(3), None)
    )
}

fn metadata_table() -> String {
    let widths = [1500, 3000, 1500, 3000];
    let mut table = table_start(&widths);
    table.push_str(&pair_row(
        "项目名称",
        "project.name",
        "〔项目名称〕",
        "项目编号",
        Some("project.id"),
        "〔项目编号〕",
        widths,
    ));
    table.push_str(&pair_row(
        "专业方向",
        "project.discipline",
        "〔给水/排水/综合〕",
        "场景名称",
        Some("scenario.name"),
        "〔场景名称〕",
        widths,
    ));
    table.push_str(&pair_row(
        "场景编号",
        "scenario.id",
        "〔场景编号〕",
        "场景类型",
        Some("scenario.type"),
        "〔场景类型〕",
        widths,
    ));
    table.push_str(&pair_row(
        "计算引擎",
        "engine.name",
        "〔EPANET / SWMM〕",
        "引擎标识",
        Some("engine.tag"),
        "〔引擎标识与版本〕",
        widths,
    ));
    table.push_str(&pair_row(
        "规则集编号",
        "ruleset.id",
        "〔规则集编号〕",
        "规则集版本",
        Some("ruleset.version"),
        "〔规则集版本〕",
        widths,
    ));
    table.push_str(&pair_row(
        "模型文档哈希",
        "model.doc_hash",
        "〔模型文档哈希〕",
        "运行编号",
        Some("run.id"),
        "〔运行编号〕",
        widths,
    ));
    table.push_str(&span_row(
        "模拟键",
        "run.simulation_key",
        "〔模拟键〕",
        widths,
    ));
    table.push_str("</w:tbl>");
    table
}

fn evaluation_table() -> String {
    let widths = [1700, 2200, 5100];
    let mut table = table_start(&widths);
    table.push_str(&header_row(&widths, &["评价轴", "状态", "依据与说明"]));
    let rows = [
        (
            "执行评价",
            "eval.execution.status",
            "eval.execution.reasons",
        ),
        (
            "数值健康",
            "eval.numerical.status",
            "eval.numerical.reasons",
        ),
        (
            "工程合规",
            "eval.compliance.status",
            "eval.compliance.reasons",
        ),
        ("数据充分性", "eval.data.status", "eval.data.reasons"),
    ];
    for (axis, status_tag, reasons_tag) in rows {
        table.push_str(row_open(true, false));
        table.push_str(&static_cell(1700, "MetaLabel", axis, Some("EDF2F7")));
        table.push_str(&sdt_cell(2200, "TableHeader", status_tag, "〔状态〕", None));
        table.push_str(&sdt_cell(
            5100,
            "TableText",
            reasons_tag,
            "〔判定依据与原因说明〕",
            None,
        ));
        table.push_str("</w:tr>");
    }
    table.push_str("</w:tbl>");
    table
}

fn cost_summary_table() -> String {
    let widths = [1600, 2900, 1600, 2900];
    let mut table = table_start(&widths);
    table.push_str(&pair_row(
        "价格库版本",
        "cost.price_book",
        "〔价格库名称与版本〕",
        "估算完整度",
        Some("cost.completeness"),
        "〔完整/部分/未计价〕",
        widths,
    ));
    table.push_str(&pair_row(
        "总管长（m）",
        "cost.total_length",
        "〔0.00〕",
        "已计价长度",
        Some("cost.priced_length"),
        "〔0.00〕",
        widths,
    ));
    table.push_str(&pair_row(
        "未计价长度",
        "cost.unpriced_length",
        "〔0.00〕",
        "合计造价（元）",
        Some("cost.total_cny"),
        "〔0.00〕",
        widths,
    ));
    table.push_str(&pair_row(
        "折合万元",
        "cost.total_wan",
        "〔0.00〕",
        "计量口径",
        None,
        "人民币（CNY）；长度单位 m",
        widths,
    ));
    table.push_str("</w:tbl>");
    table
}

fn comparison_cost_table() -> String {
    let widths = [1800, 2700, 1800, 2700];
    let mut table = table_start(&widths);
    table.push_str(&pair_row(
        "基准方案造价",
        "comparison.base_cost",
        "〔基准方案造价〕",
        "目标方案造价",
        Some("comparison.target_cost"),
        "〔目标方案造价〕",
        widths,
    ));
    table.push_str(&pair_row(
        "造价变化量",
        "comparison.delta_cost",
        "〔目标减基准〕",
        "口径说明",
        None,
        "金额与完整度说明见下方",
        widths,
    ));
    table.push_str("</w:tbl>");
    table
}

fn drawing_paragraph(doc_pr_id: u32, name: &str, descr: &str, embed_id: &str) -> String {
    format!(
        concat!(
            "<w:p><w:pPr><w:keepNext/><w:spacing w:before=\"120\" w:after=\"20\" w:line=\"240\" w:lineRule=\"auto\"/><w:jc w:val=\"center\"/></w:pPr>",
            "<w:r><w:drawing>",
            "<wp:inline distT=\"0\" distB=\"0\" distL=\"0\" distR=\"0\">",
            "<wp:extent cx=\"5400000\" cy=\"3240000\"/>",
            "<wp:effectExtent l=\"0\" t=\"0\" r=\"0\" b=\"0\"/>",
            "<wp:docPr id=\"{doc_pr_id}\" name=\"{name}\" descr=\"{descr}\"/>",
            "<wp:cNvGraphicFramePr><a:graphicFrameLocks noChangeAspect=\"1\"/></wp:cNvGraphicFramePr>",
            "<a:graphic>",
            "<a:graphicData uri=\"http://schemas.openxmlformats.org/drawingml/2006/picture\">",
            "<pic:pic>",
            "<pic:nvPicPr><pic:cNvPr id=\"0\" name=\"placeholder_chart.png\"/><pic:cNvPicPr/></pic:nvPicPr>",
            "<pic:blipFill><a:blip r:embed=\"{embed_id}\"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill>",
            "<pic:spPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"5400000\" cy=\"3240000\"/></a:xfrm><a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></pic:spPr>",
            "</pic:pic>",
            "</a:graphicData>",
            "</a:graphic>",
            "</wp:inline>",
            "</w:drawing></w:r></w:p>"
        ),
        doc_pr_id = doc_pr_id,
        name = name,
        descr = descr,
        embed_id = embed_id
    )
}

fn image_sdt(tag: &str, doc_pr_id: u32, name: &str, descr: &str) -> String {
    format!(
        "<w:sdt><w:sdtPr><w:tag w:val=\"{tag}\"/></w:sdtPr><w:sdtContent>{}</w:sdtContent></w:sdt>",
        drawing_paragraph(doc_pr_id, name, descr, "rId5")
    )
}

fn document_xml() -> String {
    let mut body = String::with_capacity(48_000);

    // 封面
    body.push_str(&styled_paragraph(
        "CoverKicker",
        "HYDRO-WORKBENCH · 给排水管网自动化工作台",
    ));
    body.push_str(&block_sdt("report.title", "Title", "给排水管网水力计算书"));
    body.push_str(&styled_paragraph(
        "Subtitle",
        "ENGINEERING CALCULATION REPORT",
    ));
    body.push_str(&labelled_sdt_paragraph(
        "CoverMeta",
        "报告编号：",
        "report.id",
        "〔报告编号〕",
    ));
    body.push_str(&labelled_sdt_paragraph(
        "CoverMeta",
        "生成时间：",
        "report.generated_at",
        "〔生成时间〕",
    ));
    body.push_str(&block_sdt(
        "report.author_note",
        "CoverNote",
        "〔编制说明与适用范围备注〕",
    ));
    body.push_str("<w:p><w:r><w:br w:type=\"page\"/></w:r></w:p>");

    // 第 1 节
    body.push_str(&styled_paragraph("Heading1", "1 项目与场景概况"));
    body.push_str(&styled_paragraph(
        "BodyText",
        "本章记录计算任务所属项目、场景、计算引擎、规则集与模型基线，为后续四轴评价、指标核查和证据溯源提供统一上下文。",
    ));
    body.push_str(&metadata_table());

    // 第 2 节
    body.push_str(&styled_paragraph("Heading1", "2 四轴评价结论"));
    body.push_str(&styled_paragraph(
        "BodyText",
        "四轴评价将执行完整性、数值健康、工程合规与数据充分性分开呈现，避免以单一结论掩盖不同性质的问题。各轴状态与依据如下表所示。",
    ));
    body.push_str(&evaluation_table());
    body.push_str(&labelled_sdt_paragraph(
        "Callout",
        "综合声明：",
        "eval.overall_disclaimer",
        "〔综合声明：说明本计算书适用范围、结论边界及不得替代人工审查的事项〕",
    ));
    body.push_str(&labelled_sdt_paragraph(
        "Callout",
        "数值策略说明：",
        "eval.numerical_policy_note",
        "〔数值策略：说明质量守恒、连续性误差、非有限值与极端值的处理口径〕",
    ));
    body.push_str(&labelled_sdt_paragraph(
        "Callout",
        "人工复核标记：",
        "eval.human_review_flag",
        "〔需要 / 不需要〕",
    ));

    // 第 3 节
    body.push_str(&styled_paragraph("Heading1", "3 关键水力指标与主计算图"));
    body.push_str(&styled_paragraph(
        "BodyText",
        "关键水力指标按统一显示精度给出，并保留关联元素、时间或工况以及数据来源，确保展示值可回到原始证据。",
    ));
    body.push_str(&styled_paragraph("Heading2", "3.1 关键水力指标"));
    body.push_str(&table_caption("表 1 关键水力指标汇总"));
    body.push_str(&template_table(
        &[2000, 1100, 900, 1300, 1400, 2300],
        &[
            "指标名称",
            "数值",
            "单位",
            "关联元素",
            "时间/工况",
            "数据来源",
        ],
        &[
            "〔指标名称〕",
            "〔数值〕",
            "〔单位〕",
            "〔元素编号〕",
            "〔时刻〕",
            "〔数据来源〕",
        ],
        "table.key_metrics",
        &[
            "col.label",
            "col.value",
            "col.unit",
            "col.element_id",
            "col.time",
            "col.source",
        ],
    ));
    body.push_str(&styled_paragraph("Heading2", "3.2 主计算图"));
    body.push_str(&image_sdt(
        "figure.primary_chart",
        1,
        "PrimaryChart",
        "主计算图占位，由报告渲染器替换",
    ));
    body.push_str(&block_sdt(
        "figure.primary_chart.caption",
        "Caption",
        "图 1 主计算图",
    ));

    // 第 4 节
    body.push_str(&styled_paragraph("Heading1", "4 项目与规范规则筛查"));
    body.push_str(&styled_paragraph(
        "BodyText",
        "表中结果按本次运行的规则和阈值筛查。软件必检不代表规范强制性条文。请复核项目取值、待核条款及适用条件，缺测项不能判为合规。",
    ));
    body.push_str(&table_caption("表 2 项目与规范规则筛查"));
    body.push_str(&template_table(
        &[1800, 1300, 900, 1100, 1000, 900, 900, 1100],
        &[
            "规则名称",
            "筛查依据",
            "软件级别",
            "观测值",
            "阈值",
            "状态",
            "人工复核",
            "判定依据",
        ],
        &[
            "〔规则名称〕",
            "〔标准条款〕",
            "中",
            "〔观测值〕",
            "〔阈值〕",
            "〔状态〕",
            "是/否",
            "〔依据〕",
        ],
        "table.rule_checks",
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
    ));

    // 第 5 节
    body.push_str(&styled_paragraph("Heading1", "5 管材工程量与造价估算"));
    body.push_str(&styled_paragraph(
        "BodyText",
        "造价估算由价格库、管材规格工程量与计价完整度共同决定。未计价长度必须单独列示，不得将部分计价金额表述为完整工程造价。",
    ));
    body.push_str(&styled_paragraph("Heading2", "5.1 造价估算摘要"));
    body.push_str(&cost_summary_table());
    body.push_str(&labelled_sdt_paragraph(
        "Callout",
        "估算免责声明：",
        "cost.disclaimer",
        "〔说明价格库适用范围、未计价项、税费与施工条件等估算边界〕",
    ));
    body.push_str(&styled_paragraph("Heading2", "5.2 管材工程量汇总"));
    body.push_str(&table_caption("表 3 管材工程量与造价估算汇总"));
    body.push_str(&template_table(
        &[1450, 1350, 1200, 1600, 1700, 1700],
        &[
            "规格编号",
            "公称直径 DN",
            "数量",
            "长度（m）",
            "单价（元）",
            "小计（元）",
        ],
        &[
            "〔规格编号〕",
            "〔DN〕",
            "〔数量〕",
            "〔长度〕",
            "〔单价〕",
            "〔小计〕",
        ],
        "table.cost_summary",
        &[
            "col.spec_id",
            "col.dn",
            "col.count",
            "col.length",
            "col.unit_price",
            "col.subtotal",
        ],
    ));

    // 第 6 节
    body.push_str(&styled_paragraph("Heading1", "6 方案比选"));
    body.push_str(&block_sdt(
        "comparison.summary",
        "BodyText",
        "〔方案比选摘要：说明基准方案与目标方案的主要差异及结论边界〕",
    ));
    body.push_str(&styled_paragraph("Heading2", "6.1 造价与指标对比"));
    body.push_str(&comparison_cost_table());
    body.push_str(&labelled_sdt_paragraph(
        "Callout",
        "造价口径说明：",
        "comparison.cost_note",
        "〔说明造价差额的正负方向、计价完整度与不可比因素〕",
    ));
    body.push_str(&table_caption("表 4 方案比选关键指标对比"));
    body.push_str(&template_table(
        &[2600, 1000, 1800, 1800, 1800],
        &["指标名称", "单位", "基准方案", "目标方案", "变化量"],
        &[
            "〔指标名称〕",
            "〔单位〕",
            "〔基准值〕",
            "〔目标值〕",
            "〔变化量〕",
        ],
        "table.comparison_metrics",
        &[
            "col.label",
            "col.unit",
            "col.base",
            "col.target",
            "col.delta",
        ],
    ));
    body.push_str(&table_caption("表 5 方案比选规范状态变化"));
    body.push_str(&template_table(
        &[2200, 2400, 2200, 2200],
        &["规则编号", "标准条款", "基准状态", "目标状态"],
        &[
            "〔规则编号〕",
            "〔标准条款〕",
            "〔基准状态〕",
            "〔目标状态〕",
        ],
        "table.comparison_rules",
        &[
            "col.rule_id",
            "col.standard_clause",
            "col.base_status",
            "col.target_status",
        ],
    ));
    body.push_str(&styled_paragraph("Heading2", "6.2 方案对比图"));
    body.push_str(&image_sdt(
        "figure.comparison_chart",
        2,
        "ComparisonChart",
        "方案对比图占位，由报告渲染器替换",
    ));
    body.push_str(&block_sdt(
        "figure.comparison_chart.caption",
        "Caption",
        "图 2 方案比选图",
    ));

    // 第 7 节
    body.push_str(&styled_paragraph("Heading1", "7 工程证据溯源附录"));
    body.push_str(&styled_paragraph(
        "BodyText",
        "证据溯源表将报告中的展示值与原始值、运行记录、模型文档哈希及来源依据关联，支持对关键结论进行逐项复核。",
    ));
    body.push_str(&table_caption("表 6 工程证据溯源"));
    body.push_str(&template_table(
        &[1200, 1500, 1300, 1500, 3500],
        &["溯源编号", "指标或规则", "展示值", "原始值", "来源依据"],
        &[
            "T-001",
            "〔指标或规则〕",
            "〔展示值〕",
            "〔原始值〕",
            "〔场景、运行与模型文档依据〕",
        ],
        "table.evidence_traces",
        &[
            "col.trace_id",
            "col.target",
            "col.display_value",
            "col.raw_value",
            "col.source_basis",
        ],
    ));
    body.push_str(&styled_paragraph(
        "BodyText",
        "以上字段由 hydro-workbench 根据受控视图模型与证据链路自动填充；未提供的比选或造价信息以明确的缺省说明呈现。",
    ));

    let sect_pr = concat!(
        "<w:sectPr>",
        "<w:headerReference w:type=\"default\" r:id=\"rId3\"/>",
        "<w:footerReference w:type=\"default\" r:id=\"rId4\"/>",
        "<w:pgSz w:w=\"11906\" w:h=\"16838\"/>",
        "<w:pgMar w:top=\"1440\" w:right=\"1440\" w:bottom=\"1440\" w:left=\"1440\" w:header=\"851\" w:footer=\"992\" w:gutter=\"0\"/>",
        "<w:cols w:space=\"425\"/>",
        "<w:docGrid w:linePitch=\"312\"/>",
        "</w:sectPr>"
    );
    format!(
        "{}<w:document xmlns:w=\"{W_NS}\" xmlns:r=\"{R_NS}\" xmlns:wp=\"{WP_NS}\" xmlns:a=\"{A_NS}\" xmlns:pic=\"{PIC_NS}\"><w:body>{body}{sect_pr}</w:body></w:document>",
        xml_header()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn read_part(bytes: &[u8], name: &str) -> String {
        let mut archive = ZipArchive::new(Cursor::new(bytes)).expect("ZIP 应可读取");
        let mut entry = archive.by_name(name).expect("部件应存在");
        let mut text = String::new();
        entry.read_to_string(&mut text).expect("部件应为 UTF-8");
        text
    }

    fn read_part_bytes(bytes: &[u8], name: &str) -> Vec<u8> {
        let mut archive = ZipArchive::new(Cursor::new(bytes)).expect("ZIP 应可读取");
        let mut entry = archive.by_name(name).expect("部件应存在");
        let mut data = Vec::new();
        entry.read_to_end(&mut data).expect("二进制部件应可读取");
        data
    }

    fn repo_template_path() -> PathBuf {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let workspace_root = manifest_dir
            .parent()
            .and_then(Path::parent)
            .expect("CARGO_MANIFEST_DIR 应位于 crates/hydro-host 下");
        workspace_root
            .join("templates")
            .join("reports")
            .join("hydro-calc-book-template.docx")
    }

    #[test]
    fn default_template_bytes_validate_with_required_structure() {
        let bytes = build_default_template_docx_bytes().expect("默认母版应生成成功");
        assert!(bytes.starts_with(b"PK\x03\x04"));
        let tags = validate_template_docx(&bytes).expect("默认母版应通过校验");
        for required in REQUIRED_TEMPLATE_TAGS {
            assert!(tags.contains(*required), "缺少标签 {required}");
        }
        let document = read_part(&bytes, "word/document.xml");
        assert!(document.contains("<w:tblHeader/>"));
        assert!(document.contains("<w:cantSplit/>"));
        assert!(document.contains("w:pgSz w:w=\"11906\" w:h=\"16838\""));
        assert_eq!(document.matches("wp:docPr id=\"1\"").count(), 1);
        assert_eq!(document.matches("wp:docPr id=\"2\"").count(), 1);
        let header = read_part(&bytes, "word/header1.xml");
        assert!(header.contains("header.project_name"));
        assert!(header.contains("<w:pBdr>"));
        let footer = read_part(&bytes, "word/footer1.xml");
        assert!(footer.contains("PAGE"));
        assert!(footer.contains("NUMPAGES"));
        assert!(footer.contains("fldCharType=\"begin\""));
        assert!(footer.contains("fldCharType=\"separate\""));
        assert!(footer.contains("fldCharType=\"end\""));
        let png = read_part_bytes(&bytes, "word/media/placeholder_chart.png");
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let width: [u8; 4] = png[16..20].try_into().expect("PNG IHDR 宽度应为 4 字节");
        let height: [u8; 4] = png[20..24].try_into().expect("PNG IHDR 高度应为 4 字节");
        assert_eq!(
            (u32::from_be_bytes(width), u32::from_be_bytes(height)),
            (1600, 960)
        );
        let phys = png
            .windows(4)
            .position(|window| window == b"pHYs")
            .expect("占位 PNG 应包含 pHYs 块");
        assert_eq!(
            &png[phys + 4..phys + 12],
            &[0, 0, 0x2e, 0x23, 0, 0, 0x2e, 0x23]
        );
        assert_eq!(png[phys + 12], 1, "pHYs 单位应为米（300 DPI）");
    }

    #[test]
    fn repository_template_is_written_and_validates() {
        let path = repo_template_path();
        write_default_template_docx(&path).expect("仓内母版应落盘成功");
        let bytes = fs::read(&path).expect("仓内母版应可读取");
        let tags = validate_template_docx(&bytes).expect("仓内母版应通过校验");
        assert_eq!(
            tags,
            inspect_template_sdt_tags(&bytes).expect("标签应可扫描")
        );
        assert_eq!(
            tags.len(),
            REQUIRED_TEMPLATE_TAGS.len(),
            "母版应恰好包含约定的唯一标签集合"
        );
        for required in REQUIRED_TEMPLATE_TAGS {
            assert!(tags.contains(*required), "仓内母版缺少标签 {required}");
        }
        let document = read_part(&bytes, "word/document.xml");
        assert!(document.contains("<w:tblHeader/>"));
        assert!(document.contains("<w:cantSplit/>"));
        assert!(document.contains("软件必检不代表规范强制性条文"));
        let header = read_part(&bytes, "word/header1.xml");
        assert!(header.contains("header.project_name"));
        let footer = read_part(&bytes, "word/footer1.xml");
        assert!(footer.contains("NUMPAGES"));
    }

    #[test]
    fn invalid_zip_is_rejected() {
        assert!(matches!(
            validate_template_docx(b"not a zip"),
            Err(ReportError::InvalidTemplate(_))
        ));
    }

    #[test]
    fn write_default_template_rejects_unsafe_paths() {
        assert!(matches!(
            write_default_template_docx(Path::new("../escape.docx")),
            Err(ReportError::InvalidInput(_))
        ));
        let protected = PathBuf::from("safe")
            .join(crate::PROTECTED_PRIVATE_DIR)
            .join("template.docx");
        assert!(matches!(
            write_default_template_docx(&protected),
            Err(ReportError::InvalidInput(_))
        ));
    }
}
