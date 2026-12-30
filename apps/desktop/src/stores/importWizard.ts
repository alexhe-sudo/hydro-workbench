/**
 * Phase 0D2 Seven-Step Cleaning Wizard Store.
 *
 * Enforces all P0 interaction guards (`0D2-P0-15`, `0D2-P0-17`, `0D2-P0-19`, `0D2-P0-25`):
 * - Independent `importSessionId + revision + generation` gating (stale responses dropped)
 * - Double-click submit lock (`busy.committing`) preventing duplicate scenarios
 * - Project-switch isolation (`onProjectContextChanged` resets/detaches stale sessions)
 * - Repair failure never mutates last known good snapshot/draft state
 * - Cancel settles all in-flight promises cleanly without hanging UI
 * - Post-commit explicitly binds returned `project_id` / `scenario_id` and delegates auto-solve
 *   strictly through bound target selection (`onCommitBoundScenario`)
 */

import { markRaw, reactive } from "vue";
import { importApi, type ImportApiAdapter } from "../api/import";
import { decodeGeometryBinaryV1, type DecodedGeometryPayload } from "../rendering/geometryBuffers";
import type { DraftViewMode } from "../rendering/ImportOverlayLayer";
import type {
  CrsDefinition,
  DependencyDecision,
  DependencyImpact,
  ExportPreviewResponse,
  GraphIssue,
  ImportCommitResult,
  ImportMappingConfig,
  ImportSessionSummary,
  ImportStep,
  IssuePageResponse,
  LayerSummaryItem,
  ModelKind,
  ObjectRemap,
  RepairAction,
  RepairPreviewResponse,
  SourceSnapshotMeta,
} from "../types/hydrograph";

export const IMPORT_STEPS: Array<{ key: ImportStep; label: string; index: number }> = [
  { key: "sources", label: "① 来源选择", index: 1 },
  { key: "layers", label: "② 图层映射", index: 2 },
  { key: "crs", label: "③ 坐标高程", index: 3 },
  { key: "fields", label: "④ 字段映射", index: 4 },
  { key: "diagnostics", label: "⑤ 规则体检", index: 5 },
  { key: "repairs", label: "⑥ 修复与依赖", index: 6 },
  { key: "export", label: "⑦ 导出与提交", index: 7 },
];

export interface CommitBindingHooks {
  onCommitted?: (result: ImportCommitResult, autoRun: boolean) => Promise<unknown> | void;
}

export interface ImportWizardState {
  open: boolean;
  step: ImportStep;
  generation: number;
  boundProjectId: string | null;
  boundBaseScenarioId: string | null;
  session: ImportSessionSummary | null;
  sources: SourceSnapshotMeta[];
  layers: LayerSummaryItem[];
  availableColumns: string[];
  mapping: ImportMappingConfig;
  crs: CrsDefinition;
  savedMapping: string;
  savedCrs: string;
  issuePage: IssuePageResponse | null;
  issueFilterSeverity: string;
  issueFilterRule: string;
  selectedIssueId: string | null;
  selectedObjectUid: string | null;
  draftGeometry: DecodedGeometryPayload | null;
  analyzedGeometry: DecodedGeometryPayload | null;
  draftViewMode: DraftViewMode;
  repairPreview: RepairPreviewResponse | null;
  remaps: ObjectRemap[];
  dependencyImpacts: DependencyImpact[];
  exportPreview: ExportPreviewResponse | null;
  lastCommitResult: ImportCommitResult | null;
  errorMessage: string | null;
  statusMessage: string | null;
  busy: {
    creating: boolean;
    addingSource: boolean;
    updatingMapping: boolean;
    updatingCrs: boolean;
    analyzing: boolean;
    loadingIssues: boolean;
    loadingGeometry: boolean;
    previewingRepairs: boolean;
    applyingRepairs: boolean;
    undoing: boolean;
    loadingRemaps: boolean;
    reviewingDependencies: boolean;
    previewingExport: boolean;
    committing: boolean;
    cancelling: boolean;
  };
}

function defaultMapping(engine: ModelKind = "Epanet"): ImportMappingConfig {
  return {
    target_engine: engine,
    link_offsets_mode: engine === "Swmm" ? "Depth" : null,
    layers: [],
    fields: {},
    snap_tolerance_m: 0.5,
    label_search_radius_m: 5.0,
    max_length_diff_ratio: 0.15,
  };
}

