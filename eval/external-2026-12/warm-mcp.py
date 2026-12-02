#!/usr/bin/env python3
"""Compare complete flat and compact reference reports through the same warm broker."""

import argparse
from collections import Counter
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time


HERE = Path(__file__).resolve().parent
TASK = json.loads((HERE / "tasks.json").read_text())["rust-ripgrep-callers"]
DEFINITION = {"file": "crates/matcher/src/lib.rs", "line": 94}
QUERY = {
    "symbol": "Match::start",
    "lang": "rust",
    "strict_provenance": True,
    "budget": 6000,
}
SCHEMA = {
    "type": "object",
    "additionalProperties": False,
    "required": ["files"],
    "properties": {
        "files": {
            "type": "array",
            "items": {
                "type": "object",
                "additionalProperties": False,
                "required": ["file", "lines"],
                "properties": {
                    "file": {"type": "string"},
                    "lines": {"type": "array", "items": {"type": "integer"}},
                },
            },
        },
    },
}


def cli_json(cli, repo, env, *args):
    return json.loads(subprocess.check_output(
        [cli, "--root", repo, *args], cwd=repo, env=env, timeout=80
    ))


def positions(report):
    if "reference_groups" in report:
        return Counter((group["file"], site[0])
                       for group in report["reference_groups"] for site in group["positions"])
    return Counter((site["file"], site["line"]) for site in report["references"])


