use crate::adapter::{
    CheckOptions, CollectedItems, HolesOptions, ImpactResult, LanguageAdapter, ProfileOptions,
    RawCheckOutput, RawProfileOutput, RawTestOutput, SigsOptions, TestOptions, TrustOptions,
};
use crate::config::SiriusConfig;
use crate::protocol::{
    CheckStatus, DiagnosticEntry, DoctorCheck, HoleEntry, ImpactRef, Language, ProfileFinding,
    Provenance, ReferenceDeclaration, SymbolEntry, TestFailure, TrustFinding,
    ADAPTER_PROTOCOL_VERSION,
};
use crate::root::WorkspaceRoot;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use walkdir::WalkDir;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdapterHandshake {
    pub ok: bool,
    pub protocol: String,
    pub language: String,
    pub version: String,
    #[serde(default)]
    pub detect_files: Vec<String>,
    #[serde(default)]
    pub detect_extensions: Vec<String>,
    /// Optional subset of `detect_extensions` that trigger workspace auto-activation.
    /// When empty, `detect_extensions` is used for both workspace activation and file routing.
    /// Useful when an extension like `.h` is shared between C and C++ adapters.
    #[serde(default)]
    pub activate_extensions: Vec<String>,
    #[serde(default)]
    pub trust_files: Vec<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ExternalAdapter {
    pub language_id: Language,
    pub command: PathBuf,
    pub args: Vec<String>,
    pub manifest: AdapterHandshake,
}

impl ExternalAdapter {
    pub fn probe(command: PathBuf, args: Vec<String>) -> Result<Self, String> {
        Self::probe_inner(None, None, command, args)
    }

    /// Probes an operator-installed adapter from the current directory, keeping modules under
    /// `root` out of it even when `--root` names a different directory.
    fn probe_isolated_from(
        root: &Path,
        command: PathBuf,
        args: Vec<String>,
    ) -> Result<Self, String> {
        Self::probe_inner(None, Some(root), command, args)
    }

    pub fn probe_in_workspace(
        workspace: &WorkspaceRoot,
        command: PathBuf,
        args: Vec<String>,
    ) -> Result<Self, String> {
        Self::probe_inner(Some(workspace), Some(&workspace.root), command, args)
    }

    fn probe_inner(
        workspace: Option<&WorkspaceRoot>,
        root: Option<&Path>,
        command: PathBuf,
        args: Vec<String>,
    ) -> Result<Self, String> {
        let manifest: AdapterHandshake = invoke_adapter_inner(
            workspace,
            root,
            &command,
            &args,
            &json!({"op": "handshake"}),
            crate::policy::configured_subprocess_timeout(10),
            (256 * 1024, 64 * 1024),
        )?;
        if !manifest.ok {
            return Err(format!(
                "adapter {} handshake returned ok=false",
                command.display()
            ));
        }
        if manifest.protocol != ADAPTER_PROTOCOL_VERSION {
            return Err(format!(
                "adapter {} protocol mismatch: expected {ADAPTER_PROTOCOL_VERSION}, got {}",
                command.display(),
                manifest.protocol
            ));
        }
        if manifest.language.trim().is_empty() {
            return Err(format!(
                "adapter {} returned empty language identifier",
                command.display()
            ));
        }
        let language_id = Language::parse(&manifest.language);
        Ok(Self {
            language_id,
            command,
            args,
            manifest,
        })
    }

    pub fn supports(&self, op: &str) -> bool {
        self.manifest.capabilities.iter().any(|c| c == op)
    }

    /// Returns true if the workspace appears to contain files handled by this external adapter.
    pub fn matches_workspace(&self, root: &Path) -> bool {
        let ws = WorkspaceRoot {
            root: root.to_path_buf(),
            git_root: None,
            languages: Vec::new(),
            rust_manifest: None,
            go_modules: Vec::new(),
            root_identity: None,
            root_handle: None,
            go_module_handles: BTreeMap::new(),
        };
        self.matches_workspace_root(&ws)
    }

    /// Descriptor-confined workspace match check: refuses symlinked marker files and skips
    /// symlinked directories/files when probing for matching extensions.
    pub fn matches_workspace_root(&self, ws: &WorkspaceRoot) -> bool {
        for marker in &self.manifest.detect_files {
            if ws.has_rel_regular_file(Path::new(marker)).unwrap_or(false) {
                return true;
            }
        }
        let probe_exts = if self.manifest.activate_extensions.is_empty() {
            &self.manifest.detect_extensions
        } else {
            &self.manifest.activate_extensions
        };
        Self::workspace_has_extension(ws, probe_exts)
    }

    pub(crate) fn workspace_has_extension(ws: &WorkspaceRoot, probe_exts: &[String]) -> bool {
        if probe_exts.is_empty() {
            return false;
        }
        #[cfg(unix)]
        if let Some(handle) = ws.root_handle.as_ref() {
            return dir_fd_has_matching_extension(handle.as_fd(), probe_exts, 4);
        }
        for entry in WalkDir::new(&ws.root)
            .max_depth(4)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| {
                if e.depth() == 0 {
                    return true;
                }
                if e.file_type().is_symlink() {
                    return false;
                }
                let name = e.file_name().to_string_lossy();
                if e.file_type().is_dir() {
                    return !is_excluded_detect_dir(&name);
                }
                true
            })
            .flatten()
        {
            if entry.file_type().is_symlink() || !entry.file_type().is_file() {
                continue;
            }
            if path_has_matching_extension(entry.path(), probe_exts) {
                return true;
            }
        }
        false
    }

    /// Returns true if a workspace-relative regular file matches this adapter's
    /// `detect_extensions` or `detect_files` (or if the adapter declared neither).
    pub fn matches_rel_file(&self, rel: &Path) -> bool {
        if self.manifest.detect_extensions.is_empty() && self.manifest.detect_files.is_empty() {
            return true;
        }
        if path_has_matching_extension(rel, &self.manifest.detect_extensions) {
            return true;
        }
        let rel_posix = rel.to_string_lossy().replace('\\', "/");
        let name = rel.file_name().and_then(|n| n.to_str());
        self.manifest
            .detect_files
            .iter()
            .any(|f| f == &rel_posix || name == Some(f.as_str()))
    }

    /// Like `matches_rel_file`, but also honors `trust_files` and keeps forwarding
    /// manifest/config files whose extension does not belong to another adapter's source files.
    pub fn matches_trust_rel_file(&self, rel: &Path, other_source_exts: &[String]) -> bool {
        if self.matches_rel_file(rel) {
            return true;
        }
        let rel_posix = rel.to_string_lossy().replace('\\', "/");
        let name = rel.file_name().and_then(|n| n.to_str());
        if self
            .manifest
            .trust_files
            .iter()
            .any(|f| f == &rel_posix || name == Some(f.as_str()))
        {
            return true;
        }
        !path_has_matching_extension(rel, other_source_exts)
    }
}

