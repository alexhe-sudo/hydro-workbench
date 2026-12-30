//! Phase 0D2 integration tests for SQLite Schema V6 migration, zero-loss
//! V5 -> V6 upgrade, CRUD on all 8+1 new tables, optimistic CAS locking, and
//! atomic commit / rollback transactions.

use hydro_host::storage::{
    ConstraintBindingRow, DependencyReviewRecord, DependencyReviewUpdateItem, EventRecord,
    HydroGraphBindingRecord, HydroGraphSnapshotRecord, ImportRepairRecord, ImportSessionRecord,
    ImportSessionUpdate, ImportSourceRecord, ObjectRemapRecord, ProjectRecord, RUN_STATUS_FAILED,
    RUN_STATUS_SUCCESS, SCHEMA_VERSION, ScenarioGraphBindingRecord, ScenarioRecord, StorageError,
    WorkspaceStore,
};
use rusqlite::{Connection, params};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

struct TempWorkspace {
    path: PathBuf,
}

impl TempWorkspace {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "hydro-0d2-mig-{tag}-{}-{}-{}",
            std::process::id(),
            nanos,
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn root(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Builds a realistic V5 SQLite database + blobs directory before V6 existed.
fn seed_v5_database(root: &Path) -> (String, i64) {
    let blobs_dir = root.join("blobs");
    let runs_dir = root.join("runs");
    fs::create_dir_all(&blobs_dir).unwrap();
    fs::create_dir_all(&runs_dir).unwrap();

    let inp_bytes = b"[TITLE]\nLegacy V5 Water Model\n[JUNCTIONS]\nJ1 10\n[END]\n";
    let doc_hash = blake3::hash(inp_bytes).to_hex().to_string();
    fs::write(blobs_dir.join(format!("{doc_hash}.inp")), inp_bytes).unwrap();

    let db_path = root.join("workbench.sqlite3");
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA foreign_keys = ON;
         CREATE TABLE schema_migrations (
             version INTEGER PRIMARY KEY,
             applied_at INTEGER NOT NULL
         );
         INSERT INTO schema_migrations(version, applied_at) VALUES (1, 100);
         INSERT INTO schema_migrations(version, applied_at) VALUES (2, 100);
         INSERT INTO schema_migrations(version, applied_at) VALUES (3, 100);
         INSERT INTO schema_migrations(version, applied_at) VALUES (4, 100);
         INSERT INTO schema_migrations(version, applied_at) VALUES (5, 100);

         CREATE TABLE projects (
             project_id TEXT PRIMARY KEY,
             name TEXT NOT NULL,
             engine TEXT NOT NULL,
             base_doc_hash TEXT NOT NULL,
             created_at INTEGER NOT NULL,
             updated_at INTEGER NOT NULL,
             metadata_json TEXT NOT NULL
         );
         CREATE TABLE scenarios (
             scenario_id TEXT PRIMARY KEY,
             project_id TEXT NOT NULL REFERENCES projects(project_id) ON DELETE CASCADE,
             parent_id TEXT NULL REFERENCES scenarios(scenario_id),
             name TEXT NOT NULL,
             scenario_type TEXT NOT NULL,
             doc_hash TEXT NOT NULL,
             patch_plan_json TEXT NULL,
             patch_preview_json TEXT NULL,
             created_at INTEGER NOT NULL,
             notes TEXT NOT NULL
         );
         CREATE TABLE runs (
             run_id TEXT PRIMARY KEY,
             scenario_id TEXT NOT NULL REFERENCES scenarios(scenario_id) ON DELETE CASCADE,
             simulation_key TEXT NULL,
             status TEXT NOT NULL,
             engine_tag TEXT NULL,
             output_plan_json TEXT NULL,
             manifest_json TEXT NULL,
             facts_path TEXT NULL,
             artifact_dir TEXT NULL,
             evaluation_json TEXT NULL,
             cost_estimate_json TEXT NULL,
             started_at INTEGER NOT NULL,
             finished_at INTEGER NULL,
             error_message TEXT NULL,
             pre_solve_key TEXT NULL,
             evaluation_cache_key TEXT NULL,
             retention_policy TEXT NULL,
             raw_output_pruned_at INTEGER NULL,
             cache_hit_source_run_id TEXT NULL
         );
         CREATE TABLE events (
             event_id INTEGER PRIMARY KEY AUTOINCREMENT,
             project_id TEXT NOT NULL,
             scenario_id TEXT NULL,
             run_id TEXT NULL,
             event_type TEXT NOT NULL,
             payload_json TEXT NOT NULL,
             created_at INTEGER NOT NULL
         );
         CREATE TABLE patch_drafts (
             draft_id INTEGER PRIMARY KEY REFERENCES events(event_id) ON DELETE CASCADE,
             project_id TEXT NOT NULL REFERENCES projects(project_id) ON DELETE CASCADE,
             snapshot_json TEXT NOT NULL CHECK(json_valid(snapshot_json))
         );
         CREATE TABLE project_constraint_revisions (
             project_id TEXT NOT NULL REFERENCES projects(project_id) ON DELETE CASCADE,
             revision INTEGER NOT NULL CHECK(revision > 0),
             action TEXT NOT NULL CHECK(action IN ('confirm', 'revoke', 'supersede')),
             constraint_id TEXT NOT NULL,
             payload_json TEXT NOT NULL CHECK(json_valid(payload_json)),
             created_at INTEGER NOT NULL,
             PRIMARY KEY(project_id, revision)
         );
         CREATE TABLE project_memory_items (
             memory_id TEXT PRIMARY KEY,
             project_id TEXT NOT NULL REFERENCES projects(project_id) ON DELETE CASCADE,
             item_type TEXT NOT NULL CHECK(item_type IN ('annotation', 'constraint_proposal')),
             content TEXT NOT NULL,
             status TEXT NOT NULL CHECK(status IN ('open', 'approved', 'rejected')),
             source_ref TEXT NULL,
             scope_json TEXT NULL,
             proposed_by TEXT NOT NULL,
             created_at INTEGER NOT NULL,
             reviewed_at INTEGER NULL,
             reviewer_note TEXT NULL
         );",
    )
    .unwrap();

    conn.execute(
        "INSERT INTO projects (project_id, name, engine, base_doc_hash, created_at, updated_at, metadata_json)
         VALUES (?1, ?2, ?3, ?4, 1700000000, 1700000000, ?5);",
        params![
            "proj-v5",
            "Legacy V5 Waterworks",
            "epanet",
            doc_hash,
            r#"{"owner":"legacy-team"}"#
        ],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO scenarios (scenario_id, project_id, parent_id, name, scenario_type, doc_hash, patch_plan_json, patch_preview_json, created_at, notes)
         VALUES ('sc-root', 'proj-v5', NULL, 'Base V5', 'root', ?1, NULL, NULL, 1700000001, 'root note');",
        params![doc_hash],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO scenarios (scenario_id, project_id, parent_id, name, scenario_type, doc_hash, patch_plan_json, patch_preview_json, created_at, notes)
         VALUES ('sc-child', 'proj-v5', 'sc-root', 'Child V5', 'branch', ?1, '[{\"op\":\"set\"}]', '{\"diffs\":1}', 1700000002, 'child note');",
        params![doc_hash],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO runs (run_id, scenario_id, simulation_key, status, engine_tag, manifest_json, facts_path, artifact_dir, evaluation_json, started_at, finished_at, pre_solve_key, evaluation_cache_key)
         VALUES ('run-v5-ok', 'sc-root', 'sim-v5', ?1, 'epanet-2.2', '{\"ok\":true}', 'runs/run-v5-ok/facts.json', 'runs/run-v5-ok', '{\"compliance\":\"Pass\",\"citations\":[\"GB50013-7.1.2\"]}', 1700000010, 1700000020, 'pre-v5', 'eval-v5');",
        params![RUN_STATUS_SUCCESS],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO runs (run_id, scenario_id, simulation_key, status, started_at, finished_at, error_message)
         VALUES ('run-v5-fail', 'sc-child', 'sim-v5-2', ?1, 1700000030, 1700000035, 'legacy error');",
        params![RUN_STATUS_FAILED],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO events (project_id, scenario_id, run_id, event_type, payload_json, created_at)
         VALUES ('proj-v5', 'sc-root', NULL, 'patch.previewed', '{\"name\":\"legacy-draft\"}', 1700000040);",
        [],
    )
    .unwrap();
    let draft_id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO patch_drafts(draft_id, project_id, snapshot_json) VALUES (?1, 'proj-v5', '{\"name\":\"legacy-draft\"}');",
        params![draft_id],
    )
    .unwrap();

