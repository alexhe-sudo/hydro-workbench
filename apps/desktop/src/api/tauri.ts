import { invoke } from "@tauri-apps/api/core";
import { open, save } from "@tauri-apps/plugin-dialog";
import type {
  BootstrapInfo,
  CostEstimate,
  ExportReportResponse,
  PatchPlan,
  PatchPreview,
  PatchPreviewWithCost,
  ProjectRecord,
  ReportPreviewPayload,
  RunResult,
  RunScenarioRequest,
  ScenarioComparison,
  ScenarioNetworkView,
  ScenarioRecord,
  ScenarioTreeNode,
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

  runScenario(scenarioId: string, request: RunScenarioRequest): Promise<RunResult> {
    return invoke<RunResult>("run_scenario", { scenarioId, request });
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

  exportReportDocx(params: {
    targetScenarioId: string;
    baseScenarioId?: string | null;
    reportTitle?: string | null;
    authorNote?: string | null;
    defaultSeries?: string | null;
    outputPath?: string | null;
  }): Promise<ExportReportResponse> {
    return invoke<ExportReportResponse>("export_report_docx", {
      targetScenarioId: params.targetScenarioId,
      baseScenarioId: params.baseScenarioId ?? null,
      reportTitle: params.reportTitle ?? null,
      authorNote: params.authorNote ?? null,
      defaultSeries: params.defaultSeries ?? null,
      outputPath: params.outputPath ?? null,
    });
  },

  openPathInExplorer(path: string): Promise<void> {
    return invoke<void>("open_path_in_explorer", { path });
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

  async pickSaveDocxPath(defaultName: string): Promise<string | null> {
    const selected = await save({
      title: "导出可编辑 Word 计算书 (.docx)",
      defaultPath: defaultName,
      filters: [{ name: "Word 计算书 (.docx)", extensions: ["docx"] }],
    });
    return typeof selected === "string" ? selected : null;
  },
};
