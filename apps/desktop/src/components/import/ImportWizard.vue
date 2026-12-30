<script setup lang="ts">
import { computed } from "vue";
import { X, ChevronLeft, ChevronRight, Undo2, AlertCircle } from "lucide-vue-next";
import {
  IMPORT_STEPS,
  importWizardState,
  setWizardStep,
  cancelImportSession,
  undoRepair,
  unsavedConfiguration,
} from "../../stores/importWizard";
import SourceFileStep from "./SourceFileStep.vue";
import LayerMappingStep from "./LayerMappingStep.vue";
import CoordinateSetupStep from "./CoordinateSetupStep.vue";
import FieldMappingStep from "./FieldMappingStep.vue";
import TopologyReviewStep from "./TopologyReviewStep.vue";
import RepairPreviewPanel from "./RepairPreviewPanel.vue";
import ObjectRemapPanel from "./ObjectRemapPanel.vue";
import ExportConfirmStep from "./ExportConfirmStep.vue";

const currentIdx = computed(() =>
  IMPORT_STEPS.findIndex((s) => s.key === importWizardState.step)
);
const pendingConfig = computed(unsavedConfiguration);

function prevStep(): void {
  if (currentIdx.value > 0) {
    setWizardStep(IMPORT_STEPS[currentIdx.value - 1].key);
  }
}

function nextStep(): void {
  if (currentIdx.value >= 0 && currentIdx.value < IMPORT_STEPS.length - 1) {
    setWizardStep(IMPORT_STEPS[currentIdx.value + 1].key);
  }
}
</script>

<template>
  <div v-if="importWizardState.open" class="wizard-backdrop" role="dialog" aria-modal="true">
    <div class="wizard-shell">
      <header class="wizard-header">
        <div class="title-block">
          <h2>多源工程底图半自动清洗向导（HydroGraph IR）</h2>
          <span v-if="importWizardState.session" class="session-pill mono">
            {{ importWizardState.session.session_id }} · r{{ importWizardState.session.revision }} ·
            {{ importWizardState.session.target_engine }}
          </span>
        </div>
        <button class="close-btn" title="取消并清理草稿会话" @click="cancelImportSession">
          <X :size="16" />
        </button>
      </header>

      <nav class="step-nav">
        <button
          v-for="s in IMPORT_STEPS"
          :key="s.key"
          class="step-tab"
          :class="{ active: importWizardState.step === s.key }"
          @click="setWizardStep(s.key)"
        >
          {{ s.label }}
        </button>
      </nav>

      <div v-if="importWizardState.errorMessage" class="banner err">
        <AlertCircle :size="14" />
        <span>{{ importWizardState.errorMessage }}</span>
      </div>
      <div v-else-if="pendingConfig" class="banner pending">
        <AlertCircle :size="14" />
        <span>{{ pendingConfig }}尚未保存。保存后请重新运行体检。</span>
      </div>
      <div v-else-if="importWizardState.statusMessage" class="banner info">
        <span>{{ importWizardState.statusMessage }}</span>
      </div>

      <main class="wizard-content">
        <SourceFileStep v-if="importWizardState.step === 'sources'" />
        <LayerMappingStep v-else-if="importWizardState.step === 'layers'" />
        <CoordinateSetupStep v-else-if="importWizardState.step === 'crs'" />
        <FieldMappingStep v-else-if="importWizardState.step === 'fields'" />
        <TopologyReviewStep
          v-else-if="importWizardState.step === 'diagnostics'"
          @go-repairs="setWizardStep('repairs')"
        />
        <div v-else-if="importWizardState.step === 'repairs'" class="repairs-step-stack">
          <RepairPreviewPanel />
          <ObjectRemapPanel :key="importWizardState.session?.snapshot_id ?? 'empty'" />
        </div>
        <ExportConfirmStep v-else-if="importWizardState.step === 'export'" />
      </main>

      <footer class="wizard-footer">
        <div class="footer-left">
          <button
            class="btn"
            :disabled="!importWizardState.session?.can_undo || importWizardState.busy.undoing"
            @click="undoRepair"
          >
            <Undo2 :size="13" /> 撤销修复
          </button>
          <button class="btn danger-ghost" @click="cancelImportSession">
            取消会话
          </button>
        </div>
        <div class="footer-right">
          <button class="btn" :disabled="currentIdx <= 0" @click="prevStep">
            <ChevronLeft :size="14" /> 上一步
          </button>
          <button
            class="btn primary"
            :disabled="currentIdx >= IMPORT_STEPS.length - 1"
            @click="nextStep"
          >
            下一步 <ChevronRight :size="14" />
          </button>
        </div>
      </footer>
    </div>
  </div>
</template>

<style scoped>
.wizard-backdrop {
  position: fixed;
  inset: 0;
  background: rgba(15, 23, 42, 0.56);
  display: flex;
  align-items: center;
  justify-content: center;
  z-index: 60;
  padding: 20px;
}
.wizard-shell {
  --text-primary: var(--ink-primary);
  --text-secondary: var(--ink-secondary);
  --text-muted: var(--ink-muted);
  width: min(1160px, 96vw);
  height: min(820px, 92vh);
  background: var(--bg-app);
  border: 1px solid var(--border);
  border-radius: 10px;
  display: flex;
  flex-direction: column;
  overflow: hidden;
  box-shadow: 0 20px 50px rgba(0, 0, 0, 0.35);
}
.wizard-header {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 12px 16px;
  background: var(--bg-surface);
  border-bottom: 1px solid var(--border);
}
.title-block {
  display: flex;
  align-items: center;
  gap: 10px;
}
.title-block h2 {
  margin: 0;
  font-size: 15px;
}
.session-pill {
  padding: 2px 8px;
  border-radius: 999px;
  font-size: 11px;
  background: rgba(20, 83, 136, 0.12);
  color: #145388;
}
.close-btn {
  border: none;
  background: transparent;
  cursor: pointer;
  color: var(--text-secondary);
  padding: 4px;
}
.step-nav {
  display: flex;
  gap: 4px;
  padding: 8px 14px;
  background: var(--bg-surface);
  border-bottom: 1px solid var(--border);
  overflow-x: auto;
}
.step-tab {
  padding: 6px 11px;
  border-radius: 6px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--text-secondary);
  font-size: 12px;
  cursor: pointer;
  white-space: nowrap;
}
.step-tab.active {
  background: rgba(20, 83, 136, 0.14);
  border-color: #145388;
  color: #145388;
  font-weight: 600;
}
.banner {
  padding: 7px 16px;
  font-size: 12px;
  display: flex;
  align-items: center;
  gap: 6px;
  border-bottom: 1px solid var(--border);
}
.banner.err {
  background: #fee2e2;
  color: #991b1b;
}
.banner.info {
  background: #eff6ff;
  color: #1e40af;
}
.banner.pending {
  color: var(--warn);
  background: var(--warn-bg);
}
.wizard-content {
  flex: 1;
  min-height: 0;
  overflow: auto;
  padding: 16px;
}
.repairs-step-stack {
  display: flex;
  flex-direction: column;
  gap: 14px;
}
.wizard-footer {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 10px 16px;
  background: var(--bg-surface);
  border-top: 1px solid var(--border);
}
.footer-left,
.footer-right {
  display: flex;
  gap: 8px;
}
.danger-ghost {
  color: #b91c1c;
}
</style>
