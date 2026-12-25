//! Databases from a backup, loaded to see whether they do.
//!
//! `SQLite` opens the restored file itself. A dump of another database is
//! written to a server in a new container without a network. The container ends
//! when its input does, so it goes away with this program, however that ends.

use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek};
use std::path::Path;

use rusqlite::config::DbConfig;
use rusqlite::{Connection, OpenFlags};

use crate::children::{Call, Children, Finished, Stop, find};
use crate::source::tar::read_to_end;
use crate::{compressed, text};

const ENGINE: &str = "docker";
/// What runs in the container.
const SCRIPT: &str = include_str!("database.sh");
/// How dumps of `PostgreSQL` start that only `pg_restore` can read.
const ARCHIVES: [&[u8]; 2] = [b"PGDMP", TAR];
const TAR: &[u8] = b"toc.dat";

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

/// A database that loaded.
#[derive(Debug)]
pub(crate) struct Loaded {
    /// What is in it, in words.
    pub(crate) content: String,
    /// Whether the end of the dump is known to be there.
    pub(crate) has_end: bool,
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
) -> Result<Result<Loaded, String>, Stop> {
    let loaded = match database {
        Database::Sqlite => sqlite(path)
            .map(|content| (content, true))
            .map_err(|error| text::message(&error)),
        Database::Server(server) => dump(server, file, children)?,
    };
    children.go_on()?;
    Ok(loaded.and_then(|(content, has_end)| {
        let content = content.in_words()?;
        Ok(Loaded { content, has_end })
    }))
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
) -> Result<Result<(Content, bool), String>, Stop> {
    if find(ENGINE).is_err() {
        let message = format!("{} needs docker, and it is not installed", server.image);
        return Err(Stop::Failed(message));
    }
    if let Some(reason) = cut_archive(&mut file, children)? {
        return Ok(Err(reason));
    }
    let mut result = None;
    let mut end = End::Unknown;
    let unpacked = compressed::read(&mut file, children, |input| {
        let start = input.fill_buf()?;
        let format = if ARCHIVES.iter().any(|archive| start.starts_with(archive)) {
            "archive"
        } else {
            "text"
        };
        let mut watched = Watched {
            inner: input,
            marks: Marks::default(),
        };
        result = Some(contain(server, format, &mut watched, children));
        io::copy(&mut watched, &mut io::sink())?;
        // pg_restore knows when an archive of its own format is not complete.
        end = if format == "archive" {
            End::There
        } else {
            watched.marks.end()
        };
        Ok(())
    })?;
    let (finished, said) = result.ok_or_else(|| Stop::Failed("the dump was not read".into()))??;
    if let Some(reason) = unpacked.or(end.fault()) {
        return Ok(Err(reason));
    }
    let words: Vec<&str> = said.split_whitespace().collect();
    match words[..] {
        ["loaded", tables, rows, roles] if finished.status.success() => {
            let number = |text: &str| {
                text.parse()
                    .map_err(|_| Stop::Failed(format!("{} counts in an unknown way", server.image)))
            };
            let content = Content {
                tables: number(tables)?,
                rows: number(rows)?,
                roles: number(roles)?,
            };
            Ok(Ok((content, end == End::There)))
        }
        ["failed", ..] => Ok(Err(text::message(
            said.trim().trim_start_matches("failed "),
        ))),
        // The container itself is the problem, and not the dump.
        _ => Err(Stop::Failed(format!(
            "{} cannot be used. {}",
            server.image,
            finished.explain(ENGINE)
        ))),
    }
}

/// Tells when a dump in the format of tar was cut off. `pg_restore` loads what is
/// there and says nothing.
fn cut_archive(file: &mut File, children: &Children) -> Result<Option<String>, Stop> {
    let mut wrong = None;
    compressed::read(file, children, |input| {
        if input.fill_buf()?.starts_with(TAR) {
            wrong = read_to_end(input).err();
        }
        io::copy(input, &mut io::sink()).map(drop)
    })?;
    file.rewind()
        .map_err(Stop::io("cannot read the dump again"))?;
    Ok(wrong.map(|error| format!("it cannot be read to its end: {error}")))
}

fn contain(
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
    let call = Call::new(ENGINE)?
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

/// Whether a dump as text is there to its end. One that was cut off between two
/// statements loads without an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    There,
    CutOff {
        begun: u64,
        ended: u64,
    },
    /// Nothing in it tells.
    Unknown,
}

