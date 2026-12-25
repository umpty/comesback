//! Plain directories: a mirror made by rsync, or a mounted snapshot.

use std::borrow::Cow;
use std::ffi::OsString;
use std::fs::{self, Metadata};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Instant;

use jiff::Timestamp;

use super::newest::{Place, timestamp};
use super::{Choice, Inventory, Restored, Source, Tools};
use crate::children::Stop;
use crate::compare::modified;
use crate::remark::{Item, Remark};
use crate::snapshot::{Entry, Kind, Listing, Snapshot, Twice, nanoseconds, series};
use crate::tree::Tree;

const SECOND: i64 = 1_000_000_000;

#[derive(Debug)]
pub(crate) struct Directory {
    place: Place,
}

impl Directory {
    pub(crate) fn new(directory: Option<OsString>) -> Result<Self, Stop> {
        Ok(Self {
            place: Place::new(directory, "directory")?,
        })
    }
}

/// Everything below a directory, and what could not be read.
fn walk(root: &Path, tools: &Tools) -> Result<(Vec<Entry>, Vec<Item>), Stop> {
    let top = Entry {
        path: Box::default(),
        kind: Kind::Directory,
        size: 0,
        modified: 0,
        object: None,
    };
    let (mut entries, mut unreadable) = (vec![top], Vec::new());
    let mut pending: Vec<(PathBuf, Vec<u8>)> = vec![(root.to_owned(), Vec::new())];
    while let Some((directory, name)) = pending.pop() {
        tools.children.go_on()?;
        let mut read = || -> io::Result<()> {
            for entry in fs::read_dir(&directory)? {
                let entry = entry?;
                let metadata = entry.metadata()?;
                let mut path = name.clone();
                if !path.is_empty() {
                    path.push(b'/');
                }
                path.extend_from_slice(entry.file_name().as_bytes());
                let kind = if metadata.is_dir() {
                    pending.push((entry.path(), path.clone()));
                    Kind::Directory
                } else if metadata.is_file() {
                    Kind::File
                } else if metadata.is_symlink() {
                    Kind::Link
                } else {
                    Kind::Special
                };
                entries.push(Entry {
                    path: path.into(),
                    kind,
                    size: metadata.len(),
                    modified: modified(&metadata),
                    object: None,
                });
            }
            Ok(())
        };
        if let Err(error) = read() {
            unreadable.push(Item::new(directory.as_os_str().as_bytes()).with(error.to_string()));
        }
    }
    Ok((entries, unreadable))
}

impl Source for Directory {
    fn name(&self) -> String {
        self.place.name()
    }

    /// Not every file system stores more than every second second.
    fn precision(&self) -> i64 {
        2 * SECOND
    }

    fn inventory(&self, tools: &Tools) -> Result<Inventory, Stop> {
        let mut series = series(self.place.find(Metadata::is_dir)?);
        // A copy keeps the dates of what it copies, so the newest file tells
        // when it was made, or at least when it was not yet made.
        if let Some(newest) = series
            .first_mut()
            .and_then(|series| series.snapshots.first_mut())
        {
            let now = nanoseconds(Timestamp::now());
            let (entries, _) = walk(Path::new(&newest.handle), tools)?;
            let files = entries
                .iter()
                .filter(|entry| entry.kind == Kind::File && entry.modified <= now);
            newest.roots = vec![Vec::new()];
            if let Some(last) = files.map(|entry| entry.modified).max() {
                newest.time = newest.time.max(timestamp(last));
                newest.began = newest.time;
            }
        }
        Ok(Inventory {
            series,
            ..Inventory::default()
        })
    }

    fn list(&self, snapshot: &Snapshot, tools: &Tools) -> Result<Listing, Stop> {
        let (entries, unreadable) = walk(Path::new(&snapshot.handle), tools)?;
        let mut listing = Listing::new(entries, Twice::Refuse);
        if !unreadable.is_empty() {
            listing.complete = false;
            listing.problems.push(Remark::about(
                "unreadable_list",
                "directories of the backup that cannot be read",
                unreadable,
            ));
        }
        Ok(listing)
    }

    fn restore(
        &self,
        snapshot: &Snapshot,
        listing: &Listing,
        choice: Choice,
        target: &Path,
        tools: &Tools,
    ) -> Result<Restored, Stop> {
        let failed = || Stop::io("cannot open the directory to restore into");
        let mut from = Tree::open_followed(Path::new(&snapshot.handle)).map_err(failed())?;
        let mut to = Tree::open(target).map_err(failed())?;
        let mut restored = Restored::default();
        let started = Instant::now();
        let mut copy = |entry: &Entry| -> Result<(), Stop> {
            tools.children.go_on()?;
            let copied = from.file(&entry.path).and_then(|mut file| {
                if !file.metadata()?.is_file() {
                    return Err(io::Error::other("it is no longer a file"));
                }
                io::copy(&mut file, &mut to.create(&entry.path)?)
            });
            if let Err(error) = copied {
                restored
                    .damaged
                    .insert(entry.path.clone(), error.to_string());
            }
            Ok(())
        };
        match choice {
            Choice::Everything => listing.files().try_for_each(&mut copy)?,
            Choice::Files(files) => files.iter().try_for_each(|entry| copy(entry))?,
        }
        restored.took = started.elapsed();
        Ok(restored)
    }

    fn listed_name<'a>(&self, restored: &'a [u8]) -> Cow<'a, [u8]> {
        Cow::Borrowed(restored)
    }

    fn is_repository(&self, path: &Path) -> bool {
        self.place.matches(path)
    }

    fn has_checksums(&self) -> bool {
        false
    }
}
