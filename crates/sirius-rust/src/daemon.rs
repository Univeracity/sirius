use crate::cargo_metadata::{verify_dependency_resolution, verify_rust_src};
use crate::impact::{
    handle_server_request, parse_lsp_references_response, path_to_file_uri, read_lsp_message,
    refresh_workspace_error, resolve_rust_analyzer_bin, send_lsp,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sirius_core::policy::{current_uid, private_temp_subdir, verify_private_dir};
use sirius_core::root::WorkspaceRoot;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, ErrorKind, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime};
use walkdir::WalkDir;

pub const DAEMON_SOCK_REL: &str = ".sirius-artifacts/ra-daemon.sock";
pub const DEFAULT_AUTO_DAEMON_IDLE_SECS: u64 = 300;
pub const DEFAULT_MAX_WORKSPACES: usize = 2;
// Older brokers reject these ops so clients can use a verified one-shot lookup.
const VERIFIED_REFERENCES: &str = "verified_references";
const VERIFIED_DEFINITION: &str = "verified_definition";

/// Cheap workspace complexity signals used to scale `rust-analyzer` timeouts dynamically.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkspaceScale {
    pub rs_bytes: u64,
    pub rs_files: usize,
    pub workspace_crates: usize,
    pub lock_packages: usize,
}

/// Adaptive timeout budget for a Rust workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RaTimeoutBudget {
    /// Timeout for the LSP `initialize` handshake.
    pub initialize: Duration,
    /// Maximum wait for initial `rust-analyzer` workspace indexing / quiescence.
    pub cold_quiescent: Duration,
    /// Hard ceiling for a single `textDocument/references` request (even while indexing).
    pub references_hard: Duration,
    /// Fast-fail watchdog when `rust-analyzer` is idle/quiescent with zero LSP traffic.
    pub stall_timeout: Duration,
    /// Client Unix-socket read timeout aligned with the broker's cold + query ceiling.
    pub client_read: Duration,
}

fn count_cargo_lock_packages(root: &Path) -> usize {
    let mut dir = Some(root);
    for _ in 0..4 {
        let Some(current) = dir else {
            break;
        };
        let lock_path = current.join("Cargo.lock");
        if let Ok(raw) = fs::read_to_string(&lock_path) {
            return raw
                .lines()
                .filter(|line| line.trim() == "[[package]]")
                .count();
        }
        dir = current.parent();
    }
    0
}

fn scale_from_tracked_files(
    root: &Path,
    tracked_files: &BTreeMap<PathBuf, FileFingerprint>,
) -> WorkspaceScale {
    let mut rs_bytes = 0u64;
    let mut rs_files = 0usize;
    let mut workspace_crates = 0usize;
    for (path, (_, len)) in tracked_files {
        if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            rs_bytes = rs_bytes.saturating_add(*len);
            rs_files += 1;
        } else if path.file_name().and_then(|n| n.to_str()) == Some("Cargo.toml") {
            workspace_crates += 1;
        }
    }
    WorkspaceScale {
        rs_bytes,
        rs_files,
        workspace_crates: workspace_crates.max(1),
        lock_packages: count_cargo_lock_packages(root),
    }
}

pub fn measure_workspace_scale(root: &Path) -> WorkspaceScale {
    let tracked = scan_workspace_rust_files(root);
    scale_from_tracked_files(root, &tracked)
}

/// Reads an explicit operator timeout override from `SIRIUS_RA_TIMEOUT_SECS` or `.sirius.toml`.
pub fn resolve_timeout_override(root: &Path) -> Option<u64> {
    if let Ok(raw) = std::env::var("SIRIUS_RA_TIMEOUT_SECS") {
        if let Ok(secs) = raw.trim().parse::<u64>() {
            if secs >= 1 {
                return Some(secs);
            }
        }
    }
    sirius_core::config::SiriusConfig::load_or_default(root)
        .ok()
        .and_then(|cfg| cfg.rust_ra_timeout_secs)
}

/// Computes a bounded, workspace-scaled timeout budget (or honors an explicit override).
pub fn compute_timeout_budget(
    scale: WorkspaceScale,
    override_secs: Option<u64>,
) -> RaTimeoutBudget {
    if let Some(secs) = override_secs {
        let clamped = secs.max(5);
        let init_secs = clamped.min(30);
        let stall_secs = clamped.min(30);
        let client_read_secs = init_secs
            .saturating_add(clamped)
            .saturating_add(clamped)
            .saturating_add(10);
        return RaTimeoutBudget {
            initialize: Duration::from_secs(init_secs),
            cold_quiescent: Duration::from_secs(clamped),
            references_hard: Duration::from_secs(clamped),
            stall_timeout: Duration::from_secs(stall_secs),
            client_read: Duration::from_secs(client_read_secs),
        };
    }

    // 128 KiB granularity so sub-MiB workspaces scale smoothly without floating point.
    let rs_eighth_mib = scale.rs_bytes / (128 * 1024);
    let crates = scale.workspace_crates as u64;
    let lock_pkgs = scale.lock_packages as u64;

    let initialize_secs = 12u64.saturating_add(crates / 4).clamp(12, 30);
    let cold_secs = 25u64
        .saturating_add(rs_eighth_mib) // +8s per MiB of .rs
        .saturating_add(crates) // +1s per workspace Cargo.toml
        .saturating_add(lock_pkgs.saturating_mul(8) / 100) // +8s per 100 Cargo.lock packages
        .clamp(25, 240);
    let refs_secs = 15u64
        .saturating_add(rs_eighth_mib / 2) // +4s per MiB of .rs
        .saturating_add(crates / 2)
        .saturating_add((lock_pkgs / 50).min(15))
        .clamp(15, 120);
    let stall_secs = 15u64.saturating_add(rs_eighth_mib / 8).clamp(15, 30);
    let client_read_secs = initialize_secs
        .saturating_add(cold_secs)
        .saturating_add(refs_secs)
        .saturating_add(10);

    RaTimeoutBudget {
        initialize: Duration::from_secs(initialize_secs),
        cold_quiescent: Duration::from_secs(cold_secs),
        references_hard: Duration::from_secs(refs_secs),
        stall_timeout: Duration::from_secs(stall_secs),
        client_read: Duration::from_secs(client_read_secs),
    }
}

pub fn resolve_timeout_budget(root: &Path) -> RaTimeoutBudget {
    let scale = measure_workspace_scale(root);
    compute_timeout_budget(scale, resolve_timeout_override(root))
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct DaemonQuery {
    pub op: String,
    #[serde(default)]
    pub root: String,
    #[serde(default)]
    pub file: String,
    #[serde(default)]
    pub line: usize,
    #[serde(default)]
    pub col_zero: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_dev: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_ino: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qualified_path: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DaemonResponse {
    pub ok: bool,
    #[serde(default)]
    pub locations: Vec<Value>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_workspaces: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_workspaces: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct DaemonStatusInfo {
    pub running: bool,
    pub socket: PathBuf,
    pub pid: Option<u32>,
    pub max_workspaces: usize,
    pub active_workspaces: Vec<String>,
    pub connection_error: Option<String>,
}

fn is_owned_socket(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    meta.file_type().is_socket() && !matches!(current_uid(), Some(uid) if meta.uid() != uid)
}

#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
fn peer_uid_matches(stream: &UnixStream) -> bool {
    use std::os::unix::io::AsRawFd;
    let Some(expected_uid) = current_uid() else {
        return true;
    };
    sirius_core::policy::unix_peer_uid(stream.as_raw_fd()) == Some(expected_uid)
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
)))]
fn peer_uid_matches(_stream: &UnixStream) -> bool {
    true
}

fn dir_is_writable(dir: &Path) -> bool {
    use std::os::unix::fs::DirBuilderExt;
    if fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .is_err()
    {
        return false;
    }
    #[cfg(unix)]
    if verify_private_dir(dir, false).is_err() {
        return false;
    }
    let probe = dir.join(format!(".sirius-probe-{}", std::process::id()));
    if fs::write(&probe, b"").is_ok() {
        let _ = fs::remove_file(&probe);
        true
    } else {
        false
    }
}

fn daemon_cache_dir() -> Result<PathBuf, String> {
    let mut candidates = Vec::new();
    if let Ok(xdg) = std::env::var("XDG_CACHE_HOME") {
        if !xdg.is_empty() {
            candidates.push(PathBuf::from(xdg).join("sirius"));
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            candidates.push(PathBuf::from(home).join(".cache").join("sirius"));
        }
    }
    for dir in candidates {
        if dir_is_writable(&dir) {
            return Ok(dir);
        }
    }
    private_temp_subdir("daemons")
}

