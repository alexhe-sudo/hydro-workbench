#![cfg(windows)]
use hydro_domain::{
    facts::{ExecutionStatus, ExtremeSource, Metric},
    output_plan::{ElementSelection, OutputMode, OutputPlan, RetentionPolicy},
    units::DurationSeconds,
};
use hydro_host::{
    job::{is_running, run_worker},
    protocol::{Balance, Engine, LinkKind, hash},
    swmm::{Output, SwmmOptions, run_swmm},
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

const TIMEOUT: Duration = Duration::from_secs(25);
fn worker() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_hydro-worker"))
}
fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/0a3")
        .join(name)
}
struct Root(PathBuf);
impl Root {
    fn new(case: &str) -> Self {
        let p = worker()
            .parent()
            .unwrap()
            .join(format!("swmm-{case}-{}", std::process::id()));
        fs::create_dir(&p).unwrap();
        Self(p)
    }
    fn run(&self, source: &Path, options: SwmmOptions) -> (PathBuf, Output) {
        let run = run_swmm(worker(), &self.0, source, options, TIMEOUT).unwrap();
        assert_eq!(
            run.execution.status,
            ExecutionStatus::Success,
            "{:?} {:?}",
            run,
            fs::read_to_string(run.directory.join("model.rpt"))
        );
        assert!(!is_running(run.execution.pid).unwrap());
        assert!(run.directory.as_os_str().as_encoded_bytes().is_ascii());
        (run.directory, run.output.unwrap())
    }
}
impl Drop for Root {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            fs::remove_dir_all(&self.0).unwrap()
        }
    }
}

fn plan(ids: &[&str], dt: f64) -> OutputPlan {
    OutputPlan {
        mode: OutputMode::Summary,
        retention: RetentionPolicy::R0,
        metrics: vec![Metric::Flow, Metric::RelativeWaterDepth],
        selection: ElementSelection::Ids(ids.iter().map(|id| id.to_string()).collect()),
        report_interval: DurationSeconds(dt),
        preserve_raw_output: false,
    }
}

#[test]
fn build_identity_unicode_job_limit_and_peak() {
    let root = Root::new("peak");
    let dir = root.0.join("中文 （管网）");
    fs::create_dir(&dir).unwrap();
    let source = dir.join("短脉冲 （原始）.inp");
    fs::copy(fixture("peak.inp"), &source).unwrap();
    let (folder, out) = root.run(&source, SwmmOptions::default());
    let m = out.manifest;
    assert_eq!(m.engine_name, Engine::Swmm);
    assert_eq!(m.engine_tag, "v5.2.4");
    assert_eq!(
        m.engine_source_commit,
        "7952ca837988b1c32f791812eccc9fd64547e093"
    );
    assert_eq!(
        (m.engine_runtime_version, m.output_header_version),
        (52004, 52004)
    );
    assert!(m.compiler_version.starts_with("MSVC "));
    assert_eq!(m.build_options["profile"], "reference");
    assert_eq!(m.build_options["fp"], "/fp:precise");
    assert_eq!(m.build_options["crt"], "/MD");
    assert_eq!(m.engine_binary_hash, hash(&fs::read(worker()).unwrap()));
    assert_eq!(
        (m.threads_requested, m.threads_effective),
        (Some(1), Some(1))
    );
    assert!(
        fs::read_to_string(folder.join("model.inp"))
            .unwrap()
            .contains("THREADS 8")
    );
    assert!(
        fs::read_to_string(folder.join("model.rpt"))
            .unwrap()
            .contains("Number of Threads ........ 1")
    );
    assert_eq!(
        m.raw_output_bytes,
        fs::metadata(folder.join("model.out")).unwrap().len()
    );
    assert!(m.raw_output_preserved && m.raw_output_bytes <= m.estimated_output_bytes);
    let f = out.facts;
    assert_eq!(f.continuity.runoff_err, Balance::NotApplicable);
    assert_eq!(f.continuity.qual_err, Balance::NotApplicable);
    assert!(f.continuity.flooding_loss_million.unwrap() > 0.1);
    assert_eq!(f.internal.source, ExtremeSource::InternalStepPeak);
    assert_eq!(f.report.source, ExtremeSource::ReportStepExtreme);
    let a = f.internal.flow.unwrap();
    let b = f.report.flow.unwrap();
    assert!(a.value > 2.5 && a.value > 1000. * b.value && b.value > 0.);
    assert!(a.time_seconds > 600. && a.time_seconds < 1200.);
    assert_eq!(b.time_seconds, 1200.);
    assert!(f.internal.flooding_rate.as_ref().unwrap().value > 3.);
    assert_eq!(f.report.flooding_rate.as_ref().unwrap().value, 0.);
    assert_eq!(f.links[2].kind, LinkKind::Outlet);
    assert!(f.links[2].conduit.is_none());
    assert_eq!(f.report.wetted_area_ratio.unwrap().id, "PIPE");
    eprintln!(
        "{} THREADS 8 -> {:?}, internal {a:?}, report {b:?}; flood {:?} vs {:?}, {:?}",
        m.compiler_version,
        m.threads_effective,
        f.internal.flooding_rate,
        f.report.flooding_rate,
        f.continuity
    );
}

