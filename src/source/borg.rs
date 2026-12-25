//! `BorgBackup`, versions 1.2 and 1.4.

use std::borrow::Cow;
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::TimeZone;
use serde::Deserialize;

use super::{Choice, Inventory, Restored, Source, Tools};
use crate::children::{Call, Finished, Stop, read_line, summary};
use crate::remark::{Item, Remark};
use crate::snapshot::{Entry, Kind, Listing, Snapshot, Twice, nanoseconds, series};
use crate::text;
use crate::tree::Tree;

const PROGRAM: &str = "borg";
/// What Borg writes for a byte that is not UTF-8.
const REPLACEMENT: &str = "?";
const REPOSITORY: &str = "BORG_REPO";
/// Borg rounds the date of a file to microseconds, up or down.
const PRECISION: i64 = 2000;
const LESS_THAN_A_SECOND: Duration = Duration::from_millis(999);
/// Borg ends at the first damaged file. This often it is started again for the
/// files behind it.
const MAX_RESTARTS: usize = 10;
/// The fields of one file, apart from the paths at its end.
const FORMAT: &str = "{mode} {size} {isomtime} {health} {path}{NUL}{source}{NUL}";

#[derive(Debug)]
pub(crate) struct Borg {
    /// Exactly as it was given.
    repository: String,
    local: Option<PathBuf>,
}

#[derive(Deserialize)]
struct Repository {
    archives: Vec<Archive>,
    encryption: Encryption,
}

#[derive(Deserialize)]
struct Archive {
    name: String,
    start: String,
    #[serde(default)]
    hostname: Option<String>,
}

#[derive(Deserialize)]
struct Encryption {
    #[serde(default)]
    mode: String,
}

impl Borg {
    /// Uses the given repository, or the one Borg itself would use.
    pub(crate) fn new(repository: Option<OsString>) -> Result<Self, Stop> {
        let repository = repository
            .or_else(|| std::env::var_os(REPOSITORY).filter(|value| !value.is_empty()))
            .ok_or_else(|| {
                Stop::Failed(format!(
                    "no repository: name it, or set {REPOSITORY} as for borg"
                ))
            })?
            .into_string()
            .map_err(|repository| {
                Stop::Failed(format!(
                    "{} is not UTF-8",
                    text::escape(repository.as_bytes())
                ))
            })?;
        if repository.contains("::") {
            return Err(Stop::Failed(
                "name the repository without an archive: every newest archive is checked".into(),
            ));
        }
        let local = local(&repository)
            .map(std::path::absolute)
            .transpose()
            .map_err(Stop::io("cannot find the repository"))?;
        Ok(Self { repository, local })
    }

    /// A call that cannot write to the repository, whatever Borg wants to
    /// repair in it, and that leaves what Borg remembers about it alone.
    fn call(&self, tools: &Tools) -> Result<Call, Stop> {
        let own = tools.guard.directory("borg")?;
        let security = own.join("security");
        if !security.exists() {
            tools.guard.directory("borg/security")?;
            if let Some(known) = security_directory() {
                copy_files(&known, &security)
                    .map_err(Stop::io(format!("cannot copy {}", text::path(&known))))?;
            }
        }
        let call = Call::new(PROGRAM)?
            .set("BORG_SECURITY_DIR", security)
            .set("BORG_CACHE_DIR", own.join("cache"))
            .set("TZ", "UTC")
            .argument("--bypass-lock");
        Ok(match &self.local {
            Some(repository) => call
                .set(REPOSITORY, stand_in(repository, &own.join("repository"))?)
                .set("BORG_RELOCATED_REPO_ACCESS_IS_OK", "yes"),
            None => call.set(REPOSITORY, &self.repository),
        })
    }

    fn archives(
        &self,
        tools: &Tools,
        format: &str,
        only: Option<&str>,
    ) -> Result<Repository, Stop> {
        let mut call = self
            .call(tools)?
            .arguments(["list", "--json", "--format", format]);
        if let Some(name) = only {
            call = call.argument("--glob-archives").argument(literal(name));
        }
        let mut found = None;
        let finished = tools.children.run(&call, None, |output| {
            found = Some(serde_json::from_reader(output));
            Ok(())
        })?;
        if !finished.status.success() {
            return Err(Stop::Failed(explain(&finished)));
        }
        match found {
            Some(Ok(found)) => Ok(found),
            Some(Err(error)) => Err(Stop::Failed(format!(
                "borg lists its archives in an unknown way: {error}"
            ))),
            None => Err(Stop::Failed("borg did not list its archives".into())),
        }
    }

