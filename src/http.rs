//! Tiny HTTP client with no TLS dependency: plain HTTP uses std TcpStream
//! (the local-model case), HTTPS shells out to the system `curl` binary.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::process::{Command, Stdio};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub body: String,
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
        "{method} {} HTTP/1.1\r\nHost: {}:{}\r\nConnection: close\r\nAccept: application/json\r\n",
        url.path, url.host, url.port
    );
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
    })
}

fn https_via_curl(
    url: &str,
    method: &str,
    headers: &[(String, String)],
    body: Option<&str>,
    timeout: Duration,
) -> Result<Response, String> {
    let secs = timeout.as_secs().max(1).to_string();
    let mut cmd = Command::new("curl");
    cmd.args([
        "-sS",
        "-L",
        "-m",
        &secs,
        "-X",
        method,
        "-w",
        "\n%{http_code}",
    ])
    .arg(url)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    for (k, v) in headers {
        cmd.args(["-H", &format!("{k}: {v}")]);
    }
    let has_ct = headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("content-type"));
    if body.is_some() {
        // curl does not read stdin as the request body unless told to; without
        // `--data-binary @-` a `-X POST` sends an empty body (providers reject it
        // with JSON EOF 400). `@-` streams from the stdin pipe below so large
        // payloads never hit argv limits.
        cmd.args(["--data-binary", "@-"]);
        if !has_ct {
            cmd.args(["-H", "Content-Type: application/json"]);
        }
    }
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
    Ok(Response {
        status,
        body: body_text,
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
    fn chunked_decoding() {
        let data = b"5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        assert_eq!(decode_chunked(data), b"hello world");
        let with_ext = b"3;foo=bar\r\nabc\r\n0\r\n\r\n";
        assert_eq!(decode_chunked(with_ext), b"abc");
    }
}
