import { test } from "node:test";
import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { readFileSync } from "node:fs";
import ts from "typescript";

const mod = {};
const source = readFileSync(new URL("../src/stores/calibration.ts", import.meta.url), "utf8");
new Function("require", "exports", ts.transpileModule(source, {
  compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 }
}).outputText)(createRequire(import.meta.url), mod);
const { useCalibration, availableMetrics, checkResult } = mod;
const target = { project_id: "p", scenario_id: "s", run_id: "r", model_hash: "h", element_id: "N1", metric: "depth_m", unit: "m" };
const csv = "time_seconds,value\n0,2\n60,2\n90,3";
const sample = { name: "x.csv", size: csv.length, arrayBuffer: async () => new TextEncoder().encode(csv) };
const valid = {
  ...target, source_hash: "test-hash", observation_count: 3, matched_count: 2, rmse: 0, nse: null, bias: 0,
  points: [[0,2,2],[30,null,1.9],[60,2,2],[90,3,null]].map(([time_seconds,observed,simulated]) => ({ time_seconds,observed,simulated })),
};

test("缺失报告时刻断开模拟线，额外实测时刻只画散点", () => {
  const { observed, simulated } = mod.chartSeries(valid.points, [0, 15, 30, 60]);
  assert.deepEqual(simulated, [[0,2], [15,null], [30,1.9], [60,2]]);
  assert.deepEqual(observed, [[0,2], [60,2], [90,3]]);
});

test("只提供有覆盖的指标，区分旧版压力时序和未保留结果", () => {
  const meta = { engine: "swmm", frame_count: 3, has_chunks: true, metrics: [{covered_count: 0}, {covered_count: 1}] };
  assert.equal(availableMetrics(meta).length, 1);
  assert.deepEqual(availableMetrics({ ...meta, frame_count: 1 }), []);
  assert.deepEqual(availableMetrics({ ...meta, has_chunks: false, metrics: [] }), []);
  assert.equal(availableMetrics({ ...meta, has_chunks: false, engine: "epanet" })[0].unit, "MPa");
});

test("观测原文与目标原样提交，保留零值、无定义 NSE 和未匹配点", async () => {
  const store = useCalibration(async req => { assert.deepEqual(req, { ...target, csv }); return valid; });
  await store.readFile(sample);
  await store.run(target);
  assert.deepEqual(store.result.value, valid);
  assert.equal(store.busy.value, false);
});

test("拒绝错项目、运行、对象、指标、单位、数量以及非有限误差", () => {
  for (const key of Object.keys(target)) assert.throws(() => checkResult(target, { ...valid, [key]: "bad" }));
  for (const change of [{ rmse: -1 }, { nse: Infinity }, { bias: NaN }, { matched_count: 3 }, { observation_count: 4 },
    { points: [...valid.points].reverse() }, { source_hash: "" }]) {
    assert.throws(() => checkResult(target, { ...valid, ...change }));
  }
});

test("改选文件后迟到的读取、比对和失败响应均被丢弃", async () => {
  let finish, fail;
  const store = useCalibration(() => new Promise((resolve, reject) => { finish = resolve; fail = reject; }));
  const old = store.readFile({ ...sample, name: "old", arrayBuffer: () => new Promise(resolve => { finish = resolve; }) });
  await store.readFile(sample);
  finish(new Uint8Array());
  await old;
  assert.equal(store.fileName.value, sample.name);
  const first = store.run(target);
  await store.readFile({ ...sample, name: "new.csv" });
  finish(valid);
  await first;
  assert.equal(store.result.value, null);
  const second = store.run(target);
  store.reset();
  fail(new Error("old error"));
  await second;
  assert.equal(store.error.value, "");
  assert.equal(store.fileName.value, "");
});

test("超限、空文件、非 UTF-8 无法触发后端，旧结果清空", async () => {
  let calls = 0;
  const store = useCalibration(async () => { calls++; return valid; });
  await store.readFile(sample);
  await store.run(target);
  for (const change of [{ size: 0 }, { size: 1048577 }, { arrayBuffer: async () => Uint8Array.of(255) }]) {
    await store.readFile({ ...sample, ...change });
    await store.run(target);
    assert.ok(store.error.value);
    assert.equal(store.result.value, null);
  }
  assert.equal(calls, 1);
});
