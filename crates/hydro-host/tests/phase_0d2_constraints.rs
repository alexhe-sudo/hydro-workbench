//! Phase 0D2 integration tests for versioned hard-constraint invalidation,
//! split/merge/delete/ID-reuse blocking across preview/branch/optimize/commit
//! paths, legacy scenario preservation, and standard citation invalidation.

use hydro_domain::hydrograph::identity::{EngineElementId, ObjectUid, RemapId};
use hydro_domain::hydrograph::lineage::{
    BaselineObjectSummary, BindingState, DependencyDecision, DependencyKind, ExistingDependencyRef,
    ObjectRemap, RemapKind, ReviewStatus, compute_reimport_remaps, evaluate_dependency_impacts,
};
use hydro_domain::hydrograph::raw::Point2D;
use hydro_domain::hydrograph::semantic::{
    DiameterConvention, FieldValue, ParsedDiameter, SemanticLinkKind, SemanticNodeKind,
    SourcedField, ValueOrigin,
};
use hydro_domain::hydrograph::topology::{
    AdoptedLengthSource, FlowDirectionBasis, GraphLink, GraphNode, TopologyGraph,
};
use hydro_domain::inp::InpDocument;
use hydro_domain::model::{HydroModel, ModelKind, Shape};
use hydro_domain::patch::FieldDiff;
use hydro_host::constraints::{
    CitationRef, ConstraintBinding, ConstraintField, ConstraintViolationKind, ObjectType,
    ProjectConstraint, build_constraint_bindings_from_impacts, check_citation_validity,
    check_citation_validity_with_impacts, check_constraints, check_constraints_with_bindings,
    replay_revisions, resolve_constraint_binding,
};
use std::collections::HashSet;

fn parse_epanet(text: &str) -> HydroModel {
    let doc = InpDocument::parse(text).unwrap();
    HydroModel::from_document(&doc).unwrap()
}

fn base_epanet_model() -> HydroModel {
    parse_epanet(
        r#"[TITLE]
Base network
[JUNCTIONS]
J1 10 0.5
J2 10 0.5
J3 10 0.5
[RESERVOIRS]
R1 50
[PIPES]
P1 R1 J1 100 300 120 0 Open
P2 J1 J2 120 200 120 0 Open
P3 J2 J3 150 200 120 0 Open
[END]
"#,
    )
}

fn split_epanet_model() -> HydroModel {
    parse_epanet(
        r#"[TITLE]
Split network
[JUNCTIONS]
J1 10 0.5
J1M 10 0.0
J2 10 0.5
J3 10 0.5
[RESERVOIRS]
R1 50
[PIPES]
P1-A R1 J1M 50 300 120 0 Open
P1-B J1M J1 50 300 120 0 Open
P2 J1 J2 120 200 120 0 Open
P3 J2 J3 150 200 120 0 Open
[END]
"#,
    )
}

fn pipe_diff(id: &str, field: &str, old_raw: &str, new_raw: &str) -> FieldDiff {
    FieldDiff {
        element_id: Some(id.into()),
        line: 10,
        column: 4,
        field: field.into(),
        old_raw: old_raw.into(),
        new_raw: new_raw.into(),
    }
}

fn junction_diff(id: &str, field: &str, old_raw: &str, new_raw: &str) -> FieldDiff {
    FieldDiff {
        element_id: Some(id.into()),
        line: 5,
        column: 3,
        field: field.into(),
        old_raw: old_raw.into(),
        new_raw: new_raw.into(),
    }
}

fn hard_constraint_p1(model_version: &str) -> ProjectConstraint {
    ProjectConstraint {
        constraint_id: "hc-p1-diam".into(),
        project_id: "proj-1".into(),
        model_version: model_version.into(),
        scenario_ids: vec!["sc-root".into()],
        object_type: ObjectType::Pipe,
        object_ids: vec!["P1".into()],
        fields: vec![ConstraintField::Diameter],
        expires_at: 2_000_000_000,
    }
}

