//! Phase 0D2 safe multi-format engineering import parsers (ASCII DXF, XLSX, CSV, GeoJSON),
//! content-addressed source snapshotting, layer summarization, and HWG1 draft preview encoding.

pub mod csv;
pub mod dxf;
pub mod geojson;
pub mod mapping;
pub mod preview;
pub mod safety;
pub mod snapshot;
pub mod xlsx;

pub use mapping::{
    LayerSummaryItem, parse_source_to_raw, parse_source_to_raw_with_meter, summarize_import_layers,
};
pub use preview::encode_draft_geometry_hwg1;
pub use safety::{
    ExpandedMemoryMeter, ImportError, ImportSafetyBudget, detect_and_validate_format, read_bounded,
    validate_finite, validate_source_path, validate_xml_safety, validate_zip_entry_name,
};
pub use snapshot::{FrozenSourceSnapshot, freeze_source_bytes, freeze_source_file};
