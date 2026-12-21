//! Sites: hosted MCP servers that UH signs in to once (OAuth 2.1 or a token)
//! and whose tools agents and Constructor workers can then call.
//!
//! Ported from MCPrs (AiGigsme/mcprs, MIT): discovery via the protected
//! resource metadata, dynamic client registration, PKCE with a loopback
//! callback, refresh tokens, and a Streamable-HTTP MCP session (one
//! `initialize`, `Mcp-Session-Id` kept, JSON or SSE replies).
//!
//! Site definitions live in `$HARNESS_HOME/sites.json` (user-level, never in a
//! project, so a repository cannot add or redirect connections). Tokens live
//! in UH's secret store (macOS Keychain or the 0600 secrets file) and are
//! never printed or written to sites.json.

use crate::http;
use crate::util::{truncate_chars, unix_secs, utc_now_iso};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

const MCP_PROTOCOL: &str = "2025-03-26";
const LOGIN_TIMEOUT_SECS: u64 = 300;

/// A one-click hosted MCP site.
#[derive(Clone, Debug, Serialize)]
pub struct Preset {
    pub id: &'static str,
    pub name: &'static str,
    pub url: &'static str,
    pub auth: &'static str,
    pub docs_url: &'static str,
    pub notes: &'static str,
}

pub const PRESETS: &[Preset] = &[
    Preset {
        id: "suno",
        name: "Suno",
        url: "https://api.suno.com/mcp",
        auth: "oauth",
        docs_url: "https://docs.suno.com",
        notes: "Official Suno MCP. Sign in with your Suno account; song creation spends credits.",
    },
    Preset {
        id: "github",
        name: "GitHub",
        url: "https://api.githubcopilot.com/mcp/",
        auth: "oauth",
        docs_url: "https://github.com/github/github-mcp-server",
        notes: "GitHub's official remote MCP server (OAuth, no PAT needed).",
    },
    Preset {
        id: "notion",
        name: "Notion",
        url: "https://mcp.notion.com/mcp",
        auth: "oauth",
        docs_url: "https://developers.notion.com/guides/mcp/get-started-with-mcp",
        notes: "Notion's official hosted MCP; respects your workspace permissions.",
    },
    Preset {
        id: "replit",
        name: "Replit",
        url: "https://mcp.replit.com/server/mcp",
        auth: "oauth",
        docs_url: "https://docs.replit.com/platforms/mcp-server",
        notes: "Official Replit MCP. Sign in with your Replit account.",
    },
    Preset {
        id: "figma",
        name: "Figma",
        url: "https://mcp.figma.com/mcp",
        auth: "oauth",
        docs_url: "https://developers.figma.com/docs/figma-mcp-server/remote-server-installation",
        notes: "Figma's official remote MCP.",
    },
    Preset {
        id: "meta-ads",
        name: "Meta Ads (Facebook/Instagram ads)",
        url: "https://mcp.facebook.com/ads",
        auth: "oauth",
        docs_url: "https://developers.facebook.com/documentation/mcp",
        notes: "Meta's official MCP covers Ads/DevTools/WhatsApp, not Page posting.",
    },
    Preset {
        id: "tiktok",
        name: "TikTok (organic social)",
        url: "https://business-api.tiktok.com/open_mcp/tt-ads-mcp-organic-social",
        auth: "oauth",
        docs_url: "https://business-api.tiktok.com/portal/docs/tiktok-social-mcp-server/v1.3",
        notes: "TikTok's official social MCP.",
    },
];

