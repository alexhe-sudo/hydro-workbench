use crate::{Result, facts::Metric, units::DurationSeconds};
#[derive(
    Debug, Clone, PartialEq, Copy, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub enum OutputMode {
    Summary,
    Diagnostic,
    Interactive,
    Archive,
}
#[derive(
    Debug, Clone, PartialEq, Copy, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub enum RetentionPolicy {
    R0,
    R1,
    R2,
}
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub enum ElementSelection {
    All,
    Ids(Vec<String>),
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct OutputPlan {
    pub mode: OutputMode,
    pub metrics: Vec<Metric>,
    pub selection: ElementSelection,
    pub report_interval: DurationSeconds,
    pub retention: RetentionPolicy,
    pub preserve_raw_output: bool,
}
impl OutputPlan {
    /// 稠密时序有效载荷上界，包括初始时刻和可能的末尾短步。原生文件和索引另计。
    pub fn estimated_bytes(
        &self,
        duration: DurationSeconds,
        all_elements: u64,
        bytes_per_value: u64,
    ) -> Result<u64> {
        let dt = self.report_interval.0;
        let steps = (duration.0 / dt).ceil();
        if !dt.is_finite()
            || dt <= 0.
            || !steps.is_finite()
            || duration.0 < 0.
            || steps >= u64::MAX as f64
            || bytes_per_value == 0
        {
            return Err("invalid interval, duration or value size".into());
        }
        let n = match &self.selection {
            ElementSelection::All => all_elements,
            ElementSelection::Ids(ids) => ids.len() as u64,
        };
        [n, self.metrics.len() as u64, bytes_per_value]
            .into_iter()
            .try_fold(steps as u64 + 1, u64::checked_mul)
            .ok_or_else(|| "output size overflow".into())
    }
}
