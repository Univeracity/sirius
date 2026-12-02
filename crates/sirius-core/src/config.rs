use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

/// External adapter registration configured under `[adapters.<lang>]` in `.sirius.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdapterConfig {
    pub command: String,
    pub args: Vec<String>,
}

/// Parsed `.sirius.toml` workspace profile settings (all strict defaults enabled unless overridden).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiriusConfig {
    pub canonical_format: bool,
    pub rust_forbid_unwrap_in_non_test: bool,
    pub rust_forbid_expect_in_non_test: bool,
    pub rust_forbid_wildcard_imports: bool,
    pub go_race_detector_in_tests: bool,
    pub go_forbid_init_side_effects: bool,
    pub go_forbid_ignored_call_results: bool,
    pub rust_ra_timeout_secs: Option<u64>,
    pub adapters: BTreeMap<String, AdapterConfig>,
}

impl Default for SiriusConfig {
    fn default() -> Self {
        Self {
            canonical_format: true,
            rust_forbid_unwrap_in_non_test: true,
            rust_forbid_expect_in_non_test: true,
            rust_forbid_wildcard_imports: true,
            go_race_detector_in_tests: true,
            go_forbid_init_side_effects: true,
            go_forbid_ignored_call_results: true,
            rust_ra_timeout_secs: None,
            adapters: BTreeMap::new(),
        }
    }
}

