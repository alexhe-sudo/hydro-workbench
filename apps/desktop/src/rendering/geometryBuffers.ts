import type { GeometryBinaryMeta } from "../types/hydro";

export const HWG1_MAGIC = 0x31475748; // "HWG1" little-endian
export const GEOMETRY_SCHEMA_VERSION = 1;

export const SEC_NODE_RAW_XY = 1;
export const SEC_NODE_MAP_XY = 2;
export const SEC_NODE_KIND = 3;
export const SEC_NODE_VALIDITY = 4;
export const SEC_NODE_ELEVATION_F32 = 5;
export const SEC_LINK_FROM = 6;
export const SEC_LINK_TO = 7;
export const SEC_LINK_KIND = 8;
export const SEC_LINK_DIAMETER_MM = 9;
export const SEC_LINK_LENGTH_M = 10;
export const SEC_LINK_FLAGS = 11;
export const SEC_NODE_ID_OFFSETS = 12;
export const SEC_NODE_ID_UTF8 = 13;
export const SEC_LINK_ID_OFFSETS = 14;
export const SEC_LINK_ID_UTF8 = 15;
export const SEC_LINK_VERTEX_OFFSETS = 16;
export const SEC_LINK_VERTEX_XY = 17;

export const NODE_KIND_JUNCTION = 0;
export const NODE_KIND_RESERVOIR = 1;
export const NODE_KIND_TANK = 2;
export const NODE_KIND_STORAGE = 3;
export const NODE_KIND_OUTFALL = 4;

export const NODE_KIND_NAMES = ["junction", "reservoir", "tank", "storage", "outfall"] as const;
export const LINK_KIND_NAMES = ["pipe", "pump", "valve", "conduit", "orifice", "weir"] as const;

export const LINK_FLAG_CLOSED = 1 << 0;
export const LINK_FLAG_CHECK_VALVE = 1 << 1;
export const LINK_FLAG_CIRCULAR = 1 << 2;

export interface DecodedGeometryPayload {
  meta: GeometryBinaryMeta;
  nodeRawXY: Float64Array;
  nodeMapXY: Float64Array;
  nodeMercatorLocalXY: Float32Array;
  mercatorOrigin: [number, number];
  nodeKind: Uint8Array;
  nodeValidity: Uint8Array;
  nodeElevation: Float32Array;
  linkFrom: Uint32Array;
  linkTo: Uint32Array;
  linkKind: Uint8Array;
  linkDiameterMm: Float32Array;
  linkLengthM: Float32Array;
  linkFlags: Uint8Array;
  nodeIdOffsets: Uint32Array;
  nodeIdUtf8: Uint8Array;
  linkIdOffsets: Uint32Array;
  linkIdUtf8: Uint8Array;
  /** Optional Phase 0D2 polyline sections (backward-compatible with 15-section HWG1 payloads). */
  linkVertexOffsets?: Uint32Array;
  linkVertexMapXY?: Float64Array;
  linkVertexMercatorLocalXY?: Float32Array;
}

export interface GeometryIndexTables {
  nodeIds: string[];
  linkIds: string[];
  nodeIdToIndex: Map<string, number>;
  linkIdToIndex: Map<string, number>;
}

const textDecoder = new TextDecoder("utf-8");

export function lonLatToMercator(lon: number, lat: number): [number, number] {
  const clampedLat = Math.max(-85.05112878, Math.min(85.05112878, lat));
  const x = (lon + 180.0) / 360.0;
  const sinLat = Math.sin((clampedLat * Math.PI) / 180.0);
  const y = 0.5 - Math.log((1.0 + sinLat) / (1.0 - sinLat)) / (4.0 * Math.PI);
  return [x, y];
}

function align8(n: number): number {
  return (n + 7) & ~7;
}

export function decodeIdList(offsets: Uint32Array, utf8: Uint8Array, count: number): string[] {
  const ids = new Array<string>(count);
  for (let i = 0; i < count; i++) {
    ids[i] = textDecoder.decode(utf8.subarray(offsets[i], offsets[i + 1]));
  }
  return ids;
}

export function buildGeometryIndexTables(geom: DecodedGeometryPayload): GeometryIndexTables {
  const nodeIds = decodeIdList(geom.nodeIdOffsets, geom.nodeIdUtf8, geom.meta.node_count);
  const linkIds = decodeIdList(geom.linkIdOffsets, geom.linkIdUtf8, geom.meta.link_count);
  const nodeIdToIndex = new Map<string, number>();
  for (let i = 0; i < nodeIds.length; i++) {
    nodeIdToIndex.set(nodeIds[i], i);
    nodeIdToIndex.set(nodeIds[i].toUpperCase(), i);
  }
  const linkIdToIndex = new Map<string, number>();
  for (let i = 0; i < linkIds.length; i++) {
    linkIdToIndex.set(linkIds[i], i);
    linkIdToIndex.set(linkIds[i].toUpperCase(), i);
  }
  return { nodeIds, linkIds, nodeIdToIndex, linkIdToIndex };
}

