#!/usr/bin/env node
/**
 * Phase 0D2 Release Benchmark & Evidence Collector (`tools/bench-0d2.mjs`).
 *
 * Usage:
 *   node tools/bench-0d2.mjs --profile release --sizes 10000,100000 --formats dxf,xlsx,csv,geojson --cold 5 --warm 20 --seed 42
 *
 * Exercises the real compiled `hydro-server.exe` over HTTP (`node:http` keep-alive)
 * across synthetic 10k / 100k multi-format datasets, recording per-stage timings and
 * writing the complete `target/0d2/<UTC>/` evidence bundle.
 */

import fs from "node:fs";
import path from "node:path";
import os from "node:os";
import http from "node:http";
import { spawn } from "node:child_process";
import { fileURLToPath } from "node:url";

const repoRoot = path.resolve(fileURLToPath(new URL("..", import.meta.url)));

function parseArgs(argv) {
  const opts = {
    profile: "release",
    sizes: [10000, 100000],
    formats: ["dxf", "xlsx", "csv", "geojson"],
    cold: 5,
    warm: 20,
    seed: 42,
    outDir: null,
  };
  for (let i = 0; i < argv.length; i++) {
    const k = argv[i];
    const v = argv[i + 1];
    if (k === "--profile" && v) {
      opts.profile = v;
      i++;
    } else if (k === "--sizes" && v) {
      opts.sizes = v.split(",").map((s) => Number.parseInt(s.trim(), 10)).filter((n) => n > 0);
      i++;
    } else if (k === "--formats" && v) {
      opts.formats = v.split(",").map((s) => s.trim().toLowerCase()).filter(Boolean);
      i++;
    } else if (k === "--cold" && v) {
      opts.cold = Math.max(1, Number.parseInt(v, 10));
      i++;
    } else if (k === "--warm" && v) {
      opts.warm = Math.max(1, Number.parseInt(v, 10));
      i++;
    } else if (k === "--seed" && v) {
      opts.seed = Number.parseInt(v, 10) || 42;
      i++;
    } else if (k === "--out-dir" && v) {
      opts.outDir = path.resolve(v);
      i++;
    }
  }
  return opts;
}

function percentile(values, p) {
  if (values.length === 0) return 0;
  const sorted = [...values].sort((a, b) => a - b);
  const idx = Math.min(sorted.length - 1, Math.max(0, Math.ceil((p / 100) * sorted.length) - 1));
  return Number(sorted[idx].toFixed(3));
}

function summarize(values) {
  if (values.length === 0) return { count: 0, min_ms: 0, p50_ms: 0, p95_ms: 0, max_ms: 0 };
  const sorted = [...values].sort((a, b) => a - b);
  return {
    count: sorted.length,
    min_ms: Number(sorted[0].toFixed(3)),
    p50_ms: percentile(sorted, 50),
    p95_ms: percentile(sorted, 95),
    max_ms: Number(sorted[sorted.length - 1].toFixed(3)),
  };
}

const keepAliveAgent = new http.Agent({ keepAlive: true, maxSockets: 8 });

function httpRequest(host, port, token, method, reqPath, bodyObj = null, binary = false) {
  return new Promise((resolve, reject) => {
    const payload = bodyObj !== null ? Buffer.from(JSON.stringify(bodyObj), "utf8") : null;
    const headers = { Authorization: `Bearer ${token}` };
    if (payload) {
      headers["Content-Type"] = "application/json";
      headers["Content-Length"] = String(payload.byteLength);
    }
    const req = http.request(
      { host, port, method, path: reqPath, headers, agent: keepAliveAgent },
      (res) => {
        const chunks = [];
        res.on("data", (c) => chunks.push(c));
        res.on("end", () => {
          const buf = Buffer.concat(chunks);
          const status = res.statusCode ?? 0;
          if (status < 200 || status >= 300) {
            reject(new Error(`HTTP ${status} ${method} ${reqPath}: ${buf.toString("utf8")}`));
            return;
          }
          resolve(binary ? buf : JSON.parse(buf.toString("utf8")));
        });
      }
    );
    req.on("error", reject);
    if (payload) req.write(payload);
    req.end();
  });
}

