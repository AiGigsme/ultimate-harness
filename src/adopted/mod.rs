//! Adopted tools lifecycle (v0.17): manifest validation, snapshot registry,
//! sandboxed launch, evidence, decisions, and probation/adopt/retire flows.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Component, Path};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ManifestNeeds {
    #[serde(default)]
    pub network: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ToolManifest {
    pub manifest_version: u32,
    pub name: String,
    pub kind: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub needs: ManifestNeeds,
    pub test_command: String,
    pub description: String,
}

pub const MANIFEST_FILE: &str = "uh-tool.json";
pub const MANIFEST_PROMPT: &str = "This is an origin (promoted Candidate) plan. The built project MUST contain uh-tool.json at its root in this exact format (no extra fields): {\"manifest_version\":1,\"name\":\"short-name\",\"kind\":\"mcp_stdio|cli\",\"command\":\"node|python3|deno|bun or ./relative/path\",\"args\":[\"dist/server.js\"],\"needs\":{\"network\":false},\"test_command\":\"npm test\",\"description\":\"<=300 chars\"}. Write uh-tool.json at the project root describing how UH launches the result (see the manifest format); the launch must work offline unless a listed need requires network.";

pub fn valid_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn is_runtime(command: &str) -> bool {
    matches!(command, "node" | "python3" | "deno" | "bun")
}

fn is_forbidden_shell(command: &str) -> bool {
    let base = Path::new(command)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(command)
        .to_ascii_lowercase();
    matches!(base.as_str(), "sh" | "bash" | "zsh" | "env" | "sudo")
}

