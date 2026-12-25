//! The answer, as text for people and as JSON for programs.

use std::fmt::Write;
use std::time::Duration;

use serde::Serialize;

use crate::demand::Met;
use crate::pattern::quoted;
use crate::remark::Remark;
use crate::text;

/// Items shown with one remark unless all are asked for.
const SHOWN_ITEMS: usize = 5;
/// An option that takes the names, which are then written ready to be pasted.
const PASTED: &str = " PATH";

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
    pub(crate) coverage: Option<Coverage>,
    /// Demands of the user that were met.
    pub(crate) met: Vec<Met>,
    pub(crate) problems: Vec<Remark>,
    pub(crate) not_proven: Vec<Remark>,
    /// Whether the user should hear about gaps though all is right.
    #[serde(skip)]
    pub(crate) tells_gaps: bool,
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

/// What was restored at least once, in this run and all before it.
#[derive(Debug, Serialize)]
pub(crate) struct Coverage {
    pub(crate) files: u64,
    pub(crate) bytes: u64,
    /// When the file was restored that is longest ago.
    pub(crate) oldest: Option<String>,
    /// Runs like this one until nothing is left.
    pub(crate) runs_left: Option<u64>,
    /// Whether files change faster than runs restore them.
    pub(crate) falls_behind: bool,
}

impl Report {
    /// The report as JSON with a few items only, to be kept.
    pub(crate) fn shortened(&self) -> serde_json::Result<String> {
        let mut value = serde_json::to_value(self)?;
        for list in ["problems", "not_proven"] {
            for remark in value[list].as_array_mut().into_iter().flatten() {
                if let Some(items) = remark["items"].as_array_mut() {
                    items.truncate(SHOWN_ITEMS);
                }
            }
        }
        serde_json::to_string(&value)
    }

    pub(crate) fn new(tool: &'static str, repository: String) -> Self {
        Self {
            outcome: Outcome::Unfinished,
            tool,
            repository,
            series: None,
            snapshot: None,
            restored: None,
            full_restore: None,
            coverage: None,
            met: Vec::new(),
            problems: Vec::new(),
            not_proven: Vec::new(),
            tells_gaps: false,
        }
    }

    pub(crate) fn text(&self, all_items: bool, colour: bool) -> String {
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
        if let Some(series) = self
            .series
            .as_ref()
            .filter(|series| **series != self.repository)
        {
            let _ = write!(text, "  {series}");
        }
        text.push('\n');
        remarks(&mut text, "problem", &self.problems, all_items);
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
        let mut label = "as wanted";
        for met in &self.met {
            line(&mut text, label, &met.message);
            label = "";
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
        if let (Some(coverage), Some(snapshot)) = (&self.coverage, &self.snapshot) {
            line(&mut text, "at least once", &coverage.text(snapshot));
        }
        remarks(&mut text, "not proven", &self.not_proven, all_items);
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
        let took = match took.as_secs() {
            0 => "less than 1 s".to_owned(),
            _ => text::duration(took),
        };
        line(
            text,
            "restored",
            &format!("{files}, {} in {took}", text::size(restored.bytes)),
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

impl Coverage {
    fn text(&self, snapshot: &SnapshotReport) -> String {
        let mut text = format!(
            "{}% of the files, {}% of the data came back",
            text::percent(self.files, snapshot.files),
            text::percent(self.bytes, snapshot.bytes)
        );
        if let Some(day) = self.oldest.as_ref().and_then(|time| time.get(..10)) {
            let _ = write!(text, ", the longest ago on {day}");
        }
        if let Some(runs) = self.runs_left {
            let runs = text::count(runs, "more run", "more runs");
            let _ = write!(text, ". The rest takes about {runs} like this");
        }
        text
    }
}

fn line(text: &mut String, label: &str, value: &str) {
    let _ = writeln!(text, "  {label:<13} {value}");
}

fn remarks(text: &mut String, label: &str, remarks: &[Remark], all_items: bool) {
    let mut label = label;
    for remark in remarks {
        line(text, label, &remark.message);
        label = "";
        let shown = if all_items {
            remark.items.len()
        } else {
            SHOWN_ITEMS
        };
        for item in remark.items.iter().take(shown) {
            let name = match remark.accept {
                Some(option) if option.ends_with(PASTED) => {
                    quoted(item.pattern.as_ref().unwrap_or(&item.name))
                }
                _ => text::escape(item.name.as_bytes()),
            };
            match &item.detail {
                Some(detail) => line(text, "", &format!("  {name}: {detail}")),
                None => line(text, "", &format!("  {name}")),
            }
        }
        let rest = remark
            .count
            .saturating_sub(shown.min(remark.items.len()) as u64);
        if !remark.items.is_empty() && rest > 0 {
            line(text, "", &format!("  and {rest} more"));
        }
        if let Some(option) = remark.accept {
            line(text, "", &format!("{option} accepts this"));
        }
    }
}
