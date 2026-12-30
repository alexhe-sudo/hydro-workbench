//! Pure preflight shared by the host and the worker. No native library needed.
use crate::protocol::Engine;
use hydro_domain::{
    facts::Metric,
    inp::InpDocument,
    output_plan::{ElementSelection, OutputMode, OutputPlan, RetentionPolicy},
    units::DurationSeconds,
};
use std::io::{Error, ErrorKind, Result};

pub fn invalid(msg: impl Into<String>) -> Error {
    Error::new(ErrorKind::InvalidInput, msg.into())
}

pub fn group(section: &str, engine: Engine) -> Option<usize> {
    if engine == Engine::Swmm {
        // SWMM matches section prefixes (text.h), including singular names.
        return [
            &["SUBCATCHMENT"][..],
            &["JUNC", "OUTFALL", "STORAGE", "DIVIDER"],
            &["CONDUIT", "PUMP", "ORIFICE", "WEIR", "OUTLET"],
        ]
        .iter()
        .position(|prefixes| prefixes.iter().any(|prefix| section.starts_with(prefix)));
    }
    match section {
        "JUNCTIONS" | "RESERVOIRS" | "TANKS" => Some(1),
        "PUMPS" | "PIPES" | "VALVES" => Some(2),
        _ => None,
    }
}

pub fn report_group(row: &hydro_domain::inp::InpLine) -> Option<usize> {
    if !row.is_data() || !row.section.starts_with("REPORT") {
        return None;
    }
    let word = row.field(0)?.to_ascii_uppercase();
    ["SUBCATCH", "NODE", "LINK"]
        .iter()
        .position(|key| word.starts_with(key))
}

fn seconds(s: &str) -> Result<f64> {
    let mut t = 0.;
    for (i, v) in s.split(':').enumerate() {
        let n = v.parse::<f64>().map_err(|_| invalid("invalid time"))?;
        if !n.is_finite() || n < 0. || i > 2 || (i > 0 && n >= 60.) {
            return Err(invalid("invalid time"));
        }
        t += n * [3600., 60., 1.][i];
    }
    let t = t.round();
    if !t.is_finite() || t < 0. {
        return Err(invalid("invalid time"));
    }
    Ok(t)
}

/// EPANET times: `HH:MM:SS` is already in seconds and ignores any unit suffix;
/// a bare count uses the explicit unit, defaulting to hours.
fn epanet_seconds(raw: &str, unit: Option<&str>) -> Result<f64> {
    if raw.contains(':') {
        return seconds(raw);
    }
    let value = raw.parse::<f64>().map_err(|_| invalid("invalid time"))?;
    let scale = match unit.map(|u| u.to_ascii_uppercase().chars().next()) {
        None => 3600.,
        Some(Some('S')) => 1.,
        Some(Some('M')) => 60.,
        Some(Some('H')) => 3600.,
        Some(Some('D')) => 86400.,
        _ => return Err(invalid("invalid time unit")),
    };
    let seconds = value * scale;
    if !seconds.is_finite() || seconds < 0. {
        return Err(invalid("invalid time"));
    }
    Ok(seconds.round())
}

fn day(s: &str) -> Result<i64> {
    let bad = || invalid("expected SWMM date MM/DD/YYYY");
    let fields = s
        .split(['/', '-'])
        .map(str::parse::<i64>)
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| bad())?;
    let &[m, d, y] = fields.as_slice() else {
        return Err(bad());
    };
    if !(1..=9999).contains(&y) || !(1..=12).contains(&m) {
        return Err(bad());
    }
    let leap = i64::from(y % 4 == 0 && (y % 100 != 0 || y % 400 == 0));
    let months = [31, 28 + leap, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if !(1..=months[m as usize - 1]).contains(&d) {
        return Err(bad());
    }
    let z = y - 1;
    Ok(z * 365 + z / 4 - z / 100 + z / 400 + months[..m as usize - 1].iter().sum::<i64>() + d)
}

pub fn timing(doc: &InpDocument, engine: Engine) -> Result<(f64, f64)> {
    if engine == Engine::Swmm {
        let opt = |key: &str| {
            doc.lines()
                .iter()
                .rfind(|r| r.is_data() && r.section.starts_with("OPTION") && r.is(0, key))
                .and_then(|r| r.field(1))
        };
        let dates = day(opt("END_DATE").unwrap_or("1/1/2004"))?
            - day(opt("START_DATE").unwrap_or("1/1/2004"))?;
        let duration = dates as f64 * 86400. + seconds(opt("END_TIME").unwrap_or("0"))?
            - seconds(opt("START_TIME").unwrap_or("0"))?;
        if duration <= 0. {
            return Err(invalid("invalid SWMM duration"));
        }
        Ok((
            duration,
            seconds(opt("REPORT_STEP").unwrap_or("0:15"))?.min(duration),
        ))
    } else {
        let mut duration = 0.;
        let mut interval = 3600.;
        for row in doc.rows("TIMES") {
            let (col, val) = if row.is(0, "DURATION") {
                (1, &mut duration)
            } else if row.is(0, "REPORT") && row.is(1, "TIMESTEP") {
                (2, &mut interval)
            } else {
                continue;
            };
            let raw = row.required(col).map_err(invalid)?;
            *val = epanet_seconds(raw, row.field(col + 1))?;
        }
        Ok((duration, interval))
    }
}

