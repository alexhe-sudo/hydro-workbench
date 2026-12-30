import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import type {
  CrsDefinition,
  DependencyDecision,
  ExportPreviewResponse,
  ImportCommitResult,
  ImportMappingConfig,
  ImportSessionSummary,
  IssuePageResponse,
  LayerSummaryItem,
  ModelKind,
  RemapReviewResponse,
  RepairAction,
  RepairPreviewResponse,
  SourceSnapshotMeta,
} from "../types/hydrograph";

export interface ImportApiAdapter {
  createImportSession(params: {
    project_id?: string | null;
    base_scenario_id?: string | null;
    target_engine: ModelKind;
    project_name?: string | null;
  }): Promise<ImportSessionSummary>;
  addImportSource(params: {
    session_id: string;
    expected_revision: number;
    path: string;
    kind_hint?: string | null;
  }): Promise<{ session: ImportSessionSummary; source: SourceSnapshotMeta }>;
  getImportStatus(sessionId: string): Promise<ImportSessionSummary>;
  listImportLayers(sessionId: string): Promise<{
    session_id: string;
    revision: number;
    layers: LayerSummaryItem[];
    columns: string[];
  }>;
  setImportMapping(params: {
    session_id: string;
    expected_revision: number;
    mapping: ImportMappingConfig;
  }): Promise<ImportSessionSummary>;
  setImportCrs(params: {
    session_id: string;
    expected_revision: number;
    crs: CrsDefinition;
  }): Promise<ImportSessionSummary>;
  analyzeImport(params: {
    session_id: string;
    expected_revision: number;
  }): Promise<ImportSessionSummary>;
  listImportIssues(params: {
    session_id: string;
    severity?: string | null;
    rule_id?: string | null;
    page?: number;
    page_size?: number;
  }): Promise<IssuePageResponse>;
  getImportGeometry(sessionId: string): Promise<ArrayBuffer>;
  previewImportRepairs(params: {
    session_id: string;
    expected_revision: number;
    actions: RepairAction[];
  }): Promise<RepairPreviewResponse>;
  applyImportRepairs(params: {
    session_id: string;
    expected_revision: number;
    actions: RepairAction[];
    expected_preview_hash: string;
    reason?: string | null;
  }): Promise<ImportSessionSummary>;
  undoImportRepair(params: {
    session_id: string;
    expected_revision: number;
  }): Promise<ImportSessionSummary>;
  listImportRemaps(sessionId: string): Promise<RemapReviewResponse>;
  reviewImportDependencies(params: {
    session_id: string;
    expected_revision: number;
    decisions: Array<{
      impact_id: string;
      decision: DependencyDecision;
      replacement_constraint_id?: string | null;
      note?: string | null;
    }>;
  }): Promise<ImportSessionSummary>;
  previewImportExport(params: {
    session_id: string;
    expected_revision: number;
    title?: string | null;
  }): Promise<ExportPreviewResponse>;
  commitImport(params: {
    session_id: string;
    expected_revision: number;
    preview_token: string;
    project_name?: string | null;
    scenario_name?: string | null;
    scenario_type?: string | null;
    notes?: string | null;
  }): Promise<ImportCommitResult>;
  cancelImport(sessionId: string): Promise<{ cancelled: boolean }>;
  pickSourceFiles(): Promise<string[]>;
}

export const importApi: ImportApiAdapter = {
  createImportSession(params) {
    return invoke<ImportSessionSummary>("create_import_session", {
      projectId: params.project_id ?? null,
      baseScenarioId: params.base_scenario_id ?? null,
      targetEngine: params.target_engine,
      projectName: params.project_name ?? null,
    });
  },

  addImportSource(params) {
    return invoke<{ session: ImportSessionSummary; source: SourceSnapshotMeta }>(
      "add_import_source",
      {
        sessionId: params.session_id,
        expectedRevision: params.expected_revision,
        path: params.path,
        kindHint: params.kind_hint ?? null,
      }
    );
  },

  getImportStatus(sessionId) {
    return invoke<ImportSessionSummary>("get_import_status", { sessionId });
  },

  listImportLayers(sessionId) {
    return invoke("list_import_layers", { sessionId });
  },

  setImportMapping(params) {
    return invoke<ImportSessionSummary>("set_import_mapping", {
      sessionId: params.session_id,
      expectedRevision: params.expected_revision,
      mapping: params.mapping,
    });
  },

  setImportCrs(params) {
    return invoke<ImportSessionSummary>("set_import_crs", {
      sessionId: params.session_id,
      expectedRevision: params.expected_revision,
      crs: params.crs,
    });
  },

  analyzeImport(params) {
    return invoke<ImportSessionSummary>("analyze_import", {
      sessionId: params.session_id,
      expectedRevision: params.expected_revision,
    });
  },

  listImportIssues(params) {
    return invoke<IssuePageResponse>("list_import_issues", {
      sessionId: params.session_id,
      severity: params.severity ?? null,
      ruleId: params.rule_id ?? null,
      page: params.page ?? 1,
      pageSize: params.page_size ?? 100,
    });
  },

  async getImportGeometry(sessionId) {
    const raw = await invoke<ArrayBuffer>("get_import_geometry", { sessionId });
    if (!(raw instanceof ArrayBuffer)) {
      throw new Error(`get_import_geometry expected ArrayBuffer, got ${typeof raw}`);
    }
    return raw;
  },

  previewImportRepairs(params) {
    return invoke<RepairPreviewResponse>("preview_import_repairs", {
      sessionId: params.session_id,
      expectedRevision: params.expected_revision,
      actions: params.actions,
    });
  },

  applyImportRepairs(params) {
    return invoke<ImportSessionSummary>("apply_import_repairs", {
      sessionId: params.session_id,
      expectedRevision: params.expected_revision,
      actions: params.actions,
      expectedPreviewHash: params.expected_preview_hash,
      reason: params.reason ?? null,
    });
  },

  undoImportRepair(params) {
    return invoke<ImportSessionSummary>("undo_import_repair", {
      sessionId: params.session_id,
      expectedRevision: params.expected_revision,
    });
  },

  listImportRemaps(sessionId) {
    return invoke<RemapReviewResponse>("list_import_remaps", { sessionId });
  },

  reviewImportDependencies(params) {
    return invoke<ImportSessionSummary>("review_import_dependencies", {
      sessionId: params.session_id,
      expectedRevision: params.expected_revision,
      decisions: params.decisions,
    });
  },

  previewImportExport(params) {
    return invoke<ExportPreviewResponse>("preview_import_export", {
      sessionId: params.session_id,
      expectedRevision: params.expected_revision,
      title: params.title ?? null,
    });
  },

  commitImport(params) {
    return invoke<ImportCommitResult>("commit_import", {
      sessionId: params.session_id,
      expectedRevision: params.expected_revision,
      previewToken: params.preview_token,
      projectName: params.project_name ?? null,
      scenarioName: params.scenario_name ?? null,
      scenarioType: params.scenario_type ?? null,
      notes: params.notes ?? null,
    });
  },

  cancelImport(sessionId) {
    return invoke<{ cancelled: boolean }>("cancel_import", { sessionId });
  },

  async pickSourceFiles(): Promise<string[]> {
    const selected = await open({
      multiple: true,
      filters: [
        {
          name: "工程底图与管网台账",
          extensions: ["dxf", "xlsx", "csv", "geojson", "json"],
        },
      ],
    });
    if (!selected) return [];
    return Array.isArray(selected) ? selected : [selected];
  },
};
