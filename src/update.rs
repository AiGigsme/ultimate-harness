//! Update checking and binary self-update from GitHub releases.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::http;
use crate::util::truncate_chars;

pub const DEFAULT_REPO: &str = "AiGigsme/ultimate-harness";

pub fn update_repo() -> String {
    std::env::var("HARNESS_UPDATE_REPO")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_REPO.to_string())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AssetInfo {
    pub name: String,
    pub url: String,
    pub size: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReleaseInfo {
    pub repo: String,
    pub tag: String,
    pub version: String,
    pub html_url: String,
    pub notes: String,
    pub assets: Vec<AssetInfo>,
    pub update_available: bool,
}

pub fn parse_version(v: &str) -> (Vec<u64>, Option<String>) {
    let v = v.trim().trim_start_matches(['v', 'V']);
    let (core, pre) = match v.split_once('-') {
        Some((c, p)) => (c, Some(p.to_string())),
        None => (v, None),
    };
    let nums = core
        .split('.')
        .map(|p| {
            let digits: String = p.chars().take_while(|c| c.is_ascii_digit()).collect();
            digits.parse::<u64>().unwrap_or(0)
        })
        .collect();
    (nums, pre)
}

/// Compare semantic-ish versions ("v1.2.3", "1.2.3-beta"). Numeric cores are
/// compared field by field; a release beats a pre-release of the same core.
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let (na, pa) = parse_version(a);
    let (nb, pb) = parse_version(b);
    let len = na.len().max(nb.len());
    for i in 0..len {
        let x = na.get(i).copied().unwrap_or(0);
        let y = nb.get(i).copied().unwrap_or(0);
        match x.cmp(&y) {
            Ordering::Equal => continue,
            other => return other,
        }
    }
    match (pa, pb) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(x), Some(y)) => x.cmp(&y),
    }
}

