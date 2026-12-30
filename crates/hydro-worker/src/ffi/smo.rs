//! SWMM 5.2.4 Output API. All public count, period and length arguments
//! are C int (including SMO_getTimes, despite the private long Nperiods).
use super::Handle;
use crate::Result;
use std::{
    ffi::{c_char, c_int, c_void},
    ptr::null_mut,
};

unsafe extern "C" {
    fn SMO_init(h: *mut Handle) -> c_int;
    fn SMO_open(h: Handle, path: *const c_char) -> c_int;
    fn SMO_close(h: *mut Handle) -> c_int;
    fn SMO_free(p: *mut *mut c_void);
    fn SMO_getVersion(h: Handle, v: *mut c_int) -> c_int;
    fn SMO_getTimes(h: Handle, key: c_int, t: *mut c_int) -> c_int;
    fn SMO_getProjectSize(h: Handle, p: *mut *mut c_int, n: *mut c_int) -> c_int;
    fn SMO_getElementName(
        h: Handle,
        t: c_int,
        i: c_int,
        p: *mut *mut c_char,
        n: *mut c_int,
    ) -> c_int;
    fn hw_smo_block(
        h: Handle,
        period: c_int,
        links: c_int,
        first: c_int,
        dest: *mut f32,
        length: c_int,
    ) -> c_int;
    #[cfg(test)]
    fn SMO_getNodeSeries(
        h: Handle,
        i: c_int,
        key: c_int,
        a: c_int,
        b: c_int,
        p: *mut *mut f32,
        n: *mut c_int,
    ) -> c_int;
    #[cfg(test)]
    fn SMO_getLinkSeries(
        h: Handle,
        i: c_int,
        key: c_int,
        a: c_int,
        b: c_int,
        p: *mut *mut f32,
        n: *mut c_int,
    ) -> c_int;
    fn hw_smo_date(h: Handle, i: c_int, t: *mut f64) -> c_int;
}

fn check(code: i32) -> Result<()> {
    if code != 0 {
        return Err(format!("SWMM Output API error {code}").into());
    }
    Ok(())
}

