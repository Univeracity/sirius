use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::fs;
use std::path::{Path, PathBuf};

/// Embedded canonical Sirius skill (`skills/sirius/SKILL.md`), bundled so standalone installs work.
pub const BUNDLED_SKILL_MD: &str = include_str!("../skill-src/SKILL.md");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillMode {
    None,
    WithSkill,
    SkillOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentHost {
    Claude,
    Codex,
    Antigravity,
    Cursor,
}

impl AgentHost {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.to_ascii_lowercase().as_str() {
            "claude" | "claude-code" => Ok(Self::Claude),
            "codex" | "codex-cli" => Ok(Self::Codex),
            "antigravity" | "agy" => Ok(Self::Antigravity),
            "cursor" => Ok(Self::Cursor),
            other => Err(format!(
                "unsupported agent host: {other} (expected claude, codex, antigravity, or cursor)"
            )),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
            Self::Cursor => "cursor",
        }
    }

    pub fn all() -> &'static [Self] {
        &[Self::Claude, Self::Codex, Self::Antigravity, Self::Cursor]
    }

    pub fn default_config_path(&self) -> Result<PathBuf, String> {
        let home = std::env::var("HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| "HOME environment variable is not set".to_string())?;
        Ok(match self {
            Self::Claude => home.join(".claude.json"),
            Self::Codex => home.join(".codex").join("config.toml"),
            Self::Antigravity => home
                .join(".gemini")
                .join("antigravity")
                .join("mcp_config.json"),
            Self::Cursor => home.join(".cursor").join("mcp.json"),
        })
    }

    pub fn default_skill_path(&self) -> Result<PathBuf, String> {
        let home = std::env::var("HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| "HOME environment variable is not set".to_string())?;
        Ok(match self {
            Self::Claude => home
                .join(".claude")
                .join("skills")
                .join("sirius")
                .join("SKILL.md"),
            Self::Codex => home
                .join(".codex")
                .join("skills")
                .join("sirius")
                .join("SKILL.md"),
            Self::Antigravity => home
                .join(".gemini")
                .join("antigravity")
                .join("skills")
                .join("sirius")
                .join("SKILL.md"),
            Self::Cursor => home
                .join(".cursor")
                .join("skills")
                .join("sirius")
                .join("SKILL.md"),
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentConnectReport {
    pub ok: bool,
    pub action: String,
    pub host: AgentHost,
    pub server_name: String,
    pub config_path: String,
    pub dry_run: bool,
    pub changed: bool,
    pub command: String,
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_changed: Option<bool>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentHostStatus {
    pub host: AgentHost,
    pub server_name: String,
    pub config_path: String,
    pub config_exists: bool,
    pub connected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_path: Option<String>,
    #[serde(default)]
    pub skill_installed: bool,
    #[serde(default)]
    pub skill_up_to_date: bool,
}

pub fn resolve_sirius_mcp_binary() -> String {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let bin_name = if cfg!(windows) {
                "sirius-mcp.exe"
            } else {
                "sirius-mcp"
            };
            let sibling = dir.join(bin_name);
            if sibling.is_file() {
                return sibling.display().to_string();
            }
        }
    }
    if let Ok(path_env) = std::env::var("PATH") {
        let bin_name = if cfg!(windows) {
            "sirius-mcp.exe"
        } else {
            "sirius-mcp"
        };
        for dir in std::env::split_paths(&path_env) {
            let candidate = dir.join(bin_name);
            if candidate.is_file() {
                return candidate.display().to_string();
            }
        }
    }
    "sirius-mcp".to_string()
}

fn install_skill(
    host: AgentHost,
    skill_override: Option<&Path>,
    dry_run: bool,
) -> Result<(PathBuf, bool), String> {
    let skill_path = match skill_override {
        Some(p) => p.to_path_buf(),
        None => host.default_skill_path()?,
    };
    let already_matches = fs::read_to_string(&skill_path)
        .map(|existing| existing == BUNDLED_SKILL_MD)
        .unwrap_or(false);
    if already_matches {
        return Ok((skill_path, false));
    }
    if !dry_run {
        atomic_write_skill(&skill_path, BUNDLED_SKILL_MD)?;
    }
    Ok((skill_path, true))
}

fn remove_skill(
    host: AgentHost,
    skill_override: Option<&Path>,
    dry_run: bool,
) -> Result<(PathBuf, bool), String> {
    let skill_path = match skill_override {
        Some(p) => p.to_path_buf(),
        None => host.default_skill_path()?,
    };
    if !skill_path.is_file() {
        return Ok((skill_path, false));
    }
    if !dry_run {
        fs::remove_file(&skill_path)
            .map_err(|e| format!("remove {}: {e}", skill_path.display()))?;
        if let Some(parent) = skill_path.parent() {
            if parent.file_name().and_then(|n| n.to_str()) == Some("sirius") {
                let _ = fs::remove_dir(parent);
            }
        }
    }
    Ok((skill_path, true))
}

fn inspect_skill(
    host: AgentHost,
    skill_override: Option<&Path>,
) -> Result<(Option<String>, bool, bool), String> {
    let skill_path = match skill_override {
        Some(p) => Some(p.to_path_buf()),
        None => host.default_skill_path().ok(),
    };
    let Some(path) = skill_path else {
        return Ok((None, false, false));
    };
    let path_str = path.display().to_string();
    if !path.is_file() {
        return Ok((Some(path_str), false, false));
    }
    let up_to_date = fs::read_to_string(&path)
        .map(|existing| existing == BUNDLED_SKILL_MD)
        .unwrap_or(false);
    Ok((Some(path_str), true, up_to_date))
}

pub fn validate_server_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 64 {
        return Err(format!(
            "invalid MCP server name {name:?}: must be 1..=64 ASCII characters"
        ));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(format!(
            "invalid MCP server name {name:?}: only ASCII letters, digits, '-' and '_' are allowed"
        ));
    }
    Ok(())
}

pub fn connect_host(
    host: AgentHost,
    server_name: &str,
    config_override: Option<&Path>,
    skill_override: Option<&Path>,
    workspace_root: Option<&Path>,
    skill_mode: SkillMode,
    dry_run: bool,
) -> Result<AgentConnectReport, String> {
    validate_server_name(server_name)?;
    let config_path = match config_override {
        Some(p) => p.to_path_buf(),
        None => host.default_config_path()?,
    };
    let command = if skill_mode == SkillMode::SkillOnly {
        String::new()
    } else {
        resolve_sirius_mcp_binary()
    };
    let args: Vec<String> = if skill_mode == SkillMode::SkillOnly {
        Vec::new()
    } else {
        match workspace_root {
            Some(r) => vec!["--root".to_string(), r.display().to_string()],
            None => Vec::new(),
        }
    };

    let mcp_changed = if skill_mode == SkillMode::SkillOnly {
        false
    } else {
        match host {
            AgentHost::Codex => {
                upsert_codex_toml(&config_path, server_name, &command, &args, dry_run)?
            }
            AgentHost::Claude | AgentHost::Antigravity | AgentHost::Cursor => {
                upsert_json_mcp(&config_path, server_name, &command, &args, dry_run)?
            }
        }
    };

    let (skill_path, skill_changed) = match skill_mode {
        SkillMode::None => (None, None),
        SkillMode::WithSkill | SkillMode::SkillOnly => {
            let (p, ch) = install_skill(host, skill_override, dry_run)?;
            (Some(p.display().to_string()), Some(ch))
        }
    };

    let changed = mcp_changed || skill_changed.unwrap_or(false);
    let message = match skill_mode {
        SkillMode::SkillOnly => {
            let sp = skill_path.as_deref().unwrap_or("SKILL.md");
            if dry_run {
                format!("Dry run: would install Sirius skill at {sp}")
            } else if skill_changed.unwrap_or(false) {
                format!("Installed Sirius skill at {sp}")
            } else {
                format!("Sirius skill is already up to date at {sp}")
            }
        }
        SkillMode::WithSkill => {
            let sp = skill_path.as_deref().unwrap_or("SKILL.md");
            if dry_run {
                format!(
                    "Dry run: would register MCP server '{server_name}' in {} and install Sirius skill at {sp}",
                    config_path.display()
                )
            } else if changed {
                format!(
                    "Registered MCP server '{server_name}' in {} and ensured Sirius skill at {sp}",
                    config_path.display()
                )
            } else {
                format!(
                    "MCP server '{server_name}' in {} and Sirius skill at {sp} are already up to date",
                    config_path.display()
                )
            }
        }
        SkillMode::None => {
            if dry_run {
                format!(
                    "Dry run: would register MCP server '{server_name}' in {}",
                    config_path.display()
                )
            } else if mcp_changed {
                format!(
                    "Registered MCP server '{server_name}' in {}",
                    config_path.display()
                )
            } else {
                format!(
                    "MCP server '{server_name}' is already up to date in {}",
                    config_path.display()
                )
            }
        }
    };

    Ok(AgentConnectReport {
        ok: true,
        action: "agent-connect".to_string(),
        host,
        server_name: server_name.to_string(),
        config_path: config_path.display().to_string(),
        dry_run,
        changed,
        command,
        args,
        skill_path,
        skill_changed,
        message,
    })
}

pub fn disconnect_host(
    host: AgentHost,
    server_name: &str,
    config_override: Option<&Path>,
    skill_override: Option<&Path>,
    skill_mode: SkillMode,
    dry_run: bool,
) -> Result<AgentConnectReport, String> {
    validate_server_name(server_name)?;
    let config_path = match config_override {
        Some(p) => p.to_path_buf(),
        None => host.default_config_path()?,
    };

    let mcp_changed = if skill_mode == SkillMode::SkillOnly || !config_path.is_file() {
        false
    } else {
        match host {
            AgentHost::Codex => remove_codex_toml(&config_path, server_name, dry_run)?,
            AgentHost::Claude | AgentHost::Antigravity | AgentHost::Cursor => {
                remove_json_mcp(&config_path, server_name, dry_run)?
            }
        }
    };

    let (skill_path, skill_changed) = match skill_mode {
        SkillMode::None => (None, None),
        SkillMode::WithSkill | SkillMode::SkillOnly => {
            let (p, ch) = remove_skill(host, skill_override, dry_run)?;
            (Some(p.display().to_string()), Some(ch))
        }
    };

    let changed = mcp_changed || skill_changed.unwrap_or(false);
    let message = match skill_mode {
        SkillMode::SkillOnly => {
            let sp = skill_path.as_deref().unwrap_or("SKILL.md");
            if dry_run {
                if skill_changed.unwrap_or(false) {
                    format!("Dry run: would remove Sirius skill at {sp}")
                } else {
                    format!("Dry run: Sirius skill is not installed at {sp}")
                }
            } else if skill_changed.unwrap_or(false) {
                format!("Removed Sirius skill at {sp}")
            } else {
                format!("Sirius skill was not present at {sp}")
            }
        }
        SkillMode::WithSkill => {
            let sp = skill_path.as_deref().unwrap_or("SKILL.md");
            if dry_run {
                if changed {
                    format!(
                        "Dry run: would remove MCP server '{server_name}' from {} and Sirius skill at {sp}",
                        config_path.display()
                    )
                } else {
                    format!(
                        "Dry run: neither MCP server '{server_name}' nor Sirius skill was present"
                    )
                }
            } else if changed {
                format!(
                    "Updated {} and removed Sirius skill at {sp}",
                    config_path.display()
                )
            } else {
                format!(
                    "Neither MCP server '{server_name}' in {} nor Sirius skill at {sp} was present",
                    config_path.display()
                )
            }
        }
        SkillMode::None => {
            if dry_run {
                if mcp_changed {
                    format!(
                        "Dry run: would remove MCP server '{server_name}' from {}",
                        config_path.display()
                    )
                } else {
                    format!(
                        "Dry run: MCP server '{server_name}' is not configured in {}",
                        config_path.display()
                    )
                }
            } else if mcp_changed {
                format!(
                    "Removed MCP server '{server_name}' from {}",
                    config_path.display()
                )
            } else {
                format!(
                    "MCP server '{server_name}' was not present in {}",
                    config_path.display()
                )
            }
        }
    };

    Ok(AgentConnectReport {
        ok: true,
        action: "agent-disconnect".to_string(),
        host,
        server_name: server_name.to_string(),
        config_path: config_path.display().to_string(),
        dry_run,
        changed,
        command: String::new(),
        args: Vec::new(),
        skill_path,
        skill_changed,
        message,
    })
}

pub fn host_status(
    host: AgentHost,
    server_name: &str,
    config_override: Option<&Path>,
    skill_override: Option<&Path>,
) -> Result<AgentHostStatus, String> {
    validate_server_name(server_name)?;
    let config_path = match config_override {
        Some(p) => p.to_path_buf(),
        None => host.default_config_path()?,
    };
    let (skill_path, skill_installed, skill_up_to_date) = inspect_skill(host, skill_override)?;
    if !config_path.is_file() {
        return Ok(AgentHostStatus {
            host,
            server_name: server_name.to_string(),
            config_path: config_path.display().to_string(),
            config_exists: false,
            connected: false,
            command: None,
            args: Vec::new(),
            skill_path,
            skill_installed,
            skill_up_to_date,
        });
    }

    let (connected, command, args) = match host {
        AgentHost::Codex => inspect_codex_toml(&config_path, server_name)?,
        AgentHost::Claude | AgentHost::Antigravity | AgentHost::Cursor => {
            inspect_json_mcp(&config_path, server_name)?
        }
    };

    Ok(AgentHostStatus {
        host,
        server_name: server_name.to_string(),
        config_path: config_path.display().to_string(),
        config_exists: true,
        connected,
        command,
        args,
        skill_path,
        skill_installed,
        skill_up_to_date,
    })
}

fn atomic_write(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.exists() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("create parent dir {}: {e}", parent.display()))?;
        }
    }
    // Preserve existing permissions on existing host configs; default newly created MCP configs to 0600.
    let mode = if path.exists() { None } else { Some(0o600) };
    sirius_core::policy::atomic_write_with_mode(path, content.as_bytes(), mode)
}

