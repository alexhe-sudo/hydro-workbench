//! Safe GeoJSON (RFC 7946) parser for HydroGraph Layer 1 (`RawLayer`).
//!
//! Features:
//! - Allocation-free pre-DOM JSON preflight: container depth (`<= budget.max_json_depth`, default 32),
//!   total value/key node count (`<= budget.max_json_nodes`, default 1,000,000), string/escape and
//!   object-member conservative memory cost charged to the shared [`ExpandedMemoryMeter`] before
//!   `serde_json` builds any DOM.
//! - Supports `Point`, `LineString`, `MultiLineString`, `Feature`, and `FeatureCollection`.
//! - Records `feature_index`, `feature_id`, RFC 6901 `json_pointer`, and `sub_geometry_index`.
//! - Rejects NaN / Infinity / malformed coordinates and oversized vertex counts.
//! - Surfaces unsupported GeoJSON geometry types (`Polygon`, etc.) explicitly as `RawGeometry::Unsupported`.

use crate::import::safety::{
    ExpandedMemoryMeter, ImportError, ImportSafetyBudget, estimate_raw_value_bytes, validate_finite,
};
use hydro_domain::hydrograph::{
    Point3D, PolylineVertex, RawEntity, RawGeometry, RawLayer, RawValue, SourceEntityId,
    SourceLocator, SourceRef, SourceSnapshotMeta,
};
use serde_json::Value;
use std::collections::BTreeMap;

pub const GEOJSON_PARSER_VERSION: &str = "hydro-geojson-rfc7946-v1";

/// Parses UTF-8 GeoJSON bytes into Layer 1 [`RawLayer`].
pub fn parse_geojson(
    meta: &mut SourceSnapshotMeta,
    bytes: &[u8],
    budget: &ImportSafetyBudget,
) -> Result<RawLayer, ImportError> {
    let mut meter = ExpandedMemoryMeter::new(budget);
    parse_geojson_with_meter(meta, bytes, budget, &mut meter)
}

/// Parses UTF-8 GeoJSON bytes into Layer 1 [`RawLayer`] while charging a shared [`ExpandedMemoryMeter`].
pub fn parse_geojson_with_meter(
    meta: &mut SourceSnapshotMeta,
    bytes: &[u8],
    budget: &ImportSafetyBudget,
    meter: &mut ExpandedMemoryMeter,
) -> Result<RawLayer, ImportError> {
    let text = std::str::from_utf8(bytes).map_err(|_| {
        ImportError::bad_input(
            "IMPORT_GEOJSON_INVALID_UTF8",
            "GeoJSON 文件不是有效的 UTF-8 编码，请转换为 UTF-8 后导入",
        )
    })?;
    let trimmed = text.strip_prefix('\u{FEFF}').unwrap_or(text);

    // Allocation-free preflight scan BEFORE serde_json builds a DOM: enforces container depth,
    // total node count, string/escape and object-member overhead, and charges the conservative
    // memory estimate to the shared meter.
    let estimated_bytes = scan_json_preflight(
        trimmed.as_bytes(),
        budget.max_json_depth,
        budget.max_json_nodes,
    )?;
    meter.charge_bytes(trimmed.len() as u64, "GeoJSON 原始文档解析")?;
    meter.charge_bytes(estimated_bytes, "GeoJSON DOM 预检保守估算")?;

    let root: Value = serde_json::from_str(trimmed).map_err(|e| {
        ImportError::bad_input(
            "IMPORT_GEOJSON_SYNTAX",
            format!("GeoJSON 语法解析失败: {e}"),
        )
    })?;

    let root_obj = root.as_object().ok_or_else(|| {
        ImportError::bad_input(
            "IMPORT_GEOJSON_NOT_OBJECT",
            "GeoJSON 根节点必须是 JSON 对象",
        )
    })?;
    let root_type = root_obj
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            ImportError::bad_input("IMPORT_GEOJSON_MISSING_TYPE", "GeoJSON 缺少 type 字段")
        })?;

    let default_layer = format!("geojson:{}", meta.filename);
    let mut entities: Vec<RawEntity> = Vec::new();
    let mut unsupported_count = 0u64;
    let mut seq = 1u64;

    match root_type {
        "FeatureCollection" => {
            let features = root_obj
                .get("features")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    ImportError::bad_input(
                        "IMPORT_GEOJSON_BAD_FEATURES",
                        "FeatureCollection 缺少 features 数组",
                    )
                })?;
            for (idx, feat) in features.iter().enumerate() {
                parse_feature_value(
                    feat,
                    idx as u64,
                    &format!("/features/{idx}"),
                    &default_layer,
                    meta,
                    &mut entities,
                    &mut unsupported_count,
                    &mut seq,
                    budget,
                    meter,
                )?;
            }
        }
        "Feature" => {
            parse_feature_value(
                &root,
                0,
                "",
                &default_layer,
                meta,
                &mut entities,
                &mut unsupported_count,
                &mut seq,
                budget,
                meter,
            )?;
        }
        "Point" | "LineString" | "MultiLineString" | "Polygon" | "MultiPolygon" | "MultiPoint"
        | "GeometryCollection" => {
            parse_geometry_value(
                &root,
                0,
                None,
                "",
                &default_layer,
                &BTreeMap::new(),
                meta,
                &mut entities,
                &mut unsupported_count,
                &mut seq,
                budget,
                meter,
            )?;
        }
        other => {
            return Err(ImportError::bad_input(
                "IMPORT_GEOJSON_UNKNOWN_TYPE",
                format!("不支持的 GeoJSON 根类型: {other}"),
            ));
        }
    }

    meta.parser_version = GEOJSON_PARSER_VERSION.to_owned();
    meta.entity_count = entities.len() as u64;
    meta.unsupported_count = unsupported_count;
    Ok(RawLayer { entities })
}

