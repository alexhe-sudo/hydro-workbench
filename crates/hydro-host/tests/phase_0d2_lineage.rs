//! Phase 0D2 integration tests for 3-namespace identity separation
//! (`SourceEntityId`, `ObjectUid`, `EngineElementId`), content-addressed
//! snapshot immutability against same-filename content replacement, re-import
//! remapping, and full end-to-end provenance reverse lookup chain.

use hydro_domain::hydrograph::HydroGraphSnapshot;
use hydro_domain::hydrograph::crs::{AxisOrder, CrsDefinition, HorizontalCrs, LengthUnit};
use hydro_domain::hydrograph::identity::{
    EngineElementId, ObjectUid, SourceEntityId, derive_object_uid,
};
use hydro_domain::hydrograph::lineage::{
    BaselineObjectSummary, RemapKind, compute_reimport_remaps,
};
use hydro_domain::hydrograph::raw::Point2D;
use hydro_domain::hydrograph::semantic::{
    DiameterConvention, FieldValue, ImportMappingConfig, ParsedDiameter, SemanticLinkKind,
    SemanticNodeKind, SourcedField, ValueOrigin,
};
use hydro_domain::hydrograph::source::{SourceKind, SourceLocator, SourceRef, SourceSnapshotMeta};
use hydro_domain::hydrograph::topology::{
    AdoptedLengthSource, FlowDirectionBasis, GraphLink, GraphNode, TopologyGraph,
};
use hydro_domain::model::{ModelKind, Shape};
use hydro_host::PROTECTED_PRIVATE_DIR;
use hydro_host::storage::{
    EventRecord, HydroGraphBindingRecord, HydroGraphSnapshotRecord, ImportSessionRecord,
    ImportSourceRecord, ObjectRemapRecord, ProjectRecord, ScenarioGraphBindingRecord,
    ScenarioRecord, StorageError, WorkspaceStore,
};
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
            "hydro-0d2-lineage-{tag}-{}-{}-{}",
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

#[test]
fn three_identity_namespaces_stay_strictly_separated() {
    let raw_entity_a = SourceEntityId::new("dxf:src-1:handle-A10");
    let raw_entity_b = SourceEntityId::new("dxf:src-2:handle-B99");

    // Same engine ID "P12" from different frozen sources / geometries MUST yield distinct ObjectUids!
    let uid_a = derive_object_uid("link", "blake3:src-v1-aaa", "0.0,0.0->100.0,0.0", "A10");
    let uid_b = derive_object_uid(
        "link",
        "blake3:src-v2-bbb",
        "500.0,500.0->600.0,500.0",
        "B99",
    );
    let engine_id = EngineElementId::new("P12");

    assert_ne!(uid_a, uid_b);
    assert_ne!(raw_entity_a.as_str(), uid_a.as_str());
    assert_ne!(uid_a.as_str(), engine_id.as_str());
    assert_ne!(raw_entity_b.as_str(), uid_b.as_str());

    // Deterministic derivation: identical provenance + structural seed reproduces the same ObjectUid.
    let uid_a_again = derive_object_uid("link", "blake3:src-v1-aaa", "0.0,0.0->100.0,0.0", "A10");
    assert_eq!(uid_a, uid_a_again);
}

