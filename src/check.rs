//! One check: finds the newest snapshot of every series, restores from it and
//! says what is right, what is wrong and what stays unproven.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use jiff::Timestamp;

use crate::children::{Children, Stop};
use crate::choose::{Chosen, Limits, sample};
use crate::compare::{Live, compare};
use crate::guard::Guard;
use crate::live::{Search, roots};
use crate::pattern::Pattern;
use crate::remark::Remark;
use crate::report::{FullRestore, Outcome, Report, RestoredReport, SnapshotReport};
use crate::snapshot::{Kind, Listing, Series, Snapshot, nanoseconds};
use crate::source::{Choice, Restored, Source, Tools};
use crate::text;

/// Clocks of two machines may differ this much.
const CLOCK_DIFFERENCE: i64 = 300;

/// Where the live files are.
#[derive(Debug, Clone)]
pub(crate) enum LiveFiles {
    /// In place, when the snapshot was made on this machine.
    InPlace,
    Below(PathBuf),
    Ignored,
}

/// What a check does.
#[derive(Debug, Clone)]
pub(crate) struct Options {
    pub(crate) everything: bool,
    pub(crate) limits: Limits,
    pub(crate) seed: u64,
    pub(crate) max_age: Duration,
    pub(crate) live: LiveFiles,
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
                    found.others.iter().cloned(),
                ));
            }
            report.not_proven.extend(found.notes.iter().cloned());
            let result = self.one(series, &mut report);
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
        let (wanted, others): (Vec<Series>, Vec<Series>) =
            inventory.series.into_iter().partition(|series| {
                let matches = |patterns: &[Pattern]| {
                    patterns
                        .iter()
                        .any(|pattern| pattern.matches(series.name.as_bytes()))
                };
                (self.options.only.is_empty() || matches(&self.options.only))
                    && !matches(&self.options.skip)
            });
        Ok(Found {
            wanted,
            others: others.into_iter().map(|series| series.name).collect(),
            problems: inventory.problems,
            notes: inventory.notes,
        })
    }

    fn one(&self, series: &Series, report: &mut Report) -> Result<(), Stop> {
        let Some(snapshot) = series.snapshots.first() else {
            return Ok(());
        };
        (self.phase)("reading the list of files");
        let started = Instant::now();
        let mut listing = self.source.list(snapshot, &self.tools())?;
        let listed = started.elapsed();
        self.describe(snapshot, &mut listing, report);

        let chosen = if self.options.everything {
            Chosen {
                files: listing.files().collect(),
                too_large: Vec::new(),
            }
        } else {
            sample(listing.files(), self.options.seed, self.options.limits)
        };
        if self.options.dry_run {
            report.restored = Some(self.planned(&chosen));
            return Ok(());
        }
        report.not_proven.extend(unproven(&listing, &chosen));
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
        let live = self.live(snapshot, report);
        self.compare(&chosen, &restored, live.as_ref(), report)?;
        if let Some(live) = &live {
            (self.phase)("looking for live files that are not in the snapshot");
            self.missing(live, snapshot, &listing, report)?;
        }
        if let (true, Some(done)) = (report.problems.is_empty(), &report.restored) {
            let all = (listing.count(Kind::File), listing.bytes());
            report.full_restore =
                full_restore(restored.took, listed, (done.files, done.bytes), all);
        }
        Ok(())
    }

    fn describe(&self, snapshot: &Snapshot, listing: &mut Listing, report: &mut Report) {
        let age = self.now.as_second() - snapshot.time.as_second();
        report.problems.append(&mut listing.problems);
        report.not_proven.append(&mut listing.notes);
        report.problems.extend(self.age(age));
        report.snapshot = Some(SnapshotReport {
            id: snapshot.id.clone(),
            label: snapshot.label.clone(),
            time: snapshot.time.to_string(),
            age_seconds: age,
            files: listing.count(Kind::File),
            bytes: listing.bytes(),
        });
        report.problems.extend(snapshot.problems.iter().cloned());
        if listing.complete {
            report.problems.extend(empty_roots(snapshot, listing));
            let found = listing.count(Kind::File);
            if let Some(counted) = snapshot.files.filter(|counted| *counted != found) {
                let message = format!(
                    "the snapshot has {counted} files by its own count, and its list has {found}"
                );
                report.problems.push(Remark::new("wrong_count", message));
            }
        }
    }

    fn planned(&self, chosen: &Chosen) -> RestoredReport {
        RestoredReport {
            files: chosen.files.len() as u64,
            bytes: chosen.bytes(),
            seed: (!self.options.everything).then_some(self.options.seed),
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
        let choice = if self.options.everything && listing.safe {
            Choice::Everything
        } else {
            Choice::Files(&chosen.files)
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
        report.problems.extend(compared.problems);
        if !compared.doubtful.is_empty() {
            report.not_proven.push(Remark::about(
                "doubtful",
                "files that came back from a restore with an error, and could not be compared",
                compared
                    .doubtful
                    .iter()
                    .map(|entry| text::escape(&entry.path)),
            ));
        }
        if !compared.unreached.is_empty() {
            report.not_proven.push(Remark::about(
                "not_reached",
                "files that did not come back, because the restore ended with an error",
                compared
                    .unreached
                    .iter()
                    .map(|entry| text::escape(&entry.path)),
            ));
        }
        if !compared.unreadable.is_empty() {
            report.not_proven.push(Remark::about(
                "live_unreadable",
                "live files that could not be read to compare",
                compared.unreadable,
            ));
        }
        if live.is_some() && compared.equal == 0 && !compared.good.is_empty() {
            report.not_proven.push(Remark::new(
                "not_compared",
                "no restored file still has its live file, so nothing was compared byte by byte",
            ));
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

    fn missing(
        &self,
        live: &Live,
        snapshot: &Snapshot,
        listing: &Listing,
        report: &mut Report,
    ) -> Result<(), Stop> {
        if !listing.complete {
            report.not_proven.push(Remark::new(
                "not_searched",
                "no search for missing files, because the list of files is not complete",
            ));
            return Ok(());
        }
        let ignored = [self.source.location(), Some(self.guard.root())];
        let ignored: Vec<PathBuf> = ignored.into_iter().flatten().map(Path::to_owned).collect();
        let search = Search {
            live,
            roots: &roots(&snapshot.roots, listing),
            listing,
            expected: &self.options.expect_missing,
            ignored: &ignored,
        };
        let missing = search.run(self.children)?;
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
    fn live(&self, snapshot: &Snapshot, report: &mut Report) -> Option<Live> {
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
        let since = nanoseconds(snapshot.time);
        found
            .map(|root| Live { root, since })
            .map_err(|reason| {
                let message = format!("nothing was compared with live files: {reason}");
                report.not_proven.push(Remark::new("not_compared", message));
            })
            .ok()
    }
}

fn same_host(one: &str, other: &str) -> bool {
    let first = |name: &str| name.split('.').next().unwrap_or_default().to_lowercase();
    !one.is_empty() && first(one) == first(other)
}

/// Paths that were backed up and hold no file: a disk that was not mounted, for
/// example.
fn empty_roots(snapshot: &Snapshot, listing: &Listing) -> Vec<Remark> {
    if listing.files().next().is_none() {
        return vec![Remark::new(
            "no_files",
            "the newest snapshot holds no file at all",
        )];
    }
    let empty: Vec<String> = snapshot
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
        .map(|root| format!("/{}", text::escape(root)))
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
    let left = listing.count(Kind::File) - chosen.files.len() as u64;
    if left > 0 {
        let left_bytes = listing.bytes() - chosen.bytes();
        let message = format!(
            "not restored this time: {}, {}",
            text::count(left, "file", "files"),
            text::size(left_bytes)
        );
        unproven.push(Remark::new("not_chosen", message).counted(left));
    }
    if !chosen.too_large.is_empty() {
        unproven.push(Remark::about(
            "too_large",
            "of these, files larger than --max-size, which no run will restore",
            chosen
                .too_large
                .iter()
                .map(|entry| format!("{}: {}", text::escape(&entry.path), text::size(entry.size))),
        ));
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
