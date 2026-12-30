<script setup lang="ts">
import { ref, computed, watch, onMounted, onBeforeUnmount, nextTick } from "vue";
import * as echarts from "echarts";
import {
  GitCompare,
  FileText,
  ChevronDown,
  RefreshCw,
  Download,
  Loader2,
  Sparkles,
  ChartSpline,
} from "lucide-vue-next";
import CalibrationPanel from "./CalibrationPanel.vue";
import ParetoOptimizerPanel from "./ParetoOptimizerPanel.vue";
import {
  workbenchState,
  activeGeometryIndex,
  allScenarioNodes,
  setBaseScenarioForCompare,
  loadReportPreview,
  loadElementSeriesOnDemand,
} from "../stores/workbench";
import {
  formatCny,
  formatMetricValue,
  formatSecondsHms,
  metricDisplayUnit,
  ruleStatusLabel,
} from "../types/hydro";

const chartRef = ref<HTMLDivElement | null>(null);
let chartInstance: echarts.ECharts | null = null;
let chartResizeObserver: ResizeObserver | null = null;
const svgBlobUrls = ref<Record<string, string>>({});

function revokeSvgBlobUrls(): void {
  for (const url of Object.values(svgBlobUrls.value)) {
    URL.revokeObjectURL(url);
  }
  svgBlobUrls.value = {};
}

const canExport = computed(
  () =>
    Boolean(workbenchState.activeScenarioId) &&
    Boolean(workbenchState.networkMeta?.has_results ?? workbenchState.networkView?.has_results) &&
    !workbenchState.busy.running &&
    !workbenchState.busy.exportingReport
);

const swmmTopFillLinks = computed(() => {
  const rmeta = workbenchState.resultMeta;
  const idx = activeGeometryIndex.value;
  if (rmeta && rmeta.engine === "swmm" && idx) {
    const rows: { id: string; max_relative_depth: number }[] = [];
    const arr = rmeta.summary.link_primary;
    for (let i = 0; i < arr.length && i < idx.linkIds.length; i++) {
      const v = arr[i];
      if (v !== null && v !== undefined && Number.isFinite(v)) {
        rows.push({ id: idx.linkIds[i], max_relative_depth: v });
      }
    }
    return rows.sort((a, b) => b.max_relative_depth - a.max_relative_depth).slice(0, 12);
  }
  const view = workbenchState.networkView;
  if (view && view.engine === "swmm" && view.has_results) {
    return view.links
      .filter((l) => l.max_relative_depth !== null)
      .map((l) => ({ id: l.id, max_relative_depth: l.max_relative_depth ?? 0 }))
      .sort((a, b) => b.max_relative_depth - a.max_relative_depth)
      .slice(0, 12);
  }
  return [];
});

const hasChartData = computed(() => {
  const cmp = workbenchState.comparison;
  if (cmp && cmp.metric_deltas.length > 0) return true;
  if (workbenchState.activeElementSeries && workbenchState.activeElementSeries.points.length > 0) {
    return true;
  }
  if (swmmTopFillLinks.value.length > 0) return true;
  return false;
});

function disposeChart(): void {
  if (chartInstance) {
    chartInstance.dispose();
    chartInstance = null;
  }
}

