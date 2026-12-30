mod patch;
mod phase_0b;
mod phase_0c10;
mod quantities;

use crate::{inp::*, model::*, units::*, validation::*};

// 混合行尾、带 BOM、无末尾换行。刻意让 ID、标签和管径顺序不一致。
const EP: &str = concat!(
    "\u{feff}[TITLE]\r\n给水 ; title\r\n\r\n",
    "[OPTIONS]\r\n UNITS LPS\n HEADLOSS H-W\r\n PRESSURE EXPONENT 0.5 ; p\r\n",
    "[JUNCTIONS]\nJ1 5 2.50 pat\nJ2 6 ; no demand\n",
    "[PIPES] ; 保留\r\n",
    "\tP2  J1 J2  50\t\"100.00\"   110  0 Open \t; 100.00\r\n",
    "P1 J2 J1 75 150 120 0.2 CLOSED\n",
    "X3 J1 J2 125 100 115\n",
    "[UNMODELED]\r\n \t\"A;B \"\"quoted\"\"\" \t42; 备注\n",
    "[TAGS]\nLINK P1 Main\nNODE J1 Main\nLink p2 Main\nLINK P2 Main\n",
    "[END]"
);
const SW: &str = concat!(
    "[OPTIONS]\nFLOW_UNITS CMS\nLINK_OFFSETS ELEVATION\nROUTING_STEP 0:00:05\n",
    "[JUNCTIONS]\nJ1 10 3\nJ2 9 2\n",
    "[CONDUITS]\nC2 J1 J2 100 .012 * 9\nC1 J1 J2 50 0.014 11 *\n",
    "[XSECTIONS]\nc1 RECT_CLOSED 0.3 1 0 0 1\nC2 CIRCULAR 0.300 0 0 0 1 ; 0.300\n",
    "[TAGS]\nLink C2 Trunk\n[END]\n"
);

fn doc(s: &str) -> InpDocument {
    InpDocument::parse(s).unwrap()
}

fn close(x: f64, y: f64) {
    assert!(
        (x - y).abs() < 1e-11 * x.abs().max(y.abs()).max(1.),
        "{x} != {y}"
    );
}

#[test]
fn lossless_utf8_bom_mixed_eol_quotes_unknown_sections_and_eof() {
    for raw in [
        EP,
        SW,
        "",
        "\u{feff}",
        "\n",
        "\r\n\r\n",
        "[ODD]\n\"不闭合;保持",
        "; only comment",
    ] {
        let d = doc(raw);
        assert_eq!(d.to_inp_string().as_bytes(), raw.as_bytes());
        assert_eq!(d.has_bom(), raw.starts_with('\u{feff}'));
        let rebuilt: String = d
            .lines()
            .iter()
            .map(|l| format!("{}{}", &raw[l.span.clone()], l.ending))
            .collect();
        assert_eq!(rebuilt, raw.trim_start_matches('\u{feff}'));
        assert_eq!(d.edited(Vec::new()).unwrap(), d);
    }
    let d = doc(EP);
    let row = d.rows("unmodeled").next().unwrap();
    assert_eq!(row.field(0), Some("A;B \"quoted\""));
    assert_eq!(d.raw_field(row, 0).unwrap(), "\"A;B \"\"quoted\"\"\"");
    assert_eq!(&EP[row.comment.clone().unwrap()], "; 备注");
    assert_eq!(d.line(1).unwrap().span.start, 3);
    assert!(d.line(0).is_err());
    assert!(d.line(usize::MAX).is_err());
    assert_ne!(d.hash(), doc(&EP.replace("\r\n", "\n")).hash());
}

#[test]
fn edit_rejects_injection_overlaps_and_bad_spans() {
    let mut d = doc(EP);
    for invalid in ["", "bad field", "x\n[END]", ";y", "\0", "\"", "[HEADER]"] {
        assert!(d.replace_token(5, 1, invalid).is_err());
    }
    assert!(d.replace_token(1, 0, "x").is_err());
    assert!(d.replace_token(5, 9, "x").is_err());
    assert!(
        d.edited(vec![(4..10, "".into()), (5..12, "".into())])
            .is_err()
    );
    assert!(d.edited(vec![(1..2, "".into())]).is_err());
    assert_eq!(d.as_str(), EP);
}

#[test]
fn external_file_refs_keep_paths_modes_and_original_columns() {
    let d = doc(concat!(
        "[OPTIONS]\nHYDRAULICS SAVE \"out file.hyd\"\nMAP plan.map\n",
        "[REPORT]\nFILE report.rpt\n[BACKDROP]\nFILE \"site;a.png\" ; b\n",
        "[FILES]\nUSE HOTSTART hot.dat\nSAVE OUTFLOWS flows.bin\n",
        "[TIMESERIES]\nT FILE \"rain data.dat\"\nT 00:00 2\nT2 FILE *\n",
        "[TEMPERATURE]\nFILE weather.txt\n[EVAPORATION]\nFILE 1 2 3 4 5\n",
        "[RAINGAGES]\nG VOLUME 0:05 1 FILE \"D:\\雨 量.txt\" ST MM\nG2 VOLUME 1 1 TIMESERIES T\n"
    ));
    use FileAccess::*;
    let refs = d.external_file_refs();
    let actual: Vec<_> = refs
        .iter()
        .map(|f| {
            let row = d.line(f.locator.line).unwrap();
            assert_eq!(row.section, f.section);
            assert_eq!(row.field(f.column), Some(f.path.as_str()));
            (f.path.as_str(), f.access)
        })
        .collect();
    assert_eq!(
        actual,
        vec![
            ("out file.hyd", Write),
            ("plan.map", Read),
            ("report.rpt", Write),
            ("site;a.png", Read),
            ("hot.dat", Read),
            ("flows.bin", Write),
            ("rain data.dat", Read),
            ("weather.txt", Read),
            ("D:\\雨 量.txt", Read)
        ]
    );
}

