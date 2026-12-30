<script setup lang="ts">
import { computed } from "vue";
import {
  ShieldCheck,
  AlertTriangle,
  HelpCircle,
  CheckCircle2,
  XCircle,
  Eye,
  BookOpen,
  Database,
} from "lucide-vue-next";
import {
  activeEvaluation,
  activeTreeNode,
  workbenchState,
  loadRuleEvidence,
  installSampleStandardsPack,
} from "../stores/workbench";
import {
  axisStatusMeta,
  evidenceStatusMeta,
  formatRuleObserved,
  formatRuleThreshold,
  formatSecondsHms,
  ruleStatusLabel,
  type RuleOutcome,
  type RuleSeverity,
} from "../types/hydro";

import { rawOutputSummary } from "../types/rawOutput";

const ev = activeEvaluation;
const latest = computed(() => activeTreeNode.value?.latest_run);
const raw = computed(() => {
  const run = latest.value;
  if (run?.status !== "success") return null;
  return rawOutputSummary({
    ...activeTreeNode.value?.latest_raw_output,
    raw_output_pruned_at: run.raw_output_pruned_at,
  });
});

const axes = computed(() => {
  if (!ev.value) return [];
  return [
    {
      key: "execution",
      title: "1. 执行状态",
      raw: ev.value.execution.status,
      meta: axisStatusMeta(ev.value.execution.status),
      reasons: ev.value.execution.reasons,
    },
    {
      key: "numerical",
      title: "2. 数值健康",
      raw: ev.value.numerical.status,
      meta: axisStatusMeta(ev.value.numerical.status),
      reasons: ev.value.numerical.reasons,
    },
    {
      key: "compliance",
      title: "3. 工程合规",
      raw: ev.value.compliance.status,
      meta: axisStatusMeta(ev.value.compliance.status),
      reasons: ev.value.compliance.reasons,
    },
    {
      key: "data",
      title: "4. 数据充分性",
      raw: ev.value.data.status,
      meta: axisStatusMeta(ev.value.data.status),
      reasons: ev.value.data.reasons,
    },
  ];
});

function severityLabel(s: RuleSeverity): string {
  switch (s) {
    case "Mandatory":
      return "软件必审";
    case "Recommended":
      return "软件推荐";
    case "Advisory":
      return "参考策略";
  }
}

function normativeBadge(rule: RuleOutcome): { label: string; tone: "ok" | "warn" | "err" | "muted" } {
  const b = rule.basis;
  if (!b) return { label: "历史快照", tone: "muted" };
  if (b.normative_mandatory === true) return { label: "国标强条", tone: "err" };
  if (b.status === "VerifiedStandard") return { label: "国标一般条文", tone: "ok" };
  if (b.status === "ProjectReference") return { label: "项目参考", tone: "warn" };
  if (b.status === "EngineeringPolicy") return { label: "工程策略", tone: "muted" };
  return { label: "依据待核", tone: "warn" };
}

function extremeSourceLabel(src: string | null): string {
  if (src === "InternalStepPeak") return "内部时间步峰值";
  if (src === "ReportStepExtreme") return "报告步极值";
  return "";
}
</script>

