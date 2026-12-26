//! Trust ladder (watch → correct → save → let go).
//!
//! Tracks consecutive clean runs per play in `.harness/state/trust_ladder.json`.
//! After `CLEAN_RUNS_TO_PROMOTE` clean runs a play is flagged as ready to schedule
//! or let go; nothing is scheduled automatically and failures reset the streak.
//! Read-only runs never touch this state.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use crate::config::HarnessPaths;
use crate::util::{utc_now_iso, write_atomic};

pub const CLEAN_RUNS_TO_PROMOTE: u32 = 3;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlayLadder {
    #[serde(default)]
    pub runs: u32,
    #[serde(default)]
    pub clean_streak: u32,
    #[serde(default)]
    pub last_status: String,
    #[serde(default)]
    pub last_run: String,
    #[serde(default)]
    pub promoted: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct LadderState {
    #[serde(default)]
    pub plays: BTreeMap<String, PlayLadder>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecordOutcome {
    pub play: String,
    pub runs: u32,
    pub clean_streak: u32,
    pub promotion_ready: bool,
    pub message: String,
}

fn state_path(paths: &HarnessPaths) -> PathBuf {
    paths.state.join("trust_ladder.json")
}

pub fn load(paths: &HarnessPaths) -> LadderState {
    fs::read_to_string(state_path(paths))
        .ok()
        .and_then(|t| serde_json::from_str::<LadderState>(&t).ok())
        .unwrap_or_default()
}

fn save(paths: &HarnessPaths, state: &LadderState) -> Result<(), String> {
    fs::create_dir_all(&paths.state)
        .map_err(|e| format!("create {}: {e}", paths.state.display()))?;
    let text = serde_json::to_string_pretty(state).map_err(|e| e.to_string())?;
    write_atomic(&state_path(paths), format!("{text}\n").as_bytes())
}

/// Record one play run. Success extends the clean streak; failure resets it.
pub fn record_play_run(
    paths: &HarnessPaths,
    name: &str,
    success: bool,
) -> Result<RecordOutcome, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("play name must not be empty".to_string());
    }
    let mut state = load(paths);
    let rec = state.plays.entry(name.to_string()).or_default();
    rec.runs = rec.runs.saturating_add(1);
    rec.last_run = utc_now_iso();
    if success {
        rec.clean_streak = rec.clean_streak.saturating_add(1);
        rec.last_status = "ok".to_string();
    } else {
        rec.clean_streak = 0;
        rec.last_status = "failed".to_string();
        // A failure after "let go" means the trust was premature: ask again
        // once a fresh clean streak is earned.
        rec.promoted = false;
    }
    let promotion_ready = rec.clean_streak >= CLEAN_RUNS_TO_PROMOTE && !rec.promoted;
    let message = if success {
        if promotion_ready {
            format!(
                "Trust ladder: `{name}` has {} clean run(s) in a row — ready to schedule or let go (`uh ladder promote {name}`).",
                rec.clean_streak
            )
        } else {
            format!(
                "Trust ladder: `{name}` clean streak {}/{}.",
                rec.clean_streak.min(CLEAN_RUNS_TO_PROMOTE),
                CLEAN_RUNS_TO_PROMOTE
            )
        }
    } else {
        format!(
            "Trust ladder: `{name}` failed — clean streak reset (run {}).",
            rec.runs
        )
    };
    let out = RecordOutcome {
        play: name.to_string(),
        runs: rec.runs,
        clean_streak: rec.clean_streak,
        promotion_ready,
        message,
    };
    save(paths, &state)?;
    Ok(out)
}

/// Mark a play as accepted for "let go" (user scheduled/unattended it).
pub fn promote(paths: &HarnessPaths, name: &str) -> Result<PlayLadder, String> {
    let mut state = load(paths);
    let rec = {
        let rec = state
            .plays
            .get_mut(name.trim())
            .ok_or_else(|| format!("no ladder record for play `{name}` (run the play first)"))?;
        rec.promoted = true;
        rec.clone()
    };
    save(paths, &state)?;
    Ok(rec)
}

