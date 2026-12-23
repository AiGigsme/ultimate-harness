//! Builds: everything the Constructor finished, as things you can use.
//!
//! Each finished job is recorded in `$HARNESS_HOME/builds.json`; existing
//! projects under `~/uh-constructs` that UH created are picked up too. For
//! each build UH works out what it does (plan summary / README), how to run
//! it (Cargo, npm, Python or a user-set command), and its launchd schedule
//! (a `*.plist` at the project root). Actions: build, run now, schedule
//! on/off, open, update (re-plan on the same folder) and delete (to Trash).
//! Runs are logged under `<project>/.harness/runs/`.

use crate::sandbox::{ResolvedSandbox, SandboxMode};
use crate::util::{harness_home, truncate_chars, unix_millis, utc_now_iso, write_atomic};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const UH_INIT_COMMIT: &str = "Initialize project from Ultimate Harness constructor";
const RUN_TIMEOUT_SECS: u64 = 30 * 60;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Build {
    pub id: String,
    pub name: String,
    pub dest: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub goal: String,
    #[serde(default)]
    pub stack: Vec<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub job_id: String,
    #[serde(default)]
    pub finished_at: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub tasks: Vec<String>,
    /// User override for "Run now" (run with /bin/sh -c in the project).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub run_command: String,
    #[serde(default)]
    pub history: Vec<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct BuildsFile {
    #[serde(default)]
    builds: Vec<Build>,
}

fn builds_path(home: &Path) -> PathBuf {
    home.join("builds.json")
}

pub fn load_at(home: &Path) -> Vec<Build> {
    fs::read_to_string(builds_path(home))
        .ok()
        .and_then(|t| serde_json::from_str::<BuildsFile>(&t).ok())
        .map(|f| f.builds)
        .unwrap_or_default()
}

fn save_at(home: &Path, builds: &[Build]) -> Result<(), String> {
    fs::create_dir_all(home).map_err(|e| e.to_string())?;
    let text = serde_json::to_string_pretty(&BuildsFile {
        builds: builds.to_vec(),
    })
    .map_err(|e| e.to_string())?;
    crate::util::write_atomic(&builds_path(home), format!("{text}\n").as_bytes())
}

pub fn build_id(dest: &Path) -> String {
    let base = dest
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "build".into());
    crate::util::slugify(&base)
}

/// True when `dest` is a git repo whose history starts with UH's init commit.
pub fn is_uh_build(dest: &Path) -> bool {
    dest.join(".git").exists()
        && crate::tasks::git(dest, &["log", "--format=%s", "--reverse", "-n", "200"])
            .map(|out| out.lines().any(|l| l.trim() == UH_INIT_COMMIT))
            .unwrap_or(false)
}

/// Record (or update) a finished Constructor job.
#[allow(clippy::too_many_arguments)]
pub fn record_at(
    home: &Path,
    dest: &Path,
    name: &str,
    summary: &str,
    goal: &str,
    stack: &[String],
    tasks: &[String],
    status: &str,
    job_id: &str,
) -> Result<Build, String> {
    let mut builds = load_at(home);
    let dest_s = dest.to_string_lossy().to_string();
    let now = utc_now_iso();
    let entry = match builds.iter_mut().find(|b| b.dest == dest_s) {
        Some(b) => {
            b.history.push(format!(
                "{now} update ({status}): {}",
                truncate_chars(goal, 200)
            ));
            if b.history.len() > 30 {
                let drop = b.history.len() - 30;
                b.history.drain(..drop);
            }
            b.status = status.to_string();
            b.job_id = job_id.to_string();
            b.finished_at = now;
            b.tasks.extend(tasks.iter().cloned());
            b.clone()
        }
        None => {
            let mut id = build_id(dest);
            if builds.iter().any(|b| b.id == id) {
                id = format!("{id}-{}", unix_millis() % 100_000);
            }
            let b = Build {
                id,
                name: name.to_string(),
                dest: dest_s,
                summary: summary.to_string(),
                goal: goal.to_string(),
                stack: stack.to_vec(),
                status: status.to_string(),
                job_id: job_id.to_string(),
                finished_at: now.clone(),
                created_at: now.clone(),
                tasks: tasks.to_vec(),
                run_command: String::new(),
                history: vec![format!("{now} built ({status})")],
            };
            builds.push(b.clone());
            b
        }
    };
    save_at(home, &builds)?;
    Ok(entry)
}

fn readme_text(dest: &Path) -> String {
    for n in ["README.md", "README", "readme.md", "README.txt"] {
        if let Ok(t) = fs::read_to_string(dest.join(n)) {
            return t;
        }
    }
    String::new()
}

/// First prose paragraph of a README (skips the title and badges).
fn readme_blurb(text: &str) -> String {
    let mut para = Vec::new();
    for line in text.lines() {
        let l = line.trim();
        if l.starts_with('#') || l.starts_with("[!") || l.starts_with("![") || l.starts_with("```")
        {
            if !para.is_empty() {
                break;
            }
            continue;
        }
        if l.is_empty() {
            if !para.is_empty() {
                break;
            }
            continue;
        }
        para.push(l);
    }
    truncate_chars(&para.join(" "), 400)
}

/// Pick up UH-created projects in `~/uh-constructs` that are not listed yet.
pub fn backfill_at(home: &Path, constructs: &Path) -> usize {
    let Ok(rd) = fs::read_dir(constructs) else {
        return 0;
    };
    let mut builds = load_at(home);
    let mut added = 0;
    let mut dirs: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    for d in dirs {
        let s = d.to_string_lossy().to_string();
        if builds.iter().any(|b| b.dest == s) || !is_uh_build(&d) {
            continue;
        }
        let name = d
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let mut id = build_id(&d);
        if builds.iter().any(|b| b.id == id) {
            id = format!("{id}-{}", builds.len());
        }
        let created = crate::tasks::git(&d, &["log", "-1", "--format=%cI"]).unwrap_or_default();
        builds.push(Build {
            id,
            name,
            dest: s,
            summary: readme_blurb(&readme_text(&d)),
            status: "found".into(),
            created_at: created.trim().to_string(),
            finished_at: created.trim().to_string(),
            history: vec![format!("{} found in uh-constructs", utc_now_iso())],
            ..Default::default()
        });
        added += 1;
    }
    if added > 0 {
        let _ = save_at(home, &builds);
    }
    added
}

pub fn default_constructs_dir() -> Option<PathBuf> {
    std::env::var("HOME")
        .ok()
        .filter(|h| !h.trim().is_empty())
        .map(|h| PathBuf::from(h).join("uh-constructs"))
}

