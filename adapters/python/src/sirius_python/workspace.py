"""Read regular workspace files relative to a retained directory descriptor."""

import os
import stat
from contextlib import ExitStack
from pathlib import Path

SKIP = {
    ".git",
    ".hg",
    ".svn",
    ".sirius-artifacts",
    ".venv",
    "venv",
    "__pycache__",
    "node_modules",
    "target",
}
MAX_FILE_BYTES = 8 * 1024 * 1024
MAX_FILES = 4096
MAX_SCAN_BYTES = 64 * 1024 * 1024
# Clang also needs to observe filenames for optional includes. Bound the
# placeholder tree separately from inputs whose contents we actually read.
MAX_INVENTORY_FILES = 32768
MAX_INVENTORY_PATH_BYTES = 4 * 1024 * 1024
DIR_FLAGS = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW


def segments(path):
    if not isinstance(path, str) or path.startswith("/") or "\\" in path or "\x00" in path:
        raise ValueError(f"invalid workspace-relative path: {path!r}")
    parts = [s for s in path.split("/") if s not in ("", ".")]
    if ".." in parts:
        raise ValueError(f"invalid workspace-relative path: {path!r}")
    return parts


def test_file(rel):
    p = Path(rel)
    return (
        any(part.lower() in {"test", "tests"} for part in p.parts)
        or p.name.startswith("test_")
        or p.stem.endswith(("_test", "_tests"))
    )


def is_virtualenv(fd):
    """Recognize a virtual environment by its contents, whatever its directory is called.

    Require a regular pyvenv.cfg and a real bin/Scripts directory containing an interpreter,
    so neither a stray pyvenv.cfg nor a symlinked bin/ directory can hide callers.
    """
    try:
        if not stat.S_ISREG(os.stat("pyvenv.cfg", dir_fd=fd, follow_symlinks=False).st_mode):
            return False
    except OSError:
        return False
    for subdir, exe in (("bin", "python"), ("Scripts", "python.exe")):
        try:
            sub_fd = os.open(subdir, DIR_FLAGS, dir_fd=fd)
        except OSError:
            continue
        try:
            os.stat(exe, dir_fd=sub_fd, follow_symlinks=False)
            return True
        except OSError:
            continue
        finally:
            os.close(sub_fd)
    return False


def relative_target(rel, target):
    """Resolve a workspace-relative target from a known file's parent, without following links."""
    if target.startswith("/") or "\\" in target:
        return None
    parent = rel.split("/")[:-1]
    parts = []
    for part in target.split("/"):
        if part in ("", "."):
            continue
        if part == "..":
            # Only ascend from the already pinned parent. Never simplify
            # component/.., because component could itself be a link.
            if parts or not parent:
                return None
            parent.pop()
        else:
            parts.append(part)
    return "/".join(parent + parts)


def collect(
    root,
    accepts,
    scope=None,
    *,
    allow_source_free_links=False,
    file_only=False,
    extra_skip=(),
    inventory=None,
    allow_non_input_files=False,
):
    """Return a deterministic {relative path: UTF-8 text} snapshot and scan warnings."""
    files, warnings = {}, []
    links, source_free = [], set()
    skip = SKIP | set(extra_skip) if extra_skip else SKIP
    size = 0
    inventory_bytes = 0

    def read(fd, name, rel):
        nonlocal size
        if not accepts(rel):
            return
        leaf = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=fd)
        with os.fdopen(leaf, "rb") as stream:
            if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
                raise ValueError(f"expected a regular file: {rel}")
            data = stream.read(MAX_FILE_BYTES + 1)
        size += len(data)
        if len(data) > MAX_FILE_BYTES or size > MAX_SCAN_BYTES or len(files) >= MAX_FILES:
            raise ValueError(f"source snapshot limit reached at {rel}")
        files[rel] = data.decode("utf-8")

    def walk(fd, prefix):
        nonlocal inventory_bytes
        clean = True
        for name in sorted(os.listdir(fd)):
            rel = f"{prefix}/{name}" if prefix else name
            if name in skip:
                clean = False
                continue
            try:
                mode = os.stat(name, dir_fd=fd, follow_symlinks=False).st_mode
                if stat.S_ISDIR(mode):
                    child = os.open(name, DIR_FLAGS, dir_fd=fd)
                    try:
                        if is_virtualenv(child) or not walk(child, rel):
                            clean = False
                    finally:
                        os.close(child)
                elif stat.S_ISLNK(mode):
                    clean = False
                    if allow_source_free_links and not accepts(rel):
                        links.append((rel, os.readlink(name, dir_fd=fd)))
                    else:
                        warnings.append(f"skipped symlink: {rel}")
                elif inventory is not None and not accepts(rel):
                    # Preserve existence for Clang's __has_include without reading build artifacts.
                    if not stat.S_ISREG(mode):
                        warnings.append(f"skipped non-regular file: {rel}")
                    else:
                        inventory_bytes += len(os.fsencode(rel))
                        if (
                            len(inventory) >= MAX_INVENTORY_FILES
                            or inventory_bytes > MAX_INVENTORY_PATH_BYTES
                        ):
                            raise ValueError(f"input inventory limit reached at {rel}")
                        inventory.add(rel)
                elif allow_non_input_files and stat.S_ISREG(mode) and not accepts(rel):
                    # Independently inspected a non-input leaf, without opening a link.
                    source_free.add(rel)
                elif accepts(rel):
                    clean = False
                    if not stat.S_ISREG(mode):
                        warnings.append(f"skipped non-regular file: {rel}")
                    else:
                        read(fd, name, rel)
            except (OSError, UnicodeError) as error:
                clean = False
                warnings.append(f"cannot scan {rel}: {error}")
        if clean and allow_source_free_links:
            source_free.add(prefix)
        return clean

    parts = segments(scope or ".")
    with ExitStack() as stack:
        fd = os.open(root, DIR_FLAGS)
        stack.callback(os.close, fd)
        for part in parts[:-1]:
            fd = os.open(part, DIR_FLAGS, dir_fd=fd)
            stack.callback(os.close, fd)
        if parts:
            mode = os.stat(parts[-1], dir_fd=fd, follow_symlinks=False).st_mode
            if stat.S_ISREG(mode):
                read(fd, parts[-1], "/".join(parts))
                return files, warnings
            if file_only:
                raise ValueError(f"expected a regular file: {scope}")
            fd = os.open(parts[-1], DIR_FLAGS, dir_fd=fd)
            stack.callback(os.close, fd)
        walk(fd, "/".join(parts))
    # Only non-input files or directories inspected via their real paths qualify. Opaque
    # subtrees, chained links and directories with any inputs stay unresolved.
    for rel, target in links:
        if relative_target(rel, target) not in source_free:
            warnings.append(f"skipped symlink: {rel}")
    return files, warnings
