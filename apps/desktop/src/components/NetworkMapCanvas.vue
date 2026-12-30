<script setup lang="ts">
import { ref, computed, watch, onMounted, onBeforeUnmount } from "vue";
import maplibregl from "maplibre-gl";
import "maplibre-gl/dist/maplibre-gl.css";
import {
  MousePointer2,
  SquareDashedMousePointer,
  Maximize2,
  Tag,
  Eraser,
  Compass,
  Info,
} from "lucide-vue-next";
import {
  workbenchState,
  playbackState,
  activeGeometry,
  activeGeometryIndex,
  activeMetricBuffers,
  lookupNodeDetails,
  lookupLinkDetails,
  refreshMetricBuffersForColorMode,
  disposeDecoderWorker,
  setSelection,
  clearSelection,
} from "../stores/workbench";
import { HydroNetworkLayer } from "../rendering/HydroNetworkLayer";
import { SpatialPickIndex } from "../rendering/picking";
import TimelinePlayer from "./TimelinePlayer.vue";
import type { MapColorMode } from "../types/hydro";
import { formatNumber } from "../types/hydro";

interface GridGeoFeature {
  type: "Feature";
  properties: Record<string, never>;
  geometry: { type: "LineString"; coordinates: [number, number][] };
}

interface GridGeoCollection {
  type: "FeatureCollection";
  features: GridGeoFeature[];
}

const mapContainer = ref<HTMLDivElement | null>(null);
let map: maplibregl.Map | null = null;
let mapLoaded = false;
let hydroLayer: HydroNetworkLayer | null = null;
let pickIndex: SpatialPickIndex | null = null;
let lastGridGeomHash: string | null = null;

const showLabels = ref(true);
const hoverInfo = ref<{
  x: number;
  y: number;
  kind: "node" | "link";
  node?: ReturnType<typeof lookupNodeDetails>;
  link?: ReturnType<typeof lookupLinkDetails>;
} | null>(null);

// Marquee box selection state
const boxRect = ref<{ left: number; top: number; width: number; height: number } | null>(null);
let boxStart: { x: number; y: number } | null = null;

const activeMeta = computed(() => workbenchState.networkMeta);
const isSwmm = computed(() => activeMeta.value?.engine === "swmm");
const showingReport = computed(() => playbackState.displayedMode === "report_playback");
const extremeSourceLabel = computed(() => {
  if (!workbenchState.resultMeta) return null;
  if (workbenchState.colorMode === "diameter") return "管径为静态属性";
  return showingReport.value ? "报告时刻值 · 仅供回放" : "求解器内部步极值";
});

const colorModeOptions = computed<{ value: MapColorMode; label: string }[]>(() =>
  isSwmm.value
    ? [
        { value: "fill_ratio", label: "管段充满度 (h/D)" },
        { value: "velocity", label: "管段流速 (m/s)" },
        { value: "diameter", label: "管径分布 (DN)" },
      ]
    : [
        { value: "pressure", label: "节点压力 (MPa)" },
        { value: "velocity", label: "管段流速 (m/s)" },
        { value: "diameter", label: "管径分布 (DN)" },
      ]
);

