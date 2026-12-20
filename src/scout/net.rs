//! Scout network layer: GET-only, HTTPS-only, allowlisted hosts, capped size,
//! redirect re-checks, per-host spacing, GitHub token header-file auth, and
//! per-source exhaustion state. Debug builds (and `uh eval` fixture runs) may
//! point source base URLs at loopback HTTP test servers.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::VERSION;
use crate::config::Config;
use crate::http::{self, CurlGetOptions};

pub const DEFAULT_ALLOWED_HOSTS: &[&str] = &[
    "api.github.com",
    "raw.githubusercontent.com",
    "crates.io",
    "registry.npmjs.org",
    "pypi.org",
    "hn.algolia.com",
];

pub const DEFAULT_BASES: &[(&str, &str)] = &[
    ("github", "https://api.github.com"),
    ("crates", "https://crates.io"),
    ("npm", "https://registry.npmjs.org"),
    ("pypi", "https://pypi.org"),
    ("hn", "https://hn.algolia.com"),
    ("raw", "https://raw.githubusercontent.com"),
    ("searxng", ""),
];

#[derive(Clone, Debug)]
pub struct FetchResult {
    pub status: u16,
    pub body: String,
    pub final_url: String,
}

/// Pure decision used by `from_config`: only overrides enabled for this build
/// (debug builds) may replace a source base; release builds always use default.
pub fn resolve_source_base(
    default_base: &str,
    env_override: Option<&str>,
    overrides_enabled: bool,
) -> String {
    if overrides_enabled {
        if let Some(v) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
            return v.trim_end_matches('/').to_string();
        }
    }
    default_base.trim_end_matches('/').to_string()
}

/// Parse scheme and lowercase host from an http(s) URL. Rejects userinfo and
/// non-http schemes. Returns None for malformed URLs.
pub fn parse_url_scheme_host(url: &str) -> Option<(String, String)> {
    let (scheme, rest) = url.trim().split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("").trim();
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let host = match authority.rsplit_once(':') {
        Some((h, port)) if !h.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => h,
        _ => authority,
    };
    let host = host.trim_matches(['[', ']']).to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    Some((scheme, host))
}

fn allowed_scheme_host(
    scheme: &str,
    host: &str,
    allowed_hosts: &HashSet<String>,
    allow_loopback_http: bool,
) -> bool {
    let loopback_ok = allow_loopback_http && host == "127.0.0.1";
    match scheme {
        "https" => allowed_hosts.contains(host) || loopback_ok,
        "http" => loopback_ok,
        _ => false,
    }
}

/// Validate a URL against the scout network policy.
pub fn validate_scout_url(
    url: &str,
    allowed_hosts: &HashSet<String>,
    allow_loopback_http: bool,
) -> Result<(String, String), String> {
    let (scheme, host) = parse_url_scheme_host(url)
        .ok_or_else(|| format!("invalid scout URL (expected http(s)://host/path): {url}"))?;
    if scheme != "https" && !(allow_loopback_http && scheme == "http" && host == "127.0.0.1") {
        return Err(format!(
            "scout only allows https:// URLs (refused {scheme}://{host})"
        ));
    }
    if !allowed_scheme_host(&scheme, &host, allowed_hosts, allow_loopback_http) {
        return Err(format!(
            "scout host `{host}` is not in the allowlist (allowed: {})",
            {
                let mut v: Vec<&String> = allowed_hosts.iter().collect();
                v.sort();
                v.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
            }
        ));
    }
    Ok((scheme, host))
}

#[derive(Clone)]
pub struct ScoutNet {
    pub bases: BTreeMap<String, String>,
    pub allowed_hosts: HashSet<String>,
    pub allow_loopback_http: bool,
    pub max_bytes: usize,
    pub timeout_secs: u64,
    pub min_delay_ms: u64,
    pub github_token: Option<String>,
    host_last: Arc<Mutex<HashMap<String, Instant>>>,
    request_log: Arc<Mutex<Vec<(String, Instant)>>>,
    exhausted: Arc<Mutex<HashSet<String>>>,
}

impl std::fmt::Debug for ScoutNet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScoutNet")
            .field("bases", &self.bases)
            .field("allowed_hosts", &self.allowed_hosts)
            .field("allow_loopback_http", &self.allow_loopback_http)
            .field("max_bytes", &self.max_bytes)
            .field("timeout_secs", &self.timeout_secs)
            .field("min_delay_ms", &self.min_delay_ms)
            .field("github_token_present", &self.github_token.is_some())
            .finish()
    }
}