// Native SOME lists are additive and may cover only a subset of the model.
// Preserve the source's report scope when the caller did not override it.
fn native_selection(doc: &InpDocument, engine: Engine) -> ElementSelection {
    if engine == Engine::Epanet {
        return ElementSelection::All;
    }
    // Mirror report.c:138-165: each group keeps one final mode (NONE/ALL/SOME)
    // and SOME keeps an additive ID set. A later NONE or ALL replaces the mode
    // without clearing earlier IDs, so only the final mode decides membership.
    let mut mode = [0u8; 3];
    let mut ids = std::collections::HashSet::new();
    for row in doc.lines() {
        if let Some(g) = report_group(row) {
            if row.is(1, "ALL") {
                mode[g] = 1;
            } else if row.is(1, "NONE") {
                mode[g] = 0;
            } else {
                mode[g] = 2;
                ids.extend(
                    row.tokens
                        .iter()
                        .skip(1)
                        .map(|t| (g, t.value.to_ascii_uppercase())),
                );
            }
        }
    }
    let mut selected = vec![];
    let mut complete = true;
    for row in doc.lines().iter().filter(|r| r.is_data()) {
        if let Some(g) = group(&row.section, engine) {
            let id = row.field(0).unwrap();
            if mode[g] == 1 || (mode[g] == 2 && ids.contains(&(g, id.to_ascii_uppercase()))) {
                selected.push(id.to_owned());
            } else {
                complete = false;
            }
        }
    }
    if complete {
        ElementSelection::All
    } else {
        ElementSelection::Ids(selected)
    }
}

