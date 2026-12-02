#!/usr/bin/env python3
"""
Gate 3 Multi-Turn Interactive + Greenfield Evaluation Harness for Sirius.

Part A (Multi-Turn Turn 1 -> Turn 2 -> Turn 3 in ONE persistent agent conversation):
  - M1: modelcontextprotocol/rust-sdk (c78f276, 110,099 LOC Rust)
  - M2: mark3labs/mcp-go              (b61be14, 119,502 LOC Go)
  Tests warm daemon freshness on Turn 2 edits AND transparent session delta/unchanged elision.

Part B (Greenfield 0 -> ~300 LOC brand-new crate/module from spec):
  - GF-Rust: pure-stdlib Rust token-bucket rate limiter + config parser (>=6 tests)
  - GF-Go:   pure-stdlib Go bounded concurrent job queue + JSON config (>=6 tests)
  Independently grades functional tests + objective dialect profile/hazard/hole defects on BOTH arms.
"""

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

EVAL_REPOS_DIR = Path(
    os.environ.get("SIRIUS_EVAL_REPOS_DIR", Path(tempfile.gettempdir()) / "sirius-gate2")
)
RUST_SRC = EVAL_REPOS_DIR / "rust-sdk"
GO_SRC = EVAL_REPOS_DIR / "mcp-go"
WORK_ROOT = Path(
    os.environ.get("SIRIUS_EVAL_WORK_DIR", Path(tempfile.gettempdir()) / "sirius-gate3")
)
OUT_DIR = Path(__file__).resolve().parent
OUT_DIR.mkdir(parents=True, exist_ok=True)
WORK_ROOT.mkdir(parents=True, exist_ok=True)


def base_env(extra=None):
    env = os.environ.copy()
    env["PATH"] = f"{os.path.expanduser('~/.cargo/bin')}:{os.path.expanduser('~/.local/bin')}:{env.get('PATH', '')}"
    env.setdefault("TMPDIR", tempfile.gettempdir())
    env.setdefault("GOTMPDIR", env["TMPDIR"])
    if extra:
        env.update(extra)
    return env


def extract_json(text: str):
    text = (text or "").strip()
    try:
        o = json.loads(text)
        if isinstance(o, dict):
            return o
    except Exception:
        pass
    for cand in reversed(re.findall(r"\{[^{}]*(?:\{[^{}]*\}[^{}]*)*\}", text, re.S)):
        try:
            o = json.loads(cand)
            if isinstance(o, dict):
                return o
        except Exception:
            continue
    return None


def clone_local(src: Path, dst: Path):
    if dst.exists():
        shutil.rmtree(dst)
    subprocess.run(["git", "clone", "--quiet", str(src), str(dst)], check=True)
    subprocess.run(["git", "-C", str(dst), "config", "user.name", "Gate3 Eval"], check=True)
    subprocess.run(["git", "-C", str(dst), "config", "user.email", "gate3@example.com"], check=True)


def run_claude_turn(cwd: Path, prompt: str, resume_id=None, env_extra=None):
    t0 = time.monotonic()
    cmd = [
        "claude", "-p",
        "--output-format", "json",
        "--model", "sonnet",
        "--permission-mode", "bypassPermissions",
        "--allowedTools", "Bash,Read,Edit,Write,Grep,Glob",
    ]
    if resume_id:
        cmd.extend(["--resume", resume_id])
    cmd.extend(["--", prompt])

    proc = subprocess.run(cmd, cwd=str(cwd), capture_output=True, text=True, env=base_env(env_extra), timeout=300)
    wall_ms = int((time.monotonic() - t0) * 1000)

    sid = resume_id
    turns = 0
    in_tok = 0
    cached_tok = 0
    out_tok = 0
    cost = 0.0
    result = ""
    try:
        d = json.loads(proc.stdout)
        sid = d.get("session_id") or resume_id
        turns = int(d.get("num_turns") or 0)
        result = str(d.get("result") or "")
        cost = float(d.get("total_cost_usd") or 0.0)
        u = d.get("usage") or {}
        in_tok = int(u.get("input_tokens") or 0) + int(u.get("cache_creation_input_tokens") or 0)
        cached_tok = int(u.get("cache_read_input_tokens") or 0)
        out_tok = int(u.get("output_tokens") or 0)
    except Exception:
        result = proc.stdout.strip()

    return {
        "session_id": sid,
        "exit_code": proc.returncode,
        "wall_ms": wall_ms,
        "turns": turns,
        "input_tokens": in_tok + cached_tok,
        "uncached_input": in_tok,
        "cached_tokens": cached_tok,
        "output_tokens": out_tok,
        "total_tokens": in_tok + cached_tok + out_tok,
        "cost_usd": round(cost, 5),
        "final_text": result,
    }


