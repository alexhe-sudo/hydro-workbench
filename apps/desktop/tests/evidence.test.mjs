import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import ts from "typescript";

const api = {};
const source = readFileSync(new URL("../src/stores/evidence.ts", import.meta.url), "utf8");
new Function("exports", ts.transpileModule(source, {
  compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 }
}).outputText)(api);
const { payload, reviewRequest, checkView, sourceHex } = api;
const hash = "ab".repeat(32);
const entry = { item: { project_id: "p", evidence_id: "f", base_date: "2026-01-01",
  payload: {kind:"feasibility_study"}, source: {content_blake3:hash} }, status: "pending", fingerprint:hash };
const view = { project_id: "p", entries: [entry], revision: 3 };
const form = data => new Map(Object.entries(data));

test("项目、指纹、版本与唯一性校验", () => {
  assert.equal(checkView(view, "p", 3), view);
  assert.throws(() => checkView(view, "q"));
  assert.throws(() => checkView(view, "p", 4));
  for (const entries of [[entry, entry], [{...entry, fingerprint:"bad"}], [{...entry, item:{...entry.item,project_id:"q"}}]])
    assert.throws(() => checkView({...view,entries},"p"));
});

test("复核绑定当前项目版本、选中记录和指纹，拒绝过期或无说明提交", () => {
  const args = ["confirm"," 刘工 ","2026-01-02"," 原件无误 "];
  assert.deepEqual(reviewRequest(view,entry,...args),{project_id:"p", expected_revision:3, evidence_id:"f",
    reviewer:"刘工",reviewed_on:"2026-01-02",decision:"confirm",fingerprint:hash,note:"原件无误"});
  assert.throws(() => reviewRequest(view,{...entry},...args));
  const closed = {...entry,status:"rejected"};
  assert.throws(() => reviewRequest({...view,entries:[closed]},closed,...args));
  assert.throws(() => reviewRequest(view,entry,"reject","刘工","2025-12-29","说明"));
  assert.throws(() => reviewRequest(view,entry,"reject","刘工","2026-01-02","  "));
});

test("按原始字节读文件并在读取前限制大小", async () => {
  assert.equal(await sourceHex(new Blob([Uint8Array.from([0,1,15,255,128])])), "00010fff80");
  await assert.rejects(sourceHex(new Blob([])), /768/);
  await assert.rejects(sourceHex({size:768*1024+1}), /768/);
  await assert.rejects(sourceHex({size:2,arrayBuffer:async()=>new ArrayBuffer(1)}), /不完整/);
});

test("泵曲线保留零流量、原单位、原文和换算，拒绝缺列及非法数", () => {
  const pump = points => payload("pump_curve", form({pump:"P",flow:"cubic_meter_per_hour",head:"centimeter",points}));
  const data = pump("0\t1200\r\n36.0\t1000");
  assert.equal(data.points[0].flow.raw_value,0);
  assert.equal(data.points[1].flow.raw_text,"36.0 m³/h");
  assert.equal(data.points[1].flow.si_value,0.01);
  assert.equal(data.points[1].head.si_value,10);
  for (const bad of ["0,1,2","1,","0,Infinity","0x03,1","1,1e400"]) assert.throws(() => pump(bad));
});

test("造价清单和设计年限转换，审图闭合与公式范围", () => {
  const price = payload("cost_table",form({name:"A",rows:"X01，管道，2，m，0.5",price:"cny_ten_thousand"}));
  assert.equal(price.rows[0].unit_price.si_value,5000);
  assert.equal(payload("feasibility_study", form({period:"3"})).design_return_period.si_unit,"year");
  assert.equal(payload("drawing_review_comment",form({closed:"on"})).closed,true);
  const storm = payload("local_storm_formula",form({a:"1",b:"0",c:"0",n:"1",minT:"1",maxT:"10",minD:"15",maxD:"120",from:"2025-02-01"}));
  assert.equal(storm.scope.min_duration_minutes,15);
  assert.equal(storm.scope.effective_until,null);
});
