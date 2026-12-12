use crate::policy::{validate_snapshot_id, SnapshotKind};
use crate::protocol::{
    CheckReport, DevelishSourceAnchor, DevelishToolResult, DiagnosticEntry, ProfileReport,
    SnapshotDelta, TestFailure, TestReport, TrustReport,
};
use crate::root::{verify_root_identity, RootDirHandle, RootIdentity, WorkspaceRoot};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
#[cfg(not(unix))]
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

pub const ARTIFACTS_DIR: &str = ".sirius-artifacts";
const MAX_SNAPSHOT_BYTES: u64 = 16 * 1024 * 1024;

static RUN_LOG_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticSnapshot {
    pub snapshot_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_key: Option<String>,
    pub fingerprints: Vec<String>,
}

fn unique_run_log_name() -> String {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let seq = RUN_LOG_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("run-{millis}-{}-{seq}.log", std::process::id())
}

pub fn short_sha256(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for p in parts {
        hasher.update(p.as_bytes());
        hasher.update(b"\0");
    }
    let digest = hex::encode(hasher.finalize());
    digest[..12].to_string()
}

/// Computes a short 12-hex SHA-256 content hash for raw bytes.
pub fn bytes_short_sha256(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hex::encode(hasher.finalize());
    digest[..12].to_string()
}

/// Computes a short 12-hex SHA-256 content hash for a file on disk (freshness anchor for swarms).
pub fn file_short_sha256(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    Some(bytes_short_sha256(&bytes))
}

/// Line-shift-resilient diagnostic fingerprint so editing lines above an unchanged error
/// still classifies it as persistent across `--since` repair turns.
pub fn diagnostic_fingerprint(
    lang: &str,
    severity: &str,
    code: Option<&str>,
    file: Option<&str>,
    _line: Option<usize>,
    message: &str,
) -> String {
    short_sha256(&[
        lang,
        severity,
        code.unwrap_or(""),
        file.unwrap_or(""),
        message.trim(),
    ])
}

pub fn compute_snapshot_id(diagnostics: &[DiagnosticEntry]) -> String {
    compute_snapshot_id_with_context(diagnostics, None)
}

/// Computes a deterministic snapshot ID preserving diagnostic multiplicity (no dedup)
/// and distinguishing non-default verification contexts (scopes/languages).
pub fn compute_snapshot_id_with_context(
    diagnostics: &[DiagnosticEntry],
    context_key: Option<&str>,
) -> String {
    let mut fps: Vec<&str> = diagnostics.iter().map(|d| d.fingerprint.as_str()).collect();
    fps.sort_unstable();
    let is_scoped = context_key.is_some_and(|k| !k.is_empty());
    if fps.is_empty() && !is_scoped {
        return "SNAP-clean".to_string();
    }
    let mut hasher = Sha256::new();
    if let Some(ctx) = context_key {
        if !ctx.is_empty() {
            hasher.update(b"ctx:");
            hasher.update(ctx.as_bytes());
            hasher.update(b"\n");
        }
    }
    if fps.is_empty() {
        hasher.update(b"clean\n");
    } else {
        for fp in fps {
            hasher.update(fp.as_bytes());
            hasher.update(b"\n");
        }
    }
    let digest = hex::encode(hasher.finalize());
    format!("SNAP-{}", &digest[..12])
}

fn validate_single_segment(name: &str, label: &str) -> Result<(), String> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return Err(format!("invalid {label} name {name:?}"));
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct RootBinding<'a> {
    root: &'a Path,
    handle: Option<&'a RootDirHandle>,
    expected_identity: Option<RootIdentity>,
}

impl<'a> RootBinding<'a> {
    fn path_only(root: &'a Path) -> Self {
        Self {
            root,
            handle: None,
            expected_identity: None,
        }
    }

    fn from_workspace(ws: &'a WorkspaceRoot) -> Self {
        Self {
            root: &ws.root,
            handle: ws.root_handle.as_ref(),
            expected_identity: ws.root_identity,
        }
    }
}

/// Directory handle pinned to a validated artifact subdirectory inside the workspace root.
/// On Unix, holds an `OwnedFd` opened with `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` and performs
/// all reads, exclusive temp-file creates, and atomic renames via `openat`/`renameat`/`unlinkat`
/// relative to that inode — eliminating check/use directory-swap TOCTOU races.
#[cfg(unix)]
struct ConfinedDir {
    fd: std::os::fd::OwnedFd,
}

#[cfg(unix)]
impl ConfinedDir {
    fn to_cstring(s: &str) -> Result<std::ffi::CString, String> {
        std::ffi::CString::new(s).map_err(|_| format!("invalid NUL byte in path segment {s:?}"))
    }

    fn open_root(
        root: &Path,
        expected_identity: Option<RootIdentity>,
    ) -> Result<std::os::fd::OwnedFd, String> {
        use crate::unix_fd;
        use std::os::fd::AsFd;
        use std::os::unix::ffi::OsStrExt;

        let (target_path, nofollow) = if expected_identity.is_some() {
            // Workspace root was already canonicalized at command start; open without following
            // symlinks so a post-discovery symlink replacement fails closed immediately.
            (root.to_path_buf(), true)
        } else {
            let canon_root = fs::canonicalize(root).map_err(|e| {
                format!(
                    "canonicalize workspace root {} for artifacts: {e}",
                    root.display()
                )
            })?;
            (canon_root, false)
        };

        let c_root = std::ffi::CString::new(target_path.as_os_str().as_bytes())
            .map_err(|_| format!("invalid NUL byte in root path {}", target_path.display()))?;
        let owned = unix_fd::open_dir(&c_root, nofollow).map_err(|err| {
            if expected_identity.is_some()
                && matches!(err.raw_os_error(), Some(libc::ELOOP) | Some(libc::ENOTDIR))
            {
                format!(
                    "workspace root {} was replaced by a symlink or non-directory during execution",
                    target_path.display()
                )
            } else {
                format!(
                    "open workspace root {} for artifacts: {err}",
                    target_path.display()
                )
            }
        })?;

        if let Some(expected) = expected_identity {
            let stat = unix_fd::fstat(owned.as_fd()).map_err(|err| {
                format!(
                    "stat workspace root {} for artifacts: {err}",
                    target_path.display()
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
                    target_path.display(),
                    expected.dev,
                    expected.ino,
                    actual.dev,
                    actual.ino
                ));
            }
        }

        Ok(owned)
    }

    fn open_child_dir(
        parent: std::os::fd::BorrowedFd<'_>,
        name: &str,
        create: bool,
    ) -> Result<Option<std::os::fd::OwnedFd>, String> {
        use crate::unix_fd;
        validate_single_segment(name, "artifact directory")?;
        let c_name = Self::to_cstring(name)?;

        if create {
            if let Err(err) = unix_fd::mkdirat(parent, &c_name, 0o755) {
                if err.raw_os_error() != Some(libc::EEXIST) {
                    return Err(format!("create artifact dir {name:?}: {err}"));
                }
            }
        }

        match unix_fd::openat_dir_nofollow(parent, &c_name) {
            Ok(owned) => Ok(Some(owned)),
            Err(err) => match err.raw_os_error() {
                Some(libc::ENOENT) if !create => Ok(None),
                Some(libc::ELOOP) | Some(libc::ENOTDIR) => Err(format!(
                    "refusing unsafe artifact directory {name:?} (must be a real directory inside workspace, not a symlink)"
                )),
                _ => Err(format!("open artifact dir {name:?}: {err}")),
            },
        }
    }

