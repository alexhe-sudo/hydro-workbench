<script setup lang="ts">
import { computed, ref } from "vue";
import { Check, Undo2, AlertTriangle, Wrench } from "lucide-vue-next";
import {
  importWizardState,
  applyRepairs,
  undoRepair,
} from "../../stores/importWizard";

const repairReason = ref("");

const previewIsFresh = computed(() => {
  const pv = importWizardState.repairPreview;
  const s = importWizardState.session;
  return Boolean(
    pv &&
      s &&
      pv.session_id === s.session_id &&
      pv.base_revision === s.revision &&
      pv.preview_hash?.trim() &&
      pv.actions.length > 0
  );
});

async function handleApplyPreviewed(): Promise<void> {
  if (!previewIsFresh.value) return;
  if (await applyRepairs(undefined, repairReason.value.trim() || undefined)) {
    repairReason.value = "";
  }
}
</script>

<template>
  <div class="repair-panel">
    <div class="panel-header">
      <h4><Wrench :size="14" /> 修复差异预览与人工确认</h4>
      <button
        class="btn"
        :disabled="!importWizardState.session?.can_undo || importWizardState.busy.undoing"
        @click="undoRepair"
      >
        <Undo2 :size="13" />
        {{ importWizardState.busy.undoing ? "撤销中..." : "撤销上一修复" }}
      </button>
    </div>

    <div v-if="importWizardState.repairPreview" class="preview-card">
      <div class="preview-summary">{{ importWizardState.repairPreview.summary }}</div>
      <div class="hash-row mono">
        <span>修复前: {{ importWizardState.repairPreview.before_graph_hash.slice(0, 18) }}…</span>
        <span>→ 修复后: {{ importWizardState.repairPreview.after_graph_hash.slice(0, 18) }}…</span>
        <span>冻结动作: {{ importWizardState.repairPreview.actions.length }} 项 ({{ importWizardState.repairPreview.preview_hash.slice(0, 14) }}…)</span>
      </div>
      <div class="diff-counts">
        <span class="pill ok">
          消除问题: {{ importWizardState.repairPreview.resolved_issue_ids.length }}
        </span>
        <span class="pill warn">
          新增问题: {{ importWizardState.repairPreview.introduced_issues.length }}
        </span>
        <span class="pill info">
          对象重映射: {{ importWizardState.repairPreview.remaps.length }}
        </span>
        <span class="pill red">
          约束/引用影响: {{ importWizardState.repairPreview.dependency_impacts.length }}
        </span>
      </div>

      <div
        v-if="importWizardState.repairPreview.introduced_issues.length > 0"
        class="warn-list"
      >
        <AlertTriangle :size="13" />
        <span>
          注意：本次修复将引入 {{ importWizardState.repairPreview.introduced_issues.length }} 项新问题，请复核后再确认。
        </span>
      </div>

      <div class="apply-row">
        <input
          v-model="repairReason"
          class="input"
          placeholder="填写工程师确认依据（写入审计记录，可选）"
        />
        <button
          class="btn btn-primary"
          :disabled="!previewIsFresh || importWizardState.busy.applyingRepairs"
          @click="handleApplyPreviewed"
        >
          <Check :size="14" />
          {{ importWizardState.busy.applyingRepairs ? "应用中..." : "确认应用至草稿" }}
        </button>
      </div>
    </div>

    <div v-else class="empty-box">
      请先在「⑤ 规则体检」中选择问题并点击「预览修复」或「批量预览本页单一建议」。确认后才会修改草稿。
    </div>
  </div>
</template>

<style scoped>
.repair-panel {
  display: flex;
  flex-direction: column;
  gap: 10px;
  padding: 12px;
  background: var(--bg-surface);
  border: 1px solid var(--border);
  border-radius: 8px;
}
.panel-header {
  display: flex;
  justify-content: space-between;
  align-items: center;
}
.panel-header h4 {
  margin: 0;
  font-size: 13px;
  display: flex;
  align-items: center;
  gap: 6px;
}
.preview-card {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 10px;
  background: var(--bg-app);
  border: 1px solid var(--border);
  border-radius: 6px;
}
.preview-summary {
  font-size: 12px;
  font-weight: 600;
}
.hash-row {
  font-size: 11px;
  color: var(--text-muted);
  display: flex;
  gap: 12px;
}
.diff-counts {
  display: flex;
  gap: 8px;
  flex-wrap: wrap;
}
.pill {
  padding: 2px 8px;
  border-radius: 999px;
  font-size: 11px;
  font-weight: 600;
}
.pill.ok {
  background: #d1fae5;
  color: #065f46;
}
.pill.warn {
  background: #fef3c7;
  color: #92400e;
}
.pill.info {
  background: #dbeafe;
  color: #1e40af;
}
.pill.red {
  background: #fee2e2;
  color: #991b1b;
}
.warn-list {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 12px;
  color: #b45309;
}
.apply-row {
  display: flex;
  gap: 8px;
}
.input {
  flex: 1;
  padding: 6px 8px;
  border: 1px solid var(--border);
  border-radius: 5px;
  background: var(--bg-surface);
  color: var(--text-primary);
  font-size: 12px;
}
.empty-box {
  padding: 16px;
  border: 1px dashed var(--border);
  border-radius: 6px;
  font-size: 12px;
  color: var(--text-secondary);
}
</style>
