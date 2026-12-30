// Formal desktop state, binary V1 decoder, spatial picking & generation-gating regression tests.
// Run: node apps/desktop/tests/workbench-state.test.mjs
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(fileURLToPath(new URL("../../..", import.meta.url)));
const desktopDir = path.join(root, "apps", "desktop");
const lib = createRequire(path.join(desktopDir, "package.json"));
const ts = lib("typescript");
const vue = lib("vue");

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
    .outputText.replaceAll("import.meta.url", JSON.stringify("file:///test/module.ts"));
  const exportsObj = {};
  const moduleObj = { exports: exportsObj };
  const customRequire = (id) => {
    if (id === "vue") return vue;
    if (id in mocks) return mocks[id];
    throw new Error(`Unexpected require(${id}) in ${relPath}`);
  };
  new Function("require", "module", "exports", "window", "performance", transpiled)(
    customRequire,
    moduleObj,
    exportsObj,
    { setTimeout: () => 0, innerWidth: 1280, innerHeight: 800, devicePixelRatio: 1 },
    performance
  );
  return moduleObj.exports;
}

const geomMod = loadTsModule("rendering/geometryBuffers.ts");
const resMod = loadTsModule("rendering/resultBuffers.ts");
const pickMod = loadTsModule("rendering/picking.ts");
const perfMod = loadTsModule("rendering/performanceProbe.ts");

function makeSyntheticHwg1(
  nodeCount,
  linkCount,
  scenarioId = "s1",
  hashSuffix = "h1",
  projectId = "p1"
) {
  const meta = {
    project_id: projectId,
    scenario_id: scenarioId,
    scenario_name: "Test",
    doc_hash: "d1",
    geometry_hash: `blake3:${hashSuffix}`,
    geometry_schema_version: 1,
    coordinate_algorithm_version: 1,
    engine: "epanet",
    unit_system: "Si",
    flow_unit: "Lps",
    headloss_or_routing: "HW",
    coord_mode: "normalized_planar",
    coord_note: "test",
    bounds: [[-0.1, -0.1], [0.1, 0.1]],
    node_count: nodeCount,
    link_count: linkCount,
  };
  const enc = new TextEncoder();
  const metaBytes = enc.encode(JSON.stringify(meta));
  const align8 = (n) => (n + 7) & ~7;

  const nodeRaw = new ArrayBuffer(nodeCount * 16);
  const rawDv = new DataView(nodeRaw);
  const nodeMap = new ArrayBuffer(nodeCount * 16);
  const mapDv = new DataView(nodeMap);
  const nodeKind = new Uint8Array(nodeCount);
  const nodeVal = new Uint8Array(Math.ceil(nodeCount / 8));
  const nodeElev = new Float32Array(nodeCount);
  const nodeIdOffsets = new Uint32Array(nodeCount + 1);
  const nodeIdChunks = [];
  let nodeStrLen = 0;
  for (let i = 0; i < nodeCount; i++) {
    rawDv.setFloat64(i * 16, i * 100, true);
    rawDv.setFloat64(i * 16 + 8, 50, true);
    mapDv.setFloat64(i * 16, -0.05 + i * 0.01, true);
    mapDv.setFloat64(i * 16 + 8, 0.01, true);
    nodeVal[i >> 3] |= 1 << (i & 7);
    nodeElev[i] = 10 + i;
    const b = enc.encode(`J${i}`);
    nodeIdChunks.push(b);
    nodeStrLen += b.length;
    nodeIdOffsets[i + 1] = nodeStrLen;
  }
  const nodeIdUtf8 = new Uint8Array(nodeStrLen);
  let pos = 0;
  for (const c of nodeIdChunks) { nodeIdUtf8.set(c, pos); pos += c.length; }

  const linkFrom = new Uint32Array(linkCount);
  const linkTo = new Uint32Array(linkCount);
  const linkKind = new Uint8Array(linkCount);
  const linkDia = new Float32Array(linkCount);
  const linkLen = new Float32Array(linkCount);
  const linkFlags = new Uint8Array(linkCount);
  const linkIdOffsets = new Uint32Array(linkCount + 1);
  const linkIdChunks = [];
  let linkStrLen = 0;
  for (let i = 0; i < linkCount; i++) {
    linkFrom[i] = i;
    linkTo[i] = (i + 1) % nodeCount;
    linkDia[i] = 200;
    linkLen[i] = 100;
    const b = enc.encode(`P${i}`);
    linkIdChunks.push(b);
    linkStrLen += b.length;
    linkIdOffsets[i + 1] = linkStrLen;
  }
  const linkIdUtf8 = new Uint8Array(linkStrLen);
  pos = 0;
  for (const c of linkIdChunks) { linkIdUtf8.set(c, pos); pos += c.length; }

  const secs = [
    [1, 8, new Uint8Array(nodeRaw)],
    [2, 8, new Uint8Array(nodeMap)],
    [3, 1, nodeKind],
    [4, 1, nodeVal],
    [5, 4, new Uint8Array(nodeElev.buffer)],
    [6, 4, new Uint8Array(linkFrom.buffer)],
    [7, 4, new Uint8Array(linkTo.buffer)],
    [8, 1, linkKind],
    [9, 4, new Uint8Array(linkDia.buffer)],
    [10, 4, new Uint8Array(linkLen.buffer)],
    [11, 1, linkFlags],
    [12, 4, new Uint8Array(nodeIdOffsets.buffer)],
    [13, 1, nodeIdUtf8],
    [14, 4, new Uint8Array(linkIdOffsets.buffer)],
    [15, 1, linkIdUtf8],
  ];

  let payloadLen = 0;
  const desc = [];
  for (const [id, es, data] of secs) {
    desc.push({ id, es, off: payloadLen, len: data.byteLength, data });
    payloadLen = align8(payloadLen + data.byteLength);
  }
  const metaBlock = align8(4 + metaBytes.byteLength);
  const headerLen = align8(24 + metaBlock + desc.length * 24);
  const out = new ArrayBuffer(headerLen + payloadLen);
  const dv = new DataView(out);
  const u8 = new Uint8Array(out);
  dv.setUint32(0, 0x31475748, true); // HWG1
  dv.setUint16(4, 1, true);
  dv.setUint16(6, 0, true);
  dv.setUint32(8, headerLen, true);
  dv.setUint32(12, desc.length, true);
  dv.setUint32(16, payloadLen, true);
  dv.setUint32(20, 0, true);
  dv.setUint32(24, metaBytes.byteLength, true);
  u8.set(metaBytes, 28);
  let dir = 24 + metaBlock;
  for (const d of desc) {
    dv.setUint32(dir, d.id, true);
    dv.setUint32(dir + 4, d.es, true);
    dv.setUint32(dir + 8, d.off, true);
    dv.setUint32(dir + 12, 0, true);
    dv.setUint32(dir + 16, d.len, true);
    dv.setUint32(dir + 20, 0, true);
    u8.set(d.data, headerLen + d.off);
    dir += 24;
  }
  return out;
}

