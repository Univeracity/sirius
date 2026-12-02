#!/usr/bin/env python3
"""
Gate 2 Multi-Model External Large-Repo Evaluation Harness for Sirius.

Evaluates raw_cli vs sirius across two model families (Codex CLI and Claude CLI)
on two popular public open-source agentic repositories:
  - modelcontextprotocol/rust-sdk (pinned c78f276, 110,099 LOC, 240 .rs files)
  - mark3labs/mcp-go              (pinned b61be14, 119,502 LOC, 381 .go files)

All tasks are read-only, objectively machine-graded against independently
verified source ground truth, and save raw per-run telemetry to JSONL.
"""

import json
import os
import re
import subprocess
import sys
import tempfile
import time
from pathlib import Path

EVAL_REPOS_DIR = Path(
    os.environ.get("SIRIUS_EVAL_REPOS_DIR", Path(tempfile.gettempdir()) / "sirius-gate2")
)
RUST_REPO = str(EVAL_REPOS_DIR / "rust-sdk")
GO_REPO = str(EVAL_REPOS_DIR / "mcp-go")
OUT_DIR = Path(__file__).resolve().parent
OUT_DIR.mkdir(parents=True, exist_ok=True)

TASKS = [
    {
        "id": "R1-rust-sdk-callers",
        "repo": "modelcontextprotocol/rust-sdk",
        "repo_path": RUST_REPO,
        "language": "rust",
        "prompt": (
            "Inspect this Rust repository (read-only; do NOT modify any files).\n"
            "Find the function `validate_tasks_capability` and all of its non-declaration call sites across the workspace.\n"
            "Return ONLY a single JSON object (no markdown fences) with these exact keys:\n"
            '{"def_file": "<relative path>", "def_line": <int>, "caller_lines": [<sorted ints>], "enclosing_fn": "<fn name>"}'
        ),
        "sirius_hint": (
            "Use the `sirius` CLI for semantic inspection (for example: "
            "`sirius explain validate_tasks_capability --with-impact --strict-provenance --human`). "
            "Prefer compact `sirius` queries over manual recursive grep/reads."
        ),
        "raw_hint": (
            "Use standard shell inspection tools (grep, find, sed, head, cat, etc.). "
            "Do NOT invoke `sirius`."
        ),
    },
    {
        "id": "R2-rust-sdk-audit",
        "repo": "modelcontextprotocol/rust-sdk",
        "repo_path": RUST_REPO,
        "language": "rust",
        "prompt": (
            "Perform a read-only security/authority audit of NON-TEST production code under `crates/rmcp/src/` "
            "(explicitly exclude anything inside `#[cfg(test)]` modules or test files; do NOT modify any files).\n"
            "Identify:\n"
            "1. Every relative file path under `crates/rmcp/src/` containing a non-test `unsafe` block.\n"
            "2. Every relative file path under `crates/rmcp/src/` that imports `std::process` in non-test code.\n"
            "Return ONLY a single JSON object (no markdown fences) with these exact keys:\n"
            '{"unsafe_files": [<sorted relative paths>], "process_exec_files": [<sorted relative paths>]}'
        ),
        "sirius_hint": (
            "Use the `sirius` CLI for authority/hazard auditing (for example: "
            "`sirius trust crates/rmcp/src --budget 3000`). Note `sirius trust` skips `#[cfg(test)]` by default."
        ),
        "raw_hint": (
            "Use standard shell inspection tools (grep, find, sed, head, cat, etc.). "
            "Be careful to exclude `#[cfg(test)]` blocks. Do NOT invoke `sirius`."
        ),
    },
    {
        "id": "G1-mcp-go-impact",
        "repo": "mark3labs/mcp-go",
        "repo_path": GO_REPO,
        "language": "go",
        "prompt": (
            "Inspect this Go repository (read-only; do NOT modify any files).\n"
            "1. Locate `WithClientCapabilities` (relative file path and 1-based line number) and find every non-declaration Go code caller across the module (relative file, line, and enclosing function name).\n"
            "2. Locate `NewClient` (relative file path and 1-based line number).\n"
            "Return ONLY a single JSON object (no markdown fences) with these exact keys:\n"
            '{"def_file": "<path>", "def_line": <int>, "caller_file": "<path>", "caller_line": <int>, "caller_fn": "<fn>", "new_client_file": "<path>", "new_client_line": <int>}'
        ),
        "sirius_hint": (
            "Use the `sirius` CLI for Go semantic inspection (for example: "
            "`sirius explain WithClientCapabilities --with-impact --strict-provenance` and `sirius explain NewClient`)."
        ),
        "raw_hint": (
            "Use standard shell inspection tools (grep, find, sed, head, cat, etc.). "
            "Do NOT invoke `sirius`."
        ),
    },
    {
        "id": "G2-mcp-go-audit",
        "repo": "mark3labs/mcp-go",
        "repo_path": GO_REPO,
        "language": "go",
        "prompt": (
            "Perform a read-only security/authority audit of NON-TEST Go files under `client/` and `server/` "
            "(explicitly exclude `*_test.go` files; do NOT modify any files).\n"
            "Identify:\n"
            '1. Every non-test Go file under `client/` or `server/` that imports `"os/exec"`.\n'
            "2. Every non-test Go file:line under `client/` that discards a call return value into the blank identifier `_ = ...`.\n"
            "Return ONLY a single JSON object (no markdown fences) with these exact keys:\n"
            '{"os_exec_files": [<sorted relative paths>], "client_ignored_calls": [<sorted "file:line" strings>]}'
        ),
        "sirius_hint": (
            "Use the `sirius` CLI for Go authority/hazard auditing (for example: "
            "`sirius trust client --budget 3000` and `sirius trust server --budget 3000`). Note `sirius trust` skips `*_test.go` by default."
        ),
        "raw_hint": (
            "Use standard shell inspection tools (grep, find, sed, head, cat, etc.). "
            "Be careful to exclude `*_test.go` files. Do NOT invoke `sirius`."
        ),
    },
]


