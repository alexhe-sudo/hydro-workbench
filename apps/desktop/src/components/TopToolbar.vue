<script setup lang="ts">
import { ref, computed } from "vue";
import {
  FolderPlus,
  Layers,
  Play,
  SlidersHorizontal,
  GitCompare,
  FileText,
  Loader2,
  ChevronDown,
  AlertTriangle,
  Sparkles,
  RefreshCw,
} from "lucide-vue-next";
import {
  workbenchState,
  activeProject,
  activeTreeNode,
  selectProject,
  runActiveScenario,
  cancelCurrentRun,
  loadReportPreview,
  manualSyncEvents,
} from "../stores/workbench";
import { scenarioTypeZh } from "../types/hydro";
import { openImportWizard } from "../stores/importWizard";

const showRunConfig = ref(false);
const isEpanet = computed(
  () => (workbenchState.networkMeta?.engine ?? workbenchState.networkView?.engine) === "epanet"
);
const canRun = computed(() => Boolean(workbenchState.activeScenarioId) && !workbenchState.busy.running);
const canExport = computed(
  () =>
    Boolean(activeTreeNode.value?.latest_run?.status === "success") &&
    !workbenchState.busy.exportingReport
);

async function onProjectChange(ev: Event): Promise<void> {
  const id = (ev.target as HTMLSelectElement).value;
  if (id) await selectProject(id);
}

function toggleComparisonDrawer(): void {
  if (workbenchState.bottomOpen && ["comparison", "calibration"].includes(workbenchState.bottomTab)) {
    workbenchState.bottomOpen = false;
  } else {
    workbenchState.bottomOpen = true;
    if (workbenchState.bottomTab !== "calibration") workbenchState.bottomTab = "comparison";
  }
}

function toggleParetoDrawer(): void {
  if (workbenchState.bottomOpen && workbenchState.bottomTab === "pareto") {
    workbenchState.bottomOpen = false;
  } else {
    workbenchState.bottomOpen = true;
    workbenchState.bottomTab = "pareto";
  }
}

async function openReportPreviewAndModal(): Promise<void> {
  workbenchState.exportModalOpen = true;
  if (!workbenchState.reportPreview) {
    await loadReportPreview();
  }
}
</script>

