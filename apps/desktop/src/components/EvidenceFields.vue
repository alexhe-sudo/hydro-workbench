<script setup lang="ts">
import { ref } from "vue";
import { kinds, type Kind } from "../stores/evidence";

defineProps<{ today: string }>();
const kind = ref<Kind>("feasibility_study");
</script>

<template>
  <h3>原件与定位</h3>
  <div class="fields">
    <label class="wide">来源文件 · 仅计算指纹，不保留原件
      <input type="file" name="source" required />
      <small>最多 768 KiB。请留存原件，按下方字段摘录内容。</small>
    </label>
    <label>资料编号<input name="id" required pattern="\S+" placeholder="项目内唯一，例如 KY-01" /></label>
    <label>资料基准日<input name="date" type="date" :max="today" required /></label>
    <label>页码<input name="page" type="number" min="1" placeholder="从 1 开始" /></label>
    <label>表号<input name="table" placeholder="例如 表 4-2" /></label>
    <label>行号<input name="row" type="number" min="1" /></label>
    <label>条目位置<input name="item" placeholder="章节、列名或图号" /></label>
    <label class="wide">原文或原值（含原单位）<textarea name="raw" rows="2" required /></label>
    <label>录入置信度（0 至 1）<input name="confidence" type="number" min="0" max="1" step="any" required placeholder="按原件清晰度填写" /></label>
    <label>资料类型<select v-model="kind" name="kind"><option v-for="(label, k) in kinds" :key="k" :value="k">{{ label }}</option></select></label>
  </div>
  <h3>{{ kinds[kind] }}</h3>
  <div :key="kind" class="fields">
    <template v-if="kind === 'feasibility_study'">
      <label class="wide">结论<textarea name="conclusion" rows="2" required /></label>
      <label>设计标准<input name="standard" /></label>
      <label>引用条款<input name="clause" /></label>
      <label>设计重现期（年）<input name="period" type="number" min="0" max="1000" step="any" /></label>
    </template>
    <template v-else-if="kind === 'drawing_review_comment'">
      <label>意见编号<input name="comment" required /></label>
      <label>审图对象<input name="target" required /></label>
      <label class="wide">审图要求<textarea name="requirement" required /></label>
      <label class="wide">回复<textarea name="response" /></label>
      <label class="check"><input type="checkbox" name="closed" /> 已闭合</label>
    </template>
    <template v-else-if="kind === 'pump_curve'">
      <label>水泵编号<input name="pump" required /></label>
      <label>额定转速（rpm）<input name="speed" type="number" step="any" min="0" /></label>
      <label>流量单位<select name="flow"><option value="liter_per_second">L/s</option><option value="cubic_meter_per_hour">m³/h</option><option value="cubic_meter_per_second">m³/s</option></select></label>
      <label>扬程单位<select name="head"><option value="meter">m</option><option value="centimeter">cm</option><option value="millimeter">mm</option></select></label>
      <label class="wide">两列数据 · 流量递增、扬程递减
        <textarea name="points" rows="4" required placeholder="0, 45&#10;10, 42&#10;20, 36" />
        <small>每行一个点，共 2 至 50 点。可从表格粘贴，或用逗号分列。</small>
      </label>
    </template>
    <template v-else-if="kind === 'cost_table'">
      <label>清单名称<input name="name" required /></label>
      <label>单价币种单位<select name="price"><option value="cny">元</option><option value="cny_ten_thousand">万元</option></select></label>
      <label class="wide">依次填写编码、描述、工程量、单位、单价
        <textarea name="rows" rows="4" required placeholder="A01, 管道铺设, 125, m, 80" />
        <small>每行一个条目。可从表格粘贴，或用逗号分列。不要包含表头。</small>
      </label>
    </template>
    <template v-else>
      <label>公式编号<input name="formula" required /></label>
      <label>适用地区<input name="region" required /></label>
      <div class="wide">i = a × (1 + c × lg T) / (t + b)ⁿ</div>
      <label v-for="key in ['a','b','c','n']" :key="key">系数 {{ key }}<input :name="key" type="number" step="any" required /></label>
      <label>强度单位<select name="intensity"><option value="millimeter_per_hour">mm/h</option><option value="millimeter_per_minute">mm/min</option><option value="liter_per_second_per_hectare">L/(s·ha)</option></select></label>
      <label>t 与 b 的单位<select name="time"><option value="minute">分钟</option><option value="second">秒</option><option value="hour">小时</option></select></label>
      <label>最短重现期（年）<input type="number" name="minT" step="any" required /></label>
      <label>最长重现期（年）<input type="number" name="maxT" step="any" required /></label>
      <label>最短历时（分钟）<input type="number" name="minD" step="any" required /></label>
      <label>最长历时（分钟）<input type="number" name="maxD" step="any" required /></label>
      <label>生效日<input type="date" name="from" required /></label>
      <label>有效期至<input type="date" name="until" /></label>
      <label class="wide">出处及适用说明<textarea name="source_note" required /></label>
    </template>
  </div>
</template>