function renderEChart(): void {
  if (!workbenchState.bottomOpen || workbenchState.bottomTab !== "comparison" || !chartRef.value) {
    disposeChart();
    return;
  }
  if (chartInstance && chartInstance.getDom() !== chartRef.value) {
    disposeChart();
  }
  if (!chartInstance) {
    chartInstance = echarts.init(chartRef.value);
  }

  const cmp = workbenchState.comparison;

  if (cmp && cmp.metric_deltas.length > 0) {
    // 双工况关键指标对比柱状图（自动统一转换显示单位，缺失值传 null 绝不静默归零）
    const rows = cmp.metric_deltas.map((m) => {
      const b = formatMetricValue(m.metric_key, m.base_value, m.unit);
      const t = formatMetricValue(m.metric_key, m.target_value, m.unit);
      const du = metricDisplayUnit(m.metric_key, m.unit);
      return {
        label: du ? `${b.label}\n(${du})` : b.label,
        base: b.text !== "N/A" && Number.isFinite(Number(b.text)) ? Number(b.text) : null,
        target: t.text !== "N/A" && Number.isFinite(Number(t.text)) ? Number(t.text) : null,
      };
    });
    chartInstance.setOption(
      {
        tooltip: { trigger: "axis" },
        legend: {
          top: 4,
          data: [cmp.base_scenario.name, cmp.target_scenario.name],
          textStyle: { fontSize: 11 },
        },
        grid: { left: 48, right: 18, top: 36, bottom: 44 },
        xAxis: {
          type: "category",
          data: rows.map((r) => r.label),
          axisLabel: { fontSize: 10.5, interval: 0, color: "#485d74" },
        },
        yAxis: {
          type: "value",
          axisLabel: { fontSize: 10.5, color: "#485d74" },
          splitLine: { lineStyle: { color: "#e6ecf3" } },
        },
        series: [
          {
            name: cmp.base_scenario.name,
            type: "bar",
            barMaxWidth: 28,
            itemStyle: { color: "#5c85b0", borderRadius: [3, 3, 0, 0] },
            data: rows.map((r) => r.base),
          },
          {
            name: cmp.target_scenario.name,
            type: "bar",
            barMaxWidth: 28,
            itemStyle: { color: "#0e8f8a", borderRadius: [3, 3, 0, 0] },
            data: rows.map((r) => r.target),
          },
        ],
      },
      true
    );
    chartInstance.resize();
    return;
  }

  // 无双工况对比时，给水展示按需查询的单节点压力时程曲线，排水展示管段充满度分布 Top12
  const series = workbenchState.activeElementSeries;
  if (series && series.points.length > 0) {
    chartInstance.setOption(
      {
        title: {
          text: `节点 ${series.element_id} 压力时程曲线 (${series.unit})`,
          left: 10,
          top: 4,
          textStyle: { fontSize: 12, color: "#152538", fontWeight: 700 },
        },
        tooltip: { trigger: "axis" },
        grid: { left: 48, right: 20, top: 36, bottom: 30 },
        xAxis: {
          type: "category",
          data: series.points.map((p) => formatSecondsHms(p.time_seconds)),
          axisLabel: { fontSize: 10.5, color: "#485d74" },
        },
        yAxis: {
          type: "value",
          name: series.unit,
          nameTextStyle: { fontSize: 10.5, color: "#485d74" },
          axisLabel: { fontSize: 10.5, color: "#485d74" },
          splitLine: { lineStyle: { color: "#e6ecf3" } },
        },
        series: [
          {
            name: `节点压力 (${series.unit})`,
            type: "line",
            smooth: false,
            symbolSize: 5,
            itemStyle: { color: "#145388" },
            areaStyle: { color: "rgba(20, 83, 136, 0.08)" },
            data: series.points.map((p) =>
              p.value !== null && Number.isFinite(p.value) ? Number(p.value.toFixed(4)) : null
            ),
            markLine: {
              silent: true,
              symbol: "none",
              lineStyle: { color: "#c23636", type: "dashed" },
              data: [{ yAxis: 0.14, name: "最小服务水压 0.14 MPa" }],
            },
          },
        ],
      },
      true
    );
    chartInstance.resize();
    return;
  }

  if (swmmTopFillLinks.value.length > 0) {
    const ranked = swmmTopFillLinks.value;
    chartInstance.setOption(
      {
        title: {
          text: "排水管段最大充满度 Top 分布 (严格 h/D)",
          left: 10,
          top: 4,
          textStyle: { fontSize: 12, color: "#152538", fontWeight: 700 },
        },
        tooltip: { trigger: "axis" },
        grid: { left: 48, right: 20, top: 36, bottom: 34 },
        xAxis: {
          type: "category",
          data: ranked.map((r) => r.id),
          axisLabel: { fontSize: 10.5, color: "#485d74" },
        },
        yAxis: {
          type: "value",
          name: "h/D",
          max: (val: { max: number }) => Math.max(1.0, Number((val.max * 1.15).toFixed(2))),
          axisLabel: { fontSize: 10.5, color: "#485d74" },
        },
        series: [
          {
            name: "h/D",
            type: "bar",
            barMaxWidth: 28,
            data: ranked.map((r) => ({
              value: Number((r.max_relative_depth ?? 0).toFixed(3)),
              itemStyle: {
                color: (r.max_relative_depth ?? 0) > 0.75 ? "#d63638" : "#0e8f8a",
              },
            })),
            markLine: {
              silent: true,
              symbol: "none",
              lineStyle: { color: "#c23636", type: "dashed" },
              data: [{ yAxis: 0.75, name: "常见大管径参考线 0.75" }],
            },
          },
        ],
      },
      true
    );
    chartInstance.resize();
    return;
  }

  chartInstance.clear();
}

