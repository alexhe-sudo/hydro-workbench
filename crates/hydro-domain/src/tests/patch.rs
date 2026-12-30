use super::{EP, SW, close, doc};
use crate::{
    catalog::*, inp::InpDocument, model::*, patch::*, units::*, validation::ValidationSeverity,
};
use Attribute::*;
use ElementSelector::*;
use PatchOperation::*;
use ValueChange::*;

fn plan(operations: Vec<PatchOperation>) -> PatchPlan {
    PatchPlan { operations }
}
fn ids(names: &[&str]) -> ElementSelector {
    ByIds(names.iter().map(|s| s.to_string()).collect())
}
fn attr(selector: ElementSelector, attribute: Attribute, value: ValueChange) -> PatchOperation {
    SetAttribute {
        selector,
        attribute,
        value,
    }
}
fn upgrade(
    selector: ElementSelector,
    series: &str,
    step: i32,
    inner: bool,
    roughness: bool,
) -> PatchOperation {
    UpgradeDiameter {
        selector,
        series: series.into(),
        step,
        use_inner_diameter: inner,
        update_roughness: roughness,
    }
}
fn toggle(selector: ElementSelector, state: ElementState) -> PatchOperation {
    ToggleElement { selector, state }
}
fn option(key: &str, value: &str) -> PatchOperation {
    SetGlobalOption {
        key: key.into(),
        value: value.into(),
    }
}
fn run(raw: &str, operations: Vec<PatchOperation>) -> InpDocument {
    apply_patch(&doc(raw), &plan(operations), &PipeCatalog::default()).unwrap()
}
fn rejected(raw: &str, operations: Vec<PatchOperation>) -> String {
    let d = doc(raw);
    let c = PipeCatalog::default();
    let p = plan(operations);
    let err = preview_patch(&d, &p, &c).unwrap_err();
    assert_eq!(apply_patch(&d, &p, &c).unwrap_err(), err);
    assert_eq!(d.as_str(), raw);
    err
}

#[test]
fn single_pipe_byte_isolation_and_exact_diff() {
    let d = doc(EP);
    let c = PipeCatalog::default();
    let p = plan(vec![upgrade(ids(&["p2"]), K9, 1, false, false)]);
    let preview = preview_patch(&d, &p, &c).unwrap();
    assert_eq!(preview.base_document_hash, d.hash());
    assert_eq!(preview.resolved_element_ids, ["P2"]);
    assert_eq!(
        preview.diffs,
        vec![FieldDiff {
            element_id: Some("P2".into()),
            line: 12,
            column: 4,
            field: "Diameter".into(),
            old_raw: "\"100.00\"".into(),
            new_raw: "\"150\"".into()
        }]
    );
    let expected = EP.replacen("\"100.00\"", "\"150\"", 1);
    let applied = apply_preview(&d, &p, &c, &preview).unwrap();
    assert_eq!(applied.as_str().as_bytes(), expected.as_bytes());
    assert_eq!(applied, apply_patch(&d, &p, &c).unwrap());
    assert_eq!(d.as_str(), EP);
}

#[test]
fn selectors_resolve_once_in_source_order_without_duplicates() {
    let d = doc(EP);
    let c = PipeCatalog::default();
    for (s, expected) in [
        (ids(&["P1", "p2", "P2"]), vec!["P2", "P1"]),
        (ByPrefix("p".into()), vec!["P2", "P1"]),
        (ByTag("main".into()), vec!["P2", "P1"]),
        (
            ByDiameterRangeMm {
                min: 100.,
                max: 100.,
            },
            vec!["P2", "X3"],
        ),
        (AllPipesOrConduits, vec!["P2", "P1", "X3"]),
    ] {
        let p = plan(vec![attr(s, Length, Multiplier(2.))]);
        let preview = preview_patch(&d, &p, &c).unwrap();
        assert_eq!(preview.resolved_element_ids, expected);
        assert_eq!(preview.diffs.len(), expected.len());
        assert_eq!(preview, preview_patch(&d, &p, &c).unwrap());
    }
}

