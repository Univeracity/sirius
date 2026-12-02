#!/usr/bin/env nu
# Deterministic Nushell skill for Sirius. Wraps the `sirius` CLI with `--format json`.
# Binary: $env.SIRIUS_BIN, else `sirius-cli`, else `sirius` on PATH.
# Envelope: { ok, command, exit_code, code, data, error, stderr }

const FAIL_STATUSES = ["invocation_failed" "incomplete" "no_targets"]
const DEFAULT_SIGS_BUDGET = 1500

const HELP = {
  commands: [
    { verb: "sigs", usage: "sigs [scope] [--budget 1500] [--compact] [--lang L] [--include-tests]", tier: "Fast (AST)" }
    { verb: "lookup", usage: "lookup <symbol> [--budget N] [--lang L] [--include-tests]", tier: "Fast (AST); maps to explain without --with-impact" }
    { verb: "explain", usage: "explain <symbol> [--budget N] [--lang L] [--include-tests] [--no-strict]", tier: "Semantic (LSP)" }
    { verb: "impact", usage: "impact <symbol> [--budget N] [--lang L] [--compact] [--no-strict]", tier: "Semantic (LSP)" }
    { verb: "check", usage: "check [--since SNAP] [--package-only] [--package PKG] [--offline] [--budget N] [--lang L]", tier: "Compiler" }
    { verb: "test", usage: "test [--affected] [--since SNAP] [--offline] [--budget N] [--lang L]", tier: "Exec" }
    { verb: "trust", usage: "trust [scope] [--diff] [--base REF] [--fail-on-hazards] [--include-tests] [--scan-vendor] [--budget N] [--lang L]", tier: "Fast/Semantic" }
    { verb: "review", usage: "review [--base REF] [--fail-on-hazards] [--fail-on-holes] [--strict-baseline] [--include-tests] [--scan-vendor] [--offline] [--lang L]", tier: "Semantic" }
    { verb: "holes", usage: "holes [scope] [--include-tests] [--budget N] [--lang L]", tier: "Fast (AST)" }
    { verb: "profile", usage: "profile [action=check] [--offline] [--budget N] [--lang L]", tier: "Check" }
    { verb: "doctor", usage: "doctor [--repo PATH]", tier: "Check; verifies nu and binary resolution" }
    { verb: "help", usage: "help", tier: "Meta command table" }
  ]
  globals: "--repo PATH (-> sirius --root), --session ID, --fresh, repeatable --scope PATH"
  envelope: "{ ok, command, exit_code, code, data, error, stderr }"
  fail_closed: "ok:false on missing binary, non-zero exit, workspace_unresolved, status in [invocation_failed, incomplete, no_targets], incomplete:true"
  note: "Always --format json; never --json"
}

def help-envelope [] {
  { ok: true, command: "help", exit_code: 0, code: "ok", data: $HELP, error: null, stderr: "" }
}

def sirius-bin-path [] {
  let over = ($env.SIRIUS_BIN? | default "")
  if $over != "" {
    if ($over | path exists) { return $over }
    return ""
  }
  if (which sirius-cli | is-not-empty) { return "sirius-cli" }
  if (which sirius | is-not-empty) { return "sirius" }
  ""
}

def binary-not-found [command: string] {
  {
    ok: false
    command: $command
    exit_code: 127
    code: "binary_not_found"
    data: null
    error: "sirius is not on PATH; set SIRIUS_BIN to a sirius or sirius-cli binary"
    stderr: ""
  }
}

def finish [e: record] {
  print ($e | to json --raw)
  exit ($e.exit_code? | default (if $e.ok { 0 } else { 1 }))
}

def is-record [v: any] {
  ($v | describe) | str starts-with "record"
}

def parse-json-doc [text: string] {
  let t = ($text | str trim)
  if $t == "" { return null }
  try { $t | from json } catch { null }
}

def parse-doc [stdout: string, stderr: string] {
  let from_out = (parse-json-doc $stdout)
  if $from_out != null { return $from_out }
  parse-json-doc $stderr
}

