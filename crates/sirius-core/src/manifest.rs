//! Structured manifest parsers and base-vs-head source-root comparison for
//! `Cargo.toml`, `go.mod`, and `go.work`.
//!
//! Comparing parsed sets of compiled source roots between the base commit and head
//! enforces a structural invariant regardless of TOML key quoting, inline vs. dotted
//! tables, multi-line arrays, or `go.mod`/`go.work` block formatting.

use crate::protocol::{DiffScope, Language, Provenance, TrustCategory, TrustFinding};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TomlValue {
    Table(BTreeMap<String, TomlValue>),
    Array(Vec<TomlValue>),
    Str(String),
    Bool(bool),
    Other(String),
}

impl TomlValue {
    fn as_table(&self) -> Option<&BTreeMap<String, TomlValue>> {
        match self {
            Self::Table(t) => Some(t),
            _ => None,
        }
    }

    fn as_table_mut(&mut self) -> Option<&mut BTreeMap<String, TomlValue>> {
        match self {
            Self::Table(t) => Some(t),
            _ => None,
        }
    }

    fn as_array(&self) -> Option<&[TomlValue]> {
        match self {
            Self::Array(a) => Some(a),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s),
            _ => None,
        }
    }
}

struct TomlParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> TomlParser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn starts_with(&self, s: &[u8]) -> bool {
        self.bytes[self.pos..].starts_with(s)
    }

    fn skip_ws_inline(&mut self) {
        while let Some(b) = self.peek() {
            if b == b' ' || b == b'\t' {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn skip_ws_and_comments(&mut self) {
        loop {
            while let Some(b) = self.peek() {
                if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if self.peek() == Some(b'#') {
                while let Some(b) = self.peek() {
                    self.pos += 1;
                    if b == b'\n' {
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }

    fn expect_eol_or_eof(&mut self) -> Result<(), String> {
        self.skip_ws_inline();
        if self.peek() == Some(b'#') {
            while let Some(b) = self.peek() {
                self.pos += 1;
                if b == b'\n' {
                    return Ok(());
                }
            }
            return Ok(());
        }
        match self.peek() {
            None => Ok(()),
            Some(b'\r') => {
                self.pos += 1;
                if self.peek() == Some(b'\n') {
                    self.pos += 1;
                }
                Ok(())
            }
            Some(b'\n') => {
                self.pos += 1;
                Ok(())
            }
            Some(other) => Err(format!(
                "unexpected trailing character {:?} at byte offset {}",
                other as char, self.pos
            )),
        }
    }

    fn parse_basic_string(&mut self, multiline: bool) -> Result<String, String> {
        let delim = if multiline {
            b"\"\"\"".as_slice()
        } else {
            b"\"".as_slice()
        };
        if !self.starts_with(delim) {
            return Err("expected basic string".to_string());
        }
        self.pos += delim.len();
        if multiline {
            if self.peek() == Some(b'\r') {
                self.pos += 1;
            }
            if self.peek() == Some(b'\n') {
                self.pos += 1;
            }
        }
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            if multiline && self.starts_with(b"\"\"\"") {
                self.pos += 3;
                // Handle up to 2 extra quotes immediately before closing `"""`.
                let mut extra = 0usize;
                while self.peek() == Some(b'"') {
                    extra += 1;
                    if extra > 2 {
                        return Err(
                            "too many consecutive quotes closing TOML multiline basic string"
                                .to_string(),
                        );
                    }
                    out.push('"');
                    self.pos += 1;
                }
                return Ok(out);
            }
            let b = self.bytes[self.pos];
            if !multiline && b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if !multiline && (b == b'\n' || b == b'\r') {
                return Err("unterminated single-line basic string".to_string());
            }
            if b == b'\\' {
                self.pos += 1;
                if self.pos >= self.bytes.len() {
                    return Err("unterminated escape in TOML string".to_string());
                }
                let esc = self.bytes[self.pos];
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' | b'U' => {
                        let digits = if esc == b'u' { 4 } else { 8 };
                        if self.pos + digits > self.bytes.len() {
                            return Err("truncated unicode escape in TOML string".to_string());
                        }
                        let hex = std::str::from_utf8(&self.bytes[self.pos..self.pos + digits])
                            .map_err(|_| "invalid UTF-8 in unicode escape".to_string())?;
                        let code = u32::from_str_radix(hex, 16).map_err(|_| {
                            format!("invalid unicode escape \\{}{hex}", esc as char)
                        })?;
                        let ch = char::from_u32(code)
                            .ok_or_else(|| format!("invalid unicode scalar U+{hex}"))?;
                        out.push(ch);
                        self.pos += digits;
                    }
                    b'\n' | b'\r' | b' ' | b'\t' if multiline => {
                        while let Some(wb) = self.peek() {
                            if matches!(wb, b' ' | b'\t' | b'\r' | b'\n') {
                                self.pos += 1;
                            } else {
                                break;
                            }
                        }
                    }
                    other => {
                        return Err(format!(
                            "unsupported TOML string escape \\{}",
                            other as char
                        ));
                    }
                }
                continue;
            }
            // Advance one UTF-8 scalar cleanly.
            let ch = std::str::from_utf8(&self.bytes[self.pos..])
                .map_err(|_| "invalid UTF-8 in TOML string".to_string())?
                .chars()
                .next()
                .ok_or_else(|| "unexpected EOF in TOML string".to_string())?;
            out.push(ch);
            self.pos += ch.len_utf8();
        }
        Err("unterminated TOML basic string".to_string())
    }

    fn parse_literal_string(&mut self, multiline: bool) -> Result<String, String> {
        let delim = if multiline {
            b"'''".as_slice()
        } else {
            b"'".as_slice()
        };
        if !self.starts_with(delim) {
            return Err("expected literal string".to_string());
        }
        self.pos += delim.len();
        if multiline {
            if self.peek() == Some(b'\r') {
                self.pos += 1;
            }
            if self.peek() == Some(b'\n') {
                self.pos += 1;
            }
        }
        let start = self.pos;
        while self.pos < self.bytes.len() {
            if multiline && self.starts_with(b"'''") {
                let mut s = std::str::from_utf8(&self.bytes[start..self.pos])
                    .map_err(|_| "invalid UTF-8 in TOML literal string".to_string())?
                    .to_string();
                self.pos += 3;
                let mut extra = 0usize;
                while self.peek() == Some(b'\'') {
                    extra += 1;
                    if extra > 2 {
                        return Err(
                            "too many consecutive quotes closing TOML multiline literal string"
                                .to_string(),
                        );
                    }
                    s.push('\'');
                    self.pos += 1;
                }
                return Ok(s);
            }
            let b = self.bytes[self.pos];
            if !multiline && b == b'\'' {
                let s = std::str::from_utf8(&self.bytes[start..self.pos])
                    .map_err(|_| "invalid UTF-8 in TOML literal string".to_string())?
                    .to_string();
                self.pos += 1;
                return Ok(s);
            }
            if !multiline && (b == b'\n' || b == b'\r') {
                return Err("unterminated single-line literal string".to_string());
            }
            self.pos += 1;
        }
        Err("unterminated TOML literal string".to_string())
    }

    fn parse_key_segment(&mut self) -> Result<String, String> {
        self.skip_ws_inline();
        match self.peek() {
            Some(b'"') => self.parse_basic_string(false),
            Some(b'\'') => self.parse_literal_string(false),
            Some(_) => {
                let start = self.pos;
                while let Some(b) = self.peek() {
                    if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                if self.pos == start {
                    return Err(format!("expected TOML key at byte offset {}", self.pos));
                }
                Ok(String::from_utf8_lossy(&self.bytes[start..self.pos]).to_string())
            }
            None => Err("unexpected EOF while parsing TOML key".to_string()),
        }
    }

    fn parse_dotted_key(&mut self) -> Result<Vec<String>, String> {
        let mut segs = vec![self.parse_key_segment()?];
        loop {
            self.skip_ws_inline();
            if self.peek() == Some(b'.') {
                self.pos += 1;
                segs.push(self.parse_key_segment()?);
            } else {
                break;
            }
        }
        Ok(segs)
    }

    fn parse_value(&mut self) -> Result<TomlValue, String> {
        self.skip_ws_inline();
        if self.starts_with(b"\"\"\"") {
            return Ok(TomlValue::Str(self.parse_basic_string(true)?));
        }
        if self.starts_with(b"'''") {
            return Ok(TomlValue::Str(self.parse_literal_string(true)?));
        }
        match self.peek() {
            Some(b'"') => Ok(TomlValue::Str(self.parse_basic_string(false)?)),
            Some(b'\'') => Ok(TomlValue::Str(self.parse_literal_string(false)?)),
            Some(b'[') => self.parse_array(),
            Some(b'{') => self.parse_inline_table(),
            Some(_) => {
                let start = self.pos;
                while let Some(b) = self.peek() {
                    if matches!(b, b',' | b']' | b'}' | b'#' | b'\r' | b'\n') {
                        break;
                    }
                    self.pos += 1;
                }
                let raw = String::from_utf8_lossy(&self.bytes[start..self.pos])
                    .trim()
                    .to_string();
                if raw.is_empty() {
                    return Err(format!("empty TOML value at byte offset {}", self.pos));
                }
                match raw.as_str() {
                    "true" => Ok(TomlValue::Bool(true)),
                    "false" => Ok(TomlValue::Bool(false)),
                    _ => Ok(TomlValue::Other(raw)),
                }
            }
            None => Err("unexpected EOF while parsing TOML value".to_string()),
        }
    }

    fn parse_array(&mut self) -> Result<TomlValue, String> {
        self.pos += 1; // consume '['
        let mut items = Vec::new();
        loop {
            self.skip_ws_and_comments();
            if self.peek() == Some(b']') {
                self.pos += 1;
                return Ok(TomlValue::Array(items));
            }
            items.push(self.parse_value()?);
            self.skip_ws_and_comments();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b']') => {
                    self.pos += 1;
                    return Ok(TomlValue::Array(items));
                }
                _ => {
                    return Err(format!(
                        "expected ',' or ']' in TOML array at byte {}",
                        self.pos
                    ))
                }
            }
        }
    }

    fn parse_inline_table(&mut self) -> Result<TomlValue, String> {
        self.pos += 1; // consume '{'
        let mut map = BTreeMap::new();
        loop {
            self.skip_ws_and_comments();
            if self.peek() == Some(b'}') {
                self.pos += 1;
                return Ok(TomlValue::Table(map));
            }
            let key_path = self.parse_dotted_key()?;
            self.skip_ws_inline();
            if self.peek() != Some(b'=') {
                return Err(format!(
                    "expected '=' in TOML inline table at byte {}",
                    self.pos
                ));
            }
            self.pos += 1;
            let val = self.parse_value()?;
            insert_dotted_path(&mut map, &key_path, val)?;
            self.skip_ws_and_comments();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(TomlValue::Table(map));
                }
                _ => {
                    return Err(format!(
                        "expected ',' or '}}' in TOML inline table at byte {}",
                        self.pos
                    ));
                }
            }
        }
    }

    fn parse_document(&mut self) -> Result<BTreeMap<String, TomlValue>, String> {
        let mut root = BTreeMap::new();
        let mut current_table_path: Vec<String> = Vec::new();
        let mut current_array_table: Option<(Vec<String>, usize)> = None;

        loop {
            self.skip_ws_and_comments();
            if self.pos >= self.bytes.len() {
                break;
            }
            if self.starts_with(b"[[") {
                self.pos += 2;
                let path = self.parse_dotted_key()?;
                self.skip_ws_inline();
                if !self.starts_with(b"]]") {
                    return Err(format!(
                        "expected ']]' closing array-of-tables header at byte {}",
                        self.pos
                    ));
                }
                self.pos += 2;
                self.expect_eol_or_eof()?;
                let idx = push_array_table(&mut root, &path)?;
                current_table_path.clear();
                current_array_table = Some((path, idx));
                continue;
            }
            if self.peek() == Some(b'[') {
                self.pos += 1;
                let path = self.parse_dotted_key()?;
                self.skip_ws_inline();
                if self.peek() != Some(b']') {
                    return Err(format!(
                        "expected ']' closing table header at byte {}",
                        self.pos
                    ));
                }
                self.pos += 1;
                self.expect_eol_or_eof()?;
                ensure_table_path(&mut root, &path)?;
                current_array_table = None;
                current_table_path = path;
                continue;
            }

            let key_path = self.parse_dotted_key()?;
            self.skip_ws_inline();
            if self.peek() != Some(b'=') {
                return Err(format!(
                    "expected '=' after key {:?} at byte {}",
                    key_path, self.pos
                ));
            }
            self.pos += 1;
            let val = self.parse_value()?;
            self.expect_eol_or_eof()?;

            let target = if let Some((ref arr_path, idx)) = current_array_table {
                get_array_table_mut(&mut root, arr_path, idx)?
            } else {
                ensure_table_path(&mut root, &current_table_path)?
            };
            insert_dotted_path(target, &key_path, val)?;
        }

        Ok(root)
    }
}

fn ensure_table_path<'a>(
    root: &'a mut BTreeMap<String, TomlValue>,
    path: &[String],
) -> Result<&'a mut BTreeMap<String, TomlValue>, String> {
    let mut cur = root;
    for seg in path {
        let entry = cur
            .entry(seg.clone())
            .or_insert_with(|| TomlValue::Table(BTreeMap::new()));
        cur = match entry {
            TomlValue::Table(t) => t,
            TomlValue::Array(arr) => arr
                .last_mut()
                .and_then(TomlValue::as_table_mut)
                .ok_or_else(|| format!("TOML path {seg:?} collides with non-table array"))?,
            _ => return Err(format!("TOML path {seg:?} collides with scalar value")),
        };
    }
    Ok(cur)
}