#[test]
fn legacy_project_constraint_json_remains_100_percent_backward_compatible() {
    let legacy_json = r#"{
        "constraint_id": "hc-legacy-1",
        "project_id": "proj-legacy",
        "model_version": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "scenario_ids": ["sc-root"],
        "object_type": "Pipe",
        "object_ids": ["P1"],
        "fields": ["Diameter"],
        "expires_at": 2000000000
    }"#;
    let parsed: ProjectConstraint = serde_json::from_str(legacy_json).unwrap();
    assert_eq!(parsed.constraint_id, "hc-legacy-1");
    assert_eq!(parsed.object_ids, vec!["P1"]);

    // Legacy check_constraints signature and behavior remain unchanged.
    let model = base_epanet_model();
    let diff = pipe_diff("P1", "Diameter", "300", "200");
    assert!(
        check_constraints(
            &[parsed],
            &"a".repeat(64),
            &["sc-root".into()],
            1_700_000_000,
            &[diff],
            &model,
        )
        .is_err()
    );
}

#[test]
fn split_pipe_blocks_all_new_scenario_paths_until_admin_confirms_while_old_scenario_stays_intact() {
    let v1_hash = "1".repeat(64);
    let v2_hash = "2".repeat(64);
    let c_p1 = hard_constraint_p1(&v1_hash);
    let old_model = base_epanet_model();
    let new_model = split_epanet_model();

    let split_remap = ObjectRemap {
        remap_id: RemapId::new("remap-split-p1"),
        old_uids: vec![ObjectUid::new("uid-link-p1-old")],
        new_uids: vec![
            ObjectUid::new("uid-link-p1-a"),
            ObjectUid::new("uid-link-p1-b"),
        ],
        old_engine_ids: vec![EngineElementId::new("P1")],
        new_engine_ids: vec![EngineElementId::new("P1-A"), EngineElementId::new("P1-B")],
        kind: RemapKind::Split,
        evidence: Vec::new(),
        review_status: ReviewStatus::PendingReview,
        note: "拆管：P1 -> P1-A + P1-B".into(),
    };

    let deps = vec![ExistingDependencyRef {
        dependency_id: c_p1.constraint_id.clone(),
        kind: DependencyKind::HardConstraint,
        title: "P1 禁止改管径".into(),
        target_engine_ids: vec!["P1".into()],
        target_uids: vec![ObjectUid::new("uid-link-p1-old")],
    }];
    let impacts = evaluate_dependency_impacts(&deps, std::slice::from_ref(&split_remap));
    assert_eq!(impacts.len(), 1);
    assert_eq!(impacts[0].binding_state, BindingState::PendingReview);
    assert!(impacts[0].blocking_commit);

    let bindings = build_constraint_bindings_from_impacts(
        "sc-reimport",
        &v2_hash,
        std::slice::from_ref(&c_p1),
        &impacts,
    );
    assert_eq!(bindings[0].binding_state, BindingState::PendingReview);

    let new_ancestry = vec!["sc-reimport".to_owned(), "sc-root".to_owned()];

    // All four paths (preview / branch / optimize / commit) call the unified check:
    // even empty diffs or unrelated pipe P2 diffs MUST be blocked while PendingReview!
    for (path_name, diffs) in [
        ("preview", vec![pipe_diff("P2", "Diameter", "200", "250")]),
        ("branch", vec![pipe_diff("P2", "Roughness", "120", "130")]),
        ("optimize", vec![pipe_diff("P3", "Diameter", "200", "250")]),
        ("commit", Vec::new()),
    ] {
        let err = check_constraints_with_bindings(
            std::slice::from_ref(&c_p1),
            &bindings,
            std::slice::from_ref(&split_remap),
            "sc-reimport",
            &v2_hash,
            &new_ancestry,
            1_700_000_000,
            &diffs,
            &new_model,
        )
        .unwrap_err();
        assert_eq!(
            err[0].kind,
            ConstraintViolationKind::UnresolvedPendingReview,
            "{path_name} path must block unresolved PendingReview hard constraint"
        );
        assert!(err[0].blocking);
    }

    // Old scenario continues using original constraint undisturbed!
    assert!(
        check_constraints_with_bindings(
            std::slice::from_ref(&c_p1),
            &bindings,
            &[],
            "sc-root",
            &v1_hash,
            &["sc-root".into()],
            1_700_000_000,
            &[pipe_diff("P2", "Diameter", "200", "250")],
            &old_model,
        )
        .is_ok()
    );
    let old_blocked = check_constraints_with_bindings(
        std::slice::from_ref(&c_p1),
        &bindings,
        &[],
        "sc-root",
        &v1_hash,
        &["sc-root".into()],
        1_700_000_000,
        &[pipe_diff("P1", "Diameter", "300", "250")],
        &old_model,
    )
    .unwrap_err();
    assert_eq!(old_blocked[0].kind, ConstraintViolationKind::FieldBlocked);

    // Admin explicitly confirms carrying forward constraint to P1-A and P1-B.
    let confirmed_binding = resolve_constraint_binding(
        &bindings[0],
        DependencyDecision::CarryForwardToNewTargets,
        vec![
            ObjectUid::new("uid-link-p1-a"),
            ObjectUid::new("uid-link-p1-b"),
        ],
        vec!["P1-A".into(), "P1-B".into()],
    )
    .unwrap();
    assert_eq!(confirmed_binding.binding_state, BindingState::Active);

    // Unrelated P2 edit now passes.
    assert!(
        check_constraints_with_bindings(
            std::slice::from_ref(&c_p1),
            std::slice::from_ref(&confirmed_binding),
            std::slice::from_ref(&split_remap),
            "sc-reimport",
            &v2_hash,
            &new_ancestry,
            1_700_000_000,
            &[pipe_diff("P2", "Diameter", "200", "250")],
            &new_model,
        )
        .is_ok()
    );

    // Editing diameter on EITHER P1-A or P1-B is still enforced by the hard constraint!
    for split_pipe in ["P1-A", "P1-B"] {
        let err = check_constraints_with_bindings(
            std::slice::from_ref(&c_p1),
            std::slice::from_ref(&confirmed_binding),
            std::slice::from_ref(&split_remap),
            "sc-reimport",
            &v2_hash,
            &new_ancestry,
            1_700_000_000,
            &[pipe_diff(split_pipe, "Diameter", "300", "250")],
            &new_model,
        )
        .unwrap_err();
        assert_eq!(err[0].kind, ConstraintViolationKind::FieldBlocked);
        assert_eq!(err[0].target_object.as_deref(), Some(split_pipe));
    }
}