function defaultCrs(): CrsDefinition {
  return {
    horizontal: { kind: "local_engineering" },
    axis_order: "east_north",
    horizontal_unit: "meters",
    vertical_datum: null,
    vertical_unit: "meters",
    control_points: [],
    max_allowed_rmse_m: 0.5,
    similarity_transform: null,
  };
}

let activeApi: ImportApiAdapter = importApi;
let commitHooks: CommitBindingHooks = {};
let activeCancelControllers = new Set<() => void>();

export function setImportWizardApiForTesting(api: ImportApiAdapter): void {
  activeApi = api;
}

export function setImportWizardCommitHooks(hooks: CommitBindingHooks): void {
  commitHooks = hooks;
}

export const importWizardState = reactive<ImportWizardState>({
  open: false,
  step: "sources",
  generation: 0,
  boundProjectId: null,
  boundBaseScenarioId: null,
  session: null,
  sources: [],
  layers: [],
  availableColumns: [],
  mapping: defaultMapping("Epanet"),
  crs: defaultCrs(),
  savedMapping: "",
  savedCrs: "",
  issuePage: null,
  issueFilterSeverity: "all",
  issueFilterRule: "",
  selectedIssueId: null,
  selectedObjectUid: null,
  draftGeometry: null,
  analyzedGeometry: null,
  draftViewMode: "cleaned",
  repairPreview: null,
  remaps: [],
  dependencyImpacts: [],
  exportPreview: null,
  lastCommitResult: null,
  errorMessage: null,
  statusMessage: null,
  busy: {
    creating: false,
    addingSource: false,
    updatingMapping: false,
    updatingCrs: false,
    analyzing: false,
    loadingIssues: false,
    loadingGeometry: false,
    previewingRepairs: false,
    applyingRepairs: false,
    undoing: false,
    loadingRemaps: false,
    reviewingDependencies: false,
    previewingExport: false,
    committing: false,
    cancelling: false,
  },
});

function settlePendingInFlight(): void {
  const callbacks = Array.from(activeCancelControllers);
  activeCancelControllers.clear();
  for (const cb of callbacks) {
    try {
      cb();
    } catch {
      // ignore
    }
  }
}

function withCancellable<T>(promise: Promise<T>): Promise<{ cancelled: true } | { cancelled: false; value: T }> {
  return new Promise((resolve, reject) => {
    let settled = false;
    const cancel = () => {
      if (settled) return;
      settled = true;
      resolve({ cancelled: true });
    };
    activeCancelControllers.add(cancel);
    promise.then(
      (value) => {
        activeCancelControllers.delete(cancel);
        if (settled) return;
        settled = true;
        resolve({ cancelled: false, value });
      },
      (err) => {
        activeCancelControllers.delete(cancel);
        if (settled) return;
        settled = true;
        reject(err);
      }
    );
  });
}

function isCurrent(gen: number, sessionId: string | null, projectId: string | null): boolean {
  if (importWizardState.generation !== gen) return false;
  if (sessionId !== null && importWizardState.session?.session_id !== sessionId) return false;
  if (importWizardState.boundProjectId !== projectId) return false;
  return true;
}

let repairRequest = 0;
let issueRequest = 0;

export function unsavedConfiguration(): string {
  const s = importWizardState;
  if (!s.session) return "";
  const changes = [];
  if (s.savedMapping !== JSON.stringify(s.mapping)) changes.push("图层与字段映射");
  if (s.savedCrs !== JSON.stringify(s.crs)) changes.push("坐标与高程");
  return changes.join("、");
}

function configurationReady(): boolean {
  const changes = unsavedConfiguration();
  if (!changes) return true;
  importWizardState.errorMessage = `请先保存${changes}，再重新运行体检`;
  return false;
}

function invalidateRepairPreview(): void {
  repairRequest++;
  importWizardState.busy.previewingRepairs = false;
  importWizardState.repairPreview = null;
}

// The server discarded or replaced the snapshot. Never show the prior graph
// or its review decisions as part of the new revision, even if reload fails.
function clearSnapshotViews(keepBaseline = false): void {
  invalidateRepairPreview();
  issueRequest++;
  importWizardState.busy.loadingIssues = false;
  importWizardState.exportPreview = null;
  importWizardState.issuePage = null;
  importWizardState.selectedIssueId = null;
  importWizardState.selectedObjectUid = null;
  importWizardState.draftGeometry = null;
  if (!keepBaseline) {
    importWizardState.analyzedGeometry = null;
    importWizardState.draftViewMode = "cleaned";
  }
  importWizardState.remaps = [];
  importWizardState.dependencyImpacts = [];
}

