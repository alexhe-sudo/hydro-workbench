export type ExecutionStatus = "Success" | "Failed" | "Cancelled" | "TimedOut";
export type NumericalHealth = "Pass" | "Warn" | "Fail" | "Unknown";
export type EngineeringCompliance = "Compliant" | "Violation" | "Unknown";
export type DataSufficiency = "Sufficient" | "Incomplete" | "Unverified";
export type RuleOutcomeStatus = "Compliant" | "Violation" | "Unknown" | "NotApplicable";
export type RuleSeverity = "Mandatory" | "Recommended" | "Advisory";
export type ComparisonOperator = "Gte" | "Lte" | "Gt" | "Lt" | "Between";
export type CostCompleteness = "Complete" | "Partial" | "MissingPrices";
export type ExtremeSource = "InternalStepPeak" | "ReportStepExtreme";
export type CoordMode = "geographic" | "normalized_planar" | "synthetic_layout";
export type ScenarioType = "Normal" | "Fire" | "Accident" | "DesignStorm" | "DrainageCheck";

export interface SampleModelInfo {
  id: string;
  label: string;
  engine: "epanet" | "swmm";
  scenario_type: ScenarioType;
  description: string;
  path: string;
}

export interface PipeSeriesInfo {
  series: string;
  material: string;
  standard: string;
  discipline: "epanet" | "swmm";
  nominal_dns: number[];
}

export interface BootstrapInfo {
  workspace_root: string;
  worker_path: string;
  worker_ready: boolean;
  template_docx_path: string;
  template_ready: boolean;
  ruleset_id: string;
  ruleset_version: string;
  rule_count: number;
  price_book_id: string;
  price_book_source: string;
  pipe_series: PipeSeriesInfo[];
  sample_models: SampleModelInfo[];
}

export interface ProjectRecord {
  project_id: string;
  name: string;
  engine: "epanet" | "swmm" | string;
  base_doc_hash: string;
  created_at: number;
  updated_at: number;
  metadata_json: string;
}

export interface ScenarioRecord {
  scenario_id: string;
  project_id: string;
  parent_id: string | null;
  name: string;
  scenario_type: string;
  doc_hash: string;
  patch_plan_json: string | null;
  patch_preview_json: string | null;
  created_at: number;
  notes: string;
}

export interface RunRecord {
  run_id: string;
  scenario_id: string;
  simulation_key: string | null;
  status: string;
  engine_tag: string | null;
  facts_path: string | null;
  artifact_dir: string | null;
  started_at: number;
  finished_at: number | null;
  error_message: string | null;
}

export interface AxisAssessment<T> {
  status: T;
  reasons: string[];
}

export interface RuleOutcome {
  rule_id: string;
  name: string;
  standard: string;
  clause: string;
  severity: RuleSeverity;
  status: RuleOutcomeStatus;
  operator?: ComparisonOperator | null;
  observed_value: number | null;
  threshold: number;
  threshold_max: number | null;
  unit: string;
  element_id: string | null;
  time_seconds: number | null;
  source: ExtremeSource | null;
  requires_human_review: boolean;
  reason: string;
}

export interface NumericalPolicy {
  swmm_continuity_warn_pct: number;
  swmm_continuity_fail_pct: number;
  policy_note: string;
}

export interface EvaluationReport {
  summary: {
    execution: ExecutionStatus;
    numerical: NumericalHealth;
    compliance: EngineeringCompliance;
    data: DataSufficiency;
  };
  execution: AxisAssessment<ExecutionStatus>;
  numerical: AxisAssessment<NumericalHealth>;
  compliance: AxisAssessment<EngineeringCompliance>;
  data: AxisAssessment<DataSufficiency>;
  ruleset_id: string;
  ruleset_version: string;
  numerical_policy: NumericalPolicy;
  rule_outcomes: RuleOutcome[];
}

export interface PipeCostItem {
  element_id: string;
  length_m: number;
  diameter_mm: number | null;
  matched_spec_id: string | null;
  nominal_dn_mm: number | null;
  unit_price_cny_per_m: number | null;
  total_cny: number | null;
  unpriced_reason: string | null;
}

