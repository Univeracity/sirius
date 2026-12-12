use serde::Deserialize;
use sirius_core::policy::{capture_command_output, run_bounded_command};
use sirius_core::root::WorkspaceRoot;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

pub(crate) const WORKSPACE_UNRESOLVED: &str = "workspace_unresolved: ";

#[derive(Debug, Deserialize)]
pub(crate) struct CargoMetadata {
    #[serde(default)]
    pub(crate) packages: Vec<CargoMetaPackage>,
    #[serde(default)]
    pub(crate) workspace_members: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct CargoMetaPackage {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) manifest_path: String,
    #[serde(default)]
    pub(crate) dependencies: Vec<CargoMetaDep>,
    #[serde(default)]
    pub(crate) targets: Vec<CargoMetaTarget>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct CargoMetaDep {
    pub(crate) name: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct CargoMetaTarget {
    pub(crate) name: String,
    pub(crate) kind: Vec<String>,
    pub(crate) src_path: String,
}

pub(crate) fn read_metadata(
    workspace: &WorkspaceRoot,
    offline: bool,
) -> Result<CargoMetadata, String> {
    let mut cmd = Command::new("cargo");
    workspace.prepare_command(&mut cmd)?;
    cmd.args(["metadata", "--no-deps", "--format-version", "1"]);
    if offline {
        cmd.arg("--offline");
    }
    let out = capture_command_output(&mut cmd)
        .map_err(|err| format!("failed to run `cargo metadata`: {err}"))?;
    workspace.verify_unchanged()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let detail = stderr.trim();
        return Err(if detail.is_empty() {
            format!("`cargo metadata` exited {}", out.status)
        } else {
            detail.to_string()
        });
    }
    serde_json::from_slice(&out.stdout).map_err(|err| format!("parse `cargo metadata` JSON: {err}"))
}

/// Verifies dependency resolution under the workspace's active Cargo configuration.
/// The graph itself is only needed by rust-analyzer, so discard Cargo's stdout here.
pub(crate) fn verify_dependency_resolution(
    workspace: &WorkspaceRoot,
    timeout: Duration,
) -> Result<(), String> {
    if workspace.rust_manifest.is_none() {
        return Ok(());
    }
    let mut cmd = Command::new("cargo");
    workspace.prepare_command(&mut cmd)?;
    cmd.args(["metadata", "--format-version", "1"]);
    let output = run_bounded_command(&mut cmd, None, timeout, 0, 16 * 1024, "cargo metadata")
        .map_err(|err| format!("{WORKSPACE_UNRESOLVED}{err}"))?;
    workspace.verify_unchanged()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "{WORKSPACE_UNRESOLVED}`cargo metadata` exited {}: {}",
            output.status,
            stderr.trim()
        ));
    }
    Ok(())
}

/// Where the standard library sources for the workspace's toolchain were looked up.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RustSrc {
    Found {
        path: PathBuf,
        from_env: bool,
    },
    /// `RUST_SRC_PATH` is set but holds no `core` sources.
    InvalidEnv(PathBuf),
    /// The active sysroot has no `rust-src`. rust-analyzer adds the component itself when rustup
    /// manages the toolchain, so only an unmanaged sysroot is certain to stay incomplete.
    Missing {
        sysroot: PathBuf,
        rustup_managed: bool,
    },
}

fn has_rust_core_src(root: &Path) -> bool {
    root.join("core/src/lib.rs").is_file() || root.join("library/core/src/lib.rs").is_file()
}

/// Locates the `core` sources as rust-analyzer would: `RUST_SRC_PATH`, then the sysroot of the
/// `rustc` selected inside the workspace (so a pinned `rust-toolchain.toml` is respected).
pub(crate) fn locate_rust_src(
    workspace: &WorkspaceRoot,
    timeout: Duration,
) -> Result<RustSrc, String> {
    let rustc = std::env::var_os("RUSTC").filter(|v| !v.is_empty());
    locate_rust_src_with(
        workspace,
        timeout,
        std::env::var_os("RUST_SRC_PATH").as_deref(),
        rustc.as_deref().unwrap_or(OsStr::new("rustc")),
    )
}

