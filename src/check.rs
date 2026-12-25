//! One check: finds the newest snapshot of every series, restores from it and
//! says what is right, what is wrong and what stays unproven.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use jiff::Timestamp;

use crate::children::{Children, Stop};
use crate::choose::{Chosen, First, Limits, sample};
use crate::compare::{Live, compare};
use crate::coverage::{coverage, never_restored};
use crate::demand::{Demands, Selected};
use crate::guard::Guard;
use crate::live::{Search, above, roots};
use crate::outdated::outdated;
use crate::pattern::Pattern;
use crate::record::{Key, Learned, Past, Record, file_key, path_key};
use crate::remark::{Item, Remark};
use crate::report::{FullRestore, Outcome, Report, RestoredReport, SnapshotReport};
use crate::size::{Now, Size, held, shrunk};
use crate::snapshot::{Entry, Kind, Listing, Series, Snapshot, nanoseconds};
use crate::source::{Choice, Restored, Source, Tools};
use crate::text;

/// Clocks of two machines may differ this much.
pub(crate) const CLOCK_DIFFERENCE: i64 = 300;
/// Seconds until gaps are told again. A little less than a week, so that a
/// nightly run does not miss the hour.
const TELL_AGAIN: i64 = 7 * 86_400 - 3600;
/// The clock of a file system is behind by up to this many nanoseconds.
const CLOCK_STEP: i64 = 1_000_000_000;

/// Where the live files are.
#[derive(Debug, Clone)]
pub(crate) enum LiveFiles {
    /// In place, when the snapshot was made on this machine.
    InPlace,
    Below(PathBuf),
    Ignored,
}

/// How much is restored.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Amount {
    Everything,
    Sample {
        limits: Limits,
        /// The number that alone decides, when the user gave one.
        seed: Option<u64>,
    },
}

/// What a check does.
#[derive(Debug, Clone)]
pub(crate) struct Options {
    pub(crate) amount: Amount,
    pub(crate) accept_smaller: bool,
    pub(crate) max_age: Duration,
    pub(crate) live: LiveFiles,
    pub(crate) demands: Demands,
    pub(crate) expect_missing: Vec<Pattern>,
    pub(crate) only: Vec<Pattern>,
    pub(crate) skip: Vec<Pattern>,
    pub(crate) dry_run: bool,
}

/// What a check works with.
pub(crate) struct Check<'a> {
    pub(crate) tool: &'static str,
    pub(crate) source: &'a dyn Source,
    pub(crate) options: &'a Options,
    pub(crate) children: &'a Children,
    pub(crate) guard: &'a Guard,
    pub(crate) now: Timestamp,
    pub(crate) host: String,
    /// None when nothing is to be remembered.
    pub(crate) record: Option<&'a RefCell<Record>>,
    /// Tells people what is going on.
    pub(crate) phase: &'a dyn Fn(&str),
}

/// What the repository holds, and which of it was asked for.
struct Found {
    wanted: Vec<Series>,
    others: Vec<String>,
    problems: Vec<Remark>,
    notes: Vec<Remark>,
}

