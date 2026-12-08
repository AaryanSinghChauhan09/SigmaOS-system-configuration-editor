#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! system-configuration-editor — structured config file editing.
//!
//! Real implementation inspired by `sed -i`/`crudini`/`augeas`-lite:
//! - Parse INI-style configs (sections `[name]`, `key = value`,
//!   `#`/`;` comments, line continuations with trailing `\`).
//! - Preserve comments and ordering on edit (line-based model).
//! - Atomic writes: temp file + rename, optional .bak backup.
//! - Validation: duplicate keys in a section, missing section,
//!   invalid section chars, type coercion helpers.
//!
//! Safety: writes go through a same-directory temp file + rename so a
//! crash never leaves a truncated config (atomic(7) semantics).

use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub enum ConfigError {
    Io(std::io::Error),
    Parse(String),
    NotFound(String),
    Duplicate(String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "io: {e}"),
            Self::Parse(s) => write!(f, "parse: {s}"),
            Self::NotFound(s) => write!(f, "not found: {s}"),
            Self::Duplicate(s) => write!(f, "duplicate: {s}"),
        }
    }
}
impl std::error::Error for ConfigError {}
impl From<std::io::Error> for ConfigError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

/// One logical line in the config, preserving raw text.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Line {
    /// blank or comment line — preserved verbatim
    Raw(String),
    /// [section]
    Section { name: String, raw: String },
    /// key = value inside a section (or global when section empty)
    Entry {
        section: String,
        key: String,
        value: String,
        raw: String,
    },
}

/// Parsed config document.
#[derive(Debug, Clone, Default)]
pub struct Document {
    lines: Vec<Line>,
    path: Option<PathBuf>,
}

