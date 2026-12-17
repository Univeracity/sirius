#![forbid(unsafe_code)]

mod agent_connect;
mod demo;
mod review;

use agent_connect::{AgentHost, SkillMode};
use sirius_core::artifacts::{
    check_report_to_develish_receipt, profile_report_to_develish_receipt,
    test_report_to_develish_receipt, trust_report_to_develish_receipt,
};
use sirius_core::engine::{
    parse_lang as engine_parse_lang, CheckRequest, EngineError, ExplainRequest, HolesRequest,
    ImpactRequest, ProfileRequest, ReviewRequest, SessionContext, SessionOutput, SigsRequest,
    SiriusEngine, TestRequest, TrustRequest, DEFAULT_CHECK_BUDGET, DEFAULT_EXPLAIN_BUDGET,
    DEFAULT_HOLES_BUDGET, DEFAULT_IMPACT_BUDGET, DEFAULT_PROFILE_BUDGET, DEFAULT_SIGS_BUDGET,
    DEFAULT_TEST_BUDGET, DEFAULT_TRUST_BUDGET,
};
use sirius_core::external_adapter::run_adapter_conformance;
use sirius_core::protocol::{
    CheckReport, CheckStatus, DoctorReport, ExplainReport, HolesReport, ImpactReport, Language,
    Provenance, SigsReport, SiriusErrorEnvelope, TrustReport, PROTOCOL_VERSION, TOOL_VERSION,
};
use sirius_core::session::DeltaKind;
use sirius_go::GoAdapter;
use sirius_rust::RustAdapter;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OutputFormat {
    Json,
    Human,
    Markdown,
    DevelishToolResult,
}

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Capabilities,
    Doctor,
    Sigs {
        scope: Option<String>,
        budget: usize,
        lang: Option<Language>,
        include_tests: bool,
        compact: bool,
    },
    Explain {
        symbol: String,
        budget: usize,
        lang: Option<Language>,
        include_tests: bool,
        with_impact: bool,
        strict_provenance: bool,
    },
    Check {
        since: Option<String>,
        budget: usize,
        lang: Option<Language>,
        offline: bool,
        package_only: bool,
        packages: Vec<String>,
    },
    Trust {
        scope: Option<String>,
        diff_only: bool,
        base: Option<String>,
        budget: usize,
        lang: Option<Language>,
        include_tests: bool,
        scan_vendor: bool,
        fail_on_hazards: bool,
    },
    Impact {
        symbol: String,
        budget: usize,
        lang: Option<Language>,
        strict_provenance: bool,
        compact: bool,
    },
    Holes {
        scope: Option<String>,
        budget: usize,
        lang: Option<Language>,
        include_tests: bool,
    },
    Test {
        affected: bool,
        since: Option<String>,
        budget: usize,
        lang: Option<Language>,
        offline: bool,
    },
    Profile {
        action: String,
        force: bool,
        budget: usize,
        lang: Option<Language>,
        offline: bool,
        package_only: bool,
        packages: Vec<String>,
    },
    Review {
        base: Option<String>,
        lang: Option<Language>,
        offline: bool,
        include_tests: bool,
        fail_on_hazards: bool,
        fail_on_holes: bool,
        strict_baseline: bool,
        scan_vendor: bool,
        package_only: bool,
        packages: Vec<String>,
    },
    Daemon {
        action: String,
        idle_secs: u64,
        no_prewarm: bool,
        expected_root_dev: Option<u64>,
        expected_root_ino: Option<u64>,
    },
    AgentConnect {
        host: AgentHost,
        server_name: String,
        config_path: Option<PathBuf>,
        skill_path: Option<PathBuf>,
        skill_mode: SkillMode,
        dry_run: bool,
    },
    AgentStatus {
        host: Option<AgentHost>,
        server_name: String,
        config_path: Option<PathBuf>,
        skill_path: Option<PathBuf>,
    },
    AgentDisconnect {
        host: AgentHost,
        server_name: String,
        config_path: Option<PathBuf>,
        skill_path: Option<PathBuf>,
        skill_mode: SkillMode,
        dry_run: bool,
    },
    Demo {
        keep: bool,
    },
    AdapterTest {
        binary: PathBuf,
    },
    Help,
    Version,
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedArgs {
    root: Option<PathBuf>,
    format: OutputFormat,
    no_daemon: bool,
    trust_workspace_adapters: bool,
    session: Option<String>,
    fresh: bool,
    scopes: Vec<String>,
    command: Command,
}

fn parse_lang(raw: &str) -> Result<Language, (String, String)> {
    engine_parse_lang(raw).map_err(|e| (e.code, e.message))
}

fn parse_format(raw: &str) -> Result<OutputFormat, (String, String)> {
    match raw.to_ascii_lowercase().as_str() {
        "json" => Ok(OutputFormat::Json),
        "text" | "human" => Ok(OutputFormat::Human),
        "markdown" | "md" => Ok(OutputFormat::Markdown),
        "develish-tool-result" | "develish" => Ok(OutputFormat::DevelishToolResult),
        other => Err((
            "invalid_format".to_string(),
            format!(
                "unsupported format: {other} (expected json, text, human, markdown, or develish-tool-result)"
            ),
        )),
    }
}