<template>
  <header class="topbar">
    <div class="topbar-left">
      <div class="brand">
        <svg class="brand-logo" viewBox="0 0 32 32" width="24" height="24" aria-hidden="true">
          <rect width="32" height="32" rx="7" fill="#145388" />
          <path d="M9 11 L23 11 L16 23 Z" fill="none" stroke="#9ad0f0" stroke-width="2.2" stroke-linejoin="round" />
          <circle cx="9" cy="11" r="3" fill="#ffffff" />
          <circle cx="23" cy="11" r="3" fill="#ffffff" />
          <circle cx="16" cy="23" r="3.2" fill="#2bd4ca" />
        </svg>
        <div class="brand-text">
          <span class="brand-name">Hydro-Workbench</span>
          <span class="brand-sub">给排水管网工程工作台</span>
        </div>
      </div>

      <div class="divider-v" />

      <div class="project-picker">
        <select
          class="select project-select"
          :value="workbenchState.activeProjectId ?? ''"
          :disabled="workbenchState.projects.length === 0"
          @change="onProjectChange"
        >
          <option v-if="workbenchState.projects.length === 0" value="">暂无项目 — 请导入 .inp 模型</option>
          <option v-for="p in workbenchState.projects" :key="p.project_id" :value="p.project_id">
            [{{ p.engine.toUpperCase() }}] {{ p.name }}
          </option>
        </select>

        <button class="btn" @click="workbenchState.importModalOpen = true">
          <FolderPlus :size="14" />
          导入 .inp
        </button>

        <button
          class="btn"
          title="从 DXF / Excel / CSV / GeoJSON 多源底图清洗建网或既有项目重导入"
          @click="
            openImportWizard({
              projectId: workbenchState.activeProjectId,
              baseScenarioId: workbenchState.activeScenarioId,
              targetEngine: isEpanet ? 'Epanet' : 'Swmm',
            })
          "
        >
          <Layers :size="14" />
          底图清洗导入
        </button>
      </div>

      <div v-if="activeTreeNode && (workbenchState.networkMeta || workbenchState.networkView)" class="scenario-chip">
        <span class="chip-tag" :class="isEpanet ? 'epanet' : 'swmm'">
          {{ isEpanet ? "EPANET 2.2" : "SWMM 5.2" }}
        </span>
        <span class="chip-name">{{ activeTreeNode.scenario.name }}</span>
        <span class="chip-meta">
          {{ scenarioTypeZh(activeTreeNode.scenario.scenario_type) }} · {{ workbenchState.networkMeta?.flow_unit ?? workbenchState.networkView?.flow_unit }}
        </span>
      </div>
    </div>

    <div class="topbar-right">
      <div
        v-if="workbenchState.bootstrap && !workbenchState.bootstrap.worker_ready"
        class="worker-warn"
        title="未检测到 hydro-worker.exe，请先执行 cargo build -p hydro-worker"
      >
        <AlertTriangle :size="14" />
        Worker 未就绪
      </div>

      <div class="run-group">
        <button
          v-if="workbenchState.busy.pendingRun &&
            workbenchState.busy.pendingRun.scenarioId === workbenchState.activeScenarioId &&
            workbenchState.busy.pendingRun.projectId === workbenchState.activeProjectId"
          class="btn"
          :disabled="workbenchState.busy.pendingRun.cancelling"
          @click="cancelCurrentRun"
        >
          <Loader2 :size="14" class="spin" />
          {{ workbenchState.busy.pendingRun.cancelling ? "正在取消…" : "取消求解" }}
        </button>
        <button v-else class="btn btn-primary" :disabled="!canRun" @click="runActiveScenario">
          <Loader2 v-if="workbenchState.busy.running" :size="14" class="spin" />
          <Play v-else :size="14" />
          {{ workbenchState.busy.running ? "Worker 求解中..." : "运行求解" }}
        </button>
        <button
          class="btn btn-icon"
          :class="{ active: showRunConfig }"
          title="求解选项与能力边界配置（PDA / 地表2D / 水质 / 标定）"
          @click="showRunConfig = !showRunConfig"
        >
          <SlidersHorizontal :size="14" />
        </button>

        <div v-if="showRunConfig" class="run-popover card">
          <div class="popover-head">
            <span>求解与模型能力边界配置</span>
            <button class="btn btn-sm btn-ghost" @click="showRunConfig = false">关闭</button>
          </div>
          <label class="popover-section">
            <span class="field-label">本次求解时限（提交后恢复默认）</span>
            <select v-model="workbenchState.runConfig.timeoutSeconds" class="select" :disabled="workbenchState.busy.running">
              <option :value="null">默认 · 2 分钟</option>
              <option :value="300">5 分钟</option>
              <option :value="600">10 分钟</option>
              <option :value="900">15 分钟</option>
            </select>
          </label>
          <p class="popover-hint">
            为防止虚假 PASS，请如实勾选模型实际具备的能力；未勾选时对应国标条文将明确判定为 <b>UNKNOWN</b> 或 <b>N/A</b>。
          </p>

          <div v-if="isEpanet" class="popover-section">
            <label class="check-row">
              <input v-model="workbenchState.runConfig.usePda" type="checkbox" />
              <span>启用 EPANET 压力驱动分析（PDA 显式派生）</span>
            </label>
            <div v-if="workbenchState.runConfig.usePda" class="pda-grid">
              <label>
                <span class="field-label">最小压力</span>
                <input v-model.number="workbenchState.runConfig.pda.minimum_pressure" type="number" step="0.5" class="input num" />
              </label>
              <label>
                <span class="field-label">需求压力</span>
                <input v-model.number="workbenchState.runConfig.pda.required_pressure" type="number" step="0.5" class="input num" />
              </label>
              <label>
                <span class="field-label">压力指数</span>
                <input v-model.number="workbenchState.runConfig.pda.pressure_exponent" type="number" step="0.1" class="input num" />
              </label>
              <label>
                <span class="field-label">单位</span>
                <select v-model="workbenchState.runConfig.pda.pressure_unit" class="select">
                  <option value="Meters">Meters (mH2O)</option>
                  <option value="Kpa">Kpa</option>
                  <option value="Psi">Psi</option>
                </select>
              </label>
            </div>
          </div>

          <div class="popover-section">
            <div class="section-mini-title">四轴数据充分性与能力声明</div>
            <label class="check-row">
              <input v-model="workbenchState.runConfig.capabilities.has_surface_2d_coupling" type="checkbox" />
              <span>具备二维地表耦合与地形数据（允许评价道路积水）</span>
            </label>
            <label class="check-row">
              <input v-model="workbenchState.runConfig.capabilities.water_quality_enabled" type="checkbox" />
              <span>已启用水质模块（参与水质连续性误差校核）</span>
            </label>
            <label class="check-row">
              <input v-model="workbenchState.runConfig.capabilities.is_calibrated" type="checkbox" />
              <span>模型已通过实测数据率定/标定</span>
            </label>
            <label class="check-row">
              <input v-model="workbenchState.runConfig.capabilities.has_ground_elevation_data" type="checkbox" />
              <span>具备完整地面高程与埋深资料</span>
            </label>
            <div v-if="isEpanet" class="accident-row">
              <span class="field-label">事故基准需水量 (m³/s，可选)</span>
              <input
                :value="workbenchState.runConfig.capabilities.accident_baseline_demand_m3s ?? ''"
                type="number"
                step="0.001"
                min="0"
                placeholder="留空则不评价事故供水率"
                class="input num"
                @input="
                  (e) => {
                    const v = (e.target as HTMLInputElement).value.trim();
                    workbenchState.runConfig.capabilities.accident_baseline_demand_m3s = v === '' ? null : Number(v);
                  }
                "
              />
            </div>
          </div>

          <div class="popover-section">
            <span class="field-label">默认造价管材系列（留空按学科自动匹配）</span>
            <select v-model="workbenchState.runConfig.defaultSeries" class="select">
              <option value="">自动匹配（给水 K9 / 排水 RC-II）</option>
              <option
                v-for="s in workbenchState.bootstrap?.pipe_series ?? []"
                :key="s.series"
                :value="s.series"
              >
                {{ s.series }} · {{ s.material }} ({{ s.standard }})
              </option>
            </select>
          </div>
        </div>
      </div>

      <button
        v-if="workbenchState.serverStatus"
        class="server-pill mono"
        :class="workbenchState.serverStatus.connected ? 'online' : 'offline'"
        :title="`独立主服务 ${workbenchState.serverStatus.listen_addr} (PID ${workbenchState.serverStatus.pid}) · 点击手动补拉持久化事件`"
        :disabled="workbenchState.busy.syncingEvents"
        @click="manualSyncEvents"
      >
        <span class="srv-dot" />
        <span>主服务 #{{ workbenchState.lastEventId }}</span>
        <RefreshCw :size="11" :class="{ spin: workbenchState.busy.syncingEvents }" />
      </button>

      <button
        class="btn"
        :class="{ 'btn-active-soft': workbenchState.bottomOpen && workbenchState.bottomTab === 'pareto' }"
        :disabled="!workbenchState.activeScenarioId"
        title="启动确定性批量寻优与多目标帕累托前沿筛选"
        @click="toggleParetoDrawer"
      >
        <Sparkles :size="14" />
        帕累托寻优
      </button>

      <button
        class="btn"
        :class="{ 'btn-active-soft': workbenchState.bottomOpen && ['comparison', 'calibration'].includes(workbenchState.bottomTab) }"
        :disabled="!activeProject"
        @click="toggleComparisonDrawer"
      >
        <GitCompare :size="14" />
        对比与校准
        <ChevronDown :size="13" :style="{ transform: workbenchState.bottomOpen ? 'rotate(180deg)' : 'none' }" />
      </button>

      <button
        class="btn btn-teal"
        :disabled="!canExport"
        :title="canExport ? '预览并导出 Word 或 PDF 计算书' : '请先完成当前工况的有效求解后再导出计算书'"
        @click="openReportPreviewAndModal"
      >
        <FileText :size="14" />
        导出计算书
      </button>
    </div>
  </header>
