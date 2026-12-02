# Sirius: design v0.2 (Agent Tooling Layer for Rust & Go)

Status: draft for review, Nov 28, 2026.

Conventions in this doc:
- **[D]** marks a design decision made here.
- **[Dev]** marks an agent-ergonomics pattern adopted from the complementary Develish project.
- **[R]** marks a risk.

---

## 1. Thesis and pivot from v0.1

Sirius is an **agent-first semantic tooling layer** in front of **Rust and Go** (with Zig deferred to a later phase, if warranted). It gives coding agents and human reviewers one compact, deterministic, token-budgeted interface over both languages so agents can leverage each language where it is strongest without drowning in raw compiler/LSP noise.

### Why v0.2 pivots away from a new language (v0.1)
1. **Pretraining and ecosystem gravity:** Frontier models already carry billions of tokens of Rust and Go idioms, standard libraries, compiler error patterns, and RL repair trajectories. Abandoning them for a brand-new language imposes a massive upfront pass@1 and adoption penalty.
2. **Most v0.1 wins do not require a new compiler:** Compact API skeletons (`sigs`), normalized JSON diagnostics with machine-applicable patches, signature blast-radius queries (`impact`), typed holes, canonical formatting, strict lint profiles, and authority auditing (`trust`) can all be delivered over Rust and Go.
3. **Order-of-magnitude lower complexity:** v0.1 bundled an unproven language thesis with a ~400k–750k LOC LLVM-free multi-target toolchain. v0.2 targets **~17k–31k core LOC** (plus tests and eval harness), ships immediate value on real repositories, and establishes the **missing baseline** (`Rust/Go + agent tooling`) needed to evaluate whether any language-level invention is ever justified.

### Scope posture: Mode A first (and likely final)
- **[D] Mode A (in scope for v1):** One unified agent tooling layer across Rust and Go workspaces—consistent commands, JSON schemas, token budgets, strict profiles, and authority ledgers.
- **[D] Mode B (out of scope for v1):** Polyglot FFI/IPC bridge generation and cross-language symbol graphs inside mixed Rust+Go repositories. Revisit only if real projects demonstrate strong demand.
- **[D] Language order:** Ship **Rust + Go** together in v1 to prove the adapter abstraction is genuinely multi-language. Defer **Zig** to Phase 3 (if introduced at all), because `zls` semantic/comptime coverage and Zig pre-1.0 stability lag `rust-analyzer` and `go/types`.

---

## 2. Boundaries and relationship to Develish

Develish deliberately stops short of static code analysis (*"without turning Develish into a code analyzer"*). Sirius fills that exact complementary slot with zero overlap:

| Concern | Owner | Notes |
|---|---|---|
| Work queues, leases, handoffs, causal turn cursors, multi-agent intents | **Develish** | Sirius never manages tasks or work items |
| Language-aware semantic queries (`sigs`, `impact`, `holes`), normalized compiler/test diagnostics, dialect profiles, authority diffs (`trust`) | **Sirius** | Develish never parses code or drives compilers semantically |
| Verification execution & evidence handoff | **Bridge** | Sirius emits normalized results compatible with Develish's `record_tool_result` contract and runs cleanly as a Develish profile plugin |

### Explicit non-goals (v1)
- Not a new programming language, IR, compiler backend, or build system replacement (`cargo` and `go` remain authoritative for building and dependency resolution).
- Not a thin, generic LSP-to-MCP pass-through (raw LSP payloads are too verbose and noisy for agent loops).
- Not an autonomous coding loop, planner, or hidden state database.
- Not a safety certification tool (`sirius trust` is advisory review evidence, not a formal proof).

---

## 3. Goals and measurable targets

1. **Measurable agent uplift:** Reduce total tokens-to-green and/or repair iterations by **≥20%** on multi-file Rust and Go tasks versus plain `cargo`/`go`, with equal or higher `pass@1` across at least two model families (§9).
2. **Low-latency feedback:**
   - AST-level queries (`sigs`, `trust`) on a 50k LOC workspace in under **250 ms**.
   - Warm incremental `check` / `impact` within **1.5×** of raw `cargo check` / `go build` latency.