#[test]
fn options_upsert_safely_with_or_without_section() {
    let mut d = doc("\u{feff}[PIPES]\r\n[END]");
    d.set_option("PRESSURE EXPONENT", "0.4").unwrap();
    d.set_option("PRESSURE", "KPA").unwrap();
    d.set_option("pressure  exponent", "0.6").unwrap();
    assert_eq!(
        d.as_str(),
        "\u{feff}[PIPES]\r\n[OPTIONS]\r\nPRESSURE EXPONENT 0.6\r\nPRESSURE KPA\r\n[END]"
    );
    for source in [
        "[OPTIONS]\nX 1\nx 2",
        "[OPTIONS]\nX 1 2",
        "[OPTIONS]\n[OPTIONS]\n",
    ] {
        let mut duplicate = doc(source);
        assert!(duplicate.set_option("X", "3").is_err());
        assert_eq!(duplicate.as_str(), source);
    }
    for (key, value) in [
        ("", "v"),
        ("A;", "B"),
        ("A\nB", "v"),
        ("A", "x y"),
        ("A", "a\n[END]"),
    ] {
        assert!(d.set_option(key, value).is_err());
    }
}

#[test]
fn epanet_detection_defaults_and_readings() {
    let HydroModel::Epanet(m) = HydroModel::from_document(&doc(EP)).unwrap() else {
        panic!()
    };
    assert_eq!(m.options.demand_model, DemandModel::Dda);
    assert_eq!(m.options.pressure_unit, PressureUnit::Meters);
    assert_eq!(
        m.options.pressure_exponent.as_ref().unwrap().si,
        Exponent(0.5)
    );
    assert_eq!(m.pipes[0].diameter.raw, "\"100.00\"");
    assert_eq!(m.pipes[0].diameter.si, DiameterMm(100.));
    assert_eq!(m.pipes[0].locator.line, 12);
    assert_eq!(m.pipes[1].status, Some(PipeStatus::Closed));
    assert_eq!(m.junctions[0].demand.as_ref().unwrap().si, FlowM3S(0.0025));
    assert_eq!(m.preserved_sections, ["UNMODELED"]);
    assert!(validate_epanet(&m).is_empty());
    let us = EpanetModel::from_document(&doc("[PIPES]\nP A B 10 4 120 CV")).unwrap();
    assert_eq!(us.options.units, EpanetFlowUnit::GPM);
    assert_eq!(us.pipes[0].status, Some(PipeStatus::CheckValve));
    close(us.pipes[0].length.si.0, 3.048);
}

#[test]
fn epanet_pressure_emitter_valves_and_pumps_use_declared_units() {
    let d = doc(concat!(
        "[OPTIONS]\nUNITS LPS\nPRESSURE KPA\nDEMAND MODEL PDA\n",
        "MINIMUM PRESSURE 10\nREQUIRED PRESSURE 25\nEMITTER EXPONENT 0.5\n",
        "[EMITTERS]\nN 2\n[PUMPS]\nU A N POWER 2 SPEED 0.9\n",
        "[VALVES]\nV N B 100 PRV 35 0\nF A B 150 FCV 2 0\n[STATUS]\nV 20\n"
    ));
    let m = EpanetModel::from_document(&d).unwrap();
    assert_eq!(m.options.demand_model, DemandModel::Pda);
    assert_eq!(m.options.required_pressure.unwrap().si, PressurePa(25000.));
    close(m.emitters[0].coefficient.si.0, 0.002 / 1000f64.sqrt());
    assert_eq!(m.pumps[0].power.as_ref().unwrap().si, PowerW(2000.));
    assert_eq!(
        m.valves[0].setting.si,
        Setting::Pressure(PressurePa(35000.))
    );
    assert_eq!(m.valves[1].setting.si, Setting::Flow(FlowM3S(0.002)));
    assert_eq!(
        m.status[0].setting.si,
        Setting::Pressure(PressurePa(20000.))
    );
}

