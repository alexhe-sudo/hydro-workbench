/**
 * Phase 0D2 HydroGraph IR & Cleaning Wizard TypeScript contracts.
 * Strictly aligned with `hydro-domain::hydrograph` and `hydro-host::server::import`.
 */

export type ModelKind = "Epanet" | "Swmm";
export type IssueSeverity = "red" | "yellow" | "green";
export type ImportStep =
  | "sources"
  | "layers"
  | "crs"
  | "fields"
  | "diagnostics"
  | "repairs"
  | "export";

export type LayerRole =
  | "unmapped"
  | "water_pipe"
  | "drainage_conduit"
  | "node_point"
  | "reservoir_or_source"
  | "outfall"
  | "storage_or_tank"
  | "equipment"
  | "label_text"
  | "ignore";

export type HorizontalCrs =
  | { kind: "unknown" }
  | { kind: "local_engineering" }
  | { kind: "geographic"; epsg: number }
  | {
      kind: "projected";
      epsg: number;
      central_meridian_deg?: number | null;
      false_easting_m?: number | null;
      zone_width_deg?: number | null;
    };

/** Strictly aligned with Rust `hydro_domain::hydrograph::AxisOrder` serde snake_case values. */
export type AxisOrder = "east_north" | "north_east";
export type LengthUnit = "millimeters" | "centimeters" | "meters" | "kilometers" | "feet" | "inches";

/** Strictly aligned with Rust `hydro_domain::hydrograph::ControlPoint`. */
export interface ControlPoint {
  label: string;
  source_x: number;
  source_y: number;
  target_x_m: number;
  target_y_m: number;
}

export interface ControlPointResidual {
  label: string;
  dx_m: number;
  dy_m: number;
  error_m: number;
}

export interface SimilarityTransformResult {
  a: number;
  b: number;
  tx: number;
  ty: number;
  scale: number;
  rotation_deg: number;
  residuals: ControlPointResidual[];
  rmse_m: number;
  max_error_m: number;
  independent_check_valid: boolean;
}

export interface CrsDefinition {
  horizontal: HorizontalCrs;
  axis_order: AxisOrder;
  horizontal_unit: LengthUnit;
  vertical_datum: string | null;
  vertical_unit: LengthUnit | null;
  control_points: ControlPoint[];
  max_allowed_rmse_m?: number | null;
  similarity_transform?: SimilarityTransformResult | null;
}

export interface SourceRef {
  source_id: string;
  content_blake3: string;
  parser_version: string;
  locator: Record<string, unknown>;
}

export interface SourceSnapshotMeta {
  source_id: string;
  kind: string;
  filename: string;
  content_blake3: string;
  byte_size: number;
  parser_version: string;
  encoding?: string | null;
  sheets?: string[];
  entity_count?: number;
  unsupported_count?: number;
  warnings?: string[];
}

export interface LayerSummaryItem {
  layer_name: string;
  entity_count: number;
  geometry_kinds: Record<string, number>;
  sample_attributes: string[];
  suggested_role?: LayerRole;
}

export interface LayerMappingRule {
  layer_name: string;
  role: LayerRole;
  system_tag?: string | null;
  default_material?: string | null;
}

export interface FieldMappingConfig {
  id_column?: string | null;
  x_column?: string | null;
  y_column?: string | null;
  from_node_column?: string | null;
  to_node_column?: string | null;
  invert_elevation_column?: string | null;
  ground_elevation_column?: string | null;
  max_depth_column?: string | null;
  diameter_column?: string | null;
  shape_column?: string | null;
  length_column?: string | null;
  roughness_column?: string | null;
  material_column?: string | null;
  demand_column?: string | null;
  head_column?: string | null;
  in_offset_column?: string | null;
  out_offset_column?: string | null;
  inflow_column?: string | null;
  node_kind_column?: string | null;
  system_column?: string | null;
}

export interface ImportMappingConfig {
  target_engine: ModelKind;
  link_offsets_mode?: "Depth" | "Elevation" | null;
  layers: LayerMappingRule[];
  fields: FieldMappingConfig;
  snap_tolerance_m: number;
  label_search_radius_m: number;
  max_length_diff_ratio: number;
}