fn parse_args<I>(args: I) -> Result<ParsedArgs, (String, String)>
where
    I: IntoIterator<Item = String>,
{
    let mut root = std::env::var("SIRIUS_ROOT")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let mut session = std::env::var("SIRIUS_SESSION")
        .ok()
        .filter(|s| !s.is_empty());
    let mut fresh = matches!(
        std::env::var("SIRIUS_FRESH")
            .ok()
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("1" | "true" | "yes")
    );
    let mut format = match std::env::var("SIRIUS_FORMAT").ok().as_deref() {
        Some(v) if v.eq_ignore_ascii_case("text") || v.eq_ignore_ascii_case("human") => {
            OutputFormat::Human
        }
        Some(v) if v.eq_ignore_ascii_case("markdown") || v.eq_ignore_ascii_case("md") => {
            OutputFormat::Markdown
        }
        Some(v) if v.eq_ignore_ascii_case("develish-tool-result") => {
            OutputFormat::DevelishToolResult
        }
        _ => OutputFormat::Json,
    };

    let mut scopes: Vec<String> = std::env::var("SIRIUS_SCOPE")
        .ok()
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();

    let mut subcmd: Option<String> = None;
    let mut positional: Vec<String> = Vec::new();
    let mut budget: Option<usize> = None;
    let mut lang: Option<Language> = None;
    let mut include_tests = false;
    let mut since: Option<String> = None;
    let mut base: Option<String> = None;
    let mut offline = false;
    let mut package_only = false;
    let mut packages: Vec<String> = Vec::new();
    let mut diff_only = false;
    let mut with_impact = false;
    let mut strict_provenance = false;
    let mut compact = false;
    let mut affected = false;
    let mut force = false;
    let mut no_daemon = false;
    let mut no_prewarm = false;
    let mut expected_root_dev: Option<u64> = None;
    let mut expected_root_ino: Option<u64> = None;
    let mut trust_workspace_adapters = false;
    let mut fail_on_hazards = false;
    let mut fail_on_holes = false;
    let mut strict_baseline = false;
    let mut scan_vendor = false;
    let mut dry_run = false;
    let mut with_skill = false;
    let mut skill_only = false;
    let mut keep = false;
    let mut server_name = "sirius".to_string();
    let mut config_path: Option<PathBuf> = None;
    let mut skill_path: Option<PathBuf> = None;
    let mut idle_secs: u64 = 300;

    let mut iter = args.into_iter().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                return Ok(ParsedArgs {
                    root,
                    format,
                    no_daemon,
                    trust_workspace_adapters,
                    session,
                    fresh,
                    scopes,
                    command: Command::Help,
                });
            }
            "-V" | "--version" => {
                return Ok(ParsedArgs {
                    root,
                    format,
                    no_daemon,
                    trust_workspace_adapters,
                    session,
                    fresh,
                    scopes,
                    command: Command::Version,
                });
            }
            "--text" | "--human" => format = OutputFormat::Human,
            "--markdown" => format = OutputFormat::Markdown,
            "--include-tests" => include_tests = true,
            "--offline" => offline = true,
            "--package-only" => package_only = true,
            "-p" | "--package" => {
                let value = iter.next().ok_or_else(|| {
                    (
                        "missing_flag_value".to_string(),
                        format!("{arg} requires a package name"),
                    )
                })?;
                if !value.trim().is_empty() {
                    packages.push(value);
                }
            }
            s if s.starts_with("--package=") => {
                let value = &s["--package=".len()..];
                if value.trim().is_empty() {
                    return Err((
                        "missing_flag_value".to_string(),
                        "--package= requires a non-empty package name".to_string(),
                    ));
                }
                packages.push(value.to_string());
            }
            "--diff" => diff_only = true,
            "--with-impact" => with_impact = true,
            "--strict-provenance" => strict_provenance = true,
            "--compact" => compact = true,
            "--affected" => affected = true,
            "--force" => force = true,
            "--no-daemon" => no_daemon = true,
            "--trust-workspace-adapters" => trust_workspace_adapters = true,
            "--fresh" => fresh = true,
            "--fail-on-hazards" => fail_on_hazards = true,
            "--fail-on-holes" => fail_on_holes = true,
            "--strict-baseline" => strict_baseline = true,
            "--scan-vendor" => scan_vendor = true,
            "--dry-run" => dry_run = true,
            "--with-skill" => with_skill = true,
            "--skill-only" => skill_only = true,
            "--keep" => keep = true,
            "--session" => {
                let value = iter.next().ok_or_else(|| {
                    (
                        "missing_flag_value".to_string(),
                        "--session requires a session identifier".to_string(),
                    )
                })?;
                session = Some(value);
            }
            s if s.starts_with("--session=") => {
                let value = &s["--session=".len()..];
                if value.is_empty() {
                    return Err((
                        "missing_flag_value".to_string(),
                        "--session= requires a non-empty session identifier".to_string(),
                    ));
                }
                session = Some(value.to_string());
            }
            "--base" => {
                let value = iter.next().ok_or_else(|| {
                    (
                        "missing_flag_value".to_string(),
                        "--base requires a Git ref or commit SHA".to_string(),
                    )
                })?;
                base = Some(value);
            }
            s if s.starts_with("--base=") => {
                let value = &s["--base=".len()..];
                if value.is_empty() {
                    return Err((
                        "missing_flag_value".to_string(),
                        "--base= requires a non-empty Git ref".to_string(),
                    ));
                }
                base = Some(value.to_string());
            }
            "--name" => {
                let value = iter.next().ok_or_else(|| {
                    (
                        "missing_flag_value".to_string(),
                        "--name requires an MCP server name".to_string(),
                    )
                })?;
                server_name = value;
            }
            "--config" => {
                let value = iter.next().ok_or_else(|| {
                    (
                        "missing_flag_value".to_string(),
                        "--config requires a config file path".to_string(),
                    )
                })?;
                config_path = Some(PathBuf::from(value));
            }
            "--skill-path" => {
                let value = iter.next().ok_or_else(|| {
                    (
                        "missing_flag_value".to_string(),
                        "--skill-path requires a SKILL.md destination path".to_string(),
                    )
                })?;
                skill_path = Some(PathBuf::from(value));
            }
            "-r" | "--root" => {
                let value = iter.next().ok_or_else(|| {
                    (
                        "missing_flag_value".to_string(),
                        format!("{arg} requires a directory path"),
                    )
                })?;
                root = Some(PathBuf::from(value));
            }
            s if s.starts_with("--root=") => {
                let value = &s["--root=".len()..];
                if value.is_empty() {
                    return Err((
                        "missing_flag_value".to_string(),
                        "--root= requires a non-empty directory path".to_string(),
                    ));
                }
                root = Some(PathBuf::from(value));
            }
            "--format" => {
                let value = iter.next().ok_or_else(|| {
                    (
                        "missing_flag_value".to_string(),
                        "--format requires json, text, human, markdown, or develish-tool-result"
                            .to_string(),
                    )
                })?;
                format = parse_format(&value)?;
            }
            s if s.starts_with("--format=") => {
                format = parse_format(&s["--format=".len()..])?;
            }
            "--since" => {
                let value = iter.next().ok_or_else(|| {
                    (
                        "missing_flag_value".to_string(),
                        "--since requires a snapshot_id".to_string(),
                    )
                })?;
                since = Some(value);
            }
            s if s.starts_with("--since=") => {
                let value = &s["--since=".len()..];
                if value.is_empty() {
                    return Err((
                        "missing_flag_value".to_string(),
                        "--since= requires a non-empty snapshot_id".to_string(),
                    ));
                }
                since = Some(value.to_string());
            }
            "--budget" => {
                let value = iter.next().ok_or_else(|| {
                    (
                        "missing_flag_value".to_string(),
                        "--budget requires a positive integer token limit".to_string(),
                    )
                })?;
                let parsed = value.parse::<usize>().map_err(|_| {
                    (
                        "invalid_budget".to_string(),
                        format!("invalid --budget value: {value}"),
                    )
                })?;
                budget = Some(parsed);
            }
            s if s.starts_with("--budget=") => {
                let value = &s["--budget=".len()..];
                let parsed = value.parse::<usize>().map_err(|_| {
                    (
                        "invalid_budget".to_string(),
                        format!("invalid --budget value: {value}"),
                    )
                })?;
                budget = Some(parsed);
            }
            "--idle-secs" => {
                let value = iter.next().ok_or_else(|| {
                    (
                        "missing_flag_value".to_string(),
                        "--idle-secs requires an integer".to_string(),
                    )
                })?;
                idle_secs = value.parse::<u64>().map_err(|_| {
                    (
                        "invalid_idle_secs".to_string(),
                        format!("invalid --idle-secs value: {value}"),
                    )
                })?;
            }
            "--no-prewarm" => {
                no_prewarm = true;
            }
            "--expected-root-dev" => {
                let value = iter.next().ok_or_else(|| {
                    (
                        "missing_flag_value".to_string(),
                        "--expected-root-dev requires an integer".to_string(),
                    )
                })?;
                expected_root_dev = Some(value.parse::<u64>().map_err(|_| {
                    (
                        "invalid_root_identity".to_string(),
                        format!("invalid --expected-root-dev value: {value}"),
                    )
                })?);
            }
            "--expected-root-ino" => {
                let value = iter.next().ok_or_else(|| {
                    (
                        "missing_flag_value".to_string(),
                        "--expected-root-ino requires an integer".to_string(),
                    )
                })?;
                expected_root_ino = Some(value.parse::<u64>().map_err(|_| {
                    (
                        "invalid_root_identity".to_string(),
                        format!("invalid --expected-root-ino value: {value}"),
                    )
                })?);
            }
            "--scope" => {
                let value = iter.next().ok_or_else(|| {
                    (
                        "missing_flag_value".to_string(),
                        "--scope requires a workspace-relative path prefix".to_string(),
                    )
                })?;
                if !value.trim().is_empty() {
                    scopes.push(value);
                }
            }
            s if s.starts_with("--scope=") => {
                let value = &s["--scope=".len()..];
                if value.trim().is_empty() {
                    return Err((
                        "missing_flag_value".to_string(),
                        "--scope= requires a non-empty workspace-relative path prefix".to_string(),
                    ));
                }
                scopes.push(value.to_string());
            }
            "--lang" => {
                let value = iter.next().ok_or_else(|| {
                    (
                        "missing_flag_value".to_string(),
                        "--lang requires a language identifier (e.g. rust, go, python)".to_string(),
                    )
                })?;
                lang = Some(parse_lang(&value)?);
            }
            s if s.starts_with("--lang=") => {
                lang = Some(parse_lang(&s["--lang=".len()..])?);
            }
            other if other.starts_with('-') => {
                return Err((
                    "unknown_flag".to_string(),
                    format!("unrecognized flag: {other}"),
                ));
            }
            other => {
                if subcmd.is_none() {
                    subcmd = Some(other.to_string());
                } else {
                    positional.push(other.to_string());
                }
            }
        }
    }

    if compact && !matches!(subcmd.as_deref(), Some("impact" | "sigs")) {
        return Err((
            "invalid_argument".into(),
            "--compact requires impact or sigs".into(),
        ));
    }
    if strict_provenance {
        match subcmd.as_deref() {
            Some("impact") => {}
            Some("explain") if with_impact => {}
            Some("explain") => {
                return Err((
                    "invalid_argument".into(),
                    "--strict-provenance on explain requires --with-impact (plain explain is lexical/AST-only)"
                        .into(),
                ));
            }
            _ => {
                return Err((
                    "invalid_argument".into(),
                    "--strict-provenance is only supported on `impact` and `explain --with-impact` (static AST/lexical commands cannot guarantee compiler/LSP provenance)"
                        .into(),
                ));
            }
        }
    }
    let command = match subcmd.as_deref() {
        None => Command::Help,
        Some("capabilities") => Command::Capabilities,
        Some("doctor") => Command::Doctor,
        Some("sigs") => Command::Sigs {
            scope: positional.into_iter().next(),
            budget: budget.unwrap_or(DEFAULT_SIGS_BUDGET),
            lang,
            include_tests,
            compact,
        },
        Some("explain") => {
            let symbol = positional.into_iter().next().ok_or_else(|| {
                (
                    "missing_argument".to_string(),
                    "explain requires a <symbol> argument".to_string(),
                )
            })?;
            Command::Explain {
                symbol,
                budget: budget.unwrap_or(DEFAULT_EXPLAIN_BUDGET),
                lang,
                include_tests,
                with_impact,
                strict_provenance,
            }
        }
        Some("check") => Command::Check {
            since,
            budget: budget.unwrap_or(DEFAULT_CHECK_BUDGET),
            lang,
            offline,
            package_only,
            packages,
        },
        Some("trust") => Command::Trust {
            scope: positional.into_iter().next(),
            diff_only,
            base,
            budget: budget.unwrap_or(DEFAULT_TRUST_BUDGET),
            lang,
            include_tests,
            scan_vendor,
            fail_on_hazards,
        },
        Some("impact") => {
            let symbol = positional.into_iter().next().ok_or_else(|| {
                (
                    "missing_argument".to_string(),
                    "impact requires a <symbol> argument".to_string(),
                )
            })?;
            Command::Impact {
                symbol,
                budget: budget.unwrap_or(DEFAULT_IMPACT_BUDGET),
                lang,
                strict_provenance,
                compact,
            }
        }
        Some("holes") => Command::Holes {
            scope: positional.into_iter().next(),
            budget: budget.unwrap_or(DEFAULT_HOLES_BUDGET),
            lang,
            include_tests,
        },
        Some("test") => Command::Test {
            affected,
            since,
            budget: budget.unwrap_or(DEFAULT_TEST_BUDGET),
            lang,
            offline,
        },
        Some("profile") => Command::Profile {
            action: positional
                .into_iter()
                .next()
                .unwrap_or_else(|| "check".to_string()),
            force,
            budget: budget.unwrap_or(DEFAULT_PROFILE_BUDGET),
            lang,
            offline,
            package_only,
            packages,
        },
        Some("review") => Command::Review {
            base,
            lang,
            offline,
            include_tests,
            fail_on_hazards,
            fail_on_holes,
            strict_baseline,
            scan_vendor,
            package_only,
            packages,
        },
        Some("daemon") => Command::Daemon {
            action: positional
                .into_iter()
                .next()
                .unwrap_or_else(|| "status".to_string()),
            idle_secs,
            no_prewarm,
            expected_root_dev,
            expected_root_ino,
        },
        Some("agent-connect") => {
            let raw_host = positional.into_iter().next().ok_or_else(|| {
                (
                    "missing_argument".to_string(),
                    "agent-connect requires a <host> argument (claude, codex, antigravity, or cursor)".to_string(),
                )
            })?;
            let host = AgentHost::parse(&raw_host)
                .map_err(|msg| ("invalid_agent_host".to_string(), msg))?;
            let skill_mode = if skill_only {
                SkillMode::SkillOnly
            } else if with_skill {
                SkillMode::WithSkill
            } else {
                SkillMode::None
            };
            Command::AgentConnect {
                host,
                server_name,
                config_path,
                skill_path,
                skill_mode,
                dry_run,
            }
        }
        Some("agent-status") => {
            let host = match positional.into_iter().next() {
                Some(raw) if !raw.eq_ignore_ascii_case("all") => Some(
                    AgentHost::parse(&raw)
                        .map_err(|msg| ("invalid_agent_host".to_string(), msg))?,
                ),
                _ => None,
            };
            Command::AgentStatus {
                host,
                server_name,
                config_path,
                skill_path,
            }
        }
        Some("agent-disconnect") => {
            let raw_host = positional.into_iter().next().ok_or_else(|| {
                (
                    "missing_argument".to_string(),
                    "agent-disconnect requires a <host> argument (claude, codex, antigravity, or cursor)".to_string(),
                )
            })?;
            let host = AgentHost::parse(&raw_host)
                .map_err(|msg| ("invalid_agent_host".to_string(), msg))?;
            let skill_mode = if skill_only {
                SkillMode::SkillOnly
            } else if with_skill {
                SkillMode::WithSkill
            } else {
                SkillMode::None
            };
            Command::AgentDisconnect {
                host,
                server_name,
                config_path,
                skill_path,
                skill_mode,
                dry_run,
            }
        }
        Some("demo") => Command::Demo { keep },
        Some("adapter-test") => {
            let binary = positional.into_iter().next().ok_or_else(|| {
                (
                    "missing_argument".to_string(),
                    "adapter-test requires a <binary> path to a sirius.adapter.v1 executable"
                        .to_string(),
                )
            })?;
            Command::AdapterTest {
                binary: PathBuf::from(binary),
            }
        }
        Some(other) => {
            return Err((
                "unknown_command".to_string(),
                format!("unrecognized command: {other}"),
            ));
        }
    };

    Ok(ParsedArgs {
        root,
        format,
        no_daemon,
        trust_workspace_adapters,
        session,
        fresh,
        scopes,
        command,
    })
}

