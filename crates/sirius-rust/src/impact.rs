use crate::cargo_metadata::{verify_dependency_resolution, verify_rust_src, WORKSPACE_UNRESOLVED};
use crate::reference_context::ReferenceSource;
use serde_json::{json, Value};
use sirius_core::adapter::ImpactResult;
use sirius_core::policy::{capture_command_output, command_cancelled};
use sirius_core::protocol::{ImpactRef, Provenance, SymbolEntry};
use sirius_core::root::WorkspaceRoot;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

struct OneShotAnalyzer(Child);

impl Drop for OneShotAnalyzer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Resolves a working `rust-analyzer` executable even when `root` contains a `rust-toolchain.toml`
/// that omits the `rust-analyzer` component (which otherwise triggers `rustup`'s shim recursion bug).
pub(crate) fn resolve_rust_analyzer_bin(
    root: &Path,
    handle: Option<&sirius_core::root::RootDirHandle>,
) -> PathBuf {
    if let Ok(explicit) = std::env::var("SIRIUS_RUST_ANALYZER") {
        if !explicit.is_empty() {
            return PathBuf::from(explicit);
        }
    }
    let mut probe = Command::new("rust-analyzer");
    if let Some(h) = handle {
        h.bind_command_cwd(&mut probe, root);
    } else {
        probe.current_dir(root);
    }
    probe.arg("--version").stdin(Stdio::null());
    if capture_command_output(&mut probe)
        .map(|output| output.status.success())
        .unwrap_or(false)
    {
        return PathBuf::from("rust-analyzer");
    }
    // Fallback: ask rustup outside the workspace directory so repo-local `rust-toolchain.toml`
    // doesn't mask the host toolchain's installed `rust-analyzer`.
    let outside_dir = std::env::temp_dir();
    let mut probe = Command::new("rustup");
    probe
        .current_dir(&outside_dir)
        .args(["which", "rust-analyzer"])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    if let Ok(out) = capture_command_output(&mut probe) {
        if out.status.success() {
            let candidate = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !candidate.is_empty() && Path::new(&candidate).is_file() {
                return PathBuf::from(candidate);
            }
        }
    }
    PathBuf::from("rust-analyzer")
}

pub fn analyze_rust_impact(
    workspace: &WorkspaceRoot,
    target: &SymbolEntry,
    strict_provenance: bool,
) -> Result<ImpactResult, String> {
    workspace.verify_unchanged()?;
    let start = Instant::now();
    match query_rust_analyzer_references(workspace, target) {
        Ok((refs, cold_ms, warnings)) => Ok(ImpactResult {
            provenance: Provenance::LspResolved,
            cold_start_ms: Some(cold_ms),
            references: refs,
            warnings,
        }),
        Err(reason) => {
            if command_cancelled() {
                return Err(reason);
            }
            workspace.verify_unchanged()?;
            if strict_provenance {
                if reason.starts_with(WORKSPACE_UNRESOLVED) {
                    return Err(reason);
                }
                return Err(format!(
                    "strict_provenance: rust-analyzer failed ({reason}); refusing ast_only fallback"
                ));
            }
            let refs = scan_rust_impact_ast(workspace, target);
            Ok(ImpactResult {
                provenance: Provenance::AstOnly,
                cold_start_ms: Some(start.elapsed().as_millis() as u64),
                references: refs,
                warnings: vec![format!(
                    "fell back to ast_only identifier scan because rust-analyzer did not return references ({reason})"
                )],
            })
        }
    }
}

pub(crate) fn lsp_root_uri(root: &Path, has_bound_handle: bool) -> (String, bool) {
    #[cfg(target_os = "linux")]
    if has_bound_handle {
        return ("file:///proc/self/cwd".to_string(), true);
    }
    let _ = has_bound_handle;
    (path_to_file_uri(root), false)
}

pub(crate) fn lsp_doc_uri(root: &Path, rel_file: &str, using_proc_cwd: bool) -> String {
    let norm = rel_file.replace('\\', "/");
    let clean = norm.trim_start_matches("./").trim_start_matches('/');
    if using_proc_cwd {
        format!("file:///proc/self/cwd/{clean}")
    } else {
        path_to_file_uri(&root.join(clean))
    }
}