    fn open_artifact_subdir(
        binding: RootBinding<'_>,
        subdir: &str,
        create: bool,
    ) -> Result<Option<Self>, String> {
        use std::os::fd::AsFd;
        if let Some(handle) = binding.handle {
            // Fail closed if the workspace pathname was replaced by a symlink or another
            // real directory since `discover_root` bound this handle.
            verify_root_identity(binding.root, handle.identity())?;
            // Perform all child directory ops directly off the originally bound root fd
            // so there is zero pathname reopen window for `.sirius-artifacts`.
            let Some(art_fd) = Self::open_child_dir(handle.as_fd(), ARTIFACTS_DIR, create)? else {
                return Ok(None);
            };
            let Some(sub_fd) = Self::open_child_dir(art_fd.as_fd(), subdir, create)? else {
                return Ok(None);
            };
            return Ok(Some(Self { fd: sub_fd }));
        }

        let root_fd = Self::open_root(binding.root, binding.expected_identity)?;
        let Some(art_fd) = Self::open_child_dir(root_fd.as_fd(), ARTIFACTS_DIR, create)? else {
            return Ok(None);
        };
        let Some(sub_fd) = Self::open_child_dir(art_fd.as_fd(), subdir, create)? else {
            return Ok(None);
        };
        Ok(Some(Self { fd: sub_fd }))
    }

    fn atomic_write_str(&self, file_name: &str, content: &str) -> Result<(), String> {
        use crate::unix_fd;
        use std::io::Write;
        use std::os::fd::AsFd;
        validate_single_segment(file_name, "artifact file")?;

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = RUN_LOG_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(".{file_name}.tmp-{}-{nanos}-{seq}", std::process::id());
        let c_tmp = Self::to_cstring(&tmp_name)?;
        let c_final = Self::to_cstring(file_name)?;

        let owned = unix_fd::openat_create_excl_nofollow(self.fd.as_fd(), &c_tmp, 0o644)
            .map_err(|err| format!("create temp file {tmp_name:?}: {err}"))?;
        let mut file = fs::File::from(owned);
        if let Err(err) = file.write_all(content.as_bytes()) {
            drop(file);
            let _ = unix_fd::unlinkat(self.fd.as_fd(), &c_tmp);
            return Err(format!("write temp file {tmp_name:?}: {err}"));
        }
        drop(file);

        if let Err(err) = unix_fd::renameat(self.fd.as_fd(), &c_tmp, self.fd.as_fd(), &c_final) {
            let _ = unix_fd::unlinkat(self.fd.as_fd(), &c_tmp);
            return Err(format!("replace {file_name:?}: {err}"));
        }
        Ok(())
    }

    fn read_regular_file_to_string(&self, file_name: &str) -> Result<Option<String>, String> {
        use crate::unix_fd;
        use std::io::Read;
        use std::os::fd::AsFd;
        validate_single_segment(file_name, "snapshot file")?;
        let c_name = Self::to_cstring(file_name)?;

        // Include O_NONBLOCK so opening a FIFO / special file never blocks before fstat rejects it.
        let owned = match unix_fd::openat_file_readonly_nofollow_nonblock(self.fd.as_fd(), &c_name)
        {
            Ok(fd) => fd,
            Err(err) => match err.raw_os_error() {
                Some(libc::ENOENT) => return Ok(None),
                Some(libc::ELOOP) => {
                    return Err(format!(
                        "invalid_snapshot_id: snapshot {file_name:?} must be a regular file inside workspace snapshot directory, not a symlink"
                    ));
                }
                _ => return Err(format!("read snapshot {file_name:?}: {err}")),
            },
        };

        let stat = unix_fd::fstat(owned.as_fd())
            .map_err(|err| format!("stat snapshot {file_name:?}: {err}"))?;
        if (stat.st_mode & libc::S_IFMT) != libc::S_IFREG {
            return Err(format!(
                "invalid_snapshot_id: snapshot {file_name:?} must be a regular file"
            ));
        }
        if stat.st_size < 0 || (stat.st_size as u64) > MAX_SNAPSHOT_BYTES {
            return Err(format!(
                "invalid_snapshot_id: snapshot {file_name:?} exceeds maximum allowed size ({MAX_SNAPSHOT_BYTES} bytes)"
            ));
        }

        let file = fs::File::from(owned);
        let mut raw = String::new();
        file.take(MAX_SNAPSHOT_BYTES + 1)
            .read_to_string(&mut raw)
            .map_err(|e| format!("read snapshot {file_name:?}: {e}"))?;
        if (raw.len() as u64) > MAX_SNAPSHOT_BYTES {
            return Err(format!(
                "invalid_snapshot_id: snapshot {file_name:?} exceeds maximum allowed size ({MAX_SNAPSHOT_BYTES} bytes)"
            ));
        }
        Ok(Some(raw))
    }
}

#[cfg(not(unix))]
struct ConfinedDir {
    dir: PathBuf,
    canon_root: PathBuf,
}

#[cfg(not(unix))]
impl ConfinedDir {
    fn open_artifact_subdir(
        binding: RootBinding<'_>,
        subdir: &str,
        create: bool,
    ) -> Result<Option<Self>, String> {
        let root = binding.root;
        validate_single_segment(subdir, "artifact directory")?;
        let canon_root = fs::canonicalize(root).map_err(|e| {
            format!(
                "canonicalize workspace root {} for artifacts: {e}",
                root.display()
            )
        })?;
        let art = canon_root.join(ARTIFACTS_DIR);
        let sub = art.join(subdir);
        if !sub.exists() {
            if !create {
                return Ok(None);
            }
            fs::create_dir_all(&sub).map_err(|e| format!("create artifact dir: {e}"))?;
        }
        let canon_sub = fs::canonicalize(&sub).map_err(|e| format!("canonicalize dir: {e}"))?;
        if !canon_sub.starts_with(&canon_root) {
            return Err(format!(
                "refusing artifact directory {} outside workspace root",
                sub.display()
            ));
        }
        Ok(Some(Self {
            dir: canon_sub,
            canon_root,
        }))
    }

    fn atomic_write_str(&self, file_name: &str, content: &str) -> Result<(), String> {
        validate_single_segment(file_name, "artifact file")?;
        let target = self.dir.join(file_name);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = RUN_LOG_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = self.dir.join(format!(
            ".{file_name}.tmp-{}-{nanos}-{seq}",
            std::process::id()
        ));
        fs::write(&tmp, content).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        fs::rename(&tmp, &target).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("replace {}: {e}", target.display())
        })
    }

    fn read_regular_file_to_string(&self, file_name: &str) -> Result<Option<String>, String> {
        validate_single_segment(file_name, "snapshot file")?;
        let path = self.dir.join(file_name);
        if !path.exists() {
            return Ok(None);
        }
        let canon = fs::canonicalize(&path).map_err(|e| format!("read snapshot: {e}"))?;
        if !canon.starts_with(&self.canon_root) {
            return Err(format!(
                "invalid_snapshot_id: snapshot {file_name:?} escapes workspace root"
            ));
        }
        fs::read_to_string(&canon)
            .map(Some)
            .map_err(|e| format!("read snapshot: {e}"))
    }
}