#[test]
fn independent_operations_read_original_snapshot_and_union_is_in_document_order() {
    let p = plan(vec![
        attr(ids(&["X3"]), Diameter, Absolute(300.)),
        attr(
            ByDiameterRangeMm {
                min: 100.,
                max: 100.,
            },
            Length,
            Multiplier(2.),
        ),
        attr(ByTag("MAIN".into()), Demand, Multiplier(2.)),
    ]);
    let c = PipeCatalog::default();
    let d = doc(EP);
    let preview = preview_patch(&d, &p, &c).unwrap();
    assert_eq!(preview.resolved_element_ids, ["J1", "P2", "X3"]);
    let result = apply_preview(&d, &p, &c, &preview).unwrap();
    assert_eq!(
        result.as_str(),
        EP.replace("2.50 pat", "5 pat")
            .replace("50\t\"", "100\t\"")
            .replace("125 100 115", "250 300 115")
    );
}

#[test]
fn tag_and_id_namespaces_do_not_cross_node_and_link() {
    let raw = "[OPTIONS]\nUNITS LPS\n[JUNCTIONS]\nA 1 5\n[PIPES]\nA A B 30 150 110\n[TAGS]\nNODE A North\nLINK A South";
    rejected(raw, vec![attr(ByTag("North".into()), Length, Absolute(1.))]);
    rejected(raw, vec![attr(ByTag("South".into()), Demand, Absolute(1.))]);
    let d = run(
        raw,
        vec![
            attr(ids(&["A"]), Demand, Absolute(-3.)),
            attr(ids(&["A"]), Length, Absolute(45.)),
        ],
    );
    assert_eq!(
        d.as_str(),
        raw.replace("1 5", "1 -3").replace("30 150", "45 150")
    );
}

#[test]
fn missing_invalid_and_ambiguous_targets_are_rejected() {
    for selector in [
        ids(&[]),
        ids(&["P2", "typo"]),
        ByTag("absent".into()),
        ByPrefix("".into()),
        ByDiameterRangeMm {
            min: 110.,
            max: 100.,
        },
        ByDiameterRangeMm {
            min: 0.,
            max: f64::NAN,
        },
    ] {
        rejected(EP, vec![attr(selector, Length, Absolute(2.))]);
    }
    rejected(EP, vec![]);
    rejected(
        &EP.replace("X3 J1", "p1 J1"),
        vec![attr(AllPipesOrConduits, Length, Absolute(1.))],
    );
    rejected(
        &SW.replace("c1 RECT", "c2 RECT"),
        vec![upgrade(ids(&["C2"]), RC_II, 1, false, false)],
    );
    rejected(
        &SW.replace("C2 CIRCULAR", "C9 CIRCULAR"),
        vec![upgrade(ids(&["C2"]), RC_II, 1, false, false)],
    );
}

#[test]
fn preview_refuses_byte_plan_set_diff_and_diagnostic_drift() {
    let d = doc(EP);
    let c = PipeCatalog::default();
    let p = plan(vec![attr(ByPrefix("P".into()), Roughness, Absolute(30.))]);
    let preview = preview_patch(&d, &p, &c).unwrap();
    assert_eq!(preview.diagnostics.len(), 2);
    assert!(
        preview
            .diagnostics
            .iter()
            .all(|i| i.severity == ValidationSeverity::EngineeringWarning)
    );
    for raw in [
        EP.replace("备注", "备注 "),
        EP.replace("\r\n", "\n"),
        EP.replace("P1 ", "Y1 "),
        EP.trim_start_matches('\u{feff}').into(),
    ] {
        assert!(
            apply_preview(&doc(&raw), &p, &c, &preview)
                .unwrap_err()
                .contains("document drift")
        );
    }
    let p2 = plan(vec![attr(ids(&["P1", "P2"]), Roughness, Absolute(30.))]);
    assert!(
        apply_preview(&d, &p2, &c, &preview)
            .unwrap_err()
            .contains("plan drift")
    );
    for i in 0..8 {
        let mut bad = preview.clone();
        match i {
            0 => bad.resolved_element_ids.reverse(),
            1 => bad.resolved_elements_hash.clear(),
            2 => bad.diffs[0].new_raw = "0\n[END]".into(),
            3 => bad.diffs[0].old_raw.clear(),
            4 => bad.diffs[0].column = usize::MAX,
            5 => bad.diagnostics.clear(),
            6 => bad.patch_hash.clear(),
            _ => bad.base_document_hash.clear(),
        }
        assert!(apply_preview(&d, &p, &c, &bad).is_err());
    }
}

