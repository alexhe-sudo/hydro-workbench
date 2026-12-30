<script setup lang="ts">
import { computed } from "vue";
import { Play, Pause, SkipBack, SkipForward, Activity, Layers } from "lucide-vue-next";
import {
  workbenchState,
  playbackState,
  setPlaybackMode,
  seekPlaybackFrame,
  togglePlayback,
  setPlaybackSpeed,
} from "../stores/workbench";
import { formatSecondsHms } from "../types/hydro";

const hasChunks = computed(() => Boolean(workbenchState.resultMeta?.has_chunks));
const frameCount = computed(() => workbenchState.resultMeta?.frame_count ?? 0);
const reportFrameCommitted = computed(
  () => playbackState.displayedMode === "report_playback" && playbackState.displayedFrameIndex >= 0
);
const currentTimeSeconds = computed(() => {
  const times = workbenchState.resultMeta?.time_seconds;
  if (!times || times.length === 0 || !reportFrameCommitted.value) return 0;
  const idx = Math.max(0, Math.min(times.length - 1, playbackState.displayedFrameIndex));
  return times[idx];
});
const totalTimeSeconds = computed(() => {
  const times = workbenchState.resultMeta?.time_seconds;
  if (!times || times.length === 0) return 0;
  return times[times.length - 1];
});

function onScrub(ev: Event): void {
  const idx = Number((ev.target as HTMLInputElement).value);
  if (Number.isInteger(idx)) {
    void seekPlaybackFrame(idx);
  }
}

function stepFrame(delta: number): void {
  if (frameCount.value <= 0) return;
  const next = Math.max(0, Math.min(frameCount.value - 1, playbackState.requestedFrameIndex + delta));
  void seekPlaybackFrame(next);
}

const speeds = [0.5, 1, 2, 4, 8];
</script>

<template>
  <div v-if="workbenchState.resultMeta" class="timeline-bar card" @mousedown.stop>
    <div class="mode-switch">
      <button
        class="mode-btn"
        :class="{ active: playbackState.mode === 'internal_peak' }"
        title="展示求解器内部时间步真实极值（工程合规依据）"
        @click="setPlaybackMode('internal_peak')"
      >
        <Layers :size="12" />
        内部步极值
      </button>
      <button
        class="mode-btn"
        :class="{ active: playbackState.mode === 'report_playback' }"
        :disabled="!hasChunks || frameCount === 0"
        :title="
          hasChunks
            ? '按报告时间步分块回放水力过程（Float32 展示缓冲，不改工程判定）'
            : '当前运行未生成分块时序（Summary 模式或历史运行）'
        "
        @click="setPlaybackMode('report_playback')"
      >
        <Activity :size="12" />
        报告时刻回放
      </button>
    </div>

    <template v-if="playbackState.mode === 'report_playback' && hasChunks && frameCount > 0">
      <div class="ctrl-group">
        <button class="icon-btn" title="上一帧" @click="stepFrame(-1)">
          <SkipBack :size="13" />
        </button>
        <button
          class="play-btn"
          :class="{ playing: playbackState.playing }"
          :title="playbackState.playing ? '暂停回放' : '开始回放'"
          @click="togglePlayback"
        >
          <Pause v-if="playbackState.playing" :size="13" />
          <Play v-else :size="13" />
        </button>
        <button class="icon-btn" title="下一帧" @click="stepFrame(1)">
          <SkipForward :size="13" />
        </button>
      </div>

      <input
        type="range"
        class="scrubber"
        :min="0"
        :max="Math.max(0, frameCount - 1)"
        :value="playbackState.requestedFrameIndex"
        @input="onScrub"
      />

      <div class="time-readout mono">
        <template v-if="reportFrameCommitted">
          <span>{{ formatSecondsHms(currentTimeSeconds) }}</span>
          <span class="sep">/</span>
          <span class="muted">{{ formatSecondsHms(totalTimeSeconds) }}</span>
          <span class="frame-idx">
            ({{ playbackState.displayedFrameIndex + 1 }}/{{ frameCount }})
          </span>
          <span
            v-if="playbackState.loadingFrame && playbackState.requestedFrameIndex !== playbackState.displayedFrameIndex"
            class="muted"
          >
            →{{ playbackState.requestedFrameIndex + 1 }}…
          </span>
        </template>
        <span v-else class="muted">
          正在加载报告第 {{ Math.max(1, playbackState.requestedFrameIndex + 1) }}/{{ frameCount }} 帧…
        </span>
      </div>

      <select
        class="speed-select mono"
        :value="playbackState.speed"
        title="回放倍速（模拟时间推进速率独立于渲染帧率）"
        @change="(e) => setPlaybackSpeed(Number((e.target as HTMLSelectElement).value))"
      >
        <option v-for="s in speeds" :key="s" :value="s">{{ s }}x</option>
      </select>
      <span v-if="playbackState.error" class="playback-err" :title="playbackState.error">
        {{ playbackState.error }}
      </span>
    </template>

    <div v-else class="peak-hint">
      <span v-if="hasChunks">
        共 {{ frameCount }} 个报告帧可回放 · 当前显示求解器内部步真实极值
      </span>
      <span v-else>当前运行仅含内部步摘要（未开启分块时序）</span>
    </div>
  </div>
