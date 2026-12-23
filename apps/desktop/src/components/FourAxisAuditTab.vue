<script setup lang="ts">
import { computed } from "vue";
import { ShieldCheck, AlertTriangle, HelpCircle, CheckCircle2, XCircle, Eye } from "lucide-vue-next";
import { activeEvaluation, activeTreeNode, workbenchState } from "../stores/workbench";
import {
  axisStatusMeta,
  formatRuleObserved,
  formatRuleThreshold,
  formatSecondsHms,
  ruleStatusLabel,
  type RuleSeverity,
} from "../types/hydro";

const ev = activeEvaluation;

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
      return "强制性";
    case "Recommended":
      return "推荐性";
    case "Advisory":
      return "参考策略";
  }
}

function extremeSourceLabel(src: string | null): string {
  if (src === "InternalStepPeak") return "内部时间步峰值";
  if (src === "ReportStepExtreme") return "报告步极值";
  return "";
}
</script>

<template>
  <div class="audit-wrap">
    <template v-if="ev">
      <div class="meta-bar">
        <span>规则集：<b class="mono">{{ ev.ruleset_id }}</b> v{{ ev.ruleset_version }}</span>
        <span v-if="activeTreeNode?.latest_run?.run_id" class="mono run-id">
          {{ activeTreeNode.latest_run.run_id }}
        </span>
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

.meta-bar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 11.5px;
  color: var(--ink-secondary);
}

.run-id {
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
