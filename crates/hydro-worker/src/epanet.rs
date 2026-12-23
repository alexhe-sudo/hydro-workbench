use crate::{
    Result,
    ffi::Project,
    output,
    protocol::{Extremes, Facts, Junction, PdaConfig, Step},
};
use hydro_domain::{facts::ExtremeSource, model::DemandModel, units::UnitSystem};
use std::ffi::CStr;

pub fn solve(input: &CStr, rpt: &CStr, out: &CStr, pda: Option<PdaConfig>) -> Result<(Facts, i32)> {
    let mut project = Project::open(input, rpt, out)?;
    let size = project.size()?;
    let (pressure_unit, flow_unit) = project.units()?;
    let velocity_unit = match flow_unit.system() {
        UnitSystem::UsCustomary => "ft/s",
        UnitSystem::Si => "m/s",
    }
    .to_owned();
    project.start(pda)?;
    let mut steps = Vec::new();
    let mut internal = Extremes::new(ExtremeSource::InternalStepPeak);
    let mut link_max_velocity: Vec<Option<f64>> = vec![None; size.links.max(0) as usize];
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
    let report = output::read(out, &size, &mut warnings)?;
    Ok((
        Facts {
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
        report.version,
    ))
}
