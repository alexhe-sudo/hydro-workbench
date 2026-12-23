use super::{Handle, check};
use crate::Result;
use std::{
    ffi::{CStr, c_char, c_int, c_void},
    ptr::null_mut,
};

unsafe extern "C" {
    fn ENR_init(h: *mut Handle) -> c_int;
    fn ENR_open(h: Handle, path: *const c_char) -> c_int;
    fn ENR_getVersion(h: Handle, v: *mut c_int) -> c_int;
    fn ENR_getNetSize(h: Handle, ptr: *mut *mut c_int, n: *mut c_int) -> c_int;
    fn ENR_getElementName(
        h: Handle,
        kind: c_int,
        i: c_int,
        ptr: *mut *mut c_char,
        n: *mut c_int,
    ) -> c_int;
    fn ENR_getTimes(h: Handle, key: c_int, t: *mut c_int) -> c_int;
    fn ENR_getNodeSeries(
        h: Handle,
        i: c_int,
        key: c_int,
        start: c_int,
        end: c_int,
        ptr: *mut *mut f32,
        n: *mut c_int,
    ) -> c_int;
    fn ENR_getLinkSeries(
        h: Handle,
        i: c_int,
        key: c_int,
        start: c_int,
        end: c_int,
        ptr: *mut *mut f32,
        n: *mut c_int,
    ) -> c_int;
    fn ENR_getNodeAttribute(
        h: Handle,
        t: c_int,
        key: c_int,
        ptr: *mut *mut f32,
        n: *mut c_int,
    ) -> c_int;
    fn ENR_getLinkAttribute(
        h: Handle,
        t: c_int,
        key: c_int,
        ptr: *mut *mut f32,
        n: *mut c_int,
    ) -> c_int;
    fn ENR_getNodeValue(h: Handle, t: c_int, i: c_int, key: c_int) -> f32;
    fn ENR_getLinkValue(h: Handle, t: c_int, i: c_int, key: c_int) -> f32;
    fn ENR_close(h: *mut Handle) -> c_int;
    fn ENR_free(ptr: *mut *mut c_void);
}

// Private owner for every array allocated by ENR, including names and counts.
struct Array<T>(*mut T);
impl<T> Drop for Array<T> {
    fn drop(&mut self) {
        if !self.0.is_null() {
            let mut p = self.0.cast::<c_void>();
            // SAFETY: pointer came from ENR, is never adopted as a Rust allocation,
            // and is released exactly once via the allocating library's void** ABI.
            unsafe { ENR_free(&mut p) }
        }
    }
}

/// SAFETY: on success fill must return an ENR allocation of n initialized T's.
/// On failure the pointer must remain null or be owned by ENR_free.
unsafe fn copy_array<T: Copy>(
    expected: i32,
    fill: impl FnOnce(*mut *mut T, *mut i32) -> i32,
) -> Result<Vec<T>> {
    let mut a = Array(null_mut());
    let mut n = 0;
    check("ENR array", fill(&mut a.0, &mut n))?;
    if a.0.is_null() || n != expected || n <= 0 {
        return Err("invalid ENR array length".into());
    }
    // SAFETY: contract above, positive length from a checked C int (fits x64
    // isize for char/int/float); owner outlives the slice and the copy.
    Ok(unsafe { std::slice::from_raw_parts(a.0, n as usize) }.to_vec())
}

#[derive(Clone, Copy)]
pub enum Attribute {
    Node(i32),
    Link(i32),
}
impl Attribute {
    fn key(self) -> Result<i32> {
        match self {
            Self::Node(k @ 1..=4) | Self::Link(k @ 1..=8) => Ok(k),
            _ => Err("invalid ENR attribute".into()),
        }
    }
}

pub struct Reader {
    h: Handle,
    nodes: i32,
    links: i32,
    periods: i32,
    pub warning: bool,
}
impl Drop for Reader {
    fn drop(&mut self) {
        // SAFETY: 02-v22-accessors retains ownership on ENR_open error.
        // The unique handle returned by ENR_init is closed on all paths.
        unsafe {
            ENR_close(&mut self.h);
        }
    }
}