const legendItems = computed(() => {
  const mode = workbenchState.colorMode;
  if (mode === "pressure") {
    return {
      title: showingReport.value ? "当前节点压力 (MPa)" : "节点最小服务压力 (MPa)",
      note: "参考 GB 55026 ≥0.14 MPa / GB 50013 ≤0.60 MPa",
      stops: [
        { color: "#d63638", label: "< 0.00 (负压)" },
        { color: "#ea7c1d", label: "0.00 ~ 0.14 (欠压)" },
        { color: "#1d9a6c", label: "0.14 ~ 0.45 (理想)" },
        { color: "#1d74b8", label: "0.45 ~ 0.60 (偏高)" },
        { color: "#7b3fa0", label: "> 0.60 (超压)" },
        { color: "#7b8fa3", label: "未运行 / 水源" },
      ],
    };
  }
  if (mode === "fill_ratio") {
    return {
      title: showingReport.value ? "当前管段充满度 (h/D)" : "管段最大充满度 (h/D)",
      note: "水深与满管水深之比",
      stops: [
        { color: "#1d9a6c", label: "≤ 0.55 (宽裕)" },
        { color: "#2b7ec1", label: "0.55 ~ 0.75 (常规)" },
        { color: "#ea7c1d", label: "0.75 ~ 0.95 (临近满管)" },
        { color: "#d63638", label: "> 0.95 (满管/超载)" },
        { color: "#8a9bae", label: "未运行 / 非圆管" },
      ],
    };
  }
  if (mode === "velocity") {
    return {
      title: showingReport.value ? "当前管段流速 (m/s)" : "管段最大流速 (m/s)",
      note: "给水建议 ≤2.5 m/s，排水关注淤积与冲刷",
      stops: [
        { color: "#2b7ec1", label: "< 0.6 (低速)" },
        { color: "#1d9a6c", label: "0.6 ~ 1.8 (经济流速)" },
        { color: "#ea7c1d", label: "1.8 ~ 2.5 (偏高)" },
        { color: "#d63638", label: "> 2.5 (超速告警)" },
        { color: "#8a9bae", label: "未运行" },
      ],
    };
  }
  return {
    title: "管段公称直径 / 内径 (mm)",
    note: "线宽同步按管径比例分级展示",
    stops: [
      { color: "#5e81ac", label: "≤ 150 mm" },
      { color: "#2e7ab8", label: "150 ~ 300 mm" },
      { color: "#0e8f8a", label: "300 ~ 600 mm" },
      { color: "#145388", label: "600 ~ 1000 mm" },
      { color: "#1a2f4b", label: "> 1000 mm" },
    ],
  };
});

function buildGridGeoJson(bounds: [[number, number], [number, number]]): GridGeoCollection {
  const [[minX, minY], [maxX, maxY]] = bounds;
  const spanX = Math.max(maxX - minX, 0.01);
  const spanY = Math.max(maxY - minY, 0.01);
  const padX = spanX * 0.45;
  const padY = spanY * 0.45;
  const x0 = minX - padX;
  const x1 = maxX + padX;
  const y0 = minY - padY;
  const y1 = maxY + padY;
  const steps = 12;
  const features: GridGeoFeature[] = [];
  for (let i = 0; i <= steps; i++) {
    const x = x0 + ((x1 - x0) * i) / steps;
    features.push({
      type: "Feature",
      properties: {},
      geometry: { type: "LineString", coordinates: [[x, y0], [x, y1]] },
    });
    const y = y0 + ((y1 - y0) * i) / steps;
    features.push({
      type: "Feature",
      properties: {},
      geometry: { type: "LineString", coordinates: [[x0, y], [x1, y]] },
    });
  }
  return { type: "FeatureCollection", features };
}

function syncStaticGeometry(shouldFit = false): void {
  if (!map || !mapLoaded || !hydroLayer) return;
  const geom = activeGeometry.value;
  hydroLayer.setGeometry(geom);
  hydroLayer.setColorMode(workbenchState.colorMode, Boolean(workbenchState.resultMeta));

  if (!geom) {
    pickIndex = null;
    lastGridGeomHash = null;
    const gridSrc = map.getSource("hydro-grid") as maplibregl.GeoJSONSource | undefined;
    if (gridSrc) gridSrc.setData({ type: "FeatureCollection", features: [] });
    return;
  }

  if (lastGridGeomHash !== geom.meta.geometry_hash) {
    pickIndex = new SpatialPickIndex(geom);
    lastGridGeomHash = geom.meta.geometry_hash;
    const gridSrc = map.getSource("hydro-grid") as maplibregl.GeoJSONSource | undefined;
    if (gridSrc) gridSrc.setData(buildGridGeoJson(geom.meta.bounds));
    if (shouldFit) fitToNetwork();
  }
}

