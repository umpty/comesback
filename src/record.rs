//! What earlier runs restored, in one `SQLite` file.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};

use crate::children::Stop;
use crate::report::Report;
use crate::size::Size;
use crate::snapshot::Entry;
use crate::text;

/// The version of the tables below.
const VERSION: i64 = 1;
const FILE: &str = "record.db";
/// Another run may be writing its result.
const PATIENCE: Duration = Duration::from_secs(60);
/// Runs kept of every series.
const KEPT_RUNS: u32 = 1000;

const TABLES: &str = "
CREATE TABLE series (
    id INTEGER PRIMARY KEY,
    tool TEXT NOT NULL,
    repository TEXT NOT NULL,
    name TEXT NOT NULL,
    files INTEGER,
    bytes INTEGER,
    left_files INTEGER,
    left_bytes INTEGER,
    UNIQUE (tool, repository, name)
) STRICT;
CREATE TABLE restored (
    series INTEGER NOT NULL REFERENCES series,
    path BLOB NOT NULL,
    version BLOB NOT NULL,
    time INTEGER NOT NULL,
    PRIMARY KEY (series, path)
) STRICT, WITHOUT ROWID;
CREATE TABLE failed (
    series INTEGER NOT NULL REFERENCES series,
    path BLOB NOT NULL,
    PRIMARY KEY (series, path)
) STRICT, WITHOUT ROWID;
CREATE TABLE missing (
    series INTEGER NOT NULL REFERENCES series,
    path BLOB NOT NULL,
    snapshot BLOB NOT NULL,
    PRIMARY KEY (series, path)
) STRICT, WITHOUT ROWID;
CREATE TABLE changed (
    series INTEGER NOT NULL REFERENCES series,
    path BLOB NOT NULL,
    version BLOB NOT NULL,
    modified INTEGER NOT NULL,
    touched INTEGER NOT NULL,
    PRIMARY KEY (series, path)
) STRICT, WITHOUT ROWID;
CREATE TABLE told (
    series INTEGER NOT NULL REFERENCES series,
    gap BLOB NOT NULL,
    time INTEGER NOT NULL,
    PRIMARY KEY (series, gap)
) STRICT, WITHOUT ROWID;
CREATE TABLE directory (
    series INTEGER NOT NULL REFERENCES series,
    path BLOB NOT NULL,
    files INTEGER NOT NULL,
    PRIMARY KEY (series, path)
) STRICT, WITHOUT ROWID;
CREATE TABLE run (
    id INTEGER PRIMARY KEY,
    time INTEGER NOT NULL,
    series INTEGER REFERENCES series,
    report TEXT NOT NULL
) STRICT;
CREATE INDEX run_of_series ON run (series, id);
";

/// Names a path, or one version of a file, without storing the name.
pub(crate) type Key = [u8; 16];

/// One version of a file: another size or date is another version.
pub(crate) fn file_key(entry: &Entry) -> Key {
    let mut hasher = blake3::Hasher::new_derive_key("comesback 1 version of a file");
    hasher.update(&entry.size.to_le_bytes());
    hasher.update(&entry.modified.to_le_bytes());
    hasher.update(&entry.path);
    finish(&hasher)
}

pub(crate) fn path_key(path: &[u8]) -> Key {
    let mut hasher = blake3::Hasher::new_derive_key("comesback 1 path");
    hasher.update(path);
    finish(&hasher)
}

fn finish(hasher: &blake3::Hasher) -> Key {
    let mut key = Key::default();
    hasher.finalize_xof().fill(&mut key);
    key
}

/// What is known about a series before a run.
#[derive(Debug, Default)]
pub(crate) struct Past {
    /// The version of every path that was last restored.
    pub(crate) restored: HashMap<Key, Version>,
    /// Paths that did not come back in the last try.
    pub(crate) failed: HashSet<Key>,
    /// Live paths that were not in the snapshot, and the first one that they
    /// were missed in.
    pub(crate) missing: HashMap<Key, Key>,
    pub(crate) size: Option<Size>,
    /// Files and bytes that the last run left unproven.
    pub(crate) left: Option<(u64, u64)>,
    /// Files that were other ones than in the snapshot.
    pub(crate) changed: HashMap<Key, Change>,
    /// Gaps that the user was told about, and when.
    pub(crate) told: HashMap<Key, i64>,
    /// Another number for every run.
    pub(crate) turn: u64,
}

