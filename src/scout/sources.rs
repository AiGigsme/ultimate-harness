//! Structured metadata sources for Scout. Every field comes from documented
//! JSON API fields; HTML is never parsed.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::scout::net::{ScoutNet, parse_url_scheme_host, scout_get};
use crate::util::truncate_chars;

pub const ALL_SOURCES: &[&str] = &["github", "crates", "npm", "pypi", "hn", "searxng"];

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct RawHit {
    pub source: String,
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub stars: u64,
    #[serde(default)]
    pub last_activity: String,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub declared_license: Option<String>,
}

/// Small local percent-encoder (RFC 3986 unreserved characters left as-is).
pub fn percent_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'.' | b'_' | b'~') {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn str_field(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string()
}

fn opt_license(v: &Value, key: &str) -> Option<String> {
    let raw = v.get(key).and_then(|x| x.as_str()).unwrap_or("").trim();
    if raw.is_empty()
        || raw.eq_ignore_ascii_case("noassertion")
        || raw.eq_ignore_ascii_case("unknown")
    {
        None
    } else {
        Some(raw.to_string())
    }
}

fn is_github_repo_url(url: &str) -> bool {
    match parse_url_scheme_host(url) {
        Some((scheme, host)) if scheme == "https" && host == "github.com" => {
            let path = url.splitn(4, '/').nth(3).unwrap_or("");
            let mut parts = path.split('/').filter(|p| !p.is_empty());
            parts.next().is_some() && parts.next().is_some()
        }
        _ => false,
    }
}

pub fn parse_github_search(body: &str) -> Result<Vec<RawHit>, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("github JSON: {e}"))?;
    let items = v
        .get("items")
        .and_then(|x| x.as_array())
        .ok_or("github JSON: missing items array")?;
    let mut out = Vec::new();
    for item in items {
        let name = {
            let full = str_field(item, "full_name");
            if full.is_empty() {
                str_field(item, "name")
            } else {
                full
            }
        };
        let url = str_field(item, "html_url");
        if url.is_empty() {
            continue;
        }
        out.push(RawHit {
            source: "github".into(),
            name: truncate_chars(&name, 200),
            url,
            description: truncate_chars(str_field(item, "description").trim(), 1000),
            stars: item
                .get("stargazers_count")
                .and_then(|x| x.as_u64())
                .unwrap_or(0),
            last_activity: str_field(item, "pushed_at"),
            archived: item
                .get("archived")
                .and_then(|x| x.as_bool())
                .unwrap_or(false),
            language: str_field(item, "language"),
            declared_license: item
                .get("license")
                .and_then(|l| l.get("spdx_id"))
                .and_then(|x| x.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| {
                    !s.is_empty()
                        && !s.eq_ignore_ascii_case("noassertion")
                        && !s.eq_ignore_ascii_case("unknown")
                }),
        });
    }
    Ok(out)
}

pub fn parse_crates_search(body: &str) -> Result<Vec<RawHit>, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("crates JSON: {e}"))?;
    let crates = v
        .get("crates")
        .and_then(|x| x.as_array())
        .ok_or("crates JSON: missing crates array")?;
    let mut out = Vec::new();
    for item in crates {
        let name = str_field(item, "name");
        if name.is_empty() {
            continue;
        }
        let repo = str_field(item, "repository");
        let url = if repo.starts_with("https://github.com/") {
            repo
        } else {
            format!("https://crates.io/crates/{name}")
        };
        out.push(RawHit {
            source: "crates".into(),
            name: truncate_chars(&name, 200),
            url,
            description: truncate_chars(str_field(item, "description").trim(), 1000),
            stars: item.get("downloads").and_then(|x| x.as_u64()).unwrap_or(0),
            last_activity: str_field(item, "updated_at"),
            archived: false,
            language: "Rust".into(),
            declared_license: opt_license(item, "license"),
        });
    }
    Ok(out)
}

pub fn parse_npm_search(body: &str) -> Result<Vec<RawHit>, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("npm JSON: {e}"))?;
    let objects = v
        .get("objects")
        .and_then(|x| x.as_array())
        .ok_or("npm JSON: missing objects array")?;
    let mut out = Vec::new();
    for obj in objects {
        let pkg = match obj.get("package") {
            Some(p) => p,
            None => continue,
        };
        let name = str_field(pkg, "name");
        if name.is_empty() {
            continue;
        }
        let repo = pkg
            .get("links")
            .map(|l| str_field(l, "repository"))
            .unwrap_or_default();
        let url = if repo.starts_with("https://github.com/") {
            repo
        } else {
            let npm = pkg
                .get("links")
                .map(|l| str_field(l, "npm"))
                .unwrap_or_default();
            if npm.is_empty() {
                format!("https://www.npmjs.com/package/{name}")
            } else {
                npm
            }
        };
        out.push(RawHit {
            source: "npm".into(),
            name: truncate_chars(&name, 200),
            url,
            description: truncate_chars(str_field(pkg, "description").trim(), 1000),
            stars: 0,
            last_activity: str_field(pkg, "date"),
            archived: false,
            language: "JavaScript".into(),
            declared_license: opt_license(pkg, "license"),
        });
    }
    Ok(out)
}

