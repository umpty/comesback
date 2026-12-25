//! Kopia, from version 0.17.

use std::borrow::Cow;
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Choice, Inventory, Restored, Source, Tools};
use crate::children::{Call, Finished, Stop, read_line, summary};
use crate::remark::{Item, Remark};
use crate::snapshot::{Entry, Kind, Listing, Snapshot, Twice, nanoseconds, series};
use crate::text;
use crate::tree::Tree;

const PROGRAM: &str = "kopia";
const CONFIGURATION: &str = "KOPIA_CONFIG_PATH";
const PASSWORD: &str = "KOPIA_PASSWORD";
const SECOND: i64 = 1_000_000_000;
/// Single files are restored by this many calls side by side.
const CALLS: usize = 4;
const NO_KEYRING: &str = if cfg!(target_os = "macos") {
    "--no-use-keychain"
} else {
    "--no-use-keyring"
};
const CACHE_SIZE: u64 = 500 << 20;

#[derive(Debug)]
pub(crate) struct Kopia {
    /// The file with which the user is connected to the repository.
    configuration: PathBuf,
    /// The same connection, for reading only and without a cache.
    settings: Value,
    local: Option<PathBuf>,
}

#[derive(Deserialize)]
struct Found {
    id: String,
    source: Origin,
    #[serde(rename = "startTime")]
    start: Timestamp,
    #[serde(rename = "rootEntry")]
    root: Option<Root>,
}

#[derive(Deserialize)]
struct Origin {
    host: String,
    #[serde(rename = "userName")]
    user: String,
    path: String,
}

#[derive(Deserialize)]
struct Root {
    #[serde(rename = "type")]
    kind: String,
    obj: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    mtime: Option<Timestamp>,
    #[serde(default)]
    summ: Option<Summary>,
}

#[derive(Deserialize)]
struct Summary {
    #[serde(default)]
    files: u64,
    #[serde(default, rename = "numFailed")]
    failed: u64,
    #[serde(default, rename = "numIgnoredErrors")]
    ignored: u64,
    #[serde(default)]
    errors: Vec<Failure>,
}

#[derive(Deserialize)]
struct Failure {
    #[serde(default)]
    path: String,
    #[serde(default)]
    error: String,
}

impl Kopia {
    /// Uses the connection in the given file, or the one Kopia itself would use.
    pub(crate) fn new(configuration: Option<OsString>) -> Result<Self, Stop> {
        let configuration = configuration
            .or_else(|| std::env::var_os(CONFIGURATION).filter(|value| !value.is_empty()))
            .map(PathBuf::from)
            .or_else(default_configuration)
            .ok_or_else(|| {
                Stop::Failed("HOME is not set, so name the configuration file of kopia".into())
            })?;
        let content = fs::read(&configuration).map_err(|error| {
            Stop::Failed(format!(
                "cannot read {}: {error}. Connect kopia to the repository first, or name its configuration file",
                text::path(&configuration)
            ))
        })?;
        let mut settings: Value = serde_json::from_slice(&content).map_err(|error| {
            Stop::Failed(format!(
                "{} is not a configuration of kopia: {error}",
                text::path(&configuration)
            ))
        })?;
        if !settings.is_object() {
            return Err(Stop::Failed(format!(
                "{} is not a configuration of kopia",
                text::path(&configuration)
            )));
        }
        let storage = &settings["storage"];
        let local = (storage["type"] == "filesystem")
            .then(|| storage["config"]["path"].as_str().map(PathBuf::from))
            .flatten();
        settings["readonly"] = json!(true);
        settings["caching"] = json!({});
        Ok(Self {
            configuration,
            settings,
            local,
        })
    }

    /// A call with a connection of its own. The caches of this machine would
    /// hide what is missing or damaged in the repository.
    fn call(&self, tools: &Tools) -> Result<Call, Stop> {
        let own = tools.guard.directory("kopia")?;
        let configuration = own.join("repository.config");
        if !configuration.exists() {
            let mut settings = self.settings.clone();
            if self.local.is_none() {
                settings["caching"] = json!({
                    "cacheDirectory": tools.guard.directory("kopia/cache")?.to_string_lossy(),
                    "maxCacheSize": CACHE_SIZE,
                    "maxMetadataCacheSize": CACHE_SIZE,
                    "maxListCacheDuration": 30,
                });
            }
            let password = self.password()?;
            if !password.is_empty() {
                write_private(&with_suffix(&configuration, ".kopia-password"), &password)?;
            }
            write_private(&configuration, settings.to_string().as_bytes())?;
        }
        Ok(Call::new(PROGRAM)?
            .set(CONFIGURATION, &configuration)
            .set("KOPIA_CHECK_FOR_UPDATES", "false")
            .set("KOPIA_LOG_DIR", own.join("logs"))
            .set("TZ", "UTC")
            .arguments(["--no-auto-maintenance", "--no-progress", NO_KEYRING]))
    }

