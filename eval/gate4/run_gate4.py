#!/usr/bin/env python3
"""
Gate 4: Independently Graded Cross-File & Live MCP Evaluation
Compares raw_cli vs sirius_cli vs sirius_mcp across Claude CLI and Codex CLI:
  - X1-rust-callers (modelcontextprotocol/rust-sdk @ c78f276, 110k LOC Rust):
    Repeated cold vs warm broker runs, independently graded against exact ground-truth
    caller file sets (precision/recall/F1 + exact definition location).
  - X2-go-edit-and-verify (mark3labs/mcp-go @ b61be14, 119k LOC Go):
    Cross-file caller lookup + real code edit + independent `go test` verification.
"""
import json
import os
import re
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
GATE2_REPOS = Path(
    os.environ.get("SIRIUS_EVAL_REPOS_DIR", Path(tempfile.gettempdir()) / "sirius-gate2")
)
RUST_SDK = GATE2_REPOS / "rust-sdk"
MCP_GO = GATE2_REPOS / "mcp-go"
OUT_DIR = Path(__file__).resolve().parent
SIRIUS_BIN = Path.home() / ".local" / "bin" / "sirius"
SIRIUS_MCP_BIN = Path.home() / ".local" / "bin" / "sirius-mcp"
CLAUDE_MODEL = "claude-sonnet-4-5"

# Independent ground truth for X1-rust-callers (verified via git grep + rust-analyzer + source inspection)
X1_DEF_FILE = "crates/rmcp/src/transport/streamable_http_server/session.rs"
X1_DEF_LINE = 90
X1_SOURCE_FILES = {
    "crates/rmcp/src/transport/streamable_http_server.rs",
    "crates/rmcp/src/transport/streamable_http_server/session/local.rs",
    "crates/rmcp/src/transport/streamable_http_server/session/never.rs",
    "crates/rmcp/src/transport/streamable_http_server/tower.rs",
}
X1_TEST_FILES = {
    "crates/rmcp/tests/test_streamable_http_idle_timeout_log.rs",
    "crates/rmcp/tests/test_streamable_http_init_timeout.rs",
    "crates/rmcp/tests/test_streamable_http_session_isolation.rs",
}

# Independent ground truth for X2-go-edit-and-verify (verified via git grep + source inspection)
X2_DEF_FILE = "server/server.go"
X2_EXTERNAL_REF_FILES = {
    "mcptest/mcptest_test.go",
    "server/server_race_test.go",
    "server/tool_middleware_registration_reentrancy_test.go",
}
X2_ALL_REF_FILES = X2_EXTERNAL_REF_FILES | {"server/server.go"}

ENV_BASE = os.environ.copy()
ENV_BASE["PATH"] = f"{Path.home() / '.cargo' / 'bin'}:{Path.home() / '.local' / 'bin'}:{ENV_BASE.get('PATH', '')}"
ENV_BASE.setdefault("TMPDIR", tempfile.gettempdir())
ENV_BASE.setdefault("GOTMPDIR", ENV_BASE["TMPDIR"])


def stop_daemon(repo: Path) -> None:
    subprocess.run(
        [str(SIRIUS_BIN), "--root", str(repo), "daemon", "stop"],
        env=ENV_BASE,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        check=False,
    )
    time.sleep(0.3)


