<script setup lang="ts">
import { computed, onMounted, onBeforeUnmount, ref, watch } from "vue";
import { engineeringFrame } from "../../rendering/draftAlignment";
import { nodeHasRawCoord, type DecodedGeometryPayload } from "../../rendering/geometryBuffers";
import { importWizardState as state } from "../../stores/importWizard";

const canvas = ref<HTMLCanvasElement>();
const current = computed(() => state.draftGeometry);
const baseline = computed(() => state.analyzedGeometry);
const overlay = computed(() => state.draftViewMode === "diff");
const visible = computed(() => state.draftViewMode === "original" ? baseline.value : current.value);
const alignment = computed(() => {
  if (!current.value || !baseline.value) return null;
  const a = engineeringFrame(baseline.value), b = engineeringFrame(current.value);
  return a && b ? { scale: a.scale / b.scale, x: (a.x - b.x) / b.scale, y: (a.y - b.y) / b.scale } : null;
});

function draw() {
  const el = canvas.value, g = visible.value;
  const ctx = el?.getContext("2d");
  if (!el || !ctx || !g) return;
  const w = el.clientWidth, h = el.clientHeight, dpr = window.devicePixelRatio || 1;
  el.width = Math.round(w * dpr);
  el.height = Math.round(h * dpr);
  ctx.scale(dpr, dpr);
  const [[x0, y0], [x1, y1]] = g.meta.bounds;
  let left = x0, right = x1, bottom = y0, top = y1;
  const before = overlay.value ? baseline.value : null;
  const frame = before && alignment.value;
  if (before && frame) {
    const [[a,b], [c,d]] = before.meta.bounds;
    left = Math.min(left, frame.x + a * frame.scale);
    right = Math.max(right, frame.x + c * frame.scale);
    bottom = Math.min(bottom, frame.y + b * frame.scale);
    top = Math.max(top, frame.y + d * frame.scale);
  }
  const zoom = Math.min(w / (right - left), h / (top - bottom));
  const ox = w / 2 - zoom * (left + right) / 2, oy = h / 2 + zoom * (bottom + top) / 2;
  function paint(context: CanvasRenderingContext2D, data: DecodedGeometryPayload, old: boolean) {
    const k = zoom * (old && frame ? frame.scale : 1);
    const dx = ox + (old && frame ? frame.x * zoom : 0);
    const dy = oy - (old && frame ? frame.y * zoom : 0);
    const { nodeMapXY: xy, linkVertexMapXY: vertices, linkVertexOffsets: offsets } = data;
    context.strokeStyle = context.fillStyle = old ? "#be581a" : "#08797a";
    context.lineWidth = data.meta.link_count > 3000 ? 0.8 : 2;
    context.lineJoin = "round";
    context.beginPath();
    for (let i = 0; i < data.meta.link_count; i++) {
      const a = data.linkFrom[i], b = data.linkTo[i];
      if (!nodeHasRawCoord(data, a) || !nodeHasRawCoord(data, b)) continue;
      context.moveTo(dx + k * xy[2*a], dy - k * xy[2*a+1]);
      if (vertices && offsets) {
        for (let p = offsets[i]; p < offsets[i+1]; p++) {
          context.lineTo(dx + k * vertices[p*2], dy - k * vertices[p*2+1]);
        }
      }
      context.lineTo(dx + k * xy[2*b], dy - k * xy[2*b+1]);
      if (i % 4096 === 4095) { context.stroke(); context.beginPath(); }
    }
    context.stroke();
    const size = data.meta.node_count > 1000 ? 1 : 4;
    for (let i = 0; i < data.meta.node_count; i++) {
      if (!nodeHasRawCoord(data, i)) continue;
      context.fillRect(dx + k*xy[2*i] - size/2, dy - k*xy[2*i+1] - size/2, size, size);
    }
  }
  if (before && frame) paint(ctx, before, true);
  paint(ctx, g, state.draftViewMode === "original");
}
const observer = new ResizeObserver(draw);
onMounted(() => { if (canvas.value) observer.observe(canvas.value); });
onBeforeUnmount(() => observer.disconnect());
watch([current, baseline, () => state.draftViewMode], draw, { flush: "post" });
</script>

<template>
  <div class="draft-plan">
    <canvas ref="canvas" aria-label="导入草稿管网平面图" />
    <small v-if="!visible || visible.meta.coord_mode === 'synthetic_layout'">暂无可定位的工程坐标</small>
    <small v-else-if="overlay && !alignment">独立坐标不足，仅显示当前草稿</small>
    <small v-else-if="overlay"><b>橙色为体检基准</b> · 青色为当前草稿，重合处显示青色</small>
  </div>
</template>

<style scoped>
.draft-plan { position: relative; border-radius: 6px; background: #f4f9fa radial-gradient(#ccdde0 0.8px, transparent 1px) 0 0 / 14px 14px; }
canvas { width: 100%; height: 164px; display: block; }
small { display: block; color: #24656a; padding: 4px 8px; }
b { color: #a44214; }
</style>
