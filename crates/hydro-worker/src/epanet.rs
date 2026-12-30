use crate::{
    Result,
    ffi::Project,
    output::{self, EpanetChunkPlan},
    protocol::{Extremes, Facts, Junction, PdaConfig, ResultSummaryArrays, Step},
};
use hydro_domain::{
    facts::ExtremeSource,
    model::DemandModel,
    units::{FOOT_M, Ratio, UnitSystem},
};
use std::ffi::CStr;

pub struct EpanetSolveOutput {
    pub facts: Facts,
    pub header: i32,
    pub has_chunks: bool,
    pub chunks_bytes: u64,
    pub index_blake3: Option<String>,
}

pub fn solve(
    input: &CStr,
    rpt: &CStr,
    out: &CStr,
    pda: Option<PdaConfig>,
    specific_gravity: Ratio,
    model_hash: &str,
    write_chunks: bool,
) -> Result<EpanetSolveOutput> {
    let mut project = Project::open(input, rpt, out)?;
    let size = project.size()?;
    let (pressure_unit, flow_unit) = project.units()?;
    let velocity_unit = match flow_unit.system() {
        UnitSystem::UsCustomary => "ft/s",
        UnitSystem::Si => "m/s",
    }
    .to_owned();
    let vel_scale = if velocity_unit.eq_ignore_ascii_case("ft/s") {
        FOOT_M
    } else {
        1.0
    };
    project.start(pda)?;
    let mut steps = Vec::new();
    let mut internal = Extremes::new(ExtremeSource::InternalStepPeak);
    let mut link_max_velocity: Vec<Option<f64>> = vec![None; size.links.max(0) as usize];
    let mut node_min_pressure_mpa: Vec<Option<f64>> = vec![None; size.nodes.max(0) as usize];
    let mut node_max_pressure_mpa: Vec<Option<f64>> = vec![None; size.nodes.max(0) as usize];
    let mut expected = 0;
    let last = loop {
        let t = project.run()?;
        if t != expected {
            return Err("unexpected hydraulic time".into());
        }
        let mut junctions = Vec::with_capacity(size.junctions as usize);
        for i in 1..=size.junctions {
            let [
                pressure,
                total_demand,
                demand_deficit,
                required_demand,
                emitter_flow,
            ] = project.junction(i)?;
            // hydsolver.c stores demand including emitters. Get the actual solved
            // flow, not a pressure-power approximation or the emitter coefficient.
            let delivered_customer_demand = total_demand - emitter_flow;
            let residual = required_demand - delivered_customer_demand - demand_deficit;
            let scale = 1. + required_demand.abs() + total_demand.abs() + emitter_flow.abs();
            if !residual.is_finite() || !scale.is_finite() || residual.abs() > 1e-10 * scale {
                return Err(format!("demand imbalance at junction {i}, {t}s").into());
            }
            internal.pressure(i as usize, t, pressure)?;
            let p_mpa = pressure_unit.to_si(pressure, specific_gravity).0 / 1_000_000.0;
            if p_mpa.is_finite() {
                let idx = (i - 1) as usize;
                if let Some(slot) = node_min_pressure_mpa.get_mut(idx)
                    && slot.is_none_or(|cur| p_mpa < cur)
                {
                    *slot = Some(p_mpa);
                }
                if let Some(slot) = node_max_pressure_mpa.get_mut(idx)
                    && slot.is_none_or(|cur| p_mpa > cur)
                {
                    *slot = Some(p_mpa);
                }
            }
            if pressure < 0. {
                project.warnings.push(format!(
                    "negative pressure {pressure} at junction {i}, {t}s"
                ));
            }
            junctions.push(Junction {
                pressure,
                total_demand,
                required_demand,
                delivered_customer_demand,
                emitter_flow,
                demand_deficit,
            });
        }
        for i in 1..=size.links {
            let v = project.velocity(i)?;
            internal.velocity(i as usize, t, v)?;
            let abs_v = v.abs();
            if abs_v.is_finite()
                && let Some(slot) = link_max_velocity.get_mut((i - 1) as usize)
                && slot.is_none_or(|cur| abs_v > cur)
            {
                *slot = Some(abs_v);
            }
        }
        steps.push(Step {
            time_seconds: t,
            junctions,
        });
        let dt = project.next()?;
        if dt == 0 {
            break t;
        }
        if dt < 0 {
            return Err("negative hydraulic step".into());
        }
        expected = t.checked_add(dt).ok_or("hydraulic time overflow")?;
    };
    let mut warnings = project.finish(last)?;
    let link_primary: Vec<Option<f64>> = link_max_velocity
        .iter()
        .map(|v| v.map(|x| x * vel_scale))
        .collect();
    let chunk_plan = write_chunks.then(|| EpanetChunkPlan {
        model_hash,
        pressure_unit,
        specific_gravity,
        velocity_unit: &velocity_unit,
        extreme_node_index: internal.minimum_pressure.index,
        extreme_link_index: internal.maximum_velocity.index,
        summary: ResultSummaryArrays {
            node_primary: node_min_pressure_mpa,
            node_secondary: node_max_pressure_mpa,
            link_primary,
            link_secondary: Vec::new(),
            extreme_node_id: None,
            extreme_link_id: None,
        },
    });
    let report = output::read(out, &size, &mut warnings, chunk_plan)?;
    Ok(EpanetSolveOutput {
        facts: Facts {
            engine: crate::protocol::Engine::Epanet,
            demand_model: if pda.is_some() {
                DemandModel::Pda
            } else {
                DemandModel::Dda
            },
            pressure_unit,
            flow_unit,
            velocity_unit,
            warnings,
            node_ids: report.nodes,
            link_ids: report.links,
            steps,
            report_start_seconds: report.start,
            report_step_seconds: report.step,
            report_periods: report.periods,
            internal,
            report: report.extremes,
            link_max_velocity,
        },
        header: report.version,
        has_chunks: report.has_chunks,
        chunks_bytes: report.chunks_bytes,
        index_blake3: report.index_blake3,
    })
}
