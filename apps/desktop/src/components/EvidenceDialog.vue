<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, shallowRef } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { Check, ClipboardCheck, FilePlus2, RefreshCw, X } from "lucide-vue-next";
import { checkView, kinds, payload, reviewRequest, sourceHex, states, type EvidenceView, type Kind, type Decision } from "../stores/evidence";
import EvidenceDetails from "./EvidenceDetails.vue";
import EvidenceFields from "./EvidenceFields.vue";

const props = defineProps<{ project: string; name: string }>();
const emit = defineEmits<{ close: [] }>();
const dialog = ref<HTMLDialogElement>();
const content = ref<HTMLElement>();
const view = shallowRef<EvidenceView>();
const busy = ref(false);
const error = ref("");
const message = ref("");
const adding = ref(false);
const selected = ref("");
const filter = ref("");
const reviewer = ref("");
const note = ref("");
const today = new Date().toISOString().slice(0, 10);
const reviewedOn = ref(today);
const decision = ref<Decision>();
const entries = computed(() => view.value?.entries ?? []);
const pending = computed(() => entries.value.filter(e => e.status === "pending").length);
const visible = computed(() => entries.value.filter(e => !filter.value || e.status === filter.value));
const current = computed(() => entries.value.find(e => e.item.evidence_id === selected.value));
let disposed = false;
onMounted(() => { dialog.value?.showModal(); void refresh(); });
onBeforeUnmount(() => { disposed = true; dialog.value?.close(); });

function select(id = "") {
  selected.value = id;
  adding.value = false;
  note.value = message.value = error.value = "";
  reviewedOn.value = today;
  decision.value = undefined;
  void nextTick(() => content.value?.scrollTo(0, 0));
}
function changeFilter() {
  select(visible.value[0]?.item.evidence_id);
}
async function update(load: () => Promise<EvidenceView>, id?: string, expected?: keyof typeof states) {
  if (busy.value) return;
  busy.value = true;
  error.value = message.value = "";
  try {
    const result = await load();
    if (disposed) return;
    checkView(result, props.project, (view.value?.revision ?? 0) + (expected ? 1 : 0));
    if (expected && !result.entries.some(e => e.item.evidence_id === id && e.status === expected))
      throw Error("回执未包含预期的复核记录，请刷新后核对。");
    view.value = result;
    if (expected) filter.value = "";
    select(visible.value.find(e => e.item.evidence_id === id)?.item.evidence_id ??
      visible.value.find(e => e.status === "pending")?.item.evidence_id ?? visible.value[0]?.item.evidence_id);
    if (expected) message.value = expected === "pending" ? "已加入待复核队列" : "复核已保存";
  } catch (e) {
    error.value = e instanceof Error ? e.message : String(e);
  } finally { busy.value = false; }
}
function refresh() {
  return update(() => invoke("list_project_evidence", { projectId: props.project }), selected.value);
}
function add(ev: Event) {
  const form = new FormData(ev.currentTarget as HTMLFormElement);
  const text = (name: string) => String(form.get(name) ?? "").trim();
  const id = text("id");
  void update(async () => {
    const source = form.get("source") as File;
    const data = payload(text("kind") as Kind, form);
    const hex = await sourceHex(source);
    if (disposed || !view.value) throw Error("项目已切换");
    if (!text("raw")) throw Error("请摘录原文或原始数值。");
    const request = {
      project_id: props.project, expected_revision: view.value.revision, evidence_id: id,
      file_name: source.name, source_hex: hex, base_date: text("date"), raw_value: text("raw"),
      confidence: Number(text("confidence")), payload: data,
      locator: { page: Number(text("page")) || null, table: text("table") || null,
        row: Number(text("row")) || null, item: text("item") || null },
    };
    return invoke("import_project_evidence", { request });
  }, id, "pending");
}
function review() {
  const entry = current.value, list = view.value, action = decision.value;
  if (!entry || !list || !action) return;
  void update(async () => {
    const request = reviewRequest(list, entry, action, reviewer.value, reviewedOn.value, note.value);
    return invoke("review_project_evidence", { request });
  }, entry.item.evidence_id, action === "confirm" ? "confirmed" : "rejected");
}
</script>

