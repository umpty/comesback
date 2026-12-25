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
use crate::remark::Remark;
use crate::snapshot::Entry;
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
    pub(crate) unreadable: Vec<String>,
}

/// The live files.
#[derive(Debug)]
pub(crate) struct Live {
    /// The directory that the paths of the snapshot start from.
    pub(crate) root: PathBuf,
    /// When the snapshot was made, in nanoseconds since 1970.
    pub(crate) since: i64,
}

enum Fault {
    Missing,
    NotAFile,
    Size { found: u64 },
    Unreadable(io::Error),
    Differs,
    Damaged(String),
}

enum Beside {
    Equal,
    Differs,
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
            Beside::Changed => result.changed += 1,
            Beside::Gone => result.gone += 1,
            Beside::Unreadable(error) => {
                result.alone += 1;
                result
                    .unreadable
                    .push(format!("{}: {error}", text::escape(&entry.path)));
            }
            Beside::Alone | Beside::Differs => result.alone += 1,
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
    let list = |kind, message: &str, line: &dyn Fn(&Entry, &Fault) -> Option<String>| {
        let lines: Vec<String> = faults
            .iter()
            .filter_map(|(entry, fault)| line(entry, fault))
            .collect();
        (!lines.is_empty()).then(|| Remark::about(kind, message, lines))
    };
    let name = |entry: &Entry| text::escape(&entry.path);
    [
        list(
            "damaged",
            "files damaged in the repository",
            &|entry, fault| match fault {
                Fault::Damaged(message) => Some(format!("{}: {message}", name(entry))),
                _ => None,
            },
        ),
        list(
            "not_restored",
            "files that did not come back",
            &|entry, fault| match fault {
                Fault::Missing => Some(name(entry)),
                Fault::NotAFile => Some(format!("{}: something else than a file", name(entry))),
                _ => None,
            },
        ),
        list(
            "wrong_size",
            "files that came back with another size than the snapshot says",
            &|entry, fault| match fault {
                Fault::Size { found } => Some(format!(
                    "{}: {} instead of {}",
                    name(entry),
                    text::size(*found),
                    text::size(entry.size)
                )),
                _ => None,
            },
        ),
        list(
            "unreadable",
            "restored files that cannot be read",
            &|entry, fault| match fault {
                Fault::Unreadable(error) => Some(format!("{}: {error}", name(entry))),
                _ => None,
            },
        ),
        list(
            "differs",
            "files that differ from the live ones, though size and date are the same",
            &|entry, fault| matches!(fault, Fault::Differs).then(|| name(entry)),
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
    let (mut beside, mut other) =
        match live.map(|live| open_live(&live.root, path, entry, precision)) {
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
        if let Some((file, _)) = &mut other {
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
    if let (Some((file, before)), Some(live)) = (other, live) {
        let after = file
            .metadata()
            .map_or_else(|_| Default::default(), |after| state(&after));
        let touched = before
            .ctime()
            .saturating_mul(SECOND)
            .saturating_add(before.ctime_nsec())
            >= live.since;
        // A coarse date can stay the same in a file that was changed since. Then
        // the change shows in the time of the inode only.
        if after != state(&before)
            || matches!(beside, Beside::Differs) && precision >= SECOND && touched
        {
            beside = Beside::Changed;
        }
    }
    Ok(Ok(beside))
}

fn open_live(
    root: &Path,
    path: &[u8],
    entry: &Entry,
    precision: i64,
) -> Result<(File, Metadata), Beside> {
    let path = root.join(OsStr::from_bytes(path));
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
    let same = |metadata: &Metadata| {
        metadata.is_file()
            && metadata.len() == entry.size
            && modified(metadata).abs_diff(entry.modified) < precision.unsigned_abs()
    };
    if !same(&metadata) {
        return Err(Beside::Changed);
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
        Ok((metadata, file)) if same(&metadata) => Ok((file, metadata)),
        Ok(_) => Err(Beside::Changed),
        Err(error) => Err(Beside::Unreadable(error)),
    }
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
