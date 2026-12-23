//! One unnamed, non-inheritable Windows job per worker. Never launch uncontained.
use crate::Execution;
use hydro_domain::facts::ExecutionStatus;
use std::{
    ffi::OsStr,
    io::{self, Error, ErrorKind},
    os::windows::ffi::OsStrExt,
    path::Path,
    ptr::{null, null_mut},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES, HANDLE, WAIT_OBJECT_0,
        WAIT_TIMEOUT,
    },
    System::{JobObjects::*, Threading::*},
};

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: only successful calls returning owned non-null handles construct
        // Handle. No Clone/Copy, inheritance disabled. Last job close kills members.
        unsafe {
            CloseHandle(self.0);
        }
    }
}
fn ok(value: i32) -> io::Result<()> {
    if value == 0 {
        Err(Error::last_os_error())
    } else {
        Ok(())
    }
}
fn wide(s: &OsStr) -> io::Result<Vec<u16>> {
    let mut v: Vec<_> = s.encode_wide().collect();
    if v.contains(&0) {
        return Err(ErrorKind::InvalidInput.into());
    }
    v.push(0);
    Ok(v)
}
fn create_job() -> io::Result<Handle> {
    // SAFETY: null security descriptor/name means default, non-inheritable,
    // unnamed. The job handle is checked before use and owned on this stack.
    let raw = unsafe { CreateJobObjectW(null(), null()) };
    if raw.is_null() {
        return Err(Error::last_os_error());
    }
    let job = Handle(raw);
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: information class matches the initialized repr(C) buffer and
    // byte size. The job never enables silent or explicit breakaway.
    ok(unsafe {
        SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        )
    })?;
    Ok(job)
}

/// Assigns the calling process to its own unnamed, non-inheritable,
/// kill-on-close job. On success the job handle is intentionally handed to
/// process lifetime: closing it early would kill this process. The kernel
/// closes it when this process terminates, taking every child in the job with
/// it. On failure nothing is leaked and the caller must not launch children.
pub fn contain_current_process() -> io::Result<()> {
    let job = create_job()?;
    // SAFETY: GetCurrentProcess returns a pseudo-handle for the calling
    // process. The job is owned exclusively here and has no members until this
    // assignment succeeds. The handle is non-inheritable by CreateJobObjectW.
    ok(unsafe { AssignProcessToJobObject(job.0, GetCurrentProcess()) })?;
    // Explicit handoff to process lifetime. Do not close this handle early:
    // KILL_ON_JOB_CLOSE would terminate every member, including ourselves.
    std::mem::forget(job);
    Ok(())
}

fn active(job: &Handle) -> io::Result<u32> {
    let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
    // SAFETY: info is a writable, properly sized output of this class. The
    // optional byte count is not needed for a fixed-sized structure.
    ok(unsafe {
        QueryInformationJobObject(
            job.0,
            JobObjectBasicAccountingInformation,
            (&raw mut info).cast(),
            size_of_val(&info) as u32,
            null_mut(),
        )
    })?;
    Ok(info.ActiveProcesses)
}

fn exited(process: &Handle, ms: u32) -> io::Result<bool> {
    // SAFETY: process remains live as a kernel handle with SYNCHRONIZE rights
    // through the entire wait, even if the OS process has already exited.
    match unsafe { WaitForSingleObject(process.0, ms) } {
        WAIT_OBJECT_0 => Ok(true),
        WAIT_TIMEOUT => Ok(false),
        _ => Err(Error::last_os_error()),
    }
}

pub fn is_running(pid: u32) -> io::Result<bool> {
    // SAFETY: no pointers, request minimum wait access, no inheritance.
    let p = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if p.is_null() {
        let err = Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
            return Ok(false);
        }
        return Err(err);
    }
    Ok(!exited(&Handle(p), 0)?)
}

/// Owned handle to a process opened by PID. Holding the handle also pins the
/// process identity for wait and, where the caller owns that process, cleanup.
pub struct ProcessHandle(Handle);

