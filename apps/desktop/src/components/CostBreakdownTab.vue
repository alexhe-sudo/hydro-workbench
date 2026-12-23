<script setup lang="ts">
import { computed } from "vue";
import { Coins } from "lucide-vue-next";
import { workbenchState } from "../stores/workbench";
import { formatCny, formatNumber } from "../types/hydro";

const cost = computed(() => workbenchState.activeCost);
const completenessBadge = computed(() => {
  switch (cost.value?.completeness) {
    case "Complete":
      return { label: "计价完整", cls: "badge-ok" };
    case "Partial":
      return { label: "部分缺价", cls: "badge-warn" };
    case "MissingPrices":
      return { label: "全部缺价", cls: "badge-err" };
    default:
      return { label: "—", cls: "badge-muted" };
  }
});
</script>

<template>
  <div class="cost-wrap">
    <template v-if="cost">
      <div class="notice-box">
        <b>价目声明：</b>
        {{ workbenchState.bootstrap?.price_book_source ?? "示例参考价，非国家定额；仅用于工程量比选估算" }}
      </div>

      <div class="cost-kpi-card">
        <div class="kpi-top">
          <span class="kpi-label">估算管网工程造价（已计价合计）</span>
          <span class="badge" :class="completenessBadge.cls">{{ completenessBadge.label }}</span>
        </div>
        <div class="kpi-total num">
          ¥{{ formatCny(cost.total_cost_cny) }}
          <span class="kpi-wan">（{{ formatNumber(cost.total_cost_cny / 10000, 2) }} 万元）</span>
        </div>
        <div class="kpi-lengths num">
          <span>总长 {{ formatNumber(cost.total_length_m, 1) }} m</span>
          <span>已计价 {{ formatNumber(cost.priced_length_m, 1) }} m</span>
          <span v-if="cost.unpriced_length_m > 0" class="warn-txt">
            缺价 {{ formatNumber(cost.unpriced_length_m, 1) }} m
          </span>
        </div>
      </div>

      <div class="section-label">分管材规格工程量清单</div>
      <div class="table-box">
        <table class="data-table num">
          <thead>
            <tr>
              <th>规格 ID</th>
              <th>根数</th>
              <th>长度 (m)</th>
              <th>综合单价</th>
              <th>小计 (元)</th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="row in cost.by_spec" :key="row.spec_id">
              <td class="mono">{{ row.spec_id }}</td>
              <td>{{ row.pipe_count }}</td>
              <td>{{ formatNumber(row.total_length_m, 1) }}</td>
              <td>{{ row.unit_price_cny_per_m !== null ? formatCny(row.unit_price_cny_per_m) : "缺价" }}</td>
              <td>{{ row.subtotal_cny !== null ? formatCny(row.subtotal_cny) : "—" }}</td>
            </tr>
            <tr v-if="cost.by_spec.length === 0">
              <td colspan="5" class="empty-td">当前模型无匹配的圆形管道规格</td>
            </tr>
          </tbody>
        </table>
      </div>

      <div v-if="cost.unpriced_elements.length > 0" class="unpriced-box">
        <div class="up-title">未计价构件（{{ cost.unpriced_elements.length }} 项，未静默归零）</div>
        <div class="up-list mono">{{ cost.unpriced_elements.join("、") }}</div>
      </div>
    </template>

    <div v-else class="empty-cost">
      <Coins :size="26" class="empty-ico" />
      <p>选中工况后自动展示基于标准管材目录的基础造价与工程量估算。</p>
    </div>
  </div>
</template>

<style scoped>
.cost-wrap {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.cost-kpi-card {
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  padding: 10px 11px;
  background: var(--bg-surface);
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.kpi-top {
  display: flex;
  align-items: center;
  justify-content: space-between;
}

.kpi-label {
  font-size: 11.5px;
  color: var(--ink-secondary);
  font-weight: 600;
}

.kpi-total {
  font-size: 19px;
  font-weight: 800;
  color: var(--brand);
}

.kpi-wan {
  font-size: 12px;
  font-weight: 500;
  color: var(--ink-secondary);
}

.kpi-lengths {
  display: flex;
  gap: 10px;
  font-size: 11.5px;
  color: var(--ink-secondary);
}

.warn-txt {
  color: var(--warn);
  font-weight: 700;
}

.section-label {
  font-size: 12px;
  font-weight: 700;
}

.table-box {
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  overflow: auto;
  max-height: 290px;
  background: var(--bg-surface);
}

.empty-td {
  text-align: center;
  color: var(--ink-muted);
  padding: 14px;
}

.unpriced-box {
  border: 1px solid var(--warn-border);
  background: var(--warn-bg);
  border-radius: var(--radius-sm);
  padding: 8px 9px;
}

.up-title {
  font-size: 11.5px;
  font-weight: 700;
  color: #8a5009;
  margin-bottom: 4px;
}

.up-list {
  font-size: 11px;
  color: #7c4907;
  word-break: break-all;
}

.empty-cost {
  padding: 28px 14px;
  text-align: center;
  color: var(--ink-muted);
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 8px;
}

.empty-ico {
  color: #93abc4;
}
</style>
