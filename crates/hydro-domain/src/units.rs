//! 换算入口接受原文件数值，进入模型后携带物理量类型。
use crate::Result;
macro_rules! units {
    ($($name:ident),* $(,)?) => {$(
        #[derive(Debug, Clone, Copy, PartialEq, PartialOrd, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
        #[serde(transparent)]
        pub struct $name(pub f64);
    )*}
}
units!(
    LengthM,
    DepthM,
    BurialDepthM,
    DiameterMm,
    ElevationM,
    PressurePa,
    HeadM,
    FlowM3S,
    VelocityMS,
    RainIntensityMmH,
    RainDepthMm,
    DurationSeconds,
    AreaM2,
    VolumeM3,
    PowerW,
    Ratio,
    LossCoefficient,
    Exponent,
    EmitterCoefficient,
    MapOrdinate,
    UnitPriceCnyPerM,
    ThicknessMm,
    PumpSpeed,
    WeirCoefficient,
    StorageCoefficient
);

#[derive(
    Debug, Clone, PartialEq, Copy, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub struct NominalDnMm(pub u32);
#[derive(
    Debug, Clone, PartialEq, Copy, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub enum LinkOffsets {
    Depth,
    Elevation,
}
#[derive(
    Debug, Clone, PartialEq, Copy, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub enum LinkOffset {
    Depth(DepthM),
    Elevation(ElevationM),
    NodeInvert,
}
#[derive(
    Debug, Clone, PartialEq, Copy, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub enum RoughnessValue {
    HazenWilliamsC(f64),
    DarcyWeisbachMm(f64),
    ChezyManningN(f64),
    SwmmManningN(f64),
}
impl RoughnessValue {
    pub fn value(self) -> f64 {
        match self {
            Self::HazenWilliamsC(v)
            | Self::DarcyWeisbachMm(v)
            | Self::ChezyManningN(v)
            | Self::SwmmManningN(v) => v,
        }
    }
}
#[derive(
    Debug, Clone, PartialEq, Copy, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub enum Headloss {
    HazenWilliams,
    DarcyWeisbach,
    ChezyManning,
}
#[derive(
    Debug, Clone, PartialEq, Copy, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub enum UnitSystem {
    UsCustomary,
    Si,
}
#[derive(
    Debug, Clone, PartialEq, Copy, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub enum PressureUnit {
    Psi,
    Kpa,
    Meters,
    Pa,
    Mpa,
}
pub const FOOT_M: f64 = 0.3048;
pub const PSI_PA: f64 = 6894.757293168361;
pub const WATER_PA_PER_M: f64 = 9806.65;
impl HeadM {
    pub fn pressure(self, specific_gravity: Ratio) -> PressurePa {
        PressurePa(self.0 * WATER_PA_PER_M * specific_gravity.0)
    }
}
impl PressurePa {
    pub fn head(self, specific_gravity: Ratio) -> HeadM {
        HeadM(self.0 / (WATER_PA_PER_M * specific_gravity.0))
    }
    pub fn from_mpa(value: f64) -> Self {
        Self(value * 1e6)
    }
    pub fn mpa(self) -> f64 {
        self.0 / 1e6
    }
}
impl PressureUnit {
    pub fn to_si(self, value: f64, sg: Ratio) -> PressurePa {
        PressurePa(
            value
                * match self {
                    Self::Psi => PSI_PA,
                    Self::Kpa => 1000.,
                    Self::Meters => WATER_PA_PER_M * sg.0,
                    Self::Pa => 1.,
                    Self::Mpa => 1e6,
                },
        )
    }
    pub fn from_si(self, value: PressurePa, sg: Ratio) -> f64 {
        value.0 / self.to_si(1., sg).0
    }
}
impl UnitSystem {
    pub fn length_m(self) -> f64 {
        if self == Self::Si { 1. } else { FOOT_M }
    }
    pub fn length_to_si(self, x: f64) -> LengthM {
        LengthM(x * self.length_m())
    }
    pub fn length_from_si(self, x: LengthM) -> f64 {
        x.0 / self.length_m()
    }
}
const CFS: f64 = FOOT_M * FOOT_M * FOOT_M;
const US_GALLON: f64 = 0.003785411784;
const DAY: f64 = 86400.;
macro_rules! flow_units {
    ($name:ident, $($unit:ident => $scale:expr),+) => {
#[derive(Debug, Clone, PartialEq, Copy, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub enum $name { $($unit),+ }
        impl std::str::FromStr for $name {
            type Err=String;
            fn from_str(s:&str)->Result<Self> {match s.to_ascii_uppercase().as_str(){
                $(stringify!($unit)=>Ok(Self::$unit),)+
                _=>Err(format!("unsupported {}: {s}",stringify!($name)))
            }}
        }
        impl $name {
            fn scale(self)->f64 {match self {$(Self::$unit=>$scale),+}}
            pub fn flow_to_si(self,v:f64)->FlowM3S {FlowM3S(v*self.scale())}
            pub fn flow_from_si(self,v:FlowM3S)->f64 {v.0/self.scale()}
            pub fn length_to_si(self,v:f64)->LengthM {self.system().length_to_si(v)}
            pub fn length_from_si(self,v:LengthM)->f64 {self.system().length_from_si(v)}
        }
    }
}
flow_units!(EpanetFlowUnit,CFS=>CFS,GPM=>US_GALLON/60.,MGD=>1e6*US_GALLON/DAY,
IMGD=>4546.09/DAY,AFD=>43560.*CFS/DAY,LPS=>0.001,LPM=>0.001/60.,MLD=>1000./DAY,CMH=>1./3600.,CMD=>1./DAY);
flow_units!(SwmmFlowUnit,CFS=>CFS,GPM=>US_GALLON/60.,MGD=>1e6*US_GALLON/DAY,CMS=>1.,LPS=>0.001,MLD=>1000./DAY);
impl EpanetFlowUnit {
    pub fn system(self) -> UnitSystem {
        match self {
            Self::CFS | Self::GPM | Self::MGD | Self::IMGD | Self::AFD => UnitSystem::UsCustomary,
            _ => UnitSystem::Si,
        }
    }
    pub fn diameter_to_si(self, x: f64) -> DiameterMm {
        DiameterMm(
            x * if self.system() == UnitSystem::Si {
                1.
            } else {
                25.4
            },
        )
    }
    pub fn diameter_from_si(self, x: DiameterMm) -> f64 {
        x.0 / self.diameter_to_si(1.).0
    }
    pub fn pressure_unit(self) -> PressureUnit {
        if self.system() == UnitSystem::Si {
            PressureUnit::Meters
        } else {
            PressureUnit::Psi
        }
    }
    pub fn pressure_to_si(self, x: f64) -> PressurePa {
        self.pressure_unit().to_si(x, Ratio(1.))
    }
    pub fn pressure_from_si(self, x: PressurePa) -> f64 {
        self.pressure_unit().from_si(x, Ratio(1.))
    }
    pub fn roughness_to_si(self, formula: Headloss, x: f64) -> RoughnessValue {
        match formula {
            Headloss::HazenWilliams => RoughnessValue::HazenWilliamsC(x),
            Headloss::DarcyWeisbach => RoughnessValue::DarcyWeisbachMm(self.length_to_si(x).0),
            Headloss::ChezyManning => RoughnessValue::ChezyManningN(x),
        }
    }
    pub fn roughness_from_si(self, formula: Headloss, x: RoughnessValue) -> Result<f64> {
        match (formula, x) {
            (Headloss::HazenWilliams, RoughnessValue::HazenWilliamsC(c))
            | (Headloss::ChezyManning, RoughnessValue::ChezyManningN(c)) => Ok(c),
            (Headloss::DarcyWeisbach, RoughnessValue::DarcyWeisbachMm(mm)) => {
                Ok(mm / self.system().length_m())
            }
            _ => Err("roughness does not match HEADLOSS".into()),
        }
    }
}
impl SwmmFlowUnit {
    pub fn system(self) -> UnitSystem {
        match self {
            Self::CFS | Self::GPM | Self::MGD => UnitSystem::UsCustomary,
            _ => UnitSystem::Si,
        }
    }
    pub fn diameter_to_si(self, x: f64) -> DiameterMm {
        DiameterMm(self.length_to_si(x).0 * 1000.)
    }
    pub fn diameter_from_si(self, x: DiameterMm) -> f64 {
        self.length_from_si(LengthM(x.0 / 1000.))
    }
}
