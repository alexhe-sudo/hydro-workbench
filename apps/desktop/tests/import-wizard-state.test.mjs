// Phase 0D2 Cleaning Wizard Store interaction-guard regression tests.
// Verifies: session+revision+generation gating, stale response drop, double-submit lock,
// project-switch isolation, repair failure snapshot preservation, cancel settles pending promises,
// and post-commit explicit scenario binding (`0D2-P0-15`, `0D2-P0-19`, `0D2-P0-25`).
// Run: node apps/desktop/tests/import-wizard-state.test.mjs

import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(fileURLToPath(new URL("../../..", import.meta.url)));
const desktopDir = path.join(root, "apps", "desktop");
const lib = createRequire(path.join(desktopDir, "package.json"));
const ts = lib("typescript");
const vue = lib("vue");

function loadTsModule(relPath, mocks = {}) {
  const full = path.join(desktopDir, "src", relPath);
  const src = readFileSync(full, "utf8");
  const transpiled = ts
    .transpileModule(src, {
      compilerOptions: {
        module: ts.ModuleKind.CommonJS,
        target: ts.ScriptTarget.ES2022,
        esModuleInterop: true,
      },
    })
    .outputText;
  const exportsObj = {};
  const moduleObj = { exports: exportsObj };
  const customRequire = (id) => {
    if (id === "vue") return vue;
    if (id in mocks) return mocks[id];
    throw new Error(`Unexpected require(${id}) in ${relPath}`);
  };
  new Function("require", "module", "exports", transpiled)(
    customRequire,
    moduleObj,
    exportsObj
  );
  return moduleObj.exports;
}

const geomMod = loadTsModule("rendering/geometryBuffers.ts");

function makeSession(id, rev, projectId = null) {
  return {
    session_id: id,
    project_id: projectId,
    base_scenario_id: null,
    target_engine: "Epanet",
    status: "draft",
    revision: rev,
    source_count: 1,
    sources: [],
    snapshot_id: `hgs-${rev}`,
    node_count: 3,
    link_count: 2,
    counts: { red: 0, yellow: 0, green: 2, blocking: 0 },
    pending_dependency_reviews: 0,
    export_token_valid: false,
    can_undo: rev > 1,
  };
}

function createDeferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

