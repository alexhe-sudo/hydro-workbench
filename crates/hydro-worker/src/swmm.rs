//! Keep model step samples and native output frames strictly separate.
mod report;
use crate::{
    Result,
    ffi::{
        smo::{Reader, Variable},
        swmm::Session,
    },
    protocol::{Engine, Geometry, Peak, SwmmExtremes, SwmmFacts, SwmmLink},
};
use hydro_domain::facts::ExtremeSource;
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

fn frames(
    reader: &Reader,
    nodes: &[String],
    links: &[SwmmLink],
    start: f64,
    routing: bool,
) -> Result<SwmmExtremes> {
    use Variable::*;
    let mut peaks = SwmmExtremes::new(ExtremeSource::ReportStepExtreme);
    let node_map = indices(&reader.nodes, nodes.iter().map(String::as_str))?;
    let link_map = indices(&reader.links, links.iter().map(|l| l.id.as_str()))?;
    let mut previous = None;
    for a in (0..reader.periods).step_by(4096) {
        let range = a..(a + 4096).min(reader.periods);
        let mut times = vec![];
        for p in range.clone() {
            let t = reader.seconds(p, start)?;
            let dt = f64::from(reader.step);
            if t < dt || t % dt != 0. || previous.is_some_and(|s| t != s + dt) {
                return Err("inconsistent report times".into());
            }
            times.push(t);
            previous = Some(t);
        }
        if !routing {
            continue;
        }
        for (j, &i) in node_map.iter().enumerate() {
            let d = reader.series(j, Depth, range.clone())?;
            let f = reader.series(j, Flooding, range.clone())?;
            for (p, &t) in times.iter().enumerate() {
                peaks.node(&nodes[i], i, t, [d[p].into(), f[p].into()])?;
            }
        }
        for (j, &i) in link_map.iter().enumerate() {
            let link = &links[i];
            // Non-conduit LINK_CAPACITY is the control setting, never A/Afull.
            let Some(g) = &link.conduit else { continue };
            let q = reader.series(j, Flow, range.clone())?;
            let d = reader.series(j, LinkDepth, range.clone())?;
            let u = reader.series(j, Velocity, range.clone())?;
            let c = reader.series(j, Capacity, range.clone())?;
            for (p, &t) in times.iter().enumerate() {
                peaks.pipe(
                    &link.id,
                    g,
                    i,
                    t,
                    [q[p].into(), d[p].into(), u[p].into(), c[p].into()],
                )?;
            }
        }
    }
    Ok(peaks)
}

pub fn solve(threads: u32) -> Result<(SwmmFacts, i32)> {
    let mut session = Session::start(threads)?;
    let start = session.start_date();
    let threads_effective = session.threads();
    let (flow_unit, si) = session.units()?;
    let length_unit = if si { "m" } else { "ft" };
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
    let report = frames(&reader, &node_ids, &links, start, routing)?;
    Ok((
        SwmmFacts {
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
        reader.version,
    ))
}

fn update_max(slot: &mut Option<f64>, value: f64) {
    if value.is_finite() && slot.is_none_or(|cur| value > cur) {
        *slot = Some(value);
    }
}