pub fn find_preset(id: &str) -> Option<&'static Preset> {
    let id = id.trim().to_ascii_lowercase();
    PRESETS.iter().find(|p| p.id == id)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct SiteTool {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub input_schema: Value,
    #[serde(default)]
    pub read_only: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Site {
    pub name: String,
    pub url: String,
    /// "oauth" | "token" | "none"
    #[serde(default = "default_auth")]
    pub auth: String,
    /// For auth=token: env var or stored key name holding the bearer token.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub token_env: String,
    /// Fixed OAuth client id for servers without dynamic registration.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub client_id: String,
    /// Agent access to this site's tools: "off" | "ask" | "auto".
    #[serde(default = "default_access")]
    pub access: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub preset: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub docs_url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notes: String,
    #[serde(default)]
    pub tools: Vec<SiteTool>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tools_fetched_at: String,
    #[serde(default)]
    pub added_at: String,
}

fn default_auth() -> String {
    "oauth".to_string()
}
fn default_access() -> String {
    "ask".to_string()
}

#[derive(Default, Serialize, Deserialize)]
struct SitesFile {
    #[serde(default)]
    sites: Vec<Site>,
}

pub fn sites_path(home: &Path) -> PathBuf {
    home.join("sites.json")
}

pub fn load_sites_at(home: &Path) -> Vec<Site> {
    std::fs::read_to_string(sites_path(home))
        .ok()
        .and_then(|t| serde_json::from_str::<SitesFile>(&t).ok())
        .map(|f| f.sites)
        .unwrap_or_default()
}

fn save_sites_at(home: &Path, sites: &[Site]) -> Result<(), String> {
    std::fs::create_dir_all(home).map_err(|e| format!("create {}: {e}", home.display()))?;
    let text = serde_json::to_string_pretty(&SitesFile {
        sites: sites.to_vec(),
    })
    .map_err(|e| e.to_string())?;
    let path = sites_path(home);
    std::fs::write(&path, format!("{text}\n")).map_err(|e| format!("write sites.json: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

pub fn get_site(home: &Path, name: &str) -> Result<Site, String> {
    load_sites_at(home)
        .into_iter()
        .find(|s| s.name == name)
        .ok_or_else(|| format!("no site named `{name}` (add it first)"))
}

fn update_site(home: &Path, name: &str, f: impl FnOnce(&mut Site)) -> Result<Site, String> {
    let mut sites = load_sites_at(home);
    let s = sites
        .iter_mut()
        .find(|s| s.name == name)
        .ok_or_else(|| format!("no site named `{name}`"))?;
    f(s);
    let out = s.clone();
    save_sites_at(home, &sites)?;
    Ok(out)
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// https only, except plain http to this machine (local servers and tests).
pub fn check_url(url: &str) -> Result<(), String> {
    let u = url.trim();
    if u.starts_with("https://") {
        return Ok(());
    }
    if let Some(rest) = u.strip_prefix("http://") {
        let host = rest.split(['/', ':']).next().unwrap_or("");
        if matches!(host, "127.0.0.1" | "localhost" | "[::1]") {
            return Ok(());
        }
    }
    Err(format!(
        "site URL must be https:// (plain http is only allowed for localhost): {u}"
    ))
}

pub fn add_site(
    home: &Path,
    name: &str,
    url: &str,
    auth: &str,
    preset: Option<&Preset>,
) -> Result<Site, String> {
    let name = name.trim().to_ascii_lowercase();
    if !valid_name(&name) {
        return Err("site name must be 1-32 chars of a-z, 0-9, - or _".to_string());
    }
    check_url(url)?;
    let auth = match auth.trim() {
        "" | "oauth" => "oauth",
        "token" => "token",
        "none" => "none",
        other => return Err(format!("auth must be oauth, token or none (got `{other}`)")),
    };
    let mut sites = load_sites_at(home);
    if sites.iter().any(|s| s.name == name) {
        return Err(format!("a site named `{name}` already exists"));
    }
    let site = Site {
        name: name.clone(),
        url: url.trim().to_string(),
        auth: auth.to_string(),
        access: default_access(),
        preset: preset.map(|p| p.id.to_string()).unwrap_or_default(),
        docs_url: preset.map(|p| p.docs_url.to_string()).unwrap_or_default(),
        notes: preset.map(|p| p.notes.to_string()).unwrap_or_default(),
        added_at: utc_now_iso(),
        ..Default::default()
    };
    sites.push(site.clone());
    save_sites_at(home, &sites)?;
    Ok(site)
}

pub fn add_preset(home: &Path, id: &str) -> Result<Site, String> {
    let p = find_preset(id).ok_or_else(|| {
        format!(
            "unknown preset `{id}` (known: {})",
            PRESETS.iter().map(|p| p.id).collect::<Vec<_>>().join(", ")
        )
    })?;
    add_site(home, p.id, p.url, p.auth, Some(p))
}

pub fn remove_site(home: &Path, name: &str) -> Result<(), String> {
    let mut sites = load_sites_at(home);
    let before = sites.len();
    sites.retain(|s| s.name != name);
    if sites.len() == before {
        return Err(format!("no site named `{name}`"));
    }
    save_sites_at(home, &sites)?;
    let _ = crate::credentials::remove_stored_key(&token_key(name));
    Ok(())
}

pub fn set_access(home: &Path, name: &str, access: &str) -> Result<Site, String> {
    let a = access.trim().to_ascii_lowercase();
    if !matches!(a.as_str(), "off" | "ask" | "auto") {
        return Err("access must be off, ask or auto".to_string());
    }
    update_site(home, name, |s| s.access = a)
}

pub fn set_client_id(home: &Path, name: &str, id: &str) -> Result<Site, String> {
    let id = id.trim().to_string();
    if id.len() > 200 || id.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("client id looks invalid".to_string());
    }
    update_site(home, name, |s| s.client_id = id)
}

pub fn set_token_env(home: &Path, name: &str, token_env: &str) -> Result<Site, String> {
    let t = token_env.trim().to_string();
    if !t.is_empty()
        && !t
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    {
        return Err("token env name must be UPPER_SNAKE_CASE".to_string());
    }
    update_site(home, name, |s| {
        s.token_env = t;
        s.auth = "token".to_string();
    })
}

// ---------------------------------------------------------------- tokens

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Tokens {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub expires_at: u64,
    #[serde(default)]
    pub token_endpoint: String,
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub resource: String,
}

pub fn token_key(name: &str) -> String {
    let up: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("UH_SITE_{up}_OAUTH")
}

fn load_tokens(name: &str) -> Option<Tokens> {
    crate::credentials::stored_key(&token_key(name))
        .and_then(|t| serde_json::from_str::<Tokens>(&t).ok())
        .filter(|t| !t.access_token.is_empty())
}

fn save_tokens(name: &str, t: &Tokens) -> Result<(), String> {
    let text = serde_json::to_string(t).map_err(|e| e.to_string())?;
    crate::credentials::set_stored_key(&token_key(name), &text)
}

/// Safe, human status of a site's credentials (never the token).
pub fn auth_status(site: &Site) -> String {
    match site.auth.as_str() {
        "none" => "no sign-in needed".to_string(),
        "token" => {
            if site.token_env.is_empty() {
                "token: set a token env name".to_string()
            } else if crate::credentials::env_or_stored(&site.token_env).is_some()
                || crate::credentials::stored_key(&site.token_env).is_some()
            {
                format!("token from {}", site.token_env)
            } else {
                format!("token missing ({} not set)", site.token_env)
            }
        }
        _ => match load_tokens(&site.name) {
            None => "not signed in".to_string(),
            Some(t) => {
                let left = t.expires_at as i64 - unix_secs() as i64;
                if left > 0 {
                    format!(
                        "signed in · token expires in {}m{}",
                        left / 60,
                        if t.refresh_token.is_some() {
                            " (auto-refresh)"
                        } else {
                            ""
                        }
                    )
                } else if t.refresh_token.is_some() {
                    "signed in · token expired, will refresh".to_string()
                } else {
                    "token expired · sign in again".to_string()
                }
            }
        },
    }
}

pub fn signed_in(site: &Site) -> bool {
    match site.auth.as_str() {
        "none" => true,
        "token" => {
            !site.token_env.is_empty()
                && (crate::credentials::env_or_stored(&site.token_env).is_some()
                    || crate::credentials::stored_key(&site.token_env).is_some())
        }
        _ => load_tokens(&site.name).is_some(),
    }
}

// ----------------------------------------------------------- oauth bits

fn rand_bytes(n: usize) -> Vec<u8> {
    let mut buf = vec![0u8; n];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        if f.read_exact(&mut buf).is_ok() {
            return buf;
        }
    }
    // Fallback: hash time + pid + counter (never the primary path on unix).
    let seed = format!(
        "{}:{}:{:?}",
        crate::util::unix_millis(),
        std::process::id(),
        std::thread::current().id()
    );
    let mut out = Vec::new();
    let mut i = 0u32;
    while out.len() < n {
        out.extend_from_slice(&Sha256::digest(format!("{seed}:{i}").as_bytes()));
        i += 1;
    }
    out.truncate(n);
    out
}

/// base64url without padding (RFC 4648 §5).
pub fn b64url(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(A[(n >> 18) as usize & 63] as char);
        out.push(A[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(A[(n >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(A[n as usize & 63] as char);
        }
    }
    out
}

pub fn pkce_pair() -> (String, String) {
    let verifier = b64url(&rand_bytes(32));
    let challenge = b64url(&Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}

pub fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                    out.push(v);
                    i += 2;
                } else {
                    out.push(b'%');
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn timeout() -> Duration {
    Duration::from_secs(60)
}

fn get_json(url: &str) -> Result<Value, String> {
    check_url(url)?;
    let r = http::request(
        "GET",
        url,
        &[("Accept".into(), "application/json".into())],
        None,
        timeout(),
    )?;
    if r.status >= 400 {
        return Err(format!("GET {url}: HTTP {}", r.status));
    }
    serde_json::from_str(&r.body).map_err(|e| format!("GET {url}: bad JSON ({e})"))
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Discovery {
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub registration_endpoint: Option<String>,
    pub scopes: String,
}

/// MCP URL -> (401) resource metadata -> authorization-server metadata.
pub fn discover(mcp_url: &str) -> Result<Discovery, String> {
    check_url(mcp_url)?;
    let probe = http::request(
        "POST",
        mcp_url,
        &[
            (
                "Accept".into(),
                "application/json, text/event-stream".into(),
            ),
            ("Content-Type".into(), "application/json".into()),
        ],
        Some(
            &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
                "protocolVersion": MCP_PROTOCOL, "capabilities": {},
                "clientInfo": {"name": "ultimate-harness", "version": env!("CARGO_PKG_VERSION")}}})
            .to_string(),
        ),
        timeout(),
    )?;
    let mut resource_meta: Option<String> = None;
    if let Some(h) = probe.header("www-authenticate") {
        for part in h.split(',') {
            let part = part.trim().trim_start_matches("Bearer").trim();
            if let Some(v) = part.strip_prefix("resource_metadata=") {
                resource_meta = Some(v.trim_matches('"').to_string());
            }
        }
    }
    let resource_meta = resource_meta.unwrap_or_else(|| {
        let after = mcp_url.split("://").nth(1).unwrap_or(mcp_url);
        let (host, path) = match after.split_once('/') {
            Some((h, p)) => (h, format!("/{p}")),
            None => (after, String::new()),
        };
        let scheme = mcp_url.split("://").next().unwrap_or("https");
        format!(
            "{scheme}://{host}/.well-known/oauth-protected-resource{}",
            path.trim_end_matches('/')
        )
    });
    let meta = get_json(&resource_meta)?;
    let auth_server = meta
        .get("authorization_servers")
        .and_then(|a| a.as_array())
        .and_then(|a| a.first())
        .and_then(|a| a.as_str())
        .ok_or("no authorization_servers in the site's resource metadata")?
        .trim_end_matches('/')
        .to_string();
    let as_meta = get_json(&format!(
        "{auth_server}/.well-known/oauth-authorization-server"
    ))
    .or_else(|_| get_json(&format!("{auth_server}/.well-known/openid-configuration")))?;
    let field = |k: &str| as_meta.get(k).and_then(|v| v.as_str()).map(str::to_string);
    let scopes = meta
        .get("scopes_supported")
        .and_then(|s| s.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();
    let d = Discovery {
        authorization_endpoint: field("authorization_endpoint")
            .ok_or("no authorization_endpoint in auth-server metadata")?,
        token_endpoint: field("token_endpoint")
            .ok_or("no token_endpoint in auth-server metadata")?,
        registration_endpoint: field("registration_endpoint"),
        scopes,
    };
    check_url(&d.authorization_endpoint)?;
    check_url(&d.token_endpoint)?;
    if let Some(r) = &d.registration_endpoint {
        check_url(r)?;
    }
    Ok(d)
}

fn register_client(reg_ep: &str, redirect: &str, scope: &str) -> Result<String, String> {
    let r = http::request(
        "POST",
        reg_ep,
        &[("Content-Type".into(), "application/json".into())],
        Some(
            &json!({
                "client_name": "Ultimate Harness",
                "redirect_uris": [redirect],
                "grant_types": ["authorization_code", "refresh_token"],
                "response_types": ["code"],
                "token_endpoint_auth_method": "none",
                "scope": scope
            })
            .to_string(),
        ),
        timeout(),
    )?;
    let v: Value = serde_json::from_str(&r.body)
        .map_err(|_| format!("client registration failed: HTTP {}", r.status))?;
    v.get("client_id")
        .and_then(|c| c.as_str())
        .map(str::to_string)
        .ok_or_else(|| format!("client registration gave no client_id (HTTP {})", r.status))
}

fn post_token(token_ep: &str, form: &[(&str, &str)]) -> Result<Tokens, String> {
    let body = form
        .iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| format!("{}={}", k, url_encode(v)))
        .collect::<Vec<_>>()
        .join("&");
    let r = http::request(
        "POST",
        token_ep,
        &[
            (
                "Content-Type".into(),
                "application/x-www-form-urlencoded".into(),
            ),
            ("Accept".into(), "application/json".into()),
        ],
        Some(&body),
        timeout(),
    )?;
    let v: Value = serde_json::from_str(&r.body)
        .map_err(|_| format!("token request failed: HTTP {}", r.status))?;
    let access = v
        .get("access_token")
        .and_then(|a| a.as_str())
        .ok_or_else(|| {
            format!(
                "token request failed: HTTP {} {}",
                r.status,
                v.get("error").map(|e| e.to_string()).unwrap_or_default()
            )
        })?
        .to_string();
    Ok(Tokens {
        access_token: access,
        refresh_token: v
            .get("refresh_token")
            .and_then(|a| a.as_str())
            .map(str::to_string),
        expires_at: unix_secs() + v.get("expires_in").and_then(|a| a.as_u64()).unwrap_or(3600),
        token_endpoint: token_ep.to_string(),
        ..Default::default()
    })
}

fn refresh(name: &str, t: &Tokens) -> Result<Tokens, String> {
    let Some(rt) = t.refresh_token.as_deref() else {
        return Err(format!(
            "site `{name}` token expired and has no refresh token; sign in again"
        ));
    };
    let mut next = post_token(
        &t.token_endpoint,
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", rt),
            ("client_id", &t.client_id),
            ("resource", &t.resource),
        ],
    )?;
    next.client_id = t.client_id.clone();
    next.resource = t.resource.clone();
    if next.refresh_token.is_none() {
        next.refresh_token = t.refresh_token.clone();
    }
    save_tokens(name, &next)?;
    Ok(next)
}

/// Bearer token for a site, refreshed when it expires within 3 minutes.
pub fn access_token(site: &Site, force_refresh: bool) -> Result<Option<String>, String> {
    match site.auth.as_str() {
        "none" => Ok(None),
        "token" => {
            if site.token_env.is_empty() {
                return Err(format!("site `{}` has no token env name", site.name));
            }
            crate::credentials::env_or_stored(&site.token_env)
                .or_else(|| crate::credentials::stored_key(&site.token_env))
                .map(Some)
                .ok_or_else(|| format!("site `{}`: {} is not set", site.name, site.token_env))
        }
        _ => {
            let t = load_tokens(&site.name).ok_or_else(|| {
                format!(
                    "site `{}` is not signed in (Sites → Sign in, or `uh site login {}`)",
                    site.name, site.name
                )
            })?;
            if force_refresh || t.expires_at <= unix_secs() + 180 {
                if t.refresh_token.is_some() {
                    return refresh(&site.name, &t).map(|n| Some(n.access_token));
                }
                if t.expires_at <= unix_secs() {
                    return Err(format!("site `{}` token expired; sign in again", site.name));
                }
            }
            Ok(Some(t.access_token))
        }
    }
}

// ----------------------------------------------------- login (loopback)

#[derive(Clone, Debug, Default, Serialize)]
pub struct LoginState {
    pub status: String, // waiting | done | error
    pub message: String,
    pub auth_url: String,
    pub started_at: String,
}

static LOGINS: Mutex<Option<HashMap<String, LoginState>>> = Mutex::new(None);

fn set_login(name: &str, st: LoginState) {
    let mut g = LOGINS.lock().unwrap_or_else(|e| e.into_inner());
    g.get_or_insert_with(HashMap::new)
        .insert(name.to_string(), st);
}

pub fn login_state(name: &str) -> Option<LoginState> {
    let g = LOGINS.lock().unwrap_or_else(|e| e.into_inner());
    g.as_ref().and_then(|m| m.get(name).cloned())
}

/// Start an OAuth sign-in: discover, register (or use a fixed client id),
/// open a loopback listener, and return the URL the user must open. A
/// background thread waits (5 min) for the browser callback, exchanges the
/// code, stores the tokens and refreshes the tool list.
pub fn begin_login(
    home: &Path,
    name: &str,
) -> Result<(String, std::thread::JoinHandle<Result<String, String>>), String> {
    let site = get_site(home, name)?;
    if site.auth != "oauth" {
        return Err(format!(
            "site `{name}` uses auth={}, no browser sign-in needed",
            site.auth
        ));
    }
    let d = discover(&site.url)?;
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("cannot open the local sign-in callback: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let redirect = format!("http://127.0.0.1:{port}/callback");
    let client_id = if !site.client_id.trim().is_empty() {
        site.client_id.trim().to_string()
    } else if let Some(reg) = &d.registration_endpoint {
        register_client(reg, &redirect, &d.scopes)?
    } else {
        return Err(format!(
            "`{name}` offers no dynamic client registration; it needs a client id from the service (uh site client-id {name} ID)"
        ));
    };
    let (verifier, challenge) = pkce_pair();
    let state = b64url(&rand_bytes(16));
    let sep = if d.authorization_endpoint.contains('?') {
        '&'
    } else {
        '?'
    };
    let mut auth_url = format!(
        "{}{sep}response_type=code&client_id={}&redirect_uri={}&state={}&code_challenge={}&code_challenge_method=S256&resource={}",
        d.authorization_endpoint,
        url_encode(&client_id),
        url_encode(&redirect),
        url_encode(&state),
        url_encode(&challenge),
        url_encode(&site.url)
    );
    if !d.scopes.is_empty() {
        auth_url.push_str(&format!("&scope={}", url_encode(&d.scopes)));
    }
    set_login(
        name,
        LoginState {
            status: "waiting".into(),
            message: "Waiting for you to approve in the browser…".into(),
            auth_url: auth_url.clone(),
            started_at: utc_now_iso(),
        },
    );
    let home = home.to_path_buf();
    let name_s = name.to_string();
    let token_ep = d.token_endpoint.clone();
    let resource = site.url.clone();
    let url_for_state = auth_url.clone();
    let handle = std::thread::spawn(move || {
        let res = wait_for_callback(&listener, &state).and_then(|code| {
            let mut t = post_token(
                &token_ep,
                &[
                    ("grant_type", "authorization_code"),
                    ("code", &code),
                    ("redirect_uri", &redirect),
                    ("client_id", &client_id),
                    ("code_verifier", &verifier),
                    ("resource", &resource),
                ],
            )?;
            t.client_id = client_id.clone();
            t.resource = resource.clone();
            save_tokens(&name_s, &t)?;
            let tools = refresh_tools(&home, &name_s)
                .map(|n| format!("{n} tool(s) available"))
                .unwrap_or_else(|e| format!("signed in, but listing tools failed: {e}"));
            Ok(format!("Signed in to {name_s}. {tools}."))
        });
        set_login(
            &name_s,
            LoginState {
                status: if res.is_ok() { "done" } else { "error" }.into(),
                message: match &res {
                    Ok(m) => m.clone(),
                    Err(e) => e.clone(),
                },
                auth_url: url_for_state,
                started_at: utc_now_iso(),
            },
        );
        res
    });
    Ok((auth_url, handle))
}

fn wait_for_callback(listener: &TcpListener, state: &str) -> Result<String, String> {
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let deadline = std::time::Instant::now() + Duration::from_secs(LOGIN_TIMEOUT_SECS);
    loop {
        let (mut stream, _) = match listener.accept() {
            Ok(pair) => pair,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if std::time::Instant::now() > deadline {
                    return Err(
                        "sign-in timed out after 5 minutes waiting for the browser".to_string()
                    );
                }
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            Err(e) => return Err(format!("sign-in callback failed: {e}")),
        };
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
        let mut reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);
        let mut first = String::new();
        let _ = reader.read_line(&mut first);
        let target = first.split_whitespace().nth(1).unwrap_or("");
        if !target.starts_with("/callback") {
            // Favicon or a stray request: answer and keep waiting.
            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
            continue;
        }
        let query = target.split_once('?').map(|(_, q)| q).unwrap_or("");
        let mut code = String::new();
        let mut got_state = String::new();
        let mut err = String::new();
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                match k {
                    "code" => code = url_decode(v),
                    "state" => got_state = url_decode(v),
                    "error" => err = url_decode(v),
                    _ => {}
                }
            }
        }
        let ok = err.is_empty() && got_state == state && !code.is_empty();
        let page = if ok {
            "Signed in. You can close this tab and go back to Ultimate Harness."
        } else {
            "Sign-in did not complete. Go back to Ultimate Harness and try again."
        };
        let _ = stream.write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
                page.len()
            )
            .as_bytes(),
        );
        if !err.is_empty() {
            return Err(format!("the site refused sign-in: {err}"));
        }
        if got_state != state {
            return Err("sign-in stopped: state mismatch in the callback".to_string());
        }
        if code.is_empty() {
            return Err("sign-in callback had no code".to_string());
        }
        return Ok(code);
    }
}

