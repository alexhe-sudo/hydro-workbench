import { reactive, computed, shallowRef, watch } from "vue";
import { hydroApi, isTauriRuntime } from "../api/tauri";
import {
  buildGeometryIndexTables,
  decodeGeometryBinaryV1,
  LINK_FLAG_CLOSED,
  LINK_KIND_NAMES,
  NODE_KIND_NAMES,
  nodeHasRawCoord,
  type DecodedGeometryPayload,
  type GeometryIndexTables,
} from "../rendering/geometryBuffers";
import {
  BoundedSliceCache,
  decodeSliceBinaryV1,
  extractFrameIntoBuffers,
  validateSliceIdentity,
  type DecodedSlicePayload,
  type ExpectedSliceIdentity,
} from "../rendering/resultBuffers";
import { performanceProbe } from "../rendering/performanceProbe";
import type {
  BootstrapInfo,
  CandidateEvaluation,
  ConstraintStateResponse,
  CostEstimate,
  ElementSeriesResponse,
  EvaluationReport,
  ExportReportResponse,
  MapColorMode,
  ModelCapabilities,
  NetworkMeta,
  OptimizationRequest,
  OptimizationResult,
  PatchPlan,
  PatchPreviewWithCost,
  PdaConfig,
  PendingAiPatchView,
  PlaybackMode,
  ProjectConstraint,
  ProjectMemoryView,
  ProjectRecord,
  ReportPreviewPayload,
  ResultMeta,
  RunRuleEvidence,
  RunScenarioRequest,
  ScenarioComparison,
  ScenarioNetworkView,
  ScenarioTreeNode,
  ServerConnectionInfo,
  ServerEventRecord,
  StandardsSearchRequest,
  StandardsSearchResponse,
} from "../types/hydro";

export interface ToastMessage {
  id: number;
  tone: "ok" | "warn" | "err" | "info";
  text: string;
}

function findNodeInTree(nodes: ScenarioTreeNode[], scenarioId: string): ScenarioTreeNode | null {
  for (const node of nodes) {
    if (node.scenario.scenario_id === scenarioId) return node;
    const found = findNodeInTree(node.children, scenarioId);
    if (found) return found;
  }
  return null;
}

function flattenTree(nodes: ScenarioTreeNode[]): ScenarioTreeNode[] {
  const out: ScenarioTreeNode[] = [];
  const walk = (list: ScenarioTreeNode[]) => {
    for (const n of list) {
      out.push(n);
      walk(n.children);
    }
  };
  walk(nodes);
  return out;
}

let toastSeq = 1;
let projectReqSeq = 0;
let scenarioReqSeq = 0;
let comparisonReqSeq = 0;
let reportReqSeq = 0;
let patchReqSeq = 0;
let seriesReqSeq = 0;
let loadingCount = 0;

// Module-private non-reactive typed-array stores so Vue never deep-proxies 100k elements
export const activeGeometry = shallowRef<DecodedGeometryPayload | null>(null);
export const activeGeometryIndex = shallowRef<GeometryIndexTables | null>(null);

export interface ActiveMetricBuffers {
  generation: number;
  mode: PlaybackMode;
  frameIndex: number;
  nodeMetric: string;
  nodeValues: Float32Array;
  nodeValid: Uint8Array;
  nodeFlooding?: Uint8Array;
  linkMetric: string;
  linkValues: Float32Array;
  linkValid: Uint8Array;
}

export const activeMetricBuffers = shallowRef<ActiveMetricBuffers | null>(null);

const MAX_INFLIGHT_SLICE_REQUESTS = 4;
const MAX_INFLIGHT_SLICE_BYTES = 16 * 1024 * 1024;
const sliceCache = new BoundedSliceCache(48 * 1024 * 1024);
const inFlightSlices = new Map<
  string,
  { promise: Promise<DecodedSlicePayload | null>; estimatedBytes: number }
>();
let inFlightEstimatedBytes = 0;
let activeSeekPump: Promise<void> | null = null;
let queuedSeekFrame: number | null = null;
let geometryDecodeSeq = 0;
let decoderWorker: Worker | null = null;
const pendingGeometryResolvers = new Map<
  number,
  { resolve: (res: { payload: DecodedGeometryPayload; decodeMs: number }) => void; reject: (err: Error) => void }
>();
const pendingSliceResolvers = new Map<
  string,
  { resolve: (res: { payload: DecodedSlicePayload; decodeMs: number }) => void; reject: (err: Error) => void }
>();

let nodeValBuf = new Float32Array(0);
let nodeValidBuf = new Uint8Array(0);
let nodeFloodBuf = new Uint8Array(0);
let linkValBuf = new Float32Array(0);
let linkValidBuf = new Uint8Array(0);

function ensureFrameScratch(nodeCount: number, linkCount: number): void {
  if (nodeValBuf.length !== nodeCount) {
    nodeValBuf = new Float32Array(nodeCount);
    nodeValidBuf = new Uint8Array(nodeCount);
    nodeFloodBuf = new Uint8Array(nodeCount);
  }
  if (linkValBuf.length !== linkCount) {
    linkValBuf = new Float32Array(linkCount);
    linkValidBuf = new Uint8Array(linkCount);
  }
}

function getDecoderWorker(): Worker | null {
  if (typeof Worker === "undefined") return null;
  if (decoderWorker) return decoderWorker;
  try {
    const worker = new Worker(new URL("../workers/networkDecoder.worker.ts", import.meta.url), {
      type: "module",
    });
    worker.onmessage = (ev: MessageEvent) => {
      const msg = ev.data;
      if (msg.type === "geometry_ok") {
        const key = typeof msg.requestId === "number" ? msg.requestId : msg.generation;
        const entry = pendingGeometryResolvers.get(key);
        if (entry) {
          pendingGeometryResolvers.delete(key);
          entry.resolve({ payload: msg.payload, decodeMs: msg.decodeMs });
        }
      } else if (msg.type === "slice_ok") {
        const entry = pendingSliceResolvers.get(msg.requestKey);
        if (entry) {
          pendingSliceResolvers.delete(msg.requestKey);
          entry.resolve({ payload: msg.payload, decodeMs: msg.decodeMs });
        }
      } else if (msg.type === "error") {
        const geomKey = typeof msg.requestId === "number" ? msg.requestId : msg.generation;
        if (msg.requestKey && pendingSliceResolvers.has(msg.requestKey)) {
          const entry = pendingSliceResolvers.get(msg.requestKey)!;
          pendingSliceResolvers.delete(msg.requestKey);
          entry.reject(new Error(msg.message));
        } else if (pendingGeometryResolvers.has(geomKey)) {
          const entry = pendingGeometryResolvers.get(geomKey)!;
          pendingGeometryResolvers.delete(geomKey);
          entry.reject(new Error(msg.message));
        }
      }
    };
    decoderWorker = worker;
    return worker;
  } catch {
    return null;
  }
}

export function disposeDecoderWorker(): void {
  stopPlaybackLoop();
  playbackState.generation += 1;
  if (decoderWorker) {
    decoderWorker.terminate();
    decoderWorker = null;
  }
  const cancelledErr = new Error("decoder worker disposed");
  for (const entry of pendingGeometryResolvers.values()) {
    entry.reject(cancelledErr);
  }
  for (const entry of pendingSliceResolvers.values()) {
    entry.reject(cancelledErr);
  }
  pendingGeometryResolvers.clear();
  pendingSliceResolvers.clear();
  sliceCache.clear();
  inFlightSlices.clear();
  inFlightEstimatedBytes = 0;
  queuedSeekFrame = null;
  activeSeekPump = null;
}

async function decodeGeometryOffThread(
  buffer: ArrayBuffer,
  generation: number
): Promise<{ payload: DecodedGeometryPayload; decodeMs: number }> {
  const worker = getDecoderWorker();
  if (!worker) {
    const t0 = performance.now();
    const payload = decodeGeometryBinaryV1(buffer);
    return { payload, decodeMs: performance.now() - t0 };
  }
  const requestId = ++geometryDecodeSeq;
  return new Promise((resolve, reject) => {
    pendingGeometryResolvers.set(requestId, { resolve, reject });
    worker.postMessage({ type: "geometry", requestId, generation, buffer }, [buffer]);
  });
}

async function decodeSliceOffThread(
  buffer: ArrayBuffer,
  generation: number,
  requestKey: string
): Promise<{ payload: DecodedSlicePayload; decodeMs: number }> {
  const worker = getDecoderWorker();
  if (!worker) {
    const t0 = performance.now();
    const payload = decodeSliceBinaryV1(buffer);
    return { payload, decodeMs: performance.now() - t0 };
  }
  return new Promise((resolve, reject) => {
    pendingSliceResolvers.set(requestKey, { resolve, reject });
    worker.postMessage({ type: "slice", generation, requestKey, buffer }, [buffer]);
  });
}

export const playbackState = reactive({
  scenarioId: null as string | null,
  runId: null as string | null,
  geometryHash: null as string | null,
  generation: 0,
  mode: "internal_peak" as PlaybackMode,
  displayedMode: "internal_peak" as PlaybackMode,
  frameIndex: 0,
  displayedFrameIndex: 0,
  requestedFrameIndex: 0,
  loadingFrame: false,
  playing: false,
  speed: 1,
  error: null as string | null,
});

let playbackRafId: number | null = null;
let lastRafTimestamp: number | null = null;
let simAccumulatorSec = 0;
let drawCountAtCommit = -1;
let drawDeadlineMs = 0;

function stopPlaybackLoop(): void {
  playbackState.playing = false;
  if (playbackRafId !== null && typeof cancelAnimationFrame !== "undefined") {
    cancelAnimationFrame(playbackRafId);
  }
  playbackRafId = null;
  lastRafTimestamp = null;
  simAccumulatorSec = 0;
}

