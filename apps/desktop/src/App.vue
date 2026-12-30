<script setup lang="ts">
import { onMounted, watch } from "vue";
import { CheckCircle2, AlertTriangle, XCircle, Info, PanelBottom } from "lucide-vue-next";
import { workbenchState, initializeWorkbench, handleImportCommitted } from "./stores/workbench";
import { onProjectContextChanged, setImportWizardCommitHooks } from "./stores/importWizard";
import TopToolbar from "./components/TopToolbar.vue";
import ScenarioTreePanel from "./components/ScenarioTreePanel.vue";
import NetworkMapCanvas from "./components/NetworkMapCanvas.vue";
import RightInspector from "./components/RightInspector.vue";
import BottomWorkbenchDrawer from "./components/BottomWorkbenchDrawer.vue";
import ImportProjectModal from "./components/ImportProjectModal.vue";
import ImportWizard from "./components/import/ImportWizard.vue";
import ExportReportModal from "./components/ExportReportModal.vue";

watch(
  () => workbenchState.activeProjectId,
  (nextId) => {
    onProjectContextChanged(nextId);
  }
);

onMounted(() => {
  setImportWizardCommitHooks({
    onCommitted: (result, autoRun) => handleImportCommitted(result, autoRun),
  });
  void initializeWorkbench();
});
</script>

<template>
  <div class="app-shell">
    <TopToolbar />

    <div v-if="workbenchState.initialized && !workbenchState.tauriAvailable" class="runtime-banner">
      当前运行在纯浏览器前端预览模式下（未连接 Tauri 原生宿主）。请通过 <b>hydro-desktop</b> 桌面端运行以启用本地 SQLite、独立求解器 Worker 与可编辑 Word 导出。
    </div>

    <main class="workspace-body">
      <ScenarioTreePanel />

      <div class="center-column">
        <NetworkMapCanvas />
        <BottomWorkbenchDrawer />
      </div>

      <RightInspector />
    </main>

    <footer class="status-bar">
      <div class="status-left mono">
        <span v-if="workbenchState.serverStatus">
          主服务: {{ workbenchState.serverStatus.listen_addr }} (PID {{ workbenchState.serverStatus.pid }}) · 知识包: {{ workbenchState.serverStatus.standards_status }}
        </span>
        <span v-if="workbenchState.serverStatus && workbenchState.bootstrap" class="sep">|</span>
        <span v-if="workbenchState.bootstrap">
          工作区: {{ workbenchState.bootstrap.workspace_root }}
        </span>
        <span v-if="workbenchState.bootstrap" class="sep">|</span>
        <span v-if="workbenchState.bootstrap">
          规范库: {{ workbenchState.bootstrap.ruleset_id }} v{{ workbenchState.bootstrap.ruleset_version }} ({{ workbenchState.bootstrap.rule_count }} 条)
        </span>
      </div>
      <div class="status-right">
        <button
          class="status-btn"
          @click="workbenchState.bottomOpen = !workbenchState.bottomOpen"
        >
          <PanelBottom :size="12" />
          {{ workbenchState.bottomOpen ? "收起对比与图表抽屉" : "展开对比与图表抽屉" }}
        </button>
      </div>
    </footer>

    <ImportProjectModal />
    <ImportWizard />
    <ExportReportModal />

    <!-- Toast notifications -->
    <div class="toast-stack" aria-live="polite">
      <div v-for="t in workbenchState.toasts" :key="t.id" class="toast-item" :class="`toast-${t.tone}`">
        <CheckCircle2 v-if="t.tone === 'ok'" :size="15" />
        <AlertTriangle v-else-if="t.tone === 'warn'" :size="15" />
        <XCircle v-else-if="t.tone === 'err'" :size="15" />
        <Info v-else :size="15" />
        <span>{{ t.text }}</span>
      </div>
    </div>
  </div>
</template>

<style scoped>
.app-shell {
  width: 100%;
  height: 100%;
  display: flex;
  flex-direction: column;
  overflow: hidden;
  background: var(--bg-app);
}

.runtime-banner {
  background: var(--warn-bg);
  border-bottom: 1px solid var(--warn-border);
  color: #7c4907;
  padding: 6px 14px;
  font-size: 12px;
  text-align: center;
  flex-shrink: 0;
}

.workspace-body {
  flex: 1;
  min-height: 0;
  display: flex;
  overflow: hidden;
}

.center-column {
  flex: 1;
  min-width: 0;
  min-height: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.status-bar {
  height: 26px;
  background: var(--bg-surface);
  border-top: 1px solid var(--border);
  padding: 0 12px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 11px;
  color: var(--ink-muted);
  flex-shrink: 0;
}

.status-left {
  display: flex;
  align-items: center;
  gap: 8px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.sep {
  color: var(--border-strong);
}

.status-btn {
  border: none;
  background: transparent;
  color: var(--ink-secondary);
  font-size: 11px;
  display: inline-flex;
  align-items: center;
  gap: 4px;
  cursor: pointer;
  padding: 2px 6px;
  border-radius: 4px;
}

.status-btn:hover {
  background: var(--bg-hover);
  color: var(--brand);
}

.toast-stack {
  position: fixed;
  right: 14px;
  bottom: 36px;
  display: flex;
  flex-direction: column;
  gap: 6px;
  z-index: 1500;
  max-width: 440px;
}

.toast-item {
  display: flex;
  align-items: flex-start;
  gap: 8px;
  padding: 9px 12px;
  border-radius: var(--radius-md);
  border: 1px solid var(--border);
  background: var(--bg-surface);
  box-shadow: var(--shadow-md);
  font-size: 12px;
  line-height: 1.45;
}

.toast-ok {
  border-color: var(--ok-border);
  background: var(--ok-bg);
  color: #165e39;
}

.toast-warn {
  border-color: var(--warn-border);
  background: var(--warn-bg);
  color: #7c4907;
}

.toast-err {
  border-color: var(--err-border);
  background: var(--err-bg);
  color: #8f2222;
}

.toast-info {
  border-color: #c2daf2;
  background: var(--brand-soft);
  color: #133f67;
}
</style>
