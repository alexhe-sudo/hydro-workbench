use crate::evaluation::{BasisStatus, RuleBasis};
use crate::rules::{
    Discipline, Jurisdiction, RuleApplicabilityContext, RuleSet, RuleSeverity, RuleSourceCategory,
    ScenarioType, VerificationStatus,
};

const RULES_JSON: &str = include_str!("../../../../templates/rules/cn-gb-baseline.json");

fn rule<'a>(rules: &'a RuleSet, id: &str) -> &'a crate::rules::RuleDefinition {
    rules
        .rules
        .iter()
        .find(|rule| rule.rule_id == id)
        .unwrap_or_else(|| panic!("missing rule {id}"))
}

#[test]
fn baseline_v030_matches_template_and_freezes_all_13_rule_reviews() {
    let rules = RuleSet::cn_gb_baseline();
    assert_eq!(rules.version, "0.3.0");
    assert_eq!(rules.rules.len(), 13);
    let template = RuleSet::from_json_str(RULES_JSON).unwrap();
    assert_eq!(rules, template);
    assert_eq!(
        RuleSet::from_json_str(&serde_json::to_string(&rules).unwrap()).unwrap(),
        rules
    );

    for id in [
        "water.min_service_pressure",
        "water.max_working_pressure",
        "water.pipe_max_velocity",
        "drainage.max_scour_velocity",
        "drainage.node_flooding_zero",
        "drainage.road_ponding_depth",
    ] {
        let item = rule(&rules, id);
        assert_eq!(item.source_category, RuleSourceCategory::ProjectReference);
        assert_eq!(
            item.verification_status,
            VerificationStatus::ProjectSpecific
        );
        assert_eq!(item.normative_mandatory, None);
        assert_eq!(item.jurisdiction, Jurisdiction::Project);
        assert!(!item.authority_source.trim().is_empty());
        assert!(!item.applicable_conditions.trim().is_empty());
    }

    let accident = rule(&rules, "water.accident_supply_ratio");
    assert_eq!(accident.standard, "GB 55026-2022");
    assert_eq!(accident.clause, "7.2.7");
    assert_eq!(accident.effective_from, "2022-10-01");
    assert_eq!(accident.effective_until, None);
    assert_eq!(accident.source_category, RuleSourceCategory::StandardClause);
    assert_eq!(accident.verification_status, VerificationStatus::Verified);
    assert_eq!(accident.normative_mandatory, Some(true));
    assert!(accident.note.contains("emitter"));
    assert!(accident.applicable_conditions.contains("事故基准水量"));

    for id in [
        "drainage.sewer_fill_dn200_300",
        "drainage.sewer_fill_dn350_450",
        "drainage.sewer_fill_dn500_900",
        "drainage.sewer_fill_dn1000_plus",
    ] {
        let item = rule(&rules, id);
        assert_eq!(item.standard, "GB 50014-2021");
        assert_eq!(item.clause, "5.2.4");
        assert_eq!(item.effective_from, "2021-10-01");
        assert_eq!(item.source_category, RuleSourceCategory::StandardClause);
        assert_eq!(item.verification_status, VerificationStatus::Verified);
        // 软件控制级别 Mandatory 与规范强条属性相互独立。
        assert_eq!(item.severity, RuleSeverity::Mandatory);
        assert_eq!(item.normative_mandatory, Some(false));
        assert!(item.note.contains("非强制性条文"));
        assert!(item.applicable_conditions.contains("重力流污水圆管"));
    }

    let self_cleansing = rule(&rules, "drainage.min_self_cleansing_velocity");
    assert_eq!(self_cleansing.standard, "GB 50014-2021");
    assert_eq!(self_cleansing.clause, "5.2.7");
    assert_eq!(self_cleansing.effective_from, "2021-10-01");
    assert_eq!(
        self_cleansing.source_category,
        RuleSourceCategory::StandardClause
    );
    assert_eq!(
        self_cleansing.verification_status,
        VerificationStatus::Verified
    );
    assert_eq!(self_cleansing.normative_mandatory, Some(false));
    assert!(self_cleansing.note.contains("Unknown"));

    let quality = rule(&rules, "water_quality.continuity_applicable");
    assert_eq!(
        quality.source_category,
        RuleSourceCategory::SoftwareStrategy
    );
    assert_eq!(
        quality.verification_status,
        VerificationStatus::EngineeringStrategy
    );
    assert_eq!(quality.normative_mandatory, None);
    assert!(
        quality
            .applicable_conditions
            .contains("排除在国标强条查询之外")
    );
}

