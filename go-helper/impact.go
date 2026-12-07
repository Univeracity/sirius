package main

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"go/ast"
	"go/build"
	"go/importer"
	"go/parser"
	"go/token"
	"go/types"
	"io"
	"io/fs"
	"os"
	"path"
	"path/filepath"
	"sort"
	"strings"
	"time"
)

type ImpactRef struct {
	File            string `json:"file"`
	Line            int    `json:"line"`
	Column          int    `json:"column"`
	EnclosingSymbol string `json:"enclosing_symbol,omitempty"`
	Snippet         string `json:"snippet"`
	IsTest          bool   `json:"is_test"`
	Provenance      string `json:"provenance"`
}

type ImpactResponse struct {
	OK         bool        `json:"ok"`
	Provenance string      `json:"provenance"`
	References []ImpactRef `json:"references"`
	Warnings   []string    `json:"warnings,omitempty"`
	Message    string      `json:"message,omitempty"`
}

type impactHooks struct {
	beforeTypeRead func(rel string)
	beforeAstOpen  func(rel string)
}

func collectGoImpact(root, targetFile string, targetLine int, targetName string, strict bool) (ImpactResponse, error) {
	return collectGoImpactWithHooks(root, targetFile, targetLine, targetName, strict, nil)
}

func collectGoImpactWithHooks(
	root, targetFile string,
	targetLine int,
	targetName string,
	strict bool,
	hooks *impactHooks,
) (ImpactResponse, error) {
	leaf := targetName
	if idx := strings.LastIndex(leaf, "."); idx >= 0 {
		leaf = leaf[idx+1:]
	}

	wsRoot, err := openConfinedRoot(root)
	if err != nil {
		return ImpactResponse{}, err
	}
	defer wsRoot.Close()

	targetRel, err := wsRoot.verifyRegularFile(targetFile)
	if err != nil {
		return ImpactResponse{}, err
	}

	var beforeTypeRead, beforeAstOpen func(string)
	if hooks != nil {
		beforeTypeRead = hooks.beforeTypeRead
		beforeAstOpen = hooks.beforeAstOpen
	}

	refs, warnings, verified := resolveGoModuleWithTypes(wsRoot, targetRel, targetLine, leaf, beforeTypeRead)
	warnings = capWarnings(warnings, 5)
	if verified {
		return ImpactResponse{
			OK:         true,
			Provenance: "compiler_verified",
			References: refs,
			Warnings:   warnings,
		}, nil
	}

	if strict {
		strictWarnings := append(warnings, "strict provenance requested and go/types could not fully type-check module")
		return ImpactResponse{
			OK:         false,
			Provenance: "ast_only",
			References: []ImpactRef{},
			Warnings:   strictWarnings,
			Message:    "workspace_unresolved: " + strings.Join(strictWarnings, "; "),
		}, nil
	}

	fallback := scanGoImpactAst(wsRoot, targetRel, targetLine, leaf, beforeAstOpen)
	warnings = append(warnings, "fell back to ast_only identifier scan because go/types could not resolve all module imports")
	return ImpactResponse{
		OK:         true,
		Provenance: "ast_only",
		References: fallback,
		Warnings:   warnings,
	}, nil
}

func findGoModuleRootInRoot(wsRoot *confinedRoot, targetRel string) (modRelSegs []string, modPath string) {
	segs, err := parseRelScopeSegments(targetRel)
	if err != nil || len(segs) == 0 {
		return nil, ""
	}
	dirSegs := segs[:len(segs)-1]
	for depth := len(dirSegs); depth >= 0; depth-- {
		cand := dirSegs[:depth]
		modFileSegs := make([]string, 0, len(cand)+1)
		modFileSegs = append(modFileSegs, cand...)
		modFileSegs = append(modFileSegs, "go.mod")
		if data, readErr := wsRoot.readRegularFile(modFileSegs); readErr == nil {
			for _, line := range strings.Split(string(data), "\n") {
				trimmed := strings.TrimSpace(line)
				if strings.HasPrefix(trimmed, "module ") {
					fields := strings.Fields(trimmed)
					if len(fields) >= 2 {
						return append([]string(nil), cand...), strings.Trim(fields[1], `"`)
					}
				}
			}
			return append([]string(nil), cand...), ""
		}
	}
	return append([]string(nil), dirSegs...), ""
}

type goListError struct {
	Err string `json:"Err"`
}

type goListModule struct {
	Path string `json:"Path"`
	Dir  string `json:"Dir"`
	Main bool   `json:"Main"`
}

