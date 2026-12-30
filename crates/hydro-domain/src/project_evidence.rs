//! 0D4 项目资料结构化导入复核队列、可配置地方暴雨强度公式与显式单位换算。
//!
//! 无 I/O：输入为已冻结来源哈希与结构化条目。所有条目必须逐条保留项目、来源哈希、
//! 页表定位、原值与原单位、换算记录和审计链；低置信、冲突、缺证等条目进入待复核
//! 状态，只有通过 [`ReviewQueue::confirm`] 产生收据的条目才能进入正式输入
//! [`FormalEvidenceSet`]。本模块不修改任何模型或评价充分性，调用方只能显式读取
//! 正式输入后自行决定是否应用。
//!
//! 地方暴雨强度公式仅接受调用方配置的参数与范围，内置测试样例均为自编虚构数据，
//! 不包含任何真实城市系数。

use crate::Result;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};

pub const PROJECT_EVIDENCE_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_CONFIDENCE_THRESHOLD: f64 = 0.8;

/// 计算字节内容的 BLAKE3 十六进制摘要。
pub fn blake3_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

fn canonical_hash<T: Serialize>(value: &T) -> Result<String> {
    let bytes =
        serde_json::to_vec(value).map_err(|e| format!("无法规范化序列化证据内容用于哈希: {e}"))?;
    Ok(blake3_hex(&bytes))
}

fn approx_eq(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-12 * a.abs().max(b.abs()).max(1.0)
}

/// 校验 ISO 日期 `YYYY-MM-DD`（含闰年与月天数）。
pub fn validate_iso_date(date: &str) -> Result<()> {
    let bytes = date.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return Err(format!("日期必须为 YYYY-MM-DD 格式: {date:?}"));
    }
    for (i, b) in bytes.iter().enumerate() {
        if i != 4 && i != 7 && !b.is_ascii_digit() {
            return Err(format!("日期包含非数字字符: {date:?}"));
        }
    }
    let year: u32 = date[0..4]
        .parse()
        .map_err(|_| format!("非法年份: {date:?}"))?;
    let month: u32 = date[5..7]
        .parse()
        .map_err(|_| format!("非法月份: {date:?}"))?;
    let day: u32 = date[8..10]
        .parse()
        .map_err(|_| format!("非法日: {date:?}"))?;
    if year == 0 || !(1..=12).contains(&month) {
        return Err(format!("日期越界: {date:?}"));
    }
    let leap = (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400);
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => 0,
    };
    if day == 0 || day > max_day {
        return Err(format!("日期越界: {date:?}"));
    }
    Ok(())
}

/// 校验文本只包含合法 XML 1.0 字符；`allow_line_breaks` 为真时允许 \n、\r、\t。
/// 拒绝其他控制字符及无效 XML 字符（U+FFFE/U+FFFF），保留合法 Unicode。
pub fn validate_text_chars(label: &str, value: &str, allow_line_breaks: bool) -> Result<()> {
    for c in value.chars() {
        let allowed_ws = allow_line_breaks && matches!(c, '\n' | '\r' | '\t');
        let invalid = (c.is_control() && !allowed_ws) || matches!(c, '\u{FFFE}' | '\u{FFFF}');
        if invalid {
            return Err(format!(
                "{label}包含非法控制字符或无效 XML 字符: U+{:04X}",
                c as u32
            ));
        }
    }
    Ok(())
}

pub const INGEST_AUDIT_NOTE: &str = "结构化导入，等待人工复核";

fn validate_identifier(label: &str, value: &str) -> Result<()> {
    if value.is_empty() || value.trim() != value {
        return Err(format!("{label} 不能为空或包含首尾空白"));
    }
    if value.len() > 128 {
        return Err(format!("{label} 过长（最多 128 字节）"));
    }
    if value.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(format!("{label} 不得包含空白或控制字符"));
    }
    validate_text_chars(label, value, false)?;
    Ok(())
}

fn is_blake3_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum QuantityKind {
    Length,
    Flow,
    Pressure,
    RainfallIntensity,
    Duration,
    UnitPrice,
    ReturnPeriod,
    Dimensionless,
}

/// 显式单位枚举；每种单位归属唯一物理量类型并声明到 SI 基准单位的换算系数。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    Meter,
    Millimeter,
    Centimeter,
    CubicMeterPerSecond,
    CubicMeterPerHour,
    LiterPerSecond,
    LiterPerMinute,
    Pascal,
    Kilopascal,
    Megapascal,
    MillimeterPerHour,
    MillimeterPerMinute,
    LiterPerSecondPerHectare,
    Second,
    Minute,
    Hour,
    Cny,
    CnyTenThousand,
    Year,
    One,
}

impl Unit {
    pub fn kind(self) -> QuantityKind {
        match self {
            Self::Meter | Self::Millimeter | Self::Centimeter => QuantityKind::Length,
            Self::CubicMeterPerSecond
            | Self::CubicMeterPerHour
            | Self::LiterPerSecond
            | Self::LiterPerMinute => QuantityKind::Flow,
            Self::Pascal | Self::Kilopascal | Self::Megapascal => QuantityKind::Pressure,
            Self::MillimeterPerHour
            | Self::MillimeterPerMinute
            | Self::LiterPerSecondPerHectare => QuantityKind::RainfallIntensity,
            Self::Second | Self::Minute | Self::Hour => QuantityKind::Duration,
            Self::Cny | Self::CnyTenThousand => QuantityKind::UnitPrice,
            Self::Year => QuantityKind::ReturnPeriod,
            Self::One => QuantityKind::Dimensionless,
        }
    }

    pub fn symbol(self) -> &'static str {
        match self {
            Self::Meter => "m",
            Self::Millimeter => "mm",
            Self::Centimeter => "cm",
            Self::CubicMeterPerSecond => "m3/s",
            Self::CubicMeterPerHour => "m3/h",
            Self::LiterPerSecond => "L/s",
            Self::LiterPerMinute => "L/min",
            Self::Pascal => "Pa",
            Self::Kilopascal => "kPa",
            Self::Megapascal => "MPa",
            Self::MillimeterPerHour => "mm/h",
            Self::MillimeterPerMinute => "mm/min",
            Self::LiterPerSecondPerHectare => "L/(s·ha)",
            Self::Second => "s",
            Self::Minute => "min",
            Self::Hour => "h",
            Self::Cny => "CNY",
            Self::CnyTenThousand => "CNY_10K",
            Self::Year => "a",
            Self::One => "1",
        }
    }

    /// 相对 SI 基准单位的乘数（仅线性换算，不含偏移）。
    pub fn base_factor(self) -> f64 {
        match self {
            Self::Meter
            | Self::CubicMeterPerSecond
            | Self::Pascal
            | Self::MillimeterPerHour
            | Self::Second
            | Self::Cny
            | Self::Year
            | Self::One => 1.0,
            Self::Millimeter => 0.001,
            Self::Centimeter => 0.01,
            Self::CubicMeterPerHour => 1.0 / 3600.0,
            Self::LiterPerSecond => 0.001,
            Self::LiterPerMinute => 0.001 / 60.0,
            Self::Kilopascal => 1000.0,
            Self::Megapascal => 1_000_000.0,
            Self::MillimeterPerMinute => 60.0,
            // 1 L/(s·ha) = 0.001 m3/s / 10000 m2 = 0.36 mm/h
            Self::LiterPerSecondPerHectare => 0.36,
            Self::Minute => 60.0,
            Self::Hour => 3600.0,
            Self::CnyTenThousand => 10_000.0,
        }
    }

    pub fn si_unit(self) -> Self {
        match self.kind() {
            QuantityKind::Length => Self::Meter,
            QuantityKind::Flow => Self::CubicMeterPerSecond,
            QuantityKind::Pressure => Self::Pascal,
            QuantityKind::RainfallIntensity => Self::MillimeterPerHour,
            QuantityKind::Duration => Self::Second,
            QuantityKind::UnitPrice => Self::Cny,
            QuantityKind::ReturnPeriod => Self::Year,
            QuantityKind::Dimensionless => Self::One,
        }
    }
}