export interface SpecQuantitySummary {
  spec_id: string;
  nominal_dn_mm: number;
  pipe_count: number;
  total_length_m: number;
  unit_price_cny_per_m: number | null;
  subtotal_cny: number | null;
}

export interface CostEstimate {
  price_book_id: string;
  is_sample_reference?: boolean;
  completeness: CostCompleteness;
  total_length_m: number;
  priced_length_m: number;
  unpriced_length_m: number;
  total_cost_cny: number;
  items: PipeCostItem[];
  by_spec: SpecQuantitySummary[];
  unpriced_elements: string[];
}

export interface PipeCostDelta {
  element_id: string;
  kind: "Added" | "Removed" | "Changed";
  base_length_m: number | null;
  target_length_m: number | null;
  delta_length_m: number | null;
  base_spec_id: string | null;
  target_spec_id: string | null;
  base_unit_price_cny_per_m: number | null;
  target_unit_price_cny_per_m: number | null;
  base_total_cny: number | null;
  target_total_cny: number | null;
  delta_cost_cny: number | null;
}

export interface CostComparison {
  base_price_book_id: string;
  target_price_book_id: string;
  base_completeness: CostCompleteness;
  target_completeness: CostCompleteness;
  base_total_cost_cny: number;
  target_total_cost_cny: number;
  delta_cost_cny: number;
  base_total_length_m: number;
  target_total_length_m: number;
  delta_length_m: number;
  delta_priced_length_m: number;
  delta_unpriced_length_m: number;
  changes: PipeCostDelta[];
}

export interface ScenarioTreeNode {
  scenario: ScenarioRecord;
  latest_run: RunRecord | null;
  latest_evaluation: EvaluationReport | null;
  latest_cost: CostEstimate | null;
  children: ScenarioTreeNode[];
}

export interface TimePoint {
  time_seconds: number;
  value: number;
}

export interface NetworkNodeView {
  id: string;
  kind: string;
  map_coord: [number, number];
  raw_coord: [number, number] | null;
  elevation_m: number | null;
  base_demand_raw: string | null;
  base_demand_m3s: number | null;
  max_depth_m: number | null;
  tags: string[];
  min_pressure_mpa: number | null;
  max_pressure_mpa: number | null;
  min_delivered_demand_m3s: number | null;
  max_depth_result_m: number | null;
  max_flooding_m3s: number | null;
  is_extreme_target: boolean;
  pressure_series_mpa: TimePoint[];
}

export interface NetworkLinkView {
  id: string;
  kind: string;
  from: string;
  to: string;
  coordinates: [number, number][];
  length_m: number | null;
  diameter_mm: number | null;
  shape: string | null;
  roughness_raw: string | null;
  status: string | null;
  tags: string[];
  max_velocity_ms: number | null;
  max_relative_depth: number | null;
  is_extreme_target: boolean;
}

export interface ScenarioNetworkView {
  project_id: string;
  scenario_id: string;
  scenario_name: string;
  engine: "epanet" | "swmm";
  unit_system: string;
  flow_unit: string;
  headloss_or_routing: string;
  coord_mode: CoordMode;
  coord_note: string;
  bounds: [[number, number], [number, number]];
  has_results: boolean;
  latest_run_id: string | null;
  extreme_source_label: string | null;
  nodes: NetworkNodeView[];
  links: NetworkLinkView[];
  warnings: string[];
}

// Patch DSL (1:1 aligned with hydro_domain::patch)
export type ElementSelector =
  | { ByIds: string[] }
  | { ByPrefix: string }
  | { ByDiameterRangeMm: { min: number; max: number } }
  | { ByTag: string }
  | "AllPipesOrConduits";

export type PatchAttribute =
  | "Length"
  | "Diameter"
  | "Roughness"
  | "MinorLoss"
  | "Demand"
  | "ManningN";

export type ValueChange = { Absolute: number } | { Multiplier: number };
export type ElementState = "Open" | "Closed";

