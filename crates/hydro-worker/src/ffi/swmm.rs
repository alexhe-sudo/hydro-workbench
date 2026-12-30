//! The solver has process-global storage. A second open in this process is
//! forbidden, including after a failed open. Never share a session across threads.
use crate::{
    Result,
    protocol::{Geometry, LinkKind, SwmmLink},
};
use std::{
    ffi::{CStr, c_char, c_int},
    marker::PhantomData,
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering},
};

unsafe extern "C" {
    fn swmm_open(input: *const c_char, rpt: *const c_char, out: *const c_char) -> c_int;
    fn swmm_start(save: c_int) -> c_int;
    fn swmm_step(days: *mut f64) -> c_int;
    fn swmm_end() -> c_int;
    fn swmm_getMassBalErr(runoff: *mut f32, flow: *mut f32, quality: *mut f32) -> c_int;
    fn swmm_report() -> c_int;
    fn swmm_close() -> c_int;
    fn swmm_getCount(kind: c_int) -> c_int;
    fn swmm_getName(kind: c_int, index: c_int, name: *mut c_char, size: c_int);
    fn swmm_getValue(property: c_int, index: c_int) -> f64;
    fn swmm_getVersion() -> c_int;
    fn hw_swmm_threads() -> c_int;
    fn hw_swmm_limit(cap: c_int);
    fn hw_swmm_seconds() -> f64;
    fn hw_swmm_averages() -> c_int;
    fn hw_swmm_modules() -> c_int;
    fn hw_swmm_section(index: c_int) -> *const c_char;
    fn hw_swmm_area(index: c_int) -> f64;
    fn hw_swmm_barrels(index: c_int) -> c_int;
    fn hw_swmm_capacity(index: c_int) -> f64;
}

fn check(code: i32, call: &str) -> Result<()> {
    if code != 0 {
        return Err(format!("{call} error {code}, see model.rpt").into());
    }
    Ok(())
}
pub fn version() -> i32 {
    unsafe { swmm_getVersion() }
}
pub struct Session {
    started: bool,
    open: bool,
    _local: PhantomData<Rc<()>>,
}
impl Drop for Session {
    fn drop(&mut self) {
        unsafe {
            if self.started {
                swmm_end();
            }
            if self.open {
                swmm_close();
            }
        }
    }
}

fn name(kind: i32, index: i32) -> Result<String> {
    let mut buf = [0i8; 1025];
    unsafe {
        swmm_getName(kind, index, buf.as_mut_ptr(), 1024);
    }
    let id = unsafe { CStr::from_ptr(buf.as_ptr()) }.to_str()?;
    if id.is_empty() {
        return Err("missing SWMM identifier".into());
    }
    Ok(id.into())
}
fn value(code: i32, i: i32) -> f64 {
    unsafe { swmm_getValue(code, i) }
}
fn count(kind: i32) -> Result<i32> {
    let n = unsafe { swmm_getCount(kind) };
    if n < 0 {
        return Err(format!("swmm_getCount({kind}) error {n}").into());
    }
    Ok(n)
}

fn errors() -> Result<[f32; 3]> {
    let (mut r, mut f, mut q) = (0., 0., 0.);
    check(
        unsafe { swmm_getMassBalErr(&mut r, &mut f, &mut q) },
        "swmm_getMassBalErr",
    )?;
    Ok([r, f, q])
}