fn query_rust_analyzer_references(
    workspace: &WorkspaceRoot,
    target: &SymbolEntry,
) -> Result<(Vec<ImpactRef>, u64, Vec<String>), String> {
    let root = &workspace.root;
    workspace.verify_unchanged()?;
    let start = Instant::now();
    let target_src = workspace
        .read_rel_file_to_string(Path::new(&target.file))?
        .ok_or_else(|| format!("read {}: file not found", target.file))?;
    let leaf = target.name.rsplit("::").next().unwrap_or(&target.name);
    let byte_column = find_ident_column_zero(&target_src, target.line, leaf).ok_or_else(|| {
        format!(
            "could not locate identifier {leaf:?} on {}:{}",
            target.file, target.line
        )
    })?;
    let col_zero = target_src
        .lines()
        .nth(target.line.saturating_sub(1))
        .unwrap_or("")[..byte_column]
        .encode_utf16()
        .count();

    // Fast path: reuse an already-warm `rust-analyzer` daemon (~10-50ms), or auto-spawn one
    // in the background (unless `SIRIUS_NO_DAEMON=1`) so repeat queries are near-instant.
    if let Some(daemon_res) = crate::daemon::auto_start_and_query_daemon(
        root,
        workspace.root_identity,
        &target.file,
        target.line,
        col_zero,
    ) {
        match daemon_res {
            Ok(raw_locs) => {
                let mut all_locs = raw_locs;
                let alias_deadline =
                    Instant::now() + sirius_core::policy::configured_subprocess_timeout(15);
                let mut warnings = Vec::new();
                if let Some(warn) = expand_use_rename_alias_refs(
                    workspace,
                    target,
                    &mut all_locs,
                    alias_deadline,
                    |alias_file, alias_line, alias_col| {
                        crate::daemon::query_daemon_position_definition(
                            root,
                            workspace.root_identity,
                            alias_file,
                            alias_line,
                            alias_col,
                        )
                        .unwrap_or_else(|| Err("daemon unavailable".to_string()))
                    },
                ) {
                    warnings.push(warn);
                }
                workspace.verify_unchanged()?;
                let ms = start.elapsed().as_millis() as u64;
                return Ok((map_lsp_locations(workspace, &all_locs), ms, warnings));
            }
            Err(err)
                if err.starts_with("rust-analyzer ")
                    || err.starts_with("timed out waiting for rust-analyzer")
                    || err.starts_with("workspace root ")
                    || err.starts_with(WORKSPACE_UNRESOLVED) =>
            {
                // The live broker already ran rust-analyzer and hit a real LSP error, stall,
                // budget timeout, or workspace root identity mismatch — do not spawn a fallback.
                return Err(err);
            }
            Err(_) => {
                // Socket/startup fallback: try direct one-shot rust-analyzer below.
            }
        }
    }

    let budget = crate::daemon::resolve_timeout_budget(root);
    verify_rust_src(workspace, budget.cold_quiescent)?;
    verify_dependency_resolution(workspace, budget.cold_quiescent)?;
    let ra_bin = resolve_rust_analyzer_bin(root, workspace.root_handle.as_ref());
    let mut ra_cmd = Command::new(&ra_bin);
    workspace.prepare_command(&mut ra_cmd)?;
    if command_cancelled() {
        return Err("rust-analyzer request cancelled".to_string());
    }
    let child = ra_cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("spawn {}: {e}", ra_bin.display()))?;
    let mut child = OneShotAnalyzer(child);

    let mut stdin = child
        .0
        .stdin
        .take()
        .ok_or_else(|| "rust-analyzer stdin unavailable".to_string())?;
    let stdout = child
        .0
        .stdout
        .take()
        .ok_or_else(|| "rust-analyzer stdout unavailable".to_string())?;

    let (tx, rx) = mpsc::channel::<Value>();
    let reader_handle = thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        while let Ok(Some(msg)) = read_lsp_message(&mut reader) {
            if tx.send(msg).is_err() {
                break;
            }
        }
    });

    let (root_uri, using_proc_cwd) = lsp_root_uri(root, workspace.root_handle.is_some());
    let doc_uri = lsp_doc_uri(root, &target.file, using_proc_cwd);

    let mut init_params = json!({
        "processId": std::process::id(),
        "rootUri": root_uri,
        "capabilities": {
            "window": { "workDoneProgress": true },
            "experimental": { "serverStatusNotification": true }
        }
    });
    if let Some(init_opts) = crate::daemon::ra_initialization_options(using_proc_cwd) {
        init_params["initializationOptions"] = init_opts;
    }
    send_lsp(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": init_params
        }),
    )?;

    // Wait for initialize response.
    let mut lsp_state = OneShotLspState::default();
    wait_for_response(&mut stdin, &rx, 1, budget.initialize, &mut lsp_state)?;

    send_lsp(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }),
    )?;
    send_lsp(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didOpen",
            "params": {
                "textDocument": {
                    "uri": doc_uri,
                    "languageId": "rust",
                    "version": 1,
                    "text": target_src
                }
            }
        }),
    )?;

    // Wait until rust-analyzer reports `experimental/serverStatus` with `quiescent: true`
    // and no active `$/progress` tokens (after loading cargo metadata and indexing crates).
    let cold_deadline = Instant::now() + budget.cold_quiescent;

    while Instant::now() < cold_deadline && !command_cancelled() {
        match rx.recv_timeout(Duration::from_millis(120)) {
            Ok(msg) => {
                handle_server_request(&mut stdin, &msg);
                lsp_state.observe(&msg);
                if lsp_state.workspace_error.is_some() {
                    break;
                }
                if lsp_state.quiescent
                    && lsp_state.active_progress.is_empty()
                    && (lsp_state.saw_busy || start.elapsed() > Duration::from_millis(500))
                {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if lsp_state.quiescent && lsp_state.active_progress.is_empty() {
                    break;
                }
                if !lsp_state.saw_busy
                    && lsp_state.active_progress.is_empty()
                    && start.elapsed() > Duration::from_secs(3)
                {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    // Query references (retry briefly if rust-analyzer is still finalizing cross-crate index).
    let query_deadline = Instant::now() + budget.references_hard;
    let mut req_id = 2u64;
    let mut locations: Option<Vec<Value>> = None;
    let mut last_lsp_err: Option<String> = None;

    while lsp_state.workspace_error.is_none()
        && Instant::now() < query_deadline
        && !command_cancelled()
    {
        send_lsp(
            &mut stdin,
            &json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "method": "textDocument/references",
                "params": {
                    "textDocument": { "uri": doc_uri },
                    "position": {
                        "line": target.line.saturating_sub(1),
                        "character": col_zero
                    },
                    "context": { "includeDeclaration": false }
                }
            }),
        )?;

        let remaining = query_deadline.saturating_duration_since(Instant::now());
        let wait_step = remaining.min(budget.stall_timeout.min(Duration::from_secs(10)));
        if let Ok(resp) = wait_for_response(&mut stdin, &rx, req_id, wait_step, &mut lsp_state) {
            if lsp_state.workspace_error.is_some() {
                break;
            }
            match parse_lsp_references_response(&resp) {
                Ok(arr) => {
                    if lsp_state.is_ready_for_results() {
                        locations = Some(arr);
                        break;
                    }
                }
                Err(err) => {
                    last_lsp_err = Some(err);
                    if lsp_state.is_ready_for_results() {
                        break;
                    }
                }
            }
        }
        req_id += 1;
        thread::sleep(Duration::from_millis(250));
    }

    // Transitively follow `use ... as <alias>` / `pub use ... as <alias>` bindings in the same
    // warm one-shot rust-analyzer session using `textDocument/definition` verification so
    // renamed-import and re-export-alias call sites are included under `lsp_resolved`.
    let mut warnings = Vec::new();
    if let Some(mut all_locs) = locations.take() {
        let mut opened_docs: BTreeSet<String> = BTreeSet::new();
        opened_docs.insert(target.file.clone());
        if let Some(warn) = expand_use_rename_alias_refs(
            workspace,
            target,
            &mut all_locs,
            query_deadline,
            |alias_file, alias_line, alias_col| {
                if lsp_state.workspace_error.is_some()
                    || Instant::now() >= query_deadline
                    || command_cancelled()
                {
                    return Err("query deadline reached".to_string());
                }
                let alias_uri = lsp_doc_uri(root, alias_file, using_proc_cwd);
                if opened_docs.insert(alias_file.to_string()) {
                    if let Ok(Some(text)) = workspace.read_rel_file_to_string(Path::new(alias_file))
                    {
                        let _ = send_lsp(
                            &mut stdin,
                            &json!({
                                "jsonrpc": "2.0",
                                "method": "textDocument/didOpen",
                                "params": {
                                    "textDocument": {
                                        "uri": alias_uri,
                                        "languageId": "rust",
                                        "version": 1,
                                        "text": text
                                    }
                                }
                            }),
                        );
                    }
                }
                req_id += 1;
                send_lsp(
                    &mut stdin,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "method": "textDocument/definition",
                        "params": {
                            "textDocument": { "uri": alias_uri },
                            "position": {
                                "line": alias_line.saturating_sub(1),
                                "character": alias_col
                            }
                        }
                    }),
                )?;
                let remaining = query_deadline.saturating_duration_since(Instant::now());
                let wait_step = remaining.min(budget.stall_timeout.min(Duration::from_secs(10)));
                let resp = wait_for_response(&mut stdin, &rx, req_id, wait_step, &mut lsp_state)?;
                parse_lsp_references_response(&resp)
            },
        ) {
            warnings.push(warn);
        }
        locations = Some(all_locs);
    }

    // Clean shutdown.
    if !command_cancelled() {
        let _ = send_lsp(
            &mut stdin,
            &json!({ "jsonrpc": "2.0", "id": req_id + 1, "method": "shutdown", "params": Value::Null }),
        );
        let _ = send_lsp(
            &mut stdin,
            &json!({ "jsonrpc": "2.0", "method": "exit", "params": Value::Null }),
        );
    }
    drop(stdin);
    drop(child);
    let _ = reader_handle.join();

    if command_cancelled() {
        return Err("rust-analyzer request cancelled".to_string());
    }
    if let Some(err) = lsp_state.workspace_error {
        return Err(err);
    }
    let raw_locs = locations.ok_or_else(|| {
        last_lsp_err.unwrap_or_else(|| {
            if lsp_state.saw_server_status && !lsp_state.quiescent {
                "timed out waiting for rust-analyzer workspace indexing to become quiescent"
                    .to_string()
            } else {
                "timed out waiting for rust-analyzer references".to_string()
            }
        })
    })?;
    workspace.verify_unchanged()?;
    let cold_ms = start.elapsed().as_millis() as u64;
    let refs = map_lsp_locations(workspace, &raw_locs);
    Ok((refs, cold_ms, warnings))
}