    fn extract(
        &self,
        snapshot: &Snapshot,
        patterns: Vec<OsString>,
        target: &Path,
        tools: &Tools,
    ) -> Result<Finished, Stop> {
        let call = self
            .call(tools)?
            .arguments(["extract", "--noflags", "--noacls", "--noxattrs"])
            .arguments(patterns)
            .argument(format!("::{}", snapshot.handle))
            .within(target);
        tools.children.run(&call, None, |_| Ok(()))
    }
}

impl Source for Borg {
    fn name(&self) -> String {
        text::message(&self.repository)
    }

    fn precision(&self) -> i64 {
        PRECISION
    }

    fn inventory(&self, tools: &Tools) -> Result<Inventory, Stop> {
        let found = self.archives(tools, "{start}", None)?;
        let mut problems = Vec::new();
        let mut snapshots = Vec::new();
        for archive in found.archives {
            // Borg cuts the date to seconds. A file that was made in that second
            // may be missing in the archive, and must not pass for a newer one.
            let start = time(&archive.start)
                .and_then(|start| Some((start, start.checked_add(LESS_THAN_A_SECOND).ok()?)));
            let Some((began, time)) = start else {
                problems.push(Remark::new(
                    "unreadable_snapshot",
                    format!("borg gives no date for {}", text::message(&archive.name)),
                ));
                continue;
            };
            let snapshot = Snapshot {
                id: archive.name.clone(),
                handle: archive.name.clone(),
                label: text::message(&archive.name),
                time,
                began,
                host: None,
                roots: Vec::new(),
                files: None,
                single: None,
                problems: Vec::new(),
            };
            snapshots.push((text::message(&series_name(&archive.name)), snapshot));
        }
        let mut series = series(snapshots);
        // Asking for the host reads every archive, so only the newest are asked.
        for newest in series
            .iter_mut()
            .filter_map(|series| series.snapshots.first_mut())
        {
            let details = self.archives(tools, "{hostname}", Some(&newest.handle))?;
            newest.host = details
                .archives
                .into_iter()
                .find(|archive| archive.name == newest.handle)
                .and_then(|archive| archive.hostname);
        }
        let mut notes = Vec::new();
        if found.encryption.mode.starts_with("keyfile") {
            notes.push(Remark::new("key_file", "the key is a file on this machine and not in the repository. Without a copy elsewhere no other machine can restore").told());
        }
        Ok(Inventory {
            series,
            problems,
            notes,
        })
    }