impl End {
    fn fault(self) -> Option<String> {
        let Self::CutOff { begun, ended } = self else {
            return None;
        };
        let begun = text::count(begun, "dump begins", "dumps begin");
        let ended = text::count(ended, "ends", "end");
        Some(format!("it was cut off: {begun} in it, and {ended}"))
    }
}

/// Counts the lines with which dump programs mark a beginning and an end.
#[derive(Debug, Default)]
struct Marks {
    /// The start of the line that is being read.
    line: Vec<u8>,
    begun: u64,
    ended: u64,
    /// Whether there are statements behind the last end.
    goes_on: bool,
}

impl Marks {
    /// Longer than every mark.
    const KEPT: usize = 64;

    fn read(&mut self, mut bytes: &[u8]) {
        while let Some(end) = bytes.iter().position(|byte| *byte == b'\n') {
            self.keep(&bytes[..end]);
            self.end_line();
            bytes = &bytes[end + 1..];
        }
        self.keep(bytes);
    }

    fn keep(&mut self, part: &[u8]) {
        let room = Self::KEPT - self.line.len();
        self.line.extend_from_slice(&part[..part.len().min(room)]);
    }

    fn end_line(&mut self) {
        let is_end = |line: &[u8]| {
            line == b"-- PostgreSQL database dump complete"
                || line == b"-- PostgreSQL database cluster dump complete"
                || line.starts_with(b"-- Dump completed")
        };
        let is_beginning = |line: &[u8]| {
            line == b"-- PostgreSQL database dump"
                || line == b"-- PostgreSQL database cluster dump"
                || line.starts_with(b"-- MySQL dump ")
                || line.starts_with(b"-- MariaDB dump ")
        };
        let line = self.line.trim_ascii_end();
        if is_end(line) {
            self.ended += 1;
            self.goes_on = false;
        } else if is_beginning(line) {
            self.begun += 1;
            self.goes_on = false;
        } else if !line.is_empty() && !line.starts_with(b"--") && !line.starts_with(b"\\unrestrict")
        {
            self.goes_on = true;
        }
        self.line.clear();
    }

    fn end(&mut self) -> End {
        self.end_line();
        if self.begun > self.ended {
            return End::CutOff {
                begun: self.begun,
                ended: self.ended,
            };
        }
        if self.begun == self.ended && self.begun > 0 && !self.goes_on {
            End::There
        } else {
            End::Unknown
        }
    }
}

/// Looks for marks in what is read.
struct Watched<R> {
    inner: R,
    marks: Marks,
}

impl<R: Read> Read for Watched<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.marks.read(&buffer[..count]);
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
    fn every_dump_that_begins_has_to_end() {
        let end = |text: &str| {
            let one = Marks::default();
            let many = text.as_bytes().chunks(3).fold(one, |mut marks, part| {
                marks.read(part);
                marks
            });
            let mut whole = Marks::default();
            whole.read(text.as_bytes());
            let (mut many, whole) = (many, whole.end());
            assert_eq!(many.end(), whole);
            whole
        };
        let postgres = "--\n-- PostgreSQL database dump\n--\nCOPY\n";
        let complete = "--\n-- PostgreSQL database dump complete\n--\n\n\\unrestrict x\n";
        let whole = format!("{postgres}{complete}");
        assert_eq!(end(&whole), End::There);
        assert_eq!(end(postgres), End::CutOff { begun: 1, ended: 0 });
        assert_eq!(end(&format!("{whole}{whole}")), End::There);
        assert_eq!(
            end(&format!("{whole}{postgres}")),
            End::CutOff { begun: 2, ended: 1 }
        );
        assert_eq!(
            end(&format!("{whole}CREATE TABLE t (a int);\n")),
            End::Unknown
        );
        assert_eq!(
            end(
                "/*M!999999 */ \n-- MariaDB dump 10.19  Distrib\nINSERT\n-- Dump completed on 2026-12-25"
            ),
            End::There
        );
        assert_eq!(
            end("-- MySQL dump 10.13\r\nINSERT\r\n"),
            End::CutOff { begun: 1, ended: 0 }
        );
        assert_eq!(end("CREATE TABLE t (a int);\n"), End::Unknown);
        assert_eq!(end(""), End::Unknown);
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
