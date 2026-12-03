#!/usr/bin/env python3
"""Check pinned SHA-256 hashes of externally linked community skill files.

Exits:
  0 - all pinned file hashes and directory entries match
  1 - drift detected (file content changed or directory entries changed)
  2 - configuration, network, or GitHub API error
"""

from __future__ import annotations

import hashlib
import json
import os
import sys
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

DEFAULT_MANIFEST = Path(__file__).with_name("external-links.json")


def gh_request(url: str, accept: str) -> bytes:
    headers = {
        "Accept": accept,
        "User-Agent": "sirius-external-link-check",
        "X-GitHub-Api-Version": "2022-11-28",
    }
    token = os.environ.get("GITHUB_TOKEN") or os.environ.get("GH_TOKEN")
    if token:
        headers["Authorization"] = f"Bearer {token}"
    req = urllib.request.Request(url, headers=headers)
    with urllib.request.urlopen(req, timeout=20) as resp:
        return resp.read()


def contents_url(repo: str, path: str, ref: str) -> str:
    quoted_path = urllib.parse.quote(path.lstrip("/"), safe="/")
    quoted_ref = urllib.parse.quote(ref, safe="")
    return f"https://api.github.com/repos/{repo}/contents/{quoted_path}?ref={quoted_ref}"


def check_entry(entry: dict) -> list[str]:
    issues: list[str] = []
    repo = entry["repo"]
    ref = entry.get("ref", "main")
    directory = entry.get("directory")
    expected_entries = entry.get("expected_entries")
    files: dict[str, str] = entry.get("files", {})

    if directory and expected_entries is not None:
        raw = gh_request(
            contents_url(repo, directory, ref),
            accept="application/vnd.github+json",
        )
        listing = json.loads(raw.decode("utf-8"))
        if not isinstance(listing, list):
            issues.append(f"{directory}: expected directory listing, got non-list")
        else:
            actual = sorted(item["name"] for item in listing if isinstance(item, dict) and "name" in item)
            expected = sorted(expected_entries)
            added = sorted(set(actual) - set(expected))
            removed = sorted(set(expected) - set(actual))
            if added:
                issues.append(f"{directory}: new entries added: {', '.join(added)}")
            if removed:
                issues.append(f"{directory}: entries removed: {', '.join(removed)}")

    for path, expected_sha256 in files.items():
        data = gh_request(
            contents_url(repo, path, ref),
            accept="application/vnd.github.raw",
        )
        actual_sha256 = hashlib.sha256(data).hexdigest()
        if actual_sha256 != expected_sha256:
            issues.append(
                f"{path}: sha256 changed (pinned {expected_sha256[:12]}..., live {actual_sha256})"
            )

    return issues


def write_summary(lines: list[str]) -> None:
    summary_path = os.environ.get("GITHUB_STEP_SUMMARY")
    if not summary_path:
        return
    with open(summary_path, "a", encoding="utf-8") as fh:
        fh.write("\n".join(lines) + "\n")


def main() -> int:
    manifest_path = Path(sys.argv[1]) if len(sys.argv) > 1 else DEFAULT_MANIFEST
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        links = manifest["links"]
    except Exception as exc:
        print(f"error: failed to load manifest {manifest_path}: {exc}", file=sys.stderr)
        return 2

    any_drift = False
    summary_lines = ["## External Linked File Drift Check", ""]

    for entry in links:
        entry_id = entry["id"]
        repo = entry["repo"]
        ref = entry.get("ref", "main")
        reviewed = entry.get("reviewed_commit")
        try:
            issues = check_entry(entry)
        except urllib.error.HTTPError as exc:
            print(f"error: GitHub API returned HTTP {exc.code} for {entry_id} ({repo}): {exc.reason}", file=sys.stderr)
            return 2
        except Exception as exc:
            print(f"error: failed checking {entry_id} ({repo}): {exc}", file=sys.stderr)
            return 2

        if issues:
            any_drift = True
            compare_url = (
                f"https://github.com/{repo}/compare/{reviewed}...{ref}"
                if reviewed
                else f"https://github.com/{repo}/tree/{ref}"
            )
            print(f"DRIFT [{entry_id}] ({repo}@{ref}):")
            summary_lines.append(f"- **DRIFT** `{entry_id}` (`{repo}@{ref}`) — [review diff]({compare_url})")
            for issue in issues:
                print(f"  - {issue}")
                summary_lines.append(f"  - `{issue}`")
            print(f"  Review diff: {compare_url}")
        else:
            print(f"OK [{entry_id}] ({repo}@{ref}): all pinned file hashes match")
            summary_lines.append(f"- **OK** `{entry_id}` (`{repo}@{ref}`): all pinned hashes match")

    write_summary(summary_lines)
    return 1 if any_drift else 0


if __name__ == "__main__":
    sys.exit(main())
