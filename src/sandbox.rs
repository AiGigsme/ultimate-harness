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
    false
}
fn default_build_loopback() -> bool {
    true
}

fn canonical_or_self(p: &Path) -> PathBuf {
    fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

fn env_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|h| canonical_or_self(Path::new(&h)))
}

/// Read-only toolchain/cache locations under HOME that build and test commands
/// still need after HOME itself is hidden from reads.
fn toolchain_read_paths(home: &Path) -> Vec<PathBuf> {
    [
        ".cargo",
        ".rustup",
        ".cache",
        ".npm",
        ".nvm",
        ".pyenv",
        ".bun",
        ".deno",
        ".volta",
        ".m2",
        ".gradle",
        // Not all of ~/.local: ~/.local/share holds other tools' credentials
        // (e.g. opencode/auth.json).
        ".local/bin",
        ".local/lib",
        ".local/include",
        ".local/pipx",
        ".local/share/pipx",
        ".local/share/uv/python",
        ".local/share/uv/tools",
        ".local/share/pnpm",
        ".local/share/fnm",
        ".local/share/mise",
        ".local/share/virtualenvs",
        "go",
        ".gitconfig",
        ".config/git",
        "Library/Caches",
        "Library/Python",
    ]
    .iter()
    .map(|rel| home.join(rel))
    .filter(|p| p.exists())
    .collect()
}

/// Credential files that sit inside otherwise readable toolchain directories.
/// They are masked after the read allowances above.
fn toolchain_secret_files(home: &Path) -> Vec<PathBuf> {
    let cargo_home = std::env::var_os("CARGO_HOME")
        .filter(|c| !c.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".cargo"));
    let mut files: Vec<PathBuf> = [cargo_home, home.join(".cargo")]
        .iter()
        .flat_map(|c| [c.join("credentials.toml"), c.join("credentials")])
        .collect();
    files.extend(
        [
            ".config/git/credentials",
            ".cache/huggingface/token",
            ".cache/huggingface/stored_tokens",
        ]
        .iter()
        .map(|rel| home.join(rel)),
    );
    // Resolve symlinks (dotfile managers): rules apply to the real path.
    let mut out: Vec<PathBuf> = files
        .iter()
        .filter(|p| p.is_file())
        .map(|p| canonical_or_self(p))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Toolchain environment variables to preserve in a sandboxed child whose
/// HOME has been replaced by a private scratch directory. Only fills variables
/// that are not already set in the parent environment.
pub fn child_toolchain_env(real_home: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (var, dir) in [("CARGO_HOME", ".cargo"), ("RUSTUP_HOME", ".rustup")] {
        if std::env::var_os(var).is_none() {
            let cand = real_home.join(dir);
            if cand.exists() {
                out.push((var.to_string(), cand.to_string_lossy().to_string()));
            }
        }
    }
    if std::env::var_os("PYTHONUSERBASE").is_none() {
        let lib_py = real_home.join("Library/Python");
        let mut versions: Vec<PathBuf> = fs::read_dir(&lib_py)
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir() && p.join("lib").is_dir())
                    .collect()
            })
            .unwrap_or_default();
        versions.sort();
        if let Some(v) = versions.pop() {
            out.push((
                "PYTHONUSERBASE".to_string(),
                v.to_string_lossy().to_string(),
            ));
        } else {
            let local = real_home.join(".local");
            if local.exists() {
                out.push((
                    "PYTHONUSERBASE".to_string(),
                    local.to_string_lossy().to_string(),
                ));
            }
        }
    }
    out
}

/// Sensitive read roots hidden from build/test/bench commands. HOME is hidden
/// wholesale and only the workspace, sources, caches and toolchain paths are
/// re-allowed by callers.
fn hidden_read_roots(root: &Path) -> Vec<PathBuf> {
    let mut hidden = Vec::new();
    if let Some(home) = env_home() {
        if home != root {
            hidden.push(home);
        }
    }
    let hh = canonical_or_self(&crate::util::harness_home());
    if hh != root && !hidden.contains(&hh) {
        hidden.push(hh);
    }
    let root_home = PathBuf::from("/root");
    if root_home.is_dir() && root_home != root && !hidden.contains(&root_home) {
        hidden.push(root_home);
    }
    hidden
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
    /// Let build/test commands (cargo test, pytest, npm test) bind and connect
    /// to localhost only, even with network denied. Off for run_command,
    /// custom tools and adopted tools.
    #[serde(default = "default_build_loopback")]
    pub build_loopback: bool,
    pub writable: Vec<String>,
    pub image: String,
}