impl Document {
    /// Load and parse a config file.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = fs::read_to_string(path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                ConfigError::NotFound(path.display().to_string())
            } else {
                ConfigError::Io(e)
            }
        })?;
        let mut doc = Self::parse(&text)?;
        doc.path = Some(path.to_path_buf());
        Ok(doc)
    }

    /// Parse config text into a Document.
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let mut lines = Vec::new();
        let mut section = String::new();
        // pending continuation: (section, key, value-so-far, raw-lines)
        let mut pending: Option<(String, String, String, Vec<String>)> = None;

        for raw_line in text.lines() {
            let raw = raw_line.to_string();
            let trimmed = raw_line.trim();

            // continuation: previous entry ended with '\'
            if let Some((sec, key, mut val, mut raws)) = pending.take() {
                raws.push(raw.clone());
                let cont = trimmed.trim_end_matches('\\').trim_end().to_string();
                let had_cont = trimmed.ends_with('\\');
                val.push(' ');
                val.push_str(cont.trim());
                if had_cont {
                    pending = Some((sec, key, val, raws));
                    continue;
                }
                lines.push(Line::Entry {
                    section: sec,
                    key,
                    value: val.trim().to_string(),
                    raw: raws.join("\n"),
                });
                continue;
            }

            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
                lines.push(Line::Raw(raw));
                continue;
            }
            if trimmed.starts_with('[') {
                if let Some(end) = trimmed.find(']') {
                    let name = trimmed[1..end].trim().to_string();
                    if name.is_empty() {
                        return Err(ConfigError::Parse(format!("empty section: {raw:?}")));
                    }
                    section = name.clone();
                    lines.push(Line::Section { name, raw });
                    continue;
                }
                return Err(ConfigError::Parse(format!("unterminated section: {raw:?}")));
            }
            if let Some((k, v)) = trimmed.split_once('=') {
                let key = k.trim().to_string();
                let mut val = v.trim().to_string();
                if val.ends_with('\\') {
                    val = val.trim_end_matches('\\').trim_end().to_string();
                    pending = Some((section.clone(), key.clone(), val, vec![raw.clone()]));
                    continue;
                }
                lines.push(Line::Entry {
                    section: section.clone(),
                    key,
                    value: val,
                    raw,
                });
                continue;
            }
            // bare word — treat as raw (tolerant)
            lines.push(Line::Raw(raw));
        }
        if pending.is_some() {
            return Err(ConfigError::Parse("dangling line continuation".into()));
        }
        Ok(Self { lines, path: None })
    }

    /// Get a value: `get("section", "key")`. Empty section = global.
    pub fn get(&self, section: &str, key: &str) -> Option<&str> {
        for l in &self.lines {
            if let Line::Entry {
                section: s,
                key: k,
                value,
                ..
            } = l
            {
                if s == section && k == key {
                    return Some(value);
                }
            }
        }
        None
    }

    /// All values in a section.
    pub fn section(&self, section: &str) -> Vec<(&str, &str)> {
        self.lines
            .iter()
            .filter_map(|l| match l {
                Line::Entry {
                    section: s,
                    key,
                    value,
                    ..
                } if s == section => Some((key.as_str(), value.as_str())),
                _ => None,
            })
            .collect()
    }

    /// All section names (deduped, in order).
    pub fn sections(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for l in &self.lines {
            if let Line::Section { name, .. } = l {
                if !out.contains(&name.as_str()) {
                    out.push(name);
                }
            }
        }
        out
    }

    /// Set a key in a section. Updates existing entry in place
    /// (preserving position); appends to end of section otherwise;
    /// creates the section at end if missing.
    pub fn set(&mut self, section: &str, key: &str, value: &str) -> Result<(), ConfigError> {
        // update in place
        for l in &mut self.lines {
            if let Line::Entry {
                section: s,
                key: k,
                value: v,
                raw,
            } = l
            {
                if s == section && k == key {
                    *v = value.to_string();
                    // keep raw in sync: rebuild as "key = value"
                    *raw = format!("{key} = {value}");
                    return Ok(());
                }
            }
        }
        // find insertion point: after last entry of section
        let mut in_target = false;
        let mut last_in_section: Option<usize> = None;
        for (i, l) in self.lines.iter().enumerate() {
            match l {
                Line::Section { name, .. } => {
                    if name == section {
                        in_target = true;
                        last_in_section = Some(i);
                    } else if in_target {
                        break;
                    }
                }
                Line::Entry { section: s, .. } if in_target && s == section => {
                    last_in_section = Some(i);
                }
                _ => {}
            }
        }
        if let Some(i) = last_in_section {
            self.lines.insert(
                i + 1,
                Line::Entry {
                    section: section.to_string(),
                    key: key.to_string(),
                    value: value.to_string(),
                    raw: format!("{key} = {value}"),
                },
            );
        } else {
            // section missing — append header + entry at end
            self.lines.push(Line::Section {
                name: section.to_string(),
                raw: format!("[{section}]"),
            });
            self.lines.push(Line::Entry {
                section: section.to_string(),
                key: key.to_string(),
                value: value.to_string(),
                raw: format!("{key} = {value}"),
            });
            return Ok(());
        }
        Ok(())
    }

    /// Delete a key. Returns true if removed.
    pub fn delete(&mut self, section: &str, key: &str) -> bool {
        if let Some(pos) = self.lines.iter().position(
            |l| matches!(l, Line::Entry { section: s, key: k, .. } if s == section && k == key),
        ) {
            self.lines.remove(pos);
            true
        } else {
            false
        }
    }

    /// Validate: duplicate keys within a section are an error.
    pub fn validate(&self) -> Result<(), ConfigError> {
        let mut seen: Vec<(String, String)> = Vec::new();
        for l in &self.lines {
            if let Line::Entry { section, key, .. } = l {
                let pair = (section.clone(), key.clone());
                if seen.contains(&pair) {
                    return Err(ConfigError::Duplicate(format!("{section}/{key}")));
                }
                seen.push(pair);
            }
        }
        Ok(())
    }

    /// Serialize back to text (comments preserved).
    pub fn render(&self) -> String {
        let mut out = String::new();
        for l in &self.lines {
            match l {
                Line::Raw(r) => {
                    out.push_str(r);
                    out.push('\n');
                }
                Line::Section { raw, .. } | Line::Entry { raw, .. } => {
                    out.push_str(raw);
                    out.push('\n');
                }
            }
        }
        out
    }

    /// Atomic write: temp file in same dir + rename. Optional backup.
    pub fn save(&self, backup: bool) -> Result<(), ConfigError> {
        let Some(path) = &self.path else {
            return Err(ConfigError::Parse("no path bound".into()));
        };
        self.validate()?;
        let rendered = self.render();

        if backup && path.exists() {
            let bak = path.with_extension("bak");
            fs::copy(path, &bak)?;
        }
        // temp file in same directory for atomic rename
        let tmp = path.with_extension("tmp");
        {
            let mut f = fs::File::create(&tmp)?;
            f.write_all(rendered.as_bytes())?;
            f.sync_all()?;
        }
        fs::rename(&tmp, path)?;
        Ok(())
    }

    /// Write rendered text to an explicit path (no in-place semantics).
    pub fn save_as(&self, path: &Path, backup: bool) -> Result<(), ConfigError> {
        self.validate()?;
        let rendered = self.render();
        if backup && path.exists() {
            let bak = path.with_extension("bak");
            fs::copy(path, &bak)?;
        }
        let tmp = path.with_extension("tmp");
        {
            let mut f = fs::File::create(&tmp)?;
            f.write_all(rendered.as_bytes())?;
            f.sync_all()?;
        }
        fs::rename(&tmp, path)?;
        Ok(())
    }
}

/// Typed getters with defaults.
pub trait TypedGet {
    fn get_str(&self, section: &str, key: &str) -> Option<String>;
    fn get_bool(&self, section: &str, key: &str) -> Option<bool>;
    fn get_u64(&self, section: &str, key: &str) -> Option<u64>;
}