    fn list(&self, snapshot: &Snapshot, tools: &Tools) -> Result<Listing, Stop> {
        let call = self
            .call(tools)?
            .arguments(["list", "--format", FORMAT])
            .argument(format!("::{}", snapshot.handle));
        let mut raw = Vec::new();
        let mut broken = Vec::new();
        let mut sizes: HashMap<Box<[u8]>, u64> = HashMap::new();
        let mut aliases = Vec::new();
        let mut odd = false;
        let finished = tools.children.run(&call, None, |output| {
            let (mut line, mut source) = (Vec::new(), Vec::new());
            while read_line(output, 0, &mut line)? {
                read_line(output, 0, &mut source)?;
                let Some((entry, is_healthy)) = entry(&line) else {
                    odd = true;
                    continue;
                };
                if !is_healthy {
                    broken.push(Item::new(&entry.path));
                }
                // The size of a file with several names is given with the first.
                if line.first() == Some(&b'h') {
                    aliases.push((raw.len(), std::mem::take(&mut source).into_boxed_slice()));
                } else if entry.kind == Kind::File {
                    sizes.insert(entry.path.clone(), entry.size);
                }
                raw.push(entry);
            }
            Ok(())
        })?;
        for (position, source) in aliases {
            if let Some(size) = sizes.get(&source) {
                raw[position].size = *size;
            }
        }
        let mut listing = Listing::new(raw, Twice::Unclear(REPLACEMENT));
        if !broken.is_empty() {
            listing.problems.push(Remark::about(
                "broken",
                "files with zeros in place of lost data, since a repair by borg check",
                broken,
            ));
        }
        if !finished.status.success() || odd {
            let reason = if finished.status.success() {
                "borg lists a file in an unknown way".to_owned()
            } else {
                explain(&finished)
            };
            listing.complete = false;
            listing.problems.push(Remark::new(
                "unreadable_list",
                format!("the list of files cannot be read to its end. {reason}"),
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
        let mut restored = Restored::default();
        // Borg restores in the order of the list, so what comes after a damaged
        // file can be asked for once more.
        let mut files: Vec<&Entry> = match choice {
            Choice::Everything => listing.files().collect(),
            Choice::Files(files) => files.to_vec(),
        };
        files.sort_by_key(|entry| listing.positions.get(&entry.path).copied());
        let mut patterns = match choice {
            Choice::Everything => {
                let special = listing
                    .entries
                    .iter()
                    .filter(|entry| entry.kind == Kind::Special);
                write_patterns(special, '-', tools)?
            }
            Choice::Files(_) => only(&files, tools)?,
        };
        for restart in 0..=MAX_RESTARTS {
            let finished = self.extract(snapshot, patterns, target, tools)?;
            restored.took += finished.took;
            if finished.status.success() {
                break;
            }
            let reason = explain(&finished);
            let mut tree =
                Tree::open(target).map_err(Stop::io("cannot open the restored files"))?;
            let mut left = files
                .iter()
                .copied()
                .filter(|entry| !is_there(&mut tree, entry))
                .collect::<Vec<_>>()
                .into_iter();
            let Some(damaged) = left.next().filter(|_| restart < MAX_RESTARTS) else {
                restored.trouble = Some(reason);
                break;
            };
            restored.damaged.insert(damaged.path.clone(), reason);
            files = left.collect();
            if files.is_empty() {
                break;
            }
            patterns = only(&files, tools)?;
        }
        Ok(restored)
    }

    fn listed_name<'a>(&self, restored: &'a [u8]) -> Cow<'a, [u8]> {
        match text::replaced(restored, REPLACEMENT) {
            Cow::Borrowed(name) => Cow::Borrowed(name.as_bytes()),
            Cow::Owned(name) => Cow::Owned(name.into_bytes()),
        }
    }

    fn is_repository(&self, path: &Path) -> bool {
        self.local.as_deref() == Some(path)
    }
}

/// Whether a file came back in its full length. A name with a question mark can
/// stand for another one, so it is not looked for.
fn is_there(tree: &mut Tree, entry: &Entry) -> bool {
    entry.path.contains(&b'?')
        || tree
            .own_file(&entry.path)
            .and_then(|file| file.metadata())
            .is_ok_and(|metadata| metadata.len() == entry.size)
}

fn only(files: &[&Entry], tools: &Tools) -> Result<Vec<OsString>, Stop> {
    let mut patterns = write_patterns(files.iter().copied(), '+', tools)?;
    patterns.extend(["--pattern".into(), "- fm:*".into()]);
    Ok(patterns)
}

/// Patterns that match these paths: in a file, where other users of the machine
/// cannot see them, and as arguments where a line of a file cannot hold them.
fn write_patterns<'a>(
    entries: impl Iterator<Item = &'a Entry>,
    sign: char,
    tools: &Tools,
) -> Result<Vec<OsString>, Stop> {
    let mut content = String::new();
    let mut arguments = Vec::new();
    for entry in entries {
        let path = String::from_utf8_lossy(&entry.path);
        // Borg writes a question mark for a byte that is not UTF-8.
        let pattern = if path.contains('?') {
            format!("{sign} fm:{}", glob(&path))
        } else {
            format!("{sign} pf:{path}")
        };
        if path.trim() == path && !path.contains(['\n', '\r']) && path.lines().count() == 1 {
            content.push_str(&pattern);
            content.push('\n');
        } else {
            arguments.extend(["--pattern".into(), pattern.into()]);
        }
    }
    if !content.is_empty() {
        let path = tools.guard.directory("borg")?.join("patterns");
        fs::write(&path, content)
            .map_err(Stop::io(format!("cannot write {}", text::path(&path))))?;
        arguments.extend(["--patterns-from".into(), path.into_os_string()]);
    }
    Ok(arguments)
}

/// A pattern of Borg in which only the question mark means something.
fn glob(path: &str) -> String {
    let mut pattern = String::new();
    for character in path.chars() {
        match character {
            '*' | '[' => pattern.extend(['[', character, ']']),
            character => pattern.push(character),
        }
    }
    pattern
}

