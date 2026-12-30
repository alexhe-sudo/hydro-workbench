//! Safe OOXML `.xlsx` parser built directly on `zip` + `quick-xml` with zero new dependencies.
//!
//! Security & domain guarantees:
//! - Rejects ZIP slip (`..` / absolute paths), ZIP entry count overflow, and streaming ZIP bombs.
//! - Rejects XML `<!DOCTYPE>` / `<!ENTITY>` (XXE) and external relationships (`http://` / `file://`).
//! - Never executes Excel formulas or macros: `<f>` cells are preserved as `RawValue::Formula`.
//! - Strictly distinguishes blank cells (`RawValue::Null`) from explicit numeric zero (`RawValue::Number(0.0)`).

use crate::import::safety::{
    ExpandedMemoryMeter, ImportError, ImportSafetyBudget, read_bounded, validate_finite,
    validate_xml_safety, validate_zip_entry_name,
};
use hydro_domain::hydrograph::{
    RawEntity, RawGeometry, RawLayer, RawValue, SourceEntityId, SourceLocator, SourceRef,
    SourceSnapshotMeta,
};
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use std::collections::BTreeMap;
use std::io::Cursor;
use zip::ZipArchive;

pub const XLSX_PARSER_VERSION: &str = "hydro-xlsx-ooxml-v1";

#[derive(Debug, Clone)]
struct SheetDescriptor {
    name: String,
    rel_id: String,
}

/// Parses an `.xlsx` byte buffer into Layer 1 [`RawLayer`], updating `meta.sheets`, counts, and warnings.
pub fn parse_xlsx(
    meta: &mut SourceSnapshotMeta,
    bytes: &[u8],
    budget: &ImportSafetyBudget,
) -> Result<RawLayer, ImportError> {
    let mut meter = ExpandedMemoryMeter::new(budget);
    parse_xlsx_with_meter(meta, bytes, budget, &mut meter)
}

