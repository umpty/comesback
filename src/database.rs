//! Databases from a backup, loaded to see whether they do.
//!
//! `SQLite` opens the restored file itself. A dump of another database is
//! written to a server in a new container without a network. The container ends
//! when its input does, so it goes away with this program, however that ends.

use std::fmt;
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use rusqlite::config::DbConfig;
use rusqlite::{Connection, OpenFlags};

use crate::children::{Call, Children, Finished, Stop, find};
use crate::{compressed, text};

/// What runs in the container.
const SCRIPT: &str = include_str!("database.sh");
/// How dumps of `PostgreSQL` start that only `pg_restore` can read.
const ARCHIVES: [&[u8]; 2] = [b"PGDMP", b"toc.dat"];
/// Bytes kept from the start and from the end of a dump.
const KEPT: usize = 8192;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Postgres,
    Mysql,
    Mariadb,
}

/// Where a dump is loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Database {
    Sqlite,
    Server(Server),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Server {
    kind: Kind,
    image: String,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Postgres => "postgres",
            Self::Mysql => "mysql",
            Self::Mariadb => "mariadb",
        }
    }
}

impl Database {
    /// Reads `sqlite`, `postgres:17` or `postgres:registry/image:tag`.
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        if text == "sqlite" {
            return Ok(Self::Sqlite);
        }
        let (name, version) = text.split_once(':').unwrap_or((text, ""));
        let kind = [Kind::Postgres, Kind::Mysql, Kind::Mariadb]
            .into_iter()
            .find(|kind| kind.name() == name)
            .ok_or_else(|| {
                format!(
                    "'{name}' is not a database this can load: sqlite, postgres, mysql or mariadb"
                )
            })?;
        let is_name =
            |character: char| character.is_ascii_alphanumeric() || "._-/:@".contains(character);
        if version.is_empty() || version.starts_with('-') || !version.chars().all(is_name) {
            return Err(format!(
                "say which version of {name}, at least as new as the server of the dump: {name}:17, for example"
            ));
        }
        let image = if version.contains(['/', ':', '@']) {
            version.to_owned()
        } else {
            format!("{name}:{version}")
        };
        Ok(Self::Server(Server { kind, image }))
    }

    /// The files that belong to a database file.
    pub(crate) fn files_beside(&self, path: &[u8]) -> Vec<Vec<u8>> {
        match self {
            Self::Sqlite => ["-wal", "-journal"]
                .map(|end| [path, end.as_bytes()].concat())
                .into(),
            Self::Server(_) => Vec::new(),
        }
    }
}

impl fmt::Display for Database {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Sqlite => "sqlite",
            Self::Server(server) => &server.image,
        })
    }
}

/// What a loaded database holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Content {
    tables: u64,
    rows: u64,
    /// Roles that a dump names and does not hold.
    roles: u64,
}

impl Content {
    fn in_words(self) -> Result<String, String> {
        let tables = text::count(self.tables, "table", "tables");
        match (self.tables, self.rows) {
            (0, _) => Err("it holds no table".into()),
            (_, 0) => Err(format!("{tables}, and not one row in them")),
            _ => {
                let mut words = format!("{tables}, {}", text::count(self.rows, "row", "rows"));
                if self.roles > 0 {
                    let roles = text::count(self.roles, "role", "roles");
                    words = format!("{words}. {roles} that it names must be made first");
                }
                Ok(words)
            }
        }
    }
}

/// Loads a restored file. The answer is what is in it, or why it does not load.
pub(crate) fn load(
    database: &Database,
    file: File,
    path: &Path,
    children: &Children,
) -> Result<Result<String, String>, Stop> {
    let loaded = match database {
        Database::Sqlite => sqlite(path).map_err(|error| text::message(&error)),
        Database::Server(server) => dump(server, file, children)?,
    };
    children.go_on()?;
    Ok(loaded.and_then(Content::in_words))
}