/// A pattern for one archive.
fn literal(name: &str) -> String {
    glob(name).replace('?', "[?]")
}

/// Reads one line of the list.
fn entry(line: &[u8]) -> Option<(Entry, bool)> {
    let mut fields = line.splitn(5, |byte| *byte == b' ');
    let mut text = || {
        fields
            .next()
            .and_then(|field| std::str::from_utf8(field).ok())
    };
    let (mode, size, modified, health) = (text()?, text()?, text()?, text()?);
    let path = fields.next()?;
    let kind = match mode.as_bytes().first()? {
        b'-' | b'h' => Kind::File,
        b'd' => Kind::Directory,
        b'l' => Kind::Link,
        _ => Kind::Special,
    };
    let entry = Entry {
        path: path.into(),
        kind,
        size: size.parse().ok()?,
        modified: time(modified).map_or(0, nanoseconds),
        object: None,
    };
    Some((entry, health == "healthy"))
}

/// Borg 1 gives the time without a zone. The zone of the call is UTC.
fn time(text: &str) -> Option<Timestamp> {
    let zoned = Timestamp::from_str(text).ok();
    zoned.or_else(|| {
        TimeZone::UTC
            .to_timestamp(DateTime::from_str(text).ok()?)
            .ok()
    })
}

/// The name of an archive with a star in place of its date.
fn series_name(archive: &str) -> String {
    let bytes = archive.as_bytes();
    let is_year = |at: usize| {
        let digits = bytes[at..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        let starts = at == 0 || !bytes[at - 1].is_ascii_digit();
        let year = bytes[at..].starts_with(b"19") || bytes[at..].starts_with(b"20");
        let month = bytes
            .get(at + 4)
            .is_some_and(|byte| matches!(byte, b'-' | b'_' | b'.'))
            && bytes.get(at + 5).is_some_and(u8::is_ascii_digit);
        starts && (digits >= 9 || year && (digits >= 8 || digits == 4 && month))
    };
    let Some(start) = (0..bytes.len()).find(|at| is_year(*at)) else {
        return archive.to_owned();
    };
    let length = bytes[start..]
        .iter()
        .take_while(|byte| {
            byte.is_ascii_digit() || matches!(byte, b'T' | b'Z' | b':' | b'-' | b'_' | b'.' | b'+')
        })
        .count();
    let end = start
        + archive[start..start + length]
            .trim_end_matches(['-', '_', '.', 'T', 'Z'])
            .len();
    format!("{}*{}", &archive[..start], &archive[end..])
}

/// The directory of a repository on this machine.
fn local(repository: &str) -> Option<&Path> {
    if let Some(path) = repository.strip_prefix("file://") {
        return Some(Path::new(path));
    }
    let first = repository.split('/').next().unwrap_or_default();
    (!first.contains(':')).then_some(Path::new(repository))
}

/// Makes a directory that Borg takes for the repository. The files in it are
/// links to the real ones, so that Borg reads those and writes only here: with
/// a damaged index it writes a new one, even without a lock.
fn stand_in(repository: &Path, place: &Path) -> Result<PathBuf, Stop> {
    let failed = || {
        Stop::io(format!(
            "cannot read the repository {}",
            text::path(repository)
        ))
    };
    if place.exists() {
        return Ok(place.to_owned());
    }
    if !repository.join("config").is_file() {
        return Err(Stop::Failed(format!(
            "{} is not a Borg repository",
            text::path(repository)
        )));
    }
    let mut pending = vec![(repository.to_owned(), place.to_owned())];
    while let Some((from, to)) = pending.pop() {
        fs::create_dir(&to).map_err(failed())?;
        for entry in fs::read_dir(&from).map_err(failed())? {
            let entry = entry.map_err(failed())?;
            let name = entry.file_name();
            let is_lock = from == repository && name.as_bytes().starts_with(b"lock.");
            if is_lock {
                continue;
            }
            if entry.path().is_dir() {
                pending.push((entry.path(), to.join(name)));
            } else {
                std::os::unix::fs::symlink(entry.path(), to.join(name)).map_err(failed())?;
            }
        }
    }
    Ok(place.to_owned())
}

/// Where Borg keeps what it knows about repositories.
fn security_directory() -> Option<PathBuf> {
    let set = |name| {
        std::env::var_os(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let below = |directory: PathBuf| directory.join("security");
    set("BORG_SECURITY_DIR")
        .or_else(|| set("BORG_CONFIG_DIR").map(below))
        .or_else(|| set("BORG_BASE_DIR").map(|base| below(base.join(".config/borg"))))
        .or_else(|| set("XDG_CONFIG_HOME").map(|base| below(base.join("borg"))))
        .or_else(|| set("HOME").map(|home| below(home.join(".config/borg"))))
        .filter(|path| path.is_dir())
}

/// Copies a directory with small files in directories of its own.
fn copy_files(from: &Path, to: &Path) -> io::Result<()> {
    const LARGEST: u64 = 1 << 20;
    for directory in fs::read_dir(from)? {
        let directory = directory?;
        if !directory.file_type()?.is_dir() {
            continue;
        }
        let copy = to.join(directory.file_name());
        fs::create_dir(&copy)?;
        for file in fs::read_dir(directory.path())? {
            let file = file?;
            if file.file_type()?.is_file() {
                let mut content = Vec::new();
                fs::File::open(file.path())?
                    .take(LARGEST)
                    .read_to_end(&mut content)?;
                fs::write(copy.join(file.file_name()), content)?;
            }
        }
    }
    Ok(())
}

/// What Borg said, without the steps through its source and its questions.
fn explain(finished: &Finished) -> String {
    const NOISE: [&str; 17] = [
        "File \"",
        "Traceback",
        "Platform:",
        "Linux:",
        "Borg:",
        "PID:",
        "sys.argv:",
        "SSH_ORIGINAL_COMMAND",
        "During handling",
        "The above exception",
        "Local Exception",
        "Do you want to continue",
        "Warning: The repository at location",
        "raise ",
        "self.",
        "^",
        "~",
    ];
    let lines: Vec<&str> = finished
        .complaints
        .lines()
        .filter(|line| !NOISE.iter().any(|noise| line.starts_with(noise)))
        .collect();
    match summary(&lines) {
        Some(said) => format!("borg says: {said}"),
        None => finished.explain(PROGRAM),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_series_of_an_archive() {
        for (archive, name) in [
            ("home-2026-12-25T04:58:59", "home-*"),
            ("home-2026-12-25_04.58", "home-*"),
            ("2026-12-25-etc", "*-etc"),
            ("web1-20261225", "web1-*"),
            ("db-1798173030", "db-*"),
            ("2026-12-25", "*"),
            ("web2", "web2"),
            ("release-2049", "release-2049"),
            ("monday", "monday"),
            ("é2026-12-25é", "é*é"),
        ] {
            assert_eq!(series_name(archive), name);
        }
    }

    #[test]
    fn reads_a_line_of_the_list() {
        let (file, healthy) =
            entry(b"-rw-r--r-- 3 2026-12-25T04:58:59.353414 healthy data/d/a b").unwrap();
        assert_eq!(
            (&*file.path, file.kind, file.size, healthy),
            (&b"data/d/a b"[..], Kind::File, 3, true)
        );
        assert_eq!(file.modified, 1_798_174_739_353_414_000);
        let (file, healthy) = entry(b"hrw-r--r-- 0 2026-12-25T04:58:59 broken x").unwrap();
        assert_eq!((file.kind, healthy), (Kind::File, false));
        assert_eq!(
            entry(b"crw-r--r-- 0 x healthy dev/null").unwrap().0.kind,
            Kind::Special
        );
        assert!(entry(b"nonsense").is_none());
    }

    #[test]
    fn knows_repositories_on_this_machine() {
        assert_eq!(local("/srv/a:b"), Some(Path::new("/srv/a:b")));
        assert_eq!(local("file:///srv/borg"), Some(Path::new("/srv/borg")));
        assert_eq!(local("ssh://me@host/srv"), None);
        assert_eq!(local("me@host:srv"), None);
    }

    #[test]
    fn patterns_take_names_literally() {
        assert_eq!(glob("a*[b]?"), "a[*][[]b]?");
        assert_eq!(literal("a?"), "a[?]");
    }

    proptest::proptest! {
        #[test]
        fn any_line_and_name_is_read_without_a_panic(line: Vec<u8>, name: String, digits in "[0-9T:._é-]{0,30}") {
            let _ = entry(&line);
            series_name(&name);
            series_name(&digits);
        }
    }
}
