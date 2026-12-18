//! Lifecycle hooks: user/project shell commands attached to harness events.
//!
//! Project hooks are never run for an untrusted workspace; trust is stored
//! per-user outside the repo (`uh trust`). A failing `pre_tool` hook blocks the
//! tool call. A failing `pre_build` hook blocks the command step.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;

use crate::config::HarnessPaths;
use crate::util::{head_tail_chars, truncate_chars};

pub const ALL_EVENTS: &[&str] = &[
    "session_start",
    "session_end",
    "pre_tool",
    "post_tool",
    "post_edit",
    "pre_build",
    "post_build",
];

fn default_enabled() -> bool {
    true
}
fn default_timeout() -> u64 {
    30
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Hook {
    pub event: String,
    pub command: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct HooksFile {
    #[serde(default)]
    pub hooks: Vec<Hook>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HookResult {
    pub event: String,
    pub command: String,
    pub ok: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Clone, Debug, Default)]
pub struct HookOutcome {
    pub results: Vec<HookResult>,
    pub skipped_untrusted: usize,
    pub error: Option<String>,
}

impl HookOutcome {
    pub fn ran(&self) -> bool {
        !self.results.is_empty()
    }

    pub fn blocked(&self) -> bool {
        self.results.iter().any(|r| !r.ok)
    }

    pub fn format_results(&self) -> String {
        let mut lines = Vec::new();
        for r in &self.results {
            let status = if r.ok { "ok" } else { "failed" };
            lines.push(format!("hook {} [{}]: {}", r.event, status, r.command));
            if !r.stdout.trim().is_empty() {
                lines.push(format!(
                    "  stdout: {}",
                    truncate_chars(r.stdout.trim(), 1200)
                ));
            }
            if !r.stderr.trim().is_empty() {
                lines.push(format!(
                    "  stderr: {}",
                    truncate_chars(r.stderr.trim(), 1200)
                ));
            }
        }
        lines.join("\n")
    }
}

pub fn load_hooks(paths: &HarnessPaths) -> Result<HooksFile, String> {
    if !paths.hooks.is_file() {
        return Ok(HooksFile::default());
    }
    let text = fs::read_to_string(&paths.hooks)
        .map_err(|e| format!("read {}: {e}", paths.hooks.display()))?;
    if text.trim().is_empty() {
        return Ok(HooksFile::default());
    }
    serde_json::from_str::<HooksFile>(&text)
        .map_err(|e| format!("invalid {}: {e}", paths.hooks.display()))
}

pub fn save_hooks(paths: &HarnessPaths, file: &HooksFile) -> Result<(), String> {
    let text = serde_json::to_string_pretty(file).map_err(|e| e.to_string())?;
    crate::util::write_atomic(&paths.hooks, format!("{text}\n").as_bytes())
}

/// Run hooks with the default unsandboxed context (used by tests and direct callers).
pub fn run_event(paths: &HarnessPaths, event: &str, extra: &Value, trusted: bool) -> HookOutcome {
    run_event_in(
        paths,
        event,
        extra,
        trusted,
        &crate::sandbox::ResolvedSandbox::unsandboxed(),
    )
}

/// Run all hooks registered for `event` inside the given sandbox. Never panics
/// and never runs untrusted hooks.
pub fn run_event_in(
    paths: &HarnessPaths,
    event: &str,
    extra: &Value,
    trusted: bool,
    sandbox: &crate::sandbox::ResolvedSandbox,
) -> HookOutcome {
    let mut outcome = HookOutcome::default();
    let file = match load_hooks(paths) {
        Ok(f) => f,
        Err(e) => {
            outcome.error = Some(e);
            return outcome;
        }
    };
    for hook in file.hooks.iter().filter(|h| h.enabled && h.event == event) {
        if !trusted {
            outcome.skipped_untrusted += 1;
            continue;
        }
        let payload = json!({
            "event": event,
            "workspace": paths.root.to_string_lossy(),
            "data": extra,
        });
        let payload_text = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string());
        let timeout = hook.timeout_secs.clamp(1, 600);
        let out = crate::exec::run_shell_sandboxed(
            &paths.root,
            &hook.command,
            timeout,
            false,
            Some(&payload_text),
            &[("HARNESS_EVENT", event)],
            sandbox,
        );
        outcome.results.push(HookResult {
            event: event.to_string(),
            command: hook.command.clone(),
            ok: out.success(),
            exit_code: out.exit_code,
            timed_out: out.timed_out,
            stdout: head_tail_chars(&out.stdout, 4000, 4000),
            stderr: head_tail_chars(&out.stderr, 4000, 4000),
        });
    }
    outcome
}

/// Human-readable note for skipped hooks (logged once per session by callers).
pub fn untrusted_note(outcome: &HookOutcome) -> Option<String> {
    if outcome.skipped_untrusted > 0 {
        Some(format!(
            "{} project hook(s) skipped because this workspace is not trusted. Run `uh trust` to enable .harness/hooks.json hooks.",
            outcome.skipped_untrusted
        ))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, HarnessPaths) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let paths = HarnessPaths::new(&root);
        fs::create_dir_all(&paths.dir).unwrap();
        (tmp, paths)
    }

    #[test]
    fn untrusted_hooks_are_skipped_and_trusted_ones_run() {
        let (_tmp, paths) = setup();
        let file = HooksFile {
            hooks: vec![
                Hook {
                    event: "post_tool".into(),
                    command: "cat >/dev/null; echo hooked:$HARNESS_EVENT".into(),
                    enabled: true,
                    timeout_secs: 5,
                },
                Hook {
                    event: "pre_tool".into(),
                    command: "exit 7".into(),
                    enabled: true,
                    timeout_secs: 5,
                },
            ],
        };
        save_hooks(&paths, &file).unwrap();
        let skipped = run_event(&paths, "post_tool", &json!({}), false);
        assert_eq!(skipped.skipped_untrusted, 1);
        assert!(!skipped.ran());
        assert!(untrusted_note(&skipped).unwrap().contains("uh trust"));

        let ran = run_event(&paths, "post_tool", &json!({}), true);
        assert_eq!(ran.results.len(), 1);
        assert!(ran.results[0].ok);
        assert!(ran.results[0].stdout.contains("hooked:post_tool"));
        assert!(!ran.blocked());

        let blocked = run_event(&paths, "pre_tool", &json!({}), true);
        assert!(blocked.blocked());
        assert_eq!(blocked.results[0].exit_code, Some(7));
    }

    #[test]
    fn hook_receives_json_payload_on_stdin() {
        let (_tmp, paths) = setup();
        save_hooks(
            &paths,
            &HooksFile {
                hooks: vec![Hook {
                    event: "post_edit".into(),
                    command: "cat".into(),
                    enabled: true,
                    timeout_secs: 5,
                }],
            },
        )
        .unwrap();
        let out = run_event(&paths, "post_edit", &json!({"path":"a.txt"}), true);
        assert!(out.results[0].ok);
        assert!(out.results[0].stdout.contains("\"path\":\"a.txt\""));
    }

    #[test]
    fn malformed_hooks_file_reports_error() {
        let (_tmp, paths) = setup();
        fs::write(&paths.hooks, "{not json").unwrap();
        let out = run_event(&paths, "post_tool", &json!({}), true);
        assert!(out.error.is_some());
    }
}
