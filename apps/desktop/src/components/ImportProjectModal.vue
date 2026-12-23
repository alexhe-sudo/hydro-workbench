<script setup lang="ts">
import { ref } from "vue";
import { X, FolderOpen, Sparkles, Loader2 } from "lucide-vue-next";
import { workbenchState, importProject, pushToast } from "../stores/workbench";
import { hydroApi } from "../api/tauri";
import type { SampleModelInfo, ScenarioType } from "../types/hydro";

const projectName = ref("");
const inpPath = ref("");
const scenarioType = ref<ScenarioType>("Normal");
const notes = ref("");

async function onBrowseInp(): Promise<void> {
  try {
    const picked = await hydroApi.pickInpFile();
    if (!picked) return;
    inpPath.value = picked;
    if (!projectName.value.trim()) {
      const base = picked.split(/[\\/]/).pop()?.replace(/\.inp$/i, "") ?? "新建管网项目";
      projectName.value = base;
    }
  } catch (err) {
    pushToast("err", `打开文件对话框失败：${String(err)}`);
  }
}

function applySample(sample: SampleModelInfo): void {
  projectName.value = sample.label;
  inpPath.value = sample.path;
  scenarioType.value = sample.scenario_type;
  notes.value = sample.description;
}

async function onSubmit(): Promise<void> {
  if (!projectName.value.trim() || !inpPath.value.trim()) {
    pushToast("warn", "请填写项目名称并选择 .inp 文件路径");
    return;
  }
  const ok = await importProject({
    name: projectName.value.trim(),
    inpPath: inpPath.value.trim(),
    scenarioType: scenarioType.value,
    notes: notes.value.trim(),
  });
  if (ok) {
    workbenchState.importModalOpen = false;
    projectName.value = "";
    inpPath.value = "";
    notes.value = "";
  }
}
</script>

<template>
  <div v-if="workbenchState.importModalOpen" class="modal-backdrop" @click.self="workbenchState.importModalOpen = false">
    <div class="modal-card">
      <div class="modal-header">
        <h3 class="modal-title">导入给排水管网模型 (.inp)</h3>
        <button class="btn btn-icon btn-ghost" @click="workbenchState.importModalOpen = false">
          <X :size="16" />
        </button>
      </div>

      <div class="modal-body">
        <div v-if="(workbenchState.bootstrap?.sample_models.length ?? 0) > 0" class="samples-box">
          <div class="samples-head">
            <Sparkles :size="13" />
            <span>快速载入仓内官方 / 工程回归算例</span>
          </div>
          <div class="samples-grid">
            <button
              v-for="s in workbenchState.bootstrap?.sample_models ?? []"
              :key="s.id"
              type="button"
              class="sample-item"
              :class="{ active: inpPath === s.path }"
              @click="applySample(s)"
            >
              <div class="si-top">
                <span class="si-name">{{ s.label }}</span>
                <span class="badge" :class="s.engine === 'epanet' ? 'badge-brand' : 'badge-ok'">
                  {{ s.engine.toUpperCase() }}
                </span>
              </div>
              <div class="si-desc">{{ s.description }}</div>
            </button>
          </div>
        </div>

        <div>
          <span class="field-label">.inp 模型文件路径</span>
          <div class="path-row">
            <input
              v-model="inpPath"
              type="text"
              placeholder="点击右侧选择本地 EPANET / SWMM .inp 文件..."
              class="input mono"
            />
            <button type="button" class="btn" @click="onBrowseInp">
              <FolderOpen :size="14" />
              浏览...
            </button>
          </div>
        </div>

        <div class="grid-2">
          <label>
            <span class="field-label">项目名称</span>
            <input v-model="projectName" type="text" placeholder="如：XX片区给水管网改造" class="input" />
          </label>
          <label>
            <span class="field-label">初始基准工况类型</span>
            <select v-model="scenarioType" class="select">
              <option value="Normal">常规工况 (Normal)</option>
              <option value="Fire">消防校核 (Fire)</option>
              <option value="Accident">事故工况 (Accident)</option>
              <option value="DesignStorm">设计暴雨 (DesignStorm)</option>
              <option value="DrainageCheck">排水校核 (DrainageCheck)</option>
            </select>
          </label>
        </div>

        <label>
          <span class="field-label">工程说明（可选）</span>
          <textarea v-model="notes" rows="2" class="textarea" placeholder="记录资料来源、模型年份或校核目标..." />
        </label>
      </div>

      <div class="modal-footer">
        <button class="btn" @click="workbenchState.importModalOpen = false">取消</button>
        <button
          class="btn btn-primary"
          :disabled="workbenchState.busy.loading"
          @click="onSubmit"
        >
          <Loader2 v-if="workbenchState.busy.loading" :size="14" class="spin" />
          确认导入并建立基准工况
        </button>
      </div>
    </div>
  </div>
</template>

<style scoped>
.samples-box {
  background: var(--bg-subtle);
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  padding: 10px;
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.samples-head {
  display: flex;
  align-items: center;
  gap: 5px;
  font-size: 12px;
  font-weight: 700;
  color: var(--brand);
}

.samples-grid {
  display: grid;
  grid-template-columns: 1fr;
  gap: 6px;
  max-height: 185px;
  overflow-y: auto;
}

.sample-item {
  text-align: left;
  padding: 7px 9px;
  border-radius: var(--radius-sm);
  border: 1px solid var(--border);
  background: var(--bg-surface);
  cursor: pointer;
  transition: border-color 0.12s ease, background 0.12s ease;
}

.sample-item:hover {
  border-color: var(--brand);
  background: #f5f9fe;
}

.sample-item.active {
  border-color: var(--brand);
  background: var(--brand-soft);
}

.si-top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
}

.si-name {
  font-size: 12px;
  font-weight: 700;
  color: var(--ink-primary);
}

.si-desc {
  margin-top: 3px;
  font-size: 11px;
  color: var(--ink-secondary);
}

.path-row {
  display: flex;
  gap: 6px;
}

.grid-2 {
  display: grid;
  grid-template-columns: 1.2fr 1fr;
  gap: 10px;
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