export function lookupNodeDetails(index: number): {
  id: string;
  kind: string;
  raw_coord: [number, number] | null;
  elevation_m: number | null;
  min_pressure_mpa: number | null;
  max_pressure_mpa: number | null;
  max_depth_result_m: number | null;
  max_flooding_m3s: number | null;
  current_value: number | null;
} | null {
  const geom = activeGeometry.value;
  const idxTable = activeGeometryIndex.value;
  if (!geom || !idxTable || index < 0 || index >= geom.meta.node_count) return null;
  const summary = workbenchState.resultMeta?.summary;
  const isSwmm = geom.meta.engine === "swmm";
  const elev = geom.nodeElevation[index];
  const cur = activeMetricBuffers.value;
  const curVal =
    cur && index < cur.nodeValues.length && cur.nodeValid[index] ? cur.nodeValues[index] : null;
  return {
    id: idxTable.nodeIds[index],
    kind: NODE_KIND_NAMES[geom.nodeKind[index]] ?? "junction",
    raw_coord: nodeHasRawCoord(geom, index)
      ? [geom.nodeRawXY[index * 2], geom.nodeRawXY[index * 2 + 1]]
      : null,
    elevation_m: Number.isFinite(elev) ? elev : null,
    min_pressure_mpa: !isSwmm ? (summary?.node_primary[index] ?? null) : null,
    max_pressure_mpa: !isSwmm ? (summary?.node_secondary[index] ?? null) : null,
    max_depth_result_m: isSwmm ? (summary?.node_primary[index] ?? null) : null,
    max_flooding_m3s: isSwmm ? (summary?.node_secondary[index] ?? null) : null,
    current_value: curVal !== null && Number.isFinite(curVal) ? curVal : null,
  };
}

export function lookupLinkDetails(index: number): {
  id: string;
  kind: string;
  from: string;
  to: string;
  diameter_mm: number | null;
  length_m: number | null;
  roughness_raw: string | null;
  status: string | null;
  max_velocity_ms: number | null;
  max_relative_depth: number | null;
  current_value: number | null;
} | null {
  const geom = activeGeometry.value;
  const idxTable = activeGeometryIndex.value;
  if (!geom || !idxTable || index < 0 || index >= geom.meta.link_count) return null;
  const summary = workbenchState.resultMeta?.summary;
  const isSwmm = geom.meta.engine === "swmm";
  const d = geom.linkDiameterMm[index];
  const len = geom.linkLengthM[index];
  const closed = (geom.linkFlags[index] & LINK_FLAG_CLOSED) !== 0;
  const cur = activeMetricBuffers.value;
  const curVal =
    cur && index < cur.linkValues.length && cur.linkValid[index] ? cur.linkValues[index] : null;
  return {
    id: idxTable.linkIds[index],
    kind: LINK_KIND_NAMES[geom.linkKind[index]] ?? "pipe",
    from: idxTable.nodeIds[geom.linkFrom[index]] ?? "",
    to: idxTable.nodeIds[geom.linkTo[index]] ?? "",
    diameter_mm: Number.isFinite(d) ? d : null,
    length_m: Number.isFinite(len) ? len : null,
    roughness_raw: null,
    status: closed ? "CLOSED" : isSwmm ? null : "OPEN",
    max_velocity_ms: isSwmm
      ? (summary?.link_secondary[index] ?? null)
      : (summary?.link_primary[index] ?? null),
    max_relative_depth: isSwmm ? (summary?.link_primary[index] ?? null) : null,
    current_value: curVal !== null && Number.isFinite(curVal) ? curVal : null,
  };
}

function beginLoading(): void {
  loadingCount += 1;
  workbenchState.busy.loading = true;
}

function endLoading(): void {
  loadingCount = Math.max(0, loadingCount - 1);
  workbenchState.busy.loading = loadingCount > 0;
}

export const workbenchState = reactive({
  initialized: false,
  tauriAvailable: isTauriRuntime(),
  bootstrap: null as BootstrapInfo | null,
  projects: [] as ProjectRecord[],
  activeProjectId: null as string | null,
  scenarioTree: [] as ScenarioTreeNode[],
  activeScenarioId: null as string | null,
  baseScenarioId: null as string | null,

  networkView: null as ScenarioNetworkView | null,
  networkMeta: null as NetworkMeta | null,
  resultMeta: null as ResultMeta | null,
  activeElementSeries: null as ElementSeriesResponse | null,
  totalPipeLengthM: 0,
  activeCost: null as CostEstimate | null,
  comparison: null as ScenarioComparison | null,
  reportPreview: null as ReportPreviewPayload | null,
  lastExport: null as ExportReportResponse | null,

  // Map selection & visualization
  colorMode: "pressure" as MapColorMode,
  interactionMode: "select" as "select" | "box",
  selectedNodeIds: [] as string[],
  selectedLinkIds: [] as string[],

  // Patch workflow
  activePatchPlan: null as PatchPlan | null,
  activePatchPreview: null as PatchPreviewWithCost | null,

  // Run configuration (default conservative capabilities to prevent false PASS)
  runConfig: {
    usePda: false,
    pda: {
      minimum_pressure: 0.0,
      required_pressure: 14.0,
      pressure_exponent: 0.5,
      pressure_unit: "Meters",
    } as PdaConfig,
    capabilities: {
      has_1d_network: true,
      has_surface_2d_coupling: false,
      is_calibrated: false,
      water_quality_enabled: false,
      has_ground_elevation_data: false,
      accident_baseline_demand_m3s: null,
    } as ModelCapabilities,
    defaultSeries: "" as string,
    forceRerun: false,
    timeoutSeconds: null as number | null,
  },

  // UI layout & busy flags
  rightTab: "audit" as "audit" | "patch" | "cost" | "copilot",
  bottomOpen: false,
  bottomTab: "comparison" as "comparison" | "calibration" | "report" | "pareto",
  importModalOpen: false,
  exportModalOpen: false,

  // 0C9–0C11: Standalone server, SSE sync, optimization, constraints, evidence & AI copilot
  serverStatus: null as ServerConnectionInfo | null,
  lastEventId: 0,
  recentEvents: [] as ServerEventRecord[],
  optimizationResult: null as OptimizationResult | null,
  selectedCandidateId: null as string | null,
  constraintsState: null as ConstraintStateResponse | null,
  pendingAiPatches: [] as PendingAiPatchView[],
  projectMemory: null as ProjectMemoryView | null,
  standardsResponse: null as StandardsSearchResponse | null,
  activeRuleEvidence: null as RunRuleEvidence | null,

  busy: {
    loading: false,
    running: false,
    pendingRun: null as null | { token: string; scenarioId: string; projectId: string; cancelling: boolean },
    previewingPatch: false,
    branching: false,
    comparing: false,
    previewingReport: false,
    exportingReport: false,
    optimizing: false,
    syncingEvents: false,
    loadingEvidence: false,
    searchingStandards: false,
    updatingConstraints: false,
    reviewingPatch: false,
  },

  toasts: [] as ToastMessage[],
});

export const activeProject = computed(
  () => workbenchState.projects.find((p) => p.project_id === workbenchState.activeProjectId) ?? null
);

export const activeTreeNode = computed<ScenarioTreeNode | null>(() =>
  workbenchState.activeScenarioId
    ? findNodeInTree(workbenchState.scenarioTree, workbenchState.activeScenarioId)
    : null
);

export const activeEvaluation = computed<EvaluationReport | null>(
  () => activeTreeNode.value?.latest_evaluation ?? null
);

export const allScenarioNodes = computed<ScenarioTreeNode[]>(() =>
  flattenTree(workbenchState.scenarioTree)
);

export function pushToast(tone: ToastMessage["tone"], text: string, durationMs = 4600): void {
  const id = toastSeq++;
  workbenchState.toasts.push({ id, tone, text });
  window.setTimeout(() => {
    const idx = workbenchState.toasts.findIndex((t) => t.id === id);
    if (idx >= 0) workbenchState.toasts.splice(idx, 1);
  }, durationMs);
}

export function clearSelection(): void {
  workbenchState.selectedNodeIds = [];
  workbenchState.selectedLinkIds = [];
}

export function setSelection(nodeIds: string[], linkIds: string[]): void {
  workbenchState.selectedNodeIds = Array.from(new Set(nodeIds));
  workbenchState.selectedLinkIds = Array.from(new Set(linkIds));
  workbenchState.activePatchPreview = null;
}

let sseListenersBound = false;
let sseRefreshTimer: number | null = null;

export function refreshMetricBuffersForColorMode(): void {
  if (playbackState.mode === "internal_peak") {
    applyInternalPeakSummary();
  } else {
    playbackState.generation += 1;
    void seekPlaybackFrame(playbackState.requestedFrameIndex);
  }
}

function applyInternalPeakSummary(): void {
  const geom = activeGeometry.value;
  const rmeta = workbenchState.resultMeta;
  if (!geom) {
    activeMetricBuffers.value = null;
    return;
  }
  const n = geom.meta.node_count;
  const m = geom.meta.link_count;
  ensureFrameScratch(n, m);
  nodeValBuf.fill(Number.NaN);
  nodeValidBuf.fill(0);
  nodeFloodBuf.fill(0);
  linkValBuf.fill(Number.NaN);
  linkValidBuf.fill(0);

  const isSwmm = geom.meta.engine === "swmm";
  if (rmeta) {
    const s = rmeta.summary;
    for (let i = 0; i < n; i++) {
      const p = s.node_primary[i];
      if (p !== null && p !== undefined && Number.isFinite(p)) {
        nodeValBuf[i] = p;
        nodeValidBuf[i] = 1;
      }
      if (isSwmm) {
        const q = s.node_secondary[i];
        nodeFloodBuf[i] = q !== null && q !== undefined && q > 1e-6 ? 1 : 0;
      }
    }
    const mode = workbenchState.colorMode;
    for (let i = 0; i < m; i++) {
      let v: number | null | undefined = null;
      if (mode === "diameter") {
        v = Number.isFinite(geom.linkDiameterMm[i]) ? geom.linkDiameterMm[i] : null;
      } else if (isSwmm) {
        v = mode === "velocity" ? s.link_secondary[i] : s.link_primary[i];
      } else {
        v = s.link_primary[i];
      }
      if (v !== null && v !== undefined && Number.isFinite(v)) {
        linkValBuf[i] = v;
        linkValidBuf[i] = 1;
      }
    }
  } else if (workbenchState.colorMode === "diameter") {
    for (let i = 0; i < m; i++) {
      const d = geom.linkDiameterMm[i];
      if (Number.isFinite(d)) {
        linkValBuf[i] = d;
        linkValidBuf[i] = 1;
      }
    }
  }

  activeMetricBuffers.value = {
    generation: playbackState.generation,
    mode: "internal_peak",
    frameIndex: 0,
    nodeMetric: isSwmm ? "depth_m" : "pressure_mpa",
    nodeValues: nodeValBuf,
    nodeValid: nodeValidBuf,
    nodeFlooding: isSwmm ? nodeFloodBuf : undefined,
    linkMetric:
      workbenchState.colorMode === "diameter"
        ? "diameter"
        : isSwmm
          ? workbenchState.colorMode === "velocity"
            ? "velocity_ms"
            : "fill_ratio"
          : "velocity_ms",
    linkValues: linkValBuf,
    linkValid: linkValidBuf,
  };
}