fn push_array_table(
    root: &mut BTreeMap<String, TomlValue>,
    path: &[String],
) -> Result<usize, String> {
    let Some((leaf, parents)) = path.split_last() else {
        return Err("empty array-of-tables path".to_string());
    };
    let parent = ensure_table_path(root, parents)?;
    let entry = parent
        .entry(leaf.clone())
        .or_insert_with(|| TomlValue::Array(Vec::new()));
    let TomlValue::Array(arr) = entry else {
        return Err(format!(
            "TOML array-of-tables {leaf:?} collides with non-array"
        ));
    };
    arr.push(TomlValue::Table(BTreeMap::new()));
    Ok(arr.len() - 1)
}

fn get_array_table_mut<'a>(
    root: &'a mut BTreeMap<String, TomlValue>,
    path: &[String],
    idx: usize,
) -> Result<&'a mut BTreeMap<String, TomlValue>, String> {
    let Some((leaf, parents)) = path.split_last() else {
        return Err("empty array-of-tables path".to_string());
    };
    let parent = ensure_table_path(root, parents)?;
    match parent.get_mut(leaf) {
        Some(TomlValue::Array(arr)) => arr
            .get_mut(idx)
            .and_then(TomlValue::as_table_mut)
            .ok_or_else(|| format!("invalid array-of-tables index for {leaf:?}")),
        _ => Err(format!("missing array-of-tables {leaf:?}")),
    }
}