function makeSyntheticHwr1(runId, metric, frameStart, frameCount, elemCount, baseVal) {
  const meta = {
    scenario_id: "s1",
    run_id: runId,
    metric,
    unit: "MPa",
    element_kind: "node",
    source: "ReportStepExtreme",
    geometry_hash: "blake3:h1",
    frame_start: frameStart,
    frame_count: frameCount,
    element_start: 0,
    element_count: elemCount,
    covered_count: elemCount - 1,
    applicable_count: elemCount - 1,
  };
  const enc = new TextEncoder();
  const metaBytes = enc.encode(JSON.stringify(meta));
  const align8 = (n) => (n + 7) & ~7;
  const times = new Int32Array(frameCount);
  for (let f = 0; f < frameCount; f++) times[f] = (frameStart + f) * 3600;
  const cells = frameCount * elemCount;
  const bitmap = new Uint8Array(Math.ceil(cells / 8));
  const values = new Float32Array(cells);
  for (let f = 0; f < frameCount; f++) {
    for (let e = 0; e < elemCount; e++) {
      const idx = f * elemCount + e;
      if (e === elemCount - 1) {
        values[idx] = Number.NaN;
      } else {
        bitmap[idx >> 3] |= 1 << (idx & 7);
        values[idx] = baseVal + f * 0.01 + e * 0.001;
      }
    }
  }
  const secs = [
    [1, 4, new Uint8Array(times.buffer)],
    [2, 1, bitmap],
    [3, 4, new Uint8Array(values.buffer)],
  ];
  let payloadLen = 0;
  const desc = [];
  for (const [id, es, data] of secs) {
    desc.push({ id, es, off: payloadLen, len: data.byteLength, data });
    payloadLen = align8(payloadLen + data.byteLength);
  }
  const metaBlock = align8(4 + metaBytes.byteLength);
  const headerLen = align8(24 + metaBlock + desc.length * 24);
  const out = new ArrayBuffer(headerLen + payloadLen);
  const dv = new DataView(out);
  const u8 = new Uint8Array(out);
  dv.setUint32(0, 0x31525748, true); // HWR1
  dv.setUint16(4, 1, true);
  dv.setUint32(8, headerLen, true);
  dv.setUint32(12, desc.length, true);
  dv.setUint32(16, payloadLen, true);
  dv.setUint32(24, metaBytes.byteLength, true);
  u8.set(metaBytes, 28);
  let dir = 24 + metaBlock;
  for (const d of desc) {
    dv.setUint32(dir, d.id, true);
    dv.setUint32(dir + 4, d.es, true);
    dv.setUint32(dir + 8, d.off, true);
    dv.setUint32(dir + 16, d.len, true);
    u8.set(d.data, headerLen + d.off);
    dir += 24;
  }
  return out;
}

// 1. Test HWG1 decode + SpatialPickIndex + HWR1 decode + BoundedSliceCache
const hwgBuf = makeSyntheticHwg1(5, 4);
const decodedGeom = geomMod.decodeGeometryBinaryV1(hwgBuf);
assert.equal(decodedGeom.meta.node_count, 5);
assert.equal(decodedGeom.meta.link_count, 4);
assert.equal(decodedGeom.nodeRawXY[2], 100);
const tables = geomMod.buildGeometryIndexTables(decodedGeom);
assert.deepEqual(tables.nodeIds, ["J0", "J1", "J2", "J3", "J4"]);
assert.equal(tables.linkIdToIndex.get("P2"), 2);

const pick = new pickMod.SpatialPickIndex(decodedGeom, 8);
const projector = {
  project: ([lon, lat]) => ({ x: (lon + 0.1) * 1000, y: (0.1 - lat) * 1000 }),
  unproject: ([x, y]) => ({ lng: x / 1000 - 0.1, lat: 0.1 - y / 1000 }),
};
const hit = pick.pickPoint(50, 90, projector); // J0 at (-0.05, 0.01) -> (50, 90)
assert.equal(hit?.kind, "node");
assert.equal(hit?.index, 0);
const box = pick.pickBox(45, 85, 75, 95, projector);
assert.ok(box.nodeIndices.includes(0) && box.nodeIndices.includes(1) && box.nodeIndices.includes(2));

const hwrBuf = makeSyntheticHwr1("r1", "pressure_mpa", 0, 4, 5, 0.25);
const slice = resMod.decodeSliceBinaryV1(hwrBuf);
const outV = new Float32Array(5);
const outOk = new Uint8Array(5);
assert.equal(resMod.extractFrameIntoBuffers(slice, 2, outV, outOk), true);
assert.equal(outOk[0], 1);
assert.ok(Math.abs(outV[0] - 0.27) < 1e-5);
assert.equal(outOk[4], 0, "missing element must stay invalid, never coerced to 0");
assert.ok(Number.isNaN(outV[4]));