impl Reader {
    pub fn open(path: &CStr) -> Result<Self> {
        let mut h = null_mut();
        // SAFETY: caller owns the initialized handle. Wrap before opening the
        // worker-generated file. ENR_open copies the NUL-terminated path.
        unsafe {
            check("ENR_init", ENR_init(&mut h))?;
            if h.is_null() {
                return Err("null output handle".into());
            }
            let mut r = Self {
                h,
                nodes: 0,
                links: 0,
                periods: 0,
                warning: false,
            };
            match ENR_open(h, path.as_ptr()) {
                10 => r.warning = true,
                code => check("ENR_open", code)?,
            }
            let counts = copy_array(5, |p, n| ENR_getNetSize(h, p, n))?;
            r.nodes = counts[0];
            r.links = counts[2];
            r.periods = r.time(4)?;
            if r.nodes <= 0 || r.links <= 0 || r.periods <= 0 {
                return Err("empty output".into());
            }
            Ok(r)
        }
    }
    pub fn periods(&self) -> i32 {
        self.periods
    }
    pub fn version(&self) -> Result<i32> {
        let mut v = 0;
        // SAFETY: live open handle, one writable int.
        check("ENR_getVersion", unsafe { ENR_getVersion(self.h, &mut v) })?;
        Ok(v)
    }
    pub fn time(&self, key: i32) -> Result<i32> {
        let mut v = 0;
        // SAFETY: ENR validates the time selector and writes one int.
        check("ENR_getTimes", unsafe { ENR_getTimes(self.h, key, &mut v) })?;
        Ok(v)
    }
    fn count(&self, a: Attribute) -> i32 {
        match a {
            Attribute::Node(_) => self.nodes,
            Attribute::Link(_) => self.links,
        }
    }
    pub fn names(&self, a: Attribute) -> Result<Vec<String>> {
        let kind = match a {
            Attribute::Node(_) => 1,
            Attribute::Link(_) => 2,
        };
        (1..=self.count(a))
            .map(|i| {
                // SAFETY: indices here are 1-based. ENR returns a MAXID+1 char
                // allocation. Only look for NUL inside the copied 32 bytes.
                let raw =
                    unsafe { copy_array(32, |p, n| ENR_getElementName(self.h, kind, i, p, n)) }?;
                let end = raw.iter().position(|b| *b == 0).ok_or("unterminated ID")?;
                Ok(String::from_utf8(
                    raw[..end].iter().map(|b| *b as u8).collect(),
                )?)
            })
            .collect()
    }
    pub fn frame(&self, a: Attribute, t: i32) -> Result<Vec<f32>> {
        let key = a.key()?;
        if !(0..self.periods).contains(&t) {
            return Err("invalid frame".into());
        }
        // SAFETY: validated frame and attribute. Successful calls return exactly
        // nodeCount/linkCount floats owned by the matching ENR allocator.
        unsafe {
            copy_array(self.count(a), |p, n| match a {
                Attribute::Node(_) => ENR_getNodeAttribute(self.h, t, key, p, n),
                Attribute::Link(_) => ENR_getLinkAttribute(self.h, t, key, p, n),
            })
        }
    }
    pub fn series(&self, a: Attribute, i: i32, range: std::ops::Range<i32>) -> Result<Vec<f32>> {
        let key = a.key()?;
        let start = range.start;
        let end = range.end;
        if !(1..=self.count(a)).contains(&i) || start < 0 || end < start || end > self.periods {
            return Err("invalid element or range".into());
        }
        if start == end {
            return Ok(vec![]);
        }
        // v2.2 rejects end == nPeriods even though its loop excludes end.
        let stop = end.min(self.periods - 1);
        let mut result = Vec::new();
        if start < stop {
            // SAFETY: positive length, start < stop < nPeriods, checked
            // 1-based element and attribute. Both calls allocate stop-start floats.
            result = unsafe {
                copy_array(stop - start, |p, n| match a {
                    Attribute::Node(_) => ENR_getNodeSeries(self.h, i, key, start, stop, p, n),
                    Attribute::Link(_) => ENR_getLinkSeries(self.h, i, key, start, stop, p, n),
                })?
            };
        }
        if stop < end {
            // SAFETY: stop is nPeriods-1 and start <= stop. The upstream
            // single-point helpers have no checks; i and key were checked above.
            result.push(unsafe {
                match a {
                    Attribute::Node(_) => ENR_getNodeValue(self.h, stop, i, key),
                    Attribute::Link(_) => ENR_getLinkValue(self.h, stop, i, key),
                }
            });
        }
        // v2.2 scalar helpers have no status output. Patch 04 returns NaN on I/O failure.
        if result.iter().any(|x| !x.is_finite()) {
            return Err("invalid ENR series or short read".into());
        }
        Ok(result)
    }
}