</template>

<style scoped>
.topbar {
  height: 48px;
  background: var(--bg-surface);
  border-bottom: 1px solid var(--border);
  padding: 0 12px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-shrink: 0;
  z-index: 30;
}

.server-pill {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 28px;
  padding: 0 8px;
  border-radius: 99px;
  border: 1px solid var(--border);
  background: var(--bg-subtle);
  color: var(--ink-secondary);
  font-size: 11px;
  cursor: pointer;
}

.server-pill.online {
  border-color: #a7f3d0;
  background: #ecfdf5;
  color: #065f46;
}

.server-pill.offline {
  border-color: #fecaca;
  background: #fef2f2;
  color: #991b1b;
}

.srv-dot {
  width: 7px;
  height: 7px;
  border-radius: 99px;
  background: currentColor;
}

.topbar-left,
.topbar-right {
  display: flex;
  align-items: center;
  gap: 8px;
  min-width: 0;
}

.brand {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-shrink: 0;
}

.brand-text {
  display: flex;
  flex-direction: column;
  line-height: 1.1;
}

.brand-name {
  font-size: 13.5px;
  font-weight: 700;
  color: var(--ink-primary);
  letter-spacing: -0.01em;
}

.brand-sub {
  font-size: 10.5px;
  color: var(--ink-muted);
}