struct Owned<T>(*mut T);
impl<T> Drop for Owned<T> {
    fn drop(&mut self) {
        let mut ptr = self.0.cast();
        unsafe { SMO_free(&mut ptr) }
    }
}
impl<T> Owned<T> {
    // The pointer and reported length must come from the same successful SMO call.
    unsafe fn values(&self, len: i32, expected: i32) -> Result<&[T]> {
        if self.0.is_null() || len != expected || len <= 0 {
            return Err("invalid SMO allocation".into());
        }
        Ok(unsafe { std::slice::from_raw_parts(self.0, len as usize) })
    }
}
struct File(Handle);
impl Drop for File {
    fn drop(&mut self) {
        unsafe {
            SMO_close(&mut self.0);
        }
    }
}
pub struct Reader {
    file: File,
    pollutants: usize,
    pub version: i32,
    pub periods: usize,
    pub step: i32,
    pub nodes: Vec<String>,
    pub links: Vec<String>,
}
fn names(h: Handle, kind: i32, count: i32) -> Result<Vec<String>> {
    (0..count)
        .map(|i| {
            let mut p = Owned(null_mut());
            let mut n = 0;
            check(unsafe { SMO_getElementName(h, kind, i, &mut p.0, &mut n) })?;
            if !(1..=1024).contains(&n) {
                return Err("invalid SMO ID length".into());
            }
            let id = unsafe { p.values(n, n)? };
            let bytes: Vec<_> = id.iter().map(|c| *c as u8).collect();
            Ok(String::from_utf8(bytes)?)
        })
        .collect()
}
#[cfg(test)]
#[derive(Clone, Copy)]
pub enum Variable {
    Depth,
    Flooding,
    Flow,
    LinkDepth,
    Velocity,
    Capacity,
}
impl Reader {
    pub fn open() -> Result<Self> {
        let mut h = null_mut();
        check(unsafe { SMO_init(&mut h) })?;
        if h.is_null() {
            return Err("null SMO handle".into());
        }
        let file = File(h);
        check(unsafe { SMO_open(h, c"model.out".as_ptr()) })?;
        let (mut version, mut periods, mut step, mut n) = (0, 0, 0, 0);
        let mut p = Owned(null_mut());
        unsafe {
            check(SMO_getVersion(h, &mut version))?;
            check(SMO_getTimes(h, 0, &mut step))?;
            check(SMO_getTimes(h, 1, &mut periods))?;
            check(SMO_getProjectSize(h, &mut p.0, &mut n))?;
        }
        let counts = unsafe { p.values(n, 5)? };
        if version != 52004 || periods <= 0 || step <= 0 || counts.iter().any(|c| *c < 0) {
            return Err("invalid SWMM header".into());
        }
        Ok(Self {
            file,
            pollutants: counts[4] as usize,
            version,
            periods: periods as usize,
            step,
            nodes: names(h, 1, counts[1])?,
            links: names(h, 2, counts[2])?,
        })
    }
    pub fn seconds(&self, period: usize, start_date: f64) -> Result<f64> {
        let mut d = 0.;
        check(unsafe { hw_smo_date(self.file.0, period.try_into()?, &mut d) })?;
        let seconds = (d - start_date) * 86400.;
        if !seconds.is_finite() || seconds < 0. || (seconds - seconds.round()).abs() > 0.01 {
            return Err("invalid report date".into());
        }
        Ok(seconds.round())
    }
    // Cap scratch space at 256 KiB, even for files with many pollutants.
    // Only the first 6 node or 5 link fields are hydraulic results.
    pub fn visit_frame(
        &self,
        period: usize,
        links: bool,
        scratch: &mut Vec<f32>,
        mut visit: impl FnMut(usize, &[f32]) -> Result<()>,
    ) -> Result<()> {
        if period >= self.periods {
            return Err("SMO period out of bounds".into());
        }
        let (count, width) = if links {
            (self.links.len(), 5)
        } else {
            (self.nodes.len(), 6)
        };
        let stride = width + self.pollutants;
        let batch = (65536 / stride).max(1);
        for first in (0..count).step_by(batch) {
            let n = (count - first).min(batch);
            let len = (n - 1) * stride + width;
            scratch.resize(len, 0.);
            // SAFETY: the live handle owns the file. The C helper reads exactly
            // len floats into the initialized slice or returns an error.
            check(unsafe {
                hw_smo_block(
                    self.file.0,
                    period.try_into()?,
                    links.into(),
                    first.try_into()?,
                    scratch.as_mut_ptr(),
                    len.try_into()?,
                )
            })?;
            for (j, row) in scratch.chunks(stride).enumerate() {
                visit(first + j, &row[..width])?;
            }
        }
        Ok(())
    }
    #[cfg(test)]
    pub fn series(
        &self,
        index: usize,
        var: Variable,
        range: std::ops::Range<usize>,
    ) -> Result<Vec<f32>> {
        use Variable::*;
        let (node, key) = match var {
            Depth => (true, 0),
            Flooding => (true, 5),
            Flow => (false, 0),
            LinkDepth => (false, 1),
            Velocity => (false, 2),
            Capacity => (false, 4),
        };
        let count = if node {
            self.nodes.len()
        } else {
            self.links.len()
        };
        if index >= count || range.start > range.end || range.end > self.periods {
            return Err("SMO index or period out of bounds".into());
        }
        if range.is_empty() {
            return Ok(vec![]);
        }
        let mut p = Owned(null_mut());
        let mut n = 0;
        let read = if node {
            SMO_getNodeSeries
        } else {
            SMO_getLinkSeries
        };
        check(unsafe {
            read(
                self.file.0,
                index.try_into()?,
                key,
                range.start.try_into()?,
                range.end.try_into()?,
                &mut p.0,
                &mut n,
            )
        })?;
        Ok(unsafe { p.values(n, range.len().try_into()?)? }.to_vec())
    }
}
