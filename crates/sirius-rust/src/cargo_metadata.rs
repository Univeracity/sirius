use serde::Deserialize;
use sirius_core::policy::{capture_command_output, run_bounded_command};
use sirius_core::root::WorkspaceRoot;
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