/// A live file that was another one than in the snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Change {
    /// The version in that snapshot.
    pub(crate) version: Key,
    /// The date of the live file, in nanoseconds since 1970.
    pub(crate) modified: i64,
    /// When it was surely there with this date.
    pub(crate) touched: i64,
}

/// One version of a file that came back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Version {
    pub(crate) key: Key,
    /// In seconds since 1970.
    pub(crate) time: i64,
}

impl Past {
    /// When this version of a file last came back.
    pub(crate) fn proven(&self, entry: &Entry) -> Option<i64> {
        let version = self.restored.get(&path_key(&entry.path))?;
        (version.key == file_key(entry)).then_some(version.time)
    }
}

/// What a run adds to what is known about a series.
#[derive(Debug, Default)]
pub(crate) struct Learned {
    /// Paths that came back, and the version.
    pub(crate) good: Vec<(Key, Key)>,
    pub(crate) failed: Vec<Key>,
    /// Paths that failed before and are no longer in the snapshot.
    pub(crate) resolved: Vec<Key>,
    /// Paths that are no longer in the snapshot, or did not come back.
    pub(crate) forgotten: Vec<Key>,
    /// Set when the live files were searched.
    pub(crate) missing: Option<Vec<(Key, Key)>>,
    /// Set when the snapshot is the measure for the next ones.
    pub(crate) size: Option<Size>,
    pub(crate) left: Option<(u64, u64)>,
    /// Set when the live files were looked at.
    pub(crate) changed: Option<HashMap<Key, Change>>,
    /// Gaps that are told now.
    pub(crate) told: Vec<Key>,
    /// Those that were told before this time may be forgotten.
    pub(crate) told_since: i64,
}

/// The file with all of it.
#[derive(Debug)]
pub(crate) struct Record {
    connection: Connection,
    path: PathBuf,
}

impl Record {
    pub(crate) fn is_there(directory: &Path) -> bool {
        directory.join(FILE).exists()
    }

    /// Opens the record, and makes an empty one when there is none.
    pub(crate) fn open(directory: &Path) -> Result<Self, Stop> {
        let path = directory.join(FILE);
        let failed = |error: std::io::Error| {
            Stop::Failed(format!(
                "cannot open the record {}: {error}",
                text::path(&path)
            ))
        };
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(directory)
            .map_err(failed)?;
        fs::File::options()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(&path)
            .map_err(failed)?;
        let connection = Connection::open(&path).map_err(|error| wrong(&path, &error))?;
        let mut record = Self { connection, path };
        record.prepare()?;
        Ok(record)
    }

    fn prepare(&mut self) -> Result<(), Stop> {
        let version = self.with(|connection| {
            connection.busy_timeout(PATIENCE)?;
            connection.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
        })?;
        if version > VERSION {
            return Err(Stop::Failed(format!(
                "the record {} was written by a newer version of comesback. Update this one",
                text::path(&self.path)
            )));
        }
        if version == VERSION {
            return Ok(());
        }
        self.write(|change| {
            // Another run may have been faster.
            let version: i64 = change.query_row("PRAGMA user_version", [], |row| row.get(0))?;
            if version == 0 {
                change.execute_batch(TABLES)?;
                change.pragma_update(None, "user_version", VERSION)?;
            }
            Ok(())
        })
    }

