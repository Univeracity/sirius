#!/usr/bin/env python3
"""Run the pinned caller-lookup comparison under fresh Codex sessions."""

import argparse
import concurrent.futures
import json
import os
from pathlib import Path
import random
import shutil
import subprocess
import time


HERE = Path(__file__).resolve().parent
TASKS = json.loads((HERE / "tasks.json").read_text())
MODEL = "gpt-6.2-sol"
EFFORT = "medium"
SIRIUS_BIN = Path(__file__).resolve().parents[2] / "target/release/sirius"


def call_site(site):
    return (site["file"], site["line"], site["function"])


def grade(answer, expected):
    expected_sites = {call_site(site) for site in expected["callers"]}
    try:
        predicted_sites = [call_site(site) for site in answer["callers"]]
        definition_ok = call_site(answer["definition"]) == call_site(expected["definition"])
    except (TypeError, KeyError):
        predicted_sites = []
        definition_ok = False
    predicted_set = set(predicted_sites)
    true_positives = len(predicted_set & expected_sites)
    precision = true_positives / len(predicted_sites) if predicted_sites else 0.0
    recall = true_positives / len(expected_sites)
    return {
        "passed": definition_ok and precision == recall == 1.0,
        "definition_ok": definition_ok,
        "precision": precision,
        "recall": recall,
        "f1": 2 * precision * recall / (precision + recall) if precision + recall else 0.0,
        "missing": sorted(expected_sites - predicted_set),
        "extra": sorted(predicted_set - expected_sites),
    }