impl SiriusConfig {
    /// Loads `<root>/.sirius.toml` if present, otherwise returns strict defaults.
    pub fn load_or_default(root: &Path) -> Result<Self, String> {
        let path = root.join(".sirius.toml");
        if !path.is_file() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(&path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        Self::parse_toml(&raw).map_err(|e| format!("invalid {}: {e}", path.display()))
    }

    /// Loads `.sirius.toml` directly through `ws`'s retained root directory descriptor
    /// (`openat` with `O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC` on Unix), avoiding pathname reopens.
    pub fn load_or_default_for_workspace(ws: &crate::root::WorkspaceRoot) -> Result<Self, String> {
        let Some(raw) = ws.read_rel_file_to_string(Path::new(".sirius.toml"))? else {
            return Ok(Self::default());
        };
        Self::parse_toml(&raw)
            .map_err(|e| format!("invalid {}: {e}", ws.root.join(".sirius.toml").display()))
    }

    pub fn parse_toml(raw: &str) -> Result<Self, String> {
        let mut cfg = Self::default();
        let mut section = String::new();

        for (idx, line) in raw.lines().enumerate() {
            let trimmed = strip_toml_comment(line).trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                section = trimmed[1..trimmed.len() - 1].trim().to_string();
                continue;
            }
            let Some((key, val)) = trimmed.split_once('=') else {
                return Err(format!("line {}: expected key = value", idx + 1));
            };
            let key = key.trim();
            let val_trimmed = val.trim();

            if let Some(lang_name) = section.strip_prefix("adapters.") {
                let lang_key = lang_name.trim().to_ascii_lowercase();
                if lang_key.is_empty() {
                    return Err(format!("line {}: empty adapter language name", idx + 1));
                }
                let entry = cfg.adapters.entry(lang_key).or_default();
                match key {
                    "command" => {
                        let parsed = serde_json::from_str::<String>(val_trimmed).map_err(|_| {
                            format!(
                                "line {}: expected quoted string for [{section}].command",
                                idx + 1
                            )
                        })?;
                        entry.command = parsed;
                    }
                    "args" => {
                        let parsed =
                            serde_json::from_str::<Vec<String>>(val_trimmed).map_err(|_| {
                                format!(
                                    "line {}: expected string array for [{section}].args",
                                    idx + 1
                                )
                            })?;
                        entry.args = parsed;
                    }
                    _ => {
                        return Err(format!(
                            "line {}: unrecognized adapter key [{section}].{key}",
                            idx + 1
                        ));
                    }
                }
                continue;
            }

            if section == "rust" && key == "ra_timeout_secs" {
                let parsed = val_trimmed.parse::<u64>().map_err(|_| {
                    format!(
                        "line {}: expected positive integer for [rust].ra_timeout_secs, got {val_trimmed:?}",
                        idx + 1
                    )
                })?;
                if parsed == 0 {
                    return Err(format!(
                        "line {}: [rust].ra_timeout_secs must be >= 1",
                        idx + 1
                    ));
                }
                cfg.rust_ra_timeout_secs = Some(parsed);
                continue;
            }

            let val_bool = match val_trimmed {
                "true" => true,
                "false" => false,
                other => {
                    return Err(format!(
                        "line {}: expected boolean for {section}.{key}, got {other:?}",
                        idx + 1
                    ));
                }
            };

            match (section.as_str(), key) {
                ("profile", "canonical_format") => cfg.canonical_format = val_bool,
                ("profile.rust", "forbid_unwrap_in_non_test") => {
                    cfg.rust_forbid_unwrap_in_non_test = val_bool
                }
                ("profile.rust", "forbid_expect_in_non_test") => {
                    cfg.rust_forbid_expect_in_non_test = val_bool
                }
                ("profile.rust", "forbid_wildcard_imports") => {
                    cfg.rust_forbid_wildcard_imports = val_bool
                }
                ("profile.go", "race_detector_in_tests") => {
                    cfg.go_race_detector_in_tests = val_bool
                }
                ("profile.go", "forbid_init_side_effects") => {
                    cfg.go_forbid_init_side_effects = val_bool
                }
                ("profile.go", "forbid_ignored_call_results") => {
                    cfg.go_forbid_ignored_call_results = val_bool
                }
                _ => {
                    return Err(format!(
                        "line {}: unrecognized config key [{section}].{key}",
                        idx + 1
                    ));
                }
            }
        }

        Ok(cfg)
    }
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && in_quotes {
            escaped = true;
            continue;
        }
        if ch == '"' {
            in_quotes = !in_quotes;
            continue;
        }
        if ch == '#' && !in_quotes {
            return &line[..idx];
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_profile_toggles_and_rejects_unknown_keys() {
        let raw = r#"
            # Comment
            [profile]
            canonical_format = false

            [profile.rust]
            forbid_unwrap_in_non_test = true
            forbid_expect_in_non_test = false

            [profile.go]
            forbid_init_side_effects = false
        "#;
        let cfg = SiriusConfig::parse_toml(raw).expect("valid config");
        assert!(!cfg.canonical_format);
        assert!(cfg.rust_forbid_unwrap_in_non_test);
        assert!(!cfg.rust_forbid_expect_in_non_test);
        assert!(cfg.rust_forbid_wildcard_imports);
        assert!(!cfg.go_forbid_init_side_effects);
        assert!(cfg.go_forbid_ignored_call_results);

        let err = SiriusConfig::parse_toml("[profile]\nunknown_key = true\n").unwrap_err();
        assert!(err.contains("unrecognized config key"));
    }

    #[test]
    fn parses_external_adapter_sections() {
        let raw = r##"
            [adapters.python]
            command = "/usr/local/bin/sirius-adapter-python"
            args = ["--strict", "#not-a-comment"]
        "##;
        let cfg = SiriusConfig::parse_toml(raw).expect("valid adapter config");
        let py = cfg.adapters.get("python").expect("python adapter present");
        assert_eq!(py.command, "/usr/local/bin/sirius-adapter-python");
        assert_eq!(py.args, vec!["--strict", "#not-a-comment"]);
    }

    #[test]
    fn parses_rust_ra_timeout_secs_and_rejects_zero() {
        let cfg = SiriusConfig::parse_toml("[rust]\nra_timeout_secs = 90\n").expect("valid");
        assert_eq!(cfg.rust_ra_timeout_secs, Some(90));

        let err = SiriusConfig::parse_toml("[rust]\nra_timeout_secs = 0\n").unwrap_err();
        assert!(err.contains("must be >= 1"));
    }
}
