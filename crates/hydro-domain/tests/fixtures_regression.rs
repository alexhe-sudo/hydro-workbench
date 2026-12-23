use hydro_domain::{
    catalog::{K9, PipeCatalog, RC_II},
    domain_schemas,
    inp::{FileAccess, InpDocument},
    model::{HydroModel, ModelKind, detect_model_kind},
    patch::{
        Attribute, ElementSelector, ElementState, PatchOperation, PatchPlan, ValueChange,
        apply_patch, apply_preview, patch_plan_schema, preview_patch,
    },
    validation::{ValidationSeverity, validate},
};

const EPANET_SI_RAW: &str = include_str!("../../../fixtures/0a1/epanet_municipal_si.inp");
const EPANET_US_DW_RAW: &str = include_str!("../../../fixtures/0a1/epanet_us_dw.inp");
const SWMM_DRAINAGE_RAW: &str = include_str!("../../../fixtures/0a1/swmm_urban_drainage.inp");

#[test]
fn fixtures_lossless_byte_roundtrip_preserves_bom_eol_comments_and_unknown_sections() {
    for (name, raw, expected_bom, expected_kind) in [
        (
            "epanet_municipal_si",
            EPANET_SI_RAW,
            true,
            ModelKind::Epanet,
        ),
        ("epanet_us_dw", EPANET_US_DW_RAW, false, ModelKind::Epanet),
        (
            "swmm_urban_drainage",
            SWMM_DRAINAGE_RAW,
            false,
            ModelKind::Swmm,
        ),
    ] {
        let doc = InpDocument::parse(raw).unwrap_or_else(|e| panic!("{name} parse failed: {e}"));
        assert_eq!(doc.has_bom(), expected_bom, "{name} BOM mismatch");
        assert_eq!(
            doc.to_inp_string().as_bytes(),
            raw.as_bytes(),
            "{name} roundtrip byte mismatch"
        );
        assert_eq!(
            detect_model_kind(&doc).unwrap(),
            expected_kind,
            "{name} model kind mismatch"
        );
        HydroModel::from_document(&doc)
            .unwrap_or_else(|e| panic!("{name} model build failed: {e}"));
    }

    let ep_doc = InpDocument::parse(EPANET_SI_RAW).unwrap();
    assert!(ep_doc.sections().any(|s| s == "X_DESIGN_META"));
    assert!(ep_doc.sections().any(|s| s == "RULES"));

    let sw_doc = InpDocument::parse(SWMM_DRAINAGE_RAW).unwrap();
    assert!(sw_doc.sections().any(|s| s == "LID_CONTROLS"));
    assert!(sw_doc.sections().any(|s| s == "X_LOCAL_NOTES"));
}

#[test]
fn fixtures_external_file_refs_extract_quoted_paths_and_access_modes() {
    let ep_doc = InpDocument::parse(EPANET_SI_RAW).unwrap();
    let ep_refs = ep_doc.external_file_refs();
    assert_eq!(ep_refs.len(), 1);
    assert_eq!(ep_refs[0].section, "BACKDROP");
    assert_eq!(ep_refs[0].path, "backdrop/city base.bmp");
    assert_eq!(ep_refs[0].access, FileAccess::Read);

    let sw_doc = InpDocument::parse(SWMM_DRAINAGE_RAW).unwrap();
    let sw_refs = sw_doc.external_file_refs();
    assert_eq!(sw_refs.len(), 3);
    assert!(sw_refs.iter().any(|r| {
        r.section == "FILES"
            && r.path == "data/2026 design rain.dat"
            && r.access == FileAccess::Read
    }));
    assert!(sw_refs.iter().any(|r| {
        r.section == "FILES"
            && r.path == "outputs/hotstart final.hsf"
            && r.access == FileAccess::Write
    }));
    assert!(sw_refs.iter().any(|r| {
        r.section == "RAINGAGES" && r.path == "data/chicago_p5.dat" && r.access == FileAccess::Read
    }));
}

