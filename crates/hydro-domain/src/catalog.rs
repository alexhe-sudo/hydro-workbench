//! 内置常用规格子集。未知的工作压力、采购价格和非实壁尺寸保持缺失。
use crate::{Result, units::*};

#[derive(
    Debug, Clone, PartialEq, Copy, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub enum Material {
    DuctileIron,
    Pe100,
    ReinforcedConcrete,
    Hdpe,
}
#[derive(
    Debug, Clone, PartialEq, Copy, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub enum BoreBasis {
    Unlined,
    SolidWall,
    DesignId,
    MinimumMeanId,
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct PipeSpecification {
    pub spec_id: String,
    pub material: Material,
    pub series: String,
    pub standard: String,
    pub nominal_dn_mm: NominalDnMm,
    pub outer_diameter_mm: Option<DiameterMm>,
    pub wall_thickness_mm: Option<ThicknessMm>,
    pub inner_diameter_mm: DiameterMm,
    pub bore_basis: BoreBasis,
    pub pressure_rating: Option<String>,
    pub default_roughness: RoughnessValue,
    pub max_working_pressure_pa: Option<PressurePa>,
    pub unit_price_cny_per_m: Option<UnitPriceCnyPerM>,
}
impl PipeSpecification {
    pub fn diameter(&self, use_inner: bool) -> DiameterMm {
        if use_inner {
            self.inner_diameter_mm
        } else {
            DiameterMm(self.nominal_dn_mm.0.into())
        }
    }
}
pub const K9: &str = "K9";
pub const PE100: &str = "PE100-SDR17";
pub const RC_II: &str = "RC-II";
pub const HDPE: &str = "HDPE-DW";

#[derive(Debug, Clone)]
pub struct PipeCatalog(Vec<PipeSpecification>);
impl Default for PipeCatalog {
    fn default() -> Self {
        use BoreBasis::*;
        use Material::*;
        use RoughnessValue::*;
        let mut specs = Vec::new();
        for (series, material, standard, basis, roughness, rows) in [
            (
                K9,
                DuctileIron,
                "GB/T 13295-2019",
                Unlined,
                HazenWilliamsC(130.),
                &[
                    (80, 98., 6.),
                    (100, 118., 6.),
                    (150, 170., 6.),
                    (200, 222., 6.3),
                    (250, 274., 6.8),
                    (300, 326., 7.2),
                    (350, 378., 7.7),
                    (400, 429., 8.1),
                    (450, 480., 8.6),
                    (500, 532., 9.),
                    (600, 635., 9.9),
                    (700, 738., 10.8),
                    (800, 842., 11.7),
                    (900, 945., 12.6),
                    (1000, 1048., 13.5),
                ][..],
            ),
            (
                PE100,
                Pe100,
                "GB/T 13663.2-2018",
                SolidWall,
                HazenWilliamsC(145.),
                &[
                    (63, 63., 3.8),
                    (75, 75., 4.5),
                    (90, 90., 5.4),
                    (110, 110., 6.6),
                    (125, 125., 7.4),
                    (140, 140., 8.3),
                    (160, 160., 9.5),
                    (180, 180., 10.7),
                    (200, 200., 11.9),
                    (225, 225., 13.4),
                    (250, 250., 14.8),
                    (280, 280., 16.6),
                    (315, 315., 18.7),
                    (355, 355., 21.1),
                    (400, 400., 23.7),
                ][..],
            ),
            (
                RC_II,
                ReinforcedConcrete,
                "GB/T 11836-2023",
                DesignId,
                SwmmManningN(0.013),
                &[
                    (300, 300., 0.),
                    (400, 400., 0.),
                    (500, 500., 0.),
                    (600, 600., 0.),
                    (800, 800., 0.),
                    (1000, 1000., 0.),
                    (1200, 1200., 0.),
                    (1500, 1500., 0.),
                ][..],
            ),
            (
                HDPE,
                Hdpe,
                "GB/T 19472.1-2019",
                MinimumMeanId,
                SwmmManningN(0.011),
                &[
                    (200, 195., 0.),
                    (225, 220., 0.),
                    (300, 294., 0.),
                    (400, 392., 0.),
                    (500, 490., 0.),
                    (600, 588., 0.),
                    (800, 785., 0.),
                    (1000, 985., 0.),
                    (1200, 1185., 0.),
                ][..],
            ),
        ] {
            for &(dn, d, t) in rows {
                specs.push(PipeSpecification {
                    spec_id: format!("{series}-{dn}"),
                    material,
                    standard: standard.into(),
                    series: series.into(),
                    nominal_dn_mm: NominalDnMm(dn),
                    outer_diameter_mm: (t > 0.).then_some(DiameterMm(d)),
                    wall_thickness_mm: (t > 0.).then_some(ThicknessMm(t)),
                    inner_diameter_mm: DiameterMm(d - 2. * t),
                    bore_basis: basis,
                    pressure_rating: (material == Pe100).then(|| "PN 1.0 MPa".into()),
                    default_roughness: roughness,
                    max_working_pressure_pa: None,
                    unit_price_cny_per_m: None,
                })
            }
        }
        Self(specs)
    }
}
impl PipeCatalog {
    pub fn all(&self) -> &[PipeSpecification] {
        &self.0
    }
    pub fn by_material(&self, material: Material) -> impl Iterator<Item = &PipeSpecification> {
        self.0.iter().filter(move |s| s.material == material)
    }
    /// 无分配迭代指定系列的规格。
    pub fn iter_series<'a, 'b>(
        &'a self,
        series: &'b str,
    ) -> impl Iterator<Item = &'a PipeSpecification> + use<'a, 'b> {
        self.0
            .iter()
            .filter(move |s| s.series.eq_ignore_ascii_case(series))
    }
    pub fn by_series(&self, series: &str) -> Vec<&PipeSpecification> {
        self.iter_series(series).collect()
    }
    pub fn step(&self, series: &str, dn: NominalDnMm, step: i32) -> Result<&PipeSpecification> {
        let rows = self.by_series(series);
        let index = rows
            .iter()
            .position(|s| s.nominal_dn_mm == dn)
            .ok_or_else(|| format!("unknown {series} DN{}", dn.0))?;
        index
            .checked_add_signed(step as isize)
            .and_then(|i| rows.get(i))
            .copied()
            .ok_or_else(|| format!("{series} step out of range"))
    }
    /// 优先精确匹配 DN 或内径。英制名义尺寸允许近似映射，超出 3% 拒绝猜测。
    pub fn step_diameter(
        &self,
        series: &str,
        diameter: DiameterMm,
        step: i32,
    ) -> Result<&PipeSpecification> {
        let diff = |s: &&PipeSpecification| {
            (s.inner_diameter_mm.0 - diameter.0)
                .abs()
                .min((s.nominal_dn_mm.0 as f64 - diameter.0).abs())
        };
        let base = self
            .by_series(series)
            .into_iter()
            .min_by(|a, b| diff(a).total_cmp(&diff(b)))
            .filter(|s| diameter.0.is_finite() && diff(s) <= 0.03 * diameter.0)
            .ok_or_else(|| format!("no {series} match for {} mm", diameter.0))?;
        self.step(series, base.nominal_dn_mm, step)
    }
}
