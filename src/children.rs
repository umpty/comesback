//! Other programs: started without a terminal, stopped with everything they
//! started, and never waited for longer than the run may take.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, WaitId, WaitIdOptions};

use crate::guard::Guard;
use crate::text;

/// The first argument that makes this program start another one.
pub(crate) const EXECUTE: &str = "__execute";

/// Lines kept of what a program complains.
const KEPT_LINES: usize = 10_000;
const MAX_LINE: usize = 1 << 20;

/// Why a run ends before it has an answer.
#[derive(Debug, Clone, thiserror::Error)]
pub(crate) enum Stop {
    #[error("stopped by signal {0}")]
    Signal(i32),
    #[error("stopped after {}, the most a run may take. --time-limit changes it", text::duration(*.0))]
    TimeLimit(Duration),
    #[error("stopped because the disk with the restored files is nearly full: {} free in {}", text::size(*.free), text::path(.place))]
    DiskFull { free: u64, place: PathBuf },
    #[error("not enough space to restore into {}: {} needed, {} free. Choose another disk with --temporary, or restore less", text::path(.place), text::size(*.needed), text::size(*.free))]
    NoSpace {
        needed: u64,
        free: u64,
        place: PathBuf,
    },
    #[error("{program} is not installed, or not on the PATH")]
    NotInstalled { program: String },
    #[error("{0}")]
    Failed(String),
}

impl Stop {
    pub(crate) fn io(what: impl Into<String>) -> impl FnOnce(io::Error) -> Self {
        let what = what.into();
        move |error| Self::Failed(format!("{what}: {error}"))
    }
}

/// How a program ended.
#[derive(Debug)]
pub(crate) struct Finished {
    pub(crate) status: ExitStatus,
    pub(crate) complaints: Complaints,
    pub(crate) took: Duration,
}

impl Finished {
    /// The end of the program in words, with what it said last.
    pub(crate) fn explain(&self, program: &str) -> String {
        use std::os::unix::process::ExitStatusExt;
        let end = match (self.status.code(), self.status.signal()) {
            (Some(code), _) => format!("{program} ended with exit code {code}"),
            (None, Some(signal)) => format!("{program} was killed by signal {signal}"),
            (None, None) => format!("{program} did not end properly"),
        };
        match self.complaints.summary() {
            Some(said) => format!("{end}: {said}"),
            None => end,
        }
    }
}

/// What a program wrote to its error output, one safe line each.
#[derive(Debug, Default)]
pub(crate) struct Complaints {
    lines: Vec<String>,
    /// Whether there was more than is kept.
    pub(crate) cut: bool,
}

impl Complaints {
    fn add(&mut self, line: &[u8]) {
        if self.lines.len() == KEPT_LINES {
            self.cut = true;
            return;
        }
        let line = text::message(&String::from_utf8_lossy(line));
        if !line.is_empty() {
            self.lines.push(line);
        }
    }

    pub(crate) fn lines(&self) -> impl Iterator<Item = &str> {
        self.lines.iter().map(String::as_str)
    }

    fn summary(&self) -> Option<String> {
        summary(&self.lines().collect::<Vec<_>>())
    }
}

/// The first and the last line, cut to a length that fits a report.
pub(crate) fn summary(lines: &[&str]) -> Option<String> {
    let short = |line: &str| match line.char_indices().nth(300) {
        Some((end, _)) => format!("{} ...", &line[..end]),
        None => line.to_owned(),
    };
    match lines {
        [] => None,
        [only] => Some(short(only)),
        [first, .., last] => Some(format!("{}. {}", short(first), short(last))),
    }
}

/// A program and what it gets.
#[derive(Debug, Clone)]
pub(crate) struct Call {
    program: PathBuf,
    arguments: Vec<OsString>,
    environment: Vec<(OsString, Option<OsString>)>,
    directory: Option<PathBuf>,
}

impl Call {
    pub(crate) fn new(program: &str) -> Result<Self, Stop> {
        Ok(Self {
            program: find(program)?,
            arguments: Vec::new(),
            environment: Vec::new(),
            directory: None,
        })
    }

    pub(crate) fn argument(mut self, argument: impl Into<OsString>) -> Self {
        self.arguments.push(argument.into());
        self
    }

    pub(crate) fn arguments<A: Into<OsString>>(
        mut self,
        arguments: impl IntoIterator<Item = A>,
    ) -> Self {
        self.arguments.extend(arguments.into_iter().map(Into::into));
        self
    }

    pub(crate) fn set(mut self, name: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.environment.push((name.into(), Some(value.into())));
        self
    }

    pub(crate) fn unset(mut self, name: impl Into<OsString>) -> Self {
        self.environment.push((name.into(), None));
        self
    }

    pub(crate) fn within(mut self, directory: &Path) -> Self {
        self.directory = Some(directory.to_owned());
        self
    }
}

/// Looks a program up on the PATH.
pub(crate) fn find(program: &str) -> Result<PathBuf, Stop> {
    let paths = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&paths)
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join(program))
        .find(|path| {
            path.is_file() && rustix::fs::access(path, rustix::fs::Access::EXEC_OK).is_ok()
        })
        .ok_or_else(|| Stop::NotInstalled {
            program: program.to_owned(),
        })
}