pub fn save_check_artifact_and_snapshot(
    root: &Path,
    snapshot_id: &str,
    diagnostics: &[DiagnosticEntry],
    raw_log: &str,
) -> Result<String, String> {
    save_check_artifact_and_snapshot_with_context(root, snapshot_id, None, diagnostics, raw_log)
}

fn save_check_artifact_and_snapshot_inner<F: FnOnce()>(
    binding: RootBinding<'_>,
    snapshot_id: &str,
    context_key: Option<&str>,
    diagnostics: &[DiagnosticEntry],
    raw_log: &str,
    before_snapshot_write: F,
) -> Result<String, String> {
    let valid_id = validate_snapshot_id(snapshot_id, SnapshotKind::Check)?;
    let run_dir = ConfinedDir::open_artifact_subdir(binding, &format!("check-{valid_id}"), true)?
        .ok_or_else(|| "failed to open check artifact directory".to_string())?;
    let snap_dir = ConfinedDir::open_artifact_subdir(binding, "snapshots", true)?
        .ok_or_else(|| "failed to open snapshots directory".to_string())?;

    let log_name = unique_run_log_name();
    run_dir
        .atomic_write_str(&log_name, raw_log)
        .map_err(|e| format!("write raw log: {e}"))?;

    before_snapshot_write();

    let snapshot = DiagnosticSnapshot {
        snapshot_id: valid_id.to_string(),
        context_key: context_key.map(ToOwned::to_owned),
        fingerprints: diagnostics.iter().map(|d| d.fingerprint.clone()).collect(),
    };
    let snap_json =
        serde_json::to_string_pretty(&snapshot).map_err(|e| format!("serialize snapshot: {e}"))?;
    snap_dir
        .atomic_write_str(&format!("{valid_id}.json"), &snap_json)
        .map_err(|e| format!("write snapshot: {e}"))?;

    Ok(format!("{ARTIFACTS_DIR}/check-{valid_id}/{log_name}"))
}

pub fn save_check_artifact_and_snapshot_with_context(
    root: &Path,
    snapshot_id: &str,
    context_key: Option<&str>,
    diagnostics: &[DiagnosticEntry],
    raw_log: &str,
) -> Result<String, String> {
    save_check_artifact_and_snapshot_inner(
        RootBinding::path_only(root),
        snapshot_id,
        context_key,
        diagnostics,
        raw_log,
        || {},
    )
}

pub fn save_check_artifact_and_snapshot_for_workspace(
    ws: &WorkspaceRoot,
    snapshot_id: &str,
    context_key: Option<&str>,
    diagnostics: &[DiagnosticEntry],
    raw_log: &str,
) -> Result<String, String> {
    save_check_artifact_and_snapshot_inner(
        RootBinding::from_workspace(ws),
        snapshot_id,
        context_key,
        diagnostics,
        raw_log,
        || {},
    )
}

fn compute_multiset_delta<T: Clone, F: Fn(&T) -> &str>(
    since_id: &str,
    prev_fps: &[String],
    current: &[T],
    fp_of: F,
) -> (SnapshotDelta, Vec<T>) {
    let mut prev_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for fp in prev_fps {
        *prev_counts.entry(fp.as_str()).or_insert(0) += 1;
    }

    let mut curr_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for item in current {
        *curr_counts.entry(fp_of(item)).or_insert(0) += 1;
    }

    let mut resolved_fingerprints = Vec::new();
    for (fp, &p_cnt) in &prev_counts {
        let c_cnt = curr_counts.get(fp).copied().unwrap_or(0);
        if p_cnt > c_cnt {
            for _ in 0..(p_cnt - c_cnt) {
                resolved_fingerprints.push((*fp).to_string());
            }
        }
    }

    let mut rem_prev = prev_counts;
    let mut persistent_count = 0usize;
    let mut new_items = Vec::new();
    for item in current {
        let fp = fp_of(item);
        if let Some(rem) = rem_prev.get_mut(fp) {
            if *rem > 0 {
                *rem -= 1;
                persistent_count += 1;
                continue;
            }
        }
        new_items.push(item.clone());
    }

    let delta = SnapshotDelta {
        since: since_id.to_string(),
        resolved_count: resolved_fingerprints.len(),
        new_count: new_items.len(),
        persistent_count,
        resolved_fingerprints,
    };
    (delta, new_items)
}

pub fn compute_snapshot_delta(
    root: &Path,
    since_id: &str,
    current: &[DiagnosticEntry],
) -> Result<(SnapshotDelta, Vec<DiagnosticEntry>), String> {
    compute_snapshot_delta_for_context(root, since_id, None, current)
}

fn compute_snapshot_delta_inner(
    binding: RootBinding<'_>,
    since_id: &str,
    expected_context_key: Option<&str>,
    current: &[DiagnosticEntry],
) -> Result<(SnapshotDelta, Vec<DiagnosticEntry>), String> {
    let valid_id = validate_snapshot_id(since_id, SnapshotKind::Check)?;
    let Some(snaps_dir) = ConfinedDir::open_artifact_subdir(binding, "snapshots", false)
        .map_err(|e| format!("invalid_snapshot_id: {e}"))?
    else {
        return Err(format!(
            "reset_required: unknown snapshot_id {valid_id:?}; re-run `sirius check` without --since"
        ));
    };
    let Some(raw) = snaps_dir.read_regular_file_to_string(&format!("{valid_id}.json"))? else {
        return Err(format!(
            "reset_required: unknown snapshot_id {valid_id:?}; re-run `sirius check` without --since"
        ));
    };
    let prev: DiagnosticSnapshot =
        serde_json::from_str(&raw).map_err(|e| format!("parse snapshot: {e}"))?;

    if prev.snapshot_id != valid_id {
        return Err(format!(
            "invalid_snapshot_id: snapshot file for {valid_id:?} has mismatched internal id {:?}",
            prev.snapshot_id
        ));
    }

    if prev.context_key.as_deref() != expected_context_key {
        return Err(format!(
            "reset_required: snapshot {valid_id:?} was captured for verification context {:?}, which does not match current context {expected_context_key:?}; re-run `sirius check` without --since",
            prev.context_key
        ));
    }

    Ok(compute_multiset_delta(
        valid_id,
        &prev.fingerprints,
        current,
        |d| d.fingerprint.as_str(),
    ))
}

pub fn compute_snapshot_delta_for_context(
    root: &Path,
    since_id: &str,
    expected_context_key: Option<&str>,
    current: &[DiagnosticEntry],
) -> Result<(SnapshotDelta, Vec<DiagnosticEntry>), String> {
    compute_snapshot_delta_inner(
        RootBinding::path_only(root),
        since_id,
        expected_context_key,
        current,
    )
}

pub fn compute_snapshot_delta_for_workspace(
    ws: &WorkspaceRoot,
    since_id: &str,
    expected_context_key: Option<&str>,
    current: &[DiagnosticEntry],
) -> Result<(SnapshotDelta, Vec<DiagnosticEntry>), String> {
    compute_snapshot_delta_inner(
        RootBinding::from_workspace(ws),
        since_id,
        expected_context_key,
        current,
    )
}