/// Scans raw JSON bytes to enforce maximum container nesting depth BEFORE invoking `serde_json`.
pub fn check_json_nesting_depth(bytes: &[u8], max_depth: usize) -> Result<(), ImportError> {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for &b in bytes {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth += 1;
                if depth > max_depth {
                    return Err(json_depth_exceeded_error(max_depth));
                }
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
    Ok(())
}

fn json_depth_exceeded_error(max_depth: usize) -> ImportError {
    ImportError::budget_exceeded(
        "IMPORT_JSON_DEPTH_EXCEEDED",
        format!("GeoJSON 嵌套深度超过安全上限 {max_depth} 层，已拒绝解析"),
    )
}

/// Conservative per-node DOM overhead (serde_json::Value enum + allocator slot).
const JSON_NODE_COST_BYTES: u64 = 64;
/// Conservative per-container overhead (Map/Vec backing storage header).
const JSON_CONTAINER_COST_BYTES: u64 = 64;
/// Conservative per-string header/allocation overhead.
const JSON_STRING_HEADER_COST_BYTES: u64 = 32;
/// Conservative overhead per JSON escape sequence (including `\uXXXX` decoding/validation).
const JSON_ESCAPE_COST_BYTES: u64 = 8;
/// Conservative per-object-member overhead (Map entry + key bookkeeping).
const JSON_OBJECT_MEMBER_COST_BYTES: u64 = 96;

fn json_node_budget_exceeded_error(nodes: usize, max_nodes: usize) -> ImportError {
    ImportError::budget_exceeded(
        "EXPANDED_MEMORY_BUDGET_EXCEEDED",
        format!(
            "GeoJSON JSON 值/键节点数量超过安全上限 {max_nodes}（预检已累计 {nodes} 个节点），已在 DOM 解析前中止"
        ),
    )
}

fn is_json_token_delimiter(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b',' | b':' | b'{' | b'}' | b'[' | b']' | b'"')
}

