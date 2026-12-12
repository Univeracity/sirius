#![forbid(unsafe_code)]

mod wire;

use serde_json::{json, Value};
use sirius_core::engine::{
    parse_lang, CheckRequest, EngineError, ExplainRequest, HolesRequest, ImpactRequest,
    ProfileRequest, ReviewRequest, SessionContext, SigsRequest, SiriusEngine, TestRequest,
    TrustRequest, DEFAULT_CHECK_BUDGET, DEFAULT_EXPLAIN_BUDGET, DEFAULT_HOLES_BUDGET,
    DEFAULT_IMPACT_BUDGET, DEFAULT_PROFILE_BUDGET, DEFAULT_SIGS_BUDGET, DEFAULT_TEST_BUDGET,
    DEFAULT_TRUST_BUDGET,
};
use sirius_core::protocol::{Language, PROTOCOL_VERSION, TOOL_VERSION};
use sirius_go::GoAdapter;
use sirius_rust::RustAdapter;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

fn build_engine() -> SiriusEngine {
    SiriusEngine::new(vec![Box::new(RustAdapter), Box::new(GoAdapter)])
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "sirius_capabilities",
            "description": "Advertise the sirius.code.v1 contract, supported languages, and available commands.",
            "annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false },
            "inputSchema": { "type": "object", "additionalProperties": false, "properties": {} }
        },
        {
            "name": "sirius_doctor",
            "description": "Read-only workspace and Rust+Go toolchain readiness check.",
            "annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false },
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "root": { "type": "string", "description": "Optional explicit workspace root path override" }
                }
            }
        },
        {
            "name": "sirius_sigs",
            "description": "Emit compact, token-budgeted API skeletons for Rust, Go, and configured external adapters with explainable omission traces.",
            "annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false },
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "root": { "type": "string", "description": "Optional explicit workspace root path override" },
                    "scope": { "type": "string", "description": "Optional workspace-relative path scope" },
                    "scopes": { "type": "array", "items": { "type": "string" }, "description": "Optional list of workspace-relative path scopes" },
                    "budget": { "type": "integer", "description": "Token budget (default 1500)" },
                    "lang": { "type": "string", "description": "Language filter (e.g. rust, go, or external adapter id)" },
                    "include_tests": { "type": "boolean" },
                    "compact": { "type": "boolean", "description": "Group signatures by file as compact lines to reduce token overhead" },
                    "fresh": { "type": "boolean", "description": "Bypass session unchanged-elision/delta cache for full output" }
                }
            }
        },
        {
            "name": "sirius_explain",
            "description": "Focused view of a symbol: full signature, members, doc first-line, file:line, file_sha256, and optional compiler/LSP caller impact in one call (note: with_impact=true runs rust-analyzer, go list -export, or external language adapters on the workspace).",
            "annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": true },
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["symbol"],
                "properties": {
                    "root": { "type": "string" },
                    "symbol": { "type": "string" },
                    "budget": { "type": "integer" },
                    "lang": { "type": "string", "description": "Language filter (e.g. rust, go, or external adapter id)" },
                    "include_tests": { "type": "boolean" },
                    "with_impact": { "type": "boolean", "description": "Attach compiler/LSP callers and affected tests for the top match" },
                    "strict_provenance": { "type": "boolean" },
                    "fresh": { "type": "boolean" }
                }
            }
        },
        {
            "name": "sirius_check",
            "description": "Run normalized compiler check with patches, auto-attached signatures, lane scope filtering, invocation failure classification, and --since snapshot deltas.",
            "annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false },
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "root": { "type": "string" },
                    "scope": { "type": "string", "description": "Optional workspace-relative lane/path prefix filter" },
                    "scopes": { "type": "array", "items": { "type": "string" } },
                    "package_only": { "type": "boolean", "description": "Resolve scope paths to Cargo/Go/adapter packages instead of running full workspace check" },
                    "package": { "type": "string", "description": "Explicit package name to check (-p)" },
                    "packages": { "type": "array", "items": { "type": "string" }, "description": "Explicit package names to check (-p)" },
                    "since": { "type": "string", "description": "Prior snapshot_id for causal delta" },
                    "budget": { "type": "integer" },
                    "lang": { "type": "string", "description": "Language filter (e.g. rust, go, or external adapter id)" },
                    "offline": { "type": "boolean" },
                    "fresh": { "type": "boolean" }
                }
            }
        },
        {
            "name": "sirius_impact",
            "description": "Cross-file/cross-package callers, references, file_sha256, and affected tests for a symbol (runs rust-analyzer, go list -export, or external language adapters on the workspace).",
            "annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": true },
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["symbol"],
                "properties": {
                    "root": { "type": "string" },
                    "symbol": { "type": "string" },
                    "budget": { "type": "integer" },
                    "lang": { "type": "string", "description": "Language filter (e.g. rust, go, or external adapter id)" },
                    "strict_provenance": { "type": "boolean" },
                    "compact": { "type": "boolean", "description": "Group reference positions by file and declaration" },
                    "fresh": { "type": "boolean" }
                }
            }
        },
        {
            "name": "sirius_trust",
            "description": "Unified authority & hazard ledger (unsafe, FFI, exec, net, fs, panics). Use diff=true to scope to added lines.",
            "annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false },
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "root": { "type": "string" },
                    "scope": { "type": "string" },
                    "scopes": { "type": "array", "items": { "type": "string" } },
                    "diff": { "type": "boolean" },
                    "base": { "type": "string", "description": "Optional Git base ref/SHA when diff=true" },
                    "budget": { "type": "integer" },
                    "lang": { "type": "string", "description": "Language filter (e.g. rust, go, or external adapter id)" },
                    "include_tests": { "type": "boolean" },
                    "scan_vendor": { "type": "boolean", "description": "Also scan diff-changed Go vendor/ source files" },
                    "fail_on_hazards": { "type": "boolean", "description": "Return ok=false when hazards or incomplete scans are detected" },
                    "fresh": { "type": "boolean" }
                }
            }
        },
        {
            "name": "sirius_holes",
            "description": "Locate typed holes (todo!/unimplemented! in Rust; zero-dep panic(\"todo\")/sirius:hole/todo[T] in Go; external adapters) with expected types and locals.",
            "annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false },
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "root": { "type": "string" },
                    "scope": { "type": "string" },
                    "scopes": { "type": "array", "items": { "type": "string" } },
                    "budget": { "type": "integer" },
                    "lang": { "type": "string", "description": "Language filter (e.g. rust, go, or external adapter id)" },
                    "include_tests": { "type": "boolean" },
                    "fresh": { "type": "boolean" }
                }
            }
        },
        {
            "name": "sirius_test",
            "description": "Run deterministic tests (with transitive reverse-dep selection via affected=true, directory scope resolution, compact failure excerpts, and deltas).",
            "annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false },
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "root": { "type": "string" },
                    "scope": { "type": "string", "description": "Optional workspace-relative lane/path prefix filter" },
                    "scopes": { "type": "array", "items": { "type": "string" } },
                    "affected": { "type": "boolean" },
                    "since": { "type": "string" },
                    "budget": { "type": "integer" },
                    "lang": { "type": "string", "description": "Language filter (e.g. rust, go, or external adapter id)" },
                    "offline": { "type": "boolean" },
                    "fresh": { "type": "boolean" }
                }
            }
        },
        {
            "name": "sirius_profile",
            "description": "Check or initialize the agent-friendly dialect profile (canonical fmt, strict lints), optionally scoped to a lane.",
            "annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false },
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "root": { "type": "string" },
                    "action": { "type": "string", "enum": ["check", "init"] },
                    "force": { "type": "boolean" },
                    "scope": { "type": "string", "description": "Optional workspace-relative lane/path prefix filter" },
                    "scopes": { "type": "array", "items": { "type": "string" } },
                    "package_only": { "type": "boolean", "description": "Compile only the Cargo packages containing the scope paths for the Rust profile" },
                    "package": { "type": "string", "description": "Cargo package to compile for the Rust profile (-p)" },
                    "packages": { "type": "array", "items": { "type": "string" }, "description": "Cargo packages to compile for the Rust profile (-p)" },
                    "budget": { "type": "integer" },
                    "lang": { "type": "string", "description": "Language filter (e.g. rust, go, or external adapter id)" },
                    "offline": { "type": "boolean" }
                }
            }
        },
        {
            "name": "sirius_review",
            "description": "Combined PR governance review: diff-scoped advisory hazards (trust --diff) + dialect profile violations + open typed holes.",
            "annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": false },
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "root": { "type": "string" },
                    "scope": { "type": "string", "description": "Optional workspace-relative lane/path prefix filter" },
                    "scopes": { "type": "array", "items": { "type": "string" } },
                    "package_only": { "type": "boolean", "description": "Compile only the Cargo packages containing the scope paths for the Rust profile" },
                    "package": { "type": "string", "description": "Cargo package to compile for the Rust profile (-p)" },
                    "packages": { "type": "array", "items": { "type": "string" }, "description": "Cargo packages to compile for the Rust profile (-p)" },
                    "base": { "type": "string", "description": "Optional Git base ref/SHA (default: HEAD)" },
                    "lang": { "type": "string", "description": "Language filter (e.g. rust, go, or external adapter id)" },
                    "offline": { "type": "boolean" },
                    "include_tests": { "type": "boolean" },
                    "fail_on_hazards": { "type": "boolean" },
                    "fail_on_holes": { "type": "boolean" },
                    "strict_baseline": { "type": "boolean", "description": "Gate on repo-wide profile violations & holes instead of diff-only" },
                    "scan_vendor": { "type": "boolean", "description": "Also scan diff-changed Go vendor/ source files" }
                }
            }
        }
    ])
}

