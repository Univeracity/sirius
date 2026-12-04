use crate::root::WorkspaceRoot;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::Command;

#[derive(Clone, Copy)]
enum GitExecTarget<'a> {
    Path(&'a Path),
    Workspace(&'a WorkspaceRoot),
}

impl<'a> GitExecTarget<'a> {
    fn git_cmd(self) -> Result<Command, String> {
        let mut cmd = Command::new("git");
        match self {
            Self::Path(p) => {
                cmd.current_dir(p);
            }
            Self::Workspace(ws) => {
                ws.prepare_command(&mut cmd)?;
            }
        }
        Ok(cmd)
    }

    fn verify(self) -> Result<(), String> {
        match self {
            Self::Path(_) => Ok(()),
            Self::Workspace(ws) => ws.verify_unchanged(),
        }
    }
}

/// Structured diff summary relative to a base commit, immune to user Git diff config and path quoting.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitDiffSummary {
    /// Resolved base commit SHA used for this diff.
    pub base_sha: String,
    /// Workspace-relative POSIX paths of all non-deleted files changed or untracked in this diff.
    pub changed_files: BTreeSet<String>,
    /// Workspace-relative POSIX file path -> 1-based line numbers added relative to base.
    pub added_lines: BTreeMap<String, BTreeSet<usize>>,
    /// Workspace-relative paths of symlinks (mode `120000` or untracked symlink) changed in diff.
    pub changed_symlinks: BTreeSet<String>,
    /// Workspace-relative paths of git submodules (mode `160000`) changed in diff.
    pub changed_submodules: BTreeSet<String>,
}

fn parse_nul_paths(bytes: &[u8]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for part in bytes.split(|&b| b == 0) {
        if part.is_empty() {
            continue;
        }
        let s = std::str::from_utf8(part).map_err(|_| {
            "git reported a non-UTF-8 workspace path that cannot be safely mapped".to_string()
        })?;
        #[cfg(windows)]
        let norm = s.replace('\\', "/");
        #[cfg(not(windows))]
        let norm = s.to_string();
        if !norm.is_empty() {
            out.push(norm);
        }
    }
    Ok(out)
}

#[derive(Debug, Clone)]
struct RawDiffEntry {
    old_mode: String,
    new_mode: String,
    old_oid: String,
    new_oid: String,
    status: String,
    path: String,
}

fn parse_git_raw_z(bytes: &[u8]) -> Result<Vec<RawDiffEntry>, String> {
    let mut entries = Vec::new();
    let mut parts = bytes.split(|&b| b == 0);
    while let Some(meta_bytes) = parts.next() {
        if meta_bytes.is_empty() {
            continue;
        }
        let meta = std::str::from_utf8(meta_bytes)
            .map_err(|_| "git diff --raw -z emitted non-UTF-8 metadata".to_string())?;
        let Some(rest) = meta.strip_prefix(':') else {
            return Err(format!(
                "unexpected git diff --raw -z record header: {meta:?}"
            ));
        };
        let mut fields = rest.split_whitespace();
        let (Some(old_mode), Some(new_mode), Some(old_oid), Some(new_oid), Some(status)) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
        ) else {
            return Err(format!("malformed git diff --raw -z record: {meta:?}"));
        };
        let Some(path_bytes) = parts.next() else {
            return Err(format!(
                "truncated git diff --raw -z record missing path for {meta:?}"
            ));
        };
        let path_str = std::str::from_utf8(path_bytes)
            .map_err(|_| "git diff --raw -z reported a non-UTF-8 path".to_string())?;
        #[cfg(windows)]
        let path = path_str.replace('\\', "/");
        #[cfg(not(windows))]
        let path = path_str.to_string();
        entries.push(RawDiffEntry {
            old_mode: old_mode.to_string(),
            new_mode: new_mode.to_string(),
            old_oid: old_oid.to_string(),
            new_oid: new_oid.to_string(),
            status: status.to_string(),
            path,
        });
    }
    Ok(entries)
}