function syncDynamicMetrics(): void {
  if (!hydroLayer) return;
  const buf = activeMetricBuffers.value;
  if (!buf) return;
  hydroLayer.updateNodeMetric(buf.nodeValues, buf.nodeValid, true, buf.nodeFlooding);
  hydroLayer.updateLinkMetric(buf.linkValues, buf.linkValid, false);
}

function syncHighlights(): void {
  if (!hydroLayer) return;
  const idx = activeGeometryIndex.value;
  if (!idx) return;
  const selNodes: number[] = [];
  for (const id of workbenchState.selectedNodeIds) {
    const i = idx.nodeIdToIndex.get(id);
    if (i !== undefined) selNodes.push(i);
  }
  const selLinks: number[] = [];
  for (const id of workbenchState.selectedLinkIds) {
    const i = idx.linkIdToIndex.get(id);
    if (i !== undefined) selLinks.push(i);
  }
  const summary = workbenchState.resultMeta?.summary;
  const extNode = summary?.extreme_node_id ? (idx.nodeIdToIndex.get(summary.extreme_node_id) ?? null) : null;
  const extLink = summary?.extreme_link_id ? (idx.linkIdToIndex.get(summary.extreme_link_id) ?? null) : null;
  hydroLayer.updateHighlights(selNodes, selLinks, extNode, extLink);
}

function fitToNetwork(): void {
  const bounds = activeGeometry.value?.meta.bounds ?? activeMeta.value?.bounds;
  if (!map || !bounds) return;
  const [[rawMinX, rawMinY], [rawMaxX, rawMaxY]] = bounds;
  if (
    !Number.isFinite(rawMinX) ||
    !Number.isFinite(rawMinY) ||
    !Number.isFinite(rawMaxX) ||
    !Number.isFinite(rawMaxY)
  ) {
    return;
  }
  const minX = Math.max(-180, Math.min(180, rawMinX));
  const maxX = Math.max(-180, Math.min(180, rawMaxX));
  const minY = Math.max(-85, Math.min(85, rawMinY));
  const maxY = Math.max(-85, Math.min(85, rawMaxY));
  const rect = mapContainer.value?.getBoundingClientRect();
  const minDim = rect ? Math.min(rect.width, rect.height) : 320;
  const padding = Math.max(12, Math.min(64, Math.floor(minDim * 0.18)));
  try {
    map.fitBounds(
      [
        [minX, minY],
        [maxX, maxY],
      ],
      { padding, duration: 360, maxZoom: 16.5 }
    );
  } catch {
    // 忽略容器折叠等极端状态下的 fitBounds 边界异常
  }
}

function toggleLabels(): void {
  showLabels.value = !showLabels.value;
}

let suppressNextClick = false;

// Mouse box selection handlers on overlay wrapper
function onPointerDown(e: MouseEvent): void {
  if (!map) return;
  if (e.target !== map.getCanvas()) return;
  const boxActive = workbenchState.interactionMode === "box" || e.shiftKey;
  if (!boxActive || e.button !== 0) return;
  const container = mapContainer.value;
  if (!container) return;
  const rect = container.getBoundingClientRect();
  boxStart = { x: e.clientX - rect.left, y: e.clientY - rect.top };
  boxRect.value = { left: boxStart.x, top: boxStart.y, width: 0, height: 0 };
  map.dragPan.disable();
  e.preventDefault();
}

function onPointerMove(e: MouseEvent): void {
  if (!boxStart || !mapContainer.value) return;
  const rect = mapContainer.value.getBoundingClientRect();
  const x = Math.max(0, Math.min(rect.width, e.clientX - rect.left));
  const y = Math.max(0, Math.min(rect.height, e.clientY - rect.top));
  boxRect.value = {
    left: Math.min(boxStart.x, x),
    top: Math.min(boxStart.y, y),
    width: Math.abs(x - boxStart.x),
    height: Math.abs(y - boxStart.y),
  };
}

