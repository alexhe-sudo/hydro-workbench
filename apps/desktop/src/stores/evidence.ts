export const kinds = {
  feasibility_study: "可研结论",
  drawing_review_comment: "审图意见",
  local_storm_formula: "地方暴雨公式",
  pump_curve: "水泵曲线",
  cost_table: "造价表",
};
export type Kind = keyof typeof kinds;
export const states = { pending: "待复核", confirmed: "已确认", rejected: "已驳回" };
type Status = keyof typeof states;
export type Entry = {
  item: {
    project_id: string; evidence_id: string; base_date: string; raw_value: string; confidence: number;
    source: { file_name: string; content_blake3: string };
    locator: { page: number | null; table: string | null; row: number | null; item: string | null };
    payload: { kind: Kind } & Record<string, unknown>;
    audit: { action: "ingested" | "confirmed" | "rejected"; on: string; actor: string; note: string }[];
  };
  status: Status; fingerprint: string; flags: { code: string; detail: string }[];
};
export type EvidenceView = { revision: number; project_id: string; entries: Entry[] };
export type Decision = "confirm" | "reject";

export function checkView(view: EvidenceView, project: string, minRevision = 0) {
  const ids = new Set<string>();
  if (view.project_id !== project || !Number.isSafeInteger(view.revision) || view.revision < minRevision ||
    !Array.isArray(view.entries)) throw Error("资料版本或项目不匹配，请刷新。");
  for (const { item, fingerprint, status } of view.entries) {
    if (item.project_id !== project || !item.evidence_id || ids.has(item.evidence_id) ||
      !Object.hasOwn(states, status) || !Object.hasOwn(kinds, item.payload.kind) ||
      !/^[a-f0-9]{64}$/.test(fingerprint) || !/^[a-f0-9]{64}$/.test(item.source.content_blake3))
      throw Error("资料身份或内容指纹异常，请检查项目。");
    ids.add(item.evidence_id);
  }
  return view;
}

export async function sourceHex(file: File) {
  if (!file.size || file.size > 768 * 1024) throw Error("请选用非空且不超过 768 KiB 的原件。");
  const bytes = new Uint8Array(await file.arrayBuffer());
  if (bytes.length !== file.size) throw Error("原件读取不完整，请重新选择。");
  const hex = Array.from({length: 256}, (_, i) => i.toString(16).padStart(2, "0"));
  let result = "";
  for (const b of bytes) result += hex[b];
  return result;
}

export const units = {
  year: ["年", "year", 1],
  liter_per_second: ["L/s", "cubic_meter_per_second", 0.001],
  cubic_meter_per_hour: ["m³/h", "cubic_meter_per_second", 1 / 3600],
  cubic_meter_per_second: ["m³/s", "cubic_meter_per_second", 1],
  meter: ["m", "meter", 1],
  centimeter: ["cm", "meter", 0.01],
  millimeter: ["mm", "meter", 0.001],
  cny: ["元", "cny", 1],
  cny_ten_thousand: ["万元", "cny", 10000],
} as const;

function numeric(text: string) {
  const num = Number(text);
  if (!/^[+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?$/.test(text.trim()) || !Number.isFinite(num))
    throw Error("请核对数值列，不能留空或包含单位。");
  return num;
}

function quantity(raw: string, from: keyof typeof units) {
  const [symbol, to, factor] = units[from];
  const value = numeric(raw);
  const converted = value * factor;
  if (!Number.isFinite(converted)) throw Error("换算结果超出范围。");
  return {
    raw_text: raw + " " + symbol, raw_value: value, original_unit: from, si_unit: to, si_value: converted,
    conversion: { original_value: value, from, to, factor, offset: 0, converted_value: converted },
  };
}

function columns(text: string, count: number) {
  return text.trim().split(/\r?\n/).map((line, i) => {
    const cells = line.split(line.includes("\t") ? "\t" : /[,，]/).map(cell => cell.trim());
    if (cells.length !== count || cells.some(v => !v)) throw Error("第 " + (i + 1) + " 行需填满 " + count + " 列。");
    return cells;
  });
}

export function payload(kind: Kind, data: FormData) {
  const str = (key: string) => String(data.get(key) ?? "").trim();
  const num = (key: string) => numeric(str(key));
  const unit = (key: string) => str(key) as keyof typeof units;
  switch (kind) {
    case "feasibility_study":
      return { kind, conclusion: str("conclusion"), design_standard: str("standard") || null,
        reference_clause: str("clause") || null, design_return_period: str("period") ? quantity(str("period"), "year") : null };
    case "drawing_review_comment":
      return { kind, comment_no: str("comment"), target: str("target"), requirement: str("requirement"),
        response: str("response") || null, closed: data.has("closed") };
    case "pump_curve":
      return { kind, pump_id: str("pump"), rated_speed_rpm: str("speed") ? num("speed") : null,
        points: columns(str("points"), 2).map(([q, h]) => ({ flow: quantity(q, unit("flow")), head: quantity(h, unit("head")) })) };
    case "cost_table":
      return { kind, table_name: str("name"), rows: columns(str("rows"), 5).map(([item_code, description, qty, quantity_unit, price]) =>
        ({ item_code, description, quantity: numeric(qty), quantity_unit, unit_price: quantity(price, unit("price")) })) };
    case "local_storm_formula":
      return { kind, formula_id: str("formula"), source_note: str("source_note"), coefficient_unit: str("intensity"),
        time_unit: str("time"), params: { a: num("a"), b: num("b"), c: num("c"), n: num("n") },
        scope: { region_label: str("region"), effective_from: str("from"), effective_until: str("until") || null,
          min_return_period_years: num("minT"), max_return_period_years: num("maxT"),
          min_duration_minutes: num("minD"), max_duration_minutes: num("maxD") } };
  }
}

export function reviewRequest(view: EvidenceView, entry: Entry, decision: Decision, reviewer: string, reviewed_on: string, note: string) {
  if (entry.status !== "pending" || entry.item.project_id !== view.project_id || !view.entries.includes(entry))
    throw Error("资料状态已变化，请刷新。");
  if (!reviewer.trim() || !note.trim() || !reviewed_on || reviewed_on < entry.item.base_date)
    throw Error("请填写复核人、说明和不早于资料基准日的复核日期。");
  return { project_id: view.project_id, expected_revision: view.revision, evidence_id: entry.item.evidence_id,
    fingerprint: entry.fingerprint, reviewer: reviewer.trim(), reviewed_on, note: note.trim(), decision };
}
