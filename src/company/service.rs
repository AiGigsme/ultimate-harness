//! OS service management for `uh company run loop`: launchd LaunchAgent on
//! macOS and systemd user service on Linux.

use crate::company::store::CompanyStore;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Debug)]
pub struct ServiceSpec {
    pub label: String,
    pub platform: &'static str,
    pub unit_path: PathBuf,
    pub log_path: PathBuf,
    pub content: String,
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn systemd_arg(s: &str) -> String {
    format!(
        "\"{}\"",
        s.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
            .replace('$', "$$")
    )
}

fn systemd_env_line(key: &str, value: &str) -> String {
    format!("Environment={}={}", key, systemd_arg(value))
}

fn current_path() -> String {
    std::env::var("PATH")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin".into())
}

pub fn service_label(store: &CompanyStore) -> Result<String, String> {
    let state = store.load()?;
    let raw = state.company.slug.trim();
    let slug: String = if raw.is_empty() {
        "default".to_string()
    } else {
        raw.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '-'
                }
            })
            .collect()
    };
    Ok(format!("com.uh.company.{slug}"))
}

fn home_dir() -> Result<PathBuf, String> {
    std::env::var("HOME")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "HOME is not set".to_string())
}

fn absolute_exe() -> Result<String, String> {
    std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .map_err(|e| format!("resolve current executable: {e}"))
}

fn working_dir() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

pub fn launchd_plist(
    label: &str,
    exe: &str,
    home: &Path,
    interval: u64,
    log: &Path,
    cwd: &Path,
) -> String {
    let mut env = String::new();
    env.push_str(&format!(
        "\t\t<key>PATH</key>\n\t\t<string>{}</string>\n",
        xml_escape(&current_path())
    ));
    if let Ok(hh) = std::env::var("HARNESS_HOME") {
        if !hh.trim().is_empty() {
            env.push_str(&format!(
                "\t\t<key>HARNESS_HOME</key>\n\t\t<string>{}</string>\n",
                xml_escape(&hh)
            ));
        }
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n\
<dict>\n\
\t<key>Label</key>\n\t<string>{label}</string>\n\
\t<key>ProgramArguments</key>\n\
\t<array>\n\
\t\t<string>{exe}</string>\n\
\t\t<string>company</string>\n\
\t\t<string>--home</string>\n\
\t\t<string>{home}</string>\n\
\t\t<string>run</string>\n\
\t\t<string>loop</string>\n\
\t\t<string>--interval</string>\n\
\t\t<string>{interval}</string>\n\
\t</array>\n\
\t<key>WorkingDirectory</key>\n\t<string>{cwd}</string>\n\
\t<key>EnvironmentVariables</key>\n\t<dict>\n{env}\t</dict>\n\
\t<key>RunAtLoad</key>\n\t<true/>\n\
\t<key>KeepAlive</key>\n\t<true/>\n\
\t<key>ThrottleInterval</key>\n\t<integer>5</integer>\n\
\t<key>StandardOutPath</key>\n\t<string>{log}</string>\n\
\t<key>StandardErrorPath</key>\n\t<string>{log}</string>\n\
</dict>\n\
</plist>\n",
        label = xml_escape(label),
        exe = xml_escape(exe),
        home = xml_escape(&home.to_string_lossy()),
        interval = interval,
        cwd = xml_escape(&cwd.to_string_lossy()),
        log = xml_escape(&log.to_string_lossy()),
        env = env,
    )
}

pub fn systemd_unit(
    label: &str,
    exe: &str,
    home: &Path,
    interval: u64,
    log: &Path,
    cwd: &Path,
) -> String {
    let mut env = vec![systemd_env_line("PATH", &current_path())];
    if let Ok(hh) = std::env::var("HARNESS_HOME") {
        if !hh.trim().is_empty() {
            env.push(systemd_env_line("HARNESS_HOME", &hh));
        }
    }
    format!(
        "[Unit]\n\
Description=Ultimate Harness company scheduler ({label})\n\
\n\
[Service]\n\
Type=simple\n\
ExecStart={exe} company --home {home} run loop --interval {interval}\n\
WorkingDirectory={cwd}\n\
Restart=always\n\
RestartSec=5\n\
{env}\n\
StandardOutput=append:{log}\n\
StandardError=append:{log}\n\
\n\
[Install]\n\
WantedBy=default.target\n",
        label = label.replace('%', "%%"),
        exe = systemd_arg(exe),
        home = systemd_arg(&home.to_string_lossy()),
        interval = interval,
        cwd = systemd_arg(&cwd.to_string_lossy()),
        env = env.join("\n"),
        log = log.to_string_lossy(),
    )
}

fn unit_path(label: &str) -> Result<(&'static str, PathBuf), String> {
    if cfg!(target_os = "macos") {
        Ok((
            "launchd",
            home_dir()?
                .join("Library")
                .join("LaunchAgents")
                .join(format!("{label}.plist")),
        ))
    } else if cfg!(target_os = "linux") {
        let base = std::env::var("XDG_CONFIG_HOME")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().map(|h| h.join(".config")).unwrap_or_default());
        Ok((
            "systemd",
            base.join("systemd")
                .join("user")
                .join(format!("{label}.service")),
        ))
    } else {
        Err("company run service is supported on macOS (launchd) and Linux (systemd user)".into())
    }
}

pub fn build_spec(store: &CompanyStore, interval: u64) -> Result<ServiceSpec, String> {
    let label = service_label(store)?;
    let (platform, path) = unit_path(&label)?;
    let exe = absolute_exe()?;
    let cwd = working_dir();
    let log = store.home.join("logs").join("loop.log");
    let content = if platform == "launchd" {
        launchd_plist(&label, &exe, &store.home, interval, &log, &cwd)
    } else {
        systemd_unit(&label, &exe, &store.home, interval, &log, &cwd)
    };
    Ok(ServiceSpec {
        label,
        platform,
        unit_path: path,
        log_path: log,
        content,
    })
}