3. **Context discipline [Dev]:** Routine commands stay small and bounded; raw stdout/stderr and full compiler JSON live in `.sirius-artifacts/<run>/` and are referenced by path.
4. **Honest provenance [Dev]:** Every semantic result explicitly declares how it was produced (`compiler_verified`, `lsp_resolved`, `ast_only`, `advisory`). No silent degradation to regex guessing.
5. **Dogfooding:** Sirius is implemented in **Rust** (with a small **Go** semantic helper binary), so both v1 target languages are dogfooded continuously on Sirius's own repository.

---

## 4. Core protocol (`sirius.code.v1`) and output discipline

[D][Dev] Sirius exposes one transport-neutral operation core (`sirius.code.v1`). The CLI (`sirius`) and MCP stdio server (`sirius-mcp`) are thin adapters over the same core—semantics are defined in the protocol, never in MCP glue.

### Conventions adopted from Develish
- **JSON by default:** Every command returns compact, deterministic JSON on stdout. `--human` (or `SIRIUS_FORMAT=human`) is a pure presentation adapter over the same result structs.
- **Structured errors:** Operational failures emit compact JSON on stderr with a stable error code and nonzero exit code—never raw panic traces.
- **Root discovery:** Walk upward to the nearest `.sirius.toml`, `Cargo.toml` workspace root, `go.mod`, or Git root. Honor `--root` / `$SIRIUS_ROOT`. Never silently cross a Git worktree boundary to bind to an unrelated parent project.
- **Compactness + artifacts by reference:** Routine commands return counts, grouped items, first actionable failures, file/line anchors, and an `artifact_ref` path under `.sirius-artifacts/<run>/` (gitignored). Full logs require `--full-output` or reading the artifact explicitly.
- **Explainable token budgets (`--budget N`) + omission traces:** Queries that can return many items (`sigs`, `impact`, `check`, `trust`) accept a token budget (with safe compact defaults). Every response lists estimated token cost and an explicit `omissions` array stating *what* was left out, *why*, and the exact narrower `sirius` command to fetch it.
- **Causal diagnostic deltas (`--since <snapshot-id>`):** `check` and `test` return a content-hashed `snapshot_id`. Passing `--since <snapshot-id>` on the next repair turn returns only `resolved`, `new`, and `persistent_count` instead of re-emitting unchanged errors. An unknown or expired snapshot fails closed with `reset_required`.
- **Provenance labeling:** Every semantic fact carries a provenance tier:
  - `compiler_verified` (`rustc`/`cargo check`, `go/types`, `go vet`)
  - `lsp_resolved` (`rust-analyzer`)
  - `ast_only` (`syn` / `go/ast` syntactic scan)
  - `advisory` (lint profiles, `trust` authority heuristics)
  - Passing `--strict-provenance` fails closed rather than falling back from `compiler_verified`/`lsp_resolved` to `ast_only`.

---

## 5. Command surface

### 5.1 Discovery and readiness (Phase 1)
- `sirius capabilities` — prints the versioned `sirius.code.v1` contract, supported languages, enabled commands, and schema versions.
- `sirius doctor` — read-only environment and workspace readiness check: detects workspace root, language(s), `cargo`/`rustc`/`clippy`/`rustfmt`/`rust-analyzer`, `go`/`sirius-go-helper`/`golangci-lint`, and config validity. Never installs tools or mutates files.

### 5.2 Core MVP commands (Phase 1)

| Command | Purpose | Why it beats raw `cargo` / `go` / LSP |
|---|---|---|
| `sirius sigs [scope] [--budget N]` | Compact canonical API skeleton: types, traits/interfaces, function signatures, and doc first-lines, with bodies stripped | Cuts context-read tokens sharply vs. reading full source files |
| `sirius explain <symbol>` | Focused view of one symbol: full signature, doc summary, defining file/line, fields/methods, and direct callers count | Replaces multi-step grep + file-slice reads |
| `sirius check [--since <id>] [--budget N]` | Runs compiler check (`cargo check --message-format=json` / `go/types` + `go build -o /dev/null`), deduplicates/ranks errors, attaches **machine-applicable edit patches** AND **relevant callee/type signatures** referenced by the error | Collapses a 3-turn loop (`check` → `read_file` → `edit`) into a 1-turn repair |
| `sirius impact <symbol> [--budget N]` | Callers, trait/interface implementors, affected tests, and file list impacted by a signature change | Directly addresses multi-file refactors |
| `sirius trust [--diff] [--budget N]` | Unified authority & hazard ledger (`unsafe`, `extern`, FFI, `unwrap`/`expect`/`panic`, `std::process`/`net`/`fs` in Rust; `unsafe.Pointer`, `cgo`, `os/exec`, `net`, ignored errors in Go) | Delivers explicit authority and hazard auditing for human PR review. With `--diff`, separates **added-line** findings from **pre-existing baseline** findings [Dev] so legacy code never causes false holds |