    fn with<T>(&self, work: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T, Stop> {
        work(&self.connection).map_err(|error| wrong(&self.path, &error))
    }

    fn write<T>(
        &mut self,
        work: impl FnOnce(&Transaction) -> rusqlite::Result<T>,
    ) -> Result<T, Stop> {
        let result = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .and_then(|change| {
                let result = work(&change)?;
                change.commit()?;
                Ok(result)
            });
        result.map_err(|error| wrong(&self.path, &error))
    }

    /// The names of all series that were checked in a repository.
    pub(crate) fn series(&self, tool: &str, repository: &str) -> Result<Vec<String>, Stop> {
        self.with(|connection| {
            connection
                .prepare("SELECT name FROM series WHERE tool = ? AND repository = ? ORDER BY name")?
                .query_map([tool, repository], |row| row.get(0))?
                .collect()
        })
    }

    /// Everything known about a series.
    pub(crate) fn past(&self, tool: &str, repository: &str, series: &str) -> Result<Past, Stop> {
        self.with(|connection| {
            let found = connection
                .query_row(
                    "SELECT id, files, bytes, left_files, left_bytes FROM series WHERE tool = ? AND repository = ? AND name = ?",
                    [tool, repository, series],
                    |row| Ok((row.get::<_, i64>(0)?, pair(row, 1)?, pair(row, 3)?)),
                )
                .optional()?;
            let Some((id, size, left)) = found else {
                return Ok(Past::default());
            };
            let last: Option<i64> = connection.query_row("SELECT max(id) FROM run WHERE series = ?", [id], |row| row.get(0))?;
            let mut past = Past {
                turn: last.unwrap_or(0).cast_unsigned(),
                left,
                ..Past::default()
            };
            let mut rows = connection.prepare("SELECT path, version, time FROM restored WHERE series = ?")?;
            for row in rows.query_map([id], |row| Ok((row.get(0)?, Version { key: row.get(1)?, time: row.get(2)? })))? {
                let (path, version) = row?;
                past.restored.insert(path, version);
            }
            let mut rows = connection.prepare("SELECT path FROM failed WHERE series = ?")?;
            for key in rows.query_map([id], |row| row.get(0))? {
                past.failed.insert(key?);
            }
            let mut rows = connection.prepare("SELECT path, snapshot FROM missing WHERE series = ?")?;
            for row in rows.query_map([id], |row| Ok((row.get(0)?, row.get(1)?)))? {
                let (path, snapshot) = row?;
                past.missing.insert(path, snapshot);
            }
            let mut rows = connection.prepare("SELECT path, version, modified, touched FROM changed WHERE series = ?")?;
            for row in rows.query_map([id], |row| Ok((row.get(0)?, Change { version: row.get(1)?, modified: row.get(2)?, touched: row.get(3)? })))? {
                let (path, change) = row?;
                past.changed.insert(path, change);
            }
            let mut rows = connection.prepare("SELECT gap, time FROM told WHERE series = ?")?;
            for row in rows.query_map([id], |row| Ok((row.get(0)?, row.get(1)?)))? {
                let (gap, time) = row?;
                past.told.insert(gap, time);
            }
            if let Some((files, bytes)) = size {
                let mut size = Size { files, bytes, ..Size::default() };
                let mut rows = connection.prepare("SELECT path, files FROM directory WHERE series = ?")?;
                for row in rows.query_map([id], |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, i64>(1)?)))? {
                    let (path, files) = row?;
                    size.directories.insert(path.into(), files.cast_unsigned());
                }
                past.size = Some(size);
            }
            Ok(past)
        })
    }

    /// Adds the result of a run.
    pub(crate) fn save(
        &mut self,
        time: i64,
        report: &Report,
        learned: &Learned,
    ) -> Result<(), Stop> {
        let short = report
            .shortened()
            .map_err(|error| Stop::Failed(format!("the report cannot be stored: {error}")))?;
        self.write(|change| {
            let series = match &report.series {
                Some(name) => {
                    change.execute(
                        "INSERT INTO series (tool, repository, name) VALUES (?, ?, ?) ON CONFLICT DO NOTHING",
                        [report.tool, &report.repository, name],
                    )?;
                    Some(change.query_row(
                        "SELECT id FROM series WHERE tool = ? AND repository = ? AND name = ?",
                        [report.tool, &report.repository, name],
                        |row| row.get::<_, i64>(0),
                    )?)
                }
                None => None,
            };
            change.execute("INSERT INTO run (time, series, report) VALUES (?, ?, ?)", params![time, series, short])?;
            change.execute(
                "DELETE FROM run WHERE series IS ?1 AND id <= (SELECT id FROM run WHERE series IS ?1 ORDER BY id DESC LIMIT 1 OFFSET ?2)",
                params![series, KEPT_RUNS],
            )?;
            series.map_or(Ok(()), |series| learn(change, series, time, learned))
        })
    }

    /// The reports of earlier runs with their times, the oldest first.
    pub(crate) fn runs(&self, limit: u32) -> Result<Vec<(i64, String)>, Stop> {
        self.with(|connection| {
            connection
                .prepare("SELECT time, report FROM (SELECT id, time, report FROM run ORDER BY id DESC LIMIT ?) ORDER BY id")?
                .query_map([limit], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect()
        })
    }
}