fn insert_dotted_path(
    table: &mut BTreeMap<String, TomlValue>,
    key_path: &[String],
    val: TomlValue,
) -> Result<(), String> {
    let Some((leaf, parents)) = key_path.split_last() else {
        return Err("empty TOML key".to_string());
    };
    let target = ensure_table_path(table, parents)?;
    if target.contains_key(leaf) {
        return Err(format!("duplicate TOML key {leaf:?}"));
    }
    target.insert(leaf.clone(), val);
    Ok(())
}

pub(crate) fn parse_toml(src: &str) -> Result<BTreeMap<String, TomlValue>, String> {
    TomlParser::new(src).parse_document()
}

/// Resolved path classification relative to workspace root.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedManifestPath {
    escapes_workspace: bool,
    in_excluded_dir: bool,
    normalized: String,
}

fn resolve_manifest_path(
    manifest_rel: &str,
    raw_target: &str,
    go_mode: bool,
) -> ResolvedManifestPath {
    let trimmed = raw_target.trim();
    if trimmed.starts_with('/') || trimmed.starts_with('\\') || Path::new(trimmed).is_absolute() {
        return ResolvedManifestPath {
            escapes_workspace: true,
            in_excluded_dir: true,
            normalized: trimmed.to_string(),
        };
    }

    let mut stack: Vec<String> = Vec::new();
    if let Some(parent) = Path::new(manifest_rel).parent() {
        for comp in parent.components() {
            if let Component::Normal(s) = comp {
                stack.push(s.to_string_lossy().to_string());
            }
        }
    }

    let mut escapes = false;
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if stack.pop().is_none() {
                    escapes = true;
                }
            }
            Component::Normal(s) => stack.push(s.to_string_lossy().to_string()),
            Component::RootDir | Component::Prefix(_) => escapes = true,
        }
    }

    let in_excluded = stack.iter().enumerate().any(|(idx, seg)| {
        seg.starts_with('.')
            || seg.starts_with('?')
            || seg.starts_with('[')
            || (idx == 0 && seg.starts_with('*'))
            || seg == "target"
            || seg == "vendor"
            || seg == "node_modules"
            || (go_mode && (seg.starts_with('_') || seg == "testdata"))
    });

    ResolvedManifestPath {
        escapes_workspace: escapes,
        in_excluded_dir: in_excluded,
        normalized: if stack.is_empty() {
            ".".to_string()
        } else {
            stack.join("/")
        },
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct CargoManifestRoots {
    /// Workspace members (excluding exact matches in `workspace.exclude`).
    pub(crate) workspace_members: BTreeSet<String>,
    /// `(kind, raw_path)` for `package.build`, `lib.path`, `bin.path`, `test.path`, `example.path`, `bench.path`.
    pub(crate) target_paths: BTreeSet<(String, String)>,
    /// `(table_and_dep, raw_path)` for all `path = ...` dependencies (including `patch`, `replace`, `target.*`).
    pub(crate) dep_paths: BTreeSet<(String, String)>,
    /// `(table_and_dep, raw_git)` for all `git = ...` dependencies.
    pub(crate) git_deps: BTreeSet<(String, String)>,
}

fn collect_dep_table(
    section_label: &str,
    table: &BTreeMap<String, TomlValue>,
    out: &mut CargoManifestRoots,
) {
    for (dep_name, dep_val) in table {
        if let Some(dep_tbl) = dep_val.as_table() {
            if let Some(p) = dep_tbl.get("path").and_then(TomlValue::as_str) {
                out.dep_paths
                    .insert((format!("{section_label}.{dep_name}"), p.to_string()));
            }
            if let Some(g) = dep_tbl.get("git").and_then(TomlValue::as_str) {
                out.git_deps
                    .insert((format!("{section_label}.{dep_name}"), g.to_string()));
            }
        }
    }
}

pub(crate) fn extract_cargo_manifest_roots(src: &str) -> Result<CargoManifestRoots, String> {
    let doc = parse_toml(src)?;
    let mut out = CargoManifestRoots::default();

    // 1. [workspace] members / default-members / exclude & workspace.dependencies
    if let Some(ws_tbl) = doc.get("workspace").and_then(TomlValue::as_table) {
        let norm_member = |s: &str| {
            s.trim()
                .trim_start_matches("./")
                .trim_end_matches('/')
                .to_string()
        };
        let excludes: BTreeSet<String> = ws_tbl
            .get("exclude")
            .and_then(TomlValue::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(TomlValue::as_str)
                    .map(norm_member)
                    .collect()
            })
            .unwrap_or_default();
        for key in ["members", "default-members"] {
            if let Some(members) = ws_tbl.get(key).and_then(TomlValue::as_array) {
                for m in members {
                    if let Some(s) = m.as_str() {
                        if !excludes.contains(&norm_member(s)) {
                            out.workspace_members.insert(s.to_string());
                        }
                    }
                }
            }
        }
        if let Some(ws_deps) = ws_tbl.get("dependencies").and_then(TomlValue::as_table) {
            collect_dep_table("workspace.dependencies", ws_deps, &mut out);
        }
    }

    // 2. [package] build = "..."
    if let Some(pkg) = doc.get("package").and_then(TomlValue::as_table) {
        if let Some(build_path) = pkg.get("build").and_then(TomlValue::as_str) {
            out.target_paths
                .insert(("package.build".to_string(), build_path.to_string()));
        }
    }

    // 3. [lib] path = "..."
    if let Some(lib_tbl) = doc.get("lib").and_then(TomlValue::as_table) {
        if let Some(p) = lib_tbl.get("path").and_then(TomlValue::as_str) {
            out.target_paths
                .insert(("lib.path".to_string(), p.to_string()));
        }
    }

    // 4. [[bin]], [[test]], [[example]], [[bench]] path = "..."
    for target_kind in ["bin", "test", "example", "bench"] {
        if let Some(val) = doc.get(target_kind) {
            if let Some(arr) = val.as_array() {
                for item in arr {
                    if let Some(p) = item
                        .as_table()
                        .and_then(|t| t.get("path"))
                        .and_then(TomlValue::as_str)
                    {
                        out.target_paths
                            .insert((format!("{target_kind}.path"), p.to_string()));
                    }
                }
            } else if let Some(p) = val
                .as_table()
                .and_then(|t| t.get("path"))
                .and_then(TomlValue::as_str)
            {
                out.target_paths
                    .insert((format!("{target_kind}.path"), p.to_string()));
            }
        }
    }

    // 5. Top-level dependency tables & [replace]
    for dep_sec in [
        "dependencies",
        "dev-dependencies",
        "build-dependencies",
        "replace",
    ] {
        if let Some(tbl) = doc.get(dep_sec).and_then(TomlValue::as_table) {
            collect_dep_table(dep_sec, tbl, &mut out);
        }
    }

    // 6. [patch.<registry>]
    if let Some(patch_tbl) = doc.get("patch").and_then(TomlValue::as_table) {
        for (registry, reg_val) in patch_tbl {
            if let Some(reg_tbl) = reg_val.as_table() {
                collect_dep_table(&format!("patch.{registry}"), reg_tbl, &mut out);
            }
        }
    }

    // 7. [target.<cfg>.{dependencies,dev-dependencies,build-dependencies}]
    if let Some(target_tbl) = doc.get("target").and_then(TomlValue::as_table) {
        for (cfg_key, cfg_val) in target_tbl {
            if let Some(cfg_tbl) = cfg_val.as_table() {
                for dep_sec in ["dependencies", "dev-dependencies", "build-dependencies"] {
                    if let Some(tbl) = cfg_tbl.get(dep_sec).and_then(TomlValue::as_table) {
                        collect_dep_table(&format!("target.{cfg_key}.{dep_sec}"), tbl, &mut out);
                    }
                }
            }
        }
    }

    Ok(out)
}