    let constraint_payload = serde_json::json!({
        "constraint_id": "hc-v5-p1",
        "project_id": "proj-v5",
        "model_version": doc_hash,
        "scenario_ids": ["sc-root"],
        "object_type": "Pipe",
        "object_ids": ["P1"],
        "fields": ["Diameter"],
        "expires_at": 2_000_000_000i64
    })
    .to_string();
    conn.execute(
        "INSERT INTO project_constraint_revisions (project_id, revision, action, constraint_id, payload_json, created_at)
         VALUES ('proj-v5', 1, 'confirm', 'hc-v5-p1', ?1, 1700000050);",
        params![constraint_payload],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_memory_items (memory_id, project_id, item_type, content, status, source_ref, scope_json, proposed_by, created_at)
         VALUES ('mem-v5', 'proj-v5', 'annotation', 'V5 历史证据批注', 'open', 'run-v5-ok', NULL, 'engineer', 1700000060);",
        [],
    )
    .unwrap();

    (doc_hash, draft_id)
}

#[test]
fn v5_database_upgrades_to_v6_with_zero_data_loss() {
    let temp = TempWorkspace::new("v5-upgrade");
    let (doc_hash, draft_id) = seed_v5_database(temp.root());

    assert_eq!(SCHEMA_VERSION, 6);
    let store = WorkspaceStore::open(temp.root()).unwrap();

    // 1. Verify schema_migrations reached V6 and all 8+1 V6 tables exist.
    let conn = Connection::open(store.db_path()).unwrap();
    let versions: Vec<i64> = conn
        .prepare("SELECT version FROM schema_migrations ORDER BY version;")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(versions, vec![1, 2, 3, 4, 5, 6]);

    for table in [
        "import_sessions",
        "import_sources",
        "hydrograph_snapshots",
        "hydrograph_bindings",
        "import_repairs",
        "object_remaps",
        "dependency_reviews",
        "scenario_graph_bindings",
        "constraint_bindings",
    ] {
        let exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1;",
                [table],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(exists, 1, "V6 table {table} must exist after migration");
    }

    // 2. Verify zero data loss across projects, scenarios, runs, constraints, drafts, memory, events, blobs.
    let project = store.get_project("proj-v5").unwrap().unwrap();
    assert_eq!(project.base_doc_hash, doc_hash);
    assert_eq!(project.name, "Legacy V5 Waterworks");

    let scenarios = store.list_scenarios_by_project("proj-v5").unwrap();
    assert_eq!(scenarios.len(), 2);
    assert_eq!(scenarios[0].scenario_id, "sc-root");
    assert_eq!(scenarios[1].scenario_id, "sc-child");
    assert_eq!(scenarios[1].parent_id.as_deref(), Some("sc-root"));

    let ok_run = store.get_run("run-v5-ok").unwrap().unwrap();
    assert_eq!(ok_run.status, RUN_STATUS_SUCCESS);
    assert!(
        ok_run
            .evaluation_json
            .as_deref()
            .unwrap()
            .contains("GB50013-7.1.2")
    );
    let fail_run = store.get_run("run-v5-fail").unwrap().unwrap();
    assert_eq!(fail_run.status, RUN_STATUS_FAILED);

    let blob = store.get_inp_blob(&doc_hash).unwrap();
    assert!(
        String::from_utf8(blob)
            .unwrap()
            .contains("Legacy V5 Water Model")
    );

    let events = store.list_events_after(0, 100).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event_id, draft_id);

    let constraint_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM project_constraint_revisions WHERE project_id = 'proj-v5' AND constraint_id = 'hc-v5-p1';",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(constraint_count, 1);

    let memory_content: String = conn
        .query_row(
            "SELECT content FROM project_memory_items WHERE memory_id = 'mem-v5';",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(memory_content, "V5 历史证据批注");

    let draft_json: String = conn
        .query_row(
            "SELECT snapshot_json FROM patch_drafts WHERE draft_id = ?1;",
            params![draft_id],
            |row| row.get(0),
        )
        .unwrap();
    assert!(draft_json.contains("legacy-draft"));

    // 3. Reopen idempotency check.
    drop(conn);
    drop(store);
    let reopened = WorkspaceStore::open(temp.root()).unwrap();
    assert_eq!(
        reopened
            .get_project("proj-v5")
            .unwrap()
            .unwrap()
            .base_doc_hash,
        doc_hash
    );
}

