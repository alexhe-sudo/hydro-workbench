<script setup lang="ts">
import { ShieldCheck, Wrench, Coins, Bot } from "lucide-vue-next";
import { workbenchState } from "../stores/workbench";
import FourAxisAuditTab from "./FourAxisAuditTab.vue";
import PatchEditorTab from "./PatchEditorTab.vue";
import CostBreakdownTab from "./CostBreakdownTab.vue";
import AiCopilotTab from "./AiCopilotTab.vue";
</script>

<template>
  <aside class="right-panel">
    <div class="tab-bar">
      <button
        class="tab-btn"
        :class="{ active: workbenchState.rightTab === 'audit' }"
        @click="workbenchState.rightTab = 'audit'"
      >
        <ShieldCheck :size="13" />
        四轴审计
      </button>
      <button
        class="tab-btn"
        :class="{ active: workbenchState.rightTab === 'patch' }"
        @click="workbenchState.rightTab = 'patch'"
      >
        <Wrench :size="13" />
        调参 / Patch
        <span
          v-if="workbenchState.selectedLinkIds.length + workbenchState.selectedNodeIds.length > 0"
          class="sel-dot"
        />
      </button>
      <button
        class="tab-btn"
        :class="{ active: workbenchState.rightTab === 'cost' }"
        @click="workbenchState.rightTab = 'cost'"
      >
        <Coins :size="13" />
        造价
      </button>
      <button
        class="tab-btn"
        :class="{ active: workbenchState.rightTab === 'copilot' }"
        @click="workbenchState.rightTab = 'copilot'"
      >
        <Bot :size="13" />
        AI / 约束
        <span v-if="workbenchState.pendingAiPatches.length > 0" class="pending-pill">
          {{ workbenchState.pendingAiPatches.length }}
        </span>
      </button>
    </div>

    <div class="tab-content">
      <FourAxisAuditTab v-show="workbenchState.rightTab === 'audit'" />
      <PatchEditorTab v-show="workbenchState.rightTab === 'patch'" />
      <CostBreakdownTab v-show="workbenchState.rightTab === 'cost'" />
      <AiCopilotTab v-show="workbenchState.rightTab === 'copilot'" />
    </div>
  </aside>
</template>

<style scoped>
.right-panel {
  width: 392px;
  min-width: 340px;
  background: var(--bg-surface);
  border-left: 1px solid var(--border);
  display: flex;
  flex-direction: column;
  flex-shrink: 0;
  overflow: hidden;
}

.tab-bar {
  height: 36px;
  background: var(--bg-subtle);
  border-bottom: 1px solid var(--border);
  display: grid;
  grid-template-columns: repeat(4, 1fr);
  flex-shrink: 0;
}

.tab-btn {
  border: none;
  border-bottom: 2px solid transparent;
  background: transparent;
  color: var(--ink-secondary);
  font-size: 12px;
  font-weight: 600;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 5px;
  cursor: pointer;
  position: relative;
}

.tab-btn:hover {
  color: var(--ink-primary);
  background: rgba(20, 83, 136, 0.04);
}

.tab-btn.active {
  color: var(--brand);
  background: var(--bg-surface);
  border-bottom-color: var(--brand);
}

.sel-dot {
  width: 6px;
  height: 6px;
  border-radius: 99px;
  background: #d97706;
}

.pending-pill {
  min-width: 15px;
  height: 15px;
  padding: 0 4px;
  border-radius: 99px;
  background: #d97706;
  color: #ffffff;
  font-size: 10px;
  line-height: 15px;
  text-align: center;
}

.tab-content {
  flex: 1;
  overflow-y: auto;
  padding: 10px 12px;
  background: #f8fafd;
}
</style>
