//! Project harness layout, configuration, and per-user workspace trust.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

use crate::util::{canonical_dir, harness_home, write_atomic};

pub const DEFAULT_BASE_URL: &str = "http://127.0.0.1:11434/v1";

fn default_version() -> u32 {
    1
}
fn default_base_url() -> String {
    DEFAULT_BASE_URL.to_string()
}
fn default_max_steps() -> usize {
    16
}
fn default_approval() -> String {
    "ask".to_string()
}
fn default_max_context_chars() -> usize {
    60_000
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub version: u32,
    /// Empty means auto-detect an installed local model.
    pub model: String,
    pub base_url: String,
    pub max_steps: usize,
    /// "ask", "auto", or "read-only". A project config can only *tighten*
    /// approvals unless the workspace is explicitly trusted by the user.
    pub approval: String,
    pub max_context_chars: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: default_version(),
            model: String::new(),
            base_url: default_base_url(),
            max_steps: default_max_steps(),
            approval: default_approval(),
            max_context_chars: default_max_context_chars(),
        }
    }
}

impl Config {
    pub fn normalized(mut self) -> Self {
        if self.version == 0 {
            self.version = 1;
        }
        if self.base_url.trim().is_empty() {
            self.base_url = DEFAULT_BASE_URL.to_string();
        }
        self.max_steps = self.max_steps.clamp(1, 64);
        self.max_context_chars = self.max_context_chars.clamp(8_000, 400_000);
        self
    }
}

#[derive(Clone, Debug)]
pub struct HarnessPaths {
    pub root: PathBuf,
    pub dir: PathBuf,
    pub config: PathBuf,
    pub rules: PathBuf,
    pub skills: PathBuf,
    pub memory: PathBuf,
    pub facts: PathBuf,
    pub sessions: PathBuf,
    pub state: PathBuf,
    pub understanding_json: PathBuf,
    pub understanding_md: PathBuf,
    pub checkpoints: PathBuf,
    pub hooks: PathBuf,
    pub plays: PathBuf,
    pub last_play: PathBuf,
}

impl HarnessPaths {
    pub fn new(root: &Path) -> Self {
        let root = canonical_dir(root).unwrap_or_else(|_| root.to_path_buf());
        let dir = root.join(".harness");
        let state = dir.join("state");
        Self {
            rules: root.join("HARNESS.md"),
            config: dir.join("config.json"),
            skills: dir.join("skills"),
            memory: dir.join("memory"),
            facts: dir.join("memory").join("facts.jsonl"),
            sessions: dir.join("sessions"),
            understanding_json: state.join("project.json"),
            understanding_md: dir.join("UNDERSTANDING.md"),
            last_play: state.join("last_play.json"),
            checkpoints: dir.join("checkpoints"),
            hooks: dir.join("hooks.json"),
            plays: dir.join("plays.json"),
            state,
            dir,
            root,
        }
    }

    pub fn is_initialized(&self) -> bool {
        self.dir.is_dir() && self.config.is_file()
    }

    pub fn load_config(&self) -> Config {
        match fs::read_to_string(&self.config) {
            Ok(text) => serde_json::from_str::<Config>(&text)
                .map(Config::normalized)
                .unwrap_or_default(),
            Err(_) => Config::default(),
        }
    }

    pub fn save_config(&self, cfg: &Config) -> Result<(), String> {
        fs::create_dir_all(&self.dir).map_err(|e| format!("create {}: {e}", self.dir.display()))?;
        let text = serde_json::to_string_pretty(cfg).map_err(|e| e.to_string())?;
        write_atomic(&self.config, format!("{text}\n").as_bytes())
    }
}

// ---------------------------------------------------------------------------
// Per-user trust store (outside the repo, so a cloned repo cannot self-trust).
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct TrustFile {
    #[serde(default)]
    trusted: Vec<String>,
}

fn set_private_dir(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path).map_err(|e| format!("create {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn write_private(path: &Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        set_private_dir(parent)?;
    }
    write_atomic(path, text.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn trust_path_at(home: &Path) -> PathBuf {
    home.join("trust.json")
}

pub fn is_trusted_at(home: &Path, root: &Path) -> bool {
    let canon = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let key = canon.to_string_lossy().to_string();
    fs::read_to_string(trust_path_at(home))
        .ok()
        .and_then(|t| serde_json::from_str::<TrustFile>(&t).ok())
        .map(|f| f.trusted.iter().any(|p| p == &key))
        .unwrap_or(false)
}

pub fn is_trusted(root: &Path) -> bool {
    is_trusted_at(&harness_home(), root)
}

pub fn set_trusted_at(home: &Path, root: &Path, trusted: bool) -> Result<bool, String> {
    let canon = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let key = canon.to_string_lossy().to_string();
    let path = trust_path_at(home);
    let mut file = fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str::<TrustFile>(&t).ok())
        .unwrap_or_default();
    let before = file.trusted.iter().any(|p| p == &key);
    if trusted {
        if !before {
            file.trusted.push(key);
        }
    } else {
        file.trusted.retain(|p| p != &key);
    }
    let text = serde_json::to_string_pretty(&file).map_err(|e| e.to_string())?;
    write_private(&path, &format!("{text}\n"))?;
    Ok(trusted)
}

pub fn list_trusted_at(home: &Path) -> Vec<String> {
    fs::read_to_string(trust_path_at(home))
        .ok()
        .and_then(|t| serde_json::from_str::<TrustFile>(&t).ok())
        .map(|f| f.trusted)
        .unwrap_or_default()
}

pub fn set_trusted(root: &Path, trusted: bool) -> Result<bool, String> {
    set_trusted_at(&harness_home(), root, trusted)
}

pub fn list_trusted() -> Vec<String> {
    list_trusted_at(&harness_home())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_roundtrip_and_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let paths = HarnessPaths::new(&root);
        let cfg = paths.load_config();
        assert_eq!(cfg.base_url, DEFAULT_BASE_URL);
        assert_eq!(cfg.max_steps, 16);
        paths
            .save_config(&Config {
                model: "m".into(),
                approval: "read-only".into(),
                ..Default::default()
            })
            .unwrap();
        let loaded = paths.load_config();
        assert_eq!(loaded.model, "m");
        assert_eq!(loaded.approval, "read-only");
        // Partial JSON falls back to defaults.
        fs::write(&paths.config, r#"{"model":"x"}"#).unwrap();
        let loaded = paths.load_config();
        assert_eq!(loaded.model, "x");
        assert_eq!(loaded.base_url, DEFAULT_BASE_URL);
    }

    #[test]
    fn trust_is_per_home_and_revocable() {
        let home = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        let root = ws.path().canonicalize().unwrap();
        assert!(!is_trusted_at(home.path(), &root));
        assert!(set_trusted_at(home.path(), &root, true).unwrap());
        assert!(is_trusted_at(home.path(), &root));
        assert!(!is_trusted_at_at_other(home.path(), &root));
        set_trusted_at(home.path(), &root, false).unwrap();
        assert!(!is_trusted_at(home.path(), &root));
    }

    fn is_trusted_at_at_other(_home: &Path, _root: &Path) -> bool {
        let other = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        let root = ws.path().canonicalize().unwrap();
        is_trusted_at(other.path(), &root)
    }
}
