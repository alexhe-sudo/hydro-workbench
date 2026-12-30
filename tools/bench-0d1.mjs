// 0D1 Release/Debug segmented benchmark harness.
// Usage:
//   node tools/bench-0d1.mjs --profile release --sizes 10000,100000 --cold 5 --warm 20 --format both --seed 42
import { spawn, execFileSync } from "node:child_process";
import { once } from "node:events";
import http from "node:http";
import { mkdir, mkdtemp, readFile, stat, writeFile, appendFile, rm } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import { join } from "node:path";
import os from "node:os";
import { setTimeout as sleep } from "node:timers/promises";
import assert from "node:assert/strict";

function parseArgs(argv) {
  const opts = {
    profile: "release",
    sizes: [10000, 100000],
    cold: 5,
    warm: 20,
    format: "both",
    seed: 42,
    skipFixtures: false,
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const next = () => argv[++i];
    if (a === "--profile") opts.profile = next();
    else if (a === "--sizes") opts.sizes = next().split(",").map((s) => Number(s.trim())).filter(Number.isFinite);
    else if (a === "--cold") opts.cold = Math.max(1, Number(next()));
    else if (a === "--warm") opts.warm = Math.max(0, Number(next()));
    else if (a === "--format") opts.format = next();
    else if (a === "--seed") opts.seed = Number(next());
    else if (a === "--skip-fixtures") opts.skipFixtures = true;
  }
  return opts;
}

