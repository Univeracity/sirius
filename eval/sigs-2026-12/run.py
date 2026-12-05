#!/usr/bin/env python3
"""Measure `sirius sigs` packing across release tags on pinned external checkouts.

Deterministic: no model involved. For each binary, case, budget and mode it records
Sirius's reported counts plus raw stdout bytes (an independent size measure), and
checks every shown symbol against a large-budget reference listing from the same binary.
"""
import argparse, json, re, subprocess, sys
from pathlib import Path

CASES = [
    {"id": "ripgrep", "checkout": "ripgrep", "lang": "rust", "scope": None},
    {"id": "ripgrep-searcher", "checkout": "ripgrep", "lang": "rust", "scope": "crates/searcher"},
    {"id": "cobra", "checkout": "cobra", "lang": "go", "scope": None},
]
BUDGETS = [300, 700, 1500, 3000]
REF_BUDGET = 1_000_000
ENTRY = re.compile(r"^L(\d+): (.*?)(?:  // (.*))?$")


def sigs(binary, repo, case, budget, compact):
    cmd = [binary, "--root", str(repo)]
    if case["scope"]:
        cmd += ["--scope", case["scope"]]
    cmd += ["sigs", "--budget", str(budget), "--lang", case["lang"]]
    if compact:
        cmd.append("--compact")
    proc = subprocess.run(cmd, capture_output=True, text=True, timeout=600)
    out = proc.stdout
    try:
        return out, json.loads(out)
    except json.JSONDecodeError:
        try:
            return out, json.loads(proc.stderr)
        except json.JSONDecodeError:
            return out, {"ok": False, "code": f"exit_{proc.returncode}", "stderr": proc.stderr[:200]}


def shown_entries(doc):
    """(file, line, signature, doc) for each shown symbol, in either output shape."""
    for s in doc.get("symbols", []):
        yield s["file"], s["line"], s["signature"], s.get("doc")
    for f in doc.get("files", []):
        for e in f["entries"]:
            m = ENTRY.match(e)
            yield f["file"], int(m.group(1)), m.group(2), m.group(3)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("workspace", type=Path)
    ap.add_argument("binaries", nargs="+", help="label=path")
    args = ap.parse_args()
    for spec in args.binaries:
        label, binary = spec.split("=", 1)
        for case in CASES:
            repo = args.workspace / case["checkout"]
            _, ref = sigs(binary, repo, case, REF_BUDGET, False)
            ref_sigs = {(s["file"], s["line"]): (s["signature"], s.get("doc")) for s in ref["symbols"]}
            for compact in (False, True):
                for budget in BUDGETS:
                    out, doc = sigs(binary, repo, case, budget, compact)
                    row = {"version": label, "case": case["id"], "mode": "compact" if compact else "default",
                           "budget": budget, "ok": doc.get("ok")}
                    if doc.get("ok"):
                        entries = list(shown_entries(doc))
                        mism = [e for e in entries if ref_sigs.get(e[:2], (None,))[0] != e[2]]
                        doc_mism = [e for e in entries if ref_sigs.get(e[:2], (None, None))[1] != e[3]]
                        row.update(total_symbols=doc["total_symbols"], shown_symbols=doc["shown_symbols"],
                                   counted_entries=len(entries), reported_tokens=doc["used_tokens"],
                                   stdout_bytes=len(out.encode()), signature_mismatches=len(mism), doc_mismatches=len(doc_mism),
                                   mismatch_examples=[list(m) for m in mism[:2]])
                    else:
                        row["code"] = doc.get("code")
                    print(json.dumps(row), flush=True)


if __name__ == "__main__":
    sys.exit(main())
