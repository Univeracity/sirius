package main

import (
	"bytes"
	"fmt"
	"go/ast"
	"go/parser"
	"go/printer"
	"go/token"
	"sort"
	"strings"
)

type SymbolEntry struct {
	ID            string   `json:"id"`
	Name          string   `json:"name"`
	QualifiedName string   `json:"qualified_name"`
	Language      string   `json:"language"`
	Kind          string   `json:"kind"`
	Visibility    string   `json:"visibility"`
	File          string   `json:"file"`
	Line          int      `json:"line"`
	Signature     string   `json:"signature"`
	Doc           string   `json:"doc,omitempty"`
	Members       []string `json:"members,omitempty"`
	Provenance    string   `json:"provenance"`
}

type SigsResponse struct {
	OK       bool          `json:"ok"`
	Symbols  []SymbolEntry `json:"symbols"`
	Warnings []string      `json:"warnings,omitempty"`
}

func firstDocLine(cg *ast.CommentGroup) string {
	if cg == nil {
		return ""
	}
	for _, line := range strings.Split(cg.Text(), "\n") {
		trimmed := strings.TrimSpace(line)
		if trimmed != "" {
			return trimmed
		}
	}
	return ""
}

func formatNode(fset *token.FileSet, node any) string {
	var buf bytes.Buffer
	if err := printer.Fprint(&buf, fset, node); err != nil {
		return ""
	}
	return collapseWhitespace(buf.String())
}

func collapseWhitespace(s string) string {
	return strings.Join(strings.Fields(s), " ")
}

func visibilityOf(name string) string {
	if ast.IsExported(name) {
		return "public"
	}
	return "private"
}

func receiverTypeName(expr ast.Expr) string {
	switch t := expr.(type) {
	case *ast.StarExpr:
		return receiverTypeName(t.X)
	case *ast.Ident:
		return t.Name
	case *ast.IndexExpr:
		return receiverTypeName(t.X)
	case *ast.IndexListExpr:
		return receiverTypeName(t.X)
	default:
		return ""
	}
}

func collectGoSigs(root, scope string, includeTests bool) (SigsResponse, error) {
	return collectGoSigsWithHook(root, scope, includeTests, nil)
}