fn find_added_line_matching(
    content: &str,
    added_lines: &BTreeSet<usize>,
    needle: &str,
) -> (usize, String) {
    let lines: Vec<&str> = content.lines().collect();
    for &line_no in added_lines {
        if let Some(raw) = lines.get(line_no.saturating_sub(1)) {
            if raw.contains(needle) {
                return (line_no, raw.trim().to_string());
            }
        }
    }
    let fallback_line = added_lines.iter().next().copied().unwrap_or(1);
    let snippet = lines
        .get(fallback_line.saturating_sub(1))
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    (fallback_line, snippet)
}

pub(crate) fn diff_cargo_manifest_hazards(
    manifest_rel: &str,
    base_src: Option<&str>,
    head_src: &str,
    added_lines: &BTreeSet<usize>,
    findings: &mut Vec<TrustFinding>,
) {
    let base_roots = base_src
        .and_then(|s| extract_cargo_manifest_roots(s).ok())
        .unwrap_or_default();
    let head_roots = match extract_cargo_manifest_roots(head_src) {
        Ok(r) => r,
        Err(err) => {
            let line = added_lines.iter().next().copied().unwrap_or(1);
            findings.push(TrustFinding {
                language: Language::Rust,
                category: TrustCategory::UnscannedSource,
                file: manifest_rel.to_string(),
                line,
                snippet: "(unparseable Cargo.toml)".to_string(),
                reason: format!(
                    "changed Cargo.toml could not be parsed for source-root audit: {err}"
                ),
                diff_scope: DiffScope::Added,
                provenance: Provenance::AstOnly,
            });
            return;
        }
    };

    for member in head_roots
        .workspace_members
        .difference(&base_roots.workspace_members)
    {
        let resolved = resolve_manifest_path(manifest_rel, member, false);
        if resolved.escapes_workspace || resolved.in_excluded_dir {
            let (line, snippet) = find_added_line_matching(head_src, added_lines, member);
            findings.push(TrustFinding {
                language: Language::Rust,
                category: TrustCategory::UnscannedSource,
                file: manifest_rel.to_string(),
                line,
                snippet,
                reason: format!(
                    "Cargo.toml [workspace] adds member `{member}` (resolves to `{}` outside scanned tree)",
                    resolved.normalized
                ),
                diff_scope: DiffScope::Added,
                provenance: Provenance::AstOnly,
            });
        }
    }

    for (kind, raw_path) in head_roots.target_paths.difference(&base_roots.target_paths) {
        let (line, snippet) = find_added_line_matching(head_src, added_lines, raw_path);
        findings.push(TrustFinding {
            language: Language::Rust,
            category: TrustCategory::UnscannedSource,
            file: manifest_rel.to_string(),
            line,
            snippet,
            reason: format!(
                "Cargo.toml adds/changes target `{kind}` = `{raw_path}` (may compile source outside standard module tree)"
            ),
            diff_scope: DiffScope::Added,
            provenance: Provenance::AstOnly,
        });
    }

    for (dep_key, raw_path) in head_roots.dep_paths.difference(&base_roots.dep_paths) {
        let (line, snippet) = find_added_line_matching(head_src, added_lines, raw_path);
        findings.push(TrustFinding {
            language: Language::Rust,
            category: TrustCategory::UnscannedSource,
            file: manifest_rel.to_string(),
            line,
            snippet,
            reason: format!(
                "Cargo.toml adds/changes path dependency `{dep_key}` = `{raw_path}` (may compile code from an excluded or external directory)"
            ),
            diff_scope: DiffScope::Added,
            provenance: Provenance::AstOnly,
        });
    }

    for (dep_key, raw_git) in head_roots.git_deps.difference(&base_roots.git_deps) {
        let (line, snippet) = find_added_line_matching(head_src, added_lines, raw_git);
        findings.push(TrustFinding {
            language: Language::Rust,
            category: TrustCategory::BuildConfig,
            file: manifest_rel.to_string(),
            line,
            snippet,
            reason: format!(
                "Cargo.toml adds/changes git dependency `{dep_key}` = `{raw_git}` (introduces unaudited external source)"
            ),
            diff_scope: DiffScope::Added,
            provenance: Provenance::AstOnly,
        });
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct GoManifestRoots {
    pub(crate) use_dirs: BTreeSet<String>,
    pub(crate) local_replaces: BTreeSet<String>,
    pub(crate) remote_replaces: BTreeSet<String>,
    pub(crate) toolchains: BTreeSet<String>,
}

fn tokenize_go_directive_line(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i..].starts_with(b"//") {
            break;
        }
        if bytes[i] == b'(' || bytes[i] == b')' {
            tokens.push((bytes[i] as char).to_string());
            i += 1;
            continue;
        }
        if bytes[i] == b'"' || bytes[i] == b'`' {
            let quote = bytes[i];
            i += 1;
            let mut s = String::new();
            while i < bytes.len() {
                if quote == b'"' && bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 1;
                    s.push(bytes[i] as char);
                    i += 1;
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                let ch = std::str::from_utf8(&bytes[i..])
                    .ok()
                    .and_then(|st| st.chars().next())
                    .unwrap_or('?');
                s.push(ch);
                i += ch.len_utf8();
            }
            tokens.push(s);
            continue;
        }
        let start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'('
            && bytes[i] != b')'
            && !bytes[i..].starts_with(b"//")
        {
            i += 1;
        }
        tokens.push(String::from_utf8_lossy(&bytes[start..i]).to_string());
    }
    tokens
}

