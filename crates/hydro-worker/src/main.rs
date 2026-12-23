//! One process, one scenario, one private working directory.
mod epanet;
#[allow(unsafe_code)]
mod ffi;
mod output;
#[path = "../../worker_plan.rs"]
mod plan;
#[path = "../../worker_protocol.rs"]
mod protocol;
mod swmm;

use hydro_domain::facts::ExecutionStatus;
use protocol::{Engine, Manifest, Request, Response, hash};
use std::{
    env,
    fs::{self, File},
    io::Write,
    path::Path,
    process::{Command, ExitCode},
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn write_json(name: &str, data: &impl serde::Serialize) -> Result<()> {
    let tmp = format!("{name}.tmp");
    let mut file = File::create_new(&tmp)?;
    serde_json::to_writer_pretty(&mut file, data)?;
    file.flush()?;
    drop(file);
    if Path::new(name).symlink_metadata().is_ok() {
        return Err(format!("destination already exists: {name}").into());
    }
    fs::rename(&tmp, name)?;
    Ok(())
}

fn regular(path: &str) -> Result<()> {
    use std::os::windows::fs::MetadataExt;

    if fs::symlink_metadata(path)?.file_attributes() & 0x400 != 0 {
        return Err("sandbox reparse point".into());
    }
    Ok(())
}

fn check_inputs(doc: &hydro_domain::inp::InpDocument, request: &Request) -> Result<()> {
    use hydro_domain::inp::FileAccess;

    if request.engine == Engine::Swmm {
        if doc.rows("FILES").any(|r| !r.is(0, "USE"))
            || doc.lines().iter().any(|r| r.span.len() > 1022)
            || doc.as_str().contains(['\0', '\x1a'])
        {
            return Err("unsafe SWMM input or external write".into());
        }
        let refs = doc.external_file_refs();
        if refs.len() != request.external_dependencies.len() {
            return Err("unstaged SWMM dependency".into());
        }
        for (r, d) in refs.iter().zip(&request.external_dependencies) {
            if r.path != d.sandbox_path || r.section != d.section || r.access != FileAccess::Read {
                return Err("invalid staged reference".into());
            }
        }
        for entry in fs::read_dir(".")? {
            let name = entry?.file_name().to_string_lossy().to_ascii_lowercase();
            if name.starts_with("hw-") {
                return Err("pre-existing scratch path".into());
            }
        }
    }
    if Path::new("deps").symlink_metadata().is_ok() {
        regular("deps")?;
        if fs::read_dir("deps")?.count() != request.external_dependencies.len() {
            return Err("unexpected dependency files".into());
        }
    }
    for (i, dep) in request.external_dependencies.iter().enumerate() {
        let name = format!("deps/dep_{:03}.dat", i + 1);
        if dep.access != FileAccess::Read || dep.sandbox_path != name {
            return Err("invalid dependency".into());
        }
        regular(&name)?;
        if hash(&fs::read(name)?) != dep.hash {
            return Err("dependency hash mismatch".into());
        }
    }
    Ok(())
}

fn solve(path: &Path) -> Result<()> {
    let request: Request = serde_json::from_slice(&fs::read(path)?)?;
    regular("model.inp")?;
    let input = fs::read_to_string("model.inp")?;
    let doc = hydro_domain::inp::InpDocument::parse(&input)?;
    check_inputs(&doc, &request)?;
    let materialized_model_hash = hash(input.as_bytes());
    let (output_plan, estimated_output_bytes) = plan::estimate(
        &doc,
        request.engine,
        request.output_plan,
        request.max_output_bytes,
    )?;
    let mut threads_requested = None;
    let mut threads_effective = None;
    let (tag, version, commit, compiler, options, adapter, header) = match request.engine {
        Engine::Epanet => {
            if request.threads.is_some() {
                return Err("threads only applies to SWMM".into());
            }
            let (facts, header) =
                epanet::solve(c"model.inp", c"model.rpt", c"model.out", request.pda)?;
            if f64::from(facts.report_step_seconds) != output_plan.report_interval.0 {
                return Err("EPANET report step mismatch".into());
            }
            write_json("facts.json", &facts)?;
            (
                env!("EP_TAG"),
                ffi::version()?,
                env!("EP_COMMIT"),
                env!("EP_COMPILER"),
                env!("EP_OPTIONS"),
                "OWA v2.2 ENR / half-open series + last value",
                header,
            )
        }
        Engine::Swmm => {
            if request.pda.is_some() {
                return Err("pda only applies to EPANET".into());
            }
            let threads = request.threads.unwrap_or(1);
            let (facts, header) = swmm::solve(threads)?;
            if f64::from(facts.report_step_seconds) != output_plan.report_interval.0 {
                return Err("SWMM report step mismatch".into());
            }
            threads_requested = Some(threads);
            threads_effective = Some(facts.threads_effective);
            write_json("facts.json", &facts)?;
            (
                env!("SWMM_TAG"),
                ffi::swmm::version(),
                env!("SWMM_COMMIT"),
                env!("SWMM_COMPILER"),
                env!("SWMM_OPTIONS"),
                "USEPA v5.2.4 SMO / ID-mapped half-open series",
                header,
            )
        }
    };
    let raw_output_bytes = fs::metadata("model.out")?.len();
    if !output_plan.preserve_raw_output {
        fs::remove_file("model.out")?;
    }
    let mut manifest = Manifest {
        engine_name: request.engine,
        engine_tag: tag.into(),
        engine_runtime_version: version,
        engine_source_commit: commit.into(),
        engine_binary_hash: hash(&fs::read(env::current_exe()?)?),
        compiler_version: compiler.into(),
        build_options: serde_json::from_str(options)?,
        output_format_adapter: adapter.into(),
        output_header_version: header,
        model_hash: request
            .source_model_hash
            .unwrap_or_else(|| materialized_model_hash.clone()),
        materialized_model_hash,
        external_dependencies: request.external_dependencies,
        raw_output_preserved: output_plan.preserve_raw_output,
        raw_output_bytes,
        output_plan,
        estimated_output_bytes,
        threads_requested,
        threads_effective,
        pda: request.pda,
        simulation_key: String::new(),
    };
    manifest.simulation_key = manifest.key()?;
    write_json("manifest.json", &manifest)
}
fn run() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["test-hang", "--child"] => loop {
            std::thread::park()
        },
        ["test-hang", "--spawn-child", "--child-pid-file", path] => {
            let mut child = Command::new(env::current_exe()?)
                .args(["test-hang", "--child"])
                .spawn()?;
            if let Err(e) = fs::write(path, child.id().to_string()) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e.into());
            }
            child.wait()?;
            Err("test child exited unexpectedly".into())
        }
        ["test-crash", "--spawn-child", "--child-pid-file", path]
        | [
            "test-crash",
            "--spawn-child",
            "--child-pid-file",
            path,
            "--partial-response",
        ] => {
            let partial = args.len() == 5;
            let mut child = Command::new(env::current_exe()?)
                .args(["test-hang", "--child"])
                .spawn()?;
            if let Err(e) = fs::write(path, child.id().to_string()) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e.into());
            }
            if partial {
                fs::write("response.json", b"{\"status\":")?;
            }
            std::process::exit(42);
        }
        ["solve", path] | [path] => {
            let path = fs::canonicalize(path)?;
            let dir = path.parent().ok_or("request directory missing")?;
            if !dir.as_os_str().as_encoded_bytes().is_ascii() {
                return Err("worker requires ASCII sandbox".into());
            }
            env::set_current_dir(dir)?;
            let _claim = File::create_new("worker.claim")?;
            if [
                "model.out",
                "model.rpt",
                "facts.json",
                "manifest.json",
                "response.json",
            ]
            .iter()
            .any(|p| Path::new(p).symlink_metadata().is_ok())
            {
                return Err("worker sandbox already used".into());
            }
            let result = solve(&path);
            let response = Response {
                status: if result.is_ok() {
                    ExecutionStatus::Success
                } else {
                    ExecutionStatus::Failed
                },
                error: result.as_ref().err().map(ToString::to_string),
            };
            write_json("response.json", &response)?;
            result
        }
        _ => Err("usage: hydro-worker solve <request.json>".into()),
    }
}
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
