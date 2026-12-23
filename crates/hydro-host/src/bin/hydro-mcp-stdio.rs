use std::io::{self, BufRead, BufReader, Write};
use std::net::SocketAddr;
use std::time::Duration;

use reqwest::header::{ACCEPT, CONTENT_TYPE};
use reqwest::redirect::Policy;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::sync::mpsc;

const MAX_LINE_BYTES: usize = 1024 * 1024;
const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const INTERNAL_ERROR: i64 = -32603;
const ACCEPT_VALUE: &str = "application/json, text/event-stream";
const PROTOCOL_VERSION_2025_06_18: &str = "2025-06-18";
const PROTOCOL_VERSION_2025_11_25: &str = "2025-11-25";

struct Config {
    endpoint: String,
    token: String,
}

impl Config {
    fn from_env() -> Result<Self, ()> {
        let addr_text = std::env::var("HYDRO_SERVER_ADDR").map_err(|_| ())?;
        let addr: SocketAddr = addr_text.parse().map_err(|_| ())?;
        if !addr.ip().is_loopback() {
            return Err(());
        }

        let project_id = std::env::var("HYDRO_PROJECT_ID").map_err(|_| ())?;
        if project_id.is_empty()
            || !project_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        {
            return Err(());
        }

        let token = std::env::var("HYDRO_PROJECT_TOKEN").map_err(|_| ())?;
        if token.is_empty() {
            return Err(());
        }

        Ok(Self {
            endpoint: format!("http://{addr}/api/v1/projects/{project_id}/mcp"),
            token,
        })
    }
}

enum ReadOutcome {
    Line(Vec<u8>),
    TooLong,
    Eof,
    IoError,
}

enum InputEvent {
    Line(Vec<u8>),
    TooLong,
    IoError,
}

fn read_limited_line<R: BufRead>(reader: &mut R) -> ReadOutcome {
    let mut line = Vec::new();
    let mut too_long = false;
    loop {
        let available = match reader.fill_buf() {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return ReadOutcome::IoError,
        };
        if available.is_empty() {
            if too_long {
                return ReadOutcome::TooLong;
            }
            if line.is_empty() {
                return ReadOutcome::Eof;
            }
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if line.len() > MAX_LINE_BYTES {
                return ReadOutcome::TooLong;
            }
            return ReadOutcome::Line(line);
        }

        let newline = available.iter().position(|&byte| byte == b'\n');
        let data_len = newline.unwrap_or(available.len());
        if !too_long {
            let data = &available[..data_len];
            if line.len().saturating_add(data.len()) > MAX_LINE_BYTES.saturating_add(1) {
                too_long = true;
                line.clear();
            } else {
                line.extend_from_slice(data);
            }
        }
        let consumed = data_len + usize::from(newline.is_some());
        reader.consume(consumed);

        if newline.is_some() {
            if too_long {
                return ReadOutcome::TooLong;
            }
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if line.len() > MAX_LINE_BYTES {
                return ReadOutcome::TooLong;
            }
            return ReadOutcome::Line(line);
        }
    }
}

fn is_valid_id(value: &Value) -> bool {
    matches!(value, Value::String(_) | Value::Number(_) | Value::Null)
}

fn error_response(id: Value, code: i64, message: &'static str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message
        }
    })
}

fn is_valid_upstream_response(response: &Value, expected_id: &Value) -> bool {
    let Some(object) = response.as_object() else {
        return false;
    };
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return false;
    }
    if object.get("id") != Some(expected_id) {
        return false;
    }
    let has_result = object.contains_key("result");
    let has_error = object.contains_key("error");
    if has_result == has_error {
        return false;
    }
    if let Some(error) = object.get("error") {
        let Some(error) = error.as_object() else {
            return false;
        };
        if error.get("code").and_then(Value::as_i64).is_none() {
            return false;
        }
        if !error.get("message").is_some_and(Value::is_string) {
            return false;
        }
    }
    true
}

fn negotiated_protocol_version(response: &Value) -> Option<&'static str> {
    match response
        .pointer("/result/protocolVersion")
        .and_then(Value::as_str)
    {
        Some(PROTOCOL_VERSION_2025_06_18) => Some(PROTOCOL_VERSION_2025_06_18),
        Some(PROTOCOL_VERSION_2025_11_25) => Some(PROTOCOL_VERSION_2025_11_25),
        _ => None,
    }
}

struct Proxy {
    client: Client,
    endpoint: String,
    token: String,
    protocol_version: Option<&'static str>,
}

