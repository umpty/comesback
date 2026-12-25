//! What the user wants to be true of a backup: files that have to be there,
//! databases that have to load, and commands that have to succeed.

use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::Duration;

use serde::Serialize;

use crate::check::CLOCK_DIFFERENCE;
use crate::children::{Call, Children, Stop};
use crate::database::{self, Database};
use crate::pattern::Pattern;
use crate::remark::{Item, Remark};
use crate::snapshot::{Entry, Listing};
use crate::text;
use crate::tree::Tree;

/// The variable that tells a command where the restored files are.
const PLACE: &str = "COMESBACK_RESTORED";
/// What the text of a pattern can be followed by.
const MAX_AGE: &str = "max-age=";
const MIN_SIZE: &str = "min-size=";

/// A file that has to be in the backup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Requirement {
    pattern: Pattern,
    max_age: Option<Duration>,
    min_size: u64,
}

impl Requirement {
    /// Reads `PATTERN`, with `,max-age=1d` and `,min-size=1M` behind it.
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        let mut rest = text;
        let (mut max_age, mut min_size) = (None, None);
        while let Some((before, last)) = rest.rsplit_once(',') {
            if let (Some(age), None) = (last.strip_prefix(MAX_AGE), max_age) {
                max_age = Some(text::parse_duration(age)?);
            } else if let (Some(size), None) = (last.strip_prefix(MIN_SIZE), min_size) {
                min_size = Some(text::parse_size(size)?);
            } else {
                break;
            }
            rest = before;
        }
        Ok(Self {
            pattern: Pattern::path(rest)?,
            max_age,
            min_size: min_size.unwrap_or(1),
        })
    }

    fn fault(&self, entry: &Entry, now: i64) -> Option<String> {
        let ahead = Duration::from_nanos(entry.modified.saturating_sub(now).max(0).unsigned_abs());
        if self.max_age.is_some() && ahead.as_secs() > CLOCK_DIFFERENCE.unsigned_abs() {
            return Some(format!(
                "is dated {} in the future, so its age cannot be told",
                text::duration(ahead)
            ));
        }
        let age = Duration::from_nanos(now.saturating_sub(entry.modified).max(0).unsigned_abs());
        if let Some(limit) = self.max_age.filter(|limit| age > *limit) {
            return Some(format!(
                "is {} old, and {} is allowed",
                text::duration(age),
                text::duration(limit)
            ));
        }
        (entry.size < self.min_size).then(|| {
            format!(
                "has {}, and needs {}",
                text::size(entry.size),
                text::size(self.min_size)
            )
        })
    }
}

/// A database that has to load, and the files it is in.
#[derive(Debug, Clone)]
pub(crate) struct Load {
    database: Database,
    pattern: Pattern,
}

impl Load {
    /// Reads `KIND=PATTERN`, such as `postgres:17=/var/backups/app.dump`.
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        let wrong = || {
            format!(
                "'{text}' is not a database and a file, such as sqlite=/srv/app.db or postgres:17=/srv/app.dump"
            )
        };
        let (database, pattern) = text.split_once('=').ok_or_else(wrong)?;
        Ok(Self {
            database: Database::parse(database)?,
            pattern: Pattern::path(pattern)?,
        })
    }
}

/// Everything that is wanted from one backup.
#[derive(Debug, Clone, Default)]
pub(crate) struct Demands {
    pub(crate) required: Vec<Requirement>,
    pub(crate) loads: Vec<Load>,
    /// Files that are restored for the commands.
    pub(crate) also: Vec<Pattern>,
    pub(crate) commands: Vec<String>,
}

/// One demand that was met.
#[derive(Debug, Serialize)]
pub(crate) struct Met {
    pub(crate) kind: &'static str,
    pub(crate) message: String,
}

/// What became of all demands.
#[derive(Debug)]
pub(crate) struct Verified {
    pub(crate) met: Vec<Met>,
    pub(crate) problems: Vec<Remark>,
    pub(crate) not_proven: Vec<Remark>,
}

