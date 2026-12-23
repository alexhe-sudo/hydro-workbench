//! 基于 `PipeSpecification` 的基础造价与工程量估算。单价来自显式价目表，缺失即标注，绝不静默归零。
use crate::Result;
use crate::catalog::PipeCatalog;
use crate::model::{HydroModel, Tag};
use crate::units::{DiameterMm, LengthM, NominalDnMm, UnitPriceCnyPerM};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct PriceEntry {
    pub spec_id: String,
    pub material_price_cny_per_m: UnitPriceCnyPerM,
    pub install_price_cny_per_m: UnitPriceCnyPerM,
}

impl PriceEntry {
    pub fn total_cny_per_m(&self) -> f64 {
        self.material_price_cny_per_m.0 + self.install_price_cny_per_m.0
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct PriceBook {
    pub price_book_id: String,
    pub currency: String,
    pub source: String,
    pub effective_date: String,
    pub entries: Vec<PriceEntry>,
}

impl PriceBook {
    pub fn from_json_str(json: &str) -> Result<Self> {
        let book: Self =
            serde_json::from_str(json).map_err(|e| format!("invalid price book JSON: {e}"))?;
        for entry in &book.entries {
            let material = entry.material_price_cny_per_m.0;
            let install = entry.install_price_cny_per_m.0;
            if !material.is_finite() || material < 0.0 {
                return Err(format!(
                    "invalid price book entry {}: material price must be finite and non-negative, got {material:?}",
                    entry.spec_id
                ));
            }
            if !install.is_finite() || install < 0.0 {
                return Err(format!(
                    "invalid price book entry {}: install price must be finite and non-negative, got {install:?}",
                    entry.spec_id
                ));
            }
        }
        Ok(book)
    }

    pub fn lookup(&self, spec_id: &str) -> Option<&PriceEntry> {
        self.entries
            .iter()
            .find(|e| e.spec_id.eq_ignore_ascii_case(spec_id))
    }

    /// 示例参考价，非国家定额；与 `templates/rules/price-book-sample.json` 等价。
    pub fn sample_reference() -> Self {
        let rows = [
            ("K9-100", 120.0, 45.0),
            ("K9-150", 150.0, 50.0),
            ("K9-200", 185.0, 55.0),
            ("K9-250", 220.0, 60.0),
            ("K9-300", 260.0, 70.0),
            ("K9-400", 330.0, 85.0),
            ("K9-500", 410.0, 100.0),
            ("K9-600", 500.0, 120.0),
            ("PE100-SDR17-110", 45.0, 18.0),
            ("PE100-SDR17-160", 80.0, 25.0),
            ("PE100-SDR17-200", 120.0, 30.0),
            ("PE100-SDR17-250", 175.0, 35.0),
            ("PE100-SDR17-315", 260.0, 45.0),
            ("RC-II-300", 90.0, 70.0),
            ("RC-II-400", 130.0, 85.0),
            ("RC-II-500", 175.0, 100.0),
            ("RC-II-600", 230.0, 120.0),
            ("RC-II-800", 360.0, 150.0),
            ("RC-II-1000", 520.0, 190.0),
            ("HDPE-DW-200", 95.0, 40.0),
            ("HDPE-DW-300", 160.0, 55.0),
            ("HDPE-DW-400", 240.0, 70.0),
            ("HDPE-DW-500", 330.0, 85.0),
            ("HDPE-DW-600", 450.0, 105.0),
            ("HDPE-DW-800", 700.0, 140.0),
        ];
        Self {
            price_book_id: "sample-reference-cny".into(),
            currency: "CNY".into(),
            source: "示例参考价，非国家定额；仅用于测试与流程演示".into(),
            effective_date: "2026-01-01".into(),
            entries: rows
                .iter()
                .map(|&(spec_id, material, install)| PriceEntry {
                    spec_id: spec_id.into(),
                    material_price_cny_per_m: UnitPriceCnyPerM(material),
                    install_price_cny_per_m: UnitPriceCnyPerM(install),
                })
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub enum CostCompleteness {
    Complete,
    Partial,
    MissingPrices,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct PipeCostItem {
    pub element_id: String,
    pub length_m: LengthM,
    pub diameter_mm: Option<DiameterMm>,
    pub matched_spec_id: Option<String>,
    pub nominal_dn_mm: Option<NominalDnMm>,
    pub unit_price_cny_per_m: Option<UnitPriceCnyPerM>,
    pub total_cny: Option<f64>,
    pub unpriced_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct SpecQuantitySummary {
    pub spec_id: String,
    pub nominal_dn_mm: NominalDnMm,
    pub pipe_count: usize,
    pub total_length_m: LengthM,
    pub unit_price_cny_per_m: Option<UnitPriceCnyPerM>,
    pub subtotal_cny: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct CostEstimate {
    pub price_book_id: String,
    #[serde(default)]
    pub is_sample_reference: bool,
    pub completeness: CostCompleteness,
    pub total_length_m: LengthM,
    pub priced_length_m: LengthM,
    pub unpriced_length_m: LengthM,
    pub total_cost_cny: f64,
    pub items: Vec<PipeCostItem>,
    pub by_spec: Vec<SpecQuantitySummary>,
    pub unpriced_elements: Vec<String>,
}

struct DraftItem {
    element_id: String,
    length_m: LengthM,
    diameter_mm: Option<DiameterMm>,
    unpriced_hint: Option<String>,
}

fn find_series<'a>(
    tags: &'a [Tag],
    element_id: &str,
    default_series: &'a str,
    catalog: &PipeCatalog,
) -> &'a str {
    let tagged = tags
        .iter()
        .find(|t| t.kind.eq_ignore_ascii_case("LINK") && t.id.eq_ignore_ascii_case(element_id))
        .map(|t| t.tag.as_str())
        .filter(|tag| catalog.iter_series(tag).next().is_some());
    tagged.unwrap_or(default_series)
}

fn price_item(
    draft: DraftItem,
    catalog: &PipeCatalog,
    default_series: &str,
    tags: &[Tag],
    price_book: &PriceBook,
) -> PipeCostItem {
    let element_id = draft.element_id;
    let length_m = draft.length_m;
    let diameter_mm = draft.diameter_mm;
    let mut item = PipeCostItem {
        element_id: element_id.clone(),
        length_m,
        diameter_mm,
        matched_spec_id: None,
        nominal_dn_mm: None,
        unit_price_cny_per_m: None,
        total_cny: None,
        unpriced_reason: None,
    };

    if !length_m.0.is_finite() || length_m.0 <= 0.0 {
        item.unpriced_reason = Some(format!(
            "管段长度无效（{} m），必须为有限正数，无法计价。",
            length_m.0
        ));
        return item;
    }
    if let Some(reason) = draft.unpriced_hint {
        item.unpriced_reason = Some(reason);
        return item;
    }
    let Some(diameter) = diameter_mm else {
        item.unpriced_reason = Some("缺少圆形断面直径，无法匹配规格。".into());
        return item;
    };
    let series = find_series(tags, &element_id, default_series, catalog);
    match catalog.step_diameter(series, diameter, 0) {
        Ok(spec) => {
            item.matched_spec_id = Some(spec.spec_id.clone());
            item.nominal_dn_mm = Some(spec.nominal_dn_mm);
            match price_book.lookup(&spec.spec_id) {
                Some(entry) => {
                    let unit = entry.total_cny_per_m();
                    if !unit.is_finite() || unit < 0.0 {
                        item.unpriced_reason = Some(format!(
                            "规格 {} 的综合单价无效（{unit:?} CNY/m），无法计价。",
                            spec.spec_id
                        ));
                    } else {
                        let total = length_m.0 * unit;
                        if !total.is_finite() {
                            item.unpriced_reason =
                                Some(format!("规格 {} 造价计算溢出，无法计价。", spec.spec_id));
                        } else {
                            item.unit_price_cny_per_m = Some(UnitPriceCnyPerM(unit));
                            item.total_cny = Some(total);
                        }
                    }
                }
                None => {
                    item.unpriced_reason =
                        Some(format!("价目表缺少规格 {} 的单价。", spec.spec_id));
                }
            }
        }
        Err(e) => {
            item.unpriced_reason = Some(format!(
                "无法在系列 {series} 中匹配直径 {} mm 的规格：{e}",
                diameter.0
            ));
        }
    }
    item
}

/// 从 `HydroModel` 估算管段工程量与造价。
pub fn estimate_model_cost(
    model: &HydroModel,
    catalog: &PipeCatalog,
    default_series: &str,
    price_book: &PriceBook,
) -> CostEstimate {
    let mut drafts: Vec<DraftItem> = Vec::new();
    let tags: &[Tag];

    match model {
        HydroModel::Epanet(m) => {
            tags = &m.tags;
            for p in &m.pipes {
                drafts.push(DraftItem {
                    element_id: p.id.clone(),
                    length_m: p.length.si,
                    diameter_mm: Some(p.diameter.si),
                    unpriced_hint: None,
                });
            }
        }
        HydroModel::Swmm(m) => {
            tags = &m.tags;
            for c in &m.conduits {
                let xs = m
                    .xsections
                    .iter()
                    .find(|x| x.id.eq_ignore_ascii_case(&c.id));
                match xs {
                    None => drafts.push(DraftItem {
                        element_id: c.id.clone(),
                        length_m: c.length.si,
                        diameter_mm: None,
                        unpriced_hint: Some(
                            "缺少同名 XSECTIONS 断面，无法确定圆管直径与孔数。".into(),
                        ),
                    }),
                    Some(xs) => {
                        let barrels = xs.barrels.as_ref().map_or(1, |b| b.si.max(1));
                        let total_length = LengthM(c.length.si.0 * barrels as f64);
                        match xs.diameter() {
                            Some(d) => drafts.push(DraftItem {
                                element_id: c.id.clone(),
                                length_m: total_length,
                                diameter_mm: Some(d),
                                unpriced_hint: None,
                            }),
                            None => drafts.push(DraftItem {
                                element_id: c.id.clone(),
                                length_m: total_length,
                                diameter_mm: None,
                                unpriced_hint: Some(format!(
                                    "非圆形断面（{:?}），当前基础估算仅支持圆形管。",
                                    xs.shape
                                )),
                            }),
                        }
                    }
                }
            }
        }
    }

    let items: Vec<PipeCostItem> = drafts
        .into_iter()
        .map(|d| price_item(d, catalog, default_series, tags, price_book))
        .collect();

    let mut total_length = 0.0;
    let mut priced_length = 0.0;
    let mut unpriced_length = 0.0;
    let mut total_cost = 0.0;
    let mut unpriced_elements = Vec::new();
    let mut priced_count = 0usize;
    let mut unpriced_count = 0usize;

    struct SpecAgg {
        nominal_dn_mm: NominalDnMm,
        pipe_count: usize,
        total_length_m: f64,
        unit_price_cny_per_m: Option<UnitPriceCnyPerM>,
        subtotal_cny: f64,
        all_priced: bool,
    }
    let mut aggs: BTreeMap<String, SpecAgg> = BTreeMap::new();

    for item in &items {
        let valid_len = if item.length_m.0.is_finite() && item.length_m.0 > 0.0 {
            item.length_m.0
        } else {
            0.0
        };
        total_length += valid_len;
        if let Some(total) = item.total_cny {
            priced_length += valid_len;
            total_cost += total;
            priced_count += 1;
        } else {
            unpriced_length += valid_len;
            unpriced_count += 1;
            unpriced_elements.push(item.element_id.clone());
        }
        if let (Some(spec_id), Some(nominal)) = (&item.matched_spec_id, item.nominal_dn_mm) {
            let agg = aggs.entry(spec_id.clone()).or_insert_with(|| SpecAgg {
                nominal_dn_mm: nominal,
                pipe_count: 0,
                total_length_m: 0.0,
                unit_price_cny_per_m: None,
                subtotal_cny: 0.0,
                all_priced: true,
            });
            agg.pipe_count += 1;
            agg.total_length_m += item.length_m.0;
            match (item.unit_price_cny_per_m, item.total_cny) {
                (Some(unit), Some(total)) => {
                    agg.unit_price_cny_per_m.get_or_insert(unit);
                    agg.subtotal_cny += total;
                }
                _ => agg.all_priced = false,
            }
        }
    }

    let by_spec = aggs
        .into_iter()
        .map(|(spec_id, agg)| SpecQuantitySummary {
            spec_id,
            nominal_dn_mm: agg.nominal_dn_mm,
            pipe_count: agg.pipe_count,
            total_length_m: LengthM(agg.total_length_m),
            unit_price_cny_per_m: agg.unit_price_cny_per_m,
            subtotal_cny: (agg.all_priced && agg.unit_price_cny_per_m.is_some())
                .then_some(agg.subtotal_cny),
        })
        .collect::<Vec<_>>();

    let completeness = if !items.is_empty() && unpriced_count == 0 {
        CostCompleteness::Complete
    } else if priced_count > 0 && unpriced_count > 0 {
        CostCompleteness::Partial
    } else {
        CostCompleteness::MissingPrices
    };

    let is_sample_reference = price_book
        .price_book_id
        .to_ascii_lowercase()
        .contains("sample")
        || price_book.source.contains("示例")
        || price_book.source.contains("参考价");

    CostEstimate {
        price_book_id: price_book.price_book_id.clone(),
        is_sample_reference,
        completeness,
        total_length_m: LengthM(total_length),
        priced_length_m: LengthM(priced_length),
        unpriced_length_m: LengthM(unpriced_length),
        total_cost_cny: total_cost,
        items,
        by_spec,
        unpriced_elements,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub enum CostChangeKind {
    Added,
    Removed,
    Changed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct PipeCostDelta {
    pub element_id: String,
    pub kind: CostChangeKind,
    pub base_length_m: Option<LengthM>,
    pub target_length_m: Option<LengthM>,
    pub delta_length_m: Option<LengthM>,
    pub base_spec_id: Option<String>,
    pub target_spec_id: Option<String>,
    pub base_unit_price_cny_per_m: Option<UnitPriceCnyPerM>,
    pub target_unit_price_cny_per_m: Option<UnitPriceCnyPerM>,
    pub base_total_cny: Option<f64>,
    pub target_total_cny: Option<f64>,
    pub delta_cost_cny: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct CostComparison {
    pub base_price_book_id: String,
    pub target_price_book_id: String,
    pub base_completeness: CostCompleteness,
    pub target_completeness: CostCompleteness,
    pub base_total_cost_cny: f64,
    pub target_total_cost_cny: f64,
    pub delta_cost_cny: f64,
    pub base_total_length_m: LengthM,
    pub target_total_length_m: LengthM,
    pub delta_length_m: LengthM,
    pub delta_priced_length_m: LengthM,
    pub delta_unpriced_length_m: LengthM,
    pub changes: Vec<PipeCostDelta>,
}

/// 对比两个方案的造价，delta 均为 `target - base`。
pub fn compare_costs(base: &CostEstimate, target: &CostEstimate) -> CostComparison {
    let base_by_id: BTreeMap<&str, &PipeCostItem> = base
        .items
        .iter()
        .map(|i| (i.element_id.as_str(), i))
        .collect();
    let target_by_id: BTreeMap<&str, &PipeCostItem> = target
        .items
        .iter()
        .map(|i| (i.element_id.as_str(), i))
        .collect();
    let ids: BTreeSet<&str> = base_by_id
        .keys()
        .chain(target_by_id.keys())
        .copied()
        .collect();

    let mut changes = Vec::new();
    for id in ids {
        let b = base_by_id.get(id).copied();
        let t = target_by_id.get(id).copied();
        let delta_length_m = match (b, t) {
            (Some(b), Some(t)) => Some(LengthM(t.length_m.0 - b.length_m.0)),
            (None, Some(t)) => Some(t.length_m),
            (Some(b), None) => Some(LengthM(-b.length_m.0)),
            (None, None) => None,
        };
        let delta_cost_cny = match (b, t) {
            (Some(b), Some(t)) => match (b.total_cny, t.total_cny) {
                (Some(bc), Some(tc)) => Some(tc - bc),
                _ => None,
            },
            (None, Some(t)) => t.total_cny,
            (Some(b), None) => b.total_cny.map(|bc| -bc),
            (None, None) => None,
        };
        let kind = match (b, t) {
            (None, Some(_)) => Some(CostChangeKind::Added),
            (Some(_), None) => Some(CostChangeKind::Removed),
            (Some(b), Some(t)) => {
                let changed = b.length_m != t.length_m
                    || b.matched_spec_id != t.matched_spec_id
                    || b.diameter_mm != t.diameter_mm
                    || b.unit_price_cny_per_m != t.unit_price_cny_per_m
                    || b.total_cny != t.total_cny;
                changed.then_some(CostChangeKind::Changed)
            }
            (None, None) => None,
        };
        let Some(kind) = kind else { continue };
        changes.push(PipeCostDelta {
            element_id: id.to_string(),
            kind,
            base_length_m: b.map(|i| i.length_m),
            target_length_m: t.map(|i| i.length_m),
            delta_length_m,
            base_spec_id: b.and_then(|i| i.matched_spec_id.clone()),
            target_spec_id: t.and_then(|i| i.matched_spec_id.clone()),
            base_unit_price_cny_per_m: b.and_then(|i| i.unit_price_cny_per_m),
            target_unit_price_cny_per_m: t.and_then(|i| i.unit_price_cny_per_m),
            base_total_cny: b.and_then(|i| i.total_cny),
            target_total_cny: t.and_then(|i| i.total_cny),
            delta_cost_cny,
        });
    }

    CostComparison {
        base_price_book_id: base.price_book_id.clone(),
        target_price_book_id: target.price_book_id.clone(),
        base_completeness: base.completeness,
        target_completeness: target.completeness,
        base_total_cost_cny: base.total_cost_cny,
        target_total_cost_cny: target.total_cost_cny,
        delta_cost_cny: target.total_cost_cny - base.total_cost_cny,
        base_total_length_m: base.total_length_m,
        target_total_length_m: target.total_length_m,
        delta_length_m: LengthM(target.total_length_m.0 - base.total_length_m.0),
        delta_priced_length_m: LengthM(target.priced_length_m.0 - base.priced_length_m.0),
        delta_unpriced_length_m: LengthM(target.unpriced_length_m.0 - base.unpriced_length_m.0),
        changes,
    }
}
