use std::ffi::OsStr;
use std::fs;
use std::io::{Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::Value;
use tempfile::TempDir;

/// One machine of its own: live files, a home, a place to restore to and
/// repositories.
pub(crate) struct Place {
    root: TempDir,
}

pub(crate) struct Answer {
    pub(crate) code: Option<i32>,
    pub(crate) text: String,
    pub(crate) errors: String,
}

impl Answer {
    pub(crate) fn json(&self) -> Value {
        serde_json::from_str(self.text.trim()).unwrap_or_else(|error| panic!("{error}: {self:?}"))
    }

    pub(crate) fn has(&self, kind: &str, list: &str) -> bool {
        self.remark(kind, list).is_some()
    }

    pub(crate) fn remark(&self, kind: &str, list: &str) -> Option<Value> {
        let mut report = self.json();
        let remarks = report[list].take();
        let mut remarks = remarks.as_array().into_iter().flatten();
        remarks.find(|remark| remark["kind"] == kind).cloned()
    }
}

impl std::fmt::Debug for Answer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "exit code {:?}\n{}\n{}",
            self.code, self.text, self.errors
        )
    }
}

impl Place {
    pub(crate) fn new() -> Self {
        let root = tempfile::tempdir().expect("a temporary directory");
        // macOS reaches its temporary directory through a link.
        let place = Self { root };
        for name in ["live", "home", "temporary"] {
            fs::create_dir(place.path(name)).expect("a new directory");
        }
        place
    }

    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.root
            .path()
            .canonicalize()
            .expect("the place is there")
            .join(name)
    }

    pub(crate) fn write(&self, name: &str, content: impl AsRef<[u8]>) -> PathBuf {
        let path = self.path(name);
        fs::create_dir_all(path.parent().expect("a parent")).expect("a new directory");
        fs::write(&path, content).expect("a new file");
        path
    }

    /// Live files of every kind that a backup meets.
    pub(crate) fn fill(&self) {
        for number in 0..40_u32 {
            let content: Vec<u8> = (0..number * 97)
                .map(|byte| (byte * number % 251) as u8)
                .collect();
            self.write(&format!("live/docs/file{number}"), content);
        }
        for name in [
            "space at the end ",
            "new\nline",
            "dollar$HOME",
            "star*[x]?",
            "back\\slash",
            "-dash",
            "é",
        ] {
            self.write(&format!("live/odd/{name}"), name);
        }
        self.write("live/large", noise(3_000_000));
        self.write("live/docs/empty", "");
        std::os::unix::fs::symlink("/etc/passwd", self.path("live/docs/link")).expect("a new link");
    }

    pub(crate) fn command(&self, program: impl AsRef<OsStr>) -> Command {
        let tools =
            PathBuf::from(std::env::var_os("COMESBACK_TOOLS").unwrap_or_else(|| {
                concat!(env!("CARGO_MANIFEST_DIR"), "/target/tools/bin").into()
            }));
        assert!(tools.join("restic").exists(), "run make setup first");
        let path = std::env::join_paths([tools].into_iter().chain(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        )));
        let mut command = Command::new(program);
        command
            .env("PATH", path.expect("a path"))
            .env("HOME", self.path("home"))
            .env("DOCKER_CONFIG", docker_configuration())
            .env("TMPDIR", self.path("temporary"))
            .env("RESTIC_PASSWORD", "of the test")
            .env("BORG_PASSPHRASE", "of the test")
            .env("KOPIA_CHECK_FOR_UPDATES", "false")
            .env_remove("XDG_STATE_HOME")
            .env_remove("XDG_CACHE_HOME")
            .env_remove("XDG_CONFIG_HOME")
            .stdin(Stdio::null());
        command
    }

    pub(crate) fn tool(&self, program: &str, arguments: &[&str]) -> String {
        let output = self
            .command(program)
            .args(arguments)
            .output()
            .expect("the program starts");
        assert!(
            output.status.success(),
            "{program} {arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    pub(crate) fn check(&self, arguments: &[&str]) -> Answer {
        answer(
            self.command(env!("CARGO_BIN_EXE_comesback"))
                .arg("check")
                .args(arguments)
                .output()
                .expect("it starts"),
        )
    }

    pub(crate) fn check_json(&self, arguments: &[&str]) -> Answer {
        self.check(&[arguments, &["--json"]].concat())
    }

    /// Puts a program before all others on the path that `check_with` uses.
    pub(crate) fn script(&self, name: &str, script: &str) {
        let path = self.write(&format!("bin/{name}"), script);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("our own file");
    }

    /// A check that finds the scripts of this place, and otherwise only what
    /// every system has.
    pub(crate) fn scripted(&self, arguments: &[&str]) -> Command {
        let mut command = self.command(env!("CARGO_BIN_EXE_comesback"));
        command.arg("check").args(arguments).env(
            "PATH",
            format!("{}:/usr/bin:/bin", self.path("bin").display()),
        );
        command
    }

    /// Whether nothing of a run is left where it restored to.
    pub(crate) fn is_clean(&self) -> bool {
        fs::read_dir(self.path("temporary"))
            .expect("it is there")
            .next()
            .is_none()
    }
}

