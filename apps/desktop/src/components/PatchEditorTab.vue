<script setup lang="ts">
import { ref, computed, watch } from "vue";
import { Wrench, Eye, GitBranchPlus, Loader2, CheckCircle2, AlertTriangle } from "lucide-vue-next";
import {
  workbenchState,
  activeTreeNode,
  activeGeometryIndex,
  lookupNodeDetails,
  lookupLinkDetails,
  previewPatchPlan,
  commitPatchBranch,
  pushToast,
} from "../stores/workbench";
import type {
  ElementSelector,
  PatchAttribute,
  PatchPlan,
  ScenarioType,
} from "../types/hydro";
import { formatCny, formatNumber } from "../types/hydro";

type ActionKind = "upgrade_diameter" | "set_diameter" | "set_demand" | "set_roughness" | "toggle_link";

const isSwmm = computed(
  () => (workbenchState.networkMeta?.engine ?? workbenchState.networkView?.engine) === "swmm"
);

const scopeMode = ref<"selected" | "all_pipes" | "diameter_range">("selected");
const minDiaMm = ref(0);
const maxDiaMm = ref(300);

const actionKind = ref<ActionKind>("upgrade_diameter");
const series = ref("K9");
const stepDelta = ref(1);
const useInnerDiameter = ref(false);
const updateRoughness = ref(true);

const valueMode = ref<"Absolute" | "Multiplier">("Absolute");
const numericValue = ref(150);
const toggleState = ref<"Open" | "Closed">("Closed");

const branchName = ref("");
const branchType = ref<ScenarioType>("Normal");
const branchNotes = ref("");
const autoRunAfterBranch = ref(true);

const availableSeries = computed(() => {
  const list = workbenchState.bootstrap?.pipe_series ?? [];
  const engine = workbenchState.networkMeta?.engine ?? workbenchState.networkView?.engine;
  if (!engine) return list;
  return list.filter((s) => s.discipline === engine);
});

watch(
  () => workbenchState.networkMeta?.engine ?? workbenchState.networkView?.engine,
  (engine) => {
    if (engine === "swmm") {
      series.value = "RC-II";
      branchType.value = "DrainageCheck";
      if (actionKind.value === "set_demand" || actionKind.value === "toggle_link") {
        actionKind.value = "upgrade_diameter";
      }
    } else if (engine === "epanet") {
      series.value = "K9";
      branchType.value = "Normal";
    }
  },
  { immediate: true }
);

const selectedLinks = computed(() => {
  const idxMap = activeGeometryIndex.value?.linkIdToIndex;
  if (idxMap) {
    return workbenchState.selectedLinkIds
      .map((id) => {
        const idx = idxMap.get(id);
        return idx !== undefined ? lookupLinkDetails(idx) : null;
      })
      .filter((x): x is NonNullable<typeof x> => x !== null);
  }
  const view = workbenchState.networkView;
  if (!view) return [];
  const set = new Set(workbenchState.selectedLinkIds);
  return view.links.filter((l) => set.has(l.id));
});

const selectedNodes = computed(() => {
  const idxMap = activeGeometryIndex.value?.nodeIdToIndex;
  if (idxMap) {
    return workbenchState.selectedNodeIds
      .map((id) => {
        const idx = idxMap.get(id);
        return idx !== undefined ? lookupNodeDetails(idx) : null;
      })
      .filter((x): x is NonNullable<typeof x> => x !== null);
  }
  const view = workbenchState.networkView;
  if (!view) return [];
  const set = new Set(workbenchState.selectedNodeIds);
  return view.nodes.filter((n) => set.has(n.id));
});

// 当用户在地图选中了节点（无管段）且是 EPANET 时，自动切换到需水量调整
watch(
  () => [workbenchState.selectedNodeIds.length, workbenchState.selectedLinkIds.length] as const,
  ([nLen, lLen]) => {
    if (nLen > 0 && lLen === 0 && !isSwmm.value) {
      actionKind.value = "set_demand";
      scopeMode.value = "selected";
      valueMode.value = "Multiplier";
      numericValue.value = 1.2;
    } else if (lLen > 0 && actionKind.value === "set_demand") {
      actionKind.value = "upgrade_diameter";
      scopeMode.value = "selected";
    }
  }
);

