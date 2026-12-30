<script setup lang="ts">
import { ref, computed, watch, onMounted, onBeforeUnmount, nextTick } from "vue";
import * as echarts from "echarts";
import { Sparkles, Loader2, ShieldAlert, ArrowUpRight } from "lucide-vue-next";
import {
  workbenchState,
  runDeterministicOptimization,
  loadCandidateIntoPatchPreview,
} from "../stores/workbench";
import { formatCny } from "../types/hydro";

const scatterRef = ref<HTMLDivElement | null>(null);
let scatterChart: echarts.ECharts | null = null;
let resizeObs: ResizeObserver | null = null;

const useSelectedLinksOnly = ref(true);
const includePairwise = ref(false);
const maxCandidates = ref(6);
const maxCostDelta = ref<number | null>(null);
const stepsInput = ref("1,2");

const result = computed(() => workbenchState.optimizationResult);

function parseSteps(): number[] {
  const parsed = stepsInput.value
    .split(/[,，\s]+/)
    .map((s) => Number.parseInt(s.trim(), 10))
    .filter((n) => Number.isFinite(n) && n >= 1 && n <= 8);
  return parsed.length > 0 ? parsed : [1, 2];
}

async function onRunOptimize(): Promise<void> {
  const candidateLinks =
    useSelectedLinksOnly.value && workbenchState.selectedLinkIds.length > 0
      ? [...workbenchState.selectedLinkIds]
      : [];
  await runDeterministicOptimization({
    candidateLinkIds: candidateLinks,
    diameterSteps: parseSteps(),
    includePairwise: includePairwise.value,
    maxCandidates: maxCandidates.value,
    maxCostDeltaCny:
      maxCostDelta.value !== null && Number.isFinite(maxCostDelta.value) && maxCostDelta.value >= 0
        ? maxCostDelta.value
        : null,
  });
}

function disposeScatter(): void {
  if (scatterChart) {
    scatterChart.dispose();
    scatterChart = null;
  }
}

function renderScatter(): void {
  const res = result.value;
  if (!res || !scatterRef.value || res.evaluated.length === 0) {
    disposeScatter();
    return;
  }
  if (scatterChart && scatterChart.getDom() !== scatterRef.value) {
    disposeScatter();
  }
  if (!scatterChart) {
    scatterChart = echarts.init(scatterRef.value);
    scatterChart.on("click", (params) => {
      const datum = params.data as { candidateId?: string } | null | undefined;
      const id = datum?.candidateId;
      if (!id) return;
      const hit = res.evaluated.find((c) => c.candidate_id === id);
      if (hit) {
        void loadCandidateIntoPatchPreview(hit);
      }
    });
  }

  const paretoPoints = res.pareto_front.map((c) => ({
    value: [Number(c.delta_cost_cny.toFixed(2)), Number(c.hydraulic_penalty.toFixed(4))],
    candidateId: c.candidate_id,
    name: c.name,
    violations: c.violation_count,
  }));
  const dominatedPoints = res.evaluated
    .filter((c) => !c.is_pareto_optimal)
    .map((c) => ({
      value: [Number(c.delta_cost_cny.toFixed(2)), Number(c.hydraulic_penalty.toFixed(4))],
      candidateId: c.candidate_id,
      name: c.name,
      violations: c.violation_count,
    }));

  scatterChart.setOption(
    {
      tooltip: {
        trigger: "item",
        formatter: (p: { data?: { name?: string; violations?: number; value?: number[] } }) => {
          const d = p.data;
          if (!d || !d.value) return "";
          return `<b>${d.name}</b><br/>造价增量: ${formatCny(d.value[0])} 元<br/>水力罚分: ${d.value[1]}<br/>违规项数: ${d.violations}<br/><i>点击载入冻结 Patch 预览</i>`;
        },
      },
      legend: {
        top: 2,
        data: ["帕累托前沿", "被支配候选"],
        textStyle: { fontSize: 11 },
      },
      grid: { left: 54, right: 20, top: 30, bottom: 34 },
      xAxis: {
        type: "value",
        name: "造价增量 (CNY)",
        nameLocation: "middle",
        nameGap: 20,
        nameTextStyle: { fontSize: 10.5, color: "#485d74" },
        axisLabel: { fontSize: 10, color: "#485d74" },
        splitLine: { lineStyle: { color: "#e6ecf3" } },
      },
      yAxis: {
        type: "value",
        name: "水力罚分",
        nameTextStyle: { fontSize: 10.5, color: "#485d74" },
        axisLabel: { fontSize: 10, color: "#485d74" },
        splitLine: { lineStyle: { color: "#e6ecf3" } },
      },
      series: [
        {
          name: "帕累托前沿",
          type: "line",
          symbol: "diamond",
          symbolSize: 11,
          lineStyle: { color: "#0d9488", width: 2, type: "dashed" },
          itemStyle: { color: "#0d9488", borderColor: "#ffffff", borderWidth: 1.5 },
          data: paretoPoints,
        },
        {
          name: "被支配候选",
          type: "scatter",
          symbolSize: 8,
          itemStyle: { color: "#94a3b8", opacity: 0.85 },
          data: dominatedPoints,
        },
      ],
    },
    true
  );
  scatterChart.resize();
}

