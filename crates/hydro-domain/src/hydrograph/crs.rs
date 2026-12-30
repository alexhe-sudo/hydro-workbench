//! Coordinate Reference System (CRS), unit policy, vertical datum, and 2D similarity
//! control-point registration for HydroGraph IR.
//!
//! Strictly separates three coordinate spaces:
//! 1. Source coordinates (original provenance & audit)
//! 2. Engineering planar coordinates in meters (distance, length, tolerance, slope, topology)
//! 3. Map display coordinates (WGS84 lon/lat or normalized planar for MapLibre / WebGL2)
//!
//! Never computes metric pipe length from raw lon/lat degree deltas or Web Mercator distortion.

use crate::Result;
use crate::hydrograph::raw::Point2D;
use crate::units::FOOT_M;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum AxisOrder {
    /// Standard mathematical / CAD X=East, Y=North (or Lon, Lat).
    EastNorth,
    /// Chinese surveying / Gauss-Kruger convention X=North, Y=East (or Lat, Lon).
    NorthEast,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum LengthUnit {
    Millimeters,
    Centimeters,
    Meters,
    Kilometers,
    Inches,
    Feet,
}

impl LengthUnit {
    #[must_use]
    pub fn to_meters_factor(self) -> f64 {
        match self {
            Self::Millimeters => 0.001,
            Self::Centimeters => 0.01,
            Self::Meters => 1.0,
            Self::Kilometers => 1000.0,
            Self::Inches => 0.0254,
            Self::Feet => FOOT_M,
        }
    }

    #[must_use]
    pub fn to_meters(self, value: f64) -> f64 {
        value * self.to_meters_factor()
    }
}

#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HorizontalCrs {
    Unknown,
    LocalEngineering,
    Geographic {
        epsg: u32,
    },
    Projected {
        epsg: u32,
        #[serde(default)]
        central_meridian_deg: Option<i32>,
        #[serde(default)]
        false_easting_m: Option<i64>,
        #[serde(default)]
        zone_width_deg: Option<u8>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ControlPoint {
    pub label: String,
    pub source_x: f64,
    pub source_y: f64,
    pub target_x_m: f64,
    pub target_y_m: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ControlPointResidual {
    pub label: String,
    pub dx_m: f64,
    pub dy_m: f64,
    pub error_m: f64,
}

/// 2D similarity transform:
///   X = a * x - b * y + tx
///   Y = b * x + a * y + ty
/// where scale = sqrt(a^2 + b^2), rotation_rad = atan2(b, a).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SimilarityTransform2D {
    pub a: f64,
    pub b: f64,
    pub tx: f64,
    pub ty: f64,
    pub scale: f64,
    pub rotation_deg: f64,
    pub residuals: Vec<ControlPointResidual>,
    pub rmse_m: f64,
    pub max_error_m: f64,
    /// True ONLY when >= 3 non-degenerate control points exist; 2-point exact fit never claims
    /// independent accuracy validation.
    pub independent_check_valid: bool,
}

impl SimilarityTransform2D {
    #[must_use]
    pub fn apply(&self, x: f64, y: f64) -> Point2D {
        Point2D {
            x: self.a * x - self.b * y + self.tx,
            y: self.b * x + self.a * y + self.ty,
        }
    }
}

/// Fits a least-squares 2D similarity transform from >= 2 distinct non-degenerate control points.
pub fn fit_similarity_transform_2d(points: &[ControlPoint]) -> Result<SimilarityTransform2D> {
    if points.len() < 2 {
        return Err("二维相似变换至少需要 2 个不同且不退化的控制点".into());
    }
    for p in points {
        if !p.source_x.is_finite()
            || !p.source_y.is_finite()
            || !p.target_x_m.is_finite()
            || !p.target_y_m.is_finite()
        {
            return Err(format!("控制点 {} 包含非有限数值", p.label));
        }
    }
    let n = points.len() as f64;
    let mean_sx = points.iter().map(|p| p.source_x).sum::<f64>() / n;
    let mean_sy = points.iter().map(|p| p.source_y).sum::<f64>() / n;
    let mean_tx = points.iter().map(|p| p.target_x_m).sum::<f64>() / n;
    let mean_ty = points.iter().map(|p| p.target_y_m).sum::<f64>() / n;

    let mut denom = 0.0;
    let mut num_a = 0.0;
    let mut num_b = 0.0;
    for p in points {
        let sx = p.source_x - mean_sx;
        let sy = p.source_y - mean_sy;
        let tx = p.target_x_m - mean_tx;
        let ty = p.target_y_m - mean_ty;
        denom += sx * sx + sy * sy;
        num_a += sx * tx + sy * ty;
        num_b += sx * ty - sy * tx;
    }
    if denom < 1e-12 {
        return Err("控制点源坐标重合或退化，无法确定相似变换".into());
    }
    let a = num_a / denom;
    let b = num_b / denom;
    let scale = a.hypot(b);
    if !scale.is_finite() || scale < 1e-12 {
        return Err("控制点目标坐标退化（尺度接近零），无法确定相似变换".into());
    }
    let tx = mean_tx - (a * mean_sx - b * mean_sy);
    let ty = mean_ty - (b * mean_sx + a * mean_sy);
    let rotation_deg = b.atan2(a).to_degrees();

    let mut residuals = Vec::with_capacity(points.len());
    let mut sq_sum = 0.0;
    let mut max_error_m = 0.0f64;
    for p in points {
        let px = a * p.source_x - b * p.source_y + tx;
        let py = b * p.source_x + a * p.source_y + ty;
        let dx = px - p.target_x_m;
        let dy = py - p.target_y_m;
        let err = dx.hypot(dy);
        sq_sum += err * err;
        if err > max_error_m {
            max_error_m = err;
        }
        residuals.push(ControlPointResidual {
            label: p.label.clone(),
            dx_m: dx,
            dy_m: dy,
            error_m: err,
        });
    }
    let rmse_m = (sq_sum / n).sqrt();

    Ok(SimilarityTransform2D {
        a,
        b,
        tx,
        ty,
        scale,
        rotation_deg,
        residuals,
        rmse_m,
        max_error_m,
        independent_check_valid: points.len() >= 3,
    })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CrsDefinition {
    pub horizontal: HorizontalCrs,
    pub axis_order: AxisOrder,
    pub horizontal_unit: LengthUnit,
    #[serde(default)]
    pub vertical_datum: Option<String>,
    #[serde(default)]
    pub vertical_unit: Option<LengthUnit>,
    #[serde(default)]
    pub control_points: Vec<ControlPoint>,
    #[serde(default)]
    pub max_allowed_rmse_m: Option<f64>,
    #[serde(default)]
    pub similarity_transform: Option<SimilarityTransform2D>,
}

impl Default for CrsDefinition {
    fn default() -> Self {
        Self {
            horizontal: HorizontalCrs::LocalEngineering,
            axis_order: AxisOrder::EastNorth,
            horizontal_unit: LengthUnit::Meters,
            vertical_datum: None,
            vertical_unit: Some(LengthUnit::Meters),
            control_points: Vec::new(),
            max_allowed_rmse_m: None,
            similarity_transform: None,
        }
    }
}

/// Validates CRS definition and computes/checks similarity transform if control points are supplied.
pub fn validate_and_resolve_crs(crs: &CrsDefinition) -> Result<CrsDefinition> {
    let mut resolved = crs.clone();
    match &crs.horizontal {
        HorizontalCrs::Unknown => {
            return Err(
                "水平坐标系为 Unknown，必须先明确本地工程平面、地理坐标或投影坐标系".into(),
            );
        }
        HorizontalCrs::Geographic { epsg } => {
            if *epsg != 4326 && *epsg != 4490 {
                return Err(format!(
                    "地理坐标系 EPSG:{epsg} 尚未经过独立控制点验证，仅支持 EPSG:4326 (WGS84) 或 EPSG:4490 (CGCS2000)"
                ));
            }
        }
        HorizontalCrs::Projected {
            epsg,
            central_meridian_deg,
            false_easting_m,
            ..
        } => {
            if central_meridian_deg.is_none() && !is_known_cgcs2000_gauss_kruger_epsg(*epsg) {
                return Err(format!(
                    "投影坐标系 EPSG:{epsg} 缺少中央经线参数且不在内置已验证 CGCS2000 高斯-克吕格分带列表中，已阻断合并"
                ));
            }
            if let Some(fe) = false_easting_m
                && *fe < 0
            {
                return Err("投影假东移 false_easting_m 不能为负数".into());
            }
        }
        HorizontalCrs::LocalEngineering => {}
    }

    if !crs.control_points.is_empty() {
        let fitted = fit_similarity_transform_2d(&crs.control_points)?;
        if let Some(limit) = crs.max_allowed_rmse_m {
            if !limit.is_finite() || limit <= 0.0 {
                return Err("控制点允许最大误差 max_allowed_rmse_m 必须为正数".into());
            }
            if fitted.rmse_m > limit || fitted.max_error_m > limit * 1.5 {
                return Err(format!(
                    "控制点配准误差超限：RMSE={:.4} m（限值 {:.4} m），最大残差={:.4} m",
                    fitted.rmse_m, limit, fitted.max_error_m
                ));
            }
        }
        resolved.similarity_transform = Some(fitted);
    }
    Ok(resolved)
}

#[must_use]
pub fn is_known_cgcs2000_gauss_kruger_epsg(epsg: u32) -> bool {
    // CGCS2000 3-degree Gauss-Kruger zones (EPSG:4513..=4554) and 6-degree zones (EPSG:4491..=4512)
    (4491..=4554).contains(&epsg)
}

/// Converts raw source `(x, y)` into engineering planar coordinates in meters.
///
/// For Geographic inputs (EPSG:4326 / 4490), projects around `origin_lon_lat` using a local
/// tangent ellipsoidal metric projection (CGCS2000/WGS84 radii of curvature M, N) so metric
/// lengths and tolerances are accurate to sub-centimeter over urban extents without Web Mercator
/// distortion.
pub fn source_to_engineering_m(
    raw_x: f64,
    raw_y: f64,
    crs: &CrsDefinition,
    geo_origin_lon_lat: Option<(f64, f64)>,
) -> Result<Point2D> {
    if !raw_x.is_finite() || !raw_y.is_finite() {
        return Err("原始坐标包含 NaN 或 Infinity".into());
    }
    let (e_raw, n_raw) = match crs.axis_order {
        AxisOrder::EastNorth => (raw_x, raw_y),
        AxisOrder::NorthEast => (raw_y, raw_x),
    };
    if let Some(tf) = &crs.similarity_transform {
        return Ok(tf.apply(e_raw, n_raw));
    }
    match &crs.horizontal {
        HorizontalCrs::Unknown => Err("未知坐标系无法换算至工程平面米坐标".into()),
        HorizontalCrs::LocalEngineering | HorizontalCrs::Projected { .. } => Ok(Point2D {
            x: crs.horizontal_unit.to_meters(e_raw),
            y: crs.horizontal_unit.to_meters(n_raw),
        }),
        HorizontalCrs::Geographic { .. } => {
            if !(-180.0..=180.0).contains(&e_raw) || !(-90.0..=90.0).contains(&n_raw) {
                return Err(format!("地理经纬度越界: lon={e_raw}, lat={n_raw}"));
            }
            let (lon0, lat0) = geo_origin_lon_lat.unwrap_or((e_raw, n_raw));
            Ok(geographic_to_local_tangent_m(e_raw, n_raw, lon0, lat0))
        }
    }
}

/// Ellipsoidal local tangent-plane projection (WGS84 / CGCS2000 a = 6378137 m, f = 1/298.257222101).
#[must_use]
pub fn geographic_to_local_tangent_m(
    lon_deg: f64,
    lat_deg: f64,
    lon0_deg: f64,
    lat0_deg: f64,
) -> Point2D {
    const A: f64 = 6_378_137.0;
    const E2: f64 = 0.006_694_380_022_900_788;
    let lat0 = lat0_deg * PI / 180.0;
    let sin_lat = lat0.sin();
    let cos_lat = lat0.cos();
    let denom = (1.0 - E2 * sin_lat * sin_lat).sqrt();
    let nu = A / denom;
    let rho = A * (1.0 - E2) / (denom * denom * denom);
    let d_lon = (lon_deg - lon0_deg) * PI / 180.0;
    let d_lat = (lat_deg - lat0_deg) * PI / 180.0;
    Point2D {
        x: d_lon * nu * cos_lat,
        y: d_lat * rho,
    }
}

/// Checks whether two CRS definitions can be safely merged into a common engineering coordinate space.
pub fn ensure_crs_merge_compatible(a: &CrsDefinition, b: &CrsDefinition) -> Result<()> {
    if matches!(a.horizontal, HorizontalCrs::Unknown)
        || matches!(b.horizontal, HorizontalCrs::Unknown)
    {
        return Err("存在 Unknown 水平坐标系，禁止跨来源空间合并".into());
    }
    if a.horizontal != b.horizontal
        && a.similarity_transform.is_none()
        && b.similarity_transform.is_none()
    {
        return Err(format!(
            "跨来源水平坐标系不一致（{:?} vs {:?}）且未配置经验证的控制点配准变换，已阻断合并",
            a.horizontal, b.horizontal
        ));
    }
    if a.vertical_datum.is_some()
        && b.vertical_datum.is_some()
        && a.vertical_datum != b.vertical_datum
    {
        return Err(format!(
            "跨来源高程基准不一致（{:?} vs {:?}），禁止未经高程换算直接合并",
            a.vertical_datum, b.vertical_datum
        ));
    }
    Ok(())
}
