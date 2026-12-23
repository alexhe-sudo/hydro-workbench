//! Standalone `hydro-server` binary: CLI parsing, multi-threaded Tokio runtime and
//! graceful shutdown on Ctrl+C or `POST /api/v1/shutdown`.

#[cfg(windows)]
use hydro_host::retention::RetentionConfig;
#[cfg(windows)]
use hydro_host::server::{PROTOCOL_VERSION, ServerConfig, ServerError, start_server};
#[cfg(windows)]
use std::net::SocketAddr;
#[cfg(windows)]
use std::path::PathBuf;

#[cfg(windows)]
enum CliAction {
    Help,
    Run(ServerConfig, Option<String>),
}

#[cfg(windows)]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match parse_args(&args) {
        Ok(CliAction::Help) => print_help(),
        Ok(CliAction::Run(config, project)) => {
            let exit_code = run_server(config, project);
            if exit_code != 0 {
                std::process::exit(exit_code);
            }
        }
        Err(message) => {
            eprintln!("hydro-server: {message}");
            eprintln!("Run `hydro-server --help` for usage.");
            std::process::exit(2);
        }
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("hydro-server is only supported on Windows in this build");
    std::process::exit(1);
}

#[cfg(windows)]
fn print_help() {
    println!(
        "hydro-server {} - standalone single-writer workspace service\n\
         \n\
         USAGE:\n\
         \x20 hydro-server --workspace <DIR> [OPTIONS]\n\
         \n\
         OPTIONS:\n\
         \x20 --workspace <DIR>            Workspace directory (required; or HYDRO_WORKSPACE_DIR)\n\
         \x20 --stdio-read <PROJECT_ID>    Start a local read-only MCP session for an existing project;\n\
         \x20                              exclusive workspace, ephemeral port, stops at stdin EOF\n\
         \x20 --worker <PATH>              Path to hydro-worker.exe (default: HYDRO_WORKER_PATH or sibling hydro-worker.exe)\n\
         \x20 --bind <ADDR>                Listen address (default 127.0.0.1:17650)\n\
         \x20 --allow-lan                  Allow binding a non-loopback address\n\
         \x20 --max-concurrency <N>        Maximum concurrent worker tasks (default 2)\n\
         \x20 --r1-keep-per-scenario <N>   R1 retention window per scenario (default 2)\n\
         \x20 --r1-max-raw-bytes <BYTES>   R1 raw output byte budget (default 536870912)\n\
         \x20 --help                       Show this help\n\
         \n\
         The workspace bearer token is written to <workspace>/server.token and is never printed.",
        hydro_host::VERSION
    );
}

