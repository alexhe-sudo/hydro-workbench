<script setup lang="ts">
import { computed } from "vue";
import { units, type Entry } from "../stores/evidence";

const props = defineProps<{ entry: Entry }>();
const labels: Record<string, string> = {
  conclusion: "可研结论", design_return_period: "设计重现期", design_standard: "设计标准", reference_clause: "引用条款",
  comment_no: "意见编号", target: "审图对象", requirement: "审图要求", response: "回复", closed: "已闭合",
  formula_id: "公式编号", region_label: "适用地区", min_return_period_years: "最短重现期（年）",
  max_return_period_years: "最长重现期（年）", min_duration_minutes: "最短历时（分钟）",
  max_duration_minutes: "最长历时（分钟）", effective_from: "生效日", effective_until: "有效期至",
  coefficient_unit: "强度单位", time_unit: "历时单位", source_note: "来源说明", pump_id: "水泵编号",
  rated_speed_rpm: "额定转速（rpm）", table_name: "清单名称",
};
const symbols: Record<string, string> = { minute: "分钟", second: "秒", hour: "小时",
  millimeter_per_hour: "mm/h", millimeter_per_minute: "mm/min", liter_per_second_per_hectare: "L/(s·ha)" };
function display(value: unknown): string {
  if (typeof value === "boolean") return value ? "是" : "否";
  if (value && typeof value === "object" && "raw_text" in value && "si_unit" in value && "si_value" in value) {
    const unit = units[value.si_unit as keyof typeof units]?.[0] ?? value.si_unit;
    return value.raw_text + " → " + value.si_value + " " + unit;
  }
  return String(value);
}
const rows = computed(() => {
  const { source, base_date, confidence, locator: l, raw_value, payload } = props.entry.item;
  const position = [l.page && "第 " + l.page + " 页", l.table, l.row && "第 " + l.row + " 行", l.item].filter(Boolean).join(" · ");
  const result = [
    ["来源文件", source.file_name], ["页表定位", position || "未提供"], ["资料基准日", base_date],
    ["录入置信度", String(confidence)], ["文件 BLAKE3", source.content_blake3], ["摘录原文", raw_value],
  ];
  for (const [k, v] of Object.entries(payload)) {
    if (k === "kind" || v == null) continue;
    if (k === "scope" || k === "params") {
      for (const [key, val] of Object.entries(v)) if (val != null) result.push([labels[key] ?? key, display(val)]);
    } else if (k === "points" && Array.isArray(v)) {
      v.forEach(({ flow, head }, index) => result.push(["测点 " + (index + 1), display(flow) + "  /  " + display(head)]));
    } else if (k === "rows" && Array.isArray(v)) {
      v.forEach(r => result.push([r.item_code, r.description + " · " + r.quantity + " " + r.quantity_unit + " × " + display(r.unit_price)]));
    } else {
      result.push([labels[k] ?? k, k.endsWith("_unit") ? symbols[String(v)] ?? display(v) : display(v)]);
    }
  }
  return result;
});
</script>

<template>
  <dl>
    <div v-for="([label, value], i) in rows" :key="i">
      <dt>{{ label }}</dt><dd :class="{ mono: label === '文件 BLAKE3' }">{{ value }}</dd>
    </div>
  </dl>
</template>

<style scoped>
dl { margin: 10px 0; border-top: 1px solid var(--border); }
dl div { display: grid; grid-template-columns: 124px 1fr; border-bottom: 1px solid #edf1f5; }
dt, dd { padding: 7px 8px; overflow-wrap: anywhere; min-width: 0; }
dt { color: var(--ink-secondary); background: var(--bg-subtle); }
dd { margin: 0; white-space: pre-wrap; }
.mono { font-size: 11.5px; }
</style>
