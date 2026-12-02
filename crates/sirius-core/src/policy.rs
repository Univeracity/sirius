use std::cell::Cell;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(not(unix))]
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

static TMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static COMMAND_CANCELLATION: Cell<Option<Arc<AtomicBool>>> = const { Cell::new(None) };
}

/// Adds cancellation to the subprocesses started by a single synchronous tool invocation.
pub fn with_command_cancellation<T>(cancelled: Arc<AtomicBool>, run: impl FnOnce() -> T) -> T {
    struct RestoreCancellation(Option<Arc<AtomicBool>>);
    impl Drop for RestoreCancellation {
        fn drop(&mut self) {
            COMMAND_CANCELLATION.with(|slot| slot.set(self.0.take()));
        }
    }
    let _restore =
        RestoreCancellation(COMMAND_CANCELLATION.with(|slot| slot.replace(Some(cancelled))));
    run()
}

pub fn command_cancelled() -> bool {
    COMMAND_CANCELLATION.with(|slot| {
        let token = slot.take();
        let cancelled = token
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Relaxed));
        slot.set(token);
        cancelled
    })
}

#[cfg(unix)]
pub fn command_cancellation_enabled() -> bool {
    COMMAND_CANCELLATION.with(|slot| {
        let token = slot.take();
        let enabled = token.is_some();
        slot.set(token);
        enabled
    })
}

/// Captures ordinary toolchain output, using cancellable I/O when a request supplies a token.
pub fn capture_command_output(cmd: &mut Command) -> Result<Output, String> {
    #[cfg(unix)]
    if command_cancellation_enabled() {
        let label = cmd.get_program().to_string_lossy().into_owned();
        let output = run_captured_command(cmd, None, None, usize::MAX, usize::MAX, &label)?;
        return Ok(Output {
            status: output.status,
            stdout: output.stdout,
            stderr: output.stderr,
        });
    }
    cmd.output().map_err(|err| err.to_string())
}

/// Snapshot identifier kind for strict boundary validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotKind {
    Check,
    Test,
}

/// Validates a check (`SNAP-...`) or test (`TEST-...`) snapshot identifier so path-like values
/// (`../`, absolute paths, slashes) can never escape `.sirius-artifacts/snapshots/`.
pub fn validate_snapshot_id(raw: &str, kind: SnapshotKind) -> Result<&str, String> {
    let trimmed = raw.trim();
    if trimmed != raw || trimmed.is_empty() {
        return Err(format!(
            "invalid_snapshot_id: snapshot id {raw:?} must be non-empty without surrounding whitespace"
        ));
    }
    let prefix = match kind {
        SnapshotKind::Check => "SNAP-",
        SnapshotKind::Test => "TEST-",
    };
    let Some(suffix) = trimmed.strip_prefix(prefix) else {
        return Err(format!(
            "invalid_snapshot_id: snapshot id {raw:?} must start with {prefix:?}"
        ));
    };
    let valid_suffix = suffix == "clean"
        || (suffix.len() == 12
            && suffix
                .chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)));
    if !valid_suffix {
        return Err(format!(
            "invalid_snapshot_id: snapshot id {raw:?} must match `{prefix}clean` or `{prefix}<12 lowercase hex>`"
        ));
    }
    Ok(trimmed)
}