function resetDraftFields(engine: ModelKind = "Epanet"): void {
  importWizardState.step = "sources";
  importWizardState.session = null;
  importWizardState.sources = [];
  importWizardState.layers = [];
  importWizardState.availableColumns = [];
  importWizardState.mapping = defaultMapping(engine);
  importWizardState.crs = defaultCrs();
  importWizardState.savedMapping = JSON.stringify(importWizardState.mapping);
  importWizardState.savedCrs = JSON.stringify(importWizardState.crs);
  clearSnapshotViews();
  importWizardState.issueFilterSeverity = "all";
  importWizardState.issueFilterRule = "";
  importWizardState.draftViewMode = "cleaned";
  importWizardState.errorMessage = null;
  importWizardState.statusMessage = null;
  for (const key of Object.keys(importWizardState.busy) as Array<keyof ImportWizardState["busy"]>) {
    importWizardState.busy[key] = false;
  }
}

/**
 * Must be called whenever the workbench switches active project (`0D2-P0-19`).
 * Immediately increments generation, settles any in-flight promises, and isolates old draft state.
 */
export function onProjectContextChanged(nextProjectId: string | null): void {
  if (importWizardState.boundProjectId === nextProjectId) return;
  importWizardState.generation += 1;
  settlePendingInFlight();
  importWizardState.boundProjectId = nextProjectId;
  importWizardState.boundBaseScenarioId = null;
  resetDraftFields("Epanet");
  importWizardState.open = false;
}

export function openImportWizard(options: {
  projectId?: string | null;
  baseScenarioId?: string | null;
  targetEngine?: ModelKind;
} = {}): void {
  const engine = options.targetEngine ?? "Epanet";
  const nextProj = options.projectId ?? null;
  const nextBase = options.baseScenarioId ?? null;
  importWizardState.generation += 1;
  settlePendingInFlight();
  importWizardState.boundProjectId = nextProj;
  importWizardState.boundBaseScenarioId = nextBase;
  resetDraftFields(engine);
  importWizardState.open = true;
}

export function setWizardStep(step: ImportStep): void {
  importWizardState.step = step;
}

export async function createImportSession(
  targetEngine: ModelKind,
  projectName?: string
): Promise<boolean> {
  if (importWizardState.busy.creating) return false;
  const gen = ++importWizardState.generation;
  const projId = importWizardState.boundProjectId;
  const baseSid = importWizardState.boundBaseScenarioId;
  importWizardState.busy.creating = true;
  importWizardState.errorMessage = null;
  try {
    const res = await withCancellable(
      activeApi.createImportSession({
        project_id: projId,
        base_scenario_id: baseSid,
        target_engine: targetEngine,
        project_name: projectName ?? null,
      })
    );
    if (res.cancelled || !isCurrent(gen, null, projId)) return false;
    importWizardState.session = res.value;
    importWizardState.sources = res.value.sources ?? [];
    importWizardState.mapping = defaultMapping(targetEngine);
    importWizardState.savedMapping = JSON.stringify(importWizardState.mapping);
    importWizardState.exportPreview = null;
    importWizardState.statusMessage = `已创建导入草稿会话 ${res.value.session_id}（修订 r${res.value.revision}）`;
    return true;
  } catch (err) {
    if (isCurrent(gen, null, projId)) {
      importWizardState.errorMessage = err instanceof Error ? err.message : String(err);
    }
    return false;
  } finally {
    if (importWizardState.generation === gen) {
      importWizardState.busy.creating = false;
    }
  }
}

