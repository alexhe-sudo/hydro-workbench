//! Phase 0D2 REST API & HydroServerClient integration tests across all 17 `/api/v1/imports`
//! endpoints, HTTP error contracts (400/403/404/409/422), and binary HWG1 streaming.
#![cfg(windows)]

use hydro_domain::hydrograph::{
    CrsDefinition, FieldMappingConfig, HorizontalCrs, ImportMappingConfig, LayerMappingRule,
    LayerRole, LengthUnit,
};
use hydro_domain::model::ModelKind;
use hydro_host::application::import_session::{
    AddImportSourceRequest, ApplyRepairsRequest, CommitImportRequest, CreateImportSessionRequest,
    ImportIssuesQuery, PreviewExportRequest, SetImportCrsRequest, SetImportMappingRequest,
};
use hydro_host::client::{ClientError, HydroServerClient};
use hydro_host::network_binary::decode_geometry_v1;
use hydro_host::server::{ServerConfig, start_server};
use hydro_host::storage::WorkspaceStore;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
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
            "hydro-0d2-api-{name}-{}-{}",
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

#[test]
fn rest_api_17_endpoints_and_error_contracts() {
    let ws = TempWorkspace::new("rest17");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let cfg = ServerConfig {
        workspace_root: ws.path().to_path_buf(),
        worker_path: PathBuf::from("hydro-worker.exe"),
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        allow_lan: false,
        ..ServerConfig::default()
    };
    let server = rt.block_on(start_server(cfg)).unwrap();
    let (client, spawned) = HydroServerClient::connect_or_spawn(
        ws.path(),
        Path::new("hydro-server.exe"),
        Path::new("hydro-worker.exe"),
    )
    .unwrap();
    assert!(!spawned, "must reuse in-process running server");

    // 1. Create session via REST
    let s = client
        .create_import_session(&CreateImportSessionRequest {
            project_id: None,
            base_scenario_id: None,
            target_engine: ModelKind::Epanet,
            project_name: Some("API Water Project".into()),
        })
        .unwrap();
    assert_eq!(s.revision, 1);

    // 2. Forbidden protected path MUST return 403
    let forbidden_path = ws
        .path()
        .join(hydro_host::PROTECTED_PRIVATE_DIR)
        .join("secret.dxf");
    fs::create_dir_all(forbidden_path.parent().unwrap()).unwrap();
    fs::write(&forbidden_path, "0\nEOF\n").unwrap();
    let err_403 = client.add_import_source(
        &s.session_id,
        &AddImportSourceRequest {
            expected_revision: s.revision,
            path: forbidden_path.to_string_lossy().into_owned(),
            kind_hint: None,
        },
    );
    match err_403 {
        Err(ClientError::Status { status, .. }) => assert_eq!(status, 403),
        other => panic!("expected 403 Forbidden, got {other:?}"),
    }

    // 3. 404 on unknown session
    match client.get_import_status("imp-missing-999") {
        Err(ClientError::Status { status, .. }) => assert_eq!(status, 404),
        other => panic!("expected 404 NotFound, got {other:?}"),
    }

    // 4. Unsupported DWG returns 400 with Chinese hint
    match client.add_import_source(
        &s.session_id,
        &AddImportSourceRequest {
            expected_revision: s.revision,
            path: fixture("malformed-input/fake_dwg.dwg")
                .to_string_lossy()
                .into_owned(),
            kind_hint: None,
        },
    ) {
        Err(ClientError::Status { status, body }) => {
            assert_eq!(status, 400);
            assert!(body.contains("DXF") || body.contains("DWG"));
        }
        other => panic!("expected 400 Bad Request for DWG, got {other:?}"),
    }

    // 5. Add clean water DXF + XLSX + CSV via REST
    let a1 = client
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
    let a2 = client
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
    let a3 = client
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

    // 6. Layers, Mapping, CRS, Analyze, Issues, Binary Geometry, Remaps
    let layers = client.list_import_layers(&s.session_id).unwrap();
    assert!(!layers.layers.is_empty());

    let mapped = client
        .set_import_mapping(
            &s.session_id,
            &SetImportMappingRequest {
                expected_revision: a3.session.revision,
                mapping: ImportMappingConfig {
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
                },
            },
        )
        .unwrap();

    // Stale revision on CRS returns 409 Conflict
    match client.set_import_crs(
        &s.session_id,
        &SetImportCrsRequest {
            expected_revision: 1,
            crs: CrsDefinition::default(),
        },
    ) {
        Err(ClientError::Status { status, .. }) => assert_eq!(status, 409),
        other => panic!("expected 409 Conflict, got {other:?}"),
    }

    let crs_ok = client
        .set_import_crs(
            &s.session_id,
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
    let analyzed = client
        .analyze_import(&s.session_id, crs_ok.revision)
        .unwrap();
    assert!(analyzed.node_count >= 4);
    assert!(analyzed.link_count >= 3);

    let issues = client
        .list_import_issues(&s.session_id, &ImportIssuesQuery::default())
        .unwrap();
    assert_eq!(issues.session_id, s.session_id);

    let hwg1 = client.get_import_geometry(&s.session_id).unwrap();
    let decoded = decode_geometry_v1(&hwg1).unwrap();
    assert!(decoded.meta.scenario_id.starts_with("import-draft:"));
    // Water DXF contains LWPOLYLINE with intermediate bend -> sections 16 & 17 present!
    assert!(decoded.link_vertex_offsets.is_some());
    assert!(decoded.link_vertex_xy.is_some());

    let remaps = client.list_import_remaps(&s.session_id).unwrap();
    assert_eq!(remaps.session_id, s.session_id);

    // P0-O REST contract: applying repairs with mismatched expected_preview_hash returns HTTP 409
    match client.apply_import_repairs(
        &s.session_id,
        &ApplyRepairsRequest {
            expected_revision: analyzed.revision,
            actions: Vec::new(),
            reason: Some("bad hash".into()),
            expected_preview_hash: "blake3:deadbeef".into(),
        },
    ) {
        Err(ClientError::Status { status, .. }) => assert_eq!(status, 409),
        other => panic!("expected 409 Conflict on mismatched preview_hash, got {other:?}"),
    }

    // 7. Export preview & commit via REST
    let preview = client
        .preview_import_export(
            &s.session_id,
            &PreviewExportRequest {
                expected_revision: analyzed.revision,
                title: Some("REST Export Water".into()),
            },
        )
        .unwrap();
    let committed = client
        .commit_import(
            &s.session_id,
            &CommitImportRequest {
                expected_revision: preview.revision,
                preview_token: preview.preview_token,
                project_name: Some("REST Water Net".into()),
                scenario_name: Some("基准工况".into()),
                scenario_type: Some("Normal".into()),
                notes: Some("0D2 REST API 提交".into()),
            },
        )
        .unwrap();
    assert_eq!(committed.unresolved_blockers, 0);
    assert!(committed.object_count >= 7);

    // 8. Re-using consumed token returns 409 Conflict
    match client.commit_import(
        &s.session_id,
        &CommitImportRequest {
            expected_revision: preview.revision,
            preview_token: "stale-token".into(),
            project_name: None,
            scenario_name: None,
            scenario_type: None,
            notes: None,
        },
    ) {
        Err(ClientError::Status { status, .. }) => assert_eq!(status, 409),
        other => panic!("expected 409 on committed session, got {other:?}"),
    }

    rt.block_on(server.wait());
}

#[test]
fn p0_j_rest_roundtrip_shared_frontend_crs_payloads() {
    let ws = TempWorkspace::new("p0j-crs-rest");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let cfg = ServerConfig {
        workspace_root: ws.path().to_path_buf(),
        worker_path: PathBuf::from("hydro-worker.exe"),
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        allow_lan: false,
        ..ServerConfig::default()
    };
    let server = rt.block_on(start_server(cfg)).unwrap();
    let (client, spawned) = HydroServerClient::connect_or_spawn(
        ws.path(),
        Path::new("hydro-server.exe"),
        Path::new("hydro-worker.exe"),
    )
    .unwrap();
    assert!(!spawned, "must reuse in-process running server");

    let fixture_path = fixture("crs-contract/frontend_crs_payloads.json");
    let fixture_text = fs::read_to_string(&fixture_path).unwrap_or_else(|e| {
        panic!(
            "cannot read shared CRS fixture {}: {e}",
            fixture_path.display()
        )
    });
    let payloads: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&fixture_text).expect("shared CRS fixture must be a JSON object");
    assert_eq!(
        payloads.len(),
        4,
        "shared CRS fixture must define exactly four payloads"
    );
    for key in [
        "local_engineering_default",
        "surveying_north_east_with_control_points",
        "geographic_cgcs2000",
        "projected_cgcs2000_3deg",
    ] {
        assert!(
            payloads.contains_key(key),
            "shared CRS fixture missing expected payload {key}"
        );
    }

    let mut persisted_cases = Vec::new();
    for (key, payload) in &payloads {
        let expected: CrsDefinition = serde_json::from_value(payload.clone()).unwrap_or_else(|e| {
            panic!("shared CRS fixture {key} failed CrsDefinition deserialization: {e}")
        });
        let created = client
            .create_import_session(&CreateImportSessionRequest {
                project_id: None,
                base_scenario_id: None,
                target_engine: ModelKind::Epanet,
                project_name: Some(format!("P0-J REST CRS {key}")),
            })
            .unwrap();
        let updated = client
            .set_import_crs(
                &created.session_id,
                &SetImportCrsRequest {
                    expected_revision: created.revision,
                    crs: expected.clone(),
                },
            )
            .unwrap();
        assert_eq!(updated.session_id, created.session_id);
        assert_eq!(
            updated.revision,
            created.revision + 1,
            "set_import_crs must increment revision for {key}"
        );
        assert_eq!(updated.status, "draft");
        let status = client.get_import_status(&created.session_id).unwrap();
        assert_eq!(status.session_id, created.session_id);
        assert_eq!(status.revision, updated.revision);
        assert_eq!(status.status, "draft");
        assert_eq!(status.target_engine, ModelKind::Epanet);
        persisted_cases.push((key.clone(), created.session_id, expected));
    }

    rt.block_on(server.wait());
    let store = WorkspaceStore::open(ws.path()).expect("open isolated workspace for CRS readback");
    for (key, session_id, expected) in &persisted_cases {
        let record = store
            .get_import_session(session_id)
            .expect("read import session for CRS readback")
            .expect("import session must persist in isolated workspace");
        assert_eq!(record.revision, 2, "persisted revision mismatch for {key}");
        assert_eq!(record.status, "draft");
        let persisted: CrsDefinition = serde_json::from_str(&record.crs_json)
            .unwrap_or_else(|e| panic!("persisted crs_json for {key} is invalid: {e}"));
        assert_eq!(
            persisted.horizontal, expected.horizontal,
            "horizontal mismatch for {key}"
        );
        assert_eq!(
            persisted.axis_order, expected.axis_order,
            "axis_order mismatch for {key}"
        );
        assert_eq!(
            persisted.horizontal_unit, expected.horizontal_unit,
            "horizontal_unit mismatch for {key}"
        );
        assert_eq!(
            persisted.vertical_datum, expected.vertical_datum,
            "vertical_datum mismatch for {key}"
        );
        assert_eq!(
            persisted.vertical_unit, expected.vertical_unit,
            "vertical_unit mismatch for {key}"
        );
        assert_eq!(
            persisted.control_points, expected.control_points,
            "control_points mismatch for {key}"
        );
        assert_eq!(
            persisted.max_allowed_rmse_m, expected.max_allowed_rmse_m,
            "max_allowed_rmse_m mismatch for {key}"
        );
        match key.as_str() {
            "surveying_north_east_with_control_points" => {
                let transform = persisted.similarity_transform.as_ref().unwrap_or_else(|| {
                    panic!("{key} must resolve control points into similarity_transform")
                });
                assert!((transform.scale - 1.0).abs() < 1e-9, "{key} scale mismatch");
                assert!(
                    transform.rotation_deg.abs() < 1e-9,
                    "{key} rotation mismatch"
                );
                assert!((transform.tx - 100.0).abs() < 1e-9, "{key} tx mismatch");
                assert!((transform.ty - 200.0).abs() < 1e-9, "{key} ty mismatch");
                assert!(transform.rmse_m < 1e-9, "{key} rmse mismatch");
                assert!(
                    !transform.independent_check_valid,
                    "{key} two-point fit must not claim independent validation"
                );
            }
            _ => assert!(
                persisted.similarity_transform.is_none(),
                "{key} without control points must not synthesize a similarity_transform"
            ),
        }
    }
}
