#!/usr/bin/env nu
# Deterministic contract tests for skills/sirius/sirius.nu (nu 0.108+). Run from repo root.

def root [] { pwd }
def skill [] { (root) | path join "skills" "sirius" "sirius.nu" | path expand }
def stub [] { (root) | path join "tests" "skills" "fixtures" "stub-sirius.sh" | path expand }
def trace-path [] { ($env.TMPDIR? | default "/tmp") | path join $"sirius-skill-trace-($nu.pid).json" }

def run-skill [args: list<string>] {
  let skill_path = (skill)
  let r = (nu $skill_path ...$args | complete)
  let doc = (try { $r.stdout | str trim | from json } catch { null })
  { exit: $r.exit_code, doc: $doc, stdout: $r.stdout, stderr: $r.stderr }
}

def judge [name: string, cond: bool, detail: string = ""] {
  if $cond { { name: $name, ok: true, detail: "" } } else { { name: $name, ok: false, detail: $detail } }
}

def trace-argv [path: string] {
  if not ($path | path exists) { return [] }
  try {
  let out = (^python3 -c "import json,sys; d=json.load(open(sys.argv[1])); print(json.dumps(d.get('argv',[])))" $path | str trim)
  if $out == "" { return [] }
  $out | from json
  } catch { [] }
}

def print-results [results: list] {
  for item in $results {
    if $item.ok { print $"PASS ($item.name)" } else { print $"FAIL ($item.name): ($item.detail)" }
  }
  let passed = ($results | where {|r| $r.ok } | length)
  let failed = ($results | where {|r| not $r.ok } | length)
  print $"---\nskills tests: ($passed) passed, ($failed) failed"
  if $failed > 0 { exit 1 }
}

mut results = []

$env.SIRIUS_BIN = "/no/such/sirius-binary"
let r = (run-skill ["doctor"])
$results = ($results | append (judge "missing_binary" (
  $r.exit != 0
  and ($r.doc | get -o code | default "") == "binary_not_found"
  and ($r.doc | get -o ok | default true) == false
) ""))

let trace = (trace-path)
$env.SIRIUS_BIN = (stub)
$env.SIRIUS_STUB_TRACE = $trace
$env.SIRIUS_STUB_CASE = "ok"
let r = (run-skill ["sigs"])
$results = ($results | append (judge "sigs_ok" (($r.doc | get -o ok | default false) == true) ""))
let argv = (trace-argv $trace)
$results = ($results | append (judge "sigs_budget_default" ($argv | any {|a| $a == "--budget=1500" }) ($argv | to json)))
$results = ($results | append (judge "never_json" (not ($argv | any {|a| $a == "--json" }))))
$results = ($results | append (judge "format_flag" ($argv | any {|a| $a == "--format" }) ""))
let _ = (run-skill ["sigs" "--budget" "900"])
let argv2 = (trace-argv $trace)
$results = ($results | append (judge "sigs_budget_override" ($argv2 | any {|a| $a == "--budget=900" }) ($argv2 | to json)))

for item in [
  { name: "workspace_unresolved_stderr", case: "workspace_unresolved_stderr", want: "workspace_unresolved" }
  { name: "workspace_unresolved_body", case: "workspace_unresolved_body", want: "workspace_unresolved" }
  { name: "invocation_failed", case: "invocation_failed", want: "invocation_failed" }
  { name: "incomplete_status", case: "incomplete_status", want: "incomplete" }
  { name: "no_targets", case: "no_targets", want: "no_targets" }
  { name: "incomplete_true", case: "incomplete_true", want: "incomplete" }
  { name: "nonzero", case: "nonzero", want: "sirius_error" }
] {
  $env.SIRIUS_STUB_CASE = $item.case
  let r = (run-skill ["check"])
  $results = ($results | append (judge $item.name (
    ($r.doc | get -o ok | default true) == false
    and ($r.doc | get -o code | default "") == $item.want
    and $r.exit != 0
  ) ($r.doc | to json)))
}

$env.SIRIUS_STUB_CASE = "ok"
let _ = (run-skill ["lookup" "Foo::bar"])
let argv_lu = (trace-argv $trace)
$results = ($results | append (judge "lookup_explain" (
  ($argv_lu | any {|a| $a == "explain" })
  and not ($argv_lu | any {|a| $a == "--with-impact" })
) ($argv_lu | to json)))
let r = (run-skill ["lookup" "Foo::bar"])
$results = ($results | append (judge "lookup_ok" (($r.doc | get -o ok | default false) == true) ""))

let _ = (run-skill ["explain" "Foo::bar"])
let argv_ex = (trace-argv $trace)
$results = ($results | append (judge "explain_strict_default" (
  ($argv_ex | any {|a| $a == "--with-impact" })
  and ($argv_ex | any {|a| $a == "--strict-provenance" })
) ($argv_ex | to json)))
let _ = (run-skill ["explain" "Foo::bar" "--no-strict"])
let argv_ex2 = (trace-argv $trace)
$results = ($results | append (judge "explain_no_strict" (not ($argv_ex2 | any {|a| $a == "--strict-provenance" })) ""))

