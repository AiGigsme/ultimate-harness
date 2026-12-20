//! OS-level command sandboxing backends: macOS `sandbox-exec`, Linux
//! bubblewrap, and Docker. Commands are wrapped before spawn; `auto` selects a
//! usable native backend (sandbox-exec / bwrap) and falls back to `none` only
//! when no native backend is usable. Explicit backend requests fail closed.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const DEFAULT_DOCKER_IMAGE: &str = "ubuntu:24.04";

/// (program, args, child env overrides) for a sandbox-wrapped command.
pub type WrappedCommand = (String, Vec<String>, Vec<(String, String)>);

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum SandboxMode {
    #[default]
    Auto,
    None,
    SandboxExec,
    Bwrap,
    Docker,
}

impl SandboxMode {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(SandboxMode::Auto),
            "none" | "off" => Ok(SandboxMode::None),
            "sandbox-exec" | "sandbox_exec" | "sandboxexec" | "seatbelt" => {
                Ok(SandboxMode::SandboxExec)
            }
            "bwrap" | "bubblewrap" => Ok(SandboxMode::Bwrap),
            "docker" => Ok(SandboxMode::Docker),
            other => Err(format!(
                "unknown sandbox mode `{other}` (use auto, none, sandbox-exec, bwrap, or docker)"
            )),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SandboxMode::Auto => "auto",
            SandboxMode::None => "none",
            SandboxMode::SandboxExec => "sandbox-exec",
            SandboxMode::Bwrap => "bwrap",
            SandboxMode::Docker => "docker",
        }
    }
}

fn default_writable() -> Vec<String> {
    vec![".".to_string()]
}
fn default_image() -> String {
    DEFAULT_DOCKER_IMAGE.to_string()
}
fn default_build_network() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SandboxPolicy {
    pub mode: SandboxMode,
    pub network: bool,
    /// Allow network for trusted build/test/lint commands so dependency fetching works.
    /// `run_command`, custom plays, and custom tools keep the strict `network` policy.
    #[serde(default = "default_build_network")]
    pub build_network: bool,
    pub writable: Vec<String>,
    pub image: String,
}