#[test]
fn multiple_writers_conflict_even_with_same_value_or_aliases() {
    let rough = attr(ids(&["P2"]), Roughness, Absolute(110.));
    for ops in [
        vec![rough.clone(), rough.clone()],
        vec![upgrade(AllPipesOrConduits, K9, 1, false, true), rough],
        vec![
            upgrade(ids(&["P2"]), K9, 1, false, false),
            attr(ByPrefix("P".into()), Diameter, Absolute(180.)),
        ],
        vec![option("TRIALS", "10"), option("trials", "20")],
        vec![
            option("pressure EXPONENT", "0.6"),
            option("PRESSURE  EXPONENT", "0.4"),
        ],
        vec![
            toggle(ids(&["X3"]), ElementState::Open),
            toggle(ids(&["x3"]), ElementState::Closed),
        ],
    ] {
        assert!(rejected(EP, ops).contains("conflicting"));
    }
    rejected(
        SW,
        vec![
            attr(AllPipesOrConduits, Roughness, Absolute(0.012)),
            attr(ids(&["C1"]), ManningN, Absolute(0.01)),
        ],
    );
}

#[test]
fn diameter_upgrade_downgrade_and_catalog_boundaries() {
    let d = run(EP, vec![upgrade(ids(&["P2"]), K9, 1, true, true)]);
    assert_eq!(d.as_str(), EP.replace("\"100.00\"   110", "\"158\"   130"));
    let down = run(
        d.as_str(),
        vec![upgrade(ids(&["P2"]), K9, -1, false, false)],
    );
    assert_eq!(
        down.as_str(),
        EP.replace("\"100.00\"   110", "\"100\"   130")
    );
    for step in [i32::MIN, -2, 30, i32::MAX] {
        rejected(EP, vec![upgrade(ids(&["P2"]), K9, step, false, false)]);
    }
    rejected(EP, vec![upgrade(ids(&["P2"]), "none", 1, false, false)]);
}

#[test]
fn english_units_convert_inches_and_feet_both_ways() {
    let d = run(
        "[PIPES]\nP A B 75 4 120",
        vec![upgrade(AllPipesOrConduits, K9, 1, true, false)],
    );
    let ep = EpanetModel::from_document(&d).unwrap();
    close(ep.pipes[0].diameter.si.0, 158.);
    close(
        d.line(2).unwrap().required(4).unwrap().parse().unwrap(),
        158. / 25.4,
    );
    let sw = "[CONDUITS]\nC A B 40 .013\n[XSECTIONS]\nC CIRCULAR 1 0 0 0 1";
    let d = run(
        sw,
        vec![upgrade(
            ByDiameterRangeMm {
                min: 304.8,
                max: 304.8,
            },
            RC_II,
            1,
            false,
            false,
        )],
    );
    let m = SwmmModel::from_document(&d).unwrap();
    close(m.xsections[0].diameter().unwrap().0, 400.);
    close(
        d.line(4).unwrap().required(2).unwrap().parse().unwrap(),
        0.4 / FOOT_M,
    );
}

#[test]
fn only_circular_geom1_can_change_never_rectangular_height() {
    let s = ByDiameterRangeMm {
        min: 300.,
        max: 300.,
    };
    let d = run(SW, vec![upgrade(s, HDPE, 1, true, false)]);
    assert_eq!(
        d.as_str().as_bytes(),
        SW.replacen("0.300", "0.392", 1).as_bytes()
    );
    let d = run(
        SW,
        vec![upgrade(ByTag("Trunk".into()), RC_II, 1, false, true)],
    );
    assert_eq!(
        d.as_str(),
        SW.replacen("0.300", "0.4", 1).replace(".012", "0.013")
    );
    for shape in [
        "RECT_CLOSED",
        "RECT_OPEN",
        "TRAPEZOIDAL",
        "FILLED_CIRCULAR",
        "CUSTOM",
        "IRREGULAR",
        "FORCE_MAIN",
    ] {
        let raw = SW.replace("RECT_CLOSED", shape);
        for op in [
            upgrade(ids(&["C1"]), RC_II, 1, false, false),
            upgrade(AllPipesOrConduits, RC_II, 1, false, false),
            attr(ids(&["C1"]), Diameter, Absolute(1.)),
        ] {
            assert!(rejected(&raw, vec![op]).contains("CIRCULAR"));
        }
    }
}