impl Check<'_> {
    /// Checks every series that was asked for, and hands over each answer as
    /// soon as it is there.
    pub(crate) fn run(&self, answer: &mut dyn FnMut(Report)) {
        let mut found = match self.series() {
            Ok(found) => found,
            Err(stop) => {
                let mut report = self.report(None);
                report
                    .problems
                    .push(Remark::new("stopped", stop.to_string()));
                answer(report);
                return;
            }
        };
        if found.wanted.is_empty() {
            let mut report = self.report(None);
            let message = if found.others.is_empty() {
                "the repository holds no snapshot".to_owned()
            } else {
                format!(
                    "no series was asked for. There are: {}",
                    found.others.join("; ")
                )
            };
            report.problems = found.problems;
            report.problems.push(Remark::new("no_snapshot", message));
            report.outcome = Outcome::Failed;
            self.remember(&mut report, &Learned::default());
            answer(report);
            return;
        }
        for series in &found.wanted {
            let mut report = self.report(Some(series.name.clone()));
            report.problems.append(&mut found.problems);
            if !found.others.is_empty() {
                report.not_proven.push(Remark::about(
                    "other_series",
                    "other series in the repository, not looked at",
                    found.others.iter().map(Item::new),
                ));
            }
            report.not_proven.extend(found.notes.iter().cloned());
            let mut learned = Learned::default();
            let mut past = Past::default();
            let result = self.one(series, &mut report, &mut learned, &mut past);
            let cleared = if self.options.dry_run {
                Ok(())
            } else {
                self.guard.clear().map(drop)
            };
            let stop = result.and(cleared).err();
            if let Some(stop) = &stop {
                report
                    .problems
                    .push(Remark::new("stopped", stop.to_string()));
            }
            report.outcome = match (&stop, report.problems.is_empty()) {
                (Some(_), _) => Outcome::Unfinished,
                (None, false) => Outcome::Failed,
                (None, true) if self.options.dry_run => Outcome::Planned,
                (None, true) => Outcome::Passed,
            };
            self.tell_gaps(&mut report, &mut learned, &past.told);
            self.remember(&mut report, &learned);
            answer(report);
            if self.children.go_on().is_err() {
                return;
            }
        }
    }

    fn report(&self, series: Option<String>) -> Report {
        let mut report = Report::new(self.tool, self.source.name());
        report.series = series;
        report
    }

    fn tools(&self) -> Tools<'_> {
        Tools {
            children: self.children,
            guard: self.guard,
        }
    }

    fn series(&self) -> Result<Found, Stop> {
        (self.phase)("reading the snapshots");
        let inventory = self.source.inventory(&self.tools())?;
        let mut problems = inventory.problems;
        let names: Vec<&str> = inventory
            .series
            .iter()
            .map(|series| series.name.as_str())
            .collect();
        problems.extend(self.unmatched(&names));
        problems.extend(self.gone(&names)?);
        let (wanted, others): (Vec<Series>, Vec<Series>) = inventory
            .series
            .into_iter()
            .partition(|series| self.is_wanted(&series.name));
        Ok(Found {
            wanted,
            others: others.into_iter().map(|series| series.name).collect(),
            problems,
            notes: inventory.notes,
        })
    }

    fn is_wanted(&self, series: &str) -> bool {
        let matches = |patterns: &[Pattern]| {
            patterns
                .iter()
                .any(|pattern| pattern.matches(series.as_bytes()))
        };
        (self.options.only.is_empty() || matches(&self.options.only))
            && !matches(&self.options.skip)
    }

    /// Series that were asked for and are not there, next to others that are.
    fn unmatched(&self, names: &[&str]) -> Option<Remark> {
        let is_there =
            |pattern: &&Pattern| names.iter().any(|name| pattern.matches(name.as_bytes()));
        let unmatched: Vec<Item> = self
            .options
            .only
            .iter()
            .filter(|pattern| !is_there(pattern))
            .map(|pattern| Item::new(pattern.written()))
            .collect();
        // When nothing matches at all, that is said once and in other words.
        let some_match = unmatched.len() < self.options.only.len();
        (!unmatched.is_empty() && some_match).then(|| {
            Remark::about(
                "no_series",
                "asked for with --only and not in the repository",
                unmatched,
            )
        })
    }

    /// Series that earlier runs checked, and of which not one snapshot is left.
    fn gone(&self, names: &[&str]) -> Result<Option<Remark>, Stop> {
        let Some(record) = self.record else {
            return Ok(None);
        };
        let known = record.borrow().series(self.tool, &self.source.name())?;
        let gone: Vec<Item> = known
            .iter()
            .filter(|name| !names.contains(&name.as_str()) && self.is_wanted(name))
            .map(Item::new)
            .collect();
        Ok((!gone.is_empty()).then(|| {
            Remark::about(
                "series_gone",
                "series of earlier runs without a snapshot now",
                gone,
            )
            .accepted_by("--skip SERIES")
        }))
    }

    fn past(&self, series: &str) -> Result<Past, Stop> {
        self.record.map_or_else(
            || Ok(Past::default()),
            |record| record.borrow().past(self.tool, &self.source.name(), series),
        )
    }

    /// Writes the result into the record. A run that cannot do that is not
    /// finished: the next one would not know what failed.
    fn remember(&self, report: &mut Report, learned: &Learned) {
        let Some(record) = self.record.filter(|_| !self.options.dry_run) else {
            return;
        };
        if let Err(stop) = record
            .borrow_mut()
            .save(self.now.as_second(), report, learned)
        {
            report
                .problems
                .push(Remark::new("not_recorded", stop.to_string()));
            if report.outcome == Outcome::Passed {
                report.outcome = Outcome::Unfinished;
            }
        }
    }

    /// Decides whether gaps are told although all is right: when there is a new
    /// one, and then once a week.
    fn tell_gaps(&self, report: &mut Report, learned: &mut Learned, told: &HashMap<Key, i64>) {
        learned.told_since = self.now.as_second() - TELL_AGAIN;
        let gaps: HashSet<Key> = report.not_proven.iter().flat_map(gaps).collect();
        let is_known = |gap| told.get(gap).is_some_and(|time| *time > learned.told_since);
        if !gaps.iter().all(is_known) {
            report.tells_gaps = true;
            learned.told = gaps.into_iter().collect();
        }
    }

    fn one(
        &self,
        series: &Series,
        report: &mut Report,
        learned: &mut Learned,
        past: &mut Past,
    ) -> Result<(), Stop> {
        let Some(snapshot) = series.snapshots.first() else {
            return Ok(());
        };
        (self.phase)("reading the list of files");
        let started = Instant::now();
        let mut listing = self.source.list(snapshot, &self.tools())?;
        let listed = started.elapsed();
        self.describe(snapshot, &mut listing, report);
        *past = self.past(&series.name)?;
        let past = &*past;
        let live = self.live(snapshot, &listing, report);
        if let Some(live) = live.as_ref().filter(|_| listing.complete) {
            self.outdated(&listing, live, past, report, learned);
        }
        if listing.complete && listing.files().next().is_some() {
            learned.size = self.size(series, &listing, past, live.as_ref(), report)?;
        }

        let selected = self.options.demands.select(&listing, nanoseconds(self.now));
        report.problems.extend(selected.problems.iter().cloned());
        let mut chosen = match self.options.amount {
            Amount::Everything => Chosen {
                files: listing.files().collect(),
                ..Chosen::default()
            },
            Amount::Sample {
                limits,
                seed: Some(seed),
            } => sample(listing.files(), seed, limits, past, First::Seed),
            // The turn makes a dry run plan what the next run restores.
            Amount::Sample { limits, seed: None } => {
                sample(listing.files(), past.turn, limits, past, First::Unproven)
            }
        };
        chosen.add(selected.files.iter().copied());
        if self.options.dry_run {
            report.restored = Some(self.planned(&chosen));
            return Ok(());
        }
        report.not_proven.extend(unproven(&listing, &chosen));
        if !chosen.not_retried.is_empty() {
            report.problems.push(Remark::about(
                "failed_before",
                "files that failed in an earlier run and are larger than --max-size, so they were not tried again",
                chosen.not_retried.iter().map(|entry| Item::new(&entry.path)),
            ));
        }
        if chosen.files.is_empty() {
            if listing.files().next().is_some() {
                report.problems.push(Remark::new(
                    "nothing_restored",
                    "every file is larger than --max-size, so nothing was restored",
                ));
            }
            return Ok(());
        }
        let restored = self.restore(snapshot, &listing, &chosen)?;
        self.compare(&chosen, &restored, live.as_ref(), report, learned)?;
        self.demand(&selected, &chosen, learned, report)?;
        let coverage = coverage(&listing, &chosen, past, learned, self.now);
        let mut never = never_restored(&listing, &chosen, past);
        if coverage.falls_behind {
            let message = "files change faster than runs like this one restore them. More of them come back with --max-files and --max-size";
            report
                .not_proven
                .push(Remark::new("falls_behind", message).told());
            never = never.map(Remark::told);
        }
        report.not_proven.extend(never);
        report.coverage = Some(coverage);
        if let Some(live) = &live {
            (self.phase)("looking for live files that are not in the snapshot");
            self.missing(live, snapshot, &listing, past, report, learned)?;
        }
        if let Some(done) = report
            .restored
            .as_ref()
            .filter(|_| learned.good.len() == chosen.files.len())
        {
            report.full_restore = full_restore(
                restored.took,
                listed,
                (done.files, done.bytes),
                listing.all(),
            );
        }
        Ok(())
    }

    /// Finds files of which this snapshot still has the version that the live
    /// file had left behind at an earlier check.
    fn outdated(
        &self,
        listing: &Listing,
        live: &Live,
        past: &Past,
        report: &mut Report,
        learned: &mut Learned,
    ) {
        let is_expected = |path: &[u8]| self.is_expected_path(path);
        let precision = self.source.precision();
        let found = outdated(listing, live, &past.changed, precision, &is_expected);
        learned.changed = Some(found.waiting);
        if !found.items.is_empty() {
            let message =
                "files that are still old in the backup, though it began after they had changed";
            let remark = Remark::about("outdated", message, found.items);
            report
                .problems
                .push(remark.accepted_by("--expect-missing PATH"));
        }
    }

    fn is_expected_path(&self, path: &[u8]) -> bool {
        let patterns = &self.options.expect_missing;
        patterns.iter().any(|pattern| pattern.covers(path))
    }

    fn describe(&self, snapshot: &Snapshot, listing: &mut Listing, report: &mut Report) {
        let age = self.now.as_second() - snapshot.time.as_second();
        report.problems.append(&mut listing.problems);
        report.not_proven.append(&mut listing.notes);
        report.problems.extend(self.age(age));
        let (files, bytes) = listing.all();
        report.snapshot = Some(SnapshotReport {
            id: snapshot.id.clone(),
            label: snapshot.label.clone(),
            time: snapshot.time.to_string(),
            age_seconds: age,
            files,
            bytes,
        });
        for problem in &snapshot.problems {
            let list = if self.is_expected(problem) {
                &mut report.not_proven
            } else {
                &mut report.problems
            };
            list.push(problem.clone());
        }
        if listing.complete {
            report.problems.extend(empty_roots(snapshot, listing));
            if let Some(counted) = snapshot.files.filter(|counted| *counted != files) {
                let message = format!(
                    "the snapshot has {counted} files by its own count, and its list has {files}"
                );
                report.problems.push(Remark::new("wrong_count", message));
            }
        }
    }

    /// Whether the user knows every path in a remark to be missing.
    fn is_expected(&self, remark: &Remark) -> bool {
        let is_covered = |item: &Item| {
            let path = item.name.trim_start_matches('/').as_bytes();
            self.options
                .expect_missing
                .iter()
                .any(|pattern| pattern.covers(path))
        };
        remark.count > 0
            && remark.count == remark.items.len() as u64
            && remark.items.iter().all(is_covered)
    }

    /// Compares the size with the last one that was right, or on the first run
    /// with the snapshot before. Returns the size when it is the new measure.
    fn size(
        &self,
        series: &Series,
        listing: &Listing,
        past: &Past,
        live: Option<&Live>,
        report: &mut Report,
    ) -> Result<Option<Size>, Stop> {
        let mut size = Size::of(listing);
        let before = match (&past.size, series.snapshots.get(1)) {
            (Some(size), _) => Some(size.clone()),
            (None, Some(before)) => {
                (self.phase)("reading the list of files of the snapshot before");
                Some(self.source.list(before, &self.tools())?)
                    .filter(|listing| listing.complete)
                    .map(|listing| Size::of(&listing))
            }
            (None, None) => None,
        };
        let Some(before) = before else {
            return Ok(Some(size));
        };
        let look = |path: &[u8]| match live {
            _ if self.is_expected_path(path) => Now::Removed,
            Some(live) if live.is_removed(path) => Now::Removed,
            Some(live) if live.was_empty(path) => Now::Empty,
            _ => Now::Filled,
        };
        let shrunk = shrunk(listing, &size, &before, &look);
        if !shrunk.removed.is_empty() {
            let message = "directories that are gone from the snapshot, and from the live files or as --expect-missing says";
            let remark = Remark::about("removed", message, shrunk.removed);
            report.not_proven.push(remark.told());
        }
        if !shrunk.empty.is_empty() {
            let items = shrunk.empty.iter().map(|(path, files)| held(path, *files));
            let message = "directories that held files and are empty in the snapshot, and no live file in them is older. A disk that is not mounted looks the same";
            let remark = Remark::about("empty_too", message, items).told();
            report
                .not_proven
                .push(remark.accepted_by("--accept-smaller"));
        }
        if self.options.accept_smaller {
            report.not_proven.extend(shrunk.problems);
            return Ok(Some(size));
        }
        let is_right = shrunk.problems.is_empty();
        report.problems.extend(shrunk.problems);
        // A disk that is not mounted is told until its files are back.
        size.directories.extend(shrunk.empty);
        Ok(is_right.then_some(size))
    }

    fn planned(&self, chosen: &Chosen) -> RestoredReport {
        RestoredReport {
            files: chosen.files.len() as u64,
            bytes: chosen.bytes(),
            seed: match self.options.amount {
                Amount::Everything => None,
                Amount::Sample { seed, .. } => seed,
            },
            ..RestoredReport::default()
        }
    }

    fn restore(
        &self,
        snapshot: &Snapshot,
        listing: &Listing,
        chosen: &Chosen,
    ) -> Result<Restored, Stop> {
        let (count, size) = (chosen.files.len() as u64, chosen.bytes());
        self.check_space(count, size)?;
        let files = text::count(count, "file", "files");
        (self.phase)(&format!("restoring {files}, {}", text::size(size)));
        let choice = match self.options.amount {
            Amount::Everything if listing.safe => Choice::Everything,
            _ => Choice::Files(&chosen.files),
        };
        let target = self.guard.clear()?;
        self.source
            .restore(snapshot, listing, choice, &target, &self.tools())
    }

    fn compare(
        &self,
        chosen: &Chosen,
        restored: &Restored,
        live: Option<&Live>,
        report: &mut Report,
        learned: &mut Learned,
    ) -> Result<(), Stop> {
        (self.phase)("comparing");
        let target = self.guard.restored();
        let compared = compare(
            self.source,
            &chosen.files,
            restored,
            &target,
            live,
            self.children,
        )?;
        let came_back = |entry: &&Entry| (path_key(&entry.path), file_key(entry));
        learned.good = compared.good.iter().map(came_back).collect();
        // What came back once and does not now is as if it never did.
        let failed = [&compared.bad, &compared.doubtful, &compared.unreached];
        for entry in failed.into_iter().flatten() {
            learned.failed.push(path_key(&entry.path));
            learned.forgotten.push(path_key(&entry.path));
        }
        report.problems.extend(compared.problems);
        if !compared.doubtful.is_empty() {
            report.not_proven.push(Remark::about(
                "doubtful",
                "files that came back from a restore with an error, and could not be compared",
                compared.doubtful.iter().map(|entry| Item::new(&entry.path)),
            ));
        }
        if !compared.unreached.is_empty() {
            report.not_proven.push(Remark::about(
                "not_reached",
                "files that did not come back, because the restore ended with an error",
                compared
                    .unreached
                    .iter()
                    .map(|entry| Item::new(&entry.path)),
            ));
        }
        if let Some(changed) = &mut learned.changed {
            for (path, change) in compared.changes {
                changed.entry(path).or_insert(change);
            }
        }
        if !compared.unsettled.is_empty() {
            let message = "files that are not the live ones, though those are older than the backup, below a directory that changed since. They fail when the next snapshot has them again";
            let remark = Remark::about("unsettled", message, compared.unsettled);
            report.not_proven.push(remark.told());
        }
        if !compared.unreadable.is_empty() {
            let message = "live files that could not be read to compare";
            let remark = Remark::about("live_unreadable", message, compared.unreadable);
            report.not_proven.push(remark.told());
        }
        let good = compared.good.len() as u64;
        if let Some(live) = live.filter(|_| good > 0 && compared.gone == good) {
            let message = format!(
                "no restored file is at its place below {}. When the paths in the backup start elsewhere, as those of a relative path do, name that directory with --live",
                text::path(&live.root)
            );
            report
                .not_proven
                .push(Remark::new("not_compared", message).told());
        } else if live.is_some() && compared.equal == 0 && good > 0 {
            report.not_proven.push(Remark::new(
                "not_compared",
                "no restored file still has its live file, so nothing was compared byte by byte",
            ));
        }
        let unproven = compared.changed + compared.gone + compared.alone;
        if unproven > 0 && !self.source.has_checksums() {
            let message = format!(
                "restored files with nothing to tell whether they are right, because {} has no checksums: {unproven}",
                self.tool
            );
            report
                .not_proven
                .push(Remark::new("no_checksums", message).counted(unproven));
        }
        report.restored = Some(RestoredReport {
            files: compared.good.len() as u64,
            bytes: compared.good.iter().map(|entry| entry.size).sum(),
            seconds: restored.took.as_secs_f64(),
            equal: compared.equal,
            changed: compared.changed,
            gone: compared.gone,
            alone: compared.alone,
            ..self.planned(chosen)
        });
        Ok(())
    }

    /// Checks what the user wants to be true of the restored files.
    fn demand(
        &self,
        selected: &Selected,
        chosen: &Chosen,
        learned: &Learned,
        report: &mut Report,
    ) -> Result<(), Stop> {
        let good: HashSet<Key> = learned.good.iter().map(|(path, _)| *path).collect();
        let is_good = |entry: &Entry| good.contains(&path_key(&entry.path));
        let demands = &self.options.demands;
        if !demands.commands.is_empty() && chosen.files.iter().any(|entry| !is_good(entry)) {
            let message = "the commands ran without files that did not come back";
            report.not_proven.push(Remark::new("run_without", message));
        }
        let place = self.guard.restored();
        let verified = selected.verify(demands, &place, &is_good, self.children, self.phase)?;
        report.met = verified.met;
        report.problems.extend(verified.problems);
        report.not_proven.extend(verified.not_proven);
        Ok(())
    }

    fn missing(
        &self,
        live: &Live,
        snapshot: &Snapshot,
        listing: &Listing,
        past: &Past,
        report: &mut Report,
        learned: &mut Learned,
    ) -> Result<(), Stop> {
        if !listing.complete {
            report.not_proven.push(Remark::new(
                "not_searched",
                "no search for missing files, because the list of files is not complete",
            ));
            return Ok(());
        }
        let own = self.guard.root();
        let is_ignored = |path: &Path| path == own || self.source.is_repository(path);
        let (roots, is_guess) = roots(&snapshot.roots, listing);
        if is_guess {
            report.not_proven.push(Remark::about(
                "searched_below",
                "the snapshot does not say what was to be in it. Missing files were searched only below",
                roots.iter().map(Item::new),
            ));
        }
        // A mirror has the same name every night.
        let this = path_key(format!("{} {}", snapshot.id, snapshot.time).as_bytes());
        let search = Search {
            live,
            roots: &roots,
            listing,
            expected: &self.options.expect_missing,
            is_ignored: &is_ignored,
            was_missing: &|path| past.missing.get(path).is_some_and(|first| *first != this),
        };
        let missing = search.run(self.children)?;
        let first = |path: Key| (path, past.missing.get(&path).copied().unwrap_or(this));
        learned.missing = Some(missing.paths.into_iter().map(first).collect());
        report.problems.extend(missing.problems);
        report.not_proven.extend(missing.notes);
        Ok(())
    }

    fn age(&self, age: i64) -> Option<Remark> {
        if age < -CLOCK_DIFFERENCE {
            return Some(Remark::new(
                "from_the_future",
                "the newest snapshot is from the future. One of the clocks is wrong",
            ));
        }
        let age = Duration::from_secs(u64::try_from(age).unwrap_or(0));
        (age > self.options.max_age).then(|| {
            Remark::new(
                "too_old",
                format!(
                    "the newest snapshot is {} old, and --max-age allows {}",
                    text::duration(age),
                    text::duration(self.options.max_age)
                ),
            )
        })
    }

    fn check_space(&self, files: u64, bytes: u64) -> Result<(), Stop> {
        let failed = || Stop::io("cannot tell how much space is free");
        let free = self.guard.free_space().map_err(failed())?;
        let reserve = self.guard.reserve().map_err(failed())?;
        let needed = bytes
            .saturating_add(files.saturating_mul(4096))
            .saturating_add(reserve);
        if needed > free {
            return Err(Stop::NoSpace {
                needed,
                free,
                place: self.guard.root().to_owned(),
            });
        }
        Ok(())
    }

    /// Where the live files are. Says in the report why there are none to
    /// compare with.
    fn live(&self, snapshot: &Snapshot, listing: &Listing, report: &mut Report) -> Option<Live> {
        let found = match (&self.options.live, &snapshot.host) {
            (LiveFiles::Ignored, _) => Err("--no-live was given".to_owned()),
            (LiveFiles::Below(root), _) => Ok(root.clone()),
            (LiveFiles::InPlace, Some(host)) if same_host(host, &self.host) => {
                Ok(PathBuf::from("/"))
            }
            (LiveFiles::InPlace, Some(host)) => Err(format!(
                "the snapshot was made on {}, and this is {}. When the files are here, name their place with --live",
                text::message(host),
                self.host
            )),
            (LiveFiles::InPlace, None) => Err("--live names the directory they are in".to_owned()),
        };
        // The clock of another machine may be ahead.
        let is_foreign = |host: &String| !same_host(host, &self.host);
        let ahead = if snapshot.host.as_ref().is_some_and(is_foreign) {
            CLOCK_DIFFERENCE * CLOCK_STEP
        } else {
            0
        };
        let since = nanoseconds(snapshot.time).saturating_sub(ahead);
        let began = nanoseconds(snapshot.began).saturating_sub(ahead + CLOCK_STEP);
        found
            .map(|root| Live {
                root,
                since,
                began,
                above: above(&roots(&snapshot.roots, listing).0),
            })
            .map_err(|reason| {
                let message = format!("nothing was compared with live files: {reason}");
                let mut remark = Remark::new("not_compared", message);
                remark.is_told = !matches!(self.options.live, LiveFiles::Ignored);
                report.not_proven.push(remark);
            })
            .ok()
    }
}

