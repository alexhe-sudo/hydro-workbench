import { reactive, computed, watch } from "vue";
import { hydroApi, isTauriRuntime } from "../api/tauri";
import type {
  BootstrapInfo,
  CostEstimate,
  EvaluationReport,
  ExportReportResponse,
  MapColorMode,
  ModelCapabilities,
  PatchPlan,
  PatchPreviewWithCost,
  PdaConfig,
  ProjectRecord,
  ReportPreviewPayload,
  RunScenarioRequest,
  ScenarioComparison,
  ScenarioNetworkView,
  ScenarioTreeNode,
} from "../types/hydro";

export interface ToastMessage {
  id: number;
  tone: "ok" | "warn" | "err" | "info";
  text: string;
}

function findNodeInTree(nodes: ScenarioTreeNode[], scenarioId: string): ScenarioTreeNode | null {
  for (const node of nodes) {
    if (node.scenario.scenario_id === scenarioId) return node;
    const found = findNodeInTree(node.children, scenarioId);
    if (found) return found;
  }
  return null;
}

function flattenTree(nodes: ScenarioTreeNode[]): ScenarioTreeNode[] {
  const out: ScenarioTreeNode[] = [];
  const walk = (list: ScenarioTreeNode[]) => {
    for (const n of list) {
      out.push(n);
      walk(n.children);
    }
  };
  walk(nodes);
  return out;
}

let toastSeq = 1;
let projectReqSeq = 0;
let scenarioReqSeq = 0;
let comparisonReqSeq = 0;
let reportReqSeq = 0;
let patchReqSeq = 0;
let loadingCount = 0;

function beginLoading(): void {
  loadingCount += 1;
  workbenchState.busy.loading = true;
}

function endLoading(): void {
  loadingCount = Math.max(0, loadingCount - 1);
  workbenchState.busy.loading = loadingCount > 0;
}

export const workbenchState = reactive({
  initialized: false,
  tauriAvailable: isTauriRuntime(),
  bootstrap: null as BootstrapInfo | null,
  projects: [] as ProjectRecord[],
  activeProjectId: null as string | null,
  scenarioTree: [] as ScenarioTreeNode[],
  activeScenarioId: null as string | null,
  baseScenarioId: null as string | null,

  networkView: null as ScenarioNetworkView | null,
  activeCost: null as CostEstimate | null,
  comparison: null as ScenarioComparison | null,
  reportPreview: null as ReportPreviewPayload | null,
  lastExport: null as ExportReportResponse | null,

  // Map selection & visualization
  colorMode: "pressure" as MapColorMode,
  interactionMode: "select" as "select" | "box",
  selectedNodeIds: [] as string[],
  selectedLinkIds: [] as string[],

  // Patch workflow
  activePatchPlan: null as PatchPlan | null,
  activePatchPreview: null as PatchPreviewWithCost | null,

  // Run configuration (default conservative capabilities to prevent false PASS)
  runConfig: {
    usePda: false,
    pda: {
      minimum_pressure: 0.0,
      required_pressure: 14.0,
      pressure_exponent: 0.5,
      pressure_unit: "Meters",
    } as PdaConfig,
    capabilities: {
      has_1d_network: true,
      has_surface_2d_coupling: false,
      is_calibrated: false,
      water_quality_enabled: false,
      has_ground_elevation_data: false,
      accident_baseline_demand_m3s: null,
    } as ModelCapabilities,
    defaultSeries: "" as string,
    forceRerun: false,
  },

  // UI layout & busy flags
  rightTab: "audit" as "audit" | "patch" | "cost",
  bottomOpen: false,
  bottomTab: "comparison" as "comparison" | "report",
  importModalOpen: false,
  exportModalOpen: false,

  busy: {
    loading: false,
    running: false,
    previewingPatch: false,
    branching: false,
    comparing: false,
    previewingReport: false,
    exportingReport: false,
  },

  toasts: [] as ToastMessage[],
});

export const activeProject = computed(
  () => workbenchState.projects.find((p) => p.project_id === workbenchState.activeProjectId) ?? null
);

