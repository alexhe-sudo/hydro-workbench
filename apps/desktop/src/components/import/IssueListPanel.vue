<script setup lang="ts">
import { computed, ref } from "vue";
import { XCircle, AlertTriangle, CheckCircle2, Wrench } from "lucide-vue-next";
import {
  importWizardState,
  loadIssues,
  selectIssue,
  previewRepairs,
} from "../../stores/importWizard";
import type { GraphIssue } from "../../types/hydrograph";

const emit = defineEmits<{
  (e: "locate", issue: GraphIssue): void;
  (e: "go-repairs"): void;
}>();

const counts = computed(
  () =>
    importWizardState.issuePage?.counts ??
    importWizardState.session?.counts ?? { red: 0, yellow: 0, green: 0, blocking: 0 }
);

const items = computed(() => importWizardState.issuePage?.items ?? []);
const result = computed(() => importWizardState.issuePage);
const pages = computed(() => result.value ? Math.ceil(result.value.total / result.value.page_size) : 0);

async function changePage(page: number): Promise<void> {
  if (await loadIssues(page)) table.value?.scrollTo({ top: 0 });
}
const table = ref<HTMLElement | null>(null);

async function setSeverityFilter(sev: string): Promise<void> {
  importWizardState.issueFilterSeverity = sev;
  await loadIssues(1);
}

async function handlePreviewSingle(issue: GraphIssue): Promise<void> {
  if (issue.proposed_repairs.length === 0) return;
  selectIssue(issue);
  if (await previewRepairs([issue.proposed_repairs[0]])) emit("go-repairs");
}
</script>

<template>
  <div class="issue-panel">
    <div class="summary-bar">
      <button
        class="sev-chip red"
        :class="{ active: importWizardState.issueFilterSeverity === 'red' }"
        @click="setSeverityFilter(importWizardState.issueFilterSeverity === 'red' ? 'all' : 'red')"
      >
        <XCircle :size="14" />
        红色阻断 {{ counts.red }}
      </button>
      <button
        class="sev-chip yellow"
        :class="{ active: importWizardState.issueFilterSeverity === 'yellow' }"
        @click="setSeverityFilter(importWizardState.issueFilterSeverity === 'yellow' ? 'all' : 'yellow')"
      >
        <AlertTriangle :size="14" />
        黄色待核 {{ counts.yellow }}
      </button>
      <button
        class="sev-chip green"
        :class="{ active: importWizardState.issueFilterSeverity === 'green' }"
        @click="setSeverityFilter(importWizardState.issueFilterSeverity === 'green' ? 'all' : 'green')"
      >
        <CheckCircle2 :size="14" />
        规则已检通过 {{ counts.green }}
      </button>
      <span class="disclaimer">
        说明：绿色仅表示当前清洗规则已通过，不代表水力求解或国家规范合规结论。
      </span>
    </div>

    <div ref="table" class="table-wrap">
      <table class="data-table">
        <thead>
          <tr>
            <th>编号</th>
            <th>规则</th>
            <th>级别</th>
            <th>涉及对象</th>
            <th>问题描述</th>
            <th>建议修复</th>
          </tr>
        </thead>
        <tbody>
          <tr
            v-for="iss in items"
            :key="iss.issue_id"
            :class="{ selected: importWizardState.selectedIssueId === iss.issue_id }"
            @click="selectIssue(iss); emit('locate', iss)"
          >
            <td class="mono">{{ iss.issue_id }}</td>
            <td class="mono rule-code">{{ iss.rule_id }}</td>
            <td>
              <span class="badge" :class="iss.severity">
                {{ iss.severity === "red" ? "阻断" : iss.severity === "yellow" ? "待核" : "通过" }}
              </span>
            </td>
            <td class="mono">{{ iss.object_uids.slice(0, 3).join(", ") || "-" }}</td>
            <td>{{ iss.message }}</td>
            <td>
              <button
                v-if="iss.proposed_repairs.length > 0"
                class="btn small"
                @click.stop="handlePreviewSingle(iss)"
              >
                <Wrench :size="12" /> 预览修复 ({{ iss.proposed_repairs.length }})
              </button>
              <span v-else class="muted">需人工确认/外部修正</span>
            </td>
          </tr>
          <tr v-if="items.length === 0">
            <td colspan="6" class="empty-cell">当前筛选条件下无记录</td>
          </tr>
        </tbody>
      </table>
    </div>
    <nav v-if="result && pages > 1" class="pager" aria-label="体检问题翻页">
      <span>共 {{ result.total }} 条</span>
      <button class="btn small" :disabled="result.page <= 1 || importWizardState.busy.loadingIssues"
        @click="changePage(result.page - 1)">上一页</button>
      <span aria-live="polite">{{ result.page }} / {{ pages }}</span>
      <button class="btn small" :disabled="result.page >= pages || importWizardState.busy.loadingIssues"
        @click="changePage(result.page + 1)">下一页</button>
    </nav>
  </div>
</template>

<style scoped>
.issue-panel {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.summary-bar {
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
}
.sev-chip {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 5px 10px;
  border-radius: 999px;
  border: 1px solid var(--border);
  background: var(--bg-surface);
  cursor: pointer;
  font-size: 12px;
  font-weight: 600;
}
.sev-chip.red {
  color: #b91c1c;
}
.sev-chip.red.active {
  background: #fee2e2;
  border-color: #ef4444;
}
.sev-chip.yellow {
  color: #b45309;
}
.sev-chip.yellow.active {
  background: #fef3c7;
  border-color: #f59e0b;
}
.sev-chip.green {
  color: #047857;
}
.sev-chip.green.active {
  background: #d1fae5;
  border-color: #10b981;
}
.disclaimer {
  margin-left: auto;
  font-size: 11px;
  color: var(--text-muted);
}
.table-wrap {
  max-height: 260px;
  overflow: auto;
  border: 1px solid var(--border);
  border-radius: 6px;
}
.pager {
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: 12px;
  font-size: 12px;
  font-variant-numeric: tabular-nums;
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
.data-table th {
  position: sticky;
  top: 0;
  background: var(--bg-surface);
  z-index: 1;
}
.data-table tr.selected {
  background: rgba(20, 83, 136, 0.1);
}
.badge {
  display: inline-block;
  padding: 1px 6px;
  border-radius: 4px;
  font-size: 11px;
  font-weight: 600;
}
.badge.red {
  background: #fee2e2;
  color: #b91c1c;
}
.badge.yellow {
  background: #fef3c7;
  color: #b45309;
}
.badge.green {
  background: #d1fae5;
  color: #047857;
}
.rule-code {
  font-weight: 600;
}
.muted {
  color: var(--text-muted);
  font-size: 11px;
}
.empty-cell {
  text-align: center;
  padding: 18px;
  color: var(--text-secondary);
}
</style>