<template>
  <dialog ref="dialog" aria-labelledby="evidence-title" @cancel.prevent="!busy && emit('close')">
    <header>
      <ClipboardCheck :size="19" /><strong id="evidence-title">甲方资料复核</strong>
      <span class="project">{{ name }}</span>
      <span v-if="view" class="version">资料版本 {{ view.revision }}</span>
      <button class="btn btn-icon" aria-label="刷新资料" title="重新读取资料，清空未提交的填写内容" :disabled="busy" @click="refresh"><RefreshCw :size="14" /></button>
      <button class="btn btn-icon btn-ghost" aria-label="关闭复核" :disabled="busy" @click="emit('close')"><X :size="17" /></button>
    </header>
    <div class="body">
      <aside>
        <button class="btn btn-primary" :disabled="busy || !view || adding" @click="select(); adding = true"><FilePlus2 :size="15" />登记资料</button>
        <select v-model="filter" aria-label="复核状态" :disabled="busy || adding" @change="changeFilter">
          <option value="">全部 {{ entries.length }} 项 · 待复核 {{ pending }}</option>
          <option v-for="(label, key) in states" :key="key" :value="key">{{ label }}</option>
        </select>
        <nav aria-label="资料记录">
          <button v-for="e in visible" :key="e.item.evidence_id" :disabled="busy || adding"
            :aria-current="selected === e.item.evidence_id" @click="select(e.item.evidence_id)">
            <span><b>{{ e.item.evidence_id }}</b><i :class="e.status">{{ states[e.status] }}</i></span>
            {{ kinds[e.item.payload.kind] }} · {{ e.item.source.file_name }}
          </button>
        </nav>
      </aside>
      <section ref="content">
        <form v-if="adding" @submit.prevent="add">
          <fieldset :disabled="busy"><EvidenceFields :today="today" /></fieldset>
          <div class="actions">
            <button type="button" class="btn" :disabled="busy" @click="changeFilter">取消</button>
            <button class="btn btn-primary" :disabled="busy">加入复核队列</button>
          </div>
        </form>
        <article v-else-if="current" :key="selected">
          <div class="heading"><strong>{{ kinds[current.item.payload.kind] }} · {{ selected }}</strong>
            <i :class="current.status">{{ states[current.status] }}</i></div>
          <div v-for="flag in current.flags" :key="flag.code" class="warning">{{ flag.detail }}</div>
          <EvidenceDetails :entry="current" />
          <h3>操作记录</h3>
          <p v-for="(a, idx) in current.item.audit" :key="idx">
            {{ a.on }} · {{ a.action === 'ingested' ? '登记' : a.actor + ' · ' + states[a.action] }}　{{ a.note }}
          </p>
          <form v-if="current.status === 'pending'" @submit.prevent="review">
            <h3>人工复核</h3>
            <fieldset :disabled="busy" class="fields">
              <label>复核人<input v-model="reviewer" required placeholder="请输入姓名" /></label>
              <label>复核日期<input v-model="reviewedOn" type="date" required :min="current.item.base_date" :max="today" /></label>
              <label class="wide">复核说明<textarea v-model="note" required rows="2" placeholder="记录原件核对结果、冲突处理或驳回理由" /></label>
              <label class="check"><input v-model="decision" type="radio" value="confirm" name="action" /> 确认摘录无误</label>
              <label class="check"><input v-model="decision" type="radio" value="reject" name="action" /> 驳回此项</label>
            </fieldset>
            <div class="actions">
              <small>提交后不可重复复核</small>
              <button class="btn" :class="decision === 'reject' ? 'reject' : 'btn-primary'" :disabled="busy || !decision || !note.trim() || !reviewer.trim()">
                <Check :size="14" />{{ decision === "reject" ? "提交驳回" : "提交复核" }}
              </button>
            </div>
          </form>
        </article>
        <div v-else class="empty">
          <ClipboardCheck :size="32" />
          <strong>{{ busy ? '正在读取项目资料' : !view ? '资料读取失败' : filter ? '没有匹配的记录' : '尚未登记甲方资料' }}</strong>
          <span v-if="!busy && view && !filter">选择「登记资料」，从原件摘录可研、审图、暴雨公式、水泵曲线或造价数据。</span>
        </div>
      </section>
    </div>
    <footer role="status" :class="{ error }">
      {{ error || (busy ? "正在处理…" : message) || "复核只记录资料来源，不修改模型或评价。新运行保存当时的资料版本，复用旧运行时仍引用原版本。" }}
    </footer>
  </dialog>
