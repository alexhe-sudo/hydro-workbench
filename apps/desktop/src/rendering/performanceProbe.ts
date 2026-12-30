export interface PerformanceSnapshot {
  geometryBytes: number;
  geometryIpcMs: number | null;
  geometryDecodeMs: number | null;
  gpuStaticUploadMs: number | null;
  firstFrameMs: number | null;
  sliceIpcMs: number | null;
  sliceDecodeMs: number | null;
  gpuDynamicUploadMs: number | null;
  geojsonRebuildCount: number;
  staticBufferRebuildCount: number;
  dynamicBufferUploadCount: number;
  renderedFrames: number;
  effectiveMetricFrames: number;
  fps: number;
  frameIntervalP50Ms: number | null;
  frameIntervalP95Ms: number | null;
  gpuAllocatedBytes: number;
  sliceCacheBytes: number;
  jsHeapUsedBytes: number | null;
  nodeCount: number;
  linkCount: number;
  viewport: [number, number];
  devicePixelRatio: number;
}

class HydroPerformanceProbe {
  private geometryBytes = 0;
  private geometryIpcMs: number | null = null;
  private geometryDecodeMs: number | null = null;
  private gpuStaticUploadMs: number | null = null;
  private firstFrameMs: number | null = null;
  private loadStartedAt: number | null = null;
  private awaitingFirstFrame = false;

  private sliceIpcMs: number | null = null;
  private sliceDecodeMs: number | null = null;
  private gpuDynamicUploadMs: number | null = null;

  private geojsonRebuildCount = 0;
  private staticBufferRebuildCount = 0;
  private dynamicBufferUploadCount = 0;
  private renderedFrames = 0;
  private effectiveMetricFrames = 0;

  private gpuAllocatedBytes = 0;
  private sliceCacheBytes = 0;
  private nodeCount = 0;
  private linkCount = 0;

  private readonly frameIntervals: number[] = [];
  private lastRenderTs: number | null = null;

  beginScenarioLoad(): void {
    this.loadStartedAt = performance.now();
    this.awaitingFirstFrame = true;
    this.firstFrameMs = null;
  }

  recordGeometryLoad(bytes: number, ipcMs: number, decodeMs: number, nodes: number, links: number): void {
    this.geometryBytes = bytes;
    this.geometryIpcMs = Number(ipcMs.toFixed(2));
    this.geometryDecodeMs = Number(decodeMs.toFixed(2));
    this.nodeCount = nodes;
    this.linkCount = links;
  }

  recordStaticGpuUpload(uploadMs: number, allocatedBytes: number): void {
    this.gpuStaticUploadMs = Number(uploadMs.toFixed(2));
    this.gpuAllocatedBytes = allocatedBytes;
    this.staticBufferRebuildCount += 1;
  }

  recordSliceLoad(ipcMs: number, decodeMs: number, cacheBytes: number): void {
    this.sliceIpcMs = Number(ipcMs.toFixed(2));
    this.sliceDecodeMs = Number(decodeMs.toFixed(2));
    this.sliceCacheBytes = cacheBytes;
  }

  recordDynamicGpuUpload(uploadMs: number, isNewMetricFrame: boolean): void {
    this.gpuDynamicUploadMs = Number(uploadMs.toFixed(2));
    this.dynamicBufferUploadCount += 1;
    if (isNewMetricFrame) {
      this.effectiveMetricFrames += 1;
    }
  }

  get renderedFrameCount(): number {
    return this.renderedFrames;
  }

  recordRenderedFrame(): void {
    const now = performance.now();
    this.renderedFrames += 1;
    if (this.awaitingFirstFrame && this.loadStartedAt !== null) {
      this.firstFrameMs = Number((now - this.loadStartedAt).toFixed(2));
      this.awaitingFirstFrame = false;
    }
    if (this.lastRenderTs !== null) {
      const dt = now - this.lastRenderTs;
      if (dt > 0 && dt < 2000) {
        this.frameIntervals.push(dt);
        if (this.frameIntervals.length > 240) {
          this.frameIntervals.shift();
        }
      }
    }
    this.lastRenderTs = now;
  }

  resetPlaybackCounters(): void {
    this.geojsonRebuildCount = 0;
    this.staticBufferRebuildCount = 0;
    this.dynamicBufferUploadCount = 0;
    this.renderedFrames = 0;
    this.effectiveMetricFrames = 0;
    this.frameIntervals.length = 0;
    this.lastRenderTs = null;
  }

  snapshot(): PerformanceSnapshot {
    const sorted = [...this.frameIntervals].sort((a, b) => a - b);
    const pct = (q: number): number | null => {
      if (sorted.length === 0) return null;
      const idx = Math.min(sorted.length - 1, Math.floor((sorted.length - 1) * q));
      return Number(sorted[idx].toFixed(2));
    };
    const avgDt =
      this.frameIntervals.length > 0
        ? this.frameIntervals.reduce((a, b) => a + b, 0) / this.frameIntervals.length
        : 0;
    const mem = (performance as Performance & { memory?: { usedJSHeapSize?: number } }).memory;
    return {
      geometryBytes: this.geometryBytes,
      geometryIpcMs: this.geometryIpcMs,
      geometryDecodeMs: this.geometryDecodeMs,
      gpuStaticUploadMs: this.gpuStaticUploadMs,
      firstFrameMs: this.firstFrameMs,
      sliceIpcMs: this.sliceIpcMs,
      sliceDecodeMs: this.sliceDecodeMs,
      gpuDynamicUploadMs: this.gpuDynamicUploadMs,
      geojsonRebuildCount: this.geojsonRebuildCount,
      staticBufferRebuildCount: this.staticBufferRebuildCount,
      dynamicBufferUploadCount: this.dynamicBufferUploadCount,
      renderedFrames: this.renderedFrames,
      effectiveMetricFrames: this.effectiveMetricFrames,
      fps: avgDt > 0 ? Number((1000 / avgDt).toFixed(1)) : 0,
      frameIntervalP50Ms: pct(0.5),
      frameIntervalP95Ms: pct(0.95),
      gpuAllocatedBytes: this.gpuAllocatedBytes,
      sliceCacheBytes: this.sliceCacheBytes,
      jsHeapUsedBytes: typeof mem?.usedJSHeapSize === "number" ? mem.usedJSHeapSize : null,
      nodeCount: this.nodeCount,
      linkCount: this.linkCount,
      viewport: [
        typeof window !== "undefined" ? window.innerWidth : 0,
        typeof window !== "undefined" ? window.innerHeight : 0,
      ],
      devicePixelRatio: typeof window !== "undefined" ? window.devicePixelRatio || 1 : 1,
    };
  }
}

export const performanceProbe = new HydroPerformanceProbe();

if (typeof window !== "undefined") {
  (window as unknown as Record<string, unknown>).__HYDRO_PERF__ = {
    snapshot: () => performanceProbe.snapshot(),
    resetPlaybackCounters: () => performanceProbe.resetPlaybackCounters(),
  };
}