type goListPkg struct {
	Dir          string        `json:"Dir"`
	ImportPath   string        `json:"ImportPath"`
	Name         string        `json:"Name"`
	ForTest      string        `json:"ForTest"`
	Export       string        `json:"Export"`
	Module       *goListModule `json:"Module"`
	GoFiles      []string      `json:"GoFiles"`
	CgoFiles     []string      `json:"CgoFiles"`
	TestGoFiles  []string      `json:"TestGoFiles"`
	XTestGoFiles []string      `json:"XTestGoFiles"`
	Error        *goListError  `json:"Error"`
	DepsErrors   []goListError `json:"DepsErrors"`
	relDirSegs   []string
}

type confinedPkgManifest struct {
	GoFiles      []string
	CgoFiles     []string
	TestGoFiles  []string
	XTestGoFiles []string
}

type memFileInfo struct {
	name  string
	size  int64
	isDir bool
}

func (fi memFileInfo) Name() string { return fi.name }
func (fi memFileInfo) Size() int64  { return fi.size }
func (fi memFileInfo) Mode() fs.FileMode {
	if fi.isDir {
		return fs.ModeDir | 0o755
	}
	return 0o644
}
func (fi memFileInfo) ModTime() time.Time { return time.Time{} }
func (fi memFileInfo) IsDir() bool        { return fi.isDir }
func (fi memFileInfo) Sys() any           { return nil }

func sortedStringsCopy(in []string) []string {
	if len(in) == 0 {
		return nil
	}
	out := append([]string(nil), in...)
	sort.Strings(out)
	return out
}

func equalStringSlices(a, b []string) bool {
	if len(a) != len(b) {
		return false
	}
	for i := range a {
		if a[i] != b[i] {
			return false
		}
	}
	return true
}

func parseGoFlagsTags(goflags string) []string {
	fields := strings.Fields(goflags)
	var tags []string
	for i := 0; i < len(fields); i++ {
		f := fields[i]
		var val string
		switch {
		case strings.HasPrefix(f, "-tags="):
			val = strings.TrimPrefix(f, "-tags=")
		case strings.HasPrefix(f, "--tags="):
			val = strings.TrimPrefix(f, "--tags=")
		case (f == "-tags" || f == "--tags") && i+1 < len(fields):
			i++
			val = fields[i]
		default:
			continue
		}
		val = strings.Trim(val, `"'`)
		for _, t := range strings.FieldsFunc(val, func(r rune) bool { return r == ',' || r == ' ' }) {
			if t != "" {
				tags = append(tags, t)
			}
		}
	}
	return tags
}

func buildContextFromGoToolchain(modRoot *confinedRoot) build.Context {
	bctx := build.Default
	stdoutBytes, _, err := modRoot.runCommand("go", "env", "-json", "GOOS", "GOARCH", "CGO_ENABLED", "GOFLAGS")
	if err != nil {
		return bctx
	}
	var envMap map[string]string
	if err := json.Unmarshal(stdoutBytes, &envMap); err != nil {
		return bctx
	}
	if v := strings.TrimSpace(envMap["GOOS"]); v != "" {
		bctx.GOOS = v
	}
	if v := strings.TrimSpace(envMap["GOARCH"]); v != "" {
		bctx.GOARCH = v
	}
	switch strings.TrimSpace(envMap["CGO_ENABLED"]) {
	case "1":
		bctx.CgoEnabled = true
	case "0":
		bctx.CgoEnabled = false
	}
	if tags := parseGoFlagsTags(envMap["GOFLAGS"]); len(tags) > 0 {
		bctx.BuildTags = append(append([]string(nil), bctx.BuildTags...), tags...)
	}
	return bctx
}