export const activeTreeNode = computed<ScenarioTreeNode | null>(() =>
  workbenchState.activeScenarioId
    ? findNodeInTree(workbenchState.scenarioTree, workbenchState.activeScenarioId)
    : null
);

export const activeEvaluation = computed<EvaluationReport | null>(
  () => activeTreeNode.value?.latest_evaluation ?? null
);

export const allScenarioNodes = computed<ScenarioTreeNode[]>(() =>
  flattenTree(workbenchState.scenarioTree)
);

export function pushToast(tone: ToastMessage["tone"], text: string, durationMs = 4600): void {
  const id = toastSeq++;
  workbenchState.toasts.push({ id, tone, text });
  window.setTimeout(() => {
    const idx = workbenchState.toasts.findIndex((t) => t.id === id);
    if (idx >= 0) workbenchState.toasts.splice(idx, 1);
  }, durationMs);
}

export function clearSelection(): void {
  workbenchState.selectedNodeIds = [];
  workbenchState.selectedLinkIds = [];
}

export function setSelection(nodeIds: string[], linkIds: string[]): void {
  workbenchState.selectedNodeIds = Array.from(new Set(nodeIds));
  workbenchState.selectedLinkIds = Array.from(new Set(linkIds));
  workbenchState.activePatchPreview = null;
}

export async function initializeWorkbench(): Promise<void> {
  if (!workbenchState.tauriAvailable) {
    workbenchState.initialized = true;
    return;
  }
  beginLoading();
  try {
    workbenchState.bootstrap = await hydroApi.getBootstrapInfo();
    workbenchState.projects = await hydroApi.listProjects();
    if (workbenchState.projects.length > 0) {
      const latest = workbenchState.projects[workbenchState.projects.length - 1];
      await selectProject(latest.project_id);
    }
  } catch (err) {
    pushToast("err", `初始化工作台失败：${String(err)}`, 7000);
  } finally {
    endLoading();
    workbenchState.initialized = true;
  }
}

export async function selectProject(projectId: string, preferredScenarioId?: string): Promise<void> {
  const token = ++projectReqSeq;
  const prevProjectId = workbenchState.activeProjectId;
  workbenchState.activeProjectId = projectId;
  workbenchState.baseScenarioId = null;
  workbenchState.comparison = null;
  workbenchState.reportPreview = null;
  workbenchState.lastExport = null;
  clearSelection();
  workbenchState.activePatchPlan = null;
  workbenchState.activePatchPreview = null;

  beginLoading();
  try {
    const tree = await hydroApi.listScenarioTree(projectId);
    if (token !== projectReqSeq || workbenchState.activeProjectId !== projectId) {
      return;
    }
    workbenchState.scenarioTree = tree;

    const flat = flattenTree(tree);
    const targetId =
      preferredScenarioId && flat.some((n) => n.scenario.scenario_id === preferredScenarioId)
        ? preferredScenarioId
        : flat[0]?.scenario.scenario_id ?? null;

    // 默认把根节点记作对比基准（当存在多工况时可一键对比）
    if (tree[0]) {
      workbenchState.baseScenarioId = tree[0].scenario.scenario_id;
    }

    if (targetId) {
      await selectScenario(targetId);
    } else {
      workbenchState.activeScenarioId = null;
      workbenchState.networkView = null;
      workbenchState.activeCost = null;
    }
  } catch (err) {
    if (token === projectReqSeq) {
      workbenchState.activeProjectId = prevProjectId;
      pushToast("err", `切换项目失败：${String(err)}`, 6000);
    }
  } finally {
    endLoading();
  }
}

