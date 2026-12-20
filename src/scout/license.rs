//! License gate: verified only against the actual LICENSE file text and a
//! code fingerprint for the claimed SPDX identifier. Model output never
//! influences license/eligibility fields.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::mind::parse_iso_secs;
use crate::scout::net::{ScoutNet, scout_get};
use crate::scout::sources::percent_encode;
use crate::util::utc_now_iso;

pub const LICENSE_TEXT_CAP: usize = 64 * 1024;
pub const EIGHTEEN_MONTHS_SECS: u64 = 18 * 30 * 86_400;
pub const LICENSE_SOURCES: &[&str] = &["license_file", "api_spdx", "declared", "none"];

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct LicenseGate {
    #[serde(default)]
    pub spdx: Option<String>,
    pub license_source: String,
    pub license_verified: bool,
    pub build_eligible: bool,
}

fn normalize_text(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// Verify a claimed SPDX id against the actual license file text fingerprint.
pub fn license_text_matches(spdx: &str, text: &str) -> bool {
    let t = normalize_text(text);
    match spdx.trim().to_ascii_lowercase().as_str() {
        "mit" => {
            t.contains("permission is hereby granted, free of charge")
                && t.contains("the software is provided \"as is\"")
        }
        "apache-2.0" => {
            t.contains("apache license")
                && t.contains("version 2.0")
                && t.contains("terms and conditions for use, reproduction, and distribution")
        }
        "bsd-2-clause" => {
            t.contains("redistribution and use in source and binary forms")
                && !t.contains("neither the name of")
        }
        "bsd-3-clause" => {
            t.contains("redistribution and use in source and binary forms")
                && t.contains("neither the name of")
        }
        _ => false,
    }
}

/// Local base64 decoder (standard alphabet, whitespace ignored) capped at 64 KB.
pub fn decode_base64_capped(input: &str) -> Result<String, String> {
    let mut cleaned: Vec<u8> = Vec::new();
    for b in input.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            break;
        }
        if !(b.is_ascii_alphanumeric() || b == b'+' || b == b'/') {
            return Err(format!("invalid base64 character: {:?}", b as char));
        }
        cleaned.push(b);
    }
    let mut out: Vec<u8> = Vec::new();
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for b in cleaned {
        let val = match b {
            b'A'..=b'Z' => (b - b'A') as u32,
            b'a'..=b'z' => (b - b'a' + 26) as u32,
            b'0'..=b'9' => (b - b'0' + 52) as u32,
            b'+' => 62,
            b'/' => 63,
            _ => return Err("invalid base64".into()),
        };
        buf = (buf << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            let byte = ((buf >> bits) & 0xFF) as u8;
            if out.len() >= LICENSE_TEXT_CAP {
                break;
            }
            out.push(byte);
        }
    }
    Ok(String::from_utf8_lossy(&out).to_string())
}

pub fn within_18_months(last_activity: &str, now_secs: u64) -> bool {
    let Some(last) = parse_iso_secs(last_activity) else {
        return false;
    };
    now_secs.saturating_sub(last) <= EIGHTEEN_MONTHS_SECS
}

/// Evaluate a license gate from code-verified structured inputs.
pub fn evaluate_license_gate(
    spdx: Option<&str>,
    license_text: Option<&str>,
    allowlist: &[String],
    license_file_present: bool,
    archived: bool,
    last_activity: &str,
    now_secs: u64,
) -> LicenseGate {
    let spdx_clean = spdx
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("noassertion"))
        .map(|s| s.to_string());
    if license_file_present {
        let matched = match (&spdx_clean, license_text) {
            (Some(id), Some(text)) => {
                allowlist.iter().any(|a| a.eq_ignore_ascii_case(id))
                    && license_text_matches(id, text)
            }
            _ => false,
        };
        let eligible = matched && !archived && within_18_months(last_activity, now_secs);
        LicenseGate {
            spdx: spdx_clean,
            license_source: "license_file".into(),
            license_verified: matched,
            build_eligible: eligible,
        }
    } else {
        let source = if spdx_clean.is_some() {
            "declared"
        } else {
            "none"
        };
        LicenseGate {
            spdx: spdx_clean,
            license_source: source.into(),
            license_verified: false,
            build_eligible: false,
        }
    }
}

/// Result for non-GitHub candidates or repos without any license file: stored
/// as knowledge only, never build-eligible.
pub fn declared_or_none(declared: Option<&str>) -> LicenseGate {
    let spdx = declared
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("noassertion"))
        .map(|s| s.to_string());
    LicenseGate {
        license_source: if spdx.is_some() { "declared" } else { "none" }.into(),
        spdx,
        license_verified: false,
        build_eligible: false,
    }
}