fn same_host(one: &str, other: &str) -> bool {
    let first = |name: &str| name.split('.').next().unwrap_or_default().to_lowercase();
    !one.is_empty() && first(one) == first(other)
}

/// What a remark is about, to know it again. Digits do not count, so that the
/// dump of today is not another one than that of yesterday.
fn gaps(remark: &Remark) -> Vec<Key> {
    /// Another part of the same gap shows in every sample.
    const BY_KIND: [&str; 3] = ["falls_behind", "live_unreadable", "never_restored"];
    if !remark.is_told {
        return Vec::new();
    }
    if remark.items.is_empty() || BY_KIND.contains(&remark.kind) {
        return vec![path_key(remark.kind.as_bytes())];
    }
    let plain = |item: &Item| {
        let name: String = item
            .name
            .split(|character: char| character.is_ascii_digit())
            .collect();
        path_key(format!("{} {name}", remark.kind).as_bytes())
    };
    remark.items.iter().map(plain).collect()
}

/// Paths that were backed up and hold no file: a disk that was not mounted, for
/// example.
fn empty_roots(snapshot: &Snapshot, listing: &Listing) -> Vec<Remark> {
    if listing.all().0 == 0 {
        return vec![Remark::new(
            "no_files",
            "the newest snapshot holds no file at all",
        )];
    }
    let empty: Vec<Item> = snapshot
        .roots
        .iter()
        .filter(|root| !root.is_empty())
        .filter(|root| {
            !listing.files().any(|entry| {
                entry
                    .path
                    .strip_prefix(root.as_slice())
                    .is_some_and(|rest| rest.is_empty() || rest[0] == b'/')
            })
        })
        .map(|root| Item::new([b"/", root.as_slice()].concat()))
        .collect();
    if empty.is_empty() {
        return Vec::new();
    }
    vec![Remark::about(
        "empty_path",
        "paths of the backup without a single file in the newest snapshot",
        empty,
    )]
}

