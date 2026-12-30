<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import * as echarts from "echarts";
import { FileUp, ChartSpline, Download } from "lucide-vue-next";
import { activeTreeNode, workbenchState as state } from "../stores/workbench";
import { availableMetrics, chartSeries, useCalibration, type CalibrationResult } from "../stores/calibration";

const labels: Record<string, string> = {
  pressure_mpa: "压力", velocity_ms: "流速", depth_m: "水深",
  flooding_m3s: "溢流量", fill_ratio: "充满度", flow_m3s: "流量",
};

const { busy, result, error, fileName, run, readFile, reset } = useCalibration(
  request => invoke<CalibrationResult>("compare_observations", { request })
);
const meta = computed(() => {
  const m = state.resultMeta;
  const last = activeTreeNode.value?.latest_run;
  return m && !state.busy.running && last?.status === "success" && last.run_id === m.run_id &&
    state.activeProjectId === m.project_id && state.activeScenarioId === m.scenario_id ? m : null;
});
const options = computed(() => availableMetrics(meta.value));
const metric = ref("");
const objectId = ref("");
const spec = computed(() => options.value.find(x => x.metric === metric.value));
const observedUnit = ref("");
const unitChoices: Record<string, string[]> = {
  MPa: ["kPa", "Pa", "mH₂O", "psi"], m: ["cm", "mm", "ft"], "m/s": ["cm/s", "ft/s"],
  "m3/s": ["L/s", "m³/h", "ft³/s"], ratio: ["%"],
};
const matchingUnit = computed(() => !!fileName.value && observedUnit.value === spec.value?.unit);
const selected = computed(() => spec.value?.element_kind === "node" ? state.selectedNodeIds[0] : state.selectedLinkIds[0]);
const kind = computed(() => spec.value?.element_kind === "node" ? "节点" : "管段");
const file = ref<HTMLInputElement>();
let pickingFor: typeof target.value = null;
const plot = ref<HTMLDivElement>();
const target = computed(() => {
  const m = meta.value;
  const s = spec.value;
  if (!m || !s || !objectId.value.trim()) return null;
  return { project_id: m.project_id, scenario_id: m.scenario_id, run_id: m.run_id,
    model_hash: m.model_hash, metric: s.metric, unit: s.unit, element_id: objectId.value.trim() };
});

watch(meta, () => {
  metric.value = options.value[0]?.metric ?? "";
  objectId.value = selected.value ?? "";
  reset();
}, { immediate: true, flush: "sync" });
watch(metric, () => { objectId.value = selected.value ?? ""; }, { flush: "sync" });
watch(selected, id => { if (id) objectId.value = id; });
watch(target, () => { reset(); observedUnit.value = ""; }, { flush: "sync" });
onBeforeUnmount(reset);

function openFile() {
  pickingFor = target.value;
  file.value?.click();
}

function pick(ev: Event) {
  const input = ev.target as HTMLInputElement;
  const picked = input.files?.[0];
  input.value = "";
  if (picked && target.value && pickingFor === target.value) {
    observedUnit.value = "";
    void readFile(picked);
  }
  pickingFor = null;
}

function downloadTemplate() {
  const t = target.value;
  if (!t || !meta.value) return;
  const rows = meta.value.time_seconds.slice(0, 20000).map(seconds => seconds + ",");
  const blob = new Blob(["time_seconds,value\r\n", rows.join("\r\n"), "\r\n"], { type: "text/csv;charset=utf-8" });
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = ["观测", t.element_id, t.metric, t.unit].join("-").replace(/[^\p{L}\p{N}._-]/gu, "_") + ".csv";
  link.click();
  window.setTimeout(() => URL.revokeObjectURL(url), 1000);
}

function display(value: number) {
  return Number(value.toPrecision(5)).toString();
}

watch([result, plot], ([data, el], _, cleanup) => {
  if (!data || !el) return;
  const chart = echarts.init(el);
  const { observed: obs, simulated: sim } = chartSeries(data.points, meta.value?.time_seconds ?? []);
  chart.setOption({
    animation: false, color: ["#145388", "#cd651b"],
    tooltip: { trigger: "axis", renderMode: "richText", confine: true },
    legend: { right: 6, top: 0, textStyle: { fontSize: 11 } },
    grid: { left: 10, right: 19, top: 41, bottom: 31, containLabel: true },
    xAxis: { type: "value", name: "相对时间 (s)", nameLocation: "middle", nameGap: 25, min: "dataMin", max: "dataMax", axisLabel: { hideOverlap: true } },
    yAxis: { type: "value", scale: true, name: data.unit, nameLocation: "end", splitNumber: 4, splitLine: { lineStyle: { color: "#e2ebf3" } } },
    series: [
      { name: "模拟", type: "line", data: sim, showSymbol: sim.length < 40, connectNulls: false, symbolSize: 5 },
      { name: "实测", type: "scatter", data: obs, symbolSize: 7 },
    ],
  });
  const observer = new ResizeObserver(() => chart.resize());
  observer.observe(el);
  cleanup(() => { observer.disconnect(); chart.dispose(); });
}, { flush: "post" });
</script>