#[test]
fn epanet_single_pipe_upgrade_is_byte_isolated_distinguishes_dn_vs_inner_and_blocks_drift() {
    let doc = InpDocument::parse(EPANET_SI_RAW).unwrap();
    let catalog = PipeCatalog::default();

    // 1. 按公称 DN 升一级（P1: 300.0 -> 350）
    let dn_plan = PatchPlan {
        operations: vec![PatchOperation::UpgradeDiameter {
            selector: ElementSelector::ByIds(vec!["P1".into()]),
            series: K9.into(),
            step: 1,
            use_inner_diameter: false,
            update_roughness: false,
        }],
    };
    let preview = preview_patch(&doc, &dn_plan, &catalog).unwrap();
    assert_eq!(preview.resolved_element_ids, vec!["P1"]);
    assert_eq!(preview.diffs.len(), 1);
    assert_eq!(preview.diffs[0].old_raw, "300.0");
    assert_eq!(preview.diffs[0].new_raw, "350");

    let updated = apply_preview(&doc, &dn_plan, &catalog, &preview).unwrap();
    let expected = EPANET_SI_RAW.replacen("300.0", "350", 1);
    assert_eq!(updated.as_str().as_bytes(), expected.as_bytes());
    assert!(updated.has_bom());

    // 2. 按实际水力内径升一级（K9 DN350: OD 378 - 2*7.7 = 362.6 mm）
    let inner_plan = PatchPlan {
        operations: vec![PatchOperation::UpgradeDiameter {
            selector: ElementSelector::ByIds(vec!["P1".into()]),
            series: K9.into(),
            step: 1,
            use_inner_diameter: true,
            update_roughness: false,
        }],
    };
    let inner_doc = apply_patch(&doc, &inner_plan, &catalog).unwrap();
    let expected_inner = EPANET_SI_RAW.replacen("300.0", "362.6", 1);
    assert_eq!(inner_doc.as_str().as_bytes(), expected_inner.as_bytes());

    // 3. 原文哪怕仅修改一个注释字符，apply_preview 必须拒绝漂移
    let drifted_raw = EPANET_SI_RAW.replacen("总工室", "复核室", 1);
    let drifted_doc = InpDocument::parse(&drifted_raw).unwrap();
    let err = apply_preview(&drifted_doc, &dn_plan, &catalog, &preview).unwrap_err();
    assert!(err.contains("drift"), "unexpected drift error: {err}");
}

#[test]
fn epanet_demands_override_and_toggle_cv_protection() {
    let doc = InpDocument::parse(EPANET_SI_RAW).unwrap();
    let catalog = PipeCatalog::default();

    // J2 存在多分类 [DEMANDS]，允许统一倍率缩放（12.0 -> 18.0, 4.0 -> 6.0），保持注释与 [JUNCTIONS] 0.0 不变
    let mult_plan = PatchPlan {
        operations: vec![PatchOperation::SetAttribute {
            selector: ElementSelector::ByIds(vec!["J2".into()]),
            attribute: Attribute::Demand,
            value: ValueChange::Multiplier(1.5),
        }],
    };
    let preview = preview_patch(&doc, &mult_plan, &catalog).unwrap();
    assert_eq!(preview.diffs.len(), 2);
    let updated = apply_preview(&doc, &mult_plan, &catalog, &preview).unwrap();
    let expected = EPANET_SI_RAW
        .replacen("J2              12.0", "J2              18", 1)
        .replacen("J2              4.0", "J2              6", 1);
    assert_eq!(updated.as_str().as_bytes(), expected.as_bytes());

    // 多分类 [DEMANDS] 拒绝直接设绝对总量，避免擅自分摊
    let abs_plan = PatchPlan {
        operations: vec![PatchOperation::SetAttribute {
            selector: ElementSelector::ByIds(vec!["J2".into()]),
            attribute: Attribute::Demand,
            value: ValueChange::Absolute(20.0),
        }],
    };
    assert!(preview_patch(&doc, &abs_plan, &catalog).is_err());

    // 7 列短格式管段 P2 支持事故关闭且精确替换第 7 列状态
    let close_p2 = PatchPlan {
        operations: vec![PatchOperation::ToggleElement {
            selector: ElementSelector::ByIds(vec!["P2".into()]),
            state: ElementState::Closed,
        }],
    };
    let closed_doc = apply_patch(&doc, &close_p2, &catalog).unwrap();
    assert!(
        closed_doc.as_str().contains(
            "P2              J1         J2         320.0      200.0      130        CLOSED"
        )
    );

    // P3 为 CV 止回管，禁止切换开关
    let close_cv = PatchPlan {
        operations: vec![PatchOperation::ToggleElement {
            selector: ElementSelector::ByIds(vec!["P3".into()]),
            state: ElementState::Closed,
        }],
    };
    assert!(preview_patch(&doc, &close_cv, &catalog).is_err());
}

