//! Binary Static Network Geometry Protocol V1 (`HWG1`) and bounded payload cache.
//!
//! Wire format (Little Endian, 8-byte aligned sections):
//! - Header (24 bytes):
//!   - `[0..4]`: Magic `b"HWG1"`
//!   - `[4..6]`: `schema_version: u16` (= 1)
//!   - `[6..8]`: `flags: u16` (= 0)
//!   - `[8..12]`: `header_len: u32` (header + metadata + section directory, 8-byte aligned)
//!   - `[12..16]`: `section_count: u32`
//!   - `[16..24]`: `payload_len: u64`
//! - Metadata block starting at offset 24:
//!   - `meta_len: u32`
//!   - `meta_utf8: [u8; meta_len]` (JSON `GeometryBinaryMeta`)
//!   - zero padding to 8-byte boundary
//! - Section directory (`section_count * 24` bytes, each entry):
//!   - `section_id: u32`
//!   - `elem_size: u32`
//!   - `offset: u64` (relative to start of payload at `header_len`)
//!   - `byte_len: u64`
//! - Payload (`payload_len` bytes, each section 8-byte aligned).

use crate::network_view::{
    CoordMode, ExtractedLink, ExtractedNetworkGeometry, ExtractedNode, extract_network_geometry,
};
use crate::protocol::hash;
use hydro_domain::hydrograph::{
    CrsDefinition, SemanticLinkKind, SemanticNodeKind, TopologyGraph, canonical_json_hash,
};
use hydro_domain::model::{HydroModel, ModelKind, Shape};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, Error, ErrorKind};

pub const HWG1_MAGIC: [u8; 4] = *b"HWG1";
pub const GEOMETRY_SCHEMA_VERSION: u16 = 1;
pub const COORDINATE_ALGORITHM_VERSION: u16 = 1;

pub const SEC_NODE_RAW_XY: u32 = 1;
pub const SEC_NODE_MAP_XY: u32 = 2;
pub const SEC_NODE_KIND: u32 = 3;
pub const SEC_NODE_VALIDITY: u32 = 4;
pub const SEC_NODE_ELEVATION_F32: u32 = 5;
pub const SEC_LINK_FROM: u32 = 6;
pub const SEC_LINK_TO: u32 = 7;
pub const SEC_LINK_KIND: u32 = 8;
pub const SEC_LINK_DIAMETER_MM: u32 = 9;
pub const SEC_LINK_LENGTH_M: u32 = 10;
pub const SEC_LINK_FLAGS: u32 = 11;
pub const SEC_NODE_ID_OFFSETS: u32 = 12;
pub const SEC_NODE_ID_UTF8: u32 = 13;
pub const SEC_LINK_ID_OFFSETS: u32 = 14;
pub const SEC_LINK_ID_UTF8: u32 = 15;
pub const SEC_LINK_VERTEX_OFFSETS: u32 = 16;
pub const SEC_LINK_VERTEX_XY: u32 = 17;

pub const NODE_KIND_JUNCTION: u8 = 0;
pub const NODE_KIND_RESERVOIR: u8 = 1;
pub const NODE_KIND_TANK: u8 = 2;
pub const NODE_KIND_STORAGE: u8 = 3;
pub const NODE_KIND_OUTFALL: u8 = 4;

pub const LINK_KIND_PIPE: u8 = 0;
pub const LINK_KIND_PUMP: u8 = 1;
pub const LINK_KIND_VALVE: u8 = 2;
pub const LINK_KIND_CONDUIT: u8 = 3;
pub const LINK_KIND_ORIFICE: u8 = 4;
pub const LINK_KIND_WEIR: u8 = 5;

pub const LINK_FLAG_CLOSED: u8 = 1 << 0;
pub const LINK_FLAG_CHECK_VALVE: u8 = 1 << 1;
pub const LINK_FLAG_CIRCULAR: u8 = 1 << 2;

/// JSON metadata returned by `GET /api/v1/scenarios/:sid/network-meta`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NetworkMeta {
    pub project_id: String,
    pub scenario_id: String,
    pub scenario_name: String,
    pub doc_hash: String,
    pub geometry_hash: String,
    pub geometry_schema_version: u16,
    pub coordinate_algorithm_version: u16,
    pub engine: String,
    pub unit_system: String,
    pub flow_unit: String,
    pub headloss_or_routing: String,
    pub coord_mode: CoordMode,
    pub coord_note: String,
    pub bounds: [[f64; 2]; 2],
    pub node_count: u32,
    pub link_count: u32,
    pub has_results: bool,
    pub latest_run_id: Option<String>,
    pub latest_run_has_chunks: bool,
}

/// Embedded JSON metadata inside `HWG1` binary header.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GeometryBinaryMeta {
    pub project_id: String,
    pub scenario_id: String,
    pub scenario_name: String,
    pub doc_hash: String,
    pub geometry_hash: String,
    pub geometry_schema_version: u16,
    pub coordinate_algorithm_version: u16,
    pub engine: String,
    pub unit_system: String,
    pub flow_unit: String,
    pub headloss_or_routing: String,
    pub coord_mode: CoordMode,
    pub coord_note: String,
    pub bounds: [[f64; 2]; 2],
    pub node_count: u32,
    pub link_count: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SectionDescriptor {
    pub section_id: u32,
    pub elem_size: u32,
    pub offset: u64,
    pub byte_len: u64,
}

/// Cached geometry payload independent of scenario_id/project_id, keyed by
/// `(doc_hash, GEOMETRY_SCHEMA_VERSION, COORDINATE_ALGORITHM_VERSION)`.
#[derive(Debug, Clone)]
pub struct CachedGeometryPayload {
    pub geometry_hash: String,
    pub engine: String,
    pub unit_system: String,
    pub flow_unit: String,
    pub headloss_or_routing: String,
    pub coord_mode: CoordMode,
    pub coord_note: String,
    pub bounds: [[f64; 2]; 2],
    pub node_count: u32,
    pub link_count: u32,
    pub node_ids: Vec<String>,
    pub link_ids: Vec<String>,
    pub allow_extra_result_elements: bool,
    pub sections: Vec<SectionDescriptor>,
    pub payload: Vec<u8>,
}

