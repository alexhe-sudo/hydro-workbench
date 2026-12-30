//! Restricted ASCII DXF group-code state machine parser for HydroGraph Layer 1 (`RawLayer`).
//!
//! Supports `LINE`, `LWPOLYLINE` (including bulge & elevation Z), `POLYLINE`+`VERTEX`+`SEQEND`,
//! `POINT`, `CIRCLE`, `ARC`, `TEXT`, `MTEXT`, `BLOCKS`/`BLOCK`/`ENDBLK`, and `INSERT`+`ATTRIB`
//! (with bounded recursion depth & cycle detection). Any unsupported CAD primitive (`SPLINE`,
//! `ELLIPSE`, `3DFACE`, etc.) is emitted explicitly as `RawGeometry::Unsupported` so nothing
//! potentially affecting network topology is silently dropped.

use crate::import::safety::{
    ExpandedMemoryMeter, ImportError, ImportSafetyBudget, estimate_raw_value_bytes, validate_finite,
};
use hydro_domain::hydrograph::{
    BlockTransform2D, MAX_CURVE_SAGITTA_M, Point3D, PolylineVertex, RawEntity, RawGeometry,
    RawLayer, RawValue, SourceEntityId, SourceLocator, SourceRef, SourceSnapshotMeta,
    bulge_arc_steps, curve_discretization_steps,
};
use std::collections::BTreeMap;

pub const DXF_PARSER_VERSION: &str = "hydro-dxf-ascii-v1";

#[derive(Debug, Clone)]
struct GroupPair {
    code: i32,
    value: String,
    byte_offset: u64,
    byte_end: u64,
}

#[derive(Debug, Clone)]
struct ParsedBlockDef {
    base_point: Point3D,
    entities: Vec<DxfEntityRecord>,
}

#[derive(Debug, Clone)]
struct DxfEntityRecord {
    entity_type: String,
    layer: String,
    handle: Option<String>,
    byte_offset: u64,
    byte_len: u64,
    geometry: DxfParsedGeom,
    attributes: BTreeMap<String, RawValue>,
}

#[derive(Debug, Clone)]
enum DxfParsedGeom {
    Geometry(RawGeometry),
    Insert {
        block_name: String,
        transform: BlockTransform2D,
        attribs: BTreeMap<String, String>,
    },
}

/// Parses an ASCII DXF byte stream into Layer 1 [`RawLayer`], updating `meta` statistics.
pub fn parse_dxf(
    meta: &mut SourceSnapshotMeta,
    bytes: &[u8],
    budget: &ImportSafetyBudget,
) -> Result<RawLayer, ImportError> {
    let mut meter = ExpandedMemoryMeter::new(budget);
    parse_dxf_with_meter(meta, bytes, budget, &mut meter)
}

/// Parses an ASCII DXF byte stream into Layer 1 [`RawLayer`] while charging a shared [`ExpandedMemoryMeter`].
pub fn parse_dxf_with_meter(
    meta: &mut SourceSnapshotMeta,
    bytes: &[u8],
    budget: &ImportSafetyBudget,
    meter: &mut ExpandedMemoryMeter,
) -> Result<RawLayer, ImportError> {
    if bytes.starts_with(b"AutoCAD Binary DXF") {
        return Err(ImportError::unsupported_format(
            "IMPORT_UNSUPPORTED_BINARY_DXF",
            "检测到二进制 DXF 格式，不支持直接解析",
            "请在 CAD 软件中另存为 ASCII DXF 后导入",
        ));
    }
    let text = std::str::from_utf8(bytes).map_err(|_| {
        ImportError::bad_input(
            "IMPORT_DXF_INVALID_UTF8",
            "ASCII DXF 文件包含非 UTF-8 字节序列，请另存为 UTF-8 / ASCII DXF（R2007+）后导入",
        )
    })?;
    let trimmed_text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let pairs = tokenize_dxf_pairs(trimmed_text, budget, meter)?;
    if pairs.is_empty() {
        return Err(ImportError::bad_input(
            "IMPORT_DXF_EMPTY",
            "DXF 文件不包含任何有效组码",
        ));
    }

    let mut blocks: BTreeMap<String, ParsedBlockDef> = BTreeMap::new();
    let mut top_entities: Vec<DxfEntityRecord> = Vec::new();

    let mut i = 0usize;
    while i < pairs.len() {
        if pairs[i].code == 0 && pairs[i].value.eq_ignore_ascii_case("SECTION") {
            i += 1;
            let section_name = if i < pairs.len() && pairs[i].code == 2 {
                let name = pairs[i].value.trim().to_ascii_uppercase();
                i += 1;
                name
            } else {
                String::new()
            };

            match section_name.as_str() {
                "BLOCKS" => {
                    i = parse_blocks_section(&pairs, i, &mut blocks, budget, meter)?;
                }
                "ENTITIES" => {
                    i = parse_entities_until(
                        &pairs,
                        i,
                        "ENDSEC",
                        &mut top_entities,
                        budget,
                        meter,
                    )?;
                }
                _ => {
                    // Skip HEADER / TABLES / CLASSES / OBJECTS safely until ENDSEC
                    while i < pairs.len() {
                        if pairs[i].code == 0 && pairs[i].value.eq_ignore_ascii_case("ENDSEC") {
                            i += 1;
                            break;
                        }
                        i += 1;
                    }
                }
            }
        } else {
            i += 1;
        }
    }

    let mut entities: Vec<RawEntity> = Vec::new();
    let mut unsupported_count: u64 = 0;
    let mut seq: u64 = 1;
    let mut block_stack: Vec<String> = Vec::new();
    let identity = Affine2D::identity();

    for rec in &top_entities {
        emit_entity_record(
            rec,
            meta,
            &blocks,
            &identity,
            &mut block_stack,
            None,
            &mut entities,
            &mut unsupported_count,
            &mut seq,
            budget,
            meter,
        )?;
    }

    meta.parser_version = DXF_PARSER_VERSION.to_owned();
    meta.entity_count = entities.len() as u64;
    meta.unsupported_count = unsupported_count;
    Ok(RawLayer { entities })
}