/// Validates and normalizes a workspace-relative scope path, rejecting absolute paths, `..`
/// traversal, and symlink escapes outside `workspace_root`.
pub fn resolve_confined_scope(workspace_root: &Path, raw_scope: &str) -> Result<String, String> {
    let trimmed = raw_scope.trim();
    if trimmed.is_empty() {
        return Err("scope path must not be empty".to_string());
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(format!(
            "scope path {raw_scope:?} must not contain control characters"
        ));
    }
    if trimmed.starts_with('/') || trimmed.starts_with('\\') || Path::new(trimmed).is_absolute() {
        return Err(format!(
            "scope path {raw_scope:?} must be relative to workspace root (absolute paths are rejected)"
        ));
    }

    let posix = trimmed.replace('\\', "/");
    let mut parts: Vec<String> = Vec::new();
    for comp in Path::new(&posix).components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => {
                let s = seg.to_string_lossy().to_string();
                if !s.is_empty() {
                    parts.push(s);
                }
            }
            Component::ParentDir => {
                return Err(format!(
                    "scope path {raw_scope:?} must not contain parent-directory (`..`) components"
                ));
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "scope path {raw_scope:?} must be relative to workspace root"
                ));
            }
        }
    }

    let rel = parts.join("/");
    if rel.is_empty() {
        return Ok(String::new());
    }

    let canon_root =
        fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    let candidate = canon_root.join(&rel);

    if fs::symlink_metadata(&candidate).is_ok() {
        let canon_target = fs::canonicalize(&candidate).map_err(|e| {
            format!("scope path {raw_scope:?} cannot be resolved safely inside workspace: {e}")
        })?;
        if !canon_target.starts_with(&canon_root) {
            return Err(format!(
                "scope path {raw_scope:?} escapes workspace root '{}' via symlink",
                workspace_root.display()
            ));
        }
        let safe_rel = canon_target
            .strip_prefix(&canon_root)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or(rel);
        return Ok(safe_rel);
    }

    // Even for non-existent paths, verify no existing ancestor directory is a symlink escaping root.
    let mut cur = candidate.as_path();
    while let Some(parent) = cur.parent() {
        if parent == canon_root {
            break;
        }
        if fs::symlink_metadata(parent).is_ok() {
            let canon_anc = fs::canonicalize(parent).map_err(|e| {
                format!("scope ancestor for {raw_scope:?} cannot be resolved safely: {e}")
            })?;
            if !canon_anc.starts_with(&canon_root) {
                return Err(format!(
                    "scope path {raw_scope:?} escapes workspace root '{}' via symlink ancestor",
                    workspace_root.display()
                ));
            }
            break;
        }
        cur = parent;
    }

    Ok(rel)
}

/// Resolves a confined scope into an absolute path guaranteed to lie inside `workspace_root`.
pub fn resolve_confined_scope_path(
    workspace_root: &Path,
    raw_scope: &str,
) -> Result<PathBuf, String> {
    let rel = resolve_confined_scope(workspace_root, raw_scope)?;
    let canon_root =
        fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    if rel.is_empty() {
        Ok(canon_root)
    } else {
        Ok(canon_root.join(rel))
    }
}

#[cfg(unix)]
pub fn current_uid() -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    if let Ok(meta) = fs::metadata("/proc/self") {
        return Some(meta.uid());
    }
    if let Ok(raw) = std::env::var("UID") {
        if let Ok(uid) = raw.trim().parse::<u32>() {
            return Some(uid);
        }
    }
    Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .trim()
                .parse::<u32>()
                .ok()
        })
}

#[cfg(not(unix))]
pub fn current_uid() -> Option<u32> {
    None
}

