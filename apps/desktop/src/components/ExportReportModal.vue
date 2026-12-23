<script setup lang="ts">
import { ref, computed, watch } from "vue";
import { X, FileText, FolderSearch, CheckCircle2, Loader2, Eye } from "lucide-vue-next";
import {
  workbenchState,
  activeProject,
  activeTreeNode,
  allScenarioNodes,
  exportWordReport,
  loadReportPreview,
  pushToast,
} from "../stores/workbench";
import { hydroApi } from "../api/tauri";

const reportTitle = ref("");
const authorNote = ref("");
const outputPath = ref("");

const baseNode = computed(() =>
  workbenchState.baseScenarioId && workbenchState.baseScenarioId !== workbenchState.activeScenarioId
    ? allScenarioNodes.value.find((n) => n.scenario.scenario_id === workbenchState.baseScenarioId) ?? null
    : null
);

watch(
  () => workbenchState.exportModalOpen,
  (open) => {
    if (open && activeProject.value && activeTreeNode.value) {
      reportTitle.value = `${activeProject.value.name} — ${activeTreeNode.value.scenario.name} 水力计算书`;
      outputPath.value = "";
    }
  }
);

async function onPickSavePath(): Promise<void> {
  try {
    const safeName = (activeTreeNode.value?.scenario.name ?? "hydro-calc-book")
      .replace(/[\\/:*?"<>|]/g, "_");
    const picked = await hydroApi.pickSaveDocxPath(`${safeName}-计算书.docx`);
    if (picked) outputPath.value = picked;
  } catch (err) {
    pushToast("err", `打开保存路径对话框失败：${String(err)}`);
  }
}

async function onExport(): Promise<void> {
  await exportWordReport({
    reportTitle: reportTitle.value.trim() || undefined,
    authorNote: authorNote.value.trim(),
    outputPath: outputPath.value.trim() || null,
  });
}

async function onRevealFile(): Promise<void> {
  if (!workbenchState.lastExport?.docx_path) return;
  try {
    await hydroApi.openPathInExplorer(workbenchState.lastExport.docx_path);
  } catch (err) {
    pushToast("err", `定位导出文件失败：${String(err)}`);
  }
}

async function onPreviewInDrawer(): Promise<void> {
  workbenchState.exportModalOpen = false;
  await loadReportPreview({
    reportTitle: reportTitle.value.trim() || undefined,
    authorNote: authorNote.value.trim(),
  });
}
</script>

<template>
  <div v-if="workbenchState.exportModalOpen" class="modal-backdrop" @click.self="workbenchState.exportModalOpen = false">
    <div class="modal-card">
      <div class="modal-header">
        <h3 class="modal-title">导出可编辑 Word 计算书 (.docx)</h3>
        <button class="btn btn-icon btn-ghost" @click="workbenchState.exportModalOpen = false">
          <X :size="16" />
        </button>
      </div>

      <div class="modal-body">
        <div class="notice-box info">
          计算书严格基于当前工况最新有效运行的 <b>facts.json</b> 与 <b>ReportViewModel</b> 同源填充真实 Word 母版（SDT 内容控件，Word / WPS 双端可二次编辑，零手写幻觉数值）。
        </div>

        <div class="summary-kv">
          <span>目标工况</span>
          <b>{{ activeTreeNode?.scenario.name ?? "—" }}</b>
          <span>对比基准</span>
          <b>{{ baseNode ? `${baseNode.scenario.name}（生成双工况对比章节与对比图）` : "无（生成单工况计算书）" }}</b>
          <span>Word 母版</span>
          <span class="mono path-txt">
            {{ workbenchState.bootstrap?.template_ready ? workbenchState.bootstrap.template_docx_path : "使用内置标准母版" }}
          </span>
        </div>

        <label>
          <span class="field-label">计算书封面标题</span>
          <input v-model="reportTitle" type="text" class="input" />
        </label>

        <label>
          <span class="field-label">编制人 / 工程备注（写入报告元数据）</span>
          <textarea
            v-model="authorNote"
            rows="2"
            class="textarea"
            placeholder="例如：本次校核依据实测管径摸查资料，供初步设计审查复核。"
          />
        </label>

        <div>
          <span class="field-label">保存路径（留空将自动保存至 D 盘工作区 exports 目录）</span>
          <div class="path-row">
            <input
              v-model="outputPath"
              type="text"
              placeholder="默认自动落盘至 D 盘工作区 exports/hydro-calc-book-*.docx"
              class="input mono"
            />
            <button type="button" class="btn" @click="onPickSavePath">
              <FolderSearch :size="14" />
              另存为...
            </button>
          </div>
        </div>

        <div v-if="workbenchState.lastExport" class="export-ok-card">
          <div class="eo-head">
            <CheckCircle2 :size="15" class="ok-ico" />
            <span>已导出可编辑计算书（{{ workbenchState.lastExport.figure_count }} 张 300 DPI 高清插图）</span>
          </div>
          <div class="eo-path mono">{{ workbenchState.lastExport.docx_path }}</div>
          <div class="eo-actions">
            <button type="button" class="btn btn-sm" @click="onRevealFile">
              在资源管理器中定位文件
            </button>
          </div>
        </div>
      </div>

      <div class="modal-footer">
        <button class="btn" @click="onPreviewInDrawer">
          <Eye :size="14" />
          导出前预览图表
        </button>
        <button
          class="btn btn-teal"
          :disabled="workbenchState.busy.exportingReport"
          @click="onExport"
        >
          <Loader2 v-if="workbenchState.busy.exportingReport" :size="14" class="spin" />
          <FileText v-else :size="14" />
          {{ workbenchState.busy.exportingReport ? "正在生成 Word..." : "一键导出 .docx" }}
        </button>
      </div>
    </div>
  </div>
</template>

<style scoped>
.summary-kv {
  display: grid;
  grid-template-columns: 80px 1fr;
  gap: 5px 10px;
  font-size: 12px;
  background: var(--bg-subtle);
  border: 1px solid var(--border);
  border-radius: var(--radius-sm);
  padding: 8px 10px;
}

.summary-kv span:nth-child(odd) {
  color: var(--ink-muted);
}

.path-txt {
  font-size: 11px;
  color: var(--ink-secondary);
  word-break: break-all;
}

.path-row {
  display: flex;
  gap: 6px;
}

.export-ok-card {
  border: 1px solid var(--ok-border);
  background: var(--ok-bg);
  border-radius: var(--radius-sm);
  padding: 9px 10px;
  display: flex;
  flex-direction: column;
  gap: 6px;
}

.eo-head {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 12px;
  font-weight: 700;
  color: var(--ok);
}

.ok-ico {
  flex-shrink: 0;
}

.eo-path {
  font-size: 11px;
  color: #164e32;
  word-break: break-all;
}

.eo-actions {
  display: flex;
  justify-content: flex-end;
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