pub fn develish_truncate(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = trimmed.chars().take(keep).collect();
    out.push('…');
    out
}

pub fn develish_bounded_strings<'a, I>(items: I, max_items: usize, max_chars: usize) -> Vec<String>
where
    I: IntoIterator<Item = &'a str>,
{
    let mut out = Vec::new();
    for item in items {
        let clean = develish_truncate(item, max_chars);
        if !clean.is_empty() && !out.contains(&clean) {
            out.push(clean);
            if out.len() >= max_items {
                break;
            }
        }
    }
    out
}

pub fn develish_path_anchor(path: &str, line: Option<usize>) -> DevelishSourceAnchor {
    DevelishSourceAnchor {
        path: Some(develish_truncate(path, 600)),
        symbol: None,
        revision: None,
        span: line.map(|l| format!("L{l}")),
        digest: None,
    }
}

pub fn check_report_to_develish_receipt(report: &CheckReport) -> DevelishToolResult {
    let mut affected_paths = BTreeSet::new();
    let mut source_anchors = Vec::new();
    let mut diagnostics = Vec::new();

    let mut summary_row = BTreeMap::new();
    summary_row.insert("kind".to_string(), serde_json::json!("summary"));
    summary_row.insert(
        "error_count".to_string(),
        serde_json::json!(report.error_count),
    );
    summary_row.insert(
        "warning_count".to_string(),
        serde_json::json!(report.warning_count),
    );
    summary_row.insert(
        "snapshot_id".to_string(),
        serde_json::json!(develish_truncate(&report.snapshot_id, 160)),
    );
    if !report.status.is_empty() {
        summary_row.insert(
            "status".to_string(),
            serde_json::json!(develish_truncate(&report.status, 100)),
        );
    }
    if !report.invocation_errors.is_empty() {
        summary_row.insert(
            "invocation_errors".to_string(),
            serde_json::json!(develish_bounded_strings(
                report.invocation_errors.iter().map(String::as_str),
                10,
                300,
            )),
        );
    }
    if !report.warnings.is_empty() {
        summary_row.insert(
            "warnings".to_string(),
            serde_json::json!(develish_bounded_strings(
                report.warnings.iter().map(String::as_str),
                10,
                300,
            )),
        );
    }
    diagnostics.push(summary_row);

    for diag in &report.diagnostics {
        if let Some(file) = &diag.file {
            affected_paths.insert(file.clone());
            let anchor = develish_path_anchor(file, diag.line);
            if source_anchors.len() < 12 && !source_anchors.contains(&anchor) {
                source_anchors.push(anchor);
            }
        }
        if diagnostics.len() < 16 {
            let mut row = BTreeMap::new();
            row.insert("kind".to_string(), serde_json::json!("diagnostic"));
            row.insert(
                "severity".to_string(),
                serde_json::json!(format!("{:?}", diag.severity).to_ascii_lowercase()),
            );
            if let Some(code) = &diag.code {
                row.insert(
                    "code".to_string(),
                    serde_json::json!(develish_truncate(code, 100)),
                );
            }
            if let Some(file) = &diag.file {
                row.insert(
                    "file".to_string(),
                    serde_json::json!(develish_truncate(file, 300)),
                );
            }
            if let Some(line) = diag.line {
                row.insert("line".to_string(), serde_json::json!(line));
            }
            row.insert(
                "message".to_string(),
                serde_json::json!(develish_truncate(&diag.message, 450)),
            );
            diagnostics.push(row);
        }
    }

    let outcome = if !report.ok || report.error_count > 0 {
        "fail"
    } else {
        "pass"
    };
    let status_label = if report.status.is_empty() {
        outcome
    } else {
        report.status.as_str()
    };
    let summary = develish_truncate(
        &format!(
            "sirius check [{status_label}]: {} error(s), {} warning(s) ({})",
            report.error_count, report.warning_count, report.snapshot_id
        ),
        400,
    );
    let artifact_refs = if report.artifact_ref.trim().is_empty() {
        Vec::new()
    } else {
        vec![develish_truncate(&report.artifact_ref, 500)]
    };

    DevelishToolResult {
        tool: "sirius check".to_string(),
        summary,
        outcome: outcome.to_string(),
        authority: "external_tool".to_string(),
        source: "sirius".to_string(),
        duration_ms: report.duration_ms.min(86_400_000),
        fingerprint: develish_truncate(&report.snapshot_id, 160),
        affected_paths: develish_bounded_strings(
            affected_paths.iter().map(String::as_str),
            30,
            500,
        ),
        diagnostics,
        source_anchors,
        artifact_refs,
    }
}

pub fn trust_report_to_develish_receipt(
    report: &TrustReport,
    duration_ms: u64,
) -> DevelishToolResult {
    let mut affected_paths = BTreeSet::new();
    let mut source_anchors = Vec::new();
    let mut diagnostics = Vec::new();

    for f in &report.findings {
        affected_paths.insert(f.file.clone());
        let anchor = develish_path_anchor(&f.file, Some(f.line));
        if source_anchors.len() < 12 && !source_anchors.contains(&anchor) {
            source_anchors.push(anchor);
        }
    }

    let mut summary_row = BTreeMap::new();
    summary_row.insert("kind".to_string(), serde_json::json!("summary"));
    summary_row.insert("diff_only".to_string(), serde_json::json!(report.diff_only));
    summary_row.insert(
        "added_count".to_string(),
        serde_json::json!(report.added_count),
    );
    summary_row.insert(
        "existing_count".to_string(),
        serde_json::json!(report.existing_count),
    );
    if !report.by_category.is_empty() {
        let cats: Vec<String> = report
            .by_category
            .iter()
            .take(10)
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        summary_row.insert("categories".to_string(), serde_json::json!(cats));
    }
    if report.incomplete || !report.warnings.is_empty() {
        summary_row.insert("status".to_string(), serde_json::json!("incomplete"));
        summary_row.insert("incomplete".to_string(), serde_json::json!(true));
        summary_row.insert(
            "warnings".to_string(),
            serde_json::json!(develish_bounded_strings(
                report.warnings.iter().map(String::as_str),
                10,
                300,
            )),
        );
    }
    diagnostics.push(summary_row);

    for f in report.findings.iter().take(15) {
        let mut row = BTreeMap::new();
        row.insert("kind".to_string(), serde_json::json!("trust_finding"));
        row.insert(
            "category".to_string(),
            serde_json::json!(f.category.as_str()),
        );
        row.insert(
            "file".to_string(),
            serde_json::json!(develish_truncate(&f.file, 300)),
        );
        row.insert("line".to_string(), serde_json::json!(f.line));
        row.insert(
            "reason".to_string(),
            serde_json::json!(develish_truncate(&f.reason, 450)),
        );
        diagnostics.push(row);
    }

    let mut fp_parts: Vec<String> = report
        .findings
        .iter()
        .map(|f| format!("{}:{}:{}", f.file, f.line, f.category.as_str()))
        .collect();
    if report.incomplete || !report.warnings.is_empty() {
        fp_parts.push("incomplete:true".to_string());
        for w in &report.warnings {
            fp_parts.push(format!("warn:{w}"));
        }
    }
    let fp_refs: Vec<&str> = fp_parts.iter().map(String::as_str).collect();
    let fingerprint = if fp_refs.is_empty() {
        "TRUST-clean".to_string()
    } else {
        format!("TRUST-{}", short_sha256(&fp_refs))
    };

    // Map onto develish.work.v2 accepted outcomes: pass | fail | unknown | advisory.
    // Incomplete scans fail closed with outcome="fail" while retaining status="incomplete".
    let outcome = if report.incomplete {
        "fail"
    } else if (report.diff_only && report.added_count > 0)
        || (!report.diff_only && !report.findings.is_empty())
    {
        "advisory"
    } else {
        "pass"
    };
    let tool = if report.diff_only {
        "sirius trust --diff"
    } else {
        "sirius trust"
    };
    let summary = if report.incomplete {
        develish_truncate(
            &format!(
                "{tool} [incomplete]: {} warning(s) prevented complete scan (added={}, existing={})",
                report.warnings.len(),
                report.added_count,
                report.existing_count
            ),
            400,
        )
    } else {
        develish_truncate(
            &format!(
                "{tool} [{outcome}]: {} added, {} existing advisory hazard signal(s)",
                report.added_count, report.existing_count
            ),
            400,
        )
    };

    DevelishToolResult {
        tool: tool.to_string(),
        summary,
        outcome: outcome.to_string(),
        authority: "external_tool".to_string(),
        source: "sirius".to_string(),
        duration_ms: duration_ms.min(86_400_000),
        fingerprint,
        affected_paths: develish_bounded_strings(
            affected_paths.iter().map(String::as_str),
            30,
            500,
        ),
        diagnostics,
        source_anchors,
        artifact_refs: Vec::new(),
    }
}