export async function addSourceFiles(paths: string[]): Promise<boolean> {
  if (!importWizardState.session || paths.length === 0) return false;
  if (importWizardState.busy.addingSource) return false;
  const gen = importWizardState.generation;
  const sessionId = importWizardState.session.session_id;
  const projId = importWizardState.boundProjectId;
  importWizardState.busy.addingSource = true;
  importWizardState.errorMessage = null;
  try {
    let currentRev: number = importWizardState.session.revision;
    for (const p of paths) {
      const res = await withCancellable(
        activeApi.addImportSource({
          session_id: sessionId,
          expected_revision: currentRev,
          path: p,
        })
      );
      if (res.cancelled || !isCurrent(gen, sessionId, projId)) return false;
      importWizardState.session = res.value.session;
      currentRev = res.value.session.revision;
      importWizardState.sources = [...importWizardState.sources, res.value.source];
      clearSnapshotViews();
    }
    await refreshLayers();
    if (isCurrent(gen, sessionId, projId)) {
      importWizardState.statusMessage = `已冻结 ${paths.length} 份工程来源文件`;
    }
    return true;
  } catch (err) {
    if (isCurrent(gen, sessionId, projId)) {
      importWizardState.errorMessage = err instanceof Error ? err.message : String(err);
    }
    return false;
  } finally {
    if (importWizardState.generation === gen) {
      importWizardState.busy.addingSource = false;
    }
  }
}

export async function pickAndAddSourceFiles(): Promise<boolean> {
  const { generation, session, boundProjectId } = importWizardState;
  if (!session) return false;
  const paths = await activeApi.pickSourceFiles();
  if (!isCurrent(generation, session.session_id, boundProjectId) || paths.length === 0) return false;
  return addSourceFiles(paths);
}

export async function refreshLayers(): Promise<boolean> {
  if (!importWizardState.session) return false;
  const gen = importWizardState.generation;
  const sessionId = importWizardState.session.session_id;
  const projId = importWizardState.boundProjectId;
  try {
    const res = await withCancellable(activeApi.listImportLayers(sessionId));
    if (res.cancelled || !isCurrent(gen, sessionId, projId)) return false;
    importWizardState.layers = res.value.layers;
    importWizardState.availableColumns = res.value.columns;
    // Populate initial unmapped rules for newly discovered layers without clobbering user choices
    const existingByLayer = new Map(
      importWizardState.mapping.layers.map((r) => [r.layer_name, r])
    );
    const merged = res.value.layers.map((l) => {
      const prev = existingByLayer.get(l.layer_name);
      if (prev) return prev;
      return {
        layer_name: l.layer_name,
        role: l.suggested_role ?? "unmapped",
        system_tag: null,
        default_material: null,
      };
    });
    importWizardState.mapping.layers = merged;
    return true;
  } catch (err) {
    if (isCurrent(gen, sessionId, projId)) {
      importWizardState.errorMessage = err instanceof Error ? err.message : String(err);
    }
    return false;
  }
}

export async function saveMapping(): Promise<boolean> {
  if (!importWizardState.session || importWizardState.busy.updatingMapping) return false;
  const gen = importWizardState.generation;
  const sessionId = importWizardState.session.session_id;
  const projId = importWizardState.boundProjectId;
  const expectedRevision = importWizardState.session.revision;
  importWizardState.busy.updatingMapping = true;
  const submitted = JSON.stringify(importWizardState.mapping);
  importWizardState.errorMessage = null;
  try {
    const res = await withCancellable(
      activeApi.setImportMapping({
        session_id: sessionId,
        expected_revision: expectedRevision,
        mapping: JSON.parse(submitted),
      })
    );
    if (res.cancelled || !isCurrent(gen, sessionId, projId)) return false;
    importWizardState.session = res.value;
    importWizardState.savedMapping = submitted;
    clearSnapshotViews();
    importWizardState.statusMessage = `图层与字段映射已保存（修订 r${res.value.revision}）`;
    return true;
  } catch (err) {
    if (isCurrent(gen, sessionId, projId)) {
      importWizardState.errorMessage = err instanceof Error ? err.message : String(err);
    }
    return false;
  } finally {
    if (importWizardState.generation === gen) {
      importWizardState.busy.updatingMapping = false;
    }
  }
}

export async function saveCrs(): Promise<boolean> {
  if (!importWizardState.session || importWizardState.busy.updatingCrs) return false;
  const gen = importWizardState.generation;
  const sessionId = importWizardState.session.session_id;
  const projId = importWizardState.boundProjectId;
  const expectedRevision = importWizardState.session.revision;
  importWizardState.busy.updatingCrs = true;
  const submitted = JSON.stringify(importWizardState.crs);
  importWizardState.errorMessage = null;
  try {
    const res = await withCancellable(
      activeApi.setImportCrs({
        session_id: sessionId,
        expected_revision: expectedRevision,
        crs: JSON.parse(submitted),
      })
    );
    if (res.cancelled || !isCurrent(gen, sessionId, projId)) return false;
    importWizardState.session = res.value;
    importWizardState.savedCrs = submitted;
    clearSnapshotViews();
    importWizardState.statusMessage = `坐标与高程方案已更新（修订 r${res.value.revision}）`;
    return true;
  } catch (err) {
    if (isCurrent(gen, sessionId, projId)) {
      importWizardState.errorMessage = err instanceof Error ? err.message : String(err);
    }
    return false;
  } finally {
    if (importWizardState.generation === gen) {
      importWizardState.busy.updatingCrs = false;
    }
  }
}