/// Two numbers that are there together or not at all.
fn pair(row: &Row, first: usize) -> rusqlite::Result<Option<(u64, u64)>> {
    let one: Option<i64> = row.get(first)?;
    let other: Option<i64> = row.get(first + 1)?;
    Ok(one
        .zip(other)
        .map(|(one, other)| (one.cast_unsigned(), other.cast_unsigned())))
}

fn learn(change: &Transaction, series: i64, time: i64, learned: &Learned) -> rusqlite::Result<()> {
    let each = |statement: &str, keys: &mut dyn Iterator<Item = &Key>| -> rusqlite::Result<()> {
        let mut statement = change.prepare(statement)?;
        for key in keys {
            statement.execute(params![series, key])?;
        }
        Ok(())
    };
    each(
        "DELETE FROM restored WHERE series = ? AND path = ?",
        &mut learned.forgotten.iter(),
    )?;
    let good = learned.good.iter().map(|(path, _)| path);
    each(
        "DELETE FROM failed WHERE series = ? AND path = ?",
        &mut good.chain(&learned.resolved),
    )?;
    each(
        "INSERT INTO failed (series, path) VALUES (?, ?) ON CONFLICT DO NOTHING",
        &mut learned.failed.iter(),
    )?;
    let mut statement = change.prepare(
        "INSERT OR REPLACE INTO restored (series, path, version, time) VALUES (?, ?, ?, ?)",
    )?;
    for (path, version) in &learned.good {
        statement.execute(params![series, path, version, time])?;
    }
    if let Some(missing) = &learned.missing {
        change.execute("DELETE FROM missing WHERE series = ?", [series])?;
        let mut statement = change
            .prepare("INSERT OR IGNORE INTO missing (series, path, snapshot) VALUES (?, ?, ?)")?;
        for (path, snapshot) in missing {
            statement.execute(params![series, path, snapshot])?;
        }
    }
    if let Some((files, bytes)) = learned.left {
        change.execute(
            "UPDATE series SET left_files = ?, left_bytes = ? WHERE id = ?",
            params![files.cast_signed(), bytes.cast_signed(), series],
        )?;
    }
    if let Some(changes) = &learned.changed {
        change.execute("DELETE FROM changed WHERE series = ?", [series])?;
        let mut statement = change.prepare(
            "INSERT INTO changed (series, path, version, modified, touched) VALUES (?, ?, ?, ?, ?)",
        )?;
        for (path, found) in changes {
            statement.execute(params![
                series,
                path,
                found.version,
                found.modified,
                found.touched
            ])?;
        }
    }
    change.execute(
        "DELETE FROM told WHERE series = ? AND time < ?",
        params![series, learned.told_since],
    )?;
    let mut statement =
        change.prepare("INSERT OR REPLACE INTO told (series, gap, time) VALUES (?, ?, ?)")?;
    for gap in &learned.told {
        statement.execute(params![series, gap, time])?;
    }
    if let Some(size) = &learned.size {
        change.execute(
            "UPDATE series SET files = ?, bytes = ? WHERE id = ?",
            params![size.files.cast_signed(), size.bytes.cast_signed(), series],
        )?;
        change.execute("DELETE FROM directory WHERE series = ?", [series])?;
        let mut statement =
            change.prepare("INSERT INTO directory (series, path, files) VALUES (?, ?, ?)")?;
        for (path, files) in &size.directories {
            statement.execute(params![series, path, files.cast_signed()])?;
        }
    }
    Ok(())
}

fn wrong(path: &Path, error: &rusqlite::Error) -> Stop {
    Stop::Failed(format!(
        "cannot use the record {}: {error}",
        text::path(path)
    ))
}

