//! Host schedules one sandbox per scenario. No native solver linkage.
pub use hydro_domain::CONTRACT_VERSION;
use hydro_domain::facts::ExecutionStatus;
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Directory name reserved for private knowledge-base material.
pub const PROTECTED_PRIVATE_DIR: &str = "60-私密";

#[cfg(windows)]
pub mod application;
#[cfg(windows)]
pub mod cache;
#[cfg(windows)]
pub mod client;
pub mod constraints;
pub mod diagnosis;
#[cfg(windows)]
pub mod epanet;
pub mod import;
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod job;
pub mod knowledge;
#[cfg(windows)]
pub mod network_binary;
#[cfg(windows)]
pub mod network_view;
#[cfg(windows)]
pub mod optimizer;
#[cfg(windows)]
#[path = "../../worker_plan.rs"]
mod plan;
#[path = "../../worker_protocol.rs"]
pub mod protocol;
pub mod quota;
pub mod recovery;
pub mod report;
#[cfg(windows)]
pub mod result_store;
pub mod retention;
#[cfg(windows)]
mod scenario;
#[cfg(windows)]
pub mod server;
pub mod storage;
#[cfg(windows)]
pub mod swmm;

#[derive(Debug)]
pub struct Execution {
    pub status: ExecutionStatus,
    pub pid: u32,
    pub exit_code: u32,
}