/// 一次显式单位换算的完整审计记录。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ConversionRecord {
    pub original_value: f64,
    pub from: Unit,
    pub to: Unit,
    pub factor: f64,
    pub offset: f64,
    pub converted_value: f64,
}

impl ConversionRecord {
    pub fn validate(&self) -> Result<()> {
        let expected = convert_quantity(self.original_value, self.from, self.to)?;
        if expected.from != self.from || expected.to != self.to {
            return Err("换算记录单位不一致".into());
        }
        if !approx_eq(self.factor, expected.factor)
            || !approx_eq(self.offset, expected.offset)
            || !approx_eq(self.converted_value, expected.converted_value)
        {
            return Err("换算记录与声明的原值/单位不一致".into());
        }
        Ok(())
    }
}

/// 显式单位换算入口；拒绝非有限值与跨物理量类型换算。
pub fn convert_quantity(value: f64, from: Unit, to: Unit) -> Result<ConversionRecord> {
    if !value.is_finite() {
        return Err(format!("待换算数值非有限: {value:?}"));
    }
    if from.kind() != to.kind() {
        return Err(format!(
            "单位类型不匹配，拒绝换算: {} ({:?}) -> {} ({:?})",
            from.symbol(),
            from.kind(),
            to.symbol(),
            to.kind()
        ));
    }
    let factor = from.base_factor() / to.base_factor();
    let offset = 0.0;
    let converted_value = value * factor + offset;
    if !factor.is_finite() || !converted_value.is_finite() {
        return Err(format!(
            "换算结果非有限: {value:?} {} -> {}",
            from.symbol(),
            to.symbol()
        ));
    }
    Ok(ConversionRecord {
        original_value: value,
        from,
        to,
        factor,
        offset,
        converted_value,
    })
}

/// 保留原值文本、原值数值、原单位与 SI 换算记录的单个量化值。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ValueRecord {
    pub raw_text: String,
    pub raw_value: f64,
    pub original_unit: Unit,
    pub si_value: f64,
    pub si_unit: Unit,
    pub conversion: ConversionRecord,
}

impl ValueRecord {
    pub fn new(raw_text: impl Into<String>, raw_value: f64, original_unit: Unit) -> Result<Self> {
        let raw_text = raw_text.into();
        if raw_text.trim().is_empty() || raw_text.len() > 500 {
            return Err("量化值必须保留非空且不超过 500 字节的原值文本".into());
        }
        validate_text_chars("量化值原值文本", &raw_text, false)?;
        let si_unit = original_unit.si_unit();
        let conversion = convert_quantity(raw_value, original_unit, si_unit)?;
        Ok(Self {
            raw_text,
            raw_value,
            original_unit,
            si_value: conversion.converted_value,
            si_unit,
            conversion,
        })
    }

    pub fn validate(&self) -> Result<()> {
        if self.raw_text.trim().is_empty() || self.raw_text.len() > 500 {
            return Err("量化值缺少原值文本或超过 500 字节".into());
        }
        validate_text_chars("量化值原值文本", &self.raw_text, false)?;
        if !self.raw_value.is_finite() || !self.si_value.is_finite() {
            return Err("量化值包含非有限数值".into());
        }
        if self.original_unit.kind() != self.si_unit.kind()
            || self.si_unit != self.original_unit.si_unit()
        {
            return Err(format!(
                "量化值 SI 单位声明不一致: {} -> {}",
                self.original_unit.symbol(),
                self.si_unit.symbol()
            ));
        }
        self.conversion.validate()?;
        if self.conversion.original_value != self.raw_value
            || self.conversion.from != self.original_unit
            || self.conversion.to != self.si_unit
            || !approx_eq(self.conversion.converted_value, self.si_value)
        {
            return Err("量化值与其换算记录不一致".into());
        }
        Ok(())
    }
}

/// 冻结的来源文件指纹。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EvidenceSource {
    pub file_name: String,
    pub content_blake3: String,
}

impl EvidenceSource {
    pub fn from_bytes(file_name: impl Into<String>, bytes: &[u8]) -> Result<Self> {
        let source = Self {
            file_name: file_name.into(),
            content_blake3: blake3_hex(bytes),
        };
        source.validate()?;
        Ok(source)
    }

    pub fn from_hash(
        file_name: impl Into<String>,
        content_blake3: impl Into<String>,
    ) -> Result<Self> {
        let source = Self {
            file_name: file_name.into(),
            content_blake3: content_blake3.into(),
        };
        source.validate()?;
        Ok(source)
    }

    pub fn validate(&self) -> Result<()> {
        if self.file_name.trim().is_empty() || self.file_name.len() > 500 {
            return Err("来源文件名不能为空且不得超过 500 字节".into());
        }
        if self.file_name.chars().any(char::is_control) {
            return Err("来源文件名不得包含控制字符".into());
        }
        validate_text_chars("来源文件名", &self.file_name, false)?;
        if !is_blake3_hex(&self.content_blake3) {
            return Err("来源哈希必须为 64 位小写十六进制 BLAKE3 摘要".into());
        }
        Ok(())
    }
}

/// 页码/表号/行号/条目定位；允许缺省以便缺证进入复核队列，但会标记缺证。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PageTableRef {
    pub page: Option<u32>,
    pub table: Option<String>,
    pub row: Option<u32>,
    pub item: Option<String>,
}

