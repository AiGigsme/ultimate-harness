//! Hand-written SCIP (Code Intelligence Protocol) Protobuf reader and
//! verified-edge merger. No new crates: the tiny subset of the wire format we
//! need is decoded directly.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::{Ref, Symbol};

#[derive(Debug, Default)]
pub struct ScipStats {
    pub documents: usize,
    pub occurrences: usize,
    pub verified_refs: usize,
    pub definitions: usize,
}

#[derive(Debug)]
enum Val<'a> {
    Var(u64),
    Bytes(&'a [u8]),
    Fixed64(u64),
    Fixed32(u32),
}

fn read_varint(buf: &[u8], pos: &mut usize) -> Result<u64, String> {
    let mut out = 0u64;
    let mut shift = 0u32;
    while *pos < buf.len() && shift < 64 {
        let b = buf[*pos];
        *pos += 1;
        out |= ((b & 0x7f) as u64) << shift;
        if b & 0x80 == 0 {
            return Ok(out);
        }
        shift += 7;
    }
    Err("truncated protobuf varint".to_string())
}

fn parse_fields(buf: &[u8]) -> Result<Vec<(u32, Val<'_>)>, String> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < buf.len() {
        let key = read_varint(buf, &mut pos)?;
        let field = (key >> 3) as u32;
        let wire = (key & 7) as u8;
        let val = match wire {
            0 => Val::Var(read_varint(buf, &mut pos)?),
            1 => {
                if pos + 8 > buf.len() {
                    return Err("truncated fixed64".into());
                }
                let n = u64::from_le_bytes(buf[pos..pos + 8].try_into().unwrap());
                pos += 8;
                Val::Fixed64(n)
            }
            2 => {
                let len = read_varint(buf, &mut pos)? as usize;
                if pos + len > buf.len() {
                    return Err("truncated length-delimited field".into());
                }
                let b = &buf[pos..pos + len];
                pos += len;
                Val::Bytes(b)
            }
            5 => {
                if pos + 4 > buf.len() {
                    return Err("truncated fixed32".into());
                }
                let n = u32::from_le_bytes(buf[pos..pos + 4].try_into().unwrap());
                pos += 4;
                Val::Fixed32(n)
            }
            _ => return Err(format!("unsupported protobuf wire type {wire}")),
        };
        out.push((field, val));
    }
    Ok(out)
}

fn bytes_of<'a>(v: &'a Val<'_>) -> Option<&'a [u8]> {
    match v {
        Val::Bytes(b) => Some(b),
        _ => None,
    }
}

fn var(v: &Val<'_>) -> Option<u64> {
    match v {
        Val::Var(n) => Some(*n),
        Val::Fixed32(n) => Some(*n as u64),
        Val::Fixed64(n) => Some(*n),
        _ => None,
    }
}

/// Packed or unpacked repeated int32 (used by Occurrence.range).
fn push_ints(v: &Val<'_>, out: &mut Vec<i64>) -> Result<(), String> {
    match v {
        Val::Var(n) => {
            out.push(*n as i64);
        }
        Val::Bytes(b) => {
            let mut pos = 0usize;
            let mut p = 0usize;
            while pos < b.len() {
                let n = read_varint(b, &mut p)?;
                pos = p;
                out.push(n as i64);
            }
        }
        _ => {}
    }
    Ok(())
}

/// Map a SCIP symbol string to a friendly identifier
/// (`.../src/main/foo().` -> `foo`).
pub fn scip_symbol_name(symbol: &str) -> String {
    let seg = symbol.rsplit('/').next().unwrap_or(symbol);
    let seg = seg.split_whitespace().last().unwrap_or(seg);
    // Rust SCIP descriptors look like `impl#[AgentSession]run_site_tool().` or
    // `Struct#field.`; strip the container descriptor before the method/field
    // name so method callers match the Lite symbol name.
    let seg = if let Some(pos) = seg.rfind(']') {
        &seg[pos + 1..]
    } else if let Some(pos) = seg.rfind('#') {
        &seg[pos + 1..]
    } else {
        seg
    };
    let end = seg
        .find("().")
        .or_else(|| seg.find('('))
        .or_else(|| seg.find('#'))
        .or_else(|| seg.find('.'))
        .unwrap_or(seg.len());
    let name = &seg[..end];
    let name = name.trim_matches(|c: char| !(c.is_ascii_alphanumeric() || c == '_'));
    if name.is_empty() {
        symbol.to_string()
    } else {
        name.to_string()
    }
}

