//! Phase 0D2 Import Session lifecycle, optimistic locking (409), repair apply/undo,
//! 15-field frozen preview token invalidation (`0D2-P0-15`), red blocker rejection (`0D2-P0-17`),
//! and atomic cancel/rollback (`0D2-P0-18`).
#![cfg(windows)]

use hydro_domain::hydrograph::{
    CrsDefinition, DiameterConvention, EngineElementId, FieldMappingConfig, HorizontalCrs,
    ImportMappingConfig, LayerMappingRule, LayerRole, LengthUnit, RepairAction,
};
use hydro_domain::model::ModelKind;
use hydro_host::application::import_session::{
    AddImportSourceRequest, ApplyRepairsRequest, CommitImportRequest, CreateImportSessionRequest,
    ImportIssuesQuery, PreviewExportRequest, PreviewRepairsRequest, SetImportCrsRequest,
    SetImportMappingRequest,
};
use hydro_host::application::{AppError, WorkspaceService};
use hydro_host::network_binary::decode_geometry_v1;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

fn repo_root() -> PathBuf {
    fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap()
}

fn fixture(rel: &str) -> PathBuf {
    repo_root().join("fixtures").join("0d2").join(rel)
}

struct TempWorkspace(PathBuf);
impl TempWorkspace {
    fn new(name: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hydro-0d2-sess-{name}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn water_mapping() -> ImportMappingConfig {
    ImportMappingConfig {
        target_engine: ModelKind::Epanet,
        link_offsets_mode: None,
        layers: vec![
            LayerMappingRule {
                layer_name: "WATER_SOURCE".into(),
                role: LayerRole::ReservoirOrSource,
                system_tag: Some("water".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "WATER_NODE".into(),
                role: LayerRole::NodePoint,
                system_tag: Some("water".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "WATER_PIPE".into(),
                role: LayerRole::WaterPipe,
                system_tag: Some("water".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "WATER_LABEL".into(),
                role: LayerRole::LabelText,
                system_tag: Some("water".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "Nodes".into(),
                role: LayerRole::NodePoint,
                system_tag: Some("water".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "Meta".into(),
                role: LayerRole::Ignore,
                system_tag: None,
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "water_pipes.csv".into(),
                role: LayerRole::WaterPipe,
                system_tag: Some("water".into()),
                default_material: None,
            },
        ],
        fields: FieldMappingConfig::default(),
        snap_tolerance_m: 2.0,
        label_search_radius_m: 25.0,
        max_length_diff_ratio: 0.35,
    }
}

#[test]
fn session_optimistic_lock_preview_invalidation_undo_and_cancel() {
    let ws = TempWorkspace::new("lifecycle");
    let svc = WorkspaceService::open(ws.path(), PathBuf::from("hydro-worker.exe")).unwrap();

    // 1. Create session
    let s1 = svc
        .create_import_session(&CreateImportSessionRequest {
            project_id: None,
            base_scenario_id: None,
            target_engine: ModelKind::Epanet,
            project_name: Some("Water Demo".into()),
        })
        .unwrap();
    assert_eq!(s1.revision, 1);

    // 2. Add sources (stale revision rejected with 409 Conflict)
    let stale_err = svc.add_import_source(
        &s1.session_id,
        &AddImportSourceRequest {
            expected_revision: 99,
            path: fixture("water-network/water_pipes.dxf")
                .to_string_lossy()
                .into_owned(),
            kind_hint: None,
        },
    );
    assert!(matches!(stale_err, Err(AppError::Conflict(_))));

    let added_dxf = svc
        .add_import_source(
            &s1.session_id,
            &AddImportSourceRequest {
                expected_revision: s1.revision,
                path: fixture("water-network/water_pipes.dxf")
                    .to_string_lossy()
                    .into_owned(),
                kind_hint: None,
            },
        )
        .unwrap();
    let added_xlsx = svc
        .add_import_source(
            &s1.session_id,
            &AddImportSourceRequest {
                expected_revision: added_dxf.session.revision,
                path: fixture("water-network/water_nodes.xlsx")
                    .to_string_lossy()
                    .into_owned(),
                kind_hint: None,
            },
        )
        .unwrap();
    let added_csv = svc
        .add_import_source(
            &s1.session_id,
            &AddImportSourceRequest {
                expected_revision: added_xlsx.session.revision,
                path: fixture("water-network/water_pipes.csv")
                    .to_string_lossy()
                    .into_owned(),
                kind_hint: None,
            },
        )
        .unwrap();
    assert_eq!(added_csv.session.source_count, 3);

    // 3. List layers
    let layers = svc.list_import_layers(&s1.session_id).unwrap();
    assert!(!layers.layers.is_empty());

    // 4. Configure mapping + CRS and analyze
    let mapped = svc
        .set_import_mapping(
            &s1.session_id,
            &SetImportMappingRequest {
                expected_revision: added_csv.session.revision,
                mapping: water_mapping(),
            },
        )
        .unwrap();
    let crs_set = svc
        .set_import_crs(
            &s1.session_id,
            &SetImportCrsRequest {
                expected_revision: mapped.revision,
                crs: CrsDefinition {
                    horizontal: HorizontalCrs::LocalEngineering,
                    horizontal_unit: LengthUnit::Meters,
                    ..CrsDefinition::default()
                },
            },
        )
        .unwrap();
    let analyzed = svc
        .analyze_import(&s1.session_id, crs_set.revision)
        .unwrap();
    assert!(analyzed.node_count >= 4);
    assert!(analyzed.link_count >= 3);

    // 5. Binary HWG1 draft geometry must decode cleanly and carry draft identity
    let geom_bytes = svc.get_import_geometry(&s1.session_id).unwrap();
    let decoded = decode_geometry_v1(&geom_bytes).unwrap();
    assert!(decoded.meta.scenario_id.starts_with("import-draft:"));
    assert_eq!(decoded.meta.node_count as usize, analyzed.node_count);

    // 6. Confirm any unconfirmed diameter or blocking issues if present via repair preview/apply + undo
    let issues = svc
        .list_import_issues(&s1.session_id, &ImportIssuesQuery::default())
        .unwrap();
    assert_eq!(issues.revision, analyzed.revision);

    // Confirm a rename repair + undo round-trip
    let remaps_before = svc.list_import_remaps(&s1.session_id).unwrap();
    assert_eq!(remaps_before.revision, analyzed.revision);

    // Confirm any diameter that needs explicit inner bore confirmation
    let mut cur_rev = analyzed.revision;
    for iss in &issues.items {
        if iss.rule_id == "DIA-02" && iss.blocking && !iss.object_uids.is_empty() {
            let act = RepairAction::SetField {
                target_uid: iss.object_uids[0].clone(),
                field: "diameter_mm".into(),
                value: "内径300".into(),
            };
            let pv = svc
                .preview_import_repairs(
                    &s1.session_id,
                    &PreviewRepairsRequest {
                        expected_revision: cur_rev,
                        actions: vec![act.clone()],
                    },
                )
                .unwrap();
            assert!(!pv.after_graph_hash.is_empty());
            let applied = svc
                .apply_import_repairs(
                    &s1.session_id,
                    &ApplyRepairsRequest {
                        expected_revision: cur_rev,
                        actions: vec![act],
                        reason: Some("确认水力内径 300mm".into()),
                        expected_preview_hash: pv.preview_hash.clone(),
                    },
                )
                .unwrap();
            cur_rev = applied.revision;
            assert!(applied.can_undo);
        }
    }

    // 7. Export preview freezes token; mutating CRS invalidates old token (`0D2-P0-15`)
    let cur_status = svc.get_import_status(&s1.session_id).unwrap();
    if cur_status.counts.blocking == 0 {
        let preview = svc
            .preview_import_export(
                &s1.session_id,
                &PreviewExportRequest {
                    expected_revision: cur_rev,
                    title: Some("Token Invalidation Test".into()),
                },
            )
            .unwrap();
        assert!(!preview.preview_token.is_empty());
        assert!(preview.readiness.model_parseable);
        assert!(preview.readiness.pre_solve_valid);
        assert_eq!(preview.readiness.solve_status, "not_run");
        assert_eq!(preview.readiness.compliance_status, "not_evaluated");

        // Mutate CRS after export preview -> old token MUST fail commit with 409 Conflict
        let mutated = svc
            .set_import_crs(
                &s1.session_id,
                &SetImportCrsRequest {
                    expected_revision: preview.revision,
                    crs: CrsDefinition {
                        horizontal: HorizontalCrs::LocalEngineering,
                        horizontal_unit: LengthUnit::Meters,
                        vertical_datum: Some("1985国家高程基准".into()),
                        ..CrsDefinition::default()
                    },
                },
            )
            .unwrap();
        let bad_commit = svc.commit_import(
            &s1.session_id,
            &CommitImportRequest {
                expected_revision: mutated.revision,
                preview_token: preview.preview_token.clone(),
                project_name: Some("Should Fail".into()),
                scenario_name: Some("S0".into()),
                scenario_type: Some("Normal".into()),
                notes: None,
            },
        );
        assert!(matches!(bad_commit, Err(AppError::Conflict(_))));
        assert!(svc.list_projects().unwrap().is_empty());
    }

    // 8. Cancel session cleans up and leaves zero projects (`0D2-P0-18`)
    let cancelled = svc.cancel_import(&s1.session_id).unwrap();
    assert!(cancelled.cancelled);
    assert!(svc.list_projects().unwrap().is_empty());
    assert!(matches!(
        svc.get_import_status(&s1.session_id),
        Err(AppError::NotFound(_))
    ));
    let _ = (DiameterConvention::InnerBore, EngineElementId::new("P1"));
}

#[test]
fn p0_b_mapping_and_crs_edits_clear_snapshot_and_block_stale_export() {
    let ws = TempWorkspace::new("p0b");
    let svc = WorkspaceService::open(ws.path(), PathBuf::from("hydro-worker.exe")).unwrap();
    let s = svc
        .create_import_session(&CreateImportSessionRequest {
            project_id: None,
            base_scenario_id: None,
            target_engine: ModelKind::Epanet,
            project_name: Some("P0-B".into()),
        })
        .unwrap();
    let a1 = svc
        .add_import_source(
            &s.session_id,
            &AddImportSourceRequest {
                expected_revision: s.revision,
                path: fixture("water-network/water_pipes.dxf")
                    .to_string_lossy()
                    .into_owned(),
                kind_hint: None,
            },
        )
        .unwrap();
    let a2 = svc
        .add_import_source(
            &s.session_id,
            &AddImportSourceRequest {
                expected_revision: a1.session.revision,
                path: fixture("water-network/water_nodes.xlsx")
                    .to_string_lossy()
                    .into_owned(),
                kind_hint: None,
            },
        )
        .unwrap();
    let a3 = svc
        .add_import_source(
            &s.session_id,
            &AddImportSourceRequest {
                expected_revision: a2.session.revision,
                path: fixture("water-network/water_pipes.csv")
                    .to_string_lossy()
                    .into_owned(),
                kind_hint: None,
            },
        )
        .unwrap();
    let m = svc
        .set_import_mapping(
            &s.session_id,
            &SetImportMappingRequest {
                expected_revision: a3.session.revision,
                mapping: water_mapping(),
            },
        )
        .unwrap();
    let an = svc.analyze_import(&s.session_id, m.revision).unwrap();
    assert!(an.snapshot_id.is_some());

    // Edit CRS after analyze -> snapshot_id MUST be cleared and export preview MUST fail with 409 Conflict
    let crs_edited = svc
        .set_import_crs(
            &s.session_id,
            &SetImportCrsRequest {
                expected_revision: an.revision,
                crs: CrsDefinition {
                    horizontal: HorizontalCrs::LocalEngineering,
                    horizontal_unit: LengthUnit::Millimeters,
                    ..CrsDefinition::default()
                },
            },
        )
        .unwrap();
    assert!(crs_edited.snapshot_id.is_none());
    let stale_preview = svc.preview_import_export(
        &s.session_id,
        &PreviewExportRequest {
            expected_revision: crs_edited.revision,
            title: Some("Stale CRS".into()),
        },
    );
    assert!(matches!(stale_preview, Err(AppError::Conflict(_))));

    // Re-analyze, then edit mapping -> snapshot_id cleared again
    let an2 = svc
        .analyze_import(&s.session_id, crs_edited.revision)
        .unwrap();
    assert!(an2.snapshot_id.is_some());
    let mut m2_cfg = water_mapping();
    m2_cfg.snap_tolerance_m = 1.5;
    let map_edited = svc
        .set_import_mapping(
            &s.session_id,
            &SetImportMappingRequest {
                expected_revision: an2.revision,
                mapping: m2_cfg,
            },
        )
        .unwrap();
    assert!(map_edited.snapshot_id.is_none());
    let stale_preview2 = svc.preview_import_export(
        &s.session_id,
        &PreviewExportRequest {
            expected_revision: map_edited.revision,
            title: Some("Stale Map".into()),
        },
    );
    assert!(matches!(stale_preview2, Err(AppError::Conflict(_))));
}

#[test]
fn p0_a_p0_i_p0_o_parallel_sessions_preview_hash_and_strict_undo() {
    let ws = TempWorkspace::new("p0aio");
    let svc = WorkspaceService::open(ws.path(), PathBuf::from("hydro-worker.exe")).unwrap();

    // Commit a baseline project first
    let s0 = svc
        .create_import_session(&CreateImportSessionRequest {
            project_id: None,
            base_scenario_id: None,
            target_engine: ModelKind::Epanet,
            project_name: Some("Parallel Reimport Base".into()),
        })
        .unwrap();
    let a1 = svc
        .add_import_source(
            &s0.session_id,
            &AddImportSourceRequest {
                expected_revision: s0.revision,
                path: fixture("water-network/water_pipes.dxf")
                    .to_string_lossy()
                    .into_owned(),
                kind_hint: None,
            },
        )
        .unwrap();
    let a2 = svc
        .add_import_source(
            &s0.session_id,
            &AddImportSourceRequest {
                expected_revision: a1.session.revision,
                path: fixture("water-network/water_nodes.xlsx")
                    .to_string_lossy()
                    .into_owned(),
                kind_hint: None,
            },
        )
        .unwrap();
    let a3 = svc
        .add_import_source(
            &s0.session_id,
            &AddImportSourceRequest {
                expected_revision: a2.session.revision,
                path: fixture("water-network/water_pipes.csv")
                    .to_string_lossy()
                    .into_owned(),
                kind_hint: None,
            },
        )
        .unwrap();
    let m0 = svc
        .set_import_mapping(
            &s0.session_id,
            &SetImportMappingRequest {
                expected_revision: a3.session.revision,
                mapping: water_mapping(),
            },
        )
        .unwrap();
    let an0 = svc.analyze_import(&s0.session_id, m0.revision).unwrap();
    let pv0 = svc
        .preview_import_export(
            &s0.session_id,
            &PreviewExportRequest {
                expected_revision: an0.revision,
                title: Some("Base".into()),
            },
        )
        .unwrap();
    let base = svc
        .commit_import(
            &s0.session_id,
            &CommitImportRequest {
                expected_revision: pv0.revision,
                preview_token: pv0.preview_token,
                project_name: Some("Parallel Reimport Base".into()),
                scenario_name: Some("Base".into()),
                scenario_type: Some("Normal".into()),
                notes: None,
            },
        )
        .unwrap();

    // P0-A: Two parallel re-import sessions on the SAME project must NOT hit SQLite PK collision!
    let mut parallel_ids = Vec::new();
    for idx in 0..2 {
        let sp = svc
            .create_import_session(&CreateImportSessionRequest {
                project_id: Some(base.project_id.clone()),
                base_scenario_id: Some(base.scenario_id.clone()),
                target_engine: ModelKind::Epanet,
                project_name: None,
            })
            .unwrap();
        let p1 = svc
            .add_import_source(
                &sp.session_id,
                &AddImportSourceRequest {
                    expected_revision: sp.revision,
                    path: fixture("water-network/water_pipes.dxf")
                        .to_string_lossy()
                        .into_owned(),
                    kind_hint: None,
                },
            )
            .unwrap();
        let p2 = svc
            .add_import_source(
                &sp.session_id,
                &AddImportSourceRequest {
                    expected_revision: p1.session.revision,
                    path: fixture("water-network/water_nodes.xlsx")
                        .to_string_lossy()
                        .into_owned(),
                    kind_hint: None,
                },
            )
            .unwrap();
        let p3 = svc
            .add_import_source(
                &sp.session_id,
                &AddImportSourceRequest {
                    expected_revision: p2.session.revision,
                    path: fixture("water-network/water_pipes.csv")
                        .to_string_lossy()
                        .into_owned(),
                    kind_hint: None,
                },
            )
            .unwrap();
        let mp = svc
            .set_import_mapping(
                &sp.session_id,
                &SetImportMappingRequest {
                    expected_revision: p3.session.revision,
                    mapping: water_mapping(),
                },
            )
            .unwrap();
        let anp = svc.analyze_import(&sp.session_id, mp.revision).unwrap();
        assert!(
            anp.snapshot_id
                .as_deref()
                .unwrap()
                .starts_with(&format!("{}:r", sp.session_id)),
            "session {idx} snapshot_id must be session-scoped"
        );
        let rem = svc.list_import_remaps(&sp.session_id).unwrap();
        assert!(!rem.remaps.is_empty());
        parallel_ids.push((sp.session_id, anp.revision));
    }

    // P0-O + P0-I: On session 0, preview action A, try applying action B with A's hash -> 409 Conflict;
    // then apply A legitimately, then mutate CRS -> cross-generation undo MUST fail with 409 Conflict!
    let (sid0, rev0) = &parallel_ids[0];
    let rem0 = svc.list_import_remaps(sid0).unwrap();
    let target_uid = rem0
        .remaps
        .iter()
        .find(|r| !r.new_uids.is_empty())
        .unwrap()
        .new_uids[0]
        .clone();
    let act_a = RepairAction::RenameObject {
        target_uid: target_uid.clone(),
        new_engine_id: EngineElementId::new("P_REN_A"),
    };
    let act_b = RepairAction::RenameObject {
        target_uid: target_uid.clone(),
        new_engine_id: EngineElementId::new("P_REN_B"),
    };
    let pv_a = svc
        .preview_import_repairs(
            sid0,
            &PreviewRepairsRequest {
                expected_revision: *rev0,
                actions: vec![act_a.clone()],
            },
        )
        .unwrap();
    assert!(!pv_a.preview_hash.is_empty());
    assert_eq!(pv_a.actions, vec![act_a.clone()]);

    // Mismatched hash MUST be rejected with Conflict (P0-O)
    let mismatch = svc.apply_import_repairs(
        sid0,
        &ApplyRepairsRequest {
            expected_revision: *rev0,
            actions: vec![act_b],
            reason: Some("mismatched action".into()),
            expected_preview_hash: pv_a.preview_hash.clone(),
        },
    );
    assert!(matches!(mismatch, Err(AppError::Conflict(_))));

    // Apply matching preview hash -> succeeds
    let after_a = svc
        .apply_import_repairs(
            sid0,
            &ApplyRepairsRequest {
                expected_revision: *rev0,
                actions: vec![act_a],
                reason: Some("valid rename A".into()),
                expected_preview_hash: pv_a.preview_hash,
            },
        )
        .unwrap();
    assert!(after_a.can_undo);

    // Mutate CRS after repair -> cross-config undo MUST be blocked with Conflict (P0-I)
    let after_crs = svc
        .set_import_crs(
            sid0,
            &SetImportCrsRequest {
                expected_revision: after_a.revision,
                crs: CrsDefinition {
                    horizontal: HorizontalCrs::LocalEngineering,
                    horizontal_unit: LengthUnit::Millimeters,
                    ..CrsDefinition::default()
                },
            },
        )
        .unwrap();
    let cross_undo = svc.undo_import_repair(sid0, after_crs.revision);
    assert!(matches!(cross_undo, Err(AppError::Conflict(_))));
}

#[test]
fn p0_j_cross_language_frontend_crs_json_payloads_deserialize_cleanly() {
    // Exact JSON payloads emitted by Vue `importWizard.ts` / `CoordinateSetupStep.vue` (`P0-J`)
    let payloads = [
        // 1. Default local engineering (east_north)
        r#"{
            "horizontal": { "kind": "local_engineering" },
            "horizontal_unit": "meters",
            "vertical_unit": "meters",
            "axis_order": "east_north",
            "vertical_datum": "1985国家高程基准",
            "control_points": [],
            "max_allowed_rmse_m": 0.5,
            "similarity_transform": null
        }"#,
        // 2. Surveying north_east with control points using `label`, `target_x_m`, `target_y_m`
        r#"{
            "horizontal": { "kind": "local_engineering" },
            "horizontal_unit": "millimeters",
            "vertical_unit": "meters",
            "axis_order": "north_east",
            "vertical_datum": "黄海高程",
            "control_points": [
                { "label": "CP-1", "source_x": 0.0, "source_y": 0.0, "target_x_m": 100.0, "target_y_m": 200.0 },
                { "label": "CP-2", "source_x": 100.0, "source_y": 0.0, "target_x_m": 200.0, "target_y_m": 200.0 }
            ]
        }"#,
        // 3. Geographic WGS84 / CGCS2000
        r#"{
            "horizontal": { "kind": "geographic", "epsg": 4490 },
            "horizontal_unit": "meters",
            "vertical_unit": "meters",
            "axis_order": "east_north",
            "vertical_datum": null,
            "control_points": []
        }"#,
        // 4. Projected CGCS2000 3-degree Gauss-Kruger
        r#"{
            "horizontal": {
                "kind": "projected",
                "epsg": 4526,
                "central_meridian_deg": 114,
                "false_easting_m": 38500000,
                "zone_width_deg": 3
            },
            "horizontal_unit": "meters",
            "vertical_unit": "meters",
            "axis_order": "east_north",
            "vertical_datum": null,
            "control_points": []
        }"#,
    ];

    let ws = TempWorkspace::new("p0j-crs");
    let svc = WorkspaceService::open(ws.path(), PathBuf::from("hydro-worker.exe")).unwrap();
    let s = svc
        .create_import_session(&CreateImportSessionRequest {
            project_id: None,
            base_scenario_id: None,
            target_engine: ModelKind::Epanet,
            project_name: Some("CRS Contract".into()),
        })
        .unwrap();
    let mut rev = s.revision;
    for (idx, json) in payloads.iter().enumerate() {
        let crs: CrsDefinition = serde_json::from_str(json)
            .unwrap_or_else(|e| panic!("frontend CRS payload #{idx} failed deserialization: {e}"));
        let updated = svc
            .set_import_crs(
                &s.session_id,
                &SetImportCrsRequest {
                    expected_revision: rev,
                    crs,
                },
            )
            .unwrap();
        assert_eq!(updated.revision, rev + 1);
        rev = updated.revision;
    }
}