#[test]
fn content_addressed_import_blobs_prevent_same_filename_replacement_and_detect_corruption() {
    let temp = TempWorkspace::new("blob-immutability");
    let store = WorkspaceStore::open(temp.root()).unwrap();

    // Two source files share the exact same display filename "network.dxf" but have different bytes.
    let dxf_v1 = b"0\nSECTION\n2\nENTITIES\n0\nLINE\n8\nWATER\n10\n0.0\n20\n0.0\n11\n100.0\n21\n0.0\n0\nENDSEC\n0\nEOF\n";
    let dxf_v2 = b"0\nSECTION\n2\nENTITIES\n0\nLINE\n8\nWATER\n10\n0.0\n20\n0.0\n11\n250.0\n21\n0.0\n0\nENDSEC\n0\nEOF\n";

    let (hash_v1, rel_v1) = store.write_import_blob("sources", "dxf", dxf_v1).unwrap();
    let (hash_v2, rel_v2) = store.write_import_blob("sources", "dxf", dxf_v2).unwrap();

    assert_ne!(hash_v1, hash_v2);
    assert_ne!(rel_v1, rel_v2);

    // Both versions remain independently readable and integrity-verified.
    assert_eq!(store.read_import_blob(&rel_v1, &hash_v1).unwrap(), dxf_v1);
    assert_eq!(
        store
            .read_import_blob(&rel_v2, &format!("blake3:{hash_v2}"))
            .unwrap(),
        dxf_v2
    );

    // Cross-hash verification fails (cannot substitute v2 bytes under v1's digest).
    assert!(matches!(
        store.read_import_blob(&rel_v2, &hash_v1),
        Err(StorageError::CorruptBlob { .. })
    ));

    // Tampering with the blob on disk is caught immediately on read AND on re-write.
    let disk_v1 = store.resolve_workspace_path(&rel_v1).unwrap();
    fs::write(&disk_v1, b"tampered bytes").unwrap();
    assert!(matches!(
        store.read_import_blob(&rel_v1, &hash_v1),
        Err(StorageError::CorruptBlob { .. })
    ));
    assert!(matches!(
        store.write_import_blob("sources", "dxf", dxf_v1),
        Err(StorageError::CorruptBlob { .. })
    ));

    // Path traversal & protected private directory are strictly rejected.
    assert!(matches!(
        store.write_import_blob("../escape", "dxf", dxf_v2),
        Err(StorageError::InvalidPath(_))
    ));
    assert!(matches!(
        store.read_import_blob(
            &format!("blobs/{PROTECTED_PRIVATE_DIR}/secret.dxf"),
            &hash_v2
        ),
        Err(StorageError::InvalidPath(_))
    ));
}