export async function runAnalyze(): Promise<boolean> {
  if (!importWizardState.session || importWizardState.busy.analyzing || !configurationReady()) return false;
  const gen = importWizardState.generation;
  const sessionId = importWizardState.session.session_id;
  const projId = importWizardState.boundProjectId;
  const expectedRevision = importWizardState.session.revision;
  importWizardState.busy.analyzing = true;
  importWizardState.errorMessage = null;
  try {
    const res = await withCancellable(
      activeApi.analyzeImport({
        session_id: sessionId,
        expected_revision: expectedRevision,
      })
    );
    if (res.cancelled || !isCurrent(gen, sessionId, projId)) return false;
    importWizardState.session = res.value;
    clearSnapshotViews();
    await Promise.all([loadIssues(1), loadDraftGeometry(true), loadRemaps()]);
    if (isCurrent(gen, sessionId, projId)) {
      importWizardState.statusMessage = `体检完成：红 ${res.value.counts.red} / 黄 ${res.value.counts.yellow} / 绿 ${res.value.counts.green}`;
    }
    return true;
  } catch (err) {
    if (isCurrent(gen, sessionId, projId)) {
      importWizardState.errorMessage = err instanceof Error ? err.message : String(err);
    }
    return false;
  } finally {
    if (importWizardState.generation === gen) {
      importWizardState.busy.analyzing = false;
    }
  }
}

export async function loadIssues(page = 1, pageSize = 100): Promise<boolean> {
  if (!importWizardState.session) return false;
  const request = ++issueRequest;
  const gen = importWizardState.generation;
  const sessionId = importWizardState.session.session_id;
  const projId = importWizardState.boundProjectId;
  importWizardState.busy.loadingIssues = true;
  try {
    const res = await withCancellable(
      activeApi.listImportIssues({
        session_id: sessionId,
        severity: importWizardState.issueFilterSeverity === "all" ? null : importWizardState.issueFilterSeverity,
        rule_id: importWizardState.issueFilterRule.trim() || null,
        page,
        page_size: pageSize,
      })
    );
    if (res.cancelled || !isCurrent(gen, sessionId, projId)) return false;
    if (request !== issueRequest || res.value.session_id !== sessionId ||
        res.value.revision !== importWizardState.session?.revision) {
      return false;
    }
    selectIssue(null);
    importWizardState.issuePage = res.value;
    return true;
  } catch (err) {
    if (request === issueRequest && isCurrent(gen, sessionId, projId)) {
      importWizardState.errorMessage = err instanceof Error ? err.message : String(err);
    }
    return false;
  } finally {
    if (request === issueRequest && importWizardState.generation === gen) {
      importWizardState.busy.loadingIssues = false;
    }
  }
}

export async function loadDraftGeometry(asBaseline = false): Promise<boolean> {
  if (!importWizardState.session) return false;
  const gen = importWizardState.generation;
  const sessionId = importWizardState.session.session_id;
  const projId = importWizardState.boundProjectId;
  const snapshotId = importWizardState.session.snapshot_id;
  const revision = importWizardState.session.revision;
  importWizardState.busy.loadingGeometry = true;
  try {
    const res = await withCancellable(activeApi.getImportGeometry(sessionId));
    if (res.cancelled || !isCurrent(gen, sessionId, projId) ||
        importWizardState.session?.snapshot_id !== snapshotId) return false;
    const decoded = markRaw(decodeGeometryBinaryV1(res.value));
    if (decoded.meta.scenario_id !== `import-draft:${sessionId}:r${revision}`) {
      throw new Error("草稿几何与当前导入会话不匹配，请重新加载");
    }
    importWizardState.draftGeometry = decoded;
    if (asBaseline) importWizardState.analyzedGeometry = decoded;
    return true;
  } catch (err) {
    if (isCurrent(gen, sessionId, projId) && importWizardState.session?.snapshot_id === snapshotId) {
      importWizardState.errorMessage = err instanceof Error ? err.message : String(err);
    }
    return false;
  } finally {
    if (importWizardState.generation === gen) {
      importWizardState.busy.loadingGeometry = false;
    }
  }
}

