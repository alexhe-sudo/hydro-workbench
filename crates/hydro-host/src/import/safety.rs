//! Input safety, configurable resource budgets, path/reparse-point validation,
//! magic-byte format detection, ZIP slip/bomb guards, and XML XXE/external-rel blocking.

use hydro_domain::hydrograph::{RawValue, SourceKind};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

/// Structured error returned by all Phase 0D2 import safety & parser routines.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ImportError {
    BadInput {
        code: String,
        message: String,
    },
    ForbiddenPath {
        code: String,
        message: String,
    },
    UnsupportedFormat {
        code: String,
        message: String,
        conversion_hint: String,
    },
    BudgetExceeded {
        code: String,
        message: String,
    },
    Io {
        code: String,
        message: String,
    },
}

impl ImportError {
    pub fn bad_input(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::BadInput {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn forbidden_path(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::ForbiddenPath {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn unsupported_format(
        code: impl Into<String>,
        message: impl Into<String>,
        conversion_hint: impl Into<String>,
    ) -> Self {
        Self::UnsupportedFormat {
            code: code.into(),
            message: message.into(),
            conversion_hint: conversion_hint.into(),
        }
    }

    pub fn budget_exceeded(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::BudgetExceeded {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn io(message: impl Into<String>) -> Self {
        Self::Io {
            code: "IMPORT_IO_ERROR".to_owned(),
            message: message.into(),
        }
    }

    /// Maps this error to its canonical Host REST HTTP status code.
    #[must_use]
    pub fn http_status(&self) -> u16 {
        match self {
            Self::BadInput { .. } | Self::UnsupportedFormat { .. } => 400,
            Self::ForbiddenPath { .. } => 403,
            Self::BudgetExceeded { .. } => 413,
            Self::Io { .. } => 500,
        }
    }

    #[must_use]
    pub fn code(&self) -> &str {
        match self {
            Self::BadInput { code, .. }
            | Self::ForbiddenPath { code, .. }
            | Self::UnsupportedFormat { code, .. }
            | Self::BudgetExceeded { code, .. }
            | Self::Io { code, .. } => code,
        }
    }
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadInput { code, message }
            | Self::ForbiddenPath { code, message }
            | Self::BudgetExceeded { code, message }
            | Self::Io { code, message } => write!(f, "[{code}] {message}"),
            Self::UnsupportedFormat {
                code,
                message,
                conversion_hint,
            } => write!(f, "[{code}] {message}。建议：{conversion_hint}"),
        }
    }
}

impl std::error::Error for ImportError {}

const DEFAULT_MAX_EXPANDED_BYTES: u64 = 256 * 1024 * 1024;
const DEFAULT_MAX_TOTAL_VERTICES: usize = 5_000_000;
const DEFAULT_MAX_TOTAL_CELLS: usize = 5_000_000;
const DEFAULT_MAX_JSON_NODES: usize = 1_000_000;

fn default_max_expanded_bytes() -> u64 {
    DEFAULT_MAX_EXPANDED_BYTES
}

fn default_max_json_nodes() -> usize {
    DEFAULT_MAX_JSON_NODES
}

fn default_max_total_vertices() -> usize {
    DEFAULT_MAX_TOTAL_VERTICES
}

fn default_max_total_cells() -> usize {
    DEFAULT_MAX_TOTAL_CELLS
}

/// Configurable resource protection budgets for multi-source engineering imports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportSafetyBudget {
    /// Maximum size of one raw source file (default: 256 MiB).
    pub max_single_file_bytes: u64,
    /// Maximum aggregate size of all sources in one import session (default: 512 MiB).
    pub max_total_bytes: u64,
    /// Maximum cumulative decompressed bytes across all entries in one `.xlsx` archive (default: 512 MiB).
    pub max_xlsx_uncompressed_bytes: u64,
    /// Maximum number of ZIP entries permitted in one `.xlsx` archive (default: 10,000).
    pub max_zip_entries: usize,
    /// Maximum byte length of a single text/cell/DXF-tag field (default: 64 KiB).
    pub max_field_bytes: usize,
    /// Maximum number of raw entities extracted in one parse pass (default: 1,000,000).
    pub max_entities: usize,
    /// Maximum recursion depth for DXF `BLOCK`/`INSERT` expansion (default: 16).
    pub max_block_depth: usize,
    /// Maximum page size for paginated issue queries (default: 500).
    pub max_page_size: usize,
    /// Maximum JSON container nesting depth for GeoJSON (default: 32).
    pub max_json_depth: usize,
    /// Maximum total JSON value/key nodes permitted in one GeoJSON document before DOM parsing (default: 1,000,000).
    #[serde(default = "default_max_json_nodes")]
    pub max_json_nodes: usize,
    /// Maximum vertices permitted per polyline / linestring entity (default: 100,000).
    pub max_vertices_per_entity: usize,
    /// Maximum cumulative expanded in-memory bytes across one parse or session (default: 128 MiB).
    #[serde(default = "default_max_expanded_bytes")]
    pub max_expanded_bytes: u64,
    /// Maximum cumulative expanded geometry vertices across one parse or session (default: 5,000,000).
    #[serde(default = "default_max_total_vertices")]
    pub max_total_vertices: usize,
    /// Maximum cumulative expanded tabular cells across one parse or session (default: 5,000,000).
    #[serde(default = "default_max_total_cells")]
    pub max_total_cells: usize,
}

impl Default for ImportSafetyBudget {
    fn default() -> Self {
        Self {
            max_single_file_bytes: 256 * 1024 * 1024,
            max_total_bytes: 512 * 1024 * 1024,
            max_xlsx_uncompressed_bytes: 512 * 1024 * 1024,
            max_zip_entries: 10_000,
            max_field_bytes: 64 * 1024,
            max_entities: 1_000_000,
            max_block_depth: 16,
            max_page_size: 500,
            max_json_depth: 32,
            max_json_nodes: DEFAULT_MAX_JSON_NODES,
            max_vertices_per_entity: 100_000,
            max_expanded_bytes: DEFAULT_MAX_EXPANDED_BYTES,
            max_total_vertices: DEFAULT_MAX_TOTAL_VERTICES,
            max_total_cells: DEFAULT_MAX_TOTAL_CELLS,
        }
    }
}

/// Unified cumulative memory/vertex/cell expansion meter shared across parser passes.
///
/// Enforces pre-allocation accounting against [`ImportSafetyBudget`] so crafted amplification
/// inputs (oversized CSV headers, nested DXF `BLOCK`/`INSERT` fan-out, XLSX shared-string or
/// sparse-row expansion, GeoJSON `MultiLineString` property duplication) fail deterministically
/// with `ImportError::BudgetExceeded { code: "EXPANDED_MEMORY_BUDGET_EXCEEDED", .. }` (HTTP 413).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpandedMemoryMeter {
    max_expanded_bytes: u64,
    max_total_vertices: usize,
    max_total_cells: usize,
    used_bytes: u64,
    used_vertices: usize,
    used_cells: usize,
}

impl ExpandedMemoryMeter {
    #[must_use]
    pub fn new(budget: &ImportSafetyBudget) -> Self {
        Self {
            max_expanded_bytes: budget.max_expanded_bytes,
            max_total_vertices: budget.max_total_vertices,
            max_total_cells: budget.max_total_cells,
            used_bytes: 0,
            used_vertices: 0,
            used_cells: 0,
        }
    }

    pub fn charge_bytes(&mut self, bytes: u64, context: &str) -> Result<(), ImportError> {
        let next = self.used_bytes.saturating_add(bytes);
        if next > self.max_expanded_bytes {
            return Err(ImportError::budget_exceeded(
                "EXPANDED_MEMORY_BUDGET_EXCEEDED",
                format!(
                    "{context} 展开内存超出累计安全预算（预计 {next} 字节 > 上限 {} 字节），已中止解析",
                    self.max_expanded_bytes
                ),
            ));
        }
        self.used_bytes = next;
        Ok(())
    }

    pub fn charge_vertices(&mut self, count: usize, context: &str) -> Result<(), ImportError> {
        let next = self.used_vertices.saturating_add(count);
        if next > self.max_total_vertices {
            return Err(ImportError::budget_exceeded(
                "EXPANDED_MEMORY_BUDGET_EXCEEDED",
                format!(
                    "{context} 累计展开顶点数超出安全预算（预计 {next} > 上限 {}），已中止解析",
                    self.max_total_vertices
                ),
            ));
        }
        self.used_vertices = next;
        Ok(())
    }

    pub fn charge_cells(&mut self, count: usize, context: &str) -> Result<(), ImportError> {
        let next = self.used_cells.saturating_add(count);
        if next > self.max_total_cells {
            return Err(ImportError::budget_exceeded(
                "EXPANDED_MEMORY_BUDGET_EXCEEDED",
                format!(
                    "{context} 累计展开单元格数超出安全预算（预计 {next} > 上限 {}），已中止解析",
                    self.max_total_cells
                ),
            ));
        }
        self.used_cells = next;
        Ok(())
    }

    #[must_use]
    pub fn used_bytes(&self) -> u64 {
        self.used_bytes
    }

    #[must_use]
    pub fn used_vertices(&self) -> usize {
        self.used_vertices
    }

    #[must_use]
    pub fn used_cells(&self) -> usize {
        self.used_cells
    }
}

pub(crate) fn estimate_raw_value_bytes(val: &RawValue) -> u64 {
    match val {
        RawValue::Null => 0,
        RawValue::Bool(_) => 1,
        RawValue::Number(_) => 8,
        RawValue::Text(s) => s.len() as u64,
        RawValue::Formula {
            expression,
            cached_text,
        } => (expression.len() + cached_text.as_deref().map_or(0, str::len)) as u64 + 32,
    }
}

/// Validates and canonicalizes a local source file path before reading bytes.
///
/// Enforces:
/// - Rejects empty paths, NUL bytes, and any path component matching `PROTECTED_PRIVATE_DIR` (`60-私密`).
/// - Rejects symlinks and Windows reparse points (`FILE_ATTRIBUTE_REPARSE_POINT = 0x0400`) on
///   both the target file and any intermediate directory under `allowed_root`.
/// - When `allowed_root` is provided, requires canonical target path to stay strictly inside it.
pub fn validate_source_path(
    path: &Path,
    allowed_root: Option<&Path>,
) -> Result<PathBuf, ImportError> {
    let raw_str = path.to_string_lossy();
    if raw_str.trim().is_empty() || raw_str.contains('\0') {
        return Err(ImportError::bad_input(
            "IMPORT_INVALID_PATH",
            "导入文件路径为空或包含非法字符",
        ));
    }

    if path_contains_private_dir(path) {
        return Err(ImportError::forbidden_path(
            "IMPORT_PRIVATE_DIR_FORBIDDEN",
            "禁止访问或导入受保护私密目录中的文件",
        ));
    }

    // Check symlink / reparse point on target path BEFORE following links via canonicalize().
    let sym_meta = fs::symlink_metadata(path).map_err(|_| {
        ImportError::bad_input(
            "IMPORT_FILE_NOT_FOUND",
            "目标导入文件不存在或无法读取元数据",
        )
    })?;
    if is_symlink_or_reparse(&sym_meta) {
        return Err(ImportError::forbidden_path(
            "IMPORT_REPARSE_POINT_FORBIDDEN",
            "禁止通过符号链接、目录联接点或 Windows 重解析点导入文件",
        ));
    }
    if !sym_meta.is_file() {
        return Err(ImportError::bad_input(
            "IMPORT_NOT_A_FILE",
            "导入目标必须是常规文件，不能是目录或设备节点",
        ));
    }

    // Inspect ancestor directories (up to allowed_root if given, else parent chain of path)
    // so directory junctions cannot smuggle files from protected directories.
    if let Some(root) = allowed_root {
        let mut cursor = path.parent();
        while let Some(dir) = cursor {
            if dir.as_os_str().is_empty() {
                break;
            }
            if let Ok(dmeta) = fs::symlink_metadata(dir)
                && is_symlink_or_reparse(&dmeta)
            {
                return Err(ImportError::forbidden_path(
                    "IMPORT_REPARSE_POINT_FORBIDDEN",
                    "文件路径包含符号链接或 Windows 重解析点目录，已安全拦截",
                ));
            }
            if dir == root {
                break;
            }
            cursor = dir.parent();
        }
    } else {
        // Even without an explicit allowed_root, inspect ancestors up to filesystem root.
        let mut cursor = path.parent();
        while let Some(dir) = cursor {
            if dir.as_os_str().is_empty() || dir.parent().is_none() {
                break;
            }
            if let Ok(dmeta) = fs::symlink_metadata(dir)
                && is_symlink_or_reparse(&dmeta)
            {
                return Err(ImportError::forbidden_path(
                    "IMPORT_REPARSE_POINT_FORBIDDEN",
                    "文件路径包含符号链接或 Windows 重解析点目录，已安全拦截",
                ));
            }
            cursor = dir.parent();
        }
    }

    let canonical =
        fs::canonicalize(path).map_err(|e| ImportError::io(format!("路径规范化失败: {e}")))?;

    if path_contains_private_dir(&canonical) {
        return Err(ImportError::forbidden_path(
            "IMPORT_PRIVATE_DIR_FORBIDDEN",
            "规范化后的路径落入受保护私密目录，已安全拦截",
        ));
    }

    if let Some(root) = allowed_root {
        let canon_root = fs::canonicalize(root).map_err(|_| {
            ImportError::forbidden_path("IMPORT_ROOT_INVALID", "允许的导入根目录无效或不存在")
        })?;
        if !canonical.starts_with(&canon_root) {
            return Err(ImportError::forbidden_path(
                "IMPORT_PATH_OUTSIDE_ROOT",
                "导入文件超出允许的目录边界，已安全拦截",
            ));
        }
    }

    Ok(canonical)
}

fn path_contains_private_dir(path: &Path) -> bool {
    path.components().any(|c| match c {
        Component::Normal(seg) => seg.to_string_lossy() == crate::PROTECTED_PRIVATE_DIR,
        _ => false,
    })
}

fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    false
}

/// Detects the source file format using magic bytes first (to catch misnamed DWG/XLS/Binary DXF),
/// then extension and structural markers, returning actionable Chinese conversion guides for
/// unsupported legacy/binary formats.
pub fn detect_and_validate_format(path: &Path, bytes: &[u8]) -> Result<SourceKind, ImportError> {
    if bytes.is_empty() {
        return Err(ImportError::bad_input(
            "IMPORT_EMPTY_FILE",
            "导入文件内容为空，无法解析",
        ));
    }

    // 1. Magic-byte rejection for unsupported binary formats (regardless of file extension)
    if bytes.len() >= 6
        && &bytes[..4] == b"AC10"
        && bytes[4].is_ascii_digit()
        && bytes[5].is_ascii_digit()
    {
        let ver = std::str::from_utf8(&bytes[..6]).unwrap_or("AC10xx");
        return Err(ImportError::unsupported_format(
            "IMPORT_UNSUPPORTED_DWG",
            format!("检测到 AutoCAD DWG 二进制格式（版本头 {ver}），0D2 不直接解析 DWG"),
            "请在 AutoCAD / 浩辰 CAD / 中望 CAD 或 ODA File Converter 中将图纸另存为 ASCII DXF（建议 R2010/R2013/R2018 ASCII DXF）后重新导入",
        ));
    }

    if bytes.starts_with(b"AutoCAD Binary DXF") {
        return Err(ImportError::unsupported_format(
            "IMPORT_UNSUPPORTED_BINARY_DXF",
            "检测到 AutoCAD 二进制 DXF 格式，0D2 仅支持文本 ASCII DXF",
            "请在 CAD 软件中执行「另存为」并选择 ASCII DXF（非 Binary DXF）格式后重新导入",
        ));
    }

    const OLE2_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
    if bytes.starts_with(&OLE2_MAGIC) {
        return Err(ImportError::unsupported_format(
            "IMPORT_UNSUPPORTED_LEGACY_XLS",
            "检测到旧版 Excel .xls（OLE2 复合文档）格式，0D2 不直接解析 .xls",
            "请在 Excel 或 WPS 中将该表格另存为现代 .xlsx 工作簿或 UTF-8 编码的 .csv 后重新导入",
        ));
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    const SHP_MAGIC: [u8; 4] = [0x00, 0x00, 0x27, 0x0A];
    if ext == "shp" || (bytes.len() >= 100 && bytes.starts_with(&SHP_MAGIC)) {
        return Err(ImportError::unsupported_format(
            "IMPORT_UNSUPPORTED_SHP",
            "检测到 Shapefile (.shp) 格式，0D2 首版不直接解析二进制 .shp",
            "请使用 QGIS 或 ogr2ogr -f GeoJSON 将 .shp 转换为 UTF-8 编码的 GeoJSON (.geojson) 后导入",
        ));
    }

    // 2. ZIP container -> XLSX
    let is_zip_magic = bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06");
    if ext == "xlsx" || ext == "xlsm" {
        if !is_zip_magic {
            return Err(ImportError::bad_input(
                "IMPORT_INVALID_XLSX_CONTAINER",
                "文件扩展名为 .xlsx，但缺少有效的 ZIP 容器文件头，可能已损坏或实为旧版 .xls",
            ));
        }
        return Ok(SourceKind::Xlsx);
    }
    if ext == "xls" {
        return Err(ImportError::unsupported_format(
            "IMPORT_UNSUPPORTED_LEGACY_XLS",
            "旧版 .xls 格式不受直接支持",
            "请在 Excel 或 WPS 中另存为 .xlsx 或 UTF-8 .csv 后导入",
        ));
    }
    if ext == "dwg" {
        return Err(ImportError::unsupported_format(
            "IMPORT_UNSUPPORTED_DWG",
            "DWG 二进制图纸不受直接支持",
            "请在 CAD 软件中另存为 ASCII DXF 后导入",
        ));
    }

    // 3. Explicit supported extensions
    match ext.as_str() {
        "dxf" => Ok(SourceKind::Dxf),
        "csv" | "tsv" => Ok(SourceKind::Csv),
        "geojson" | "json" => Ok(SourceKind::GeoJson),
        _ => {
            if is_zip_magic {
                return Ok(SourceKind::Xlsx);
            }
            // Content sniffing fallback for extensionless files
            if let Ok(text) = std::str::from_utf8(bytes) {
                let trimmed = text.trim_start_matches('\u{FEFF}').trim_start();
                if trimmed.starts_with('{')
                    && (trimmed.contains("\"FeatureCollection\"")
                        || trimmed.contains("\"Feature\"")
                        || trimmed.contains("\"LineString\"")
                        || trimmed.contains("\"Point\""))
                {
                    return Ok(SourceKind::GeoJson);
                }
                if trimmed.contains("SECTION") && trimmed.contains("ENTITIES") {
                    return Ok(SourceKind::Dxf);
                }
            }
            Err(ImportError::unsupported_format(
                "IMPORT_UNSUPPORTED_FORMAT",
                format!("无法识别的文件格式（扩展名 .{ext}）"),
                "请提供受支持的 ASCII DXF (.dxf)、Excel (.xlsx)、UTF-8 CSV (.csv) 或 GeoJSON (.geojson) 文件",
            ))
        }
    }
}

/// Validates a ZIP entry path against ZIP Slip traversal (`..`, absolute paths, Windows drive letters).
pub fn validate_zip_entry_name(name: &str) -> Result<(), ImportError> {
    if name.is_empty() || name.contains('\0') {
        return Err(ImportError::bad_input(
            "IMPORT_ZIP_INVALID_ENTRY",
            "ZIP 压缩包包含空路径或非法空字节条目",
        ));
    }
    if name.starts_with('/') || name.starts_with('\\') {
        return Err(ImportError::bad_input(
            "IMPORT_ZIP_SLIP",
            format!("检测到 ZIP 绝对路径条目（ZIP Slip 风险）：{name}"),
        ));
    }
    let bytes = name.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(ImportError::bad_input(
            "IMPORT_ZIP_SLIP",
            format!("检测到 ZIP 盘符绝对路径条目（ZIP Slip 风险）：{name}"),
        ));
    }
    for segment in name.split(['/', '\\']) {
        if segment == ".." {
            return Err(ImportError::bad_input(
                "IMPORT_ZIP_SLIP",
                format!("检测到 ZIP 目录穿越条目（..）：{name}"),
            ));
        }
    }
    Ok(())
}

/// Rejects XML payloads containing DTD / XXE declarations or external network/file relationships.
pub fn validate_xml_safety(xml_bytes: &[u8]) -> Result<(), ImportError> {
    let lower = String::from_utf8_lossy(xml_bytes).to_ascii_lowercase();
    if lower.contains("<!doctype") || lower.contains("<!entity") {
        return Err(ImportError::bad_input(
            "IMPORT_XML_XXE_BLOCKED",
            "检测到 XML <!DOCTYPE> 或 <!ENTITY> 声明（XXE 风险），已拒绝解析",
        ));
    }
    if lower.contains("targetmode=\"external\"") || lower.contains("targetmode='external'") {
        return Err(ImportError::bad_input(
            "IMPORT_XML_EXTERNAL_REL_BLOCKED",
            "检测到指向外部资源的 OOXML 关系（TargetMode=\"External\"），已拒绝解析",
        ));
    }
    for forbidden_target in [
        "target=\"http://",
        "target=\"https://",
        "target=\"file://",
        "target=\"ftp://",
        "target=\"\\\\",
        "target='http://",
        "target='https://",
        "target='file://",
        "target='ftp://",
        "target='\\\\",
    ] {
        if lower.contains(forbidden_target) {
            return Err(ImportError::bad_input(
                "IMPORT_XML_EXTERNAL_REL_BLOCKED",
                "检测到指向网络或外部本地路径的 XML 关系目标，已拒绝解析",
            ));
        }
    }
    Ok(())
}

/// Streams bytes from `reader` while enforcing a strict cumulative uncompressed byte budget.
/// Never trusts header-declared sizes (defends against ZIP bombs and growing files).
pub fn read_bounded<R: Read>(
    reader: &mut R,
    remaining_budget: &mut u64,
    context: &str,
) -> Result<Vec<u8>, ImportError> {
    let mut out = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| ImportError::io(format!("读取 {context} 失败: {e}")))?;
        if n == 0 {
            break;
        }
        let n_u64 = n as u64;
        if n_u64 > *remaining_budget {
            return Err(ImportError::budget_exceeded(
                "IMPORT_SIZE_BUDGET_EXCEEDED",
                format!("{context} 读取/解压体积超出安全预算上限，已中止防资源耗尽"),
            ));
        }
        *remaining_budget -= n_u64;
        out.extend_from_slice(&buf[..n]);
    }
    Ok(out)
}

/// Ensures a parsed engineering floating-point number is finite (rejects NaN / Inf).
pub fn validate_finite(value: f64, context: &str) -> Result<f64, ImportError> {
    if !value.is_finite() {
        return Err(ImportError::bad_input(
            "IMPORT_NON_FINITE_NUMBER",
            format!("{context} 包含非法非有限数值（NaN 或 Infinity）"),
        ));
    }
    Ok(value)
}