/// Parses an `.xlsx` byte buffer into Layer 1 [`RawLayer`] while charging a shared [`ExpandedMemoryMeter`].
pub fn parse_xlsx_with_meter(
    meta: &mut SourceSnapshotMeta,
    bytes: &[u8],
    budget: &ImportSafetyBudget,
    meter: &mut ExpandedMemoryMeter,
) -> Result<RawLayer, ImportError> {
    let mut archive = ZipArchive::new(Cursor::new(bytes)).map_err(|e| {
        ImportError::bad_input(
            "IMPORT_XLSX_INVALID_ZIP",
            format!("无法打开 .xlsx ZIP 容器: {e}"),
        )
    })?;

    if archive.len() > budget.max_zip_entries {
        return Err(ImportError::budget_exceeded(
            "IMPORT_ZIP_TOO_MANY_ENTRIES",
            format!(
                ".xlsx 包含 {} 个压缩条目，超出安全上限 {}",
                archive.len(),
                budget.max_zip_entries
            ),
        ));
    }

    // First pass: validate EVERY entry path against ZIP slip and check for macros
    let mut has_vba_macro = false;
    let mut available_entries: Vec<String> = Vec::with_capacity(archive.len());
    for i in 0..archive.len() {
        let entry = archive.by_index(i).map_err(|e| {
            ImportError::bad_input("IMPORT_XLSX_ENTRY_ERROR", format!("读取 ZIP 条目失败: {e}"))
        })?;
        let name = entry.name().to_owned();
        validate_zip_entry_name(&name)?;
        if name.eq_ignore_ascii_case("xl/vbaProject.bin") {
            has_vba_macro = true;
        }
        available_entries.push(name);
    }

    if has_vba_macro {
        meta.warnings.push(
            "工作簿包含 VBA 宏部件 (xl/vbaProject.bin)，按安全红线已忽略且绝不执行宏代码".into(),
        );
    }

    let mut remaining_bytes = budget.max_xlsx_uncompressed_bytes;

    // Inspect root & workbook rels for external targets before reading sheets
    for rel_path in ["_rels/.rels", "xl/_rels/workbook.xml.rels"] {
        if let Some(actual) = find_entry_ci(&available_entries, rel_path) {
            let data = read_zip_part(&mut archive, actual, &mut remaining_bytes)?;
            validate_xml_safety(&data)?;
        }
    }

    let wb_entry = find_entry_ci(&available_entries, "xl/workbook.xml")
        .ok_or_else(|| {
            ImportError::bad_input("IMPORT_XLSX_MISSING_PART", ".xlsx 缺少 xl/workbook.xml")
        })?
        .to_owned();
    let workbook_bytes = read_zip_part(&mut archive, &wb_entry, &mut remaining_bytes)?;
    validate_xml_safety(&workbook_bytes)?;
    let sheets = parse_workbook_sheets(&workbook_bytes)?;
    if sheets.is_empty() {
        return Err(ImportError::bad_input(
            "IMPORT_XLSX_NO_SHEETS",
            ".xlsx 工作簿不包含任何工作表",
        ));
    }

    let rels_entry = find_entry_ci(&available_entries, "xl/_rels/workbook.xml.rels")
        .ok_or_else(|| {
            ImportError::bad_input(
                "IMPORT_XLSX_MISSING_PART",
                ".xlsx 缺少 xl/_rels/workbook.xml.rels",
            )
        })?
        .to_owned();
    let rels_bytes = read_zip_part(&mut archive, &rels_entry, &mut remaining_bytes)?;
    validate_xml_safety(&rels_bytes)?;
    let rel_targets = parse_rels_map(&rels_bytes)?;

    let shared_strings =
        if let Some(ss_entry) = find_entry_ci(&available_entries, "xl/sharedStrings.xml") {
            let ss_name = ss_entry.to_owned();
            let ss_bytes = read_zip_part(&mut archive, &ss_name, &mut remaining_bytes)?;
            validate_xml_safety(&ss_bytes)?;
            parse_shared_strings(&ss_bytes, budget, meter)?
        } else {
            Vec::new()
        };

    let mut entities: Vec<RawEntity> = Vec::new();
    let mut sheet_names: Vec<String> = Vec::with_capacity(sheets.len());
    let mut seq = 1u64;

    for sheet in &sheets {
        sheet_names.push(sheet.name.clone());
        let Some(target) = rel_targets.get(&sheet.rel_id) else {
            meta.warnings.push(format!(
                "工作表「{}」缺少关系映射 ({})",
                sheet.name, sheet.rel_id
            ));
            continue;
        };
        let normalized_part = normalize_xl_target(target)?;
        // Check worksheet-specific .rels if present (to block external hyperlinks/connections)
        if let Some((dir, file)) = normalized_part.rsplit_once('/') {
            let ws_rels = format!("{dir}/_rels/{file}.rels");
            if let Some(actual_rels) = find_entry_ci(&available_entries, &ws_rels) {
                let rels_name = actual_rels.to_owned();
                let ws_rels_bytes = read_zip_part(&mut archive, &rels_name, &mut remaining_bytes)?;
                validate_xml_safety(&ws_rels_bytes)?;
            }
        }

        let actual_ws = find_entry_ci(&available_entries, &normalized_part)
            .unwrap_or(&normalized_part)
            .to_owned();
        let ws_bytes = read_zip_part(&mut archive, &actual_ws, &mut remaining_bytes)?;
        validate_xml_safety(&ws_bytes)?;
        parse_worksheet(
            &sheet.name,
            &ws_bytes,
            &shared_strings,
            meta,
            &mut entities,
            &mut seq,
            budget,
            meter,
        )?;
    }

    meta.parser_version = XLSX_PARSER_VERSION.to_owned();
    meta.sheets = sheet_names;
    meta.entity_count = entities.len() as u64;
    Ok(RawLayer { entities })
}

fn find_entry_ci<'a>(entries: &'a [String], target: &str) -> Option<&'a str> {
    entries
        .iter()
        .find(|e| e.eq_ignore_ascii_case(target))
        .map(String::as_str)
}

fn read_zip_part(
    archive: &mut ZipArchive<Cursor<&[u8]>>,
    path: &str,
    remaining_bytes: &mut u64,
) -> Result<Vec<u8>, ImportError> {
    let mut file = archive.by_name(path).map_err(|_| {
        ImportError::bad_input(
            "IMPORT_XLSX_MISSING_PART",
            format!(".xlsx 缺少必要部件: {path}"),
        )
    })?;
    read_bounded(&mut file, remaining_bytes, path)
}

