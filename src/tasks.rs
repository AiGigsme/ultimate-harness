//! Durable project campaign/task board + isolated git worktree helpers.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::config::HarnessPaths;
use crate::util::{truncate_chars, unix_millis, utc_now_iso};

static TASK_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Task {
    pub id: String,
    pub title: String,
    pub status: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub note: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub worktree: String,
    #[serde(default)]
    pub branch: String,
    #[serde(default)]
    pub parent_session: String,
    #[serde(default)]
    pub session: String,
    #[serde(default)]
    pub result: String,
}

fn board_path(paths: &HarnessPaths) -> PathBuf {
    paths.dir.join("tasks.jsonl")
}

fn append_task(paths: &HarnessPaths, task: &Task) -> Result<(), String> {
    fs::create_dir_all(&paths.dir).map_err(|e| format!("create {}: {e}", paths.dir.display()))?;
    let line =
        serde_json::to_string(&json!({"op": "upsert", "task": task})).map_err(|e| e.to_string())?;
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(board_path(paths))
        .map_err(|e| format!("open task board: {e}"))?;
    writeln!(f, "{line}").map_err(|e| format!("write task board: {e}"))
}

pub fn load_tasks(paths: &HarnessPaths) -> Vec<Task> {
    let text = fs::read_to_string(board_path(paths)).unwrap_or_default();
    let mut tasks: Vec<Task> = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(t) = v.get("task") else { continue };
        let Ok(task) = serde_json::from_value::<Task>(t.clone()) else {
            continue;
        };
        if let Some(existing) = tasks.iter_mut().find(|x| x.id == task.id) {
            *existing = task;
        } else {
            tasks.push(task);
        }
    }
    tasks
}

pub fn find_task(paths: &HarnessPaths, id: &str) -> Option<Task> {
    load_tasks(paths).into_iter().find(|t| t.id == id)
}

pub fn add_task(
    paths: &HarnessPaths,
    title: &str,
    role: &str,
    parent_session: &str,
) -> Result<Task, String> {
    let title = title.trim();
    if title.is_empty() {
        return Err("task title must not be empty".to_string());
    }
    let n = TASK_COUNTER.fetch_add(1, Ordering::Relaxed);
    let id = format!("t-{}-{}-{n}", unix_millis(), std::process::id());
    let now = utc_now_iso();
    let task = Task {
        id,
        title: truncate_chars(title, 160).replace('\n', " "),
        status: "pending".to_string(),
        role: role.trim().to_ascii_lowercase(),
        note: String::new(),
        created_at: now.clone(),
        updated_at: now,
        parent_session: parent_session.to_string(),
        ..Default::default()
    };
    append_task(paths, &task)?;
    Ok(task)
}

pub fn set_task_status(paths: &HarnessPaths, id: &str, status: &str) -> Result<Task, String> {
    if ![
        "pending",
        "in_progress",
        "done",
        "blocked",
        "failed",
        "merged",
    ]
    .contains(&status)
    {
        return Err(format!(
            "invalid task status `{status}` (use pending, in_progress, done, blocked, failed, merged)"
        ));
    }
    let mut task = find_task(paths, id).ok_or_else(|| format!("task not found: {id}"))?;
    task.status = status.to_string();
    task.updated_at = utc_now_iso();
    append_task(paths, &task)?;
    Ok(task)
}

/// Apply a partial update and append a new snapshot event.
#[allow(clippy::too_many_arguments)]
pub fn update_task(
    paths: &HarnessPaths,
    id: &str,
    status: Option<&str>,
    role: Option<&str>,
    note: Option<&str>,
    worktree: Option<&str>,
    branch: Option<&str>,
    session: Option<&str>,
    result: Option<&str>,
) -> Result<Task, String> {
    let mut task = find_task(paths, id).ok_or_else(|| format!("task not found: {id}"))?;
    if let Some(s) = status {
        if ![
            "pending",
            "in_progress",
            "done",
            "blocked",
            "failed",
            "merged",
        ]
        .contains(&s)
        {
            return Err(format!("invalid task status `{s}`"));
        }
        task.status = s.to_string();
    }
    if let Some(r) = role {
        task.role = r.trim().to_ascii_lowercase();
    }
    if let Some(n) = note {
        task.note = n.to_string();
    }
    if let Some(w) = worktree {
        task.worktree = w.to_string();
    }
    if let Some(b) = branch {
        task.branch = b.to_string();
    }
    if let Some(s) = session {
        task.session = s.to_string();
    }
    if let Some(r) = result {
        task.result = truncate_chars(r, 4000);
    }
    task.updated_at = utc_now_iso();
    append_task(paths, &task)?;
    Ok(task)
}

// ---------------------------------------------------------------------------
// Git worktrees
// ---------------------------------------------------------------------------

