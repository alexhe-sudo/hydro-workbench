//! Immutable source file fingerprint & fine-grained provenance locators.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Dxf,
    Xlsx,
    Csv,
    GeoJson,
    Inp,
    Standard,
}

#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SourceLocator {
    Dxf {
        layer: String,
        entity_type: String,
        handle: Option<String>,
        block_path: Vec<String>,
        byte_offset: u64,
        byte_len: u64,
    },
    Xlsx {
        sheet: String,
        cell_ref: String,
        row: u32,
        col: u32,
        column_name: Option<String>,
    },
    Csv {
        record_index: u64,
        line_start: u64,
        line_end: u64,
        column_name: Option<String>,
    },
    GeoJson {
        feature_index: u64,
        feature_id: Option<String>,
        json_pointer: String,
        sub_geometry_index: Option<u32>,
    },
    Inp {
        doc_hash: String,
        section: String,
        line_number: u64,
        field_index: Option<u32>,
    },
    Standard {
        pack_version: String,
        clause: String,
        page: Option<u32>,
        table_ref: Option<String>,
    },
}

/// Content-addressed provenance reference pointing to a specific frozen source version and locator.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
pub struct SourceRef {
    pub source_id: String,
    pub content_blake3: String,
    pub parser_version: String,
    pub locator: SourceLocator,
}

/// Frozen metadata for one imported source file snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SourceSnapshotMeta {
    pub source_id: String,
    pub filename: String,
    pub kind: SourceKind,
    pub content_blake3: String,
    pub byte_size: u64,
    pub encoding: String,
    pub parser_version: String,
    pub sheets: Vec<String>,
    pub entity_count: u64,
    pub unsupported_count: u64,
    pub warnings: Vec<String>,
}
