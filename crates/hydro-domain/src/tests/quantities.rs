use super::close;
use crate::{catalog::*, facts::Metric, output_plan::*, units::*};

#[test]
fn every_epanet_flow_length_diameter_and_pressure_unit_round_trips() {
    for name in [
        "CFS", "GPM", "MGD", "IMGD", "AFD", "LPS", "LPM", "MLD", "CMH", "CMD",
    ] {
        let u = name.parse::<EpanetFlowUnit>().unwrap();
        close(u.flow_from_si(u.flow_to_si(-12.3)), -12.3);
        close(u.length_from_si(u.length_to_si(10.)), 10.);
        close(u.diameter_from_si(u.diameter_to_si(3.25)), 3.25);
        close(u.pressure_from_si(u.pressure_to_si(15.)), 15.);
    }
    close(EpanetFlowUnit::GPM.diameter_to_si(4.).0, 101.6);
    close(EpanetFlowUnit::GPM.flow_to_si(60.).0, 0.003785411784);
    close(EpanetFlowUnit::IMGD.flow_to_si(1.).0, 4546.09 / 86400.);
    close(EpanetFlowUnit::CMH.flow_to_si(3600.).0, 1.);
    assert!("CMS".parse::<EpanetFlowUnit>().is_err());
}

#[test]
fn swmm_diameter_uses_length_units() {
    for name in ["CFS", "GPM", "MGD", "CMS", "LPS", "MLD"] {
        let u = name.parse::<SwmmFlowUnit>().unwrap();
        close(u.flow_from_si(u.flow_to_si(2.3)), 2.3);
        close(u.length_from_si(u.length_to_si(12.)), 12.);
        close(u.diameter_from_si(u.diameter_to_si(0.35)), 0.35);
    }
    close(SwmmFlowUnit::CFS.diameter_to_si(1.).0, 304.8);
    close(SwmmFlowUnit::CMS.diameter_to_si(1.).0, 1000.);
    close(SwmmFlowUnit::MGD.flow_to_si(1.).0, 3785.411784 / 86400.);
    assert!("CMD".parse::<SwmmFlowUnit>().is_err());
}

#[test]
fn pressure_specific_gravity_and_mpa_round_trip() {
    let sg = Ratio(1.1);
    for u in [
        PressureUnit::Psi,
        PressureUnit::Kpa,
        PressureUnit::Meters,
        PressureUnit::Pa,
        PressureUnit::Mpa,
    ] {
        close(u.from_si(u.to_si(3.4, sg), sg), 3.4);
    }
    close(HeadM(10.).pressure(sg).0, 107873.15);
    close(HeadM(12.).pressure(sg).head(sg).0, 12.);
    close(PressurePa::from_mpa(0.75).mpa(), 0.75);
}

#[test]
fn roughness_scales_only_darcy_weisbach_and_rejects_formula_mixups() {
    use Headloss::*;
    use RoughnessValue::*;
    for u in [EpanetFlowUnit::LPS, EpanetFlowUnit::GPM] {
        for formula in [HazenWilliams, DarcyWeisbach, ChezyManning] {
            let v = u.roughness_to_si(formula, 0.5);
            close(u.roughness_from_si(formula, v).unwrap(), 0.5);
            assert!(u.roughness_from_si(formula, SwmmManningN(0.01)).is_err());
        }
        assert!(
            u.roughness_from_si(DarcyWeisbach, HazenWilliamsC(130.))
                .is_err()
        );
    }
    assert_eq!(
        EpanetFlowUnit::GPM.roughness_to_si(DarcyWeisbach, 1.),
        DarcyWeisbachMm(0.3048)
    );
    assert_eq!(
        EpanetFlowUnit::GPM.roughness_to_si(HazenWilliams, 130.),
        HazenWilliamsC(130.)
    );
}

#[test]
fn catalog_distinguishes_dn_from_bore_and_does_not_extrapolate() {
    let c = PipeCatalog::default();
    let pe = c.step(PE100, NominalDnMm(90), 1).unwrap();
    assert_eq!(pe.diameter(false), DiameterMm(110.));
    close(pe.diameter(true).0, 96.8);
    assert_eq!(
        c.step_diameter(PE100, pe.diameter(true), -1)
            .unwrap()
            .nominal_dn_mm,
        NominalDnMm(90)
    );
    assert_eq!(
        c.step_diameter("k9", DiameterMm(101.6), 1)
            .unwrap()
            .diameter(true),
        DiameterMm(158.)
    );
    assert_eq!(
        c.step(HDPE, NominalDnMm(300), 1).unwrap().diameter(true),
        DiameterMm(392.)
    );
    assert!(
        c.by_material(Material::ReinforcedConcrete)
            .all(|s| s.wall_thickness_mm.is_none())
    );
    for (dn, step) in [
        (80, -1),
        (1000, 1),
        (81, 1),
        (200, i32::MAX),
        (500, i32::MIN),
    ] {
        assert!(c.step(K9, NominalDnMm(dn), step).is_err());
    }
    for d in [0., -1., 123., f64::NAN, f64::INFINITY] {
        assert!(c.step_diameter(K9, DiameterMm(d), 1).is_err());
    }
    assert!(c.step("unknown", NominalDnMm(100), 0).is_err());
}

#[test]
fn output_budget_counts_initial_and_short_final_step_and_checks_overflow() {
    let mut plan = OutputPlan {
        mode: OutputMode::Diagnostic,
        metrics: vec![Metric::RelativeWaterDepth, Metric::WettedAreaRatio],
        selection: ElementSelection::All,
        report_interval: DurationSeconds(5.),
        retention: RetentionPolicy::R1,
        preserve_raw_output: false,
    };
    assert_eq!(
        plan.estimated_bytes(DurationSeconds(11.), 10, 4).unwrap(),
        320
    );
    assert!(
        plan.estimated_bytes(DurationSeconds(10.), u64::MAX, 8)
            .is_err()
    );
    plan.selection = ElementSelection::Ids(vec!["a".into()]);
    assert_eq!(plan.estimated_bytes(DurationSeconds(0.), 10, 4).unwrap(), 8);
    for t in [-1., f64::NAN, f64::INFINITY] {
        assert!(plan.estimated_bytes(DurationSeconds(t), 10, 8).is_err());
    }
    plan.report_interval = DurationSeconds(0.);
    assert!(plan.estimated_bytes(DurationSeconds(5.), 10, 8).is_err());
}