pub fn compute_test_snapshot_id(failures: &[TestFailure]) -> String {
    compute_test_snapshot_id_with_context(failures, None)
}

pub fn compute_test_snapshot_id_with_context(
    failures: &[TestFailure],
    context_key: Option<&str>,
) -> String {
    let mut fps: Vec<&str> = failures.iter().map(|f| f.fingerprint.as_str()).collect();
    fps.sort_unstable();
    let is_scoped = context_key.is_some_and(|k| !k.is_empty());
    if fps.is_empty() && !is_scoped {
        return "TEST-clean".to_string();
    }
    let mut hasher = Sha256::new();
    if let Some(ctx) = context_key {
        if !ctx.is_empty() {
            hasher.update(b"ctx:");
            hasher.update(ctx.as_bytes());
            hasher.update(b"\n");
        }
    }
    if fps.is_empty() {
        hasher.update(b"clean\n");
    } else {
        for fp in fps {
            hasher.update(fp.as_bytes());
            hasher.update(b"\n");
        }
    }
    let digest = hex::encode(hasher.finalize());
    format!("TEST-{}", &digest[..12])
}

pub fn save_test_artifact_and_snapshot(
    root: &Path,
    snapshot_id: &str,
    failures: &[TestFailure],
    raw_log: &str,
) -> Result<String, String> {
    save_test_artifact_and_snapshot_with_context(root, snapshot_id, None, failures, raw_log)
}

fn save_test_artifact_and_snapshot_inner(
    binding: RootBinding<'_>,
    snapshot_id: &str,
    context_key: Option<&str>,
    failures: &[TestFailure],
    raw_log: &str,
) -> Result<String, String> {
    let valid_id = validate_snapshot_id(snapshot_id, SnapshotKind::Test)?;
    let run_dir = ConfinedDir::open_artifact_subdir(binding, &format!("test-{valid_id}"), true)?
        .ok_or_else(|| "failed to open test artifact directory".to_string())?;
    let snap_dir = ConfinedDir::open_artifact_subdir(binding, "snapshots", true)?
        .ok_or_else(|| "failed to open snapshots directory".to_string())?;

    let log_name = unique_run_log_name();
    run_dir
        .atomic_write_str(&log_name, raw_log)
        .map_err(|e| format!("write raw test log: {e}"))?;

    let snapshot = DiagnosticSnapshot {
        snapshot_id: valid_id.to_string(),
        context_key: context_key.map(ToOwned::to_owned),
        fingerprints: failures.iter().map(|f| f.fingerprint.clone()).collect(),
    };
    let snap_json = serde_json::to_string_pretty(&snapshot).map_err(|e| e.to_string())?;
    snap_dir
        .atomic_write_str(&format!("{valid_id}.json"), &snap_json)
        .map_err(|e| format!("write test snapshot: {e}"))?;

    Ok(format!("{ARTIFACTS_DIR}/test-{valid_id}/{log_name}"))
}

pub fn save_test_artifact_and_snapshot_with_context(
    root: &Path,
    snapshot_id: &str,
    context_key: Option<&str>,
    failures: &[TestFailure],
    raw_log: &str,
) -> Result<String, String> {
    save_test_artifact_and_snapshot_inner(
        RootBinding::path_only(root),
        snapshot_id,
        context_key,
        failures,
        raw_log,
    )
}

pub fn save_test_artifact_and_snapshot_for_workspace(
    ws: &WorkspaceRoot,
    snapshot_id: &str,
    context_key: Option<&str>,
    failures: &[TestFailure],
    raw_log: &str,
) -> Result<String, String> {
    save_test_artifact_and_snapshot_inner(
        RootBinding::from_workspace(ws),
        snapshot_id,
        context_key,
        failures,
        raw_log,
    )
}

pub fn compute_test_delta(
    root: &Path,
    since_id: &str,
    current: &[TestFailure],
) -> Result<(SnapshotDelta, Vec<TestFailure>), String> {
    compute_test_delta_for_context(root, since_id, None, current)
}

fn compute_test_delta_inner(
    binding: RootBinding<'_>,
    since_id: &str,
    expected_context_key: Option<&str>,
    current: &[TestFailure],
) -> Result<(SnapshotDelta, Vec<TestFailure>), String> {
    let valid_id = validate_snapshot_id(since_id, SnapshotKind::Test)?;
    let Some(snaps_dir) = ConfinedDir::open_artifact_subdir(binding, "snapshots", false)
        .map_err(|e| format!("invalid_snapshot_id: {e}"))?
    else {
        return Err(format!(
            "reset_required: unknown snapshot_id {valid_id:?}; re-run `sirius test` without --since"
        ));
    };
    let Some(raw) = snaps_dir.read_regular_file_to_string(&format!("{valid_id}.json"))? else {
        return Err(format!(
            "reset_required: unknown snapshot_id {valid_id:?}; re-run `sirius test` without --since"
        ));
    };
    let prev: DiagnosticSnapshot =
        serde_json::from_str(&raw).map_err(|e| format!("parse snapshot: {e}"))?;

    if prev.snapshot_id != valid_id {
        return Err(format!(
            "invalid_snapshot_id: snapshot file for {valid_id:?} has mismatched internal id {:?}",
            prev.snapshot_id
        ));
    }

    if prev.context_key.as_deref() != expected_context_key {
        return Err(format!(
            "reset_required: snapshot {valid_id:?} was captured for verification context {:?}, which does not match current context {expected_context_key:?}; re-run `sirius test` without --since",
            prev.context_key
        ));
    }

    Ok(compute_multiset_delta(
        valid_id,
        &prev.fingerprints,
        current,
        |f| f.fingerprint.as_str(),
    ))
}