function activePlaybackMetrics(): { nodeMetric: string | null; linkMetric: string | null } {
  const isSwmm = workbenchState.networkMeta?.engine === "swmm";
  const mode = workbenchState.colorMode;
  if (mode === "diameter") {
    // Diameter mode always renders static HWG1 linkDiameterMm; never fetch dynamic link hydraulics.
    return { nodeMetric: isSwmm ? "flooding_m3s" : "pressure_mpa", linkMetric: null };
  }
  if (isSwmm) {
    if (mode === "velocity") {
      return { nodeMetric: "flooding_m3s", linkMetric: "velocity_ms" };
    }
    return { nodeMetric: "flooding_m3s", linkMetric: "fill_ratio" };
  }
  if (mode === "velocity") {
    return { nodeMetric: "pressure_mpa", linkMetric: "velocity_ms" };
  }
  return { nodeMetric: "pressure_mpa", linkMetric: null };
}

function estimateSliceBytes(frameCount: number, elementCount: number): number {
  const cells = Math.max(0, frameCount) * Math.max(0, elementCount);
  return cells * 4 + Math.ceil(cells / 8) + Math.max(0, frameCount) * 4 + 1024;
}

function sliceKey(expected: ExpectedSliceIdentity): string {
  return `${expected.scenarioId}:${expected.runId}:${expected.geometryHash}:${expected.metric}:${expected.frameStart}:${expected.frameCount}`;
}

// For large paused seeks, reuse a resident or pending playback chunk first.
// On a miss transfer only the selected frame. Playback still reads ahead in chunks.
function fetchDisplaySlice(chunk: ExpectedSliceIdentity, generation: number, frame: number) {
  if (!playbackState.playing && playbackState.displayedMode === "report_playback" &&
      chunk.frameCount > 1 && estimateSliceBytes(chunk.frameCount, chunk.elementCount) >= 1024 * 1024) {
    const key = sliceKey(chunk);
    if (!sliceCache.get(key) && !inFlightSlices.has(`${generation}:${key}`)) {
      return fetchOrGetSlice({ ...chunk, frameStart: frame, frameCount: 1 }, generation);
    }
  }
  return fetchOrGetSlice(chunk, generation);
}

async function fetchOrGetSlice(
  expected: ExpectedSliceIdentity,
  generation: number,
  isPrefetch = false
): Promise<{ payload: DecodedSlicePayload | null; error: string | null }> {
  const cacheKey = sliceKey(expected);
  const cached = sliceCache.get(cacheKey);
  if (cached) {
    try {
      validateSliceIdentity(cached, expected);
      return { payload: cached, error: null };
    } catch (err) {
      return { payload: null, error: String(err) };
    }
  }
  const requestKey = `${generation}:${cacheKey}`;
  const inflight = inFlightSlices.get(requestKey);
  if (inflight) {
    const payload = await inflight.promise;
    if (!payload) return { payload: null, error: "时序切片读取或身份校验失败" };
    try {
      validateSliceIdentity(payload, expected);
      return { payload, error: null };
    } catch (err) {
      return { payload: null, error: String(err) };
    }
  }

  const estimatedBytes = estimateSliceBytes(expected.frameCount, expected.elementCount);
  if (
    inFlightSlices.size >= MAX_INFLIGHT_SLICE_REQUESTS ||
    inFlightEstimatedBytes + estimatedBytes > MAX_INFLIGHT_SLICE_BYTES
  ) {
    if (isPrefetch) {
      return { payload: null, error: null };
    }
    if (estimatedBytes > MAX_INFLIGHT_SLICE_BYTES) {
      return { payload: null, error: "单个时序切片超出在途内存上限" };
    }
    // A previous prefetch may still own the budget. Recheck cache and capacity
    // after the first completion, including when both metrics wake together.
    await Promise.race(Array.from(inFlightSlices.values(), entry => entry.promise));
    if (generation !== playbackState.generation) return { payload: null, error: null };
    // A newer scrub target can replace this request while prefetch occupies the budget.
    if (queuedSeekFrame !== null &&
        (queuedSeekFrame < expected.frameStart || queuedSeekFrame >= expected.frameStart + expected.frameCount)) {
      return { payload: null, error: null };
    }
    return fetchOrGetSlice(expected, generation);
  }

  let fetchError: string | null = null;
  inFlightEstimatedBytes += estimatedBytes;
  const task = (async (): Promise<DecodedSlicePayload | null> => {
    try {
      const t0 = performance.now();
      const buf = await hydroApi.getResultSlice(
        expected.scenarioId,
        expected.runId,
        expected.metric,
        expected.frameStart,
        expected.frameCount
      );
      const ipcMs = performance.now() - t0;
      if (generation !== playbackState.generation) return null;
      if (!(buf instanceof ArrayBuffer)) {
        fetchError = "HWR1 响应不是有效的 ArrayBuffer";
        return null;
      }
      const decoded = await decodeSliceOffThread(buf, generation, `${generation}:${cacheKey}`);
      if (generation !== playbackState.generation) return null;
      validateSliceIdentity(decoded.payload, expected);
      sliceCache.set(cacheKey, decoded.payload);
      performanceProbe.recordSliceLoad(ipcMs, decoded.decodeMs, sliceCache.bytesUsed);
      return decoded.payload;
    } catch (err) {
      fetchError = err instanceof Error ? err.message : String(err);
      return null;
    }
  })();

  inFlightSlices.set(requestKey, { promise: task, estimatedBytes });
  try {
    const payload = await task;
    return { payload, error: payload ? null : fetchError };
  } finally {
    if (inFlightSlices.delete(requestKey)) inFlightEstimatedBytes -= estimatedBytes;
  }
}

async function executeSeekPlaybackFrame(clamped: number): Promise<void> {
  const rmeta = workbenchState.resultMeta;
  const geom = activeGeometry.value;
  if (!rmeta || !geom || !rmeta.has_chunks || rmeta.frame_count === 0) return;
  if (playbackState.mode !== "report_playback") return;

  const gen = playbackState.generation;
  const chunkLen = Math.max(1, rmeta.time_chunk_frames || 16);
  const chunkStart = Math.floor(clamped / chunkLen) * chunkLen;
  const chunkCount = Math.min(chunkLen, rmeta.frame_count - chunkStart);
  const { nodeMetric, linkMetric } = activePlaybackMetrics();

  playbackState.loadingFrame = true;
  const [nodeRes, linkRes] = await Promise.all([
    nodeMetric
      ? fetchDisplaySlice(
          {
            scenarioId: rmeta.scenario_id,
            runId: rmeta.run_id,
            geometryHash: geom.meta.geometry_hash,
            metric: nodeMetric,
            elementKind: "node",
            frameStart: chunkStart,
            frameCount: chunkCount,
            elementCount: geom.meta.node_count,
          },
          gen,
          clamped
        )
      : Promise.resolve({ payload: null, error: null }),
    linkMetric
      ? fetchDisplaySlice(
          {
            scenarioId: rmeta.scenario_id,
            runId: rmeta.run_id,
            geometryHash: geom.meta.geometry_hash,
            metric: linkMetric,
            elementKind: "link",
            frameStart: chunkStart,
            frameCount: chunkCount,
            elementCount: geom.meta.link_count,
          },
          gen,
          clamped
        )
      : Promise.resolve({ payload: null, error: null }),
  ]);
  if (gen !== playbackState.generation) return;
  if (queuedSeekFrame !== null) {
    // A newer frame seek superseded this one while in flight; do not commit stale frame.
    return;
  }

  const nodeSlice = nodeRes.payload;
  const linkSlice = linkRes.payload;

  const n = geom.meta.node_count;
  const m = geom.meta.link_count;
  ensureFrameScratch(n, m);
  // Always clear frame buffers first so a failed slice fetch never leaves stale values on screen.
  nodeValBuf.fill(Number.NaN);
  nodeValidBuf.fill(0);
  nodeFloodBuf.fill(0);
  linkValBuf.fill(Number.NaN);
  linkValidBuf.fill(0);

  const missingRequestedSlice =
    (nodeMetric !== null && !nodeSlice) || (linkMetric !== null && !linkSlice);

  if (nodeSlice) {
    extractFrameIntoBuffers(nodeSlice, clamped, nodeValBuf, nodeValidBuf);
    if (nodeMetric === "flooding_m3s") {
      for (let i = 0; i < n; i++) {
        nodeFloodBuf[i] = nodeValidBuf[i] && nodeValBuf[i] > 1e-6 ? 1 : 0;
      }
    }
  }
  if (workbenchState.colorMode === "diameter") {
    for (let i = 0; i < m; i++) {
      const d = geom.linkDiameterMm[i];
      if (Number.isFinite(d) && d > 0) {
        linkValBuf[i] = d;
        linkValidBuf[i] = 1;
      } else {
        linkValBuf[i] = Number.NaN;
        linkValidBuf[i] = 0;
      }
    }
  } else if (linkSlice) {
    extractFrameIntoBuffers(linkSlice, clamped, linkValBuf, linkValidBuf);
  }

  playbackState.loadingFrame = false;
  if (missingRequestedSlice) {
    stopPlaybackLoop();
    const detail = nodeRes.error || linkRes.error;
    playbackState.error = detail
      ? `时序切片读取或校验失败（${detail}），已清空失效帧缓冲以避免旧帧残留`
      : "时序切片读取或校验失败，已清空失效帧缓冲以避免旧帧残留";
    pushToast("warn", playbackState.error);
  } else {
    playbackState.error = null;
  }

  playbackState.displayedMode = "report_playback";
  // MapLibre schedules its own paint. Do not overwrite the shared buffers before
  // the layer submits them. A hidden or lost WebGL context must not stall the clock forever.
  if (playbackState.playing) {
    drawCountAtCommit = performanceProbe.renderedFrameCount;
    drawDeadlineMs = performance.now() + 250;
  }
  playbackState.displayedFrameIndex = clamped;
  playbackState.frameIndex = clamped;

  activeMetricBuffers.value = {
    generation: gen,
    mode: "report_playback",
    frameIndex: clamped,
    nodeMetric: nodeMetric ?? "",
    nodeValues: nodeValBuf,
    nodeValid: nodeValidBuf,
    nodeFlooding: geom.meta.engine === "swmm" ? nodeFloodBuf : undefined,
    linkMetric: workbenchState.colorMode === "diameter" ? "diameter" : (linkMetric ?? ""),
    linkValues: linkValBuf,
    linkValid: linkValidBuf,
  };

  // A paused scrub has no predictable direction. Leave both IPC slots for the next seek.
  if (missingRequestedSlice || !playbackState.playing) return;

  // The clock loops at the last frame, including when the final chunk is short.
  const nextStart = (chunkStart + chunkCount) % rmeta.frame_count;
  if (nextStart !== chunkStart) {
    const nextCount = Math.min(chunkLen, rmeta.frame_count - nextStart);
    if (nodeMetric) {
      void fetchOrGetSlice(
        {
          scenarioId: rmeta.scenario_id,
          runId: rmeta.run_id,
          geometryHash: geom.meta.geometry_hash,
          metric: nodeMetric,
          elementKind: "node",
          frameStart: nextStart,
          frameCount: nextCount,
          elementCount: geom.meta.node_count,
        },
        gen,
        true
      );
    }
    if (linkMetric) {
      void fetchOrGetSlice(
        {
          scenarioId: rmeta.scenario_id,
          runId: rmeta.run_id,
          geometryHash: geom.meta.geometry_hash,
          metric: linkMetric,
          elementKind: "link",
          frameStart: nextStart,
          frameCount: nextCount,
          elementCount: geom.meta.link_count,
        },
        gen,
        true
      );
    }
  }
}

