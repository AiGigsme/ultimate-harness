//! Shell command execution with captured + optional streamed output, output
//! caps, and a hard timeout that kills the child process group on Unix.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const CAPTURE_CAP: usize = 512 * 1024;

/// Provider credentials known to the harness. Child commands (tools, builds,
/// tests, plays, hooks) must never inherit these from `uh`'s own environment.
pub const SECRET_ENV_VARS: &[&str] = &[
    "HARNESS_API_KEY",
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "OPENROUTER_API_KEY",
    "DEEPSEEK_API_KEY",
    "GROQ_API_KEY",
    "MISTRAL_API_KEY",
    "XAI_API_KEY",
    "TOGETHER_API_KEY",
    "FIREWORKS_API_KEY",
    "GEMINI_API_KEY",
    "MODEL_API_KEY",
    "PERPLEXITY_API_KEY",
    "GITHUB_TOKEN",
    "GH_TOKEN",
];

/// Variables a child command may inherit. Anything not listed here is withheld:
/// secrets have no reliable naming convention (`DATABASE_URL`, `*_KEY`, ...).
const ENV_ALLOW: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "PWD",
    "TMPDIR",
    "TMP",
    "TEMP",
    "TERM",
    "COLORTERM",
    "NO_COLOR",
    "FORCE_COLOR",
    "CLICOLOR",
    "CLICOLOR_FORCE",
    "COLUMNS",
    "LINES",
    "LANG",
    "LANGUAGE",
    "TZ",
    "CI",
    "EDITOR",
    "PAGER",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    // Proxies and certificates (dependency installs).
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "CURL_CA_BUNDLE",
    "REQUESTS_CA_BUNDLE",
    // Toolchains.
    "CC",
    "CXX",
    "CPP",
    "AR",
    "LD",
    "CFLAGS",
    "CXXFLAGS",
    "CPPFLAGS",
    "LDFLAGS",
    "MAKEFLAGS",
    "SDKROOT",
    "DEVELOPER_DIR",
    "MACOSX_DEPLOYMENT_TARGET",
    "LD_LIBRARY_PATH",
    "DYLD_LIBRARY_PATH",
    "DYLD_FALLBACK_LIBRARY_PATH",
    "VIRTUAL_ENV",
    "JAVA_HOME",
    "MAVEN_OPTS",
    "GRADLE_OPTS",
    "GRADLE_USER_HOME",
    "GOPATH",
    "GOROOT",
    "GOBIN",
    "GOCACHE",
    "GOMODCACHE",
    "GOFLAGS",
    "GOPROXY",
    "GOSUMDB",
    "GOPRIVATE",
    "GOTOOLCHAIN",
    "GOOS",
    "GOARCH",
    "CGO_ENABLED",
];

/// Allowed variable families. Credential-shaped names are still withheld.
const ENV_ALLOW_PREFIXES: &[&str] = &[
    "LC_",
    "XDG_",
    "HARNESS_",
    "UH_",
    "GIT_",
    "DOCKER_",
    "CARGO_",
    "RUST",
    "SCCACHE_DIR",
    "PYTHON",
    "PYENV_",
    "PIP_CACHE",
    "UV_CACHE",
    "UV_PYTHON",
    "CONDA_",
    "POETRY_HOME",
    "NODE_",
    "NVM_",
    "FNM_",
    "VOLTA_",
    "PNPM_HOME",
    "COREPACK_",
    "BUN_INSTALL",
    "DENO_DIR",
    "HOMEBREW_",
    "PKG_CONFIG",
    "CMAKE_",
    "DOTNET_",
    "MISE_",
    "ASDF_",
];

/// User-level opt-in (never project config): comma-separated variable names
/// that child commands may inherit, e.g. `HARNESS_ENV_PASSTHROUGH=DATABASE_URL`.
pub const ENV_PASSTHROUGH_VAR: &str = "HARNESS_ENV_PASSTHROUGH";