    /// What Kopia keeps next to its configuration, or nothing when the password
    /// is in the environment.
    fn password(&self) -> Result<Vec<u8>, Stop> {
        if std::env::var_os(PASSWORD).is_some_and(|value| !value.is_empty()) {
            return Ok(Vec::new());
        }
        let file = with_suffix(&self.configuration, ".kopia-password");
        fs::read(&file).map_err(|_| {
            Stop::Failed(format!(
                "no password: {} is not there. When kopia keeps it in a keyring, set {PASSWORD}",
                text::path(&file)
            ))
        })
    }

    fn restore_one(&self, entry: &Entry, target: &Path, tools: &Tools) -> Result<Finished, Stop> {
        let path = target.join(std::ffi::OsStr::from_bytes(&entry.path));
        let call = self
            .call(tools)?
            .argument("restore")
            .argument(entry.object.as_deref().unwrap_or_default())
            .argument(path);
        tools.children.run(&call, None, |_| Ok(()))
    }

    /// Restores single files. Every one takes a call, so the time that only
    /// starts Kopia is taken off.
    fn restore_files(
        &self,
        files: &[&Entry],
        target: &Path,
        tools: &Tools,
    ) -> Result<Restored, Stop> {
        let mut tree =
            Tree::open(target).map_err(Stop::io("cannot open the directory to restore into"))?;
        for entry in files {
            tree.make_parents(&entry.path).map_err(Stop::io(format!(
                "cannot make a directory for {}",
                text::escape(&entry.path)
            )))?;
        }
        self.call(tools)?;
        let started = Instant::now();
        let next = AtomicUsize::new(0);
        let result = Mutex::new((Restored::default(), Vec::new()));
        let work = || -> Result<(), Stop> {
            while let Some(entry) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                let finished = self.restore_one(entry, target, tools)?;
                let mut result = result
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                result.1.push(finished.took);
                if !finished.status.success() {
                    result
                        .0
                        .damaged
                        .insert(entry.path.clone(), explain(&finished));
                }
            }
            Ok(())
        };
        thread::scope(|scope| {
            let workers: Vec<_> = (0..CALLS).map(|_| scope.spawn(work)).collect();
            workers.into_iter().try_for_each(|worker| {
                worker
                    .join()
                    .unwrap_or_else(|_| Err(Stop::Failed("a thread failed".into())))
            })
        })?;
        let (mut restored, times) = result
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        restored.took = started.elapsed().mul_f64(share_of_work(&times));
        Ok(restored)
    }
}

/// The share of these calls that was more than starting the program.
fn share_of_work(times: &[Duration]) -> f64 {
    let all: f64 = times.iter().map(Duration::as_secs_f64).sum();
    let shortest = times.iter().min().map_or(0.0, Duration::as_secs_f64);
    if all <= 0.0 {
        0.0
    } else {
        times
            .iter()
            .map(|time| time.as_secs_f64() - shortest)
            .sum::<f64>()
            / all
    }
}

impl Source for Kopia {
    fn name(&self) -> String {
        match self.settings["description"]
            .as_str()
            .filter(|text| !text.is_empty())
        {
            Some(description) => text::message(description),
            None => text::path(&self.configuration),
        }
    }

    fn precision(&self) -> i64 {
        SECOND
    }

    fn inventory(&self, tools: &Tools) -> Result<Inventory, Stop> {
        let mut found = None;
        let finished = tools.children.run(
            &self
                .call(tools)?
                .arguments(["snapshot", "list", "--json", "--all"]),
            None,
            |output| {
                if !output.fill_buf()?.is_empty() {
                    found = Some(serde_json::from_reader::<_, Option<Vec<Found>>>(output));
                }
                Ok(())
            },
        )?;
        if !finished.status.success() {
            return Err(Stop::Failed(explain(&finished)));
        }
        let found = found
            .transpose()
            .map_err(|error| {
                Stop::Failed(format!(
                    "kopia lists its snapshots in an unknown way: {error}"
                ))
            })?
            .flatten()
            .unwrap_or_default();
        Ok(Inventory {
            series: series(found.into_iter().map(Found::into_snapshot)),
            ..Inventory::default()
        })
    }