export type PatchOperation =
  | {
      UpgradeDiameter: {
        selector: ElementSelector;
        series: string;
        step: number;
        use_inner_diameter: boolean;
        update_roughness: boolean;
      };
    }
  | {
      SetAttribute: {
        selector: ElementSelector;
        attribute: PatchAttribute;
        value: ValueChange;
      };
    }
  | {
      ToggleElement: {
        selector: ElementSelector;
        state: ElementState;
      };
    }
  | {
      SetGlobalOption: {
        key: string;
        value: string;
      };
    };

export interface PatchPlan {
  operations: PatchOperation[];
}

export interface FieldDiff {
  element_id: string | null;
  line: number;
  column: number;
  field: string;
  old_raw: string;
  new_raw: string;
}

export interface ValidationIssue {
  code: string;
  severity: "HardBlock" | "EngineeringWarning" | "Info";
  element_id: string | null;
  message: string;
  can_override?: boolean;
}

export interface PatchPreview {
  base_document_hash: string;
  patch_hash: string;
  resolved_element_ids: string[];
  resolved_elements_hash: string;
  diffs: FieldDiff[];
  diagnostics: ValidationIssue[];
}

export interface PatchPreviewWithCost {
  preview: PatchPreview;
  base_cost: CostEstimate;
  target_cost: CostEstimate;
  cost_comparison: CostComparison;
}

export interface PdaConfig {
  minimum_pressure: number;
  required_pressure: number;
  pressure_exponent: number;
  pressure_unit: "Psi" | "Kpa" | "Pa" | "Mpa" | "Meters";
}

export interface ModelCapabilities {
  has_1d_network: boolean;
  has_surface_2d_coupling: boolean;
  is_calibrated: boolean;
  water_quality_enabled: boolean;
  has_ground_elevation_data: boolean;
  accident_baseline_demand_m3s: number | null;
}

export interface RunScenarioRequest {
  pda: PdaConfig | null;
  capabilities: ModelCapabilities;
  default_series: string | null;
  force_rerun: boolean;
}

export interface RunResult {
  run: RunRecord;
  evaluation: EvaluationReport;
  cost: CostEstimate;
}

export interface MetricDelta {
  metric_key: string;
  unit: string;
  base_value: number | null;
  target_value: number | null;
  delta: number | null;
}

export interface RuleChange {
  rule_id: string;
  standard: string;
  clause: string;
  base_status: RuleOutcomeStatus | null;
  target_status: RuleOutcomeStatus | null;
}

export interface ScenarioComparison {
  base_scenario: ScenarioRecord;
  target_scenario: ScenarioRecord;
  base_run: RunRecord | null;
  target_run: RunRecord | null;
  base_evaluation: EvaluationReport | null;
  target_evaluation: EvaluationReport | null;
  metric_deltas: MetricDelta[];
  rule_changes: RuleChange[];
  cost_comparison: CostComparison;
}

export interface ReportFigureSvg {
  figure_id: string;
  figure_number: string;
  caption: string;
  svg: string;
  width: number;
  height: number;
}

export interface ReportViewModel {
  contract_version: string;
  metadata: {
    report_id: string;
    report_title: string;
    project_name: string;
    discipline_label: string;
    scenario_name: string;
    scenario_type_label: string;
    base_scenario_name: string | null;
    engine_name: string;
    engine_tag: string;
    ruleset_id: string;
    ruleset_version: string;
    generated_at: string;
    author_note: string;
    doc_hash: string;
    run_id: string | null;
  };
  sections: { section_number: string; title: string; summary: string }[];
  tables: { table_id: string; table_number: string; caption: string }[];
  four_axis: {
    execution: { axis_label_zh: string; status_code: string; status_label_zh: string; reasons: string[] };
    numerical: { axis_label_zh: string; status_code: string; status_label_zh: string; reasons: string[] };
    compliance: { axis_label_zh: string; status_code: string; status_label_zh: string; reasons: string[] };
    data: { axis_label_zh: string; status_code: string; status_label_zh: string; reasons: string[] };
    overall_disclaimer: string;
    has_human_review_items: boolean;
    numerical_policy_note: string;
  };
  key_metrics: {
    metric_key: string;
    label_zh: string;
    display_value: string;
    display_unit: string;
    element_id: string | null;
    time_display: string;
    source_label_zh: string;
  }[];
  cost_summary: {
    price_book_source: string;
    completeness_label_zh: string;
    total_length_display: string;
    total_cost_display: string;
    total_cost_wan_display: string;
    disclaimer: string;
  };
}