func evaluateConfinedModuleManifest(tree *confinedModuleTree, baseCtx build.Context) (map[string]confinedPkgManifest, []string) {
	const vroot = "/mod"
	toVDir := func(relDir string) string {
		if relDir == "" {
			return vroot
		}
		return vroot + "/" + relDir
	}
	fromVDir := func(p string) (string, bool) {
		clean := path.Clean(p)
		if clean == vroot {
			return "", true
		}
		if strings.HasPrefix(clean, vroot+"/") {
			return strings.TrimPrefix(clean, vroot+"/"), true
		}
		return "", false
	}

	bctx := baseCtx
	bctx.JoinPath = path.Join
	bctx.IsAbsPath = func(p string) bool { return strings.HasPrefix(p, "/") }
	bctx.HasSubdir = func(root, dir string) (string, bool) {
		cr := path.Clean(root)
		cd := path.Clean(dir)
		if cr == cd {
			return "", true
		}
		if strings.HasPrefix(cd, cr+"/") {
			return strings.TrimPrefix(cd, cr+"/"), true
		}
		return "", false
	}
	bctx.IsDir = func(p string) bool {
		rel, ok := fromVDir(p)
		if !ok {
			return false
		}
		_, exists := tree.dirs[rel]
		return exists
	}
	bctx.ReadDir = func(p string) ([]fs.FileInfo, error) {
		rel, ok := fromVDir(p)
		if !ok {
			return nil, os.ErrNotExist
		}
		files, exists := tree.dirs[rel]
		if !exists {
			return nil, os.ErrNotExist
		}
		names := make([]string, 0, len(files))
		for name := range files {
			names = append(names, name)
		}
		sort.Strings(names)
		infos := make([]fs.FileInfo, 0, len(names))
		for _, name := range names {
			infos = append(infos, memFileInfo{
				name: name,
				size: int64(len(files[name])),
			})
		}
		return infos, nil
	}
	bctx.OpenFile = func(p string) (io.ReadCloser, error) {
		clean := path.Clean(p)
		dir, name := path.Split(clean)
		dir = strings.TrimSuffix(dir, "/")
		rel, ok := fromVDir(dir)
		if !ok {
			return nil, os.ErrNotExist
		}
		files, exists := tree.dirs[rel]
		if !exists {
			return nil, os.ErrNotExist
		}
		data, exists := files[name]
		if !exists {
			return nil, os.ErrNotExist
		}
		return io.NopCloser(bytes.NewReader(data)), nil
	}

	relDirs := make([]string, 0, len(tree.dirs))
	for relDir := range tree.dirs {
		relDirs = append(relDirs, relDir)
	}
	sort.Strings(relDirs)

	expected := make(map[string]confinedPkgManifest, len(relDirs))
	var evalErrs []string
	for _, relDir := range relDirs {
		pkg, err := bctx.ImportDir(toVDir(relDir), 0)
		if err != nil {
			var noGo *build.NoGoError
			if errors.As(err, &noGo) {
				continue
			}
			evalErrs = append(evalErrs, fmt.Sprintf("confined module manifest check failed for %q: %v", relDir, err))
			continue
		}
		expected[relDir] = confinedPkgManifest{
			GoFiles:      sortedStringsCopy(pkg.GoFiles),
			CgoFiles:     sortedStringsCopy(pkg.CgoFiles),
			TestGoFiles:  sortedStringsCopy(pkg.TestGoFiles),
			XTestGoFiles: sortedStringsCopy(pkg.XTestGoFiles),
		}
	}
	return expected, evalErrs
}

func validateActivePackagesAgainstManifest(activePkgs map[string]goListPkg, expected map[string]confinedPkgManifest, modPath string) []string {
	var errs []string
	reportedByRel := make(map[string]goListPkg, len(activePkgs))

	sortedImps := make([]string, 0, len(activePkgs))
	for imp := range activePkgs {
		sortedImps = append(sortedImps, imp)
	}
	sort.Strings(sortedImps)

	for _, imp := range sortedImps {
		p := activePkgs[imp]
		relDir := strings.Join(p.relDirSegs, "/")
		if prev, dup := reportedByRel[relDir]; dup {
			errs = append(errs, fmt.Sprintf("go list reported duplicate active packages (%s, %s) for directory %q", prev.ImportPath, p.ImportPath, relDir))
			continue
		}
		if modPath != "" {
			wantImp := modPath
			if relDir != "" {
				wantImp = modPath + "/" + relDir
			}
			if p.ImportPath != wantImp {
				errs = append(errs, fmt.Sprintf("go list import path %q does not match confined module path %q", p.ImportPath, wantImp))
			}
		}
		if p.Module != nil && (!p.Module.Main || (modPath != "" && p.Module.Path != modPath)) {
			errs = append(errs, fmt.Sprintf("go list package %q reported unexpected module %q (main=%v)", p.ImportPath, p.Module.Path, p.Module.Main))
		}
		reportedByRel[relDir] = p
	}

	expectedRels := make([]string, 0, len(expected))
	for rel := range expected {
		expectedRels = append(expectedRels, rel)
	}
	sort.Strings(expectedRels)

	for _, relDir := range expectedRels {
		want := expected[relDir]
		gotPkg, ok := reportedByRel[relDir]
		if !ok {
			errs = append(errs, fmt.Sprintf("go list omitted active package directory %q present in confined module descriptor", relDir))
			continue
		}
		gotGo := sortedStringsCopy(gotPkg.GoFiles)
		gotCgo := sortedStringsCopy(gotPkg.CgoFiles)
		gotTest := sortedStringsCopy(gotPkg.TestGoFiles)
		gotXTest := sortedStringsCopy(gotPkg.XTestGoFiles)
		if !equalStringSlices(gotGo, want.GoFiles) {
			errs = append(errs, fmt.Sprintf("go list manifest mismatch for %q GoFiles: reported %v vs confined descriptor %v", relDir, gotGo, want.GoFiles))
		}
		if !equalStringSlices(gotCgo, want.CgoFiles) {
			errs = append(errs, fmt.Sprintf("go list manifest mismatch for %q CgoFiles: reported %v vs confined descriptor %v", relDir, gotCgo, want.CgoFiles))
		}
		if !equalStringSlices(gotTest, want.TestGoFiles) {
			errs = append(errs, fmt.Sprintf("go list manifest mismatch for %q TestGoFiles: reported %v vs confined descriptor %v", relDir, gotTest, want.TestGoFiles))
		}
		if !equalStringSlices(gotXTest, want.XTestGoFiles) {
			errs = append(errs, fmt.Sprintf("go list manifest mismatch for %q XTestGoFiles: reported %v vs confined descriptor %v", relDir, gotXTest, want.XTestGoFiles))
		}
	}

	reportedRels := make([]string, 0, len(reportedByRel))
	for rel := range reportedByRel {
		reportedRels = append(reportedRels, rel)
	}
	sort.Strings(reportedRels)
	for _, relDir := range reportedRels {
		if _, ok := expected[relDir]; !ok {
			errs = append(errs, fmt.Sprintf("go list reported unexpected package directory %q absent from confined module descriptor", relDir))
		}
	}

	return errs
}