#[test]
fn end_to_end_lineage_reverse_lookup_and_reimport_remap_chain() {
    let temp = TempWorkspace::new("reverse-lookup");
    let mut store = WorkspaceStore::open(temp.root()).unwrap();

    // 1. Freeze two multi-source files (DXF + XLSX) into content-addressed blobs.
    let dxf_bytes =
        b"0\nSECTION\n2\nENTITIES\n0\nLINE\n5\n1A2B\n8\nSUPPLY_MAIN\n0\nENDSEC\n0\nEOF\n";
    let xlsx_bytes = b"PK\x03\x04synthetic-xlsx-payload-v1";
    let (dxf_hash, dxf_relpath) = store
        .write_import_blob("sources", "dxf", dxf_bytes)
        .unwrap();
    let (xlsx_hash, xlsx_relpath) = store
        .write_import_blob("sources", "xlsx", xlsx_bytes)
        .unwrap();

    let source_ref_dxf = SourceRef {
        source_id: "src-dxf-1".into(),
        content_blake3: dxf_hash.clone(),
        parser_version: "dxf-v1".into(),
        locator: SourceLocator::Dxf {
            layer: "SUPPLY_MAIN".into(),
            entity_type: "LINE".into(),
            handle: Some("1A2B".into()),
            block_path: Vec::new(),
            byte_offset: 22,
            byte_len: 36,
        },
    };
    let source_ref_xlsx = SourceRef {
        source_id: "src-xlsx-1".into(),
        content_blake3: xlsx_hash.clone(),
        parser_version: "xlsx-v1".into(),
        locator: SourceLocator::Xlsx {
            sheet: "Pipes".into(),
            cell_ref: "C2".into(),
            row: 2,
            col: 3,
            column_name: Some("DN".into()),
        },
    };

    let uid_j1 = derive_object_uid("node", &dxf_hash, "0,0", "J1");
    let uid_j2 = derive_object_uid("node", &dxf_hash, "100,0", "J2");
    let uid_p12 = derive_object_uid("link", &dxf_hash, "0,0->100,0", "1A2B");

    let graph_v1 = TopologyGraph {
        target_engine: Some(ModelKind::Epanet),
        link_offsets_mode: None,
        nodes: vec![
            GraphNode {
                uid: uid_j1.clone(),
                engine_id: EngineElementId::new("J1"),
                kind: SemanticNodeKind::Junction,
                system_tag: Some("water".into()),
                engineering_xy: Some(Point2D { x: 0.0, y: 0.0 }),
                source_xy: Some(Point2D { x: 0.0, y: 0.0 }),
                invert_or_elevation_m: SourcedField::missing(),
                ground_elevation_m: SourcedField::missing(),
                max_depth_m: SourcedField::missing(),
                base_demand_lps: SourcedField::missing(),
                total_head_m: SourcedField::missing(),
                inflow_cms: SourcedField::missing(),
                source_entities: vec![SourceEntityId::new("dxf:src-dxf-1:J1")],
                sources: vec![source_ref_dxf.clone()],
                revision: 1,
                confirmed: true,
                excluded: false,
            },
            GraphNode {
                uid: uid_j2.clone(),
                engine_id: EngineElementId::new("J2"),
                kind: SemanticNodeKind::Junction,
                system_tag: Some("water".into()),
                engineering_xy: Some(Point2D { x: 100.0, y: 0.0 }),
                source_xy: Some(Point2D { x: 100.0, y: 0.0 }),
                invert_or_elevation_m: SourcedField::missing(),
                ground_elevation_m: SourcedField::missing(),
                max_depth_m: SourcedField::missing(),
                base_demand_lps: SourcedField::missing(),
                total_head_m: SourcedField::missing(),
                inflow_cms: SourcedField::missing(),
                source_entities: vec![SourceEntityId::new("dxf:src-dxf-1:J2")],
                sources: vec![source_ref_dxf.clone()],
                revision: 1,
                confirmed: true,
                excluded: false,
            },
        ],
        links: vec![GraphLink {
            uid: uid_p12.clone(),
            engine_id: EngineElementId::new("P12"),
            kind: SemanticLinkKind::Pipe,
            system_tag: Some("water".into()),
            is_pressure_main: true,
            from_node_uid: Some(uid_j1.clone()),
            to_node_uid: Some(uid_j2.clone()),
            vertices_m: vec![Point2D { x: 0.0, y: 0.0 }, Point2D { x: 100.0, y: 0.0 }],
            raw_z_start_m: None,
            raw_z_end_m: None,
            declared_length_m: SourcedField::missing(),
            geometric_length_m: Some(100.0),
            adopted_length_m: Some(100.0),
            adopted_length_source: Some(AdoptedLengthSource::GeometryComputed),
            direction_basis: FlowDirectionBasis::PressureBidirectional,
            diameter: SourcedField {
                value: FieldValue::Known {
                    value: ParsedDiameter {
                        raw_text: "DN300".into(),
                        convention: DiameterConvention::NominalDn,
                        nominal_dn_mm: Some(300),
                        inner_diameter_mm: Some(300.0),
                        outer_diameter_mm: None,
                        wall_thickness_mm: None,
                        material_hint: None,
                        spec_series: None,
                        requires_confirmation: false,
                        note: String::new(),
                    },
                },
                sources: vec![source_ref_xlsx.clone()],
                origin: ValueOrigin::Source,
                confirmed: true,
            },
            shape: SourcedField {
                value: FieldValue::Known {
                    value: Shape::Circular,
                },
                sources: Vec::new(),
                origin: ValueOrigin::EngineerConfirmed,
                confirmed: true,
            },
            section_spec: SourcedField::missing(),
            roughness: SourcedField::missing(),
            in_offset: SourcedField::missing(),
            out_offset: SourcedField::missing(),
            source_entities: vec![SourceEntityId::new("dxf:src-dxf-1:handle-1A2B")],
            sources: vec![source_ref_dxf.clone(), source_ref_xlsx.clone()],
            revision: 1,
            confirmed: true,
            excluded: false,
        }],
        adjacency: Vec::new(),
        components: Vec::new(),
        issues: Vec::new(),
        counts: Default::default(),
    };

    let source_metas = vec![
        SourceSnapshotMeta {
            source_id: "src-dxf-1".into(),
            filename: "supply.dxf".into(),
            kind: SourceKind::Dxf,
            content_blake3: dxf_hash.clone(),
            byte_size: dxf_bytes.len() as u64,
            encoding: "utf-8".into(),
            parser_version: "dxf-v1".into(),
            sheets: Vec::new(),
            entity_count: 3,
            unsupported_count: 0,
            warnings: Vec::new(),
        },
        SourceSnapshotMeta {
            source_id: "src-xlsx-1".into(),
            filename: "pipes.xlsx".into(),
            kind: SourceKind::Xlsx,
            content_blake3: xlsx_hash.clone(),
            byte_size: xlsx_bytes.len() as u64,
            encoding: "utf-8".into(),
            parser_version: "xlsx-v1".into(),
            sheets: vec!["Pipes".into()],
            entity_count: 1,
            unsupported_count: 0,
            warnings: Vec::new(),
        },
    ];
    let mapping = ImportMappingConfig {
        target_engine: ModelKind::Epanet,
        ..Default::default()
    };
    let crs = CrsDefinition {
        horizontal: HorizontalCrs::LocalEngineering,
        axis_order: AxisOrder::EastNorth,
        horizontal_unit: LengthUnit::Meters,
        vertical_datum: Some("1985国家高程基准".into()),
        vertical_unit: Some(LengthUnit::Meters),
        control_points: Vec::new(),
        max_allowed_rmse_m: Some(0.5),
        similarity_transform: None,
    };

    let snap_header =
        HydroGraphSnapshot::from_layers(None, &source_metas, &mapping, &crs, &graph_v1, 1).unwrap();
    let snap_bytes = serde_json::to_vec(&graph_v1).unwrap();
    let (snap_blob_hash, snap_blob_relpath) = store
        .write_import_blob("snapshots", "json", &snap_bytes)
        .unwrap();

    // 2. Persist session, sources, snapshot, bindings, and commit formal scenario.
    store
        .create_import_session(&ImportSessionRecord {
            session_id: "sess-lin-1".into(),
            project_id: None,
            base_scenario_id: None,
            target_engine: "epanet".into(),
            status: "preview_ready".into(),
            revision: 1,
            owner_role: "admin".into(),
            mapping_json: serde_json::to_string(&mapping).unwrap(),
            crs_json: serde_json::to_string(&crs).unwrap(),
            snapshot_id: Some(snap_header.snapshot_id.as_str().into()),
            preview_token: Some("tok-lin-1".into()),
            preview_payload_json: Some("{}".into()),
            preview_expires_at: Some("2099-01-01T00:00:00Z".into()),
            created_at: "2026-12-26T11:00:00Z".into(),
            updated_at: "2026-12-26T11:00:00Z".into(),
        })
        .unwrap();
    store
        .insert_import_source(&ImportSourceRecord {
            source_id: "src-dxf-1".into(),
            session_id: "sess-lin-1".into(),
            kind: "dxf".into(),
            display_name: "supply.dxf".into(),
            content_blake3: dxf_hash.clone(),
            byte_len: dxf_bytes.len() as i64,
            parser_version: "dxf-v1".into(),
            blob_relpath: dxf_relpath.clone(),
            meta_json: serde_json::to_string(&source_metas[0]).unwrap(),
            created_at: "2026-12-26T11:00:01Z".into(),
        })
        .unwrap();
    store
        .insert_import_source(&ImportSourceRecord {
            source_id: "src-xlsx-1".into(),
            session_id: "sess-lin-1".into(),
            kind: "xlsx".into(),
            display_name: "pipes.xlsx".into(),
            content_blake3: xlsx_hash.clone(),
            byte_len: xlsx_bytes.len() as i64,
            parser_version: "xlsx-v1".into(),
            blob_relpath: xlsx_relpath.clone(),
            meta_json: serde_json::to_string(&source_metas[1]).unwrap(),
            created_at: "2026-12-26T11:00:02Z".into(),
        })
        .unwrap();
    store
        .insert_hydrograph_snapshot(&HydroGraphSnapshotRecord {
            snapshot_id: snap_header.snapshot_id.as_str().into(),
            session_id: "sess-lin-1".into(),
            parent_snapshot_id: None,
            revision: 1,
            source_set_hash: snap_header.source_set_hash.clone(),
            mapping_hash: snap_header.mapping_hash.clone(),
            crs_hash: snap_header.crs_hash.clone(),
            graph_hash: snap_header.graph_hash.clone(),
            blob_relpath: snap_blob_relpath.clone(),
            summary_json: serde_json::json!({"blob_blake3": snap_blob_hash}).to_string(),
            created_at: "2026-12-26T11:00:05Z".into(),
        })
        .unwrap();
    store
        .replace_hydrograph_bindings(
            snap_header.snapshot_id.as_str(),
            &[HydroGraphBindingRecord {
                binding_id: "hb-p12".into(),
                snapshot_id: snap_header.snapshot_id.as_str().into(),
                object_uid: uid_p12.as_str().into(),
                engine_id: "P12".into(),
                object_kind: "link".into(),
                semantic_kind: "pipe".into(),
                sources_json: serde_json::to_string(&vec![source_ref_dxf, source_ref_xlsx])
                    .unwrap(),
            }],
        )
        .unwrap();

    let doc_hash_v1 = store.put_inp_blob(b"[TITLE]\nLineage V1\n[END]\n").unwrap();
    store
        .commit_import_new_project_tx(
            "sess-lin-1",
            1,
            "tok-lin-1",
            &ProjectRecord {
                project_id: "proj-lin".into(),
                name: "Lineage Project".into(),
                engine: "epanet".into(),
                base_doc_hash: doc_hash_v1.clone(),
                created_at: 1000,
                updated_at: 1000,
                metadata_json: "{}".into(),
            },
            &ScenarioRecord {
                scenario_id: "sc-lin-v1".into(),
                project_id: "proj-lin".into(),
                parent_id: None,
                name: "Base V1".into(),
                scenario_type: "root".into(),
                doc_hash: doc_hash_v1.clone(),
                patch_plan_json: None,
                patch_preview_json: None,
                created_at: 1000,
                notes: String::new(),
            },
            &ScenarioGraphBindingRecord {
                scenario_id: "sc-lin-v1".into(),
                project_id: "proj-lin".into(),
                session_id: "sess-lin-1".into(),
                snapshot_id: snap_header.snapshot_id.as_str().into(),
                graph_hash: snap_header.graph_hash.clone(),
                doc_hash: doc_hash_v1,
                created_at: "2026-12-26T11:00:10Z".into(),
            },
            &[],
            &EventRecord {
                event_id: 0,
                project_id: "proj-lin".into(),
                scenario_id: Some("sc-lin-v1".into()),
                run_id: None,
                event_type: "import.committed".into(),
                payload_json: "{}".into(),
                created_at: 1000,
            },
            "2026-12-26T11:00:10Z",
        )
        .unwrap();

    // 3. Reverse lookup chain: scenario_id + engine_id("P12") -> snapshot -> binding -> SourceRefs -> verified source blobs!
    let sc_binding = store
        .get_scenario_graph_binding("sc-lin-v1")
        .unwrap()
        .unwrap();
    let stored_snap = store
        .get_hydrograph_snapshot(&sc_binding.snapshot_id)
        .unwrap()
        .unwrap();
    assert_eq!(stored_snap.graph_hash, sc_binding.graph_hash);

    // Snapshot blob integrity verified back to TopologyGraph.
    let snap_summary: serde_json::Value = serde_json::from_str(&stored_snap.summary_json).unwrap();
    let snap_raw = store
        .read_import_blob(
            &stored_snap.blob_relpath,
            snap_summary["blob_blake3"].as_str().unwrap(),
        )
        .unwrap();
    let decoded_graph: TopologyGraph = serde_json::from_slice(&snap_raw).unwrap();
    assert_eq!(decoded_graph.links[0].uid, uid_p12);

    let obj_bindings = store
        .find_hydrograph_binding_by_engine_id(&sc_binding.snapshot_id, "p12")
        .unwrap();
    assert_eq!(obj_bindings.len(), 1);
    assert_eq!(obj_bindings[0].object_uid, uid_p12.as_str());

    let parsed_refs: Vec<SourceRef> = serde_json::from_str(&obj_bindings[0].sources_json).unwrap();
    assert_eq!(parsed_refs.len(), 2);

    let stored_sources = store.list_import_sources(&sc_binding.session_id).unwrap();
    assert_eq!(stored_sources.len(), 2);
    for sref in &parsed_refs {
        let src_row = stored_sources
            .iter()
            .find(|s| s.source_id == sref.source_id)
            .unwrap();
        assert_eq!(src_row.content_blake3, sref.content_blake3);
        let original_bytes = store
            .read_import_blob(&src_row.blob_relpath, &sref.content_blake3)
            .unwrap();
        match &sref.locator {
            SourceLocator::Dxf { layer, handle, .. } => {
                assert_eq!(layer, "SUPPLY_MAIN");
                assert_eq!(handle.as_deref(), Some("1A2B"));
                assert_eq!(original_bytes, dxf_bytes);
            }
            SourceLocator::Xlsx {
                sheet, cell_ref, ..
            } => {
                assert_eq!(sheet, "Pipes");
                assert_eq!(cell_ref, "C2");
                assert_eq!(original_bytes, xlsx_bytes);
            }
            other => panic!("unexpected locator: {other:?}"),
        }
    }

    // 4. Re-import remapping persistence: rename P12 -> P12_MAIN keeping same ObjectUid,
    //    and detect a deleted node + verify persistence in object_remaps.
    let baseline = vec![
        BaselineObjectSummary {
            uid: uid_p12.clone(),
            engine_id: EngineElementId::new("P12"),
            object_kind: "link".into(),
            centroid_xy: Some(Point2D { x: 50.0, y: 0.0 }),
            length_m: Some(100.0),
            diameter_mm: Some(300.0),
        },
        BaselineObjectSummary {
            uid: ObjectUid::new("uid-node-removed"),
            engine_id: EngineElementId::new("J99"),
            object_kind: "node".into(),
            centroid_xy: Some(Point2D { x: 999.0, y: 999.0 }),
            length_m: None,
            diameter_mm: None,
        },
    ];
    let mut graph_v2 = graph_v1;
    graph_v2.links[0].engine_id = EngineElementId::new("P12_MAIN");

    let remaps = compute_reimport_remaps(&baseline, &graph_v2, &[], 1.0);
    assert_eq!(remaps.len(), 2);
    assert_eq!(remaps[0].kind, RemapKind::Renamed);
    assert_eq!(remaps[0].old_uids, vec![uid_p12.clone()]);
    assert_eq!(remaps[0].new_uids, vec![uid_p12]);
    assert_eq!(remaps[1].kind, RemapKind::Deleted);

    store
        .create_import_session(&ImportSessionRecord {
            session_id: "sess-lin-2".into(),
            project_id: Some("proj-lin".into()),
            base_scenario_id: Some("sc-lin-v1".into()),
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
            created_at: "2026-12-26T11:10:00Z".into(),
            updated_at: "2026-12-26T11:10:00Z".into(),
        })
        .unwrap();
    let remap_rows: Vec<ObjectRemapRecord> = remaps
        .iter()
        .map(|r| ObjectRemapRecord {
            remap_id: r.remap_id.as_str().into(),
            session_id: "sess-lin-2".into(),
            revision: 1,
            old_uids_json: serde_json::to_string(&r.old_uids).unwrap(),
            new_uids_json: serde_json::to_string(&r.new_uids).unwrap(),
            old_engine_ids_json: serde_json::to_string(&r.old_engine_ids).unwrap(),
            new_engine_ids_json: serde_json::to_string(&r.new_engine_ids).unwrap(),
            remap_kind: serde_json::to_string(&r.kind)
                .unwrap()
                .trim_matches('"')
                .to_owned(),
            evidence_json: serde_json::to_string(&r.evidence).unwrap(),
            review_status: serde_json::to_string(&r.review_status)
                .unwrap()
                .trim_matches('"')
                .to_owned(),
            note: r.note.clone(),
        })
        .collect();
    store
        .replace_object_remaps("sess-lin-2", &remap_rows)
        .unwrap();

    let loaded_remaps = store.list_object_remaps("sess-lin-2").unwrap();
    assert_eq!(loaded_remaps.len(), 2);
    assert_eq!(loaded_remaps[0].remap_kind, "renamed");
    assert_eq!(loaded_remaps[1].remap_kind, "deleted");
}
