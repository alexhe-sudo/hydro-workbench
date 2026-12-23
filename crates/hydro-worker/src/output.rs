use crate::{
    Result,
    ffi::{Attribute, Reader, Size},
    protocol::{Extreme, Extremes},
};
use hydro_domain::facts::ExtremeSource;
use std::ffi::CStr;

const PRESSURE: Attribute = Attribute::Node(3);
const VELOCITY: Attribute = Attribute::Link(2);

impl Extremes {
    pub fn new(source: ExtremeSource) -> Self {
        Self {
            source,
            minimum_pressure: Extreme {
                index: 0,
                time_seconds: 0,
                value: f64::INFINITY,
            },
            maximum_velocity: Extreme {
                index: 0,
                time_seconds: 0,
                value: f64::NEG_INFINITY,
            },
        }
    }
    pub fn pressure(&mut self, index: usize, time_seconds: i32, value: f64) -> Result<()> {
        if !value.is_finite() {
            return Err("non-finite pressure".into());
        }
        if value < self.minimum_pressure.value {
            self.minimum_pressure = Extreme {
                index,
                time_seconds,
                value,
            };
        }
        Ok(())
    }
    pub fn velocity(&mut self, index: usize, time_seconds: i32, value: f64) -> Result<()> {
        if !value.is_finite() {
            return Err("non-finite velocity".into());
        }
        if value > self.maximum_velocity.value {
            self.maximum_velocity = Extreme {
                index,
                time_seconds,
                value,
            };
        }
        Ok(())
    }
}

pub struct Report {
    pub version: i32,
    pub start: i32,
    pub step: i32,
    pub periods: usize,
    pub nodes: Vec<String>,
    pub links: Vec<String>,
    pub extremes: Extremes,
}

pub fn read(path: &CStr, size: &Size, warnings: &mut Vec<String>) -> Result<Report> {
    let r = Reader::open(path)?;
    if r.warning {
        warnings.push("ENR_open warning 10".into());
    }
    let start = r.time(1)?;
    let step = r.time(2)?;
    let duration = r.time(3)?;
    if start < 0
        || step <= 0
        || duration < start
        || Some(r.periods()) != ((duration - start) / step).checked_add(1)
    {
        return Err("inconsistent reporting times".into());
    }
    let nodes = r.names(PRESSURE)?;
    let links = r.names(VELOCITY)?;
    if nodes.len() != size.nodes as usize || links.len() != size.links as usize {
        return Err("output network size differs from EN_Project".into());
    }
    // Cross-check the two independent ENR access paths, including the final
    // single-value fallback. Never substitute internal peaks for sampled results.
    let pressure = r.series(PRESSURE, 1, 0..r.periods())?;
    let velocity = r.series(VELOCITY, 1, 0..r.periods())?;
    let mut extremes = Extremes::new(ExtremeSource::ReportStepExtreme);
    for k in 0..r.periods() {
        let t = start + k * step;
        let p = r.frame(PRESSURE, k)?;
        let v = r.frame(VELOCITY, k)?;
        if p[0] != pressure[k as usize] || v[0] != velocity[k as usize] {
            return Err("ENR frame/series mismatch".into());
        }
        for (i, &value) in p.iter().take(size.junctions as usize).enumerate() {
            extremes.pressure(i + 1, t, value.into())?;
        }
        for (i, &value) in v.iter().enumerate() {
            extremes.velocity(i + 1, t, value.into())?;
        }
    }
    Ok(Report {
        version: r.version()?,
        start,
        step,
        periods: r.periods() as usize,
        nodes,
        links,
        extremes,
    })
}

#[cfg(test)]
mod tests;