pub fn compute_test_delta_for_context(
    root: &Path,
    since_id: &str,
    expected_context_key: Option<&str>,
    current: &[TestFailure],
) -> Result<(SnapshotDelta, Vec<TestFailure>), String> {
    compute_test_delta_inner(
        RootBinding::path_only(root),
        since_id,
        expected_context_key,
        current,
    )
}

pub fn compute_test_delta_for_workspace(
    ws: &WorkspaceRoot,
    since_id: &str,
    expected_context_key: Option<&str>,
    current: &[TestFailure],
) -> Result<(SnapshotDelta, Vec<TestFailure>), String> {
    compute_test_delta_inner(
        RootBinding::from_workspace(ws),
        since_id,
        expected_context_key,
        current,
    )
}

pub fn test_report_to_develish_receipt(report: &TestReport) -> DevelishToolResult {
    let mut affected_paths = BTreeSet::new();
    let mut source_anchors = Vec::new();
    let mut failing_names = Vec::new();
    let mut diagnostics = Vec::new();

    for f in &report.failures {
        if let Some(file) = &f.file {
            affected_paths.insert(file.clone());
            let anchor = develish_path_anchor(file, f.line);
            if source_anchors.len() < 12 && !source_anchors.contains(&anchor) {
                source_anchors.push(anchor);
            }
        }
        if failing_names.len() < 10 {
            failing_names.push(develish_truncate(&f.name, 250));
        }
    }

    let mut summary_row = BTreeMap::new();
    summary_row.insert("kind".to_string(), serde_json::json!("summary"));
    summary_row.insert("passed".to_string(), serde_json::json!(report.passed));
    summary_row.insert("failed".to_string(), serde_json::json!(report.failed));
    summary_row.insert("ignored".to_string(), serde_json::json!(report.ignored));
    summary_row.insert(
        "snapshot_id".to_string(),
        serde_json::json!(develish_truncate(&report.snapshot_id, 160)),
    );
    if !report.status.is_empty() {
        summary_row.insert(
            "status".to_string(),
            serde_json::json!(develish_truncate(&report.status, 100)),
        );
    }
    if !failing_names.is_empty() {
        summary_row.insert(
            "failing_tests".to_string(),
            serde_json::json!(failing_names),
        );
    }
    if !report.warnings.is_empty() {
        summary_row.insert(
            "warnings".to_string(),
            serde_json::json!(develish_bounded_strings(
                report.warnings.iter().map(String::as_str),
                10,
                300,
            )),
        );
    }
    diagnostics.push(summary_row);

    for f in report.failures.iter().take(15) {
        let mut row = BTreeMap::new();
        row.insert("kind".to_string(), serde_json::json!("test_failure"));
        row.insert(
            "name".to_string(),
            serde_json::json!(develish_truncate(&f.name, 300)),
        );
        if let Some(file) = &f.file {
            row.insert(
                "file".to_string(),
                serde_json::json!(develish_truncate(file, 300)),
            );
        }
        if let Some(line) = f.line {
            row.insert("line".to_string(), serde_json::json!(line));
        }
        row.insert(
            "excerpt".to_string(),
            serde_json::json!(develish_truncate(&f.excerpt, 450)),
        );
        diagnostics.push(row);
    }

    // Map onto develish.work.v2 accepted outcomes: pass | fail | unknown | advisory.
    let outcome = if !report.ok {
        "fail"
    } else if report.status == "no_targets" {
        "unknown"
    } else {
        "pass"
    };
    let tool = if report.affected_only {
        "sirius test --affected"
    } else {
        "sirius test"
    };
    let status_label = if report.status.is_empty() {
        outcome
    } else {
        report.status.as_str()
    };
    let summary = develish_truncate(
        &format!(
            "{tool} [{status_label}]: passed={}, failed={}, ignored={} ({})",
            report.passed, report.failed, report.ignored, report.snapshot_id
        ),
        400,
    );
    let artifact_refs = if report.artifact_ref.trim().is_empty() {
        Vec::new()
    } else {
        vec![develish_truncate(&report.artifact_ref, 500)]
    };

    DevelishToolResult {
        tool: tool.to_string(),
        summary,
        outcome: outcome.to_string(),
        authority: "external_tool".to_string(),
        source: "sirius".to_string(),
        duration_ms: report.duration_ms.min(86_400_000),
        fingerprint: develish_truncate(&report.snapshot_id, 160),
        affected_paths: develish_bounded_strings(
            affected_paths.iter().map(String::as_str),
            30,
            500,
        ),
        diagnostics,
        source_anchors,
        artifact_refs,
    }
}