def fail-code [exit_code: int, doc: any, stdout: string, stderr: string] {
  let blob = ([$stdout $stderr] | str join " ")
  if ($blob | str contains "workspace_unresolved") { return "workspace_unresolved" }
  if $doc == null {
    if $exit_code != 0 { return "sirius_error" }
    return ""
  }
  if not (is-record $doc) {
    if $exit_code != 0 { return "sirius_error" }
    return ""
  }
  let top_code = ($doc | get --optional code | default "")
  if $top_code == "workspace_unresolved" { return "workspace_unresolved" }
  let top_ok = ($doc | get --optional ok)
  if $top_ok == false and ($top_code | str length) > 0 { return $top_code }
  let err = ($doc | get --optional error | default null)
  if $err != null and (is-record $err) {
    let c = ($err | get --optional code | default "")
    if $c == "workspace_unresolved" { return "workspace_unresolved" }
    if ($c | str length) > 0 { return $c }
  }
  if $top_ok == false {
    let c = if $err != null and (is-record $err) { $err | get --optional code | default "sirius_error" } else { "sirius_error" }
    return $c
  }
  let status = ($doc | get --optional status | default "")
  if ($status | str length) > 0 and ($status in $FAIL_STATUSES) { return $status }
  if ($doc | get --optional incomplete | default false) == true { return "incomplete" }
  if $exit_code != 0 { return "sirius_error" }
  ""
}

def build-global-args [
  --repo: string = ""
  --session: string = ""
  --fresh = false
  --scopes: list<string> = []
] {
  mut args = []
  if $repo != "" { $args = ($args | append $"--root=($repo)") }
  if $session != "" { $args = ($args | append $"--session=($session)") }
  if $fresh { $args = ($args | append "--fresh") }
  for s in $scopes {
    if ($s | str trim) != "" { $args = ($args | append $"--scope=($s)") }
  }
  $args = ($args | append ["--format" "json"])
  $args
}

def append-opt [args: list<string>, flag: string, value: string] {
  if $value != "" { $args | append $"($flag)=($value)" } else { $args }
}

def append-switch [args: list<string>, flag: string, on: bool] {
  if $on { $args | append $flag } else { $args }
}

def append-budget [args: list<string>, budget: int] {
  if $budget > 0 { $args | append $"--budget=($budget | into string)" } else { $args }
}

def run-sirius-exe [exe: string, cli_args: list<string>] {
  if ($exe | path parse | get extension | str downcase) == "nu" {
    nu $exe -- ...$cli_args | complete
  } else {
    ^$exe ...$cli_args | complete
  }
}

def invoke-sirius [command: string, cli_args: list<string>] {
  let exe = (sirius-bin-path)
  if $exe == "" { return (binary-not-found $command) }
  let r = (try { run-sirius-exe $exe $cli_args } catch {|err|
    { exit_code: 127, stdout: "", stderr: ($err.msg? | default "not found") }
  })
  let exit_code = ($r.exit_code? | default 1)
  let stdout = ($r.stdout? | default "")
  let stderr = ($r.stderr? | default "")
  let doc = (parse-doc $stdout $stderr)
  let code = (fail-code $exit_code $doc $stdout $stderr)
  if $code != "" {
    mut msg = ""
    if $doc != null and (is-record $doc) {
      $msg = ($doc | get --optional message | default "")
      if ($msg | str length) == 0 {
        let err = ($doc | get --optional error | default null)
        if $err != null and (is-record $err) {
          $msg = ($err | get --optional message | default "")
        }
      }
    }
    if ($msg | str length) == 0 {
      $msg = ([$stderr $stdout] | str join " " | str trim | str substring 0..<400)
    }
    return {
      ok: false
      command: $command
      exit_code: (if $exit_code == 0 { 1 } else { $exit_code })
      code: $code
      data: $doc
      error: (if ($msg | str length) > 0 { $msg } else { $code })
      stderr: ($stderr | str trim | str substring 0..<400)
    }
  }
  {
    ok: true
    command: $command
    exit_code: $exit_code
    code: "ok"
    data: $doc
    error: null
    stderr: ($stderr | str trim | str substring 0..<400)
  }
}

def "main sigs" [
  scope: string = ""
  --budget (-b): int = 1500
  --compact
  --lang: string = ""
  --include-tests
  --repo: string = ""
  --session: string = ""
  --fresh
  --scopes (-s): list<string> = []
  ..._rest: string
] {
  mut args = (build-global-args --repo $repo --session $session --fresh $fresh --scopes $scopes)
  $args = ($args | append "sigs")
  if $scope != "" { $args = ($args | append $scope) }
  $args = (append-budget $args (if $budget > 0 { $budget } else { $DEFAULT_SIGS_BUDGET }))
  $args = (append-opt $args "--lang" $lang)
  $args = (append-switch $args "--compact" $compact)
  $args = (append-switch $args "--include-tests" $include_tests)
  finish (invoke-sirius "sigs" $args)
}

