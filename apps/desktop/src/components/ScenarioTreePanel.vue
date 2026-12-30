<script setup lang="ts">
import { computed, ref, watch } from "vue";
import { ClipboardCheck, Layers, FolderOpen, Network } from "lucide-vue-next";
import EvidenceDialog from "./EvidenceDialog.vue";
import { workbenchState, activeProject, allScenarioNodes } from "../stores/workbench";
import { formatNumber } from "../types/hydro";
import ScenarioTreeNodeItem from "./ScenarioTreeNodeItem.vue";

const reviewing = ref(false);
watch(() => workbenchState.activeProjectId, () => { reviewing.value = false; }, { flush: "sync" });
const summaryStats = computed(() => {
  const meta = workbenchState.networkMeta;
  if (meta) {
    return {
      nodeCount: meta.node_count,
      linkCount: meta.link_count,
      totalLen: workbenchState.totalPipeLengthM,
      headlossOrRouting: meta.headloss_or_routing,
      flowUnit: meta.flow_unit,
    };
  }
  const view = workbenchState.networkView;
  if (!view) return null;
  const totalLen = view.links.reduce((acc, l) => acc + (l.length_m ?? 0), 0);
  return {
    nodeCount: view.nodes.length,
    linkCount: view.links.length,
    totalLen,
    headlossOrRouting: view.headloss_or_routing,
    flowUnit: view.flow_unit,
  };
});
</script>

<template>
  <aside class="left-panel">
    <div class="panel-header">
      <div class="header-title">
        <Layers :size="14" />
        <span>工况版本树</span>
      </div>
      <span class="count-pill num">{{ allScenarioNodes.length }}</span>
    </div>

    <div v-if="activeProject && summaryStats" class="project-summary">
      <div class="summary-grid">
        <div class="stat-box">
          <span class="stat-label">节点</span>
          <span class="stat-val num">{{ summaryStats.nodeCount }}</span>
        </div>
        <div class="stat-box">
          <span class="stat-label">管段</span>
          <span class="stat-val num">{{ summaryStats.linkCount }}</span>
        </div>
        <div class="stat-box">
          <span class="stat-label">管长 (m)</span>
          <span class="stat-val num">{{ formatNumber(summaryStats.totalLen, 0) }}</span>
        </div>
      </div>
      <div v-if="summaryStats" class="summary-meta">
        <span>水力公式：{{ summaryStats.headlossOrRouting }}</span>
        <span>单位：{{ summaryStats.flowUnit }}</span>
      </div>
    </div>

    <button v-if="activeProject" class="btn evidence-link" @click="reviewing = true">
      <ClipboardCheck :size="15" />甲方资料复核
    </button>
    <EvidenceDialog v-if="reviewing && activeProject" :key="activeProject.project_id"
      :project="activeProject.project_id" :name="activeProject.name" @close="reviewing = false" />

    <div class="tree-scroll">
      <template v-if="workbenchState.scenarioTree.length > 0">
        <ScenarioTreeNodeItem
          v-for="root in workbenchState.scenarioTree"
          :key="root.scenario.scenario_id"
          :node="root"
          :depth="0"
        />
      </template>

      <div v-else class="empty-tree">
        <Network :size="28" class="empty-icon" />
        <p class="empty-title">尚未导入管网模型</p>
        <p class="empty-desc">导入真实 `.inp` 或使用内置给水/排水基准算例开启工况树。</p>
        <button class="btn btn-primary btn-sm" @click="workbenchState.importModalOpen = true">
          <FolderOpen :size="13" />
          导入 / 体验算例
        </button>
      </div>
    </div>

    <div class="panel-footer">
      <div class="legend-hint">
        点击节点切换工况；点击图钉设基准，自动触发双工况指标与造价对比。
      </div>
    </div>
  </aside>
</template>

<style scoped>
.left-panel {
  width: 266px;
  min-width: 240px;
  background: var(--bg-surface);
  border-right: 1px solid var(--border);
  display: flex;
  flex-direction: column;
  flex-shrink: 0;
  overflow: hidden;
}

.panel-header {
  height: 36px;
  padding: 0 12px;
  border-bottom: 1px solid var(--border);
  background: var(--bg-subtle);
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-shrink: 0;
}

.header-title {
  display: flex;
  align-items: center;
  gap: 6px;
  font-weight: 700;
  font-size: 12.5px;
  color: var(--ink-primary);
}

.count-pill {
  font-size: 11px;
  font-weight: 600;
  padding: 0 6px;
  border-radius: 99px;
  background: var(--bg-surface);
  border: 1px solid var(--border);
  color: var(--ink-secondary);
}

.project-summary {
  padding: 10px 10px 8px;
  border-bottom: 1px solid #ebf0f5;
  background: #fbfcfe;
}

.summary-grid {
  display: grid;
  grid-template-columns: repeat(3, 1fr);
  gap: 6px;
}

.stat-box {
  background: var(--bg-surface);
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  padding: 5px 6px;
  display: flex;
  flex-direction: column;
}

.stat-label {
  font-size: 10.5px;
  color: var(--ink-muted);
}

.stat-val {
  font-size: 13.5px;
  font-weight: 700;
  color: var(--ink-primary);
}

.summary-meta {
  margin-top: 6px;
  display: flex;
  justify-content: space-between;
  font-size: 11px;
  color: var(--ink-secondary);
}

.evidence-link { margin: 9px 10px 0; flex-shrink: 0; color: var(--brand); }

.tree-scroll {
  flex: 1;
  overflow-y: auto;
  padding: 8px;
}

.empty-tree {
  height: 100%;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  text-align: center;
  padding: 20px 14px;
  gap: 8px;
}

.empty-icon {
  color: #9bb1c8;
}

.empty-title {
  margin: 0;
  font-weight: 700;
  font-size: 13px;
}

.empty-desc {
  margin: 0;
  font-size: 11.5px;
  color: var(--ink-muted);
}

.panel-footer {
  padding: 8px 10px;
  border-top: 1px solid var(--border);
  background: var(--bg-subtle);
}

.legend-hint {
  font-size: 11px;
  color: var(--ink-muted);
  line-height: 1.4;
}
</style>
