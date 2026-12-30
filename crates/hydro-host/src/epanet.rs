use crate::{
    protocol::{Engine, Facts, PdaConfig, Request},
    scenario,
};
use hydro_domain::output_plan::OutputPlan;
use std::{
    fs,
    io::{self, Error, ErrorKind},
    path::Path,
    sync::atomic::AtomicBool,
    time::Duration,
};

pub type Run = scenario::Run<Facts>;
pub type Output = scenario::Output<Facts>;

/// Materialize input bytes once. Only constant ASCII names reach the C runtime.
/// Caller selects a trusted local ASCII root and owns the retained artifacts.
pub fn run_epanet(
    worker: &Path,
    root: &Path,
    source: &Path,
    pda: Option<PdaConfig>,
    timeout: Duration,
) -> io::Result<Run> {
    scenario::run(
        worker,
        root,
        source,
        Request {
            engine: Engine::Epanet,
            pda,
            ..Default::default()
        },
        timeout,
    )
}

pub fn run_epanet_with_plan(
    worker: &Path,
    root: &Path,
    source: &Path,
    pda: Option<PdaConfig>,
    plan: OutputPlan,
    max_output_bytes: Option<u64>,
    timeout: Duration,
) -> io::Result<Run> {
    scenario::run(
        worker,
        root,
        source,
        Request {
            engine: Engine::Epanet,
            pda,
            output_plan: Some(plan),
            max_output_bytes,
            ..Default::default()
        },
        timeout,
    )
}

pub fn run_epanet_cancellable(
    worker: &Path,
    root: &Path,
    source: &Path,
    pda: Option<PdaConfig>,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
) -> io::Result<Run> {
    run_epanet_cancellable_with_budget(worker, root, source, pda, None, timeout, cancel)
}

#[allow(clippy::too_many_arguments)]
pub fn run_epanet_cancellable_with_budget(
    worker: &Path,
    root: &Path,
    source: &Path,
    pda: Option<PdaConfig>,
    max_output_bytes: Option<u64>,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
) -> io::Result<Run> {
    scenario::run_cancellable(
        worker,
        root,
        source,
        Request {
            engine: Engine::Epanet,
            pda,
            max_output_bytes,
            ..Default::default()
        },
        timeout,
        cancel,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn run_epanet_with_plan_cancellable(
    worker: &Path,
    root: &Path,
    source: &Path,
    pda: Option<PdaConfig>,
    plan: OutputPlan,
    max_output_bytes: Option<u64>,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
) -> io::Result<Run> {
    scenario::run_cancellable(
        worker,
        root,
        source,
        Request {
            engine: Engine::Epanet,
            pda,
            output_plan: Some(plan),
            max_output_bytes,
            ..Default::default()
        },
        timeout,
        cancel,
    )
}

#[derive(Debug, serde::Serialize)]
pub struct Comparison {
    pub time_seconds: i32,
    pub dda_customer_demand: f64,
    pub pda_customer_demand: f64,
    pub pda_deficit: f64,
}

#[derive(Debug)]
pub struct Pair {
    pub dda: Run,
    pub pda: Run,
    pub comparison: Vec<Comparison>,
}

/// Separate processes and files even when demand is unchanged. Tank events can
/// change the step grid, so compare only identical elapsed seconds.
pub fn compare_epanet(
    worker: &Path,
    root: &Path,
    source: &Path,
    pda: PdaConfig,
    timeout: Duration,
) -> io::Result<Pair> {
    let dda = run_epanet(worker, root, source, None, timeout)?;
    let derived = run_epanet(worker, root, source, Some(pda), timeout)?;
    let mut comparison = Vec::new();
    if let (Some(a), Some(b)) = (&dda.output, &derived.output) {
        if a.manifest.model_hash != b.manifest.model_hash
            || a.manifest.external_dependencies != b.manifest.external_dependencies
            || a.facts.node_ids != b.facts.node_ids
        {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "inconsistent scenario inputs",
            ));
        }
        for x in &a.facts.steps {
            if let Ok(i) = b
                .facts
                .steps
                .binary_search_by_key(&x.time_seconds, |s| s.time_seconds)
            {
                let y = &b.facts.steps[i];
                comparison.push(Comparison {
                    time_seconds: x.time_seconds,
                    dda_customer_demand: x
                        .junctions
                        .iter()
                        .map(|j| j.delivered_customer_demand)
                        .sum(),
                    pda_customer_demand: y
                        .junctions
                        .iter()
                        .map(|j| j.delivered_customer_demand)
                        .sum(),
                    pda_deficit: y.junctions.iter().map(|j| j.demand_deficit).sum(),
                });
            }
        }
        fs::write(
            derived.directory.join("comparison.json"),
            serde_json::to_vec_pretty(&comparison)?,
        )?;
    }
    Ok(Pair {
        dda,
        pda: derived,
        comparison,
    })
}
