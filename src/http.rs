//! Tiny HTTP client with no TLS dependency: plain HTTP uses std TcpStream
//! (the local-model case), HTTPS shells out to the system `curl` binary.

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub body: String,
    /// Response headers of the final response (after redirects), names as
    /// sent. Use [`Response::header`] for case-insensitive lookup.
    pub headers: Vec<(String, String)>,
}

impl Response {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Parse a raw header block (possibly several, after redirects) and return
/// the headers of the last response.
fn parse_header_block(raw: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for line in raw.lines() {
        let line = line.trim_end_matches('\r');
        if line.starts_with("HTTP/") {
            out.clear();
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            out.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    out
}

struct Url {
    host: String,
    port: u16,
    path: String,
}

fn parse_http_url(url: &str) -> Result<Url, String> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| format!("not an http URL: {url}"))?;
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], rest[i..].to_string()),
        None => (rest, "/".to_string()),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (
            h.to_string(),
            p.parse::<u16>()
                .map_err(|_| format!("bad port in URL: {url}"))?,
        ),
        None => (hostport.to_string(), 80),
    };
    if host.is_empty() {
        return Err(format!("missing host in URL: {url}"));
    }
    Ok(Url { host, port, path })
}

/// Decode an HTTP chunked transfer body.
pub fn decode_chunked(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < data.len() {
        let line_end = match data[i..].windows(2).position(|w| w == b"\r\n") {
            Some(p) => i + p,
            None => break,
        };
        let size_str = String::from_utf8_lossy(&data[i..line_end]);
        let size_str = size_str.split(';').next().unwrap_or("").trim();
        let size = match usize::from_str_radix(size_str, 16) {
            Ok(s) => s,
            Err(_) => break,
        };
        if size == 0 {
            break;
        }
        let start = line_end + 2;
        let end = (start + size).min(data.len());
        out.extend_from_slice(&data[start..end]);
        i = end + 2;
    }
    out
}

fn http_via_tcp(
    url: &Url,
    method: &str,
    headers: &[(String, String)],
    body: Option<&str>,
    timeout: Duration,
) -> Result<Response, String> {
    let addr = (url.host.as_str(), url.port)
        .to_socket_addrs()
        .map_err(|e| format!("resolve {}:{}: {e}", url.host, url.port))?
        .next()
        .ok_or_else(|| format!("no address for {}:{}", url.host, url.port))?;
    let mut stream = TcpStream::connect_timeout(&addr, timeout)
        .map_err(|e| format!("connect {}:{}: {e}", url.host, url.port))?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|e| format!("set read timeout: {e}"))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|e| format!("set write timeout: {e}"))?;

    let mut req = format!(
        "{method} {} HTTP/1.1\r\nHost: {}:{}\r\nConnection: close\r\n",
        url.path, url.host, url.port
    );
    if !headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("accept"))
    {
        req.push_str("Accept: application/json\r\n");
    }
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(b) = body {
        let has_ct = headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-type"));
        if !has_ct {
            req.push_str("Content-Type: application/json\r\n");
        }
        req.push_str(&format!("Content-Length: {}\r\n", b.len()));
    }
    req.push_str("\r\n");
    if let Some(b) = body {
        req.push_str(b);
    }
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("write request: {e}"))?;

    let mut raw: Vec<u8> = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if raw.len() > 32 * 1024 * 1024 {
                    return Err("response too large (>32 MiB)".to_string());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("read response: {e}")),
        }
    }
    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("malformed HTTP response (no header terminator)")?;
    let head = String::from_utf8_lossy(&raw[..header_end]).to_string();
    let status: u16 = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .ok_or("malformed HTTP status line")?;
    let body_bytes = &raw[header_end + 4..];
    let is_chunked = head.lines().any(|l| {
        let l = l.to_lowercase();
        l.starts_with("transfer-encoding:") && l.contains("chunked")
    });
    let decoded = if is_chunked {
        decode_chunked(body_bytes)
    } else {
        body_bytes.to_vec()
    };
    Ok(Response {
        status,
        body: String::from_utf8_lossy(&decoded).to_string(),
        headers: parse_header_block(&head),
    })
}

static HDR_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// RAII guard that removes the private curl header file on every exit path.
struct HeaderFileGuard {
    path: PathBuf,
}

