//! Layer 2 of HydroGraph IR: Semantic Mapping layer.
//!
//! Preserves explicit `FieldValue<T>` distinction across `Missing`, `Known`, `Invalid`, and
//! `Conflict` (never silently coercing missing values to `0`), parses domestic pipe diameter
//! notations without confusing DN / De / Phi / inner bore, and tracks full `SourceRef` lineage.

use crate::catalog::{Material, PipeCatalog};
use crate::hydrograph::crs::{CrsDefinition, LengthUnit, source_to_engineering_m};
use crate::hydrograph::identity::{EngineElementId, ObjectUid, SourceEntityId, derive_object_uid};
use crate::hydrograph::raw::{Point2D, PolylineVertex, RawEntity, RawGeometry, RawLayer};
use crate::hydrograph::source::{SourceLocator, SourceRef};
use crate::model::{ModelKind, Shape};
use crate::units::LinkOffsets;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ValueOrigin {
    Source,
    Parsed,
    Derived,
    EngineerConfirmed,
    ExplicitDefault,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum FieldValue<T> {
    Missing,
    Known { value: T },
    Invalid { raw: String, reason: String },
    Conflict { candidates: Vec<T> },
}

impl<T> FieldValue<T> {
    #[must_use]
    pub fn known(&self) -> Option<&T> {
        match self {
            Self::Known { value } => Some(value),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_missing(&self) -> bool {
        matches!(self, Self::Missing)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SourcedField<T> {
    pub value: FieldValue<T>,
    #[serde(default)]
    pub sources: Vec<SourceRef>,
    pub origin: ValueOrigin,
    pub confirmed: bool,
}

impl<T> SourcedField<T> {
    #[must_use]
    pub fn missing() -> Self {
        Self {
            value: FieldValue::Missing,
            sources: Vec::new(),
            origin: ValueOrigin::Source,
            confirmed: false,
        }
    }

    #[must_use]
    pub fn known(value: T, source: SourceRef, origin: ValueOrigin) -> Self {
        Self {
            value: FieldValue::Known { value },
            sources: vec![source],
            origin,
            confirmed: origin == ValueOrigin::EngineerConfirmed,
        }
    }

    #[must_use]
    pub fn invalid(raw: String, reason: String, source: SourceRef) -> Self {
        Self {
            value: FieldValue::Invalid { raw, reason },
            sources: vec![source],
            origin: ValueOrigin::Parsed,
            confirmed: false,
        }
    }
}

impl<T> Default for SourcedField<T> {
    fn default() -> Self {
        Self::missing()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CrossSectionSpec {
    pub shape: Shape,
    pub geom1_m: f64,
    pub geom2_m: Option<f64>,
    pub geom3: Option<f64>,
    pub geom4: Option<f64>,
    pub barrels: Option<u32>,
    pub raw_text: String,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum DiameterConvention {
    NominalDn,
    OuterDe,
    OuterWithWall,
    InnerBore,
    AmbiguousPhiOrD,
    BareNumber,
}

/// Structured pipe diameter parsing result preserving nominal, outer, wall, inner bore, and ambiguity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ParsedDiameter {
    pub raw_text: String,
    pub convention: DiameterConvention,
    pub nominal_dn_mm: Option<u32>,
    pub outer_diameter_mm: Option<f64>,
    pub wall_thickness_mm: Option<f64>,
    pub inner_diameter_mm: Option<f64>,
    pub material_hint: Option<Material>,
    pub spec_series: Option<String>,
    pub requires_confirmation: bool,
    pub note: String,
}

/// Parses domestic & SI pipe diameter texts (`DN300`, `D300`, `Φ300`, `De315`, `外径315×18.7`,
/// `内径277.6`, `0.3 m`, `300 mm`) WITHOUT silently conflating DN / De / Φ into one inner bore.
#[must_use]
pub fn parse_diameter_text(raw: &str, catalog: &PipeCatalog) -> Option<ParsedDiameter> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = trimmed
        .replace(['×', 'x', 'X', '*'], "x")
        .replace(['φ', 'Φ', '∅'], "PHI");
    let upper = normalized.to_ascii_uppercase();

    // Case 1: Explicit inner diameter ("内径277.6" / "ID277.6")
    if let Some(rest) = normalized
        .strip_prefix("内径")
        .or_else(|| upper.strip_prefix("ID"))
    {
        let (val_mm, unit_note) = parse_mm_value(rest)?;
        return Some(ParsedDiameter {
            raw_text: trimmed.to_owned(),
            convention: DiameterConvention::InnerBore,
            nominal_dn_mm: None,
            outer_diameter_mm: None,
            wall_thickness_mm: None,
            inner_diameter_mm: Some(val_mm),
            material_hint: None,
            spec_series: None,
            requires_confirmation: false,
            note: format!("显式水力内径 ({unit_note})"),
        });
    }

    // Case 2: Outer diameter with wall thickness ("外径315x18.7" / "De315x18.7" / "OD315x18.7")
    let od_rest = normalized
        .strip_prefix("外径")
        .or_else(|| upper.strip_prefix("DE"))
        .or_else(|| upper.strip_prefix("OD"));
    if let Some(rest) = od_rest {
        let rest_clean = rest.trim().trim_start_matches([':', '：', '=']);
        if let Some((od_part, wall_part)) = rest_clean.split_once('x') {
            let (od_mm, _) = parse_mm_value(od_part)?;
            let (wall_mm, _) = parse_mm_value(wall_part)?;
            let id_mm = od_mm - 2.0 * wall_mm;
            if id_mm <= 0.0 {
                return None;
            }
            return Some(ParsedDiameter {
                raw_text: trimmed.to_owned(),
                convention: DiameterConvention::OuterWithWall,
                nominal_dn_mm: None,
                outer_diameter_mm: Some(od_mm),
                wall_thickness_mm: Some(wall_mm),
                inner_diameter_mm: Some(id_mm),
                material_hint: Some(Material::Pe100),
                spec_series: None,
                requires_confirmation: false,
                note: format!("由外径 {od_mm:.1} mm 与壁厚 {wall_mm:.1} mm 推导内径 {id_mm:.1} mm"),
            });
        }
        let (od_mm, _) = parse_mm_value(rest_clean)?;
        // De315 alone: look up PE100-SDR17 catalog if exact outer diameter exists, STILL require confirmation
        // because SDR series / wall thickness is unstated!
        let matched = catalog.all().iter().find(|s| {
            s.outer_diameter_mm
                .is_some_and(|o| (o.0 - od_mm).abs() < 0.5)
        });
        return Some(ParsedDiameter {
            raw_text: trimmed.to_owned(),
            convention: DiameterConvention::OuterDe,
            nominal_dn_mm: matched.map(|s| s.nominal_dn_mm.0),
            outer_diameter_mm: Some(od_mm),
            wall_thickness_mm: matched.and_then(|s| s.wall_thickness_mm.map(|w| w.0)),
            inner_diameter_mm: matched.map(|s| s.inner_diameter_mm.0),
            material_hint: matched.map(|s| s.material),
            spec_series: matched.map(|s| s.series.clone()),
            requires_confirmation: true,
            note: "De 外径未注明壁厚/SDR，不得无条件等同水力内径，需工程师确认管材规格".into(),
        });
    }

    // Case 3: Nominal DN ("DN300")
    if let Some(rest) = upper.strip_prefix("DN") {
        let (dn_mm, _) = parse_mm_value(rest)?;
        let dn_u32 = dn_mm.round() as u32;
        return Some(ParsedDiameter {
            raw_text: trimmed.to_owned(),
            convention: DiameterConvention::NominalDn,
            nominal_dn_mm: Some(dn_u32),
            outer_diameter_mm: None,
            wall_thickness_mm: None,
            inner_diameter_mm: None,
            material_hint: None,
            spec_series: None,
            requires_confirmation: true,
            note: format!("公称直径 DN{dn_u32} 未指定管材壁厚，需确认采用名义口径或标准内径"),
        });
    }

    // Case 4: Ambiguous D / Φ ("D300", "Φ300")
    if let Some(rest) = upper
        .strip_prefix("PHI")
        .or_else(|| upper.strip_prefix('D'))
    {
        let (val_mm, _) = parse_mm_value(rest)?;
        return Some(ParsedDiameter {
            raw_text: trimmed.to_owned(),
            convention: DiameterConvention::AmbiguousPhiOrD,
            nominal_dn_mm: Some(val_mm.round() as u32),
            outer_diameter_mm: None,
            wall_thickness_mm: None,
            inner_diameter_mm: None,
            material_hint: None,
            spec_series: None,
            requires_confirmation: true,
            note: "D/Φ 标注在不同制图规范中可能表示内径、公称径或外径，需工程师确认语义".into(),
        });
    }

    // Case 5: Bare number with optional unit ("0.3 m", "300 mm", "300")
    let (val_mm, unit_note) = parse_mm_value(&normalized)?;
    Some(ParsedDiameter {
        raw_text: trimmed.to_owned(),
        convention: DiameterConvention::BareNumber,
        nominal_dn_mm: Some(val_mm.round() as u32),
        outer_diameter_mm: None,
        wall_thickness_mm: None,
        inner_diameter_mm: Some(val_mm),
        material_hint: None,
        spec_series: None,
        requires_confirmation: unit_note == "无单位纯数字",
        note: format!("数值管径解析 ({unit_note})"),
    })
}

fn parse_mm_value(input: &str) -> Option<(f64, &'static str)> {
    let s = input.trim().trim_start_matches([':', '：', '=']);
    let lower = s.to_ascii_lowercase();
    if let Some(num) = lower.strip_suffix("mm") {
        let v: f64 = num.trim().parse().ok()?;
        return (v.is_finite() && v > 0.0).then_some((v, "mm"));
    }
    if let Some(num) = lower.strip_suffix("cm") {
        let v: f64 = num.trim().parse().ok()?;
        return (v.is_finite() && v > 0.0).then_some((v * 10.0, "cm"));
    }
    if let Some(num) = lower.strip_suffix('m') {
        let v: f64 = num.trim().parse().ok()?;
        return (v.is_finite() && v > 0.0).then_some((v * 1000.0, "m"));
    }
    if let Some(num) = lower.strip_suffix("in") {
        let v: f64 = num.trim().parse().ok()?;
        return (v.is_finite() && v > 0.0).then_some((v * 25.4, "in"));
    }
    // Extract leading numeric token
    let num_str: String = s
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let v: f64 = num_str.parse().ok()?;
    (v.is_finite() && v > 0.0).then_some((v, "无单位纯数字"))
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum SemanticNodeKind {
    Junction,
    Reservoir,
    Tank,
    Outfall,
    Storage,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum SemanticLinkKind {
    Pipe,
    Conduit,
    Pump,
    Valve,
    Weir,
    Orifice,
    Outlet,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum LayerRole {
    Unmapped,
    WaterPipe,
    DrainageConduit,
    NodePoint,
    ReservoirOrSource,
    Outfall,
    StorageOrTank,
    Equipment,
    LabelText,
    Ignore,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct LayerMappingRule {
    pub layer_name: String,
    pub role: LayerRole,
    #[serde(default)]
    pub system_tag: Option<String>,
    #[serde(default)]
    pub default_material: Option<Material>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FieldMappingConfig {
    pub id_column: Option<String>,
    pub x_column: Option<String>,
    pub y_column: Option<String>,
    pub from_node_column: Option<String>,
    pub to_node_column: Option<String>,
    pub invert_elevation_column: Option<String>,
    pub ground_elevation_column: Option<String>,
    pub max_depth_column: Option<String>,
    pub diameter_column: Option<String>,
    pub shape_column: Option<String>,
    pub length_column: Option<String>,
    pub roughness_column: Option<String>,
    pub material_column: Option<String>,
    pub demand_column: Option<String>,
    pub head_column: Option<String>,
    pub in_offset_column: Option<String>,
    pub out_offset_column: Option<String>,
    pub inflow_column: Option<String>,
    pub node_kind_column: Option<String>,
    pub system_column: Option<String>,
    #[serde(default)]
    pub elevation_unit: Option<LengthUnit>,
    #[serde(default)]
    pub diameter_unit: Option<LengthUnit>,
    #[serde(default)]
    pub length_unit: Option<LengthUnit>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ImportMappingConfig {
    pub target_engine: ModelKind,
    #[serde(default)]
    pub layers: Vec<LayerMappingRule>,
    #[serde(default)]
    pub fields: FieldMappingConfig,
    #[serde(default)]
    pub link_offsets_mode: Option<LinkOffsets>,
    #[serde(default = "default_snap_tolerance")]
    pub snap_tolerance_m: f64,
    #[serde(default = "default_label_radius")]
    pub label_search_radius_m: f64,
    #[serde(default = "default_length_diff_ratio")]
    pub max_length_diff_ratio: f64,
}

fn default_snap_tolerance() -> f64 {
    0.5
}

fn default_label_radius() -> f64 {
    5.0
}

fn default_length_diff_ratio() -> f64 {
    0.15
}

impl Default for ImportMappingConfig {
    fn default() -> Self {
        Self {
            target_engine: ModelKind::Epanet,
            layers: Vec::new(),
            fields: FieldMappingConfig::default(),
            link_offsets_mode: Some(LinkOffsets::Depth),
            snap_tolerance_m: default_snap_tolerance(),
            label_search_radius_m: default_label_radius(),
            max_length_diff_ratio: default_length_diff_ratio(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SemanticNode {
    pub uid: ObjectUid,
    pub engine_id: EngineElementId,
    pub kind: SemanticNodeKind,
    pub system_tag: Option<String>,
    pub source_entities: Vec<SourceEntityId>,
    pub sources: Vec<SourceRef>,
    pub source_xy: Option<Point2D>,
    pub engineering_xy: Option<Point2D>,
    pub invert_or_elevation_m: SourcedField<f64>,
    pub ground_elevation_m: SourcedField<f64>,
    pub max_depth_m: SourcedField<f64>,
    pub base_demand_lps: SourcedField<f64>,
    pub total_head_m: SourcedField<f64>,
    pub inflow_cms: SourcedField<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SemanticLink {
    pub uid: ObjectUid,
    pub engine_id: EngineElementId,
    pub kind: SemanticLinkKind,
    pub system_tag: Option<String>,
    pub is_pressure_main: bool,
    pub source_entities: Vec<SourceEntityId>,
    pub sources: Vec<SourceRef>,
    pub from_id_hint: Option<String>,
    pub to_id_hint: Option<String>,
    pub vertices_m: Vec<Point2D>,
    pub raw_z_start_m: Option<f64>,
    pub raw_z_end_m: Option<f64>,
    pub diameter: SourcedField<ParsedDiameter>,
    pub shape: SourcedField<Shape>,
    #[serde(default)]
    pub section_spec: SourcedField<CrossSectionSpec>,
    pub declared_length_m: SourcedField<f64>,
    pub roughness: SourcedField<f64>,
    pub in_offset: SourcedField<f64>,
    pub out_offset: SourcedField<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SemanticLabel {
    pub raw_id: SourceEntityId,
    pub source: SourceRef,
    pub layer: String,
    pub text: String,
    pub engineering_xy: Point2D,
    pub parsed_diameter: Option<ParsedDiameter>,
    pub bound_target_uid: Option<ObjectUid>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SemanticLayer {
    pub nodes: Vec<SemanticNode>,
    pub links: Vec<SemanticLink>,
    pub labels: Vec<SemanticLabel>,
    pub unmapped_layers: Vec<String>,
    pub mixed_layers: Vec<String>,
    pub unsupported_entities: Vec<(SourceEntityId, SourceRef, String)>,
}

/// Maximum allowed engineering-curve sagitta after CRS/block transformation (metres).
pub const MAX_CURVE_SAGITTA_M: f64 = 0.01;

/// Default cumulative engineering-vertex hard budget for one semantic expansion pass.
pub const DEFAULT_SEMANTIC_MAX_VERTICES: usize = 5_000_000;

/// Explicit failure returned when semantic discretization exceeds the cumulative vertex budget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticBudgetError {
    pub code: &'static str,
    pub message: String,
}

impl SemanticBudgetError {
    #[must_use]
    pub fn code(&self) -> &str {
        self.code
    }
}

impl std::fmt::Display for SemanticBudgetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl std::error::Error for SemanticBudgetError {}

/// Cumulative engineering-vertex budget shared by all curve discretization in one semantic pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemanticExpansionBudget {
    max_vertices: usize,
    used_vertices: usize,
}

impl SemanticExpansionBudget {
    #[must_use]
    pub fn new(max_vertices: usize) -> Self {
        Self {
            max_vertices,
            used_vertices: 0,
        }
    }

    pub fn charge_vertices(
        &mut self,
        count: usize,
        context: &str,
    ) -> Result<(), SemanticBudgetError> {
        let next = self.used_vertices.saturating_add(count);
        if count == usize::MAX || next > self.max_vertices {
            return Err(SemanticBudgetError {
                code: "SEMANTIC_VERTEX_BUDGET_EXCEEDED",
                message: format!(
                    "{context} 累计工程顶点数超出语义展开安全预算（预计 {next} > 上限 {}），已中止展开",
                    self.max_vertices
                ),
            });
        }
        self.used_vertices = next;
        Ok(())
    }

    #[must_use]
    pub fn used_vertices(&self) -> usize {
        self.used_vertices
    }

    #[must_use]
    pub fn max_vertices(&self) -> usize {
        self.max_vertices
    }
}

impl Default for SemanticExpansionBudget {
    fn default() -> Self {
        Self::new(DEFAULT_SEMANTIC_MAX_VERTICES)
    }
}

/// Converts Layer 1 [`RawLayer`] + [`ImportMappingConfig`] + [`CrsDefinition`] into Layer 2 [`SemanticLayer`].
///
/// This legacy infallible entry point enforces the default global hard vertex budget; on overflow it
/// returns a layer carrying an explicit unsupported record instead of allocating unbounded vertices.
/// Callers needing a structured error should use [`try_build_semantic_layer`].
pub fn build_semantic_layer(
    raw: &RawLayer,
    mapping: &ImportMappingConfig,
    crs: &CrsDefinition,
    catalog: &PipeCatalog,
) -> SemanticLayer {
    let mut budget = SemanticExpansionBudget::default();
    match build_semantic_layer_inner(raw, mapping, crs, catalog, &mut budget) {
        Ok(layer) => layer,
        Err(err) => {
            let mut layer = SemanticLayer::default();
            if let Some(first) = raw.entities.first() {
                layer.unsupported_entities.push((
                    first.raw_id.clone(),
                    first.source.clone(),
                    format!("[{}] {}", err.code, err.message),
                ));
            }
            layer
        }
    }
}

/// Fallible semantic builder enforcing the default cumulative engineering-vertex hard budget.
pub fn try_build_semantic_layer(
    raw: &RawLayer,
    mapping: &ImportMappingConfig,
    crs: &CrsDefinition,
    catalog: &PipeCatalog,
) -> Result<SemanticLayer, SemanticBudgetError> {
    let mut budget = SemanticExpansionBudget::default();
    try_build_semantic_layer_with_budget(raw, mapping, crs, catalog, &mut budget)
}

/// Fallible semantic builder using a caller-supplied cumulative vertex budget.
pub fn try_build_semantic_layer_with_budget(
    raw: &RawLayer,
    mapping: &ImportMappingConfig,
    crs: &CrsDefinition,
    catalog: &PipeCatalog,
    budget: &mut SemanticExpansionBudget,
) -> Result<SemanticLayer, SemanticBudgetError> {
    build_semantic_layer_inner(raw, mapping, crs, catalog, budget)
}

fn build_semantic_layer_inner(
    raw: &RawLayer,
    mapping: &ImportMappingConfig,
    crs: &CrsDefinition,
    catalog: &PipeCatalog,
    budget: &mut SemanticExpansionBudget,
) -> Result<SemanticLayer, SemanticBudgetError> {
    let mut out = SemanticLayer::default();
    let role_by_layer: BTreeMap<&str, &LayerMappingRule> = mapping
        .layers
        .iter()
        .map(|r| (r.layer_name.as_str(), r))
        .collect();

    // Determine geographic tangent origin (first valid geographic coordinate) if needed.
    let geo_origin = if matches!(
        crs.horizontal,
        crate::hydrograph::crs::HorizontalCrs::Geographic { .. }
    ) {
        find_first_xy(raw).map(|(x, y)| match crs.axis_order {
            crate::hydrograph::crs::AxisOrder::EastNorth => (x, y),
            crate::hydrograph::crs::AxisOrder::NorthEast => (y, x),
        })
    } else {
        None
    };

    let mut layer_geom_kinds: BTreeMap<String, std::collections::BTreeSet<&'static str>> =
        BTreeMap::new();
    let mut unmapped_set = std::collections::BTreeSet::new();
    let mut auto_node_seq = 1u64;
    let mut auto_link_seq = 1u64;
    let mut node_is_tabular: Vec<bool> = Vec::new();
    let handedness_sign = match crs.axis_order {
        crate::hydrograph::crs::AxisOrder::EastNorth => 1.0,
        crate::hydrograph::crs::AxisOrder::NorthEast => -1.0,
    };

    for ent in &raw.entities {
        if let RawGeometry::Unsupported { raw_type, reason } = &ent.geometry {
            out.unsupported_entities.push((
                ent.raw_id.clone(),
                ent.source.clone(),
                format!("{raw_type}: {reason}"),
            ));
            continue;
        }

        let layer_name = ent.layer.as_deref().unwrap_or("<TABULAR>");
        let rule = role_by_layer
            .get(layer_name)
            .or_else(|| {
                layer_name
                    .split_once(':')
                    .and_then(|(_, short)| role_by_layer.get(short))
            })
            .copied();
        let role = match (&ent.geometry, rule) {
            (_, Some(r)) if r.role == LayerRole::Ignore => LayerRole::Ignore,
            (RawGeometry::TabularRow, Some(r)) if r.role != LayerRole::Unmapped => r.role,
            (RawGeometry::TabularRow, _) => infer_tabular_role(ent, mapping),
            (_, Some(r)) => r.role,
            (_, None) => {
                unmapped_set.insert(layer_name.to_owned());
                LayerRole::Unmapped
            }
        };
        let system_tag = rule.and_then(|r| r.system_tag.clone()).or_else(|| {
            get_attr_text(
                ent,
                mapping.fields.system_column.as_deref(),
                &["system", "系统"],
            )
        });

        if role == LayerRole::Ignore {
            continue;
        }

        let gkind = match &ent.geometry {
            RawGeometry::Point { .. }
            | RawGeometry::Circle { .. }
            | RawGeometry::BlockReference { .. } => "point",
            RawGeometry::Line { .. } | RawGeometry::Polyline { .. } | RawGeometry::Arc { .. } => {
                "line"
            }
            RawGeometry::Text { .. } => "text",
            RawGeometry::TabularRow => "tabular",
            RawGeometry::Unsupported { .. } => "unsupported",
        };
        if ent.layer.is_some() {
            layer_geom_kinds
                .entry(layer_name.to_owned())
                .or_default()
                .insert(gkind);
        }

        match &ent.geometry {
            RawGeometry::Text {
                position, content, ..
            } => {
                if let Ok(xy) = source_to_engineering_m(position.x, position.y, crs, geo_origin) {
                    let parsed_diameter = parse_diameter_text(content, catalog);
                    out.labels.push(SemanticLabel {
                        raw_id: ent.raw_id.clone(),
                        source: ent.source.clone(),
                        layer: layer_name.to_owned(),
                        text: content.trim().to_owned(),
                        engineering_xy: xy,
                        parsed_diameter,
                        bound_target_uid: None,
                    });
                }
            }
            RawGeometry::Point { position }
            | RawGeometry::Circle {
                center: position, ..
            } => {
                let kind = node_kind_from_role(role, mapping.target_engine, ent, mapping);
                let id_str = get_attr_text(
                    ent,
                    mapping.fields.id_column.as_deref(),
                    &["id", "node_id", "井号", "编号", "name"],
                )
                .unwrap_or_else(|| {
                    let s = format!("N{auto_node_seq}");
                    auto_node_seq += 1;
                    s
                });
                let eng_xy = source_to_engineering_m(position.x, position.y, crs, geo_origin).ok();
                let seed = format!(
                    "{:?}|{:.6}|{:.6}",
                    ent.source.locator, position.x, position.y
                );
                let uid = derive_object_uid("node", &ent.source.content_blake3, &seed, layer_name);
                let mut elev = parse_sourced_length(
                    ent,
                    mapping.fields.invert_elevation_column.as_deref(),
                    &[
                        "invert",
                        "elevation",
                        "elev",
                        "井底标高",
                        "标高",
                        "高程",
                        "z",
                    ],
                    mapping
                        .fields
                        .elevation_unit
                        .or(crs.vertical_unit)
                        .unwrap_or(LengthUnit::Meters),
                );
                if elev.value.is_missing()
                    && let Some(z) = position.z.filter(|z| z.is_finite())
                {
                    let z_m = crs.vertical_unit.unwrap_or(LengthUnit::Meters).to_meters(z);
                    elev = SourcedField::known(z_m, ent.source.clone(), ValueOrigin::Source);
                }
                budget.charge_vertices(1, "语义节点工程顶点")?;
                out.nodes.push(SemanticNode {
                    uid,
                    engine_id: EngineElementId::new(id_str),
                    kind,
                    system_tag,
                    source_entities: vec![ent.raw_id.clone()],
                    sources: vec![ent.source.clone()],
                    source_xy: Some(Point2D {
                        x: position.x,
                        y: position.y,
                    }),
                    engineering_xy: eng_xy,
                    invert_or_elevation_m: elev,
                    ground_elevation_m: parse_sourced_length(
                        ent,
                        mapping.fields.ground_elevation_column.as_deref(),
                        &["ground", "rim", "地面标高", "井盖标高"],
                        mapping
                            .fields
                            .elevation_unit
                            .or(crs.vertical_unit)
                            .unwrap_or(LengthUnit::Meters),
                    ),
                    max_depth_m: parse_sourced_length(
                        ent,
                        mapping.fields.max_depth_column.as_deref(),
                        &["max_depth", "depth", "井深"],
                        mapping
                            .fields
                            .elevation_unit
                            .or(crs.vertical_unit)
                            .unwrap_or(LengthUnit::Meters),
                    ),
                    base_demand_lps: parse_sourced_f64(
                        ent,
                        mapping.fields.demand_column.as_deref(),
                        &["demand", "base_demand", "需水量"],
                    ),
                    total_head_m: parse_sourced_length(
                        ent,
                        mapping.fields.head_column.as_deref(),
                        &["head", "total_head", "水头"],
                        mapping
                            .fields
                            .elevation_unit
                            .or(crs.vertical_unit)
                            .unwrap_or(LengthUnit::Meters),
                    ),
                    inflow_cms: parse_sourced_f64(
                        ent,
                        mapping.fields.inflow_column.as_deref(),
                        &["inflow", "入流"],
                    ),
                });
                node_is_tabular.push(false);
            }
            RawGeometry::BlockReference {
                transform,
                attributes,
                ..
            } => {
                let kind = node_kind_from_role(role, mapping.target_engine, ent, mapping);
                let id_str = attributes
                    .get("ID")
                    .or_else(|| attributes.get("井号"))
                    .or_else(|| attributes.get("编号"))
                    .cloned()
                    .or_else(|| {
                        get_attr_text(
                            ent,
                            mapping.fields.id_column.as_deref(),
                            &["id", "井号", "编号"],
                        )
                    })
                    .unwrap_or_else(|| {
                        let s = format!("N{auto_node_seq}");
                        auto_node_seq += 1;
                        s
                    });
                let pos = transform.insert;
                let eng_xy = source_to_engineering_m(pos.x, pos.y, crs, geo_origin).ok();
                let seed = format!("{:?}|{:.6}|{:.6}", ent.source.locator, pos.x, pos.y);
                let uid = derive_object_uid("node", &ent.source.content_blake3, &seed, layer_name);
                let elev = pos
                    .z
                    .filter(|z| z.is_finite())
                    .map(|z| {
                        SourcedField::known(
                            crs.vertical_unit.unwrap_or(LengthUnit::Meters).to_meters(z),
                            ent.source.clone(),
                            ValueOrigin::Source,
                        )
                    })
                    .unwrap_or_else(SourcedField::missing);
                budget.charge_vertices(1, "语义块引用节点工程顶点")?;
                out.nodes.push(SemanticNode {
                    uid,
                    engine_id: EngineElementId::new(id_str),
                    kind,
                    system_tag,
                    source_entities: vec![ent.raw_id.clone()],
                    sources: vec![ent.source.clone()],
                    source_xy: Some(Point2D { x: pos.x, y: pos.y }),
                    engineering_xy: eng_xy,
                    invert_or_elevation_m: elev,
                    ground_elevation_m: SourcedField::missing(),
                    max_depth_m: SourcedField::missing(),
                    base_demand_lps: SourcedField::missing(),
                    total_head_m: SourcedField::missing(),
                    inflow_cms: SourcedField::missing(),
                });
                node_is_tabular.push(false);
            }
            RawGeometry::Line { start, end } => {
                let p0 = source_to_engineering_m(start.x, start.y, crs, geo_origin);
                let p1 = source_to_engineering_m(end.x, end.y, crs, geo_origin);
                let verts = match (p0, p1) {
                    (Ok(a), Ok(b)) => vec![a, b],
                    _ => Vec::new(),
                };
                if !verts.is_empty() {
                    budget.charge_vertices(verts.len(), "语义线管段工程顶点")?;
                }
                push_semantic_link(
                    &mut out.links,
                    ent,
                    role,
                    system_tag,
                    verts,
                    start
                        .z
                        .map(|z| crs.vertical_unit.unwrap_or(LengthUnit::Meters).to_meters(z)),
                    end.z
                        .map(|z| crs.vertical_unit.unwrap_or(LengthUnit::Meters).to_meters(z)),
                    mapping,
                    crs,
                    catalog,
                    &mut auto_link_seq,
                );
            }
            RawGeometry::Polyline { vertices, closed } => {
                let mut eng_pts = Vec::with_capacity(vertices.len());
                let mut ok_all = true;
                for v in vertices {
                    match source_to_engineering_m(v.x, v.y, crs, geo_origin) {
                        Ok(pt) => eng_pts.push(pt),
                        Err(_) => {
                            ok_all = false;
                            break;
                        }
                    }
                }
                let mut verts = Vec::new();
                if ok_all && !eng_pts.is_empty() {
                    let seg_count = if *closed && eng_pts.len() >= 2 {
                        eng_pts.len()
                    } else {
                        eng_pts.len().saturating_sub(1)
                    };
                    let mut planned = Vec::with_capacity(seg_count);
                    let mut total_vertices = 1usize; // starting vertex
                    for seg_idx in 0..seg_count {
                        let next_idx = (seg_idx + 1) % eng_pts.len();
                        let p0 = eng_pts[seg_idx];
                        let p1 = eng_pts[next_idx];
                        let bulge = vertices[seg_idx].bulge;
                        let disc = if bulge.is_finite() && bulge.abs() > 1e-9 {
                            bulge_arc_discretization(p0, p1, bulge * handedness_sign)
                        } else {
                            None
                        };
                        let interior = disc.as_ref().map_or(0, |d| d.steps.saturating_sub(1));
                        total_vertices = total_vertices.saturating_add(interior).saturating_add(1);
                        planned.push(disc);
                    }
                    budget.charge_vertices(total_vertices, "语义折线离散工程顶点")?;
                    verts.reserve(total_vertices);
                    verts.push(eng_pts[0]);
                    for (seg_idx, disc) in planned.iter().enumerate() {
                        let next_idx = (seg_idx + 1) % eng_pts.len();
                        if let Some(d) = disc {
                            push_bulge_arc_interior(d, &mut verts);
                        }
                        verts.push(eng_pts[next_idx]);
                    }
                }
                let z0 = vertices
                    .first()
                    .and_then(|v: &PolylineVertex| v.z)
                    .map(|z| crs.vertical_unit.unwrap_or(LengthUnit::Meters).to_meters(z));
                let z1 = vertices
                    .last()
                    .and_then(|v: &PolylineVertex| v.z)
                    .map(|z| crs.vertical_unit.unwrap_or(LengthUnit::Meters).to_meters(z));
                push_semantic_link(
                    &mut out.links,
                    ent,
                    role,
                    system_tag,
                    if ok_all { verts } else { Vec::new() },
                    z0,
                    z1,
                    mapping,
                    crs,
                    catalog,
                    &mut auto_link_seq,
                );
            }
            RawGeometry::Arc {
                center,
                radius,
                start_angle_deg,
                end_angle_deg,
            } => {
                // Discretize arc with bounded angular/sagitta error so arc length matches R*theta within <0.1%.
                let mut sweep = end_angle_deg - start_angle_deg;
                if sweep <= 0.0 {
                    sweep += 360.0;
                }
                let mut verts = Vec::new();
                let mut ok_all = radius.is_finite()
                    && *radius > 0.0
                    && start_angle_deg.is_finite()
                    && end_angle_deg.is_finite();
                if ok_all {
                    let start_rad = start_angle_deg.to_radians();
                    let p_center = source_to_engineering_m(center.x, center.y, crs, geo_origin);
                    let p_start = source_to_engineering_m(
                        center.x + radius * start_rad.cos(),
                        center.y + radius * start_rad.sin(),
                        crs,
                        geo_origin,
                    );
                    let steps = match (p_center, p_start) {
                        (Ok(pc), Ok(ps)) => {
                            let radius_m = (ps.x - pc.x).hypot(ps.y - pc.y);
                            arc_discretization_steps(sweep.to_radians(), radius_m)
                        }
                        _ => {
                            ok_all = false;
                            0
                        }
                    };
                    if ok_all {
                        let total_vertices = steps.saturating_add(1);
                        budget.charge_vertices(total_vertices, "语义圆弧离散工程顶点")?;
                        verts.reserve(total_vertices);
                        for s in 0..=steps {
                            let ang =
                                (start_angle_deg + sweep * (s as f64 / steps as f64)).to_radians();
                            let px = center.x + radius * ang.cos();
                            let py = center.y + radius * ang.sin();
                            match source_to_engineering_m(px, py, crs, geo_origin) {
                                Ok(pt) => verts.push(pt),
                                Err(_) => {
                                    ok_all = false;
                                    break;
                                }
                            }
                        }
                    }
                }
                let z = center.z.map(|zv| {
                    crs.vertical_unit
                        .unwrap_or(LengthUnit::Meters)
                        .to_meters(zv)
                });
                push_semantic_link(
                    &mut out.links,
                    ent,
                    role,
                    system_tag,
                    if ok_all { verts } else { Vec::new() },
                    z,
                    z,
                    mapping,
                    crs,
                    catalog,
                    &mut auto_link_seq,
                );
            }
            RawGeometry::TabularRow => {
                let has_from_to = get_attr_text(
                    ent,
                    mapping.fields.from_node_column.as_deref(),
                    &["from", "from_node", "inlet", "起点井", "上游井", "起点"],
                )
                .is_some()
                    && get_attr_text(
                        ent,
                        mapping.fields.to_node_column.as_deref(),
                        &["to", "to_node", "outlet", "终点井", "下游井", "终点"],
                    )
                    .is_some();
                if has_from_to {
                    push_semantic_link(
                        &mut out.links,
                        ent,
                        role,
                        system_tag,
                        Vec::new(),
                        None,
                        None,
                        mapping,
                        crs,
                        catalog,
                        &mut auto_link_seq,
                    );
                } else {
                    let kind = node_kind_from_role(role, mapping.target_engine, ent, mapping);
                    let id_str = get_attr_text(
                        ent,
                        mapping.fields.id_column.as_deref(),
                        &["id", "node_id", "井号", "节点编号", "编号", "name"],
                    )
                    .unwrap_or_else(|| {
                        let s = format!("N{auto_node_seq}");
                        auto_node_seq += 1;
                        s
                    });
                    let x_field = parse_sourced_f64(
                        ent,
                        mapping.fields.x_column.as_deref(),
                        &["x", "lon", "东坐标"],
                    );
                    let y_field = parse_sourced_f64(
                        ent,
                        mapping.fields.y_column.as_deref(),
                        &["y", "lat", "北坐标"],
                    );
                    let (src_xy, eng_xy) = match (x_field.value.known(), y_field.value.known()) {
                        (Some(&x), Some(&y)) => (
                            Some(Point2D { x, y }),
                            source_to_engineering_m(x, y, crs, geo_origin).ok(),
                        ),
                        _ => (None, None),
                    };
                    let seed = format!("{:?}|row|{id_str}", ent.source.locator);
                    let uid =
                        derive_object_uid("node", &ent.source.content_blake3, &seed, "tabular");
                    let elev_unit = mapping
                        .fields
                        .elevation_unit
                        .or(crs.vertical_unit)
                        .unwrap_or(LengthUnit::Meters);
                    budget.charge_vertices(1, "语义表格节点工程顶点")?;
                    out.nodes.push(SemanticNode {
                        uid,
                        engine_id: EngineElementId::new(id_str),
                        kind,
                        system_tag,
                        source_entities: vec![ent.raw_id.clone()],
                        sources: vec![ent.source.clone()],
                        source_xy: src_xy,
                        engineering_xy: eng_xy,
                        invert_or_elevation_m: parse_sourced_length(
                            ent,
                            mapping.fields.invert_elevation_column.as_deref(),
                            &["invert", "elevation", "elev", "井底标高", "标高", "高程"],
                            elev_unit,
                        ),
                        ground_elevation_m: parse_sourced_length(
                            ent,
                            mapping.fields.ground_elevation_column.as_deref(),
                            &["ground", "rim", "地面标高", "井盖标高"],
                            elev_unit,
                        ),
                        max_depth_m: parse_sourced_length(
                            ent,
                            mapping.fields.max_depth_column.as_deref(),
                            &["max_depth", "depth", "井深"],
                            elev_unit,
                        ),
                        base_demand_lps: parse_sourced_f64(
                            ent,
                            mapping.fields.demand_column.as_deref(),
                            &["demand", "base_demand", "需水量"],
                        ),
                        total_head_m: parse_sourced_length(
                            ent,
                            mapping.fields.head_column.as_deref(),
                            &["head", "total_head", "水头"],
                            elev_unit,
                        ),
                        inflow_cms: parse_sourced_f64(
                            ent,
                            mapping.fields.inflow_column.as_deref(),
                            &["inflow", "入流"],
                        ),
                    });
                    node_is_tabular.push(true);
                }
            }
            RawGeometry::Unsupported { .. } => {}
        }
    }

    // Merge tabular node & link attributes into matching CAD geometry entities
    // (preserving dual-source provenance and explicit field conflicts).
    merge_tabular_node_attributes(&mut out.nodes, &node_is_tabular, mapping.snap_tolerance_m);
    merge_tabular_link_attributes(&mut out.links, &out.nodes, mapping.snap_tolerance_m);

    for (layer, kinds) in layer_geom_kinds {
        if kinds.contains("point") && kinds.contains("line") {
            out.mixed_layers.push(layer);
        }
    }
    out.unmapped_layers = unmapped_set.into_iter().collect();
    Ok(out)
}

fn is_tabular_source(src: &SourceRef) -> bool {
    matches!(
        src.locator,
        SourceLocator::Csv { .. } | SourceLocator::Xlsx { .. }
    )
}

/// Computes bounded curve discretization segment count honoring both angular and sagitta limits.
///
/// There is deliberately no fixed upper cap: callers enforce allocation safety via a cumulative
/// global vertex budget instead of silently truncating curvature precision (`P0-L` / `P0-P`).
#[must_use]
pub fn curve_discretization_steps(sweep_rad: f64, radius_m: f64, max_sagitta_m: f64) -> usize {
    const MAX_ANGLE_RAD: f64 = 5.0 * std::f64::consts::PI / 180.0;
    let abs_sweep = sweep_rad.abs();
    if !abs_sweep.is_finite() || abs_sweep <= 1e-9 {
        return 1;
    }
    let sagitta = if max_sagitta_m.is_finite() && max_sagitta_m > 0.0 {
        max_sagitta_m
    } else {
        MAX_CURVE_SAGITTA_M
    };
    let n_angle = (abs_sweep / MAX_ANGLE_RAD).ceil();
    let n_sagitta = if radius_m.is_finite() && radius_m > sagitta {
        let ratio = (1.0 - sagitta / radius_m).clamp(-1.0, 1.0);
        let max_seg_angle = 2.0 * ratio.acos();
        if max_seg_angle > 1e-12 {
            (abs_sweep / max_seg_angle).ceil()
        } else {
            f64::INFINITY
        }
    } else {
        1.0
    };
    let n = n_angle.max(n_sagitta).max(1.0);
    if !n.is_finite() || n >= usize::MAX as f64 {
        usize::MAX
    } else {
        n as usize
    }
}

fn arc_discretization_steps(sweep_rad: f64, radius_m: f64) -> usize {
    curve_discretization_steps(sweep_rad, radius_m, MAX_CURVE_SAGITTA_M)
}

/// Segment count for a DXF polyline bulge arc under an explicit post-transform sagitta tolerance.
#[must_use]
pub fn bulge_arc_steps(chord_m: f64, signed_bulge: f64, max_sagitta_m: f64) -> usize {
    if !chord_m.is_finite()
        || chord_m <= 1e-12
        || !signed_bulge.is_finite()
        || signed_bulge.abs() <= 1e-9
    {
        return 0;
    }
    let theta = 4.0 * signed_bulge.atan();
    let half_sin = (theta.abs() * 0.5).sin();
    if !half_sin.is_finite() || half_sin <= 1e-12 {
        return 0;
    }
    let radius = chord_m / (2.0 * half_sin);
    if !radius.is_finite() || radius <= 1e-12 {
        return 0;
    }
    curve_discretization_steps(theta, radius, max_sagitta_m)
}

struct BulgeArcDiscretization {
    cx: f64,
    cy: f64,
    radius: f64,
    alpha0: f64,
    theta: f64,
    steps: usize,
}

fn bulge_arc_discretization(
    p0: Point2D,
    p1: Point2D,
    signed_bulge: f64,
) -> Option<BulgeArcDiscretization> {
    let dx = p1.x - p0.x;
    let dy = p1.y - p0.y;
    let chord = dx.hypot(dy);
    if !chord.is_finite()
        || chord <= 1e-12
        || !signed_bulge.is_finite()
        || signed_bulge.abs() <= 1e-9
    {
        return None;
    }
    let theta = 4.0 * signed_bulge.atan();
    let half_sin = (theta.abs() * 0.5).sin();
    if !half_sin.is_finite() || half_sin <= 1e-12 {
        return None;
    }
    let radius = chord / (2.0 * half_sin);
    if !radius.is_finite() || radius <= 1e-12 {
        return None;
    }
    // Signed perpendicular offset from chord midpoint along left unit normal (-dy/c, dx/c):
    // h = (c / 4) * (1 - b^2) / b
    let offset_factor = (1.0 - signed_bulge * signed_bulge) / (4.0 * signed_bulge);
    let mid_x = 0.5 * (p0.x + p1.x);
    let mid_y = 0.5 * (p0.y + p1.y);
    let cx = mid_x - offset_factor * dy;
    let cy = mid_y + offset_factor * dx;
    let alpha0 = (p0.y - cy).atan2(p0.x - cx);
    let steps = arc_discretization_steps(theta, radius);
    Some(BulgeArcDiscretization {
        cx,
        cy,
        radius,
        alpha0,
        theta,
        steps,
    })
}

fn push_bulge_arc_interior(disc: &BulgeArcDiscretization, out: &mut Vec<Point2D>) {
    for k in 1..disc.steps {
        let alpha = disc.alpha0 + disc.theta * (k as f64 / disc.steps as f64);
        out.push(Point2D {
            x: disc.cx + disc.radius * alpha.cos(),
            y: disc.cy + disc.radius * alpha.sin(),
        });
    }
}

fn merge_tabular_node_attributes(
    nodes: &mut Vec<SemanticNode>,
    node_is_tabular: &[bool],
    snap_tol_m: f64,
) {
    let tol = if snap_tol_m.is_finite() && snap_tol_m >= 0.0 {
        snap_tol_m
    } else {
        0.0
    };
    let mut keep = vec![true; nodes.len()];
    let mut by_id: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (idx, n) in nodes.iter().enumerate() {
        by_id
            .entry(n.engine_id.as_str().to_ascii_uppercase())
            .or_default()
            .push(idx);
    }
    for indices in by_id.values() {
        if indices.len() != 2 {
            continue;
        }
        let (a_i, b_i) = (indices[0], indices[1]);
        // Only auto-enrich across distinct sources with compatible system tags, both sides having
        // coordinates, at least one side tabular, and within the configured engineering tolerance.
        // Missing/ambiguous coordinate evidence keeps both records (`P0-K`).
        if nodes[a_i].sources.first().map(|s| &s.source_id)
            == nodes[b_i].sources.first().map(|s| &s.source_id)
        {
            continue;
        }
        if !same_or_untagged_system(
            nodes[a_i].system_tag.as_deref(),
            nodes[b_i].system_tag.as_deref(),
        ) {
            continue;
        }
        let a_tab = node_is_tabular.get(a_i).copied().unwrap_or(false)
            || nodes[a_i].sources.iter().any(is_tabular_source);
        let b_tab = node_is_tabular.get(b_i).copied().unwrap_or(false)
            || nodes[b_i].sources.iter().any(is_tabular_source);
        let coords_compatible = match (nodes[a_i].engineering_xy, nodes[b_i].engineering_xy) {
            (Some(pa), Some(pb)) => (a_tab || b_tab) && (pa.x - pb.x).hypot(pa.y - pb.y) <= tol,
            _ => false,
        };
        if !coords_compatible {
            continue;
        }
        let (dst, src) = if nodes[a_i].engineering_xy.is_some() {
            (a_i, b_i)
        } else {
            (b_i, a_i)
        };
        let src_node = nodes[src].clone();
        let dst_node = &mut nodes[dst];
        if dst_node.system_tag.is_none() {
            dst_node.system_tag = src_node.system_tag;
        }
        dst_node.source_entities.extend(src_node.source_entities);
        dst_node.sources.extend(src_node.sources);
        if dst_node.kind == SemanticNodeKind::Junction
            && src_node.kind != SemanticNodeKind::Junction
        {
            dst_node.kind = src_node.kind;
        }
        fill_if_missing(
            &mut dst_node.invert_or_elevation_m,
            src_node.invert_or_elevation_m,
        );
        fill_if_missing(
            &mut dst_node.ground_elevation_m,
            src_node.ground_elevation_m,
        );
        fill_if_missing(&mut dst_node.max_depth_m, src_node.max_depth_m);
        fill_if_missing(&mut dst_node.base_demand_lps, src_node.base_demand_lps);
        fill_if_missing(&mut dst_node.total_head_m, src_node.total_head_m);
        fill_if_missing(&mut dst_node.inflow_cms, src_node.inflow_cms);
        keep[src] = false;
    }

    // Second pass: O(N log N) spatial bucket fusion of cross-source CAD anonymous points
    // (`N1`, `N2`...) with named tabular nodes, using the unified configured tolerance.
    let cell = tol.max(1e-3);
    let bucket_key =
        |p: Point2D| -> (i64, i64) { ((p.x / cell).floor() as i64, (p.y / cell).floor() as i64) };
    let mut named_buckets: BTreeMap<(i64, i64), Vec<usize>> = BTreeMap::new();
    for (j, n) in nodes.iter().enumerate() {
        if keep[j]
            && !is_auto_node_id(n.engine_id.as_str())
            && let Some(pj) = n.engineering_xy
        {
            named_buckets.entry(bucket_key(pj)).or_default().push(j);
        }
    }
    for i in 0..nodes.len() {
        if !keep[i] || !is_auto_node_id(nodes[i].engine_id.as_str()) {
            continue;
        }
        let Some(pi) = nodes[i].engineering_xy else {
            continue;
        };
        let (bx, by) = bucket_key(pi);
        let mut cands = Vec::new();
        for dx in -1..=1 {
            for dy in -1..=1 {
                if let Some(bucket) = named_buckets.get(&(bx + dx, by + dy)) {
                    for &j in bucket {
                        if i == j || !keep[j] {
                            continue;
                        }
                        if nodes[i].sources.first().map(|s| &s.source_id)
                            == nodes[j].sources.first().map(|s| &s.source_id)
                        {
                            continue;
                        }
                        if !same_or_untagged_system(
                            nodes[i].system_tag.as_deref(),
                            nodes[j].system_tag.as_deref(),
                        ) {
                            continue;
                        }
                        let i_tab = nodes[i].sources.iter().any(is_tabular_source);
                        let j_tab = nodes[j].sources.iter().any(is_tabular_source);
                        if !i_tab && !j_tab {
                            continue;
                        }
                        if let Some(pj) = nodes[j].engineering_xy
                            && (pi.x - pj.x).hypot(pi.y - pj.y) <= tol
                        {
                            cands.push(j);
                        }
                    }
                }
            }
        }
        if cands.len() == 1 {
            let j = cands[0];
            let cad_node = nodes[i].clone();
            let tbl_node = &mut nodes[j];
            tbl_node.source_entities.extend(cad_node.source_entities);
            tbl_node.sources.extend(cad_node.sources);
            if tbl_node.kind == SemanticNodeKind::Junction
                && cad_node.kind != SemanticNodeKind::Junction
            {
                tbl_node.kind = cad_node.kind;
            }
            fill_if_missing(
                &mut tbl_node.invert_or_elevation_m,
                cad_node.invert_or_elevation_m,
            );
            fill_if_missing(
                &mut tbl_node.ground_elevation_m,
                cad_node.ground_elevation_m,
            );
            fill_if_missing(&mut tbl_node.max_depth_m, cad_node.max_depth_m);
            fill_if_missing(&mut tbl_node.base_demand_lps, cad_node.base_demand_lps);
            fill_if_missing(&mut tbl_node.total_head_m, cad_node.total_head_m);
            fill_if_missing(&mut tbl_node.inflow_cms, cad_node.inflow_cms);
            keep[i] = false;
        }
    }

    let mut i = 0;
    nodes.retain(|_| {
        let k = keep[i];
        i += 1;
        k
    });
}

fn is_auto_node_id(id: &str) -> bool {
    id.strip_prefix('N')
        .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()))
}

fn is_auto_link_id(id: &str) -> bool {
    id.strip_prefix('L')
        .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()))
}

fn same_or_untagged_system(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(sa), Some(sb)) => sa.eq_ignore_ascii_case(sb),
        _ => true,
    }
}

/// Fuses cross-source tabular link rows (with `from`/`to` IDs and hydraulic attributes, without
/// polyline vertices) with compatible CAD polyline links (preserving vertices and dual sources).
fn merge_tabular_link_attributes(
    links: &mut Vec<SemanticLink>,
    nodes: &[SemanticNode],
    snap_tol_m: f64,
) {
    let tol = if snap_tol_m.is_finite() && snap_tol_m >= 0.0 {
        snap_tol_m
    } else {
        0.0
    };
    let mut node_cands: BTreeMap<String, Vec<(Option<&str>, Point2D)>> = BTreeMap::new();
    for n in nodes {
        if let Some(xy) = n.engineering_xy {
            node_cands
                .entry(n.engine_id.as_str().to_ascii_uppercase())
                .or_default()
                .push((n.system_tag.as_deref(), xy));
        }
    }
    let resolve_unique_node_xy = |id: &str, sys: Option<&str>| -> Option<Point2D> {
        let list = node_cands.get(&id.to_ascii_uppercase())?;
        let matches: Vec<Point2D> = list
            .iter()
            .filter(|(ns, _)| same_or_untagged_system(*ns, sys))
            .map(|(_, pt)| *pt)
            .collect();
        if matches.len() == 1 {
            Some(matches[0])
        } else {
            None
        }
    };
    let mut keep = vec![true; links.len()];

    // Pass 1: same explicit engine_id across different sources — STRICTLY requires:
    // (a) compatible system tags,
    // (b) exactly one side is a geometry-less tabular link (`vertices_m.is_empty()`) and the other
    //     has real polyline geometry (`vertices_m.len() >= 2`),
    // (c) BOTH `from_id_hint` / `to_id_hint` must resolve to a unique node coordinate and
    //     spatially agree with the geometry endpoints within `snap_tol_m`; unresolved/ambiguous
    //     endpoints keep both records instead of merging by ID alone (`P0-K`).
    let mut by_id: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (idx, l) in links.iter().enumerate() {
        if !is_auto_link_id(l.engine_id.as_str()) {
            by_id
                .entry(l.engine_id.as_str().to_ascii_uppercase())
                .or_default()
                .push(idx);
        }
    }
    for indices in by_id.values() {
        if indices.len() != 2 {
            continue;
        }
        let (a_i, b_i) = (indices[0], indices[1]);
        if links[a_i].sources.first().map(|s| &s.source_id)
            == links[b_i].sources.first().map(|s| &s.source_id)
        {
            continue;
        }
        if !same_or_untagged_system(
            links[a_i].system_tag.as_deref(),
            links[b_i].system_tag.as_deref(),
        ) {
            continue;
        }
        let (dst, src) = if links[a_i].vertices_m.len() >= 2 && links[b_i].vertices_m.is_empty() {
            (a_i, b_i)
        } else if links[b_i].vertices_m.len() >= 2 && links[a_i].vertices_m.is_empty() {
            (b_i, a_i)
        } else {
            // Never auto-merge two independent geometry links (or two geometry-less links)
            // solely because they share an engine ID; keep both so ID-01 flags the duplicate.
            continue;
        };

        if !links[src].sources.iter().any(is_tabular_source) {
            continue;
        }
        let merged_sys = links[dst]
            .system_tag
            .as_deref()
            .or(links[src].system_tag.as_deref());
        let g_start = links[dst].vertices_m[0];
        let g_end = *links[dst].vertices_m.last().unwrap();
        let p_from = links[src]
            .from_id_hint
            .as_deref()
            .and_then(|id| resolve_unique_node_xy(id, merged_sys));
        let p_to = links[src]
            .to_id_hint
            .as_deref()
            .and_then(|id| resolve_unique_node_xy(id, merged_sys));

        let mut should_reverse = false;
        let endpoints_compatible = match (p_from, p_to) {
            (Some(pf), Some(pt)) => {
                let forward = (g_start.x - pf.x).hypot(g_start.y - pf.y) <= tol
                    && (g_end.x - pt.x).hypot(g_end.y - pt.y) <= tol;
                let reverse = (g_start.x - pt.x).hypot(g_start.y - pt.y) <= tol
                    && (g_end.x - pf.x).hypot(g_end.y - pf.y) <= tol;
                if reverse && !forward {
                    should_reverse = true;
                }
                forward || reverse
            }
            _ => false,
        };
        if !endpoints_compatible {
            continue;
        }
        if should_reverse {
            links[dst].vertices_m.reverse();
        }
        let src_link = links[src].clone();
        enrich_link(&mut links[dst], src_link, false);
        keep[src] = false;
    }

    // Pass 2: O(N log N) spatial bucket fusion of CAD polyline links with tabular rows
    // whose (from, to) node coordinates match polyline endpoints within configured `snap_tol_m`.
    let ep_cell = tol.max(1e-3);
    let ep_bucket = |p: Point2D| -> (i64, i64) {
        (
            (p.x / ep_cell).floor() as i64,
            (p.y / ep_cell).floor() as i64,
        )
    };
    let mut cad_link_by_endpoint: BTreeMap<(i64, i64), Vec<usize>> = BTreeMap::new();
    for (j, l) in links.iter().enumerate() {
        if keep[j] && l.vertices_m.len() >= 2 {
            let a = ep_bucket(l.vertices_m[0]);
            let b = ep_bucket(*l.vertices_m.last().unwrap());
            cad_link_by_endpoint.entry(a).or_default().push(j);
            if b != a {
                cad_link_by_endpoint.entry(b).or_default().push(j);
            }
        }
    }
    for i in 0..links.len() {
        if !keep[i] || !links[i].vertices_m.is_empty() {
            continue;
        }
        if !links[i].sources.iter().any(is_tabular_source) {
            continue;
        }
        let (Some(fh), Some(th)) = (&links[i].from_id_hint, &links[i].to_id_hint) else {
            continue;
        };
        let (Some(p_from), Some(p_to)) = (
            resolve_unique_node_xy(fh, links[i].system_tag.as_deref()),
            resolve_unique_node_xy(th, links[i].system_tag.as_deref()),
        ) else {
            continue;
        };
        let (fx, fy) = ep_bucket(p_from);
        let mut checked = std::collections::BTreeSet::new();
        let mut cands = Vec::new();
        for dx in -1..=1 {
            for dy in -1..=1 {
                if let Some(bucket) = cad_link_by_endpoint.get(&(fx + dx, fy + dy)) {
                    for &j in bucket {
                        if i == j || !keep[j] || !checked.insert(j) {
                            continue;
                        }
                        if links[i].sources.first().map(|s| &s.source_id)
                            == links[j].sources.first().map(|s| &s.source_id)
                        {
                            continue;
                        }
                        if !same_or_untagged_system(
                            links[i].system_tag.as_deref(),
                            links[j].system_tag.as_deref(),
                        ) {
                            continue;
                        }
                        let a = links[j].vertices_m[0];
                        let b = *links[j].vertices_m.last().unwrap();
                        let forward = (a.x - p_from.x).hypot(a.y - p_from.y) <= tol
                            && (b.x - p_to.x).hypot(b.y - p_to.y) <= tol;
                        let reverse = (a.x - p_to.x).hypot(a.y - p_to.y) <= tol
                            && (b.x - p_from.x).hypot(b.y - p_from.y) <= tol;
                        if forward || reverse {
                            cands.push((j, reverse && !forward));
                        }
                    }
                }
            }
        }
        if cands.len() == 1 {
            let (j, should_reverse) = cands[0];
            let tbl_link = links[i].clone();
            if should_reverse {
                links[j].vertices_m.reverse();
            }
            enrich_link(&mut links[j], tbl_link, true);
            keep[i] = false;
        }
    }

    let mut idx = 0;
    links.retain(|_| {
        let k = keep[idx];
        idx += 1;
        k
    });
}

fn enrich_link(dst: &mut SemanticLink, src: SemanticLink, adopt_src_id_if_auto: bool) {
    if adopt_src_id_if_auto && is_auto_link_id(dst.engine_id.as_str()) {
        dst.engine_id = src.engine_id;
    }
    if dst.system_tag.is_none() {
        dst.system_tag = src.system_tag;
    }
    if dst.from_id_hint.is_none() {
        dst.from_id_hint = src.from_id_hint;
    }
    if dst.to_id_hint.is_none() {
        dst.to_id_hint = src.to_id_hint;
    }
    dst.source_entities.extend(src.source_entities);
    dst.sources.extend(src.sources);
    fill_if_missing(&mut dst.diameter, src.diameter);
    fill_if_missing(&mut dst.shape, src.shape);
    fill_if_missing(&mut dst.section_spec, src.section_spec);
    fill_if_missing(&mut dst.declared_length_m, src.declared_length_m);
    fill_if_missing(&mut dst.roughness, src.roughness);
    fill_if_missing(&mut dst.in_offset, src.in_offset);
    fill_if_missing(&mut dst.out_offset, src.out_offset);
}

fn fill_if_missing<T: Clone + PartialEq>(dst: &mut SourcedField<T>, src: SourcedField<T>) {
    if src.value.is_missing() {
        return;
    }
    if dst.value.is_missing() {
        let non_known = !matches!(&src.value, FieldValue::Known { .. });
        *dst = src;
        if non_known {
            dst.confirmed = false;
        }
        return;
    }
    // Never silently drop an `Invalid` or `Conflict` source when the destination already holds a
    // `Known` value (`P0-N`); only an explicit engineer disposition may resolve it.
    let dst_val = dst.value.clone();
    let src_val = src.value.clone();
    if let (FieldValue::Known { value: a }, FieldValue::Known { value: b }) = (&dst_val, &src_val)
        && a == b
    {
        return;
    }
    let mut merged_sources = dst.sources.clone();
    merged_sources.extend(src.sources.iter().cloned());
    match (dst_val, src_val) {
        (FieldValue::Known { value: a }, FieldValue::Known { value: b }) => {
            dst.value = FieldValue::Conflict {
                candidates: vec![a, b],
            };
        }
        (FieldValue::Known { .. }, FieldValue::Invalid { raw, reason }) => {
            dst.value = FieldValue::Invalid { raw, reason };
        }
        (FieldValue::Known { value: a }, FieldValue::Conflict { candidates }) => {
            let mut all = vec![a];
            for candidate in candidates {
                if !all.contains(&candidate) {
                    all.push(candidate);
                }
            }
            dst.value = FieldValue::Conflict { candidates: all };
        }
        (FieldValue::Invalid { .. }, _) => {
            // Keep the existing invalid state and provenance.
        }
        (
            FieldValue::Conflict {
                candidates: mut all,
            },
            FieldValue::Known { value },
        ) => {
            if !all.contains(&value) {
                all.push(value);
            }
            dst.value = FieldValue::Conflict { candidates: all };
        }
        (
            FieldValue::Conflict {
                candidates: mut all,
            },
            FieldValue::Conflict { candidates },
        ) => {
            for candidate in candidates {
                if !all.contains(&candidate) {
                    all.push(candidate);
                }
            }
            dst.value = FieldValue::Conflict { candidates: all };
        }
        (FieldValue::Conflict { .. }, FieldValue::Invalid { .. }) => {
            // Conflict remains a blocking non-Known state; preserve combined provenance.
        }
        (FieldValue::Missing, _) | (_, FieldValue::Missing) => {
            // Unreachable for non-missing pairs; keep destination unchanged.
            return;
        }
    }
    dst.sources = merged_sources;
    dst.confirmed = false;
}

#[allow(clippy::too_many_arguments)]
fn push_semantic_link(
    links: &mut Vec<SemanticLink>,
    ent: &RawEntity,
    role: LayerRole,
    system_tag: Option<String>,
    vertices_m: Vec<Point2D>,
    raw_z_start_m: Option<f64>,
    raw_z_end_m: Option<f64>,
    mapping: &ImportMappingConfig,
    crs: &CrsDefinition,
    catalog: &PipeCatalog,
    auto_link_seq: &mut u64,
) {
    let kind = match (mapping.target_engine, role) {
        (ModelKind::Epanet, _) => SemanticLinkKind::Pipe,
        (ModelKind::Swmm, LayerRole::Equipment) => SemanticLinkKind::Pump,
        (ModelKind::Swmm, _) => SemanticLinkKind::Conduit,
    };
    let is_pressure_main = mapping.target_engine == ModelKind::Epanet
        || role == LayerRole::WaterPipe
        || system_tag
            .as_deref()
            .is_some_and(|s| s.contains("压力") || s.eq_ignore_ascii_case("FORCE_MAIN"));
    let id_str = get_attr_text(
        ent,
        mapping.fields.id_column.as_deref(),
        &[
            "id",
            "link_id",
            "pipe_id",
            "管段编号",
            "管号",
            "编号",
            "name",
        ],
    )
    .unwrap_or_else(|| {
        let s = format!("L{}", *auto_link_seq);
        *auto_link_seq += 1;
        s
    });
    let from_hint = get_attr_text(
        ent,
        mapping.fields.from_node_column.as_deref(),
        &["from", "from_node", "inlet", "起点井", "上游井", "起点"],
    );
    let to_hint = get_attr_text(
        ent,
        mapping.fields.to_node_column.as_deref(),
        &["to", "to_node", "outlet", "终点井", "下游井", "终点"],
    );
    let diameter = parse_sourced_diameter(
        ent,
        mapping.fields.diameter_column.as_deref(),
        &["diameter", "dn", "diam", "管径", "口径"],
        mapping.fields.diameter_unit,
        catalog,
    );
    let section_spec = parse_sourced_section_spec(
        ent,
        mapping.fields.shape_column.as_deref(),
        &["shape", "section", "断面", "截面"],
        &diameter,
    );
    let shape = parse_sourced_shape(
        ent,
        mapping.fields.shape_column.as_deref(),
        &["shape", "section", "断面", "截面"],
        &section_spec,
    );
    let len_unit = mapping.fields.length_unit.unwrap_or(LengthUnit::Meters);
    let declared_length_m = parse_sourced_length(
        ent,
        mapping.fields.length_column.as_deref(),
        &["length", "len", "管长", "长度"],
        len_unit,
    );
    let roughness = parse_sourced_f64(
        ent,
        mapping.fields.roughness_column.as_deref(),
        &["roughness", "manning_n", "hw_c", "糙率", "粗糙系数"],
    );
    let elev_unit = mapping
        .fields
        .elevation_unit
        .or(crs.vertical_unit)
        .unwrap_or(LengthUnit::Meters);
    let in_offset = parse_sourced_length(
        ent,
        mapping.fields.in_offset_column.as_deref(),
        &["in_offset", "inlet_offset", "起点管底", "上游偏移"],
        elev_unit,
    );
    let out_offset = parse_sourced_length(
        ent,
        mapping.fields.out_offset_column.as_deref(),
        &["out_offset", "outlet_offset", "终点管底", "下游偏移"],
        elev_unit,
    );
    let seed = format!(
        "{:?}|{:?}|{:?}|{}",
        ent.source.locator,
        vertices_m
            .first()
            .map(|p| (p.x.round() as i64, p.y.round() as i64)),
        vertices_m
            .last()
            .map(|p| (p.x.round() as i64, p.y.round() as i64)),
        ent.layer.as_deref().unwrap_or("")
    );
    let uid = derive_object_uid("link", &ent.source.content_blake3, &seed, &id_str);
    links.push(SemanticLink {
        uid,
        engine_id: EngineElementId::new(id_str),
        kind,
        system_tag,
        is_pressure_main,
        source_entities: vec![ent.raw_id.clone()],
        sources: vec![ent.source.clone()],
        from_id_hint: from_hint,
        to_id_hint: to_hint,
        vertices_m,
        raw_z_start_m,
        raw_z_end_m,
        diameter,
        shape,
        section_spec,
        declared_length_m,
        roughness,
        in_offset,
        out_offset,
    });
}

fn infer_tabular_role(ent: &RawEntity, mapping: &ImportMappingConfig) -> LayerRole {
    let kind_text = get_attr_text(
        ent,
        mapping.fields.node_kind_column.as_deref(),
        &["kind", "type", "节点类型", "类型"],
    );
    if let Some(k) = kind_text.as_deref() {
        let u = k.to_ascii_uppercase();
        if u.contains("RESERVOIR") || k.contains("水源") || k.contains("水库") {
            return LayerRole::ReservoirOrSource;
        }
        if u.contains("OUTFALL") || k.contains("排口") || k.contains("排放口") {
            return LayerRole::Outfall;
        }
        if u.contains("STORAGE") || u.contains("TANK") || k.contains("调蓄") || k.contains("水池")
        {
            return LayerRole::StorageOrTank;
        }
    }
    LayerRole::NodePoint
}

fn node_kind_from_role(
    role: LayerRole,
    engine: ModelKind,
    ent: &RawEntity,
    mapping: &ImportMappingConfig,
) -> SemanticNodeKind {
    if let Some(k) = get_attr_text(
        ent,
        mapping.fields.node_kind_column.as_deref(),
        &["kind", "type", "节点类型", "类型"],
    ) {
        let u = k.to_ascii_uppercase();
        if u.contains("RESERVOIR") || k.contains("水源") {
            return SemanticNodeKind::Reservoir;
        }
        if u.contains("TANK") || k.contains("水塔") || k.contains("清水池") {
            return SemanticNodeKind::Tank;
        }
        if u.contains("OUTFALL") || k.contains("排口") || k.contains("排放口") {
            return SemanticNodeKind::Outfall;
        }
        if u.contains("STORAGE") || k.contains("调蓄") {
            return SemanticNodeKind::Storage;
        }
    }
    match (engine, role) {
        (ModelKind::Epanet, LayerRole::ReservoirOrSource) => SemanticNodeKind::Reservoir,
        (ModelKind::Epanet, LayerRole::StorageOrTank) => SemanticNodeKind::Tank,
        (ModelKind::Swmm, LayerRole::Outfall) => SemanticNodeKind::Outfall,
        (ModelKind::Swmm, LayerRole::StorageOrTank) => SemanticNodeKind::Storage,
        _ => SemanticNodeKind::Junction,
    }
}

fn find_first_xy(raw: &RawLayer) -> Option<(f64, f64)> {
    for ent in &raw.entities {
        match &ent.geometry {
            RawGeometry::Point { position }
            | RawGeometry::Circle {
                center: position, ..
            }
            | RawGeometry::Text { position, .. } => {
                if position.x.is_finite() && position.y.is_finite() {
                    return Some((position.x, position.y));
                }
            }
            RawGeometry::Line { start, .. } => {
                if start.x.is_finite() && start.y.is_finite() {
                    return Some((start.x, start.y));
                }
            }
            RawGeometry::Polyline { vertices, .. } => {
                if let Some(v) = vertices.first()
                    && v.x.is_finite()
                    && v.y.is_finite()
                {
                    return Some((v.x, v.y));
                }
            }
            _ => {}
        }
    }
    None
}

fn lookup_attr<'a>(
    ent: &'a RawEntity,
    explicit: Option<&str>,
    aliases: &[&str],
) -> Option<&'a crate::hydrograph::raw::RawValue> {
    if let Some(col) = explicit {
        if let Some(v) = ent.attributes.get(col) {
            return Some(v);
        }
        for (k, v) in &ent.attributes {
            if k.eq_ignore_ascii_case(col) {
                return Some(v);
            }
        }
    }
    for alias in aliases {
        for (k, v) in &ent.attributes {
            if k.eq_ignore_ascii_case(alias) {
                return Some(v);
            }
        }
    }
    None
}

fn get_attr_text(ent: &RawEntity, explicit: Option<&str>, aliases: &[&str]) -> Option<String> {
    lookup_attr(ent, explicit, aliases).and_then(|v| v.as_non_empty_text())
}

fn parse_sourced_f64(
    ent: &RawEntity,
    explicit: Option<&str>,
    aliases: &[&str],
) -> SourcedField<f64> {
    let Some(raw) = lookup_attr(ent, explicit, aliases) else {
        return SourcedField::missing();
    };
    match raw {
        crate::hydrograph::raw::RawValue::Null => SourcedField::missing(),
        crate::hydrograph::raw::RawValue::Number(v) if v.is_finite() => {
            SourcedField::known(*v, ent.source.clone(), ValueOrigin::Source)
        }
        crate::hydrograph::raw::RawValue::Number(v) => {
            SourcedField::invalid(v.to_string(), "数值非有限".into(), ent.source.clone())
        }
        crate::hydrograph::raw::RawValue::Text(s) => {
            let t = s.trim();
            if t.is_empty() || t == "-" || t == "—" || t.eq_ignore_ascii_case("N/A") || t == "未知"
            {
                // Explicitly missing — NEVER coerce to 0!
                return SourcedField::missing();
            }
            match t.parse::<f64>() {
                Ok(v) if v.is_finite() => {
                    SourcedField::known(v, ent.source.clone(), ValueOrigin::Parsed)
                }
                _ => SourcedField::invalid(
                    t.to_owned(),
                    "无法解析为有效数值".into(),
                    ent.source.clone(),
                ),
            }
        }
        crate::hydrograph::raw::RawValue::Formula { expression, .. } => SourcedField::invalid(
            expression.clone(),
            "包含 Excel 公式，按安全红线不执行公式求值".into(),
            ent.source.clone(),
        ),
        crate::hydrograph::raw::RawValue::Bool(b) => SourcedField::invalid(
            b.to_string(),
            "布尔值不能作为数值字段".into(),
            ent.source.clone(),
        ),
    }
}

fn parse_sourced_length(
    ent: &RawEntity,
    explicit: Option<&str>,
    aliases: &[&str],
    unit: LengthUnit,
) -> SourcedField<f64> {
    let mut f = parse_sourced_f64(ent, explicit, aliases);
    if let FieldValue::Known { value } = &mut f.value {
        *value = unit.to_meters(*value);
    }
    f
}

fn parse_sourced_diameter(
    ent: &RawEntity,
    explicit: Option<&str>,
    aliases: &[&str],
    unit_hint: Option<LengthUnit>,
    catalog: &PipeCatalog,
) -> SourcedField<ParsedDiameter> {
    let Some(raw) = lookup_attr(ent, explicit, aliases) else {
        return SourcedField::missing();
    };
    match raw {
        crate::hydrograph::raw::RawValue::Null => SourcedField::missing(),
        crate::hydrograph::raw::RawValue::Number(v) => {
            if !v.is_finite() || *v <= 0.0 {
                return SourcedField::invalid(
                    v.to_string(),
                    "管径必须大于零".into(),
                    ent.source.clone(),
                );
            }
            let mm = match unit_hint {
                Some(u) => u.to_meters(*v) * 1000.0,
                None => *v,
            };
            SourcedField::known(
                ParsedDiameter {
                    raw_text: v.to_string(),
                    convention: DiameterConvention::BareNumber,
                    nominal_dn_mm: Some(mm.round() as u32),
                    outer_diameter_mm: None,
                    wall_thickness_mm: None,
                    inner_diameter_mm: Some(mm),
                    material_hint: None,
                    spec_series: None,
                    requires_confirmation: unit_hint.is_none(),
                    note: "表格数值管径".into(),
                },
                ent.source.clone(),
                ValueOrigin::Source,
            )
        }
        crate::hydrograph::raw::RawValue::Text(s) => {
            let t = s.trim();
            if t.is_empty() || t == "-" || t == "未知" {
                return SourcedField::missing();
            }
            match parse_diameter_text(t, catalog) {
                Some(mut parsed) => {
                    if parsed.convention == DiameterConvention::BareNumber
                        && let Some(u) = unit_hint
                        && let Some(raw_v) =
                            t.parse::<f64>().ok().filter(|x| x.is_finite() && *x > 0.0)
                    {
                        let mm = u.to_meters(raw_v) * 1000.0;
                        parsed.inner_diameter_mm = Some(mm);
                        parsed.nominal_dn_mm = Some(mm.round() as u32);
                        parsed.requires_confirmation = false;
                    }
                    SourcedField::known(parsed, ent.source.clone(), ValueOrigin::Parsed)
                }
                None => SourcedField::invalid(
                    t.to_owned(),
                    "无法识别管径标注或管径非正".into(),
                    ent.source.clone(),
                ),
            }
        }
        crate::hydrograph::raw::RawValue::Formula { expression, .. } => SourcedField::invalid(
            expression.clone(),
            "管径字段含公式，按安全红线不求值".into(),
            ent.source.clone(),
        ),
        crate::hydrograph::raw::RawValue::Bool(b) => {
            SourcedField::invalid(b.to_string(), "无效管径值".into(), ent.source.clone())
        }
    }
}

/// Parses a structured [`CrossSectionSpec`] from the shape/section attribute column without
/// discarding width, height, or trapezoidal side slopes (`P0-M`).
fn parse_sourced_section_spec(
    ent: &RawEntity,
    explicit: Option<&str>,
    aliases: &[&str],
    diameter: &SourcedField<ParsedDiameter>,
) -> SourcedField<CrossSectionSpec> {
    let Some(raw) = lookup_attr(ent, explicit, aliases) else {
        return SourcedField::missing();
    };
    let txt = match raw {
        crate::hydrograph::raw::RawValue::Null => return SourcedField::missing(),
        crate::hydrograph::raw::RawValue::Formula { expression, .. } => {
            return SourcedField::invalid(
                expression.clone(),
                "断面字段含公式，按安全红线不求值".into(),
                ent.source.clone(),
            );
        }
        crate::hydrograph::raw::RawValue::Bool(b) => {
            return SourcedField::invalid(b.to_string(), "无效断面类型".into(), ent.source.clone());
        }
        crate::hydrograph::raw::RawValue::Number(n) => {
            return SourcedField::invalid(
                n.to_string(),
                "断面类型不能为纯数字".into(),
                ent.source.clone(),
            );
        }
        crate::hydrograph::raw::RawValue::Text(s) => {
            let t = s.trim();
            if t.is_empty() || t == "-" || t == "—" || t.eq_ignore_ascii_case("N/A") || t == "未知"
            {
                return SourcedField::missing();
            }
            t.to_owned()
        }
    };

    let u = txt.to_ascii_uppercase();
    let dims = match extract_dimension_tokens(&txt) {
        Ok(d) => d,
        Err(reason) => return SourcedField::invalid(txt, reason, ent.source.clone()),
    };

    // 1. Open rectangular channel (MUST be checked before closed RECT!)
    if u.contains("RECT_OPEN") || txt.contains("明渠") {
        if dims.len() != 2 {
            return SourcedField::invalid(
                txt,
                "矩形明渠必须且只能提供高×宽两项尺寸（如 RECT_OPEN 1000x1500 或 明渠1.0x1.5）"
                    .into(),
                ent.source.clone(),
            );
        }
        let (g1, g2) = match resolve_length_pair_m(&dims[0], &dims[1]) {
            Ok(pair) => pair,
            Err(reason) => return SourcedField::invalid(txt, reason, ent.source.clone()),
        };
        if !g1.is_finite() || g1 <= 0.0 || !g2.is_finite() || g2 <= 0.0 {
            return SourcedField::invalid(
                txt,
                "矩形明渠高、宽必须为正有限数（负尺寸/零尺寸非法）".into(),
                ent.source.clone(),
            );
        }
        return SourcedField::known(
            CrossSectionSpec {
                shape: Shape::RectOpen,
                geom1_m: g1,
                geom2_m: Some(g2),
                geom3: None,
                geom4: None,
                barrels: Some(1),
                raw_text: txt,
            },
            ent.source.clone(),
            ValueOrigin::Parsed,
        );
    }

    // 2. Closed rectangular box culvert
    if u.contains("RECT") || txt.contains("矩形") || txt.contains("暗涵") || txt.contains("箱涵")
    {
        if dims.len() != 2 {
            return SourcedField::invalid(
                txt,
                "矩形暗涵/箱涵必须且只能提供高×宽两项尺寸（如 RECT 1200x800 或 矩形1.2x0.8），严禁按圆管或单尺寸复制处理".into(),
                ent.source.clone(),
            );
        }
        let (g1, g2) = match resolve_length_pair_m(&dims[0], &dims[1]) {
            Ok(pair) => pair,
            Err(reason) => return SourcedField::invalid(txt, reason, ent.source.clone()),
        };
        if !g1.is_finite() || g1 <= 0.0 || !g2.is_finite() || g2 <= 0.0 {
            return SourcedField::invalid(
                txt,
                "矩形断面高、宽必须为正有限数（负尺寸/零尺寸非法）".into(),
                ent.source.clone(),
            );
        }
        return SourcedField::known(
            CrossSectionSpec {
                shape: Shape::RectClosed,
                geom1_m: g1,
                geom2_m: Some(g2),
                geom3: None,
                geom4: None,
                barrels: Some(1),
                raw_text: txt,
            },
            ent.source.clone(),
            ValueOrigin::Parsed,
        );
    }

    // 3. Trapezoidal channel (depth x bottom_width x left_slope x right_slope)
    if u.contains("TRAP") || txt.contains("梯形") {
        if dims.len() != 4 {
            return SourcedField::invalid(
                txt,
                "梯形断面必须且只能提供四项参数：深×底宽×左边坡×右边坡（如 TRAP 1.2x2.0x1.5x2.5），严禁默认边坡为 1.0".into(),
                ent.source.clone(),
            );
        }
        if dims[2].unit.is_some() || dims[3].unit.is_some() {
            return SourcedField::invalid(
                txt,
                "梯形断面左右边坡为无量纲参数，不得附加长度单位".into(),
                ent.source.clone(),
            );
        }
        let (g1, g2) = match resolve_length_pair_m(&dims[0], &dims[1]) {
            Ok(pair) => pair,
            Err(reason) => return SourcedField::invalid(txt, reason, ent.source.clone()),
        };
        let g3 = dims[2].value;
        let g4 = dims[3].value;
        if !g1.is_finite()
            || g1 <= 0.0
            || !g2.is_finite()
            || g2 <= 0.0
            || !g3.is_finite()
            || g3 < 0.0
            || !g4.is_finite()
            || g4 < 0.0
        {
            return SourcedField::invalid(
                txt,
                "梯形断面深与底宽必须为正数、左右边坡必须为非负有限数（负边坡/负尺寸非法）".into(),
                ent.source.clone(),
            );
        }
        return SourcedField::known(
            CrossSectionSpec {
                shape: Shape::Trapezoidal,
                geom1_m: g1,
                geom2_m: Some(g2),
                geom3: Some(g3),
                geom4: Some(g4),
                barrels: Some(1),
                raw_text: txt,
            },
            ent.source.clone(),
            ValueOrigin::Parsed,
        );
    }

    // 4. Circular section
    if u.contains("CIRC") || txt.contains("圆") {
        if dims.len() > 1 {
            return SourcedField::invalid(
                txt,
                "圆形断面只能提供单个直径尺寸参数".into(),
                ent.source.clone(),
            );
        }
        if let Some(d0) = dims.first() {
            let g1 = resolve_single_length_m(d0);
            if g1.is_finite() && g1 > 0.0 {
                return SourcedField::known(
                    CrossSectionSpec {
                        shape: Shape::Circular,
                        geom1_m: g1,
                        geom2_m: None,
                        geom3: None,
                        geom4: None,
                        barrels: Some(1),
                        raw_text: txt,
                    },
                    ent.source.clone(),
                    ValueOrigin::Parsed,
                );
            }
            return SourcedField::invalid(
                txt,
                "圆形断面直径必须为正有限数".into(),
                ent.source.clone(),
            );
        }
        if let Some(pd) = diameter.value.known()
            && let Some(id_mm) = pd.inner_diameter_mm.filter(|v| v.is_finite() && *v > 0.0)
        {
            return SourcedField::known(
                CrossSectionSpec {
                    shape: Shape::Circular,
                    geom1_m: id_mm / 1000.0,
                    geom2_m: None,
                    geom3: None,
                    geom4: None,
                    barrels: Some(1),
                    raw_text: txt,
                },
                ent.source.clone(),
                ValueOrigin::Parsed,
            );
        }
        return SourcedField::missing();
    }

    SourcedField::invalid(
        txt,
        "未支持的断面类型或缺少标准断面尺寸定义".into(),
        ent.source.clone(),
    )
}

#[derive(Debug, Clone, Copy)]
struct DimToken {
    value: f64,
    unit: Option<LengthUnit>,
}

fn is_dim_number_start(bytes: &[u8], i: usize) -> bool {
    let starts_digit_or_dot = |idx: usize| -> bool {
        idx < bytes.len()
            && (bytes[idx].is_ascii_digit()
                || (bytes[idx] == b'.' && idx + 1 < bytes.len() && bytes[idx + 1].is_ascii_digit()))
    };
    if starts_digit_or_dot(i) {
        return true;
    }
    if (bytes[i] == b'-' || bytes[i] == b'+') && i + 1 < bytes.len() {
        return starts_digit_or_dot(i + 1);
    }
    false
}

fn parse_dimension_unit(bytes: &[u8]) -> (Option<LengthUnit>, usize) {
    let eq =
        |idx: usize, ch: u8| -> bool { idx < bytes.len() && bytes[idx].to_ascii_lowercase() == ch };
    if bytes.len() >= 2 && eq(0, b'm') && eq(1, b'm') {
        (Some(LengthUnit::Millimeters), 2)
    } else if bytes.len() >= 2 && eq(0, b'c') && eq(1, b'm') {
        (Some(LengthUnit::Centimeters), 2)
    } else if !bytes.is_empty() && eq(0, b'm') {
        (Some(LengthUnit::Meters), 1)
    } else {
        (None, 0)
    }
}

fn extract_dimension_tokens(text: &str) -> Result<Vec<DimToken>, String> {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && !is_dim_number_start(bytes, i) {
        i += 1;
    }
    if i >= bytes.len() {
        return Ok(Vec::new());
    }
    let mut tokens = Vec::new();
    let mut expect_token = true;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if !expect_token {
            let is_ascii_sep = matches!(bytes[i], b'x' | b'X' | b'*' | b',');
            let is_mul_sep = text[i..].starts_with('×');
            if !is_ascii_sep && !is_mul_sep {
                return Err(format!(
                    "断面尺寸参数之间缺少有效分隔符或存在尾随非法字符: {}",
                    &text[i..]
                ));
            }
            i += if is_mul_sep { '×'.len_utf8() } else { 1 };
            expect_token = true;
            continue;
        }
        let start = i;
        let mut negative = false;
        if bytes[i] == b'-' {
            negative = true;
            i += 1;
        } else if bytes[i] == b'+' {
            i += 1;
        }
        let num_start = i;
        let mut has_digit = false;
        let mut has_dot = false;
        while i < bytes.len() {
            let c = bytes[i];
            if c.is_ascii_digit() {
                has_digit = true;
                i += 1;
            } else if c == b'.' && !has_dot {
                has_dot = true;
                i += 1;
            } else {
                break;
            }
        }
        if !has_digit {
            return Err(format!("断面尺寸参数格式非法: {}", &text[start..]));
        }
        let mut value: f64 = text[num_start..i]
            .parse()
            .map_err(|_| "断面尺寸数值无法解析".to_owned())?;
        if !value.is_finite() {
            return Err("断面尺寸数值非有限".into());
        }
        if negative {
            value = -value;
        }
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let unit_start = i;
        let (unit, consumed) = parse_dimension_unit(&bytes[i..]);
        i += consumed;
        if i < bytes.len() && bytes[i].is_ascii_alphabetic() && !matches!(bytes[i], b'x' | b'X') {
            let mut end = i;
            while end < bytes.len() && bytes[end].is_ascii_alphabetic() {
                end += 1;
            }
            return Err(format!(
                "断面尺寸单位非法或无法识别: {}",
                &text[unit_start..end]
            ));
        }
        tokens.push(DimToken { value, unit });
        expect_token = false;
    }
    if !tokens.is_empty() && expect_token {
        return Err("断面尺寸参数以分隔符结尾，缺少完整参数".into());
    }
    Ok(tokens)
}

fn resolve_single_length_m(tok: &DimToken) -> f64 {
    match tok.unit {
        Some(u) => u.to_meters(tok.value),
        None => {
            if tok.value.abs() >= 50.0 {
                tok.value / 1000.0
            } else {
                tok.value
            }
        }
    }
}

fn resolve_length_pair_m(a: &DimToken, b: &DimToken) -> Result<(f64, f64), String> {
    match (a.unit, b.unit) {
        (Some(ua), Some(ub)) => Ok((ua.to_meters(a.value), ub.to_meters(b.value))),
        (None, None) => {
            let a_is_mm = a.value.abs() >= 50.0;
            let b_is_mm = b.value.abs() >= 50.0;
            if a_is_mm != b_is_mm {
                Err("断面尺寸缺少显式单位且两参数量级不一致，无法确定采用 m 还是 mm".into())
            } else if a_is_mm {
                Ok((a.value / 1000.0, b.value / 1000.0))
            } else {
                Ok((a.value, b.value))
            }
        }
        _ => Err("断面尺寸必须同时提供单位或同时省略单位，禁止混用不确定单位".into()),
    }
}

fn parse_sourced_shape(
    ent: &RawEntity,
    explicit: Option<&str>,
    aliases: &[&str],
    section_spec: &SourcedField<CrossSectionSpec>,
) -> SourcedField<Shape> {
    match &section_spec.value {
        FieldValue::Known { value } => SourcedField {
            value: FieldValue::Known {
                value: value.shape.clone(),
            },
            sources: section_spec.sources.clone(),
            origin: section_spec.origin,
            confirmed: section_spec.confirmed,
        },
        FieldValue::Invalid { raw, reason } => SourcedField {
            value: FieldValue::Invalid {
                raw: raw.clone(),
                reason: reason.clone(),
            },
            sources: section_spec.sources.clone(),
            origin: section_spec.origin,
            confirmed: false,
        },
        FieldValue::Conflict { candidates } => SourcedField {
            value: FieldValue::Conflict {
                candidates: candidates.iter().map(|c| c.shape.clone()).collect(),
            },
            sources: section_spec.sources.clone(),
            origin: section_spec.origin,
            confirmed: false,
        },
        FieldValue::Missing => {
            if let Some(txt) = get_attr_text(ent, explicit, aliases) {
                let u = txt.to_ascii_uppercase();
                if u.contains("CIRC") || txt.contains("圆") {
                    return SourcedField::known(
                        Shape::Circular,
                        ent.source.clone(),
                        ValueOrigin::Parsed,
                    );
                }
            }
            SourcedField::missing()
        }
    }
}
