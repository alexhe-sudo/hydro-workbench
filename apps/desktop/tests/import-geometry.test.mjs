// Phase 0D2 Binary Polyline HWG1 (sections 16 & 17) decode, backward compatibility,
// and polyline picking / box-selection regression tests (`0D2-P0-23`).
// Run: node apps/desktop/tests/import-geometry.test.mjs

import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(fileURLToPath(new URL("../../..", import.meta.url)));
const desktopDir = path.join(root, "apps", "desktop");
const lib = createRequire(path.join(desktopDir, "package.json"));
const ts = lib("typescript");

function loadTsModule(relPath, mocks = {}) {
  const full = path.join(desktopDir, "src", relPath);
  const src = readFileSync(full, "utf8");
  const transpiled = ts
    .transpileModule(src, {
      compilerOptions: {
        module: ts.ModuleKind.CommonJS,
        target: ts.ScriptTarget.ES2022,
        esModuleInterop: true,
      },
    })
    .outputText;
  const exportsObj = {};
  const moduleObj = { exports: exportsObj };
  const customRequire = (id) => {
    if (id in mocks) return mocks[id];
    throw new Error(`Unexpected require(${id}) in ${relPath}`);
  };
  new Function("require", "module", "exports", transpiled)(
    customRequire,
    moduleObj,
    exportsObj
  );
  return moduleObj.exports;
}

const geomMod = loadTsModule("rendering/geometryBuffers.ts");
const pickMod = loadTsModule("rendering/picking.ts", {
  "./geometryBuffers": geomMod,
});

function buildHwg1WithOptionalPolylines(includePolylines) {
  // 2 nodes: J0 at (0, 0), J1 at (10, 0).
  // 1 link P0 from J0 -> J1 with L-shaped intermediate vertex at (5, 8) when polylines enabled.
  const meta = {
    project_id: "p-draft",
    scenario_id: "import-draft:sess-1:r1",
    scenario_name: "Draft",
    doc_hash: "blake3:draft",
    geometry_hash: includePolylines ? "blake3:poly1" : "blake3:straight1",
    geometry_schema_version: 1,
    coordinate_algorithm_version: 1,
    engine: "epanet",
    unit_system: "Si",
    flow_unit: "Lps",
    headloss_or_routing: "HW",
    coord_mode: "normalized_planar",
    coord_note: "test",
    bounds: [[-1, -1], [12, 10]],
    node_count: 2,
    link_count: 1,
  };
  const enc = new TextEncoder();
  const align8 = (n) => (n + 7) & ~7;
  const metaBytes = enc.encode(JSON.stringify(meta));

  const nodeRaw = new Float64Array([0, 0, 100, 0]);
  const nodeMap = new Float64Array([0, 0, 10, 0]);
  const nodeKind = new Uint8Array([0, 0]);
  const nodeVal = new Uint8Array([0b11]);
  const nodeElev = new Float32Array([10, 9]);
  const linkFrom = new Uint32Array([0]);
  const linkTo = new Uint32Array([1]);
  const linkKind = new Uint8Array([0]);
  const linkDiam = new Float32Array([300]);
  const linkLen = new Float32Array([120]);
  const linkFlags = new Uint8Array([4]);
  const nodeIdUtf8 = enc.encode("J0J1");
  const nodeIdOffsets = new Uint32Array([0, 2, 4]);
  const linkIdUtf8 = enc.encode("P0");
  const linkIdOffsets = new Uint32Array([0, 2]);

  const secEntries = [
    { id: 1, elem: 16, bytes: new Uint8Array(nodeRaw.buffer) },
    { id: 2, elem: 16, bytes: new Uint8Array(nodeMap.buffer) },
    { id: 3, elem: 1, bytes: nodeKind },
    { id: 4, elem: 1, bytes: nodeVal },
    { id: 5, elem: 4, bytes: new Uint8Array(nodeElev.buffer) },
    { id: 6, elem: 4, bytes: new Uint8Array(linkFrom.buffer) },
    { id: 7, elem: 4, bytes: new Uint8Array(linkTo.buffer) },
    { id: 8, elem: 1, bytes: linkKind },
    { id: 9, elem: 4, bytes: new Uint8Array(linkDiam.buffer) },
    { id: 10, elem: 4, bytes: new Uint8Array(linkLen.buffer) },
    { id: 11, elem: 1, bytes: linkFlags },
    { id: 12, elem: 4, bytes: new Uint8Array(nodeIdOffsets.buffer) },
    { id: 13, elem: 1, bytes: nodeIdUtf8 },
    { id: 14, elem: 4, bytes: new Uint8Array(linkIdOffsets.buffer) },
    { id: 15, elem: 1, bytes: linkIdUtf8 },
  ];

  if (includePolylines) {
    const vertOff = new Uint32Array([0, 1]);
    const vertXY = new Float64Array([5, 8]);
    secEntries.push({ id: 16, elem: 4, bytes: new Uint8Array(vertOff.buffer) });
    secEntries.push({ id: 17, elem: 16, bytes: new Uint8Array(vertXY.buffer) });
  }

  const dirStart = 24 + align8(4 + metaBytes.byteLength);
  const headerLen = align8(dirStart + secEntries.length * 24);
  let payloadCursor = 0;
  const placed = secEntries.map((s) => {
    const off = payloadCursor;
    payloadCursor += align8(s.bytes.byteLength);
    return { ...s, off };
  });
  const totalLen = headerLen + payloadCursor;
  const buf = new ArrayBuffer(totalLen);
  const dv = new DataView(buf);
  const u8 = new Uint8Array(buf);
  dv.setUint32(0, geomMod.HWG1_MAGIC, true);
  dv.setUint16(4, 1, true);
  dv.setUint16(6, 0, true);
  dv.setUint32(8, headerLen, true);
  dv.setUint32(12, placed.length, true);
  dv.setUint32(16, payloadCursor >>> 0, true);
  dv.setUint32(20, Math.floor(payloadCursor / 4294967296), true);
  dv.setUint32(24, metaBytes.byteLength, true);
  u8.set(metaBytes, 28);

  placed.forEach((s, idx) => {
    const base = dirStart + idx * 24;
    dv.setUint32(base, s.id, true);
    dv.setUint32(base + 4, s.elem, true);
    dv.setUint32(base + 8, s.off >>> 0, true);
    dv.setUint32(base + 12, Math.floor(s.off / 4294967296), true);
    dv.setUint32(base + 16, s.bytes.byteLength >>> 0, true);
    dv.setUint32(base + 20, Math.floor(s.bytes.byteLength / 4294967296), true);
    u8.set(s.bytes, headerLen + s.off);
  });

  return buf;
}

