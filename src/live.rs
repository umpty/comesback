//! Live files that should be in the snapshot and are not.

use std::borrow::Cow;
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

/// What --quiet tells too.
const TOLD: [&str; 4] = ["absent", "below_changed", "come_and_go", "live_unreadable"];
const ACCEPTED: [&str; 2] = ["below_changed", "come_and_go"];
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
    old: u64,
    below: u64,
    unclear: u64,
    unknown: u64,
    new: u64,
    bytes: u64,
}

/// What the dates of a file say about the moment of the snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Age {
    /// It was there, at this path.
    Old,
    /// It was there, below a directory that changed since. It may have had
    /// another path.
    Below,
    /// It was there, and was moved or changed since.
    Unclear,
    /// It changed since, and nobody knows when it was made.
    Unknown,
    /// It was made since.
    New,
}

impl Age {
    fn of(born: Option<i64>, touched: i64, since: i64, is_below_changed: bool) -> Self {
        match born {
            Some(born) if born >= since => Self::New,
            _ if touched < since && is_below_changed => Self::Below,
            _ if touched < since => Self::Old,
            Some(_) => Self::Unclear,
            None => Self::Unknown,
        }
    }
}

/// A directory on the way, and what it says about the files in it.
#[derive(Debug, Clone, Copy)]
struct Above {
    device: u64,
    /// It or one above it was changed since the snapshot, or got its name.
    is_changed: bool,
    /// It was made since the snapshot.
    is_new: bool,
}

impl Above {
    fn enter(self, path: &Path, metadata: &Metadata, since: i64) -> Self {
        Self {
            device: metadata.dev(),
            is_changed: self.is_changed || changed(metadata) >= since,
            is_new: self.is_new || born_after(path, since),
        }
    }
}