#[test]
fn circular_segment_geometry() {
    let root = Root::new("circular");
    let (_, output) = root.run(&fixture("partial.inp"), SwmmOptions::default());
    let f = output.facts;
    let g = f.links[0].conduit.as_ref().unwrap();
    assert_eq!(g.section, "CIRCULAR");
    assert!((g.a_full - std::f64::consts::FRAC_PI_4).abs() < 1e-6);
    for x in [f.internal, f.report] {
        let d = x.relative_water_depth.unwrap().value;
        let a = x.wetted_area_ratio.unwrap().value;
        let q = x.flow_capacity_ratio.unwrap().value;
        let theta = 2. * (1. - 2. * d).acos();
        let exact = (theta - theta.sin()) / std::f64::consts::TAU;
        eprintln!(
            "{:?}: h/D={d:.8}, A/Afull={a:.8}, analytic={exact:.8}, |Q|/Qfull={q:.8}",
            x.source
        );
        assert!((d - 0.75).abs() < 0.001 && (a - 0.8045).abs() < 0.001);
        assert!((a - exact).abs() < 0.0003 && a - d > 0.05);
        assert!((q - 2.185 / g.q_full).abs() < 1e-6);
    }
}

#[test]
fn id_mapping_subset_interval_and_retention() {
    let root = Root::new("summary");
    let source = fixture("peak.inp");
    let (dir, out) = root.run(
        &source,
        SwmmOptions {
            output_plan: Some(plan(&["PULSE", "PIPE"], 300.)),
            ..Default::default()
        },
    );
    let f = out.facts;
    assert_eq!(f.report_step_seconds, 300);
    assert_eq!(f.report_node_ids, ["PULSE"]);
    assert_eq!(f.report_link_ids, ["PIPE"]);
    assert!(f.links.len() > 1 && f.node_ids.len() > 1);
    let a = f.report.flow.unwrap();
    assert_eq!((a.id.as_str(), a.index), ("PIPE", 1));
    assert!(a.value > 2.);
    assert_eq!(f.report.node_depth.unwrap().index, 1);
    let d = f.report.relative_water_depth.unwrap().value;
    assert!(d > 0.65 && d <= 1.);
    assert!(!out.manifest.raw_output_preserved && out.manifest.raw_output_bytes > 0);
    assert!(
        !dir.join("model.out").exists()
            && dir.join("model.rpt").is_file()
            && dir.join("facts.json").is_file()
    );
    let (_, out) = root.run(
        &source,
        SwmmOptions {
            output_plan: Some(plan(&["BYPASS"], 600.)),
            ..Default::default()
        },
    );
    assert!(
        out.facts.report.wetted_area_ratio.is_none()
            && out.facts.report.relative_water_depth.is_none()
    );
    assert!(out.facts.report_node_ids.is_empty());
}