#[test]
fn v6_tables_crud_cas_and_undo_work_end_to_end() {
    let temp = TempWorkspace::new("crud");
    let mut store = WorkspaceStore::open(temp.root()).unwrap();

    // 1. Create import session (new project mode)
    let session = ImportSessionRecord {
        session_id: "sess-1".into(),
        project_id: None,
        base_scenario_id: None,
        target_engine: "epanet".into(),
        status: "draft".into(),
        revision: 1,
        owner_role: "admin".into(),
        mapping_json: r#"{"layers":[]}"#.into(),
        crs_json: r#"{"horizontal":"local_engineering"}"#.into(),
        snapshot_id: None,
        preview_token: None,
        preview_payload_json: None,
        preview_expires_at: None,
        created_at: "2026-12-26T10:00:00Z".into(),
        updated_at: "2026-12-26T10:00:00Z".into(),
    };
    store.create_import_session(&session).unwrap();
    assert_eq!(
        store.get_import_session("sess-1").unwrap(),
        Some(session.clone())
    );

    // 2. CAS optimistic lock succeeds on revision 1 -> 2, rejects stale revision 1
    let update1 = ImportSessionUpdate {
        status: "analyzed".into(),
        mapping_json: r#"{"layers":[{"layer_name":"WATER_PIPE"}]}"#.into(),
        crs_json: r#"{"horizontal":"local_engineering","unit":"m"}"#.into(),
        snapshot_id: Some("snap-1".into()),
        preview_token: None,
        preview_payload_json: None,
        preview_expires_at: None,
        updated_at: "2026-12-26T10:01:00Z".into(),
    };
    let updated = store
        .update_import_session_cas("sess-1", 1, &update1)
        .unwrap();
    assert_eq!(updated.revision, 2);
    assert_eq!(updated.status, "analyzed");

    let conflict = store
        .update_import_session_cas("sess-1", 1, &update1)
        .unwrap_err();
    assert!(matches!(
        conflict,
        StorageError::SessionRevisionConflict {
            expected: 1,
            actual: 2,
            ..
        }
    ));

    // 3. Import sources + content-addressed blobs
    let raw_dxf = b"0\nSECTION\n2\nENTITIES\n0\nENDSEC\n0\nEOF\n";
    let (src_hash, src_relpath) = store.write_import_blob("sources", "dxf", raw_dxf).unwrap();
    assert_eq!(
        store.read_import_blob(&src_relpath, &src_hash).unwrap(),
        raw_dxf
    );

    let source = ImportSourceRecord {
        source_id: "src-1".into(),
        session_id: "sess-1".into(),
        kind: "dxf".into(),
        display_name: "water_plan.dxf".into(),
        content_blake3: src_hash.clone(),
        byte_len: raw_dxf.len() as i64,
        parser_version: "dxf-v1".into(),
        blob_relpath: src_relpath,
        meta_json: r#"{"entity_count":12}"#.into(),
        created_at: "2026-12-26T10:00:10Z".into(),
    };
    store.insert_import_source(&source).unwrap();
    assert_eq!(store.list_import_sources("sess-1").unwrap(), vec![source]);

    // 4. HydroGraph snapshots + bindings
    let snap_bytes = br#"{"nodes":2,"links":1}"#;
    let (snap_hash, snap_relpath) = store
        .write_import_blob("snapshots", "json", snap_bytes)
        .unwrap();
    let snapshot = HydroGraphSnapshotRecord {
        snapshot_id: "snap-1".into(),
        session_id: "sess-1".into(),
        parent_snapshot_id: None,
        revision: 1,
        source_set_hash: format!("blake3:{src_hash}"),
        mapping_hash: format!("blake3:{}", "1".repeat(64)),
        crs_hash: format!("blake3:{}", "2".repeat(64)),
        graph_hash: format!("blake3:{snap_hash}"),
        blob_relpath: snap_relpath,
        summary_json: r#"{"nodes":2,"links":1}"#.into(),
        created_at: "2026-12-26T10:01:00Z".into(),
    };
    store.insert_hydrograph_snapshot(&snapshot).unwrap();
    assert_eq!(
        store.get_hydrograph_snapshot("snap-1").unwrap(),
        Some(snapshot)
    );

    let binding = HydroGraphBindingRecord {
        binding_id: "bind-1".into(),
        snapshot_id: "snap-1".into(),
        object_uid: "uid-link-0000000000000001".into(),
        engine_id: "P1".into(),
        object_kind: "link".into(),
        semantic_kind: "pipe".into(),
        sources_json: r#"[{"source_id":"src-1","layer":"WATER_PIPE"}]"#.into(),
    };
    store
        .replace_hydrograph_bindings("snap-1", std::slice::from_ref(&binding))
        .unwrap();
    assert_eq!(
        store.list_hydrograph_bindings("snap-1").unwrap(),
        vec![binding.clone()]
    );
    assert_eq!(
        store
            .find_hydrograph_binding_by_uid("snap-1", "uid-link-0000000000000001")
            .unwrap(),
        Some(binding.clone())
    );
    assert_eq!(
        store
            .find_hydrograph_binding_by_engine_id("snap-1", "p1")
            .unwrap(),
        vec![binding]
    );

    // 5. Import repairs + mark_last_repair_undone
    let repair1 = ImportRepairRecord {
        repair_id: "rep-1".into(),
        session_id: "sess-1".into(),
        base_revision: 1,
        new_revision: 2,
        actions_json: r#"[{"action":"snap_endpoint"}]"#.into(),
        before_graph_hash: format!("blake3:{}", "a".repeat(64)),
        after_graph_hash: format!("blake3:{}", "b".repeat(64)),
        reason: Some("吸附悬空管端".into()),
        applied_by: "engineer".into(),
        created_at: "2026-12-26T10:02:00Z".into(),
        undone: false,
    };
    let repair2 = ImportRepairRecord {
        repair_id: "rep-2".into(),
        session_id: "sess-1".into(),
        base_revision: 2,
        new_revision: 3,
        actions_json: r#"[{"action":"reverse_link"}]"#.into(),
        before_graph_hash: format!("blake3:{}", "b".repeat(64)),
        after_graph_hash: format!("blake3:{}", "c".repeat(64)),
        reason: Some("修正流向".into()),
        applied_by: "engineer".into(),
        created_at: "2026-12-26T10:03:00Z".into(),
        undone: false,
    };
    store.insert_import_repair(&repair1).unwrap();
    store.insert_import_repair(&repair2).unwrap();

    let undone = store.mark_last_repair_undone("sess-1").unwrap().unwrap();
    assert_eq!(undone.repair_id, "rep-2");
    assert!(undone.undone);
    let all_repairs = store.list_import_repairs("sess-1").unwrap();
    assert!(!all_repairs[0].undone);
    assert!(all_repairs[1].undone);

    // 6. Object remaps & dependency reviews
    let remap = ObjectRemapRecord {
        remap_id: "remap-1".into(),
        session_id: "sess-1".into(),
        revision: 2,
        old_uids_json: r#"["uid-link-old"]"#.into(),
        new_uids_json: r#"["uid-link-a","uid-link-b"]"#.into(),
        old_engine_ids_json: r#"["P12"]"#.into(),
        new_engine_ids_json: r#"["P12-A","P12-B"]"#.into(),
        remap_kind: "split".into(),
        evidence_json: "[]".into(),
        review_status: "pending_review".into(),
        note: "拆管映射".into(),
    };
    store
        .replace_object_remaps("sess-1", std::slice::from_ref(&remap))
        .unwrap();
    assert_eq!(store.list_object_remaps("sess-1").unwrap(), vec![remap]);

    let review = DependencyReviewRecord {
        impact_id: "imp-1".into(),
        session_id: "sess-1".into(),
        project_id: None,
        dependency_id: "hc-p12".into(),
        dependency_kind: "hard_constraint".into(),
        title: "P12 禁止缩径".into(),
        remap_id: "remap-1".into(),
        remap_kind: "split".into(),
        binding_state: "pending_review".into(),
        blocking_commit: true,
        affected_old_ids_json: r#"["P12"]"#.into(),
        affected_new_ids_json: r#"["P12-A","P12-B"]"#.into(),
        affected_new_uids_json: r#"["uid-link-a","uid-link-b"]"#.into(),
        decision: None,
        review_note: "待复核".into(),
        reviewed_by: None,
        reviewed_at: None,
    };
    store
        .replace_dependency_reviews("sess-1", &[review])
        .unwrap();
    let reviewed = store
        .update_dependency_review_decision(
            "sess-1",
            "imp-1",
            "carry_forward_to_new_targets",
            "active",
            false,
            "已确认延续到 P12-A 与 P12-B",
            "admin-1",
            "2026-12-26T10:05:00Z",
        )
        .unwrap();
    assert_eq!(reviewed.binding_state, "active");
    assert!(!reviewed.blocking_commit);
    assert_eq!(reviewed.reviewed_by.as_deref(), Some("admin-1"));
}