fn is_excluded_detect_dir(name: &str) -> bool {
    name.starts_with('.')
        || matches!(
            name,
            "target" | "vendor" | "node_modules" | "__pycache__" | "dist" | "build"
        )
}

fn path_has_matching_extension(path: &Path, wanted: &[String]) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    let dotted = format!(".{ext}");
    wanted
        .iter()
        .any(|w| w.eq_ignore_ascii_case(ext) || w.eq_ignore_ascii_case(&dotted))
}

#[cfg(unix)]
fn dir_fd_has_matching_extension(
    dir_fd: std::os::fd::BorrowedFd<'_>,
    wanted: &[String],
    remaining_depth: usize,
) -> bool {
    use std::ffi::CString;
    use std::os::fd::AsFd;
    if remaining_depth == 0 {
        return false;
    }
    let Ok(names) = crate::unix_fd::read_dir_names(dir_fd) else {
        return false;
    };
    for raw in names {
        let Ok(name_str) = std::str::from_utf8(&raw) else {
            continue;
        };
        if name_str.is_empty() || name_str == "." || name_str == ".." {
            continue;
        }
        let Ok(c_name) = CString::new(raw.as_slice()) else {
            continue;
        };
        let Ok(st) = crate::unix_fd::fstatat_nofollow(dir_fd, &c_name) else {
            continue;
        };
        let file_type = st.st_mode & libc::S_IFMT;
        if file_type == libc::S_IFLNK {
            continue;
        }
        if file_type == libc::S_IFREG {
            if path_has_matching_extension(Path::new(name_str), wanted) {
                return true;
            }
        } else if file_type == libc::S_IFDIR
            && remaining_depth > 1
            && !is_excluded_detect_dir(name_str)
        {
            if let Ok(child) = crate::unix_fd::openat_dir_nofollow(dir_fd, &c_name) {
                if dir_fd_has_matching_extension(child.as_fd(), wanted, remaining_depth - 1) {
                    return true;
                }
            }
        }
    }
    false
}

/// Returns true when the operator has explicitly authorized executing external adapter commands
/// declared inside a repository's `.sirius.toml` (`--trust-workspace-adapters` or
/// `SIRIUS_TRUST_WORKSPACE_ADAPTERS=1`).
pub fn workspace_adapters_trusted() -> bool {
    matches!(
        std::env::var("SIRIUS_TRUST_WORKSPACE_ADAPTERS")
            .ok()
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("1" | "true" | "yes")
    )
}

/// Returns language IDs configured in workspace `.sirius.toml` `[adapters.<lang>]` that are
/// currently skipped because workspace adapter execution is not explicitly trusted.
pub fn untrusted_workspace_adapters(config: &SiriusConfig) -> Vec<String> {
    if workspace_adapters_trusted() {
        return Vec::new();
    }
    config
        .adapters
        .iter()
        .filter(|(_, acfg)| !acfg.command.trim().is_empty())
        .map(|(lang, _)| lang.clone())
        .collect()
}

fn load_operator_adapter_config() -> BTreeMap<String, crate::config::AdapterConfig> {
    let candidate = std::env::var("SIRIUS_ADAPTERS_CONFIG")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var("XDG_CONFIG_HOME")
                .ok()
                .filter(|s| !s.is_empty())
                .map(|d| PathBuf::from(d).join("sirius").join("adapters.toml"))
        })
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .filter(|s| !s.is_empty())
                .map(|h| {
                    PathBuf::from(h)
                        .join(".config")
                        .join("sirius")
                        .join("adapters.toml")
                })
        });
    let Some(path) = candidate else {
        return BTreeMap::new();
    };
    let Ok(raw) = fs::read_to_string(&path) else {
        return BTreeMap::new();
    };
    SiriusConfig::parse_toml(&raw)
        .map(|cfg| cfg.adapters)
        .unwrap_or_default()
}

/// Discovers external `sirius.adapter.v1` plugins from operator-trusted sources:
/// 1. `sirius-adapter-<lang>` executables on `$PATH`
/// 2. Operator config (`$SIRIUS_ADAPTERS_CONFIG` or `~/.config/sirius/adapters.toml`)
/// 3. Workspace `.sirius.toml` `[adapters.<lang>]` ONLY when `SIRIUS_TRUST_WORKSPACE_ADAPTERS=1`
///    (or `--trust-workspace-adapters`) is explicitly set by the operator.
pub fn discover_external_adapters(root: &Path, config: &SiriusConfig) -> Vec<ExternalAdapter> {
    let ws = WorkspaceRoot {
        root: root.to_path_buf(),
        git_root: None,
        languages: Vec::new(),
        rust_manifest: None,
        go_modules: Vec::new(),
        root_identity: None,
        root_handle: None,
        go_module_handles: BTreeMap::new(),
    };
    discover_external_adapters_for_workspace(&ws, config)
}