fn has_parent_escape(path: &str) -> bool {
    Path::new(path).components().any(|c| {
        matches!(
            c,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    })
}

fn looks_path_like(arg: &str) -> bool {
    !arg.starts_with('-')
        && (arg.contains('/') || arg.starts_with('.') || Path::new(arg).extension().is_some())
}

/// Validate a parsed manifest against a project root. All paths must resolve
/// inside the project; interpreters cannot be invoked with inline code, and
/// shell wrappers are forbidden.
pub fn validate_manifest(manifest: &ToolManifest, project_dir: &Path) -> Result<(), String> {
    if manifest.manifest_version != 1 {
        return Err(format!(
            "unsupported manifest_version {} (only 1 is supported)",
            manifest.manifest_version
        ));
    }
    if !valid_tool_name(&manifest.name) {
        return Err(format!(
            "invalid tool name `{}` (expected [a-z0-9-]{{1,40}})",
            manifest.name
        ));
    }
    if !matches!(manifest.kind.as_str(), "mcp_stdio" | "cli") {
        return Err(format!(
            "invalid kind `{}` (expected mcp_stdio or cli)",
            manifest.kind
        ));
    }
    if manifest.description.trim().is_empty() || manifest.description.chars().count() > 300 {
        return Err("description must be 1..=300 chars".to_string());
    }
    let test_cmd = manifest.test_command.trim();
    if test_cmd.is_empty()
        || test_cmd.contains('\n')
        || test_cmd.contains('\r')
        || test_cmd.chars().count() > 2000
    {
        return Err("test_command must be one non-empty line <= 2000 chars".to_string());
    }
    let project_canon = fs::canonicalize(project_dir)
        .map_err(|e| format!("project dir {}: {e}", project_dir.display()))?;
    let cmd = manifest.command.trim();
    if cmd.is_empty() {
        return Err("command is required".to_string());
    }
    if is_forbidden_shell(cmd) {
        return Err(format!(
            "command `{cmd}` is forbidden (sh/bash/zsh/env/sudo cannot launch adopted tools)"
        ));
    }
    if manifest.kind == "cli" {
        if is_runtime(cmd) || Path::new(cmd).is_absolute() || has_parent_escape(cmd) {
            return Err("cli kind command must be a relative path inside the project".to_string());
        }
        let target = project_canon.join(cmd);
        let canon = fs::canonicalize(&target)
            .map_err(|e| format!("cli command `{cmd}` does not resolve inside project: {e}"))?;
        if !canon.starts_with(&project_canon) || !canon.is_file() {
            return Err(format!(
                "cli command `{cmd}` must resolve to a file inside the project"
            ));
        }
    } else if !is_runtime(cmd) {
        let raw = Path::new(cmd);
        let target = if raw.is_absolute() {
            raw.to_path_buf()
        } else {
            if has_parent_escape(cmd) {
                return Err(format!("command `{cmd}` escapes the project"));
            }
            project_canon.join(raw)
        };
        let canon = fs::canonicalize(&target)
            .map_err(|e| format!("command `{cmd}` does not resolve inside project: {e}"))?;
        if !canon.starts_with(&project_canon) || !canon.is_file() {
            return Err(format!(
                "command `{cmd}` must resolve to a file inside the project"
            ));
        }
    }
    for arg in &manifest.args {
        if matches!(arg.as_str(), "-c" | "-e" | "--eval") {
            return Err(format!(
                "arg `{arg}` is forbidden for adopted tool interpreters"
            ));
        }
        if looks_path_like(arg) {
            let raw = Path::new(arg);
            if raw.is_absolute() {
                let canon = fs::canonicalize(raw)
                    .map_err(|e| format!("arg path `{arg}` is invalid: {e}"))?;
                if !canon.starts_with(&project_canon) {
                    return Err(format!("arg path `{arg}` is outside the project"));
                }
            } else {
                if has_parent_escape(arg) {
                    return Err(format!("arg path `{arg}` escapes the project"));
                }
                let joined = project_canon.join(raw);
                if joined.exists() {
                    let canon = fs::canonicalize(&joined)
                        .map_err(|e| format!("arg path `{arg}` is invalid: {e}"))?;
                    if !canon.starts_with(&project_canon) {
                        return Err(format!("arg path `{arg}` is outside the project"));
                    }
                } else if arg.contains('/') || arg.starts_with('.') {
                    return Err(format!(
                        "arg path `{arg}` does not exist inside the project"
                    ));
                }
            }
        }
    }
    Ok(())
}

pub fn parse_manifest(text: &str, project_dir: &Path) -> Result<ToolManifest, String> {
    let manifest: ToolManifest =
        serde_json::from_str(text).map_err(|e| format!("invalid {MANIFEST_FILE}: {e}"))?;
    validate_manifest(&manifest, project_dir)?;
    Ok(manifest)
}

pub fn load_manifest(project_dir: &Path) -> Result<ToolManifest, String> {
    let path = project_dir.join(MANIFEST_FILE);
    let text = fs::read_to_string(&path)
        .map_err(|e| format!("{MANIFEST_FILE} not found at {}: {e}", path.display()))?;
    parse_manifest(&text, project_dir)
}

pub fn cli_dispatch(args: &[String]) -> i32 {
    match args.first().map(|s| s.as_str()) {
        Some("check-manifest") => cli_check_manifest(&args[1..]),
        Some("--help") | Some("-h") | None => {
            println!(
                "USAGE: uh adopted check-manifest <dir> [--json]\n\nAdopted tool lifecycle commands (see `uh adopted --help` in v0.17)."
            );
            0
        }
        Some(other) => {
            crate::ui::err(&format!("unknown adopted subcommand `{other}`"));
            2
        }
    }
}

pub fn cli_check_manifest(args: &[String]) -> i32 {
    let mut json_out = false;
    let mut dir: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--help" | "-h" => {
                println!(
                    "USAGE: uh adopted check-manifest <dir> [--json]\n\nValidate uh-tool.json in a built project (strict schema, confined paths, no shell wrappers or inline interpreter code)."
                );
                return 0;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            a if a.starts_with('-') => {
                crate::ui::err(&format!("unknown option `{a}`"));
                return 2;
            }
            other => {
                if dir.is_none() {
                    dir = Some(other.to_string());
                }
                i += 1;
            }
        }
    }
    let dir = dir.unwrap_or_else(|| ".".to_string());
    match load_manifest(Path::new(&dir)) {
        Ok(m) => {
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({"ok": true, "manifest": m}))
                        .unwrap_or_else(|_| "{}".into())
                );
            } else {
                crate::ui::ok(&format!(
                    "Manifest OK: name={} kind={} command={} network={}",
                    m.name, m.kind, m.command, m.needs.network
                ));
            }
            0
        }
        Err(e) => {
            crate::ui::err(&e);
            1
        }
    }
}