def extract_json_object(text: str):
    text = text.strip()
    # Try direct parse first.
    try:
        obj = json.loads(text)
        if isinstance(obj, dict):
            return obj
    except Exception:
        pass
    # Strip fenced blocks or locate the last balanced {...} JSON object.
    candidates = re.findall(r"\{[^{}]*(?:\{[^{}]*\}[^{}]*)*\}", text, re.S)
    for cand in reversed(candidates):
        try:
            obj = json.loads(cand)
            if isinstance(obj, dict):
                return obj
        except Exception:
            continue
    return None


def norm_list(vals):
    if not isinstance(vals, list):
        return []
    return sorted(str(v).strip().lstrip("./") for v in vals)


def grade_task(task_id: str, final_text: str):
    obj = extract_json_object(final_text or "")
    if obj is None:
        return False, "no_valid_json_in_final_answer"

    if task_id == "R1-rust-sdk-callers":
        ok = (
            str(obj.get("def_file", "")).lstrip("./") == "crates/rmcp/src/handler/server.rs"
            and obj.get("def_line") == 33
            and sorted(obj.get("caller_lines") or []) == [259, 265, 271]
            and str(obj.get("enclosing_fn", "")).strip() == "handle_request"
        )
        return ok, f"parsed={obj}"

    if task_id == "R2-rust-sdk-audit":
        unsafe_files = norm_list(obj.get("unsafe_files"))
        proc_files = norm_list(obj.get("process_exec_files"))
        ok = (
            unsafe_files == []
            and proc_files == ["crates/rmcp/src/transport/child_process.rs"]
        )
        return ok, f"unsafe={unsafe_files} proc={proc_files}"

    if task_id == "G1-mcp-go-impact":
        ok = (
            str(obj.get("def_file", "")).lstrip("./") == "client/client.go"
            and obj.get("def_line") == 78
            and str(obj.get("caller_file", "")).lstrip("./") == "client/protocol_negotiation_test.go"
            and obj.get("caller_line") == 255
            and str(obj.get("caller_fn", "")).strip() == "TestWithRequestClientCapabilities"
            and str(obj.get("new_client_file", "")).lstrip("./") == "client/client.go"
            and obj.get("new_client_line") == 184
        )
        return ok, f"parsed={obj}"

    if task_id == "G2-mcp-go-audit":
        exec_files = norm_list(obj.get("os_exec_files"))
        ignored = norm_list(obj.get("client_ignored_calls"))
        expected_exec = ["client/transport/stdio.go", "server/internal/gen/main.go"]
        expected_ignored = [
            "client/client.go:355",
            "client/protocol.go:112",
            "client/transport/stdio.go:374",
            "client/transport/stdio.go:489",
        ]
        ok = exec_files == expected_exec and ignored == expected_ignored
        return ok, f"exec={exec_files} ignored={ignored}"

    return False, "unknown_task"


def run_codex(repo_path: str, prompt: str):
    t0 = time.monotonic()
    env = os.environ.copy()
    env["PATH"] = f"{os.path.expanduser('~/.cargo/bin')}:{os.path.expanduser('~/.local/bin')}:{env.get('PATH', '')}"
    env.setdefault("TMPDIR", tempfile.gettempdir())
    proc = subprocess.run(
        ["codex", "exec", "--json", "--sandbox", "read-only", "--skip-git-repo-check", "-C", repo_path, prompt],
        capture_output=True,
        text=True,
        env=env,
        timeout=240,
    )
    wall_ms = int((time.monotonic() - t0) * 1000)

    input_tokens = 0
    cached_tokens = 0
    output_tokens = 0
    turns = 0
    commands = []
    final_text = ""

    for line in proc.stdout.splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            ev = json.loads(line)
        except Exception:
            continue
        etype = ev.get("type", "")
        if etype == "turn.completed":
            turns += 1
            usage = ev.get("usage") or {}
            input_tokens += int(usage.get("input_tokens") or 0)
            cached_tokens += int(usage.get("cached_input_tokens") or 0)
            output_tokens += int(usage.get("output_tokens") or 0)
        elif etype == "item.completed":
            item = ev.get("item") or {}
            itype = item.get("type", "")
            if itype == "command_execution":
                commands.append(item.get("command", ""))
            elif itype == "agent_message":
                txt = item.get("text", "")
                if txt:
                    final_text = txt

    return {
        "exit_code": proc.returncode,
        "wall_ms": wall_ms,
        "turns": max(turns, len(commands) + 1),
        "tool_calls": len(commands),
        "input_tokens": input_tokens,
        "cached_tokens": cached_tokens,
        "output_tokens": output_tokens,
        "total_tokens": input_tokens + output_tokens,
        "final_text": final_text,
        "commands": commands[:12],
    }


