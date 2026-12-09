//! State persisted between runs:
//!
//! - How many consecutive checks each table's row counts have differed. A synced table is
//!   only reported as an error when the mismatch persists, since a single mismatch can be
//!   ordinary replication lag.
//! - The last error counters of each subscription. They are cumulative since the
//!   statistics were reset, so only increases since the previous run are flagged.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::{Deserialize, Serialize};

const STATE_VERSION: u32 = 1;

/// Default state file: `$XDG_STATE_HOME/sdss-db-replication-dashboard/state.json`, falling back
/// to `~/.local/state/...`.
pub fn default_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::home_dir().map(|home| home.join(".local").join("state")))?;
    Some(base.join(env!("CARGO_PKG_NAME")).join("state.json"))
}

/// A row count mismatch seen in one or more consecutive checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mismatch {
    /// Number of consecutive checks in which the exact row counts differed.
    pub checks: u32,
    /// When the mismatch was first seen (RFC 3339).
    pub first_seen: String,
    /// Target minus source rows in the last check.
    pub last_difference: i64,
}

/// Apply and sync error counters of a subscription.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorCounts {
    pub apply: i64,
    pub sync: i64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct State {
    version: u32,
    /// Keyed by `source→target/schema.table`.
    mismatches: BTreeMap<String, Mismatch>,
    /// Last error counters seen, keyed by `source→target/@subscription`.
    #[serde(default)]
    error_counts: BTreeMap<String, ErrorCounts>,
    /// Keys observed in this run, to prune tables that no longer exist.
    #[serde(skip)]
    seen: BTreeSet<String>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            version: STATE_VERSION,
            mismatches: BTreeMap::new(),
            error_counts: BTreeMap::new(),
            seen: BTreeSet::new(),
        }
    }
}

impl State {
    /// Loads the state. A missing file gives an empty state; an unreadable or
    /// incompatible one is logged and also gives an empty state.
    pub fn load(path: &Path) -> Self {
        let contents = match fs::read_to_string(path) {
            Ok(contents) => contents,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                log::debug!(
                    "No state file at {}; starting fresh.",
                    path.display()
                );
                return Self::default();
            }
            Err(err) => {
                log::warn!(
                    "Failed to read state file {}: {err}",
                    path.display()
                );
                return Self::default();
            }
        };
        match serde_json::from_str::<Self>(&contents) {
            Ok(state) if state.version == STATE_VERSION => state,
            Ok(state) => {
                log::warn!(
                    "Ignoring state file {} with version {}.",
                    path.display(),
                    state.version
                );
                Self::default()
            }
            Err(err) => {
                log::warn!(
                    "Ignoring invalid state file {}: {err}",
                    path.display()
                );
                Self::default()
            }
        }
    }

    /// Writes the state atomically, creating the parent directory if needed.
    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            fs::create_dir_all(dir)
                .with_context(|| format!("failed to create {}", dir.display()))?;
        }
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_string_pretty(self)?)
            .with_context(|| format!("failed to write {}", tmp.display()))?;
        fs::rename(&tmp, path).with_context(|| {
            format!(
                "failed to move {} to {}",
                tmp.display(),
                path.display()
            )
        })
    }

    /// Records the outcome of comparing exact row counts for a table and returns the
    /// current mismatch, if any.
    ///
    /// `difference` is `None` when the comparison was not possible (a count failed or
    /// was estimated, or the table is not synced): the previous streak is kept as is,
    /// neither extended nor reset, and is not returned.
    pub fn observe(&mut self, key: &str, difference: Option<i64>, now: &str) -> Option<&Mismatch> {
        self.seen.insert(key.to_owned());
        match difference {
            None => None,
            Some(0) => {
                self.mismatches.remove(key);
                None
            }
            Some(difference) => {
                let mismatch = self
                    .mismatches
                    .entry(key.to_owned())
                    .and_modify(|m| m.checks += 1)
                    .or_insert_with(|| Mismatch {
                        checks: 1,
                        first_seen: now.to_owned(),
                        last_difference: difference,
                    });
                mismatch.last_difference = difference;
                Some(mismatch)
            }
        }
    }

    /// Records a subscription's current error counters and returns how much each has
    /// increased since the previous run.
    ///
    /// The first time a subscription is seen its counters are only recorded, so errors
    /// that predate the dashboard are not flagged. A counter lower than before means the
    /// statistics were reset, and all of its current errors are new.
    pub fn observe_errors(&mut self, key: &str, current: ErrorCounts) -> ErrorCounts {
        self.seen.insert(key.to_owned());
        match self.error_counts.insert(key.to_owned(), current) {
            None => ErrorCounts::default(),
            Some(previous) => {
                let increase = |cur: i64, prev: i64| if cur >= prev { cur - prev } else { cur };
                ErrorCounts {
                    apply: increase(current.apply, previous.apply),
                    sync: increase(current.sync, previous.sync),
                }
            }
        }
    }

    /// Marks a key as present in this run without changing it, so that it is not pruned.
    pub fn keep(&mut self, key: &str) {
        self.seen.insert(key.to_owned());
    }

    /// Forgets mismatches under `prefix` that were not observed in this run. Call it only
    /// after the flow was collected successfully, so an outage does not reset streaks.
    pub fn prune(&mut self, prefix: &str) {
        let seen = &self.seen;
        let keep = |key: &String| !key.starts_with(prefix) || seen.contains(key);
        self.mismatches.retain(|key, _| keep(key));
        self.error_counts.retain(|key, _| keep(key));
    }
}