/// Validates a JSON-RPC `textDocument/references` response from `rust-analyzer`.
/// Explicitly distinguishes a verified empty result (`result: []` or `result: null`)
/// from an LSP error response (`error: {...}`) or malformed envelope.
pub(crate) fn parse_lsp_references_response(resp: &Value) -> Result<Vec<Value>, String> {
    if let Some(err) = resp.get("error") {
        return Err(format!("rust-analyzer references error: {err}"));
    }
    match resp.get("result") {
        Some(Value::Array(arr)) => Ok(arr.clone()),
        Some(Value::Null) => Ok(Vec::new()),
        other => Err(format!(
            "rust-analyzer references error: invalid result payload ({other:?})"
        )),
    }
}

pub(crate) fn handle_server_request(stdin: &mut ChildStdin, msg: &Value) {
    if msg.get("method").is_some() && msg.get("id").is_some() {
        let id = msg.get("id").cloned().unwrap_or(Value::Null);
        let _ = send_lsp(
            stdin,
            &json!({ "jsonrpc": "2.0", "id": id, "result": Value::Null }),
        );
    }
}

#[derive(Default)]
struct OneShotLspState {
    saw_server_status: bool,
    saw_busy: bool,
    quiescent: bool,
    active_progress: BTreeSet<String>,
    workspace_error: Option<String>,
}

