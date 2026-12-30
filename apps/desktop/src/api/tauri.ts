import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { open, save } from "@tauri-apps/plugin-dialog";
import type {
  BootstrapInfo,
  ConstraintStateResponse,
  CostEstimate,
  ElementSeriesResponse,
  ExportReportResponse,
  NetworkMeta,
  OptimizationRequest,
  OptimizationResult,
  PatchPlan,
  PatchPreview,
  PatchPreviewWithCost,
  PendingAiPatchesResponse,
  PendingAiPatchView,
  ProjectConstraint,
  ProjectMemoryItem,
  ProjectMemoryView,
  ProjectRecord,
  ReportPreviewPayload,
  ResultMeta,
  RunResult,
  RunRuleEvidence,
  RunScenarioRequest,
  ScenarioComparison,
  ScenarioNetworkView,
  ScenarioRecord,
  ScenarioTreeNode,
  ServerConnectionInfo,
  ServerEventRecord,
  StandardsPackStatus,
  StandardsSearchRequest,
  StandardsSearchResponse,
} from "../types/hydro";

export function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

export const hydroApi = {
  getBootstrapInfo(): Promise<BootstrapInfo> {
    return invoke<BootstrapInfo>("get_bootstrap_info");
  },

  listProjects(): Promise<ProjectRecord[]> {
    return invoke<ProjectRecord[]>("list_projects");
  },

  createProjectFromInp(params: {
    name: string;
    inpPath: string;
    scenarioType: string;
    notes?: string;
  }): Promise<{ project: ProjectRecord; root_scenario: ScenarioRecord }> {
    return invoke("create_project_from_inp", {
      name: params.name,
      inpPath: params.inpPath,
      scenarioType: params.scenarioType,
      notes: params.notes ?? "",
    });
  },

  listScenarioTree(projectId: string): Promise<ScenarioTreeNode[]> {
    return invoke<ScenarioTreeNode[]>("list_scenario_tree", { projectId });
  },

  getScenarioNetworkView(scenarioId: string): Promise<ScenarioNetworkView> {
    return invoke<ScenarioNetworkView>("get_scenario_network_view", { scenarioId });
  },

  getNetworkMeta(scenarioId: string): Promise<NetworkMeta> {
    return invoke<NetworkMeta>("get_network_meta", { scenarioId });
  },

  async getNetworkGeometry(scenarioId: string): Promise<ArrayBuffer> {
    const raw = await invoke<ArrayBuffer>("get_network_geometry", { scenarioId });
    if (!(raw instanceof ArrayBuffer)) {
      throw new Error(
        `get_network_geometry expected binary ArrayBuffer IPC response, got ${typeof raw}`
      );
    }
    return raw;
  },

  getResultMeta(scenarioId: string, runId: string): Promise<ResultMeta> {
    return invoke<ResultMeta>("get_result_meta", { scenarioId, runId });
  },

  async getResultSlice(
    scenarioId: string,
    runId: string,
    metric: string,
    start: number,
    count: number
  ): Promise<ArrayBuffer> {
    const raw = await invoke<ArrayBuffer>("get_result_slice", {
      scenarioId,
      runId,
      metric,
      start,
      count,
    });
    if (!(raw instanceof ArrayBuffer)) {
      throw new Error(
        `get_result_slice expected binary ArrayBuffer IPC response, got ${typeof raw}`
      );
    }
    return raw;
  },

  getResultSeries(
    scenarioId: string,
    runId: string,
    metric: string,
    element: string
  ): Promise<ElementSeriesResponse> {
    return invoke<ElementSeriesResponse>("get_result_series", {
      scenarioId,
      runId,
      metric,
      element,
    });
  },

  getScenarioCost(scenarioId: string, defaultSeries?: string | null): Promise<CostEstimate> {
    return invoke<CostEstimate>("get_scenario_cost", {
      scenarioId,
      defaultSeries: defaultSeries ?? null,
    });
  },

  previewScenarioPatch(params: {
    parentScenarioId: string;
    plan: PatchPlan;
    defaultSeries?: string | null;
  }): Promise<PatchPreviewWithCost> {
    return invoke<PatchPreviewWithCost>("preview_scenario_patch", {
      parentScenarioId: params.parentScenarioId,
      plan: params.plan,
      defaultSeries: params.defaultSeries ?? null,
    });
  },

  branchScenario(params: {
    parentScenarioId: string;
    name: string;
    scenarioType: string;
    plan: PatchPlan;
    preview: PatchPreview;
    notes?: string;
  }): Promise<ScenarioRecord> {
    return invoke<ScenarioRecord>("branch_scenario", {
      parentScenarioId: params.parentScenarioId,
      name: params.name,
      scenarioType: params.scenarioType,
      plan: params.plan,
      preview: params.preview,
      notes: params.notes ?? "",
    });
  },

  runScenario(scenarioId: string, request: RunScenarioRequest, cancelToken: string): Promise<RunResult> {
    return invoke<RunResult>("run_scenario", { scenarioId, request, cancelToken });
  },

  cancelScenarioRun(cancelToken: string): Promise<boolean> {
    return invoke<boolean>("cancel_scenario_run", { cancelToken });
  },

  compareScenarios(params: {
    baseScenarioId: string;
    targetScenarioId: string;
    defaultSeries?: string | null;
  }): Promise<ScenarioComparison> {
    return invoke<ScenarioComparison>("compare_scenarios", {
      baseScenarioId: params.baseScenarioId,
      targetScenarioId: params.targetScenarioId,
      defaultSeries: params.defaultSeries ?? null,
    });
  },

  previewReport(params: {
    targetScenarioId: string;
    baseScenarioId?: string | null;
    reportTitle?: string | null;
    authorNote?: string | null;
    defaultSeries?: string | null;
  }): Promise<ReportPreviewPayload> {
    return invoke<ReportPreviewPayload>("preview_report", {
      targetScenarioId: params.targetScenarioId,
      baseScenarioId: params.baseScenarioId ?? null,
      reportTitle: params.reportTitle ?? null,
      authorNote: params.authorNote ?? null,
      defaultSeries: params.defaultSeries ?? null,
    });
  },

  async exportReport(params: {
    format: ExportReportResponse["format"];
    targetScenarioId: string;
    baseScenarioId?: string | null;
    reportTitle?: string | null;
    authorNote?: string | null;
    defaultSeries?: string | null;
    outputPath?: string | null;
  }): Promise<ExportReportResponse> {
    const { format } = params;
    const args = {
      targetScenarioId: params.targetScenarioId,
      baseScenarioId: params.baseScenarioId ?? null,
      reportTitle: params.reportTitle ?? null,
      authorNote: params.authorNote ?? null,
      defaultSeries: params.defaultSeries ?? null,
      outputPath: params.outputPath ?? null,
    };
    type Details = Omit<ExportReportResponse, "path" | "format">;
    if (format === "pdf") {
      const { pdf_path, ...details } = await invoke<Details & { pdf_path: string }>("export_report_pdf", args);
      return { ...details, path: pdf_path, format };
    }
    const { docx_path, ...details } = await invoke<Details & { docx_path: string }>("export_report_docx", args);
    return { ...details, path: docx_path, format };
  },

  openPathInExplorer(path: string): Promise<void> {
    return invoke<void>("open_path_in_explorer", { path });
  },

  getServerStatus(): Promise<ServerConnectionInfo> {
    return invoke<ServerConnectionInfo>("get_server_status");
  },

  syncEventsSince(afterSeq: number): Promise<ServerEventRecord[]> {
    return invoke<ServerEventRecord[]>("sync_events_since", { afterSeq });
  },

  optimizeScenario(request: OptimizationRequest): Promise<OptimizationResult> {
    return invoke<OptimizationResult>("optimize_scenario", { request });
  },

  getProjectConstraints(projectId: string): Promise<ConstraintStateResponse> {
    return invoke<ConstraintStateResponse>("get_project_constraints", { projectId });
  },

  confirmProjectConstraint(projectId: string, constraint: ProjectConstraint): Promise<unknown> {
    return invoke("confirm_project_constraint", { projectId, constraint });
  },

  revokeProjectConstraint(projectId: string, constraintId: string): Promise<unknown> {
    return invoke("revoke_project_constraint", { projectId, constraintId });
  },

  supersedeProjectConstraint(
    projectId: string,
    constraintId: string,
    replacement: ProjectConstraint
  ): Promise<unknown> {
    return invoke("supersede_project_constraint", { projectId, constraintId, replacement });
  },

  listPendingAiPatches(projectId: string): Promise<PendingAiPatchesResponse> {
    return invoke<PendingAiPatchesResponse>("list_pending_ai_patches", { projectId });
  },

  approveAiPatch(projectId: string, handle: string): Promise<PendingAiPatchView> {
    return invoke<PendingAiPatchView>("approve_ai_patch", { projectId, handle });
  },

  rejectAiPatch(projectId: string, handle: string): Promise<unknown> {
    return invoke("reject_ai_patch", { projectId, handle });
  },

  searchStandards(request: StandardsSearchRequest): Promise<StandardsSearchResponse> {
    return invoke<StandardsSearchResponse>("search_standards", { request });
  },

  resolveRunRuleEvidence(
    projectId: string,
    runId: string,
    ruleId: string
  ): Promise<RunRuleEvidence> {
    return invoke<RunRuleEvidence>("resolve_run_rule_evidence", { projectId, runId, ruleId });
  },

  installSampleStandardsPack(): Promise<StandardsPackStatus> {
    return invoke<StandardsPackStatus>("install_sample_standards_pack");
  },

  listProjectMemory(projectId: string): Promise<ProjectMemoryView> {
    return invoke<ProjectMemoryView>("list_project_memory", { projectId });
  },

  proposeProjectMemory(params: {
    projectId: string;
    scenarioId?: string | null;
    kind: string;
    title: string;
    content: string;
    sourceRef: string;
    scopeJson?: string | null;
  }): Promise<ProjectMemoryItem> {
    return invoke<ProjectMemoryItem>("propose_project_memory", {
      projectId: params.projectId,
      scenarioId: params.scenarioId ?? null,
      kind: params.kind,
      title: params.title,
      content: params.content,
      sourceRef: params.sourceRef,
      scopeJson: params.scopeJson ?? null,
    });
  },

  reviewProjectMemory(params: {
    projectId: string;
    memoryId: string;
    decision: "approved" | "rejected";
    reviewerNote?: string | null;
    constraint?: ProjectConstraint | null;
  }): Promise<unknown> {
    return invoke("review_project_memory", {
      projectId: params.projectId,
      memoryId: params.memoryId,
      decision: params.decision,
      reviewerNote: params.reviewerNote ?? null,
      constraint: params.constraint ?? null,
    });
  },

  listenServerEvent(handler: (event: ServerEventRecord) => void): Promise<UnlistenFn> {
    return listen<ServerEventRecord>("hydro://server-event", (ev) => handler(ev.payload));
  },

  listenServerStatus(handler: (status: ServerConnectionInfo) => void): Promise<UnlistenFn> {
    return listen<ServerConnectionInfo>("hydro://server-status", (ev) => handler(ev.payload));
  },

  async pickInpFile(): Promise<string | null> {
    const selected = await open({
      title: "选择给排水管网模型文件 (.inp)",
      multiple: false,
      directory: false,
      filters: [{ name: "EPANET / SWMM 模型 (.inp)", extensions: ["inp", "INP"] }],
    });
    return typeof selected === "string" ? selected : null;
  },

  async pickReportPath(defaultName: string, format: ExportReportResponse["format"]): Promise<string | null> {
    const selected = await save({
      title: "导出计算书",
      defaultPath: defaultName,
      filters: [{ name: format === "pdf" ? "PDF 计算书" : "Word 计算书", extensions: [format] }],
    });
    return typeof selected === "string" ? selected : null;
  },
};