/// Allocation-free lexical preflight over raw JSON bytes.
///
/// Counts every value/container/key node, tracks container depth, string raw bytes, escape
/// sequences, and object-member overhead; returns a conservative memory estimate to be charged
/// against the shared [`ExpandedMemoryMeter`] before `serde_json` is invoked.
fn scan_json_preflight(
    bytes: &[u8],
    max_depth: usize,
    max_nodes: usize,
) -> Result<u64, ImportError> {
    let mut depth = 0usize;
    let mut nodes = 0usize;
    let mut estimated_bytes = 0u64;
    let mut i = 0usize;

    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                let start = i;
                i += 1;
                let mut escapes = 0u64;
                while i < bytes.len() {
                    match bytes[i] {
                        b'\\' => {
                            escapes = escapes.saturating_add(1);
                            i = i.saturating_add(2);
                        }
                        b'"' => {
                            i += 1;
                            break;
                        }
                        _ => i += 1,
                    }
                }
                let end = i.min(bytes.len());
                let raw_len = (end - start) as u64;
                let mut j = i;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                let is_object_key = j < bytes.len() && bytes[j] == b':';
                nodes = nodes.saturating_add(1);
                let mut node_cost = JSON_NODE_COST_BYTES
                    .saturating_add(JSON_STRING_HEADER_COST_BYTES)
                    .saturating_add(raw_len)
                    .saturating_add(escapes.saturating_mul(JSON_ESCAPE_COST_BYTES));
                if is_object_key {
                    node_cost = node_cost.saturating_add(JSON_OBJECT_MEMBER_COST_BYTES);
                }
                estimated_bytes = estimated_bytes.saturating_add(node_cost);
                if nodes > max_nodes {
                    return Err(json_node_budget_exceeded_error(nodes, max_nodes));
                }
            }
            b'{' | b'[' => {
                depth = depth.saturating_add(1);
                if depth > max_depth {
                    return Err(json_depth_exceeded_error(max_depth));
                }
                nodes = nodes.saturating_add(1);
                estimated_bytes = estimated_bytes
                    .saturating_add(JSON_NODE_COST_BYTES)
                    .saturating_add(JSON_CONTAINER_COST_BYTES);
                if nodes > max_nodes {
                    return Err(json_node_budget_exceeded_error(nodes, max_nodes));
                }
                i += 1;
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b'-' | b'0'..=b'9' | b't' | b'f' | b'n' => {
                i += 1;
                while i < bytes.len() && !is_json_token_delimiter(bytes[i]) {
                    i += 1;
                }
                nodes = nodes.saturating_add(1);
                estimated_bytes = estimated_bytes.saturating_add(JSON_NODE_COST_BYTES);
                if nodes > max_nodes {
                    return Err(json_node_budget_exceeded_error(nodes, max_nodes));
                }
            }
            b':' | b',' => i += 1,
            _ => i += 1,
        }
    }
    Ok(estimated_bytes)
}

