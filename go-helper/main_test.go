package main

import (
	"bytes"
	"encoding/json"
	"go/build"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

func TestHandshake(t *testing.T) {
	in := strings.NewReader(`{"op":"handshake"}` + "\n")
	var out bytes.Buffer
	if err := serveLines(in, &out); err != nil {
		t.Fatalf("serveLines failed: %v", err)
	}

	var resp HandshakeResponse
	if err := json.Unmarshal(out.Bytes(), &resp); err != nil {
		t.Fatalf("unmarshal response failed: %v (raw=%q)", err, out.String())
	}
	if !resp.OK {
		t.Fatalf("expected ok=true, got false")
	}
	if resp.Helper != helperName || resp.Protocol != protocolVersion {
		t.Fatalf("unexpected handshake payload: %+v", resp)
	}
}

func TestUnsupportedOp(t *testing.T) {
	in := strings.NewReader(`{"op":"nonexistent"}` + "\n")
	var out bytes.Buffer
	if err := serveLines(in, &out); err != nil {
		t.Fatalf("serveLines failed: %v", err)
	}

	var resp ErrorResponse
	if err := json.Unmarshal(out.Bytes(), &resp); err != nil {
		t.Fatalf("unmarshal error response failed: %v", err)
	}
	if resp.OK || resp.Code != "unsupported_op" {
		t.Fatalf("unexpected error response: %+v", resp)
	}
}

func TestCollectGoSigs(t *testing.T) {
	resp, err := collectGoSigs(".", "", false)
	if err != nil {
		t.Fatalf("collectGoSigs failed: %v", err)
	}
	if !resp.OK || len(resp.Symbols) == 0 {
		t.Fatalf("expected symbols from go-helper, got %+v", resp)
	}
	foundRequest := false
	for _, s := range resp.Symbols {
		if s.Name == "Request" && s.Kind == "struct" && s.Visibility == "public" {
			foundRequest = true
			if len(s.Members) == 0 {
				t.Fatalf("expected struct members on Request")
			}
		}
	}
	if !foundRequest {
		t.Fatalf("expected to find exported struct Request in symbols: %+v", resp.Symbols)
	}
}

func TestCollectGoTrustAndImpact(t *testing.T) {
	trustResp, err := collectGoTrust(".", "", false)
	if err != nil {
		t.Fatalf("collectGoTrust failed: %v", err)
	}
	if !trustResp.OK || len(trustResp.Findings) == 0 {
		t.Fatalf("expected trust findings in go-helper (e.g. os.ReadFile / discarded _ = enc.Encode), got %+v", trustResp)
	}

	sigsResp, err := collectGoSigs(".", "", false)
	if err != nil {
		t.Fatalf("collectGoSigs failed: %v", err)
	}
	var target SymbolEntry
	for _, s := range sigsResp.Symbols {
		if s.Name == "serveLines" {
			target = s
			break
		}
	}
	if target.Name == "" {
		t.Fatalf("could not find serveLines symbol")
	}

	impactResp, err := collectGoImpact(".", target.File, target.Line, target.Name, true)
	if err != nil {
		t.Fatalf("collectGoImpact failed: %v", err)
	}
	if !impactResp.OK || impactResp.Provenance != "compiler_verified" || len(impactResp.References) == 0 {
		t.Fatalf("expected compiler_verified references for serveLines, got %+v", impactResp)
	}
}

func TestGoImpactUsesCompilerExportsForTestOnlyDependencies(t *testing.T) {
	dir := t.TempDir()
	if err := os.Mkdir(filepath.Join(dir, "web"), 0o755); err != nil {
		t.Fatal(err)
	}
	for name, data := range map[string]string{
		"go.mod": "module example.com/handler\n\ngo 1.22\n",
		"web/web.go": `package web
import "net/http"
func NewHandler() http.Handler { return http.NewServeMux() }
`,
		"web/web_test.go": `package web
import ("net/http/httptest"; "testing")
func TestHandler(t *testing.T) {
	server := httptest.NewServer(NewHandler())
	defer server.Close()
}
`,
	} {
		if err := os.WriteFile(filepath.Join(dir, name), []byte(data), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	result, err := collectGoImpact(dir, "web/web.go", 3, "NewHandler", true)
	if err != nil {
		t.Fatal(err)
	}
	if result.Provenance != "compiler_verified" || len(result.References) != 1 ||
		result.References[0].File != "web/web_test.go" {
		t.Fatalf("expected one compiler-verified test reference, got %+v", result)
	}
}

func TestCrossPackageGoImpactExcludesShadowedLocals(t *testing.T) {
	dir := t.TempDir()
	mustWrite := func(rel, content string) {
		full := filepath.Join(dir, rel)
		if err := os.MkdirAll(filepath.Dir(full), 0o755); err != nil {
			t.Fatalf("mkdir %s: %v", rel, err)
		}
		if err := os.WriteFile(full, []byte(content), 0o644); err != nil {
			t.Fatalf("write %s: %v", rel, err)
		}
	}

	mustWrite("go.mod", "module example.com/shop\n\ngo 1.22\n")
	mustWrite("pkg/tax/tax.go", "package tax\n\nfunc CalculateVAT(amount float64) float64 {\n\treturn amount * 0.20\n}\n")
	mustWrite("pkg/invoice/invoice.go", `package invoice

import "example.com/shop/pkg/tax"

func Total(subtotal float64) float64 {
	return subtotal + tax.CalculateVAT(subtotal)
}

func UnrelatedShadow() int {
	CalculateVAT := 42
	return CalculateVAT
}
`)
	mustWrite("pkg/invoice/invoice_test.go", `package invoice_test

import (
	"testing"

	"example.com/shop/pkg/invoice"
	"example.com/shop/pkg/tax"
)

func TestVAT(t *testing.T) {
	_ = invoice.Total(100)
	if tax.CalculateVAT(100) != 20 {
		t.Fatal("bad vat")
	}
}
`)

	resp, err := collectGoImpact(dir, "pkg/tax/tax.go", 3, "tax.CalculateVAT", true)
	if err != nil {
		t.Fatalf("collectGoImpact error: %v", err)
	}
	if !resp.OK || resp.Provenance != "compiler_verified" {
		t.Fatalf("expected compiler_verified cross-package impact, got %+v", resp)
	}
	if len(resp.References) != 2 {
		t.Fatalf("expected exactly 2 cross-package refs (excluding shadowed local), got %d: %+v", len(resp.References), resp.References)
	}
	if resp.References[0].File != "pkg/invoice/invoice.go" || resp.References[0].EnclosingSymbol != "Total" {
		t.Fatalf("unexpected first ref: %+v", resp.References[0])
	}
	if resp.References[1].File != "pkg/invoice/invoice_test.go" || !resp.References[1].IsTest {
		t.Fatalf("unexpected second ref: %+v", resp.References[1])
	}
}

func TestCollectGoHolesAndProfile(t *testing.T) {
	dir := t.TempDir()
	src := `package demo

func init() {}

func todo[T any](name string) T { var zero T; return zero }

func Compute(a int, b string) (int, error) {
	// sirius:hole validate_inputs
	x := todo[int]("parse")
	_ = x
	panic("todo: finish_compute")
}
`
	if err := os.WriteFile(filepath.Join(dir, "demo.go"), []byte(src), 0o644); err != nil {
		t.Fatal(err)
	}

	holesResp, err := collectGoHoles(dir, "", false)
	if err != nil {
		t.Fatalf("collectGoHoles failed: %v", err)
	}
	if !holesResp.OK || len(holesResp.Holes) != 3 {
		t.Fatalf("expected 3 Go holes (comment, generic, panic), got %+v", holesResp.Holes)
	}
	if holesResp.Holes[1].ExpectedType != "int" || holesResp.Holes[2].ExpectedType != "(int, error)" {
		t.Fatalf("unexpected inferred expected types: %+v", holesResp.Holes)
	}

	profResp, err := collectGoProfile(dir)
	if err != nil {
		t.Fatalf("collectGoProfile failed: %v", err)
	}
	if !profResp.OK || len(profResp.Findings) == 0 || profResp.Findings[0].Rule != "go_no_init_side_effects" {
		t.Fatalf("expected init() profile finding, got %+v", profResp.Findings)
	}
}

func TestGoImpactRespectsBuildTagsAndFailsClosedOnBrokenPackage(t *testing.T) {
	dir := t.TempDir()
	if err := os.WriteFile(filepath.Join(dir, "go.mod"), []byte("module example.com/tagsdemo\n\ngo 1.22\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(filepath.Join(dir, "core"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(filepath.Join(dir, "app"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(dir, "core", "core.go"), []byte("package core\n\nfunc Value() int { return 7 }\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(dir, "app", "active.go"), []byte("package app\n\nimport \"example.com/tagsdemo/core\"\n\nfunc Active() int { return core.Value() }\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	// Build-tagged file excluded by active build configuration must NOT appear in compiler_verified results.
	if err := os.WriteFile(filepath.Join(dir, "app", "optional_excluded.go"), []byte("//go:build never_enabled_sirius_tag\n\npackage app\n\nimport \"example.com/tagsdemo/core\"\n\nfunc Excluded() int { return core.Value() }\n"), 0o644); err != nil {
		t.Fatal(err)
	}

	resp, err := collectGoImpact(dir, "core/core.go", 3, "Value", true)
	if err != nil {
		t.Fatalf("collectGoImpact error: %v", err)
	}
	if !resp.OK || resp.Provenance != "compiler_verified" {
		t.Fatalf("expected compiler_verified impact, got %+v", resp)
	}
	if len(resp.References) != 1 || resp.References[0].File != "app/active.go" {
		t.Fatalf("expected only app/active.go (excluding build-tagged file), got %+v", resp.References)
	}

	// Introduce a type error in an active package: strict provenance must fail closed with warnings!
	if err := os.WriteFile(filepath.Join(dir, "app", "broken.go"), []byte("package app\n\nfunc Broken() int { return \"not_an_int\" }\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	strictResp, err := collectGoImpact(dir, "core/core.go", 3, "Value", true)
	if err != nil {
		t.Fatalf("collectGoImpact strict error: %v", err)
	}
	if strictResp.OK {
		t.Fatalf("expected strict impact to fail closed when package type-checking has errors, got %+v", strictResp)
	}
	if len(strictResp.Warnings) == 0 {
		t.Fatalf("expected diagnostic warnings on failed strict impact")
	}
}

func TestGoTrustDetectsAliasedExecAndIgnoredRunError(t *testing.T) {
	dir := t.TempDir()
	src := `package demo

import (
	"os"
	x "os/exec"
	n "net/http"
)

func AddedHazards() {
	x.Command("rm", "-rf", "/tmp/x").Run()
	os.RemoveAll("/tmp/x")
	_, _ = n.Get("https://example.com")
}
`
	if err := os.WriteFile(filepath.Join(dir, "main.go"), []byte(src), 0o644); err != nil {
		t.Fatal(err)
	}
	resp, err := collectGoTrust(dir, "", false)
	if err != nil {
		t.Fatalf("collectGoTrust error: %v", err)
	}
	hasLineCat := func(line int, cat string) bool {
		for _, f := range resp.Findings {
			if f.Line == line && f.Category == cat {
				return true
			}
		}
		return false
	}
	if !hasLineCat(10, "process_exec") {
		t.Fatalf("expected process_exec on line 10 for aliased x.Command, got %+v", resp.Findings)
	}
	if !hasLineCat(10, "ignored_error") {
		t.Fatalf("expected ignored_error on line 10 for discarded .Run(), got %+v", resp.Findings)
	}
	if !hasLineCat(11, "filesystem") || !hasLineCat(11, "ignored_error") {
		t.Fatalf("expected filesystem + ignored_error on line 11 for os.RemoveAll, got %+v", resp.Findings)
	}
	if !hasLineCat(12, "network") {
		t.Fatalf("expected network on line 12 for aliased n.Get, got %+v", resp.Findings)
	}
}

func TestGoHelperConfinesScopesAndReportsParseOmissions(t *testing.T) {
	dir := t.TempDir()
	outside := t.TempDir()
	outsideFile := filepath.Join(outside, "secret.go")
	if err := os.WriteFile(outsideFile, []byte("package secret\nfunc Secret() {}\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(outsideFile, filepath.Join(dir, "escape.go")); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(dir, "good.go"), []byte("package demo\nfunc Good() {}\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(dir, "broken.go"), []byte("package demo\nfunc Broken( {\n"), 0o644); err != nil {
		t.Fatal(err)
	}

	// Confined scope rejects absolute paths, parent traversal, and symlinks outside root.
	for _, bad := range []string{outsideFile, "../outside", "escape.go"} {
		if _, err := collectGoSigs(dir, bad, false); err == nil {
			t.Fatalf("expected collectGoSigs to reject escaping scope %q", bad)
		}
		if _, err := collectGoTrust(dir, bad, false); err == nil {
			t.Fatalf("expected collectGoTrust to reject escaping scope %q", bad)
		}
		if _, err := collectGoHoles(dir, bad, false); err == nil {
			t.Fatalf("expected collectGoHoles to reject escaping scope %q", bad)
		}
	}

	// Explicit single broken file fails closed.
	if _, err := collectGoSigs(dir, "broken.go", false); err == nil {
		t.Fatalf("expected explicit broken.go sigs to fail closed")
	}
	if _, err := collectGoTrust(dir, "broken.go", false); err == nil {
		t.Fatalf("expected explicit broken.go trust to fail closed")
	}
	if _, err := collectGoHoles(dir, "broken.go", false); err == nil {
		t.Fatalf("expected explicit broken.go holes to fail closed")
	}

	// Directory scan skips broken.go with an explicit warning and still returns good.go symbols.
	resp, err := collectGoSigs(dir, "", false)
	if err != nil {
		t.Fatalf("directory collectGoSigs failed: %v", err)
	}
	if len(resp.Symbols) != 1 || resp.Symbols[0].Name != "Good" {
		t.Fatalf("expected Good symbol from sibling file, got %+v", resp.Symbols)
	}
	if len(resp.Warnings) == 0 {
		t.Fatalf("expected parse omission warning for broken.go, got none")
	}

	// Unreadable 000 subdirectory: direct scope fails closed; parent scan records traversal warning.
	if os.Geteuid() != 0 {
		locked := filepath.Join(dir, "locked")
		if err := os.MkdirAll(locked, 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(filepath.Join(locked, "hidden.go"), []byte("package locked\nfunc Hidden() {}\n"), 0o644); err != nil {
			t.Fatal(err)
		}
		if err := os.Chmod(locked, 0o000); err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { _ = os.Chmod(locked, 0o755) })

		if _, err := collectGoSigs(dir, "locked", false); err == nil {
			t.Fatalf("expected direct unreadable scope 'locked' to fail closed")
		}
		parentResp, err := collectGoSigs(dir, "", false)
		if err != nil {
			t.Fatalf("parent scan failed: %v", err)
		}
		foundLockedWarn := false
		for _, w := range parentResp.Warnings {
			if strings.Contains(w, "locked") && strings.Contains(w, "traversal error") {
				foundLockedWarn = true
				break
			}
		}
		if !foundLockedWarn {
			t.Fatalf("expected traversal warning for unreadable dir 'locked', got %+v", parentResp.Warnings)
		}
	}
}

func TestRelativeDotRootAndImpactSymlinkConfinement(t *testing.T) {
	outside := t.TempDir()
	outsideFile := filepath.Join(outside, "escape.go")
	if err := os.WriteFile(outsideFile, []byte("package outside\nfunc Escape() {}\n"), 0o644); err != nil {
		t.Fatal(err)
	}

	dir := t.TempDir()
	if err := os.WriteFile(filepath.Join(dir, "go.mod"), []byte("module example.com/dot\n\ngo 1.21\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(dir, "ok.go"), []byte("package dot\nfunc Hello() int { return 1 }\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(outsideFile, filepath.Join(dir, "escape.go")); err != nil {
		t.Fatal(err)
	}

	origWd, err := os.Getwd()
	if err != nil {
		t.Fatal(err)
	}
	if err := os.Chdir(dir); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.Chdir(origWd) })

	// handleRequest with Root "." must resolve cleanly against CWD and emit relative paths.
	sigsRaw := handleRequest(Request{Op: "sigs", Root: "."})
	sigsResp, ok := sigsRaw.(SigsResponse)
	if !ok || !sigsResp.OK {
		t.Fatalf("expected SigsResponse OK with Root='.', got %#v", sigsRaw)
	}
	if len(sigsResp.Symbols) != 1 || sigsResp.Symbols[0].File != "ok.go" || sigsResp.Symbols[0].Name != "Hello" {
		t.Fatalf("unexpected sigs with Root='.': %+v", sigsResp.Symbols)
	}

	// Impact must reject a symlinked target_file escaping root.
	impRaw := handleRequest(Request{
		Op:         "impact",
		Root:       ".",
		TargetFile: "escape.go",
		TargetLine: 2,
		TargetName: "Escape",
		Strict:     true,
	})
	impErr, isErr := impRaw.(ErrorResponse)
	if !isErr || impErr.OK {
		t.Fatalf("expected ErrorResponse rejecting symlinked impact target, got %#v", impRaw)
	}
}

func TestGoSigsRejectsPostEnumerationFileToSymlinkSwap(t *testing.T) {
	outside := t.TempDir()
	outsideFile := filepath.Join(outside, "secret.go")
	if err := os.WriteFile(outsideFile, []byte("package outside\nfunc OUTSIDE_SECRET() {}\n"), 0o644); err != nil {
		t.Fatal(err)
	}

	dir := t.TempDir()
	srcDir := filepath.Join(dir, "src")
	if err := os.MkdirAll(srcDir, 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(srcDir, "a_trigger.go"), []byte("package src\nfunc OrigA() {}\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	targetFile := filepath.Join(srcDir, "b_target.go")
	if err := os.WriteFile(targetFile, []byte("package src\nfunc OrigB() {}\n"), 0o644); err != nil {
		t.Fatal(err)
	}

	resp, err := collectGoSigsWithHook(dir, "src", false, func(rel string) {
		if rel == "src/b_target.go" {
			_ = os.Remove(targetFile)
			_ = os.Symlink(outsideFile, targetFile)
		}
	})
	if err != nil {
		t.Fatalf("collectGoSigsWithHook failed: %v", err)
	}
	for _, sym := range resp.Symbols {
		if sym.Name == "OUTSIDE_SECRET" {
			t.Fatalf("post-enumeration symlink target MUST NEVER be read: %+v", resp.Symbols)
		}
	}
	if len(resp.Symbols) != 1 || resp.Symbols[0].Name != "OrigA" {
		t.Fatalf("expected only OrigA, got %+v", resp.Symbols)
	}
	foundWarn := false
	for _, w := range resp.Warnings {
		if strings.Contains(w, "src/b_target.go") && strings.Contains(w, "symlink") {
			foundWarn = true
			break
		}
	}
	if !foundWarn {
		t.Fatalf("expected symlink refusal warning for src/b_target.go, got %+v", resp.Warnings)
	}
}

func TestGoImpactImmuneToABARootSwapInStrictAndFallbackModes(t *testing.T) {
	parent := t.TempDir()
	ws := filepath.Join(parent, "ws")
	moved := filepath.Join(parent, "ws.orig")
	replacement := filepath.Join(parent, "replacement")

	writeMod := func(base, callerName string) {
		mustWrite := func(rel, content string) {
			full := filepath.Join(base, rel)
			if err := os.MkdirAll(filepath.Dir(full), 0o755); err != nil {
				t.Fatalf("mkdir %s: %v", full, err)
			}
			if err := os.WriteFile(full, []byte(content), 0o644); err != nil {
				t.Fatalf("write %s: %v", full, err)
			}
		}
		mustWrite("go.mod", "module example.com/swapmod\n\ngo 1.22\n")
		mustWrite("pkg/core/core.go", "package core\n\nfunc Target() int { return 1 }\n")
		mustWrite("pkg/app/app.go", "package app\n\nimport \"example.com/swapmod/pkg/core\"\n\nfunc "+callerName+"() int { return core.Target() }\n")
	}

	writeMod(ws, "OriginalCaller")
	writeMod(replacement, "REPLACEMENT_ONLY")

	origWd, err := os.Getwd()
	if err != nil {
		t.Fatal(err)
	}
	if err := os.Chdir(ws); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.Chdir(origWd) })

	// 1. Strict compiler_verified mode under transient ABA root swap during package reads.
	swapped := false
	restored := false
	strictResp, err := collectGoImpactWithHooks(".", "pkg/core/core.go", 3, "Target", true, &impactHooks{
		beforeTypeRead: func(rel string) {
			if !swapped {
				swapped = true
				if err := os.Rename(ws, moved); err != nil {
					t.Errorf("swap ws->moved: %v", err)
					return
				}
				if err := os.Rename(replacement, ws); err != nil {
					t.Errorf("swap replacement->ws: %v", err)
				}
			} else if !restored {
				restored = true
				if err := os.Rename(ws, replacement); err != nil {
					t.Errorf("restore ws->replacement: %v", err)
					return
				}
				if err := os.Rename(moved, ws); err != nil {
					t.Errorf("restore moved->ws: %v", err)
				}
			}
		},
	})
	if swapped && !restored {
		_ = os.Rename(ws, replacement)
		_ = os.Rename(moved, ws)
	}
	if err != nil {
		t.Fatalf("strict collectGoImpactWithHooks failed: %v", err)
	}
	if !strictResp.OK || strictResp.Provenance != "compiler_verified" {
		t.Fatalf("expected compiler_verified OK under ABA swap, got %+v", strictResp)
	}
	if len(strictResp.References) != 1 || strictResp.References[0].EnclosingSymbol != "OriginalCaller" {
		t.Fatalf("expected only OriginalCaller in strict mode under ABA swap, got %+v", strictResp.References)
	}

	// 2. Default AST-fallback mode when `go list` swaps ws->replacement and fails, then ws is restored.
	fakeBin := t.TempDir()
	fakeGo := filepath.Join(fakeBin, "go")
	script := "#!/bin/sh\nmv \"" + ws + "\" \"" + moved + "\" && mv \"" + replacement + "\" \"" + ws + "\"\nexit 1\n"
	if err := os.WriteFile(fakeGo, []byte(script), 0o755); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PATH", fakeBin+string(os.PathListSeparator)+os.Getenv("PATH"))

	astRestored := false
	fallbackResp, err := collectGoImpactWithHooks(".", "pkg/core/core.go", 3, "Target", false, &impactHooks{
		beforeAstOpen: func(rel string) {
			if !astRestored {
				astRestored = true
				if err := os.Rename(ws, replacement); err != nil {
					t.Errorf("restore ws->replacement in AST fallback: %v", err)
					return
				}
				if err := os.Rename(moved, ws); err != nil {
					t.Errorf("restore moved->ws in AST fallback: %v", err)
				}
			}
		},
	})
	if !astRestored {
		_ = os.Rename(ws, replacement)
		_ = os.Rename(moved, ws)
	}
	if err != nil {
		t.Fatalf("fallback collectGoImpactWithHooks failed: %v", err)
	}
	if !fallbackResp.OK || fallbackResp.Provenance != "ast_only" {
		t.Fatalf("expected ast_only fallback OK under ABA swap, got %+v", fallbackResp)
	}
	if len(fallbackResp.References) != 1 || fallbackResp.References[0].EnclosingSymbol != "OriginalCaller" {
		t.Fatalf("expected only OriginalCaller in AST fallback under ABA swap (never REPLACEMENT_ONLY), got %+v", fallbackResp.References)
	}
}

func TestFchdirWalkerRejectsLeafAndParentSymlinkSwapsAndRootABASwap(t *testing.T) {
	outside := t.TempDir()
	outsideLeaf := filepath.Join(outside, "secret.go")
	if err := os.WriteFile(outsideLeaf, []byte("package outside\nfunc OUTSIDE_LEAF() {}\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	outsidePkg := filepath.Join(outside, "evilpkg")
	if err := os.MkdirAll(outsidePkg, 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(outsidePkg, "b_target.go"), []byte("package pkg\nfunc OUTSIDE_PARENT_SWAP() {}\n"), 0o644); err != nil {
		t.Fatal(err)
	}

	parent := t.TempDir()
	ws := filepath.Join(parent, "ws")
	moved := filepath.Join(parent, "ws.orig")
	evilRoot := filepath.Join(parent, "evilroot")
	pkgMoved := filepath.Join(parent, "pkg.orig")

	if err := os.MkdirAll(filepath.Join(ws, "pkg"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(filepath.Join(ws, "leaf"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(filepath.Join(evilRoot, "pkg"), 0o755); err != nil {
		t.Fatal(err)
	}

	if err := os.WriteFile(filepath.Join(ws, "pkg", "a_trigger.go"), []byte("package pkg\nfunc OrigPkgA() {}\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(ws, "pkg", "b_target.go"), []byte("package pkg\nfunc OrigPkgB() {}\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(ws, "leaf", "a_ok.go"), []byte("package leaf\nfunc OrigLeafA() {}\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	leafTarget := filepath.Join(ws, "leaf", "b_swapped.go")
	if err := os.WriteFile(leafTarget, []byte("package leaf\nfunc OrigLeafB() {}\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(evilRoot, "pkg", "b_target.go"), []byte("package pkg\nfunc EVIL_ROOT() {}\n"), 0o644); err != nil {
		t.Fatal(err)
	}

	cr, err := openConfinedRoot(ws)
	if err != nil {
		t.Fatalf("openConfinedRoot: %v", err)
	}
	defer cr.Close()

	swappedRoot := false
	collected, err := cr.collectGoFilesWithOps("", false, func(rel string) {
		switch rel {
		case "leaf/b_swapped.go":
			// Post-enumeration leaf file-to-symlink swap.
			_ = os.Remove(leafTarget)
			_ = os.Symlink(outsideLeaf, leafTarget)
		case "pkg/a_trigger.go":
			// Post-enumeration parent directory-to-symlink swap AND workspace root ABA swap.
			_ = os.Rename(filepath.Join(ws, "pkg"), pkgMoved)
			_ = os.Symlink(outsidePkg, filepath.Join(ws, "pkg"))
			_ = os.Rename(ws, moved)
			_ = os.Rename(evilRoot, ws)
			swappedRoot = true
		case "pkg/b_target.go":
			// Restore workspace root (ABA) before scan completes.
			if swappedRoot {
				_ = os.Rename(ws, evilRoot)
				_ = os.Rename(moved, ws)
				swappedRoot = false
			}
		}
	}, fchdirDirAtOps())
	if swappedRoot {
		_ = os.Rename(ws, evilRoot)
		_ = os.Rename(moved, ws)
	}
	if err != nil {
		t.Fatalf("collectGoFilesWithOps(fchdir) failed: %v", err)
	}

	byRel := make(map[string]string, len(collected.Files))
	for _, f := range collected.Files {
		byRel[f.RelPath] = string(f.Content)
		if strings.Contains(string(f.Content), "OUTSIDE_") || strings.Contains(string(f.Content), "EVIL_ROOT") {
			t.Fatalf("fchdir descriptor walker leaked outside/replacement content for %s: %s", f.RelPath, string(f.Content))
		}
	}
	if !strings.Contains(byRel["pkg/b_target.go"], "OrigPkgB") {
		t.Fatalf("expected pinned pkg dirfd to still read OrigPkgB after parent symlink + root ABA swap, got: %q", byRel["pkg/b_target.go"])
	}
	if _, exists := byRel["leaf/b_swapped.go"]; exists {
		t.Fatalf("expected swapped leaf symlink leaf/b_swapped.go to be refused, got: %q", byRel["leaf/b_swapped.go"])
	}
}

func TestValidateActivePackagesAgainstManifestDetectsOmissionsAndSpoofing(t *testing.T) {
	dir := t.TempDir()
	mustWrite := func(rel, content string) {
		full := filepath.Join(dir, rel)
		if err := os.MkdirAll(filepath.Dir(full), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(full, []byte(content), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	mustWrite("go.mod", "module example.com/manifestdemo\n\ngo 1.22\n")
	mustWrite("core/core.go", "package core\n\nfunc Target() int { return 1 }\n")
	mustWrite("app/common.go", "package app\n\nfunc Common() int { return 0 }\n")
	mustWrite("app/original_only.go", "package app\n\nimport \"example.com/manifestdemo/core\"\n\nfunc OriginalCaller() int { return core.Target() }\n")
	mustWrite("app/excluded.go", "//go:build never_enabled_manifest_tag\n\npackage app\n\nfunc Excluded() {}\n")

	cr, err := openConfinedRoot(dir)
	if err != nil {
		t.Fatal(err)
	}
	defer cr.Close()

	tree, err := cr.walkGoModuleTree()
	if err != nil {
		t.Fatalf("walkGoModuleTree: %v", err)
	}
	expected, evalErrs := evaluateConfinedModuleManifest(tree, build.Default)
	if len(evalErrs) != 0 {
		t.Fatalf("unexpected evalErrs: %v", evalErrs)
	}

	complete := map[string]goListPkg{
		"example.com/manifestdemo/core": {
			ImportPath: "example.com/manifestdemo/core",
			Module:     &goListModule{Path: "example.com/manifestdemo", Main: true},
			GoFiles:    []string{"core.go"},
			relDirSegs: []string{"core"},
		},
		"example.com/manifestdemo/app": {
			ImportPath: "example.com/manifestdemo/app",
			Module:     &goListModule{Path: "example.com/manifestdemo", Main: true},
			GoFiles:    []string{"common.go", "original_only.go"},
			relDirSegs: []string{"app"},
		},
	}
	if errs := validateActivePackagesAgainstManifest(complete, expected, "example.com/manifestdemo"); len(errs) != 0 {
		t.Fatalf("expected complete manifest to pass, got: %v", errs)
	}

	// Omitting original_only.go must fail closed even without any ctime signal.
	omittedFile := map[string]goListPkg{
		"example.com/manifestdemo/core": complete["example.com/manifestdemo/core"],
		"example.com/manifestdemo/app": {
			ImportPath: "example.com/manifestdemo/app",
			Module:     &goListModule{Path: "example.com/manifestdemo", Main: true},
			GoFiles:    []string{"common.go"},
			relDirSegs: []string{"app"},
		},
	}
	if errs := validateActivePackagesAgainstManifest(omittedFile, expected, "example.com/manifestdemo"); len(errs) == 0 {
		t.Fatalf("expected omitted active file original_only.go to fail manifest validation")
	}

	// Omitting an entire package directory must fail closed.
	omittedPkg := map[string]goListPkg{
		"example.com/manifestdemo/core": complete["example.com/manifestdemo/core"],
	}
	if errs := validateActivePackagesAgainstManifest(omittedPkg, expected, "example.com/manifestdemo"); len(errs) == 0 {
		t.Fatalf("expected omitted package directory 'app' to fail manifest validation")
	}

	// Spoofing an import path must fail closed.
	spoofed := map[string]goListPkg{
		"example.com/manifestdemo/core": complete["example.com/manifestdemo/core"],
		"example.com/evil/app": {
			ImportPath: "example.com/evil/app",
			Module:     &goListModule{Path: "example.com/manifestdemo", Main: true},
			GoFiles:    []string{"common.go", "original_only.go"},
			relDirSegs: []string{"app"},
		},
	}
	if errs := validateActivePackagesAgainstManifest(spoofed, expected, "example.com/manifestdemo"); len(errs) == 0 {
		t.Fatalf("expected spoofed import path to fail manifest validation")
	}
}

func TestGoImpactWithRealGoDetectsGoListManifestOmissionUnderABASwap(t *testing.T) {
	realGo, err := exec.LookPath("go")
	if err != nil {
		t.Fatalf("locate real go binary: %v", err)
	}

	parent := t.TempDir()
	ws := filepath.Join(parent, "ws")
	moved := filepath.Join(parent, "ws.orig")
	replacement := filepath.Join(parent, "replacement")

	mustWrite := func(base, rel, content string) {
		full := filepath.Join(base, rel)
		if err := os.MkdirAll(filepath.Dir(full), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(full, []byte(content), 0o644); err != nil {
			t.Fatal(err)
		}
	}

	// Original module has Target + app/common.go + app/original_only.go::OriginalCaller.
	mustWrite(ws, "go.mod", "module example.com/realgoswap\n\ngo 1.22\n")
	mustWrite(ws, "core/core.go", "package core\n\nfunc Target() int { return 1 }\n")
	mustWrite(ws, "app/common.go", "package app\n\nfunc Common() int { return 0 }\n")
	mustWrite(ws, "app/original_only.go", "package app\n\nimport \"example.com/realgoswap/core\"\n\nfunc OriginalCaller() int { return core.Target() }\n")

	// Replacement module has identical Target and app/common.go, but omits app/original_only.go.
	mustWrite(replacement, "go.mod", "module example.com/realgoswap\n\ngo 1.22\n")
	mustWrite(replacement, "core/core.go", "package core\n\nfunc Target() int { return 1 }\n")
	mustWrite(replacement, "app/common.go", "package app\n\nfunc Common() int { return 0 }\n")

	// Wrap the REAL go binary: on `go list`, swap ws->replacement, execute the real `go list`
	// against the replacement tree (producing exit-0 valid JSON omitting original_only.go),
	// and restore original ws before exiting.
	wrapperDir := t.TempDir()
	wrapperGo := filepath.Join(wrapperDir, "go")
	script := "#!/bin/sh\n" +
		"if [ \"$1\" = \"list\" ]; then\n" +
		"  mv \"" + ws + "\" \"" + moved + "\" && mv \"" + replacement + "\" \"" + ws + "\"\n" +
		"  (cd \"" + ws + "\" && \"" + realGo + "\" \"$@\")\n" +
		"  rc=$?\n" +
		"  mv \"" + ws + "\" \"" + replacement + "\" && mv \"" + moved + "\" \"" + ws + "\"\n" +
		"  exit $rc\n" +
		"fi\n" +
		"exec \"" + realGo + "\" \"$@\"\n"
	if err := os.WriteFile(wrapperGo, []byte(script), 0o755); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PATH", wrapperDir+string(os.PathListSeparator)+os.Getenv("PATH"))

	origWd, err := os.Getwd()
	if err != nil {
		t.Fatal(err)
	}
	if err := os.Chdir(ws); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.Chdir(origWd) })

	// 1. Strict mode MUST fail closed rather than returning ok:true compiler_verified with 0 refs.
	strictResp, err := collectGoImpact(".", "core/core.go", 3, "Target", true)
	if err != nil {
		t.Fatalf("collectGoImpact strict returned unexpected hard error: %v", err)
	}
	if strictResp.OK {
		t.Fatalf("strict mode MUST NOT accept omitted-caller manifest from swapped go list: %+v", strictResp)
	}
	if len(strictResp.Warnings) == 0 {
		t.Fatalf("expected manifest/swap diagnostic warnings in strict mode, got none")
	}

	// 2. Default mode MUST fall back to descriptor-pinned AST scan and report OriginalCaller.
	defaultResp, err := collectGoImpact(".", "core/core.go", 3, "Target", false)
	if err != nil {
		t.Fatalf("collectGoImpact default returned error: %v", err)
	}
	if !defaultResp.OK || defaultResp.Provenance != "ast_only" {
		t.Fatalf("expected ast_only fallback after manifest mismatch, got %+v", defaultResp)
	}
	if len(defaultResp.References) != 1 || defaultResp.References[0].EnclosingSymbol != "OriginalCaller" {
		t.Fatalf("expected descriptor-pinned OriginalCaller in default fallback, got %+v", defaultResp.References)
	}
}

func TestGoImpactFailsClosedAndFallsBackHonestlyOnActiveCgoFiles(t *testing.T) {
	t.Setenv("CGO_ENABLED", "1")

	dir := t.TempDir()
	mustWrite := func(rel, content string) {
		full := filepath.Join(dir, rel)
		if err := os.MkdirAll(filepath.Dir(full), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(full, []byte(content), 0o644); err != nil {
			t.Fatal(err)
		}
	}

	mustWrite("go.mod", "module example.com/cgodemo\n\ngo 1.22\n")
	// 1. Ordinary target called from an active cgo file + internal & external tests.
	mustWrite("core/core.go", "package core\n\nfunc Target() int { return 7 }\n")
	mustWrite("app/cgo_caller.go", "package app\n\nimport \"C\"\nimport \"example.com/cgodemo/core\"\n\nfunc CgoCaller() int {\n\tvar _ C.int = 1\n\treturn core.Target()\n}\n")
	mustWrite("app/cgo_internal_test.go", "package app\n\nimport (\n\t\"testing\"\n\t\"example.com/cgodemo/core\"\n)\n\nfunc TestInternalCgoCaller(t *testing.T) {\n\t_ = CgoCaller()\n\t_ = core.Target()\n}\n")
	mustWrite("app/cgo_external_test.go", "package app_test\n\nimport (\n\t\"testing\"\n\t\"example.com/cgodemo/app\"\n\t\"example.com/cgodemo/core\"\n)\n\nfunc TestExternalCgoCaller(t *testing.T) {\n\t_ = app.CgoCaller()\n\t_ = core.Target()\n}\n")

	// 2. Target defined inside an active cgo file called from an ordinary file and test.
	mustWrite("cgoapi/api.go", "package cgoapi\n\nimport \"C\"\n\nfunc CgoTarget() int {\n\tvar _ C.int = 2\n\treturn 42\n}\n")
	mustWrite("consumer/use.go", "package consumer\n\nimport \"example.com/cgodemo/cgoapi\"\n\nfunc CallCgoTarget() int { return cgoapi.CgoTarget() }\n")
	mustWrite("consumer/use_test.go", "package consumer_test\n\nimport (\n\t\"testing\"\n\t\"example.com/cgodemo/cgoapi\"\n)\n\nfunc TestCallCgoTarget(t *testing.T) {\n\t_ = cgoapi.CgoTarget()\n}\n")

	// Case A: ordinary target called from active cgo file + internal/external tests.
	strictTarget, err := collectGoImpact(dir, "core/core.go", 3, "Target", true)
	if err != nil {
		t.Fatalf("strict Target error: %v", err)
	}
	if strictTarget.OK {
		t.Fatalf("strict mode MUST NOT return ok=true compiler_verified when active cgo files exist: %+v", strictTarget)
	}
	hasCgoWarn := false
	for _, w := range strictTarget.Warnings {
		if strings.Contains(strings.ToLower(w), "cgo") {
			hasCgoWarn = true
			break
		}
	}
	if !hasCgoWarn {
		t.Fatalf("expected cgo diagnostic warning in strict Target failure, got: %+v", strictTarget.Warnings)
	}

	defaultTarget, err := collectGoImpact(dir, "core/core.go", 3, "Target", false)
	if err != nil {
		t.Fatalf("default Target error: %v", err)
	}
	if !defaultTarget.OK || defaultTarget.Provenance != "ast_only" {
		t.Fatalf("expected honest ast_only fallback for Target in cgo module, got: %+v", defaultTarget)
	}
	foundByFile := map[string]ImpactRef{}
	for _, ref := range defaultTarget.References {
		foundByFile[ref.File] = ref
	}
	if ref, ok := foundByFile["app/cgo_caller.go"]; !ok || ref.EnclosingSymbol != "CgoCaller" || ref.IsTest {
		t.Fatalf("expected CgoCaller ref in app/cgo_caller.go, got: %+v", defaultTarget.References)
	}
	if ref, ok := foundByFile["app/cgo_internal_test.go"]; !ok || ref.EnclosingSymbol != "TestInternalCgoCaller" || !ref.IsTest {
		t.Fatalf("expected TestInternalCgoCaller ref in app/cgo_internal_test.go, got: %+v", defaultTarget.References)
	}
	if ref, ok := foundByFile["app/cgo_external_test.go"]; !ok || ref.EnclosingSymbol != "TestExternalCgoCaller" || !ref.IsTest {
		t.Fatalf("expected TestExternalCgoCaller ref in app/cgo_external_test.go, got: %+v", defaultTarget.References)
	}

	// Case B: target defined in an active cgo file called from ordinary code and external test.
	strictCgoDef, err := collectGoImpact(dir, "cgoapi/api.go", 5, "CgoTarget", true)
	if err != nil {
		t.Fatalf("strict CgoTarget error: %v", err)
	}
	if strictCgoDef.OK {
		t.Fatalf("strict mode MUST NOT return ok=true compiler_verified for cgo-defined target: %+v", strictCgoDef)
	}

	defaultCgoDef, err := collectGoImpact(dir, "cgoapi/api.go", 5, "CgoTarget", false)
	if err != nil {
		t.Fatalf("default CgoTarget error: %v", err)
	}
	if !defaultCgoDef.OK || defaultCgoDef.Provenance != "ast_only" {
		t.Fatalf("expected honest ast_only fallback for CgoTarget, got: %+v", defaultCgoDef)
	}
	foundCgoTarget := map[string]ImpactRef{}
	for _, ref := range defaultCgoDef.References {
		foundCgoTarget[ref.File] = ref
	}
	if ref, ok := foundCgoTarget["consumer/use.go"]; !ok || ref.EnclosingSymbol != "CallCgoTarget" || ref.IsTest {
		t.Fatalf("expected CallCgoTarget ref in consumer/use.go, got: %+v", defaultCgoDef.References)
	}
	if ref, ok := foundCgoTarget["consumer/use_test.go"]; !ok || ref.EnclosingSymbol != "TestCallCgoTarget" || !ref.IsTest {
		t.Fatalf("expected TestCallCgoTarget ref in consumer/use_test.go, got: %+v", defaultCgoDef.References)
	}
}

func TestGoTrustReportsSkippedSymlinksExcludedDirsAndScansExtraFiles(t *testing.T) {
	dir := t.TempDir()
	mustWrite := func(rel, content string) {
		full := filepath.Join(dir, rel)
		if err := os.MkdirAll(filepath.Dir(full), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(full, []byte(content), 0o644); err != nil {
			t.Fatal(err)
		}
	}

	mustWrite("go.mod", "module example.com/trustcov\n\ngo 1.22\n")
	mustWrite("main.go", "package main\n\nfunc main() {}\n")
	mustWrite(".gen/hidden.go", "package gen\n\nimport \"os/exec\"\n\nfunc Run() { _ = exec.Command(\"sh\").Run() }\n")
	mustWrite("vendor/dep/dep.go", "package dep\n\nimport \"os/exec\"\n\nfunc F() { _ = exec.Command(\"sh\").Run() }\n")
	if err := os.Symlink("../.gen/hidden.go", filepath.Join(dir, "link.go")); err != nil {
		t.Fatal(err)
	}

	resp, err := collectGoTrustWithExtra(dir, "", false, []string{".gen/hidden.go", "vendor/dep/dep.go", "link.go"})
	if err != nil {
		t.Fatalf("collectGoTrustWithExtra failed: %v", err)
	}
	if resp.SkippedSymlinks < 1 {
		t.Fatalf("expected SkippedSymlinks >= 1, got %+v", resp)
	}
	if resp.ExcludedDirsWithSources < 2 {
		t.Fatalf("expected ExcludedDirsWithSources >= 2 (.gen and vendor), got %+v", resp)
	}
	if len(resp.ChangedUnscannedFiles) != 1 || resp.ChangedUnscannedFiles[0] != "vendor/dep/dep.go" {
		t.Fatalf("expected ChangedUnscannedFiles=[vendor/dep/dep.go], got %+v", resp.ChangedUnscannedFiles)
	}
	hasUnscannedSym := false
	hasHiddenExec := false
	for _, f := range resp.Findings {
		if f.File == "link.go" && f.Category == "unscanned_source" {
			hasUnscannedSym = true
		}
		if f.File == ".gen/hidden.go" && f.Category == "process_exec" {
			hasHiddenExec = true
		}
	}
	if !hasUnscannedSym {
		t.Fatalf("expected unscanned_source finding for symlinked link.go, got %+v", resp.Findings)
	}
	if !hasHiddenExec {
		t.Fatalf("expected process_exec finding from diff-changed .gen/hidden.go, got %+v", resp.Findings)
	}

	// With scanVendor=true, vendor/dep/dep.go is scanned and its exec hazard is reported.
	vendorResp, err := collectGoTrustWithOptions(dir, "", false, []string{"vendor/dep/dep.go"}, true)
	if err != nil {
		t.Fatalf("collectGoTrustWithOptions(scanVendor=true) failed: %v", err)
	}
	if len(vendorResp.ChangedUnscannedFiles) != 0 {
		t.Fatalf("expected no ChangedUnscannedFiles with scanVendor=true, got %+v", vendorResp.ChangedUnscannedFiles)
	}
	hasVendorExec := false
	for _, f := range vendorResp.Findings {
		if f.File == "vendor/dep/dep.go" && f.Category == "process_exec" {
			hasVendorExec = true
		}
	}
	if !hasVendorExec {
		t.Fatalf("expected process_exec finding from vendor/dep/dep.go with scanVendor=true, got %+v", vendorResp.Findings)
	}
}

func TestCollectGoImpactStrictBrokenTreeReturnsWorkspaceUnresolvedPrefix(t *testing.T) {
	dir := t.TempDir()
	mustWrite := func(rel, content string) {
		t.Helper()
		full := filepath.Join(dir, rel)
		if err := os.MkdirAll(filepath.Dir(full), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(full, []byte(content), 0o644); err != nil {
			t.Fatal(err)
		}
	}

	mustWrite("go.mod", "module example.com/brokentree\n\ngo 1.22\n")
	mustWrite("good.go", "package brokentree\n\nfunc Target() int { return 1 }\n")
	mustWrite("broken.go", "package brokentree\n\nfunc Broken() int { return undefinedIdent }\n")

	resp, err := collectGoImpact(dir, "good.go", 3, "Target", true)
	if err != nil {
		t.Fatalf("collectGoImpact unexpected error: %v", err)
	}
	if resp.OK {
		t.Fatalf("expected strict impact to fail closed on broken Go tree, got %+v", resp)
	}
	if !strings.HasPrefix(resp.Message, "workspace_unresolved: ") {
		t.Fatalf("expected workspace_unresolved prefix in Message, got %q (warnings=%v)", resp.Message, resp.Warnings)
	}
}

func TestGoWorkMultiModuleImpactAndSiblingDisclosure(t *testing.T) {
	dir := t.TempDir()
	mustWrite := func(rel, content string) {
		t.Helper()
		full := filepath.Join(dir, rel)
		if err := os.MkdirAll(filepath.Dir(full), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(full, []byte(content), 0o644); err != nil {
			t.Fatal(err)
		}
	}

	mustWrite("go.work", "go 1.22\n\nuse (\n\t./mods/lib\n\t./mods/app\n)\n")
	mustWrite("mods/lib/go.mod", "module example.com/worklib\n\ngo 1.22\n")
	mustWrite("mods/lib/lib.go", "package worklib\n\nfunc SharedOp(x int) int { return x + 1 }\n")
	mustWrite("mods/app/go.mod", "module example.com/workapp\n\ngo 1.22\n\nrequire example.com/worklib v0.0.0\n")
	mustWrite("mods/app/main.go", "package main\n\nimport \"example.com/worklib\"\n\nfunc run() int { return worklib.SharedOp(4) }\n")
	mustWrite("extra/go.mod", "module example.com/unlisted\n\ngo 1.22\n")
	mustWrite("extra/extra.go", "package extra\n\nfunc Other() int { return SharedOp(1) }\n")

	resp, err := collectGoImpact(dir, "mods/lib/lib.go", 3, "SharedOp", true)
	if err != nil {
		t.Fatalf("collectGoImpact error: %v", err)
	}
	if !resp.OK || resp.Provenance != "compiler_verified" {
		t.Fatalf("expected compiler_verified go.work impact, got %+v", resp)
	}
	foundApp := false
	for _, r := range resp.References {
		if r.File == "mods/app/main.go" && r.EnclosingSymbol == "run" {
			foundApp = true
		}
	}
	if !foundApp {
		t.Fatalf("expected cross-module caller in mods/app/main.go, got %+v", resp.References)
	}
	foundSiblingWarn := false
	for _, w := range resp.Warnings {
		if strings.Contains(w, "extra/extra.go") {
			foundSiblingWarn = true
		}
	}
	if !foundSiblingWarn {
		t.Fatalf("expected warning disclosing unlisted sibling module extra/extra.go, got warnings=%v", resp.Warnings)
	}
}

func TestGoBuildTagExclusionDisclosureAndGoFlags(t *testing.T) {
	dir := t.TempDir()
	mustWrite := func(rel, content string) {
		t.Helper()
		full := filepath.Join(dir, rel)
		if err := os.MkdirAll(filepath.Dir(full), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(full, []byte(content), 0o644); err != nil {
			t.Fatal(err)
		}
	}

	mustWrite("go.mod", "module example.com/tagdemo\n\ngo 1.22\n")
	mustWrite("core.go", "package tagdemo\n\nfunc TaggedTarget() int { return 1 }\n")
	mustWrite("active.go", "package tagdemo\n\nfunc ActiveCall() int { return TaggedTarget() }\n")
	mustWrite("guarded.go", "//go:build customtag\n\npackage tagdemo\n\nfunc GuardedCall() int { return TaggedTarget() }\n")

	// Default build context excludes guarded.go and MUST disclose it in warnings.
	resp, err := collectGoImpact(dir, "core.go", 3, "TaggedTarget", true)
	if err != nil {
		t.Fatalf("collectGoImpact error: %v", err)
	}
	if !resp.OK || resp.Provenance != "compiler_verified" {
		t.Fatalf("expected compiler_verified impact, got %+v", resp)
	}
	if len(resp.References) != 1 || resp.References[0].File != "active.go" {
		t.Fatalf("expected only active.go ref under default build tags, got %+v", resp.References)
	}
	disclosed := false
	for _, w := range resp.Warnings {
		if strings.Contains(w, "guarded.go") && strings.Contains(w, "excluded") {
			disclosed = true
		}
	}
	if !disclosed {
		t.Fatalf("expected warning disclosing build-excluded guarded.go mentioning target, got warnings=%v", resp.Warnings)
	}

	// Enabling -tags=customtag via GOFLAGS activates guarded.go and finds both callers.
	t.Setenv("GOFLAGS", "-tags=customtag")
	tagged, err := collectGoImpact(dir, "core.go", 3, "TaggedTarget", true)
	if err != nil {
		t.Fatalf("collectGoImpact with GOFLAGS error: %v", err)
	}
	if !tagged.OK || len(tagged.References) != 2 {
		t.Fatalf("expected 2 refs with -tags=customtag, got %+v", tagged)
	}
}

func TestGoInterfaceMethodImpactAndConcreteDispatchDisclosure(t *testing.T) {
	dir := t.TempDir()
	mustWrite := func(rel, content string) {
		t.Helper()
		full := filepath.Join(dir, rel)
		if err := os.MkdirAll(filepath.Dir(full), 0o755); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(full, []byte(content), 0o644); err != nil {
			t.Fatal(err)
		}
	}

	mustWrite("go.mod", "module example.com/ifacedemo\n\ngo 1.22\n")
	mustWrite("iface.go", `package ifacedemo

type Runner interface {
	DoWork(x int) int
}

type Impl struct{}

func (Impl) DoWork(x int) int { return x * 2 }

func Dispatch(r Runner) int { return r.DoWork(3) }

func Direct(i Impl) int { return i.DoWork(4) }
`)

	sigs, err := collectGoSigs(dir, "", false)
	if err != nil {
		t.Fatalf("collectGoSigs error: %v", err)
	}
	foundIfaceMethod := false
	for _, s := range sigs.Symbols {
		if s.Name == "Runner.DoWork" && s.Kind == "method" && s.Line == 4 {
			foundIfaceMethod = true
		}
	}
	if !foundIfaceMethod {
		t.Fatalf("expected interface method Runner.DoWork in sigs, got %+v", sigs.Symbols)
	}

	ifaceResp, err := collectGoImpact(dir, "iface.go", 4, "Runner.DoWork", true)
	if err != nil {
		t.Fatalf("collectGoImpact Runner.DoWork error: %v", err)
	}
	if !ifaceResp.OK || len(ifaceResp.References) != 1 || ifaceResp.References[0].EnclosingSymbol != "Dispatch" {
		t.Fatalf("expected Dispatch ref on Runner.DoWork, got %+v", ifaceResp)
	}

	concreteResp, err := collectGoImpact(dir, "iface.go", 9, "Impl.DoWork", true)
	if err != nil {
		t.Fatalf("collectGoImpact Impl.DoWork error: %v", err)
	}
	if !concreteResp.OK || len(concreteResp.References) != 1 || concreteResp.References[0].EnclosingSymbol != "Direct" {
		t.Fatalf("expected Direct ref on Impl.DoWork, got %+v", concreteResp)
	}
	hasDispatchWarn := false
	for _, w := range concreteResp.Warnings {
		if strings.Contains(w, "Runner.DoWork") && strings.Contains(w, "dynamic-dispatch") {
			hasDispatchWarn = true
		}
	}
	if !hasDispatchWarn {
		t.Fatalf("expected dynamic-dispatch warning referencing Runner.DoWork, got warnings=%v", concreteResp.Warnings)
	}
}