fn run_cmd(program: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("{program}: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        return Err(format!("{program} {} failed: {detail}", args.join(" ")));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn status_json(store: &CompanyStore, spec: &ServiceSpec) -> Value {
    if spec.platform == "launchd" {
        let (installed, loaded) = crate::builds::launch_agent_state(&spec.label);
        json!({
            "label": spec.label,
            "platform": spec.platform,
            "installed": installed,
            "loaded": loaded,
            "unit_path": spec.unit_path.to_string_lossy(),
            "log_path": spec.log_path.to_string_lossy(),
            "home": store.home.to_string_lossy(),
        })
    } else {
        let installed = spec.unit_path.is_file();
        let active = Command::new("systemctl")
            .args(["user", "is-active", &format!("{}.service", spec.label)])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        let enabled = Command::new("systemctl")
            .args(["user", "is-enabled", &format!("{}.service", spec.label)])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        json!({
            "label": spec.label,
            "platform": spec.platform,
            "installed": installed,
            "loaded": active,
            "enabled": enabled,
            "unit_path": spec.unit_path.to_string_lossy(),
            "log_path": spec.log_path.to_string_lossy(),
            "home": store.home.to_string_lossy(),
        })
    }
}

pub fn install(store: &CompanyStore, interval: u64, print_only: bool) -> Result<Value, String> {
    let interval = interval.clamp(1, 86_400);
    let spec = build_spec(store, interval)?;
    let mut result = status_json(store, &spec);
    result["interval"] = json!(interval);
    if print_only {
        result["printed"] = json!(true);
        result["content"] = json!(spec.content);
        return Ok(result);
    }
    crate::company::store::ensure_private_dir(spec.log_path.parent().unwrap_or(&store.home))?;
    if spec.platform == "launchd" {
        let service_dir = store.home.join("service");
        crate::company::store::ensure_private_dir(&service_dir)?;
        let source = service_dir.join(format!("{}.plist", spec.label));
        store.write_private(&source, &spec.content)?;
        crate::builds::install_launch_agent(&source, &spec.label)?;
    } else {
        if let Some(parent) = spec.unit_path.parent() {
            crate::company::store::ensure_private_dir(parent)?;
        }
        fs::write(&spec.unit_path, &spec.content)
            .map_err(|e| format!("write {}: {e}", spec.unit_path.display()))?;
        run_cmd("systemctl", &["--user", "daemon-reload"])?;
        run_cmd(
            "systemctl",
            &[
                "--user",
                "enable",
                "--now",
                &format!("{}.service", spec.label),
            ],
        )?;
    }
    result = status_json(store, &spec);
    result["interval"] = json!(interval);
    result["installed"] = json!(true);
    Ok(result)
}

pub fn uninstall(store: &CompanyStore) -> Result<Value, String> {
    let spec = build_spec(store, 30)?;
    if spec.platform == "launchd" {
        crate::builds::remove_launch_agent(&spec.label)?;
        let source = store
            .home
            .join("service")
            .join(format!("{}.plist", spec.label));
        if source.exists() {
            let _ = fs::remove_file(&source);
        }
    } else {
        let _ = Command::new("systemctl")
            .args([
                "--user",
                "disable",
                "--now",
                &format!("{}.service", spec.label),
            ])
            .output();
        if spec.unit_path.exists() {
            fs::remove_file(&spec.unit_path)
                .map_err(|e| format!("remove {}: {e}", spec.unit_path.display()))?;
        }
        let _ = Command::new("systemctl")
            .args(["--user", "daemon-reload"])
            .output();
    }
    let mut result = status_json(store, &spec);
    result["uninstalled"] = json!(true);
    Ok(result)
}

pub fn status(store: &CompanyStore) -> Result<Value, String> {
    let spec = build_spec(store, 30)?;
    Ok(status_json(store, &spec))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launchd_plist_has_loop_args_keepalive_and_logs() {
        let p = launchd_plist(
            "com.uh.company.acme",
            "/usr/local/bin/uh",
            Path::new("/tmp/acme & co"),
            45,
            Path::new("/tmp/acme & co/logs/loop.log"),
            Path::new("/Users/me/project"),
        );
        assert!(p.contains("<string>com.uh.company.acme</string>"));
        assert!(p.contains("<string>/usr/local/bin/uh</string>"));
        assert!(p.contains("<string>--home</string>"));
        assert!(p.contains("<string>/tmp/acme &amp; co</string>"));
        assert!(p.contains("<string>run</string>"));
        assert!(p.contains("<string>loop</string>"));
        assert!(p.contains("<string>45</string>"));
        assert!(p.contains("<key>KeepAlive</key>"));
        assert!(p.contains("<true/>"));
        assert!(p.contains("loop.log"));
    }

    #[test]
    fn systemd_unit_has_restart_exec_and_logs() {
        let u = systemd_unit(
            "com.uh.company.acme",
            "/usr/local/bin/uh",
            Path::new("/home/me/company home"),
            60,
            Path::new("/home/me/company home/logs/loop.log"),
            Path::new("/home/me/project"),
        );
        assert!(u.contains("Description=Ultimate Harness company scheduler (com.uh.company.acme)"));
        assert!(u.contains("ExecStart=\"/usr/local/bin/uh\" company --home \"/home/me/company home\" run loop --interval 60"));
        assert!(u.contains("WorkingDirectory=\"/home/me/project\""));
        assert!(u.contains("Restart=always"));
        assert!(u.contains("StandardOutput=append:/home/me/company home/logs/loop.log"));
        assert!(u.contains("WantedBy=default.target"));
    }
}