impl ScoutNet {
    pub fn from_config(cfg: &Config) -> Self {
        // Release binaries ignore the explicit test override variables. The
        // internal eval-fixture marker lets `uh eval` run offline in release
        // builds while leaving normal release invocations unaffected.
        let overrides_enabled = cfg!(debug_assertions)
            || std::env::var("HARNESS_EVAL_SCOUT_FIXTURES").ok().as_deref() == Some("1");
        Self::from_config_with_overrides(cfg, overrides_enabled)
    }

    pub fn from_config_with_overrides(cfg: &Config, overrides_enabled: bool) -> Self {
        let scout = &cfg.mind.scout;
        let mut bases: BTreeMap<String, String> = BTreeMap::new();
        for (k, v) in DEFAULT_BASES {
            bases.insert((*k).to_string(), (*v).to_string());
        }
        if !scout.searxng_url.trim().is_empty() {
            bases.insert(
                "searxng".to_string(),
                scout.searxng_url.trim().trim_end_matches('/').to_string(),
            );
        }
        let mut allowed_hosts: HashSet<String> = DEFAULT_ALLOWED_HOSTS
            .iter()
            .map(|s| s.to_string())
            .collect();
        let mut allow_loopback_http = false;
        // A user-configured SearXNG host joins the allowlist; scheme still must be https.
        let searx_default = bases.get("searxng").cloned().unwrap_or_default();
        if !searx_default.is_empty() {
            if let Some((_, host)) = parse_url_scheme_host(&searx_default) {
                allowed_hosts.insert(host);
            }
        }
        for key in ["github", "crates", "npm", "pypi", "hn", "searxng", "raw"] {
            let env_name = format!("HARNESS_TEST_SCOUT_{}_URL", key.to_ascii_uppercase());
            let env_val: Option<String> = if overrides_enabled {
                let primary = std::env::var(&env_name).ok();
                if primary.is_some() {
                    primary
                } else if key == "raw" {
                    std::env::var("HARNESS_TEST_SCOUT_GITHUB_RAW_URL")
                        .ok()
                        .or_else(|| {
                            std::env::var("HARNESS_TEST_SCOUT_RAW_GITHUBUSERCONTENT_URL").ok()
                        })
                } else {
                    None
                }
            } else {
                None
            };
            let default = bases.get(key).cloned().unwrap_or_default();
            let resolved = resolve_source_base(&default, env_val.as_deref(), overrides_enabled);
            if overrides_enabled
                && env_val
                    .as_deref()
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false)
            {
                if let Some((scheme, host)) = parse_url_scheme_host(&resolved) {
                    if scheme == "http" && host == "127.0.0.1" {
                        allow_loopback_http = true;
                        allowed_hosts.insert("127.0.0.1".to_string());
                    } else if scheme == "https" {
                        allowed_hosts.insert(host);
                    }
                }
            }
            bases.insert(key.to_string(), resolved);
        }
        let github_token = crate::credentials::env_or_stored("GITHUB_TOKEN")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        Self {
            bases,
            allowed_hosts,
            allow_loopback_http,
            max_bytes: scout.max_bytes.clamp(1024, 32 * 1024 * 1024),
            timeout_secs: scout.timeout_secs.clamp(1, 300),
            min_delay_ms: scout.min_delay_ms.min(60_000),
            github_token,
            host_last: Arc::new(Mutex::new(HashMap::new())),
            request_log: Arc::new(Mutex::new(Vec::new())),
            exhausted: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    pub fn source_base(&self, source: &str) -> String {
        self.bases.get(source).cloned().unwrap_or_default()
    }

    pub fn source_url(&self, source: &str, path_and_query: &str) -> String {
        let base = self.source_base(source);
        format!(
            "{}/{}",
            base.trim_end_matches('/'),
            path_and_query.trim_start_matches('/')
        )
    }

    pub fn source_for_url(&self, url: &str) -> String {
        for (key, base) in &self.bases {
            if !base.is_empty() && url.starts_with(base.as_str()) {
                return key.clone();
            }
        }
        parse_url_scheme_host(url)
            .map(|(_, h)| h)
            .unwrap_or_else(|| "unknown".to_string())
    }

    pub fn mark_exhausted(&self, source: &str) {
        self.exhausted
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(source.to_string());
    }

    pub fn is_exhausted(&self, source: &str) -> bool {
        self.exhausted
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(source)
    }

    pub fn take_exhausted(&self) -> Vec<String> {
        let mut set = self.exhausted.lock().unwrap_or_else(|e| e.into_inner());
        let mut v: Vec<String> = set.drain().collect();
        v.sort();
        v
    }

    /// Non-draining snapshot of sources marked exhausted this run.
    pub fn exhausted_sources(&self) -> Vec<String> {
        let set = self.exhausted.lock().unwrap_or_else(|e| e.into_inner());
        let mut v: Vec<String> = set.iter().cloned().collect();
        v.sort();
        v
    }

    /// Recorded request timestamps `(url, start_instant)` after spacing delay.
    pub fn request_times(&self) -> Vec<(String, Instant)> {
        self.request_log
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn apply_delay(&self, host: &str) {
        let min = Duration::from_millis(self.min_delay_ms);
        let wait = {
            let mut last = self.host_last.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            let wait = match last.get(host) {
                Some(prev) => min
                    .checked_sub(now.saturating_duration_since(*prev))
                    .unwrap_or(Duration::ZERO),
                None => Duration::ZERO,
            };
            if wait.is_zero() {
                last.insert(host.to_string(), now);
            }
            wait
        };
        if !wait.is_zero() {
            std::thread::sleep(wait);
            let mut last = self.host_last.lock().unwrap_or_else(|e| e.into_inner());
            last.insert(host.to_string(), Instant::now());
        }
    }
}

/// Fetch a URL under the scout network policy.
pub fn scout_get(url: &str, cfg: &ScoutNet) -> Result<FetchResult, String> {
    let (scheme, host) = validate_scout_url(url, &cfg.allowed_hosts, cfg.allow_loopback_http)?;
    let source = cfg.source_for_url(url);
    if cfg.is_exhausted(&source) {
        return Err(format!(
            "scout source `{source}` is exhausted for this run (HTTP 403/429); skipping request"
        ));
    }
    cfg.apply_delay(&host);
    cfg.request_log
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((url.to_string(), Instant::now()));
    let mut headers = vec![
        (
            "User-Agent".to_string(),
            format!("ultimate-harness-scout/{VERSION}"),
        ),
        ("Accept".to_string(), "application/json".to_string()),
    ];
    if scheme == "https" && host == "api.github.com" {
        if let Some(token) = &cfg.github_token {
            headers.push(("Authorization".to_string(), format!("Bearer {token}")));
        }
    }
    let opts = CurlGetOptions {
        timeout: Duration::from_secs(cfg.timeout_secs),
        max_bytes: cfg.max_bytes,
        allow_http: cfg.allow_loopback_http,
        headers,
    };
    let res = http::curl_get_scout(url, &opts)?;
    let effective = res.effective_url.trim();
    if let Err(e) = validate_scout_url(effective, &cfg.allowed_hosts, cfg.allow_loopback_http) {
        return Err(format!(
            "scout redirect refused (effective URL `{effective}`): {e}"
        ));
    }
    if res.status == 403 || res.status == 429 {
        cfg.mark_exhausted(&source);
        return Err(format!(
            "scout source `{source}` exhausted after HTTP {}",
            res.status
        ));
    }
    if !(200..300).contains(&res.status) {
        return Err(format!(
            "scout GET {effective} returned HTTP {}",
            res.status
        ));
    }
    if res.body.len() > cfg.max_bytes {
        return Err(format!(
            "scout response exceeded max_bytes ({})",
            cfg.max_bytes
        ));
    }
    Ok(FetchResult {
        status: res.status,
        body: res.body,
        final_url: effective.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    fn read_req(stream: &mut TcpStream) {
        let mut raw = Vec::new();
        let mut buf = [0u8; 2048];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => raw.extend_from_slice(&buf[..n]),
                Err(_) => break,
            }
            if raw.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
    }

    struct TestServer {
        url: String,
        hits: Arc<AtomicUsize>,
    }

    type ServerResponse = (u16, String, Vec<(&'static str, String)>);

    impl TestServer {
        fn start(responses: Vec<ServerResponse>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let hits = Arc::new(AtomicUsize::new(0));
            let hits2 = Arc::clone(&hits);
            thread::spawn(move || {
                for (status, body, headers) in responses {
                    let (mut stream, _) = match listener.accept() {
                        Ok(v) => v,
                        Err(_) => continue,
                    };
                    read_req(&mut stream);
                    hits2.fetch_add(1, Ordering::SeqCst);
                    let reason = match status {
                        200 => "OK",
                        302 => "Found",
                        403 => "Forbidden",
                        429 => "Too Many Requests",
                        _ => "Error",
                    };
                    let mut out = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
                        body.len()
                    );
                    for (k, v) in headers {
                        out.push_str(&format!("{k}: {v}\r\n"));
                    }
                    out.push_str("\r\n");
                    out.push_str(&body);
                    let _ = stream.write_all(out.as_bytes());
                    let _ = stream.flush();
                }
            });
            Self {
                url: format!("http://127.0.0.1:{port}"),
                hits,
            }
        }
    }

    fn base_net() -> ScoutNet {
        let mut net = ScoutNet::from_config_with_overrides(&Config::default(), false);
        // Avoid real network if a test accidentally reaches curl: empty bases.
        net.bases.clear();
        net
    }

    #[test]
    fn scout_get_rejects_non_allowlisted_host_and_plain_http() {
        let net = base_net();
        let err = scout_get("https://evil.example/steal", &net).unwrap_err();
        assert!(err.contains("not in the allowlist"), "{err}");
        let err = scout_get("http://api.github.com/search", &net).unwrap_err();
        assert!(err.contains("only allows https"), "{err}");
        // An allowlisted host is accepted before any network attempt; empty
        // base list + no curl call here because we never invoke a real host.
        let err = scout_get("https://api.github.com.evil.example/x", &net).unwrap_err();
        assert!(err.contains("not in the allowlist"), "{err}");
    }

    #[test]
    fn release_mode_logic_rejects_test_endpoint_override() {
        let default = "https://api.github.com";
        let override_url = "http://127.0.0.1:9999";
        assert_eq!(
            resolve_source_base(default, Some(override_url), false),
            default,
            "overrides disabled (release logic) must ignore env override"
        );
        assert_eq!(
            resolve_source_base(default, Some(override_url), true),
            override_url
        );
        assert_eq!(resolve_source_base(default, None, true), default);
    }

    #[test]
    fn redirect_to_off_allowlist_host_is_refused() {
        // Redirect target is localhost (reachable, but not allowlisted) so curl
        // successfully follows it and the scout effective-URL check must reject.
        let target = TestServer::start(vec![(200, "secret-body".into(), vec![])]);
        let localhost_url = target.url.replace("127.0.0.1", "localhost");
        let redirector = TestServer::start(vec![(
            302,
            String::new(),
            vec![("Location", format!("{localhost_url}/landing"))],
        )]);
        let mut net = base_net();
        net.bases.insert("github".into(), redirector.url.clone());
        net.allow_loopback_http = true;
        let err = scout_get(&format!("{}/escape", redirector.url), &net).unwrap_err();
        assert!(err.contains("redirect refused"), "{err}");
        assert!(
            target.hits.load(Ordering::SeqCst) >= 1,
            "curl should have followed to localhost but scout must reject effective URL"
        );
    }

    #[test]
    fn http_403_marks_source_exhausted_and_skips_future_requests() {
        let server = TestServer::start(vec![
            (403, "{\"message\":\"rate limited\"}".into(), vec![]),
            (200, "{}".into(), vec![]),
        ]);
        let mut net = base_net();
        net.bases.insert("github".into(), server.url.clone());
        net.allow_loopback_http = true;
        let url = format!("{}/search/repositories", server.url);
        let err = scout_get(&url, &net).unwrap_err();
        assert!(err.contains("exhausted after HTTP 403"), "{err}");
        assert!(net.is_exhausted("github"));
        let err2 = scout_get(&url, &net).unwrap_err();
        assert!(err2.contains("is exhausted"), "{err2}");
        assert_eq!(
            server.hits.load(Ordering::SeqCst),
            1,
            "exhausted source must not be retried"
        );
        assert_eq!(net.take_exhausted(), vec!["github".to_string()]);
    }

    #[test]
    fn same_host_delay_is_applied() {
        let server =
            TestServer::start(vec![(200, "{}".into(), vec![]), (200, "{}".into(), vec![])]);
        let mut net = base_net();
        net.bases.insert("github".into(), server.url.clone());
        net.allow_loopback_http = true;
        net.min_delay_ms = 60;
        let url = format!("{}/a", server.url);
        let start = Instant::now();
        scout_get(&url, &net).unwrap();
        scout_get(&url, &net).unwrap();
        let elapsed = start.elapsed();
        assert!(
            elapsed >= Duration::from_millis(45),
            "second same-host request was not delayed: {elapsed:?}"
        );
        let times = net.request_times();
        assert_eq!(times.len(), 2);
        assert!(
            times[1].1.duration_since(times[0].1) >= Duration::from_millis(45),
            "recorded timestamps show no delay"
        );
    }

    #[test]
    fn loopback_http_override_is_only_allowed_in_test_mode() {
        let mut allowed = HashSet::new();
        allowed.insert("api.github.com".to_string());
        assert!(validate_scout_url("http://127.0.0.1:1234/x", &allowed, false).is_err());
        assert!(validate_scout_url("http://127.0.0.1:1234/x", &allowed, true).is_ok());
        assert!(validate_scout_url("http://evil.example:1234/x", &allowed, true).is_err());
    }
}
