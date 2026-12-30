//! Cargo provides the real worker binary here, even on a clean workspace test.
//! The host is only a dev dependency of the worker, never the other way round.
#![cfg(windows)]

use hydro_domain::{
    facts::{ExecutionStatus, ExtremeSource},
    model::DemandModel,
    units::PressureUnit,
};
use hydro_host::{
    epanet::{compare_epanet, run_epanet},
    job::{is_running, run_worker},
    protocol::{PdaConfig, hash},
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
const TIMEOUT: Duration = Duration::from_secs(20);
const PDA: PdaConfig = PdaConfig {
    minimum_pressure: 0.,
    required_pressure: 35.,
    pressure_exponent: 0.5,
    pressure_unit: PressureUnit::Meters,
};

fn worker() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_hydro-worker"))
}
fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/0a2")
        .join(name)
}
struct Temp(PathBuf);
impl Temp {
    fn new(name: &str) -> Self {
        let path = worker()
            .parent()
            .unwrap()
            .join(format!("job-{}-{name}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
fn near(x: f64, y: f64, eps: f64) {
    assert!((x - y).abs() < eps, "{x} != {y}")
}

#[test]
fn unicode_input_ascii_sandbox_and_build_identity() {
    let root = Temp::new("unicode");
    let source = root.0.join("市政 一期（供水）");
    fs::create_dir(&source).unwrap();
    let source = source.join("管网 （原始）.inp");
    fs::copy(fixture("Net1.inp"), &source).unwrap();
    let run = run_epanet(worker(), &root.0, &source, None, TIMEOUT).unwrap();
    assert_eq!(run.execution.status, ExecutionStatus::Success, "{run:?}");
    assert!(!is_running(run.execution.pid).unwrap());
    assert!(run.directory.as_os_str().as_encoded_bytes().is_ascii());
    assert_eq!(
        fs::read(&source).unwrap(),
        fs::read(run.directory.join("model.inp")).unwrap()
    );
    let o = run.output.unwrap();
    assert_eq!(o.facts.report_periods, 25);
    assert_eq!(o.facts.pressure_unit, PressureUnit::Psi);
    assert_eq!(o.facts.velocity_unit, "ft/s");
    near(o.facts.steps[0].junctions[1].pressure, 119.25731, 0.001);
    assert_eq!(o.manifest.engine_runtime_version, 20200);
    assert_eq!(o.manifest.output_header_version, 20012);
    assert_eq!(
        o.manifest.engine_source_commit,
        "4d8d82ddc260fce216af9321fc3d9a4646ac6827"
    );
    assert_eq!(
        o.manifest.engine_binary_hash,
        hash(&fs::read(worker()).unwrap())
    );
    assert!(o.manifest.compiler_version.starts_with("MSVC "));
    assert_eq!(o.manifest.build_options["crt"], "/MD");
    assert_eq!(o.manifest.build_options["BUILD_SHARED_LIBS"], "OFF");
}

#[test]
fn dda_negative_pressure_and_explicit_pda_are_separate_runs() {
    let root = Temp::new("low");
    let pair = compare_epanet(worker(), &root.0, &fixture("low.inp"), PDA, TIMEOUT).unwrap();
    assert_ne!(pair.dda.execution.pid, pair.pda.execution.pid);
    assert_ne!(pair.dda.directory, pair.pda.directory);
    let a = pair.dda.output.unwrap();
    let b = pair.pda.output.unwrap();
    assert_eq!(a.facts.demand_model, DemandModel::Dda);
    assert!(a.manifest.pda.is_none());
    assert_eq!(b.facts.demand_model, DemandModel::Pda);
    assert_eq!(b.manifest.pda, Some(PDA));
    assert!(
        a.facts
            .warnings
            .iter()
            .any(|w| w.contains("EN_runH warning 6"))
    );
    assert!(a.facts.report.minimum_pressure.value < -70.);
    let j = &a.facts.steps[0].junctions[0];
    near(j.pressure, -71.8501, 0.001);
    near(j.demand_deficit, 0., 1e-9);
    let p = &b.facts.steps[0].junctions[0];
    near(p.pressure, 4.95963, 0.01);
    near(
        p.delivered_customer_demand,
        10. * (p.pressure / 35.).sqrt(),
        0.01,
    );
    let c = &pair.comparison[0];
    near(c.dda_customer_demand, 10., 1e-9);
    near(c.pda_deficit, 6.24, 0.01);
    near(c.pda_customer_demand + c.pda_deficit, 10., 1e-9);
    assert!(pair.pda.directory.join("comparison.json").is_file());
}

#[test]
fn emitter_is_separate_from_pattern_scaled_demand_in_both_models() {
    let root = Temp::new("emitter");
    for config in [None, Some(PDA)] {
        let run = run_epanet(worker(), &root.0, &fixture("emitter.inp"), config, TIMEOUT).unwrap();
        let facts = run.output.unwrap().facts;
        assert_eq!(facts.steps.len(), 3);
        for (step, required) in facts.steps.iter().zip([6., 8.4, 9.6]) {
            let j = &step.junctions[0];
            near(j.required_demand, required, 1e-9);
            assert!(j.emitter_flow > 3. && j.delivered_customer_demand < j.total_demand);
            near(j.emitter_flow, 0.7 * j.pressure.sqrt(), 0.001);
            near(
                j.delivered_customer_demand + j.emitter_flow,
                j.total_demand,
                1e-9,
            );
            near(
                j.delivered_customer_demand + j.demand_deficit,
                required,
                1e-9,
            );
            if config.is_some() {
                assert!(j.demand_deficit > 0.8);
                near(
                    j.delivered_customer_demand,
                    required * (j.pressure / 35.).sqrt(),
                    0.001,
                );
            } else {
                near(j.delivered_customer_demand, required, 1e-9)
            }
        }
    }
}

#[test]
fn internal_peak_is_between_report_frames() {
    let root = Temp::new("peak");
    let run = run_epanet(worker(), &root.0, &fixture("peak.inp"), None, TIMEOUT).unwrap();
    let f = run.output.unwrap().facts;
    assert_eq!(f.steps.len(), 5);
    assert_eq!((f.report_periods, f.report_step_seconds), (2, 3600));
    assert_eq!(f.internal.source, ExtremeSource::InternalStepPeak);
    assert_eq!(f.report.source, ExtremeSource::ReportStepExtreme);
    assert_eq!(f.internal.minimum_pressure.time_seconds, 900);
    assert_eq!(f.internal.maximum_velocity.time_seconds, 900);
    near(f.internal.minimum_pressure.value, 32.83, 0.01);
    near(f.report.minimum_pressure.value, 48.68, 0.01);
    near(
        f.internal.maximum_velocity.value,
        4. * f.report.maximum_velocity.value,
        1e-5,
    );
    assert_eq!(f.report.minimum_pressure.time_seconds % 3600, 0);
    assert_eq!(f.report.maximum_velocity.time_seconds % 3600, 0);
}

#[test]
fn invalid_units_missing_parameters_and_external_writes_are_rejected() {
    let root = Temp::new("errors");
    let bad = PdaConfig {
        pressure_unit: PressureUnit::Psi,
        ..PDA
    };
    let run = run_epanet(worker(), &root.0, &fixture("low.inp"), Some(bad), TIMEOUT).unwrap();
    assert_eq!(run.execution.status, ExecutionStatus::Failed);
    assert!(
        run.response
            .unwrap()
            .error
            .unwrap()
            .contains("unit mismatch")
    );
    let missing = serde_json::json!({"pda":{"required_pressure":30.0,"pressure_unit":"Meters"}});
    fs::write(root.0.join("request.json"), missing.to_string()).unwrap();
    fs::copy(fixture("low.inp"), root.0.join("model.inp")).unwrap();
    let exec = run_worker(worker(), &root.0, &["solve", "request.json"], TIMEOUT).unwrap();
    assert_eq!(exec.status, ExecutionStatus::Failed);
    assert!(
        fs::read_to_string(root.0.join("response.json"))
            .unwrap()
            .contains("missing field")
    );
    let original = root.0.join("pda.inp");
    let inp = fs::read_to_string(fixture("low.inp"))
        .unwrap()
        .replace("MODEL DDA", "MODEL PDA");
    fs::write(&original, inp).unwrap();
    let run = run_epanet(worker(), &root.0, &original, None, TIMEOUT).unwrap();
    assert_eq!(run.execution.status, ExecutionStatus::Failed);
    assert!(run.response.unwrap().error.unwrap().contains("PdaConfig"));
    let source = root.0.join("external.inp");
    for option in [
        "[REPORT]\n FILE ../escape.txt",
        "[OPTIONS]\n HYDRAULICS SAVE ../escape.txt",
    ] {
        fs::write(
            &source,
            fs::read_to_string(fixture("low.inp"))
                .unwrap()
                .replace("[END]", option),
        )
        .unwrap();
        let run = run_epanet(worker(), &root.0, &source, None, TIMEOUT).unwrap();
        assert_eq!(run.execution.status, ExecutionStatus::Failed);
        assert!(run.response.unwrap().error.unwrap().contains("EN_open"));
        assert!(!root.0.join("escape.txt").exists());
    }
}

#[test]
fn timeout_kills_worker_and_spawned_child() {
    let root = Temp::new("timeout");
    // Keep the timeout generous enough for cold worker+child startup under
    // parallel test load while still proving the timeout path kills the tree.
    let exec = run_worker(
        worker(),
        &root.0,
        &[
            "test-hang",
            "--spawn-child",
            "--child-pid-file",
            "child pid.txt",
        ],
        Duration::from_secs(5),
    )
    .unwrap();
    assert_eq!(exec.status, ExecutionStatus::TimedOut);
    let child: u32 = fs::read_to_string(root.0.join("child pid.txt"))
        .unwrap()
        .parse()
        .unwrap();
    assert_ne!(child, exec.pid);
    for pid in [exec.pid, child] {
        assert!(!is_running(pid).unwrap(), "PID {pid} survived");
    }
    eprintln!("TimedOut: worker {} and child {child} exited", exec.pid);
}
