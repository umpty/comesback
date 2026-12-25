//! What a repository says is in it: series, snapshots and lists of files.

use std::collections::hash_map::Entry as Slot;
use std::collections::{HashMap, HashSet};

use jiff::Timestamp;

use crate::remark::{Item, Remark};

/// Snapshots of the same thing, taken again and again.
#[derive(Debug, Clone)]
pub(crate) struct Series {
    pub(crate) name: String,
    /// The newest one first.
    pub(crate) snapshots: Vec<Snapshot>,
}

/// One snapshot.
#[derive(Debug, Clone)]
pub(crate) struct Snapshot {
    /// What the user calls it, exactly.
    pub(crate) id: String,
    /// What the tool wants to get to restore it.
    pub(crate) handle: String,
    /// What people call it.
    pub(crate) label: String,
    pub(crate) time: Timestamp,
    /// When the program began to read the files, or shortly before.
    pub(crate) began: Timestamp,
    /// The machine it was made on, when the tool knows.
    pub(crate) host: Option<String>,
    /// The paths that were backed up, as they are written in the list of
    /// files. Empty when the tool does not say.
    pub(crate) roots: Vec<Vec<u8>>,
    /// The number of files, when the tool counted them.
    pub(crate) files: Option<u64>,
    /// The only file, when a single file was backed up.
    pub(crate) single: Option<Entry>,
    /// What went wrong when it was made.
    pub(crate) problems: Vec<Remark>,
}

/// Puts snapshots into series by name.
pub(crate) fn series(snapshots: impl IntoIterator<Item = (String, Snapshot)>) -> Vec<Series> {
    let mut all: Vec<Series> = Vec::new();
    let mut positions: HashMap<String, usize> = HashMap::new();
    for (name, snapshot) in snapshots {
        match positions.entry(name) {
            Slot::Occupied(position) => all[*position.get()].snapshots.push(snapshot),
            Slot::Vacant(slot) => {
                all.push(Series {
                    name: slot.key().clone(),
                    snapshots: vec![snapshot],
                });
                slot.insert(all.len() - 1);
            }
        }
    }
    for series in &mut all {
        series.snapshots.sort_by(|one, other| {
            other
                .time
                .cmp(&one.time)
                .then_with(|| other.id.cmp(&one.id))
        });
    }
    all.sort_by(|one, other| one.name.cmp(&other.name));
    all
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    File,
    Directory,
    Link,
    /// Devices, pipes and sockets.
    Special,
}

/// One name in a snapshot.
#[derive(Debug, Clone)]
pub(crate) struct Entry {
    /// Without a slash at the start.
    pub(crate) path: Box<[u8]>,
    pub(crate) kind: Kind,
    pub(crate) size: u64,
    /// Nanoseconds since 1970, cut to what the tool stores.
    pub(crate) modified: i64,
    /// How the tool finds the content, when that is not the path.
    pub(crate) object: Option<Box<str>>,
}

/// The files of one snapshot, checked so that every path stays below the
/// place it is restored to.
#[derive(Debug, Default)]
pub(crate) struct Listing {
    pub(crate) entries: Vec<Entry>,
    /// Position of every path in `entries`.
    pub(crate) positions: HashMap<Box<[u8]>, usize>,
    pub(crate) problems: Vec<Remark>,
    /// Things worth knowing that are no problem.
    pub(crate) notes: Vec<Remark>,
    /// False when the tool could not read the whole list.
    pub(crate) complete: bool,
    /// Whether the list has the directory that all paths start from.
    pub(crate) has_top: bool,
    /// Whether the tool may restore everything by itself. Not with paths that
    /// were refused.
    pub(crate) safe: bool,
}