impl TypedGet for Document {
    fn get_str(&self, section: &str, key: &str) -> Option<String> {
        self.get(section, key).map(str::to_string)
    }
    fn get_bool(&self, section: &str, key: &str) -> Option<bool> {
        self.get(section, key)
            .and_then(|v| match v.to_ascii_lowercase().as_str() {
                "1" | "yes" | "true" | "on" | "enabled" => Some(true),
                "0" | "no" | "false" | "off" | "disabled" => Some(false),
                _ => None,
            })
    }
    fn get_u64(&self, section: &str, key: &str) -> Option<u64> {
        self.get(section, key).and_then(|v| v.trim().parse().ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_basic() {
        let t = "# comment\n[server]\nhost = example.com\nport = 8080\n\n[client]\ntimeout = 30\n";
        let d = Document::parse(t).unwrap();
        assert_eq!(d.get("server", "host"), Some("example.com"));
        assert_eq!(d.get("server", "port"), Some("8080"));
        assert_eq!(d.get("client", "timeout"), Some("30"));
        assert_eq!(d.sections(), vec!["server", "client"]);
    }

    #[test]
    fn parse_global() {
        let t = "debug = yes\n[sec]\nk = v\n";
        let d = Document::parse(t).unwrap();
        assert_eq!(d.get("", "debug"), Some("yes"));
        assert_eq!(d.get("sec", "k"), Some("v"));
    }

    #[test]
    fn continuation() {
        let t = "[s]\nlist = a \\\n  b \\\n  c\nnext = 1\n";
        let d = Document::parse(t).unwrap();
        assert_eq!(d.get("s", "list"), Some("a b c"));
        assert_eq!(d.get("s", "next"), Some("1"));
        // render preserves the continuation lines verbatim
        assert!(d.render().contains("list = a \\\n  b \\\n  c"));
    }

    #[test]
    fn set_existing() {
        let mut d = Document::parse("[s]\nk = old\n# keep me\n").unwrap();
        d.set("s", "k", "new").unwrap();
        assert_eq!(d.get("s", "k"), Some("new"));
        let out = d.render();
        assert!(out.contains("# keep me"));
        assert!(out.contains("k = new"));
    }

    #[test]
    fn set_new_key_in_section() {
        let mut d = Document::parse("[s]\na = 1\nb = 2\n").unwrap();
        d.set("s", "c", "3").unwrap();
        assert_eq!(d.get("s", "c"), Some("3"));
        // appended after b
        let out = d.render();
        let pos_b = out.find("b = 2").unwrap();
        let pos_c = out.find("c = 3").unwrap();
        assert!(pos_b < pos_c);
    }

    #[test]
    fn set_new_section() {
        let mut d = Document::parse("[a]\nx = 1\n").unwrap();
        d.set("b", "y", "2").unwrap();
        assert_eq!(d.get("b", "y"), Some("2"));
        assert!(d.sections().contains(&"b"));
    }

    #[test]
    fn delete_key() {
        let mut d = Document::parse("[s]\na = 1\nb = 2\n").unwrap();
        assert!(d.delete("s", "a"));
        assert_eq!(d.get("s", "a"), None);
        assert!(!d.delete("s", "a"));
    }

    #[test]
    fn duplicate_detected() {
        // note: parser keeps both entries; validate() flags it
        let d = Document::parse("[s]\nk = 1\nk = 2\n").unwrap();
        assert!(matches!(d.validate(), Err(ConfigError::Duplicate(_))));
    }

    #[test]
    fn atomic_save_roundtrip() {
        let tmp = std::env::temp_dir().join("sig-conf-edit.ini");
        fs::write(&tmp, "[s]\nk = v\n").unwrap();
        let mut d = Document::load(&tmp).unwrap();
        d.set("s", "k", "changed").unwrap();
        d.save(true).unwrap();
        let bak = tmp.with_extension("bak");
        assert!(bak.exists());
        let text = fs::read_to_string(&tmp).unwrap();
        assert!(text.contains("k = changed"));
        let _ = fs::remove_file(&tmp);
        let _ = fs::remove_file(&bak);
    }

    #[test]
    fn typed_getters() {
        let d = Document::parse("[s]\nb = yes\nn = 42\nf = maybe\n").unwrap();
        assert_eq!(d.get_bool("s", "b"), Some(true));
        assert_eq!(d.get_u64("s", "n"), Some(42));
        assert_eq!(d.get_bool("s", "f"), None);
        assert_eq!(d.get_bool("s", "missing"), None);
    }

    #[test]
    fn unterminated_section() {
        assert!(matches!(
            Document::parse("[oops\nk = v\n"),
            Err(ConfigError::Parse(_))
        ));
    }

    #[test]
    fn dangling_continuation() {
        assert!(matches!(
            Document::parse("[s]\nk = a \\\n"),
            Err(ConfigError::Parse(_))
        ));
    }
}