export interface ReportPreviewPayload {
  view_model: ReportViewModel;
  figures: ReportFigureSvg[];
}

export interface ExportReportResponse {
  docx_path: string;
  report_id: string;
  report_title: string;
  renderer_name: string;
  figure_count: number;
}

export type MapColorMode = "pressure" | "velocity" | "fill_ratio" | "diameter";

// Display formatting helpers (aligned with hydro_domain::report)
export function formatNumber(v: number | null | undefined, decimals = 2): string {
  if (v === null || v === undefined || !Number.isFinite(v)) return "N/A";
  const s = v.toFixed(decimals);
  return Number(s) === 0 ? (0).toFixed(decimals) : s;
}

export function formatCny(v: number | null | undefined): string {
  if (v === null || v === undefined || !Number.isFinite(v)) return "N/A";
  return new Intl.NumberFormat("zh-CN", {
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  }).format(v);
}

export function formatSecondsHms(sec: number | null | undefined): string {
  if (sec === null || sec === undefined || !Number.isFinite(sec) || sec < 0) return "N/A";
  const total = Math.round(sec);
  const h = String(Math.floor(total / 3600)).padStart(2, "0");
  const m = String(Math.floor((total % 3600) / 60)).padStart(2, "0");
  const s = String(total % 60).padStart(2, "0");
  return `${h}:${m}:${s}`;
}

export function metricDisplayUnit(key: string, rawUnit: string): string {
  const unit = rawUnit.trim();
  switch (key) {
    case "water.min_pressure_pa":
    case "water.max_pressure_pa":
      return unit.toLowerCase() === "pa" || unit.toLowerCase() === "kpa" || unit.toLowerCase() === "mpa"
        ? "MPa"
        : rawUnit;
    case "water.max_velocity_ms":
    case "drainage.max_velocity_ms":
      return unit === "" || unit.toLowerCase() === "m/s" || unit.toLowerCase() === "ft/s" || unit.toLowerCase() === "fps"
        ? "m/s"
        : rawUnit;
    case "water.accident_supply_ratio":
      return unit === "" || unit.toLowerCase() === "ratio" || unit === "%" ? "%" : rawUnit;
    case "drainage.max_relative_water_depth":
      return unit === "" || unit.toLowerCase() === "ratio" || unit.toLowerCase() === "h/d" ? "h/D" : rawUnit;
    case "drainage.max_node_flooding_rate_m3s":
    case "drainage.max_flooding_rate_m3s":
      return unit === "" || unit.toLowerCase() === "m3/s" || unit === "m³/s" ? "m³/s" : rawUnit;
    case "drainage.max_node_depth_m":
    case "drainage.road_ponding_depth_m":
      return unit === "" || unit.toLowerCase() === "m" || unit.toLowerCase() === "ft" || unit.toLowerCase() === "mm"
        ? "m"
        : rawUnit;
    case "swmm.quality_continuity_err_pct":
    case "drainage.qual_continuity_err_pct":
      return "%";
    default:
      return rawUnit;
  }
}