#[allow(clippy::too_many_arguments)]
fn parse_feature_value(
    feat: &Value,
    feature_index: u64,
    pointer_prefix: &str,
    default_layer: &str,
    meta: &SourceSnapshotMeta,
    entities: &mut Vec<RawEntity>,
    unsupported_count: &mut u64,
    seq: &mut u64,
    budget: &ImportSafetyBudget,
    meter: &mut ExpandedMemoryMeter,
) -> Result<(), ImportError> {
    let obj = feat.as_object().ok_or_else(|| {
        ImportError::bad_input(
            "IMPORT_GEOJSON_BAD_FEATURE",
            format!("GeoJSON {pointer_prefix} 不是有效的 Feature 对象"),
        )
    })?;
    let feature_id = obj.get("id").and_then(|v| match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    });

    let mut attributes = BTreeMap::new();
    if let Some(fid) = &feature_id {
        meter.charge_bytes((fid.len() + 66) as u64, "GeoJSON Feature ID")?;
        attributes.insert("id".into(), RawValue::Text(fid.clone()));
    }
    let mut layer = default_layer.to_owned();
    if let Some(props) = obj.get("properties").and_then(Value::as_object) {
        for (k, v) in props {
            if k.len() > budget.max_field_bytes {
                return Err(ImportError::budget_exceeded(
                    "IMPORT_FIELD_TOO_LARGE",
                    "GeoJSON 属性键长度超出上限",
                ));
            }
            if k.eq_ignore_ascii_case("layer")
                && let Some(ls) = v.as_str()
                && !ls.trim().is_empty()
            {
                layer = ls.trim().to_owned();
            }
            let raw_val =
                json_to_raw_value(v, budget, &format!("{pointer_prefix}/properties/{k}"))?;
            meter.charge_bytes(
                k.len() as u64 + estimate_raw_value_bytes(&raw_val) + 64,
                "GeoJSON Feature 属性",
            )?;
            attributes.insert(k.clone(), raw_val);
        }
    }

    let geom_ptr = format!("{pointer_prefix}/geometry");
    match obj.get("geometry") {
        Some(geom) if !geom.is_null() => parse_geometry_value(
            geom,
            feature_index,
            feature_id,
            &geom_ptr,
            &layer,
            &attributes,
            meta,
            entities,
            unsupported_count,
            seq,
            budget,
            meter,
        ),
        _ => {
            if entities.len() >= budget.max_entities {
                return Err(ImportError::budget_exceeded(
                    "IMPORT_ENTITY_BUDGET_EXCEEDED",
                    format!("GeoJSON 图元数量超出上限 {}", budget.max_entities),
                ));
            }
            let entity_bytes = (meta.source_id.len()
                + meta.content_blake3.len()
                + GEOJSON_PARSER_VERSION.len()
                + layer.len()
                + geom_ptr.len()
                + feature_id.as_deref().map_or(0, str::len)
                + 160) as u64;
            meter.charge_bytes(entity_bytes, "GeoJSON 空几何要素")?;
            *unsupported_count += 1;
            let raw_id = SourceEntityId::new(format!("{}-gj-{:06}", meta.source_id, *seq));
            *seq += 1;
            entities.push(RawEntity {
                raw_id,
                source: SourceRef {
                    source_id: meta.source_id.clone(),
                    content_blake3: meta.content_blake3.clone(),
                    parser_version: GEOJSON_PARSER_VERSION.to_owned(),
                    locator: SourceLocator::GeoJson {
                        feature_index,
                        feature_id,
                        json_pointer: geom_ptr,
                        sub_geometry_index: None,
                    },
                },
                layer: Some(layer),
                geometry: RawGeometry::Unsupported {
                    raw_type: "NullGeometry".into(),
                    reason: "GeoJSON Feature 缺少几何体".into(),
                },
                attributes,
            });
            Ok(())
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn parse_geometry_value(
    geom: &Value,
    feature_index: u64,
    feature_id: Option<String>,
    json_pointer: &str,
    layer: &str,
    attributes: &BTreeMap<String, RawValue>,
    meta: &SourceSnapshotMeta,
    entities: &mut Vec<RawEntity>,
    unsupported_count: &mut u64,
    seq: &mut u64,
    budget: &ImportSafetyBudget,
    meter: &mut ExpandedMemoryMeter,
) -> Result<(), ImportError> {
    let gobj = geom.as_object().ok_or_else(|| {
        ImportError::bad_input(
            "IMPORT_GEOJSON_BAD_GEOMETRY",
            format!("GeoJSON {json_pointer} 几何字段不是对象"),
        )
    })?;
    let gtype = gobj.get("type").and_then(Value::as_str).ok_or_else(|| {
        ImportError::bad_input(
            "IMPORT_GEOJSON_MISSING_GEOM_TYPE",
            format!("GeoJSON {json_pointer} 缺少几何 type"),
        )
    })?;

    let attrs_clone_bytes: u64 = attributes
        .iter()
        .map(|(k, v)| k.len() as u64 + estimate_raw_value_bytes(v) + 64)
        .sum();
    let base_entity_bytes = (meta.source_id.len()
        + meta.content_blake3.len()
        + GEOJSON_PARSER_VERSION.len()
        + layer.len()
        + json_pointer.len()
        + feature_id.as_deref().map_or(0, str::len)
        + 128) as u64
        + attrs_clone_bytes;

    let mut push_entity = |raw_geom: RawGeometry,
                           sub_idx: Option<u32>,
                           meter: &mut ExpandedMemoryMeter|
     -> Result<(), ImportError> {
        if entities.len() >= budget.max_entities {
            return Err(ImportError::budget_exceeded(
                "IMPORT_ENTITY_BUDGET_EXCEEDED",
                format!("GeoJSON 图元数量超出上限 {}", budget.max_entities),
            ));
        }
        meter.charge_bytes(base_entity_bytes, "GeoJSON 要素与属性展开")?;
        let raw_id = SourceEntityId::new(format!("{}-gj-{:06}", meta.source_id, *seq));
        *seq += 1;
        entities.push(RawEntity {
            raw_id,
            source: SourceRef {
                source_id: meta.source_id.clone(),
                content_blake3: meta.content_blake3.clone(),
                parser_version: GEOJSON_PARSER_VERSION.to_owned(),
                locator: SourceLocator::GeoJson {
                    feature_index,
                    feature_id: feature_id.clone(),
                    json_pointer: json_pointer.to_owned(),
                    sub_geometry_index: sub_idx,
                },
            },
            layer: Some(layer.to_owned()),
            geometry: raw_geom,
            attributes: attributes.clone(),
        });
        Ok(())
    };

    match gtype {
        "Point" => {
            let coords = gobj.get("coordinates").ok_or_else(|| {
                ImportError::bad_input("IMPORT_GEOJSON_NO_COORDS", "Point 缺少 coordinates")
            })?;
            meter.charge_vertices(1, "GeoJSON Point 顶点")?;
            meter.charge_bytes(32, "GeoJSON Point 坐标")?;
            let pt = parse_position(coords, json_pointer)?;
            push_entity(RawGeometry::Point { position: pt }, None, meter)?;
        }
        "LineString" => {
            let coords = gobj
                .get("coordinates")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    ImportError::bad_input(
                        "IMPORT_GEOJSON_NO_COORDS",
                        "LineString 缺少 coordinates 数组",
                    )
                })?;
            let verts = parse_linestring(coords, json_pointer, budget, meter)?;
            push_entity(
                RawGeometry::Polyline {
                    vertices: verts,
                    closed: false,
                },
                None,
                meter,
            )?;
        }
        "MultiLineString" => {
            let lines = gobj
                .get("coordinates")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    ImportError::bad_input(
                        "IMPORT_GEOJSON_NO_COORDS",
                        "MultiLineString 缺少 coordinates 数组",
                    )
                })?;
            for (sub_i, line_val) in lines.iter().enumerate() {
                let coords = line_val.as_array().ok_or_else(|| {
                    ImportError::bad_input(
                        "IMPORT_GEOJSON_BAD_COORDS",
                        format!("{json_pointer}/coordinates/{sub_i} 不是坐标数组"),
                    )
                })?;
                let verts = parse_linestring(
                    coords,
                    &format!("{json_pointer}/coordinates/{sub_i}"),
                    budget,
                    meter,
                )?;
                push_entity(
                    RawGeometry::Polyline {
                        vertices: verts,
                        closed: false,
                    },
                    Some(sub_i as u32),
                    meter,
                )?;
            }
        }
        other => {
            *unsupported_count += 1;
            push_entity(
                RawGeometry::Unsupported {
                    raw_type: other.to_owned(),
                    reason: format!(
                        "GeoJSON 几何类型 {other} 不在 0D2 管网点线支持范围内，已显式记录"
                    ),
                },
                None,
                meter,
            )?;
        }
    }
    Ok(())
}