pub fn open_browser(url: &str) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let _ = url;
}

pub fn sign_out(name: &str) -> Result<bool, String> {
    crate::credentials::remove_stored_key(&token_key(name))
}

// ------------------------------------------------------ MCP over HTTP

pub struct Session {
    site: Site,
    token: Option<String>,
    session_id: Option<String>,
    next_id: u64,
}

fn parse_body(body: &str, id: u64) -> Result<Value, String> {
    let pick = |v: &Value| -> Result<Value, String> {
        if let Some(err) = v.get("error") {
            return Err(format!("MCP error: {err}"));
        }
        Ok(v.get("result").cloned().unwrap_or(Value::Null))
    };
    if let Ok(v) = serde_json::from_str::<Value>(body.trim()) {
        return pick(&v);
    }
    let mut fallback = None;
    for line in body.lines() {
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<Value>(data.trim()) else {
            continue;
        };
        if v.get("id").and_then(|x| x.as_u64()) == Some(id) {
            return pick(&v);
        }
        if v.get("result").is_some() || v.get("error").is_some() {
            fallback = Some(v);
        }
    }
    match fallback {
        Some(v) => pick(&v),
        None => Err(format!(
            "cannot parse MCP reply: {}",
            truncate_chars(body.trim(), 200)
        )),
    }
}