function onBaseSelect(ev: Event): void {
  const val = (ev.target as HTMLSelectElement).value;
  void setBaseScenarioForCompare(val || null);
}

function handleResize(): void {
  chartInstance?.resize();
}

onMounted(() => {
  window.addEventListener("resize", handleResize);
  if (typeof ResizeObserver !== "undefined") {
    chartResizeObserver = new ResizeObserver(() => {
      chartInstance?.resize();
    });
    if (chartRef.value) chartResizeObserver.observe(chartRef.value);
  }
});

onBeforeUnmount(() => {
  window.removeEventListener("resize", handleResize);
  chartResizeObserver?.disconnect();
  chartResizeObserver = null;
  disposeChart();
  revokeSvgBlobUrls();
});

watch(
  () => workbenchState.reportPreview,
  (preview) => {
    revokeSvgBlobUrls();
    if (!preview) return;
    const next: Record<string, string> = {};
    for (const fig of preview.figures) {
      const blob = new Blob([fig.svg], { type: "image/svg+xml;charset=utf-8" });
      next[fig.figure_id] = URL.createObjectURL(blob);
    }
    svgBlobUrls.value = next;
  },
  { immediate: true }
);

watch(
  () => workbenchState.selectedNodeIds[0],
  (nodeId) => {
    if (workbenchState.networkMeta?.engine === "epanet" && workbenchState.resultMeta) {
      void loadElementSeriesOnDemand(nodeId ?? null);
    }
  }
);

watch(
  () => [
    workbenchState.bottomOpen,
    workbenchState.bottomTab,
    workbenchState.comparison,
    workbenchState.activeElementSeries,
    workbenchState.resultMeta,
  ],
  async () => {
    await nextTick();
    if (chartResizeObserver) {
      chartResizeObserver.disconnect();
      if (chartRef.value) chartResizeObserver.observe(chartRef.value);
    }
    renderEChart();
  }
);
</script>

