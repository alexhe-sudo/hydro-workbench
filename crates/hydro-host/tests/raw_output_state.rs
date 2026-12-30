use hydro_host::application::{ScenarioTreeNode, WorkspaceService};
use hydro_host::storage::raw_output_state::{RawOutputSnapshot, snapshot_for_run};
use hydro_host::storage::{
    ProjectRecord, RUN_STATUS_SUCCESS, RunRecord, ScenarioRecord, WorkspaceStore,
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

struct TempWorkspace {
    path: PathBuf,
}

impl TempWorkspace {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "hydro-raw-state-{label}-{}-{}",
            std::process::id(),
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

fn open_store(root: &Path) -> WorkspaceStore {
    let store = WorkspaceStore::open(root).unwrap();
    store
        .insert_project(&ProjectRecord {
            project_id: "p1".to_owned(),
            name: "Project".to_owned(),
            engine: "swmm".to_owned(),
            base_doc_hash: "a".repeat(64),
            created_at: 1,
            updated_at: 1,
            metadata_json: "{}".to_owned(),
        })
        .unwrap();
    store.insert_scenario(&scenario("s1", None, 1)).unwrap();
    store
}

fn scenario(id: &str, parent_id: Option<&str>, created_at: i64) -> ScenarioRecord {
    ScenarioRecord {
        scenario_id: id.to_owned(),
        project_id: "p1".to_owned(),
        parent_id: parent_id.map(str::to_owned),
        name: format!("Scenario {id}"),
        scenario_type: if parent_id.is_some() { "child" } else { "root" }.to_owned(),
        doc_hash: "b".repeat(64),
        patch_plan_json: None,
        patch_preview_json: None,
        created_at,
        notes: String::new(),
    }
}

fn manifest(preserved: bool) -> String {
    serde_json::json!({"raw_output_preserved": preserved}).to_string()
}

fn make_artifact(root: &Path, name: &str, with_out: bool, with_rpt: bool) -> String {
    let dir = root.join("runs").join(name);
    fs::create_dir_all(&dir).unwrap();
    if with_out {
        fs::write(dir.join("model.out"), b"raw-out").unwrap();
    }
    if with_rpt {
        fs::write(dir.join("model.rpt"), b"raw-rpt").unwrap();
    }
    format!("runs/{name}")
}

fn record(
    run_id: &str,
    scenario_id: &str,
    artifact_dir: Option<String>,
    manifest_json: Option<String>,
) -> RunRecord {
    RunRecord {
        run_id: run_id.to_owned(),
        scenario_id: scenario_id.to_owned(),
        simulation_key: Some(format!("sim-{run_id}")),
        status: RUN_STATUS_SUCCESS.to_owned(),
        engine_tag: Some("worker-test".to_owned()),
        output_plan_json: None,
        manifest_json,
        facts_path: None,
        artifact_dir,
        evaluation_json: None,
        cost_estimate_json: None,
        started_at: 10,
        finished_at: Some(20),
        error_message: None,
        pre_solve_key: None,
        evaluation_cache_key: None,
        retention_policy: None,
        raw_output_pruned_at: None,
        cache_hit_source_run_id: None,
    }
}

fn snap(state: &str, at_generation: Option<bool>) -> RawOutputSnapshot {
    RawOutputSnapshot {
        raw_output_state: state.to_owned(),
        raw_output_at_generation: at_generation,
    }
}

fn child_node<'a>(nodes: &'a [ScenarioTreeNode], scenario_id: &str) -> &'a ScenarioTreeNode {
    nodes[0]
        .children
        .iter()
        .find(|node| node.scenario.scenario_id == scenario_id)
        .unwrap_or_else(|| panic!("missing child scenario {scenario_id}"))
}