watch(
  [result, () => workbenchState.bottomOpen, () => workbenchState.bottomTab],
  async () => {
    await nextTick();
    if (workbenchState.bottomOpen && workbenchState.bottomTab === "pareto") {
      renderScatter();
    }
  },
  { deep: true }
);

onMounted(() => {
  if (scatterRef.value) {
    resizeObs = new ResizeObserver(() => {
      scatterChart?.resize();
    });
    resizeObs.observe(scatterRef.value);
  }
  void nextTick(renderScatter);
});

onBeforeUnmount(() => {
  resizeObs?.disconnect();
  disposeScatter();
});
</script>

<template>
  <div class="pareto-wrap">
    <div class="opt-toolbar">
      <label class="opt-check">
        <input v-model="useSelectedLinksOnly" type="checkbox" />
        <span>
          仅扫地图选中管段（已选 {{ workbenchState.selectedLinkIds.length }} 条；不选则全网字典序）
        </span>
      </label>
      <label class="opt-check">
        <input v-model="includePairwise" type="checkbox" />
        <span>含两管组合</span>
      </label>
      <label class="opt-field">
        <span>步长</span>
        <input v-model="stepsInput" class="input mono step-in" />
      </label>
      <label class="opt-field">
        <span>最多候选</span>
        <input v-model.number="maxCandidates" type="number" min="1" max="64" class="input num small-in" />
      </label>
      <label class="opt-field">
        <span>造价上限(元)</span>
        <input
          v-model.number="maxCostDelta"
          type="number"
          min="0"
          placeholder="不限"
          class="input num cost-in"
        />
      </label>
      <button
        class="btn btn-sm btn-primary"
        :disabled="!workbenchState.activeScenarioId || workbenchState.busy.optimizing"
        @click="onRunOptimize"
      >
        <Loader2 v-if="workbenchState.busy.optimizing" :size="12" class="spin" />
        <Sparkles v-else :size="12" />
        {{ workbenchState.busy.optimizing ? "确定性寻优中…" : "启动确定性寻优" }}
      </button>
    </div>

    <div v-if="!result" class="pareto-empty">
      配置参数并点击 <b>「启动确定性寻优」</b>，系统将在隔离沙箱中按 0C8 项目硬约束共同校验并筛选多目标帕累托前沿（不污染正式工况树）。
    </div>

    <div v-else class="pareto-grid">
      <div class="chart-pane">
        <div class="pane-head">
          <span>帕累托前沿散点图（修订 #{{ result.constraint_revision }} · 实测 {{ result.runs_executed }} 组）</span>
          <span class="mono fp-tag">{{ result.deterministic_fingerprint.slice(0, 18) }}…</span>
        </div>
        <div ref="scatterRef" class="scatter-box" />
      </div>

      <div class="table-pane">
        <div class="pane-head">
          <span>帕累托非支配推荐方案（{{ result.pareto_front.length }}）</span>
          <span v-if="result.rejected.length > 0" class="badge badge-warn">
            <ShieldAlert :size="10" />
            硬约束/预算拦截 {{ result.rejected.length }}
          </span>
        </div>

        <div class="cand-list">
          <div
            v-for="c in result.pareto_front"
            :key="c.candidate_id"
            class="cand-row"
            :class="{ selected: workbenchState.selectedCandidateId === c.candidate_id }"
          >
            <div class="cand-main">
              <span class="cand-name">{{ c.name }}</span>
              <span class="mono cand-nums">
                违规 {{ c.violation_count }} · 罚分 {{ c.hydraulic_penalty.toFixed(3) }} · 价差 {{ formatCny(c.delta_cost_cny) }} 元
              </span>
            </div>
            <button class="btn btn-sm" @click="loadCandidateIntoPatchPreview(c)">
              <ArrowUpRight :size="11" />
              载入预览
            </button>
          </div>

          <div v-if="result.rejected.length > 0" class="rej-box">
            <div class="rej-title">已拦截候选（共享 0C8 硬约束 / 造价预算）</div>
            <div v-for="r in result.rejected.slice(0, 6)" :key="r.candidate_id" class="rej-row mono">
              <span>{{ r.candidate_id }}</span>
              <span class="badge badge-err">{{ r.reason }}</span>
              <span v-if="r.violated_constraint_ids.length > 0">
                [{{ r.violated_constraint_ids.join(", ") }}]
              </span>
            </div>
          </div>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.pareto-wrap {
  display: flex;
  flex-direction: column;
  gap: 8px;
  height: 100%;
}

