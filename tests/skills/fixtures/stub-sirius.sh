#!/usr/bin/env bash
# Fake sirius binary for deterministic sirius.nu contract tests.
set -euo pipefail

TRACE="${SIRIUS_STUB_TRACE:-}"
CASE="${SIRIUS_STUB_CASE:-ok}"

if [[ -n "$TRACE" ]]; then
  python3 - "$TRACE" "$CASE" "$@" <<'PY'
import json, sys
path, case = sys.argv[1], sys.argv[2]
argv = sys.argv[3:]
with open(path, "w", encoding="utf-8") as f:
    json.dump({"argv": argv, "case": case}, f)
PY
fi

sub=""
for a in "$@"; do
  case "$a" in
    --*) ;;
    sigs|explain|impact|check|test|trust|review|holes|profile|doctor) sub="$a"; break ;;
  esac
done

emit() {
  printf '%s\n' "$1"
  exit "${2:-0}"
}

case "$CASE" in
  workspace_unresolved_stderr)
    emit '{"ok":false,"code":"workspace_unresolved","message":"no workspace workspace_unresolved"}' 1
    ;;
  workspace_unresolved_body)
    emit '{"ok":true,"status":"ok","error":{"code":"workspace_unresolved","message":"unresolved"}}' 0
    ;;
  invocation_failed)
    emit '{"status":"invocation_failed","violations":[]}' 0
    ;;
  incomplete_status)
    emit '{"status":"incomplete","symbols":[]}' 0
    ;;
  no_targets)
    emit '{"status":"no_targets","symbols":[]}' 0
    ;;
  incomplete_true)
    emit '{"incomplete":true,"symbols":[],"status":"ok"}' 0
    ;;
  nonzero)
  printf '{"ok":false,"code":"sirius_error","message":"boom"}\n' >&2
    exit 2
    ;;
  doctor_ok)
    emit '{"ok":true,"status":"ready","tools":{"cargo":true}}' 0
    ;;
  ok)
    case "$sub" in
      sigs) emit '{"status":"ok","symbols":[{"name":"main"}],"budget":1500}' 0 ;;
      explain) emit '{"status":"ok","symbol":{"name":"foo"}}' 0 ;;
      impact) emit '{"status":"ok","symbol":{"name":"foo"},"callers":[]}' 0 ;;
      check) emit '{"status":"ok","diagnostics":[]}' 0 ;;
      test) emit '{"status":"ok","results":[]}' 0 ;;
      trust) emit '{"status":"ok","hazards":[]}' 0 ;;
      review) emit '{"status":"ok","summary":"clean"}' 0 ;;
      holes) emit '{"status":"ok","holes":[]}' 0 ;;
      profile) emit '{"status":"ok","violations":0}' 0 ;;
      doctor) emit '{"ok":true,"status":"ready"}' 0 ;;
      *) emit '{"status":"ok","stub":true}' 0 ;;
    esac
    ;;
  *)
    emit '{"status":"ok","stub":true,"case":"unknown"}' 0
    ;;
esac