#[test]
fn merged_nodes_block_until_superseded_by_explicit_replacement_constraint() {
    let v1_hash = "3".repeat(64);
    let v2_hash = "4".repeat(64);
    let model = base_epanet_model();

    let c_j1 = ProjectConstraint {
        constraint_id: "hc-j1-demand".into(),
        project_id: "proj-1".into(),
        model_version: v1_hash.clone(),
        scenario_ids: vec!["sc-root".into()],
        object_type: ObjectType::Junction,
        object_ids: vec!["J1".into()],
        fields: vec![ConstraintField::Demand],
        expires_at: 2_000_000_000,
    };

    let merge_remap = ObjectRemap {
        remap_id: RemapId::new("remap-merge-j1-j2"),
        old_uids: vec![ObjectUid::new("uid-j1"), ObjectUid::new("uid-j2")],
        new_uids: vec![ObjectUid::new("uid-j1")],
        old_engine_ids: vec![EngineElementId::new("J1"), EngineElementId::new("J2")],
        new_engine_ids: vec![EngineElementId::new("J1")],
        kind: RemapKind::Merged,
        evidence: Vec::new(),
        review_status: ReviewStatus::PendingReview,
        note: "合井 J1+J2 -> J1".into(),
    };

    let impacts = evaluate_dependency_impacts(
        &[ExistingDependencyRef {
            dependency_id: "hc-j1-demand".into(),
            kind: DependencyKind::HardConstraint,
            title: "J1 需水量冻结".into(),
            target_engine_ids: vec!["J1".into()],
            target_uids: vec![ObjectUid::new("uid-j1")],
        }],
        std::slice::from_ref(&merge_remap),
    );
    let bindings = build_constraint_bindings_from_impacts(
        "sc-merged",
        &v2_hash,
        std::slice::from_ref(&c_j1),
        &impacts,
    );
    let ancestry = vec!["sc-merged".into(), "sc-root".into()];

    // Blocked while PendingReview.
    let err = check_constraints_with_bindings(
        std::slice::from_ref(&c_j1),
        &bindings,
        std::slice::from_ref(&merge_remap),
        "sc-merged",
        &v2_hash,
        &ancestry,
        1_700_000_000,
        &[],
        &model,
    )
    .unwrap_err();
    assert_eq!(
        err[0].kind,
        ConstraintViolationKind::UnresolvedPendingReview
    );

    // Admin supersedes old constraint with a new constraint targeting the merged node in v2.
    let superseded_old = resolve_constraint_binding(
        &bindings[0],
        DependencyDecision::CreateSupersededConstraint,
        Vec::new(),
        Vec::new(),
    )
    .unwrap();
    assert_eq!(superseded_old.binding_state, BindingState::Superseded);

    let c_j1_v2 = ProjectConstraint {
        constraint_id: "hc-j1-demand-v2".into(),
        project_id: "proj-1".into(),
        model_version: v2_hash.clone(),
        scenario_ids: vec!["sc-merged".into()],
        object_type: ObjectType::Junction,
        object_ids: vec!["J1".into()],
        fields: vec![ConstraintField::Demand],
        expires_at: 2_000_000_000,
    };
    let active_new = ConstraintBinding {
        constraint_id: "hc-j1-demand-v2".into(),
        scenario_id: "sc-merged".into(),
        model_version: v2_hash.clone(),
        target_uids: vec![ObjectUid::new("uid-j1")],
        target_engine_ids: vec!["J1".into()],
        binding_state: BindingState::Active,
        source_remap_id: Some("remap-merge-j1-j2".into()),
    };

    // Unrelated edits pass, but editing merged J1 demand is blocked by the replacement constraint.
    assert!(
        check_constraints_with_bindings(
            &[c_j1.clone(), c_j1_v2.clone()],
            &[superseded_old.clone(), active_new.clone()],
            std::slice::from_ref(&merge_remap),
            "sc-merged",
            &v2_hash,
            &ancestry,
            1_700_000_000,
            &[pipe_diff("P2", "Diameter", "200", "250")],
            &model,
        )
        .is_ok()
    );
    let err2 = check_constraints_with_bindings(
        &[c_j1, c_j1_v2],
        &[superseded_old, active_new],
        std::slice::from_ref(&merge_remap),
        "sc-merged",
        &v2_hash,
        &ancestry,
        1_700_000_000,
        &[junction_diff("J1", "Demand", "0.5", "0.8")],
        &model,
    )
    .unwrap_err();
    assert_eq!(err2[0].constraint_id, "hc-j1-demand-v2");
    assert_eq!(err2[0].kind, ConstraintViolationKind::FieldBlocked);
}