pub fn parse_release(repo: &str, json: &Value, current: &str) -> Result<ReleaseInfo, String> {
    let tag = json
        .get("tag_name")
        .and_then(|t| t.as_str())
        .ok_or_else(|| "release JSON has no tag_name".to_string())?
        .to_string();
    let version = tag.trim_start_matches(['v', 'V']).to_string();
    let html_url = json
        .get("html_url")
        .and_then(|u| u.as_str())
        .unwrap_or("")
        .to_string();
    let notes = json
        .get("body")
        .and_then(|b| b.as_str())
        .unwrap_or("")
        .to_string();
    let assets = json
        .get("assets")
        .and_then(|a| a.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|a| {
                    Some(AssetInfo {
                        name: a.get("name")?.as_str()?.to_string(),
                        url: a.get("browser_download_url")?.as_str()?.to_string(),
                        size: a.get("size").and_then(|s| s.as_u64()).unwrap_or(0),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let update_available = compare_versions(&version, current) == Ordering::Greater;
    Ok(ReleaseInfo {
        repo: repo.to_string(),
        tag,
        version,
        html_url,
        notes,
        assets,
        update_available,
    })
}

pub fn check_latest(current: &str, repo: &str) -> Result<ReleaseInfo, String> {
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let headers = vec![
        (
            "User-Agent".to_string(),
            format!("ultimate-harness/{current}"),
        ),
        (
            "Accept".to_string(),
            "application/vnd.github+json".to_string(),
        ),
    ];
    let resp = http::get_json(&url, &headers, Duration::from_secs(15))
        .map_err(|e| format!("update check failed: {e}"))?;
    if resp.status == 404 {
        return Err(format!(
            "No published GitHub release found for `{repo}` (repository missing, private, or not released yet). Set HARNESS_UPDATE_REPO=owner/repo after publishing."
        ));
    }
    if !(200..300).contains(&resp.status) {
        return Err(format!(
            "GitHub API returned HTTP {}: {}",
            resp.status,
            truncate_chars(resp.body.trim(), 300)
        ));
    }
    let json: Value =
        serde_json::from_str(&resp.body).map_err(|e| format!("invalid release JSON: {e}"))?;
    parse_release(repo, &json, current)
}

pub fn select_asset<'a>(assets: &'a [AssetInfo], os: &str, arch: &str) -> Option<&'a AssetInfo> {
    let os = os.to_ascii_lowercase();
    let arch = arch.to_ascii_lowercase();
    let os_keys: &[&str] = match os.as_str() {
        "macos" | "darwin" | "osx" => &["macos", "darwin", "apple", "osx"],
        "linux" => &["linux"],
        "windows" | "win" => &["windows", "win"],
        _ => &[os.as_str()],
    };
    let arch_keys: &[&str] = match arch.as_str() {
        "aarch64" | "arm64" => &["aarch64", "arm64"],
        "x86_64" | "amd64" => &["x86_64", "amd64", "x64"],
        other => &[other],
    };
    assets.iter().find(|a| {
        let n = a.name.to_ascii_lowercase();
        let checksum_like = n.contains("sha256")
            || n.contains("checksum")
            || n.ends_with(".sig")
            || n.ends_with(".txt");
        !checksum_like
            && os_keys.iter().any(|k| n.contains(k))
            && arch_keys.iter().any(|k| n.contains(k))
    })
}

fn checksum_asset(assets: &[AssetInfo]) -> Option<&AssetInfo> {
    assets.iter().find(|a| {
        let n = a.name.to_ascii_lowercase();
        n.contains("sha256") || n.contains("checksum")
    })
}

fn download(url: &str, dest: &Path) -> Result<(), String> {
    let out = Command::new("curl")
        .args(["-fsSL", "--max-time", "300", "-o"])
        .arg(dest)
        .arg(url)
        .output()
        .map_err(|e| format!("spawn curl: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "download failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String, String> {
    for (prog, args) in [("shasum", vec!["-a", "256"]), ("sha256sum", vec![])] {
        let out = Command::new(prog).args(&args).arg(path).output();
        if let Ok(o) = out {
            if o.status.success() {
                let s = String::from_utf8_lossy(&o.stdout);
                if let Some(hash) = s.split_whitespace().next() {
                    if hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
                        return Ok(hash.to_ascii_lowercase());
                    }
                }
            }
        }
    }
    Err("cannot compute SHA-256 (need shasum or sha256sum in PATH)".to_string())
}

fn find_hash_for_asset(checksums: &str, asset_name: &str) -> Option<String> {
    for line in checksums.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 2 {
            let hash = parts[0].trim_start_matches('*');
            let name = parts.last().copied().unwrap_or("").trim_start_matches('*');
            if hash.len() == 64 && name.ends_with(asset_name) {
                return Some(hash.to_ascii_lowercase());
            }
        }
    }
    None
}

/// Download, checksum-verify, and atomically replace the current executable.
pub fn apply_update(repo: &str, current: &str, exe: &Path, force: bool) -> Result<String, String> {
    let info = check_latest(current, repo)?;
    if !info.update_available && !force {
        return Ok(format!(
            "Already up to date: v{current} (latest release tag {}).",
            info.tag
        ));
    }
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;
    let asset = select_asset(&info.assets, os, arch).ok_or_else(|| {
        format!(
            "No release asset matches {os}/{arch} in {} (assets: {}). Build from source or publish matching assets.",
            info.tag,
            if info.assets.is_empty() { "none".to_string() } else { info.assets.iter().map(|a| a.name.clone()).collect::<Vec<_>>().join(", ") }
        )
    })?;
    let exe = fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    let dir = exe.parent().unwrap_or_else(|| Path::new("."));
    let tmp: PathBuf = dir.join(format!(".uh-update-{}", std::process::id()));
    let _ = fs::remove_file(&tmp);
    download(&asset.url, &tmp)?;

    // Verify checksum when a checksum asset exists. Without one, require --force.
    let mut verified = false;
    if let Some(sum_asset) = checksum_asset(&info.assets) {
        let headers = vec![(
            "User-Agent".to_string(),
            format!("ultimate-harness/{current}"),
        )];
        let resp = http::get_json(&sum_asset.url, &headers, Duration::from_secs(30))
            .map_err(|e| format!("download checksum asset: {e}"))?;
        if (200..300).contains(&resp.status) {
            if let Some(expected) = find_hash_for_asset(&resp.body, &asset.name) {
                let actual = sha256_file(&tmp)?;
                if actual != expected {
                    let _ = fs::remove_file(&tmp);
                    return Err(format!(
                        "checksum mismatch for {}: expected {expected}, got {actual}; update aborted",
                        asset.name
                    ));
                }
                verified = true;
            }
        }
    }
    if !verified && !force {
        let _ = fs::remove_file(&tmp);
        return Err(format!(
            "Release {} has no usable SHA-256 checksum for {}; re-run with --force to install unverified, or verify manually: {}",
            info.tag, asset.name, asset.url
        ));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755));
    }
    let backup = dir.join(format!(".uh-old-{}", std::process::id()));
    fs::rename(&exe, &backup).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("cannot move current executable aside: {e}")
    })?;
    if let Err(e) = fs::rename(&tmp, &exe) {
        let _ = fs::rename(&backup, &exe);
        let _ = fs::remove_file(&tmp);
        return Err(format!("cannot install new executable: {e}"));
    }
    let _ = fs::remove_file(&backup);
    Ok(format!(
        "Updated {} from v{current} to {}{}",
        exe.display(),
        info.tag,
        if verified {
            " (SHA-256 verified)"
        } else {
            " (unverified: --force)"
        }
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn version_comparison_handles_prefixes_and_prereleases() {
        assert_eq!(compare_versions("0.1.0", "0.1.0"), Ordering::Equal);
        assert_eq!(compare_versions("v0.2.0", "0.1.9"), Ordering::Greater);
        assert_eq!(compare_versions("0.10.0", "0.9.9"), Ordering::Greater);
        assert_eq!(compare_versions("1.0.0", "1.0.0-beta"), Ordering::Greater);
        assert_eq!(
            compare_versions("1.0.0-beta", "1.0.0-alpha"),
            Ordering::Greater
        );
        assert_eq!(compare_versions("v1.2", "1.2.0"), Ordering::Equal);
    }

    #[test]
    fn release_parsing_detects_updates() {
        let json = json!({
            "tag_name": "v0.2.0",
            "html_url": "https://example.test/release",
            "body": "notes here",
            "assets": [
                {"name": "uh-macos-aarch64", "browser_download_url": "https://example.test/uh-macos-aarch64", "size": 10},
                {"name": "SHA256SUMS", "browser_download_url": "https://example.test/SHA256SUMS", "size": 5}
            ]
        });
        let rel = parse_release("owner/repo", &json, "0.1.0").unwrap();
        assert!(rel.update_available);
        assert_eq!(rel.version, "0.2.0");
        assert_eq!(rel.assets.len(), 2);
        let same = parse_release("owner/repo", &json, "0.2.0").unwrap();
        assert!(!same.update_available);
        assert!(parse_release("owner/repo", &json!({}), "0.1.0").is_err());
    }

    #[test]
    fn asset_selection_matches_platform_and_skips_checksums() {
        let assets = vec![
            AssetInfo {
                name: "SHA256SUMS".into(),
                url: "u".into(),
                size: 1,
            },
            AssetInfo {
                name: "uh-macos-aarch64".into(),
                url: "u1".into(),
                size: 1,
            },
            AssetInfo {
                name: "uh-macos-x86_64".into(),
                url: "u2".into(),
                size: 1,
            },
            AssetInfo {
                name: "uh-linux-x86_64".into(),
                url: "u3".into(),
                size: 1,
            },
            AssetInfo {
                name: "uh-windows-x86_64.exe".into(),
                url: "u4".into(),
                size: 1,
            },
        ];
        assert_eq!(
            select_asset(&assets, "macos", "aarch64").unwrap().name,
            "uh-macos-aarch64"
        );
        assert_eq!(
            select_asset(&assets, "macos", "x86_64").unwrap().name,
            "uh-macos-x86_64"
        );
        assert_eq!(
            select_asset(&assets, "linux", "x86_64").unwrap().name,
            "uh-linux-x86_64"
        );
        assert_eq!(
            select_asset(&assets, "windows", "x86_64").unwrap().name,
            "uh-windows-x86_64.exe"
        );
        assert!(select_asset(&assets, "linux", "aarch64").is_none());
    }

    #[test]
    fn checksum_line_matching() {
        let sums = format!(
            "{}  uh-macos-aarch64\n{}  uh-linux-x86_64\n",
            "a".repeat(64),
            "b".repeat(64)
        );
        assert_eq!(
            find_hash_for_asset(&sums, "uh-macos-aarch64").unwrap(),
            "a".repeat(64)
        );
        assert!(find_hash_for_asset(&sums, "uh-windows-x86_64.exe").is_none());
    }
}