pub fn github_owner_repo(url_or_full_name: &str) -> Option<(String, String)> {
    let raw = url_or_full_name.trim().trim_end_matches('/');
    let path = if raw.contains("://") {
        let (_, host) = crate::scout::net::parse_url_scheme_host(raw)?;
        if host != "github.com" {
            return None;
        }
        raw.splitn(4, '/').nth(3)?.to_string()
    } else if raw.contains('/') && !raw.contains(char::is_whitespace) {
        raw.to_string()
    } else {
        return None;
    };
    let mut parts = path.split('/').filter(|p| !p.is_empty());
    let owner = parts.next()?.to_string();
    let repo = parts.next()?.trim_end_matches(".git").to_string();
    if owner.is_empty() || repo.is_empty() {
        return None;
    }
    Some((owner, repo))
}

pub fn parse_license_api_body(
    body: &str,
    declared: Option<&str>,
    archived: bool,
    last_activity: &str,
    allowlist: &[String],
    now_secs: u64,
) -> Result<(LicenseGate, Option<String>), String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("github license JSON: {e}"))?;
    let spdx = v
        .get("license")
        .and_then(|l| l.get("spdx_id"))
        .and_then(|s| s.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("noassertion"))
        .map(|s| s.to_string());
    let content = v
        .get("content")
        .and_then(|c| c.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(b64) = content {
        let text = decode_base64_capped(b64)?;
        let gate = evaluate_license_gate(
            spdx.as_deref().or(declared),
            Some(&text),
            allowlist,
            true,
            archived,
            last_activity,
            now_secs,
        );
        return Ok((gate, None));
    }
    let download_url = v
        .get("download_url")
        .and_then(|d| d.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    if download_url.is_some() && spdx.is_some() {
        // Caller may fetch download_url and decode plain text.
        let gate = evaluate_license_gate(
            spdx.as_deref().or(declared),
            None,
            allowlist,
            false,
            archived,
            last_activity,
            now_secs,
        );
        return Ok((gate, download_url));
    }
    // License API had spdx metadata but no file body: never verified.
    let source_spdx = spdx.as_deref().or(declared);
    let gate = if spdx.is_some() && declared.is_none() {
        LicenseGate {
            spdx: source_spdx.map(|s| s.to_string()),
            license_source: "api_spdx".into(),
            license_verified: false,
            build_eligible: false,
        }
    } else {
        declared_or_none(source_spdx)
    };
    Ok((gate, None))
}

/// Fetch the GitHub license endpoint for `<owner>/<repo>`, verify the actual
/// LICENSE text in code, and evaluate build eligibility.
pub fn check_github_candidate(
    owner: &str,
    repo: &str,
    declared: Option<&str>,
    archived: bool,
    last_activity: &str,
    allowlist: &[String],
    net: &ScoutNet,
) -> Result<LicenseGate, String> {
    let url = net.source_url(
        "github",
        &format!(
            "repos/{}/{}/license",
            percent_encode(owner),
            percent_encode(repo)
        ),
    );
    let now_iso = utc_now_iso();
    let now_secs = parse_iso_secs(&now_iso).unwrap_or(0);
    let res = match scout_get(&url, net) {
        Ok(r) => r,
        Err(e) if e.contains("HTTP 404") => {
            return Ok(declared_or_none(declared));
        }
        Err(e) => return Err(e),
    };
    let (mut gate, download_url) = parse_license_api_body(
        &res.body,
        declared,
        archived,
        last_activity,
        allowlist,
        now_secs,
    )?;
    if !gate.license_verified && gate.license_source != "license_file" {
        if let Some(download) = download_url {
            let raw = scout_get(&download, net)?;
            let text: String = raw.body.chars().take(LICENSE_TEXT_CAP).collect();
            gate = evaluate_license_gate(
                gate.spdx.as_deref().or(declared),
                Some(&text),
                allowlist,
                true,
                archived,
                last_activity,
                now_secs,
            );
        }
    }
    if let Some(spdx) = gate.spdx.clone() {
        if !allowlist.iter().any(|a| a.eq_ignore_ascii_case(&spdx)) {
            gate.license_verified = false;
            gate.build_eligible = false;
        }
    }
    Ok(gate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fixture(name: &str) -> String {
        let p: PathBuf = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/scout")
            .join(name);
        std::fs::read_to_string(p).unwrap()
    }

    fn allowlist() -> Vec<String> {
        ["MIT", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    }

    // 2026-12-20T00:00:00Z
    fn now() -> u64 {
        parse_iso_secs("2026-12-20T00:00:00Z").unwrap()
    }

    #[test]
    fn license_fingerprints_verify_real_texts() {
        let allow = allowlist();
        let mit = evaluate_license_gate(
            Some("MIT"),
            Some(&fixture("licenses/MIT.txt")),
            &allow,
            true,
            false,
            "2026-11-01T00:00:00Z",
            now(),
        );
        assert!(mit.license_verified);
        assert!(mit.build_eligible);
        assert_eq!(mit.license_source, "license_file");
        assert_eq!(mit.spdx.as_deref(), Some("MIT"));

        let apache = evaluate_license_gate(
            Some("Apache-2.0"),
            Some(&fixture("licenses/Apache-2.0.txt")),
            &allow,
            true,
            false,
            "2026-11-01T00:00:00Z",
            now(),
        );
        assert!(apache.license_verified && apache.build_eligible);

        let bsd3 = evaluate_license_gate(
            Some("BSD-3-Clause"),
            Some(&fixture("licenses/BSD-3-Clause.txt")),
            &allow,
            true,
            false,
            "2026-11-01T00:00:00Z",
            now(),
        );
        assert!(bsd3.license_verified && bsd3.build_eligible);

        // BSD-3 text doesn't pass a BSD-2 claim (3rd clause present), and vice versa.
        let bsd2_with_3_text = evaluate_license_gate(
            Some("BSD-2-Clause"),
            Some(&fixture("licenses/BSD-3-Clause.txt")),
            &allow,
            true,
            false,
            "2026-11-01T00:00:00Z",
            now(),
        );
        assert!(!bsd2_with_3_text.license_verified);
        assert!(!bsd2_with_3_text.build_eligible);
    }

    #[test]
    fn gpl_text_and_mit_claim_with_gpl_body_are_not_eligible() {
        let allow = allowlist();
        let gpl = evaluate_license_gate(
            Some("GPL-3.0"),
            Some(&fixture("licenses/GPL-3.0.txt")),
            &allow,
            true,
            false,
            "2026-11-01T00:00:00Z",
            now(),
        );
        assert_eq!(gpl.license_source, "license_file");
        assert!(!gpl.license_verified);
        assert!(!gpl.build_eligible);

        let lying = evaluate_license_gate(
            Some("MIT"),
            Some(&fixture("licenses/GPL-3.0.txt")),
            &allow,
            true,
            false,
            "2026-11-01T00:00:00Z",
            now(),
        );
        assert!(!lying.license_verified);
        assert!(!lying.build_eligible);
    }

    #[test]
    fn archived_or_stale_or_unlisted_repo_is_not_build_eligible() {
        let allow = allowlist();
        let mit_text = fixture("licenses/MIT.txt");
        let archived = evaluate_license_gate(
            Some("MIT"),
            Some(&mit_text),
            &allow,
            true,
            true,
            "2026-11-01T00:00:00Z",
            now(),
        );
        assert!(archived.license_verified);
        assert!(!archived.build_eligible);

        let stale = evaluate_license_gate(
            Some("MIT"),
            Some(&mit_text),
            &allow,
            true,
            false,
            "2024-01-01T00:00:00Z",
            now(),
        );
        assert!(stale.license_verified);
        assert!(!stale.build_eligible);

        let unlisted_allow = vec!["Apache-2.0".to_string()];
        let unlisted = evaluate_license_gate(
            Some("MIT"),
            Some(&mit_text),
            &unlisted_allow,
            true,
            false,
            "2026-11-01T00:00:00Z",
            now(),
        );
        assert!(!unlisted.license_verified);
        assert!(!unlisted.build_eligible);
    }

    #[test]
    fn no_license_file_is_declared_or_none_not_verified() {
        let d = declared_or_none(Some("MIT"));
        assert_eq!(d.license_source, "declared");
        assert!(!d.license_verified && !d.build_eligible);
        let n = declared_or_none(None);
        assert_eq!(n.license_source, "none");
        assert!(!n.license_verified && !n.build_eligible);
        // README claiming MIT with no LICENSE file still cannot verify.
        let gate = parse_license_api_body(
            r#"{"license":{"spdx_id":"MIT"},"content":""}"#,
            None,
            false,
            "2026-11-01T00:00:00Z",
            &allowlist(),
            now(),
        )
        .unwrap()
        .0;
        assert_eq!(gate.license_source, "api_spdx");
        assert!(!gate.license_verified && !gate.build_eligible);
    }

    #[test]
    fn base64_decoder_handles_fixture_content_and_caps() {
        let body = fixture("github_license.json");
        let (gate, download) = parse_license_api_body(
            &body,
            None,
            false,
            "2026-11-01T00:00:00Z",
            &allowlist(),
            now(),
        )
        .unwrap();
        assert!(download.is_none());
        assert_eq!(gate.license_source, "license_file");
        assert!(gate.license_verified && gate.build_eligible);
        let text = decode_base64_capped("aGVsbG8gd29ybGQ=").unwrap();
        assert_eq!(text, "hello world");
        assert!(decode_base64_capped("!!!notbase64").is_err());
        let big = decode_base64_capped(&"A".repeat(100_000)).unwrap();
        assert!(big.len() <= LICENSE_TEXT_CAP);
    }

    #[test]
    fn github_owner_repo_parses_urls_and_full_names() {
        assert_eq!(
            github_owner_repo("https://github.com/Acme/PDF-Reader.git"),
            Some(("Acme".to_string(), "PDF-Reader".to_string()))
        );
        assert_eq!(
            github_owner_repo("Acme/PDF-Reader"),
            Some(("Acme".to_string(), "PDF-Reader".to_string()))
        );
        assert!(github_owner_repo("https://example.com/Acme/PDF-Reader").is_none());
    }
}