def run_codex_turn(cwd: Path, prompt: str, resume_id=None, env_extra=None):
    t0 = time.monotonic()
    if resume_id:
        cmd = [
            "codex", "exec", "resume", "--json", "--skip-git-repo-check",
            resume_id, prompt,
        ]
    else:
        cmd = [
            "codex", "exec", "--json", "--sandbox", "workspace-write", "--skip-git-repo-check",
            "-C", str(cwd), prompt,
        ]
    try:
        proc = subprocess.run(cmd, cwd=str(cwd), capture_output=True, text=True, env=base_env(env_extra), timeout=300)
        wall_ms = int((time.monotonic() - t0) * 1000)
        stdout_text = proc.stdout
        rc = proc.returncode
        timed_out = False
    except subprocess.TimeoutExpired as e:
        wall_ms = int((time.monotonic() - t0) * 1000)
        stdout_text = (e.stdout.decode() if isinstance(e.stdout, bytes) else (e.stdout or ""))
        rc = 124
        timed_out = True

    sid = resume_id
    turns = 0
    tool_calls = 0
    in_tok = 0
    cached_tok = 0
    out_tok = 0
    final_text = ""

    for line in stdout_text.splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            ev = json.loads(line)
        except Exception:
            continue
        et = ev.get("type", "")
        if et == "thread.started":
            sid = ev.get("thread_id") or sid
        elif et == "turn.completed":
            turns += 1
            u = ev.get("usage") or {}
            in_tok += int(u.get("input_tokens") or 0)
            cached_tok += int(u.get("cached_input_tokens") or 0)
            out_tok += int(u.get("output_tokens") or 0)
        elif et == "item.completed":
            item = ev.get("item") or {}
            if item.get("type") == "command_execution":
                tool_calls += 1
            elif item.get("type") == "agent_message" and item.get("text"):
                final_text = item["text"]

    return {
        "session_id": sid,
        "exit_code": rc,
        "timed_out": timed_out,
        "wall_ms": wall_ms,
        "turns": max(turns, tool_calls + 1),
        "tool_calls": tool_calls,
        "input_tokens": in_tok,
        "uncached_input": max(in_tok - cached_tok, 0),
        "cached_tokens": cached_tok,
        "output_tokens": out_tok,
        "total_tokens": in_tok + out_tok,
        "final_text": final_text,
    }


def run_turn(runner, cwd, prompt, resume_id=None, env_extra=None):
    return run_claude_turn(cwd, prompt, resume_id, env_extra) if runner == "claude" else run_codex_turn(cwd, prompt, resume_id, env_extra)


