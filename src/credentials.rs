//! User-level secret / provider credential store, kept outside project files
//! and Git history.
//!
//! - macOS (`auto`): stored in the login Keychain (encrypted at rest by the OS),
//!   under a service name scoped to this harness home.
//! - Other platforms / `HARNESS_SECRETS_BACKEND=file`: `secrets.json` inside
//!   the user harness home, written with mode 0600.
//! - `HARNESS_SECRETS_BACKEND=keychain|file` forces a backend.
//!
//! Values are resolved at runtime only: process environment variables take
//! precedence, then the secret store. Values are never returned by status,
//! dashboard, list, or error output, and are passed to model HTTP requests only
//! for that process — child project commands get provider keys scrubbed.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use crate::util::{harness_home, sha256_hex, write_atomic};

pub const SECRETS_FILE: &str = "secrets.json";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct SecretFile {
    #[serde(default)]
    keys: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Keychain,
    File,
}

impl Backend {
    pub fn label(self) -> &'static str {
        match self {
            Backend::Keychain => "macOS Keychain (OS-encrypted at rest)",
            Backend::File => "user secrets file (mode 0600, outside project)",
        }
    }
}

pub fn backend() -> Backend {
    match std::env::var("HARNESS_SECRETS_BACKEND")
        .ok()
        .map(|v| v.trim().to_ascii_lowercase())
        .unwrap_or_default()
        .as_str()
    {
        "file" => Backend::File,
        "keychain" => Backend::Keychain,
        _ => {
            if cfg!(target_os = "macos") {
                Backend::Keychain
            } else {
                Backend::File
            }
        }
    }
}

pub fn secrets_path() -> PathBuf {
    harness_home().join(SECRETS_FILE)
}

fn keychain_service() -> String {
    let home = harness_home().to_string_lossy().to_string();
    let hash = sha256_hex(home.as_bytes());
    format!("uh-secrets-{}", &hash[..12])
}

fn keychain_get(env_key: &str) -> Option<String> {
    let out = Command::new("/usr/bin/security")
        .args([
            "find-generic-password",
            "-a",
            env_key,
            "-s",
            &keychain_service(),
            "-w",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let v = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if v.is_empty() { None } else { Some(v) }
}

fn keychain_set(env_key: &str, value: &str) -> Result<(), String> {
    // Use `security -i` (interactive command mode over stdin) with `-X <hex>`
    // instead of `add-generic-password -w`: `-w` prompts on /dev/tty when the
    // harness has a controlling terminal (e.g. dashboard launched from a
    // terminal), which hangs forever because stdin is a pipe. `security -i`
    // reads the command from the pipe, never prompts on /dev/tty, and keeps the
    // secret out of process argv (hex is sent over stdin).
    let hex: String = value
        .as_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let command = format!(
        "add-generic-password -a {env_key} -s {} -U -X {hex}\n",
        keychain_service()
    );
    let mut child = Command::new("/usr/bin/security")
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("start `security -i` for Keychain write: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(command.as_bytes())
            .map_err(|e| format!("write Keychain command: {e}"))?;
        let _ = stdin.flush();
        // Dropping stdin closes the pipe; security -i exits on EOF.
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("wait for Keychain write: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!(
            "macOS Keychain write failed{}; set HARNESS_SECRETS_BACKEND=file to use the 0600 user secrets file instead",
            if err.is_empty() {
                String::new()
            } else {
                format!(": {err}")
            }
        ));
    }
    Ok(())
}

fn keychain_remove(env_key: &str) -> Result<bool, String> {
    if keychain_get(env_key).is_none() {
        return Ok(false);
    }
    let out = Command::new("/usr/bin/security")
        .args([
            "delete-generic-password",
            "-a",
            env_key,
            "-s",
            &keychain_service(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| format!("start `security` for Keychain delete: {e}"))?;
    Ok(out.status.success())
}

fn load_file() -> SecretFile {
    fs::read_to_string(secrets_path())
        .ok()
        .and_then(|t| serde_json::from_str::<SecretFile>(&t).ok())
        .unwrap_or_default()
}

fn save_file(file: &SecretFile) -> Result<(), String> {
    let home = harness_home();
    fs::create_dir_all(&home).map_err(|e| format!("create {}: {e}", home.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&home, fs::Permissions::from_mode(0o700));
    }
    let text = serde_json::to_string_pretty(file).map_err(|e| e.to_string())?;
    let path = secrets_path();
    write_atomic(&path, format!("{text}\n").as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Stored key for an env-var name (e.g. `XAI_API_KEY`), if any.
pub fn stored_key(env_key: &str) -> Option<String> {
    match backend() {
        Backend::Keychain => keychain_get(env_key).filter(|v| !v.trim().is_empty()),
        Backend::File => load_file()
            .keys
            .get(env_key)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty()),
    }
}

/// Process env var first, then user secret store. Only `*_API_KEY` names
/// consult the secret store so non-secret settings never read it.
pub fn env_or_stored(key: &str) -> Option<String> {
    if let Ok(v) = std::env::var(key) {
        let v = v.trim().to_string();
        if !v.is_empty() {
            return Some(v);
        }
    }
    if key.ends_with("_API_KEY") || key == "HARNESS_API_KEY" {
        return stored_key(key);
    }
    None
}

pub fn source(env_key: &str) -> &'static str {
    let env_set = std::env::var(env_key)
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false);
    if env_set {
        "env"
    } else if stored_key(env_key).is_some() {
        "stored"
    } else {
        "none"
    }
}

pub fn is_set(env_key: &str) -> bool {
    source(env_key) != "none"
}

/// Store/update a key for an env-var name. Refuses empty values and control
/// characters; trims surrounding whitespace. Returns nothing secret.
pub fn set_stored_key(env_key: &str, value: &str) -> Result<(), String> {
    let key = value.trim();
    if key.is_empty() {
        return Err("API key cannot be empty".to_string());
    }
    if key.contains('\n') || key.contains('\r') || key.contains('\0') {
        return Err("API key must be a single line without control characters".to_string());
    }
    match backend() {
        Backend::Keychain => keychain_set(env_key, key),
        Backend::File => {
            let mut file = load_file();
            file.keys.insert(env_key.to_string(), key.to_string());
            save_file(&file)
        }
    }
}

pub fn remove_stored_key(env_key: &str) -> Result<bool, String> {
    match backend() {
        Backend::Keychain => keychain_remove(env_key),
        Backend::File => {
            let mut file = load_file();
            let removed = file.keys.remove(env_key).is_some();
            if removed {
                save_file(&file)?;
            }
            Ok(removed)
        }
    }
}

/// List stored env-var names (never values). Keychain entries are tracked by
/// probing the known provider key names passed by the caller instead.
pub fn stored_env_keys() -> Vec<String> {
    match backend() {
        Backend::File => load_file().keys.keys().cloned().collect(),
        Backend::Keychain => crate::exec::SECRET_ENV_VARS
            .iter()
            .filter(|k| keychain_get(k).is_some())
            .map(|k| (*k).to_string())
            .collect(),
    }
}