/// Returns the peer UID of a connected Unix domain socket (`SO_PEERCRED` on Linux,
/// `getpeereid` on macOS/BSDs).
#[cfg(target_os = "linux")]
pub fn unix_peer_uid(fd: std::os::fd::RawFd) -> Option<u32> {
    // SAFETY: `libc::ucred` is a plain C struct of integer fields (`pid_t`, `uid_t`, `gid_t`)
    // where an all-zero bit pattern is valid.
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` and `len` are valid, properly aligned, writable pointers for the duration
    // of the `getsockopt` syscall, and `len` holds the exact byte size of `cred`.
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    if rc == 0 && len as usize == std::mem::size_of::<libc::ucred>() {
        Some(cred.uid)
    } else {
        None
    }
}

/// Returns the peer UID of a connected Unix domain socket via `getpeereid(3)` on macOS/BSDs.
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
pub fn unix_peer_uid(fd: std::os::fd::RawFd) -> Option<u32> {
    let mut euid: libc::uid_t = 0;
    let mut egid: libc::gid_t = 0;
    // SAFETY: `euid` and `egid` are valid writable pointers for the duration of `getpeereid`.
    let rc = unsafe { libc::getpeereid(fd, &mut euid, &mut egid) };
    if rc == 0 {
        Some(euid as u32)
    } else {
        None
    }
}

#[cfg(unix)]
pub fn verify_private_dir(dir: &Path, strict_mode_0700: bool) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::symlink_metadata(dir)
        .map_err(|e| format!("stat private dir {}: {e}", dir.display()))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(format!(
            "refusing unsafe directory {} (must be a real directory, not a symlink)",
            dir.display()
        ));
    }
    if let Some(uid) = current_uid() {
        if meta.uid() != uid {
            return Err(format!(
                "refusing directory {} owned by uid {} (expected {uid})",
                dir.display(),
                meta.uid()
            ));
        }
    }
    let mask = if strict_mode_0700 { 0o077 } else { 0o022 };
    if (meta.mode() & mask) != 0 {
        return Err(format!(
            "refusing directory {} with overly permissive mode {:o}",
            dir.display(),
            meta.mode() & 0o777
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn verify_private_dir(_dir: &Path, _strict_mode_0700: bool) -> Result<(), String> {
    Ok(())
}

#[cfg(unix)]
pub fn create_private_dir(dir: &Path) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt;
    if dir.exists() || fs::symlink_metadata(dir).is_ok() {
        return verify_private_dir(dir, true);
    }
    if let Some(parent) = dir.parent() {
        if !parent.exists() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("create parent dir {}: {e}", parent.display()))?;
        }
    }
    let mut builder = fs::DirBuilder::new();
    builder.mode(0o700);
    builder
        .create(dir)
        .map_err(|e| format!("create private dir {}: {e}", dir.display()))?;
    verify_private_dir(dir, true)
}

#[cfg(not(unix))]
pub fn create_private_dir(dir: &Path) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("create dir {}: {e}", dir.display()))
}

/// Returns a private `0700` per-user temp subdirectory (`$TMPDIR/sirius-uid-<uid>/<subdir>`).
pub fn private_temp_subdir(subdir: &str) -> Result<PathBuf, String> {
    #[cfg(unix)]
    let base = {
        let uid = current_uid()
            .map(|u| u.to_string())
            .unwrap_or_else(|| format!("pid-{}", std::process::id()));
        std::env::temp_dir().join(format!("sirius-uid-{uid}"))
    };
    #[cfg(not(unix))]
    let base = std::env::temp_dir().join("sirius-runtime");

    create_private_dir(&base)?;
    let child = base.join(subdir);
    create_private_dir(&child)?;
    Ok(child)
}

#[cfg(unix)]
pub fn verify_safe_cached_binary(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("stat cached binary {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(format!(
            "refusing unsafe cached binary {} (not a regular file)",
            path.display()
        ));
    }
    if let Some(uid) = current_uid() {
        if meta.uid() != uid {
            return Err(format!(
                "refusing cached binary {} owned by uid {} (expected {uid})",
                path.display(),
                meta.uid()
            ));
        }
    }
    if (meta.mode() & 0o022) != 0 {
        return Err(format!(
            "refusing group/world-writable cached binary {} (mode {:o})",
            path.display(),
            meta.mode() & 0o777
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn verify_safe_cached_binary(_path: &Path) -> Result<(), String> {
    Ok(())
}

/// Atomically writes `bytes` to `path` via a unique temp file in the same directory.
/// On Unix, if `mode` is `Some(m)`, creates the temp file with mode `m` (e.g. `0o600`);
/// if `None` and `path` already exists, preserves the existing file's mode bits.
pub fn atomic_write_with_mode(path: &Path, bytes: &[u8], mode: Option<u32>) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("path has no parent directory: {}", path.display()))?;
    if !parent.exists() {
        create_private_dir(parent)?;
    }

    #[cfg(unix)]
    let effective_mode: Option<u32> = {
        use std::os::unix::fs::MetadataExt;
        mode.or_else(|| fs::metadata(path).ok().map(|m| m.mode() & 0o777))
    };

    let seq = TMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("sirius");
    let tmp = parent.join(format!(".{file_name}.tmp-{}-{seq}", std::process::id()));

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        if let Some(m) = effective_mode {
            opts.mode(m);
        }
    }

    let mut file = opts
        .open(&tmp)
        .map_err(|e| format!("create temp file {}: {e}", tmp.display()))?;

    if let Err(e) = file.write_all(bytes) {
        drop(file);
        let _ = fs::remove_file(&tmp);
        return Err(format!("write temp file {}: {e}", tmp.display()));
    }
    drop(file);

    #[cfg(unix)]
    if let Some(m) = effective_mode {
        use std::os::unix::fs::PermissionsExt;
        // Explicitly set mode to bypass restrictive/permissive process umask when needed.
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(m));
    }

    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("replace {}: {e}", path.display())
    })
}

/// Result of executing a child process with wall-clock deadline and bounded output capture.
#[derive(Debug)]
pub struct BoundedCommandOutput {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

/// Ensures a `go` / `sirius-go-helper` subprocess has a writable `GOCACHE` when the operator
/// did not explicitly set `GOCACHE` and the default Go build cache is read-only or unavailable
/// (for example in sandboxed coding-agent environments). Never overrides an explicit `GOCACHE`.
pub fn ensure_writable_go_cache_env(cmd: &mut Command) {
    if std::env::var_os("GOCACHE").is_some_and(|v| !v.is_empty()) {
        return;
    }

    #[cfg(target_os = "macos")]
    let default_cache = std::env::var_os("HOME").filter(|v| !v.is_empty()).map(|h| {
        PathBuf::from(h)
            .join("Library")
            .join("Caches")
            .join("go-build")
    });

    #[cfg(not(target_os = "macos"))]
    let default_cache = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(|d| PathBuf::from(d).join("go-build"))
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".cache").join("go-build"))
        });

    let probe_writable = |dir: &Path| -> bool {
        if fs::create_dir_all(dir).is_err() {
            return false;
        }
        let probe = dir.join(format!(".sirius-gocache-probe-{}", std::process::id()));
        if fs::write(&probe, b"").is_ok() {
            let _ = fs::remove_file(&probe);
            true
        } else {
            false
        }
    };

    if default_cache.as_deref().is_some_and(probe_writable) {
        return;
    }
    if let Ok(fallback) = private_temp_subdir("go-build") {
        cmd.env("GOCACHE", fallback);
    }
}

/// Resolves an operator-overridable subprocess deadline via `SIRIUS_SUBPROCESS_TIMEOUT_SECS`
/// (clamped to `[5, 300]` seconds).
pub fn configured_subprocess_timeout(default_secs: u64) -> Duration {
    let secs = std::env::var("SIRIUS_SUBPROCESS_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|v| v.clamp(5, 300))
        .unwrap_or(default_secs);
    Duration::from_secs(secs)
}

#[cfg(not(unix))]
fn read_bounded_pipe<R: Read>(mut reader: R, max_bytes: usize) -> (Vec<u8>, bool) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut truncated = false;
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if buf.len() < max_bytes {
                    let take = (max_bytes - buf.len()).min(n);
                    buf.extend_from_slice(&chunk[..take]);
                    if take < n {
                        truncated = true;
                    }
                } else {
                    truncated = true;
                }
            }
            Err(_) => break,
        }
    }
    (buf, truncated)
}

#[cfg(unix)]
fn kill_process_group(pid: u32) {
    if let Ok(pgid) = i32::try_from(pid) {
        if pgid > 0 {
            // SAFETY: `pgid > 0` so `-pgid` targets only the dedicated child process group created
            // with `process_group(0)` (never `-1` or `0`), and `libc::kill` has no memory-safety preconditions.
            unsafe {
                let _ = libc::kill(-pgid, libc::SIGKILL);
            }
        }
    }
}

#[cfg(unix)]
fn set_nonblocking(fd: std::os::fd::RawFd) -> Result<(), String> {
    // SAFETY: `fd` is a live owned pipe descriptor borrowed from `ChildStdin`/`ChildStdout`/`ChildStderr`,
    // and `F_GETFL` takes no pointer arguments.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(format!(
            "fcntl(F_GETFL) failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: `fd` is a valid open pipe descriptor and `F_SETFL` accepts the integer flag bitmask.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(format!(
            "fcntl(F_SETFL, O_NONBLOCK) failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn drain_nonblocking_pipe<R: Read>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_bytes: usize,
    truncated: &mut bool,
) -> bool {
    let mut chunk = [0u8; 8192];
    // Yield to the other pipe, deadline, and cancellation even if a writer is continuously ready.
    for _ in 0..32 {
        match reader.read(&mut chunk) {
            Ok(0) => return true, // EOF
            Ok(n) => {
                if buf.len() < max_bytes {
                    let take = (max_bytes - buf.len()).min(n);
                    buf.extend_from_slice(&chunk[..take]);
                    if take < n {
                        *truncated = true;
                    }
                } else {
                    *truncated = true;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => return false,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return true,
        }
    }
    false
}

/// Runs `cmd` with optional `stdin_bytes`, an explicit wall-clock `timeout`, and capped stdout/stderr
/// capture. On Unix, uses single-threaded nonblocking `poll(2)` I/O (zero spawned worker threads,
/// so even a `setsid()` descendant holding pipes open never leaks threads or blocks past `timeout`)
/// and kills the child process group on timeout.
#[cfg(unix)]
pub fn run_bounded_command(
    cmd: &mut Command,
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
    max_stdout_bytes: usize,
    max_stderr_bytes: usize,
    label: &str,
) -> Result<BoundedCommandOutput, String> {
    run_captured_command(
        cmd,
        stdin_bytes,
        Some(timeout),
        max_stdout_bytes,
        max_stderr_bytes,
        label,
    )
}

#[cfg(unix)]
fn run_captured_command(
    cmd: &mut Command,
    stdin_bytes: Option<&[u8]>,
    timeout: Option<Duration>,
    max_stdout_bytes: usize,
    max_stderr_bytes: usize,
    label: &str,
) -> Result<BoundedCommandOutput, String> {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;

    cmd.process_group(0);
    cmd.stdin(if stdin_bytes.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    if command_cancelled() {
        return Err(format!("{label} cancelled"));
    }
    let mut child = cmd.spawn().map_err(|e| format!("spawn {label}: {e}"))?;
    let child_pid = child.id();

    let mut stdin_pipe = if stdin_bytes.is_some() {
        let pipe = child.stdin.take();
        if let Some(p) = &pipe {
            set_nonblocking(p.as_raw_fd())?;
        }
        pipe
    } else {
        None
    };
    let stdin_data = stdin_bytes.unwrap_or(&[]);
    let mut stdin_pos = 0usize;
    if stdin_data.is_empty() {
        stdin_pipe = None;
    }

    let mut stdout_pipe = Some(
        child
            .stdout
            .take()
            .ok_or_else(|| format!("{label}: stdout pipe unavailable"))?,
    );
    let mut stderr_pipe = Some(
        child
            .stderr
            .take()
            .ok_or_else(|| format!("{label}: stderr pipe unavailable"))?,
    );
    if let Some(p) = &stdout_pipe {
        set_nonblocking(p.as_raw_fd())?;
    }
    if let Some(p) = &stderr_pipe {
        set_nonblocking(p.as_raw_fd())?;
    }

    let mut stdout_buf = Vec::new();
    let mut stderr_buf = Vec::new();
    let mut stdout_truncated = false;
    let mut stderr_truncated = false;
    let mut exit_status: Option<ExitStatus> = None;

    let deadline = timeout.map(|timeout| Instant::now() + timeout);

    loop {
        if exit_status.is_none() {
            match child.try_wait() {
                Ok(Some(st)) => exit_status = Some(st),
                Ok(None) => {}
                Err(e) => {
                    drop(stdin_pipe.take());
                    drop(stdout_pipe.take());
                    drop(stderr_pipe.take());
                    kill_process_group(child_pid);
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("wait {label}: {e}"));
                }
            }
        }

        if exit_status.is_some()
            && stdin_pipe.is_none()
            && stdout_pipe.is_none()
            && stderr_pipe.is_none()
        {
            break;
        }

        let remaining = deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
        let cancelled = command_cancelled();
        if cancelled || remaining.is_some_and(|duration| duration.is_zero()) {
            // Immediately close all local Sirius pipe descriptors before killing the process group.
            let waiting_on_pipes = exit_status.is_some();
            drop(stdin_pipe.take());
            drop(stdout_pipe.take());
            drop(stderr_pipe.take());
            kill_process_group(child_pid);
            if exit_status.is_none() {
                let _ = child.kill();
                let _ = child.wait();
            }
            let timeout_secs = timeout.unwrap_or_default().as_secs();
            return Err(if cancelled {
                format!("{label} cancelled")
            } else if waiting_on_pipes {
                format!(
                    "{label} timed out after {timeout_secs}s waiting for subprocess I/O pipes to close (descendant process may still hold pipe open)"
                )
            } else {
                format!("{label} timed out after {timeout_secs}s and was terminated")
            });
        }

        let poll_wait = remaining
            .unwrap_or(Duration::MAX)
            .min(Duration::from_millis(25));

        let mut pollfds = Vec::with_capacity(3);
        let stdin_slot = stdin_pipe.as_ref().map(|p| {
            let idx = pollfds.len();
            pollfds.push(libc::pollfd {
                fd: p.as_raw_fd(),
                events: libc::POLLOUT,
                revents: 0,
            });
            idx
        });
        let stdout_slot = stdout_pipe.as_ref().map(|p| {
            let idx = pollfds.len();
            pollfds.push(libc::pollfd {
                fd: p.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
            idx
        });
        let stderr_slot = stderr_pipe.as_ref().map(|p| {
            let idx = pollfds.len();
            pollfds.push(libc::pollfd {
                fd: p.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            });
            idx
        });

        if pollfds.is_empty() {
            thread::sleep(poll_wait.min(Duration::from_millis(20)));
            continue;
        }

        let poll_ms = poll_wait.as_millis().clamp(1, 25) as libc::c_int;
        // SAFETY: `pollfds` is a valid contiguous slice of `libc::pollfd` structs initialized with
        // currently open child pipe descriptors and length matching `pollfds.len()`.
        let rc =
            unsafe { libc::poll(pollfds.as_mut_ptr(), pollfds.len() as libc::nfds_t, poll_ms) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            drop(stdin_pipe.take());
            drop(stdout_pipe.take());
            drop(stderr_pipe.take());
            kill_process_group(child_pid);
            if exit_status.is_none() {
                let _ = child.kill();
                let _ = child.wait();
            }
            return Err(format!("poll {label}: {err}"));
        }
        if rc == 0 {
            continue;
        }

        if let Some(idx) = stdin_slot {
            let rev = pollfds[idx].revents;
            if rev != 0 {
                let mut close_stdin = (rev & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0;
                if !close_stdin && (rev & libc::POLLOUT) != 0 {
                    if let Some(pipe) = stdin_pipe.as_mut() {
                        loop {
                            if stdin_pos >= stdin_data.len() {
                                close_stdin = true;
                                break;
                            }
                            match pipe.write(&stdin_data[stdin_pos..]) {
                                Ok(0) => {
                                    close_stdin = true;
                                    break;
                                }
                                Ok(n) => {
                                    stdin_pos += n;
                                }
                                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
                                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {
                                    continue
                                }
                                Err(_) => {
                                    close_stdin = true;
                                    break;
                                }
                            }
                        }
                    }
                }
                if close_stdin {
                    stdin_pipe = None;
                }
            }
        }

        if let Some(idx) = stdout_slot {
            if pollfds[idx].revents != 0 {
                let done = stdout_pipe
                    .as_mut()
                    .map(|p| {
                        drain_nonblocking_pipe(
                            p,
                            &mut stdout_buf,
                            max_stdout_bytes,
                            &mut stdout_truncated,
                        )
                    })
                    .unwrap_or(true);
                if done {
                    stdout_pipe = None;
                }
            }
        }

        if let Some(idx) = stderr_slot {
            if pollfds[idx].revents != 0 {
                let done = stderr_pipe
                    .as_mut()
                    .map(|p| {
                        drain_nonblocking_pipe(
                            p,
                            &mut stderr_buf,
                            max_stderr_bytes,
                            &mut stderr_truncated,
                        )
                    })
                    .unwrap_or(true);
                if done {
                    stderr_pipe = None;
                }
            }
        }
    }

    let status =
        exit_status.ok_or_else(|| format!("{label}: subprocess exit status unavailable"))?;
    Ok(BoundedCommandOutput {
        status,
        stdout: stdout_buf,
        stderr: stderr_buf,
        stdout_truncated,
        stderr_truncated,
    })
}

/// Non-Unix fallback for `run_bounded_command`.
#[cfg(not(unix))]
pub fn run_bounded_command(
    cmd: &mut Command,
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
    max_stdout_bytes: usize,
    max_stderr_bytes: usize,
    label: &str,
) -> Result<BoundedCommandOutput, String> {
    cmd.stdin(if stdin_bytes.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| format!("spawn {label}: {e}"))?;

    let stdin_rx = if let (Some(bytes), Some(mut stdin)) = (stdin_bytes, child.stdin.take()) {
        let owned = bytes.to_vec();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let _ = stdin.write_all(&owned);
            drop(stdin);
            let _ = tx.send(());
        });
        Some(rx)
    } else {
        None
    };

    let stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| format!("{label}: stdout pipe unavailable"))?;
    let stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| format!("{label}: stderr pipe unavailable"))?;

    let (out_tx, out_rx) = mpsc::channel();
    thread::spawn(move || {
        let res = read_bounded_pipe(stdout_pipe, max_stdout_bytes);
        let _ = out_tx.send(res);
    });

    let (err_tx, err_rx) = mpsc::channel();
    thread::spawn(move || {
        let res = read_bounded_pipe(stderr_pipe, max_stderr_bytes);
        let _ = err_tx.send(res);
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "{label} timed out after {}s and was terminated",
                        timeout.as_secs()
                    ));
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("wait {label}: {e}"));
            }
        }
    };

    let recv_within = |rx: &mpsc::Receiver<(Vec<u8>, bool)>,
                       stream_name: &str|
     -> Result<(Vec<u8>, bool), String> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(remaining) {
            Ok(pair) => Ok(pair),
            Err(mpsc::RecvTimeoutError::Timeout) => Err(format!(
                "{label} timed out after {}s waiting for {stream_name} to close",
                timeout.as_secs()
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => Ok((Vec::new(), false)),
        }
    };

    let (stdout, stdout_truncated) = recv_within(&out_rx, "stdout")?;
    let (stderr, stderr_truncated) = recv_within(&err_rx, "stderr")?;

    if let Some(rx) = stdin_rx {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if let Err(mpsc::RecvTimeoutError::Timeout) = rx.recv_timeout(remaining) {
            return Err(format!(
                "{label} timed out after {}s waiting for stdin writer to finish",
                timeout.as_secs()
            ));
        }
    }

    Ok(BoundedCommandOutput {
        status,
        stdout,
        stderr,
        stdout_truncated,
        stderr_truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn validates_strict_snapshot_ids_and_rejects_paths() {
        assert!(validate_snapshot_id("SNAP-clean", SnapshotKind::Check).is_ok());
        assert!(validate_snapshot_id("SNAP-0123456789ab", SnapshotKind::Check).is_ok());
        assert!(validate_snapshot_id("TEST-clean", SnapshotKind::Test).is_ok());
        assert!(validate_snapshot_id("TEST-abcdef012345", SnapshotKind::Test).is_ok());

        for bad in [
            "/workspace/example/.sirius-artifacts/snapshots/SNAP-clean",
            "../SNAP-clean",
            "SNAP-clean/../../etc/passwd",
            "TEST-clean",
            "SNAP-UPPERCASE123",
            "SNAP-short",
            "",
        ] {
            assert!(
                validate_snapshot_id(bad, SnapshotKind::Check).is_err(),
                "expected check snapshot id {bad:?} to be rejected"
            );
        }
    }

    #[test]
    fn confines_workspace_scopes_and_rejects_absolute_traversal_and_symlinks() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let ws = std::env::temp_dir().join(format!("sirius_policy_ws_{nanos}"));
        let outside = std::env::temp_dir().join(format!("sirius_policy_out_{nanos}"));
        fs::create_dir_all(ws.join("src")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(ws.join("src/lib.rs"), "pub fn ok() {}\n").unwrap();
        fs::write(outside.join("secret.rs"), "pub fn secret() {}\n").unwrap();

        assert_eq!(
            resolve_confined_scope(&ws, "src/lib.rs").unwrap(),
            "src/lib.rs"
        );
        assert_eq!(resolve_confined_scope(&ws, "./src/").unwrap(), "src");
        assert!(resolve_confined_scope(&ws, "/etc/passwd").is_err());
        assert!(resolve_confined_scope(&ws, outside.to_str().unwrap()).is_err());
        assert!(resolve_confined_scope(&ws, "../escape.rs").is_err());
        assert!(resolve_confined_scope(&ws, "src/../../escape.rs").is_err());

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(outside.join("secret.rs"), ws.join("src/escape_link.rs")).unwrap();
            assert!(
                resolve_confined_scope(&ws, "src/escape_link.rs").is_err(),
                "symlink pointing outside workspace must be rejected"
            );
        }

        let _ = fs::remove_dir_all(&ws);
        let _ = fs::remove_dir_all(&outside);
    }

    #[cfg(unix)]
    #[test]
    fn bounded_command_terminates_sleeping_child_and_caps_oversized_output() {
        let mut sleep_cmd = Command::new("sh");
        sleep_cmd.args(["-c", "sleep 30"]);
        let t0 = Instant::now();
        let err = run_bounded_command(
            &mut sleep_cmd,
            None,
            Duration::from_millis(300),
            1024,
            1024,
            "sleep-test",
        )
        .unwrap_err();
        assert!(
            err.contains("timed out"),
            "expected timeout error, got: {err}"
        );
        assert!(t0.elapsed() < Duration::from_secs(3));

        let mut noisy = Command::new("sh");
        noisy.args(["-c", "head -c 50000 /dev/zero | tr '\\0' 'a'"]);
        let out = run_bounded_command(
            &mut noisy,
            None,
            Duration::from_secs(5),
            1024,
            1024,
            "noisy-test",
        )
        .unwrap();
        assert!(out.stdout_truncated);
        assert_eq!(out.stdout.len(), 1024);

        // Direct child prints output and exits immediately, leaving a forked descendant holding
        // stdout/stderr/stdin open — deadline must STILL fire and never hang past timeout!
        let mut fork_cmd = Command::new("sh");
        fork_cmd.args(["-c", "sleep 30 & echo '{\"ok\":true}'; exit 0"]);
        let t_fork = Instant::now();
        let err_fork = run_bounded_command(
            &mut fork_cmd,
            Some(b"{\"op\":\"sigs\"}\n"),
            Duration::from_millis(300),
            1024,
            1024,
            "fork-descendant-test",
        )
        .unwrap_err();
        assert!(
            err_fork.contains("timed out"),
            "expected forked-descendant pipe timeout, got: {err_fork}"
        );
        assert!(
            t_fork.elapsed() < Duration::from_secs(3),
            "forked descendant exceeded deadline: {:?}",
            t_fork.elapsed()
        );
    }
}