pub fn decode(bytes: &[u8]) -> Result<Vec<ScipDocument>, String> {
    let fields = parse_fields(bytes)?;
    let mut docs = Vec::new();
    for (field, val) in fields {
        if field == 2 {
            if let Some(b) = bytes_of(&val) {
                docs.push(decode_document(b)?);
            }
        }
    }
    Ok(docs)
}

#[derive(Debug, Default)]
pub struct ScipDocument {
    pub path: String,
    pub language: String,
    pub occurrences: Vec<ScipOccurrence>,
}

#[derive(Debug)]
pub struct ScipOccurrence {
    pub line: usize,
    pub symbol: String,
    pub roles: u64,
    pub enclosing_line: Option<usize>,
}

impl ScipOccurrence {
    pub fn is_definition(&self) -> bool {
        self.roles & 1 != 0
    }
    pub fn is_import(&self) -> bool {
        self.roles & 2 != 0
    }
}

fn decode_document(bytes: &[u8]) -> Result<ScipDocument, String> {
    let fields = parse_fields(bytes)?;
    let mut doc = ScipDocument::default();
    for (field, val) in fields {
        match field {
            1 => {
                if let Some(b) = bytes_of(&val) {
                    doc.path = String::from_utf8_lossy(b).to_string();
                    if let Some(p) = doc.path.strip_prefix("./") {
                        doc.path = p.to_string();
                    }
                }
            }
            2 => {
                if let Some(b) = bytes_of(&val) {
                    doc.occurrences.push(decode_occurrence(b)?);
                }
            }
            4 => {
                if let Some(b) = bytes_of(&val) {
                    doc.language = String::from_utf8_lossy(b).to_string();
                }
            }
            _ => {}
        }
    }
    Ok(doc)
}

fn decode_occurrence(bytes: &[u8]) -> Result<ScipOccurrence, String> {
    let fields = parse_fields(bytes)?;
    let mut range: Vec<i64> = Vec::new();
    let mut enclosing: Vec<i64> = Vec::new();
    let mut symbol = String::new();
    let mut roles = 0u64;
    for (field, val) in fields {
        match field {
            1 => push_ints(&val, &mut range)?,
            2 => {
                if let Some(b) = bytes_of(&val) {
                    symbol = String::from_utf8_lossy(b).to_string();
                }
            }
            3 => roles = var(&val).unwrap_or(0),
            6 => push_ints(&val, &mut enclosing)?,
            _ => {}
        }
    }
    let line = range.first().copied().unwrap_or(0).max(0) as usize + 1;
    let enclosing_line = enclosing.first().copied().map(|l| l.max(0) as usize + 1);
    Ok(ScipOccurrence {
        line,
        symbol,
        roles,
        enclosing_line,
    })
}

fn enclosing_symbol<'a>(
    file_syms: &[&'a Symbol],
    line: usize,
    exclude: &str,
) -> Option<&'a Symbol> {
    file_syms
        .iter()
        .copied()
        .filter(|s| {
            s.id != exclude
                && s.start_line <= line
                && line <= s.end_line.max(s.start_line)
                && !matches!(s.kind.as_str(), "module")
        })
        .min_by_key(|s| s.end_line.saturating_sub(s.start_line))
}

