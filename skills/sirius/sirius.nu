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
  globals: "--repo PATH (-> sirius --root), --session ID, --fresh, --scope PATH / -s (repeatable or comma-separated), check: --package PKG / -p (repeatable)"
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


def skill-parsed-scopes [] {
  try { ($env.SIRIUS_SKILL_SCOPES? | from json) } catch { [] }
}

def skill-parsed-packages [] {
  try { ($env.SIRIUS_SKILL_PACKAGES? | from json) } catch { [] }
}

def push-scope-tokens [scopes: list<string>, val: string] {
  mut out = $scopes
  for part in ($val | split row ",") {
    let p = ($part | str trim)
    if $p != "" { $out = ($out | append $p) }
  }
  $out
}

def parse-skill-argv [argv: list<string>] {
  mut scopes = []
  mut packages = []
  mut out = []
  mut i = 0
  while $i < ($argv | length) {
    let tok = ($argv | get $i)
    if $tok == "--scope" or $tok == "-s" {
      $i = $i + 1
      if $i < ($argv | length) {
        $scopes = (push-scope-tokens $scopes ($argv | get $i))
        $i = $i + 1
      }
    } else if $tok == "--package" or $tok == "-p" {
      $i = $i + 1
      if $i < ($argv | length) {
        let val = (($argv | get $i) | str trim)
        if $val != "" { $packages = ($packages | append $val) }
        $i = $i + 1
      }
    } else if ($tok | str starts-with "--scope=") or ($tok | str starts-with "-s=") {
      let val = ($tok | split row "=" | skip 1 | str join "=")
      $scopes = (push-scope-tokens $scopes $val)
      $i = $i + 1
    } else if ($tok | str starts-with "--package=") or ($tok | str starts-with "-p=") {
      let val = ($tok | split row "=" | skip 1 | str join "=" | str trim)
      if $val != "" { $packages = ($packages | append $val) }
      $i = $i + 1
    } else {
      $out = ($out | append $tok)
      $i = $i + 1
    }
  }
  { argv: $out, scopes: $scopes, packages: $packages }
}

def take-eq [tok: string, prefix: string] {
  if ($tok | str starts-with $"($prefix)=") {
    ($tok | split row "=" | skip 1 | str join "=")
  } else {
    null
  }
}

def parse-common-flags [argv: list<string>] {
  mut repo = ""
  mut session = ""
  mut fresh = false
  mut budget = -1
  mut lang = ""
  mut compact = false
  mut include_tests = false
  mut offline = false
  mut since = ""
  mut positionals = []
  mut rest = []
  mut i = 0
  while $i < ($argv | length) {
    let t = ($argv | get $i)
    if $t == "--repo" {
      $i = $i + 1
      if $i < ($argv | length) { $repo = ($argv | get $i) }
    } else if $t == "--session" {
      $i = $i + 1
      if $i < ($argv | length) { $session = ($argv | get $i) }
    } else if $t == "--fresh" { $fresh = true
    } else if $t == "--budget" or $t == "-b" {
      $i = $i + 1
      if $i < ($argv | length) { $budget = ($argv | get $i | into int) }
    } else if $t == "--lang" {
      $i = $i + 1
      if $i < ($argv | length) { $lang = ($argv | get $i) }
    } else if $t == "--compact" { $compact = true
    } else if $t == "--include-tests" { $include_tests = true
    } else if $t == "--offline" { $offline = true
    } else if $t == "--since" {
      $i = $i + 1
      if $i < ($argv | length) { $since = ($argv | get $i) }
    } else if $t == "--base" {
      $i = $i + 1
      if $i < ($argv | length) {
        $rest = ($rest | append ["--base" ($argv | get $i)])
      } else {
        $rest = ($rest | append "--base")
      }
    } else if (take-eq $t "--repo") != null { $repo = (take-eq $t "--repo")
    } else if (take-eq $t "--session") != null { $session = (take-eq $t "--session")
    } else if (take-eq $t "--budget") != null { $budget = ((take-eq $t "--budget") | into int)
    } else if (take-eq $t "--lang") != null { $lang = (take-eq $t "--lang")
    } else if (take-eq $t "--since") != null { $since = (take-eq $t "--since")
    } else if (take-eq $t "--base") != null {
      $rest = ($rest | append ["--base" (take-eq $t "--base")])
    } else if ($t | str starts-with "--") or (($t | str starts-with "-") and ($t | str length) == 2) {
      $rest = ($rest | append $t)
    } else {
      $positionals = ($positionals | append $t)
    }
    $i = $i + 1
  }
  { repo: $repo, session: $session, fresh: $fresh, budget: $budget, lang: $lang, compact: $compact, include_tests: $include_tests, offline: $offline, since: $since, positionals: $positionals, rest: $rest }
}

def rest-has [rest: list<string>, flag: string] { $rest | any {|x| $x == $flag } }

