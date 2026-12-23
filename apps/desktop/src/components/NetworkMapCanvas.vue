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
  setSelection,
  clearSelection,
} from "../stores/workbench";
import type { MapColorMode, NetworkLinkView, NetworkNodeView } from "../types/hydro";
import { formatNumber } from "../types/hydro";

interface GeoFeature {
  type: "Feature";
  properties: Record<string, string | number | boolean | null>;
  geometry:
    | { type: "Point"; coordinates: [number, number] }
    | { type: "LineString"; coordinates: [number, number][] };
}

interface GeoFeatureCollection {
  type: "FeatureCollection";
  features: GeoFeature[];
}

const mapContainer = ref<HTMLDivElement | null>(null);
let map: maplibregl.Map | null = null;
let mapLoaded = false;

const showLabels = ref(true);
const hoverInfo = ref<{
  x: number;
  y: number;
  kind: "node" | "link";
  node?: NetworkNodeView;
  link?: NetworkLinkView;
} | null>(null);

// Marquee box selection state
const boxRect = ref<{ left: number; top: number; width: number; height: number } | null>(null);
let boxStart: { x: number; y: number } | null = null;

const isSwmm = computed(() => workbenchState.networkView?.engine === "swmm");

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
      title: "节点最小服务压力 (MPa)",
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
      title: "管段最大充满度 (严格 h/D)",
      note: "内部步 depth / y_full（严禁混用过水断面比）",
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
      title: "管段最大流速 (m/s)",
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

function pressureColor(p: number | null): string {
  if (p === null || !Number.isFinite(p)) return "#7b8fa3";
  if (p < 0) return "#d63638";
  if (p < 0.14) return "#ea7c1d";
  if (p <= 0.45) return "#1d9a6c";
  if (p <= 0.6) return "#1d74b8";
  return "#7b3fa0";
}

function fillRatioColor(hd: number | null): string {
  if (hd === null || !Number.isFinite(hd)) return "#8a9bae";
  if (hd <= 0.55) return "#1d9a6c";
  if (hd <= 0.75) return "#2b7ec1";
  if (hd <= 0.95) return "#ea7c1d";
  return "#d63638";
}

function velocityColor(v: number | null): string {
  if (v === null || !Number.isFinite(v)) return "#8a9bae";
  if (v < 0.6) return "#2b7ec1";
  if (v <= 1.8) return "#1d9a6c";
  if (v <= 2.5) return "#ea7c1d";
  return "#d63638";
}

function diameterColor(d: number | null): string {
  if (d === null || !Number.isFinite(d)) return "#8a9bae";
  if (d <= 150) return "#5e81ac";
  if (d <= 300) return "#2e7ab8";
  if (d <= 600) return "#0e8f8a";
  if (d <= 1000) return "#145388";
  return "#1a2f4b";
}

function diameterWidth(d: number | null): number {
  if (d === null || !Number.isFinite(d)) return 3.2;
  if (d <= 120) return 2.8;
  if (d <= 250) return 3.8;
  if (d <= 500) return 5.0;
  if (d <= 900) return 6.4;
  return 7.8;
}

