//! restic, from version 0.14.

use std::borrow::Cow;
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::Deserialize;

use super::{Choice, Inventory, Restored, Source, Tools};
use crate::children::{Call, Finished, Stop, read_line, summary};
use crate::remark::Remark;
use crate::snapshot::{Entry, Kind, Listing, Snapshot, Twice, nanoseconds, series};
use crate::text;

const PROGRAM: &str = "restic";
/// What restic writes for a byte that is not UTF-8.
const REPLACEMENT: &str = "\u{fffd}";
const REPOSITORY: &str = "RESTIC_REPOSITORY";
const REPOSITORY_FILE: &str = "RESTIC_REPOSITORY_FILE";
/// The most that one call gets in patterns as arguments.
const MAX_ARGUMENTS: usize = 100_000;
/// The first version that reads patterns to include from a file.
const INCLUDE_FILE: (u32, u32) = (0, 17);

#[derive(Debug)]
pub(crate) struct Restic {
    /// Exactly as restic gets it.
    repository: String,
    local: Option<PathBuf>,
}

#[derive(Deserialize)]
struct FoundSnapshot {
    id: String,
    time: Timestamp,
    #[serde(default)]
    hostname: String,
    #[serde(default)]
    paths: Vec<String>,
}

#[derive(Deserialize)]
struct Node<'a> {
    #[serde(borrow, default)]
    path: Option<Cow<'a, str>>,
    #[serde(borrow, default, rename = "type")]
    kind: Option<Cow<'a, str>>,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    mtime: Option<Timestamp>,
}

#[derive(Deserialize)]
struct Said {
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    error: Option<SaidError>,
    #[serde(default)]
    item: Option<String>,
}

#[derive(Deserialize)]
struct SaidError {
    #[serde(default)]
    message: Option<String>,
}

impl Restic {
    /// Uses the given repository, or the one restic itself would use.
    pub(crate) fn new(repository: Option<OsString>) -> Result<Self, Stop> {
        let repository = match repository
            .or_else(|| std::env::var_os(REPOSITORY).filter(|value| !value.is_empty()))
        {
            Some(repository) => repository,
            None => match std::env::var_os(REPOSITORY_FILE) {
                Some(file) => {
                    let file = PathBuf::from(file);
                    let content = fs::read_to_string(&file)
                        .map_err(Stop::io(format!("cannot read {}", text::path(&file))))?;
                    content.trim().into()
                }
                None => {
                    return Err(Stop::Failed(format!(
                        "no repository: name it, or set {REPOSITORY} as for restic"
                    )));
                }
            },
        };
        let repository = repository.into_string().map_err(|repository| {
            Stop::Failed(format!(
                "{} is not UTF-8",
                text::escape(repository.as_bytes())
            ))
        })?;
        let local = local(&repository)
            .map(std::path::absolute)
            .transpose()
            .map_err(Stop::io("cannot find the repository"))?;
        Ok(Self { repository, local })
    }

    fn call(&self, tools: &Tools) -> Result<Call, Stop> {
        let call = Call::new(PROGRAM)?
            .set(REPOSITORY, &self.repository)
            .unset(REPOSITORY_FILE)
            .arguments(["--no-lock", "--json"]);
        // The cache on this machine would hide what is missing or damaged in the
        // repository. A remote repository gets a new one for this run only.
        Ok(match self.local {
            Some(_) => call.argument("--no-cache"),
            None => call
                .argument("--cache-dir")
                .argument(tools.guard.directory("cache")?),
        })
    }

    fn version(tools: &Tools) -> Result<(u32, u32), Stop> {
        let mut said = String::new();
        tools
            .children
            .run(&Call::new(PROGRAM)?.argument("version"), None, |output| {
                output.take(1000).read_to_string(&mut said).map(drop)
            })?;
        let mut numbers = said
            .split(|character: char| !character.is_ascii_digit())
            .filter_map(|number| number.parse().ok());
        match (numbers.next(), numbers.next()) {
            (Some(major), Some(minor)) => Ok((major, minor)),
            _ => Err(Stop::Failed(
                "restic does not say which version it is".into(),
            )),
        }
    }