<template>
  <section v-if="workbenchState.bottomOpen" class="bottom-drawer" :class="{ expanded: workbenchState.bottomTab === 'calibration' }">
    <div class="drawer-bar">
      <div class="drawer-tabs">
        <button
          class="dtab"
          :class="{ active: workbenchState.bottomTab === 'comparison' }"
          @click="workbenchState.bottomTab = 'comparison'"
        >
          <GitCompare :size="13" />
          工况对比
        </button>
        <button
          class="dtab"
          :class="{ active: workbenchState.bottomTab === 'calibration' }"
          @click="workbenchState.bottomTab = 'calibration'"
        >
          <ChartSpline :size="13" />
          实测校准
        </button>
        <button
          class="dtab"
          :class="{ active: workbenchState.bottomTab === 'report' }"
          @click="
            workbenchState.bottomTab = 'report';
            if (!workbenchState.reportPreview) loadReportPreview();
          "
        >
          <FileText :size="13" />
          计算书预览
        </button>
        <button
          class="dtab"
          :class="{ active: workbenchState.bottomTab === 'pareto' }"
          @click="workbenchState.bottomTab = 'pareto'"
        >
          <Sparkles :size="13" />
          帕累托寻优
        </button>
      </div>

      <div class="drawer-controls">
        <label v-if="workbenchState.bottomTab === 'comparison'" class="base-selector">
          <span>对比基准：</span>
          <select
            class="select select-sm"
            :value="workbenchState.baseScenarioId ?? ''"
            @change="onBaseSelect"
          >
            <option value="">不对比（查看当前工况图表）</option>
            <option
              v-for="node in allScenarioNodes"
              :key="node.scenario.scenario_id"
              :value="node.scenario.scenario_id"
              :disabled="node.scenario.scenario_id === workbenchState.activeScenarioId"
            >
              {{ node.scenario.name }}
            </option>
          </select>
        </label>

        <button
          v-if="workbenchState.bottomTab === 'report'"
          class="btn btn-sm"
          :disabled="workbenchState.busy.previewingReport"
          @click="loadReportPreview()"
        >
          <Loader2 v-if="workbenchState.busy.previewingReport" :size="12" class="spin" />
          <RefreshCw v-else :size="12" />
          刷新同源预览
        </button>

        <button
          v-if="workbenchState.bottomTab === 'report'"
          class="btn btn-sm btn-teal"
          :disabled="!canExport"
          @click="workbenchState.exportModalOpen = true"
        >
          <Download :size="12" />
          导出计算书
        </button>

        <button class="btn btn-icon btn-ghost" title="收起底部面板" @click="workbenchState.bottomOpen = false">
          <ChevronDown :size="15" />
        </button>
      </div>
    </div>

    <div class="drawer-body">
      <!-- Tab 1: Comparison + ECharts -->
      <div v-if="workbenchState.bottomTab === 'comparison'" class="cmp-layout">
        <div class="cmp-tables">
          <template v-if="workbenchState.comparison">
            <div class="cmp-header-strip">
              <span>
                基准：<b>{{ workbenchState.comparison.base_scenario.name }}</b>
                vs 目标：<b>{{ workbenchState.comparison.target_scenario.name }}</b>
              </span>
              <span class="cost-pill num">
                造价差额：
                <b>
                  {{ workbenchState.comparison.cost_comparison.delta_cost_cny >= 0 ? "+" : "" }}
                  ¥{{ formatCny(workbenchState.comparison.cost_comparison.delta_cost_cny) }}
                </b>
                <small
                  v-if="
                    workbenchState.comparison.cost_comparison.base_completeness !== 'Complete' ||
                    workbenchState.comparison.cost_comparison.target_completeness !== 'Complete'
                  "
                >
                  （含缺价项）
                </small>
              </span>
            </div>

            <div class="cmp-scroll">
              <table class="data-table num">
                <thead>
                  <tr>
                    <th>关键工程指标</th>
                    <th>基准工况</th>
                    <th>目标工况</th>
                    <th>变化量 (Δ)</th>
                  </tr>
                </thead>
                <tbody>
                  <tr v-for="m in workbenchState.comparison.metric_deltas" :key="m.metric_key">
                    <td>{{ formatMetricValue(m.metric_key, m.base_value, m.unit).label }}</td>
                    <td>
                      {{
                        formatMetricValue(m.metric_key, m.base_value, m.unit).text === "N/A"
                          ? "N/A"
                          : `${formatMetricValue(m.metric_key, m.base_value, m.unit).text} ${formatMetricValue(m.metric_key, m.base_value, m.unit).displayUnit}`
                      }}
                    </td>
                    <td>
                      {{
                        formatMetricValue(m.metric_key, m.target_value, m.unit).text === "N/A"
                          ? "N/A"
                          : `${formatMetricValue(m.metric_key, m.target_value, m.unit).text} ${formatMetricValue(m.metric_key, m.target_value, m.unit).displayUnit}`
                      }}
                    </td>
                    <td class="mono">
                      {{
                        m.delta === null
                          ? "N/A"
                          : `${m.delta >= 0 ? "+" : ""}${formatMetricValue(m.metric_key, m.delta, m.unit).text} ${formatMetricValue(m.metric_key, m.delta, m.unit).displayUnit}`
                      }}
                    </td>
                  </tr>
                </tbody>
              </table>

              <div v-if="workbenchState.comparison.rule_changes.length > 0" class="rule-delta-sec">
                <div class="rd-title">规范合规状态变化</div>
                <table class="data-table">
                  <thead>
                    <tr>
                      <th>条文</th>
                      <th>基准状态</th>
                      <th>目标状态</th>
                    </tr>
                  </thead>
                  <tbody>
                    <tr v-for="rc in workbenchState.comparison.rule_changes" :key="rc.rule_id">
                      <td class="mono">{{ rc.standard }} §{{ rc.clause }}</td>
                      <td>
                        <span class="badge" :class="`badge-${ruleStatusLabel(rc.base_status).tone}`">
                          {{ ruleStatusLabel(rc.base_status).label }}
                        </span>
                      </td>
                      <td>
                        <span class="badge" :class="`badge-${ruleStatusLabel(rc.target_status).tone}`">
                          {{ ruleStatusLabel(rc.target_status).label }}
                        </span>
                      </td>
                    </tr>
                  </tbody>
                </table>
              </div>
            </div>
          </template>

          <div v-else class="cmp-empty">
            <p>
              在左侧工况树点击某个工况的 <b>图钉按钮</b> 设为基准，或在上方下拉框选择基准工况，即可查看双工况指标、规范条文与造价增量对比。
            </p>
          </div>
        </div>

        <div class="cmp-chart-box">
          <div ref="chartRef" class="echart-canvas" />
          <div
            v-if="!hasChartData"
            class="chart-placeholder"
          >
            完成工况求解后将自动渲染水力时程 / 分布 / 对比图表
          </div>
        </div>
      </div>

      <!-- Tab 2: Same-source Report Preview -->
      <CalibrationPanel v-else-if="workbenchState.bottomTab === 'calibration'" />
      <div v-else-if="workbenchState.bottomTab === 'report'" class="report-preview-layout">
        <template v-if="workbenchState.reportPreview">
          <div class="rp-summary">
            <div class="rp-title">{{ workbenchState.reportPreview.view_model.metadata.report_title }}</div>
            <div class="rp-meta mono">
              ID: {{ workbenchState.reportPreview.view_model.metadata.report_id }} ·
              引擎: {{ workbenchState.reportPreview.view_model.metadata.engine_name }} ·
              时间: {{ workbenchState.reportPreview.view_model.metadata.generated_at }}
            </div>
            <div class="rp-disclaimer">
              {{ workbenchState.reportPreview.view_model.four_axis.overall_disclaimer }}
            </div>
            <div class="rp-sections">
              <div
                v-for="sec in workbenchState.reportPreview.view_model.sections"
                :key="sec.section_number"
                class="rp-sec-item"
              >
                <b>{{ sec.section_number }}. {{ sec.title }}</b>
                <span>{{ sec.summary }}</span>
              </div>
            </div>
          </div>

          <div class="rp-figures">
            <div
              v-for="fig in workbenchState.reportPreview.figures"
              :key="fig.figure_id"
              class="rp-fig-card"
            >
              <div class="rp-fig-cap">{{ fig.figure_number }} · {{ fig.caption }}</div>
              <!-- Same-source deterministic SVG rendered safely via Blob URL <img> (blocks script execution) -->
              <div class="rp-svg-frame">
                <img
                  v-if="svgBlobUrls[fig.figure_id]"
                  :src="svgBlobUrls[fig.figure_id]"
                  :alt="fig.caption"
                  class="rp-svg-img"
                />
              </div>
            </div>
            <div v-if="workbenchState.reportPreview.figures.length === 0" class="cmp-empty">
              当前工况无配套图表
            </div>
          </div>
        </template>

        <div v-else class="cmp-empty full-w">
          <p v-if="workbenchState.busy.previewingReport">正在组装 ReportViewModel 并渲染同源高清矢量图表...</p>
          <p v-else>请先运行当前工况求解，随后点击「刷新同源预览」查看与导出 Word 完全一致的章节与高清图表。</p>
        </div>
      </div>

      <ParetoOptimizerPanel v-if="workbenchState.bottomTab === 'pareto'" />
    </div>
  </section>