function onPointerUp(): void {
  if (!boxStart || !boxRect.value || !map) return;
  const { left, top, width, height } = boxRect.value;
  boxStart = null;
  boxRect.value = null;
  if (workbenchState.interactionMode !== "box") {
    map.dragPan.enable();
  }

  if (width < 6 && height < 6) return;
  suppressNextClick = true;
  if (!pickIndex || !activeGeometryIndex.value) return;
  const { nodeIndices, linkIndices } = pickIndex.pickBox(
    left,
    top,
    left + width,
    top + height,
    map
  );
  const idx = activeGeometryIndex.value;
  const nodeIds = nodeIndices.map((i) => idx.nodeIds[i]);
  const linkIds = linkIndices.map((i) => idx.linkIds[i]);
  setSelection(nodeIds, linkIds);
  if (nodeIds.length > 0 || linkIds.length > 0) {
    workbenchState.rightTab = "patch";
  }
}

onMounted(() => {
  if (!mapContainer.value) return;
  map = new maplibregl.Map({
    container: mapContainer.value,
    style: {
      version: 8,
      sources: {},
      layers: [
        {
          id: "bg",
          type: "background",
          paint: { "background-color": "#f3f6fa" },
        },
      ],
    },
    center: [0, 0],
    zoom: 11,
    boxZoom: false,
    attributionControl: false,
  });

  map.addControl(new maplibregl.NavigationControl({ showCompass: false }), "bottom-right");

  const canvas = map.getCanvas();
  canvas.addEventListener("webglcontextlost", (ev) => {
    ev.preventDefault();
  });
  canvas.addEventListener("webglcontextrestored", () => {
    if (!map || !hydroLayer) return;
    const gl = canvas.getContext("webgl2");
    if (gl) hydroLayer.handleContextRestored(gl);
  });

  map.on("load", () => {
    if (!map) return;
    mapLoaded = true;

    map.addSource("hydro-grid", {
      type: "geojson",
      data: { type: "FeatureCollection", features: [] },
    });
    map.addLayer({
      id: "grid-lines",
      type: "line",
      source: "hydro-grid",
      paint: { "line-color": "#e1e8f0", "line-width": 1 },
    });

    hydroLayer = new HydroNetworkLayer();
    map.addLayer(hydroLayer);

    syncStaticGeometry(true);
    syncDynamicMetrics();
    syncHighlights();

    map.on("click", (ev) => {
      if (suppressNextClick) {
        suppressNextClick = false;
        return;
      }
      if (!map || workbenchState.interactionMode === "box" || !pickIndex || !activeGeometryIndex.value) {
        return;
      }
      const hit = pickIndex.pickPoint(ev.point.x, ev.point.y, map);
      if (!hit) {
        clearSelection();
        return;
      }
      const idx = activeGeometryIndex.value;
      const multi = ev.originalEvent.ctrlKey || ev.originalEvent.metaKey;
      if (hit.kind === "node") {
        const id = idx.nodeIds[hit.index];
        const nextNodes = multi
          ? workbenchState.selectedNodeIds.includes(id)
            ? workbenchState.selectedNodeIds.filter((x) => x !== id)
            : [...workbenchState.selectedNodeIds, id]
          : [id];
        setSelection(nextNodes, multi ? workbenchState.selectedLinkIds : []);
      } else {
        const id = idx.linkIds[hit.index];
        const nextLinks = multi
          ? workbenchState.selectedLinkIds.includes(id)
            ? workbenchState.selectedLinkIds.filter((x) => x !== id)
            : [...workbenchState.selectedLinkIds, id]
          : [id];
        setSelection(multi ? workbenchState.selectedNodeIds : [], nextLinks);
      }
    });

    map.on("mousemove", (ev) => {
      if (!map || boxStart || !pickIndex) {
        hoverInfo.value = null;
        return;
      }
      const hit = pickIndex.pickPoint(ev.point.x, ev.point.y, map);
      if (!hit) {
        map.getCanvas().style.cursor = workbenchState.interactionMode === "box" ? "crosshair" : "";
        hoverInfo.value = null;
        return;
      }
      map.getCanvas().style.cursor = "pointer";
      if (hit.kind === "node") {
        const node = lookupNodeDetails(hit.index);
        if (node) hoverInfo.value = { x: ev.point.x, y: ev.point.y, kind: "node", node };
      } else {
        const link = lookupLinkDetails(hit.index);
        if (link) hoverInfo.value = { x: ev.point.x, y: ev.point.y, kind: "link", link };
      }
    });

    map.on("mouseout", () => {
      hoverInfo.value = null;
    });
  });

  window.addEventListener("mousemove", onPointerMove);
  window.addEventListener("mouseup", onPointerUp);
});