impl CachedGeometryPayload {
    pub fn build(doc_hash: &str, model: &HydroModel) -> io::Result<Self> {
        let extracted = extract_network_geometry(model);
        let allow_extra_result_elements = match model {
            HydroModel::Swmm(swmm) => swmm
                .preserved_sections
                .iter()
                .any(|s| s.eq_ignore_ascii_case("OUTLETS") || s.eq_ignore_ascii_case("DIVIDERS")),
            HydroModel::Epanet(_) => false,
        };
        let mut built = Self::from_extracted(doc_hash, &extracted)?;
        built.allow_extra_result_elements = allow_extra_result_elements;
        Ok(built)
    }

    pub fn from_extracted(
        doc_hash: &str,
        extracted: &ExtractedNetworkGeometry,
    ) -> io::Result<Self> {
        let node_count = u32::try_from(extracted.nodes.len())
            .map_err(|_| invalid_data("node count exceeds u32"))?;
        let link_count = u32::try_from(extracted.links.len())
            .map_err(|_| invalid_data("link count exceeds u32"))?;

        // Validate unique IDs, finite map_coords, and non-dangling link endpoints.
        let mut seen_nodes = HashSet::with_capacity(extracted.nodes.len());
        for node in &extracted.nodes {
            if !seen_nodes.insert(node.id.to_ascii_uppercase()) {
                return Err(invalid_data(format!("duplicate node ID: {}", node.id)));
            }
            if !node.map_coord[0].is_finite() || !node.map_coord[1].is_finite() {
                return Err(invalid_data(format!(
                    "non-finite map_coord on node {}",
                    node.id
                )));
            }
        }
        let mut seen_links = HashSet::with_capacity(extracted.links.len());
        for link in &extracted.links {
            if !seen_links.insert(link.id.to_ascii_uppercase()) {
                return Err(invalid_data(format!("duplicate link ID: {}", link.id)));
            }
            if link.from_index >= node_count || link.to_index >= node_count {
                return Err(invalid_data(format!(
                    "dangling endpoint on link {} ({} -> {})",
                    link.id, link.from, link.to
                )));
            }
        }

        let n = extracted.nodes.len();
        let m = extracted.links.len();

        let mut node_raw_xy = Vec::with_capacity(n * 16);
        let mut node_map_xy = Vec::with_capacity(n * 16);
        let mut node_kind = Vec::with_capacity(n);
        let mut node_validity = vec![0u8; n.div_ceil(8)];
        let mut node_elev = Vec::with_capacity(n * 4);
        let mut node_id_offsets = Vec::with_capacity((n + 1) * 4);
        let mut node_id_utf8 = Vec::new();
        node_id_offsets.extend_from_slice(&0u32.to_le_bytes());

        for (i, node) in extracted.nodes.iter().enumerate() {
            if let Some([rx, ry]) = node.raw_coord {
                node_validity[i >> 3] |= 1u8 << (i & 7);
                node_raw_xy.extend_from_slice(&rx.to_le_bytes());
                node_raw_xy.extend_from_slice(&ry.to_le_bytes());
            } else {
                node_raw_xy.extend_from_slice(&f64::NAN.to_le_bytes());
                node_raw_xy.extend_from_slice(&f64::NAN.to_le_bytes());
            }
            node_map_xy.extend_from_slice(&node.map_coord[0].to_le_bytes());
            node_map_xy.extend_from_slice(&node.map_coord[1].to_le_bytes());
            node_kind.push(encode_node_kind(node.kind));
            let elev = node
                .elevation_m
                .filter(|v| v.is_finite())
                .map_or(f32::NAN, |v| v as f32);
            node_elev.extend_from_slice(&elev.to_le_bytes());
            node_id_utf8.extend_from_slice(node.id.as_bytes());
            let end = u32::try_from(node_id_utf8.len())
                .map_err(|_| invalid_data("node ID utf8 table exceeds u32"))?;
            node_id_offsets.extend_from_slice(&end.to_le_bytes());
        }

        let mut link_from = Vec::with_capacity(m * 4);
        let mut link_to = Vec::with_capacity(m * 4);
        let mut link_kind = Vec::with_capacity(m);
        let mut link_diameter = Vec::with_capacity(m * 4);
        let mut link_length = Vec::with_capacity(m * 4);
        let mut link_flags = Vec::with_capacity(m);
        let mut link_id_offsets = Vec::with_capacity((m + 1) * 4);
        let mut link_id_utf8 = Vec::new();
        let mut link_vertex_offsets = Vec::with_capacity((m + 1) * 4);
        let mut link_vertex_xy = Vec::new();
        let mut total_vertices: u32 = 0;
        link_id_offsets.extend_from_slice(&0u32.to_le_bytes());
        link_vertex_offsets.extend_from_slice(&0u32.to_le_bytes());

        for (i, link) in extracted.links.iter().enumerate() {
            link_from.extend_from_slice(&link.from_index.to_le_bytes());
            link_to.extend_from_slice(&link.to_index.to_le_bytes());
            link_kind.push(encode_link_kind(link.kind));
            let diam = link
                .diameter_mm
                .filter(|v| v.is_finite())
                .map_or(f32::NAN, |v| v as f32);
            link_diameter.extend_from_slice(&diam.to_le_bytes());
            let len = link
                .length_m
                .filter(|v| v.is_finite())
                .map_or(f32::NAN, |v| v as f32);
            link_length.extend_from_slice(&len.to_le_bytes());
            let mut flags = 0u8;
            if link
                .status
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case("CLOSED"))
            {
                flags |= LINK_FLAG_CLOSED;
            }
            if link
                .status
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case("CV"))
            {
                flags |= LINK_FLAG_CHECK_VALVE;
            }
            if link.is_circular {
                flags |= LINK_FLAG_CIRCULAR;
            }
            link_flags.push(flags);
            link_id_utf8.extend_from_slice(link.id.as_bytes());
            let end = u32::try_from(link_id_utf8.len())
                .map_err(|_| invalid_data("link ID utf8 table exceeds u32"))?;
            link_id_offsets.extend_from_slice(&end.to_le_bytes());
            if let Some(verts) = extracted.link_vertices.get(i) {
                for &[vx, vy] in verts {
                    if !vx.is_finite() || !vy.is_finite() {
                        return Err(invalid_data(format!(
                            "non-finite polyline vertex on link {}",
                            link.id
                        )));
                    }
                    link_vertex_xy.extend_from_slice(&vx.to_le_bytes());
                    link_vertex_xy.extend_from_slice(&vy.to_le_bytes());
                    total_vertices = total_vertices
                        .checked_add(1)
                        .ok_or_else(|| invalid_data("link vertex count exceeds u32"))?;
                }
            }
            link_vertex_offsets.extend_from_slice(&total_vertices.to_le_bytes());
        }

        // Emit base 15 sections unconditionally; append optional polyline sections 16 & 17
        // if and only if at least one intermediate link vertex exists (100% 0D1 backward compatible).
        let mut raw_sections: Vec<(u32, u32, &[u8])> = vec![
            (SEC_NODE_RAW_XY, 8, &node_raw_xy),
            (SEC_NODE_MAP_XY, 8, &node_map_xy),
            (SEC_NODE_KIND, 1, &node_kind),
            (SEC_NODE_VALIDITY, 1, &node_validity),
            (SEC_NODE_ELEVATION_F32, 4, &node_elev),
            (SEC_LINK_FROM, 4, &link_from),
            (SEC_LINK_TO, 4, &link_to),
            (SEC_LINK_KIND, 1, &link_kind),
            (SEC_LINK_DIAMETER_MM, 4, &link_diameter),
            (SEC_LINK_LENGTH_M, 4, &link_length),
            (SEC_LINK_FLAGS, 1, &link_flags),
            (SEC_NODE_ID_OFFSETS, 4, &node_id_offsets),
            (SEC_NODE_ID_UTF8, 1, &node_id_utf8),
            (SEC_LINK_ID_OFFSETS, 4, &link_id_offsets),
            (SEC_LINK_ID_UTF8, 1, &link_id_utf8),
        ];
        if total_vertices > 0 {
            raw_sections.push((SEC_LINK_VERTEX_OFFSETS, 4, &link_vertex_offsets));
            raw_sections.push((SEC_LINK_VERTEX_XY, 8, &link_vertex_xy));
        }

        let total_cap: usize = raw_sections.iter().map(|(_, _, b)| align8(b.len())).sum();
        let mut payload = Vec::with_capacity(total_cap);
        let mut sections = Vec::with_capacity(raw_sections.len());
        for (section_id, elem_size, data) in raw_sections {
            let offset = payload.len() as u64;
            let byte_len = data.len() as u64;
            payload.extend_from_slice(data);
            let padded = align8(payload.len());
            payload.resize(padded, 0);
            sections.push(SectionDescriptor {
                section_id,
                elem_size,
                offset,
                byte_len,
            });
        }

        let geometry_hash = hash(
            &[
                doc_hash.as_bytes(),
                &GEOMETRY_SCHEMA_VERSION.to_le_bytes(),
                &COORDINATE_ALGORITHM_VERSION.to_le_bytes(),
                &payload,
            ]
            .concat(),
        );

        let node_ids: Vec<String> = extracted.nodes.iter().map(|n| n.id.clone()).collect();
        let link_ids: Vec<String> = extracted.links.iter().map(|l| l.id.clone()).collect();
        Ok(Self {
            geometry_hash,
            engine: extracted.engine.to_owned(),
            unit_system: extracted.unit_system.clone(),
            flow_unit: extracted.flow_unit.clone(),
            headloss_or_routing: extracted.headloss_or_routing.clone(),
            coord_mode: extracted.coord_mode,
            coord_note: extracted.coord_note.clone(),
            bounds: extracted.bounds,
            node_count,
            link_count,
            node_ids,
            link_ids,
            allow_extra_result_elements: false,
            sections,
            payload,
        })
    }

    pub fn assemble_wire(
        &self,
        project_id: &str,
        scenario_id: &str,
        scenario_name: &str,
        doc_hash: &str,
    ) -> io::Result<Vec<u8>> {
        let meta = GeometryBinaryMeta {
            project_id: project_id.to_owned(),
            scenario_id: scenario_id.to_owned(),
            scenario_name: scenario_name.to_owned(),
            doc_hash: doc_hash.to_owned(),
            geometry_hash: self.geometry_hash.clone(),
            geometry_schema_version: GEOMETRY_SCHEMA_VERSION,
            coordinate_algorithm_version: COORDINATE_ALGORITHM_VERSION,
            engine: self.engine.clone(),
            unit_system: self.unit_system.clone(),
            flow_unit: self.flow_unit.clone(),
            headloss_or_routing: self.headloss_or_routing.clone(),
            coord_mode: self.coord_mode,
            coord_note: self.coord_note.clone(),
            bounds: self.bounds,
            node_count: self.node_count,
            link_count: self.link_count,
        };
        let meta_bytes =
            serde_json::to_vec(&meta).map_err(|e| invalid_data(format!("meta json: {e}")))?;
        let meta_len = u32::try_from(meta_bytes.len())
            .map_err(|_| invalid_data("geometry meta exceeds u32"))?;
        let meta_block_len = align8(4 + meta_bytes.len());
        let section_dir_len = self.sections.len() * 24;
        let header_len = align8(24 + meta_block_len + section_dir_len);
        let header_len_u32 =
            u32::try_from(header_len).map_err(|_| invalid_data("geometry header exceeds u32"))?;
        let section_count_u32 = u32::try_from(self.sections.len())
            .map_err(|_| invalid_data("section count exceeds u32"))?;
        let payload_len = self.payload.len() as u64;

        let mut out = Vec::with_capacity(header_len + self.payload.len());
        out.extend_from_slice(&HWG1_MAGIC);
        out.extend_from_slice(&GEOMETRY_SCHEMA_VERSION.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&header_len_u32.to_le_bytes());
        out.extend_from_slice(&section_count_u32.to_le_bytes());
        out.extend_from_slice(&payload_len.to_le_bytes());

        out.extend_from_slice(&meta_len.to_le_bytes());
        out.extend_from_slice(&meta_bytes);
        out.resize(24 + meta_block_len, 0);

        for sec in &self.sections {
            out.extend_from_slice(&sec.section_id.to_le_bytes());
            out.extend_from_slice(&sec.elem_size.to_le_bytes());
            out.extend_from_slice(&sec.offset.to_le_bytes());
            out.extend_from_slice(&sec.byte_len.to_le_bytes());
        }
        out.resize(header_len, 0);
        out.extend_from_slice(&self.payload);
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn to_network_meta(
        &self,
        project_id: &str,
        scenario_id: &str,
        scenario_name: &str,
        doc_hash: &str,
        has_results: bool,
        latest_run_id: Option<String>,
        latest_run_has_chunks: bool,
    ) -> NetworkMeta {
        NetworkMeta {
            project_id: project_id.to_owned(),
            scenario_id: scenario_id.to_owned(),
            scenario_name: scenario_name.to_owned(),
            doc_hash: doc_hash.to_owned(),
            geometry_hash: self.geometry_hash.clone(),
            geometry_schema_version: GEOMETRY_SCHEMA_VERSION,
            coordinate_algorithm_version: COORDINATE_ALGORITHM_VERSION,
            engine: self.engine.clone(),
            unit_system: self.unit_system.clone(),
            flow_unit: self.flow_unit.clone(),
            headloss_or_routing: self.headloss_or_routing.clone(),
            coord_mode: self.coord_mode,
            coord_note: self.coord_note.clone(),
            bounds: self.bounds,
            node_count: self.node_count,
            link_count: self.link_count,
            has_results,
            latest_run_id,
            latest_run_has_chunks,
        }
    }
}