#[test]
fn epanet_us_darcy_weisbach_avoids_hw_false_positive_and_converts_inches() {
    let doc = InpDocument::parse(EPANET_US_DW_RAW).unwrap();
    let model = HydroModel::from_document(&doc).unwrap();
    let issues = validate(&model);
    assert!(
        issues.is_empty(),
        "D-W small roughness must not trigger H-W range warning, got: {issues:?}"
    );

    // P11 为 8 in (~203.2 mm，匹配 K9 DN200 内径/公称)，升一级到 DN250，写回单位自动换算为英寸（250 / 25.4）
    let catalog = PipeCatalog::default();
    let plan = PatchPlan {
        operations: vec![PatchOperation::UpgradeDiameter {
            selector: ElementSelector::ByIds(vec!["P11".into()]),
            series: K9.into(),
            step: 1,
            use_inner_diameter: false,
            update_roughness: false,
        }],
    };
    let preview = preview_patch(&doc, &plan, &catalog).unwrap();
    assert_eq!(preview.diffs.len(), 1);
    let new_in: f64 = preview.diffs[0].new_raw.parse().unwrap();
    assert!((new_in - (250.0 / 25.4)).abs() < 1e-9);
}

#[test]
fn swmm_graded_validation_and_circular_only_upgrade_protection() {
    let doc = InpDocument::parse(SWMM_DRAINAGE_RAW).unwrap();
    let model = HydroModel::from_document(&doc).unwrap();
    let issues = validate(&model);

    // 不存在 HardBlock
    assert!(
        issues
            .iter()
            .all(|i| i.severity != ValidationSeverity::HardBlock),
        "expected no HardBlock, got: {issues:?}"
    );
    // 精确检出倒坡与非常规曼宁系数均为可覆写的 EngineeringWarning
    assert!(issues.iter().any(|i| {
        i.code == "ADVERSE_SLOPE"
            && i.element_id.as_deref() == Some("C2")
            && i.severity == ValidationSeverity::EngineeringWarning
            && i.can_override
    }));
    assert!(issues.iter().any(|i| {
        i.code == "SWMM_N_RANGE"
            && i.element_id.as_deref() == Some("C3")
            && i.severity == ValidationSeverity::EngineeringWarning
            && i.can_override
    }));

    let catalog = PipeCatalog::default();
    // 对圆管 C1 (0.60 m = DN600) 使用 RC-II 升一级 -> DN800 (0.8 m)，验证字节级隔离
    let upgrade_c1 = PatchPlan {
        operations: vec![PatchOperation::UpgradeDiameter {
            selector: ElementSelector::ByIds(vec!["C1".into()]),
            series: RC_II.into(),
            step: 1,
            use_inner_diameter: true,
            update_roughness: false,
        }],
    };
    let updated = apply_patch(&doc, &upgrade_c1, &catalog).unwrap();
    let expected = SWMM_DRAINAGE_RAW.replacen(
        "C1               CIRCULAR     0.60",
        "C1               CIRCULAR     0.8",
        1,
    );
    assert_eq!(updated.as_str().as_bytes(), expected.as_bytes());

    // 若选择器命中非圆管 C4 (RECT_CLOSED)，整批必须拒绝，绝不误改矩形暗涵高度
    let bad_batch = PatchPlan {
        operations: vec![PatchOperation::UpgradeDiameter {
            selector: ElementSelector::AllPipesOrConduits,
            series: RC_II.into(),
            step: 1,
            use_inner_diameter: true,
            update_roughness: false,
        }],
    };
    assert!(preview_patch(&doc, &bad_batch, &catalog).is_err());
}