impl ProcessHandle {
    /// Opens an existing process for exit observation and termination. `None`
    /// means the PID does not currently name a process.
    pub fn open(pid: u32) -> io::Result<Option<Self>> {
        // SAFETY: no pointers, no inheritance, request only wait and terminate
        // rights for a process the caller already identifies as its own child.
        let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, 0, pid) };
        if process.is_null() {
            let err = Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) {
                return Ok(None);
            }
            return Err(err);
        }
        Ok(Some(Self(Handle(process))))
    }

    pub fn is_running(&self) -> io::Result<bool> {
        Ok(!exited(&self.0, 0)?)
    }

    pub fn wait_timeout(&self, timeout: Duration) -> io::Result<bool> {
        let ms = u32::try_from(timeout.as_millis())
            .ok()
            .filter(|ms| *ms < INFINITE)
            .ok_or(ErrorKind::InvalidInput)?;
        exited(&self.0, ms)
    }

    pub fn terminate(&self) -> io::Result<()> {
        // SAFETY: the handle was opened with PROCESS_TERMINATE and refers to a
        // process owned by the caller.
        ok(unsafe { TerminateProcess(self.0.0, 1) })
    }
}

const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;

#[repr(C)]
struct ProcessEntry32W {
    dw_size: u32,
    cnt_usage: u32,
    th32_process_id: u32,
    th32_default_heap_id: usize,
    th32_module_id: u32,
    cnt_threads: u32,
    th32_parent_process_id: u32,
    pc_pri_class_base: i32,
    dw_flags: u32,
    sz_exe_file: [u16; 260],
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> HANDLE;
    fn Process32FirstW(h_snapshot: HANDLE, lppe: *mut ProcessEntry32W) -> i32;
    fn Process32NextW(h_snapshot: HANDLE, lppe: *mut ProcessEntry32W) -> i32;
}

/// Lists direct children of `parent_pid` as `(pid, executable file name)`.
pub fn child_processes(parent_pid: u32) -> io::Result<Vec<(u32, String)>> {
    // SAFETY: the snapshot handle is checked and owned by `Handle`.
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if raw.is_null() || raw == (-1isize as HANDLE) {
        return Err(Error::last_os_error());
    }
    let snapshot = Handle(raw);
    let mut entry = ProcessEntry32W {
        dw_size: size_of::<ProcessEntry32W>() as u32,
        cnt_usage: 0,
        th32_process_id: 0,
        th32_default_heap_id: 0,
        th32_module_id: 0,
        cnt_threads: 0,
        th32_parent_process_id: 0,
        pc_pri_class_base: 0,
        dw_flags: 0,
        sz_exe_file: [0; 260],
    };
    // SAFETY: entry is a writable PROCESSENTRY32W with dw_size initialized.
    if unsafe { Process32FirstW(snapshot.0, &mut entry) } == 0 {
        let err = Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
            return Ok(Vec::new());
        }
        return Err(err);
    }
    let mut children = Vec::new();
    loop {
        if entry.th32_parent_process_id == parent_pid {
            let len = entry
                .sz_exe_file
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(entry.sz_exe_file.len());
            let name = String::from_utf16_lossy(&entry.sz_exe_file[..len]);
            children.push((entry.th32_process_id, name));
        }
        // SAFETY: same live snapshot and initialized entry buffer.
        if unsafe { Process32NextW(snapshot.0, &mut entry) } == 0 {
            let err = Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                break;
            }
            return Err(err);
        }
    }
    Ok(children)
}

fn drain(job: &Handle, process: &Handle) -> io::Result<()> {
    // SAFETY: this job belongs exclusively to the caller and includes the
    // worker before any user code runs. Terminate even if only descendants remain.
    ok(unsafe { TerminateJobObject(job.0, 1) })?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let remaining_ms = deadline
        .saturating_duration_since(Instant::now())
        .as_millis() as u32;
    if !exited(process, remaining_ms)? {
        return Err(Error::new(ErrorKind::TimedOut, "worker did not exit"));
    }
    // Waiting on just the root is insufficient. Don't report TimedOut until
    // the job's kernel accounting also confirms zero live processes. Both
    // waits share the same ten-second deadline.
    while active(job)? != 0 {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(Error::new(ErrorKind::TimedOut, "process tree did not exit"));
        }
        std::thread::sleep(remaining.min(Duration::from_millis(5)));
    }
    Ok(())
}