/**
 * Returns the full polyline coordinate sequence `[lon, lat][]` for a link,
 * combining start node + optional intermediate vertices (sections 16/17) + end node.
 */
export function getLinkMapPolyline(geom: DecodedGeometryPayload, linkIndex: number): [number, number][] {
  const a = geom.linkFrom[linkIndex];
  const b = geom.linkTo[linkIndex];
  const pts: [number, number][] = [
    [geom.nodeMapXY[a * 2], geom.nodeMapXY[a * 2 + 1]],
  ];
  const offsets = geom.linkVertexOffsets;
  const vxy = geom.linkVertexMapXY;
  if (offsets && vxy && linkIndex + 1 < offsets.length) {
    const start = offsets[linkIndex];
    const end = offsets[linkIndex + 1];
    for (let vi = start; vi < end; vi++) {
      pts.push([vxy[vi * 2], vxy[vi * 2 + 1]]);
    }
  }
  pts.push([geom.nodeMapXY[b * 2], geom.nodeMapXY[b * 2 + 1]]);
  return pts;
}

export function decodeGeometryBinaryV1(buffer: ArrayBuffer): DecodedGeometryPayload {
  if (buffer.byteLength < 28) {
    throw new Error("HWG1 buffer too short");
  }
  const view = new DataView(buffer);
  const magic = view.getUint32(0, true);
  if (magic !== HWG1_MAGIC) {
    throw new Error(`Invalid HWG1 magic: 0x${magic.toString(16)}`);
  }
  const schemaVersion = view.getUint16(4, true);
  if (schemaVersion !== GEOMETRY_SCHEMA_VERSION) {
    throw new Error(`Unsupported HWG1 schema_version: ${schemaVersion}`);
  }
  const headerLen = view.getUint32(8, true);
  const sectionCount = view.getUint32(12, true);
  const payloadLenLow = view.getUint32(16, true);
  const payloadLenHigh = view.getUint32(20, true);
  const payloadLen = payloadLenHigh * 4294967296 + payloadLenLow;
  if (headerLen < 28 || headerLen % 8 !== 0 || headerLen + payloadLen !== buffer.byteLength) {
    throw new Error("HWG1 header_len / payload_len mismatch");
  }

  const metaLen = view.getUint32(24, true);
  if (28 + metaLen > headerLen) {
    throw new Error("HWG1 metadata overflows header_len");
  }
  const metaJson = textDecoder.decode(new Uint8Array(buffer, 28, metaLen));
  const meta = JSON.parse(metaJson) as GeometryBinaryMeta;

  const dirStart = 24 + align8(4 + metaLen);
  if (dirStart + sectionCount * 24 > headerLen) {
    throw new Error("HWG1 section directory overflows header_len");
  }

  const sections = new Map<number, { offset: number; byteLen: number }>();
  for (let i = 0; i < sectionCount; i++) {
    const base = dirStart + i * 24;
    const sectionId = view.getUint32(base, true);
    const elemSize = view.getUint32(base + 4, true);
    const offLo = view.getUint32(base + 8, true);
    const offHi = view.getUint32(base + 12, true);
    const lenLo = view.getUint32(base + 16, true);
    const lenHi = view.getUint32(base + 20, true);
    const offset = offHi * 4294967296 + offLo;
    const byteLen = lenHi * 4294967296 + lenLo;
    if (elemSize === 0 || offset % 8 !== 0 || offset + byteLen > payloadLen) {
      throw new Error(`Invalid HWG1 section ${sectionId}`);
    }
    sections.set(sectionId, { offset: headerLen + offset, byteLen });
  }

  const req = (id: number) => {
    const sec = sections.get(id);
    if (!sec) throw new Error(`Missing HWG1 section ${id}`);
    return sec;
  };

  const n = meta.node_count;
  const m = meta.link_count;

  const copyF64 = (id: number, count: number): Float64Array => {
    const s = req(id);
    if (s.byteLen !== count * 8) throw new Error(`Section ${id} f64 length mismatch`);
    const out = new Float64Array(count);
    for (let i = 0; i < count; i++) out[i] = view.getFloat64(s.offset + i * 8, true);
    return out;
  };
  const copyF32 = (id: number, count: number): Float32Array => {
    const s = req(id);
    if (s.byteLen !== count * 4) throw new Error(`Section ${id} f32 length mismatch`);
    const out = new Float32Array(count);
    for (let i = 0; i < count; i++) out[i] = view.getFloat32(s.offset + i * 4, true);
    return out;
  };
  const copyU32 = (id: number, count: number): Uint32Array => {
    const s = req(id);
    if (s.byteLen !== count * 4) throw new Error(`Section ${id} u32 length mismatch`);
    const out = new Uint32Array(count);
    for (let i = 0; i < count; i++) out[i] = view.getUint32(s.offset + i * 4, true);
    return out;
  };
  const copyU8 = (id: number, expected?: number): Uint8Array => {
    const s = req(id);
    if (expected !== undefined && s.byteLen !== expected) {
      throw new Error(`Section ${id} u8 length mismatch`);
    }
    return new Uint8Array(buffer.slice(s.offset, s.offset + s.byteLen));
  };

  const nodeRawXY = copyF64(SEC_NODE_RAW_XY, n * 2);
  const nodeMapXY = copyF64(SEC_NODE_MAP_XY, n * 2);
  const nodeKind = copyU8(SEC_NODE_KIND, n);
  const nodeValidity = copyU8(SEC_NODE_VALIDITY, Math.ceil(n / 8));
  const nodeElevation = copyF32(SEC_NODE_ELEVATION_F32, n);
  const linkFrom = copyU32(SEC_LINK_FROM, m);
  const linkTo = copyU32(SEC_LINK_TO, m);
  const linkKind = copyU8(SEC_LINK_KIND, m);
  const linkDiameterMm = copyF32(SEC_LINK_DIAMETER_MM, m);
  const linkLengthM = copyF32(SEC_LINK_LENGTH_M, m);
  const linkFlags = copyU8(SEC_LINK_FLAGS, m);
  const nodeIdOffsets = copyU32(SEC_NODE_ID_OFFSETS, n + 1);
  const nodeIdUtf8 = copyU8(SEC_NODE_ID_UTF8);
  const linkIdOffsets = copyU32(SEC_LINK_ID_OFFSETS, m + 1);
  const linkIdUtf8 = copyU8(SEC_LINK_ID_UTF8);

  // Compute local-origin Mercator Float32 coordinates to eliminate Float32 jitter at high zoom.
  let sumX = 0;
  let sumY = 0;
  const mercX = new Float64Array(n);
  const mercY = new Float64Array(n);
  for (let i = 0; i < n; i++) {
    const [mx, my] = lonLatToMercator(nodeMapXY[i * 2], nodeMapXY[i * 2 + 1]);
    mercX[i] = mx;
    mercY[i] = my;
    sumX += mx;
    sumY += my;
  }
  const originX = n > 0 ? sumX / n : 0.5;
  const originY = n > 0 ? sumY / n : 0.5;
  const nodeMercatorLocalXY = new Float32Array(n * 2);
  for (let i = 0; i < n; i++) {
    nodeMercatorLocalXY[i * 2] = mercX[i] - originX;
    nodeMercatorLocalXY[i * 2 + 1] = mercY[i] - originY;
  }

  // Optional polyline vertex sections (16 & 17)
  let linkVertexOffsets: Uint32Array | undefined;
  let linkVertexMapXY: Float64Array | undefined;
  let linkVertexMercatorLocalXY: Float32Array | undefined;
  const hasVertOff = sections.has(SEC_LINK_VERTEX_OFFSETS);
  const hasVertXY = sections.has(SEC_LINK_VERTEX_XY);
  if (hasVertOff !== hasVertXY) {
    throw new Error("HWG1 polyline sections 16 and 17 must appear together");
  }
  if (hasVertOff && hasVertXY) {
    linkVertexOffsets = copyU32(SEC_LINK_VERTEX_OFFSETS, m + 1);
    let prev = 0;
    for (let i = 0; i <= m; i++) {
      const cur = linkVertexOffsets[i];
      if (i === 0 && cur !== 0) {
        throw new Error("HWG1 SEC_LINK_VERTEX_OFFSETS[0] must be 0");
      }
      if (cur < prev) {
        throw new Error("HWG1 SEC_LINK_VERTEX_OFFSETS must be monotonic");
      }
      prev = cur;
    }
    const totalVertices = linkVertexOffsets[m];
    linkVertexMapXY = copyF64(SEC_LINK_VERTEX_XY, totalVertices * 2);
    linkVertexMercatorLocalXY = new Float32Array(totalVertices * 2);
    for (let vi = 0; vi < totalVertices; vi++) {
      const [vmx, vmy] = lonLatToMercator(linkVertexMapXY[vi * 2], linkVertexMapXY[vi * 2 + 1]);
      linkVertexMercatorLocalXY[vi * 2] = vmx - originX;
      linkVertexMercatorLocalXY[vi * 2 + 1] = vmy - originY;
    }
  }

  return {
    meta,
    nodeRawXY,
    nodeMapXY,
    nodeMercatorLocalXY,
    mercatorOrigin: [originX, originY],
    nodeKind,
    nodeValidity,
    nodeElevation,
    linkFrom,
    linkTo,
    linkKind,
    linkDiameterMm,
    linkLengthM,
    linkFlags,
    nodeIdOffsets,
    nodeIdUtf8,
    linkIdOffsets,
    linkIdUtf8,
    linkVertexOffsets,
    linkVertexMapXY,
    linkVertexMercatorLocalXY,
  };
}

export function nodeHasRawCoord(geom: DecodedGeometryPayload, index: number): boolean {
  return (geom.nodeValidity[index >> 3] & (1 << (index & 7))) !== 0;
}
