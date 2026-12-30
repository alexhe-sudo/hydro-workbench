//! RFC-4180 compliant CSV state-machine parser for HydroGraph Layer 1 (`RawLayer`).
//!
//! Features:
//! - Strict UTF-8 validation (with Chinese transcoding hint on GBK / invalid UTF-8).
//! - UTF-8 BOM handling, automatic `,` / `;` / `\t` delimiter detection.
//! - Quoted fields, escaped quotes (`""`), and embedded newlines with exact physical line ranges.
//! - Distinguishes empty cells (`RawValue::Null`) from explicit `"0"` (`RawValue::Text("0")`).

use crate::import::safety::{ExpandedMemoryMeter, ImportError, ImportSafetyBudget};
use hydro_domain::hydrograph::{
    RawEntity, RawGeometry, RawLayer, RawValue, SourceEntityId, SourceLocator, SourceRef,
    SourceSnapshotMeta,
};
use std::collections::BTreeMap;

pub const CSV_PARSER_VERSION: &str = "hydro-csv-rfc4180-v1";
const MAX_CSV_COLUMNS: usize = 4_096;
const MAX_CSV_ROW_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone)]
struct CsvRecord {
    fields: Vec<String>,
    line_start: u64,
    line_end: u64,
}

/// Parses UTF-8 CSV bytes into Layer 1 [`RawLayer`], preserving record index & physical line range.
pub fn parse_csv(
    meta: &mut SourceSnapshotMeta,
    bytes: &[u8],
    budget: &ImportSafetyBudget,
) -> Result<RawLayer, ImportError> {
    let mut meter = ExpandedMemoryMeter::new(budget);
    parse_csv_with_meter(meta, bytes, budget, &mut meter)
}