pub fn parse_pypi_package(body: &str) -> Result<RawHit, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("pypi JSON: {e}"))?;
    let info = v.get("info").ok_or("pypi JSON: missing info object")?;
    let name = str_field(info, "name");
    if name.is_empty() {
        return Err("pypi JSON: missing info.name".into());
    }
    let mut url = String::new();
    if let Some(project_urls) = info.get("project_urls").and_then(|x| x.as_object()) {
        for (_, v) in project_urls {
            if let Some(s) = v.as_str() {
                if s.starts_with("https://github.com/") {
                    url = s.to_string();
                    break;
                }
            }
        }
    }
    if url.is_empty() {
        url = str_field(info, "package_url");
    }
    if url.is_empty() {
        url = format!("https://pypi.org/project/{name}/");
    }
    Ok(RawHit {
        source: "pypi".into(),
        name: truncate_chars(&name, 200),
        url,
        description: truncate_chars(str_field(info, "summary").trim(), 1000),
        stars: 0,
        last_activity: String::new(),
        archived: false,
        language: "Python".into(),
        declared_license: opt_license(info, "license"),
    })
}

pub fn parse_hn_search(body: &str) -> Result<Vec<RawHit>, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("hn JSON: {e}"))?;
    let hits = v
        .get("hits")
        .and_then(|x| x.as_array())
        .ok_or("hn JSON: missing hits array")?;
    let mut out = Vec::new();
    for h in hits {
        let url = str_field(h, "url");
        if !is_github_repo_url(&url) {
            continue;
        }
        let title = str_field(h, "title");
        out.push(RawHit {
            source: "hn".into(),
            name: truncate_chars(&title, 200),
            url,
            description: truncate_chars(&title, 500),
            stars: h.get("points").and_then(|x| x.as_u64()).unwrap_or(0),
            last_activity: str_field(h, "created_at"),
            archived: false,
            language: String::new(),
            declared_license: None,
        });
    }
    Ok(out)
}

pub fn parse_searxng_search(body: &str) -> Result<Vec<RawHit>, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("searxng JSON: {e}"))?;
    let results = v
        .get("results")
        .and_then(|x| x.as_array())
        .ok_or("searxng JSON: missing results array")?;
    let mut out = Vec::new();
    for r in results {
        let url = str_field(r, "url");
        if !is_github_repo_url(&url) {
            continue;
        }
        out.push(RawHit {
            source: "searxng".into(),
            name: truncate_chars(&str_field(r, "title"), 200),
            url,
            description: truncate_chars(str_field(r, "content").trim(), 1000),
            stars: 0,
            last_activity: String::new(),
            archived: false,
            language: String::new(),
            declared_license: None,
        });
    }
    Ok(out)
}

fn ensure_limit(mut hits: Vec<RawHit>, limit: usize) -> Vec<RawHit> {
    hits.truncate(limit.max(1));
    hits
}

pub fn search_source(
    source: &str,
    query: &str,
    limit: usize,
    net: &ScoutNet,
) -> Result<Vec<RawHit>, String> {
    let n = limit.clamp(1, 100);
    let q = percent_encode(query.trim());
    match source {
        "github" => {
            let url = net.source_url(
                "github",
                &format!("search/repositories?q={q}+archived:false&sort=stars&per_page={n}"),
            );
            let res = scout_get(&url, net)?;
            Ok(ensure_limit(parse_github_search(&res.body)?, n))
        }
        "crates" => {
            let url = net.source_url("crates", &format!("api/v1/crates?q={q}&per_page={n}"));
            let res = scout_get(&url, net)?;
            Ok(ensure_limit(parse_crates_search(&res.body)?, n))
        }
        "npm" => {
            let url = net.source_url("npm", &format!("-/v1/search?text={q}&size={n}"));
            let res = scout_get(&url, net)?;
            Ok(ensure_limit(parse_npm_search(&res.body)?, n))
        }
        "pypi" => {
            let name = query.split_whitespace().next().unwrap_or("");
            if name.is_empty() {
                return Ok(Vec::new());
            }
            let url = net.source_url("pypi", &format!("pypi/{}/json", percent_encode(name)));
            let res = scout_get(&url, net)?;
            Ok(vec![parse_pypi_package(&res.body)?])
        }
        "hn" => {
            let url = net.source_url(
                "hn",
                &format!("api/v1/search?query={q}&tags=story&numericFilters=points%3E50"),
            );
            let res = scout_get(&url, net)?;
            Ok(ensure_limit(parse_hn_search(&res.body)?, n))
        }
        "searxng" => {
            let base = net.source_base("searxng");
            if base.trim().is_empty() {
                return Ok(Vec::new());
            }
            let url = format!("{}/search?q={q}&format=json", base.trim_end_matches('/'));
            let res = scout_get(&url, net)?;
            Ok(ensure_limit(parse_searxng_search(&res.body)?, n))
        }
        other => Err(format!("unknown scout source `{other}`")),
    }
}