/// Where the record is unless the user says otherwise.
pub(crate) fn default_directory() -> Option<PathBuf> {
    let set = |name| {
        std::env::var_os(name)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    };
    let below_home = if cfg!(target_os = "macos") {
        "Library/Application Support"
    } else {
        ".local/state"
    };
    let base = set("XDG_STATE_HOME")
        .filter(|path| path.is_absolute())
        .or_else(|| Some(set("HOME")?.join(below_home)))?;
    Some(base.join("comesback"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::Kind;
    use crate::snapshot::tests::entry;

    fn report(series: &str) -> Report {
        let mut report = Report::new("restic", "/srv/backup".into());
        report.series = Some(series.into());
        report
    }

    #[test]
    fn remembers_what_a_run_learned() {
        let place = tempfile::tempdir().unwrap();
        let (one, two) = (path_key(b"one"), path_key(b"two"));
        let size = Size {
            files: 5,
            bytes: 50,
            directories: HashMap::from([(Box::from(&b"home/ann"[..]), 20)]),
        };
        let mut record = Record::open(place.path()).unwrap();
        let change = Change {
            version: two,
            modified: 3,
            touched: 4,
        };
        let learned = Learned {
            good: vec![(one, two), (two, two)],
            failed: vec![one, two],
            missing: Some(vec![(one, two)]),
            size: Some(size.clone()),
            left: Some((7, 70)),
            changed: Some(HashMap::from([(one, change)])),
            told: vec![two],
            ..Learned::default()
        };
        record.save(100, &report("a"), &learned).unwrap();
        let learned = Learned {
            good: vec![(one, one)],
            forgotten: vec![two],
            ..Learned::default()
        };
        record.save(200, &report("a"), &learned).unwrap();
        record.save(300, &report("b"), &Learned::default()).unwrap();
        drop(record);

        let record = Record::open(place.path()).unwrap();
        let past = record.past("restic", "/srv/backup", "a").unwrap();
        let version = Version {
            key: one,
            time: 200,
        };
        assert_eq!(past.restored, HashMap::from([(one, version)]));
        assert_eq!(past.missing, HashMap::from([(one, two)]));
        assert_eq!(past.left, Some((7, 70)));
        assert_eq!(past.changed, HashMap::from([(one, change)]));
        assert_eq!(past.told, HashMap::from([(two, 100)]));
        assert_eq!(past.failed, HashSet::from([two]));
        assert_eq!(past.size, Some(size));
        assert!(
            record
                .past("restic", "/srv/backup", "b")
                .unwrap()
                .size
                .is_none()
        );
        assert_eq!(
            record.past("borg", "/srv/backup", "a").unwrap().restored,
            HashMap::new()
        );
        let times: Vec<i64> = record
            .runs(2)
            .unwrap()
            .into_iter()
            .map(|run| run.0)
            .collect();
        assert_eq!(times, [200, 300]);
    }

    #[test]
    fn keeps_a_limited_number_of_runs_of_every_series() {
        let place = tempfile::tempdir().unwrap();
        let mut record = Record::open(place.path()).unwrap();
        record
            .save(0, &report("other"), &Learned::default())
            .unwrap();
        for time in 1..=i64::from(KEPT_RUNS) + 2 {
            record
                .save(time, &report("a"), &Learned::default())
                .unwrap();
        }
        let times: Vec<i64> = record
            .runs(5000)
            .unwrap()
            .into_iter()
            .map(|run| run.0)
            .collect();
        assert_eq!(times.len(), KEPT_RUNS as usize + 1);
        assert_eq!(times[..2], [0, 3]);
    }

    #[test]
    fn a_record_of_a_newer_version_is_left_alone() {
        let place = tempfile::tempdir().unwrap();
        drop(Record::open(place.path()).unwrap());
        let path = place.path().join(FILE);
        Connection::open(&path)
            .unwrap()
            .pragma_update(None, "user_version", VERSION + 1)
            .unwrap();
        let before = fs::read(&path).unwrap();
        assert!(
            Record::open(place.path())
                .unwrap_err()
                .to_string()
                .contains("newer version")
        );
        assert_eq!(fs::read(&path).unwrap(), before);
        fs::write(&path, "this is not a database, but it is long enough").unwrap();
        assert!(
            Record::open(place.path())
                .unwrap_err()
                .to_string()
                .contains("cannot use the record")
        );
    }

    #[test]
    fn another_date_or_size_is_another_version() {
        let one = entry("a", Kind::File, 1);
        let mut other = one.clone();
        assert_eq!(file_key(&one), file_key(&other));
        other.modified = 1;
        assert_ne!(file_key(&one), file_key(&other));
        assert_ne!(file_key(&one), file_key(&entry("a", Kind::File, 2)));
        assert_ne!(file_key(&one), path_key(b"a"));
    }
}
