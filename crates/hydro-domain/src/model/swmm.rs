use super::*;
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct SwmmOptions {
    pub lines: Vec<OptionLine>,
    pub flow_units: SwmmFlowUnit,
    pub infiltration: Option<String>,
    pub flow_routing: Option<String>,
    pub link_offsets: LinkOffsets,
    pub allow_ponding: bool,
    pub routing_step: Option<Reading<DurationSeconds>>,
    pub report_step: Option<Reading<DurationSeconds>>,
    pub threads: Option<Reading<u32>>,
}
fn duration(r: &Row<'_>, col: usize, numeric_scale: f64) -> Result<Reading<DurationSeconds>> {
    let s = r.required(col)?;
    let value = if s.contains(':') {
        let parts = s
            .split(':')
            .map(|v| v.parse::<f64>().map_err(|_| format!("bad time {s}")))
            .collect::<Result<Vec<_>>>()?;
        if !(2..=3).contains(&parts.len())
            || parts[0] < 0.
            || parts[0].fract() != 0.
            || parts[1].fract() != 0.
            || parts[1..].iter().any(|v| !(0.0..60.).contains(v))
        {
            return Err(format!("bad time {s}"));
        }
        parts[0] * 3600. + parts[1] * 60. + parts.get(2).copied().unwrap_or_default()
    } else {
        r.float(col)? * numeric_scale
    };
    r.reading(col, DurationSeconds(value))
}
impl SwmmOptions {
    fn parse(doc: &InpDocument) -> Result<Self> {
        let lines = option_lines(doc)?;
        let get = |k: &str| option(doc, &lines, k);
        Ok(Self {
            flow_units: match get("FLOW_UNITS")? {
                Some(r) => r.required(1)?.parse()?,
                None => SwmmFlowUnit::CFS,
            },
            infiltration: get("INFILTRATION")?.and_then(|r| r.opt(1)),
            flow_routing: get("FLOW_ROUTING")?.and_then(|r| r.opt(1)),
            link_offsets: match get("LINK_OFFSETS")? {
                None => LinkOffsets::Depth,
                Some(r) if r.is(1, "DEPTH") => LinkOffsets::Depth,
                Some(r) if r.is(1, "ELEVATION") => LinkOffsets::Elevation,
                _ => return Err("invalid LINK_OFFSETS".into()),
            },
            allow_ponding: get("ALLOW_PONDING")?
                .map(|r| r.flag(1))
                .transpose()?
                .unwrap_or(false),
            routing_step: get("ROUTING_STEP")?
                .map(|r| duration(&r, 1, 1.))
                .transpose()?,
            report_step: get("REPORT_STEP")?
                .map(|r| duration(&r, 1, 1.))
                .transpose()?,
            threads: get("THREADS")?.map(|r| r.integer(1)).transpose()?,
            lines,
        })
    }
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub enum RainSource {
    TimeSeries(String),
    File {
        path: String,
        station: String,
        units: String,
    },
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct RainGage {
    pub locator: LineLocator,
    pub id: String,
    pub format: String,
    pub interval: Reading<DurationSeconds>,
    pub snow_factor: Reading<Ratio>,
    pub source: RainSource,
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct Subcatchment {
    pub locator: LineLocator,
    pub id: String,
    pub gage: String,
    pub outlet: String,
    pub area: Reading<AreaM2>,
    pub impervious: Reading<Ratio>,
    pub width: Reading<LengthM>,
    pub slope: Reading<Ratio>,
    pub curb_length: Reading<LengthM>,
    pub snow_pack: Option<String>,
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct SwmmJunction {
    pub locator: LineLocator,
    pub id: String,
    pub invert: Reading<ElevationM>,
    pub max_depth: Option<Reading<DepthM>>,
    pub initial_depth: Option<Reading<DepthM>>,
    pub surcharge: Option<Reading<HeadM>>,
    pub ponded_area: Option<Reading<AreaM2>>,
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub enum OutfallStage {
    Free,
    Normal,
    Fixed(Reading<ElevationM>),
    Tidal(String),
    TimeSeries(String),
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct Outfall {
    pub locator: LineLocator,
    pub id: String,
    pub invert: Reading<ElevationM>,
    pub stage: OutfallStage,
    pub gated: Option<bool>,
    pub route_to: Option<String>,
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub enum StorageShape {
    Tabular(String),
    Functional {
        a1: Reading<StorageCoefficient>,
        a2: Reading<Exponent>,
        a0: Reading<AreaM2>,
    },
    Geometric {
        shape: String,
        length: Reading<LengthM>,
        width: Reading<LengthM>,
        slope: Reading<Ratio>,
    },
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct Storage {
    pub locator: LineLocator,
    pub id: String,
    pub invert: Reading<ElevationM>,
    pub max_depth: Reading<DepthM>,
    pub initial_depth: Reading<DepthM>,
    pub shape: StorageShape,
    pub surcharge: Option<Reading<HeadM>>,
    pub evaporation: Option<Reading<Ratio>>,
    pub suction: Option<Reading<RainDepthMm>>,
    pub conductivity: Option<Reading<VelocityMS>>,
    pub moisture_deficit: Option<Reading<Ratio>>,
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct Conduit {
    pub locator: LineLocator,
    pub id: String,
    pub from: String,
    pub to: String,
    pub length: Reading<LengthM>,
    pub roughness: Reading<RoughnessValue>,
    pub inlet: Option<Reading<LinkOffset>>,
    pub outlet: Option<Reading<LinkOffset>>,
    pub initial_flow: Option<Reading<FlowM3S>>,
    pub max_flow: Option<Reading<FlowM3S>>,
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct SwmmPump {
    pub locator: LineLocator,
    pub id: String,
    pub from: String,
    pub to: String,
    pub curve: String,
    pub status: Option<String>,
    pub startup: Option<Reading<DepthM>>,
    pub shutoff: Option<Reading<DepthM>>,
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct Orifice {
    pub locator: LineLocator,
    pub id: String,
    pub from: String,
    pub to: String,
    pub kind: String,
    pub offset: Reading<LinkOffset>,
    pub discharge: Reading<Ratio>,
    pub gated: Option<bool>,
    pub open_time: Option<Reading<DurationSeconds>>,
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct Weir {
    pub locator: LineLocator,
    pub id: String,
    pub from: String,
    pub to: String,
    pub kind: String,
    pub crest: Reading<LinkOffset>,
    pub discharge: Reading<WeirCoefficient>,
    pub gated: Option<bool>,
    pub contractions: Option<Reading<Ratio>>,
    pub end_coefficient: Option<Reading<WeirCoefficient>>,
    pub surcharge: Option<bool>,
    pub road_width: Option<Reading<LengthM>>,
    pub surface: Option<String>,
    pub coefficient_curve: Option<String>,
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub enum Shape {
    Circular,
    RectClosed,
    RectOpen,
    Trapezoidal,
    Triangular,
    Irregular,
    Custom,
    Street,
    Other(String),
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub enum Geometry {
    Diameter(DiameterMm),
    Length(LengthM),
    Slope(Ratio),
    Scalar(Ratio),
    Reference(String),
    Unmodeled(String),
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct CrossSection {
    pub locator: LineLocator,
    pub id: String,
    pub shape: Shape,
    pub geom1: Reading<Geometry>,
    pub geom2: Option<Reading<Geometry>>,
    pub geom3: Option<Reading<Geometry>>,
    pub geom4: Option<Reading<Geometry>>,
    pub barrels: Option<Reading<u32>>,
    pub culvert: Option<Reading<u32>>,
}
impl CrossSection {
    pub fn diameter(&self) -> Option<DiameterMm> {
        if let Geometry::Diameter(v) = self.geom1.si {
            Some(v)
        } else {
            None
        }
    }
    fn parse(r: &Row<'_>, u: SwmmFlowUnit) -> Result<Self> {
        let shape = match r.required(1)?.to_ascii_uppercase().as_str() {
            "CIRCULAR" => Shape::Circular,
            "RECT_CLOSED" => Shape::RectClosed,
            "RECT_OPEN" => Shape::RectOpen,
            "TRAPEZOIDAL" => Shape::Trapezoidal,
            "TRIANGULAR" => Shape::Triangular,
            "IRREGULAR" => Shape::Irregular,
            "CUSTOM" => Shape::Custom,
            "STREET" => Shape::Street,
            other => Shape::Other(other.into()),
        };
        let geom = |col| match (&shape, col) {
            (Shape::Circular, 2) => r.number(col, |v| Geometry::Diameter(u.diameter_to_si(v))),
            (Shape::Irregular | Shape::Street, 2) | (Shape::Custom, 3) => {
                r.reading(col, Geometry::Reference(r.text(col)?))
            }
            (Shape::Other(_), _) => r.reading(col, Geometry::Unmodeled(r.text(col)?)),
            (_, 2)
            | (Shape::RectClosed | Shape::RectOpen | Shape::Trapezoidal | Shape::Triangular, 3) => {
                r.number(col, |v| Geometry::Length(u.length_to_si(v)))
            }
            (Shape::Trapezoidal, 4 | 5) => r.number(col, |v| Geometry::Slope(Ratio(v))),
            _ => r.number(col, |v| Geometry::Scalar(Ratio(v))),
        };
        let opt = |c| r.field(c).map(|_| geom(c)).transpose();
        Ok(Self {
            locator: r.locator,
            id: r.text(0)?,
            geom1: geom(2)?,
            geom2: opt(3)?,
            geom3: opt(4)?,
            geom4: opt(5)?,
            shape,
            barrels: r.field(6).map(|_| r.integer(6)).transpose()?,
            culvert: r.field(7).map(|_| r.integer(7)).transpose()?,
        })
    }
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct SwmmModel {
    pub title: Vec<TitleLine>,
    pub options: SwmmOptions,
    pub raingages: Vec<RainGage>,
    pub subcatchments: Vec<Subcatchment>,
    pub junctions: Vec<SwmmJunction>,
    pub outfalls: Vec<Outfall>,
    pub storage: Vec<Storage>,
    pub conduits: Vec<Conduit>,
    pub pumps: Vec<SwmmPump>,
    pub orifices: Vec<Orifice>,
    pub weirs: Vec<Weir>,
    pub xsections: Vec<CrossSection>,
    pub coordinates: Vec<Coordinate>,
    pub files: Vec<ExternalFileRef>,
    pub tags: Vec<Tag>,
    pub preserved_sections: Vec<String>,
}
fn offset(r: &Row<'_>, i: usize, mode: LinkOffsets, l: f64) -> Result<Reading<LinkOffset>> {
    if mode == LinkOffsets::Elevation && r.is(i, "*") {
        return r.reading(i, LinkOffset::NodeInvert);
    }
    r.number(i, |v| match mode {
        LinkOffsets::Depth => LinkOffset::Depth(DepthM(v * l)),
        LinkOffsets::Elevation => LinkOffset::Elevation(ElevationM(v * l)),
    })
}
impl SwmmModel {
    pub fn from_document(doc: &InpDocument) -> Result<Self> {
        let options = SwmmOptions::parse(doc)?;
        let u = options.flow_units;
        let l = u.system().length_m();
        let us = u.system() == UnitSystem::UsCustomary;
        let mm = if us { 25.4 } else { 1. };
        let elevation = |v| ElevationM(v * l);
        let depth = |v| DepthM(v * l);
        let length = |v| LengthM(v * l);
        let area = |v| AreaM2(v * l * l);
        let off = |r: &Row<'_>, i| offset(r, i, options.link_offsets, l);
        Ok(Self {
            title: titles(doc),
            coordinates: coordinates(doc)?,
            tags: tags(doc)?,
            files: doc
                .external_file_refs()
                .into_iter()
                .filter(|f| f.section == "FILES")
                .collect(),
            raingages: rows(doc, "RAINGAGES", |r| {
                Ok(RainGage {
                    locator: r.locator,
                    id: r.text(0)?,
                    format: r.text(1)?,
                    interval: duration(r, 2, 3600.)?,
                    snow_factor: r.number(3, Ratio)?,
                    source: if r.is(4, "FILE") {
                        RainSource::File {
                            path: r.text(5)?,
                            station: r.text(6)?,
                            units: r.text(7)?,
                        }
                    } else if r.is(4, "TIMESERIES") {
                        RainSource::TimeSeries(r.text(5)?)
                    } else {
                        return Err("invalid rain source".into());
                    },
                })
            })?,
            subcatchments: rows(doc, "SUBCATCHMENTS", |r| {
                Ok(Subcatchment {
                    locator: r.locator,
                    id: r.text(0)?,
                    gage: r.text(1)?,
                    outlet: r.text(2)?,
                    area: r.number(3, |v| AreaM2(v * if us { 43560. * l * l } else { 10000. }))?,
                    impervious: r.number(4, |v| Ratio(v / 100.))?,
                    width: r.number(5, length)?,
                    slope: r.number(6, |v| Ratio(v / 100.))?,
                    curb_length: r.number(7, length)?,
                    snow_pack: r.opt(8),
                })
            })?,
            junctions: rows(doc, "JUNCTIONS", |r| {
                Ok(SwmmJunction {
                    locator: r.locator,
                    id: r.text(0)?,
                    invert: r.number(1, elevation)?,
                    max_depth: r.optional(2, depth)?,
                    initial_depth: r.optional(3, depth)?,
                    surcharge: r.optional(4, |v| HeadM(v * l))?,
                    ponded_area: r.optional(5, area)?,
                })
            })?,
            outfalls: rows(doc, "OUTFALLS", |r| {
                let (stage, i) = match r.required(2)?.to_ascii_uppercase().as_str() {
                    "FREE" => (OutfallStage::Free, 3),
                    "NORMAL" => (OutfallStage::Normal, 3),
                    "FIXED" => (OutfallStage::Fixed(r.number(3, elevation)?), 4),
                    "TIDAL" => (OutfallStage::Tidal(r.text(3)?), 4),
                    "TIMESERIES" => (OutfallStage::TimeSeries(r.text(3)?), 4),
                    _ => return Err("invalid outfall type".into()),
                };
                Ok(Outfall {
                    locator: r.locator,
                    id: r.text(0)?,
                    invert: r.number(1, elevation)?,
                    stage,
                    gated: r.optional_flag(i)?,
                    route_to: r.opt(i + 1),
                })
            })?,
            storage: rows(doc, "STORAGE", |r| {
                let (shape, i) = if r.is(4, "TABULAR") {
                    (StorageShape::Tabular(r.text(5)?), 6)
                } else if r.is(4, "FUNCTIONAL") {
                    let a2 = r.number(6, Exponent)?;
                    (
                        StorageShape::Functional {
                            a1: r.number(5, |v| StorageCoefficient(v * l.powf(2. - a2.si.0)))?,
                            a2,
                            a0: r.number(7, area)?,
                        },
                        8,
                    )
                } else {
                    (
                        StorageShape::Geometric {
                            shape: r.text(4)?,
                            length: r.number(5, length)?,
                            width: r.number(6, length)?,
                            slope: r.number(7, Ratio)?,
                        },
                        8,
                    )
                };
                Ok(Storage {
                    locator: r.locator,
                    id: r.text(0)?,
                    invert: r.number(1, elevation)?,
                    max_depth: r.number(2, depth)?,
                    initial_depth: r.number(3, depth)?,
                    shape,
                    surcharge: r.optional(i, |v| HeadM(v * l))?,
                    evaporation: r.optional(i + 1, Ratio)?,
                    suction: r.optional(i + 2, |v| RainDepthMm(v * mm))?,
                    conductivity: r.optional(i + 3, |v| VelocityMS(v * mm / 3.6e6))?,
                    moisture_deficit: r.optional(i + 4, Ratio)?,
                })
            })?,
            conduits: rows(doc, "CONDUITS", |r| {
                Ok(Conduit {
                    locator: r.locator,
                    id: r.text(0)?,
                    from: r.text(1)?,
                    to: r.text(2)?,
                    length: r.number(3, length)?,
                    roughness: r.number(4, RoughnessValue::SwmmManningN)?,
                    inlet: r.field(5).map(|_| off(r, 5)).transpose()?,
                    outlet: r.field(6).map(|_| off(r, 6)).transpose()?,
                    initial_flow: r.optional(7, |v| u.flow_to_si(v))?,
                    max_flow: r.optional(8, |v| u.flow_to_si(v))?,
                })
            })?,
            pumps: rows(doc, "PUMPS", |r| {
                Ok(SwmmPump {
                    locator: r.locator,
                    id: r.text(0)?,
                    from: r.text(1)?,
                    to: r.text(2)?,
                    curve: r.text(3)?,
                    status: r.opt(4),
                    startup: r.optional(5, depth)?,
                    shutoff: r.optional(6, depth)?,
                })
            })?,
            orifices: rows(doc, "ORIFICES", |r| {
                Ok(Orifice {
                    locator: r.locator,
                    id: r.text(0)?,
                    from: r.text(1)?,
                    to: r.text(2)?,
                    kind: r.text(3)?,
                    offset: off(r, 4)?,
                    discharge: r.number(5, Ratio)?,
                    gated: r.optional_flag(6)?,
                    open_time: r.optional(7, |v| DurationSeconds(v * 3600.))?,
                })
            })?,
            weirs: rows(doc, "WEIRS", |r| {
                // Q = C L H^1.5 或 C H^2.5；侧堰为 C L^0.83 H^1.67。
                let coeff = |v| WeirCoefficient(v * l.sqrt());
                Ok(Weir {
                    locator: r.locator,
                    id: r.text(0)?,
                    from: r.text(1)?,
                    to: r.text(2)?,
                    kind: r.text(3)?,
                    crest: off(r, 4)?,
                    discharge: r.number(5, coeff)?,
                    gated: r.optional_flag(6)?,
                    contractions: r.optional(7, Ratio)?,
                    end_coefficient: r.optional(8, coeff)?,
                    surcharge: r.optional_flag(9)?,
                    road_width: r.optional(10, length)?,
                    surface: r.opt(11),
                    coefficient_curve: r.opt(12),
                })
            })?,
            xsections: rows(doc, "XSECTIONS", |r| CrossSection::parse(r, u))?,
            options,
            preserved_sections: preserved(
                doc,
                &[
                    "TITLE",
                    "OPTIONS",
                    "RAINGAGES",
                    "SUBCATCHMENTS",
                    "JUNCTIONS",
                    "OUTFALLS",
                    "STORAGE",
                    "CONDUITS",
                    "PUMPS",
                    "ORIFICES",
                    "WEIRS",
                    "XSECTIONS",
                    "COORDINATES",
                    "FILES",
                    "TAGS",
                    "END",
                ],
            ),
        })
    }
}