</template>

<style scoped>
.bottom-drawer {
  height: 296px;
  min-height: 240px;
  background: var(--bg-surface);
  border-top: 1px solid var(--border-strong);
  display: flex;
  flex-direction: column;
  flex-shrink: 0;
  z-index: 20;
}

.bottom-drawer.expanded { height: clamp(320px, 46vh, 480px); }

.drawer-bar {
  height: 36px;
  padding: 0 10px;
  background: var(--bg-subtle);
  border-bottom: 1px solid var(--border);
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-shrink: 0;
  overflow-x: auto;
  white-space: nowrap;
}

.drawer-tabs {
  display: flex;
  align-items: center;
  gap: 4px;
}

.dtab {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 28px;
  padding: 0 10px;
  border: 1px solid transparent;
  border-radius: var(--radius-sm);
  background: transparent;
  color: var(--ink-secondary);
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
}

.dtab.active {
  background: var(--bg-surface);
  color: var(--brand);
  border-color: var(--border);
}

.drawer-controls {
  display: flex;
  align-items: center;
  gap: 8px;
}

.base-selector {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 11.5px;
  color: var(--ink-secondary);
}

.select-sm {
  width: 190px;
  height: 26px;
  padding: 2px 6px;
  font-size: 12px;
}

.drawer-body {
  flex: 1;
  min-height: 0;
  overflow: hidden;
}