pub fn search_sources(
    sources: &[String],
    query: &str,
    limit: usize,
    net: &ScoutNet,
    unique_only: bool,
) -> Vec<(String, Result<Vec<RawHit>, String>)> {
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for s in sources {
        let s = s.trim().to_ascii_lowercase();
        if unique_only && !seen.insert(s.clone()) {
            continue;
        }
        if !ALL_SOURCES.contains(&s.as_str()) {
            continue;
        }
        let res = search_source(&s, query, limit, net);
        out.push((s, res));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/scout")
            .join(name);
        std::fs::read_to_string(path).unwrap()
    }

    #[test]
    fn github_fixture_parses_structured_fields() {
        let hits = parse_github_search(&fixture("github_search.json")).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].source, "github");
        assert_eq!(hits[0].name, "acme/pdf-reader");
        assert_eq!(hits[0].url, "https://github.com/acme/pdf-reader");
        assert_eq!(hits[0].stars, 123);
        assert_eq!(hits[0].last_activity, "2026-11-01T00:00:00Z");
        assert!(!hits[0].archived);
        assert_eq!(hits[0].language, "Rust");
        assert_eq!(hits[0].declared_license.as_deref(), Some("MIT"));
        assert!(hits[1].archived);
        assert!(hits[1].declared_license.is_none());
    }

    #[test]
    fn crates_fixture_parses_and_prefers_github_repository() {
        let hits = parse_crates_search(&fixture("crates_search.json")).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "pdf-extract");
        assert_eq!(hits[0].url, "https://github.com/acme/pdf-extract");
        assert_eq!(hits[0].stars, 5000);
        assert_eq!(hits[0].language, "Rust");
    }

    #[test]
    fn npm_fixture_parses_structured_fields() {
        let hits = parse_npm_search(&fixture("npm_search.json")).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].source, "npm");
        assert_eq!(hits[0].name, "pdf-parse");
        assert_eq!(hits[0].url, "https://github.com/acme/pdf-parse");
        assert_eq!(hits[0].last_activity, "2026-09-01T00:00:00Z");
        assert_eq!(hits[0].declared_license.as_deref(), Some("MIT"));
    }

    #[test]
    fn pypi_fixture_parses_lookup() {
        let hit = parse_pypi_package(&fixture("pypi_package.json")).unwrap();
        assert_eq!(hit.source, "pypi");
        assert_eq!(hit.name, "pypdf");
        assert_eq!(hit.url, "https://github.com/acme/pypdf");
        assert_eq!(hit.language, "Python");
        assert_eq!(hit.declared_license.as_deref(), Some("BSD-3-Clause"));
    }

    #[test]
    fn hn_fixture_keeps_only_github_repo_links() {
        let hits = parse_hn_search(&fixture("hn_search.json")).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].source, "hn");
        assert_eq!(hits[0].name, "Show HN: PDF reader");
        assert_eq!(hits[0].url, "https://github.com/acme/pdf-reader");
        assert_eq!(hits[0].stars, 180);
    }

    #[test]
    fn searxng_fixture_keeps_only_github_repo_links() {
        let hits = parse_searxng_search(&fixture("searxng_search.json")).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].source, "searxng");
        assert_eq!(hits[0].url, "https://github.com/acme/pdf-tool");
    }

    #[test]
    fn malformed_json_returns_err_without_panicking() {
        for (src, body) in [
            ("github", "{not json"),
            ("crates", "[1,2,3]"),
            ("npm", "{\"objects\":\"bad\"}"),
            ("pypi", "{\"info\":null}"),
            ("hn", "not-json"),
            ("searxng", "{\"results\":42}"),
        ] {
            let r = match src {
                "github" => parse_github_search(body).map(|_| ()),
                "crates" => parse_crates_search(body).map(|_| ()),
                "npm" => parse_npm_search(body).map(|_| ()),
                "pypi" => parse_pypi_package(body).map(|_| ()),
                "hn" => parse_hn_search(body).map(|_| ()),
                "searxng" => parse_searxng_search(body).map(|_| ()),
                _ => unreachable!(),
            };
            assert!(r.is_err(), "{src} should reject malformed JSON");
        }
    }

    #[test]
    fn percent_encoder_handles_queries() {
        assert_eq!(
            percent_encode("pdf reader & rust"),
            "pdf%20reader%20%26%20rust"
        );
        assert_eq!(percent_encode("a-b_c.d~"), "a-b_c.d~");
    }
}