#[test]
fn commit_new_project_and_reimport_transactions_enforce_atomicity_and_immutable_base_hash() {
    let temp = TempWorkspace::new("tx-commit");
    let mut store = WorkspaceStore::open(temp.root()).unwrap();

    // --- Part A: New project atomic commit + rollback on unresolved block & token replay ---
    let inp_v1 = b"[TITLE]\nImported V1\n[JUNCTIONS]\nJ1 10\n[END]\n";
    let doc_hash_v1 = store.put_inp_blob(inp_v1).unwrap();
    let (_, snap_relpath_v1) = store
        .write_import_blob("snapshots", "json", br#"{"version":1}"#)
        .unwrap();

    store
        .create_import_session(&ImportSessionRecord {
            session_id: "sess-new".into(),
            project_id: None,
            base_scenario_id: None,
            target_engine: "epanet".into(),
            status: "preview_ready".into(),
            revision: 3,
            owner_role: "admin".into(),
            mapping_json: "{}".into(),
            crs_json: "{}".into(),
            snapshot_id: Some("snap-new".into()),
            preview_token: Some("tok-new-1".into()),
            preview_payload_json: Some(r#"{"inp_hash":"ok"}"#.into()),
            preview_expires_at: Some("2099-01-01T00:00:00Z".into()),
            created_at: "2026-12-26T10:00:00Z".into(),
            updated_at: "2026-12-26T10:00:00Z".into(),
        })
        .unwrap();
    store
        .insert_hydrograph_snapshot(&HydroGraphSnapshotRecord {
            snapshot_id: "snap-new".into(),
            session_id: "sess-new".into(),
            parent_snapshot_id: None,
            revision: 3,
            source_set_hash: format!("blake3:{}", "1".repeat(64)),
            mapping_hash: format!("blake3:{}", "2".repeat(64)),
            crs_hash: format!("blake3:{}", "3".repeat(64)),
            graph_hash: format!("blake3:{}", "4".repeat(64)),
            blob_relpath: snap_relpath_v1,
            summary_json: "{}".into(),
            created_at: "2026-12-26T10:00:00Z".into(),
        })
        .unwrap();

    let project = ProjectRecord {
        project_id: "proj-new".into(),
        name: "Imported Project".into(),
        engine: "epanet".into(),
        base_doc_hash: doc_hash_v1.clone(),
        created_at: 100,
        updated_at: 100,
        metadata_json: "{}".into(),
    };
    let root = ScenarioRecord {
        scenario_id: "sc-new-root".into(),
        project_id: "proj-new".into(),
        parent_id: None,
        name: "Base Imported".into(),
        scenario_type: "root".into(),
        doc_hash: doc_hash_v1.clone(),
        patch_plan_json: None,
        patch_preview_json: None,
        created_at: 100,
        notes: String::new(),
    };
    let root_binding = ScenarioGraphBindingRecord {
        scenario_id: "sc-new-root".into(),
        project_id: "proj-new".into(),
        session_id: "sess-new".into(),
        snapshot_id: "snap-new".into(),
        graph_hash: format!("blake3:{}", "4".repeat(64)),
        doc_hash: doc_hash_v1.clone(),
        created_at: "2026-12-26T10:10:00Z".into(),
    };
    let commit_event = EventRecord {
        event_id: 0,
        project_id: "proj-new".into(),
        scenario_id: Some("sc-new-root".into()),
        run_id: None,
        event_type: "import.committed".into(),
        payload_json: r#"{"mode":"new_project"}"#.into(),
        created_at: 100,
    };

    // Wrong token must fail and roll back cleanly.
    let bad_tok = store
        .commit_import_new_project_tx(
            "sess-new",
            3,
            "tok-wrong",
            &project,
            &root,
            &root_binding,
            &[],
            &commit_event,
            "2026-12-26T10:10:00Z",
        )
        .unwrap_err();
    assert!(matches!(bad_tok, StorageError::PreviewTokenInvalid(_)));
    assert!(store.get_project("proj-new").unwrap().is_none());
    assert!(store.get_scenario("sc-new-root").unwrap().is_none());

    // Valid token commits atomically and consumes preview_token.
    let ev_id = store
        .commit_import_new_project_tx(
            "sess-new",
            3,
            "tok-new-1",
            &project,
            &root,
            &root_binding,
            &[],
            &commit_event,
            "2026-12-26T10:10:00Z",
        )
        .unwrap();
    assert!(ev_id > 0);
    assert_eq!(
        store.get_project("proj-new").unwrap(),
        Some(project.clone())
    );
    assert_eq!(
        store.get_scenario_graph_binding("sc-new-root").unwrap(),
        Some(root_binding)
    );
    let committed_sess = store.get_import_session("sess-new").unwrap().unwrap();
    assert_eq!(committed_sess.status, "committed");
    assert_eq!(committed_sess.preview_token, None);
    assert_eq!(committed_sess.revision, 4);

    // Replaying the consumed token fails.
    let replay_err = store
        .commit_import_new_project_tx(
            "sess-new",
            4,
            "tok-new-1",
            &project,
            &root,
            &ScenarioGraphBindingRecord {
                scenario_id: "sc-new-root".into(),
                project_id: "proj-new".into(),
                session_id: "sess-new".into(),
                snapshot_id: "snap-new".into(),
                graph_hash: format!("blake3:{}", "4".repeat(64)),
                doc_hash: doc_hash_v1.clone(),
                created_at: "2026-12-26T10:11:00Z".into(),
            },
            &[],
            &commit_event,
            "2026-12-26T10:11:00Z",
        )
        .unwrap_err();
    assert!(matches!(replay_err, StorageError::PreviewTokenInvalid(_)));

    // --- Part B: Re-import into existing project preserves immutable base_doc_hash ---
    let inp_v2 = b"[TITLE]\nReimported V2\n[JUNCTIONS]\nJ1 12\n[END]\n";
    let doc_hash_v2 = store.put_inp_blob(inp_v2).unwrap();
    assert_ne!(doc_hash_v1, doc_hash_v2);
    let (_, snap_relpath_v2) = store
        .write_import_blob("snapshots", "json", br#"{"version":2}"#)
        .unwrap();

    store
        .create_import_session(&ImportSessionRecord {
            session_id: "sess-reimport".into(),
            project_id: Some("proj-new".into()),
            base_scenario_id: Some("sc-new-root".into()),
            target_engine: "epanet".into(),
            status: "preview_ready".into(),
            revision: 2,
            owner_role: "admin".into(),
            mapping_json: "{}".into(),
            crs_json: "{}".into(),
            snapshot_id: Some("snap-v2".into()),
            preview_token: Some("tok-reimport-1".into()),
            preview_payload_json: Some(r#"{"mode":"reimport"}"#.into()),
            preview_expires_at: Some("2099-01-01T00:00:00Z".into()),
            created_at: "2026-12-26T10:20:00Z".into(),
            updated_at: "2026-12-26T10:20:00Z".into(),
        })
        .unwrap();
    store
        .insert_hydrograph_snapshot(&HydroGraphSnapshotRecord {
            snapshot_id: "snap-v2".into(),
            session_id: "sess-reimport".into(),
            parent_snapshot_id: Some("snap-new".into()),
            revision: 2,
            source_set_hash: format!("blake3:{}", "5".repeat(64)),
            mapping_hash: format!("blake3:{}", "6".repeat(64)),
            crs_hash: format!("blake3:{}", "7".repeat(64)),
            graph_hash: format!("blake3:{}", "8".repeat(64)),
            blob_relpath: snap_relpath_v2,
            summary_json: "{}".into(),
            created_at: "2026-12-26T10:20:00Z".into(),
        })
        .unwrap();

    // Unresolved hard-constraint review MUST block re-import commit and roll back!
    store
        .replace_dependency_reviews(
            "sess-reimport",
            &[DependencyReviewRecord {
                impact_id: "imp-block".into(),
                session_id: "sess-reimport".into(),
                project_id: Some("proj-new".into()),
                dependency_id: "hc-p1".into(),
                dependency_kind: "hard_constraint".into(),
                title: "P1 不可缩径".into(),
                remap_id: "rm-1".into(),
                remap_kind: "split".into(),
                binding_state: "pending_review".into(),
                blocking_commit: true,
                affected_old_ids_json: r#"["P1"]"#.into(),
                affected_new_ids_json: r#"["P1-A","P1-B"]"#.into(),
                affected_new_uids_json: r#"["uid-a","uid-b"]"#.into(),
                decision: None,
                review_note: "待复核".into(),
                reviewed_by: None,
                reviewed_at: None,
            }],
        )
        .unwrap();

    let reimport_scenario = ScenarioRecord {
        scenario_id: "sc-reimport-1".into(),
        project_id: "proj-new".into(),
        parent_id: Some("sc-new-root".into()),
        name: "Reimport V2".into(),
        scenario_type: "reimport".into(),
        doc_hash: doc_hash_v2.clone(),
        patch_plan_json: None,
        patch_preview_json: None,
        created_at: 200,
        notes: "reimported from updated CAD".into(),
    };
    let reimport_binding = ScenarioGraphBindingRecord {
        scenario_id: "sc-reimport-1".into(),
        project_id: "proj-new".into(),
        session_id: "sess-reimport".into(),
        snapshot_id: "snap-v2".into(),
        graph_hash: format!("blake3:{}", "8".repeat(64)),
        doc_hash: doc_hash_v2.clone(),
        created_at: "2026-12-26T10:25:00Z".into(),
    };
    let reimport_event = EventRecord {
        event_id: 0,
        project_id: "proj-new".into(),
        scenario_id: Some("sc-reimport-1".into()),
        run_id: None,
        event_type: "import.reimported".into(),
        payload_json: r#"{"snapshot_id":"snap-v2"}"#.into(),
        created_at: 200,
    };

    let blocked = store
        .commit_import_reimport_scenario_tx(
            "sess-reimport",
            2,
            "tok-reimport-1",
            Some(0),
            &reimport_scenario,
            &reimport_binding,
            &[],
            &reimport_event,
            "2026-12-26T10:25:00Z",
        )
        .unwrap_err();
    assert!(matches!(
        blocked,
        StorageError::UnresolvedDependencyBlock(_)
    ));
    assert!(store.get_scenario("sc-reimport-1").unwrap().is_none());

    // Admin resolves the dependency review -> commit succeeds and base_doc_hash stays unchanged!
    store
        .update_dependency_review_decision(
            "sess-reimport",
            "imp-block",
            "carry_forward_to_new_targets",
            "active",
            false,
            "确认延续至 P1-A/P1-B",
            "admin-1",
            "2026-12-26T10:24:00Z",
        )
        .unwrap();

    let cb_rows = vec![ConstraintBindingRow {
        binding_id: "cb-reimport-hc-p1".into(),
        project_id: "proj-new".into(),
        scenario_id: "sc-reimport-1".into(),
        constraint_id: "hc-p1".into(),
        model_version: doc_hash_v2.clone(),
        target_uids_json: r#"["uid-a","uid-b"]"#.into(),
        target_engine_ids_json: r#"["P1-A","P1-B"]"#.into(),
        binding_state: "active".into(),
        source_remap_id: Some("rm-1".into()),
        updated_at: "2026-12-26T10:25:00Z".into(),
    }];

    // Stale expected_constraint_revision (e.g. 99 vs actual 0) rolls back cleanly.
    let stale_rev = store
        .commit_import_reimport_scenario_tx(
            "sess-reimport",
            2,
            "tok-reimport-1",
            Some(99),
            &reimport_scenario,
            &reimport_binding,
            &cb_rows,
            &reimport_event,
            "2026-12-26T10:25:00Z",
        )
        .unwrap_err();
    assert!(matches!(
        stale_rev,
        StorageError::ConstraintRevisionConflict {
            expected: 99,
            actual: 0
        }
    ));
    assert!(store.get_scenario("sc-reimport-1").unwrap().is_none());

    // Now commit with exact constraint revision 0.
    let ev2 = store
        .commit_import_reimport_scenario_tx(
            "sess-reimport",
            2,
            "tok-reimport-1",
            Some(0),
            &reimport_scenario,
            &reimport_binding,
            &cb_rows,
            &reimport_event,
            "2026-12-26T10:25:00Z",
        )
        .unwrap();
    assert!(ev2 > ev_id);

    // CRITICAL INVARIANT: projects.base_doc_hash is NEVER overwritten by re-import!
    let proj_after = store.get_project("proj-new").unwrap().unwrap();
    assert_eq!(proj_after.base_doc_hash, doc_hash_v1);
    assert_ne!(proj_after.base_doc_hash, doc_hash_v2);

    assert_eq!(
        store.get_scenario("sc-reimport-1").unwrap(),
        Some(reimport_scenario)
    );
    assert_eq!(
        store.get_scenario_graph_binding("sc-reimport-1").unwrap(),
        Some(reimport_binding)
    );
    assert_eq!(
        store
            .list_constraint_bindings_by_scenario("proj-new", "sc-reimport-1")
            .unwrap(),
        cb_rows
    );
    assert!(
        store
            .list_unresolved_scenario_constraint_blocks("proj-new", "sc-reimport-1")
            .unwrap()
            .is_empty()
    );

    // Inserting a TargetMissing binding immediately surfaces in unresolved scenario blocks.
    store
        .upsert_constraint_bindings(&[ConstraintBindingRow {
            binding_id: "cb-missing".into(),
            project_id: "proj-new".into(),
            scenario_id: "sc-reimport-1".into(),
            constraint_id: "hc-deleted".into(),
            model_version: doc_hash_v2,
            target_uids_json: "[]".into(),
            target_engine_ids_json: "[]".into(),
            binding_state: "target_missing".into(),
            source_remap_id: Some("rm-del".into()),
            updated_at: "2026-12-26T10:26:00Z".into(),
        }])
        .unwrap();
    let unresolved = store
        .list_unresolved_scenario_constraint_blocks("proj-new", "sc-reimport-1")
        .unwrap();
    assert_eq!(unresolved.len(), 1);
    assert_eq!(unresolved[0].dependency_id, "hc-deleted");
    assert_eq!(unresolved[0].binding_state, "target_missing");
}

#[test]
fn p0_h_add_import_source_cas_tx_rolls_back_on_revision_conflict() {
    let temp = TempWorkspace::new("p0h-src-cas");
    let mut store = WorkspaceStore::open(temp.root()).unwrap();

    store
        .create_import_session(&ImportSessionRecord {
            session_id: "sess-cas-src".into(),
            project_id: None,
            base_scenario_id: None,
            target_engine: "epanet".into(),
            status: "draft".into(),
            revision: 1,
            owner_role: "admin".into(),
            mapping_json: "{}".into(),
            crs_json: "{}".into(),
            snapshot_id: None,
            preview_token: None,
            preview_payload_json: None,
            preview_expires_at: None,
            created_at: "2026-12-26T12:00:00Z".into(),
            updated_at: "2026-12-26T12:00:00Z".into(),
        })
        .unwrap();

    let (hash_a, rel_a) = store
        .write_import_blob("sources", "csv", b"id,x,y\nJ1,0,0\n")
        .unwrap();
    let (hash_b, rel_b) = store
        .write_import_blob("sources", "csv", b"id,x,y\nJ2,10,0\n")
        .unwrap();

    let src_a = ImportSourceRecord {
        source_id: "src-a".into(),
        session_id: "sess-cas-src".into(),
        kind: "csv".into(),
        display_name: "a.csv".into(),
        content_blake3: hash_a,
        byte_len: 14,
        parser_version: "csv-v1".into(),
        blob_relpath: rel_a,
        meta_json: "{}".into(),
        created_at: "2026-12-26T12:00:01Z".into(),
    };
    let src_b = ImportSourceRecord {
        source_id: "src-b".into(),
        session_id: "sess-cas-src".into(),
        kind: "csv".into(),
        display_name: "b.csv".into(),
        content_blake3: hash_b,
        byte_len: 15,
        parser_version: "csv-v1".into(),
        blob_relpath: rel_b,
        meta_json: "{}".into(),
        created_at: "2026-12-26T12:00:02Z".into(),
    };
    let update = ImportSessionUpdate {
        status: "draft".into(),
        mapping_json: "{}".into(),
        crs_json: "{}".into(),
        snapshot_id: None,
        preview_token: None,
        preview_payload_json: None,
        preview_expires_at: None,
        updated_at: "2026-12-26T12:00:03Z".into(),
    };

    // First concurrent request at expected_revision = 1 succeeds -> revision becomes 2.
    let updated = store
        .add_import_source_cas_tx("sess-cas-src", 1, &src_a, &update)
        .unwrap();
    assert_eq!(updated.revision, 2);

    // Second concurrent request with stale expected_revision = 1 fails with conflict AND leaves zero orphan row!
    let err = store
        .add_import_source_cas_tx("sess-cas-src", 1, &src_b, &update)
        .unwrap_err();
    assert!(matches!(
        err,
        StorageError::SessionRevisionConflict {
            expected: 1,
            actual: 2,
            ..
        }
    ));

    let sources = store.list_import_sources("sess-cas-src").unwrap();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].source_id, "src-a");
    assert_eq!(
        store
            .get_import_session("sess-cas-src")
            .unwrap()
            .unwrap()
            .revision,
        2
    );
}

#[test]
fn p0_h_apply_dependency_reviews_cas_tx_rolls_back_batch_on_missing_impact() {
    let temp = TempWorkspace::new("p0h-rev-batch");
    let mut store = WorkspaceStore::open(temp.root()).unwrap();

    store
        .create_import_session(&ImportSessionRecord {
            session_id: "sess-cas-rev".into(),
            project_id: None,
            base_scenario_id: None,
            target_engine: "epanet".into(),
            status: "analyzed".into(),
            revision: 1,
            owner_role: "admin".into(),
            mapping_json: "{}".into(),
            crs_json: "{}".into(),
            snapshot_id: None,
            preview_token: None,
            preview_payload_json: None,
            preview_expires_at: None,
            created_at: "2026-12-26T12:10:00Z".into(),
            updated_at: "2026-12-26T12:10:00Z".into(),
        })
        .unwrap();

    store
        .replace_dependency_reviews(
            "sess-cas-rev",
            &[DependencyReviewRecord {
                impact_id: "imp-exists".into(),
                session_id: "sess-cas-rev".into(),
                project_id: None,
                dependency_id: "hc-p1".into(),
                dependency_kind: "hard_constraint".into(),
                title: "P1 不可缩径".into(),
                remap_id: "rm-1".into(),
                remap_kind: "split".into(),
                binding_state: "pending_review".into(),
                blocking_commit: true,
                affected_old_ids_json: r#"["P1"]"#.into(),
                affected_new_ids_json: r#"["P1A","P1B"]"#.into(),
                affected_new_uids_json: r#"["u1","u2"]"#.into(),
                decision: None,
                review_note: "待复核".into(),
                reviewed_by: None,
                reviewed_at: None,
            }],
        )
        .unwrap();

    let session_update = ImportSessionUpdate {
        status: "analyzed".into(),
        mapping_json: "{}".into(),
        crs_json: "{}".into(),
        snapshot_id: None,
        preview_token: None,
        preview_payload_json: None,
        preview_expires_at: None,
        updated_at: "2026-12-26T12:11:00Z".into(),
    };

    // Batch where item 1 exists and item 2 is missing -> entire tx must roll back!
    let err = store
        .apply_dependency_reviews_cas_tx(
            "sess-cas-rev",
            1,
            &[
                DependencyReviewUpdateItem {
                    impact_id: "imp-exists".into(),
                    decision: "carry_forward_to_new_targets".into(),
                    binding_state: "active".into(),
                    blocking_commit: false,
                    review_note: "确认延续".into(),
                    reviewed_by: "admin".into(),
                    reviewed_at: "2026-12-26T12:11:00Z".into(),
                },
                DependencyReviewUpdateItem {
                    impact_id: "imp-does-not-exist".into(),
                    decision: "carry_forward_to_new_targets".into(),
                    binding_state: "active".into(),
                    blocking_commit: false,
                    review_note: "不存在项".into(),
                    reviewed_by: "admin".into(),
                    reviewed_at: "2026-12-26T12:11:00Z".into(),
                },
            ],
            &session_update,
        )
        .unwrap_err();
    assert!(matches!(err, StorageError::NotFound(_)));

    // Item 1 must remain completely untouched (still blocking, decision = None), revision still 1.
    let reviews = store.list_dependency_reviews("sess-cas-rev").unwrap();
    assert_eq!(reviews.len(), 1);
    assert!(reviews[0].blocking_commit);
    assert_eq!(reviews[0].decision, None);
    assert_eq!(reviews[0].binding_state, "pending_review");
    assert_eq!(reviews[0].reviewed_by, None);
    assert_eq!(
        store
            .get_import_session("sess-cas-rev")
            .unwrap()
            .unwrap()
            .revision,
        1
    );

    // Valid batch succeeds atomically and bumps revision to 2.
    let ok = store
        .apply_dependency_reviews_cas_tx(
            "sess-cas-rev",
            1,
            &[DependencyReviewUpdateItem {
                impact_id: "imp-exists".into(),
                decision: "carry_forward_to_new_targets".into(),
                binding_state: "active".into(),
                blocking_commit: false,
                review_note: "确认延续".into(),
                reviewed_by: "admin".into(),
                reviewed_at: "2026-12-26T12:12:00Z".into(),
            }],
            &session_update,
        )
        .unwrap();
    assert_eq!(ok.revision, 2);
    let reviews_after = store.list_dependency_reviews("sess-cas-rev").unwrap();
    assert!(!reviews_after[0].blocking_commit);
    assert_eq!(
        reviews_after[0].decision.as_deref(),
        Some("carry_forward_to_new_targets")
    );
}

#[test]
fn p0_h_i_commit_session_snapshot_cas_tx_rolls_back_on_conflict_or_missing_undo_repair() {
    let temp = TempWorkspace::new("p0hi-snap-tx");
    let mut store = WorkspaceStore::open(temp.root()).unwrap();

    store
        .create_import_session(&ImportSessionRecord {
            session_id: "sess-snap-tx".into(),
            project_id: None,
            base_scenario_id: None,
            target_engine: "epanet".into(),
            status: "draft".into(),
            revision: 1,
            owner_role: "admin".into(),
            mapping_json: "{}".into(),
            crs_json: "{}".into(),
            snapshot_id: None,
            preview_token: None,
            preview_payload_json: None,
            preview_expires_at: None,
            created_at: "2026-12-26T12:20:00Z".into(),
            updated_at: "2026-12-26T12:20:00Z".into(),
        })
        .unwrap();

    let (h1, rel1) = store
        .write_import_blob("snapshots", "json", br#"{"step":1}"#)
        .unwrap();
    let snap1 = HydroGraphSnapshotRecord {
        snapshot_id: "snap-tx-r2".into(),
        session_id: "sess-snap-tx".into(),
        parent_snapshot_id: None,
        revision: 2,
        source_set_hash: format!("blake3:{}", "1".repeat(64)),
        mapping_hash: format!("blake3:{}", "2".repeat(64)),
        crs_hash: format!("blake3:{}", "3".repeat(64)),
        graph_hash: format!("blake3:{h1}"),
        blob_relpath: rel1.clone(),
        summary_json: "{}".into(),
        created_at: "2026-12-26T12:21:00Z".into(),
    };
    let bind1 = HydroGraphBindingRecord {
        binding_id: "b-r2-1".into(),
        snapshot_id: "snap-tx-r2".into(),
        object_uid: "uid-1".into(),
        engine_id: "P1".into(),
        object_kind: "link".into(),
        semantic_kind: "pipe".into(),
        sources_json: "[]".into(),
    };
    let upd1 = ImportSessionUpdate {
        status: "analyzed".into(),
        mapping_json: "{}".into(),
        crs_json: "{}".into(),
        snapshot_id: Some("snap-tx-r2".into()),
        preview_token: None,
        preview_payload_json: None,
        preview_expires_at: None,
        updated_at: "2026-12-26T12:21:00Z".into(),
    };
    let s2 = store
        .commit_session_snapshot_cas_tx(
            "sess-snap-tx",
            1,
            &snap1,
            &[bind1],
            &[],
            &[],
            None,
            None,
            &upd1,
        )
        .unwrap();
    assert_eq!(s2.revision, 2);

    // Apply repair atomically (revision 2 -> 3).
    let (h2, rel2) = store
        .write_import_blob("snapshots", "json", br#"{"step":2}"#)
        .unwrap();
    let snap2 = HydroGraphSnapshotRecord {
        snapshot_id: "snap-tx-r3".into(),
        session_id: "sess-snap-tx".into(),
        parent_snapshot_id: Some("snap-tx-r2".into()),
        revision: 3,
        source_set_hash: format!("blake3:{}", "1".repeat(64)),
        mapping_hash: format!("blake3:{}", "2".repeat(64)),
        crs_hash: format!("blake3:{}", "3".repeat(64)),
        graph_hash: format!("blake3:{h2}"),
        blob_relpath: rel2,
        summary_json: "{}".into(),
        created_at: "2026-12-26T12:22:00Z".into(),
    };
    let repair = ImportRepairRecord {
        repair_id: "rep-tx-1".into(),
        session_id: "sess-snap-tx".into(),
        base_revision: 2,
        new_revision: 3,
        actions_json: "[]".into(),
        before_graph_hash: snap1.graph_hash.clone(),
        after_graph_hash: snap2.graph_hash.clone(),
        reason: Some("修复测试".into()),
        applied_by: "admin".into(),
        created_at: "2026-12-26T12:22:00Z".into(),
        undone: false,
    };
    let upd2 = ImportSessionUpdate {
        snapshot_id: Some("snap-tx-r3".into()),
        updated_at: "2026-12-26T12:22:00Z".into(),
        ..upd1.clone()
    };
    let s3 = store
        .commit_session_snapshot_cas_tx(
            "sess-snap-tx",
            2,
            &snap2,
            &[],
            &[],
            &[],
            Some(&repair),
            None,
            &upd2,
        )
        .unwrap();
    assert_eq!(s3.revision, 3);

    // Undo targeting a missing repair_id must roll back the new snapshot AND revision bump!
    let snap3 = HydroGraphSnapshotRecord {
        snapshot_id: "snap-tx-r4".into(),
        session_id: "sess-snap-tx".into(),
        parent_snapshot_id: Some("snap-tx-r3".into()),
        revision: 4,
        source_set_hash: snap1.source_set_hash.clone(),
        mapping_hash: snap1.mapping_hash.clone(),
        crs_hash: snap1.crs_hash.clone(),
        graph_hash: snap1.graph_hash.clone(),
        blob_relpath: rel1,
        summary_json: "{}".into(),
        created_at: "2026-12-26T12:23:00Z".into(),
    };
    let upd3 = ImportSessionUpdate {
        snapshot_id: Some("snap-tx-r4".into()),
        updated_at: "2026-12-26T12:23:00Z".into(),
        ..upd1
    };
    let bad_undo = store
        .commit_session_snapshot_cas_tx(
            "sess-snap-tx",
            3,
            &snap3,
            &[],
            &[],
            &[],
            None,
            Some("rep-nonexistent"),
            &upd3,
        )
        .unwrap_err();
    assert!(matches!(bad_undo, StorageError::NotFound(_)));
    assert!(
        store
            .get_hydrograph_snapshot("snap-tx-r4")
            .unwrap()
            .is_none()
    );
    assert_eq!(
        store
            .get_import_session("sess-snap-tx")
            .unwrap()
            .unwrap()
            .revision,
        3
    );
    assert!(!store.list_import_repairs("sess-snap-tx").unwrap()[0].undone);

    // Valid undo atomically marks repair undone = true and persists restored snapshot r4.
    let s4 = store
        .commit_session_snapshot_cas_tx(
            "sess-snap-tx",
            3,
            &snap3,
            &[],
            &[],
            &[],
            None,
            Some("rep-tx-1"),
            &upd3,
        )
        .unwrap();
    assert_eq!(s4.revision, 4);
    assert!(
        store
            .get_hydrograph_snapshot("snap-tx-r4")
            .unwrap()
            .is_some()
    );
    assert!(store.list_import_repairs("sess-snap-tx").unwrap()[0].undone);
}