    fn restore_part(
        &self,
        snapshot: &Snapshot,
        target: &Path,
        patterns: Vec<OsString>,
        tools: &Tools,
        restored: &mut Restored,
    ) -> Result<(), Stop> {
        let call = self
            .call(tools)?
            .arguments(["restore", "--verify", "--target"])
            .argument(target)
            .arguments(patterns)
            .argument("--")
            .argument(&snapshot.handle);
        let mut said = Vec::new();
        let finished = tools.children.run(&call, None, |output| {
            let mut line = Vec::new();
            while read_line(output, b'\n', &mut line)? {
                if said.len() < 100_000 && line.windows(5).any(|word| word == b"error") {
                    said.push(text::message(&String::from_utf8_lossy(&line)));
                }
            }
            Ok(())
        })?;
        restored.took += finished.took;
        if finished.status.success() {
            return Ok(());
        }
        let mut other = Vec::new();
        for line in finished
            .complaints
            .lines()
            .chain(said.iter().map(String::as_str))
        {
            match failed_item(line) {
                Some((item, message)) if item != "/" => {
                    restored
                        .damaged
                        .entry(item.trim_start_matches('/').as_bytes().into())
                        .or_insert(message);
                }
                _ => other.extend(plain(line)),
            }
        }
        let only_counted = matches!(&other[..], [count] if count.starts_with("Fatal: There were"));
        if restored.damaged.is_empty() || !only_counted || finished.complaints.cut {
            restored.trouble = Some(explain(&finished, &other));
        }
        Ok(())
    }
}

impl Source for Restic {
    fn name(&self) -> String {
        text::message(&self.repository)
    }

    fn precision(&self) -> i64 {
        1
    }

    fn inventory(&self, tools: &Tools) -> Result<Inventory, Stop> {
        let mut found = Ok(None);
        let finished =
            tools
                .children
                .run(&self.call(tools)?.argument("snapshots"), None, |output| {
                    // Before version 0.17 a message about a damaged snapshot can come first.
                    found = serde_json::from_reader(output);
                    Ok(())
                })?;
        if !finished.status.success() {
            return Err(Stop::Failed(explain(&finished, &said(&finished))));
        }
        let found: Option<Vec<FoundSnapshot>> = found.map_err(|error| {
            Stop::Failed(format!(
                "restic lists its snapshots in an unknown way: {error}"
            ))
        })?;
        let problems = said(&finished)
            .into_iter()
            .map(|message| Remark::new("unreadable_snapshot", format!("restic says: {message}")))
            .collect();
        let snapshots = found.unwrap_or_default().into_iter().map(|snapshot| {
            let name = format!("{}:{}", snapshot.hostname, snapshot.paths.join(","));
            let label = snapshot.id.chars().take(8).collect();
            let roots = snapshot
                .paths
                .iter()
                .map(|path| path.trim_matches('/').as_bytes().to_vec())
                .collect();
            let host = Some(snapshot.hostname).filter(|host| !host.is_empty());
            (
                text::message(&name),
                Snapshot {
                    handle: snapshot.id.clone(),
                    id: snapshot.id,
                    files: None,
                    single: None,
                    problems: Vec::new(),
                    label,
                    time: snapshot.time,
                    began: snapshot.time,
                    host,
                    roots,
                },
            )
        });
        Ok(Inventory {
            series: series(snapshots),
            problems,
            notes: Vec::new(),
        })
    }

