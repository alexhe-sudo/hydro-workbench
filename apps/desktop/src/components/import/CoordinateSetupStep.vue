<script setup lang="ts">
import { computed } from "vue";
import { Compass, Plus, Trash2, Save, AlertTriangle, CheckCircle2 } from "lucide-vue-next";
import { importWizardState, saveCrs } from "../../stores/importWizard";
import type { AxisOrder, LengthUnit } from "../../types/hydrograph";

const crsMode = computed({
  get: () => importWizardState.crs.horizontal.kind,
  set: (kind: string) => {
    if (kind === "local_engineering") {
      importWizardState.crs.horizontal = { kind: "local_engineering" };
    } else if (kind === "geographic") {
      importWizardState.crs.horizontal = { kind: "geographic", epsg: 4490 };
    } else if (kind === "projected") {
      importWizardState.crs.horizontal = {
        kind: "projected",
        epsg: 4526,
        central_meridian_deg: 114,
        false_easting_m: 38500000,
        zone_width_deg: 3,
      };
    } else {
      importWizardState.crs.horizontal = { kind: "unknown" };
    }
  },
});

function addControlPoint(): void {
  const nextIdx = importWizardState.crs.control_points.length + 1;
  importWizardState.crs.control_points.push({
    label: `CP-${nextIdx}`,
    source_x: 0,
    source_y: 0,
    target_x_m: 0,
    target_y_m: 0,
  });
}

function removeControlPoint(idx: number): void {
  importWizardState.crs.control_points.splice(idx, 1);
}

const transformResult = computed(() => importWizardState.crs.similarity_transform ?? null);

const UNITS: Array<{ value: LengthUnit; label: string }> = [
  { value: "meters", label: "米 (m)" },
  { value: "millimeters", label: "毫米 (mm)" },
  { value: "centimeters", label: "厘米 (cm)" },
  { value: "kilometers", label: "千米 (km)" },
  { value: "feet", label: "英尺 (ft)" },
  { value: "inches", label: "英寸 (in)" },
];

const AXES: Array<{ value: AxisOrder; label: string }> = [
  { value: "east_north", label: "东/经度在前，北/纬度在后 (east_north：常规 CAD / GeoJSON)" },
  { value: "north_east", label: "北/纬度在前，东/经度在后 (north_east：国内测量高斯坐标)" },
];
</script>