/// The programs that run now, and the one reason to stop them all.
#[derive(Debug, Clone)]
pub(crate) struct Children {
    state: Arc<Mutex<State>>,
    guard: Arc<Guard>,
}

#[derive(Debug, Default)]
struct State {
    running: BTreeSet<i32>,
    stopped: Option<Stop>,
}

impl Children {
    pub(crate) fn new(guard: Arc<Guard>) -> Self {
        Self {
            state: Arc::default(),
            guard,
        }
    }

    /// Stops the run. The first reason counts.
    pub(crate) fn stop(&self, reason: Stop) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.stopped.get_or_insert(reason);
        for pid in &state.running {
            kill(*pid);
        }
    }

    /// Fails once the run is to stop. Long work calls this often.
    pub(crate) fn go_on(&self) -> Result<(), Stop> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.stopped.clone().map_or(Ok(()), Err)
    }

    /// Runs a program to its end. `read` gets its output, `input` is written to
    /// it.
    pub(crate) fn run(
        &self,
        call: &Call,
        input: Option<&mut (dyn Read + Send)>,
        read: impl FnOnce(&mut (dyn BufRead + Send)) -> io::Result<()>,
    ) -> Result<Finished, Stop> {
        let name = call
            .program
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let started = Instant::now();
        let itself = std::env::current_exe().map_err(Stop::io("cannot find this program"))?;
        let mut command = Command::new(itself);
        command
            .arg(EXECUTE)
            .arg(&call.program)
            .args(&call.arguments);
        if let Some(directory) = &call.directory {
            command.current_dir(directory);
        }
        for (variable, value) in &call.environment {
            match value {
                Some(value) => command.env(variable, value),
                None => command.env_remove(variable),
            };
        }
        command.stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(reason) = &state.stopped {
                return Err(reason.clone());
            }
            let child = command
                .spawn()
                .map_err(Stop::io(format!("cannot start {name}")))?;
            let pid = child.id().cast_signed();
            state.running.insert(pid);
            self.guard.started(pid);
            child
        };
        let pid = child.id().cast_signed();
        let (output, errors, stdin) =
            (child.stdout.take(), child.stderr.take(), child.stdin.take());
        let (result, complaints) = thread::scope(|scope| {
            let complaints = scope.spawn(move || errors.map_or_else(Complaints::default, listen));
            if let (Some(mut stdin), Some(input)) = (stdin, input) {
                // A program that ends early closes its input, and its exit code says why.
                scope.spawn(move || drop(io::copy(input, &mut stdin).and_then(|_| stdin.flush())));
            }
            let result = output.map_or(Ok(()), |output| {
                let mut output = BufReader::with_capacity(1 << 16, output);
                let result = read(&mut output);
                if result.is_err() {
                    kill(pid);
                }
                io::copy(&mut output, &mut io::sink()).and(result)
            });
            (result, complaints.join().unwrap_or_default())
        });
        // The process is looked at before it is collected, so that its number
        // cannot belong to another one while it is still on the list.
        if let Some(pid) = Pid::from_raw(pid) {
            let _ = rustix::process::waitid(
                WaitId::Pid(pid),
                WaitIdOptions::EXITED | WaitIdOptions::NOWAIT,
            );
        }
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .running
            .remove(&pid);
        self.guard.ended(pid);
        let status = child
            .wait()
            .map_err(Stop::io(format!("cannot wait for {name}")))?;
        self.go_on()?;
        let finished = Finished {
            status,
            complaints,
            took: started.elapsed(),
        };
        result.map_err(Stop::io(format!("cannot read what {name} says")))?;
        Ok(finished)
    }
}

fn listen(errors: impl Read) -> Complaints {
    let mut complaints = Complaints::default();
    let mut errors = BufReader::new(errors);
    let mut line = Vec::new();
    while let Ok(true) = read_line(&mut errors, b'\n', &mut line) {
        complaints.add(&line);
    }
    complaints
}

/// Reads up to a separator, and false at the end. A line without end is refused.
pub(crate) fn read_line(
    input: &mut (impl BufRead + ?Sized),
    separator: u8,
    line: &mut Vec<u8>,
) -> io::Result<bool> {
    line.clear();
    let limit = MAX_LINE as u64;
    let read = input.take(limit).read_until(separator, line)?;
    if line.last() == Some(&separator) {
        line.pop();
    } else if read as u64 == limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "a line is too long",
        ));
    }
    Ok(read > 0)
}

pub(crate) fn kill(pid: i32) {
    if let Some(pid) = Pid::from_raw(pid) {
        let _ = rustix::process::kill_process_group(pid, Signal::KILL);
        let _ = rustix::process::kill_process(pid, Signal::KILL);
    }
}

/// Becomes the program in the arguments, in a session of its own. Without a
/// terminal it cannot stop to ask for a password, and one signal reaches
/// everything it starts.
pub(crate) fn execute(mut arguments: impl Iterator<Item = OsString>) -> ExitCode {
    let Some(program) = arguments.next() else {
        return ExitCode::from(2);
    };
    let _ = rustix::process::setsid();
    rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o077));
    let error = Command::new(&program).args(arguments).exec();
    let _ = writeln!(
        io::stderr(),
        "cannot start {}: {error}",
        text::path(Path::new(OsStr::new(&program)))
    );
    ExitCode::from(126)
}