const hasHardBlock = computed(() =>
  Boolean(
    workbenchState.activePatchPreview?.preview.diagnostics.some(
      (d) => d.severity === "HardBlock"
    )
  )
);

// 表单任一输入变动时，立即失效旧冻结预览，防止用户误提交与当前表单不一致的旧 Patch
watch(
  [
    actionKind,
    scopeMode,
    minDiaMm,
    maxDiaMm,
    series,
    stepDelta,
    useInnerDiameter,
    updateRoughness,
    valueMode,
    numericValue,
    toggleState,
  ],
  () => {
    if (workbenchState.activePatchPreview) {
      workbenchState.activePatchPreview = null;
      workbenchState.activePatchPlan = null;
    }
  }
);

function buildSelector(): ElementSelector | null {
  if (actionKind.value === "set_demand") {
    if (workbenchState.selectedNodeIds.length === 0) {
      pushToast("warn", "请在地图单击或框选至少一个给水节点（Junction）后再修改需水量");
      return null;
    }
    return { ByIds: [...workbenchState.selectedNodeIds] };
  }

  if (scopeMode.value === "all_pipes") {
    return "AllPipesOrConduits";
  }
  if (scopeMode.value === "diameter_range") {
    const min = Number(minDiaMm.value);
    const max = Number(maxDiaMm.value);
    if (!Number.isFinite(min) || !Number.isFinite(max) || min < 0 || max < min) {
      pushToast("warn", "管径区间无效：请确保最小管径与最大管径为有限非负数且最小 ≤ 最大");
      return null;
    }
    return {
      ByDiameterRangeMm: { min, max },
    };
  }
  if (workbenchState.selectedLinkIds.length === 0) {
    pushToast("warn", "请在地图单击或框选至少一根管段，或将作用范围切换为「全部管段」");
    return null;
  }
  return { ByIds: [...workbenchState.selectedLinkIds] };
}

async function onGeneratePreview(): Promise<void> {
  const selector = buildSelector();
  if (!selector) return;

  let plan: PatchPlan;
  if (actionKind.value === "upgrade_diameter") {
    const step = Number(stepDelta.value);
    if (!Number.isInteger(step) || step === 0) {
      pushToast("warn", "升/降档步数必须为非零整数（如 +1 或 -1）");
      return;
    }
    if (!series.value) {
      pushToast("warn", "请先选择标准管材系列");
      return;
    }
    plan = {
      operations: [
        {
          UpgradeDiameter: {
            selector,
            series: series.value,
            step,
            use_inner_diameter: useInnerDiameter.value,
            update_roughness: updateRoughness.value,
          },
        },
      ],
    };
  } else if (actionKind.value === "toggle_link") {
    plan = {
      operations: [
        {
          ToggleElement: {
            selector,
            state: toggleState.value,
          },
        },
      ],
    };
  } else {
    const numVal = Number(numericValue.value);
    if (!Number.isFinite(numVal) || (valueMode.value === "Multiplier" && numVal <= 0)) {
      pushToast("warn", "请输入有效的有限目标数值（倍率模式必须大于 0）");
      return;
    }
    const attrMap: Record<Exclude<ActionKind, "upgrade_diameter" | "toggle_link">, PatchAttribute> = {
      set_diameter: "Diameter",
      set_demand: "Demand",
      set_roughness: isSwmm.value ? "ManningN" : "Roughness",
    };
    const valChange =
      valueMode.value === "Absolute"
        ? { Absolute: numVal }
        : { Multiplier: numVal };
    plan = {
      operations: [
        {
          SetAttribute: {
            selector,
            attribute: attrMap[actionKind.value],
            value: valChange,
          },
        },
      ],
    };
  }

  const res = await previewPatchPlan(plan);
  if (res && !branchName.value.trim()) {
    const base = activeTreeNode.value?.scenario.name ?? "方案";
    if (actionKind.value === "upgrade_diameter") {
      branchName.value = `${base}-${series.value}${stepDelta.value >= 0 ? "+" : ""}${stepDelta.value}档`;
    } else if (actionKind.value === "set_diameter") {
      branchName.value = `${base}-改管径${numericValue.value}`;
    } else if (actionKind.value === "set_demand") {
      branchName.value =
        valueMode.value === "Absolute"
          ? `${base}-调需水=${numericValue.value}`
          : `${base}-调需水×${numericValue.value}`;
    } else if (actionKind.value === "toggle_link") {
      branchName.value = `${base}-${toggleState.value === "Closed" ? "关管事故" : "开管"}`;
    } else {
      branchName.value = `${base}-调参分支`;
    }
  }
}

