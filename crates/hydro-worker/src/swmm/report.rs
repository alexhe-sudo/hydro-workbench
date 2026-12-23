use crate::{
    Result,
    protocol::{Balance, Continuity},
};

fn check(name: &str, api: f32, flags: i32, mask: i32, report: &[f64]) -> Result<Balance> {
    if flags & mask == 0 {
        return Ok(Balance::NotApplicable);
    }
    if flags & 8 == 0 {
        return Ok(Balance::Unknown);
    }
    let api = f64::from(api);
    // massbal_getQualError returns the SIGNED largest absolute error.
    // Different pollutants can tie after %.3f rounding.
    let largest = report
        .iter()
        .map(|v| v.abs())
        .reduce(f64::max)
        .ok_or_else(|| format!("model.rpt missing {name} continuity error"))?;
    let tolerance = 0.0005 + api.abs() * f64::from(f32::EPSILON);
    if !api.is_finite()
        || !report
            .iter()
            .any(|v| v.abs() == largest && (api - v).abs() <= tolerance)
    {
        return Err(format!("{name} continuity mismatch: API {api}, model.rpt {report:?}").into());
    }
    Ok(Balance::Measured(api))
}

pub fn parse(text: &str, api: [f32; 3], flags: i32, si: bool) -> Result<Continuity> {
    let mut sections = [vec![], vec![], vec![]];
    let mut current = None;
    let mut flood = None;
    for row in text.lines().map(str::trim) {
        if let Some(i) = [
            "Runoff Quantity Continuity",
            "Flow Routing Continuity",
            "Quality Routing Continuity",
        ]
        .iter()
        .position(|s| row.starts_with(s))
        {
            current = Some(i);
        } else if row.is_empty() || row.contains(" Continuity ") {
            current = None;
        } else if let Some(i) = current {
            if let Some(fields) = row.strip_prefix("Continuity Error (%) .....") {
                for field in fields.split_whitespace() {
                    let v = field.parse::<f64>()?;
                    if !v.is_finite() {
                        return Err("invalid model.rpt continuity".into());
                    }
                    sections[i].push(v);
                }
                current = None;
            } else if i == 1 && row.starts_with("Flooding Loss ") {
                let n = row
                    .split_whitespace()
                    .next_back()
                    .ok_or("missing flooding loss")?
                    .parse::<f64>()?;
                if !n.is_finite() {
                    return Err("invalid flooding loss".into());
                }
                flood = Some(n);
            }
        }
    }
    let [runoff, flow, quality] = sections;
    if runoff.len() > 1 || flow.len() > 1 {
        return Err("ambiguous model.rpt balance".into());
    }
    Ok(Continuity {
        verification_issue: (flags & 8 == 0).then(|| {
            "SWMM skipped mass balance statistics; model.rpt continuity unavailable".into()
        }),
        runoff_err: check("runoff", api[0], flags, 1, &runoff)?,
        flow_err: check("flow", api[1], flags, 2, &flow)?,
        qual_err: check("quality", api[2], flags, 4, &quality)?,
        report_runoff: runoff.first().copied(),
        report_flow: flow.first().copied(),
        report_quality: quality,
        flooding_loss_million: flood,
        volume_unit: if si { "10^6 L" } else { "10^6 US gal" }.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_conflicting_and_disabled_statistics() {
        let text = "Flow Routing Continuity\nContinuity Error (%) ..... 0.456\nQuality Routing Continuity\nContinuity Error (%) ..... 0.010 -0.050";
        assert!(parse(text, [0., 0.454, 0.], 10, true).is_err());
        assert!(parse("", [0.; 3], 10, true).is_err());
        assert!(parse(text, [0., 0.4564, -0.05], 14, true).is_ok());
        assert_eq!(
            parse("", [0.; 3], 2, true).unwrap().flow_err,
            Balance::Unknown
        );
    }
}