export async function seekPlaybackFrame(frameIndex: number): Promise<void> {
  const rmeta = workbenchState.resultMeta;
  const geom = activeGeometry.value;
  if (!rmeta || !geom || !rmeta.has_chunks || rmeta.frame_count === 0) return;

  const clamped = Math.max(0, Math.min(rmeta.frame_count - 1, Math.floor(frameIndex)));
  // Record requested target without mutating displayedFrameIndex until the new frame is committed.
  playbackState.requestedFrameIndex = clamped;
  if (playbackState.mode !== "report_playback") {
    playbackState.displayedFrameIndex = clamped;
    playbackState.frameIndex = clamped;
    return;
  }

  queuedSeekFrame = clamped;
  if (activeSeekPump) {
    return activeSeekPump;
  }

  const pump = (async () => {
    try {
      while (queuedSeekFrame !== null) {
        const target = queuedSeekFrame;
        queuedSeekFrame = null;
        await executeSeekPlaybackFrame(target);
      }
    } finally {
      activeSeekPump = null;
      playbackState.loadingFrame = false;
    }
  })();
  activeSeekPump = pump;
  return pump;
}

export function setPlaybackMode(mode: PlaybackMode): void {
  stopPlaybackLoop();
  queuedSeekFrame = null;
  playbackState.error = null;
  playbackState.mode = mode;
  playbackState.generation += 1;
  if (mode === "internal_peak") {
    playbackState.loadingFrame = false;
    playbackState.displayedMode = "internal_peak";
    playbackState.displayedFrameIndex = 0;
    playbackState.requestedFrameIndex = 0;
    playbackState.frameIndex = 0;
    applyInternalPeakSummary();
  } else {
    // Do NOT label the existing internal_peak buffer as report frame 0 while the first report slice is pending.
    playbackState.displayedMode = "internal_peak";
    playbackState.displayedFrameIndex = -1;
    playbackState.frameIndex = -1;
    playbackState.loadingFrame = true;
    const targetFrame = Math.max(0, playbackState.requestedFrameIndex);
    void seekPlaybackFrame(targetFrame);
  }
}

export function setPlaybackSpeed(speed: number): void {
  playbackState.speed = Math.max(0.25, Math.min(16, speed));
}

export function togglePlayback(): void {
  const rmeta = workbenchState.resultMeta;
  if (!rmeta || !rmeta.has_chunks || rmeta.frame_count <= 1) return;
  if (playbackState.playing) {
    stopPlaybackLoop();
    return;
  }
  playbackState.mode = "report_playback";
  playbackState.playing = true;
  lastRafTimestamp = null;
  simAccumulatorSec = 0;
  drawCountAtCommit = -1;
  performanceProbe.resetPlaybackCounters();

  const stepSec = Math.max(1, rmeta.report_step_seconds || 3600);
  const framesPerSecBase = 4;

  const tick = (now: number) => {
    if (!playbackState.playing) return;
    // A slow chunk must be allowed to commit before the clock requests another.
    if (lastRafTimestamp !== null && !playbackState.loadingFrame) {
      const dtSec = Math.min(0.25, (now - lastRafTimestamp) / 1000);
      simAccumulatorSec += dtSec * playbackState.speed * framesPerSecBase * stepSec;
      const waitingForDraw = drawCountAtCommit === performanceProbe.renderedFrameCount &&
        performance.now() < drawDeadlineMs;
      if (simAccumulatorSec >= stepSec && !waitingForDraw) {
        // Present each report frame. Keep at most one frame of catch-up after a slow paint.
        simAccumulatorSec = Math.min(stepSec, simAccumulatorSec - stepSec);
        const count = workbenchState.resultMeta?.frame_count ?? 1;
        const nextFrame = (playbackState.requestedFrameIndex + 1) % count;
        void seekPlaybackFrame(nextFrame);
      }
    }
    lastRafTimestamp = now;
    playbackRafId = requestAnimationFrame(tick);
  };
  playbackRafId = requestAnimationFrame(tick);
}

export async function loadElementSeriesOnDemand(elementId?: string | null): Promise<void> {
  // Immediately invalidate any previous run/element series so stale data never lingers while loading.
  const token = ++seriesReqSeq;
  workbenchState.activeElementSeries = null;

  const rmeta = workbenchState.resultMeta;
  const meta = workbenchState.networkMeta;
  if (!rmeta || !meta || meta.engine !== "epanet") {
    return;
  }
  const target =
    elementId ||
    workbenchState.selectedNodeIds[0] ||
    rmeta.summary.extreme_node_id ||
    activeGeometryIndex.value?.nodeIds[0] ||
    null;
  if (!target) {
    return;
  }
  try {
    const res = await hydroApi.getResultSeries(rmeta.scenario_id, rmeta.run_id, "pressure_mpa", target);
    if (
      token !== seriesReqSeq ||
      workbenchState.activeScenarioId !== rmeta.scenario_id ||
      workbenchState.resultMeta?.run_id !== rmeta.run_id
    ) {
      return;
    }
    if (
      res.scenario_id !== rmeta.scenario_id ||
      res.run_id !== rmeta.run_id ||
      res.metric !== "pressure_mpa" ||
      res.element_kind !== "node" ||
      res.element_id.toUpperCase() !== target.toUpperCase()
    ) {
      workbenchState.activeElementSeries = null;
      return;
    }
    workbenchState.activeElementSeries = res;
  } catch {
    if (token === seriesReqSeq) {
      workbenchState.activeElementSeries = null;
    }
  }
}

interface StagedScenarioData {
  scenarioId: string;
  legacyView: ScenarioNetworkView | null;
  meta: NetworkMeta | null;
  geometry: DecodedGeometryPayload | null;
  geometryIndex: GeometryIndexTables | null;
  totalPipeLengthM: number;
  resultMeta: ResultMeta | null;
  geometryLoadedFresh: boolean;
  geometryBytes: number;
  geometryIpcMs: number;
  geometryDecodeMs: number;
}

async function fetchScenarioBinaryDataStaged(
  scenarioId: string,
  expectedProjectId: string | null,
  checkToken: () => boolean
): Promise<StagedScenarioData | null> {
  if (typeof hydroApi.getNetworkMeta !== "function") {
    const view = await hydroApi.getScenarioNetworkView(scenarioId);
    if (!checkToken()) return null;
    if (expectedProjectId && view.project_id && view.project_id !== expectedProjectId) {
      throw new Error(
        `NetworkView project_id mismatch: expected ${expectedProjectId}, got ${view.project_id}`
      );
    }
    return {
      scenarioId,
      legacyView: view,
      meta: null,
      geometry: null,
      geometryIndex: null,
      totalPipeLengthM: 0,
      resultMeta: null,
      geometryLoadedFresh: false,
      geometryBytes: 0,
      geometryIpcMs: 0,
      geometryDecodeMs: 0,
    };
  }

  performanceProbe.beginScenarioLoad();
  const meta = await hydroApi.getNetworkMeta(scenarioId);
  if (!checkToken()) return null;
  if (expectedProjectId && meta.project_id !== expectedProjectId) {
    throw new Error(
      `NetworkMeta project_id mismatch: expected ${expectedProjectId}, got ${meta.project_id}`
    );
  }

  const sameGeometry = activeGeometry.value?.meta.geometry_hash === meta.geometry_hash;
  let nextGeom = sameGeometry ? activeGeometry.value : null;
  let nextGeomIndex = sameGeometry ? activeGeometryIndex.value : null;
  let nextTotalLen = sameGeometry ? workbenchState.totalPipeLengthM : 0;
  let geometryBytes = 0;
  let geometryIpcMs = 0;
  let geometryDecodeMs = 0;

  if (!sameGeometry) {
    const decodeGen = playbackState.generation + 1;
    const t0 = performance.now();
    const geomBuf = await hydroApi.getNetworkGeometry(scenarioId);
    geometryIpcMs = performance.now() - t0;
    if (!checkToken()) return null;
    if (!(geomBuf instanceof ArrayBuffer)) {
      throw new Error("HWG1 geometry response is not an ArrayBuffer");
    }
    geometryBytes = geomBuf.byteLength;
    const decoded = await decodeGeometryOffThread(geomBuf, decodeGen);
    if (!checkToken()) return null;
    if (expectedProjectId && decoded.payload.meta.project_id !== expectedProjectId) {
      throw new Error(
        `HWG1 project_id mismatch: expected ${expectedProjectId}, got ${decoded.payload.meta.project_id}`
      );
    }
    if (decoded.payload.meta.scenario_id !== scenarioId) {
      throw new Error(
        `HWG1 scenario_id mismatch: expected ${scenarioId}, got ${decoded.payload.meta.scenario_id}`
      );
    }
    if (decoded.payload.meta.geometry_hash !== meta.geometry_hash) {
      throw new Error(
        `HWG1 geometry_hash mismatch: expected ${meta.geometry_hash}, got ${decoded.payload.meta.geometry_hash}`
      );
    }
    nextGeom = decoded.payload;
    nextGeomIndex = buildGeometryIndexTables(decoded.payload);
    geometryDecodeMs = decoded.decodeMs;
    nextTotalLen = 0;
    for (let i = 0; i < decoded.payload.linkLengthM.length; i++) {
      const v = decoded.payload.linkLengthM[i];
      if (Number.isFinite(v)) nextTotalLen += v;
    }
  }

  let nextResultMeta: ResultMeta | null = null;
  if (meta.latest_run_id) {
    const rmeta = await hydroApi.getResultMeta(scenarioId, meta.latest_run_id);
    if (!checkToken()) return null;
    if (expectedProjectId && rmeta.project_id && rmeta.project_id !== expectedProjectId) {
      throw new Error(
        `ResultMeta project_id mismatch: expected ${expectedProjectId}, got ${rmeta.project_id}`
      );
    }
    if (rmeta.scenario_id !== scenarioId || rmeta.run_id !== meta.latest_run_id) {
      throw new Error(
        `ResultMeta identity mismatch: expected ${scenarioId}/${meta.latest_run_id}, got ${rmeta.scenario_id}/${rmeta.run_id}`
      );
    }
    if (rmeta.geometry_hash !== meta.geometry_hash) {
      throw new Error(
        `ResultMeta geometry_hash mismatch: expected ${meta.geometry_hash}, got ${rmeta.geometry_hash}`
      );
    }
    nextResultMeta = rmeta;
  }

  return {
    scenarioId,
    legacyView: null,
    meta,
    geometry: nextGeom,
    geometryIndex: nextGeomIndex,
    totalPipeLengthM: nextTotalLen,
    resultMeta: nextResultMeta,
    geometryLoadedFresh: !sameGeometry,
    geometryBytes,
    geometryIpcMs,
    geometryDecodeMs,
  };
}