/// Workspace-bound external adapter discovery: probes relative workspace commands directly
/// against `workspace`'s retained directory descriptor rather than converting them into
/// mutable absolute pathnames.
pub fn discover_external_adapters_for_workspace(
    workspace: &WorkspaceRoot,
    config: &SiriusConfig,
) -> Vec<ExternalAdapter> {
    let mut candidates: BTreeMap<String, (PathBuf, Vec<String>, bool)> = BTreeMap::new();

    // 1. Scan `$PATH` for operator-installed `sirius-adapter-<lang>` executables.
    if let Ok(path_env) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_env) {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let stripped = name.strip_suffix(".exe").unwrap_or(name);
                if let Some(lang_raw) = stripped.strip_prefix("sirius-adapter-") {
                    let lang_key = lang_raw.to_ascii_lowercase();
                    if !lang_key.is_empty() && lang_key != "rust" && lang_key != "go" {
                        candidates
                            .entry(lang_key)
                            .or_insert_with(|| (path, Vec::new(), false));
                    }
                }
            }
        }
    }

    // 2. Trusted operator-level config (`~/.config/sirius/adapters.toml` or `$SIRIUS_ADAPTERS_CONFIG`).
    for (lang_key, acfg) in load_operator_adapter_config() {
        if acfg.command.is_empty() {
            continue;
        }
        candidates.insert(lang_key, (PathBuf::from(&acfg.command), acfg.args, false));
    }

    // 3. Workspace `.sirius.toml` `[adapters.<lang>]`: strictly inert unless explicitly trusted!
    if workspace_adapters_trusted() {
        for (lang_key, acfg) in &config.adapters {
            if acfg.command.is_empty() {
                continue;
            }
            let cmd_path = PathBuf::from(&acfg.command);
            let resolved = if cmd_path.is_absolute() {
                cmd_path
            } else if workspace.has_rel_regular_file(&cmd_path).unwrap_or(false) {
                // Keep workspace-local commands relative to the retained root descriptor rather
                // than converting to a mutable absolute pathname; prepend `./` for bare names so
                // exec runs relative to `fchdir`'d cwd instead of searching `$PATH`.
                if cmd_path.components().count() == 1 {
                    PathBuf::from(".").join(&cmd_path)
                } else {
                    cmd_path
                }
            } else {
                cmd_path
            };
            candidates.insert(lang_key.clone(), (resolved, acfg.args.clone(), true));
        }
    }

    let mut adapters = Vec::new();
    for (_lang, (cmd, args, bind_to_workspace)) in candidates {
        let probed = if bind_to_workspace {
            ExternalAdapter::probe_in_workspace(workspace, cmd, args)
        } else {
            ExternalAdapter::probe_isolated_from(&workspace.root, cmd, args)
        };
        if let Ok(adapter) = probed {
            adapters.push(adapter);
        }
    }
    adapters
}

pub fn invoke_adapter<Req, Resp>(command: &Path, args: &[String], req: &Req) -> Result<Resp, String>
where
    Req: Serialize,
    Resp: for<'de> Deserialize<'de>,
{
    let timeout = crate::policy::configured_subprocess_timeout(60);
    invoke_adapter_with_limits(
        command,
        args,
        req,
        timeout,
        16 * 1024 * 1024,
        2 * 1024 * 1024,
    )
}

fn invoke_adapter_in_workspace<Req, Resp>(
    workspace: &WorkspaceRoot,
    command: &Path,
    args: &[String],
    req: &Req,
) -> Result<Resp, String>
where
    Req: Serialize,
    Resp: for<'de> Deserialize<'de>,
{
    let timeout = crate::policy::configured_subprocess_timeout(60);
    invoke_adapter_inner(
        Some(workspace),
        Some(&workspace.root),
        command,
        args,
        req,
        timeout,
        (16 * 1024 * 1024, 2 * 1024 * 1024),
    )
}

pub fn invoke_adapter_with_limits<Req, Resp>(
    command: &Path,
    args: &[String],
    req: &Req,
    timeout: std::time::Duration,
    max_stdout_bytes: usize,
    max_stderr_bytes: usize,
) -> Result<Resp, String>
where
    Req: Serialize,
    Resp: for<'de> Deserialize<'de>,
{
    invoke_adapter_inner(
        None,
        None,
        command,
        args,
        req,
        timeout,
        (max_stdout_bytes, max_stderr_bytes),
    )
}

/// Returns the `PYTHONPATH` entries that cannot load modules from `root`.
///
/// Adapters run with the workspace as their working directory, so Python resolves empty and
/// relative entries inside it. Absolute entries are dropped when they lie in the workspace or
/// contain it: a repository directory can itself be imported as a package from its parent.
fn python_path_outside(value: &OsStr, root: &Path) -> Vec<PathBuf> {
    let canonical_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let overlaps = |path: &Path| {
        [root, canonical_root.as_path()]
            .iter()
            .any(|root| path.starts_with(root) || root.starts_with(path))
    };
    std::env::split_paths(value)
        .filter(|entry| {
            entry.is_absolute()
                && !overlaps(entry)
                && !fs::canonicalize(entry).is_ok_and(|resolved| overlaps(&resolved))
        })
        .collect()
}

/// Keeps workspace modules out of Python adapters whose launchers do not pass `-I`, such as the
/// console scripts pip generates. These import before any adapter code could clean `sys.path`.
/// `root` is the workspace, or the current directory when the caller has none.
fn isolate_python_path(cmd: &mut Command, root: Option<&Path>) -> Result<(), String> {
    let Some(value) = std::env::var_os("PYTHONPATH") else {
        return Ok(());
    };
    let cwd;
    let root = match root {
        Some(root) => root,
        None => {
            cwd = std::env::current_dir().map_err(|e| e.to_string())?;
            &cwd
        }
    };
    let kept = python_path_outside(&value, root);
    if kept.is_empty() {
        cmd.env_remove("PYTHONPATH");
    } else {
        cmd.env(
            "PYTHONPATH",
            std::env::join_paths(kept).map_err(|e| e.to_string())?,
        );
    }
    Ok(())
}

fn invoke_adapter_inner<Req, Resp>(
    workspace: Option<&WorkspaceRoot>,
    root: Option<&Path>,
    command: &Path,
    args: &[String],
    req: &Req,
    timeout: std::time::Duration,
    limits: (usize, usize),
) -> Result<Resp, String>
where
    Req: Serialize,
    Resp: for<'de> Deserialize<'de>,
{
    let (max_stdout_bytes, max_stderr_bytes) = limits;
    let mut payload = serde_json::to_string(req).map_err(|e| e.to_string())?;
    payload.push('\n');

    let mut cmd = Command::new(command);
    if let Some(ws) = workspace {
        ws.prepare_command(&mut cmd)?;
    }
    cmd.args(args);
    isolate_python_path(&mut cmd, root)?;
    let label = format!("external adapter {}", command.display());
    let output = crate::policy::run_bounded_command(
        &mut cmd,
        Some(payload.as_bytes()),
        timeout,
        max_stdout_bytes,
        max_stderr_bytes,
        &label,
    )?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "external adapter {} exited {}: {}",
            command.display(),
            output.status,
            stderr.trim()
        ));
    }
    if output.stdout_truncated {
        return Err(format!(
            "external adapter {} exceeded stdout output limit ({} bytes)",
            command.display(),
            max_stdout_bytes
        ));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let first_line = stdout
        .lines()
        .find(|l| !l.trim().is_empty())
        .ok_or_else(|| format!("empty stdout from external adapter {}", command.display()))?;

    serde_json::from_str::<Resp>(first_line).map_err(|e| {
        format!(
            "invalid JSON from external adapter {}: {e}",
            command.display()
        )
    })
}