export interface DiagnosticsCounts {
  red: number;
  yellow: number;
  green: number;
  blocking: number;
}

export interface RepairAction {
  action: string;
  [key: string]: unknown;
}

export interface GraphIssue {
  issue_id: string;
  rule_id: string;
  severity: IssueSeverity;
  object_uids: string[];
  sources: SourceRef[];
  message: string;
  proposed_repairs: RepairAction[];
  blocking: boolean;
  accepted_reason?: string | null;
}

export interface IssuePageResponse {
  session_id: string;
  revision: number;
  total: number;
  page: number;
  page_size: number;
  counts: DiagnosticsCounts;
  items: GraphIssue[];
}

export type RemapKind =
  | "unchanged"
  | "renamed"
  | "geometry_changed"
  | "split"
  | "merged"
  | "deleted"
  | "replaced"
  | "id_reused"
  | "ambiguous";

export type BindingState =
  | "active"
  | "pending_review"
  | "superseded"
  | "target_missing"
  | "invalidated";

export type DependencyDecision =
  | "carry_forward_to_new_targets"
  | "create_superseded_constraint"
  | "mark_target_missing_and_require_admin_revoke"
  | "mark_citation_needs_recheck";

export interface ObjectRemap {
  remap_id: string;
  old_uids: string[];
  new_uids: string[];
  old_engine_ids: string[];
  new_engine_ids: string[];
  kind: RemapKind;
  evidence: SourceRef[];
  review_status: string;
  note: string;
}

export interface DependencyImpact {
  impact_id: string;
  dependency_id: string;
  kind: "hard_constraint" | "standard_citation";
  title: string;
  remap_id: string;
  remap_kind: RemapKind;
  affected_old_ids: string[];
  affected_new_ids: string[];
  affected_new_uids: string[];
  binding_state: BindingState;
  blocking_commit: boolean;
  review_note: string;
  reviewer_decision?: DependencyDecision | null;
}

export interface RemapReviewResponse {
  session_id: string;
  revision: number;
  remaps: ObjectRemap[];
  dependency_impacts: DependencyImpact[];
}

export interface RepairPreviewResponse {
  session_id: string;
  base_revision: number;
  before_graph_hash: string;
  after_graph_hash: string;
  preview_hash: string;
  actions: RepairAction[];
  resolved_issue_ids: string[];
  introduced_issues: GraphIssue[];
  remaps: ObjectRemap[];
  dependency_impacts: DependencyImpact[];
  summary: string;
}

export interface ReadinessStates {
  cleaning_rules_clear: boolean;
  model_parseable: boolean;
  pre_solve_valid: boolean;
  solve_status: string;
  compliance_status: string;
}

export interface ExportDefaultEntry {
  object_uid: string;
  engine_id: string;
  field: string;
  adopted_value: string;
  reason: string;
}

export interface ExportPreviewResponse {
  session_id: string;
  revision: number;
  preview_token: string;
  expires_at: string;
  engine: ModelKind;
  graph_hash: string;
  inp_hash: string;
  node_count: number;
  link_count: number;
  total_length_m: number;
  source_coverage_ratio: number;
  unresolved_blockers: string[];
  unresolved_dependency_impacts: string[];
  explicit_defaults: ExportDefaultEntry[];
  readiness: ReadinessStates;
  inp_preview_lines: string[];
}

export interface ImportSessionSummary {
  session_id: string;
  project_id: string | null;
  base_scenario_id: string | null;
  target_engine: ModelKind;
  status: string;
  revision: number;
  source_count: number;
  sources?: SourceSnapshotMeta[];
  snapshot_id: string | null;
  node_count: number;
  link_count: number;
  counts: DiagnosticsCounts;
  pending_dependency_reviews: number;
  export_token_valid: boolean;
  readiness?: ReadinessStates | null;
  can_undo?: boolean;
}

export interface ImportCommitResult {
  project_id: string;
  scenario_id: string;
  graph_snapshot_id: string;
  doc_hash: string;
  object_count: number;
  event_id: number;
  unresolved_blockers: number;
}