/// The files that the demands need, and what is wrong already before a
/// restore.
#[derive(Debug, Default)]
pub(crate) struct Selected<'a> {
    /// Files to restore, whatever the sample is.
    pub(crate) files: Vec<&'a Entry>,
    pub(crate) problems: Vec<Remark>,
    /// Required files that are as they should be.
    required: Vec<&'a Entry>,
    loads: Vec<(&'a Load, &'a Entry)>,
}

impl Demands {
    pub(crate) fn select<'a>(&'a self, listing: &'a Listing, now: i64) -> Selected<'a> {
        let mut selected = Selected::default();
        for requirement in &self.required {
            let Some(entry) = selected.newest("required", &requirement.pattern, listing) else {
                continue;
            };
            match requirement.fault(entry, now) {
                Some(fault) => {
                    let message = format!("{} {fault}", text::escape(&entry.path));
                    selected.problems.push(Remark::new("required", message));
                }
                None => selected.required.push(entry),
            }
        }
        for load in &self.loads {
            let Some(entry) = selected.newest("load", &load.pattern, listing) else {
                continue;
            };
            for beside in load.database.files_beside(&entry.path) {
                selected.files.extend(listing.get(&beside));
            }
            selected.loads.push((load, entry));
        }
        for pattern in &self.also {
            let before = selected.files.len();
            selected
                .files
                .extend(listing.files().filter(|entry| pattern.covers(&entry.path)));
            if selected.files.len() == before {
                selected.missing("also", pattern);
            }
        }
        selected
    }
}

impl<'a> Selected<'a> {
    fn newest(
        &mut self,
        kind: &'static str,
        pattern: &Pattern,
        listing: &'a Listing,
    ) -> Option<&'a Entry> {
        let matching = listing.files().filter(|entry| pattern.matches(&entry.path));
        let newest = matching
            .max_by(|one, other| (one.modified, &one.path).cmp(&(other.modified, &other.path)));
        match newest {
            Some(entry) => self.files.push(entry),
            None => self.missing(kind, pattern),
        }
        newest
    }

    fn missing(&mut self, kind: &'static str, pattern: &Pattern) {
        let message = format!(
            "no file in the snapshot is called {}",
            text::escape(pattern.written().as_bytes())
        );
        self.problems.push(Remark::new(kind, message));
    }

    /// Checks what can be checked once the files are there. `is_good` tells
    /// whether a file came back as it should.
    pub(crate) fn verify(
        &self,
        demands: &Demands,
        place: &Path,
        is_good: &dyn Fn(&Entry) -> bool,
        children: &Children,
        phase: &dyn Fn(&str),
    ) -> Result<Verified, Stop> {
        let (mut met, mut problems, mut endless) = (Vec::new(), Vec::new(), Vec::new());
        for entry in self.required.iter().filter(|entry| is_good(entry)) {
            let message = format!(
                "{} is there, {}",
                text::escape(&entry.path),
                text::size(entry.size)
            );
            met.push(Met {
                kind: "required",
                message,
            });
        }
        for (load, entry) in &self.loads {
            let name = text::escape(&entry.path);
            if !is_good(entry) {
                problems.push(Remark::new(
                    "load",
                    format!("{name} did not come back, so it was not loaded"),
                ));
                continue;
            }
            phase(&format!("loading {name}"));
            let found = Tree::open(place)
                .and_then(|mut tree| tree.own_file(&entry.path))
                .map_err(Stop::io(format!("cannot open {name}")))?;
            let path = place.join(OsStr::from_bytes(&entry.path));
            match database::load(&load.database, found, &path, children)? {
                Ok(loaded) => {
                    let content = loaded.content;
                    met.push(Met {
                        kind: "load",
                        message: format!("{name} loads into {}: {content}", load.database),
                    });
                    if !loaded.has_end {
                        endless.push(Item::new(&entry.path));
                    }
                }
                Err(reason) => problems.push(Remark::new(
                    "load",
                    format!("{name} does not load into {}: {reason}", load.database),
                )),
            }
        }
        for command in &demands.commands {
            phase("running a command");
            let shown = text::message(command);
            match run(command, place, children)? {
                None => met.push(Met {
                    kind: "run",
                    message: format!("succeeded: {shown}"),
                }),
                Some(reason) => {
                    problems.push(Remark::new("run", format!("failed: {shown}. {reason}")));
                }
            }
        }
        let message = "dumps without a line that marks their end, so nobody can tell whether they were cut off";
        let is_told = !endless.is_empty();
        let endless = Remark::about("dump_end", message, endless).lasting();
        Ok(Verified {
            met,
            problems,
            not_proven: is_told.then_some(endless).into_iter().collect(),
        })
    }
}