export async function previewRepairs(actions: RepairAction[]): Promise<boolean> {
  if (!configurationReady()) return false;
  if (!importWizardState.session || actions.length === 0 || importWizardState.busy.applyingRepairs) return false;
  invalidateRepairPreview();
  const request = repairRequest;
  const gen = importWizardState.generation;
  const sessionId = importWizardState.session.session_id;
  const projId = importWizardState.boundProjectId;
  const expectedRevision = importWizardState.session.revision;
  importWizardState.busy.previewingRepairs = true;
  importWizardState.errorMessage = null;
  try {
    const res = await withCancellable(
      activeApi.previewImportRepairs({
        session_id: sessionId,
        expected_revision: expectedRevision,
        actions,
      })
    );
    if (res.cancelled || request !== repairRequest || !isCurrent(gen, sessionId, projId) ||
        importWizardState.session?.revision !== expectedRevision) return false;
    const pv = res.value;
    if (pv.session_id !== sessionId || pv.base_revision !== expectedRevision ||
        typeof pv.preview_hash !== "string" || !pv.preview_hash.trim() || !pv.actions?.length) {
      throw new Error("修复预览与当前草稿不匹配或缺少确认凭据，请重新预览");
    }
    importWizardState.repairPreview = pv;
    return true;
  } catch (err) {
    if (request === repairRequest && isCurrent(gen, sessionId, projId)) {
      importWizardState.errorMessage = err instanceof Error ? err.message : String(err);
    }
    return false;
  } finally {
    if (request === repairRequest && importWizardState.generation === gen) {
      importWizardState.busy.previewingRepairs = false;
    }
  }
}

export async function applyRepairs(
  actions?: RepairAction[],
  reason?: string
): Promise<boolean> {
  const frozenPreview = importWizardState.repairPreview;
  if (!configurationReady()) return false;
  if (!importWizardState.session || importWizardState.busy.applyingRepairs) {
    return false;
  }
  // Enforce P0-O: confirmation MUST apply the exact frozen preview actions & revision!
  if (
    !frozenPreview ||
    !frozenPreview.preview_hash?.trim() ||
    frozenPreview.session_id !== importWizardState.session.session_id ||
    frozenPreview.base_revision !== importWizardState.session.revision
  ) {
    importWizardState.errorMessage = "当前修复预览已过期或未生成，请先重新生成修复预览后再确认应用";
    return false;
  }
  const frozenActions = frozenPreview.actions;
  if (!frozenActions || frozenActions.length === 0) {
    importWizardState.errorMessage = "修复预览缺少冻结动作序列，禁止提交";
    return false;
  }
  if (actions && JSON.stringify(actions) !== JSON.stringify(frozenActions)) {
    importWizardState.errorMessage = "拟应用修复动作与已预览动作不一致，已拦截（P0-O）";
    return false;
  }

  const gen = importWizardState.generation;
  const sessionId = importWizardState.session.session_id;
  const projId = importWizardState.boundProjectId;
  const expectedRevision = importWizardState.session.revision;
  importWizardState.busy.applyingRepairs = true;
  importWizardState.errorMessage = null;
  try {
    const res = await withCancellable(
      activeApi.applyImportRepairs({
        session_id: sessionId,
        expected_revision: expectedRevision,
        actions: frozenActions,
        expected_preview_hash: frozenPreview.preview_hash,
        reason: reason ?? null,
      })
    );
    if (res.cancelled || !isCurrent(gen, sessionId, projId)) return false;
    importWizardState.session = res.value;
    clearSnapshotViews(true);
    await Promise.all([loadIssues(1), loadDraftGeometry(), loadRemaps()]);
    if (isCurrent(gen, sessionId, projId)) {
      importWizardState.statusMessage = `已应用 ${frozenActions.length} 项修复（修订 r${res.value.revision}）`;
    }
    return true;
  } catch (err) {
    // Repair failure MUST NOT corrupt confirmed draft snapshot
    if (isCurrent(gen, sessionId, projId)) {
      importWizardState.errorMessage = err instanceof Error ? err.message : String(err);
    }
    return false;
  } finally {
    if (importWizardState.generation === gen) {
      importWizardState.busy.applyingRepairs = false;
    }
  }
}