fn secret_name(key: &str) -> bool {
    let up = key.to_ascii_uppercase();
    SECRET_ENV_VARS.contains(&up.as_str())
        || ["_KEY", "_TOKEN", "_PAT", "_AUTH", "_ASKPASS"]
            .iter()
            .any(|s| up.ends_with(s))
        || ["SECRET", "PASSWORD", "PASSWD", "CREDENTIAL", "PRIVATE_KEY"]
            .iter()
            .any(|s| up.contains(s))
        || up.starts_with("UH_SITE_")
        || up.starts_with("UH_DASHBOARD")
        || up == "SSH_AUTH_SOCK"
}

fn env_inheritable(key: &str, passthrough: &str) -> bool {
    let up = key.to_ascii_uppercase();
    // Harness/provider credentials are never inheritable, even by opt-in.
    if SECRET_ENV_VARS.contains(&up.as_str()) {
        return false;
    }
    if passthrough.split(',').any(|p| p.trim() == key) {
        return true;
    }
    !secret_name(key)
        && (ENV_ALLOW.contains(&up.as_str())
            || ENV_ALLOW_PREFIXES.iter().any(|p| up.starts_with(p)))
}

/// Limit a child command's environment to [`ENV_ALLOW`] plus the user's
/// opt-ins. Variables set explicitly on `cmd` are kept unless their name is
/// credential-shaped; callers that must hand over a credential set it after.
pub fn strip_secret_env(cmd: &mut Command) {
    let passthrough = std::env::var(ENV_PASSTHROUGH_VAR).unwrap_or_default();
    let explicit: Vec<std::ffi::OsString> = cmd
        .get_envs()
        .filter(|(_, v)| v.is_some())
        .map(|(k, _)| k.to_os_string())
        .collect();
    for key in SECRET_ENV_VARS {
        cmd.env_remove(key);
    }
    for (key, _) in std::env::vars_os() {
        if explicit.contains(&key) {
            continue;
        }
        if !key
            .to_str()
            .is_some_and(|k| env_inheritable(k, &passthrough))
        {
            cmd.env_remove(&key);
        }
    }
    for key in explicit {
        if key.to_str().is_none_or(secret_name) {
            cmd.env_remove(&key);
        }
    }
}

/// Private per-run HOME/TMPDIR outside the workspace (so temp projects cannot
/// inherit the workspace git repo); removed on drop.
struct ScratchGuard {
    dir: PathBuf,
}

impl Drop for ScratchGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn make_scratch() -> Result<ScratchGuard, String> {
    let dir = std::env::temp_dir().join(format!(
        "uh-run-{}-{}",
        std::process::id(),
        crate::util::unix_millis()
    ));
    fs::create_dir_all(&dir)
        .map_err(|e| format!("create sandbox scratch {}: {e}", dir.display()))?;
    let dir = fs::canonicalize(&dir).unwrap_or(dir);
    Ok(ScratchGuard { dir })
}

#[derive(Debug, Clone, Default)]
pub struct CmdOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub duration_ms: u128,
}

impl CmdOutput {
    pub fn success(&self) -> bool {
        !self.timed_out && self.exit_code == Some(0)
    }

    /// Combined output, with stderr emphasized when stdout is empty.
    pub fn combined(&self) -> String {
        match (self.stdout.trim().is_empty(), self.stderr.trim().is_empty()) {
            (true, true) => String::new(),
            (false, true) => self.stdout.clone(),
            (true, false) => self.stderr.clone(),
            (false, false) => format!("{}\n{}", self.stdout.trim_end(), self.stderr.trim_end()),
        }
    }

    pub fn summary_line(&self) -> String {
        if self.timed_out {
            format!("timed out after {:.1}s", self.duration_ms as f64 / 1000.0)
        } else {
            match self.exit_code {
                Some(c) => format!("exit {c}"),
                None => "terminated by signal".to_string(),
            }
        }
    }
}

type OutputCallback = Arc<dyn Fn(&[u8]) + Send + Sync>;

/// After the shell exits, how long a background process may keep the output
/// pipes open before it is stopped.
const BACKGROUND_GRACE: Duration = Duration::from_secs(2);

