//go:build unix

package main

import (
	"bytes"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"sort"
	"strings"
	"sync"
	"syscall"
)

var fchdirMu sync.Mutex

type dirAtOps struct {
	openAt          func(dirfd int, name string, flags int, mode uint32) (int, error)
	fstatAtNoFollow func(dirfd int, name string) (syscall.Stat_t, error)
}

func defaultDirAtOps() dirAtOps {
	return dirAtOps{
		openAt:          openAt,
		fstatAtNoFollow: fstatAtNoFollow,
	}
}

func fchdirDirAtOps() dirAtOps {
	return dirAtOps{
		openAt:          openAtViaFchdir,
		fstatAtNoFollow: fstatAtNoFollowViaFchdir,
	}
}

func closeFdBestEffort(fd int) {
	if fd < 0 {
		return
	}
	if err := syscall.Close(fd); err != nil {
		return
	}
}

func closeFileBestEffort(f *os.File) {
	if f == nil {
		return
	}
	if err := f.Close(); err != nil {
		return
	}
}

// openAtViaFchdir provides descriptor-relative single-component open with O_NOFOLLOW
// using pure Go stdlib syscalls on Unix platforms (such as macOS) where syscall.Openat
// is not exported. All fchdir transitions are serialized by fchdirMu and always restore
// the previous working directory descriptor before returning.
func openAtViaFchdir(dirfd int, name string, flags int, mode uint32) (int, error) {
	if !isSinglePathComponent(name) {
		return -1, syscall.EINVAL
	}
	fchdirMu.Lock()
	defer fchdirMu.Unlock()

	savedFd, err := syscall.Open(".", syscall.O_RDONLY|syscall.O_DIRECTORY|syscall.O_CLOEXEC, 0)
	if err != nil {
		return -1, err
	}
	defer closeFdBestEffort(savedFd)

	if err := syscall.Fchdir(dirfd); err != nil {
		return -1, err
	}
	fd, openErr := syscall.Open(name, flags, mode)
	restoreErr := syscall.Fchdir(savedFd)
	if restoreErr != nil {
		if openErr == nil {
			closeFdBestEffort(fd)
		}
		return -1, restoreErr
	}
	return fd, openErr
}

// fstatAtNoFollowViaFchdir inspects a single child entry beneath dirfd without
// following symlinks or resolving host pathnames.
func fstatAtNoFollowViaFchdir(dirfd int, name string) (syscall.Stat_t, error) {
	if !isSinglePathComponent(name) {
		return syscall.Stat_t{}, syscall.EINVAL
	}
	fchdirMu.Lock()
	defer fchdirMu.Unlock()

	savedFd, err := syscall.Open(".", syscall.O_RDONLY|syscall.O_DIRECTORY|syscall.O_CLOEXEC, 0)
	if err != nil {
		return syscall.Stat_t{}, err
	}
	defer closeFdBestEffort(savedFd)

	if err := syscall.Fchdir(dirfd); err != nil {
		return syscall.Stat_t{}, err
	}
	var st syscall.Stat_t
	statErr := syscall.Lstat(name, &st)
	restoreErr := syscall.Fchdir(savedFd)
	if restoreErr != nil {
		return syscall.Stat_t{}, restoreErr
	}
	return st, statErr
}

type confinedRoot struct {
	fd int
}

func openConfinedRoot(root string) (*confinedRoot, error) {
	fd, err := syscall.Open(root, syscall.O_RDONLY|syscall.O_DIRECTORY|syscall.O_CLOEXEC, 0)
	if err != nil {
		return nil, fmt.Errorf("open workspace root %q: %w", root, err)
	}
	return &confinedRoot{fd: fd}, nil
}

func (r *confinedRoot) Close() {
	if r == nil || r.fd < 0 {
		return
	}
	closeFdBestEffort(r.fd)
	r.fd = -1
}

func (r *confinedRoot) statMeta() (dirMeta, error) {
	var st syscall.Stat_t
	if err := syscall.Fstat(r.fd, &st); err != nil {
		return dirMeta{}, err
	}
	sec, nsec := statCtime(st)
	return dirMeta{
		dev:       uint64(st.Dev),
		ino:       st.Ino,
		ctimeSec:  sec,
		ctimeNsec: nsec,
	}, nil
}