function commitStagedScenarioData(staged: StagedScenarioData): void {
  stopPlaybackLoop();
  queuedSeekFrame = null;
  playbackState.loadingFrame = false;
  playbackState.error = null;
  playbackState.generation += 1;
  // Clear previous run's element series immediately and invalidate any in-flight series fetch.
  ++seriesReqSeq;
  workbenchState.activeElementSeries = null;

  if (staged.legacyView) {
    workbenchState.networkView = staged.legacyView;
    return;
  }

  const meta = staged.meta!;
  workbenchState.networkMeta = meta;
  workbenchState.networkView = null;
  activeGeometry.value = staged.geometry;
  activeGeometryIndex.value = staged.geometryIndex;
  workbenchState.totalPipeLengthM = staged.totalPipeLengthM;
  if (staged.geometryLoadedFresh && staged.geometry) {
    performanceProbe.recordGeometryLoad(
      staged.geometryBytes,
      staged.geometryIpcMs,
      staged.geometryDecodeMs,
      staged.geometry.meta.node_count,
      staged.geometry.meta.link_count
    );
  }

  playbackState.scenarioId = staged.scenarioId;
  playbackState.geometryHash = meta.geometry_hash;
  playbackState.runId = meta.latest_run_id;
  playbackState.mode = "internal_peak";
  playbackState.displayedMode = "internal_peak";
  playbackState.frameIndex = 0;
  playbackState.displayedFrameIndex = 0;
  playbackState.requestedFrameIndex = 0;
  workbenchState.resultMeta = staged.resultMeta;

  applyInternalPeakSummary();
  if (meta.engine === "epanet" && workbenchState.resultMeta) {
    void loadElementSeriesOnDemand();
  }
}

async function loadScenarioBinaryData(
  scenarioId: string,
  expectedProjectId: string | null,
  checkToken: () => boolean
): Promise<boolean> {
  const staged = await fetchScenarioBinaryDataStaged(scenarioId, expectedProjectId, checkToken);
  if (!staged || !checkToken()) return false;
  commitStagedScenarioData(staged);
  return true;
}

async function refreshLiveProject(pid: string): Promise<void> {
  const capturedProjectToken = projectReqSeq;
  const tree = await hydroApi.listScenarioTree(pid);
  if (capturedProjectToken !== projectReqSeq || pid !== workbenchState.activeProjectId) return;
  workbenchState.scenarioTree = tree;
  const evidence = workbenchState.activeRuleEvidence;
  if (evidence && evidence.run_id !== activeTreeNode.value?.latest_run?.run_id) {
    workbenchState.activeRuleEvidence = null;
  }
  await loadProjectGovernanceState(pid);
  const scenarioId = workbenchState.activeScenarioId;
  if (capturedProjectToken !== projectReqSeq || pid !== workbenchState.activeProjectId || !scenarioId) return;
  await loadScenarioBinaryData(
    scenarioId,
    pid,
    () =>
      capturedProjectToken === projectReqSeq &&
      pid === workbenchState.activeProjectId &&
      scenarioId === workbenchState.activeScenarioId
  );
}

function scheduleLiveProjectRefresh(event: ServerEventRecord): void {
  if (event.event_id > workbenchState.lastEventId) {
    workbenchState.lastEventId = event.event_id;
  }
  workbenchState.recentEvents.unshift(event);
  if (workbenchState.recentEvents.length > 40) {
    workbenchState.recentEvents.length = 40;
  }
  const activeProj = workbenchState.activeProjectId;
  if (!activeProj || event.project_id !== activeProj) return;

  const interesting =
    event.event_type.startsWith("scenario.") ||
    event.event_type.startsWith("run.") ||
    event.event_type.startsWith("patch.") ||
    event.event_type.startsWith("constraint.") ||
    event.event_type.startsWith("memory.") ||
    event.event_type === "optimization.completed";
  if (!interesting) return;

  if (sseRefreshTimer !== null) {
    window.clearTimeout(sseRefreshTimer);
  }
  sseRefreshTimer = window.setTimeout(async () => {
    sseRefreshTimer = null;
    const pid = workbenchState.activeProjectId;
    if (!pid) return;
    try {
      await refreshLiveProject(pid);
    } catch {
      // Quiet background sync error; user can click manual sync
    }
  }, 260);
}

async function bindServerBridgeListeners(): Promise<void> {
  if (sseListenersBound || !workbenchState.tauriAvailable) return;
  sseListenersBound = true;
  try {
    await hydroApi.listenServerStatus((status) => {
      workbenchState.serverStatus = status;
      // Only received events advance the UI cursor. A status update can arrive first.
    });
    await hydroApi.listenServerEvent((event) => {
      scheduleLiveProjectRefresh(event);
    });
  } catch {
    sseListenersBound = false;
  }
}

export async function initializeWorkbench(): Promise<void> {
  if (!workbenchState.tauriAvailable) {
    workbenchState.initialized = true;
    return;
  }
  beginLoading();
  try {
    workbenchState.bootstrap = await hydroApi.getBootstrapInfo();
    workbenchState.serverStatus = await hydroApi.getServerStatus();
    workbenchState.lastEventId = workbenchState.serverStatus.last_event_id ?? 0;
    await bindServerBridgeListeners();
    workbenchState.projects = await hydroApi.listProjects();
    if (workbenchState.projects.length > 0) {
      const latest = workbenchState.projects[workbenchState.projects.length - 1];
      await selectProject(latest.project_id);
    }
  } catch (err) {
    pushToast("err", `初始化工作台失败：${String(err)}`, 7000);
  } finally {
    endLoading();
    workbenchState.initialized = true;
  }
}

export async function selectProject(projectId: string, preferredScenarioId?: string): Promise<void> {
  const token = ++projectReqSeq;
  const prevProjectId = workbenchState.activeProjectId;
  if (prevProjectId !== projectId) {
    ++scenarioReqSeq;
    workbenchState.activeScenarioId = null;
    workbenchState.scenarioTree = [];
    workbenchState.networkView = null;
    workbenchState.networkMeta = null;
    workbenchState.resultMeta = null;
    workbenchState.activeElementSeries = null;
    activeGeometry.value = null;
    activeGeometryIndex.value = null;
    activeMetricBuffers.value = null;
    stopPlaybackLoop();
    sliceCache.clear();
    workbenchState.activeCost = null;
  }
  workbenchState.activeProjectId = projectId;
  workbenchState.constraintsState = null;
  workbenchState.pendingAiPatches = [];
  workbenchState.projectMemory = null;
  workbenchState.optimizationResult = null;
  workbenchState.selectedCandidateId = null;
  workbenchState.activeRuleEvidence = null;
  workbenchState.baseScenarioId = null;
  workbenchState.comparison = null;
  workbenchState.reportPreview = null;
  workbenchState.lastExport = null;
  clearSelection();
  workbenchState.activePatchPlan = null;
  workbenchState.activePatchPreview = null;

  beginLoading();
  try {
    const tree = await hydroApi.listScenarioTree(projectId);
    if (token !== projectReqSeq || workbenchState.activeProjectId !== projectId) {
      return;
    }
    workbenchState.scenarioTree = tree;

    const flat = flattenTree(tree);
    const targetId =
      preferredScenarioId && flat.some((n) => n.scenario.scenario_id === preferredScenarioId)
        ? preferredScenarioId
        : flat[0]?.scenario.scenario_id ?? null;

    // 默认把根节点记作对比基准（当存在多工况时可一键对比）
    if (tree[0]) {
      workbenchState.baseScenarioId = tree[0].scenario.scenario_id;
    }

    if (targetId) {
      await selectScenario(targetId);
    } else {
      workbenchState.activeScenarioId = null;
      workbenchState.networkView = null;
      workbenchState.networkMeta = null;
      workbenchState.resultMeta = null;
      workbenchState.activeElementSeries = null;
      activeGeometry.value = null;
      activeGeometryIndex.value = null;
      activeMetricBuffers.value = null;
      workbenchState.activeCost = null;
    }
    if (token === projectReqSeq) await loadProjectGovernanceState(projectId);
  } catch (err) {
    if (token === projectReqSeq) {
      workbenchState.activeProjectId = prevProjectId;
      pushToast("err", `切换项目失败：${String(err)}`, 6000);
    }
  } finally {
    endLoading();
  }
}