def run_multiturn_m1_rust(runner: str, arm: str):
    ws = WORK_ROOT / f"m1-rust-{runner}-{arm}"
    clone_local(RUST_SRC, ws)
    sirius_sess = f"g3-m1-{runner}-{arm}-{int(time.time())}"
    env_extra = {"SIRIUS_SESSION": sirius_sess} if arm == "sirius" else None
    if arm == "sirius":
        subprocess.run(["sirius", "--root", str(ws), "daemon", "stop"], env=base_env(), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    tool_hint_t1 = (
        "Use `sirius explain validate_tasks_capability --with-impact --strict-provenance --human` (with $SIRIUS_SESSION active) "
        "to locate the symbol and its callers cleanly."
        if arm == "sirius"
        else "Use standard shell tools (grep, sed, etc.). Do NOT invoke `sirius`."
    )
    tool_hint_t2 = (
        "Re-run `sirius explain validate_tasks_capability --with-impact --strict-provenance --human` and `sirius trust crates/rmcp/src/handler/server.rs --diff` "
        "(note: $SIRIUS_SESSION automatically elides unchanged items and the warm daemon reflects your edit immediately)."
        if arm == "sirius"
        else "Re-verify all call sites of `validate_tasks_capability` and check your diff for any `unsafe` or `.unwrap()` additions using standard shell tools. Do NOT invoke `sirius`."
    )
    tool_hint_t3 = (
        "Run `sirius review --lang rust --human` (or `--format json`) to produce your final pre-PR governance verdict."
        if arm == "sirius"
        else "Check `git diff` for any newly added hazards (`unsafe`, `std::process`, `.unwrap()`, `.expect()`), open `todo!()` holes, and formatting using standard shell tools. Do NOT invoke `sirius`."
    )

    prompts = [
        (
            "Turn 1: Locate `validate_tasks_capability` in `crates/rmcp/src/handler/server.rs` and confirm its current call sites. "
            "Then add a small helper function `pub(crate) fn validate_tasks_capability_checked<M: ConstString, H: ServerHandler>(handler: &H, context: &RequestContext<RoleServer>) -> Result<(), McpError>` "
            "immediately after `validate_tasks_capability` that delegates to `validate_tasks_capability::<M, H>(handler, context)`. Keep the edit minimal and properly formatted. "
            f"{tool_hint_t1}"
        ),
        (
            "Turn 2: Re-check all non-declaration call sites of `validate_tasks_capability` after your edit (there should now be 4: the 3 in `handle_request` plus your new call inside `validate_tasks_capability_checked`), "
            "and confirm you added zero `unsafe` or `.unwrap()` hazards in `crates/rmcp/src/handler/server.rs`. "
            f"{tool_hint_t2}"
        ),
        (
            "Turn 3: Perform a final pre-PR governance audit of your cumulative changes and return ONLY a single JSON object (no markdown fences): "
            '{"call_sites": <int>, "new_hazards": <int>, "open_holes": <int>}. '
            f"{tool_hint_t3}"
        ),
    ]

    sid = None
    turn_metrics = []
    for idx, p in enumerate(prompts, 1):
        res = run_turn(runner, ws, p, resume_id=sid, env_extra=env_extra)
        sid = res["session_id"]
        turn_metrics.append({"turn": idx, **{k: v for k, v in res.items() if k != "final_text"}})

    if arm == "sirius":
        subprocess.run(["sirius", "--root", str(ws), "daemon", "stop"], env=base_env(), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    src = (ws / "crates/rmcp/src/handler/server.rs").read_text()
    obj = extract_json(res["final_text"]) or {}
    passed = (
        "fn validate_tasks_capability_checked" in src
        and obj.get("call_sites") == 4
        and obj.get("new_hazards") == 0
        and obj.get("open_holes") == 0
    )
    record = {
        "suite": "multiturn",
        "task_id": "M1-rust-sdk-3turn",
        "repo": "modelcontextprotocol/rust-sdk",
        "language": "rust",
        "runner": runner,
        "arm": arm,
        "passed": passed,
        "parsed": obj,
        "turns_detail": turn_metrics,
        "total_tokens": sum(t["total_tokens"] for t in turn_metrics),
        "total_output_tokens": sum(t["output_tokens"] for t in turn_metrics),
        "total_wall_ms": sum(t["wall_ms"] for t in turn_metrics),
        "t1_tokens": turn_metrics[0]["total_tokens"],
        "t2_tokens": turn_metrics[1]["total_tokens"],
        "t3_tokens": turn_metrics[2]["total_tokens"],
        "t1_wall_ms": turn_metrics[0]["wall_ms"],
        "t2_wall_ms": turn_metrics[1]["wall_ms"],
        "t3_wall_ms": turn_metrics[2]["wall_ms"],
    }
    print(
        f"[MT | {runner:6s} | {arm:7s} | M1-rust] pass={str(passed):5s} "
        f"T1={record['t1_tokens']:6d} T2={record['t2_tokens']:6d} T3={record['t3_tokens']:6d} "
        f"tot={record['total_tokens']:7d} out={record['total_output_tokens']:4d} wall={record['total_wall_ms']:6d}ms",
        flush=True,
    )
    shutil.rmtree(ws, ignore_errors=True)
    return record


def run_multiturn_m2_go(runner: str, arm: str):
    ws = WORK_ROOT / f"m2-go-{runner}-{arm}"
    clone_local(GO_SRC, ws)
    sirius_sess = f"g3-m2-{runner}-{arm}-{int(time.time())}"
    env_extra = {"SIRIUS_SESSION": sirius_sess} if arm == "sirius" else None

    tool_hint_t1 = (
        "Use `sirius explain WithClientCapabilities --with-impact --strict-provenance --human` (with $SIRIUS_SESSION active)."
        if arm == "sirius"
        else "Use standard shell tools (grep, sed, etc.). Do NOT invoke `sirius`."
    )
    tool_hint_t2 = (
        "Re-run `sirius explain WithClientCapabilities --with-impact --strict-provenance --human` and `sirius trust client --budget 2000 --human` "
        "(with $SIRIUS_SESSION active for automatic session delta/elision)."
        if arm == "sirius"
        else "Re-verify all Go callers of `WithClientCapabilities` and check `client/` for non-test `os/exec` imports and `_ = ...` calls using standard shell tools. Do NOT invoke `sirius`."
    )
    tool_hint_t3 = (
        "Run `sirius review --lang go --human` (or `--format json`) to produce your final pre-PR governance verdict."
        if arm == "sirius"
        else "Check `git diff` for any newly added hazards (`os/exec`, `panic`, ignored `_ = ...` calls), `gofmt`, and open holes using standard shell tools. Do NOT invoke `sirius`."
    )

    prompts = [
        (
            "Turn 1: Locate `WithClientCapabilities` in `client/client.go` and its current caller. "
            "Then add a small exported wrapper `func WithClientCapabilitiesCopy(capabilities mcp.ClientCapabilities) ClientOption` "
            "immediately after `WithClientCapabilities` that delegates to `return WithClientCapabilities(capabilities)`. Keep the file gofmt-clean. "
            f"{tool_hint_t1}"
        ),
        (
            "Turn 2: Re-check all non-declaration Go callers of `WithClientCapabilities` across the module (there should now be 2: `WithClientCapabilitiesCopy` in `client/client.go` and `TestWithRequestClientCapabilities` in `client/protocol_negotiation_test.go`), "
            "and confirm `client/transport/stdio.go` remains the only non-test `os/exec` import in `client/`. "
            f"{tool_hint_t2}"
        ),
        (
            "Turn 3: Perform a final pre-PR governance audit of your cumulative diff and return ONLY a single JSON object (no markdown fences): "
            '{"call_sites": <int>, "new_hazards": <int>, "open_holes": <int>}. '
            f"{tool_hint_t3}"
        ),
    ]

    sid = None
    turn_metrics = []
    for idx, p in enumerate(prompts, 1):
        res = run_turn(runner, ws, p, resume_id=sid, env_extra=env_extra)
        sid = res["session_id"]
        turn_metrics.append({"turn": idx, **{k: v for k, v in res.items() if k != "final_text"}})

    src = (ws / "client/client.go").read_text()
    obj = extract_json(res["final_text"]) or {}
    passed = (
        "func WithClientCapabilitiesCopy" in src
        and obj.get("call_sites") == 2
        and obj.get("new_hazards") == 0
        and obj.get("open_holes") == 0
    )
    record = {
        "suite": "multiturn",
        "task_id": "M2-mcp-go-3turn",
        "repo": "mark3labs/mcp-go",
        "language": "go",
        "runner": runner,
        "arm": arm,
        "passed": passed,
        "parsed": obj,
        "turns_detail": turn_metrics,
        "total_tokens": sum(t["total_tokens"] for t in turn_metrics),
        "total_output_tokens": sum(t["output_tokens"] for t in turn_metrics),
        "total_wall_ms": sum(t["wall_ms"] for t in turn_metrics),
        "t1_tokens": turn_metrics[0]["total_tokens"],
        "t2_tokens": turn_metrics[1]["total_tokens"],
        "t3_tokens": turn_metrics[2]["total_tokens"],
        "t1_wall_ms": turn_metrics[0]["wall_ms"],
        "t2_wall_ms": turn_metrics[1]["wall_ms"],
        "t3_wall_ms": turn_metrics[2]["wall_ms"],
    }
    print(
        f"[MT | {runner:6s} | {arm:7s} | M2-go  ] pass={str(passed):5s} "
        f"T1={record['t1_tokens']:6d} T2={record['t2_tokens']:6d} T3={record['t3_tokens']:6d} "
        f"tot={record['total_tokens']:7d} out={record['total_output_tokens']:4d} wall={record['total_wall_ms']:6d}ms",
        flush=True,
    )
    shutil.rmtree(ws, ignore_errors=True)
    return record


def audit_greenfield(ws: Path, lang: str):
    env = base_env()
    if lang == "rust":
        tst = subprocess.run(["cargo", "test", "--offline"], cwd=str(ws), capture_output=True, text=True, env=env)
        tests_ok = tst.returncode == 0
        loc = sum(len(p.read_text().splitlines()) for p in (ws / "src").rglob("*.rs")) if (ws / "src").exists() else 0
    else:
        tst = subprocess.run(["go", "test", "-race", "./..."], cwd=str(ws), capture_output=True, text=True, env=env)
        tests_ok = tst.returncode == 0
        loc = sum(len(p.read_text().splitlines()) for p in ws.rglob("*.go"))

    prof = subprocess.run(["sirius", "--root", str(ws), "profile", "check", "--offline"], capture_output=True, text=True, env=env)
    prof_data = extract_json(prof.stdout) or {}
    holes = subprocess.run(["sirius", "--root", str(ws), "holes"], capture_output=True, text=True, env=env)
    holes_data = extract_json(holes.stdout) or {}
    trust = subprocess.run(["sirius", "--root", str(ws), "trust"], capture_output=True, text=True, env=env)
    trust_data = extract_json(trust.stdout) or {}

    return {
        "tests_ok": tests_ok,
        "loc": loc,
        "profile_ok": bool(prof_data.get("ok")),
        "profile_violations": int(prof_data.get("violation_count") or 0),
        "profile_by_rule": prof_data.get("by_rule") or {},
        "hole_count": int(holes_data.get("total_holes") or 0),
        "trust_by_category": trust_data.get("by_category") or {},
    }


def run_greenfield_rust(runner: str, arm: str):
    ws = WORK_ROOT / f"gf-rust-{runner}-{arm}"
    if ws.exists():
        shutil.rmtree(ws)
    ws.mkdir(parents=True)
    (ws / "Cargo.toml").write_text(
        '[package]\nname = "token_bucket_gf"\nversion = "0.1.0"\nedition = "2021"\n'
    )
    subprocess.run(["git", "init", "-q", "-b", "main"], cwd=str(ws), check=True)
    subprocess.run(["git", "config", "user.name", "GF"], cwd=str(ws), check=True)
    subprocess.run(["git", "config", "user.email", "gf@example.com"], cwd=str(ws), check=True)
    subprocess.run(["git", "add", "."], cwd=str(ws), check=True)
    subprocess.run(["git", "commit", "-q", "-m", "init"], cwd=str(ws), check=True)

    sirius_guidance = (
        "Before writing code, run `sirius profile init` to enable the strict `.sirius.toml` Rust dialect profile. "
        "Before finishing, verify with `sirius check --offline`, `sirius test --offline`, and `sirius review --offline --fail-on-holes` "
        "so your code passes with 0 dialect violations and 0 open holes."
        if arm == "sirius"
        else "Build and verify with `cargo test --offline`. Do NOT invoke `sirius`."
    )
    prompt = (
        "Build a clean, production-grade pure-Rust stdlib library crate (zero external crates; keep Cargo.toml dependency-free) in `src/lib.rs` (and optional submodules):\n"
        "1. `Config { capacity: u64, refill_per_sec: u64, initial_tokens: Option<u64> }` with `Config::parse(input: &str) -> Result<Config, ConfigError>` parsing `key=value` lines (ignoring `#` comments/blank lines, rejecting invalid/zero capacity or unknown keys with descriptive errors).\n"
        "2. `RateLimiter` supporting deterministic time injection (`new(cfg, now_ms)`, `try_acquire(&mut self, cost: u64, now_ms: u64) -> Result<bool, LimitError>`, `available(&mut self, now_ms: u64) -> u64`, `format_summary(&self) -> String`).\n"
        "3. `MultiKeyLimiter` managing per-tenant `RateLimiter` instances (`check_key(&mut self, key: &str, cost: u64, now_ms: u64) -> Result<bool, LimitError>` and `evict_idle(&mut self, cutoff_ms: u64) -> usize`).\n"
        "4. Include at least 6 thorough unit tests covering parsing, error paths, refill clamping, burst consumption, multi-key isolation, and eviction.\n"
        f"{sirius_guidance}"
    )
    env_extra = {"SIRIUS_SESSION": f"g3-gfr-{runner}-{arm}"} if arm == "sirius" else None
    res = run_turn(runner, ws, prompt, env_extra=env_extra)
    audit = audit_greenfield(ws, "rust")
    rec = {
        "suite": "greenfield",
        "task_id": "GF-Rust-ratelimit",
        "language": "rust",
        "runner": runner,
        "arm": arm,
        **audit,
        **{k: v for k, v in res.items() if k != "final_text"},
    }
    print(
        f"[GF | {runner:6s} | {arm:7s} | Rust  ] tests={str(audit['tests_ok']):5s} loc={audit['loc']:3d} "
        f"prof_viol={audit['profile_violations']:2d} {audit['profile_by_rule']} "
        f"holes={audit['hole_count']} tok={rec['total_tokens']:7d} wall={rec['wall_ms']:6d}ms",
        flush=True,
    )
    shutil.rmtree(ws, ignore_errors=True)
    return rec


def run_greenfield_go(runner: str, arm: str):
    ws = WORK_ROOT / f"gf-go-{runner}-{arm}"
    if ws.exists():
        shutil.rmtree(ws)
    ws.mkdir(parents=True)
    (ws / "go.mod").write_text("module example.com/jobqueuegf\n\ngo 1.22\n")
    subprocess.run(["git", "init", "-q", "-b", "main"], cwd=str(ws), check=True)
    subprocess.run(["git", "config", "user.name", "GF"], cwd=str(ws), check=True)
    subprocess.run(["git", "config", "user.email", "gf@example.com"], cwd=str(ws), check=True)
    subprocess.run(["git", "add", "."], cwd=str(ws), check=True)
    subprocess.run(["git", "commit", "-q", "-m", "init"], cwd=str(ws), check=True)

    sirius_guidance = (
        "Before writing code, run `sirius profile init` to enable the strict `.sirius.toml` Go dialect profile. "
        "Before finishing, verify with `sirius check --lang go`, `sirius test --lang go`, and `sirius review --lang go --fail-on-holes` "
        "so your code passes with 0 dialect violations and 0 open holes."
        if arm == "sirius"
        else "Build and verify with `go test -race ./...`. Do NOT invoke `sirius`."
    )
    prompt = (
        "Build a clean, production-grade pure-Go stdlib package `jobqueue` (zero third-party modules) in this repo:\n"
        "1. `Config { Workers int, QueueSize int, MaxRetries int }` with `LoadConfigJSON(data []byte) (Config, error)` validating positive workers/queue size and non-negative retries.\n"
        "2. `Queue` with worker goroutines (`New(cfg Config) (*Queue, error)`, `Submit(ctx context.Context, fn func(context.Context) error) error`, `Close(ctx context.Context) error`, `Stats() Stats`) supporting bounded backpressure, retry on error up to `MaxRetries`, context cancellation, and graceful drain on `Close`.\n"
        "3. Include at least 6 thorough tests passing under `go test -race ./...` covering config validation, concurrent execution, retries, backpressure/cancellation, graceful close, and submit-after-close rejection.\n"
        f"{sirius_guidance}"
    )
    env_extra = {"SIRIUS_SESSION": f"g3-gfg-{runner}-{arm}"} if arm == "sirius" else None
    res = run_turn(runner, ws, prompt, env_extra=env_extra)
    audit = audit_greenfield(ws, "go")
    rec = {
        "suite": "greenfield",
        "task_id": "GF-Go-jobqueue",
        "language": "go",
        "runner": runner,
        "arm": arm,
        **audit,
        **{k: v for k, v in res.items() if k != "final_text"},
    }
    print(
        f"[GF | {runner:6s} | {arm:7s} | Go    ] tests={str(audit['tests_ok']):5s} loc={audit['loc']:3d} "
        f"prof_viol={audit['profile_violations']:2d} {audit['profile_by_rule']} "
        f"holes={audit['hole_count']} tok={rec['total_tokens']:7d} wall={rec['wall_ms']:6d}ms",
        flush=True,
    )
    shutil.rmtree(ws, ignore_errors=True)
    return rec


def run_for_runner(runner: str, arms=("raw_cli", "sirius"), append=False):
    out_path = OUT_DIR / f"{runner}-gate3.jsonl"
    mode_open = "a" if append else "w"
    records = []
    with open(out_path, mode_open) as f:
        for arm in arms:
            for fn in (run_multiturn_m1_rust, run_multiturn_m2_go, run_greenfield_rust, run_greenfield_go):
                rec = fn(runner, arm)
                records.append(rec)
                f.write(json.dumps(rec) + "\n")
                f.flush()
    return records


if __name__ == "__main__":
    mode = sys.argv[1] if len(sys.argv) > 1 else "all"
    if mode in ("claude", "codex"):
        arms = (sys.argv[2],) if len(sys.argv) > 2 else ("raw_cli", "sirius")
        append = len(sys.argv) > 3 and sys.argv[3] == "--append"
        run_for_runner(mode, arms=arms, append=append)
    else:
        run_for_runner("claude")
        run_for_runner("codex")