impl Default for SandboxPolicy {
    fn default() -> Self {
        Self {
            mode: SandboxMode::Auto,
            network: false,
            build_network: default_build_network(),
            writable: default_writable(),
            image: default_image(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedSandbox {
    pub backend: SandboxMode,
    pub network: bool,
    pub build_network: bool,
    pub image: String,
    pub writable: Vec<PathBuf>,
}

impl ResolvedSandbox {
    pub fn unsandboxed() -> Self {
        Self {
            backend: SandboxMode::None,
            network: false,
            build_network: false,
            image: DEFAULT_DOCKER_IMAGE.to_string(),
            writable: Vec::new(),
        }
    }

    pub fn label(&self) -> String {
        if self.backend == SandboxMode::None {
            "none".to_string()
        } else {
            format!(
                "{} (network {})",
                self.backend.label(),
                if self.network { "allowed" } else { "denied" }
            )
        }
    }

    /// Resolve a policy (+ optional CLI overrides) for a workspace root.
    /// Explicitly requested backends fail closed when unavailable. `auto`
    /// prefers a usable native backend and falls back to `none`.
    pub fn resolve(
        policy: &SandboxPolicy,
        mode_override: Option<SandboxMode>,
        network_override: Option<bool>,
        root: &Path,
    ) -> Result<Self, String> {
        let mode = mode_override.unwrap_or(policy.mode);
        let network = network_override.unwrap_or(policy.network);
        let backend = match mode {
            SandboxMode::Auto => {
                if test_force_no_sandbox() {
                    SandboxMode::None
                } else if backend_available(SandboxMode::SandboxExec) {
                    SandboxMode::SandboxExec
                } else if backend_available(SandboxMode::Bwrap) {
                    SandboxMode::Bwrap
                } else {
                    SandboxMode::None
                }
            }
            other => {
                if !backend_available(other) {
                    return Err(format!(
                        "sandbox backend `{}` is not available on this system. Install it or pass `--sandbox none` / set sandbox.mode = \"none\" explicitly.",
                        other.label()
                    ));
                }
                other
            }
        };
        let canon_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let mut writable = Vec::new();
        for w in &policy.writable {
            let raw = w.trim();
            if raw.is_empty() {
                continue;
            }
            let p = if raw == "." {
                canon_root.clone()
            } else if Path::new(raw).is_absolute() {
                PathBuf::from(raw)
            } else {
                canon_root.join(raw)
            };
            let p = fs::canonicalize(&p).unwrap_or(p);
            if !writable.contains(&p) {
                writable.push(p);
            }
        }
        if !writable.contains(&canon_root) {
            writable.insert(0, canon_root);
        }
        let image = if policy.image.trim().is_empty() {
            DEFAULT_DOCKER_IMAGE.to_string()
        } else {
            policy.image.trim().to_string()
        };
        Ok(Self {
            backend,
            network,
            build_network: policy.build_network,
            image,
            writable,
        })
    }

    /// Sandbox variant for trusted build/test/lint commands: allows network when
    /// `sandbox.build_network` is enabled. `run_command`/custom tools use the
    /// strict policy via the original resolved sandbox.
    pub fn for_build(&self, trusted: bool) -> Self {
        let mut s = self.clone();
        if trusted && self.build_network {
            s.network = true;
        }
        s
    }

    /// Build the OS command wrapper for `sh -c command`.
    /// Returns (program, args, env_overrides_for_child).
    pub fn wrap_command(
        &self,
        root: &Path,
        command: &str,
        needs_stdin: bool,
        envs: &[(String, String)],
    ) -> Result<WrappedCommand, String> {
        let root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let root_s = root.to_string_lossy().to_string();
        match self.backend {
            SandboxMode::None => Ok(("sh".into(), vec!["-c".into(), command.into()], Vec::new())),
            SandboxMode::Auto => Err("unresolved auto sandbox backend".to_string()),
            SandboxMode::SandboxExec => {
                // Resolution/probing (`ResolvedSandbox::resolve`) fails closed when this
                // backend is unavailable; wrapping itself is platform-independent so
                // wrapper construction can be unit-tested on any host.
                let profile = sandbox_exec_profile(&root, &self.writable, self.network);
                let tmpdir = if Path::new("/private/tmp").is_dir() {
                    "/private/tmp"
                } else {
                    "/tmp"
                };
                Ok((
                    "/usr/bin/sandbox-exec".into(),
                    vec![
                        "-p".into(),
                        profile,
                        "/bin/sh".into(),
                        "-c".into(),
                        command.into(),
                    ],
                    vec![("TMPDIR".into(), tmpdir.to_string())],
                ))
            }
            SandboxMode::Bwrap => {
                let mut args: Vec<String> =
                    vec!["--die-with-parent".into(), "--unshare-all".into()];
                if self.network {
                    args.push("--share-net".into());
                }
                args.extend([
                    "--new-session".into(),
                    "--ro-bind".into(),
                    "/".into(),
                    "/".into(),
                    "--dev".into(),
                    "/dev".into(),
                    "--proc".into(),
                    "/proc".into(),
                    "--tmpfs".into(),
                    "/tmp".into(),
                    "--bind".into(),
                    root_s.clone(),
                    root_s.clone(),
                ]);
                for p in &self.writable {
                    if p != &root && p.to_string_lossy().starts_with('/') {
                        let ps = p.to_string_lossy().to_string();
                        if p.exists() {
                            args.extend(["--bind".into(), ps.clone(), ps]);
                        }
                    }
                }
                args.extend([
                    "--chdir".into(),
                    root_s.clone(),
                    "--setenv".into(),
                    "HARNESS_WORKSPACE".into(),
                    root_s,
                    "--setenv".into(),
                    "TMPDIR".into(),
                    "/tmp".into(),
                ]);
                for (k, v) in envs {
                    args.extend(["--setenv".into(), k.clone(), v.clone()]);
                }
                args.extend(["--".into(), "sh".into(), "-c".into(), command.into()]);
                Ok(("bwrap".into(), args, Vec::new()))
            }
            SandboxMode::Docker => {
                let mut args: Vec<String> = vec!["run".into(), "--rm".into()];
                if needs_stdin {
                    args.push("-i".into());
                }
                if !self.network {
                    args.extend(["--network".into(), "none".into()]);
                }
                args.extend([
                    "-v".into(),
                    format!("{root_s}:{root_s}"),
                    "-w".into(),
                    root_s.clone(),
                ]);
                for p in &self.writable {
                    if p != &root && p.to_string_lossy().starts_with('/') && p.exists() {
                        let ps = p.to_string_lossy().to_string();
                        args.extend(["-v".into(), format!("{ps}:{ps}")]);
                    }
                }
                args.extend([
                    "-e".into(),
                    format!("HARNESS_WORKSPACE={root_s}"),
                    "-e".into(),
                    "TMPDIR=/tmp".into(),
                ]);
                for (k, v) in envs {
                    args.extend(["-e".into(), format!("{k}={v}")]);
                }
                args.extend([self.image.clone(), "sh".into(), "-c".into(), command.into()]);
                Ok(("docker".into(), args, Vec::new()))
            }
        }
    }
}

fn escape_profile_path(p: &str) -> String {
    p.replace('\\', "\\\\").replace('"', "\\\"")
}

pub fn sandbox_exec_profile(root: &Path, writable: &[PathBuf], network: bool) -> String {
    let mut profile = String::new();
    profile.push_str("(version 1)\n(allow default)\n");
    if !network {
        profile.push_str("(deny network*)\n");
    }
    profile.push_str("(deny file-write*)\n(allow file-write*\n");
    let mut paths: Vec<String> = writable
        .iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect();
    let root_s = root.to_string_lossy().to_string();
    if !paths.contains(&root_s) {
        paths.insert(0, root_s);
    }
    for p in paths {
        profile.push_str(&format!("  (subpath \"{}\")\n", escape_profile_path(&p)));
    }
    for p in ["/private/tmp", "/tmp"] {
        profile.push_str(&format!("  (subpath \"{p}\")\n"));
    }
    for dev in [
        "/dev/null",
        "/dev/zero",
        "/dev/tty",
        "/dev/stdout",
        "/dev/stderr",
        "/dev/random",
        "/dev/urandom",
    ] {
        profile.push_str(&format!("  (literal \"{dev}\")\n"));
    }
    profile.push_str(")\n");
    profile
}

/// Test-only hook: force `auto` resolution to `none`. Only exists in debug
/// builds so release binaries never honor the environment variable.
#[cfg(debug_assertions)]
fn test_force_no_sandbox() -> bool {
    std::env::var("HARNESS_TEST_FORCE_NO_SANDBOX")
        .ok()
        .as_deref()
        == Some("1")
}

#[cfg(not(debug_assertions))]
fn test_force_no_sandbox() -> bool {
    false
}

/// Check whether a backend is installed and usable with a short probe.
pub fn backend_available(mode: SandboxMode) -> bool {
    match mode {
        SandboxMode::None => true,
        SandboxMode::Auto => {
            backend_available(SandboxMode::SandboxExec) || backend_available(SandboxMode::Bwrap)
        }
        SandboxMode::SandboxExec => {
            if !Path::new("/usr/bin/sandbox-exec").is_file() {
                return false;
            }
            Command::new("/usr/bin/sandbox-exec")
                .args(["-p", "(version 1)(allow default)", "/usr/bin/true"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        }
        SandboxMode::Bwrap => Command::new("bwrap")
            .args([
                "--ro-bind",
                "/",
                "/",
                "--dev",
                "/dev",
                "--proc",
                "/proc",
                "/bin/true",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false),
        SandboxMode::Docker => Command::new("docker")
            .args(["info", "--format", "{{.ServerVersion}}"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false),
    }
}

pub fn backend_status_line() -> String {
    let mut parts = Vec::new();
    for (mode, label) in [
        (SandboxMode::SandboxExec, "sandbox-exec"),
        (SandboxMode::Bwrap, "bwrap"),
        (SandboxMode::Docker, "docker"),
    ] {
        parts.push(format!(
            "{label}={}",
            if backend_available(mode) {
                "available"
            } else {
                "unavailable"
            }
        ));
    }
    parts.join(", ")
}

/// Policy stored in `.harness/config.json` can clamp itself for tests/tools.
pub fn explicit_mode_available(mode: SandboxMode) -> Result<(), String> {
    if backend_available(mode) {
        Ok(())
    } else {
        Err(format!("sandbox backend `{}` is unavailable", mode.label()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolved(backend: SandboxMode, network: bool) -> ResolvedSandbox {
        ResolvedSandbox {
            backend,
            network,
            build_network: true,
            image: DEFAULT_DOCKER_IMAGE.to_string(),
            writable: vec![PathBuf::from("/tmp")],
        }
    }

    #[test]
    fn parse_modes_and_policy_defaults() {
        assert_eq!(
            SandboxMode::parse("sandbox-exec").unwrap(),
            SandboxMode::SandboxExec
        );
        assert_eq!(SandboxMode::parse("none").unwrap(), SandboxMode::None);
        assert_eq!(SandboxMode::parse("docker").unwrap(), SandboxMode::Docker);
        assert!(SandboxMode::parse("magic").is_err());
        let p = SandboxPolicy::default();
        assert_eq!(p.mode, SandboxMode::Auto);
        assert!(!p.network);
        assert_eq!(p.writable, vec![".".to_string()]);
    }

    #[test]
    fn wraps_commands_for_each_backend() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let (program, args, envs) = resolved(SandboxMode::SandboxExec, false)
            .wrap_command(&root, "echo hi", false, &[])
            .unwrap();
        assert_eq!(program, "/usr/bin/sandbox-exec");
        assert!(args.iter().any(|a| a.contains("(deny network*)")));
        assert!(args.iter().any(|a| a.contains("(deny file-write*)")));
        assert!(
            args.iter()
                .any(|a| a.contains(&root.to_string_lossy().to_string()))
        );
        assert_eq!(envs[0].0, "TMPDIR");

        let (_, args, _) = resolved(SandboxMode::Bwrap, false)
            .wrap_command(&root, "echo hi", false, &[])
            .unwrap();
        assert!(args.iter().any(|a| a == "--unshare-all"));
        assert!(!args.iter().any(|a| a == "--share-net"));
        let (_, args_net, _) = resolved(SandboxMode::Bwrap, true)
            .wrap_command(&root, "echo hi", false, &[])
            .unwrap();
        assert!(args_net.iter().any(|a| a == "--share-net"));

        let (program, args, _) = resolved(SandboxMode::Docker, false)
            .wrap_command(&root, "echo hi", true, &[])
            .unwrap();
        assert_eq!(program, "docker");
        assert!(
            args.iter()
                .any(|a| a == "--network" && a == "none" || a == "none")
        );
        assert!(args.iter().any(|a| a == "-i"));
        assert!(
            args.iter()
                .any(|a| a.contains(&format!("{}:{}", root.display(), root.display())))
        );
    }

    #[test]
    fn build_network_applies_only_to_trusted_build_commands() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let policy = SandboxPolicy::default();
        assert!(policy.build_network);
        assert!(!policy.network);
        let sb = ResolvedSandbox::resolve(&policy, Some(SandboxMode::None), None, &root).unwrap();
        assert!(!sb.for_build(false).network);
        assert!(sb.for_build(true).network);
        let strict = ResolvedSandbox::resolve(
            &SandboxPolicy {
                build_network: false,
                ..policy
            },
            Some(SandboxMode::None),
            None,
            &root,
        )
        .unwrap();
        assert!(!strict.for_build(true).network);
    }

    #[test]
    fn explicit_missing_backend_fails_closed() {
        let root = tempfile::tempdir().unwrap();
        // Choose a backend that is definitely unavailable on this machine.
        let missing = if !backend_available(SandboxMode::SandboxExec) {
            SandboxMode::SandboxExec
        } else if !backend_available(SandboxMode::Bwrap) {
            SandboxMode::Bwrap
        } else {
            SandboxMode::Docker
        };
        if !backend_available(missing) {
            let err = ResolvedSandbox::resolve(
                &SandboxPolicy::default(),
                Some(missing),
                None,
                root.path(),
            )
            .unwrap_err();
            assert!(err.contains("not available"), "{err}");
        }
    }
}