export function formatMetricValue(key: string, value: number | null, unit: string): { label: string; text: string; displayUnit: string } {
  const displayUnit = metricDisplayUnit(key, unit);
  if (value === null || !Number.isFinite(value)) {
    return { label: metricLabelZh(key), text: "N/A", displayUnit };
  }
  const u = unit.trim().toLowerCase();
  switch (key) {
    case "water.min_pressure_pa":
    case "water.max_pressure_pa": {
      const scaled = u === "pa" ? value / 1e6 : u === "kpa" ? value / 1e3 : value;
      return { label: metricLabelZh(key), text: formatNumber(scaled, 3), displayUnit };
    }
    case "water.max_velocity_ms":
    case "drainage.max_velocity_ms": {
      const scaled = u === "ft/s" || u === "fps" ? value * 0.3048 : value;
      return { label: metricLabelZh(key), text: formatNumber(scaled, 2), displayUnit };
    }
    case "water.accident_supply_ratio": {
      const scaled = u === "" || u === "ratio" ? value * 100 : value;
      return { label: metricLabelZh(key), text: formatNumber(scaled, 1), displayUnit };
    }
    case "drainage.max_relative_water_depth":
      return { label: metricLabelZh(key), text: formatNumber(value, 3), displayUnit };
    case "drainage.max_node_flooding_rate_m3s":
    case "drainage.max_flooding_rate_m3s":
      return { label: metricLabelZh(key), text: formatNumber(value, 3), displayUnit };
    case "drainage.max_node_depth_m": {
      const scaled = u === "ft" ? value * 0.3048 : value;
      return { label: metricLabelZh(key), text: formatNumber(scaled, 2), displayUnit };
    }
    case "drainage.road_ponding_depth_m": {
      const scaled = u === "mm" ? value / 1e3 : value;
      return { label: metricLabelZh(key), text: formatNumber(scaled, 3), displayUnit };
    }
    case "swmm.quality_continuity_err_pct":
    case "drainage.qual_continuity_err_pct":
      return { label: metricLabelZh(key), text: formatNumber(value, 2), displayUnit };
    default:
      return { label: metricLabelZh(key), text: formatNumber(value, 3), displayUnit };
  }
}

export function ruleDisplaySpec(ruleId: string, unit: string): { displayUnit: string; decimals: number; scale: number } {
  if (unit === "Pa") return { displayUnit: "MPa", decimals: 3, scale: 1e-6 };
  if (unit === "ratio") {
    if (ruleId === "water.accident_supply_ratio") return { displayUnit: "%", decimals: 1, scale: 100 };
    if (ruleId.startsWith("drainage.sewer_fill_")) return { displayUnit: "h/D", decimals: 3, scale: 1 };
    return { displayUnit: "ratio", decimals: 3, scale: 1 };
  }
  if (unit === "m3/s") return { displayUnit: "m³/s", decimals: 3, scale: 1 };
  if (unit === "m/s") return { displayUnit: "m/s", decimals: 2, scale: 1 };
  if (unit === "m") return { displayUnit: "m", decimals: 3, scale: 1 };
  if (unit === "%") return { displayUnit: "%", decimals: 2, scale: 1 };
  return { displayUnit: unit, decimals: 3, scale: 1 };
}

export function ruleOperatorSymbol(rule: RuleOutcome): string {
  if (rule.operator) {
    switch (rule.operator) {
      case "Gte": return "≥";
      case "Lte": return "≤";
      case "Gt": return ">";
      case "Lt": return "<";
      case "Between": return "";
    }
  }
  if (
    rule.rule_id === "water.min_service_pressure" ||
    rule.rule_id === "water.accident_supply_ratio" ||
    rule.rule_id === "drainage.min_self_cleansing_velocity"
  ) {
    return "≥";
  }
  if (
    rule.rule_id === "water.max_working_pressure" ||
    rule.rule_id === "water.pipe_max_velocity" ||
    rule.rule_id === "drainage.max_scour_velocity" ||
    rule.rule_id === "drainage.node_flooding_zero" ||
    rule.rule_id === "drainage.road_ponding_depth" ||
    rule.rule_id.startsWith("drainage.sewer_fill_")
  ) {
    return "≤";
  }
  return "";
}

export function formatRuleObserved(rule: RuleOutcome): string {
  if (rule.observed_value === null || !Number.isFinite(rule.observed_value)) return "—";
  const spec = ruleDisplaySpec(rule.rule_id, rule.unit);
  const text = formatNumber(rule.observed_value * spec.scale, spec.decimals);
  return spec.displayUnit ? `${text} ${spec.displayUnit}` : text;
}