</template>

<style scoped>
dialog {
  width: min(935px, 96vw); height: min(780px, 94vh); max-height: 94vh; padding: 0; border: 0;
  border-radius: 10px; color: var(--ink-primary); box-shadow: 0 22px 80px #0a254440;
}
dialog[open] { display: flex; flex-direction: column; }
dialog::backdrop { background: #0a213362; }
header, .actions, .heading { display: flex; align-items: center; gap: 10px; }
header { border-bottom: 1px solid var(--border); padding: 12px 16px; color: var(--brand); }
strong { font-size: 15px; }
.project { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.project, .version, small, :deep(small), p, footer { color: var(--ink-secondary); font-size: 12px; }
.body { display: grid; grid-template-columns: 26% 1fr; min-height: 0; flex: 1; }
aside { min-height: 0; display: flex; flex-direction: column; gap: 10px; background: var(--bg-subtle); border-right: 1px solid var(--border); padding: 16px 12px 0; }
aside > * { flex-shrink: 0; }
nav, section { min-width: 0; min-height: 0; overflow-y: auto; overflow-wrap: anywhere; }
nav { flex: 1; }
nav button { background: none; width: 100%; border: 1px solid transparent; padding: 10px; font: inherit; cursor: pointer; text-align: left; color: var(--ink-secondary); border-radius: 6px; font-size: 12px; }
nav button span { display: flex; align-items: start; justify-content: space-between; gap: 6px; margin-bottom: 5px; }
nav button b { color: var(--ink-primary); font-size: 13px; }
nav button:hover:enabled { background: var(--bg-hover); }
nav button[aria-current=true] { background: var(--bg-active); border-color: #b3cee7; }
nav button:disabled { cursor: default; opacity: .65; }
section { padding: 18px 24px; }
.heading { justify-content: space-between; }
i { font: 12px/1.6 var(--font-sans); white-space: nowrap; padding: 1px 7px; border-radius: 4px; }
.pending, .warning { background: var(--warn-bg); color: #905715; }
.warning { margin: 9px 0; padding: 7px 10px; border-left: 3px solid var(--warn); }
.confirmed { color: var(--ok); background: var(--ok-bg); }
.rejected, .error { color: var(--err); background: var(--err-bg); }
:deep(h3) { font-size: 13px; color: var(--brand); margin: 18px 0 10px; }
:deep(fieldset > h3:first-child) { margin-top: 0; }
fieldset { margin: 0; border: none; padding: 0; min-width: 0; }
:deep(.fields) { display: grid; gap: 10px 14px; grid-template-columns: repeat(2,minmax(0,1fr)); }
:deep(.wide) { grid-column: 1 / -1; }
:deep(label) { display: flex; flex-direction: column; gap: 5px; font-size: 12px; color: var(--ink-secondary); }
:deep(label.check) { flex-direction: row; align-items: center; cursor: pointer; }
:deep(input:not([type=checkbox],[type=radio])), :deep(textarea), :deep(select) {
  background: white; font: 13px/1.5 var(--font-sans); padding: 5px 8px;
  color: var(--ink-primary); border: 1px solid var(--border-strong); border-radius: 5px; min-width: 0; width: 100%;
}
:deep(textarea) { resize: vertical; }
:deep(input), :deep(select), :deep(textarea) { accent-color: var(--brand); outline-color: var(--brand); }
.actions { justify-content: flex-end; padding-top: 14px; }
.reject { background: var(--err); color: white; }
.reject:hover:enabled { background: #972424; }
.empty { display: grid; gap: 12px; text-align: center; height: 100%; justify-items: center; align-content: center; color: var(--ink-secondary); padding: 0 12%; }
.empty svg { color: var(--brand); }
footer { padding: 11px 18px; border-top: 1px solid var(--border); overflow: auto; overflow-wrap: anywhere; max-height: 20%; }
</style>
