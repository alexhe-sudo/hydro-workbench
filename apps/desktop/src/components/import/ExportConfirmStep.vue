<script setup lang="ts">
import { computed, ref } from "vue";
import { FileCheck2, Rocket, ShieldCheck, AlertOctagon } from "lucide-vue-next";
import {
  importWizardState,
  previewExport,
  commitImport,
} from "../../stores/importWizard";

const projectName = ref("");
const scenarioName = ref("清洗导入基准工况");
const scenarioType = ref("Normal");
const notes = ref("");
const autoRun = ref(false);

const canPreview = computed(() => {
  const s = importWizardState.session;
  if (!s || !s.snapshot_id) return false;
  return s.counts.blocking === 0 && s.pending_dependency_reviews === 0;
});

const canCommit = computed(() => {
  const p = importWizardState.exportPreview;
  if (!p || !canPreview.value || p.session_id !== importWizardState.session?.session_id ||
      p.revision !== importWizardState.session.revision) return false;
  return (
    p.unresolved_blockers.length === 0 &&
    p.unresolved_dependency_impacts.length === 0 &&
    !importWizardState.busy.committing
  );
});

async function handleCommit(): Promise<void> {
  await commitImport({
    projectName: projectName.value.trim() || undefined,
    scenarioName: scenarioName.value.trim() || undefined,
    scenarioType: scenarioType.value,
    notes: notes.value.trim() || undefined,
    autoRun: autoRun.value,
  });
}
</script>