impl Session {
    pub fn connect(site: &Site) -> Result<Self, String> {
        check_url(&site.url)?;
        let token = access_token(site, false)?;
        let mut s = Session {
            site: site.clone(),
            token,
            session_id: None,
            next_id: 1,
        };
        s.request(
            "initialize",
            json!({"protocolVersion": MCP_PROTOCOL, "capabilities": {},
                   "clientInfo": {"name": "ultimate-harness", "version": env!("CARGO_PKG_VERSION")}}),
        )?;
        s.notify("notifications/initialized")?;
        Ok(s)
    }

    fn headers(&self) -> Vec<(String, String)> {
        let mut h = vec![
            (
                "Accept".into(),
                "application/json, text/event-stream".into(),
            ),
            ("Content-Type".into(), "application/json".into()),
            ("MCP-Protocol-Version".into(), MCP_PROTOCOL.into()),
        ];
        if let Some(t) = &self.token {
            h.push(("Authorization".into(), format!("Bearer {t}")));
        }
        if let Some(sid) = &self.session_id {
            h.push(("Mcp-Session-Id".into(), sid.clone()));
        }
        h
    }

    fn post(&mut self, payload: &Value) -> Result<http::Response, String> {
        let r = http::request(
            "POST",
            &self.site.url,
            &self.headers(),
            Some(&payload.to_string()),
            Duration::from_secs(180),
        )?;
        if let Some(sid) = r.header("mcp-session-id") {
            self.session_id = Some(sid.to_string());
        }
        Ok(r)
    }