/// Bounded in-memory cache of static geometry payloads keyed by
/// `(doc_hash, geometry_schema_version, coordinate_algorithm_version)`.
pub struct GeometryCache {
    max_bytes: usize,
    used_bytes: usize,
    entries: HashMap<(String, u16, u16), std::sync::Arc<CachedGeometryPayload>>,
    order: VecDeque<(String, u16, u16)>,
}

impl GeometryCache {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes: max_bytes.max(1024 * 1024),
            used_bytes: 0,
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    pub fn get(&self, doc_hash: &str) -> Option<std::sync::Arc<CachedGeometryPayload>> {
        self.entries
            .get(&(
                doc_hash.to_owned(),
                GEOMETRY_SCHEMA_VERSION,
                COORDINATE_ALGORITHM_VERSION,
            ))
            .cloned()
    }

    pub fn insert(&mut self, doc_hash: &str, value: std::sync::Arc<CachedGeometryPayload>) {
        let key = (
            doc_hash.to_owned(),
            GEOMETRY_SCHEMA_VERSION,
            COORDINATE_ALGORITHM_VERSION,
        );
        let cost = value.payload.len();
        if cost > self.max_bytes {
            return;
        }
        if let Some(old) = self.entries.remove(&key) {
            self.used_bytes = self.used_bytes.saturating_sub(old.payload.len());
        }
        while self.used_bytes.saturating_add(cost) > self.max_bytes {
            let Some(evict_key) = self.order.pop_front() else {
                break;
            };
            if let Some(removed) = self.entries.remove(&evict_key) {
                self.used_bytes = self.used_bytes.saturating_sub(removed.payload.len());
            }
        }
        self.used_bytes = self.used_bytes.saturating_add(cost);
        self.entries.insert(key.clone(), value);
        self.order.push_back(key);
    }
}