#[test]
fn original_primary_citation_quarantine_is_documented_on_every_affected_rule() {
    let rules = RuleSet::cn_gb_baseline();
    for id in [
        "water.min_service_pressure",
        "water.max_working_pressure",
        "water.pipe_max_velocity",
    ] {
        let item = rule(&rules, id);
        assert!(item.note.contains("已隔离"));
        assert!(item.note.contains("GB 50013 §7.1.6"));
        assert!(item.note.contains("§7.2.6"));
        assert!(item.note.contains("2019-08-01"));
        assert!(item.note.contains("GB 55026 §7.2.5"));
    }
    let scour = rule(&rules, "drainage.max_scour_velocity");
    assert!(scour.note.contains("已隔离"));
    assert!(scour.note.contains("GB 50014 §5.2.9"));
    assert!(scour.note.contains("§5.2.5"));
    for id in ["drainage.node_flooding_zero", "drainage.road_ponding_depth"] {
        let item = rule(&rules, id);
        assert!(item.note.contains("已隔离"));
        assert!(item.note.contains("GB 55027 §4.1.4/4.1.6"));
    }
    let ponding = rule(&rules, "drainage.road_ponding_depth");
    assert!(ponding.note.contains("§3.4"));
    assert!(ponding.boundary_disclaimer.is_some());
}

#[test]
fn rule_basis_derives_status_and_freezes_review_fields() {
    let rules = RuleSet::cn_gb_baseline();
    let accident = RuleBasis::from(rule(&rules, "water.accident_supply_ratio"));
    assert_eq!(accident.status, BasisStatus::VerifiedStandard);
    assert_eq!(accident.normative_mandatory, Some(true));
    assert_eq!(accident.source_category, RuleSourceCategory::StandardClause);
    assert_eq!(accident.verification_status, VerificationStatus::Verified);
    assert!(!accident.authority_source.is_empty());
    assert!(!accident.applicable_conditions.is_empty());

    let sewer = RuleBasis::from(rule(&rules, "drainage.sewer_fill_dn200_300"));
    assert_eq!(sewer.status, BasisStatus::VerifiedStandard);
    assert_eq!(sewer.normative_mandatory, Some(false));

    let project = RuleBasis::from(rule(&rules, "water.min_service_pressure"));
    assert_eq!(project.status, BasisStatus::ProjectReference);
    assert_eq!(project.normative_mandatory, None);

    let strategy = RuleBasis::from(rule(&rules, "water_quality.continuity_applicable"));
    assert_eq!(strategy.status, BasisStatus::EngineeringPolicy);
    assert_eq!(strategy.normative_mandatory, None);

    // 旧版 JSON 缺少新增字段时保持向后兼容。
    let legacy = serde_json::json!({
        "status": "PendingReview",
        "jurisdiction": "National",
        "effective_from": "2020-01-01",
        "scenario_types": ["Normal"],
        "diameter_band_mm": null,
        "note": "legacy",
        "normative_mandatory": null
    });
    let parsed: RuleBasis = serde_json::from_value(legacy).unwrap();
    assert_eq!(parsed.status, BasisStatus::PendingReview);
    assert_eq!(parsed.effective_until, None);
    assert_eq!(parsed.source_category, RuleSourceCategory::StandardClause);
    assert_eq!(
        parsed.verification_status,
        VerificationStatus::PendingReview
    );
    assert!(parsed.authority_source.is_empty());
}

#[test]
fn matches_context_filters_by_status_interval_jurisdiction_discipline_and_scenario() {
    let mut rules = RuleSet::cn_gb_baseline();
    let target = rules
        .rules
        .iter_mut()
        .find(|rule| rule.rule_id == "water.accident_supply_ratio")
        .unwrap();
    target.effective_until = Some("2025-01-01".into());

    let context = |date: &str, jurisdictions: Vec<Jurisdiction>| RuleApplicabilityContext {
        as_of_date: Some(date.into()),
        jurisdictions,
        discipline: Discipline::WaterSupply,
        scenario_type: ScenarioType::Accident,
    };
    // 起日包含。
    assert!(
        rules
            .matches_context(&context("2022-10-01", vec![]))
            .iter()
            .any(|rule| rule.rule_id == "water.accident_supply_ratio")
    );
    // 失效日不含。
    assert!(
        rules
            .matches_context(&context("2025-01-01", vec![]))
            .iter()
            .all(|rule| rule.rule_id != "water.accident_supply_ratio")
    );
    assert!(
        rules
            .matches_context(&context("2024-12-31", vec![]))
            .iter()
            .any(|rule| rule.rule_id == "water.accident_supply_ratio")
    );
    assert!(
        rules
            .matches_context(&context("2022-09-30", vec![]))
            .iter()
            .all(|rule| rule.rule_id != "water.accident_supply_ratio")
    );
    // 地域过滤。
    assert!(
        rules
            .matches_context(&context("2023-01-01", vec![Jurisdiction::National]))
            .iter()
            .any(|rule| rule.rule_id == "water.accident_supply_ratio")
    );
    assert!(
        rules
            .matches_context(&context("2023-01-01", vec![Jurisdiction::Local]))
            .is_empty()
    );
    // 专业与工况过滤。
    assert!(
        rules
            .matches_context(&RuleApplicabilityContext {
                as_of_date: Some("2023-01-01".into()),
                jurisdictions: vec![],
                discipline: Discipline::Drainage,
                scenario_type: ScenarioType::Accident,
            })
            .is_empty()
    );
    // 兼容旧 matches 接口。
    assert!(
        rules
            .matches(Discipline::WaterSupply, ScenarioType::Accident)
            .iter()
            .any(|rule| rule.rule_id == "water.accident_supply_ratio")
    );
}