fn unproven(listing: &Listing, chosen: &Chosen) -> Vec<Remark> {
    let mut unproven = Vec::new();
    let (files, bytes) = listing.all();
    let left = files - chosen.files.len() as u64;
    if left > 0 {
        let left_bytes = bytes - chosen.bytes();
        let message = format!(
            "not restored this time: {}, {}",
            text::count(left, "file", "files"),
            text::size(left_bytes)
        );
        unproven.push(Remark::new("not_chosen", message).counted(left));
    }
    if !chosen.too_large.is_empty() {
        let remark = Remark::about(
            "too_large",
            "of these, files larger than --max-size, which no run will restore",
            chosen
                .too_large
                .iter()
                .map(|entry| Item::new(&entry.path).with(text::size(entry.size))),
        );
        unproven.push(remark.told());
    }
    let (links, special) = (listing.count(Kind::Link), listing.count(Kind::Special));
    if links + special > 0 {
        let mut parts = Vec::new();
        if links > 0 {
            parts.push(text::count(links, "symbolic link", "symbolic links"));
        }
        if special > 0 {
            parts.push(text::count(
                special,
                "device, pipe or socket",
                "devices, pipes and sockets",
            ));
        }
        let message = format!("not checked: {}", parts.join(", "));
        unproven.push(Remark::new("not_files", message).counted(links + special));
    }
    unproven.push(Remark::new(
        "metadata",
        "not checked: owners, permissions, extended attributes and empty directories",
    ));
    unproven
}

