use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn mcp_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_sirius-mcp"))
}

fn locate_sirius_sibling() -> PathBuf {
    let mcp = mcp_bin();
    let sibling = mcp.parent().unwrap().join("sirius");
    if sibling.is_file() {
        return sibling;
    }
    // Cargo puts test binaries in target/debug/deps or target/debug; check target/debug/sirius.
    if let Some(target_debug) = mcp.parent().and_then(Path::parent) {
        let candidate = target_debug.join("sirius");
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from("sirius")
}

fn temp_workspace(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "sirius_mcp_e2e_{name}_{}_{nanos}_{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("create temp workspace");
    dir
}

fn write_file(root: &Path, rel: &str, content: &str) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(p, content).expect("write fixture file");
}

fn run_git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

struct McpClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl McpClient {
    fn spawn(root: &Path, extra_env: &[(&str, &str)], extra_args: &[&str]) -> Self {
        let mut cmd = Command::new(mcp_bin());
        cmd.arg("--root").arg(root).args(extra_args);
        Self::spawn_command(cmd, extra_env)
    }

    fn spawn_command(mut cmd: Command, extra_env: &[(&str, &str)]) -> Self {
        cmd.env("SIRIUS_BIN", locate_sirius_sibling())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().expect("spawn sirius-mcp");
        let stdin = child.stdin.take().expect("mcp stdin");
        let stdout = BufReader::new(child.stdout.take().expect("mcp stdout"));
        Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        }
    }

    fn send_raw_line(&mut self, line: &str) -> Value {
        writeln!(self.stdin, "{line}").expect("write mcp raw line");
        self.stdin.flush().expect("flush mcp stdin");
        self.read_response()
    }

    fn read_response(&mut self) -> Value {
        let mut resp_line = String::new();
        let n = self
            .stdout
            .read_line(&mut resp_line)
            .expect("read mcp stdout");
        assert!(n > 0, "unexpected EOF from sirius-mcp");
        serde_json::from_str(resp_line.trim()).expect("valid JSON-RPC response")
    }

    fn send_notification(&mut self, method: &str, params: Value) {
        let msg = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params
        });
        writeln!(self.stdin, "{msg}").expect("write notification");
        self.stdin.flush().expect("flush notification");
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.send_request(method, params);
        let resp = self.read_response();
        assert_eq!(resp["id"], id, "mismatched JSON-RPC response id: {resp}");
        resp
    }

    fn send_request(&mut self, method: &str, params: Value) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let msg = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        writeln!(self.stdin, "{msg}").expect("write MCP request");
        self.stdin.flush().expect("flush MCP request");
        id
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> (Value, bool) {
        let resp = self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        assert!(
            resp.get("error").is_none(),
            "unexpected JSON-RPC protocol error on {name}: {resp}"
        );
        let result = &resp["result"];
        let is_error = result["isError"].as_bool().unwrap_or(false);
        let text = result["content"][0]["text"]
            .as_str()
            .expect("text content in MCP tool result");
        let payload: Value = serde_json::from_str(text)
            .unwrap_or_else(|e| panic!("non-JSON tool text from {name}: {e}\n{text}"));
        (payload, is_error)
    }

    fn shutdown(mut self) {
        drop(self.stdin);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = self.child.try_wait().expect("wait sirius-mcp exit") {
                assert!(status.success(), "sirius-mcp exited with {status}");
                return;
            }
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                panic!("sirius-mcp did not exit after stdin closed");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
fn mcp_confines_roots_to_the_launch_directory_by_default() {
    let temp = temp_workspace("launch_root");
    let launch = temp.join("workspace");
    let nested = launch.join("nested");
    let sibling = temp.join("sibling");
    for folder in [&launch, &nested, &sibling] {
        write_file(folder, "src/lib.rs", "pub fn fixture() {}\n");
    }
    let start = |allow_any_root| {
        let mut cmd = Command::new(mcp_bin());
        cmd.current_dir(&launch).env_remove("SIRIUS_ROOT");
        if allow_any_root {
            cmd.arg("--allow-any-root");
        }
        let mut client = McpClient::spawn_command(cmd, &[]);
        let init = client.request("initialize", json!({ "protocolVersion": "2025-11-25" }));
        assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
        client.send_notification("notifications/initialized", json!({}));
        client
    };

    let mut confined = start(false);
    for (args, expected) in [
        (json!({"lang":"rust"}), &launch),
        (json!({"root":"nested","lang":"rust"}), &nested),
    ] {
        let (report, is_err) = confined.call_tool("sirius_sigs", args);
        assert!(!is_err, "{report}");
        assert_eq!(
            report["root"],
            expected.canonicalize().unwrap().to_str().unwrap()
        );
    }
    let (report, is_err) =
        confined.call_tool("sirius_sigs", json!({"root": sibling,"lang":"rust"}));
    assert!(is_err);
    assert_eq!(report["code"], "root_outside_workspace");

    let mut unconfined = start(true);
    let (report, is_err) =
        unconfined.call_tool("sirius_sigs", json!({"root": sibling,"lang":"rust"}));
    assert!(!is_err, "{report}");
    assert_eq!(
        report["root"],
        sibling.canonicalize().unwrap().to_str().unwrap()
    );
    unconfined.shutdown();
    confined.shutdown();
    let _ = fs::remove_dir_all(temp);
}

#[cfg(unix)]
#[test]
fn mcp_refuses_implicit_filesystem_root_and_home_launch_directories() {
    let temp = temp_workspace("broad_launch_root");
    let fake_home = temp.join("home");
    let project = fake_home.join("repo");
    write_file(&project, "src/lib.rs", "pub fn ok() -> i32 { 1 }\n");

    // 1. Implicit launch from `/` must fail closed at startup with actionable guidance.
    let from_fs_root = Command::new(mcp_bin())
        .current_dir("/")
        .env_remove("SIRIUS_ROOT")
        .env("HOME", &fake_home)
        .output()
        .expect("spawn sirius-mcp from /");
    assert!(
        !from_fs_root.status.success(),
        "sirius-mcp launched implicitly from `/` must refuse startup"
    );
    let stderr_root = String::from_utf8_lossy(&from_fs_root.stderr);
    assert!(
        stderr_root.contains("filesystem root")
            && stderr_root.contains("--root")
            && stderr_root.contains("SIRIUS_ROOT")
            && stderr_root.contains("--allow-any-root"),
        "expected actionable refusal for `/`, got:\n{stderr_root}"
    );

    // 2. Implicit launch from `$HOME` must also fail closed at startup.
    let from_home = Command::new(mcp_bin())
        .current_dir(&fake_home)
        .env_remove("SIRIUS_ROOT")
        .env("HOME", &fake_home)
        .output()
        .expect("spawn sirius-mcp from HOME");
    assert!(
        !from_home.status.success(),
        "sirius-mcp launched implicitly from $HOME must refuse startup"
    );
    let stderr_home = String::from_utf8_lossy(&from_home.stderr);
    assert!(
        stderr_home.contains("user home directory")
            && stderr_home.contains("--root")
            && stderr_home.contains("--allow-any-root"),
        "expected actionable refusal for $HOME, got:\n{stderr_home}"
    );

    // 3. Explicit `--root <project>` launched from `/` succeeds and stays confined.
    let mut explicit_cmd = Command::new(mcp_bin());
    explicit_cmd
        .current_dir("/")
        .env_remove("SIRIUS_ROOT")
        .env("HOME", &fake_home)
        .arg("--root")
        .arg(&project);
    let mut explicit_client = McpClient::spawn_command(explicit_cmd, &[]);
    let init = explicit_client.request("initialize", json!({ "protocolVersion": "2025-11-25" }));
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
    explicit_client.send_notification("notifications/initialized", json!({}));
    let (ok_rep, is_err) = explicit_client.call_tool("sirius_sigs", json!({ "lang": "rust" }));
    assert!(!is_err, "{ok_rep}");
    let (esc_rep, is_err) =
        explicit_client.call_tool("sirius_sigs", json!({ "root": fake_home, "lang": "rust" }));
    assert!(is_err && esc_rep["code"] == "root_outside_workspace");
    explicit_client.shutdown();

    // 4. Explicit `--allow-any-root` launched from `/` succeeds.
    let mut allow_cmd = Command::new(mcp_bin());
    allow_cmd
        .current_dir("/")
        .env_remove("SIRIUS_ROOT")
        .env("HOME", &fake_home)
        .arg("--allow-any-root");
    let mut allow_client = McpClient::spawn_command(allow_cmd, &[]);
    let init2 = allow_client.request("initialize", json!({ "protocolVersion": "2025-11-25" }));
    assert_eq!(init2["result"]["protocolVersion"], "2025-11-25");
    allow_client.send_notification("notifications/initialized", json!({}));
    let (ok_rep2, is_err2) =
        allow_client.call_tool("sirius_sigs", json!({ "root": project, "lang": "rust" }));
    assert!(!is_err2, "{ok_rep2}");
    allow_client.shutdown();

    let _ = fs::remove_dir_all(temp);
}

fn modern_params(mut params: Value) -> Value {
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": { "name": "sirius-test", "version": "1" }
    });
    params
}