.opt-toolbar {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px 12px;
  padding: 6px 8px;
  background: var(--bg-subtle);
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  font-size: 11.5px;
}

.opt-check,
.opt-field {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  color: var(--ink-secondary);
}

.step-in {
  width: 58px;
}

.small-in {
  width: 54px;
}

.cost-in {
  width: 90px;
}

.pareto-empty {
  padding: 24px 12px;
  text-align: center;
  font-size: 12px;
  color: var(--ink-muted);
}

.pareto-grid {
  display: grid;
  grid-template-columns: 1.1fr 1fr;
  gap: 10px;
  min-height: 190px;
  flex: 1;
}

.chart-pane,
.table-pane {
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  background: var(--bg-surface);
  padding: 8px;
  display: flex;
  flex-direction: column;
  gap: 6px;
  min-height: 0;
}

.pane-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  font-size: 11.5px;
  font-weight: 600;
  color: var(--ink-primary);
}

.fp-tag {
  font-size: 10px;
  color: var(--ink-muted);
  font-weight: 400;
}

.scatter-box {
  width: 100%;
  flex: 1;
  min-height: 165px;
}

.cand-list {
  flex: 1;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.cand-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 6px 8px;
  border: 1px solid var(--border);
  border-radius: 4px;
  background: #fbfdff;
}

.cand-row.selected {
  border-color: #0d9488;
  background: #f0fdfa;
}

.cand-main {
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 0;
}

.cand-name {
  font-size: 11.5px;
  font-weight: 600;
  color: var(--ink-primary);
}

.cand-nums {
  font-size: 10.5px;
  color: var(--ink-secondary);
}

.rej-box {
  margin-top: 4px;
  padding: 6px 8px;
  border: 1px solid #f3c4c4;
  border-radius: 4px;
  background: #fff7f7;
  display: flex;
  flex-direction: column;
  gap: 3px;
}

.rej-title {
  font-size: 11px;
  font-weight: 600;
  color: #991b1b;
}

.rej-row {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 10.5px;
  color: #7f1d1d;
}
</style>