pub(crate) fn ra_initialization_options(using_descriptor_uri: bool) -> Option<Value> {
    let explicit_disable = matches!(
        std::env::var("SIRIUS_RA_DISABLE_BUILD_SCRIPTS")
            .ok()
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("1" | "true" | "yes")
    );
    let allow_unpinned = matches!(
        std::env::var("SIRIUS_RA_ENABLE_UNPINNED_BUILD_SCRIPTS")
            .ok()
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("1" | "true" | "yes")
    );
    if explicit_disable || (!using_descriptor_uri && !allow_unpinned) {
        Some(json!({
            "cargo": { "buildScripts": { "enable": false } },
            "procMacro": { "enable": false }
        }))
    } else {
        None
    }
}

/// Global singleton broker Unix socket path (sandbox-safe and short to avoid Unix `SUN_LEN` limits).
pub fn daemon_socket_path(_root: &Path) -> Result<PathBuf, String> {
    if let Ok(explicit) = std::env::var("SIRIUS_DAEMON_SOCK") {
        if !explicit.is_empty() {
            return Ok(PathBuf::from(explicit));
        }
    }
    Ok(daemon_cache_dir()?.join("ra-broker.sock"))
}

fn daemon_lock_path(sock_path: &Path) -> PathBuf {
    sock_path.with_extension("lock")
}

pub fn configured_max_workspaces() -> usize {
    std::env::var("SIRIUS_DAEMON_MAX_WORKSPACES")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n >= 1)
        .unwrap_or(DEFAULT_MAX_WORKSPACES)
}

pub fn auto_daemon_disabled() -> bool {
    matches!(
        std::env::var("SIRIUS_NO_DAEMON")
            .ok()
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("1" | "true" | "yes")
    )
}

fn canonical_root_str(root: &Path) -> String {
    fs::canonicalize(root)
        .unwrap_or_else(|_| root.to_path_buf())
        .display()
        .to_string()
}

fn send_broker_request(
    sock_path: &Path,
    req: &DaemonQuery,
    read_timeout: Duration,
) -> io::Result<DaemonResponse> {
    if !is_owned_socket(&fs::symlink_metadata(sock_path)?) {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "broker path is not an owned Unix socket",
        ));
    }
    let mut stream = UnixStream::connect(sock_path)?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;

    let mut line_json = serde_json::to_string(req).map_err(io::Error::other)?;
    line_json.push('\n');
    stream.write_all(line_json.as_bytes())?;

    let cancellable = sirius_core::policy::command_cancellation_enabled();
    let deadline = Instant::now() + read_timeout;
    let mut reader = BufReader::new(stream);
    let mut response = Vec::new();
    loop {
        if sirius_core::policy::command_cancelled() {
            return Err(io::Error::new(
                ErrorKind::Interrupted,
                "broker request cancelled",
            ));
        }
        let timeout = if cancellable {
            deadline
                .checked_duration_since(Instant::now())
                .filter(|remaining| !remaining.is_zero())
                .ok_or_else(|| io::Error::new(ErrorKind::TimedOut, "broker request timed out"))?
                .min(Duration::from_millis(100))
        } else {
            read_timeout
        };
        reader.get_ref().set_read_timeout(Some(timeout))?;
        match reader.read_until(b'\n', &mut response) {
            Ok(_) => break,
            Err(err)
                if cancellable
                    && matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(err) => return Err(err),
        }
    }
    serde_json::from_slice(&response).map_err(|err| io::Error::new(ErrorKind::InvalidData, err))
}

pub fn daemon_status(root: &Path) -> DaemonStatusInfo {
    let mut status = DaemonStatusInfo {
        running: false,
        socket: PathBuf::new(),
        pid: None,
        max_workspaces: configured_max_workspaces(),
        active_workspaces: Vec::new(),
        connection_error: None,
    };
    match daemon_socket_path(root) {
        Ok(sock_path) => status.socket = sock_path,
        Err(err) => {
            status.connection_error = Some(err);
            return status;
        }
    }
    let req = DaemonQuery {
        op: "status".to_string(),
        root: canonical_root_str(root),
        file: String::new(),
        line: 0,
        col_zero: 0,
        expected_dev: None,
        expected_ino: None,
        ..Default::default()
    };
    match send_broker_request(&status.socket, &req, Duration::from_secs(3)) {
        Ok(resp) if resp.ok => {
            status.running = true;
            status.pid = resp.pid;
            status.max_workspaces = resp.max_workspaces.unwrap_or(status.max_workspaces);
            status.active_workspaces = resp.active_workspaces;
        }
        Ok(resp) => {
            status.connection_error = Some(
                resp.error
                    .unwrap_or_else(|| "broker rejected status request".to_string()),
            );
        }
        Err(err)
            if matches!(
                err.kind(),
                ErrorKind::NotFound | ErrorKind::ConnectionRefused
            ) => {}
        Err(err) => status.connection_error = Some(err.to_string()),
    }
    status
}

/// Attempts to query the running singleton broker daemon for `root`.
pub fn try_query_daemon(
    root: &Path,
    expected_identity: Option<sirius_core::root::RootIdentity>,
    file: &str,
    line: usize,
    col_zero: usize,
) -> Option<Result<Vec<Value>, String>> {
    let req = references_request(root, expected_identity, file, line, col_zero);
    try_query_request(root, &req)
}

pub fn query_daemon_position_definition(
    root: &Path,
    expected_identity: Option<sirius_core::root::RootIdentity>,
    file: &str,
    line: usize,
    col_zero: usize,
) -> Option<Result<Vec<Value>, String>> {
    let req = DaemonQuery {
        op: VERIFIED_DEFINITION.to_string(),
        root: canonical_root_str(root),
        file: file.to_string(),
        line,
        col_zero,
        expected_dev: expected_identity.map(|id| id.dev),
        expected_ino: expected_identity.map(|id| id.ino),
        ..Default::default()
    };
    try_query_request(root, &req)
}

fn references_request(
    root: &Path,
    expected_identity: Option<sirius_core::root::RootIdentity>,
    file: &str,
    line: usize,
    col_zero: usize,
) -> DaemonQuery {
    DaemonQuery {
        op: VERIFIED_REFERENCES.to_string(),
        root: canonical_root_str(root),
        file: file.to_string(),
        line,
        col_zero,
        expected_dev: expected_identity.map(|id| id.dev),
        expected_ino: expected_identity.map(|id| id.ino),
        ..Default::default()
    }
}

fn try_query_request(root: &Path, req: &DaemonQuery) -> Option<Result<Vec<Value>, String>> {
    let sock_path = daemon_socket_path(root).ok();
    let budget = resolve_timeout_budget(root);
    let read_timeout = budget.client_read.saturating_add(budget.cold_quiescent);
    let read_timeout = if req.op == VERIFIED_DEFINITION {
        read_timeout.saturating_add(budget.references_hard)
    } else {
        read_timeout
    };
    if let Some(ref global_sock) = sock_path {
        if let Ok(resp) = send_broker_request(global_sock, req, read_timeout) {
            return Some(if resp.ok {
                Ok(resp.locations)
            } else {
                Err(resp
                    .error
                    .unwrap_or_else(|| "daemon returned error".to_string()))
            });
        }
    }
    let legacy = root.join(DAEMON_SOCK_REL);
    if let Ok(resp) = send_broker_request(&legacy, req, read_timeout) {
        return Some(if resp.ok {
            Ok(resp.locations)
        } else {
            Err(resp
                .error
                .unwrap_or_else(|| "daemon returned error".to_string()))
        });
    }
    None
}

fn pid_is_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        Path::new(&format!("/proc/{pid}")).exists()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
}

fn lock_is_stale(lock_path: &Path) -> bool {
    let Ok(meta) = fs::metadata(lock_path) else {
        return false;
    };
    if let Ok(raw) = fs::read_to_string(lock_path) {
        if let Ok(pid) = raw.trim().parse::<u32>() {
            return !pid_is_alive(pid);
        }
    }
    meta.modified()
        .ok()
        .and_then(|m| SystemTime::now().duration_since(m).ok())
        .map(|age| age > Duration::from_secs(30))
        .unwrap_or(false)
}

