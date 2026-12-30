<script setup lang="ts">
import { computed, reactive } from "vue";
import { ShieldAlert, GitBranch, CheckSquare } from "lucide-vue-next";
import {
  importWizardState,
  submitDependencyReviews,
} from "../../stores/importWizard";
import type { BindingState, DependencyDecision } from "../../types/hydrograph";

const stateLabels: Record<BindingState, string> = {
  active: "生效中", pending_review: "待复核", superseded: "已替代",
  target_missing: "目标缺失", invalidated: "已失效",
};

const decisionDraft = reactive<Record<string, DependencyDecision>>({});
const replacementIdDraft = reactive<Record<string, string>>({});
const noteDraft = reactive<Record<string, string>>({});

function selectedDecision(impactId: string, existing?: DependencyDecision | null) {
  return existing ?? decisionDraft[impactId] ?? "";
}

const pending = computed(() => importWizardState.dependencyImpacts.filter(
  (imp) => imp.blocking_commit && !imp.reviewer_decision
));
const ready = computed(() => pending.value.length > 0 && pending.value.every((imp) => {
  const decision = decisionDraft[imp.impact_id];
  if (decision === "create_superseded_constraint") return Boolean(replacementIdDraft[imp.impact_id]?.trim());
  if (decision === "carry_forward_to_new_targets") return imp.affected_new_ids.length > 0;
  return decision === "mark_target_missing_and_require_admin_revoke";
}));

async function handleSubmitReviews(): Promise<void> {
  if (!ready.value) return;
  const payload = pending.value
    .map((imp) => {
      const dec = decisionDraft[imp.impact_id];
      return {
        impact_id: imp.impact_id,
        decision: dec,
        replacement_constraint_id:
          dec === "create_superseded_constraint"
            ? replacementIdDraft[imp.impact_id]?.trim() || null
            : null,
        note: noteDraft[imp.impact_id]?.trim() || "工程师复核确认",
      };
    });
  if (payload.length === 0) return;
  await submitDependencyReviews(payload);
}
</script>

