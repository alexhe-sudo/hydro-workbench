<script setup lang="ts">
import { computed } from "vue";
import { GitBranch, Pin, CheckCircle2, AlertCircle, HelpCircle, Circle } from "lucide-vue-next";
import {
  workbenchState,
  selectScenario,
  setBaseScenarioForCompare,
} from "../stores/workbench";
import type { ScenarioTreeNode } from "../types/hydro";
import { axisStatusMeta, formatCny, scenarioTypeZh } from "../types/hydro";

defineOptions({ name: "ScenarioTreeNodeItem" });

const props = defineProps<{
  node: ScenarioTreeNode;
  depth: number;
}>();

const isActive = computed(() => workbenchState.activeScenarioId === props.node.scenario.scenario_id);
const isBase = computed(() => workbenchState.baseScenarioId === props.node.scenario.scenario_id);

const axisDots = computed(() => {
  const ev = props.node.latest_evaluation;
  if (!ev) return null;
  return [
    { key: "执行", ...axisStatusMeta(ev.execution.status) },
    { key: "数值", ...axisStatusMeta(ev.numerical.status) },
    { key: "合规", ...axisStatusMeta(ev.compliance.status) },
    { key: "数据", ...axisStatusMeta(ev.data.status) },
  ];
});

function onSelect(): void {
  void selectScenario(props.node.scenario.scenario_id);
}

function onPinBase(e: MouseEvent): void {
  e.stopPropagation();
  if (isBase.value) {
    void setBaseScenarioForCompare(null);
  } else {
    void setBaseScenarioForCompare(props.node.scenario.scenario_id);
  }
}
</script>

<template>
  <div class="tree-branch">
    <div
      class="tree-row"
      :class="{ active: isActive, 'is-base': isBase }"
      :style="{ paddingLeft: `${8 + depth * 14}px` }"
      @click="onSelect"
    >
      <div class="row-top">
        <div class="row-title-wrap">
          <GitBranch v-if="depth > 0" :size="12" class="branch-icon" />
          <span class="row-title" :title="node.scenario.name">{{ node.scenario.name }}</span>
        </div>
        <div class="row-actions">
          <span v-if="isBase" class="base-pill">基准</span>
          <button
            class="pin-btn"
            :class="{ pinned: isBase }"
            :title="isBase ? '取消作为对比基准工况' : '设为双工况对比基准'"
            @click="onPinBase"
          >
            <Pin :size="12" />
          </button>
        </div>
      </div>

      <div class="row-meta">
        <span class="meta-type">{{ scenarioTypeZh(node.scenario.scenario_type) }}</span>
        <span v-if="node.latest_cost" class="meta-cost num">
          ¥{{ formatCny(node.latest_cost.total_cost_cny) }}
        </span>
      </div>

      <div class="row-axes">
        <template v-if="axisDots">
          <span
            v-for="dot in axisDots"
            :key="dot.key"
            class="axis-chip"
            :class="`tone-${dot.tone}`"
            :title="`${dot.key}：${dot.label}`"
          >
            <CheckCircle2 v-if="dot.tone === 'ok'" :size="10" />
            <AlertCircle v-else-if="dot.tone === 'err'" :size="10" />
            <HelpCircle v-else :size="10" />
            {{ dot.key }}
          </span>
        </template>
        <span v-else class="axis-unrun">
          <Circle :size="9" />
          尚未运行求解
        </span>
      </div>
    </div>

    <div v-if="node.children.length > 0" class="tree-children">
      <ScenarioTreeNodeItem
        v-for="child in node.children"
        :key="child.scenario.scenario_id"
        :node="child"
        :depth="depth + 1"
      />
    </div>
  </div>
</template>

<style scoped>
.tree-branch {
  display: flex;
  flex-direction: column;
}

.tree-row {
  padding: 7px 8px;
  border-radius: var(--radius-sm);
  border: 1px solid transparent;
  cursor: pointer;
  transition: background 0.12s ease, border-color 0.12s ease;
  margin-bottom: 4px;
}

.tree-row:hover {
  background: var(--bg-hover);
}

.tree-row.active {
  background: var(--bg-active);
  border-color: #9dc2e6;
}

.row-top {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
}

.row-title-wrap {
  display: flex;
  align-items: center;
  gap: 5px;
  min-width: 0;
}

.branch-icon {
  color: var(--ink-muted);
  flex-shrink: 0;
}

.row-title {
  font-size: 12.5px;
  font-weight: 600;
  color: var(--ink-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.row-actions {
  display: flex;
  align-items: center;
  gap: 4px;
  flex-shrink: 0;
}

.base-pill {
  font-size: 10px;
  font-weight: 700;
  padding: 0 5px;
  border-radius: 99px;
  background: var(--accent-teal-soft);
  color: var(--accent-teal);
  border: 1px solid #a8dedb;
}

.pin-btn {
  border: none;
  background: transparent;
  color: var(--ink-muted);
  width: 20px;
  height: 20px;
  border-radius: 4px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  opacity: 0.55;
}

.tree-row:hover .pin-btn,
.pin-btn.pinned {
  opacity: 1;
}

.pin-btn:hover {
  background: rgba(20, 83, 136, 0.1);
  color: var(--brand);
}

.pin-btn.pinned {
  color: var(--accent-teal);
}

.row-meta {
  display: flex;
  align-items: center;
  justify-content: space-between;
  margin-top: 3px;
  font-size: 11px;
  color: var(--ink-secondary);
}

.meta-cost {
  color: var(--ink-muted);
}

.row-axes {
  display: flex;
  flex-wrap: wrap;
  gap: 3px;
  margin-top: 5px;
}

.axis-chip {
  display: inline-flex;
  align-items: center;
  gap: 2px;
  font-size: 10px;
  font-weight: 600;
  padding: 1px 5px;
  border-radius: 4px;
  border: 1px solid transparent;
}

.tone-ok {
  color: var(--ok);
  background: var(--ok-bg);
  border-color: var(--ok-border);
}

.tone-warn {
  color: var(--warn);
  background: var(--warn-bg);
  border-color: var(--warn-border);
}

.tone-err {
  color: var(--err);
  background: var(--err-bg);
  border-color: var(--err-border);
}

.tone-muted {
  color: var(--ink-secondary);
  background: var(--muted-bg);
  border-color: var(--muted-border);
}

.axis-unrun {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  font-size: 10.5px;
  color: var(--ink-muted);
}
</style>
