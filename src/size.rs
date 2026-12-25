//! How large a snapshot is, and what disappeared since the last good one.

use std::collections::{HashMap, HashSet};

use crate::record::{Key, path_key};
use crate::remark::{Item, Remark};
use crate::snapshot::{Kind, Listing, parents};
use crate::text;

/// Directories with fewer files come and go.
const FULL_DIRECTORY: u64 = 20;

/// How large a snapshot is that is as it should be.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Size {
    pub(crate) files: u64,
    pub(crate) bytes: u64,
    /// Files below every directory that has more than a few.
    pub(crate) directories: HashMap<Key, u64>,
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
            .map(|(path, files)| (path_key(path), files))
            .collect();
        size
    }
}

/// What disappeared since the snapshot that is the measure: half of
/// everything, or all that was in a directory that is still there.
pub(crate) fn shrunk(listing: &Listing, now: &Size, before: &Size) -> Vec<Remark> {
    let mut problems = Vec::new();
    if now.files < before.files.div_ceil(2) || now.bytes < before.bytes.div_ceil(2) {
        let message = format!(
            "the snapshot has {}, {}, and was {}, {} before",
            text::count(now.files, "file", "files"),
            text::size(now.bytes),
            text::count(before.files, "file", "files"),
            text::size(before.bytes)
        );
        problems.push(Remark::new("shrunk", message).accepted_by("--accept-smaller"));
    }
    let filled: HashSet<&[u8]> = listing
        .files()
        .flat_map(|entry| parents(&entry.path))
        .collect();
    let is_emptied =
        |path: &[u8]| !filled.contains(path) && before.directories.contains_key(&path_key(path));
    let mut emptied: Vec<Item> = listing
        .entries
        .iter()
        .filter(|entry| entry.kind == Kind::Directory && is_emptied(&entry.path))
        .filter(|entry| !parents(&entry.path).any(is_emptied))
        .map(|entry| {
            let files = before
                .directories
                .get(&path_key(&entry.path))
                .copied()
                .unwrap_or(0);
            Item::new(&entry.path).with(format!("{} before", text::count(files, "file", "files")))
        })
        .collect();
    if !emptied.is_empty() {
        emptied.sort_by(|one, other| one.name.cmp(&other.name));
        let remark = Remark::about(
            "emptied",
            "directories that held files and are empty now",
            emptied,
        );
        problems.push(remark.accepted_by("--accept-smaller"));
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::tests::entry;

    #[test]
    fn counts_the_files_of_full_directories() {
        let files =
            (0..25).map(|number| entry(&format!("a/{}/f{number}", number % 2), Kind::File, 2));
        let size = Size::of(&Listing::new(files, false));
        assert_eq!((size.files, size.bytes), (25, 50));
        assert_eq!(size.directories, HashMap::from([(path_key(b"a"), 25)]));
    }

    #[test]
    fn half_of_everything_or_all_of_a_directory_is_missed() {
        let listing = |files: u32, more: &[&str]| {
            let files = (0..files).map(|number| entry(&format!("a/b/f{number}"), Kind::File, 2));
            let directories = more.iter().map(|path| entry(path, Kind::Directory, 0));
            Listing::new(
                directories.chain(files).chain([entry("x", Kind::File, 60)]),
                false,
            )
        };
        let before = Size::of(&listing(39, &[]));
        let kinds = |now: &Listing| {
            shrunk(now, &Size::of(now), &before)
                .iter()
                .map(|remark| remark.kind)
                .collect::<Vec<_>>()
        };
        assert_eq!(kinds(&listing(39, &["a", "a/b"])), [] as [&str; 0]);
        assert_eq!(kinds(&listing(19, &["a", "a/b"])), [] as [&str; 0]);
        assert_eq!(kinds(&listing(18, &["a", "a/b"])), ["shrunk"]);
        let empty = listing(0, &["a", "a/b"]);
        let found = shrunk(&empty, &Size::of(&empty), &before);
        assert_eq!(found[1].items, [Item::new("a").with("39 files before")]);
        assert_eq!(kinds(&listing(0, &["y"])), ["shrunk"]);
    }
}
