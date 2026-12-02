use crate::{build_engine, execute_tool_call, tool_definitions, SiriusEngine, ToolCallOutcome};
use serde_json::{json, Value};
use sirius_core::policy::with_command_cancellation;
use sirius_core::protocol::{SiriusErrorEnvelope, PROTOCOL_VERSION, TOOL_VERSION};
use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc, Mutex, PoisonError,
};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const LEGACY_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const MODERN_VERSIONS: &[&str] = &["2026-07-28"];
const VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const CLIENT_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
const CLIENT_INFO: &str = "io.modelcontextprotocol/clientInfo";
const LOG_LEVEL: &str = "io.modelcontextprotocol/logLevel";
const CATALOG_TTL_MS: u64 = 60_000;
const TOOL_QUEUE_CAPACITY: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    AwaitingRequest,
    Legacy,
    Modern,
}

enum Message {
    Reply(Value),
    Tool(ToolCall),
    Cancel(String),
    Ignore,
}

struct ToolCall {
    id: Value,
    name: String,
    arguments: Value,
    mode: Mode,
}

impl ToolCall {
    fn run(self, engine: &SiriusEngine, root: Option<&Path>, legacy_session: &str) -> Value {
        let session_id = (self.mode == Mode::Legacy).then_some(legacy_session);
        let (text, is_error) =
            match execute_tool_call(engine, &self.name, &self.arguments, root, session_id) {
                ToolCallOutcome::Result { text, is_error } => (text, is_error),
                ToolCallOutcome::UnknownTool => {
                    return error(self.id, -32602, format!("unknown MCP tool: {}", self.name));
                }
                ToolCallOutcome::InvalidArguments(message) if self.mode == Mode::Modern => {
                    let envelope = SiriusErrorEnvelope::new("invalid_arguments", message, None);
                    (json!(envelope).to_string(), true)
                }
                ToolCallOutcome::InvalidArguments(message) => {
                    return error(self.id, -32602, message);
                }
            };
        let mut result = json!({
            "content": [{ "type": "text", "text": text }],
            "isError": is_error
        });
        if self.mode == Mode::Modern {
            add_modern_result_fields(&mut result);
        }
        success(self.id, result)
    }
}

fn valid_id(id: &Value) -> bool {
    id.is_string() || id.is_i64() || id.is_u64()
}

fn success(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn error(id: Value, code: i64, message: impl AsRef<str>) -> Value {
    json!({
        "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message.as_ref() }
    })
}

fn invalid_message(mode: Mode, id: Option<&Value>, code: i64, message: impl AsRef<str>) -> Value {
    let id = id.filter(|id| valid_id(id)).cloned();
    if mode == Mode::Modern && id.is_none() {
        return json!({
            "jsonrpc": "2.0", "error": { "code": code, "message": message.as_ref() }
        });
    }
    error(id.unwrap_or(Value::Null), code, message)
}

fn unsupported_version(id: Value, requested: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": -32022,
            "message": "Unsupported protocol version",
            "data": { "requested": requested, "supported": MODERN_VERSIONS }
        }
    })
}

fn add_modern_result_fields(result: &mut Value) {
    result["resultType"] = json!("complete");
    result["_meta"] = json!({
        "io.modelcontextprotocol/serverInfo": { "name": "sirius-mcp", "version": TOOL_VERSION }
    });
}

fn cacheable_result(id: Value, mut result: Value) -> Message {
    add_modern_result_fields(&mut result);
    result["ttlMs"] = json!(CATALOG_TTL_MS);
    result["cacheScope"] = json!("private");
    Message::Reply(success(id, result))
}

fn malformed_modern_metadata(meta: &Value) -> Option<&'static str> {
    let Some(capabilities) = meta[CLIENT_CAPABILITIES].as_object() else {
        return Some(
            "params._meta must contain io.modelcontextprotocol/clientCapabilities as an object",
        );
    };
    for name in ["roots", "sampling", "elicitation"] {
        if capabilities
            .get(name)
            .is_some_and(|value| !value.is_object())
        {
            return Some("standard client capabilities must be objects");
        }
    }
    for name in ["extensions", "experimental"] {
        if let Some(value) = capabilities.get(name) {
            if !value
                .as_object()
                .is_some_and(|entries| entries.values().all(Value::is_object))
            {
                return Some("client extensions and experimental capabilities must map to objects");
            }
        }
    }
    if let Some(info) = meta.get(CLIENT_INFO) {
        if !info["name"].is_string() || !info["version"].is_string() {
            return Some("io.modelcontextprotocol/clientInfo must contain a name and version");
        }
    }
    if let Some(level) = meta.get(LOG_LEVEL) {
        if !matches!(
            level.as_str(),
            Some(
                "debug"
                    | "info"
                    | "notice"
                    | "warning"
                    | "error"
                    | "critical"
                    | "alert"
                    | "emergency"
            )
        ) {
            return Some("invalid io.modelcontextprotocol/logLevel");
        }
    }
    if meta
        .get("progressToken")
        .is_some_and(|token| !valid_id(token))
    {
        return Some("params._meta.progressToken must be a string or integer");
    }
    None
}