/// Decoded and strictly validated `HWG1` frame (used by Rust tests & verification).
#[derive(Debug, Clone)]
pub struct DecodedGeometryV1 {
    pub meta: GeometryBinaryMeta,
    pub node_ids: Vec<String>,
    pub node_raw_xy: Vec<Option<[f64; 2]>>,
    pub node_map_xy: Vec<[f64; 2]>,
    pub node_kind: Vec<u8>,
    pub node_elevation_f32: Vec<f32>,
    pub link_ids: Vec<String>,
    pub link_from: Vec<u32>,
    pub link_to: Vec<u32>,
    pub link_kind: Vec<u8>,
    pub link_diameter_mm: Vec<f32>,
    pub link_length_m: Vec<f32>,
    pub link_flags: Vec<u8>,
    /// Optional Phase 0D2 polyline vertex offset table (`link_count + 1`).
    pub link_vertex_offsets: Option<Vec<u32>>,
    /// Optional Phase 0D2 intermediate polyline vertices `[map_x, map_y]`.
    pub link_vertex_xy: Option<Vec<[f64; 2]>>,
}

/// Strictly validates and decodes an `HWG1` binary frame, checking bounds, alignment,
/// checked arithmetic, unique IDs, finite map coords and non-dangling link endpoints.
pub fn decode_geometry_v1(bytes: &[u8]) -> io::Result<DecodedGeometryV1> {
    if bytes.len() < 24 {
        return Err(invalid_data("HWG1 frame shorter than 24-byte header"));
    }
    if bytes[0..4] != HWG1_MAGIC {
        return Err(invalid_data("invalid HWG1 magic"));
    }
    let schema_version = u16::from_le_bytes([bytes[4], bytes[5]]);
    if schema_version != GEOMETRY_SCHEMA_VERSION {
        return Err(invalid_data(format!(
            "unsupported HWG1 schema_version {schema_version}"
        )));
    }
    let header_len = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    let section_count = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
    let payload_len = u64::from_le_bytes(bytes[16..24].try_into().unwrap());
    if header_len < 28 || !header_len.is_multiple_of(8) || header_len > bytes.len() {
        return Err(invalid_data("invalid HWG1 header_len"));
    }
    let expected_total = (header_len as u64)
        .checked_add(payload_len)
        .ok_or_else(|| invalid_data("HWG1 total length overflow"))?;
    if expected_total != bytes.len() as u64 {
        return Err(invalid_data("HWG1 payload_len does not match buffer size"));
    }

    let meta_len = u32::from_le_bytes(bytes[24..28].try_into().unwrap()) as usize;
    let meta_end = 28usize
        .checked_add(meta_len)
        .ok_or_else(|| invalid_data("HWG1 meta_len overflow"))?;
    if meta_end > header_len {
        return Err(invalid_data("HWG1 meta extends past header_len"));
    }
    let meta: GeometryBinaryMeta = serde_json::from_slice(&bytes[28..meta_end])
        .map_err(|e| invalid_data(format!("invalid HWG1 metadata JSON: {e}")))?;

    let dir_start = 24 + align8(4 + meta_len);
    let dir_bytes = section_count
        .checked_mul(24)
        .ok_or_else(|| invalid_data("HWG1 section directory overflow"))?;
    let dir_end = dir_start
        .checked_add(dir_bytes)
        .ok_or_else(|| invalid_data("HWG1 section directory end overflow"))?;
    if dir_end > header_len {
        return Err(invalid_data(
            "HWG1 section directory extends past header_len",
        ));
    }

    let payload = &bytes[header_len..];
    let mut sections: HashMap<u32, &[u8]> = HashMap::with_capacity(section_count);
    for idx in 0..section_count {
        let base = dir_start + idx * 24;
        let section_id = u32::from_le_bytes(bytes[base..base + 4].try_into().unwrap());
        let elem_size = u32::from_le_bytes(bytes[base + 4..base + 8].try_into().unwrap());
        let offset = u64::from_le_bytes(bytes[base + 8..base + 16].try_into().unwrap());
        let byte_len = u64::from_le_bytes(bytes[base + 16..base + 24].try_into().unwrap());
        if elem_size == 0
            || !offset.is_multiple_of(8)
            || !byte_len.is_multiple_of(u64::from(elem_size))
        {
            return Err(invalid_data(format!(
                "invalid alignment or elem_size for section {section_id}"
            )));
        }
        let end = offset
            .checked_add(byte_len)
            .ok_or_else(|| invalid_data("section offset+len overflow"))?;
        if end > payload.len() as u64 {
            return Err(invalid_data(format!(
                "section {section_id} out of payload bounds"
            )));
        }
        if sections
            .insert(section_id, &payload[offset as usize..end as usize])
            .is_some()
        {
            return Err(invalid_data(format!("duplicate section {section_id}")));
        }
    }

    let req = |id: u32| -> io::Result<&[u8]> {
        sections
            .get(&id)
            .copied()
            .ok_or_else(|| invalid_data(format!("missing HWG1 section {id}")))
    };

    let n = meta.node_count as usize;
    let m = meta.link_count as usize;

    let raw_xy_bytes = req(SEC_NODE_RAW_XY)?;
    let map_xy_bytes = req(SEC_NODE_MAP_XY)?;
    let node_kind = req(SEC_NODE_KIND)?.to_vec();
    let node_validity = req(SEC_NODE_VALIDITY)?;
    let node_elev_bytes = req(SEC_NODE_ELEVATION_F32)?;
    let link_from_bytes = req(SEC_LINK_FROM)?;
    let link_to_bytes = req(SEC_LINK_TO)?;
    let link_kind = req(SEC_LINK_KIND)?.to_vec();
    let link_diam_bytes = req(SEC_LINK_DIAMETER_MM)?;
    let link_len_bytes = req(SEC_LINK_LENGTH_M)?;
    let link_flags = req(SEC_LINK_FLAGS)?.to_vec();
    let node_id_offsets = read_u32_vec(req(SEC_NODE_ID_OFFSETS)?)?;
    let node_id_utf8 = req(SEC_NODE_ID_UTF8)?;
    let link_id_offsets = read_u32_vec(req(SEC_LINK_ID_OFFSETS)?)?;
    let link_id_utf8 = req(SEC_LINK_ID_UTF8)?;

    if raw_xy_bytes.len() != n.checked_mul(16).ok_or_else(|| invalid_data("overflow"))?
        || map_xy_bytes.len() != n.checked_mul(16).ok_or_else(|| invalid_data("overflow"))?
        || node_kind.len() != n
        || node_validity.len() != n.div_ceil(8)
        || node_elev_bytes.len() != n.checked_mul(4).ok_or_else(|| invalid_data("overflow"))?
        || link_from_bytes.len() != m.checked_mul(4).ok_or_else(|| invalid_data("overflow"))?
        || link_to_bytes.len() != m.checked_mul(4).ok_or_else(|| invalid_data("overflow"))?
        || link_kind.len() != m
        || link_diam_bytes.len() != m.checked_mul(4).ok_or_else(|| invalid_data("overflow"))?
        || link_len_bytes.len() != m.checked_mul(4).ok_or_else(|| invalid_data("overflow"))?
        || link_flags.len() != m
    {
        return Err(invalid_data(
            "HWG1 section byte length mismatch with counts",
        ));
    }

    let node_ids = decode_id_table(&node_id_offsets, node_id_utf8, n)?;
    let link_ids = decode_id_table(&link_id_offsets, link_id_utf8, m)?;
    let mut seen = HashSet::with_capacity(n);
    for id in &node_ids {
        if !seen.insert(id.to_ascii_uppercase()) {
            return Err(invalid_data(format!("duplicate decoded node ID {id}")));
        }
    }
    let mut seen_links = HashSet::with_capacity(m);
    for id in &link_ids {
        if !seen_links.insert(id.to_ascii_uppercase()) {
            return Err(invalid_data(format!("duplicate decoded link ID {id}")));
        }
    }

    let mut node_raw_xy = Vec::with_capacity(n);
    let mut node_map_xy = Vec::with_capacity(n);
    for i in 0..n {
        let valid = (node_validity[i >> 3] & (1u8 << (i & 7))) != 0;
        let rx = f64::from_le_bytes(raw_xy_bytes[i * 16..i * 16 + 8].try_into().unwrap());
        let ry = f64::from_le_bytes(raw_xy_bytes[i * 16 + 8..i * 16 + 16].try_into().unwrap());
        if valid {
            if !rx.is_finite() || !ry.is_finite() {
                return Err(invalid_data("valid node_raw_xy contains non-finite value"));
            }
            node_raw_xy.push(Some([rx, ry]));
        } else {
            node_raw_xy.push(None);
        }
        let mx = f64::from_le_bytes(map_xy_bytes[i * 16..i * 16 + 8].try_into().unwrap());
        let my = f64::from_le_bytes(map_xy_bytes[i * 16 + 8..i * 16 + 16].try_into().unwrap());
        if !mx.is_finite() || !my.is_finite() {
            return Err(invalid_data("node_map_xy contains non-finite value"));
        }
        node_map_xy.push([mx, my]);
    }

    let node_elevation_f32 = read_f32_vec(node_elev_bytes)?;
    let link_from = read_u32_vec(link_from_bytes)?;
    let link_to = read_u32_vec(link_to_bytes)?;
    for (&f, &t) in link_from.iter().zip(&link_to) {
        if f >= meta.node_count || t >= meta.node_count {
            return Err(invalid_data("decoded link endpoint out of node bounds"));
        }
    }
    let link_diameter_mm = read_f32_vec(link_diam_bytes)?;
    let link_length_m = read_f32_vec(link_len_bytes)?;

    let has_vert_off = sections.contains_key(&SEC_LINK_VERTEX_OFFSETS);
    let has_vert_xy = sections.contains_key(&SEC_LINK_VERTEX_XY);
    if has_vert_off != has_vert_xy {
        return Err(invalid_data(
            "HWG1 polyline sections 16 and 17 must appear together",
        ));
    }
    let (link_vertex_offsets, link_vertex_xy) = if has_vert_off {
        let offsets = read_u32_vec(req(SEC_LINK_VERTEX_OFFSETS)?)?;
        if offsets.len() != m + 1 {
            return Err(invalid_data("HWG1 SEC_LINK_VERTEX_OFFSETS length mismatch"));
        }
        if offsets[0] != 0 {
            return Err(invalid_data("HWG1 SEC_LINK_VERTEX_OFFSETS[0] must be 0"));
        }
        for w in offsets.windows(2) {
            if w[1] < w[0] {
                return Err(invalid_data("HWG1 SEC_LINK_VERTEX_OFFSETS non-monotonic"));
            }
        }
        let total_verts = offsets[m] as usize;
        let xy_bytes = req(SEC_LINK_VERTEX_XY)?;
        let expected_xy_len = total_verts
            .checked_mul(16)
            .ok_or_else(|| invalid_data("HWG1 vertex byte len overflow"))?;
        if xy_bytes.len() != expected_xy_len {
            return Err(invalid_data("HWG1 SEC_LINK_VERTEX_XY length mismatch"));
        }
        let mut verts = Vec::with_capacity(total_verts);
        for i in 0..total_verts {
            let vx = f64::from_le_bytes(xy_bytes[i * 16..i * 16 + 8].try_into().unwrap());
            let vy = f64::from_le_bytes(xy_bytes[i * 16 + 8..i * 16 + 16].try_into().unwrap());
            if !vx.is_finite() || !vy.is_finite() {
                return Err(invalid_data(
                    "HWG1 SEC_LINK_VERTEX_XY contains non-finite value",
                ));
            }
            verts.push([vx, vy]);
        }
        (Some(offsets), Some(verts))
    } else {
        (None, None)
    };

    Ok(DecodedGeometryV1 {
        meta,
        node_ids,
        node_raw_xy,
        node_map_xy,
        node_kind,
        node_elevation_f32,
        link_ids,
        link_from,
        link_to,
        link_kind,
        link_diameter_mm,
        link_length_m,
        link_flags,
        link_vertex_offsets,
        link_vertex_xy,
    })
}