export async function selectScenario(scenarioId: string): Promise<boolean> {
  workbenchState.runConfig.timeoutSeconds = null;
  const token = ++scenarioReqSeq;
  const capturedProjectId = workbenchState.activeProjectId;
  const capturedProjectToken = projectReqSeq;
  beginLoading();
  try {
    // Stage every fetch into local variables first; only commit once all succeed atomically
    // and both project & scenario request sequences still match.
    const check = () =>
      token === scenarioReqSeq &&
      capturedProjectToken === projectReqSeq &&
      workbenchState.activeProjectId === capturedProjectId;
    const [staged, cost] = await Promise.all([
      fetchScenarioBinaryDataStaged(scenarioId, capturedProjectId, check),
      hydroApi.getScenarioCost(scenarioId, workbenchState.runConfig.defaultSeries || null),
    ]);
    if (!staged || !check()) {
      return false;
    }

    // Atomic state commit for the target scenario
    workbenchState.activeScenarioId = scenarioId;
    workbenchState.optimizationResult = null;
    workbenchState.selectedCandidateId = null;
    workbenchState.activeRuleEvidence = null;
    workbenchState.activePatchPlan = null;
    workbenchState.activePatchPreview = null;
    workbenchState.reportPreview = null;
    workbenchState.lastExport = null;
    clearSelection();

    const engine = staged.meta?.engine ?? staged.legacyView?.engine;
    // 自动按学科匹配默认着色指标（在提交 buffer 前切换，确保首帧指标一致）
    if (engine === "swmm" && workbenchState.colorMode === "pressure") {
      workbenchState.colorMode = "fill_ratio";
    } else if (engine === "epanet" && workbenchState.colorMode === "fill_ratio") {
      workbenchState.colorMode = "pressure";
    }

    commitStagedScenarioData(staged);
    workbenchState.activeCost = cost;

    if (
      workbenchState.baseScenarioId &&
      workbenchState.baseScenarioId !== scenarioId
    ) {
      await refreshComparison();
    } else {
      workbenchState.comparison = null;
    }
    return check() && workbenchState.activeScenarioId === scenarioId;
  } catch (err) {
    if (token === scenarioReqSeq) {
      pushToast("err", `加载工况视图失败：${String(err)}`, 6000);
    }
    return false;
  } finally {
    endLoading();
  }
}

export async function importProject(params: {
  name: string;
  inpPath: string;
  scenarioType: string;
  notes?: string;
}): Promise<boolean> {
  beginLoading();
  try {
    const res = await hydroApi.createProjectFromInp(params);
    workbenchState.projects = await hydroApi.listProjects();
    await selectProject(res.project.project_id, res.root_scenario.scenario_id);
    pushToast("ok", `已导入项目「${res.project.name}」（${res.project.engine.toUpperCase()}）`);
    return true;
  } catch (err) {
    pushToast("err", `导入模型失败：${String(err)}`, 7000);
    return false;
  } finally {
    endLoading();
  }
}

export async function cancelCurrentRun(): Promise<void> {
  const run = workbenchState.busy.pendingRun;
  if (!run || run.cancelling || run.scenarioId !== workbenchState.activeScenarioId ||
      run.projectId !== workbenchState.activeProjectId) return;
  run.cancelling = true;
  try {
    if (await hydroApi.cancelScenarioRun(run.token)) return;
    if (workbenchState.busy.pendingRun === run)
      pushToast("warn", "未找到运行中的任务，请等待结果或重试取消");
  } catch (err) {
    if (workbenchState.busy.pendingRun === run)
      pushToast("err", `取消请求失败：${String(err)}`);
  }
  run.cancelling = false;
}

async function runBoundScenario(
  scenarioId: string,
  projectId: string,
  expectedProjectToken: number,
  expectedScenarioToken: number
): Promise<void> {
  if (
    expectedProjectToken !== projectReqSeq ||
    expectedScenarioToken !== scenarioReqSeq ||
    workbenchState.activeProjectId !== projectId ||
    workbenchState.activeScenarioId !== scenarioId
  ) {
    return;
  }
  const capturedProjectToken = expectedProjectToken;
  const capturedScenarioToken = expectedScenarioToken;

  if (workbenchState.busy.running) return;
  workbenchState.busy.running = true;
  try {
    const engine = workbenchState.networkMeta?.engine ?? workbenchState.networkView?.engine;
    const req: RunScenarioRequest = {
      pda:
        engine === "epanet" && workbenchState.runConfig.usePda
          ? { ...workbenchState.runConfig.pda }
          : null,
      capabilities: { ...workbenchState.runConfig.capabilities },
      default_series: workbenchState.runConfig.defaultSeries || null,
      force_rerun: workbenchState.runConfig.forceRerun,
      timeout_seconds: workbenchState.runConfig.timeoutSeconds,
    };
    workbenchState.runConfig.timeoutSeconds = null;
    const token = crypto.randomUUID();
    workbenchState.busy.pendingRun = { token, scenarioId, projectId, cancelling: false };
    const res = await hydroApi.runScenario(scenarioId, req, token);
    workbenchState.busy.pendingRun = null;

    // Re-check projectId + projectReqSeq AFTER awaiting listScenarioTree so delayed responses never pollute another project.
    if (capturedProjectToken === projectReqSeq && workbenchState.activeProjectId === projectId) {
      const freshTree = await hydroApi.listScenarioTree(projectId);
      if (capturedProjectToken === projectReqSeq && workbenchState.activeProjectId === projectId) {
        workbenchState.scenarioTree = freshTree;
      }
    }
    // Only refresh binary results when still on the exact same project & scenario generation.
    const stillSameScenario = () =>
      capturedProjectToken === projectReqSeq &&
      capturedScenarioToken === scenarioReqSeq &&
      workbenchState.activeProjectId === projectId &&
      workbenchState.activeScenarioId === scenarioId;
    if (stillSameScenario()) {
      const updated = await loadScenarioBinaryData(scenarioId, projectId, stillSameScenario);
      if (updated && stillSameScenario()) {
        workbenchState.activeCost = res.cost;
        workbenchState.reportPreview = null;
        workbenchState.rightTab = "audit";
      }
      if (
        stillSameScenario() &&
        workbenchState.baseScenarioId &&
        workbenchState.baseScenarioId !== scenarioId
      ) {
        await refreshComparison();
      }
    }

    const comp = res.evaluation.compliance.status;
    const exec = res.evaluation.execution.status;
    if (exec === "Cancelled") {
      pushToast("warn", "本次求解已取消");
    } else if (exec !== "Success") {
      pushToast("err", `求解未成功（${exec}）：${res.run.error_message ?? "请查看四轴审计详情"}`, 7000);
    } else if (comp === "Violation") {
      pushToast("warn", "求解完成，但存在工程合规违规项（详见右侧四轴审计看板）", 6000);
    } else if (comp === "Unknown") {
      pushToast("warn", "求解完成，部分规范因能力/数据边界为 UNKNOWN（已拒绝给出虚假通过）", 6000);
    } else {
      pushToast("ok", `求解完成，Run ID: ${res.run.run_id}`);
    }
  } catch (err) {
    pushToast("err", `调用求解器失败：${String(err)}`, 7000);
  } finally {
    workbenchState.busy.pendingRun = null;
    workbenchState.busy.running = false;
  }
}

export async function runActiveScenario(): Promise<void> {
  const scenarioId = workbenchState.activeScenarioId;
  const projectId = workbenchState.activeProjectId;
  if (!scenarioId || !projectId) return;
  await runBoundScenario(scenarioId, projectId, projectReqSeq, scenarioReqSeq);
}

/**
 * Post-commit binding for Phase 0D2 import & re-import (`0D2-P0-25`):
 * explicitly selects the committed `project_id` + `scenario_id` and delegates optional
 * auto-solve strictly through `runBoundScenario` with dual request-sequence guards.
 */
export async function handleImportCommitted(
  result: { project_id: string; scenario_id: string; object_count: number },
  autoRun: boolean
): Promise<boolean> {
  const targetProjectId = result.project_id;
  const targetScenarioId = result.scenario_id;
  try {
    workbenchState.projects = await hydroApi.listProjects();
    if (workbenchState.activeProjectId !== targetProjectId) {
      await selectProject(targetProjectId, targetScenarioId);
    } else {
      const capturedProjectToken = projectReqSeq;
      const freshTree = await hydroApi.listScenarioTree(targetProjectId);
      if (
        capturedProjectToken !== projectReqSeq ||
        workbenchState.activeProjectId !== targetProjectId
      ) {
        return false;
      }
      workbenchState.scenarioTree = freshTree;
      const switched = await selectScenario(targetScenarioId);
      if (!switched) {
        if (autoRun) {
          pushToast("warn", "导入工况已生成，但切换加载失败，未执行自动求解", 7000);
        }
        return false;
      }
    }

    const boundProjectToken = projectReqSeq;
    const boundScenarioToken = scenarioReqSeq;
    if (
      workbenchState.activeProjectId !== targetProjectId ||
      workbenchState.activeScenarioId !== targetScenarioId
    ) {
      if (autoRun) {
        pushToast("warn", "当前视图已切换至其他项目或工况，未对新导入工况执行自动求解", 7000);
      }
      return false;
    }

    pushToast("ok", `底图清洗已提交正式工况 ${targetScenarioId}（${result.object_count} 个对象）`);
    if (autoRun) {
      await runBoundScenario(
        targetScenarioId,
        targetProjectId,
        boundProjectToken,
        boundScenarioToken
      );
    }
    return true;
  } catch (err) {
    pushToast("err", `绑定导入工况失败：${String(err)}`, 7000);
    return false;
  }
}