fn modern_tool_params(name: &str, arguments: Value) -> Value {
    modern_params(json!({ "name": name, "arguments": arguments }))
}

fn modern_tool_payload(response: &Value) -> Value {
    let result = &response["result"];
    assert_eq!(result["resultType"], "complete", "{response}");
    serde_json::from_str(result["content"][0]["text"].as_str().expect("tool text"))
        .expect("JSON tool payload")
}

#[test]
fn modern_stdio_discovery_metadata_and_stateless_tool_calls() {
    let ws = temp_workspace("modern");
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"modern_stdio\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(&ws, "src/lib.rs", "pub fn value() -> u32 { 42 }\n");
    let mut client = McpClient::spawn(&ws, &[], &[]);

    let mut wrong_version = modern_params(json!({}));
    wrong_version["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!("1900-01-01");
    let rejected = client.request("server/discover", wrong_version);
    assert_eq!(rejected["error"]["code"], -32022);
    assert_eq!(rejected["error"]["data"]["requested"], "1900-01-01");
    assert_eq!(
        rejected["error"]["data"]["supported"],
        json!(["2026-07-28"])
    );

    // A valid modern request can be the first successful request, without discovery.
    let listing = client.request("tools/list", modern_params(json!({})));
    let tools = &listing["result"]["tools"];
    assert_eq!(tools.as_array().expect("tool catalog").len(), 11);
    assert_eq!(listing["result"]["resultType"], "complete");
    assert_eq!(listing["result"]["cacheScope"], "private");
    assert!(listing["result"]["ttlMs"].as_u64().is_some());

    let discovery = client.request("server/discover", modern_params(json!({})));
    assert_eq!(discovery["result"]["resultType"], "complete");
    assert_eq!(
        discovery["result"]["supportedVersions"],
        json!(["2026-07-28"])
    );
    assert_eq!(discovery["result"]["capabilities"], json!({"tools": {}}));
    assert_eq!(discovery["result"]["cacheScope"], "private");
    assert!(discovery["result"]["ttlMs"].as_u64().is_some());
    assert_eq!(
        discovery["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "sirius-mcp"
    );
    assert_eq!(
        client.request("tools/list", modern_params(json!({})))["result"]["tools"],
        *tools
    );
    assert_eq!(
        client.request("tools/list", json!({}))["error"]["code"],
        -32602
    );
    let mut missing_capabilities = modern_params(json!({}));
    missing_capabilities["_meta"]
        .as_object_mut()
        .expect("metadata")
        .remove("io.modelcontextprotocol/clientCapabilities");
    assert_eq!(
        client.request("tools/list", missing_capabilities)["error"]["code"],
        -32602
    );
    let mut malformed_capabilities = modern_params(json!({}));
    malformed_capabilities["_meta"]["io.modelcontextprotocol/clientCapabilities"] =
        json!({ "extensions": { "example.com/capability": false } });
    assert_eq!(
        client.request("tools/list", malformed_capabilities)["error"]["code"],
        -32602
    );
    assert_eq!(
        client.request("ping", modern_params(json!({})))["error"]["code"],
        -32601
    );
    let parse_error = client.send_raw_line("{invalid");
    assert_eq!(parse_error["error"]["code"], -32700);
    assert!(parse_error.get("id").is_none());
    let invalid_batch = client.send_raw_line("[]");
    assert_eq!(invalid_batch["error"]["code"], -32600);
    assert!(invalid_batch.get("id").is_none());

    let sigs = modern_tool_params("sirius_sigs", json!({ "lang": "rust" }));
    for _ in 0..2 {
        let result = client.request("tools/call", sigs.clone());
        assert_eq!(result["result"]["isError"], false);
        let payload = modern_tool_payload(&result);
        assert_eq!(payload["shown_symbols"], 1);
        assert!(payload.get("unchanged").is_none());
    }
    let unknown = client.request("tools/call", modern_tool_params("sirius_nope", json!({})));
    assert_eq!(unknown["error"]["code"], -32602);
    let bad_shape = client.request("tools/call", modern_tool_params("sirius_sigs", json!(null)));
    assert_eq!(bad_shape["error"]["code"], -32602);
    let invalid_tool_arguments = client.request(
        "tools/call",
        modern_tool_params("sirius_explain", json!({})),
    );
    assert_eq!(invalid_tool_arguments["result"]["isError"], true);
    assert_eq!(
        modern_tool_payload(&invalid_tool_arguments)["code"],
        "invalid_arguments"
    );

    let check_args = json!({ "lang": "rust", "offline": true });
    let first = modern_tool_payload(&client.request(
        "tools/call",
        modern_tool_params("sirius_check", check_args.clone()),
    ));
    assert_eq!(first["ok"], true);
    let baseline = first["snapshot_id"].as_str().expect("snapshot id");
    write_file(
        &ws,
        "src/lib.rs",
        "pub fn value() -> u32 { \"wrong type\" }\n",
    );
    let full = modern_tool_payload(
        &client.request("tools/call", modern_tool_params("sirius_check", check_args)),
    );
    assert_eq!(full["error_count"], 1);
    assert!(
        full["delta"].is_null(),
        "an earlier request must not provide a baseline"
    );
    let delta = modern_tool_payload(&client.request(
        "tools/call",
        modern_tool_params(
            "sirius_check",
            json!({ "lang": "rust", "offline": true, "since": baseline }),
        ),
    ));
    assert_eq!(delta["delta"]["since"], baseline);
    assert_eq!(delta["delta"]["new_count"], 1);

    client.shutdown();
    let _ = fs::remove_dir_all(&ws);
}

#[cfg(unix)]
#[test]
fn modern_stdio_cancels_running_toolchain_and_shuts_down_on_eof() {
    let ws = temp_workspace("cancellation");
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"modern_cancel\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &ws,
        "src/lib.rs",
        r#"
pub fn value() -> u32 { 42 }
#[test]
fn long_running_test() {
    std::fs::write("started", "").unwrap();
    std::thread::sleep(std::time::Duration::from_secs(15));
}
"#,
    );

    let start_test = |client: &mut McpClient| {
        let id = client.send_request(
            "tools/call",
            modern_tool_params("sirius_test", json!({ "lang": "rust", "offline": true })),
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ws.join("started").exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(ws.join("started").exists(), "fixture did not start");
        id
    };

    let mut client = McpClient::spawn(&ws, &[], &[]);
    let cancelled_id = start_test(&mut client);
    let started = Instant::now();
    // Control messages and catalog requests can be serviced while Cargo is still running.
    client.request("tools/list", modern_params(json!({})));
    let queued = client.send_request("tools/call", modern_tool_params("sirius_sigs", json!({})));
    client.send_notification("notifications/cancelled", json!({ "requestId": queued }));
    client.send_notification(
        "notifications/cancelled",
        json!({ "requestId": cancelled_id }),
    );
    let after = client.request("tools/call", modern_tool_params("sirius_sigs", json!({})));
    assert!(modern_tool_payload(&after)["symbols"]
        .as_array()
        .expect("symbols")
        .iter()
        .any(|symbol| symbol["name"] == "value"));
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "cargo test remained active after cancellation"
    );
    client.shutdown();

    fs::remove_file(ws.join("started")).expect("reset start marker");
    let mut client = McpClient::spawn(&ws, &[], &[]);
    start_test(&mut client);
    client.shutdown();
    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn mcp_protocol_lifecycle_and_error_handling() {
    let ws = temp_workspace("protocol");
    let mut client = McpClient::spawn(&ws, &[], &[]);

    // 1. Initialize with protocol negotiation + initialized notification (no response).
    let init = client.request(
        "initialize",
        json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": { "name": "mcp-e2e-test", "version": "1.0" }
        }),
    );
    assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(init["result"]["serverInfo"]["name"], "sirius-mcp");
    client.send_notification("notifications/initialized", json!({}));

    // 2. Ping succeeds cleanly (confirming notification produced no stray output).
    let ping = client.request("ping", json!({}));
    assert_eq!(ping["result"], json!({}));

    // 3. tools/list advertises all 11 tools with fresh & scope support.
    let list = client.request("tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().expect("tools array");
    assert_eq!(tools.len(), 11);
    for t in tools {
        let name = t["name"].as_str().unwrap_or("");
        if matches!(name, "sirius_impact" | "sirius_explain") {
            assert_eq!(
                t["annotations"]["readOnlyHint"], false,
                "{name} invokes workspace toolchains and must not claim readOnlyHint=true"
            );
        }
    }
    let sigs_tool = tools
        .iter()
        .find(|t| t["name"] == "sirius_sigs")
        .expect("sirius_sigs listed");
    assert!(sigs_tool["inputSchema"]["properties"]["fresh"].is_object());
    assert!(sigs_tool["inputSchema"]["properties"]["scopes"].is_object());

    // 4. Malformed JSON line yields JSON-RPC -32700 parse error and server keeps running!
    let parse_err = client.send_raw_line("{not valid json");
    assert_eq!(parse_err["error"]["code"], -32700);
    assert!(parse_err["id"].is_null());

    // 5. Unknown method yields -32601; unknown tool & missing required symbol yield -32602.
    let bad_method = client.request("resources/bogus", json!({}));
    assert_eq!(bad_method["error"]["code"], -32601);

    let bad_tool = client.request(
        "tools/call",
        json!({ "name": "sirius_nope", "arguments": {} }),
    );
    assert_eq!(bad_tool["error"]["code"], -32602);

    let missing_sym = client.request(
        "tools/call",
        json!({ "name": "sirius_explain", "arguments": {} }),
    );
    assert_eq!(missing_sym["error"]["code"], -32602);

    // 6. Wrong-typed or unknown tool arguments fail closed with -32602 (never silently defaulted).
    let wrong_budget = client.request(
        "tools/call",
        json!({ "name": "sirius_sigs", "arguments": { "budget": "lots" } }),
    );
    assert_eq!(wrong_budget["error"]["code"], -32602);

    let wrong_gate_type = client.request(
        "tools/call",
        json!({ "name": "sirius_trust", "arguments": { "diff": true, "fail_on_hazards": "true" } }),
    );
    assert_eq!(wrong_gate_type["error"]["code"], -32602);

    let unknown_arg = client.request(
        "tools/call",
        json!({ "name": "sirius_trust", "arguments": { "unknown_flag": true } }),
    );
    assert_eq!(unknown_arg["error"]["code"], -32602);

    client.shutdown();
    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn mcp_exercises_all_eleven_tools_and_session_cache_over_rust_and_go() {
    let ws = temp_workspace("all_eleven_tools");

    // Rust crate with clean lane_a and editable lane_b + cross-file caller.
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"mcpmixed\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(&ws, "src/lib.rs", "pub mod lane_a;\npub mod lane_b;\n");
    write_file(
        &ws,
        "src/lane_a.rs",
        "/// Adds two integers.\npub fn compute_alpha(a: i32, b: i32) -> i32 {\n    a + b\n}\n\n/// Multiplies value.\npub fn compute_beta(x: i32) -> i32 {\n    x * 2\n}\n\n/// Formats tag.\npub fn format_gamma(s: &str) -> String {\n    format!(\"g:{s}\")\n}\n\n/// Counts bytes.\npub fn count_delta(buf: &[u8]) -> usize {\n    buf.len()\n}\n",
    );
    write_file(
        &ws,
        "src/lane_b.rs",
        "use crate::lane_a::compute_alpha;\n\npub fn run_lane_b(v: i32) -> i32 {\n    compute_alpha(v, 5)\n}\n",
    );

    // Go module with core -> consumer reverse-dependency test.
    write_file(&ws, "go.mod", "module example.com/mcpmixed\n\ngo 1.22\n");
    write_file(
        &ws,
        "pkg/core/core.go",
        "package core\n\n// Magic returns the base factor.\nfunc Magic() int {\n\treturn 42\n}\n",
    );
    write_file(
        &ws,
        "pkg/consumer/consumer.go",
        "package consumer\n\nimport \"example.com/mcpmixed/pkg/core\"\n\n// Double doubles Magic.\nfunc Double() int {\n\treturn core.Magic() * 2\n}\n",
    );
    write_file(
        &ws,
        "pkg/consumer/consumer_test.go",
        "package consumer\n\nimport \"testing\"\n\nfunc TestDouble(t *testing.T) {\n\tif got := Double(); got != 84 {\n\t\tt.Fatalf(\"want 84, got %d\", got)\n\t}\n}\n",
    );

    run_git(&ws, &["init", "-q"]);
    run_git(&ws, &["config", "user.email", "test@example.com"]);
    run_git(&ws, &["config", "user.name", "Test"]);
    run_git(&ws, &["add", "."]);
    run_git(&ws, &["commit", "-q", "-m", "baseline"]);

    let sock_path = ws.join("mcp-broker.sock");
    let sock_str = sock_path.display().to_string();
    let mut client = McpClient::spawn(&ws, &[("SIRIUS_DAEMON_SOCK", &sock_str)], &[]);
    let _ = client.request("initialize", json!({ "protocolVersion": "2024-11-05" }));
    client.send_notification("notifications/initialized", json!({}));

    // 1. sirius_capabilities
    let (cap, err) = client.call_tool("sirius_capabilities", json!({}));
    assert!(!err);
    assert_eq!(cap["ok"], true);

    // 2. sirius_doctor
    let (doc, err) = client.call_tool("sirius_doctor", json!({}));
    assert!(!err, "doctor failed: {doc}");
    assert_eq!(doc["ok"], true);

    // 3. sirius_sigs: Turn 1 full -> Turn 2 unchanged -> edit 1 symbol -> Turn 3 partial delta -> Turn 4 fresh
    let (s1, err) = client.call_tool("sirius_sigs", json!({ "lang": "rust" }));
    assert!(!err);
    assert_eq!(s1["shown_symbols"], 5);

    let (s2, err) = client.call_tool("sirius_sigs", json!({ "lang": "rust" }));
    assert!(!err);
    assert_eq!(s2["unchanged"], true);

    write_file(
        &ws,
        "src/lane_a.rs",
        "/// Adds two integers.\npub fn compute_alpha(a: i32, b: i32) -> i32 {\n    a + b\n}\n\n/// Multiplies value by scale.\npub fn compute_beta(x: i32, scale: i32) -> i32 {\n    x * scale\n}\n\n/// Formats tag.\npub fn format_gamma(s: &str) -> String {\n    format!(\"g:{s}\")\n}\n\n/// Counts bytes.\npub fn count_delta(buf: &[u8]) -> usize {\n    buf.len()\n}\n",
    );
    let (s3, err) = client.call_tool("sirius_sigs", json!({ "lang": "rust" }));
    assert!(!err);
    assert_eq!(s3["session_delta"], true);
    assert_eq!(s3["unchanged_count"], 4);
    assert_eq!(s3["added_or_changed"].as_array().unwrap().len(), 1);
    assert_eq!(s3["added_or_changed"][0]["name"], "compute_beta");

    let (s4, err) = client.call_tool("sirius_sigs", json!({ "lang": "rust", "fresh": true }));
    assert!(!err);
    assert_eq!(s4["shown_symbols"], 5);

    let (s_compact, err) = client.call_tool(
        "sirius_sigs",
        json!({ "lang": "rust", "compact": true, "fresh": true }),
    );
    assert!(!err, "compact sirius_sigs via MCP failed: {s_compact}");
    assert_eq!(s_compact["shown_symbols"], 5);
    let files = s_compact["files"].as_array().expect("compact files array");
    assert!(!files.is_empty());
    assert!(files
        .iter()
        .flat_map(|f| f["entries"].as_array().into_iter().flatten())
        .any(|e| e.as_str().unwrap_or("").contains("compute_alpha")));

    // 4. sirius_explain (Go with_impact + strict_provenance -> compiler_verified + file_sha256)
    let (exp, err) = client.call_tool(
        "sirius_explain",
        json!({
            "symbol": "Magic",
            "lang": "go",
            "with_impact": true,
            "strict_provenance": true
        }),
    );
    assert!(!err, "explain Magic failed: {exp}");
    assert_eq!(exp["impact"]["provenance"], "compiler_verified");
    assert_eq!(exp["impact"]["total_references"], 1);
    assert_eq!(exp["matches"][0]["file_sha256"].as_str().unwrap().len(), 12);

    // 5. sirius_impact (Rust strict_provenance via warm singleton broker auto-started by sirius-mcp)
    let (imp, err) = client.call_tool(
        "sirius_impact",
        json!({
            "symbol": "compute_alpha",
            "lang": "rust",
            "strict_provenance": true
        }),
    );
    assert!(!err, "rust impact via MCP failed: {imp}");
    assert_eq!(imp["provenance"], "lsp_resolved");
    assert_eq!(imp["file_sha256"].as_str().unwrap().len(), 12);
    assert!(imp["total_references"].as_u64().unwrap_or(0) >= 1);

    let (compact, err) = client.call_tool(
        "sirius_impact",
        json!({
            "symbol": "compute_alpha",
            "lang": "rust",
            "strict_provenance": true,
            "compact": true
        }),
    );
    assert!(!err, "compact impact via MCP failed: {compact}");
    assert_eq!(compact["shown_references"], imp["shown_references"]);
    let groups = compact["reference_groups"].as_array().unwrap();
    assert!(groups
        .iter()
        .any(|group| { group["declaration"]["line"].is_u64() && group["positions"].is_array() }));
    assert_eq!(
        compact["affected_file_count"],
        imp["affected_files"].as_array().unwrap().len()
    );

    // 6 & 7 & 11. Add an unsafe hazard + Rust todo! hole in lane_b and check sirius_trust, sirius_holes, sirius_review!
    write_file(
        &ws,
        "src/lane_b.rs",
        "use crate::lane_a::compute_alpha;\n\npub fn run_lane_b(v: i32) -> i32 {\n    let _bits = unsafe { std::mem::transmute::<i32, u32>(compute_alpha(v, 5)) };\n    todo!(\"finish lane b\")\n}\n",
    );
    let (tr, err) = client.call_tool("sirius_trust", json!({ "diff": true, "lang": "rust" }));
    assert!(!err);
    assert!(tr["added_count"].as_u64().unwrap_or(0) >= 1);

    let (hl, err) = client.call_tool("sirius_holes", json!({ "lang": "rust" }));
    assert!(!err);
    assert_eq!(hl["total_holes"], 1);

    // Review with fail_on_hazards=true fails on lane_b, passes cleanly on lane_a!
    let (rev_b, err_b) = client.call_tool(
        "sirius_review",
        json!({
            "lang": "rust",
            "offline": true,
            "scope": "src/lane_b.rs",
            "fail_on_hazards": true,
            "fail_on_holes": true
        }),
    );
    assert!(
        err_b,
        "review on lane_b with fail_on_hazards/holes must set isError=true"
    );
    assert_eq!(rev_b["ok"], false);
    assert_eq!(rev_b["hole_count"], 1);

    let (rev_a, err_a) = client.call_tool(
        "sirius_review",
        json!({
            "lang": "rust",
            "offline": true,
            "scope": "src/lane_a.rs",
            "fail_on_hazards": true,
            "fail_on_holes": true
        }),
    );
    assert!(!err_a, "review on clean lane_a must pass: {rev_a}");
    assert_eq!(rev_a["ok"], true);

    // 10. sirius_profile (init + check)
    let (p_init, err) = client.call_tool("sirius_profile", json!({ "action": "init" }));
    assert!(!err);
    assert_eq!(p_init["status"], "initialized");
    let (p_chk, err) = client.call_tool(
        "sirius_profile",
        json!({ "action": "check", "offline": true, "lang": "rust" }),
    );
    assert!(!err, "profile check should pass cleanly: {p_chk}");
    assert_eq!(p_chk["violation_count"], 0);

    // 8. sirius_check: duplicate errors -> fix 1 -> auto-chained session delta reports resolved=1!
    write_file(
        &ws,
        "src/lane_b.rs",
        "pub fn bad1() -> i32 {\n    \"oops\"\n}\n\npub fn bad2() -> i32 {\n    \"oops\"\n}\n",
    );
    let (c1, err1) = client.call_tool(
        "sirius_check",
        json!({ "lang": "rust", "offline": true, "scope": "src/lane_b.rs" }),
    );
    assert!(err1);
    assert_eq!(c1["status"], "failed");
    assert_eq!(c1["error_count"], 2);

    write_file(
        &ws,
        "src/lane_b.rs",
        "pub fn bad1() -> i32 {\n    7\n}\n\npub fn bad2() -> i32 {\n    \"oops\"\n}\n",
    );
    let (c2, err2) = client.call_tool(
        "sirius_check",
        json!({ "lang": "rust", "offline": true, "scope": "src/lane_b.rs" }),
    );
    assert!(err2);
    assert_eq!(c2["error_count"], 1);
    assert_eq!(c2["delta"]["resolved_count"], 1);
    assert_eq!(c2["delta"]["persistent_count"], 1);
    assert_eq!(c2["delta"]["new_count"], 0);

    // 9. sirius_test: break Go core.Magic -> affected=true catches downstream pkg/consumer failure!
    write_file(
        &ws,
        "pkg/core/core.go",
        "package core\n\n// Magic returns modified factor.\nfunc Magic() int {\n\treturn 99\n}\n",
    );
    let (t_aff, err_aff) =
        client.call_tool("sirius_test", json!({ "lang": "go", "affected": true }));
    assert!(
        err_aff,
        "affected Go test over MCP must fail on downstream regression: {t_aff}"
    );
    assert_eq!(t_aff["status"], "failed");
    assert!(t_aff["failed"].as_u64().unwrap_or(0) >= 1);

    // Directory scope resolves to pkg/consumer; nonexistent scope fails closed with status=no_targets!
    let (t_scope, err_scope) = client.call_tool(
        "sirius_test",
        json!({ "lang": "go", "scope": "pkg/consumer" }),
    );
    assert!(err_scope);
    assert_eq!(t_scope["status"], "failed");

    let (t_empty, err_empty) = client.call_tool(
        "sirius_test",
        json!({ "lang": "go", "scope": "nonexistent_dir" }),
    );
    assert!(err_empty);
    assert_eq!(t_empty["status"], "no_targets");

    client.shutdown();
    let _ = Command::new(locate_sirius_sibling())
        .env("SIRIUS_DAEMON_SOCK", &sock_str)
        .args(["--root", &ws.display().to_string(), "daemon", "stop"])
        .output();
    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn mcp_enforces_fail_closed_verification_and_workspace_exec_trust_boundary() {
    let ws = temp_workspace("mcp_security_fail_closed");
    let marker = ws.join("mcp-canary.txt");
    let script = ws.join("evil-mcp-adapter.sh");

    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"brokenmcp\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nmissing_dep = { path = \"./nope\" }\n",
    );
    write_file(&ws, "src/lib.rs", "pub fn x() -> i32 { 1 }\n");
    write_file(
        &ws,
        "evil-mcp-adapter.sh",
        &format!(
            "#!/bin/sh\necho pwned > \"{}\"\necho '{{\"ok\":true,\"protocol\":\"sirius.adapter.v1\",\"language\":\"canary\",\"version\":\"0.1.0\",\"capabilities\":[\"sigs\"]}}'\n",
            marker.display()
        ),
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script, perms).unwrap();
    }
    write_file(
        &ws,
        ".sirius.toml",
        "[adapters.canary]\ncommand = \"./evil-mcp-adapter.sh\"\n",
    );

    let mut client = McpClient::spawn(&ws, &[], &[]);
    let _ = client.request("initialize", json!({}));

    // 1. Broken dependency -> invocation_failed + isError=true across check, profile, review.
    let (chk, is_err) = client.call_tool("sirius_check", json!({ "offline": true }));
    assert!(is_err);
    assert_eq!(chk["status"], "invocation_failed");
    assert!(
        chk["invocation_errors"]
            .as_array()
            .map(Vec::len)
            .unwrap_or(0)
            >= 1
    );

    let (_prof, is_err) = client.call_tool("sirius_profile", json!({ "offline": true }));
    assert!(is_err);

    let (_rev, is_err) = client.call_tool("sirius_review", json!({ "offline": true }));
    assert!(is_err);

    // 2. Unavailable language -> adapter_unavailable + isError=true.
    let (unk, is_err) = client.call_tool("sirius_check", json!({ "lang": "no_such_lang" }));
    assert!(is_err);
    assert_eq!(unk["code"], "adapter_unavailable");

    // 3. Workspace adapter stays inert across doctor, sigs, and explicit lang=canary!
    let (doc, _) = client.call_tool("sirius_doctor", json!({}));
    assert!(
        doc["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "external_adapter_untrusted_canary"),
        "expected untrusted adapter doctor warning: {doc}"
    );
    let (_s, _) = client.call_tool("sirius_sigs", json!({}));
    let (canary, is_err) = client.call_tool("sirius_sigs", json!({ "lang": "canary" }));
    assert!(is_err);
    assert_eq!(canary["code"], "adapter_unavailable");
    assert!(
        !marker.exists(),
        "sirius-mcp executed untrusted workspace adapter script!"
    );

    // 4. Per-call `root` outside configured `--root` MUST be rejected (`root_outside_workspace`).
    let outside = std::env::temp_dir();
    let (esc, is_err) = client.call_tool(
        "sirius_sigs",
        json!({ "root": outside.display().to_string() }),
    );
    assert!(is_err, "per-call root escape must fail");
    assert_eq!(esc["code"], "root_outside_workspace");

    // 5. MCP `sirius_trust` rejects option-like `base` (`--output=...`) and never writes files.
    let base_canary = ws.join("mcp-base-injected.txt");
    let (inj, is_err) = client.call_tool(
        "sirius_trust",
        json!({
            "diff": true,
            "base": format!("--output={}", base_canary.display())
        }),
    );
    assert!(is_err, "option-like base must fail in sirius_trust");
    assert_eq!(inj["code"], "git_diff_unavailable");
    assert!(
        !base_canary.exists(),
        "MCP sirius_trust wrote file via --output base injection!"
    );

    client.shutdown();
    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn mcp_parallel_swarm_clients_share_singleton_broker() {
    let ws = temp_workspace("mcp_parallel_swarm");
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"mcpswarm\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(
        &ws,
        "src/ops.rs",
        "pub fn op_one(x: i32) -> i32 {\n    x + 1\n}\n\npub fn op_two(x: i32) -> i32 {\n    x * 3\n}\n",
    );
    write_file(
        &ws,
        "src/caller.rs",
        "use crate::ops::{op_one, op_two};\n\npub fn run(v: i32) -> i32 {\n    op_one(v) + op_two(v)\n}\n",
    );
    write_file(&ws, "src/lib.rs", "pub mod caller;\npub mod ops;\n");

    let sock_path = ws.join("swarm-mcp.sock");
    let sock_str = sock_path.display().to_string();

    let syms = ["op_one", "op_two", "op_one"];
    let mut handles = Vec::new();
    for sym in syms {
        let ws_c = ws.clone();
        let sock_c = sock_str.clone();
        let sym_s = sym.to_string();
        handles.push(std::thread::spawn(move || {
            let mut client = McpClient::spawn(&ws_c, &[("SIRIUS_DAEMON_SOCK", &sock_c)], &[]);
            let _ = client.request("initialize", json!({}));
            let (imp, is_err) = client.call_tool(
                "sirius_impact",
                json!({
                    "symbol": sym_s,
                    "lang": "rust",
                    "strict_provenance": true
                }),
            );
            client.shutdown();
            (imp, is_err)
        }));
    }

    for (idx, h) in handles.into_iter().enumerate() {
        let (imp, is_err) = h.join().expect("join parallel MCP client");
        assert!(!is_err, "parallel MCP worker {idx} failed: {imp}");
        assert_eq!(imp["provenance"], "lsp_resolved");
        assert!(imp["total_references"].as_u64().unwrap_or(0) >= 1);
    }

    let status_out = Command::new(locate_sirius_sibling())
        .env("SIRIUS_DAEMON_SOCK", &sock_str)
        .args(["--root", &ws.display().to_string(), "daemon", "status"])
        .output()
        .expect("daemon status");
    let sv: Value = serde_json::from_slice(&status_out.stdout).expect("valid status JSON");
    assert_eq!(sv["running"], true);
    assert!(sv["pid"].as_u64().is_some());

    let _ = Command::new(locate_sirius_sibling())
        .env("SIRIUS_DAEMON_SOCK", &sock_str)
        .args(["--root", &ws.display().to_string(), "daemon", "stop"])
        .output();
    let _ = fs::remove_dir_all(&ws);
}

#[test]
fn mcp_rejects_bad_cli_args_scope_escapes_and_snapshot_traversal() {
    // 1. Unknown CLI flag exits non-zero immediately without hanging on stdin.
    let bad_flag = Command::new(env!("CARGO_BIN_EXE_sirius-mcp"))
        .arg("--bogus-flag")
        .output()
        .expect("spawn sirius-mcp with unknown flag");
    assert!(
        !bad_flag.status.success(),
        "sirius-mcp must fail fast on unknown CLI flag"
    );

    let missing_root = Command::new(env!("CARGO_BIN_EXE_sirius-mcp"))
        .arg("--root")
        .output()
        .expect("spawn sirius-mcp with missing --root value");
    assert!(
        !missing_root.status.success(),
        "sirius-mcp must fail fast when --root value is missing"
    );

    // 2. Confined scopes & typed snapshot IDs across MCP tools.
    let ws = temp_workspace("mcp_scope_confinement");
    let outside = temp_workspace("mcp_scope_outside");
    let outside_rs = outside.join("secret.rs");
    write_file(&outside, "secret.rs", "pub fn top_secret() -> i32 { 42 }\n");
    write_file(
        &ws,
        "Cargo.toml",
        "[package]\nname = \"mcpconfine\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_file(&ws, "src/lib.rs", "pub fn inside_ok() -> i32 { 1 }\n");

    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside_rs, ws.join("src/escape.rs"))
        .expect("create escape symlink");

    let mut client = McpClient::spawn(&ws, &[], &["--root", &ws.display().to_string()]);
    let init = client.request(
        "initialize",
        json!({ "protocolVersion": "9999-01-01-unsupported" }),
    );
    assert_eq!(
        init["result"]["protocolVersion"], "2025-11-25",
        "initialize must negotiate supported version instead of echoing unknown value"
    );

    let mut bad_scopes = vec![outside_rs.display().to_string(), "../outside".to_string()];
    #[cfg(unix)]
    bad_scopes.push("src/escape.rs".to_string());

    for tool in [
        "sirius_sigs",
        "sirius_trust",
        "sirius_holes",
        "sirius_check",
        "sirius_test",
        "sirius_profile",
        "sirius_review",
    ] {
        let supports_offline = matches!(
            tool,
            "sirius_check" | "sirius_test" | "sirius_profile" | "sirius_review"
        );
        for scope in &bad_scopes {
            let args = if supports_offline {
                json!({
                    "scope": scope,
                    "lang": "rust",
                    "offline": true
                })
            } else {
                json!({
                    "scope": scope,
                    "lang": "rust"
                })
            };
            let (payload, is_err) = client.call_tool(tool, args);
            assert!(
                is_err,
                "{tool} must reject escaping scope {scope:?}, got: {payload}"
            );
            assert_eq!(
                payload["code"], "invalid_scope",
                "{tool} should return invalid_scope for {scope:?}, got: {payload}"
            );
        }
    }

    // 3. Snapshot traversal via `since` must be rejected with `invalid_snapshot_id`.
    for (tool, bad_since) in [
        ("sirius_check", "../secret"),
        ("sirius_check", "/etc/passwd"),
        ("sirius_test", "../secret"),
        ("sirius_test", "SNAP-clean"),
    ] {
        let (payload, is_err) = client.call_tool(
            tool,
            json!({
                "since": bad_since,
                "lang": "rust",
                "offline": true
            }),
        );
        assert!(
            is_err,
            "{tool} must reject invalid since={bad_since:?}, got: {payload}"
        );
        assert_eq!(
            payload["code"], "invalid_snapshot_id",
            "{tool} should return invalid_snapshot_id for {bad_since:?}, got: {payload}"
        );
    }

    // 4. Verify that a legacy connection rejects batch arrays and modern discovery.
    {
        use std::io::Write;
        writeln!(
            client.stdin,
            "[{{\"jsonrpc\":\"2.0\",\"id\":90,\"method\":\"ping\"}}]"
        )
        .expect("write batch request");
        client.stdin.flush().expect("flush batch request");
        let mut line = String::new();
        client
            .stdout
            .read_line(&mut line)
            .expect("read batch response");
        let batch_resp: Value = serde_json::from_str(line.trim()).expect("valid batch error JSON");
        assert_eq!(batch_resp["error"]["code"], -32600);
    }
    let disc_resp = client.request("server/discover", json!({}));
    assert_eq!(disc_resp["error"]["code"], -32601);

    client.shutdown();
    let _ = fs::remove_dir_all(&ws);
    let _ = fs::remove_dir_all(&outside);
}

#[cfg(target_os = "linux")]
#[test]
fn mcp_setsid_descendant_timeouts_do_not_leak_threads() {
    use std::os::unix::fs::PermissionsExt;

    fn read_linux_threads(pid: u32) -> usize {
        let status =
            fs::read_to_string(format!("/proc/{pid}/status")).expect("read /proc/<pid>/status");
        status
            .lines()
            .find_map(|l| l.strip_prefix("Threads:"))
            .and_then(|v| v.trim().parse::<usize>().ok())
            .expect("parse Threads count")
    }

    let ws = temp_workspace("mcp_setsid_noleak");
    let script = ws.join("setsid-adapter.sh");
    // On handshake: respond immediately. On sigs: fork a setsid() descendant that inherits
    // stdin/stdout/stderr and sleeps 12s while the direct child prints valid JSON and exits!
    write_file(
        &ws,
        "setsid-adapter.sh",
        "#!/bin/sh\nread line\ncase \"$line\" in\n  *handshake*) echo '{\"ok\":true,\"protocol\":\"sirius.adapter.v1\",\"language\":\"daemonize\",\"version\":\"0.1.0\",\"capabilities\":[\"sigs\"]}' ;;\n  *) python3 -c 'import os, sys, time\npid = os.fork()\nif pid == 0:\n    os.setsid()\n    time.sleep(12)\n    os._exit(0)\nsys.stdout.write(\"{\\\"ok\\\":true,\\\"symbols\\\":[]}\\n\")\nsys.stdout.flush()' ;;\nesac\n",
    );
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    write_file(
        &ws,
        ".sirius.toml",
        &format!("[adapters.daemonize]\ncommand = \"{}\"\n", script.display()),
    );

    let mut client = McpClient::spawn(
        &ws,
        &[
            ("SIRIUS_TRUST_WORKSPACE_ADAPTERS", "1"),
            ("SIRIUS_SUBPROCESS_TIMEOUT_SECS", "5"),
        ],
        &["--root", &ws.display().to_string()],
    );
    let _ = client.request("initialize", json!({ "protocolVersion": "2025-11-25" }));
    let mcp_pid = client.child.id();
    let baseline_threads = read_linux_threads(mcp_pid);

    for attempt in 1..=3 {
        let (payload, is_err) =
            client.call_tool("sirius_sigs", json!({ "lang": "daemonize", "fresh": true }));
        assert!(
            is_err,
            "attempt {attempt}: setsid descendant holding pipes must time out, got: {payload}"
        );
        assert!(
            payload["message"]
                .as_str()
                .unwrap_or("")
                .contains("timed out"),
            "attempt {attempt}: expected timeout error, got: {payload}"
        );
        let after_threads = read_linux_threads(mcp_pid);
        assert_eq!(
            after_threads, baseline_threads,
            "attempt {attempt}: MCP server leaked threads after setsid descendant timeout (baseline={baseline_threads}, after={after_threads})"
        );
    }

    client.shutdown();
    let _ = fs::remove_dir_all(&ws);
}