/// Merge SCIP occurrences into the Lite symbol/ref graph. Verified edges
/// replace unverified Lite guesses between the same symbol pair.
pub fn apply_scip(
    bytes: &[u8],
    symbols: &[Symbol],
    refs: &mut Vec<Ref>,
) -> Result<ScipStats, String> {
    let docs = decode(bytes)?;
    let mut stats = ScipStats {
        documents: docs.len(),
        ..Default::default()
    };
    let mut by_file_name: HashMap<(String, String), Vec<&Symbol>> = HashMap::new();
    let mut by_name: HashMap<String, Vec<&Symbol>> = HashMap::new();
    let mut file_syms: HashMap<String, Vec<&Symbol>> = HashMap::new();
    for s in symbols {
        by_file_name
            .entry((s.file.clone(), s.name.clone()))
            .or_default()
            .push(s);
        by_name.entry(s.name.clone()).or_default().push(s);
        file_syms.entry(s.file.clone()).or_default().push(s);
    }
    let mut verified_pairs: HashSet<(String, String)> = HashSet::new();
    let mut new_refs: Vec<Ref> = Vec::new();
    for doc in &docs {
        let Some(fsyms) = file_syms.get(&doc.path) else {
            // External document (dependency) — not part of this project map.
            stats.occurrences += doc.occurrences.len();
            continue;
        };
        for occ in &doc.occurrences {
            stats.occurrences += 1;
            let name = scip_symbol_name(&occ.symbol);
            if occ.is_definition() {
                stats.definitions += 1;
                continue;
            }
            let target = by_file_name
                .get(&(doc.path.clone(), name.clone()))
                .and_then(|v| v.first().copied())
                .or_else(|| {
                    by_name
                        .get(&name)
                        .filter(|v| v.len() == 1)
                        .and_then(|v| v.first().copied())
                });
            let Some(target) = target else {
                continue;
            };
            let from = enclosing_symbol(fsyms, occ.line, &target.id)
                .map(|s| s.id.clone())
                .unwrap_or_else(|| format!("file:{}", doc.path));
            if from == target.id {
                continue;
            }
            let exists = refs.iter_mut().find(|r| {
                r.file == doc.path && r.line == occ.line && r.from == from && r.to == target.id
            });
            if let Some(r) = exists {
                r.verified = true;
                verified_pairs.insert((from, target.id.clone()));
                continue;
            }
            // Try a same-pair Lite guess within the same enclosing line.
            let same_file_line = refs.iter_mut().find(|r| {
                r.file == doc.path
                    && r.from == from
                    && r.to == target.id
                    && (r.line == occ.line
                        || occ
                            .enclosing_line
                            .map(|l| r.line >= l && r.line <= occ.line)
                            .unwrap_or(false))
            });
            if let Some(r) = same_file_line {
                r.verified = true;
                verified_pairs.insert((from, target.id.clone()));
                continue;
            }
            let kind = if occ.is_import() {
                "imports"
            } else {
                "references"
            };
            if refs.iter().any(|r| {
                r.file == doc.path && r.line == occ.line && r.from == from && r.to == target.id
            }) {
                continue;
            }
            new_refs.push(Ref {
                from: from.clone(),
                to: target.id.clone(),
                kind: kind.to_string(),
                file: doc.path.clone(),
                line: occ.line,
                verified: true,
            });
            verified_pairs.insert((from, target.id.clone()));
        }
    }
    if !verified_pairs.is_empty() {
        refs.retain(|r| r.verified || !verified_pairs.contains(&(r.from.clone(), r.to.clone())));
    }
    // When SCIP covers a file it is the authoritative edge set for that file:
    // drop remaining unverified Lite guesses so status truthfully shows the
    // verified share (the final full-suite gate still protects against misses).
    let covered: HashSet<&str> = docs.iter().map(|d| d.path.as_str()).collect();
    if !covered.is_empty() {
        refs.retain(|r| r.verified || r.kind == "contains" || !covered.contains(r.file.as_str()));
    }
    refs.extend(new_refs);
    stats.verified_refs = refs.iter().filter(|r| r.verified).count();
    Ok(stats)
}

fn which(program: &str) -> Option<String> {
    if program.contains('/') {
        return Path::new(program).is_file().then(|| program.to_string());
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let p = dir.join(program);
        if p.is_file() {
            return Some(p.to_string_lossy().to_string());
        }
    }
    None
}

fn run_timeout(mut cmd: Command, timeout: Duration) -> Result<bool, String> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("spawn failed: {e}"))?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status.success()),
            Ok(None) if Instant::now() > deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("timed out after {}s", timeout.as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(format!("wait failed: {e}")),
        }
    }
}