const projector = {
  project: ([lon, lat]) => ({ x: lon * 10, y: lat * 10 }),
  unproject: ([x, y]) => ({ lng: x / 10, lat: y / 10 }),
};

// 1. Legacy 15-section HWG1 remains 100% compatible
{
  const legacy = geomMod.decodeGeometryBinaryV1(buildHwg1WithOptionalPolylines(false));
  assert.equal(legacy.linkVertexOffsets, undefined);
  assert.equal(legacy.linkVertexMapXY, undefined);
  assert.deepEqual(geomMod.getLinkMapPolyline(legacy, 0), [[0, 0], [10, 0]]);
}

// 2. Polyline 17-section HWG1 decodes intermediate vertices & maps bend clicks back to link index 0
{
  const poly = geomMod.decodeGeometryBinaryV1(buildHwg1WithOptionalPolylines(true));
  assert.equal(poly.linkVertexOffsets.length, 2);
  assert.equal(poly.linkVertexMapXY.length, 2);
  assert.deepEqual(geomMod.getLinkMapPolyline(poly, 0), [[0, 0], [5, 8], [10, 0]]);

  const index = new pickMod.SpatialPickIndex(poly, 16);
  // Click directly on the bent vertex (5, 8) -> screen (50, 80), far from chord (y=0)
  const hitBend = index.pickPoint(50, 80, projector, 5, 5);
  assert.ok(hitBend, "clicking polyline bend must hit link");
  assert.equal(hitBend.kind, "link");
  assert.equal(hitBend.index, 0, "polyline hit must return original engineering link index");

  // Click on straight chord midpoint (5, 0) -> screen (50, 0) must NOT falsely hit bent link
  const missChord = index.pickPoint(50, 0, projector, 5, 5);
  assert.equal(missChord, null, "chord midpoint must not falsely hit bent polyline");

  // Marquee box around bend (40..60, 70..90) must select original link 0
  const box = index.pickBox(40, 70, 60, 90, projector);
  assert.deepEqual(box.linkIndices, [0]);
}

// 3. Independently normalized baselines must be registered in engineering space.
{
  const { engineeringFrame } = loadTsModule("rendering/draftAlignment.ts", { "./geometryBuffers": geomMod });
  const g = geomMod.decodeGeometryBinaryV1(buildHwg1WithOptionalPolylines(true));
  assert.deepEqual(engineeringFrame(g), {x: 0, y: 0, scale: 10});
  g.nodeMapXY.set([-0.1, 0.05, 0.1, 0.05]);
  assert.deepEqual(engineeringFrame(g), {x: 50, y: -25, scale: 500});
  g.nodeMapXY[3] += 0.01;
  assert.equal(engineeringFrame(g), null);
  g.nodeValidity[0] = 1;
  assert.equal(engineeringFrame(g), null);
}

console.log("PASS: import-geometry.test.mjs (3/3 suites)");