export async function selectScenario(scenarioId: string): Promise<void> {
  const token = ++scenarioReqSeq;
  const prevScenarioId = workbenchState.activeScenarioId;
  workbenchState.activeScenarioId = scenarioId;
  workbenchState.activePatchPlan = null;
  workbenchState.activePatchPreview = null;
  workbenchState.reportPreview = null;
  workbenchState.lastExport = null;
  clearSelection();

  beginLoading();
  try {
    const [view, cost] = await Promise.all([
      hydroApi.getScenarioNetworkView(scenarioId),
      hydroApi.getScenarioCost(scenarioId, workbenchState.runConfig.defaultSeries || null),
    ]);
    if (token !== scenarioReqSeq || workbenchState.activeScenarioId !== scenarioId) {
      return;
    }
    workbenchState.networkView = view;
    workbenchState.activeCost = cost;
    // 自动按学科匹配默认着色指标
    if (view.engine === "swmm" && workbenchState.colorMode === "pressure") {
      workbenchState.colorMode = "fill_ratio";
    } else if (view.engine === "epanet" && workbenchState.colorMode === "fill_ratio") {
      workbenchState.colorMode = "pressure";
    }
    if (
      workbenchState.baseScenarioId &&
      workbenchState.baseScenarioId !== scenarioId
    ) {
      await refreshComparison();
    } else {
      workbenchState.comparison = null;
    }
  } catch (err) {
    if (token === scenarioReqSeq) {
      workbenchState.activeScenarioId = prevScenarioId;
      pushToast("err", `加载工况视图失败：${String(err)}`, 6000);
    }
  } finally {
    endLoading();
  }
}

export async function importProject(params: {
  name: string;
  inpPath: string;
  scenarioType: string;
  notes?: string;
}): Promise<boolean> {
  beginLoading();
  try {
    const res = await hydroApi.createProjectFromInp(params);
    workbenchState.projects = await hydroApi.listProjects();
    await selectProject(res.project.project_id, res.root_scenario.scenario_id);
    pushToast("ok", `已导入项目「${res.project.name}」（${res.project.engine.toUpperCase()}）`);
    return true;
  } catch (err) {
    pushToast("err", `导入模型失败：${String(err)}`, 7000);
    return false;
  } finally {
    endLoading();
  }
}

export async function runActiveScenario(): Promise<void> {
  const scenarioId = workbenchState.activeScenarioId;
  const projectId = workbenchState.activeProjectId;
  if (!scenarioId || !projectId) return;

  workbenchState.busy.running = true;
  try {
    const req: RunScenarioRequest = {
      pda:
        workbenchState.networkView?.engine === "epanet" && workbenchState.runConfig.usePda
          ? { ...workbenchState.runConfig.pda }
          : null,
      capabilities: { ...workbenchState.runConfig.capabilities },
      default_series: workbenchState.runConfig.defaultSeries || null,
      force_rerun: workbenchState.runConfig.forceRerun,
    };
    const res = await hydroApi.runScenario(scenarioId, req);

    // 仅在仍处于同一项目时刷新工况树，防止切换项目后旧求解覆写当前状态
    if (workbenchState.activeProjectId === projectId) {
      workbenchState.scenarioTree = await hydroApi.listScenarioTree(projectId);
    }
    // 仅在仍停留在同一工况时更新地图视图、造价与面板
    if (workbenchState.activeScenarioId === scenarioId) {
      const updatedView = await hydroApi.getScenarioNetworkView(scenarioId);
      if (workbenchState.activeScenarioId === scenarioId) {
        workbenchState.networkView = updatedView;
        workbenchState.activeCost = res.cost;
        workbenchState.reportPreview = null;
        workbenchState.rightTab = "audit";
      }
      if (workbenchState.baseScenarioId && workbenchState.baseScenarioId !== scenarioId) {
        await refreshComparison();
      }
    }

    const comp = res.evaluation.compliance.status;
    const exec = res.evaluation.execution.status;
    if (exec !== "Success") {
      pushToast("err", `求解未成功（${exec}）：${res.run.error_message ?? "请查看四轴审计详情"}`, 7000);
    } else if (comp === "Violation") {
      pushToast("warn", "求解完成，但存在工程合规违规项（详见右侧四轴审计看板）", 6000);
    } else if (comp === "Unknown") {
      pushToast("warn", "求解完成，部分规范因能力/数据边界为 UNKNOWN（已拒绝给出虚假通过）", 6000);
    } else {
      pushToast("ok", `求解完成，Run ID: ${res.run.run_id}`);
    }
  } catch (err) {
    pushToast("err", `调用求解器失败：${String(err)}`, 7000);
  } finally {
    workbenchState.busy.running = false;
  }
}