impl Default for SandboxPolicy {
    fn default() -> Self {
        Self {
            mode: SandboxMode::Auto,
            network: false,
            build_network: default_build_network(),
            build_loopback: default_build_loopback(),
            writable: default_writable(),
            image: default_image(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReadOnlySource {
    pub path: PathBuf,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedSandbox {
    pub backend: SandboxMode,
    pub network: bool,
    pub build_network: bool,
    /// Policy allows loopback for trusted build/test commands.
    pub build_loopback: bool,
    /// Effective: localhost reachable even when `network` is false.
    pub loopback: bool,
    pub image: String,
    pub writable: Vec<PathBuf>,
    pub read_only_binds: Vec<(PathBuf, PathBuf)>,
    /// Extra directories whose contents the command must not see (canonical
    /// paths), on top of HOME and the harness home.
    pub hidden: Vec<PathBuf>,
    /// One Unix socket the command may connect to even with network denied.
    pub unix_socket: Option<PathBuf>,
}

impl ResolvedSandbox {
    pub fn unsandboxed() -> Self {
        Self {
            backend: SandboxMode::None,
            network: false,
            build_network: false,
            build_loopback: false,
            loopback: false,
            image: DEFAULT_DOCKER_IMAGE.to_string(),
            writable: Vec::new(),
            read_only_binds: Vec::new(),
            hidden: Vec::new(),
            unix_socket: None,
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
            build_loopback: policy.build_loopback,
            loopback: false,
            image,
            writable,
            read_only_binds: Vec::new(),
            hidden: Vec::new(),
            unix_socket: None,
        })
    }

    /// Materialize read-only Constructor source folders inside the workspace:
    /// bwrap gets a read-only bind mount at `.harness/sources/<name>`;
    /// sandbox-exec gets a symlink plus an explicit file-read* allow; explicit
    /// sandbox none gets a symlink only (not write-protected). `.harness/sources/`
    /// is always added to `.harness/.gitignore`.
    pub fn attach_sources(
        &mut self,
        root: &Path,
        sources: &[ReadOnlySource],
    ) -> Result<(), String> {
        if sources.is_empty() {
            return Ok(());
        }
        let root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let sources_dir = root.join(".harness").join("sources");
        fs::create_dir_all(&sources_dir)
            .map_err(|e| format!("create {}: {e}", sources_dir.display()))?;
        let gi = root.join(".harness").join(".gitignore");
        let mut text = fs::read_to_string(&gi).unwrap_or_default();
        if !text
            .lines()
            .any(|l| matches!(l.trim(), "sources/" | "sources"))
        {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str("sources/\n");
            let _ = fs::write(&gi, text);
        }
        for source in sources {
            let src = fs::canonicalize(&source.path)
                .map_err(|e| format!("resolve source {}: {e}", source.path.display()))?;
            if !src.is_dir() {
                return Err(format!("source path is not a directory: {}", src.display()));
            }
            let dest = sources_dir.join(&source.name);
            if let Ok(md) = fs::symlink_metadata(&dest) {
                if md.file_type().is_symlink() || md.is_file() {
                    let _ = fs::remove_file(&dest);
                } else if md.is_dir() {
                    let _ = fs::remove_dir_all(&dest);
                }
            }
            match self.backend {
                SandboxMode::Bwrap => {
                    fs::create_dir_all(&dest)
                        .map_err(|e| format!("create {}: {e}", dest.display()))?;
                    self.read_only_binds.push((src, dest));
                }
                SandboxMode::SandboxExec => {
                    symlink_dir(&src, &dest)?;
                    self.read_only_binds.push((src, dest));
                }
                _ => {
                    symlink_dir(&src, &dest)?;
                }
            }
        }
        Ok(())
    }

    /// Sandbox variant for trusted build/test/lint commands: allows network when
    /// `sandbox.build_network` is enabled. `run_command`/custom tools use the
    /// strict policy via the original resolved sandbox.
    pub fn for_build(&self, trusted: bool) -> Self {
        let mut s = self.clone();
        if trusted && self.build_network {
            s.network = true;
        }
        if trusted && self.build_loopback {
            s.loopback = true;
        }
        s
    }

    /// Build the OS command wrapper for `sh -c command`.
    /// Returns (program, args, env_overrides_for_child). `scratch` is a private
    /// per-run HOME/TMPDIR directory inside the workspace (or another writable
    /// path); when absent, the workspace root is used as a safe fallback.
    pub fn wrap_command(
        &self,
        root: &Path,
        command: &str,
        needs_stdin: bool,
        envs: &[(String, String)],
        scratch: Option<&Path>,
    ) -> Result<WrappedCommand, String> {
        let root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let root_s = root.to_string_lossy().to_string();
        let (scratch_home, scratch_tmp) = match scratch {
            Some(s) => {
                let h = s.join("home");
                let t = s.join("tmp");
                let _ = fs::create_dir_all(&h);
                let _ = fs::create_dir_all(&t);
                (h, t)
            }
            None => (root.clone(), root.clone()),
        };
        let scratch_s = scratch_home.to_string_lossy().to_string();
        let scratch_tmp_s = scratch_tmp.to_string_lossy().to_string();
        let mut effective_writable = self.writable.clone();
        if let Some(s) = scratch {
            effective_writable.push(s.to_path_buf());
        }
        let home = env_home();
        match self.backend {
            SandboxMode::None => Ok(("sh".into(), vec!["-c".into(), command.into()], Vec::new())),
            SandboxMode::Auto => Err("unresolved auto sandbox backend".to_string()),
            SandboxMode::SandboxExec => {
                // Resolution/probing (`ResolvedSandbox::resolve`) fails closed when this
                // backend is unavailable; wrapping itself is platform-independent so
                // wrapper construction can be unit-tested on any host.
                let read_paths: Vec<PathBuf> = self
                    .read_only_binds
                    .iter()
                    .map(|(src, _)| src.clone())
                    .collect();
                let profile = sandbox_exec_profile_full(
                    &root,
                    &effective_writable,
                    self.network,
                    self.loopback,
                    &read_paths,
                    &self.hidden,
                    self.unix_socket.as_deref(),
                );
                let mut extra_env = envs.to_vec();
                extra_env.push(("HOME".into(), scratch_s.clone()));
                extra_env.push(("TMPDIR".into(), scratch_tmp_s.clone()));
                extra_env.push(("UH_UNDER_OS_SANDBOX".into(), "1".into()));
                Ok((
                    "/usr/bin/sandbox-exec".into(),
                    vec![
                        "-p".into(),
                        profile,
                        "/bin/sh".into(),
                        "-c".into(),
                        command.into(),
                    ],
                    extra_env,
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
                ]);
                // Hide HOME (and harness home if elsewhere), then re-expose only
                // the toolchain paths the build/test needs plus the workspace.
                if let Some(h) = &home {
                    args.extend(["--tmpfs".into(), h.to_string_lossy().to_string()]);
                    for p in toolchain_read_paths(h) {
                        let ps = p.to_string_lossy().to_string();
                        args.extend(["--ro-bind".into(), ps.clone(), ps]);
                    }
                    for f in toolchain_secret_files(h) {
                        args.extend([
                            "--ro-bind-try".into(),
                            "/dev/null".into(),
                            f.to_string_lossy().to_string(),
                        ]);
                    }
                }
                for hh in hidden_read_roots(&root) {
                    if home.as_ref() == Some(&hh) {
                        continue;
                    }
                    args.extend(["--tmpfs".into(), hh.to_string_lossy().to_string()]);
                }
                for hh in self.hidden.iter().filter(|h| h.is_dir()) {
                    args.extend(["--tmpfs".into(), hh.to_string_lossy().to_string()]);
                }
                if let Some(s) = scratch {
                    let ss = s.to_string_lossy().to_string();
                    args.extend(["--bind".into(), ss.clone(), ss]);
                }
                args.extend(["--bind".into(), root_s.clone(), root_s.clone()]);
                for (src, dest) in &self.read_only_binds {
                    args.extend([
                        "--ro-bind".into(),
                        src.to_string_lossy().to_string(),
                        dest.to_string_lossy().to_string(),
                    ]);
                }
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
                    "HOME".into(),
                    scratch_s.clone(),
                    "--setenv".into(),
                    "TMPDIR".into(),
                    scratch_tmp_s.clone(),
                    "--setenv".into(),
                    "HARNESS_WORKSPACE".into(),
                    root_s,
                    "--setenv".into(),
                    "UH_UNDER_OS_SANDBOX".into(),
                    "1".into(),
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
                if let Some(s) = scratch {
                    let ss = s.to_string_lossy().to_string();
                    args.extend(["-v".into(), format!("{ss}:{ss}")]);
                }
                args.extend([
                    "-e".into(),
                    format!("HARNESS_WORKSPACE={root_s}"),
                    "-e".into(),
                    format!("HOME={scratch_s}"),
                    "-e".into(),
                    format!("TMPDIR={scratch_tmp_s}"),
                ]);
                for (k, v) in envs {
                    args.extend(["-e".into(), format!("{k}={v}")]);
                }
                args.extend([self.image.clone(), "sh".into(), "-c".into(), command.into()]);
                Ok(("docker".into(), args, Vec::new()))
            }
        }
    }

    /// Build the argv/env wrapper for launching an adopted tool (v0.17).
    /// Always stays sandboxed; with backend None only explicit user-level
    /// allow_unsandboxed lets it start.
    #[allow(clippy::too_many_arguments)]
    pub fn wrap_adopted(
        &self,
        install_dir: &Path,
        scratch_dir: &Path,
        workspace_dir: &Path,
        command: &str,
        args: &[String],
        network_approved: bool,
        allow_unsandboxed: bool,
    ) -> Result<WrappedCommand, String> {
        self.wrap_adopted_with_runtime(
            install_dir,
            scratch_dir,
            workspace_dir,
            command,
            args,
            network_approved,
            allow_unsandboxed,
            None,
            None,
        )
    }

    /// v0.17.1: adopted tools must not read the user's home (ssh/aws/credentials)
    /// or /root, while still reading their frozen snapshot, workspace, scratch
    /// and (if the manifest runtime lives under HOME) its exact install prefix.
    #[allow(clippy::too_many_arguments)]
    pub fn wrap_adopted_with_runtime(
        &self,
        install_dir: &Path,
        scratch_dir: &Path,
        workspace_dir: &Path,
        command: &str,
        args: &[String],
        network_approved: bool,
        allow_unsandboxed: bool,
        runtime_prefix: Option<&Path>,
        harness_home: Option<&Path>,
    ) -> Result<WrappedCommand, String> {
        let install = fs::canonicalize(install_dir).unwrap_or_else(|_| install_dir.to_path_buf());
        let scratch = fs::canonicalize(scratch_dir).unwrap_or_else(|_| scratch_dir.to_path_buf());
        let workspace =
            fs::canonicalize(workspace_dir).unwrap_or_else(|_| workspace_dir.to_path_buf());
        let inst_s = install.to_string_lossy().to_string();
        let scratch_s = scratch.to_string_lossy().to_string();
        let ws_s = workspace.to_string_lossy().to_string();
        let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(|h| {
            let p = PathBuf::from(h);
            fs::canonicalize(&p).unwrap_or(p)
        });
        let mut hidden: Vec<PathBuf> = Vec::new();
        if let Some(h) = &home {
            hidden.push(h.clone());
        }
        let root_dir = PathBuf::from("/root");
        if root_dir.exists() && home.as_deref() != Some(root_dir.as_path()) {
            hidden.push(root_dir);
        }
        if let Some(hh) = harness_home {
            let hh_c = fs::canonicalize(hh).unwrap_or_else(|_| hh.to_path_buf());
            let under_home = home
                .as_ref()
                .map(|h| hh_c == *h || hh_c.starts_with(h))
                .unwrap_or(false);
            if !under_home && hh_c != Path::new("/") && !hidden.iter().any(|p| p == &hh_c) {
                hidden.push(hh_c);
            }
        }
        let runtime = runtime_prefix
            .map(|p| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()))
            .filter(|p| home.as_deref() != Some(p.as_path()));
        let runtime_s = runtime.as_ref().map(|p| p.to_string_lossy().to_string());
        let hidden_s: Vec<String> = hidden
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect();
        let mut env = vec![
            ("HOME".to_string(), scratch_s.clone()),
            ("TMPDIR".to_string(), scratch_s.clone()),
        ];
        match self.backend {
            SandboxMode::None => {
                if !allow_unsandboxed {
                    return Err(
                        "no sandbox backend available for adopted tools; refusing to start (fail closed). Install bwrap/sandbox-exec or set user-level adopted.allow_unsandboxed=true."
                            .to_string(),
                    );
                }
                Ok((command.to_string(), args.to_vec(), env))
            }
            SandboxMode::Auto => Err("unresolved auto sandbox backend".to_string()),
            SandboxMode::Bwrap => {
                let mut argv: Vec<String> = vec!["--die-with-parent".into()];
                if network_approved {
                    argv.push("--share-net".into());
                } else {
                    argv.push("--unshare-net".into());
                }
                argv.extend([
                    "--ro-bind".into(),
                    "/".into(),
                    "/".into(),
                    "--dev".into(),
                    "/dev".into(),
                    "--proc".into(),
                    "/proc".into(),
                    "--tmpfs".into(),
                    "/tmp".into(),
                ]);
                // Hide sensitive trees first, then later mounts win for the
                // paths this adopted tool actually needs.
                for hp in &hidden_s {
                    argv.extend(["--tmpfs".into(), hp.clone()]);
                }
                argv.extend([
                    "--ro-bind".into(),
                    inst_s.clone(),
                    inst_s.clone(),
                    "--ro-bind".into(),
                    ws_s.clone(),
                    ws_s.clone(),
                    "--bind".into(),
                    scratch_s.clone(),
                    scratch_s.clone(),
                ]);
                if let Some(rps) = &runtime_s {
                    argv.extend(["--ro-bind".into(), rps.clone(), rps.clone()]);
                }
                argv.extend([
                    "--chdir".into(),
                    inst_s.clone(),
                    "--setenv".into(),
                    "HOME".into(),
                    scratch_s.clone(),
                    "--setenv".into(),
                    "TMPDIR".into(),
                    scratch_s.clone(),
                    "--setenv".into(),
                    "HARNESS_WORKSPACE".into(),
                    ws_s.clone(),
                    "--".into(),
                    command.to_string(),
                ]);
                argv.extend(args.iter().cloned());
                Ok(("bwrap".into(), argv, std::mem::take(&mut env)))
            }
            SandboxMode::SandboxExec => {
                let mut profile = String::new();
                profile.push_str("(version 1)\n(allow default)\n");
                if !network_approved {
                    profile.push_str("(deny network*)\n");
                }
                profile.push_str("(deny file-write*)\n(allow file-write*\n");
                profile.push_str(&format!(
                    "  (subpath \"{}\")\n",
                    escape_profile_path(&scratch_s)
                ));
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
                for hp in &hidden_s {
                    profile.push_str(&format!(
                        "(deny file-read* (subpath \"{}\"))\n",
                        escape_profile_path(hp)
                    ));
                }
                profile.push_str(&format!(
                    "(allow file-read* (subpath \"{}\") (subpath \"{}\") (subpath \"{}\")",
                    escape_profile_path(&inst_s),
                    escape_profile_path(&ws_s),
                    escape_profile_path(&scratch_s)
                ));
                if let Some(rps) = &runtime_s {
                    profile.push_str(&format!(" (subpath \"{}\")", escape_profile_path(rps)));
                }
                profile.push_str(")\n");
                env.push(("TMPDIR".into(), scratch_s.clone()));
                let mut argv = vec!["-p".into(), profile, command.to_string()];
                argv.extend(args.iter().cloned());
                Ok(("/usr/bin/sandbox-exec".into(), argv, env))
            }
            SandboxMode::Docker => Err(
                "adopted tools require bwrap or sandbox-exec; docker backend is not supported"
                    .to_string(),
            ),
        }
    }
}

/// Free-function wrapper for adopted tool launches (v0.17).
#[allow(clippy::too_many_arguments)]
pub fn wrap_adopted(
    sandbox: &ResolvedSandbox,
    install_dir: &Path,
    scratch_dir: &Path,
    workspace_dir: &Path,
    command: &str,
    args: &[String],
    network_approved: bool,
    allow_unsandboxed: bool,
) -> Result<WrappedCommand, String> {
    sandbox.wrap_adopted(
        install_dir,
        scratch_dir,
        workspace_dir,
        command,
        args,
        network_approved,
        allow_unsandboxed,
    )
}

/// Free-function wrapper for adopted launches with runtime prefix + harness home
/// confinement (v0.17.1).
#[allow(clippy::too_many_arguments)]
pub fn wrap_adopted_with_runtime(
    sandbox: &ResolvedSandbox,
    install_dir: &Path,
    scratch_dir: &Path,
    workspace_dir: &Path,
    command: &str,
    args: &[String],
    network_approved: bool,
    allow_unsandboxed: bool,
    runtime_prefix: Option<&Path>,
    harness_home: Option<&Path>,
) -> Result<WrappedCommand, String> {
    sandbox.wrap_adopted_with_runtime(
        install_dir,
        scratch_dir,
        workspace_dir,
        command,
        args,
        network_approved,
        allow_unsandboxed,
        runtime_prefix,
        harness_home,
    )
}

fn symlink_dir(src: &Path, dest: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(src, dest)
            .map_err(|e| format!("symlink {} -> {}: {e}", dest.display(), src.display()))
    }
    #[cfg(not(unix))]
    {
        let _ = (src, dest);
        Err("read-only source symlinks require a Unix host".to_string())
    }
}

fn escape_profile_path(p: &str) -> String {
    p.replace('\\', "\\\\").replace('"', "\\\"")
}

pub fn sandbox_exec_profile(root: &Path, writable: &[PathBuf], network: bool) -> String {
    sandbox_exec_profile_with_reads(root, writable, network, false, &[])
}

pub fn sandbox_exec_profile_with_reads(
    root: &Path,
    writable: &[PathBuf],
    network: bool,
    loopback: bool,
    read_paths: &[PathBuf],
) -> String {
    sandbox_exec_profile_full(root, writable, network, loopback, read_paths, &[], None)
}

fn sandbox_exec_profile_full(
    root: &Path,
    writable: &[PathBuf],
    network: bool,
    loopback: bool,
    read_paths: &[PathBuf],
    extra_hidden: &[PathBuf],
    unix_socket: Option<&Path>,
) -> String {
    let root = canonical_or_self(root);
    let mut profile = String::new();
    profile.push_str("(version 1)\n(allow default)\n");
    if !network {
        profile.push_str("(deny network*)\n");
        if loopback {
            // Later rules win in SBPL: re-allow IP traffic to localhost only
            // (test servers on 127.0.0.1/::1). Unix sockets stay denied.
            profile.push_str(
                "(allow network-bind (local ip \"localhost:*\"))\n(allow network-inbound (local ip \"localhost:*\"))\n(allow network-outbound (remote ip \"localhost:*\"))\n",
            );
        }
        if let Some(socket) = unix_socket {
            profile.push_str(&format!(
                "(allow network-outbound (literal \"{}\"))\n",
                escape_profile_path(&socket.to_string_lossy())
            ));
        }
    }
    let mut hidden = hidden_read_roots(&root);
    hidden.extend(extra_hidden.iter().cloned());
    if !hidden.is_empty() {
        profile.push_str("(deny file-read*\n");
        for p in &hidden {
            profile.push_str(&format!(
                "  (subpath \"{}\")\n",
                escape_profile_path(&p.to_string_lossy())
            ));
        }
        profile.push_str(")\n");
        // The Keychain is reached through securityd, not files: block it too,
        // or `security find-generic-password -w` could read stored keys.
        profile.push_str(
            "(deny mach-lookup (global-name \"com.apple.SecurityServer\") (global-name \"com.apple.securityd.xpc\"))\n",
        );
        // Path traversal/getcwd/rustc canonicalize need metadata lookups on
        // ancestors, but reading data or listing HOME/harness home stays denied.
        profile.push_str("(allow file-read-metadata\n");
        for p in &hidden {
            profile.push_str(&format!(
                "  (subpath \"{}\")\n",
                escape_profile_path(&p.to_string_lossy())
            ));
        }
        profile.push_str(")\n");
    }
    let mut read_allow: Vec<PathBuf> = Vec::new();
    read_allow.push(root.clone());
    read_allow.extend(read_paths.iter().cloned());
    read_allow.extend(writable.iter().cloned());
    if let Some(home) = env_home() {
        read_allow.extend(toolchain_read_paths(&home));
    }
    let mut seen = std::collections::HashSet::new();
    read_allow.retain(|p| seen.insert(p.clone()));
    profile.push_str("(allow file-read*\n");
    for p in &read_allow {
        profile.push_str(&format!(
            "  (subpath \"{}\")\n",
            escape_profile_path(&p.to_string_lossy())
        ));
    }
    profile.push_str(")\n");
    // Later rules win: mask credential files inside the allowed toolchains.
    for f in env_home().iter().flat_map(|h| toolchain_secret_files(h)) {
        profile.push_str(&format!(
            "(deny file-read* (literal \"{}\"))\n",
            escape_profile_path(&f.to_string_lossy())
        ));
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

    #[test]
    fn loopback_profile_allows_localhost_only_when_network_denied() {
        let root = Path::new("/w");
        let strict = sandbox_exec_profile_with_reads(root, &[], false, false, &[]);
        assert!(strict.contains("(deny network*)"));
        assert!(!strict.contains("localhost"));
        let lo = sandbox_exec_profile_with_reads(root, &[], false, true, &[]);
        let deny = lo.find("(deny network*)").unwrap();
        let allow = lo
            .find("(allow network-outbound (remote ip \"localhost:*\"))")
            .unwrap();
        assert!(allow > deny, "allow must follow deny: {lo}");
        assert!(lo.contains("(allow network-bind (local ip \"localhost:*\"))"));
        assert!(!lo.contains("unix-socket"));
        // for_build grants loopback only to trusted builds.
        let sb = resolved(SandboxMode::SandboxExec, false);
        assert!(!sb.loopback);
        assert!(sb.for_build(true).loopback);
        assert!(!sb.for_build(false).loopback);
    }

    fn resolved(backend: SandboxMode, network: bool) -> ResolvedSandbox {
        ResolvedSandbox {
            backend,
            network,
            build_network: true,
            build_loopback: true,
            loopback: false,
            image: DEFAULT_DOCKER_IMAGE.to_string(),
            writable: Vec::new(),
            read_only_binds: Vec::new(),
            hidden: Vec::new(),
            unix_socket: None,
        }
    }

    #[test]
    fn toolchain_paths_exclude_credential_stores() {
        let tmp = tempfile::tempdir().unwrap();
        let home = fs::canonicalize(tmp.path()).unwrap();
        for f in [
            ".local/bin/tool",
            ".local/share/opencode/auth.json",
            ".local/share/uv/tools/x",
            ".local/share/uv/credentials/c",
            ".cargo/credentials.toml",
            ".cargo/config.toml",
        ] {
            let p = home.join(f);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, "x").unwrap();
        }
        let secrets = toolchain_secret_files(&home);
        let readable = |rel: &str| {
            let p = home.join(rel);
            toolchain_read_paths(&home).iter().any(|r| p.starts_with(r)) && !secrets.contains(&p)
        };
        assert!(readable(".local/bin/tool"));
        assert!(readable(".local/share/uv/tools/x"));
        assert!(readable(".cargo/config.toml"));
        assert!(!readable(".local/share/opencode/auth.json"));
        assert!(!readable(".local/share/uv/credentials/c"));
        assert!(!readable(".cargo/credentials.toml"));
    }

    #[test]
    fn sandbox_exec_profile_blocks_keychain_service() {
        let dir = tempfile::tempdir().unwrap();
        let p = sandbox_exec_profile_with_reads(dir.path(), &[], false, false, &[]);
        assert!(p.contains("com.apple.SecurityServer"));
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
        let scratch = root.join("scratch-home");
        fs::create_dir_all(&scratch).unwrap();
        let (program, args, envs) = resolved(SandboxMode::SandboxExec, false)
            .wrap_command(&root, "echo hi", false, &[], Some(&scratch))
            .unwrap();
        assert_eq!(program, "/usr/bin/sandbox-exec");
        assert!(args.iter().any(|a| a.contains("(deny network*)")));
        assert!(args.iter().any(|a| a.contains("(deny file-write*)")));
        assert!(
            args.iter()
                .any(|a| a.contains(&root.to_string_lossy().to_string()))
        );
        assert!(
            envs.iter()
                .any(|(k, v)| k == "HOME" && v.contains("scratch-home"))
        );
        assert!(
            envs.iter()
                .any(|(k, v)| k == "TMPDIR" && v.contains("scratch-home"))
        );
        let profile = args.iter().find(|a| a.contains("(version 1)")).unwrap();
        assert!(profile.contains("(deny file-read*"), "{profile}");
        assert!(!profile.contains("(subpath \"/private/tmp\")"), "{profile}");
        assert!(!profile.contains("(subpath \"/tmp\")"), "{profile}");

        let (_, args, _) = resolved(SandboxMode::Bwrap, false)
            .wrap_command(&root, "echo hi", false, &[], Some(&scratch))
            .unwrap();
        assert!(args.iter().any(|a| a == "--unshare-all"));
        assert!(!args.iter().any(|a| a == "--share-net"));
        assert!(!args.windows(2).any(|w| w[0] == "--tmpfs" && w[1] == "/tmp"));
        assert!(
            args.windows(2)
                .any(|w| w[0] == "--setenv" && w[1] == "HOME")
        );
        let (_, args_net, _) = resolved(SandboxMode::Bwrap, true)
            .wrap_command(&root, "echo hi", false, &[], Some(&scratch))
            .unwrap();
        assert!(args_net.iter().any(|a| a == "--share-net"));

        let (program, args, _) = resolved(SandboxMode::Docker, false)
            .wrap_command(&root, "echo hi", true, &[], Some(&scratch))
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
    fn adopted_wrappers_hide_home_before_reallowing_needed_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let install = root.join("install");
        let scratch = root.join("scratch");
        let ws = root.join("ws");
        let runtime = root.join("runtime-node");
        let hhome = root.join("harness-home");
        for d in [&install, &scratch, &ws, &runtime, &hhome] {
            fs::create_dir_all(d).unwrap();
        }
        let home = std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(|h| {
                let p = PathBuf::from(h);
                fs::canonicalize(&p).unwrap_or(p)
            })
            .expect("HOME set for test");
        let home_s = home.to_string_lossy().to_string();
        let install_s = install.to_string_lossy().to_string();
        let ws_s = ws.to_string_lossy().to_string();
        let scratch_s = scratch.to_string_lossy().to_string();
        let runtime_s = runtime.to_string_lossy().to_string();
        let hhome_s = hhome.to_string_lossy().to_string();
        // bwrap argv: tmpfs HOME comes before re-binds of install/workspace/scratch/runtime.
        let (prog, args, _) = resolved(SandboxMode::Bwrap, false)
            .wrap_adopted_with_runtime(
                &install,
                &scratch,
                &ws,
                "python3",
                &[],
                false,
                false,
                Some(&runtime),
                Some(&hhome),
            )
            .unwrap();
        assert_eq!(prog, "bwrap");
        // Ensure the actual --tmpfs HOME pair precedes re-binds.
        let tmpfs_pair = args
            .windows(2)
            .position(|w| w[0] == "--tmpfs" && w[1] == home_s);
        let install_pair = args
            .windows(3)
            .position(|w| w[0] == "--ro-bind" && w[1] == install_s && w[2] == install_s);
        let ws_pair = args
            .windows(3)
            .position(|w| w[0] == "--ro-bind" && w[1] == ws_s && w[2] == ws_s);
        let scratch_pair = args
            .windows(3)
            .position(|w| w[0] == "--bind" && w[1] == scratch_s && w[2] == scratch_s);
        let runtime_pair = args
            .windows(3)
            .position(|w| w[0] == "--ro-bind" && w[1] == runtime_s && w[2] == runtime_s);
        assert!(tmpfs_pair.is_some(), "missing --tmpfs HOME: {args:?}");
        assert!(install_pair.is_some() && ws_pair.is_some() && scratch_pair.is_some());
        assert!(tmpfs_pair.unwrap() < install_pair.unwrap());
        assert!(tmpfs_pair.unwrap() < ws_pair.unwrap());
        assert!(tmpfs_pair.unwrap() < scratch_pair.unwrap());
        assert!(
            runtime_pair.is_some(),
            "runtime prefix must be re-bound: {args:?}"
        );
        assert!(
            args.windows(2)
                .any(|w| w[0] == "--tmpfs" && w[1] == hhome_s)
        );
        // sandbox-exec profile: deny HOME before allow of needed paths.
        let (prog2, args2, _) = resolved(SandboxMode::SandboxExec, false)
            .wrap_adopted_with_runtime(
                &install,
                &scratch,
                &ws,
                "python3",
                &[],
                false,
                false,
                Some(&runtime),
                Some(&hhome),
            )
            .unwrap();
        assert_eq!(prog2, "/usr/bin/sandbox-exec");
        let profile = &args2[1];
        let deny_home = format!(
            "(deny file-read* (subpath \"{}\"))",
            escape_profile_path(&home_s)
        );
        let deny_hh = format!(
            "(deny file-read* (subpath \"{}\"))",
            escape_profile_path(&hhome_s)
        );
        let allow_idx = profile.find("(allow file-read*").expect("allow file-read*");
        let deny_idx = profile.find(&deny_home).expect("deny HOME");
        assert!(deny_idx < allow_idx, "deny must precede allow: {profile}");
        assert!(profile.contains(&deny_hh), "{profile}");
        let allow_tail = &profile[allow_idx..];
        for p in [&install_s, &ws_s, &scratch_s, &runtime_s] {
            assert!(
                allow_tail.contains(&format!("(subpath \"{}\")", escape_profile_path(p))),
                "allow missing {p}: {profile}"
            );
        }
    }

    #[test]
    fn attach_sources_links_ignores_and_binds_read_only_per_backend() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let src = root.join("source-repo");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("README.md"), "source").unwrap();
        let source = ReadOnlySource {
            path: src.clone(),
            name: "ref".to_string(),
        };
        // Explicit none: symlink + .harness/.gitignore entry, no ro-bind.
        let mut none = resolved(SandboxMode::None, false);
        none.attach_sources(&root, std::slice::from_ref(&source))
            .unwrap();
        let link = root.join(".harness/sources/ref");
        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
        let gi = fs::read_to_string(root.join(".harness/.gitignore")).unwrap();
        assert!(gi.lines().any(|l| l == "sources/"), "{gi}");
        assert!(none.read_only_binds.is_empty());
        // bwrap: directory destination + --ro-bind for the source.
        let root2 = tempfile::tempdir().unwrap();
        let root2 = root2.path().canonicalize().unwrap();
        let mut bw = resolved(SandboxMode::Bwrap, false);
        bw.attach_sources(&root2, std::slice::from_ref(&source))
            .unwrap();
        let dest = root2.join(".harness/sources/ref");
        assert!(dest.is_dir());
        assert_eq!(bw.read_only_binds.len(), 1);
        let (_, args, _) = bw
            .wrap_command(&root2, "echo hi", false, &[], None)
            .unwrap();
        assert!((0..args.len().saturating_sub(2)).any(|i| {
            args[i] == "--ro-bind"
                && args[i + 1] == src.to_string_lossy().as_ref()
                && args[i + 2] == dest.to_string_lossy().as_ref()
        }));
        // sandbox-exec: symlink + explicit file-read* allow on the source path.
        let root3 = tempfile::tempdir().unwrap();
        let root3 = root3.path().canonicalize().unwrap();
        let mut se = resolved(SandboxMode::SandboxExec, false);
        se.attach_sources(&root3, std::slice::from_ref(&source))
            .unwrap();
        assert!(
            root3
                .join(".harness/sources/ref")
                .symlink_metadata()
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let (_, args, _) = se
            .wrap_command(&root3, "echo hi", false, &[], None)
            .unwrap();
        let profile = args.iter().find(|a| a.contains("(version 1)")).unwrap();
        assert!(profile.contains("(allow file-read*"), "{profile}");
        assert!(
            profile.contains(&src.to_string_lossy().to_string()),
            "{profile}"
        );
    }

    #[test]
    fn build_network_applies_only_to_trusted_build_commands() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let policy = SandboxPolicy::default();
        assert!(
            !policy.build_network,
            "trusted build network must be opt-in"
        );
        assert!(!policy.network);
        let sb = ResolvedSandbox::resolve(&policy, Some(SandboxMode::None), None, &root).unwrap();
        assert!(!sb.for_build(false).network);
        assert!(!sb.for_build(true).network);
        let opt_in = ResolvedSandbox::resolve(
            &SandboxPolicy {
                build_network: true,
                ..policy.clone()
            },
            Some(SandboxMode::None),
            None,
            &root,
        )
        .unwrap();
        assert!(opt_in.for_build(true).network);
        assert!(!opt_in.for_build(false).network);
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
