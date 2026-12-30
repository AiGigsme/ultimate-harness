//! Company storage: one locked, atomically-written JSON state file per company
//! plus append-only audit and per-run directories.
//!
//! Kept deliberately dependency-free (serde_json + std) and consistent with
//! UH's user-level state layout (`~/.ultimate-harness/companies/<slug>/`).

use crate::company::model::{CompanyState, seed_state};
use crate::util::{FileLock, harness_home, utc_now_iso, write_atomic};
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct CompanyStore {
    pub home: PathBuf,
}

impl CompanyStore {
    pub fn new(home: impl Into<PathBuf>) -> Self {
        Self { home: home.into() }
    }

    /// Resolve the company home from flags: explicit `--home`, else
    /// `$HARNESS_HOME/companies/<company or "default">`.
    pub fn resolve(home: Option<&str>, company: Option<&str>) -> Self {
        match home {
            Some(h) if !h.trim().is_empty() => Self::new(h.trim()),
            _ => Self::new(
                harness_home()
                    .join("companies")
                    .join(company.unwrap_or("default")),
            ),
        }
    }

    pub fn state_path(&self) -> PathBuf {
        self.home.join("state.json")
    }
    pub fn lock_path(&self) -> PathBuf {
        self.home.join("state.lock")
    }
    pub fn audit_path(&self) -> PathBuf {
        self.home.join("audit.jsonl")
    }
    pub fn runs_dir(&self) -> PathBuf {
        self.home.join("runs")
    }
    pub fn run_dir(&self, run_id: &str) -> PathBuf {
        self.runs_dir().join(run_id)
    }
    /// Held (flock) by the process executing the run for as long as it lives.
    /// The kernel releases it on any exit, including SIGKILL.
    fn owner_lock_path(&self, run_id: &str) -> PathBuf {
        self.run_dir(run_id).join("owner.lock")
    }

    /// Take ownership of a run. Must happen before the run becomes visible in
    /// `state.json`, so other schedulers never see an unowned live run.
    pub fn own_run(&self, run_id: &str) -> Result<FileLock, String> {
        ensure_private_dir(&self.run_dir(run_id))?;
        FileLock::try_acquire(&self.owner_lock_path(run_id))
    }

    /// Whether a live process is still executing this run.
    pub fn run_has_live_owner(&self, run_id: &str) -> bool {
        let path = self.owner_lock_path(run_id);
        path.exists() && FileLock::try_acquire(&path).is_err()
    }

    /// Created by `run cancel`; the worker polls for it and stops.
    pub fn cancel_marker(&self, run_id: &str) -> PathBuf {
        self.run_dir(run_id).join("cancelled")
    }

    pub fn work_dir(&self, key: &str) -> PathBuf {
        self.home.join("work").join(key)
    }

    pub fn is_initialized(&self) -> bool {
        self.state_path().is_file()
    }

    pub fn init(&self, name: &str, task_key: Option<&str>) -> Result<CompanyState, String> {
        if self.is_initialized() {
            return Err(format!(
                "company already initialized at {} (remove {} to start over)",
                self.home.display(),
                self.state_path().display()
            ));
        }
        let name = name.trim();
        let name = if name.is_empty() { "My company" } else { name };
        let slug = crate::company::ids::slugify(name);
        let key = normalize_task_key(task_key, name)?;
        ensure_private_dir(&self.home)?;
        ensure_private_dir(&self.runs_dir())?;
        ensure_private_dir(&self.home.join("work"))?;
        let state = seed_state(name, &slug, &key);
        self.save(&state)?;
        Ok(state)
    }

    pub fn load(&self) -> Result<CompanyState, String> {
        let path = self.state_path();
        let text = fs::read_to_string(&path).map_err(|e| {
            format!(
                "no company at {} ({e}); run `uh company init` first",
                self.home.display()
            )
        })?;
        let mut st: CompanyState = serde_json::from_str(&text)
            .map_err(|e| format!("invalid company state {}: {e}", path.display()))?;
        if st.version == 0 {
            st.version = 1;
        }
        Ok(st)
    }

    pub fn save(&self, state: &CompanyState) -> Result<(), String> {
        ensure_private_dir(&self.home)?;
        let text = serde_json::to_string_pretty(state)
            .map_err(|e| format!("serialize company state: {e}"))?;
        let path = self.state_path();
        write_atomic(&path, format!("{text}\n").as_bytes())?;
        restrict_private(&path);
        Ok(())
    }

