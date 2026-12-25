//! Live files that should be in the snapshot and are not.

use std::collections::HashSet;
use std::fs::{self, Metadata};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use crate::children::{Children, Stop};
use crate::compare::{Live, changed, modified};
use crate::pattern::Pattern;
use crate::record::{Key, path_key};
use crate::remark::{Item, Remark};
use crate::snapshot::{Kind, Listing, parents};
use crate::text;

/// What stays unproven until somebody acts.
const LASTING: [&str; 2] = ["absent", "live_unreadable"];
const CACHE_TAG: &str = "CACHEDIR.TAG";
const CACHE_SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";

/// What the live files say about the snapshot.
#[derive(Debug, Default)]
pub(crate) struct Missing {
    pub(crate) problems: Vec<Remark>,
    pub(crate) notes: Vec<Remark>,
    /// Every path that is missing, and that nothing else explains.
    pub(crate) paths: Vec<Key>,
}

/// Where to look and what to leave out.
pub(crate) struct Search<'a> {
    pub(crate) live: &'a Live,
    /// The paths that were backed up, as in the list of files.
    pub(crate) roots: &'a [Vec<u8>],
    pub(crate) listing: &'a Listing,
    /// What the user knows to be missing.
    pub(crate) expected: &'a [Pattern],
    /// Paths that no backup is expected to hold, such as the repository.
    pub(crate) is_ignored: &'a dyn Fn(&Path) -> bool,
    /// Whether a path was missing in another snapshot already.
    pub(crate) was_missing: &'a dyn Fn(&Key) -> bool,
}

/// Files below one path that is not in the snapshot.
#[derive(Debug, Default)]
struct Group {
    /// Files that were surely there when the snapshot was made.
    old: u64,
    /// Files that were there, or were moved or changed since.
    unclear: u64,
    new: u64,
    bytes: u64,
}

#[derive(Debug, Default)]
struct Totals {
    old: Vec<Item>,
    /// Missing in a second snapshot.
    again: Vec<Item>,
    unclear: Vec<Item>,
    paths: Vec<Key>,
    new: u64,
    expected: u64,
    caches: Vec<Item>,
    unreadable: Vec<Item>,
    volatile: Vec<Item>,
    /// Paths that were backed up and are not here now.
    absent: Vec<Item>,
}

impl Search<'_> {
    /// Walks the live files of every path that was backed up.
    pub(crate) fn run(&self, children: &Children) -> Result<Missing, Stop> {
        let mut totals = Totals::default();
        let mut seen = HashSet::new();
        let filled: HashSet<&[u8]> = self
            .listing
            .entries
            .iter()
            .filter_map(|entry| parents(&entry.path).next())
            .collect();
        for root in self.roots {
            let path = self.live.root.join(std::ffi::OsStr::from_bytes(root));
            // A path that was given to the backup may be a link, as /home is on
            // some systems. Links below it are not followed.
            let metadata = match fs::metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) => {
                    totals.absent.push(of(&path).with(error.to_string()));
                    continue;
                }
            };
            if metadata.is_dir() && seen.insert((metadata.dev(), metadata.ino())) {
                self.directory(&path, root, metadata.dev(), &filled, &mut totals, children)?;
            }
        }
        Ok(totals.in_words())
    }

    fn directory(
        &self,
        root: &Path,
        listed: &[u8],
        device: u64,
        filled: &HashSet<&[u8]>,
        totals: &mut Totals,
        children: &Children,
    ) -> Result<(), Stop> {
        let mut pending = vec![(root.to_owned(), listed.to_vec(), device)];
        while let Some((directory, listed, device)) = pending.pop() {
            children.go_on()?;
            let entries = match fs::read_dir(&directory) {
                Ok(entries) => entries,
                Err(error) => {
                    totals
                        .unreadable
                        .push(of(&directory).with(error.to_string()));
                    continue;
                }
            };
            for entry in entries {
                let found = entry.and_then(|entry| Ok((entry.metadata()?, entry)));
                let (metadata, entry) = match found {
                    Ok(found) => found,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => {
                        totals
                            .unreadable
                            .push(of(&directory).with(error.to_string()));
                        continue;
                    }
                };
                let path = entry.path();
                if !metadata.is_dir() && !metadata.is_file() || (self.is_ignored)(&path) {
                    continue;
                }
                let mut name = listed.clone();
                if !name.is_empty() {
                    name.push(b'/');
                }
                name.extend_from_slice(entry.file_name().as_bytes());
                if metadata.is_dir() && is_out_of_question(&path, &metadata, device, totals) {
                    continue;
                }
                let known = self.is_listed(&name);
                // A directory that is empty in the snapshot stands for all that is
                // missing in it: a disk that was not mounted, for example.
                if known && metadata.is_dir() && filled.contains(&*name) {
                    pending.push((path, name, metadata.dev()));
                } else if !known || metadata.is_dir() {
                    self.missing(&path, &name, &metadata, totals, children)?;
                }
            }
        }
        Ok(())
    }

    fn is_listed(&self, name: &[u8]) -> bool {
        if self.listing.positions.contains_key(name) {
            return true;
        }
        match String::from_utf8_lossy(name) {
            std::borrow::Cow::Borrowed(_) => false,
            std::borrow::Cow::Owned(lossy) => {
                self.listing.positions.contains_key(lossy.as_bytes())
                    || self
                        .listing
                        .positions
                        .contains_key(lossy.replace('\u{fffd}', "?").as_bytes())
            }
        }
    }

    /// Looks at one path that is not in the snapshot, and at everything below.
    fn missing(
        &self,
        path: &Path,
        name: &[u8],
        metadata: &Metadata,
        totals: &mut Totals,
        children: &Children,
    ) -> Result<(), Stop> {
        let mut group = Group::default();
        let mut expected = 0;
        let is_new = !self.is_listed(name) && born_after(path, self.live.since);
        let covered = |name: &[u8]| self.expected.iter().any(|pattern| pattern.covers(name));
        if metadata.is_file() {
            if covered(name) {
                totals.expected += 1;
                return Ok(());
            }
            group.add(metadata, self.live.since, is_new);
        } else {
            let mut pending = vec![(path.to_owned(), name.to_vec(), is_new, metadata.dev())];
            while let Some((directory, name, is_new, device)) = pending.pop() {
                children.go_on()?;
                if !covered(&name) && is_cache(&directory) {
                    totals.caches.push(of(&directory));
                    continue;
                }
                let entries = match fs::read_dir(&directory) {
                    Ok(entries) => entries,
                    Err(error) => {
                        totals
                            .unreadable
                            .push(of(&directory).with(error.to_string()));
                        continue;
                    }
                };
                for entry in entries.flatten() {
                    let Ok(metadata) = entry.metadata() else {
                        continue;
                    };
                    if (self.is_ignored)(&entry.path()) {
                        continue;
                    }
                    let mut name = name.clone();
                    name.push(b'/');
                    name.extend_from_slice(entry.file_name().as_bytes());
                    let is_new = is_new || born_after(&entry.path(), self.live.since);
                    if metadata.is_dir() {
                        if !is_out_of_question(&entry.path(), &metadata, device, totals) {
                            pending.push((entry.path(), name, is_new, metadata.dev()));
                        }
                    } else if metadata.is_file() {
                        if covered(&name) {
                            expected += 1;
                        } else {
                            group.add(&metadata, self.live.since, is_new);
                        }
                    }
                }
            }
        }
        totals.expected += expected;
        totals.add(path, name, &group, self.was_missing);
        Ok(())
    }
}