fn sqlite(path: &Path) -> Result<Content, String> {
    let check = || -> rusqlite::Result<Result<Content, String>> {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NOFOLLOW
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let connection = Connection::open_with_flags(path, flags)?;
        // What is in the file is not trusted.
        connection.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
        connection.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
        let answer: String =
            connection.query_row("PRAGMA integrity_check(1)", [], |row| row.get(0))?;
        if answer != "ok" {
            return Ok(Err(answer));
        }
        let mut names = connection.prepare("SELECT name FROM sqlite_schema WHERE type = 'table' AND rootpage > 0 AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'")?;
        let names: Vec<String> = names
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        let mut rows = 0;
        for name in &names {
            let count = format!("SELECT count(*) FROM \"{}\"", name.replace('"', "\"\""));
            rows += connection
                .query_row(&count, [], |row| row.get::<_, i64>(0))?
                .cast_unsigned();
        }
        Ok(Ok(Content {
            tables: names.len() as u64,
            rows,
            roles: 0,
        }))
    };
    check().map_err(|error| error.to_string())?
}

fn dump(
    server: &Server,
    mut file: File,
    children: &Children,
) -> Result<Result<Content, String>, Stop> {
    let engine = ["docker", "podman"]
        .into_iter()
        .find(|engine| find(engine).is_ok())
        .ok_or_else(|| {
            Stop::Failed(format!(
                "{} needs docker or podman, and neither is installed",
                server.image
            ))
        })?;
    let mut result = None;
    let mut wrong = None;
    let unpacked = compressed::read(&mut file, children, |input| {
        let start = input.fill_buf()?;
        let format = if ARCHIVES.iter().any(|archive| start.starts_with(archive)) {
            "archive"
        } else {
            "text"
        };
        let mut watched = Watched::new(input);
        result = Some(contain(engine, server, format, &mut watched, children));
        io::copy(&mut watched, &mut io::sink())?;
        wrong = cut_off(&watched.start, &watched.end);
        Ok(())
    })?;
    let (finished, said) = result.ok_or_else(|| Stop::Failed("the dump was not read".into()))??;
    if let Some(reason) = unpacked.or(wrong) {
        return Ok(Err(reason));
    }
    let words: Vec<&str> = said.split_whitespace().collect();
    match words[..] {
        ["loaded", tables, rows, roles] if finished.status.success() => {
            let number = |text: &str| {
                text.parse()
                    .map_err(|_| Stop::Failed(format!("{} counts in an unknown way", server.image)))
            };
            Ok(Ok(Content {
                tables: number(tables)?,
                rows: number(rows)?,
                roles: number(roles)?,
            }))
        }
        ["failed", ..] => Ok(Err(text::message(
            said.trim().trim_start_matches("failed "),
        ))),
        // The container itself is the problem, and not the dump.
        _ => Err(Stop::Failed(format!(
            "{} cannot be used. {}",
            server.image,
            finished.explain(engine)
        ))),
    }
}

fn contain(
    engine: &str,
    server: &Server,
    format: &str,
    input: &mut (dyn Read + Send),
    children: &Children,
) -> Result<(Finished, String), Stop> {
    let database = if server.kind == Kind::Postgres {
        "postgres"
    } else {
        "mysql"
    };
    let call = Call::new(engine)?
        .arguments([
            "run",
            "--rm",
            "--interactive",
            "--network",
            "none",
            "--label",
            "comesback",
            "--entrypoint",
            "sh",
        ])
        .arguments([
            "--env",
            &format!("DATABASE={database}"),
            "--env",
            &format!("FORMAT={format}"),
        ])
        .arguments([&server.image, "-c", SCRIPT]);
    let mut said = String::new();
    let finished = children.run(&call, Some(input), |output| {
        output.take(4096).read_to_string(&mut said).map(drop)
    })?;
    Ok((finished, said))
}

