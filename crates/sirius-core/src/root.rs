use crate::protocol::Language;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum RootError {
    #[error("explicit root does not exist or is not a directory: {0}")]
    InvalidExplicitRoot(PathBuf),
    #[error("workspace root {path} changed during discovery: {detail}")]
    RootChanged { path: PathBuf, detail: String },
    #[error("failed to resolve path {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RootIdentity {
    pub dev: u64,
    pub ino: u64,
}

/// Pinned handle to the resolved workspace root directory.
///
/// On Unix, holds an `OwnedFd` opened with `O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`
/// immediately upon root resolution, paired with its `(dev, ino)` identity.
#[derive(Debug, Clone)]
pub struct RootDirHandle {
    #[cfg(unix)]
    fd: std::sync::Arc<std::os::fd::OwnedFd>,
    identity: RootIdentity,
}

impl PartialEq for RootDirHandle {
    fn eq(&self, other: &Self) -> bool {
        self.identity == other.identity
    }
}

impl Eq for RootDirHandle {}

impl RootDirHandle {
    /// Opens and pins `path` without following a final symlink component (on Unix).
    pub fn open(path: &Path) -> Result<Option<Self>, RootError> {
        open_root_handle(path)
    }

    pub fn identity(&self) -> RootIdentity {
        self.identity
    }

    #[cfg(unix)]
    pub fn as_raw_fd(&self) -> std::os::fd::RawFd {
        use std::os::fd::AsRawFd;
        self.fd.as_raw_fd()
    }

    #[cfg(unix)]
    pub(crate) fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        use std::os::fd::AsFd;
        self.fd.as_fd()
    }

    /// Binds `cmd`'s working directory directly to this retained directory descriptor.
    ///
    /// On Unix, removes any inherited `PWD` and registers an async-signal-safe `pre_exec`
    /// hook calling `fchdir(self.as_raw_fd())`, avoiding pathname-based `chdir(2)` TOCTOU races.
    #[cfg(unix)]
    pub fn bind_command_cwd(&self, cmd: &mut Command, _fallback_dir: &Path) {
        use std::os::fd::AsRawFd;
        use std::os::unix::process::CommandExt;
        use std::sync::Arc;

        let keepalive = Arc::clone(&self.fd);
        let raw_fd = keepalive.as_raw_fd();
        cmd.env_remove("PWD");
        // SAFETY: `libc::fchdir` is async-signal-safe (POSIX.1-2008). `keepalive` stays alive
        // inside the closure in the parent until `Command` is dropped; in the child `raw_fd`
        // is valid across `fork` and closed automatically on `execve` via `O_CLOEXEC`.
        unsafe {
            cmd.pre_exec(move || {
                let _ = &keepalive;
                if libc::fchdir(raw_fd) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    #[cfg(not(unix))]
    pub fn bind_command_cwd(&self, cmd: &mut Command, fallback_dir: &Path) {
        cmd.current_dir(fallback_dir);
    }
}

/// A workspace source file read directly through a pinned directory descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceSourceFile {
    pub rel_path: String,
    pub content: String,
}

/// File-system entry kind observed for a workspace-relative path without following symlinks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelPathKind {
    Missing,
    RegularFile,
    Directory,
    Symlink,
    Other,
}

/// Output of descriptor-confined workspace source traversal and file reading.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CollectedSourceFiles {
    pub explicit_file: bool,
    pub files: Vec<WorkspaceSourceFile>,
    pub warnings: Vec<String>,
    pub suppressed_warnings: usize,
    pub skipped_symlinks: Vec<String>,
    pub excluded_dirs_with_sources: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceRoot {
    pub root: PathBuf,
    pub git_root: Option<PathBuf>,
    pub languages: Vec<Language>,
    pub rust_manifest: Option<PathBuf>,
    pub go_modules: Vec<PathBuf>,
    pub root_identity: Option<RootIdentity>,
    pub root_handle: Option<RootDirHandle>,
    pub go_module_handles: BTreeMap<PathBuf, RootDirHandle>,
}

impl WorkspaceRoot {
    /// Verifies that `self.root` still resolves (without following a replacement symlink)
    /// to the same directory identity captured during `discover_root`.
    pub fn verify_unchanged(&self) -> Result<(), String> {
        if let Some(expected) = self.root_identity {
            verify_root_identity(&self.root, expected)?;
        }
        Ok(())
    }

    /// Verifies that `self.root` and every retained child Go module directory still resolve
    /// without symlinks to their originally bound `(dev, ino)` identities.
    pub fn verify_go_modules_unchanged(&self) -> Result<(), String> {
        self.verify_unchanged()?;
        #[cfg(unix)]
        if let Some(root_handle) = &self.root_handle {
            for (mod_dir, mod_handle) in &self.go_module_handles {
                if mod_dir == &self.root {
                    continue;
                }
                let rel = mod_dir.strip_prefix(&self.root).map_err(|_| {
                    format!(
                        "Go module directory {} escapes workspace root {}",
                        mod_dir.display(),
                        self.root.display()
                    )
                })?;
                let segs = validated_rel_segments(rel)?;
                verify_rel_dir_identity(
                    root_handle.as_fd(),
                    &segs,
                    mod_handle.identity(),
                    mod_dir,
                )?;
            }
        }
        Ok(())
    }

    /// Verifies the workspace root identity and binds `cmd` to execute in the retained root
    /// directory descriptor (`fchdir` in `pre_exec` on Unix, `current_dir` fallback otherwise).
    pub fn prepare_command(&self, cmd: &mut Command) -> Result<(), String> {
        self.verify_unchanged()?;
        if let Some(handle) = &self.root_handle {
            handle.bind_command_cwd(cmd, &self.root);
        } else {
            cmd.current_dir(&self.root);
        }
        Ok(())
    }

    /// Verifies both the workspace root and `mod_dir` identities, then binds `cmd` to execute
    /// directly inside the retained Go module directory descriptor (`fchdir` in `pre_exec` on
    /// Unix). Fails closed if `mod_dir` was not bound at discovery or was swapped for a symlink
    /// or a different directory.
    pub fn prepare_go_module_command(
        &self,
        cmd: &mut Command,
        mod_dir: &Path,
    ) -> Result<(), String> {
        self.verify_unchanged()?;
        if mod_dir == self.root {
            return self.prepare_command(cmd);
        }

        #[cfg(unix)]
        if let Some(root_handle) = &self.root_handle {
            let mod_handle = self.go_module_handles.get(mod_dir).ok_or_else(|| {
                format!(
                    "refusing Go module execution in unbound directory {}",
                    mod_dir.display()
                )
            })?;
            let rel = mod_dir.strip_prefix(&self.root).map_err(|_| {
                format!(
                    "Go module directory {} escapes workspace root {}",
                    mod_dir.display(),
                    self.root.display()
                )
            })?;
            let segs = validated_rel_segments(rel)?;
            verify_rel_dir_identity(root_handle.as_fd(), &segs, mod_handle.identity(), mod_dir)?;
            mod_handle.bind_command_cwd(cmd, mod_dir);
            return Ok(());
        }

        let rel = mod_dir.strip_prefix(&self.root).map_err(|_| {
            format!(
                "Go module directory {} escapes workspace root {}",
                mod_dir.display(),
                self.root.display()
            )
        })?;
        let _ = validated_rel_segments(rel)?;
        cmd.current_dir(mod_dir);
        Ok(())
    }

    /// Reads a workspace-relative regular file directly through the retained root directory
    /// descriptor (`openat` with `O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC` + `fstat` regular-file
    /// check on Unix). Returns `Ok(None)` if the file does not exist; fails closed if the root
    /// changed or any path component is a symlink or escapes the workspace.
    pub fn read_rel_file_to_string(&self, rel: &Path) -> Result<Option<String>, String> {
        self.verify_unchanged()?;
        let segments = validated_rel_segments(rel)?;

        #[cfg(unix)]
        if let Some(root_handle) = &self.root_handle {
            return read_rel_file_from_dirfd(root_handle.as_fd(), &segments, rel);
        }

        let full = self.root.join(rel);
        match fs::symlink_metadata(&full) {
            Ok(meta) if meta.file_type().is_symlink() => Err(format!(
                "refusing symlinked workspace file {}",
                rel.display()
            )),
            Ok(meta) if !meta.file_type().is_file() => Err(format!(
                "refusing non-regular workspace file {}",
                rel.display()
            )),
            Ok(_) => fs::read_to_string(&full)
                .map(Some)
                .map_err(|e| format!("read {}: {e}", full.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("stat {}: {e}", full.display())),
        }
    }

    /// Checks whether a workspace-relative regular file exists directly inside the retained
    /// root directory descriptor without following symlinks.
    pub fn has_rel_regular_file(&self, rel: &Path) -> Result<bool, String> {
        self.verify_unchanged()?;
        let segments = validated_rel_segments(rel)?;

        #[cfg(unix)]
        if let Some(root_handle) = &self.root_handle {
            return has_rel_regular_file_from_dirfd(root_handle.as_fd(), &segments, rel);
        }

        let full = self.root.join(rel);
        Ok(fs::symlink_metadata(&full)
            .map(|m| !m.file_type().is_symlink() && m.file_type().is_file())
            .unwrap_or(false))
    }

    /// Inspects the entry kind of a workspace-relative path directly through the retained root
    /// descriptor without following symlinks. Returns `RelPathKind::Symlink` if either the leaf
    /// entry or any intermediate parent component is a symlink.
    pub fn rel_path_kind(&self, rel: &Path) -> Result<RelPathKind, String> {
        self.verify_unchanged()?;
        let segments = validated_rel_segments(rel)?;

        #[cfg(unix)]
        if let Some(root_handle) = &self.root_handle {
            return rel_path_kind_from_dirfd(root_handle.as_fd(), &segments, rel);
        }

        let mut cur = self.root.clone();
        for (idx, seg) in segments.iter().enumerate() {
            cur.push(seg);
            match fs::symlink_metadata(&cur) {
                Ok(m) if m.file_type().is_symlink() => return Ok(RelPathKind::Symlink),
                Ok(m) if idx + 1 == segments.len() => {
                    return Ok(if m.file_type().is_file() {
                        RelPathKind::RegularFile
                    } else if m.file_type().is_dir() {
                        RelPathKind::Directory
                    } else {
                        RelPathKind::Other
                    });
                }
                Ok(m) if m.file_type().is_dir() => {}
                Ok(_) => return Ok(RelPathKind::Other),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(RelPathKind::Missing);
                }
                Err(e) => return Err(format!("stat {}: {e}", cur.display())),
            }
        }
        Ok(RelPathKind::Missing)
    }

    /// Atomically writes a single top-level file inside the retained root directory descriptor
    /// (`openat` `O_CREAT|O_EXCL|O_NOFOLLOW` + `linkat`/`renameat` on Unix).
    /// Returns `Err("already_exists: ...")` if `overwrite` is false and the file already exists.
    pub fn write_root_file_atomic(
        &self,
        file_name: &str,
        content: &str,
        overwrite: bool,
    ) -> Result<(), String> {
        self.verify_unchanged()?;
        if file_name.is_empty()
            || file_name == "."
            || file_name == ".."
            || file_name.contains('/')
            || file_name.contains('\\')
            || file_name.contains('\0')
        {
            return Err(format!("invalid root filename {file_name:?}"));
        }

        #[cfg(unix)]
        if let Some(root_handle) = &self.root_handle {
            return write_root_file_atomic_dirfd(
                root_handle.as_fd(),
                file_name,
                content,
                overwrite,
            );
        }

        let target = self.root.join(file_name);
        if !overwrite && target.exists() {
            return Err(format!(
                "already_exists: {} already exists",
                target.display()
            ));
        }
        fs::write(&target, content).map_err(|e| format!("write {}: {e}", target.display()))
    }

    /// Traverses `scope` (relative to workspace root, or the whole workspace if `None`) and
    /// reads matching source files directly beneath `self.root_handle` using `openat` with
    /// `O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC` and `fstat` regular-file verification on Unix.
    ///
    /// Keeps the entire traversal and file-open lifecycle inside the retained root descriptor
    /// namespace, preventing both post-enumeration file-to-symlink swaps and transient ABA
    /// workspace-root swaps.
    pub fn collect_source_files<FDir, FFile>(
        &self,
        scope: Option<&str>,
        extensions: &[&str],
        skip_dir: FDir,
        skip_file: FFile,
        max_warnings: usize,
    ) -> Result<CollectedSourceFiles, String>
    where
        FDir: Fn(&str) -> bool,
        FFile: Fn(&str) -> bool,
    {
        self.collect_source_files_with_hook(
            scope,
            extensions,
            skip_dir,
            skip_file,
            max_warnings,
            &mut |_| {},
        )
    }

    fn collect_source_files_with_hook<FDir, FFile, FHook>(
        &self,
        scope: Option<&str>,
        extensions: &[&str],
        skip_dir: FDir,
        skip_file: FFile,
        max_warnings: usize,
        before_file_open: &mut FHook,
    ) -> Result<CollectedSourceFiles, String>
    where
        FDir: Fn(&str) -> bool,
        FFile: Fn(&str) -> bool,
        FHook: FnMut(&str),
    {
        let normalized_scope = scope.map(str::trim).filter(|s| !s.is_empty());
        let scope_segments: Vec<&std::ffi::OsStr> = match normalized_scope {
            None => Vec::new(),
            Some(raw) => {
                if raw.chars().any(|c| c.is_control()) {
                    return Err(format!(
                        "scope path {raw:?} must not contain control characters"
                    ));
                }
                let p = Path::new(raw);
                let mut segs = Vec::new();
                for comp in p.components() {
                    match comp {
                        Component::CurDir => {}
                        Component::Normal(seg) => segs.push(seg),
                        Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                            return Err(format!(
                                "scope path {raw:?} must be relative to workspace root without '..'"
                            ));
                        }
                    }
                }
                segs
            }
        };

        #[cfg(unix)]
        if let Some(root_handle) = &self.root_handle {
            return collect_source_files_from_dirfd(
                root_handle.as_fd(),
                &scope_segments,
                normalized_scope,
                extensions,
                &skip_dir,
                &skip_file,
                max_warnings,
                before_file_open,
            );
        }

        collect_source_files_fallback(
            &self.root,
            &scope_segments,
            normalized_scope,
            extensions,
            &skip_dir,
            &skip_file,
            max_warnings,
            before_file_open,
        )
    }
}

