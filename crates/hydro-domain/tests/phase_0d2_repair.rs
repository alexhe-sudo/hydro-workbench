//! Phase 0D2 Domain Tests — Semi-Automatic Repair Actions, Non-Chaining Guards,
//! Object Remapping, Re-Import ID Reuse Rejection, and Hard-Constraint / Citation Impacts.

use hydro_domain::catalog::PipeCatalog;
use hydro_domain::hydrograph::{
    BaselineObjectSummary, BindingState, CrsDefinition, DependencyKind, EngineElementId,
    ExistingDependencyRef, ImportMappingConfig, LayerMappingRule, LayerRole, Point2D, Point3D,
    RawEntity, RawGeometry, RawLayer, RawValue, RemapKind, RepairAction, ReviewStatus,
    SourceEntityId, SourceLocator, SourceRef, build_and_analyze_topology, build_semantic_layer,
    compute_reimport_remaps, evaluate_dependency_impacts, preview_and_apply_repairs,
};
use hydro_domain::model::ModelKind;
use hydro_domain::units::LinkOffsets;
use std::collections::BTreeMap;

fn dxf_src(handle: &str) -> SourceRef {
    SourceRef {
        source_id: "src-1".into(),
        content_blake3: "blake3:src1".into(),
        parser_version: "dxf-v1".into(),
        locator: SourceLocator::Dxf {
            layer: "SEWER".into(),
            entity_type: "ENT".into(),
            handle: Some(handle.into()),
            block_path: Vec::new(),
            byte_offset: 0,
            byte_len: 16,
        },
    }
}