fn atomic_write_skill(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.exists() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("create parent dir {}: {e}", parent.display()))?;
        }
    }
    sirius_core::policy::atomic_write_with_mode(path, content.as_bytes(), None)
}

fn upsert_json_mcp(
    path: &Path,
    server_name: &str,
    command: &str,
    args: &[String],
    dry_run: bool,
) -> Result<bool, String> {
    let mut root: Value = if path.is_file() {
        let raw = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        if raw.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(&raw)
                .map_err(|e| format!("parse JSON in {}: {e}", path.display()))?
        }
    } else {
        json!({})
    };

    let obj = root
        .as_object_mut()
        .ok_or_else(|| format!("expected top-level JSON object in {}", path.display()))?;
    let entry = obj
        .entry("mcpServers".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let servers = entry
        .as_object_mut()
        .ok_or_else(|| format!("expected `mcpServers` object in {}", path.display()))?;

    let desired = json!({
        "command": command,
        "args": args,
    });
    if servers.get(server_name) == Some(&desired) {
        return Ok(false);
    }

    servers.insert(server_name.to_string(), desired);
    if !dry_run {
        let mut formatted = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?;
        formatted.push('\n');
        atomic_write(path, &formatted)?;
    }
    Ok(true)
}

fn remove_json_mcp(path: &Path, server_name: &str, dry_run: bool) -> Result<bool, String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    if raw.trim().is_empty() {
        return Ok(false);
    }
    let mut root: Value =
        serde_json::from_str(&raw).map_err(|e| format!("parse JSON in {}: {e}", path.display()))?;
    let Some(servers) = root.get_mut("mcpServers").and_then(Value::as_object_mut) else {
        return Ok(false);
    };
    if servers.remove(server_name).is_none() {
        return Ok(false);
    }
    if !dry_run {
        let mut formatted = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?;
        formatted.push('\n');
        atomic_write(path, &formatted)?;
    }
    Ok(true)
}