fn try_acquire_startup_lock(lock_path: &Path) -> bool {
    if let Some(parent) = lock_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    for _ in 0..2 {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(lock_path)
        {
            Ok(mut f) => {
                let _ = write!(f, "{}", std::process::id());
                return true;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if lock_is_stale(lock_path) {
                    let _ = fs::remove_file(lock_path);
                    continue;
                }
                return false;
            }
            Err(_) => return false,
        }
    }
    false
}

fn locate_daemon_launcher() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("SIRIUS_BIN") {
        let p = PathBuf::from(&explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let stem = exe.file_stem()?.to_string_lossy();
    if stem == "sirius" {
        return Some(exe);
    }
    if stem == "sirius-mcp" {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("sirius");
            if sibling.is_file() {
                return Some(sibling);
            }
            let sibling_exe = dir.join("sirius.exe");
            if sibling_exe.is_file() {
                return Some(sibling_exe);
            }
        }
        if let Ok(path_env) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path_env) {
                let candidate = dir.join("sirius");
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

/// Ensures at most ONE singleton broker daemon is started across all parallel workers.
/// If N workers collide cold, 1 winner acquires `ra-broker.lock` and spawns the broker;
/// the remaining N-1 workers skip spawning, wait for `ra-broker.sock`, and share it in parallel.
pub fn auto_start_and_query_daemon(
    root: &Path,
    expected_identity: Option<sirius_core::root::RootIdentity>,
    file: &str,
    line: usize,
    col_zero: usize,
) -> Option<Result<Vec<Value>, String>> {
    let req = references_request(root, expected_identity, file, line, col_zero);
    auto_start_and_query(root, expected_identity, &req)
}

fn auto_start_and_query(
    root: &Path,
    expected_identity: Option<sirius_core::root::RootIdentity>,
    req: &DaemonQuery,
) -> Option<Result<Vec<Value>, String>> {
    if auto_daemon_disabled() || sirius_core::policy::command_cancelled() {
        return None;
    }
    if let Some(res) = try_query_request(root, req) {
        return Some(res);
    }
    if sirius_core::policy::command_cancelled() {
        return None;
    }

    let exe = locate_daemon_launcher()?;

    let sock_path = daemon_socket_path(root).ok()?;
    // A sandbox can see a live broker's socket while forbidding the connection.
    // In that case a new daemon cannot use the socket either.
    if sock_path.exists()
        && matches!(
            UnixStream::connect(&sock_path),
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied
        )
    {
        return None;
    }
    let lock_path = daemon_lock_path(&sock_path);

    if let Some(expected) = expected_identity {
        if let Err(err) = sirius_core::root::verify_root_identity(root, expected) {
            return Some(Err(err));
        }
    }

    let mut spawned_child = None;
    if try_acquire_startup_lock(&lock_path) {
        let mut launch = Command::new(&exe);
        launch
            .arg("--root")
            .arg(root)
            .args([
                "daemon",
                "start",
                "--no-prewarm",
                "--idle-secs",
                &DEFAULT_AUTO_DAEMON_IDLE_SECS.to_string(),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(expected) = expected_identity {
            launch
                .arg("--expected-root-dev")
                .arg(expected.dev.to_string())
                .arg("--expected-root-ino")
                .arg(expected.ino.to_string());
        }
        let spawn_res = launch.spawn();
        match spawn_res {
            Ok(child) => {
                // Hand off PID in lockfile to spawned broker so lock stays live even if launcher exits.
                let _ = fs::write(&lock_path, format!("{}", child.id()));
                spawned_child = Some(child);
            }
            Err(_) => {
                let _ = fs::remove_file(&lock_path);
                return None;
            }
        }
    }

    // Both winner and losers wait for the singular broker socket to come up (<50ms normally).
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && !sirius_core::policy::command_cancelled() {
        if sock_path.exists() && UnixStream::connect(&sock_path).is_ok() {
            return try_query_request(root, req);
        }
        if let Some(child) = spawned_child.as_mut() {
            if let Ok(Some(_)) = child.try_wait() {
                if sock_path.exists() && UnixStream::connect(&sock_path).is_ok() {
                    return try_query_request(root, req);
                }
                let _ = fs::remove_file(&lock_path);
                return None;
            }
        }
        thread::sleep(Duration::from_millis(40));
    }
    None
}

pub fn stop_daemon(root: &Path) -> bool {
    let mut stopped = false;
    let global_sock = daemon_socket_path(root).ok();
    let req = DaemonQuery {
        op: "shutdown".to_string(),
        root: canonical_root_str(root),
        file: String::new(),
        line: 0,
        col_zero: 0,
        expected_dev: None,
        expected_ino: None,
        ..Default::default()
    };
    let mut candidates = Vec::new();
    if let Some(ref sock) = global_sock {
        candidates.push(sock.clone());
    }
    candidates.push(root.join(DAEMON_SOCK_REL));
    for sock_path in candidates {
        stopped |= stop_broker_socket(&sock_path, &req);
    }
    if let Some(ref sock) = global_sock {
        let lock_path = daemon_lock_path(sock);
        if matches!(fs::symlink_metadata(sock), Err(err) if err.kind() == ErrorKind::NotFound)
            && lock_is_stale(&lock_path)
        {
            let _ = fs::remove_file(&lock_path);
        }
    }
    stopped
}

pub(crate) fn query_qualified_definition(
    workspace: &WorkspaceRoot,
    file: &str,
    qualified_path: &str,
) -> Result<Vec<Value>, String> {
    let query = DaemonQuery {
        op: VERIFIED_DEFINITION.to_string(),
        root: canonical_root_str(&workspace.root),
        file: file.to_string(),
        expected_dev: workspace.root_identity.map(|id| id.dev),
        expected_ino: workspace.root_identity.map(|id| id.ino),
        qualified_path: Some(qualified_path.to_string()),
        ..Default::default()
    };
    if let Some(response) = auto_start_and_query(&workspace.root, workspace.root_identity, &query) {
        if !matches!(&response, Err(err) if err.starts_with("unsupported daemon op:")) {
            return response;
        }
    }
    if sirius_core::policy::command_cancelled() {
        return Err("rust-analyzer request cancelled".to_string());
    }
    RaClient::start(&workspace.root, workspace.root_identity)?
        .query_qualified_definition(file, qualified_path)
}

fn stop_broker_socket(sock_path: &Path, req: &DaemonQuery) -> bool {
    match send_broker_request(sock_path, req, Duration::from_secs(3)) {
        Ok(resp) => resp.ok,
        Err(err)
            if matches!(
                err.kind(),
                ErrorKind::ConnectionRefused
                    | ErrorKind::ConnectionReset
                    | ErrorKind::BrokenPipe
                    | ErrorKind::UnexpectedEof
            ) =>
        {
            // Removes the file only if it is an owned socket that now refuses connections.
            let _ = prepare_daemon_socket(sock_path);
            false
        }
        Err(_) => false,
    }
}

// ---------- Multiplexed per-workspace rust-analyzer client ----------

type FileFingerprint = (Option<SystemTime>, u64);

struct SyncState {
    tracked_files: BTreeMap<PathBuf, FileFingerprint>,
    opened_docs: BTreeSet<String>,
    doc_version: u64,
}

struct LspActivity {
    saw_busy: bool,
    is_quiescent: bool,
    active_progress: BTreeSet<String>,
    last_activity: Instant,
    workspace_error: Option<String>,
}

impl LspActivity {
    fn new() -> Self {
        Self {
            saw_busy: false,
            is_quiescent: false,
            active_progress: BTreeSet::new(),
            last_activity: Instant::now(),
            workspace_error: None,
        }
    }

    fn record_message(&mut self, msg: &Value, now: Instant) {
        self.last_activity = now;
        refresh_workspace_error(msg, &mut self.workspace_error);
        match msg.get("method").and_then(Value::as_str) {
            Some("experimental/serverStatus") => {
                if let Some(q) = msg
                    .get("params")
                    .and_then(|p| p.get("quiescent"))
                    .and_then(Value::as_bool)
                {
                    if !q {
                        self.saw_busy = true;
                        self.is_quiescent = false;
                    } else {
                        self.is_quiescent = true;
                    }
                }
            }
            Some("$/progress") => {
                if let Some(params) = msg.get("params") {
                    let token = match params.get("token") {
                        Some(Value::String(s)) => s.clone(),
                        Some(Value::Number(n)) => n.to_string(),
                        _ => String::new(),
                    };
                    if !token.is_empty() {
                        match params
                            .get("value")
                            .and_then(|v| v.get("kind"))
                            .and_then(Value::as_str)
                        {
                            Some("begin") => {
                                self.saw_busy = true;
                                self.is_quiescent = false;
                                self.active_progress.insert(token);
                            }
                            Some("report") => {
                                self.saw_busy = true;
                                self.active_progress.insert(token);
                            }
                            Some("end") => {
                                self.active_progress.remove(&token);
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn is_busy(&self) -> bool {
        !self.active_progress.is_empty() || (self.saw_busy && !self.is_quiescent)
    }

    fn reset_for_edit(&mut self, now: Instant) {
        self.saw_busy = false;
        self.is_quiescent = false;
        self.last_activity = now;
    }
}

fn should_fail_as_stall(
    is_busy: bool,
    req_elapsed: Duration,
    idle_for: Duration,
    stall_timeout: Duration,
) -> bool {
    !is_busy && req_elapsed >= stall_timeout && idle_for >= stall_timeout
}

struct RaClient {
    root: PathBuf,
    budget: RaTimeoutBudget,
    stdin: Arc<Mutex<ChildStdin>>,
    pending: Arc<Mutex<HashMap<u64, mpsc::Sender<Value>>>>,
    activity: Arc<(Mutex<LspActivity>, Condvar)>,
    document_gate: RwLock<()>,
    alive: Arc<AtomicBool>,
    sync_state: Mutex<SyncState>,
    next_req_id: AtomicU64,
    child: Mutex<Child>,
    root_identity: Option<sirius_core::root::RootIdentity>,
    using_proc_cwd: bool,
}

impl Drop for RaClient {
    fn drop(&mut self) {
        if let Ok(mut ch) = self.child.lock() {
            let _ = ch.kill();
            let _ = ch.wait();
        }
    }
}

impl RaClient {
    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    fn start(
        root: &Path,
        expected_identity: Option<sirius_core::root::RootIdentity>,
    ) -> Result<Arc<Self>, String> {
        let root_handle =
            sirius_core::root::RootDirHandle::open(root).map_err(|e| e.to_string())?;
        if let Some(expected) = expected_identity {
            sirius_core::root::verify_root_identity(root, expected)?;
            if let Some(h) = &root_handle {
                if h.identity() != expected {
                    return Err(format!(
                        "workspace root {} identity changed before starting rust-analyzer",
                        root.display()
                    ));
                }
            }
        }
        let tracked_files = scan_workspace_rust_files(root);
        let scale = scale_from_tracked_files(root, &tracked_files);
        let budget = compute_timeout_budget(scale, resolve_timeout_override(root));
        let root_identity = root_handle.as_ref().map(|handle| handle.identity());
        verify_workspace_cargo_graph(root, root_identity, budget.cold_quiescent)?;
        // Cargo can create or update Cargo.lock while resolving the graph.
        let tracked_files = scan_workspace_rust_files(root);

        let ra_bin = resolve_rust_analyzer_bin(root, root_handle.as_ref());
        let mut ra_cmd = Command::new(&ra_bin);
        if let Some(h) = &root_handle {
            h.bind_command_cwd(&mut ra_cmd, root);
        } else {
            ra_cmd.current_dir(root);
        }
        let mut child = ra_cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("spawn {}: {e}", ra_bin.display()))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "rust-analyzer stdin unavailable".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "rust-analyzer stdout unavailable".to_string())?;

        let stdin_arc = Arc::new(Mutex::new(stdin));
        let pending: Arc<Mutex<HashMap<u64, mpsc::Sender<Value>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let activity = Arc::new((Mutex::new(LspActivity::new()), Condvar::new()));
        let alive = Arc::new(AtomicBool::new(true));

        let reader_stdin = Arc::clone(&stdin_arc);
        let reader_pending = Arc::clone(&pending);
        let reader_activity = Arc::clone(&activity);
        let reader_alive = Arc::clone(&alive);

        thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            while let Ok(Some(msg)) = read_lsp_message(&mut reader) {
                {
                    let (lock, cvar) = &*reader_activity;
                    if let Ok(mut guard) = lock.lock() {
                        guard.record_message(&msg, Instant::now());
                        cvar.notify_all();
                    }
                }
                if msg.get("method").is_some() && msg.get("id").is_some() {
                    if let Ok(mut s) = reader_stdin.lock() {
                        handle_server_request(&mut s, &msg);
                    }
                    continue;
                }
                if msg.get("method").is_some() {
                    continue;
                }
                if let Some(id) = msg.get("id").and_then(Value::as_u64) {
                    if let Ok(mut map) = reader_pending.lock() {
                        if let Some(tx) = map.remove(&id) {
                            let _ = tx.send(msg);
                        }
                    }
                }
            }
            // Wake any remaining waiters if rust-analyzer exits unexpectedly.
            reader_alive.store(false, Ordering::Relaxed);
            if let Ok(mut map) = reader_pending.lock() {
                map.clear();
            }
            let (lock, cvar) = &*reader_activity;
            if let Ok(mut guard) = lock.lock() {
                guard.active_progress.clear();
                guard.is_quiescent = true;
                cvar.notify_all();
            }
        });

        let (root_uri, using_proc_cwd) = crate::impact::lsp_root_uri(root, root_handle.is_some());
        let client = Arc::new(Self {
            root: root.to_path_buf(),
            budget,
            stdin: stdin_arc,
            pending,
            activity,
            document_gate: RwLock::new(()),
            alive,
            sync_state: Mutex::new(SyncState {
                tracked_files,
                opened_docs: BTreeSet::new(),
                doc_version: 1,
            }),
            next_req_id: AtomicU64::new(1),
            child: Mutex::new(child),
            root_identity,
            using_proc_cwd,
        });

        // LSP initialize handshake.
        let mut init_params = json!({
            "processId": std::process::id(),
            "rootUri": root_uri,
            "capabilities": {
                "window": { "workDoneProgress": true },
                "workspace": {
                    "didChangeWatchedFiles": { "dynamicRegistration": true }
                },
                "experimental": { "serverStatusNotification": true }
            }
        });
        if let Some(init_opts) = ra_initialization_options(using_proc_cwd) {
            init_params["initializationOptions"] = init_opts;
        }
        let init_resp = client.send_request(
            "initialize",
            init_params,
            budget.initialize,
            budget.initialize,
        )?;
        if init_resp.get("error").is_some() {
            return Err(format!("rust-analyzer initialize error: {init_resp}"));
        }
        client.send_notification("initialized", json!({}))?;
        client.wait_for_quiescent(budget.cold_quiescent, Duration::from_secs(3));
        Ok(client)
    }

    fn send_notification(&self, method: &str, params: Value) -> Result<(), String> {
        let mut s = self
            .stdin
            .lock()
            .map_err(|_| "stdin lock poisoned".to_string())?;
        send_lsp(
            &mut s,
            &json!({
                "jsonrpc": "2.0",
                "method": method,
                "params": params
            }),
        )
    }

    fn send_request(
        &self,
        method: &str,
        params: Value,
        hard_timeout: Duration,
        stall_timeout: Duration,
    ) -> Result<Value, String> {
        let id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        {
            let mut map = self
                .pending
                .lock()
                .map_err(|_| "pending map lock poisoned".to_string())?;
            map.insert(id, tx);
        }
        let send_res = {
            let mut s = self
                .stdin
                .lock()
                .map_err(|_| "stdin lock poisoned".to_string())?;
            send_lsp(
                &mut s,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": method,
                    "params": params
                }),
            )
        };
        if let Err(e) = send_res {
            if let Ok(mut map) = self.pending.lock() {
                map.remove(&id);
            }
            return Err(e);
        }
        let start = Instant::now();
        let hard_deadline = start + hard_timeout;
        loop {
            let now = Instant::now();
            if now >= hard_deadline {
                if let Ok(mut map) = self.pending.lock() {
                    map.remove(&id);
                }
                return Err(format!(
                    "timed out waiting for rust-analyzer {method} (exceeded {}s budget)",
                    hard_timeout.as_secs()
                ));
            }
            let wait_slice = hard_deadline
                .saturating_duration_since(now)
                .min(Duration::from_millis(250));
            match rx.recv_timeout(wait_slice) {
                Ok(val) => return Ok(val),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("rust-analyzer closed stdout unexpectedly".to_string());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    let (is_busy, idle_for) = {
                        let (lock, _) = &*self.activity;
                        lock.lock()
                            .map(|g| (g.is_busy(), g.last_activity.elapsed()))
                            .unwrap_or((false, start.elapsed()))
                    };
                    if should_fail_as_stall(is_busy, start.elapsed(), idle_for, stall_timeout) {
                        if let Ok(mut map) = self.pending.lock() {
                            map.remove(&id);
                        }
                        return Err(format!(
                            "rust-analyzer stalled on {method} (no LSP activity for {}s)",
                            idle_for.as_secs()
                        ));
                    }
                }
            }
        }
    }

    fn wait_for_quiescent(&self, max_wait: Duration, idle_fallback: Duration) {
        let start = Instant::now();
        let deadline = start + max_wait;
        let (lock, cvar) = &*self.activity;
        let Ok(mut guard) = lock.lock() else {
            return;
        };
        while Instant::now() < deadline {
            if !self.alive.load(Ordering::Relaxed) {
                return;
            }
            let active_empty = guard.active_progress.is_empty();
            if guard.is_quiescent
                && active_empty
                && (guard.saw_busy || start.elapsed() > Duration::from_millis(500))
            {
                return;
            }
            if !guard.saw_busy && active_empty && start.elapsed() >= idle_fallback {
                return;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            let step = remaining.min(Duration::from_millis(120));
            let Ok((next, _)) = cvar.wait_timeout(guard, step) else {
                return;
            };
            guard = next;
        }
    }

    fn uri_for_abs_path(&self, path: &Path) -> String {
        if self.using_proc_cwd {
            if let Ok(rel) = path.strip_prefix(&self.root) {
                return crate::impact::lsp_doc_uri(&self.root, &rel.to_string_lossy(), true);
            }
        }
        path_to_file_uri(path)
    }

    fn sync_edits_and_open_target(&self, target_path: &Path) -> Result<String, String> {
        let doc_uri = self.uri_for_abs_path(target_path);
        let mut did_edit = false;
        {
            let mut state = self
                .sync_state
                .lock()
                .map_err(|_| "sync_state lock poisoned".to_string())?;
            let current = scan_workspace_rust_files(&self.root);
            let mut changes = Vec::new();
            let mut changed_rs = Vec::new();
            let mut deleted_rs = Vec::new();
            let mut cargo_changed = false;

            for (path, fp) in &current {
                match state.tracked_files.get(path) {
                    None => {
                        cargo_changed |= is_cargo_input(path);
                        changes.push(json!({ "uri": self.uri_for_abs_path(path), "type": 1 }));
                        if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                            changed_rs.push(path.clone());
                        }
                    }
                    Some(old_fp) if old_fp != fp => {
                        cargo_changed |= is_cargo_input(path);
                        changes.push(json!({ "uri": self.uri_for_abs_path(path), "type": 2 }));
                        if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                            changed_rs.push(path.clone());
                        }
                    }
                    _ => {}
                }
            }
            for old_path in state.tracked_files.keys() {
                if !current.contains_key(old_path) {
                    cargo_changed |= is_cargo_input(old_path);
                    changes.push(json!({ "uri": self.uri_for_abs_path(old_path), "type": 3 }));
                    if old_path.extension().and_then(|e| e.to_str()) == Some("rs") {
                        deleted_rs.push(old_path.clone());
                    }
                }
            }

            if cargo_changed {
                if let Err(err) = verify_workspace_cargo_graph(
                    &self.root,
                    self.root_identity,
                    self.budget.cold_quiescent,
                ) {
                    // An analyzer from the old graph cannot be reused after a failed reload.
                    self.alive.store(false, Ordering::Relaxed);
                    return Err(err);
                }
            }

            if !changes.is_empty() {
                did_edit = true;
                state.tracked_files = current;
                let (lock, _) = &*self.activity;
                if let Ok(mut g) = lock.lock() {
                    g.reset_for_edit(Instant::now());
                }
                let _ = self.send_notification(
                    "workspace/didChangeWatchedFiles",
                    json!({ "changes": changes }),
                );
                for path in &changed_rs {
                    let uri = self.uri_for_abs_path(path);
                    let text = fs::read_to_string(path).unwrap_or_default();
                    state.doc_version += 1;
                    if state.opened_docs.insert(uri.clone()) {
                        let _ = self.send_notification(
                            "textDocument/didOpen",
                            json!({
                                "textDocument": {
                                    "uri": uri,
                                    "languageId": "rust",
                                    "version": state.doc_version,
                                    "text": text
                                }
                            }),
                        );
                    } else {
                        let _ = self.send_notification(
                            "textDocument/didChange",
                            json!({
                                "textDocument": { "uri": uri, "version": state.doc_version },
                                "contentChanges": [{ "text": text }]
                            }),
                        );
                    }
                }
                for path in &deleted_rs {
                    let uri = self.uri_for_abs_path(path);
                    if state.opened_docs.remove(&uri) {
                        let _ = self.send_notification(
                            "textDocument/didClose",
                            json!({ "textDocument": { "uri": uri } }),
                        );
                    }
                }
            }

            // Ensure target document is open in rust-analyzer.
            if state.opened_docs.insert(doc_uri.clone()) {
                let text = fs::read_to_string(target_path).unwrap_or_default();
                state.doc_version += 1;
                let _ = self.send_notification(
                    "textDocument/didOpen",
                    json!({
                        "textDocument": {
                            "uri": doc_uri,
                            "languageId": "rust",
                            "version": state.doc_version,
                            "text": text
                        }
                    }),
                );
            }
        }

        if did_edit {
            self.wait_for_quiescent(Duration::from_millis(900), Duration::from_millis(120));
        }
        Ok(doc_uri)
    }

    fn query_position_definition(
        &self,
        file: &str,
        line: usize,
        col_zero: usize,
    ) -> Result<Vec<Value>, String> {
        let _query = self
            .document_gate
            .read()
            .map_err(|_| "rust-analyzer document lock poisoned".to_string())?;
        if !self.is_alive() {
            return Err("rust-analyzer client stopped".to_string());
        }
        if let Some(expected) = self.root_identity {
            sirius_core::root::verify_root_identity(&self.root, expected)?;
        }
        let target_path = self.root.join(file);
        let doc_uri = self.sync_edits_and_open_target(&target_path)?;
        self.check_workspace_health()?;
        let resp = self.send_request(
            "textDocument/definition",
            json!({
                "textDocument": { "uri": doc_uri },
                "position": {
                    "line": line.saturating_sub(1),
                    "character": col_zero
                }
            }),
            self.budget.references_hard,
            self.budget.stall_timeout,
        )?;
        if let Some(expected) = self.root_identity {
            sirius_core::root::verify_root_identity(&self.root, expected)?;
        }
        self.check_workspace_health()?;
        parse_lsp_references_response(&resp)
    }

    fn query_references(
        &self,
        file: &str,
        line: usize,
        col_zero: usize,
    ) -> Result<Vec<Value>, String> {
        let _query = self
            .document_gate
            .read()
            .map_err(|_| "rust-analyzer document lock poisoned".to_string())?;
        if !self.is_alive() {
            return Err("rust-analyzer client stopped".to_string());
        }
        if let Some(expected) = self.root_identity {
            sirius_core::root::verify_root_identity(&self.root, expected)?;
        }
        let target_path = self.root.join(file);
        let doc_uri = self.sync_edits_and_open_target(&target_path)?;
        self.check_workspace_health()?;
        let resp = self.send_request(
            "textDocument/references",
            json!({
                "textDocument": { "uri": doc_uri },
                "position": {
                    "line": line.saturating_sub(1),
                    "character": col_zero
                },
                "context": { "includeDeclaration": false }
            }),
            self.budget.references_hard,
            self.budget.stall_timeout,
        )?;
        if let Some(expected) = self.root_identity {
            sirius_core::root::verify_root_identity(&self.root, expected)?;
        }
        self.check_workspace_health()?;
        parse_lsp_references_response(&resp)
    }

    fn check_workspace_health(&self) -> Result<(), String> {
        let activity = self
            .activity
            .0
            .lock()
            .map_err(|_| "rust-analyzer activity lock poisoned".to_string())?;
        if let Some(error) = &activity.workspace_error {
            return Err(error.clone());
        }
        Ok(())
    }

    fn change_document(&self, uri: &str, text: &str) -> Result<(), String> {
        let mut state = self
            .sync_state
            .lock()
            .map_err(|_| "sync_state lock poisoned".to_string())?;
        state.doc_version += 1;
        self.send_notification(
            "textDocument/didChange",
            json!({
                "textDocument": { "uri": uri, "version": state.doc_version },
                "contentChanges": [{ "text": text }],
            }),
        )
    }

    fn query_qualified_definition(&self, file: &str, path: &str) -> Result<Vec<Value>, String> {
        let segments = crate::qualified_lookup::path_segments(path)
            .filter(|parts| parts.len() >= 2 && parts[0] == "crate")
            .ok_or_else(|| "invalid crate-relative Rust lookup path".to_string())?;
        let (leaf, parents) = segments
            .split_last()
            .ok_or_else(|| "missing Rust lookup path".to_string())?;
        let prefix = parents.join("::");
        let leaf_column = prefix.encode_utf16().count() + 2;
        let path = format!("{prefix}::{leaf}");
        let _probe = self
            .document_gate
            .write()
            .map_err(|_| "rust-analyzer document lock poisoned".to_string())?;
        if !self.is_alive() {
            return Err("rust-analyzer client stopped".to_string());
        }
        if let Some(expected) = self.root_identity {
            sirius_core::root::verify_root_identity(&self.root, expected)?;
        }
        let workspace = sirius_core::root::discover_root(Some(&self.root), &self.root)
            .map_err(|err| err.to_string())?;
        if workspace.root_identity != self.root_identity {
            return Err("workspace root identity changed before resolving Rust path".to_string());
        }
        let source = workspace
            .read_rel_file_to_string(Path::new(file))?
            .ok_or_else(|| format!("Cargo library source {file} is missing"))?;
        let uri = self.sync_edits_and_open_target(&self.root.join(file))?;
        self.check_workspace_health()?;

        // Query from both namespaces. The anonymous const keeps the probe's local
        // names out of the crate namespace. Keep the appended text off disk.
        let value_prefix = "    fn _sirius_lookup() { let _ = ";
        let type_prefix = "    type _SiriusLookup = ";
        let first_line = source.bytes().filter(|&byte| byte == b'\n').count() + 2;
        let overlay = format!(
            "{source}\nconst _: () = {{\n{value_prefix}{path}; }}\n{type_prefix}{path};\n}};\n"
        );
        if let Err(err) = self.change_document(&uri, &overlay) {
            self.alive.store(false, Ordering::Relaxed);
            return Err(err);
        }
        let definitions = (|| {
            let mut definitions = Vec::new();
            for (offset, prefix) in [value_prefix, type_prefix].into_iter().enumerate() {
                let response = self.send_request(
                    "textDocument/definition",
                    json!({
                        "textDocument": { "uri": uri },
                        "position": {
                            "line": first_line + offset,
                            "character": prefix.len() + leaf_column,
                        }
                    }),
                    self.budget.references_hard,
                    self.budget.stall_timeout,
                )?;
                match response.get("result") {
                    Some(Value::Null) => {}
                    Some(Value::Array(locations)) => definitions.extend(locations.iter().cloned()),
                    Some(location @ Value::Object(_)) => definitions.push(location.clone()),
                    _ => {
                        return Err(format!(
                            "rust-analyzer definition response failed: {response}"
                        ))
                    }
                }
            }
            self.check_workspace_health()?;
            Ok(definitions)
        })();
        let restored = workspace
            .read_rel_file_to_string(Path::new(file))
            .and_then(|current| {
                current.ok_or_else(|| format!("Cargo library source {file} disappeared"))
            })
            .and_then(|current| {
                self.change_document(&uri, &current)?;
                Ok(current == source)
            });
        match restored {
            Ok(true) => definitions,
            Ok(false) => Err(format!(
                "Cargo library source {file} changed during Rust path lookup"
            )),
            Err(err) => {
                self.alive.store(false, Ordering::Relaxed);
                Err(err)
            }
        }
    }
}

struct WorkspaceSlot {
    client: Mutex<Option<Arc<RaClient>>>,
    last_used: Mutex<Instant>,
}

struct Broker {
    slots: Mutex<BTreeMap<PathBuf, Arc<WorkspaceSlot>>>,
    max_workspaces: usize,
}

impl Broker {
    fn new(max_workspaces: usize) -> Self {
        Self {
            slots: Mutex::new(BTreeMap::new()),
            max_workspaces: max_workspaces.max(1),
        }
    }

    fn active_workspaces(&self) -> Vec<String> {
        let Ok(guard) = self.slots.lock() else {
            return Vec::new();
        };
        guard.keys().map(|p| p.display().to_string()).collect()
    }

    fn get_or_start_client(
        &self,
        root: &Path,
        expected_identity: Option<sirius_core::root::RootIdentity>,
    ) -> Result<Arc<RaClient>, String> {
        if let Some(expected) = expected_identity {
            sirius_core::root::verify_root_identity(root, expected)?;
        }
        let canonical = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let slot = {
            let mut guard = self
                .slots
                .lock()
                .map_err(|_| "broker slots lock poisoned".to_string())?;
            if let Some(existing) = guard.get(&canonical) {
                Arc::clone(existing)
            } else {
                // Evict least-recently-used workspace slot when at capacity so multi-worktree swarms
                // never exceed `max_workspaces` resident rust-analyzer instances.
                while guard.len() >= self.max_workspaces {
                    let oldest_key = guard
                        .iter()
                        .min_by_key(|(_, s)| {
                            s.last_used
                                .lock()
                                .map(|t| *t)
                                .unwrap_or_else(|_| Instant::now())
                        })
                        .map(|(k, _)| k.clone());
                    if let Some(k) = oldest_key {
                        guard.remove(&k);
                    } else {
                        break;
                    }
                }
                let created = Arc::new(WorkspaceSlot {
                    client: Mutex::new(None),
                    last_used: Mutex::new(Instant::now()),
                });
                guard.insert(canonical.clone(), Arc::clone(&created));
                created
            }
        };

        if let Ok(mut t) = slot.last_used.lock() {
            *t = Instant::now();
        }

        // Per-workspace init lock ensures N simultaneous cold workers on the same workspace
        // trigger exactly ONE `rust-analyzer` spawn and then multiplex queries in parallel.
        let mut client_guard = slot
            .client
            .lock()
            .map_err(|_| "workspace client lock poisoned".to_string())?;
        if let Some(client) = client_guard.as_ref() {
            let identity_matches = match (expected_identity, client.root_identity) {
                (Some(exp), Some(actual)) => exp == actual,
                _ => true,
            };
            if client.is_alive() && identity_matches {
                return Ok(Arc::clone(client));
            }
            // Cached rust-analyzer exited unexpectedly or belongs to a replaced directory; restart.
            *client_guard = None;
        }
        let started = RaClient::start(&canonical, expected_identity)?;
        *client_guard = Some(Arc::clone(&started));
        Ok(started)
    }

    fn clear_all(&self) {
        if let Ok(mut guard) = self.slots.lock() {
            guard.clear();
        }
    }
}

fn prepare_daemon_socket(sock_path: &Path) -> Result<(), String> {
    // A listener fd can briefly remain open in a dying daemon or a sibling thread's
    // pre-exec forked child. Retry a few times before concluding a live daemon owns it.
    const MAX_LIVE_RETRIES: usize = 8;
    const LIVE_RETRY_DELAY: Duration = Duration::from_millis(10);

    for attempt in 0..MAX_LIVE_RETRIES {
        match fs::symlink_metadata(sock_path) {
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
            Err(err) => {
                return Err(format!(
                    "inspect daemon socket {}: {err}",
                    sock_path.display()
                ))
            }
            Ok(meta) if !is_owned_socket(&meta) => {
                return Err(format!(
                    "refusing unsafe daemon socket {}",
                    sock_path.display()
                ));
            }
            Ok(_) => {}
        }
        match UnixStream::connect(sock_path) {
            Ok(stream) => {
                drop(stream);
                if attempt + 1 == MAX_LIVE_RETRIES {
                    return Err(format!(
                        "sirius daemon already listening at {}",
                        sock_path.display()
                    ));
                }
                thread::sleep(LIVE_RETRY_DELAY);
            }
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
            Err(err) if err.kind() == ErrorKind::ConnectionRefused => {
                return match fs::remove_file(sock_path) {
                    Ok(()) => Ok(()),
                    Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
                    Err(e) => Err(format!(
                        "remove stale daemon socket {}: {e}",
                        sock_path.display()
                    )),
                };
            }
            Err(err) => {
                return Err(format!(
                    "connect to daemon socket {}: {err}",
                    sock_path.display()
                ));
            }
        }
    }
    unreachable!()
}

/// Runs the singular global `rust-analyzer` broker daemon listening on `ra-broker.sock`.
/// Handles concurrent client connections in parallel worker threads with JSON-RPC id multiplexing
/// and a bounded LRU workspace pool.
pub fn run_ra_daemon(
    initial_root: &Path,
    expected_identity: Option<sirius_core::root::RootIdentity>,
    idle_secs: u64,
    prewarm: bool,
) -> Result<(), String> {
    if let Some(expected) = expected_identity {
        sirius_core::root::verify_root_identity(initial_root, expected)?;
    }
    let sock_path = daemon_socket_path(initial_root)?;
    let lock_path = daemon_lock_path(&sock_path);
    if let Some(parent) = sock_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create daemon dir: {e}"))?;
    }
    prepare_daemon_socket(&sock_path)?;
    let _ = fs::write(&lock_path, format!("{}", std::process::id()));

    let listener =
        UnixListener::bind(&sock_path).map_err(|e| format!("bind {}: {e}", sock_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o600));
    }
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("set_nonblocking: {e}"))?;

    let max_workspaces = configured_max_workspaces();
    let broker = Arc::new(Broker::new(max_workspaces));
    let shutdown_flag = Arc::new(AtomicBool::new(false));
    let active_requests = Arc::new(AtomicUsize::new(0));
    let last_activity = Arc::new(Mutex::new(Instant::now()));
    let idle_limit = Duration::from_secs(idle_secs.max(5));

    // Only pre-warm when explicitly requested (manual `sirius daemon start`), and always pass
    // the verified root identity rather than an unauthenticated CLI pathname. Auto-started
    // brokers pass `--no-prewarm` and let the first authenticated query create the slot.
    if prewarm && initial_root.join("Cargo.toml").is_file() {
        let warm_broker = Arc::clone(&broker);
        let warm_root = initial_root.to_path_buf();
        thread::spawn(move || {
            let _ = warm_broker.get_or_start_client(&warm_root, expected_identity);
        });
    }

    while !shutdown_flag.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((mut stream, _)) => {
                if !peer_uid_matches(&stream) {
                    continue;
                }
                if let Ok(mut t) = last_activity.lock() {
                    *t = Instant::now();
                }
                let broker_c = Arc::clone(&broker);
                let shutdown_c = Arc::clone(&shutdown_flag);
                let active_c = Arc::clone(&active_requests);
                let last_c = Arc::clone(&last_activity);
                let fallback_root = initial_root.to_path_buf();

                active_c.fetch_add(1, Ordering::Relaxed);
                thread::spawn(move || {
                    let resp = handle_client_stream(
                        &mut stream,
                        &broker_c,
                        &shutdown_c,
                        &fallback_root,
                        max_workspaces,
                    );
                    if let Ok(encoded) = serde_json::to_string(&resp) {
                        let _ = writeln!(stream, "{encoded}");
                    }
                    if let Ok(mut t) = last_c.lock() {
                        *t = Instant::now();
                    }
                    active_c.fetch_sub(1, Ordering::Relaxed);
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                let idle_elapsed = last_activity
                    .lock()
                    .map(|t| t.elapsed())
                    .unwrap_or(Duration::ZERO);
                if active_requests.load(Ordering::Relaxed) == 0 && idle_elapsed >= idle_limit {
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => break,
        }
    }

    // Remove both files while still listening. Once the socket refuses connections, a
    // replacement daemon may claim these paths, and they are no longer ours to delete.
    let _ = fs::remove_file(&lock_path);
    let _ = fs::remove_file(&sock_path);
    drop(listener);
    broker.clear_all();
    Ok(())
}

fn handle_client_stream(
    stream: &mut UnixStream,
    broker: &Broker,
    shutdown_flag: &AtomicBool,
    fallback_root: &Path,
    max_workspaces: usize,
) -> DaemonResponse {
    let Ok(cloned) = stream.try_clone() else {
        return DaemonResponse {
            ok: false,
            locations: Vec::new(),
            error: Some("failed to clone socket stream".to_string()),
            pid: None,
            max_workspaces: None,
            active_workspaces: Vec::new(),
        };
    };
    let mut reader = BufReader::new(cloned);
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return DaemonResponse {
            ok: false,
            locations: Vec::new(),
            error: Some("empty request".to_string()),
            pid: None,
            max_workspaces: None,
            active_workspaces: Vec::new(),
        };
    }
    let query: DaemonQuery = match serde_json::from_str(line.trim()) {
        Ok(q) => q,
        Err(e) => {
            return DaemonResponse {
                ok: false,
                locations: Vec::new(),
                error: Some(format!("invalid query: {e}")),
                pid: None,
                max_workspaces: None,
                active_workspaces: Vec::new(),
            };
        }
    };

    match query.op.as_str() {
        "shutdown" => {
            shutdown_flag.store(true, Ordering::Relaxed);
            DaemonResponse {
                ok: true,
                locations: Vec::new(),
                error: None,
                pid: Some(std::process::id()),
                max_workspaces: Some(max_workspaces),
                active_workspaces: broker.active_workspaces(),
            }
        }
        "status" => DaemonResponse {
            ok: true,
            locations: Vec::new(),
            error: None,
            pid: Some(std::process::id()),
            max_workspaces: Some(max_workspaces),
            active_workspaces: broker.active_workspaces(),
        },
        "references" | "definition" | VERIFIED_REFERENCES | VERIFIED_DEFINITION => {
            let root = if query.root.is_empty() {
                fallback_root.to_path_buf()
            } else {
                PathBuf::from(&query.root)
            };
            let expected_identity = match (query.expected_dev, query.expected_ino) {
                (Some(dev), Some(ino)) => Some(sirius_core::root::RootIdentity { dev, ino }),
                _ => None,
            };
            let result = broker
                .get_or_start_client(&root, expected_identity)
                .and_then(|client| {
                    if matches!(query.op.as_str(), "definition" | VERIFIED_DEFINITION) {
                        if let Some(path) = query.qualified_path.as_deref() {
                            client.query_qualified_definition(&query.file, path)
                        } else {
                            client.query_position_definition(
                                &query.file,
                                query.line,
                                query.col_zero,
                            )
                        }
                    } else {
                        client.query_references(&query.file, query.line, query.col_zero)
                    }
                });
            match result {
                Ok(locs) => DaemonResponse {
                    ok: true,
                    locations: locs,
                    error: None,
                    pid: None,
                    max_workspaces: None,
                    active_workspaces: Vec::new(),
                },
                Err(e) => DaemonResponse {
                    ok: false,
                    locations: Vec::new(),
                    error: Some(e),
                    pid: None,
                    max_workspaces: None,
                    active_workspaces: Vec::new(),
                },
            }
        }
        other => DaemonResponse {
            ok: false,
            locations: Vec::new(),
            error: Some(format!("unsupported daemon op: {other}")),
            pid: None,
            max_workspaces: None,
            active_workspaces: Vec::new(),
        },
    }
}

fn verify_workspace_cargo_graph(
    root: &Path,
    expected: Option<sirius_core::root::RootIdentity>,
    timeout: Duration,
) -> Result<(), String> {
    let workspace =
        sirius_core::root::discover_root(Some(root), root).map_err(|err| err.to_string())?;
    if workspace.root_identity != expected {
        return Err("workspace root identity changed before Cargo metadata".to_string());
    }
    verify_rust_src(&workspace, timeout)?;
    verify_dependency_resolution(&workspace, timeout)
}

fn is_cargo_input(path: &Path) -> bool {
    match path.file_name().and_then(|name| name.to_str()) {
        Some("Cargo.toml" | "Cargo.lock" | "rust-toolchain" | "rust-toolchain.toml") => true,
        Some("config" | "config.toml") => path
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == ".cargo"),
        _ => false,
    }
}