    fn list(&self, snapshot: &Snapshot, tools: &Tools) -> Result<Listing, Stop> {
        let call = self
            .call(tools)?
            .arguments(["ls", "--"])
            .argument(&snapshot.handle);
        let mut entries = Vec::new();
        let mut odd = None;
        let finished = tools.children.run(&call, None, |output| {
            let mut line = Vec::new();
            while read_line(output, b'\n', &mut line)? {
                match serde_json::from_slice::<Node>(&line) {
                    Ok(Node {
                        path: Some(path),
                        kind: Some(kind),
                        size,
                        mtime,
                    }) => entries.push(Entry {
                        path: path.as_bytes().into(),
                        kind: match &*kind {
                            "file" => Kind::File,
                            "dir" => Kind::Directory,
                            "symlink" => Kind::Link,
                            _ => Kind::Special,
                        },
                        size,
                        modified: mtime.map_or(0, nanoseconds),
                        object: None,
                    }),
                    Err(_) if odd.is_none() => odd = plain(&String::from_utf8_lossy(&line)),
                    _ => {}
                }
            }
            Ok(())
        })?;
        let mut listing = Listing::new(entries, Twice::Unclear(REPLACEMENT));
        if !finished.status.success() || odd.is_some() {
            let mut lines = said(&finished);
            lines.extend(odd.map(|line| text::message(&line)));
            listing.complete = false;
            listing.problems.push(Remark::new(
                "unreadable_list",
                format!(
                    "the list of files cannot be read to its end. {}",
                    explain(&finished, &lines)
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
        let mut restored = Restored::default();
        match choice {
            Choice::Everything => {
                let special = listing
                    .entries
                    .iter()
                    .filter(|entry| entry.kind == Kind::Special);
                let patterns = Patterns::new(special, "exclude", true, tools)?;
                let mut arguments = patterns.from_file;
                arguments.extend(patterns.arguments.into_iter().flatten());
                self.restore_part(snapshot, target, arguments, tools, &mut restored)?;
            }
            Choice::Files(files) => {
                let from_file = Self::version(tools)? >= INCLUDE_FILE;
                let patterns = Patterns::new(files.iter().copied(), "include", from_file, tools)?;
                if !patterns.from_file.is_empty() {
                    self.restore_part(snapshot, target, patterns.from_file, tools, &mut restored)?;
                }
                for arguments in patterns.arguments {
                    self.restore_part(snapshot, target, arguments, tools, &mut restored)?;
                }
            }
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

/// Patterns that name files for restic: most of them in a file, where other
/// users of the machine cannot see them, and the rest as arguments.
struct Patterns {
    from_file: Vec<OsString>,
    arguments: Vec<Vec<OsString>>,
}

impl Patterns {
    fn new<'a>(
        entries: impl Iterator<Item = &'a Entry>,
        option: &str,
        from_file: bool,
        tools: &Tools,
    ) -> Result<Self, Stop> {
        let mut content = Vec::new();
        let mut arguments: Vec<Vec<OsString>> = Vec::new();
        let mut length = MAX_ARGUMENTS;
        for entry in entries {
            let pattern = pattern(&entry.path);
            if from_file && fits_in_file(&pattern) {
                content.extend_from_slice(pattern.as_bytes());
                content.push(b'\n');
                continue;
            }
            if length + pattern.len() > MAX_ARGUMENTS {
                arguments.push(Vec::new());
                length = 0;
            }
            length += pattern.len() + 20;
            if let Some(part) = arguments.last_mut() {
                part.extend([
                    format!("--{option}").into(),
                    OsString::from_vec(pattern.into_bytes()),
                ]);
            }
        }
        let mut file = Vec::new();
        if !content.is_empty() {
            let path = tools.guard.directory("restic")?.join(option);
            fs::write(&path, content)
                .map_err(Stop::io(format!("cannot write {}", text::path(&path))))?;
            file = vec![format!("--{option}-file").into(), path.into_os_string()];
        }
        Ok(Self {
            from_file: file,
            arguments,
        })
    }
}

/// A pattern that matches one path. restic writes U+FFFD for a byte that is not
/// UTF-8, and `?` matches such a byte.
fn pattern(path: &[u8]) -> String {
    let mut pattern = String::from("/");
    for character in String::from_utf8_lossy(path).chars() {
        match character {
            '*' | '?' | '[' | ']' | '\\' => pattern.extend(['\\', character]),
            char::REPLACEMENT_CHARACTER => pattern.push('?'),
            character => pattern.push(character),
        }
    }
    pattern
}

/// restic cuts white space from the lines of a file with patterns, and replaces
/// variables in them.
fn fits_in_file(pattern: &str) -> bool {
    pattern.trim() == pattern && !pattern.contains(['\n', '\r', '$'])
}

/// The directory of a repository on this machine.
fn local(repository: &str) -> Option<&Path> {
    if let Some(path) = repository.strip_prefix("local:") {
        return Some(Path::new(path));
    }
    let remote = [
        "sftp:", "rest:", "s3:", "swift:", "b2:", "azure:", "gs:", "rclone:",
    ];
    (!remote.iter().any(|scheme| repository.starts_with(scheme))).then_some(Path::new(repository))
}

/// What restic said, without the steps through its source that old versions add.
fn said(finished: &Finished) -> Vec<String> {
    finished.complaints.lines().filter_map(plain).collect()
}

/// A line without its JSON, or nothing when it says nothing.
fn plain(line: &str) -> Option<String> {
    let message = match serde_json::from_str::<Said>(line) {
        Ok(said) => said
            .error
            .and_then(|error| error.message)
            .or(said.message)?,
        Err(_) => line.to_owned(),
    };
    let message = message.lines().next().unwrap_or_default().trim();
    let is_step = message.contains("github.com/restic/")
        || message.contains("/src/runtime/")
        || message.starts_with("runtime.");
    (!message.is_empty() && !is_step).then(|| text::message(message))
}

/// The file an error is about.
fn failed_item(line: &str) -> Option<(String, String)> {
    if let Ok(Said {
        error,
        item: Some(item),
        ..
    }) = serde_json::from_str(line)
    {
        let message = error.and_then(|error| error.message).unwrap_or_default();
        return (!item.is_empty()).then(|| (item, text::message(&message)));
    }
    let (item, message) = line.strip_prefix("ignoring error for ")?.split_once(": ")?;
    Some((item.to_owned(), message.to_owned()))
}

fn explain(finished: &Finished, lines: &[String]) -> String {
    let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
    match summary(&lines) {
        Some(said) => format!("restic says: {said}"),
        None => finished.explain(PROGRAM),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pattern_matches_one_path() {
        assert_eq!(pattern(b"srv/a*[b]?\\c"), r"/srv/a\*\[b\]\?\\c");
        assert_eq!(pattern("bad\u{fffd}name".as_bytes()), "/bad?name");
        assert!(fits_in_file("/srv/a b"));
        for awkward in ["/srv/a ", "/srv/$HOME", "/srv/a\nb", "/srv/a\u{a0}"] {
            assert!(!fits_in_file(awkward), "{awkward}");
        }
    }

    #[test]
    fn knows_repositories_on_this_machine() {
        assert_eq!(local("/srv/backup"), Some(Path::new("/srv/backup")));
        assert_eq!(local("local:/srv/s3:x"), Some(Path::new("/srv/s3:x")));
        assert_eq!(local("a:b"), Some(Path::new("a:b")));
        assert_eq!(local("rest:https://host/"), None);
    }

    #[test]
    fn finds_the_file_an_error_is_about() {
        let new = r#"{"message_type":"error","error":{"message":"bad"},"during":"restore","item":"/a/b"}"#;
        assert_eq!(failed_item(new), Some(("/a/b".into(), "bad".into())));
        let old = "ignoring error for /a/b: ciphertext verification failed";
        assert_eq!(
            failed_item(old),
            Some(("/a/b".into(), "ciphertext verification failed".into()))
        );
        assert_eq!(failed_item(r#"{"message_type":"summary"}"#), None);
        assert_eq!(
            plain("\t/restic/internal/x.go:12 github.com/restic/restic"),
            None
        );
        assert_eq!(
            plain(r#"{"code":1,"message":"Fatal: a\nb"}"#),
            Some("Fatal: a".into())
        );
    }

    proptest::proptest! {
        #[test]
        fn any_message_is_read_without_a_panic(line: String) {
            let _ = (plain(&line), failed_item(&line));
        }
    }
}