fn normalize_xl_target(target: &str) -> Result<String, ImportError> {
    let clean = target.trim().replace('\\', "/");
    validate_zip_entry_name(clean.trim_start_matches('/'))?;
    if let Some(stripped) = clean.strip_prefix('/') {
        Ok(stripped.to_owned())
    } else if clean.starts_with("xl/") {
        Ok(clean)
    } else {
        Ok(format!("xl/{clean}"))
    }
}

fn parse_workbook_sheets(xml: &[u8]) -> Result<Vec<SheetDescriptor>, ImportError> {
    let mut reader = Reader::from_reader(xml);
    reader.config_mut().trim_text(false);
    let mut buf = Vec::new();
    let mut sheets = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e) | Event::Empty(ref e)) => {
                if local_name(e.name().as_ref()) == b"sheet" {
                    let mut name = String::new();
                    let mut rel_id = String::new();
                    for attr in e.attributes().flatten() {
                        let k = attr.key.as_ref();
                        let val = attr
                            .unescape_value()
                            .map_err(|er| {
                                ImportError::bad_input(
                                    "IMPORT_XLSX_XML_ERROR",
                                    format!("属性解码失败: {er}"),
                                )
                            })?
                            .into_owned();
                        if k == b"name" {
                            name = val;
                        } else if local_name(k) == b"id" {
                            rel_id = val;
                        }
                    }
                    if !name.is_empty() && !rel_id.is_empty() {
                        sheets.push(SheetDescriptor { name, rel_id });
                    }
                }
            }
            Ok(Event::DocType(_)) => {
                return Err(ImportError::bad_input(
                    "IMPORT_XML_XXE_BLOCKED",
                    "workbook.xml 包含非法 DOCTYPE 声明",
                ));
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                return Err(ImportError::bad_input(
                    "IMPORT_XLSX_XML_ERROR",
                    format!("解析 workbook.xml 失败: {e}"),
                ));
            }
            _ => {}
        }
        buf.clear();
    }
    Ok(sheets)
}

fn parse_rels_map(xml: &[u8]) -> Result<BTreeMap<String, String>, ImportError> {
    let mut reader = Reader::from_reader(xml);
    let mut buf = Vec::new();
    let mut map = BTreeMap::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e) | Event::Empty(ref e)) => {
                if local_name(e.name().as_ref()) == b"Relationship" {
                    let mut id = String::new();
                    let mut target = String::new();
                    let mut mode = String::new();
                    for attr in e.attributes().flatten() {
                        let k = local_name(attr.key.as_ref());
                        let val = attr
                            .unescape_value()
                            .map_err(|er| {
                                ImportError::bad_input(
                                    "IMPORT_XLSX_XML_ERROR",
                                    format!("关系属性解码失败: {er}"),
                                )
                            })?
                            .into_owned();
                        match k {
                            b"Id" => id = val,
                            b"Target" => target = val,
                            b"TargetMode" => mode = val,
                            _ => {}
                        }
                    }
                    if mode.eq_ignore_ascii_case("External")
                        || target.to_ascii_lowercase().starts_with("http://")
                        || target.to_ascii_lowercase().starts_with("https://")
                        || target.to_ascii_lowercase().starts_with("file://")
                    {
                        return Err(ImportError::bad_input(
                            "IMPORT_XML_EXTERNAL_REL_BLOCKED",
                            "检测到外部关系目标，已阻断解析",
                        ));
                    }
                    if !id.is_empty() && !target.is_empty() {
                        map.insert(id, target);
                    }
                }
            }
            Ok(Event::DocType(_)) => {
                return Err(ImportError::bad_input(
                    "IMPORT_XML_XXE_BLOCKED",
                    "workbook.xml.rels 包含非法 DOCTYPE 声明",
                ));
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                return Err(ImportError::bad_input(
                    "IMPORT_XLSX_XML_ERROR",
                    format!("解析 workbook.xml.rels 失败: {e}"),
                ));
            }
            _ => {}
        }
        buf.clear();
    }
    Ok(map)
}

