package main

import (
	"bytes"
	"encoding/json"
	"fmt"
	"go/ast"
	"go/importer"
	"go/parser"
	"go/token"
	"go/types"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
)

type packageMetadata struct {
	Dir         string
	ImportPath  string
	Export      string
	GoFiles     []string
	TestGoFiles []string
}

type site struct {
	File     string `json:"file"`
	Line     int    `json:"line"`
	Function string `json:"function"`
}

func packageList(root string) ([]packageMetadata, error) {
	command := exec.Command("go", "list", "-deps", "-test", "-export", "-json", ".")
	command.Dir = root
	command.Stderr = os.Stderr
	payload, err := command.Output()
	if err != nil {
		return nil, err
	}
	decoder := json.NewDecoder(bytes.NewReader(payload))
	var packages []packageMetadata
	for decoder.More() {
		var pkg packageMetadata
		if err := decoder.Decode(&pkg); err != nil {
			return nil, err
		}
		packages = append(packages, pkg)
	}
	return packages, nil
}

func run(root string) error {
	packages, err := packageList(root)
	if err != nil {
		return err
	}
	var mainPackage packageMetadata
	exports := map[string]string{}
	for _, pkg := range packages {
		if pkg.Export != "" {
			exports[pkg.ImportPath] = pkg.Export
		}
		if pkg.ImportPath == "github.com/spf13/cobra" {
			mainPackage = pkg
		}
	}
	if len(mainPackage.GoFiles) == 0 {
		return fmt.Errorf("could not find Cobra package files")
	}
	fileset := token.NewFileSet()
	var files []*ast.File
	for _, name := range append(mainPackage.GoFiles, mainPackage.TestGoFiles...) {
		file, err := parser.ParseFile(fileset, filepath.Join(mainPackage.Dir, name), nil, 0)
		if err != nil {
			return err
		}
		files = append(files, file)
	}
	importer := importer.ForCompiler(fileset, "gc", func(path string) (io.ReadCloser, error) {
		return os.Open(exports[path])
	})
	info := &types.Info{Selections: map[*ast.SelectorExpr]*types.Selection{}}
	config := types.Config{Importer: importer}
	typed, err := config.Check(mainPackage.ImportPath, fileset, files, info)
	if err != nil {
		return err
	}
	commandType := typed.Scope().Lookup("Command").Type()
	target, _, _ := types.LookupFieldOrMethod(types.NewPointer(commandType), true, typed, "Find")
	if target == nil {
		return fmt.Errorf("Find is missing")
	}
	toSite := func(position token.Pos, name string) site {
		resolved := fileset.Position(position)
		path, _ := filepath.Rel(root, resolved.Filename)
		return site{path, resolved.Line, name}
	}
	calls := []site{}
	for _, file := range files {
		for _, declaration := range file.Decls {
			function, ok := declaration.(*ast.FuncDecl)
			if !ok || function.Body == nil {
				continue
			}
			ast.Inspect(function.Body, func(node ast.Node) bool {
				call, ok := node.(*ast.CallExpr)
				if !ok {
					return true
				}
				selector, ok := call.Fun.(*ast.SelectorExpr)
				if ok {
					selection := info.Selections[selector]
					if selection != nil && selection.Obj() == target {
						calls = append(calls, toSite(selector.Sel.Pos(), function.Name.Name))
					}
				}
				return true
			})
		}
	}
	sort.Slice(calls, func(i, j int) bool {
		if calls[i].File == calls[j].File {
			return calls[i].Line < calls[j].Line
		}
		return calls[i].File < calls[j].File
	})
	return json.NewEncoder(os.Stdout).Encode(map[string]any{
		"definition": toSite(target.Pos(), "Find"), "callers": calls,
	})
}

func main() {
	if err := run(os.Args[1]); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}