fn classify(request: &Value, mode: &mut Mode) -> Message {
    let id = request.get("id");
    let method = request["method"].as_str().filter(|m| !m.is_empty());
    if request["jsonrpc"] != "2.0" || method.is_none() || id.is_some_and(|id| !valid_id(id)) {
        return Message::Reply(invalid_message(
            *mode,
            id,
            -32600,
            "invalid JSON-RPC request",
        ));
    }
    let method = method.unwrap_or_default();
    let params = &request["params"];
    let Some(id) = id.cloned() else {
        return match (method, params.get("requestId")) {
            ("notifications/cancelled", Some(id)) if valid_id(id) => {
                Message::Cancel(id.to_string())
            }
            _ => Message::Ignore,
        };
    };

    let meta = &params["_meta"];
    let modern_metadata = [VERSION, CLIENT_CAPABILITIES, CLIENT_INFO, LOG_LEVEL]
        .iter()
        .any(|key| meta.get(key).is_some());
    if method == "initialize" && *mode != Mode::Modern && !modern_metadata {
        *mode = Mode::Legacy;
        let version = params["protocolVersion"]
            .as_str()
            .filter(|version| LEGACY_VERSIONS.contains(version))
            .unwrap_or(LEGACY_VERSIONS[0]);
        return Message::Reply(success(
            id,
            json!({
                "protocolVersion": version,
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": "sirius-mcp", "version": TOOL_VERSION, "contract": PROTOCOL_VERSION
                }
            }),
        ));
    }

    let modern = modern_metadata
        || *mode == Mode::Modern
        || (*mode == Mode::AwaitingRequest
            && matches!(method, "server/discover" | "tools/list" | "tools/call"));
    if modern {
        if *mode == Mode::Legacy {
            return Message::Reply(error(
                id,
                -32600,
                "stdio connection already initialized for legacy MCP",
            ));
        }
        if method == "initialize" {
            return Message::Reply(error(id, -32601, "use server/discover for MCP 2026-07-28"));
        }
        let Some(version) = meta[VERSION].as_str() else {
            return Message::Reply(error(
                id,
                -32602,
                "params._meta must contain io.modelcontextprotocol/protocolVersion as a string",
            ));
        };
        if let Some(message) = malformed_modern_metadata(meta) {
            return Message::Reply(error(id, -32602, message));
        }
        if !MODERN_VERSIONS.contains(&version) {
            return Message::Reply(unsupported_version(id, version));
        }
        *mode = Mode::Modern;
    }

    if modern && method == "server/discover" {
        return cacheable_result(
            id,
            json!({ "supportedVersions": MODERN_VERSIONS, "capabilities": { "tools": {} } }),
        );
    }
    match method {
        "ping" if !modern => Message::Reply(success(id, json!({}))),
        "tools/list" if modern => {
            if params.get("cursor").is_some() {
                return Message::Reply(error(id, -32602, "invalid tools/list cursor"));
            }
            cacheable_result(id, json!({ "tools": tool_definitions() }))
        }
        "tools/list" => Message::Reply(success(id, json!({ "tools": tool_definitions() }))),
        "tools/call" => {
            let Some(name) = params["name"].as_str() else {
                return Message::Reply(error(id, -32602, "tools/call requires a tool name"));
            };
            let arguments = match params.get("arguments") {
                None => json!({}),
                Some(Value::Null) if !modern => json!({}),
                Some(value) if value.is_object() || !modern => value.clone(),
                _ => {
                    return Message::Reply(error(
                        id,
                        -32602,
                        "tools/call arguments must be an object",
                    ))
                }
            };
            Message::Tool(ToolCall {
                id,
                name: name.to_owned(),
                arguments,
                mode: *mode,
            })
        }
        _ => Message::Reply(error(id, -32601, format!("method not found: {method}"))),
    }
}

type Cancellation = Arc<AtomicBool>;

#[derive(Default)]
struct Output {
    pending: BTreeMap<String, Cancellation>,
}