func deriveModuleRelSegs(p goListPkg, modPath string) ([]string, bool) {
	// Primary: derive package directory relative to the main module directory reported by the
	// same `go list` invocation (immune to external workspace renames because both paths share
	// the process's view of the bound directory).
	if p.Module != nil && p.Module.Main {
		if p.Module.Dir != "" && p.Dir != "" {
			if rel, err := filepath.Rel(p.Module.Dir, p.Dir); err == nil {
				if segs, segErr := parseRelScopeSegments(rel); segErr == nil {
					return segs, true
				}
			}
		}
		if p.Module.Path != "" && (p.ImportPath == p.Module.Path || strings.HasPrefix(p.ImportPath, p.Module.Path+"/")) {
			suffix := strings.TrimPrefix(p.ImportPath, p.Module.Path)
			if segs, segErr := parseRelScopeSegments(suffix); segErr == nil {
				return segs, true
			}
		}
	}
	// Fallback: match against the module path read directly from the confined go.mod descriptor.
	if modPath != "" && (p.ImportPath == modPath || strings.HasPrefix(p.ImportPath, modPath+"/")) {
		suffix := strings.TrimPrefix(p.ImportPath, modPath)
		if segs, segErr := parseRelScopeSegments(suffix); segErr == nil {
			return segs, true
		}
	}
	return nil, false
}

func listActiveModulePackages(modRoot *confinedRoot, modPath string) (modulePkgs map[string]goListPkg, depPkgs map[string]goListPkg, exports map[string]string, listErrs []string) {
	modulePkgs = make(map[string]goListPkg)
	depPkgs = make(map[string]goListPkg)
	exports = make(map[string]string)

	stdoutBytes, stderrBytes, runErr := modRoot.runCommand("go", "list", "-e", "-export", "-json", "-deps", "-test", "./...")
	if runErr != nil {
		msg := strings.TrimSpace(string(stderrBytes))
		if msg == "" {
			msg = runErr.Error()
		}
		listErrs = append(listErrs, fmt.Sprintf("go list failed: %s", msg))
	}

	dec := json.NewDecoder(bytes.NewReader(stdoutBytes))
	for {
		var p goListPkg
		if decErr := dec.Decode(&p); decErr != nil {
			if decErr == io.EOF {
				break
			}
			listErrs = append(listErrs, fmt.Sprintf("parse go list JSON: %v", decErr))
			break
		}
		// We read test sources from the original package's TestGoFiles.
		// The test variants and generated harness are compiler artifacts.
		if p.ForTest != "" ||
			(p.Name == "main" && strings.HasSuffix(p.ImportPath, ".test") &&
				len(p.GoFiles) == 1 && filepath.IsAbs(p.GoFiles[0])) {
			continue
		}
		if p.ImportPath != "" && p.Export != "" {
			exports[p.ImportPath] = p.Export
		}
		if p.Dir == "" {
			continue
		}
		if relSegs, ok := deriveModuleRelSegs(p, modPath); ok {
			// Verify the derived relative directory exists as a non-symlink directory strictly
			// beneath the retained module root descriptor.
			sub, openErr := modRoot.openSubdir(relSegs)
			if openErr == nil {
				sub.Close()
				p.relDirSegs = relSegs
				modulePkgs[p.ImportPath] = p
				if p.Error != nil && strings.TrimSpace(p.Error.Err) != "" {
					listErrs = append(listErrs, fmt.Sprintf("package %s: %s", p.ImportPath, strings.TrimSpace(p.Error.Err)))
				}
				for _, de := range p.DepsErrors {
					if strings.TrimSpace(de.Err) != "" {
						listErrs = append(listErrs, fmt.Sprintf("package %s dep: %s", p.ImportPath, strings.TrimSpace(de.Err)))
					}
				}
				continue
			}
			listErrs = append(listErrs, fmt.Sprintf("package %s refused outside confined module root: %v", p.ImportPath, openErr))
			continue
		}
		if p.ImportPath != "" && (len(p.GoFiles) > 0 || len(p.CgoFiles) > 0) {
			depPkgs[p.ImportPath] = p
		}
	}
	return modulePkgs, depPkgs, exports, listErrs
}