fn inspect_json_mcp(
    path: &Path,
    server_name: &str,
) -> Result<(bool, Option<String>, Vec<String>), String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    if raw.trim().is_empty() {
        return Ok((false, None, Vec::new()));
    }
    let root: Value =
        serde_json::from_str(&raw).map_err(|e| format!("parse JSON in {}: {e}", path.display()))?;
    let Some(entry) = root
        .get("mcpServers")
        .and_then(|s| s.get(server_name))
        .and_then(Value::as_object)
    else {
        return Ok((false, None, Vec::new()));
    };
    let command = entry
        .get("command")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let args = entry
        .get("args")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    Ok((true, command, args))
}

fn render_codex_section(server_name: &str, command: &str, args: &[String]) -> String {
    let cmd_escaped = serde_json::to_string(command).unwrap_or_else(|_| format!("\"{command}\""));
    let args_escaped: Vec<String> = args
        .iter()
        .map(|a| serde_json::to_string(a).unwrap_or_else(|_| format!("\"{a}\"")))
        .collect();
    format!(
        "[mcp_servers.{server_name}]\ncommand = {cmd_escaped}\nargs = [{}]\n",
        args_escaped.join(", ")
    )
}

fn strip_toml_section(raw: &str, section_header: &str) -> (String, bool) {
    let mut out = Vec::new();
    let mut skipping = false;
    let mut removed = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if trimmed == section_header
                || trimmed.starts_with(&format!("{}.", &section_header[..section_header.len() - 1]))
            {
                skipping = true;
                removed = true;
                continue;
            }
            skipping = false;
        }
        if !skipping {
            out.push(line);
        }
    }
    let mut joined = out.join("\n");
    while joined.ends_with("\n\n\n") {
        joined.pop();
    }
    if !joined.is_empty() && !joined.ends_with('\n') {
        joined.push('\n');
    }
    (joined, removed)
}

