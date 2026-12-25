//! The answer, as text for people and as JSON for programs.

use std::fmt::Write;
use std::time::Duration;

use serde::Serialize;

use crate::remark::Remark;
use crate::text;

/// Paths shown with one remark unless all are asked for.
const SHOWN_PATHS: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Outcome {
    /// Everything that was checked is right.
    Passed,
    /// Something is wrong with the backup.
    Failed,
    /// There is no answer.
    Unfinished,
    /// Nothing was restored, because only the plan was asked for.
    Planned,
}

/// The answer for one series of snapshots.
#[derive(Debug, Serialize)]
pub(crate) struct Report {
    pub(crate) outcome: Outcome,
    pub(crate) tool: &'static str,
    pub(crate) repository: String,
    pub(crate) series: Option<String>,
    pub(crate) snapshot: Option<SnapshotReport>,
    pub(crate) restored: Option<RestoredReport>,
    pub(crate) full_restore: Option<FullRestore>,
    pub(crate) problems: Vec<Remark>,
    pub(crate) not_proven: Vec<Remark>,
}

#[derive(Debug, Serialize)]
pub(crate) struct SnapshotReport {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) time: String,
    pub(crate) age_seconds: i64,
    pub(crate) files: u64,
    pub(crate) bytes: u64,
}

#[derive(Debug, Default, Serialize)]
pub(crate) struct RestoredReport {
    pub(crate) files: u64,
    pub(crate) bytes: u64,
    pub(crate) seconds: f64,
    pub(crate) seed: Option<u64>,
    /// Restored files that are byte for byte the live ones.
    pub(crate) equal: u64,
    /// Restored files whose live file changed since the snapshot.
    pub(crate) changed: u64,
    /// Restored files that are no longer among the live ones.
    pub(crate) gone: u64,
    /// Restored files that were compared with nothing.
    pub(crate) alone: u64,
}

#[derive(Debug, Serialize)]
pub(crate) struct FullRestore {
    pub(crate) seconds: u64,
    /// True when everything was restored, false when it is an estimate.
    pub(crate) measured: bool,
}

impl Report {
    pub(crate) fn new(tool: &'static str, repository: String) -> Self {
        Self {
            outcome: Outcome::Unfinished,
            tool,
            repository,
            series: None,
            snapshot: None,
            restored: None,
            full_restore: None,
            problems: Vec::new(),
            not_proven: Vec::new(),
        }
    }

    pub(crate) fn text(&self, all_paths: bool, colour: bool) -> String {
        let mut text = String::new();
        let (word, code) = match self.outcome {
            Outcome::Passed => ("passed", "32"),
            Outcome::Failed => ("FAILED", "31"),
            Outcome::Unfinished => ("UNFINISHED", "31"),
            Outcome::Planned => ("planned", "0"),
        };
        let word = if colour {
            format!("\x1b[1;{code}m{word}\x1b[0m")
        } else {
            word.to_owned()
        };
        let _ = write!(text, "{word}  {} {}", self.tool, self.repository);
        if let Some(series) = &self.series {
            let _ = write!(text, "  {series}");
        }
        text.push('\n');
        remarks(&mut text, "problem", &self.problems, all_paths);
        if let Some(snapshot) = &self.snapshot {
            let age = u64::try_from(snapshot.age_seconds).map(Duration::from_secs);
            let age = age.map_or_else(
                |_| "from the future".to_owned(),
                |age| format!("{} old", text::duration(age)),
            );
            line(
                &mut text,
                "snapshot",
                &format!(
                    "{}, {age}, {}, {}",
                    snapshot.label,
                    text::count(snapshot.files, "file", "files"),
                    text::size(snapshot.bytes)
                ),
            );
        }
        if let Some(restored) = &self.restored {
            self.restored_text(&mut text, restored);
        }
        if let Some(full) = &self.full_restore {
            let duration = text::duration(Duration::from_secs(full.seconds));
            let basis = if full.measured {
                "measured now"
            } else {
                "estimated from this run"
            };
            line(
                &mut text,
                "everything",
                &format!("takes about {duration} to restore, {basis}"),
            );
        }
        remarks(&mut text, "not proven", &self.not_proven, all_paths);
        text
    }

    fn restored_text(&self, text: &mut String, restored: &RestoredReport) {
        let files = text::count(restored.files, "file", "files");
        if self.outcome == Outcome::Planned {
            line(
                text,
                "would restore",
                &format!("{files}, {}", text::size(restored.bytes)),
            );
            return;
        }
        let took = Duration::try_from_secs_f64(restored.seconds).unwrap_or_default();
        line(
            text,
            "restored",
            &format!(
                "{files}, {} in {}",
                text::size(restored.bytes),
                text::duration(took)
            ),
        );
        let parts: Vec<String> = [
            (restored.equal, "equal to the live file"),
            (restored.changed, "changed since the snapshot"),
            (restored.gone, "deleted since the snapshot"),
            (restored.alone, "not compared"),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, what)| format!("{count} {what}"))
        .collect();
        if !parts.is_empty() {
            line(text, "live files", &parts.join(", "));
        }
    }
}

fn line(text: &mut String, label: &str, value: &str) {
    let _ = writeln!(text, "  {label:<13} {value}");
}

fn remarks(text: &mut String, label: &str, remarks: &[Remark], all_paths: bool) {
    let mut label = label;
    for remark in remarks {
        line(text, label, &remark.message);
        label = "";
        let shown = if all_paths {
            remark.paths.len()
        } else {
            SHOWN_PATHS
        };
        for path in remark.paths.iter().take(shown) {
            line(text, "", &format!("  {path}"));
        }
        let rest = remark
            .count
            .saturating_sub(shown.min(remark.paths.len()) as u64);
        if !remark.paths.is_empty() && rest > 0 {
            line(text, "", &format!("  and {rest} more"));
        }
    }
}
