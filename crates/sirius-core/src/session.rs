use crate::policy::{
    atomic_write_with_mode, create_private_dir, private_temp_subdir, verify_private_dir,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeltaKind {
    Full,
    Unchanged,
    PartialDelta,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CachedQuery {
    pub fingerprint: String,
    pub item_count: usize,
    #[serde(default)]
    pub items_by_key: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionState {
    pub session_id: String,
    #[serde(default)]
    pub last_check_snapshot: Option<String>,
    #[serde(default)]
    pub last_test_snapshot: Option<String>,
    #[serde(default)]
    pub last_check_snapshots: BTreeMap<String, String>,
    #[serde(default)]
    pub last_test_snapshots: BTreeMap<String, String>,
    #[serde(default)]
    pub query_cache: BTreeMap<String, CachedQuery>,
}

fn sanitize_id(raw: &str) -> String {
    let hash = short_sha256(raw.as_bytes());
    let clean: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(32)
        .collect();
    if clean.is_empty() {
        format!("default-{hash}")
    } else {
        format!("{clean}-{hash}")
    }
}

fn short_sha256(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let full = hex::encode(hasher.finalize());
    full[..12].to_string()
}

fn dir_is_writable_private(dir: &Path) -> bool {
    if !dir.exists() && fs::symlink_metadata(dir).is_err() {
        if create_private_dir(dir).is_err() {
            return false;
        }
    } else if verify_private_dir(dir, false).is_err() {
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

fn default_session_dir() -> Result<PathBuf, String> {
    let mut candidates = Vec::new();
    if let Ok(xdg) = std::env::var("XDG_CACHE_HOME") {
        if !xdg.is_empty() {
            candidates.push(PathBuf::from(xdg).join("sirius").join("sessions"));
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            candidates.push(
                PathBuf::from(home)
                    .join(".cache")
                    .join("sirius")
                    .join("sessions"),
            );
        }
    }
    for dir in candidates {
        if dir_is_writable_private(&dir) {
            return Ok(dir);
        }
    }
    private_temp_subdir("sessions")
}

pub fn session_file_path(root: &Path, session_id: &str) -> Result<PathBuf, String> {
    let base = default_session_dir()?;
    Ok(session_file_path_in(&base, root, session_id))
}

pub fn session_file_path_in(base_dir: &Path, root: &Path, session_id: &str) -> PathBuf {
    let canonical = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let ws_hash = short_sha256(canonical.to_string_lossy().as_bytes());
    let safe_id = sanitize_id(session_id);
    base_dir.join(format!("{ws_hash}-{safe_id}.json"))
}

fn strip_volatile_fields(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let mut cleaned = serde_json::Map::new();
            for (k, v) in map {
                if matches!(k.as_str(), "cold_start_ms" | "duration_ms") {
                    continue;
                }
                cleaned.insert(k.clone(), strip_volatile_fields(v));
            }
            Value::Object(cleaned)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(strip_volatile_fields).collect()),
        other => other.clone(),
    }
}

fn extract_item_key(item: &Value, key_fields: &[&str], fallback_idx: usize) -> String {
    let mut parts = Vec::new();
    for field in key_fields {
        if let Some(v) = item.get(*field) {
            match v {
                Value::String(s) => parts.push(s.clone()),
                Value::Number(n) => parts.push(n.to_string()),
                Value::Bool(b) => parts.push(b.to_string()),
                _ => {}
            }
        }
    }
    if parts.is_empty() {
        format!("idx:{fallback_idx}")
    } else {
        parts.join(":")
    }
}

fn build_items_map(
    payload: &Value,
    item_field: &str,
    key_fields: &[&str],
) -> BTreeMap<String, Value> {
    let mut map = BTreeMap::new();
    if let Some(arr) = payload.get(item_field).and_then(Value::as_array) {
        for (idx, item) in arr.iter().enumerate() {
            let mut key = extract_item_key(item, key_fields, idx);
            if map.contains_key(&key) {
                key = format!("{key}#{idx}");
            }
            map.insert(key, strip_volatile_fields(item));
        }
    }
    map
}

impl SessionState {
    pub fn load_or_new(root: &Path, session_id: &str) -> Self {
        match session_file_path(root, session_id) {
            Ok(path) => Self::load_from_path(&path, session_id),
            Err(_) => Self {
                session_id: session_id.to_string(),
                ..Self::default()
            },
        }
    }

    pub fn load_from_path(path: &Path, session_id: &str) -> Self {
        let is_safe = fs::symlink_metadata(path)
            .map(|m| !m.file_type().is_symlink() && m.file_type().is_file())
            .unwrap_or(false);
        if is_safe {
            if let Ok(raw) = fs::read_to_string(path) {
                if let Ok(mut state) = serde_json::from_str::<Self>(&raw) {
                    state.session_id = session_id.to_string();
                    return state;
                }
            }
        }
        Self {
            session_id: session_id.to_string(),
            ..Self::default()
        }
    }

    pub fn save(&self, root: &Path) -> Result<(), String> {
        let path = session_file_path(root, &self.session_id)?;
        self.save_to_path(&path)
    }

    pub fn save_to_path(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            if parent.exists() || fs::symlink_metadata(parent).is_ok() {
                verify_private_dir(parent, false)?;
            } else {
                create_private_dir(parent)?;
            }
        }
        let encoded = serde_json::to_string(self).map_err(|e| e.to_string())?;
        atomic_write_with_mode(path, encoded.as_bytes(), Some(0o600))
    }

    pub fn get_check_baseline(&self, context_key: &str) -> Option<&str> {
        self.last_check_snapshots
            .get(context_key)
            .map(String::as_str)
            .or(if context_key.is_empty() {
                self.last_check_snapshot.as_deref()
            } else {
                None
            })
    }

    pub fn set_check_baseline(&mut self, context_key: String, snapshot_id: String) {
        if context_key.is_empty() {
            self.last_check_snapshot = Some(snapshot_id.clone());
        }
        self.last_check_snapshots.insert(context_key, snapshot_id);
    }

    pub fn get_test_baseline(&self, context_key: &str) -> Option<&str> {
        self.last_test_snapshots
            .get(context_key)
            .map(String::as_str)
            .or(if context_key.is_empty() {
                self.last_test_snapshot.as_deref()
            } else {
                None
            })
    }

    pub fn set_test_baseline(&mut self, context_key: String, snapshot_id: String) {
        if context_key.is_empty() {
            self.last_test_snapshot = Some(snapshot_id.clone());
        }
        self.last_test_snapshots.insert(context_key, snapshot_id);
    }

    /// Compares `full_payload` against the cached session result for `query_key`.
    /// - If semantically identical, returns a ~35-token `unchanged: true` envelope.
    /// - If only a subset of items changed (and the delta is smaller than 80% of full),
    ///   returns a compact `session_delta: true` envelope containing only changed/removed items.
    /// - Otherwise returns `full_payload` unchanged.
    ///
    /// Always updates the cache with the latest full state.
    pub fn apply_query_delta(
        &mut self,
        query_key: &str,
        tool: &str,
        full_payload: &Value,
        item_field: &str,
        key_fields: &[&str],
        force_fresh: bool,
    ) -> (Value, DeltaKind) {
        let normalized = strip_volatile_fields(full_payload);
        let serialized_norm = serde_json::to_string(&normalized).unwrap_or_default();
        let fingerprint = short_sha256(serialized_norm.as_bytes());
        let new_items = build_items_map(full_payload, item_field, key_fields);
        let item_count = new_items.len();

        let prev = self.query_cache.get(query_key).cloned();

        let result = if force_fresh {
            (full_payload.clone(), DeltaKind::Full)
        } else if let Some(prev) = prev {
            if prev.fingerprint == fingerprint {
                let sample_keys: Vec<&str> = new_items.keys().take(5).map(String::as_str).collect();
                (
                    json!({
                        "ok": true,
                        "unchanged": true,
                        "session_id": self.session_id,
                        "tool": tool,
                        "fingerprint": fingerprint,
                        "item_count": item_count,
                        "sample_keys": sample_keys,
                        "note": "Identical to earlier output in this session; already in context. Pass --fresh (or fresh=true) for full output."
                    }),
                    DeltaKind::Unchanged,
                )
            } else if !prev.items_by_key.is_empty() && !new_items.is_empty() {
                let mut added_or_changed = Vec::new();
                let mut unchanged_count = 0usize;
                for (k, v) in &new_items {
                    if prev.items_by_key.get(k) == Some(v) {
                        unchanged_count += 1;
                    } else {
                        added_or_changed.push(v.clone());
                    }
                }
                let removed: Vec<String> = prev
                    .items_by_key
                    .keys()
                    .filter(|k| !new_items.contains_key(*k))
                    .cloned()
                    .collect();

                if unchanged_count > 0 {
                    let delta_val = json!({
                        "ok": true,
                        "session_delta": true,
                        "session_id": self.session_id,
                        "tool": tool,
                        "fingerprint": fingerprint,
                        "total_items": item_count,
                        "unchanged_count": unchanged_count,
                        "added_or_changed": added_or_changed,
                        "removed": removed,
                        "note": "Showing only items added, modified, or removed since your earlier call in this session. Pass --fresh (or fresh=true) for full output."
                    });
                    let delta_len = serde_json::to_string(&delta_val)
                        .map(|s| s.len())
                        .unwrap_or(usize::MAX);
                    let full_len = serde_json::to_string(full_payload)
                        .map(|s| s.len())
                        .unwrap_or(0);
                    if delta_len * 10 < full_len * 8 {
                        (delta_val, DeltaKind::PartialDelta)
                    } else {
                        (full_payload.clone(), DeltaKind::Full)
                    }
                } else {
                    (full_payload.clone(), DeltaKind::Full)
                }
            } else {
                (full_payload.clone(), DeltaKind::Full)
            }
        } else {
            (full_payload.clone(), DeltaKind::Full)
        };

        self.query_cache.insert(
            query_key.to_string(),
            CachedQuery {
                fingerprint,
                item_count,
                items_by_key: new_items,
            },
        );

        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_elides_unchanged_and_emits_partial_delta_when_small_edit_occurs() {
        let mut sess = SessionState {
            session_id: "test-sess".to_string(),
            ..SessionState::default()
        };

        let make_payload = |sig_b: &str| {
            json!({
                "ok": true,
                "duration_ms": 42,
                "symbols": [
                    {"id": "a.rs::alpha", "signature": "pub fn alpha(x: i32, y: i32) -> i32", "doc": "Computes alpha over two ints"},
                    {"id": "b.rs::beta", "signature": sig_b, "doc": "Computes beta over input"},
                    {"id": "c.rs::gamma", "signature": "pub fn gamma(s: &str) -> String", "doc": "Formats gamma output"},
                    {"id": "d.rs::delta", "signature": "pub fn delta(v: &[u8]) -> usize", "doc": "Measures delta buffer"},
                    {"id": "e.rs::epsilon", "signature": "pub fn epsilon(flag: bool) -> Result<(), String>", "doc": "Validates epsilon flag"}
                ]
            })
        };

        // Turn 1: full output.
        let p1 = make_payload("pub fn beta(x: u64) -> u64");
        let (out1, kind1) =
            sess.apply_query_delta("sigs::all", "sigs", &p1, "symbols", &["id"], false);
        assert_eq!(kind1, DeltaKind::Full);
        assert_eq!(out1["symbols"].as_array().unwrap().len(), 5);

        // Turn 2 (no edits, even with different duration_ms): tiny unchanged envelope!
        let mut p2 = p1.clone();
        p2["duration_ms"] = json!(99);
        let (out2, kind2) =
            sess.apply_query_delta("sigs::all", "sigs", &p2, "symbols", &["id"], false);
        assert_eq!(kind2, DeltaKind::Unchanged);
        assert_eq!(out2["unchanged"], true);
        assert_eq!(out2["item_count"], 5);

        // Turn 3 (only 1 of 5 symbols changed): compact partial delta!
        let p3 = make_payload("pub fn beta(x: u64, scale: u64) -> u64");
        let (out3, kind3) =
            sess.apply_query_delta("sigs::all", "sigs", &p3, "symbols", &["id"], false);
        assert_eq!(kind3, DeltaKind::PartialDelta);
        assert_eq!(out3["session_delta"], true);
        assert_eq!(out3["unchanged_count"], 4);
        assert_eq!(out3["added_or_changed"].as_array().unwrap().len(), 1);
        assert_eq!(out3["added_or_changed"][0]["id"], "b.rs::beta");

        // Explicit fresh=true always returns full output.
        let (out4, kind4) =
            sess.apply_query_delta("sigs::all", "sigs", &p3, "symbols", &["id"], true);
        assert_eq!(kind4, DeltaKind::Full);
        assert_eq!(out4["symbols"].as_array().unwrap().len(), 5);
    }

    #[test]
    fn sanitize_id_avoids_collisions_and_session_files_are_private() {
        assert_ne!(sanitize_id("a/b"), sanitize_id("a:b"));
        let long_a = format!("{}a", "x".repeat(55));
        let long_b = format!("{}b", "x".repeat(55));
        assert_ne!(sanitize_id(&long_a), sanitize_id(&long_b));

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("sirius_sess_priv_{nanos}"));
        fs::create_dir_all(&root).unwrap();

        let sid = format!("priv-test-{nanos}");
        let sess = SessionState {
            session_id: sid.clone(),
            ..SessionState::default()
        };
        sess.save(&root).expect("save session");
        let saved = session_file_path(&root, &sid).expect("session path");
        assert!(saved.is_file());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file_mode = fs::symlink_metadata(&saved).unwrap().permissions().mode() & 0o777;
            assert_eq!(file_mode, 0o600, "session file must be 0600");
            let dir_mode = fs::symlink_metadata(saved.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700, "session dir must be 0700");

            // Symlink at session path must be refused on load.
            let decoy = root.join("decoy.json");
            fs::write(&decoy, r#"{"session_id":"spoofed","query_cache":{}}"#).unwrap();
            let _ = fs::remove_file(&saved);
            std::os::unix::fs::symlink(&decoy, &saved).unwrap();
            let loaded = SessionState::load_or_new(&root, &sid);
            assert_eq!(loaded.session_id, sid);
            assert!(loaded.query_cache.is_empty());
        }

        let _ = fs::remove_file(&saved);
        let _ = fs::remove_dir_all(&root);
    }
}