fn unquote_git_c_path(quoted: &str) -> Result<String, String> {
    let bytes = quoted.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'"' || bytes[bytes.len() - 1] != b'"' {
        return Err(format!("malformed C-quoted git path: {quoted:?}"));
    }
    let inner = &bytes[1..bytes.len() - 1];
    let mut out = Vec::with_capacity(inner.len());
    let mut i = 0;
    while i < inner.len() {
        if inner[i] != b'\\' {
            out.push(inner[i]);
            i += 1;
            continue;
        }
        i += 1;
        if i >= inner.len() {
            return Err(format!("dangling escape in git path: {quoted:?}"));
        }
        match inner[i] {
            b'"' => {
                out.push(b'"');
                i += 1;
            }
            b'\\' => {
                out.push(b'\\');
                i += 1;
            }
            b'a' => {
                out.push(0x07);
                i += 1;
            }
            b'b' => {
                out.push(0x08);
                i += 1;
            }
            b'f' => {
                out.push(0x0c);
                i += 1;
            }
            b'n' => {
                out.push(b'\n');
                i += 1;
            }
            b'r' => {
                out.push(b'\r');
                i += 1;
            }
            b't' => {
                out.push(b'\t');
                i += 1;
            }
            b'v' => {
                out.push(0x0b);
                i += 1;
            }
            b'0'..=b'7' => {
                if i + 2 >= inner.len()
                    || !matches!(inner[i + 1], b'0'..=b'7')
                    || !matches!(inner[i + 2], b'0'..=b'7')
                {
                    return Err(format!("invalid octal escape in git path: {quoted:?}"));
                }
                let val = ((inner[i] - b'0') as u16) * 64
                    + ((inner[i + 1] - b'0') as u16) * 8
                    + ((inner[i + 2] - b'0') as u16);
                if val > 255 {
                    return Err(format!(
                        "octal escape out of byte range in git path: {quoted:?}"
                    ));
                }
                out.push(val as u8);
                i += 3;
            }
            other => {
                return Err(format!(
                    "unsupported escape \\{} in git path: {quoted:?}",
                    other as char
                ));
            }
        }
    }
    String::from_utf8(out).map_err(|_| format!("non-UTF-8 bytes in git path: {quoted:?}"))
}

fn parse_diff_plus_path(rest: &str) -> Result<Option<String>, String> {
    let trimmed = rest.trim_end_matches('\r');
    if trimmed == "/dev/null" {
        return Ok(None);
    }
    // Strip optional trailing tab separator that git appends when a path contains spaces.
    let without_tab = trimmed.strip_suffix('\t').unwrap_or(trimmed);
    let raw_path = if without_tab.starts_with('"') {
        unquote_git_c_path(without_tab)?
    } else {
        without_tab.to_string()
    };
    let Some(rel) = raw_path.strip_prefix("b/") else {
        return Err(format!(
            "unexpected git diff destination path without 'b/' prefix: {raw_path:?}"
        ));
    };
    if rel.is_empty() {
        return Err("empty git diff destination path".to_string());
    }
    #[cfg(windows)]
    let norm = rel.replace('\\', "/");
    #[cfg(not(windows))]
    let norm = rel.to_string();
    Ok(Some(norm))
}

/// Returns workspace-relative POSIX paths of modified (vs HEAD) and untracked files.
/// Fails closed if `root` is not a valid Git worktree or if Git commands fail.
/// Explicitly handles an unborn HEAD (0 commits) by returning all tracked and untracked files.
pub fn git_changed_files(root: &Path) -> Result<Vec<String>, String> {
    git_changed_files_inner(GitExecTarget::Path(root))
}

/// Descriptor-bound variant of [`git_changed_files`] executing `git` via the workspace's
/// retained root handle.
pub fn git_changed_files_for_workspace(ws: &WorkspaceRoot) -> Result<Vec<String>, String> {
    git_changed_files_inner(GitExecTarget::Workspace(ws))
}