#[cfg(windows)]
fn parse_args(args: &[String]) -> Result<CliAction, String> {
    let mut workspace: Option<PathBuf> = None;
    let mut project = None;
    let mut explicit_bind = false;
    let mut worker: Option<PathBuf> = None;
    let mut bind_addr: SocketAddr = "127.0.0.1:17650"
        .parse()
        .map_err(|error| format!("invalid default bind address: {error}"))?;
    let mut allow_lan = false;
    let mut max_concurrency: usize = 2;
    let mut r1_keep: usize = 2;
    let mut r1_max_raw_bytes: u64 = 536_870_912;
    let mut index = 0;
    while index < args.len() {
        let argument = args[index].as_str();
        let (key, inline) = match argument.split_once('=') {
            Some((key, value)) => (key, Some(value)),
            None => (argument, None),
        };
        let mut take_value = |name: &str| -> Result<String, String> {
            if let Some(value) = inline {
                return Ok(value.to_owned());
            }
            index += 1;
            args.get(index)
                .cloned()
                .ok_or_else(|| format!("missing value for {name}"))
        };
        match key {
            "--workspace" => workspace = Some(PathBuf::from(take_value("--workspace")?)),
            "--stdio-read" => {
                let id = take_value(key)?;
                if project.is_some()
                    || id.is_empty()
                    || id.len() > 256
                    || !id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                {
                    return Err("invalid or repeated --stdio-read".into());
                }
                project = Some(id);
            }
            "--worker" => worker = Some(PathBuf::from(take_value("--worker")?)),
            "--bind" => {
                explicit_bind = true;
                let raw = take_value("--bind")?;
                bind_addr = raw
                    .parse::<SocketAddr>()
                    .map_err(|error| format!("invalid --bind {raw:?}: {error}"))?;
            }
            "--max-concurrency" => {
                let raw = take_value("--max-concurrency")?;
                max_concurrency = raw
                    .parse::<usize>()
                    .map_err(|error| format!("invalid --max-concurrency {raw:?}: {error}"))?;
            }
            "--r1-keep-per-scenario" => {
                let raw = take_value("--r1-keep-per-scenario")?;
                r1_keep = raw
                    .parse::<usize>()
                    .map_err(|error| format!("invalid --r1-keep-per-scenario {raw:?}: {error}"))?;
            }
            "--r1-max-raw-bytes" => {
                let raw = take_value("--r1-max-raw-bytes")?;
                r1_max_raw_bytes = raw
                    .parse::<u64>()
                    .map_err(|error| format!("invalid --r1-max-raw-bytes {raw:?}: {error}"))?;
            }
            "--allow-lan" => {
                if inline.is_some() {
                    return Err("--allow-lan does not take a value".to_owned());
                }
                allow_lan = true;
            }
            "--help" | "-h" => return Ok(CliAction::Help),
            other => return Err(format!("unknown argument: {other}")),
        }
        index += 1;
    }

    let workspace = match workspace.or_else(|| {
        std::env::var_os("HYDRO_WORKSPACE_DIR")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    }) {
        Some(path) => path,
        None => {
            return Err("--workspace <DIR> is required (or set HYDRO_WORKSPACE_DIR)".to_owned());
        }
    };
    let worker = match worker {
        Some(path) => path,
        None => match std::env::var_os("HYDRO_WORKER_PATH").filter(|value| !value.is_empty()) {
            Some(value) => PathBuf::from(value),
            None => {
                let exe = std::env::current_exe()
                    .map_err(|error| format!("cannot resolve current executable: {error}"))?;
                let dir = exe
                    .parent()
                    .ok_or_else(|| "current executable has no parent directory".to_owned())?;
                dir.join("hydro-worker.exe")
            }
        },
    };
    if max_concurrency < 1 {
        return Err("--max-concurrency must be >= 1".to_owned());
    }
    if project.is_some() {
        if allow_lan || explicit_bind {
            return Err("--stdio-read cannot use --bind or --allow-lan".into());
        }
        let db = workspace.join("workbench.sqlite3");
        if hydro_host::storage::validate_canonical_safe_path(&db).is_err() || !db.is_file() {
            return Err("--stdio-read requires an existing workspace".into());
        }
        bind_addr = SocketAddr::from(([127, 0, 0, 1], 0));
    }
    Ok(CliAction::Run(
        ServerConfig {
            workspace_root: workspace,
            worker_path: worker,
            bind_addr,
            allow_lan,
            max_concurrency,
            retention: RetentionConfig {
                r1_keep_per_scenario: r1_keep,
                r1_max_raw_bytes,
            },
        },
        project,
    ))
}

#[cfg(windows)]
fn run_server(config: ServerConfig, project: Option<String>) -> i32 {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("hydro-server: failed to build tokio runtime: {error}");
            return 1;
        }
    };
    runtime.block_on(serve(config, project))
}