onBeforeUnmount(() => {
  window.removeEventListener("mousemove", onPointerMove);
  window.removeEventListener("mouseup", onPointerUp);
  disposeDecoderWorker();
  map?.remove();
  map = null;
  hydroLayer = null;
  pickIndex = null;
});

watch(activeGeometry, (next, prev) => {
  const geomChanged = next?.meta.geometry_hash !== prev?.meta.geometry_hash || !prev;
  syncStaticGeometry(geomChanged);
  syncDynamicMetrics();
  syncHighlights();
});

watch(activeMetricBuffers, () => {
  syncDynamicMetrics();
});

watch(
  () => workbenchState.colorMode,
  (mode) => {
    hydroLayer?.setColorMode(mode, Boolean(workbenchState.resultMeta));
    refreshMetricBuffersForColorMode();
  }
);

watch(
  () => [
    workbenchState.selectedNodeIds,
    workbenchState.selectedLinkIds,
    workbenchState.resultMeta?.run_id,
  ],
  () => {
    syncHighlights();
  },
  { deep: true }
);

watch(
  () => workbenchState.interactionMode,
  (mode) => {
    if (!map) return;
    if (mode === "box") {
      map.dragPan.disable();
      map.getCanvas().style.cursor = "crosshair";
    } else {
      map.dragPan.enable();
      map.getCanvas().style.cursor = "";
    }
  }
);

const tooltipStyle = computed(() => {
  if (!hoverInfo.value) return {};
  const rect = mapContainer.value?.getBoundingClientRect();
  const maxW = rect?.width ?? 900;
  const maxH = rect?.height ?? 600;
  const tipW = 248;
  const tipH = 190;
  const left =
    hoverInfo.value.x + 14 + tipW > maxW
      ? Math.max(8, hoverInfo.value.x - tipW - 10)
      : hoverInfo.value.x + 14;
  const top =
    hoverInfo.value.y + 14 + tipH > maxH
      ? Math.max(8, hoverInfo.value.y - tipH - 10)
      : hoverInfo.value.y + 14;
  return { left: `${left}px`, top: `${top}px` };
});

const rawCoordDecimals = computed(() =>
  activeMeta.value?.coord_mode === "geographic" ? 5 : 2
);

// Compute simple screen-space badge positions for top extreme node/link or small networks when showLabels is true
const selectedSummary = computed(() => {
  const n = workbenchState.selectedNodeIds.length;
  const l = workbenchState.selectedLinkIds.length;
  if (n === 0 && l === 0) return "";
  const parts: string[] = [];
  if (l > 0) parts.push(`${l} 根管段`);
  if (n > 0) parts.push(`${n} 个节点`);
  return `已选中 ${parts.join(" · ")}`;
});
</script>