#[test]
fn budget_stops_before_launch_and_external_writes_are_denied() {
    let root = Root::new("reject");
    let source = fixture("peak.inp");
    let e = run_swmm(
        &root.0.join("DOES-NOT-EXIST.exe"),
        &root.0,
        &source,
        SwmmOptions {
            max_output_bytes: Some(1),
            ..Default::default()
        },
        TIMEOUT,
    )
    .unwrap_err();
    assert!(e.to_string().contains("max_output_bytes"));
    assert_eq!(fs::read_dir(&root.0).unwrap().count(), 0);
    let bad = root.0.join("bad.inp");
    for directive in [
        "[FILES]\nSAVE ../escape.dat",
        "[FILES]\nSAVE HOTSTART ../escape.dat",
        "[REPORT]\nFILE ../escape.dat",
        "[OPTIONS]\nHYDRAULICS SAVE ../escape.dat",
        "[TIMESERIES]\nXX FILE ../outside.dat",
    ] {
        fs::write(
            &bad,
            format!("{}\n{directive}\n", fs::read_to_string(&source).unwrap()),
        )
        .unwrap();
        assert!(run_swmm(worker(), &root.0, &bad, SwmmOptions::default(), TIMEOUT).is_err());
        assert!(!root.0.join("escape.dat").exists());
    }
    // Bypass the host and use the native singular section spelling.
    let dir = root.0.join("direct");
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join("model.inp"),
        format!(
            "{}\n[FILE]\nSAVE HOTSTART ../escape.dat\n",
            fs::read_to_string(&source).unwrap()
        ),
    )
    .unwrap();
    fs::write(dir.join("request.json"), r#"{"engine":"SWMM"}"#).unwrap();
    let exec = run_worker(worker(), &dir, &["solve", "request.json"], TIMEOUT).unwrap();
    assert_eq!(exec.status, ExecutionStatus::Failed);
    assert!(dir.join("response.json").exists() && !root.0.join("escape.dat").exists());
}

#[test]
fn external_timeseries_changes_key_and_flow_without_touching_source() {
    let root = Root::new("external");
    let source = root.0.join("外部 时序（原件）.inp");
    let name = "边界 （脉冲）.dat";
    let data = root.0.join(name);
    let original = fs::read_to_string(fixture("external.inp"))
        .unwrap()
        .replace('\n', "\r\n");
    fs::write(&source, &original).unwrap();
    fs::copy(fixture(name), &data).unwrap();
    let (folder, a) = root.run(&source, SwmmOptions::default());
    assert_eq!(
        fs::read_to_string(folder.join("model.inp")).unwrap(),
        original.replace(name, "deps/dep_001.dat")
    );
    let dep = &a.manifest.external_dependencies[0];
    assert_eq!(dep.hash, hash(&fs::read(&data).unwrap()));
    assert_eq!(dep.section, "TIMESERIES");
    assert_eq!(dep.original_path, name);
    let (_, again) = root.run(&source, SwmmOptions::default());
    assert_eq!(a.manifest.simulation_key, again.manifest.simulation_key);
    fs::write(
        &data,
        fs::read_to_string(&data)
            .unwrap()
            .replace("00:15 1", "00:15 6"),
    )
    .unwrap();
    let (_, b) = root.run(&source, SwmmOptions::default());
    assert_eq!(fs::read_to_string(source).unwrap(), original);
    assert_eq!(a.manifest.model_hash, b.manifest.model_hash);
    assert_eq!(
        a.manifest.materialized_model_hash,
        b.manifest.materialized_model_hash
    );
    assert_ne!(dep.hash, b.manifest.external_dependencies[0].hash);
    assert_ne!(a.manifest.simulation_key, b.manifest.simulation_key);
    let q1 = a.facts.internal.flow.unwrap().value;
    let q2 = b.facts.internal.flow.unwrap().value;
    assert!(q2 > 2. * q1 && q1 > 0.);
    eprintln!(
        "dependency {} -> {}, key {} -> {}, flow {q1:.8} -> {q2:.8}",
        dep.hash,
        b.manifest.external_dependencies[0].hash,
        a.manifest.simulation_key,
        b.manifest.simulation_key
    );
}

#[test]
fn rainfall_scratch_and_three_module_balance() {
    let root = Root::new("rain");
    let (folder, out) = root.run(&fixture("rain.inp"), SwmmOptions::default());
    let c = out.facts.continuity;
    eprintln!("Rainfall {:?}", c);
    assert!(matches!(c.runoff_err, Balance::Measured(_)));
    assert!(matches!(c.flow_err, Balance::Measured(_)));
    assert!(matches!(c.qual_err, Balance::Measured(_)));
    assert!(out.facts.internal.flow.unwrap().value > 0.1);
    assert_eq!(out.manifest.external_dependencies[0].section, "RAINGAGES");
    assert!(
        !fs::read_dir(folder).unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".tmp"))
    );
}

