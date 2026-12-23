//! Phase 0C4 startup checks for `hydro-server --stdio-read`.
#![cfg(windows)]

use hydro_domain::rules::ScenarioType;
use hydro_host::application::WorkspaceService;
use hydro_host::job::ProcessHandle;
use hydro_host::server::WorkspaceLock;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(30);
const PROXY_EXE: &str = "hydro-mcp-stdio.exe";

fn worker_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_hydro-worker"))
}

fn server_exe() -> PathBuf {
    worker_exe().with_file_name("hydro-server.exe")
}

fn fixture() -> PathBuf {
    fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .unwrap()
        .join("fixtures/0a2/Net1.inp")
}

struct TempWorkspace(PathBuf);

impl TempWorkspace {
    fn new(case: &str) -> Self {
        let path = worker_exe()
            .parent()
            .unwrap()
            .join(format!("e2e-0c4-{case}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        assert!(
            path.to_string_lossy().is_ascii(),
            "test workspace must be ASCII"
        );
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn seed(root: &TempWorkspace) -> String {
    let service = WorkspaceService::open(root.path(), worker_exe()).unwrap();
    let (project, _) = service
        .create_project_from_inp("0c4-startup", &fixture(), ScenarioType::Normal, "")
        .unwrap();
    drop(service);
    project.project_id
}

fn start_session(workspace: &Path, project: &str) -> Child {
    Command::new(server_exe())
        .arg("--workspace")
        .arg(workspace)
        .arg("--stdio-read")
        .arg(project)
        .env_remove("HYDRO_WORKSPACE_DIR")
        .env_remove("HYDRO_WORKER_PATH")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn hydro-server.exe")
}

struct Captured {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn wait_with_timeout(mut child: Child, timeout: Duration) -> Captured {
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait().expect("wait for hydro-server.exe") {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let pid = child.id().to_string();
                let _ = Command::new("taskkill")
                    .args(["/PID", pid.as_str(), "/T", "/F"])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
                let _ = child.kill();
                let _ = child.wait();
                panic!("hydro-server timed out after {timeout:?}; process tree terminated");
            }
            None => thread::sleep(Duration::from_millis(10)),
        }
    };
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_end(&mut stdout)
        .expect("read stdout");
    child
        .stderr
        .take()
        .unwrap()
        .read_to_end(&mut stderr)
        .expect("read stderr");
    Captured {
        status,
        stdout,
        stderr,
    }
}

fn assert_files_removed(workspace: &Path) {
    assert!(!workspace.join("server.json").exists());
    assert!(!workspace.join("server.token").exists());
}

fn spawn_stdout_lines(
    stdout: std::process::ChildStdout,
) -> (mpsc::Receiver<Option<String>>, thread::JoinHandle<()>) {
    let (sender, receiver) = mpsc::channel();
    let reader = thread::spawn(move || {
        for line in std::io::BufReader::new(stdout).lines() {
            match line {
                Ok(line) => {
                    if sender.send(Some(line)).is_err() {
                        return;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = sender.send(None);
    });
    (receiver, reader)
}

fn next_stdout_line(lines: &mpsc::Receiver<Option<String>>, timeout: Duration) -> String {
    match lines.recv_timeout(timeout) {
        Ok(Some(line)) => line,
        Ok(None) => panic!("stdout closed before MCP handshake completed"),
        Err(error) => panic!("timed out waiting for MCP handshake: {error}"),
    }
}

/// Timeout/panic fallback for this test only: reaps the exact server child it
/// spawned and the proxy processes that child created. Never touches any other
/// process, and never uses a tree-kill command.
struct GuardedSession {
    server: Child,
    proxy: Option<ProcessHandle>,
    server_reaped: bool,
    proxy_exited: bool,
}

impl Drop for GuardedSession {
    fn drop(&mut self) {
        if !self.server_reaped {
            let already_exited = matches!(self.server.try_wait(), Ok(Some(_)));
            if !already_exited {
                let _ = self.server.kill();
            }
            let _ = self.server.wait();
            self.server_reaped = true;
        }
        if let Some(proxy) = self.proxy.as_ref()
            && !self.proxy_exited
        {
            let _ = proxy.terminate();
            let _ = proxy.wait_timeout(Duration::from_secs(5));
        }
    }
}

fn mcp_roundtrip(workspace: &Path, project: &str) {
    let mut child = start_session(workspace, project);
    let mut input = child.stdin.take().unwrap();
    for message in [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-06-18","capabilities":{},
            "clientInfo":{"name":"hydro-test","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
    ] {
        write!(input, "{message}\r\n").unwrap();
    }
    drop(input);
    let out = wait_with_timeout(child, TIMEOUT);
    assert!(out.status.success(), "hydro-server exited {:?}", out.status);
    assert!(
        out.stderr.is_empty(),
        "unexpected stderr ({} bytes)",
        out.stderr.len()
    );
    let text = std::str::from_utf8(&out.stdout).expect("stdout must be UTF-8 JSON");
    let lines: Vec<Value> = text
        .lines()
        .map(|line| {
            serde_json::from_str(line)
                .unwrap_or_else(|_| panic!("non-JSON stdout line ({} bytes)", line.len()))
        })
        .collect();
    assert_eq!(
        lines.len(),
        2,
        "expected initialize and tools/list responses"
    );
    assert_eq!(lines[0]["id"], 1);
    assert_eq!(lines[0]["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(lines[1]["id"], 2);
    let tools = lines[1]["result"]["tools"].as_array().expect("tools array");
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "query_bottlenecks");
    assert_files_removed(workspace);
}

#[test]
fn stdio_read_roundtrip_cleans_up_and_restarts() {
    let root = TempWorkspace::new("normal");
    let project = seed(&root);
    mcp_roundtrip(root.path(), &project);
    mcp_roundtrip(root.path(), &project);
}

#[test]
fn stdio_read_fails_with_code_3_when_workspace_locked() {
    let root = TempWorkspace::new("locked");
    let project = seed(&root);
    let lock = WorkspaceLock::acquire(root.path()).unwrap();
    let mut child = start_session(root.path(), &project);
    drop(child.stdin.take());
    let out = wait_with_timeout(child, TIMEOUT);
    assert_eq!(out.status.code(), Some(3), "locked workspace must exit 3");
    assert_files_removed(root.path());
    drop(lock);
}

#[test]
fn stdio_read_rejects_unknown_project() {
    let root = TempWorkspace::new("missing");
    seed(&root);
    let mut child = start_session(root.path(), "proj-does-not-exist");
    drop(child.stdin.take());
    let out = wait_with_timeout(child, TIMEOUT);
    assert_eq!(
        out.status.code(),
        Some(1),
        "unknown project must be rejected"
    );
    assert!(
        !out.stderr.is_empty(),
        "rejection should be reported on stderr"
    );
    assert_files_removed(root.path());
}

#[test]
fn killing_only_stdio_server_terminates_owned_proxy_and_reopens_workspace() {
    let root = TempWorkspace::new("kill-server");
    let project = seed(&root);
    let mut child = start_session(root.path(), &project);
    let server_pid = child.id();
    let mut input = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let (lines, stdout_thread) = spawn_stdout_lines(stdout);
    let stderr_thread = thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stderr.read_to_end(&mut bytes);
        bytes
    });
    let mut session = GuardedSession {
        server: child,
        proxy: None,
        server_reaped: false,
        proxy_exited: false,
    };
    for message in [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-06-18","capabilities":{},
            "clientInfo":{"name":"hydro-test","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
    ] {
        write!(input, "{message}\r\n").unwrap();
    }
    input.flush().unwrap();
    let initialized: Value = serde_json::from_str(&next_stdout_line(&lines, TIMEOUT))
        .expect("initialize response must be JSON");
    assert_eq!(initialized["id"], 1);
    assert_eq!(initialized["result"]["protocolVersion"], "2025-06-18");
    let listed: Value = serde_json::from_str(&next_stdout_line(&lines, TIMEOUT))
        .expect("tools/list response must be JSON");
    assert_eq!(listed["id"], 2);
    assert_eq!(listed["result"]["tools"][0]["name"], "query_bottlenecks");
    // Client stdin intentionally stays open. The proxy can exit only because
    // the launcher's kill-on-close job is released when the launcher dies.
    let children = hydro_host::job::child_processes(server_pid).expect("list server children");
    let proxy_pids: Vec<u32> = children
        .iter()
        .filter(|(_, name)| name.eq_ignore_ascii_case(PROXY_EXE))
        .map(|(pid, _)| *pid)
        .collect();
    assert_eq!(
        proxy_pids.len(),
        1,
        "expected exactly one stdio proxy child: {children:?}"
    );
    let proxy = ProcessHandle::open(proxy_pids[0])
        .expect("open stdio proxy process")
        .expect("stdio proxy must exist after handshake");
    assert!(
        proxy.is_running().expect("query stdio proxy"),
        "stdio proxy must be running after handshake"
    );
    session.proxy = Some(proxy);
    // Terminate only this test's hydro-server.exe process, not its tree.
    session
        .server
        .kill()
        .expect("kill only this hydro-server.exe");
    let status = session.server.wait().expect("reap hydro-server.exe");
    session.server_reaped = true;
    assert!(
        !status.success(),
        "terminated server must not report success"
    );
    let proxy_exited = session
        .proxy
        .as_ref()
        .unwrap()
        .wait_timeout(TIMEOUT)
        .expect("wait for stdio proxy");
    assert!(
        proxy_exited,
        "stdio proxy must exit after the server is killed"
    );
    session.proxy_exited = true;
    assert!(
        matches!(lines.recv_timeout(TIMEOUT), Ok(None)),
        "proxy stdio pipes must close after the proxy exits"
    );
    stdout_thread.join().expect("join stdout reader");
    let stderr_bytes = stderr_thread.join().expect("join stderr reader");
    assert!(
        stderr_bytes.is_empty(),
        "unexpected stderr ({} bytes)",
        stderr_bytes.len()
    );
    drop(input);
    let reopened = WorkspaceService::open(root.path(), worker_exe())
        .expect("workspace must reopen after server and proxy exit");
    drop(reopened);
    mcp_roundtrip(root.path(), &project);
}