fn is_local_go_replace_target(target: &str) -> bool {
    let t = target.trim();
    t.starts_with("./")
        || t.starts_with("../")
        || t.starts_with('/')
        || t.starts_with('\\')
        || t.split('/')
            .next()
            .is_some_and(|first| !first.contains('.'))
}

pub(crate) fn extract_go_manifest_roots(src: &str) -> GoManifestRoots {
    let mut out = GoManifestRoots::default();
    let mut active_block: Option<&'static str> = None;

    for raw_line in src.lines() {
        let toks = tokenize_go_directive_line(raw_line);
        if toks.is_empty() {
            continue;
        }

        if let Some(block) = active_block {
            if toks.len() == 1 && toks[0] == ")" {
                active_block = None;
                continue;
            }
            match block {
                "use" => {
                    for tok in &toks {
                        if tok != "(" && tok != ")" {
                            out.use_dirs.insert(tok.clone());
                        }
                    }
                }
                "replace" => {
                    if let Some(arrow) = toks.iter().position(|t| t == "=>") {
                        if let Some(target) = toks.get(arrow + 1) {
                            if is_local_go_replace_target(target) {
                                out.local_replaces.insert(target.clone());
                            } else {
                                out.remote_replaces.insert(target.clone());
                            }
                        }
                    }
                }
                _ => {}
            }
            if toks.last().map(String::as_str) == Some(")") {
                active_block = None;
            }
            continue;
        }

        match toks[0].as_str() {
            "toolchain" => {
                if let Some(tc) = toks.get(1) {
                    out.toolchains.insert(tc.clone());
                }
            }
            "use" => {
                if toks.get(1).map(String::as_str) == Some("(") {
                    active_block = Some("use");
                    // Handle single-line `use ( . ./.gen/x )` as well as multi-line blocks.
                    for tok in toks.iter().skip(2) {
                        if tok == ")" {
                            active_block = None;
                            break;
                        }
                        out.use_dirs.insert(tok.clone());
                    }
                } else if let Some(dir) = toks.get(1) {
                    out.use_dirs.insert(dir.clone());
                }
            }
            "replace" => {
                if toks.get(1).map(String::as_str) == Some("(") {
                    active_block = Some("replace");
                    if let Some(arrow) = toks.iter().position(|t| t == "=>") {
                        if let Some(target) = toks.get(arrow + 1) {
                            if is_local_go_replace_target(target) {
                                out.local_replaces.insert(target.clone());
                            } else {
                                out.remote_replaces.insert(target.clone());
                            }
                        }
                    }
                    if toks.last().map(String::as_str) == Some(")") {
                        active_block = None;
                    }
                } else if let Some(arrow) = toks.iter().position(|t| t == "=>") {
                    if let Some(target) = toks.get(arrow + 1) {
                        if is_local_go_replace_target(target) {
                            out.local_replaces.insert(target.clone());
                        } else {
                            out.remote_replaces.insert(target.clone());
                        }
                    }
                }
            }
            _ => {}
        }
    }

    out
}