fn tokenize_dxf_pairs(
    text: &str,
    budget: &ImportSafetyBudget,
    meter: &mut ExpandedMemoryMeter,
) -> Result<Vec<GroupPair>, ImportError> {
    let mut lines: Vec<(&str, u64, u64)> = Vec::new();
    let mut offset = 0u64;
    for raw_line in text.split_inclusive('\n') {
        let len = raw_line.len() as u64;
        let clean = raw_line.trim_end_matches(['\r', '\n']);
        lines.push((clean, offset, offset + len));
        offset += len;
    }
    if lines.is_empty() && !text.is_empty() {
        lines.push((text.trim_end_matches('\r'), 0, text.len() as u64));
    }

    let mut pairs = Vec::with_capacity(lines.len() / 2);
    let mut idx = 0usize;
    while idx + 1 < lines.len() {
        let (code_str, start_off, _) = lines[idx];
        let (val_str, _, end_off) = lines[idx + 1];
        idx += 2;

        let code_trimmed = code_str.trim();
        if code_trimmed.is_empty() && val_str.trim().is_empty() {
            continue;
        }
        let code: i32 = code_trimmed.parse().map_err(|_| {
            ImportError::bad_input(
                "IMPORT_DXF_INVALID_GROUP_CODE",
                format!("DXF 偏移 {start_off} 处存在无效组码: {code_trimmed:?}"),
            )
        })?;
        if val_str.len() > budget.max_field_bytes {
            return Err(ImportError::budget_exceeded(
                "IMPORT_FIELD_TOO_LARGE",
                format!(
                    "DXF 组码 {code} 的值长度 {} 字节超出单字段上限 {} 字节",
                    val_str.len(),
                    budget.max_field_bytes
                ),
            ));
        }
        meter.charge_bytes(val_str.len() as u64 + 16, "DXF 组码缓冲")?;
        pairs.push(GroupPair {
            code,
            value: val_str.to_owned(),
            byte_offset: start_off,
            byte_end: end_off,
        });
    }
    Ok(pairs)
}

fn parse_blocks_section(
    pairs: &[GroupPair],
    mut i: usize,
    blocks: &mut BTreeMap<String, ParsedBlockDef>,
    budget: &ImportSafetyBudget,
    meter: &mut ExpandedMemoryMeter,
) -> Result<usize, ImportError> {
    while i < pairs.len() {
        if pairs[i].code == 0 && pairs[i].value.eq_ignore_ascii_case("ENDSEC") {
            return Ok(i + 1);
        }
        if pairs[i].code == 0 && pairs[i].value.eq_ignore_ascii_case("BLOCK") {
            i += 1;
            let mut block_name = String::new();
            let mut bx = 0.0_f64;
            let mut by = 0.0_f64;
            let mut bz: Option<f64> = None;
            while i < pairs.len() && pairs[i].code != 0 {
                match pairs[i].code {
                    2 => block_name = pairs[i].value.trim().to_owned(),
                    10 => bx = parse_dxf_f64(&pairs[i].value, "BLOCK base X")?,
                    20 => by = parse_dxf_f64(&pairs[i].value, "BLOCK base Y")?,
                    30 => bz = Some(parse_dxf_f64(&pairs[i].value, "BLOCK base Z")?),
                    _ => {}
                }
                i += 1;
            }
            let mut child_entities = Vec::new();
            i = parse_entities_until(pairs, i, "ENDBLK", &mut child_entities, budget, meter)?;
            // Consume ENDBLK header fields until next group 0
            while i < pairs.len() && pairs[i].code != 0 {
                i += 1;
            }
            if !block_name.is_empty() {
                blocks.insert(
                    block_name.to_ascii_uppercase(),
                    ParsedBlockDef {
                        base_point: Point3D {
                            x: bx,
                            y: by,
                            z: bz,
                        },
                        entities: child_entities,
                    },
                );
            }
        } else {
            i += 1;
        }
    }
    Ok(i)
}

