//! 无 I/O 的领域契约。源文档保留字节，模型只提供语义视图。
pub mod catalog;
pub mod cost;
pub mod evaluation;
pub mod facts;
pub mod hydrograph;
pub mod inp;
pub mod model;
pub mod output_plan;
pub mod patch;
pub mod project_evidence;
pub mod report;
pub mod rules;
pub mod units;
pub mod validation;

pub type Result<T> = std::result::Result<T, String>;
pub const CONTRACT_VERSION: &str = env!("CARGO_PKG_VERSION");

pub use patch::patch_plan_schema;

/// 每个条目是可独立使用的 JSON Schema，内部引用限定在该条目。
pub fn domain_schemas() -> std::collections::BTreeMap<&'static str, schemars::Schema> {
    use schemars::schema_for;
    std::collections::BTreeMap::from([
        ("PatchPlan", patch_plan_schema()),
        ("PatchPreview", schema_for!(patch::PatchPreview)),
        ("EpanetModel", schema_for!(model::EpanetModel)),
        ("SwmmModel", schema_for!(model::SwmmModel)),
        ("PipeSpecification", schema_for!(catalog::PipeSpecification)),
        ("OutputPlan", schema_for!(output_plan::OutputPlan)),
        ("Evaluation", schema_for!(facts::Evaluation)),
        (
            "ValidationPolicy",
            schema_for!(validation::ValidationPolicy),
        ),
    ])
}

/// 0B 新增契约的独立 Schema 导出，不改变既有 `domain_schemas()` 的 8 份输出。
pub fn phase_0b_schemas() -> std::collections::BTreeMap<&'static str, schemars::Schema> {
    use schemars::schema_for;
    std::collections::BTreeMap::from([
        ("RuleDefinition", schema_for!(rules::RuleDefinition)),
        ("RuleSet", schema_for!(rules::RuleSet)),
        ("EvaluationInput", schema_for!(evaluation::EvaluationInput)),
        (
            "EvaluationReport",
            schema_for!(evaluation::EvaluationReport),
        ),
        ("NumericalPolicy", schema_for!(evaluation::NumericalPolicy)),
        ("PriceBook", schema_for!(cost::PriceBook)),
        ("CostEstimate", schema_for!(cost::CostEstimate)),
        ("CostComparison", schema_for!(cost::CostComparison)),
        ("ReportViewModel", schema_for!(report::ReportViewModel)),
    ])
}

/// 0D 新增 HydroGraph IR 契约的独立 Schema 导出，不改变既有 `domain_schemas()` 的 8 份输出。
pub fn phase_0d_schemas() -> std::collections::BTreeMap<&'static str, schemars::Schema> {
    use schemars::schema_for;
    std::collections::BTreeMap::from([
        (
            "HydroGraphSnapshot",
            schema_for!(hydrograph::HydroGraphSnapshot),
        ),
        ("RawLayer", schema_for!(hydrograph::RawLayer)),
        ("SemanticLayer", schema_for!(hydrograph::SemanticLayer)),
        ("TopologyGraph", schema_for!(hydrograph::TopologyGraph)),
        ("CrsDefinition", schema_for!(hydrograph::CrsDefinition)),
        ("GraphIssue", schema_for!(hydrograph::GraphIssue)),
        ("RepairAction", schema_for!(hydrograph::RepairAction)),
        ("RepairPreview", schema_for!(hydrograph::RepairPreview)),
        ("ObjectRemap", schema_for!(hydrograph::ObjectRemap)),
        (
            "DependencyImpact",
            schema_for!(hydrograph::DependencyImpact),
        ),
        ("ExportPlan", schema_for!(hydrograph::ExportPlan)),
    ])
}

#[cfg(test)]
mod tests;