    fn list(&self, snapshot: &Snapshot, tools: &Tools) -> Result<Listing, Stop> {
        let root = snapshot.roots.first().cloned().unwrap_or_default();
        if let Some(entry) = &snapshot.single {
            return Ok(Listing::new([entry.clone()], Twice::Refuse));
        }
        let call = self
            .call(tools)?
            .arguments(["list", "--long", "--recursive", "--show-object-id"])
            .argument(&snapshot.handle);
        let mut entries: Vec<Entry> = Vec::new();
        let finished = tools.children.run(&call, None, |output| {
            let mut line = Vec::new();
            while read_line(output, b'\n', &mut line)? {
                match entry(&line, &root) {
                    Some(entry) => entries.push(entry),
                    // The rest of a name with a line break.
                    None => {
                        if let Some(last) = entries.last_mut() {
                            last.path = [&last.path, &b"\n"[..], &line].concat().into();
                        }
                    }
                }
            }
            Ok(())
        })?;
        for entry in entries
            .iter_mut()
            .filter(|entry| entry.kind == Kind::Directory)
        {
            if let Some(path) = entry.path.strip_suffix(b"/") {
                entry.path = path.into();
            }
        }
        let mut listing = Listing::new(entries, Twice::Refuse);
        if !finished.status.success() {
            listing.complete = false;
            listing.problems.push(Remark::new(
                "unreadable_list",
                format!(
                    "the list of files cannot be read to its end. {}",
                    explain(&finished)
                ),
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
        match (choice, snapshot.roots.first()) {
            (Choice::Everything, Some(root)) if snapshot.single.is_none() => {
                let mut tree = Tree::open(target)
                    .map_err(Stop::io("cannot open the directory to restore into"))?;
                tree.make_parents(&[root, &b"/x"[..]].concat())
                    .map_err(Stop::io("cannot make a directory to restore into"))?;
                let place = target.join(OsString::from_vec(root.clone()));
                let call = self
                    .call(tools)?
                    .argument("restore")
                    .argument(&snapshot.handle)
                    .argument(place);
                let finished = tools.children.run(&call, None, |_| Ok(()))?;
                let trouble = (!finished.status.success()).then(|| explain(&finished));
                Ok(Restored {
                    trouble,
                    took: finished.took,
                    ..Restored::default()
                })
            }
            (Choice::Everything, _) => {
                self.restore_files(&listing.files().collect::<Vec<_>>(), target, tools)
            }
            (Choice::Files(files), _) => self.restore_files(files, target, tools),
        }
    }

    fn listed_name<'a>(&self, restored: &'a [u8]) -> Cow<'a, [u8]> {
        Cow::Borrowed(restored)
    }

    fn is_repository(&self, path: &Path) -> bool {
        self.local.as_deref() == Some(path)
    }
}

impl Found {
    fn into_snapshot(self) -> (String, Snapshot) {
        let name = text::message(&format!(
            "{}@{}:{}",
            self.source.user, self.source.host, self.source.path
        ));
        let root = self.source.path.trim_matches('/').as_bytes().to_vec();
        let mut problems = Vec::new();
        let mut single = None;
        let (mut handle, mut files) = (String::new(), None);
        match self.root {
            Some(found) => {
                if let Some(summary) = found.summ {
                    files = Some(summary.files);
                    let unread = summary.failed.saturating_add(summary.ignored);
                    if unread > 0 {
                        let lines = summary.errors.iter().map(|failure| {
                            let path = [&root[..], failure.path.as_bytes()].join(&b"/"[..]);
                            Item::new([b"/", &path[..]].concat())
                                .with(text::message(&failure.error))
                        });
                        problems.push(
                            Remark::about(
                                "backup_errors",
                                "files that kopia could not read when it made the snapshot",
                                lines,
                            )
                            .counted(unread)
                            .accepted_by("--expect-missing PATH"),
                        );
                    }
                }
                if found.kind != "d" {
                    files = None;
                    single = Some(Entry {
                        path: root.clone().into(),
                        kind: if found.kind == "f" {
                            Kind::File
                        } else {
                            Kind::Special
                        },
                        size: found.size,
                        modified: found.mtime.map_or(0, nanoseconds),
                        object: Some(found.obj.clone().into()),
                    });
                }
                handle = found.obj;
            }
            None => problems.push(Remark::new(
                "no_files",
                "the newest snapshot has no content",
            )),
        }
        let label = self.id.chars().take(8).collect();
        let host = Some(self.source.host);
        (
            name,
            Snapshot {
                id: self.id,
                handle,
                label,
                time: self.start,
                began: self.start,
                host,
                roots: vec![root],
                files,
                single,
                problems,
            },
        )
    }
}

/// Reads one line of the list: the mode, the size, the date in three parts, the
/// object, and the path from a fixed column on.
fn entry(line: &[u8], root: &[u8]) -> Option<Entry> {
    const OBJECT_WIDTH: usize = 34;
    let mut rest = line;
    let mut field = || -> Option<&str> {
        let start = rest.iter().position(|byte| *byte != b' ')?;
        let end = start + rest[start..].iter().position(|byte| *byte == b' ')?;
        let found = std::str::from_utf8(&rest[start..end]).ok()?;
        rest = &rest[end..];
        Some(found)
    };
    let mode = field()?.to_owned();
    let size = field()?.parse().ok()?;
    let (date, time, zone) = (field()?, field()?.to_owned(), field()?.to_owned());
    let modified: Timestamp = (zone == "UTC")
        .then(|| format!("{date}T{time}Z").parse().ok())
        .flatten()?;
    let object = field()?.to_owned();
    if mode.len() < 10 || !object.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return None;
    }
    let path = rest.get(OBJECT_WIDTH.saturating_sub(object.len()) + 1..)?;
    let kind = match mode.as_bytes().first()? {
        b'-' | b'g' | b'u' | b't' => Kind::File,
        b'd' => Kind::Directory,
        b'L' => Kind::Link,
        _ => Kind::Special,
    };
    let path = if root.is_empty() {
        path.into()
    } else {
        [root, b"/", path].concat().into()
    };
    Some(Entry {
        path,
        kind,
        size,
        modified: nanoseconds(modified),
        object: Some(object.into()),
    })
}