<template>
  <div v-if="!options.length" class="empty">
    <ChartSpline :size="26" />
    <b>{{ state.busy.running ? "正在求解，请稍候" : "暂无可比对的时序" }}</b>
    请完成当前工况求解，保留至少两个有效报告时刻的对象结果。
  </div>
  <div v-else class="calibration">
    <form @submit.prevent="target && matchingUnit && run(target)">
      <label>模拟指标
        <select class="select" v-model="metric">
          <option v-for="s in options" :key="s.metric" :value="s.metric">
            {{ s.element_kind === 'node' ? '节点' : '管段' }}{{ labels[s.metric] ?? s.metric }} ({{ s.unit }})
          </option>
        </select>
      </label>
      <label>{{ kind }}编号
        <input class="input" v-model="objectId" :placeholder="'在地图上选取或输入' + kind + '编号'" />
      </label>
      <div class="file-row">
        <input ref="file" hidden type="file" accept=".csv,text/csv" @change="pick" />
        <button type="button" class="btn" :disabled="!target || busy" @click="openFile">
          <FileUp :size="14" />{{ fileName ? "更换" : "选择 CSV" }}
        </button>
        <span v-if="fileName" :title="fileName">{{ fileName }}</span>
        <button v-else type="button" class="btn btn-ghost" :disabled="!target" @click="downloadTemplate"
          title="按报告时刻生成空表，填写后请删除空行，最多取前 2 万行">
          <Download :size="13" />模板
        </button>
      </div>
      <div v-if="!fileName" class="hint">首行 <code>time_seconds,value</code>，填写相对秒数和实测值（{{ spec?.unit }}），删去未测行。UTF-8 · ≤ 1 MiB · 最多 2 万条。</div>
      <template v-else-if="spec">
        <label class="unit-row">实测单位
          <select v-model="observedUnit" class="select" :disabled="busy || !!result" required>
            <option value="" disabled>请按原表选择</option>
            <option v-for="u in [spec.unit, ...(unitChoices[spec.unit] ?? [])]" :key="u" :value="u">
              {{ u === 'ratio' ? '比值（无量纲）' : u === 'm3/s' ? 'm³/s' : u }}
            </option>
          </select>
        </label>
        <span v-if="observedUnit && !matchingUnit" class="hint" role="alert">单位不符，请将原表换算为 {{ spec.unit }} 后重新选择文件。</span>
      </template>
      <button class="btn btn-teal" :disabled="!target || !matchingUnit || busy">{{ busy ? "处理中…" : "比对实测与模拟" }}</button>
    </form>
    <div v-if="result" class="analysis">
      <div class="numbers num">
        <div>配对 / 观测<b>{{ result.matched_count }} / {{ result.observation_count }}</b></div>
        <div>RMSE ({{ result.unit }})<b>{{ display(result.rmse) }}</b></div>
        <div title="纳什效率系数。实测值恒定时无定义。">NSE<b>{{ result.nse === null ? '无定义' : display(result.nse) }}</b></div>
        <div title="模拟减实测的平均值">平均偏差 ({{ result.unit }})<b>{{ display(result.bias) }}</b></div>
      </div>
      <div ref="plot" class="plot" role="img" :aria-label="result.element_id + ' 模拟曲线和实测散点'" />
      <div class="trace" :title="result.run_id + ' · ' + result.source_hash">
        {{ kind }} {{ result.element_id }} · 仅同秒配对 · 偏差为模拟减实测 · 来源 {{ result.source_hash }}
      </div>
    </div>
    <div v-else class="empty" aria-live="polite">
      <template v-if="error"><b>未能完成比对</b><span role="alert">{{ error }}</span></template>
      <template v-else>
        <ChartSpline :size="27" />
        <b>{{ activeTreeNode?.scenario.name }} · {{ meta?.frame_count }} 个报告时刻</b>
        <span>首个时刻 {{ meta?.time_seconds[0] }} s，报告步长 {{ meta?.report_step_seconds }} s。</span>
        <span>至少需要两对同秒数据。比对不会改变模型参数或校准状态。</span>
      </template>
    </div>
  </div>
</template>

<style scoped>
.calibration { height: 100%; display: grid; grid-template-columns: 245px minmax(0,1fr); overflow: auto; color: var(--ink-secondary); font-size: 12px; }
form { display: grid; align-content: start; gap: 10px; padding: 12px 14px; border-right: 1px solid var(--border); background: var(--bg-subtle); }
label { display: grid; gap: 4px; font-weight: 600; }
input, select { width: 100%; font-weight: 400; }
.file-row { display: flex; align-items: center; gap: 8px; min-width: 0; }
.unit-row { grid-template-columns: auto minmax(0, 1fr); align-items: center; }
.unit-row select { min-width: 0; }
.file-row span, .trace { white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.hint, .trace { font-size: 11px; line-height: 1.6; }
.analysis { display: flex; flex-direction: column; min-width: 0; padding: 12px 12px 7px; gap: 6px; container-type: inline-size; }
.numbers { display: grid; grid-template-columns: repeat(4,minmax(0,1fr)); font-size: 11px; gap: 5px; }
.numbers div { border-left: 2px solid var(--border); padding-left: 8px; overflow-wrap: anywhere; }
.numbers div:first-child { border-color: var(--accent-teal); }
.numbers b { display: block; font-size: 16px; color: var(--ink-primary); }
.plot { flex: 1; min-height: 185px; }
.empty { display: flex; flex-direction: column; align-items: center; justify-content: center; text-align: center; gap: 7px; padding: 18px; color: var(--ink-secondary); height: 100%; overflow: auto; }
.empty b, .empty svg { color: var(--brand); }
[role=alert] { color: var(--err); overflow-wrap: anywhere; }
@media (max-width: 1250px) {
  .calibration { grid-template-columns: 202px minmax(225px,1fr); }
  form { padding: 10px; gap: 8px; }
  .file-row { gap: 1px; }
}
@container (max-width: 450px) {
  .numbers { grid-template-columns: repeat(2,1fr); }
  .numbers b { font-size: 14px; }
  .plot { min-height: 155px; }
}
</style>
