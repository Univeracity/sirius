//go:build !unix

package main

import (
	"bytes"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
	"strings"
)

type confinedRoot struct {
	path string
}

func openConfinedRoot(root string) (*confinedRoot, error) {
	abs, err := filepath.Abs(root)
	if err != nil {
		return nil, fmt.Errorf("resolve workspace root: %w", err)
	}
	if ev, err := filepath.EvalSymlinks(abs); err == nil {
		abs = ev
	}
	return &confinedRoot{path: abs}, nil
}

func (r *confinedRoot) Close() {}

func (r *confinedRoot) statMeta() (dirMeta, error) {
	return dirMeta{}, nil
}

func walkConfinedModuleDirNonUnix(dir, relPrefix string, tree *confinedModuleTree) error {
	entries, err := os.ReadDir(dir)
	if err != nil {
		return fmt.Errorf("readdir module dir %q: %w", relPrefix, err)
	}
	sort.Slice(entries, func(i, j int) bool { return entries[i].Name() < entries[j].Name() })
	var dirFiles map[string][]byte
	for _, entry := range entries {
		name := entry.Name()
		if !isSinglePathComponent(name) {
			continue
		}
		entryRel := name
		if relPrefix != "" {
			entryRel = relPrefix + "/" + name
		}
		full := filepath.Join(dir, name)
		linfo, lerr := os.Lstat(full)
		if lerr != nil {
			if errors.Is(lerr, os.ErrNotExist) {
				continue
			}
			return fmt.Errorf("stat module entry %s: %w", entryRel, lerr)
		}
		if linfo.Mode()&os.ModeSymlink != 0 {
			continue
		}
		if linfo.IsDir() {
			if strings.HasPrefix(name, ".") || strings.HasPrefix(name, "_") || name == "vendor" || name == "testdata" {
				continue
			}
			if _, modErr := os.Lstat(filepath.Join(full, "go.mod")); modErr == nil {
				continue
			}
			if err := walkConfinedModuleDirNonUnix(full, entryRel, tree); err != nil {
				return err
			}
			continue
		}
		if !linfo.Mode().IsRegular() || !strings.HasSuffix(name, ".go") {
			continue
		}
		data, readErr := readRegularFileNoFollowPath(full)
		if readErr != nil {
			return fmt.Errorf("read module file %s: %w", entryRel, readErr)
		}
		if dirFiles == nil {
			dirFiles = make(map[string][]byte)
		}
		dirFiles[name] = data
	}
	if len(dirFiles) > 0 {
		tree.dirs[relPrefix] = dirFiles
	}
	return nil
}

func (r *confinedRoot) walkGoModuleTree() (*confinedModuleTree, error) {
	tree := &confinedModuleTree{
		dirs: make(map[string]map[string][]byte),
	}
	if err := walkConfinedModuleDirNonUnix(r.path, "", tree); err != nil {
		return nil, err
	}
	return tree, nil
}

func (r *confinedRoot) openSubdir(segs []string) (*confinedRoot, error) {
	cur := r.path
	for _, seg := range segs {
		cur = filepath.Join(cur, seg)
		linfo, err := os.Lstat(cur)
		if err != nil {
			return nil, err
		}
		if linfo.Mode()&os.ModeSymlink != 0 || !linfo.IsDir() {
			return nil, fmt.Errorf("refusing symlink or non-directory %s", seg)
		}
	}
	return &confinedRoot{path: cur}, nil
}

func readRegularFileNoFollowPath(path string) ([]byte, error) {
	linfo, err := os.Lstat(path)
	if err != nil {
		return nil, err
	}
	if linfo.Mode()&os.ModeSymlink != 0 || !linfo.Mode().IsRegular() {
		return nil, fmt.Errorf("refusing non-regular or symlinked file %s", path)
	}
	return os.ReadFile(path)
}

func (r *confinedRoot) verifyRegularFile(relPath string) (string, error) {
	segs, err := parseRelScopeSegments(relPath)
	if err != nil {
		return "", err
	}
	if len(segs) == 0 {
		return "", fmt.Errorf("target file %q must point to a regular file inside workspace", relPath)
	}
	cur := r.path
	for _, seg := range segs {
		cur = filepath.Join(cur, seg)
		linfo, lerr := os.Lstat(cur)
		if lerr != nil {
			return "", fmt.Errorf("target file %q cannot be resolved inside workspace: %w", relPath, lerr)
		}
		if linfo.Mode()&os.ModeSymlink != 0 {
			return "", fmt.Errorf("target file %q refuses symlink", relPath)
		}
	}
	info, err := os.Lstat(cur)
	if err != nil || !info.Mode().IsRegular() {
		return "", fmt.Errorf("target file %q is not a regular file", relPath)
	}
	return strings.Join(segs, "/"), nil
}

func (r *confinedRoot) readRegularFile(relSegs []string) ([]byte, error) {
	if len(relSegs) == 0 {
		return nil, fmt.Errorf("empty relative file path")
	}
	parent, err := r.openSubdir(relSegs[:len(relSegs)-1])
	if err != nil {
		return nil, err
	}
	return readRegularFileNoFollowPath(filepath.Join(parent.path, relSegs[len(relSegs)-1]))
}

func (r *confinedRoot) runCommand(name string, args ...string) ([]byte, []byte, error) {
	cmd := exec.Command(name, args...)
	cmd.Dir = r.path
	var stdout, stderr bytes.Buffer
	cmd.Stdout = &stdout
	cmd.Stderr = &stderr
	err := cmd.Run()
	return stdout.Bytes(), stderr.Bytes(), err
}