fn parse_shared_strings(
    xml: &[u8],
    budget: &ImportSafetyBudget,
    meter: &mut ExpandedMemoryMeter,
) -> Result<Vec<String>, ImportError> {
    let mut reader = Reader::from_reader(xml);
    reader.config_mut().trim_text(false);
    let mut buf = Vec::new();
    let mut strings = Vec::new();
    let mut in_si = false;
    let mut in_t = false;
    let mut current = String::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => match local_name(e.name().as_ref()) {
                b"si" => {
                    in_si = true;
                    current.clear();
                }
                b"t" if in_si => {
                    in_t = true;
                }
                _ => {}
            },
            Ok(Event::Empty(ref e)) => {
                if local_name(e.name().as_ref()) == b"si" {
                    meter.charge_bytes(24, "XLSX 共享字符串空条目")?;
                    strings.push(String::new());
                }
            }
            Ok(Event::Text(ref e)) if in_si && in_t => {
                let txt = e.unescape().map_err(|er| {
                    ImportError::bad_input(
                        "IMPORT_XLSX_XML_ERROR",
                        format!("共享字符串解码失败: {er}"),
                    )
                })?;
                if current.len() + txt.len() > budget.max_field_bytes {
                    return Err(ImportError::budget_exceeded(
                        "IMPORT_FIELD_TOO_LARGE",
                        format!(
                            "共享字符串长度超出单字段上限 {} 字节",
                            budget.max_field_bytes
                        ),
                    ));
                }
                meter.charge_bytes(txt.len() as u64, "XLSX 共享字符串展开")?;
                current.push_str(&txt);
            }
            Ok(Event::CData(ref e)) if in_si && in_t => {
                let txt = String::from_utf8_lossy(e.as_ref());
                if current.len() + txt.len() > budget.max_field_bytes {
                    return Err(ImportError::budget_exceeded(
                        "IMPORT_FIELD_TOO_LARGE",
                        format!(
                            "共享字符串 CDATA 长度超出上限 {} 字节",
                            budget.max_field_bytes
                        ),
                    ));
                }
                meter.charge_bytes(txt.len() as u64, "XLSX 共享字符串 CDATA 展开")?;
                current.push_str(&txt);
            }
            Ok(Event::End(ref e)) => match local_name(e.name().as_ref()) {
                b"t" => in_t = false,
                b"si" => {
                    in_si = false;
                    in_t = false;
                    meter.charge_bytes(24, "XLSX 共享字符串条目")?;
                    strings.push(std::mem::take(&mut current));
                }
                _ => {}
            },
            Ok(Event::DocType(_)) => {
                return Err(ImportError::bad_input(
                    "IMPORT_XML_XXE_BLOCKED",
                    "sharedStrings.xml 包含非法 DOCTYPE 声明",
                ));
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                return Err(ImportError::bad_input(
                    "IMPORT_XLSX_XML_ERROR",
                    format!("解析 sharedStrings.xml 失败: {e}"),
                ));
            }
            _ => {}
        }
        buf.clear();
    }
    Ok(strings)
}

#[derive(Debug, Clone)]
struct ParsedCell {
    cell_ref: String,
    col: u32,
    value: RawValue,
}

