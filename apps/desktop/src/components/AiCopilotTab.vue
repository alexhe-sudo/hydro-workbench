<script setup lang="ts">
import { ref, computed } from "vue";
import {
  Bot,
  ShieldAlert,
  Check,
  X,
  MapPin,
  Lock,
  Trash2,
  BookOpen,
  Search,
  Database,
  RefreshCw,
  AlertTriangle,
} from "lucide-vue-next";
import {
  workbenchState,
  activeProject,
  activeTreeNode,
  loadProjectGovernanceState,
  approvePendingAiPatch,
  rejectPendingAiPatch,
  highlightElementsOnMap,
  confirmHardConstraint,
  revokeHardConstraint,
  searchStandardsQuery,
  installSampleStandardsPack,
  reviewMemoryItem,
  pushToast,
} from "../stores/workbench";
import {
  formatCny,
  packStatusText,
  type ConstraintField,
  type ConstraintObjectType,
} from "../types/hydro";

// 1. Hard-constraint creation form (explicit engineer confirmation required)
const constraintId = ref("");
const objectType = ref<ConstraintObjectType>("Pipe");
const objectIdsText = ref("");
const selectedFields = ref<ConstraintField[]>(["Diameter"]);
const validDays = ref(30);
const showConstraintForm = ref(false);

const allFields: { key: ConstraintField; label: string }[] = [
  { key: "Diameter", label: "管径 (Diameter)" },
  { key: "Roughness", label: "粗糙度 (Roughness)" },
  { key: "ManningN", label: "曼宁系数 (ManningN)" },
  { key: "Length", label: "管长 (Length)" },
  { key: "Status", label: "启闭状态 (Status)" },
  { key: "Demand", label: "需水量 (Demand)" },
  { key: "MinorLoss", label: "局部水头损失" },
  { key: "Option", label: "全局选项" },
];

function prefillFromMapSelection(): void {
  const isSwmm = (workbenchState.networkMeta?.engine ?? workbenchState.networkView?.engine) === "swmm";
  if (workbenchState.selectedLinkIds.length > 0) {
    objectType.value = isSwmm ? "Conduit" : "Pipe";
    objectIdsText.value = workbenchState.selectedLinkIds.join(", ");
  } else if (workbenchState.selectedNodeIds.length > 0) {
    objectType.value = "Junction";
    objectIdsText.value = workbenchState.selectedNodeIds.join(", ");
  } else {
    pushToast("info", "当前地图未选中管段或节点，可手动输入对象 ID（逗号分隔）");
  }
  if (!constraintId.value.trim()) {
    constraintId.value = `hc-${Date.now().toString().slice(-6)}`;
  }
  showConstraintForm.value = true;
}

function toggleField(field: ConstraintField): void {
  const idx = selectedFields.value.indexOf(field);
  if (idx >= 0) {
    selectedFields.value.splice(idx, 1);
  } else {
    selectedFields.value.push(field);
  }
}

async function submitConstraint(): Promise<void> {
  const project = activeProject.value;
  const scenarioId = workbenchState.activeScenarioId;
  if (!project || !scenarioId) {
    pushToast("warn", "请先选择项目与工况");
    return;
  }
  const ids = objectIdsText.value
    .split(/[,，\s]+/)
    .map((s) => s.trim())
    .filter(Boolean);
  if (!constraintId.value.trim() || ids.length === 0 || selectedFields.value.length === 0) {
    pushToast("warn", "请完整填写约束编号、受限对象 ID 与受限字段");
    return;
  }
  const expiresAt = Math.floor(Date.now() / 1000) + Math.max(1, validDays.value) * 86400;
  const ok = await confirmHardConstraint({
    constraint_id: constraintId.value.trim(),
    project_id: project.project_id,
    model_version: project.base_doc_hash,
    scenario_ids: [scenarioId],
    object_type: objectType.value,
    object_ids: ids,
    fields: [...selectedFields.value],
    expires_at: expiresAt,
  });
  if (ok) {
    constraintId.value = "";
    objectIdsText.value = "";
    showConstraintForm.value = false;
  }
}

// 2. Standards Search (read-only knowledge pack)
const stdQueryText = ref("");
const stdClauseNo = ref("");
const stdMandatoryOnly = ref(false);
const stdMode = ref<"ProjectContext" | "Current" | "Historical">("ProjectContext");