export async function undoRepair(): Promise<boolean> {
  if (!importWizardState.session || importWizardState.busy.undoing) return false;
  const gen = importWizardState.generation;
  const sessionId = importWizardState.session.session_id;
  const projId = importWizardState.boundProjectId;
  const expectedRevision = importWizardState.session.revision;
  importWizardState.busy.undoing = true;
  importWizardState.errorMessage = null;
  try {
    const res = await withCancellable(
      activeApi.undoImportRepair({
        session_id: sessionId,
        expected_revision: expectedRevision,
      })
    );
    if (res.cancelled || !isCurrent(gen, sessionId, projId)) return false;
    importWizardState.session = res.value;
    clearSnapshotViews(true);
    await Promise.all([loadIssues(1), loadDraftGeometry(), loadRemaps()]);
    if (isCurrent(gen, sessionId, projId)) {
      importWizardState.statusMessage = `已撤销上一修复（修订 r${res.value.revision}）`;
    }
    return true;
  } catch (err) {
    if (isCurrent(gen, sessionId, projId)) {
      importWizardState.errorMessage = err instanceof Error ? err.message : String(err);
    }
    return false;
  } finally {
    if (importWizardState.generation === gen) {
      importWizardState.busy.undoing = false;
    }
  }
}

export async function loadRemaps(): Promise<boolean> {
  if (!importWizardState.session) return false;
  const gen = importWizardState.generation;
  const sessionId = importWizardState.session.session_id;
  const projId = importWizardState.boundProjectId;
  importWizardState.busy.loadingRemaps = true;
  try {
    const res = await withCancellable(activeApi.listImportRemaps(sessionId));
    if (res.cancelled || !isCurrent(gen, sessionId, projId)) return false;
    // Drop stale remap responses from older revisions (`P0-F`)
    if (res.value.session_id !== sessionId || res.value.revision !== importWizardState.session?.revision) {
      return false;
    }
    importWizardState.remaps = res.value.remaps;
    importWizardState.dependencyImpacts = res.value.dependency_impacts;
    return true;
  } catch (err) {
    if (isCurrent(gen, sessionId, projId)) {
      importWizardState.errorMessage = err instanceof Error ? err.message : String(err);
    }
    return false;
  } finally {
    if (importWizardState.generation === gen) {
      importWizardState.busy.loadingRemaps = false;
    }
  }
}

export async function submitDependencyReviews(
  decisions: Array<{
    impact_id: string;
    decision: DependencyDecision;
    replacement_constraint_id?: string | null;
    note?: string | null;
  }>
): Promise<boolean> {
  if (!importWizardState.session || decisions.length === 0 || importWizardState.busy.reviewingDependencies) return false;
  const gen = importWizardState.generation;
  const sessionId = importWizardState.session.session_id;
  const projId = importWizardState.boundProjectId;
  const expectedRevision = importWizardState.session.revision;
  importWizardState.busy.reviewingDependencies = true;
  importWizardState.errorMessage = null;
  try {
    const res = await withCancellable(
      activeApi.reviewImportDependencies({
        session_id: sessionId,
        expected_revision: expectedRevision,
        decisions,
      })
    );
    if (res.cancelled || !isCurrent(gen, sessionId, projId)) return false;
    importWizardState.session = res.value;
    invalidateRepairPreview();
    importWizardState.exportPreview = null;
    importWizardState.dependencyImpacts = [];
    await loadRemaps();
    if (isCurrent(gen, sessionId, projId)) {
      importWizardState.statusMessage = `已确认 ${decisions.length} 项硬约束/规范引用依赖决策`;
    }
    return true;
  } catch (err) {
    if (isCurrent(gen, sessionId, projId)) {
      importWizardState.errorMessage = err instanceof Error ? err.message : String(err);
    }
    return false;
  } finally {
    if (importWizardState.generation === gen) {
      importWizardState.busy.reviewingDependencies = false;
    }
  }
}

