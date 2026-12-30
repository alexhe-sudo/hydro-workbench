use crate::{
    Execution,
    job::run_worker_cancellable_with_quota,
    protocol::{Dependency, Engine, Manifest, Request, Response, hash},
};
use hydro_domain::facts::ExecutionStatus;
use std::{
    fs,
    io::{self, Error, ErrorKind},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Clone, PartialEq)]
pub struct PreparedSimulation {
    pub source_model_hash: String,
    pub materialized_model_hash: String,
    pub external_dependencies: Vec<Dependency>,
    pub output_plan: OutputPlan,
    pub estimated_output_bytes: u64,
}

impl Eq for PreparedSimulation {}

#[derive(Debug)]
pub struct Run<F> {
    pub directory: PathBuf,
    pub execution: Execution,
    /// May be absent after timeout or native crash.
    pub response: Option<Response>,
    pub output: Option<Output<F>>,
}

#[derive(Debug)]
pub struct Output<F> {
    pub facts: F,
    pub manifest: Manifest,
}

/// Removes a freshly created sandbox if preparation fails before the worker
/// starts, so no half-materialized directory is left behind.
struct SandboxGuard {
    directory: PathBuf,
    armed: bool,
}

impl SandboxGuard {
    fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            armed: true,
        }
    }
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for SandboxGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_dir_all(&self.directory);
        }
    }
}

fn sandbox(root: &Path, engine: Engine) -> io::Result<PathBuf> {
    fs::create_dir_all(root)?;
    let root = fs::canonicalize(root)?;
    if !root.as_os_str().as_encoded_bytes().is_ascii() {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "use an ASCII sandbox root",
        ));
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(Error::other)?
        .as_nanos();
    for i in 0..1000 {
        let dir = root.join(format!("{engine:?}-{}-{stamp}-{i}", std::process::id()));
        match fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(ErrorKind::AlreadyExists.into())
}

fn read<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<T> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

/// A truncated or corrupt response left by a failed worker is treated as absent.
fn response_or_none(path: &Path) -> Option<Response> {
    if path.is_file() {
        read::<Response>(path).ok()
    } else {
        None
    }
}

use crate::plan::{estimate, group, invalid, report_group, timing};
use hydro_domain::{
    inp::{FileAccess, InpDocument},
    output_plan::{ElementSelection, OutputPlan},
};

fn apply_plan(doc: &mut InpDocument, engine: Engine, plan: &OutputPlan) -> io::Result<()> {
    let (_, old) = timing(doc, engine)?;
    let dt = plan.report_interval.0;
    if !dt.is_finite() || dt.fract() != 0. || dt < 1. || dt > i32::MAX as f64 {
        return Err(invalid("expected whole seconds"));
    }
    if dt != old {
        let n = dt as u32;
        let time = format!("{}:{:02}:{:02}", n / 3600, n / 60 % 60, n % 60);
        match engine {
            Engine::Swmm => doc.set_option("REPORT_STEP", &time),
            Engine::Epanet => doc.upsert_option("TIMES", "REPORT TIMESTEP", &time),
        }
        .map_err(invalid)?;
    }
    if engine == Engine::Epanet {
        if !matches!(plan.selection, ElementSelection::All) {
            return Err(invalid("EPANET binary output requires All"));
        }
        return Ok(());
    }
    let keys = ["SUBCATCHMENTS", "NODES", "LINKS"];
    let mut report = String::from("[REPORT]\n");
    match &plan.selection {
        ElementSelection::All => {
            for key in keys {
                report.push_str(&format!("{key} ALL\n"))
            }
        }
        ElementSelection::Ids(ids) => {
            let mut requested = std::collections::BTreeMap::new();
            for id in ids {
                requested.insert(id.to_ascii_uppercase(), false);
            }
            let mut groups = [false; 3];
            for r in doc.lines().iter().filter(|r| r.is_data()) {
                if let Some(g) = group(&r.section, engine) {
                    let id = r.field(0).unwrap();
                    if let Some(found) = requested.get_mut(&id.to_ascii_uppercase()) {
                        if ["NONE", "ALL"].iter().any(|s| s.eq_ignore_ascii_case(id))
                            || id.contains(['"', ';'])
                            || id.chars().any(char::is_whitespace)
                        {
                            return Err(invalid("ambiguous SWMM report ID"));
                        }
                        *found = true;
                        groups[g] = true;
                        report.push_str(&format!("{} {id}\n", keys[g]));
                    }
                }
            }
            if requested.values().any(|v| !*v) {
                return Err(invalid("unknown report ID"));
            }
            for (g, key) in keys.iter().enumerate() {
                if !groups[g] {
                    report.push_str(&format!("{key} NONE\n"));
                }
            }
        }
    }
    // Retain comments and every unrelated line. Comment out old selection
    // rows, since repeated SOME rows are additive in the native parser.
    let mut text = doc.to_inp_string();
    for row in doc
        .lines()
        .iter()
        .rev()
        .filter(|row| report_group(row).is_some())
    {
        text.insert(row.span.start, ';');
    }
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&report);
    *doc = InpDocument::parse(&text).map_err(invalid)?;
    Ok(())
}