fn upsert_codex_toml(
    path: &Path,
    server_name: &str,
    command: &str,
    args: &[String],
    dry_run: bool,
) -> Result<bool, String> {
    let existing = if path.is_file() {
        fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?
    } else {
        String::new()
    };
    let header = format!("[mcp_servers.{server_name}]");
    let new_block = render_codex_section(server_name, command, args);

    let (connected, cur_cmd, cur_args) = inspect_codex_toml_str(&existing, server_name);
    if connected && cur_cmd.as_deref() == Some(command) && cur_args == args {
        return Ok(false);
    }

    let (mut cleaned, _) = strip_toml_section(&existing, &header);
    if !cleaned.is_empty() && !cleaned.ends_with("\n\n") {
        cleaned.push('\n');
    }
    cleaned.push_str(&new_block);

    if !dry_run {
        atomic_write(path, &cleaned)?;
    }
    Ok(true)
}

fn remove_codex_toml(path: &Path, server_name: &str, dry_run: bool) -> Result<bool, String> {
    let existing = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let header = format!("[mcp_servers.{server_name}]");
    let (cleaned, removed) = strip_toml_section(&existing, &header);
    if !removed {
        return Ok(false);
    }
    if !dry_run {
        atomic_write(path, &cleaned)?;
    }
    Ok(true)
}