fn locate_rust_src_with(
    workspace: &WorkspaceRoot,
    timeout: Duration,
    env_src: Option<&OsStr>,
    rustc: &OsStr,
) -> Result<RustSrc, String> {
    if let Some(env_src) = env_src.filter(|v| !v.is_empty()) {
        // rust-analyzer runs in the workspace root, which is what a relative value refers to.
        let path = workspace.root.join(env_src);
        return Ok(if has_rust_core_src(&path) {
            RustSrc::Found {
                path,
                from_env: true,
            }
        } else {
            RustSrc::InvalidEnv(path)
        });
    }

    let mut cmd = Command::new(rustc);
    workspace.prepare_command(&mut cmd)?;
    cmd.args(["--print", "sysroot"]);
    let output = run_bounded_command(
        &mut cmd,
        None,
        timeout,
        16 * 1024,
        16 * 1024,
        "rustc --print sysroot",
    )?;
    workspace.verify_unchanged()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let sysroot = stdout.trim();
    if !output.status.success() || sysroot.is_empty() {
        return Err(format!(
            "`rustc --print sysroot` exited {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let sysroot = PathBuf::from(sysroot);
    let path = sysroot.join("lib/rustlib/src/rust");
    Ok(if has_rust_core_src(&path) {
        RustSrc::Found {
            path,
            from_env: false,
        }
    } else {
        RustSrc::Missing {
            // rustup writes this manifest into every toolchain it installs.
            rustup_managed: sysroot
                .join("lib/rustlib/multirust-channel-manifest.toml")
                .is_file(),
            sysroot,
        }
    })
}

/// Fails before rust-analyzer starts when the standard library sources cannot be resolved.
pub(crate) fn verify_rust_src(workspace: &WorkspaceRoot, timeout: Duration) -> Result<(), String> {
    if workspace.rust_manifest.is_none() {
        return Ok(());
    }
    rust_src_result(locate_rust_src(workspace, timeout))
}

fn rust_src_result(located: Result<RustSrc, String>) -> Result<(), String> {
    match located {
        Ok(RustSrc::Found { .. })
        | Ok(RustSrc::Missing {
            rustup_managed: true,
            ..
        }) => Ok(()),
        Ok(RustSrc::InvalidEnv(path)) => Err(format!(
            "{WORKSPACE_UNRESOLVED}RUST_SRC_PATH is set to {}, which has no `core` sources; unset it or point it at the `library` directory of rust-src",
            path.display()
        )),
        Ok(RustSrc::Missing { sysroot, .. }) => Err(format!(
            "{WORKSPACE_UNRESOLVED}the Rust toolchain at {} has no `rust-src`; install your distribution's rust-src package or set RUST_SRC_PATH",
            sysroot.display()
        )),
        Err(err) => Err(format!("{WORKSPACE_UNRESOLVED}{err}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const TIMEOUT: Duration = Duration::from_secs(20);

    fn workspace(name: &str) -> WorkspaceRoot {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("sirius-rust-src-{name}-{nanos}"));
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(dir.join("src/lib.rs"), "").unwrap();
        sirius_core::root::discover_root(Some(&dir), &dir).unwrap()
    }

    fn add_core(dir: &Path) {
        fs::create_dir_all(dir.join("core/src")).unwrap();
        fs::write(dir.join("core/src/lib.rs"), "").unwrap();
    }

    #[test]
    fn has_rust_core_src_recognizes_standard_and_library_layouts() {
        let ws = workspace("layouts");
        assert!(!has_rust_core_src(&ws.root));
        add_core(&ws.root.join("library"));
        assert!(has_rust_core_src(&ws.root));
        assert!(has_rust_core_src(&ws.root.join("library")));
        fs::remove_dir_all(&ws.root).unwrap();
    }

    #[test]
    fn explicit_rust_src_path_is_used_or_rejected_without_consulting_rustc() {
        let ws = workspace("env");
        let missing_rustc = OsStr::new("sirius-no-such-rustc");
        let locate = |value: &OsStr| locate_rust_src_with(&ws, TIMEOUT, Some(value), missing_rustc);

        add_core(&ws.root.join("std-src"));
        let expected = Ok(RustSrc::Found {
            path: ws.root.join("std-src"),
            from_env: true,
        });
        assert_eq!(locate(ws.root.join("std-src").as_os_str()), expected);
        assert_eq!(locate(OsStr::new("std-src")), expected);
        assert_eq!(rust_src_result(expected), Ok(()));

        let invalid = rust_src_result(locate(ws.root.join("nowhere").as_os_str())).unwrap_err();
        assert!(invalid.starts_with(WORKSPACE_UNRESOLVED), "{invalid}");
        assert!(invalid.contains("RUST_SRC_PATH"), "{invalid}");

        // An empty value counts as unset, so the (missing) compiler is asked.
        let no_rustc = rust_src_result(locate(OsStr::new(""))).unwrap_err();
        assert!(no_rustc.starts_with(WORKSPACE_UNRESOLVED), "{no_rustc}");
        fs::remove_dir_all(&ws.root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn sysroot_comes_from_the_workspace_toolchain() {
        use std::os::unix::fs::PermissionsExt;

        let ws = workspace("pinned");
        // Stands in for the rustup proxy: the answer depends on the directory it runs in.
        let rustc = ws.root.join("fake-rustc");
        fs::write(&rustc, "#!/bin/sh\necho \"$(pwd -P)/pinned\"\n").unwrap();
        fs::set_permissions(&rustc, fs::Permissions::from_mode(0o755)).unwrap();
        let sysroot = fs::canonicalize(&ws.root).unwrap().join("pinned");
        let rustlib = sysroot.join("lib/rustlib");
        fs::create_dir_all(&rustlib).unwrap();
        let locate = || locate_rust_src_with(&ws, TIMEOUT, None, rustc.as_os_str());

        let missing = |rustup_managed| {
            Ok(RustSrc::Missing {
                sysroot: sysroot.clone(),
                rustup_managed,
            })
        };
        assert_eq!(locate(), missing(false));
        let err = rust_src_result(locate()).unwrap_err();
        assert!(err.starts_with(WORKSPACE_UNRESOLVED), "{err}");

        // rust-analyzer runs `rustup component add rust-src` for these, so let it start.
        fs::write(rustlib.join("multirust-channel-manifest.toml"), "").unwrap();
        assert_eq!(locate(), missing(true));
        assert_eq!(rust_src_result(locate()), Ok(()));

        add_core(&rustlib.join("src/rust/library"));
        assert_eq!(
            locate(),
            Ok(RustSrc::Found {
                path: rustlib.join("src/rust"),
                from_env: false,
            })
        );
        fs::remove_dir_all(&ws.root).unwrap();
    }
}
