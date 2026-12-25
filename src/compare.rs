//! Restored files against the list of the snapshot and against the live files.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{File, Metadata};
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use rustix::fs::OFlags;

use crate::children::{Children, Stop};
use crate::live::born;
use crate::record::{Change, Key, file_key, path_key};
use crate::remark::{Item, Remark};
use crate::snapshot::{Entry, parents};
use crate::source::{Restored, Source};
use crate::text;
use crate::tree::Tree;

const BLOCK: usize = 1 << 20;
const SECOND: i64 = 1_000_000_000;

/// What became of the restored files.
#[derive(Debug, Default)]
pub(crate) struct Compared<'a> {
    pub(crate) equal: u64,
    pub(crate) changed: u64,
    pub(crate) gone: u64,
    /// Restored, and there was no live file to compare with or it could not be
    /// read.
    pub(crate) alone: u64,
    pub(crate) good: Vec<&'a Entry>,
    pub(crate) bad: Vec<&'a Entry>,
    /// Neither: the program had an error without saying where.
    pub(crate) doubtful: Vec<&'a Entry>,
    /// Not there, after such an error.
    pub(crate) unreached: Vec<&'a Entry>,
    pub(crate) problems: Vec<Remark>,
    pub(crate) unreadable: Vec<Item>,
    /// Not the live files, though those are older, below a changed directory.
    pub(crate) unsettled: Vec<Item>,
    /// The live version of every file that is another one now.
    pub(crate) changes: Vec<(Key, Change)>,
}

/// The live files.
#[derive(Debug)]
pub(crate) struct Live {
    /// The directory that the paths of the snapshot start from.
    pub(crate) root: PathBuf,
    /// When the snapshot was made, in nanoseconds since 1970.
    pub(crate) since: i64,
    /// What was not touched after this was there, as it is now, when the backup
    /// began.
    pub(crate) began: i64,
    /// The directories above everything that was backed up.
    pub(crate) above: HashSet<Vec<u8>>,
}

impl Live {
    /// The last moment at which a file, or a directory above it, was changed.
    fn touched(&self, path: &[u8], metadata: &Metadata) -> i64 {
        let own = modified(metadata).max(changed(metadata));
        let above = parents(path).chain([&b""[..]]);
        above.map(|parent| self.renamed(parent)).fold(own, i64::max)
    }

    /// Whether a directory above a path, or the path itself when it is one, was
    /// changed after a time. A rename shows in the directory only, and so does
    /// a new file in it.
    pub(crate) fn is_below_changed(&self, path: &[u8], since: i64) -> bool {
        let above = parents(path).chain([&b""[..]]);
        above
            .map(|parent| self.renamed(parent))
            .any(|time| time >= since)
    }

    /// When a directory last got its name, at the latest.
    ///
    /// A new entry changes both dates of a directory, and a rename only one.
    /// Above the backup, where others add and remove entries all day, only a
    /// rename counts. In the backup both do: a file may have been added after
    /// the rename.
    fn renamed(&self, path: &[u8]) -> i64 {
        let is_above = self.above.contains(path);
        let path = self.root.join(OsStr::from_bytes(path));
        let date = |found: io::Result<Metadata>| match found {
            Ok(found) if is_above && changed(&found) <= modified(&found) => i64::MIN,
            Ok(found) => changed(&found),
            Err(_) => i64::MAX,
        };
        date(path.symlink_metadata()).max(date(path.metadata()))
    }