type moduleTypeChecker struct {
	fset         *token.FileSet
	modRoot      *confinedRoot
	modRelPrefix string
	modPath      string
	stdImporter  types.Importer
	activePkgs   map[string]goListPkg
	depPkgs      map[string]goListPkg
	pkgCache     map[string]*types.Package
	inProgress   map[string]bool
	fileLines    map[string][]string
	funcSpans    map[string][]funcSpan
	info         *types.Info
	errors       []string
	beforeRead   func(rel string)
}

func (m *moduleTypeChecker) Import(importPath string) (*types.Package, error) {
	if pkg, ok := m.pkgCache[importPath]; ok {
		return pkg, nil
	}
	if _, ok := m.activePkgs[importPath]; ok {
		return m.checkActivePackage(importPath, false)
	}
	if pkg, err := m.stdImporter.Import(importPath); err == nil {
		m.pkgCache[importPath] = pkg
		return pkg, nil
	}
	if pinfo, ok := m.depPkgs[importPath]; ok {
		return m.checkDepPackage(importPath, pinfo)
	}
	return m.stdImporter.Import(importPath)
}

func (m *moduleTypeChecker) checkDepPackage(importPath string, pinfo goListPkg) (*types.Package, error) {
	if pkg, ok := m.pkgCache[importPath]; ok {
		return pkg, nil
	}
	if m.inProgress[importPath] {
		return nil, fmt.Errorf("import cycle involving %s", importPath)
	}
	m.inProgress[importPath] = true
	defer delete(m.inProgress, importPath)

	if len(pinfo.CgoFiles) > 0 {
		return nil, fmt.Errorf(
			"dependency package %s contains active cgo file(s) %v without compiler export data",
			importPath,
			sortedStringsCopy(pinfo.CgoFiles),
		)
	}

	files := make([]*ast.File, 0, len(pinfo.GoFiles))
	for _, name := range pinfo.GoFiles {
		if !isSinglePathComponent(name) {
			return nil, fmt.Errorf("refusing non-local dependency file %q", name)
		}
		p := filepath.Clean(filepath.Join(pinfo.Dir, name))
		src, readErr := readRegularFileNoFollowPath(p)
		if readErr != nil {
			return nil, readErr
		}
		f, parseErr := parser.ParseFile(m.fset, p, src, 0)
		if parseErr != nil {
			return nil, parseErr
		}
		files = append(files, f)
	}
	conf := types.Config{
		Importer: m,
		Error:    func(error) {},
	}
	pkg, err := conf.Check(importPath, m.fset, files, nil)
	if pkg != nil {
		m.pkgCache[importPath] = pkg
		return pkg, nil
	}
	return nil, err
}

func (m *moduleTypeChecker) parseFiles(pkgRelSegs []string, names []string) ([]*ast.File, error) {
	files := make([]*ast.File, 0, len(names))
	for _, name := range names {
		if !isSinglePathComponent(name) {
			m.errors = append(m.errors, fmt.Sprintf("refusing invalid package file name %q", name))
			continue
		}
		modFileSegs := make([]string, 0, len(pkgRelSegs)+1)
		modFileSegs = append(modFileSegs, pkgRelSegs...)
		modFileSegs = append(modFileSegs, name)
		wsRel := joinRelSlash(m.modRelPrefix, strings.Join(modFileSegs, "/"))
		if m.beforeRead != nil {
			m.beforeRead(wsRel)
		}
		src, readErr := m.modRoot.readRegularFile(modFileSegs)
		if readErr != nil {
			m.errors = append(m.errors, fmt.Sprintf("read %s: %v", wsRel, readErr))
			continue
		}
		m.fileLines[wsRel] = strings.Split(string(src), "\n")
		f, parseErr := parser.ParseFile(m.fset, wsRel, src, 0)
		if parseErr != nil {
			m.errors = append(m.errors, parseErr.Error())
			return nil, parseErr
		}
		m.funcSpans[wsRel] = collectFuncSpans(m.fset, f)
		files = append(files, f)
	}
	return files, nil
}