impl Output {
    fn send(&self, response: &Value) -> io::Result<()> {
        let mut writer = io::stdout().lock();
        serde_json::to_writer(&mut writer, response)?;
        writer.write_all(b"\n")?;
        writer.flush()
    }
}

struct Job {
    key: String,
    call: ToolCall,
    cancelled: Cancellation,
}

fn read_requests(
    input: impl BufRead,
    output: &Mutex<Output>,
    jobs: &mpsc::SyncSender<Job>,
) -> io::Result<()> {
    let mut mode = Mode::AwaitingRequest;
    let mut input = input;
    let mut line = Vec::new();
    while input.read_until(b'\n', &mut line)? != 0 {
        let message = if line.iter().all(u8::is_ascii_whitespace) {
            Message::Ignore
        } else {
            match serde_json::from_slice(&line) {
                Ok(request) => classify(&request, &mut mode),
                Err(err) => Message::Reply(invalid_message(
                    mode,
                    None,
                    -32700,
                    format!("parse error: {err}"),
                )),
            }
        };
        line.clear();

        let mut output = output.lock().unwrap_or_else(PoisonError::into_inner);
        match message {
            Message::Reply(response) => output.send(&response)?,
            Message::Cancel(key) => {
                if let Some(cancelled) = output.pending.get(&key) {
                    cancelled.store(true, Ordering::Relaxed);
                }
            }
            Message::Tool(call) => {
                let key = call.id.to_string();
                if output.pending.contains_key(&key) {
                    output.send(&invalid_message(
                        mode,
                        None,
                        -32600,
                        "duplicate pending request ID",
                    ))?;
                    continue;
                }
                let cancelled = Arc::new(AtomicBool::new(false));
                let job = Job {
                    key: key.clone(),
                    call,
                    cancelled: Arc::clone(&cancelled),
                };
                // Keep the lock until the request is registered so even a fast job
                // completes against its own cancellation entry.
                match jobs.try_send(job) {
                    Ok(()) => {
                        output.pending.insert(key, cancelled);
                    }
                    Err(mpsc::TrySendError::Full(job)) => {
                        output.send(&error(job.call.id, -32603, "Sirius tool queue is full"))?;
                    }
                    Err(mpsc::TrySendError::Disconnected(job)) => {
                        output.send(&error(job.call.id, -32603, "Sirius tool worker stopped"))?;
                        break;
                    }
                }
            }
            Message::Ignore => {}
        }
    }
    Ok(())
}

pub(crate) fn serve(root: Option<PathBuf>) -> ExitCode {
    let (job_tx, job_rx) = mpsc::sync_channel::<Job>(TOOL_QUEUE_CAPACITY);
    let (done_tx, done_rx) = mpsc::channel();
    let output = Arc::new(Mutex::new(Output::default()));
    let worker_output = Arc::clone(&output);
    thread::spawn(move || {
        let engine = build_engine();
        let legacy_session = format!(
            "mcp-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
        );
        for Job {
            key,
            call,
            cancelled,
        } in job_rx
        {
            let response = (!cancelled.load(Ordering::Relaxed)).then(|| {
                with_command_cancellation(Arc::clone(&cancelled), || {
                    call.run(&engine, root.as_deref(), &legacy_session)
                })
            });
            let mut output = worker_output.lock().unwrap_or_else(PoisonError::into_inner);
            output.pending.remove(&key);
            if let Some(response) = response.filter(|_| !cancelled.load(Ordering::Relaxed)) {
                if output.send(&response).is_err() {
                    break;
                }
            }
        }
        let _ = done_tx.send(());
    });

    let result = read_requests(io::stdin().lock(), &output, &job_tx);
    drop(job_tx);
    // Let short replies drain after EOF, then cancel any work still in flight.
    if matches!(
        done_rx.recv_timeout(Duration::from_millis(100)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ) {
        // A client that stopped reading stdout can leave a response blocked in the pipe.
        if let Ok(output) = output.try_lock() {
            for cancelled in output.pending.values() {
                cancelled.store(true, Ordering::Relaxed);
            }
        }
        let _ = done_rx.recv_timeout(Duration::from_secs(1));
    }
    if let Err(err) = result {
        if err.kind() != io::ErrorKind::BrokenPipe {
            eprintln!("sirius-mcp stdio error: {err}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
pub(crate) fn handle_legacy_test_request(
    request: &Value,
    engine: &SiriusEngine,
    root: Option<&Path>,
    session: &str,
) -> Option<Value> {
    match classify(request, &mut Mode::Legacy) {
        Message::Reply(response) => Some(response),
        Message::Tool(call) => Some(call.run(engine, root, session)),
        _ => None,
    }
}
