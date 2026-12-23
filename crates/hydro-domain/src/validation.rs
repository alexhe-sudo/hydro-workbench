//! 算前数学检查与经验阈值分开。流向检查以声明的上、下游和实际管底标高为准。
use crate::{model::*, units::*};
use std::collections::{HashMap, HashSet};

#[derive(
    Debug, Clone, PartialEq, Copy, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub enum ValidationSeverity {
    HardBlock,
    EngineeringWarning,
    Info,
}
#[derive(
    Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub struct ValidationIssue {
    pub code: String,
    pub severity: ValidationSeverity,
    pub element_id: Option<String>,
    pub message: String,
    pub can_override: bool,
}
#[derive(
    Debug, Clone, PartialEq, Copy, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub struct ValidationPolicy {
    pub hw_c: [f64; 2],
    pub swmm_n: [f64; 2],
}
impl Default for ValidationPolicy {
    fn default() -> Self {
        Self {
            hw_c: [60., 150.],
            swmm_n: [0.009, 0.05],
        }
    }
}

#[derive(Default)]
struct Checks(Vec<ValidationIssue>);
impl Checks {
    fn issue(&mut self, id: &str, code: &str, message: &str, severity: ValidationSeverity) {
        self.0.push(ValidationIssue {
            code: code.into(),
            severity,
            element_id: (!id.is_empty()).then(|| id.into()),
            message: message.into(),
            can_override: severity != ValidationSeverity::HardBlock,
        })
    }
    /// Case-insensitive ID uniqueness inside one native label namespace.
    /// Returns true when the ID was already present.
    fn duplicate(&mut self, seen: &mut HashSet<String>, id: &str) -> bool {
        if seen.insert(id.to_ascii_uppercase()) {
            false
        } else {
            self.issue(
                id,
                "DUPLICATE_ID",
                "ID 大小写不敏感重复",
                ValidationSeverity::HardBlock,
            );
            true
        }
    }
    fn finite(&mut self, id: &str, values: &[f64]) {
        if values.iter().any(|v| !v.is_finite()) {
            self.issue(
                id,
                "NON_FINITE",
                "数值包含 NaN 或无穷大",
                ValidationSeverity::HardBlock,
            )
        }
    }
    fn positive(&mut self, id: &str, code: &str, value: f64) {
        if !value.is_finite() {
            self.finite(id, &[value])
        } else if value <= 0. {
            self.issue(id, code, "数值必须大于零", ValidationSeverity::HardBlock)
        }
    }
    fn pipe(
        &mut self,
        id: &str,
        length: LengthM,
        roughness: RoughnessValue,
        policy: &ValidationPolicy,
    ) {
        self.positive(id, "INVALID_LENGTH", length.0);
        let v = roughness.value();
        self.positive(id, "INVALID_ROUGHNESS", v);
        if v <= 0. || !v.is_finite() {
            return;
        }
        let (code, [min, max]) = match roughness {
            RoughnessValue::HazenWilliamsC(_) => ("HW_C_RANGE", policy.hw_c),
            RoughnessValue::SwmmManningN(_) => ("SWMM_N_RANGE", policy.swmm_n),
            _ => return,
        };
        if !(min..=max).contains(&v) {
            self.issue(
                id,
                code,
                &format!("粗糙度 {v} 超出经验范围 [{min}, {max}]"),
                ValidationSeverity::EngineeringWarning,
            )
        }
    }
    fn coordinates(&mut self, rows: &[Coordinate]) {
        for r in rows {
            self.finite(&r.id, &[r.x.si.0, r.y.si.0])
        }
    }
    fn setting(&mut self, id: &str, v: &Setting) {
        self.finite(
            id,
            &[match v {
                Setting::Pressure(p) => p.0,
                Setting::Flow(q) => q.0,
                Setting::Speed(s) => s.0,
                Setting::Loss(k) => k.0,
                _ => return,
            }],
        )
    }
}
// 缺失的可选值不参加有限性检查。
macro_rules! opt {
    ($x:expr) => {
        $x.as_ref().map_or(0., |v| v.si.0)
    };
}
impl ValidationPolicy {
    pub fn validate_epanet(&self, m: &EpanetModel) -> Vec<ValidationIssue> {
        let mut c = Checks::default();
        let mut node_ids = HashSet::new();
        for r in &m.junctions {
            c.duplicate(&mut node_ids, &r.id);
        }
        for r in &m.reservoirs {
            c.duplicate(&mut node_ids, &r.id);
        }
        for r in &m.tanks {
            c.duplicate(&mut node_ids, &r.id);
        }
        let mut link_ids = HashSet::new();
        for r in &m.pipes {
            c.duplicate(&mut link_ids, &r.id);
        }
        for r in &m.pumps {
            c.duplicate(&mut link_ids, &r.id);
        }
        for r in &m.valves {
            c.duplicate(&mut link_ids, &r.id);
        }
        let o = &m.options;
        c.finite(
            "",
            &[
                opt!(o.pressure_exponent),
                opt!(o.minimum_pressure),
                opt!(o.required_pressure),
                opt!(o.emitter_exponent),
                opt!(o.demand_multiplier),
            ],
        );
        if let Some(sg) = &o.specific_gravity {
            c.positive("", "INVALID_SPECIFIC_GRAVITY", sg.si.0)
        }
        c.coordinates(&m.coordinates);
        for r in &m.junctions {
            c.finite(&r.id, &[r.elevation.si.0, opt!(r.demand)])
        }
        for r in &m.reservoirs {
            c.finite(&r.id, &[r.head.si.0])
        }
        for t in &m.tanks {
            c.positive(&t.id, "INVALID_DIAMETER", t.diameter.si.0);
            c.finite(
                &t.id,
                &[
                    t.elevation.si.0,
                    t.initial_level.si.0,
                    t.min_level.si.0,
                    t.max_level.si.0,
                    t.min_volume.si.0,
                ],
            )
        }
        for r in &m.status {
            c.setting(&r.id, &r.setting.si)
        }
        for r in &m.pumps {
            c.finite(&r.id, &[opt!(r.power), opt!(r.speed)])
        }
        for r in &m.emitters {
            c.finite(&r.id, &[r.coefficient.si.0])
        }
        for r in &m.valves {
            c.positive(&r.id, "INVALID_DIAMETER", r.diameter.si.0);
            c.setting(&r.id, &r.setting.si);
            c.finite(&r.id, &[opt!(r.minor_loss)])
        }
        for p in &m.pipes {
            c.positive(&p.id, "INVALID_DIAMETER", p.diameter.si.0);
            c.pipe(&p.id, p.length.si, p.roughness.si, self);
            c.finite(&p.id, &[opt!(p.minor_loss)]);
            if o.units
                .roughness_from_si(o.headloss, p.roughness.si)
                .is_err()
            {
                c.issue(
                    &p.id,
                    "FORMULA_MISMATCH",
                    "粗糙度公式不匹配",
                    ValidationSeverity::HardBlock,
                )
            }
        }
        c.0
    }
    pub fn validate_swmm(&self, m: &SwmmModel) -> Vec<ValidationIssue> {
        let mut c = Checks::default();
        c.coordinates(&m.coordinates);
        for t in [&m.options.routing_step, &m.options.report_step]
            .into_iter()
            .flatten()
        {
            c.positive("", "INVALID_TIMESTEP", t.si.0)
        }
        let mut nodes = HashMap::new();
        let mut node_ids = HashSet::new();
        for r in &m.junctions {
            if !c.duplicate(&mut node_ids, &r.id) {
                nodes.insert(r.id.to_ascii_uppercase(), r.invert.si);
            }
            c.finite(
                &r.id,
                &[
                    r.invert.si.0,
                    opt!(r.max_depth),
                    opt!(r.initial_depth),
                    opt!(r.surcharge),
                    opt!(r.ponded_area),
                ],
            )
        }
        for r in &m.outfalls {
            if !c.duplicate(&mut node_ids, &r.id) {
                nodes.insert(r.id.to_ascii_uppercase(), r.invert.si);
            }
            c.finite(&r.id, &[r.invert.si.0]);
            if let OutfallStage::Fixed(v) = &r.stage {
                c.finite(&r.id, &[v.si.0])
            }
        }
        for r in &m.storage {
            if !c.duplicate(&mut node_ids, &r.id) {
                nodes.insert(r.id.to_ascii_uppercase(), r.invert.si);
            }
            c.finite(
                &r.id,
                &[
                    r.invert.si.0,
                    r.max_depth.si.0,
                    r.initial_depth.si.0,
                    opt!(r.surcharge),
                    opt!(r.evaporation),
                    opt!(r.suction),
                    opt!(r.conductivity),
                    opt!(r.moisture_deficit),
                ],
            );
            match &r.shape {
                StorageShape::Functional { a1, a2, a0 } => {
                    c.finite(&r.id, &[a1.si.0, a2.si.0, a0.si.0])
                }
                StorageShape::Geometric {
                    length,
                    width,
                    slope,
                    ..
                } => c.finite(&r.id, &[length.si.0, width.si.0, slope.si.0]),
                _ => (),
            }
        }
        let mut link_ids = HashSet::new();
        for r in &m.conduits {
            c.duplicate(&mut link_ids, &r.id);
        }
        for r in &m.pumps {
            c.duplicate(&mut link_ids, &r.id);
        }
        for r in &m.orifices {
            c.duplicate(&mut link_ids, &r.id);
        }
        for r in &m.weirs {
            c.duplicate(&mut link_ids, &r.id);
        }
        for r in &m.raingages {
            c.finite(&r.id, &[r.interval.si.0, r.snow_factor.si.0])
        }
        for r in &m.subcatchments {
            c.finite(
                &r.id,
                &[
                    r.area.si.0,
                    r.impervious.si.0,
                    r.width.si.0,
                    r.slope.si.0,
                    r.curb_length.si.0,
                ],
            )
        }
        for r in &m.pumps {
            c.finite(&r.id, &[opt!(r.startup), opt!(r.shutoff)])
        }
        for r in &m.orifices {
            c.finite(
                &r.id,
                &[
                    offset_value(r.offset.si),
                    r.discharge.si.0,
                    opt!(r.open_time),
                ],
            )
        }
        for r in &m.weirs {
            c.finite(
                &r.id,
                &[
                    offset_value(r.crest.si),
                    r.discharge.si.0,
                    opt!(r.contractions),
                    opt!(r.end_coefficient),
                    opt!(r.road_width),
                ],
            )
        }
        for x in &m.xsections {
            for g in [
                Some(&x.geom1),
                x.geom2.as_ref(),
                x.geom3.as_ref(),
                x.geom4.as_ref(),
            ]
            .into_iter()
            .flatten()
            {
                match g.si {
                    Geometry::Diameter(d) => c.positive(&x.id, "INVALID_DIAMETER", d.0),
                    Geometry::Length(v) => c.finite(&x.id, &[v.0]),
                    Geometry::Slope(v) | Geometry::Scalar(v) => c.finite(&x.id, &[v.0]),
                    _ => (),
                }
            }
        }
        let xsections: HashSet<String> = m
            .xsections
            .iter()
            .map(|x| x.id.to_ascii_uppercase())
            .collect();
        let invert = |node: &str, offset: &Option<Reading<LinkOffset>>| -> Option<f64> {
            let base = nodes.get(&node.to_ascii_uppercase());
            match offset.as_ref().map(|o| o.si) {
                Some(LinkOffset::Elevation(v)) => Some(v.0),
                Some(LinkOffset::Depth(v)) => Some(base?.0 + v.0),
                _ => Some(base?.0),
            }
        };
        for p in &m.conduits {
            if !xsections.contains(&p.id.to_ascii_uppercase()) {
                c.issue(
                    &p.id,
                    "MISSING_XSECTION",
                    "缺少对应断面定义",
                    ValidationSeverity::HardBlock,
                )
            }
            c.pipe(&p.id, p.length.si, p.roughness.si, self);
            if !matches!(p.roughness.si, RoughnessValue::SwmmManningN(_)) {
                c.issue(
                    &p.id,
                    "FORMULA_MISMATCH",
                    "SWMM 需要曼宁系数",
                    ValidationSeverity::HardBlock,
                )
            }
            c.finite(&p.id, &[opt!(p.initial_flow), opt!(p.max_flow)]);
            for v in [&p.inlet, &p.outlet].into_iter().flatten() {
                c.finite(&p.id, &[offset_value(v.si)])
            }
            if let (Some(up), Some(down)) = (invert(&p.from, &p.inlet), invert(&p.to, &p.outlet))
                && up < down
            {
                c.issue(
                    &p.id,
                    "ADVERSE_SLOPE",
                    "下游管底高于上游，疑似倒坡",
                    ValidationSeverity::EngineeringWarning,
                );
            }
        }
        c.0
    }
}
fn offset_value(offset: LinkOffset) -> f64 {
    match offset {
        LinkOffset::Depth(d) => d.0,
        LinkOffset::Elevation(e) => e.0,
        LinkOffset::NodeInvert => 0.,
    }
}
pub fn validate_epanet(m: &EpanetModel) -> Vec<ValidationIssue> {
    ValidationPolicy::default().validate_epanet(m)
}
pub fn validate_swmm(m: &SwmmModel) -> Vec<ValidationIssue> {
    ValidationPolicy::default().validate_swmm(m)
}
pub fn validate(model: &HydroModel) -> Vec<ValidationIssue> {
    match model {
        HydroModel::Epanet(m) => validate_epanet(m),
        HydroModel::Swmm(m) => validate_swmm(m),
    }
}