impl Drop for HeaderFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn header_tmp_name() -> String {
    let mut bytes = [0u8; 16];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        if f.read_exact(&mut bytes).is_ok() {
            let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
            return format!("uh-hdr-{hex}");
        }
    }
    let seed = format!(
        "{}:{}:{}:{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
        std::thread::current().name().unwrap_or("main"),
        HDR_TMP_COUNTER.fetch_add(1, Ordering::SeqCst)
    );
    let hash = crate::util::sha256_hex(seed.as_bytes());
    format!("uh-hdr-{}", &hash[..32])
}

fn write_curl_headers_in(
    dir: &Path,
    headers: &[(String, String)],
    body: Option<&str>,
) -> Result<(PathBuf, HeaderFileGuard), String> {
    let has_ct = headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("content-type"));
    let mut content = String::new();
    for (k, v) in headers {
        content.push_str(&format!("{k}: {v}\n"));
    }
    if body.is_some() && !has_ct {
        content.push_str("Content-Type: application/json\n");
    }
    let mut last_err = String::new();
    for _ in 0..8 {
        let path = dir.join(header_tmp_name());
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&path) {
            Ok(mut f) => {
                if let Err(e) = f.write_all(content.as_bytes()) {
                    let _ = std::fs::remove_file(&path);
                    return Err(format!("write curl headers file: {e}"));
                }
                let _ = f.flush();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
                }
                let guard = HeaderFileGuard { path: path.clone() };
                return Ok((path, guard));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                last_err = e.to_string();
            }
            Err(e) => return Err(format!("create curl headers file: {e}")),
        }
    }
    Err(format!(
        "create curl headers file: exhausted unique names ({last_err})"
    ))
}

fn write_curl_headers(
    headers: &[(String, String)],
    body: Option<&str>,
) -> Result<(PathBuf, HeaderFileGuard), String> {
    write_curl_headers_in(&std::env::temp_dir(), headers, body)
}

fn curl_args(
    url: &str,
    method: &str,
    secs: &str,
    header_file: Option<&Path>,
    has_body: bool,
) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-sS".into(),
        "-L".into(),
        "-m".into(),
        secs.into(),
        "-X".into(),
        method.into(),
        "-w".into(),
        "\n%{http_code}".into(),
    ];
    if let Some(path) = header_file {
        args.push("-H".into());
        args.push(format!("@{}", path.display()));
    }
    if has_body {
        // curl does not read stdin as the request body unless told to; without
        // `--data-binary @-` a `-X POST` sends an empty body (providers reject it
        // with JSON EOF 400). `@-` streams from the stdin pipe so large payloads
        // never hit argv limits.
        args.push("--data-binary".into());
        args.push("@-".into());
    }
    args.push(url.into());
    args
}

fn https_via_curl(
    url: &str,
    method: &str,
    headers: &[(String, String)],
    body: Option<&str>,
    timeout: Duration,
) -> Result<Response, String> {
    let secs = timeout.as_secs().max(1).to_string();
    let has_ct = headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("content-type"));
    let need_headers = !headers.is_empty() || (body.is_some() && !has_ct);
    let (header_path, _header_guard) = if need_headers {
        let (path, guard) = write_curl_headers(headers, body)?;
        (Some(path), Some(guard))
    } else {
        (None, None)
    };
    let mut args = curl_args(url, method, &secs, header_path.as_deref(), body.is_some());
    // Response headers go to a private temp file (removed on every path).
    let (dump_path, _dump_guard) = write_curl_headers(&[], None)?;
    let _ = std::fs::write(&dump_path, b"");
    let url_arg = args.pop().unwrap_or_default();
    args.push("-D".into());
    args.push(dump_path.display().to_string());
    args.push(url_arg);
    let mut cmd = Command::new("curl");
    cmd.args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| {
        format!("spawn curl for https (install curl or use a local http endpoint): {e}")
    })?;
    if let Some(b) = body {
        if let Some(stdin) = child.stdin.as_mut() {
            stdin
                .write_all(b.as_bytes())
                .map_err(|e| format!("write curl stdin: {e}"))?;
        }
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("run curl: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("curl failed: {err}"));
    }
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let (body_text, code) = match text.rsplit_once('\n') {
        Some((b, c)) => (b.to_string(), c.trim().to_string()),
        None => (text, String::new()),
    };
    let status: u16 = code
        .parse()
        .map_err(|_| "curl output missing status code".to_string())?;
    let headers = std::fs::read_to_string(&dump_path)
        .map(|t| parse_header_block(&t))
        .unwrap_or_default();
    Ok(Response {
        status,
        body: body_text,
        headers,
    })
}