    fn notify(&mut self, method: &str) -> Result<(), String> {
        let r = self.post(&json!({"jsonrpc":"2.0","method":method,"params":{}}))?;
        if r.status >= 400 && r.status != 405 {
            return Err(format!("{method}: HTTP {}", r.status));
        }
        Ok(())
    }

    pub fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        let mut r = self.post(&payload)?;
        if r.status == 401 && self.site.auth == "oauth" {
            // Expired or revoked: refresh once and retry.
            self.token = access_token(&self.site, true)?;
            r = self.post(&payload)?;
        }
        if r.status == 401 || r.status == 403 {
            return Err(format!(
                "site `{}` refused the request (HTTP {}): sign in again",
                self.site.name, r.status
            ));
        }
        if r.status >= 400 {
            return Err(format!(
                "site `{}` {method}: HTTP {} {}",
                self.site.name,
                r.status,
                truncate_chars(r.body.trim(), 300)
            ));
        }
        parse_body(&r.body, id)
    }

    pub fn list_tools(&mut self) -> Result<Vec<SiteTool>, String> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..50 {
            let params = match &cursor {
                Some(c) => json!({"cursor": c}),
                None => json!({}),
            };
            let r = self.request("tools/list", params)?;
            if let Some(arr) = r.get("tools").and_then(|t| t.as_array()) {
                for t in arr {
                    let Some(name) = t.get("name").and_then(|n| n.as_str()) else {
                        continue;
                    };
                    out.push(SiteTool {
                        name: name.to_string(),
                        description: truncate_chars(
                            t.get("description").and_then(|d| d.as_str()).unwrap_or(""),
                            600,
                        ),
                        input_schema: t
                            .get("inputSchema")
                            .cloned()
                            .unwrap_or_else(|| json!({"type": "object"})),
                        read_only: t
                            .get("annotations")
                            .and_then(|a| a.get("readOnlyHint"))
                            .and_then(|b| b.as_bool())
                            .unwrap_or(false),
                    });
                }
            }
            match r.get("nextCursor").and_then(|c| c.as_str()) {
                Some(c) if !c.is_empty() => cursor = Some(c.to_string()),
                _ => break,
            }
        }
        Ok(out)
    }

    pub fn call_tool(&mut self, tool: &str, args: &Value) -> Result<String, String> {
        let r = self.request("tools/call", json!({"name": tool, "arguments": args}))?;
        let text = result_text(&r);
        if r.get("isError").and_then(|v| v.as_bool()) == Some(true) {
            return Err(format!("tool error: {}", truncate_chars(&text, 2000)));
        }
        Ok(truncate_chars(&text, 12_000))
    }
}

