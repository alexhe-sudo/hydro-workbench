//! 原始文本只由 InpDocument 持有。每个模型对象记录源行，数值保留原始拼写。
mod epanet;
mod swmm;
use crate::{Result, inp::*, units::*};
pub use epanet::*;
use std::ops::Deref;
pub use swmm::*;
#[derive(
    Debug, Clone, PartialEq, Copy, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub enum ModelKind {
    Epanet,
    Swmm,
}
pub fn detect_model_kind(doc: &InpDocument) -> Result<ModelKind> {
    let mut ep = false;
    let mut sw = false;
    for section in doc.sections() {
        match section {
            "PIPES" | "RESERVOIRS" | "TANKS" | "VALVES" | "EMITTERS" | "DEMANDS" | "ENERGY"
            | "TIMES" | "RULES" | "HYDRAULICS" | "STATUS" => ep = true,
            "CONDUITS" | "XSECTIONS" | "RAINGAGES" | "SUBCATCHMENTS" | "OUTFALLS" | "STORAGE"
            | "ORIFICES" | "WEIRS" | "FILES" | "LID_CONTROLS" | "TIMESERIES" | "SUBAREAS"
            | "INFILTRATION" => sw = true,
            _ => (),
        }
    }
    for row in doc.rows("OPTIONS") {
        ep |= row.is(0, "UNITS")
            || row.is(0, "HEADLOSS")
            || row.is(0, "DEMAND")
            || row.is(0, "PRESSURE");
        sw |= row.is(0, "FLOW_UNITS")
            || row.is(0, "LINK_OFFSETS")
            || row.is(0, "FLOW_ROUTING")
            || row.is(0, "ROUTING_STEP");
    }
    match (ep, sw) {
        (true, false) => Ok(ModelKind::Epanet),
        (false, true) => Ok(ModelKind::Swmm),
        (true, true) => Err("mixed EPANET/SWMM markers".into()),
        _ => Err("ambiguous model kind".into()),
    }
}
#[derive(Debug, Clone, PartialEq)]
pub enum HydroModel {
    Epanet(Box<EpanetModel>),
    Swmm(Box<SwmmModel>),
}
impl HydroModel {
    pub fn from_document(doc: &InpDocument) -> Result<Self> {
        Ok(match detect_model_kind(doc)? {
            ModelKind::Epanet => Self::Epanet(Box::new(EpanetModel::from_document(doc)?)),
            ModelKind::Swmm => Self::Swmm(Box::new(SwmmModel::from_document(doc)?)),
        })
    }
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct Reading<T> {
    pub raw: String,
    pub si: T,
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct TitleLine {
    pub locator: LineLocator,
    pub text: String,
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct Coordinate {
    pub locator: LineLocator,
    pub id: String,
    pub x: Reading<MapOrdinate>,
    pub y: Reading<MapOrdinate>,
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct Tag {
    pub locator: LineLocator,
    pub kind: String,
    pub id: String,
    pub tag: String,
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct OptionLine {
    pub locator: LineLocator,
    pub key: String,
    pub values: Vec<String>,
}
struct Row<'a>(&'a InpDocument, &'a InpLine);
impl Deref for Row<'_> {
    type Target = InpLine;
    fn deref(&self) -> &InpLine {
        self.1
    }
}
impl Row<'_> {
    fn text(&self, i: usize) -> Result<String> {
        Ok(self.required(i)?.into())
    }
    fn opt(&self, i: usize) -> Option<String> {
        self.field(i).map(String::from)
    }
    fn reading<T>(&self, i: usize, si: T) -> Result<Reading<T>> {
        Ok(Reading {
            raw: self.0.raw_field(self, i)?.into(),
            si,
        })
    }
    fn float(&self, i: usize) -> Result<f64> {
        let s = self.required(i)?;
        s.parse().map_err(|_| {
            format!(
                "line {} [{}] column {i}: invalid number {s}",
                self.locator.line, self.section
            )
        })
    }
    fn number<T>(&self, i: usize, f: impl FnOnce(f64) -> T) -> Result<Reading<T>> {
        self.reading(i, f(self.float(i)?))
    }
    fn optional<T>(&self, i: usize, f: impl FnOnce(f64) -> T) -> Result<Option<Reading<T>>> {
        match self.field(i) {
            None | Some("*") => Ok(None),
            _ => self.number(i, f).map(Some),
        }
    }
    fn integer(&self, i: usize) -> Result<Reading<u32>> {
        self.reading(
            i,
            self.required(i)?
                .parse()
                .map_err(|_| format!("line {}: expected integer", self.locator.line))?,
        )
    }
    fn flag(&self, i: usize) -> Result<bool> {
        match self.required(i)?.to_ascii_uppercase().as_str() {
            "YES" | "TRUE" | "1" => Ok(true),
            "NO" | "FALSE" | "0" => Ok(false),
            _ => Err(format!("line {}: expected YES/NO", self.locator.line)),
        }
    }
    fn optional_flag(&self, i: usize) -> Result<Option<bool>> {
        self.field(i).map(|_| self.flag(i)).transpose()
    }
}
fn rows<T>(
    doc: &InpDocument,
    section: &str,
    mut parse: impl FnMut(&Row<'_>) -> Result<T>,
) -> Result<Vec<T>> {
    doc.rows(section).map(|l| parse(&Row(doc, l))).collect()
}
fn titles(doc: &InpDocument) -> Vec<TitleLine> {
    doc.rows("TITLE")
        .map(|l| TitleLine {
            locator: l.locator,
            text: doc.as_str()[l.span.start..l.comment.as_ref().map_or(l.span.end, |s| s.start)]
                .trim()
                .into(),
        })
        .collect()
}
fn coordinates(doc: &InpDocument) -> Result<Vec<Coordinate>> {
    // INP 地图坐标没有统一的 CRS/单位，不能按管长单位猜测。
    rows(doc, "COORDINATES", |r| {
        Ok(Coordinate {
            locator: r.locator,
            id: r.text(0)?,
            x: r.number(1, MapOrdinate)?,
            y: r.number(2, MapOrdinate)?,
        })
    })
}
fn tags(doc: &InpDocument) -> Result<Vec<Tag>> {
    rows(doc, "TAGS", |r| {
        Ok(Tag {
            locator: r.locator,
            kind: r.text(0)?,
            id: r.text(1)?,
            tag: r.text(2)?,
        })
    })
}
fn preserved(doc: &InpDocument, known: &[&str]) -> Vec<String> {
    doc.sections()
        .filter(|s| !known.contains(s))
        .map(String::from)
        .collect()
}
fn option_lines(doc: &InpDocument) -> Result<Vec<OptionLine>> {
    rows(doc, "OPTIONS", |r| {
        let mut key = r.required(0)?.to_ascii_uppercase();
        let pair = format!("{} {}", key, r.field(1).unwrap_or("").to_ascii_uppercase());
        let n = if matches!(
            pair.as_str(),
            "DEMAND MODEL"
                | "DEMAND MULTIPLIER"
                | "MINIMUM PRESSURE"
                | "REQUIRED PRESSURE"
                | "PRESSURE EXPONENT"
                | "SPECIFIC GRAVITY"
                | "EMITTER EXPONENT"
        ) {
            key = pair;
            2
        } else {
            1
        };
        Ok(OptionLine {
            locator: r.locator,
            key,
            values: r.tokens[n..].iter().map(|t| t.value.clone()).collect(),
        })
    })
}
fn option<'a>(doc: &'a InpDocument, lines: &[OptionLine], key: &str) -> Result<Option<Row<'a>>> {
    let mut hits = lines.iter().filter(|o| o.key == key);
    let Some(found) = hits.next() else {
        return Ok(None);
    };
    if hits.next().is_some() {
        return Err(format!("duplicate option {key}"));
    }
    if found.values.len() != 1 {
        return Err(format!("expected one value for {key}"));
    }
    Ok(Some(Row(doc, doc.line(found.locator.line)?)))
}
