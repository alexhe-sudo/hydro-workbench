//! Phase 0D2 real REST closed-loop regression:
//! initial import -> hard constraint + approved project citation -> re-import with real
//! P1 diameter/length change -> REST dependency review -> commit -> REST solve -> REST DOCX
//! export -> decompressed `word/document.xml` invalidation evidence assertions.
#![cfg(windows)]

use hydro_domain::facts::ExecutionStatus;
use hydro_domain::hydrograph::{
    BindingState, CrsDefinition, DependencyDecision, DependencyKind, FieldMappingConfig,
    HorizontalCrs, ImportMappingConfig, LayerMappingRule, LayerRole, LengthUnit,
};
use hydro_domain::model::ModelKind;
use hydro_host::application::import_session::{
    AddImportSourceRequest, CommitImportRequest, CreateImportSessionRequest,
    DependencyDecisionInput, PreviewExportRequest, ReviewDependenciesRequest, SetImportCrsRequest,
    SetImportMappingRequest,
};
use hydro_host::application::{ProjectMemoryProposalRequest, ProjectMemoryReviewRequest};
use hydro_host::client::{ClientError, HydroServerClient, RunAdminRequest};
use hydro_host::constraints::{ConstraintField, ObjectType, ProjectConstraint};
use hydro_host::server::{ServerConfig, start_server};
use std::fs;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use zip::ZipArchive;

fn repo_root() -> PathBuf {
    fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap()
}

fn fixture(rel: &str) -> PathBuf {
    repo_root().join("fixtures").join("0d2").join(rel)
}

