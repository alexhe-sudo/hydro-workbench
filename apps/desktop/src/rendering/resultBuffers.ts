import type { ResultSliceBinaryMeta } from "../types/hydro";

export const HWR1_MAGIC = 0x31525748; // "HWR1" little-endian
export const RESULT_SLICE_SCHEMA_VERSION = 1;

export const SEC_SLICE_TIME_SECONDS = 1;
export const SEC_SLICE_VALIDITY = 2;
export const SEC_SLICE_VALUES_F32 = 3;

export interface DecodedSlicePayload {
  meta: ResultSliceBinaryMeta;
  timeSeconds: Int32Array;
  validityBitmap: Uint8Array;
  values: Float32Array;
}

const textDecoder = new TextDecoder("utf-8");

function align8(n: number): number {
  return (n + 7) & ~7;
}

export function decodeSliceBinaryV1(buffer: ArrayBuffer): DecodedSlicePayload {
  if (buffer.byteLength < 28) {
    throw new Error("HWR1 buffer too short");
  }
  const view = new DataView(buffer);
  const magic = view.getUint32(0, true);
  if (magic !== HWR1_MAGIC) {
    throw new Error(`Invalid HWR1 magic: 0x${magic.toString(16)}`);
  }
  const schemaVersion = view.getUint16(4, true);
  if (schemaVersion !== RESULT_SLICE_SCHEMA_VERSION) {
    throw new Error(`Unsupported HWR1 schema_version: ${schemaVersion}`);
  }
  const headerLen = view.getUint32(8, true);
  const sectionCount = view.getUint32(12, true);
  const payloadLenLow = view.getUint32(16, true);
  const payloadLenHigh = view.getUint32(20, true);
  const payloadLen = payloadLenHigh * 4294967296 + payloadLenLow;
  if (headerLen < 28 || headerLen % 8 !== 0 || headerLen + payloadLen !== buffer.byteLength) {
    throw new Error("HWR1 header_len / payload_len mismatch");
  }
  const metaLen = view.getUint32(24, true);
  if (28 + metaLen > headerLen) {
    throw new Error("HWR1 meta overflows header_len");
  }
  const meta = JSON.parse(
    textDecoder.decode(new Uint8Array(buffer, 28, metaLen))
  ) as ResultSliceBinaryMeta;

  const dirStart = 24 + align8(4 + metaLen);
  if (dirStart + sectionCount * 24 > headerLen) {
    throw new Error("HWR1 section directory overflows header_len");
  }

  const sections = new Map<number, { offset: number; byteLen: number }>();
  for (let i = 0; i < sectionCount; i++) {
    const base = dirStart + i * 24;
    const id = view.getUint32(base, true);
    const elemSize = view.getUint32(base + 4, true);
    const offLo = view.getUint32(base + 8, true);
    const offHi = view.getUint32(base + 12, true);
    const lenLo = view.getUint32(base + 16, true);
    const lenHi = view.getUint32(base + 20, true);
    const offset = offHi * 4294967296 + offLo;
    const byteLen = lenHi * 4294967296 + lenLo;
    if (elemSize === 0 || offset % 8 !== 0 || offset + byteLen > payloadLen) {
      throw new Error(`Invalid HWR1 section ${id}`);
    }
    sections.set(id, { offset: headerLen + offset, byteLen });
  }

  const timeSec = sections.get(SEC_SLICE_TIME_SECONDS);
  const validSec = sections.get(SEC_SLICE_VALIDITY);
  const valSec = sections.get(SEC_SLICE_VALUES_F32);
  if (!timeSec || !validSec || !valSec) {
    throw new Error("Missing HWR1 required section");
  }
  const frames = meta.frame_count;
  const cells = frames * meta.element_count;
  if (
    timeSec.byteLen !== frames * 4 ||
    validSec.byteLen !== Math.ceil(cells / 8) ||
    valSec.byteLen !== cells * 4
  ) {
    throw new Error("HWR1 section byte count mismatch");
  }

  const timeSeconds = new Int32Array(frames);
  for (let i = 0; i < frames; i++) {
    timeSeconds[i] = view.getInt32(timeSec.offset + i * 4, true);
  }
  const validityBitmap = new Uint8Array(
    buffer.slice(validSec.offset, validSec.offset + validSec.byteLen)
  );
  const values = new Float32Array(cells);
  for (let i = 0; i < cells; i++) {
    values[i] = view.getFloat32(valSec.offset + i * 4, true);
  }

  return { meta, timeSeconds, validityBitmap, values };
}

export interface ExpectedSliceIdentity {
  scenarioId: string;
  runId: string;
  geometryHash: string;
  metric: string;
  elementKind: "node" | "link";
  frameStart: number;
  frameCount: number;
  elementCount: number;
}