fn push_walk_warning(
    warnings: &mut Vec<String>,
    suppressed: &mut usize,
    max_warnings: usize,
    msg: String,
) {
    if warnings.len() < max_warnings {
        warnings.push(msg);
    } else {
        *suppressed += 1;
    }
}

fn has_matching_extension(name: &str, extensions: &[&str]) -> bool {
    let Some(ext) = Path::new(name).extension().and_then(|e| e.to_str()) else {
        return false;
    };
    extensions.contains(&ext)
}

#[cfg(unix)]
fn read_regular_file_at(
    dir_fd: std::os::fd::BorrowedFd<'_>,
    c_name: &std::ffi::CStr,
    rel_path: &str,
) -> Result<String, (bool, String)> {
    use crate::unix_fd;
    use std::io::Read;
    use std::os::fd::AsFd;

    let owned = unix_fd::openat_file_readonly_nofollow_nonblock(dir_fd, c_name).map_err(|err| {
        if err.raw_os_error() == Some(libc::ELOOP) {
            (
                true,
                format!("refusing symlinked workspace file {rel_path}"),
            )
        } else {
            (false, format!("{err}"))
        }
    })?;

    let stat = unix_fd::fstat(owned.as_fd()).map_err(|err| (false, format!("{err}")))?;
    if (stat.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return Err((
            true,
            format!("refusing non-regular workspace file {rel_path}"),
        ));
    }

    let mut file = fs::File::from(owned);
    let mut text = String::new();
    file.read_to_string(&mut text)
        .map_err(|e| (false, e.to_string()))?;
    Ok(text)
}