#[derive(Deserialize)]
struct SigsResp {
    ok: bool,
    #[serde(default)]
    symbols: Vec<SymbolEntry>,
    #[serde(default)]
    warnings: Vec<String>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Deserialize)]
struct TrustResp {
    ok: bool,
    #[serde(default)]
    findings: Vec<TrustFinding>,
    #[serde(default)]
    warnings: Vec<String>,
    #[serde(default)]
    skipped_symlinks: usize,
    #[serde(default)]
    excluded_dirs_with_sources: usize,
    #[serde(default)]
    changed_unscanned_files: Vec<String>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Deserialize)]
struct HolesResp {
    ok: bool,
    #[serde(default)]
    holes: Vec<HoleEntry>,
    #[serde(default)]
    warnings: Vec<String>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Deserialize)]
struct AdapterImpactRef {
    file: String,
    line: usize,
    #[serde(default)]
    column: usize,
    #[serde(default)]
    enclosing_symbol: Option<String>,
    #[serde(default)]
    declaration: Option<ReferenceDeclaration>,
    #[serde(default)]
    snippet: String,
    #[serde(default)]
    is_test: bool,
    provenance: Provenance,
}

impl From<AdapterImpactRef> for ImpactRef {
    fn from(raw: AdapterImpactRef) -> Self {
        Self {
            file: raw.file,
            line: raw.line,
            column: raw.column,
            enclosing_symbol: raw.enclosing_symbol,
            declaration: raw.declaration,
            snippet: raw.snippet,
            is_test: raw.is_test,
            provenance: raw.provenance,
        }
    }
}

#[derive(Deserialize)]
struct ImpactResp {
    ok: bool,
    #[serde(default)]
    provenance: Option<Provenance>,
    #[serde(default)]
    cold_start_ms: Option<u64>,
    #[serde(default)]
    references: Vec<AdapterImpactRef>,
    #[serde(default)]
    warnings: Vec<String>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Deserialize)]
struct CheckResp {
    ok: bool,
    #[serde(default)]
    diagnostics: Vec<DiagnosticEntry>,
    #[serde(default)]
    raw_log: String,
    #[serde(default)]
    exit_code: Option<i32>,
    #[serde(default)]
    invocation_errors: Vec<String>,
    #[serde(default)]
    selected_targets: Vec<String>,
    #[serde(default)]
    warnings: Vec<String>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Deserialize)]
struct TestResp {
    ok: bool,
    #[serde(default)]
    selected_targets: Vec<String>,
    #[serde(default)]
    passed: usize,
    #[serde(default)]
    failed: usize,
    #[serde(default)]
    ignored: usize,
    #[serde(default)]
    failures: Vec<TestFailure>,
    #[serde(default)]
    raw_log: String,
    #[serde(default)]
    incomplete_selection: bool,
    #[serde(default)]
    warnings: Vec<String>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Deserialize)]
struct ProfileResp {
    ok: bool,
    #[serde(default)]
    findings: Vec<ProfileFinding>,
    #[serde(default)]
    message: Option<String>,
}

fn adapter_request_root(workspace: &WorkspaceRoot) -> String {
    if workspace.root_handle.is_some() {
        ".".to_string()
    } else {
        workspace.root.display().to_string()
    }
}

impl ExternalAdapter {
    pub fn doctor_checks_for_workspace(
        &self,
        workspace: &WorkspaceRoot,
        active: bool,
    ) -> Vec<DoctorCheck> {
        let mut checks = self.doctor_checks(workspace);
        if !active || !self.supports("doctor") {
            return checks;
        }
        #[derive(Deserialize)]
        struct DoctorResp {
            ok: bool,
            #[serde(default)]
            impact_ready: Option<bool>,
            #[serde(default)]
            workspace_resolved: Option<bool>,
            #[serde(default)]
            summary: Option<String>,
            #[serde(default)]
            hint: Option<String>,
            #[serde(default)]
            message: Option<String>,
        }
        match invoke_adapter_in_workspace::<_, DoctorResp>(
            workspace,
            &self.command,
            &self.args,
            &json!({
                "op": "doctor",
                "root": adapter_request_root(workspace),
            }),
        ) {
            Ok(resp) if resp.ok => {
                let impact_ready = resp.impact_ready.unwrap_or(true);
                let workspace_resolved = resp.workspace_resolved.unwrap_or(true);
                let ready = impact_ready && workspace_resolved;
                checks.push(DoctorCheck {
                    id: format!("external_adapter_{}_impact", self.language_id.as_str()),
                    status: if ready {
                        CheckStatus::Pass
                    } else {
                        CheckStatus::Fail
                    },
                    summary: resp.summary.unwrap_or_else(|| {
                        if ready {
                            format!(
                                "External adapter '{}' impact prerequisites and workspace resolution verified.",
                                self.language_id.as_str()
                            )
                        } else {
                            format!(
                                "External adapter '{}' cannot resolve semantic impact in this workspace.",
                                self.language_id.as_str()
                            )
                        }
                    }),
                    provenance: Provenance::Advisory,
                    path: Some(self.command.display().to_string()),
                    version: Some(self.manifest.version.clone()),
                    hint: if ready { None } else { resp.hint },
                });
            }
            Ok(resp) => {
                let msg = resp.message.unwrap_or_default();
                if !msg.to_ascii_lowercase().contains("unsupported op") {
                    checks.push(DoctorCheck {
                        id: format!("external_adapter_{}_impact", self.language_id.as_str()),
                        status: CheckStatus::Fail,
                        summary: format!(
                            "External adapter '{}' doctor probe failed: {msg}",
                            self.language_id.as_str()
                        ),
                        provenance: Provenance::Advisory,
                        path: Some(self.command.display().to_string()),
                        version: Some(self.manifest.version.clone()),
                        hint: resp.hint,
                    });
                }
            }
            Err(err) => {
                checks.push(DoctorCheck {
                    id: format!("external_adapter_{}_impact", self.language_id.as_str()),
                    status: CheckStatus::Fail,
                    summary: format!(
                        "External adapter '{}' doctor probe errored: {err}",
                        self.language_id.as_str()
                    ),
                    provenance: Provenance::Advisory,
                    path: Some(self.command.display().to_string()),
                    version: Some(self.manifest.version.clone()),
                    hint: None,
                });
            }
        }
        checks
    }
}

impl LanguageAdapter for ExternalAdapter {
    fn language(&self) -> Language {
        self.language_id.clone()
    }