func walkGoDirNonUnix(
	dir string,
	relPrefix string,
	isScopeRoot bool,
	includeTests bool,
	beforeOpen func(rel string),
	out *CollectedGoFiles,
) error {
	entries, err := os.ReadDir(dir)
	if err != nil {
		if isScopeRoot {
			return fmt.Errorf("failed to traverse scope %s: %w", relPrefix, err)
		}
		appendBoundedWarning(&out.Warnings, &out.SuppressedWarnings, fmt.Sprintf("skipped %s: traversal error: %v", relPrefix, err))
		return nil
	}
	sort.Slice(entries, func(i, j int) bool { return entries[i].Name() < entries[j].Name() })
	for _, entry := range entries {
		name := entry.Name()
		if !isSinglePathComponent(name) {
			continue
		}
		entryRel := name
		if relPrefix != "" {
			entryRel = relPrefix + "/" + name
		}
		full := filepath.Join(dir, name)
		linfo, lerr := os.Lstat(full)
		if lerr != nil {
			if !errors.Is(lerr, os.ErrNotExist) {
				appendBoundedWarning(&out.Warnings, &out.SuppressedWarnings, fmt.Sprintf("skipped %s: traversal error: %v", entryRel, lerr))
			}
			continue
		}
		if linfo.Mode()&os.ModeSymlink != 0 {
			out.SkippedSymlinks = append(out.SkippedSymlinks, entryRel)
			continue
		}
		if linfo.IsDir() {
			if shouldSkipWalkDir(name) {
				if shouldProbeExcludedWalkDir(name) && nonUnixDirContainsGoSource(full) {
					out.ExcludedDirsWithSources = append(out.ExcludedDirsWithSources, entryRel)
				}
				continue
			}
			if err := walkGoDirNonUnix(full, entryRel, false, includeTests, beforeOpen, out); err != nil {
				return err
			}
			continue
		}
		if !linfo.Mode().IsRegular() || !strings.HasSuffix(name, ".go") {
			continue
		}
		if !includeTests && strings.HasSuffix(name, "_test.go") {
			continue
		}
		if beforeOpen != nil {
			beforeOpen(entryRel)
		}
		data, readErr := readRegularFileNoFollowPath(full)
		if readErr != nil {
			appendBoundedWarning(&out.Warnings, &out.SuppressedWarnings, fmt.Sprintf("skipped %s: read error: %v", entryRel, readErr))
			continue
		}
		out.Files = append(out.Files, ConfinedGoFile{RelPath: entryRel, Content: data})
	}
	return nil
}

func nonUnixDirContainsGoSource(dir string) bool {
	const maxDepth = 8
	budget := 256

	var probe func(d string, depth int) bool
	probe = func(d string, depth int) bool {
		if depth > maxDepth || budget <= 0 {
			return false
		}
		budget--
		entries, err := os.ReadDir(d)
		if err != nil {
			return false
		}
		var subdirs []string
		for _, e := range entries {
			name := e.Name()
			if !isSinglePathComponent(name) {
				continue
			}
			full := filepath.Join(d, name)
			info, err := os.Lstat(full)
			if err != nil || info.Mode()&os.ModeSymlink != 0 {
				continue
			}
			if info.Mode().IsRegular() && strings.HasSuffix(name, ".go") {
				return true
			}
			if info.IsDir() && depth < maxDepth {
				subdirs = append(subdirs, full)
			}
		}
		for _, sub := range subdirs {
			if budget <= 0 {
				break
			}
			if probe(sub, depth+1) {
				return true
			}
		}
		return false
	}

	return probe(dir, 0)
}

func (r *confinedRoot) collectGoFiles(scope string, includeTests bool, beforeOpen func(rel string)) (CollectedGoFiles, error) {
	segs, err := parseRelScopeSegments(scope)
	if err != nil {
		return CollectedGoFiles{}, err
	}
	cur := r.path
	for _, seg := range segs {
		cur = filepath.Join(cur, seg)
		linfo, lerr := os.Lstat(cur)
		if lerr != nil {
			return CollectedGoFiles{}, fmt.Errorf("scope path %q cannot be resolved inside workspace: %w", scope, lerr)
		}
		if linfo.Mode()&os.ModeSymlink != 0 {
			return CollectedGoFiles{}, fmt.Errorf("scope path %q refuses symlink", scope)
		}
	}
	var out CollectedGoFiles
	relPrefix := strings.Join(segs, "/")
	info, err := os.Lstat(cur)
	if err != nil {
		return CollectedGoFiles{}, fmt.Errorf("scope path %q cannot be resolved inside workspace: %w", scope, err)
	}
	if info.IsDir() {
		if err := walkGoDirNonUnix(cur, relPrefix, true, includeTests, beforeOpen, &out); err != nil {
			return CollectedGoFiles{}, err
		}
		sort.Slice(out.Files, func(i, j int) bool { return out.Files[i].RelPath < out.Files[j].RelPath })
		return out, nil
	}
	if info.Mode().IsRegular() {
		out.ExplicitFile = true
		if strings.HasSuffix(relPrefix, ".go") {
			if beforeOpen != nil {
				beforeOpen(relPrefix)
			}
			data, readErr := readRegularFileNoFollowPath(cur)
			if readErr != nil {
				return CollectedGoFiles{}, fmt.Errorf("failed to read %s: %w", relPrefix, readErr)
			}
			out.Files = append(out.Files, ConfinedGoFile{RelPath: relPrefix, Content: data})
		}
		return out, nil
	}
	return CollectedGoFiles{}, fmt.Errorf("scope path %q is not a regular file or directory", scope)
}

func collectConfinedGoFiles(root, scope string, includeTests bool, beforeOpen func(rel string)) (CollectedGoFiles, error) {
	cr, err := openConfinedRoot(root)
	if err != nil {
		return CollectedGoFiles{}, err
	}
	defer cr.Close()
	return cr.collectGoFiles(scope, includeTests, beforeOpen)
}