/// Direct CreateProcessW invocation. Protocol arguments contain no literal
/// quotes or trailing backslashes. Paths with spaces are quoted independently.
pub fn run_worker(
    worker: &Path,
    dir: &Path,
    args: &[&str],
    timeout: Duration,
) -> io::Result<Execution> {
    run_worker_cancellable(worker, dir, args, timeout, None)
}

/// Runs a contained worker while polling an optional cancellation flag.
pub fn run_worker_cancellable(
    worker: &Path,
    dir: &Path,
    args: &[&str],
    timeout: Duration,
    cancel: Option<&AtomicBool>,
) -> io::Result<Execution> {
    if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        return Ok(Execution {
            status: ExecutionStatus::Cancelled,
            pid: 0,
            exit_code: 0,
        });
    }
    let ms = u32::try_from(timeout.as_millis())
        .ok()
        .filter(|ms| *ms < INFINITE)
        .ok_or(ErrorKind::InvalidInput)?;
    let worker = std::path::absolute(worker)?;
    let dir = std::path::absolute(dir)?;
    let exe = wide(worker.as_os_str())?;
    let cwd = wide(dir.as_os_str())?;
    let mut line = String::from("hydro-worker");
    for arg in args {
        if arg.contains('"') || arg.ends_with('\\') {
            return Err(ErrorKind::InvalidInput.into());
        }
        line.push_str(&format!(" \"{arg}\""));
    }
    let mut command = wide(OsStr::new(&line))?;
    let job = create_job()?;
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    // SAFETY: exe and cwd are absolute NUL-terminated UTF-16 buffers. command
    // is writable for CreateProcessW. Both structs have Win32 layout and live
    // through the call. Inheritance is disabled, and no shell is involved.
    ok(unsafe {
        CreateProcessW(
            exe.as_ptr(),
            command.as_mut_ptr(),
            null(),
            null(),
            0,
            CREATE_SUSPENDED | CREATE_NO_WINDOW,
            null(),
            cwd.as_ptr(),
            &startup,
            &mut pi,
        )
    })?;
    let process = Handle(pi.hProcess);
    let thread = Handle(pi.hThread);
    // SAFETY: successful CreateProcessW supplies the process and primary thread
    // handles. A failed assignment leaves a suspended, uncontained process,
    // so kill and join that process directly before returning the original error.
    if let Err(err) = ok(unsafe { AssignProcessToJobObject(job.0, process.0) }) {
        // SAFETY: process is our own suspended child; no descendants are possible.
        // Best-effort cleanup must not replace the original Win32 error.
        let _ = ok(unsafe { TerminateProcess(process.0, 1) });
        let _ = exited(&process, 10_000);
        return Err(err);
    }
    // SAFETY: resume only after containment. Job Drop backs all error paths.
    if unsafe { ResumeThread(thread.0) } == u32::MAX {
        let err = Error::last_os_error();
        let _ = drain(&job, &process);
        return Err(err);
    }
    drop(thread);
    let started = Instant::now();
    let mut timed_out = false;
    let mut cancelled = false;
    loop {
        if cancel.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            cancelled = true;
            drain(&job, &process)?;
            break;
        }
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            timed_out = true;
            break;
        }
        let slice_ms = u32::try_from(remaining.min(Duration::from_millis(50)).as_millis())
            .unwrap_or(50)
            .min(ms);
        if exited(&process, slice_ms)? {
            break;
        }
    }
    if !cancelled && (timed_out || active(&job)? != 0) {
        drain(&job, &process)?;
    }
    let mut exit_code = 0;
    // SAFETY: signaled owned process and a writable DWORD; no PID reopening.
    ok(unsafe { GetExitCodeProcess(process.0, &mut exit_code) })?;
    let status = if cancelled {
        ExecutionStatus::Cancelled
    } else if timed_out {
        ExecutionStatus::TimedOut
    } else if exit_code == 0 {
        ExecutionStatus::Success
    } else {
        ExecutionStatus::Failed
    };
    Ok(Execution {
        status,
        pid: pi.dwProcessId,
        exit_code,
    })
}