#[test]
fn deleted_target_never_bypasses_hard_constraint_until_explicit_admin_revoke() {
    let v1_hash = "5".repeat(64);
    let v2_hash = "6".repeat(64);
    let c_p1 = hard_constraint_p1(&v1_hash);
    let model_without_p1 = parse_epanet(
        r#"[TITLE]
Deleted P1 network
[JUNCTIONS]
J1 10 0.5
J2 10 0.5
[RESERVOIRS]
R1 50
[PIPES]
P2 R1 J1 120 200 120 0 Open
P3 J1 J2 150 200 120 0 Open
[END]
"#,
    );

    let delete_remap = ObjectRemap {
        remap_id: RemapId::new("remap-del-p1"),
        old_uids: vec![ObjectUid::new("uid-p1")],
        new_uids: Vec::new(),
        old_engine_ids: vec![EngineElementId::new("P1")],
        new_engine_ids: Vec::new(),
        kind: RemapKind::Deleted,
        evidence: Vec::new(),
        review_status: ReviewStatus::PendingReview,
        note: "P1 在新底图中被删除".into(),
    };
    let impacts = evaluate_dependency_impacts(
        &[ExistingDependencyRef {
            dependency_id: c_p1.constraint_id.clone(),
            kind: DependencyKind::HardConstraint,
            title: "P1 禁止改管径".into(),
            target_engine_ids: vec!["P1".into()],
            target_uids: vec![ObjectUid::new("uid-p1")],
        }],
        std::slice::from_ref(&delete_remap),
    );
    assert_eq!(impacts[0].binding_state, BindingState::TargetMissing);
    assert!(impacts[0].blocking_commit);

    let bindings = build_constraint_bindings_from_impacts(
        "sc-del",
        &v2_hash,
        std::slice::from_ref(&c_p1),
        &impacts,
    );
    let ancestry = vec!["sc-del".into(), "sc-root".into()];

    // Must block with TargetMissingBlock — NEVER silently skip!
    let err = check_constraints_with_bindings(
        std::slice::from_ref(&c_p1),
        &bindings,
        std::slice::from_ref(&delete_remap),
        "sc-del",
        &v2_hash,
        &ancestry,
        1_700_000_000,
        &[],
        &model_without_p1,
    )
    .unwrap_err();
    assert_eq!(err[0].kind, ConstraintViolationKind::TargetMissingBlock);
    assert_eq!(err[0].binding_state, BindingState::TargetMissing);

    // Even marking `MarkTargetMissingAndRequireAdminRevoke` keeps blocking until admin executes a formal `revoke` revision!
    let still_missing = resolve_constraint_binding(
        &bindings[0],
        DependencyDecision::MarkTargetMissingAndRequireAdminRevoke,
        Vec::new(),
        Vec::new(),
    )
    .unwrap();
    assert!(
        check_constraints_with_bindings(
            std::slice::from_ref(&c_p1),
            &[still_missing],
            std::slice::from_ref(&delete_remap),
            "sc-del",
            &v2_hash,
            &ancestry,
            1_700_000_000,
            &[],
            &model_without_p1,
        )
        .is_err()
    );

    // Formal admin revoke via constraint revisions clears the active constraint list.
    struct Rev {
        rev: i64,
        action: &'static str,
        id: &'static str,
        payload: String,
    }
    let rows = vec![
        Rev {
            rev: 1,
            action: "confirm",
            id: "hc-p1-diam",
            payload: serde_json::to_string(&c_p1).unwrap(),
        },
        Rev {
            rev: 2,
            action: "revoke",
            id: "hc-p1-diam",
            payload: "{}".into(),
        },
    ];
    let (rev_num, active_after_revoke) =
        replay_revisions(&rows, |r| r.rev, |r| r.action, |r| r.id, |r| &r.payload).unwrap();
    assert_eq!(rev_num, 2);
    assert!(active_after_revoke.is_empty());

    assert!(
        check_constraints_with_bindings(
            &active_after_revoke,
            &bindings,
            std::slice::from_ref(&delete_remap),
            "sc-del",
            &v2_hash,
            &ancestry,
            1_700_000_000,
            &[],
            &model_without_p1,
        )
        .is_ok()
    );
}