def run_case(workspace, traces, go_helper, task_id, arm, repeat):
    task = TASKS[task_id]
    repo = workspace / task["checkout"]
    cache = workspace / "cache"
    trace_name = f"{task_id}-{arm}-{repeat}"
    prompt = f"""Inspect only the checked-out public repository. {task["task"]}
Return one-based repository-relative paths and lines, with the function name
as an unqualified identifier. For a call in a closure, report the nearest
enclosing named function. Report one row per call site and follow the JSON
answer schema. Do not change tracked files or use the network.
"""
    if arm == "sirius_cli":
        prompt += f"Start with the installed CLI command: {task['sirius_command']}. You may verify results using normal local shell tools."
    else:
        prompt += "Use normal local shell tools such as rg, git grep, or sed. Sirius tools are unavailable."

    # Both arms use the same dependencies and shell tools. Only the treatment
    # adds the Sirius binary directory to PATH.
    suite_paths = [str(Path(shutil.which("rg")).parent), str(Path.home() / ".cargo/bin"),
                   "/usr/local/go/bin", "/usr/local/bin", "/usr/bin", "/bin"]
    if arm == "sirius_cli":
        suite_paths.insert(0, str(SIRIUS_BIN.parent))
    env = os.environ | {
        "PATH": os.pathsep.join(suite_paths),
        "CARGO_TARGET_DIR": str(cache / "ripgrep-target"),
        "CARGO_NET_OFFLINE": "true",
        "GOCACHE": str(cache / "go-build"),
        "GOMODCACHE": str(cache / "go-mod"),
        "GOTOOLCHAIN": "local",
        "GOPROXY": "off",
        "XDG_CACHE_HOME": str(cache),
    }
    if arm == "sirius_cli":
        env["SIRIUS_GO_HELPER"] = str(go_helper)
    command = [
        shutil.which("codex"), "exec", "--ignore-user-config", "--ignore-rules",
        "--cd", str(repo), "--ephemeral", "--sandbox", "workspace-write", "--add-dir", str(cache),
        "--disable", "apps", "--disable", "plugins", "--json", "--model", MODEL,
        "-c", f'model_reasoning_effort="{EFFORT}"', "-c", 'approval_policy="never"',
        "-c", "mcp_servers={}", "-c", "project_doc_max_bytes=0", "-c", "allow_login_shell=false",
        "--output-schema", str(HERE / "answer-schema.json"), prompt,
    ]
    started = time.monotonic()
    with (traces / f"{trace_name}.jsonl").open("wb") as stdout, (traces / f"{trace_name}.stderr").open("wb") as stderr:
        try:
            completed = subprocess.run(command, cwd=repo, env=env, stdout=stdout,
                                       stderr=stderr, stdin=subprocess.DEVNULL, timeout=180)
            exit_code = completed.returncode
        except subprocess.TimeoutExpired:
            exit_code = 124
    wall_ms = round((time.monotonic() - started) * 1000)
    usage = {"input_tokens": 0, "cached_input_tokens": 0, "output_tokens": 0}
    commands = 0
    sirius_used = False
    answer = None
    for line in (traces / f"{trace_name}.jsonl").read_text(errors="replace").splitlines():
        try:
            event = json.loads(line)
        except json.JSONDecodeError:
            continue
        if event.get("type") == "turn.completed":
            for key in usage:
                usage[key] += event["usage"].get(key, 0)
        if event.get("type") == "item.completed":
            item = event["item"]
            if item.get("type") == "command_execution":
                commands += 1
                sirius_used |= "sirius " in item.get("command", "")
            elif item.get("type") == "agent_message":
                try:
                    answer = json.loads(item.get("text", ""))
                except json.JSONDecodeError:
                    pass
    result = grade(answer, task["expected"])
    tracked_clean = not subprocess.check_output(
        ["git", "status", "--porcelain", "--untracked-files=no"], cwd=repo
    ).strip()
    result["passed"] &= exit_code == 0 and tracked_clean
    return {
        "task": task_id, "repo": task["repo"], "commit": task["commit"], "arm": arm,
        "repeat": repeat, "model": MODEL, "reasoning_effort": EFFORT,
        "exit_code": exit_code, "wall_ms": wall_ms, "tool_calls": commands,
        "sirius_used": sirius_used, "tracked_files_clean": tracked_clean, **usage,
        "total_tokens": usage["input_tokens"] + usage["output_tokens"], **result,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("workspace", type=Path, help="Pinned ripgrep and cobra checkouts plus cache/")
    parser.add_argument("output", type=Path, help="Fresh directory for full traces and run metrics")
    parser.add_argument("--go-helper", type=Path, required=True, help="Path to the built Sirius Go helper")
    parser.add_argument("--task", choices=TASKS, action="append")
    parser.add_argument("--repeats", type=int, default=5)
    parser.add_argument("--workers", type=int, default=2)
    args = parser.parse_args()
    workspace = args.workspace.resolve()
    go_helper = args.go_helper.resolve()
    if not os.access(go_helper, os.X_OK):
        parser.error(f"Sirius Go helper is not executable: {go_helper}")
    selected = args.task or list(TASKS)
    for task_id in selected:
        task = TASKS[task_id]
        repo = workspace / task["checkout"]
        commit = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo, text=True).strip()
        if commit != task["commit"] or subprocess.check_output(
            ["git", "status", "--porcelain", "--untracked-files=no"], cwd=repo
        ).strip():
            parser.error(f"{repo} must be clean at {task['commit']}")
    args.output.mkdir(parents=True, exist_ok=False, mode=0o700)
    traces = args.output / "traces"
    traces.mkdir()
    order = [
        (task, arm, repeat) for task in selected for arm in ("raw_cli", "sirius_cli")
        for repeat in range(1, args.repeats + 1)
    ]
    random.Random(20261201).shuffle(order)
    with (args.output / "results.jsonl").open("w") as results:
        with concurrent.futures.ThreadPoolExecutor(max_workers=args.workers) as pool:
            runs = [pool.submit(run_case, workspace, traces, go_helper, *case) for case in order]
            for run in concurrent.futures.as_completed(runs):
                row = json.dumps(run.result(), sort_keys=True)
                results.write(row + "\n")
                results.flush()
                print(row, flush=True)


if __name__ == "__main__":
    main()