impl Listing {
    /// Checks the paths of a list. When a path is there twice, the last one
    /// counts if `last_wins`, as in a tar archive, and is refused otherwise.
    pub(crate) fn new(raw: impl IntoIterator<Item = Entry>, last_wins: bool) -> Self {
        let mut listing = Self {
            complete: true,
            safe: true,
            ..Self::default()
        };
        let mut refused = Vec::new();
        let mut conflicts = HashSet::new();
        for mut entry in raw {
            let Some(path) = clean(&entry.path) else {
                refused.push(entry.path);
                continue;
            };
            if path.is_empty() {
                listing.has_top = true;
                continue;
            }
            entry.path = path;
            let position = listing.entries.len();
            match listing.positions.entry(entry.path.clone()) {
                Slot::Vacant(slot) => {
                    slot.insert(position);
                    listing.entries.push(entry);
                }
                Slot::Occupied(slot) if last_wins => listing.entries[*slot.get()] = entry,
                Slot::Occupied(slot) => {
                    let both = [listing.entries[*slot.get()].kind, entry.kind];
                    if both != [Kind::Directory; 2] {
                        conflicts.insert(entry.path);
                    }
                }
            }
        }
        listing.refuse_below(&conflicts, &mut refused);
        if !refused.is_empty() {
            listing.safe = false;
            listing.problems.push(Remark::about(
                "unsafe_path",
                "names that lead outside of the snapshot or stand for two things, not restored",
                refused.iter().map(Item::new),
            ));
        }
        listing
    }

    /// Refuses the paths that stand for two things, and what lies below them or
    /// below something that is not a directory: restoring it could follow a
    /// link.
    fn refuse_below(&mut self, conflicts: &HashSet<Box<[u8]>>, refused: &mut Vec<Box<[u8]>>) {
        let below: Vec<bool> = self
            .entries
            .iter()
            .map(|entry| {
                conflicts.contains(&entry.path)
                    || parents(&entry.path).any(|parent| {
                        conflicts.contains(parent)
                            || self.positions.get(parent).is_some_and(|position| {
                                self.entries[*position].kind != Kind::Directory
                            })
                    })
            })
            .collect();
        if !below.contains(&true) {
            return;
        }
        let entries = std::mem::take(&mut self.entries);
        self.positions.clear();
        for (entry, below) in entries.into_iter().zip(below) {
            if below {
                refused.push(entry.path);
            } else {
                self.positions
                    .insert(entry.path.clone(), self.entries.len());
                self.entries.push(entry);
            }
        }
    }

    pub(crate) fn get(&self, path: &[u8]) -> Option<&Entry> {
        self.positions
            .get(path)
            .map(|position| &self.entries[*position])
    }

    pub(crate) fn files(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(|entry| entry.kind == Kind::File)
    }

    pub(crate) fn count(&self, kind: Kind) -> u64 {
        self.entries
            .iter()
            .filter(|entry| entry.kind == kind)
            .count() as u64
    }

    pub(crate) fn bytes(&self) -> u64 {
        total(self.files())
    }

    /// The topmost paths of the list, for tools that do not say what was
    /// backed up.
    pub(crate) fn topmost(&self) -> Vec<Vec<u8>> {
        self.entries
            .iter()
            .filter(|entry| !parents(&entry.path).any(|parent| self.positions.contains_key(parent)))
            .map(|entry| entry.path.to_vec())
            .collect()
    }
}

/// The size of files together. A list can claim more than a number holds.
pub(crate) fn total<'a>(files: impl Iterator<Item = &'a Entry>) -> u64 {
    files.fold(0, |total, entry| total.saturating_add(entry.size))
}

/// The directories above a path, the nearest first.
pub(crate) fn parents(path: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut rest = path;
    std::iter::from_fn(move || {
        let slash = rest.iter().rposition(|byte| *byte == b'/')?;
        rest = &rest[..slash];
        Some(rest)
    })
}

/// A path without the slash at its start and without empty or `.` parts, or
/// nothing when it has a `..` or a zero byte.
pub(crate) fn clean(path: &[u8]) -> Option<Box<[u8]>> {
    if path.contains(&0) {
        return None;
    }
    let mut clean = Vec::with_capacity(path.len());
    for name in path.split(|byte| *byte == b'/') {
        match name {
            b"" | b"." => {}
            b".." => return None,
            name => {
                if !clean.is_empty() {
                    clean.push(b'/');
                }
                clean.extend_from_slice(name);
            }
        }
    }
    Some(clean.into_boxed_slice())
}