#[test]
fn roughness_sync_is_formula_checked_and_optional() {
    for formula in ["D-W", "C-M"] {
        let raw = EP.replace("H-W", formula);
        assert!(
            rejected(&raw, vec![upgrade(ids(&["P2"]), K9, 1, false, true)]).contains("HEADLOSS")
        );
        let d = run(&raw, vec![upgrade(ids(&["P2"]), K9, 1, false, false)]);
        assert_eq!(d.as_str(), raw.replace("\"100.00\"", "\"150\""));
    }
    assert!(rejected(SW, vec![upgrade(ids(&["C2"]), K9, 1, false, true)]).contains("Manning"));
    rejected(
        &EP.replace("\"100.00\"", "\"300\""),
        vec![upgrade(ids(&["P2"]), RC_II, 1, false, true)],
    );
    rejected(
        EP,
        vec![
            upgrade(ids(&["P2"]), K9, 1, false, true),
            option("HEADLOSS", "D-W"),
        ],
    );
    rejected(
        SW,
        vec![
            option("FLOW_UNITS", "CFS"),
            attr(ids(&["C2"]), Length, Absolute(5.)),
        ],
    );
}

#[test]
fn attribute_edits_use_model_units_and_preserve_optional_column_layout() {
    let d = run(
        EP,
        vec![
            attr(ids(&["P1"]), MinorLoss, Multiplier(2.)),
            attr(ids(&["X3"]), MinorLoss, Absolute(0.25)),
            attr(ids(&["J2"]), Demand, Absolute(1.5)),
        ],
    );
    assert_eq!(
        d.as_str(),
        EP.replace("0.2 CLOSED", "0.4 CLOSED")
            .replace("100 115\n", "100 115 0.25\n")
            .replace("J2 6 ;", "J2 6 1.5 ;")
    );
    let d = run(
        SW,
        vec![
            attr(ids(&["C1"]), ManningN, Absolute(0.02)),
            attr(AllPipesOrConduits, Length, Multiplier(0.5)),
            attr(ids(&["C2"]), Diameter, Absolute(0.45)),
        ],
    );
    assert_eq!(
        d.as_str(),
        SW.replace("100 .012", "50 .012")
            .replace("50 0.014", "25 0.02")
            .replacen("0.300", "0.45", 1)
    );
    let d = run(
        "[OPTIONS]\nUNITS GPM\nHEADLOSS D-W\n[PIPES]\nP A B 12 4 0.5",
        vec![attr(AllPipesOrConduits, Roughness, Multiplier(2.))],
    );
    assert_eq!(
        EpanetModel::from_document(&d).unwrap().pipes[0]
            .roughness
            .si,
        RoughnessValue::DarcyWeisbachMm(0.3048)
    );
}

#[test]
fn nonfinite_overflow_nonpositive_and_unsupported_writes_are_atomic_errors() {
    for (attribute, value) in [
        (Length, Absolute(0.)),
        (Length, Multiplier(f64::MAX)),
        (Diameter, Multiplier(-1.)),
        (Roughness, Absolute(f64::INFINITY)),
        (Roughness, Absolute(0.)),
        (MinorLoss, Absolute(-0.1)),
        (Length, Absolute(f64::NAN)),
        (ManningN, Absolute(0.012)),
    ] {
        rejected(
            EP,
            vec![option("TRIALS", "40"), attr(ids(&["P2"]), attribute, value)],
        );
    }
    rejected(
        EP,
        vec![attr(ids(&["J1"]), Demand, Multiplier(f64::NEG_INFINITY))],
    );
    rejected(SW, vec![attr(ids(&["C2"]), Diameter, Absolute(0.))]);
    rejected(SW, vec![attr(ids(&["C2"]), ManningN, Multiplier(-1.))]);
    rejected(SW, vec![attr(ids(&["J1"]), Demand, Absolute(1.))]);
    rejected(
        "[PIPES]\nP A B 30 4 120",
        vec![attr(AllPipesOrConduits, Diameter, Absolute(f64::MAX))],
    );
}