fn inspect_codex_toml(
    path: &Path,
    server_name: &str,
) -> Result<(bool, Option<String>, Vec<String>), String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    Ok(inspect_codex_toml_str(&raw, server_name))
}

fn inspect_codex_toml_str(raw: &str, server_name: &str) -> (bool, Option<String>, Vec<String>) {
    let header = format!("[mcp_servers.{server_name}]");
    let mut in_section = false;
    let mut found = false;
    let mut command = None;
    let mut args = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_section = trimmed == header;
            if in_section {
                found = true;
            }
            continue;
        }
        if !in_section {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let key = k.trim();
            let val = v.trim();
            if key == "command" {
                if let Ok(parsed) = serde_json::from_str::<String>(val) {
                    command = Some(parsed);
                }
            } else if key == "args" {
                if let Ok(parsed) = serde_json::from_str::<Vec<String>>(val) {
                    args = parsed;
                }
            }
        }
    }
    (found, command, args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp_path(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("sirius_ac_{nanos}_{name}"))
    }

    #[test]
    fn json_host_connect_status_and_disconnect_round_trip() {
        let cfg = tmp_path("claude.json");
        fs::write(
            &cfg,
            r#"{"otherKey": 42, "mcpServers": {"keep": {"command": "echo"}}}"#,
        )
        .unwrap();

        let dry = connect_host(
            AgentHost::Claude,
            "sirius",
            Some(&cfg),
            None,
            None,
            SkillMode::None,
            true,
        )
        .unwrap();
        assert!(dry.dry_run && dry.changed);
        assert!(
            !host_status(AgentHost::Claude, "sirius", Some(&cfg), None)
                .unwrap()
                .connected
        );

        let conn = connect_host(
            AgentHost::Claude,
            "sirius",
            Some(&cfg),
            None,
            Some(Path::new("/tmp/ws")),
            SkillMode::None,
            false,
        )
        .unwrap();
        assert!(conn.changed);

        let st = host_status(AgentHost::Claude, "sirius", Some(&cfg), None).unwrap();
        assert!(st.connected);
        assert_eq!(st.args, vec!["--root", "/tmp/ws"]);

        // Idempotent reconnect reports changed=false.
        let again = connect_host(
            AgentHost::Claude,
            "sirius",
            Some(&cfg),
            None,
            Some(Path::new("/tmp/ws")),
            SkillMode::None,
            false,
        )
        .unwrap();
        assert!(!again.changed);

        let disc = disconnect_host(
            AgentHost::Claude,
            "sirius",
            Some(&cfg),
            None,
            SkillMode::None,
            false,
        )
        .unwrap();
        assert!(disc.changed);
        let raw = fs::read_to_string(&cfg).unwrap();
        assert!(raw.contains("\"keep\""));
        assert!(raw.contains("\"otherKey\""));
        assert!(!raw.contains("\"sirius\""));

        let _ = fs::remove_file(&cfg);
    }

    #[test]
    fn codex_toml_connect_status_and_disconnect_round_trip() {
        let cfg = tmp_path("config.toml");
        fs::write(
            &cfg,
            "[tui]\ntheme = \"dark\"\n\n[mcp_servers.other]\ncommand = \"/bin/other\"\nargs = []\n",
        )
        .unwrap();

        let conn = connect_host(
            AgentHost::Codex,
            "sirius",
            Some(&cfg),
            None,
            Some(Path::new("/tmp/repo")),
            SkillMode::None,
            false,
        )
        .unwrap();
        assert!(conn.changed);

        let st = host_status(AgentHost::Codex, "sirius", Some(&cfg), None).unwrap();
        assert!(st.connected);
        assert_eq!(st.args, vec!["--root", "/tmp/repo"]);

        let again = connect_host(
            AgentHost::Codex,
            "sirius",
            Some(&cfg),
            None,
            Some(Path::new("/tmp/repo")),
            SkillMode::None,
            false,
        )
        .unwrap();
        assert!(!again.changed);

        let disc = disconnect_host(
            AgentHost::Codex,
            "sirius",
            Some(&cfg),
            None,
            SkillMode::None,
            false,
        )
        .unwrap();
        assert!(disc.changed);
        let raw = fs::read_to_string(&cfg).unwrap();
        assert!(raw.contains("[mcp_servers.other]"));
        assert!(raw.contains("[tui]"));
        assert!(!raw.contains("[mcp_servers.sirius]"));

        let _ = fs::remove_file(&cfg);
    }

    #[test]
    fn skill_only_and_with_skill_round_trip_and_idempotency() {
        let cfg = tmp_path("skill_claude.json");
        let skill_dir = tmp_path("skills_root").join("sirius");
        let skill_file = skill_dir.join("SKILL.md");

        // Dry run does not create the skill file or touch MCP config.
        let dry = connect_host(
            AgentHost::Claude,
            "sirius",
            Some(&cfg),
            Some(&skill_file),
            None,
            SkillMode::SkillOnly,
            true,
        )
        .unwrap();
        assert!(dry.dry_run && dry.changed && dry.skill_changed == Some(true));
        assert!(!skill_file.exists());
        assert!(!cfg.exists());

        // SkillOnly installs SKILL.md without creating MCP config.
        let installed = connect_host(
            AgentHost::Claude,
            "sirius",
            Some(&cfg),
            Some(&skill_file),
            None,
            SkillMode::SkillOnly,
            false,
        )
        .unwrap();
        assert!(installed.changed && installed.skill_changed == Some(true));
        assert!(skill_file.is_file());
        assert!(!cfg.exists());
        let content = fs::read_to_string(&skill_file).unwrap();
        assert!(content.starts_with("---\nname: sirius\n"));

        // Status reflects installed & up-to-date skill, not MCP connected.
        let st = host_status(AgentHost::Claude, "sirius", Some(&cfg), Some(&skill_file)).unwrap();
        assert!(!st.connected);
        assert!(st.skill_installed);
        assert!(st.skill_up_to_date);

        // Idempotent repeat reports changed=false.
        let repeat = connect_host(
            AgentHost::Claude,
            "sirius",
            Some(&cfg),
            Some(&skill_file),
            None,
            SkillMode::SkillOnly,
            false,
        )
        .unwrap();
        assert!(!repeat.changed && repeat.skill_changed == Some(false));

        // WithSkill adds MCP config while keeping skill up to date.
        let both = connect_host(
            AgentHost::Claude,
            "sirius",
            Some(&cfg),
            Some(&skill_file),
            None,
            SkillMode::WithSkill,
            false,
        )
        .unwrap();
        assert!(both.changed && both.skill_changed == Some(false));
        let st2 = host_status(AgentHost::Claude, "sirius", Some(&cfg), Some(&skill_file)).unwrap();
        assert!(st2.connected && st2.skill_installed && st2.skill_up_to_date);

        // Disconnect with WithSkill removes both MCP entry and SKILL.md.
        let disc = disconnect_host(
            AgentHost::Claude,
            "sirius",
            Some(&cfg),
            Some(&skill_file),
            SkillMode::WithSkill,
            false,
        )
        .unwrap();
        assert!(disc.changed && disc.skill_changed == Some(true));
        assert!(!skill_file.exists());

        let _ = fs::remove_file(&cfg);
        if let Some(root) = skill_dir.parent() {
            let _ = fs::remove_dir_all(root);
        }
    }

    #[test]
    fn validates_server_name_and_preserves_existing_config_permissions() {
        for bad in ["", "bad name", "sirius]\n[other", "a.b", "a/b"] {
            assert!(
                validate_server_name(bad).is_err(),
                "expected server name {bad:?} to be rejected"
            );
        }
        assert!(validate_server_name("sirius_dev-1").is_ok());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let new_cfg = tmp_path("new_perm_claude.json");
            let _ = fs::remove_file(&new_cfg);
            connect_host(
                AgentHost::Claude,
                "sirius",
                Some(&new_cfg),
                None,
                None,
                SkillMode::None,
                false,
            )
            .unwrap();
            let created_mode = fs::metadata(&new_cfg).unwrap().permissions().mode() & 0o777;
            assert_eq!(created_mode, 0o600, "newly created MCP config must be 0600");

            // Update an existing file with custom 0640 mode -> preserves 0640.
            fs::set_permissions(&new_cfg, fs::Permissions::from_mode(0o640)).unwrap();
            connect_host(
                AgentHost::Claude,
                "sirius-alt",
                Some(&new_cfg),
                None,
                None,
                SkillMode::None,
                false,
            )
            .unwrap();
            let preserved_mode = fs::metadata(&new_cfg).unwrap().permissions().mode() & 0o777;
            assert_eq!(
                preserved_mode, 0o640,
                "existing config permissions must be preserved"
            );
            let _ = fs::remove_file(&new_cfg);
        }
    }
}