let _ = (run-skill ["impact" "Foo::bar"])
let argv_im = (trace-argv $trace)
$results = ($results | append (judge "impact_strict_default" ($argv_im | any {|a| $a == "--strict-provenance" }) ($argv_im | to json)))

$env.SIRIUS_STUB_CASE = "doctor_ok"
let r = (run-skill ["doctor"])
$results = ($results | append (judge "doctor_present" (
  ($r.doc | get -o ok | default false) == true
  and ($r.doc | get -o data.nu_present | default false) == true
) ""))

$env.SIRIUS_BIN = "/dev/null/not-sirius"
let r = (run-skill ["doctor"])
$results = ($results | append (judge "doctor_missing" (
  ($r.doc | get -o ok | default true) == false
  and ($r.doc | get -o code | default "") == "binary_not_found"
) ""))

$env.SIRIUS_BIN = (stub)
for v in [
  { args: ["help"], stub_case: "ok" }
  { args: ["sigs"], stub_case: "ok" }
  { args: ["lookup" "X"], stub_case: "ok" }
  { args: ["explain" "X"], stub_case: "ok" }
  { args: ["impact" "X"], stub_case: "ok" }
  { args: ["check"], stub_case: "ok" }
  { args: ["test"], stub_case: "ok" }
  { args: ["trust"], stub_case: "ok" }
  { args: ["review"], stub_case: "ok" }
  { args: ["holes"], stub_case: "ok" }
  { args: ["profile"], stub_case: "ok" }
  { args: ["doctor"], stub_case: "doctor_ok" }
] {
  $env.SIRIUS_STUB_CASE = $v.stub_case
  let r = (run-skill $v.args)
  let name = $"verb_($v.args | first)"
  if $r.doc == null or (not (($r.doc | describe) | str starts-with "record")) {
    $results = ($results | append (judge $name false "stdout is not a single JSON record"))
  }
  if $r.doc != null and (($r.doc | describe) | str starts-with "record") {
    $results = ($results | append (judge $name (($r.stdout | lines | length) == 1) ""))
  }
}

$env.SIRIUS_STUB_CASE = "ok"
let _ = (run-skill ["check" "--repo" "/tmp/ws"])
$results = ($results | append (judge "repo_to_root" ((trace-argv $trace) | any {|a| $a == "--root=/tmp/ws" }) (trace-argv $trace | to json)))

$env.SIRIUS_STUB_CASE = "ok"
let r = (run-skill ["sigs" "--scope" "src/lib.rs"])
$results = ($results | append (judge "scope_space" (($r.doc | get -o ok | default false) == true) ($r.doc | to json)))
let argv_sc = (trace-argv $trace)
$results = ($results | append (judge "scope_space_argv" ($argv_sc | any {|a| $a == "--scope=src/lib.rs" }) ($argv_sc | to json)))

let r = (run-skill ["sigs" "--scope=crates/a"])
$results = ($results | append (judge "scope_equals" (($r.doc | get -o ok | default false) == true) ""))
$results = ($results | append (judge "scope_equals_argv" ((trace-argv $trace) | any {|a| $a == "--scope=crates/a" }) ""))

let r = (run-skill ["sigs" "--scope" "crates/a,crates/b"])
let argv_comma = (trace-argv $trace)
$results = ($results | append (judge "scope_comma" (
  ($argv_comma | any {|a| $a == "--scope=crates/a" })
  and ($argv_comma | any {|a| $a == "--scope=crates/b" })
) ($argv_comma | to json)))

let r = (run-skill ["sigs" "-s" "crates/a" "--scope" "crates/b"])
let argv_rep = (trace-argv $trace)
$results = ($results | append (judge "scope_repeat" (
  ($argv_rep | any {|a| $a == "--scope=crates/a" })
  and ($argv_rep | any {|a| $a == "--scope=crates/b" })
) ($argv_rep | to json)))

let r = (run-skill ["check" "--package" "sirius-cli"])
$results = ($results | append (judge "package_space" (($r.doc | get -o ok | default false) == true) ""))
$results = ($results | append (judge "package_space_argv" ((trace-argv $trace) | any {|a| $a == "--package=sirius-cli" }) ""))

let r = (run-skill ["check" "--package=sirius-core"])
$results = ($results | append (judge "package_equals" (($r.doc | get -o ok | default false) == true) ""))
$results = ($results | append (judge "package_equals_argv" ((trace-argv $trace) | any {|a| $a == "--package=sirius-core" }) ""))

let r = (run-skill ["check" "-p" "pkg-a" "-p" "pkg-b"])
let argv_pkg = (trace-argv $trace)
$results = ($results | append (judge "package_repeat" (
  ($argv_pkg | any {|a| $a == "--package=pkg-a" })
  and ($argv_pkg | any {|a| $a == "--package=pkg-b" })
) ($argv_pkg | to json)))

$env.SIRIUS_STUB_CASE = "ok"
let _ = (run-skill ["trust" "--diff" "--base" "origin/main"])
let argv_tr = (trace-argv $trace)
$results = ($results | append (judge "trust_base_not_scope" (
  (not ($argv_tr | any {|a| $a == "origin/main" }))
  and ($argv_tr | any {|a| $a == "--base=origin/main" })
) ($argv_tr | to json)))

print-results $results