export async function previewPatchPlan(plan: PatchPlan): Promise<PatchPreviewWithCost | null> {
  const scenarioId = workbenchState.activeScenarioId;
  if (!scenarioId) return null;
  const token = ++patchReqSeq;
  workbenchState.busy.previewingPatch = true;
  try {
    const res = await hydroApi.previewScenarioPatch({
      parentScenarioId: scenarioId,
      plan,
      defaultSeries: workbenchState.runConfig.defaultSeries || null,
    });
    if (token !== patchReqSeq || workbenchState.activeScenarioId !== scenarioId) {
      return null;
    }
    workbenchState.activePatchPlan = plan;
    workbenchState.activePatchPreview = res;
    pushToast(
      "info",
      `Patch 预览已冻结：命中 ${res.preview.resolved_element_ids.length} 个构件，共 ${res.preview.diffs.length} 处原文变更`
    );
    return res;
  } catch (err) {
    if (token === patchReqSeq) {
      pushToast("err", `Patch 预览失败：${String(err)}`, 7000);
    }
    return null;
  } finally {
    if (token === patchReqSeq) {
      workbenchState.busy.previewingPatch = false;
    }
  }
}

export async function commitPatchBranch(params: {
  name: string;
  scenarioType: string;
  notes: string;
  autoRun?: boolean;
}): Promise<boolean> {
  const parentId = workbenchState.activeScenarioId;
  const projectId = workbenchState.activeProjectId;
  const plan = workbenchState.activePatchPlan;
  const preview = workbenchState.activePatchPreview?.preview;
  if (!parentId || !projectId || !plan || !preview) {
    pushToast("warn", "请先生成并审阅冻结的 Patch 预览后再分叉提交");
    return false;
  }
  if (preview.diagnostics.some((d) => d.severity === "HardBlock")) {
    pushToast("err", "当前 Patch 预览包含硬性阻断（HardBlock），请先修正参数再提交");
    return false;
  }
  workbenchState.busy.branching = true;
  try {
    const created = await hydroApi.branchScenario({
      parentScenarioId: parentId,
      name: params.name,
      scenarioType: params.scenarioType,
      plan,
      preview,
      notes: params.notes,
    });
    if (workbenchState.activeProjectId === projectId) {
      workbenchState.scenarioTree = await hydroApi.listScenarioTree(projectId);
      // 自动把原父工况设为基准对比工况，方便分叉后立即对比
      workbenchState.baseScenarioId = parentId;
      await selectScenario(created.scenario_id);
      pushToast("ok", `已创建子工况「${created.name}」`);
      if (params.autoRun) {
        await runActiveScenario();
      }
    }
    return true;
  } catch (err) {
    pushToast("err", `分叉工况失败：${String(err)}`, 7000);
    return false;
  } finally {
    workbenchState.busy.branching = false;
  }
}

export async function setBaseScenarioForCompare(scenarioId: string | null): Promise<void> {
  workbenchState.baseScenarioId = scenarioId;
  workbenchState.reportPreview = null;
  if (
    scenarioId &&
    workbenchState.activeScenarioId &&
    scenarioId !== workbenchState.activeScenarioId
  ) {
    await refreshComparison();
    workbenchState.bottomOpen = true;
    workbenchState.bottomTab = "comparison";
  } else {
    workbenchState.comparison = null;
  }
}