def "main lookup" [
  symbol: string = ""
  --budget (-b): int = 0
  --lang: string = ""
  --include-tests
  --repo: string = ""
  --session: string = ""
  --fresh
  --scopes (-s): list<string> = []
  ..._rest: string
] {
  if $symbol == "" {
    finish { ok: false, command: "lookup", exit_code: 1, code: "usage", data: null, error: "lookup requires a symbol", stderr: "" }
    return
  }
  mut args = (build-global-args --repo $repo --session $session --fresh $fresh --scopes $scopes)
  $args = ($args | append ["explain" $symbol])
  $args = (append-budget $args $budget)
  $args = (append-opt $args "--lang" $lang)
  $args = (append-switch $args "--include-tests" $include_tests)
  finish (invoke-sirius "lookup" $args)
}

def "main explain" [
  symbol: string = ""
  --budget (-b): int = 0
  --lang: string = ""
  --include-tests
  --no-strict
  --repo: string = ""
  --session: string = ""
  --fresh
  --scopes (-s): list<string> = []
  ..._rest: string
] {
  if $symbol == "" {
    finish { ok: false, command: "explain", exit_code: 1, code: "usage", data: null, error: "explain requires a symbol", stderr: "" }
    return
  }
  mut args = (build-global-args --repo $repo --session $session --fresh $fresh --scopes $scopes)
  $args = ($args | append ["explain" $symbol "--with-impact"])
  if not $no_strict { $args = ($args | append "--strict-provenance") }
  $args = (append-budget $args $budget)
  $args = (append-opt $args "--lang" $lang)
  $args = (append-switch $args "--include-tests" $include_tests)
  finish (invoke-sirius "explain" $args)
}

def "main impact" [
  symbol: string = ""
  --budget (-b): int = 0
  --lang: string = ""
  --compact
  --no-strict
  --repo: string = ""
  --session: string = ""
  --fresh
  --scopes (-s): list<string> = []
  ..._rest: string
] {
  if $symbol == "" {
    finish { ok: false, command: "impact", exit_code: 1, code: "usage", data: null, error: "impact requires a symbol", stderr: "" }
    return
  }
  mut args = (build-global-args --repo $repo --session $session --fresh $fresh --scopes $scopes)
  $args = ($args | append ["impact" $symbol])
  if not $no_strict { $args = ($args | append "--strict-provenance") }
  $args = (append-budget $args $budget)
  $args = (append-opt $args "--lang" $lang)
  $args = (append-switch $args "--compact" $compact)
  finish (invoke-sirius "impact" $args)
}

def "main check" [
  --since: string = ""
  --package-only
  --package (-p): list<string> = []
  --offline
  --budget (-b): int = 0
  --lang: string = ""
  --repo: string = ""
  --session: string = ""
  --fresh
  --scopes (-s): list<string> = []
  ..._rest: string
] {
  mut args = (build-global-args --repo $repo --session $session --fresh $fresh --scopes $scopes)
  $args = ($args | append "check")
  $args = (append-opt $args "--since" $since)
  $args = (append-switch $args "--package-only" $package_only)
  for pkg in $package { if ($pkg | str trim) != "" { $args = ($args | append $"--package=($pkg)") } }
  $args = (append-switch $args "--offline" $offline)
  $args = (append-budget $args $budget)
  $args = (append-opt $args "--lang" $lang)
  finish (invoke-sirius "check" $args)
}

def "main test" [
  --affected
  --since: string = ""
  --offline
  --budget (-b): int = 0
  --lang: string = ""
  --repo: string = ""
  --session: string = ""
  --fresh
  --scopes (-s): list<string> = []
  ..._rest: string
] {
  mut args = (build-global-args --repo $repo --session $session --fresh $fresh --scopes $scopes)
  $args = ($args | append "test")
  $args = (append-switch $args "--affected" $affected)
  $args = (append-opt $args "--since" $since)
  $args = (append-switch $args "--offline" $offline)
  $args = (append-budget $args $budget)
  $args = (append-opt $args "--lang" $lang)
  finish (invoke-sirius "test" $args)
}

def "main trust" [
  scope: string = ""
  --diff
  --base: string = ""
  --fail-on-hazards
  --include-tests
  --scan-vendor
  --budget (-b): int = 0
  --lang: string = ""
  --repo: string = ""
  --session: string = ""
  --fresh
  --scopes (-s): list<string> = []
  ..._rest: string
] {
  mut args = (build-global-args --repo $repo --session $session --fresh $fresh --scopes $scopes)
  $args = ($args | append "trust")
  if $scope != "" { $args = ($args | append $scope) }
  $args = (append-switch $args "--diff" $diff)
  $args = (append-opt $args "--base" $base)
  $args = (append-switch $args "--fail-on-hazards" $fail_on_hazards)
  $args = (append-switch $args "--include-tests" $include_tests)
  $args = (append-switch $args "--scan-vendor" $scan_vendor)
  $args = (append-budget $args $budget)
  $args = (append-opt $args "--lang" $lang)
  finish (invoke-sirius "trust" $args)
}