/// Output reader on its own thread. The buffer is shared so output can be
/// collected even if a detached process never closes the pipe.
struct Drain {
    handle: JoinHandle<()>,
    out: Arc<Mutex<String>>,
}

impl Drain {
    fn wait_until(&self, deadline: Instant) -> bool {
        while !self.handle.is_finished() {
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(5));
        }
        true
    }

    fn take(self) -> String {
        std::mem::take(&mut *self.out.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

fn drain<R: Read + Send + 'static>(
    reader: R,
    echo: bool,
    to_stderr: bool,
    on_chunk: Option<OutputCallback>,
) -> Drain {
    let out = Arc::new(Mutex::new(String::new()));
    let shared = Arc::clone(&out);
    let handle = thread::spawn(move || {
        let mut buf = BufReader::new(reader);
        let mut line = Vec::new();
        loop {
            line.clear();
            match buf.read_until(b'\n', &mut line) {
                Ok(0) => break,
                Ok(_) => {
                    if let Some(cb) = &on_chunk {
                        cb(&line);
                    }
                    let s = String::from_utf8_lossy(&line);
                    if echo {
                        if to_stderr {
                            let mut h = std::io::stderr().lock();
                            let _ = h.write_all(s.as_bytes());
                            let _ = h.flush();
                        } else {
                            let mut h = std::io::stdout().lock();
                            let _ = h.write_all(s.as_bytes());
                            let _ = h.flush();
                        }
                    }
                    let mut out = shared.lock().unwrap_or_else(|e| e.into_inner());
                    if out.len() < CAPTURE_CAP {
                        out.push_str(&s);
                    }
                }
                Err(_) => break,
            }
        }
    });
    Drain { handle, out }
}

#[cfg(unix)]
fn kill_group(child: &mut std::process::Child) {
    let pid = child.id() as i32;
    if pid > 0 {
        // Negative PID targets the whole process group (created via process_group(0)).
        // Use the libc kill(2) syscall directly: external `kill` binaries differ on
        // `--`/negative-PID handling across minimal Linux images.
        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        unsafe {
            kill(-pid, 9);
        }
    }
    let _ = child.kill();
}

#[cfg(not(unix))]
fn kill_group(child: &mut std::process::Child) {
    let _ = child.kill();
}

/// Run a shell command in `root`. `timeout_secs` is clamped to at least 1s.
pub fn run_shell(root: &Path, command: &str, timeout_secs: u64, echo: bool) -> CmdOutput {
    run_shell_full(root, command, timeout_secs, echo, None, &[])
}

/// Like `run_shell`, optionally feeding stdin and extra environment variables.
pub fn run_shell_full(
    root: &Path,
    command: &str,
    timeout_secs: u64,
    echo: bool,
    stdin_data: Option<&str>,
    envs: &[(&str, &str)],
) -> CmdOutput {
    run_shell_sandboxed(
        root,
        command,
        timeout_secs,
        echo,
        stdin_data,
        envs,
        &crate::sandbox::ResolvedSandbox::unsandboxed(),
    )
}

/// Run a shell command wrapped by an OS sandbox backend.
pub fn run_shell_sandboxed(
    root: &Path,
    command: &str,
    timeout_secs: u64,
    echo: bool,
    stdin_data: Option<&str>,
    envs: &[(&str, &str)],
    sandbox: &crate::sandbox::ResolvedSandbox,
) -> CmdOutput {
    run_shell_sandboxed_streaming(
        root,
        command,
        timeout_secs,
        echo,
        stdin_data,
        envs,
        sandbox,
        None,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
/// Streaming/controllable variant of [`run_shell_sandboxed`]: `on_chunk`
/// receives stdout and stderr bytes as lines arrive, and setting `stop`
/// kills the child process group (result carries no exit code).
pub fn run_shell_sandboxed_streaming(
    root: &Path,
    command: &str,
    timeout_secs: u64,
    echo: bool,
    stdin_data: Option<&str>,
    envs: &[(&str, &str)],
    sandbox: &crate::sandbox::ResolvedSandbox,
    on_chunk: Option<OutputCallback>,
    stop: Option<Arc<AtomicBool>>,
) -> CmdOutput {
    let start = Instant::now();
    let mut env_pairs: Vec<(String, String)> = envs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    if sandbox.backend != crate::sandbox::SandboxMode::None {
        // Child HOME is a private scratch dir; keep the real Rust toolchain
        // locations visible/readable without exposing the rest of HOME.
        if let Some(real_home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
            for (k, v) in crate::sandbox::child_toolchain_env(&PathBuf::from(real_home)) {
                if !env_pairs.iter().any(|(existing, _)| existing == &k) {
                    env_pairs.push((k, v));
                }
            }
        }
    }
    let scratch_guard = if sandbox.backend == crate::sandbox::SandboxMode::None {
        None
    } else {
        match make_scratch() {
            Ok(g) => Some(g),
            Err(e) => {
                return CmdOutput {
                    exit_code: None,
                    stdout: String::new(),
                    stderr: format!("sandbox scratch error: {e}"),
                    timed_out: false,
                    duration_ms: start.elapsed().as_millis(),
                };
            }
        }
    };
    let scratch_path = scratch_guard.as_ref().map(|g| g.dir.as_path());
    let (program, args, extra_env) = match sandbox.wrap_command(
        root,
        command,
        stdin_data.is_some(),
        &env_pairs,
        scratch_path,
    ) {
        Ok(v) => v,
        Err(e) => {
            return CmdOutput {
                exit_code: None,
                stdout: String::new(),
                stderr: format!("sandbox error: {e}"),
                timed_out: false,
                duration_ms: start.elapsed().as_millis(),
            };
        }
    };
    let mut cmd = Command::new(&program);
    strip_secret_env(&mut cmd);
    cmd.args(&args)
        .current_dir(root)
        .env("HARNESS_WORKSPACE", root.to_string_lossy().to_string())
        .stdin(if stdin_data.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return CmdOutput {
                exit_code: None,
                stdout: String::new(),
                stderr: format!("failed to spawn shell: {e}"),
                timed_out: false,
                duration_ms: start.elapsed().as_millis(),
            };
        }
    };
    if let Some(data) = stdin_data {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(data.as_bytes());
        }
    }
    let out_handle = child
        .stdout
        .take()
        .map(|r| drain(r, echo, false, on_chunk.clone()));
    let err_handle = child.stderr.take().map(|r| drain(r, echo, true, on_chunk));

    let timeout = Duration::from_secs(timeout_secs.max(1));
    let mut timed_out = false;
    let mut exit_code = None;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                exit_code = status.code();
                break;
            }
            Ok(None) => {
                if stop
                    .as_ref()
                    .map(|s| s.load(Ordering::Relaxed))
                    .unwrap_or(false)
                {
                    kill_group(&mut child);
                    let _ = child.wait();
                    break;
                }
                if start.elapsed() >= timeout {
                    timed_out = true;
                    kill_group(&mut child);
                    let _ = child.wait();
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                let _ = child.kill();
                break;
            }
        }
    }
    // A background process (`server &`) can hold the pipes open after the shell
    // exits; waiting for EOF would ignore the timeout. Give it a short grace,
    // stop the process group, and never wait longer than that.
    let drains: Vec<&Drain> = out_handle.iter().chain(err_handle.iter()).collect();
    let mut background_stopped = false;
    let grace = Instant::now() + BACKGROUND_GRACE;
    if !drains.iter().all(|d| d.wait_until(grace)) {
        background_stopped = !timed_out;
        kill_group(&mut child);
        let last = Instant::now() + Duration::from_millis(500);
        for d in &drains {
            d.wait_until(last);
        }
    }
    drop(drains);
    let stdout = out_handle.map(Drain::take).unwrap_or_default();
    let mut stderr = err_handle.map(Drain::take).unwrap_or_default();
    if background_stopped {
        if !stderr.is_empty() && !stderr.ends_with('\n') {
            stderr.push('\n');
        }
        stderr.push_str("[uh] the command left a background process running; it was stopped. Start and use a server within one command, or redirect its output to a file.\n");
    }
    CmdOutput {
        exit_code,
        stdout,
        stderr,
        timed_out,
        duration_ms: start.elapsed().as_millis(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_secret_env_removes_known_and_shaped_credentials() {
        let mut cmd = Command::new("/usr/bin/env");
        cmd.env("OPENAI_API_KEY", "sk-a")
            .env("MODEL_API_KEY", "sk-b")
            .env("PERPLEXITY_API_KEY", "pplx-c")
            .env("MY_CUSTOM_TOKEN", "tok-d")
            .env("UH_SITE_DEMO_OAUTH", "tok-e")
            .env("SSH_AUTH_SOCK", "/tmp/agent.sock")
            .env("SAFE_VALUE", "keep");
        strip_secret_env(&mut cmd);
        let envs: std::collections::HashMap<_, _> = cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().to_string(),
                    v.map(|v| v.to_string_lossy().to_string()),
                )
            })
            .collect();
        for stripped in [
            "OPENAI_API_KEY",
            "MODEL_API_KEY",
            "PERPLEXITY_API_KEY",
            "MY_CUSTOM_TOKEN",
            "UH_SITE_DEMO_OAUTH",
            "SSH_AUTH_SOCK",
        ] {
            assert_eq!(
                envs.get(stripped),
                Some(&None),
                "{stripped} not stripped: {envs:?}"
            );
        }
        assert_eq!(envs.get("SAFE_VALUE"), Some(&Some("keep".to_string())));
    }

    #[test]
    fn captures_and_echo_off() {
        let tmp = tempfile::tempdir().unwrap();
        let out = run_shell(
            tmp.path(),
            "printf hello; printf oops >&2; exit 3",
            5,
            false,
        );
        assert_eq!(out.exit_code, Some(3));
        assert_eq!(out.stdout, "hello");
        assert_eq!(out.stderr, "oops");
        assert!(!out.success());
        assert!(!out.timed_out);
    }

    #[test]
    fn timeout_kills_command() {
        let tmp = tempfile::tempdir().unwrap();
        let out = run_shell(tmp.path(), "sleep 5", 1, false);
        assert!(out.timed_out);
        assert!(out.duration_ms < 4500);
    }

    #[test]
    fn only_allowlisted_environment_is_inherited() {
        for ok in ["PATH", "LC_ALL", "CARGO_HOME", "https_proxy", "PYTHONPATH"] {
            assert!(env_inheritable(ok, ""), "{ok} should be inherited");
        }
        for bad in [
            "SUPABASE_SERVICE_ROLE_KEY",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_ACCESS_KEY_ID",
            "DATABASE_URL",
            "CARGO_REGISTRY_TOKEN",
            "HARNESS_API_KEY",
            "SOME_RANDOM_SETTING",
        ] {
            assert!(!env_inheritable(bad, ""), "{bad} should be withheld");
        }
        assert!(env_inheritable("DATABASE_URL", "FOO, DATABASE_URL"));
        assert!(!env_inheritable("OPENAI_API_KEY", "OPENAI_API_KEY"));
    }

    #[test]
    fn background_process_cannot_outlast_the_command() {
        let tmp = tempfile::tempdir().unwrap();
        let out = run_shell(tmp.path(), "sleep 30 & echo started", 20, false);
        assert!(out.duration_ms < 8000, "took {}ms", out.duration_ms);
        assert_eq!(out.exit_code, Some(0));
        assert_eq!(out.stdout, "started\n");
        assert!(out.stderr.contains("background process"), "{}", out.stderr);
    }

    #[test]
    fn timeout_kills_background_grandchildren() {
        let tmp = tempfile::tempdir().unwrap();
        let out = run_shell(tmp.path(), "sleep 30 & sleep 30", 1, false);
        assert!(out.timed_out);
        assert!(out.duration_ms < 4500, "took {}ms", out.duration_ms);
    }
}
