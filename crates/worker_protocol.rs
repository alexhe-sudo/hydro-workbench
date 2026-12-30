//! File protocol shared as source. Neither endpoint links the other.
use hydro_domain::{
    facts::{ExecutionStatus, ExtremeSource},
    model::DemandModel,
    units::{EpanetFlowUnit, PressureUnit},
};
use hydro_domain::{inp::FileAccess, output_plan::OutputPlan};
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PdaConfig {
    pub minimum_pressure: f64,
    pub required_pressure: f64,
    pub pressure_exponent: f64,
    pub pressure_unit: PressureUnit,
}

#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "UPPERCASE")]
pub enum Engine {
    #[default]
    Epanet,
    Swmm,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct Dependency {
    pub section: String,
    pub line: usize,
    pub original_path: String,
    pub sandbox_path: String,
    pub access: FileAccess,
    pub hash: String,
}

#[derive(Debug, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Request {
    pub engine: Engine,
    pub threads: Option<u32>,
    pub output_plan: Option<OutputPlan>,
    pub max_output_bytes: Option<u64>,
    pub source_model_hash: Option<String>,
    pub external_dependencies: Vec<Dependency>,
    /// None preserves DDA. PDA always requires all four explicit parameters.
    pub pda: Option<PdaConfig>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Response {
    pub status: ExecutionStatus,
    pub error: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Manifest {
    pub engine_name: Engine,
    pub engine_tag: String,
    pub engine_runtime_version: i32,
    pub engine_source_commit: String,
    pub engine_binary_hash: String,
    pub compiler_version: String,
    pub build_options: serde_json::Value,
    pub output_format_adapter: String,
    pub output_header_version: i32,
    /// Original input. materialized_model_hash covers the bytes sent to C.
    pub model_hash: String,
    pub materialized_model_hash: String,
    pub external_dependencies: Vec<Dependency>,
    pub output_plan: OutputPlan,
    pub estimated_output_bytes: u64,
    pub raw_output_bytes: u64,
    pub raw_output_preserved: bool,
    pub threads_requested: Option<u32>,
    pub threads_effective: Option<u32>,
    pub simulation_key: String,
    pub pda: Option<PdaConfig>,
    /// Whether chunked time-series artifacts (`results.idx` + `results.bin`) were published.
    #[serde(default)]
    pub has_result_chunks: bool,
    /// Total on-disk bytes of `results.idx` + `results.bin` when present.
    #[serde(default)]
    pub result_chunks_bytes: u64,
    /// BLAKE3 digest of the published `results.idx` bytes binding chunks/summary to this run manifest.
    #[serde(default)]
    pub result_index_blake3: Option<String>,
}

pub const RESULT_INDEX_SCHEMA_VERSION: u16 = 1;
pub const RESULT_INDEX_FILENAME: &str = "results.idx";
pub const RESULT_CHUNKS_FILENAME: &str = "results.bin";
pub const CHUNK_CODEC_RAW_LE_F32: &str = "raw_le_f32_v1";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ResultElementKind {
    Node,
    Link,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResultMetricSpec {
    pub metric: String,
    pub unit: String,
    pub element_kind: ResultElementKind,
    pub source: ExtremeSource,
    pub element_count: u32,
    pub covered_count: u32,
    pub applicable_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResultChunkEntry {
    pub metric: String,
    pub element_kind: ResultElementKind,
    pub frame_start: u32,
    pub frame_count: u32,
    pub element_start: u32,
    pub element_count: u32,
    pub offset: u64,
    pub stored_length: u64,
    pub decoded_length: u64,
    pub codec: String,
    pub blake3: String,
    pub covered_count: u32,
    pub applicable_count: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ResultSummaryArrays {
    /// Per-node internal-step summary metric aligned 1:1 with `node_ids`:
    /// EPANET: min_pressure_mpa; SWMM: max_depth_m.
    #[serde(default)]
    pub node_primary: Vec<Option<f64>>,
    /// Per-node secondary summary aligned 1:1 with `node_ids`:
    /// EPANET: max_pressure_mpa; SWMM: max_flooding_m3s.
    #[serde(default)]
    pub node_secondary: Vec<Option<f64>>,
    /// Per-link primary summary aligned 1:1 with `link_ids`:
    /// EPANET: max_velocity_ms; SWMM: max_relative_depth (strict h/D).
    #[serde(default)]
    pub link_primary: Vec<Option<f64>>,
    /// Per-link secondary summary aligned 1:1 with `link_ids`:
    /// SWMM: max_velocity_ms; EPANET: empty.
    #[serde(default)]
    pub link_secondary: Vec<Option<f64>>,
    #[serde(default)]
    pub extreme_node_id: Option<String>,
    #[serde(default)]
    pub extreme_link_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ResultIndex {
    pub schema_version: u16,
    pub engine: Engine,
    pub model_hash: String,
    pub report_start_seconds: i64,
    pub report_step_seconds: i64,
    pub time_seconds: Vec<i64>,
    pub time_chunk_frames: u32,
    pub spatial_chunk_elements: u32,
    pub node_ids: Vec<String>,
    pub link_ids: Vec<String>,
    pub metrics: Vec<ResultMetricSpec>,
    pub chunks: Vec<ResultChunkEntry>,
    #[serde(default)]
    pub summary: ResultSummaryArrays,
}

impl Manifest {
    /// Fixed field order, sorted JSON option keys, no paths to job folders,
    /// timestamps, budgets, or post-solve observations.
    pub fn key(&self) -> serde_json::Result<String> {
        let mut plan = self.output_plan.clone();
        if let hydro_domain::output_plan::ElementSelection::Ids(ids) = &mut plan.selection {
            for id in ids.iter_mut() {
                *id = id.to_ascii_uppercase();
            }
            ids.sort();
            ids.dedup();
        }
        plan.metrics.sort_by_key(|x| *x as u8);
        plan.metrics.dedup();
        Ok(hash(&serde_json::to_vec(&(
            "hydro-simulation-v1",
            self.engine_name,
            &self.engine_tag,
            self.engine_runtime_version,
            &self.engine_source_commit,
            &self.engine_binary_hash,
            &self.compiler_version,
            &self.build_options,
            &self.output_format_adapter,
            self.output_header_version,
            &self.model_hash,
            &self.materialized_model_hash,
            &self.external_dependencies,
            (self.pda, self.threads_requested, self.threads_effective),
            plan,
        ))?))
    }
}

pub fn hash(data: &[u8]) -> String {
    format!("blake3:{}", blake3::hash(data))
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Junction {
    pub pressure: f64,
    pub required_demand: f64,
    pub total_demand: f64,
    pub delivered_customer_demand: f64,
    pub emitter_flow: f64,
    pub demand_deficit: f64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Step {
    pub time_seconds: i32,
    /// Same order as the junction prefix of node_ids, excluding storage nodes.
    pub junctions: Vec<Junction>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Extreme {
    /// One-based EPANET node or link index.
    pub index: usize,
    pub time_seconds: i32,
    pub value: f64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Extremes {
    pub source: ExtremeSource,
    pub minimum_pressure: Extreme,
    pub maximum_velocity: Extreme,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Facts {
    pub engine: Engine,
    pub demand_model: DemandModel,
    pub pressure_unit: PressureUnit,
    pub flow_unit: EpanetFlowUnit,
    pub velocity_unit: String,
    pub warnings: Vec<String>,
    pub node_ids: Vec<String>,
    pub link_ids: Vec<String>,
    pub steps: Vec<Step>,
    pub report_start_seconds: i32,
    pub report_step_seconds: i32,
    pub report_periods: usize,
    pub internal: Extremes,
    pub report: Extremes,
    /// Per-link maximum absolute velocity across internal steps, in `velocity_unit`,
    /// aligned 1:1 with `link_ids`.
    #[serde(default)]
    pub link_max_velocity: Vec<Option<f64>>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub enum Balance {
    Measured(f64),
    NotApplicable,
    Unknown,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Continuity {
    pub verification_issue: Option<String>,
    pub runoff_err: Balance,
    pub flow_err: Balance,
    pub qual_err: Balance,
    pub report_runoff: Option<f64>,
    pub report_flow: Option<f64>,
    pub report_quality: Vec<f64>,
    /// Second volume column of Flow Routing Continuity, in millions of gallons or litres.
    pub flooding_loss_million: Option<f64>,
    pub volume_unit: String,
}

#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    Conduit,
    Pump,
    Orifice,
    Weir,
    Outlet,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Geometry {
    pub section: String,
    pub y_full: f64,
    /// Area of one barrel, in squared model length units.
    pub a_full: f64,
    pub barrels: i32,
    /// Total for all barrels in model flow units.
    pub q_full: f64,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct SwmmLink {
    pub id: String,
    pub kind: LinkKind,
    pub conduit: Option<Geometry>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Peak {
    pub id: String,
    /// Zero-based model index, independent of output ordering.
    pub index: usize,
    pub time_seconds: f64,
    pub value: f64,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct SwmmExtremes {
    pub source: ExtremeSource,
    pub node_depth: Option<Peak>,
    pub flooding_rate: Option<Peak>,
    pub relative_water_depth: Option<Peak>,
    pub wetted_area_ratio: Option<Peak>,
    pub flow_capacity_ratio: Option<Peak>,
    pub velocity: Option<Peak>,
    pub flow: Option<Peak>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct SwmmFacts {
    pub engine: Engine,
    pub length_unit: String,
    pub flow_unit: String,
    pub velocity_unit: String,
    pub node_ids: Vec<String>,
    pub links: Vec<SwmmLink>,
    pub report_node_ids: Vec<String>,
    pub report_link_ids: Vec<String>,
    pub report_periods: usize,
    pub report_step_seconds: i32,
    pub internal_steps: usize,
    pub internal: SwmmExtremes,
    pub report: SwmmExtremes,
    pub continuity: Continuity,
    pub threads_effective: u32,
    /// Per-node maximum depth across internal steps, in `length_unit`, aligned with `node_ids`.
    #[serde(default)]
    pub node_max_depth: Vec<Option<f64>>,
    /// Per-node maximum flooding rate across internal steps, in `flow_unit`, aligned with `node_ids`.
    #[serde(default)]
    pub node_max_flooding: Vec<Option<f64>>,
    /// Per-link maximum relative water depth (h/D = depth / y_full) across internal steps,
    /// aligned with `links`. `None` for non-conduits, DUMMY, or non-positive `y_full`.
    #[serde(default)]
    pub link_max_relative_depth: Vec<Option<f64>>,
    /// First internal step attaining each h/D peak. Empty in legacy facts.
    #[serde(default)]
    pub link_max_relative_depth_time_seconds: Vec<Option<f64>>,
    /// Per-link maximum absolute velocity across internal steps, in `velocity_unit`, aligned with `links`.
    #[serde(default)]
    pub link_max_velocity: Vec<Option<f64>>,
}
