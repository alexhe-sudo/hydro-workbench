//! Layer 1 of HydroGraph IR: immutable Raw Entity layer.
//!
//! Stores un-interpreted source primitives with full f64 coordinates, Z elevations,
//! polyline bulges, text insertion/rotation, block transform matrices, and explicit
//! `Unsupported` records so no potentially topology-affecting primitive is silently dropped.

use crate::hydrograph::identity::SourceEntityId;
use crate::hydrograph::source::SourceRef;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Point2D {
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Point3D {
    pub x: f64,
    pub y: f64,
    #[serde(default)]
    pub z: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PolylineVertex {
    pub x: f64,
    pub y: f64,
    #[serde(default)]
    pub z: Option<f64>,
    #[serde(default)]
    pub bulge: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BlockTransform2D {
    pub insert: Point3D,
    pub scale_x: f64,
    pub scale_y: f64,
    pub scale_z: f64,
    pub rotation_deg: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RawGeometry {
    Point {
        position: Point3D,
    },
    Line {
        start: Point3D,
        end: Point3D,
    },
    Polyline {
        vertices: Vec<PolylineVertex>,
        closed: bool,
    },
    Arc {
        center: Point3D,
        radius: f64,
        start_angle_deg: f64,
        end_angle_deg: f64,
    },
    Circle {
        center: Point3D,
        radius: f64,
    },
    Text {
        position: Point3D,
        content: String,
        height: Option<f64>,
        rotation_deg: f64,
    },
    BlockReference {
        block_name: String,
        transform: BlockTransform2D,
        attributes: BTreeMap<String, String>,
    },
    TabularRow,
    Unsupported {
        raw_type: String,
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum RawValue {
    Null,
    Bool(bool),
    Number(f64),
    Text(String),
    Formula {
        expression: String,
        cached_text: Option<String>,
    },
}

impl RawValue {
    #[must_use]
    pub fn as_non_empty_text(&self) -> Option<String> {
        match self {
            Self::Null => None,
            Self::Bool(b) => Some(b.to_string()),
            Self::Number(v) if v.is_finite() => Some(v.to_string()),
            Self::Number(_) => None,
            Self::Text(s) => {
                let t = s.trim();
                (!t.is_empty()).then(|| t.to_owned())
            }
            Self::Formula { .. } => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RawEntity {
    pub raw_id: SourceEntityId,
    pub source: SourceRef,
    pub layer: Option<String>,
    pub geometry: RawGeometry,
    #[serde(default)]
    pub attributes: BTreeMap<String, RawValue>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RawLayerSummary {
    pub layer_name: String,
    pub source_ids: Vec<String>,
    pub entity_count: u64,
    pub geometry_kinds: BTreeMap<String, u64>,
    pub sample_attributes: Vec<String>,
    pub sample_texts: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RawLayer {
    pub entities: Vec<RawEntity>,
}

impl RawLayer {
    #[must_use]
    pub fn summarize_layers(&self) -> Vec<RawLayerSummary> {
        let mut by_layer: BTreeMap<String, RawLayerSummary> = BTreeMap::new();
        for ent in &self.entities {
            let layer_name = ent
                .layer
                .clone()
                .unwrap_or_else(|| "<TABULAR_OR_DEFAULT>".to_owned());
            let entry = by_layer
                .entry(layer_name.clone())
                .or_insert_with(|| RawLayerSummary {
                    layer_name,
                    source_ids: Vec::new(),
                    entity_count: 0,
                    geometry_kinds: BTreeMap::new(),
                    sample_attributes: Vec::new(),
                    sample_texts: Vec::new(),
                });
            entry.entity_count += 1;
            if !entry.source_ids.contains(&ent.source.source_id) {
                entry.source_ids.push(ent.source.source_id.clone());
                entry.source_ids.sort();
            }
            let kind_label = match &ent.geometry {
                RawGeometry::Point { .. } => "point",
                RawGeometry::Line { .. } => "line",
                RawGeometry::Polyline { .. } => "polyline",
                RawGeometry::Arc { .. } => "arc",
                RawGeometry::Circle { .. } => "circle",
                RawGeometry::Text { content, .. } => {
                    if entry.sample_texts.len() < 8 && !entry.sample_texts.contains(content) {
                        entry.sample_texts.push(content.clone());
                    }
                    "text"
                }
                RawGeometry::BlockReference { .. } => "block_reference",
                RawGeometry::TabularRow => "tabular_row",
                RawGeometry::Unsupported { .. } => "unsupported",
            };
            *entry
                .geometry_kinds
                .entry(kind_label.to_owned())
                .or_insert(0) += 1;
            for key in ent.attributes.keys() {
                if !entry.sample_attributes.contains(key) && entry.sample_attributes.len() < 32 {
                    entry.sample_attributes.push(key.clone());
                }
            }
        }
        by_layer.into_values().collect()
    }
}