<template>
  <div class="remap-panel">
    <div class="section-block">
      <h4><GitBranch :size="14" /> 对象重映射清单（UID 与引擎编号分离）</h4>
      <div v-if="importWizardState.remaps.length === 0" class="muted-empty">
        当前会话无拆管、合井、删除、替换或 ID 重用重映射记录。
      </div>
      <table v-else class="data-table">
        <thead>
          <tr>
            <th>映射类型</th>
            <th>原编号</th>
            <th>新编号</th>
            <th>复核状态</th>
            <th>说明</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="r in importWizardState.remaps" :key="r.remap_id">
            <td>
              <span class="kind-badge" :class="r.kind">{{ r.kind }}</span>
            </td>
            <td class="mono">{{ r.old_engine_ids.join(", ") || "-" }}</td>
            <td class="mono">{{ r.new_engine_ids.join(", ") || "-" }}</td>
            <td class="mono">{{ r.review_status }}</td>
            <td>{{ r.note.replace(/\n\[property-digest=(?:blake3:)?[a-f0-9]{64}\]$/, "") }}</td>
          </tr>
        </tbody>
      </table>
    </div>

    <div class="section-block">
      <div class="dep-header">
        <h4><ShieldAlert :size="14" /> 硬约束与规范引用依赖复核（失效 ≠ 自动解除约束）</h4>
        <button
          class="btn btn-primary"
          :disabled="importWizardState.busy.reviewingDependencies || !ready"
          @click="handleSubmitReviews"
        >
          <CheckSquare :size="13" />
          {{ importWizardState.busy.reviewingDependencies ? "提交复核中..." : `提交复核（${pending.length} 项）` }}
        </button>
      </div>

      <div v-if="importWizardState.dependencyImpacts.length === 0" class="muted-empty">
        当前未触发既有硬约束或正式规范引用失效影响。
      </div>
      <div v-else class="impact-list">
        <div
          v-for="imp in importWizardState.dependencyImpacts"
          :key="imp.impact_id"
          class="impact-card"
          :class="{ blocking: imp.blocking_commit && !imp.reviewer_decision }"
        >
          <div class="impact-top">
            <span class="dep-tag" :class="imp.kind">
              {{ imp.kind === "hard_constraint" ? "项目硬约束" : "规范引文" }}
            </span>
            <strong>{{ imp.title }}</strong>
            <span class="state-tag">{{ stateLabels[imp.binding_state] }}</span>
          </div>
          <p class="impact-note">{{ imp.review_note }}</p>
          <div class="impact-ids mono">
            原对象: {{ imp.affected_old_ids.join(", ") || "-" }} →
            新对象: {{ imp.affected_new_ids.join(", ") || "（目标缺失）" }}
          </div>
          <p v-if="imp.reviewer_decision" class="impact-note">复核决定已记录。{{ imp.blocking_commit ? "仍需管理员处理，暂不可提交工况。" : "" }}</p>
          <p v-else-if="imp.kind === 'standard_citation'" class="impact-note">该引用不随模型自动继承，复核前不进入新报告。</p>
          <div v-else-if="imp.blocking_commit" class="decision-row">
            <select
              :value="selectedDecision(imp.impact_id, imp.reviewer_decision)"
              class="select"
              aria-label="复核决定"
              :disabled="Boolean(imp.reviewer_decision)"
              @change="decisionDraft[imp.impact_id] = ($event.target as HTMLSelectElement).value as DependencyDecision"
            >
              <option disabled value="">请选择复核决定</option>
              <option :disabled="!imp.affected_new_ids.length" value="carry_forward_to_new_targets">延续约束至新映射对象</option>
              <option value="create_superseded_constraint">使用已确认的替代约束</option>
              <option value="mark_target_missing_and_require_admin_revoke">
                标记目标缺失（需管理员显式撤销，严禁自动解除）
              </option>
            </select>
            <input
              v-if="selectedDecision(imp.impact_id, imp.reviewer_decision) === 'create_superseded_constraint'"
              v-model="replacementIdDraft[imp.impact_id]"
              aria-label="已确认替代约束 ID"
              class="input"
              :disabled="Boolean(imp.reviewer_decision)"
              placeholder="必填：已确认替代约束 ID"
            />
            <input
              v-model="noteDraft[imp.impact_id]"
              aria-label="复核意见"
              class="input"
              :disabled="Boolean(imp.reviewer_decision)"
              placeholder="复核意见"
            />
          </div>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.remap-panel {
  display: flex;
  flex-direction: column;
  gap: 12px;
}
.section-block {
  padding: 12px;
  background: var(--bg-surface);
  border: 1px solid var(--border);
  border-radius: 8px;
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.section-block h4 {
  margin: 0;
  font-size: 13px;
  display: flex;
  align-items: center;
  gap: 6px;
}
.dep-header {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 8px;
}
.muted-empty {
  font-size: 12px;
  color: var(--text-muted);
}
.data-table {
  width: 100%;
  border-collapse: collapse;
  font-size: 12px;
}
.data-table th,
.data-table td {
  padding: 6px 8px;
  border-bottom: 1px solid var(--border);
  text-align: left;
}
.kind-badge {
  display: inline-block;
  padding: 1px 6px;
  border-radius: 4px;
  font-size: 11px;
  font-weight: 600;
  background: #e2e8f0;
  color: #334155;
}
.kind-badge.id_reused,
.kind-badge.deleted {
  background: #fee2e2;
  color: #991b1b;
}
.kind-badge.split,
.kind-badge.merged {
  background: #fef3c7;
  color: #92400e;
}
.impact-list {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.impact-card {
  padding: 10px;
  border: 1px solid var(--border);
  border-radius: 6px;
  background: var(--bg-app);
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.impact-card.blocking {
  border-color: #ef4444;
}
.impact-top {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 12px;
}
.dep-tag {
  padding: 2px 6px;
  border-radius: 4px;
  font-size: 11px;
  font-weight: 600;
}
.dep-tag.hard_constraint {
  background: #fee2e2;
  color: #b91c1c;
}
.dep-tag.standard_citation {
  background: #fef3c7;
  color: #92400e;
}
.state-tag {
  margin-left: auto;
  font-size: 11px;
  color: var(--text-secondary);
}
.impact-note {
  margin: 0;
  font-size: 12px;
  color: var(--text-secondary);
}
.impact-ids {
  font-size: 11px;
  color: var(--text-muted);
}
.decision-row {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
}
.select,
.input {
  padding: 5px 8px;
  border: 1px solid var(--border);
  border-radius: 5px;
  background: var(--bg-surface);
  color: var(--text-primary);
  font-size: 12px;
}
.decision-row .select {
  flex: 1.35 1 310px;
  min-width: 0;
}
.decision-row .input {
  flex: 1 1 210px;
  min-width: 0;
}
</style>