</template>

<style scoped>
.timeline-bar {
  grid-column: 1 / -1;
  grid-row: 2;
  pointer-events: auto;
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 10px;
  padding: 6px 10px;
  background: rgba(255, 255, 255, 0.94);
  backdrop-filter: blur(8px);
  border: 1px solid var(--border);
  border-radius: 8px;
  box-shadow: 0 4px 14px rgba(15, 32, 56, 0.08);
  font-size: 11.5px;
}

.mode-switch {
  display: inline-flex;
  background: var(--bg-subtle);
  border: 1px solid var(--border);
  border-radius: 6px;
  padding: 2px;
  gap: 2px;
  flex-shrink: 0;
}

.mode-btn {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  border: none;
  background: transparent;
  color: var(--ink-secondary);
  font-size: 11px;
  font-weight: 600;
  padding: 3px 8px;
  border-radius: 4px;
  cursor: pointer;
}

.mode-btn.active {
  background: var(--brand);
  color: #ffffff;
}

.mode-btn:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}

.ctrl-group {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  flex-shrink: 0;
}

.icon-btn,
.play-btn {
  border: 1px solid var(--border);
  background: var(--bg-surface);
  color: var(--ink-primary);
  border-radius: 5px;
  width: 24px;
  height: 24px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
}

.play-btn.playing {
  background: var(--brand);
  color: #ffffff;
  border-color: var(--brand);
}

.scrubber {
  flex: 1;
  min-width: 100px;
  accent-color: var(--brand);
  cursor: pointer;
}

.time-readout {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  font-size: 11px;
  color: var(--ink-primary);
  flex-shrink: 0;
}

.time-readout .sep,
.time-readout .muted,
.time-readout .frame-idx {
  color: var(--ink-muted);
}

.speed-select {
  border: 1px solid var(--border);
  background: var(--bg-surface);
  color: var(--ink-primary);
  border-radius: 5px;
  padding: 2px 6px;
  font-size: 11px;
}

.peak-hint {
  font-size: 11px;
  color: var(--ink-muted);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.playback-err {
  font-size: 11px;
  color: var(--danger, #c62828);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  flex-basis: 100%;
}

@container (max-width: 720px) {
  .timeline-bar {
    gap: 6px;
  }
  .timeline-bar:has(.ctrl-group)::before {
    content: "";
    order: 2;
    flex-basis: 100%;
    height: 0;
    margin-bottom: -6px;
  }
  .ctrl-group {
    margin-left: auto;
  }
  .speed-select {
    order: 1;
  }
  .scrubber {
    order: 3;
    flex-basis: 25%;
    min-width: 54px;
  }
  .time-readout {
    order: 4;
  }
  .playback-err {
    order: 5;
  }
}
</style>