export async function refreshComparison(): Promise<void> {
  const baseId = workbenchState.baseScenarioId;
  const targetId = workbenchState.activeScenarioId;
  if (!baseId || !targetId || baseId === targetId) {
    workbenchState.comparison = null;
    return;
  }
  const token = ++comparisonReqSeq;
  workbenchState.busy.comparing = true;
  try {
    const res = await hydroApi.compareScenarios({
      baseScenarioId: baseId,
      targetScenarioId: targetId,
      defaultSeries: workbenchState.runConfig.defaultSeries || null,
    });
    if (
      token !== comparisonReqSeq ||
      workbenchState.baseScenarioId !== baseId ||
      workbenchState.activeScenarioId !== targetId
    ) {
      return;
    }
    workbenchState.comparison = res;
  } catch (err) {
    if (token === comparisonReqSeq) {
      workbenchState.comparison = null;
      pushToast("err", `工况对比计算失败：${String(err)}`, 6000);
    }
  } finally {
    if (token === comparisonReqSeq) {
      workbenchState.busy.comparing = false;
    }
  }
}

export async function loadReportPreview(params?: {
  reportTitle?: string;
  authorNote?: string;
}): Promise<boolean> {
  const scenarioId = workbenchState.activeScenarioId;
  if (!scenarioId) return false;
  const baseId =
    workbenchState.baseScenarioId && workbenchState.baseScenarioId !== scenarioId
      ? workbenchState.baseScenarioId
      : null;
  const token = ++reportReqSeq;
  workbenchState.busy.previewingReport = true;
  try {
    const res = await hydroApi.previewReport({
      targetScenarioId: scenarioId,
      baseScenarioId: baseId,
      reportTitle: params?.reportTitle ?? null,
      authorNote: params?.authorNote ?? null,
      defaultSeries: workbenchState.runConfig.defaultSeries || null,
    });
    if (token !== reportReqSeq || workbenchState.activeScenarioId !== scenarioId) {
      return false;
    }
    workbenchState.reportPreview = res;
    workbenchState.bottomOpen = true;
    workbenchState.bottomTab = "report";
    return true;
  } catch (err) {
    if (token === reportReqSeq) {
      pushToast("err", `生成报告预览失败：${String(err)}`, 7000);
    }
    return false;
  } finally {
    if (token === reportReqSeq) {
      workbenchState.busy.previewingReport = false;
    }
  }
}

export async function exportWordReport(params: {
  reportTitle?: string;
  authorNote?: string;
  outputPath?: string | null;
}): Promise<ExportReportResponse | null> {
  const scenarioId = workbenchState.activeScenarioId;
  if (!scenarioId) return null;
  const baseId =
    workbenchState.baseScenarioId && workbenchState.baseScenarioId !== scenarioId
      ? workbenchState.baseScenarioId
      : null;
  workbenchState.busy.exportingReport = true;
  try {
    const res = await hydroApi.exportReportDocx({
      targetScenarioId: scenarioId,
      baseScenarioId: baseId,
      reportTitle: params.reportTitle ?? null,
      authorNote: params.authorNote ?? null,
      defaultSeries: workbenchState.runConfig.defaultSeries || null,
      outputPath: params.outputPath ?? null,
    });
    if (workbenchState.activeScenarioId === scenarioId) {
      workbenchState.lastExport = res;
    }
    pushToast("ok", `Word 计算书导出成功：${res.docx_path}`, 7000);
    return res;
  } catch (err) {
    pushToast("err", `导出 Word 计算书失败：${String(err)}`, 7000);
    return null;
  } finally {
    workbenchState.busy.exportingReport = false;
  }
}

// 当顶部默认计价管材系列变更时，同步刷新造价/对比并失效过时的 Patch 与报告预览
watch(
  () => workbenchState.runConfig.defaultSeries,
  async () => {
    const scenarioId = workbenchState.activeScenarioId;
    if (!scenarioId || !workbenchState.tauriAvailable) return;
    workbenchState.activePatchPreview = null;
    workbenchState.reportPreview = null;
    try {
      const cost = await hydroApi.getScenarioCost(
        scenarioId,
        workbenchState.runConfig.defaultSeries || null
      );
      if (workbenchState.activeScenarioId === scenarioId) {
        workbenchState.activeCost = cost;
      }
      if (workbenchState.baseScenarioId && workbenchState.baseScenarioId !== scenarioId) {
        await refreshComparison();
      }
    } catch (err) {
      pushToast("err", `刷新管材造价失败：${String(err)}`, 5000);
    }
  }
);