    /// Whether a directory is there, and no file below it was when the snapshot
    /// was made. New ones may have come since.
    pub(crate) fn was_empty(&self, path: &[u8]) -> bool {
        let mut pending = vec![self.root.join(OsStr::from_bytes(path))];
        while let Some(directory) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(directory) else {
                return false;
            };
            for entry in entries {
                let found = entry.and_then(|entry| Ok((entry.file_type()?, entry)));
                let Ok((kind, entry)) = found else {
                    return false;
                };
                if kind.is_dir() {
                    pending.push(entry.path());
                } else if born(&entry.path()).is_none_or(|born| born < self.since) {
                    return false;
                }
            }
        }
        true
    }

    /// A live file as it is now.
    pub(crate) fn look(&self, path: &[u8]) -> Option<Metadata> {
        let metadata = self.root.join(OsStr::from_bytes(path)).symlink_metadata();
        metadata.ok().filter(Metadata::is_file)
    }

    /// Whether a directory is not there now. A name that the tool cannot tell
    /// exactly says nothing.
    pub(crate) fn is_removed(&self, path: &[u8]) -> bool {
        let is_exact = std::str::from_utf8(path)
            .is_ok_and(|path| !path.contains(['?', char::REPLACEMENT_CHARACTER]));
        let found = self.root.join(OsStr::from_bytes(path)).symlink_metadata();
        is_exact && found.is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
    }
}

/// A live file next to a restored one.
struct Beheld {
    file: File,
    metadata: Metadata,
    /// Whether size and date are those of the snapshot.
    is_same: bool,
}

enum Fault {
    Missing,
    NotAFile,
    Size { found: u64 },
    Unreadable(io::Error),
    Differs,
    Stale,
    Damaged(String),
}

enum Beside {
    Equal,
    Differs,
    /// Another file, though the live one is older than the backup.
    Stale,
    /// The same, below a directory that changed since. The live file may have
    /// had another path.
    Unsettled,
    Changed,
    Gone,
    Unreadable(io::Error),
    Alone,
}

/// Looks at every chosen file in `target`.
pub(crate) fn compare<'a>(
    source: &dyn Source,
    chosen: &[&'a Entry],
    restored: &Restored,
    target: &Path,
    live: Option<&Live>,
    children: &Children,
) -> Result<Compared<'a>, Stop> {
    let mut tree = Tree::open(target).map_err(Stop::io("cannot open the restored files"))?;
    let mut names: HashMap<Vec<u8>, (Vec<u8>, bool)> = HashMap::new();
    for found in tree
        .own_files()
        .map_err(Stop::io("cannot look at the restored files"))?
    {
        let listed = source.listed_name(&found.path).into_owned();
        names.insert(listed, (found.path, found.is_file));
    }
    let known: HashSet<&[u8]> = chosen.iter().map(|entry| &*entry.path).collect();
    let stray = restored
        .damaged
        .iter()
        .find(|(path, _)| !known.contains(&***path));
    let trouble = restored
        .trouble
        .clone()
        .or_else(|| stray.map(|(path, message)| format!("{}: {message}", text::escape(path))));
    let mut result = Compared::default();
    let mut faults: Vec<(&Entry, Fault)> = Vec::new();
    for entry in chosen {
        children.go_on()?;
        let checked = match (restored.damaged.get(&entry.path), names.get(&*entry.path)) {
            (Some(message), _) => Err(Fault::Damaged(message.clone())),
            (None, None) if trouble.is_some() => {
                result.unreached.push(entry);
                continue;
            }
            (None, None) => Err(Fault::Missing),
            (None, Some((_, false))) => Err(Fault::NotAFile),
            (None, Some((path, true))) => {
                check(&mut tree, path, entry, live, source.precision(), children)?
            }
        };
        let beside = match checked {
            Ok(Beside::Differs) => {
                faults.push((entry, Fault::Differs));
                result.bad.push(entry);
                continue;
            }
            Ok(Beside::Stale) => {
                faults.push((entry, Fault::Stale));
                result.bad.push(entry);
                continue;
            }
            Err(fault) => {
                faults.push((entry, fault));
                result.bad.push(entry);
                continue;
            }
            Ok(beside) => beside,
        };
        if trouble.is_some() && !matches!(beside, Beside::Equal) {
            result.doubtful.push(entry);
            continue;
        }
        result.good.push(entry);
        match beside {
            Beside::Equal => result.equal += 1,
            Beside::Changed | Beside::Unsettled => {
                result.changed += 1;
                if matches!(beside, Beside::Unsettled) {
                    result.unsettled.push(Item::new(&entry.path));
                }
                if let Some((live, now)) =
                    live.and_then(|live| Some((live, live.look(&entry.path)?)))
                {
                    let change = Change {
                        version: file_key(entry),
                        modified: modified(&now),
                        touched: live.touched(&entry.path, &now),
                    };
                    result.changes.push((path_key(&entry.path), change));
                }
            }
            Beside::Gone => result.gone += 1,
            Beside::Unreadable(error) => {
                result.alone += 1;
                result
                    .unreadable
                    .push(Item::new(&entry.path).with(error.to_string()));
            }
            Beside::Alone | Beside::Differs | Beside::Stale => result.alone += 1,
        }
    }
    if let Some(trouble) = trouble {
        result.problems.push(Remark::new(
            "restore_error",
            format!("the restore ended with an error. {trouble}"),
        ));
    }
    result.problems.extend(in_words(&faults));
    Ok(result)
}