fn default_configuration() -> Option<PathBuf> {
    let set = |name| {
        std::env::var_os(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let directory = if cfg!(target_os = "macos") {
        set("HOME")?.join("Library/Application Support")
    } else {
        set("XDG_CONFIG_HOME").or_else(|| Some(set("HOME")?.join(".config")))?
    };
    Some(directory.join("kopia/repository.config"))
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut path = path.as_os_str().to_owned();
    path.push(suffix);
    path.into()
}

fn write_private(path: &Path, content: &[u8]) -> Result<(), Stop> {
    fs::File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut file| file.write_all(content))
        .map_err(Stop::io(format!("cannot write {}", text::path(path))))
}

fn explain(finished: &Finished) -> String {
    let lines: Vec<&str> = finished
        .complaints
        .lines()
        .filter(|line| !line.starts_with("Restoring to local filesystem"))
        .collect();
    match summary(&lines) {
        Some(said) => format!("kopia says: {said}"),
        None => finished.explain(PROGRAM),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_line_of_the_list() {
        let line = b"-rw-r--r--          186 2026-12-25 04:30:26 UTC 571992a5312e4f3ee9cd27911cc51e83    docs/ x ";
        let file = entry(line, b"srv/data").unwrap();
        assert_eq!(
            (&*file.path, file.kind, file.size),
            (&b"srv/data/ docs/ x "[..], Kind::File, 186)
        );
        assert_eq!(
            file.object.as_deref(),
            Some("571992a5312e4f3ee9cd27911cc51e83")
        );
        assert_eq!(file.modified, 1_798_173_026_000_000_000);
        let line = b"drwxr-xr-x            0 2026-12-25 04:30:26 UTC k25fee3b0fa36474b94070a1dd01cc0b9  empty/";
        assert_eq!(entry(line, b"").unwrap().path[..], *b"empty/");
        assert!(entry(b"line", b"").is_none());
        assert!(entry(b"", b"").is_none());
    }

    #[test]
    fn the_connection_is_for_reading_and_without_the_cache_of_the_user() {
        let place = tempfile::tempdir().unwrap();
        let file = place.path().join("repository.config");
        let own = r#"{"storage":{"type":"filesystem","config":{"path":"/srv/kopia"}},"caching":{"cacheDirectory":"/c"}}"#;
        fs::write(&file, own).unwrap();
        let kopia = Kopia::new(Some(file.clone().into())).unwrap();
        assert_eq!(kopia.settings["readonly"], json!(true));
        assert_eq!(kopia.settings["caching"], json!({}));
        assert!(kopia.is_repository(Path::new("/srv/kopia")));
        assert_eq!(fs::read_to_string(&file).unwrap(), own);
    }

    #[test]
    fn the_time_to_start_is_taken_off() {
        let seconds = |all: &[u64]| {
            all.iter()
                .map(|time| Duration::from_secs(*time))
                .collect::<Vec<_>>()
        };
        assert!((share_of_work(&seconds(&[1, 1, 6])) - 0.625).abs() < 0.001);
        assert!(share_of_work(&[]).abs() < 0.001);
    }

    proptest::proptest! {
        #[test]
        fn any_line_is_read_without_a_panic(line: Vec<u8>, spaces in "[ -~]{0,80}") {
            let _ = entry(&line, b"root");
            let _ = entry(spaces.as_bytes(), b"");
        }
    }
}
