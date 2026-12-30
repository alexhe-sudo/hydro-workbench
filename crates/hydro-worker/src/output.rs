use crate::{
    Result,
    ffi::{Attribute, Reader, Size},
    protocol::{
        Engine, Extreme, Extremes, ResultElementKind, ResultMetricSpec, ResultSummaryArrays,
    },
    result_chunks::{
        ChunkedResultWriter, DEFAULT_SPATIAL_CHUNK_ELEMENTS, DEFAULT_TIME_CHUNK_FRAMES,
    },
};
use hydro_domain::{
    facts::ExtremeSource,
    units::{FOOT_M, PressureUnit, Ratio},
};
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
    pub chunks_bytes: u64,
    pub has_chunks: bool,
    pub index_blake3: Option<String>,
}

pub struct EpanetChunkPlan<'a> {
    pub model_hash: &'a str,
    pub pressure_unit: PressureUnit,
    pub specific_gravity: Ratio,
    pub velocity_unit: &'a str,
    pub extreme_node_index: usize,
    pub extreme_link_index: usize,
    pub summary: ResultSummaryArrays,
}

pub fn read(
    path: &CStr,
    size: &Size,
    warnings: &mut Vec<String>,
    chunk_plan: Option<EpanetChunkPlan<'_>>,
) -> Result<Report> {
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

    let periods_usize = r.periods() as usize;
    let node_count = size.nodes.max(0) as usize;
    let junction_count = size.junctions.max(0) as usize;
    let link_count = size.links.max(0) as usize;
    let mut chunk_writer = if chunk_plan.is_some() && periods_usize > 0 {
        Some(ChunkedResultWriter::create(
            DEFAULT_TIME_CHUNK_FRAMES,
            DEFAULT_SPATIAL_CHUNK_ELEMENTS,
        )?)
    } else {
        None
    };
    let mut time_seconds = Vec::with_capacity(periods_usize);
    let mut p_window: Vec<Vec<Option<f32>>> = Vec::new();
    let mut v_window: Vec<Vec<Option<f32>>> = Vec::new();
    let mut window_start: u32 = 0;

    let vel_scale = chunk_plan.as_ref().map_or(1.0, |c| {
        if c.velocity_unit.eq_ignore_ascii_case("ft/s") {
            FOOT_M
        } else {
            1.0
        }
    });

    for k in 0..r.periods() {
        let t = start + k * step;
        time_seconds.push(i64::from(t));
        let p = r.frame(PRESSURE, k)?;
        let v = r.frame(VELOCITY, k)?;
        if p[0] != pressure[k as usize] || v[0] != velocity[k as usize] {
            return Err("ENR frame/series mismatch".into());
        }
        for (i, &value) in p.iter().take(junction_count).enumerate() {
            extremes.pressure(i + 1, t, value.into())?;
        }
        for (i, &value) in v.iter().enumerate() {
            extremes.velocity(i + 1, t, value.into())?;
        }
        if let (Some(plan), Some(writer)) = (&chunk_plan, &mut chunk_writer) {
            let mut p_row = vec![None; node_count];
            for (i, &value) in p.iter().take(junction_count).enumerate() {
                let p_mpa = plan
                    .pressure_unit
                    .to_si(f64::from(value), plan.specific_gravity)
                    .0
                    / 1_000_000.0;
                if p_mpa.is_finite() {
                    p_row[i] = Some(p_mpa as f32);
                }
            }
            let mut v_row = vec![None; link_count];
            for (i, &value) in v.iter().take(link_count).enumerate() {
                let v_ms = f64::from(value).abs() * vel_scale;
                if v_ms.is_finite() {
                    v_row[i] = Some(v_ms as f32);
                }
            }
            p_window.push(p_row);
            v_window.push(v_row);

            let is_last = (k + 1) == r.periods();
            if p_window.len() as u32 >= writer.time_chunk_frames() || is_last {
                flush_window(
                    writer,
                    "pressure_mpa",
                    ResultElementKind::Node,
                    window_start,
                    &p_window,
                    node_count,
                    junction_count,
                )?;
                flush_window(
                    writer,
                    "velocity_ms",
                    ResultElementKind::Link,
                    window_start,
                    &v_window,
                    link_count,
                    link_count,
                )?;
                window_start += p_window.len() as u32;
                p_window.clear();
                v_window.clear();
            }
        }
    }

    let (has_chunks, chunks_bytes, index_blake3) = match (chunk_plan, chunk_writer) {
        (Some(mut plan), Some(writer)) => {
            if plan.extreme_node_index > 0 {
                plan.summary.extreme_node_id = nodes.get(plan.extreme_node_index - 1).cloned();
            }
            if plan.extreme_link_index > 0 {
                plan.summary.extreme_link_id = links.get(plan.extreme_link_index - 1).cloned();
            }
            let metrics = vec![
                ResultMetricSpec {
                    metric: "pressure_mpa".to_owned(),
                    unit: "MPa".to_owned(),
                    element_kind: ResultElementKind::Node,
                    source: ExtremeSource::ReportStepExtreme,
                    element_count: node_count as u32,
                    covered_count: junction_count as u32,
                    applicable_count: junction_count as u32,
                },
                ResultMetricSpec {
                    metric: "velocity_ms".to_owned(),
                    unit: "m/s".to_owned(),
                    element_kind: ResultElementKind::Link,
                    source: ExtremeSource::ReportStepExtreme,
                    element_count: link_count as u32,
                    covered_count: link_count as u32,
                    applicable_count: link_count as u32,
                },
            ];
            let (bytes, idx_hash) = writer.finish_and_publish(
                Engine::Epanet,
                plan.model_hash.to_owned(),
                i64::from(start),
                i64::from(step),
                time_seconds,
                nodes.clone(),
                links.clone(),
                metrics,
                plan.summary,
            )?;
            (true, bytes, Some(idx_hash))
        }
        _ => (false, 0, None),
    };

    Ok(Report {
        version: r.version()?,
        start,
        step,
        periods: periods_usize,
        nodes,
        links,
        extremes,
        chunks_bytes,
        has_chunks,
        index_blake3,
    })
}

fn flush_window(
    writer: &mut ChunkedResultWriter,
    metric: &str,
    element_kind: ResultElementKind,
    frame_start: u32,
    frames: &[Vec<Option<f32>>],
    total_elements: usize,
    applicable_total: usize,
) -> Result<()> {
    if frames.is_empty() || total_elements == 0 {
        return Ok(());
    }
    let frame_count = frames.len() as u32;
    let spatial = writer.spatial_chunk_elements() as usize;
    let mut elem_start = 0usize;
    while elem_start < total_elements {
        let elem_end = (elem_start + spatial).min(total_elements);
        let elem_count = elem_end - elem_start;
        let mut flat = Vec::with_capacity(frames.len() * elem_count);
        for row in frames {
            flat.extend_from_slice(&row[elem_start..elem_end]);
        }
        let applicable_in_chunk =
            applicable_total.saturating_sub(elem_start).min(elem_count) as u32;
        writer.write_chunk(
            metric,
            element_kind,
            frame_start,
            frame_count,
            elem_start as u32,
            elem_count as u32,
            applicable_in_chunk,
            &flat,
        )?;
        elem_start = elem_end;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