### 5.3 Phase 2 commands (gated on Phase 1 eval signal)
- `sirius holes [scope]` — locates typed holes (`todo!()` / `unimplemented!()` in Rust; zero-dependency `panic("todo")` / `panic("todo: <name>")` or `// sirius:hole` placeholders in Go, plus optional user-local `func todo[T any](...) T` for expression-level holes) and reports expected type(s) plus in-scope locals/methods. No Sirius runtime dependency is ever required in user code.
- `sirius test [--affected] [--since <id>]` — runs deterministic tests (scoped to `impact`-derived targets when `--affected` is passed; `-race` enabled by default for Go), returning compact pass/fail counts, failing test names, file/line anchors, bounded failure excerpts, and raw log `artifact_ref`.
- `sirius profile [init|check]` — applies and checks an enforceable **agent-friendly dialect profile**:
  - **Rust:** canonical `rustfmt` + curated `clippy`/`rustc` lints (forbid `unwrap`/`expect` in non-test code, forbid wildcard imports, warn on implicit lossy casts and overly complex lifetime signatures, track `unsafe` explicitly).
  - **Go:** canonical `gofmt` + strict `go vet`/`staticcheck`/`golangci-lint` subset (no ignored errors, no `init()` side effects, explicit `context.Context` propagation, race detector in tests).
- `sirius-mcp` — stdio MCP server exposing the exact `sirius.code.v1` operations.

---

## 6. Architecture and implementation (Rust core + Go helper)

```text
  CLI (sirius)    MCP (sirius-mcp)    Develish plugin
        \                |                 /
         ▼               ▼                ▼
    ┌───────────────────────────────────────────┐
    │       sirius-core (Rust, sirius.code.v1)  │
    │  root discovery · budgets & omissions ·   │
    │  snapshot deltas · artifact store ·       │
    │  diff parser · Develish receipt adapter   │
    └────────────────────┬──────────────────────┘
                         │ LanguageAdapter trait
            ┌────────────┴────────────┐
            ▼                         ▼
  ┌───────────────────┐     ┌─────────────────────────┐
  │   sirius-rust     │     │       sirius-go         │
  │ • cargo JSON API  │     │ • spawns sirius-go-helper│
  │ • syn (AST sigs/  │     │   (small Go binary using │
  │   trust, instant) │     │    go/packages +         │
  │ • rust-analyzer   │     │    go/types + go/ast)   │
  │   (impact/holes)  │     │ • go test -json / vet   │
  │ • clippy/rustfmt  │     │ • gofmt / staticcheck   │
  └───────────────────┘     └─────────────────────────┘
```

### Why Rust core + small Go helper
- **[D] Rust core:** Single fast native binary, strong static typing for the protocol/patch engine, in-process `syn` parsing for zero-warmup Rust `sigs` and `trust`, and direct dogfooding on Sirius itself.
- **[D] Native Go helper (`sirius-go-helper`, ~2k–4k LOC Go):** Rather than scraping `gopls` over LSP for batch queries, Go's own `golang.org/x/tools/go/packages`, `go/types`, and `go/ast` packages provide exact, fast, deterministic `sigs`, `check`, `impact`, `holes`, and `trust` analysis with no daemon lifecycle fragility. It ships as an explicit companion binary built alongside `sirius` for transparency; `sirius-go` communicates with it over line-delimited JSON on stdin/stdout, and `sirius doctor` validates its presence and version digest [Dev].
- **[D] Pragmatic Rust semantic layering:**
  1. `cargo check --message-format=json` is authoritative for diagnostics and machine-applicable fixes (`compiler_verified`).
  2. `syn` provides instant, zero-warmup `sigs` and `trust` scans (`ast_only`, explicitly labeled).
  3. `rust-analyzer` (spawned on-demand in Phase 1 with explicit cold-start timing; a persistent per-workspace daemon is added only if Phase 1 latency measurements demand it) provides type-resolved `impact`, `explain`, and `holes` (`lsp_resolved`), plus signature enrichment for `check` diagnostics.