/// Parses UTF-8 CSV bytes into Layer 1 [`RawLayer`] while charging a shared [`ExpandedMemoryMeter`].
pub fn parse_csv_with_meter(
    meta: &mut SourceSnapshotMeta,
    bytes: &[u8],
    budget: &ImportSafetyBudget,
    meter: &mut ExpandedMemoryMeter,
) -> Result<RawLayer, ImportError> {
    let text = std::str::from_utf8(bytes).map_err(|_| {
        ImportError::bad_input(
            "IMPORT_CSV_INVALID_UTF8",
            "CSV 文件不是有效的 UTF-8 编码（可能为 GBK / ANSI），请使用 Excel / VS Code / 记事本另存为「UTF-8 CSV」后重新导入",
        )
    })?;

    let (has_bom, body) = match text.strip_prefix('\u{FEFF}') {
        Some(stripped) => (true, stripped),
        None => (false, text),
    };
    meta.encoding = if has_bom {
        "UTF-8-BOM".to_owned()
    } else {
        "UTF-8".to_owned()
    };

    let delimiter = detect_delimiter(body);
    let records = parse_rfc4180_records(body, delimiter, budget, meter)?;
    if records.is_empty() {
        return Err(ImportError::bad_input(
            "IMPORT_CSV_EMPTY",
            "CSV 文件不包含有效表头或数据行",
        ));
    }

    if records[0].fields.len() > MAX_CSV_COLUMNS {
        return Err(ImportError::budget_exceeded(
            "EXPANDED_MEMORY_BUDGET_EXCEEDED",
            format!(
                "CSV 表头列数 {} 超出安全上限 {MAX_CSV_COLUMNS}",
                records[0].fields.len()
            ),
        ));
    }

    let headers: Vec<String> = records[0]
        .fields
        .iter()
        .enumerate()
        .map(|(idx, h)| {
            let clean = h.trim();
            if clean.is_empty() {
                format!("col_{}", idx + 1)
            } else {
                clean.to_owned()
            }
        })
        .collect();

    let mut entities: Vec<RawEntity> = Vec::new();
    let layer_name = format!("csv:{}", meta.filename);
    let first_header_len = headers.first().map_or(0, String::len);
    let base_locator_bytes = (meta.source_id.len()
        + meta.content_blake3.len()
        + CSV_PARSER_VERSION.len()
        + layer_name.len()
        + first_header_len
        + 128) as u64;

    for (rec_idx, rec) in records.into_iter().skip(1).enumerate() {
        // Skip completely empty trailing lines
        if rec.fields.iter().all(|f| f.trim().is_empty()) {
            continue;
        }
        if entities.len() >= budget.max_entities {
            return Err(ImportError::budget_exceeded(
                "IMPORT_ENTITY_BUDGET_EXCEEDED",
                format!("CSV 数据行数量超出安全上限 {}", budget.max_entities),
            ));
        }

        // Pre-charge SourceLocator (including cloned first column header) + RawEntity shell BEFORE allocating.
        meter.charge_bytes(base_locator_bytes, "CSV 行定位信息与实体")?;

        let mut attributes: BTreeMap<String, RawValue> = BTreeMap::new();
        for (col_idx, header) in headers.iter().enumerate() {
            let trimmed = rec.fields.get(col_idx).map_or("", |raw| raw.trim());
            meter.charge_cells(1, "CSV 属性单元格")?;
            meter.charge_bytes((header.len() + trimmed.len() + 64) as u64, "CSV 属性键值")?;
            let val = if trimmed.is_empty() {
                RawValue::Null
            } else {
                RawValue::Text(trimmed.to_owned())
            };
            attributes.insert(header.clone(), val);
        }
        // Preserve any extra columns beyond header width
        for (col_idx, raw) in rec.fields.iter().enumerate().skip(headers.len()) {
            let col_name = format!("col_{}", col_idx + 1);
            let trimmed = raw.trim();
            meter.charge_cells(1, "CSV 扩展列属性单元格")?;
            meter.charge_bytes(
                (col_name.len() + trimmed.len() + 64) as u64,
                "CSV 扩展列属性键值",
            )?;
            let val = if trimmed.is_empty() {
                RawValue::Null
            } else {
                RawValue::Text(trimmed.to_owned())
            };
            attributes.insert(col_name, val);
        }

        let record_number = (rec_idx as u64) + 1;
        let raw_id = SourceEntityId::new(format!("{}-csv-{:06}", meta.source_id, record_number));
        entities.push(RawEntity {
            raw_id,
            source: SourceRef {
                source_id: meta.source_id.clone(),
                content_blake3: meta.content_blake3.clone(),
                parser_version: CSV_PARSER_VERSION.to_owned(),
                locator: SourceLocator::Csv {
                    record_index: record_number,
                    line_start: rec.line_start,
                    line_end: rec.line_end,
                    column_name: headers.first().cloned(),
                },
            },
            layer: Some(layer_name.clone()),
            geometry: RawGeometry::TabularRow,
            attributes,
        });
    }

    meta.parser_version = CSV_PARSER_VERSION.to_owned();
    meta.entity_count = entities.len() as u64;
    Ok(RawLayer { entities })
}

fn detect_delimiter(body: &str) -> u8 {
    let mut in_quotes = false;
    let mut commas = 0usize;
    let mut semis = 0usize;
    let mut tabs = 0usize;
    for &b in body.as_bytes() {
        if b == b'"' {
            in_quotes = !in_quotes;
        } else if !in_quotes {
            match b {
                b'\n' | b'\r' => {
                    if commas + semis + tabs > 0 {
                        break;
                    }
                }
                b',' => commas += 1,
                b';' => semis += 1,
                b'\t' => tabs += 1,
                _ => {}
            }
        }
    }
    if tabs > commas && tabs >= semis {
        b'\t'
    } else if semis > commas {
        b';'
    } else {
        b','
    }
}