#[test]
fn quota_on_network_large_enough_for_eight_threads() {
    // SWMM automatically sets NumThreads=1 if links < 4*NumThreads.
    let root = Root::new("quota");
    let mut model = String::from(
        "\u{feff}[OPTIONS]\nFLOW_UNITS CMS\nFLOW_ROUTING DYNWAVE\nTHREADS 8\nEND_TIME 00:15:00\nREPORT_STEP 00:05:00\nROUTING_STEP 5\n",
    );
    for i in 1..=32 {
        model.push_str(&format!("[JUNCTIONS]\nJ{i} 1 2\n[OUTFALLS]\nO{i} 0 FREE NO\n[CONDUITS]\nC{i} J{i} O{i} 100 0.013 0 0\n[XSECTIONS]\nC{i} CIRCULAR 1 0 0 0 1\n[DWF]\nJ{i} FLOW 0.1\n"));
    }
    model.push_str("[REPORT]\nNODES J32\nLINKS C32\n");
    let src = root.0.join("32.inp");
    fs::write(&src, model).unwrap();
    let (_, a) = root.run(&src, SwmmOptions::default());
    let (_, b) = root.run(
        &src,
        SwmmOptions {
            threads: 2,
            ..Default::default()
        },
    );
    assert_eq!(a.facts.links.len(), 32);
    assert_eq!(a.facts.report.flow.unwrap().index, 31);
    assert_eq!(a.manifest.threads_effective, Some(1));
    assert_eq!(b.manifest.threads_effective, Some(2));
    assert_ne!(a.manifest.simulation_key, b.manifest.simulation_key);
    eprintln!("32 links, THREADS 8: quota 1 => 1, quota 2 => 2");
}

#[test]
fn disabled_statistics_and_missing_continuity_do_not_measure_zero() {
    let root = Root::new("statistics");
    let src = root.0.join("switch.inp");
    let text = fs::read_to_string(fixture("peak.inp")).unwrap();
    fs::write(&src, text.replace("CONTINUITY YES", "DISABLED YES")).unwrap();
    let (_, out) = root.run(&src, SwmmOptions::default());
    assert_eq!(out.facts.continuity.flow_err, Balance::Unknown);
    assert!(out.facts.continuity.verification_issue.is_some());
    fs::write(&src, text.replace("CONTINUITY YES", "CONTINUITY NO")).unwrap();
    let run = run_swmm(worker(), &root.0, &src, SwmmOptions::default(), TIMEOUT).unwrap();
    assert_eq!(run.execution.status, ExecutionStatus::Failed);
    assert!(
        run.response
            .unwrap()
            .error
            .unwrap()
            .contains("missing flow continuity")
    );
}

#[test]
fn bad_interface_input_closes_on_failed_start() {
    let root = Root::new("bad-hotstart");
    let source = root.0.join("invalid.inp");
    fs::write(root.0.join("invalid.hsf"), b"invalid data").unwrap();
    let input = fs::read_to_string(fixture("peak.inp")).unwrap();
    fs::write(
        &source,
        format!("{input}\n[FILES]\nUSE HOTSTART invalid.hsf\n"),
    )
    .unwrap();
    let run = run_swmm(worker(), &root.0, &source, SwmmOptions::default(), TIMEOUT).unwrap();
    assert_eq!(run.execution.status, ExecutionStatus::Failed);
    assert_eq!(run.execution.exit_code, 1);
    assert!(run.response.unwrap().error.unwrap().contains("swmm_start"));
    assert!(!run.directory.join("manifest.json").exists());
}

#[test]
fn epanet_plan_retention_and_unified_key() {
    use hydro_host::epanet::run_epanet_with_plan;
    let root = Root::new("epanet");
    let source = fixture("../0a2/Net1.inp");
    let mut p = plan(&[], 1800.);
    p.metrics = vec![Metric::Pressure];
    p.selection = ElementSelection::All;
    let run = run_epanet_with_plan(worker(), &root.0, &source, None, p, None, TIMEOUT).unwrap();
    let out = run.output.unwrap();
    let m = out.manifest;
    assert_eq!(m.engine_name, Engine::Epanet);
    assert_eq!(m.threads_requested, None);
    assert_eq!(m.threads_effective, None);
    assert_ne!(m.materialized_model_hash, m.model_hash);
    assert_eq!(out.facts.report_step_seconds, 1800);
    assert!(!m.raw_output_preserved && !run.directory.join("model.out").exists());
    assert_eq!(m.simulation_key, m.key().unwrap());
}
