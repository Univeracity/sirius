package main

import (
	"fmt"
	"go/ast"
	"go/parser"
	"go/token"
	"path/filepath"
	"sort"
	"strings"
)

type TrustFinding struct {
	Language   string `json:"language"`
	Category   string `json:"category"`
	File       string `json:"file"`
	Line       int    `json:"line"`
	Snippet    string `json:"snippet"`
	Reason     string `json:"reason"`
	DiffScope  string `json:"diff_scope"`
	Provenance string `json:"provenance"`
}

type TrustResponse struct {
	OK                      bool           `json:"ok"`
	Findings                []TrustFinding `json:"findings"`
	Warnings                []string       `json:"warnings,omitempty"`
	SkippedSymlinks         int            `json:"skipped_symlinks,omitempty"`
	ExcludedDirsWithSources int            `json:"excluded_dirs_with_sources,omitempty"`
	ChangedUnscannedFiles   []string       `json:"changed_unscanned_files,omitempty"`
}

var goFsFuncs = map[string]bool{
	"Open":       true,
	"OpenFile":   true,
	"Create":     true,
	"ReadFile":   true,
	"WriteFile":  true,
	"Remove":     true,
	"RemoveAll":  true,
	"Mkdir":      true,
	"MkdirAll":   true,
	"Rename":     true,
	"Chmod":      true,
	"Chown":      true,
	"Symlink":    true,
	"Link":       true,
	"CreateTemp": true,
}

var goExecFuncs = map[string]bool{
	"Command":        true,
	"CommandContext": true,
	"LookPath":       true,
}

var goNetFuncs = map[string]bool{
	"Dial":         true,
	"DialTimeout":  true,
	"Listen":       true,
	"ListenPacket": true,
	"ListenTCP":    true,
	"ListenUDP":    true,
	"ListenUnix":   true,
}

var goHttpFuncs = map[string]bool{
	"Get":                   true,
	"Post":                  true,
	"PostForm":              true,
	"Head":                  true,
	"ListenAndServe":        true,
	"ListenAndServeTLS":     true,
	"NewRequest":            true,
	"NewRequestWithContext": true,
}

var goSyscallExecFuncs = map[string]bool{
	"Exec":         true,
	"ForkExec":     true,
	"StartProcess": true,
}

var goSyscallFfiFuncs = map[string]bool{
	"Syscall":     true,
	"Syscall6":    true,
	"RawSyscall":  true,
	"RawSyscall6": true,
}

var goErrorMethods = map[string]bool{
	"Run":              true,
	"Start":            true,
	"Wait":             true,
	"Close":            true,
	"Write":            true,
	"Flush":            true,
	"Sync":             true,
	"SetDeadline":      true,
	"SetReadDeadline":  true,
	"SetWriteDeadline": true,
}

var goErrorOsFuncs = map[string]bool{
	"Remove":    true,
	"RemoveAll": true,
	"WriteFile": true,
	"Rename":    true,
	"Mkdir":     true,
	"MkdirAll":  true,
	"Chmod":     true,
	"Chown":     true,
	"Setenv":    true,
	"Unsetenv":  true,
}

func classifyGoPackageCall(pkgPath, funcName string) (string, string, bool) {
	switch pkgPath {
	case "os/exec":
		if goExecFuncs[funcName] {
			return "process_exec", "subprocess call os/exec." + funcName, true
		}
	case "os":
		if funcName == "StartProcess" {
			return "process_exec", "subprocess call os.StartProcess", true
		}
		if goFsFuncs[funcName] {
			return "filesystem", "filesystem call os." + funcName, true
		}
	case "io/ioutil":
		if funcName == "WriteFile" || funcName == "ReadFile" || funcName == "TempFile" || funcName == "TempDir" {
			return "filesystem", "filesystem call io/ioutil." + funcName, true
		}
	case "net":
		if goNetFuncs[funcName] {
			return "network", "network call net." + funcName, true
		}
	case "net/http":
		if goHttpFuncs[funcName] {
			return "network", "network call net/http." + funcName, true
		}
	case "syscall":
		if goSyscallExecFuncs[funcName] {
			return "process_exec", "subprocess call syscall." + funcName, true
		}
		if goSyscallFfiFuncs[funcName] {
			return "ffi", "low-level syscall." + funcName + " call", true
		}
	case "unsafe":
		return "unsafe", "unsafe." + funcName + " call", true
	case "C":
		return "ffi", "cgo call C." + funcName, true
	}
	return "", "", false
}