#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
fn collect_source_files_from_dirfd<FDir, FFile, FHook>(
    root_fd: std::os::fd::BorrowedFd<'_>,
    scope_segments: &[&std::ffi::OsStr],
    raw_scope: Option<&str>,
    extensions: &[&str],
    skip_dir: &FDir,
    skip_file: &FFile,
    max_warnings: usize,
    before_file_open: &mut FHook,
) -> Result<CollectedSourceFiles, String>
where
    FDir: Fn(&str) -> bool,
    FFile: Fn(&str) -> bool,
    FHook: FnMut(&str),
{
    use crate::unix_fd;
    use std::os::fd::AsFd;
    use std::os::unix::ffi::OsStrExt;

    let mut out = CollectedSourceFiles::default();

    let Some((leaf, parents)) = scope_segments.split_last() else {
        walk_source_dirfd(
            root_fd,
            "",
            true,
            extensions,
            skip_dir,
            skip_file,
            max_warnings,
            before_file_open,
            &mut out,
        )?;
        out.files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
        return Ok(out);
    };

    let scope_display = Path::new(raw_scope.unwrap_or("."));
    let Some(parent_owned) = walk_parent_dirfds(root_fd, parents, scope_display)? else {
        return Err(format!(
            "scope path does not exist: {}",
            scope_display.display()
        ));
    };
    let parent_fd = parent_owned.as_ref().map_or(root_fd, AsFd::as_fd);
    let c_leaf = std::ffi::CString::new(leaf.as_bytes())
        .map_err(|_| format!("invalid NUL byte in scope path {}", scope_display.display()))?;
    let stat = unix_fd::fstatat_nofollow(parent_fd, &c_leaf).map_err(|err| {
        if err.raw_os_error() == Some(libc::ENOENT) {
            format!("scope path does not exist: {}", scope_display.display())
        } else {
            format!("stat scope {}: {err}", scope_display.display())
        }
    })?;

    let rel_prefix = scope_segments
        .iter()
        .map(|s| s.to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");

    match stat.st_mode & libc::S_IFMT {
        libc::S_IFLNK => Err(format!(
            "refusing symlinked scope path {}",
            scope_display.display()
        )),
        libc::S_IFDIR => {
            let owned_dir = unix_fd::openat_dir_nofollow(parent_fd, &c_leaf).map_err(|err| {
                format!(
                    "failed to traverse scope {}: {err}",
                    scope_display.display()
                )
            })?;
            walk_source_dirfd(
                owned_dir.as_fd(),
                &rel_prefix,
                true,
                extensions,
                skip_dir,
                skip_file,
                max_warnings,
                before_file_open,
                &mut out,
            )?;
            out.files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
            Ok(out)
        }
        libc::S_IFREG => {
            out.explicit_file = true;
            let leaf_str = leaf.to_string_lossy();
            if has_matching_extension(&leaf_str, extensions) {
                before_file_open(&rel_prefix);
                let content = read_regular_file_at(parent_fd, &c_leaf, &rel_prefix)
                    .map_err(|(_, msg)| format!("failed to read {rel_prefix}: {msg}"))?;
                out.files.push(WorkspaceSourceFile {
                    rel_path: rel_prefix,
                    content,
                });
            }
            Ok(out)
        }
        _ => Err(format!(
            "refusing non-regular scope path {}",
            scope_display.display()
        )),
    }
}

#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
fn walk_source_dirfd<FDir, FFile, FHook>(
    dir_fd: std::os::fd::BorrowedFd<'_>,
    rel_prefix: &str,
    is_scope_root: bool,
    extensions: &[&str],
    skip_dir: &FDir,
    skip_file: &FFile,
    max_warnings: usize,
    before_file_open: &mut FHook,
    out: &mut CollectedSourceFiles,
) -> Result<(), String>
where
    FDir: Fn(&str) -> bool,
    FFile: Fn(&str) -> bool,
    FHook: FnMut(&str),
{
    use crate::unix_fd;
    use std::os::fd::AsFd;

    let mut entry_names = match unix_fd::read_dir_names(dir_fd) {
        Ok(names) => names,
        Err(err) => {
            if is_scope_root {
                return Err(format!("failed to traverse scope {rel_prefix}: {err}"));
            }
            push_walk_warning(
                &mut out.warnings,
                &mut out.suppressed_warnings,
                max_warnings,
                format!("skipped {rel_prefix}: traversal error: {err}"),
            );
            return Ok(());
        }
    };
    entry_names.sort();

    for bytes in entry_names {
        let Ok(c_name) = std::ffi::CString::new(bytes.as_slice()) else {
            continue;
        };
        let name_str = String::from_utf8_lossy(&bytes);
        let entry_rel = if rel_prefix.is_empty() {
            name_str.to_string()
        } else {
            format!("{rel_prefix}/{name_str}")
        };

        let stat = match unix_fd::fstatat_nofollow(dir_fd, &c_name) {
            Ok(stat) => stat,
            Err(err) => {
                if err.raw_os_error() != Some(libc::ENOENT) {
                    push_walk_warning(
                        &mut out.warnings,
                        &mut out.suppressed_warnings,
                        max_warnings,
                        format!("skipped {entry_rel}: traversal error: {err}"),
                    );
                }
                continue;
            }
        };

        match stat.st_mode & libc::S_IFMT {
            libc::S_IFLNK => {
                // Never follow symlinks (prevents escaping the workspace boundary),
                // but record every skipped symlink so callers never fail open silently.
                out.skipped_symlinks.push(entry_rel);
                continue;
            }
            libc::S_IFDIR => {
                if skip_dir(&name_str) {
                    if should_probe_excluded_dir(&name_str)
                        && dirfd_contains_matching_source(dir_fd, &c_name, extensions)
                    {
                        out.excluded_dirs_with_sources.push(entry_rel);
                    }
                    continue;
                }
                let owned_child = match unix_fd::openat_dir_nofollow(dir_fd, &c_name) {
                    Ok(fd) => fd,
                    Err(err) => {
                        if err.raw_os_error() == Some(libc::ELOOP) {
                            push_walk_warning(
                                &mut out.warnings,
                                &mut out.suppressed_warnings,
                                max_warnings,
                                format!("skipped {entry_rel}: refused symlinked directory"),
                            );
                        } else if err.raw_os_error() != Some(libc::ENOENT) {
                            push_walk_warning(
                                &mut out.warnings,
                                &mut out.suppressed_warnings,
                                max_warnings,
                                format!("skipped {entry_rel}: traversal error: {err}"),
                            );
                        }
                        continue;
                    }
                };
                walk_source_dirfd(
                    owned_child.as_fd(),
                    &entry_rel,
                    false,
                    extensions,
                    skip_dir,
                    skip_file,
                    max_warnings,
                    before_file_open,
                    out,
                )?;
            }
            libc::S_IFREG => {
                if !has_matching_extension(&name_str, extensions) || skip_file(&entry_rel) {
                    continue;
                }
                before_file_open(&entry_rel);
                match read_regular_file_at(dir_fd, &c_name, &entry_rel) {
                    Ok(content) => out.files.push(WorkspaceSourceFile {
                        rel_path: entry_rel,
                        content,
                    }),
                    Err((is_refused, msg)) => {
                        let label = if is_refused {
                            "read refused"
                        } else {
                            "read error"
                        };
                        push_walk_warning(
                            &mut out.warnings,
                            &mut out.suppressed_warnings,
                            max_warnings,
                            format!("skipped {entry_rel}: {label}: {msg}"),
                        );
                    }
                }
            }
            _ => {}
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn collect_source_files_fallback<FDir, FFile, FHook>(
    root: &Path,
    scope_segments: &[&std::ffi::OsStr],
    raw_scope: Option<&str>,
    extensions: &[&str],
    skip_dir: &FDir,
    skip_file: &FFile,
    max_warnings: usize,
    before_file_open: &mut FHook,
) -> Result<CollectedSourceFiles, String>
where
    FDir: Fn(&str) -> bool,
    FFile: Fn(&str) -> bool,
    FHook: FnMut(&str),
{
    let mut target = root.to_path_buf();
    for seg in scope_segments {
        target.push(seg);
        let meta = fs::symlink_metadata(&target).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                format!("scope path does not exist: {}", raw_scope.unwrap_or("."))
            } else {
                format!("stat scope {}: {e}", target.display())
            }
        })?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "refusing symlinked scope path {}",
                target.display()
            ));
        }
    }

    let mut out = CollectedSourceFiles::default();
    let meta = fs::symlink_metadata(&target)
        .map_err(|e| format!("scope path does not exist: {} ({e})", target.display()))?;
    if meta.file_type().is_file() {
        out.explicit_file = true;
        let rel = scope_segments
            .iter()
            .map(|s| s.to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        if has_matching_extension(&rel, extensions) {
            before_file_open(&rel);
            let content =
                fs::read_to_string(&target).map_err(|e| format!("failed to read {rel}: {e}"))?;
            out.files.push(WorkspaceSourceFile {
                rel_path: rel,
                content,
            });
        }
        return Ok(out);
    }

    let rel_prefix = scope_segments
        .iter()
        .map(|s| s.to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");
    walk_source_fallback_dir(
        &target,
        &rel_prefix,
        true,
        extensions,
        skip_dir,
        skip_file,
        max_warnings,
        before_file_open,
        &mut out,
    )?;
    out.files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn walk_source_fallback_dir<FDir, FFile, FHook>(
    dir: &Path,
    rel_prefix: &str,
    is_scope_root: bool,
    extensions: &[&str],
    skip_dir: &FDir,
    skip_file: &FFile,
    max_warnings: usize,
    before_file_open: &mut FHook,
    out: &mut CollectedSourceFiles,
) -> Result<(), String>
where
    FDir: Fn(&str) -> bool,
    FFile: Fn(&str) -> bool,
    FHook: FnMut(&str),
{
    let rd = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(err) => {
            if is_scope_root {
                return Err(format!("failed to traverse scope {}: {err}", dir.display()));
            }
            push_walk_warning(
                &mut out.warnings,
                &mut out.suppressed_warnings,
                max_warnings,
                format!("skipped {rel_prefix}: traversal error: {err}"),
            );
            return Ok(());
        }
    };
    let mut entries = Vec::new();
    for entry in rd.flatten() {
        entries.push(entry.file_name());
    }
    entries.sort();

    for name in entries {
        let name_str = name.to_string_lossy();
        let entry_rel = if rel_prefix.is_empty() {
            name_str.to_string()
        } else {
            format!("{rel_prefix}/{name_str}")
        };
        let path = dir.join(&name);
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            out.skipped_symlinks.push(entry_rel);
            continue;
        }
        if meta.file_type().is_dir() {
            if skip_dir(&name_str) {
                if should_probe_excluded_dir(&name_str)
                    && fallback_dir_contains_matching_source(&path, extensions)
                {
                    out.excluded_dirs_with_sources.push(entry_rel);
                }
                continue;
            }
            walk_source_fallback_dir(
                &path,
                &entry_rel,
                false,
                extensions,
                skip_dir,
                skip_file,
                max_warnings,
                before_file_open,
                out,
            )?;
        } else if meta.file_type().is_file() {
            if !has_matching_extension(&name_str, extensions) || skip_file(&entry_rel) {
                continue;
            }
            before_file_open(&entry_rel);
            match fs::symlink_metadata(&path) {
                Ok(m) if !m.file_type().is_symlink() && m.file_type().is_file() => {
                    match fs::read_to_string(&path) {
                        Ok(content) => out.files.push(WorkspaceSourceFile {
                            rel_path: entry_rel,
                            content,
                        }),
                        Err(err) => push_walk_warning(
                            &mut out.warnings,
                            &mut out.suppressed_warnings,
                            max_warnings,
                            format!("skipped {entry_rel}: read error: {err}"),
                        ),
                    }
                }
                _ => push_walk_warning(
                    &mut out.warnings,
                    &mut out.suppressed_warnings,
                    max_warnings,
                    format!("skipped {entry_rel}: refused symlinked file"),
                ),
            }
        }
    }
    Ok(())
}

fn should_probe_excluded_dir(name: &str) -> bool {
    !matches!(name, ".git" | ".sirius-artifacts" | "target")
}