export function validateSliceIdentity(
  slice: DecodedSlicePayload,
  expected: ExpectedSliceIdentity
): void {
  const m = slice.meta;
  if (m.scenario_id !== expected.scenarioId) {
    throw new Error(`HWR1 scenario_id mismatch: expected ${expected.scenarioId}, got ${m.scenario_id}`);
  }
  if (m.run_id !== expected.runId) {
    throw new Error(`HWR1 run_id mismatch: expected ${expected.runId}, got ${m.run_id}`);
  }
  if (m.geometry_hash !== expected.geometryHash) {
    throw new Error(`HWR1 geometry_hash mismatch: expected ${expected.geometryHash}, got ${m.geometry_hash}`);
  }
  if (m.metric !== expected.metric) {
    throw new Error(`HWR1 metric mismatch: expected ${expected.metric}, got ${m.metric}`);
  }
  if (m.element_kind !== expected.elementKind) {
    throw new Error(`HWR1 element_kind mismatch: expected ${expected.elementKind}, got ${m.element_kind}`);
  }
  if (m.frame_start !== expected.frameStart || m.frame_count !== expected.frameCount) {
    throw new Error(
      `HWR1 frame range mismatch: expected [${expected.frameStart},+${expected.frameCount}), got [${m.frame_start},+${m.frame_count})`
    );
  }
  if (m.element_start !== 0 || m.element_count !== expected.elementCount) {
    throw new Error(
      `HWR1 element range mismatch: expected [0,+${expected.elementCount}), got [${m.element_start},+${m.element_count})`
    );
  }
}

/**
 * Extracts a single frame from a decoded slice into pre-allocated target arrays
 * with zero heap allocation per frame.
 */
export function extractFrameIntoBuffers(
  slice: DecodedSlicePayload,
  globalFrameIndex: number,
  outValues: Float32Array,
  outValid: Uint8Array
): boolean {
  const localFrame = globalFrameIndex - slice.meta.frame_start;
  if (localFrame < 0 || localFrame >= slice.meta.frame_count) {
    return false;
  }
  const elemCount = slice.meta.element_count;
  const baseCell = localFrame * elemCount;
  const count = Math.min(elemCount, outValues.length, outValid.length);
  for (let i = 0; i < count; i++) {
    const cell = baseCell + i;
    const valid = (slice.validityBitmap[cell >> 3] & (1 << (cell & 7))) !== 0;
    if (valid) {
      const v = slice.values[cell];
      if (Number.isFinite(v)) {
        outValues[i] = v;
        outValid[i] = 1;
        continue;
      }
    }
    outValues[i] = Number.NaN;
    outValid[i] = 0;
  }
  return true;
}

/**
 * Bounded browser-side decoded slice cache (default 48 MiB) so long playback
 * never grows browser RAM linearly.
 */
export class BoundedSliceCache {
  private readonly budgetBytes: number;
  private usedBytes = 0;
  private readonly entries = new Map<string, { slice: DecodedSlicePayload; bytes: number; lastUsed: number }>();
  private tick = 0;

  constructor(budgetBytes = 48 * 1024 * 1024) {
    this.budgetBytes = Math.max(4 * 1024 * 1024, budgetBytes);
  }

  get(key: string): DecodedSlicePayload | undefined {
    const hit = this.entries.get(key);
    if (!hit) return undefined;
    hit.lastUsed = ++this.tick;
    return hit.slice;
  }

  set(key: string, slice: DecodedSlicePayload): void {
    const bytes = slice.values.byteLength + slice.validityBitmap.byteLength + slice.timeSeconds.byteLength + 256;
    if (bytes > this.budgetBytes) return;
    const prev = this.entries.get(key);
    if (prev) {
      this.usedBytes -= prev.bytes;
      this.entries.delete(key);
    }
    while (this.usedBytes + bytes > this.budgetBytes && this.entries.size > 0) {
      let oldestKey: string | null = null;
      let oldestTick = Infinity;
      for (const [k, v] of this.entries) {
        if (v.lastUsed < oldestTick) {
          oldestTick = v.lastUsed;
          oldestKey = k;
        }
      }
      if (!oldestKey) break;
      const removed = this.entries.get(oldestKey)!;
      this.usedBytes -= removed.bytes;
      this.entries.delete(oldestKey);
    }
    this.usedBytes += bytes;
    this.entries.set(key, { slice, bytes, lastUsed: ++this.tick });
  }

  clear(): void {
    this.entries.clear();
    this.usedBytes = 0;
  }

  get bytesUsed(): number {
    return this.usedBytes;
  }
}
