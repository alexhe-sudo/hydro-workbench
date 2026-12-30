//! Keep model step samples and native output frames strictly separate.
mod report;
use crate::{
    Result,
    ffi::{smo::Reader, swmm::Session},
    protocol::{
        Engine, Geometry, LinkKind, Peak, ResultElementKind, ResultMetricSpec, ResultSummaryArrays,
        SwmmExtremes, SwmmFacts, SwmmLink,
    },
    result_chunks::{
        ChunkedResultWriter, DEFAULT_SPATIAL_CHUNK_ELEMENTS, DEFAULT_TIME_CHUNK_FRAMES,
    },
};
use hydro_domain::{
    facts::ExtremeSource,
    units::{FOOT_M, SwmmFlowUnit},
};
use std::{
    collections::{HashMap, HashSet},
    fs,
};

fn peak(
    slot: &mut Option<Peak>,
    id: &str,
    index: usize,
    time_seconds: f64,
    value: f64,
) -> Result<()> {
    if !value.is_finite() {
        return Err(format!("non-finite result at {id}").into());
    }
    if slot.as_ref().is_none_or(|x| {
        value > x.value || (x.value == value && (time_seconds, index) < (x.time_seconds, x.index))
    }) {
        *slot = Some(Peak {
            id: id.to_owned(),
            index,
            time_seconds,
            value,
        })
    }
    Ok(())
}

impl SwmmExtremes {
    fn new(source: ExtremeSource) -> Self {
        Self {
            source,
            node_depth: None,
            flooding_rate: None,
            relative_water_depth: None,
            wetted_area_ratio: None,
            flow_capacity_ratio: None,
            velocity: None,
            flow: None,
        }
    }
    fn node(&mut self, id: &str, i: usize, t: f64, [depth, overflow]: [f64; 2]) -> Result<()> {
        peak(&mut self.node_depth, id, i, t, depth)?;
        peak(&mut self.flooding_rate, id, i, t, overflow)
    }
    fn pipe(
        &mut self,
        id: &str,
        g: &Geometry,
        i: usize,
        t: f64,
        [flow, depth, velocity, capacity]: [f64; 4],
    ) -> Result<()> {
        peak(&mut self.flow, id, i, t, flow.abs())?;
        peak(&mut self.velocity, id, i, t, velocity.abs())?;
        if g.section != "DUMMY" {
            if g.y_full > 0. {
                peak(&mut self.relative_water_depth, id, i, t, depth / g.y_full)?;
            }
            if g.a_full > 0. {
                peak(&mut self.wetted_area_ratio, id, i, t, capacity)?;
            }
            if g.q_full > 0. {
                peak(
                    &mut self.flow_capacity_ratio,
                    id,
                    i,
                    t,
                    flow.abs() / g.q_full,
                )?;
            }
        }
        Ok(())
    }
}