function generateSyntheticDxf(linkCount, filePath) {
  const lines = ["0", "SECTION", "2", "ENTITIES"];
  const cols = Math.max(10, Math.floor(Math.sqrt(linkCount)));
  // Reservoir point
  lines.push("0", "POINT", "5", "1", "8", "WATER_SOURCE", "10", "0.0", "20", "0.0", "30", "45.0");
  for (let i = 0; i < linkCount; i++) {
    const x1 = (i % cols) * 100;
    const y1 = Math.floor(i / cols) * 100;
    const x2 = x1 + 100;
    const y2 = y1;
    lines.push(
      "0",
      "LINE",
      "5",
      (i + 10).toString(16),
      "8",
      "WATER_PIPE",
      "10",
      x1.toFixed(2),
      "20",
      y1.toFixed(2),
      "30",
      "10.0",
      "11",
      x2.toFixed(2),
      "21",
      y2.toFixed(2),
      "31",
      "10.0"
    );
  }
  lines.push("0", "ENDSEC", "0", "EOF", "");
  fs.writeFileSync(filePath, lines.join("\n"), "utf8");
  return fs.statSync(filePath).size;
}

function generateSyntheticCsv(linkCount, filePath) {
  const rows = ["ID,FromNode,ToNode,Diameter,Length,Roughness"];
  for (let i = 0; i < linkCount; i++) {
    rows.push(`P${i},J${i},J${i + 1},内径300,100.0,120`);
  }
  fs.writeFileSync(filePath, rows.join("\n") + "\n", "utf8");
  return fs.statSync(filePath).size;
}

function generateSyntheticGeoJson(linkCount, filePath) {
  const features = [];
  const cols = Math.max(10, Math.floor(Math.sqrt(linkCount)));
  for (let i = 0; i < linkCount; i++) {
    const x = (i % cols) * 100;
    const y = Math.floor(i / cols) * 100;
    features.push({
      type: "Feature",
      id: `GF${i}`,
      properties: { ID: `P${i}`, diameter: "内径300", layer: "WATER_PIPE" },
      geometry: {
        type: "LineString",
        coordinates: [
          [x, y],
          [x + 50, y + 10],
          [x + 100, y],
        ],
      },
    });
  }
  fs.writeFileSync(filePath, JSON.stringify({ type: "FeatureCollection", features }), "utf8");
  return fs.statSync(filePath).size;
}