export async function previewExport(title?: string): Promise<boolean> {
  if (!configurationReady()) return false;
  if (!importWizardState.session || importWizardState.busy.previewingExport || importWizardState.busy.committing) return false;
  const gen = importWizardState.generation;
  const sessionId = importWizardState.session.session_id;
  const projId = importWizardState.boundProjectId;
  const expectedRevision = importWizardState.session.revision;
  importWizardState.busy.previewingExport = true;
  importWizardState.exportPreview = null;
  importWizardState.errorMessage = null;
  try {
    const res = await withCancellable(
      activeApi.previewImportExport({
        session_id: sessionId,
        expected_revision: expectedRevision,
        title: title ?? null,
      })
    );
    if (res.cancelled || !isCurrent(gen, sessionId, projId)) return false;
    const preview = res.value;
    // Freezing is a CAS write. Commit and subsequent previews must use its new revision.
    if (importWizardState.session?.revision !== expectedRevision || preview.session_id !== sessionId ||
        preview.revision !== expectedRevision + 1 || !preview.preview_token?.trim()) {
      throw new Error("导出预览与当前草稿修订不匹配，请重新核对草稿");
    }
    invalidateRepairPreview();
    importWizardState.session = {
      ...importWizardState.session,
      revision: preview.revision,
      status: "previewed",
      export_token_valid: true,
      readiness: preview.readiness,
    };
    importWizardState.exportPreview = preview;
    importWizardState.statusMessage = `已冻结导出预览（INP 摘要 ${res.value.inp_hash.slice(0, 18)}…）`;
    return true;
  } catch (err) {
    if (isCurrent(gen, sessionId, projId)) {
      importWizardState.errorMessage = err instanceof Error ? err.message : String(err);
    }
    return false;
  } finally {
    if (importWizardState.generation === gen) {
      importWizardState.busy.previewingExport = false;
    }
  }
}

export async function commitImport(params: {
  projectName?: string;
  scenarioName?: string;
  scenarioType?: string;
  notes?: string;
  autoRun?: boolean;
}): Promise<ImportCommitResult | null> {
  if (
    !configurationReady() ||
    !importWizardState.session ||
    !importWizardState.exportPreview ||
    importWizardState.exportPreview.session_id !== importWizardState.session.session_id ||
    importWizardState.exportPreview.revision !== importWizardState.session.revision ||
    importWizardState.busy.previewingExport ||
    importWizardState.busy.committing
  ) {
    return null;
  }
  const gen = importWizardState.generation;
  const sessionId = importWizardState.session.session_id;
  const projId = importWizardState.boundProjectId;
  const expectedRevision = importWizardState.session.revision;
  const previewToken = importWizardState.exportPreview.preview_token;

  // Double-submit lock
  importWizardState.busy.committing = true;
  importWizardState.errorMessage = null;
  try {
    const res = await withCancellable(
      activeApi.commitImport({
        session_id: sessionId,
        expected_revision: expectedRevision,
        preview_token: previewToken,
        project_name: params.projectName ?? null,
        scenario_name: params.scenarioName ?? null,
        scenario_type: params.scenarioType ?? "Normal",
        notes: params.notes ?? null,
      })
    );
    if (res.cancelled || !isCurrent(gen, sessionId, projId)) return null;
    const committed = res.value;
    importWizardState.exportPreview = null;
    importWizardState.lastCommitResult = committed;
    importWizardState.statusMessage = `已提交正式工况 ${committed.scenario_id}（对象 ${committed.object_count} 个）`;
    importWizardState.open = false;
    if (commitHooks.onCommitted) {
      await commitHooks.onCommitted(committed, Boolean(params.autoRun));
    }
    return committed;
  } catch (err) {
    if (isCurrent(gen, sessionId, projId)) {
      importWizardState.errorMessage = err instanceof Error ? err.message : String(err);
    }
    return null;
  } finally {
    if (importWizardState.generation === gen) {
      importWizardState.busy.committing = false;
    }
  }
}

export async function cancelImportSession(): Promise<boolean> {
  const sessionId = importWizardState.session?.session_id ?? null;
  const gen = ++importWizardState.generation;
  settlePendingInFlight();
  importWizardState.busy.cancelling = true;
  try {
    if (sessionId) {
      await activeApi.cancelImport(sessionId);
    }
  } catch {
    // best-effort cancel
  } finally {
    if (importWizardState.generation === gen) {
      resetDraftFields("Epanet");
      importWizardState.open = false;
    }
  }
  return true;
}

export function selectIssue(issue: GraphIssue | null): void {
  const nextId = issue?.issue_id ?? null;
  if (importWizardState.selectedIssueId !== nextId) {
    // Switching selected issue MUST invalidate unapplied single-item repair preview (`P0-O`)
    invalidateRepairPreview();
  }
  importWizardState.selectedIssueId = nextId;
  importWizardState.selectedObjectUid = issue?.object_uids[0] ?? null;
}
