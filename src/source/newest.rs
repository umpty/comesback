//! Backups that are files or directories with a date in their name.

use std::ffi::OsString;
use std::fs::{self, Metadata};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use jiff::Timestamp;

use crate::children::Stop;
use crate::compare::modified;
use crate::live::born;
use crate::pattern::Pattern;
use crate::snapshot::Snapshot;
use crate::text;

/// A path, whose last part may be a pattern such as `home-*.tar.gz`.
#[derive(Debug)]
pub(crate) struct Place {
    path: PathBuf,
    pattern: Option<Pattern>,
}

impl Place {
    pub(crate) fn new(path: Option<OsString>, what: &str) -> Result<Self, Stop> {
        let path = path.ok_or_else(|| Stop::Failed(format!("name the {what}")))?;
        let path = std::path::absolute(PathBuf::from(path))
            .map_err(Stop::io(format!("cannot find the {what}")))?;
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        let is_pattern = name.contains(['*', '?']) && path.symlink_metadata().is_err();
        let pattern = is_pattern
            .then(|| Pattern::path(name))
            .transpose()
            .map_err(Stop::Failed)?;
        Ok(Self { path, pattern })
    }

    pub(crate) fn name(&self) -> String {
        text::path(&self.path)
    }

    pub(crate) fn matches(&self, path: &Path) -> bool {
        match &self.pattern {
            None => path == self.path,
            Some(pattern) => {
                path.parent() == self.path.parent()
                    && path
                        .file_name()
                        .is_some_and(|name| pattern.matches(name.as_bytes()))
            }
        }
    }

    /// What is there and wanted.
    pub(crate) fn find(
        &self,
        wanted: impl Fn(&Metadata) -> bool,
    ) -> Result<Vec<(String, Snapshot)>, Stop> {
        let failed = |path: &Path| Stop::io(format!("cannot read {}", text::path(path)));
        let mut paths = Vec::new();
        if self.pattern.is_some() {
            let directory = self.path.parent().unwrap_or(Path::new("/"));
            for entry in fs::read_dir(directory).map_err(failed(directory))? {
                let path = entry.map_err(failed(directory))?.path();
                if self.matches(&path) {
                    paths.push(path);
                }
            }
        } else {
            paths.push(self.path.clone());
        }
        let mut found = Vec::new();
        for path in paths {
            let metadata = fs::metadata(&path).map_err(failed(&path))?;
            if !wanted(&metadata) {
                if self.pattern.is_some() {
                    continue;
                }
                let error = io::Error::from(if metadata.is_dir() {
                    io::ErrorKind::IsADirectory
                } else {
                    io::ErrorKind::NotADirectory
                });
                return Err(failed(&path)(error));
            }
            let Some(id) = path.to_str() else {
                return Err(Stop::Failed(format!("{} is not UTF-8", text::path(&path))));
            };
            let snapshot = Snapshot {
                id: id.to_owned(),
                handle: id.to_owned(),
                label: text::path(Path::new(path.file_name().unwrap_or(path.as_os_str()))),
                time: timestamp(modified(&metadata)),
                // An archive is dated by its end. When it was written in place,
                // its birth is the beginning.
                began: timestamp(born(&path).unwrap_or(i64::MAX).min(modified(&metadata))),
                host: None,
                roots: Vec::new(),
                files: None,
                single: None,
                problems: Vec::new(),
            };
            found.push((self.name(), snapshot));
        }
        Ok(found)
    }
}

pub(crate) fn timestamp(nanoseconds: i64) -> Timestamp {
    Timestamp::from_nanosecond(nanoseconds.into()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_what_matches_in_one_directory() {
        let place = tempfile::tempdir().unwrap();
        for name in ["home-1.tar", "home-2.tar", "etc-1.tar", "a*.tar"] {
            fs::write(place.path().join(name), "").unwrap();
        }
        fs::create_dir(place.path().join("home-3.tar")).unwrap();
        let find = |name: &str| {
            let place = Place::new(Some(place.path().join(name).into()), "archive").unwrap();
            let mut found: Vec<_> = place
                .find(Metadata::is_file)
                .unwrap()
                .into_iter()
                .map(|found| found.1.label)
                .collect();
            found.sort();
            found
        };
        assert_eq!(find("home-*.tar"), ["home-1.tar", "home-2.tar"]);
        assert_eq!(find("etc-1.tar"), ["etc-1.tar"]);
        assert_eq!(find("a*.tar"), ["a*.tar"], "a file with that very name");
        assert!(Place::new(None, "archive").is_err());
        let missing = Place::new(Some(place.path().join("no").into()), "archive").unwrap();
        assert!(missing.find(Metadata::is_file).is_err());
        assert!(missing.matches(&place.path().join("no")));
    }
}