fn locate_worker_binary() -> PathBuf {
    let exe_name = format!("hydro-worker{}", std::env::consts::EXE_SUFFIX);
    if let Ok(raw) = std::env::var("HYDRO_WORKER_PATH") {
        let candidate = PathBuf::from(raw);
        if candidate.is_file() {
            return candidate;
        }
    }
    let profiles: [&str; 2] = if cfg!(debug_assertions) {
        ["debug", "release"]
    } else {
        ["release", "debug"]
    };
    let mut target_roots = vec![repo_root().join("target")];
    if let Ok(target) = std::env::var("CARGO_TARGET_DIR") {
        let target = PathBuf::from(target);
        let target = if target.is_absolute() {
            target
        } else {
            repo_root().join(target)
        };
        target_roots.insert(0, target);
    }
    for root in target_roots {
        for profile in profiles {
            let candidate = root.join(profile).join(&exe_name);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    panic!(
        "未找到隔离 REST 闭环测试所需的 hydro-worker 可执行文件：{}",
        repo_root().join("target/debug").join(exe_name).display()
    );
}

struct TempWorkspace(PathBuf);

impl TempWorkspace {
    fn new(name: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let tmp_root = repo_root().join("target").join("tmp");
        fs::create_dir_all(&tmp_root).expect("create repository target/tmp");
        let dir = tmp_root.join(format!(
            "hydro-0d2-rest-{name}-{}-{}",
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

fn docx_document_xml(path: &Path) -> String {
    let file = fs::File::open(path)
        .unwrap_or_else(|error| panic!("cannot open DOCX {}: {error}", path.display()));
    let mut archive = ZipArchive::new(file)
        .unwrap_or_else(|error| panic!("cannot read DOCX ZIP {}: {error}", path.display()));
    let mut entry = archive
        .by_name("word/document.xml")
        .expect("DOCX must contain word/document.xml");
    let mut xml = String::new();
    entry
        .read_to_string(&mut xml)
        .expect("word/document.xml must be valid UTF-8");
    xml
}

#[test]
fn rest_reimport_constraint_review_solves_and_invalidates_docx_citation_body() {
    let ws = TempWorkspace::new("closed-loop");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let cfg = ServerConfig {
        workspace_root: ws.path().to_path_buf(),
        worker_path: locate_worker_binary(),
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

    // 1. Initial water-network import and commit through real REST endpoints.
    let s0 = client
        .create_import_session(&CreateImportSessionRequest {
            project_id: None,
            base_scenario_id: None,
            target_engine: ModelKind::Epanet,
            project_name: Some("REST Closed Loop Project".into()),
        })
        .unwrap();
    let a1 = client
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
    let a2 = client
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
    let a3 = client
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
    let m0 = client
        .set_import_mapping(
            &s0.session_id,
            &SetImportMappingRequest {
                expected_revision: a3.session.revision,
                mapping: water_mapping(),
            },
        )
        .unwrap();
    let c0 = client
        .set_import_crs(
            &s0.session_id,
            &SetImportCrsRequest {
                expected_revision: m0.revision,
                crs: CrsDefinition {
                    horizontal: HorizontalCrs::LocalEngineering,
                    horizontal_unit: LengthUnit::Meters,
                    ..CrsDefinition::default()
                },
            },
        )
        .unwrap();
    let an0 = client.analyze_import(&s0.session_id, c0.revision).unwrap();
    let pv0 = client
        .preview_import_export(
            &s0.session_id,
            &PreviewExportRequest {
                expected_revision: an0.revision,
                title: Some("REST Initial Root".into()),
            },
        )
        .unwrap();
    let root = client
        .commit_import(
            &s0.session_id,
            &CommitImportRequest {
                expected_revision: pv0.revision,
                preview_token: pv0.preview_token,
                project_name: Some("REST Closed Loop Project".into()),
                scenario_name: Some("初始底图".into()),
                scenario_type: Some("Normal".into()),
                notes: Some("REST 闭环根工况".into()),
            },
        )
        .unwrap();
    assert_eq!(root.unresolved_blockers, 0);
    let orig_base_doc_hash = client
        .list_projects()
        .unwrap()
        .into_iter()
        .find(|project| project.project_id == root.project_id)
        .expect("committed project must be listed via REST")
        .base_doc_hash;

    // 2. Confirm the P1 hard constraint and approve a project citation via REST.
    let constraint = ProjectConstraint {
        constraint_id: "hc-p1-rest-lock".into(),
        project_id: root.project_id.clone(),
        model_version: orig_base_doc_hash.clone(),
        scenario_ids: vec![root.scenario_id.clone()],
        object_type: ObjectType::Link,
        object_ids: vec!["P1".into()],
        fields: vec![ConstraintField::Diameter],
        expires_at: 4_102_444_800,
    };
    let confirmed = client
        .confirm_project_constraint(&root.project_id, &constraint)
        .unwrap();
    assert_eq!(confirmed["action"], "confirm");
    assert_eq!(confirmed["constraint_id"], "hc-p1-rest-lock");

    let proposed = client
        .propose_project_memory(
            &root.project_id,
            &ProjectMemoryProposalRequest {
                item_type: Some("annotation".into()),
                content: "P1 主干管按 GB 50013-2018 第 7.1.3 条校核流速与管径".into(),
                source_ref: None,
                scope: Some(serde_json::json!({
                    "object_ids": ["P1"],
                    "rule_id": "water.pipe_max_velocity",
                    "standard": "GB 50013-2018",
                    "clause": "7.1.3"
                })),
                scope_json: None,
                proposed_by: Some("design_lead".into()),
            },
        )
        .unwrap();
    let approved = client
        .review_project_memory(
            &root.project_id,
            &proposed.memory_id,
            &ProjectMemoryReviewRequest {
                decision: "approve".into(),
                reviewer_note: Some("REST 审批通过作为基准工况引文依据".into()),
                scope: None,
            },
        )
        .unwrap();
    assert_eq!(approved.item.status, "approved");

    // 3. Re-import with a CSV where P1 is really changed from 300 -> 400 mm and 104.4 -> 115 m.
    let mod_csv = ws.path().join("water_pipes.csv");
    let orig_csv = fs::read_to_string(fixture("water-network/water_pipes.csv")).unwrap();
    assert_eq!(orig_csv.matches("内径300").count(), 1);
    assert_eq!(orig_csv.matches("104.4").count(), 1);
    let updated_csv = orig_csv
        .replace("内径300", "内径400")
        .replace("104.4", "115.0");
    assert_ne!(updated_csv, orig_csv);
    assert!(!updated_csv.contains("内径300"));
    assert!(!updated_csv.contains("104.4"));
    let updated_p1_line = updated_csv
        .lines()
        .find(|line| line.trim_start_matches('\u{feff}').starts_with("P1,"))
        .expect("updated CSV must keep the P1 row");
    assert!(updated_p1_line.contains(",内径400,115.0,"));
    fs::write(&mod_csv, updated_csv).unwrap();

    let s1 = client
        .create_import_session(&CreateImportSessionRequest {
            project_id: Some(root.project_id.clone()),
            base_scenario_id: Some(root.scenario_id.clone()),
            target_engine: ModelKind::Epanet,
            project_name: None,
        })
        .unwrap();
    let r1 = client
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
    let r2 = client
        .add_import_source(
            &s1.session_id,
            &AddImportSourceRequest {
                expected_revision: r1.session.revision,
                path: fixture("water-network/water_nodes.xlsx")
                    .to_string_lossy()
                    .into_owned(),
                kind_hint: None,
            },
        )
        .unwrap();
    let r3 = client
        .add_import_source(
            &s1.session_id,
            &AddImportSourceRequest {
                expected_revision: r2.session.revision,
                path: mod_csv.to_string_lossy().into_owned(),
                kind_hint: None,
            },
        )
        .unwrap();
    let m1 = client
        .set_import_mapping(
            &s1.session_id,
            &SetImportMappingRequest {
                expected_revision: r3.session.revision,
                mapping: water_mapping(),
            },
        )
        .unwrap();
    let c1 = client
        .set_import_crs(
            &s1.session_id,
            &SetImportCrsRequest {
                expected_revision: m1.revision,
                crs: CrsDefinition {
                    horizontal: HorizontalCrs::LocalEngineering,
                    horizontal_unit: LengthUnit::Meters,
                    ..CrsDefinition::default()
                },
            },
        )
        .unwrap();
    let an1 = client.analyze_import(&s1.session_id, c1.revision).unwrap();

    // 4. Both hard constraint and approved citation MUST block until reviewed via REST.
    let remaps = client.list_import_remaps(&s1.session_id).unwrap();
    let hc_impact = remaps
        .dependency_impacts
        .iter()
        .find(|impact| {
            impact.kind == DependencyKind::HardConstraint
                && impact.dependency_id == "hc-p1-rest-lock"
        })
        .expect("REST re-import must expose hard-constraint dependency impact")
        .clone();
    assert!(hc_impact.blocking_commit);
    let citation_impact = remaps
        .dependency_impacts
        .iter()
        .find(|impact| {
            impact.kind == DependencyKind::StandardCitation
                && impact.dependency_id == approved.item.memory_id
        })
        .expect("REST re-import must expose approved citation dependency impact")
        .clone();
    assert!(
        !citation_impact.blocking_commit,
        "citation impact requires review but must not block commit by itself"
    );
    assert!(matches!(
        citation_impact.binding_state,
        BindingState::PendingReview | BindingState::Invalidated
    ));
    match client.preview_import_export(
        &s1.session_id,
        &PreviewExportRequest {
            expected_revision: an1.revision,
            title: Some("REST Must Block".into()),
        },
    ) {
        Err(ClientError::Status { status, body }) => {
            assert_eq!(status, 422, "blocked REST export preview must be 422");
            assert!(!body.is_empty());
        }
        other => panic!("expected blocked REST export preview, got {other:?}"),
    }

    let reviewed = client
        .review_import_dependencies(
            &s1.session_id,
            &ReviewDependenciesRequest {
                expected_revision: an1.revision,
                decisions: vec![
                    DependencyDecisionInput {
                        impact_id: hc_impact.impact_id.clone(),
                        decision: DependencyDecision::CarryForwardToNewTargets,
                        note: Some("REST 复核确认硬约束延续".into()),
                        replacement_constraint_id: None,
                    },
                    DependencyDecisionInput {
                        impact_id: citation_impact.impact_id.clone(),
                        decision: DependencyDecision::MarkCitationNeedsRecheck,
                        note: Some("REST 复核标定引文失效".into()),
                        replacement_constraint_id: None,
                    },
                ],
            },
        )
        .unwrap();
    assert_eq!(reviewed.pending_dependency_reviews, 0);

    let pv1 = client
        .preview_import_export(
            &s1.session_id,
            &PreviewExportRequest {
                expected_revision: reviewed.revision,
                title: Some("REST Reimport Child".into()),
            },
        )
        .unwrap();
    let child = client
        .commit_import(
            &s1.session_id,
            &CommitImportRequest {
                expected_revision: pv1.revision,
                preview_token: pv1.preview_token,
                project_name: None,
                scenario_name: Some("底图更新子工况".into()),
                scenario_type: Some("Normal".into()),
                notes: Some("REST 闭环子工况".into()),
            },
        )
        .unwrap();
    assert_eq!(child.unresolved_blockers, 0);
    let after_base_doc_hash = client
        .list_projects()
        .unwrap()
        .into_iter()
        .find(|project| project.project_id == root.project_id)
        .expect("project must remain listed via REST")
        .base_doc_hash;
    assert_eq!(after_base_doc_hash, orig_base_doc_hash);

    // 5. Old/new committed models expose P1 diameter 300 -> 400 mm and length 104.4 -> 115 m.
    let old_view = client.get_scenario_network_view(&root.scenario_id).unwrap();
    let old_p1 = old_view
        .links
        .iter()
        .find(|link| link.id == "P1")
        .expect("old baseline must contain P1");
    assert!((old_p1.diameter_mm.unwrap() - 300.0).abs() < 1e-6);
    assert!((old_p1.length_m.unwrap() - 104.4).abs() < 1e-6);
    let new_view = client
        .get_scenario_network_view(&child.scenario_id)
        .unwrap();
    let new_p1 = new_view
        .links
        .iter()
        .find(|link| link.id == "P1")
        .expect("new re-imported scenario must contain P1");
    assert!((new_p1.diameter_mm.unwrap() - 400.0).abs() < 1e-6);
    assert!((new_p1.length_m.unwrap() - 115.0).abs() < 1e-6);

    // 6. Solve both scenarios through real REST run-admin and verify solver results attach.
    let run_old = client
        .run_scenario(&root.scenario_id, &RunAdminRequest::default())
        .unwrap();
    let run_new = client
        .run_scenario(&child.scenario_id, &RunAdminRequest::default())
        .unwrap();
    assert_eq!(
        run_old.evaluation.execution.status,
        ExecutionStatus::Success
    );
    assert_eq!(
        run_new.evaluation.execution.status,
        ExecutionStatus::Success
    );
    let old_solved = client.get_scenario_network_view(&root.scenario_id).unwrap();
    assert!(old_solved.has_results);
    let new_solved = client
        .get_scenario_network_view(&child.scenario_id)
        .unwrap();
    assert!(new_solved.has_results);
    let solved_p1 = new_solved
        .links
        .iter()
        .find(|link| link.id == "P1")
        .expect("solved new scenario must contain P1");
    assert!((solved_p1.diameter_mm.unwrap() - 400.0).abs() < 1e-6);
    assert!((solved_p1.length_m.unwrap() - 115.0).abs() < 1e-6);

    // 7. Export both formal reports via REST and assert the decompressed DOCX body.
    let old_docx_path = ws.path().join("rest_old_baseline_report.docx");
    let new_docx_path = ws.path().join("rest_new_reimported_report.docx");
    let old_path_text = old_docx_path.to_string_lossy().into_owned();
    let new_path_text = new_docx_path.to_string_lossy().into_owned();
    let old_export = client
        .export_report(
            &root.scenario_id,
            None,
            Some("REST Old Baseline"),
            Some("REST 闭环旧基准报告"),
            None,
            None,
            Some(old_path_text.as_str()),
        )
        .unwrap();
    let new_export = client
        .export_report(
            &child.scenario_id,
            Some(&root.scenario_id),
            Some("REST New Reimported"),
            Some("REST 闭环新重导入报告"),
            None,
            None,
            Some(new_path_text.as_str()),
        )
        .unwrap();
    assert!(!old_export.report_id.is_empty());
    assert!(!new_export.report_id.is_empty());
    assert!(old_docx_path.is_file(), "old REST DOCX must exist");
    assert!(new_docx_path.is_file(), "new REST DOCX must exist");

    let old_xml = docx_document_xml(&old_docx_path);
    let new_xml = docx_document_xml(&new_docx_path);
    let expected_trace_id = format!("citation:{}", approved.item.memory_id);
    assert!(
        old_xml.contains(&expected_trace_id),
        "old baseline DOCX body must retain citation trace {expected_trace_id}"
    );
    assert!(
        old_xml.contains("P1 主干管按 GB 50013-2018 第 7.1.3 条校核流速与管径"),
        "old baseline DOCX body must retain approved citation content"
    );
    assert!(
        !new_xml.contains(&expected_trace_id),
        "new re-imported DOCX body must not contain invalidated citation trace {expected_trace_id}"
    );
    assert!(
        new_xml.contains("引用已失效（需复核）"),
        "new DOCX body must mark the invalidated rule as requiring human review"
    );
    assert!(
        new_xml.contains("已失效待复核（不得作为正式引文）"),
        "new DOCX body must replace the invalidated standard citation"
    );
    assert!(
        new_xml.contains("【引用已因底图重导入失效，需人工复核，不得作为正式引文】"),
        "new DOCX body must carry the re-import invalidation reason"
    );
    assert!(
        new_xml.contains("本工况因底图重导入存在"),
        "new DOCX body disclaimer must record invalidated citation count"
    );

    rt.block_on(server.wait());
}