fn materialize_into(
    doc: &mut InpDocument,
    source: &Path,
    dependencies: &mut Vec<Dependency>,
    engine: Engine,
    mut write_file: impl FnMut(&str, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let refs = doc.external_file_refs();
    if engine == Engine::Swmm && doc.rows("FILES").any(|r| !r.is(0, "USE")) {
        return Err(invalid("external write forbidden in [FILES]"));
    }
    for r in refs {
        if r.access == FileAccess::Write {
            // Preserve the EPANET EN_open failure/response contract (patch 03).
            if engine == Engine::Epanet && matches!(r.section.as_str(), "OPTIONS" | "REPORT") {
                continue;
            }
            return Err(invalid(format!(
                "external write forbidden at line {}",
                r.locator.line
            )));
        }
        let path = Path::new(&r.path);
        if r.path.starts_with(['\\', '/'])
            || path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
            || r.path
                .split(['\\', '/'])
                .any(|x| x == crate::PROTECTED_PRIVATE_DIR)
        {
            return Err(invalid("invalid external dependency path"));
        }
        let origin = fs::canonicalize(
            source
                .parent()
                .ok_or_else(|| invalid("missing model directory"))?
                .join(path),
        )?;
        if !origin.is_file()
            || origin
                .components()
                .any(|c| c.as_os_str() == crate::PROTECTED_PRIVATE_DIR)
        {
            return Err(invalid("expected a local data file"));
        }
        let data = fs::read(origin)?;
        let index = dependencies.len() + 1;
        let name = format!("deps/dep_{index:03}.dat");
        write_file(&name, &data)?;
        doc.replace_token(r.locator.line, r.column, &name)
            .map_err(invalid)?;
        dependencies.push(Dependency {
            section: r.section,
            line: r.locator.line,
            original_path: r.path,
            sandbox_path: name,
            access: r.access,
            hash: hash(&data),
        });
    }
    Ok(())
}

#[cfg(test)]
fn materialize(
    doc: &mut InpDocument,
    source: &Path,
    dir: &Path,
    request: &mut Request,
) -> io::Result<()> {
    materialize_into(
        doc,
        source,
        &mut request.external_dependencies,
        request.engine,
        |name, data| {
            let path = dir.join(name);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(path, data)
        },
    )
}

struct PreparedRun {
    prepared: PreparedSimulation,
    doc: InpDocument,
    dependency_files: Vec<(String, Vec<u8>)>,
}

fn prepare_internal(source: &Path, request: &Request) -> io::Result<PreparedRun> {
    let input = fs::read_to_string(source)?;
    let mut doc = InpDocument::parse(&input).map_err(invalid)?;
    let engine = request.engine;
    if let Some(n) = request.threads
        && !(1..=64).contains(&n)
    {
        return Err(invalid("threads must be 1..=64"));
    }
    // Estimate before opening dependencies, creating a directory or launching.
    let mut prepared = doc.clone();
    if let Some(plan) = &request.output_plan {
        apply_plan(&mut prepared, engine, plan)?
    }
    let (plan, bytes) = estimate(
        &prepared,
        engine,
        request.output_plan.clone(),
        request.max_output_bytes,
    )?;
    let mut dependencies = request.external_dependencies.clone();
    let mut dependency_files = Vec::new();
    materialize_into(&mut doc, source, &mut dependencies, engine, |name, data| {
        dependency_files.push((name.to_owned(), data.to_vec()));
        Ok(())
    })?;
    if request.output_plan.is_some() {
        apply_plan(&mut doc, engine, &plan)?
    }
    let source_model_hash = hash(input.as_bytes());
    let materialized_model_hash = hash(doc.as_str().as_bytes());
    Ok(PreparedRun {
        prepared: PreparedSimulation {
            source_model_hash,
            materialized_model_hash,
            external_dependencies: dependencies,
            output_plan: plan,
            estimated_output_bytes: bytes,
        },
        doc,
        dependency_files,
    })
}

/// Precomputes every solver input fingerprint without touching disk or spawning a worker.
pub fn prepare_simulation(source: &Path, request: &Request) -> io::Result<PreparedSimulation> {
    Ok(prepare_internal(source, request)?.prepared)
}

pub fn run<F: serde::de::DeserializeOwned>(
    worker: &Path,
    root: &Path,
    source: &Path,
    request: Request,
    timeout: Duration,
) -> io::Result<Run<F>> {
    run_cancellable(worker, root, source, request, timeout, None)
}

pub fn run_cancellable<F: serde::de::DeserializeOwned>(
    worker: &Path,
    root: &Path,
    source: &Path,
    mut request: Request,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
) -> io::Result<Run<F>> {
    let PreparedRun {
        prepared,
        doc,
        dependency_files,
    } = prepare_internal(source, &request)?;
    let PreparedSimulation {
        source_model_hash,
        materialized_model_hash,
        external_dependencies,
        output_plan: plan,
        estimated_output_bytes: bytes,
    } = prepared;
    let engine = request.engine;
    let directory = sandbox(root, engine)?;
    let mut guard = SandboxGuard::new(directory.clone());
    for (name, data) in &dependency_files {
        let path = directory.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, data)?;
    }
    request.external_dependencies = external_dependencies.clone();
    request.output_plan = Some(plan.clone());
    request.source_model_hash = Some(source_model_hash.clone());
    fs::write(directory.join("model.inp"), doc.as_str())?;
    fs::write(
        directory.join("request.json"),
        serde_json::to_vec(&request)?,
    )?;
    if let Some(limit) = request.max_output_bytes {
        crate::quota::ensure_directory_within(&directory, limit, "before launch")?;
    }
    let execution = run_worker_cancellable_with_quota(
        worker,
        &directory,
        &["solve", "request.json"],
        timeout,
        cancel,
        request.max_output_bytes,
    )?;
    guard.disarm();
    let path = directory.join("response.json");
    let (response, output) = match execution.status {
        ExecutionStatus::Success => {
            let response: Response = read(&path)?;
            let manifest: Manifest = read(&directory.join("manifest.json"))?;
            let facts: F = read(&directory.join("facts.json"))?;
            if response.status != ExecutionStatus::Success
                || manifest.engine_name != engine
                || manifest.model_hash != source_model_hash
                || manifest.materialized_model_hash != materialized_model_hash
                || manifest.pda != request.pda
                || manifest.threads_requested != request.threads
                || manifest.external_dependencies != external_dependencies
                || manifest.output_plan != plan
                || manifest.estimated_output_bytes != bytes
                || manifest.key()? != manifest.simulation_key
                || manifest.raw_output_preserved != plan.preserve_raw_output
                || directory.join("model.out").exists() != plan.preserve_raw_output
            {
                return Err(Error::new(
                    ErrorKind::InvalidData,
                    "worker response does not match request",
                ));
            }
            if plan.preserve_raw_output
                && fs::metadata(directory.join("model.out"))?.len() != manifest.raw_output_bytes
            {
                return Err(Error::new(
                    ErrorKind::InvalidData,
                    "worker response does not match request",
                ));
            }
            (Some(response), Some(Output { facts, manifest }))
        }
        ExecutionStatus::Failed => (response_or_none(&path), None),
        _ => (None, None),
    };
    Ok(Run {
        directory,
        execution,
        response,
        output,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn materialization_covers_read_directives_and_preserves_bytes() {
        let root = sandbox(
            std::env::current_exe().unwrap().parent().unwrap(),
            Engine::Swmm,
        )
        .unwrap();
        let origin = root.join("外部 数据（原件）.dat");
        let bytes = b"\x01\xff\r\n";
        fs::write(&origin, bytes).unwrap();
        // Use a drive-qualified path, not the extended-length prefix returned by canonicalize.
        let absolute = origin.to_str().unwrap().trim_start_matches(r"\\?\");
        let model = format!(
            "\u{feff}[FILES]\r\nUSE HOTSTART \"外部 数据（原件）.dat\" ; 保留\r\n[RAINGAGES]\nR INTENSITY 0:05 1 FILE \"{absolute}\" S MM\n[EVAPORATION]\nFILE \"外部 数据（原件）.dat\"\n[TEMPERATURE]\nFILE \"外部 数据（原件）.dat\"\n[TIMESERIES]\nT FILE \"外部 数据（原件）.dat\""
        );
        let mut doc = InpDocument::parse(&model).unwrap();
        let mut request = Request {
            engine: Engine::Swmm,
            ..Default::default()
        };
        materialize(&mut doc, &root.join("test.inp"), &root, &mut request).unwrap();
        assert_eq!(request.external_dependencies.len(), 5);
        let mut restored = doc.to_inp_string();
        for d in &request.external_dependencies {
            assert!(d.sandbox_path.is_ascii());
            assert_eq!(fs::read(root.join(&d.sandbox_path)).unwrap(), bytes);
            assert_eq!(d.hash, hash(bytes));
            restored = restored.replace(&d.sandbox_path, &d.original_path);
        }
        assert_eq!(restored, model);
        let private_dir = root.join("60-私密");
        fs::create_dir(&private_dir).unwrap();
        fs::write(private_dir.join("secret.dat"), b"secret").unwrap();
        let mut private_doc =
            InpDocument::parse("[TIMESERIES]\nT FILE \"60-私密/secret.dat\"\n").unwrap();
        let mut private_req = Request {
            engine: Engine::Swmm,
            ..Default::default()
        };
        assert!(
            materialize(
                &mut private_doc,
                &root.join("test.inp"),
                &root,
                &mut private_req
            )
            .is_err()
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn truncated_response_file_is_tolerated_as_none() {
        let path = std::env::temp_dir().join(format!(
            "hydro-scenario-truncated-{}.json",
            std::process::id()
        ));
        fs::write(&path, b"{\"status\":").unwrap();
        assert!(response_or_none(&path).is_none());
        assert!(read::<Response>(&path).is_err());
        fs::remove_file(&path).unwrap();
        assert!(response_or_none(&path).is_none());
    }
}