#[cfg(test)]
mod manifest_tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    fn setup() -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("dist")).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("dist/server.js"), "console.log('ok');").unwrap();
        fs::write(root.join("tool.sh"), "#!/bin/sh\necho ok\n").unwrap();
        (tmp, root)
    }

    fn base() -> serde_json::Value {
        json!({
            "manifest_version": 1,
            "name": "pdf-text",
            "kind": "mcp_stdio",
            "command": "node",
            "args": ["dist/server.js"],
            "needs": {"network": false},
            "test_command": "npm test",
            "description": "Extract text from local PDF files"
        })
    }

    fn check(root: &Path, value: serde_json::Value) -> Result<ToolManifest, String> {
        parse_manifest(&value.to_string(), root)
    }

    #[test]
    fn validates_valid_manifests_and_rejects_each_rule() {
        let (_tmp, root) = setup();
        let ok = check(&root, base()).unwrap();
        assert_eq!(ok.name, "pdf-text");
        // Valid cli kind with relative inside path.
        let mut v = base();
        v["kind"] = json!("cli");
        v["command"] = json!("tool.sh");
        v["args"] = json!(["arg1"]);
        let cli = check(&root, v.clone()).unwrap();
        assert_eq!(cli.kind, "cli");
        // Unknown field rejected.
        let mut bad = base();
        bad["extra"] = json!(1);
        assert!(check(&root, bad).unwrap_err().contains("unknown field"));
        // Every rejection rule.
        let cases: Vec<serde_json::Value> = vec![
            {
                let mut v = base();
                v["manifest_version"] = json!(2);
                v
            },
            {
                let mut v = base();
                v["name"] = json!("Bad_Name");
                v
            },
            {
                let mut v = base();
                v["kind"] = json!("http");
                v
            },
            {
                let mut v = base();
                v["description"] = json!("x".repeat(301));
                v
            },
            {
                let mut v = base();
                v["test_command"] = json!("a\nb");
                v
            },
            {
                let mut v = base();
                v["command"] = json!("sh");
                v
            },
            {
                let mut v = base();
                v["command"] = json!("/bin/bash");
                v
            },
            {
                let mut v = base();
                v["command"] = json!("env");
                v
            },
            {
                let mut v = base();
                v["command"] = json!("sudo");
                v
            },
            {
                let mut v = base();
                v["command"] = json!("/usr/bin/node");
                v
            },
            {
                let mut v = base();
                v["command"] = json!("../outside");
                v
            },
            {
                let mut v = base();
                v["args"] = json!(["-e", "console.log(1)"]);
                v
            },
            {
                let mut v = base();
                v["args"] = json!(["-c", "x"]);
                v
            },
            {
                let mut v = base();
                v["args"] = json!(["--eval", "x"]);
                v
            },
            {
                let mut v = base();
                v["args"] = json!(["../outside.js"]);
                v
            },
            {
                let mut v = base();
                v["args"] = json!(["/etc/passwd"]);
                v
            },
            {
                let mut v = base();
                v["args"] = json!(["dist/missing.js"]);
                v
            },
            {
                let mut v = v.clone();
                v["kind"] = json!("cli");
                v["command"] = json!("node");
                v
            },
            {
                let mut v = v.clone();
                v["kind"] = json!("cli");
                v["command"] = json!("/bin/true");
                v
            },
        ];
        for (i, bad) in cases.into_iter().enumerate() {
            assert!(check(&root, bad).is_err(), "case {i} should be rejected");
        }
        // Missing manifest file error.
        assert!(load_manifest(&root.join("nope")).is_err());
    }
}
