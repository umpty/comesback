//! The private directory for restored files, and the process that removes it.
//!
//! A second process of this program waits until the first one ends, however it
//! ends. Then it stops what the first one started and removes the directory.

use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitCode, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use rustix::fs::{FlockOperation, Mode, OFlags};
use rustix::process::Pid;
use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM};

use crate::children::{Stop, kill};
use crate::{text, tree};

/// The first argument that makes this program a guard.
pub(crate) const GUARD: &str = "__guard";

const PREFIX: &str = "comesback-";
const LOCK: &str = "lock";
const RESTORED: &str = "restored";
/// How long the guard tries to remove the directory while killed programs may
/// still write into it.
const PATIENCE: Duration = Duration::from_secs(20);
/// A directory without a lock is only taken for a leftover when it is this old.
const OLD: Duration = Duration::from_hours(1);

/// A directory that is removed when this value goes away, or the process does.
#[derive(Debug)]
pub(crate) struct Guard {
    root: PathBuf,
    process: Mutex<Option<(Child, ChildStdin)>>,
}

impl Guard {
    /// Creates the directory in `parent`, for the user only.
    pub(crate) fn create(parent: &Path) -> Result<Self, Stop> {
        let failed = |error| {
            Stop::Failed(format!(
                "cannot restore into {}: {error}",
                text::path(parent)
            ))
        };
        let parent = parent.canonicalize().map_err(failed)?;
        let root = parent.join(format!("{PREFIX}{:016x}", random().map_err(failed)?));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&root)
            .map_err(failed)?;
        let guard = Self::watch(&root)
            .inspect_err(|_| drop(fs::remove_dir(&root)))
            .map_err(failed)?;
        fs::DirBuilder::new()
            .mode(0o700)
            .create(guard.restored())
            .map_err(failed)?;
        Ok(guard)
    }

    fn watch(root: &Path) -> io::Result<Self> {
        let mut process = Command::new(std::env::current_exe()?)
            .arg(GUARD)
            .arg(root)
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()?;
        let mut ready = String::new();
        if let Some(output) = process.stdout.take() {
            BufReader::new(output).read_line(&mut ready)?;
        }
        let input = process.stdin.take();
        match input {
            Some(input) if ready == "ready\n" => Ok(Self {
                root: root.to_owned(),
                process: Mutex::new(Some((process, input))),
            }),
            _ => Err(io::Error::other("the process that cleans up did not start")),
        }
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    /// Where files are restored to. Nothing else is ever put there.
    pub(crate) fn restored(&self) -> PathBuf {
        self.root.join(RESTORED)
    }

    /// Creates another directory next to the restored files.
    pub(crate) fn directory(&self, name: &str) -> Result<PathBuf, Stop> {
        let path = self.root.join(name);
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&path)
            .map_err(Stop::io(format!("cannot create {}", text::path(&path))))?;
        Ok(path)
    }

    /// Removes the restored files and makes an empty directory for the next.
    pub(crate) fn clear(&self) -> Result<PathBuf, Stop> {
        let path = self.restored();
        let failed = |error| Stop::Failed(format!("cannot remove {}: {error}", text::path(&path)));
        tree::remove(&path).map_err(failed)?;
        self.directory(RESTORED)
    }

    /// Bytes that are free for the restored files.
    pub(crate) fn free_space(&self) -> io::Result<u64> {
        let space = rustix::fs::statvfs(&self.root)?;
        Ok(space.f_bavail.saturating_mul(space.f_frsize))
    }

    /// Bytes that stay free on the disk, whatever is restored.
    pub(crate) fn reserve(&self) -> io::Result<u64> {
        let space = rustix::fs::statvfs(&self.root)?;
        let whole = space.f_blocks.saturating_mul(space.f_frsize);
        Ok((whole / 100).clamp(16 << 20, 1 << 30))
    }

    pub(crate) fn started(&self, pid: i32) {
        self.tell(&format!("+{pid}\n"));
    }

    pub(crate) fn ended(&self, pid: i32) {
        self.tell(&format!("-{pid}\n"));
    }

    fn tell(&self, line: &str) {
        let mut process = self.process.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, input)) = process.as_mut() {
            let _ = input.write_all(line.as_bytes());
        }
    }

    /// Has the directory removed, and tells when it is still there.
    pub(crate) fn finish(&self) -> Result<(), Stop> {
        let process = self
            .process
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some((mut process, input)) = process {
            drop(input);
            let _ = process.wait();
        }
        // The answer of the guard is not enough: look.
        if self.root.symlink_metadata().is_err() {
            return Ok(());
        }
        tree::remove(&self.root).map_err(Stop::io(format!(
            "restored files are still in {}",
            text::path(&self.root)
        )))
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

/// A number nobody can guess.
pub(crate) fn random() -> io::Result<u64> {
    use std::io::Read;
    let mut bytes = [0; 8];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(u64::from_ne_bytes(bytes))
}

/// The guard itself. Its input closes when the other process ends.
pub(crate) fn watch(root: &Path) -> ExitCode {
    let ignored = Arc::new(AtomicBool::new(false));
    for signal in [SIGHUP, SIGINT, SIGQUIT, SIGTERM] {
        let _ = signal_hook::flag::register(signal, Arc::clone(&ignored));
    }
    // This removes a directory, so it takes only one that this program made.
    if !is_ours(root) {
        return ExitCode::FAILURE;
    }
    let Ok(_lock) = lock(root, OFlags::CREATE) else {
        return ExitCode::FAILURE;
    };
    if io::stdout()
        .write_all(b"ready\n")
        .and_then(|()| io::stdout().flush())
        .is_err()
    {
        return ExitCode::FAILURE;
    }
    let mut running = Vec::new();
    for line in io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        match (
            line.get(..1),
            line.get(1..).and_then(|pid| pid.parse::<i32>().ok()),
        ) {
            (Some("+"), Some(pid)) => running.push(pid),
            (Some("-"), Some(pid)) => running.retain(|other| *other != pid),
            _ => {}
        }
    }
    let end = Instant::now() + PATIENCE;
    loop {
        for pid in &running {
            kill(*pid);
        }
        running.retain(|pid| {
            Pid::from_raw(*pid)
                .is_some_and(|pid| rustix::process::test_kill_process_group(pid).is_ok())
        });
        let removed = tree::remove(root);
        if removed.is_ok() && running.is_empty() {
            return ExitCode::SUCCESS;
        }
        if Instant::now() > end {
            return ExitCode::FAILURE;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn lock(root: &Path, create: OFlags) -> rustix::io::Result<rustix::fd::OwnedFd> {
    let flags = OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC | create;
    let file = rustix::fs::open(root.join(LOCK), flags, Mode::RUSR | Mode::WUSR)?;
    rustix::fs::flock(&file, FlockOperation::NonBlockingLockExclusive)?;
    Ok(file)
}

/// Removes directories whose guard was killed too, or did not survive a power
/// cut. Returns the ones that could not be removed.
pub(crate) fn remove_leftovers(parent: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(parent) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| is_ours(path) && abandoned(path) && tree::remove(path).is_err())
        .collect()
}

/// Whether the name, the owner and the permissions are those of a directory
/// that this program makes.
fn is_ours(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let random = name.strip_prefix(PREFIX).unwrap_or_default();
    random.len() == 16
        && random.bytes().all(|byte| byte.is_ascii_hexdigit())
        && path.symlink_metadata().is_ok_and(|metadata| {
            metadata.is_dir()
                && metadata.mode().trailing_zeros() >= 6
                && metadata.uid() == rustix::process::geteuid().as_raw()
        })
}

fn abandoned(path: &Path) -> bool {
    if path.join(LOCK).symlink_metadata().is_ok() {
        return lock(path, OFlags::empty()).is_ok();
    }
    let changed = path
        .symlink_metadata()
        .and_then(|metadata| metadata.modified());
    changed.is_ok_and(|changed| {
        SystemTime::now()
            .duration_since(changed)
            .is_ok_and(|age| age > OLD)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_only_what_a_dead_run_left() {
        let place = tempfile::tempdir().unwrap();
        let make = |name: &str| {
            let path = place.path().join(name);
            fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
            path
        };
        let dead = make("comesback-00000000000000aa");
        fs::write(dead.join(LOCK), "").unwrap();
        fs::write(dead.join("private"), "x").unwrap();
        let running = make("comesback-00000000000000bb");
        let held = lock(&running, OFlags::CREATE).unwrap();
        let fresh = make("comesback-00000000000000cc");
        let foreign = make("comesback-notes");
        assert_eq!(remove_leftovers(place.path()), Vec::<PathBuf>::new());
        assert!(!dead.exists());
        assert!(running.exists() && fresh.exists() && foreign.exists());
        drop(held);
    }
}