pub fn result_text(r: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(arr) = r.get("content").and_then(|c| c.as_array()) {
        for c in arr {
            if let Some(t) = c.get("text").and_then(|t| t.as_str()) {
                parts.push(t.to_string());
            }
        }
    }
    if let Some(sc) = r.get("structuredContent").filter(|v| !v.is_null()) {
        if parts.is_empty() {
            parts.push(serde_json::to_string_pretty(sc).unwrap_or_else(|_| sc.to_string()));
        }
    }
    if parts.is_empty() {
        return serde_json::to_string_pretty(r).unwrap_or_else(|_| r.to_string());
    }
    parts.join("\n")
}

/// Connect, list tools, and cache them on the site. Returns the count.
pub fn refresh_tools(home: &Path, name: &str) -> Result<usize, String> {
    let site = get_site(home, name)?;
    let mut s = Session::connect(&site)?;
    let tools = s.list_tools()?;
    let n = tools.len();
    update_site(home, name, |st| {
        st.tools = tools;
        st.tools_fetched_at = utc_now_iso();
    })?;
    Ok(n)
}

pub fn call_site_tool(home: &Path, name: &str, tool: &str, args: &Value) -> Result<String, String> {
    let site = get_site(home, name)?;
    let mut s = Session::connect(&site)?;
    s.call_tool(tool, args)
}