/// Encodes a cleaning-draft [`TopologyGraph`] into an independent `HWG1` binary frame for
/// interactive map preview, keeping draft identity (`import-draft:{session_id}:r{revision}`)
/// and `geometry_hash` strictly separate from formal scenarios.
///
/// Includes intermediate polyline vertices (`SEC_LINK_VERTEX_OFFSETS = 16`,
/// `SEC_LINK_VERTEX_XY = 17`) whenever any active link carries > 2 vertices, and synthesizes
/// temporary endpoint anchors for dangling links so un-snapped pipes remain visible on the map.
pub fn encode_topology_graph_hwg1(
    session_id: &str,
    revision: u64,
    graph: &TopologyGraph,
    crs: &CrsDefinition,
) -> io::Result<Vec<u8>> {
    let scenario_id = format!("import-draft:{session_id}:r{revision}");
    let scenario_name = format!("导入清洗草稿 r{revision}");
    let graph_hash = canonical_json_hash(graph)
        .map_err(|e| invalid_data(format!("canonical topology graph hash: {e}")))?;
    let crs_hash =
        canonical_json_hash(crs).map_err(|e| invalid_data(format!("canonical crs hash: {e}")))?;
    let draft_doc_hash = hash(
        &[
            b"hwg1-import-draft-v1\0".as_slice(),
            scenario_id.as_bytes(),
            b"\0",
            graph_hash.as_bytes(),
            b"\0",
            crs_hash.as_bytes(),
        ]
        .concat(),
    );

    // Collect finite planar engineering points across active nodes and link vertices to compute
    // a shared conformal planar normalization transform into [-0.10, 0.10].
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut any_xy = false;
    let mut record_pt = |x: f64, y: f64| {
        if x.is_finite() && y.is_finite() {
            min_x = min_x.min(x);
            max_x = max_x.max(x);
            min_y = min_y.min(y);
            max_y = max_y.max(y);
            any_xy = true;
        }
    };
    for n in graph.nodes.iter().filter(|n| !n.excluded) {
        if let Some(p) = n.engineering_xy {
            record_pt(p.x, p.y);
        }
    }
    for l in graph.links.iter().filter(|l| !l.excluded) {
        for p in &l.vertices_m {
            record_pt(p.x, p.y);
        }
    }

    let (coord_mode, coord_note, cx, cy, scale) = if any_xy {
        let span_x = (max_x - min_x).abs();
        let span_y = (max_y - min_y).abs();
        let max_span = span_x.max(span_y).max(1.0);
        let cx = min_x + (max_x - min_x) * 0.5;
        let cy = min_y + (max_y - min_y) * 0.5;
        let scale = 0.20 / max_span;
        (
            CoordMode::NormalizedPlanar,
            "导入清洗草稿几何预览（等比保形投影，悬停展示工程平面坐标，不代表已求解结果）"
                .to_owned(),
            cx,
            cy,
            scale,
        )
    } else {
        (
            CoordMode::SyntheticLayout,
            "导入清洗草稿暂无有效坐标（预览状态，不代表已求解结果）".to_owned(),
            0.0,
            0.0,
            1.0,
        )
    };
    let project_xy = |x: f64, y: f64| -> [f64; 2] {
        let mx = (x - cx) * scale;
        let my = (y - cy) * scale;
        if mx.is_finite() && my.is_finite() {
            [mx, my]
        } else {
            [0.0, 0.0]
        }
    };

    // Build unique-ID node list (disambiguating duplicate draft IDs so ID-01 drafts still preview).
    let mut nodes: Vec<ExtractedNode> = Vec::new();
    let mut node_index_by_uid: HashMap<String, u32> = HashMap::new();
    let mut used_node_ids: HashSet<String> = HashSet::new();

    for (idx, n) in graph.nodes.iter().filter(|n| !n.excluded).enumerate() {
        let mut display_id = n.engine_id.as_str().to_owned();
        if display_id.is_empty() || !used_node_ids.insert(display_id.to_ascii_uppercase()) {
            display_id = format!("{}#{}", n.engine_id, idx + 1);
            while !used_node_ids.insert(display_id.to_ascii_uppercase()) {
                display_id.push('_');
            }
        }
        let raw_coord = n
            .engineering_xy
            .filter(|p| p.x.is_finite() && p.y.is_finite())
            .map(|p| [p.x, p.y]);
        let map_coord = raw_coord.map_or([0.0, 0.0], |[x, y]| project_xy(x, y));
        let kind = match n.kind {
            SemanticNodeKind::Junction => "junction",
            SemanticNodeKind::Reservoir => "reservoir",
            SemanticNodeKind::Tank => "tank",
            SemanticNodeKind::Storage => "storage",
            SemanticNodeKind::Outfall => "outfall",
        };
        let node_idx =
            u32::try_from(nodes.len()).map_err(|_| invalid_data("draft node count exceeds u32"))?;
        node_index_by_uid.insert(n.uid.as_str().to_owned(), node_idx);
        nodes.push(ExtractedNode {
            id: display_id,
            kind,
            map_coord,
            raw_coord,
            elevation_m: n
                .invert_or_elevation_m
                .value
                .known()
                .or_else(|| n.total_head_m.value.known())
                .copied(),
            base_demand_raw: None,
            base_demand_m3s: n.base_demand_lps.value.known().map(|q| q / 1000.0),
            max_depth_m: n.max_depth_m.value.known().copied(),
        });
    }

    let mut links: Vec<ExtractedLink> = Vec::new();
    let mut link_vertices: Vec<Vec<[f64; 2]>> = Vec::new();
    let mut used_link_ids: HashSet<String> = HashSet::new();

    for (l_idx, l) in graph.links.iter().filter(|l| !l.excluded).enumerate() {
        let from_index = match l
            .from_node_uid
            .as_ref()
            .and_then(|u| node_index_by_uid.get(u.as_str()).copied())
        {
            Some(i) => i,
            None => {
                let Some(p0) = l
                    .vertices_m
                    .first()
                    .copied()
                    .filter(|p| p.x.is_finite() && p.y.is_finite())
                else {
                    continue;
                };
                let mut anchor_id = format!("__draft_start_{}_{}", l.engine_id, l_idx);
                while !used_node_ids.insert(anchor_id.to_ascii_uppercase()) {
                    anchor_id.push('_');
                }
                let idx = u32::try_from(nodes.len())
                    .map_err(|_| invalid_data("draft node count exceeds u32"))?;
                nodes.push(ExtractedNode {
                    id: anchor_id,
                    kind: "junction",
                    map_coord: project_xy(p0.x, p0.y),
                    raw_coord: Some([p0.x, p0.y]),
                    elevation_m: None,
                    base_demand_raw: None,
                    base_demand_m3s: None,
                    max_depth_m: None,
                });
                idx
            }
        };
        let to_index = match l
            .to_node_uid
            .as_ref()
            .and_then(|u| node_index_by_uid.get(u.as_str()).copied())
        {
            Some(i) => i,
            None => {
                let Some(p1) = l
                    .vertices_m
                    .last()
                    .copied()
                    .filter(|p| p.x.is_finite() && p.y.is_finite())
                else {
                    continue;
                };
                let mut anchor_id = format!("__draft_end_{}_{}", l.engine_id, l_idx);
                while !used_node_ids.insert(anchor_id.to_ascii_uppercase()) {
                    anchor_id.push('_');
                }
                let idx = u32::try_from(nodes.len())
                    .map_err(|_| invalid_data("draft node count exceeds u32"))?;
                nodes.push(ExtractedNode {
                    id: anchor_id,
                    kind: "junction",
                    map_coord: project_xy(p1.x, p1.y),
                    raw_coord: Some([p1.x, p1.y]),
                    elevation_m: None,
                    base_demand_raw: None,
                    base_demand_m3s: None,
                    max_depth_m: None,
                });
                idx
            }
        };

        let mut display_link_id = l.engine_id.as_str().to_owned();
        if display_link_id.is_empty() || !used_link_ids.insert(display_link_id.to_ascii_uppercase())
        {
            display_link_id = format!("{}#{}", l.engine_id, l_idx + 1);
            while !used_link_ids.insert(display_link_id.to_ascii_uppercase()) {
                display_link_id.push('_');
            }
        }
        let kind = match l.kind {
            SemanticLinkKind::Pipe => "pipe",
            SemanticLinkKind::Conduit => "conduit",
            SemanticLinkKind::Pump => "pump",
            SemanticLinkKind::Valve => "valve",
            SemanticLinkKind::Weir => "weir",
            SemanticLinkKind::Orifice | SemanticLinkKind::Outlet => "orifice",
        };
        let diameter_mm = l.diameter.value.known().and_then(|d| {
            d.inner_diameter_mm
                .or(d.nominal_dn_mm.map(f64::from))
                .or(d.outer_diameter_mm)
        });
        let is_circular = l
            .shape
            .value
            .known()
            .is_none_or(|s| matches!(s, Shape::Circular));
        let intermediate_verts: Vec<[f64; 2]> = if l.vertices_m.len() > 2 {
            l.vertices_m[1..l.vertices_m.len() - 1]
                .iter()
                .filter(|p| p.x.is_finite() && p.y.is_finite())
                .map(|p| project_xy(p.x, p.y))
                .collect()
        } else {
            Vec::new()
        };

        let from_id = nodes[from_index as usize].id.clone();
        let to_id = nodes[to_index as usize].id.clone();
        link_vertices.push(intermediate_verts);
        links.push(ExtractedLink {
            id: display_link_id,
            kind,
            from: from_id,
            to: to_id,
            from_index,
            to_index,
            length_m: l.adopted_length_m.or(l.geometric_length_m),
            diameter_mm,
            shape: l.shape.value.known().map(|s| format!("{s:?}")),
            roughness_raw: l.roughness.value.known().map(|r| format!("{r}")),
            status: None,
            is_circular,
        });
    }

    let mut b_min_x = f64::INFINITY;
    let mut b_max_x = f64::NEG_INFINITY;
    let mut b_min_y = f64::INFINITY;
    let mut b_max_y = f64::NEG_INFINITY;
    let mut has_bounds = false;
    for pt in nodes
        .iter()
        .map(|n| n.map_coord)
        .chain(link_vertices.iter().flatten().copied())
    {
        if pt[0].is_finite() && pt[1].is_finite() {
            b_min_x = b_min_x.min(pt[0]);
            b_max_x = b_max_x.max(pt[0]);
            b_min_y = b_min_y.min(pt[1]);
            b_max_y = b_max_y.max(pt[1]);
            has_bounds = true;
        }
    }
    let bounds = if has_bounds {
        let pad_x = ((b_max_x - b_min_x) * 0.12).max(0.004);
        let pad_y = ((b_max_y - b_min_y) * 0.12).max(0.004);
        [
            [b_min_x - pad_x, b_min_y - pad_y],
            [b_max_x + pad_x, b_max_y + pad_y],
        ]
    } else {
        [[-0.05, -0.05], [0.05, 0.05]]
    };

    let (engine, flow_unit, routing) = match graph.target_engine {
        Some(ModelKind::Swmm) => ("swmm", "CMS", "DYNWAVE"),
        _ => ("epanet", "LPS", "HazenWilliams"),
    };
    let extracted = ExtractedNetworkGeometry {
        engine,
        unit_system: "Si".to_owned(),
        flow_unit: flow_unit.to_owned(),
        headloss_or_routing: routing.to_owned(),
        coord_mode,
        coord_note,
        bounds,
        nodes,
        links,
        link_vertices,
    };

    let payload = CachedGeometryPayload::from_extracted(&draft_doc_hash, &extracted)?;
    payload.assemble_wire(
        "import-draft",
        &scenario_id,
        &scenario_name,
        &draft_doc_hash,
    )
}