#[test]
fn toggle_pipes_existing_overrides_pumps_and_valves() {
    let raw = concat!(
        "[OPTIONS]\nUNITS LPS\n[PIPES]\nP A B 10 100 120 0 OPEN\n",
        "Q A B 10 100 120 0 ; q\nR A B 10 100 120 0 OPEN\n",
        "[PUMPS]\nU A B HEAD H\n[VALVES]\nV A B 100 PRV 20 0\n",
        "[STATUS]\nU  0.8 ; speed\nr  Open ; override\n[END]"
    );
    let d = run(
        raw,
        vec![toggle(
            ids(&["U", "V", "P", "Q", "R"]),
            ElementState::Closed,
        )],
    );
    let expected = raw
        .replacen("0 OPEN", "0 CLOSED", 1)
        .replace("0 ; q", "0 CLOSED ; q")
        .replace("0.8 ; speed", "CLOSED ; speed")
        .replace("Open ; override", "CLOSED ; override")
        .replace("[END]", "V CLOSED\n[END]");
    assert_eq!(d.as_str(), expected);
    assert_eq!(EpanetModel::from_document(&d).unwrap().status.len(), 3);
}

#[test]
fn compact_status_and_missing_loss_can_both_be_edited_in_either_order() {
    let raw = "[PIPES]\nP A B 100 4 120\tCLOSED ; compact";
    for reverse in [true, false] {
        let mut ops = vec![
            attr(ids(&["P"]), MinorLoss, Absolute(0.3)),
            toggle(ids(&["P"]), ElementState::Open),
        ];
        if reverse {
            ops.reverse();
        }
        assert_eq!(
            run(raw, ops).as_str(),
            raw.replace("\tCLOSED", " 0.3\tOPEN")
        );
    }
}

#[test]
fn new_sections_and_rows_are_grouped_at_shared_anchor_without_extra_newline() {
    let raw = "[PIPES]\r\nP A B 20 4 110\r\n[PUMPS]\r\nU A B POWER 2";
    let d = run(
        raw,
        vec![
            toggle(ids(&["U", "P"]), ElementState::Closed),
            option("TRIALS", "40"),
            option("ACCURACY", "0.001"),
        ],
    );
    assert_eq!(
        d.as_str(),
        format!(
            "{raw}\r\n[OPTIONS]\r\nTRIALS 40\r\nACCURACY 0.001\r\n[STATUS]\r\nP CLOSED\r\nU CLOSED"
        )
    );
    let raw = "[PIPES]\nP A B 20 4 110\n[STATUS]\n[END]\n";
    let d = run(
        raw,
        vec![
            option("TRIALS", "50"),
            toggle(ids(&["P"]), ElementState::Closed),
        ],
    );
    assert_eq!(
        d.as_str(),
        raw.replace("[END]", "P CLOSED\n[OPTIONS]\nTRIALS 50\n[END]")
    );
    let raw = "[PIPES]\nP A B 20 4 110";
    let d = run(
        raw,
        vec![
            option("TRIALS", "50"),
            attr(ids(&["P"]), MinorLoss, Absolute(1.)),
        ],
    );
    assert_eq!(d.as_str(), format!("{raw} 1\n[OPTIONS]\nTRIALS 50"));
}

#[test]
fn toggle_refuses_check_valves_ranges_nodes_and_swmm() {
    for raw in [
        "[PIPES]\nP A B 30 4 110 CV",
        "[PIPES]\nP A B 30 4 110 0 CV",
        "[PIPES]\nP A B 30 4 110\n[STATUS]\nP Q CLOSED",
        "[PIPES]\nP A B 30 4 110\n[STATUS]\nP OPEN\np CLOSED",
    ] {
        rejected(raw, vec![toggle(ids(&["P"]), ElementState::Closed)]);
    }
    assert!(rejected(SW, vec![toggle(ids(&["C2"]), ElementState::Closed)]).contains("EPANET"));
    assert!(rejected(EP, vec![toggle(ids(&["J1"]), ElementState::Open)]).contains("unsupported"));
}