fn git_changed_files_inner(target: GitExecTarget<'_>) -> Result<Vec<String>, String> {
    let wt = target
        .git_cmd()?
        .args(["rev-parse", "--is-inside-work-tree"])
        .output()
        .map_err(|e| format!("failed to run git rev-parse --is-inside-work-tree: {e}"))?;
    if !wt.status.success() || String::from_utf8_lossy(&wt.stdout).trim() != "true" {
        let stderr = String::from_utf8_lossy(&wt.stderr);
        return Err(format!(
            "not inside a valid Git worktree: {}",
            stderr.trim()
        ));
    }

    let mut files = BTreeSet::new();

    match resolve_git_commit_ref_inner(target, "HEAD") {
        Ok(head_sha) => {
            let diff_out = target
                .git_cmd()?
                .args([
                    "-c",
                    "core.quotePath=false",
                    "diff",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-renames",
                    "--name-only",
                    "-z",
                    &head_sha,
                    "--",
                ])
                .output()
                .map_err(|e| format!("failed to run git diff --name-only: {e}"))?;
            if !diff_out.status.success() {
                let stderr = String::from_utf8_lossy(&diff_out.stderr);
                return Err(format!("git diff --name-only failed: {}", stderr.trim()));
            }
            for norm in parse_nul_paths(&diff_out.stdout)? {
                files.insert(norm);
            }

            let untracked = target
                .git_cmd()?
                .args([
                    "-c",
                    "core.quotePath=false",
                    "ls-files",
                    "--others",
                    "--exclude-standard",
                    "-z",
                ])
                .output()
                .map_err(|e| format!("failed to run git ls-files: {e}"))?;
            if !untracked.status.success() {
                let stderr = String::from_utf8_lossy(&untracked.stderr);
                return Err(format!("git ls-files failed: {}", stderr.trim()));
            }
            for norm in parse_nul_paths(&untracked.stdout)? {
                files.insert(norm);
            }
        }
        Err(_) => {
            // Distinguish unborn HEAD (fresh repo with 0 commits) from a broken repo.
            let sym = target
                .git_cmd()?
                .args(["symbolic-ref", "--quiet", "HEAD"])
                .output()
                .map_err(|e| format!("failed to inspect HEAD: {e}"))?;
            if !sym.status.success() {
                return Err(
                    "Git HEAD is invalid or detached without a resolvable commit".to_string(),
                );
            }
            let all_files = target
                .git_cmd()?
                .args([
                    "-c",
                    "core.quotePath=false",
                    "ls-files",
                    "--cached",
                    "--others",
                    "--exclude-standard",
                    "-z",
                ])
                .output()
                .map_err(|e| format!("failed to run git ls-files on unborn HEAD: {e}"))?;
            if !all_files.status.success() {
                let stderr = String::from_utf8_lossy(&all_files.stderr);
                return Err(format!(
                    "git ls-files failed on unborn HEAD: {}",
                    stderr.trim()
                ));
            }
            for norm in parse_nul_paths(&all_files.stdout)? {
                files.insert(norm);
            }
        }
    }

    Ok(files.into_iter().collect())
}

/// Returns a map of workspace-relative POSIX file paths -> 1-based line numbers added relative to HEAD.
/// Includes both tracked modifications (`git diff -U0 HEAD`) and untracked `.rs`/`.go` files.
pub fn git_added_lines(root: &Path) -> Result<BTreeMap<String, BTreeSet<usize>>, String> {
    git_added_lines_since(root, None)
}

/// Validates and resolves a Git ref to a concrete commit SHA without allowing option injection.
pub fn resolve_git_commit_ref(root: &Path, raw_ref: &str) -> Result<String, String> {
    resolve_git_commit_ref_inner(GitExecTarget::Path(root), raw_ref)
}