/// Skips file systems in memory, and says so.
fn is_out_of_question(path: &Path, metadata: &Metadata, device: u64, totals: &mut Totals) -> bool {
    if metadata.dev() != device && is_volatile(path) {
        totals.volatile.push(of(path));
        return true;
    }
    false
}

impl Group {
    fn add(&mut self, metadata: &Metadata, since: i64, is_new: bool) {
        self.bytes += metadata.len();
        if is_new {
            self.new += 1;
        } else if modified(metadata) < since && changed(metadata) < since {
            self.old += 1;
        } else {
            self.unclear += 1;
        }
    }
}

impl Totals {
    fn add(&mut self, path: &Path, name: &[u8], group: &Group, was_missing: &dyn Fn(&Key) -> bool) {
        let count = group.old + group.unclear + group.new;
        if count == 0 {
            return;
        }
        let what = text::count(count, "file", "files");
        let item = of(path).with(format!("{what}, {}", text::size(group.bytes)));
        if group.old > 0 {
            self.old.push(item);
            return;
        }
        let key = path_key(name);
        let is_again = was_missing(&key);
        self.paths.push(key);
        if is_again {
            self.again.push(item);
        } else if group.unclear > 0 {
            self.unclear.push(item);
        } else {
            self.new += group.new;
        }
    }

    fn in_words(mut self) -> Missing {
        for list in [
            &mut self.old,
            &mut self.again,
            &mut self.unclear,
            &mut self.caches,
            &mut self.unreadable,
            &mut self.volatile,
        ] {
            list.sort_by(|one, other| one.name.cmp(&other.name));
        }
        let mut missing = Missing::default();
        if !self.old.is_empty() {
            let message = "live paths that are not in the snapshot, though they are older";
            let remark = Remark::about("not_in_snapshot", message, self.old);
            missing
                .problems
                .push(remark.accepted_by("--expect-missing PATH"));
        }
        if !self.again.is_empty() {
            let message = "live paths that are missing in a second snapshot";
            let remark = Remark::about("missing_again", message, self.again);
            missing
                .problems
                .push(remark.accepted_by("--expect-missing PATH"));
        }
        missing.paths = self.paths;
        let mut note = |kind, message: &str, lines: Vec<Item>| {
            if !lines.is_empty() {
                let mut remark = Remark::about(kind, message, lines);
                remark.is_lasting = LASTING.contains(&kind);
                missing.notes.push(remark);
            }
        };
        note(
            "moved",
            "live paths that are not in the snapshot, and were moved or changed since",
            self.unclear,
        );
        note(
            "absent",
            "paths of the backup that are not on this machine now, so nothing was compared with them",
            self.absent,
        );
        note(
            "caches",
            "directories that are marked as a cache and not in the snapshot",
            self.caches,
        );
        note(
            "live_unreadable",
            "live directories that could not be searched for missing files",
            self.unreadable,
        );
        note(
            "volatile",
            "file systems in memory, not searched for missing files",
            self.volatile,
        );
        if self.new > 0 {
            missing.notes.push(
                Remark::new(
                    "new",
                    format!("live files that are newer than the snapshot: {}", self.new),
                )
                .counted(self.new),
            );
        }
        if self.expected > 0 {
            missing.notes.push(
                Remark::new(
                    "expected",
                    format!(
                        "live files not in the snapshot, as --expect-missing says: {}",
                        self.expected
                    ),
                )
                .counted(self.expected),
            );
        }
        missing
    }
}