async function onCommitBranch(): Promise<void> {
  if (!branchName.value.trim()) {
    pushToast("warn", "请填写新分叉工况名称");
    return;
  }
  const ok = await commitPatchBranch({
    name: branchName.value.trim(),
    scenarioType: branchType.value,
    notes: branchNotes.value.trim(),
    autoRun: autoRunAfterBranch.value,
  });
  if (ok) {
    branchName.value = "";
    branchNotes.value = "";
  }
}
</script>

<template>
  <div class="patch-wrap">
    <!-- Selection inspector summary -->
    <div class="sel-card">
      <div class="sel-head">
        <Wrench :size="13" />
        <span>地图选中构件</span>
        <span class="sel-counts num">
          {{ selectedLinks.length }} 管段 · {{ selectedNodes.length }} 节点
        </span>
      </div>
      <div v-if="selectedLinks.length > 0 || selectedNodes.length > 0" class="sel-chips">
        <span v-for="l in selectedLinks.slice(0, 8)" :key="`l-${l.id}`" class="id-chip link mono">
          {{ l.id }}
          <small v-if="l.diameter_mm">DN{{ Math.round(l.diameter_mm) }}</small>
        </span>
        <span v-if="selectedLinks.length > 8" class="id-chip more">+{{ selectedLinks.length - 8 }} 管段</span>
        <span v-for="n in selectedNodes.slice(0, 8)" :key="`n-${n.id}`" class="id-chip node mono">
          {{ n.id }}
        </span>
        <span v-if="selectedNodes.length > 8" class="id-chip more">+{{ selectedNodes.length - 8 }} 节点</span>
      </div>
      <p v-else class="sel-hint">
        在地图单击选中单个对象，或切换顶部「框选」工具（或按住 Shift 拖拽）批量圈选管段与节点。
      </p>
    </div>

    <!-- Patch DSL Builder -->
    <div class="form-card">
      <div class="form-title">1. 构建结构化 Patch DSL（定点无损修改）</div>

      <div>
        <span class="field-label">调整动作</span>
        <select v-model="actionKind" class="select">
          <option value="upgrade_diameter">按标准管材系列升 / 降管径（UpgradeDiameter）</option>
          <option value="set_diameter">直接设定管径数值 / 倍率（SetAttribute · Diameter）</option>
          <option v-if="!isSwmm" value="set_demand">调整节点基本需水量（SetAttribute · Demand）</option>
          <option value="set_roughness">
            调整{{ isSwmm ? "曼宁系数 n" : "摩阻粗糙系数" }}（SetAttribute）
          </option>
          <option v-if="!isSwmm" value="toggle_link">切换管段/阀门开闭状态（ToggleElement）</option>
        </select>
      </div>

      <div v-if="actionKind !== 'set_demand'">
        <span class="field-label">目标作用范围</span>
        <select v-model="scopeMode" class="select">
          <option value="selected">地图已选中管段（{{ selectedLinks.length }} 根）</option>
          <option value="all_pipes">全网所有管段（AllPipesOrConduits）</option>
          <option value="diameter_range">按管径区间筛选（ByDiameterRangeMm）</option>
        </select>
      </div>

      <div v-if="actionKind !== 'set_demand' && scopeMode === 'diameter_range'" class="grid-2">
        <label>
          <span class="field-label">最小管径 (mm)</span>
          <input v-model.number="minDiaMm" type="number" min="0" class="input num" />
        </label>
        <label>
          <span class="field-label">最大管径 (mm)</span>
          <input v-model.number="maxDiaMm" type="number" min="0" class="input num" />
        </label>
      </div>

      <template v-if="actionKind === 'upgrade_diameter'">
        <div class="grid-2">
          <label>
            <span class="field-label">标准管材系列</span>
            <select v-model="series" class="select">
              <option v-for="s in availableSeries" :key="s.series" :value="s.series">
                {{ s.series }} · {{ s.material }}
              </option>
            </select>
          </label>
          <label>
            <span class="field-label">升 / 降档步数</span>
            <input v-model.number="stepDelta" type="number" step="1" min="-6" max="6" class="input num" />
          </label>
        </div>
        <label class="check-line">
          <input v-model="useInnerDiameter" type="checkbox" />
          <span>写入标准水力内径（不勾选则写入公称 DN）</span>
        </label>
        <label class="check-line">
          <input v-model="updateRoughness" type="checkbox" />
          <span>同步更新该管材系列默认粗糙度 / 曼宁系数</span>
        </label>
      </template>

      <template v-else-if="actionKind === 'toggle_link'">
        <div>
          <span class="field-label">目标状态</span>
          <select v-model="toggleState" class="select">
            <option value="Closed">CLOSED（关闭，如事故断管校核）</option>
            <option value="Open">OPEN（开启）</option>
          </select>
        </div>
      </template>

      <template v-else>
        <div class="grid-2">
          <label>
            <span class="field-label">修改方式</span>
            <select v-model="valueMode" class="select">
              <option value="Absolute">绝对值（原文件单位）</option>
              <option value="Multiplier">统一倍率（×）</option>
            </select>
          </label>
          <label>
            <span class="field-label">
              {{ valueMode === "Absolute" ? "目标数值" : "倍率系数" }}
            </span>
            <input v-model.number="numericValue" type="number" step="any" class="input num" />
          </label>
        </div>
      </template>

      <button
        class="btn btn-primary"
        :disabled="!workbenchState.activeScenarioId || workbenchState.busy.previewingPatch"
        @click="onGeneratePreview"
      >
        <Loader2 v-if="workbenchState.busy.previewingPatch" :size="14" class="spin" />
        <Eye v-else :size="14" />
        生成冻结 Patch 预览与造价预估
      </button>
    </div>

    <!-- Frozen preview & commit -->
    <div v-if="workbenchState.activePatchPreview" class="preview-card">
      <div class="preview-head">
        <span class="ph-title">
          <CheckCircle2 :size="14" class="ok-ico" />
          2. 已冻结预览（H16 防漂移校验）
        </span>
        <span class="badge badge-brand num">
          {{ workbenchState.activePatchPreview.preview.diffs.length }} 处变更
        </span>
      </div>

      <div class="cost-delta-strip num">
        <div>
          <span class="cd-k">原估算造价</span>
          <span class="cd-v">¥{{ formatCny(workbenchState.activePatchPreview.base_cost.total_cost_cny) }}</span>
        </div>
        <div>
          <span class="cd-k">改后造价</span>
          <span class="cd-v">¥{{ formatCny(workbenchState.activePatchPreview.target_cost.total_cost_cny) }}</span>
        </div>
        <div>
          <span class="cd-k">造价差额</span>
          <span
            class="cd-v"
            :class="workbenchState.activePatchPreview.cost_comparison.delta_cost_cny > 0 ? 'delta-up' : 'delta-down'"
          >
            {{ workbenchState.activePatchPreview.cost_comparison.delta_cost_cny >= 0 ? "+" : "" }}
            ¥{{ formatCny(workbenchState.activePatchPreview.cost_comparison.delta_cost_cny) }}
          </span>
        </div>
      </div>

      <div v-if="workbenchState.activePatchPreview.preview.diagnostics.length > 0" class="diag-list">
        <div
          v-for="(d, i) in workbenchState.activePatchPreview.preview.diagnostics"
          :key="i"
          class="diag-item"
          :class="{ 'diag-hard-block': d.severity === 'HardBlock' }"
        >
          <AlertTriangle :size="12" />
          <span>[{{ d.severity }}] {{ d.message }}</span>
        </div>
      </div>

      <div class="diff-table-wrap">
        <table class="data-table">
          <thead>
            <tr>
              <th>构件</th>
              <th>行号</th>
              <th>字段</th>
              <th>旧值 → 新值</th>
            </tr>
          </thead>
          <tbody class="mono">
            <tr v-for="(d, idx) in workbenchState.activePatchPreview.preview.diffs.slice(0, 40)" :key="idx">
              <td>{{ d.element_id ?? "GLOBAL" }}</td>
              <td>L{{ d.line }}</td>
              <td>{{ d.field }}</td>
              <td>
                <span class="old-val">{{ d.old_raw || "∅" }}</span>
                →
                <span class="new-val">{{ d.new_raw }}</span>
              </td>
            </tr>
          </tbody>
        </table>
        <div
          v-if="workbenchState.activePatchPreview.preview.diffs.length > 40"
          class="diff-trunc-note"
        >
          仅展示前 40 条差异（共 {{ workbenchState.activePatchPreview.preview.diffs.length }} 条均已冻结）
        </div>
      </div>

      <div class="commit-box">
        <div class="grid-2">
          <label>
            <span class="field-label">新子工况名称</span>
            <input v-model="branchName" type="text" placeholder="如：主管升径DN150" class="input" />
          </label>
          <label>
            <span class="field-label">工况类型</span>
            <select v-model="branchType" class="select">
              <option value="Normal">常规工况</option>
              <option value="Fire">消防校核</option>
              <option value="Accident">事故工况</option>
              <option value="DesignStorm">设计暴雨</option>
              <option value="DrainageCheck">排水校核</option>
            </select>
          </label>
        </div>
        <label>
          <span class="field-label">工程改造备注</span>
          <input v-model="branchNotes" type="text" placeholder="说明本次调参目的（可选）" class="input" />
        </label>
        <label class="check-line">
          <input v-model="autoRunAfterBranch" type="checkbox" />
          <span>分叉后立即调用独立 Worker 重算并触发双工况对比</span>
        </label>
        <button
          class="btn btn-teal"
          :disabled="hasHardBlock || workbenchState.busy.branching || workbenchState.busy.running"
          :title="hasHardBlock ? '存在硬性阻断（HardBlock），请先修正参数' : ''"
          @click="onCommitBranch"
        >
          <Loader2 v-if="workbenchState.busy.branching" :size="14" class="spin" />
          <GitBranchPlus v-else :size="14" />
          {{ hasHardBlock ? "存在 HardBlock 无法提交" : "提交并分叉新工况" }}
        </button>
      </div>
    </div>

    <div v-if="selectedLinks.length === 1" class="single-detail">
      <div class="sd-title">单管段属性明细 · <span class="mono">{{ selectedLinks[0].id }}</span></div>
      <div class="sd-grid num">
        <span>起止节点</span><span class="mono">{{ selectedLinks[0].from }} → {{ selectedLinks[0].to }}</span>
        <span>长度</span><span>{{ formatNumber(selectedLinks[0].length_m, 2) }} m</span>
        <span>管径</span><span>{{ selectedLinks[0].diameter_mm ? `${formatNumber(selectedLinks[0].diameter_mm, 1)} mm` : "非圆管" }}</span>
        <span>粗糙度 / n</span><span class="mono">{{ selectedLinks[0].roughness_raw ?? "—" }}</span>
        <span>最大流速</span><span>{{ formatNumber(selectedLinks[0].max_velocity_ms, 2) }} m/s</span>
        <template v-if="selectedLinks[0].max_relative_depth !== null">
          <span>最大充满度 (h/D)</span><span>{{ formatNumber(selectedLinks[0].max_relative_depth, 3) }}</span>
        </template>
      </div>
    </div>
  </div>