#[test]
fn id_reuse_never_auto_inherits_and_never_silently_skips_constraint() {
    let v1_hash = "7".repeat(64);
    let v2_hash = "8".repeat(64);
    let c_p1 = hard_constraint_p1(&v1_hash);
    let model = base_epanet_model();

    // Baseline P1 was at (0..100, 0) with DN300.
    let baseline = vec![BaselineObjectSummary {
        uid: ObjectUid::new("uid-p1-old-location"),
        engine_id: EngineElementId::new("P1"),
        object_kind: "link".into(),
        centroid_xy: Some(Point2D { x: 50.0, y: 0.0 }),
        length_m: Some(100.0),
        diameter_mm: Some(300.0),
    }];

    // New graph has a completely different pipe at (5000, 5000) DN600 reusing engine ID "P1".
    let new_graph = TopologyGraph {
        target_engine: Some(ModelKind::Epanet),
        link_offsets_mode: None,
        nodes: vec![
            GraphNode {
                uid: ObjectUid::new("uid-n1-far"),
                engine_id: EngineElementId::new("J1"),
                kind: SemanticNodeKind::Junction,
                system_tag: Some("water".into()),
                engineering_xy: Some(Point2D {
                    x: 4950.0,
                    y: 5000.0,
                }),
                source_xy: None,
                invert_or_elevation_m: SourcedField::missing(),
                ground_elevation_m: SourcedField::missing(),
                max_depth_m: SourcedField::missing(),
                base_demand_lps: SourcedField::missing(),
                total_head_m: SourcedField::missing(),
                inflow_cms: SourcedField::missing(),
                source_entities: Vec::new(),
                sources: Vec::new(),
                revision: 1,
                confirmed: true,
                excluded: false,
            },
            GraphNode {
                uid: ObjectUid::new("uid-n2-far"),
                engine_id: EngineElementId::new("J2"),
                kind: SemanticNodeKind::Junction,
                system_tag: Some("water".into()),
                engineering_xy: Some(Point2D {
                    x: 5050.0,
                    y: 5000.0,
                }),
                source_xy: None,
                invert_or_elevation_m: SourcedField::missing(),
                ground_elevation_m: SourcedField::missing(),
                max_depth_m: SourcedField::missing(),
                base_demand_lps: SourcedField::missing(),
                total_head_m: SourcedField::missing(),
                inflow_cms: SourcedField::missing(),
                source_entities: Vec::new(),
                sources: Vec::new(),
                revision: 1,
                confirmed: true,
                excluded: false,
            },
        ],
        links: vec![GraphLink {
            uid: ObjectUid::new("uid-p1-brand-new-far"),
            engine_id: EngineElementId::new("P1"),
            kind: SemanticLinkKind::Pipe,
            system_tag: Some("water".into()),
            is_pressure_main: true,
            from_node_uid: Some(ObjectUid::new("uid-n1-far")),
            to_node_uid: Some(ObjectUid::new("uid-n2-far")),
            vertices_m: vec![
                Point2D {
                    x: 4950.0,
                    y: 5000.0,
                },
                Point2D {
                    x: 5050.0,
                    y: 5000.0,
                },
            ],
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
                        raw_text: "DN600".into(),
                        convention: DiameterConvention::NominalDn,
                        nominal_dn_mm: Some(600),
                        inner_diameter_mm: Some(600.0),
                        outer_diameter_mm: None,
                        wall_thickness_mm: None,
                        material_hint: None,
                        spec_series: None,
                        requires_confirmation: false,
                        note: String::new(),
                    },
                },
                sources: Vec::new(),
                origin: ValueOrigin::EngineerConfirmed,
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
            source_entities: Vec::new(),
            sources: Vec::new(),
            revision: 1,
            confirmed: true,
            excluded: false,
        }],
        adjacency: Vec::new(),
        components: Vec::new(),
        issues: Vec::new(),
        counts: Default::default(),
    };

    let remaps = compute_reimport_remaps(&baseline, &new_graph, &[], 1.0);
    assert_eq!(remaps.len(), 1);
    assert_eq!(remaps[0].kind, RemapKind::IdReused);

    let impacts = evaluate_dependency_impacts(
        &[ExistingDependencyRef {
            dependency_id: c_p1.constraint_id.clone(),
            kind: DependencyKind::HardConstraint,
            title: "P1 禁止改管径".into(),
            target_engine_ids: vec!["P1".into()],
            target_uids: vec![ObjectUid::new("uid-p1-old-location")],
        }],
        &remaps,
    );
    assert_eq!(impacts[0].binding_state, BindingState::Invalidated);
    assert!(impacts[0].blocking_commit);

    let bindings = build_constraint_bindings_from_impacts(
        "sc-reused",
        &v2_hash,
        std::slice::from_ref(&c_p1),
        &impacts,
    );
    let ancestry = vec!["sc-reused".into(), "sc-root".into()];

    // Case 1: With explicit bindings -> blocked as InvalidatedIdReuseBlock.
    let err_bound = check_constraints_with_bindings(
        std::slice::from_ref(&c_p1),
        &bindings,
        &remaps,
        "sc-reused",
        &v2_hash,
        &ancestry,
        1_700_000_000,
        &[],
        &model,
    )
    .unwrap_err();
    assert_eq!(
        err_bound[0].kind,
        ConstraintViolationKind::InvalidatedIdReuseBlock
    );

    // Case 2: Even if caller passes empty bindings (version mismatch v1 vs v2),
    // check_constraints_with_bindings MUST NOT skip the old constraint!
    let err_unbound = check_constraints_with_bindings(
        std::slice::from_ref(&c_p1),
        &[],
        &remaps,
        "sc-reused",
        &v2_hash,
        &ancestry,
        1_700_000_000,
        &[],
        &model,
    )
    .unwrap_err();
    assert_eq!(
        err_unbound[0].kind,
        ConstraintViolationKind::InvalidatedIdReuseBlock
    );
}