const cache = new resMod.BoundedSliceCache(4 * 1024 * 1024);
cache.set("k1", slice);
assert.ok(cache.get("k1"));
assert.ok(cache.bytesUsed > 0 && cache.bytesUsed <= 4 * 1024 * 1024);

// 2. Test workbench store: 0C13 governance stale checks + 0D1 binary generation gating
const api = {};
const store = loadTsModule("stores/workbench.ts", {
  "../api/tauri": { hydroApi: api, isTauriRuntime: () => true },
  "../rendering/geometryBuffers": geomMod,
  "../rendering/resultBuffers": resMod,
  "../rendering/performanceProbe": perfMod,
});

(async () => {
  const s = store.workbenchState;
  Object.assign(s, {
    activeProjectId: "A",
    activeScenarioId: "a",
    scenarioTree: [{ scenario: { scenario_id: "a" }, children: [], latest_run: { run_id: "rA" } }],
    constraintsState: { revision: 1 },
    pendingAiPatches: [{ handle: "old" }],
    projectMemory: { items: [{}] },
    networkMeta: { engine: "epanet" },
  });

  let resolveOpt;
  let resolveEv;
  api.optimizeScenario = () => new Promise((r) => (resolveOpt = r));
  api.resolveRunRuleEvidence = () => new Promise((r) => (resolveEv = r));
  const lateOpt = store.runDeterministicOptimization({
    candidateLinkIds: [],
    diameterSteps: [1],
    maxCandidates: 1,
  });
  const lateEv = store.loadRuleEvidence("rule");

  let resolveLateSlice;
  api.listScenarioTree = async () => [{ scenario: { scenario_id: "b" }, children: [] }];
  api.getNetworkMeta = async (sid) => ({
    project_id: "B",
    scenario_id: sid,
    scenario_name: "B-root",
    doc_hash: "db",
    geometry_hash: "blake3:h1",
    geometry_schema_version: 1,
    coordinate_algorithm_version: 1,
    engine: "epanet",
    unit_system: "Si",
    flow_unit: "Lps",
    headloss_or_routing: "HW",
    coord_mode: "normalized_planar",
    coord_note: "test",
    bounds: [[-0.1, -0.1], [0.1, 0.1]],
    node_count: 5,
    link_count: 4,
    has_results: true,
    latest_run_id: "rB",
    latest_run_has_chunks: true,
  });
  api.getNetworkGeometry = async () => makeSyntheticHwg1(5, 4, "b", "h1", "B");
  api.getResultMeta = async () => ({
    project_id: "B",
    scenario_id: "b",
    run_id: "rB",
    engine: "epanet",
    has_chunks: true,
    model_hash: "db",
    geometry_hash: "blake3:h1",
    output_plan: null,
    report_start_seconds: 0,
    report_step_seconds: 3600,
    frame_count: 4,
    time_seconds: [0, 3600, 7200, 10800],
    time_chunk_frames: 4,
    spatial_chunk_elements: 8192,
    node_count: 5,
    link_count: 4,
    metrics: [{ metric: "pressure_mpa", unit: "MPa", element_kind: "node", source: "ReportStepExtreme", element_count: 5, covered_count: 4, applicable_count: 4 }],
    summary: { node_primary: [0.2, 0.21, 0.22, 0.23, null], node_secondary: [0.3, 0.3, 0.3, 0.3, null], link_primary: [1, 1, 1, 1], link_secondary: [], extreme_node_id: "J0", extreme_link_id: "P0" },
  });
  api.getResultSeries = async () => ({
    scenario_id: "b",
    run_id: "rB",
    metric: "pressure_mpa",
    unit: "MPa",
    element_id: "J0",
    element_kind: "node",
    source: "ReportStepExtreme",
    points: [{ time_seconds: 0, value: 0.25 }],
  });
  api.getResultSlice = (_sid, _rid, _m, start) => {
    if (start === 0) return new Promise((r) => (resolveLateSlice = r));
    return Promise.resolve(makeSyntheticHwr1("rB", "pressure_mpa", start, 4, 5, 0.5));
  };
  api.getScenarioCost = async () => ({});
  api.getProjectConstraints = async () => { throw Error("offline"); };
  api.listPendingAiPatches = async () => ({});
  api.listProjectMemory = async () => ({});

  await store.selectProject("B");
  assert.equal(s.activeScenarioId, "b");
  assert.equal(s.pendingAiPatches.length, 0);
  assert.equal(s.constraintsState, null);
  assert.equal(s.projectMemory, null);
  assert.equal(s.networkView, null, "binary path must not populate full JSON networkView");
  assert.equal(store.activeGeometry.value?.meta.node_count, 5);

  // Stale governance & optimization responses dropped
  resolveOpt({ project_id: "A", base_scenario_id: "a", evaluated: [], pareto_front: [], rejected: [] });
  resolveEv({ run_id: "rA" });
  await Promise.all([lateOpt, lateEv]);
  assert.equal(s.activeRuleEvidence, null);
  assert.equal(s.optimizationResult, null);

  // Generation gating on out-of-order binary slice response:
  store.setPlaybackMode("report_playback");
  const staleSlicePromise = store.seekPlaybackFrame(1);
  // Switch back to internal_peak (bumps generation!) BEFORE the in-flight slice resolves
  store.setPlaybackMode("internal_peak");
  resolveLateSlice(makeSyntheticHwr1("rB", "pressure_mpa", 0, 4, 5, 0.99));
  await staleSlicePromise;
  assert.equal(
    store.activeMetricBuffers.value?.mode,
    "internal_peak",
    "late out-of-order binary slice must be discarded after generation bump"
  );

  // Constraint revision bump clears stale optimizationResult
  s.optimizationResult = { project_id: "B", base_scenario_id: "b", constraint_revision: 1 };
  api.getProjectConstraints = async () => ({ revision: 2 });
  await store.loadProjectGovernanceState("B");
  assert.equal(s.optimizationResult, null);

  // 3. P0-C: SWMM diameter mode NEVER fetches fill_ratio and always uses static HWG1 diameters
  const swmmGeomBuf = makeSyntheticHwg1(3, 2, "swmm-s1", "swmm1", "p-swmm");
  const swmmGeom = geomMod.decodeGeometryBinaryV1(swmmGeomBuf);
  swmmGeom.meta.engine = "swmm";
  swmmGeom.linkDiameterMm.set([600, Number.NaN]);
  store.activeGeometry.value = swmmGeom;
  store.activeGeometryIndex.value = geomMod.buildGeometryIndexTables(swmmGeom);
  Object.assign(s, {
    activeProjectId: "p-swmm",
    activeScenarioId: "swmm-s1",
    networkMeta: swmmGeom.meta,
    colorMode: "diameter",
    resultMeta: {
      project_id: "p-swmm",
      scenario_id: "swmm-s1",
      run_id: "swmm-r1",
      engine: "swmm",
      has_chunks: true,
      model_hash: "d1",
      geometry_hash: "blake3:swmm1",
      output_plan: null,
      report_start_seconds: 0,
      report_step_seconds: 300,
      frame_count: 32,
      time_seconds: Array.from({ length: 32 }, (_, i) => i * 300),
      time_chunk_frames: 16,
      spatial_chunk_elements: 8192,
      node_count: 3,
      link_count: 2,
      metrics: [],
      summary: {
        node_primary: [1.0, 2.0, 3.0],
        node_secondary: [0, 0, 0],
        link_primary: [0.68, 0.55],
        link_secondary: [1.2, 1.5],
        extreme_node_id: "J0",
        extreme_link_id: "P0",
      },
    },
  });
  store.setPlaybackMode("internal_peak");
  assert.equal(store.activeMetricBuffers.value?.linkValues[0], 600);
  assert.equal(store.activeMetricBuffers.value?.linkValid[0], 1);
  assert.equal(store.activeMetricBuffers.value?.linkValid[1], 0, "missing diameter must stay invalid");

  const swmmRequestedMetrics = [];
  const makeCustomHwr1 = (overrides) => {
    const meta = {
      scenario_id: "swmm-s1",
      run_id: "swmm-r1",
      metric: "flooding_m3s",
      unit: "m3/s",
      element_kind: "node",
      source: "ReportStepExtreme",
      geometry_hash: "blake3:swmm1",
      frame_start: 0,
      frame_count: 16,
      element_start: 0,
      element_count: 3,
      covered_count: 3,
      applicable_count: 3,
      ...overrides,
    };
    const enc = new TextEncoder();
    const metaBytes = enc.encode(JSON.stringify(meta));
    const align8 = (n) => (n + 7) & ~7;
    const times = new Int32Array(meta.frame_count);
    for (let f = 0; f < meta.frame_count; f++) times[f] = (meta.frame_start + f) * 300;
    const cells = meta.frame_count * meta.element_count;
    const bitmap = new Uint8Array(Math.ceil(cells / 8));
    bitmap.fill(0xff);
    const values = new Float32Array(cells).fill(0.42);
    const secs = [
      [1, 4, new Uint8Array(times.buffer)],
      [2, 1, bitmap],
      [3, 4, new Uint8Array(values.buffer)],
    ];
    let payloadLen = 0;
    const desc = [];
    for (const [id, es, data] of secs) {
      desc.push({ id, es, off: payloadLen, len: data.byteLength, data });
      payloadLen = align8(payloadLen + data.byteLength);
    }
    const metaBlock = align8(4 + metaBytes.byteLength);
    const headerLen = align8(24 + metaBlock + desc.length * 24);
    const out = new ArrayBuffer(headerLen + payloadLen);
    const dv = new DataView(out);
    const u8 = new Uint8Array(out);
    dv.setUint32(0, 0x31525748, true);
    dv.setUint16(4, 1, true);
    dv.setUint32(8, headerLen, true);
    dv.setUint32(12, desc.length, true);
    dv.setUint32(16, payloadLen, true);
    dv.setUint32(24, metaBytes.byteLength, true);
    u8.set(metaBytes, 28);
    let dir = 24 + metaBlock;
    for (const d of desc) {
      dv.setUint32(dir, d.id, true);
      dv.setUint32(dir + 4, d.es, true);
      dv.setUint32(dir + 8, d.off, true);
      dv.setUint32(dir + 16, d.len, true);
      u8.set(d.data, headerLen + d.off);
      dir += 24;
    }
    return out;
  };
  api.getResultSlice = async (_sid, _rid, metric, start, count) => {
    swmmRequestedMetrics.push(metric);
    return makeCustomHwr1({ metric, frame_start: start, frame_count: count });
  };
  store.playbackState.mode = "report_playback";
  await store.seekPlaybackFrame(0);
  assert.ok(
    !swmmRequestedMetrics.includes("fill_ratio"),
    `diameter mode must never fetch fill_ratio, got ${swmmRequestedMetrics}`
  );
  assert.equal(store.activeMetricBuffers.value?.linkValues[0], 600);
  assert.equal(store.activeMetricBuffers.value?.linkValid[0], 1);
  assert.equal(store.activeMetricBuffers.value?.linkValid[1], 0);

  // 4. P0-D: Wrong run_id slice rejected + pending frame does not relabel displayed frame + atomic failed switch
  api.getResultSlice = async (_sid, _rid, metric, start, count) =>
    makeCustomHwr1({ run_id: "WRONG-RUN", metric, frame_start: start, frame_count: count });
  s.resultMeta.run_id = "swmm-r2";
  await store.seekPlaybackFrame(16);
  assert.ok(store.playbackState.error, "wrong run_id HWR1 must raise explicit error");
  assert.equal(store.activeMetricBuffers.value?.nodeValid[0], 0, "wrong run_id must clear buffer");

  // Pending frame keeps displayedFrameIndex at previous committed frame until resolved
  s.resultMeta.run_id = "swmm-r3";
  let resolveFrame16;
  api.getResultSlice = (_sid, rid, metric, start, count) =>
    new Promise((resolve) => {
      resolveFrame16 = () =>
        resolve(makeCustomHwr1({ run_id: rid, metric, frame_start: start, frame_count: count }));
    });
  const pendingSeek = store.seekPlaybackFrame(0);
  assert.equal(store.playbackState.requestedFrameIndex, 0);
  assert.equal(store.playbackState.displayedFrameIndex, 16, "displayedFrameIndex must stay at last committed frame while loading");
  assert.equal(store.playbackState.frameIndex, 16, "frameIndex must match displayedFrameIndex while loading");
  resolveFrame16();
  await pendingSeek;
  assert.equal(store.playbackState.displayedFrameIndex, 0);
  assert.equal(store.playbackState.frameIndex, 0);

  // Atomic failed selectScenario: if getResultMeta fails for s2, ALL live state remains on swmm-s1
  store.setPlaybackMode("internal_peak");
  api.getNetworkMeta = async () => ({
    ...swmmGeom.meta,
    scenario_id: "swmm-s2",
    geometry_hash: "blake3:swmm2",
    latest_run_id: "swmm-r-s2",
  });
  api.getNetworkGeometry = async () => makeSyntheticHwg1(3, 2, "swmm-s2", "swmm2", "p-swmm");
  api.getScenarioCost = async () => ({});
  api.getResultMeta = async () => {
    throw new Error("result meta unavailable");
  };
  await store.selectScenario("swmm-s2");
  assert.equal(s.activeScenarioId, "swmm-s1", "failed switch must preserve activeScenarioId");
  assert.equal(s.networkMeta.scenario_id, "swmm-s1", "failed switch must preserve networkMeta");
  assert.equal(store.activeGeometry.value.meta.scenario_id, "swmm-s1", "failed switch must preserve activeGeometry");
  assert.equal(s.resultMeta.scenario_id, "swmm-s1", "failed switch must preserve resultMeta");

  // 5. P0-F: Rapid scrubbing across 100 distinct windows caps concurrent in-flight slice requests <= 4
  s.colorMode = "velocity";
  s.resultMeta.run_id = "swmm-r-scrub";
  s.resultMeta.frame_count = 1600;
  s.resultMeta.time_seconds = Array.from({ length: 1600 }, (_, i) => i * 300);
  store.playbackState.mode = "report_playback";
  const pendingScrub = [];
  let maxConcurrent = 0;
  let activeCount = 0;
  api.getResultSlice = (_sid, rid, metric, start, count) => {
    activeCount += 1;
    if (activeCount > maxConcurrent) maxConcurrent = activeCount;
    return new Promise((resolve) => {
      pendingScrub.push(() => {
        activeCount -= 1;
        resolve(
          makeCustomHwr1({
            run_id: rid,
            metric,
            element_kind: metric === "velocity_ms" ? "link" : "node",
            element_count: metric === "velocity_ms" ? 2 : 3,
            frame_start: start,
            frame_count: count,
          })
        );
      });
    });
  };
  const seekPromises = [];
  for (let i = 0; i < 100; i++) {
    seekPromises.push(store.seekPlaybackFrame(i * 16));
  }
  assert.ok(
    pendingScrub.length <= 4,
    `100 rapid seeks must cap in-flight slice requests <= 4, got ${pendingScrub.length}`
  );
  // Drain all queued waves until settled on final frame 99*16 = 1584
  for (let round = 0; round < 10 && pendingScrub.length > 0; round++) {
    const batch = pendingScrub.splice(0, pendingScrub.length);
    for (const fn of batch) fn();
    await new Promise((r) => setTimeout(r, 0));
  }
  await Promise.all(seekPromises);
  assert.ok(maxConcurrent <= 4, `max concurrent in-flight slices ${maxConcurrent} exceeded 4`);
  assert.equal(store.playbackState.displayedFrameIndex, 99 * 16, "rapid scrub must settle on final requested frame");

  // Two 6.6 MB prefetches fit, but a third slice must wait for capacity.
  const geomMeta = store.activeGeometry.value.meta;
  const originalCounts = [geomMeta.node_count, geomMeta.link_count];
  geomMeta.node_count = 100000;
  geomMeta.link_count = 99999;
  s.resultMeta.run_id = "swmm-budget";
  store.playbackState.displayedMode = "internal_peak";
  s.resultMeta.frame_count = 48;
  const held = [];
  const started = [];
  const counts = [];
  api.getResultSlice = async (_sid, rid, metric, start, count) => {
    started.push(start);
    counts.push(count);
    if (start === 16) await new Promise(resolve => held.push(resolve));
    const link = metric === "velocity_ms";
    return makeCustomHwr1({
      run_id: rid, metric, frame_start: start, frame_count: count,
      element_kind: link ? "link" : "node", element_count: link ? 99999 : 100000,
    });
  };
  store.playbackState.playing = false;
  await store.seekPlaybackFrame(0);
  assert.deepEqual(started, [0, 0], "paused seek should not prefetch either adjacent metric");
  store.playbackState.playing = true;
  await store.seekPlaybackFrame(0);
  assert.equal(held.length, 2);
  const jump = store.seekPlaybackFrame(32);
  await new Promise(resolve => setTimeout(resolve, 0));
  assert.equal(store.playbackState.displayedFrameIndex, 0);
  assert.deepEqual(started, [0, 0, 16, 16]);
  held.forEach(release => release());
  await jump;
  assert.equal(store.playbackState.error, null);
  assert.equal(store.playbackState.displayedFrameIndex, 32);
  assert.equal(store.activeMetricBuffers.value.linkValid[99998], 1);
  assert.equal(store.activeMetricBuffers.value.nodeValid[99999], 1);
  store.playbackState.playing = false;
  await store.seekPlaybackFrame(33);
  assert.equal(started.length, 6, "reuse the full chunk while paused");
  s.resultMeta.run_id = "swmm-random";
  await store.seekPlaybackFrame(45);
  assert.deepEqual(started.slice(-2), [45, 45]);
  assert.deepEqual(counts.slice(-2), [1, 1]);
  await store.seekPlaybackFrame(45);
  assert.equal(started.length, 8, "repeat should hit both single-frame slices");
  assert.equal(store.activeMetricBuffers.value.linkValid[99998], 1);
  store.playbackState.playing = true;
  s.resultMeta.run_id = "swmm-superseded";
  held.length = started.length = 0;
  await store.seekPlaybackFrame(0);
  assert.equal(held.length, 2);
  // Keep the superseded request on the full-chunk playback path to exercise contention.
  const stale = store.seekPlaybackFrame(32);
  store.playbackState.playing = false;
  const latest = store.seekPlaybackFrame(1);
  held.forEach(release => release());
  await Promise.all([stale, latest]);
  assert.deepEqual(started, [0, 0, 16, 16], "superseded seek must not spend IPC budget");
  assert.equal(store.playbackState.displayedFrameIndex, 1);
  assert.equal(store.playbackState.error, null);
  store.playbackState.playing = true;
  s.resultMeta.run_id = "swmm-pending";
  held.length = started.length = 0;
  await store.seekPlaybackFrame(0);
  store.playbackState.playing = false;
  const pendingChunk = store.seekPlaybackFrame(21);
  assert.deepEqual(started, [0, 0, 16, 16], "paused seek must share the pending chunk");
  held.forEach(release => release());
  await pendingChunk;
  assert.equal(store.playbackState.displayedFrameIndex, 21);
  assert.equal(store.playbackState.error, null);
  store.playbackState.playing = true;
  s.resultMeta.run_id = "swmm-wrap";
  s.resultMeta.frame_count = 35;
  started.length = 0;
  await store.seekPlaybackFrame(34);
  assert.deepEqual(started, [32, 32, 0, 0], "short last chunk must warm frame zero on loop");
  store.playbackState.playing = false;
  await new Promise(resolve => setTimeout(resolve, 0));
  let tick;
  const oldRaf = globalThis.requestAnimationFrame;
  globalThis.requestAnimationFrame = cb => { tick = cb; return 1; };
  try {
    store.setPlaybackSpeed(8);
    store.togglePlayback();
    tick(0);
    tick(100);
    assert.equal(store.playbackState.requestedFrameIndex, 0, "late paint must wrap by one frame, without skipping");
    await new Promise(resolve => setTimeout(resolve, 0));
    assert.equal(store.playbackState.displayedFrameIndex, 0);
    tick(117);
    assert.equal(store.playbackState.requestedFrameIndex, 0, "wait for MapLibre before overwriting buffers");
    perfMod.performanceProbe.recordRenderedFrame();
    tick(134);
    assert.equal(store.playbackState.requestedFrameIndex, 1);
    await new Promise(resolve => setTimeout(resolve, 0));
  } finally {
    if (store.playbackState.playing) store.togglePlayback();
    store.setPlaybackSpeed(1);
    if (oldRaf) globalThis.requestAnimationFrame = oldRaf;
    else delete globalThis.requestAnimationFrame;
  }
  [geomMeta.node_count, geomMeta.link_count] = originalCounts;

  // 6. P0-D1: Delayed listScenarioTree after runActiveScenario on P1 must NEVER overwrite P2's tree
  let resolveP1DelayedTree;
  Object.assign(s, {
    activeProjectId: "P1",
    activeScenarioId: "s-p1",
    scenarioTree: [{ scenario: { scenario_id: "s-p1" }, children: [] }],
    networkMeta: { ...swmmGeom.meta, project_id: "P1", scenario_id: "s-p1", engine: "epanet" },
  });
  api.runScenario = async () => ({
    run: { run_id: "run-p1" },
    cost: {},
    evaluation: { execution: { status: "Success" }, compliance: { status: "Pass" } },
  });
  api.listScenarioTree = (pid) => {
    if (pid === "P1") {
      return new Promise((resolve) => {
        resolveP1DelayedTree = () => resolve([{ scenario: { scenario_id: "s-p1-stale" }, children: [] }]);
      });
    }
    return Promise.resolve([{ scenario: { scenario_id: "s-p2" }, children: [] }]);
  };
  api.getNetworkMeta = async (sid) => ({
    ...swmmGeom.meta,
    project_id: "P2",
    scenario_id: sid,
    geometry_hash: "blake3:p2h",
    latest_run_id: null,
  });
  api.getNetworkGeometry = async (sid) => makeSyntheticHwg1(3, 2, sid, "p2h", "P2");
  api.getScenarioCost = async () => ({});
  api.getProjectConstraints = async () => ({ revision: 1 });
  api.listPendingAiPatches = async () => [];
  api.listProjectMemory = async () => ({ items: [] });

  const successRun = api.runScenario;
  let finishRun;
  api.runScenario = () => new Promise(resolve => { finishRun = resolve; });
  const pending = store.runActiveScenario();
  const sent = [];
  api.cancelScenarioRun = async token => {
    sent.push(token);
    return sent.length > 1;
  };
  const token = s.busy.pendingRun.token;
  await Promise.all([store.cancelCurrentRun(), store.cancelCurrentRun()]);
  assert.deepEqual(sent, [token]);
  assert.equal(s.busy.pendingRun.cancelling, false);
  await store.cancelCurrentRun();
  await store.cancelCurrentRun();
  assert.deepEqual(sent, [token, token]);
  assert.equal(s.busy.running, true);
  finishRun(await successRun());
  await new Promise(resolve => setTimeout(resolve, 0));
  assert.equal(s.busy.pendingRun, null);
  resolveP1DelayedTree();
  await pending;
  api.runScenario = successRun;

  const p1RunPromise = store.runActiveScenario();
  await new Promise((r) => setTimeout(r, 0));
  await store.selectProject("P2");
  assert.equal(s.activeProjectId, "P2");
  assert.equal(s.activeScenarioId, "s-p2");
  assert.equal(s.scenarioTree[0]?.scenario.scenario_id, "s-p2");
  resolveP1DelayedTree();
  await p1RunPromise;
  assert.equal(s.activeProjectId, "P2");
  assert.equal(s.scenarioTree[0]?.scenario.scenario_id, "s-p2", "delayed P1 tree must never pollute P2");

  // 7. P0-D2: Overlapping selectScenario decodes via mock Web Worker use unique requestIds,
  // never overwrite each other, and never leak busy.loading=true (both in-order and reverse-order).
  const workerMsgs = [];
  let activeMockWorker = null;
  class MockWorker {
    constructor() {
      this.onmessage = null;
      this.terminated = false;
      activeMockWorker = this;
    }
    postMessage(msg) {
      workerMsgs.push(msg);
    }
    terminate() {
      this.terminated = true;
    }
  }
  globalThis.Worker = MockWorker;
  try {
    api.getNetworkMeta = async (sid) => ({
      ...swmmGeom.meta,
      project_id: "P2",
      scenario_id: sid,
      geometry_hash: `blake3:h-${sid}`,
      latest_run_id: null,
    });
    api.getNetworkGeometry = async (sid) => makeSyntheticHwg1(3, 2, sid, `h-${sid}`, "P2");

    // 7a. In-order completion (b enters worker decode, THEN c enters worker decode -> 2 overlapping)
    const pB = store.selectScenario("b");
    await new Promise((r) => setTimeout(r, 0));
    const pC = store.selectScenario("c");
    await new Promise((r) => setTimeout(r, 0));
    assert.equal(workerMsgs.length, 2, "expected 2 overlapping worker geometry requests");
    assert.notEqual(
      workerMsgs[0].requestId,
      workerMsgs[1].requestId,
      "overlapping worker geometry decode requests must have distinct requestId"
    );
    for (const msg of workerMsgs.splice(0)) {
      const decoded = geomMod.decodeGeometryBinaryV1(msg.buffer);
      activeMockWorker.onmessage({
        data: { type: "geometry_ok", requestId: msg.requestId, generation: msg.generation, decodeMs: 1, payload: decoded },
      });
    }
    await Promise.all([pB, pC]);
    assert.equal(s.activeScenarioId, "c");
    assert.equal(s.busy.loading, false, "busy.loading must not leak after overlapping decodes");

    // 7b. Reverse-order completion (d enters worker decode, THEN e enters worker decode; e resolves before d)
    const pD = store.selectScenario("d");
    await new Promise((r) => setTimeout(r, 0));
    const pE = store.selectScenario("e");
    await new Promise((r) => setTimeout(r, 0));
    assert.equal(workerMsgs.length, 2);
    const [mD, mE] = workerMsgs.splice(0);
    for (const msg of [mE, mD]) {
      const decoded = geomMod.decodeGeometryBinaryV1(msg.buffer);
      activeMockWorker.onmessage({
        data: { type: "geometry_ok", requestId: msg.requestId, generation: msg.generation, decodeMs: 1, payload: decoded },
      });
    }
    await Promise.all([pD, pE]);
    assert.equal(s.activeScenarioId, "e");
    assert.equal(s.busy.loading, false);
  } finally {
    store.disposeDecoderWorker();
    delete globalThis.Worker;
  }

  // 8. P0-D3: Switching run clears old element series immediately; wrong-run series rejected;
  // switching internal_peak -> report_playback does NOT label internal_peak buffer as frame 0 while pending.
  const epGeom = geomMod.decodeGeometryBinaryV1(makeSyntheticHwg1(3, 2, "ep-s1", "ep1", "P2"));
  epGeom.meta.engine = "epanet";
  store.activeGeometry.value = epGeom;
  store.activeGeometryIndex.value = geomMod.buildGeometryIndexTables(epGeom);
  Object.assign(s, {
    activeProjectId: "P2",
    activeScenarioId: "ep-s1",
    networkMeta: epGeom.meta,
    colorMode: "pressure",
    activeElementSeries: {
      scenario_id: "ep-s1",
      run_id: "ra",
      metric: "pressure_mpa",
      unit: "MPa",
      element_id: "J0",
      element_kind: "node",
      source: "ReportStepExtreme",
      points: [{ time_seconds: 0, value: 0.3 }],
    },
    resultMeta: {
      project_id: "P2",
      scenario_id: "ep-s1",
      run_id: "rb",
      engine: "epanet",
      has_chunks: true,
      model_hash: "d1",
      geometry_hash: "blake3:ep1",
      output_plan: null,
      report_start_seconds: 0,
      report_step_seconds: 3600,
      frame_count: 16,
      time_seconds: Array.from({ length: 16 }, (_, i) => i * 3600),
      time_chunk_frames: 16,
      spatial_chunk_elements: 8192,
      node_count: 3,
      link_count: 2,
      metrics: [],
      summary: {
        node_primary: [0.2, 0.25, 0.3],
        node_secondary: [0.4, 0.45, 0.5],
        link_primary: [1, 1],
        link_secondary: [],
        extreme_node_id: "J0",
        extreme_link_id: "P0",
      },
    },
  });
  let resolveRbSeries;
  api.getResultSeries = () => new Promise((r) => (resolveRbSeries = r));
  const rbSeriesPromise = store.loadElementSeriesOnDemand("J0");
  assert.equal(
    s.activeElementSeries,
    null,
    "old run ra series must be cleared immediately while rb series is pending"
  );
  // Return wrong run_id ("ra") -> must be rejected!
  resolveRbSeries({
    scenario_id: "ep-s1",
    run_id: "ra",
    metric: "pressure_mpa",
    unit: "MPa",
    element_id: "J0",
    element_kind: "node",
    source: "ReportStepExtreme",
    points: [{ time_seconds: 0, value: 0.99 }],
  });
  await rbSeriesPromise;
  assert.equal(s.activeElementSeries, null, "wrong-run series response must be rejected");

  // Switching internal_peak -> report_playback while first frame is pending
  store.setPlaybackMode("internal_peak");
  let resolveFirstReportSlice;
  api.getResultSlice = (_sid, rid, metric, start, count) =>
    new Promise((resolve) => {
      resolveFirstReportSlice = () =>
        resolve(
          makeCustomHwr1({
            scenario_id: "ep-s1",
            run_id: rid,
            geometry_hash: "blake3:ep1",
            metric,
            element_kind: "node",
            element_count: 3,
            frame_start: start,
            frame_count: count,
          })
        );
    });
  store.setPlaybackMode("report_playback");
  assert.equal(store.playbackState.mode, "report_playback");
  assert.equal(
    store.playbackState.displayedMode,
    "internal_peak",
    "displayedMode must stay internal_peak until first report frame commits"
  );
  assert.equal(
    store.playbackState.displayedFrameIndex,
    -1,
    "displayedFrameIndex must be -1 (uncommitted) while first report frame is pending"
  );
  assert.equal(store.activeMetricBuffers.value?.mode, "internal_peak");
  resolveFirstReportSlice();
  await new Promise((r) => setTimeout(r, 10));
  assert.equal(store.playbackState.displayedMode, "report_playback");
  assert.equal(store.playbackState.displayedFrameIndex, 0);
  assert.equal(store.activeMetricBuffers.value?.mode, "report_playback");

  // 9. P0-D4: commitPatchBranch autoRun must strictly bind to created child scenario:
  //   9a) Normal branch -> calls runScenario exactly once with "child"
  //   9b) Child cost load failure -> calls runScenario 0 times (NEVER runs "parent")
  //   9c) Switching to "other" while "child" is loading -> calls runScenario 0 times (NEVER runs "parent" or "other")
  const runTargets = [];
  api.runScenario = async (sid) => {
    runTargets.push(sid);
    return {
      run: { run_id: `run-${sid}` },
      cost: {},
      evaluation: { execution: { status: "Success" }, compliance: { status: "Pass" } },
    };
  };
  api.compareScenarios = async () => ({});
  api.branchScenario = async () => ({ scenario_id: "child", name: "Child-1" });
  api.listScenarioTree = async () => [
    { scenario: { scenario_id: "parent" }, children: [{ scenario: { scenario_id: "child" }, children: [] }] },
    { scenario: { scenario_id: "other" }, children: [] },
  ];
  const setupParentForBranch = () => {
    Object.assign(s, {
      activeProjectId: "P2",
      activeScenarioId: "parent",
      activePatchPlan: { operations: [] },
      activePatchPreview: { preview: { diagnostics: [], resolved_element_ids: ["P1"], diffs: [] } },
      networkMeta: { ...epGeom.meta, project_id: "P2", scenario_id: "parent", engine: "epanet" },
    });
    runTargets.length = 0;
  };
  const makeMetaForSid = (sid) => ({
    ...epGeom.meta,
    project_id: "P2",
    scenario_id: sid,
    geometry_hash: `blake3:h-${sid}`,
    latest_run_id: null,
  });

  // 9a. Normal branch -> autoRun targets "child" exactly once
  setupParentForBranch();
  api.getNetworkMeta = async (sid) => makeMetaForSid(sid);
  api.getNetworkGeometry = async (sid) => makeSyntheticHwg1(3, 2, sid, `h-${sid}`, "P2");
  api.getScenarioCost = async () => ({});
  await store.commitPatchBranch({ name: "Child-1", scenarioType: "Normal", notes: "", autoRun: true });
  assert.deepEqual(runTargets, ["child"], "9a: normal branch autoRun must run child exactly once");

  // 9b. Child cost load fails -> autoRun must NOT run parent (0 calls)
  setupParentForBranch();
  api.getNetworkMeta = async (sid) => makeMetaForSid(sid);
  api.getNetworkGeometry = async (sid) => makeSyntheticHwg1(3, 2, sid, `h-${sid}`, "P2");
  api.getScenarioCost = async (sid) => {
    if (sid === "child") throw new Error("cost request failed");
    return {};
  };
  await store.commitPatchBranch({ name: "Child-2", scenarioType: "Normal", notes: "", autoRun: true });
  assert.deepEqual(runTargets, [], "9b: failed child load must never auto-run parent");
  assert.equal(s.activeScenarioId, "parent", "9b: parent remains active after failed child load");

  // 9c. Switching to "other" while "child" is loading -> autoRun must NOT run parent or other (0 calls)
  setupParentForBranch();
  let releaseChildMeta;
  api.getNetworkMeta = (sid) => {
    if (sid === "child") {
      return new Promise((resolve) => {
        releaseChildMeta = () => resolve(makeMetaForSid("child"));
      });
    }
    return Promise.resolve(makeMetaForSid(sid));
  };
  api.getNetworkGeometry = async (sid) => makeSyntheticHwg1(3, 2, sid, `h-${sid}`, "P2");
  api.getScenarioCost = async () => ({});
  const branchPromise = store.commitPatchBranch({ name: "Child-3", scenarioType: "Normal", notes: "", autoRun: true });
  await new Promise((r) => setTimeout(r, 0));
  await store.selectScenario("other");
  releaseChildMeta();
  await branchPromise;
  assert.deepEqual(runTargets, [], "9c: switching to other during child load must never auto-run parent or other");
  assert.equal(s.activeScenarioId, "other");

  console.log("PASS: workbench-state + HWG1/HWR1 + spatial picking + generation gating + 0D1 P0-C/D/D1/D2/D3/D4/F regressions");
})().catch((err) => {
  console.error(err);
  process.exitCode = 1;
});