    fn doctor_checks(&self, _workspace: &WorkspaceRoot) -> Vec<DoctorCheck> {
        vec![DoctorCheck {
            id: format!("external_adapter_{}", self.language_id.as_str()),
            status: CheckStatus::Pass,
            summary: format!(
                "External adapter '{}' verified ({}, ops: {}).",
                self.language_id.as_str(),
                self.manifest.protocol,
                self.manifest.capabilities.join(", ")
            ),
            provenance: Provenance::Advisory,
            path: Some(self.command.display().to_string()),
            version: Some(self.manifest.version.clone()),
            hint: None,
        }]
    }

    fn collect_sigs(
        &self,
        workspace: &WorkspaceRoot,
        opts: &SigsOptions,
    ) -> Result<CollectedItems<SymbolEntry>, String> {
        if !self.supports("sigs") {
            return Ok(CollectedItems::default());
        }
        let resp: SigsResp = invoke_adapter_in_workspace(
            workspace,
            &self.command,
            &self.args,
            &json!({
                "op": "sigs",
                "root": adapter_request_root(workspace),
                "scope": opts.scope,
                "include_tests": opts.include_tests,
                "supports_class_kind": true
            }),
        )?;
        if !resp.ok {
            return Err(resp
                .message
                .unwrap_or_else(|| "external sigs failed".into()));
        }
        Ok(CollectedItems {
            items: resp.symbols,
            warnings: resp.warnings,
            ..Default::default()
        })
    }

    fn collect_lookup_symbols(
        &self,
        workspace: &WorkspaceRoot,
        opts: &SigsOptions,
    ) -> Result<CollectedItems<SymbolEntry>, String> {
        if !self.supports("lookup") {
            return self.collect_sigs(workspace, opts);
        }
        let resp: SigsResp = invoke_adapter_in_workspace(
            workspace,
            &self.command,
            &self.args,
            &json!({
                "op": "lookup",
                "root": adapter_request_root(workspace),
                "scope": opts.scope,
                "include_tests": opts.include_tests,
                "file": Value::Null,
                "supports_class_kind": true
            }),
        )?;
        if !resp.ok {
            return Err(resp
                .message
                .unwrap_or_else(|| "external lookup failed".into()));
        }
        Ok(CollectedItems {
            items: resp.symbols,
            warnings: resp.warnings,
            ..Default::default()
        })
    }

    fn collect_lookup_symbols_at(
        &self,
        workspace: &WorkspaceRoot,
        opts: &SigsOptions,
        file: &str,
    ) -> Result<CollectedItems<SymbolEntry>, String> {
        if !self.supports("lookup") {
            return self.collect_sigs(workspace, opts);
        }
        let resp: SigsResp = invoke_adapter_in_workspace(
            workspace,
            &self.command,
            &self.args,
            &json!({
                "op": "lookup",
                "root": adapter_request_root(workspace),
                "scope": opts.scope,
                "include_tests": opts.include_tests,
                "file": file,
                "supports_class_kind": true
            }),
        )?;
        if !resp.ok {
            return Err(resp
                .message
                .unwrap_or_else(|| "external lookup failed".into()));
        }
        Ok(CollectedItems {
            items: resp.symbols,
            warnings: resp.warnings,
            ..Default::default()
        })
    }

    fn resolve_qualified_lookup(
        &self,
        workspace: &WorkspaceRoot,
        opts: &SigsOptions,
        query: &str,
    ) -> Result<Vec<SymbolEntry>, String> {
        if !self.supports("resolve_qualified") {
            return Ok(Vec::new());
        }
        let resp: SigsResp = invoke_adapter_in_workspace(
            workspace,
            &self.command,
            &self.args,
            &json!({
                "op": "resolve_qualified",
                "root": adapter_request_root(workspace),
                "scope": opts.scope,
                "include_tests": opts.include_tests,
                "query": query
            }),
        )?;
        if !resp.ok {
            return Err(resp
                .message
                .unwrap_or_else(|| "external resolve_qualified failed".into()));
        }
        Ok(resp.symbols)
    }

    fn run_check(
        &self,
        workspace: &WorkspaceRoot,
        opts: &CheckOptions,
    ) -> Result<RawCheckOutput, String> {
        if !self.supports("check") {
            return Ok(RawCheckOutput::default());
        }
        let resp: CheckResp = invoke_adapter_in_workspace(
            workspace,
            &self.command,
            &self.args,
            &json!({
                "op": "check",
                "root": adapter_request_root(workspace),
                "offline": opts.offline,
                "scopes": opts.scopes,
                "package_only": opts.package_only,
                "packages": opts.packages
            }),
        )?;
        if !resp.ok {
            return Err(resp
                .message
                .unwrap_or_else(|| "external check failed".into()));
        }
        let exit_code = resp
            .exit_code
            .or(Some(if resp.invocation_errors.is_empty() {
                0
            } else {
                1
            }));
        Ok(RawCheckOutput {
            diagnostics: resp.diagnostics,
            raw_log: resp.raw_log,
            exit_code,
            invocation_errors: resp.invocation_errors,
            selected_targets: resp.selected_targets,
            warnings: resp.warnings,
        })
    }

    fn collect_trust(
        &self,
        workspace: &WorkspaceRoot,
        opts: &TrustOptions,
    ) -> Result<CollectedItems<TrustFinding>, String> {
        if !self.supports("trust") {
            return Ok(CollectedItems::default());
        }
        let resp: TrustResp = invoke_adapter_in_workspace(
            workspace,
            &self.command,
            &self.args,
            &json!({
                "op": "trust",
                "root": adapter_request_root(workspace),
                "scope": opts.scope,
                "include_tests": opts.include_tests,
                "extra_files": opts.extra_files,
                "scan_vendor": opts.scan_vendor
            }),
        )?;
        if !resp.ok {
            return Err(resp
                .message
                .unwrap_or_else(|| "external trust failed".into()));
        }
        Ok(CollectedItems {
            items: resp.findings,
            warnings: resp.warnings,
            skipped_symlinks: resp.skipped_symlinks,
            excluded_dirs_with_sources: resp.excluded_dirs_with_sources,
            changed_unscanned_files: resp.changed_unscanned_files,
        })
    }