impl Proxy {
    async fn handle_line(&mut self, line: Vec<u8>) -> Option<Value> {
        let value: Value = match serde_json::from_slice(&line) {
            Ok(value) => value,
            Err(_) => return Some(error_response(Value::Null, PARSE_ERROR, "Parse error")),
        };
        let Some(object) = value.as_object() else {
            return Some(error_response(
                Value::Null,
                INVALID_REQUEST,
                "Invalid Request",
            ));
        };
        let id = match object.get("id") {
            Some(id) if is_valid_id(id) => Some(id.clone()),
            Some(_) => {
                return Some(error_response(
                    Value::Null,
                    INVALID_REQUEST,
                    "Invalid Request",
                ));
            }
            None => None,
        };
        if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Some(error_response(
                id.unwrap_or(Value::Null),
                INVALID_REQUEST,
                "Invalid Request",
            ));
        }
        let method = match object.get("method") {
            Some(Value::String(method)) => Some(method.as_str()),
            Some(_) => {
                return Some(error_response(
                    id.unwrap_or(Value::Null),
                    INVALID_REQUEST,
                    "Invalid Request",
                ));
            }
            None => None,
        };
        let expects_response = match (method, &id) {
            (Some(_), Some(_)) => true,
            (Some(_), None) => false,
            (None, Some(_)) => {
                if object.contains_key("result") == object.contains_key("error") {
                    return Some(error_response(
                        id.unwrap_or(Value::Null),
                        INVALID_REQUEST,
                        "Invalid Request",
                    ));
                }
                false
            }
            (None, None) => {
                return Some(error_response(
                    Value::Null,
                    INVALID_REQUEST,
                    "Invalid Request",
                ));
            }
        };
        let is_initialize = method == Some("initialize");

        let mut request = self
            .client
            .post(&self.endpoint)
            .header(ACCEPT, ACCEPT_VALUE)
            .header(CONTENT_TYPE, "application/json")
            .bearer_auth(self.token.as_str())
            .body(line);
        if !is_initialize && let Some(version) = self.protocol_version {
            request = request.header("MCP-Protocol-Version", version);
        }

        let response = match request.send().await {
            Ok(response) => response,
            Err(_) => {
                return if expects_response {
                    Some(error_response(
                        id.unwrap_or(Value::Null),
                        INTERNAL_ERROR,
                        "Upstream request failed",
                    ))
                } else {
                    None
                };
            }
        };
        let status = response.status();
        if !expects_response {
            if status.is_success() {
                let _ = response.bytes().await;
            }
            return None;
        }

        let request_id = id.unwrap_or(Value::Null);
        if status == StatusCode::ACCEPTED {
            return Some(error_response(
                request_id,
                INTERNAL_ERROR,
                "Missing upstream response",
            ));
        }
        if !status.is_success() {
            return Some(error_response(
                request_id,
                INTERNAL_ERROR,
                "Upstream HTTP error",
            ));
        }

        let body = match response.bytes().await {
            Ok(body) => body,
            Err(_) => {
                return Some(error_response(
                    request_id,
                    INTERNAL_ERROR,
                    "Upstream request failed",
                ));
            }
        };
        let upstream: Value = match serde_json::from_slice(&body) {
            Ok(upstream) => upstream,
            Err(_) => {
                return Some(error_response(
                    request_id,
                    INTERNAL_ERROR,
                    "Invalid upstream response",
                ));
            }
        };
        if !is_valid_upstream_response(&upstream, &request_id) {
            return Some(error_response(
                request_id,
                INTERNAL_ERROR,
                "Invalid upstream response",
            ));
        }
        if is_initialize {
            self.protocol_version = negotiated_protocol_version(&upstream);
        }
        Some(upstream)
    }
}

fn write_json_line(value: &Value) -> io::Result<()> {
    let encoded =
        serde_json::to_vec(value).map_err(|_| io::Error::other("JSON serialization failed"))?;
    let stdout = io::stdout();
    let mut stdout = stdout.lock();
    stdout.write_all(&encoded)?;
    stdout.write_all(b"\n")?;
    stdout.flush()
}

async fn run(config: Config) -> Result<(), ()> {
    let client = Client::builder()
        .redirect(Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| ())?;
    let mut proxy = Proxy {
        client,
        endpoint: config.endpoint,
        token: config.token,
        protocol_version: None,
    };

    let (tx, mut rx) = mpsc::channel::<InputEvent>(4);
    std::thread::spawn(move || {
        let stdin = io::stdin();
        let mut reader = BufReader::new(stdin.lock());
        loop {
            let event = match read_limited_line(&mut reader) {
                ReadOutcome::Line(line) => InputEvent::Line(line),
                ReadOutcome::TooLong => InputEvent::TooLong,
                ReadOutcome::Eof => break,
                ReadOutcome::IoError => {
                    let _ = tx.blocking_send(InputEvent::IoError);
                    break;
                }
            };
            if tx.blocking_send(event).is_err() {
                break;
            }
        }
    });

    while let Some(event) = rx.recv().await {
        let response = match event {
            InputEvent::Line(line) => proxy.handle_line(line).await,
            InputEvent::TooLong => Some(error_response(Value::Null, PARSE_ERROR, "Parse error")),
            InputEvent::IoError => return Err(()),
        };
        if let Some(response) = response {
            write_json_line(&response).map_err(|_| ())?;
        }
    }
    Ok(())
}

fn main() -> std::process::ExitCode {
    let config = match Config::from_env() {
        Ok(config) => config,
        Err(()) => {
            eprintln!("hydro-mcp-stdio: invalid configuration");
            return std::process::ExitCode::from(2);
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(_) => {
            eprintln!("hydro-mcp-stdio: runtime initialization failed");
            return std::process::ExitCode::from(1);
        }
    };
    if runtime.block_on(run(config)).is_err() {
        eprintln!("hydro-mcp-stdio: proxy stopped unexpectedly");
        return std::process::ExitCode::from(1);
    }
    std::process::ExitCode::SUCCESS
}