<template>
  <div class="audit-wrap">
    <section v-if="latest" class="run-summary" aria-label="最近运行的求解原件">
      <div class="meta-bar">
        <b>最近运行</b>
        <span class="mono run-id">{{ latest.run_id }}</span>
      </div>
      <div v-if="raw" class="meta-bar">
        <span title="求解器原始输出与报告（OUT、RPT）">求解原件 · 生成时{{ raw.generation }}</span>
        <span class="badge" :class="`badge-${raw.tone}`">当前{{ raw.current }}</span>
      </div>
      <span v-else>最近运行尚无成功结果。下方如有评价，来自此前运行。</span>
    </section>
    <template v-if="ev">
      <div class="meta-bar">
        <span>规则集：<b class="mono">{{ ev.ruleset_id }}</b> v{{ ev.ruleset_version }}</span>
      </div>

      <div class="axis-grid">
        <div v-for="axis in axes" :key="axis.key" class="axis-card" :class="`border-${axis.meta.tone}`">
          <div class="axis-head">
            <span class="axis-title">{{ axis.title }}</span>
            <span class="badge" :class="`badge-${axis.meta.tone}`">
              <CheckCircle2 v-if="axis.meta.tone === 'ok'" :size="11" />
              <XCircle v-else-if="axis.meta.tone === 'err'" :size="11" />
              <HelpCircle v-else :size="11" />
              {{ axis.meta.label }}
            </span>
          </div>
          <ul v-if="axis.reasons.length > 0" class="axis-reasons">
            <li v-for="(r, idx) in axis.reasons" :key="idx">{{ r }}</li>
          </ul>
          <p v-else class="axis-ok-note">无异常提示</p>
        </div>
      </div>

      <div class="notice-box info">
        <b>数值策略说明：</b>{{ ev.numerical_policy.policy_note }}
      </div>

      <div class="section-heading">
        <span>国标规范条文逐项核查（{{ ev.rule_outcomes.length }} 项）</span>
      </div>

      <div class="rules-list">
        <div v-for="rule in ev.rule_outcomes" :key="rule.rule_id" class="rule-card">
          <div class="rule-top">
            <div class="rule-name-wrap">
              <span class="rule-name">{{ rule.name }}</span>
              <span class="rule-clause mono">{{ rule.standard }} §{{ rule.clause }}</span>
            </div>
            <div class="rule-badges">
              <span class="badge" :class="`badge-${normativeBadge(rule).tone}`">
                {{ normativeBadge(rule).label }}
              </span>
              <span class="badge badge-muted">{{ severityLabel(rule.severity) }}</span>
              <span v-if="rule.requires_human_review" class="badge badge-warn" title="此条文需注册工程师结合具体工程条件人工复核">
                <Eye :size="10" />
                人工复核
              </span>
              <span class="badge" :class="`badge-${ruleStatusLabel(rule.status).tone}`">
                {{ ruleStatusLabel(rule.status).label }}
              </span>
            </div>
          </div>

          <div class="rule-metrics num">
            <div>
              <span class="rm-k">观测值：</span>
              <span class="rm-v">{{ formatRuleObserved(rule) }}</span>
            </div>
            <div>
              <span class="rm-k">阈值：</span>
              <span class="rm-v">{{ formatRuleThreshold(rule) }}</span>
            </div>
            <div v-if="rule.element_id">
              <span class="rm-k">控制对象：</span>
              <span class="rm-v mono">{{ rule.element_id }}</span>
            </div>
            <div v-if="rule.time_seconds !== null">
              <span class="rm-k">时刻：</span>
              <span class="rm-v mono">{{ formatSecondsHms(rule.time_seconds) }}</span>
            </div>
            <div v-if="rule.source">
              <span class="rm-k">极值来源：</span>
              <span class="rm-v">{{ extremeSourceLabel(rule.source) }}</span>
            </div>
          </div>

          <p class="rule-reason">{{ rule.reason }}</p>

          <div class="rule-foot-bar">
            <span v-if="rule.basis?.applicable_conditions" class="rule-cond">
              适用条件：{{ rule.basis.applicable_conditions }}
            </span>
            <button
              v-if="activeTreeNode?.latest_run?.run_id"
              class="btn btn-sm btn-ghost ev-btn"
              :disabled="workbenchState.busy.loadingEvidence"
              @click="loadRuleEvidence(rule.rule_id)"
            >
              <BookOpen :size="11" />
              查规范依据
            </button>
          </div>

          <div
            v-if="workbenchState.activeRuleEvidence?.rule_id === rule.rule_id"
            class="evidence-drawer"
          >
            <div class="ev-head">
              <span
                class="badge"
                :class="`badge-${evidenceStatusMeta(workbenchState.activeRuleEvidence.status).tone}`"
              >
                {{ evidenceStatusMeta(workbenchState.activeRuleEvidence.status).label }}
              </span>
              <button
                class="btn btn-sm btn-ghost"
                @click="workbenchState.activeRuleEvidence = null"
              >
                收起
              </button>
            </div>
            <p v-if="workbenchState.activeRuleEvidence.message" class="ev-msg">
              {{ workbenchState.activeRuleEvidence.message }}
            </p>
            <p v-if="workbenchState.activeRuleEvidence.version_diff_warning" class="ev-warn">
              版本差异提示：{{ workbenchState.activeRuleEvidence.version_diff_warning }}
            </p>
            <div v-if="workbenchState.activeRuleEvidence.frozen_basis?.authority_source" class="ev-meta">
              冻结来源：{{ workbenchState.activeRuleEvidence.frozen_basis.authority_source }}
            </div>
            <div
              v-for="clause in workbenchState.activeRuleEvidence.matched_clauses"
              :key="clause.clause_uid"
              class="ev-clause"
            >
              <div class="mono ev-clause-code">
                {{ clause.standard_code }}-{{ clause.edition }} §{{ clause.clause_no }} · {{ clause.title }}
              </div>
              <div class="ev-clause-txt">{{ clause.summary }}</div>
              <div v-if="clause.table_note" class="ev-clause-note">表注：{{ clause.table_note }}</div>
            </div>
            <button
              v-if="workbenchState.activeRuleEvidence.status === 'PackNotInstalled'"
              class="btn btn-sm"
              @click="installSampleStandardsPack"
            >
              <Database :size="11" />
              一键安装离线样本规范包
            </button>
          </div>
        </div>
      </div>
    </template>

    <div v-else class="empty-audit">
      <ShieldCheck v-if="workbenchState.activeScenarioId" :size="28" class="empty-ico" />
      <AlertTriangle v-else :size="28" class="empty-ico" />
      <h4>当前工况尚未生成四轴审计结果</h4>
      <p>
        点击顶部 <b>「运行求解」</b> 启动独立 Worker 求解器，系统将自动产出互不混同的四轴评价（执行 / 数值 / 合规 / 数据）与国标条文核查表。
      </p>
    </div>
  </div>