fn in_words(faults: &[(&Entry, Fault)]) -> Vec<Remark> {
    let list = |kind, message: &str, line: &dyn Fn(&Entry, &Fault) -> Option<Item>| {
        let lines: Vec<Item> = faults
            .iter()
            .filter_map(|(entry, fault)| line(entry, fault))
            .collect();
        (!lines.is_empty()).then(|| Remark::about(kind, message, lines))
    };
    let name = |entry: &Entry| Item::new(&entry.path);
    [
        list(
            "damaged",
            "files damaged in the repository",
            &|entry, fault| match fault {
                Fault::Damaged(message) => Some(name(entry).with(message)),
                _ => None,
            },
        ),
        list(
            "not_restored",
            "files that did not come back",
            &|entry, fault| match fault {
                Fault::Missing => Some(name(entry)),
                Fault::NotAFile => Some(name(entry).with("something else than a file")),
                _ => None,
            },
        ),
        list(
            "wrong_size",
            "files that came back with another size than the snapshot says",
            &|entry, fault| match fault {
                Fault::Size { found } => Some(name(entry).with(format!(
                    "{} instead of {}",
                    text::size(*found),
                    text::size(entry.size)
                ))),
                _ => None,
            },
        ),
        list(
            "unreadable",
            "restored files that cannot be read",
            &|entry, fault| match fault {
                Fault::Unreadable(error) => Some(name(entry).with(error.to_string())),
                _ => None,
            },
        ),
        list(
            "differs",
            "files that differ from the live ones, though size and date are the same",
            &|entry, fault| matches!(fault, Fault::Differs).then(|| name(entry)),
        ),
        list(
            "stale",
            "files that are not the live ones, though those did not change since before the backup",
            &|entry, fault| matches!(fault, Fault::Stale).then(|| name(entry)),
        ),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Reads one restored file to its end, next to the live one when that is still
/// the file that was backed up.
fn check(
    tree: &mut Tree,
    path: &[u8],
    entry: &Entry,
    live: Option<&Live>,
    precision: i64,
    children: &Children,
) -> Result<Result<Beside, Fault>, Stop> {
    let mut restored = match tree.own_file(path) {
        Ok(file) => file,
        Err(error) => return Ok(Err(Fault::Unreadable(error))),
    };
    let live = live.filter(|live| !is_rebuilt(live, path));
    let (mut beside, mut other) = match live.map(|live| open_live(live, path, entry, precision)) {
        None => (Beside::Alone, None),
        Some(Ok(opened)) => (Beside::Equal, Some(opened)),
        Some(Err(beside)) => (beside, None),
    };
    let (mut block, mut live_block) = (vec![0; BLOCK], vec![0; BLOCK]);
    let mut size = 0;
    loop {
        children.go_on()?;
        let read = match read_full(&mut restored, &mut block) {
            Ok(read) => read,
            Err(error) => return Ok(Err(Fault::Unreadable(error))),
        };
        size += read as u64;
        if let Some(Beheld { file, .. }) = &mut other {
            match read_full(file, &mut live_block) {
                Ok(count) if live_block[..count] == block[..read] => {}
                Ok(_) => beside = Beside::Differs,
                Err(error) => {
                    beside = Beside::Unreadable(error);
                    other = None;
                }
            }
        }
        if read < BLOCK {
            break;
        }
    }
    if size != entry.size {
        return Ok(Err(Fault::Size { found: size }));
    }
    if let (Some(beheld), Some(live)) = (other, live) {
        let before = &beheld.metadata;
        let after = beheld.file.metadata();
        let is_untouched = after.is_ok_and(|after| state(&after) == state(before));
        let is_different = matches!(beside, Beside::Differs);
        // A coarse date can stay the same in a file that was changed since. Then
        // the change shows in the time of the inode only.
        let is_unclear = precision >= SECOND && changed(before) >= live.since;
        if !is_untouched || is_different && is_unclear {
            beside = Beside::Changed;
        } else if is_different && !beheld.is_same {
            beside = Beside::Stale;
        }
    }
    Ok(Ok(beside))
}

/// SQLite makes this file anew from the log beside it, and writes to it without
/// a trace in its date.
fn is_rebuilt(live: &Live, path: &[u8]) -> bool {
    path.strip_suffix(b"-shm")
        .is_some_and(|database| live.look(database).is_some())
}

fn open_live(live: &Live, name: &[u8], entry: &Entry, precision: i64) -> Result<Beheld, Beside> {
    let path = live.root.join(OsStr::from_bytes(name));
    let metadata = match path.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Err(Beside::Gone);
        }
        Err(error) => return Err(Beside::Unreadable(error)),
    };
    let is_same = metadata.is_file() && is_version(entry, &metadata, precision);
    if !is_same {
        if modified(&metadata).max(changed(&metadata)) >= live.began {
            return Err(Beside::Changed);
        }
        if live.is_below_changed(name, live.began) {
            return Err(Beside::Unsettled);
        }
        if !metadata.is_file() || metadata.len() != entry.size {
            return Err(Beside::Stale);
        }
    }
    if !is_on_disk(&metadata) {
        return Err(Beside::Unreadable(io::Error::other(
            "stored in the cloud and not on this disk",
        )));
    }
    let flags = (OFlags::NOFOLLOW | OFlags::NONBLOCK).bits().cast_signed();
    let opened = File::options()
        .read(true)
        .custom_flags(flags)
        .open(&path)
        .and_then(|file| Ok((file.metadata()?, file)));
    match opened {
        Ok((now, file)) if state(&now) == state(&metadata) => Ok(Beheld {
            file,
            metadata,
            is_same,
        }),
        Ok(_) => Err(Beside::Changed),
        Err(error) => Err(Beside::Unreadable(error)),
    }
}

