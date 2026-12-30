import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import ts from "typescript";

const mod = {};
const source = readFileSync(new URL("../src/types/rawOutput.ts", import.meta.url), "utf8");
new Function("exports", ts.transpileModule(source, {
  compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 }
}).outputText)(mod);

test("生成清单保持原值，回收记录优先于旧的保留状态", () => {
  const run = { raw_output_at_generation: true, raw_output_state: "retained" };
  assert.equal(mod.rawOutputSummary(run).current, "已保留");
  assert.deepEqual(mod.rawOutputSummary({ ...run, raw_output_pruned_at: 0 }),
    { generation: "保留", current: "已回收", tone: "muted" });
  assert.equal(mod.rawOutputSummary({ raw_output_state: "pruned" }).current, "已回收");
});

test("缺件、未保留、历史未知分别显示，清单不证明当前可用", () => {
  assert.equal(mod.rawOutputSummary({ raw_output_state: "missing" }).tone, "warn");
  assert.equal(mod.rawOutputSummary({ raw_output_state: "not_retained" }).current, "未保留");
  assert.equal(mod.rawOutputSummary({ raw_output_at_generation: true }).current, "待核实");
  assert.equal(mod.rawOutputSummary({ raw_output_at_generation: false }).generation, "未保留");
  assert.equal(mod.rawOutputSummary({}).generation, "未记录");
});