fn build_drainage_fixture() -> (
    hydro_domain::hydrograph::TopologyGraph,
    hydro_domain::hydrograph::SemanticLayer,
    ImportMappingConfig,
    CrsDefinition,
) {
    let raw = RawLayer {
        entities: vec![
            RawEntity {
                raw_id: SourceEntityId::new("m1"),
                source: dxf_src("1"),
                layer: Some("MANHOLE".into()),
                geometry: RawGeometry::Point {
                    position: Point3D {
                        x: 0.0,
                        y: 0.0,
                        z: Some(10.0),
                    },
                },
                attributes: BTreeMap::from([("id".into(), RawValue::Text("M1".into()))]),
            },
            // Interior manhole M2 along P12
            RawEntity {
                raw_id: SourceEntityId::new("m2"),
                source: dxf_src("2"),
                layer: Some("MANHOLE".into()),
                geometry: RawGeometry::Point {
                    position: Point3D {
                        x: 50.0,
                        y: 0.0,
                        z: Some(9.5),
                    },
                },
                attributes: BTreeMap::from([("id".into(), RawValue::Text("M2".into()))]),
            },
            // Near-duplicate manhole M2_DUP within 0.2 m of M2
            RawEntity {
                raw_id: SourceEntityId::new("m2_dup"),
                source: dxf_src("2b"),
                layer: Some("MANHOLE".into()),
                geometry: RawGeometry::Point {
                    position: Point3D {
                        x: 50.2,
                        y: 0.0,
                        z: Some(9.5),
                    },
                },
                attributes: BTreeMap::from([("id".into(), RawValue::Text("M2_DUP".into()))]),
            },
            // Outfall M3 at 100.3 (0.3 m near-miss from pipe end at 100.0)
            RawEntity {
                raw_id: SourceEntityId::new("m3"),
                source: dxf_src("3"),
                layer: Some("OUTFALL".into()),
                geometry: RawGeometry::Point {
                    position: Point3D {
                        x: 100.3,
                        y: 0.0,
                        z: Some(9.0),
                    },
                },
                attributes: BTreeMap::from([("id".into(), RawValue::Text("M3".into()))]),
            },
            // Pipe P12 from (0,0) to (100,0)
            RawEntity {
                raw_id: SourceEntityId::new("p12"),
                source: dxf_src("10"),
                layer: Some("CONDUIT".into()),
                geometry: RawGeometry::Line {
                    start: Point3D {
                        x: 0.0,
                        y: 0.0,
                        z: Some(10.0),
                    },
                    end: Point3D {
                        x: 100.0,
                        y: 0.0,
                        z: Some(9.0),
                    },
                },
                attributes: BTreeMap::from([
                    ("id".into(), RawValue::Text("P12".into())),
                    ("diameter".into(), RawValue::Text("内径300".into())),
                    ("in_offset".into(), RawValue::Number(0.1)),
                    ("out_offset".into(), RawValue::Number(0.2)),
                ]),
            },
        ],
    };

    let mapping = ImportMappingConfig {
        target_engine: ModelKind::Swmm,
        link_offsets_mode: Some(LinkOffsets::Depth),
        snap_tolerance_m: 0.5,
        layers: vec![
            LayerMappingRule {
                layer_name: "MANHOLE".into(),
                role: LayerRole::NodePoint,
                system_tag: Some("sewer".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "OUTFALL".into(),
                role: LayerRole::Outfall,
                system_tag: Some("sewer".into()),
                default_material: None,
            },
            LayerMappingRule {
                layer_name: "CONDUIT".into(),
                role: LayerRole::DrainageConduit,
                system_tag: Some("sewer".into()),
                default_material: None,
            },
        ],
        ..ImportMappingConfig::default()
    };
    let crs = CrsDefinition {
        vertical_datum: Some("1985国家高程基准".into()),
        ..CrsDefinition::default()
    };
    let sem = build_semantic_layer(&raw, &mapping, &crs, &PipeCatalog::default());
    let graph = build_and_analyze_topology(&sem, &mapping, &crs);
    (graph, sem, mapping, crs)
}

#[test]
fn snap_split_merge_and_reverse_maintain_lineage_and_reject_chained_or_illegal_ops() {
    let (graph, sem, mapping, crs) = build_drainage_fixture();
    let catalog = PipeCatalog::default();

    let p12 = graph
        .links
        .iter()
        .find(|l| l.engine_id.as_str() == "P12")
        .unwrap();
    let m2 = graph
        .nodes
        .iter()
        .find(|n| n.engine_id.as_str() == "M2")
        .unwrap();
    let m2_dup = graph
        .nodes
        .iter()
        .find(|n| n.engine_id.as_str() == "M2_DUP")
        .unwrap();
    let m3 = graph
        .nodes
        .iter()
        .find(|n| n.engine_id.as_str() == "M3")
        .unwrap();

    // 1. Snap P12 end to M3 + Merge M2_DUP into M2 + Split P12 at M2
    let actions = vec![
        RepairAction::SnapEndpoint {
            link_uid: p12.uid.clone(),
            is_start: false,
            target_node_uid: m3.uid.clone(),
            distance_m: 0.3,
        },
        RepairAction::MergeNodes {
            keep_uid: m2.uid.clone(),
            merge_uids: vec![m2_dup.uid.clone()],
        },
        RepairAction::SplitLink {
            link_uid: p12.uid.clone(),
            split_node_uid: m2.uid.clone(),
            new_first_id: EngineElementId::new("P12-A"),
            new_second_id: EngineElementId::new("P12-B"),
        },
    ];
    let (next_graph, next_sem, next_map, preview) =
        preview_and_apply_repairs(&graph, &sem, &mapping, &crs, &catalog, &actions).unwrap();

    // Original graph is immutable
    assert!(!graph.links[0].excluded);
    assert_eq!(graph.links.len(), 1);

    // Split created P12-A & P12-B and excluded original P12
    let active_links: Vec<_> = next_graph.links.iter().filter(|l| !l.excluded).collect();
    assert_eq!(active_links.len(), 2);
    assert!(active_links.iter().any(|l| l.engine_id.as_str() == "P12-A"));
    assert!(active_links.iter().any(|l| l.engine_id.as_str() == "P12-B"));
    assert_eq!(preview.remaps.len(), 2);
    let split_remap = preview
        .remaps
        .iter()
        .find(|r| r.kind == RemapKind::Split)
        .unwrap();
    assert_eq!(split_remap.review_status, ReviewStatus::PendingReview);
    assert_eq!(
        split_remap.old_engine_ids,
        vec![EngineElementId::new("P12")]
    );
    assert_eq!(
        split_remap.new_engine_ids,
        vec![EngineElementId::new("P12-A"), EngineElementId::new("P12-B")]
    );

    // 2. Chained merge/snap to already-absorbed node in one batch MUST fail
    let chained = vec![
        RepairAction::MergeNodes {
            keep_uid: m2.uid.clone(),
            merge_uids: vec![m2_dup.uid.clone()],
        },
        RepairAction::SnapEndpoint {
            link_uid: p12.uid.clone(),
            is_start: false,
            target_node_uid: m2_dup.uid.clone(),
            distance_m: 0.2,
        },
    ];
    assert!(preview_and_apply_repairs(&graph, &sem, &mapping, &crs, &catalog, &chained).is_err());

    // 3. Cross-tolerance merge M1 (0,0) and M3 (100.3,0) MUST fail
    let m1 = graph
        .nodes
        .iter()
        .find(|n| n.engine_id.as_str() == "M1")
        .unwrap();
    let far_merge = vec![RepairAction::MergeNodes {
        keep_uid: m1.uid.clone(),
        merge_uids: vec![m3.uid.clone()],
    }];
    assert!(preview_and_apply_repairs(&graph, &sem, &mapping, &crs, &catalog, &far_merge).is_err());

    // 4. ReverseLink swaps endpoints and offsets for gravity conduit
    let p12a = next_graph
        .links
        .iter()
        .find(|l| l.engine_id.as_str() == "P12-A")
        .unwrap();
    let orig_from = p12a.from_node_uid.clone();
    let orig_to = p12a.to_node_uid.clone();
    let orig_in = p12a.in_offset.clone();
    let orig_out = p12a.out_offset.clone();
    let (rev_graph, _, _, _) = preview_and_apply_repairs(
        &next_graph,
        &next_sem,
        &next_map,
        &crs,
        &catalog,
        &[RepairAction::ReverseLink {
            link_uid: p12a.uid.clone(),
        }],
    )
    .unwrap();
    let rev_a = rev_graph
        .links
        .iter()
        .find(|l| l.engine_id.as_str() == "P12-A")
        .unwrap();
    assert_eq!(rev_a.from_node_uid, orig_to);
    assert_eq!(rev_a.to_node_uid, orig_from);
    assert_eq!(rev_a.in_offset, orig_out);
    assert_eq!(rev_a.out_offset, orig_in);

    // 5. ReverseLink MUST refuse pressure main
    let mut pressure_graph = next_graph.clone();
    pressure_graph
        .links
        .iter_mut()
        .find(|l| l.engine_id.as_str() == "P12-A")
        .unwrap()
        .is_pressure_main = true;
    assert!(
        preview_and_apply_repairs(
            &pressure_graph,
            &next_sem,
            &next_map,
            &crs,
            &catalog,
            &[RepairAction::ReverseLink {
                link_uid: p12a.uid.clone(),
            }],
        )
        .is_err()
    );
}

#[test]
fn reimport_lineage_detects_split_delete_and_id_reuse_and_blocks_constraint_bypass() {
    let (graph, sem, mapping, crs) = build_drainage_fixture();
    let catalog = PipeCatalog::default();
    let p12 = graph
        .links
        .iter()
        .find(|l| l.engine_id.as_str() == "P12")
        .unwrap();
    let m2 = graph
        .nodes
        .iter()
        .find(|n| n.engine_id.as_str() == "M2")
        .unwrap();
    let m3 = graph
        .nodes
        .iter()
        .find(|n| n.engine_id.as_str() == "M3")
        .unwrap();

    // Baseline has P12 (original), P_DEL (will disappear), and P_REUSED (will be deleted and replaced far away with same ID)
    let baseline = vec![
        BaselineObjectSummary {
            uid: p12.uid.clone(),
            engine_id: EngineElementId::new("P12"),
            object_kind: "link".into(),
            centroid_xy: Some(Point2D { x: 50.0, y: 0.0 }),
            length_m: Some(100.0),
            diameter_mm: Some(300.0),
        },
        BaselineObjectSummary {
            uid: hydro_domain::hydrograph::ObjectUid::new("uid-link-old-del"),
            engine_id: EngineElementId::new("P_DEL"),
            object_kind: "link".into(),
            centroid_xy: Some(Point2D { x: 200.0, y: 200.0 }),
            length_m: Some(80.0),
            diameter_mm: Some(400.0),
        },
        BaselineObjectSummary {
            uid: hydro_domain::hydrograph::ObjectUid::new("uid-link-old-reused"),
            engine_id: EngineElementId::new("P_REUSED"),
            object_kind: "link".into(),
            centroid_xy: Some(Point2D { x: 0.0, y: 0.0 }),
            length_m: Some(100.0),
            diameter_mm: Some(300.0),
        },
    ];

    // Apply split on P12, and add a brand-new unrelated link named P_REUSED far away at (900, 900)
    let (mut next_graph, _, _, preview) = preview_and_apply_repairs(
        &graph,
        &sem,
        &mapping,
        &crs,
        &catalog,
        &[
            RepairAction::SnapEndpoint {
                link_uid: p12.uid.clone(),
                is_start: false,
                target_node_uid: m3.uid.clone(),
                distance_m: 0.3,
            },
            RepairAction::SplitLink {
                link_uid: p12.uid.clone(),
                split_node_uid: m2.uid.clone(),
                new_first_id: EngineElementId::new("P12-A"),
                new_second_id: EngineElementId::new("P12-B"),
            },
        ],
    )
    .unwrap();

    let mut fake_reused = next_graph.links.last().unwrap().clone();
    fake_reused.uid = hydro_domain::hydrograph::ObjectUid::new("uid-link-brand-new-999");
    fake_reused.engine_id = EngineElementId::new("P_REUSED");
    fake_reused.vertices_m = vec![
        Point2D { x: 900.0, y: 900.0 },
        Point2D { x: 980.0, y: 900.0 },
    ];
    fake_reused.adopted_length_m = Some(80.0);
    next_graph.links.push(fake_reused);

    let remaps = compute_reimport_remaps(&baseline, &next_graph, &preview.remaps, 2.0);
    assert!(remaps.iter().any(
        |r| r.kind == RemapKind::Split && r.old_engine_ids == vec![EngineElementId::new("P12")]
    ));
    assert!(
        remaps.iter().any(|r| r.kind == RemapKind::Deleted
            && r.old_engine_ids == vec![EngineElementId::new("P_DEL")])
    );
    assert!(remaps.iter().any(|r| r.kind == RemapKind::IdReused
        && r.old_engine_ids == vec![EngineElementId::new("P_REUSED")]));

    // Existing hard constraints and standard citations attached to those objects
    let deps = vec![
        ExistingDependencyRef {
            dependency_id: "c-split".into(),
            kind: DependencyKind::HardConstraint,
            title: "P12 禁止缩径".into(),
            target_engine_ids: vec!["P12".into()],
            target_uids: vec![p12.uid.clone()],
        },
        ExistingDependencyRef {
            dependency_id: "c-del".into(),
            kind: DependencyKind::HardConstraint,
            title: "P_DEL 保护管段".into(),
            target_engine_ids: vec!["P_DEL".into()],
            target_uids: Vec::new(),
        },
        ExistingDependencyRef {
            dependency_id: "c-reused".into(),
            kind: DependencyKind::HardConstraint,
            title: "旧 P_REUSED 最小管径".into(),
            target_engine_ids: vec!["P_REUSED".into()],
            target_uids: Vec::new(),
        },
        ExistingDependencyRef {
            dependency_id: "cite-reused".into(),
            kind: DependencyKind::StandardCitation,
            title: "GB 50014 条文引用".into(),
            target_engine_ids: vec!["P_REUSED".into()],
            target_uids: Vec::new(),
        },
    ];

    let impacts = evaluate_dependency_impacts(&deps, &remaps);
    let imp_split = impacts
        .iter()
        .find(|i| i.dependency_id == "c-split")
        .unwrap();
    assert_eq!(imp_split.binding_state, BindingState::PendingReview);
    assert!(imp_split.blocking_commit);

    let imp_del = impacts.iter().find(|i| i.dependency_id == "c-del").unwrap();
    assert_eq!(imp_del.binding_state, BindingState::TargetMissing);
    assert!(
        imp_del.blocking_commit,
        "deleting target must NEVER lift hard constraint"
    );

    let imp_reused = impacts
        .iter()
        .find(|i| i.dependency_id == "c-reused")
        .unwrap();
    assert_eq!(imp_reused.binding_state, BindingState::Invalidated);
    assert!(
        imp_reused.blocking_commit,
        "reused engine ID must NEVER silently inherit hard constraint"
    );

    let imp_cite = impacts
        .iter()
        .find(|i| i.dependency_id == "cite-reused")
        .unwrap();
    assert_eq!(imp_cite.binding_state, BindingState::Invalidated);
    assert!(!imp_cite.blocking_commit);

    // P0-F: semantic_fingerprint is deterministic, order-invariant, and sensitive to every identity dimension
    assert!(imp_split.semantic_fingerprint.starts_with("blake3:"));
    let fp_same_order_swapped = hydro_domain::hydrograph::compute_dependency_impact_fingerprint(
        "c-split",
        DependencyKind::HardConstraint,
        RemapKind::Split,
        std::slice::from_ref(&p12.uid),
        &[
            imp_split.affected_new_uids[1].clone(),
            imp_split.affected_new_uids[0].clone(),
        ],
        &["P12".into()],
        &["P12-B".into(), "P12-A".into()],
    );
    assert_eq!(
        imp_split.semantic_fingerprint, fp_same_order_swapped,
        "fingerprint must be invariant to slice ordering"
    );
    let fp_different_dep = hydro_domain::hydrograph::compute_dependency_impact_fingerprint(
        "c-other",
        DependencyKind::HardConstraint,
        RemapKind::Split,
        std::slice::from_ref(&p12.uid),
        &imp_split.affected_new_uids,
        &["P12".into()],
        &imp_split.affected_new_ids,
    );
    assert_ne!(imp_split.semantic_fingerprint, fp_different_dep);
    let fp_different_new_uid = hydro_domain::hydrograph::compute_dependency_impact_fingerprint(
        "c-split",
        DependencyKind::HardConstraint,
        RemapKind::Split,
        std::slice::from_ref(&p12.uid),
        &[
            imp_split.affected_new_uids[0].clone(),
            hydro_domain::hydrograph::ObjectUid::new("uid-link-different"),
        ],
        &["P12".into()],
        &imp_split.affected_new_ids,
    );
    assert_ne!(
        imp_split.semantic_fingerprint, fp_different_new_uid,
        "changing a new object UID must invalidate semantic_fingerprint even with identical string IDs"
    );
}
