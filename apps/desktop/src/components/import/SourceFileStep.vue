<script setup lang="ts">
import { ref } from "vue";
import { Upload, FileSpreadsheet, FileCode2, FileJson, Plus, AlertCircle } from "lucide-vue-next";
import {
  importWizardState,
  createImportSession,
  pickAndAddSourceFiles,
  addSourceFiles,
} from "../../stores/importWizard";
import type { ModelKind } from "../../types/hydrograph";

const selectedEngine = ref<ModelKind>(importWizardState.mapping.target_engine);
const manualPath = ref("");
const projectName = ref("");

async function handleCreateSession(): Promise<void> {
  await createImportSession(selectedEngine.value, projectName.value.trim() || undefined);
}

async function handleAddManualPath(): Promise<void> {
  const trimmed = manualPath.value.trim();
  if (!trimmed) return;
  const ok = await addSourceFiles([trimmed]);
  if (ok) manualPath.value = "";
}

function formatBytes(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KiB`;
  return `${(n / (1024 * 1024)).toFixed(2)} MiB`;
}
</script>

<template>
  <div class="step-pane">
    <div class="step-header">
      <h3>① 工程来源文件与目标引擎</h3>
      <p class="hint">
        支持 ASCII DXF、Excel (.xlsx)、CSV 与 GeoJSON 多源组合导入。所有源文件在读取时按字节快照计算 BLAKE3 指纹冻结，绝不覆写原文件。
      </p>
    </div>

    <div v-if="!importWizardState.session" class="init-card">
      <div class="form-row">
        <label>目标求解引擎</label>
        <div class="engine-toggle">
          <button
            class="engine-btn"
            :class="{ active: selectedEngine === 'Epanet' }"
            @click="selectedEngine = 'Epanet'"
          >
            EPANET 2.2（给水压力管网）
          </button>
          <button
            class="engine-btn"
            :class="{ active: selectedEngine === 'Swmm' }"
            @click="selectedEngine = 'Swmm'"
          >
            SWMM 5.2（雨污水重力/压力管网）
          </button>
        </div>
      </div>

      <div v-if="!importWizardState.boundProjectId" class="form-row">
        <label>新建项目名称（可选）</label>
        <input
          v-model="projectName"
          type="text"
          class="input"
          placeholder="例如：滨海片区给水管网改造工程"
        />
      </div>
      <div v-else class="reimport-banner">
        <AlertCircle :size="15" />
        <span>
          当前为既有项目重导入模式（项目 <code>{{ importWizardState.boundProjectId }}</code>，基准工况
          <code>{{ importWizardState.boundBaseScenarioId ?? "根工况" }}</code>）。提交后将生成新子工况，原工况与硬约束历史完整保留。
        </span>
      </div>

      <button
        class="btn primary"
        :disabled="importWizardState.busy.creating"
        @click="handleCreateSession"
      >
        {{ importWizardState.busy.creating ? "正在创建草稿会话..." : "创建独立导入草稿会话" }}
      </button>
    </div>

    <div v-else class="sources-section">
      <div class="toolbar-row">
        <button
          class="btn primary"
          :disabled="importWizardState.busy.addingSource"
          @click="pickAndAddSourceFiles"
        >
          <Upload :size="14" />
          {{ importWizardState.busy.addingSource ? "正在安全解析并冻结..." : "选择工程底图 / 台账文件" }}
        </button>

        <div class="manual-input-group">
          <input
            v-model="manualPath"
            type="text"
            class="input"
            placeholder="或输入本地文件路径（.dxf / .xlsx / .csv / .geojson）"
            @keyup.enter="handleAddManualPath"
          />
          <button
            class="btn"
            :disabled="!manualPath.trim() || importWizardState.busy.addingSource"
            @click="handleAddManualPath"
          >
            <Plus :size="14" />
            添加
          </button>
        </div>
      </div>

      <div class="format-note">
        <span>支持格式：ASCII DXF / .xlsx / .csv (UTF-8) / .geojson</span>
        <span class="muted">· DWG、二进制 DXF 与旧版 .xls 将自动识别并提示转换路径</span>
      </div>

      <div v-if="importWizardState.sources.length === 0" class="empty-box">
        尚未添加任何来源文件。建议至少添加 1 份管线几何文件（DXF / GeoJSON）及 1 份属性台账（XLSX / CSV）。
      </div>

      <table v-else class="data-table">
        <thead>
          <tr>
            <th>文件名</th>
            <th>类型</th>
            <th>大小</th>
            <th>实体/记录数</th>
            <th>编码 / 工作表</th>
            <th>BLAKE3 指纹</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="s in importWizardState.sources" :key="s.source_id">
            <td class="cell-name">
              <FileCode2 v-if="s.kind === 'dxf'" :size="14" />
              <FileSpreadsheet v-else-if="s.kind === 'xlsx' || s.kind === 'csv'" :size="14" />
              <FileJson v-else :size="14" />
              <span>{{ s.filename }}</span>
            </td>
            <td><span class="tag">{{ s.kind.toUpperCase() }}</span></td>
            <td class="mono">{{ formatBytes(s.byte_size) }}</td>
            <td class="mono">{{ s.entity_count ?? "-" }}</td>
            <td class="mono">
              {{ s.sheets?.length ? s.sheets.join(", ") : (s.encoding ?? "UTF-8") }}
            </td>
            <td class="mono fingerprint" :title="s.content_blake3">
              {{ s.content_blake3.slice(0, 20) }}…
            </td>
          </tr>
        </tbody>
      </table>
    </div>
  </div>
</template>

<style scoped>
.step-pane {
  display: flex;
  flex-direction: column;
  gap: 14px;
}
.step-header h3 {
  margin: 0 0 4px;
  font-size: 15px;
  color: var(--text-primary);
}
.hint {
  margin: 0;
  font-size: 12px;
  color: var(--text-secondary);
}
.init-card {
  display: flex;
  flex-direction: column;
  gap: 14px;
  padding: 16px;
  background: var(--bg-surface);
  border: 1px solid var(--border);
  border-radius: 8px;
}
.form-row {
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.form-row label {
  font-size: 12px;
  font-weight: 600;
  color: var(--text-secondary);
}
.engine-toggle {
  display: flex;
  gap: 10px;
}
.engine-btn {
  flex: 1;
  padding: 10px 14px;
  border: 1px solid var(--border);
  border-radius: 6px;
  background: var(--bg-app);
  color: var(--text-primary);
  cursor: pointer;
  font-size: 13px;
  text-align: left;
}
.engine-btn.active {
  border-color: #145388;
  background: rgba(20, 83, 136, 0.1);
  color: #145388;
  font-weight: 600;
}
.reimport-banner {
  display: flex;
  align-items: flex-start;
  gap: 8px;
  padding: 10px 12px;
  background: #fef9c3;
  border: 1px solid #f59e0b;
  border-radius: 6px;
  font-size: 12px;
  color: #78350f;
}
.toolbar-row {
  display: flex;
  gap: 10px;
  align-items: center;
  flex-wrap: wrap;
}
.manual-input-group {
  flex: 1;
  min-width: 260px;
  display: flex;
  gap: 6px;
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
.format-note {
  font-size: 11px;
  color: var(--text-secondary);
}
.muted {
  color: var(--text-muted);
}
.empty-box {
  padding: 28px;
  text-align: center;
  border: 1px dashed var(--border);
  border-radius: 8px;
  color: var(--text-secondary);
  font-size: 12px;
}
.data-table {
  width: 100%;
  border-collapse: collapse;
  font-size: 12px;
}
.data-table th,
.data-table td {
  padding: 8px 10px;
  border-bottom: 1px solid var(--border);
  text-align: left;
}
.data-table th {
  font-weight: 600;
  color: var(--text-secondary);
  background: var(--bg-surface);
}
.cell-name {
  display: flex;
  align-items: center;
  gap: 6px;
  font-weight: 500;
}
.tag {
  display: inline-block;
  padding: 2px 6px;
  border-radius: 4px;
  background: rgba(20, 83, 136, 0.12);
  color: #145388;
  font-size: 11px;
  font-weight: 600;
}
.fingerprint {
  color: var(--text-muted);
}
</style>