    fn acquire_lock(&self) -> Result<FileLock, String> {
        ensure_private_dir(&self.home)?;
        let path = self.lock_path();
        let mut last = String::new();
        for _ in 0..200 {
            match FileLock::try_acquire(&path) {
                Ok(lock) => return Ok(lock),
                Err(e) => {
                    last = e;
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
        Err(format!(
            "company state is locked by another process ({}): {last}",
            path.display()
        ))
    }

    /// Load, mutate under the company lock, save atomically.
    pub fn with_state<F, R>(&self, f: F) -> Result<R, String>
    where
        F: FnOnce(&mut CompanyState) -> Result<R, String>,
    {
        let _lock = self.acquire_lock()?;
        let mut state = self.load()?;
        let result = f(&mut state)?;
        state.company.updated_at = utc_now_iso();
        self.save(&state)?;
        Ok(result)
    }

    pub fn append_audit(&self, entry: &Value) -> Result<(), String> {
        ensure_private_dir(&self.home)?;
        let path = self.audit_path();
        let mut opts = OpenOptions::new();
        opts.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&path)
            .map_err(|e| format!("open audit {}: {e}", path.display()))?;
        writeln!(file, "{}", serde_json::to_string(entry).unwrap_or_default())
            .map_err(|e| format!("write audit {}: {e}", path.display()))?;
        restrict_private(&path);
        Ok(())
    }

    /// Append an event line for a run (`runs/<id>/events.jsonl`, mode 0600).
    pub fn append_run_event(&self, run_id: &str, event: &Value) -> Result<(), String> {
        let dir = self.run_dir(run_id);
        ensure_private_dir(&dir)?;
        let path = dir.join("events.jsonl");
        let mut opts = OpenOptions::new();
        opts.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&path)
            .map_err(|e| format!("open {}: {e}", path.display()))?;
        writeln!(file, "{}", serde_json::to_string(event).unwrap_or_default())
            .map_err(|e| format!("write {}: {e}", path.display()))?;
        restrict_private(&path);
        Ok(())
    }

    pub fn write_private(&self, path: &Path, text: &str) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            ensure_private_dir(parent)?;
        }
        write_atomic(path, text.as_bytes())?;
        restrict_private(path);
        Ok(())
    }

    pub fn summary(&self) -> Result<Value, String> {
        let st = self.load()?;
        let open_tasks = st.tasks.iter().filter(|t| t.status.is_open()).count();
        let active_agents = st
            .agents
            .iter()
            .filter(|a| a.status == crate::company::model::AgentStatus::Active)
            .count();
        let pending_inbox = st
            .inbox
            .iter()
            .filter(|i| i.status == crate::company::model::InteractionStatus::Pending)
            .count();
        let active_runs = st.runs.iter().filter(|r| r.status.is_active()).count();
        let total_cost_cents: f64 = st.cost_events.iter().map(|e| e.billed_cents).sum();
        Ok(json!({
            "home": self.home.to_string_lossy(),
            "company": st.company,
            "counts": {
                "agents": st.agents.len(),
                "active_agents": active_agents,
                "tasks": st.tasks.len(),
                "open_tasks": open_tasks,
                "work_products": st.work_products.len(),
                "documents": st.documents.len(),
                "pending_inbox": pending_inbox,
                "pending_wakes": st.wakes.iter().filter(|w| w.status == crate::company::model::WakeStatus::Pending).count(),
                "active_runs": active_runs,
                "runs": st.runs.len(),
            },
            "cost": {
                "billed_cents": total_cost_cents,
                "events": st.cost_events.len(),
            },
            "budgets": st.budgets,
        }))
    }
}

fn normalize_task_key(task_key: Option<&str>, name: &str) -> Result<String, String> {
    if let Some(raw) = task_key.map(str::trim).filter(|s| !s.is_empty()) {
        let key = raw.to_ascii_uppercase();
        if !(2..=6).contains(&key.len()) || !key.chars().all(|c| c.is_ascii_uppercase()) {
            return Err(format!("task key must be 2-6 ASCII letters (got `{raw}`)"));
        }
        return Ok(key);
    }
    let initials: String = name
        .split_whitespace()
        .filter_map(|w| w.chars().find(|c| c.is_ascii_alphabetic()))
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let key: String = initials.chars().take(6).collect();
    if key.len() >= 2 {
        Ok(key)
    } else {
        Ok("CO".to_string())
    }
}

pub fn ensure_private_dir(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path).map_err(|e| format!("create {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

pub fn restrict_private(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_save_load_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let store = CompanyStore::new(dir.path().join("acme"));
        assert!(!store.is_initialized());
        let st = store.init("Acme Inc", Some("ACME")).unwrap();
        assert_eq!(st.company.task_key, "ACME");
        assert_eq!(st.company.slug, "acme-inc");
        assert!(store.is_initialized());
        let loaded = store.load().unwrap();
        assert_eq!(loaded.company.name, "Acme Inc");
        assert_eq!(loaded.budgets.len(), 1);
        assert_eq!(loaded.work_product_types[0].key, "deliverable");
        assert!(!loaded.skills.is_empty());
        assert!(store.init("Again", None).is_err());
    }

    #[test]
    fn task_key_validation_and_derivation() {
        assert!(normalize_task_key(Some("AB"), "x").is_ok());
        assert!(normalize_task_key(Some("ABCDEFG"), "x").is_err());
        assert_eq!(normalize_task_key(Some("ab"), "x").unwrap(), "AB");
        assert_eq!(normalize_task_key(None, "Acme Rocket Lab").unwrap(), "ARL");
        assert_eq!(normalize_task_key(None, "x").unwrap(), "CO");
    }

    #[test]
    fn with_state_persists_and_is_private() {
        let dir = tempfile::tempdir().unwrap();
        let store = CompanyStore::new(dir.path().join("c"));
        store.init("C", None).unwrap();
        store
            .with_state(|st| {
                st.rules.push(crate::company::model::Rule {
                    id: "rul_1".into(),
                    text: "Be concise".into(),
                    active: true,
                    created_at: utc_now_iso(),
                });
                Ok(())
            })
            .unwrap();
        let loaded = store.load().unwrap();
        assert_eq!(loaded.rules.len(), 1);
        store.append_audit(&json!({"x": 1})).unwrap();
        assert!(store.audit_path().is_file());
    }
}