fn resolve_git_commit_ref_inner(
    target: GitExecTarget<'_>,
    raw_ref: &str,
) -> Result<String, String> {
    let trimmed = raw_ref.trim();
    if trimmed.is_empty() {
        return Err("invalid git ref: ref must not be empty".to_string());
    }
    if trimmed.starts_with('-') {
        return Err(format!(
            "invalid git ref {trimmed:?}: ref must not start with '-'"
        ));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(format!(
            "invalid git ref {trimmed:?}: ref must not contain control characters"
        ));
    }

    let rev_spec = format!("{trimmed}^{{commit}}");
    let out = target
        .git_cmd()?
        .args(["rev-parse", "--verify", "--end-of-options", &rev_spec])
        .output()
        .map_err(|e| format!("failed to run git rev-parse {trimmed}: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("invalid git ref {trimmed:?}: {}", stderr.trim()));
    }

    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if sha.len() < 7 || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!(
            "git rev-parse returned unexpected commit id {sha:?} for {trimmed:?}"
        ));
    }
    Ok(sha)
}

/// Returns a map of workspace-relative POSIX file paths -> 1-based line numbers added relative to `base_ref`
/// (or `HEAD` when `None`), including untracked source/config/symlink files.
pub fn git_added_lines_since(
    root: &Path,
    base_ref: Option<&str>,
) -> Result<BTreeMap<String, BTreeSet<usize>>, String> {
    Ok(git_diff_summary_since_inner(GitExecTarget::Path(root), base_ref, &[])?.added_lines)
}

/// Descriptor-bound variant of [`git_added_lines_since`] executing `git` via the workspace's
/// retained root handle.
pub fn git_added_lines_since_for_workspace(
    ws: &WorkspaceRoot,
    base_ref: Option<&str>,
) -> Result<BTreeMap<String, BTreeSet<usize>>, String> {
    Ok(git_diff_summary_since_inner(GitExecTarget::Workspace(ws), base_ref, &[])?.added_lines)
}

/// Descriptor-bound structured diff summary including added lines, changed symlinks, and changed
/// git submodules, hardened against user Git config (`diff.noprefix`, `diff.mnemonicPrefix`,
/// `core.quotePath`) and C-quoted filenames.
pub fn git_diff_summary_since_for_workspace(
    ws: &WorkspaceRoot,
    base_ref: Option<&str>,
) -> Result<GitDiffSummary, String> {
    git_diff_summary_since_inner(GitExecTarget::Workspace(ws), base_ref, &[])
}

/// Like [`git_diff_summary_since_for_workspace`], also treating files matching `extra_extensions`
/// (e.g. external adapter `detect_extensions` such as `[".py"]`) as relevant source files for
/// untracked-file inclusion and binary-diff fallbacks.
pub fn git_diff_summary_since_for_workspace_with_extensions(
    ws: &WorkspaceRoot,
    base_ref: Option<&str>,
    extra_extensions: &[String],
) -> Result<GitDiffSummary, String> {
    git_diff_summary_since_inner(GitExecTarget::Workspace(ws), base_ref, extra_extensions)
}

/// Reads a workspace-relative file's contents at `commit_sha` via `git cat-file`, returning
/// `Ok(None)` if the path did not exist at that commit.
pub fn git_show_file_at_commit_for_workspace(
    ws: &WorkspaceRoot,
    commit_sha: &str,
    rel_path: &str,
) -> Result<Option<String>, String> {
    if commit_sha.len() < 7 || !commit_sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("invalid commit SHA {commit_sha:?}"));
    }
    if rel_path.contains('\0') {
        return Err("invalid NUL byte in git object path".to_string());
    }
    let spec = format!("{commit_sha}:{rel_path}");
    let target = GitExecTarget::Workspace(ws);
    let exists = target
        .git_cmd()?
        .args(["cat-file", "-e", &spec])
        .output()
        .map_err(|e| format!("failed to run git cat-file -e: {e}"))?;
    if !exists.status.success() {
        return Ok(None);
    }
    let blob = target
        .git_cmd()?
        .args(["cat-file", "blob", &spec])
        .output()
        .map_err(|e| format!("failed to run git cat-file blob: {e}"))?;
    if !blob.status.success() {
        return Ok(None);
    }
    Ok(Some(String::from_utf8_lossy(&blob.stdout).to_string()))
}

