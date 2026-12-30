import { ref, shallowRef } from "vue";
import type { ResultMeta } from "../types/hydro";

export interface ObservationTarget {
  project_id: string;
  scenario_id: string;
  run_id: string;
  model_hash: string;
  element_id: string;
  metric: string;
  unit: string;
}

export interface CalibrationPoint {
  time_seconds: number;
  observed: number | null;
  simulated: number | null;
}

export interface CalibrationResult extends ObservationTarget {
  source_hash: string;
  matched_count: number;
  observation_count: number;
  rmse: number;
  nse: number | null;
  bias: number;
  points: CalibrationPoint[];
}

// Keep gaps at missing reporting frames. Observation-only times never create simulated samples.
export function chartSeries(points: CalibrationPoint[], reportTimes: number[]) {
  const observed: [number, number][] = [];
  const values = new Map<number, number | null>();
  for (const t of reportTimes) values.set(t, null);
  for (const { time_seconds: t, observed: o, simulated: s } of points) {
    if (o !== null) observed.push([t, o]);
    if (s !== null) values.set(t, s);
  }
  return { observed, simulated: [...values].sort(([a], [b]) => a - b) };
}

export function availableMetrics(meta: ResultMeta | null) {
  if (!meta || meta.frame_count < 2) return [];
  if (!meta.has_chunks && meta.engine === "epanet") {
    return [{ metric: "pressure_mpa", element_kind: "node" as const, unit: "MPa" }];
  }
  return meta.metrics.filter(m => m.covered_count > 0);
}

export function checkResult(target: ObservationTarget, result: CalibrationResult) {
  const keys = Object.keys(target) as (keyof ObservationTarget)[];
  if (keys.some(key => result[key] !== target[key]) || !result.source_hash) {
    throw new Error("返回的运行、对象或观测来源不匹配，请重新比对。");
  }
  let prev = -1;
  let paired = 0;
  let observed = 0;
  for (const point of result.points) {
    const { time_seconds: t, observed: o, simulated: s } = point;
    if (!Number.isSafeInteger(t) || t <= prev ||
        (o !== null && !Number.isFinite(o)) || (s !== null && !Number.isFinite(s))) {
      throw new Error("时序数据无效，请检查运行结果。");
    }
    prev = t;
    if (o !== null) observed++;
    if (o !== null && s !== null) paired++;
  }
  if (paired < 2 || paired !== result.matched_count || observed !== result.observation_count ||
      !Number.isFinite(result.rmse) || result.rmse < 0 || !Number.isFinite(result.bias) ||
      (result.nse !== null && !Number.isFinite(result.nse))) {
    throw new Error("配对数量或误差指标无效，请检查观测和模拟数据。");
  }
}

export function useCalibration(compare: (request: ObservationTarget & { csv: string }) => Promise<CalibrationResult>) {
  const result = shallowRef<CalibrationResult | null>(null);
  const fileName = ref("");
  const error = ref("");
  const busy = ref(false);
  let generation = 0;
  let csv = "";

  function reset() {
    generation++;
    busy.value = false;
    result.value = null;
    error.value = "";
    fileName.value = "";
    csv = "";
  }

  async function readFile(file: File) {
    reset();
    const token = generation;
    busy.value = true;
    try {
      if (!file.size || file.size > 1024 * 1024) throw new Error("请选择非空且不超过 1 MiB 的 CSV。");
      const bytes = await file.arrayBuffer();
      if (token !== generation) return;
      csv = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes);
      fileName.value = file.name;
    } catch (e) {
      if (token === generation) error.value = e instanceof TypeError ? "请将 CSV 另存为 UTF-8 编码。" : String(e);
    } finally {
      if (token === generation) busy.value = false;
    }
  }

  async function run(target: ObservationTarget) {
    if (!csv || busy.value) return;
    const token = ++generation;
    result.value = null;
    busy.value = true;
    error.value = "";
    try {
      const response = await compare({ ...target, csv });
      if (token !== generation) return;
      checkResult(target, response);
      result.value = response;
    } catch (e) {
      if (token === generation) error.value = String(e);
    } finally {
      if (token === generation) busy.value = false;
    }
  }
  return { busy, error, fileName, result, reset, readFile, run };
}
