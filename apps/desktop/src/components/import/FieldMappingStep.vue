<script setup lang="ts">
import { Save, Table2 } from "lucide-vue-next";
import { importWizardState, saveMapping } from "../../stores/importWizard";
import type { FieldMappingConfig } from "../../types/hydrograph";

const FIELD_DEFS: Array<{ key: keyof FieldMappingConfig; label: string; hint: string }> = [
  { key: "id_column", label: "构件编号列 (ID)", hint: "井号 / 管段号" },
  { key: "from_node_column", label: "上游 / 起点节点列", hint: "FromNode / 上游井" },
  { key: "to_node_column", label: "下游 / 终点节点列", hint: "ToNode / 下游井" },
  { key: "diameter_column", label: "管径 / 规格列", hint: "区分 DN / De / Φ / 内径" },
  { key: "shape_column", label: "断面类型列", hint: "CIRCULAR / RECT_CLOSED 等" },
  { key: "length_column", label: "实测/设计管长列 (m)", hint: "与几何长度交叉校验 LEN-01" },
  { key: "invert_elevation_column", label: "井底/节点高程列 (m)", hint: "空白绝不自动置零" },
  { key: "ground_elevation_column", label: "地面/井盖高程列 (m)", hint: "校验 ELE-01 井盖≥井底" },
  { key: "max_depth_column", label: "井深列 (m)", hint: "SWMM MaxDepth" },
  { key: "roughness_column", label: "粗糙度列 (C 或 n)", hint: "EPANET H-W / SWMM Manning" },
  { key: "material_column", label: "管材列", hint: "球墨铸铁 / PE100 / 钢筋混凝土" },
  { key: "demand_column", label: "基本需水量列 (L/s)", hint: "EPANET Junction Demand" },
  { key: "head_column", label: "水源总水头列 (m)", hint: "EPANET Reservoir Head" },
  { key: "in_offset_column", label: "入口偏移/管底列", hint: "随 SWMM LINK_OFFSETS 语义解释" },
  { key: "out_offset_column", label: "出口偏移/管底列", hint: "随 SWMM LINK_OFFSETS 语义解释" },
  { key: "inflow_column", label: "旱季/节点入流列 (m³/s)", hint: "SWMM Inflow" },
  { key: "x_column", label: "X 坐标列", hint: "表格点位 X" },
  { key: "y_column", label: "Y 坐标列", hint: "表格点位 Y" },
  { key: "node_kind_column", label: "节点类型列", hint: "Junction / Reservoir / Outfall" },
  { key: "system_column", label: "系统分区列", hint: "给水 / 雨水 / 污水" },
];
</script>

<template>
  <div class="step-pane">
    <div class="step-header">
      <div>
        <h3>④ 属性字段映射与工程口径参数</h3>
        <p class="hint">
          缺测值严格保留为 Missing，绝不静默转零；管径文本将保留 DN / De / Φ / 内径原文与歧义标志供体检确认。
        </p>
      </div>
      <button
        class="btn primary"
        :disabled="importWizardState.busy.updatingMapping"
        @click="saveMapping"
      >
        <Save :size="14" />
        {{ importWizardState.busy.updatingMapping ? "保存中..." : "保存字段映射" }}
      </button>
    </div>

    <div class="policy-bar">
      <div v-if="importWizardState.mapping.target_engine === 'Swmm'" class="policy-item">
        <label>SWMM LINK_OFFSETS 语义</label>
        <select v-model="importWizardState.mapping.link_offsets_mode" class="select">
          <option value="Depth">DEPTH（相对井底深度偏移）</option>
          <option value="Elevation">ELEVATION（绝对管底高程）</option>
        </select>
      </div>
      <div class="policy-item">
        <label>端点吸附搜索容差 (m)</label>
        <input
          v-model.number="importWizardState.mapping.snap_tolerance_m"
          type="number"
          step="0.1"
          min="0.05"
          class="input compact"
        />
      </div>
      <div class="policy-item">
        <label>标注文字关联搜索半径 (m)</label>
        <input
          v-model.number="importWizardState.mapping.label_search_radius_m"
          type="number"
          step="0.5"
          min="1"
          class="input compact"
        />
      </div>
      <div class="policy-item">
        <label>实测/几何管长差异预警阈值</label>
        <input
          v-model.number="importWizardState.mapping.max_length_diff_ratio"
          type="number"
          step="0.01"
          min="0.01"
          max="1"
          class="input compact"
        />
      </div>
    </div>

    <div class="columns-bar">
      <Table2 :size="14" />
      <span>已识别来源字段（{{ importWizardState.availableColumns.length }} 列）：</span>
      <span class="mono cols-list">
        {{ importWizardState.availableColumns.join(" · ") || "（仅几何底图，无表格列）" }}
      </span>
    </div>

    <div class="field-grid">
      <div v-for="f in FIELD_DEFS" :key="f.key" class="field-card">
        <label>{{ f.label }}</label>
        <select v-model="importWizardState.mapping.fields[f.key]" class="select">
          <option :value="undefined">自动匹配常见别名 / 未映射</option>
          <option v-for="col in importWizardState.availableColumns" :key="col" :value="col">
            {{ col }}
          </option>
        </select>
        <span class="sub-hint">{{ f.hint }}</span>
      </div>
    </div>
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
.policy-bar {
  display: flex;
  flex-wrap: wrap;
  gap: 14px;
  padding: 10px 12px;
  background: var(--bg-surface);
  border: 1px solid var(--border);
  border-radius: 8px;
}
.policy-item {
  display: flex;
  flex-direction: column;
  gap: 4px;
}
.policy-item label {
  font-size: 11px;
  color: var(--text-secondary);
}
.columns-bar {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 12px;
  color: var(--text-secondary);
  flex-wrap: wrap;
}
.cols-list {
  color: var(--text-primary);
  font-size: 11px;
}
.field-grid {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 10px;
}
.field-card {
  display: flex;
  flex-direction: column;
  gap: 4px;
  padding: 8px 10px;
  border: 1px solid var(--border);
  border-radius: 6px;
  background: var(--bg-surface);
}
.field-card label {
  font-size: 12px;
  font-weight: 600;
}
.sub-hint {
  font-size: 11px;
  color: var(--text-muted);
}
.input,
.select {
  padding: 5px 8px;
  border: 1px solid var(--border);
  border-radius: 5px;
  background: var(--bg-app);
  color: var(--text-primary);
  font-size: 12px;
}
.input.compact {
  width: 110px;
}
</style>