fn scan_workspace_rust_files(root: &Path) -> BTreeMap<PathBuf, FileFingerprint> {
    let mut map = BTreeMap::new();
    for entry in WalkDir::new(root)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let name = e.file_name().to_string_lossy();
            if e.file_type().is_dir() {
                return !name.starts_with('.') && name != "target" && name != "vendor";
            }
            true
        })
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let is_rust = path.extension().and_then(|e| e.to_str()) == Some("rs");
        if !is_rust && !is_cargo_input(path) {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            map.insert(path.to_path_buf(), (meta.modified().ok(), meta.len()));
        }
    }
    for rel in [".cargo/config", ".cargo/config.toml"] {
        let path = root.join(rel);
        if let Ok(meta) = fs::symlink_metadata(&path) {
            if meta.is_file() {
                map.insert(path, (meta.modified().ok(), meta.len()));
            }
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn timeout_budget_scales_with_code_size_crates_and_lock_deps() {
        let tiny = compute_timeout_budget(
            WorkspaceScale {
                rs_bytes: 10 * 1024,
                rs_files: 3,
                workspace_crates: 1,
                lock_packages: 10,
            },
            None,
        );
        let large = compute_timeout_budget(
            WorkspaceScale {
                rs_bytes: 4 * 1024 * 1024,
                rs_files: 120,
                workspace_crates: 12,
                lock_packages: 300,
            },
            None,
        );
        let tiny_heavy_deps = compute_timeout_budget(
            WorkspaceScale {
                rs_bytes: 20 * 1024,
                rs_files: 2,
                workspace_crates: 1,
                lock_packages: 500,
            },
            None,
        );
        let mega = compute_timeout_budget(
            WorkspaceScale {
                rs_bytes: 200 * 1024 * 1024,
                rs_files: 5000,
                workspace_crates: 200,
                lock_packages: 5000,
            },
            None,
        );

        assert_eq!(tiny.references_hard, Duration::from_secs(15));
        assert_eq!(tiny.cold_quiescent, Duration::from_secs(26));
        assert!(large.references_hard > tiny.references_hard);
        assert!(large.cold_quiescent > tiny.cold_quiescent);
        assert!(tiny_heavy_deps.cold_quiescent > tiny.cold_quiescent + Duration::from_secs(30));
        assert!(tiny_heavy_deps.references_hard > tiny.references_hard);
        // Clamped ceilings on massive repos.
        assert_eq!(mega.cold_quiescent, Duration::from_secs(240));
        assert_eq!(mega.references_hard, Duration::from_secs(120));
        assert_eq!(mega.stall_timeout, Duration::from_secs(30));
        // Client read timeout always exceeds server cold + init + references budget.
        for b in [tiny, large, tiny_heavy_deps, mega] {
            assert!(b.client_read > b.initialize + b.cold_quiescent + b.references_hard);
        }
    }

    #[test]
    fn timeout_budget_honors_explicit_override() {
        let b = compute_timeout_budget(
            WorkspaceScale {
                rs_bytes: 50 * 1024 * 1024,
                rs_files: 500,
                workspace_crates: 40,
                lock_packages: 1000,
            },
            Some(90),
        );
        assert_eq!(b.references_hard, Duration::from_secs(90));
        assert_eq!(b.cold_quiescent, Duration::from_secs(90));
        assert_eq!(b.stall_timeout, Duration::from_secs(30));
        assert!(b.client_read > b.initialize + b.cold_quiescent + b.references_hard);
    }

    #[test]
    fn lsp_activity_tracks_progress_and_distinguishes_busy_from_stall() {
        let mut act = LspActivity::new();
        let t0 = Instant::now();
        act.record_message(
            &json!({
                "jsonrpc": "2.0",
                "method": "$/progress",
                "params": {
                    "token": "rustAnalyzer/Indexing",
                    "value": { "kind": "begin", "title": "Indexing" }
                }
            }),
            t0,
        );
        assert!(act.is_busy());
        // Even after stall_timeout elapses, active progress keeps it from fast-failing as a stall.
        assert!(!should_fail_as_stall(
            act.is_busy(),
            Duration::from_secs(20),
            Duration::from_secs(20),
            Duration::from_secs(15)
        ));

        // Quiescent notification while progress token is still open stays busy.
        act.record_message(
            &json!({
                "jsonrpc": "2.0",
                "method": "experimental/serverStatus",
                "params": { "quiescent": true }
            }),
            t0,
        );
        assert!(act.is_busy());

        // Ending progress token makes server quiescent/idle -> silent hang triggers stall watchdog.
        act.record_message(
            &json!({
                "jsonrpc": "2.0",
                "method": "$/progress",
                "params": {
                    "token": "rustAnalyzer/Indexing",
                    "value": { "kind": "end" }
                }
            }),
            t0,
        );
        assert!(!act.is_busy());
        assert!(should_fail_as_stall(
            act.is_busy(),
            Duration::from_secs(16),
            Duration::from_secs(16),
            Duration::from_secs(15)
        ));
        assert!(!should_fail_as_stall(
            act.is_busy(),
            Duration::from_secs(16),
            Duration::from_secs(2),
            Duration::from_secs(15)
        ));
    }

    #[test]
    fn analyzer_health_error_persists_until_a_new_health_status() {
        let now = Instant::now();
        let mut activity = LspActivity::new();
        activity.record_message(
            &json!({
                "method": "experimental/serverStatus",
                "params": { "health": "error", "quiescent": true, "message": "Failed to load workspaces." }
            }),
            now,
        );
        activity.record_message(&json!({ "id": 2, "result": [] }), now);
        assert_eq!(
            activity.workspace_error.as_deref(),
            Some("workspace_unresolved: rust-analyzer workspace error: Failed to load workspaces.")
        );
        activity.record_message(
            &json!({
                "method": "experimental/serverStatus",
                "params": {
                    "health": "warning",
                    "quiescent": true,
                    "message": "sysroot missing core"
                }
            }),
            now,
        );
        assert_eq!(
            activity.workspace_error.as_deref(),
            Some("workspace_unresolved: rust-analyzer workspace warning: sysroot missing core")
        );
        activity.record_message(
            &json!({
                "method": "experimental/serverStatus",
                "params": { "health": "ok", "quiescent": true }
            }),
            now,
        );
        assert!(activity.workspace_error.is_none());
    }

    #[test]
    fn daemon_start_preserves_live_sockets_and_unrelated_files() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("sirius-broker-{nanos}"));
        fs::create_dir(&dir).unwrap();
        let socket = dir.join("ra.sock");

        fs::write(&socket, "keep").unwrap();
        assert!(prepare_daemon_socket(&socket).is_err());
        assert_eq!(fs::read_to_string(&socket).unwrap(), "keep");
        fs::remove_file(&socket).unwrap();

        let listener = UnixListener::bind(&socket).unwrap();
        assert!(prepare_daemon_socket(&socket).is_err());
        assert!(socket.exists());
        drop(listener);

        prepare_daemon_socket(&socket).unwrap();
        assert!(!socket.exists());
        fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn daemon_stop_preserves_an_owned_socket_that_does_not_answer() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("sirius_stop_{nanos}"));
        fs::create_dir(&dir).unwrap();
        let socket = dir.join("ra.sock");
        let shutdown = DaemonQuery {
            op: "shutdown".to_string(),
            root: dir.display().to_string(),
            file: String::new(),
            line: 0,
            col_zero: 0,
            expected_dev: None,
            expected_ino: None,
            ..Default::default()
        };

        fs::write(&socket, "keep").unwrap();
        assert!(!stop_broker_socket(&socket, &shutdown));
        assert_eq!(fs::read_to_string(&socket).unwrap(), "keep");
        fs::remove_file(&socket).unwrap();

        let listener = UnixListener::bind(&socket).unwrap();
        let server_listener = listener.try_clone().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = server_listener.accept().unwrap();
            let mut request = String::new();
            BufReader::new(&stream).read_line(&mut request).unwrap();
            assert_eq!(
                serde_json::from_str::<DaemonQuery>(&request).unwrap().op,
                "shutdown"
            );
            stream.write_all(b"invalid response\n").unwrap();
        });
        assert!(!stop_broker_socket(&socket, &shutdown));
        server.join().unwrap();
        assert!(socket.exists());

        drop(listener);
        assert!(!stop_broker_socket(&socket, &shutdown));
        assert!(!socket.exists());
        fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn measure_workspace_scale_counts_rs_bytes_crates_and_lock_packages() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("sirius_scale_{nanos}"));
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::create_dir_all(dir.join("target")).unwrap();
        fs::write(dir.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
        fs::write(dir.join("src/lib.rs"), "pub fn hi() {}\n").unwrap();
        fs::write(dir.join("target/ignored.rs"), "pub fn ignored() {}\n").unwrap();
        fs::write(
            dir.join("Cargo.lock"),
            "[[package]]\nname = \"a\"\n\n[[package]]\nname = \"b\"\n",
        )
        .unwrap();

        let scale = measure_workspace_scale(&dir);
        assert_eq!(scale.rs_files, 1);
        assert_eq!(scale.rs_bytes, "pub fn hi() {}\n".len() as u64);
        assert_eq!(scale.workspace_crates, 1);
        assert_eq!(scale.lock_packages, 2);

        let _ = fs::remove_dir_all(&dir);
    }
}
