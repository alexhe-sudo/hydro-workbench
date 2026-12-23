//! ABI is pinned to v2.2 with the static (DLLEXPORT empty) x64 build.
//! See patches/02 for the read-only accessors and ENR_open ownership.
use crate::{Result, protocol::PdaConfig};
use hydro_domain::units::{EpanetFlowUnit, PressureUnit};
use std::ffi::{CStr, c_char, c_int, c_long, c_void};
use std::ptr::null_mut;
mod reader;
pub use reader::{Attribute, Reader};

type Handle = *mut c_void;
const _: () = assert!(size_of::<c_long>() == 4);

unsafe extern "C" {
    fn EN_createproject(p: *mut Handle) -> c_int;
    fn EN_open(p: Handle, input: *const c_char, report: *const c_char, out: *const c_char)
    -> c_int;
    fn EN_getversion(version: *mut c_int) -> c_int;
    fn EN_gettimeparam(p: Handle, code: c_int, value: *mut c_long) -> c_int;
    fn EN_getcount(p: Handle, code: c_int, count: *mut c_int) -> c_int;
    fn EN_getflowunits(p: Handle, unit: *mut c_int) -> c_int;
    fn EN_getdemandmodel(
        p: Handle,
        model: *mut c_int,
        min: *mut f64,
        req: *mut f64,
        exp: *mut f64,
    ) -> c_int;
    fn EN_setdemandmodel(p: Handle, model: c_int, min: f64, req: f64, exp: f64) -> c_int;
    fn EN_openH(p: Handle) -> c_int;
    fn EN_initH(p: Handle, save: c_int) -> c_int;
    fn EN_runH(p: Handle, t: *mut c_long) -> c_int;
    fn EN_nextH(p: Handle, dt: *mut c_long) -> c_int;
    fn EN_getnodevalue(p: Handle, index: c_int, key: c_int, value: *mut f64) -> c_int;
    fn EN_getlinkvalue(p: Handle, index: c_int, key: c_int, value: *mut f64) -> c_int;
    fn HW_pressure_unit(p: Handle) -> c_int;
    fn HW_junction_flows(p: Handle, index: c_int, required: *mut f64, emitter: *mut f64) -> c_int;
    fn EN_closeH(p: Handle) -> c_int;
    fn EN_saveH(p: Handle) -> c_int;
    fn EN_report(p: Handle) -> c_int;
    fn EN_close(p: Handle) -> c_int;
    fn EN_deleteproject(p: Handle) -> c_int;
}

fn check(call: &str, code: i32) -> Result<()> {
    if code != 0 {
        return Err(format!("{call} failed ({code})").into());
    }
    Ok(())
}

pub fn version() -> Result<i32> {
    let mut v = 0;
    // SAFETY: EN_getversion requires a writable int and no project.
    check("EN_getversion", unsafe { EN_getversion(&mut v) })?;
    Ok(v)
}

pub struct Project {
    p: Handle,
    hydraulic: bool,
    closed: bool,
    pub warnings: Vec<String>,
}

pub struct Size {
    pub nodes: i32,
    pub junctions: i32,
    pub links: i32,
}

impl Project {
    pub fn open(input: &CStr, report: &CStr, out: &CStr) -> Result<Self> {
        for s in [input, report, out] {
            if s.to_bytes().len() >= 259 || !s.to_bytes().is_ascii() {
                return Err("invalid native path".into());
            }
        }
        let mut p = null_mut();
        // SAFETY: p receives sole ownership. Install Drop before the fallible open,
        // including EN_close for partial opens (Openflag can still be false).
        check("EN_createproject", unsafe { EN_createproject(&mut p) })?;
        if p.is_null() {
            return Err("null project".into());
        }
        let project = Self {
            p,
            hydraulic: false,
            closed: false,
            warnings: vec![],
        };
        // SAFETY: live project and three bounded, terminated strings. EN_open
        // copies their contents and does not retain the borrowed pointers.
        unsafe {
            check(
                "EN_open",
                EN_open(p, input.as_ptr(), report.as_ptr(), out.as_ptr()),
            )?;
            let mut stat: c_long = 0;
            check("EN_gettimeparam", EN_gettimeparam(p, 8, &mut stat))?;
            if stat != 0 {
                return Err("STATISTIC must be NONE for report frames".into());
            }
        }
        Ok(project)
    }

    pub fn size(&self) -> Result<Size> {
        let (mut nodes, mut tanks, mut links) = (0, 0, 0);
        // SAFETY: opened handle, distinct writable ints, EN_NODECOUNT through EN_LINKCOUNT.
        unsafe {
            check("EN_getcount", EN_getcount(self.p, 0, &mut nodes))?;
            check("EN_getcount", EN_getcount(self.p, 1, &mut tanks))?;
            check("EN_getcount", EN_getcount(self.p, 2, &mut links))?;
        }
        if tanks < 0 || nodes <= tanks || links <= 0 {
            return Err("empty network".into());
        }
        Ok(Size {
            nodes,
            junctions: nodes - tanks,
            links,
        })
    }

    pub fn units(&self) -> Result<(PressureUnit, EpanetFlowUnit)> {
        use EpanetFlowUnit::*;
        let mut flow = 0;
        // SAFETY: parser and units initialized by EN_open. The accessor returns
        // types.h PressureUnitsType (not the Output API's different enum).
        let pressure = unsafe {
            check("EN_getflowunits", EN_getflowunits(self.p, &mut flow))?;
            HW_pressure_unit(self.p)
        };
        let pressure = *[PressureUnit::Psi, PressureUnit::Kpa, PressureUnit::Meters]
            .get(pressure as usize)
            .ok_or("unknown pressure unit")?;
        let flow = *[CFS, GPM, MGD, IMGD, AFD, LPS, LPM, MLD, CMH, CMD]
            .get(flow as usize)
            .ok_or("unknown flow unit")?;
        Ok((pressure, flow))
    }