pub fn profile_report_to_develish_receipt(
    report: &ProfileReport,
    duration_ms: u64,
) -> DevelishToolResult {
    let mut affected_paths = BTreeSet::new();
    let mut source_anchors = Vec::new();
    let mut diagnostics = Vec::new();

    for f in &report.findings {
        affected_paths.insert(f.file.clone());
        let anchor = develish_path_anchor(&f.file, f.line);
        if source_anchors.len() < 12 && !source_anchors.contains(&anchor) {
            source_anchors.push(anchor);
        }
    }

    let mut summary_row = BTreeMap::new();
    summary_row.insert("kind".to_string(), serde_json::json!("summary"));
    summary_row.insert(
        "violation_count".to_string(),
        serde_json::json!(report.violation_count),
    );
    if !report.status.is_empty() {
        summary_row.insert(
            "status".to_string(),
            serde_json::json!(develish_truncate(&report.status, 100)),
        );
    }
    if !report.by_rule.is_empty() {
        let rules: Vec<String> = report
            .by_rule
            .iter()
            .take(10)
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        summary_row.insert("rules".to_string(), serde_json::json!(rules));
    }
    diagnostics.push(summary_row);

    for f in report.findings.iter().take(15) {
        let mut row = BTreeMap::new();
        row.insert("kind".to_string(), serde_json::json!("profile_violation"));
        row.insert(
            "rule".to_string(),
            serde_json::json!(develish_truncate(&f.rule, 120)),
        );
        row.insert(
            "file".to_string(),
            serde_json::json!(develish_truncate(&f.file, 300)),
        );
        if let Some(line) = f.line {
            row.insert("line".to_string(), serde_json::json!(line));
        }
        row.insert(
            "message".to_string(),
            serde_json::json!(develish_truncate(&f.message, 450)),
        );
        diagnostics.push(row);
    }

    let fp_parts: Vec<String> = report
        .findings
        .iter()
        .map(|f| format!("{}:{}:{}", f.file, f.line.unwrap_or(0), f.rule))
        .collect();
    let fp_refs: Vec<&str> = fp_parts.iter().map(String::as_str).collect();
    let fingerprint = if report.status == "no_targets" {
        "PROFILE-no-targets".to_string()
    } else if fp_refs.is_empty() {
        "PROFILE-clean".to_string()
    } else {
        format!("PROFILE-{}", short_sha256(&fp_refs))
    };

    let outcome = if report.status == "no_targets" {
        "unknown"
    } else if report.ok {
        "pass"
    } else {
        "fail"
    };
    let summary = if report.status == "no_targets" {
        "sirius profile check [no_targets]: no supported language targets detected in workspace"
            .to_string()
    } else {
        develish_truncate(
            &format!(
                "sirius profile check [{outcome}]: {} violation(s)",
                report.violation_count
            ),
            400,
        )
    };

    DevelishToolResult {
        tool: "sirius profile check".to_string(),
        summary,
        outcome: outcome.to_string(),
        authority: "external_tool".to_string(),
        source: "sirius".to_string(),
        duration_ms: duration_ms.min(86_400_000),
        fingerprint,
        affected_paths: develish_bounded_strings(
            affected_paths.iter().map(String::as_str),
            30,
            500,
        ),
        diagnostics,
        source_anchors,
        artifact_refs: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{DiagnosticSeverity, Language, Provenance};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn dummy_diag(msg: &str, line: usize) -> DiagnosticEntry {
        DiagnosticEntry {
            fingerprint: diagnostic_fingerprint(
                "rust",
                "error",
                Some("E0308"),
                Some("src/lib.rs"),
                Some(line),
                msg,
            ),
            language: Language::Rust,
            severity: DiagnosticSeverity::Error,
            code: Some("E0308".into()),
            file: Some("src/lib.rs".into()),
            line: Some(line),
            column: Some(1),
            message: msg.into(),
            patches: vec![],
            provenance: Provenance::CompilerVerified,
        }
    }

    #[test]
    fn snapshot_delta_tracks_resolved_new_and_persistent() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("sirius_snap_{nanos}"));
        fs::create_dir_all(&dir).unwrap();

        let d1 = dummy_diag("mismatched types A", 10);
        let d2 = dummy_diag("mismatched types B", 20);
        let snap1 = compute_snapshot_id(&[d1.clone(), d2.clone()]);
        save_check_artifact_and_snapshot(&dir, &snap1, &[d1.clone(), d2.clone()], "raw").unwrap();

        let d3 = dummy_diag("cannot find value x", 30);
        let (delta, new_only) =
            compute_snapshot_delta(&dir, &snap1, &[d2.clone(), d3.clone()]).unwrap();
        assert_eq!(delta.resolved_count, 1);
        assert_eq!(delta.persistent_count, 1);
        assert_eq!(delta.new_count, 1);
        assert_eq!(new_only.len(), 1);
        assert_eq!(new_only[0].message, "cannot find value x");

        let err = compute_snapshot_delta(&dir, "SNAP-deadbeef0123", &[]).unwrap_err();
        assert!(err.starts_with("reset_required:"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshot_preserves_multiplicity_context_checks_and_unique_raw_logs() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("sirius_snap_mult_{nanos}"));
        fs::create_dir_all(&dir).unwrap();

        // Two identical errors in the same file on different lines share the same line-shift-resilient fingerprint.
        let a1 = dummy_diag("mismatched types", 10);
        let a2 = dummy_diag("mismatched types", 25);
        assert_eq!(a1.fingerprint, a2.fingerprint);

        let snap_two = compute_snapshot_id_with_context(&[a1.clone(), a2.clone()], Some("lane_a"));
        let snap_one = compute_snapshot_id_with_context(std::slice::from_ref(&a1), Some("lane_a"));
        assert_ne!(
            snap_two, snap_one,
            "fixing 1 of 2 identical diagnostics must produce a new snapshot ID"
        );

        let log1 = save_check_artifact_and_snapshot_with_context(
            &dir,
            &snap_two,
            Some("lane_a"),
            &[a1.clone(), a2.clone()],
            "first run log",
        )
        .unwrap();
        let log2 = save_check_artifact_and_snapshot_with_context(
            &dir,
            &snap_two,
            Some("lane_a"),
            &[a1.clone(), a2.clone()],
            "second run log",
        )
        .unwrap();
        assert_ne!(log1, log2, "repeated runs must keep distinct raw log paths");
        assert_eq!(
            fs::read_to_string(dir.join(&log1)).unwrap(),
            "first run log"
        );
        assert_eq!(
            fs::read_to_string(dir.join(&log2)).unwrap(),
            "second run log"
        );

        // Fixing 1 of 2 identical diagnostics reports resolved_count=1, persistent_count=1, new_count=0.
        let (delta, new_only) = compute_snapshot_delta_for_context(
            &dir,
            &snap_two,
            Some("lane_a"),
            std::slice::from_ref(&a1),
        )
        .unwrap();
        assert_eq!(delta.resolved_count, 1);
        assert_eq!(delta.persistent_count, 1);
        assert_eq!(delta.new_count, 0);
        assert!(new_only.is_empty());

        // Incompatible explicit context fails closed with reset_required.
        let err =
            compute_snapshot_delta_for_context(&dir, &snap_two, Some("lane_b"), &[]).unwrap_err();
        assert!(err.starts_with("reset_required:"));

        // None vs Some context also fails closed (exact equality required).
        let err_none = compute_snapshot_delta_for_context(&dir, &snap_two, None, &[]).unwrap_err();
        assert!(err_none.starts_with("reset_required:"));

        // Path-like snapshot IDs are rejected before touching the filesystem.
        for bad in ["../outside", "/etc/passwd", "SNAP-../evil", "TEST-clean"] {
            let err_bad =
                compute_snapshot_delta_for_context(&dir, bad, Some("lane_a"), &[]).unwrap_err();
            assert!(
                err_bad.starts_with("invalid_snapshot_id:"),
                "expected invalid_snapshot_id for {bad:?}, got {err_bad:?}"
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_symlinked_artifact_dirs_and_marks_incomplete_trust_receipt() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let ws = std::env::temp_dir().join(format!("sirius_art_confine_ws_{nanos}"));
        let outside = std::env::temp_dir().join(format!("sirius_art_confine_out_{nanos}"));
        fs::create_dir_all(ws.join(ARTIFACTS_DIR)).unwrap();
        fs::create_dir_all(&outside).unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, ws.join(ARTIFACTS_DIR).join("snapshots")).unwrap();
            let save_err = save_check_artifact_and_snapshot_with_context(
                &ws,
                "SNAP-clean",
                None,
                &[],
                "clean log",
            )
            .unwrap_err();
            assert!(
                save_err.contains("symlink"),
                "expected symlink refusal on artifact save, got: {save_err}"
            );
            assert!(
                !outside.join("SNAP-clean.json").exists(),
                "must never write snapshot outside workspace through symlink"
            );

            // Even if a valid snapshot exists in the symlink target, reading must fail closed!
            fs::write(
                outside.join("SNAP-clean.json"),
                r#"{"snapshot_id":"SNAP-clean","fingerprints":[]}"#,
            )
            .unwrap();
            let read_err =
                compute_snapshot_delta_for_context(&ws, "SNAP-clean", None, &[]).unwrap_err();
            assert!(
                read_err.starts_with("invalid_snapshot_id:"),
                "expected invalid_snapshot_id on symlinked snapshots dir, got: {read_err}"
            );
        }

        // Incomplete trust report must fail closed under develish.work.v2 (outcome="fail",
        // status="incomplete" in diagnostics, non-empty summary, fingerprint != "TRUST-clean").
        let incomplete_trust = TrustReport {
            ok: true,
            contract: crate::protocol::PROTOCOL_VERSION.to_string(),
            root: ws.display().to_string(),
            languages: vec![Language::Rust],
            diff_only: false,
            added_count: 0,
            existing_count: 0,
            by_category: BTreeMap::new(),
            shown_findings: 0,
            used_tokens: 0,
            budget_tokens: 1500,
            findings: Vec::new(),
            omissions: Vec::new(),
            diff_coverage: None,
            incomplete: true,
            skipped_symlinks: 0,
            excluded_dirs_with_sources: 0,
            changed_unscanned_files: Vec::new(),
            coverage_gaps: Vec::new(),
            warnings: vec!["skipped src/broken.rs: parse error".to_string()],
            advisory_note: "advisory".to_string(),
        };
        let receipt = trust_report_to_develish_receipt(&incomplete_trust, 5);
        assert_eq!(receipt.outcome, "fail");
        assert!(!receipt.summary.is_empty());
        assert_eq!(receipt.authority, "external_tool");
        assert_ne!(receipt.fingerprint, "TRUST-clean");
        assert_eq!(
            receipt.diagnostics[0]["status"],
            serde_json::json!("incomplete")
        );
        assert_eq!(
            receipt.diagnostics[0]["incomplete"],
            serde_json::json!(true)
        );
        assert!(receipt.diagnostics[0].contains_key("warnings"));

        let _ = fs::remove_dir_all(&ws);
        let _ = fs::remove_dir_all(&outside);
    }

    #[cfg(unix)]
    #[test]
    fn dirfd_pinning_defeats_snapshot_directory_swap_race() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let ws = std::env::temp_dir().join(format!("sirius_toctou_ws_{nanos}"));
        let outside = std::env::temp_dir().join(format!("sirius_toctou_out_{nanos}"));
        let snaps = ws.join(ARTIFACTS_DIR).join("snapshots");
        let moved = ws.join(ARTIFACTS_DIR).join("snapshots.moved");
        fs::create_dir_all(&snaps).unwrap();
        fs::create_dir_all(&outside).unwrap();

        // Simulate the exact TOCTOU directory-swap race: after directory validation and raw-log
        // write, rename `.sirius-artifacts/snapshots` out of the way and replace it with a symlink
        // pointing outside the workspace BEFORE the snapshot file is written.
        save_check_artifact_and_snapshot_inner(
            RootBinding::path_only(&ws),
            "SNAP-clean",
            None,
            &[],
            "raw log",
            || {
                fs::rename(&snaps, &moved).expect("rename validated snapshots dir");
                std::os::unix::fs::symlink(&outside, &snaps).expect("plant symlink to outside dir");
            },
        )
        .expect("dirfd-pinned write completes on original validated directory inode");

        assert!(
            !outside.join("SNAP-clean.json").exists(),
            "directory-swap race escaped workspace and wrote into outside directory!"
        );
        assert!(
            moved.join("SNAP-clean.json").is_file(),
            "snapshot must remain pinned to the original validated directory inode"
        );

        // Subsequent reads through the newly planted symlink must fail closed.
        let err = compute_snapshot_delta_for_context(&ws, "SNAP-clean", None, &[]).unwrap_err();
        assert!(
            err.starts_with("invalid_snapshot_id:"),
            "expected symlink refusal on subsequent read, got: {err}"
        );

        let _ = fs::remove_dir_all(&ws);
        let _ = fs::remove_dir_all(&outside);
    }

    #[cfg(unix)]
    #[test]
    fn fifo_and_oversized_snapshots_fail_fast_without_blocking() {
        use std::os::unix::ffi::OsStrExt;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let ws = std::env::temp_dir().join(format!("sirius_fifo_snap_{nanos}"));
        let snaps = ws.join(ARTIFACTS_DIR).join("snapshots");
        fs::create_dir_all(&snaps).unwrap();

        // 1. Named pipe (FIFO) at a valid snapshot path must fail immediately without blocking.
        let fifo_path = snaps.join("SNAP-deadbeef0123.json");
        let c_fifo = std::ffi::CString::new(fifo_path.as_os_str().as_bytes()).unwrap();
        crate::unix_fd::mkfifo(&c_fifo, 0o600).expect("mkfifo failed");

        let t0 = std::time::Instant::now();
        let err =
            compute_snapshot_delta_for_context(&ws, "SNAP-deadbeef0123", None, &[]).unwrap_err();
        assert!(
            t0.elapsed() < std::time::Duration::from_secs(2),
            "FIFO snapshot open blocked for {:?}",
            t0.elapsed()
        );
        assert!(
            err.starts_with("invalid_snapshot_id:") && err.contains("regular file"),
            "expected regular-file rejection for FIFO, got: {err}"
        );

        // 2. Oversized snapshot (> 16 MiB) is rejected via fstat before allocating.
        let huge_path = snaps.join("SNAP-0123456789ab.json");
        let huge_file = fs::File::create(&huge_path).unwrap();
        huge_file.set_len(MAX_SNAPSHOT_BYTES + 4096).unwrap();
        drop(huge_file);
        let err_big =
            compute_snapshot_delta_for_context(&ws, "SNAP-0123456789ab", None, &[]).unwrap_err();
        assert!(
            err_big.starts_with("invalid_snapshot_id:") && err_big.contains("maximum allowed size"),
            "expected max-size rejection, got: {err_big}"
        );

        let _ = fs::remove_dir_all(&ws);
    }

    #[cfg(unix)]
    #[test]
    fn workspace_root_replacement_fails_closed_before_artifact_write() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let parent = std::env::temp_dir().join(format!("sirius_root_swap_{nanos}"));
        let orig = parent.join("ws");
        let moved = parent.join("ws.moved");
        let outside = parent.join("outside");
        fs::create_dir_all(&orig).unwrap();
        fs::create_dir_all(&outside).unwrap();

        // Capture workspace root handle and identity at command start.
        let ws = crate::root::discover_root(Some(&orig), &orig).unwrap();
        assert!(ws.root_identity.is_some());
        assert!(ws.root_handle.is_some());

        // Normal write on the unmodified workspace succeeds via the bound root descriptor.
        let ok_rel = save_check_artifact_and_snapshot_for_workspace(
            &ws,
            "SNAP-clean",
            None,
            &[],
            "initial raw log",
        )
        .expect("bound root write succeeds on unmodified workspace");
        assert!(orig.join(&ok_rel).is_file());

        // Case A: replace workspace root with a symlink to `outside`.
        fs::rename(&orig, &moved).unwrap();
        std::os::unix::fs::symlink(&outside, &orig).unwrap();
        let err_symlink =
            save_check_artifact_and_snapshot_for_workspace(&ws, "SNAP-clean", None, &[], "raw log")
                .unwrap_err();
        assert!(
            err_symlink.contains("symlink") || err_symlink.contains("replaced"),
            "expected symlink-replacement rejection, got: {err_symlink}"
        );
        assert!(
            !outside.join(ARTIFACTS_DIR).exists(),
            "must never create .sirius-artifacts inside replacement symlink target"
        );

        // Case B: replace workspace root with a different real directory (different inode).
        fs::remove_file(&orig).unwrap();
        fs::create_dir_all(&orig).unwrap();
        let err_inode =
            save_check_artifact_and_snapshot_for_workspace(&ws, "SNAP-clean", None, &[], "raw log")
                .unwrap_err();
        assert!(
            err_inode.contains("identity changed"),
            "expected inode-change rejection, got: {err_inode}"
        );
        assert!(
            !orig.join(ARTIFACTS_DIR).exists(),
            "must never create .sirius-artifacts inside replacement directory"
        );

        let _ = fs::remove_dir_all(&parent);
    }
}
