//! Unified source-to-raw dispatcher and layer/column summary helper for the Import Wizard.

use crate::import::safety::{ExpandedMemoryMeter, ImportError, ImportSafetyBudget};
use hydro_domain::hydrograph::{LayerRole, RawLayer, SourceKind, SourceSnapshotMeta};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Layer summary item returned by `GET /api/v1/imports/:id/layers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerSummaryItem {
    pub layer_name: String,
    pub source_ids: Vec<String>,
    pub entity_count: u64,
    pub geometry_kinds: BTreeMap<String, u64>,
    pub suggested_role: LayerRole,
    pub sample_attributes: Vec<String>,
    pub sample_texts: Vec<String>,
}

/// Summarizes all raw layers with suggested [`LayerRole`] heuristics and returns
/// `(layer_summaries, all_available_column_names)` in deterministic sorted order.
#[must_use]
pub fn summarize_import_layers(raw: &RawLayer) -> (Vec<LayerSummaryItem>, Vec<String>) {
    let raw_summaries = raw.summarize_layers();
    let mut columns: BTreeSet<String> = BTreeSet::new();
    for ent in &raw.entities {
        for key in ent.attributes.keys() {
            columns.insert(key.clone());
        }
    }
    let items = raw_summaries
        .into_iter()
        .map(|s| {
            let suggested_role = suggest_layer_role(&s.layer_name, &s.geometry_kinds);
            LayerSummaryItem {
                layer_name: s.layer_name,
                source_ids: s.source_ids,
                entity_count: s.entity_count,
                geometry_kinds: s.geometry_kinds,
                suggested_role,
                sample_attributes: s.sample_attributes,
                sample_texts: s.sample_texts,
            }
        })
        .collect();
    (items, columns.into_iter().collect())
}

fn suggest_layer_role(layer_name: &str, geometry_kinds: &BTreeMap<String, u64>) -> LayerRole {
    let upper = layer_name.to_ascii_uppercase();
    let has_line = geometry_kinds.contains_key("line")
        || geometry_kinds.contains_key("polyline")
        || geometry_kinds.contains_key("arc");
    let has_point = geometry_kinds.contains_key("point")
        || geometry_kinds.contains_key("circle")
        || geometry_kinds.contains_key("block_reference");
    let has_text = geometry_kinds.contains_key("text");

    if upper.contains("TEXT")
        || upper.contains("LABEL")
        || upper.contains("ANNO")
        || layer_name.contains("标注")
        || layer_name.contains("文字")
        || (has_text && !has_line && !has_point)
    {
        return LayerRole::LabelText;
    }
    if upper.contains("OUTFALL") || layer_name.contains("排口") || layer_name.contains("排放口")
    {
        return LayerRole::Outfall;
    }
    if upper.contains("RESERVOIR")
        || upper.contains("SOURCE")
        || layer_name.contains("水源")
        || layer_name.contains("水库")
    {
        return LayerRole::ReservoirOrSource;
    }
    if upper.contains("STORAGE")
        || upper.contains("TANK")
        || layer_name.contains("调蓄")
        || layer_name.contains("水池")
    {
        return LayerRole::StorageOrTank;
    }
    if upper.contains("PUMP")
        || upper.contains("VALVE")
        || upper.contains("EQUIP")
        || layer_name.contains("泵")
        || layer_name.contains("阀")
    {
        return LayerRole::Equipment;
    }
    if upper.contains("SEWER")
        || upper.contains("STORM")
        || upper.contains("DRAIN")
        || upper.contains("CONDUIT")
        || layer_name.contains("污水")
        || layer_name.contains("雨水")
        || layer_name.contains("排水")
        || layer_name.contains("管渠")
    {
        if has_point && !has_line {
            return LayerRole::NodePoint;
        }
        return LayerRole::DrainageConduit;
    }
    if upper.contains("WATER")
        || upper.contains("PIPE")
        || layer_name.contains("给水")
        || layer_name.contains("供水")
        || layer_name.contains("水管")
    {
        if has_point && !has_line {
            return LayerRole::NodePoint;
        }
        return LayerRole::WaterPipe;
    }
    if upper.contains("NODE")
        || upper.contains("MANHOLE")
        || upper.contains("JUNCTION")
        || layer_name.contains("检查井")
        || layer_name.contains("节点")
        || layer_name.contains("井")
    {
        return LayerRole::NodePoint;
    }
    LayerRole::Unmapped
}

/// Dispatches frozen source bytes to the matching format parser (`DXF` / `XLSX` / `CSV` / `GeoJSON`).
pub fn parse_source_to_raw(
    meta: &mut SourceSnapshotMeta,
    bytes: &[u8],
    budget: &ImportSafetyBudget,
) -> Result<RawLayer, ImportError> {
    let mut meter = ExpandedMemoryMeter::new(budget);
    parse_source_to_raw_with_meter(meta, bytes, budget, &mut meter)
}

/// Dispatches frozen source bytes to the matching format parser while charging a caller-owned
/// [`ExpandedMemoryMeter`] so multi-source sessions share one cumulative expansion budget.
pub fn parse_source_to_raw_with_meter(
    meta: &mut SourceSnapshotMeta,
    bytes: &[u8],
    budget: &ImportSafetyBudget,
    meter: &mut ExpandedMemoryMeter,
) -> Result<RawLayer, ImportError> {
    match meta.kind {
        SourceKind::Dxf => crate::import::dxf::parse_dxf_with_meter(meta, bytes, budget, meter),
        SourceKind::Xlsx => crate::import::xlsx::parse_xlsx_with_meter(meta, bytes, budget, meter),
        SourceKind::Csv => crate::import::csv::parse_csv_with_meter(meta, bytes, budget, meter),
        SourceKind::GeoJson => {
            crate::import::geojson::parse_geojson_with_meter(meta, bytes, budget, meter)
        }
        SourceKind::Inp | SourceKind::Standard => Err(ImportError::unsupported_format(
            "IMPORT_SOURCE_KIND_UNSUPPORTED",
            format!("来源类型 {:?} 不通过清洗向导原始解析器处理", meta.kind),
            "INP 模型请使用现有直接导入入口；规范文档请使用知识库导入",
        )),
    }
}
