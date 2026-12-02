package main

import (
	"fmt"
	"go/ast"
	"go/parser"
	"go/token"
	"sort"
	"strconv"
	"strings"
)

type HoleEntry struct {
	Language        string   `json:"language"`
	File            string   `json:"file"`
	Line            int      `json:"line"`
	Kind            string   `json:"kind"`
	HoleName        string   `json:"hole_name,omitempty"`
	EnclosingSymbol string   `json:"enclosing_symbol,omitempty"`
	ExpectedType    string   `json:"expected_type,omitempty"`
	InScopeLocals   []string `json:"in_scope_locals,omitempty"`
	Snippet         string   `json:"snippet"`
	Provenance      string   `json:"provenance"`
}

type HolesResponse struct {
	OK       bool        `json:"ok"`
	Holes    []HoleEntry `json:"holes"`
	Warnings []string    `json:"warnings,omitempty"`
}

type ProfileFinding struct {
	Language   string `json:"language"`
	Rule       string `json:"rule"`
	File       string `json:"file"`
	Line       int    `json:"line,omitempty"`
	Message    string `json:"message"`
	Provenance string `json:"provenance"`
}

type ProfileResponse struct {
	OK       bool             `json:"ok"`
	Findings []ProfileFinding `json:"findings"`
}

// collectGoHoles detects zero-dependency Go typed holes:
//   - panic("todo") / panic("todo: <name>") / panic("TODO...")
//   - // sirius:hole <name> marker comments
//   - local generic expression holes: todo[T](...) / TODO[T](...)
func collectGoHoles(root, scope string, includeTests bool) (HolesResponse, error) {
	collected, err := collectConfinedGoFiles(root, scope, includeTests, nil)
	if err != nil {
		return HolesResponse{}, err
	}
	explicitFile := collected.ExplicitFile
	warnings := collected.Warnings
	suppressedWarnings := collected.SuppressedWarnings

	fset := token.NewFileSet()
	holes := []HoleEntry{}

	for _, gf := range collected.Files {
		rel := gf.RelPath
		srcBytes := gf.Content
		lines := strings.Split(string(srcBytes), "\n")
		file, parseErr := parser.ParseFile(fset, rel, srcBytes, parser.ParseComments)
		if parseErr != nil {
			if explicitFile {
				return HolesResponse{}, fmt.Errorf("failed to parse Go AST in %s: %w", rel, parseErr)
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

		// Record `// sirius:hole <name>` comments.
		for _, cg := range file.Comments {
			for _, c := range cg.List {
				trimmed := strings.TrimSpace(strings.TrimPrefix(c.Text, "//"))
				if strings.HasPrefix(strings.ToLower(trimmed), "sirius:hole") {
					holeName := strings.TrimSpace(trimmed[len("sirius:hole"):])
					line := fset.Position(c.Pos()).Line
					fnName, retType, locals := enclosingGoFuncContext(fset, file, line)
					holes = append(holes, HoleEntry{
						Language:        "go",
						File:            rel,
						Line:            line,
						Kind:            "go_comment_hole",
						HoleName:        holeName,
						EnclosingSymbol: fnName,
						ExpectedType:    retType,
						InScopeLocals:   locals,
						Snippet:         snippetAt(line),
						Provenance:      "ast_only",
					})
				}
			}
		}

		for _, decl := range file.Decls {
			fn, ok := decl.(*ast.FuncDecl)
			if !ok || fn.Body == nil {
				continue
			}
			fnName := fn.Name.Name
			if fn.Recv != nil && len(fn.Recv.List) > 0 {
				if rn := receiverTypeName(fn.Recv.List[0].Type); rn != "" {
					fnName = rn + "." + fnName
				}
			}
			retType := formatGoReturnType(fset, fn.Type.Results)
			params := collectGoFuncLocals(fset, fn)

			ast.Inspect(fn.Body, func(n ast.Node) bool {
				call, ok := n.(*ast.CallExpr)
				if !ok {
					return true
				}
				// 1. panic("todo") / panic("todo: <name>") / panic("TODO...")
				if id, ok := call.Fun.(*ast.Ident); ok && id.Name == "panic" && len(call.Args) == 1 {
					if lit, ok := call.Args[0].(*ast.BasicLit); ok && lit.Kind == token.STRING {
						if msg, unqErr := strconv.Unquote(lit.Value); unqErr == nil {
							lower := strings.ToLower(strings.TrimSpace(msg))
							if lower == "todo" || strings.HasPrefix(lower, "todo:") || strings.HasPrefix(lower, "todo ") || lower == "unimplemented" {
								line := fset.Position(call.Pos()).Line
								holeName := strings.TrimSpace(strings.TrimPrefix(strings.TrimPrefix(msg, "todo"), "TODO"))
								holeName = strings.TrimSpace(strings.TrimPrefix(holeName, ":"))
								holes = append(holes, HoleEntry{
									Language:        "go",
									File:            rel,
									Line:            line,
									Kind:            "go_panic_todo",
									HoleName:        holeName,
									EnclosingSymbol: fnName,
									ExpectedType:    retType,
									InScopeLocals:   params,
									Snippet:         snippetAt(line),
									Provenance:      "ast_only",
								})
							}
						}
					}
				}

				// 2. Local generic expression hole: todo[T](...) / TODO[T](...)
				if idxExpr, ok := call.Fun.(*ast.IndexExpr); ok {
					if fnID, ok := idxExpr.X.(*ast.Ident); ok && (fnID.Name == "todo" || fnID.Name == "TODO" || fnID.Name == "hole") {
						line := fset.Position(call.Pos()).Line
						expType := formatNode(fset, idxExpr.Index)
						holeName := ""
						if len(call.Args) >= 1 {
							if lit, ok := call.Args[0].(*ast.BasicLit); ok && lit.Kind == token.STRING {
								if s, err := strconv.Unquote(lit.Value); err == nil {
									holeName = s
								}
							}
						}
						holes = append(holes, HoleEntry{
							Language:        "go",
							File:            rel,
							Line:            line,
							Kind:            "go_generic_todo",
							HoleName:        holeName,
							EnclosingSymbol: fnName,
							ExpectedType:    expType,
							InScopeLocals:   params,
							Snippet:         snippetAt(line),
							Provenance:      "ast_only",
						})
					}
				}
				return true
			})
		}
	}

	sort.Slice(holes, func(i, j int) bool {
		if holes[i].File != holes[j].File {
			return holes[i].File < holes[j].File
		}
		return holes[i].Line < holes[j].Line
	})

	return HolesResponse{OK: true, Holes: holes, Warnings: finalizeBoundedWarnings(warnings, suppressedWarnings)}, nil
}

func formatGoReturnType(fset *token.FileSet, results *ast.FieldList) string {
	if results == nil || len(results.List) == 0 {
		return "void"
	}
	var parts []string
	for _, field := range results.List {
		ft := formatNode(fset, field.Type)
		if len(field.Names) == 0 {
			parts = append(parts, ft)
		} else {
			for _, n := range field.Names {
				parts = append(parts, n.Name+" "+ft)
			}
		}
	}
	if len(parts) == 1 {
		return parts[0]
	}
	return "(" + strings.Join(parts, ", ") + ")"
}

func collectGoFuncLocals(fset *token.FileSet, fn *ast.FuncDecl) []string {
	var locals []string
	if fn.Recv != nil {
		for _, r := range fn.Recv.List {
			rt := formatNode(fset, r.Type)
			for _, n := range r.Names {
				locals = append(locals, n.Name+": "+rt)
			}
		}
	}
	if fn.Type.Params != nil {
		for _, p := range fn.Type.Params.List {
			pt := formatNode(fset, p.Type)
			for _, n := range p.Names {
				if n.Name != "_" {
					locals = append(locals, n.Name+": "+pt)
				}
			}
		}
	}
	return locals
}

func enclosingGoFuncContext(fset *token.FileSet, file *ast.File, line int) (string, string, []string) {
	for _, decl := range file.Decls {
		fn, ok := decl.(*ast.FuncDecl)
		if !ok {
			continue
		}
		start := fset.Position(fn.Pos()).Line
		end := fset.Position(fn.End()).Line
		if line >= start && line <= end {
			name := fn.Name.Name
			if fn.Recv != nil && len(fn.Recv.List) > 0 {
				if rn := receiverTypeName(fn.Recv.List[0].Type); rn != "" {
					name = rn + "." + name
				}
			}
			return name, formatGoReturnType(fset, fn.Type.Results), collectGoFuncLocals(fset, fn)
		}
	}
	return "", "", nil
}

// collectGoProfile checks agent-friendly Go dialect rules (no init() side effects, no blank-assigned call errors).
func collectGoProfile(root string) (ProfileResponse, error) {
	findings := []ProfileFinding{}
	fset := token.NewFileSet()

	collected, err := collectConfinedGoFiles(root, "", false, nil)
	if err != nil {
		return ProfileResponse{}, err
	}
	for _, gf := range collected.Files {
		rel := gf.RelPath
		f, parseErr := parser.ParseFile(fset, rel, gf.Content, 0)
		if parseErr != nil {
			continue
		}

		for _, decl := range f.Decls {
			if fn, ok := decl.(*ast.FuncDecl); ok && fn.Recv == nil && fn.Name.Name == "init" {
				findings = append(findings, ProfileFinding{
					Language:   "go",
					Rule:       "go_no_init_side_effects",
					File:       rel,
					Line:       fset.Position(fn.Pos()).Line,
					Message:    "avoid implicit package init() side effects in agent-friendly Go profile",
					Provenance: "ast_only",
				})
			}
		}

		ast.Inspect(f, func(n ast.Node) bool {
			if assign, ok := n.(*ast.AssignStmt); ok && len(assign.Lhs) == 1 && len(assign.Rhs) == 1 {
				if id, ok := assign.Lhs[0].(*ast.Ident); ok && id.Name == "_" {
					if _, isCall := assign.Rhs[0].(*ast.CallExpr); isCall {
						findings = append(findings, ProfileFinding{
							Language:   "go",
							Rule:       "go_no_ignored_call_result",
							File:       rel,
							Line:       fset.Position(assign.Pos()).Line,
							Message:    "do not discard function call return value into `_`",
							Provenance: "ast_only",
						})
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
		return findings[i].Line < findings[j].Line
	})

	return ProfileResponse{OK: true, Findings: findings}, nil
}