</template>

<style scoped>
.audit-wrap {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.rule-foot-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
  margin-top: 4px;
}

.rule-cond {
  font-size: 10.5px;
  color: var(--ink-muted);
  flex: 1;
}

.ev-btn {
  flex-shrink: 0;
  color: var(--brand);
}

.evidence-drawer {
  margin-top: 6px;
  padding: 7px 8px;
  border-radius: 4px;
  border: 1px solid #cbd5e1;
  background: #f8fafc;
  display: flex;
  flex-direction: column;
  gap: 5px;
  font-size: 11px;
}

.ev-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
}

.ev-msg,
.ev-meta {
  margin: 0;
  color: var(--ink-secondary);
}

.ev-warn {
  margin: 0;
  padding: 4px 6px;
  border-radius: 4px;
  background: var(--warn-bg);
  color: #7c4907;
}

.ev-clause {
  padding: 5px 6px;
  border-left: 2px solid var(--brand);
  background: #ffffff;
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.ev-clause-code {
  font-weight: 600;
  color: var(--ink-primary);
}

.ev-clause-txt {
  color: var(--ink-secondary);
}

.ev-clause-note {
  color: #0f766e;
  font-size: 10.5px;
}

.run-summary {
  display: grid;
  gap: 6px;
  padding: 8px;
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  font-size: 11.5px;
  color: var(--ink-secondary);
}

.meta-bar {
  flex-wrap: wrap;
  gap: 4px 8px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 11.5px;
  color: var(--ink-secondary);
}

.run-id {
  overflow-wrap: anywhere;
  font-size: 10.5px;
  color: var(--ink-muted);
}

.axis-grid {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 7px;
}

.axis-card {
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  padding: 7px 8px;
  background: var(--bg-surface);
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.axis-card.border-ok {
  border-left: 3px solid var(--ok);
}

.axis-card.border-warn {
  border-left: 3px solid var(--warn);
}

.axis-card.border-err {
  border-left: 3px solid var(--err);
}

.axis-card.border-muted {
  border-left: 3px solid var(--ink-muted);
}

.axis-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 4px;
}

.axis-title {
  font-size: 11.5px;
  font-weight: 700;
  color: var(--ink-primary);
}

.axis-reasons {
  margin: 0;
  padding-left: 14px;
  font-size: 11px;
  color: var(--ink-secondary);
  line-height: 1.4;
}

.axis-ok-note {
  margin: 0;
  font-size: 11px;
  color: var(--ink-muted);
}

.section-heading {
  font-size: 12px;
  font-weight: 700;
  color: var(--ink-primary);
  padding-top: 2px;
}

.rules-list {
  display: flex;
  flex-direction: column;
  gap: 7px;
}

.rule-card {
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  padding: 8px 9px;
  background: #fbfcfe;
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.rule-top {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 6px;
}

.rule-name-wrap {
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.rule-name {
  font-size: 12px;
  font-weight: 700;
  color: var(--ink-primary);
}

.rule-clause {
  font-size: 10.5px;
  color: var(--brand);
}

.rule-badges {
  display: flex;
  align-items: center;
  gap: 4px;
  flex-shrink: 0;
}

.rule-metrics {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 3px 8px;
  font-size: 11.5px;
  background: var(--bg-surface);
  padding: 5px 7px;
  border-radius: 4px;
  border: 1px solid #ebf0f5;
}

.rm-k {
  color: var(--ink-muted);
}

.rm-v {
  font-weight: 600;
  color: var(--ink-primary);
}

.rule-reason {
  margin: 0;
  font-size: 11.5px;
  color: var(--ink-secondary);
  line-height: 1.45;
}

.empty-audit {
  padding: 28px 14px;
  text-align: center;
  color: var(--ink-secondary);
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 8px;
}

.empty-ico {
  color: #93abc4;
}

.empty-audit h4 {
  margin: 0;
  font-size: 13.5px;
  color: var(--ink-primary);
}

.empty-audit p {
  margin: 0;
  font-size: 12px;
  line-height: 1.5;
}
</style>