#[test]
fn all_phase_0a_fixtures_lossless_byte_roundtrip_and_model_parse() {
    let fixtures: [(&str, &str, ModelKind); 12] = [
        (
            "0a1/epanet_municipal_si.inp",
            include_str!("../../../fixtures/0a1/epanet_municipal_si.inp"),
            ModelKind::Epanet,
        ),
        (
            "0a1/epanet_us_dw.inp",
            include_str!("../../../fixtures/0a1/epanet_us_dw.inp"),
            ModelKind::Epanet,
        ),
        (
            "0a1/swmm_urban_drainage.inp",
            include_str!("../../../fixtures/0a1/swmm_urban_drainage.inp"),
            ModelKind::Swmm,
        ),
        (
            "0a2/Net1.inp",
            include_str!("../../../fixtures/0a2/Net1.inp"),
            ModelKind::Epanet,
        ),
        (
            "0a2/low.inp",
            include_str!("../../../fixtures/0a2/low.inp"),
            ModelKind::Epanet,
        ),
        (
            "0a2/emitter.inp",
            include_str!("../../../fixtures/0a2/emitter.inp"),
            ModelKind::Epanet,
        ),
        (
            "0a2/peak.inp",
            include_str!("../../../fixtures/0a2/peak.inp"),
            ModelKind::Epanet,
        ),
        (
            "0a3/partial.inp",
            include_str!("../../../fixtures/0a3/partial.inp"),
            ModelKind::Swmm,
        ),
        (
            "0a3/peak.inp",
            include_str!("../../../fixtures/0a3/peak.inp"),
            ModelKind::Swmm,
        ),
        (
            "0a3/external.inp",
            include_str!("../../../fixtures/0a3/external.inp"),
            ModelKind::Swmm,
        ),
        (
            "0a3/rain.inp",
            include_str!("../../../fixtures/0a3/rain.inp"),
            ModelKind::Swmm,
        ),
        (
            "0a4/Example1.inp",
            include_str!("../../../fixtures/0a4/Example1.inp"),
            ModelKind::Swmm,
        ),
    ];
    assert_eq!(fixtures.len(), 12);

    for (name, raw, expected_kind) in fixtures {
        let doc = InpDocument::parse(raw).unwrap_or_else(|e| panic!("{name} parse failed: {e}"));
        assert_eq!(
            doc.to_inp_string().as_bytes(),
            raw.as_bytes(),
            "{name} roundtrip byte mismatch"
        );
        assert_eq!(
            detect_model_kind(&doc).unwrap_or_else(|e| panic!("{name} detect failed: {e}")),
            expected_kind,
            "{name} model kind mismatch"
        );
        let model = HydroModel::from_document(&doc)
            .unwrap_or_else(|e| panic!("{name} model build failed: {e}"));
        let issues = validate(&model);
        assert!(
            issues
                .iter()
                .all(|i| i.severity != ValidationSeverity::HardBlock),
            "{name} has HardBlock: {issues:?}"
        );
    }
}

#[test]
fn domain_schemas_export_valid_json_objects() {
    let plan_schema = serde_json::to_value(patch_plan_schema()).unwrap();
    assert!(plan_schema.is_object());

    let all = domain_schemas();
    assert_eq!(all.len(), 8);
    for (name, schema) in all {
        let json = serde_json::to_value(schema)
            .unwrap_or_else(|e| panic!("schema {name} serialization failed: {e}"));
        assert!(json.is_object(), "schema {name} must be a JSON object");
    }
}