/// Runs a command of the user among the restored files. Returns why it failed.
fn run(command: &str, place: &Path, children: &Children) -> Result<Option<String>, Stop> {
    let call = Call::new("sh")?
        .argument("-c")
        .argument(command)
        .set(PLACE, place)
        .within(place);
    let finished = children.run(&call, None, |output| {
        io::copy(output, &mut io::sink()).map(drop)
    })?;
    Ok((!finished.status.success()).then(|| finished.explain("it")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::tests::entry;
    use crate::snapshot::{Kind, Twice};

    #[test]
    fn reads_what_is_required() {
        let plain = Requirement::parse("/a,b").unwrap();
        assert_eq!((plain.max_age, plain.min_size), (None, 1));
        assert!(plain.pattern.matches(b"a,b"));
        let full = Requirement::parse("dumps/*.sql,min-size=1M,max-age=1d").unwrap();
        assert_eq!(
            (full.max_age, full.min_size),
            (Some(Duration::from_hours(24)), 1 << 20)
        );
        assert!(full.pattern.matches(b"dumps/a.sql"));
        for wrong in ["", ",max-age=1d", "a,max-age=soon", "a,min-size=x"] {
            assert!(Requirement::parse(wrong).is_err(), "{wrong}");
        }
        for wrong in ["/srv/app.db", "oracle=/a", "sqlite=", "postgres=/a"] {
            assert!(Load::parse(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn the_newest_match_counts() {
        const HOUR: i64 = 3_600_000_000_000;
        let file = |path: &str, size, modified| Entry {
            modified,
            ..entry(path, Kind::File, size)
        };
        let listing = Listing::new(
            [
                file("d/1", 5, HOUR),
                file("d/2", 0, 2 * HOUR),
                file("app.db", 9, 0),
                file("app.db-wal", 9, 0),
            ],
            Twice::Refuse,
        );
        let messages = |demands: &Demands| -> Vec<String> {
            demands
                .select(&listing, 50 * HOUR)
                .problems
                .into_iter()
                .map(|problem| problem.message)
                .collect()
        };
        let require = |texts: &[&str]| Demands {
            required: texts
                .iter()
                .map(|text| Requirement::parse(text).unwrap())
                .collect(),
            ..Demands::default()
        };
        assert_eq!(
            messages(&require(&["d/*", "d/*,max-age=1d", "d/1", "x"])),
            [
                "d/2 has 0 B, and needs 1 B",
                "d/2 is 2 days old, and 24 h is allowed",
                "no file in the snapshot is called x",
            ]
        );
        let demands = Demands {
            loads: vec![Load::parse("sqlite=*.db").unwrap()],
            also: vec![Pattern::path("d").unwrap(), Pattern::path("none").unwrap()],
            ..Demands::default()
        };
        let selected = demands.select(&listing, 0);
        let paths: Vec<_> = selected
            .files
            .iter()
            .map(|entry| text::escape(&entry.path))
            .collect();
        assert_eq!(paths, ["app.db", "app.db-wal", "d/1", "d/2"]);
        assert_eq!(selected.problems.len(), 1);
    }
}
