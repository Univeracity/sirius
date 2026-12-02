use sha2::{Digest, Sha256};
use sirius_core::policy::{
    create_private_dir, private_temp_subdir, verify_private_dir, verify_safe_cached_binary,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const EMBEDDED_FILES: &[(&str, &str)] = &[
    ("go.mod", include_str!("../go-helper-src/go.mod")),
    ("main.go", include_str!("../go-helper-src/main.go")),
    (
        "confined_walk.go",
        include_str!("../go-helper-src/confined_walk.go"),
    ),
    (
        "confined_walk_unix.go",
        include_str!("../go-helper-src/confined_walk_unix.go"),
    ),
    (
        "confined_walk_ops_linux.go",
        include_str!("../go-helper-src/confined_walk_ops_linux.go"),
    ),
    (
        "confined_walk_ops_unix_other.go",
        include_str!("../go-helper-src/confined_walk_ops_unix_other.go"),
    ),
    (
        "confined_walk_other.go",
        include_str!("../go-helper-src/confined_walk_other.go"),
    ),
    ("sigs.go", include_str!("../go-helper-src/sigs.go")),
    ("trust.go", include_str!("../go-helper-src/trust.go")),
    ("impact.go", include_str!("../go-helper-src/impact.go")),
    ("holes.go", include_str!("../go-helper-src/holes.go")),
];

pub fn embedded_source_hash() -> String {
    let mut hasher = Sha256::new();
    for (name, content) in EMBEDDED_FILES {
        hasher.update(name.as_bytes());
        hasher.update(b"\0");
        hasher.update(content.as_bytes());
        hasher.update(b"\0");
    }
    let full = hex::encode(hasher.finalize());
    full[..16].to_string()
}

fn dir_is_writable(dir: &Path) -> bool {
    if fs::create_dir_all(dir).is_err() {
        return false;
    }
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

fn default_cache_root() -> Result<PathBuf, String> {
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
    private_temp_subdir("cache")
}

/// Ensures a compiled `sirius-go-helper` binary exists in `cache_root` by lazily building
/// the embedded stdlib Go sources on first use. Returns `Ok(path)` on success.
pub fn ensure_embedded_helper_in(cache_root: &Path) -> Result<PathBuf, String> {
    if cache_root.exists() || fs::symlink_metadata(cache_root).is_ok() {
        verify_private_dir(cache_root, false)?;
    } else {
        create_private_dir(cache_root)?;
    }
    let hash = embedded_source_hash();
    let bin_name = if cfg!(windows) {
        "sirius-go-helper.exe"
    } else {
        "sirius-go-helper"
    };
    let target_dir = cache_root.join(format!("go-helper-{hash}"));
    let target_bin = target_dir.join(bin_name);
    if fs::symlink_metadata(&target_bin).is_ok() {
        verify_safe_cached_binary(&target_bin)?;
        return Ok(target_bin);
    }

    create_private_dir(&target_dir)?;

    let pid = std::process::id();
    let build_dir = target_dir.join(format!("src-{pid}"));
    fs::create_dir_all(&build_dir)
        .map_err(|e| format!("create go-helper build dir {}: {e}", build_dir.display()))?;

    for (name, content) in EMBEDDED_FILES {
        fs::write(build_dir.join(name), content)
            .map_err(|e| format!("write embedded {name}: {e}"))?;
    }

    let tmp_bin = target_dir.join(format!("{bin_name}.tmp-{pid}"));
    let mut build_cmd = Command::new("go");
    sirius_core::policy::ensure_writable_go_cache_env(&mut build_cmd);
    build_cmd
        .current_dir(&build_dir)
        .args(["build", "-o"])
        .arg(&tmp_bin)
        .arg(".");
    let output = sirius_core::policy::capture_command_output(&mut build_cmd);

    let _ = fs::remove_dir_all(&build_dir);
    let output = output
        .map_err(|e| format!("failed to run `go build` for embedded sirius-go-helper: {e}"))?;

    if !output.status.success() {
        let _ = fs::remove_file(&tmp_bin);
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "building embedded sirius-go-helper failed ({}): {}",
            output.status,
            stderr.trim()
        ));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp_bin, fs::Permissions::from_mode(0o700));
    }

    if let Err(e) = fs::rename(&tmp_bin, &target_bin) {
        if fs::symlink_metadata(&target_bin).is_ok() {
            let _ = fs::remove_file(&tmp_bin);
            verify_safe_cached_binary(&target_bin)?;
            return Ok(target_bin);
        }
        let _ = fs::remove_file(&tmp_bin);
        return Err(format!(
            "install built sirius-go-helper to {}: {e}",
            target_bin.display()
        ));
    }

    verify_safe_cached_binary(&target_bin)?;
    Ok(target_bin)
}

pub fn ensure_embedded_helper() -> Result<PathBuf, String> {
    let root = default_cache_root()?;
    ensure_embedded_helper_in(&root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn builds_embedded_go_helper_lazily_and_reuses_cache() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let cache = std::env::temp_dir().join(format!("sirius_go_embed_test_{nanos}"));
        let built = ensure_embedded_helper_in(&cache).expect("lazy build embedded helper");
        assert!(built.is_file());

        // Second call hits the cached binary immediately.
        let cached = ensure_embedded_helper_in(&cache).expect("reuse cached helper");
        assert_eq!(built, cached);

        let _ = fs::remove_dir_all(&cache);
    }

    #[cfg(unix)]
    #[test]
    fn refuses_world_writable_cached_helper_binary() {
        use std::os::unix::fs::PermissionsExt;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let cache = std::env::temp_dir().join(format!("sirius_go_unsafe_test_{nanos}"));
        create_private_dir(&cache).unwrap();
        let hash = embedded_source_hash();
        let target_dir = cache.join(format!("go-helper-{hash}"));
        create_private_dir(&target_dir).unwrap();
        let bin = target_dir.join("sirius-go-helper");
        fs::write(&bin, b"#!/bin/sh\necho pwn\n").unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o777)).unwrap();

        let err = ensure_embedded_helper_in(&cache).unwrap_err();
        assert!(
            err.contains("writable"),
            "expected writable refusal, got: {err}"
        );
        let _ = fs::remove_dir_all(&cache);
    }
}
