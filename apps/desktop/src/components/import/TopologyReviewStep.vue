<script setup lang="ts">
import { computed } from "vue";
import { ScanSearch, Eye, GitCompare, MapPin } from "lucide-vue-next";
import {
  importWizardState,
  runAnalyze,
  previewRepairs,
} from "../../stores/importWizard";
import type { DraftViewMode } from "../../rendering/ImportOverlayLayer";
import IssueListPanel from "./IssueListPanel.vue";
import DraftPlan from "./DraftPlan.vue";

const emit = defineEmits<{
  (e: "go-repairs"): void;
}>();

const selectedIssue = computed(() =>
  importWizardState.issuePage?.items.find(
    (i) => i.issue_id === importWizardState.selectedIssueId
  ) ?? null
);
const shown = computed(() => importWizardState.draftViewMode === "original"
  ? importWizardState.analyzedGeometry : importWizardState.draftGeometry);

const batchRepairActions = computed(() => {
  const items = importWizardState.issuePage?.items ?? [];
  const actions = [];
  for (const iss of items) {
    if (iss.proposed_repairs.length === 1) {
      actions.push(iss.proposed_repairs[0]);
    }
  }
  return actions;
});

function setViewMode(mode: DraftViewMode): void {
  importWizardState.draftViewMode = mode;
}

async function handleBatchPreview(): Promise<void> {
  if (batchRepairActions.value.length === 0) return;
  if (await previewRepairs(batchRepairActions.value)) emit("go-repairs");
}
</script>

<template>
  <div class="step-pane">
    <div class="step-header">
      <div>
        <h3>⑤ 18 项工程规则体检与草稿几何校核</h3>
        <p class="hint">
          对映射后的语义图执行空间索引、拓扑连通性、DN/De/Φ 管径语义、SWMM 坡向偏移与来源完整性检查。草稿预览与正式求解结果严格隔离。
        </p>
      </div>
      <div class="actions">
        <button
          class="btn btn-primary"
          :disabled="importWizardState.busy.analyzing"
          @click="runAnalyze"
        >
          <ScanSearch :size="14" />
          {{ importWizardState.busy.analyzing ? "正在执行规则体检..." : "运行 18 项规则体检" }}
        </button>
        <button
          class="btn"
          :disabled="batchRepairActions.length === 0 || importWizardState.busy.previewingRepairs"
          @click="handleBatchPreview"
        >
          批量预览本页单一建议 ({{ batchRepairActions.length }})
        </button>
      </div>
    </div>

    <div class="review-split">
      <div class="canvas-summary">
        <div class="mode-tabs">
          <button
            class="tab-btn"
            :class="{ active: importWizardState.draftViewMode === 'cleaned' }"
            @click="setViewMode('cleaned')"
          >
            <Eye :size="13" /> 当前草稿
          </button>
          <button
            class="tab-btn"
            :class="{ active: importWizardState.draftViewMode === 'original' }"
            :disabled="!importWizardState.analyzedGeometry"
            @click="setViewMode('original')"
          >
            体检基准
          </button>
          <button
            class="tab-btn"
            :class="{ active: importWizardState.draftViewMode === 'diff' }"
            :disabled="!importWizardState.analyzedGeometry || !importWizardState.draftGeometry"
            @click="setViewMode('diff')"
          >
            <GitCompare :size="13" /> 差异叠加
          </button>
        </div>

        <DraftPlan v-if="shown" />
        <div v-if="shown" class="geom-meta mono">
          <span>节点 {{ shown.meta.node_count }}</span>
          <span>管段 {{ shown.meta.link_count }}</span>
          <span>
            折线顶点:
            {{
              shown.linkVertexMapXY
                ? shown.linkVertexMapXY.length / 2
                : 0
            }}
          </span>
        </div>
        <div v-else class="geom-placeholder">
          运行规则体检以生成管网平面图。每次重新体检会更新比对基准。
        </div>
      </div>

      <div class="inspector-box">
        <h4><MapPin :size="13" /> 选中问题与来源反查</h4>
        <div v-if="selectedIssue" class="detail-body">
          <div class="detail-row">
            <span class="k">规则 / 编号</span>
            <span class="v mono">{{ selectedIssue.rule_id }} / {{ selectedIssue.issue_id }}</span>
          </div>
          <div class="detail-row">
            <span class="k">涉及对象 UID</span>
            <span class="v mono">{{ selectedIssue.object_uids.join(", ") || "-" }}</span>
          </div>
          <div class="detail-row">
            <span class="k">诊断说明</span>
            <span class="v">{{ selectedIssue.message }}</span>
          </div>
          <div class="detail-row">
            <span class="k">来源定位</span>
            <span class="v mono">
              {{
                selectedIssue.sources
                  .slice(0, 2)
                  .map((s) => `${s.source_id}@${JSON.stringify(s.locator)}`)
                  .join(" ; ") || "无"
              }}
            </span>
          </div>
        </div>
        <div v-else class="muted-empty">在下方问题清单点击任意条目可反查来源与建议修复。</div>
      </div>
    </div>

    <IssueListPanel @go-repairs="emit('go-repairs')" />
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
.actions {
  display: flex;
  gap: 8px;
}
.review-split {
  display: grid;
  grid-template-columns: 1.3fr 1fr;
  gap: 10px;
}
.canvas-summary,
.inspector-box {
  padding: 10px 12px;
  background: var(--bg-surface);
  border: 1px solid var(--border);
  border-radius: 8px;
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.mode-tabs {
  display: flex;
  gap: 6px;
}
.tab-btn {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 4px 10px;
  border: 1px solid var(--border);
  border-radius: 5px;
  background: var(--bg-app);
  cursor: pointer;
  font-size: 12px;
}
.tab-btn.active {
  border-color: #145388;
  background: rgba(20, 83, 136, 0.12);
  color: #145388;
  font-weight: 600;
}
.tab-btn:disabled { opacity: 0.5; cursor: default; }
.geom-meta {
  display: flex;
  flex-wrap: wrap;
  gap: 12px;
  font-size: 12px;
  padding: 8px;
  border-radius: 6px;
  background: var(--bg-app);
}
.geom-placeholder,
.muted-empty {
  font-size: 12px;
  color: var(--text-muted);
  padding: 12px 4px;
}
.inspector-box h4 {
  margin: 0;
  font-size: 13px;
  display: flex;
  align-items: center;
  gap: 5px;
}
.detail-body {
  display: flex;
  flex-direction: column;
  gap: 6px;
  font-size: 12px;
}
.detail-row {
  display: flex;
  gap: 8px;
}
.detail-row .k {
  width: 84px;
  flex-shrink: 0;
  color: var(--text-secondary);
}
.detail-row .v {
  flex: 1;
  word-break: break-all;
}
</style>