func (m *moduleTypeChecker) checkActivePackage(importPath string, includeTests bool) (*types.Package, error) {
	cacheKey := importPath
	if includeTests {
		cacheKey = importPath + "#with_tests"
	}
	if pkg, ok := m.pkgCache[cacheKey]; ok {
		return pkg, nil
	}
	if m.inProgress[cacheKey] {
		return nil, fmt.Errorf("import cycle involving %s", importPath)
	}
	m.inProgress[cacheKey] = true
	defer delete(m.inProgress, cacheKey)

	pinfo, ok := m.activePkgs[importPath]
	if !ok {
		return nil, fmt.Errorf("package %s not in active build list", importPath)
	}

	if len(pinfo.CgoFiles) > 0 {
		cgoErr := fmt.Errorf(
			"package %s contains active cgo file(s) %v; go/types cannot compiler-verify cgo sources",
			importPath,
			sortedStringsCopy(pinfo.CgoFiles),
		)
		m.errors = append(m.errors, cgoErr.Error())
		return nil, cgoErr
	}

	nonTestFiles, err := m.parseFiles(pinfo.relDirSegs, pinfo.GoFiles)
	if err != nil {
		return nil, err
	}

	conf := types.Config{
		Importer: m,
		Error: func(e error) {
			m.errors = append(m.errors, e.Error())
		},
	}

	// Always check the non-test package first and cache it under `importPath` so sibling
	// packages and external `foo_test` packages resolve to the exact same `types.Object`s.
	var primaryPkg *types.Package
	if len(nonTestFiles) > 0 {
		if existing, ok := m.pkgCache[importPath]; ok {
			primaryPkg = existing
		} else {
			pkg, _ := conf.Check(importPath, m.fset, nonTestFiles, m.info)
			if pkg != nil {
				m.pkgCache[importPath] = pkg
				primaryPkg = pkg
			}
		}
	}

	if includeTests {
		if len(pinfo.TestGoFiles) > 0 {
			internalTests, testErr := m.parseFiles(pinfo.relDirSegs, pinfo.TestGoFiles)
			if testErr == nil {
				combined := make([]*ast.File, 0, len(nonTestFiles)+len(internalTests))
				combined = append(combined, nonTestFiles...)
				combined = append(combined, internalTests...)
				if len(combined) > 0 {
					pkg, _ := conf.Check(importPath, m.fset, combined, m.info)
					if pkg != nil {
						m.pkgCache[cacheKey] = pkg
						if primaryPkg == nil {
							primaryPkg = pkg
						}
					}
				}
			}
		}
		if len(pinfo.XTestGoFiles) > 0 {
			xtests, xerr := m.parseFiles(pinfo.relDirSegs, pinfo.XTestGoFiles)
			if xerr == nil && len(xtests) > 0 {
				_, _ = conf.Check(importPath+"_test", m.fset, xtests, m.info)
			}
		}
	}

	return primaryPkg, nil
}