impl PageTableRef {
    pub fn new(
        page: Option<u32>,
        table: Option<impl Into<String>>,
        row: Option<u32>,
        item: Option<impl Into<String>>,
    ) -> Self {
        Self {
            page,
            table: table.map(Into::into),
            row,
            item: item.map(Into::into),
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.page == Some(0) {
            return Err("页码必须从 1 开始".into());
        }
        if self.row == Some(0) {
            return Err("行号必须从 1 开始".into());
        }
        if let Some(table) = &self.table
            && (table.trim().is_empty() || table.len() > 200 || table.chars().any(char::is_control))
        {
            return Err("表号不能为空、过长或包含控制字符".into());
        }
        if let Some(item) = &self.item
            && (item.trim().is_empty() || item.len() > 200 || item.chars().any(char::is_control))
        {
            return Err("条目定位不能为空、过长或包含控制字符".into());
        }
        if let Some(table) = &self.table {
            validate_text_chars("表号", table, false)?;
        }
        if let Some(item) = &self.item {
            validate_text_chars("条目定位", item, false)?;
        }
        Ok(())
    }

    fn is_missing(&self) -> bool {
        self.page.is_none() && self.table.is_none()
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    FeasibilityStudy,
    DrawingReviewComment,
    LocalStormFormula,
    PumpCurve,
    CostTable,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FeasibilityStudyPayload {
    pub conclusion: String,
    pub design_return_period: Option<ValueRecord>,
    pub design_standard: Option<String>,
    pub reference_clause: Option<String>,
}

impl FeasibilityStudyPayload {
    pub fn validate(&self) -> Result<()> {
        if self.conclusion.trim().is_empty() || self.conclusion.len() > 4000 {
            return Err("可研结论不能为空且不得超过 4000 字节".into());
        }
        if let Some(value) = &self.design_return_period {
            value.validate()?;
            if value.original_unit.kind() != QuantityKind::ReturnPeriod {
                return Err("设计重现期必须使用年（a）单位".into());
            }
            if !(value.si_value > 0.0 && value.si_value <= 1000.0) {
                return Err(format!(
                    "设计重现期越域: {} a 超出 (0, 1000]",
                    value.si_value
                ));
            }
        }
        validate_text_chars("可研结论", &self.conclusion, true)?;
        for (label, text) in [
            ("设计标准", &self.design_standard),
            ("引用条款", &self.reference_clause),
        ] {
            if let Some(text) = text
                && (text.trim().is_empty() || text.len() > 500)
            {
                return Err(format!("{label}不得为空或过长"));
            }
            if let Some(text) = text {
                validate_text_chars(label, text, true)?;
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct DrawingReviewCommentPayload {
    pub comment_no: String,
    pub target: String,
    pub requirement: String,
    pub response: Option<String>,
    pub closed: bool,
}

impl DrawingReviewCommentPayload {
    pub fn validate(&self) -> Result<()> {
        for (label, text) in [
            ("审图意见编号", &self.comment_no),
            ("审图对象", &self.target),
            ("审图要求", &self.requirement),
        ] {
            if text.trim().is_empty() || text.len() > 2000 {
                return Err(format!("{label}不能为空且不得超过 2000 字节"));
            }
        }
        validate_text_chars("审图意见编号", &self.comment_no, false)?;
        validate_text_chars("审图对象", &self.target, true)?;
        validate_text_chars("审图要求", &self.requirement, true)?;
        if let Some(response) = &self.response
            && (response.trim().is_empty() || response.len() > 2000)
        {
            return Err("审图回复不得为空或过长".into());
        }
        if let Some(response) = &self.response {
            validate_text_chars("审图回复", response, true)?;
        }
        Ok(())
    }
}

/// 地方暴雨强度公式参数：i = a * (1 + c * lg T) / (t + b)^n。
/// `a` 的单位为 `coefficient_unit`，`b` 与 `t` 的单位为 `time_unit`，`c`、`n` 无量纲。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StormFormulaParams {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub n: f64,
}

impl StormFormulaParams {
    pub fn validate(&self) -> Result<()> {
        for (name, v) in [("a", self.a), ("b", self.b), ("c", self.c), ("n", self.n)] {
            if !v.is_finite() {
                return Err(format!("暴雨公式参数 {name} 非有限: {v:?}"));
            }
        }
        if self.a <= 0.0 || self.a > 1e6 {
            return Err(format!("暴雨公式参数 a 越域: {}", self.a));
        }
        if self.b < 0.0 || self.b > 1e6 {
            return Err(format!("暴雨公式参数 b 越域: {}", self.b));
        }
        if self.c < 0.0 || self.c > 1e3 {
            return Err(format!("暴雨公式参数 c 越域: {}", self.c));
        }
        if !(self.n > 0.0 && self.n < 2.0) {
            return Err(format!("暴雨公式参数 n 越域（要求 0<n<2）: {}", self.n));
        }
        Ok(())
    }
}

/// 公式适用范围与有效期（基准日约束）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StormFormulaScope {
    pub region_label: String,
    pub min_return_period_years: f64,
    pub max_return_period_years: f64,
    pub min_duration_minutes: f64,
    pub max_duration_minutes: f64,
    pub effective_from: String,
    pub effective_until: Option<String>,
}

impl StormFormulaScope {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        region_label: impl Into<String>,
        min_return_period_years: f64,
        max_return_period_years: f64,
        min_duration_minutes: f64,
        max_duration_minutes: f64,
        effective_from: impl Into<String>,
        effective_until: Option<impl Into<String>>,
    ) -> Result<Self> {
        let scope = Self {
            region_label: region_label.into(),
            min_return_period_years,
            max_return_period_years,
            min_duration_minutes,
            max_duration_minutes,
            effective_from: effective_from.into(),
            effective_until: effective_until.map(Into::into),
        };
        scope.validate()?;
        Ok(scope)
    }

    pub fn validate(&self) -> Result<()> {
        if self.region_label.trim().is_empty() || self.region_label.len() > 200 {
            return Err("公式适用地区标识不能为空且不得超过 200 字节".into());
        }
        if self.region_label.chars().any(char::is_control) {
            return Err("公式适用地区标识不得包含控制字符".into());
        }
        validate_text_chars("公式适用地区标识", &self.region_label, false)?;
        for (name, v) in [
            ("最小重现期", self.min_return_period_years),
            ("最大重现期", self.max_return_period_years),
            ("最短历时", self.min_duration_minutes),
            ("最长历时", self.max_duration_minutes),
        ] {
            if !v.is_finite() {
                return Err(format!("适用范围 {name} 非有限"));
            }
        }
        if !(self.min_return_period_years > 0.0
            && self.min_return_period_years <= self.max_return_period_years
            && self.max_return_period_years <= 1000.0)
        {
            return Err(format!(
                "重现期范围非法: [{}, {}]",
                self.min_return_period_years, self.max_return_period_years
            ));
        }
        if !(self.min_duration_minutes > 0.0
            && self.min_duration_minutes <= self.max_duration_minutes
            && self.max_duration_minutes <= 10080.0)
        {
            return Err(format!(
                "历时范围非法: [{}, {}] min",
                self.min_duration_minutes, self.max_duration_minutes
            ));
        }
        validate_iso_date(&self.effective_from)?;
        if let Some(until) = &self.effective_until {
            validate_iso_date(until)?;
            if until <= &self.effective_from {
                return Err(format!(
                    "公式失效日 {} 必须晚于生效日 {}",
                    until, self.effective_from
                ));
            }
        }
        Ok(())
    }

    pub fn covers_date(&self, date: &str) -> bool {
        validate_iso_date(date).is_ok()
            && date >= self.effective_from.as_str()
            && self
                .effective_until
                .as_deref()
                .is_none_or(|until| date <= until)
    }

    pub fn check(
        &self,
        return_period_years: f64,
        duration_minutes: f64,
        on_date: &str,
    ) -> Result<()> {
        self.validate()?;
        validate_iso_date(on_date)?;
        if !return_period_years.is_finite() || return_period_years <= 0.0 {
            return Err(format!("重现期非法: {return_period_years:?}"));
        }
        if !duration_minutes.is_finite() || duration_minutes <= 0.0 {
            return Err(format!("历时非法: {duration_minutes:?}"));
        }
        if return_period_years < self.min_return_period_years
            || return_period_years > self.max_return_period_years
        {
            return Err(format!(
                "重现期 {return_period_years} a 超出公式适用范围 [{}, {}] a",
                self.min_return_period_years, self.max_return_period_years
            ));
        }
        if duration_minutes < self.min_duration_minutes
            || duration_minutes > self.max_duration_minutes
        {
            return Err(format!(
                "历时 {duration_minutes} min 超出公式适用范围 [{}, {}] min",
                self.min_duration_minutes, self.max_duration_minutes
            ));
        }
        if on_date < self.effective_from.as_str()
            || self
                .effective_until
                .as_deref()
                .is_some_and(|until| on_date > until)
        {
            return Err(format!(
                "日期 {on_date} 不在公式有效期 {}..={} 内",
                self.effective_from,
                self.effective_until.as_deref().unwrap_or("长期")
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StormFormulaPayload {
    pub formula_id: String,
    pub scope: StormFormulaScope,
    pub params: StormFormulaParams,
    /// 参数 a 对应的降雨强度单位，必须为降雨强度单位。
    pub coefficient_unit: Unit,
    /// 参数 b 与历时 t 使用的单位，必须为时间单位。
    pub time_unit: Unit,
    pub source_note: String,
}

impl StormFormulaPayload {
    pub fn new(
        formula_id: impl Into<String>,
        scope: StormFormulaScope,
        params: StormFormulaParams,
        coefficient_unit: Unit,
        time_unit: Unit,
        source_note: impl Into<String>,
    ) -> Result<Self> {
        let payload = Self {
            formula_id: formula_id.into(),
            scope,
            params,
            coefficient_unit,
            time_unit,
            source_note: source_note.into(),
        };
        payload.validate()?;
        Ok(payload)
    }

    pub fn validate(&self) -> Result<()> {
        validate_identifier("公式编号", &self.formula_id)?;
        if self.coefficient_unit.kind() != QuantityKind::RainfallIntensity {
            return Err(format!(
                "暴雨公式系数单位必须为降雨强度单位，实际为 {}",
                self.coefficient_unit.symbol()
            ));
        }
        if self.time_unit.kind() != QuantityKind::Duration {
            return Err(format!(
                "暴雨公式历时单位必须为时间单位，实际为 {}",
                self.time_unit.symbol()
            ));
        }
        if self.source_note.trim().is_empty() || self.source_note.len() > 2000 {
            return Err("暴雨公式来源说明不能为空且不得超过 2000 字节".into());
        }
        validate_text_chars("暴雨公式来源说明", &self.source_note, true)?;
        self.params.validate()?;
        self.scope.validate()?;
        Ok(())
    }

    /// 按给定重现期、历时与基准日计算暴雨强度，显式换算输入/输出单位并校验适用范围。
    pub fn intensity(&self, query: &StormIntensityQuery) -> Result<StormIntensityResult> {
        self.validate()?;
        validate_iso_date(&query.on_date)?;
        if !query.return_period_years.is_finite() || query.return_period_years <= 0.0 {
            return Err(format!("重现期非法: {:?}", query.return_period_years));
        }
        if !query.duration.is_finite() || query.duration <= 0.0 {
            return Err(format!("历时非法: {:?}", query.duration));
        }
        if query.duration_unit.kind() != QuantityKind::Duration {
            return Err(format!(
                "历时单位必须为时间单位，实际为 {}",
                query.duration_unit.symbol()
            ));
        }
        if query.output_unit.kind() != QuantityKind::RainfallIntensity {
            return Err(format!(
                "输出单位必须为降雨强度单位，实际为 {}",
                query.output_unit.symbol()
            ));
        }
        let duration_to_formula =
            convert_quantity(query.duration, query.duration_unit, self.time_unit)?;
        let duration_to_minutes =
            convert_quantity(query.duration, query.duration_unit, Unit::Minute)?;
        self.scope.check(
            query.return_period_years,
            duration_to_minutes.converted_value,
            &query.on_date,
        )?;
        let t = duration_to_formula.converted_value;
        let denominator = (t + self.params.b).powf(self.params.n);
        if !denominator.is_finite() || denominator <= 0.0 {
            return Err("暴雨公式分母非法".into());
        }
        let numerator = self.params.a * (1.0 + self.params.c * query.return_period_years.log10());
        if !numerator.is_finite() || numerator <= 0.0 {
            return Err("暴雨公式分子非法".into());
        }
        let intensity_in_coefficient_unit = numerator / denominator;
        if !intensity_in_coefficient_unit.is_finite() || intensity_in_coefficient_unit <= 0.0 {
            return Err("暴雨强度计算结果非有限或非正".into());
        }
        let output_conversion = convert_quantity(
            intensity_in_coefficient_unit,
            self.coefficient_unit,
            query.output_unit,
        )?;
        let mm_per_hour = convert_quantity(
            intensity_in_coefficient_unit,
            self.coefficient_unit,
            Unit::MillimeterPerHour,
        )?;
        if mm_per_hour.converted_value <= 0.0 || mm_per_hour.converted_value > 1000.0 {
            return Err(format!(
                "暴雨强度计算结果越域: {:.3} mm/h 超出 (0, 1000]",
                mm_per_hour.converted_value
            ));
        }
        Ok(StormIntensityResult {
            formula_id: self.formula_id.clone(),
            intensity: output_conversion.converted_value,
            unit: query.output_unit,
            return_period_years: query.return_period_years,
            duration_in_formula_unit: duration_to_formula.converted_value,
            formula_duration_unit: self.time_unit,
            duration_minutes: duration_to_minutes.converted_value,
            duration_conversion: duration_to_formula,
            output_conversion,
            evaluated_on: query.on_date.clone(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StormIntensityQuery {
    pub return_period_years: f64,
    pub duration: f64,
    pub duration_unit: Unit,
    pub output_unit: Unit,
    pub on_date: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StormIntensityResult {
    pub formula_id: String,
    pub intensity: f64,
    pub unit: Unit,
    pub return_period_years: f64,
    pub duration_in_formula_unit: f64,
    pub formula_duration_unit: Unit,
    pub duration_minutes: f64,
    pub duration_conversion: ConversionRecord,
    pub output_conversion: ConversionRecord,
    pub evaluated_on: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PumpCurvePoint {
    pub flow: ValueRecord,
    pub head: ValueRecord,
}

impl PumpCurvePoint {
    pub fn new(
        flow_text: impl Into<String>,
        flow_value: f64,
        flow_unit: Unit,
        head_text: impl Into<String>,
        head_value: f64,
        head_unit: Unit,
    ) -> Result<Self> {
        let point = Self {
            flow: ValueRecord::new(flow_text, flow_value, flow_unit)?,
            head: ValueRecord::new(head_text, head_value, head_unit)?,
        };
        point.validate()?;
        Ok(point)
    }

    pub fn validate(&self) -> Result<()> {
        self.flow.validate()?;
        self.head.validate()?;
        if self.flow.original_unit.kind() != QuantityKind::Flow {
            return Err(format!(
                "水泵曲线流量单位必须为流量单位，实际为 {}",
                self.flow.original_unit.symbol()
            ));
        }
        if self.head.original_unit.kind() != QuantityKind::Length {
            return Err(format!(
                "水泵曲线扬程单位必须为长度单位，实际为 {}",
                self.head.original_unit.symbol()
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PumpCurvePayload {
    pub pump_id: String,
    pub rated_speed_rpm: Option<f64>,
    pub points: Vec<PumpCurvePoint>,
}

impl PumpCurvePayload {
    pub fn validate(&self) -> Result<()> {
        if self.pump_id.trim().is_empty() || self.pump_id.len() > 200 {
            return Err("水泵编号不能为空且不得超过 200 字节".into());
        }
        validate_text_chars("水泵编号", &self.pump_id, false)?;
        if let Some(speed) = self.rated_speed_rpm
            && (!speed.is_finite() || !(speed > 0.0 && speed <= 100_000.0))
        {
            return Err(format!("水泵额定转速越域: {speed:?} rpm"));
        }
        if !(2..=50).contains(&self.points.len()) {
            return Err(format!(
                "水泵曲线测点数量必须在 2..=50，实际为 {}",
                self.points.len()
            ));
        }
        let mut previous: Option<(f64, f64)> = None;
        for (index, point) in self.points.iter().enumerate() {
            point.validate()?;
            let flow = point.flow.si_value;
            let head = point.head.si_value;
            if !flow.is_finite() || !(0.0..=100.0).contains(&flow) {
                return Err(format!(
                    "水泵曲线第 {} 点流量越域: {flow} m3/s 超出 [0, 100]",
                    index + 1
                ));
            }
            if !head.is_finite() || !(head > 0.0 && head <= 1000.0) {
                return Err(format!(
                    "水泵曲线第 {} 点扬程越域: {head} m 超出 (0, 1000]",
                    index + 1
                ));
            }
            if let Some((prev_flow, prev_head)) = previous {
                if flow <= prev_flow {
                    return Err(format!(
                        "水泵曲线第 {} 点流量 {} m3/s 未严格递增",
                        index + 1,
                        flow
                    ));
                }
                if head >= prev_head {
                    return Err(format!(
                        "水泵曲线第 {} 点扬程 {} m 未严格递减",
                        index + 1,
                        head
                    ));
                }
            }
            previous = Some((flow, head));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CostRow {
    pub item_code: String,
    pub description: String,
    pub quantity: f64,
    pub quantity_unit: String,
    pub unit_price: ValueRecord,
}

impl CostRow {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        item_code: impl Into<String>,
        description: impl Into<String>,
        quantity: f64,
        quantity_unit: impl Into<String>,
        price_text: impl Into<String>,
        price_value: f64,
        price_unit: Unit,
    ) -> Result<Self> {
        let row = Self {
            item_code: item_code.into(),
            description: description.into(),
            quantity,
            quantity_unit: quantity_unit.into(),
            unit_price: ValueRecord::new(price_text, price_value, price_unit)?,
        };
        row.validate()?;
        Ok(row)
    }

    pub fn validate(&self) -> Result<()> {
        for (label, text) in [
            ("清单编码", &self.item_code),
            ("清单描述", &self.description),
            ("工程量单位", &self.quantity_unit),
        ] {
            if text.trim().is_empty() || text.len() > 500 {
                return Err(format!("造价表{label}不能为空且不得超过 500 字节"));
            }
        }
        validate_text_chars("造价表清单编码", &self.item_code, false)?;
        validate_text_chars("造价表清单描述", &self.description, true)?;
        validate_text_chars("造价表工程量单位", &self.quantity_unit, false)?;
        if !self.quantity.is_finite() || !(0.0..=1e12).contains(&self.quantity) {
            return Err(format!("造价表工程量越域: {:?}", self.quantity));
        }
        self.unit_price.validate()?;
        if self.unit_price.original_unit.kind() != QuantityKind::UnitPrice {
            return Err(format!(
                "造价表单价单位必须为货币单位，实际为 {}",
                self.unit_price.original_unit.symbol()
            ));
        }
        if self.unit_price.raw_value < 0.0
            || !self.unit_price.si_value.is_finite()
            || self.unit_price.si_value > 1e12
        {
            return Err(format!("造价表单价越域: {}", self.unit_price.raw_value));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CostTablePayload {
    pub table_name: String,
    pub rows: Vec<CostRow>,
}

impl CostTablePayload {
    pub fn validate(&self) -> Result<()> {
        if self.table_name.trim().is_empty() || self.table_name.len() > 200 {
            return Err("造价表名称不能为空且不得超过 200 字节".into());
        }
        validate_text_chars("造价表名称", &self.table_name, false)?;
        if self.rows.is_empty() || self.rows.len() > 5000 {
            return Err(format!(
                "造价表行数必须在 1..=5000，实际为 {}",
                self.rows.len()
            ));
        }
        for row in &self.rows {
            row.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EvidencePayload {
    FeasibilityStudy(FeasibilityStudyPayload),
    DrawingReviewComment(DrawingReviewCommentPayload),
    LocalStormFormula(StormFormulaPayload),
    PumpCurve(PumpCurvePayload),
    CostTable(CostTablePayload),
}

impl EvidencePayload {
    pub fn kind(&self) -> EvidenceKind {
        match self {
            Self::FeasibilityStudy(_) => EvidenceKind::FeasibilityStudy,
            Self::DrawingReviewComment(_) => EvidenceKind::DrawingReviewComment,
            Self::LocalStormFormula(_) => EvidenceKind::LocalStormFormula,
            Self::PumpCurve(_) => EvidenceKind::PumpCurve,
            Self::CostTable(_) => EvidenceKind::CostTable,
        }
    }

    pub fn validate(&self) -> Result<()> {
        match self {
            Self::FeasibilityStudy(p) => p.validate(),
            Self::DrawingReviewComment(p) => p.validate(),
            Self::LocalStormFormula(p) => p.validate(),
            Self::PumpCurve(p) => p.validate(),
            Self::CostTable(p) => p.validate(),
        }
    }

    fn conflict_key(&self) -> Option<String> {
        match self {
            Self::FeasibilityStudy(p) => p
                .design_return_period
                .as_ref()
                .map(|_| "feasibility:design_return_period".to_owned()),
            Self::DrawingReviewComment(p) => {
                Some(format!("drawing_review:{}", p.comment_no.trim()))
            }
            Self::LocalStormFormula(p) => {
                Some(format!("storm_formula:{}", p.scope.region_label.trim()))
            }
            Self::PumpCurve(p) => Some(format!("pump_curve:{}", p.pump_id.trim())),
            Self::CostTable(p) => Some(format!("cost_table:{}", p.table_name.trim())),
        }
    }

    fn conflict_signature(&self) -> Result<String> {
        match self {
            Self::FeasibilityStudy(p) => match &p.design_return_period {
                Some(v) => canonical_hash(&(v.si_unit, v.si_value.to_bits())),
                None => canonical_hash(&"none"),
            },
            Self::DrawingReviewComment(p) => canonical_hash(&(
                p.target.trim(),
                p.requirement.trim(),
                p.response.as_deref().map(str::trim),
                p.closed,
            )),
            Self::LocalStormFormula(p) => canonical_hash(&(
                p.params.a.to_bits(),
                p.params.b.to_bits(),
                p.params.c.to_bits(),
                p.params.n.to_bits(),
                p.coefficient_unit,
                p.time_unit,
                &p.scope,
            )),
            Self::PumpCurve(p) => {
                let points: Vec<(u64, u64)> = p
                    .points
                    .iter()
                    .map(|pt| (pt.flow.si_value.to_bits(), pt.head.si_value.to_bits()))
                    .collect();
                canonical_hash(&(points, p.rated_speed_rpm.map(f64::to_bits)))
            }
            Self::CostTable(p) => {
                let rows: Vec<(&str, &str, u64, u64)> = p
                    .rows
                    .iter()
                    .map(|r| {
                        (
                            r.item_code.as_str(),
                            r.quantity_unit.as_str(),
                            r.quantity.to_bits(),
                            r.unit_price.si_value.to_bits(),
                        )
                    })
                    .collect();
                canonical_hash(&rows)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuditAction {
    Ingested,
    Confirmed,
    Rejected,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ReviewFlagCode {
    LowConfidence,
    Conflict,
    MissingEvidence,
    OutOfApplicability,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewFlag {
    pub code: ReviewFlagCode,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AuditRecord {
    pub seq: u64,
    pub action: AuditAction,
    pub actor: String,
    pub on: String,
    pub note: String,
    pub flags: Vec<ReviewFlag>,
    pub fingerprint: String,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ReviewStatus {
    Pending,
    Confirmed,
    Rejected,
}

/// 单条结构化项目资料证据。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EvidenceItem {
    pub evidence_id: String,
    pub project_id: String,
    pub source: EvidenceSource,
    pub locator: PageTableRef,
    pub base_date: String,
    pub raw_value: String,
    pub confidence: f64,
    pub payload: EvidencePayload,
    pub audit: Vec<AuditRecord>,
}

impl EvidenceItem {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        evidence_id: impl Into<String>,
        project_id: impl Into<String>,
        source: EvidenceSource,
        locator: PageTableRef,
        base_date: impl Into<String>,
        raw_value: impl Into<String>,
        confidence: f64,
        payload: EvidencePayload,
    ) -> Result<Self> {
        let item = Self {
            evidence_id: evidence_id.into(),
            project_id: project_id.into(),
            source,
            locator,
            base_date: base_date.into(),
            raw_value: raw_value.into(),
            confidence,
            payload,
            audit: Vec::new(),
        };
        item.validate()?;
        Ok(item)
    }

    pub fn kind(&self) -> EvidenceKind {
        self.payload.kind()
    }

    pub fn validate(&self) -> Result<()> {
        validate_identifier("证据编号", &self.evidence_id)?;
        validate_identifier("项目编号", &self.project_id)?;
        self.source.validate()?;
        self.locator.validate()?;
        validate_iso_date(&self.base_date)?;
        if self.raw_value.len() > 8000 {
            return Err("原值文本不得超过 8000 字节".into());
        }
        validate_text_chars("原值文本", &self.raw_value, true)?;
        if !self.confidence.is_finite() || !(0.0..=1.0).contains(&self.confidence) {
            return Err(format!(
                "置信度越域: {:?}（要求 0..=1 有限数）",
                self.confidence
            ));
        }
        self.payload.validate()?;
        for (index, record) in self.audit.iter().enumerate() {
            if record.seq != index as u64 + 1 {
                return Err("审计记录序号不连续".into());
            }
            if record.fingerprint.is_empty() || !is_blake3_hex(&record.fingerprint) {
                return Err("审计记录指纹非法".into());
            }
            validate_iso_date(&record.on)?;
            validate_text_chars("审计操作者", &record.actor, false)?;
            validate_text_chars("审计说明", &record.note, true)?;
        }
        Ok(())
    }

    /// 内容指纹（不含审计链），用于绑定确认收据与检测篡改。
    pub fn fingerprint(&self) -> Result<String> {
        #[derive(Serialize)]
        struct Material<'a> {
            schema_version: u32,
            evidence_id: &'a str,
            project_id: &'a str,
            source: &'a EvidenceSource,
            locator: &'a PageTableRef,
            base_date: &'a str,
            raw_value: &'a str,
            confidence_bits: u64,
            payload: &'a EvidencePayload,
        }
        canonical_hash(&Material {
            schema_version: PROJECT_EVIDENCE_SCHEMA_VERSION,
            evidence_id: &self.evidence_id,
            project_id: &self.project_id,
            source: &self.source,
            locator: &self.locator,
            base_date: &self.base_date,
            raw_value: &self.raw_value,
            confidence_bits: self.confidence.to_bits(),
            payload: &self.payload,
        })
    }

    fn missing_evidence(&self) -> Vec<String> {
        let mut missing = Vec::new();
        if self.locator.is_missing() {
            missing.push("缺少页码或表号定位".to_owned());
        }
        if self.raw_value.trim().is_empty() {
            missing.push("缺少原值文本".to_owned());
        }
        if let EvidencePayload::FeasibilityStudy(payload) = &self.payload {
            let has_standard = payload
                .design_standard
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
            let has_clause = payload
                .reference_clause
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
            if !has_standard && !has_clause {
                missing.push("可研结论缺少设计标准或条款依据".to_owned());
            }
        }
        missing
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewQueueConfig {
    pub as_of_date: String,
    pub confidence_threshold: f64,
}

/// 队列签发的确认收据；字段私有且不实现反序列化，只能由本队列的 `confirm` 产生。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmationReceipt {
    receipt_id: String,
    evidence_id: String,
    project_id: String,
    fingerprint: String,
    reviewer: String,
    reviewed_on: String,
    signature: String,
}

impl ConfirmationReceipt {
    pub fn receipt_id(&self) -> &str {
        &self.receipt_id
    }
    pub fn evidence_id(&self) -> &str {
        &self.evidence_id
    }
    pub fn project_id(&self) -> &str {
        &self.project_id
    }
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
    pub fn reviewer(&self) -> &str {
        &self.reviewer
    }
    pub fn reviewed_on(&self) -> &str {
        &self.reviewed_on
    }
    pub fn signature(&self) -> &str {
        &self.signature
    }
}

/// 仅包含已确认且收据校验通过条目的只读正式输入快照。
/// 本快照不会自动修改模型、规则或评价充分性。
#[derive(Debug, Clone, PartialEq)]
pub struct FormalEvidenceSet {
    project_id: String,
    items: Vec<EvidenceItem>,
}

impl FormalEvidenceSet {
    pub fn project_id(&self) -> &str {
        &self.project_id
    }
    pub fn items(&self) -> &[EvidenceItem] {
        &self.items
    }
    pub fn len(&self) -> usize {
        self.items.len()
    }
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
    pub fn contains(&self, evidence_id: &str) -> bool {
        self.items
            .iter()
            .any(|item| item.evidence_id == evidence_id)
    }
    pub fn item(&self, evidence_id: &str) -> Option<&EvidenceItem> {
        self.items
            .iter()
            .find(|item| item.evidence_id == evidence_id)
    }
    pub fn storm_formula(&self, evidence_id: &str) -> Option<&StormFormulaPayload> {
        match &self.item(evidence_id)?.payload {
            EvidencePayload::LocalStormFormula(p) => Some(p),
            _ => None,
        }
    }
    pub fn pump_curve(&self, evidence_id: &str) -> Option<&PumpCurvePayload> {
        match &self.item(evidence_id)?.payload {
            EvidencePayload::PumpCurve(p) => Some(p),
            _ => None,
        }
    }
    pub fn cost_table(&self, evidence_id: &str) -> Option<&CostTablePayload> {
        match &self.item(evidence_id)?.payload {
            EvidencePayload::CostTable(p) => Some(p),
            _ => None,
        }
    }
}

struct QueuedEvidence {
    item: EvidenceItem,
    fingerprint: String,
    status: ReviewStatus,
    receipt_id: Option<String>,
}

static QUEUE_NONCE_COUNTER: AtomicU64 = AtomicU64::new(1);

/// 按项目隔离的资料复核队列。所有确认必须经由此队列，未确认条目不会进入正式输入。
pub struct ReviewQueue {
    project_id: String,
    config: ReviewQueueConfig,
    instance_nonce: String,
    items: Vec<QueuedEvidence>,
    receipts: BTreeMap<String, ConfirmationReceipt>,
    next_receipt_seq: u64,
}

impl ReviewQueue {
    pub fn new(
        project_id: impl Into<String>,
        as_of_date: impl Into<String>,
        confidence_threshold: f64,
    ) -> Result<Self> {
        let project_id = project_id.into();
        validate_identifier("项目编号", &project_id)?;
        let as_of_date = as_of_date.into();
        validate_iso_date(&as_of_date)?;
        if !confidence_threshold.is_finite() || !(0.0..=1.0).contains(&confidence_threshold) {
            return Err(format!(
                "置信度阈值越域: {confidence_threshold:?}（要求 0..=1 有限数）"
            ));
        }
        let seq = QUEUE_NONCE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let instance_nonce = blake3_hex(
            format!("hydro-project-evidence-queue\0{project_id}\0{as_of_date}\0{seq}").as_bytes(),
        );
        Ok(Self {
            project_id,
            config: ReviewQueueConfig {
                as_of_date,
                confidence_threshold,
            },
            instance_nonce,
            items: Vec::new(),
            receipts: BTreeMap::new(),
            next_receipt_seq: 1,
        })
    }

    pub fn project_id(&self) -> &str {
        &self.project_id
    }

    pub fn config(&self) -> &ReviewQueueConfig {
        &self.config
    }

    fn index_of(&self, evidence_id: &str) -> Result<usize> {
        self.items
            .iter()
            .position(|q| q.item.evidence_id == evidence_id)
            .ok_or_else(|| format!("队列中不存在证据 {evidence_id}"))
    }

    /// 导入一条结构化证据；校验项目归属、哈希、基准日、置信度与参数范围，
    /// 并写入不可由调用方预置的审计记录。
    pub fn ingest(&mut self, item: EvidenceItem) -> Result<()> {
        let as_of_date = self.config.as_of_date.clone();
        self.ingest_at(item, &as_of_date)
    }

    /// 导入一条结构化证据，并显式记录服务端真实导入日期（UTC `YYYY-MM-DD`）。
    pub fn ingest_at(&mut self, mut item: EvidenceItem, ingested_on: &str) -> Result<()> {
        validate_iso_date(ingested_on)?;
        if ingested_on > self.config.as_of_date.as_str() {
            return Err(format!(
                "导入日期 {ingested_on} 晚于队列复核基准日 {}",
                self.config.as_of_date
            ));
        }
        item.validate()?;
        if item.project_id != self.project_id {
            return Err(format!(
                "跨项目导入被拒绝: 队列项目 {} 收到项目 {} 的证据 {}",
                self.project_id, item.project_id, item.evidence_id
            ));
        }
        if self
            .items
            .iter()
            .any(|q| q.item.evidence_id == item.evidence_id)
        {
            return Err(format!("证据编号重复: {}", item.evidence_id));
        }
        if !item.audit.is_empty() {
            return Err("导入条目不得携带预置审计记录".into());
        }
        if item.base_date.as_str() > ingested_on {
            return Err(format!(
                "资料基准日 {} 晚于导入日期 {ingested_on}",
                item.base_date
            ));
        }
        let fingerprint = item.fingerprint()?;
        item.audit.push(AuditRecord {
            seq: 1,
            action: AuditAction::Ingested,
            actor: "system:import".to_owned(),
            on: ingested_on.to_owned(),
            note: INGEST_AUDIT_NOTE.to_owned(),
            flags: Vec::new(),
            fingerprint: fingerprint.clone(),
        });
        self.items.push(QueuedEvidence {
            item,
            fingerprint,
            status: ReviewStatus::Pending,
            receipt_id: None,
        });
        let index = self.items.len() - 1;
        let flags = self.compute_flags(index);
        self.items[index].item.audit[0].flags = flags;
        Ok(())
    }

    fn compute_flags(&self, index: usize) -> Vec<ReviewFlag> {
        let item = &self.items[index].item;
        let mut flags = Vec::new();
        if item.confidence < self.config.confidence_threshold {
            flags.push(ReviewFlag {
                code: ReviewFlagCode::LowConfidence,
                detail: format!(
                    "置信度 {:.3} 低于阈值 {:.3}",
                    item.confidence, self.config.confidence_threshold
                ),
            });
        }
        let missing = item.missing_evidence();
        if !missing.is_empty() {
            flags.push(ReviewFlag {
                code: ReviewFlagCode::MissingEvidence,
                detail: missing.join("；"),
            });
        }
        if let Some(key) = item.payload.conflict_key() {
            let signature = item.payload.conflict_signature().unwrap_or_default();
            let mut conflicts = Vec::new();
            for (other_index, other) in self.items.iter().enumerate() {
                if other_index == index {
                    continue;
                }
                if other.item.payload.conflict_key().as_deref() == Some(key.as_str()) {
                    let other_signature =
                        other.item.payload.conflict_signature().unwrap_or_default();
                    if other_signature != signature {
                        conflicts.push(other.item.evidence_id.clone());
                    }
                }
            }
            if !conflicts.is_empty() {
                conflicts.sort();
                flags.push(ReviewFlag {
                    code: ReviewFlagCode::Conflict,
                    detail: format!("同一事实键 {key} 存在冲突条目: {}", conflicts.join(", ")),
                });
            }
        }
        if let EvidencePayload::LocalStormFormula(payload) = &item.payload
            && !payload.scope.covers_date(&item.base_date)
        {
            flags.push(ReviewFlag {
                code: ReviewFlagCode::OutOfApplicability,
                detail: format!(
                    "基准日 {} 不在公式有效期 {}..={} 内",
                    item.base_date,
                    payload.scope.effective_from,
                    payload.scope.effective_until.as_deref().unwrap_or("长期")
                ),
            });
        }
        flags
    }

    pub fn item(&self, evidence_id: &str) -> Option<&EvidenceItem> {
        self.items
            .iter()
            .find(|q| q.item.evidence_id == evidence_id)
            .map(|q| &q.item)
    }

    pub fn status(&self, evidence_id: &str) -> Option<ReviewStatus> {
        self.items
            .iter()
            .find(|q| q.item.evidence_id == evidence_id)
            .map(|q| q.status)
    }

    pub fn flags(&self, evidence_id: &str) -> Option<Vec<ReviewFlag>> {
        let index = self
            .items
            .iter()
            .position(|q| q.item.evidence_id == evidence_id)?;
        Some(self.compute_flags(index))
    }

    pub fn pending_items(&self) -> Vec<&EvidenceItem> {
        self.items
            .iter()
            .filter(|q| q.status == ReviewStatus::Pending)
            .map(|q| &q.item)
            .collect()
    }

    pub fn confirmed_items(&self) -> Vec<&EvidenceItem> {
        self.items
            .iter()
            .filter(|q| q.status == ReviewStatus::Confirmed)
            .map(|q| &q.item)
            .collect()
    }

    pub fn rejected_items(&self) -> Vec<&EvidenceItem> {
        self.items
            .iter()
            .filter(|q| q.status == ReviewStatus::Rejected)
            .map(|q| &q.item)
            .collect()
    }

    /// 人工确认；必须提供复核人、合法复核日期，存在复核标记时必须填写说明。
    pub fn confirm(
        &mut self,
        evidence_id: &str,
        reviewer: &str,
        reviewed_on: &str,
        note: &str,
    ) -> Result<ConfirmationReceipt> {
        let index = self.index_of(evidence_id)?;
        if self.items[index].status != ReviewStatus::Pending {
            return Err(format!(
                "证据 {evidence_id} 当前状态为 {:?}，不可重复确认",
                self.items[index].status
            ));
        }
        validate_text_chars("复核人", reviewer, false)?;
        let reviewer = reviewer.trim();
        if reviewer.is_empty() || reviewer.len() > 200 {
            return Err("确认必须提供有效复核人".into());
        }
        validate_text_chars("复核说明", note, true)?;
        validate_iso_date(reviewed_on)?;
        if reviewed_on > self.config.as_of_date.as_str() {
            return Err(format!(
                "复核日期 {reviewed_on} 晚于队列基准日 {}",
                self.config.as_of_date
            ));
        }
        if reviewed_on < self.items[index].item.base_date.as_str() {
            return Err(format!(
                "复核日期 {reviewed_on} 早于资料基准日 {}",
                self.items[index].item.base_date
            ));
        }
        if note.len() > 4000 {
            return Err("复核说明不得超过 4000 字节".into());
        }
        let flags = self.compute_flags(index);
        if !flags.is_empty() && note.trim().is_empty() {
            return Err(format!(
                "证据 {evidence_id} 存在复核标记（低置信/冲突/缺证/越域），确认时必须填写复核说明"
            ));
        }
        let fingerprint = self.items[index].fingerprint.clone();
        let seq = self.next_receipt_seq;
        self.next_receipt_seq += 1;
        let digest = blake3_hex(format!("{}-{}", self.project_id, evidence_id).as_bytes());
        let receipt_id = format!("rcpt-{seq:04}-{}", &digest[..8]);
        let signature = blake3_hex(
            format!(
                "hydro-evidence-receipt-v1\0{}\0{}\0{}\0{}\0{}\0{}\0{}",
                self.instance_nonce,
                receipt_id,
                self.project_id,
                evidence_id,
                fingerprint,
                reviewer,
                reviewed_on
            )
            .as_bytes(),
        );
        let receipt = ConfirmationReceipt {
            receipt_id: receipt_id.clone(),
            evidence_id: evidence_id.to_owned(),
            project_id: self.project_id.clone(),
            fingerprint: fingerprint.clone(),
            reviewer: reviewer.to_owned(),
            reviewed_on: reviewed_on.to_owned(),
            signature,
        };
        self.receipts.insert(receipt_id.clone(), receipt.clone());
        let queued = &mut self.items[index];
        queued.status = ReviewStatus::Confirmed;
        queued.receipt_id = Some(receipt_id);
        let seq_no = queued.item.audit.len() as u64 + 1;
        queued.item.audit.push(AuditRecord {
            seq: seq_no,
            action: AuditAction::Confirmed,
            actor: reviewer.to_owned(),
            on: reviewed_on.to_owned(),
            note: note.trim().to_owned(),
            flags,
            fingerprint,
        });
        Ok(receipt)
    }

    /// 人工驳回；必须提供原因。
    pub fn reject(
        &mut self,
        evidence_id: &str,
        reviewer: &str,
        reviewed_on: &str,
        reason: &str,
    ) -> Result<()> {
        let index = self.index_of(evidence_id)?;
        if self.items[index].status != ReviewStatus::Pending {
            return Err(format!(
                "证据 {evidence_id} 当前状态为 {:?}，不可驳回",
                self.items[index].status
            ));
        }
        validate_text_chars("复核人", reviewer, false)?;
        let reviewer = reviewer.trim();
        if reviewer.is_empty() || reviewer.len() > 200 {
            return Err("驳回必须提供有效复核人".into());
        }
        validate_text_chars("驳回原因", reason, true)?;
        validate_iso_date(reviewed_on)?;
        if reviewed_on > self.config.as_of_date.as_str() {
            return Err(format!(
                "复核日期 {reviewed_on} 晚于队列基准日 {}",
                self.config.as_of_date
            ));
        }
        if reason.trim().is_empty() || reason.len() > 4000 {
            return Err("驳回必须填写原因".into());
        }
        let flags = self.compute_flags(index);
        let fingerprint = self.items[index].fingerprint.clone();
        let queued = &mut self.items[index];
        queued.status = ReviewStatus::Rejected;
        let seq_no = queued.item.audit.len() as u64 + 1;
        queued.item.audit.push(AuditRecord {
            seq: seq_no,
            action: AuditAction::Rejected,
            actor: reviewer.to_owned(),
            on: reviewed_on.to_owned(),
            note: reason.trim().to_owned(),
            flags,
            fingerprint,
        });
        Ok(())
    }

    /// 校验收据确由本队列签发、未被篡改，且与当前条目内容指纹和项目一致。
    pub fn verify_receipt(&self, receipt: &ConfirmationReceipt) -> Result<()> {
        if receipt.project_id != self.project_id {
            return Err(format!(
                "确认收据项目不匹配: 收据项目 {}，队列项目 {}",
                receipt.project_id, self.project_id
            ));
        }
        let stored = self
            .receipts
            .get(&receipt.receipt_id)
            .ok_or_else(|| format!("确认收据 {} 非本队列签发", receipt.receipt_id))?;
        if stored != receipt {
            return Err(format!("确认收据 {} 内容被篡改", receipt.receipt_id));
        }
        let index = self.index_of(&receipt.evidence_id)?;
        let queued = &self.items[index];
        if queued.status != ReviewStatus::Confirmed
            || queued.receipt_id.as_deref() != Some(receipt.receipt_id.as_str())
        {
            return Err("确认收据与条目当前复核状态不一致".into());
        }
        if queued.fingerprint != receipt.fingerprint
            || queued.item.fingerprint()? != receipt.fingerprint
        {
            return Err("确认收据指纹与条目内容不一致".into());
        }
        let expected = blake3_hex(
            format!(
                "hydro-evidence-receipt-v1\0{}\0{}\0{}\0{}\0{}\0{}\0{}",
                self.instance_nonce,
                receipt.receipt_id,
                receipt.project_id,
                receipt.evidence_id,
                receipt.fingerprint,
                receipt.reviewer,
                receipt.reviewed_on
            )
            .as_bytes(),
        );
        if expected != receipt.signature {
            return Err("确认收据签名无效".into());
        }
        Ok(())
    }

    /// 只返回已确认且内部收据校验通过的条目；未确认/已驳回条目不会出现。
    pub fn formal_inputs(&self) -> FormalEvidenceSet {
        let items = self
            .items
            .iter()
            .filter(|queued| {
                queued.status == ReviewStatus::Confirmed
                    && queued
                        .receipt_id
                        .as_ref()
                        .and_then(|id| self.receipts.get(id))
                        .is_some_and(|receipt| self.verify_receipt(receipt).is_ok())
            })
            .map(|queued| queued.item.clone())
            .collect();
        FormalEvidenceSet {
            project_id: self.project_id.clone(),
            items,
        }
    }

    /// 仅接受调用方显式提交且校验通过的收据集合；任一收据伪造/跨项目/不匹配即失败。
    pub fn formal_inputs_with_receipts(
        &self,
        receipts: &[ConfirmationReceipt],
    ) -> Result<FormalEvidenceSet> {
        let mut seen = BTreeSet::new();
        let mut items = Vec::with_capacity(receipts.len());
        for receipt in receipts {
            self.verify_receipt(receipt)?;
            if !seen.insert(receipt.evidence_id.clone()) {
                return Err(format!("重复提交确认收据: {}", receipt.evidence_id));
            }
            let index = self.index_of(&receipt.evidence_id)?;
            items.push(self.items[index].item.clone());
        }
        Ok(FormalEvidenceSet {
            project_id: self.project_id.clone(),
            items,
        })
    }
}

/// 证据条目独立 JSON Schema 导出（不改变既有 `domain_schemas()` 输出）。
pub fn evidence_item_schema() -> schemars::Schema {
    schemars::schema_for!(EvidenceItem)
}

#[cfg(test)]
#[path = "tests/phase_0d3_evidence.rs"]
mod phase_0d3_evidence;