/// Nanoseconds since 1970. Times that do not fit are cut to the last that does.
pub(crate) fn nanoseconds(time: Timestamp) -> i64 {
    i64::try_from(time.as_nanosecond()).unwrap_or(if time < Timestamp::UNIX_EPOCH {
        i64::MIN
    } else {
        i64::MAX
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::text;

    pub(crate) fn entry(path: &str, kind: Kind, size: u64) -> Entry {
        Entry {
            path: path.as_bytes().into(),
            kind,
            size,
            modified: 0,
            object: None,
        }
    }

    fn paths(listing: &Listing) -> Vec<String> {
        listing
            .entries
            .iter()
            .map(|entry| text::escape(&entry.path))
            .collect()
    }

    #[test]
    fn refuses_paths_that_lead_outside() {
        let raw = ["../a", "b/../../c", "/d/..", "e\0f", "/g", "./h//i"]
            .map(|path| entry(path, Kind::File, 1));
        let listing = Listing::new(raw, false);
        assert_eq!(paths(&listing), ["g", "h/i"]);
        assert_eq!(listing.problems[0].count, 4);
        assert!(!listing.safe);
    }

    #[test]
    fn refuses_what_lies_below_a_link() {
        let listing = Listing::new(
            [
                entry("a", Kind::Directory, 0),
                entry("a/link", Kind::Link, 0),
                entry("a/link/x/passwd", Kind::File, 1),
                entry("a/file", Kind::File, 1),
            ],
            false,
        );
        assert_eq!(paths(&listing), ["a", "a/link", "a/file"]);
        assert_eq!(listing.problems[0].items, [Item::new("a/link/x/passwd")]);
        assert_eq!(listing.positions[&b"a/file"[..]], 2);
    }

    #[test]
    fn a_path_twice_is_refused_or_replaced() {
        let raw = || {
            [
                entry("a", Kind::Directory, 0),
                entry("a", Kind::Link, 0),
                entry("b", Kind::File, 1),
                entry("b", Kind::File, 2),
            ]
        };
        let below = [entry("a/x", Kind::File, 1), entry("c", Kind::File, 1)];
        let strict = Listing::new(raw().into_iter().chain(below), false);
        assert_eq!(strict.problems[0].items, ["a", "b", "a/x"].map(Item::new));
        assert_eq!(paths(&strict), ["c"]);
        let archive = Listing::new(raw(), true);
        assert_eq!(archive.problems, []);
        assert_eq!(archive.get(b"b").unwrap().size, 2);
        assert_eq!(archive.get(b"a").unwrap().kind, Kind::Link);
    }

    #[test]
    fn finds_the_topmost_paths() {
        let raw = ["home/ann", "home/ann/a", "etc", "etc/b/c"]
            .map(|path| entry(path, Kind::Directory, 0));
        assert_eq!(
            Listing::new(raw, false).topmost(),
            [b"home/ann".to_vec(), b"etc".to_vec()]
        );
    }

    #[test]
    fn sorts_snapshots_into_series() {
        let snapshot = |id: &str, second| Snapshot {
            id: id.to_owned(),
            handle: id.to_owned(),
            label: id.to_owned(),
            time: Timestamp::from_second(second).unwrap(),
            began: Timestamp::from_second(second).unwrap(),
            host: None,
            roots: Vec::new(),
            files: None,
            single: None,
            problems: Vec::new(),
        };
        let all = series([
            ("b".to_owned(), snapshot("1", 1)),
            ("a".to_owned(), snapshot("2", 5)),
            ("b".to_owned(), snapshot("3", 9)),
        ]);
        assert_eq!(
            all.iter()
                .map(|series| series.name.as_str())
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert_eq!(all[1].snapshots[0].id, "3");
    }
}
