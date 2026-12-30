//! 基于同一份 INP 原文解析所有操作。行号从 1 开始，列号从 0 开始。
//! 数值属性使用输入文件的单位，选择器和管材目录中的直径始终为 mm。
mod edits;
mod selection;

use crate::{
    Result,
    catalog::PipeCatalog,
    inp::InpDocument,
    model::HydroModel,
    units::RoughnessValue,
    validation::{self, ValidationIssue, ValidationSeverity},
};
use edits::Changes;
use schemars::JsonSchema;
use selection::{Element, Index, Kind, Scope};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub enum ElementSelector {
    ByIds(#[schemars(length(min = 1))] Vec<String>),
    ByPrefix(#[schemars(length(min = 1))] String),
    /// 闭区间。非圆形断面没有直径，不参与该筛选。
    ByDiameterRangeMm {
        #[schemars(range(min = 0.0))]
        min: f64,
        #[schemars(range(min = 0.0))]
        max: f64,
    },
    ByTag(String),
    AllPipesOrConduits,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum Attribute {
    Length,
    Diameter,
    /// 按原模型的 HEADLOSS 或 SWMM 曼宁公式解释。
    Roughness,
    MinorLoss,
    /// EPANET 基本需水量。[DEMANDS] 优先，多分类时只接受统一倍率。
    Demand,
    /// 仅 SWMM [CONDUITS] 曼宁系数。
    ManningN,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
pub enum ValueChange {
    /// 使用原文件对应列的单位。
    Absolute(f64),
    Multiplier(f64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum ElementState {
    Open,
    Closed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub enum PatchOperation {
    UpgradeDiameter {
        selector: ElementSelector,
        series: String,
        /// 正数升档，负数降档，零按当前规格写入。
        #[schemars(range(min = -2147483648, max = 2147483647))]
        step: i32,
        /// 写入目录内径时为 true，写入公称 DN 时为 false。
        use_inner_diameter: bool,
        #[serde(default)]
        update_roughness: bool,
    },
    SetAttribute {
        selector: ElementSelector,
        attribute: Attribute,
        value: ValueChange,
    },
    ToggleElement {
        selector: ElementSelector,
        state: ElementState,
    },
    SetGlobalOption {
        key: String,
        value: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PatchPlan {
    #[schemars(length(min = 1))]
    pub operations: Vec<PatchOperation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FieldDiff {
    /// 全局选项没有对象 ID。
    pub element_id: Option<String>,
    /// 原文行号。新增行使用插入点的原文行号，文末为原行数加一。
    pub line: usize,
    pub column: usize,
    pub field: String,
    /// 包含原始引号，新增字段的旧值为空字符串。
    pub old_raw: String,
    pub new_raw: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PatchPreview {
    pub base_document_hash: String,
    pub patch_hash: String,
    pub resolved_element_ids: Vec<String>,
    /// 按操作冻结 ID 与源行，区分同名节点和管段。
    pub resolved_elements_hash: String,
    pub diffs: Vec<FieldDiff>,
    pub diagnostics: Vec<ValidationIssue>,
    /// Host-issued opaque token identifying one preview invocation. It is not
    /// part of the patch hash or preview content and is ignored by `apply_preview`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(skip)]
    pub preview_token: Option<String>,
}

pub fn patch_plan_schema() -> schemars::Schema {
    schemars::schema_for!(PatchPlan)
}

fn hash(value: &impl Serialize) -> Result<String> {
    let bytes = serde_json::to_vec(value).map_err(|e| e.to_string())?;
    Ok(blake3::hash(&bytes).to_hex().to_string())
}

pub fn preview_patch(
    doc: &InpDocument,
    plan: &PatchPlan,
    catalog: &PipeCatalog,
) -> Result<PatchPreview> {
    compile(doc, plan, catalog).map(|(preview, _)| preview)
}

/// 重新解析并核对整个预览，不信任调用方传入的文本、列号或冻结集合。
pub fn apply_preview(
    doc: &InpDocument,
    plan: &PatchPlan,
    catalog: &PipeCatalog,
    preview: &PatchPreview,
) -> Result<InpDocument> {
    if doc.hash() != preview.base_document_hash {
        return Err("base document drift".into());
    }
    if hash(plan)? != preview.patch_hash {
        return Err("patch plan drift".into());
    }
    let (actual, result) = compile(doc, plan, catalog)?;
    if actual.resolved_elements_hash != preview.resolved_elements_hash
        || actual.resolved_element_ids != preview.resolved_element_ids
    {
        return Err("resolved element set drift".into());
    }
    let mut expected = preview.clone();
    expected.preview_token = None;
    if actual != expected {
        return Err("preview diffs or diagnostics changed".into());
    }
    Ok(result)
}

pub fn apply_patch(
    doc: &InpDocument,
    plan: &PatchPlan,
    catalog: &PipeCatalog,
) -> Result<InpDocument> {
    compile(doc, plan, catalog).map(|(_, result)| result)
}

fn compile(
    doc: &InpDocument,
    plan: &PatchPlan,
    catalog: &PipeCatalog,
) -> Result<(PatchPreview, InpDocument)> {
    if plan.operations.is_empty() {
        return Err("empty patch plan".into());
    }
    if plan
        .operations
        .iter()
        .any(|op| matches!(op, PatchOperation::ToggleElement { .. }))
        && doc.rows("STATUS").any(|r| r.tokens.len() != 2)
    {
        return Err("cannot toggle individual links with ranged or malformed [STATUS] rows".into());
    }
    let model = HydroModel::from_document(doc)?;
    let index = Index::new(&model)?;
    let mut changes = Changes::new(doc);
    let mut resolved = Vec::new();
    let mut lines = HashSet::new();
    for op in &plan.operations {
        use PatchOperation::*;
        let (selector, scope) = match op {
            SetGlobalOption { key, value } => {
                changes.option(key, value)?;
                continue;
            }
            ToggleElement { selector, .. } => {
                if matches!(model, HydroModel::Swmm(_)) {
                    return Err("ToggleElement requires an EPANET pipe, pump or valve".into());
                }
                (selector, Scope::Links)
            }
            SetAttribute {
                selector,
                attribute: Attribute::Demand,
                ..
            } => {
                if matches!(model, HydroModel::Swmm(_)) {
                    return Err("Demand requires an EPANET junction".into());
                }
                (selector, Scope::Junctions)
            }
            UpgradeDiameter { selector, .. } | SetAttribute { selector, .. } => {
                (selector, Scope::Pipes)
            }
        };
        let targets = index.select(selector, scope)?;
        resolved.push(targets.iter().map(|e| (e.id, e.line)).collect::<Vec<_>>());
        for target in targets {
            lines.insert(target.line);
            match op {
                UpgradeDiameter {
                    series,
                    step,
                    use_inner_diameter,
                    update_roughness,
                    ..
                } => {
                    let (line, col, diameter) = target.diameter()?;
                    let spec = catalog.step_diameter(series, diameter, *step)?;
                    let next = spec.diameter(*use_inner_diameter);
                    let raw = match &model {
                        HydroModel::Epanet(m) => m.options.units.diameter_from_si(next),
                        HydroModel::Swmm(m) => m.options.flow_units.diameter_from_si(next),
                    };
                    changes.numeric(
                        target.id,
                        line,
                        col,
                        Attribute::Diameter,
                        ValueChange::Absolute(raw),
                    )?;
                    if *update_roughness {
                        let roughness = match &model {
                            HydroModel::Epanet(m) => m
                                .options
                                .units
                                .roughness_from_si(m.options.headloss, spec.default_roughness)?,
                            HydroModel::Swmm(_) => match spec.default_roughness {
                                RoughnessValue::SwmmManningN(n) => n,
                                _ => return Err("SWMM requires Manning n in catalog".into()),
                            },
                        };
                        set_attribute(
                            &mut changes,
                            target,
                            Attribute::Roughness,
                            ValueChange::Absolute(roughness),
                        )?;
                    }
                }
                SetAttribute {
                    attribute, value, ..
                } => set_attribute(&mut changes, target, *attribute, *value)?,
                ToggleElement { state, .. } => {
                    changes.toggle(target, *state, index.status(target.id))?;
                }
                SetGlobalOption { .. } => unreachable!(),
            }
        }
    }
    let mut seen = HashSet::new();
    let ids = index
        .elements
        .iter()
        .filter(|e| lines.contains(&e.line) && seen.insert(e.id.to_ascii_uppercase()))
        .map(|e| e.id.to_owned())
        .collect();
    let (diffs, result) = changes.finish()?;
    let updated = HydroModel::from_document(&result)?;
    // 改变单位或公式后，同一原文数值的物理意义会改变，不能沿用旧口径计算的修改。
    let context_changed = match (&model, &updated) {
        (HydroModel::Epanet(a), HydroModel::Epanet(b)) => {
            a.options.units != b.options.units || a.options.headloss != b.options.headloss
        }
        (HydroModel::Swmm(a), HydroModel::Swmm(b)) => a.options.flow_units != b.options.flow_units,
        _ => return Err("patch changed model kind".into()),
    };
    if context_changed
        && plan.operations.iter().any(|op| {
            matches!(
                op,
                PatchOperation::UpgradeDiameter { .. } | PatchOperation::SetAttribute { .. }
            )
        })
    {
        return Err("change units or HEADLOSS separately from numeric edits".into());
    }
    let diagnostics = validation::validate(&updated);
    if let Some(issue) = diagnostics
        .iter()
        .find(|i| i.severity == ValidationSeverity::HardBlock)
    {
        return Err(format!(
            "{} {:?}: {}",
            issue.code, issue.element_id, issue.message
        ));
    }
    Ok((
        PatchPreview {
            base_document_hash: doc.hash(),
            patch_hash: hash(plan)?,
            resolved_element_ids: ids,
            resolved_elements_hash: hash(&resolved)?,
            diffs,
            diagnostics,
            preview_token: None,
        },
        result,
    ))
}

fn set_attribute(
    changes: &mut Changes<'_>,
    target: &Element<'_>,
    attribute: Attribute,
    value: ValueChange,
) -> Result<()> {
    use Attribute::*;
    let (line, column) = match (target.kind, attribute) {
        (_, Diameter) => {
            let (line, col, _) = target.diameter()?;
            (line, col)
        }
        (Kind::Pipe(_) | Kind::Conduit(_), Length) => (target.line, 3),
        (Kind::Pipe(_), Roughness) => (target.line, 5),
        (Kind::Pipe(_), MinorLoss) => (target.line, 6),
        (Kind::Junction, Demand) => return changes.demand(target, value),
        (Kind::Conduit(_), Roughness | ManningN) => (target.line, 4),
        _ => {
            return Err(format!(
                "{}: unsupported attribute {attribute:?}",
                target.id
            ));
        }
    };
    changes.numeric(target.id, line, column, attribute, value)
}