fn parse_rfc4180_records(
    body: &str,
    delimiter: u8,
    budget: &ImportSafetyBudget,
    meter: &mut ExpandedMemoryMeter,
) -> Result<Vec<CsvRecord>, ImportError> {
    let bytes = body.as_bytes();
    let max_row_bytes = budget.max_expanded_bytes.min(MAX_CSV_ROW_BYTES);
    let mut records: Vec<CsvRecord> = Vec::new();
    let mut fields: Vec<String> = Vec::new();
    let mut field_buf: Vec<u8> = Vec::new();
    let mut row_bytes: u64 = 0;
    let mut in_quotes = false;
    let mut at_field_start = true;
    let mut line_no = 1u64;
    let mut record_line_start = 1u64;
    let mut i = 0usize;

    let push_parsed_field = |fields: &mut Vec<String>,
                             field_buf: &mut Vec<u8>,
                             row_bytes: &mut u64,
                             meter: &mut ExpandedMemoryMeter|
     -> Result<(), ImportError> {
        if fields.len() >= MAX_CSV_COLUMNS {
            return Err(ImportError::budget_exceeded(
                "EXPANDED_MEMORY_BUDGET_EXCEEDED",
                format!("CSV 单行列数超出安全上限 {MAX_CSV_COLUMNS}"),
            ));
        }
        let field_len = field_buf.len() as u64;
        *row_bytes = row_bytes.saturating_add(field_len);
        if *row_bytes > max_row_bytes {
            return Err(ImportError::budget_exceeded(
                "EXPANDED_MEMORY_BUDGET_EXCEEDED",
                format!("CSV 单行字段累计字节超出安全上限 {max_row_bytes} 字节"),
            ));
        }
        meter.charge_bytes(field_len + 24, "CSV 原始字段解析")?;
        fields.push(bytes_to_string(field_buf)?);
        Ok(())
    };

    while i < bytes.len() {
        let b = bytes[i];
        if in_quotes {
            if b == b'"' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                    push_field_byte(&mut field_buf, b'"', budget)?;
                    i += 2;
                    continue;
                }
                in_quotes = false;
                i += 1;
                continue;
            }
            if b == b'\r' {
                push_field_byte(&mut field_buf, b'\r', budget)?;
                if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                    push_field_byte(&mut field_buf, b'\n', budget)?;
                    i += 2;
                } else {
                    i += 1;
                }
                line_no += 1;
                continue;
            }
            if b == b'\n' {
                push_field_byte(&mut field_buf, b'\n', budget)?;
                line_no += 1;
                i += 1;
                continue;
            }
            push_field_byte(&mut field_buf, b, budget)?;
            i += 1;
        } else if at_field_start && b == b'"' {
            in_quotes = true;
            at_field_start = false;
            i += 1;
        } else if b == delimiter {
            push_parsed_field(&mut fields, &mut field_buf, &mut row_bytes, meter)?;
            at_field_start = true;
            i += 1;
        } else if b == b'\r' || b == b'\n' {
            let line_end = line_no;
            if b == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                i += 2;
            } else {
                i += 1;
            }
            push_parsed_field(&mut fields, &mut field_buf, &mut row_bytes, meter)?;
            meter.charge_bytes(32, "CSV 原始记录行")?;
            records.push(CsvRecord {
                fields: std::mem::take(&mut fields),
                line_start: record_line_start,
                line_end,
            });
            row_bytes = 0;
            line_no += 1;
            record_line_start = line_no;
            at_field_start = true;
        } else {
            at_field_start = false;
            push_field_byte(&mut field_buf, b, budget)?;
            i += 1;
        }
    }

    if in_quotes {
        return Err(ImportError::bad_input(
            "IMPORT_CSV_UNCLOSED_QUOTE",
            format!("CSV 第 {record_line_start} 行起存在未闭合双引号"),
        ));
    }

    if !fields.is_empty() || !field_buf.is_empty() {
        push_parsed_field(&mut fields, &mut field_buf, &mut row_bytes, meter)?;
        meter.charge_bytes(32, "CSV 原始记录行")?;
        records.push(CsvRecord {
            fields,
            line_start: record_line_start,
            line_end: line_no,
        });
    }

    Ok(records)
}

fn push_field_byte(
    buf: &mut Vec<u8>,
    b: u8,
    budget: &ImportSafetyBudget,
) -> Result<(), ImportError> {
    if buf.len() >= budget.max_field_bytes {
        return Err(ImportError::budget_exceeded(
            "IMPORT_FIELD_TOO_LARGE",
            format!("CSV 单字段长度超出安全上限 {} 字节", budget.max_field_bytes),
        ));
    }
    buf.push(b);
    Ok(())
}

fn bytes_to_string(buf: &mut Vec<u8>) -> Result<String, ImportError> {
    let taken = std::mem::take(buf);
    String::from_utf8(taken).map_err(|_| {
        ImportError::bad_input("IMPORT_CSV_INVALID_UTF8", "CSV 字段包含非法 UTF-8 字节")
    })
}