pub fn get_at(home: &Path, id: &str) -> Result<Build, String> {
    load_at(home)
        .into_iter()
        .find(|b| b.id == id)
        .ok_or_else(|| format!("no build `{id}`"))
}

/// True when `dest` is a build UH recorded (used to allow updates in place).
pub fn is_registered(home: &Path, dest: &Path) -> bool {
    let s = dest.to_string_lossy().to_string();
    load_at(home).iter().any(|b| b.dest == s)
}

pub fn set_run_command_at(home: &Path, id: &str, cmd: &str) -> Result<(), String> {
    let mut builds = load_at(home);
    let b = builds
        .iter_mut()
        .find(|b| b.id == id)
        .ok_or_else(|| format!("no build `{id}`"))?;
    b.run_command = cmd.trim().to_string();
    save_at(home, &builds)
}

fn forget_at(home: &Path, id: &str) -> Result<(), String> {
    let mut builds = load_at(home);
    builds.retain(|b| b.id != id);
    save_at(home, &builds)
}

// ---------------------------------------------------------- introspection

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Runner {
    pub kind: String,
    pub build: Option<Vec<String>>,
    pub run: Vec<String>,
    /// File that must exist before running (else build first).
    pub artifact: Option<String>,
}

fn toml_package_name(text: &str) -> Option<String> {
    let mut in_pkg = false;
    let mut bin_name = None;
    let mut in_bin = false;
    let mut pkg = None;
    for line in text.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            in_pkg = l == "[package]";
            in_bin = l == "[[bin]]";
            continue;
        }
        if let Some(v) = l.strip_prefix("name") {
            let v = v.trim_start();
            if let Some(v) = v.strip_prefix('=') {
                let v = v.trim().trim_matches('"').to_string();
                if in_pkg && pkg.is_none() {
                    pkg = Some(v);
                } else if in_bin && bin_name.is_none() {
                    bin_name = Some(v);
                }
            }
        }
    }
    bin_name.or(pkg)
}

pub fn detect_runner(dest: &Path) -> Option<Runner> {
    if let Ok(t) = fs::read_to_string(dest.join("Cargo.toml")) {
        if let Some(name) = toml_package_name(&t) {
            let bin = format!("target/release/{name}");
            return Some(Runner {
                kind: "rust".into(),
                build: Some(vec!["cargo".into(), "build".into(), "--release".into()]),
                run: vec![dest.join(&bin).to_string_lossy().to_string()],
                artifact: Some(bin),
            });
        }
    }
    if let Ok(t) = fs::read_to_string(dest.join("package.json")) {
        let v: Value = serde_json::from_str(&t).unwrap_or(Value::Null);
        if v.pointer("/scripts/start").is_some() {
            return Some(Runner {
                kind: "node".into(),
                build: Some(vec!["npm".into(), "install".into()]),
                run: vec!["npm".into(), "start".into()],
                artifact: Some("node_modules".into()),
            });
        }
    }
    for entry in ["main.py", "app.py", "bot.py"] {
        if dest.join(entry).is_file() {
            let py = if dest.join(".venv/bin/python").exists() {
                ".venv/bin/python".to_string()
            } else {
                "python3".to_string()
            };
            return Some(Runner {
                kind: "python".into(),
                build: None,
                run: vec![py, entry.into()],
                artifact: None,
            });
        }
    }
    None
}

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Schedule {
    pub plist: String,
    pub label: String,
    pub when: String,
    pub program: Vec<String>,
    pub stdout_path: String,
    pub stderr_path: String,
    pub installed: bool,
    pub loaded: bool,
    /// Editable form of the timing (None when the plist uses something the
    /// editor does not express, e.g. StartInterval).
    pub spec: Option<ScheduleSpec>,
    pub working_dir: String,
}

/// What the Builds schedule editor sets.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ScheduleSpec {
    /// daily | every2 | every3 | weekly | monthly
    pub freq: String,
    pub hour: u8,
    pub minute: u8,
    #[serde(default)]
    pub weekday: u8,
    #[serde(default = "one")]
    pub day: u8,
}

fn one() -> u8 {
    1
}

impl ScheduleSpec {
    pub fn validate(&self) -> Result<(), String> {
        if !matches!(
            self.freq.as_str(),
            "daily" | "every2" | "every3" | "weekly" | "monthly"
        ) {
            return Err("frequency must be daily, every2, every3, weekly or monthly".into());
        }
        if self.hour > 23 || self.minute > 59 || self.weekday > 6 || !(1..=31).contains(&self.day) {
            return Err("time or day out of range".into());
        }
        Ok(())
    }

    pub fn calendar_xml(&self) -> String {
        let dict = |extra: &str| {
            format!(
                "\t<dict>\n{extra}\t\t<key>Hour</key>\n\t\t<integer>{}</integer>\n\t\t<key>Minute</key>\n\t\t<integer>{}</integer>\n\t</dict>\n",
                self.hour, self.minute
            )
        };
        match self.freq.as_str() {
            "weekly" => dict(&format!(
                "\t\t<key>Weekday</key>\n\t\t<integer>{}</integer>\n",
                self.weekday
            )),
            "monthly" => dict(&format!(
                "\t\t<key>Day</key>\n\t\t<integer>{}</integer>\n",
                self.day
            )),
            "every2" | "every3" => {
                let step = if self.freq == "every2" { 2 } else { 3 };
                let mut out = String::from("\t<array>\n");
                for d in (1..=31).step_by(step) {
                    out.push_str(&dict(&format!(
                        "\t\t<key>Day</key>\n\t\t<integer>{d}</integer>\n"
                    )));
                }
                out.push_str("\t</array>\n");
                out
            }
            _ => dict(""),
        }
    }
}