<template>
  <section class="map-stage" @mousedown="onPointerDown">
    <div ref="mapContainer" class="map-canvas" />

    <!-- Marquee selection rectangle -->
    <div
      v-if="boxRect"
      class="marquee-box"
      :style="{
        left: `${boxRect.left}px`,
        top: `${boxRect.top}px`,
        width: `${boxRect.width}px`,
        height: `${boxRect.height}px`,
      }"
    />

    <!-- Top floating controls -->
    <div class="map-toolbar" @mousedown.stop>
      <div class="tool-group card">
        <button
          class="tool-btn"
          :class="{ active: workbenchState.interactionMode === 'select' }"
          title="单选模式（按住 Ctrl 多选，按住 Shift 临时框选）"
          @click="workbenchState.interactionMode = 'select'"
        >
          <MousePointer2 :size="14" />
          单选
        </button>
        <button
          class="tool-btn"
          :class="{ active: workbenchState.interactionMode === 'box' }"
          title="框选模式：拖拽矩形批量选中管段/节点，用于 Patch DSL 调参"
          @click="workbenchState.interactionMode = 'box'"
        >
          <SquareDashedMousePointer :size="14" />
          框选
        </button>
        <div class="tool-sep" />
        <button class="tool-btn" title="缩放到管网全图" @click="fitToNetwork">
          <Maximize2 :size="14" />
        </button>
        <button
          class="tool-btn"
          :class="{ active: showLabels }"
          title="切换悬停详单提示"
          @click="toggleLabels"
        >
          <Tag :size="14" />
        </button>
        <button
          v-if="selectedSummary"
          class="tool-btn"
          title="清空当前选中集合"
          @click="clearSelection"
        >
          <Eraser :size="14" />
        </button>
      </div>

      <div v-if="activeMeta" class="tool-group card">
        <span class="color-label">着色指标</span>
        <button
          v-for="opt in colorModeOptions"
          :key="opt.value"
          class="tool-btn"
          :class="{ active: workbenchState.colorMode === opt.value }"
          @click="workbenchState.colorMode = opt.value"
        >
          {{ opt.label }}
        </button>
      </div>

      <div v-if="selectedSummary" class="selection-pill">
        <span>{{ selectedSummary }}</span>
        <button class="pill-action" @click="workbenchState.rightTab = 'patch'">去批量调参 →</button>
      </div>
    </div>

    <div class="map-footer">
      <!-- Coordinate & result provenance bar -->
      <div v-if="activeMeta" class="coord-banner">
        <template v-if="activeMeta.coord_note">
          <Compass :size="12" />
          <span>{{ activeMeta.coord_note }}</span>
        </template>
        <template v-if="extremeSourceLabel">
          <span v-if="activeMeta.coord_note" class="dot">•</span>
          <span class="source-tag">{{ extremeSourceLabel }}</span>
        </template>
      </div>

      <!-- Timeline player for chunked hydraulic playback -->
      <TimelinePlayer />

      <!-- Dynamic hydraulic legend -->
      <div v-if="activeMeta" class="map-legend card">
        <div class="legend-title">{{ legendItems.title }}</div>
        <div class="legend-note">{{ legendItems.note }}</div>
        <div class="legend-stops">
          <div v-for="stop in legendItems.stops" :key="stop.label" class="legend-row">
            <span class="swatch" :style="{ background: stop.color }" />
            <span>{{ stop.label }}</span>
          </div>
        </div>
      </div>
    </div>

    <!-- Hover engineering tooltip -->
    <div
      v-if="showLabels && hoverInfo"
      class="map-tooltip card"
      :style="tooltipStyle"
    >
      <template v-if="hoverInfo.kind === 'node' && hoverInfo.node">
        <div class="tt-head">
          <span class="tt-id mono">{{ hoverInfo.node.id }}</span>
          <span class="badge badge-brand">{{ hoverInfo.node.kind }}</span>
        </div>
        <div class="tt-grid num">
          <span class="tt-k">高程/底标高</span>
          <span>{{ formatNumber(hoverInfo.node.elevation_m, 2) }} m</span>
          <template v-if="hoverInfo.node.raw_coord">
            <span class="tt-k">原始坐标</span>
            <span class="mono">
              {{ formatNumber(hoverInfo.node.raw_coord[0], rawCoordDecimals) }}, {{ formatNumber(hoverInfo.node.raw_coord[1], rawCoordDecimals) }}
            </span>
          </template>
          <template v-if="hoverInfo.node.min_pressure_mpa !== null">
            <span class="tt-k">最小压力</span>
            <span :class="{ 'tt-err': hoverInfo.node.min_pressure_mpa < 0.14 }">
              {{ formatNumber(hoverInfo.node.min_pressure_mpa, 3) }} MPa
            </span>
          </template>
          <template v-if="hoverInfo.node.max_pressure_mpa !== null">
            <span class="tt-k">最高压力</span>
            <span>{{ formatNumber(hoverInfo.node.max_pressure_mpa, 3) }} MPa</span>
          </template>
          <template v-if="hoverInfo.node.max_depth_result_m !== null">
            <span class="tt-k">最大水深</span>
            <span>{{ formatNumber(hoverInfo.node.max_depth_result_m, 2) }} m</span>
          </template>
          <template v-if="hoverInfo.node.max_flooding_m3s !== null">
            <span class="tt-k">最大溢流</span>
            <span :class="{ 'tt-err': hoverInfo.node.max_flooding_m3s > 0 }">
              {{ formatNumber(hoverInfo.node.max_flooding_m3s, 4) }} m³/s
            </span>
          </template>
        </div>
      </template>

      <template v-else-if="hoverInfo.kind === 'link' && hoverInfo.link">
        <div class="tt-head">
          <span class="tt-id mono">{{ hoverInfo.link.id }}</span>
          <span class="badge badge-brand">{{ hoverInfo.link.kind }}</span>
        </div>
        <div class="tt-grid num">
          <span class="tt-k">起止节点</span>
          <span class="mono">{{ hoverInfo.link.from }} → {{ hoverInfo.link.to }}</span>
          <span class="tt-k">管径</span>
          <span>
            {{ hoverInfo.link.diameter_mm ? `DN ${formatNumber(hoverInfo.link.diameter_mm, 1)} mm` : "—" }}
          </span>
          <span class="tt-k">管长</span>
          <span>{{ formatNumber(hoverInfo.link.length_m, 1) }} m</span>
          <template v-if="hoverInfo.link.status">
            <span class="tt-k">状态</span>
            <span class="mono">{{ hoverInfo.link.status }}</span>
          </template>
          <template v-if="hoverInfo.link.max_velocity_ms !== null">
            <span class="tt-k">最大流速</span>
            <span>{{ formatNumber(hoverInfo.link.max_velocity_ms, 2) }} m/s</span>
          </template>
          <template v-if="hoverInfo.link.max_relative_depth !== null">
            <span class="tt-k">充满度 (h/D)</span>
            <span :class="{ 'tt-err': hoverInfo.link.max_relative_depth > 0.75 }">
              {{ formatNumber(hoverInfo.link.max_relative_depth, 3) }}
            </span>
          </template>
        </div>
      </template>
    </div>

    <!-- Empty state overlay -->
    <div v-if="!activeMeta" class="map-empty">
      <div class="empty-card card">
        <Info :size="20" class="empty-ico" />
        <h3>给排水管网工程视图就绪</h3>
        <p>
          点击左上角 <b>「导入 .inp」</b> 选择本地 EPANET / SWMM 模型，或一键加载内置市政给水/排水基准算例，即可开展管网可视化、框选调参、四轴合规审计与可编辑 Word 计算书导出。
        </p>
        <button class="btn btn-primary" @click="workbenchState.importModalOpen = true">
          打开导入向导
        </button>
      </div>
    </div>
  </section>