#[test]
fn scenario_tree_serde_round_trip_covers_retained_pruned_missing_and_unknown() {
    let temp = TempWorkspace::new("tree");
    let outside = TempWorkspace::new("tree-outside");
    let outside_dir = outside.root().join("artifact");
    fs::create_dir_all(&outside_dir).unwrap();
    fs::write(outside_dir.join("model.out"), b"outside").unwrap();
    fs::write(outside_dir.join("model.rpt"), b"outside").unwrap();

    {
        let store = open_store(temp.root());
        let cases = [
            "s-retained",
            "s-pruned",
            "s-missing-out",
            "s-missing-rpt",
            "s-not-retained",
            "s-unknown-manifest",
            "s-unknown-outside",
            "s-unknown-no-dir",
            "s-legacy-absolute",
        ];
        for (index, scenario_id) in cases.iter().enumerate() {
            store
                .insert_scenario(&scenario(scenario_id, Some("s1"), 10 + index as i64))
                .unwrap();
        }

        let retained = make_artifact(temp.root(), "retained", true, true);
        let pruned = make_artifact(temp.root(), "pruned", true, true);
        let missing_out = make_artifact(temp.root(), "missing-out", false, true);
        let missing_rpt = make_artifact(temp.root(), "missing-rpt", true, false);
        let not_retained = make_artifact(temp.root(), "not-retained", false, false);
        let legacy_abs = temp
            .root()
            .join(make_artifact(temp.root(), "legacy-abs", true, true))
            .to_string_lossy()
            .into_owned();

        let mut pruned_run = record("run-pruned", "s-pruned", Some(pruned), Some(manifest(true)));
        pruned_run.raw_output_pruned_at = Some(1_700_000_000);

        let runs = [
            record(
                "run-retained",
                "s-retained",
                Some(retained.clone()),
                Some(manifest(true)),
            ),
            pruned_run,
            record(
                "run-missing-out",
                "s-missing-out",
                Some(missing_out),
                Some(manifest(true)),
            ),
            record(
                "run-missing-rpt",
                "s-missing-rpt",
                Some(missing_rpt),
                Some(manifest(true)),
            ),
            record(
                "run-not-retained",
                "s-not-retained",
                Some(not_retained),
                Some(manifest(false)),
            ),
            record(
                "run-unknown-manifest",
                "s-unknown-manifest",
                Some(retained),
                None,
            ),
            record(
                "run-unknown-outside",
                "s-unknown-outside",
                Some(outside_dir.to_string_lossy().into_owned()),
                Some(manifest(true)),
            ),
            record(
                "run-unknown-no-dir",
                "s-unknown-no-dir",
                None,
                Some(manifest(true)),
            ),
            record(
                "run-legacy-absolute",
                "s-legacy-absolute",
                Some(legacy_abs),
                Some(manifest(true)),
            ),
        ];
        for run in &runs {
            store.insert_run(run).unwrap();
        }
    }

    let service = WorkspaceService::open(temp.root(), PathBuf::from("unused-worker")).unwrap();
    let nodes = service.list_scenario_tree("p1").unwrap();
    assert_eq!(nodes.len(), 1);
    assert!(nodes[0].latest_run.is_none());
    assert!(nodes[0].latest_raw_output.is_none());

    assert_eq!(
        child_node(&nodes, "s-retained").latest_raw_output,
        Some(snap("retained", Some(true)))
    );
    assert_eq!(
        child_node(&nodes, "s-pruned").latest_raw_output,
        Some(snap("pruned", Some(true)))
    );
    assert_eq!(
        child_node(&nodes, "s-missing-out").latest_raw_output,
        Some(snap("missing", Some(true)))
    );
    assert_eq!(
        child_node(&nodes, "s-missing-rpt").latest_raw_output,
        Some(snap("missing", Some(true)))
    );
    assert_eq!(
        child_node(&nodes, "s-not-retained").latest_raw_output,
        Some(snap("not_retained", Some(false)))
    );
    assert_eq!(
        child_node(&nodes, "s-unknown-manifest").latest_raw_output,
        Some(snap("unknown", None))
    );
    assert_eq!(
        child_node(&nodes, "s-unknown-outside").latest_raw_output,
        Some(snap("unknown", Some(true)))
    );
    assert_eq!(
        child_node(&nodes, "s-unknown-no-dir").latest_raw_output,
        Some(snap("unknown", Some(true)))
    );
    assert_eq!(
        child_node(&nodes, "s-legacy-absolute").latest_raw_output,
        Some(snap("retained", Some(true)))
    );

    let tree_json = serde_json::to_value(&nodes).unwrap();
    let retained_json = tree_json[0]["children"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["scenario"]["scenario_id"] == "s-retained")
        .unwrap();
    assert_eq!(
        retained_json["latest_raw_output"],
        serde_json::json!({"raw_output_state": "retained", "raw_output_at_generation": true})
    );
    let unknown_json = tree_json[0]["children"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["scenario"]["scenario_id"] == "s-unknown-manifest")
        .unwrap();
    assert_eq!(
        unknown_json["latest_raw_output"],
        serde_json::json!({"raw_output_state": "unknown", "raw_output_at_generation": null})
    );

    // RunRecord keeps its original wire shape; the snapshot lives only on the
    // scenario tree node.
    let run_json = &retained_json["latest_run"];
    assert!(run_json.get("raw_output_state").is_none());
    assert!(run_json.get("raw_output_at_generation").is_none());
    let run_back: RunRecord = serde_json::from_value(run_json.clone()).unwrap();
    assert_eq!(serde_json::to_value(&run_back).unwrap(), *run_json);

    let back: Vec<ScenarioTreeNode> = serde_json::from_value(tree_json.clone()).unwrap();
    assert_eq!(serde_json::to_value(&back).unwrap(), tree_json);

    let mut legacy_tree = tree_json.clone();
    legacy_tree[0]
        .as_object_mut()
        .unwrap()
        .remove("latest_raw_output");
    let legacy_back: Vec<ScenarioTreeNode> = serde_json::from_value(legacy_tree).unwrap();
    assert!(legacy_back[0].latest_raw_output.is_none());
}

