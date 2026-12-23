use super::*;
#[derive(
    Debug, Clone, PartialEq, Copy, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub enum DemandModel {
    Dda,
    Pda,
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct EpanetOptions {
    pub lines: Vec<OptionLine>,
    pub units: EpanetFlowUnit,
    pub headloss: Headloss,
    pub demand_model: DemandModel,
    pub pressure_unit: PressureUnit,
    pub specific_gravity: Option<Reading<Ratio>>,
    pub minimum_pressure: Option<Reading<PressurePa>>,
    pub required_pressure: Option<Reading<PressurePa>>,
    pub pressure_exponent: Option<Reading<Exponent>>,
    pub emitter_exponent: Option<Reading<Exponent>>,
    pub demand_multiplier: Option<Reading<Ratio>>,
}
impl EpanetOptions {
    fn parse(doc: &InpDocument) -> Result<Self> {
        let lines = option_lines(doc)?;
        let get = |k: &str| option(doc, &lines, k);
        let units = match get("UNITS")? {
            Some(r) => r.required(1)?.parse()?,
            None => EpanetFlowUnit::GPM,
        };
        let headloss = match get("HEADLOSS")? {
            None => Headloss::HazenWilliams,
            Some(r) if r.is(1, "H-W") => Headloss::HazenWilliams,
            Some(r) if r.is(1, "D-W") => Headloss::DarcyWeisbach,
            Some(r) if r.is(1, "C-M") => Headloss::ChezyManning,
            _ => return Err("invalid HEADLOSS".into()),
        };
        let demand_model = match get("DEMAND MODEL")? {
            None => DemandModel::Dda,
            Some(r) if r.is(2, "DDA") => DemandModel::Dda,
            Some(r) if r.is(2, "PDA") => DemandModel::Pda,
            _ => return Err("invalid DEMAND MODEL".into()),
        };
        let pressure_unit = match get("PRESSURE")? {
            None => units.pressure_unit(),
            Some(r) if r.is(1, "PSI") => PressureUnit::Psi,
            Some(r) if r.is(1, "KPA") => PressureUnit::Kpa,
            Some(r) if r.is(1, "METERS") => PressureUnit::Meters,
            _ => return Err("invalid PRESSURE".into()),
        };
        let specific_gravity = get("SPECIFIC GRAVITY")?
            .map(|r| r.number(2, Ratio))
            .transpose()?;
        let sg = specific_gravity.as_ref().map_or(Ratio(1.), |r| r.si);
        let pressure = |k| {
            get(k)?
                .map(|r| r.number(2, |v| pressure_unit.to_si(v, sg)))
                .transpose()
        };
        Ok(Self {
            units,
            headloss,
            demand_model,
            pressure_unit,
            specific_gravity,
            minimum_pressure: pressure("MINIMUM PRESSURE")?,
            required_pressure: pressure("REQUIRED PRESSURE")?,
            pressure_exponent: get("PRESSURE EXPONENT")?
                .map(|r| r.number(2, Exponent))
                .transpose()?,
            emitter_exponent: get("EMITTER EXPONENT")?
                .map(|r| r.number(2, Exponent))
                .transpose()?,
            demand_multiplier: get("DEMAND MULTIPLIER")?
                .map(|r| r.number(2, Ratio))
                .transpose()?,
            lines,
        })
    }
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct EpanetJunction {
    pub locator: LineLocator,
    pub id: String,
    pub elevation: Reading<ElevationM>,
    pub demand: Option<Reading<FlowM3S>>,
    pub pattern: Option<String>,
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct Reservoir {
    pub locator: LineLocator,
    pub id: String,
    pub head: Reading<HeadM>,
    pub pattern: Option<String>,
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct Tank {
    pub locator: LineLocator,
    pub id: String,
    pub elevation: Reading<ElevationM>,
    pub initial_level: Reading<DepthM>,
    pub min_level: Reading<DepthM>,
    pub max_level: Reading<DepthM>,
    pub diameter: Reading<DiameterMm>,
    pub min_volume: Reading<VolumeM3>,
    pub volume_curve: Option<String>,
    pub overflow: Option<bool>,
}
#[derive(
    Debug, Clone, PartialEq, Copy, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub enum PipeStatus {
    Open,
    Closed,
    CheckValve,
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct Pipe {
    pub locator: LineLocator,
    pub id: String,
    pub from: String,
    pub to: String,
    pub length: Reading<LengthM>,
    pub diameter: Reading<DiameterMm>,
    pub roughness: Reading<RoughnessValue>,
    pub minor_loss: Option<Reading<LossCoefficient>>,
    pub status: Option<PipeStatus>,
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct EpanetPump {
    pub locator: LineLocator,
    pub id: String,
    pub from: String,
    pub to: String,
    pub head_curve: Option<String>,
    pub power: Option<Reading<PowerW>>,
    pub speed: Option<Reading<PumpSpeed>>,
    pub pattern: Option<String>,
}
#[derive(
    Debug, Clone, PartialEq, Copy, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub enum ValveKind {
    Prv,
    Psv,
    Pbv,
    Fcv,
    Tcv,
    Gpv,
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub enum Setting {
    Pressure(PressurePa),
    Flow(FlowM3S),
    Loss(LossCoefficient),
    Curve(String),
    Speed(PumpSpeed),
    Status(String),
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct Valve {
    pub locator: LineLocator,
    pub id: String,
    pub from: String,
    pub to: String,
    pub diameter: Reading<DiameterMm>,
    pub kind: ValveKind,
    pub setting: Reading<Setting>,
    pub minor_loss: Option<Reading<LossCoefficient>>,
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct Status {
    pub locator: LineLocator,
    pub id: String,
    pub setting: Reading<Setting>,
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct Emitter {
    pub locator: LineLocator,
    pub id: String,
    pub coefficient: Reading<EmitterCoefficient>,
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct EpanetModel {
    pub title: Vec<TitleLine>,
    pub options: EpanetOptions,
    pub junctions: Vec<EpanetJunction>,
    pub reservoirs: Vec<Reservoir>,
    pub tanks: Vec<Tank>,
    pub pipes: Vec<Pipe>,
    pub pumps: Vec<EpanetPump>,
    pub valves: Vec<Valve>,
    pub status: Vec<Status>,
    pub emitters: Vec<Emitter>,
    pub coordinates: Vec<Coordinate>,
    pub tags: Vec<Tag>,
    pub preserved_sections: Vec<String>,
}
impl EpanetModel {
    pub fn from_document(doc: &InpDocument) -> Result<Self> {
        let options = EpanetOptions::parse(doc)?;
        let u = options.units;
        let l = u.system().length_m();
        let elevation = |v| ElevationM(v * l);
        let depth = |v| DepthM(v * l);
        let sg = options
            .specific_gravity
            .as_ref()
            .map_or(Ratio(1.), |r| r.si);
        let pressure = |x| options.pressure_unit.to_si(x, sg);
        let exp = options.emitter_exponent.as_ref().map_or(0.5, |r| r.si.0);
        let setting = |r: &Row<'_>, col, kind| match kind {
            ValveKind::Fcv => r.number(col, |v| Setting::Flow(u.flow_to_si(v))),
            ValveKind::Tcv => r.number(col, |v| Setting::Loss(LossCoefficient(v))),
            ValveKind::Gpv => r.reading(col, Setting::Curve(r.text(col)?)),
            _ => r.number(col, |v| Setting::Pressure(pressure(v))),
        };
        let valves = rows(doc, "VALVES", |r| {
            let kind = match r.required(4)?.to_ascii_uppercase().as_str() {
                "PRV" => ValveKind::Prv,
                "PSV" => ValveKind::Psv,
                "PBV" => ValveKind::Pbv,
                "FCV" => ValveKind::Fcv,
                "TCV" => ValveKind::Tcv,
                "GPV" => ValveKind::Gpv,
                s => return Err(format!("unsupported valve type {s}")),
            };
            Ok(Valve {
                locator: r.locator,
                id: r.text(0)?,
                from: r.text(1)?,
                to: r.text(2)?,
                diameter: r.number(3, |x| u.diameter_to_si(x))?,
                kind,
                setting: setting(r, 5, kind)?,
                minor_loss: r.optional(6, LossCoefficient)?,
            })
        })?;
        let status = rows(doc, "STATUS", |r| {
            let id = r.text(0)?;
            let setting = if r.is(1, "OPEN") || r.is(1, "CLOSED") || r.is(1, "ACTIVE") {
                r.reading(1, Setting::Status(r.text(1)?))?
            } else if let Some(v) = valves.iter().find(|v| v.id.eq_ignore_ascii_case(&id)) {
                setting(r, 1, v.kind)?
            } else {
                r.number(1, |v| Setting::Speed(PumpSpeed(v)))?
            };
            Ok(Status {
                locator: r.locator,
                id,
                setting,
            })
        })?;
        Ok(Self {
            title: titles(doc),
            valves,
            status,
            junctions: rows(doc, "JUNCTIONS", |r| {
                Ok(EpanetJunction {
                    locator: r.locator,
                    id: r.text(0)?,
                    elevation: r.number(1, elevation)?,
                    demand: r.optional(2, |v| u.flow_to_si(v))?,
                    pattern: r.opt(3),
                })
            })?,
            reservoirs: rows(doc, "RESERVOIRS", |r| {
                Ok(Reservoir {
                    locator: r.locator,
                    id: r.text(0)?,
                    head: r.number(1, |x| HeadM(x * l))?,
                    pattern: r.opt(2),
                })
            })?,
            tanks: rows(doc, "TANKS", |r| {
                Ok(Tank {
                    locator: r.locator,
                    id: r.text(0)?,
                    elevation: r.number(1, elevation)?,
                    initial_level: r.number(2, depth)?,
                    min_level: r.number(3, depth)?,
                    max_level: r.number(4, depth)?,
                    diameter: r.number(5, |v| DiameterMm(v * l * 1000.))?,
                    min_volume: r.number(6, |v| VolumeM3(v * l.powi(3)))?,
                    volume_curve: r.opt(7),
                    overflow: r.optional_flag(8)?,
                })
            })?,
            pipes: rows(doc, "PIPES", |r| {
                // EPANET 2.2 允许第七列直接给状态，省略局部损失。
                let compact = r.compact_pipe_status();
                let status_col = if compact { 6 } else { 7 };
                Ok(Pipe {
                    locator: r.locator,
                    id: r.text(0)?,
                    from: r.text(1)?,
                    to: r.text(2)?,
                    length: r.number(3, |v| u.length_to_si(v))?,
                    diameter: r.number(4, |v| u.diameter_to_si(v))?,
                    roughness: r.number(5, |v| u.roughness_to_si(options.headloss, v))?,
                    minor_loss: if compact {
                        None
                    } else {
                        r.optional(6, LossCoefficient)?
                    },
                    status: match r.field(status_col) {
                        None => None,
                        Some(_) if r.is(status_col, "OPEN") => Some(PipeStatus::Open),
                        Some(_) if r.is(status_col, "CLOSED") => Some(PipeStatus::Closed),
                        Some(_) if r.is(status_col, "CV") => Some(PipeStatus::CheckValve),
                        _ => return Err(format!("line {}: invalid pipe status", r.locator.line)),
                    },
                })
            })?,
            pumps: rows(doc, "PUMPS", |r| {
                let mut p = EpanetPump {
                    locator: r.locator,
                    id: r.text(0)?,
                    from: r.text(1)?,
                    to: r.text(2)?,
                    head_curve: None,
                    power: None,
                    speed: None,
                    pattern: None,
                };
                for i in (3..r.tokens.len()).step_by(2) {
                    match r.required(i)?.to_ascii_uppercase().as_str() {
                        "HEAD" => p.head_curve = Some(r.text(i + 1)?),
                        "PATTERN" => p.pattern = Some(r.text(i + 1)?),
                        "POWER" => {
                            p.power = Some(r.number(i + 1, |v| {
                                PowerW(
                                    v * if u.system() == UnitSystem::Si {
                                        1000.
                                    } else {
                                        745.6998715822702
                                    },
                                )
                            })?)
                        }
                        "SPEED" => p.speed = Some(r.number(i + 1, PumpSpeed)?),
                        s => return Err(format!("unsupported pump parameter {s}")),
                    }
                }
                Ok(p)
            })?,
            emitters: rows(doc, "EMITTERS", |r| {
                Ok(Emitter {
                    locator: r.locator,
                    id: r.text(0)?,
                    coefficient: r.number(1, |v| {
                        EmitterCoefficient(u.flow_to_si(v).0 / pressure(1.).0.powf(exp))
                    })?,
                })
            })?,
            coordinates: coordinates(doc)?,
            tags: tags(doc)?,
            options,
            preserved_sections: preserved(
                doc,
                &[
                    "TITLE",
                    "OPTIONS",
                    "JUNCTIONS",
                    "RESERVOIRS",
                    "TANKS",
                    "PIPES",
                    "PUMPS",
                    "VALVES",
                    "STATUS",
                    "EMITTERS",
                    "COORDINATES",
                    "TAGS",
                    "END",
                ],
            ),
        })
    }
}