#[test]
fn patch_option_matches_document_upsert_including_pressure_compound_key() {
    let mut d = doc(EP);
    d.set_option("PRESSURE", "KPA").unwrap();
    d.set_option("pressure exponent", "0.65").unwrap();
    let patched = run(
        EP,
        vec![
            option("PRESSURE", "KPA"),
            option("pressure exponent", "0.65"),
        ],
    );
    assert_eq!(patched, d);
    assert_eq!(
        patched.as_str(),
        EP.replace("0.5 ; p", "0.65 ; p")
            .replace("[JUNCTIONS]", "PRESSURE KPA\r\n[JUNCTIONS]")
    );
    assert_eq!(
        run(patched.as_str(), vec![option("PRESSURE", "METERS")]).as_str(),
        d.as_str().replace("KPA", "METERS")
    );
    for (k, v) in [
        ("PRESSURE", "KPA;bad"),
        ("DEMAND MODEL", "PDA\n[END]"),
        ("UNITS", "bad"),
        ("HEADLOSS", "unknown"),
        ("TRIALS", "NaN"),
        ("A\nB", "1"),
        ("SPECIFIC GRAVITY", "0"),
    ] {
        rejected(EP, vec![option(k, v)]);
    }
}

#[test]
fn schema_documents_and_all_variants_round_trip() {
    let schemas = crate::domain_schemas();
    assert_eq!(schemas["PatchPlan"], crate::patch_plan_schema());
    for (name, schema) in schemas {
        let tree = serde_json::to_value(&schema).unwrap();
        assert_eq!(tree["title"], name);
        assert_eq!(
            tree["$schema"],
            "https://json-schema.org/draft/2020-12/schema"
        );
        fn references(value: &serde_json::Value, root: &serde_json::Value) {
            match value {
                serde_json::Value::Object(map) => {
                    if let Some(reference) = map.get("$ref") {
                        let ptr = reference.as_str().unwrap().strip_prefix('#').unwrap();
                        assert!(root.pointer(ptr).is_some(), "{reference}");
                    }
                    for child in map.values() {
                        references(child, root);
                    }
                }
                serde_json::Value::Array(items) => {
                    for item in items {
                        references(item, root);
                    }
                }
                _ => (),
            }
        }
        references(&tree, &tree);
    }
    let c = PipeCatalog::default();
    let d = doc(EP);
    let p = plan(vec![
        upgrade(ids(&["P2"]), K9, 1, true, false),
        attr(ByTag("Main".into()), Length, Multiplier(2.)),
        attr(
            ByDiameterRangeMm {
                min: 140.,
                max: 155.,
            },
            Roughness,
            Absolute(125.),
        ),
        attr(AllPipesOrConduits, MinorLoss, Absolute(0.)),
        toggle(ByPrefix("P".into()), ElementState::Closed),
        option("TRIALS", "50"),
    ]);
    let preview = preview_patch(&d, &p, &c).unwrap();
    let json = serde_json::to_string(&p).unwrap();
    let roundtrip: PatchPlan = serde_json::from_str(&json).unwrap();
    assert_eq!(p, roundtrip);
    let restored: PatchPreview =
        serde_json::from_slice(&serde_json::to_vec(&preview).unwrap()).unwrap();
    assert_eq!(preview, restored);
    assert_eq!(
        apply_preview(&d, &roundtrip, &c, &restored),
        apply_patch(&d, &p, &c)
    );
    let mut tokenized = restored.clone();
    tokenized.preview_token = Some("host-preview-token".into());
    assert_eq!(tokenized.patch_hash, preview.patch_hash);
    assert_eq!(
        apply_preview(&d, &roundtrip, &c, &tokenized),
        apply_patch(&d, &p, &c)
    );
    assert!(serde_json::from_str::<PatchPlan>(r#"{"operations":[],"extra":true}"#).is_err());
    assert!(serde_json::from_str::<PatchPlan>(r#"{"operations":[{"RawEdit":"P1"}]}"#).is_err());
}

#[test]
fn demand_categories_override_junction_base_and_keep_pattern_and_comments() {
    let one = "[JUNCTIONS]\nJ 50 99\n[DEMANDS]\nMULTIPLY 1.2\nj 2 Day ; a";
    let d = run(one, vec![attr(ids(&["J"]), Demand, Absolute(5.))]);
    assert_eq!(d.as_str(), one.replace("2 Day", "5 Day"));
    let two = format!("{one}\nJ 1 Night ; b");
    let d = run(&two, vec![attr(ids(&["J"]), Demand, Multiplier(2.))]);
    assert_eq!(
        d.as_str(),
        two.replace("2 Day", "4 Day").replace("1 Night", "2 Night")
    );
    assert!(rejected(&two, vec![attr(ids(&["J"]), Demand, Absolute(2.))]).contains("multiple"));
}