func shouldSkipGoModuleSubdir(name string) bool {
	return strings.HasPrefix(name, ".") || strings.HasPrefix(name, "_") || name == "vendor" || name == "testdata"
}

func walkConfinedModuleDirFd(dirfd int, relPrefix string, ops dirAtOps, tree *confinedModuleTree) error {
	dupFd, err := syscall.Dup(dirfd)
	if err != nil {
		return fmt.Errorf("dup module dir %q: %w", relPrefix, err)
	}
	syscall.CloseOnExec(dupFd)
	dirFile := os.NewFile(uintptr(dupFd), relPrefix)
	if _, err := syscall.Seek(dupFd, 0, io.SeekStart); err != nil {
		closeFileBestEffort(dirFile)
		return fmt.Errorf("seek module dir %q: %w", relPrefix, err)
	}
	names, err := dirFile.Readdirnames(-1)
	closeFileBestEffort(dirFile)
	if err != nil {
		return fmt.Errorf("readdir module dir %q: %w", relPrefix, err)
	}
	sort.Strings(names)

	var dirFiles map[string][]byte
	for _, name := range names {
		if !isSinglePathComponent(name) {
			continue
		}
		entryRel := name
		if relPrefix != "" {
			entryRel = relPrefix + "/" + name
		}
		st, stErr := ops.fstatAtNoFollow(dirfd, name)
		if stErr != nil {
			if errors.Is(stErr, syscall.ENOENT) {
				continue
			}
			return fmt.Errorf("stat module entry %s: %w", entryRel, stErr)
		}
		switch st.Mode & syscall.S_IFMT {
		case syscall.S_IFLNK:
			continue
		case syscall.S_IFDIR:
			if shouldSkipGoModuleSubdir(name) {
				continue
			}
			childFd, openErr := ops.openAt(
				dirfd,
				name,
				syscall.O_RDONLY|syscall.O_DIRECTORY|syscall.O_NOFOLLOW|syscall.O_CLOEXEC,
				0,
			)
			if openErr != nil {
				if errors.Is(openErr, syscall.ELOOP) || errors.Is(openErr, syscall.ENOENT) {
					continue
				}
				return fmt.Errorf("open module subdir %s: %w", entryRel, openErr)
			}
			// Nested subdirectories with their own go.mod are separate Go modules and are not
			// matched by `go list ./...` in the parent module.
			if _, modErr := ops.fstatAtNoFollow(childFd, "go.mod"); modErr == nil {
				closeFdBestEffort(childFd)
				continue
			}
			walkErr := walkConfinedModuleDirFd(childFd, entryRel, ops, tree)
			closeFdBestEffort(childFd)
			if walkErr != nil {
				return walkErr
			}
		case syscall.S_IFREG:
			if !strings.HasSuffix(name, ".go") {
				continue
			}
			data, _, readErr := openRegularFileAtWithOps(dirfd, name, entryRel, ops)
			if readErr != nil {
				return fmt.Errorf("read module file %s: %w", entryRel, readErr)
			}
			if dirFiles == nil {
				dirFiles = make(map[string][]byte)
			}
			dirFiles[name] = data
		}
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
	if err := walkConfinedModuleDirFd(r.fd, "", defaultDirAtOps(), tree); err != nil {
		return nil, err
	}
	return tree, nil
}

func openRelDirFdWithOps(rootFd int, segs []string, ops dirAtOps) (int, error) {
	if len(segs) == 0 {
		dupFd, err := syscall.Dup(rootFd)
		if err != nil {
			return -1, err
		}
		syscall.CloseOnExec(dupFd)
		return dupFd, nil
	}
	curFd := rootFd
	owned := false
	for _, seg := range segs {
		nextFd, err := ops.openAt(
			curFd,
			seg,
			syscall.O_RDONLY|syscall.O_DIRECTORY|syscall.O_NOFOLLOW|syscall.O_CLOEXEC,
			0,
		)
		if owned {
			closeFdBestEffort(curFd)
		}
		if err != nil {
			return -1, err
		}
		curFd = nextFd
		owned = true
	}
	return curFd, nil
}

func (r *confinedRoot) openSubdir(segs []string) (*confinedRoot, error) {
	fd, err := openRelDirFdWithOps(r.fd, segs, defaultDirAtOps())
	if err != nil {
		return nil, err
	}
	return &confinedRoot{fd: fd}, nil
}

func openRegularFileAtWithOps(dirfd int, name, rel string, ops dirAtOps) ([]byte, bool, error) {
	fd, err := ops.openAt(
		dirfd,
		name,
		syscall.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK|syscall.O_CLOEXEC,
		0,
	)
	if err != nil {
		if errors.Is(err, syscall.ELOOP) {
			return nil, true, fmt.Errorf("refusing symlinked workspace file %s", rel)
		}
		return nil, false, err
	}
	f := os.NewFile(uintptr(fd), rel)
	defer closeFileBestEffort(f)

	var st syscall.Stat_t
	if err := syscall.Fstat(fd, &st); err != nil {
		return nil, false, err
	}
	if (st.Mode & syscall.S_IFMT) != syscall.S_IFREG {
		return nil, true, fmt.Errorf("refusing non-regular workspace file %s", rel)
	}
	data, err := io.ReadAll(f)
	if err != nil {
		return nil, false, err
	}
	return data, false, nil
}

func readRegularFileNoFollowPath(path string) ([]byte, error) {
	fd, err := syscall.Open(
		path,
		syscall.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK|syscall.O_CLOEXEC,
		0,
	)
	if err != nil {
		return nil, err
	}
	f := os.NewFile(uintptr(fd), path)
	defer closeFileBestEffort(f)

	var st syscall.Stat_t
	if err := syscall.Fstat(fd, &st); err != nil {
		return nil, err
	}
	if (st.Mode & syscall.S_IFMT) != syscall.S_IFREG {
		return nil, fmt.Errorf("refusing non-regular file %s", path)
	}
	return io.ReadAll(f)
}

func (r *confinedRoot) verifyRegularFile(relPath string) (string, error) {
	segs, err := parseRelScopeSegments(relPath)
	if err != nil {
		return "", err
	}
	if len(segs) == 0 {
		return "", fmt.Errorf("target file %q must point to a regular file inside workspace", relPath)
	}
	ops := defaultDirAtOps()
	parentFd, err := openRelDirFdWithOps(r.fd, segs[:len(segs)-1], ops)
	if err != nil {
		if errors.Is(err, syscall.ELOOP) || errors.Is(err, syscall.ENOTDIR) {
			return "", fmt.Errorf("target file %q escapes workspace via symlink or non-directory", relPath)
		}
		return "", fmt.Errorf("target file %q cannot be resolved inside workspace: %w", relPath, err)
	}
	defer closeFdBestEffort(parentFd)

	leaf := segs[len(segs)-1]
	st, err := ops.fstatAtNoFollow(parentFd, leaf)
	if err != nil {
		return "", fmt.Errorf("target file %q cannot be resolved inside workspace: %w", relPath, err)
	}
	switch st.Mode & syscall.S_IFMT {
	case syscall.S_IFLNK:
		return "", fmt.Errorf("target file %q refuses symlink", relPath)
	case syscall.S_IFREG:
		return strings.Join(segs, "/"), nil
	default:
		return "", fmt.Errorf("target file %q is not a regular file", relPath)
	}
}

func (r *confinedRoot) readRegularFile(relSegs []string) ([]byte, error) {
	if len(relSegs) == 0 {
		return nil, fmt.Errorf("empty relative file path")
	}
	ops := defaultDirAtOps()
	parentFd, err := openRelDirFdWithOps(r.fd, relSegs[:len(relSegs)-1], ops)
	if err != nil {
		return nil, err
	}
	defer closeFdBestEffort(parentFd)

	leaf := relSegs[len(relSegs)-1]
	data, _, readErr := openRegularFileAtWithOps(parentFd, leaf, strings.Join(relSegs, "/"), ops)
	return data, readErr
}

func envWithoutPWD() []string {
	raw := os.Environ()
	out := make([]string, 0, len(raw))
	for _, kv := range raw {
		if strings.HasPrefix(kv, "PWD=") {
			continue
		}
		out = append(out, kv)
	}
	return out
}

// runCommand launches a subprocess whose initial working directory is bound directly
// to r.fd via fchdir(2) (with PWD cleared) rather than passing a mutable host pathname
// in cmd.Dir.
func (r *confinedRoot) runCommand(name string, args ...string) ([]byte, []byte, error) {
	cmd := exec.Command(name, args...)
	cmd.Dir = ""
	cmd.Env = envWithoutPWD()
	var stdout, stderr bytes.Buffer
	cmd.Stdout = &stdout
	cmd.Stderr = &stderr

	fchdirMu.Lock()
	savedFd, saveErr := syscall.Open(".", syscall.O_RDONLY|syscall.O_DIRECTORY|syscall.O_CLOEXEC, 0)
	if saveErr != nil {
		fchdirMu.Unlock()
		return nil, nil, saveErr
	}
	if chErr := syscall.Fchdir(r.fd); chErr != nil {
		closeFdBestEffort(savedFd)
		fchdirMu.Unlock()
		return nil, nil, chErr
	}
	startErr := cmd.Start()
	restoreErr := syscall.Fchdir(savedFd)
	closeFdBestEffort(savedFd)
	fchdirMu.Unlock()

	if startErr != nil {
		return nil, nil, startErr
	}
	if restoreErr != nil {
		if waitErr := cmd.Wait(); waitErr != nil {
			return stdout.Bytes(), stderr.Bytes(), fmt.Errorf("restore cwd after start: %w (cmd wait: %v)", restoreErr, waitErr)
		}
		return stdout.Bytes(), stderr.Bytes(), fmt.Errorf("restore cwd after start: %w", restoreErr)
	}

	waitErr := cmd.Wait()
	return stdout.Bytes(), stderr.Bytes(), waitErr
}

func dirFdContainsGoSource(parentFd int, name string, ops dirAtOps) bool {
	const maxDepth = 8
	budget := 256

	var probe func(dirfd int, depth int) bool
	probe = func(dirfd int, depth int) bool {
		if depth > maxDepth || budget <= 0 {
			return false
		}
		budget--
		dupFd, err := syscall.Dup(dirfd)
		if err != nil {
			return false
		}
		syscall.CloseOnExec(dupFd)
		dirFile := os.NewFile(uintptr(dupFd), "")
		if _, err := syscall.Seek(dupFd, 0, io.SeekStart); err != nil {
			closeFileBestEffort(dirFile)
			return false
		}
		names, err := dirFile.Readdirnames(-1)
		closeFileBestEffort(dirFile)
		if err != nil {
			return false
		}
		var subdirs []string
		for _, n := range names {
			if !isSinglePathComponent(n) {
				continue
			}
			st, stErr := ops.fstatAtNoFollow(dirfd, n)
			if stErr != nil {
				continue
			}
			switch st.Mode & syscall.S_IFMT {
			case syscall.S_IFREG:
				if strings.HasSuffix(n, ".go") {
					return true
				}
			case syscall.S_IFDIR:
				if depth < maxDepth {
					subdirs = append(subdirs, n)
				}
			}
		}
		for _, sub := range subdirs {
			if budget <= 0 {
				break
			}
			subFd, openErr := ops.openAt(
				dirfd,
				sub,
				syscall.O_RDONLY|syscall.O_DIRECTORY|syscall.O_NOFOLLOW|syscall.O_CLOEXEC,
				0,
			)
			if openErr != nil {
				continue
			}
			found := probe(subFd, depth+1)
			closeFdBestEffort(subFd)
			if found {
				return true
			}
		}
		return false
	}

	childFd, err := ops.openAt(
		parentFd,
		name,
		syscall.O_RDONLY|syscall.O_DIRECTORY|syscall.O_NOFOLLOW|syscall.O_CLOEXEC,
		0,
	)
	if err != nil {
		return false
	}
	defer closeFdBestEffort(childFd)
	return probe(childFd, 0)
}

func walkGoDirFdWithOps(
	dirfd int,
	relPrefix string,
	isScopeRoot bool,
	includeTests bool,
	beforeOpen func(rel string),
	ops dirAtOps,
	out *CollectedGoFiles,
) error {
	dupFd, err := syscall.Dup(dirfd)
	if err != nil {
		if isScopeRoot {
			return fmt.Errorf("failed to traverse scope %s: %w", relPrefix, err)
		}
		appendBoundedWarning(&out.Warnings, &out.SuppressedWarnings, fmt.Sprintf("skipped %s: traversal error: %v", relPrefix, err))
		return nil
	}
	syscall.CloseOnExec(dupFd)
	dirFile := os.NewFile(uintptr(dupFd), relPrefix)
	if _, err := syscall.Seek(dupFd, 0, io.SeekStart); err != nil {
		closeFileBestEffort(dirFile)
		if isScopeRoot {
			return fmt.Errorf("failed to traverse scope %s: %w", relPrefix, err)
		}
		appendBoundedWarning(&out.Warnings, &out.SuppressedWarnings, fmt.Sprintf("skipped %s: traversal error: %v", relPrefix, err))
		return nil
	}
	names, err := dirFile.Readdirnames(-1)
	closeFileBestEffort(dirFile)
	if err != nil {
		if isScopeRoot {
			return fmt.Errorf("failed to traverse scope %s: %w", relPrefix, err)
		}
		appendBoundedWarning(&out.Warnings, &out.SuppressedWarnings, fmt.Sprintf("skipped %s: traversal error: %v", relPrefix, err))
		return nil
	}
	sort.Strings(names)

	for _, name := range names {
		if !isSinglePathComponent(name) {
			continue
		}
		entryRel := name
		if relPrefix != "" {
			entryRel = relPrefix + "/" + name
		}
		st, stErr := ops.fstatAtNoFollow(dirfd, name)
		if stErr != nil {
			if !errors.Is(stErr, syscall.ENOENT) {
				appendBoundedWarning(&out.Warnings, &out.SuppressedWarnings, fmt.Sprintf("skipped %s: traversal error: %v", entryRel, stErr))
			}
			continue
		}
		switch st.Mode & syscall.S_IFMT {
		case syscall.S_IFLNK:
			out.SkippedSymlinks = append(out.SkippedSymlinks, entryRel)
			continue
		case syscall.S_IFDIR:
			if shouldSkipWalkDir(name) {
				if shouldProbeExcludedWalkDir(name) && dirFdContainsGoSource(dirfd, name, ops) {
					out.ExcludedDirsWithSources = append(out.ExcludedDirsWithSources, entryRel)
				}
				continue
			}
			childFd, openErr := ops.openAt(
				dirfd,
				name,
				syscall.O_RDONLY|syscall.O_DIRECTORY|syscall.O_NOFOLLOW|syscall.O_CLOEXEC,
				0,
			)
			if openErr != nil {
				if errors.Is(openErr, syscall.ELOOP) {
					appendBoundedWarning(&out.Warnings, &out.SuppressedWarnings, fmt.Sprintf("skipped %s: refused symlinked directory", entryRel))
				} else if !errors.Is(openErr, syscall.ENOENT) {
					appendBoundedWarning(&out.Warnings, &out.SuppressedWarnings, fmt.Sprintf("skipped %s: traversal error: %v", entryRel, openErr))
				}
				continue
			}
			err := walkGoDirFdWithOps(childFd, entryRel, false, includeTests, beforeOpen, ops, out)
			closeFdBestEffort(childFd)
			if err != nil {
				return err
			}
		case syscall.S_IFREG:
			if !strings.HasSuffix(name, ".go") {
				continue
			}
			if !includeTests && strings.HasSuffix(name, "_test.go") {
				continue
			}
			if beforeOpen != nil {
				beforeOpen(entryRel)
			}
			data, refused, readErr := openRegularFileAtWithOps(dirfd, name, entryRel, ops)
			if readErr != nil {
				kind := "read error"
				if refused {
					kind = "read refused"
				}
				appendBoundedWarning(&out.Warnings, &out.SuppressedWarnings, fmt.Sprintf("skipped %s: %s: %v", entryRel, kind, readErr))
				continue
			}
			out.Files = append(out.Files, ConfinedGoFile{
				RelPath: entryRel,
				Content: data,
			})
		}
	}
	return nil
}

func (r *confinedRoot) collectGoFilesWithOps(
	scope string,
	includeTests bool,
	beforeOpen func(rel string),
	ops dirAtOps,
) (CollectedGoFiles, error) {
	segs, err := parseRelScopeSegments(scope)
	if err != nil {
		return CollectedGoFiles{}, err
	}

	var out CollectedGoFiles
	if len(segs) == 0 {
		if err := walkGoDirFdWithOps(r.fd, "", true, includeTests, beforeOpen, ops, &out); err != nil {
			return CollectedGoFiles{}, err
		}
		sort.Slice(out.Files, func(i, j int) bool { return out.Files[i].RelPath < out.Files[j].RelPath })
		return out, nil
	}

	parentFd, err := openRelDirFdWithOps(r.fd, segs[:len(segs)-1], ops)
	if err != nil {
		if errors.Is(err, syscall.ELOOP) || errors.Is(err, syscall.ENOTDIR) {
			return CollectedGoFiles{}, fmt.Errorf("scope path %q escapes workspace via symlink or non-directory", scope)
		}
		return CollectedGoFiles{}, fmt.Errorf("scope path %q cannot be resolved inside workspace: %w", scope, err)
	}
	defer closeFdBestEffort(parentFd)

	leaf := segs[len(segs)-1]
	relPrefix := strings.Join(segs, "/")
	st, stErr := ops.fstatAtNoFollow(parentFd, leaf)
	if stErr != nil {
		return CollectedGoFiles{}, fmt.Errorf("scope path %q cannot be resolved inside workspace: %w", scope, stErr)
	}
	switch st.Mode & syscall.S_IFMT {
	case syscall.S_IFLNK:
		return CollectedGoFiles{}, fmt.Errorf("scope path %q refuses symlink", scope)
	case syscall.S_IFDIR:
		scopeFd, openErr := ops.openAt(
			parentFd,
			leaf,
			syscall.O_RDONLY|syscall.O_DIRECTORY|syscall.O_NOFOLLOW|syscall.O_CLOEXEC,
			0,
		)
		if openErr != nil {
			return CollectedGoFiles{}, fmt.Errorf("failed to traverse scope %q: %w", scope, openErr)
		}
		defer closeFdBestEffort(scopeFd)
		if err := walkGoDirFdWithOps(scopeFd, relPrefix, true, includeTests, beforeOpen, ops, &out); err != nil {
			return CollectedGoFiles{}, err
		}
		sort.Slice(out.Files, func(i, j int) bool { return out.Files[i].RelPath < out.Files[j].RelPath })
		return out, nil
	case syscall.S_IFREG:
		out.ExplicitFile = true
		if strings.HasSuffix(leaf, ".go") {
			if beforeOpen != nil {
				beforeOpen(relPrefix)
			}
			data, _, readErr := openRegularFileAtWithOps(parentFd, leaf, relPrefix, ops)
			if readErr != nil {
				return CollectedGoFiles{}, fmt.Errorf("failed to read %s: %w", relPrefix, readErr)
			}
			out.Files = append(out.Files, ConfinedGoFile{
				RelPath: relPrefix,
				Content: data,
			})
		}
		return out, nil
	default:
		return CollectedGoFiles{}, fmt.Errorf("scope path %q is not a regular file or directory", scope)
	}
}

func (r *confinedRoot) collectGoFiles(scope string, includeTests bool, beforeOpen func(rel string)) (CollectedGoFiles, error) {
	return r.collectGoFilesWithOps(scope, includeTests, beforeOpen, defaultDirAtOps())
}

func collectConfinedGoFiles(root, scope string, includeTests bool, beforeOpen func(rel string)) (CollectedGoFiles, error) {
	cr, err := openConfinedRoot(root)
	if err != nil {
		return CollectedGoFiles{}, err
	}
	defer cr.Close()
	return cr.collectGoFiles(scope, includeTests, beforeOpen)
}
