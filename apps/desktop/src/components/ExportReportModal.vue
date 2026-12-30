<script setup lang="ts">
import { ref, computed, watch } from "vue";
import { X, FileText, FolderSearch, CheckCircle2, Loader2, Eye } from "lucide-vue-next";
import {
  workbenchState,
  activeProject,
  activeTreeNode,
  allScenarioNodes,
  exportReport,
  loadReportPreview,
  pushToast,
} from "../stores/workbench";
import { hydroApi } from "../api/tauri";

const reportTitle = ref("");
const authorNote = ref("");
const outputPath = ref("");
const format = ref<"docx" | "pdf">("docx");
let pickerId = 0;
watch(format, () => {
  pickerId++;
  outputPath.value = "";
  workbenchState.lastExport = null;
}, { flush: "sync" });

const baseNode = computed(() =>
  workbenchState.baseScenarioId && workbenchState.baseScenarioId !== workbenchState.activeScenarioId
    ? allScenarioNodes.value.find((n) => n.scenario.scenario_id === workbenchState.baseScenarioId) ?? null
    : null
);

const evidenceSummary = computed(() => {
  const vm = workbenchState.reportPreview?.view_model;
  const run = activeTreeNode.value?.latest_run;
  if (!vm || !run || vm.metadata.run_id !== run.run_id) return "取自报告所用的运行，后续复核不追溯写入";
  const snapshot = vm.project_evidence;
  if (!snapshot?.snapshot_available) return "该运行没有资料快照";
  return `版本 ${snapshot.revision} · 已确认 ${snapshot.confirmed_rows.length} 项 · 待复核 ${snapshot.pending_count} 项 · 已驳回 ${snapshot.rejected_count} 项`;
});

watch(
  () => [workbenchState.exportModalOpen, workbenchState.activeScenarioId] as const,
  ([open]) => {
    pickerId++;
    if (open && activeProject.value && activeTreeNode.value) {
      authorNote.value = "";
      workbenchState.lastExport = null;
      reportTitle.value = `${activeProject.value.name} — ${activeTreeNode.value.scenario.name} 水力计算书`;
      outputPath.value = "";
    }
  }
);

async function onPickSavePath(): Promise<void> {
  const id = ++pickerId;
  try {
    const safeName = (activeTreeNode.value?.scenario.name ?? "hydro-calc-book")
      .replace(/[\\/:*?"<>|]/g, "_");
    const picked = await hydroApi.pickReportPath(`${safeName}-计算书.${format.value}`, format.value);
    if (picked && pickerId === id) outputPath.value = picked;
  } catch (err) {
    pushToast("err", `打开保存路径对话框失败：${String(err)}`);
  }
}

async function onExport(): Promise<void> {
  pickerId++;
  await exportReport({
    format: format.value,
    reportTitle: reportTitle.value.trim() || undefined,
    authorNote: authorNote.value.trim(),
    outputPath: outputPath.value.trim() || null,
  });
}

async function onRevealFile(): Promise<void> {
  if (!workbenchState.lastExport?.path) return;
  try {
    await hydroApi.openPathInExplorer(workbenchState.lastExport.path);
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
        <h3 class="modal-title">导出水力计算书</h3>
        <button class="btn btn-icon btn-ghost" @click="workbenchState.exportModalOpen = false">
          <X :size="16" />
        </button>
      </div>

      <div class="modal-body">
        <div class="formats" role="group" aria-label="文件格式">
          <button v-for="ext in (['docx','pdf'] as const)" :key="ext" class="btn"
            :aria-pressed="format === ext" :disabled="workbenchState.busy.exportingReport" @click="format = ext">
            {{ ext === 'docx' ? 'Word · 可编辑' : 'PDF · 打印版' }}
          </button>
        </div>
        <div class="notice-box info">
          两种格式均使用当前工况的最新有效运行。{{ format === 'pdf' ? 'PDF 需要主服务已配置本地 Typst。' : '导出后可用 Word 或 WPS 继续编辑。' }}
        </div>

        <div class="summary-kv">
          <span>目标工况</span>
          <b>{{ activeTreeNode?.scenario.name ?? "—" }}</b>
          <span>甲方资料</span>
          <b>{{ evidenceSummary }}</b>
          <span>对比基准</span>
          <b>{{ baseNode ? `${baseNode.scenario.name}（生成双工况对比章节与对比图）` : "无（生成单工况计算书）" }}</b>
          <span v-if="format === 'docx'">Word 母版</span>
          <span v-if="format === 'docx'" class="mono path-txt">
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
          <span class="field-label">保存路径（留空使用工作区导出目录）</span>
          <div class="path-row">
            <input
              v-model="outputPath"
              type="text"
              :placeholder="'自动生成 .' + format + ' 文件名'"
              class="input mono"
            />
            <button type="button" class="btn" @click="onPickSavePath">
              <FolderSearch :size="14" />
              另存为...
            </button>
          </div>
        </div>

        <div v-if="workbenchState.lastExport?.format === format" class="export-ok-card">
          <div class="eo-head">
            <CheckCircle2 :size="15" class="ok-ico" />
            <span>已导出 {{ format === 'docx' ? 'Word' : 'PDF' }} 计算书</span>
          </div>
          <div class="eo-path mono">{{ workbenchState.lastExport.path }}</div>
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
          {{ workbenchState.busy.exportingReport ? "正在生成…" : "导出 ." + format }}
        </button>
      </div>
    </div>
  </div>
</template>

<style scoped>
.formats { display: flex; gap: 8px; }
.formats .btn { flex: 1; height: 36px; }
.formats [aria-pressed="true"] { color: var(--brand); background: var(--brand-soft); border-color: var(--brand); font-weight: 600; }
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