fn print_help() {
    println!(
        "sirius {TOOL_VERSION} ({PROTOCOL_VERSION}) — Agent-first semantic tooling layer for Rust, Go, and sirius.adapter.v1 plugins\n\n\
         USAGE:\n\
         \x20 sirius [OPTIONS] <COMMAND>\n\n\
         COMMANDS:\n\
         \x20 capabilities                Advertise the sirius.code.v1 contract and supported languages\n\
         \x20 doctor                      Read-only workspace and toolchain readiness check\n\
         \x20 sigs [SCOPE]                Emit compact, token-budgeted API skeletons (Rust, Go, external adapters)\n\
         \x20 explain <SYMBOL>            Focused view of a symbol (use --with-impact for callers/tests)\n\
         \x20 check                       Normalized compiler diagnostics, patches, deltas, and receipts\n\
         \x20 impact <SYMBOL>             Callers, references, and affected tests for a symbol (RA + go/types)\n\
         \x20 trust [SCOPE]               Authority and hazard ledger (--diff, --fail-on-hazards, --format markdown)\n\
         \x20 holes [SCOPE]               Locate typed holes (todo!/unimplemented!, Go panic/sirius:hole/todo[T])\n\
         \x20 test                        Run deterministic tests (--affected, --scope, --since, Develish receipts)\n\
         \x20 profile [check|init]        Check or initialize the agent-friendly dialect profile\n\
         \x20 review                      PR governance summary: trust --diff + profile + holes (--format markdown)\n\
         \x20 daemon [status|start|stop]  Warm analysis daemons (start: Rust; TypeScript auto-starts)\n\
         \x20 adapter-test <BINARY>       Verify a sirius.adapter.v1 external language adapter plugin\n\
         \x20 agent-connect <HOST>        Register sirius-mcp with claude, codex, antigravity, or cursor\n\
         \x20 agent-status [HOST]         Inspect sirius-mcp registration status\n\
         \x20 agent-disconnect <HOST>     Remove sirius-mcp from an agent host configuration\n\
         \x20 demo                        Run a self-contained 10-second Rust + Go sandbox walkthrough\n\n\
         OPTIONS:\n\
         \x20 -r, --root <PATH>           Explicit workspace root (overrides auto-discovery and $SIRIUS_ROOT)\n\
         \x20 --scope <PATH>              Repeatable lane/path prefix filter (or comma-separated $SIRIUS_SCOPE)\n\
         \x20 --package-only              For `check`, resolve --scope paths to Cargo/Go packages (avoids full --workspace);\n\
         \x20                             for `profile check` and `review`, limit Rust profile compilation likewise\n\
         \x20 -p, --package <PKG>         Repeatable package selector: Cargo crate or Go package for `check` (e.g. `my-cli`, `./pkg/api`),\n\
         \x20                             Cargo crate for `profile check` and `review`\n\
         \x20 --budget <TOKENS>           Token budget for context-packed outputs\n\
         \x20 --lang <LANG>               Restrict query to a language (rust, go, or external adapter id)\n\
         \x20 --since <SNAPSHOT_ID>       Return only deltas since a prior check/test snapshot\n\
         \x20 --diff                      For `trust`, report only findings on added lines vs HEAD/--base\n\
         \x20 --base <REF>                Git base ref/SHA for `trust --diff` or `review` (default: HEAD)\n\
         \x20 --affected                  For `test`, run only crates/packages affected by current Git diff\n\
         \x20 --with-impact               For `explain`, also attach semantic callers and affected tests\n\
         \x20 --strict-provenance         Fail closed instead of falling back from lsp/compiler to ast_only\n\
         \x20 --compact                   Group sigs by file or impact locations by declaration to reduce tokens\n\
         \x20 --no-daemon                 Disable auto-warm Rust/TypeScript broker daemons (use one-shot cold analysis)\n\
         \x20 --trust-workspace-adapters  Authorize executing external adapters configured in workspace .sirius.toml\n\
         \x20 --session <ID>              Enable session delta cache & auto --since chaining (or $SIRIUS_SESSION)\n\
         \x20 --fresh                     Bypass session unchanged-elision/delta cache for full output\n\
         \x20 --fail-on-hazards           For `trust` or `review`, exit nonzero if advisory hazards appear (or scan is incomplete)\n\
         \x20 --fail-on-holes             For `review`, exit nonzero if open typed holes appear in diff\n\
         \x20 --strict-baseline           For `review`, gate on repo-wide profile violations & holes instead of diff-only\n\
         \x20 --scan-vendor               For `trust --diff` or `review`, also scan diff-changed Go vendor/ files\n\
         \x20 --dry-run                   Preview `agent-connect`/`agent-disconnect` without writing config\n\
         \x20 --with-skill                Also install/remove the bundled Sirius SKILL.md for the agent host\n\
         \x20 --skill-only                Install/remove only the bundled Sirius SKILL.md (skip MCP config)\n\
         \x20 --skill-path <PATH>         Override destination SKILL.md path for `agent-connect`/`agent-status`\n\
         \x20 --offline                   Pass --offline to cargo commands\n\
         \x20 --include-tests             Include test files and #[cfg(test)] items\n\
         \x20 --format <FMT>              Output format: json (default), text (alias: human), markdown, or develish-tool-result\n\
         \x20 --text, --human             Shorthand for --format text (compact plain text for agents and humans)\n\
         \x20 --markdown                  Shorthand for --format markdown\n\
         \x20 -h, --help                  Print help information\n\
         \x20 -V, --version               Print version information"
    );
}

pub(crate) fn emit_error(code: &str, message: &str, hint: Option<String>) -> ExitCode {
    let env = SiriusErrorEnvelope::new(code, message, hint);
    match serde_json::to_string(&env) {
        Ok(json) => eprintln!("{json}"),
        Err(_) => eprintln!("{{\"ok\":false,\"code\":\"{code}\",\"message\":\"{message}\"}}"),
    }
    ExitCode::FAILURE
}

pub(crate) fn print_json<T: serde::Serialize>(value: &T) -> Result<(), ExitCode> {
    match serde_json::to_string(value) {
        Ok(json) => {
            println!("{json}");
            Ok(())
        }
        Err(err) => Err(emit_error("serialize_failed", &err.to_string(), None)),
    }
}

pub(crate) fn emit_engine_error(err: &EngineError) -> ExitCode {
    emit_error(&err.code, &err.message, err.hint.clone())
}

fn build_engine() -> SiriusEngine {
    SiriusEngine::new(vec![Box::new(RustAdapter), Box::new(GoAdapter)])
}

fn emit_session_output<T, F>(
    tool: &str,
    out: &SessionOutput<T>,
    format: OutputFormat,
    print_human: F,
) -> ExitCode
where
    T: serde::Serialize,
    F: FnOnce(&T),
{
    if let Some(env) = &out.envelope {
        let sid = out.session_id.as_deref().unwrap_or("default");
        match out.kind {
            DeltaKind::Unchanged => {
                if matches!(format, OutputFormat::Human | OutputFormat::Markdown) {
                    let count = env
                        .get("item_count")
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(0);
                    println!(
                        "sirius {tool} [unchanged in session '{sid}' — {count} item(s) already in context; pass --fresh for full output]"
                    );
                } else if let Err(code) = print_json(env) {
                    return code;
                }
                return ExitCode::SUCCESS;
            }
            DeltaKind::PartialDelta => {
                if matches!(format, OutputFormat::Human | OutputFormat::Markdown) {
                    let unchanged = env
                        .get("unchanged_count")
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(0);
                    let changed = env
                        .get("added_or_changed")
                        .and_then(serde_json::Value::as_array)
                        .map(Vec::len)
                        .unwrap_or(0);
                    let removed = env
                        .get("removed")
                        .and_then(serde_json::Value::as_array)
                        .map(Vec::len)
                        .unwrap_or(0);
                    println!(
                        "sirius {tool} [session delta — {changed} changed/added, {removed} removed, {unchanged} unchanged in context; pass --fresh for full output]"
                    );
                    if let Ok(compact) = serde_json::to_string(env) {
                        println!("{compact}");
                    }
                } else if let Err(code) = print_json(env) {
                    return code;
                }
                return ExitCode::SUCCESS;
            }
            DeltaKind::Full => {}
        }
    }

    if matches!(format, OutputFormat::Human | OutputFormat::Markdown) {
        print_human(&out.report);
    } else if let Err(code) = print_json(&out.report) {
        return code;
    }
    ExitCode::SUCCESS
}