/// Docker finds its server through the home of the user.
fn docker_configuration() -> PathBuf {
    let home = std::env::var_os("HOME").map_or_else(PathBuf::new, PathBuf::from);
    std::env::var_os("DOCKER_CONFIG").map_or_else(|| home.join(".docker"), PathBuf::from)
}

pub(crate) fn answer(output: Output) -> Answer {
    Answer {
        code: output.status.code(),
        text: String::from_utf8(output.stdout).expect("UTF-8"),
        errors: String::from_utf8(output.stderr).expect("UTF-8"),
    }
}

/// Bytes that do not compress and are the same in every run.
pub(crate) fn noise(length: usize) -> Vec<u8> {
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    std::iter::repeat_with(|| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state.to_le_bytes()[3]
    })
    .take(length)
    .collect()
}

/// Everything that tells whether a tree was touched: names, sizes, dates and
/// inodes.
#[derive(Clone)]
pub(crate) struct Fingerprint {
    root: PathBuf,
    entries: Vec<(PathBuf, [i64; 6])>,
}

impl Fingerprint {
    pub(crate) fn of(root: &Path) -> Self {
        let mut entries = Vec::new();
        let mut pending = vec![root.to_owned()];
        while let Some(path) = pending.pop() {
            let metadata = path.symlink_metadata().expect("it is there");
            if metadata.is_dir() {
                let inside = fs::read_dir(&path).expect("a directory");
                pending.extend(inside.map(|entry| entry.expect("an entry").path()));
            }
            let size = metadata.len().cast_signed();
            let inode = metadata.ino().cast_signed();
            let (modified, changed) = (metadata.mtime(), metadata.ctime());
            entries.push((
                path,
                [
                    size,
                    inode,
                    modified,
                    metadata.mtime_nsec(),
                    changed,
                    metadata.ctime_nsec(),
                ],
            ));
        }
        entries.sort();
        Self {
            root: root.to_owned(),
            entries,
        }
    }

    pub(crate) fn assert_unchanged(&self) {
        let now = Self::of(&self.root).entries;
        let changed: Vec<_> = self
            .entries
            .iter()
            .filter(|entry| !now.contains(entry))
            .chain(now.iter().filter(|entry| !self.entries.contains(entry)))
            .collect();
        assert!(changed.is_empty(), "{changed:#?}");
    }
}

/// Turns one byte around, whatever the permissions of the file.
pub(crate) fn flip(path: &Path, position: u64) {
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).expect("our own file");
    let mut content = fs::read(path).expect("our own file");
    let index = usize::try_from(position).expect("a small file");
    content[index] ^= 0xff;
    let mut file = fs::File::options()
        .write(true)
        .open(path)
        .expect("our own file");
    file.seek(SeekFrom::Start(0)).expect("a file");
    file.write_all(&content).expect("space");
}

/// All files below a directory with their sizes, the largest first.
pub(crate) fn by_size(root: &Path) -> Vec<(i64, PathBuf)> {
    let entries = Fingerprint::of(root).entries.into_iter();
    let mut files: Vec<_> = entries
        .filter(|(path, _)| path.is_file())
        .map(|(path, facts)| (facts[0], path))
        .collect();
    files.sort();
    files.reverse();
    files
}