fn decode_id_table(offsets: &[u32], utf8: &[u8], count: usize) -> io::Result<Vec<String>> {
    if offsets.len() != count + 1 {
        return Err(invalid_data("ID offsets length mismatch"));
    }
    if offsets[0] != 0 || offsets[count] as usize != utf8.len() {
        return Err(invalid_data("ID offsets endpoints mismatch"));
    }
    let mut ids = Vec::with_capacity(count);
    for i in 0..count {
        let a = offsets[i] as usize;
        let b = offsets[i + 1] as usize;
        if b < a || b > utf8.len() {
            return Err(invalid_data("non-monotonic ID offsets"));
        }
        let s = std::str::from_utf8(&utf8[a..b])
            .map_err(|_| invalid_data("invalid UTF-8 in ID table"))?;
        ids.push(s.to_owned());
    }
    Ok(ids)
}

fn read_u32_vec(bytes: &[u8]) -> io::Result<Vec<u32>> {
    if !bytes.len().is_multiple_of(4) {
        return Err(invalid_data("u32 slice unaligned"));
    }
    Ok(bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&c| u32::from_le_bytes(c))
        .collect())
}

fn read_f32_vec(bytes: &[u8]) -> io::Result<Vec<f32>> {
    if !bytes.len().is_multiple_of(4) {
        return Err(invalid_data("f32 slice unaligned"));
    }
    Ok(bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&c| f32::from_le_bytes(c))
        .collect())
}

fn encode_node_kind(kind: &str) -> u8 {
    match kind {
        "junction" => NODE_KIND_JUNCTION,
        "reservoir" => NODE_KIND_RESERVOIR,
        "tank" => NODE_KIND_TANK,
        "storage" => NODE_KIND_STORAGE,
        "outfall" => NODE_KIND_OUTFALL,
        _ => NODE_KIND_JUNCTION,
    }
}

fn encode_link_kind(kind: &str) -> u8 {
    match kind {
        "pipe" => LINK_KIND_PIPE,
        "pump" => LINK_KIND_PUMP,
        "valve" => LINK_KIND_VALVE,
        "conduit" => LINK_KIND_CONDUIT,
        "orifice" => LINK_KIND_ORIFICE,
        "weir" => LINK_KIND_WEIR,
        _ => LINK_KIND_PIPE,
    }
}

const fn align8(n: usize) -> usize {
    (n + 7) & !7
}

fn invalid_data(msg: impl Into<String>) -> Error {
    Error::new(ErrorKind::InvalidData, msg.into())
}