fn of(path: &Path) -> Item {
    Item::new(path.as_os_str().as_bytes())
}

/// Whether something was made after a time. Unknown on file systems that do not
/// store it, and then the answer is no.
fn born_after(path: &Path, time: i64) -> bool {
    born(path).is_some_and(|born| born >= time)
}

/// The standard library knows this in a static program for Linux only when the
/// kernel is asked directly.
#[cfg(target_os = "linux")]
pub(crate) fn born(path: &Path) -> Option<i64> {
    use rustix::fs::{AtFlags, CWD, StatxFlags, statx};
    let found = statx(CWD, path, AtFlags::SYMLINK_NOFOLLOW, StatxFlags::BTIME).ok()?;
    let known = StatxFlags::from_bits_retain(found.stx_mask).contains(StatxFlags::BTIME);
    let time = found.stx_btime;
    known.then(|| {
        time.tv_sec
            .saturating_mul(1_000_000_000)
            .saturating_add(time.tv_nsec.into())
    })
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn born(path: &Path) -> Option<i64> {
    let created = path
        .symlink_metadata()
        .and_then(|metadata| metadata.created())
        .ok()?;
    i64::try_from(
        created
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_nanos(),
    )
    .ok()
}

fn is_cache(directory: &Path) -> bool {
    use std::io::Read;
    let tag = directory.join(CACHE_TAG);
    if !tag
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.is_file())
    {
        return false;
    }
    let mut start = vec![0; CACHE_SIGNATURE.len()];
    fs::File::open(tag)
        .and_then(|mut file| file.read_exact(&mut start))
        .is_ok()
        && start == CACHE_SIGNATURE
}

/// File systems whose files are gone after a restart, such as /proc and /run.
#[cfg(target_os = "linux")]
fn is_volatile(path: &Path) -> bool {
    const PROC: i128 = 0x9fa0;
    const SYSFS: i128 = 0x6265_6572;
    const DEBUGFS: i128 = 0x6462_6720;
    const TRACEFS: i128 = 0x7472_6163;
    const SECURITYFS: i128 = 0x7363_6673;
    const CONFIGFS: i128 = 0x6265_6570;
    const CGROUP: i128 = 0x0027_e0eb;
    const CGROUP2: i128 = 0x6367_7270;
    const BINFMT: i128 = 0x4249_4e4d;
    const DEVPTS: i128 = 0x1cd1;
    const NSFS: i128 = 0x6e73_6673;
    const FUSECTL: i128 = 0x6573_5543;
    const TMPFS: i128 = 0x0102_1994;
    const ALL: [i128; 13] = [
        PROC, SYSFS, DEBUGFS, TRACEFS, SECURITYFS, CONFIGFS, CGROUP, CGROUP2, BINFMT, DEVPTS, NSFS,
        FUSECTL, TMPFS,
    ];
    rustix::fs::statfs(path).is_ok_and(|found| ALL.contains(&i128::from(found.f_type)))
}

#[cfg(not(target_os = "linux"))]
fn is_volatile(path: &Path) -> bool {
    rustix::fs::statfs(path).is_ok_and(|found| {
        let name = found
            .f_fstypename
            .iter()
            .take_while(|byte| **byte != 0)
            .map(|byte| byte.cast_unsigned());
        let name: Vec<u8> = name.collect();
        name == b"devfs" || name == b"autofs"
    })
}

/// The paths to search: what the tool says was backed up, or the topmost
/// directories of the list. Those are returned as a guess, because nobody can
/// tell what else should be next to them.
pub(crate) fn roots(told: &[Vec<u8>], listing: &Listing) -> (Vec<Vec<u8>>, bool) {
    if !told.is_empty() {
        return (told.to_vec(), false);
    }
    if listing.has_top {
        return (vec![Vec::new()], false);
    }
    let is_directory = |path: &Vec<u8>| {
        listing
            .get(path)
            .is_some_and(|entry| entry.kind == Kind::Directory)
    };
    (
        listing.topmost().into_iter().filter(is_directory).collect(),
        true,
    )
}
