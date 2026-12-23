//! Phase 0A exit-criteria regression matrix. Runs the real worker binary.
#![cfg(windows)]

use hydro_domain::{
    catalog::{K9, PipeCatalog, RC_II},
    facts::ExecutionStatus,
    inp::InpDocument,
    patch::{ElementSelector, PatchOperation, PatchPlan, apply_preview, preview_patch},
    units::{EpanetFlowUnit, FOOT_M, PressureUnit, SwmmFlowUnit, UnitSystem},
};
use hydro_host::{
    epanet::{compare_epanet, run_epanet},
    job::{is_running, run_worker},
    protocol::{Balance, Engine, PdaConfig, Response},
    swmm::{Output, SwmmOptions, run_swmm},
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

const TIMEOUT: Duration = Duration::from_secs(30);
const PDA: PdaConfig = PdaConfig {
    minimum_pressure: 0.,
    required_pressure: 35.,
    pressure_exponent: 0.5,
    pressure_unit: PressureUnit::Meters,
};

fn worker() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_hydro-worker"))
}

fn fixture(dir: &str, name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures")
        .join(dir)
        .join(name)
}

struct Root(PathBuf);

impl Root {
    fn new(case: &str) -> Self {
        let p = worker()
            .parent()
            .unwrap()
            .join(format!("reg-{case}-{}", std::process::id()));
        fs::create_dir(&p).unwrap();
        Self(p)
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_epanet_ok(root: &Root, source: &Path) -> hydro_host::epanet::Output {
    let run = run_epanet(worker(), &root.0, source, None, TIMEOUT).unwrap();
    assert_eq!(
        run.execution.status,
        ExecutionStatus::Success,
        "{:?}",
        run.response.as_ref().map(|r| r.error.clone())
    );
    assert!(!is_running(run.execution.pid).unwrap());
    run.output.expect("EPANET output")
}

fn run_swmm_ok(root: &Root, source: &Path) -> Output {
    let run = run_swmm(worker(), &root.0, source, SwmmOptions::default(), TIMEOUT).unwrap();
    assert_eq!(
        run.execution.status,
        ExecutionStatus::Success,
        "{:?} {:?}",
        run.response.as_ref().map(|r| r.error.clone()),
        fs::read_to_string(run.directory.join("model.rpt")).ok()
    );
    assert!(!is_running(run.execution.pid).unwrap());
    run.output.expect("SWMM output")
}

#[test]
fn official_swmm_example1_benchmark_matches_usepa_reference() {
    let root = Root::new("example1");
    let out = run_swmm_ok(&root, &fixture("0a4", "Example1.inp"));
    let f = &out.facts;
    let m = &out.manifest;

    assert_eq!(m.engine_name, Engine::Swmm);
    assert_eq!(f.length_unit, "ft");
    assert_eq!(f.flow_unit, "CFS");
    assert_eq!(f.velocity_unit, "ft/s");
    assert_eq!(f.node_ids.len(), 14);
    assert_eq!(f.node_ids[1], "10");
    assert_eq!(f.links.len(), 13);
    assert_eq!(f.report_periods, 36);
    assert_eq!(f.report_step_seconds, 3600);
    assert_eq!(m.simulation_key, m.key().unwrap());

    let Balance::Measured(runoff) = f.continuity.runoff_err else {
        panic!("runoff_err not measured: {:?}", f.continuity)
    };
    let Balance::Measured(flow) = f.continuity.flow_err else {
        panic!("flow_err not measured: {:?}", f.continuity)
    };
    let Balance::Measured(qual) = f.continuity.qual_err else {
        panic!("qual_err not measured: {:?}", f.continuity)
    };

    let report_flow = f.report.flow.as_ref().expect("report peak flow");
    let report_velocity = f.report.velocity.as_ref().expect("report peak velocity");
    let report_depth = f
        .report
        .relative_water_depth
        .as_ref()
        .expect("report peak water depth");
    let report_area = f
        .report
        .wetted_area_ratio
        .as_ref()
        .expect("report peak wetted area");
    let report_node = f
        .report
        .node_depth
        .as_ref()
        .expect("report peak node depth");

    let internal_flow = f.internal.flow.as_ref().expect("internal peak flow");
    let internal_velocity = f
        .internal
        .velocity
        .as_ref()
        .expect("internal peak velocity");
    let internal_depth = f
        .internal
        .relative_water_depth
        .as_ref()
        .expect("internal peak water depth");
    let internal_area = f
        .internal
        .wetted_area_ratio
        .as_ref()
        .expect("internal peak wetted area");
    let internal_node = f
        .internal
        .node_depth
        .as_ref()
        .expect("internal peak node depth");

    for (name, value) in [
        ("report flow", report_flow.value),
        ("report velocity", report_velocity.value),
        ("report water depth", report_depth.value),
        ("report wetted area", report_area.value),
        ("report node depth", report_node.value),
        ("internal flow", internal_flow.value),
        ("internal velocity", internal_velocity.value),
        ("internal water depth", internal_depth.value),
        ("internal wetted area", internal_area.value),
        ("internal node depth", internal_node.value),
    ] {
        assert!(value.is_finite(), "{name} is not finite: {value}");
    }
    // USEPA Example 1 reports an effective hydrograph response; the reference
    // output peak is 4.63 cfs and the peak conduit velocity is 5.89 ft/s, with
    // the surcharged pipe reaching a full relative depth.
    assert!(report_flow.value >= 4.63, "peak flow {}", report_flow.value);
    assert!(
        report_velocity.value >= 5.89,
        "peak velocity {}",
        report_velocity.value
    );
    assert!(
        (report_depth.value - 1.0).abs() < 0.01,
        "peak relative depth {}",
        report_depth.value
    );
    assert!(report_area.value > 0. && report_area.value <= 1.0 + 1e-9);
    assert!(report_node.value > 0.);
    assert!(internal_flow.value >= report_flow.value);
    assert!(internal_velocity.value >= report_velocity.value);
    assert!(internal_depth.value > 0. && internal_depth.value <= 1.0 + 1e-9);

    eprintln!(
        "Example1 continuity: runoff={runoff}%, flow={flow}%, qual={qual}%; \
         report peaks: flow={:.6} cfs @ {}s, velocity={:.6} ft/s @ {}s, h/D={:.6} @ {}, A/Afull={:.6}; \
         internal peaks: flow={:.6} cfs @ {}s, velocity={:.6} ft/s @ {}s, h/D={:.6} @ {}",
        report_flow.value,
        report_flow.time_seconds,
        report_velocity.value,
        report_velocity.time_seconds,
        report_depth.value,
        report_depth.id,
        report_area.value,
        internal_flow.value,
        internal_flow.time_seconds,
        internal_velocity.value,
        internal_velocity.time_seconds,
        internal_depth.value,
        internal_depth.id,
    );
}

#[test]
fn end_to_end_patch_to_solve_epanet_and_swmm() {
    // EPANET: low.inp pipe P starts at K9 DN80 (80). Upgrade two catalogue
    // steps to DN150, applied via preview + apply_preview.
    let root = Root::new("patch-epanet");
    let raw = fs::read_to_string(fixture("0a2", "low.inp")).unwrap();
    let doc = InpDocument::parse(&raw).unwrap();
    let catalog = PipeCatalog::default();
    let plan = PatchPlan {
        operations: vec![PatchOperation::UpgradeDiameter {
            selector: ElementSelector::ByIds(vec!["P".into()]),
            series: K9.into(),
            step: 2,
            use_inner_diameter: false,
            update_roughness: false,
        }],
    };
    let preview = preview_patch(&doc, &plan, &catalog).unwrap();
    assert_eq!(preview.resolved_element_ids, vec!["P"]);
    assert_eq!(preview.diffs.len(), 1);
    assert_eq!(preview.diffs[0].old_raw, "80");
    assert_eq!(preview.diffs[0].new_raw, "150");
    let patched = apply_preview(&doc, &plan, &catalog, &preview).unwrap();
    let expected = raw.replacen("1000 80 100", "1000 150 100", 1);
    assert_eq!(
        patched.as_str().as_bytes(),
        expected.as_bytes(),
        "EPANET patch must change only the target diameter field"
    );

    let original_path = root.0.join("low.inp");
    let patched_path = root.0.join("low-k9-dn150.inp");
    fs::write(&original_path, &raw).unwrap();
    fs::write(&patched_path, patched.as_str()).unwrap();
    let before = run_epanet_ok(&root, &original_path);
    let after = run_epanet_ok(&root, &patched_path);
    assert_ne!(
        before.manifest.simulation_key, after.manifest.simulation_key,
        "EPANET simulation key must change after a diameter patch"
    );
    let p0 = before.facts.internal.minimum_pressure.value;
    let p1 = after.facts.internal.minimum_pressure.value;
    let v0 = before.facts.internal.maximum_velocity.value;
    let v1 = after.facts.internal.maximum_velocity.value;
    assert!(p1 > p0 + 50.0, "pressure {p0} -> {p1}");
    assert!(v1 < v0 * 0.5, "velocity {v0} -> {v1}");
    eprintln!(
        "EPANET patch P DN80->DN150: pressure {p0:.6} -> {p1:.6} m, velocity {v0:.6} -> {v1:.6} m/s"
    );

    // SWMM: partial.inp conduit ROUND starts at 1.0 m (RC-II DN1000). Upgrade
    // one catalogue step to DN1200 (1.2 m).
    let root = Root::new("patch-swmm");
    let raw = fs::read_to_string(fixture("0a3", "partial.inp")).unwrap();
    let doc = InpDocument::parse(&raw).unwrap();
    let plan = PatchPlan {
        operations: vec![PatchOperation::UpgradeDiameter {
            selector: ElementSelector::ByIds(vec!["ROUND".into()]),
            series: RC_II.into(),
            step: 1,
            use_inner_diameter: true,
            update_roughness: false,
        }],
    };
    let preview = preview_patch(&doc, &plan, &catalog).unwrap();
    assert_eq!(preview.resolved_element_ids, vec!["ROUND"]);
    assert_eq!(preview.diffs.len(), 1);
    assert_eq!(preview.diffs[0].old_raw, "1");
    assert_eq!(preview.diffs[0].new_raw, "1.2");
    let patched = apply_preview(&doc, &plan, &catalog, &preview).unwrap();
    let expected = raw.replacen("ROUND CIRCULAR 1 0 0 0 1", "ROUND CIRCULAR 1.2 0 0 0 1", 1);
    assert_eq!(
        patched.as_str().as_bytes(),
        expected.as_bytes(),
        "SWMM patch must change only the target diameter field"
    );

    let original_path = root.0.join("partial.inp");
    let patched_path = root.0.join("partial-rc2-dn1200.inp");
    fs::write(&original_path, &raw).unwrap();
    fs::write(&patched_path, patched.as_str()).unwrap();
    let before = run_swmm_ok(&root, &original_path);
    let after = run_swmm_ok(&root, &patched_path);
    assert_ne!(
        before.manifest.simulation_key, after.manifest.simulation_key,
        "SWMM simulation key must change after a diameter patch"
    );
    let d0 = before
        .facts
        .report
        .relative_water_depth
        .as_ref()
        .unwrap()
        .value;
    let d1 = after
        .facts
        .report
        .relative_water_depth
        .as_ref()
        .unwrap()
        .value;
    let a0 = before
        .facts
        .report
        .wetted_area_ratio
        .as_ref()
        .unwrap()
        .value;
    let a1 = after.facts.report.wetted_area_ratio.as_ref().unwrap().value;
    assert!(d1 < d0 - 0.05, "relative depth {d0} -> {d1}");
    assert!(a1 < a0 - 0.05, "wetted area ratio {a0} -> {a1}");
    assert!(a0 > d0, "A/Afull {a0} must exceed h/D {d0}");
    assert!(a1 > d1, "A/Afull {a1} must exceed h/D {d1}");
    eprintln!("SWMM patch ROUND 1.0->1.2 m: h/D {d0:.6} -> {d1:.6}, A/Afull {a0:.6} -> {a1:.6}");
}

fn assert_flow_roundtrip_epanet(unit: EpanetFlowUnit) {
    for value in [0.5, 1.0, 10.0, 123.45] {
        let si = unit.flow_to_si(value);
        let back = unit.flow_from_si(si);
        assert!((back - value).abs() <= 1e-12 * value.abs().max(1.0));
        let length = unit.length_to_si(value);
        let length_back = unit.length_from_si(length);
        assert!((length_back - value).abs() <= 1e-12 * value.abs().max(1.0));
        let pressure = unit.pressure_to_si(value);
        let pressure_back = unit.pressure_from_si(pressure);
        assert!((pressure_back - value).abs() <= 1e-12 * value.abs().max(1.0));
    }
}

fn assert_flow_roundtrip_swmm(unit: SwmmFlowUnit) {
    for value in [0.5, 1.0, 10.0, 123.45] {
        let si = unit.flow_to_si(value);
        let back = unit.flow_from_si(si);
        assert!((back - value).abs() <= 1e-12 * value.abs().max(1.0));
        let diameter = unit.diameter_to_si(value);
        let diameter_back = unit.diameter_from_si(diameter);
        assert!((diameter_back - value).abs() <= 1e-12 * value.abs().max(1.0));
    }
}

#[test]
fn unit_conversion_end_to_end_us_and_si() {
    // EPANET US: Net1.inp uses GPM / Psi / ft/s.
    let root = Root::new("units-epanet-us");
    let net = run_epanet_ok(&root, &fixture("0a2", "Net1.inp"));
    let f = &net.facts;
    assert_eq!(f.flow_unit, EpanetFlowUnit::GPM);
    assert_eq!(f.pressure_unit, PressureUnit::Psi);
    assert_eq!(f.velocity_unit, "ft/s");
    assert_eq!(f.flow_unit.system(), UnitSystem::UsCustomary);
    assert_eq!(f.flow_unit.system().length_m(), FOOT_M);
    assert_eq!(f.flow_unit.pressure_unit(), PressureUnit::Psi);
    assert_flow_roundtrip_epanet(f.flow_unit);
    // End-to-end value conversion roundtrip from the solved pressure.
    let p = f.internal.minimum_pressure.value;
    assert!((f.flow_unit.pressure_from_si(f.flow_unit.pressure_to_si(p)) - p).abs() < 1e-9);

    // EPANET SI: low.inp uses LPS / Meters / m/s.
    let root = Root::new("units-epanet-si");
    let low = run_epanet_ok(&root, &fixture("0a2", "low.inp"));
    let f = &low.facts;
    assert_eq!(f.flow_unit, EpanetFlowUnit::LPS);
    assert_eq!(f.pressure_unit, PressureUnit::Meters);
    assert_eq!(f.velocity_unit, "m/s");
    assert_eq!(f.flow_unit.system(), UnitSystem::Si);
    assert_eq!(f.flow_unit.system().length_m(), 1.0);
    assert_eq!(f.flow_unit.pressure_unit(), PressureUnit::Meters);
    assert_flow_roundtrip_epanet(f.flow_unit);

    // SWMM US: Example1.inp uses CFS / ft / ft/s.
    let root = Root::new("units-swmm-us");
    let example = run_swmm_ok(&root, &fixture("0a4", "Example1.inp"));
    let f = &example.facts;
    assert_eq!(f.length_unit, "ft");
    assert_eq!(f.flow_unit, "CFS");
    assert_eq!(f.velocity_unit, "ft/s");
    let cfs: SwmmFlowUnit = "CFS".parse().unwrap();
    assert_eq!(cfs, SwmmFlowUnit::CFS);
    assert_eq!(cfs.system(), UnitSystem::UsCustomary);
    assert_eq!(cfs.system().length_m(), FOOT_M);
    assert_flow_roundtrip_swmm(cfs);

    // SWMM SI: partial.inp uses CMS / m / m/s.
    let root = Root::new("units-swmm-si");
    let partial = run_swmm_ok(&root, &fixture("0a3", "partial.inp"));
    let f = &partial.facts;
    assert_eq!(f.length_unit, "m");
    assert_eq!(f.flow_unit, "CMS");
    assert_eq!(f.velocity_unit, "m/s");
    let cms: SwmmFlowUnit = "CMS".parse().unwrap();
    assert_eq!(cms, SwmmFlowUnit::CMS);
    assert_eq!(cms.system(), UnitSystem::Si);
    assert_eq!(cms.system().length_m(), 1.0);
    assert_flow_roundtrip_swmm(cms);

    // Cross-system roundtrip through SI keeps the physical flow unchanged.
    let q_cfs = SwmmFlowUnit::CFS.flow_to_si(4.63);
    let q_cms = SwmmFlowUnit::CMS.flow_from_si(q_cfs);
    assert!((SwmmFlowUnit::CMS.flow_to_si(q_cms).0 - q_cfs.0).abs() < 1e-12);
    let q_gpm = EpanetFlowUnit::GPM.flow_to_si(100.);
    let q_lps = EpanetFlowUnit::LPS.flow_from_si(q_gpm);
    assert!((EpanetFlowUnit::LPS.flow_to_si(q_lps).0 - q_gpm.0).abs() < 1e-12);
    eprintln!("units: GPM->LPS 100 -> {q_lps:.6}, CFS->CMS 4.63 -> {q_cms:.6}; 1 ft = {FOOT_M} m");
}

/// Job-object termination completes asynchronously on Windows; confirm the PID
/// is gone within a bounded grace period instead of sampling one instant.
fn assert_exited(pid: u32) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while is_running(pid).unwrap() {
        assert!(
            std::time::Instant::now() < deadline,
            "PID {pid} survived 5s after job termination"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn crash_isolation_kills_descendants_and_handles_partial_response() {
    let root = Root::new("crash");
    let exec = run_worker(
        worker(),
        &root.0,
        &[
            "test-crash",
            "--spawn-child",
            "--child-pid-file",
            "child.pid",
        ],
        TIMEOUT,
    )
    .unwrap();
    assert_eq!(exec.status, ExecutionStatus::Failed);
    assert_eq!(exec.exit_code, 42);
    assert!(!is_running(exec.pid).unwrap());
    let child: u32 = fs::read_to_string(root.0.join("child.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert_ne!(child, exec.pid);
    assert_exited(child);

    let partial = Root::new("crash-partial");
    let exec = run_worker(
        worker(),
        &partial.0,
        &[
            "test-crash",
            "--spawn-child",
            "--child-pid-file",
            "child.pid",
            "--partial-response",
        ],
        TIMEOUT,
    )
    .unwrap();
    assert_eq!(exec.status, ExecutionStatus::Failed);
    assert_eq!(exec.exit_code, 42);
    assert!(!is_running(exec.pid).unwrap());
    let child: u32 = fs::read_to_string(partial.0.join("child.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert_ne!(child, exec.pid);
    assert_exited(child);

    let response = partial.0.join("response.json");
    assert!(response.is_file(), "partial response.json must exist");
    let bytes = fs::read(&response).unwrap();
    assert_eq!(bytes, b"{\"status\":");
    assert!(
        serde_json::from_slice::<Response>(&bytes).is_err(),
        "truncated response.json must not parse"
    );
    eprintln!(
        "crash isolation: worker {} and child {child} exited, partial response kept",
        exec.pid
    );
}

#[test]
fn compare_epanet_with_external_dependency_succeeds() {
    let root = Root::new("compare-ext");
    let raw = fs::read_to_string(fixture("0a2", "low.inp")).unwrap();
    let with_backdrop = raw.replacen("[END]", "[BACKDROP]\nFILE \"bg.bmp\"\n[END]", 1);
    assert_ne!(with_backdrop, raw, "backdrop section must be inserted");
    let source = root.0.join("low-backdrop.inp");
    fs::write(&source, &with_backdrop).unwrap();
    fs::write(root.0.join("bg.bmp"), b"BM\x00\x01hydro backdrop fixture").unwrap();

    let pair = compare_epanet(worker(), &root.0, &source, PDA, TIMEOUT).unwrap();
    assert_eq!(
        pair.dda.execution.status,
        ExecutionStatus::Success,
        "{:?}",
        pair.dda.response.as_ref().map(|r| r.error.clone())
    );
    assert_eq!(
        pair.pda.execution.status,
        ExecutionStatus::Success,
        "{:?}",
        pair.pda.response.as_ref().map(|r| r.error.clone())
    );
    let a = pair.dda.output.unwrap();
    let b = pair.pda.output.unwrap();
    assert_eq!(a.manifest.model_hash, b.manifest.model_hash);
    assert_eq!(
        a.manifest.external_dependencies,
        b.manifest.external_dependencies
    );
    assert_eq!(a.manifest.external_dependencies.len(), 1);
    assert_eq!(a.manifest.external_dependencies[0].section, "BACKDROP");
    assert_eq!(a.manifest.external_dependencies[0].original_path, "bg.bmp");
    assert_eq!(
        a.manifest.external_dependencies[0].sandbox_path,
        "deps/dep_001.dat"
    );
    assert_eq!(
        fs::read(pair.pda.directory.join("deps/dep_001.dat")).unwrap(),
        b"BM\x00\x01hydro backdrop fixture"
    );

    let comparison_path = pair.pda.directory.join("comparison.json");
    assert!(comparison_path.is_file(), "comparison.json must exist");
    let parsed: serde_json::Value =
        serde_json::from_slice(&fs::read(&comparison_path).unwrap()).unwrap();
    let rows = parsed.as_array().expect("comparison.json must be an array");
    assert_eq!(rows.len(), pair.comparison.len());
    assert!(!rows.is_empty(), "comparison must contain a period");
    eprintln!(
        "compare_epanet with BACKDROP bg.bmp: {} period(s), dependency hash {}",
        rows.len(),
        a.manifest.external_dependencies[0].hash
    );
}