fn spec_from_dicts(dicts: &[Vec<(String, i64)>]) -> Option<ScheduleSpec> {
    let g = |d: &Vec<(String, i64)>, k: &str| d.iter().find(|(n, _)| n == k).map(|(_, v)| *v);
    let first = dicts.first()?;
    let hour = g(first, "Hour")? as u8;
    let minute = g(first, "Minute").unwrap_or(0) as u8;
    if dicts.len() > 1 {
        let days: Vec<i64> = dicts.iter().filter_map(|d| g(d, "Day")).collect();
        let step = if days.len() >= 2 {
            days[1] - days[0]
        } else {
            0
        };
        let freq = match step {
            2 => "every2",
            3 => "every3",
            _ => return None,
        };
        return Some(ScheduleSpec {
            freq: freq.into(),
            hour,
            minute,
            weekday: 0,
            day: 1,
        });
    }
    if let Some(w) = g(first, "Weekday") {
        return Some(ScheduleSpec {
            freq: "weekly".into(),
            hour,
            minute,
            weekday: w.rem_euclid(7) as u8,
            day: 1,
        });
    }
    if let Some(d) = g(first, "Day") {
        return Some(ScheduleSpec {
            freq: "monthly".into(),
            hour,
            minute,
            weekday: 0,
            day: d as u8,
        });
    }
    Some(ScheduleSpec {
        freq: "daily".into(),
        hour,
        minute,
        weekday: 0,
        day: 1,
    })
}

pub fn plist_string_after(text: &str, key: &str) -> Option<String> {
    let i = text.find(&format!("<key>{key}</key>"))?;
    let rest = &text[i..];
    let s = rest.find("<string>")? + "<string>".len();
    let e = rest[s..].find("</string>")?;
    // The next element after the key must be the string (not a dict etc.).
    let between = &rest[format!("<key>{key}</key>").len()..s - "<string>".len()];
    if !between.trim().is_empty() {
        return None;
    }
    Some(xml_unescape(rest[s..s + e].trim()))
}

fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn plist_block_after<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let i = text.find(&format!("<key>{key}</key>"))?;
    let rest = &text[i + key.len() + 11..];
    let rest_t = rest.trim_start();
    let (open, close) = if rest_t.starts_with("<dict>") {
        ("<dict>", "</dict>")
    } else if rest_t.starts_with("<array>") {
        ("<array>", "</array>")
    } else if rest_t.starts_with("<integer>") {
        ("<integer>", "</integer>")
    } else {
        return None;
    };
    let s = rest.find(open)? + open.len();
    let e = rest[s..].find(close)?;
    Some(&rest[s..s + e])
}

fn ints_in_dict(d: &str) -> Vec<(String, i64)> {
    let mut out = Vec::new();
    let mut rest = d;
    while let Some(k) = rest.find("<key>") {
        let after = &rest[k + 5..];
        let Some(ke) = after.find("</key>") else {
            break;
        };
        let key = after[..ke].to_string();
        let after2 = &after[ke + 6..];
        if let Some(is) = after2.trim_start().strip_prefix("<integer>") {
            if let Some(ie) = is.find("</integer>") {
                if let Ok(n) = is[..ie].trim().parse::<i64>() {
                    out.push((key, n));
                }
            }
        }
        rest = after2;
    }
    out
}

fn hm(h: i64, m: i64) -> String {
    let (h12, ap) = match h {
        0 => (12, "AM"),
        1..=11 => (h, "AM"),
        12 => (12, "PM"),
        _ => (h - 12, "PM"),
    };
    format!("{h12}:{m:02} {ap}")
}

fn describe_calendar(dicts: &[Vec<(String, i64)>]) -> String {
    const DAYS: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    let parts: Vec<String> = dicts
        .iter()
        .map(|d| {
            let g = |k: &str| d.iter().find(|(n, _)| n == k).map(|(_, v)| *v);
            let time = match (g("Hour"), g("Minute")) {
                (Some(h), Some(m)) => format!("at {}", hm(h, m)),
                (Some(h), None) => format!("at {}", hm(h, 0)),
                (None, Some(m)) => format!("at minute {m} of every hour"),
                (None, None) => "every minute".into(),
            };
            let day = match (g("Weekday"), g("Day")) {
                (Some(w), _) => format!("Every {}", DAYS[(w.rem_euclid(7)) as usize]),
                (None, Some(d)) => format!("Monthly on day {d}"),
                _ if g("Hour").is_some() => "Every day".into(),
                _ => String::new(),
            };
            format!("{day} {time}").trim().to_string()
        })
        .collect();
    parts.join("; ")
}

pub fn parse_plist(text: &str) -> Option<Schedule> {
    let label = plist_string_after(text, "Label")?;
    let mut program = Vec::new();
    if let Some(arr) = plist_block_after(text, "ProgramArguments") {
        let mut rest = arr;
        while let Some(s) = rest.find("<string>") {
            let after = &rest[s + 8..];
            let Some(e) = after.find("</string>") else {
                break;
            };
            program.push(xml_unescape(after[..e].trim()));
            rest = &after[e..];
        }
    } else if let Some(p) = plist_string_after(text, "Program") {
        program.push(p);
    }
    let mut spec = None;
    let when = if let Some(block) = plist_block_after(text, "StartCalendarInterval") {
        let dicts: Vec<Vec<(String, i64)>> = if text
            [text.find("<key>StartCalendarInterval</key>").unwrap_or(0)..]
            .trim_start_matches("<key>StartCalendarInterval</key>")
            .trim_start()
            .starts_with("<array>")
        {
            block
                .split("<dict>")
                .skip(1)
                .map(|d| ints_in_dict(d.split("</dict>").next().unwrap_or("")))
                .collect()
        } else {
            vec![ints_in_dict(block)]
        };
        spec = spec_from_dicts(&dicts);
        match spec.as_ref().map(|s| s.freq.as_str()) {
            Some("every2") | Some("every3") => {
                let s = spec.as_ref().unwrap();
                format!(
                    "Every {} days at {}",
                    if s.freq == "every2" { 2 } else { 3 },
                    hm(s.hour as i64, s.minute as i64)
                )
            }
            _ => describe_calendar(&dicts),
        }
    } else if let Some(n) =
        plist_block_after(text, "StartInterval").and_then(|n| n.trim().parse::<u64>().ok())
    {
        if n % 3600 == 0 {
            format!("Every {} hour(s)", n / 3600)
        } else if n % 60 == 0 {
            format!("Every {} minute(s)", n / 60)
        } else {
            format!("Every {n} seconds")
        }
    } else if text.contains("<key>RunAtLoad</key>") {
        "At login".into()
    } else {
        "On demand".into()
    };
    Some(Schedule {
        plist: String::new(),
        label,
        when,
        program,
        stdout_path: plist_string_after(text, "StandardOutPath").unwrap_or_default(),
        stderr_path: plist_string_after(text, "StandardErrorPath").unwrap_or_default(),
        installed: false,
        loaded: false,
        spec,
        working_dir: plist_string_after(text, "WorkingDirectory").unwrap_or_default(),
    })
}

fn launch_agents_dir() -> Option<PathBuf> {
    std::env::var("HOME")
        .ok()
        .map(|h| PathBuf::from(h).join("Library/LaunchAgents"))
}