#[derive(Debug, Default)]
struct Totals {
    old: Vec<Item>,
    /// Missing in a second snapshot.
    again: Vec<Item>,
    /// Older than the snapshot, but below a directory that changed since.
    below: Vec<Item>,
    /// Missing in a second snapshot, and made or perhaps made since.
    come_and_go: Vec<Item>,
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
                let above = Above {
                    device: metadata.dev(),
                    is_changed: self.live.is_below_changed(root, self.live.since)
                        || changed(&metadata) >= self.live.since,
                    is_new: false,
                };
                self.directory(&path, root, above, &filled, &mut totals, children)?;
            }
        }
        Ok(totals.in_words())
    }

    fn directory(
        &self,
        root: &Path,
        listed: &[u8],
        above: Above,
        filled: &HashSet<&[u8]>,
        totals: &mut Totals,
        children: &Children,
    ) -> Result<(), Stop> {
        let mut pending = vec![(root.to_owned(), listed.to_vec(), above)];
        while let Some((directory, listed, above)) = pending.pop() {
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
                if metadata.is_dir() && is_out_of_question(&path, &metadata, above.device, totals) {
                    continue;
                }
                let known = self.is_listed(&name);
                // A directory that is empty in the snapshot stands for all that is
                // missing in it: a disk that was not mounted, for example.
                if known && metadata.is_dir() && filled.contains(&*name) {
                    let mut inside = above.enter(&path, &metadata, self.live.since);
                    // What is in the snapshot was not made since.
                    inside.is_new = false;
                    pending.push((path, name, inside));
                } else if !known || metadata.is_dir() {
                    self.missing(&path, &name, &metadata, above, totals, children)?;
                }
            }
        }
        Ok(())
    }

    fn is_listed(&self, name: &[u8]) -> bool {
        if self.listing.positions.contains_key(name) {
            return true;
        }
        ["\u{fffd}", "?"].into_iter().any(|replacement| {
            let listed = text::replaced(name, replacement);
            matches!(listed, Cow::Owned(_))
                && self.listing.positions.contains_key(listed.as_bytes())
        })
    }

    /// Looks at one path that is not in the snapshot, and at everything below.
    fn missing(
        &self,
        path: &Path,
        name: &[u8],
        metadata: &Metadata,
        above: Above,
        totals: &mut Totals,
        children: &Children,
    ) -> Result<(), Stop> {
        let mut group = Group::default();
        let mut expected = 0;
        let covered = |name: &[u8]| self.expected.iter().any(|pattern| pattern.covers(name));
        if metadata.is_file() {
            if covered(name) {
                totals.expected += 1;
                return Ok(());
            }
            group.add(path, metadata, self.live.since, above);
        } else {
            let mut above = above.enter(path, metadata, self.live.since);
            above.is_new &= !self.is_listed(name);
            let mut pending = vec![(path.to_owned(), name.to_vec(), above)];
            while let Some((directory, name, above)) = pending.pop() {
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
                    if metadata.is_dir() {
                        if !is_out_of_question(&entry.path(), &metadata, above.device, totals) {
                            let inside = above.enter(&entry.path(), &metadata, self.live.since);
                            pending.push((entry.path(), name, inside));
                        }
                    } else if metadata.is_file() {
                        if covered(&name) {
                            expected += 1;
                        } else {
                            group.add(&entry.path(), &metadata, self.live.since, above);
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
    fn add(&mut self, path: &Path, metadata: &Metadata, since: i64, above: Above) {
        self.bytes += metadata.len();
        let touched = modified(metadata).max(changed(metadata));
        let age = if above.is_new {
            Age::New
        } else {
            Age::of(born(path), touched, since, above.is_changed)
        };
        *match age {
            Age::Old => &mut self.old,
            Age::Below => &mut self.below,
            Age::Unclear => &mut self.unclear,
            Age::Unknown => &mut self.unknown,
            Age::New => &mut self.new,
        } += 1;
    }
}

impl Totals {
    fn add(&mut self, path: &Path, name: &[u8], group: &Group, was_missing: &dyn Fn(&Key) -> bool) {
        let count = group.old + group.below + group.unclear + group.unknown + group.new;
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
        // Only what was there before the newest snapshot was surely missed. The
        // files of a service that stops for its backup were not.
        let list = match (is_again, group.below + group.unclear > 0) {
            (true, true) => &mut self.again,
            (true, false) => &mut self.come_and_go,
            (false, _) if group.below > 0 => &mut self.below,
            (false, _) if group.unclear + group.unknown > 0 => &mut self.unclear,
            (false, _) => {
                self.new += group.new;
                return;
            }
        };
        list.push(item);
    }

    fn in_words(mut self) -> Missing {
        for list in [
            &mut self.old,
            &mut self.again,
            &mut self.below,
            &mut self.come_and_go,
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
                remark.is_told = TOLD.contains(&kind);
                if ACCEPTED.contains(&kind) {
                    remark = remark.accepted_by("--expect-missing PATH");
                }
                missing.notes.push(remark);
            }
        };
        note(
            "below_changed",
            "live paths that are not in the snapshot, though they are older, below a directory that changed since. They fail when the next snapshot has not got them either",
            self.below,
        );
        note(
            "come_and_go",
            "live paths that are missing in a second snapshot and were made after it. Files that a program makes when it starts look like this, and so does a file that is always replaced and never backed up",
            self.come_and_go,
        );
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

/// The directories above all of these paths.
pub(crate) fn above(roots: &[Vec<u8>]) -> HashSet<Vec<u8>> {
    let above = |root: &Vec<u8>| -> Vec<Vec<u8>> {
        let top = (!root.is_empty()).then(Vec::new);
        parents(root).map(<[u8]>::to_vec).chain(top).collect()
    };
    let all: HashSet<Vec<u8>> = roots.iter().flat_map(above).collect();
    let is_backed_up = |path: &Vec<u8>| {
        roots.contains(path) || parents(path).any(|parent| roots.iter().any(|root| root == parent))
    };
    all.into_iter().filter(|path| !is_backed_up(path)).collect()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_tell_what_was_there() {
        let of = |born, touched, is_below_changed| Age::of(born, touched, 100, is_below_changed);
        assert_eq!(of(Some(50), 60, false), Age::Old);
        assert_eq!(of(None, 60, false), Age::Old);
        assert_eq!(of(Some(50), 60, true), Age::Below);
        assert_eq!(of(Some(50), 150, false), Age::Unclear);
        assert_eq!(of(Some(50), 150, true), Age::Unclear);
        assert_eq!(of(None, 150, false), Age::Unknown);
        assert_eq!(of(Some(150), 60, false), Age::New, "copied with its date");
    }

    #[test]
    fn a_file_of_unknown_birth_is_named_and_no_problem() {
        let add = |group: Group| {
            let mut totals = Totals::default();
            totals.add(Path::new("/a"), b"a", &group, &|_| true);
            (totals.again.len(), totals.come_and_go.len())
        };
        let unknown = Group {
            unknown: 1,
            ..Group::default()
        };
        assert_eq!(add(unknown), (0, 1));
        assert_eq!(
            add(Group {
                new: 1,
                ..Group::default()
            }),
            (0, 1)
        );
        assert_eq!(
            add(Group {
                new: 1,
                unclear: 1,
                ..Group::default()
            }),
            (1, 0)
        );
        assert_eq!(
            add(Group {
                below: 1,
                ..Group::default()
            }),
            (1, 0)
        );
    }

    #[test]
    fn finds_what_is_above_the_backup() {
        let sorted = |roots: &[&str]| {
            let roots: Vec<Vec<u8>> = roots.iter().map(|root| root.as_bytes().to_vec()).collect();
            let mut found: Vec<_> = above(&roots).into_iter().collect();
            found.sort();
            found
                .iter()
                .map(|path| text::escape(path))
                .collect::<Vec<_>>()
        };
        assert_eq!(sorted(&["srv/www/a", "etc"]), ["", "srv", "srv/www"]);
        assert_eq!(sorted(&["srv", "srv/www/a"]), [""]);
        assert_eq!(sorted(&[""]), [] as [&str; 0]);
    }
}