fn parse_position(val: &Value, ptr: &str) -> Result<Point3D, ImportError> {
    let arr = val.as_array().ok_or_else(|| {
        ImportError::bad_input(
            "IMPORT_GEOJSON_BAD_COORD",
            format!("{ptr} 坐标点必须是数组"),
        )
    })?;
    if arr.len() < 2 {
        return Err(ImportError::bad_input(
            "IMPORT_GEOJSON_BAD_COORD",
            format!("{ptr} 坐标点至少需要 [x, y] 两项"),
        ));
    }
    let x = arr[0].as_f64().ok_or_else(|| {
        ImportError::bad_input("IMPORT_GEOJSON_BAD_COORD", format!("{ptr} X 非数字"))
    })?;
    let y = arr[1].as_f64().ok_or_else(|| {
        ImportError::bad_input("IMPORT_GEOJSON_BAD_COORD", format!("{ptr} Y 非数字"))
    })?;
    let x = validate_finite(x, &format!("{ptr} X"))?;
    let y = validate_finite(y, &format!("{ptr} Y"))?;
    let z = match arr.get(2) {
        Some(zv) if !zv.is_null() => {
            let zf = zv.as_f64().ok_or_else(|| {
                ImportError::bad_input("IMPORT_GEOJSON_BAD_COORD", format!("{ptr} Z 非数字"))
            })?;
            Some(validate_finite(zf, &format!("{ptr} Z"))?)
        }
        _ => None,
    };
    Ok(Point3D { x, y, z })
}

