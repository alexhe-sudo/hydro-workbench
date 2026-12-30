<script setup lang="ts">
import { computed, ref } from "vue";
import { Layers, Save, Filter } from "lucide-vue-next";
import { importWizardState, saveMapping } from "../../stores/importWizard";
import type { LayerRole } from "../../types/hydrograph";

const filterText = ref("");

const ROLE_OPTIONS: Array<{ value: LayerRole; label: string }> = [
  { value: "unmapped", label: "未映射（体检阻断 MAP-01）" },
  { value: "water_pipe", label: "给水管段 (Pipe)" },
  { value: "drainage_conduit", label: "排水管渠 (Conduit)" },
  { value: "node_point", label: "节点 / 检查井 (Junction)" },
  { value: "reservoir_or_source", label: "水源 / 水库 (Reservoir)" },
  { value: "outfall", label: "排放口 (Outfall)" },
  { value: "storage_or_tank", label: "水池 / 调蓄池 (Tank/Storage)" },
  { value: "equipment", label: "设备 (泵 / 阀 / 堰 / 孔口)" },
  { value: "label_text", label: "管径 / 编号标注文字" },
  { value: "ignore", label: "忽略图层（建筑/道路辅助线）" },
];

const filteredLayers = computed(() => {
  const q = filterText.value.trim().toLowerCase();
  return importWizardState.layers.filter((l) => !q || l.layer_name.toLowerCase().includes(q));
});

function getRule(layerName: string) {
  let found = importWizardState.mapping.layers.find((r) => r.layer_name === layerName);
  if (!found) {
    found = { layer_name: layerName, role: "unmapped", system_tag: null, default_material: null };
    importWizardState.mapping.layers.push(found);
  }
  return found;
}

function summarizeKinds(kinds: Record<string, number>): string {
  return Object.entries(kinds)
    .map(([k, v]) => `${k}×${v}`)
    .join(", ");
}
</script>

<template>
  <div class="step-pane">
    <div class="step-header">
      <div>
        <h3>② 图层语义映射与系统分区</h3>
        <p class="hint">
          为每个底图图层显式指定工程角色与系统标识（如“给水”“雨水”“污水”）。不同系统的相邻管线禁止盲吸附合并。
        </p>
      </div>
      <button
        class="btn primary"
        :disabled="importWizardState.busy.updatingMapping"
        @click="saveMapping"
      >
        <Save :size="14" />
        {{ importWizardState.busy.updatingMapping ? "保存中..." : "保存图层映射" }}
      </button>
    </div>

    <div class="filter-bar">
      <Filter :size="14" />
      <input v-model="filterText" class="input" placeholder="按图层名称筛选..." />
      <span class="count-badge">
        <Layers :size="13" /> 共 {{ importWizardState.layers.length }} 个图层
      </span>
    </div>

    <div v-if="filteredLayers.length === 0" class="empty-box">
      暂未检测到图层信息，请先在第一步添加来源文件。
    </div>

    <table v-else class="data-table">
      <thead>
        <tr>
          <th>图层名</th>
          <th>实体数</th>
          <th>图元构成</th>
          <th>工程角色</th>
          <th>系统标识（防跨系统误吸）</th>
        </tr>
      </thead>
      <tbody>
        <tr v-for="layer in filteredLayers" :key="layer.layer_name">
          <td class="mono layer-name">{{ layer.layer_name }}</td>
          <td class="mono">{{ layer.entity_count }}</td>
          <td class="kinds-cell">{{ summarizeKinds(layer.geometry_kinds) }}</td>
          <td>
            <select v-model="getRule(layer.layer_name).role" class="select">
              <option v-for="opt in ROLE_OPTIONS" :key="opt.value" :value="opt.value">
                {{ opt.label }}
              </option>
            </select>
          </td>
          <td>
            <input
              v-model="getRule(layer.layer_name).system_tag"
              class="input compact"
              placeholder="例如：给水 / 雨水 / 污水"
            />
          </td>
        </tr>
      </tbody>
    </table>
  </div>
</template>

<style scoped>
.step-pane {
  display: flex;
  flex-direction: column;
  gap: 12px;
}
.step-header {
  display: flex;
  justify-content: space-between;
  align-items: flex-start;
  gap: 12px;
}
.step-header h3 {
  margin: 0 0 4px;
  font-size: 15px;
}
.hint {
  margin: 0;
  font-size: 12px;
  color: var(--text-secondary);
}
.filter-bar {
  display: flex;
  align-items: center;
  gap: 8px;
}
.input {
  flex: 1;
  padding: 6px 10px;
  border: 1px solid var(--border);
  border-radius: 5px;
  background: var(--bg-app);
  color: var(--text-primary);
  font-size: 12px;
}
.input.compact {
  width: 140px;
  flex: none;
}
.select {
  padding: 5px 8px;
  border: 1px solid var(--border);
  border-radius: 5px;
  background: var(--bg-app);
  color: var(--text-primary);
  font-size: 12px;
}
.count-badge {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  font-size: 12px;
  color: var(--text-secondary);
}
.empty-box {
  padding: 24px;
  text-align: center;
  border: 1px dashed var(--border);
  border-radius: 8px;
  font-size: 12px;
  color: var(--text-secondary);
}
.data-table {
  width: 100%;
  border-collapse: collapse;
  font-size: 12px;
}
.data-table th,
.data-table td {
  padding: 7px 8px;
  border-bottom: 1px solid var(--border);
  text-align: left;
}
.data-table th {
  background: var(--bg-surface);
  color: var(--text-secondary);
  font-weight: 600;
}
.layer-name {
  font-weight: 600;
}
.kinds-cell {
  font-size: 11px;
  color: var(--text-secondary);
}
</style>