#[test]
fn invalidated_standard_citations_are_blocked_in_new_formal_reports_while_historical_citations_remain_valid()
 {
    let citation = CitationRef {
        citation_id: "cit-gb50013-p1".into(),
        standard: "GB 50013-2018".into(),
        clause: "7.1.2".into(),
        scenario_id: Some("sc-reimport".into()),
        target_uids: vec![ObjectUid::new("uid-p1-old")],
        target_engine_ids: vec!["P1".into()],
    };

    // 1. Direct invalidation set check.
    let mut invalidated = HashSet::new();
    invalidated.insert("cit-gb50013-p1".to_owned());
    let blocked = check_citation_validity(&citation, &invalidated);
    assert!(!blocked.allowed_in_formal_report);
    assert_eq!(blocked.binding_state, BindingState::Invalidated);

    // Historical report (no invalidation in historical snapshot) stays valid.
    let historical = check_citation_validity(&citation, &HashSet::new());
    assert!(historical.allowed_in_formal_report);
    assert_eq!(historical.binding_state, BindingState::Active);

    // 2. Impact-driven check: IdReused / Deleted invalidates citation permanently for the new scenario.
    let reused_remap = ObjectRemap {
        remap_id: RemapId::new("rm-reuse-cit"),
        old_uids: vec![ObjectUid::new("uid-p1-old")],
        new_uids: vec![ObjectUid::new("uid-p1-far")],
        old_engine_ids: vec![EngineElementId::new("P1")],
        new_engine_ids: vec![EngineElementId::new("P1")],
        kind: RemapKind::IdReused,
        evidence: Vec::new(),
        review_status: ReviewStatus::PendingReview,
        note: "同名 ID 重用".into(),
    };
    let impacts = evaluate_dependency_impacts(
        &[ExistingDependencyRef {
            dependency_id: "cit-gb50013-p1".into(),
            kind: DependencyKind::StandardCitation,
            title: "GB 50013-2018 第 7.1.2 条".into(),
            target_engine_ids: vec!["P1".into()],
            target_uids: vec![ObjectUid::new("uid-p1-old")],
        }],
        &[reused_remap],
    );
    assert_eq!(impacts[0].binding_state, BindingState::Invalidated);
    let report = check_citation_validity_with_impacts(&citation, &impacts);
    assert!(!report.allowed_in_formal_report);
    assert_eq!(report.binding_state, BindingState::Invalidated);

    // 3. Split puts citation in PendingReview -> blocked until explicitly confirmed.
    let split_remap = ObjectRemap {
        remap_id: RemapId::new("rm-split-cit"),
        old_uids: vec![ObjectUid::new("uid-p1-old")],
        new_uids: vec![ObjectUid::new("uid-p1-a"), ObjectUid::new("uid-p1-b")],
        old_engine_ids: vec![EngineElementId::new("P1")],
        new_engine_ids: vec![EngineElementId::new("P1-A"), EngineElementId::new("P1-B")],
        kind: RemapKind::Split,
        evidence: Vec::new(),
        review_status: ReviewStatus::PendingReview,
        note: "拆管".into(),
    };
    let mut split_impacts = evaluate_dependency_impacts(
        &[ExistingDependencyRef {
            dependency_id: "cit-gb50013-p1".into(),
            kind: DependencyKind::StandardCitation,
            title: "GB 50013-2018 第 7.1.2 条".into(),
            target_engine_ids: vec!["P1".into()],
            target_uids: vec![ObjectUid::new("uid-p1-old")],
        }],
        &[split_remap],
    );
    assert!(
        !check_citation_validity_with_impacts(&citation, &split_impacts).allowed_in_formal_report
    );

    split_impacts[0].reviewer_decision = Some(DependencyDecision::CarryForwardToNewTargets);
    assert!(
        check_citation_validity_with_impacts(&citation, &split_impacts).allowed_in_formal_report
    );

    split_impacts[0].reviewer_decision = Some(DependencyDecision::MarkCitationNeedsRecheck);
    assert!(
        !check_citation_validity_with_impacts(&citation, &split_impacts).allowed_in_formal_report
    );
}