fn parse_linestring(
    arr: &[Value],
    ptr: &str,
    budget: &ImportSafetyBudget,
    meter: &mut ExpandedMemoryMeter,
) -> Result<Vec<PolylineVertex>, ImportError> {
    if arr.len() > budget.max_vertices_per_entity {
        return Err(ImportError::budget_exceeded(
            "IMPORT_VERTEX_BUDGET_EXCEEDED",
            format!(
                "GeoJSON 线要素 {ptr} 顶点数量 {} 超出安全上限 {}",
                arr.len(),
                budget.max_vertices_per_entity
            ),
        ));
    }
    meter.charge_vertices(arr.len(), "GeoJSON LineString 顶点")?;
    meter.charge_bytes(
        (arr.len() as u64).saturating_mul(std::mem::size_of::<PolylineVertex>() as u64),
        "GeoJSON LineString 顶点",
    )?;
    let mut verts = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let pt = parse_position(item, &format!("{ptr}[{idx}]"))?;
        verts.push(PolylineVertex {
            x: pt.x,
            y: pt.y,
            z: pt.z,
            bulge: 0.0,
        });
    }
    Ok(verts)
}

fn json_to_raw_value(
    v: &Value,
    budget: &ImportSafetyBudget,
    ctx: &str,
) -> Result<RawValue, ImportError> {
    Ok(match v {
        Value::Null => RawValue::Null,
        Value::Bool(b) => RawValue::Bool(*b),
        Value::Number(n) => {
            let f = n.as_f64().ok_or_else(|| {
                ImportError::bad_input(
                    "IMPORT_GEOJSON_BAD_NUMBER",
                    format!("{ctx} 数值超出 f64 范围"),
                )
            })?;
            RawValue::Number(validate_finite(f, ctx)?)
        }
        Value::String(s) => {
            if s.len() > budget.max_field_bytes {
                return Err(ImportError::budget_exceeded(
                    "IMPORT_FIELD_TOO_LARGE",
                    format!("{ctx} 字段长度超出上限 {} 字节", budget.max_field_bytes),
                ));
            }
            if s.trim().is_empty() {
                RawValue::Null
            } else {
                RawValue::Text(s.clone())
            }
        }
        other => {
            let encoded = other.to_string();
            if encoded.len() > budget.max_field_bytes {
                return Err(ImportError::budget_exceeded(
                    "IMPORT_FIELD_TOO_LARGE",
                    format!("{ctx} 复合属性长度超出上限 {} 字节", budget.max_field_bytes),
                ));
            }
            RawValue::Text(encoded)
        }
    })
}