func resolveGoModuleWithTypes(
	wsRoot *confinedRoot,
	targetRel string,
	targetLine int,
	leaf string,
	beforeRead func(rel string),
) ([]ImpactRef, []string, bool) {
	modRelSegs, modPath := findGoModuleRootInRoot(wsRoot, targetRel)
	modRoot, err := wsRoot.openSubdir(modRelSegs)
	if err != nil {
		return nil, []string{fmt.Sprintf("open Go module root: %v", err)}, false
	}
	defer modRoot.Close()

	wsMetaBefore, wsMetaBeforeErr := wsRoot.statMeta()
	modMetaBefore, modMetaBeforeErr := modRoot.statMeta()

	activePkgs, depPkgs, exports, listErrs := listActiveModulePackages(modRoot, modPath)

	wsMetaAfter, wsMetaAfterErr := wsRoot.statMeta()
	modMetaAfter, modMetaAfterErr := modRoot.statMeta()
	if wsMetaBeforeErr == nil && wsMetaAfterErr == nil && wsMetaBefore != wsMetaAfter {
		listErrs = append(listErrs, "workspace root directory metadata changed during go list (possible concurrent rename/swap)")
	}
	if modMetaBeforeErr == nil && modMetaAfterErr == nil && modMetaBefore != modMetaAfter {
		listErrs = append(listErrs, "Go module root directory metadata changed during go list (possible concurrent rename/swap)")
	}

	// Independently verify `go list`'s active package and file manifest against the retained
	// module descriptor using in-memory build-constraint evaluation, so a concurrent swap
	// during `go list` cannot silently omit callers or tests under `compiler_verified`.
	if len(activePkgs) > 0 {
		tree, treeErr := modRoot.walkGoModuleTree()
		if treeErr != nil {
			listErrs = append(listErrs, fmt.Sprintf("confined module manifest scan failed: %v", treeErr))
		} else {
			expected, evalErrs := evaluateConfinedModuleManifest(tree, buildContextFromGoToolchain(modRoot))
			listErrs = append(listErrs, evalErrs...)
			listErrs = append(listErrs, validateActivePackagesAgainstManifest(activePkgs, expected, modPath)...)
		}
	}

	fset := token.NewFileSet()
	exportImporter := importer.ForCompiler(fset, "gc", func(path string) (io.ReadCloser, error) {
		if exp, ok := exports[path]; ok && exp != "" {
			return os.Open(exp)
		}
		return nil, fmt.Errorf("no export data for %s", path)
	})
	defaultImp := importer.Default()
	combinedStd := &fallbackImporter{primary: exportImporter, fallback: defaultImp}

	checker := &moduleTypeChecker{
		fset:         fset,
		modRoot:      modRoot,
		modRelPrefix: strings.Join(modRelSegs, "/"),
		modPath:      modPath,
		stdImporter:  combinedStd,
		activePkgs:   activePkgs,
		depPkgs:      depPkgs,
		pkgCache:     make(map[string]*types.Package),
		inProgress:   make(map[string]bool),
		fileLines:    make(map[string][]string),
		funcSpans:    make(map[string][]funcSpan),
		info: &types.Info{
			Defs:       make(map[*ast.Ident]types.Object),
			Uses:       make(map[*ast.Ident]types.Object),
			Selections: make(map[*ast.SelectorExpr]*types.Selection),
		},
		errors:     listErrs,
		beforeRead: beforeRead,
	}

	if len(activePkgs) == 0 {
		if len(checker.errors) == 0 {
			checker.errors = append(checker.errors, "go list returned zero active packages in module")
		}
		return nil, dedupStrings(checker.errors), false
	}

	sortedImports := make([]string, 0, len(activePkgs))
	for imp := range activePkgs {
		sortedImports = append(sortedImports, imp)
	}
	sort.Strings(sortedImports)

	// Type-check every active package in the module (honoring active build constraints).
	for _, imp := range sortedImports {
		_, _ = checker.checkActivePackage(imp, true)
	}

	// Collect all matching types.Object definitions at targetRel:targetLine (there may be two
	// equivalent objects if a package was checked both non-test and with internal tests).
	targetObjs := map[types.Object]bool{}
	for ident, obj := range checker.info.Defs {
		if obj == nil || ident.Name != leaf {
			continue
		}
		pos := checker.fset.Position(ident.Pos())
		if pos.Filename == targetRel && pos.Line == targetLine {
			targetObjs[obj] = true
		}
	}
	if len(targetObjs) == 0 {
		for ident, obj := range checker.info.Defs {
			if obj == nil || ident.Name != leaf {
				continue
			}
			pos := checker.fset.Position(ident.Pos())
			if pos.Filename == targetRel {
				targetObjs[obj] = true
			}
		}
	}
	if len(targetObjs) == 0 {
		checker.errors = append(checker.errors, fmt.Sprintf("target symbol %q in %s is not in active Go build configuration", leaf, targetRel))
		return nil, dedupStrings(checker.errors), false
	}

	// Preserve package-load and type-check failures instead of claiming complete compiler_verified coverage.
	if len(checker.errors) > 0 {
		return nil, dedupStrings(checker.errors), false
	}

	// Match references by exact object identity OR identical defining position+name (handles
	// the non-test vs with-internal-tests check of the defining package cleanly).
	type defKey struct {
		file string
		line int
		name string
	}
	targetKeys := map[defKey]bool{}
	for obj := range targetObjs {
		pos := checker.fset.Position(obj.Pos())
		targetKeys[defKey{
			file: pos.Filename,
			line: pos.Line,
			name: obj.Name(),
		}] = true
	}

	matchesTarget := func(obj types.Object) bool {
		if obj == nil {
			return false
		}
		if targetObjs[obj] {
			return true
		}
		pos := checker.fset.Position(obj.Pos())
		return targetKeys[defKey{
			file: pos.Filename,
			line: pos.Line,
			name: obj.Name(),
		}]
	}

	type refKey struct {
		file string
		line int
		col  int
	}
	seen := map[refKey]bool{}
	refs := []ImpactRef{}

	recordUse := func(ident *ast.Ident) {
		pos := checker.fset.Position(ident.Pos())
		rel := pos.Filename
		if rel == targetRel && pos.Line == targetLine {
			return
		}
		rk := refKey{file: rel, line: pos.Line, col: pos.Column}
		if seen[rk] {
			return
		}
		seen[rk] = true

		snip := ""
		if ls, ok := checker.fileLines[rel]; ok && pos.Line >= 1 && pos.Line <= len(ls) {
			snip = strings.TrimSpace(ls[pos.Line-1])
		}
		refs = append(refs, ImpactRef{
			File:            rel,
			Line:            pos.Line,
			Column:          pos.Column,
			EnclosingSymbol: findEnclosingFunc(checker.funcSpans[rel], pos.Line),
			Snippet:         snip,
			IsTest:          strings.HasSuffix(rel, "_test.go"),
			Provenance:      "compiler_verified",
		})
	}

	for ident, obj := range checker.info.Uses {
		if matchesTarget(obj) {
			recordUse(ident)
		}
	}
	for sel, selection := range checker.info.Selections {
		if selection != nil && matchesTarget(selection.Obj()) {
			recordUse(sel.Sel)
		}
	}

	sort.Slice(refs, func(i, j int) bool {
		if refs[i].File != refs[j].File {
			return refs[i].File < refs[j].File
		}
		if refs[i].Line != refs[j].Line {
			return refs[i].Line < refs[j].Line
		}
		return refs[i].Column < refs[j].Column
	})

	return refs, nil, true
}