/// How long it takes to restore everything. The time to read the list is the
/// same for one file and for all, and the rest grows with the files or with the
/// bytes, whichever is worse.
fn full_restore(
    took: Duration,
    listed: Duration,
    done: (u64, u64),
    all: (u64, u64),
) -> Option<FullRestore> {
    let took = took.as_secs_f64();
    if done == all {
        return Some(FullRestore {
            seconds: Duration::try_from_secs_f64(took.ceil()).ok()?.as_secs(),
            measured: true,
        });
    }
    if done.0 == 0 || done.1 == 0 {
        return None;
    }
    let share = |all: u64, done: u64| {
        Duration::from_secs(all).as_secs_f64() / Duration::from_secs(done).as_secs_f64()
    };
    let fixed = listed.as_secs_f64().min(took * 0.9);
    // From an instant nothing can be told about hours.
    if took - fixed < 1.0 && share(done.1, all.1) < 0.1 {
        return None;
    }
    let whole = fixed + (took - fixed) * share(all.0, done.0).max(share(all.1, done.1));
    Some(FullRestore {
        seconds: Duration::try_from_secs_f64(whole.ceil()).ok()?.as_secs(),
        measured: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_restore_is_estimated_from_enough_only() {
        let seconds = Duration::from_secs;
        let estimate = |took, listed, done, all| {
            full_restore(seconds(took), seconds(listed), done, all)
                .map(|full| (full.seconds, full.measured))
        };
        assert_eq!(estimate(7, 1, (5, 50), (5, 50)), Some((7, true)));
        assert_eq!(estimate(12, 2, (10, 100), (100, 1000)), Some((102, false)));
        // Many small files or few large ones: the worse of the two counts.
        assert_eq!(estimate(12, 2, (10, 100), (20, 1000)), Some((102, false)));
        assert_eq!(estimate(12, 2, (10, 100), (100, 200)), Some((102, false)));
        assert_eq!(estimate(1, 1, (10, 100), (100, 10_000)), None);
        assert_eq!(estimate(5, 1, (1, 0), (10, 100)), None);
    }

    #[test]
    fn knows_this_machine_by_its_first_name() {
        assert!(same_host("Web1.example.org", "web1"));
        assert!(!same_host("web1", "web2"));
        assert!(!same_host("", ""));
    }
}