func collectGoTrust(root, scope string, includeTests bool) (TrustResponse, error) {
	return collectGoTrustWithOptions(root, scope, includeTests, nil, false)
}

func collectGoTrustWithExtra(root, scope string, includeTests bool, extraFiles []string) (TrustResponse, error) {
	return collectGoTrustWithOptions(root, scope, includeTests, extraFiles, false)
}

func collectGoTrustWithOptions(root, scope string, includeTests bool, extraFiles []string, scanVendor bool) (TrustResponse, error) {
	collected, err := collectConfinedGoFiles(root, scope, includeTests, nil)
	if err != nil {
		return TrustResponse{}, err
	}
	explicitFile := collected.ExplicitFile
	warnings := collected.Warnings
	suppressedWarnings := collected.SuppressedWarnings
	skippedSymlinks := len(collected.SkippedSymlinks)
	excludedDirsWithSources := len(collected.ExcludedDirsWithSources)
	var changedUnscannedFiles []string

	fset := token.NewFileSet()
	findings := []TrustFinding{}
	scannedFiles := map[string]bool{}
	flaggedUnscanned := map[string]bool{}

	for _, sym := range collected.SkippedSymlinks {
		if strings.HasSuffix(sym, ".go") && !flaggedUnscanned[sym] {
			flaggedUnscanned[sym] = true
			findings = append(findings, TrustFinding{
				Language:   "go",
				Category:   "unscanned_source",
				File:       sym,
				Line:       1,
				Snippet:    "(symlink)",
				Reason:     "symlinked Go source file was not followed or scanned",
				DiffScope:  "all",
				Provenance: "ast_only",
			})
		}
	}

	filesToScan := make([]ConfinedGoFile, 0, len(collected.Files))
	for _, gf := range collected.Files {
		scannedFiles[gf.RelPath] = true
		filesToScan = append(filesToScan, gf)
	}

	// Scan diff-changed `.go` files that live outside normal walk exclusions (e.g. `.gen/`),
	// reading confined through the pinned workspace root descriptor without following symlinks.
	// Changed Go files under `vendor/` are reported in `changed_unscanned_files` unless
	// `scanVendor` is enabled.
	if len(extraFiles) > 0 {
		pinned, openErr := openConfinedRoot(root)
		if openErr == nil {
			defer pinned.Close()
			vendorUnscanned := 0
			for _, rawRel := range extraFiles {
				if !strings.HasSuffix(rawRel, ".go") || scannedFiles[rawRel] {
					continue
				}
				if !includeTests && strings.HasSuffix(rawRel, "_test.go") {
					continue
				}
				if pathHasVendorSegment(rawRel) && !scanVendor {
					vendorUnscanned++
					changedUnscannedFiles = append(changedUnscannedFiles, rawRel)
					continue
				}
				segs, segErr := parseRelScopeSegments(rawRel)
				if segErr != nil || len(segs) == 0 {
					continue
				}
				normRel := strings.Join(segs, "/")
				if scannedFiles[normRel] {
					continue
				}
				scannedFiles[normRel] = true
				data, readErr := pinned.readRegularFile(segs)
				if readErr != nil {
					if strings.Contains(readErr.Error(), "no such file or directory") {
						continue
					}
					if !flaggedUnscanned[normRel] {
						flaggedUnscanned[normRel] = true
						isSym := strings.Contains(readErr.Error(), "symlink") || strings.Contains(readErr.Error(), "too many levels of symbolic links")
						snippet := "(unreadable)"
						reason := fmt.Sprintf("changed Go source file could not be read: %v", readErr)
						if isSym {
							snippet = "(symlink)"
							reason = "symlinked Go source file was not followed or scanned"
						}
						findings = append(findings, TrustFinding{
							Language:   "go",
							Category:   "unscanned_source",
							File:       normRel,
							Line:       1,
							Snippet:    snippet,
							Reason:     reason,
							DiffScope:  "all",
							Provenance: "ast_only",
						})
					}
					appendBoundedWarning(&warnings, &suppressedWarnings, fmt.Sprintf("skipped changed %s: %v", normRel, readErr))
					continue
				}
				filesToScan = append(filesToScan, ConfinedGoFile{RelPath: normRel, Content: data})
			}
			if vendorUnscanned > 0 && excludedDirsWithSources == 0 {
				excludedDirsWithSources = 1
			}
		}
	}
	sort.Strings(changedUnscannedFiles)

	for _, gf := range filesToScan {
		rel := gf.RelPath
		srcBytes := gf.Content
		lines := strings.Split(string(srcBytes), "\n")
		file, parseErr := parser.ParseFile(fset, rel, srcBytes, 0)
		if parseErr != nil {
			if explicitFile {
				return TrustResponse{}, fmt.Errorf("failed to parse Go AST in %s: %w", rel, parseErr)
			}
			appendBoundedWarning(&warnings, &suppressedWarnings, fmt.Sprintf("skipped %s: parse error: %v", rel, parseErr))
			continue
		}

		snippetAt := func(line int) string {
			if line >= 1 && line <= len(lines) {
				return strings.TrimSpace(lines[line-1])
			}
			return ""
		}

		// Track imported packages and aliases (including dot imports) for accurate call-site matching.
		importedAliases := map[string]string{}
		dotImports := map[string]bool{}
		for _, imp := range file.Imports {
			pkgPath := strings.Trim(imp.Path.Value, `"`)
			alias := filepath.Base(pkgPath)
			if imp.Name != nil {
				if imp.Name.Name == "." {
					dotImports[pkgPath] = true
					alias = ""
				} else if imp.Name.Name == "_" {
					alias = ""
				} else {
					alias = imp.Name.Name
				}
			}
			if alias != "" {
				importedAliases[alias] = pkgPath
			}

			line := fset.Position(imp.Pos()).Line
			switch pkgPath {
			case "unsafe":
				findings = append(findings, TrustFinding{
					Language:   "go",
					Category:   "unsafe",
					File:       rel,
					Line:       line,
					Snippet:    snippetAt(line),
					Reason:     "imports package \"unsafe\"",
					DiffScope:  "all",
					Provenance: "ast_only",
				})
			case "C":
				findings = append(findings, TrustFinding{
					Language:   "go",
					Category:   "ffi",
					File:       rel,
					Line:       line,
					Snippet:    snippetAt(line),
					Reason:     "uses cgo FFI via import \"C\"",
					DiffScope:  "all",
					Provenance: "ast_only",
				})
			case "os/exec":
				findings = append(findings, TrustFinding{
					Language:   "go",
					Category:   "process_exec",
					File:       rel,
					Line:       line,
					Snippet:    snippetAt(line),
					Reason:     "imports \"os/exec\" for subprocess execution",
					DiffScope:  "all",
					Provenance: "ast_only",
				})
			case "net", "net/http":
				findings = append(findings, TrustFinding{
					Language:   "go",
					Category:   "network",
					File:       rel,
					Line:       line,
					Snippet:    snippetAt(line),
					Reason:     "imports network package \"" + pkgPath + "\"",
					DiffScope:  "all",
					Provenance: "ast_only",
				})
			}
		}

		ast.Inspect(file, func(n ast.Node) bool {
			switch node := n.(type) {
			case *ast.CallExpr:
				if id, ok := node.Fun.(*ast.Ident); ok {
					line := fset.Position(node.Pos()).Line
					if id.Name == "panic" {
						findings = append(findings, TrustFinding{
							Language:   "go",
							Category:   "panic_unwrap",
							File:       rel,
							Line:       line,
							Snippet:    snippetAt(line),
							Reason:     "explicit panic() call",
							DiffScope:  "all",
							Provenance: "ast_only",
						})
					} else {
						for dotPkg := range dotImports {
							if cat, reason, matched := classifyGoPackageCall(dotPkg, id.Name); matched {
								findings = append(findings, TrustFinding{
									Language:   "go",
									Category:   cat,
									File:       rel,
									Line:       line,
									Snippet:    snippetAt(line),
									Reason:     reason,
									DiffScope:  "all",
									Provenance: "ast_only",
								})
								break
							}
						}
					}
				}
				if sel, ok := node.Fun.(*ast.SelectorExpr); ok {
					if xid, ok := sel.X.(*ast.Ident); ok {
						pkgPath := importedAliases[xid.Name]
						line := fset.Position(node.Pos()).Line
						if cat, reason, matched := classifyGoPackageCall(pkgPath, sel.Sel.Name); matched {
							findings = append(findings, TrustFinding{
								Language:   "go",
								Category:   cat,
								File:       rel,
								Line:       line,
								Snippet:    snippetAt(line),
								Reason:     reason,
								DiffScope:  "all",
								Provenance: "ast_only",
							})
						}
					}
				}

			case *ast.ExprStmt:
				if call, ok := node.X.(*ast.CallExpr); ok {
					if sel, ok := call.Fun.(*ast.SelectorExpr); ok {
						line := fset.Position(call.Pos()).Line
						if xid, isIdent := sel.X.(*ast.Ident); isIdent {
							pkgPath := importedAliases[xid.Name]
							if (pkgPath == "os" && goErrorOsFuncs[sel.Sel.Name]) || (pkgPath == "io/ioutil" && sel.Sel.Name == "WriteFile") {
								findings = append(findings, TrustFinding{
									Language:   "go",
									Category:   "ignored_error",
									File:       rel,
									Line:       line,
									Snippet:    snippetAt(line),
									Reason:     "ignores error returned by " + pkgPath + "." + sel.Sel.Name + "()",
									DiffScope:  "all",
									Provenance: "ast_only",
								})
							} else if pkgPath == "" && goErrorMethods[sel.Sel.Name] {
								findings = append(findings, TrustFinding{
									Language:   "go",
									Category:   "ignored_error",
									File:       rel,
									Line:       line,
									Snippet:    snippetAt(line),
									Reason:     "ignores error returned by ." + sel.Sel.Name + "()",
									DiffScope:  "all",
									Provenance: "ast_only",
								})
							}
						} else if goErrorMethods[sel.Sel.Name] {
							// Chained call like x.Command("rm").Run() with discarded error return.
							findings = append(findings, TrustFinding{
								Language:   "go",
								Category:   "ignored_error",
								File:       rel,
								Line:       line,
								Snippet:    snippetAt(line),
								Reason:     "ignores error returned by ." + sel.Sel.Name + "()",
								DiffScope:  "all",
								Provenance: "ast_only",
							})
						}
					}
				}

			case *ast.AssignStmt:
				if len(node.Lhs) == 1 && len(node.Rhs) == 1 {
					if id, ok := node.Lhs[0].(*ast.Ident); ok && id.Name == "_" {
						if _, isCall := node.Rhs[0].(*ast.CallExpr); isCall {
							line := fset.Position(node.Pos()).Line
							findings = append(findings, TrustFinding{
								Language:   "go",
								Category:   "ignored_error",
								File:       rel,
								Line:       line,
								Snippet:    snippetAt(line),
								Reason:     "discards call return value into blank identifier _",
								DiffScope:  "all",
								Provenance: "ast_only",
							})
						}
					}
				}
			}
			return true
		})
	}

	sort.Slice(findings, func(i, j int) bool {
		if findings[i].File != findings[j].File {
			return findings[i].File < findings[j].File
		}
		if findings[i].Line != findings[j].Line {
			return findings[i].Line < findings[j].Line
		}
		return findings[i].Category < findings[j].Category
	})

	return TrustResponse{
		OK:                      true,
		Findings:                findings,
		Warnings:                finalizeBoundedWarnings(warnings, suppressedWarnings),
		SkippedSymlinks:         skippedSymlinks,
		ExcludedDirsWithSources: excludedDirsWithSources,
		ChangedUnscannedFiles:   changedUnscannedFiles,
	}, nil
}