def "main review" [
  --base: string = ""
  --fail-on-hazards
  --fail-on-holes
  --strict-baseline
  --include-tests
  --scan-vendor
  --offline
  --lang: string = ""
  --repo: string = ""
  --session: string = ""
  --fresh
  --scopes (-s): list<string> = []
  ..._rest: string
] {
  mut args = (build-global-args --repo $repo --session $session --fresh $fresh --scopes $scopes)
  $args = ($args | append "review")
  $args = (append-opt $args "--base" $base)
  $args = (append-switch $args "--fail-on-hazards" $fail_on_hazards)
  $args = (append-switch $args "--fail-on-holes" $fail_on_holes)
  $args = (append-switch $args "--strict-baseline" $strict_baseline)
  $args = (append-switch $args "--include-tests" $include_tests)
  $args = (append-switch $args "--scan-vendor" $scan_vendor)
  $args = (append-switch $args "--offline" $offline)
  $args = (append-opt $args "--lang" $lang)
  finish (invoke-sirius "review" $args)
}

def "main holes" [
  scope: string = ""
  --include-tests
  --budget (-b): int = 0
  --lang: string = ""
  --repo: string = ""
  --session: string = ""
  --fresh
  --scopes (-s): list<string> = []
  ..._rest: string
] {
  mut args = (build-global-args --repo $repo --session $session --fresh $fresh --scopes $scopes)
  $args = ($args | append "holes")
  if $scope != "" { $args = ($args | append $scope) }
  $args = (append-switch $args "--include-tests" $include_tests)
  $args = (append-budget $args $budget)
  $args = (append-opt $args "--lang" $lang)
  finish (invoke-sirius "holes" $args)
}

def "main profile" [
  action: string = ""
  --offline
  --budget (-b): int = 0
  --lang: string = ""
  --repo: string = ""
  --session: string = ""
  --fresh
  --scopes (-s): list<string> = []
  ..._rest: string
] {
  let act = if $action == "" { "check" } else { $action }
  mut args = (build-global-args --repo $repo --session $session --fresh $fresh --scopes $scopes)
  $args = ($args | append ["profile" $act])
  $args = (append-switch $args "--offline" $offline)
  $args = (append-budget $args $budget)
  $args = (append-opt $args "--lang" $lang)
  finish (invoke-sirius "profile" $args)
}

def "main doctor" [--repo: string = "", ..._rest: string] {
  let exe = (sirius-bin-path)
  let nu_ok = (which nu | is-not-empty)
  if $exe == "" {
    finish {
      ok: false
      command: "doctor"
      exit_code: 127
      code: "binary_not_found"
      data: { nu_present: $nu_ok, sirius_bin: null }
      error: "sirius is not on PATH; set SIRIUS_BIN to a sirius or sirius-cli binary"
      stderr: ""
    }
    return
  }
  mut args = (build-global-args --repo $repo)
  $args = ($args | append "doctor")
  let e = (invoke-sirius "doctor" $args)
  let data = if $e.data != null and (is-record $e.data) {
    $e.data | merge { nu_present: $nu_ok, sirius_bin: $exe, skill: "sirius.nu" }
  } else {
    { nu_present: $nu_ok, sirius_bin: $exe, skill: "sirius.nu", doctor: $e.data }
  }
  finish ($e | update data $data)
}

def "main help" [] {
  finish (help-envelope)
}

def --wrapped main [...args: string] {
  let cmd = ($args | first | default "help")
  let rest = ($args | skip 1)
  match $cmd {
    "help" => { main help }
    "sigs" => { main sigs ...$rest }
    "lookup" => { main lookup ...$rest }
    "explain" => { main explain ...$rest }
    "impact" => { main impact ...$rest }
    "check" => { main check ...$rest }
    "test" => { main test ...$rest }
    "trust" => { main trust ...$rest }
    "review" => { main review ...$rest }
    "holes" => { main holes ...$rest }
    "profile" => { main profile ...$rest }
    "doctor" => { main doctor ...$rest }
    _ => {
      finish {
        ok: false
        command: $cmd
        exit_code: 1
        code: "usage"
        data: null
        error: $"unknown sirius.nu command: ($cmd)"
        stderr: ""
      }
    }
  }
}