/// Run the language's SCIP indexer when it is installed. Writes the `.scip`
/// file under the harness map directory and returns its bytes; missing tools
/// are not an error (Lite remains the fallback).
pub fn run_indexer(
    root: &Path,
    language: &str,
    out_path: &Path,
    timeout: Duration,
) -> Result<Option<Vec<u8>>, String> {
    if std::env::var("HARNESS_CODEMAP_NO_SCIP").ok().as_deref() == Some("1") {
        return Ok(None);
    }
    let (prog, args): (&str, Vec<String>) = match language {
        "rust" => (
            "rust-analyzer",
            vec![
                "scip".into(),
                "--output".into(),
                out_path.to_string_lossy().to_string(),
                root.to_string_lossy().to_string(),
            ],
        ),
        "python" => {
            let p = which("scip-python");
            if p.is_none() {
                return Ok(None);
            }
            (
                "scip-python",
                vec![
                    "index".into(),
                    "--output".into(),
                    out_path.to_string_lossy().to_string(),
                ],
            )
        }
        "typescript" | "javascript" => {
            let p = which("scip-typescript");
            if p.is_none() {
                return Ok(None);
            }
            (
                "scip-typescript",
                vec![
                    "index".into(),
                    "--output".into(),
                    out_path.to_string_lossy().to_string(),
                ],
            )
        }
        "go" => {
            if which("scip-go").is_none() {
                return Ok(None);
            }
            (
                "scip-go",
                vec!["--output".into(), out_path.to_string_lossy().to_string()],
            )
        }
        _ => return Ok(None),
    };
    if which(prog).is_none() {
        return Ok(None);
    }
    let _ = std::fs::remove_file(out_path);
    let mut cmd = Command::new(prog);
    cmd.args(&args).current_dir(root);
    let ok = run_timeout(cmd, timeout)?;
    if !ok {
        let _ = std::fs::remove_file(out_path);
        return Err(format!("{prog} scip exited non-zero"));
    }
    let data = std::fs::read(out_path)
        .map_err(|e| format!("read scip output {}: {e}", out_path.display()))?;
    let _ = std::fs::remove_file(out_path);
    if data.is_empty() {
        return Err("scip indexer produced an empty file".into());
    }
    Ok(Some(data))
}

/// Tiny protobuf encoder used only by tests to build a checked-in-style SCIP
/// fixture without new crates.
#[cfg(test)]
pub fn encode_varint(mut n: u64, out: &mut Vec<u8>) {
    loop {
        let mut b = (n & 0x7f) as u8;
        n >>= 7;
        if n != 0 {
            b |= 0x80;
        }
        out.push(b);
        if n == 0 {
            break;
        }
    }
}

#[cfg(test)]
pub fn encode_field_bytes(field: u32, data: &[u8], out: &mut Vec<u8>) {
    encode_varint(((field as u64) << 3) | 2, out);
    encode_varint(data.len() as u64, out);
    out.extend_from_slice(data);
}