    pub fn start(&mut self, pda: Option<PdaConfig>) -> Result<()> {
        if self.hydraulic {
            return Err("already started".into());
        }
        if let Some(c) = pda {
            if c.pressure_unit != self.units()?.0
                || ![c.minimum_pressure, c.required_pressure, c.pressure_exponent]
                    .iter()
                    .all(|v| v.is_finite())
                || c.minimum_pressure < 0.
                || c.required_pressure <= c.minimum_pressure
                || c.pressure_exponent <= 0.
            {
                return Err("invalid PDA parameters or pressure unit mismatch".into());
            }
            // SAFETY: open, not yet solving, model EN_PDA, in native units.
            check("EN_setdemandmodel", unsafe {
                EN_setdemandmodel(
                    self.p,
                    1,
                    c.minimum_pressure,
                    c.required_pressure,
                    c.pressure_exponent,
                )
            })?;
        }
        let (mut model, mut min, mut req, mut exp) = (0, 0., 0., 0.);
        // SAFETY: live project and non-overlapping out parameters of correct widths.
        unsafe {
            check(
                "EN_getdemandmodel",
                EN_getdemandmodel(self.p, &mut model, &mut min, &mut req, &mut exp),
            )?;
            if model != i32::from(pda.is_some()) {
                return Err("PDA requires explicit PdaConfig".into());
            }
            if let Some(c) = pda {
                for (found, requested) in [
                    (min, c.minimum_pressure),
                    (req, c.required_pressure),
                    (exp, c.pressure_exponent),
                ] {
                    if !found.is_finite()
                        || (found - requested).abs() > 1e-12 * (1.0 + requested.abs())
                    {
                        return Err("PDA readback differs from request".into());
                    }
                }
            }
            check("EN_openH", EN_openH(self.p))?;
            self.hydraulic = true;
            check("EN_initH", EN_initH(self.p, 1))?; // EN_SAVE
        }
        Ok(())
    }

    fn record(&mut self, call: &str, code: i32, t: c_long) -> Result<()> {
        if (1..100).contains(&code) {
            self.warnings.push(format!("{call} warning {code} at {t}s"));
            Ok(())
        } else {
            check(call, code)
        }
    }

    pub fn run(&mut self) -> Result<c_long> {
        let mut t: c_long = 0;
        // SAFETY: EN_runH checks OpenHflag. Windows long is a 32-bit output.
        let code = unsafe { EN_runH(self.p, &mut t) };
        self.record("EN_runH", code, t)?;
        Ok(t)
    }

    pub fn next(&mut self) -> Result<c_long> {
        let mut dt: c_long = 0;
        // SAFETY: EN_nextH checks OpenHflag and writes exactly one C long.
        check("EN_nextH", unsafe { EN_nextH(self.p, &mut dt) })?;
        Ok(dt)
    }

    pub fn junction(&self, i: i32) -> Result<[f64; 5]> {
        let [
            mut pressure,
            mut total,
            mut deficit,
            mut required,
            mut emitter,
        ] = [0.; 5];
        // SAFETY: HW_junction_flows first validates hydraulic state and 1-based
        // junction index. All five double outputs are local, live and disjoint.
        unsafe {
            check(
                "HW_junction_flows",
                HW_junction_flows(self.p, i, &mut required, &mut emitter),
            )?;
            check("EN_PRESSURE", EN_getnodevalue(self.p, i, 11, &mut pressure))?;
            check("EN_DEMAND", EN_getnodevalue(self.p, i, 9, &mut total))?;
            check(
                "EN_DEMANDDEFICIT",
                EN_getnodevalue(self.p, i, 27, &mut deficit),
            )?;
        }
        Ok([pressure, total, deficit, required, emitter])
    }

    pub fn velocity(&self, i: i32) -> Result<f64> {
        let mut v = 0.;
        // SAFETY: project is live and EN_getlinkvalue bounds-checks i before
        // dereferencing the link. EN_VELOCITY returns a double.
        check("EN_VELOCITY", unsafe {
            EN_getlinkvalue(self.p, i, 9, &mut v)
        })?;
        Ok(v)
    }

    pub fn finish(mut self, t: c_long) -> Result<Vec<String>> {
        // SAFETY: self is consumed, so no queries can follow EN_closeH. On
        // save/report errors Drop still closes files and deletes the project.
        unsafe {
            check("EN_closeH", EN_closeH(self.p))?;
            self.hydraulic = false;
            self.record("EN_saveH", EN_saveH(self.p), t)?;
            self.record("EN_report", EN_report(self.p), t)?;
            check("EN_close", EN_close(self.p))?;
            self.closed = true;
        }
        Ok(std::mem::take(&mut self.warnings))
    }
}
impl Drop for Project {
    fn drop(&mut self) {
        // SAFETY: sole owner, flags track completed cleanup steps. EN_close
        // accepts partial opens; EN_deleteproject releases the handle exactly once.
        unsafe {
            if self.hydraulic {
                EN_closeH(self.p);
            }
            if !self.closed {
                EN_close(self.p);
            }
            EN_deleteproject(self.p);
        }
    }
}
pub mod smo;
pub mod swmm;