def rest-opt [rest: list<string>, flag: string] {
  mut i = 0
  while $i < ($rest | length) {
    let t = ($rest | get $i)
    if $t == $flag {
      $i = $i + 1
      if $i < ($rest | length) { return (($rest | get $i) | str trim) }
      return ""
    }
    if ($t | str starts-with $"($flag)=") {
      return ($t | split row "=" | skip 1 | str join "=")
    }
    $i = $i + 1
  }
  ""
}

def build-global-args [
  --repo: string = ""
  --session: string = ""
  --fresh = false
] {
  mut args = []
  if $repo != "" { $args = ($args | append $"--root=($repo)") }
  if $session != "" { $args = ($args | append $"--session=($session)") }
  if $fresh { $args = ($args | append "--fresh") }
  for s in (skill-parsed-scopes) {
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

def do-sigs [argv: list<string>] {
  let c = (parse-common-flags $argv)
  let scope = ($c.positionals | get 0? | default "")
  let budget = if $c.budget >= 0 { $c.budget } else { $DEFAULT_SIGS_BUDGET }
  mut args = (build-global-args --repo $c.repo --session $c.session --fresh $c.fresh)
  $args = ($args | append "sigs")
  if $scope != "" { $args = ($args | append $scope) }
  $args = (append-budget $args (if $budget > 0 { $budget } else { $DEFAULT_SIGS_BUDGET }))
  $args = (append-opt $args "--lang" $c.lang)
  $args = (append-switch $args "--compact" $c.compact)
  $args = (append-switch $args "--include-tests" $c.include_tests)
  finish (invoke-sirius "sigs" $args)
}

def do-lookup [argv: list<string>] {
  let c = (parse-common-flags $argv)
  let symbol = ($c.positionals | get 0? | default "")
  let budget = if $c.budget >= 0 { $c.budget } else { 0 }
  if $symbol == "" {
    finish { ok: false, command: "lookup", exit_code: 1, code: "usage", data: null, error: "lookup requires a symbol", stderr: "" }
    return
  }
  mut args = (build-global-args --repo $c.repo --session $c.session --fresh $c.fresh)
  $args = ($args | append ["explain" $symbol])
  $args = (append-budget $args $budget)
  $args = (append-opt $args "--lang" $c.lang)
  $args = (append-switch $args "--include-tests" $c.include_tests)
  finish (invoke-sirius "lookup" $args)
}

def do-explain [argv: list<string>] {
  let c = (parse-common-flags $argv)
  let symbol = ($c.positionals | get 0? | default "")
  let budget = if $c.budget >= 0 { $c.budget } else { 0 }
  let skip_strict = (rest-has $c.rest "--no-strict")
  if $symbol == "" {
    finish { ok: false, command: "explain", exit_code: 1, code: "usage", data: null, error: "explain requires a symbol", stderr: "" }
    return
  }
  mut args = (build-global-args --repo $c.repo --session $c.session --fresh $c.fresh)
  $args = ($args | append ["explain" $symbol "--with-impact"])
  if not $skip_strict { $args = ($args | append "--strict-provenance") }
  $args = (append-budget $args $budget)
  $args = (append-opt $args "--lang" $c.lang)
  $args = (append-switch $args "--include-tests" $c.include_tests)
  finish (invoke-sirius "explain" $args)
}

def do-impact [argv: list<string>] {
  let c = (parse-common-flags $argv)
  let symbol = ($c.positionals | get 0? | default "")
  let budget = if $c.budget >= 0 { $c.budget } else { 0 }
  let skip_strict = (rest-has $c.rest "--no-strict")
  if $symbol == "" {
    finish { ok: false, command: "impact", exit_code: 1, code: "usage", data: null, error: "impact requires a symbol", stderr: "" }
    return
  }
  mut args = (build-global-args --repo $c.repo --session $c.session --fresh $c.fresh)
  $args = ($args | append ["impact" $symbol])
  if not $skip_strict { $args = ($args | append "--strict-provenance") }
  $args = (append-budget $args $budget)
  $args = (append-opt $args "--lang" $c.lang)
  $args = (append-switch $args "--compact" $c.compact)
  finish (invoke-sirius "impact" $args)
}

def do-check [argv: list<string>] {
  let c = (parse-common-flags $argv)
  mut args = (build-global-args --repo $c.repo --session $c.session --fresh $c.fresh)
  $args = ($args | append "check")
  $args = (append-opt $args "--since" $c.since)
  $args = (append-switch $args "--package-only" (rest-has $c.rest "--package-only"))
  $args = ($args | append (skill-parsed-packages | each {|pkg|
    if ($pkg | str trim) != "" { $"--package=($pkg)" }
  } | where $it != null))
  $args = (append-switch $args "--offline" $c.offline)
  $args = (append-budget $args (if $c.budget >= 0 { $c.budget } else { 0 }))
  $args = (append-opt $args "--lang" $c.lang)
  finish (invoke-sirius "check" $args)
}

def do-test [argv: list<string>] {
  let c = (parse-common-flags $argv)
  mut args = (build-global-args --repo $c.repo --session $c.session --fresh $c.fresh)
  $args = ($args | append "test")
  $args = (append-switch $args "--affected" (rest-has $c.rest "--affected"))
  $args = (append-opt $args "--since" $c.since)
  $args = (append-switch $args "--offline" $c.offline)
  $args = (append-budget $args (if $c.budget >= 0 { $c.budget } else { 0 }))
  $args = (append-opt $args "--lang" $c.lang)
  finish (invoke-sirius "test" $args)
}

def do-trust [argv: list<string>] {
  let c = (parse-common-flags $argv)
  let scope = ($c.positionals | get 0? | default "")
  let budget = if $c.budget >= 0 { $c.budget } else { 0 }
  mut args = (build-global-args --repo $c.repo --session $c.session --fresh $c.fresh)
  $args = ($args | append "trust")
  if $scope != "" { $args = ($args | append $scope) }
  $args = (append-switch $args "--diff" (rest-has $c.rest "--diff"))
  $args = (append-opt $args "--base" (rest-opt $c.rest "--base"))
  $args = (append-switch $args "--fail-on-hazards" (rest-has $c.rest "--fail-on-hazards"))
  $args = (append-switch $args "--include-tests" $c.include_tests)
  $args = (append-switch $args "--scan-vendor" (rest-has $c.rest "--scan-vendor"))
  $args = (append-budget $args $budget)
  $args = (append-opt $args "--lang" $c.lang)
  finish (invoke-sirius "trust" $args)
}

def do-review [argv: list<string>] {
  let c = (parse-common-flags $argv)
  mut args = (build-global-args --repo $c.repo --session $c.session --fresh $c.fresh)
  $args = ($args | append "review")
  $args = (append-opt $args "--base" (rest-opt $c.rest "--base"))
  $args = (append-switch $args "--fail-on-hazards" (rest-has $c.rest "--fail-on-hazards"))
  $args = (append-switch $args "--fail-on-holes" (rest-has $c.rest "--fail-on-holes"))
  $args = (append-switch $args "--strict-baseline" (rest-has $c.rest "--strict-baseline"))
  $args = (append-switch $args "--include-tests" $c.include_tests)
  $args = (append-switch $args "--scan-vendor" (rest-has $c.rest "--scan-vendor"))
  $args = (append-switch $args "--offline" $c.offline)
  $args = (append-opt $args "--lang" $c.lang)
  finish (invoke-sirius "review" $args)
}

def do-holes [argv: list<string>] {
  let c = (parse-common-flags $argv)
  let scope = ($c.positionals | get 0? | default "")
  let budget = if $c.budget >= 0 { $c.budget } else { 0 }
  mut args = (build-global-args --repo $c.repo --session $c.session --fresh $c.fresh)
  $args = ($args | append "holes")
  if $scope != "" { $args = ($args | append $scope) }
  $args = (append-switch $args "--include-tests" $c.include_tests)
  $args = (append-budget $args $budget)
  $args = (append-opt $args "--lang" $c.lang)
  finish (invoke-sirius "holes" $args)
}

def do-profile [argv: list<string>] {
  let c = (parse-common-flags $argv)
  let action = ($c.positionals | get 0? | default "")
  let budget = if $c.budget >= 0 { $c.budget } else { 0 }
  let act = if $action == "" { "check" } else { $action }
  mut args = (build-global-args --repo $c.repo --session $c.session --fresh $c.fresh)
  $args = ($args | append ["profile" $act])
  $args = (append-switch $args "--offline" $c.offline)
  $args = (append-budget $args $budget)
  $args = (append-opt $args "--lang" $c.lang)
  finish (invoke-sirius "profile" $args)
}

def do-doctor [argv: list<string>] {
  let c = (parse-common-flags $argv)
  let repo = $c.repo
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
  mut args = (build-global-args --repo $c.repo)
  $args = ($args | append "doctor")
  let e = (invoke-sirius "doctor" $args)
  let data = if $e.data != null and (is-record $e.data) {
    $e.data | merge { nu_present: $nu_ok, sirius_bin: $exe, skill: "sirius.nu" }
  } else {
    { nu_present: $nu_ok, sirius_bin: $exe, skill: "sirius.nu", doctor: $e.data }
  }
  finish ($e | update data $data)
}

def do-help [] {
  finish (help-envelope)
}


def --wrapped main [...args: string] {
  let cmd = ($args | first | default "help")
  let parsed = (parse-skill-argv ($args | skip 1))
  $env.SIRIUS_SKILL_SCOPES = ($parsed.scopes | to json)
  $env.SIRIUS_SKILL_PACKAGES = ($parsed.packages | to json)
  let argv = $parsed.argv
  match $cmd {
    "help" => { do-help }
    "sigs" => { do-sigs $argv }
    "lookup" => { do-lookup $argv }
    "explain" => { do-explain $argv }
    "impact" => { do-impact $argv }
    "check" => { do-check $argv }
    "test" => { do-test $argv }
    "trust" => { do-trust $argv }
    "review" => { do-review $argv }
    "holes" => { do-holes $argv }
    "profile" => { do-profile $argv }
    "doctor" => { do-doctor $argv }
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