    fn analyze_impact(
        &self,
        workspace: &WorkspaceRoot,
        target: &SymbolEntry,
        strict_provenance: bool,
    ) -> Result<ImpactResult, String> {
        if !self.supports("impact") {
            return Err(format!(
                "external adapter '{}' does not implement `impact`",
                self.language_id.as_str()
            ));
        }
        let resp: ImpactResp = invoke_adapter_in_workspace(
            workspace,
            &self.command,
            &self.args,
            &json!({
                "op": "impact",
                "root": adapter_request_root(workspace),
                "target": target,
                "strict_provenance": strict_provenance
            }),
        )?;
        if !resp.ok {
            return Err(resp
                .message
                .unwrap_or_else(|| "external impact failed".into()));
        }
        let provenance = resp.provenance.unwrap_or(Provenance::AstOnly);
        if strict_provenance
            && !matches!(
                provenance,
                Provenance::CompilerVerified | Provenance::LspResolved
            )
        {
            return Err(format!(
                "strict_provenance: external adapter '{}' returned {:?}; refusing fallback",
                self.language_id.as_str(),
                provenance
            ));
        }
        Ok(ImpactResult {
            provenance,
            cold_start_ms: resp.cold_start_ms,
            references: resp.references.into_iter().map(ImpactRef::from).collect(),
            warnings: resp.warnings,
        })
    }

    fn collect_holes(
        &self,
        workspace: &WorkspaceRoot,
        opts: &HolesOptions,
    ) -> Result<CollectedItems<HoleEntry>, String> {
        if !self.supports("holes") {
            return Ok(CollectedItems::default());
        }
        let resp: HolesResp = invoke_adapter_in_workspace(
            workspace,
            &self.command,
            &self.args,
            &json!({
                "op": "holes",
                "root": adapter_request_root(workspace),
                "scope": opts.scope,
                "include_tests": opts.include_tests
            }),
        )?;
        if !resp.ok {
            return Err(resp
                .message
                .unwrap_or_else(|| "external holes failed".into()));
        }
        Ok(CollectedItems {
            items: resp.holes,
            warnings: resp.warnings,
            ..Default::default()
        })
    }

    fn run_tests(
        &self,
        workspace: &WorkspaceRoot,
        opts: &TestOptions,
    ) -> Result<RawTestOutput, String> {
        if !self.supports("test") {
            return Ok(RawTestOutput::default());
        }
        let resp: TestResp = invoke_adapter_in_workspace(
            workspace,
            &self.command,
            &self.args,
            &json!({
                "op": "test",
                "root": adapter_request_root(workspace),
                "affected_only": opts.affected_only,
                "offline": opts.offline,
                "changed_files": opts.changed_files,
                "scopes": opts.scopes
            }),
        )?;
        if !resp.ok {
            return Err(resp
                .message
                .unwrap_or_else(|| "external test failed".into()));
        }
        Ok(RawTestOutput {
            selected_targets: resp.selected_targets,
            passed: resp.passed,
            failed: resp.failed,
            ignored: resp.ignored,
            failures: resp.failures,
            raw_log: resp.raw_log,
            incomplete_selection: resp.incomplete_selection,
            warnings: resp.warnings,
        })
    }

    fn check_profile(
        &self,
        workspace: &WorkspaceRoot,
        opts: &ProfileOptions,
    ) -> Result<RawProfileOutput, String> {
        if !self.supports("profile") {
            return Ok(RawProfileOutput::default());
        }
        let resp: ProfileResp = invoke_adapter_in_workspace(
            workspace,
            &self.command,
            &self.args,
            &json!({
                "op": "profile",
                "root": adapter_request_root(workspace),
                "offline": opts.offline,
                "canonical_format": opts.config.canonical_format
            }),
        )?;
        if !resp.ok {
            return Err(resp
                .message
                .unwrap_or_else(|| "external profile failed".into()));
        }
        Ok(RawProfileOutput {
            findings: resp.findings,
            selected_targets: Vec::new(),
        })
    }
}

// ---------- Conformance verifier (`sirius adapter-test <binary>`) ----------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConformanceCheck {
    pub id: String,
    pub passed: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdapterConformanceReport {
    pub ok: bool,
    pub protocol: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    pub checks: Vec<ConformanceCheck>,
}