function buildGridGeoJson(bounds: [[number, number], [number, number]]): GeoFeatureCollection {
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
  const features: GeoFeature[] = [];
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

function buildLinksGeoJson(): GeoFeatureCollection {
  const view = workbenchState.networkView;
  if (!view) return { type: "FeatureCollection", features: [] };
  const selectedSet = new Set(workbenchState.selectedLinkIds);
  const mode = workbenchState.colorMode;

  const features: GeoFeature[] = view.links.map((link) => {
    let color = "#4d6b8a";
    if (mode === "fill_ratio") {
      color = fillRatioColor(link.max_relative_depth);
    } else if (mode === "velocity") {
      color = velocityColor(link.max_velocity_ms);
    } else if (mode === "diameter") {
      color = diameterColor(link.diameter_mm);
    } else if (mode === "pressure") {
      color = link.status === "CLOSED" ? "#b4690e" : "#4b6c8d";
    }
    return {
      type: "Feature",
      properties: {
        id: link.id,
        kind: link.kind,
        color,
        width: diameterWidth(link.diameter_mm),
        selected: selectedSet.has(link.id) ? 1 : 0,
        extreme: link.is_extreme_target ? 1 : 0,
        closed: link.status === "CLOSED" ? 1 : 0,
        label: link.diameter_mm ? `${link.id} · DN${Math.round(link.diameter_mm)}` : link.id,
      },
      geometry: {
        type: "LineString",
        coordinates: link.coordinates,
      },
    };
  });
  return { type: "FeatureCollection", features };
}

function buildNodesGeoJson(): GeoFeatureCollection {
  const view = workbenchState.networkView;
  if (!view) return { type: "FeatureCollection", features: [] };
  const selectedSet = new Set(workbenchState.selectedNodeIds);
  const mode = workbenchState.colorMode;

  const features: GeoFeature[] = view.nodes.map((node) => {
    let color = "#2c4c6e";
    let radius = 6.2;
    if (node.kind === "reservoir" || node.kind === "tank") {
      color = "#0e5a96";
      radius = 8.5;
    } else if (node.kind === "outfall") {
      color = "#0e8f8a";
      radius = 8.2;
    } else if (node.kind === "storage") {
      color = "#546e8a";
      radius = 8.0;
    } else if (view.engine === "epanet" && mode === "pressure") {
      color = pressureColor(node.min_pressure_mpa);
    } else if (view.engine === "swmm" && (node.max_flooding_m3s ?? 0) > 1e-6) {
      color = "#d63638";
      radius = 8.0;
    } else if (view.has_results) {
      color = "#3b658c";
    }
    return {
      type: "Feature",
      properties: {
        id: node.id,
        kind: node.kind,
        color,
        radius,
        selected: selectedSet.has(node.id) ? 1 : 0,
        extreme: node.is_extreme_target ? 1 : 0,
        flooding: (node.max_flooding_m3s ?? 0) > 1e-6 ? 1 : 0,
      },
      geometry: {
        type: "Point",
        coordinates: node.map_coord,
      },
    };
  });
  return { type: "FeatureCollection", features };
}

function syncSources(shouldFit = false): void {
  if (!map || !mapLoaded) return;
  const view = workbenchState.networkView;
  const gridSrc = map.getSource("hydro-grid") as maplibregl.GeoJSONSource | undefined;
  const linkSrc = map.getSource("hydro-links") as maplibregl.GeoJSONSource | undefined;
  const nodeSrc = map.getSource("hydro-nodes") as maplibregl.GeoJSONSource | undefined;

  if (gridSrc) {
    gridSrc.setData(
      view ? buildGridGeoJson(view.bounds) : { type: "FeatureCollection", features: [] }
    );
  }
  if (linkSrc) linkSrc.setData(buildLinksGeoJson());
  if (nodeSrc) nodeSrc.setData(buildNodesGeoJson());

  if (shouldFit && view) {
    fitToNetwork();
  }
}

function fitToNetwork(): void {
  if (!map || !workbenchState.networkView) return;
  const [[rawMinX, rawMinY], [rawMaxX, rawMaxY]] = workbenchState.networkView.bounds;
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
  const bbox: [maplibregl.PointLike, maplibregl.PointLike] = [
    [left, top],
    [left + width, top + height],
  ];
  const features = map.queryRenderedFeatures(bbox, {
    layers: ["links-hit", "nodes-circle"],
  });
  const nodeIds: string[] = [];
  const linkIds: string[] = [];
  for (const f of features) {
    const id = String(f.properties?.id ?? "");
    if (!id) continue;
    if (f.layer.id === "nodes-circle") nodeIds.push(id);
    else linkIds.push(id);
  }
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

  map.on("load", () => {
    if (!map) return;
    mapLoaded = true;

    map.addSource("hydro-grid", {
      type: "geojson",
      data: { type: "FeatureCollection", features: [] },
    });
    map.addSource("hydro-links", {
      type: "geojson",
      data: { type: "FeatureCollection", features: [] },
    });
    map.addSource("hydro-nodes", {
      type: "geojson",
      data: { type: "FeatureCollection", features: [] },
    });

    map.addLayer({
      id: "grid-lines",
      type: "line",
      source: "hydro-grid",
      paint: { "line-color": "#e1e8f0", "line-width": 1 },
    });

    // Invisible wide hit area for effortless pipe clicking & marquee selection
    map.addLayer({
      id: "links-hit",
      type: "line",
      source: "hydro-links",
      paint: { "line-color": "rgba(0,0,0,0)", "line-width": 14 },
    });

    map.addLayer({
      id: "links-selected-halo",
      type: "line",
      source: "hydro-links",
      filter: ["==", ["get", "selected"], 1],
      paint: {
        "line-color": "#f59e0b",
        "line-width": ["+", ["get", "width"], 6],
        "line-opacity": 0.45,
      },
      layout: { "line-cap": "round" },
    });

    map.addLayer({
      id: "links-line",
      type: "line",
      source: "hydro-links",
      paint: {
        "line-color": ["get", "color"],
        "line-width": ["get", "width"],
        "line-opacity": 0.92,
      },
      layout: { "line-cap": "round", "line-join": "round" },
    });

    map.addLayer({
      id: "links-extreme-dash",
      type: "line",
      source: "hydro-links",
      filter: ["==", ["get", "extreme"], 1],
      paint: {
        "line-color": "#c23636",
        "line-width": 2.2,
        "line-dasharray": [2, 2],
      },
    });

    map.addLayer({
      id: "nodes-extreme-ring",
      type: "circle",
      source: "hydro-nodes",
      filter: ["any", ["==", ["get", "extreme"], 1], ["==", ["get", "flooding"], 1]],
      paint: {
        "circle-radius": 13,
        "circle-color": "rgba(214, 54, 56, 0.14)",
        "circle-stroke-color": "#d63638",
        "circle-stroke-width": 1.6,
      },
    });

    map.addLayer({
      id: "nodes-selected-ring",
      type: "circle",
      source: "hydro-nodes",
      filter: ["==", ["get", "selected"], 1],
      paint: {
        "circle-radius": 11.5,
        "circle-color": "rgba(245, 158, 11, 0.22)",
        "circle-stroke-color": "#d97706",
        "circle-stroke-width": 2.2,
      },
    });

    map.addLayer({
      id: "nodes-circle",
      type: "circle",
      source: "hydro-nodes",
      paint: {
        "circle-radius": ["get", "radius"],
        "circle-color": ["get", "color"],
        "circle-stroke-color": "#ffffff",
        "circle-stroke-width": 1.8,
      },
    });

    // Note: without external glyph server, MapLibre symbol text requires glyphs.
    // We keep labels crisp via HTML/DOM tooltip & optional badge overlays rather than relying on remote font PBFs!
    syncSources(true);

    // Click handler for single element selection
    map.on("click", (ev) => {
      if (suppressNextClick) {
        suppressNextClick = false;
        return;
      }
      if (!map || workbenchState.interactionMode === "box") return;
      const hits = map.queryRenderedFeatures(ev.point, {
        layers: ["nodes-circle", "links-hit"],
      });
      if (hits.length === 0) {
        clearSelection();
        return;
      }
      const top = hits[0];
      const id = String(top.properties?.id ?? "");
      if (!id) return;
      const multi = ev.originalEvent.ctrlKey || ev.originalEvent.metaKey;
      if (top.layer.id === "nodes-circle") {
        const nextNodes = multi
          ? workbenchState.selectedNodeIds.includes(id)
            ? workbenchState.selectedNodeIds.filter((x) => x !== id)
            : [...workbenchState.selectedNodeIds, id]
          : [id];
        setSelection(nextNodes, multi ? workbenchState.selectedLinkIds : []);
      } else {
        const nextLinks = multi
          ? workbenchState.selectedLinkIds.includes(id)
            ? workbenchState.selectedLinkIds.filter((x) => x !== id)
            : [...workbenchState.selectedLinkIds, id]
          : [id];
        setSelection(multi ? workbenchState.selectedNodeIds : [], nextLinks);
      }
    });

    map.on("mousemove", (ev) => {
      if (!map || boxStart || !workbenchState.networkView) {
        hoverInfo.value = null;
        return;
      }
      const hits = map.queryRenderedFeatures(ev.point, {
        layers: ["nodes-circle", "links-hit"],
      });
      if (hits.length === 0) {
        map.getCanvas().style.cursor = workbenchState.interactionMode === "box" ? "crosshair" : "";
        hoverInfo.value = null;
        return;
      }
      map.getCanvas().style.cursor = "pointer";
      const top = hits[0];
      const id = String(top.properties?.id ?? "");
      if (top.layer.id === "nodes-circle") {
        const node = workbenchState.networkView.nodes.find((n) => n.id === id);
        if (node) {
          hoverInfo.value = { x: ev.point.x, y: ev.point.y, kind: "node", node };
        }
      } else {
        const link = workbenchState.networkView.links.find((l) => l.id === id);
        if (link) {
          hoverInfo.value = { x: ev.point.x, y: ev.point.y, kind: "link", link };
        }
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
  map?.remove();
  map = null;
});

watch(
  () => workbenchState.networkView,
  (next, prev) => {
    const scenarioChanged = next?.scenario_id !== prev?.scenario_id || !prev;
    syncSources(scenarioChanged);
  }
);

watch(
  () => [
    workbenchState.colorMode,
    workbenchState.selectedNodeIds,
    workbenchState.selectedLinkIds,
  ],
  () => {
    syncSources(false);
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
  workbenchState.networkView?.coord_mode === "geographic" ? 5 : 2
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

      <div v-if="workbenchState.networkView" class="tool-group card">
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

    <!-- Coordinate & result provenance bar -->
    <div v-if="workbenchState.networkView" class="coord-banner">
      <Compass :size="12" />
      <span>{{ workbenchState.networkView.coord_note }}</span>
      <template v-if="workbenchState.networkView.extreme_source_label">
        <span class="dot">•</span>
        <span class="source-tag">{{ workbenchState.networkView.extreme_source_label }}</span>
      </template>
    </div>

    <!-- Dynamic hydraulic legend -->
    <div v-if="workbenchState.networkView" class="map-legend card">
      <div class="legend-title">{{ legendItems.title }}</div>
      <div class="legend-note">{{ legendItems.note }}</div>
      <div class="legend-stops">
        <div v-for="stop in legendItems.stops" :key="stop.label" class="legend-row">
          <span class="swatch" :style="{ background: stop.color }" />
          <span>{{ stop.label }}</span>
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
          <span class="tt-k">管径 / 断面</span>
          <span>
            {{ hoverInfo.link.diameter_mm ? `DN ${formatNumber(hoverInfo.link.diameter_mm, 1)} mm` : hoverInfo.link.shape ?? "—" }}
          </span>
          <span class="tt-k">管长</span>
          <span>{{ formatNumber(hoverInfo.link.length_m, 1) }} m</span>
          <span class="tt-k">粗糙度 / n</span>
          <span class="mono">{{ hoverInfo.link.roughness_raw ?? "—" }}</span>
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
    <div v-if="!workbenchState.networkView" class="map-empty">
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

.coord-banner {
  position: absolute;
  bottom: 10px;
  right: 52px;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 4px 10px;
  border-radius: 99px;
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
  position: absolute;
  left: 10px;
  bottom: 10px;
  padding: 8px 10px;
  width: 222px;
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