.divider-v {
  width: 1px;
  height: 22px;
  background: var(--border);
  margin: 0 2px;
}

.project-picker {
  display: flex;
  align-items: center;
  gap: 6px;
}

.project-select {
  width: 210px;
  height: 30px;
  font-weight: 500;
}

.topbar-right { flex-shrink: 0; min-width: max-content; }
@media (max-width: 1390px) {
  .brand-text, .scenario-chip { display: none; }
  .project-select { width: 160px; }
  .topbar .btn { padding-inline: 7px; }
}

.scenario-chip {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 3px 9px;
  border-radius: var(--radius-sm);
  background: var(--bg-subtle);
  border: 1px solid var(--border);
  max-width: 320px;
  overflow: hidden;
}

.chip-tag {
  font-size: 10.5px;
  font-weight: 700;
  padding: 1px 5px;
  border-radius: 4px;
  flex-shrink: 0;
}

.chip-tag.epanet {
  background: #dff0ff;
  color: #0e4e83;
}

.chip-tag.swmm {
  background: #e2f5f2;
  color: #0d6d68;
}

.chip-name {
  font-weight: 600;
  font-size: 12.5px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.chip-meta {
  font-size: 11px;
  color: var(--ink-muted);
  white-space: nowrap;
}

.worker-warn {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 3px 8px;
  border-radius: var(--radius-sm);
  background: var(--err-bg);
  color: var(--err);
  border: 1px solid var(--err-border);
  font-size: 11.5px;
  font-weight: 600;
}

.run-group {
  position: relative;
  display: flex;
  align-items: center;
  gap: 4px;
}

.run-group .btn-icon.active,
.btn-active-soft {
  background: var(--brand-soft);
  border-color: #aac9e8;
  color: var(--brand);
}

.run-popover {
  max-height: calc(100vh - 80px);
  overflow-y: auto;
  position: absolute;
  top: 38px;
  right: 0;
  width: 340px;
  padding: 12px;
  box-shadow: var(--shadow-md);
  z-index: 60;
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.popover-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-weight: 700;
  font-size: 12.5px;
}

.popover-hint {
  margin: 0;
  font-size: 11.5px;
  color: var(--ink-secondary);
  background: var(--bg-subtle);
  padding: 6px 8px;
  border-radius: var(--radius-sm);
  border: 1px solid var(--border);
}

.popover-section {
  display: flex;
  flex-direction: column;
  gap: 6px;
  padding-top: 6px;
  border-top: 1px solid #edf1f6;
}

.section-mini-title {
  font-size: 11.5px;
  font-weight: 700;
  color: var(--ink-secondary);
}

.check-row {
  display: flex;
  align-items: center;
  gap: 7px;
  font-size: 12px;
  cursor: pointer;
}

.pda-grid {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 6px;
  padding: 6px;
  background: var(--bg-subtle);
  border-radius: var(--radius-sm);
}

.accident-row {
  margin-top: 2px;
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