pub fn run_adapter_conformance(command: &Path, workspace_root: &Path) -> AdapterConformanceReport {
    let mut checks = Vec::new();
    let args: Vec<String> = Vec::new();

    // 1. Handshake conformance.
    let adapter = match ExternalAdapter::probe_isolated_from(
        workspace_root,
        command.to_path_buf(),
        args.clone(),
    ) {
        Ok(a) => {
            checks.push(ConformanceCheck {
                id: "handshake".to_string(),
                passed: true,
                detail: format!(
                    "language={} version={} protocol={} capabilities=[{}]",
                    a.language_id.as_str(),
                    a.manifest.version,
                    a.manifest.protocol,
                    a.manifest.capabilities.join(", ")
                ),
            });
            a
        }
        Err(err) => {
            checks.push(ConformanceCheck {
                id: "handshake".to_string(),
                passed: false,
                detail: err,
            });
            return AdapterConformanceReport {
                ok: false,
                protocol: ADAPTER_PROTOCOL_VERSION.to_string(),
                command: command.display().to_string(),
                language: None,
                version: None,
                capabilities: Vec::new(),
                checks,
            };
        }
    };

    // 2. Fail-closed on unsupported op.
    match invoke_adapter::<Value, Value>(
        command,
        &args,
        &json!({"op": "__sirius_conformance_unknown_op__"}),
    ) {
        Ok(val) => {
            let ok_false = val.get("ok").and_then(Value::as_bool) == Some(false);
            let has_msg = val
                .get("message")
                .and_then(Value::as_str)
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);
            checks.push(ConformanceCheck {
                id: "unknown_op_fail_closed".to_string(),
                passed: ok_false && has_msg,
                detail: if ok_false && has_msg {
                    "Returned ok=false with diagnostic message for unknown op.".to_string()
                } else {
                    format!("Expected {{\"ok\":false,\"message\":\"...\"}}, got {val}")
                },
            });
        }
        Err(err) => checks.push(ConformanceCheck {
            id: "unknown_op_fail_closed".to_string(),
            passed: false,
            detail: format!("Failed to parse error JSON for unknown op: {err}"),
        }),
    }

    let ws =
        crate::root::discover_root(Some(workspace_root), workspace_root).unwrap_or_else(|_| {
            WorkspaceRoot {
                root: workspace_root.to_path_buf(),
                git_root: None,
                languages: vec![adapter.language()],
                rust_manifest: None,
                go_modules: Vec::new(),
                root_identity: None,
                root_handle: None,
                go_module_handles: BTreeMap::new(),
            }
        });

    // 3. Validate advertised capabilities.
    let valid_ops: BTreeSet<&str> = [
        "sigs",
        "lookup",
        "resolve_qualified",
        "trust",
        "holes",
        "impact",
        "doctor",
        "check",
        "test",
        "profile",
    ]
    .into_iter()
    .collect();
    let unknown_caps: Vec<String> = adapter
        .manifest
        .capabilities
        .iter()
        .filter(|c| !valid_ops.contains(c.as_str()))
        .cloned()
        .collect();
    checks.push(ConformanceCheck {
        id: "capabilities_known".to_string(),
        passed: unknown_caps.is_empty() && !adapter.manifest.capabilities.is_empty(),
        detail: if unknown_caps.is_empty() && !adapter.manifest.capabilities.is_empty() {
            format!(
                "All {} advertised capability op(s) recognized.",
                adapter.manifest.capabilities.len()
            )
        } else if adapter.manifest.capabilities.is_empty() {
            "Adapter advertised zero capabilities.".to_string()
        } else {
            format!("Unrecognized capability ops: {}", unknown_caps.join(", "))
        },
    });

    // 4. Verify the adapter accepts the capability-relative `"root": "."` contract inside an
    // fchdir-bound working directory with `PWD` cleared.
    if let Some(probe_cap) = ["sigs", "trust", "holes", "check", "profile"]
        .into_iter()
        .find(|cap| adapter.supports(cap))
    {
        let probe_req = match probe_cap {
            "sigs" | "trust" | "holes" => json!({
                "op": probe_cap,
                "root": ".",
                "scope": Value::Null,
                "include_tests": false
            }),
            "check" => json!({ "op": "check", "root": ".", "offline": true }),
            _ => json!({ "op": "profile", "root": ".", "offline": true, "canonical_format": true }),
        };
        match invoke_adapter_in_workspace::<Value, Value>(&ws, command, &args, &probe_req) {
            Ok(val) if val.get("ok").and_then(Value::as_bool) == Some(true) => {
                checks.push(ConformanceCheck {
                    id: "relative_root_capability".to_string(),
                    passed: true,
                    detail: format!(
                        "Accepted relative root '.' under bound cwd for op '{probe_cap}' (protocol acceptance probe; does not validate concurrent filesystem races)."
                    ),
                });
            }
            Ok(val) => checks.push(ConformanceCheck {
                id: "relative_root_capability".to_string(),
                passed: false,
                detail: format!("Adapter rejected relative root '.' for op '{probe_cap}': {val}"),
            }),
            Err(err) => checks.push(ConformanceCheck {
                id: "relative_root_capability".to_string(),
                passed: false,
                detail: format!("Relative root '.' probe failed for op '{probe_cap}': {err}"),
            }),
        }
    }

    // 5. Verify scoped read-only ops reject parent-directory traversal (`..`) fail-closed.
    if let Some(scope_cap) = ["sigs", "trust", "holes", "lookup"]
        .into_iter()
        .find(|cap| adapter.supports(cap))
    {
        let escape_req = json!({
            "op": scope_cap,
            "root": ".",
            "scope": "../__sirius_outside_escape__",
            "include_tests": false
        });
        match invoke_adapter_in_workspace::<Value, Value>(&ws, command, &args, &escape_req) {
            Ok(val)
                if val.get("ok").and_then(Value::as_bool) == Some(false)
                    && val
                        .get("message")
                        .and_then(Value::as_str)
                        .is_some_and(|m| !m.trim().is_empty()) =>
            {
                checks.push(ConformanceCheck {
                    id: "scope_escape_rejected".to_string(),
                    passed: true,
                    detail: format!(
                        "Rejected parent-directory scope traversal with ok=false for op '{scope_cap}'."
                    ),
                });
            }
            Ok(val) => checks.push(ConformanceCheck {
                id: "scope_escape_rejected".to_string(),
                passed: false,
                detail: format!(
                    "Expected {{\"ok\":false,\"message\":\"...\"}} for parent-directory scope traversal in op '{scope_cap}', got: {val}"
                ),
            }),
            Err(err) if err.contains(" exited ") => checks.push(ConformanceCheck {
                id: "scope_escape_rejected".to_string(),
                passed: true,
                detail: format!(
                    "Rejected parent-directory scope traversal with non-zero exit for op '{scope_cap}': {err}"
                ),
            }),
            Err(err) => checks.push(ConformanceCheck {
                id: "scope_escape_rejected".to_string(),
                passed: false,
                detail: format!(
                    "Adapter failed with malformed/timed-out output instead of rejecting scope traversal in op '{scope_cap}': {err}"
                ),
            }),
        }
    }

    if adapter.supports("sigs") {
        let opts = SigsOptions {
            scope: None,
            include_tests: false,
        };
        match (
            adapter.collect_sigs(&ws, &opts),
            adapter.collect_sigs(&ws, &opts),
        ) {
            (Ok(first), Ok(second)) => {
                let deterministic = first == second;
                checks.push(ConformanceCheck {
                    id: "op_sigs_deterministic".to_string(),
                    passed: deterministic,
                    detail: if deterministic {
                        format!(
                            "Returned {} symbol(s) deterministically.",
                            first.items.len()
                        )
                    } else {
                        "Two consecutive sigs calls returned differing output order/content."
                            .to_string()
                    },
                });
            }
            (Err(e), _) | (_, Err(e)) => checks.push(ConformanceCheck {
                id: "op_sigs_deterministic".to_string(),
                passed: false,
                detail: e,
            }),
        }
    }

    if adapter.supports("lookup") {
        match adapter.collect_lookup_symbols(
            &ws,
            &SigsOptions {
                scope: None,
                include_tests: false,
            },
        ) {
            Ok(collected) => checks.push(ConformanceCheck {
                id: "op_lookup".to_string(),
                passed: true,
                detail: format!("Returned {} lookup symbol(s).", collected.items.len()),
            }),
            Err(e) => checks.push(ConformanceCheck {
                id: "op_lookup".to_string(),
                passed: false,
                detail: e,
            }),
        }
    }

    if adapter.supports("trust") {
        match adapter.collect_trust(
            &ws,
            &TrustOptions {
                scope: None,
                include_tests: false,
                extra_files: Vec::new(),
                scan_vendor: false,
            },
        ) {
            Ok(collected) => checks.push(ConformanceCheck {
                id: "op_trust".to_string(),
                passed: true,
                detail: format!(
                    "Returned {} advisory trust finding(s) (skipped_symlinks={}, excluded_dirs_with_sources={}, warnings={}).",
                    collected.items.len(),
                    collected.skipped_symlinks,
                    collected.excluded_dirs_with_sources,
                    collected.warnings.len()
                ),
            }),
            Err(e) => checks.push(ConformanceCheck {
                id: "op_trust".to_string(),
                passed: false,
                detail: e,
            }),
        }
    }

    if adapter.supports("holes") {
        match adapter.collect_holes(
            &ws,
            &HolesOptions {
                scope: None,
                include_tests: false,
            },
        ) {
            Ok(collected) => checks.push(ConformanceCheck {
                id: "op_holes".to_string(),
                passed: true,
                detail: format!("Returned {} hole(s).", collected.items.len()),
            }),
            Err(e) => checks.push(ConformanceCheck {
                id: "op_holes".to_string(),
                passed: false,
                detail: e,
            }),
        }
    }

    if adapter.supports("check") {
        match adapter.run_check(
            &ws,
            &CheckOptions {
                offline: true,
                scopes: Vec::new(),
                package_only: false,
                packages: Vec::new(),
            },
        ) {
            Ok(out) => checks.push(ConformanceCheck {
                id: "op_check".to_string(),
                passed: true,
                detail: format!(
                    "Returned {} diagnostic(s), {} invocation error(s).",
                    out.diagnostics.len(),
                    out.invocation_errors.len()
                ),
            }),
            Err(e) => checks.push(ConformanceCheck {
                id: "op_check".to_string(),
                passed: false,
                detail: e,
            }),
        }
    }

    if adapter.supports("test") {
        match adapter.run_tests(
            &ws,
            &TestOptions {
                affected_only: false,
                offline: true,
                changed_files: Vec::new(),
                scopes: Vec::new(),
                go_race_detector: false,
            },
        ) {
            Ok(out) => checks.push(ConformanceCheck {
                id: "op_test".to_string(),
                passed: true,
                detail: format!(
                    "Returned passed={} failed={} ignored={} targets={}.",
                    out.passed,
                    out.failed,
                    out.ignored,
                    out.selected_targets.len()
                ),
            }),
            Err(e) => checks.push(ConformanceCheck {
                id: "op_test".to_string(),
                passed: false,
                detail: e,
            }),
        }
    }

    if adapter.supports("profile") {
        match adapter.check_profile(
            &ws,
            &ProfileOptions {
                offline: true,
                ..ProfileOptions::default()
            },
        ) {
            Ok(out) => checks.push(ConformanceCheck {
                id: "op_profile".to_string(),
                passed: true,
                detail: format!("Returned {} profile finding(s).", out.findings.len()),
            }),
            Err(e) => checks.push(ConformanceCheck {
                id: "op_profile".to_string(),
                passed: false,
                detail: e,
            }),
        }
    }

    let ok = checks.iter().all(|c| c.passed);
    AdapterConformanceReport {
        ok,
        protocol: ADAPTER_PROTOCOL_VERSION.to_string(),
        command: command.display().to_string(),
        language: Some(adapter.language_id.as_str().to_string()),
        version: Some(adapter.manifest.version),
        capabilities: adapter.manifest.capabilities,
        checks,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn python_path_keeps_only_entries_outside_the_workspace() {
        let base = std::env::temp_dir().join(format!("sirius-pythonpath-{}", std::process::id()));
        let root = base.join("work");
        let outside = base.join("tools");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let link = outside.join("link");
        let _ = fs::remove_file(&link);
        std::os::unix::fs::symlink(root.join("src"), &link).unwrap();
        // A sibling sharing the workspace's name prefix is unrelated to it.
        let sibling = base.join("work-tools");

        let entries = [
            PathBuf::new(),
            PathBuf::from("."),
            PathBuf::from("src"),
            root.clone(),
            root.join("src"),
            outside.join("../work/src"),
            base.clone(),
            link,
            outside.clone(),
            sibling.clone(),
        ];
        let value = std::env::join_paths(entries).unwrap();
        let kept = python_path_outside(&value, &root);
        let _ = fs::remove_dir_all(&base);
        assert_eq!(kept, vec![outside, sibling]);
    }

    #[test]
    fn activate_extensions_restricts_workspace_match_but_routes_shared_headers() {
        let base = std::env::temp_dir().join(format!("sirius-activate-ext-{}", std::process::id()));
        let c_dir = base.join("pure-c");
        let cpp_dir = base.join("pure-cpp");
        fs::create_dir_all(&c_dir).unwrap();
        fs::create_dir_all(&cpp_dir).unwrap();
        fs::write(c_dir.join("api.h"), "int f(void);\n").unwrap();
        fs::write(c_dir.join("api.c"), "int f(void) { return 1; }\n").unwrap();
        fs::write(cpp_dir.join("api.h"), "namespace n { int f(); }\n").unwrap();
        fs::write(cpp_dir.join("api.cpp"), "int n::f() { return 1; }\n").unwrap();

        let make_adapter = |lang: &str, detect: &[&str], activate: &[&str]| ExternalAdapter {
            language_id: Language::parse(lang),
            command: PathBuf::from(format!("sirius-adapter-{lang}")),
            args: Vec::new(),
            manifest: AdapterHandshake {
                ok: true,
                protocol: ADAPTER_PROTOCOL_VERSION.to_string(),
                language: lang.to_string(),
                version: crate::protocol::TOOL_VERSION.to_string(),
                detect_files: Vec::new(),
                detect_extensions: detect.iter().map(|s| (*s).to_string()).collect(),
                activate_extensions: activate.iter().map(|s| (*s).to_string()).collect(),
                trust_files: Vec::new(),
                capabilities: vec!["sigs".to_string()],
            },
        };

        let c_adapter = make_adapter("c", &[".c", ".h"], &[".c"]);
        let cpp_adapter = make_adapter("cpp", &[".cpp", ".h", ".hpp"], &[".cpp", ".hpp"]);

        assert!(c_adapter.matches_workspace(&c_dir));
        assert!(!cpp_adapter.matches_workspace(&c_dir));
        assert!(cpp_adapter.matches_workspace(&cpp_dir));
        assert!(!c_adapter.matches_workspace(&cpp_dir));
        assert!(c_adapter.matches_rel_file(Path::new("api.h")));
        assert!(cpp_adapter.matches_rel_file(Path::new("api.h")));
        assert_eq!(
            Language::parse("c#"),
            Language::External("csharp".to_string())
        );

        let _ = fs::remove_dir_all(&base);
    }
}