### Proposed repository layout
```text
sirius/
├── Cargo.toml                 # Rust workspace
├── crates/
│   ├── sirius-core/           # Protocol types, budgets, omissions, snapshots, diff/trust engine, Develish receipts
│   ├── sirius-rust/           # Rust LanguageAdapter (cargo JSON, syn, rust-analyzer, clippy/rustfmt)
│   ├── sirius-go/             # Go LanguageAdapter (bridge to sirius-go-helper + go test -json)
│   ├── sirius-cli/            # `sirius` binary (--json default, --human formatter)
│   ├── sirius-mcp/            # `sirius-mcp` stdio server (Phase 2)
│   └── sirius-eval/           # Head-to-head agent benchmark runner & telemetry
├── go-helper/                 # `sirius-go-helper` Go module (go/packages + go/types + go/ast)
├── eval/                      # Pilot task corpus (Rust + Go tasks, reference tests, baseline results)
└── docs/
    └── design-v0.2.md
```

### Develish integration surface
- Passing `--format develish-tool-result` on `check`, `test`, `trust`, `profile check`, or `review` emits the exact bounded payload accepted by Develish's `develish.work.v2` `record_tool_result` operation:
  - `tool`, `summary`, `outcome` (`pass` / `fail` / `unknown` / `advisory`), `authority` (`external_tool`), `source` (`sirius`), `duration_ms`, `fingerprint`, `affected_paths`, bounded array `diagnostics`, structured `source_anchors` (`{path, span, ...}`), and `artifact_refs`.
- Sirius never writes to `docs/dev_coordination/` directly; Develish remains the sole writer to its ledger.

---

## 7. Risks and mitigations

| Risk | Severity | Mitigation |
|---|---|---|
| **[R] `rust-analyzer` cold-start latency** ruins fast-loop feel on large Rust workspaces | High | Use `syn` + `cargo check` for instant `sigs`/`trust`/`check`; run an optional, idle-timed per-workspace `rust-analyzer` session for `impact`/`holes`; measure latency explicitly in Phase 1 |
| **[R] Generic wrapper trap:** Sirius adds no measurable value over raw `cargo`/`go` | High | Hard Gate 1 on the pilot eval (§8–§9): keep only commands/fields that demonstrably cut tokens-to-green or repair turns; delete dead weight |
| **[R] Diagnostic auto-context bloat:** attaching callee signatures makes `check` responses *larger* than raw errors | Medium | Strict `--budget` cap, deduplicate repeated signatures, attach only signatures referenced by top-ranked root errors, A/B test in Phase 1 |
| **[R] False positives in `trust` and `profile`** on real repos (proc-macros, `build.rs`, `cgo`, generated files) | Medium | `--diff` mode scopes blocking signals to added lines [Dev]; exclude generated/vendor paths explicitly; keep `trust` advisory by default |
| **[R] `sirius-go-helper` packaging & version drift** | Low–Med | Version-check + digest handshake in `sirius doctor` [Dev]; fail closed on version mismatch; install script builds both binaries together |
| **[R] Macro-heavy Rust & build-tag Go edge cases** break `ast_only` scans | Medium | Label provenance (`ast_only` vs `compiler_verified`) on every item; allow `--strict-provenance` when exact resolution is required |

---

## 8. Roadmap, complexity estimates, and gates

### Estimated code length (Rust + Go v1)

| Component | Complexity | Core LOC | Tests / Eval |
|---|---|---:|---:|
| `sirius-core` + `sirius-cli` (protocol, budgets, omissions, snapshots, diff/trust, artifacts) | Low–Med | 4k – 7k | 2k – 4k |
| `sirius-rust` (`cargo` JSON, `syn`, `rust-analyzer` client, `clippy`/`rustfmt`) | Medium | 5k – 9k | 3k – 5k |
| `sirius-go` + `go-helper` (`go/packages`, `go/types`, `go/ast`, `go test -json`) | Low–Med | 3k – 6k | 2k – 4k |
| Dialect profiles (`profile`) + `sirius-mcp` + Develish receipt adapter | Low | 2k – 4k | 1k – 2k |
| `sirius-eval` + pilot task corpus (30–40 Rust & Go tasks) | Low–Med | 3k – 5k | 3k – 5k |
| **Total v1 (Rust + Go + Eval)** | **Medium** | **17k – 31k** | **11k – 20k** |