export async function previewPatchPlan(plan: PatchPlan): Promise<PatchPreviewWithCost | null> {
  const scenarioId = workbenchState.activeScenarioId;
  if (!scenarioId) return null;
  const token = ++patchReqSeq;
  workbenchState.busy.previewingPatch = true;
  try {
    const res = await hydroApi.previewScenarioPatch({
      parentScenarioId: scenarioId,
      plan,
      defaultSeries: workbenchState.runConfig.defaultSeries || null,
    });
    if (token !== patchReqSeq || workbenchState.activeScenarioId !== scenarioId) {
      return null;
    }
    workbenchState.activePatchPlan = plan;
    workbenchState.activePatchPreview = res;
    pushToast(
      "info",
      `Patch 预览已冻结：命中 ${res.preview.resolved_element_ids.length} 个构件，共 ${res.preview.diffs.length} 处原文变更`
    );
    return res;
  } catch (err) {
    if (token === patchReqSeq) {
      pushToast("err", `Patch 预览失败：${String(err)}`, 7000);
    }
    return null;
  } finally {
    if (token === patchReqSeq) {
      workbenchState.busy.previewingPatch = false;
    }
  }
}

export async function commitPatchBranch(params: {
  name: string;
  scenarioType: string;
  notes: string;
  autoRun?: boolean;
}): Promise<boolean> {
  const parentId = workbenchState.activeScenarioId;
  const projectId = workbenchState.activeProjectId;
  const plan = workbenchState.activePatchPlan;
  const preview = workbenchState.activePatchPreview?.preview;
  if (!parentId || !projectId || !plan || !preview) {
    pushToast("warn", "请先生成并审阅冻结的 Patch 预览后再分叉提交");
    return false;
  }
  if (preview.diagnostics.some((d) => d.severity === "HardBlock")) {
    pushToast("err", "当前 Patch 预览包含硬性阻断（HardBlock），请先修正参数再提交");
    return false;
  }
  const capturedProjectToken = projectReqSeq;
  workbenchState.busy.branching = true;
  try {
    const created = await hydroApi.branchScenario({
      parentScenarioId: parentId,
      name: params.name,
      scenarioType: params.scenarioType,
      plan,
      preview,
      notes: params.notes,
    });
    if (capturedProjectToken === projectReqSeq && workbenchState.activeProjectId === projectId) {
      const freshTree = await hydroApi.listScenarioTree(projectId);
      if (capturedProjectToken === projectReqSeq && workbenchState.activeProjectId === projectId) {
        workbenchState.scenarioTree = freshTree;
        const createdId = created.scenario_id;
        // 自动把原父工况设为基准对比工况，方便分叉后立即对比
        workbenchState.baseScenarioId = parentId;
        const switched = await selectScenario(createdId);
        const switchScenarioToken = scenarioReqSeq;
        if (
          !switched ||
          capturedProjectToken !== projectReqSeq ||
          workbenchState.activeProjectId !== projectId ||
          workbenchState.activeScenarioId !== createdId
        ) {
          if (params.autoRun) {
            pushToast(
              "warn",
              `子工况「${created.name}」已创建，加载失败或当前视图已切换，未执行自动重算`,
              7000
            );
          } else {
            pushToast("warn", `子工况「${created.name}」已创建，但切换加载未完成`, 6000);
          }
          return true;
        }
        pushToast("ok", `已创建子工况「${created.name}」`);
        if (
          params.autoRun &&
          capturedProjectToken === projectReqSeq &&
          switchScenarioToken === scenarioReqSeq &&
          workbenchState.activeProjectId === projectId &&
          workbenchState.activeScenarioId === createdId
        ) {
          await runBoundScenario(createdId, projectId, capturedProjectToken, switchScenarioToken);
        }
      }
    }
    return true;
  } catch (err) {
    pushToast("err", `分叉工况失败：${String(err)}`, 7000);
    return false;
  } finally {
    workbenchState.busy.branching = false;
  }
}

export async function setBaseScenarioForCompare(scenarioId: string | null): Promise<void> {
  workbenchState.baseScenarioId = scenarioId;
  workbenchState.reportPreview = null;
  if (
    scenarioId &&
    workbenchState.activeScenarioId &&
    scenarioId !== workbenchState.activeScenarioId
  ) {
    await refreshComparison();
    workbenchState.bottomOpen = true;
    workbenchState.bottomTab = "comparison";
  } else {
    workbenchState.comparison = null;
  }
}

export async function refreshComparison(): Promise<void> {
  const baseId = workbenchState.baseScenarioId;
  const targetId = workbenchState.activeScenarioId;
  if (!baseId || !targetId || baseId === targetId) {
    workbenchState.comparison = null;
    return;
  }
  const token = ++comparisonReqSeq;
  workbenchState.busy.comparing = true;
  try {
    const res = await hydroApi.compareScenarios({
      baseScenarioId: baseId,
      targetScenarioId: targetId,
      defaultSeries: workbenchState.runConfig.defaultSeries || null,
    });
    if (
      token !== comparisonReqSeq ||
      workbenchState.baseScenarioId !== baseId ||
      workbenchState.activeScenarioId !== targetId
    ) {
      return;
    }
    workbenchState.comparison = res;
  } catch (err) {
    if (token === comparisonReqSeq) {
      workbenchState.comparison = null;
      pushToast("err", `工况对比计算失败：${String(err)}`, 6000);
    }
  } finally {
    if (token === comparisonReqSeq) {
      workbenchState.busy.comparing = false;
    }
  }
}

export async function loadReportPreview(params?: {
  reportTitle?: string;
  authorNote?: string;
}): Promise<boolean> {
  const scenarioId = workbenchState.activeScenarioId;
  if (!scenarioId) return false;
  const baseId =
    workbenchState.baseScenarioId && workbenchState.baseScenarioId !== scenarioId
      ? workbenchState.baseScenarioId
      : null;
  const token = ++reportReqSeq;
  workbenchState.busy.previewingReport = true;
  try {
    const res = await hydroApi.previewReport({
      targetScenarioId: scenarioId,
      baseScenarioId: baseId,
      reportTitle: params?.reportTitle ?? null,
      authorNote: params?.authorNote ?? null,
      defaultSeries: workbenchState.runConfig.defaultSeries || null,
    });
    if (token !== reportReqSeq || workbenchState.activeScenarioId !== scenarioId) {
      return false;
    }
    workbenchState.reportPreview = res;
    workbenchState.bottomOpen = true;
    workbenchState.bottomTab = "report";
    return true;
  } catch (err) {
    if (token === reportReqSeq) {
      pushToast("err", `生成报告预览失败：${String(err)}`, 7000);
    }
    return false;
  } finally {
    if (token === reportReqSeq) {
      workbenchState.busy.previewingReport = false;
    }
  }
}

export async function exportReport(params: {
  format: ExportReportResponse["format"];
  reportTitle?: string;
  authorNote?: string;
  outputPath?: string | null;
}): Promise<ExportReportResponse | null> {
  const scenarioId = workbenchState.activeScenarioId;
  if (!scenarioId || workbenchState.busy.exportingReport) return null;
  const baseId =
    workbenchState.baseScenarioId && workbenchState.baseScenarioId !== scenarioId
      ? workbenchState.baseScenarioId
      : null;
  const label = params.format === "pdf" ? "PDF" : "Word";
  const run = activeTreeNode.value?.latest_run;
  if (!run || run.status !== "success" || workbenchState.busy.running) {
    pushToast("warn", "请先完成当前工况的有效求解。");
    return null;
  }
  if (params.outputPath && !params.outputPath.toLowerCase().endsWith("." + params.format)) {
    pushToast("warn", "保存路径须以 ." + params.format + " 结尾。");
    return null;
  }
  workbenchState.lastExport = null;
  workbenchState.busy.exportingReport = true;
  try {
    const res = await hydroApi.exportReport({
      format: params.format,
      targetScenarioId: scenarioId,
      baseScenarioId: baseId,
      reportTitle: params.reportTitle ?? null,
      authorNote: params.authorNote ?? null,
      defaultSeries: workbenchState.runConfig.defaultSeries || null,
      outputPath: params.outputPath ?? null,
    });
    if (workbenchState.activeScenarioId === scenarioId && activeTreeNode.value?.latest_run?.run_id === run.run_id) {
      workbenchState.lastExport = res;
    }
    pushToast("ok", `${label} 计算书已保存到 ${res.path}`, 7000);
    return res;
  } catch (err) {
    pushToast("err", `导出 ${label} 计算书失败，${String(err)}`, 7000);
    return null;
  } finally {
    workbenchState.busy.exportingReport = false;
  }
}

// 当顶部默认计价管材系列变更时，同步刷新造价/对比并失效过时的 Patch 与报告预览
watch(
  () => workbenchState.runConfig.defaultSeries,
  async () => {
    const scenarioId = workbenchState.activeScenarioId;
    if (!scenarioId || !workbenchState.tauriAvailable) return;
    workbenchState.activePatchPreview = null;
    workbenchState.reportPreview = null;
    try {
      const cost = await hydroApi.getScenarioCost(
        scenarioId,
        workbenchState.runConfig.defaultSeries || null
      );
      if (workbenchState.activeScenarioId === scenarioId) {
        workbenchState.activeCost = cost;
      }
      if (workbenchState.baseScenarioId && workbenchState.baseScenarioId !== scenarioId) {
        await refreshComparison();
      }
    } catch (err) {
      pushToast("err", `刷新管材造价失败：${String(err)}`, 5000);
    }
  }
);

// ---------------------------------------------------------------------------
// 0C9–0C11 Actions: Server Sync, Optimization, Constraints, Evidence & Copilot
// ---------------------------------------------------------------------------

export async function manualSyncEvents(): Promise<void> {
  if (!workbenchState.tauriAvailable) return;
  workbenchState.busy.syncingEvents = true;
  try {
    workbenchState.serverStatus = await hydroApi.getServerStatus();
    const events = await hydroApi.syncEventsSince(workbenchState.lastEventId);
    for (const ev of events) {
      if (ev.event_id > workbenchState.lastEventId) {
        workbenchState.lastEventId = ev.event_id;
      }
      workbenchState.recentEvents.unshift(ev);
    }
    if (workbenchState.recentEvents.length > 40) {
      workbenchState.recentEvents.length = 40;
    }
    workbenchState.projects = await hydroApi.listProjects();
    if (workbenchState.activeProjectId) {
      await refreshLiveProject(workbenchState.activeProjectId);
    }
    pushToast(
      "info",
      events.length > 0
        ? `已从独立主服务补拉 ${events.length} 条持久化事件（当前序号 #${workbenchState.lastEventId}）`
        : `主服务事件已最新（序号 #${workbenchState.lastEventId}）`
    );
  } catch (err) {
    pushToast("err", `补拉主服务事件失败：${String(err)}`, 6000);
  } finally {
    workbenchState.busy.syncingEvents = false;
  }
}