/// A dump as text ends with a line that says so. One that was cut off between
/// two statements loads without an error.
fn cut_off(start: &[u8], end: &[u8]) -> Option<String> {
    const ENDS: [(&str, &str); 4] = [
        (
            "-- PostgreSQL database dump",
            "-- PostgreSQL database dump complete",
        ),
        (
            "-- PostgreSQL database cluster dump",
            "-- PostgreSQL database cluster dump complete",
        ),
        ("-- MySQL dump", "-- Dump completed"),
        ("-- MariaDB dump", "-- Dump completed"),
    ];
    let has = |text: &[u8], line: &str| {
        text.split(|byte| *byte == b'\n')
            .any(|found| found.starts_with(line.as_bytes()))
    };
    let (_, last) = ENDS.iter().find(|(first, _)| has(start, first))?;
    (!has(end, last)).then(|| format!("it was cut off: the line '{last}' is missing at its end"))
}

/// Keeps how something starts and how it ends while it is read.
struct Watched<R> {
    inner: R,
    start: Vec<u8>,
    end: Vec<u8>,
}

impl<R> Watched<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            start: Vec::new(),
            end: Vec::new(),
        }
    }
}

impl<R: Read> Read for Watched<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buffer)?;
        let read = &buffer[..count];
        let missing = KEPT - self.start.len();
        self.start.extend_from_slice(&read[..count.min(missing)]);
        self.end
            .extend_from_slice(&read[count.saturating_sub(KEPT)..]);
        let surplus = self.end.len().saturating_sub(KEPT);
        self.end.drain(..surplus);
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_name_of_a_database() {
        let image = |text: &str| Database::parse(text).map(|database| database.to_string());
        assert_eq!(image("sqlite"), Ok("sqlite".into()));
        assert_eq!(image("postgres:17"), Ok("postgres:17".into()));
        assert_eq!(
            image("postgres:postgis/postgis:17-3.5"),
            Ok("postgis/postgis:17-3.5".into())
        );
        for wrong in [
            "postgres",
            "postgres:",
            "mysql:--privileged",
            "mysql:8 4",
            "mongo:8",
        ] {
            assert!(image(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_dump_without_its_last_line_was_cut_off() {
        let start = b"--\n-- PostgreSQL database dump\n--\n";
        assert_eq!(
            cut_off(
                start,
                b"...\n--\n-- PostgreSQL database dump complete\n--\n\n"
            ),
            None
        );
        assert!(cut_off(start, b"COPY t FROM stdin;\n1\n").is_some());
        assert!(cut_off(b"/*M!999999 */ \n-- MariaDB dump 10.19\n", b"INSERT\n").is_some());
        assert_eq!(cut_off(b"CREATE TABLE t (a int);", b""), None);
    }

    #[test]
    fn keeps_the_start_and_the_end() {
        let bytes: Vec<u8> = (0..30_000_u32).map(|number| (number % 251) as u8).collect();
        let mut watched = Watched::new(&bytes[..]);
        io::copy(&mut watched, &mut io::sink()).unwrap();
        assert_eq!(watched.start, bytes[..KEPT]);
        assert_eq!(watched.end, bytes[bytes.len() - KEPT..]);
    }

    #[test]
    fn opens_a_sqlite_database() {
        let place = tempfile::tempdir().unwrap();
        let path = place.path().canonicalize().unwrap().join("app.db");
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch("CREATE TABLE \"a \"\"b\" (x)")
            .unwrap();
        assert!(
            sqlite(&path)
                .unwrap()
                .in_words()
                .unwrap_err()
                .contains("not one row")
        );
        connection
            .execute_batch("INSERT INTO \"a \"\"b\" VALUES (1), (2)")
            .unwrap();
        drop(connection);
        assert_eq!(
            sqlite(&path).unwrap().in_words(),
            Ok("1 table, 2 rows".into())
        );
        std::fs::write(&path, vec![7; 5000]).unwrap();
        assert!(sqlite(&path).unwrap_err().contains("not a database"));
        assert!(sqlite(&place.path().join("none")).is_err());
    }
}