impl Session {
    pub fn start(threads: u32) -> Result<Self> {
        static CLAIM: AtomicBool = AtomicBool::new(false);
        if !(1..=64).contains(&threads) || CLAIM.swap(true, Ordering::SeqCst) {
            return Err("invalid SWMM quota or repeated open".into());
        }
        let mut session = Self {
            started: false,
            open: true,
            _local: PhantomData,
        };
        unsafe {
            hw_swmm_limit(threads as i32);
            check(
                swmm_open(
                    c"model.inp".as_ptr(),
                    c"model.rpt".as_ptr(),
                    c"model.out".as_ptr(),
                ),
                "swmm_open",
            )?;
            if !(1..=threads).contains(&session.threads()) {
                return Err("invalid effective SWMM threads".into());
            }
            if hw_swmm_averages() != 0 {
                return Err("AVERAGES YES cannot supply report-time extrema".into());
            }
            check(swmm_start(1), "swmm_start")?;
            session.started = true;
        }
        Ok(session)
    }
    pub fn threads(&self) -> u32 {
        unsafe { hw_swmm_threads() as u32 }
    }
    pub fn start_date(&self) -> f64 {
        value(0, 0)
    }
    pub fn units(&self) -> Result<(&'static str, bool)> {
        let i = value(8, 0) as usize;
        let unit = ["CFS", "GPM", "MGD", "CMS", "LPS", "MLD"]
            .get(i)
            .ok_or("unknown flow units")?;
        Ok((unit, i >= 3))
    }
    pub fn nodes(&self) -> Result<Vec<String>> {
        (0..count(2)?).map(|i| name(2, i)).collect()
    }
    pub fn links(&self) -> Result<Vec<SwmmLink>> {
        (0..count(3)?)
            .map(|i| {
                let kind = match value(400, i) as i32 {
                    0 => LinkKind::Conduit,
                    1 => LinkKind::Pump,
                    2 => LinkKind::Orifice,
                    3 => LinkKind::Weir,
                    4 => LinkKind::Outlet,
                    _ => return Err("invalid link type".into()),
                };
                let conduit = if kind == LinkKind::Conduit {
                    // All three accessors require a validated conduit index.
                    let section = unsafe { hw_swmm_section(i) };
                    if section.is_null() {
                        return Err("unknown conduit section".into());
                    }
                    let section = unsafe { CStr::from_ptr(section) }.to_str()?.to_owned();
                    let barrels = unsafe { hw_swmm_barrels(i) };
                    let a_full = unsafe { hw_swmm_area(i) };
                    let y_full = value(405, i);
                    let q_full = value(406, i) * f64::from(barrels);
                    if ![a_full, y_full, q_full].iter().all(|v| v.is_finite()) || barrels < 1 {
                        return Err("invalid conduit geometry".into());
                    }
                    Some(Geometry {
                        section,
                        y_full,
                        q_full,
                        barrels,
                        a_full,
                    })
                } else {
                    None
                };
                Ok(SwmmLink {
                    id: name(3, i)?,
                    kind,
                    conduit,
                })
            })
            .collect()
    }
    pub fn step(&mut self) -> Result<(f64, bool)> {
        let mut days = 0.;
        check(unsafe { swmm_step(&mut days) }, "swmm_step")?;
        // On the last successful step days is the termination sentinel 0.
        let seconds = unsafe { hw_swmm_seconds() };
        if !seconds.is_finite() || !days.is_finite() {
            return Err("invalid SWMM clock".into());
        }
        Ok((seconds, days == 0.))
    }
    pub fn node(&self, i: usize) -> [f64; 2] {
        [value(303, i as i32), value(308, i as i32)]
    }
    pub fn conduit(&self, i: usize) -> Result<[f64; 4]> {
        let i = i32::try_from(i)?;
        if i >= unsafe { swmm_getCount(3) } || value(400, i) != 0. {
            return Err("invalid conduit index".into());
        }
        Ok([value(410, i), value(411, i), value(412, i), unsafe {
            hw_swmm_capacity(i)
        }])
    }
    pub fn modules(&self) -> i32 {
        unsafe { hw_swmm_modules() }
    }
    pub fn finish(mut self) -> Result<([f32; 3], i32)> {
        self.started = false;
        check(unsafe { swmm_end() }, "swmm_end")?;
        let values = errors()?;
        let flags = self.modules();
        check(unsafe { swmm_report() }, "swmm_report")?;
        self.open = false;
        check(unsafe { swmm_close() }, "swmm_close")?;
        Ok((values, flags))
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        ffi::smo::{Reader, Variable},
        protocol::Balance,
    };
    use std::{
        env,
        ffi::{c_char, c_int},
        fs,
        time::Duration,
    };