/// Tool name exposed to models: `site_<site>__<tool>`, restricted to the
/// characters providers accept and capped at 64.
pub fn exposed_name(site: &str, tool: &str) -> String {
    let clean = |s: &str| -> String {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    };
    let n = format!("site_{}__{}", clean(site), clean(tool));
    n.chars().take(64).collect()
}

/// Agent-facing tools of every site whose access is not off and that is
/// signed in, from the cached tool lists (no network at agent start).
pub fn agent_tools(home: &Path, unattended: bool) -> Vec<crate::mcp_client::McpTool> {
    let mut out = Vec::new();
    for site in load_sites_at(home) {
        if site.access == "off" || !signed_in(&site) || (unattended && site.access != "auto") {
            continue;
        }
        for t in &site.tools {
            out.push(crate::mcp_client::McpTool {
                exposed_name: exposed_name(&site.name, &t.name),
                server: format!("site:{}", site.name),
                tool_name: t.name.clone(),
                description: format!(
                    "{}{}",
                    if t.description.is_empty() {
                        t.name.clone()
                    } else {
                        short_description(&t.description)
                    },
                    if site.access == "auto" {
                        ""
                    } else {
                        " (needs approval)"
                    }
                ),
                input_schema: if t.input_schema.is_object() {
                    t.input_schema.clone()
                } else {
                    json!({"type": "object"})
                },
                adopted_cli: None,
                site: Some(site.name.clone()),
            });
        }
    }
    out
}