impl OneShotLspState {
    fn observe(&mut self, msg: &Value) {
        refresh_workspace_error(msg, &mut self.workspace_error);
        match msg.get("method").and_then(Value::as_str) {
            Some("experimental/serverStatus") => {
                self.saw_server_status = true;
                if let Some(q) = msg
                    .get("params")
                    .and_then(|p| p.get("quiescent"))
                    .and_then(Value::as_bool)
                {
                    if !q {
                        self.saw_busy = true;
                        self.quiescent = false;
                    } else {
                        self.quiescent = true;
                    }
                }
            }
            Some("$/progress") => {
                if let Some(params) = msg.get("params") {
                    let token = match params.get("token") {
                        Some(Value::String(s)) => s.clone(),
                        Some(Value::Number(n)) => n.to_string(),
                        _ => String::new(),
                    };
                    if !token.is_empty() {
                        match params
                            .get("value")
                            .and_then(|v| v.get("kind"))
                            .and_then(Value::as_str)
                        {
                            Some("begin") | Some("report") => {
                                self.saw_busy = true;
                                self.active_progress.insert(token);
                            }
                            Some("end") => {
                                self.active_progress.remove(&token);
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn is_ready_for_results(&self) -> bool {
        self.workspace_error.is_none()
            && self.active_progress.is_empty()
            && (!self.saw_server_status || self.quiescent)
    }
}

pub(crate) fn refresh_workspace_error(msg: &Value, error: &mut Option<String>) {
    if msg.get("method").and_then(Value::as_str) != Some("experimental/serverStatus") {
        return;
    }
    let Some(params) = msg.get("params") else {
        return;
    };
    let Some(health) = params.get("health").and_then(Value::as_str) else {
        return;
    };
    *error = match health {
        "error" => {
            let message = params
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("workspace load failed");
            let message: String = message.chars().take(512).collect();
            Some(format!(
                "{WORKSPACE_UNRESOLVED}rust-analyzer workspace error: {message}"
            ))
        }
        "warning" => {
            let message = params
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("workspace loaded with degraded health");
            let message: String = message.chars().take(512).collect();
            Some(format!(
                "{WORKSPACE_UNRESOLVED}rust-analyzer workspace warning: {message}"
            ))
        }
        _ => None,
    };
}

fn wait_for_response(
    stdin: &mut ChildStdin,
    rx: &mpsc::Receiver<Value>,
    expected_id: u64,
    timeout: Duration,
    lsp_state: &mut OneShotLspState,
) -> Result<Value, String> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if command_cancelled() {
            return Err("rust-analyzer request cancelled".to_string());
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(rem.min(Duration::from_millis(100))) {
            Ok(msg) => {
                lsp_state.observe(&msg);
                if msg.get("id").and_then(Value::as_u64) == Some(expected_id)
                    && (msg.get("result").is_some() || msg.get("error").is_some())
                {
                    return Ok(msg);
                }
                handle_server_request(stdin, &msg);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("rust-analyzer closed stdout unexpectedly".to_string());
            }
        }
    }
    Err(format!(
        "timed out waiting for LSP response id={expected_id}"
    ))
}

pub(crate) fn send_lsp(stdin: &mut ChildStdin, payload: &Value) -> Result<(), String> {
    let body = serde_json::to_string(payload).map_err(|e| e.to_string())?;
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    stdin
        .write_all(header.as_bytes())
        .and_then(|_| stdin.write_all(body.as_bytes()))
        .and_then(|_| stdin.flush())
        .map_err(|e| format!("write LSP message: {e}"))
}

pub(crate) fn read_lsp_message<R: BufRead>(reader: &mut R) -> Result<Option<Value>, String> {
    let mut content_length: Option<usize> = None;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some(len_str) = trimmed
            .strip_prefix("Content-Length:")
            .or_else(|| trimmed.strip_prefix("content-length:"))
        {
            content_length = len_str.trim().parse::<usize>().ok();
        }
    }
    let len = content_length.ok_or_else(|| "missing Content-Length header".to_string())?;
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).map_err(|e| e.to_string())?;
    let val = serde_json::from_slice::<Value>(&buf).map_err(|e| e.to_string())?;
    Ok(Some(val))
}

pub(crate) fn path_to_file_uri(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    if s.starts_with('/') {
        format!("file://{s}")
    } else {
        format!("file:///{s}")
    }
}

pub(crate) fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let stripped = uri.strip_prefix("file://")?;
    Some(PathBuf::from(stripped.replace("%20", " ")))
}

pub(crate) fn find_ident_column_zero(src: &str, line_one: usize, ident: &str) -> Option<usize> {
    let line = src.lines().nth(line_one.saturating_sub(1))?;
    let bytes = line.as_bytes();
    let ibytes = ident.as_bytes();
    let mut pos = 0usize;
    while let Some(idx) = line[pos..].find(ident) {
        let abs = pos + idx;
        let before_ok = abs == 0 || !is_ident_byte(bytes[abs - 1]);
        let after = abs + ibytes.len();
        let after_ok = after >= bytes.len() || !is_ident_byte(bytes[after]);
        if before_ok && after_ok {
            return Some(abs);
        }
        pos = abs + ibytes.len();
    }
    None
}

fn utf16_col_from_char_col(line_text: &str, char_col_zero: usize) -> usize {
    line_text
        .chars()
        .take(char_col_zero)
        .map(char::len_utf16)
        .sum()
}

#[derive(Clone, Debug)]
struct UseRenameBinding {
    file: String,
    alias_name: String,
    rename_line: usize,
    rename_utf16_col: usize,
    is_public: bool,
}

fn loc_rel_path(loc: &Value, root: &Path, canon_root: &Path) -> Option<String> {
    let uri = loc
        .get("uri")
        .or_else(|| loc.get("targetUri"))
        .and_then(Value::as_str)?;
    let path = file_uri_to_path(uri)?;
    if let Ok(r) = path.strip_prefix("/proc/self/cwd") {
        Some(r.to_string_lossy().replace('\\', "/"))
    } else if let Ok(r) = path.strip_prefix(root) {
        Some(r.to_string_lossy().replace('\\', "/"))
    } else if let Ok(r) = path.strip_prefix(canon_root) {
        Some(r.to_string_lossy().replace('\\', "/"))
    } else {
        None
    }
}

fn loc_start_line_col(loc: &Value) -> (usize, usize) {
    let range = loc
        .get("range")
        .or_else(|| loc.get("targetSelectionRange"))
        .or_else(|| loc.get("targetRange"));
    let line_zero = range
        .and_then(|r| r.pointer("/start/line"))
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let col_zero = range
        .and_then(|r| r.pointer("/start/character"))
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    (line_zero + 1, col_zero)
}

fn collect_use_rename_bindings_for_positions(
    src: &str,
    rel: &str,
    positions: &[(usize, usize)],
    seen_aliases: &mut BTreeSet<(String, usize, usize)>,
) -> Vec<UseRenameBinding> {
    use syn::visit::Visit;

    struct Collector {
        in_public_use: bool,
        renames: Vec<(usize, usize, usize, usize, String, bool)>,
    }
    impl<'ast> Visit<'ast> for Collector {
        fn visit_item_use(&mut self, node: &'ast syn::ItemUse) {
            let prev = self.in_public_use;
            self.in_public_use = !matches!(node.vis, syn::Visibility::Inherited);
            syn::visit::visit_item_use(self, node);
            self.in_public_use = prev;
        }
        fn visit_use_rename(&mut self, node: &'ast syn::UseRename) {
            if node.rename != "_" {
                let id_start = node.ident.span().start();
                let ren_start = node.rename.span().start();
                self.renames.push((
                    id_start.line,
                    id_start.column,
                    ren_start.line,
                    ren_start.column,
                    node.rename.to_string(),
                    self.in_public_use,
                ));
            }
            syn::visit::visit_use_rename(self, node);
        }
    }

    let Ok(parsed) = syn::parse_file(src) else {
        return Vec::new();
    };
    let mut collector = Collector {
        in_public_use: false,
        renames: Vec::new(),
    };
    collector.visit_file(&parsed);
    if collector.renames.is_empty() {
        return Vec::new();
    }
    let lines: Vec<&str> = src.lines().collect();
    let mut out = Vec::new();
    for (id_line, id_char_col, ren_line, ren_char_col, alias_name, is_public) in collector.renames {
        let Some(id_line_text) = lines.get(id_line.saturating_sub(1)) else {
            continue;
        };
        let id_utf16_col = utf16_col_from_char_col(id_line_text, id_char_col);
        if !positions.contains(&(id_line, id_utf16_col)) {
            continue;
        }
        let Some(ren_line_text) = lines.get(ren_line.saturating_sub(1)) else {
            continue;
        };
        let ren_utf16_col = utf16_col_from_char_col(ren_line_text, ren_char_col);
        if seen_aliases.insert((rel.to_string(), ren_line, ren_utf16_col)) {
            out.push(UseRenameBinding {
                file: rel.to_string(),
                alias_name,
                rename_line: ren_line,
                rename_utf16_col: ren_utf16_col,
                is_public,
            });
        }
    }
    out
}

fn rust_ident_positions(src: &str, name: &str) -> Vec<(usize, usize)> {
    fn walk(
        stream: proc_macro2::TokenStream,
        name: &str,
        lines: &[&str],
        out: &mut Vec<(usize, usize)>,
    ) {
        for tree in stream {
            match tree {
                proc_macro2::TokenTree::Ident(id) => {
                    let s = id.to_string();
                    let clean = s.strip_prefix("r#").unwrap_or(&s);
                    if clean == name {
                        let start = id.span().start();
                        if let Some(line_text) = lines.get(start.line.saturating_sub(1)) {
                            let utf16_col = utf16_col_from_char_col(line_text, start.column);
                            out.push((start.line, utf16_col));
                        }
                    }
                }
                proc_macro2::TokenTree::Group(g) => walk(g.stream(), name, lines, out),
                _ => {}
            }
        }
    }
    let Ok(stream) = src.parse::<proc_macro2::TokenStream>() else {
        return Vec::new();
    };
    let lines: Vec<&str> = src.lines().collect();
    let mut out = Vec::new();
    walk(stream, name, &lines, &mut out);
    out
}

/// Follows `use ... as <alias>` and `pub use ... as <alias>` bindings discovered in `all_locs`
/// by verifying candidate alias occurrences with `rust-analyzer`'s `textDocument/definition`.
/// This works around `rust-analyzer` omitting renamed-alias call sites from `textDocument/references`
/// while preserving strict `lsp_resolved` accuracy (same-named decoys are rejected).
fn expand_use_rename_alias_refs(
    workspace: &WorkspaceRoot,
    target: &SymbolEntry,
    all_locs: &mut Vec<Value>,
    deadline: Instant,
    mut query_def: impl FnMut(&str, usize, usize) -> Result<Vec<Value>, String>,
) -> Option<String> {
    let root = &workspace.root;
    let canon_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let target_rel = target.file.replace('\\', "/");

    let mut by_file: BTreeMap<String, Vec<(usize, usize)>> = BTreeMap::new();
    let mut existing_sites: BTreeSet<(String, usize, usize)> = BTreeSet::new();
    for loc in all_locs.iter() {
        let Some(rel) = loc_rel_path(loc, root, &canon_root) else {
            continue;
        };
        if !rel.ends_with(".rs") {
            continue;
        }
        let (line_one, col_zero) = loc_start_line_col(loc);
        existing_sites.insert((rel.clone(), line_one, col_zero));
        by_file.entry(rel).or_default().push((line_one, col_zero));
    }

    let mut seen_aliases: BTreeSet<(String, usize, usize)> = BTreeSet::new();
    let mut pending: Vec<UseRenameBinding> = Vec::new();
    let mut file_cache: BTreeMap<String, String> = BTreeMap::new();

    for (rel, positions) in &by_file {
        if let Ok(Some(src)) = workspace.read_rel_file_to_string(Path::new(rel)) {
            pending.extend(collect_use_rename_bindings_for_positions(
                &src,
                rel,
                positions,
                &mut seen_aliases,
            ));
            file_cache.insert(rel.clone(), src);
        }
    }
    if pending.is_empty() {
        return None;
    }

    let mut all_rs_files: Option<Vec<(String, String)>> = None;
    let mut checked_probes: BTreeSet<(String, usize, usize)> = BTreeSet::new();
    let mut probe_count = 0usize;
    let mut truncated_reason: Option<&'static str> = None;
    const MAX_ALIAS_PROBES: usize = 512;

    while let Some(binding) = pending.pop() {
        if command_cancelled() || Instant::now() >= deadline {
            truncated_reason = Some("deadline reached");
            break;
        }
        if probe_count >= MAX_ALIAS_PROBES {
            truncated_reason = Some("probe limit (512) reached");
            break;
        }
        let candidate_files: Vec<(String, String)> = if binding.is_public {
            let files = all_rs_files.get_or_insert_with(|| {
                workspace
                    .collect_source_files(
                        None,
                        &["rs"],
                        |name| name.starts_with('.') || name == "target" || name == "vendor",
                        |_| false,
                        0,
                    )
                    .map(|c| {
                        c.files
                            .into_iter()
                            .map(|f| (f.rel_path, f.content))
                            .collect()
                    })
                    .unwrap_or_default()
            });
            files
                .iter()
                .filter(|(_, src)| src.contains(&binding.alias_name))
                .cloned()
                .collect()
        } else {
            match file_cache.get(&binding.file) {
                Some(src) => vec![(binding.file.clone(), src.clone())],
                None => match workspace.read_rel_file_to_string(Path::new(&binding.file)) {
                    Ok(Some(src)) => {
                        file_cache.insert(binding.file.clone(), src.clone());
                        vec![(binding.file.clone(), src)]
                    }
                    _ => Vec::new(),
                },
            }
        };

        for (rel, src) in candidate_files {
            if command_cancelled() || Instant::now() >= deadline {
                truncated_reason = Some("deadline reached");
                break;
            }
            let mut matched_positions = Vec::new();
            for (line_one, utf16_col) in rust_ident_positions(&src, &binding.alias_name) {
                if command_cancelled() || Instant::now() >= deadline {
                    truncated_reason = Some("deadline reached");
                    break;
                }
                if probe_count >= MAX_ALIAS_PROBES {
                    truncated_reason = Some("probe limit (512) reached");
                    break;
                }
                // Skip the `as <alias>` binding site itself and already-recorded sites.
                if rel == binding.file
                    && line_one == binding.rename_line
                    && utf16_col == binding.rename_utf16_col
                {
                    continue;
                }
                if existing_sites.contains(&(rel.clone(), line_one, utf16_col))
                    || !checked_probes.insert((rel.clone(), line_one, utf16_col))
                {
                    continue;
                }
                probe_count += 1;
                let Ok(defs) = query_def(&rel, line_one, utf16_col) else {
                    continue;
                };
                let resolves_to_target = defs.iter().any(|def_loc| {
                    let Some(def_rel) = loc_rel_path(def_loc, root, &canon_root) else {
                        return false;
                    };
                    let (def_line, _) = loc_start_line_col(def_loc);
                    def_rel == target_rel && def_line == target.line
                });
                if resolves_to_target {
                    existing_sites.insert((rel.clone(), line_one, utf16_col));
                    matched_positions.push((line_one, utf16_col));
                    all_locs.push(json!({
                        "uri": path_to_file_uri(&root.join(&rel)),
                        "range": {
                            "start": { "line": line_one.saturating_sub(1), "character": utf16_col },
                            "end": { "line": line_one.saturating_sub(1), "character": utf16_col + binding.alias_name.encode_utf16().count() }
                        }
                    }));
                }
            }
            if !matched_positions.is_empty() {
                pending.extend(collect_use_rename_bindings_for_positions(
                    &src,
                    &rel,
                    &matched_positions,
                    &mut seen_aliases,
                ));
            }
            if truncated_reason.is_some() {
                break;
            }
        }
        if truncated_reason.is_some() {
            break;
        }
    }

    truncated_reason.map(|reason| {
        format!(
            "Rust renamed-import alias expansion stopped early ({reason} after {probe_count} probe(s)); some aliased references may be omitted"
        )
    })
}

fn map_lsp_locations(workspace: &WorkspaceRoot, locs: &[Value]) -> Vec<ImpactRef> {
    let root = &workspace.root;
    let proc_cwd = Path::new("/proc/self/cwd");
    let mut refs = Vec::new();
    let mut seen = BTreeSet::new();
    let mut sources = BTreeMap::new();

    for loc in locs {
        let Some(uri) = loc.get("uri").and_then(Value::as_str) else {
            continue;
        };
        let Some(path) = file_uri_to_path(uri) else {
            continue;
        };
        let Some(start) = loc.get("range").and_then(|r| r.get("start")) else {
            continue;
        };
        let line = start.get("line").and_then(Value::as_u64).unwrap_or(0) as usize + 1;
        let col = start.get("character").and_then(Value::as_u64).unwrap_or(0) as usize + 1;

        let rel = path
            .strip_prefix(proc_cwd)
            .or_else(|_| path.strip_prefix(root))
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");

        if !seen.insert((rel.clone(), line, col)) {
            continue;
        }

        let source = sources.entry(rel.clone()).or_insert_with(|| {
            let text = workspace
                .read_rel_file_to_string(Path::new(&rel))
                .ok()
                .flatten()
                .unwrap_or_default();
            ReferenceSource::new(&rel, &text)
        });
        let (enclosing_symbol, declaration, is_test) = source.context(line, col);

        refs.push(ImpactRef {
            file: rel,
            line,
            column: col,
            enclosing_symbol: enclosing_symbol.map(str::to_owned),
            declaration: declaration.cloned(),
            snippet: source.line(line).trim().to_string(),
            is_test,
            provenance: Provenance::LspResolved,
        });
    }

    refs.sort_by(|a, b| {
        a.file
            .cmp(&b.file)
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.column.cmp(&b.column))
    });
    refs
}

fn scan_rust_impact_ast(workspace: &WorkspaceRoot, target: &SymbolEntry) -> Vec<ImpactRef> {
    let leaf = target.name.rsplit("::").next().unwrap_or(&target.name);
    let mut refs = Vec::new();

    let Ok(collected) = workspace.collect_source_files(
        None,
        &["rs"],
        |name| name.starts_with('.') || name == "target" || name == "vendor",
        |_| false,
        crate::MAX_AST_WARNINGS,
    ) else {
        return refs;
    };

    for src_file in collected.files {
        let rel = src_file.rel_path;
        let src = src_file.content;
        let mut source = None;

        for (idx, line_text) in src.lines().enumerate() {
            let line_no = idx + 1;
            if rel == target.file && line_no == target.line {
                continue;
            }
            if line_text.trim_start().starts_with("//") {
                continue;
            }
            if let Some(col0) = find_ident_column_zero(line_text, 1, leaf) {
                let column = line_text[..col0].encode_utf16().count() + 1;
                let (enclosing_symbol, declaration, is_test) = source
                    .get_or_insert_with(|| ReferenceSource::new(&rel, &src))
                    .context(line_no, column);
                refs.push(ImpactRef {
                    file: rel.clone(),
                    line: line_no,
                    column,
                    enclosing_symbol: enclosing_symbol.map(str::to_owned),
                    declaration: declaration.cloned(),
                    snippet: line_text.trim().to_string(),
                    is_test,
                    provenance: Provenance::AstOnly,
                });
            }
        }
    }

    refs.sort_by(|a, b| a.file.cmp(&b.file).then_with(|| a.line.cmp(&b.line)));
    refs
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_exact_identifier_column_on_line() {
        let src = "pub fn pack_with_budget(x: usize) {}\n";
        assert_eq!(find_ident_column_zero(src, 1, "pack_with_budget"), Some(7));
    }

    #[test]
    fn reads_lsp_framed_message() {
        let body = r#"{"jsonrpc":"2.0","id":1,"result":{}}"#;
        let wire = format!("Content-Length: {}\r\n\r\n{}", body.len(), body);
        let mut cursor = std::io::Cursor::new(wire.into_bytes());
        let parsed = read_lsp_message(&mut cursor).unwrap().unwrap();
        assert_eq!(parsed.get("id").and_then(Value::as_u64), Some(1));
    }

    #[test]
    fn validates_lsp_references_response_distinguishes_empty_from_error() {
        // Verified empty array and explicit null result both succeed as empty.
        assert!(
            parse_lsp_references_response(&json!({"id": 1, "result": []}))
                .unwrap()
                .is_empty()
        );
        assert!(
            parse_lsp_references_response(&json!({"id": 1, "result": null}))
                .unwrap()
                .is_empty()
        );
        // LSP error object must fail closed instead of returning empty `lsp_resolved`.
        let err = parse_lsp_references_response(
            &json!({"id": 1, "error": {"code": -32603, "message": "internal error"}}),
        )
        .unwrap_err();
        assert!(err.contains("rust-analyzer references error"));
        // Missing result field must also fail closed.
        assert!(parse_lsp_references_response(&json!({"id": 1})).is_err());
    }

    #[test]
    fn refresh_workspace_error_flags_warning_and_clears_on_ok() {
        let mut err = None;
        refresh_workspace_error(
            &json!({
                "method": "experimental/serverStatus",
                "params": {
                    "health": "warning",
                    "quiescent": true,
                    "message": "sysroot is missing a `core` library, try running `rustup component add rust-src`"
                }
            }),
            &mut err,
        );
        let msg = err
            .as_deref()
            .expect("warning should record workspace error");
        assert!(msg.starts_with(WORKSPACE_UNRESOLVED));
        assert!(msg.contains("rust-analyzer workspace warning:"));
        assert!(msg.contains("rust-src"));

        refresh_workspace_error(
            &json!({
                "method": "experimental/serverStatus",
                "params": { "health": "ok", "quiescent": true }
            }),
            &mut err,
        );
        assert!(err.is_none());
    }

    #[test]
    fn one_shot_lsp_state_requires_quiescence_and_no_active_progress() {
        let mut state = OneShotLspState::default();
        // Server starts indexing: must not accept partial non-empty responses early.
        state.observe(&json!({
            "method": "experimental/serverStatus",
            "params": { "health": "ok", "quiescent": false }
        }));
        assert!(!state.is_ready_for_results());

        state.observe(&json!({
            "method": "$/progress",
            "params": { "token": "indexing", "value": { "kind": "begin" } }
        }));
        state.observe(&json!({
            "method": "experimental/serverStatus",
            "params": { "health": "ok", "quiescent": true }
        }));
        // Still has active progress token -> not ready yet.
        assert!(!state.is_ready_for_results());

        state.observe(&json!({
            "method": "$/progress",
            "params": { "token": "indexing", "value": { "kind": "end" } }
        }));
        assert!(state.is_ready_for_results());

        // Degraded health immediately marks state not ready.
        state.observe(&json!({
            "method": "experimental/serverStatus",
            "params": { "health": "warning", "quiescent": true, "message": "sysroot error" }
        }));
        assert!(!state.is_ready_for_results());
    }
}