fn is_relevant_diff_file(rel: &str, extra_extensions: &[String]) -> bool {
    if rel.ends_with(".rs")
        || rel.ends_with(".go")
        || rel.ends_with(".s")
        || rel.ends_with(".S")
        || rel == "Cargo.toml"
        || rel.ends_with("/Cargo.toml")
        || rel == "go.mod"
        || rel.ends_with("/go.mod")
        || rel == "go.work"
        || rel.ends_with("/go.work")
        || rel == "go.work.sum"
        || rel.ends_with("/go.work.sum")
        || rel == ".gitattributes"
        || rel.ends_with("/.gitattributes")
        || rel == ".cargo/config"
        || rel.ends_with("/.cargo/config")
        || rel == ".cargo/config.toml"
        || rel.ends_with("/.cargo/config.toml")
        || rel == "rust-toolchain"
        || rel.ends_with("/rust-toolchain")
        || rel == "rust-toolchain.toml"
        || rel.ends_with("/rust-toolchain.toml")
    {
        return true;
    }
    if let Some(ext) = Path::new(rel).extension().and_then(|e| e.to_str()) {
        let dotted = format!(".{ext}");
        return extra_extensions.iter().any(|w| w == ext || w == &dotted);
    }
    false
}

fn git_diff_summary_since_inner(
    exec_target: GitExecTarget<'_>,
    base_ref: Option<&str>,
    extra_extensions: &[String],
) -> Result<GitDiffSummary, String> {
    const EMPTY_BLOB_SHA1: &str = "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391";
    const EMPTY_BLOB_SHA256: &str =
        "473a0f4c3be8a93681a267e3b1e9a7dcda1185436fe141f7749120a303721813";

    let target = base_ref.unwrap_or("HEAD");
    let resolved_sha = resolve_git_commit_ref_inner(exec_target, target)?;

    // 1. Authoritative NUL-delimited raw diff list (immune to quoting and prefix config).
    let raw_out = exec_target
        .git_cmd()?
        .args([
            "-c",
            "core.quotePath=false",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--raw",
            "-z",
            &resolved_sha,
            "--",
        ])
        .output()
        .map_err(|e| format!("failed to run git diff --raw {target}: {e}"))?;
    if !raw_out.status.success() {
        let stderr = String::from_utf8_lossy(&raw_out.stderr);
        return Err(format!("git diff --raw {target} failed: {}", stderr.trim()));
    }
    let raw_entries = parse_git_raw_z(&raw_out.stdout)?;

    // 2. Config-locked unified diff with `--text` (overrides `.gitattributes` `binary`/`-diff`
    // and embedded NUL bytes), fixed `a/` and `b/` prefixes, and zero external diff drivers.
    let diff_out = exec_target
        .git_cmd()?
        .args([
            "-c",
            "core.quotePath=false",
            "diff",
            "--text",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-renames",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "-U0",
            &resolved_sha,
            "--",
        ])
        .output()
        .map_err(|e| format!("failed to run git diff {target}: {e}"))?;

    if !diff_out.status.success() {
        let stderr = String::from_utf8_lossy(&diff_out.stderr);
        return Err(format!("git diff {target} failed: {}", stderr.trim()));
    }

    let diff_text = String::from_utf8_lossy(&diff_out.stdout);
    let parsed = parse_unified_diff_strict(&diff_text)?;
    let mut map = parsed.added_lines;
    let mut changed_files = BTreeSet::new();
    let mut changed_symlinks = BTreeSet::new();
    let mut changed_submodules = BTreeSet::new();

    // 3. Cross-check every non-deleted entry from `--raw -z` against parsed diff headers so no
    // changed file can silently fall into baseline due to quoting, config, attributes, or drift.
    for entry in &raw_entries {
        if entry.status == "D" {
            continue;
        }
        changed_files.insert(entry.path.clone());
        if entry.new_mode == "120000" {
            changed_symlinks.insert(entry.path.clone());
            map.entry(entry.path.clone()).or_default().insert(1);
            continue;
        }
        if entry.new_mode == "160000" {
            changed_submodules.insert(entry.path.clone());
            map.entry(entry.path.clone()).or_default().insert(1);
            continue;
        }

        if parsed.seen_files.contains(&entry.path) {
            continue;
        }

        // Backstop: even if git still emitted `Binary files ... differ`, never treat a relevant
        // source, manifest, or build-config file as having zero added lines.
        if parsed.binary_files.contains(&entry.path) {
            if is_relevant_diff_file(&entry.path, extra_extensions) {
                let count = match exec_target {
                    GitExecTarget::Workspace(ws) => ws
                        .read_rel_file_to_string(Path::new(&entry.path))
                        .ok()
                        .flatten()
                        .map(|s| s.lines().count().max(1))
                        .unwrap_or(1),
                    GitExecTarget::Path(root) => fs::read_to_string(root.join(&entry.path))
                        .ok()
                        .map(|s| s.lines().count().max(1))
                        .unwrap_or(1),
                };
                let line_set = map.entry(entry.path.clone()).or_default();
                for line_no in 1..=count {
                    line_set.insert(line_no);
                }
            }
            continue;
        }

        // Pure mode-only changes or newly added 0-byte empty blobs emit no `+++ ` hunk header.
        let is_mode_only = entry.old_oid == entry.new_oid && entry.old_mode != entry.new_mode;
        let is_empty_blob = entry.new_oid == EMPTY_BLOB_SHA1 || entry.new_oid == EMPTY_BLOB_SHA256;
        if is_mode_only || is_empty_blob {
            continue;
        }

        // For an untracked-in-index/worktree modification where `new_oid` is all zeroes,
        // verify whether the file on disk is 0 bytes before failing closed.
        let is_worktree_zero_oid = entry.new_oid.chars().all(|c| c == '0');
        if is_worktree_zero_oid {
            let is_empty_on_disk = match exec_target {
                GitExecTarget::Workspace(ws) => ws
                    .read_rel_file_to_string(Path::new(&entry.path))
                    .ok()
                    .flatten()
                    .map(|s| s.is_empty())
                    .unwrap_or(false),
                GitExecTarget::Path(root) => fs::metadata(root.join(&entry.path))
                    .map(|m| m.len() == 0)
                    .unwrap_or(false),
            };
            if is_empty_on_disk {
                continue;
            }
        }

        return Err(format!(
            "git diff parser mismatch: changed file {:?} (status={}, mode={}) was reported by git diff --raw but missing from parsed unified diff headers",
            entry.path, entry.status, entry.new_mode
        ));
    }

    // 4. Include untracked files using `-z` (never quoted) so new source, assembly, Cargo.toml,
    // and symlink files are scanned under --diff.
    let untracked = exec_target
        .git_cmd()?
        .args([
            "-c",
            "core.quotePath=false",
            "ls-files",
            "--others",
            "--exclude-standard",
            "-z",
        ])
        .output()
        .map_err(|e| format!("failed to run git ls-files --others: {e}"))?;
    if !untracked.status.success() {
        let stderr = String::from_utf8_lossy(&untracked.stderr);
        return Err(format!("git ls-files --others failed: {}", stderr.trim()));
    }
    exec_target.verify()?;
    for rel_norm in parse_nul_paths(&untracked.stdout)? {
        changed_files.insert(rel_norm.clone());
        let is_symlink = match exec_target {
            GitExecTarget::Workspace(ws) => matches!(
                ws.rel_path_kind(Path::new(&rel_norm)),
                Ok(crate::root::RelPathKind::Symlink)
            ),
            GitExecTarget::Path(root) => fs::symlink_metadata(root.join(&rel_norm))
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false),
        };
        if is_symlink {
            changed_symlinks.insert(rel_norm.clone());
            map.entry(rel_norm).or_default().insert(1);
            continue;
        }
        if !is_relevant_diff_file(&rel_norm, extra_extensions) {
            continue;
        }
        let content_opt = match exec_target {
            GitExecTarget::Workspace(ws) => ws
                .read_rel_file_to_string(Path::new(&rel_norm))
                .ok()
                .flatten(),
            GitExecTarget::Path(root) => fs::read_to_string(root.join(&rel_norm)).ok(),
        };
        if let Some(content) = content_opt {
            let count = content.lines().count().max(1);
            let entry = map.entry(rel_norm).or_default();
            for line_no in 1..=count {
                entry.insert(line_no);
            }
        }
    }

    Ok(GitDiffSummary {
        base_sha: resolved_sha,
        changed_files,
        added_lines: map,
        changed_symlinks,
        changed_submodules,
    })
}