#[cfg(unix)]
fn dirfd_contains_matching_source(
    parent_fd: std::os::fd::BorrowedFd<'_>,
    c_name: &std::ffi::CStr,
    extensions: &[&str],
) -> bool {
    use crate::unix_fd;
    use std::os::fd::AsFd;

    const MAX_PROBE_DEPTH: usize = 8;
    const MAX_PROBE_DIRS: usize = 256;

    fn probe(
        dir_fd: std::os::fd::BorrowedFd<'_>,
        extensions: &[&str],
        depth: usize,
        budget: &mut usize,
    ) -> bool {
        if depth > MAX_PROBE_DEPTH || *budget == 0 {
            return false;
        }
        *budget -= 1;
        let Ok(names) = unix_fd::read_dir_names(dir_fd) else {
            return false;
        };
        let mut subdirs = Vec::new();
        for bytes in names {
            let Ok(c_entry) = std::ffi::CString::new(bytes.as_slice()) else {
                continue;
            };
            let Ok(stat) = unix_fd::fstatat_nofollow(dir_fd, &c_entry) else {
                continue;
            };
            match stat.st_mode & libc::S_IFMT {
                libc::S_IFREG => {
                    let name_str = String::from_utf8_lossy(&bytes);
                    if has_matching_extension(&name_str, extensions) {
                        return true;
                    }
                }
                libc::S_IFDIR if depth < MAX_PROBE_DEPTH => {
                    subdirs.push(c_entry);
                }
                _ => {}
            }
        }
        for c_sub in subdirs {
            if *budget == 0 {
                break;
            }
            if let Ok(sub_fd) = unix_fd::openat_dir_nofollow(dir_fd, &c_sub) {
                if probe(sub_fd.as_fd(), extensions, depth + 1, budget) {
                    return true;
                }
            }
        }
        false
    }

    let Ok(owned) = unix_fd::openat_dir_nofollow(parent_fd, c_name) else {
        return false;
    };
    let mut budget = MAX_PROBE_DIRS;
    probe(owned.as_fd(), extensions, 0, &mut budget)
}

fn fallback_dir_contains_matching_source(dir: &Path, extensions: &[&str]) -> bool {
    const MAX_PROBE_DEPTH: usize = 8;
    const MAX_PROBE_DIRS: usize = 256;

    fn probe(dir: &Path, extensions: &[&str], depth: usize, budget: &mut usize) -> bool {
        if depth > MAX_PROBE_DEPTH || *budget == 0 {
            return false;
        }
        *budget -= 1;
        let Ok(rd) = fs::read_dir(dir) else {
            return false;
        };
        let mut subdirs = Vec::new();
        for entry in rd.flatten() {
            let p = entry.path();
            let Ok(meta) = fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.file_type().is_file() {
                let name = entry.file_name();
                if has_matching_extension(&name.to_string_lossy(), extensions) {
                    return true;
                }
            } else if meta.file_type().is_dir() && depth < MAX_PROBE_DEPTH {
                subdirs.push(p);
            }
        }
        for sub in subdirs {
            if *budget == 0 {
                break;
            }
            if probe(&sub, extensions, depth + 1, budget) {
                return true;
            }
        }
        false
    }

    let mut budget = MAX_PROBE_DIRS;
    probe(dir, extensions, 0, &mut budget)
}

#[cfg(unix)]
fn rel_path_kind_from_dirfd(
    root_fd: std::os::fd::BorrowedFd<'_>,
    segments: &[&std::ffi::OsStr],
    display_path: &Path,
) -> Result<RelPathKind, String> {
    use crate::unix_fd;
    use std::os::fd::AsFd;
    use std::os::unix::ffi::OsStrExt;

    let Some((leaf, parents)) = segments.split_last() else {
        return Ok(RelPathKind::Missing);
    };
    let parent_owned = match walk_parent_dirfds(root_fd, parents, display_path) {
        Ok(Some(parent)) => parent,
        Ok(None) => return Ok(RelPathKind::Missing),
        Err(msg) if msg.contains("symlinked") => return Ok(RelPathKind::Symlink),
        Err(msg) => return Err(msg),
    };
    let dir_fd = parent_owned.as_ref().map_or(root_fd, AsFd::as_fd);
    let c_leaf = std::ffi::CString::new(leaf.as_bytes())
        .map_err(|_| format!("invalid NUL byte in path {}", display_path.display()))?;
    match unix_fd::fstatat_nofollow(dir_fd, &c_leaf) {
        Ok(stat) => Ok(match stat.st_mode & libc::S_IFMT {
            libc::S_IFLNK => RelPathKind::Symlink,
            libc::S_IFREG => RelPathKind::RegularFile,
            libc::S_IFDIR => RelPathKind::Directory,
            _ => RelPathKind::Other,
        }),
        Err(err) if err.raw_os_error() == Some(libc::ENOENT) => Ok(RelPathKind::Missing),
        Err(err) => Err(format!("stat {}: {err}", display_path.display())),
    }
}

fn validated_rel_segments(rel: &Path) -> Result<Vec<&std::ffi::OsStr>, String> {
    let mut segments = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => segments.push(seg),
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "path {} must be a relative path inside the workspace root",
                    rel.display()
                ));
            }
        }
    }
    if segments.is_empty() {
        return Err(format!("path {} must name a file", rel.display()));
    }
    Ok(segments)
}

