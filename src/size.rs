//! How large a snapshot is, and what disappeared since the last good one.

use std::collections::{HashMap, HashSet};

use crate::remark::{Item, Remark};
use crate::snapshot::{Listing, parents};
use crate::text;

/// Directories with fewer files come and go.
const FULL_DIRECTORY: u64 = 20;

/// How large a snapshot is that is as it should be.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Size {
    pub(crate) files: u64,
    pub(crate) bytes: u64,
    /// Files below every directory that has more than a few.
    pub(crate) directories: HashMap<Box<[u8]>, u64>,
}

impl Size {
    pub(crate) fn of(listing: &Listing) -> Self {
        let mut directories: HashMap<&[u8], u64> = HashMap::new();
        let mut size = Self::default();
        for file in listing.files() {
            size.files += 1;
            size.bytes = size.bytes.saturating_add(file.size);
            for parent in parents(&file.path) {
                *directories.entry(parent).or_default() += 1;
            }
        }
        size.directories = directories
            .into_iter()
            .filter(|(_, files)| *files >= FULL_DIRECTORY)
            .map(|(path, files)| (path.into(), files))
            .collect();
        size
    }
}

/// A directory with what it held.
pub(crate) fn held(path: &[u8], files: u64) -> Item {
    Item::new(path).with(format!("{} before", text::count(files, "file", "files")))
}

/// What disappeared since the snapshot that is the measure.
#[derive(Debug, Default)]
pub(crate) struct Shrunk {
    pub(crate) problems: Vec<Remark>,
    /// Directories that were removed from the live files too.
    pub(crate) removed: Vec<Item>,
    /// Directories that hold no live file either, and what they held.
    pub(crate) empty: Vec<(Box<[u8]>, u64)>,
}

/// What the live files say about a directory that lost all of its files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Now {
    /// It has files that were there, or there is nobody to ask.
    Filled,
    Empty,
    Removed,
}

/// Looks for the loss of half of everything, or of all that was in one
/// directory. `look` asks the live files about a directory.
pub(crate) fn shrunk(
    listing: &Listing,
    now: &Size,
    before: &Size,
    look: &dyn Fn(&[u8]) -> Now,
) -> Shrunk {
    let mut shrunk = Shrunk::default();
    if now.files < before.files.div_ceil(2) || now.bytes < before.bytes.div_ceil(2) {
        let message = format!(
            "the snapshot has {}, {}, and was {}, {} before",
            text::count(now.files, "file", "files"),
            text::size(now.bytes),
            text::count(before.files, "file", "files"),
            text::size(before.bytes)
        );
        let remark = Remark::new("shrunk", message);
        shrunk.problems.push(remark.accepted_by("--accept-smaller"));
    }
    let filled: HashSet<&[u8]> = listing
        .files()
        .flat_map(|entry| parents(&entry.path))
        .collect();
    let is_lost = |path: &[u8]| !filled.contains(path) && before.directories.contains_key(path);
    let mut topmost: Vec<(&[u8], u64)> = before
        .directories
        .iter()
        .map(|(path, files)| (&**path, *files))
        .filter(|(path, _)| is_lost(path) && !parents(path).any(is_lost))
        .collect();
    topmost.sort_unstable();
    // Where the directory above is gone too, a whole disk may be missing.
    let is_listed = |path: &[u8]| listing.positions.contains_key(path);
    let is_above_listed = |path: &[u8]| parents(path).next().map_or(listing.has_top, is_listed);
    let (mut emptied, mut lost) = (Vec::new(), Vec::new());
    for (path, files) in topmost {
        let item = held(path, files);
        match look(path) {
            Now::Empty => shrunk.empty.push((path.into(), files)),
            Now::Removed if !is_listed(path) && is_above_listed(path) => {
                shrunk.removed.push(item);
            }
            _ if is_listed(path) => emptied.push(item),
            _ => lost.push(item),
        }
    }
    for (kind, message, items) in [
        (
            "emptied",
            "directories that held files and are empty now",
            emptied,
        ),
        (
            "lost",
            "directories that held files and are no longer in the snapshot",
            lost,
        ),
    ] {
        if !items.is_empty() {
            let remark = Remark::about(kind, message, items);
            shrunk.problems.push(remark.accepted_by("--accept-smaller"));
        }
    }
    shrunk
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::tests::entry;
    use crate::snapshot::{Kind, Twice};

    #[test]
    fn counts_the_files_of_full_directories() {
        let files =
            (0..25).map(|number| entry(&format!("a/{}/f{number}", number % 2), Kind::File, 2));
        let size = Size::of(&Listing::new(files, Twice::Refuse));
        assert_eq!((size.files, size.bytes), (25, 50));
        assert_eq!(
            size.directories,
            HashMap::from([(Box::from(&b"a"[..]), 25)])
        );
    }

    #[test]
    fn half_of_everything_or_all_of_a_directory_is_missed() {
        let listing = |files: u32, more: &[&str]| {
            let files = (0..files).map(|number| entry(&format!("a/b/f{number}"), Kind::File, 2));
            let directories = more.iter().map(|path| entry(path, Kind::Directory, 0));
            Listing::new(
                directories.chain(files).chain([entry("x", Kind::File, 60)]),
                Twice::Refuse,
            )
        };
        let before = Size::of(&listing(39, &[]));
        let kinds = |now: &Listing| {
            shrunk(now, &Size::of(now), &before, &|_| Now::Filled)
                .problems
                .iter()
                .map(|remark| remark.kind)
                .collect::<Vec<_>>()
        };
        assert_eq!(kinds(&listing(39, &["a", "a/b"])), [] as [&str; 0]);
        assert_eq!(kinds(&listing(19, &["a", "a/b"])), [] as [&str; 0]);
        assert_eq!(kinds(&listing(18, &["a", "a/b"])), ["shrunk"]);
        let empty = listing(0, &["a", "a/b"]);
        let found = shrunk(&empty, &Size::of(&empty), &before, &|_| Now::Filled).problems;
        assert_eq!(found[1].items, [Item::new("a").with("39 files before")]);
        assert_eq!(kinds(&listing(0, &["y"])), ["shrunk", "lost"]);
        let looks = |now: &Listing| shrunk(now, &Size::of(now), &before, &|_| Now::Removed);
        let above = [entry("a", Kind::Directory, 0), entry("a/x", Kind::File, 90)];
        let removed = looks(&Listing::new(above, Twice::Refuse)).removed;
        assert_eq!(removed, [Item::new("a/b").with("39 files before")]);
        assert_eq!(looks(&listing(0, &["y"])).removed, []);
    }
}