export async function loadProjectGovernanceState(projectId: string): Promise<void> {
  if (!workbenchState.tauriAvailable || !projectId) return;
  try {
    const [constraints, patches, memory] = await Promise.all([
      hydroApi.getProjectConstraints(projectId),
      hydroApi.listPendingAiPatches(projectId),
      hydroApi.listProjectMemory(projectId),
    ]);
    if (workbenchState.activeProjectId !== projectId) return;
    if (workbenchState.optimizationResult && workbenchState.optimizationResult.constraint_revision !== constraints.revision) {
      workbenchState.optimizationResult = null;
      workbenchState.selectedCandidateId = null;
    }
    workbenchState.constraintsState = constraints;
    workbenchState.pendingAiPatches = patches.patches ?? [];
    workbenchState.projectMemory = memory;
  } catch {
    // Non-blocking governance load
  }
}

export async function runDeterministicOptimization(params: {
  candidateLinkIds: string[];
  diameterSteps: number[];
  includePairwise: boolean;
  maxCandidates: number;
  maxCostDeltaCny: number | null;
}): Promise<OptimizationResult | null> {
  const scenarioId = workbenchState.activeScenarioId;
  if (!scenarioId) return null;
  workbenchState.busy.optimizing = true;
  try {
    const req: OptimizationRequest = {
      base_scenario_id: scenarioId,
      candidate_link_ids: params.candidateLinkIds,
      diameter_steps: params.diameterSteps.length > 0 ? params.diameterSteps : [1, 2],
      pipe_series: workbenchState.runConfig.defaultSeries || null,
      include_pairwise: params.includePairwise,
      budget: {
        max_candidates: Math.max(1, params.maxCandidates),
        max_cost_delta_cny: params.maxCostDeltaCny,
        max_output_bytes: null,
      },
      capabilities: { ...workbenchState.runConfig.capabilities },
      pda:
        (workbenchState.networkMeta?.engine ?? workbenchState.networkView?.engine) === "epanet" &&
        workbenchState.runConfig.usePda
          ? { ...workbenchState.runConfig.pda }
          : null,
      force_rerun: false,
    };
    const res = await hydroApi.optimizeScenario(req);
    if (res.project_id !== workbenchState.activeProjectId ||
        res.base_scenario_id !== workbenchState.activeScenarioId) return null;
    workbenchState.optimizationResult = res;
    workbenchState.selectedCandidateId = res.pareto_front[0]?.candidate_id ?? null;
    workbenchState.bottomOpen = true;
    workbenchState.bottomTab = "pareto";
    pushToast(
      "ok",
      `确定性寻优完成：实测 ${res.evaluated.length} 组，帕累托前沿 ${res.pareto_front.length} 组，硬约束/预算拦截 ${res.rejected.length} 组（修订 #${res.constraint_revision}）`,
      6000
    );
    return res;
  } catch (err) {
    pushToast("err", `确定性寻优失败：${String(err)}`, 7000);
    return null;
  } finally {
    workbenchState.busy.optimizing = false;
  }
}

export async function loadCandidateIntoPatchPreview(candidate: CandidateEvaluation): Promise<void> {
  const result = workbenchState.optimizationResult;
  if (!result || result.project_id !== workbenchState.activeProjectId ||
      result.base_scenario_id !== workbenchState.activeScenarioId ||
      !result.evaluated.some((c) => c.candidate_id === candidate.candidate_id && c.patch_hash === candidate.patch_hash)) return;
  workbenchState.selectedCandidateId = candidate.candidate_id;
  const preview = await previewPatchPlan(candidate.plan);
  if (preview) {
    const linkIndex = activeGeometryIndex.value?.linkIdToIndex;
    const hitLinks = preview.preview.resolved_element_ids.filter((id) =>
      linkIndex ? linkIndex.has(id) : (workbenchState.networkView?.links ?? []).some((l) => l.id === id)
    );
    if (hitLinks.length > 0) {
      workbenchState.selectedLinkIds = hitLinks;
      workbenchState.selectedNodeIds = [];
    }
    workbenchState.rightTab = "patch";
  }
}

export function highlightElementsOnMap(elementIds: string[]): void {
  const idx = activeGeometryIndex.value;
  if (idx) {
    workbenchState.selectedLinkIds = elementIds.filter((id) => idx.linkIdToIndex.has(id));
    workbenchState.selectedNodeIds = elementIds.filter((id) => idx.nodeIdToIndex.has(id));
    return;
  }
  const view = workbenchState.networkView;
  if (!view) return;
  const linkSet = new Set(view.links.map((l) => l.id));
  const nodeSet = new Set(view.nodes.map((n) => n.id));
  workbenchState.selectedLinkIds = elementIds.filter((id) => linkSet.has(id));
  workbenchState.selectedNodeIds = elementIds.filter((id) => nodeSet.has(id));
}

export async function loadRuleEvidence(ruleId: string): Promise<void> {
  const projectId = workbenchState.activeProjectId;
  const runId = activeTreeNode.value?.latest_run?.run_id;
  if (!projectId || !runId) return;
  workbenchState.busy.loadingEvidence = true;
  try {
    const evidence = await hydroApi.resolveRunRuleEvidence(projectId, runId, ruleId);
    if (workbenchState.activeProjectId === projectId && activeTreeNode.value?.latest_run?.run_id === runId) {
      workbenchState.activeRuleEvidence = evidence;
    }
  } catch (err) {
    pushToast("err", `查询规范证据失败：${String(err)}`, 6000);
  } finally {
    workbenchState.busy.loadingEvidence = false;
  }
}

export async function searchStandardsQuery(req: StandardsSearchRequest): Promise<void> {
  workbenchState.busy.searchingStandards = true;
  try {
    workbenchState.standardsResponse = await hydroApi.searchStandards(req);
  } catch (err) {
    pushToast("err", `规范检索失败：${String(err)}`, 6000);
  } finally {
    workbenchState.busy.searchingStandards = false;
  }
}

export async function installSampleStandardsPack(): Promise<void> {
  workbenchState.busy.searchingStandards = true;
  try {
    const status = await hydroApi.installSampleStandardsPack();
    workbenchState.serverStatus = await hydroApi.getServerStatus();
    pushToast("ok", `离线样本规范知识包已安装：${status.manifest?.pack_version ?? status.status}`, 5000);
    if (workbenchState.activeRuleEvidence) {
      await loadRuleEvidence(workbenchState.activeRuleEvidence.rule_id);
    }
  } catch (err) {
    pushToast("err", `安装样本知识包失败：${String(err)}`, 6000);
  } finally {
    workbenchState.busy.searchingStandards = false;
  }
}

export async function confirmHardConstraint(constraint: ProjectConstraint): Promise<boolean> {
  workbenchState.busy.updatingConstraints = true;
  try {
    await hydroApi.confirmProjectConstraint(constraint.project_id, constraint);
    await loadProjectGovernanceState(constraint.project_id);
    workbenchState.activePatchPreview = null;
    pushToast("ok", `已显式确认项目硬约束「${constraint.constraint_id}」（旧预览已自动失效）`, 6000);
    return true;
  } catch (err) {
    pushToast("err", `确认硬约束失败：${String(err)}`, 7000);
    return false;
  } finally {
    workbenchState.busy.updatingConstraints = false;
  }
}

export async function revokeHardConstraint(constraintId: string): Promise<void> {
  const projectId = workbenchState.activeProjectId;
  if (!projectId) return;
  workbenchState.busy.updatingConstraints = true;
  try {
    await hydroApi.revokeProjectConstraint(projectId, constraintId);
    await loadProjectGovernanceState(projectId);
    workbenchState.activePatchPreview = null;
    pushToast("warn", `已撤销项目硬约束「${constraintId}」（已记录审计修订）`, 5000);
  } catch (err) {
    pushToast("err", `撤销硬约束失败：${String(err)}`, 6000);
  } finally {
    workbenchState.busy.updatingConstraints = false;
  }
}

export async function approvePendingAiPatch(handle: string): Promise<void> {
  const projectId = workbenchState.activeProjectId;
  if (!projectId) return;
  workbenchState.busy.reviewingPatch = true;
  try {
    await hydroApi.approveAiPatch(projectId, handle);
    await loadProjectGovernanceState(projectId);
    pushToast("ok", `已批准 AI 变更句柄 ${handle.slice(0, 10)}…（可由操作端执行提交）`, 5000);
  } catch (err) {
    pushToast("err", `批准 AI 变更失败：${String(err)}`, 6000);
  } finally {
    workbenchState.busy.reviewingPatch = false;
  }
}

export async function rejectPendingAiPatch(handle: string): Promise<void> {
  const projectId = workbenchState.activeProjectId;
  if (!projectId) return;
  workbenchState.busy.reviewingPatch = true;
  try {
    await hydroApi.rejectAiPatch(projectId, handle);
    await loadProjectGovernanceState(projectId);
    pushToast("info", `已驳回 AI 变更句柄 ${handle.slice(0, 10)}…（仅记录审计，不会自动升级硬约束）`, 5000);
  } catch (err) {
    pushToast("err", `驳回 AI 变更失败：${String(err)}`, 6000);
  } finally {
    workbenchState.busy.reviewingPatch = false;
  }
}

export async function reviewMemoryItem(params: {
  memoryId: string;
  decision: "approved" | "rejected";
  reviewerNote?: string;
  constraint?: ProjectConstraint | null;
}): Promise<void> {
  const projectId = workbenchState.activeProjectId;
  if (!projectId) return;
  workbenchState.busy.updatingConstraints = true;
  try {
    await hydroApi.reviewProjectMemory({
      projectId,
      memoryId: params.memoryId,
      decision: params.decision,
      reviewerNote: params.reviewerNote ?? null,
      constraint: params.constraint ?? null,
    });
    await loadProjectGovernanceState(projectId);
    pushToast(
      params.decision === "approved" ? "ok" : "info",
      params.decision === "approved" ? "已批准项目记忆/提案" : "已驳回项目提案"
    );
  } catch (err) {
    pushToast("err", `审阅项目提案失败：${String(err)}`, 6000);
  } finally {
    workbenchState.busy.updatingConstraints = false;
  }
}