export function formatRuleThreshold(rule: RuleOutcome): string {
  const spec = ruleDisplaySpec(rule.rule_id, rule.unit);
  if (rule.threshold_max !== null && Number.isFinite(rule.threshold_max)) {
    const low = formatNumber(rule.threshold * spec.scale, spec.decimals);
    const high = formatNumber(rule.threshold_max * spec.scale, spec.decimals);
    return spec.displayUnit ? `[${low}, ${high}] ${spec.displayUnit}` : `[${low}, ${high}]`;
  }
  const body = spec.displayUnit
    ? `${formatNumber(rule.threshold * spec.scale, spec.decimals)} ${spec.displayUnit}`
    : formatNumber(rule.threshold * spec.scale, spec.decimals);
  const op = ruleOperatorSymbol(rule);
  return op ? `${op} ${body}` : body;
}

export function metricLabelZh(key: string): string {
  const map: Record<string, string> = {
    "water.min_pressure_pa": "最不利节点压力",
    "water.max_pressure_pa": "节点最高压力",
    "water.max_velocity_ms": "管段最大流速",
    "water.accident_supply_ratio": "事故有效供水率（扣emitter）",
    "drainage.max_relative_water_depth": "管段最大充满度（h/D）",
    "drainage.max_velocity_ms": "排水管段最大流速",
    "drainage.max_node_depth_m": "节点最大水深",
    "drainage.max_node_flooding_rate_m3s": "节点最大溢流流量",
    "drainage.max_flooding_rate_m3s": "节点最大溢流流量",
    "drainage.road_ponding_depth_m": "道路积水深度",
    "swmm.quality_continuity_err_pct": "水质连续性误差",
    "drainage.qual_continuity_err_pct": "水质连续性误差",
  };
  return map[key] ?? key;
}

export function scenarioTypeZh(st: string): string {
  const map: Record<string, string> = {
    Normal: "常规工况",
    Fire: "消防校核",
    Accident: "事故工况",
    DesignStorm: "设计暴雨",
    DrainageCheck: "排水校核",
  };
  return map[st] ?? st;
}

export function axisStatusMeta(status: string): { label: string; tone: "ok" | "warn" | "err" | "muted" } {
  switch (status) {
    case "Success":
      return { label: "执行成功", tone: "ok" };
    case "Pass":
      return { label: "数值通过", tone: "ok" };
    case "Compliant":
      return { label: "工程合规", tone: "ok" };
    case "Sufficient":
      return { label: "数据充分", tone: "ok" };
    case "Warn":
      return { label: "数值警告", tone: "warn" };
    case "Incomplete":
      return { label: "数据不完整", tone: "warn" };
    case "Unverified":
      return { label: "未标定/未验证", tone: "warn" };
    case "Unknown":
      return { label: "未知（拒给虚假通过）", tone: "warn" };
    case "Failed":
      return { label: "执行失败", tone: "err" };
    case "TimedOut":
      return { label: "执行超时", tone: "err" };
    case "Cancelled":
      return { label: "已取消", tone: "muted" };
    case "Fail":
      return { label: "数值失败", tone: "err" };
    case "Violation":
      return { label: "工程违规", tone: "err" };
    case "NotApplicable":
      return { label: "不适用 (N/A)", tone: "muted" };
    default:
      return { label: status, tone: "muted" };
  }
}

export function ruleStatusLabel(status: RuleOutcomeStatus | null | undefined): { label: string; tone: "ok" | "warn" | "err" | "muted" } {
  switch (status) {
    case "Compliant":
      return { label: "合规", tone: "ok" };
    case "Violation":
      return { label: "违规", tone: "err" };
    case "Unknown":
      return { label: "未知", tone: "warn" };
    case "NotApplicable":
      return { label: "不适用", tone: "muted" };
    default:
      return { label: "—", tone: "muted" };
  }
}