    // Test-only declaration. The production module intentionally does not
    // declare or call `swmm_run`, which closes the project before the caller
    // can read the measured continuity errors.
    unsafe extern "C" {
        fn swmm_run(f1: *const c_char, f2: *const c_char, f3: *const c_char) -> c_int;
    }

    #[test]
    fn post_close_trap_and_corrupt_output() {
        // Separate test process so SWMM globals and cwd are private even under
        // Rust's parallel test harness.
        let exe = env::current_exe().unwrap();
        let parent = exe.parent().unwrap();
        let cwd = env::current_dir().unwrap();
        if !cwd
            .file_name()
            .is_some_and(|s| s.to_string_lossy().starts_with("swmm-ffi-"))
        {
            let dir = parent.join(format!("swmm-ffi-{}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            fs::write(
                dir.join("model.inp"),
                include_bytes!("../../../../fixtures/0a3/peak.inp"),
            )
            .unwrap();
            // A normal process spawn on Windows can inherit unrelated CRT
            // file handles held by concurrent EPANET tests. No inheritance.
            let run = hydro_host::job::run_worker(
                &exe,
                &dir,
                &[
                    "--exact",
                    "ffi::swmm::tests::post_close_trap_and_corrupt_output",
                ],
                Duration::from_secs(20),
            )
            .unwrap();
            assert_eq!(run.status, hydro_domain::facts::ExecutionStatus::Success);
            eprintln!("{}", fs::read_to_string(dir.join("trap.txt")).unwrap());
            fs::remove_dir_all(dir).unwrap();
            return;
        }
        assert_eq!(
            cwd.parent().unwrap().canonicalize().unwrap(),
            parent.canonicalize().unwrap()
        );
        let facts = crate::swmm::solve(1, "test-model-hash", false)
            .unwrap()
            .facts;
        let Balance::Measured(before) = facts.continuity.flow_err else {
            panic!("missing flow balance")
        };
        assert!(before.abs() > 0.1);
        assert!((before - facts.continuity.report_flow.unwrap()).abs() <= 0.00051);
        let (mut r, mut f, mut q) = (1., 2., 3.);
        let code = unsafe { super::swmm_getMassBalErr(&mut r, &mut f, &mut q) };
        fs::write(
            "trap.txt",
            format!(
                "SWMM pre-close {before}%, report {:?}%, after close rc={code} [{r},{f},{q}]",
                facts.continuity.report_flow
            ),
        )
        .unwrap();
        assert_eq!((code, r, f, q), (0, 0., 0., 0.));
        let out = Reader::open().unwrap();
        let n = out.periods;
        assert!(out.series(0, Variable::Flow, n..n).unwrap().is_empty());
        assert_eq!(out.series(1, Variable::Flow, n - 1..n).unwrap().len(), 1);
        assert!(out.series(0, Variable::Flow, n..0).is_err());
        assert!(out.series(0, Variable::Flow, 0..n + 1).is_err());
        assert!(out.series(out.links.len(), Variable::Flow, 0..1).is_err());
        // Compare every hydraulic column against the independent scalar SMO API.
        use Variable::*;
        let mut scratch = Vec::new();
        for period in 0..n {
            for links in [false, true] {
                let cols: &[(usize, Variable)] = if links {
                    &[(0, Flow), (1, LinkDepth), (2, Velocity), (4, Capacity)]
                } else {
                    &[(0, Depth), (5, Flooding)]
                };
                let mut visited = 0;
                out.visit_frame(period, links, &mut scratch, |j, row| {
                    assert_eq!(j, visited);
                    visited += 1;
                    for &(col, var) in cols {
                        let scalar = out.series(j, var, period..period + 1)?;
                        assert_eq!(row[col].to_bits(), scalar[0].to_bits());
                    }
                    Ok(())
                })
                .unwrap();
                assert_eq!(
                    visited,
                    if links {
                        out.links.len()
                    } else {
                        out.nodes.len()
                    }
                );
            }
        }
        assert!(
            out.visit_frame(n, false, &mut scratch, |_, _| Ok(()))
                .is_err()
        );
        drop(out);
        let data = fs::read("model.out").unwrap();
        for len in [0, 16, data.len() / 2, data.len() - 1] {
            fs::write("model.out", &data[..len]).unwrap();
            assert!(Reader::open().is_err());
        }
        for off in [0, 12, 28, data.len() - 16, data.len() - 12] {
            let mut bad = data.clone();
            bad[off..off + 4].copy_from_slice(&i32::MAX.to_le_bytes());
            fs::write("model.out", bad).unwrap();
            assert!(Reader::open().is_err());
        }
        fs::remove_file("model.out").unwrap();
        assert!(Reader::open().is_err());
    }

    #[test]
    fn swmm_run_then_mass_balance_reads_zero_but_our_solver_measures() {
        // Separate test process so SWMM globals and cwd are private even under
        // Rust's parallel test harness.
        let exe = env::current_exe().unwrap();
        let parent = exe.parent().unwrap();
        let cwd = env::current_dir().unwrap();
        if !cwd
            .file_name()
            .is_some_and(|s| s.to_string_lossy().starts_with("swmm-bare-"))
        {
            let dir = parent.join(format!("swmm-bare-{}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            fs::write(
                dir.join("model.inp"),
                include_bytes!("../../../../fixtures/0a3/peak.inp"),
            )
            .unwrap();
            let run = hydro_host::job::run_worker(
                &exe,
                &dir,
                &[
                    "--exact",
                    "ffi::swmm::tests::swmm_run_then_mass_balance_reads_zero_but_our_solver_measures",
                ],
                Duration::from_secs(20),
            )
            .unwrap();
            assert_eq!(run.status, hydro_domain::facts::ExecutionStatus::Success);
            eprintln!("{}", fs::read_to_string(dir.join("trap.txt")).unwrap());
            fs::remove_dir_all(dir).unwrap();
            return;
        }
        assert_eq!(
            cwd.parent().unwrap().canonicalize().unwrap(),
            parent.canonicalize().unwrap()
        );
        // Reproduce the trap: swmm_run() opens, runs, ends, reports and closes
        // the project, so the continuity accessor afterwards silently returns
        // zero even though the report contains non-zero measured errors.
        let rc = unsafe {
            swmm_run(
                c"model.inp".as_ptr(),
                c"run.rpt".as_ptr(),
                c"run.out".as_ptr(),
            )
        };
        assert_eq!(rc, 0);
        let (mut r, mut f, mut q) = (1., 2., 3.);
        let code = unsafe { super::swmm_getMassBalErr(&mut r, &mut f, &mut q) };
        assert_eq!((code, r, f, q), (0, 0., 0., 0.));
        // Our solver reads the continuity errors before swmm_close() and keeps
        // the measured value, which agrees with the report.
        let facts = crate::swmm::solve(1, "test-model-hash", false)
            .unwrap()
            .facts;
        let Balance::Measured(before) = facts.continuity.flow_err else {
            panic!("missing flow balance")
        };
        assert!(before.abs() > 0.1);
        assert!((before - facts.continuity.report_flow.unwrap()).abs() <= 0.00051);
        let report = fs::read_to_string("run.rpt").unwrap();
        assert!(report.contains("Flow Routing Continuity"));
        fs::write(
            "trap.txt",
            format!(
                "swmm_run rc={rc}, post-run swmm_getMassBalErr rc={code} [{r},{f},{q}]; our solve pre-close flow_err={before}%, report {:?}%",
                facts.continuity.report_flow
            ),
        )
        .unwrap();
    }
}