fn run_doctor(
    engine: &SiriusEngine,
    explicit_root: Option<&std::path::Path>,
    format: OutputFormat,
) -> ExitCode {
    let report = match engine.doctor(explicit_root) {
        Ok(r) => r,
        Err(err) => return emit_engine_error(&err),
    };
    if format == OutputFormat::Human {
        print_doctor_human(&report);
    } else if let Err(code) = print_json(&report) {
        return code;
    }
    if report.ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn run_sigs(
    engine: &SiriusEngine,
    explicit_root: Option<&std::path::Path>,
    mut req: SigsRequest,
    session: &SessionContext,
    format: OutputFormat,
) -> ExitCode {
    if format == OutputFormat::Human {
        req.compact = true;
    }
    match engine.sigs(explicit_root, req, session) {
        Ok(out) => emit_session_output("sigs", &out, format, print_sigs_human),
        Err(err) => emit_engine_error(&err),
    }
}

fn run_explain(
    engine: &SiriusEngine,
    explicit_root: Option<&std::path::Path>,
    req: ExplainRequest,
    session: &SessionContext,
    format: OutputFormat,
) -> ExitCode {
    match engine.explain(explicit_root, req, session) {
        Ok(out) => emit_session_output("explain", &out, format, print_explain_human),
        Err(err) => emit_engine_error(&err),
    }
}

fn run_check(
    engine: &SiriusEngine,
    explicit_root: Option<&std::path::Path>,
    req: CheckRequest,
    session: &SessionContext,
    format: OutputFormat,
) -> ExitCode {
    let report = match engine.check(explicit_root, req, session) {
        Ok(r) => r,
        Err(err) => return emit_engine_error(&err),
    };
    match format {
        OutputFormat::Human | OutputFormat::Markdown => print_check_human(&report),
        OutputFormat::DevelishToolResult => {
            let receipt = check_report_to_develish_receipt(&report);
            if let Err(code) = print_json(&receipt) {
                return code;
            }
        }
        OutputFormat::Json => {
            if let Err(code) = print_json(&report) {
                return code;
            }
        }
    }
    if report.ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn run_trust(
    engine: &SiriusEngine,
    explicit_root: Option<&std::path::Path>,
    req: TrustRequest,
    session: &SessionContext,
    format: OutputFormat,
) -> ExitCode {
    let base_label = req.base.clone();
    let (out, duration_ms) = match engine.trust(explicit_root, req, session) {
        Ok(res) => res,
        Err(err) => return emit_engine_error(&err),
    };
    let ok = out.report.ok;
    if format == OutputFormat::DevelishToolResult {
        let receipt = trust_report_to_develish_receipt(&out.report, duration_ms);
        if let Err(code) = print_json(&receipt) {
            return code;
        }
        return if ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    if format == OutputFormat::Markdown {
        print!(
            "{}",
            render_trust_markdown(&out.report, base_label.as_deref())
        );
        return if ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    let code = emit_session_output("trust", &out, format, print_trust_human);
    if code != ExitCode::SUCCESS || !ok {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn render_trust_markdown(report: &TrustReport, base_ref: Option<&str>) -> String {
    let mut out = String::new();
    let badge = if !report.ok {
        "FAIL".to_string()
    } else if report.incomplete {
        "INCOMPLETE".to_string()
    } else if report.diff_only && report.added_count > 0 {
        let noun = if report.added_count == 1 {
            "new hazard"
        } else {
            "new hazards"
        };
        format!("ADVISORY — {} {noun}", report.added_count)
    } else if !report.diff_only && report.existing_count > 0 {
        let noun = if report.existing_count == 1 {
            "hazard"
        } else {
            "hazards"
        };
        format!("ADVISORY — {} {noun}", report.existing_count)
    } else {
        "PASS".to_string()
    };
    let scope = if report.diff_only {
        match base_ref {
            Some(b) => format!("diff vs `{b}`"),
            None => "diff vs `HEAD`".to_string(),
        }
    } else {
        "workspace".to_string()
    };

    out.push_str(&format!(
        "## Sirius Trust Audit (Read-Only) — **{badge}**\n\n"
    ));
    let langs_summary = if report.languages.is_empty() {
        "none".to_string()
    } else {
        report
            .languages
            .iter()
            .map(|l| l.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    out.push_str(&format!(
        "Scope: {scope} · Languages: `{langs_summary}` · Contract: `{}` · Mode: `read-only AST/diff` (no project code compiled or executed)\n\n",
        report.contract
    ));
    if report.incomplete {
        out.push_str(&format!(
            "> **INCOMPLETE SCAN:** {} file(s)/subtree(s) could not be read or parsed.\n\n",
            report.warnings.len()
        ));
    }
    if let Some(cov) = &report.diff_coverage {
        if cov.analyzed_source_files == 0 && cov.unsupported_source_files > 0 {
            let exts: Vec<String> = cov
                .unsupported_by_extension
                .iter()
                .map(|(ext, count)| format!("`{ext}` ({count})"))
                .collect();
            out.push_str(&format!(
                "> **COVERAGE NOTE:** No changed source files matched active language adapters (`{langs_summary}`). {} changed source file(s) outside active language coverage ({}) were not scanned.\n\n",
                cov.unsupported_source_files,
                exts.join(", ")
            ));
        }
    }

    out.push_str("| Metric | Count | Notes |\n");
    out.push_str("| :--- | :---: | :--- |\n");
    if report.diff_only {
        out.push_str(&format!(
            "| New advisory hazards (`trust --diff`) | **{}** | {} pre-existing baseline findings outside diff |\n",
            report.added_count, report.existing_count
        ));
    } else {
        out.push_str(&format!(
            "| Advisory hazards (`trust`) | **{}** | Full workspace scan |\n",
            report.existing_count
        ));
    }
    if !report.coverage_gaps.is_empty() {
        out.push_str(&format!(
            "| Coverage gaps | **{}** | Operations unavailable for present languages: {} |\n",
            report.coverage_gaps.len(),
            report.coverage_gaps.join("; ")
        ));
    }
    if let Some(cov) = &report.diff_coverage {
        if cov.unsupported_source_files > 0 {
            let exts: Vec<String> = cov
                .unsupported_by_extension
                .iter()
                .map(|(ext, count)| format!("`{ext}` ({count})"))
                .collect();
            out.push_str(&format!(
                "| Diff source coverage | **{} analyzed / {} unsupported** | Unsupported source extensions not scanned: {} |\n",
                cov.analyzed_source_files,
                cov.unsupported_source_files,
                exts.join(", ")
            ));
        }
    }
    if report.skipped_symlinks > 0 || report.excluded_dirs_with_sources > 0 {
        out.push_str(&format!(
            "| Skipped entries | **{}** | {} skipped symlink(s), {} excluded dir(s) containing source files |\n",
            report.skipped_symlinks + report.excluded_dirs_with_sources,
            report.skipped_symlinks,
            report.excluded_dirs_with_sources
        ));
    }
    if !report.changed_unscanned_files.is_empty() {
        let preview: Vec<&str> = report
            .changed_unscanned_files
            .iter()
            .take(5)
            .map(String::as_str)
            .collect();
        let more = if report.changed_unscanned_files.len() > 5 {
            format!(", …+{} more", report.changed_unscanned_files.len() - 5)
        } else {
            String::new()
        };
        out.push_str(&format!(
            "| Changed unscanned files | **{}** | `{}`{more} (pass `--scan-vendor` to scan Go vendor changes) |\n",
            report.changed_unscanned_files.len(),
            preview.join("`, `")
        ));
    }
    out.push('\n');

    if !report.findings.is_empty() {
        let heading = if report.diff_only {
            "### New Advisory Hazards"
        } else {
            "### Advisory Hazards"
        };
        out.push_str(&format!("{heading}\n\n"));
        out.push_str("| Category | Location | Signal |\n");
        out.push_str("| :--- | :--- | :--- |\n");
        for h in report.findings.iter().take(30) {
            let reason = h.reason.replace('|', "\\|");
            out.push_str(&format!(
                "| `{}` | `{}:{}` | {} |\n",
                h.category.as_str(),
                h.file,
                h.line,
                reason
            ));
        }
        if report.findings.len() > 30 {
            out.push_str(&format!(
                "\n*…and {} additional hazard(s). Run `sirius trust --diff` locally for the full list.*\n",
                report.findings.len() - 30
            ));
        }
        out.push('\n');
    }

    if !report.warnings.is_empty() {
        out.push_str("### Incomplete Scan Warnings\n\n");
        for w in report.warnings.iter().take(20) {
            out.push_str(&format!("- {}\n", w.replace('\n', " ")));
        }
        out.push('\n');
    }

    out.push_str(&format!("> *{}*\n", report.advisory_note));
    out
}

fn run_impact(
    engine: &SiriusEngine,
    explicit_root: Option<&std::path::Path>,
    req: ImpactRequest,
    session: &SessionContext,
    format: OutputFormat,
) -> ExitCode {
    match engine.impact(explicit_root, req, session) {
        Ok(out) => emit_session_output("impact", &out, format, print_impact_human),
        Err(err) => emit_engine_error(&err),
    }
}

fn run_holes(
    engine: &SiriusEngine,
    explicit_root: Option<&std::path::Path>,
    req: HolesRequest,
    session: &SessionContext,
    format: OutputFormat,
) -> ExitCode {
    match engine.holes(explicit_root, req, session) {
        Ok(out) => emit_session_output("holes", &out, format, print_holes_human),
        Err(err) => emit_engine_error(&err),
    }
}

fn print_holes_human(report: &HolesReport) {
    println!(
        "sirius holes ({}/{} holes, ~{}/{} tokens)",
        report.shown_holes, report.total_holes, report.used_tokens, report.budget_tokens
    );
    for h in &report.holes {
        let name = h
            .hole_name
            .as_deref()
            .map(|n| format!(" ?{n}"))
            .unwrap_or_default();
        let ty = h
            .expected_type
            .as_deref()
            .map(|t| format!(" -> {t}"))
            .unwrap_or_default();
        let enc = h
            .enclosing_symbol
            .as_deref()
            .map(|e| format!(" in {e}"))
            .unwrap_or_default();
        println!("  {}:{} [{}]{name}{ty}{enc}", h.file, h.line, h.kind);
        if !h.in_scope_locals.is_empty() {
            println!("    locals: {}", h.in_scope_locals.join(", "));
        }
    }
    for w in &report.warnings {
        println!("  warning: {w}");
    }
}

fn run_test(
    engine: &SiriusEngine,
    explicit_root: Option<&std::path::Path>,
    req: TestRequest,
    session: &SessionContext,
    format: OutputFormat,
) -> ExitCode {
    let report = match engine.test(explicit_root, req, session) {
        Ok(r) => r,
        Err(err) => return emit_engine_error(&err),
    };
    match format {
        OutputFormat::Human | OutputFormat::Markdown => {
            let status_tag = match report.status.as_str() {
                "failed" => "FAIL",
                "no_targets" => "NO_TARGETS",
                "incomplete" => "INCOMPLETE",
                _ => "PASS",
            };
            println!(
                "sirius test [{status_tag}] passed={} failed={} ignored={} snapshot={} ({}ms) [raw: {}]",
                report.passed,
                report.failed,
                report.ignored,
                report.snapshot_id,
                report.duration_ms,
                report.artifact_ref
            );
            if !report.selected_targets.is_empty() {
                println!("  targets: {}", report.selected_targets.join(", "));
            }
            for w in &report.warnings {
                println!("  [WARN] {w}");
            }
            for f in &report.failures {
                let loc = match (&f.file, f.line) {
                    (Some(file), Some(line)) => format!(" ({file}:{line})"),
                    _ => String::new(),
                };
                println!("  FAIL {}{loc}:", f.name);
                for line in f.excerpt.lines().take(6) {
                    println!("    {line}");
                }
            }
        }
        OutputFormat::DevelishToolResult => {
            let receipt = test_report_to_develish_receipt(&report);
            if let Err(code) = print_json(&receipt) {
                return code;
            }
        }
        OutputFormat::Json => {
            if let Err(code) = print_json(&report) {
                return code;
            }
        }
    }
    if report.ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn run_profile(
    engine: &SiriusEngine,
    explicit_root: Option<&std::path::Path>,
    req: ProfileRequest,
    format: OutputFormat,
) -> ExitCode {
    let (report, duration_ms) = match engine.profile(explicit_root, req) {
        Ok(res) => res,
        Err(err) => return emit_engine_error(&err),
    };
    if report.action == "init" {
        if format == OutputFormat::Human {
            println!(
                "Initialized Sirius dialect profile at {}/.sirius.toml",
                report.root
            );
        } else if let Err(code) = print_json(&report) {
            return code;
        }
        return ExitCode::SUCCESS;
    }
    match format {
        OutputFormat::Human | OutputFormat::Markdown => {
            let status = match report.status.as_str() {
                "no_targets" => "NO_TARGETS",
                "failed" => "FAIL",
                "passed" => "PASS",
                _ if report.ok => "PASS",
                _ => "FAIL",
            };
            println!(
                "sirius profile check [{status}] violations={} (~{}/{} tokens)",
                report.violation_count, report.used_tokens, report.budget_tokens
            );
            if !report.selected_targets.is_empty() {
                println!("  targets: {}", report.selected_targets.join(", "));
            }
            for f in &report.findings {
                let loc = match f.line {
                    Some(l) => format!("{}:{l}", f.file),
                    None => f.file.clone(),
                };
                println!("  [{}] {} — {}", f.rule, loc, f.message);
            }
            for w in &report.warnings {
                println!("  warning: {w}");
            }
        }
        OutputFormat::DevelishToolResult => {
            let receipt = profile_report_to_develish_receipt(&report, duration_ms);
            if let Err(code) = print_json(&receipt) {
                return code;
            }
        }
        OutputFormat::Json => {
            if let Err(code) = print_json(&report) {
                return code;
            }
        }
    }
    if report.ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn find_ts_adapter_on_path() -> Option<std::path::PathBuf> {
    let path_env = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_env) {
        let candidate = dir.join("sirius-adapter-typescript");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn invoke_ts_daemon_flag(flag: &str) -> Option<serde_json::Value> {
    let bin = find_ts_adapter_on_path()?;
    let mut cmd = std::process::Command::new(bin);
    cmd.arg(flag);
    let output = sirius_core::policy::run_bounded_command(
        &mut cmd,
        None,
        std::time::Duration::from_secs(8),
        64 * 1024,
        16 * 1024,
        "sirius-adapter-typescript daemon control",
    )
    .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout.lines().find(|l| !l.trim().is_empty())?;
    serde_json::from_str::<serde_json::Value>(line).ok()
}

fn run_daemon(
    engine: &SiriusEngine,
    explicit_root: Option<&std::path::Path>,
    action: &str,
    idle_secs: u64,
    prewarm: bool,
    expected_identity: Option<sirius_core::root::RootIdentity>,
    format: OutputFormat,
) -> ExitCode {
    let ws = match engine.resolve_workspace(explicit_root) {
        Ok(ws) => ws,
        Err(err) => return emit_engine_error(&err),
    };
    if let Some(expected) = expected_identity {
        if let Err(err) = sirius_core::root::verify_root_identity(&ws.root, expected) {
            return emit_error("invalid_root", &err, None);
        }
        if let Some(actual) = ws.root_identity {
            if actual != expected {
                return emit_error(
                    "invalid_root",
                    &format!(
                        "workspace root {} identity changed before daemon start (expected dev={} ino={}, got dev={} ino={})",
                        ws.root.display(),
                        expected.dev,
                        expected.ino,
                        actual.dev,
                        actual.ino
                    ),
                    None,
                );
            }
        }
    }
    match action {
        "status" => {
            let info = sirius_rust::daemon::daemon_status(&ws.root);
            let ts_info = invoke_ts_daemon_flag("--daemon-status");
            let ts_running = ts_info
                .as_ref()
                .and_then(|v| v.get("running"))
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            if format == OutputFormat::Human {
                let state = match (info.running, &info.connection_error) {
                    (true, _) => "running",
                    (false, Some(_)) => "unreachable",
                    (false, None) => "stopped",
                };
                let pid_str = info.pid.map(|p| format!(" pid={p}")).unwrap_or_default();
                println!(
                    "sirius daemon [rust={state}{pid_str}] socket={} workspaces={}/{}",
                    info.socket.display(),
                    info.active_workspaces.len(),
                    info.max_workspaces
                );
                for active in &info.active_workspaces {
                    println!("  - {active}");
                }
                if let Some(err) = &info.connection_error {
                    println!("  - {err}");
                }
                if let Some(ts) = &ts_info {
                    let ts_state = if ts_running { "running" } else { "stopped" };
                    let ts_pid = ts
                        .get("pid")
                        .and_then(serde_json::Value::as_i64)
                        .map(|p| format!(" pid={p}"))
                        .unwrap_or_default();
                    let ts_sock = ts
                        .get("socket")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("");
                    let ts_ws = ts
                        .get("active_workspaces")
                        .and_then(serde_json::Value::as_array)
                        .map(|a| a.len())
                        .unwrap_or(0);
                    let ts_max = ts
                        .get("max_workspaces")
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(2);
                    println!(
                        "sirius daemon [typescript={ts_state}{ts_pid}] socket={ts_sock} workspaces={ts_ws}/{ts_max}"
                    );
                }
            } else {
                let mut report = serde_json::json!({
                    "ok": true,
                    "action": "status",
                    "running": info.running,
                    "pid": info.pid,
                    "socket": info.socket.display().to_string(),
                    "max_workspaces": info.max_workspaces,
                    "active_workspaces": info.active_workspaces,
                    "root": ws.root.display().to_string()
                });
                if let Some(err) = &info.connection_error {
                    report["connection_error"] = serde_json::json!(err);
                }
                if let Some(ts) = ts_info {
                    report["ts_daemon"] = ts;
                }
                println!("{report}");
            }
            ExitCode::SUCCESS
        }
        "start" => match sirius_rust::daemon::run_ra_daemon(
            &ws.root,
            expected_identity.or(ws.root_identity),
            idle_secs,
            prewarm,
        ) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => emit_error("daemon_failed", &e, None),
        },
        "stop" => {
            let rust_stopped = sirius_rust::daemon::stop_daemon(&ws.root);
            let ts_stopped = invoke_ts_daemon_flag("--daemon-stop")
                .and_then(|v| v.get("stopped").and_then(serde_json::Value::as_bool))
                .unwrap_or(false);
            if format == OutputFormat::Human {
                println!("sirius daemon stop (rust={rust_stopped}, typescript={ts_stopped})");
            } else {
                println!(
                    "{}",
                    serde_json::json!({
                        "ok": true,
                        "action": "stop",
                        "stopped": rust_stopped,
                        "ts_stopped": ts_stopped
                    })
                );
            }
            ExitCode::SUCCESS
        }
        other => emit_error(
            "invalid_daemon_action",
            &format!("unsupported daemon action: {other} (expected status, start, or stop)"),
            None,
        ),
    }
}

fn run_adapter_test(
    explicit_root: Option<&std::path::Path>,
    binary: &std::path::Path,
    format: OutputFormat,
) -> ExitCode {
    let ws_root = match explicit_root {
        Some(p) => p.to_path_buf(),
        None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    };
    let report = run_adapter_conformance(binary, &ws_root);
    if matches!(format, OutputFormat::Human | OutputFormat::Markdown) {
        let status = if report.ok { "PASS" } else { "FAIL" };
        println!(
            "sirius adapter-test [{status}] {} (protocol={}, lang={})",
            report.command,
            report.protocol,
            report.language.as_deref().unwrap_or("<unknown>")
        );
        for c in &report.checks {
            let tag = if c.passed { "PASS" } else { "FAIL" };
            println!("  [{tag}] {}: {}", c.id, c.detail);
        }
        println!(
            "  Note: adapter-test validates protocol, schema, determinism, and relative-root acceptance (not concurrent filesystem-race confinement)."
        );
    } else if let Err(code) = print_json(&report) {
        return code;
    }
    if report.ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

struct AgentConnectArgs<'a> {
    host: AgentHost,
    server_name: &'a str,
    config_path: Option<&'a std::path::Path>,
    skill_path: Option<&'a std::path::Path>,
    workspace_root: Option<&'a std::path::Path>,
    skill_mode: SkillMode,
    dry_run: bool,
}

fn run_agent_connect(args: AgentConnectArgs<'_>, format: OutputFormat) -> ExitCode {
    match agent_connect::connect_host(
        args.host,
        args.server_name,
        args.config_path,
        args.skill_path,
        args.workspace_root,
        args.skill_mode,
        args.dry_run,
    ) {
        Ok(report) => {
            if matches!(format, OutputFormat::Human | OutputFormat::Markdown) {
                println!("{}", report.message);
                if !report.command.is_empty() {
                    println!("  command: {}", report.command);
                }
                if !report.args.is_empty() {
                    println!("  args:    {}", report.args.join(" "));
                }
                if let Some(sp) = &report.skill_path {
                    println!("  skill:   {sp}");
                }
            } else if let Err(code) = print_json(&report) {
                return code;
            }
            ExitCode::SUCCESS
        }
        Err(err) => emit_error("agent_connect_failed", &err, None),
    }
}

fn run_agent_disconnect(
    host: AgentHost,
    server_name: &str,
    config_path: Option<&std::path::Path>,
    skill_path: Option<&std::path::Path>,
    skill_mode: SkillMode,
    dry_run: bool,
    format: OutputFormat,
) -> ExitCode {
    match agent_connect::disconnect_host(
        host,
        server_name,
        config_path,
        skill_path,
        skill_mode,
        dry_run,
    ) {
        Ok(report) => {
            if matches!(format, OutputFormat::Human | OutputFormat::Markdown) {
                println!("{}", report.message);
            } else if let Err(code) = print_json(&report) {
                return code;
            }
            ExitCode::SUCCESS
        }
        Err(err) => emit_error("agent_disconnect_failed", &err, None),
    }
}

fn run_agent_status(
    host: Option<AgentHost>,
    server_name: &str,
    config_path: Option<&std::path::Path>,
    skill_path: Option<&std::path::Path>,
    format: OutputFormat,
) -> ExitCode {
    let hosts: Vec<AgentHost> = match host {
        Some(h) => vec![h],
        None => AgentHost::all().to_vec(),
    };
    let mut statuses = Vec::new();
    for h in hosts {
        let override_cfg = if host.is_some() { config_path } else { None };
        let override_skill = if host.is_some() { skill_path } else { None };
        match agent_connect::host_status(h, server_name, override_cfg, override_skill) {
            Ok(st) => statuses.push(st),
            Err(err) => return emit_error("agent_status_failed", &err, None),
        }
    }
    if matches!(format, OutputFormat::Human | OutputFormat::Markdown) {
        for st in &statuses {
            let state = if st.connected {
                "CONNECTED"
            } else if st.config_exists {
                "NOT CONNECTED"
            } else {
                "NO CONFIG"
            };
            let skill_tag = if st.skill_installed {
                if st.skill_up_to_date {
                    "skill=installed"
                } else {
                    "skill=outdated"
                }
            } else {
                "skill=absent"
            };
            println!(
                "  [{state:13}] {:11} ({}, {skill_tag}) — {}",
                st.host.as_str(),
                st.server_name,
                st.config_path
            );
        }
    } else {
        let payload = serde_json::json!({
            "ok": true,
            "server_name": server_name,
            "hosts": statuses,
        });
        if let Err(code) = print_json(&payload) {
            return code;
        }
    }
    ExitCode::SUCCESS
}

fn print_doctor_human(report: &DoctorReport) {
    println!(
        "sirius {} ({}) — {} [root: {}]",
        report.version, report.contract, report.status, report.root
    );
    for check in &report.checks {
        let tag = match check.status {
            CheckStatus::Pass => "PASS",
            CheckStatus::Warn => "WARN",
            CheckStatus::Fail => "FAIL",
        };
        let extra = check
            .version
            .as_deref()
            .or(check.path.as_deref())
            .map(|v| format!(" ({v})"))
            .unwrap_or_default();
        println!("  [{tag}] {}: {}{}", check.id, check.summary, extra);
    }
    if !report.next_actions.is_empty() {
        println!("Next actions:");
        for action in &report.next_actions {
            println!("  - {action}");
        }
    }
}

fn print_sigs_human(report: &SigsReport) {
    println!(
        "sirius sigs ({}/{} symbols, ~{}/{} tokens) [root: {}]",
        report.shown_symbols,
        report.total_symbols,
        report.used_tokens,
        report.budget_tokens,
        report.root
    );
    if let Some(files) = &report.files {
        for group in files {
            println!("\n{}:", group.file);
            for entry in &group.entries {
                println!("  {entry}");
            }
        }
    } else {
        let mut current_file = "";
        for sym in &report.symbols {
            if sym.file != current_file {
                current_file = &sym.file;
                println!("\n{current_file}:");
            }
            let doc_suffix = sym
                .doc
                .as_deref()
                .map(|d| format!("  // {d}"))
                .unwrap_or_default();
            println!("  L{}: {}{}", sym.line, sym.signature, doc_suffix);
        }
    }
    let omitted = report.total_symbols.saturating_sub(report.shown_symbols);
    if omitted > 0 {
        println!(
            "\nOmitted {omitted} symbol(s) due to budget. Narrow with a path scope or `sirius explain <symbol>`."
        );
    }
    for w in &report.warnings {
        println!("  warning: {w}");
    }
}

fn print_explain_human(report: &ExplainReport) {
    let inc = if report.incomplete {
        " [INCOMPLETE]"
    } else {
        ""
    };
    println!(
        "sirius explain {:?} ({}/{} matches, ~{}/{} tokens){inc}",
        report.query,
        report.shown_matches,
        report.total_matches,
        report.used_tokens,
        report.budget_tokens
    );
    if let Some(scope) = &report.scope_note {
        if report.total_matches == 0 {
            println!("  [scope] {scope}");
        }
    }
    for w in &report.warnings {
        println!("  [WARN] {w}");
    }
    for m in &report.matches {
        let label = match m.reference_provenance {
            Provenance::CompilerVerified | Provenance::LspResolved => "refs=",
            _ => "lexical name occurrences~",
        };
        println!(
            "\n{} [{:?}] {}:{} ({label}{})",
            m.symbol.qualified_name,
            m.symbol.kind,
            m.symbol.file,
            m.symbol.line,
            m.direct_reference_count
        );
        println!("  {}", m.symbol.signature);
        if let Some(doc) = &m.symbol.doc {
            println!("  doc: {doc}");
        }
        if !m.symbol.members.is_empty() {
            println!("  members:");
            for member in &m.symbol.members {
                println!("    - {member}");
            }
        }
    }
    if let Some(imp) = &report.impact {
        let timing = imp
            .cold_start_ms
            .map(|ms| format!(" latency={ms}ms"))
            .unwrap_or_default();
        println!(
            "\nImpact [{:?}{timing}] refs={}/{} files={} tests={}",
            imp.provenance,
            imp.references.len(),
            imp.total_references,
            imp.affected_files.len(),
            imp.affected_tests.len()
        );
        for w in &imp.warnings {
            println!("  [WARN] {w}");
        }
        for r in &imp.references {
            let enc = r
                .enclosing_symbol
                .as_deref()
                .map(|e| format!(" in {e}"))
                .unwrap_or_default();
            let test_tag = if r.is_test { " [test]" } else { "" };
            println!("  {}:{}{enc}{test_tag}: {}", r.file, r.line, r.snippet);
        }
    }
}

fn print_check_human(report: &CheckReport) {
    let status = match report.status.as_str() {
        "invocation_failed" => "INVOCATION_FAILED",
        "no_targets" => "NO_TARGETS",
        "failed" => "FAIL",
        _ if report.ok => "PASS",
        _ => "FAIL",
    };
    println!(
        "sirius check [{status}] errors={} warnings={} snapshot={} ({}ms) [raw: {}]",
        report.error_count,
        report.warning_count,
        report.snapshot_id,
        report.duration_ms,
        report.artifact_ref
    );
    if !report.selected_targets.is_empty() {
        println!("  targets: {}", report.selected_targets.join(", "));
    }
    for w in &report.warnings {
        println!("  [WARN] {w}");
    }
    for inv_err in &report.invocation_errors {
        println!("  [INVOCATION_ERROR] {inv_err}");
    }
    if let Some(delta) = &report.delta {
        println!(
            "  delta since {}: resolved={} new={} persistent={}",
            delta.since, delta.resolved_count, delta.new_count, delta.persistent_count
        );
    }
    for d in &report.diagnostics {
        let loc = match (&d.file, d.line) {
            (Some(f), Some(l)) => format!("{f}:{l}"),
            (Some(f), None) => f.clone(),
            _ => "<workspace>".to_string(),
        };
        let code = d
            .code
            .as_deref()
            .map(|c| format!("[{c}] "))
            .unwrap_or_default();
        println!("  {:?} {} {}{}", d.severity, loc, code, d.message);
        for p in &d.patches {
            println!(
                "    patch ({}) {}:{} -> {:?}",
                p.applicability, p.file, p.line_start, p.replacement
            );
        }
    }
    if !report.attached_signatures.is_empty() {
        println!("Attached signatures:");
        for s in &report.attached_signatures {
            println!("  - {} ({}:{}): {}", s.symbol, s.file, s.line, s.signature);
        }
    }
}

fn print_trust_human(report: &TrustReport) {
    let mode = if report.diff_only {
        "diff-added"
    } else {
        "full"
    };
    println!(
        "sirius trust [{mode}] shown={} added={} existing={} (~{}/{} tokens)",
        report.shown_findings,
        report.added_count,
        report.existing_count,
        report.used_tokens,
        report.budget_tokens
    );
    if !report.languages.is_empty() {
        let langs: Vec<&str> = report.languages.iter().map(|l| l.as_str()).collect();
        println!("  languages: {}", langs.join(", "));
    }
    if !report.coverage_gaps.is_empty() {
        println!("  coverage_gaps: {}", report.coverage_gaps.join("; "));
    }
    if let Some(cov) = &report.diff_coverage {
        if cov.unsupported_source_files > 0 {
            let exts: Vec<String> = cov
                .unsupported_by_extension
                .iter()
                .map(|(ext, count)| format!("{ext}={count}"))
                .collect();
            println!(
                "  diff_coverage: analyzed_sources={} unsupported_sources={} ({})",
                cov.analyzed_source_files,
                cov.unsupported_source_files,
                exts.join(", ")
            );
            if cov.analyzed_source_files == 0 {
                println!(
                    "  note: 0 changed source files matched active language adapters; unsupported changes were not scanned."
                );
            }
        }
    }
    if !report.by_category.is_empty() {
        let summary: Vec<String> = report
            .by_category
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        println!("  categories: {}", summary.join(", "));
    }
    for f in &report.findings {
        println!(
            "  [{}] {}:{} — {} ({})",
            f.category.as_str(),
            f.file,
            f.line,
            f.reason,
            f.snippet
        );
    }
    if report.skipped_symlinks > 0 || report.excluded_dirs_with_sources > 0 {
        println!(
            "  coverage: skipped_symlinks={} excluded_dirs_with_sources={}",
            report.skipped_symlinks, report.excluded_dirs_with_sources
        );
    }
    if !report.changed_unscanned_files.is_empty() {
        println!(
            "  changed_unscanned_files ({}): {}",
            report.changed_unscanned_files.len(),
            report.changed_unscanned_files.join(", ")
        );
    }
    for w in &report.warnings {
        println!("  warning: {w}");
    }
}

fn print_impact_human(report: &ImpactReport) {
    let target_desc = report
        .target
        .as_ref()
        .map(|t| format!("{} ({}:{})", t.qualified_name, t.file, t.line))
        .unwrap_or_else(|| report.query.clone());
    let timing = report
        .cold_start_ms
        .map(|ms| format!(" latency={ms}ms"))
        .unwrap_or_default();
    println!(
        "sirius impact {target_desc} [{:?}{timing}] refs={}/{} files={} tests={}",
        report.provenance,
        report.shown_references,
        report.total_references,
        report
            .affected_file_count
            .unwrap_or(report.affected_files.len()),
        report
            .affected_test_count
            .unwrap_or(report.affected_tests.len())
    );
    for w in &report.warnings {
        println!("  [WARN] {w}");
    }
    for r in &report.references {
        let enc = r
            .enclosing_symbol
            .as_deref()
            .map(|e| format!(" in {e}"))
            .unwrap_or_default();
        let test_tag = if r.is_test { " [test]" } else { "" };
        println!("  {}:{}{enc}{test_tag}: {}", r.file, r.line, r.snippet);
    }
    if let Some(groups) = &report.reference_groups {
        for group in groups {
            let site = &group.context;
            let positions = group
                .positions
                .iter()
                .map(|[line, column]| format!("{line}:{column}"))
                .collect::<Vec<_>>()
                .join(", ");
            let signature = site
                .declaration
                .as_ref()
                .map(|decl| decl.signature.as_str())
                .filter(|signature| !signature.is_empty())
                .or(site.enclosing_symbol.as_deref())
                .unwrap_or("");
            let test = if site.is_test { " [test]" } else { "" };
            println!("  {}{test} {signature} [{positions}]", site.file);
        }
    }
}

fn main() -> ExitCode {
    let parsed = match parse_args(std::env::args()) {
        Ok(args) => args,
        Err((code, msg)) => {
            return emit_error(
                &code,
                &msg,
                Some("Run `sirius --help` for usage.".to_string()),
            );
        }
    };

    if parsed.no_daemon {
        std::env::set_var("SIRIUS_NO_DAEMON", "1");
    }
    if parsed.trust_workspace_adapters {
        std::env::set_var("SIRIUS_TRUST_WORKSPACE_ADAPTERS", "1");
    }
    if let Some(sid) = &parsed.session {
        std::env::set_var("SIRIUS_SESSION", sid);
    }
    if parsed.fresh {
        std::env::set_var("SIRIUS_FRESH", "1");
    }

    let engine = build_engine();
    let session = SessionContext::from_env();

    match parsed.command {
        Command::Help => {
            print_help();
            ExitCode::SUCCESS
        }
        Command::Version => {
            println!("sirius {TOOL_VERSION} ({PROTOCOL_VERSION})");
            ExitCode::SUCCESS
        }
        Command::Capabilities => {
            let cap = engine.capabilities();
            if parsed.format == OutputFormat::Human {
                println!(
                    "sirius {} ({}) — mode: {}",
                    cap.version, cap.contract, cap.mode
                );
                println!("  languages: {:?}", cap.languages);
                for a in &cap.first_party_adapters {
                    let install = if !a.npm_package.is_empty() {
                        format!("npm {}", a.npm_package)
                    } else if !a.pypi_package.is_empty() {
                        format!("PyPI {}", a.pypi_package)
                    } else {
                        "from checkout".to_string()
                    };
                    println!(
                        "  adapter: {} via `{}` ({}; separate install): {}",
                        a.language,
                        a.command,
                        install,
                        a.operations.join(", ")
                    );
                }
                println!("  implemented: {}", cap.implemented_commands.join(", "));
            } else if let Err(code) = print_json(&cap) {
                return code;
            }
            ExitCode::SUCCESS
        }
        Command::Doctor => run_doctor(&engine, parsed.root.as_deref(), parsed.format),
        Command::Sigs {
            scope,
            budget,
            lang,
            include_tests,
            compact,
        } => run_sigs(
            &engine,
            parsed.root.as_deref(),
            SigsRequest {
                scope,
                scopes: parsed.scopes,
                budget,
                lang,
                include_tests,
                compact,
            },
            &session,
            parsed.format,
        ),
        Command::Explain {
            symbol,
            budget,
            lang,
            include_tests,
            with_impact,
            strict_provenance,
        } => run_explain(
            &engine,
            parsed.root.as_deref(),
            ExplainRequest {
                query: symbol,
                budget,
                lang,
                include_tests,
                with_impact,
                strict_provenance,
            },
            &session,
            parsed.format,
        ),
        Command::Check {
            since,
            budget,
            lang,
            offline,
            package_only,
            packages,
        } => run_check(
            &engine,
            parsed.root.as_deref(),
            CheckRequest {
                since,
                scopes: parsed.scopes,
                budget,
                lang,
                offline,
                package_only,
                packages,
            },
            &session,
            parsed.format,
        ),
        Command::Trust {
            scope,
            diff_only,
            base,
            budget,
            lang,
            include_tests,
            scan_vendor,
            fail_on_hazards,
        } => run_trust(
            &engine,
            parsed.root.as_deref(),
            TrustRequest {
                scope,
                scopes: parsed.scopes,
                diff_only,
                base,
                budget,
                lang,
                include_tests,
                scan_vendor,
                fail_on_hazards,
            },
            &session,
            parsed.format,
        ),
        Command::Impact {
            symbol,
            budget,
            lang,
            strict_provenance,
            compact,
        } => run_impact(
            &engine,
            parsed.root.as_deref(),
            ImpactRequest {
                query: symbol,
                budget,
                lang,
                strict_provenance,
                compact,
            },
            &session,
            parsed.format,
        ),
        Command::Holes {
            scope,
            budget,
            lang,
            include_tests,
        } => run_holes(
            &engine,
            parsed.root.as_deref(),
            HolesRequest {
                scope,
                scopes: parsed.scopes,
                budget,
                lang,
                include_tests,
            },
            &session,
            parsed.format,
        ),
        Command::Test {
            affected,
            since,
            budget,
            lang,
            offline,
        } => run_test(
            &engine,
            parsed.root.as_deref(),
            TestRequest {
                affected_only: affected,
                since,
                scopes: parsed.scopes,
                budget,
                lang,
                offline,
            },
            &session,
            parsed.format,
        ),
        Command::Profile {
            action,
            force,
            budget,
            lang,
            offline,
            package_only,
            packages,
        } => run_profile(
            &engine,
            parsed.root.as_deref(),
            ProfileRequest {
                action,
                force,
                scopes: parsed.scopes,
                budget,
                lang,
                offline,
                package_only,
                packages,
            },
            parsed.format,
        ),
        Command::Review {
            base,
            lang,
            offline,
            include_tests,
            fail_on_hazards,
            fail_on_holes,
            strict_baseline,
            scan_vendor,
            package_only,
            packages,
        } => review::run_review(
            &engine,
            parsed.root.as_deref(),
            ReviewRequest {
                base,
                scopes: parsed.scopes,
                lang,
                offline,
                include_tests,
                fail_on_hazards,
                fail_on_holes,
                strict_baseline,
                scan_vendor,
                package_only,
                packages,
            },
            parsed.format,
        ),
        Command::Daemon {
            action,
            idle_secs,
            no_prewarm,
            expected_root_dev,
            expected_root_ino,
        } => {
            let expected_identity = match (expected_root_dev, expected_root_ino) {
                (Some(dev), Some(ino)) => Some(sirius_core::root::RootIdentity { dev, ino }),
                (None, None) => None,
                _ => {
                    return emit_error(
                        "invalid_root_identity",
                        "--expected-root-dev and --expected-root-ino must be specified together",
                        None,
                    );
                }
            };
            run_daemon(
                &engine,
                parsed.root.as_deref(),
                &action,
                idle_secs,
                !no_prewarm,
                expected_identity,
                parsed.format,
            )
        }
        Command::AdapterTest { binary } => {
            run_adapter_test(parsed.root.as_deref(), &binary, parsed.format)
        }
        Command::AgentConnect {
            host,
            server_name,
            config_path,
            skill_path,
            skill_mode,
            dry_run,
        } => run_agent_connect(
            AgentConnectArgs {
                host,
                server_name: &server_name,
                config_path: config_path.as_deref(),
                skill_path: skill_path.as_deref(),
                workspace_root: parsed.root.as_deref(),
                skill_mode,
                dry_run,
            },
            parsed.format,
        ),
        Command::AgentStatus {
            host,
            server_name,
            config_path,
            skill_path,
        } => run_agent_status(
            host,
            &server_name,
            config_path.as_deref(),
            skill_path.as_deref(),
            parsed.format,
        ),
        Command::AgentDisconnect {
            host,
            server_name,
            config_path,
            skill_path,
            skill_mode,
            dry_run,
        } => run_agent_disconnect(
            host,
            &server_name,
            config_path.as_deref(),
            skill_path.as_deref(),
            skill_mode,
            dry_run,
            parsed.format,
        ),
        Command::Demo { keep } => demo::run_demo(keep),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sirius_core::engine::path_matches_scopes;

    #[test]
    fn parses_doctor_with_root_and_human() {
        let args = vec![
            "sirius".into(),
            "--root".into(),
            "/tmp/repo".into(),
            "doctor".into(),
            "--human".into(),
        ];
        let parsed = parse_args(args).unwrap();
        assert_eq!(parsed.command, Command::Doctor);
        assert_eq!(parsed.root, Some(PathBuf::from("/tmp/repo")));
        assert_eq!(parsed.format, OutputFormat::Human);

        let text_flag =
            parse_args(vec!["sirius".into(), "doctor".into(), "--text".into()]).unwrap();
        assert_eq!(text_flag.format, OutputFormat::Human);
        let text_fmt = parse_args(vec![
            "sirius".into(),
            "doctor".into(),
            "--format".into(),
            "text".into(),
        ])
        .unwrap();
        assert_eq!(text_fmt.format, OutputFormat::Human);
    }

    #[test]
    fn parses_sigs_with_scope_budget_and_lang() {
        let args = vec![
            "sirius".into(),
            "sigs".into(),
            "crates/sirius-core".into(),
            "--budget".into(),
            "800".into(),
            "--lang".into(),
            "rust".into(),
        ];
        let parsed = parse_args(args).unwrap();
        assert_eq!(
            parsed.command,
            Command::Sigs {
                scope: Some("crates/sirius-core".into()),
                budget: 800,
                lang: Some(Language::Rust),
                include_tests: false,
                compact: false,
            }
        );

        let compact_sigs = parse_args(vec![
            "sirius".into(),
            "sigs".into(),
            "--compact".into(),
            "--budget".into(),
            "600".into(),
        ])
        .unwrap();
        assert_eq!(
            compact_sigs.command,
            Command::Sigs {
                scope: None,
                budget: 600,
                lang: None,
                include_tests: false,
                compact: true,
            }
        );
    }

    #[test]
    fn parses_check_with_since_and_develish_format() {
        let args = vec![
            "sirius".into(),
            "check".into(),
            "--since".into(),
            "SNAP-abc123".into(),
            "--offline".into(),
            "--format".into(),
            "develish-tool-result".into(),
        ];
        let parsed = parse_args(args).unwrap();
        assert_eq!(parsed.format, OutputFormat::DevelishToolResult);
        assert_eq!(
            parsed.command,
            Command::Check {
                since: Some("SNAP-abc123".into()),
                budget: DEFAULT_CHECK_BUDGET,
                lang: None,
                offline: true,
                package_only: false,
                packages: Vec::new(),
            }
        );

        let pkg = parse_args(vec![
            "sirius".into(),
            "check".into(),
            "--scope".into(),
            "crates/sample-cli".into(),
            "--package-only".into(),
            "-p".into(),
            "sample-core".into(),
            "--package=sample-cli".into(),
        ])
        .unwrap();
        assert_eq!(pkg.scopes, vec!["crates/sample-cli"]);
        assert_eq!(
            pkg.command,
            Command::Check {
                since: None,
                budget: DEFAULT_CHECK_BUDGET,
                lang: None,
                offline: false,
                package_only: true,
                packages: vec!["sample-core".into(), "sample-cli".into()],
            }
        );
    }

    #[test]
    fn parses_trust_diff_impact_holes_test_and_profile() {
        let t = parse_args(vec!["sirius".into(), "trust".into(), "--diff".into()]).unwrap();
        assert!(matches!(
            t.command,
            Command::Trust {
                diff_only: true,
                ..
            }
        ));

        let imp = parse_args(vec![
            "sirius".into(),
            "impact".into(),
            "WorkspaceRoot".into(),
            "--strict-provenance".into(),
        ])
        .unwrap();
        assert!(matches!(
            imp.command,
            Command::Impact {
                strict_provenance: true,
                ..
            }
        ));

        let h = parse_args(vec!["sirius".into(), "holes".into(), "crates/".into()]).unwrap();
        assert!(matches!(h.command, Command::Holes { scope: Some(_), .. }));

        let tst = parse_args(vec!["sirius".into(), "test".into(), "--affected".into()]).unwrap();
        assert!(matches!(tst.command, Command::Test { affected: true, .. }));

        let prof = parse_args(vec!["sirius".into(), "profile".into(), "init".into()]).unwrap();
        assert!(matches!(prof.command, Command::Profile { .. }));

        let exp = parse_args(vec![
            "sirius".into(),
            "explain".into(),
            "WorkspaceRoot".into(),
            "--with-impact".into(),
            "--strict-provenance".into(),
        ])
        .unwrap();
        assert!(matches!(
            exp.command,
            Command::Explain {
                with_impact: true,
                strict_provenance: true,
                ..
            }
        ));
    }

    #[test]
    fn rejects_unknown_command() {
        let args = vec!["sirius".into(), "bogus".into()];
        let err = parse_args(args).unwrap_err();
        assert_eq!(err.0, "unknown_command");
    }

    #[test]
    fn parses_repeatable_scopes_external_lang_and_adapter_test() {
        let parsed = parse_args(vec![
            "sirius".into(),
            "review".into(),
            "--scope".into(),
            "crates/lane_a".into(),
            "--scope=crates/lane_b/".into(),
            "--lang".into(),
            "python".into(),
        ])
        .unwrap();
        assert_eq!(parsed.scopes, vec!["crates/lane_a", "crates/lane_b/"]);
        assert!(matches!(
            parsed.command,
            Command::Review {
                lang: Some(Language::External(ref s)),
                ..
            } if s == "python"
        ));

        let at = parse_args(vec![
            "sirius".into(),
            "adapter-test".into(),
            "./examples/sirius-adapter-python".into(),
        ])
        .unwrap();
        assert_eq!(
            at.command,
            Command::AdapterTest {
                binary: PathBuf::from("./examples/sirius-adapter-python")
            }
        );
    }

    #[test]
    fn path_matches_scopes_handles_exact_and_prefix() {
        let scopes = vec!["./src/lane_a/".to_string(), "pkg/api.go".to_string()];
        assert!(path_matches_scopes("src/lane_a/mod.rs", &scopes));
        assert!(path_matches_scopes("src/lane_a", &scopes));
        assert!(path_matches_scopes("pkg/api.go", &scopes));
        assert!(!path_matches_scopes("src/lane_ab/mod.rs", &scopes));
        assert!(!path_matches_scopes("src/lane_b/mod.rs", &scopes));
        assert!(path_matches_scopes("anything.rs", &[]));
    }

    #[test]
    fn parses_agent_connect_skill_flags() {
        let with_skill = parse_args(vec![
            "sirius".into(),
            "agent-connect".into(),
            "claude".into(),
            "--with-skill".into(),
            "--skill-path".into(),
            "/tmp/custom/SKILL.md".into(),
        ])
        .unwrap();
        assert_eq!(
            with_skill.command,
            Command::AgentConnect {
                host: AgentHost::Claude,
                server_name: "sirius".to_string(),
                config_path: None,
                skill_path: Some(PathBuf::from("/tmp/custom/SKILL.md")),
                skill_mode: SkillMode::WithSkill,
                dry_run: false,
            }
        );

        let skill_only = parse_args(vec![
            "sirius".into(),
            "agent-disconnect".into(),
            "codex".into(),
            "--skill-only".into(),
            "--dry-run".into(),
        ])
        .unwrap();
        assert_eq!(
            skill_only.command,
            Command::AgentDisconnect {
                host: AgentHost::Codex,
                server_name: "sirius".to_string(),
                config_path: None,
                skill_path: None,
                skill_mode: SkillMode::SkillOnly,
                dry_run: true,
            }
        );
    }
}