async function runStandardsSearch(): Promise<void> {
  await searchStandardsQuery({
    query_text: stdQueryText.value.trim() || null,
    standard_code: null,
    clause_no: stdClauseNo.value.trim() || null,
    mandatory_only: stdMandatoryOnly.value,
    as_of_date: null,
    jurisdiction: null,
    mode: stdMode.value,
    limit: 12,
  });
}

const openMemoryItems = computed(() =>
  (workbenchState.projectMemory?.items ?? []).filter((m) => m.status === "open")
);

function formatExpiry(unixSec: number): string {
  try {
    return new Date(unixSec * 1000).toLocaleDateString("zh-CN");
  } catch {
    return String(unixSec);
  }
}

function refreshAll(): void {
  if (workbenchState.activeProjectId) {
    void loadProjectGovernanceState(workbenchState.activeProjectId);
  }
}
</script>

<template>
  <div class="copilot-wrap">
    <!-- Section 1: Pending AI Patches (MCP / Operator Proposals) -->
    <section class="gov-card">
      <div class="gov-head">
        <div class="gov-title">
          <Bot :size="14" />
          <span>待审批 AI 变更草案</span>
          <span v-if="workbenchState.pendingAiPatches.length > 0" class="badge badge-warn">
            {{ workbenchState.pendingAiPatches.length }}
          </span>
        </div>
        <button class="btn btn-sm btn-ghost" title="刷新主服务状态" @click="refreshAll">
          <RefreshCw :size="12" />
        </button>
      </div>

      <p class="gov-hint">
        AI 通过 MCP/REST 提交的 Patch 预览均在此冻结等待注册工程师人工确认；批准前不可修改工况，驳回仅记审计，不会自动升级为硬约束。
      </p>

      <div v-if="workbenchState.pendingAiPatches.length === 0" class="empty-mini">
        暂无待审批的 AI 变更句柄
      </div>

      <div v-else class="stack-list">
        <div v-for="patch in workbenchState.pendingAiPatches" :key="patch.handle" class="patch-item">
          <div class="patch-head">
            <span class="patch-name">{{ patch.name }}</span>
            <span class="badge" :class="patch.approved ? 'badge-ok' : 'badge-warn'">
              {{ patch.approved ? "已批准" : "待审批" }}
            </span>
          </div>
          <div class="patch-meta mono">
            <span>句柄: {{ patch.handle.slice(0, 10) }}…</span>
            <span>工况 {{ patch.scenario_id }}</span>
            <span>修订 #{{ patch.constraint_revision }}</span>
            <span>命中 {{ patch.preview.resolved_element_ids.length }} 构件</span>
            <span>价差 {{ formatCny(patch.cost_comparison.delta_cost_cny) }} 元</span>
          </div>
          <div class="diff-preview mono">
            <div v-for="(d, idx) in patch.preview.diffs" :key="idx" class="diff-line">
              {{ d.element_id ?? "GLOBAL" }}.{{ d.field }}: <del>{{ d.old_raw }}</del> → <b>{{ d.new_raw }}</b>
            </div>
          </div>
          <div class="action-row">
            <button
              class="btn btn-sm"
              :disabled="patch.scenario_id !== workbenchState.activeScenarioId"
              @click="highlightElementsOnMap(patch.preview.resolved_element_ids)"
            >
              <MapPin :size="11" />
              地图高亮影响区
            </button>
            <button
              v-if="!patch.approved"
              class="btn btn-sm btn-primary"
              :disabled="workbenchState.busy.reviewingPatch || patch.scenario_id !== workbenchState.activeScenarioId || patch.constraint_revision !== workbenchState.constraintsState?.revision"
              @click="approvePendingAiPatch(patch.handle)"
            >
              <Check :size="11" />
              批准
            </button>
            <button
              class="btn btn-sm btn-danger"
              :disabled="workbenchState.busy.reviewingPatch"
              @click="rejectPendingAiPatch(patch.handle)"
            >
              <X :size="11" />
              驳回
            </button>
          </div>
        </div>
      </div>
    </section>

    <!-- Section 2: Project Hard Constraints (0C8) -->
    <section class="gov-card">
      <div class="gov-head">
        <div class="gov-title">
          <Lock :size="14" />
          <span>项目硬约束（修订 #{{ workbenchState.constraintsState?.revision ?? 0 }}）</span>
        </div>
        <button class="btn btn-sm" @click="prefillFromMapSelection">
          + 显式确认约束
        </button>
      </div>

      <div v-if="showConstraintForm" class="constraint-form">
        <div class="form-grid">
          <label>
            <span class="field-label">约束编号</span>
            <input v-model="constraintId" class="input" placeholder="如 hc-no-p12" />
          </label>
          <label>
            <span class="field-label">对象类型</span>
            <select v-model="objectType" class="select">
              <option value="Pipe">Pipe（给水管）</option>
              <option value="Conduit">Conduit（排水管）</option>
              <option value="Link">Link（全部管段）</option>
              <option value="Junction">Junction（节点）</option>
              <option value="Pump">Pump（水泵）</option>
              <option value="Valve">Valve（阀门）</option>
              <option value="GlobalOption">GlobalOption</option>
            </select>
          </label>
        </div>
        <label class="full-field">
          <span class="field-label">受限对象 ID（逗号分隔，大小写不敏感）</span>
          <input v-model="objectIdsText" class="input mono" placeholder="P12, P13 或 SMALL" />
        </label>
        <div class="field-chips">
          <span class="field-label">禁止修改字段：</span>
          <div class="chips-wrap">
            <button
              v-for="f in allFields"
              :key="f.key"
              type="button"
              class="chip-toggle"
              :class="{ active: selectedFields.includes(f.key) }"
              @click="toggleField(f.key)"
            >
              {{ f.label }}
            </button>
          </div>
        </div>
        <div class="form-footer">
          <label class="days-label">
            <span>有效天数</span>
            <input v-model.number="validDays" type="number" min="1" max="365" class="input num days-input" />
          </label>
          <div class="action-row">
            <button class="btn btn-sm" @click="showConstraintForm = false">取消</button>
            <button
              class="btn btn-sm btn-primary"
              :disabled="workbenchState.busy.updatingConstraints"
              @click="submitConstraint"
            >
              确认生效
            </button>
          </div>
        </div>
      </div>

      <div
        v-if="!workbenchState.constraintsState || workbenchState.constraintsState.constraints.length === 0"
        class="empty-mini"
      >
        当前项目无生效硬约束（桌面/MCP/确定性寻优共用同一约束库）
      </div>

      <div v-else class="stack-list">
        <div
          v-for="c in workbenchState.constraintsState.constraints"
          :key="c.constraint_id"
          class="constraint-item"
        >
          <div class="patch-head">
            <span class="mono constraint-id">{{ c.constraint_id }}</span>
            <button
              class="btn btn-sm btn-ghost danger-txt"
              title="撤销约束（记录审计修订）"
              :disabled="workbenchState.busy.updatingConstraints"
              @click="revokeHardConstraint(c.constraint_id)"
            >
              <Trash2 :size="11" />
              撤销
            </button>
          </div>
          <div class="constraint-detail mono">
            <span>{{ c.object_type }}: {{ c.object_ids.join(", ") }}</span>
            <span>禁改: {{ c.fields.join(", ") }}</span>
            <span>至 {{ formatExpiry(c.expires_at) }}</span>
          </div>
        </div>
      </div>
    </section>

    <!-- Section 3: Pending Project Memory / Proposals -->
    <section v-if="openMemoryItems.length > 0" class="gov-card">
      <div class="gov-head">
        <div class="gov-title">
          <ShieldAlert :size="14" />
          <span>待审项目记忆与提案（{{ openMemoryItems.length }}）</span>
        </div>
      </div>
      <div class="stack-list">
        <div v-for="item in openMemoryItems" :key="item.memory_id" class="memory-item">
          <div class="patch-head">
            <span class="badge badge-muted">{{ item.item_type }}</span>
            <span class="mono muted-xs">{{ item.proposed_by }}</span>
          </div>
          <p class="mem-content">{{ item.content }}</p>
          <div v-if="item.item_type === 'constraint_proposal'" class="diff-preview">
            <strong>批准后将立即生效，所列工况包含其子工况。请核对以下范围。</strong>
            <div>项目 {{ item.project_id }}</div>
            <div>默认模型 {{ activeProject?.base_doc_hash }}</div>
            <div class="mono">{{ item.scope_json || "缺少约束范围，请驳回后重新提案" }}</div>
          </div>
          <div class="action-row">
            <button
              class="btn btn-sm btn-primary"
              :disabled="workbenchState.busy.updatingConstraints || (item.item_type === 'constraint_proposal' && !item.scope_json)"
              @click="reviewMemoryItem({ memoryId: item.memory_id, decision: 'approved' })"
            >
              <Check :size="11" />
              {{ item.item_type === "constraint_proposal" ? "确认并启用硬约束" : "批准记录" }}
            </button>
            <button
              class="btn btn-sm"
              :disabled="workbenchState.busy.updatingConstraints"
              @click="reviewMemoryItem({ memoryId: item.memory_id, decision: 'rejected' })"
            >
              <X :size="11" />
              驳回
            </button>
          </div>
        </div>
      </div>
    </section>

    <!-- Section 4: Independent Standards Search (0C10) -->
    <section class="gov-card">
      <div class="gov-head">
        <div class="gov-title">
          <BookOpen :size="14" />
          <span>离线规范条文检索</span>
        </div>
        <button
          v-if="workbenchState.serverStatus?.standards_status !== 'Ready'"
          class="btn btn-sm"
          :disabled="workbenchState.busy.searchingStandards"
          @click="installSampleStandardsPack"
        >
          <Database :size="11" />
          安装样本规范包
        </button>
      </div>

      <div class="search-controls">
        <input
          v-model="stdQueryText"
          class="input"
          placeholder="中文关键词（如：充满度、圆管、事故供水）"
          @keyup.enter="runStandardsSearch"
        />
        <div class="search-subrow">
          <input
            v-model="stdClauseNo"
            class="input mono clause-input"
            placeholder="精确条号如 5.2.4"
            @keyup.enter="runStandardsSearch"
          />
          <select v-model="stdMode" class="select mode-select">
            <option value="ProjectContext">项目上下文</option>
            <option value="Current">现行规范</option>
            <option value="Historical">含历史废止</option>
          </select>
          <button
            class="btn btn-sm btn-primary"
            :disabled="workbenchState.busy.searchingStandards"
            @click="runStandardsSearch"
          >
            <Search :size="11" />
            查询
          </button>
        </div>
        <label class="check-inline">
          <input v-model="stdMandatoryOnly" type="checkbox" />
          <span>仅看国标强制性条文（严禁与软件控制级别混淆）</span>
        </label>
      </div>

      <div v-if="workbenchState.standardsResponse" class="std-results">
        <div class="std-meta">
          <span>{{ packStatusText(workbenchState.standardsResponse.pack_status) }}</span>
          <span v-if="workbenchState.standardsResponse.pack_version" class="mono">
            v{{ workbenchState.standardsResponse.pack_version }}
          </span>
          <span>命中 {{ workbenchState.standardsResponse.total }} 条</span>
        </div>
        <div v-if="workbenchState.standardsResponse.message" class="warn-strip">
          <AlertTriangle :size="12" />
          <span>{{ workbenchState.standardsResponse.message }}</span>
        </div>
        <div
          v-for="hit in workbenchState.standardsResponse.results"
          :key="hit.clause_uid"
          class="clause-card"
        >
          <div class="patch-head">
            <span class="mono clause-code">{{ hit.standard_code }}-{{ hit.edition }} §{{ hit.clause_no }}</span>
            <span
              class="badge"
              :class="
                hit.normative_mandatory === true
                  ? 'badge-err'
                  : hit.status === 'Superseded'
                    ? 'badge-warn'
                    : 'badge-muted'
              "
            >
              {{
                hit.normative_mandatory === true
                  ? "国标强条"
                  : hit.status === "Superseded"
                    ? "已废止"
                    : hit.source_category
              }}
            </span>
          </div>
          <div class="clause-title">{{ hit.title }}</div>
          <p class="clause-summary">{{ hit.summary }}</p>
          <div v-if="hit.table_note" class="clause-note">表注：{{ hit.table_note }}</div>
          <div class="clause-foot mono">
            <span>生效: {{ hit.effective_from }}{{ hit.effective_until ? ` ~ ${hit.effective_until}` : " 起" }}</span>
            <span>{{ hit.verification_status }}</span>
          </div>
        </div>
      </div>

      <div v-if="activeTreeNode && workbenchState.recentEvents.length > 0" class="event-mini">
        <span class="muted-xs">最近主服务事件：#{{ workbenchState.recentEvents[0].event_id }} {{ workbenchState.recentEvents[0].event_type }}</span>
      </div>
    </section>
  </div>