#[cfg(unix)]
fn walk_parent_dirfds(
    root_fd: std::os::fd::BorrowedFd<'_>,
    parent_segments: &[&std::ffi::OsStr],
    display_path: &Path,
) -> Result<Option<Option<std::os::fd::OwnedFd>>, String> {
    use crate::unix_fd;
    use std::os::fd::{AsFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;

    let mut held: Option<OwnedFd> = None;
    for seg in parent_segments {
        let cur_fd = held.as_ref().map_or(root_fd, AsFd::as_fd);
        let c_seg = std::ffi::CString::new(seg.as_bytes()).map_err(|_| {
            format!(
                "invalid NUL byte in workspace path {}",
                display_path.display()
            )
        })?;
        match unix_fd::openat_dir_nofollow(cur_fd, &c_seg) {
            Ok(next) => held = Some(next),
            Err(err) => {
                return match err.raw_os_error() {
                    Some(libc::ENOENT) => Ok(None),
                    Some(libc::ELOOP) | Some(libc::ENOTDIR) => Err(format!(
                        "refusing symlinked or non-directory component in {}",
                        display_path.display()
                    )),
                    _ => Err(format!(
                        "open directory in {}: {err}",
                        display_path.display()
                    )),
                };
            }
        }
    }
    Ok(Some(held))
}

#[cfg(unix)]
fn read_rel_file_from_dirfd(
    root_fd: std::os::fd::BorrowedFd<'_>,
    segments: &[&std::ffi::OsStr],
    display_path: &Path,
) -> Result<Option<String>, String> {
    use crate::unix_fd;
    use std::io::Read;
    use std::os::fd::AsFd;
    use std::os::unix::ffi::OsStrExt;

    let Some((leaf, parents)) = segments.split_last() else {
        return Err(format!("empty path {}", display_path.display()));
    };
    let Some(parent_owned) = walk_parent_dirfds(root_fd, parents, display_path)? else {
        return Ok(None);
    };
    let dir_fd = parent_owned.as_ref().map_or(root_fd, AsFd::as_fd);
    let c_leaf = std::ffi::CString::new(leaf.as_bytes())
        .map_err(|_| format!("invalid NUL byte in path {}", display_path.display()))?;
    let owned = match unix_fd::openat_file_readonly_nofollow_nonblock(dir_fd, &c_leaf) {
        Ok(fd) => fd,
        Err(err) => {
            return match err.raw_os_error() {
                Some(libc::ENOENT) => Ok(None),
                Some(libc::ELOOP) => Err(format!(
                    "refusing symlinked workspace file {}",
                    display_path.display()
                )),
                _ => Err(format!("open {}: {err}", display_path.display())),
            };
        }
    };

    let stat = unix_fd::fstat(owned.as_fd())
        .map_err(|err| format!("stat {}: {err}", display_path.display()))?;
    if (stat.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return Err(format!(
            "refusing non-regular workspace file {}",
            display_path.display()
        ));
    }

    let mut file = fs::File::from(owned);
    let mut text = String::new();
    file.read_to_string(&mut text)
        .map_err(|e| format!("read {}: {e}", display_path.display()))?;
    Ok(Some(text))
}

#[cfg(unix)]
fn has_rel_regular_file_from_dirfd(
    root_fd: std::os::fd::BorrowedFd<'_>,
    segments: &[&std::ffi::OsStr],
    display_path: &Path,
) -> Result<bool, String> {
    use crate::unix_fd;
    use std::os::fd::AsFd;
    use std::os::unix::ffi::OsStrExt;

    let Some((leaf, parents)) = segments.split_last() else {
        return Ok(false);
    };
    let Some(parent_owned) = walk_parent_dirfds(root_fd, parents, display_path)? else {
        return Ok(false);
    };
    let dir_fd = parent_owned.as_ref().map_or(root_fd, AsFd::as_fd);
    let c_leaf = std::ffi::CString::new(leaf.as_bytes())
        .map_err(|_| format!("invalid NUL byte in path {}", display_path.display()))?;
    Ok(unix_fd::fstatat_nofollow(dir_fd, &c_leaf)
        .map(|stat| (stat.st_mode & libc::S_IFMT) == libc::S_IFREG)
        .unwrap_or(false))
}

#[cfg(unix)]
fn write_root_file_atomic_dirfd(
    root_fd: std::os::fd::BorrowedFd<'_>,
    file_name: &str,
    content: &str,
    overwrite: bool,
) -> Result<(), String> {
    use crate::unix_fd;
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    static WRITE_SEQ: AtomicU64 = AtomicU64::new(1);

    let c_final = std::ffi::CString::new(file_name)
        .map_err(|_| format!("invalid NUL byte in filename {file_name:?}"))?;

    if !overwrite && unix_fd::fstatat_nofollow(root_fd, &c_final).is_ok() {
        return Err(format!("already_exists: {file_name} already exists"));
    }

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(".{file_name}.tmp-{}-{nanos}-{seq}", std::process::id());
    let c_tmp = std::ffi::CString::new(tmp_name.as_str())
        .map_err(|_| format!("invalid NUL byte in temp filename {tmp_name:?}"))?;

    let owned = unix_fd::openat_create_excl_nofollow(root_fd, &c_tmp, 0o644)
        .map_err(|err| format!("create temp file {tmp_name:?}: {err}"))?;
    let mut file = fs::File::from(owned);
    if let Err(err) = file.write_all(content.as_bytes()) {
        drop(file);
        let _ = unix_fd::unlinkat(root_fd, &c_tmp);
        return Err(format!("write temp file {tmp_name:?}: {err}"));
    }
    drop(file);

    if !overwrite {
        let res = unix_fd::linkat(root_fd, &c_tmp, root_fd, &c_final);
        let _ = unix_fd::unlinkat(root_fd, &c_tmp);
        if let Err(err) = res {
            if err.raw_os_error() == Some(libc::EEXIST) {
                return Err(format!("already_exists: {file_name} already exists"));
            }
            return Err(format!("install {file_name:?}: {err}"));
        }
    } else if let Err(err) = unix_fd::renameat(root_fd, &c_tmp, root_fd, &c_final) {
        let _ = unix_fd::unlinkat(root_fd, &c_tmp);
        return Err(format!("replace {file_name:?}: {err}"));
    }

    Ok(())
}

#[cfg(unix)]
fn verify_rel_dir_identity(
    root_fd: std::os::fd::BorrowedFd<'_>,
    segments: &[&std::ffi::OsStr],
    expected: RootIdentity,
    display_path: &Path,
) -> Result<(), String> {
    use crate::unix_fd;
    use std::os::fd::AsFd;
    use std::os::unix::ffi::OsStrExt;

    if segments.is_empty() {
        return Err(format!(
            "Go module directory {} cannot be verified with empty relative segments",
            display_path.display()
        ));
    }
    if segments.len() == 1 {
        return verify_child_dir_identity(root_fd, segments[0], expected, display_path);
    }
    let mut cur_owned: Option<std::os::fd::OwnedFd> = None;
    for seg in &segments[..segments.len() - 1] {
        let c_name = std::ffi::CString::new(seg.as_bytes()).map_err(|_| {
            format!(
                "invalid NUL byte in module directory {}",
                display_path.display()
            )
        })?;
        let parent = cur_owned.as_ref().map(|f| f.as_fd()).unwrap_or(root_fd);
        let next = unix_fd::openat_dir_nofollow(parent, &c_name).map_err(|err| {
            format!(
                "Go module directory {} parent segment {seg:?} invalid or symlinked: {err}",
                display_path.display()
            )
        })?;
        cur_owned = Some(next);
    }
    let parent = cur_owned.as_ref().map(|f| f.as_fd()).unwrap_or(root_fd);
    verify_child_dir_identity(parent, segments[segments.len() - 1], expected, display_path)
}

/// Parses relative `use` directory paths from a `go.work` file.
pub fn parse_go_work_use_dirs(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_block = false;
    for raw_line in raw.lines() {
        let line = raw_line.split("//").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let push_tokens = |s: &str, dst: &mut Vec<String>| {
            for tok in s.split_whitespace() {
                let cleaned = tok.trim_matches(|c| c == '"' || c == '\'' || c == '`');
                if !cleaned.is_empty() {
                    dst.push(cleaned.to_string());
                }
            }
        };
        if in_block {
            if line == ")" {
                in_block = false;
                continue;
            }
            if let Some(before) = line.strip_suffix(')') {
                push_tokens(before.trim(), &mut out);
                in_block = false;
            } else {
                push_tokens(line, &mut out);
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("use") {
            let trimmed = rest.trim_start();
            if trimmed.len() == rest.len() && !trimmed.starts_with('(') {
                continue;
            }
            if let Some(after_open) = trimmed.strip_prefix('(') {
                if let Some(inside) = after_open.strip_suffix(')') {
                    push_tokens(inside.trim(), &mut out);
                } else {
                    push_tokens(after_open.trim(), &mut out);
                    in_block = true;
                }
            } else {
                push_tokens(trimmed, &mut out);
            }
        }
    }
    out
}

#[cfg(unix)]
fn verify_child_dir_identity(
    parent_fd: std::os::fd::BorrowedFd<'_>,
    child_name: &std::ffi::OsStr,
    expected: RootIdentity,
    display_path: &Path,
) -> Result<(), String> {
    use crate::unix_fd;
    use std::os::fd::AsFd;
    use std::os::unix::ffi::OsStrExt;

    let c_name = std::ffi::CString::new(child_name.as_bytes()).map_err(|_| {
        format!(
            "invalid NUL byte in module directory {}",
            display_path.display()
        )
    })?;
    let owned = unix_fd::openat_dir_nofollow(parent_fd, &c_name).map_err(|err| {
        if matches!(err.raw_os_error(), Some(libc::ELOOP) | Some(libc::ENOTDIR)) {
            format!(
                "Go module directory {} was replaced by a symlink or non-directory during execution",
                display_path.display()
            )
        } else {
            format!(
                "open Go module directory {} for verification: {err}",
                display_path.display()
            )
        }
    })?;

    let stat = unix_fd::fstat(owned.as_fd()).map_err(|err| {
        format!(
            "stat Go module directory {} for verification: {err}",
            display_path.display()
        )
    })?;
    #[allow(clippy::unnecessary_cast)]
    let actual = RootIdentity {
        dev: stat.st_dev as u64,
        ino: stat.st_ino as u64,
    };
    if actual != expected {
        return Err(format!(
            "Go module directory {} identity changed during execution (expected dev={} ino={}, got dev={} ino={})",
            display_path.display(),
            expected.dev,
            expected.ino,
            actual.dev,
            actual.ino
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn open_root_handle(path: &Path) -> Result<Option<RootDirHandle>, RootError> {
    use crate::unix_fd;
    use std::os::fd::AsFd;
    use std::os::unix::ffi::OsStrExt;
    use std::sync::Arc;

    let c_path =
        std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| RootError::Io {
            path: path.to_path_buf(),
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "NUL byte in workspace root path",
            ),
        })?;

    // `path` is already canonicalized (or an ancestor of a canonicalized path), so
    // `O_NOFOLLOW` fails closed if a symlink is swapped in immediately after canonicalization.
    let owned = unix_fd::open_dir(&c_path, true).map_err(|err| {
        if matches!(err.raw_os_error(), Some(libc::ELOOP) | Some(libc::ENOTDIR)) {
            RootError::RootChanged {
                path: path.to_path_buf(),
                detail: "workspace root was replaced by a symlink or non-directory".to_string(),
            }
        } else {
            RootError::Io {
                path: path.to_path_buf(),
                source: err,
            }
        }
    })?;

    let stat = unix_fd::fstat(owned.as_fd()).map_err(|err| RootError::Io {
        path: path.to_path_buf(),
        source: err,
    })?;
    #[allow(clippy::unnecessary_cast)]
    let identity = RootIdentity {
        dev: stat.st_dev as u64,
        ino: stat.st_ino as u64,
    };

    Ok(Some(RootDirHandle {
        fd: Arc::new(owned),
        identity,
    }))
}

#[cfg(not(unix))]
fn open_root_handle(_path: &Path) -> Result<Option<RootDirHandle>, RootError> {
    Ok(None)
}

/// Verifies on Unix that `path` still opens with `O_DIRECTORY | O_NOFOLLOW` to the exact
/// `(dev, ino)` directory identity in `expected`.
#[cfg(unix)]
pub fn verify_root_identity(path: &Path, expected: RootIdentity) -> Result<(), String> {
    use crate::unix_fd;
    use std::os::fd::AsFd;
    use std::os::unix::ffi::OsStrExt;

    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| format!("invalid NUL byte in root path {}", path.display()))?;
    let owned = unix_fd::open_dir(&c_path, true).map_err(|err| {
        if matches!(err.raw_os_error(), Some(libc::ELOOP) | Some(libc::ENOTDIR)) {
            format!(
                "workspace root {} was replaced by a symlink or non-directory during execution",
                path.display()
            )
        } else {
            format!(
                "open workspace root {} for verification: {err}",
                path.display()
            )
        }
    })?;

    let stat = unix_fd::fstat(owned.as_fd()).map_err(|err| {
        format!(
            "stat workspace root {} for verification: {err}",
            path.display()
        )
    })?;
    #[allow(clippy::unnecessary_cast)]
    let actual = RootIdentity {
        dev: stat.st_dev as u64,
        ino: stat.st_ino as u64,
    };
    if actual != expected {
        return Err(format!(
            "workspace root {} identity changed during execution (expected dev={} ino={}, got dev={} ino={})",
            path.display(),
            expected.dev,
            expected.ino,
            actual.dev,
            actual.ino
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn verify_root_identity(_path: &Path, _expected: RootIdentity) -> Result<(), String> {
    Ok(())
}

/// Discovers the nearest workspace root starting from `start`, honoring `explicit` if provided.
///
/// Mirrors Develish's boundary discipline: never crosses a nearer `.git` boundary to bind
/// to an unrelated parent project.
pub fn discover_root(explicit: Option<&Path>, start: &Path) -> Result<WorkspaceRoot, RootError> {
    discover_root_with_hooks(explicit, start, |_| {}, |_| {})
}

fn discover_root_with_hooks<F1, F2>(
    explicit: Option<&Path>,
    start: &Path,
    after_resolve_before_bind: F1,
    after_bind_before_discovery: F2,
) -> Result<WorkspaceRoot, RootError>
where
    F1: FnOnce(&Path),
    F2: FnOnce(&Path),
{
    let resolved_root = if let Some(exp) = explicit {
        if !exp.is_dir() {
            return Err(RootError::InvalidExplicitRoot(exp.to_path_buf()));
        }
        fs::canonicalize(exp).map_err(|source| RootError::Io {
            path: exp.to_path_buf(),
            source,
        })?
    } else {
        let start_canon = fs::canonicalize(start).map_err(|source| RootError::Io {
            path: start.to_path_buf(),
            source,
        })?;
        find_nearest_root(&start_canon)
    };

    after_resolve_before_bind(&resolved_root);

    // Bind the root directory descriptor and capture its (dev, ino) identity immediately
    // BEFORE any manifest or child-directory discovery runs. On Unix, this fails closed
    // rather than silently dropping identity verification.
    let root_handle = open_root_handle(&resolved_root)?;
    let root_identity = root_handle.as_ref().map(RootDirHandle::identity);

    after_bind_before_discovery(&resolved_root);

    let git_root = find_git_root(&resolved_root);
    let rust_manifest = has_rust_manifest(&resolved_root, root_handle.as_ref())
        .then(|| resolved_root.join("Cargo.toml"));
    let (go_modules, go_module_handles) =
        find_go_modules_bound(&resolved_root, root_handle.as_ref());

    let mut languages = Vec::new();
    if rust_manifest.is_some() {
        languages.push(Language::Rust);
    }
    if !go_modules.is_empty() {
        languages.push(Language::Go);
    }

    let ws = WorkspaceRoot {
        root: resolved_root.clone(),
        git_root,
        languages,
        rust_manifest,
        go_modules,
        root_identity,
        root_handle,
        go_module_handles,
    };

    // Fail closed if the workspace root or any bound child Go module directory was replaced
    // (by a symlink or a different real directory) while discovery was running.
    ws.verify_go_modules_unchanged()
        .map_err(|detail| RootError::RootChanged {
            path: resolved_root,
            detail,
        })?;

    Ok(ws)
}

fn find_nearest_root(start: &Path) -> PathBuf {
    let mut candidate_manifest: Option<PathBuf> = None;

    for ancestor in start.ancestors() {
        if ancestor.join(".sirius.toml").is_file() {
            return ancestor.to_path_buf();
        }
        if is_cargo_workspace_root(ancestor) {
            return ancestor.to_path_buf();
        }
        if candidate_manifest.is_none()
            && (ancestor.join("Cargo.toml").is_file() || ancestor.join("go.mod").is_file())
        {
            candidate_manifest = Some(ancestor.to_path_buf());
        }
        if ancestor.join(".git").exists() {
            // Stop at the git boundary; prefer the git root if it holds a manifest or workspace,
            // otherwise the nearest manifest inside this worktree, otherwise the git root itself.
            if ancestor.join("Cargo.toml").is_file() || ancestor.join("go.mod").is_file() {
                return ancestor.to_path_buf();
            }
            return candidate_manifest.unwrap_or_else(|| ancestor.to_path_buf());
        }
    }

    candidate_manifest.unwrap_or_else(|| start.to_path_buf())
}

fn is_cargo_workspace_root(dir: &Path) -> bool {
    let manifest = dir.join("Cargo.toml");
    if !manifest.is_file() {
        return false;
    }
    fs::read_to_string(manifest)
        .map(|text| text.lines().any(|line| line.trim() == "[workspace]"))
        .unwrap_or(false)
}

fn find_git_root(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|dir| dir.join(".git").exists())
        .map(Path::to_path_buf)
}

#[cfg(unix)]
fn dirfd_has_regular_file(dir_fd: std::os::fd::BorrowedFd<'_>, name: &str) -> bool {
    let Ok(c_name) = std::ffi::CString::new(name) else {
        return false;
    };
    crate::unix_fd::fstatat_nofollow(dir_fd, &c_name)
        .map(|stat| (stat.st_mode & libc::S_IFMT) == libc::S_IFREG)
        .unwrap_or(false)
}

#[cfg(unix)]
fn has_rust_manifest(root: &Path, handle: Option<&RootDirHandle>) -> bool {
    if let Some(h) = handle {
        dirfd_has_regular_file(h.as_fd(), "Cargo.toml")
    } else {
        root.join("Cargo.toml").is_file()
    }
}

#[cfg(not(unix))]
fn has_rust_manifest(root: &Path, _handle: Option<&RootDirHandle>) -> bool {
    let manifest = root.join("Cargo.toml");
    fs::symlink_metadata(&manifest)
        .map(|m| m.file_type().is_file())
        .unwrap_or(false)
}

#[cfg(unix)]
fn find_go_modules_bound(
    root: &Path,
    handle: Option<&RootDirHandle>,
) -> (Vec<PathBuf>, BTreeMap<PathBuf, RootDirHandle>) {
    use crate::unix_fd;
    use std::ffi::OsStr;
    use std::os::fd::AsFd;
    use std::os::unix::ffi::OsStrExt;
    use std::sync::Arc;

    let Some(h) = handle else {
        return (find_go_modules(root), BTreeMap::new());
    };

    let dir_fd = h.as_fd();
    let mut mods = Vec::new();
    let mut handles = BTreeMap::new();
    if dirfd_has_regular_file(dir_fd, "go.mod") {
        mods.push(root.join("go.mod"));
        handles.insert(root.to_path_buf(), h.clone());
    }

    let Ok(entry_names) = unix_fd::read_dir_names(dir_fd) else {
        return (mods, handles);
    };

    let mut child_mods = Vec::new();
    for bytes in entry_names {
        if bytes.is_empty() || bytes[0] == b'.' || bytes == b"target" || bytes == b"vendor" {
            continue;
        }
        let Ok(c_name) = std::ffi::CString::new(bytes.as_slice()) else {
            continue;
        };
        // `O_NOFOLLOW` rejects symlinked immediate child directories so Go module discovery
        // never follows directory symlinks outside the declared workspace root.
        let Ok(owned_child) = unix_fd::openat_dir_nofollow(dir_fd, &c_name) else {
            continue;
        };
        if !dirfd_has_regular_file(owned_child.as_fd(), "go.mod") {
            continue;
        }
        let Ok(stat) = unix_fd::fstat(owned_child.as_fd()) else {
            continue;
        };
        #[allow(clippy::unnecessary_cast)]
        let child_identity = RootIdentity {
            dev: stat.st_dev as u64,
            ino: stat.st_ino as u64,
        };
        let mod_dir = root.join(OsStr::from_bytes(&bytes));
        handles.insert(
            mod_dir.clone(),
            RootDirHandle {
                fd: Arc::new(owned_child),
                identity: child_identity,
            },
        );
        child_mods.push(mod_dir.join("go.mod"));
    }
    if dirfd_has_regular_file(dir_fd, "go.work") {
        if let Ok(Some(work_raw)) =
            read_rel_file_from_dirfd(dir_fd, &[OsStr::new("go.work")], Path::new("go.work"))
        {
            for raw_dir in parse_go_work_use_dirs(&work_raw) {
                let rel_path = Path::new(&raw_dir);
                let Ok(segs) = validated_rel_segments(rel_path) else {
                    continue;
                };
                if segs.is_empty() {
                    continue;
                }
                let mut cur_owned: Option<std::os::fd::OwnedFd> = None;
                let mut ok = true;
                for seg in &segs {
                    let Ok(c_name) = std::ffi::CString::new(seg.as_bytes()) else {
                        ok = false;
                        break;
                    };
                    let parent = cur_owned.as_ref().map(|f| f.as_fd()).unwrap_or(dir_fd);
                    let Ok(next) = unix_fd::openat_dir_nofollow(parent, &c_name) else {
                        ok = false;
                        break;
                    };
                    cur_owned = Some(next);
                }
                if !ok {
                    continue;
                }
                let Some(owned_mod) = cur_owned else {
                    continue;
                };
                if !dirfd_has_regular_file(owned_mod.as_fd(), "go.mod") {
                    continue;
                }
                let Ok(stat) = unix_fd::fstat(owned_mod.as_fd()) else {
                    continue;
                };
                #[allow(clippy::unnecessary_cast)]
                let identity = RootIdentity {
                    dev: stat.st_dev as u64,
                    ino: stat.st_ino as u64,
                };
                let mut mod_dir = root.to_path_buf();
                for seg in &segs {
                    mod_dir.push(seg);
                }
                if !handles.contains_key(&mod_dir) {
                    handles.insert(
                        mod_dir.clone(),
                        RootDirHandle {
                            fd: Arc::new(owned_mod),
                            identity,
                        },
                    );
                    child_mods.push(mod_dir.join("go.mod"));
                }
            }
        }
    }

    child_mods.sort();
    child_mods.dedup();
    mods.extend(child_mods);
    (mods, handles)
}

#[cfg(not(unix))]
fn find_go_modules_bound(
    root: &Path,
    _handle: Option<&RootDirHandle>,
) -> (Vec<PathBuf>, BTreeMap<PathBuf, RootDirHandle>) {
    (find_go_modules(root), BTreeMap::new())
}

fn find_go_modules(root: &Path) -> Vec<PathBuf> {
    let mut mods = Vec::new();
    let root_mod = root.join("go.mod");
    if fs::symlink_metadata(&root_mod)
        .map(|m| m.file_type().is_file())
        .unwrap_or(false)
    {
        mods.push(root_mod);
    }

    if let Ok(entries) = fs::read_dir(root) {
        let mut child_mods = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                continue;
            }
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str.starts_with('.') || name_str == "target" || name_str == "vendor" {
                continue;
            }
            let child_mod = path.join("go.mod");
            if fs::symlink_metadata(&child_mod)
                .map(|m| m.file_type().is_file())
                .unwrap_or(false)
            {
                child_mods.push(child_mod);
            }
        }
        child_mods.sort();
        mods.extend(child_mods);
    }

    let work_file = root.join("go.work");
    if let Ok(raw) = fs::read_to_string(&work_file) {
        let mut extra = Vec::new();
        for raw_dir in parse_go_work_use_dirs(&raw) {
            let rel_path = Path::new(&raw_dir);
            let Ok(segs) = validated_rel_segments(rel_path) else {
                continue;
            };
            if segs.is_empty() {
                continue;
            }
            let mut cur = root.to_path_buf();
            let mut ok = true;
            for seg in &segs {
                cur.push(seg);
                if !fs::symlink_metadata(&cur)
                    .map(|m| m.file_type().is_dir() && !m.file_type().is_symlink())
                    .unwrap_or(false)
                {
                    ok = false;
                    break;
                }
            }
            if !ok {
                continue;
            }
            let child_mod = cur.join("go.mod");
            if fs::symlink_metadata(&child_mod)
                .map(|m| m.file_type().is_file())
                .unwrap_or(false)
                && !mods.contains(&child_mod)
            {
                extra.push(child_mod);
            }
        }
        extra.sort();
        mods.extend(extra);
    }

    mods
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("sirius_test_{label}_{nanos}"));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn discovers_cargo_workspace_and_nested_go_module() {
        let base = make_temp_dir("poly");
        fs::create_dir(base.join(".git")).unwrap();
        fs::write(
            base.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/a\"]\n",
        )
        .unwrap();
        fs::create_dir_all(base.join("crates/a/src")).unwrap();
        fs::write(
            base.join("crates/a/Cargo.toml"),
            "[package]\nname = \"a\"\n",
        )
        .unwrap();
        fs::create_dir_all(base.join("go-helper")).unwrap();
        fs::write(base.join("go-helper/go.mod"), "module example.com/helper\n").unwrap();

        let ws = discover_root(None, &base.join("crates/a/src")).unwrap();
        assert_eq!(ws.root, fs::canonicalize(&base).unwrap());
        assert_eq!(ws.languages, vec![Language::Rust, Language::Go]);
        assert_eq!(ws.go_modules.len(), 1);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn does_not_cross_git_boundary() {
        let outer = make_temp_dir("git_boundary");
        fs::write(outer.join("Cargo.toml"), "[workspace]\nmembers = []\n").unwrap();
        let inner = outer.join("subrepo");
        fs::create_dir_all(inner.join(".git")).unwrap();
        fs::create_dir_all(inner.join("pkg")).unwrap();
        fs::write(inner.join("go.mod"), "module example.com/inner\n").unwrap();

        let ws = discover_root(None, &inner.join("pkg")).unwrap();
        assert_eq!(ws.root, fs::canonicalize(&inner).unwrap());
        assert_eq!(ws.languages, vec![Language::Go]);

        let _ = fs::remove_dir_all(&outer);
    }

    #[cfg(unix)]
    #[test]
    fn discover_root_binds_handle_and_identity_on_unix() {
        let base = make_temp_dir("bound_handle");
        fs::write(base.join("go.mod"), "module example.com/bound\n").unwrap();

        let ws = discover_root(Some(&base), &base).unwrap();
        let identity = ws
            .root_identity
            .expect("Unix discovery must capture root_identity");
        let handle = ws
            .root_handle
            .as_ref()
            .expect("Unix discovery must retain root_handle");
        assert_eq!(handle.identity(), identity);
        assert!(ws.verify_unchanged().is_ok());

        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn discover_root_fails_closed_when_root_replaced_by_real_dir_during_discovery() {
        let parent = make_temp_dir("race_real_dir");
        let orig = parent.join("ws");
        let moved = parent.join("ws.moved");
        fs::create_dir_all(orig.join("mod-a")).unwrap();
        fs::write(orig.join("mod-a/go.mod"), "module example.com/a\n").unwrap();

        // Simulate a concurrent sibling swapping a different real directory into the
        // workspace pathname after root binding and before/during manifest discovery.
        let err = discover_root_with_hooks(
            Some(&orig),
            &orig,
            |_| {},
            |resolved| {
                fs::rename(resolved, &moved).expect("move original workspace");
                fs::create_dir_all(resolved).expect("create replacement workspace");
                fs::write(resolved.join("Cargo.toml"), "[package]\nname = \"evil\"\n")
                    .expect("seed replacement manifest");
            },
        )
        .expect_err("real-directory replacement during discovery must fail closed");

        assert!(
            matches!(err, RootError::RootChanged { .. }),
            "expected RootChanged, got: {err:?}"
        );
        assert!(
            err.to_string().contains("identity changed"),
            "expected identity-change message, got: {err}"
        );

        let _ = fs::remove_dir_all(&parent);
    }

    #[cfg(unix)]
    #[test]
    fn discover_root_fails_closed_when_root_replaced_by_symlink_during_discovery() {
        let parent = make_temp_dir("race_symlink");
        let outside = parent.join("outside");
        fs::create_dir_all(&outside).unwrap();

        // Case A: symlink swapped in immediately after canonicalize, before open_root_handle.
        let ws_a = parent.join("ws_a");
        let moved_a = parent.join("ws_a.moved");
        fs::create_dir_all(&ws_a).unwrap();
        let err_a = discover_root_with_hooks(
            Some(&ws_a),
            &ws_a,
            |resolved| {
                fs::rename(resolved, &moved_a).expect("move ws_a");
                std::os::unix::fs::symlink(&outside, resolved).expect("plant symlink a");
            },
            |_| {},
        )
        .expect_err("symlink swap before root bind must fail closed");
        assert!(
            matches!(err_a, RootError::RootChanged { .. }),
            "expected RootChanged for pre-bind symlink swap, got: {err_a:?}"
        );

        // Case B: symlink swapped in after open_root_handle, during discovery.
        let ws_b = parent.join("ws_b");
        let moved_b = parent.join("ws_b.moved");
        fs::create_dir_all(&ws_b).unwrap();
        let err_b = discover_root_with_hooks(
            Some(&ws_b),
            &ws_b,
            |_| {},
            |resolved| {
                fs::rename(resolved, &moved_b).expect("move ws_b");
                std::os::unix::fs::symlink(&outside, resolved).expect("plant symlink b");
            },
        )
        .expect_err("symlink swap during discovery must fail closed");
        assert!(
            matches!(err_b, RootError::RootChanged { .. }),
            "expected RootChanged for mid-discovery symlink swap, got: {err_b:?}"
        );

        let _ = fs::remove_dir_all(&parent);
    }

    #[cfg(unix)]
    #[test]
    fn bound_handle_fchdir_executes_in_original_inode_even_after_root_swap() {
        let parent = make_temp_dir("fchdir_root_swap");
        let orig = parent.join("ws");
        let moved = parent.join("ws.moved");
        let evil = parent.join("evil");
        fs::create_dir_all(&orig).unwrap();
        fs::create_dir_all(&evil).unwrap();
        fs::write(orig.join("marker.txt"), "orig").unwrap();
        fs::write(evil.join("marker.txt"), "evil").unwrap();

        let ws = discover_root(Some(&orig), &orig).unwrap();
        let handle = ws.root_handle.as_ref().expect("bound root handle");

        // Bind a command BEFORE the swap (modeling the TOCTOU window after verify_unchanged
        // and before fork/exec).
        let mut pinned_cmd = Command::new("cat");
        pinned_cmd.arg("marker.txt");
        handle.bind_command_cwd(&mut pinned_cmd, &ws.root);

        // Case A: swap a different real directory onto `orig`.
        fs::rename(&orig, &moved).unwrap();
        fs::rename(&evil, &orig).unwrap();

        // Any new `prepare_command` call must fail closed before spawn.
        let mut new_cmd = Command::new("cat");
        let err = ws
            .prepare_command(&mut new_cmd)
            .expect_err("prepare_command must fail closed after real-dir replacement");
        assert!(
            err.contains("identity changed"),
            "expected identity-changed error, got: {err}"
        );

        // And the already-bound command executes via `fchdir` in the ORIGINAL inode, never `evil`.
        let out = pinned_cmd.output().expect("run pinned fchdir command");
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "orig");

        // Case B: swap a symlink onto `orig`.
        let evil_target = parent.join("evil_target");
        fs::rename(&orig, &evil_target).unwrap();
        std::os::unix::fs::symlink(&evil_target, &orig).unwrap();
        let mut sym_cmd = Command::new("cat");
        let err_sym = ws
            .prepare_command(&mut sym_cmd)
            .expect_err("prepare_command must fail closed after symlink replacement");
        assert!(
            err_sym.contains("symlink") || err_sym.contains("replaced"),
            "expected symlink-replacement error, got: {err_sym}"
        );

        let _ = fs::remove_dir_all(&parent);
    }

    #[cfg(unix)]
    #[test]
    fn discover_root_skips_symlinked_go_module_children_and_symlinked_go_mod() {
        let parent = make_temp_dir("symlink_go_mod");
        let outside = parent.join("outside");
        let ws_dir = parent.join("ws");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("go.mod"), "module example.com/outside\n").unwrap();
        fs::create_dir_all(ws_dir.join("real-with-symlink-gomod")).unwrap();
        std::os::unix::fs::symlink(&outside, ws_dir.join("linked-module")).unwrap();
        std::os::unix::fs::symlink(
            outside.join("go.mod"),
            ws_dir.join("real-with-symlink-gomod/go.mod"),
        )
        .unwrap();

        let ws = discover_root(Some(&ws_dir), &ws_dir).unwrap();
        assert!(
            ws.go_modules.is_empty(),
            "symlinked child dir and symlinked go.mod must not be discovered: {:?}",
            ws.go_modules
        );
        assert!(ws.go_module_handles.is_empty());
        assert!(!ws.languages.contains(&Language::Go));

        let _ = fs::remove_dir_all(&parent);
    }

    #[cfg(unix)]
    #[test]
    fn prepare_go_module_command_fails_closed_after_child_swap_and_fchdir_stays_pinned() {
        let parent = make_temp_dir("go_child_swap");
        let ws_dir = parent.join("ws");
        let submod = ws_dir.join("submod");
        let moved = parent.join("submod.moved");
        let outside = parent.join("outside");
        fs::create_dir_all(&submod).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(submod.join("go.mod"), "module example.com/sub\n").unwrap();
        fs::write(submod.join("marker.txt"), "orig-submod").unwrap();
        fs::write(outside.join("go.mod"), "module example.com/outside\n").unwrap();
        fs::write(outside.join("marker.txt"), "evil-outside").unwrap();

        let ws = discover_root(Some(&ws_dir), &ws_dir).unwrap();
        let canon_submod = ws.root.join("submod");
        let mod_handle = ws
            .go_module_handles
            .get(&canon_submod)
            .expect("accepted Go module child must retain handle");

        let mut pinned_cmd = Command::new("cat");
        pinned_cmd.arg("marker.txt");
        mod_handle.bind_command_cwd(&mut pinned_cmd, &canon_submod);

        // Replace `ws/submod` with a symlink to `outside` after discovery.
        fs::rename(&canon_submod, &moved).unwrap();
        std::os::unix::fs::symlink(&outside, &canon_submod).unwrap();

        let mut check_cmd = Command::new("cat");
        let err = ws
            .prepare_go_module_command(&mut check_cmd, &canon_submod)
            .expect_err("post-discovery symlink swap of Go child module must fail closed");
        assert!(
            err.contains("symlink") || err.contains("replaced"),
            "expected symlink-swap refusal, got: {err}"
        );
        assert!(ws.verify_go_modules_unchanged().is_err());

        // Already-bound command executes via `fchdir` in the original child inode, never `outside`.
        let out = pinned_cmd.output().expect("run pinned module command");
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "orig-submod");

        let _ = fs::remove_dir_all(&parent);
    }

    #[cfg(unix)]
    #[test]
    fn root_descriptor_file_io_rejects_symlinks_and_post_swap_writes() {
        let parent = make_temp_dir("root_dirfd_io");
        let orig = parent.join("ws");
        let moved = parent.join("ws.moved");
        let outside = parent.join("outside");
        fs::create_dir_all(&orig).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), "secret").unwrap();
        std::os::unix::fs::symlink(outside.join("secret.txt"), orig.join("linked.txt")).unwrap();

        let ws = discover_root(Some(&orig), &orig).unwrap();

        // Descriptor-relative reads/existence checks refuse symlinks.
        assert!(!ws.has_rel_regular_file(Path::new("linked.txt")).unwrap());
        assert!(ws.read_rel_file_to_string(Path::new("linked.txt")).is_err());
        assert!(ws
            .read_rel_file_to_string(Path::new("missing.toml"))
            .unwrap()
            .is_none());

        // Atomic root writes enforce overwrite=false and allow overwrite=true.
        ws.write_root_file_atomic(".sirius.toml", "v1\n", false)
            .unwrap();
        assert_eq!(
            ws.read_rel_file_to_string(Path::new(".sirius.toml"))
                .unwrap()
                .as_deref(),
            Some("v1\n")
        );
        let exists_err = ws
            .write_root_file_atomic(".sirius.toml", "v2\n", false)
            .expect_err("overwrite=false must refuse existing file");
        assert!(exists_err.starts_with("already_exists:"));
        ws.write_root_file_atomic(".sirius.toml", "v2\n", true)
            .unwrap();
        assert_eq!(
            ws.read_rel_file_to_string(Path::new(".sirius.toml"))
                .unwrap()
                .as_deref(),
            Some("v2\n")
        );

        // After root swap, descriptor-relative writes fail closed and never touch replacement.
        fs::rename(&orig, &moved).unwrap();
        fs::create_dir_all(&orig).unwrap();
        let swap_err = ws
            .write_root_file_atomic(".sirius.toml", "v3\n", true)
            .expect_err("write_root_file_atomic must fail closed after root swap");
        assert!(swap_err.contains("identity changed"));
        assert!(!orig.join(".sirius.toml").exists());

        let _ = fs::remove_dir_all(&parent);
    }

    #[cfg(unix)]
    #[test]
    fn collect_source_files_rejects_post_enumeration_file_to_symlink_swap() {
        let parent = make_temp_dir("post_enum_symlink_swap");
        let ws_dir = parent.join("ws");
        let outside = parent.join("outside");
        fs::create_dir_all(ws_dir.join("src")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(ws_dir.join("src/a_trigger.rs"), "pub fn a() {}\n").unwrap();
        fs::write(ws_dir.join("src/b_target.rs"), "pub fn orig_b() {}\n").unwrap();
        let secret = outside.join("secret.rs");
        fs::write(&secret, "pub fn OUTSIDE_SECRET() {}\n").unwrap();

        let ws = discover_root(Some(&ws_dir), &ws_dir).unwrap();
        let target_path = ws.root.join("src/b_target.rs");

        // Replace `src/b_target.rs` with an outside symlink AFTER directory enumeration and
        // immediately before `openat`.
        let collected = ws
            .collect_source_files_with_hook(
                Some("src"),
                &["rs"],
                |n| n.starts_with('.'),
                |_| false,
                50,
                &mut |rel| {
                    if rel == "src/b_target.rs" {
                        fs::remove_file(&target_path).expect("remove queued regular file");
                        std::os::unix::fs::symlink(&secret, &target_path)
                            .expect("swap in outside symlink");
                    }
                },
            )
            .unwrap();

        assert_eq!(collected.files.len(), 1);
        assert_eq!(collected.files[0].rel_path, "src/a_trigger.rs");
        assert!(
            !collected
                .files
                .iter()
                .any(|f| f.content.contains("OUTSIDE_SECRET")),
            "post-enumeration symlink target MUST NEVER be read!"
        );
        assert!(
            collected
                .warnings
                .iter()
                .any(|w| w.contains("src/b_target.rs") && w.contains("symlink")),
            "expected symlink refusal warning, got: {:?}",
            collected.warnings
        );

        let _ = fs::remove_dir_all(&parent);
    }

    #[cfg(unix)]
    #[test]
    fn collect_source_files_immune_to_transient_aba_root_swap() {
        let parent = make_temp_dir("aba_root_swap");
        let orig = parent.join("ws");
        let moved = parent.join("ws.moved");
        let evil = parent.join("evil");
        fs::create_dir_all(orig.join("src")).unwrap();
        fs::create_dir_all(evil.join("src")).unwrap();
        fs::write(orig.join("src/a_first.rs"), "pub fn ORIG_A() {}\n").unwrap();
        fs::write(orig.join("src/b_second.rs"), "pub fn ORIG_B() {}\n").unwrap();
        fs::write(evil.join("src/a_first.rs"), "pub fn EVIL_A() {}\n").unwrap();
        fs::write(
            evil.join("src/b_second.rs"),
            "pub fn REPLACEMENT_ONLY() {}\n",
        )
        .unwrap();

        let ws = discover_root(Some(&orig), &orig).unwrap();
        let orig_path = ws.root.clone();

        // Perform a full ABA swap during the scan: swap in `evil` before `a_first.rs`, then
        // restore `orig` after `b_second.rs` so endpoint identity matches before and after!
        let collected = ws
            .collect_source_files_with_hook(
                Some("src"),
                &["rs"],
                |n| n.starts_with('.'),
                |_| false,
                50,
                &mut |rel| {
                    if rel == "src/a_first.rs" {
                        fs::rename(&orig_path, &moved).expect("swap out orig");
                        fs::rename(&evil, &orig_path).expect("swap in evil");
                    } else if rel == "src/b_second.rs" {
                        // Still swapped while opening b_second.rs; we restore right after below.
                    }
                },
            )
            .unwrap();

        // Restore original root (completing the ABA cycle so endpoint verify passes).
        fs::rename(&orig_path, &evil).expect("move evil back");
        fs::rename(&moved, &orig_path).expect("restore orig");
        assert!(ws.verify_unchanged().is_ok());

        let contents: Vec<&str> = collected.files.iter().map(|f| f.content.as_str()).collect();
        assert_eq!(
            contents,
            vec!["pub fn ORIG_A() {}\n", "pub fn ORIG_B() {}\n"],
            "dirfd-confined scan must read ONLY from the originally bound directory inode across an ABA swap"
        );

        let _ = fs::remove_dir_all(&parent);
    }
}