enum ToolCallOutcome {
    Result { text: String, is_error: bool },
    InvalidArguments(String),
    UnknownTool,
}

fn json_type_name(val: &Value) -> &'static str {
    match val {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn validate_tool_arguments(tool_name: &str, args: &Value, schema: &Value) -> Result<(), String> {
    let Some(obj) = args.as_object() else {
        return Err(format!(
            "invalid arguments for {tool_name}: expected object, got {}",
            json_type_name(args)
        ));
    };

    let properties = schema
        .get("properties")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for req_key in required.iter().filter_map(Value::as_str) {
            match obj.get(req_key) {
                None => return Err(format!("missing required argument: {req_key}")),
                Some(Value::String(s)) if s.is_empty() => {
                    return Err(format!("missing required argument: {req_key}"));
                }
                _ => {}
            }
        }
    }

    for (key, val) in obj {
        let Some(prop_schema) = properties.get(key) else {
            return Err(format!("unknown argument '{key}' for {tool_name}"));
        };
        let expected_type = prop_schema
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("");
        match expected_type {
            "string" => {
                let Some(s) = val.as_str() else {
                    return Err(format!(
                        "invalid argument '{key}' for {tool_name}: expected string, got {}",
                        json_type_name(val)
                    ));
                };
                if let Some(allowed) = prop_schema.get("enum").and_then(Value::as_array) {
                    if !allowed.iter().any(|a| a.as_str() == Some(s)) {
                        let choices: Vec<&str> = allowed.iter().filter_map(Value::as_str).collect();
                        return Err(format!(
                            "invalid argument '{key}' for {tool_name}: {s:?} (expected one of: {})",
                            choices.join(", ")
                        ));
                    }
                }
            }
            "boolean" => {
                if !val.is_boolean() {
                    return Err(format!(
                        "invalid argument '{key}' for {tool_name}: expected boolean, got {}",
                        json_type_name(val)
                    ));
                }
            }
            "integer" => {
                let valid_int = val.as_u64().and_then(|v| usize::try_from(v).ok()).is_some();
                if !valid_int {
                    return Err(format!(
                        "invalid argument '{key}' for {tool_name}: expected non-negative integer, got {}",
                        json_type_name(val)
                    ));
                }
            }
            "array" => {
                let Some(arr) = val.as_array() else {
                    return Err(format!(
                        "invalid argument '{key}' for {tool_name}: expected array, got {}",
                        json_type_name(val)
                    ));
                };
                if prop_schema
                    .get("items")
                    .and_then(|i| i.get("type"))
                    .and_then(Value::as_str)
                    == Some("string")
                {
                    for (idx, item) in arr.iter().enumerate() {
                        if !item.is_string() {
                            return Err(format!(
                                "invalid argument '{key}[{idx}]' for {tool_name}: expected string, got {}",
                                json_type_name(item)
                            ));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    Ok(())
}

fn get_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn get_bool(args: &Value, key: &str) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn get_usize(args: &Value, key: &str) -> Option<usize> {
    args.get(key)
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
}

fn get_packages(args: &Value) -> Vec<String> {
    let many = args.get("packages").and_then(Value::as_array);
    get_str(args, "package")
        .into_iter()
        .chain(
            many.into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string),
        )
        .collect()
}

fn get_scopes(args: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(single) = get_str(args, "scope") {
        out.push(single);
    }
    if let Some(arr) = args.get("scopes").and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str() {
                if !s.trim().is_empty() && !out.iter().any(|existing| existing == s) {
                    out.push(s.to_string());
                }
            }
        }
    }
    out
}

fn parse_optional_lang(args: &Value) -> Result<Option<Language>, EngineError> {
    match get_str(args, "lang") {
        Some(raw) => parse_lang(&raw).map(Some),
        None => Ok(None),
    }
}

fn serialize_error(err: &EngineError) -> ToolCallOutcome {
    let env = err.to_envelope();
    let text = serde_json::to_string(&env).unwrap_or_else(|_| {
        format!(
            "{{\"ok\":false,\"code\":\"{}\",\"message\":\"{}\"}}",
            err.code, err.message
        )
    });
    ToolCallOutcome::Result {
        text,
        is_error: true,
    }
}

fn serialize_report<T: serde::Serialize>(report: &T, ok: bool) -> ToolCallOutcome {
    match serde_json::to_string(report) {
        Ok(text) => ToolCallOutcome::Result {
            text,
            is_error: !ok,
        },
        Err(e) => serialize_error(&EngineError::new("serialize_failed", e.to_string(), None)),
    }
}

fn resolve_confined_root(
    default_root: Option<&Path>,
    per_call_root: Option<&Path>,
) -> Result<Option<PathBuf>, EngineError> {
    let Some(base) = default_root else {
        return Ok(per_call_root.map(Path::to_path_buf));
    };
    let canon_base = std::fs::canonicalize(base).map_err(|e| {
        EngineError::new(
            "invalid_root",
            format!("server root '{}' cannot be resolved: {e}", base.display()),
            None,
        )
    })?;
    if canon_base != base || !canon_base.is_dir() {
        return Err(EngineError::new(
            "invalid_root",
            format!("server root '{}' has changed since startup", base.display()),
            None,
        ));
    }
    let Some(requested) = per_call_root else {
        return Ok(Some(canon_base));
    };
    let candidate = if requested.is_absolute() {
        requested.to_path_buf()
    } else {
        canon_base.join(requested)
    };
    let canon_req = std::fs::canonicalize(&candidate).map_err(|e| {
        EngineError::new(
            "invalid_root",
            format!(
                "per-call root '{}' cannot be resolved: {e}",
                requested.display()
            ),
            None,
        )
    })?;
    if !canon_req.starts_with(&canon_base) {
        return Err(EngineError::new(
            "root_outside_workspace",
            format!(
                "per-call root '{}' escapes server root '{}'",
                requested.display(),
                base.display()
            ),
            Some("Omit `root` or pass a subdirectory within the server root.".into()),
        ));
    }
    Ok(Some(canon_req))
}

fn execute_tool_call(
    engine: &SiriusEngine,
    tool_name: &str,
    args: &Value,
    default_root: Option<&Path>,
    session_id: Option<&str>,
) -> ToolCallOutcome {
    let tools = tool_definitions();
    let Some(tool_def) = tools
        .as_array()
        .and_then(|arr| arr.iter().find(|t| t["name"].as_str() == Some(tool_name)))
    else {
        return ToolCallOutcome::UnknownTool;
    };
    if let Err(msg) = validate_tool_arguments(tool_name, args, &tool_def["inputSchema"]) {
        return ToolCallOutcome::InvalidArguments(msg);
    }

    let per_call_root = get_str(args, "root").map(PathBuf::from);
    let resolved_root = match resolve_confined_root(default_root, per_call_root.as_deref()) {
        Ok(r) => r,
        Err(err) => return serialize_error(&err),
    };
    let effective_root = resolved_root.as_deref();
    let session = SessionContext {
        session_id: session_id.map(ToOwned::to_owned),
        fresh: get_bool(args, "fresh"),
    };

    match tool_name {
        "sirius_capabilities" => {
            let cap = engine.capabilities();
            serialize_report(&cap, cap.ok)
        }
        "sirius_doctor" => match engine.doctor(effective_root) {
            Ok(report) => serialize_report(&report, report.ok),
            Err(err) => serialize_error(&err),
        },
        "sirius_sigs" => {
            let lang = match parse_optional_lang(args) {
                Ok(l) => l,
                Err(e) => return serialize_error(&e),
            };
            let req = SigsRequest {
                scope: None,
                scopes: get_scopes(args),
                budget: get_usize(args, "budget").unwrap_or(DEFAULT_SIGS_BUDGET),
                lang,
                include_tests: get_bool(args, "include_tests"),
                compact: get_bool(args, "compact"),
            };
            match engine.sigs(effective_root, req, &session) {
                Ok(out) => match out.to_json_string() {
                    Ok(text) => ToolCallOutcome::Result {
                        text,
                        is_error: false,
                    },
                    Err(e) => serialize_error(&e),
                },
                Err(err) => serialize_error(&err),
            }
        }
        "sirius_explain" => {
            let Some(symbol) = get_str(args, "symbol") else {
                return ToolCallOutcome::InvalidArguments(
                    "missing required argument: symbol".into(),
                );
            };
            let lang = match parse_optional_lang(args) {
                Ok(l) => l,
                Err(e) => return serialize_error(&e),
            };
            let req = ExplainRequest {
                query: symbol,
                budget: get_usize(args, "budget").unwrap_or(DEFAULT_EXPLAIN_BUDGET),
                lang,
                include_tests: get_bool(args, "include_tests"),
                with_impact: get_bool(args, "with_impact"),
                strict_provenance: get_bool(args, "strict_provenance"),
            };
            match engine.explain(effective_root, req, &session) {
                Ok(out) => match out.to_json_string() {
                    Ok(text) => ToolCallOutcome::Result {
                        text,
                        is_error: false,
                    },
                    Err(e) => serialize_error(&e),
                },
                Err(err) => serialize_error(&err),
            }
        }
        "sirius_check" => {
            let lang = match parse_optional_lang(args) {
                Ok(l) => l,
                Err(e) => return serialize_error(&e),
            };
            let req = CheckRequest {
                since: get_str(args, "since"),
                scopes: get_scopes(args),
                budget: get_usize(args, "budget").unwrap_or(DEFAULT_CHECK_BUDGET),
                lang,
                offline: get_bool(args, "offline"),
                package_only: get_bool(args, "package_only"),
                packages: get_packages(args),
            };
            match engine.check(effective_root, req, &session) {
                Ok(report) => serialize_report(&report, report.ok),
                Err(err) => serialize_error(&err),
            }
        }
        "sirius_impact" => {
            let Some(symbol) = get_str(args, "symbol") else {
                return ToolCallOutcome::InvalidArguments(
                    "missing required argument: symbol".into(),
                );
            };
            let lang = match parse_optional_lang(args) {
                Ok(l) => l,
                Err(e) => return serialize_error(&e),
            };
            let req = ImpactRequest {
                query: symbol,
                budget: get_usize(args, "budget").unwrap_or(DEFAULT_IMPACT_BUDGET),
                lang,
                strict_provenance: get_bool(args, "strict_provenance"),
                compact: get_bool(args, "compact"),
            };
            match engine.impact(effective_root, req, &session) {
                Ok(out) => match out.to_json_string() {
                    Ok(text) => ToolCallOutcome::Result {
                        text,
                        is_error: false,
                    },
                    Err(e) => serialize_error(&e),
                },
                Err(err) => serialize_error(&err),
            }
        }
        "sirius_trust" => {
            let lang = match parse_optional_lang(args) {
                Ok(l) => l,
                Err(e) => return serialize_error(&e),
            };
            let req = TrustRequest {
                scope: None,
                scopes: get_scopes(args),
                diff_only: get_bool(args, "diff"),
                base: get_str(args, "base"),
                budget: get_usize(args, "budget").unwrap_or(DEFAULT_TRUST_BUDGET),
                lang,
                include_tests: get_bool(args, "include_tests"),
                scan_vendor: get_bool(args, "scan_vendor"),
                fail_on_hazards: get_bool(args, "fail_on_hazards"),
            };
            match engine.trust(effective_root, req, &session) {
                Ok((out, _)) => match out.to_json_string() {
                    Ok(text) => ToolCallOutcome::Result {
                        text,
                        is_error: !out.report.ok,
                    },
                    Err(e) => serialize_error(&e),
                },
                Err(err) => serialize_error(&err),
            }
        }
        "sirius_holes" => {
            let lang = match parse_optional_lang(args) {
                Ok(l) => l,
                Err(e) => return serialize_error(&e),
            };
            let req = HolesRequest {
                scope: None,
                scopes: get_scopes(args),
                budget: get_usize(args, "budget").unwrap_or(DEFAULT_HOLES_BUDGET),
                lang,
                include_tests: get_bool(args, "include_tests"),
            };
            match engine.holes(effective_root, req, &session) {
                Ok(out) => match out.to_json_string() {
                    Ok(text) => ToolCallOutcome::Result {
                        text,
                        is_error: false,
                    },
                    Err(e) => serialize_error(&e),
                },
                Err(err) => serialize_error(&err),
            }
        }
        "sirius_test" => {
            let lang = match parse_optional_lang(args) {
                Ok(l) => l,
                Err(e) => return serialize_error(&e),
            };
            let req = TestRequest {
                affected_only: get_bool(args, "affected"),
                since: get_str(args, "since"),
                scopes: get_scopes(args),
                budget: get_usize(args, "budget").unwrap_or(DEFAULT_TEST_BUDGET),
                lang,
                offline: get_bool(args, "offline"),
            };
            match engine.test(effective_root, req, &session) {
                Ok(report) => serialize_report(&report, report.ok),
                Err(err) => serialize_error(&err),
            }
        }
        "sirius_profile" => {
            let lang = match parse_optional_lang(args) {
                Ok(l) => l,
                Err(e) => return serialize_error(&e),
            };
            let req = ProfileRequest {
                action: get_str(args, "action").unwrap_or_else(|| "check".to_string()),
                force: get_bool(args, "force"),
                scopes: get_scopes(args),
                budget: get_usize(args, "budget").unwrap_or(DEFAULT_PROFILE_BUDGET),
                lang,
                offline: get_bool(args, "offline"),
                package_only: get_bool(args, "package_only"),
                packages: get_packages(args),
            };
            match engine.profile(effective_root, req) {
                Ok((report, _)) => serialize_report(&report, report.ok),
                Err(err) => serialize_error(&err),
            }
        }
        "sirius_review" => {
            let lang = match parse_optional_lang(args) {
                Ok(l) => l,
                Err(e) => return serialize_error(&e),
            };
            let req = ReviewRequest {
                base: get_str(args, "base"),
                scopes: get_scopes(args),
                lang,
                offline: get_bool(args, "offline"),
                include_tests: get_bool(args, "include_tests"),
                fail_on_hazards: get_bool(args, "fail_on_hazards"),
                fail_on_holes: get_bool(args, "fail_on_holes"),
                strict_baseline: get_bool(args, "strict_baseline"),
                scan_vendor: get_bool(args, "scan_vendor"),
                package_only: get_bool(args, "package_only"),
                packages: get_packages(args),
            };
            match engine.review(effective_root, req) {
                Ok(report) => serialize_report(&report, report.ok),
                Err(err) => serialize_error(&err),
            }
        }
        _ => ToolCallOutcome::UnknownTool,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct McpCliConfig {
    root: Option<PathBuf>,
    allow_any_root: bool,
    trust_workspace_adapters: bool,
    no_daemon: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum McpCliAction {
    Run(McpCliConfig),
    PrintAndExit(String),
}

const MCP_USAGE: &str =
    "USAGE: sirius-mcp [--root <PATH> | --allow-any-root] [--no-daemon] [--trust-workspace-adapters]";

fn parse_mcp_args<I, S>(args: I, env_root: Option<PathBuf>) -> Result<McpCliAction, String>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let mut root = env_root;
    let mut allow_any_root = false;
    let mut trust_workspace_adapters = false;
    let mut no_daemon = false;

    let mut iter = args.into_iter().map(Into::into);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-r" | "--root" => {
                let Some(v) = iter.next() else {
                    return Err(format!("missing value for {arg}"));
                };
                if v.trim().is_empty() || v.starts_with("--") {
                    return Err(format!("invalid value {v:?} for {arg}"));
                }
                root = Some(PathBuf::from(v));
            }
            s if s.starts_with("--root=") => {
                let v = &s["--root=".len()..];
                if v.trim().is_empty() {
                    return Err("`--root=` requires a non-empty path".to_string());
                }
                root = Some(PathBuf::from(v));
            }
            "--allow-any-root" => allow_any_root = true,
            "--trust-workspace-adapters" => trust_workspace_adapters = true,
            "--no-daemon" => no_daemon = true,
            "--version" | "-V" => {
                return Ok(McpCliAction::PrintAndExit(format!(
                    "sirius-mcp {TOOL_VERSION} ({PROTOCOL_VERSION})"
                )));
            }
            "--help" | "-h" => {
                return Ok(McpCliAction::PrintAndExit(format!(
                    "sirius-mcp {TOOL_VERSION} ({PROTOCOL_VERSION}) — stdio MCP server (2026-07-28 and legacy revisions 2024-11-05..2025-11-25) over sirius.code.v1\n\
                     {MCP_USAGE}"
                )));
            }
            other => {
                return Err(format!(
                    "unknown or unexpected argument: {other:?}\n{MCP_USAGE}"
                ));
            }
        }
    }

    if allow_any_root && root.is_some() {
        return Err("`--allow-any-root` conflicts with `--root` and `SIRIUS_ROOT`".to_string());
    }
    Ok(McpCliAction::Run(McpCliConfig {
        root,
        allow_any_root,
        trust_workspace_adapters,
        no_daemon,
    }))
}

fn implicit_launch_dir_is_too_broad(root: &Path, home: Option<&Path>) -> Option<&'static str> {
    if root.parent().is_none() {
        return Some("filesystem root");
    }
    if let Some(home_dir) = home {
        let canon_home = std::fs::canonicalize(home_dir).unwrap_or_else(|_| home_dir.to_path_buf());
        if root == canon_home {
            return Some("user home directory");
        }
    }
    None
}

fn startup_root(cli: &McpCliConfig) -> Result<Option<PathBuf>, String> {
    if cli.allow_any_root {
        return Ok(None);
    }
    let implicit_cwd = cli.root.is_none();
    let requested = match &cli.root {
        Some(path) => path.clone(),
        None => std::env::current_dir().map_err(|err| format!("read launch directory: {err}"))?,
    };
    let root = std::fs::canonicalize(&requested)
        .map_err(|err| format!("resolve server root '{}': {err}", requested.display()))?;
    if !root.is_dir() {
        return Err(format!(
            "server root '{}' is not a directory",
            root.display()
        ));
    }
    if implicit_cwd {
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        if let Some(kind) = implicit_launch_dir_is_too_broad(&root, home.as_deref()) {
            return Err(format!(
                "refusing implicit launch directory '{}' ({kind}) as workspace boundary; pass `--root <DIR>`, set `SIRIUS_ROOT`, launch from a project directory, or pass `--allow-any-root` for an unrestricted server",
                root.display()
            ));
        }
    }
    Ok(Some(root))
}

fn main() -> ExitCode {
    let env_root = std::env::var("SIRIUS_ROOT")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let cli = match parse_mcp_args(std::env::args().skip(1), env_root) {
        Ok(McpCliAction::PrintAndExit(text)) => {
            println!("{text}");
            return ExitCode::SUCCESS;
        }
        Ok(McpCliAction::Run(cfg)) => cfg,
        Err(err) => {
            eprintln!("sirius-mcp error: {err}");
            return ExitCode::FAILURE;
        }
    };

    let root = match startup_root(&cli) {
        Ok(root) => root,
        Err(err) => {
            eprintln!("sirius-mcp error: {err}");
            return ExitCode::FAILURE;
        }
    };
    if cli.trust_workspace_adapters {
        std::env::set_var("SIRIUS_TRUST_WORKSPACE_ADAPTERS", "1");
    }
    if cli.no_daemon {
        std::env::set_var("SIRIUS_NO_DAEMON", "1");
    }
    wire::serve(root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wire::handle_legacy_test_request as handle_jsonrpc;

    #[test]
    fn lists_all_eleven_sirius_tools() {
        let tools = tool_definitions();
        let arr = tools.as_array().unwrap();
        assert_eq!(arr.len(), 11);
    }

    #[test]
    fn initializes_cleanly_via_jsonrpc() {
        let engine = build_engine();
        let req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2025-03-26" }
        });
        let resp = handle_jsonrpc(&req, &engine, None, "test-mcp-sess").unwrap();
        assert_eq!(resp["id"], 1);
        assert_eq!(resp["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(resp["result"]["serverInfo"]["name"], "sirius-mcp");
        assert_eq!(resp["result"]["serverInfo"]["contract"], PROTOCOL_VERSION);
    }

    #[test]
    fn rejects_unknown_tool_and_missing_required_symbol() {
        let engine = build_engine();
        let unknown = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "sirius_bogus", "arguments": {} }
        });
        let r1 = handle_jsonrpc(&unknown, &engine, None, "test-mcp-sess").unwrap();
        assert_eq!(r1["error"]["code"], -32602);

        let missing_sym = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "sirius_explain", "arguments": {} }
        });
        let r2 = handle_jsonrpc(&missing_sym, &engine, None, "test-mcp-sess").unwrap();
        assert_eq!(r2["error"]["code"], -32602);
    }

    #[test]
    fn negotiates_supported_protocol_versions_without_echoing_arbitrary_values() {
        let engine = build_engine();
        let req_old = json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "initialize",
            "params": { "protocolVersion": "2024-11-05" }
        });
        let r_old = handle_jsonrpc(&req_old, &engine, None, "test-mcp-sess").unwrap();
        assert_eq!(r_old["result"]["protocolVersion"], "2024-11-05");

        let req_unknown = json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "initialize",
            "params": { "protocolVersion": "9999-99-99-bogus" }
        });
        let r_unknown = handle_jsonrpc(&req_unknown, &engine, None, "test-mcp-sess").unwrap();
        assert_eq!(r_unknown["result"]["protocolVersion"], "2025-11-25");

        for ver in ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"] {
            let req = json!({
                "jsonrpc": "2.0",
                "id": 12,
                "method": "initialize",
                "params": { "protocolVersion": ver }
            });
            let resp = handle_jsonrpc(&req, &engine, None, "test-mcp-sess").unwrap();
            assert_eq!(resp["result"]["protocolVersion"], ver);
        }
    }

    #[test]
    fn rejects_invalid_mcp_startup_arguments() {
        assert!(parse_mcp_args(["--unknown-flag"], None).is_err());
        assert!(parse_mcp_args(["--root"], None).is_err());
        assert!(parse_mcp_args(["--root", "--no-daemon"], None).is_err());
        assert!(parse_mcp_args(["--root="], None).is_err());
        assert!(parse_mcp_args(["unexpected-positional"], None).is_err());
        assert!(parse_mcp_args(["--root", "/tmp/ws", "--allow-any-root"], None).is_err());
        assert!(parse_mcp_args(["--allow-any-root"], Some(PathBuf::from("/tmp/ws"))).is_err());

        let ok = parse_mcp_args(["--root", "/tmp/ws", "--no-daemon"], None).unwrap();
        assert_eq!(
            ok,
            McpCliAction::Run(McpCliConfig {
                root: Some(PathBuf::from("/tmp/ws")),
                allow_any_root: false,
                trust_workspace_adapters: false,
                no_daemon: true,
            })
        );
    }

    #[test]
    fn rejects_wrong_typed_unknown_and_non_object_tool_arguments() {
        let engine = build_engine();
        let bad_cases = [
            (
                "wrong_budget_string",
                "sirius_sigs",
                json!({ "budget": "lots" }),
            ),
            (
                "wrong_budget_negative",
                "sirius_sigs",
                json!({ "budget": -10 }),
            ),
            (
                "wrong_budget_float",
                "sirius_sigs",
                json!({ "budget": 12.5 }),
            ),
            (
                "wrong_fail_on_hazards_string",
                "sirius_trust",
                json!({ "diff": true, "fail_on_hazards": "true" }),
            ),
            ("wrong_diff_integer", "sirius_trust", json!({ "diff": 1 })),
            (
                "wrong_scopes_string",
                "sirius_sigs",
                json!({ "scopes": "src" }),
            ),
            (
                "wrong_scopes_elem",
                "sirius_sigs",
                json!({ "scopes": ["src", 42] }),
            ),
            (
                "unknown_key",
                "sirius_review",
                json!({ "fail_on_hazard": true }),
            ),
            (
                "invalid_enum",
                "sirius_profile",
                json!({ "action": "bogus" }),
            ),
            (
                "non_object_args",
                "sirius_sigs",
                json!(["not", "an", "object"]),
            ),
            (
                "empty_required_symbol",
                "sirius_explain",
                json!({ "symbol": "" }),
            ),
            (
                "non_string_symbol",
                "sirius_impact",
                json!({ "symbol": 123 }),
            ),
        ];

        for (label, tool, args) in bad_cases {
            let req = json!({
                "jsonrpc": "2.0",
                "id": 99,
                "method": "tools/call",
                "params": { "name": tool, "arguments": args }
            });
            let resp = handle_jsonrpc(&req, &engine, None, "test-mcp-sess").unwrap();
            assert_eq!(
                resp["error"]["code"], -32602,
                "expected -32602 invalid params for {label}, got: {resp}"
            );
        }
    }
}
