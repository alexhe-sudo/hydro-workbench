use crate::{
    protocol::{Engine, Request, SwmmFacts},
    scenario,
};
use hydro_domain::output_plan::OutputPlan;
use serde::{Deserialize, Serialize};
use std::{io, path::Path, sync::atomic::AtomicBool, time::Duration};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SwmmOptions {
    /// Upper bound. The solver may choose fewer threads for small networks.
    pub threads: u32,
    /// None respects native REPORT selection and interval.
    pub output_plan: Option<OutputPlan>,
    pub max_output_bytes: Option<u64>,
}
impl Default for SwmmOptions {
    fn default() -> Self {
        Self {
            threads: 1,
            output_plan: None,
            max_output_bytes: None,
        }
    }
}
pub type Run = scenario::Run<SwmmFacts>;
pub type Output = scenario::Output<SwmmFacts>;

pub fn run_swmm(
    worker: &Path,
    root: &Path,
    source: &Path,
    options: SwmmOptions,
    timeout: Duration,
) -> io::Result<Run> {
    scenario::run(
        worker,
        root,
        source,
        Request {
            engine: Engine::Swmm,
            threads: Some(options.threads),
            output_plan: options.output_plan,
            max_output_bytes: options.max_output_bytes,
            ..Default::default()
        },
        timeout,
    )
}

pub fn run_swmm_cancellable(
    worker: &Path,
    root: &Path,
    source: &Path,
    options: SwmmOptions,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
) -> io::Result<Run> {
    scenario::run_cancellable(
        worker,
        root,
        source,
        Request {
            engine: Engine::Swmm,
            threads: Some(options.threads),
            output_plan: options.output_plan,
            max_output_bytes: options.max_output_bytes,
            ..Default::default()
        },
        timeout,
        cancel,
    )
}