def run_case(args, env, expected, pid, pair, compact):
    arm = "compact" if compact else "flat"
    trace = args.output / f"{pair}-{arm}.jsonl"
    query = QUERY | {"compact": compact}
    server = dict(env, CODEX_MCP_PROTOCOL_VERSION="2026-07-28")
    server_env = ",".join(f"{key}={json.dumps(val)}" for key, val in server.items())
    registration = (
        'mcp_servers={sirius={command=' + json.dumps(str(args.bin_dir / "sirius-mcp"))
        + ',args=' + json.dumps(["--root", str(args.repo)])
        + ',enabled_tools=["sirius_impact"],env={' + server_env
        + '},tools={sirius_impact={approval_mode="approve"}}}}'
    )
    prompt = (
        "Use the registered Sirius MCP tool sirius_impact once with these parameters: "
        + json.dumps(query)
        + ". Report all resolved reference positions grouped by repository-relative file. "
        "Use one-based line numbers. Repeat a line once for each distinct position on that "
        "line. Return the JSON required by the answer schema. Use only that tool and do "
        "not use the shell, access additional sources, or edit files."
    )
    command = [
        shutil.which("codex"), "exec", "--ignore-user-config", "--ignore-rules",
        "--cd", args.repo, "--ephemeral", "--sandbox", "workspace-write",
        "--disable", "apps", "--disable", "plugins", "--enable", "mcp_2026_07_28",
        "--json", "--model", "gpt-6.2-sol", "-c", 'model_reasoning_effort="low"',
        "-c", 'approval_policy="never"', "-c", registration, "-c", "project_doc_max_bytes=0",
        "-c", "allow_login_shell=false", "-c", "tool_output_token_limit=12000",
        "--output-schema", args.output / "schema.json", prompt,
    ]
    with trace.open("wb") as stdout, trace.with_suffix(".stderr").open("wb") as stderr:
        start = time.monotonic()
        try:
            code = subprocess.run(command, cwd=args.repo, stdout=stdout, stderr=stderr,
                                  stdin=subprocess.DEVNULL, timeout=150).returncode
        except subprocess.TimeoutExpired:
            code = 124
        wall_ms = round((time.monotonic() - start) * 1000)

    events = []
    for line in trace.read_text().splitlines():
        try:
            events.append(json.loads(line))
        except json.JSONDecodeError:
            if code != 124:
                raise
    items = [e["item"] for e in events if e["type"] == "item.completed"]
    usage = next((e["usage"] for e in reversed(events) if e["type"] == "turn.completed"), {})
    calls = [i for i in items if i["type"] in {"mcp_tool_call", "command_execution"}]
    approved = len(calls) == 1 and all((
        calls[0].get("server") == "sirius", calls[0].get("tool") == "sirius_impact",
        calls[0].get("arguments") == query, calls[0].get("status") == "completed",
    ))
    payload = calls[0]["result"]["content"][0]["text"] if approved else "{}"
    report = json.loads(payload)
    answer = next((i["text"] for i in reversed(items) if i["type"] == "agent_message"), "")
    try:
        actual = Counter((group["file"], line)
                         for group in json.loads(answer)["files"] for line in group["lines"])
    except (TypeError, KeyError, json.JSONDecodeError):
        actual = Counter()
    status = cli_json(args.bin_dir / "sirius", args.repo, os.environ | env, "daemon", "status")
    target = report.get("target", {})
    exact_tool = (
        approved and report.get("provenance") == "lsp_resolved"
        and all(target.get(key) == val for key, val in DEFINITION.items())
        and positions(report) == expected
    )
    return {
        "pair": pair, "arm": arm, "exit_code": code, "wall_ms": wall_ms,
        "tool_calls": len(calls), "broker_reused": status.get("pid") == pid,
        "analyzer_ms": report.get("cold_start_ms"), "mcp_text_bytes": len(payload.encode()),
        "tool_exact": exact_tool, "answer_exact": actual == expected,
        "missing": sum((expected - actual).values()), "extra": sum((actual - expected).values()),
        **usage, "total_tokens": usage.get("input_tokens", 0) + usage.get("output_tokens", 0),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("repo", type=Path, help="Pinned ripgrep checkout")
    parser.add_argument("output", type=Path, help="Fresh directory for traces and results")
    parser.add_argument("--oracle", type=Path, required=True, help="Independent reference sites JSON")
    parser.add_argument("--target-dir", type=Path, required=True, help="Host Cargo target directory")
    parser.add_argument("--bin-dir", type=Path, default=HERE.parents[1] / "target/release")
    parser.add_argument("--broker-dir", type=Path, required=True, help="Directory for a short temporary socket path")
    parser.add_argument("--pairs", type=int, default=3)
    args = parser.parse_args()
    args.repo, args.output, args.bin_dir = (p.resolve() for p in (args.repo, args.output, args.bin_dir))
    args.broker_dir = args.broker_dir.resolve()
    cli = args.bin_dir / "sirius"
    if args.pairs < 1 or not args.target_dir.is_dir():
        parser.error("provide a positive pair count and an existing Cargo target directory")
    if subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=args.repo, text=True).strip() != TASK["commit"]:
        parser.error(f"checkout must be pinned at {TASK['commit']}")
    tracked_status = ["git", "status", "--porcelain", "--untracked-files=no"]
    if subprocess.check_output(tracked_status, cwd=args.repo):
        parser.error("checkout has tracked changes")
    expected = Counter((site["file"], site["line"]) for site in json.loads(args.oracle.read_text()))
    if expected.total() != 73:
        parser.error("the oracle must include 73 positions")
    args.output.mkdir(mode=0o700)
    (args.output / "schema.json").write_text(json.dumps(SCHEMA))

    with tempfile.TemporaryDirectory(prefix="sirius-ab-", dir=args.broker_dir) as temp:
        env = {
            "SIRIUS_DAEMON_SOCK": str(Path(temp) / "ra.sock"), "SIRIUS_BIN": str(cli),
            "CARGO_TARGET_DIR": str(args.target_dir.resolve()), "CARGO_NET_OFFLINE": "true",
            "SIRIUS_RA_DISABLE_BUILD_SCRIPTS": "true",
        }
        host_env = os.environ | env
        with (args.output / "broker.log").open("wb") as log:
            broker = subprocess.Popen(
                [cli, "--root", args.repo, "daemon", "start", "--no-prewarm", "--idle-secs", "300"],
                cwd=args.repo, env=host_env, stdout=log, stderr=log,
            )
            try:
                for _ in range(50):
                    if cli_json(cli, args.repo, host_env, "daemon", "status").get("pid") == broker.pid:
                        break
                    if broker.poll() is not None:
                        raise RuntimeError("host broker exited before startup")
                    time.sleep(0.1)
                else:
                    raise RuntimeError("host broker socket did not become reachable")
                warmup = cli_json(cli, args.repo, host_env, "impact", QUERY["symbol"], "--lang", "rust",
                                  "--budget", str(QUERY["budget"]), "--strict-provenance")
                if positions(warmup) != expected:
                    raise RuntimeError("host warmup result differs from the independent oracle")
                (args.output / "warmup.json").write_text(json.dumps(warmup))
                failed = False
                with (args.output / "results.jsonl").open("w", buffering=1) as log_rows:
                    for pair in range(1, args.pairs + 1):
                        for compact in (False, True) if pair % 2 else (True, False):
                            row = run_case(args, env, expected, broker.pid, pair, compact)
                            print(json.dumps(row), file=log_rows)
                            print(json.dumps(row), flush=True)
                            failed |= (
                                row["exit_code"] != 0 or row["total_tokens"] <= 0
                                or not (row["tool_exact"] and row["answer_exact"] and row["broker_reused"])
                            )
            finally:
                cli_json(cli, args.repo, host_env, "daemon", "stop")
                broker.wait(timeout=10)
    if subprocess.check_output(tracked_status, cwd=args.repo):
        raise RuntimeError("benchmark changed tracked files")
    if failed:
        raise SystemExit("at least one run failed the benchmark checks")


if __name__ == "__main__":
    main()