.cmp-layout {
  height: 100%;
  display: grid;
  grid-template-columns: 1.15fr 1fr;
}

.cmp-tables {
  border-right: 1px solid var(--border);
  display: flex;
  flex-direction: column;
  min-height: 0;
}

.cmp-header-strip {
  padding: 6px 10px;
  background: #fbfcfe;
  border-bottom: 1px solid #ebf0f5;
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 12px;
}

.cost-pill {
  color: var(--brand);
}

.cmp-scroll {
  flex: 1;
  overflow-y: auto;
  padding: 6px 10px;
}

.rule-delta-sec {
  margin-top: 10px;
}

.rd-title {
  font-size: 11.5px;
  font-weight: 700;
  color: var(--ink-secondary);
  margin-bottom: 4px;
}

.cmp-chart-box {
  position: relative;
  height: 100%;
  padding: 6px;
}

.echart-canvas {
  width: 100%;
  height: 100%;
}

.chart-placeholder {
  position: absolute;
  inset: 0;
  display: flex;
  align-items: center;
  justify-content: center;
  font-size: 12px;
  color: var(--ink-muted);
  pointer-events: none;
}

.cmp-empty {
  height: 100%;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 18px;
  text-align: center;
  color: var(--ink-muted);
  font-size: 12px;
}

.full-w {
  width: 100%;
}

.report-preview-layout {
  height: 100%;
  display: grid;
  grid-template-columns: 1fr 1.25fr;
}

.rp-summary {
  padding: 10px 12px;
  border-right: 1px solid var(--border);
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.rp-title {
  font-size: 13px;
  font-weight: 700;
  color: var(--ink-primary);
}

.rp-meta {
  font-size: 11px;
  color: var(--ink-muted);
}

.rp-disclaimer {
  font-size: 11.5px;
  padding: 6px 8px;
  border-radius: 4px;
  background: var(--warn-bg);
  border: 1px solid var(--warn-border);
  color: #7c4907;
}

.rp-sections {
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.rp-sec-item {
  font-size: 11.5px;
  display: flex;
  flex-direction: column;
  padding-bottom: 4px;
  border-bottom: 1px dashed #e6ecf3;
}

.rp-sec-item span {
  color: var(--ink-secondary);
}

.rp-figures {
  padding: 8px 10px;
  overflow-y: auto;
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(280px, 1fr));
  gap: 8px;
  align-content: start;
}

.rp-fig-card {
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  padding: 6px;
  background: var(--bg-surface);
}

.rp-fig-cap {
  font-size: 11px;
  font-weight: 600;
  color: var(--ink-secondary);
  margin-bottom: 4px;
}

.rp-svg-frame .rp-svg-img {
  width: 100%;
  height: auto;
  display: block;
}

.spin {
  animation: spin 1s linear infinite;
}

@keyframes spin {
  to {
    transform: rotate(360deg);
  }
}
</style>