#[derive(Clone, Debug)]
pub struct CurlGetOptions {
    pub timeout: Duration,
    pub max_bytes: usize,
    pub allow_http: bool,
    pub headers: Vec<(String, String)>,
}

#[derive(Clone, Debug)]
pub struct CurlGetResult {
    pub status: u16,
    pub body: String,
    pub effective_url: String,
}

pub fn curl_get_scout_args(
    url: &str,
    timeout_secs: &str,
    max_bytes: usize,
    allow_http: bool,
    header_file: Option<&Path>,
) -> Vec<String> {
    let proto = if allow_http { "=http,https" } else { "=https" };
    let mut args: Vec<String> = vec![
        "-sS".into(),
        "-L".into(),
        "--proto".into(),
        proto.into(),
        "--proto-redir".into(),
        proto.into(),
        "--max-redirs".into(),
        "3".into(),
        "--max-filesize".into(),
        max_bytes.to_string(),
        "-m".into(),
        timeout_secs.into(),
        "-w".into(),
        "\n%{http_code}\n%{url_effective}".into(),
    ];
    if let Some(path) = header_file {
        args.push("-H".into());
        args.push(format!("@{}", path.display()));
    }
    args.push(url.into());
    args
}

/// GET through curl with strict protocol/redirect/size limits and effective-URL
/// reporting (used by the scout network layer). Headers still travel through
/// the private 0600 `-H @file` mechanism.
pub fn curl_get_scout(url: &str, opts: &CurlGetOptions) -> Result<CurlGetResult, String> {
    let secs = opts.timeout.as_secs().max(1).to_string();
    let (header_path, _header_guard) = if opts.headers.is_empty() {
        (None, None)
    } else {
        let (path, guard) = write_curl_headers(&opts.headers, None)?;
        (Some(path), Some(guard))
    };
    let args = curl_get_scout_args(
        url,
        &secs,
        opts.max_bytes,
        opts.allow_http,
        header_path.as_deref(),
    );
    let mut cmd = Command::new("curl");
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let out = cmd
        .output()
        .map_err(|e| format!("spawn curl for scout: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("curl failed: {err}"));
    }
    if out.stdout.len() > opts.max_bytes.saturating_add(4096) {
        return Err(format!(
            "scout response exceeded max_bytes ({})",
            opts.max_bytes
        ));
    }
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let mut parts = text.rsplitn(3, '\n');
    let effective_url = parts.next().unwrap_or("").trim().to_string();
    let code = parts.next().unwrap_or("").trim();
    let body = parts.next().unwrap_or("").to_string();
    let status: u16 = code
        .parse()
        .map_err(|_| "curl output missing scout status code".to_string())?;
    if body.len() > opts.max_bytes {
        return Err(format!(
            "scout response exceeded max_bytes ({})",
            opts.max_bytes
        ));
    }
    Ok(CurlGetResult {
        status,
        body,
        effective_url,
    })
}

pub fn request(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<&str>,
    timeout: Duration,
) -> Result<Response, String> {
    if url.starts_with("https://") {
        return https_via_curl(url, method, headers, body, timeout);
    }
    let parsed = parse_http_url(url)?;
    http_via_tcp(&parsed, method, headers, body, timeout)
}

pub fn get_json(
    url: &str,
    headers: &[(String, String)],
    timeout: Duration,
) -> Result<Response, String> {
    request("GET", url, headers, None, timeout)
}

pub fn post_json(
    url: &str,
    headers: &[(String, String)],
    body: &str,
    timeout: Duration,
) -> Result<Response, String> {
    request("POST", url, headers, Some(body), timeout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_urls() {
        let u = parse_http_url("http://127.0.0.1:11434/api/tags").unwrap();
        assert_eq!(u.host, "127.0.0.1");
        assert_eq!(u.port, 11434);
        assert_eq!(u.path, "/api/tags");
        let u = parse_http_url("http://localhost/v1/models").unwrap();
        assert_eq!(u.port, 80);
        assert!(parse_http_url("https://api.x.ai/v1/models").is_err());
        assert!(parse_http_url("ftp://x").is_err());
    }

    #[test]
    fn curl_path_returns_response_headers() {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut b = [0u8; 4096];
            let _ = s.read(&mut b);
            let _ = s.write_all(b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Bearer resource_metadata=\"x\"\r\nMcp-Session-Id: s-1\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
        });
        let r = https_via_curl(
            &format!("http://127.0.0.1:{port}/mcp"),
            "POST",
            &[(
                "Accept".into(),
                "application/json, text/event-stream".into(),
            )],
            Some("{}"),
            Duration::from_secs(10),
        )
        .unwrap();
        assert_eq!(r.status, 401);
        assert_eq!(r.header("mcp-session-id"), Some("s-1"));
        assert!(
            r.header("www-authenticate")
                .unwrap()
                .contains("resource_metadata")
        );
    }

    #[test]
    fn header_block_keeps_last_response_after_redirects() {
        let raw = "HTTP/1.1 302 Found\r\nLocation: /x\r\n\r\nHTTP/2 200\r\nMcp-Session-Id: abc\r\ncontent-type: text/event-stream\r\n\r\n";
        let h = parse_header_block(raw);
        let r = Response {
            status: 200,
            body: String::new(),
            headers: h,
        };
        assert_eq!(r.header("mcp-session-id"), Some("abc"));
        assert_eq!(r.header("Content-Type"), Some("text/event-stream"));
        assert_eq!(r.header("location"), None);
    }

    #[test]
    fn chunked_decoding() {
        let data = b"5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        assert_eq!(decode_chunked(data), b"hello world");
        let with_ext = b"3;foo=bar\r\nabc\r\n0\r\n\r\n";
        assert_eq!(decode_chunked(with_ext), b"abc");
    }

    #[test]
    fn curl_args_never_contain_secrets() {
        let tmp = tempfile::tempdir().unwrap();
        let headers = vec![
            (
                "Authorization".to_string(),
                "Bearer sk-test-SECRET".to_string(),
            ),
            ("x-api-key".to_string(), "sk-ant-SECRET".to_string()),
        ];
        let (path, guard) =
            write_curl_headers_in(tmp.path(), &headers, Some("{\"ok\":true}")).unwrap();
        let args = curl_args(
            "https://api.example.test/v1/chat/completions",
            "POST",
            "30",
            Some(&path),
            true,
        );
        for arg in &args {
            assert!(
                !arg.contains("SECRET"),
                "secret leaked into curl argv: {arg}"
            );
            assert!(
                !arg.contains("Authorization") && !arg.contains("x-api-key"),
                "header leaked into curl argv: {arg}"
            );
        }
        assert!(
            args.windows(2)
                .any(|w| w[0] == "-H" && w[1] == format!("@{}", path.display()))
        );
        assert!(args.contains(&"--data-binary".to_string()));
        assert!(args.contains(&"@-".to_string()));
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("Authorization: Bearer sk-test-SECRET"));
        assert!(content.contains("x-api-key: sk-ant-SECRET"));
        assert!(content.contains("Content-Type: application/json"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        drop(guard);
        assert!(!path.exists());
    }

    #[test]
    fn scout_curl_args_restrict_protocol_redirects_and_size() {
        let args = curl_get_scout_args("https://api.github.com/x", "20", 1_000_000, false, None);
        assert!(
            args.windows(2)
                .any(|w| w[0] == "--proto" && w[1] == "=https")
        );
        assert!(
            args.windows(2)
                .any(|w| w[0] == "--proto-redir" && w[1] == "=https")
        );
        assert!(
            args.windows(2)
                .any(|w| w[0] == "--max-redirs" && w[1] == "3")
        );
        assert!(
            args.windows(2)
                .any(|w| w[0] == "--max-filesize" && w[1] == "1000000")
        );
        assert!(
            args.windows(2)
                .any(|w| w[0] == "-w" && w[1].contains("%{url_effective}"))
        );
        let test_args = curl_get_scout_args("http://127.0.0.1:9/x", "5", 1234, true, None);
        assert!(
            test_args
                .windows(2)
                .any(|w| w[0] == "--proto" && w[1] == "=http,https")
        );
    }

    #[test]
    fn curl_header_file_guard_removes_file_on_drop() {
        let tmp = tempfile::tempdir().unwrap();
        let headers = vec![("X-Test".to_string(), "value".to_string())];
        let (path, guard) = write_curl_headers_in(tmp.path(), &headers, None).unwrap();
        assert!(path.is_file());
        drop(guard);
        assert!(!path.exists(), "header temp file leaked after guard drop");
    }
}