</template>

<style scoped>
.map-stage {
  position: relative;
  flex: 1;
  min-width: 0;
  min-height: 0;
  overflow: hidden;
  user-select: none;
}

.map-canvas {
  width: 100%;
  height: 100%;
}

.marquee-box {
  position: absolute;
  border: 1.5px dashed var(--brand);
  background: rgba(20, 83, 136, 0.14);
  pointer-events: none;
  z-index: 15;
}

.map-toolbar {
  position: absolute;
  top: 10px;
  left: 10px;
  right: 10px;
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 8px;
  pointer-events: none;
  z-index: 12;
}

.tool-group {
  display: inline-flex;
  align-items: center;
  gap: 2px;
  padding: 3px;
  pointer-events: auto;
}

.tool-btn {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  height: 26px;
  padding: 0 8px;
  border: none;
  border-radius: 5px;
  background: transparent;
  color: var(--ink-secondary);
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
}

.tool-btn:hover {
  background: var(--bg-hover);
  color: var(--ink-primary);
}

.tool-btn.active {
  background: var(--brand);
  color: #ffffff;
}

.tool-sep {
  width: 1px;
  height: 16px;
  background: var(--border);
  margin: 0 3px;
}

.color-label {
  font-size: 11px;
  font-weight: 600;
  color: var(--ink-muted);
  padding: 0 6px;
}