fn uid() -> String {
    Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

fn launchctl_loaded(label: &str) -> bool {
    cfg!(target_os = "macos")
        && Command::new("launchctl")
            .args(["list", label])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
}

pub fn detect_schedule(dest: &Path) -> Option<Schedule> {
    // Project root first, then the usual subfolders builds put them in.
    let mut plists: Vec<PathBuf> = Vec::new();
    for dir in [
        "",
        "launchd",
        "LaunchAgents",
        "deploy",
        "scripts",
        "scheduler",
    ] {
        let d = if dir.is_empty() {
            dest.to_path_buf()
        } else {
            dest.join(dir)
        };
        let Ok(rd) = fs::read_dir(&d) else { continue };
        let mut found: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().map(|x| x == "plist").unwrap_or(false))
            .collect();
        found.sort();
        plists.extend(found);
    }
    let p = plists.into_iter().next()?;
    let text = fs::read_to_string(&p).ok()?;
    let mut s = parse_plist(&text)?;
    s.plist = p.to_string_lossy().to_string();
    if let Some(dir) = launch_agents_dir() {
        s.installed = dir.join(format!("{}.plist", s.label)).exists();
    }
    s.loaded = launchctl_loaded(&s.label);
    Some(s)
}

fn valid_label(l: &str) -> bool {
    !l.is_empty()
        && l.len() < 200
        && l.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

/// Install the project's plist into ~/Library/LaunchAgents and load it.
pub fn schedule_on(b: &Build) -> Result<String, String> {
    let dest = PathBuf::from(&b.dest);
    let s = detect_schedule(&dest).ok_or("this build has no .plist schedule file")?;
    if !valid_label(&s.label) {
        return Err(format!("plist Label `{}` looks invalid", s.label));
    }
    let prog = s.program.first().ok_or("plist has no ProgramArguments")?;
    let canon_dest = fs::canonicalize(&dest).unwrap_or(dest.clone());
    let prog_path = PathBuf::from(prog);
    // Schedules UH wrote itself run the build's command from its folder.
    let uh_generated = s.label.starts_with("com.uh.build.")
        && prog == "/bin/sh"
        && Path::new(&s.working_dir) == dest;
    let in_project = uh_generated
        || prog_path.starts_with(&dest)
        || fs::canonicalize(&prog_path)
            .map(|p| p.starts_with(&canon_dest))
            .unwrap_or(false);
    if !in_project {
        return Err(format!(
            "the schedule runs {prog}, which is outside this project; UH only installs schedules that run the build itself"
        ));
    }
    if !prog_path.exists() {
        return Err(format!("{prog} does not exist yet; click Build first"));
    }
    if !cfg!(target_os = "macos") {
        return Err("schedules use launchd and need macOS".into());
    }
    let dir = launch_agents_dir().ok_or("HOME is not set")?;
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let target = dir.join(format!("{}.plist", s.label));
    fs::copy(&s.plist, &target).map_err(|e| format!("copy plist: {e}"))?;
    let domain = format!("gui/{}", uid());
    let _ = Command::new("launchctl")
        .args(["bootout", &format!("{domain}/{}", s.label)])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let out = Command::new("launchctl")
        .args(["bootstrap", &domain])
        .arg(&target)
        .output()
        .map_err(|e| format!("launchctl: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "launchctl bootstrap failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(format!("Scheduled: {} ({})", s.when, s.label))
}

/// Copy `plist` into ~/Library/LaunchAgents/<label>.plist and (re)load it.
pub fn install_launch_agent(plist: &Path, label: &str) -> Result<(), String> {
    if !valid_label(label) {
        return Err(format!("launchd label `{label}` looks invalid"));
    }
    if !cfg!(target_os = "macos") {
        return Err("schedules use launchd and need macOS".into());
    }
    let dir = launch_agents_dir().ok_or("HOME is not set")?;
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let target = dir.join(format!("{label}.plist"));
    fs::copy(plist, &target).map_err(|e| format!("copy plist: {e}"))?;
    let domain = format!("gui/{}", uid());
    let _ = Command::new("launchctl")
        .args(["bootout", &format!("{domain}/{label}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let out = Command::new("launchctl")
        .args(["bootstrap", &domain])
        .arg(&target)
        .output()
        .map_err(|e| format!("launchctl: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "launchctl bootstrap failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

/// Unload and remove ~/Library/LaunchAgents/<label>.plist.
pub fn remove_launch_agent(label: &str) -> Result<(), String> {
    if !valid_label(label) {
        return Err("launchd label looks invalid".into());
    }
    if cfg!(target_os = "macos") {
        let _ = Command::new("launchctl")
            .args(["bootout", &format!("gui/{}/{label}", uid())])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    if let Some(dir) = launch_agents_dir() {
        let target = dir.join(format!("{label}.plist"));
        if target.exists() {
            fs::remove_file(&target).map_err(|e| format!("remove {}: {e}", target.display()))?;
        }
    }
    Ok(())
}

pub fn launch_agent_state(label: &str) -> (bool, bool) {
    let installed = launch_agents_dir()
        .map(|d| d.join(format!("{label}.plist")).exists())
        .unwrap_or(false);
    (installed, launchctl_loaded(label))
}

pub fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Replace the value element after `<key>KEY</key>` (dict/array/integer).
fn replace_plist_value(text: &str, key: &str, new_value: &str) -> Option<String> {
    let k = format!("<key>{key}</key>");
    let i = text.find(&k)? + k.len();
    let rest = &text[i..];
    let t = rest.trim_start();
    let lead = rest.len() - t.len();
    let (open, close) = ["<dict>", "<array>", "<integer>"]
        .iter()
        .zip(["</dict>", "</array>", "</integer>"])
        .find(|(o, _)| t.starts_with(**o))
        .map(|(o, c)| (*o, c))?;
    let _ = open;
    let end = t.find(close)? + close.len();
    Some(format!(
        "{}\n{}{}",
        &text[..i],
        new_value.trim_end(),
        &text[i + lead + end..]
    ))
}

/// Set when a build runs. Edits its plist (or writes one under launchd/ if it
/// has none) and reloads it when the schedule is on.
pub fn set_schedule(b: &Build, spec: &ScheduleSpec) -> Result<String, String> {
    spec.validate()?;
    let dest = PathBuf::from(&b.dest);
    let cal = spec.calendar_xml();
    let existing = detect_schedule(&dest);
    let (path, was_on) = match &existing {
        Some(s) => {
            let text = fs::read_to_string(&s.plist).map_err(|e| e.to_string())?;
            let mut next = text.replace(
                "<key>StartInterval</key>",
                "<key>UHDisabledStartInterval</key>",
            );
            next = match replace_plist_value(&next, "StartCalendarInterval", &cal) {
                Some(t) => t,
                None => {
                    let at = next
                        .rfind("</dict>")
                        .ok_or("plist has no closing </dict>")?;
                    format!(
                        "{}\t<key>StartCalendarInterval</key>\n{}{}",
                        &next[..at],
                        cal,
                        &next[at..]
                    )
                }
            };
            fs::write(&s.plist, next).map_err(|e| e.to_string())?;
            (PathBuf::from(&s.plist), s.loaded || s.installed)
        }
        None => {
            let (argv, _) = run_argv(b)?;
            let label = format!("com.uh.build.{}", b.id);
            let cmd = shell_join(&argv);
            let log = runs_dir(&dest).join("scheduled.log");
            let _ = fs::create_dir_all(runs_dir(&dest));
            let text = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n\t<key>Label</key>\n\t<string>{label}</string>\n\t<key>ProgramArguments</key>\n\t<array>\n\t\t<string>/bin/sh</string>\n\t\t<string>-c</string>\n\t\t<string>{}</string>\n\t</array>\n\t<key>WorkingDirectory</key>\n\t<string>{}</string>\n\t<key>EnvironmentVariables</key>\n\t<dict>\n\t\t<key>PATH</key>\n\t\t<string>{}</string>\n\t</dict>\n\t<key>StandardOutPath</key>\n\t<string>{}</string>\n\t<key>StandardErrorPath</key>\n\t<string>{}</string>\n\t<key>StartCalendarInterval</key>\n{cal}</dict>\n</plist>\n",
                xml_escape(&cmd),
                xml_escape(&b.dest),
                xml_escape(&run_env_path()),
                xml_escape(&log.to_string_lossy()),
                xml_escape(&log.to_string_lossy()),
            );
            let dir = dest.join("launchd");
            fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let p = dir.join(format!("{label}.plist"));
            fs::write(&p, text).map_err(|e| e.to_string())?;
            (p, false)
        }
    };
    let parsed = fs::read_to_string(&path)
        .ok()
        .and_then(|t| parse_plist(&t))
        .ok_or("could not read the schedule back")?;
    if was_on {
        schedule_on(b)?;
        return Ok(format!("Schedule saved and reloaded: {}", parsed.when));
    }
    Ok(format!(
        "Schedule saved: {} (turn it on to start)",
        parsed.when
    ))
}

pub fn schedule_off(b: &Build) -> Result<String, String> {
    let s = detect_schedule(Path::new(&b.dest)).ok_or("this build has no .plist schedule file")?;
    if !valid_label(&s.label) {
        return Err("plist Label looks invalid".into());
    }
    if cfg!(target_os = "macos") {
        let _ = Command::new("launchctl")
            .args(["bootout", &format!("gui/{}/{}", uid(), s.label)])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    if let Some(dir) = launch_agents_dir() {
        let target = dir.join(format!("{}.plist", s.label));
        if target.exists() {
            fs::remove_file(&target).map_err(|e| format!("remove {}: {e}", target.display()))?;
        }
    }
    Ok(format!("Schedule off: {}", s.label))
}

// ------------------------------------------------------------------ runs

pub fn runs_dir(dest: &Path) -> PathBuf {
    dest.join(".harness").join("runs")
}

fn process_stat_alive(stat: &str) -> bool {
    let s = stat.trim();
    // Zombies (`Z`, `Z+`) still answer `kill -0` but have already exited;
    // treating them as alive leaves a Run now permanently stuck.
    !s.is_empty() && !s.starts_with('Z')
}

fn pid_alive(pid: u32) -> bool {
    let ok = Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        return false;
    }
    let out = Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output();
    match out {
        Ok(o) => process_stat_alive(&String::from_utf8_lossy(&o.stdout)),
        Err(_) => true,
    }
}

pub fn list_runs(dest: &Path, limit: usize) -> Vec<Value> {
    let Ok(rd) = fs::read_dir(runs_dir(dest)) else {
        return Vec::new();
    };
    let mut metas: Vec<Value> = rd
        .flatten()
        .filter(|e| e.path().extension().map(|x| x == "json").unwrap_or(false))
        .filter_map(|e| fs::read_to_string(e.path()).ok())
        .filter_map(|t| serde_json::from_str::<Value>(&t).ok())
        .collect();
    for m in metas.iter_mut() {
        if m["status"] == "running" {
            let alive = m["pid"]
                .as_u64()
                .map(|p| pid_alive(p as u32))
                .unwrap_or(false);
            if !alive {
                m["status"] = json!("stopped");
            }
        }
    }
    metas.sort_by(|a, b| {
        b["id"]
            .as_str()
            .unwrap_or("")
            .cmp(a["id"].as_str().unwrap_or(""))
    });
    metas.truncate(limit);
    metas
}

pub fn run_log(dest: &Path, run_id: &str) -> Result<String, String> {
    if !run_id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("bad run id".into());
    }
    let t = fs::read_to_string(runs_dir(dest).join(format!("{run_id}.log")))
        .map_err(|_| "no log for that run".to_string())?;
    Ok(tail(&t, 20_000))
}

fn tail(t: &str, max: usize) -> String {
    let n = t.chars().count();
    if n <= max {
        t.to_string()
    } else {
        format!("…{}", t.chars().skip(n - max).collect::<String>())
    }
}

pub fn run_env_path() -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Ok(h) = std::env::var("HOME") {
        parts.push(format!("{h}/.local/bin"));
        parts.push(format!("{h}/.cargo/bin"));
    }
    parts.extend(
        ["/opt/homebrew/bin", "/usr/local/bin"]
            .iter()
            .map(|s| s.to_string()),
    );
    if let Ok(p) = std::env::var("PATH") {
        parts.push(p);
    }
    parts.join(":")
}

/// Start `argv` in the project in the background; returns the run id.
/// Output goes to `.harness/runs/<id>.log`, status to `<id>.json`.
pub fn spawn_run(dest: &Path, kind: &str, argv: &[String], label: &str) -> Result<String, String> {
    spawn_run_inner(dest, kind, argv, label, None)
}

/// Like [`spawn_run`], but executes inside `sandbox` (used for self-improve
/// verification so unreviewed build/test code cannot read credentials or HOME).
pub fn spawn_run_sandboxed(
    dest: &Path,
    kind: &str,
    argv: &[String],
    label: &str,
    sandbox: &ResolvedSandbox,
) -> Result<String, String> {
    spawn_run_inner(dest, kind, argv, label, Some(sandbox))
}

fn spawn_run_inner(
    dest: &Path,
    kind: &str,
    argv: &[String],
    label: &str,
    sandbox: Option<&ResolvedSandbox>,
) -> Result<String, String> {
    if argv.is_empty() {
        return Err("nothing to run".into());
    }
    let dir = runs_dir(dest);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let id = format!("{}-{kind}", unix_millis());
    let log_path = dir.join(format!("{id}.log"));
    let meta_path = dir.join(format!("{id}.json"));
    let log = fs::File::create(&log_path).map_err(|e| e.to_string())?;
    let err = log.try_clone().map_err(|e| e.to_string())?;

    let sandboxed = sandbox.filter(|s| s.backend != SandboxMode::None);
    let mut scratch_cleanup: Option<PathBuf> = None;
    let mut cmd = if let Some(sb) = sandboxed {
        let root = fs::canonicalize(dest).unwrap_or_else(|_| dest.to_path_buf());
        let scratch = std::env::temp_dir().join(format!(
            "uh-run-{}-{}",
            std::process::id(),
            crate::util::unix_millis()
        ));
        fs::create_dir_all(&scratch)
            .map_err(|e| format!("create sandbox scratch {}: {e}", scratch.display()))?;
        let scratch = fs::canonicalize(&scratch).unwrap_or(scratch);
        scratch_cleanup = Some(scratch.clone());
        let shell_cmd = shell_join(argv);
        let mut env_pairs: Vec<(String, String)> = Vec::new();
        if let Some(real_home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
            env_pairs = crate::sandbox::child_toolchain_env(&PathBuf::from(real_home));
        }
        let (program, args, extra_env) =
            match sb.wrap_command(&root, &shell_cmd, false, &env_pairs, Some(&scratch)) {
                Ok(v) => v,
                Err(e) => {
                    let _ = fs::remove_dir_all(&scratch);
                    return Err(e);
                }
            };
        let mut c = Command::new(program);
        c.args(args);
        for (k, v) in extra_env {
            c.env(k, v);
        }
        c
    } else {
        let mut c = Command::new(&argv[0]);
        c.args(&argv[1..]);
        c
    };
    cmd.current_dir(dest)
        .env("PATH", run_env_path())
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(err);
    // Never hand the dashboard's session secrets or provider credentials to
    // built programs or self-verify commands.
    crate::exec::strip_secret_env(&mut cmd);
    for (k, _) in std::env::vars() {
        if k.starts_with("UH_DASHBOARD") {
            cmd.env_remove(k);
        }
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            if let Some(dir) = scratch_cleanup.take() {
                let _ = fs::remove_dir_all(&dir);
            }
            return Err(format!("could not start `{}`: {e}", argv[0]));
        }
    };
    let m = json!({"id": id, "kind": kind, "label": label, "command": argv.join(" "),
        "status": "running", "pid": child.id(), "exit_code": Value::Null,
        "started_at": utc_now_iso(), "finished_at": ""});
    let _ = write_atomic(&meta_path, m.to_string().as_bytes());
    let meta_path2 = meta_path.clone();
    let log_path2 = log_path.clone();
    let id2 = id.clone();
    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(RUN_TIMEOUT_SECS);
        let (status, code) = loop {
            match child.try_wait() {
                Ok(Some(s)) => break (if s.success() { "ok" } else { "failed" }, s.code()),
                Ok(None) if Instant::now() > deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break ("timeout", None);
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(300)),
                Err(_) => break ("failed", None),
            }
        };
        if let Some(dir) = scratch_cleanup {
            let _ = fs::remove_dir_all(&dir);
        }
        // A clean exit that only printed "dry run" did not do the job.
        let status = if status == "ok" && log_says_dry_run(&log_path2) {
            "dry-run"
        } else {
            status
        };
        let mut m2 = m.clone();
        m2["status"] = json!(status);
        m2["exit_code"] = json!(code);
        m2["finished_at"] = json!(utc_now_iso());
        m2["id"] = json!(id2);
        let _ = write_atomic(&meta_path2, m2.to_string().as_bytes());
    });
    Ok(id)
}

/// Poll a background run until it leaves `running`/`unknown` (or timeout).
/// Reads the raw run metadata, not `list_runs`' dead-pid fallback: the monitor
/// thread writes the final status right after the child exits, and a fast poll
/// can briefly observe the child dead while the file still says `running`.
pub fn wait_run(dest: &Path, run_id: &str, timeout: std::time::Duration) -> String {
    let deadline = Instant::now() + timeout;
    let meta_path = runs_dir(dest).join(format!("{run_id}.json"));
    loop {
        let status = fs::read_to_string(&meta_path)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|m| m["status"].as_str().map(str::to_string))
            .unwrap_or_else(|| "unknown".to_string());
        if status != "running" && status != "unknown" {
            return status;
        }
        if Instant::now() >= deadline {
            return status;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn log_says_dry_run(log: &Path) -> bool {
    let t = fs::read_to_string(log)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let tail: String = t
        .chars()
        .rev()
        .take(4000)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    tail.contains("dry-run") || tail.contains("dry run") || tail.contains("(dry_run)")
}

fn run_argv(b: &Build) -> Result<(Vec<String>, Option<Runner>), String> {
    let dest = PathBuf::from(&b.dest);
    if !b.run_command.trim().is_empty() {
        return Ok((
            vec!["/bin/sh".into(), "-c".into(), b.run_command.clone()],
            None,
        ));
    }
    let r = detect_runner(&dest).ok_or(
        "UH could not tell how to run this build; set a run command for it on the Builds page",
    )?;
    Ok((r.run.clone(), Some(r)))
}

/// Build (if the project has a build step).
pub fn start_build(b: &Build) -> Result<String, String> {
    let dest = PathBuf::from(&b.dest);
    let r = detect_runner(&dest).ok_or("no build step detected for this project")?;
    let argv = r.build.ok_or("this project has no build step")?;
    spawn_run(&dest, "build", &argv, "Build")
}

/// Run now; builds first (in the same log) when the artifact is missing.
pub fn start_run(b: &Build) -> Result<String, String> {
    let dest = PathBuf::from(&b.dest);
    let (argv, runner) = run_argv(b)?;
    let needs_build = runner
        .as_ref()
        .and_then(|r| r.artifact.as_ref().map(|a| !dest.join(a).exists()))
        .unwrap_or(false);
    if needs_build {
        let build = runner.and_then(|r| r.build).unwrap_or_default();
        let script = format!("{} && exec {}", shell_join(&build), shell_join(&argv));
        return spawn_run(
            &dest,
            "run",
            &["/bin/sh".into(), "-c".into(), script],
            "Build + run now",
        );
    }
    spawn_run(&dest, "run", &argv, "Run now")
}

fn shell_join(argv: &[String]) -> String {
    argv.iter()
        .map(|a| {
            if a.chars()
                .all(|c| c.is_ascii_alphanumeric() || "/._-=:".contains(c))
            {
                a.clone()
            } else {
                format!("'{}'", a.replace('\'', "'\\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Turn off the schedule, move the project to the Trash (recoverable) and
/// drop it from the list.
pub fn delete_at(home: &Path, id: &str, move_to_trash: bool) -> Result<String, String> {
    let b = get_at(home, id)?;
    let dest = PathBuf::from(&b.dest);
    if move_to_trash && dest.exists() {
        if detect_schedule(&dest)
            .map(|s| s.installed || s.loaded)
            .unwrap_or(false)
        {
            let _ = schedule_off(&b);
        }
        let trash = std::env::var("HOME")
            .map(|h| PathBuf::from(h).join(".Trash"))
            .map_err(|_| "HOME is not set".to_string())?;
        fs::create_dir_all(&trash).map_err(|e| e.to_string())?;
        let mut target = trash.join(dest.file_name().unwrap_or_default());
        if target.exists() {
            target = trash.join(format!(
                "{}-{}",
                dest.file_name().unwrap_or_default().to_string_lossy(),
                unix_millis()
            ));
        }
        fs::rename(&dest, &target).map_err(|e| format!("move to Trash failed: {e}"))?;
        forget_at(home, id)?;
        return Ok(format!(
            "Moved {} to the Trash ({}).",
            b.name,
            target.display()
        ));
    }
    forget_at(home, id)?;
    Ok(format!("Removed {} from the list (files kept).", b.name))
}

pub fn open_folder(b: &Build) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(&b.dest)
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    #[cfg(not(target_os = "macos"))]
    let _ = b;
    Ok(())
}

/// Dashboard view of one build: what it is, how it runs, its schedule,
/// recent runs and the last scheduled output.
pub fn view(b: &Build) -> Value {
    let dest = PathBuf::from(&b.dest);
    let exists = dest.is_dir();
    let readme = if exists {
        readme_text(&dest)
    } else {
        String::new()
    };
    let runner = if exists { detect_runner(&dest) } else { None };
    let schedule = if exists { detect_schedule(&dest) } else { None };
    let sched_out = schedule
        .as_ref()
        .map(|s| {
            let mut t = String::new();
            for p in [&s.stdout_path, &s.stderr_path] {
                if !p.is_empty() {
                    if let Ok(x) = fs::read_to_string(p) {
                        t.push_str(&x);
                    }
                }
            }
            tail(&t, 3000)
        })
        .unwrap_or_default();
    let git_tasks = if exists {
        merged_task_titles(&dest)
    } else {
        Vec::new()
    };
    let mut brief = if b.summary.trim().is_empty() {
        readme_blurb(&readme)
    } else {
        b.summary.clone()
    };
    if brief.trim().is_empty() && !git_tasks.is_empty() {
        brief = format!("Built tasks: {}", git_tasks.join(", "));
    }
    let codemap = if exists {
        crate::codemap::status_at(&crate::util::harness_home(), &dest)
    } else {
        json!({"enabled": false, "indexed": false})
    };
    let empty = exists && git_tasks.is_empty() && b.tasks.is_empty() && readme.is_empty();
    let usable = !b.run_command.is_empty() || runner.is_some() || schedule.is_some();
    json!({
        "id": b.id, "name": b.name, "dest": b.dest, "exists": exists,
        "empty": empty, "usable": usable,
        "is_self": crate::self_improve::is_self_dir(&dest),
        "summary": brief, "goal": b.goal, "stack": b.stack, "status": b.status,
        "codemap": codemap,
        "created_at": b.created_at, "finished_at": b.finished_at, "tasks": b.tasks,
        "history": b.history, "run_command": b.run_command,
        "runner": runner,
        "run_display": if !b.run_command.is_empty() { b.run_command.clone() }
            else { runner.as_ref().map(|r| shell_join(&r.run)).unwrap_or_default() },
        "schedule": schedule,
        "scheduled_output": sched_out,
        "runs": if exists { list_runs(&dest, 8) } else { Vec::new() },
        "readme": truncate_chars(&readme, 20_000),
    })
}

/// Titles of the Constructor tasks merged into a project, oldest first
/// (from commit subjects "uh task <id>: Task: <title>").
fn merged_task_titles(dest: &Path) -> Vec<String> {
    let out = crate::tasks::git(dest, &["log", "--format=%s", "--reverse", "-n", "200"])
        .unwrap_or_default();
    let mut titles: Vec<String> = Vec::new();
    for l in out.lines() {
        if l.starts_with("Merge ") {
            continue;
        }
        if let Some((_, t)) = l.split_once(": Task: ") {
            let t = t.trim().to_string();
            if !t.is_empty() && !titles.contains(&t) {
                titles.push(t);
            }
        }
    }
    titles.truncate(8);
    titles
}

pub fn list_view() -> Value {
    let home = harness_home();
    if let Some(dir) = default_constructs_dir() {
        backfill_at(&home, &dir);
    }
    let mut builds = load_at(&home);
    builds.sort_by(|a, b| b.finished_at.cmp(&a.finished_at));
    let mut views: Vec<Value> = builds.iter().map(view).collect();
    // Scheduled, then runnable, then the rest; newest first within each.
    let rank = |v: &Value| -> u8 {
        if v["schedule"].is_object() {
            0
        } else if v["usable"] == true {
            1
        } else {
            2
        }
    };
    views.sort_by_key(rank);
    json!({"builds": views})
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
	<key>Label</key>
	<string>com.uh.colombian-suno-daily</string>
	<key>ProgramArguments</key>
	<array>
		<string>/Users/me/uh-constructs/bot/target/release/colombian-suno-daily</string>
	</array>
	<key>StandardOutPath</key><string>/tmp/x.out.log</string>
	<key>StartCalendarInterval</key>
	<dict>
		<key>Hour</key>
		<integer>9</integer>
		<key>Minute</key>
		<integer>0</integer>
	</dict>
</dict></plist>"#;

    #[test]
    fn zombie_process_stat_is_not_alive() {
        assert!(process_stat_alive("S+"));
        assert!(process_stat_alive("R"));
        assert!(!process_stat_alive("Z"));
        assert!(!process_stat_alive("Z+"));
        assert!(!process_stat_alive("  "));
    }

    #[test]
    fn schedule_editor_round_trips_every_frequency() {
        for (freq, want) in [
            ("daily", "Every day at 6:30 PM"),
            ("every2", "Every 2 days at 6:30 PM"),
            ("every3", "Every 3 days at 6:30 PM"),
            ("weekly", "Every Friday at 6:30 PM"),
            ("monthly", "Monthly on day 15 at 6:30 PM"),
        ] {
            let spec = ScheduleSpec {
                freq: freq.into(),
                hour: 18,
                minute: 30,
                weekday: 5,
                day: 15,
            };
            let text =
                replace_plist_value(PLIST, "StartCalendarInterval", &spec.calendar_xml()).unwrap();
            let s = parse_plist(&text).unwrap();
            assert_eq!(s.when, want, "{freq}");
            assert_eq!(s.spec.as_ref().unwrap().freq, freq);
            assert_eq!(s.label, "com.uh.colombian-suno-daily", "rest of plist kept");
        }
        assert!(
            ScheduleSpec {
                freq: "hourly".into(),
                ..Default::default()
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn set_schedule_writes_a_plist_when_there_is_none() {
        let tmp = tempfile::tempdir().unwrap();
        let b = Build {
            id: "demo".into(),
            name: "demo".into(),
            dest: tmp.path().to_string_lossy().to_string(),
            run_command: "echo hi".into(),
            ..Default::default()
        };
        let spec = ScheduleSpec {
            freq: "weekly".into(),
            hour: 7,
            minute: 5,
            weekday: 1,
            day: 1,
        };
        let msg = set_schedule(&b, &spec).unwrap();
        assert!(msg.contains("Every Monday at 7:05 AM"), "{msg}");
        let s = detect_schedule(tmp.path()).unwrap();
        assert_eq!(s.label, "com.uh.build.demo");
        assert_eq!(s.program[0], "/bin/sh");
        assert_eq!(s.working_dir, b.dest);
    }

    #[test]
    fn finds_schedule_in_launchd_subfolder() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("launchd")).unwrap();
        fs::write(tmp.path().join("launchd/com.x.plist"), PLIST).unwrap();
        let s = detect_schedule(tmp.path()).unwrap();
        assert_eq!(s.when, "Every day at 9:00 AM");
        assert!(s.plist.ends_with("launchd/com.x.plist"));
    }

    #[test]
    fn parses_launchd_plist() {
        let s = parse_plist(PLIST).unwrap();
        assert_eq!(s.label, "com.uh.colombian-suno-daily");
        assert_eq!(s.when, "Every day at 9:00 AM");
        assert_eq!(s.program.len(), 1);
        assert!(s.program[0].ends_with("colombian-suno-daily"));
        assert_eq!(s.stdout_path, "/tmp/x.out.log");
        let weekly = PLIST.replace(
            "<key>Hour</key>",
            "<key>Weekday</key><integer>1</integer><key>Hour</key>",
        );
        assert_eq!(
            parse_plist(&weekly).unwrap().when,
            "Every Monday at 9:00 AM"
        );
        let interval = r#"<dict><key>Label</key><string>a.b</string><key>StartInterval</key><integer>1800</integer></dict>"#;
        assert_eq!(parse_plist(interval).unwrap().when, "Every 30 minute(s)");
    }

    #[test]
    fn detects_rust_runner_and_readme_blurb() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        fs::write(
            d.join("Cargo.toml"),
            "[package]\nname = \"colombian-suno-daily\"\nversion = \"0.1.0\"\n\n[dependencies]\nserde_json = \"1\"\n",
        )
        .unwrap();
        let r = detect_runner(d).unwrap();
        assert_eq!(r.kind, "rust");
        assert!(r.run[0].ends_with("target/release/colombian-suno-daily"));
        assert_eq!(
            readme_blurb(
                "# Bot\n\n![badge](x)\n\nMakes a Colombian love song\nevery day.\n\n## Run"
            ),
            "Makes a Colombian love song every day."
        );
    }

    #[test]
    fn record_backfill_run_and_delete() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let constructs = tmp.path().join("uh-constructs");
        let proj = constructs.join("demo-bot");
        fs::create_dir_all(&proj).unwrap();
        let g = |args: &[&str]| crate::tasks::git(&proj, args).unwrap();
        g(&["init", "-q"]);
        fs::write(proj.join("README.md"), "# Demo\n\nSays hello.\n").unwrap();
        g(&["add", "-A"]);
        g(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            UH_INIT_COMMIT,
        ]);
        assert!(is_uh_build(&proj));
        fs::write(proj.join("a.txt"), "x").unwrap();
        g(&["add", "-A"]);
        g(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "uh task t-1-2: Task: Make the thing",
        ]);
        assert_eq!(
            merged_task_titles(&proj),
            vec!["Make the thing".to_string()]
        );
        assert_eq!(backfill_at(&home, &constructs), 1);
        assert_eq!(backfill_at(&home, &constructs), 0, "no duplicates");
        let b = load_at(&home).remove(0);
        assert_eq!(b.summary, "Says hello.");
        assert!(is_registered(&home, &proj));

        // Constructor update of the same folder keeps one entry.
        let b2 = record_at(
            &home,
            &proj,
            "demo-bot",
            "s",
            "add a flag",
            &[],
            &["t".into()],
            "done",
            "j2",
        )
        .unwrap();
        assert_eq!(b2.id, b.id);
        assert_eq!(load_at(&home).len(), 1);

        set_run_command_at(&home, &b.id, "echo hola-from-run").unwrap();
        let b = get_at(&home, &b.id).unwrap();
        let id = start_run(&b).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let runs = list_runs(&proj, 5);
            if runs.first().is_some_and(|r| r["status"] == "ok") {
                break;
            }
            assert!(Instant::now() < deadline, "{runs:?}");
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(run_log(&proj, &id).unwrap().contains("hola-from-run"));
        assert!(run_log(&proj, "../x").is_err());

        delete_at(&home, &b.id, false).unwrap();
        assert!(load_at(&home).is_empty());
        assert!(proj.exists(), "remove-from-list keeps files");
    }
}