<template>
  <div class="step-pane">
    <div class="step-header">
      <div>
        <h3>③ 坐标系、长度单位、高程基准与控制点配准</h3>
        <p class="hint">
          严格区分来源坐标、工程计算坐标与地图显示坐标。未知投影/高程基准将阻断跨源合并；两点拟合无独立精度冗余，推荐使用 3 点及以上检查残差。
        </p>
      </div>
      <button class="btn primary" :disabled="importWizardState.busy.updatingCrs" @click="saveCrs">
        <Save :size="14" />
        {{ importWizardState.busy.updatingCrs ? "保存中..." : "保存坐标与高程方案" }}
      </button>
    </div>

    <div class="grid-2">
      <div class="card">
        <h4><Compass :size="14" /> 平面坐标系与单位</h4>
        <div class="field">
          <label>坐标类型</label>
          <select v-model="crsMode" class="select">
            <option value="local_engineering">本地工程平面坐标（确认单位即可建模）</option>
            <option value="geographic">地理经纬度坐标（CGCS2000 / WGS84）</option>
            <option value="projected">投影坐标系（高斯-克吕格 / CGCS2000 投影带）</option>
            <option value="unknown">未知坐标系（体检时阻断 CRS-01）</option>
          </select>
        </div>

        <div v-if="importWizardState.crs.horizontal.kind === 'geographic'" class="field">
          <label>EPSG 编号</label>
          <input
            v-model.number="importWizardState.crs.horizontal.epsg"
            type="number"
            class="input"
          />
        </div>

        <div v-if="importWizardState.crs.horizontal.kind === 'projected'" class="projected-grid">
          <div class="field">
            <label>EPSG 编号</label>
            <input
              v-model.number="importWizardState.crs.horizontal.epsg"
              type="number"
              class="input"
            />
          </div>
          <div class="field">
            <label>分带宽度 (3° / 6°)</label>
            <input
              v-model.number="importWizardState.crs.horizontal.zone_width_deg"
              type="number"
              class="input"
            />
          </div>
          <div class="field">
            <label>中央经线 (°)</label>
            <input
              v-model.number="importWizardState.crs.horizontal.central_meridian_deg"
              type="number"
              step="1"
              class="input"
            />
          </div>
          <div class="field">
            <label>假东移 (m)</label>
            <input
              v-model.number="importWizardState.crs.horizontal.false_easting_m"
              type="number"
              class="input"
            />
          </div>
        </div>

        <div class="field">
          <label>坐标轴序</label>
          <select v-model="importWizardState.crs.axis_order" class="select">
            <option v-for="a in AXES" :key="a.value" :value="a.value">{{ a.label }}</option>
          </select>
        </div>

        <div class="field">
          <label>平面长度单位</label>
          <select v-model="importWizardState.crs.horizontal_unit" class="select">
            <option v-for="u in UNITS" :key="u.value" :value="u.value">{{ u.label }}</option>
          </select>
        </div>
      </div>

      <div class="card">
        <h4>高程基准与配准容差（项目配置）</h4>
        <div class="field">
          <label>高程基准名称（未知时保持空白，绝不由水平配准代解）</label>
          <input
            v-model="importWizardState.crs.vertical_datum"
            class="input"
            placeholder="例如：1985国家高程基准 / 吴淞高程"
          />
        </div>
        <div class="field">
          <label>高程单位</label>
          <select v-model="importWizardState.crs.vertical_unit" class="select">
            <option :value="null">未指定</option>
            <option v-for="u in UNITS" :key="u.value" :value="u.value">{{ u.label }}</option>
          </select>
        </div>
        <div class="field">
          <label>允许最大控制点配准 RMSE (m，仅项目配置而非国家规范限值)</label>
          <input
            v-model.number="importWizardState.crs.max_allowed_rmse_m"
            type="number"
            step="0.05"
            min="0.01"
            class="input"
          />
        </div>

        <div v-if="transformResult" class="residual-box">
          <div class="residual-title">
            <CheckCircle2 v-if="transformResult.independent_check_valid" :size="14" class="ok-icon" />
            <AlertTriangle v-else :size="14" class="warn-icon" />
            <span>
              {{
                transformResult.independent_check_valid
                  ? "3+ 控制点独立残差已检验"
                  : "仅 2 点精确拟合，未形成独立精度冗余"
              }}
            </span>
          </div>
          <div class="mono residual-stats">
            尺度 s={{ transformResult.scale.toFixed(6) }} · 旋转={{ transformResult.rotation_deg.toFixed(3) }}° ·
            RMSE={{ transformResult.rmse_m.toFixed(4) }} m · 最大误差={{ transformResult.max_error_m.toFixed(4) }} m
          </div>
        </div>
      </div>
    </div>

    <div class="card">
      <div class="cp-header">
        <h4>二维相似变换控制点（可选，≥2 点求解，≥3 点独立精度核验）</h4>
        <button class="btn" @click="addControlPoint">
          <Plus :size="13" /> 添加控制点
        </button>
      </div>
      <table v-if="importWizardState.crs.control_points.length > 0" class="data-table">
        <thead>
          <tr>
            <th>点号</th>
            <th>来源 X</th>
            <th>来源 Y</th>
            <th>目标工程 X (m)</th>
            <th>目标工程 Y (m)</th>
            <th>操作</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="(cp, idx) in importWizardState.crs.control_points" :key="idx">
            <td><input v-model="cp.label" class="input compact" /></td>
            <td><input v-model.number="cp.source_x" type="number" step="0.001" class="input compact" /></td>
            <td><input v-model.number="cp.source_y" type="number" step="0.001" class="input compact" /></td>
            <td><input v-model.number="cp.target_x_m" type="number" step="0.001" class="input compact" /></td>
            <td><input v-model.number="cp.target_y_m" type="number" step="0.001" class="input compact" /></td>
            <td>
              <button class="icon-btn" @click="removeControlPoint(idx)">
                <Trash2 :size="13" />
              </button>
            </td>
          </tr>
        </tbody>
      </table>
      <p v-else class="hint">未配置控制点时，按已选平面单位直接转换至工程计算坐标。</p>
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
.grid-2 {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 12px;
}
.projected-grid {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 8px;
}
.card {
  padding: 12px 14px;
  background: var(--bg-surface);
  border: 1px solid var(--border);
  border-radius: 8px;
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.card h4 {
  margin: 0;
  font-size: 13px;
  display: flex;
  align-items: center;
  gap: 6px;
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
.input,
.select {
  padding: 6px 8px;
  border: 1px solid var(--border);
  border-radius: 5px;
  background: var(--bg-app);
  color: var(--text-primary);
  font-size: 12px;
}
.input.compact {
  width: 110px;
}
.cp-header {
  display: flex;
  justify-content: space-between;
  align-items: center;
}
.residual-box {
  padding: 8px 10px;
  border-radius: 6px;
  background: var(--bg-app);
  border: 1px solid var(--border);
  font-size: 12px;
}
.residual-title {
  display: flex;
  align-items: center;
  gap: 6px;
  font-weight: 600;
  margin-bottom: 4px;
}
.ok-icon {
  color: #16a34a;
}
.warn-icon {
  color: #d97706;
}
.residual-stats {
  font-size: 11px;
  color: var(--text-secondary);
}
.data-table {
  width: 100%;
  border-collapse: collapse;
  font-size: 12px;
}
.data-table th,
.data-table td {
  padding: 6px;
  border-bottom: 1px solid var(--border);
  text-align: left;
}
.icon-btn {
  border: none;
  background: transparent;
  cursor: pointer;
  color: #d63638;
}
</style>