.selection-pill {
  pointer-events: auto;
  display: inline-flex;
  align-items: center;
  gap: 8px;
  padding: 4px 10px;
  border-radius: 99px;
  background: #fff7e6;
  border: 1px solid #f0c36d;
  color: #8c5206;
  font-size: 12px;
  font-weight: 600;
  box-shadow: var(--shadow-sm);
}

.pill-action {
  border: none;
  background: #d97706;
  color: #ffffff;
  font-size: 11px;
  font-weight: 600;
  padding: 2px 8px;
  border-radius: 99px;
  cursor: pointer;
}

.pill-action:hover {
  background: #b45309;
}

.map-footer {
  position: absolute;
  left: 10px;
  bottom: 10px;
  right: 52px;
  display: grid;
  grid-template-columns: minmax(0, 222px) minmax(0, 1fr);
  gap: 8px;
  align-items: end;
  pointer-events: none;
  z-index: 10;
  container-type: inline-size;
}

.coord-banner {
  grid-area: 1 / 2;
  justify-self: end;
  display: inline-flex;
  flex-wrap: wrap;
  max-width: 100%;
  overflow-wrap: anywhere;
  align-items: center;
  gap: 6px;
  padding: 4px 10px;
  border-radius: 8px;
  background: rgba(255, 255, 255, 0.9);
  border: 1px solid var(--border);
  font-size: 11px;
  color: var(--ink-secondary);
  pointer-events: none;
  z-index: 10;
}

.source-tag {
  color: var(--brand);
  font-weight: 600;
}

.dot {
  color: var(--ink-muted);
}

.map-legend {
  grid-area: 1 / 1;
  padding: 8px 10px;
  width: 100%;
  background: rgba(255, 255, 255, 0.95);
  z-index: 10;
}

.legend-title {
  font-size: 11.5px;
  font-weight: 700;
  color: var(--ink-primary);
}

.legend-note {
  font-size: 10.5px;
  color: var(--ink-muted);
  margin: 2px 0 6px;
}

.legend-stops {
  display: grid;
  grid-template-columns: 1fr;
  gap: 3px;
}

.legend-row {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 11px;
  color: var(--ink-secondary);
}

.swatch {
  width: 12px;
  height: 12px;
  border-radius: 3px;
  flex-shrink: 0;
}

.map-tooltip {
  position: absolute;
  pointer-events: none;
  z-index: 25;
  padding: 8px 10px;
  min-width: 200px;
  background: rgba(255, 255, 255, 0.97);
  box-shadow: var(--shadow-md);
}

.tt-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding-bottom: 5px;
  margin-bottom: 5px;
  border-bottom: 1px solid #ebf0f5;
}

.tt-id {
  font-weight: 700;
  font-size: 12.5px;
}

.tt-grid {
  display: grid;
  grid-template-columns: auto 1fr;
  gap: 3px 10px;
  font-size: 11.5px;
}

.tt-k {
  color: var(--ink-muted);
}

.tt-err {
  color: var(--err);
  font-weight: 700;
}

.map-empty {
  position: absolute;
  inset: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  pointer-events: none;
  z-index: 8;
}

.empty-card {
  pointer-events: auto;
  width: 420px;
  padding: 22px 24px;
  text-align: center;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 10px;
}

.empty-ico {
  color: var(--brand);
}

.empty-card h3 {
  margin: 0;
  font-size: 15px;
}

.empty-card p {
  margin: 0;
  font-size: 12.5px;
  color: var(--ink-secondary);
  line-height: 1.55;
}
</style>