pub(crate) fn diff_go_manifest_hazards(
    manifest_rel: &str,
    is_go_work: bool,
    base_src: Option<&str>,
    head_src: &str,
    added_lines: &BTreeSet<usize>,
    findings: &mut Vec<TrustFinding>,
) {
    let base_roots = base_src.map(extract_go_manifest_roots).unwrap_or_default();
    let head_roots = extract_go_manifest_roots(head_src);

    if is_go_work {
        for dir in head_roots.use_dirs.difference(&base_roots.use_dirs) {
            let resolved = resolve_manifest_path(manifest_rel, dir, true);
            if resolved.escapes_workspace || resolved.in_excluded_dir {
                let (line, snippet) = find_added_line_matching(head_src, added_lines, dir);
                findings.push(TrustFinding {
                    language: Language::Go,
                    category: TrustCategory::UnscannedSource,
                    file: manifest_rel.to_string(),
                    line,
                    snippet,
                    reason: format!(
                        "go.work adds `use` directory `{dir}` (resolves to `{}` outside scanned tree)",
                        resolved.normalized
                    ),
                    diff_scope: DiffScope::Added,
                    provenance: Provenance::AstOnly,
                });
            }
        }
    }

    let kind_label = if is_go_work { "go.work" } else { "go.mod" };
    for target in head_roots
        .local_replaces
        .difference(&base_roots.local_replaces)
    {
        let (line, snippet) = find_added_line_matching(head_src, added_lines, target);
        findings.push(TrustFinding {
            language: Language::Go,
            category: TrustCategory::UnscannedSource,
            file: manifest_rel.to_string(),
            line,
            snippet,
            reason: format!(
                "{kind_label} adds local replace directive (`=> {target}`) that may compile code from an excluded or external directory"
            ),
            diff_scope: DiffScope::Added,
            provenance: Provenance::AstOnly,
        });
    }

    for target in head_roots
        .remote_replaces
        .difference(&base_roots.remote_replaces)
    {
        let (line, snippet) = find_added_line_matching(head_src, added_lines, target);
        findings.push(TrustFinding {
            language: Language::Go,
            category: TrustCategory::BuildConfig,
            file: manifest_rel.to_string(),
            line,
            snippet,
            reason: format!(
                "{kind_label} adds replace directive redirecting module resolution (`=> {target}`)"
            ),
            diff_scope: DiffScope::Added,
            provenance: Provenance::AstOnly,
        });
    }

    for tc in head_roots.toolchains.difference(&base_roots.toolchains) {
        let (line, snippet) = find_added_line_matching(head_src, added_lines, tc);
        findings.push(TrustFinding {
            language: Language::Go,
            category: TrustCategory::BuildConfig,
            file: manifest_rel.to_string(),
            line,
            snippet,
            reason: format!(
                "{kind_label} toolchain directive (`{tc}`) alters Go build toolchain selection"
            ),
            diff_scope: DiffScope::Added,
            provenance: Provenance::AstOnly,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quoted_toml_keys_workspace_members_and_inline_tables() {
        let toml = r#"
[workspace]
members = [
    "crates/app",
    ".gen/evil",
]

[dependencies."evil"]
"path" = ".gen/evil"

[dependencies]
inline_quoted = { "path" = "../outside", version = "0.1" }
git_dep = { git = "https://example.com/repo.git" }
"#;
        let roots = extract_cargo_manifest_roots(toml).expect("TOML should parse");
        assert!(roots.workspace_members.contains(".gen/evil"));
        assert!(roots
            .dep_paths
            .contains(&("dependencies.evil".to_string(), ".gen/evil".to_string())));
        assert!(roots.dep_paths.contains(&(
            "dependencies.inline_quoted".to_string(),
            "../outside".to_string()
        )));
        assert!(roots.git_deps.contains(&(
            "dependencies.git_dep".to_string(),
            "https://example.com/repo.git".to_string()
        )));
    }

    #[test]
    fn parses_go_work_single_line_and_block_directives() {
        let go_work = r#"
go 1.22
toolchain go1.22.5
use ( . ./.gen/x )
replace (
    example.com/x => "./.gen/x"
    example.com/y => example.com/fork v1.0.0
)
"#;
        let roots = extract_go_manifest_roots(go_work);
        assert!(roots.use_dirs.contains("."));
        assert!(roots.use_dirs.contains("./.gen/x"));
        assert!(roots.local_replaces.contains("./.gen/x"));
        assert!(roots.remote_replaces.contains("example.com/fork"));
        assert!(roots.toolchains.contains("go1.22.5"));
    }

    fn reference_collect_dep_table(
        section_label: &str,
        table: &toml::map::Map<String, toml::Value>,
        out: &mut CargoManifestRoots,
    ) {
        for (dep_name, dep_val) in table {
            if let Some(dep_tbl) = dep_val.as_table() {
                if let Some(p) = dep_tbl.get("path").and_then(toml::Value::as_str) {
                    out.dep_paths
                        .insert((format!("{section_label}.{dep_name}"), p.to_string()));
                }
                if let Some(g) = dep_tbl.get("git").and_then(toml::Value::as_str) {
                    out.git_deps
                        .insert((format!("{section_label}.{dep_name}"), g.to_string()));
                }
            }
        }
    }

    /// Independent reference extractor backed by the `toml` dev-dependency crate.
    fn reference_extract_cargo_manifest_roots(src: &str) -> Result<CargoManifestRoots, String> {
        let doc: toml::Table = toml::from_str(src).map_err(|e| e.to_string())?;
        let mut out = CargoManifestRoots::default();

        if let Some(ws_tbl) = doc.get("workspace").and_then(toml::Value::as_table) {
            let norm_member = |s: &str| {
                s.trim()
                    .trim_start_matches("./")
                    .trim_end_matches('/')
                    .to_string()
            };
            let excludes: BTreeSet<String> = ws_tbl
                .get("exclude")
                .and_then(toml::Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(toml::Value::as_str)
                        .map(norm_member)
                        .collect()
                })
                .unwrap_or_default();
            for key in ["members", "default-members"] {
                if let Some(members) = ws_tbl.get(key).and_then(toml::Value::as_array) {
                    for m in members {
                        if let Some(s) = m.as_str() {
                            if !excludes.contains(&norm_member(s)) {
                                out.workspace_members.insert(s.to_string());
                            }
                        }
                    }
                }
            }
            if let Some(ws_deps) = ws_tbl.get("dependencies").and_then(toml::Value::as_table) {
                reference_collect_dep_table("workspace.dependencies", ws_deps, &mut out);
            }
        }

        if let Some(pkg) = doc.get("package").and_then(toml::Value::as_table) {
            if let Some(build_path) = pkg.get("build").and_then(toml::Value::as_str) {
                out.target_paths
                    .insert(("package.build".to_string(), build_path.to_string()));
            }
        }

        if let Some(lib_tbl) = doc.get("lib").and_then(toml::Value::as_table) {
            if let Some(p) = lib_tbl.get("path").and_then(toml::Value::as_str) {
                out.target_paths
                    .insert(("lib.path".to_string(), p.to_string()));
            }
        }

        for target_kind in ["bin", "test", "example", "bench"] {
            if let Some(val) = doc.get(target_kind) {
                if let Some(arr) = val.as_array() {
                    for item in arr {
                        if let Some(p) = item
                            .as_table()
                            .and_then(|t| t.get("path"))
                            .and_then(toml::Value::as_str)
                        {
                            out.target_paths
                                .insert((format!("{target_kind}.path"), p.to_string()));
                        }
                    }
                } else if let Some(p) = val
                    .as_table()
                    .and_then(|t| t.get("path"))
                    .and_then(toml::Value::as_str)
                {
                    out.target_paths
                        .insert((format!("{target_kind}.path"), p.to_string()));
                }
            }
        }

        for dep_sec in [
            "dependencies",
            "dev-dependencies",
            "build-dependencies",
            "replace",
        ] {
            if let Some(tbl) = doc.get(dep_sec).and_then(toml::Value::as_table) {
                reference_collect_dep_table(dep_sec, tbl, &mut out);
            }
        }

        if let Some(patch_tbl) = doc.get("patch").and_then(toml::Value::as_table) {
            for (registry, reg_val) in patch_tbl {
                if let Some(reg_tbl) = reg_val.as_table() {
                    reference_collect_dep_table(&format!("patch.{registry}"), reg_tbl, &mut out);
                }
            }
        }

        if let Some(target_tbl) = doc.get("target").and_then(toml::Value::as_table) {
            for (cfg_key, cfg_val) in target_tbl {
                if let Some(cfg_tbl) = cfg_val.as_table() {
                    for dep_sec in ["dependencies", "dev-dependencies", "build-dependencies"] {
                        if let Some(tbl) = cfg_tbl.get(dep_sec).and_then(toml::Value::as_table) {
                            reference_collect_dep_table(
                                &format!("target.{cfg_key}.{dep_sec}"),
                                tbl,
                                &mut out,
                            );
                        }
                    }
                }
            }
        }

        Ok(out)
    }

    #[test]
    fn differential_manifest_parser_matches_toml_crate_across_corpus() {
        let valid_cases: Vec<(&str, String)> = vec![
            (
                "literal_and_multiline_strings_with_continuations",
                concat!(
                    "[package]\nname = 'app'\nbuild = '''\n.gen/build.rs'''\n",
                    "[dependencies.evil]\n\"pa\\u0074h\" = \"\"\"\n.\\u0067en/\\\n    evil\"\"\"\n",
                    "[dependencies.quoted_quotes]\n'git' = \"\"\"https://example.com/a\"\"\"\"\"\n",
                    "[dependencies.lit_quotes]\n\"path\" = '''.gen/lit''''\n",
                )
                .to_string(),
            ),
            (
                "arrays_of_inline_tables_and_nested_inline_tables",
                concat!(
                    "[package]\nname = \"app\"\nmetadata = { nested = { a = [1, 2], b = { c = \"d\" } } }\n",
                    "bin = [{ name = \"a\", path = \".gen/a.rs\" }, { name = \"b\", \"path\" = '.gen/b.rs' }]\n",
                    "test = [{ name = \"t\", 'path' = \".gen/t.rs\" }]\n",
                    "[dependencies]\n",
                    "nested = { package = \"x\", \"path\" = \".gen/nested\", features = [\"f1\", \"f2\"], meta.k = \"v\" }\n",
                )
                .to_string(),
            ),
            (
                "root_dotted_keys_and_whitespace_padded_headers_and_crlf",
                concat!(
                    "dependencies.root_evil.path = \".gen/root\"\r\n",
                    "workspace.members = [\"crates/a\", \".gen/m\"]\r\n",
                    "workspace.exclude = [\"./crates/a/\"]\r\n",
                    "[ package ]\r\nname = \"app\"\r\nbuild = false\r\n",
                    "[ dependencies . padded ]\r\n'path' = '.gen/padded' # trailing comment\r\n",
                    "[ target . 'cfg(unix)' . build-dependencies ]\r\n",
                    "sub = { \"path\" = \".gen/unix_build\" }\r\n",
                    "[ patch . \"https://example.com/idx\" . patched ]\r\n",
                    "\"pa\\u0074h\" = \".gen/patch\"\r\n",
                    "[ replace . \"foo:0.1.0\" ]\r\n",
                    "path = \".gen/replace\"\r\n",
                )
                .to_string(),
            ),
            (
                "multiple_array_of_tables_targets_and_workspace_deps",
                concat!(
                    "[workspace]\nmembers = [\".gen/*\", \"crates/ok\"]\ndefault-members = [\".gen/def\"]\n",
                    "[workspace.dependencies]\nshared = { path = \".gen/shared\" }\n",
                    "[[bin]]\nname = \"b1\"\npath = \"src/b1.rs\"\n",
                    "[[bin]]\nname = \"b2\"\n\"path\" = \".gen/b2.rs\"\n",
                    "[[example]]\nname = \"e1\"\n'path' = '.gen/e1.rs'\n",
                    "[[bench]]\nname = \"bn1\"\npath = \".gen/bn1.rs\"\n",
                    "[lib]\npath = \".gen/lib.rs\"\n",
                )
                .to_string(),
            ),
        ];

        for (name, src) in &valid_cases {
            let expected = reference_extract_cargo_manifest_roots(src)
                .unwrap_or_else(|e| panic!("reference `toml` rejected valid case {name}: {e}"));
            let actual = extract_cargo_manifest_roots(src)
                .unwrap_or_else(|e| panic!("manifest.rs rejected valid case {name}: {e}"));
            assert_eq!(actual, expected, "mismatch on valid case {name}");
        }

        // Combinatorial generator across key encodings, string encodings, dependency sections, and layouts.
        let key_spellings = ["path", "\"path\"", "'path'", "\"\\u0070ath\""];
        let val_spellings = [
            "\".gen/evil\"",
            "'.gen/evil'",
            "\"\"\"\n.gen/evil\"\"\"",
            "'''\n.gen/evil'''",
            "\"\\u002egen/evil\"",
        ];
        let dep_sections = [
            "dependencies",
            "dev-dependencies",
            "build-dependencies",
            "workspace.dependencies",
            "patch.crates-io",
            "target.'cfg(unix)'.dependencies",
            "target.\"cfg(windows)\".build-dependencies",
        ];

        let mut generated_count = 0usize;
        for (si, sec) in dep_sections.iter().enumerate() {
            for (ki, key_sp) in key_spellings.iter().enumerate() {
                for (vi, val_sp) in val_spellings.iter().enumerate() {
                    let dep_name = format!("dep_{si}_{ki}_{vi}");
                    let manifests = [
                        // 1. Subtable form
                        format!("[{sec}.{dep_name}]\n{key_sp} = {val_sp}\n"),
                        // 2. Inline table form
                        format!(
                            "[{sec}]\n{dep_name} = {{ {key_sp} = {val_sp}, version = \"0.1\" }}\n"
                        ),
                        // 3. Dotted key inside section
                        format!("[{sec}]\n{dep_name}.{key_sp} = {val_sp}\n"),
                    ];
                    for (li, src) in manifests.iter().enumerate() {
                        generated_count += 1;
                        let expected =
                            reference_extract_cargo_manifest_roots(src).unwrap_or_else(|e| {
                                panic!("toml failed on generated {si}/{ki}/{vi}/{li}: {e}\n{src}")
                            });
                        let actual = extract_cargo_manifest_roots(src).unwrap_or_else(|e| {
                            panic!(
                                "manifest.rs failed on generated {si}/{ki}/{vi}/{li}: {e}\n{src}"
                            )
                        });
                        assert_eq!(
                            actual, expected,
                            "differential mismatch on generated {si}/{ki}/{vi}/{li}:\n{src}"
                        );
                    }
                }
            }
        }
        assert!(
            generated_count >= 400,
            "expected >=400 generated differential cases, ran {generated_count}"
        );

        // Invalid / malformed TOML inputs: whenever `toml` rejects, `manifest.rs` MUST also reject (fail closed).
        let invalid_cases = [
            (
                "duplicate_key",
                "[dependencies.evil]\npath = \"safe\"\npath = \".gen/evil\"\n",
            ),
            (
                "same_line_two_kv",
                "[dependencies.evil]\nversion = \"0.1\" path = \".gen/evil\"\n",
            ),
            (
                "unterminated_string",
                "[dependencies.evil]\npath = \".gen/evil\n",
            ),
            (
                "six_quotes_basic",
                "[dependencies.evil]\npath = \"\"\"x\"\"\"\"\"\"\n",
            ),
            (
                "six_quotes_literal",
                "[dependencies.evil]\npath = '''x''''''\n",
            ),
            (
                "table_scalar_collision",
                "dependencies = \"nope\"\n[dependencies.evil]\npath = \".gen/evil\"\n",
            ),
            ("bad_array_table_header", "[[bin]\npath = \".gen/b.rs\"\n"),
        ];
        for (name, src) in invalid_cases {
            assert!(
                reference_extract_cargo_manifest_roots(src).is_err(),
                "expected reference `toml` to reject invalid case {name}"
            );
            assert!(
                extract_cargo_manifest_roots(src).is_err(),
                "manifest.rs MUST fail closed on invalid TOML case {name}"
            );
        }
    }

    #[test]
    fn differential_manifest_parser_matches_toml_crate_on_repo_manifests() {
        let workspace_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("workspace root");
        let manifests = [
            "Cargo.toml",
            "crates/sirius-core/Cargo.toml",
            "crates/sirius-rust/Cargo.toml",
            "crates/sirius-go/Cargo.toml",
            "crates/sirius-cli/Cargo.toml",
            "crates/sirius-mcp/Cargo.toml",
            "crates/sirius-eval/Cargo.toml",
        ];
        for rel in manifests {
            let src = std::fs::read_to_string(workspace_dir.join(rel))
                .unwrap_or_else(|e| panic!("read {rel}: {e}"));
            let expected = reference_extract_cargo_manifest_roots(&src)
                .unwrap_or_else(|e| panic!("toml failed on {rel}: {e}"));
            let actual = extract_cargo_manifest_roots(&src)
                .unwrap_or_else(|e| panic!("manifest.rs failed on {rel}: {e}"));
            assert_eq!(actual, expected, "differential mismatch on workspace {rel}");
        }
    }
}