/// First paragraph of a tool description, at most 240 chars: full MCP
/// descriptions run to pages and are sent with every model request.
fn short_description(d: &str) -> String {
    let para = d.split("\n\n").next().unwrap_or(d).replace('\n', " ");
    truncate_chars(para.trim(), 240)
}

/// One line per usable site for planners: name, url and tool names.
pub fn capability_lines(home: &Path) -> Vec<(String, String)> {
    load_sites_at(home)
        .into_iter()
        .filter(|s| signed_in(s) && !s.tools.is_empty())
        .map(|s| {
            let names: Vec<&str> = s.tools.iter().take(20).map(|t| t.name.as_str()).collect();
            (
                format!("site:{}", s.name),
                format!("{} — tools: {}", s.url, names.join(", ")),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b64url_matches_rfc4648_vectors() {
        assert_eq!(b64url(b""), "");
        assert_eq!(b64url(b"f"), "Zg");
        assert_eq!(b64url(b"fo"), "Zm8");
        assert_eq!(b64url(b"foo"), "Zm9v");
        assert_eq!(b64url(b"foob"), "Zm9vYg");
        assert_eq!(b64url(&[0xfb, 0xff]), "-_8");
        // RFC 7636 appendix B PKCE example.
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(
            b64url(&Sha256::digest(verifier.as_bytes())),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn url_policy_and_names() {
        assert!(check_url("https://api.suno.com/mcp").is_ok());
        assert!(check_url("http://127.0.0.1:9000/mcp").is_ok());
        assert!(check_url("http://localhost/mcp").is_ok());
        assert!(check_url("http://evil.example/mcp").is_err());
        assert!(check_url("ftp://x").is_err());
        assert!(valid_name("suno"));
        assert!(valid_name("my-site_2"));
        assert!(!valid_name("Suno"));
        assert!(!valid_name("a b"));
        assert_eq!(token_key("meta-ads"), "UH_SITE_META_ADS_OAUTH");
        assert_eq!(
            exposed_name("suno", "generate.song"),
            "site_suno__generate_song"
        );
        assert!(exposed_name("x", &"y".repeat(100)).len() <= 64);
    }

    #[test]
    fn parses_json_and_sse_replies() {
        assert_eq!(
            parse_body(r#"{"jsonrpc":"2.0","id":3,"result":{"ok":1}}"#, 3).unwrap(),
            json!({"ok":1})
        );
        let sse =
            "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"tools\":[]}}\n\n";
        assert_eq!(parse_body(sse, 2).unwrap(), json!({"tools":[]}));
        assert!(parse_body(r#"{"jsonrpc":"2.0","id":1,"error":{"code":-1}}"#, 1).is_err());
    }

    #[test]
    fn sites_add_access_remove() {
        let tmp = tempfile::tempdir().unwrap();
        let h = tmp.path();
        let s = add_preset(h, "suno").unwrap();
        assert_eq!(s.url, "https://api.suno.com/mcp");
        assert_eq!(s.access, "ask");
        assert!(add_preset(h, "suno").is_err(), "duplicate");
        assert!(add_site(h, "x", "http://evil.example/mcp", "oauth", None).is_err());
        add_site(h, "local", "http://127.0.0.1:1/mcp", "none", None).unwrap();
        set_access(h, "local", "auto").unwrap();
        assert!(set_access(h, "local", "yes").is_err());
        assert_eq!(get_site(h, "local").unwrap().access, "auto");
        remove_site(h, "local").unwrap();
        assert_eq!(load_sites_at(h).len(), 1);
    }

    #[test]
    fn unattended_runs_only_get_auto_sites_with_short_descriptions() {
        let tmp = tempfile::tempdir().unwrap();
        let h = tmp.path();
        add_site(h, "asky", "http://127.0.0.1:1/mcp", "none", None).unwrap();
        add_site(h, "auto1", "http://127.0.0.1:2/mcp", "none", None).unwrap();
        set_access(h, "auto1", "auto").unwrap();
        let long = format!("Make a song\n\n{}", "details ".repeat(200));
        for n in ["asky", "auto1"] {
            update_site(h, n, |s| {
                s.tools = vec![SiteTool {
                    name: "make".into(),
                    description: long.clone(),
                    input_schema: json!({"type":"object"}),
                    read_only: false,
                }]
            })
            .unwrap();
        }
        let attended = agent_tools(h, false);
        assert_eq!(attended.len(), 2);
        let unattended = agent_tools(h, true);
        assert_eq!(unattended.len(), 1);
        assert_eq!(unattended[0].exposed_name, "site_auto1__make");
        assert_eq!(unattended[0].description, "Make a song");
    }
}