<template>
  <div class="step-pane">
    <div class="step-header">
      <div>
        <h3>⑦ 确定性 INP 导出预览、四状态核验与原子提交</h3>
        <p class="hint">
          导出前自动执行 INP 回读解析、领域算前验证（拒绝 HardBlock）及拓扑参数一致性核对；修改任意来源、映射、修复或约束将自动作废旧预览凭据。
        </p>
      </div>
      <button
        class="btn btn-primary"
        :disabled="!canPreview || importWizardState.busy.previewingExport || importWizardState.busy.committing"
        @click="previewExport(scenarioName)"
      >
        <FileCheck2 :size="14" />
        {{ importWizardState.busy.previewingExport ? "正在回读核验并冻结..." : "生成冻结导出预览" }}
      </button>
    </div>

    <div v-if="!canPreview" class="block-alert">
      <AlertOctagon :size="15" />
      <span>
        尚存在 {{ importWizardState.session?.counts.blocking ?? 0 }} 项红色阻断问题与
        {{ importWizardState.session?.pending_dependency_reviews ?? 0 }} 项未复核硬约束/引用依赖，禁止生成正式导出凭据。
      </span>
    </div>

    <div v-if="importWizardState.exportPreview" class="preview-body">
      <div class="readiness-grid">
        <div class="r-card ok">
          <span class="r-label">① 清洗规则</span>
          <strong>{{ importWizardState.exportPreview.readiness.cleaning_rules_clear ? "已清零阻断" : "未通过" }}</strong>
        </div>
        <div class="r-card ok">
          <span class="r-label">② 模型可解析</span>
          <strong>{{ importWizardState.exportPreview.readiness.model_parseable ? "INP 回读通过" : "失败" }}</strong>
        </div>
        <div class="r-card ok">
          <span class="r-label">③ 算前验证</span>
          <strong>{{ importWizardState.exportPreview.readiness.pre_solve_valid ? "0 HardBlock" : "阻断" }}</strong>
        </div>
        <div class="r-card neutral">
          <span class="r-label">④ 求解与合规</span>
          <strong>未求解 / 未评价（须独立 Worker 实算）</strong>
        </div>
      </div>

      <div class="stats-bar mono">
        <span>节点: {{ importWizardState.exportPreview.node_count }}</span>
        <span>管段: {{ importWizardState.exportPreview.link_count }}</span>
        <span>总管长: {{ importWizardState.exportPreview.total_length_m.toFixed(1) }} m</span>
        <span>来源覆盖率: {{ (importWizardState.exportPreview.source_coverage_ratio * 100).toFixed(1) }}%</span>
        <span>显式默认值: {{ importWizardState.exportPreview.explicit_defaults.length }} 项</span>
        <span>INP Hash: {{ importWizardState.exportPreview.inp_hash.slice(0, 18) }}…</span>
      </div>

      <div v-if="importWizardState.exportPreview.explicit_defaults.length > 0" class="defaults-box">
        <h5>显式采用默认值清单（绝不静默填零）</h5>
        <ul>
          <li
            v-for="(d, idx) in importWizardState.exportPreview.explicit_defaults.slice(0, 20)"
            :key="idx"
            class="mono"
          >
            {{ d.engine_id }}.{{ d.field }} = {{ d.adopted_value }}（{{ d.reason }}）
          </li>
        </ul>
      </div>

      <pre class="inp-preview mono">{{ importWizardState.exportPreview.inp_preview_lines.slice(0, 40).join("\n") }}</pre>

      <div class="commit-form">
        <div v-if="!importWizardState.boundProjectId" class="field">
          <label>项目名称</label>
          <input v-model="projectName" class="input" placeholder="新建工程项目名" />
        </div>
        <div class="field">
          <label>工况名称</label>
          <input v-model="scenarioName" class="input" />
        </div>
        <div class="field">
          <label>备注说明</label>
          <input v-model="notes" class="input" placeholder="记录本次底图清洗依据与版本" />
        </div>
        <label class="checkbox-row">
          <input v-model="autoRun" type="checkbox" />
          <span>提交成功后自动向新绑定的正式工况发起独立 Worker 水力求解</span>
        </label>

        <button
          class="btn commit-btn"
          :disabled="!canCommit"
          @click="handleCommit"
        >
          <Rocket :size="15" />
          {{ importWizardState.busy.committing ? "正在原子提交..." : "原子提交并生成正式工况" }}
        </button>
      </div>
    </div>

    <div v-else class="empty-box">
      <ShieldCheck :size="16" />
      <span>清零红色阻断并复核完硬约束后，点击右上角「生成冻结导出预览」以签发一次性冻结凭据。</span>
    </div>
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
.block-alert {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 10px 12px;
  background: #fee2e2;
  border: 1px solid #ef4444;
  border-radius: 6px;
  color: #991b1b;
  font-size: 12px;
}
.preview-body {
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.readiness-grid {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 8px;
}
.r-card {
  padding: 8px 10px;
  border-radius: 6px;
  border: 1px solid var(--border);
  display: flex;
  flex-direction: column;
  gap: 2px;
  font-size: 12px;
}
.r-card.ok {
  background: #ecfdf5;
  border-color: #10b981;
  color: #065f46;
}
.r-card.neutral {
  background: var(--bg-surface);
  color: var(--text-secondary);
}
.r-label {
  font-size: 11px;
  opacity: 0.8;
}
.stats-bar {
  display: flex;
  flex-wrap: wrap;
  gap: 12px;
  padding: 8px 10px;
  border-radius: 6px;
  background: var(--bg-surface);
  border: 1px solid var(--border);
  font-size: 12px;
}
.defaults-box {
  padding: 8px 10px;
  border-radius: 6px;
  background: #fefce8;
  border: 1px solid #eab308;
  font-size: 11px;
}
.defaults-box h5 {
  margin: 0 0 4px;
  font-size: 12px;
  color: #854d0e;
}
.defaults-box ul {
  margin: 0;
  padding-left: 16px;
}
.inp-preview {
  max-height: 160px;
  overflow: auto;
  margin: 0;
  padding: 10px;
  border-radius: 6px;
  background: #0f172a;
  color: #e2e8f0;
  font-size: 11px;
  line-height: 1.45;
}
.commit-form {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 12px;
  background: var(--bg-surface);
  border: 1px solid var(--border);
  border-radius: 8px;
}
.field {
  display: flex;
  flex-direction: column;
  gap: 4px;
}
.field label {
  font-size: 11px;
  color: var(--text-secondary);
}
.input {
  padding: 6px 8px;
  border: 1px solid var(--border);
  border-radius: 5px;
  background: var(--bg-app);
  color: var(--text-primary);
  font-size: 12px;
}
.checkbox-row {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 12px;
}
.commit-btn {
  align-self: flex-start;
  background: #145388;
  color: #ffffff;
  border: none;
  padding: 8px 16px;
  border-radius: 6px;
  font-weight: 600;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  gap: 6px;
}
.commit-btn:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}
.empty-box {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 8px;
  padding: 28px;
  border: 1px dashed var(--border);
  border-radius: 8px;
  font-size: 12px;
  color: var(--text-secondary);
}
</style>