(async () => {
  const store = loadTsModule("stores/importWizard.ts", {
    "../api/import": { importApi: {} },
    "../rendering/geometryBuffers": geomMod,
    "../rendering/ImportOverlayLayer": {},
  });

  // 1. Stale revision issue response MUST be dropped
  {
    const slowOldIssues = createDeferred();
    let callIdx = 0;
    store.setImportWizardApiForTesting({
      createImportSession: async () => makeSession("sess-1", 1, "proj-A"),
      listImportIssues: async () => {
        callIdx += 1;
        if (callIdx === 1) return slowOldIssues.promise;
        return {
          session_id: "sess-1",
          revision: 3,
          total: 0,
          page: 1,
          page_size: 100,
          counts: { red: 0, yellow: 0, green: 5, blocking: 0 },
          items: [],
        };
      },
    });
    store.openImportWizard({ projectId: "proj-A", targetEngine: "Epanet" });
    assert.equal(await store.createImportSession("Epanet"), true);
    const pOld = store.loadIssues(1);
    store.importWizardState.session = makeSession("sess-1", 3, "proj-A");
    assert.equal(await store.loadIssues(1), true);
    slowOldIssues.resolve({
      session_id: "sess-1",
      revision: 1,
      total: 1,
      page: 1,
      page_size: 100,
      counts: { red: 1, yellow: 0, green: 0, blocking: 1 },
      items: [{ issue_id: "OLD-1", rule_id: "DIA-01", severity: "red", object_uids: [], sources: [], message: "stale", proposed_repairs: [], blocking: true }],
    });
    assert.equal(await pOld, false, "older revision response must be dropped");
    assert.equal(store.importWizardState.issuePage.revision, 3);
    assert.equal(store.importWizardState.issuePage.items.length, 0);
  }

  // 2. Double-click commit MUST NOT create duplicate scenarios
  {
    const commitDeferred = createDeferred();
    let commitCalls = 0;
    let boundCommits = [];
    store.setImportWizardCommitHooks({
      onCommitted: async (res, autoRun) => {
        boundCommits.push({ res, autoRun });
      },
    });
    store.setImportWizardApiForTesting({
      createImportSession: async () => makeSession("sess-2", 2, "proj-A"),
      previewImportExport: async () => ({
        session_id: "sess-2",
        revision: 3,
        preview_token: "tok-1",
        expires_at: "2099-01-01T00:00:00Z",
        engine: "Epanet",
        graph_hash: "blake3:g",
        inp_hash: "blake3:i",
        node_count: 3,
        link_count: 2,
        total_length_m: 100,
        source_coverage_ratio: 1,
        unresolved_blockers: [],
        unresolved_dependency_impacts: [],
        explicit_defaults: [],
        readiness: {
          cleaning_rules_clear: true,
          model_parseable: true,
          pre_solve_valid: true,
          solve_status: "not_run",
          compliance_status: "not_evaluated",
        },
        inp_preview_lines: ["[TITLE]"],
      }),
      commitImport: async ({expected_revision, preview_token}) => {
        assert.equal(expected_revision, 3);
        assert.equal(preview_token, "tok-1");
        commitCalls += 1;
        return commitDeferred.promise;
      },
    });
    store.openImportWizard({ projectId: "proj-A", targetEngine: "Epanet" });
    await store.createImportSession("Epanet");
    await store.previewExport("Test");
    const c1 = store.commitImport({ scenarioName: "S1", autoRun: true });
    const c2 = store.commitImport({ scenarioName: "S1", autoRun: true });
    assert.equal(await c2, null, "second concurrent commit click must be rejected by lock");
    assert.equal(commitCalls, 1, "backend commitImport must only be called once");
    commitDeferred.resolve({
      project_id: "proj-A",
      scenario_id: "sc-new-99",
      graph_snapshot_id: "hgs-2",
      doc_hash: "blake3:doc",
      object_count: 5,
      event_id: 42,
      unresolved_blockers: 0,
    });
    const out = await c1;
    assert.equal(out.scenario_id, "sc-new-99");
    assert.equal(boundCommits.length, 1);
    assert.equal(boundCommits[0].res.scenario_id, "sc-new-99");
    assert.equal(boundCommits[0].autoRun, true);
  }

  // 3. Project switch MUST isolate & discard delayed responses from old project
  {
    const delayedAnalyze = createDeferred();
    store.setImportWizardApiForTesting({
      createImportSession: async () => makeSession("sess-A", 1, "proj-A"),
      analyzeImport: async () => delayedAnalyze.promise,
    });
    store.openImportWizard({ projectId: "proj-A", targetEngine: "Epanet" });
    await store.createImportSession("Epanet");
    const analyzePromise = store.runAnalyze();
    // Switch active project before analyze resolves
    store.onProjectContextChanged("proj-B");
    assert.equal(store.importWizardState.open, false);
    assert.equal(store.importWizardState.session, null);
    assert.equal(store.importWizardState.boundProjectId, "proj-B");
    delayedAnalyze.resolve(makeSession("sess-A", 2, "proj-A"));
    assert.equal(await analyzePromise, false, "delayed analyze from old project must settle false");
    assert.equal(store.importWizardState.session, null, "old project session must not leak into proj-B");
  }

  // 4. Repair failure MUST NOT corrupt confirmed snapshot state (with frozen P0-O preview)
  {
    const act = { action: "rename_object", target_uid: "u1", new_engine_id: "P1" };
    store.setImportWizardApiForTesting({
      createImportSession: async () => makeSession("sess-R", 4, "proj-B"),
      previewImportRepairs: async () => ({
        session_id: "sess-R",
        base_revision: 4,
        before_graph_hash: "blake3:b",
        after_graph_hash: "blake3:a",
        preview_hash: "blake3:pv-r4",
        actions: [act],
        resolved_issue_ids: [],
        introduced_issues: [],
        remaps: [],
        dependency_impacts: [],
        summary: "rename",
      }),
      applyImportRepairs: async () => {
        throw new Error("409 revision conflict");
      },
    });
    store.openImportWizard({ projectId: "proj-B", targetEngine: "Epanet" });
    await store.createImportSession("Epanet");
    assert.equal(await store.previewRepairs([act]), true);
    const beforeSnap = store.importWizardState.session.snapshot_id;
    const ok = await store.applyRepairs();
    assert.equal(ok, false);
    assert.equal(store.importWizardState.session.snapshot_id, beforeSnap);
    assert.equal(store.importWizardState.session.revision, 4);
    assert.match(store.importWizardState.errorMessage, /409/);
  }

  // 5. Cancel MUST settle all in-flight promises cleanly
  {
    const hungAnalyze = createDeferred();
    let cancelCalled = false;
    store.setImportWizardApiForTesting({
      createImportSession: async () => makeSession("sess-C", 1, "proj-B"),
      analyzeImport: async () => hungAnalyze.promise,
      cancelImport: async () => {
        cancelCalled = true;
        return { cancelled: true };
      },
    });
    store.openImportWizard({ projectId: "proj-B", targetEngine: "Epanet" });
    await store.createImportSession("Epanet");
    const inFlight = store.runAnalyze();
    await store.cancelImportSession();
    const settled = await inFlight;
    assert.equal(settled, false, "cancelled in-flight promise must resolve immediately");
    assert.equal(cancelCalled, true);
    assert.equal(store.importWizardState.open, false);
    assert.equal(store.importWizardState.busy.analyzing, false);
  }

  // 6. P0-J: Default CRS & control point fields MUST match Rust CrsDefinition serde contract
  {
    store.openImportWizard({ projectId: null, targetEngine: "Epanet" });
    const crs = store.importWizardState.crs;
    assert.ok(["east_north", "north_east"].includes(crs.axis_order), "axis_order must match Rust AxisOrder");
    assert.equal(crs.horizontal.kind, "local_engineering");
    assert.equal(crs.horizontal_unit, "meters");
    assert.equal("point_id" in crs, false);
  }

  // 7. P0-O: Switching selected issue invalidates old preview; applyRepairs rejects mismatched actions
  {
    const actA = { action: "rename_object", target_uid: "uA", new_engine_id: "PA" };
    const actB = { action: "rename_object", target_uid: "uB", new_engine_id: "PB" };
    const appliedPayloads = [];
    store.setImportWizardApiForTesting({
      createImportSession: async () => makeSession("sess-O", 2, "proj-O"),
      previewImportRepairs: async ({ actions }) => ({
        session_id: "sess-O",
        base_revision: 2,
        before_graph_hash: "blake3:b0",
        after_graph_hash: "blake3:a0",
        preview_hash: "blake3:pv-A",
        actions,
        resolved_issue_ids: ["I-A"],
        introduced_issues: [],
        remaps: [],
        dependency_impacts: [],
        summary: "preview A",
      }),
      applyImportRepairs: async (payload) => {
        appliedPayloads.push(payload);
        return makeSession("sess-O", 3, "proj-O");
      },
      listImportIssues: async () => ({
        session_id: "sess-O",
        revision: 3,
        total: 0,
        page: 1,
        page_size: 100,
        counts: { red: 0, yellow: 0, green: 1, blocking: 0 },
        items: [],
      }),
      getImportGeometry: async () => {
        throw new Error("skip geom in unit test");
      },
      listImportRemaps: async () => ({
        session_id: "sess-O",
        revision: 3,
        remaps: [],
        dependency_impacts: [],
      }),
    });
    store.openImportWizard({ projectId: "proj-O", targetEngine: "Epanet" });
    await store.createImportSession("Epanet");
    store.selectIssue({ issue_id: "I-A", rule_id: "ID-01", severity: "red", object_uids: ["uA"], sources: [], message: "A", proposed_repairs: [actA], blocking: true });
    assert.equal(await store.previewRepairs([actA]), true);
    // Attempting to apply B while A is previewed MUST fail without calling backend
    assert.equal(await store.applyRepairs([actB]), false);
    assert.equal(appliedPayloads.length, 0);
    // Switching selected issue to B MUST invalidate preview A
    store.selectIssue({ issue_id: "I-B", rule_id: "ID-01", severity: "red", object_uids: ["uB"], sources: [], message: "B", proposed_repairs: [actB], blocking: true });
    assert.equal(store.importWizardState.repairPreview, null);
    assert.equal(await store.applyRepairs(), false);
    assert.equal(appliedPayloads.length, 0);
    // Re-preview A and apply -> sends exact frozen A + preview_hash
    assert.equal(await store.previewRepairs([actA]), true);
    assert.equal(await store.applyRepairs(), true);
    assert.equal(appliedPayloads.length, 1);
    assert.equal(appliedPayloads[0].expected_preview_hash, "blake3:pv-A");
    assert.deepEqual(appliedPayloads[0].actions, [actA]);
  }

  // 8. P0-F: Stale loadRemaps response from older revision MUST be dropped
  {
    const slowOldRemaps = createDeferred();
    let call = 0;
    store.setImportWizardApiForTesting({
      createImportSession: async () => makeSession("sess-F", 1, "proj-F"),
      listImportRemaps: async () => {
        call += 1;
        if (call === 1) return slowOldRemaps.promise;
        return {
          session_id: "sess-F",
          revision: 4,
          remaps: [{ remap_id: "new-r4", old_uids: [], new_uids: [], old_engine_ids: [], new_engine_ids: [], kind: "renamed", evidence: [], review_status: "confirmed", note: "new" }],
          dependency_impacts: [],
        };
      },
    });
    store.openImportWizard({ projectId: "proj-F", targetEngine: "Epanet" });
    await store.createImportSession("Epanet");
    const pOld = store.loadRemaps();
    store.importWizardState.session = makeSession("sess-F", 4, "proj-F");
    assert.equal(await store.loadRemaps(), true);
    slowOldRemaps.resolve({
      session_id: "sess-F",
      revision: 1,
      remaps: [{ remap_id: "stale-r1", old_uids: [], new_uids: [], old_engine_ids: [], new_engine_ids: [], kind: "deleted", evidence: [], review_status: "pending_review", note: "stale" }],
      dependency_impacts: [],
    });
    assert.equal(await pOld, false, "stale remap response must be discarded");
    assert.equal(store.importWizardState.remaps[0].remap_id, "new-r4");
  }

  // 9. P0-J: Cross-language shared CRS contract fixture parity (Vue store -> Tauri -> Host)
  {
    const contractPath = path.join(
      root,
      "fixtures/0d2/crs-contract/frontend_crs_payloads.json"
    );
    const expectedContract = JSON.parse(readFileSync(contractPath, "utf8"));
    const captured = [];
    let rev = 1;
    store.setImportWizardApiForTesting({
      createImportSession: async () => makeSession("sess-crs-9", 1, null),
      setImportCrs: async (params) => {
        captured.push(JSON.parse(JSON.stringify(params.crs)));
        rev += 1;
        return makeSession("sess-crs-9", rev, null);
      },
    });
    store.openImportWizard({ projectId: null, targetEngine: "Epanet" });
    await store.createImportSession("Epanet");
    // 1) Default local engineering
    assert.equal(await store.saveCrs(), true);
    // 2) Surveying north_east + control points
    store.importWizardState.crs.axis_order = "north_east";
    store.importWizardState.crs.horizontal_unit = "millimeters";
    store.importWizardState.crs.vertical_datum = "1985国家高程基准";
    store.importWizardState.crs.control_points = [
      { label: "CP-1", source_x: 0, source_y: 0, target_x_m: 100, target_y_m: 200 },
      { label: "CP-2", source_x: 100, source_y: 0, target_x_m: 200, target_y_m: 200 },
    ];
    assert.equal(await store.saveCrs(), true);
    // 3) Geographic CGCS2000
    store.importWizardState.crs.horizontal = { kind: "geographic", epsg: 4490 };
    store.importWizardState.crs.axis_order = "east_north";
    store.importWizardState.crs.horizontal_unit = "meters";
    store.importWizardState.crs.vertical_datum = null;
    store.importWizardState.crs.control_points = [];
    assert.equal(await store.saveCrs(), true);
    // 4) Projected CGCS2000 3-deg
    store.importWizardState.crs.horizontal = {
      kind: "projected",
      epsg: 4526,
      central_meridian_deg: 114,
      false_easting_m: 38500000,
      zone_width_deg: 3,
    };
    assert.equal(await store.saveCrs(), true);

    assert.deepEqual(captured[0], expectedContract.local_engineering_default);
    assert.deepEqual(captured[1], expectedContract.surveying_north_east_with_control_points);
    assert.deepEqual(captured[2], expectedContract.geographic_cgcs2000);
    assert.deepEqual(captured[3], expectedContract.projected_cgcs2000_3deg);
  }

  // 10. The real export endpoint increments the revision on every freeze.
  {
    const commits = [];
    const revisions = [];
    const state = store.importWizardState;
    store.setImportWizardCommitHooks({});
    store.setImportWizardApiForTesting({
      createImportSession: async () => makeSession("freeze", 8),
      previewImportExport: async ({ session_id, expected_revision }) => {
        revisions.push(expected_revision);
        return { session_id, revision: expected_revision + 1, inp_hash: "inp",
          preview_token: "pv-" + (expected_revision + 1) };
      },
      commitImport: async (payload) => {
        commits.push(payload);
        return { scenario_id: "new", object_count: 1 };
      },
    });
    store.openImportWizard();
    await store.createImportSession("Epanet");
    state.repairPreview = {base_revision: 8};
    assert.equal(await store.previewExport(), true);
    assert.equal(state.repairPreview, null);
    assert.equal(state.session.revision, 9);
    assert.equal(await store.previewExport(), true);
    assert.deepEqual(revisions, [8, 9]);
    assert.equal(state.session.revision, 10);
    await store.commitImport({});
    assert.equal(commits[0].expected_revision, 10);
    assert.equal(commits[0].preview_token, "pv-10");
    assert.equal(await store.commitImport({}), null);
    assert.equal(commits.length, 1);
  }

  // 11. A delayed repair response cannot resurrect a cancelled choice, even after A -> B -> A.
  {
    const slow = createDeferred();
    const act = { action: "set_field", target_uid: "uA", field: "diameter", value: "400" };
    const preview = { session_id: "p", base_revision: 2, actions: [act], preview_hash: "ok" };
    let result = slow.promise;
    const state = store.importWizardState;
    store.setImportWizardApiForTesting({
      createImportSession: async () => makeSession("p", 2),
      previewImportRepairs: async () => result,
    });
    store.openImportWizard();
    await store.createImportSession("Epanet");
    const a = { issue_id: "A", object_uids: ["uA"] };
    store.selectIssue(a);
    const delayed = store.previewRepairs([act]);
    store.selectIssue({ issue_id: "B", object_uids: ["uB"] });
    store.selectIssue(a);
    result = preview;
    assert.equal(await store.previewRepairs([act]), true);
    slow.resolve({ ...preview, preview_hash: "stale" });
    assert.equal(await delayed, false);
    assert.equal(state.repairPreview.preview_hash, "ok");
    for (const invalid of [{preview_hash: " "}, {preview_hash: null}, {actions: []},
                            {base_revision: 1}, {session_id: "foreign"}]) {
      result = { ...preview, ...invalid };
      assert.equal(await store.previewRepairs([act]), false);
      assert.equal(state.repairPreview, null);
    }
  }

  // 12. Late file-picker and cancel callbacks must never touch a newly opened project.
  {
    const picker = createDeferred();
    const cancelled = createDeferred();
    let addCount = 0;
    store.setImportWizardApiForTesting({
      createImportSession: async ({project_id}) => makeSession(project_id, 1, project_id),
      pickSourceFiles: () => picker.promise,
      addImportSource: async () => { addCount++; },
      cancelImport: () => cancelled.promise,
    });
    store.openImportWizard({projectId: "first"});
    await store.createImportSession("Epanet");
    const picking = store.pickAndAddSourceFiles();
    const cancelling = store.cancelImportSession();
    store.openImportWizard({projectId: "second"});
    await store.createImportSession("Epanet");
    picker.resolve(["first.dxf"]);
    assert.equal(await picking, false);
    cancelled.resolve({cancelled: true});
    await cancelling;
    assert.equal(addCount, 0);
    assert.equal(store.importWizardState.open, true);
    assert.equal(store.importWizardState.session.session_id, "second");
  }

  // 13. Same-revision responses can arrive out of page order.
  {
    const delayed = createDeferred();
    const page = (p) => ({ session_id: "pg", revision: 2, page: p, page_size: 100, total: 230, items: [] });
    store.setImportWizardApiForTesting({
      createImportSession: async () => makeSession("pg", 2),
      listImportIssues: async (params) => params.page === 1 ? delayed.promise : page(params.page),
    });
    store.openImportWizard();
    await store.createImportSession("Epanet");
    const first = store.loadIssues(1);
    assert.equal(await store.loadIssues(2), true);
    delayed.resolve(page(1));
    assert.equal(await first, false);
    assert.equal(store.importWizardState.issuePage.page, 2);
  }

  // 14. Exercise the real frontend adapter, including exact Tauri command and argument names.
  {
    const contract = JSON.parse(readFileSync(path.join(root, "fixtures/0d2/crs-contract/frontend_crs_payloads.json"), "utf8"));
    const calls = [];
    const { importApi } = loadTsModule("api/import.ts", {
      "@tauri-apps/api/core": { invoke: async (command, args) => {
        calls.push([command, JSON.parse(JSON.stringify(args))]);
        return makeSession(args.sessionId, args.expectedRevision + 1);
      } },
      "@tauri-apps/plugin-dialog": {},
    });
    store.setImportWizardApiForTesting(importApi);
    store.openImportWizard();
    store.importWizardState.session = makeSession("ipc", 1);
    for (const crs of Object.values(contract)) {
      store.importWizardState.crs = crs;
      assert.equal(await store.saveCrs(), true);
      assert.deepEqual(calls.at(-1), ["set_import_crs", {sessionId: "ipc", expectedRevision: calls.length, crs}]);
    }
    const actions = [{action: "rename_object", target_uid: "uid", new_engine_id: "P2"}];
    await importApi.applyImportRepairs({session_id: "ipc", expected_revision: 5,
      actions, expected_preview_hash: "hash"});
    assert.deepEqual(calls.at(-1), ["apply_import_repairs", {sessionId: "ipc", expectedRevision: 5,
      actions, expectedPreviewHash: "hash", reason: null}]);
  }

  // 15. Form edits made while saving cannot be mistaken for the saved revision.
  {
    const saving = createDeferred();
    let mapping;
    store.setImportWizardApiForTesting({
      createImportSession: async () => makeSession("guard", 3),
      setImportMapping: async (payload) => { mapping = payload.mapping; return saving.promise; },
    });
    store.openImportWizard();
    await store.createImportSession("Epanet");
    const state = store.importWizardState;
    assert.equal(state.mapping.snap_tolerance_m, 0.5);
    assert.equal(state.mapping.label_search_radius_m, 5);
    assert.equal(store.unsavedConfiguration(), "");
    state.mapping.snap_tolerance_m = 1;
    const call = store.saveMapping();
    state.mapping.snap_tolerance_m = 2;
    saving.resolve(makeSession("guard", 4));
    assert.equal(await call, true);
    assert.equal(mapping.snap_tolerance_m, 1);
    assert.equal(await store.runAnalyze(), false);
    assert.match(state.errorMessage, /保存图层/);
    state.mapping.snap_tolerance_m = 1;
    assert.equal(store.unsavedConfiguration(), "");
    state.crs.axis_order = "north_east";
    assert.equal(await store.previewExport(), false);
    assert.match(state.errorMessage, /保存坐标/);
  }

  console.log("PASS: import-wizard-state.test.mjs (15/15 suites)");
})().catch((err) => {
  console.error(err);
  process.exitCode = 1;
});