#[allow(clippy::too_many_arguments)]
fn parse_worksheet(
    sheet_name: &str,
    xml: &[u8],
    shared_strings: &[String],
    meta: &SourceSnapshotMeta,
    entities: &mut Vec<RawEntity>,
    seq: &mut u64,
    budget: &ImportSafetyBudget,
    meter: &mut ExpandedMemoryMeter,
) -> Result<(), ImportError> {
    let mut reader = Reader::from_reader(xml);
    reader.config_mut().trim_text(false);
    let mut buf = Vec::new();

    let mut rows: Vec<(u32, Vec<ParsedCell>)> = Vec::new();
    let mut cur_row_num = 0u32;
    let mut cur_row_cells: Vec<ParsedCell> = Vec::new();
    let mut in_row = false;

    let mut in_cell = false;
    let mut cell_ref = String::new();
    let mut cell_type = String::new();
    let mut cell_col = 0u32;
    let mut in_v = false;
    let mut in_f = false;
    let mut in_is_t = false;
    let mut v_text = String::new();
    let mut f_text = String::new();
    let mut is_text = String::new();
    let mut has_v = false;
    let mut has_f = false;
    let mut has_is = false;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => match local_name(e.name().as_ref()) {
                b"row" => {
                    in_row = true;
                    cur_row_cells.clear();
                    cur_row_num = get_attr(e, b"r")
                        .and_then(|s| s.parse::<u32>().ok())
                        .unwrap_or((rows.len() as u32) + 1);
                }
                b"c" if in_row => {
                    in_cell = true;
                    cell_ref = get_attr(e, b"r").unwrap_or_default();
                    cell_type = get_attr(e, b"t").unwrap_or_default();
                    cell_col =
                        parse_cell_col(&cell_ref).unwrap_or((cur_row_cells.len() as u32) + 1);
                    v_text.clear();
                    f_text.clear();
                    is_text.clear();
                    has_v = false;
                    has_f = false;
                    has_is = false;
                }
                b"v" if in_cell => {
                    in_v = true;
                    has_v = true;
                }
                b"f" if in_cell => {
                    in_f = true;
                    has_f = true;
                }
                b"t" if in_cell => {
                    in_is_t = true;
                    has_is = true;
                }
                _ => {}
            },
            Ok(Event::Empty(ref e)) => match local_name(e.name().as_ref()) {
                b"c" if in_row => {
                    let cref = get_attr(e, b"r").unwrap_or_default();
                    let ccol = parse_cell_col(&cref).unwrap_or((cur_row_cells.len() as u32) + 1);
                    meter.charge_cells(1, "XLSX 空单元格")?;
                    meter.charge_bytes(cref.len() as u64 + 48, "XLSX 行单元格缓存")?;
                    cur_row_cells.push(ParsedCell {
                        cell_ref: cref,
                        col: ccol,
                        value: RawValue::Null,
                    });
                }
                b"f" if in_cell => {
                    has_f = true;
                }
                _ => {}
            },
            Ok(Event::Text(ref e)) if in_cell => {
                let txt = e.unescape().map_err(|er| {
                    ImportError::bad_input(
                        "IMPORT_XLSX_XML_ERROR",
                        format!("单元格文本解码失败: {er}"),
                    )
                })?;
                if in_v {
                    check_field_budget(&v_text, &txt, budget)?;
                    v_text.push_str(&txt);
                } else if in_f {
                    check_field_budget(&f_text, &txt, budget)?;
                    f_text.push_str(&txt);
                } else if in_is_t {
                    check_field_budget(&is_text, &txt, budget)?;
                    is_text.push_str(&txt);
                }
            }
            Ok(Event::CData(ref e)) if in_cell => {
                let txt = String::from_utf8_lossy(e.as_ref());
                if in_v {
                    check_field_budget(&v_text, &txt, budget)?;
                    v_text.push_str(&txt);
                } else if in_f {
                    check_field_budget(&f_text, &txt, budget)?;
                    f_text.push_str(&txt);
                } else if in_is_t {
                    check_field_budget(&is_text, &txt, budget)?;
                    is_text.push_str(&txt);
                }
            }
            Ok(Event::End(ref e)) => match local_name(e.name().as_ref()) {
                b"v" => in_v = false,
                b"f" => in_f = false,
                b"t" => in_is_t = false,
                b"c" if in_cell => {
                    meter.charge_cells(1, "XLSX 单元格")?;
                    meter.charge_bytes(cell_ref.len() as u64 + 48, "XLSX 行单元格缓存")?;
                    let val = build_cell_value(
                        &cell_type,
                        has_f,
                        &f_text,
                        has_v,
                        &v_text,
                        has_is,
                        &is_text,
                        shared_strings,
                        sheet_name,
                        &cell_ref,
                        meter,
                    )?;
                    cur_row_cells.push(ParsedCell {
                        cell_ref: std::mem::take(&mut cell_ref),
                        col: cell_col,
                        value: val,
                    });
                    in_cell = false;
                }
                b"row" if in_row => {
                    in_row = false;
                    let has_any_non_null = cur_row_cells
                        .iter()
                        .any(|c| !matches!(c.value, RawValue::Null));
                    if has_any_non_null {
                        meter.charge_bytes(32, "XLSX 行容器")?;
                        rows.push((cur_row_num, std::mem::take(&mut cur_row_cells)));
                    }
                }
                _ => {}
            },
            Ok(Event::DocType(_)) => {
                return Err(ImportError::bad_input(
                    "IMPORT_XML_XXE_BLOCKED",
                    format!("工作表「{sheet_name}」包含非法 DOCTYPE 声明"),
                ));
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                return Err(ImportError::bad_input(
                    "IMPORT_XLSX_XML_ERROR",
                    format!("解析工作表「{sheet_name}」失败: {e}"),
                ));
            }
            _ => {}
        }
        buf.clear();
    }

    if rows.is_empty() {
        return Ok(());
    }

    // First non-empty row acts as column header map: col_index -> header_name
    let mut headers: BTreeMap<u32, String> = BTreeMap::new();
    for cell in &rows[0].1 {
        let name = cell
            .value
            .as_non_empty_text()
            .unwrap_or_else(|| format!("col_{}", cell.col));
        headers.insert(cell.col, name);
    }

    for (row_num, cells) in rows.into_iter().skip(1) {
        if entities.len() >= budget.max_entities {
            return Err(ImportError::budget_exceeded(
                "IMPORT_ENTITY_BUDGET_EXCEEDED",
                format!("Excel 行实体数量超出上限 {}", budget.max_entities),
            ));
        }

        let mut by_col: BTreeMap<u32, ParsedCell> = BTreeMap::new();
        for c in cells {
            by_col.insert(c.col, c);
        }

        let mut attributes: BTreeMap<String, RawValue> = BTreeMap::new();
        let mut anchor_cell_ref = format!("A{row_num}");
        let mut anchor_col = 1u32;
        let mut anchor_col_name: Option<String> = None;

        for (&col, header) in &headers {
            if let Some(cell) = by_col.remove(&col) {
                meter.charge_bytes((header.len() + 64) as u64, "XLSX 行属性列名")?;
                if anchor_col_name.is_none() {
                    if !cell.cell_ref.is_empty() {
                        anchor_cell_ref = cell.cell_ref.clone();
                    }
                    anchor_col = col;
                    anchor_col_name = Some(header.clone());
                }
                attributes.insert(header.clone(), cell.value);
            } else {
                // Explicitly record blank cell as RawValue::Null (never 0.0!)
                meter.charge_cells(1, "XLSX 稀疏空白单元格展开")?;
                meter.charge_bytes((header.len() + 64) as u64, "XLSX 稀疏空白属性列名")?;
                attributes.insert(header.clone(), RawValue::Null);
            }
        }
        for (col, cell) in by_col {
            let col_key = format!("col_{col}");
            meter.charge_bytes((col_key.len() + 64) as u64, "XLSX 扩展列属性名")?;
            attributes.insert(col_key, cell.value);
        }

        let locator_bytes = (meta.source_id.len()
            + meta.content_blake3.len()
            + XLSX_PARSER_VERSION.len()
            + sheet_name.len() * 2
            + anchor_cell_ref.len()
            + anchor_col_name.as_deref().map_or(0, str::len)
            + 128) as u64;
        meter.charge_bytes(locator_bytes, "XLSX 行实体与定位信息")?;

        let raw_id = SourceEntityId::new(format!("{}-xlsx-{:06}", meta.source_id, *seq));
        *seq += 1;
        entities.push(RawEntity {
            raw_id,
            source: SourceRef {
                source_id: meta.source_id.clone(),
                content_blake3: meta.content_blake3.clone(),
                parser_version: XLSX_PARSER_VERSION.to_owned(),
                locator: SourceLocator::Xlsx {
                    sheet: sheet_name.to_owned(),
                    cell_ref: anchor_cell_ref,
                    row: row_num,
                    col: anchor_col,
                    column_name: anchor_col_name,
                },
            },
            layer: Some(format!("xlsx:{sheet_name}")),
            geometry: RawGeometry::TabularRow,
            attributes,
        });
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn build_cell_value(
    cell_type: &str,
    has_f: bool,
    f_text: &str,
    has_v: bool,
    v_text: &str,
    has_is: bool,
    is_text: &str,
    shared_strings: &[String],
    sheet_name: &str,
    cell_ref: &str,
    meter: &mut ExpandedMemoryMeter,
) -> Result<RawValue, ImportError> {
    // Formula cells are NEVER evaluated (0D2 security & semantics redline).
    if has_f {
        let f_trimmed = f_text.trim();
        let v_trimmed = if has_v { v_text.trim() } else { "" };
        meter.charge_bytes(
            (f_trimmed.len() + v_trimmed.len() + 32) as u64,
            "XLSX 公式单元格展开",
        )?;
        let cached = if !v_trimmed.is_empty() {
            Some(v_trimmed.to_owned())
        } else {
            None
        };
        return Ok(RawValue::Formula {
            expression: f_trimmed.to_owned(),
            cached_text: cached,
        });
    }

    match cell_type {
        "s" => {
            if !has_v || v_text.trim().is_empty() {
                return Ok(RawValue::Null);
            }
            let idx: usize = v_text.trim().parse().map_err(|_| {
                ImportError::bad_input(
                    "IMPORT_XLSX_BAD_SST_INDEX",
                    format!("工作表「{sheet_name}」单元格 {cell_ref} 共享字符串索引非法"),
                )
            })?;
            let s = shared_strings.get(idx).ok_or_else(|| {
                ImportError::bad_input(
                    "IMPORT_XLSX_SST_OUT_OF_RANGE",
                    format!("工作表「{sheet_name}」单元格 {cell_ref} 共享字符串索引 {idx} 越界"),
                )
            })?;
            if s.trim().is_empty() {
                Ok(RawValue::Null)
            } else {
                meter.charge_bytes(s.len() as u64, "XLSX 共享字符串引用展开")?;
                Ok(RawValue::Text(s.clone()))
            }
        }
        "inlineStr" => {
            if !has_is || is_text.trim().is_empty() {
                Ok(RawValue::Null)
            } else {
                meter.charge_bytes(is_text.len() as u64, "XLSX 内联字符串单元格")?;
                Ok(RawValue::Text(is_text.to_owned()))
            }
        }
        "b" => match v_text.trim() {
            "1" | "true" | "TRUE" => Ok(RawValue::Bool(true)),
            "0" | "false" | "FALSE" => Ok(RawValue::Bool(false)),
            _ => Ok(RawValue::Null),
        },
        "str" | "e" => {
            if !has_v || v_text.trim().is_empty() {
                Ok(RawValue::Null)
            } else {
                meter.charge_bytes(v_text.len() as u64, "XLSX 字符串单元格")?;
                Ok(RawValue::Text(v_text.to_owned()))
            }
        }
        _ => {
            // Default numeric cell: distinguish empty (Null) vs explicit 0 (Number(0.0))!
            if !has_v || v_text.trim().is_empty() {
                return Ok(RawValue::Null);
            }
            let trimmed = v_text.trim();
            if let Ok(num) = trimmed.parse::<f64>() {
                let clean = validate_finite(num, &format!("{sheet_name}!{cell_ref}"))?;
                meter.charge_bytes(8, "XLSX 数值单元格")?;
                Ok(RawValue::Number(clean))
            } else {
                meter.charge_bytes(trimmed.len() as u64, "XLSX 文本单元格")?;
                Ok(RawValue::Text(trimmed.to_owned()))
            }
        }
    }
}

fn check_field_budget(
    existing: &str,
    add: &str,
    budget: &ImportSafetyBudget,
) -> Result<(), ImportError> {
    if existing.len().saturating_add(add.len()) > budget.max_field_bytes {
        return Err(ImportError::budget_exceeded(
            "IMPORT_FIELD_TOO_LARGE",
            format!(
                "Excel 单元格文本长度超出单字段上限 {} 字节",
                budget.max_field_bytes
            ),
        ));
    }
    Ok(())
}

fn get_attr(e: &BytesStart<'_>, target: &[u8]) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == target {
            return attr.unescape_value().ok().map(|s| s.into_owned());
        }
    }
    None
}

fn local_name(raw: &[u8]) -> &[u8] {
    raw.rsplit(|&b| b == b':').next().unwrap_or(raw)
}

fn parse_cell_col(cell_ref: &str) -> Option<u32> {
    let mut col: u32 = 0;
    let mut saw_alpha = false;
    for b in cell_ref.bytes() {
        if b.is_ascii_alphabetic() {
            saw_alpha = true;
            let digit = (b.to_ascii_uppercase() - b'A') as u32 + 1;
            col = col.checked_mul(26)?.checked_add(digit)?;
        } else {
            break;
        }
    }
    saw_alpha.then_some(col)
}
