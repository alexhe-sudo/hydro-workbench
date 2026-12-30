use super::*;
use crate::epanet;
use std::{ffi::CString, fs, path::Path};

fn solve_and_check(name: &str, check: impl FnOnce(&Reader)) {
    let dir = format!("../../target/reader-{}-{name}", std::process::id());
    fs::create_dir(&dir).unwrap();
    let path = |file: &str| CString::new(format!("{dir}/{file}")).unwrap();
    let inp = CString::new(format!("../../fixtures/0a2/{name}.inp")).unwrap();
    let out = path("a.out");
    let solved = epanet::solve(
        &inp,
        &path("a.rpt"),
        &out,
        None,
        hydro_domain::units::Ratio(1.0),
        "test-model-hash",
        false,
    )
    .unwrap();
    let (facts, header) = (solved.facts, solved.header);
    assert_eq!(header, 20012);
    assert_eq!(crate::ffi::version().unwrap(), 20200);
    {
        let r = Reader::open(&out).unwrap();
        assert_eq!(r.periods() as usize, facts.report_periods);
        check(&r);
    }
    // Both normal and error returns must release file handles on Windows.
    assert!(Reader::open(&path("missing.out")).is_err());
    fs::write(format!("{dir}/empty.out"), []).unwrap();
    assert!(Reader::open(&path("empty.out")).is_err());
    fs::remove_dir_all(Path::new(&dir)).unwrap();
}

fn assert_slices(r: &Reader, a: Attribute, i: i32) {
    let n = r.periods();
    let all = r.series(a, i, 0..n).unwrap();
    assert_eq!(all.len(), n as usize);
    for k in 0..n {
        assert_eq!(all[k as usize], r.frame(a, k).unwrap()[i as usize - 1]);
        assert_eq!(r.series(a, i, k..k + 1).unwrap(), [all[k as usize]]);
    }
    assert_eq!(r.series(a, i, n - 1..n).unwrap(), [all[n as usize - 1]]);
    for k in [0, n / 2, n] {
        assert!(r.series(a, i, k..k).unwrap().is_empty())
    }
    assert!(r.series(a, i, n..0).is_err());
    assert!(r.series(a, i, 0..n + 1).is_err());
    assert!(r.series(a, 0, 0..1).is_err());
    assert!(r.frame(a, n).is_err());
}

#[test]
fn net1_reference_and_every_frame_match_half_open_series() {
    solve_and_check("Net1", |r| {
        assert_eq!(r.periods(), 25);
        assert_eq!(r.names(PRESSURE).unwrap()[1], "11");
        assert_eq!(r.names(VELOCITY).unwrap()[12], "9");
        let flow = Attribute::Link(1);
        // OWA v2.2 tests/outfile/test_output.cpp reference series, PSI and GPM.
        for (attr, reference) in [
            (PRESSURE, [119.25731, 120.45029, 121.19854]),
            (flow, [1234.2072, 1220.4274, 1164.4]),
        ] {
            let values = r.series(attr, 2, 0..3).unwrap();
            for (v, expected) in values.iter().zip(reference) {
                assert!((v - expected).abs() < 0.02, "{v} vs {expected}");
            }
            assert_slices(r, attr, 2);
        }
        assert_slices(r, VELOCITY, 13);
        assert_slices(r, Attribute::Node(1), 11);
        assert_eq!(
            r.series(PRESSURE, 2, 20..25).unwrap(),
            r.series(PRESSURE, 2, 0..25).unwrap()[20..]
        );
    });
}

#[test]
fn one_period_uses_only_scalar_fallback() {
    solve_and_check("low", |r| {
        assert_eq!(r.periods(), 1);
        assert!(r.warning);
        assert_slices(r, PRESSURE, 1);
        assert_slices(r, VELOCITY, 1);
        assert!(r.series(PRESSURE, 1, 0..1).unwrap()[0] < 0.);
    });
}

#[test]
fn truncated_output_never_returns_uninitialized_enr_arrays() {
    let dir = format!("../../target/short-read-{}", std::process::id());
    fs::create_dir(&dir).unwrap();
    let path = |file: &str| CString::new(format!("{dir}/{file}")).unwrap();
    let out = path("a.out");
    epanet::solve(
        c"../../fixtures/0a2/Net1.inp",
        &path("a.rpt"),
        &out,
        None,
        hydro_domain::units::Ratio(1.0),
        "test-model-hash",
        false,
    )
    .unwrap();
    // Keep the real prologue and epilogue to exercise failed reads after
    // successful ENR_open. No output layout parsing in production code.
    let file = format!("{dir}/a.out");
    let data = fs::read(&file).unwrap();
    fs::write(&file, [&data[..884], &data[data.len() - 12..]].concat()).unwrap();
    {
        let r = Reader::open(&out).unwrap();
        assert!(r.names(PRESSURE).is_err());
        for attr in [PRESSURE, VELOCITY] {
            assert!(r.frame(attr, 0).is_err());
            assert!(r.series(attr, 1, 0..1).is_err());
            assert!(r.series(attr, 1, 24..25).is_err());
        }
    }
    fs::remove_dir_all(dir).unwrap();
}