#[test]
fn pruned_priority_and_out_rpt_integrity() {
    let temp = TempWorkspace::new("integrity");
    let store = open_store(temp.root());
    let both = make_artifact(temp.root(), "both", true, true);
    let only_out = make_artifact(temp.root(), "only-out", true, false);
    let only_rpt = make_artifact(temp.root(), "only-rpt", false, true);
    let absent = "runs/absent".to_owned();

    let run = record("both", "s1", Some(both.clone()), Some(manifest(true)));
    assert_eq!(snapshot_for_run(&store, &run), snap("retained", Some(true)));
    assert_eq!(
        snapshot_for_run(
            &store,
            &record("only-out", "s1", Some(only_out), Some(manifest(true)))
        ),
        snap("missing", Some(true))
    );
    assert_eq!(
        snapshot_for_run(
            &store,
            &record("only-rpt", "s1", Some(only_rpt), Some(manifest(true)))
        ),
        snap("missing", Some(true))
    );
    assert_eq!(
        snapshot_for_run(
            &store,
            &record("absent", "s1", Some(absent), Some(manifest(true)))
        ),
        snap("missing", Some(true))
    );

    let mut pruned = record("pruned", "s1", Some(both), Some(manifest(true)));
    pruned.raw_output_pruned_at = Some(1_700_000_000);
    assert_eq!(
        snapshot_for_run(&store, &pruned),
        snap("pruned", Some(true))
    );

    let mut pruned_old = record("pruned-old", "s1", None, None);
    pruned_old.raw_output_pruned_at = Some(1_700_000_001);
    assert_eq!(snapshot_for_run(&store, &pruned_old), snap("pruned", None));

    let not_retained = record("not-retained", "s1", None, Some(manifest(false)));
    assert_eq!(
        snapshot_for_run(&store, &not_retained),
        snap("not_retained", Some(false))
    );
}