/// Whether size and date of a file are those in the snapshot.
pub(crate) fn is_version(entry: &Entry, metadata: &Metadata, precision: i64) -> bool {
    metadata.len() == entry.size
        && modified(metadata).abs_diff(entry.modified) < precision.unsigned_abs()
}

fn state(metadata: &Metadata) -> (u64, i64, i64, i64) {
    (
        metadata.len(),
        modified(metadata),
        metadata.ctime(),
        metadata.ctime_nsec(),
    )
}

pub(crate) fn modified(metadata: &Metadata) -> i64 {
    metadata
        .mtime()
        .saturating_mul(SECOND)
        .saturating_add(metadata.mtime_nsec())
}

pub(crate) fn changed(metadata: &Metadata) -> i64 {
    metadata
        .ctime()
        .saturating_mul(SECOND)
        .saturating_add(metadata.ctime_nsec())
}

#[cfg(target_os = "macos")]
fn is_on_disk(metadata: &Metadata) -> bool {
    const DATALESS: u32 = 0x4000_0000;
    std::os::macos::fs::MetadataExt::st_flags(metadata) & DATALESS == 0
}

#[cfg(not(target_os = "macos"))]
fn is_on_disk(_: &Metadata) -> bool {
    true
}

fn read_full(file: &mut File, block: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < block.len() {
        match file.read(&mut block[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}