### Phased schedule and kill gates

| Phase | Duration | Scope | Exit criteria / gate |
|---|---|---|---|
| **Phase 0: Baseline** | 1–2 wks | Scaffold Rust workspace + Go helper stub; build `sirius-eval` with **30–40 realistic Rust + Go tasks**; record raw `cargo`/`go` baselines across ≥2 model families | Baselines published in-repo (pass@1, tokens-to-green, repair turns, wall time) |
| **Phase 1: Rust + Go MVP** | 3–5 wks | `capabilities`, `doctor`, `sigs`, `explain`, `check` (patches + auto-context + `--since`), `impact`, `trust --diff`, Develish receipt output | **Gate 1:** On the pilot corpus, Sirius cuts total tokens-to-green or repair turns by ≥20% with no pass@1 regression on both Rust and Go. Features that don't move the needle are cut or redesigned before Phase 2 |
| **Phase 2: Polish, MCP & Taxonomy** | 3–4 wks | `holes`, `test --affected`, `profile`, `sirius-mcp`, expand eval to ~100 tasks, dogfood on Sirius + 2 external repos | **Gate 2:** Publish residual failure taxonomy showing where agents *still* struggle in Rust/Go despite Sirius (empirical input to whether a future language or strict subset is ever warranted) |
| **Phase 3: Conditional** | TBD | Zig adapter (`sirius-zig`) and/or Mode B cross-language boundary checks | Started only if Phase 2 proves clear demand and `zls` fidelity meets provenance standards |

---

## 9. Agent evaluation protocol

- **Pilot corpus (30–40 tasks, split 50/50 Rust and Go; expanded to ~100 in Phase 2):**
  1. Multi-file feature edits & refactors (including constant-to-config refactoring tasks);
  2. Compiler/type-error and borrow-checker repair loops;
  3. Bug repair from failing unit/concurrency tests (including Go race conditions and Rust `Send`/`Sync` issues);
  4. Safe refactoring under `trust` constraints (zero newly added `unsafe`/`unwrap`/unhandled errors).
- **Arms compared:**
  - **Control:** Agent with standard `cargo` / `go` CLI and normal file/search tools.
  - **Treatment:** Same agent, model, and budget with `sirius` commands available.
- **Metrics:**
  - `pass@1` and `pass@5`;
  - Total tokens (input uncached, input cached, output) to green;
  - Repair iterations (check-edit cycles) and wall-clock time;
  - Human review score (1–5) and audit time on `trust --diff` outputs.
- **Discipline:** Fixed seeds/prompts, ≥2 distinct model families, saved transcripts and tool traces, no task tuning after recording baselines.

---

## 10. Resolved design decisions (v0.2 baseline)

1. **`rust-analyzer` lifecycle [D]:** Spawn on-demand in Phase 1 and record explicit cold-start latency. Introduce a per-workspace idle-timeout daemon only if Phase 1 measurements show on-demand latency hurts agent turn time.
2. **`sirius-go-helper` packaging [D]:** Build and ship as an explicit companion binary alongside `sirius` for transparency (matching Develish's multi-binary layout), verified via version/digest handshake in `sirius doctor`.
3. **MCP timing [D]:** Defer `sirius-mcp` to Phase 2 until CLI workflows pass Gate 1. Keep `sirius-core` transport-neutral from day one so adding MCP requires no core rewrite.
4. **Dogfooding Develish [D]:** Exercise Develish receipt integration (`--format develish-tool-result`) throughout development so Sirius verification output stays compatible with structured work ledgers.
5. **Typed holes in Go [D]:** Zero mandatory Sirius dependency in user Go code. Primary form is standard `panic("todo")` / `panic("todo: <name>")` (or `// sirius:hole` marker), inferring expected return/LHS types via `go/types`; optionally recognize any local/package generic `func todo[T any](...) T` (or `// sirius:hole`-annotated generic helper) for expression-level holes.