/// Remove tracking for a play. Returns true if an entry existed.
pub fn reset(paths: &HarnessPaths, name: &str) -> Result<bool, String> {
    let mut state = load(paths);
    let removed = state.plays.remove(name.trim()).is_some();
    if removed {
        save(paths, &state)?;
    }
    Ok(removed)
}

/// Plays whose clean streak reached the threshold and that are not yet marked.
pub fn ready(paths: &HarnessPaths) -> Vec<(String, PlayLadder)> {
    let state = load(paths);
    let mut out: Vec<(String, PlayLadder)> = state
        .plays
        .into_iter()
        .filter(|(_, r)| r.clean_streak >= CLEAN_RUNS_TO_PROMOTE && !r.promoted)
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

pub fn render(state: &LadderState) -> String {
    if state.plays.is_empty() {
        return "No play runs tracked yet. Run `uh play run <name>` to start the trust ladder."
            .to_string();
    }
    let mut out = String::new();
    for (name, r) in &state.plays {
        let state_label = if r.promoted {
            "let go (promoted)"
        } else if r.clean_streak >= CLEAN_RUNS_TO_PROMOTE {
            "ready (watch → correct → save → let go)"
        } else {
            "watching"
        };
        out.push_str(&format!(
            "{name}: runs {} · clean streak {}/{} · last {} ({}) · {}\n",
            r.runs,
            r.clean_streak.min(CLEAN_RUNS_TO_PROMOTE),
            CLEAN_RUNS_TO_PROMOTE,
            if r.last_status.is_empty() {
                "?"
            } else {
                r.last_status.as_str()
            },
            r.last_run,
            state_label
        ));
    }
    out.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::init;

    fn paths() -> (tempfile::TempDir, HarnessPaths) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let _ = init::init_workspace(&root).unwrap();
        let paths = HarnessPaths::new(&root);
        (tmp, paths)
    }

    #[test]
    fn streak_promotes_after_three_and_failure_resets() {
        let (_tmp, paths) = paths();
        let r1 = record_play_run(&paths, "verify", true).unwrap();
        assert_eq!(r1.clean_streak, 1);
        assert!(!r1.promotion_ready);
        let r2 = record_play_run(&paths, "verify", true).unwrap();
        assert_eq!(r2.clean_streak, 2);
        assert!(!r2.promotion_ready);
        let r3 = record_play_run(&paths, "verify", true).unwrap();
        assert_eq!(r3.clean_streak, 3);
        assert!(r3.promotion_ready);
        assert!(r3.message.contains("ready to schedule or let go"));
        assert_eq!(ready(&paths).len(), 1);

        // Promotion marks it accepted and removes it from the ready list.
        let promoted = promote(&paths, "verify").unwrap();
        assert!(promoted.promoted);
        assert!(ready(&paths).is_empty());

        // A failure resets the streak and clears promoted.
        let failed = record_play_run(&paths, "verify", false).unwrap();
        assert_eq!(failed.clean_streak, 0);
        assert_eq!(failed.runs, 4);
        assert!(!failed.promotion_ready);
        assert!(!load(&paths).plays["verify"].promoted);
        assert!(ready(&paths).is_empty());

        // Reset removes tracking.
        assert!(reset(&paths, "verify").unwrap());
        assert!(load(&paths).plays.is_empty());
        assert!(promote(&paths, "verify").is_err());
    }

    #[test]
    fn render_shows_watching_and_ready_states() {
        let (_tmp, paths) = paths();
        record_play_run(&paths, "understand", true).unwrap();
        let text = render(&load(&paths));
        assert!(text.contains("understand: runs 1"));
        assert!(text.contains("watching"));
        record_play_run(&paths, "understand", true).unwrap();
        record_play_run(&paths, "understand", true).unwrap();
        assert!(render(&load(&paths)).contains("ready"));
    }
}