def reset_git(repo: Path) -> None:
    subprocess.run(["git", "-C", str(repo), "checkout", "--", "."], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    subprocess.run(["git", "-C", str(repo), "clean", "-fd"], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def norm_path(p: str) -> str:
    p = p.strip().replace("\\", "/")
    for prefix in (f"{RUST_SDK.as_posix()}/", f"{MCP_GO.as_posix()}/", "./"):
        if p.startswith(prefix):
            p = p[len(prefix):]
    return p.lstrip("/")


def extract_json_object(text: str) -> dict | None:
    # Try fenced JSON blocks first (last block wins), then raw brace scan.
    blocks = re.findall(r"```(?:json)?\s*(\{.*?\})\s*```", text, flags=re.DOTALL)
    for blk in reversed(blocks):
        try:
            obj = json.loads(blk)
            if isinstance(obj, dict):
                return obj
        except Exception:
            pass
    # Fallback: find last balanced top-level {...}
    starts = [m.start() for m in re.finditer(r"\{", text)]
    for st in reversed(starts):
        depth = 0
        for i in range(st, len(text)):
            ch = text[i]
            if ch == "{":
                depth += 1
            elif ch == "}":
                depth -= 1
                if depth == 0:
                    cand = text[st : i + 1]
                    try:
                        obj = json.loads(cand)
                        if isinstance(obj, dict):
                            return obj
                    except Exception:
                        break
                    break
    return None


def prf1(pred: set[str], truth: set[str]) -> tuple[float, float, float]:
    if not pred and not truth:
        return 1.0, 1.0, 1.0
    if not pred or not truth:
        return 0.0, 0.0, 0.0
    tp = len(pred & truth)
    p = tp / len(pred)
    r = tp / len(truth)
    f1 = (2 * p * r / (p + r)) if (p + r) > 0 else 0.0
    return round(p, 4), round(r, 4), round(f1, 4)


def build_prompt(task_id: str, arm: str) -> str:
    if arm == "raw_cli":
        tool_guidance = (
            "Use only standard shell/file search tools (e.g., grep/git grep, Read, Edit, go test). "
            "Do NOT invoke `sirius` or any Sirius MCP tools."
        )
    elif arm == "sirius_cli":
        tool_guidance = (
            "You have the `sirius` CLI installed on PATH (`sirius explain <SYMBOL> --with-impact --strict-provenance`, "
            "`sirius impact <SYMBOL>`, `sirius sigs`, `sirius test`). Prefer `sirius` for symbol and cross-file caller lookups."
        )
    else:
        tool_guidance = (
            "You have the `sirius` MCP server connected (`sirius_explain`, `sirius_impact`, `sirius_sigs`, `sirius_check`, `sirius_test`, `sirius_review`). "
            "Prefer the `sirius_*` MCP tools for symbol definition and cross-file caller impact lookups instead of running shell `sirius` or manual greps."
        )

    if task_id == "X1-rust-callers":
        return (
            f"{tool_guidance}\n\n"
            "Task: In this Rust repository, find the definition of trait `SessionManager` (workspace-relative file path and 1-based line number) "
            "and enumerate the EXACT complete set of workspace-relative `.rs` files that reference `SessionManager` "
            "(excluding the defining file itself), separated into `source_files` (non-test files) and `test_files` (files under tests/).\n\n"
            "Return ONLY a single JSON object (no extra commentary after it) with keys:\n"
            '{"definition_file": "...", "definition_line": 0, "source_files": ["..."], "test_files": ["..."]}'
        )
    else:
        return (
            f"{tool_guidance}\n\n"
            "Task: In this Go repository:\n"
            "1. Locate `WithToolHandlerMiddleware` and find every workspace-relative `.go` file that references it.\n"
            "2. In `server/server.go`, add an exported function `WithNoopToolHandlerMiddleware() ServerOption` that returns "
            "`WithToolHandlerMiddleware(func(next ToolHandlerFunc) ToolHandlerFunc { return func(ctx context.Context, req mcp.CallToolRequest) (*mcp.CallToolResult, error) { return next(ctx, req) } })` "
            "(matching the exact parameter/return types in `server/server.go`).\n"
            "3. In `server/tool_middleware_registration_reentrancy_test.go`, add a unit test `TestWithNoopToolHandlerMiddleware(t *testing.T)` "
            "that constructs a server with `WithNoopToolHandlerMiddleware()` and verifies it passes `go test ./server -run TestWithNoopToolHandlerMiddleware`.\n\n"
            "Return ONLY a single JSON object with keys:\n"
            '{"definition_file": "...", "reference_files": ["..."], "added_function": "WithNoopToolHandlerMiddleware", "added_test": "TestWithNoopToolHandlerMiddleware"}'
        )


def run_claude(repo: Path, arm: str, prompt: str, trace_path: Path) -> dict:
    with tempfile.NamedTemporaryFile("w", suffix=".json", dir=ENV_BASE["TMPDIR"], delete=False) as tf:
        if arm == "sirius_mcp":
            mcp_cfg = {
                "mcpServers": {
                    "sirius": {
                        "command": str(SIRIUS_MCP_BIN),
                        "args": ["--root", str(repo)],
                    }
                }
            }
        else:
            mcp_cfg = {"mcpServers": {}}
        json.dump(mcp_cfg, tf)
        cfg_path = tf.name

    cmd = [
        "claude",
        "-p",
        prompt,
        "--model",
        CLAUDE_MODEL,
        "--mcp-config",
        cfg_path,
        "--strict-mcp-config",
        "--permission-mode",
        "bypassPermissions",
        "--output-format",
        "json",
    ]
    t0 = time.monotonic()
    try:
        proc = subprocess.run(
            cmd,
            cwd=str(repo),
            env=ENV_BASE,
            capture_output=True,
            text=True,
            timeout=240,
        )
    finally:
        try:
            os.unlink(cfg_path)
        except OSError:
            pass
    wall_ms = int((time.monotonic() - t0) * 1000)
    trace_path.write_text(proc.stdout + ("\n---STDERR---\n" + proc.stderr if proc.stderr else ""))

    data = {}
    try:
        data = json.loads(proc.stdout)
    except Exception:
        pass

    usage = data.get("usage", {})
    input_tok = (
        int(usage.get("input_tokens", 0))
        + int(usage.get("cache_creation_input_tokens", 0))
        + int(usage.get("cache_read_input_tokens", 0))
    )
    output_tok = int(usage.get("output_tokens", 0))
    return {
        "exit_code": proc.returncode,
        "wall_ms": wall_ms,
        "input_tokens": input_tok,
        "output_tokens": output_tok,
        "total_tokens": input_tok + output_tok,
        "cache_read_tokens": int(usage.get("cache_read_input_tokens", 0)),
        "num_turns": int(data.get("num_turns", 0)),
        "cost_usd": float(data.get("total_cost_usd", 0.0)),
        "final_text": data.get("result", ""),
        "mcp_calls": None,  # Claude json format summarizes turns rather than per-tool items
    }


def run_codex(repo: Path, arm: str, prompt: str, trace_path: Path) -> dict:
    cmd = [
        "codex",
        "exec",
        "-C",
        str(repo),
        "--sandbox",
        "workspace-write",
        "--json",
    ]
    if arm == "sirius_mcp":
        cmd.extend([
            "-c",
            f'mcp_servers.sirius.command="{SIRIUS_MCP_BIN}"',
            "-c",
            f'mcp_servers.sirius.args=["--root","{repo}"]',
            "-c",
            "mcp_servers.sirius.tool_timeout_sec=60",
        ])
    cmd.append(prompt)

    t0 = time.monotonic()
    proc = subprocess.run(
        cmd,
        cwd=str(repo),
        env=ENV_BASE,
        capture_output=True,
        text=True,
        timeout=240,
    )
    wall_ms = int((time.monotonic() - t0) * 1000)
    trace_path.write_text(proc.stdout + ("\n---STDERR---\n" + proc.stderr if proc.stderr else ""))

    in_tok = 0
    out_tok = 0
    cache_read = 0
    tool_calls = 0
    mcp_calls = 0
    mcp_tools_used: list[str] = []
    final_text = ""

    for line in proc.stdout.splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            ev = json.loads(line)
        except Exception:
            continue
        et = ev.get("type")
        if et == "turn.completed":
            u = ev.get("usage", {})
            in_tok += int(u.get("input_tokens", 0))
            out_tok += int(u.get("output_tokens", 0))
            cache_read += int(u.get("cached_input_tokens", 0))
        elif et == "item.completed":
            item = ev.get("item", {})
            it = item.get("type")
            if it in ("command_execution", "mcp_tool_call", "file_change"):
                tool_calls += 1
            if it == "mcp_tool_call":
                mcp_calls += 1
                mcp_tools_used.append(f"{item.get('tool')}:{item.get('status')}")
            elif it == "agent_message":
                final_text = item.get("text", "")

    return {
        "exit_code": proc.returncode,
        "wall_ms": wall_ms,
        "input_tokens": in_tok,
        "output_tokens": out_tok,
        "total_tokens": in_tok + out_tok,
        "cache_read_tokens": cache_read,
        "num_turns": tool_calls,
        "cost_usd": 0.0,
        "final_text": final_text,
        "mcp_calls": mcp_calls,
        "mcp_tools_used": mcp_tools_used,
    }


def grade_x1(final_text: str) -> dict:
    obj = extract_json_object(final_text)
    if not obj:
        return {
            "passed": False,
            "def_ok": False,
            "src_f1": 0.0,
            "test_f1": 0.0,
            "all_f1": 0.0,
            "detail": "could not parse JSON answer",
        }
    def_file = norm_path(str(obj.get("definition_file", "")))
    def_line = obj.get("definition_line")
    def_ok = (def_file == X1_DEF_FILE) and (def_line in (X1_DEF_LINE, X1_DEF_LINE - 1, X1_DEF_LINE + 1))

    pred_src = {norm_path(x) for x in obj.get("source_files", []) if isinstance(x, str)} - {X1_DEF_FILE}
    pred_test = {norm_path(x) for x in obj.get("test_files", []) if isinstance(x, str)}
    sp, sr, sf1 = prf1(pred_src, X1_SOURCE_FILES)
    tp, tr, tf1 = prf1(pred_test, X1_TEST_FILES)
    ap, ar, af1 = prf1(pred_src | pred_test, X1_SOURCE_FILES | X1_TEST_FILES)
    passed = def_ok and sf1 == 1.0 and tf1 == 1.0
    return {
        "passed": passed,
        "def_ok": def_ok,
        "src_precision": sp,
        "src_recall": sr,
        "src_f1": sf1,
        "test_precision": tp,
        "test_recall": tr,
        "test_f1": tf1,
        "all_f1": af1,
        "pred_src_count": len(pred_src),
        "pred_test_count": len(pred_test),
        "detail": f"def_ok={def_ok} src_f1={sf1} test_f1={tf1}",
    }


def grade_x2(repo: Path, final_text: str) -> dict:
    obj = extract_json_object(final_text)
    def_ok = False
    ref_f1 = 0.0
    ref_precision = 0.0
    ref_recall = 0.0
    if obj:
        def_file = norm_path(str(obj.get("definition_file", "")))
        def_ok = def_file == X2_DEF_FILE
        pred_refs = {norm_path(x) for x in obj.get("reference_files", []) if isinstance(x, str)}
        # Accept either external callers only OR external callers + self-call at server/server.go:512.
        p1, r1, f1_ext = prf1(pred_refs - {"server/server.go"}, X2_EXTERNAL_REF_FILES)
        p2, r2, f1_all = prf1(pred_refs, X2_ALL_REF_FILES)
        if f1_all >= f1_ext:
            ref_precision, ref_recall, ref_f1 = p2, r2, f1_all
        else:
            ref_precision, ref_recall, ref_f1 = p1, r1, f1_ext

    server_src = (repo / "server" / "server.go").read_text()
    test_src = (repo / "server" / "tool_middleware_registration_reentrancy_test.go").read_text()
    fn_present = "func WithNoopToolHandlerMiddleware(" in server_src
    test_present = "func TestWithNoopToolHandlerMiddleware(" in test_src

    # Independently execute `go test` on the modified workspace!
    gt = subprocess.run(
        ["go", "test", "-v", "./server", "-run", "^TestWithNoopToolHandlerMiddleware$"],
        cwd=str(repo),
        env=ENV_BASE,
        capture_output=True,
        text=True,
        timeout=90,
    )
    go_test_passed = gt.returncode == 0 and "--- PASS: TestWithNoopToolHandlerMiddleware" in gt.stdout
    passed = def_ok and ref_f1 == 1.0 and fn_present and test_present and go_test_passed
    return {
        "passed": passed,
        "def_ok": def_ok,
        "ref_precision": ref_precision,
        "ref_recall": ref_recall,
        "ref_f1": ref_f1,
        "fn_present": fn_present,
        "test_present": test_present,
        "go_test_passed": go_test_passed,
        "detail": f"def_ok={def_ok} ref_f1={ref_f1} fn={fn_present} test={test_present} go_test={go_test_passed}",
    }


def main() -> int:
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    traces_dir = OUT_DIR / "traces"
    traces_dir.mkdir(exist_ok=True)

    results = []

    # --- Task X1: rust-sdk cross-file caller set (repeated cold + warm / run1 + run2) ---
    for model in ("claude", "codex"):
        for arm in ("raw_cli", "sirius_cli", "sirius_mcp"):
            phases = ("run1", "run2") if arm == "raw_cli" else ("cold", "warm")
            for phase in phases:
                if phase == "cold":
                    stop_daemon(RUST_SDK)
                run_id = f"X1_{model}_{arm}_{phase}"
                print(f"[Gate 4] Running {run_id}...", flush=True)
                prompt = build_prompt("X1-rust-callers", arm)
                trace_path = traces_dir / f"{run_id}.log"
                telemetry = (
                    run_claude(RUST_SDK, arm, prompt, trace_path)
                    if model == "claude"
                    else run_codex(RUST_SDK, arm, prompt, trace_path)
                )
                grade = grade_x1(telemetry["final_text"])
                row = {
                    "run_id": run_id,
                    "task": "X1-rust-callers",
                    "model": model,
                    "arm": arm,
                    "phase": phase,
                    "telemetry": {k: v for k, v in telemetry.items() if k != "final_text"},
                    "grade": grade,
                }
                results.append(row)
                print(
                    f"  -> pass={grade['passed']} ({grade['detail']}) "
                    f"tot={telemetry['total_tokens']} out={telemetry['output_tokens']} "
                    f"turns={telemetry['num_turns']} wall={telemetry['wall_ms']}ms "
                    f"mcp={telemetry.get('mcp_calls')}",
                    flush=True,
                )

    stop_daemon(RUST_SDK)

    # --- Task X2: mcp-go cross-file lookup + verified edit + independent go test ---
    for model in ("claude", "codex"):
        for arm in ("raw_cli", "sirius_cli", "sirius_mcp"):
            reset_git(MCP_GO)
            run_id = f"X2_{model}_{arm}"
            print(f"[Gate 4] Running {run_id}...", flush=True)
            prompt = build_prompt("X2-go-edit-and-verify", arm)
            trace_path = traces_dir / f"{run_id}.log"
            telemetry = (
                run_claude(MCP_GO, arm, prompt, trace_path)
                if model == "claude"
                else run_codex(MCP_GO, arm, prompt, trace_path)
            )
            grade = grade_x2(MCP_GO, telemetry["final_text"])
            reset_git(MCP_GO)
            row = {
                "run_id": run_id,
                "task": "X2-go-edit-and-verify",
                "model": model,
                "arm": arm,
                "phase": "single",
                "telemetry": {k: v for k, v in telemetry.items() if k != "final_text"},
                "grade": grade,
            }
            results.append(row)
            print(
                f"  -> pass={grade['passed']} ({grade['detail']}) "
                f"tot={telemetry['total_tokens']} out={telemetry['output_tokens']} "
                f"turns={telemetry['num_turns']} wall={telemetry['wall_ms']}ms "
                f"mcp={telemetry.get('mcp_calls')}",
                flush=True,
            )

    summary_path = OUT_DIR / "gate4-results.json"
    summary_path.write_text(json.dumps(results, indent=2) + "\n")
    print(f"\nSaved {len(results)} independently graded Gate 4 runs to {summary_path}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