def run_claude(repo_path: str, prompt: str):
    t0 = time.monotonic()
    env = os.environ.copy()
    env["PATH"] = f"{os.path.expanduser('~/.cargo/bin')}:{os.path.expanduser('~/.local/bin')}:{env.get('PATH', '')}"
    env.setdefault("TMPDIR", tempfile.gettempdir())
    proc = subprocess.run(
        [
            "claude",
            "-p",
            "--output-format",
            "json",
            "--model",
            "sonnet",
            "--permission-mode",
            "bypassPermissions",
            "--allowedTools",
            "Bash,Read,Grep,Glob",
            "--",
            prompt,
        ],
        cwd=repo_path,
        capture_output=True,
        text=True,
        env=env,
        timeout=240,
    )
    wall_ms = int((time.monotonic() - t0) * 1000)

    input_tokens = 0
    cached_tokens = 0
    output_tokens = 0
    turns = 0
    cost_usd = 0.0
    final_text = ""

    try:
        data = json.loads(proc.stdout)
        turns = int(data.get("num_turns") or 0)
        final_text = str(data.get("result") or "")
        cost_usd = float(data.get("total_cost_usd") or 0.0)
        usage = data.get("usage") or {}
        input_tokens = int(usage.get("input_tokens") or 0) + int(usage.get("cache_creation_input_tokens") or 0)
        cached_tokens = int(usage.get("cache_read_input_tokens") or 0)
        output_tokens = int(usage.get("output_tokens") or 0)
    except Exception:
        final_text = proc.stdout.strip()

    return {
        "exit_code": proc.returncode,
        "wall_ms": wall_ms,
        "turns": turns,
        "tool_calls": max(turns - 1, 0),
        "input_tokens": input_tokens + cached_tokens,
        "cached_tokens": cached_tokens,
        "output_tokens": output_tokens,
        "total_tokens": input_tokens + cached_tokens + output_tokens,
        "cost_usd": round(cost_usd, 5),
        "final_text": final_text,
    }


def run_suite(runner: str, arm: str):
    out_path = OUT_DIR / f"{runner}-{arm}.jsonl"
    records = []
    # For sirius arm on rust-sdk, ensure clean daemon state before R1 so auto-daemon behavior is measured honestly.
    if arm == "sirius":
        subprocess.run(["sirius", "--root", RUST_REPO, "daemon", "stop"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    for task in TASKS:
        hint = task["sirius_hint"] if arm == "sirius" else task["raw_hint"]
        full_prompt = f"{task['prompt']}\n\nGuidance: {hint}"
        res = run_codex(task["repo_path"], full_prompt) if runner == "codex" else run_claude(task["repo_path"], full_prompt)
        passed, detail = grade_task(task["id"], res["final_text"])
        rec = {
            "runner": runner,
            "arm": arm,
            "task_id": task["id"],
            "repo": task["repo"],
            "language": task["language"],
            "passed": passed,
            "grade_detail": detail,
            **{k: v for k, v in res.items() if k != "final_text"},
        }
        records.append(rec)
        print(
            f"[{runner:6s} | {arm:7s} | {task['id']:20s}] "
            f"pass={str(passed):5s} turns={rec['turns']:2d} tools={rec['tool_calls']:2d} "
            f"tokens={rec['total_tokens']:7d} (cached={rec['cached_tokens']:7d} out={rec['output_tokens']:5d}) "
            f"wall={rec['wall_ms']:6d}ms | {detail[:90]}",
            flush=True,
        )

    if arm == "sirius":
        subprocess.run(["sirius", "--root", RUST_REPO, "daemon", "stop"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    with open(out_path, "w") as f:
        for r in records:
            f.write(json.dumps(r) + "\n")
    return records


if __name__ == "__main__":
    mode = sys.argv[1] if len(sys.argv) > 1 else "all"
    if mode == "codex":
        run_suite("codex", "raw_cli")
        run_suite("codex", "sirius")
    elif mode == "claude":
        run_suite("claude", "raw_cli")
        run_suite("claude", "sirius")
    else:
        for runner in ("codex", "claude"):
            for arm in ("raw_cli", "sirius"):
                run_suite(runner, arm)
