import type { RunRecord, RawOutputSnapshot } from "./hydro";

export function rawOutputSummary(run: RawOutputSnapshot & Pick<RunRecord, "raw_output_pruned_at">) {
  const generated = run.raw_output_at_generation;
  const generation = generated === true ? "保留" : generated === false ? "未保留" : "未记录";
  // Older hosts may only supply the database pruning timestamp.
  const state = run.raw_output_pruned_at != null ? "pruned" : run.raw_output_state;
  switch (state) {
    case "retained": return { generation, current: "已保留", tone: "ok" };
    case "pruned": return { generation, current: "已回收", tone: "muted" };
    case "missing": return { generation, current: "原件缺失", tone: "warn" };
    case "not_retained": return { generation, current: "未保留", tone: "muted" };
    default: return { generation, current: "待核实", tone: "muted" };
  }
}