#[test]
fn cache_sharing_old_records_and_runrecord_compat() {
    let temp = TempWorkspace::new("cache");
    let store = open_store(temp.root());
    let source = make_artifact(temp.root(), "source", false, false);
    let cached = make_artifact(temp.root(), "Cached-source", true, true);
    let cached_missing = make_artifact(temp.root(), "Cached-missing", true, false);

    let mut source_run = record("source", "s1", Some(source), Some(manifest(true)));
    source_run.raw_output_pruned_at = Some(1_700_000_000);
    assert_eq!(
        snapshot_for_run(&store, &source_run),
        snap("pruned", Some(true))
    );

    let mut cached_run = record("cached", "s1", Some(cached), Some(manifest(true)));
    cached_run.cache_hit_source_run_id = Some("source".to_owned());
    assert_eq!(
        snapshot_for_run(&store, &cached_run),
        snap("retained", Some(true))
    );

    let mut cached_missing_run = record(
        "cached-missing",
        "s1",
        Some(cached_missing),
        Some(manifest(true)),
    );
    cached_missing_run.cache_hit_source_run_id = Some("source".to_owned());
    assert_eq!(
        snapshot_for_run(&store, &cached_missing_run),
        snap("missing", Some(true))
    );

    for manifest_json in [None, Some("{not-json".to_owned()), Some("{}".to_owned())] {
        let old = record("old", "s1", None, manifest_json);
        assert_eq!(snapshot_for_run(&store, &old), snap("unknown", None));
    }

    let legacy_json = r#"{
        "run_id": "legacy",
        "scenario_id": "s1",
        "status": "success",
        "started_at": 1
    }"#;
    let legacy: RunRecord = serde_json::from_str(legacy_json).unwrap();
    let legacy_value = serde_json::to_value(&legacy).unwrap();
    assert!(legacy_value.get("raw_output_state").is_none());
    assert!(legacy_value.get("raw_output_at_generation").is_none());
    assert_eq!(snapshot_for_run(&store, &legacy), snap("unknown", None));

    let manifest_file = temp
        .root()
        .join("runs")
        .join("Cached-source")
        .join("model.out");
    let before = fs::read(&manifest_file).unwrap();
    let _ = snapshot_for_run(&store, &cached_run);
    assert_eq!(fs::read(&manifest_file).unwrap(), before);

    let conn = rusqlite::Connection::open(store.db_path()).unwrap();
    let columns: Vec<String> = conn
        .prepare("PRAGMA table_info(runs);")
        .unwrap()
        .query_map([], |row| row.get(1))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(!columns.iter().any(|column| column == "raw_output_state"));
    assert!(
        !columns
            .iter()
            .any(|column| column == "raw_output_at_generation")
    );
}

#[test]
fn untrusted_paths_and_links_are_rejected() {
    let temp = TempWorkspace::new("untrusted");
    let store = open_store(temp.root());
    let outside = TempWorkspace::new("untrusted-outside");
    let outside_dir = outside.root().join("artifact");
    fs::create_dir_all(&outside_dir).unwrap();
    fs::write(outside_dir.join("model.out"), b"outside").unwrap();
    fs::write(outside_dir.join("model.rpt"), b"outside").unwrap();
    let outside_runs = outside.root().join("runs").join("evil");
    fs::create_dir_all(&outside_runs).unwrap();
    fs::write(outside_runs.join("model.out"), b"outside").unwrap();
    fs::write(outside_runs.join("model.rpt"), b"outside").unwrap();

    let cases: Vec<(&str, Option<String>)> = vec![
        ("outside", Some(outside_dir.to_string_lossy().into_owned())),
        (
            "outside-runs",
            Some(outside_runs.to_string_lossy().into_owned()),
        ),
        ("traversal", Some("runs/../runs/x".to_owned())),
        (
            "private",
            Some(format!("runs/{}", hydro_host::PROTECTED_PRIVATE_DIR)),
        ),
        ("runs-root", Some("runs".to_owned())),
        (
            "absolute-runs-root",
            Some(temp.root().join("runs").to_string_lossy().into_owned()),
        ),
    ];
    for (run_id, artifact) in cases {
        let run = record(run_id, "s1", artifact, Some(manifest(true)));
        assert_eq!(
            snapshot_for_run(&store, &run),
            snap("unknown", Some(true)),
            "run {run_id} must not probe an untrusted path"
        );
    }

    // A symlinked raw-output file is rejected when the platform permits
    // creating one in the test environment.
    let link_dir = temp.root().join("runs").join("linked");
    fs::create_dir_all(&link_dir).unwrap();
    fs::write(link_dir.join("model.rpt"), b"raw-rpt").unwrap();
    let target = outside_dir.join("model.out");
    let link = link_dir.join("model.out");
    #[cfg(windows)]
    let linked = std::os::windows::fs::symlink_file(&target, &link).is_ok();
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(&target, &link).is_ok();
    #[cfg(not(any(windows, unix)))]
    let linked = false;
    if linked {
        let run = record(
            "linked-out",
            "s1",
            Some("runs/linked".to_owned()),
            Some(manifest(true)),
        );
        assert_eq!(snapshot_for_run(&store, &run), snap("unknown", Some(true)));
    }
}