</template>

<style scoped>
.copilot-wrap {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.gov-card {
  background: var(--bg-surface);
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
  padding: 10px;
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.gov-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
}

.gov-title {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: 12.5px;
  font-weight: 700;
  color: var(--ink-primary);
}

.gov-hint {
  margin: 0;
  font-size: 11px;
  line-height: 1.45;
  color: var(--ink-muted);
}

.empty-mini {
  font-size: 11.5px;
  color: var(--ink-muted);
  background: var(--bg-subtle);
  border: 1px dashed var(--border);
  border-radius: var(--radius-sm);
  padding: 10px;
  text-align: center;
}

.stack-list {
  display: flex;
  flex-direction: column;
  gap: 7px;
}

.patch-item,
.constraint-item,
.memory-item,
.clause-card {
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  padding: 8px;
  background: #fbfdff;
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.patch-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
}

.patch-name,
.constraint-id,
.clause-code {
  font-size: 12px;
  font-weight: 600;
  color: var(--ink-primary);
}

.patch-meta,
.constraint-detail,
.clause-foot {
  display: flex;
  flex-wrap: wrap;
  gap: 6px 10px;
  font-size: 10.5px;
  color: var(--ink-secondary);
}

.diff-preview {
  max-height: 220px;
  overflow: auto;
  overflow-wrap: anywhere;
  background: #f1f5f9;
  border-radius: 4px;
  padding: 5px 7px;
  font-size: 10.5px;
  color: #1e293b;
}

.diff-line del {
  color: #b91c1c;
}

.diff-line b {
  color: #0f766e;
}

.action-row {
  display: flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.btn-danger {
  color: #b91c1c;
  border-color: #f3c4c4;
  background: #fff5f5;
}

.danger-txt {
  color: #b91c1c;
}

.constraint-form {
  background: var(--bg-subtle);
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  padding: 8px;
  display: flex;
  flex-direction: column;
  gap: 7px;
}

.form-grid {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 6px;
}

.full-field {
  display: flex;
  flex-direction: column;
  gap: 3px;
}

.field-label {
  font-size: 11px;
  color: var(--ink-secondary);
  font-weight: 600;
}

.field-chips {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.chips-wrap {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
}

.chip-toggle {
  border: 1px solid var(--border);
  background: var(--bg-surface);
  color: var(--ink-secondary);
  font-size: 10.5px;
  padding: 2px 6px;
  border-radius: 99px;
  cursor: pointer;
}

.chip-toggle.active {
  background: var(--brand);
  border-color: var(--brand);
  color: #ffffff;
}

.form-footer {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}

.days-label {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 11px;
  color: var(--ink-secondary);
}

.days-input {
  width: 64px;
}

.search-controls {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.search-subrow {
  display: flex;
  gap: 5px;
}

.clause-input {
  flex: 1;
  min-width: 0;
}

.mode-select {
  width: 106px;
}

.check-inline {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 11px;
  color: var(--ink-secondary);
  cursor: pointer;
}

.std-results {
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.std-meta {
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 11px;
  color: var(--ink-secondary);
}

.warn-strip {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 6px 8px;
  border-radius: 4px;
  background: var(--warn-bg);
  color: #7c4907;
  font-size: 11px;
}

.clause-title {
  font-size: 11.5px;
  font-weight: 600;
  color: var(--ink-primary);
}

.clause-summary,
.mem-content {
  margin: 0;
  font-size: 11px;
  line-height: 1.45;
  color: var(--ink-secondary);
  white-space: pre-wrap;
}

.clause-note {
  font-size: 10.5px;
  color: #134e4a;
  background: #f0fdfa;
  border-radius: 4px;
  padding: 4px 6px;
}

.muted-xs {
  font-size: 10.5px;
  color: var(--ink-muted);
}

.event-mini {
  border-top: 1px solid var(--border);
  padding-top: 5px;
}
</style>