#[test]
fn swmm_detection_geometry_and_adverse_slope_use_inverts() {
    let HydroModel::Swmm(m) = HydroModel::from_document(&doc(SW)).unwrap() else {
        panic!()
    };
    assert_eq!(
        m.options.routing_step.as_ref().unwrap().si,
        DurationSeconds(5.)
    );
    assert_eq!(
        m.conduits[0].inlet.as_ref().unwrap().si,
        LinkOffset::NodeInvert
    );
    assert_eq!(m.xsections[0].diameter(), None);
    assert_eq!(m.xsections[0].geom1.si, Geometry::Length(LengthM(0.3)));
    assert_eq!(m.xsections[1].diameter(), Some(DiameterMm(300.)));
    assert!(validate_swmm(&m).is_empty());
    let reversed = SwmmModel::from_document(&doc(&SW.replace("* 9\n", "* 12\n"))).unwrap();
    assert_eq!(validate_swmm(&reversed)[0].code, "ADVERSE_SLOPE");
}

#[test]
fn swmm_rain_area_and_duration_scales() {
    let d = doc(
        "[OPTIONS]\nFLOW_UNITS LPS\n[RAINGAGES]\nG VOLUME 0.25 1 FILE \"a;b\" ST MM\n[SUBCATCHMENTS]\nS G J 2 65 3 1 2",
    );
    let m = SwmmModel::from_document(&d).unwrap();
    assert_eq!(m.raingages[0].interval.si, DurationSeconds(900.));
    assert!(matches!(&m.raingages[0].source,RainSource::File{path,..} if path=="a;b"));
    assert_eq!(m.subcatchments[0].area.si, AreaM2(20000.));
    assert_eq!(m.subcatchments[0].impervious.si, Ratio(0.65));
    assert_eq!(m.subcatchments[0].slope.si, Ratio(0.01));
}

#[test]
fn ambiguous_mixed_or_malformed_models_do_not_guess() {
    for raw in [
        "[JUNCTIONS]\nJ 1",
        "[PIPES]\n[CONDUITS]",
        "[OPTIONS]\nUNITS LPS\nFLOW_UNITS CFS",
    ] {
        assert!(detect_model_kind(&doc(raw)).is_err());
    }
    for raw in [
        "[PIPES]\nP A B",
        "[OPTIONS]\nHEADLOSS nonsense",
        "[OPTIONS]\nUNITS LPS\nUNITS GPM",
        "[OPTIONS]\nFLOW_UNITS CMS\nROUTING_STEP 00:60:00",
        "[CONDUITS]\nC A B nope .01",
    ] {
        assert!(HydroModel::from_document(&doc(raw)).is_err(), "{raw}");
    }
}

#[test]
fn warnings_follow_formula_not_magnitude_alone() {
    for (formula, warn) in [("H-W", true), ("D-W", false), ("C-M", false)] {
        let d = doc(&format!(
            "[OPTIONS]\nHEADLOSS {formula}\n[PIPES]\nP A B 10 4 .013"
        ));
        let issues = validate(&HydroModel::from_document(&d).unwrap());
        assert_eq!(
            issues
                .iter()
                .any(|i| i.code == "HW_C_RANGE" && i.can_override),
            warn
        );
        assert!(
            !issues
                .iter()
                .any(|i| i.severity == ValidationSeverity::HardBlock)
        );
    }
    let mut m = EpanetModel::from_document(&doc(EP)).unwrap();
    m.options.headloss = Headloss::DarcyWeisbach;
    assert!(
        validate_epanet(&m)
            .iter()
            .any(|i| i.code == "FORMULA_MISMATCH" && !i.can_override)
    );
    let mut m = SwmmModel::from_document(&doc(SW)).unwrap();
    m.conduits[0].roughness.si = RoughnessValue::SwmmManningN(0.09);
    assert_eq!(validate_swmm(&m)[0].code, "SWMM_N_RANGE");
}

#[test]
fn duplicate_ids_and_missing_xsections_are_hard_blocks() {
    let ep = EpanetModel::from_document(&doc(
        "[JUNCTIONS]\nJ1 5\nj1 6\n[PIPES]\nP1 J1 J1 10 4 120\n",
    ))
    .unwrap();
    assert!(validate_epanet(&ep).iter().any(|i| i.code == "DUPLICATE_ID"
        && i.severity == ValidationSeverity::HardBlock
        && !i.can_override));

    let sw = SwmmModel::from_document(&doc(
        "[JUNCTIONS]\nJ1 0\nj1 0\n[CONDUITS]\nC1 J1 J1 100 0.013\n",
    ))
    .unwrap();
    let issues = validate_swmm(&sw);
    assert!(issues.iter().any(|i| i.code == "DUPLICATE_ID"
        && i.severity == ValidationSeverity::HardBlock
        && !i.can_override));
    assert!(issues.iter().any(|i| i.code == "MISSING_XSECTION"
        && i.severity == ValidationSeverity::HardBlock
        && !i.can_override));
}

#[test]
fn invalid_physical_quantities_are_hard_blocks() {
    let m =
        HydroModel::from_document(&doc("[PIPES]\nP A B 0 -1 0\n[COORDINATES]\nA NaN 0")).unwrap();
    let issues = validate(&m);
    for code in [
        "INVALID_DIAMETER",
        "INVALID_LENGTH",
        "INVALID_ROUGHNESS",
        "NON_FINITE",
    ] {
        assert!(issues.iter().any(|i| i.code == code
            && i.severity == ValidationSeverity::HardBlock
            && !i.can_override));
    }
}