</template>

<style scoped>
.patch-wrap {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.sel-card,
.form-card,
.preview-card,
.single-detail {
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  padding: 9px 10px;
  background: var(--bg-surface);
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.sel-head {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 12px;
  font-weight: 700;
}

.sel-counts {
  margin-left: auto;
  font-size: 11px;
  color: var(--brand);
  font-weight: 600;
}

.sel-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
}

.id-chip {
  font-size: 11px;
  padding: 1px 6px;
  border-radius: 4px;
  border: 1px solid var(--border);
  background: var(--bg-subtle);
}

.id-chip.link {
  border-color: #b7d3ee;
  background: #edf5fc;
  color: #134a7a;
}

.id-chip.node {
  border-color: #b4e2dc;
  background: #ebf8f6;
  color: #0b6b66;
}

.id-chip small {
  margin-left: 3px;
  opacity: 0.78;
}

.sel-hint {
  margin: 0;
  font-size: 11.5px;
  color: var(--ink-muted);
}

.form-title {
  font-size: 12px;
  font-weight: 700;
  color: var(--ink-primary);
}

.grid-2 {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 8px;
}

.check-line {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 12px;
  color: var(--ink-secondary);
  cursor: pointer;
}

.preview-card {
  border-color: #9ec4e5;
  background: #f9fcff;
}

.preview-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
}