struct ParsedUnifiedDiff {
    added_lines: BTreeMap<String, BTreeSet<usize>>,
    seen_files: BTreeSet<String>,
    binary_files: BTreeSet<String>,
}

fn parse_binary_diff_dest(line: &str) -> Option<String> {
    // Format: `Binary files a/... and b/... differ` or `Binary files /dev/null and b/... differ`
    let rest = line.strip_prefix("Binary files ")?;
    let body = rest.strip_suffix(" differ")?;
    let (_, rhs) = body.rsplit_once(" and ")?;
    parse_diff_plus_path(rhs).ok().flatten()
}

fn parse_unified_diff_strict(diff_text: &str) -> Result<ParsedUnifiedDiff, String> {
    let mut added_lines: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    let mut seen_files: BTreeSet<String> = BTreeSet::new();
    let mut binary_files: BTreeSet<String> = BTreeSet::new();

    let mut current_file: Option<String> = None;
    let mut in_file_header = true;
    let mut rem_old: usize = 0;
    let mut rem_new: usize = 0;

    for line in diff_text.lines() {
        // Consume hunk body lines accurately so source lines starting with `+++ ` or `diff --git`
        // can never spoof diff headers.
        if rem_old > 0 || rem_new > 0 {
            if line.starts_with('-') {
                rem_old = rem_old.saturating_sub(1);
                continue;
            }
            if line.starts_with('+') {
                rem_new = rem_new.saturating_sub(1);
                continue;
            }
            if line.starts_with(' ') {
                rem_old = rem_old.saturating_sub(1);
                rem_new = rem_new.saturating_sub(1);
                continue;
            }
            if line.starts_with("\\ No newline at end of file") {
                continue;
            }
            // If we hit a non-hunk line while counts were still non-zero, reset before parsing.
            rem_old = 0;
            rem_new = 0;
        }

        if line.starts_with("diff --git ") {
            current_file = None;
            in_file_header = true;
            continue;
        }

        if in_file_header {
            if let Some(rest) = line.strip_prefix("+++ ") {
                match parse_diff_plus_path(rest)? {
                    Some(path) => {
                        seen_files.insert(path.clone());
                        current_file = Some(path);
                    }
                    None => {
                        current_file = None;
                    }
                }
                continue;
            }
            if let Some(bin_path) = parse_binary_diff_dest(line) {
                binary_files.insert(bin_path);
                continue;
            }
        }

        if line.starts_with("@@ ") {
            in_file_header = false;
            let Some((old_count, new_start, new_count)) = parse_hunk_ranges(line) else {
                return Err(format!("malformed unified diff hunk header: {line:?}"));
            };
            rem_old = old_count;
            rem_new = new_count;
            if let Some(file) = &current_file {
                if new_count > 0 {
                    let entry = added_lines.entry(file.clone()).or_default();
                    for n in new_start..(new_start + new_count) {
                        entry.insert(n);
                    }
                }
            }
        }
    }

    Ok(ParsedUnifiedDiff {
        added_lines,
        seen_files,
        binary_files,
    })
}