fn parse_entities_until(
    pairs: &[GroupPair],
    mut i: usize,
    stop_token: &str,
    out: &mut Vec<DxfEntityRecord>,
    budget: &ImportSafetyBudget,
    meter: &mut ExpandedMemoryMeter,
) -> Result<usize, ImportError> {
    while i < pairs.len() {
        if pairs[i].code != 0 {
            i += 1;
            continue;
        }
        let kind = pairs[i].value.trim().to_ascii_uppercase();
        if kind.eq_ignore_ascii_case(stop_token)
            || kind == "EOF"
            || (stop_token == "ENDBLK" && kind == "ENDSEC")
        {
            return Ok(i + 1);
        }

        let start_offset = pairs[i].byte_offset;
        let entity_start = i + 1;
        let mut j = entity_start;
        while j < pairs.len() && pairs[j].code != 0 {
            j += 1;
        }
        let slice = &pairs[entity_start..j];
        let mut end_offset = slice.last().map_or(pairs[i].byte_end, |p| p.byte_end);

        if out.len() >= budget.max_entities {
            return Err(ImportError::budget_exceeded(
                "IMPORT_ENTITY_BUDGET_EXCEEDED",
                format!("DXF 图元数量超出上限 {}", budget.max_entities),
            ));
        }

        let mut layer = "0".to_owned();
        let mut handle: Option<String> = None;
        for p in slice {
            match p.code {
                8 => {
                    let l = p.value.trim();
                    if !l.is_empty() {
                        layer = l.to_owned();
                    }
                }
                5 => {
                    let h = p.value.trim();
                    if !h.is_empty() {
                        handle = Some(h.to_owned());
                    }
                }
                _ => {}
            }
        }

        match kind.as_str() {
            "LINE" => {
                let mut x1 = None;
                let mut y1 = None;
                let mut z1 = None;
                let mut x2 = None;
                let mut y2 = None;
                let mut z2 = None;
                for p in slice {
                    match p.code {
                        10 => x1 = Some(parse_dxf_f64(&p.value, "LINE start X")?),
                        20 => y1 = Some(parse_dxf_f64(&p.value, "LINE start Y")?),
                        30 => z1 = Some(parse_dxf_f64(&p.value, "LINE start Z")?),
                        11 => x2 = Some(parse_dxf_f64(&p.value, "LINE end X")?),
                        21 => y2 = Some(parse_dxf_f64(&p.value, "LINE end Y")?),
                        31 => z2 = Some(parse_dxf_f64(&p.value, "LINE end Z")?),
                        _ => {}
                    }
                }
                let (Some(sx), Some(sy), Some(ex), Some(ey)) = (x1, y1, x2, y2) else {
                    return Err(ImportError::bad_input(
                        "IMPORT_DXF_INCOMPLETE_LINE",
                        format!("DXF 偏移 {start_offset} 处 LINE 缺少完整端点坐标"),
                    ));
                };
                out.push(DxfEntityRecord {
                    entity_type: "LINE".into(),
                    layer,
                    handle,
                    byte_offset: start_offset,
                    byte_len: end_offset.saturating_sub(start_offset),
                    geometry: DxfParsedGeom::Geometry(RawGeometry::Line {
                        start: Point3D {
                            x: sx,
                            y: sy,
                            z: z1,
                        },
                        end: Point3D {
                            x: ex,
                            y: ey,
                            z: z2,
                        },
                    }),
                    attributes: BTreeMap::new(),
                });
                i = j;
            }
            "LWPOLYLINE" => {
                let mut closed = false;
                let mut elevation: Option<f64> = None;
                let mut vertices: Vec<PolylineVertex> = Vec::new();
                let mut pending_x: Option<f64> = None;
                for p in slice {
                    match p.code {
                        70 => {
                            let flag = p.value.trim().parse::<i32>().unwrap_or(0);
                            closed = (flag & 1) != 0;
                        }
                        38 => elevation = Some(parse_dxf_f64(&p.value, "LWPOLYLINE elevation")?),
                        10 => {
                            if vertices.len() >= budget.max_vertices_per_entity {
                                return Err(ImportError::budget_exceeded(
                                    "IMPORT_VERTEX_BUDGET_EXCEEDED",
                                    format!(
                                        "LWPOLYLINE 顶点数量超出上限 {}",
                                        budget.max_vertices_per_entity
                                    ),
                                ));
                            }
                            pending_x = Some(parse_dxf_f64(&p.value, "LWPOLYLINE X")?);
                        }
                        20 => {
                            let vy = parse_dxf_f64(&p.value, "LWPOLYLINE Y")?;
                            if let Some(vx) = pending_x.take() {
                                meter.charge_vertices(1, "DXF LWPOLYLINE 顶点")?;
                                meter.charge_bytes(
                                    std::mem::size_of::<PolylineVertex>() as u64,
                                    "DXF LWPOLYLINE 顶点",
                                )?;
                                vertices.push(PolylineVertex {
                                    x: vx,
                                    y: vy,
                                    z: elevation,
                                    bulge: 0.0,
                                });
                            }
                        }
                        42 => {
                            let bulge = parse_dxf_f64(&p.value, "LWPOLYLINE bulge")?;
                            if let Some(last) = vertices.last_mut() {
                                last.bulge = bulge;
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(z) = elevation {
                    for v in &mut vertices {
                        if v.z.is_none() {
                            v.z = Some(z);
                        }
                    }
                }
                out.push(DxfEntityRecord {
                    entity_type: "LWPOLYLINE".into(),
                    layer,
                    handle,
                    byte_offset: start_offset,
                    byte_len: end_offset.saturating_sub(start_offset),
                    geometry: DxfParsedGeom::Geometry(RawGeometry::Polyline { vertices, closed }),
                    attributes: BTreeMap::new(),
                });
                i = j;
            }
            "POLYLINE" => {
                let mut closed = false;
                let mut default_z: Option<f64> = None;
                for p in slice {
                    match p.code {
                        70 => {
                            let flag = p.value.trim().parse::<i32>().unwrap_or(0);
                            closed = (flag & 1) != 0;
                        }
                        30 => default_z = Some(parse_dxf_f64(&p.value, "POLYLINE Z")?),
                        _ => {}
                    }
                }
                let mut vertices = Vec::new();
                i = j;
                while i < pairs.len() {
                    if pairs[i].code != 0 {
                        i += 1;
                        continue;
                    }
                    let sub_kind = pairs[i].value.trim().to_ascii_uppercase();
                    let sub_start = i + 1;
                    let mut sub_end = sub_start;
                    while sub_end < pairs.len() && pairs[sub_end].code != 0 {
                        sub_end += 1;
                    }
                    end_offset = pairs[sub_end.saturating_sub(1)].byte_end;
                    if sub_kind == "SEQEND" {
                        i = sub_end;
                        break;
                    }
                    if sub_kind == "VERTEX" {
                        if vertices.len() >= budget.max_vertices_per_entity {
                            return Err(ImportError::budget_exceeded(
                                "IMPORT_VERTEX_BUDGET_EXCEEDED",
                                format!(
                                    "POLYLINE 顶点数量超出上限 {}",
                                    budget.max_vertices_per_entity
                                ),
                            ));
                        }
                        let mut vx = None;
                        let mut vy = None;
                        let mut vz = default_z;
                        let mut bulge = 0.0_f64;
                        for vp in &pairs[sub_start..sub_end] {
                            match vp.code {
                                10 => vx = Some(parse_dxf_f64(&vp.value, "VERTEX X")?),
                                20 => vy = Some(parse_dxf_f64(&vp.value, "VERTEX Y")?),
                                30 => vz = Some(parse_dxf_f64(&vp.value, "VERTEX Z")?),
                                42 => bulge = parse_dxf_f64(&vp.value, "VERTEX bulge")?,
                                _ => {}
                            }
                        }
                        if let (Some(x), Some(y)) = (vx, vy) {
                            meter.charge_vertices(1, "DXF POLYLINE 顶点")?;
                            meter.charge_bytes(
                                std::mem::size_of::<PolylineVertex>() as u64,
                                "DXF POLYLINE 顶点",
                            )?;
                            vertices.push(PolylineVertex { x, y, z: vz, bulge });
                        }
                        i = sub_end;
                    } else {
                        // Missing SEQEND — stop before consuming an unrelated entity
                        break;
                    }
                }
                out.push(DxfEntityRecord {
                    entity_type: "POLYLINE".into(),
                    layer,
                    handle,
                    byte_offset: start_offset,
                    byte_len: end_offset.saturating_sub(start_offset),
                    geometry: DxfParsedGeom::Geometry(RawGeometry::Polyline { vertices, closed }),
                    attributes: BTreeMap::new(),
                });
            }
            "POINT" => {
                let mut x = None;
                let mut y = None;
                let mut z = None;
                for p in slice {
                    match p.code {
                        10 => x = Some(parse_dxf_f64(&p.value, "POINT X")?),
                        20 => y = Some(parse_dxf_f64(&p.value, "POINT Y")?),
                        30 => z = Some(parse_dxf_f64(&p.value, "POINT Z")?),
                        _ => {}
                    }
                }
                let (Some(px), Some(py)) = (x, y) else {
                    return Err(ImportError::bad_input(
                        "IMPORT_DXF_INCOMPLETE_POINT",
                        format!("DXF 偏移 {start_offset} 处 POINT 缺少 X/Y 坐标"),
                    ));
                };
                out.push(DxfEntityRecord {
                    entity_type: "POINT".into(),
                    layer,
                    handle,
                    byte_offset: start_offset,
                    byte_len: end_offset.saturating_sub(start_offset),
                    geometry: DxfParsedGeom::Geometry(RawGeometry::Point {
                        position: Point3D { x: px, y: py, z },
                    }),
                    attributes: BTreeMap::new(),
                });
                i = j;
            }
            "CIRCLE" => {
                let mut x = None;
                let mut y = None;
                let mut z = None;
                let mut radius = None;
                for p in slice {
                    match p.code {
                        10 => x = Some(parse_dxf_f64(&p.value, "CIRCLE X")?),
                        20 => y = Some(parse_dxf_f64(&p.value, "CIRCLE Y")?),
                        30 => z = Some(parse_dxf_f64(&p.value, "CIRCLE Z")?),
                        40 => radius = Some(parse_dxf_f64(&p.value, "CIRCLE radius")?),
                        _ => {}
                    }
                }
                let (Some(cx), Some(cy), Some(r)) = (x, y, radius) else {
                    return Err(ImportError::bad_input(
                        "IMPORT_DXF_INCOMPLETE_CIRCLE",
                        format!("DXF 偏移 {start_offset} 处 CIRCLE 缺少圆心或半径"),
                    ));
                };
                out.push(DxfEntityRecord {
                    entity_type: "CIRCLE".into(),
                    layer,
                    handle,
                    byte_offset: start_offset,
                    byte_len: end_offset.saturating_sub(start_offset),
                    geometry: DxfParsedGeom::Geometry(RawGeometry::Circle {
                        center: Point3D { x: cx, y: cy, z },
                        radius: r,
                    }),
                    attributes: BTreeMap::new(),
                });
                i = j;
            }
            "ARC" => {
                let mut x = None;
                let mut y = None;
                let mut z = None;
                let mut radius = None;
                let mut start_angle = 0.0_f64;
                let mut end_angle = 360.0_f64;
                for p in slice {
                    match p.code {
                        10 => x = Some(parse_dxf_f64(&p.value, "ARC X")?),
                        20 => y = Some(parse_dxf_f64(&p.value, "ARC Y")?),
                        30 => z = Some(parse_dxf_f64(&p.value, "ARC Z")?),
                        40 => radius = Some(parse_dxf_f64(&p.value, "ARC radius")?),
                        50 => start_angle = parse_dxf_f64(&p.value, "ARC start angle")?,
                        51 => end_angle = parse_dxf_f64(&p.value, "ARC end angle")?,
                        _ => {}
                    }
                }
                let (Some(cx), Some(cy), Some(r)) = (x, y, radius) else {
                    return Err(ImportError::bad_input(
                        "IMPORT_DXF_INCOMPLETE_ARC",
                        format!("DXF 偏移 {start_offset} 处 ARC 缺少圆心或半径"),
                    ));
                };
                out.push(DxfEntityRecord {
                    entity_type: "ARC".into(),
                    layer,
                    handle,
                    byte_offset: start_offset,
                    byte_len: end_offset.saturating_sub(start_offset),
                    geometry: DxfParsedGeom::Geometry(RawGeometry::Arc {
                        center: Point3D { x: cx, y: cy, z },
                        radius: r,
                        start_angle_deg: start_angle,
                        end_angle_deg: end_angle,
                    }),
                    attributes: BTreeMap::new(),
                });
                i = j;
            }
            "TEXT" | "MTEXT" => {
                let mut x = None;
                let mut y = None;
                let mut z = None;
                let mut height = None;
                let mut rotation_deg = 0.0_f64;
                let mut chunks = String::new();
                let mut tail = String::new();
                for p in slice {
                    match p.code {
                        10 => x = Some(parse_dxf_f64(&p.value, "TEXT X")?),
                        20 => y = Some(parse_dxf_f64(&p.value, "TEXT Y")?),
                        30 => z = Some(parse_dxf_f64(&p.value, "TEXT Z")?),
                        40 => height = Some(parse_dxf_f64(&p.value, "TEXT height")?),
                        50 => rotation_deg = parse_dxf_f64(&p.value, "TEXT rotation")?,
                        3 => {
                            if chunks.len().saturating_add(p.value.len()) > budget.max_field_bytes {
                                return Err(ImportError::budget_exceeded(
                                    "IMPORT_FIELD_TOO_LARGE",
                                    format!(
                                        "DXF {kind} 分段文字累计长度超出单字段上限 {} 字节",
                                        budget.max_field_bytes
                                    ),
                                ));
                            }
                            chunks.push_str(&p.value);
                        }
                        1 => tail = p.value.clone(),
                        _ => {}
                    }
                }
                let (Some(px), Some(py)) = (x, y) else {
                    return Err(ImportError::bad_input(
                        "IMPORT_DXF_INCOMPLETE_TEXT",
                        format!("DXF 偏移 {start_offset} 处 {kind} 缺少插入点坐标"),
                    ));
                };
                meter.charge_bytes(
                    ((chunks.len() + tail.len()) as u64) * 2 + 64,
                    "DXF 文字内容",
                )?;
                let raw_text = format!("{chunks}{tail}");
                let clean_text = if kind == "MTEXT" {
                    strip_basic_mtext(&raw_text)
                } else {
                    raw_text.trim().to_owned()
                };
                let mut attrs = BTreeMap::new();
                if clean_text != raw_text {
                    attrs.insert("raw_mtext".into(), RawValue::Text(raw_text));
                }
                out.push(DxfEntityRecord {
                    entity_type: kind,
                    layer,
                    handle,
                    byte_offset: start_offset,
                    byte_len: end_offset.saturating_sub(start_offset),
                    geometry: DxfParsedGeom::Geometry(RawGeometry::Text {
                        position: Point3D { x: px, y: py, z },
                        content: clean_text,
                        height,
                        rotation_deg,
                    }),
                    attributes: attrs,
                });
                i = j;
            }
            "INSERT" => {
                let mut block_name = String::new();
                let mut x = 0.0_f64;
                let mut y = 0.0_f64;
                let mut z: Option<f64> = None;
                let mut scale_x = 1.0_f64;
                let mut scale_y = 1.0_f64;
                let mut scale_z = 1.0_f64;
                let mut rotation_deg = 0.0_f64;
                let mut has_attribs = false;
                for p in slice {
                    match p.code {
                        2 => block_name = p.value.trim().to_owned(),
                        10 => x = parse_dxf_f64(&p.value, "INSERT X")?,
                        20 => y = parse_dxf_f64(&p.value, "INSERT Y")?,
                        30 => z = Some(parse_dxf_f64(&p.value, "INSERT Z")?),
                        41 => scale_x = parse_dxf_f64(&p.value, "INSERT scale_x")?,
                        42 => scale_y = parse_dxf_f64(&p.value, "INSERT scale_y")?,
                        43 => scale_z = parse_dxf_f64(&p.value, "INSERT scale_z")?,
                        50 => rotation_deg = parse_dxf_f64(&p.value, "INSERT rotation")?,
                        66 => has_attribs = p.value.trim() == "1",
                        _ => {}
                    }
                }
                let mut attribs = BTreeMap::new();
                i = j;
                if has_attribs {
                    while i < pairs.len() {
                        if pairs[i].code != 0 {
                            i += 1;
                            continue;
                        }
                        let sub_kind = pairs[i].value.trim().to_ascii_uppercase();
                        let sub_start = i + 1;
                        let mut sub_end = sub_start;
                        while sub_end < pairs.len() && pairs[sub_end].code != 0 {
                            sub_end += 1;
                        }
                        end_offset = pairs[sub_end.saturating_sub(1)].byte_end;
                        if sub_kind == "SEQEND" {
                            i = sub_end;
                            break;
                        }
                        if sub_kind == "ATTRIB" {
                            let mut tag = String::new();
                            let mut val = String::new();
                            for ap in &pairs[sub_start..sub_end] {
                                match ap.code {
                                    2 => tag = ap.value.trim().to_owned(),
                                    1 => val = ap.value.trim().to_owned(),
                                    _ => {}
                                }
                            }
                            if !tag.is_empty() {
                                meter.charge_bytes(
                                    (tag.len() + val.len() + 48) as u64,
                                    "DXF INSERT 属性",
                                )?;
                                attribs.insert(tag, val);
                            }
                            i = sub_end;
                        } else {
                            break;
                        }
                    }
                }
                out.push(DxfEntityRecord {
                    entity_type: "INSERT".into(),
                    layer,
                    handle,
                    byte_offset: start_offset,
                    byte_len: end_offset.saturating_sub(start_offset),
                    geometry: DxfParsedGeom::Insert {
                        block_name,
                        transform: BlockTransform2D {
                            insert: Point3D { x, y, z },
                            scale_x,
                            scale_y,
                            scale_z,
                            rotation_deg,
                        },
                        attribs,
                    },
                    attributes: BTreeMap::new(),
                });
            }
            other => {
                out.push(DxfEntityRecord {
                    entity_type: other.to_owned(),
                    layer,
                    handle,
                    byte_offset: start_offset,
                    byte_len: end_offset.saturating_sub(start_offset),
                    geometry: DxfParsedGeom::Geometry(RawGeometry::Unsupported {
                        raw_type: other.to_owned(),
                        reason: format!(
                            "DXF 图元 {other} 不在 0D2 直接支持范围内，已显式记录待人工核对"
                        ),
                    }),
                    attributes: BTreeMap::new(),
                });
                i = j;
            }
        }
    }
    Ok(i)
}

#[derive(Debug, Clone, Copy)]
struct Affine2D {
    m00: f64,
    m01: f64,
    m10: f64,
    m11: f64,
    tx: f64,
    ty: f64,
    sz: f64,
    tz: f64,
    rot_deg: f64,
}

impl Affine2D {
    fn identity() -> Self {
        Self {
            m00: 1.0,
            m01: 0.0,
            m10: 0.0,
            m11: 1.0,
            tx: 0.0,
            ty: 0.0,
            sz: 1.0,
            tz: 0.0,
            rot_deg: 0.0,
        }
    }

    fn from_insert(tf: &BlockTransform2D, base: Point3D) -> Self {
        let rad = tf.rotation_deg.to_radians();
        let c = rad.cos();
        let s = rad.sin();
        let a00 = c * tf.scale_x;
        let a01 = -s * tf.scale_y;
        let a10 = s * tf.scale_x;
        let a11 = c * tf.scale_y;
        let tx = tf.insert.x - (a00 * base.x + a01 * base.y);
        let ty = tf.insert.y - (a10 * base.x + a11 * base.y);
        let tz = tf.insert.z.unwrap_or(0.0) - tf.scale_z * base.z.unwrap_or(0.0);
        Self {
            m00: a00,
            m01: a01,
            m10: a10,
            m11: a11,
            tx,
            ty,
            sz: tf.scale_z,
            tz,
            rot_deg: tf.rotation_deg,
        }
    }

    fn compose(&self, inner: &Self) -> Self {
        Self {
            m00: self.m00 * inner.m00 + self.m01 * inner.m10,
            m01: self.m00 * inner.m01 + self.m01 * inner.m11,
            m10: self.m10 * inner.m00 + self.m11 * inner.m10,
            m11: self.m10 * inner.m01 + self.m11 * inner.m11,
            tx: self.m00 * inner.tx + self.m01 * inner.ty + self.tx,
            ty: self.m10 * inner.tx + self.m11 * inner.ty + self.ty,
            sz: self.sz * inner.sz,
            tz: self.sz * inner.tz + self.tz,
            rot_deg: self.rot_deg + inner.rot_deg,
        }
    }

    fn apply_point(&self, p: Point3D) -> Result<Point3D, ImportError> {
        let x = validate_finite(self.m00 * p.x + self.m01 * p.y + self.tx, "块变换后 X")?;
        let y = validate_finite(self.m10 * p.x + self.m11 * p.y + self.ty, "块变换后 Y")?;
        let z = match p.z {
            Some(zv) => Some(validate_finite(self.sz * zv + self.tz, "块变换后 Z")?),
            None => None,
        };
        Ok(Point3D { x, y, z })
    }

    fn uniform_scale_approx(&self) -> f64 {
        let sx = self.m00.hypot(self.m10);
        let sy = self.m01.hypot(self.m11);
        0.5 * (sx + sy)
    }

    /// Returns true only for orientation-preserving similarity transforms (rotation + positive
    /// uniform scale, optionally with translation). Mirror/non-uniform transforms need curve
    /// pre-discretization in local coordinates followed by full affine mapping (`P0-L`).
    fn is_positive_similarity(&self) -> bool {
        let c0x = self.m00;
        let c0y = self.m10;
        let c1x = self.m01;
        let c1y = self.m11;
        let sx = c0x.hypot(c0y);
        let sy = c1x.hypot(c1y);
        if !(sx.is_finite() && sy.is_finite() && sx > 0.0 && sy > 0.0) {
            return false;
        }
        let det = self.m00 * self.m11 - self.m01 * self.m10;
        if !(det.is_finite() && det > 0.0) {
            return false;
        }
        let dot = c0x * c1x + c0y * c1y;
        let scale = sx.max(sy);
        (sx - sy).abs() <= 1e-9 * scale && dot.abs() <= 1e-9 * sx * sy
    }

    /// Largest singular value (operator norm) of the 2D linear part.
    fn max_singular_value(&self) -> f64 {
        let a = self.m00;
        let b = self.m01;
        let c = self.m10;
        let d = self.m11;
        let trace = a * a + b * b + c * c + d * d;
        let det = a * d - b * c;
        let disc = (trace * trace - 4.0 * det * det).max(0.0);
        let lambda_max = 0.5 * (trace + disc.sqrt());
        if lambda_max.is_finite() && lambda_max > 0.0 {
            lambda_max.sqrt()
        } else {
            0.0
        }
    }

    /// Effective rotation angle (degrees) of the linear part for orientation-preserving
    /// similarity transforms; falls back to the accumulated insert rotation otherwise.
    fn effective_rotation_deg(&self) -> f64 {
        if self.is_positive_similarity() {
            self.m10.atan2(self.m00).to_degrees()
        } else {
            self.rot_deg
        }
    }

    /// Local sagitta tolerance that guarantees post-transform sagitta <= 0.01 m.
    fn pre_discretize_sagitta(&self) -> f64 {
        let stretch = self.max_singular_value();
        if stretch.is_finite() && stretch > 0.0 {
            MAX_CURVE_SAGITTA_M / stretch
        } else {
            MAX_CURVE_SAGITTA_M
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_entity_record(
    rec: &DxfEntityRecord,
    meta: &SourceSnapshotMeta,
    blocks: &BTreeMap<String, ParsedBlockDef>,
    transform: &Affine2D,
    block_stack: &mut Vec<String>,
    inherited_layer: Option<&str>,
    out: &mut Vec<RawEntity>,
    unsupported_count: &mut u64,
    seq: &mut u64,
    budget: &ImportSafetyBudget,
    meter: &mut ExpandedMemoryMeter,
) -> Result<(), ImportError> {
    if out.len() >= budget.max_entities {
        return Err(ImportError::budget_exceeded(
            "IMPORT_ENTITY_BUDGET_EXCEEDED",
            format!("DXF 展开后图元数量超出上限 {}", budget.max_entities),
        ));
    }

    let eff_layer = if rec.layer == "0" {
        inherited_layer.unwrap_or("0").to_owned()
    } else {
        rec.layer.clone()
    };

    let block_path_bytes: u64 = block_stack.iter().map(|s| s.len() as u64 + 24).sum();
    let rec_attrs_bytes: u64 = rec
        .attributes
        .iter()
        .map(|(k, v)| k.len() as u64 + estimate_raw_value_bytes(v) + 64)
        .sum();
    let base_entity_bytes = (meta.source_id.len()
        + meta.content_blake3.len()
        + DXF_PARSER_VERSION.len()
        + eff_layer.len() * 2
        + rec.entity_type.len()
        + rec.handle.as_deref().map_or(0, str::len)
        + 128) as u64
        + block_path_bytes
        + rec_attrs_bytes;

    let make_ref = |entity_type: &str, block_path: &[String]| SourceRef {
        source_id: meta.source_id.clone(),
        content_blake3: meta.content_blake3.clone(),
        parser_version: DXF_PARSER_VERSION.to_owned(),
        locator: SourceLocator::Dxf {
            layer: eff_layer.clone(),
            entity_type: entity_type.to_owned(),
            handle: rec.handle.clone(),
            block_path: block_path.to_vec(),
            byte_offset: rec.byte_offset,
            byte_len: rec.byte_len,
        },
    };

    match &rec.geometry {
        DxfParsedGeom::Geometry(geom) => {
            let (geom_vertices, geom_bytes) = estimate_dxf_geometry_cost(geom);
            if geom_vertices > 0 {
                meter.charge_vertices(geom_vertices, "DXF 展开图元顶点")?;
            }
            meter.charge_bytes(base_entity_bytes + geom_bytes, "DXF 展开图元")?;
            let expanded_extra = estimate_dxf_semantic_expansion_vertices(geom, transform);
            if expanded_extra > 0 {
                meter.charge_vertices(expanded_extra, "DXF 曲线离散工程顶点")?;
                meter.charge_bytes(
                    (expanded_extra as u64).saturating_mul(16),
                    "DXF 曲线离散工程顶点",
                )?;
            }

            let transformed = transform_geometry(geom, transform)?;
            if matches!(transformed, RawGeometry::Unsupported { .. }) {
                *unsupported_count += 1;
            }
            let raw_id = SourceEntityId::new(format!("{}-dxf-{:06}", meta.source_id, *seq));
            *seq += 1;
            out.push(RawEntity {
                raw_id,
                source: make_ref(&rec.entity_type, block_stack),
                layer: Some(eff_layer),
                geometry: transformed,
                attributes: rec.attributes.clone(),
            });
        }
        DxfParsedGeom::Insert {
            block_name,
            transform: ins_tf,
            attribs,
        } => {
            let key = block_name.to_ascii_uppercase();
            if block_stack.iter().any(|b| b.eq_ignore_ascii_case(&key)) {
                return Err(ImportError::bad_input(
                    "IMPORT_DXF_BLOCK_CYCLE",
                    format!(
                        "检测到 DXF 块自引用循环（{} -> {}），已中止展开",
                        block_stack.join(" -> "),
                        block_name
                    ),
                ));
            }
            if block_stack.len() >= budget.max_block_depth {
                return Err(ImportError::budget_exceeded(
                    "IMPORT_DXF_BLOCK_DEPTH_EXCEEDED",
                    format!(
                        "DXF 块引用递归深度超出安全上限 {}（块名 {}）",
                        budget.max_block_depth, block_name
                    ),
                ));
            }

            // Account for BlockReference shell + doubled ATTRIB clones before allocating.
            let insert_attribs_bytes: u64 = attribs
                .iter()
                .map(|(k, v)| ((k.len() + v.len() + 64) as u64) * 2)
                .sum();
            meter.charge_vertices(1, "DXF 块引用插入点")?;
            meter.charge_bytes(
                base_entity_bytes + block_name.len() as u64 + insert_attribs_bytes + 64,
                "DXF 块引用展开",
            )?;

            // Always preserve the BlockReference itself (carries ATTRIBs like manhole ID!)
            let world_insert = transform.apply_point(ins_tf.insert)?;
            let mut attrs = rec.attributes.clone();
            for (k, v) in attribs {
                attrs.insert(k.clone(), RawValue::Text(v.clone()));
            }
            let raw_id = SourceEntityId::new(format!("{}-dxf-{:06}", meta.source_id, *seq));
            *seq += 1;
            out.push(RawEntity {
                raw_id,
                source: make_ref("INSERT", block_stack),
                layer: Some(eff_layer.clone()),
                geometry: RawGeometry::BlockReference {
                    block_name: block_name.clone(),
                    transform: BlockTransform2D {
                        insert: world_insert,
                        scale_x: ins_tf.scale_x,
                        scale_y: ins_tf.scale_y,
                        scale_z: ins_tf.scale_z,
                        rotation_deg: ins_tf.rotation_deg + transform.rot_deg,
                    },
                    attributes: attribs.clone(),
                },
                attributes: attrs,
            });

            // Recursively expand child entities of the referenced block if defined in BLOCKS
            if let Some(def) = blocks.get(&key) {
                let local = Affine2D::from_insert(ins_tf, def.base_point);
                let combined = transform.compose(&local);
                block_stack.push(block_name.clone());
                for child in &def.entities {
                    emit_entity_record(
                        child,
                        meta,
                        blocks,
                        &combined,
                        block_stack,
                        Some(&eff_layer),
                        out,
                        unsupported_count,
                        seq,
                        budget,
                        meter,
                    )?;
                }
                block_stack.pop();
            }
        }
    }
    Ok(())
}

fn estimate_dxf_geometry_cost(geom: &RawGeometry) -> (usize, u64) {
    match geom {
        RawGeometry::Point { .. } => (1, 32),
        RawGeometry::Line { .. } => (2, 64),
        RawGeometry::Polyline { vertices, .. } => (
            vertices.len(),
            (vertices.len() as u64).saturating_mul(std::mem::size_of::<PolylineVertex>() as u64)
                + 32,
        ),
        RawGeometry::Circle { .. } | RawGeometry::Arc { .. } => (1, 48),
        RawGeometry::Text { content, .. } => (1, content.len() as u64 + 64),
        RawGeometry::Unsupported { raw_type, reason } => {
            (0, (raw_type.len() + reason.len() + 48) as u64)
        }
        RawGeometry::BlockReference {
            block_name,
            attributes,
            ..
        } => {
            let attr_bytes: u64 = attributes
                .iter()
                .map(|(k, v)| (k.len() + v.len() + 48) as u64)
                .sum();
            (1, block_name.len() as u64 + attr_bytes + 64)
        }
        RawGeometry::TabularRow => (0, 16),
    }
}

fn polyline_active_segment_count(vertices: &[PolylineVertex], closed: bool) -> usize {
    if vertices.len() < 2 {
        0
    } else if closed {
        vertices.len()
    } else {
        vertices.len() - 1
    }
}

fn polyline_has_active_bulge(vertices: &[PolylineVertex], closed: bool) -> bool {
    let seg_count = polyline_active_segment_count(vertices, closed);
    vertices
        .iter()
        .take(seg_count)
        .any(|v| v.bulge.is_finite() && v.bulge.abs() > 1e-9)
}

fn lerp_optional_z(a: Option<f64>, b: Option<f64>, t: f64) -> Option<f64> {
    match (a, b) {
        (Some(za), Some(zb)) => Some(za + (zb - za) * t),
        (Some(za), None) => Some(za),
        (None, Some(zb)) => Some(zb),
        (None, None) => None,
    }
}

fn estimate_arc_expansion_steps(
    radius: f64,
    start_angle_deg: f64,
    end_angle_deg: f64,
    tf: &Affine2D,
) -> usize {
    if !radius.is_finite()
        || radius <= 0.0
        || !start_angle_deg.is_finite()
        || !end_angle_deg.is_finite()
    {
        return 0;
    }
    let mut sweep = end_angle_deg - start_angle_deg;
    if sweep <= 0.0 {
        sweep += 360.0;
    }
    if tf.is_positive_similarity() {
        let radius_m = radius * tf.uniform_scale_approx();
        curve_discretization_steps(sweep.to_radians(), radius_m, MAX_CURVE_SAGITTA_M)
    } else {
        curve_discretization_steps(sweep.to_radians(), radius, tf.pre_discretize_sagitta())
    }
}

fn estimate_dxf_semantic_expansion_vertices(geom: &RawGeometry, tf: &Affine2D) -> usize {
    match geom {
        RawGeometry::Arc {
            radius,
            start_angle_deg,
            end_angle_deg,
            ..
        } => {
            let steps = estimate_arc_expansion_steps(*radius, *start_angle_deg, *end_angle_deg, tf);
            if steps == usize::MAX {
                usize::MAX
            } else {
                steps.saturating_add(1)
            }
        }
        RawGeometry::Polyline { vertices, closed } => {
            if !polyline_has_active_bulge(vertices, *closed) {
                return 0;
            }
            let tol = if tf.is_positive_similarity() {
                MAX_CURVE_SAGITTA_M
            } else {
                tf.pre_discretize_sagitta()
            };
            let seg_count = polyline_active_segment_count(vertices, *closed);
            let mut extra = 0usize;
            for seg_idx in 0..seg_count {
                let next_idx = (seg_idx + 1) % vertices.len();
                let v0 = vertices[seg_idx];
                let v1 = vertices[next_idx];
                let chord = (v1.x - v0.x).hypot(v1.y - v0.y);
                let steps = bulge_arc_steps(chord, v0.bulge, tol);
                if steps > 0 {
                    extra = extra.saturating_add(steps.saturating_sub(1));
                }
            }
            extra
        }
        _ => 0,
    }
}

fn discretize_polyline_bulges(
    vertices: &[PolylineVertex],
    closed: bool,
    max_sagitta_m: f64,
) -> Vec<PolylineVertex> {
    if vertices.is_empty() {
        return Vec::new();
    }
    if vertices.len() < 2 {
        return vertices.to_vec();
    }
    let seg_count = polyline_active_segment_count(vertices, closed);
    let mut out = Vec::new();
    out.push(PolylineVertex {
        x: vertices[0].x,
        y: vertices[0].y,
        z: vertices[0].z,
        bulge: 0.0,
    });
    for seg_idx in 0..seg_count {
        let next_idx = (seg_idx + 1) % vertices.len();
        let v0 = vertices[seg_idx];
        let v1 = vertices[next_idx];
        let is_closing = closed && seg_idx == vertices.len() - 1;
        let bulge = v0.bulge;
        if bulge.is_finite() && bulge.abs() > 1e-9 {
            let dx = v1.x - v0.x;
            let dy = v1.y - v0.y;
            let chord = dx.hypot(dy);
            let theta = 4.0 * bulge.atan();
            let half_sin = (theta.abs() * 0.5).sin();
            if chord.is_finite() && chord > 1e-12 && half_sin.is_finite() && half_sin > 1e-12 {
                let radius = chord / (2.0 * half_sin);
                if radius.is_finite() && radius > 1e-12 {
                    let offset_factor = (1.0 - bulge * bulge) / (4.0 * bulge);
                    let mid_x = 0.5 * (v0.x + v1.x);
                    let mid_y = 0.5 * (v0.y + v1.y);
                    let cx = mid_x - offset_factor * dy;
                    let cy = mid_y + offset_factor * dx;
                    let alpha0 = (v0.y - cy).atan2(v0.x - cx);
                    let steps = curve_discretization_steps(theta, radius, max_sagitta_m);
                    if steps != usize::MAX {
                        for k in 1..steps {
                            let t = k as f64 / steps as f64;
                            let alpha = alpha0 + theta * t;
                            out.push(PolylineVertex {
                                x: cx + radius * alpha.cos(),
                                y: cy + radius * alpha.sin(),
                                z: lerp_optional_z(v0.z, v1.z, t),
                                bulge: 0.0,
                            });
                        }
                    }
                }
            }
        }
        if !is_closing {
            out.push(PolylineVertex {
                x: v1.x,
                y: v1.y,
                z: v1.z,
                bulge: 0.0,
            });
        }
    }
    out
}

fn discretize_arc_vertices(
    center: Point3D,
    radius: f64,
    start_angle_deg: f64,
    end_angle_deg: f64,
    max_sagitta_m: f64,
) -> Vec<PolylineVertex> {
    if !radius.is_finite()
        || radius <= 0.0
        || !start_angle_deg.is_finite()
        || !end_angle_deg.is_finite()
    {
        return Vec::new();
    }
    let mut sweep = end_angle_deg - start_angle_deg;
    if sweep <= 0.0 {
        sweep += 360.0;
    }
    let steps = curve_discretization_steps(sweep.to_radians(), radius, max_sagitta_m);
    if steps == usize::MAX {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(steps.saturating_add(1));
    for s in 0..=steps {
        let ang = (start_angle_deg + sweep * (s as f64 / steps as f64)).to_radians();
        out.push(PolylineVertex {
            x: center.x + radius * ang.cos(),
            y: center.y + radius * ang.sin(),
            z: center.z,
            bulge: 0.0,
        });
    }
    out
}

fn transform_geometry(geom: &RawGeometry, tf: &Affine2D) -> Result<RawGeometry, ImportError> {
    Ok(match geom {
        RawGeometry::Point { position } => RawGeometry::Point {
            position: tf.apply_point(*position)?,
        },
        RawGeometry::Line { start, end } => RawGeometry::Line {
            start: tf.apply_point(*start)?,
            end: tf.apply_point(*end)?,
        },
        RawGeometry::Polyline { vertices, closed } => {
            let pre_discretized =
                !tf.is_positive_similarity() && polyline_has_active_bulge(vertices, *closed);
            let local_vertices = if pre_discretized {
                discretize_polyline_bulges(vertices, *closed, tf.pre_discretize_sagitta())
            } else {
                Vec::new()
            };
            let source_vertices: &[PolylineVertex] = if pre_discretized {
                &local_vertices
            } else {
                vertices
            };
            let mut out = Vec::with_capacity(source_vertices.len());
            for v in source_vertices {
                let p = tf.apply_point(Point3D {
                    x: v.x,
                    y: v.y,
                    z: v.z,
                })?;
                out.push(PolylineVertex {
                    x: p.x,
                    y: p.y,
                    z: p.z,
                    bulge: if pre_discretized { 0.0 } else { v.bulge },
                });
            }
            RawGeometry::Polyline {
                vertices: out,
                closed: *closed,
            }
        }
        RawGeometry::Circle { center, radius } => RawGeometry::Circle {
            center: tf.apply_point(*center)?,
            radius: validate_finite(*radius * tf.uniform_scale_approx(), "CIRCLE radius")?,
        },
        RawGeometry::Arc {
            center,
            radius,
            start_angle_deg,
            end_angle_deg,
        } => {
            if tf.is_positive_similarity() {
                RawGeometry::Arc {
                    center: tf.apply_point(*center)?,
                    radius: validate_finite(*radius * tf.uniform_scale_approx(), "ARC radius")?,
                    start_angle_deg: validate_finite(
                        *start_angle_deg + tf.effective_rotation_deg(),
                        "ARC start angle",
                    )?,
                    end_angle_deg: validate_finite(
                        *end_angle_deg + tf.effective_rotation_deg(),
                        "ARC end angle",
                    )?,
                }
            } else {
                let local = discretize_arc_vertices(
                    *center,
                    *radius,
                    *start_angle_deg,
                    *end_angle_deg,
                    tf.pre_discretize_sagitta(),
                );
                let mut out = Vec::with_capacity(local.len());
                for v in local {
                    let p = tf.apply_point(Point3D {
                        x: v.x,
                        y: v.y,
                        z: v.z,
                    })?;
                    out.push(PolylineVertex {
                        x: p.x,
                        y: p.y,
                        z: p.z,
                        bulge: 0.0,
                    });
                }
                RawGeometry::Polyline {
                    vertices: out,
                    closed: false,
                }
            }
        }
        RawGeometry::Text {
            position,
            content,
            height,
            rotation_deg,
        } => RawGeometry::Text {
            position: tf.apply_point(*position)?,
            content: content.clone(),
            height: height.map(|h| h * tf.uniform_scale_approx()),
            rotation_deg: validate_finite(
                *rotation_deg + tf.effective_rotation_deg(),
                "TEXT rotation",
            )?,
        },
        other => other.clone(),
    })
}

fn parse_dxf_f64(raw: &str, context: &str) -> Result<f64, ImportError> {
    let trimmed = raw.trim();
    let v: f64 = trimmed.parse().map_err(|_| {
        ImportError::bad_input(
            "IMPORT_DXF_INVALID_NUMBER",
            format!("{context} 不是有效浮点数: {trimmed:?}"),
        )
    })?;
    validate_finite(v, context)
}

fn strip_basic_mtext(raw: &str) -> String {
    let replaced = raw.replace("\\P", " ").replace("\\~", " ");
    let mut out = String::with_capacity(replaced.len());
    let mut chars = replaced.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '{' || c == '}' {
            continue;
        }
        if c == '\\'
            && let Some(&next) = chars.peek()
            && matches!(next, 'f' | 'F' | 'C' | 'H' | 'W' | 'Q' | 'A' | 'T' | 'p')
        {
            // Skip MTEXT inline control sequence until ';'
            for ch in chars.by_ref() {
                if ch == ';' {
                    break;
                }
            }
            continue;
        }
        out.push(c);
    }
    out.trim().to_owned()
}