fn indices<'a>(reported: &[String], model: impl Iterator<Item = &'a str>) -> Result<Vec<usize>> {
    let by_id: HashMap<_, _> = model.enumerate().map(|(i, id)| (id, i)).collect();
    let mut seen = HashSet::new();
    reported
        .iter()
        .map(|id| {
            if !seen.insert(id) {
                return Err("duplicate SMO ID".into());
            }
            Ok(*by_id.get(id.as_str()).ok_or("unknown SMO ID")?)
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn frames(
    reader: &Reader,
    nodes: &[String],
    links: &[SwmmLink],
    start: f64,
    routing: bool,
    len_scale: f64,
    vel_scale: f64,
    flow_unit: Option<SwmmFlowUnit>,
    chunk_config: Option<(&str, ResultSummaryArrays)>,
) -> Result<(SwmmExtremes, bool, u64, Option<String>)> {
    let mut scratch = Vec::new();
    let mut peaks = SwmmExtremes::new(ExtremeSource::ReportStepExtreme);
    let node_map = indices(&reader.nodes, nodes.iter().map(String::as_str))?;
    let link_map = indices(&reader.links, links.iter().map(|l| l.id.as_str()))?;
    let mut chunk_writer = if chunk_config.is_some() && routing && reader.periods > 0 {
        Some(ChunkedResultWriter::create(
            DEFAULT_TIME_CHUNK_FRAMES,
            DEFAULT_SPATIAL_CHUNK_ELEMENTS,
        )?)
    } else {
        None
    };
    let mut all_times: Vec<i64> = Vec::with_capacity(reader.periods);
    let mut previous = None;
    let time_chunk = DEFAULT_TIME_CHUNK_FRAMES as usize;
    let node_count = nodes.len();
    let link_count = links.len();
    let pipe_mask: Vec<bool> = links
        .iter()
        .map(|l| {
            l.conduit
                .as_ref()
                .is_some_and(|g| g.section != "DUMMY" && g.y_full > 0.0)
        })
        .collect();
    let flow_mask: Vec<bool> = links
        .iter()
        .zip(&pipe_mask)
        .map(|(l, pipe)| *pipe || l.kind == LinkKind::Pump)
        .collect();
    let applicable = |mask: &[bool]| mask.iter().filter(|&&x| x).count() as u32;
    let mut fill_covered_flags = vec![false; link_count];
    let mut vel_covered_flags = vec![false; link_count];
    let mut flow_covered_flags = vec![false; link_count];
    let mut node_covered_flags = vec![false; node_count];

    // Stream by `time_chunk` (default 16 frames) when writing chunked results so peak worker
    // memory stays strictly O(time_chunk * elements) even on 100k-element / 4096-frame models,
    // and drop node buffers before allocating link buffers.
    let batch_stride = if chunk_writer.is_some() {
        time_chunk.max(1)
    } else {
        4096
    };

    for a in (0..reader.periods).step_by(batch_stride) {
        let range = a..(a + batch_stride).min(reader.periods);
        let mut times = vec![];
        for p in range.clone() {
            let t = reader.seconds(p, start)?;
            let dt = f64::from(reader.step);
            if t < dt || t % dt != 0. || previous.is_some_and(|s| t != s + dt) {
                return Err("inconsistent report times".into());
            }
            times.push(t);
            all_times.push(t.round() as i64);
            previous = Some(t);
        }
        if !routing {
            continue;
        }
        let batch_len = times.len();
        let frame_start = a as u32;

        {
            let mut depth_flat: Vec<f32> = if chunk_writer.is_some() {
                vec![f32::NAN; batch_len * node_count]
            } else {
                Vec::new()
            };
            let mut flood_flat: Vec<f32> = if chunk_writer.is_some() {
                vec![f32::NAN; batch_len * node_count]
            } else {
                Vec::new()
            };

            for (p, &t) in times.iter().enumerate() {
                reader.visit_frame(a + p, false, &mut scratch, |j, row| {
                    let i = node_map[j];
                    let (d, f) = (row[0], row[5]);
                    if !row.iter().all(|x| x.is_finite()) {
                        return Err("non-finite SWMM hydraulic result".into());
                    }
                    peaks.node(&nodes[i], i, t, [d.into(), f.into()])?;
                    if chunk_writer.is_some() {
                        let cell = p * node_count + i;
                        let dm = f64::from(d) * len_scale;
                        if dm.is_finite() {
                            depth_flat[cell] = dm as f32;
                            node_covered_flags[i] = true;
                        }
                        if let Some(u) = flow_unit {
                            let fm = u.flow_to_si(f64::from(f)).0;
                            if fm.is_finite() {
                                flood_flat[cell] = fm as f32;
                            }
                        }
                    }
                    Ok(())
                })?;
            }
            if let Some(writer) = &mut chunk_writer {
                flush_swmm_window_flat(
                    writer,
                    "depth_m",
                    ResultElementKind::Node,
                    frame_start,
                    batch_len,
                    &depth_flat,
                    node_count,
                    None,
                )?;
                flush_swmm_window_flat(
                    writer,
                    "flooding_m3s",
                    ResultElementKind::Node,
                    frame_start,
                    batch_len,
                    &flood_flat,
                    node_count,
                    None,
                )?;
            }
        }

        {
            let mut fill_flat: Vec<f32> = if chunk_writer.is_some() {
                vec![f32::NAN; batch_len * link_count]
            } else {
                Vec::new()
            };
            let mut vel_flat: Vec<f32> = if chunk_writer.is_some() {
                vec![f32::NAN; batch_len * link_count]
            } else {
                Vec::new()
            };
            let mut flow_flat: Vec<f32> = if chunk_writer.is_some() {
                vec![f32::NAN; batch_len * link_count]
            } else {
                Vec::new()
            };

            for (p, &t) in times.iter().enumerate() {
                reader.visit_frame(a + p, true, &mut scratch, |j, row| {
                    let i = link_map[j];
                    let link = &links[i];
                    // Pump LINK_CAPACITY is a setting. Only report its flow magnitude.
                    if link.conduit.is_none() && link.kind != LinkKind::Pump {
                        return Ok(());
                    }
                    let (q, d, u, c) = (row[0], row[1], row[2], row[4]);
                    if !q.is_finite() {
                        return Err("non-finite SWMM flow".into());
                    }
                    let cell = p * link_count + i;
                    if chunk_writer.is_some()
                        && flow_mask[i]
                        && let Some(fu) = flow_unit
                    {
                        let qm = fu.flow_to_si(f64::from(q).abs()).0 as f32;
                        if !qm.is_finite() {
                            return Err("SWMM flow outside result range".into());
                        }
                        flow_flat[cell] = qm;
                        flow_covered_flags[i] = true;
                    }
                    let Some(g) = &link.conduit else {
                        return Ok(());
                    };
                    if !row.iter().all(|x| x.is_finite()) {
                        return Err("non-finite SWMM hydraulic result".into());
                    }
                    peaks.pipe(&link.id, g, i, t, [q.into(), d.into(), u.into(), c.into()])?;
                    if chunk_writer.is_some() && pipe_mask[i] {
                        let hd = f64::from(d) / g.y_full;
                        if hd.is_finite() {
                            fill_flat[cell] = hd as f32;
                            fill_covered_flags[i] = true;
                        }
                        let vm = f64::from(u).abs() * vel_scale;
                        if vm.is_finite() {
                            vel_flat[cell] = vm as f32;
                            vel_covered_flags[i] = true;
                        }
                    }
                    Ok(())
                })?;
            }
            if let Some(writer) = &mut chunk_writer {
                flush_swmm_window_flat(
                    writer,
                    "fill_ratio",
                    ResultElementKind::Link,
                    frame_start,
                    batch_len,
                    &fill_flat,
                    link_count,
                    Some(&pipe_mask),
                )?;
                flush_swmm_window_flat(
                    writer,
                    "velocity_ms",
                    ResultElementKind::Link,
                    frame_start,
                    batch_len,
                    &vel_flat,
                    link_count,
                    Some(&pipe_mask),
                )?;
                flush_swmm_window_flat(
                    writer,
                    "flow_m3s",
                    ResultElementKind::Link,
                    frame_start,
                    batch_len,
                    &flow_flat,
                    link_count,
                    Some(&flow_mask),
                )?;
            }
        }
    }

    let (has_chunks, chunks_bytes, index_blake3) = match (chunk_config, chunk_writer) {
        (Some((model_hash, summary)), Some(writer)) => {
            let node_covered = node_covered_flags.into_iter().filter(|b| *b).count() as u32;
            let fill_covered = fill_covered_flags.into_iter().filter(|b| *b).count() as u32;
            let vel_covered = vel_covered_flags.into_iter().filter(|b| *b).count() as u32;
            let flow_covered = flow_covered_flags.into_iter().filter(|b| *b).count() as u32;
            let report_start = all_times.first().copied().unwrap_or(0);
            let metrics = vec![
                ResultMetricSpec {
                    metric: "depth_m".to_owned(),
                    unit: "m".to_owned(),
                    element_kind: ResultElementKind::Node,
                    source: ExtremeSource::ReportStepExtreme,
                    element_count: node_count as u32,
                    covered_count: node_covered,
                    applicable_count: node_count as u32,
                },
                ResultMetricSpec {
                    metric: "flooding_m3s".to_owned(),
                    unit: "m3/s".to_owned(),
                    element_kind: ResultElementKind::Node,
                    source: ExtremeSource::ReportStepExtreme,
                    element_count: node_count as u32,
                    covered_count: if flow_unit.is_some() { node_covered } else { 0 },
                    applicable_count: node_count as u32,
                },
                ResultMetricSpec {
                    metric: "fill_ratio".to_owned(),
                    unit: "ratio".to_owned(),
                    element_kind: ResultElementKind::Link,
                    source: ExtremeSource::ReportStepExtreme,
                    element_count: link_count as u32,
                    covered_count: fill_covered,
                    applicable_count: applicable(&pipe_mask),
                },
                ResultMetricSpec {
                    metric: "velocity_ms".to_owned(),
                    unit: "m/s".to_owned(),
                    element_kind: ResultElementKind::Link,
                    source: ExtremeSource::ReportStepExtreme,
                    element_count: link_count as u32,
                    covered_count: vel_covered,
                    applicable_count: applicable(&pipe_mask),
                },
                ResultMetricSpec {
                    metric: "flow_m3s".to_owned(),
                    unit: "m3/s".to_owned(),
                    element_kind: ResultElementKind::Link,
                    source: ExtremeSource::ReportStepExtreme,
                    element_count: link_count as u32,
                    covered_count: if flow_unit.is_some() { flow_covered } else { 0 },
                    applicable_count: applicable(&flow_mask),
                },
            ];
            let link_ids: Vec<String> = links.iter().map(|l| l.id.clone()).collect();
            let (bytes, idx_hash) = writer.finish_and_publish(
                Engine::Swmm,
                model_hash.to_owned(),
                report_start,
                i64::from(reader.step),
                all_times,
                nodes.to_vec(),
                link_ids,
                metrics,
                summary,
            )?;
            (true, bytes, Some(idx_hash))
        }
        _ => (false, 0, None),
    };
    Ok((peaks, has_chunks, chunks_bytes, index_blake3))
}

#[allow(clippy::too_many_arguments)]
fn flush_swmm_window_flat(
    writer: &mut ChunkedResultWriter,
    metric: &str,
    element_kind: ResultElementKind,
    frame_start: u32,
    frame_count: usize,
    matrix: &[f32],
    total_elements: usize,
    mask: Option<&[bool]>,
) -> Result<()> {
    if frame_count == 0 || total_elements == 0 {
        return Ok(());
    }
    let spatial = writer.spatial_chunk_elements() as usize;
    let mut elem_start = 0usize;
    while elem_start < total_elements {
        let elem_end = (elem_start + spatial).min(total_elements);
        let elem_count = elem_end - elem_start;
        let mut flat = Vec::with_capacity(frame_count * elem_count);
        for f in 0..frame_count {
            let row_base = f * total_elements;
            for &val in &matrix[row_base + elem_start..row_base + elem_end] {
                flat.push(val.is_finite().then_some(val));
            }
        }
        let applicable_in_chunk = mask.map_or(elem_count, |m| {
            m[elem_start..elem_end].iter().filter(|&&x| x).count()
        }) as u32;
        writer.write_chunk(
            metric,
            element_kind,
            frame_start,
            frame_count as u32,
            elem_start as u32,
            elem_count as u32,
            applicable_in_chunk,
            &flat,
        )?;
        elem_start = elem_end;
    }
    Ok(())
}

pub struct SwmmSolveOutput {
    pub facts: SwmmFacts,
    pub header: i32,
    pub has_chunks: bool,
    pub chunks_bytes: u64,
    pub index_blake3: Option<String>,
}

pub fn solve(threads: u32, model_hash: &str, write_chunks: bool) -> Result<SwmmSolveOutput> {
    let mut session = Session::start(threads)?;
    let start = session.start_date();
    let threads_effective = session.threads();
    let (flow_unit, si) = session.units()?;
    let length_unit = if si { "m" } else { "ft" };
    let len_scale = if si { 1.0 } else { FOOT_M };
    let vel_scale = len_scale;
    let parsed_flow_unit = flow_unit.parse::<SwmmFlowUnit>().ok();
    let node_ids = session.nodes()?;
    let links = session.links()?;
    let routing = session.modules() & 2 != 0;
    let mut internal = SwmmExtremes::new(ExtremeSource::InternalStepPeak);
    let mut node_max_depth: Vec<Option<f64>> = vec![None; node_ids.len()];
    let mut node_max_flooding: Vec<Option<f64>> = vec![None; node_ids.len()];
    let mut link_max_relative_depth: Vec<Option<f64>> = vec![None; links.len()];
    let mut link_max_relative_depth_time_seconds = vec![None; links.len()];
    let mut link_max_velocity: Vec<Option<f64>> = vec![None; links.len()];
    let mut internal_steps = 0;
    let mut last = 0.;
    loop {
        let (t, done) = session.step()?;
        if t <= last {
            return Err("non-advancing routing clock".into());
        }
        last = t;
        internal_steps += 1;
        if routing {
            for (i, id) in node_ids.iter().enumerate() {
                let sample = session.node(i);
                internal.node(id, i, t, sample)?;
                update_max(&mut node_max_depth[i], sample[0]);
                update_max(&mut node_max_flooding[i], sample[1]);
            }
            for (i, link) in links.iter().enumerate() {
                if let Some(g) = &link.conduit {
                    let sample = session.conduit(i)?;
                    internal.pipe(&link.id, g, i, t, sample)?;
                    update_max(&mut link_max_velocity[i], sample[2].abs());
                    if g.section != "DUMMY" && g.y_full > 0. {
                        let hd = sample[1] / g.y_full;
                        // pipe() already checked finiteness. Keep the earliest step on ties.
                        if link_max_relative_depth[i].is_none_or(|previous| hd > previous) {
                            link_max_relative_depth[i] = Some(hd);
                            link_max_relative_depth_time_seconds[i] = Some(t);
                        }
                    }
                }
            }
        }
        if done {
            break;
        }
    }
    let (api, flags) = session.finish()?;
    let continuity = report::parse(
        &String::from_utf8_lossy(&fs::read("model.rpt")?),
        api,
        flags,
        si,
    )?;
    let reader = Reader::open()?;
    let summary = ResultSummaryArrays {
        node_primary: node_max_depth
            .iter()
            .map(|d| d.map(|v| v * len_scale))
            .collect(),
        node_secondary: node_max_flooding
            .iter()
            .map(|q| q.and_then(|v| parsed_flow_unit.map(|u| u.flow_to_si(v).0)))
            .collect(),
        link_primary: link_max_relative_depth.clone(),
        link_secondary: link_max_velocity
            .iter()
            .map(|v| v.map(|x| x * vel_scale))
            .collect(),
        extreme_node_id: internal
            .flooding_rate
            .as_ref()
            .filter(|p| p.value > 0.0)
            .or(internal.node_depth.as_ref())
            .map(|p| p.id.clone()),
        extreme_link_id: internal.relative_water_depth.as_ref().map(|p| p.id.clone()),
    };
    let (report, has_chunks, chunks_bytes, index_blake3) = frames(
        &reader,
        &node_ids,
        &links,
        start,
        routing,
        len_scale,
        vel_scale,
        parsed_flow_unit,
        write_chunks.then_some((model_hash, summary)),
    )?;
    Ok(SwmmSolveOutput {
        facts: SwmmFacts {
            engine: Engine::Swmm,
            length_unit: length_unit.into(),
            velocity_unit: format!("{length_unit}/s"),
            flow_unit: flow_unit.into(),
            node_ids,
            links,
            report_node_ids: reader.nodes,
            report_link_ids: reader.links,
            report_periods: reader.periods,
            report_step_seconds: reader.step,
            internal_steps,
            internal,
            report,
            continuity,
            threads_effective,
            node_max_depth,
            node_max_flooding,
            link_max_relative_depth,
            link_max_relative_depth_time_seconds,
            link_max_velocity,
        },
        header: reader.version,
        has_chunks,
        chunks_bytes,
        index_blake3,
    })
}

fn update_max(slot: &mut Option<f64>, value: f64) {
    if value.is_finite() && slot.is_none_or(|cur| value > cur) {
        *slot = Some(value);
    }
}