pub fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "core.fsmonitor=false"])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_PAGER", "cat")
        .output()
        .map_err(|e| format!("git unavailable: {e}"))?;
    if !out.status.success() {
        let msg = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        return Err(format!("git {} failed: {}", args.join(" "), msg.trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub fn is_git_repo(root: &Path) -> bool {
    git(root, &["rev-parse", "--is-inside-work-tree"])
        .map(|s| s.trim() == "true")
        .unwrap_or(false)
}

pub fn create_worktree(
    root: &Path,
    paths: &HarnessPaths,
    task_id: &str,
) -> Result<(PathBuf, String), String> {
    if !is_git_repo(root) {
        return Err("delegate requires a git repository workspace".to_string());
    }
    let dir = paths.dir.join("worktrees");
    fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let wt = dir.join(task_id);
    if wt.exists() {
        return Err(format!("worktree path already exists: {}", wt.display()));
    }
    let branch = format!("uh/{task_id}");
    git(
        root,
        &[
            "worktree",
            "add",
            "-b",
            &branch,
            &wt.to_string_lossy(),
            "HEAD",
        ],
    )?;
    Ok((wt, branch))
}

/// List changed/untracked paths in a worktree, excluding `.harness` runtime files.
pub fn worktree_changed_files(worktree: &Path) -> Vec<String> {
    let out = git(
        worktree,
        &["status", "--porcelain", "--untracked-files=all"],
    )
    .unwrap_or_default();
    let mut files = Vec::new();
    for line in out.lines() {
        let path = line.get(3..).unwrap_or("").trim().trim_matches('"');
        if path.is_empty()
            || path == ".harness"
            || path.starts_with(".harness/")
            || path == "HARNESS.md"
            || path == "AGENTS.md"
        {
            continue;
        }
        files.push(path.to_string());
    }
    files.sort();
    files.dedup();
    files
}

/// Commit all child workspace changes excluding `.harness`. Returns true when a
/// commit was created, false when there was nothing to commit.
pub fn commit_worktree(worktree: &Path, message: &str) -> Result<bool, String> {
    let _ = git(
        worktree,
        &[
            "add",
            "-A",
            "--",
            ".",
            ":(exclude).harness",
            ":(exclude)HARNESS.md",
            ":(exclude)AGENTS.md",
        ],
    );
    let staged = git(worktree, &["diff", "--cached", "--name-only"]).unwrap_or_default();
    if staged.trim().is_empty() {
        return Ok(false);
    }
    git(worktree, &["commit", "-m", message])?;
    Ok(true)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MergeOutcome {
    pub task: Task,
    pub merged_branch: String,
    pub cleaned_worktree: bool,
}

/// Parent review/merge gate: merge a completed task's branch into the parent
/// workspace. Refuses dirty (non-.harness) working trees, aborts on conflicts
/// leaving the parent intact, and cleans up only after a successful merge.
pub fn merge_task(root: &Path, paths: &HarnessPaths, id: &str) -> Result<MergeOutcome, String> {
    let task = find_task(paths, id).ok_or_else(|| format!("task not found: {id}"))?;
    if task.status != "done" {
        return Err(format!(
            "task {id} is `{}`; only completed (`done`) tasks can be merged (review evidence first)",
            task.status
        ));
    }
    if task.worktree.is_empty() || task.branch.is_empty() {
        return Err(format!("task {id} has no worktree/branch recorded"));
    }
    let wt = PathBuf::from(&task.worktree);
    if !wt.is_dir() {
        return Err(format!("task {id} worktree is missing: {}", wt.display()));
    }
    if !is_git_repo(root) {
        return Err("merge requires a git repository workspace".to_string());
    }
    let dirty = git(
        root,
        &[
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--",
            ".",
            ":(exclude).harness",
        ],
    )
    .unwrap_or_default();
    if !dirty.trim().is_empty() {
        return Err(format!(
            "parent working tree has uncommitted changes outside .harness; commit or stash before merging:\n{dirty}"
        ));
    }
    let branch = task.branch.clone();
    let message = format!("Merge uh task {}: {}", task.id, task.title);
    if let Err(e) = git(
        root,
        &["merge", "--no-ff", "--no-edit", "-m", &message, &branch],
    ) {
        // Best-effort abort to restore the parent exactly; keep worktree/branch for review.
        let _ = git(root, &["merge", "--abort"]);
        let note = format!(
            "merge conflict; parent workspace restored (merge aborted); worktree/branch retained for review: {e}"
        );
        let _ = update_task(paths, id, None, None, Some(&note), None, None, None, None);
        return Err(format!(
            "merge conflict for task {id}; parent workspace left intact (merge aborted). Worktree {} and branch {branch} kept for review. Details: {e}",
            wt.display()
        ));
    }
    let mut cleaned = false;
    let _ = git(root, &["worktree", "remove", &wt.to_string_lossy()]);
    if wt.exists() {
        let _ = git(
            root,
            &["worktree", "remove", "--force", &wt.to_string_lossy()],
        );
    }
    if !wt.exists() {
        cleaned = true;
    }
    let _ = git(root, &["branch", "-d", &branch]);
    let note = format!(
        "merged into parent branch; worktree cleanup {}",
        if cleaned {
            "ok"
        } else {
            "needs manual cleanup"
        }
    );
    let updated = update_task(
        paths,
        id,
        Some("merged"),
        None,
        Some(&note),
        None,
        None,
        None,
        None,
    )?;
    Ok(MergeOutcome {
        task: updated,
        merged_branch: branch,
        cleaned_worktree: cleaned,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::canonical_dir;

    fn repo() -> (tempfile::TempDir, PathBuf, HarnessPaths) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let root = canonical_dir(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]).unwrap();
        git(&root, &["config", "user.name", "Test"]).unwrap();
        git(&root, &["config", "user.email", "test@example.invalid"]).unwrap();
        fs::write(root.join("base.txt"), "base\n").unwrap();
        git(&root, &["add", "base.txt"]).unwrap();
        git(&root, &["commit", "-qm", "init"]).unwrap();
        let paths = HarnessPaths::new(&root);
        fs::create_dir_all(&paths.dir).unwrap();
        (tmp, root, paths)
    }

    fn completed_task(
        paths: &HarnessPaths,
        root: &Path,
        title: &str,
        file: &str,
        content: &str,
    ) -> Task {
        let task = add_task(paths, title, "", "parent").unwrap();
        let (wt, branch) = create_worktree(root, paths, &task.id).unwrap();
        fs::write(wt.join(file), content).unwrap();
        commit_worktree(&wt, "task change").unwrap();
        update_task(
            paths,
            &task.id,
            Some("done"),
            None,
            None,
            Some(&wt.to_string_lossy()),
            Some(&branch),
            Some("child-session"),
            Some("done evidence"),
        )
        .unwrap()
    }

    #[test]
    fn parallel_worktrees_merge_cleanly_and_cleanup() {
        let (_tmp, root, paths) = repo();
        let t1 = completed_task(&paths, &root, "task one", "one.txt", "1\n");
        let t2 = completed_task(&paths, &root, "task two", "two.txt", "2\n");
        // Both worktrees coexist and parent is untouched before the merge gate.
        assert!(Path::new(&t1.worktree).is_dir() && Path::new(&t2.worktree).is_dir());
        assert!(!root.join("one.txt").exists() && !root.join("two.txt").exists());
        let m1 = merge_task(&root, &paths, &t1.id).unwrap();
        let m2 = merge_task(&root, &paths, &t2.id).unwrap();
        assert_eq!(m1.task.status, "merged");
        assert_eq!(m2.task.status, "merged");
        assert!(m1.cleaned_worktree && m2.cleaned_worktree);
        assert_eq!(fs::read_to_string(root.join("one.txt")).unwrap(), "1\n");
        assert_eq!(fs::read_to_string(root.join("two.txt")).unwrap(), "2\n");
        assert!(!Path::new(&t1.worktree).exists() && !Path::new(&t2.worktree).exists());
        assert!(worktree_changed_files(&root).is_empty());
    }

    #[test]
    fn merge_conflict_aborts_and_leaves_parent_intact() {
        let (_tmp, root, paths) = repo();
        let t1 = completed_task(&paths, &root, "change base A", "base.txt", "A\n");
        let t2 = completed_task(&paths, &root, "change base B", "base.txt", "B\n");
        merge_task(&root, &paths, &t1.id).unwrap();
        let err = merge_task(&root, &paths, &t2.id).unwrap_err();
        assert!(err.contains("merge conflict"), "{err}");
        assert_eq!(fs::read_to_string(root.join("base.txt")).unwrap(), "A\n");
        assert!(
            Path::new(&t2.worktree).is_dir(),
            "conflict worktree kept for review"
        );
        assert!(
            git(
                &root,
                &["status", "--porcelain", "--", ".", ":(exclude).harness"]
            )
            .unwrap()
            .is_empty()
        );
        let t2_after = find_task(&paths, &t2.id).unwrap();
        assert_eq!(t2_after.status, "done");
        assert!(t2_after.note.contains("conflict"), "{}", t2_after.note);
    }

    #[test]
    fn dirty_parent_or_incomplete_task_is_refused() {
        let (_tmp, root, paths) = repo();
        let t = completed_task(&paths, &root, "task", "x.txt", "x\n");
        fs::write(root.join("dirty.txt"), "dirty\n").unwrap();
        let err = merge_task(&root, &paths, &t.id).unwrap_err();
        assert!(err.contains("uncommitted changes"), "{err}");
        fs::remove_file(root.join("dirty.txt")).unwrap();
        let p = add_task(&paths, "pending task", "", "parent").unwrap();
        let err = merge_task(&root, &paths, &p.id).unwrap_err();
        assert!(err.contains("only completed"), "{err}");
    }
}