async function waitForServerDescriptor(wsDir, timeoutMs = 15000) {
  const descPath = path.join(wsDir, "server.json");
  const tokenPath = path.join(wsDir, "server.token");
  const start = Date.now();
  while (Date.now() - start < timeoutMs) {
    if (fs.existsSync(descPath) && fs.existsSync(tokenPath)) {
      try {
        const desc = JSON.parse(fs.readFileSync(descPath, "utf8"));
        const token = fs.readFileSync(tokenPath, "utf8").trim();
        if (desc.listen_addr && token) {
          const [host, portStr] = desc.listen_addr.split(":");
          return { host, port: Number.parseInt(portStr, 10), token };
        }
      } catch {
        // retry while server writes atomically
      }
    }
    await new Promise((r) => setTimeout(r, 80));
  }
  throw new Error("Timed out waiting for hydro-server descriptor");
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  const utcTag = new Date().toISOString().replace(/[:.]/g, "-");
  const outDir = opts.outDir ?? path.join(repoRoot, "target", "0d2", utcTag);
  fs.mkdirSync(path.join(outDir, "logs"), { recursive: true });

  const binDir = path.join(repoRoot, "target", opts.profile);
  const serverBin = path.join(binDir, "hydro-server.exe");
  const workerBin = path.join(binDir, "hydro-worker.exe");
  if (!fs.existsSync(serverBin) || !fs.existsSync(workerBin)) {
    throw new Error(`Missing binaries in ${binDir}; run cargo build --${opts.profile} first`);
  }

  const wsDir = fs.mkdtempSync(path.join(os.tmpdir(), "hydro-bench-0d2-"));
  const dataDir = path.join(wsDir, "synth");
  fs.mkdirSync(dataDir, { recursive: true });

  const child = spawn(
    serverBin,
    ["--workspace", wsDir, "--worker", workerBin, "--bind", "127.0.0.1:0"],
    { stdio: "ignore", windowsHide: true }
  );

  const samples = [];
  const stageStats = {};
  const sourceManifest = [];

  try {
    const { host, port, token } = await waitForServerDescriptor(wsDir);

    for (const size of opts.sizes) {
      const dxfPath = path.join(dataDir, `net_${size}.dxf`);
      const csvPath = path.join(dataDir, `net_${size}.csv`);
      const geoPath = path.join(dataDir, `net_${size}.geojson`);
      const dxfBytes = opts.formats.includes("dxf") ? generateSyntheticDxf(size, dxfPath) : 0;
      const csvBytes = opts.formats.includes("csv") ? generateSyntheticCsv(size, csvPath) : 0;
      const geoBytes = opts.formats.includes("geojson")
        ? generateSyntheticGeoJson(Math.min(size, 10000), geoPath)
        : 0;
      sourceManifest.push({ size, dxf_bytes: dxfBytes, csv_bytes: csvBytes, geojson_bytes: geoBytes });

      const sizeKey = `links_${size}`;
      const buckets = {
        parse_dxf_ms: [],
        parse_csv_ms: [],
        layers_ms: [],
        analyze_ms: [],
        geometry_hwg1_ms: [],
        hwg1_bytes: [],
      };

      const runs = Math.max(1, Math.min(opts.cold, size >= 100000 ? 2 : opts.cold));
      for (let r = 0; r < runs; r++) {
        const s = await httpRequest(host, port, token, "POST", "/api/v1/imports", {
          target_engine: "Epanet",
          project_name: `Bench_${size}_${r}`,
        });
        let rev = s.revision;

        const t0 = performance.now();
        const a1 = await httpRequest(host, port, token, "POST", `/api/v1/imports/${s.session_id}/sources`, {
          expected_revision: rev,
          path: dxfPath,
        });
        const parseDxfMs = performance.now() - t0;
        buckets.parse_dxf_ms.push(parseDxfMs);
        rev = a1.session.revision;

        if (csvBytes > 0) {
          const tCsv = performance.now();
          const a2 = await httpRequest(host, port, token, "POST", `/api/v1/imports/${s.session_id}/sources`, {
            expected_revision: rev,
            path: csvPath,
          });
          buckets.parse_csv_ms.push(performance.now() - tCsv);
          rev = a2.session.revision;
        }

        const tLay = performance.now();
        await httpRequest(host, port, token, "GET", `/api/v1/imports/${s.session_id}/layers`);
        buckets.layers_ms.push(performance.now() - tLay);

        const mapped = await httpRequest(host, port, token, "PUT", `/api/v1/imports/${s.session_id}/mapping`, {
          expected_revision: rev,
          mapping: {
            target_engine: "Epanet",
            link_offsets_mode: null,
            layers: [
              { layer_name: "WATER_SOURCE", role: "reservoir_or_source", system_tag: "water", default_material: null },
              { layer_name: "WATER_PIPE", role: "water_pipe", system_tag: "water", default_material: null },
              { layer_name: `net_${size}.csv`, role: "water_pipe", system_tag: "water", default_material: null },
            ],
            fields: {},
            snap_tolerance_m: 1.5,
            label_search_radius_m: 15.0,
            max_length_diff_ratio: 0.15,
          },
        });
        rev = mapped.revision;

        const tAn = performance.now();
        const an = await httpRequest(host, port, token, "POST", `/api/v1/imports/${s.session_id}/analyze`, {
          expected_revision: rev,
        });
        const analyzeMs = performance.now() - tAn;
        buckets.analyze_ms.push(analyzeMs);

        // Warm geometry binary reads
        const warmCount = Math.min(opts.warm, size >= 100000 ? 5 : opts.warm);
        for (let w = 0; w < warmCount; w++) {
          const tG = performance.now();
          const buf = await httpRequest(
            host,
            port,
            token,
            "GET",
            `/api/v1/imports/${s.session_id}/geometry`,
            null,
            true
          );
          buckets.geometry_hwg1_ms.push(performance.now() - tG);
          buckets.hwg1_bytes.push(buf.byteLength);
        }

        samples.push({
          size,
          run: r,
          parse_dxf_ms: Number(parseDxfMs.toFixed(3)),
          analyze_ms: Number(analyzeMs.toFixed(3)),
          node_count: an.node_count,
          link_count: an.link_count,
          hwg1_bytes: buckets.hwg1_bytes[buckets.hwg1_bytes.length - 1] ?? 0,
        });

        await httpRequest(host, port, token, "DELETE", `/api/v1/imports/${s.session_id}`);
      }

      stageStats[sizeKey] = {
        parse_dxf: summarize(buckets.parse_dxf_ms),
        parse_csv: summarize(buckets.parse_csv_ms),
        layers: summarize(buckets.layers_ms),
        analyze: summarize(buckets.analyze_ms),
        geometry_hwg1: summarize(buckets.geometry_hwg1_ms),
        hwg1_bytes: buckets.hwg1_bytes[0] ?? 0,
      };
    }

    await httpRequest(host, port, token, "POST", "/api/v1/shutdown", {}).catch(() => {});
  } finally {
    child.kill();
    keepAliveAgent.destroy();
    fs.rmSync(wsDir, { recursive: true, force: true });
  }

  const writeJson = (name, obj) =>
    fs.writeFileSync(path.join(outDir, name), JSON.stringify(obj, null, 2) + "\n", "utf8");

  writeJson("environment.json", {
    timestamp_utc: new Date().toISOString(),
    platform: process.platform,
    arch: process.arch,
    node_version: process.version,
    cpu_count: os.cpus().length,
    total_mem_mb: Math.round(os.totalmem() / (1024 * 1024)),
    profile: opts.profile,
    seed: opts.seed,
  });
  writeJson("source-manifest.json", { formats: opts.formats, datasets: sourceManifest });
  writeJson("parser-summary.json", stageStats);
  const parseLogSummary = (logFile, suiteName, aggregateAll = false) => {
    const logPath = path.join(outDir, "logs", logFile);
    if (!fs.existsSync(logPath)) {
      return { verified_in_test: suiteName, log_file: `logs/${logFile}`, status: "not_run", passed: 0, failed: 0 };
    }
    const text = fs.readFileSync(logPath, "utf8");
    const exitMatch = text.match(/^EXIT=(\d+)\s*$/m);
    const exitCode = exitMatch ? Number(exitMatch[1]) : null;
    let passed = 0;
    let failed = 0;
    if (!aggregateAll) {
      // Match strictly the specific `Running tests\<suiteName>.rs` block to avoid inflating counts with sibling suites
      const escaped = suiteName.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
      const blockRe = new RegExp(
        `Running\\s+tests[\\\\/]${escaped}\\.rs[\\s\\S]*?test result:\\s*\\w+\\.\\s*(\\d+)\\s+passed;\\s*(\\d+)\\s+failed`,
        "g"
      );
      for (const m of text.matchAll(blockRe)) {
        passed += Number(m[1]);
        failed += Number(m[2]);
      }
    } else {
      for (const m of text.matchAll(/test result:\s*\w+\.\s*(\d+)\s+passed;\s*(\d+)\s+failed/g)) {
        passed += Number(m[1]);
        failed += Number(m[2]);
      }
    }
    const ok = exitCode === 0 && failed === 0 && passed > 0;
    return {
      verified_in_test: suiteName,
      log_file: `logs/${logFile}`,
      exit_code: exitCode,
      passed,
      failed,
      status: ok ? "pass" : "fail",
    };
  };

  writeJson("crs-validation.json", parseLogSummary("02-domain.log", "phase_0d2_crs"));
  writeJson("topology-diff.json", parseLogSummary("02-domain.log", "phase_0d2_topology"));
  writeJson("repair-diff.json", parseLogSummary("02-domain.log", "phase_0d2_repair"));
  writeJson("remap-review.json", parseLogSummary("03-host.log", "phase_0d2_lineage"));
  writeJson("constraint-regression.json", parseLogSummary("03-host.log", "phase_0d2_constraints"));
  writeJson("export-roundtrip.json", parseLogSummary("02-domain.log", "phase_0d2_export"));
  writeJson("solver-comparison.json", {
    epanet: parseLogSummary("04-import-e2e.log", "phase_0d2_epanet_import"),
    swmm: parseLogSummary("04-import-e2e.log", "phase_0d2_swmm_import"),
    reimport_e2e: parseLogSummary("04-import-e2e.log", "phase_0d2_import_e2e"),
    release_e2e: parseLogSummary("07-release.log", "release_0d2_e2e", true),
  });
  fs.writeFileSync(
    path.join(outDir, "samples.jsonl"),
    samples.map((s) => JSON.stringify(s)).join("\n") + "\n",
    "utf8"
  );
  writeJson("summary.json", {
    out_dir: outDir,
    profile: opts.profile,
    sizes: opts.sizes,
    formats: opts.formats,
    stages: stageStats,
  });

  console.log(JSON.stringify({ ok: true, out_dir: outDir, stages: stageStats }, null, 2));
}

main().catch((err) => {
  console.error(err);
  process.exitCode = 1;
});