func collectGoSigsWithHook(root, scope string, includeTests bool, beforeOpen func(rel string)) (SigsResponse, error) {
	collected, err := collectConfinedGoFiles(root, scope, includeTests, beforeOpen)
	if err != nil {
		return SigsResponse{}, err
	}
	explicitFile := collected.ExplicitFile
	warnings := collected.Warnings
	suppressedWarnings := collected.SuppressedWarnings

	fset := token.NewFileSet()
	symbols := []SymbolEntry{}

	for _, gf := range collected.Files {
		rel := gf.RelPath

		file, parseErr := parser.ParseFile(fset, rel, gf.Content, parser.ParseComments)
		if parseErr != nil {
			if explicitFile {
				return SigsResponse{}, fmt.Errorf("failed to parse Go AST in %s: %w", rel, parseErr)
			}
			appendBoundedWarning(&warnings, &suppressedWarnings, fmt.Sprintf("skipped %s: parse error: %v", rel, parseErr))
			continue
		}
		pkg := file.Name.Name

		for _, decl := range file.Decls {
			switch d := decl.(type) {
			case *ast.FuncDecl:
				line := fset.Position(d.Pos()).Line
				stub := &ast.FuncDecl{
					Recv: d.Recv,
					Name: d.Name,
					Type: d.Type,
				}
				sig := formatNode(fset, stub)
				kind := "function"
				name := d.Name.Name
				qname := pkg + "." + name
				if d.Recv != nil && len(d.Recv.List) > 0 {
					kind = "method"
					recvName := receiverTypeName(d.Recv.List[0].Type)
					if recvName != "" {
						name = recvName + "." + d.Name.Name
						qname = pkg + "." + name
					}
				}
				symbols = append(symbols, SymbolEntry{
					ID:            rel + "::" + name,
					Name:          name,
					QualifiedName: qname,
					Language:      "go",
					Kind:          kind,
					Visibility:    visibilityOf(d.Name.Name),
					File:          rel,
					Line:          line,
					Signature:     sig,
					Doc:           firstDocLine(d.Doc),
					Provenance:    "ast_only",
				})

			case *ast.GenDecl:
				switch d.Tok {
				case token.TYPE:
					for _, spec := range d.Specs {
						ts, ok := spec.(*ast.TypeSpec)
						if !ok {
							continue
						}
						line := fset.Position(ts.Pos()).Line
						doc := firstDocLine(ts.Doc)
						if doc == "" {
							doc = firstDocLine(d.Doc)
						}
						kind := "type_alias"
						var members []string
						sig := "type " + ts.Name.Name
						if ts.TypeParams != nil {
							sig += formatNode(fset, ts.TypeParams)
						}
						switch t := ts.Type.(type) {
						case *ast.StructType:
							kind = "struct"
							sig += " struct"
							if t.Fields != nil {
								for _, field := range t.Fields.List {
									ft := formatNode(fset, field.Type)
									if len(field.Names) == 0 {
										members = append(members, ft)
									} else {
										for _, fn := range field.Names {
											members = append(members, fn.Name+" "+ft)
										}
									}
								}
							}
						case *ast.InterfaceType:
							kind = "interface"
							sig += " interface"
							if t.Methods != nil {
								for _, m := range t.Methods.List {
									mt := formatNode(fset, m.Type)
									if len(m.Names) == 0 {
										members = append(members, mt)
									} else {
										for _, mn := range m.Names {
											mSig := mn.Name + strings.TrimPrefix(mt, "func")
											members = append(members, mSig)
											mName := ts.Name.Name + "." + mn.Name
											symbols = append(symbols, SymbolEntry{
												ID:            rel + "::" + mName,
												Name:          mName,
												QualifiedName: pkg + "." + mName,
												Language:      "go",
												Kind:          "method",
												Visibility:    visibilityOf(mn.Name),
												File:          rel,
												Line:          fset.Position(mn.Pos()).Line,
												Signature:     "func (" + ts.Name.Name + ") " + mSig,
												Doc:           firstDocLine(m.Doc),
												Provenance:    "ast_only",
											})
										}
									}
								}
							}
						default:
							sig += " " + formatNode(fset, ts.Type)
						}
						symbols = append(symbols, SymbolEntry{
							ID:            rel + "::" + ts.Name.Name,
							Name:          ts.Name.Name,
							QualifiedName: pkg + "." + ts.Name.Name,
							Language:      "go",
							Kind:          kind,
							Visibility:    visibilityOf(ts.Name.Name),
							File:          rel,
							Line:          line,
							Signature:     sig,
							Doc:           doc,
							Members:       members,
							Provenance:    "ast_only",
						})
					}

				case token.CONST, token.VAR:
					kind := "const"
					kw := "const"
					if d.Tok == token.VAR {
						kind = "var"
						kw = "var"
					}
					for _, spec := range d.Specs {
						vs, ok := spec.(*ast.ValueSpec)
						if !ok {
							continue
						}
						doc := firstDocLine(vs.Doc)
						if doc == "" {
							doc = firstDocLine(d.Doc)
						}
						typStr := ""
						if vs.Type != nil {
							typStr = " " + formatNode(fset, vs.Type)
						}
						for idx, ident := range vs.Names {
							if ident.Name == "_" {
								continue
							}
							line := fset.Position(ident.Pos()).Line
							valStr := ""
							if idx < len(vs.Values) {
								v := formatNode(fset, vs.Values[idx])
								if len(v) <= 48 {
									valStr = " = " + v
								}
							}
							symbols = append(symbols, SymbolEntry{
								ID:            rel + "::" + ident.Name,
								Name:          ident.Name,
								QualifiedName: pkg + "." + ident.Name,
								Language:      "go",
								Kind:          kind,
								Visibility:    visibilityOf(ident.Name),
								File:          rel,
								Line:          line,
								Signature:     kw + " " + ident.Name + typStr + valStr,
								Doc:           doc,
								Provenance:    "ast_only",
							})
						}
					}
				}
			}
		}
	}

	sort.Slice(symbols, func(i, j int) bool {
		vi := visibilityRank(symbols[i].Visibility)
		vj := visibilityRank(symbols[j].Visibility)
		if vi != vj {
			return vi < vj
		}
		if symbols[i].File != symbols[j].File {
			return symbols[i].File < symbols[j].File
		}
		return symbols[i].Line < symbols[j].Line
	})

	return SigsResponse{OK: true, Symbols: symbols, Warnings: finalizeBoundedWarnings(warnings, suppressedWarnings)}, nil
}

func visibilityRank(v string) int {
	if v == "public" {
		return 0
	}
	return 1
}