#[cfg(windows)]
async fn serve(config: ServerConfig, project: Option<String>) -> i32 {
    let workspace_root = config.workspace_root.clone();
    let max_concurrency = config.max_concurrency;
    let running = match start_server(config).await {
        Ok(running) => running,
        Err(error) => {
            eprintln!("hydro-server: failed to start: {error}");
            return exit_code_for(&error);
        }
    };
    if let Some(project) = project {
        let result = read_session(&running, &project).await;
        running.wait().await;
        return match result {
            Ok(()) => 0,
            Err(message) => {
                eprintln!("hydro-server: {message}");
                1
            }
        };
    }
    let recovery = running.startup_recovery();
    let local_addr = running.local_addr();
    println!(
        "hydro-server {} started: listen_addr={} workspace_root={} recovered_runs={} protocol_version={} pid={} max_concurrency={}",
        hydro_host::VERSION,
        local_addr,
        workspace_root.display(),
        recovery.recovered_runs.len(),
        PROTOCOL_VERSION,
        std::process::id(),
        max_concurrency
    );

    let mut shutdown_rx = running.shutdown_receiver();
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {
            eprintln!("hydro-server: Ctrl+C received, shutting down");
            running.trigger_shutdown();
        }
        _ = wait_for_shutdown(&mut shutdown_rx) => {
            eprintln!("hydro-server: shutdown requested via API, stopping");
        }
    }
    running.wait().await;
    println!("hydro-server: stopped");
    0
}

#[cfg(windows)]
async fn read_session(
    server: &hydro_host::server::RunningServer,
    project: &str,
) -> Result<(), &'static str> {
    use std::process::Command;
    use std::time::Duration;

    // Read-only on-demand mode isolates this launcher in a fresh kill-on-close
    // job before the proxy exists, so killing only the server terminates the
    // proxy as well. Failure must prevent the proxy from being spawned.
    hydro_host::job::contain_current_process()
        .map_err(|_| "cannot isolate stdio session process")?;
    let proxy = std::env::current_exe()
        .map_err(|_| "cannot locate proxy")?
        .with_file_name("hydro-mcp-stdio.exe");
    let grant = server
        .issue_project_read_token(project)
        .await
        .map_err(|_| "cannot authorize read access to project")?;
    // No descriptor lookup or owner bearer exchange. Keep the proxy environment
    // independent of the launcher's credentials and reserve stdout for MCP.
    let mut command = Command::new(&proxy);
    command
        .current_dir(proxy.parent().ok_or("missing proxy directory")?)
        .env_clear();
    if let Some(root) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", root);
    }
    let mut child = command
        .env("HYDRO_SERVER_ADDR", server.local_addr().to_string())
        .env("HYDRO_PROJECT_ID", project)
        .env("HYDRO_PROJECT_TOKEN", grant)
        .spawn()
        .map_err(|_| "failed to start hydro-mcp-stdio")?;
    drop(command);
    let mut shutdown = server.shutdown_receiver();
    let interrupted = tokio::signal::ctrl_c();
    tokio::pin!(interrupted);
    let result = loop {
        tokio::select! {
            _ = &mut interrupted => break Ok(()),
            _ = wait_for_shutdown(&mut shutdown) => break Ok(()),
            _ = tokio::time::sleep(Duration::from_millis(100)) => match child.try_wait() {
                Ok(Some(status)) if status.success() => return Ok(()),
                Ok(Some(_)) => return Err("stdio proxy failed"),
                Ok(None) => {},
                Err(_) => break Err("cannot monitor stdio proxy"),
            }
        }
    };
    let _ = child.kill();
    child.wait().map_err(|_| "cannot reap stdio proxy")?;
    result
}

#[cfg(windows)]
async fn wait_for_shutdown(rx: &mut tokio::sync::watch::Receiver<bool>) {
    loop {
        let done = *rx.borrow_and_update();
        if done {
            return;
        }
        if rx.changed().await.is_err() {
            return;
        }
    }
}

#[cfg(windows)]
fn exit_code_for(error: &ServerError) -> i32 {
    match error {
        ServerError::AlreadyRunning(_) => 3,
        ServerError::BindForbidden(_) => 4,
        ServerError::InvalidConfig(_) => 2,
        ServerError::App(_) | ServerError::Io(_) | ServerError::Serialization(_) => 1,
    }
}