pub fn parse_unified_diff_added_lines(diff_text: &str) -> BTreeMap<String, BTreeSet<usize>> {
    parse_unified_diff_strict(diff_text)
        .map(|p| p.added_lines)
        .unwrap_or_default()
}

fn parse_hunk_ranges(hunk_header: &str) -> Option<(usize, usize, usize)> {
    // Format: @@ -old_start[,old_count] +new_start[,new_count] @@
    let rest = hunk_header.strip_prefix("@@ ")?;
    let mut tokens = rest.split_whitespace();
    let old_tok = tokens.next()?.strip_prefix('-')?;
    let new_tok = tokens.next()?.strip_prefix('+')?;

    let old_count = match old_tok.split_once(',') {
        Some((_, c)) => c.parse::<usize>().ok()?,
        None => 1,
    };
    let (new_start, new_count) = match new_tok.split_once(',') {
        Some((s, c)) => (s.parse::<usize>().ok()?, c.parse::<usize>().ok()?),
        None => (new_tok.parse::<usize>().ok()?, 1),
    };
    Some((old_count, new_start, new_count))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_added_line_ranges_from_unified_diff() {
        let diff = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -4,0 +5,3 @@
+unsafe {
+    foo();
+}
@@ -20 +23 @@
-old();
+new();
@@ -30,2 +32,0 @@
-deleted1();
-deleted2();
";
        let map = parse_unified_diff_added_lines(diff);
        let lines = map.get("src/lib.rs").unwrap();
        assert_eq!(lines.iter().copied().collect::<Vec<_>>(), vec![5, 6, 7, 23]);
    }

    #[test]
    fn rejects_option_like_and_malformed_git_refs() {
        let dir = Path::new(".");
        for bad in [
            "--output=/tmp/should_not_exist",
            "-Gsecret",
            "   ",
            "HEAD\n--output=/tmp/x",
        ] {
            assert!(
                resolve_git_commit_ref(dir, bad).is_err(),
                "expected ref {bad:?} to be rejected"
            );
        }
    }

    #[test]
    fn git_changed_files_fails_outside_git_and_handles_unborn_head() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let non_git = std::env::temp_dir().join(format!("sirius_diff_nogit_{nanos}"));
        std::fs::create_dir_all(&non_git).unwrap();
        assert!(
            git_changed_files(&non_git).is_err(),
            "git_changed_files must fail closed outside a Git worktree"
        );

        let unborn = std::env::temp_dir().join(format!("sirius_diff_unborn_{nanos}"));
        std::fs::create_dir_all(&unborn).unwrap();
        assert!(Command::new("git")
            .current_dir(&unborn)
            .args(["init", "-b", "main"])
            .status()
            .unwrap()
            .success());
        std::fs::write(unborn.join("hello.rs"), "pub fn hi() {}\n").unwrap();
        let changed = git_changed_files(&unborn).expect("unborn HEAD should list files");
        assert!(
            changed.iter().any(|p| p == "hello.rs"),
            "expected hello.rs in unborn HEAD changed files, got {changed:?}"
        );

        let _ = std::fs::remove_dir_all(&non_git);
        let _ = std::fs::remove_dir_all(&unborn);
    }

    #[test]
    fn parses_c_quoted_non_ascii_and_quote_paths_and_rejects_malformed_headers() {
        let diff = "\
diff --git \"a/\\303\\251vil.go\" \"b/\\303\\251vil.go\"
new file mode 100644
--- /dev/null
+++ \"b/\\303\\251vil.go\"
@@ -0,0 +1,2 @@
+package main
+++ b/spoofed_inside_hunk.go
diff --git \"a/a\\\"b.go\" \"b/a\\\"b.go\"
new file mode 100644
--- /dev/null
+++ \"b/a\\\"b.go\"
@@ -0,0 +1,1 @@
+package main
";
        let parsed = parse_unified_diff_strict(diff).expect("quoted diff should parse");
        assert_eq!(
            parsed
                .added_lines
                .get("évil.go")
                .unwrap()
                .iter()
                .copied()
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert_eq!(
            parsed
                .added_lines
                .get("a\"b.go")
                .unwrap()
                .iter()
                .copied()
                .collect::<Vec<_>>(),
            vec![1]
        );
        assert!(
            !parsed.seen_files.contains("spoofed_inside_hunk.go"),
            "hunk body line starting with `+++ ` must not spoof a file header"
        );

        let bad_prefix = "\
diff --git src/lib.rs src/lib.rs
--- src/lib.rs
+++ src/lib.rs
@@ -1 +1 @@
-old
+new
";
        assert!(
            parse_unified_diff_strict(bad_prefix).is_err(),
            "missing b/ prefix must fail closed"
        );
    }
}
