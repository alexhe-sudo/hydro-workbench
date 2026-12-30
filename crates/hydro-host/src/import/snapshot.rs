//! Immutable source file snapshotting and content-addressed BLAKE3 blob storage.
//!
//! Guarantees that downstream parsing, auditing, and commit always operate on the exact
//! frozen byte snapshot captured at import time, never re-reading mutable user paths.

use crate::import::safety::{
    ImportError, ImportSafetyBudget, detect_and_validate_format, read_bounded, validate_source_path,
};
use hydro_domain::hydrograph::{SourceKind, SourceSnapshotMeta};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Frozen source file bytes paired with immutable metadata and content-addressed blob path.
#[derive(Debug, Clone)]
pub struct FrozenSourceSnapshot {
    pub meta: SourceSnapshotMeta,
    pub blob_path: PathBuf,
    pub bytes: Vec<u8>,
}

/// Reads a local source file under full path & size safety checks, computes its `blake3:` digest,
/// persists an immutable copy under `<workspace_root>/import_blobs/<hex>.bin`, and returns the
/// frozen snapshot metadata + raw bytes.
pub fn freeze_source_file(
    workspace_root: &Path,
    source_id: &str,
    path: &Path,
    allowed_root: Option<&Path>,
    current_total_bytes: u64,
    budget: &ImportSafetyBudget,
) -> Result<FrozenSourceSnapshot, ImportError> {
    let canonical = validate_source_path(path, allowed_root)?;
    let meta = fs::metadata(&canonical)
        .map_err(|e| ImportError::io(format!("读取源文件元数据失败: {e}")))?;
    let declared_len = meta.len();
    if declared_len > budget.max_single_file_bytes {
        return Err(ImportError::budget_exceeded(
            "IMPORT_SINGLE_FILE_TOO_LARGE",
            format!(
                "单源文件大小 {} 字节超出单文件上限 {} 字节",
                declared_len, budget.max_single_file_bytes
            ),
        ));
    }
    let remaining_total = budget.max_total_bytes.saturating_sub(current_total_bytes);
    if declared_len > remaining_total {
        return Err(ImportError::budget_exceeded(
            "IMPORT_TOTAL_SIZE_TOO_LARGE",
            format!(
                "导入总源体积将超出会话预算上限 {} 字节",
                budget.max_total_bytes
            ),
        ));
    }

    let mut file =
        File::open(&canonical).map_err(|e| ImportError::io(format!("打开源文件失败: {e}")))?;
    let mut read_limit = budget.max_single_file_bytes.min(remaining_total);
    let bytes = read_bounded(&mut file, &mut read_limit, "源文件")?;

    let filename = canonical
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("source")
        .to_owned();
    freeze_source_bytes(workspace_root, source_id, &filename, bytes, budget)
}

/// Content-addresses already-loaded bytes into `<workspace_root>/import_blobs/<hex>.bin`.
pub fn freeze_source_bytes(
    workspace_root: &Path,
    source_id: &str,
    filename: &str,
    bytes: Vec<u8>,
    budget: &ImportSafetyBudget,
) -> Result<FrozenSourceSnapshot, ImportError> {
    let byte_size = bytes.len() as u64;
    if byte_size > budget.max_single_file_bytes {
        return Err(ImportError::budget_exceeded(
            "IMPORT_SINGLE_FILE_TOO_LARGE",
            format!(
                "单源文件大小 {} 字节超出单文件上限 {} 字节",
                byte_size, budget.max_single_file_bytes
            ),
        ));
    }

    let kind = detect_and_validate_format(Path::new(filename), &bytes)?;
    let hex = blake3::hash(&bytes).to_hex().to_string();
    let content_blake3 = format!("blake3:{hex}");

    let blob_dir = workspace_root.join("import_blobs");
    fs::create_dir_all(&blob_dir)
        .map_err(|e| ImportError::io(format!("创建 import_blobs 目录失败: {e}")))?;
    let blob_path = blob_dir.join(format!("{hex}.bin"));
    if !blob_path.exists() {
        let tmp_path = blob_dir.join(format!("{hex}.{}.tmp", std::process::id()));
        {
            let mut tmp = File::create(&tmp_path)
                .map_err(|e| ImportError::io(format!("写入临时快照文件失败: {e}")))?;
            tmp.write_all(&bytes)
                .map_err(|e| ImportError::io(format!("写入快照字节失败: {e}")))?;
            tmp.sync_all()
                .map_err(|e| ImportError::io(format!("落盘快照字节失败: {e}")))?;
        }
        // Ignore AlreadyExists race from concurrent identical content writes
        if let Err(err) = fs::rename(&tmp_path, &blob_path) {
            if blob_path.exists() {
                let _ = fs::remove_file(&tmp_path);
            } else {
                let _ = fs::remove_file(&tmp_path);
                return Err(ImportError::io(format!("提交快照文件失败: {err}")));
            }
        }
    }

    let encoding = match kind {
        SourceKind::Xlsx => "OOXML-ZIP".to_owned(),
        _ if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) => "UTF-8-BOM".to_owned(),
        _ if std::str::from_utf8(&bytes).is_ok() => "UTF-8".to_owned(),
        _ => "UNKNOWN".to_owned(),
    };
    let parser_version = match kind {
        SourceKind::Dxf => crate::import::dxf::DXF_PARSER_VERSION.to_owned(),
        SourceKind::Xlsx => crate::import::xlsx::XLSX_PARSER_VERSION.to_owned(),
        SourceKind::Csv => crate::import::csv::CSV_PARSER_VERSION.to_owned(),
        SourceKind::GeoJson => crate::import::geojson::GEOJSON_PARSER_VERSION.to_owned(),
        SourceKind::Inp => "hydro-inp-v1".to_owned(),
        SourceKind::Standard => "hydro-std-v1".to_owned(),
    };

    let meta = SourceSnapshotMeta {
        source_id: source_id.to_owned(),
        filename: filename.to_owned(),
        kind,
        content_blake3,
        byte_size,
        encoding,
        parser_version,
        sheets: Vec::new(),
        entity_count: 0,
        unsupported_count: 0,
        warnings: Vec::new(),
    };

    Ok(FrozenSourceSnapshot {
        meta,
        blob_path,
        bytes,
    })
}