/// Key of a subscription's error counters.
pub fn subscription_key(prefix: &str, subscription: &str) -> String {
    format!("{prefix}@{subscription}")
}

/// Key prefix shared by all the tables and subscriptions of a flow.
pub fn flow_prefix(source: &str, target: &str) -> String {
    format!("{source}→{target}/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaks() {
        let mut state = State::default();
        assert_eq!(
            state.observe("a/s.t", Some(5), "t1").unwrap().checks,
            1
        );
        assert_eq!(
            state.observe("a/s.t", Some(7), "t2").unwrap().checks,
            2
        );

        // Unknown keeps the streak without extending it.
        assert!(state.observe("a/s.t", None, "t3").is_none());
        let m = state.observe("a/s.t", Some(7), "t4").unwrap();
        assert_eq!(
            (m.checks, m.first_seen.as_str(), m.last_difference),
            (3, "t1", 7)
        );

        // A match resets it.
        assert!(state.observe("a/s.t", Some(0), "t5").is_none());
        assert_eq!(
            state.observe("a/s.t", Some(1), "t6").unwrap().checks,
            1
        );
    }

    #[test]
    fn prune_only_affects_prefix() {
        let mut old = State::default();
        old.observe("a/s.gone", Some(1), "t");
        old.observe("b/s.other", Some(1), "t");

        let mut state = State {
            mismatches: old.mismatches,
            ..State::default()
        };
        state.prune("a/");
        assert!(!state.mismatches.contains_key("a/s.gone"));
        assert!(state.mismatches.contains_key("b/s.other"));
    }

    #[test]
    fn new_errors() {
        let counts = |apply, sync| ErrorCounts { apply, sync };
        let mut state = State::default();

        // Baseline: pre-existing errors are not new.
        assert_eq!(
            state.observe_errors("a/@s", counts(1, 0)),
            counts(0, 0)
        );
        assert_eq!(
            state.observe_errors("a/@s", counts(1, 0)),
            counts(0, 0)
        );
        assert_eq!(
            state.observe_errors("a/@s", counts(3, 1)),
            counts(2, 1)
        );
        // Statistics reset.
        assert_eq!(
            state.observe_errors("a/@s", counts(1, 0)),
            counts(1, 0)
        );
    }

    #[test]
    fn old_state_files_load() {
        let state: State = serde_json::from_str(r#"{"version": 1, "mismatches": {}}"#).unwrap();
        assert!(state.error_counts.is_empty());
    }

    #[test]
    fn roundtrip() {
        let dir = std::env::temp_dir().join(format!("drd-state-{}", std::process::id()));
        let path = dir.join("state.json");
        let mut state = State::default();
        state.observe("a/s.t", Some(3), "t1");
        state.save(&path).unwrap();

        let loaded = State::load(&path);
        assert_eq!(loaded.mismatches, state.mismatches);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn invalid_file_starts_fresh() {
        let dir = std::env::temp_dir().join(format!("drd-state-bad-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.json");
        fs::write(&path, "not json").unwrap();
        assert!(State::load(&path).mismatches.is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
}