pub fn estimate(
    doc: &InpDocument,
    engine: Engine,
    plan: Option<OutputPlan>,
    limit: Option<u64>,
) -> Result<(OutputPlan, u64)> {
    let (duration, interval) = timing(doc, engine)?;
    let scope = native_selection(doc, engine);
    let plan = plan.unwrap_or_else(|| OutputPlan {
        mode: OutputMode::Diagnostic,
        selection: scope.clone(),
        retention: RetentionPolicy::R1,
        preserve_raw_output: true,
        report_interval: DurationSeconds(interval),
        metrics: if engine == Engine::Swmm {
            vec![
                Metric::RelativeWaterDepth,
                Metric::WettedAreaRatio,
                Metric::FlowCapacityRatio,
                Metric::Velocity,
                Metric::Flow,
                Metric::ContinuityError,
            ]
        } else {
            vec![
                Metric::Pressure,
                Metric::Velocity,
                Metric::RequiredDemand,
                Metric::DeliveredCustomerDemand,
                Metric::EmitterFlow,
                Metric::DemandDeficit,
            ]
        },
    });
    let dt = plan.report_interval.0;
    if dt < 1. || dt.fract() != 0. || dt > i32::MAX as f64 || !dt.is_finite() || dt != interval {
        return Err(invalid(
            "output_plan interval differs from model report interval",
        ));
    }
    let rows = doc
        .lines()
        .iter()
        .filter(|r| r.is_data() && group(&r.section, engine).is_some());
    let all = rows.clone().count() as u64;
    let payload = plan
        .estimated_bytes(DurationSeconds(duration), all, 4)
        .map_err(invalid)?;
    // Native output includes all attributes for every reported object, even
    // with metrics=[] or Summary. Allow for headers, IDs and system series.
    let mut count = 0u128;
    let mut names = 0u128;
    let mut total_by_group = [0u128; 3];
    let mut reported_by_group = [0u128; 3];
    let ids = match &plan.selection {
        ElementSelection::All => None,
        ElementSelection::Ids(ids) => Some(
            ids.iter()
                .map(|id| id.to_ascii_uppercase())
                .collect::<std::collections::HashSet<_>>(),
        ),
    };
    for row in rows {
        let g = group(&row.section, engine).unwrap();
        total_by_group[g] += 1;
        let id = row.field(0).unwrap();
        if ids
            .as_ref()
            .is_none_or(|set| set.contains(&id.to_ascii_uppercase()))
        {
            count += 1;
            reported_by_group[g] += 1;
            names += id.len() as u128;
        }
    }
    let matches_scope = match (&scope, &ids) {
        (ElementSelection::All, None) => true,
        (ElementSelection::All, Some(_)) => engine == Engine::Swmm && count == u128::from(all),
        (ElementSelection::Ids(selected), Some(ids)) => {
            selected
                .iter()
                .map(|s| s.to_ascii_uppercase())
                .collect::<std::collections::HashSet<_>>()
                == *ids
        }
        _ => false,
    };
    if !matches_scope {
        return Err(invalid("output_plan selection differs from staged input"));
    }
    let pollutants = doc
        .lines()
        .iter()
        .filter(|r| r.is_data() && r.section.starts_with("POLLUT"))
        .count() as u128;
    let periods = (duration / dt).ceil() as u128 + 1;
    let header = 4096 + names + 128 * count + 1056 * pollutants;
    let native_per_period = if engine == Engine::Swmm {
        // SWMM binary .out per period: 8B date + 15*4B system vars +
        // subcatch*(8+p)*4 + node*(6+p)*4 + link*(5+p)*4.
        68u128
            .checked_add(reported_by_group[0].saturating_mul(4 * (8 + pollutants)))
            .and_then(|v| v.checked_add(reported_by_group[1].saturating_mul(4 * (6 + pollutants))))
            .and_then(|v| v.checked_add(reported_by_group[2].saturating_mul(4 * (5 + pollutants))))
            .ok_or_else(|| invalid("output size overflow"))?
    } else {
        // EPANET ENR per period: 4 floats per node + 8 floats per link.
        reported_by_group[1]
            .saturating_mul(16)
            .checked_add(reported_by_group[2].saturating_mul(32))
            .ok_or_else(|| invalid("output size overflow"))?
    };
    let native = periods
        .checked_mul(native_per_period)
        .and_then(|n| header.checked_add(n))
        .ok_or_else(|| invalid("output size overflow"))?;
    // Additive disk budget: simultaneously present native output + facts +
    // chunked time-series payload (when mode != Summary) + validity bitmaps +
    // index overhead.
    let facts_est = 4096u128
        .saturating_add(u128::from(all).saturating_mul(64))
        .saturating_add(names.saturating_mul(2));
    let chunks_est = if plan.mode == OutputMode::Summary {
        0u128
    } else {
        let (node_metrics, link_metrics): (u128, u128) = if engine == Engine::Epanet {
            (1, 1) // pressure_mpa (nodes), velocity_ms (links)
        } else {
            (2, 3) // depth_m, flooding_m3s (nodes); fill_ratio, velocity_ms, flow_m3s (links)
        };
        let nodes = total_by_group[1];
        let links = total_by_group[2];
        let per_period_values = nodes
            .saturating_mul(node_metrics)
            .saturating_add(links.saturating_mul(link_metrics))
            .saturating_mul(4);
        let per_period_bitmap = nodes
            .div_ceil(8)
            .saturating_mul(node_metrics)
            .saturating_add(links.div_ceil(8).saturating_mul(link_metrics));
        let values = periods
            .checked_mul(per_period_values)
            .ok_or_else(|| invalid("chunk output size overflow"))?;
        let bitmap = periods
            .checked_mul(per_period_bitmap)
            .ok_or_else(|| invalid("chunk bitmap size overflow"))?;
        let index_est = 4096u128
            .saturating_add(names.saturating_mul(2))
            .saturating_add(periods.saturating_mul(4));
        values
            .checked_add(bitmap)
            .and_then(|v| v.checked_add(index_est))
            .ok_or_else(|| invalid("chunk total size overflow"))?
    };
    let additive = native
        .checked_add(facts_est)
        .and_then(|v| v.checked_add(chunks_est))
        .ok_or_else(|| invalid("output size overflow"))?;
    let bytes = payload.max(u64::try_from(additive).map_err(|_| invalid("output size overflow"))?);
    if let Some(max) = limit
        && bytes > max
    {
        return Err(invalid(format!(
            "estimated_output_bytes {bytes} exceeds max_output_bytes {max}"
        )));
    }
    Ok((plan, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn leap_day_and_budget() {
        let d = InpDocument::parse(
            "[OPTIONS]\nSTART_DATE 02/28/2024\nEND_DATE 03/01/2024\nREPORT_STEP 0:05\n",
        )
        .unwrap();
        assert_eq!(timing(&d, Engine::Swmm).unwrap(), (172800., 300.));
        assert!(estimate(&d, Engine::Swmm, None, Some(100)).is_err());
    }

    #[test]
    fn swmm_report_selection_matches_native_state_machine() {
        let d = InpDocument::parse("[JUNCTIONS]\nJ1 0\nJ2 0\n[REPORT]\nNODES J1\nNODES NONE\n")
            .unwrap();
        assert_eq!(
            native_selection(&d, Engine::Swmm),
            ElementSelection::Ids(vec![])
        );
        let d =
            InpDocument::parse("[JUNCTIONS]\nJ1 0\nJ2 0\n[REPORT]\nNODES ALL\nNODES J1\n").unwrap();
        assert_eq!(
            native_selection(&d, Engine::Swmm),
            ElementSelection::Ids(vec!["J1".into()])
        );
    }

    #[test]
    fn epanet_times_accept_units_and_colon_forms() {
        for (value, expected) in [("24", 86400.), ("7200 S", 7200.), ("1 DAY", 86400.)] {
            let d = InpDocument::parse(&format!(
                "[TIMES]\nDURATION {value}\nREPORT TIMESTEP 0:30\n"
            ))
            .unwrap();
            assert_eq!(timing(&d, Engine::Epanet).unwrap(), (expected, 1800.));
        }
    }
}
