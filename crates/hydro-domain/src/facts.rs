//! 各轴独立。只有有依据的评价才能替代 Unknown/Unverified。
#[derive(
    Debug, Clone, PartialEq, Copy, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub enum ExecutionStatus {
    Success,
    Failed,
    Cancelled,
    TimedOut,
}
#[derive(
    Debug, Clone, PartialEq, Copy, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub enum NumericalHealth {
    Pass,
    Warn,
    Fail,
    Unknown,
}
#[derive(
    Debug, Clone, PartialEq, Copy, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub enum EngineeringCompliance {
    Compliant,
    Violation,
    Unknown,
}
#[derive(
    Debug, Clone, PartialEq, Copy, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub enum DataSufficiency {
    Sufficient,
    Incomplete,
    Unverified,
}
#[derive(
    Debug, Clone, PartialEq, Copy, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub struct Evaluation {
    pub execution: ExecutionStatus,
    pub numerical: NumericalHealth,
    pub compliance: EngineeringCompliance,
    pub data: DataSufficiency,
}
#[derive(
    Debug, Clone, PartialEq, Copy, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub enum Metric {
    RelativeWaterDepth,
    WettedAreaRatio,
    FlowCapacityRatio,
    RequiredDemand,
    DeliveredCustomerDemand,
    EmitterFlow,
    DemandDeficit,
    Pressure,
    Head,
    Velocity,
    Flow,
    ContinuityError,
}
#[derive(
    Debug, Clone, PartialEq, Copy, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub enum ExtremeSource {
    InternalStepPeak,
    ReportStepExtreme,
}