type fallbackImporter struct {
	primary  types.Importer
	fallback types.Importer
}

func safeImport(imp types.Importer, path string) (pkg *types.Package, err error) {
	if imp == nil {
		return nil, fmt.Errorf("nil importer")
	}
	defer func() {
		if r := recover(); r != nil {
			pkg = nil
			err = fmt.Errorf("importer panic for %s: %v", path, r)
		}
	}()
	return imp.Import(path)
}

func (f *fallbackImporter) Import(path string) (*types.Package, error) {
	if f.primary != nil {
		if pkg, err := safeImport(f.primary, path); err == nil {
			return pkg, nil
		}
	}
	return safeImport(f.fallback, path)
}

func dedupStrings(in []string) []string {
	seen := make(map[string]bool, len(in))
	out := make([]string, 0, len(in))
	for _, s := range in {
		if s == "" || seen[s] {
			continue
		}
		seen[s] = true
		out = append(out, s)
	}
	return out
}

func capWarnings(in []string, maxItems int) []string {
	if len(in) <= maxItems {
		return in
	}
	out := make([]string, 0, maxItems+1)
	out = append(out, in[:maxItems]...)
	out = append(out, fmt.Sprintf("...and %d additional package/type-check warning(s)", len(in)-maxItems))
	return out
}

type funcSpan struct {
	name      string
	startLine int
	endLine   int
}

func collectFuncSpans(fset *token.FileSet, f *ast.File) []funcSpan {
	var spans []funcSpan
	for _, decl := range f.Decls {
		if fn, ok := decl.(*ast.FuncDecl); ok {
			name := fn.Name.Name
			if fn.Recv != nil && len(fn.Recv.List) > 0 {
				if rn := receiverTypeName(fn.Recv.List[0].Type); rn != "" {
					name = rn + "." + name
				}
			}
			spans = append(spans, funcSpan{
				name:      name,
				startLine: fset.Position(fn.Pos()).Line,
				endLine:   fset.Position(fn.End()).Line,
			})
		}
	}
	return spans
}

func findEnclosingFunc(spans []funcSpan, line int) string {
	for _, sp := range spans {
		if line >= sp.startLine && line <= sp.endLine {
			return sp.name
		}
	}
	return ""
}

func scanGoImpactAst(wsRoot *confinedRoot, targetRel string, targetLine int, leaf string, beforeOpen func(rel string)) []ImpactRef {
	fset := token.NewFileSet()
	refs := []ImpactRef{}

	collected, err := wsRoot.collectGoFiles("", true, beforeOpen)
	if err != nil {
		return refs
	}
	for _, gf := range collected.Files {
		rel := gf.RelPath
		src := gf.Content
		lines := strings.Split(string(src), "\n")
		f, parseErr := parser.ParseFile(fset, rel, src, 0)
		if parseErr != nil {
			continue
		}
		spans := collectFuncSpans(fset, f)

		ast.Inspect(f, func(n ast.Node) bool {
			id, ok := n.(*ast.Ident)
			if !ok || id.Name != leaf {
				return true
			}
			pos := fset.Position(id.Pos())
			if rel == targetRel && pos.Line == targetLine {
				return true
			}
			snip := ""
			if pos.Line >= 1 && pos.Line <= len(lines) {
				snip = strings.TrimSpace(lines[pos.Line-1])
			}
			refs = append(refs, ImpactRef{
				File:            rel,
				Line:            pos.Line,
				Column:          pos.Column,
				EnclosingSymbol: findEnclosingFunc(spans, pos.Line),
				Snippet:         snip,
				IsTest:          strings.HasSuffix(rel, "_test.go"),
				Provenance:      "ast_only",
			})
			return true
		})
	}

	sort.Slice(refs, func(i, j int) bool {
		if refs[i].File != refs[j].File {
			return refs[i].File < refs[j].File
		}
		return refs[i].Line < refs[j].Line
	})
	return refs
}