#[cfg(test)]
pub fn encode_field_var(field: u32, val: u64, out: &mut Vec<u8>) {
    encode_varint((field as u64) << 3, out);
    encode_varint(val, out);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rust_scip_method_and_field_names() {
        assert_eq!(
            scip_symbol_name(
                "rust-analyzer cargo ultimate-harness 0.27.0 agent/impl#[AgentSession]run_site_tool()."
            ),
            "run_site_tool"
        );
        assert_eq!(
            scip_symbol_name("rust-analyzer cargo p 0.1.0 src/lib/Struct#field."),
            "field"
        );
        assert_eq!(
            scip_symbol_name("rust-analyzer cargo p 0.1.0 src/lib/impl#[Type]new()."),
            "new"
        );
    }

    #[test]
    fn decodes_checked_in_scip_fixture() {
        let bytes = include_bytes!("../../tests/fixtures/codemap/sample.scip");
        let docs = decode(bytes).unwrap();
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0].path, "src/main.rs");
        assert_eq!(docs[0].language, "rust");
        assert_eq!(docs[0].occurrences.len(), 2);
        assert!(docs[0].occurrences[0].is_definition());
        assert_eq!(scip_symbol_name(&docs[0].occurrences[0].symbol), "main");
        assert_eq!(docs[0].occurrences[1].line, 2);
        assert_eq!(scip_symbol_name(&docs[0].occurrences[1].symbol), "helper");
        assert!(!docs[0].occurrences[1].is_definition());
    }

    #[test]
    fn decodes_scip_documents_occurrences_and_roles() {
        // Document { relative_path = "src/main.rs", language_id = "rust",
        //   occurrences = [ range=[0,0,2], symbol=".../main().", roles=1 ],
        //                  range=[1,4,10], symbol=".../helper().", roles=8] }
        let mut occ1 = Vec::new();
        encode_field_bytes(1, &[0, 0, 2], &mut occ1);
        encode_field_bytes(
            2,
            b"rust-analyzer cargo probe 0.1.0 src/main/main().",
            &mut occ1,
        );
        encode_field_var(3, 1, &mut occ1);

        let mut occ2 = Vec::new();
        encode_field_bytes(1, &[1, 4, 10], &mut occ2);
        encode_field_bytes(
            2,
            b"rust-analyzer cargo probe 0.1.0 src/main/helper().",
            &mut occ2,
        );
        encode_field_var(3, 8, &mut occ2);

        let mut doc = Vec::new();
        encode_field_bytes(1, b"src/main.rs", &mut doc);
        encode_field_bytes(2, &occ1, &mut doc);
        encode_field_bytes(2, &occ2, &mut doc);
        encode_field_bytes(4, b"rust", &mut doc);

        let mut index = Vec::new();
        encode_field_bytes(2, &doc, &mut index);

        let docs = decode(&index).unwrap();
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0].path, "src/main.rs");
        assert_eq!(docs[0].language, "rust");
        assert_eq!(docs[0].occurrences.len(), 2);
        assert!(docs[0].occurrences[0].is_definition());
        assert_eq!(docs[0].occurrences[0].line, 1);
        assert_eq!(scip_symbol_name(&docs[0].occurrences[1].symbol), "helper");
        assert_eq!(docs[0].occurrences[1].line, 2);
        assert!(!docs[0].occurrences[1].is_definition());
    }

    #[test]
    fn merges_verified_edges_and_replaces_lite_guesses() {
        let symbols = vec![
            Symbol {
                id: "src/main.rs::function:::main".into(),
                name: "main".into(),
                kind: "function".into(),
                file: "src/main.rs".into(),
                start_line: 1,
                end_line: 4,
                container: String::new(),
                signature: "fn main()".into(),
                doc: String::new(),
                is_test: false,
            },
            Symbol {
                id: "src/main.rs::function:::helper".into(),
                name: "helper".into(),
                kind: "function".into(),
                file: "src/main.rs".into(),
                start_line: 6,
                end_line: 8,
                container: String::new(),
                signature: "fn helper()".into(),
                doc: String::new(),
                is_test: false,
            },
        ];
        let mut refs = vec![Ref {
            from: symbols[0].id.clone(),
            to: symbols[1].id.clone(),
            kind: "calls".into(),
            file: "src/main.rs".into(),
            line: 2,
            verified: false,
        }];
        let mut occ = Vec::new();
        encode_field_bytes(1, &[0, 0, 3], &mut occ);
        encode_field_bytes(
            2,
            b"rust-analyzer cargo probe 0.1.0 src/main/main().",
            &mut occ,
        );
        encode_field_var(3, 1, &mut occ);
        let mut call = Vec::new();
        encode_field_bytes(1, &[1, 4, 10], &mut call);
        encode_field_bytes(
            2,
            b"rust-analyzer cargo probe 0.1.0 src/main/helper().",
            &mut call,
        );
        encode_field_var(3, 8, &mut call);
        let mut doc = Vec::new();
        encode_field_bytes(1, b"src/main.rs", &mut doc);
        encode_field_bytes(2, &occ, &mut doc);
        encode_field_bytes(2, &call, &mut doc);
        let mut index = Vec::new();
        encode_field_bytes(2, &doc, &mut index);
        let stats = apply_scip(&index, &symbols, &mut refs).unwrap();
        assert_eq!(stats.documents, 1);
        assert_eq!(stats.verified_refs, 1);
        assert_eq!(refs.len(), 1);
        assert!(refs[0].verified);
        assert_eq!(refs[0].kind, "calls");
    }
}