.ph-title {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  font-size: 12px;
  font-weight: 700;
}

.ok-ico {
  color: var(--ok);
}

.cost-delta-strip {
  display: grid;
  grid-template-columns: repeat(3, 1fr);
  gap: 6px;
  background: var(--bg-surface);
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  padding: 6px 8px;
}

.cd-k {
  display: block;
  font-size: 10.5px;
  color: var(--ink-muted);
}

.cd-v {
  font-size: 12px;
  font-weight: 700;
}

.delta-up {
  color: var(--warn);
}

.delta-down {
  color: var(--ok);
}

.diag-list {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.diag-item {
  display: flex;
  align-items: center;
  gap: 5px;
  font-size: 11px;
  color: var(--warn);
  background: var(--warn-bg);
  padding: 4px 7px;
  border-radius: 4px;
}

.diag-item.diag-hard-block {
  color: var(--err);
  background: #fef2f2;
  border: 1px solid #fecaca;
  border-radius: 4px;
  padding: 4px 6px;
  font-weight: 600;
}

.diff-trunc-note {
  padding: 5px 8px;
  font-size: 11px;
  color: var(--ink-muted);
  background: var(--bg-subtle);
  border-top: 1px solid var(--border);
  text-align: center;
}

.diff-table-wrap {
  max-height: 150px;
  overflow-y: auto;
  border: 1px solid var(--border);
  border-radius: 4px;
  background: var(--bg-surface);
}

.old-val {
  color: var(--err);
  text-decoration: line-through;
}

.new-val {
  color: var(--ok);
  font-weight: 700;
}

.commit-box {
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding-top: 6px;
  border-top: 1px dashed var(--border-strong);
}

.sd-title {
  font-size: 12px;
  font-weight: 700;
}

.sd-grid {
  display: grid;
  grid-template-columns: 100px 1fr;
  gap: 4px 8px;
  font-size: 11.5px;
}

.sd-grid span:nth-child(odd) {
  color: var(--ink-muted);
}

.spin {
  animation: spin 1s linear infinite;
}

@keyframes spin {
  to {
    transform: rotate(360deg);
  }
}
</style>
