package main

import (
	"fmt"
	"path/filepath"
	"strings"
)

type ConfinedGoFile struct {
	RelPath string
	Content []byte
}

type CollectedGoFiles struct {
	ExplicitFile            bool
	Files                   []ConfinedGoFile
	Warnings                []string
	SuppressedWarnings      int
	SkippedSymlinks         []string
	ExcludedDirsWithSources []string
}

type dirMeta struct {
	dev       uint64
	ino       uint64
	ctimeSec  int64
	ctimeNsec int64
}

type confinedModuleTree struct {
	// dirs maps module-relative POSIX dir path ("" for module root, "pkg/app", etc.)
	// to a map of regular `.go` filename -> file bytes read strictly from the retained descriptor.
	dirs map[string]map[string][]byte
}

func isSinglePathComponent(name string) bool {
	if name == "" || name == "." || name == ".." {
		return false
	}
	return !strings.ContainsAny(name, "/\\\x00")
}

func parseRelScopeSegments(scope string) ([]string, error) {
	trimmed := strings.TrimSpace(scope)
	if trimmed == "" || trimmed == "." {
		return nil, nil
	}
	if filepath.IsAbs(trimmed) || strings.HasPrefix(trimmed, "/") || strings.HasPrefix(trimmed, "\\") {
		return nil, fmt.Errorf("scope path %q must be relative to workspace root", scope)
	}
	norm := strings.ReplaceAll(trimmed, "\\", "/")
	var segs []string
	for _, seg := range strings.Split(norm, "/") {
		if seg == "" || seg == "." {
			continue
		}
		if seg == ".." {
			return nil, fmt.Errorf("scope path %q must not contain parent-directory traversal", scope)
		}
		if strings.ContainsRune(seg, '\x00') {
			return nil, fmt.Errorf("scope path %q contains NUL byte", scope)
		}
		segs = append(segs, seg)
	}
	return segs, nil
}

func shouldSkipWalkDir(name string) bool {
	return strings.HasPrefix(name, ".") || name == "vendor" || name == "target" || name == "node_modules"
}

func shouldProbeExcludedWalkDir(name string) bool {
	return name != ".git" && name != ".sirius-artifacts" && name != "target"
}

func pathHasVendorSegment(rel string) bool {
	for _, seg := range strings.Split(strings.ReplaceAll(rel, "\\", "/"), "/") {
		if seg == "vendor" {
			return true
		}
	}
	return false
}

func joinRelSlash(parts ...string) string {
	var clean []string
	for _, p := range parts {
		p = strings.Trim(strings.ReplaceAll(p, "\\", "/"), "/")
		if p == "" || p == "." {
			continue
		}
		clean = append(clean, p)
	}
	return strings.Join(clean, "/")
}