function mulberry32(seed) {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function parseServerTiming(header) {
  const out = { queue: null, load: null, parse: null, assemble: null, encode: null, server_total: null };
  if (!header) return out;
  for (const part of header.split(",")) {
    const segs = part.trim().split(";");
    const name = segs[0]?.trim();
    const durSeg = segs.find((s) => s.trim().startsWith("dur="));
    if (name && durSeg && name in out) {
      const v = Number(durSeg.trim().slice(4));
      if (Number.isFinite(v)) out[name] = v;
    }
  }
  return out;
}

function decodeHwg1Check(buf) {
  const dv = new DataView(buf);
  assert.equal(dv.getUint32(0, true), 0x31475748, "HWG1 magic");
  assert.equal(dv.getUint16(4, true), 1, "HWG1 schema_version");
  const headerLen = dv.getUint32(8, true);
  const sectionCount = dv.getUint32(12, true);
  const payloadLen = dv.getUint32(20, true) * 4294967296 + dv.getUint32(16, true);
  assert.equal(headerLen + payloadLen, buf.byteLength, "HWG1 byteLength");
  const metaLen = dv.getUint32(24, true);
  const meta = JSON.parse(new TextDecoder().decode(new Uint8Array(buf, 28, metaLen)));
  const align8 = (n) => (n + 7) & ~7;
  const dirStart = 24 + align8(4 + metaLen);
  const secs = new Map();
  for (let i = 0; i < sectionCount; i++) {
    const b = dirStart + i * 24;
    const id = dv.getUint32(b, true);
    const off = dv.getUint32(b + 12, true) * 4294967296 + dv.getUint32(b + 8, true);
    const len = dv.getUint32(b + 20, true) * 4294967296 + dv.getUint32(b + 16, true);
    secs.set(id, { off: headerLen + off, len });
  }
  const n = meta.node_count;
  const m = meta.link_count;
  const mapXY = new Float64Array(n * 2);
  const mapSec = secs.get(2);
  for (let i = 0; i < n * 2; i++) mapXY[i] = dv.getFloat64(mapSec.off + i * 8, true);
  const fromArr = new Uint32Array(m);
  const toArr = new Uint32Array(m);
  const fromSec = secs.get(6);
  const toSec = secs.get(7);
  for (let i = 0; i < m; i++) {
    fromArr[i] = dv.getUint32(fromSec.off + i * 4, true);
    toArr[i] = dv.getUint32(toSec.off + i * 4, true);
  }
  assert.ok(mapXY.every(Number.isFinite), "all map_xy finite");
  assert.ok(fromArr.every((v) => v < n) && toArr.every((v) => v < n), "link endpoints in bounds");
  return { meta, node_count: n, link_count: m };
}

function decodeHwr1Check(buf) {
  const dv = new DataView(buf);
  assert.equal(dv.getUint32(0, true), 0x31525748, "HWR1 magic");
  assert.equal(dv.getUint16(4, true), 1, "HWR1 schema_version");
  const headerLen = dv.getUint32(8, true);
  const sectionCount = dv.getUint32(12, true);
  const metaLen = dv.getUint32(24, true);
  const meta = JSON.parse(new TextDecoder().decode(new Uint8Array(buf, 28, metaLen)));
  const align8 = (n) => (n + 7) & ~7;
  const dirStart = 24 + align8(4 + metaLen);
  const secs = new Map();
  for (let i = 0; i < sectionCount; i++) {
    const b = dirStart + i * 24;
    const id = dv.getUint32(b, true);
    const off = dv.getUint32(b + 12, true) * 4294967296 + dv.getUint32(b + 8, true);
    const len = dv.getUint32(b + 20, true) * 4294967296 + dv.getUint32(b + 16, true);
    secs.set(id, { off: headerLen + off, len });
  }
  const vSec = secs.get(2);
  const valSec = secs.get(3);
  const validity = new Uint8Array(buf, vSec.off, vSec.len);
  const values = new Float32Array(meta.frame_count * meta.element_count);
  for (let i = 0; i < values.length; i++) {
    values[i] = dv.getFloat32(valSec.off + i * 4, true);
  }
  const get = (localFrame, elemIdx) => {
    const cell = localFrame * meta.element_count + elemIdx;
    if ((validity[cell >> 3] & (1 << (cell & 7))) === 0) return null;
    const v = values[cell];
    return Number.isFinite(v) ? v : null;
  };
  return { meta, headerLen, secs, get };
}

function combModel(n) {
  const nodes = ["[JUNCTIONS]"], links = ["[PIPES]"], xy = ["[COORDINATES]", "R 0 0"];
  for (let i = 0; i < n; i++) {
    const y = i % 100;
    const parent = i === 0 ? "R" : "J" + (i - (y ? 1 : 100));
    nodes.push("J" + i + " 0 0.001");
    links.push("P" + i + " " + parent + " J" + i + " 100 " + (y ? 150 : 600) + " 120");
    xy.push("J" + i + " " + (Math.floor(i / 100) + 1) * 100 + " " + y * 100);
  }
  return [...nodes, "[RESERVOIRS]", "R 50", ...links, ...xy, "[OPTIONS]", "UNITS LPS",
    "HEADLOSS H-W", "[TIMES]", "DURATION 0", "[END]", ""].join("\n");
}

function summarize(values) {
  const valid = values.filter((v) => typeof v === "number" && Number.isFinite(v)).sort((a, b) => a - b);
  if (valid.length === 0) return { count: 0, p50: null, p95: null, max: null, min: null };
  const pct = (q) => Number(valid[Math.min(valid.length - 1, Math.floor((valid.length - 1) * q))].toFixed(2));
  return {
    count: valid.length,
    min: Number(valid[0].toFixed(2)),
    p50: pct(0.5),
    p95: pct(0.95),
    max: Number(valid[valid.length - 1].toFixed(2)),
  };
}

async function spawnServer(binDir, workDir) {
  const server = spawn(
    join(binDir, "hydro-server.exe"),
    ["--workspace", workDir, "--bind", "127.0.0.1:0", "--worker", join(binDir, "hydro-worker.exe")],
    { windowsHide: true, stdio: "ignore" }
  );
  const exited = once(server, "exit");
  const descPath = join(workDir, "server.json");
  for (let i = 0; i < 400 && server.exitCode === null; i++) {
    try { await readFile(descPath); break; } catch (err) { if (err.code !== "ENOENT") throw err; }
    await sleep(50);
  }
  const info = JSON.parse(await readFile(descPath, "utf8"));
  assert.equal(info.pid, server.pid);
  assert.match(info.listen_addr, /^127\.0\.0\.1:\d+$/);
  const [host, portStr] = info.listen_addr.split(":");
  const port = Number(portStr);
  const agent = new http.Agent({ keepAlive: true, maxSockets: 8 });
  const token = (await readFile(join(workDir, "server.token"), "utf8")).trim();
  const baseHeaders = {
    authorization: `Bearer ${token}`,
    "content-type": "application/json",
    "accept-encoding": "identity",
  };

  async function reqRaw(route, body, methodOverride) {
    const method = methodOverride ?? (body !== undefined ? "POST" : "GET");
    const payloadBuf = body !== undefined ? Buffer.from(JSON.stringify(body), "utf8") : null;
    const reqHeaders = payloadBuf
      ? { ...baseHeaders, "content-length": String(payloadBuf.byteLength) }
      : { ...baseHeaders };
    const t0 = performance.now();
    const { status, resHeaders, buf, t1, t2 } = await new Promise((resolve, reject) => {
      const req = http.request(
        {
          host,
          port,
          path: `/api/v1/${route}`,
          method,
          headers: reqHeaders,
          agent,
          timeout: 180000,
        },
        (res) => {
          const tHeaders = performance.now();
          const chunks = [];
          res.on("data", (chunk) => chunks.push(chunk));
          res.on("end", () => {
            const tEnd = performance.now();
            const joined = Buffer.concat(chunks);
            const ab = joined.buffer.slice(joined.byteOffset, joined.byteOffset + joined.byteLength);
            resolve({
              status: res.statusCode ?? 0,
              resHeaders: res.headers,
              buf: ab,
              t1: tHeaders,
              t2: tEnd,
            });
          });
          res.on("error", reject);
        }
      );
      req.on("timeout", () => req.destroy(new Error(`timeout on ${route}`)));
      req.on("error", reject);
      if (payloadBuf) req.write(payloadBuf);
      req.end();
    });
    if (status < 200 || status >= 300) {
      throw new Error(`${route} HTTP ${status} ${new TextDecoder().decode(buf).slice(0, 300)}`);
    }
    const stHeader = Array.isArray(resHeaders["server-timing"])
      ? resHeaders["server-timing"].join(", ")
      : (resHeaders["server-timing"] ?? null);
    const serverTiming = parseServerTiming(stHeader);
    return {
      buf,
      bytes: buf.byteLength,
      contentType: String(resHeaders["content-type"] ?? ""),
      headers_ms: t1 - t0,
      body_receive_ms: t2 - t1,
      request_ms: t2 - t0,
      serverTiming,
      transport_residual_ms:
        serverTiming.server_total !== null ? Math.max(0, (t2 - t0) - serverTiming.server_total) : null,
    };
  }

  async function reqJson(route, body) {
    const raw = await reqRaw(route, body);
    const t2 = performance.now();
    const text = new TextDecoder().decode(raw.buf);
    const t3 = performance.now();
    const value = route === "shutdown" ? null : JSON.parse(text);
    const t4 = performance.now();
    return {
      ...raw,
      value,
      utf8_ms: t3 - t2,
      json_parse_ms: t4 - t3,
      decode_ms: t4 - t2,
    };
  }

  async function close() {
    if (server.exitCode === null) {
      await reqRaw("shutdown", {}).catch(() => {});
    }
    agent.destroy();
    const timer = setTimeout(() => server.kill(), 5000);
    try { await exited; } finally { clearTimeout(timer); }
  }

  return { server, info, reqRaw, reqJson, close };
}

function safeCmd(cmd, args) {
  try {
    return execFileSync(cmd, args, { encoding: "utf8", timeout: 5000 }).trim();
  } catch {
    return null;
  }
}

const opts = parseArgs(process.argv.slice(2));
const root = fileURLToPath(new URL("../", import.meta.url));
const binDir = join(root, "target", opts.profile);
const tsLabel = new Date().toISOString().replace(/[:.]/g, "-");
const outDir = join(root, "target", "0d1", tsLabel);
await mkdir(join(outDir, "logs"), { recursive: true });

const envInfo = {
  timestamp: new Date().toISOString(),
  profile: opts.profile,
  sizes: opts.sizes,
  cold_samples: opts.cold,
  warm_samples: opts.warm,
  format: opts.format,
  seed: opts.seed,
  hostname: os.hostname(),
  platform: `${os.platform()} ${os.release()} ${os.arch()}`,
  cpu: os.cpus()[0]?.model ?? "unknown",
  cpu_cores: os.cpus().length,
  total_memory_bytes: os.totalmem(),
  node_version: process.version,
  rustc_version: safeCmd("rustc", ["--version"]),
  cargo_version: safeCmd("cargo", ["--version"]),
  real_large_project_status: "待实测（当前仓库未附带已授权十万级真实工程，仅含合成大网与官方 fixtures）",
};
await writeFile(join(outDir, "environment.json"), JSON.stringify(envInfo, null, 2));

const samplesFile = join(outDir, "samples.jsonl");
const allSamples = [];
async function recordSample(sample) {
  allSamples.push(sample);
  await appendFile(samplesFile, JSON.stringify(sample) + "\n");
}

const rng = mulberry32(opts.seed);
const formats = opts.format === "both" ? ["json", "binary"] : [opts.format];

// Pre-generate synthetic INP files once per scale in outDir/inputs
const inpDir = join(outDir, "inputs");
await mkdir(inpDir, { recursive: true });
const inpMeta = new Map();
for (const n of opts.sizes) {
  const inpPath = join(inpDir, `comb-${n}.inp`);
  const text = combModel(n);
  await writeFile(inpPath, text);
  inpMeta.set(n, { inpPath, inpBytes: Buffer.byteLength(text) });
}

for (const n of opts.sizes) {
  const { inpPath, inpBytes } = inpMeta.get(n);
  // Cold process samples: fresh workspace & fresh hydro-server per sample, alternating format order
  for (let c = 0; c < opts.cold; c++) {
    const workDir = await mkdtemp(join(outDir, `cold-${n}-s${c + 1}-`));
    const srv = await spawnServer(binDir, workDir);
    try {
      const created = await srv.reqJson("projects", { name: `0D1-${n}-c${c + 1}`, inp_path: inpPath });
      const sid = created.value.root_scenario.scenario_id;
      const order = c % 2 === 0 ? formats : [...formats].reverse();
      for (const fmt of order) {
        if (fmt === "json") {
          const r = await srv.reqJson(`scenarios/${sid}/network-view`);
          assert.equal(r.value.nodes.length, n + 1);
          assert.equal(r.value.links.length, n);
          await recordSample({
            profile: opts.profile,
            model: `comb-${n}`,
            engine: "epanet",
            sample: c + 1,
            cache: "cold_process_first_load",
            format: "json-v0",
            nodes: n + 1,
            links: n,
            timing_ms: {
              import: Number(created.request_ms.toFixed(2)),
              queue: r.serverTiming.queue,
              load: r.serverTiming.load,
              parse: r.serverTiming.parse,
              assemble: r.serverTiming.assemble,
              encode: r.serverTiming.encode,
              server_total: r.serverTiming.server_total,
              receive: Number(r.request_ms.toFixed(2)),
              transport_residual: r.transport_residual_ms !== null ? Number(r.transport_residual_ms.toFixed(2)) : null,
              utf8: Number(r.utf8_ms.toFixed(2)),
              json_parse: Number(r.json_parse_ms.toFixed(2)),
              decode: Number(r.decode_ms.toFixed(2)),
              total_e2e: Number((r.request_ms + r.decode_ms).toFixed(2)),
            },
            bytes: { inp: inpBytes, payload: r.bytes },
            correctness_passed: true,
          });
        } else {
          const r = await srv.reqRaw(`scenarios/${sid}/network-geometry`);
          const tDec = performance.now();
          const decoded = decodeHwg1Check(r.buf);
          const decodeMs = performance.now() - tDec;
          assert.equal(decoded.node_count, n + 1);
          assert.equal(decoded.link_count, n);
          await recordSample({
            profile: opts.profile,
            model: `comb-${n}`,
            engine: "epanet",
            sample: c + 1,
            cache: "cold_process_first_load",
            format: "binary-v1",
            nodes: n + 1,
            links: n,
            timing_ms: {
              import: Number(created.request_ms.toFixed(2)),
              queue: r.serverTiming.queue,
              load: r.serverTiming.load,
              parse: r.serverTiming.parse,
              assemble: r.serverTiming.assemble,
              encode: r.serverTiming.encode,
              server_total: r.serverTiming.server_total,
              receive: Number(r.request_ms.toFixed(2)),
              transport_residual: r.transport_residual_ms !== null ? Number(r.transport_residual_ms.toFixed(2)) : null,
              decode: Number(decodeMs.toFixed(2)),
              total_e2e: Number((r.request_ms + decodeMs).toFixed(2)),
            },
            bytes: { inp: inpBytes, payload: r.bytes },
            correctness_passed: true,
          });
        }
      }

      // On last cold server, also run warm samples (3 warmup + warm measured) and loopback memory control
      if (c === opts.cold - 1 && opts.warm > 0) {
        let lastJsonBytes = 0;
        let lastBinBytes = 0;
        for (let w = 0; w < 3; w++) {
          if (formats.includes("json")) await srv.reqJson(`scenarios/${sid}/network-view`);
          if (formats.includes("binary")) await srv.reqRaw(`scenarios/${sid}/network-geometry`);
        }
        for (let w = 0; w < opts.warm; w++) {
          const wOrder = w % 2 === 0 ? formats : [...formats].reverse();
          for (const fmt of wOrder) {
            if (fmt === "json") {
              const r = await srv.reqJson(`scenarios/${sid}/network-view`);
              lastJsonBytes = r.bytes;
              await recordSample({
                profile: opts.profile,
                model: `comb-${n}`,
                engine: "epanet",
                sample: w + 1,
                cache: "warm",
                format: "json-v0",
                nodes: n + 1,
                links: n,
                timing_ms: {
                  queue: r.serverTiming.queue,
                  load: r.serverTiming.load,
                  parse: r.serverTiming.parse,
                  assemble: r.serverTiming.assemble,
                  encode: r.serverTiming.encode,
                  server_total: r.serverTiming.server_total,
                  receive: Number(r.request_ms.toFixed(2)),
                  transport_residual: r.transport_residual_ms !== null ? Number(r.transport_residual_ms.toFixed(2)) : null,
                  decode: Number(r.decode_ms.toFixed(2)),
                  total_e2e: Number((r.request_ms + r.decode_ms).toFixed(2)),
                },
                bytes: { payload: r.bytes },
                correctness_passed: true,
              });
            } else {
              const r = await srv.reqRaw(`scenarios/${sid}/network-geometry`);
              lastBinBytes = r.bytes;
              const tDec = performance.now();
              decodeHwg1Check(r.buf);
              const decodeMs = performance.now() - tDec;
              await recordSample({
                profile: opts.profile,
                model: `comb-${n}`,
                engine: "epanet",
                sample: w + 1,
                cache: "warm",
                format: "binary-v1",
                nodes: n + 1,
                links: n,
                timing_ms: {
                  queue: r.serverTiming.queue,
                  load: r.serverTiming.load,
                  parse: r.serverTiming.parse,
                  assemble: r.serverTiming.assemble,
                  encode: r.serverTiming.encode,
                  server_total: r.serverTiming.server_total,
                  receive: Number(r.request_ms.toFixed(2)),
                  transport_residual: r.transport_residual_ms !== null ? Number(r.transport_residual_ms.toFixed(2)) : null,
                  decode: Number(decodeMs.toFixed(2)),
                  total_e2e: Number((r.request_ms + decodeMs).toFixed(2)),
                },
                bytes: { payload: r.bytes },
                correctness_passed: true,
              });
            }
          }
        }
        // Pre-encoded memory loopback control at matching byte sizes
        for (const [label, sz] of [["json-size-control", lastJsonBytes], ["binary-size-control", lastBinBytes]]) {
          if (sz <= 0) continue;
          const r = await srv.reqRaw(`bench/loopback-bytes?bytes=${sz}`);
          await recordSample({
            profile: opts.profile,
            model: `comb-${n}`,
            engine: "control",
            sample: 1,
            cache: "loopback_control",
            format: label,
            nodes: n + 1,
            links: n,
            timing_ms: {
              server_total: r.serverTiming.server_total,
              receive: Number(r.request_ms.toFixed(2)),
              transport_residual: r.transport_residual_ms !== null ? Number(r.transport_residual_ms.toFixed(2)) : null,
            },
            bytes: { payload: r.bytes },
            correctness_passed: true,
          });
        }
      }
    } finally {
      await srv.close();
      await rm(workDir, { recursive: true, force: true }).catch(() => {});
    }
  }
}

// Fixture matrix: Net1 (24h), Example1 (SWMM), epanet_us_dw (US units), partial.inp, mixed-diameters.inp
const correctnessDiff = [];
if (!opts.skipFixtures) {
  const fixWork = await mkdtemp(join(outDir, "fixtures-"));
  const srv = await spawnServer(binDir, fixWork);
  try {
    const fixtureCases = [
      { name: "Net1", rel: "fixtures/0a2/Net1.inp", type: "Normal", metric: "pressure_mpa", elem: "10" },
      { name: "Example1", rel: "fixtures/0a4/Example1.inp", type: "DrainageCheck", metric: "fill_ratio", elem: "1" },
      { name: "epanet_us_dw", rel: "fixtures/0a1/epanet_us_dw.inp", type: "Normal", metric: "pressure_mpa", elem: "J10" },
      { name: "mixed-diameters", rel: "fixtures/0c2/mixed-diameters.inp", type: "DrainageCheck", metric: "fill_ratio", elem: "LARGE" },
    ];
    for (const fc of fixtureCases) {
      const fullPath = join(root, fc.rel);
      const created = await srv.reqJson("projects", {
        name: `0D1-fix-${fc.name}`,
        inp_path: fullPath,
        scenario_type: fc.type,
      });
      const sid = created.value.root_scenario.scenario_id;
      const run1 = await srv.reqJson(`scenarios/${sid}/run-admin`, { force_rerun: true });
      const run2 = await srv.reqJson(`scenarios/${sid}/run-admin`, { force_rerun: false });
      assert.equal(run1.value.run.status, "success", `${fc.name} run1 failed`);
      assert.equal(
        run2.value.run.cache_hit_source_run_id,
        run1.value.run.run_id,
        `${fc.name} run2 should hit L1 cache`
      );
      const rid = run1.value.run.run_id;
      const rmeta = await srv.reqJson(`scenarios/${sid}/runs/${rid}/result-meta`);
      const frameCount = rmeta.value.frame_count;
      let randomSliceMs = [];
      let seqSliceMs = [];
      if (rmeta.value.has_chunks && frameCount > 0) {
        const starts = [0, Math.floor(frameCount / 2), Math.max(0, frameCount - 1)];
        for (let k = 0; k < 5; k++) starts.push(Math.floor(rng() * frameCount));
        for (const st of starts) {
          const cnt = Math.min(8, frameCount - st);
          const sr = await srv.reqRaw(
            `scenarios/${sid}/runs/${rid}/result-slice?metric=${fc.metric}&start=${st}&count=${cnt}`
          );
          decodeHwr1Check(sr.buf);
          randomSliceMs.push(sr.request_ms);
        }
        for (let st = 0; st < frameCount; st += 8) {
          const cnt = Math.min(8, frameCount - st);
          const sr = await srv.reqRaw(
            `scenarios/${sid}/runs/${rid}/result-slice?metric=${fc.metric}&start=${st}&count=${cnt}`
          );
          decodeHwr1Check(sr.buf);
          seqSliceMs.push(sr.request_ms);
        }
      }
      let seriesLen = null;
      let seriesSliceExactMatch = null;
      let expectedFrames = frameCount;
      let comparedFrames = 0;
      let mismatchCount = 0;
      if (fc.elem && rmeta.value.has_chunks && frameCount > 0) {
        const ser = await srv.reqJson(
          `scenarios/${sid}/runs/${rid}/result-series?metric=${fc.metric}&element=${encodeURIComponent(fc.elem)}`
        );
        seriesLen = ser.value.points.length;
        assert.equal(
          seriesLen,
          frameCount,
          `${fc.name}: result-series length ${seriesLen} != frame_count ${frameCount}`
        );
        const gRaw = await srv.reqRaw(`scenarios/${sid}/network-geometry`);
        const gDv = new DataView(gRaw.buf);
        const gHeaderLen = gDv.getUint32(8, true);
        const gSecCount = gDv.getUint32(12, true);
        const gMetaLen = gDv.getUint32(24, true);
        const gDirStart = 24 + ((4 + gMetaLen + 7) & ~7);
        const gSecs = new Map();
        for (let i = 0; i < gSecCount; i++) {
          const b = gDirStart + i * 24;
          const id = gDv.getUint32(b, true);
          const off = gDv.getUint32(b + 12, true) * 4294967296 + gDv.getUint32(b + 8, true);
          const len = gDv.getUint32(b + 20, true) * 4294967296 + gDv.getUint32(b + 16, true);
          gSecs.set(id, { off: gHeaderLen + off, len });
        }
        const isLink = ser.value.element_kind === "link";
        const offSec = gSecs.get(isLink ? 14 : 12);
        const bytesSec = gSecs.get(isLink ? 15 : 13);
        const cnt = offSec.len / 4 - 1;
        const td = new TextDecoder();
        let elemIdx = -1;
        for (let i = 0; i < cnt; i++) {
          const s0 = gDv.getUint32(offSec.off + i * 4, true);
          const s1 = gDv.getUint32(offSec.off + (i + 1) * 4, true);
          const idStr = td.decode(new Uint8Array(gRaw.buf, bytesSec.off + s0, s1 - s0));
          if (idStr.toUpperCase() === fc.elem.toUpperCase()) {
            elemIdx = i;
            break;
          }
        }
        assert.ok(elemIdx >= 0, `${fc.name}: element ${fc.elem} not found in HWG1`);
        const step = Math.max(1, rmeta.value.time_chunk_frames || 16);
        for (let st = 0; st < frameCount; st += step) {
          const sliceCnt = Math.min(step, frameCount - st);
          const sRaw = await srv.reqRaw(
            `scenarios/${sid}/runs/${rid}/result-slice?metric=${fc.metric}&start=${st}&count=${sliceCnt}`
          );
          const dec = decodeHwr1Check(sRaw.buf);
          assert.equal(dec.meta.scenario_id, sid, `${fc.name} slice scenario_id mismatch`);
          assert.equal(dec.meta.run_id, rid, `${fc.name} slice run_id mismatch`);
          assert.equal(dec.meta.metric, fc.metric, `${fc.name} slice metric mismatch`);
          assert.equal(dec.meta.element_kind, ser.value.element_kind, `${fc.name} slice element_kind mismatch`);
          assert.equal(dec.meta.frame_start, st, `${fc.name} slice frame_start mismatch`);
          assert.equal(dec.meta.frame_count, sliceCnt, `${fc.name} slice frame_count mismatch`);
          assert.equal(dec.meta.element_count, cnt, `${fc.name} slice element_count mismatch`);
          const timeSec = dec.secs.get(1);
          const sDv = new DataView(sRaw.buf);
          for (let f = 0; f < dec.meta.frame_count; f++) {
            const globalF = st + f;
            const sliceTime = sDv.getInt32(timeSec.off + f * 4, true);
            const pt = ser.value.points[globalF];
            if (sliceTime !== pt.time_seconds) {
              mismatchCount += 1;
            }
            const sv = dec.get(f, elemIdx);
            const pv = pt.value;
            if (sv === null) {
              if (pv !== null) mismatchCount += 1;
            } else if (pv === null || Math.abs(sv - pv) >= 1e-5) {
              mismatchCount += 1;
            }
            comparedFrames += 1;
          }
        }
        assert.equal(
          comparedFrames,
          expectedFrames,
          `${fc.name}: compared_frames ${comparedFrames} != expected_frames ${expectedFrames}`
        );
        assert.equal(
          mismatchCount,
          0,
          `${fc.name}: found ${mismatchCount} frame mismatches across ${comparedFrames} frames`
        );
        seriesSliceExactMatch = comparedFrames === expectedFrames && mismatchCount === 0;
      }
      const chunkBinPath = join(run1.value.run.artifact_dir, "results.bin");
      const chunkBytes = await stat(chunkBinPath).then((s) => s.size).catch(() => 0);
      const diffOk =
        JSON.stringify(run1.value.evaluation.rule_outcomes) ===
        JSON.stringify(run2.value.evaluation.rule_outcomes);
      assert.ok(diffOk, `${fc.name} cached evaluation must match original 100%`);
      correctnessDiff.push({
        fixture: fc.name,
        run1_id: rid,
        run2_cache_hit_source: run2.value.run.cache_hit_source_run_id,
        force_solve_ms: Number(run1.request_ms.toFixed(2)),
        cached_run_ms: Number(run2.request_ms.toFixed(2)),
        has_chunks: rmeta.value.has_chunks,
        frame_count: frameCount,
        expected_frames: expectedFrames,
        compared_frames: comparedFrames,
        mismatch_count: mismatchCount,
        chunk_bin_bytes: chunkBytes,
        random_slice_ms: summarize(randomSliceMs),
        sequential_slice_ms: summarize(seqSliceMs),
        series_points: seriesLen,
        series_slice_exact_match: seriesSliceExactMatch,
        rule_outcomes_exact_match: diffOk,
      });
    }
  } finally {
    await srv.close();
    await rm(fixWork, { recursive: true, force: true }).catch(() => {});
  }
}

await writeFile(join(outDir, "correctness-diff.json"), JSON.stringify(correctnessDiff, null, 2));

// Build grouped summary
const groups = new Map();
for (const s of allSamples) {
  const key = `${s.model}|${s.cache}|${s.format}`;
  if (!groups.has(key)) groups.set(key, []);
  groups.get(key).push(s);
}
const summary = {
  output_dir: outDir,
  environment: envInfo,
  groups: {},
  ratios: {},
  fixtures: correctnessDiff,
};
for (const [key, list] of groups) {
  summary.groups[key] = {
    samples: list.length,
    payload_bytes: list[0]?.bytes?.payload ?? null,
    receive_ms: summarize(list.map((x) => x.timing_ms.receive)),
    server_total_ms: summarize(list.map((x) => x.timing_ms.server_total)),
    decode_ms: summarize(list.map((x) => x.timing_ms.decode)),
    total_e2e_ms: summarize(list.map((x) => x.timing_ms.total_e2e)),
    transport_residual_ms: summarize(list.map((x) => x.timing_ms.transport_residual)),
  };
}
for (const n of opts.sizes) {
  const jCold = summary.groups[`comb-${n}|cold_process_first_load|json-v0`];
  const bCold = summary.groups[`comb-${n}|cold_process_first_load|binary-v1`];
  const jWarm = summary.groups[`comb-${n}|warm|json-v0`];
  const bWarm = summary.groups[`comb-${n}|warm|binary-v1`];
  summary.ratios[`comb-${n}`] = {
    payload_size_ratio:
      jCold && bCold ? Number((bCold.payload_bytes / jCold.payload_bytes).toFixed(4)) : null,
    cold_e2e_p95_reduction_pct:
      jCold?.total_e2e_ms.p95 && bCold?.total_e2e_ms.p95
        ? Number(((1 - bCold.total_e2e_ms.p95 / jCold.total_e2e_ms.p95) * 100).toFixed(2))
        : null,
    warm_e2e_p95_reduction_pct:
      jWarm?.total_e2e_ms.p95 && bWarm?.total_e2e_ms.p95
        ? Number(((1 - bWarm.total_e2e_ms.p95 / jWarm.total_e2e_ms.p95) * 100).toFixed(2))
        : null,
  };
}

await writeFile(join(outDir, "summary.json"), JSON.stringify(summary, null, 2));
console.log(JSON.stringify({ output_dir: outDir, ratios: summary.ratios, fixtures_passed: correctnessDiff.length }, null, 2));
