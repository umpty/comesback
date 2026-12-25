//! The command line: arguments in, an answer and an exit code out.

use std::cell::RefCell;
use std::ffi::OsString;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};
use jiff::Timestamp;
use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM};
use signal_hook::iterator::Signals;

use crate::check::{Amount, Check, LiveFiles, Options};
use crate::children::{self, Children, Stop};
use crate::choose::{First, Limits};
use crate::guard::{self, Guard, random};
use crate::history;
use crate::pattern::Pattern;
use crate::record::{self, Record};
use crate::report::{Outcome, Report};
use crate::source::Source;
use crate::source::borg::Borg;
use crate::source::directory::Directory;
use crate::source::kopia::Kopia;
use crate::source::restic::Restic;
use crate::source::tar::Tar;
use crate::text;

const FAILED: u8 = 1;
const WRONG_USAGE: u8 = 2;
const UNFINISHED: u8 = 3;
const KILLED_BY_SIGNAL: i32 = 128;
/// How often the limits of a run are looked at.
const WATCH: Duration = Duration::from_millis(200);
/// How long a run may need to end after it was told to.
const GRACE: Duration = Duration::from_secs(10);

const HELP: &str = "\
Example:
  comesback check restic /srv/backup

Exit codes:
  0    everything that was checked is right
  1    something is wrong with the backup
  2    wrong usage
  3    there is no answer: the repository could not be opened, for example
  128  and the number of the signal that stopped it: 130 for Ctrl-C";

const CHECK_HELP: &str = "\
Example:
  comesback check restic /srv/backup --max-age 1d";

const HISTORY_HELP: &str = "\
Example:
  comesback history --limit 5";

/// Proves that a backup can be restored, by restoring it and checking the result
#[derive(Debug, Parser)]
#[command(name = "comesback", version, after_help = HELP)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Restore from the newest snapshot and check the result
    #[command(after_help = CHECK_HELP)]
    Check(Box<CheckArguments>),
    /// Show the results of earlier runs
    #[command(after_help = HISTORY_HELP)]
    History(HistoryArguments),
    /// Print the completion script for a shell
    Completions { shell: clap_complete::Shell },
    /// Print the manual page of the program or of one command
    Man { command: Option<Page> },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Page {
    Check,
    History,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Tool {
    Restic,
    Borg,
    Kopia,
    Tar,
    Directory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Colour {
    Auto,
    Always,
    Never,
}

#[derive(Debug, Args)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "every one is an option of its own"
)]
struct CheckArguments {
    /// The program that made the backup
    tool: Tool,
    /// The repository. Without it, the one that the program itself would use
    repository: Option<OsString>,
    /// Restore every file instead of a sample
    #[arg(long, conflicts_with_all = ["max_files", "max_size", "seed"])]
    everything: bool,
    /// Files to restore at most
    #[arg(long, value_name = "NUMBER", default_value = "500", value_parser = clap::value_parser!(u64).range(1..))]
    max_files: u64,
    /// Size of the restored files together at most
    #[arg(long, value_name = "SIZE", default_value = "1G", value_parser = text::parse_size)]
    max_size: u64,
    /// Pick the same files as an earlier run with this number
    #[arg(long, value_name = "NUMBER")]
    seed: Option<u64>,
    /// Fail when the newest snapshot is older
    #[arg(long, value_name = "DURATION", default_value = "2d", value_parser = text::parse_duration)]
    max_age: Duration,
    /// The directory that the paths in the snapshot start from, when the live
    /// files are not in place
    #[arg(long, value_name = "DIRECTORY", conflicts_with = "no_live")]
    live: Option<PathBuf>,
    /// Compare nothing with live files
    #[arg(long)]
    no_live: bool,
    /// Accept that these live files are not in the snapshot
    #[arg(long, value_name = "PATTERN", value_parser = Pattern::path)]
    expect_missing: Vec<Pattern>,
    /// Check only these series, such as 'web1:*'
    #[arg(long, value_name = "SERIES", value_parser = Pattern::series)]
    only: Vec<Pattern>,
    /// Do not check these series
    #[arg(long, value_name = "SERIES", value_parser = Pattern::series)]
    skip: Vec<Pattern>,
    /// Take a snapshot that lost half of its files, or all files of a directory,
    /// as the new normal
    #[arg(long)]
    accept_smaller: bool,
    /// Where the record of earlier runs is
    #[arg(long, value_name = "DIRECTORY")]
    state: Option<PathBuf>,
    /// Where to restore to, below a new directory. TMPDIR or /var/tmp otherwise
    #[arg(long, value_name = "DIRECTORY")]
    temporary: Option<PathBuf>,
    /// The most a run may take
    #[arg(long, value_name = "DURATION", default_value = "12h", value_parser = text::parse_duration)]
    time_limit: Duration,
    /// Say what would be restored, and restore nothing
    #[arg(long)]
    dry_run: bool,
    /// One line of JSON for every series
    #[arg(long)]
    json: bool,
    /// Print nothing when everything is right
    #[arg(long, short)]
    quiet: bool,
    /// Print every path, not only the first ones
    #[arg(long, short)]
    verbose: bool,
    /// Colour the output
    #[arg(long, value_name = "WHEN", default_value = "auto")]
    color: Colour,
}

#[derive(Debug, Args)]
struct HistoryArguments {
    /// Runs to show, the newest last
    #[arg(long, value_name = "NUMBER", default_value = "20", value_parser = clap::value_parser!(u32).range(1..))]
    limit: u32,
    /// Where the record of earlier runs is
    #[arg(long, value_name = "DIRECTORY")]
    state: Option<PathBuf>,
    /// One line of JSON for every run
    #[arg(long)]
    json: bool,
}

/// Runs the program with the arguments of the process.
pub fn main() -> ExitCode {
    let mut rest = std::env::args_os().skip(1);
    match rest.next().as_deref().and_then(|first| first.to_str()) {
        Some(children::EXECUTE) => return children::execute(rest),
        Some(guard::GUARD) => {
            return rest.next().map_or(ExitCode::from(WRONG_USAGE), |root| {
                guard::watch(Path::new(&root))
            });
        }
        _ => {}
    }
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            // A closed pipe is the end of the output, not a failure.
            let _ = error.print();
            return ExitCode::from(if error.use_stderr() { WRONG_USAGE } else { 0 });
        }
    };
    match cli.command {
        Command::Check(arguments) => check(&arguments),
        Command::History(arguments) => show_history(&arguments),
        Command::Completions { shell } => {
            let mut script = Vec::new();
            clap_complete::generate(shell, &mut Cli::command(), "comesback", &mut script);
            print(&script)
        }
        Command::Man { command } => man(command),
    }
}

fn man(page: Option<Page>) -> ExitCode {
    let mut program = Cli::command().disable_help_subcommand(true);
    program.build();
    let name = page.map(|page| match page {
        Page::Check => "check",
        Page::History => "history",
    });
    let command = name
        .and_then(|name| program.find_subcommand(name))
        .cloned()
        .unwrap_or(program);
    let mut text = Vec::new();
    match clap_mangen::Man::new(command).render(&mut text) {
        Ok(()) => print(&text),
        Err(error) => complain(&error.to_string(), FAILED),
    }
}

/// Writes to stdout. A reader that went away is the end of the output.
fn print(bytes: &[u8]) -> ExitCode {
    let mut out = io::stdout().lock();
    match out.write_all(bytes).and_then(|()| out.flush()) {
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => {
            complain(&format!("cannot write the output: {error}"), FAILED)
        }
        _ => ExitCode::SUCCESS,
    }
}

fn complain(message: &str, code: u8) -> ExitCode {
    let _ = writeln!(io::stderr(), "comesback: {message}");
    ExitCode::from(code)
}

fn state(given: Option<&PathBuf>) -> Result<PathBuf, Stop> {
    given
        .cloned()
        .or_else(record::default_directory)
        .ok_or_else(|| {
            Stop::Failed("HOME is not set, so name a directory for the record with --state".into())
        })
}

fn show_history(arguments: &HistoryArguments) -> ExitCode {
    let runs = state(arguments.state.as_ref()).and_then(|directory| {
        if Record::is_there(&directory) {
            Record::open(&directory)?.runs(arguments.limit)
        } else {
            Ok(Vec::new())
        }
    });
    match runs {
        Ok(runs) => print(
            runs.iter()
                .map(|(time, report)| history::line(*time, report, arguments.json))
                .collect::<String>()
                .as_bytes(),
        ),
        Err(stop) => complain(&stop.to_string(), FAILED),
    }
}

/// What a run needs before it can start.
struct Prepared {
    source: Box<dyn Source>,
    record: Option<RefCell<Record>>,
    guard: Arc<Guard>,
    children: Children,
    options: Options,
}

fn prepare(arguments: &CheckArguments) -> Result<Prepared, Stop> {
    let source = open(arguments)?;
    let directory = state(arguments.state.as_ref())?;
    let record = if arguments.dry_run && !Record::is_there(&directory) {
        None
    } else {
        Some(RefCell::new(Record::open(&directory)?))
    };
    let seed = random().map_err(Stop::io("no random numbers"))? >> 32;
    let options = options(arguments, seed);
    let temporary = arguments
        .temporary
        .clone()
        .or_else(|| {
            std::env::var_os("TMPDIR")
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
        })
        .unwrap_or_else(|| "/var/tmp".into());
    let guard = Arc::new(Guard::create(&temporary)?);
    for path in guard::remove_leftovers(&temporary) {
        let _ = writeln!(
            io::stderr(),
            "comesback: an earlier run left {}, and it cannot be removed",
            text::path(&path)
        );
    }
    let children = Children::new(Arc::clone(&guard));
    watch(&children, &guard, arguments.time_limit).map_err(Stop::io("cannot watch for signals"))?;
    Ok(Prepared {
        source,
        record,
        guard,
        children,
        options,
    })
}

fn options(arguments: &CheckArguments, seed: u64) -> Options {
    Options {
        amount: if arguments.everything {
            Amount::Everything
        } else {
            Amount::Sample {
                limits: Limits {
                    files: arguments.max_files,
                    bytes: arguments.max_size,
                },
                seed: arguments.seed.unwrap_or(seed),
                first: if arguments.seed.is_some() {
                    First::Seed
                } else {
                    First::Unproven
                },
            }
        },
        accept_smaller: arguments.accept_smaller,
        max_age: arguments.max_age,
        live: match &arguments.live {
            Some(path) => LiveFiles::Below(path.clone()),
            None if arguments.no_live => LiveFiles::Ignored,
            None => LiveFiles::InPlace,
        },
        expect_missing: arguments.expect_missing.clone(),
        only: arguments.only.clone(),
        skip: arguments.skip.clone(),
        dry_run: arguments.dry_run,
    }
}

fn check(arguments: &CheckArguments) -> ExitCode {
    let prepared = match prepare(arguments) {
        Ok(prepared) => prepared,
        Err(stop) => return complain(&stop.to_string(), UNFINISHED),
    };
    let shows_phase = io::stderr().is_terminal() && !arguments.quiet;
    let phase = |what: &str| {
        if shows_phase {
            let _ = write!(io::stderr(), "\r\x1b[K{what} ");
        }
    };
    let check = Check {
        tool: tool_name(arguments.tool),
        source: &*prepared.source,
        options: &prepared.options,
        children: &prepared.children,
        guard: &prepared.guard,
        now: Timestamp::now(),
        host: rustix::system::uname()
            .nodename()
            .to_string_lossy()
            .into_owned(),
        record: prepared.record.as_ref(),
        phase: &phase,
    };
    let (mut failed, mut unfinished, mut written) = (false, false, ExitCode::SUCCESS);
    check.run(&mut |report| {
        if shows_phase {
            let _ = write!(io::stderr(), "\r\x1b[K");
        }
        failed |= report.outcome == Outcome::Failed;
        unfinished |= report.outcome == Outcome::Unfinished;
        if print(answer(&report, arguments).as_bytes()) != ExitCode::SUCCESS {
            written = ExitCode::from(FAILED);
        }
    });
    if let Err(stop) = prepared.guard.finish() {
        return complain(&stop.to_string(), UNFINISHED);
    }
    if let Err(Stop::Signal(signal)) = prepared.children.go_on() {
        return ExitCode::from(u8::try_from(KILLED_BY_SIGNAL + signal).unwrap_or(FAILED));
    }
    match (failed, unfinished) {
        (true, _) => ExitCode::from(FAILED),
        (false, true) => ExitCode::from(UNFINISHED),
        (false, false) => written,
    }
}

fn open(arguments: &CheckArguments) -> Result<Box<dyn Source>, Stop> {
    let repository = arguments.repository.clone();
    Ok(match arguments.tool {
        Tool::Restic => Box::new(Restic::new(repository)?),
        Tool::Borg => Box::new(Borg::new(repository)?),
        Tool::Kopia => Box::new(Kopia::new(repository)?),
        Tool::Tar => Box::new(Tar::new(repository)?),
        Tool::Directory => Box::new(Directory::new(repository)?),
    })
}

fn tool_name(tool: Tool) -> &'static str {
    match tool {
        Tool::Restic => "restic",
        Tool::Borg => "borg",
        Tool::Kopia => "kopia",
        Tool::Tar => "tar",
        Tool::Directory => "directory",
    }
}

fn answer(report: &Report, arguments: &CheckArguments) -> String {
    if arguments.quiet && report.outcome == Outcome::Passed {
        return String::new();
    }
    if arguments.json {
        return serde_json::to_string(report).map_or_else(
            |error| format!("{{\"error\":\"{error}\"}}\n"),
            |line| line + "\n",
        );
    }
    let colour = match arguments.color {
        Colour::Always => true,
        Colour::Never => false,
        Colour::Auto => {
            let set = |name| std::env::var_os(name).is_some_and(|value| !value.is_empty());
            io::stdout().is_terminal()
                && !set("NO_COLOR")
                && std::env::var_os("TERM").is_none_or(|term| term != "dumb")
        }
    };
    report.text(arguments.verbose, colour)
}

/// Stops the run on a signal, when it takes too long and when the disk fills up.
fn watch(children: &Children, guard: &Arc<Guard>, limit: Duration) -> io::Result<()> {
    let mut signals = Signals::new([SIGHUP, SIGINT, SIGQUIT, SIGTERM])?;
    let (children, guard) = (children.clone(), Arc::clone(guard));
    let started = Instant::now();
    thread::spawn(move || {
        let mut told = None;
        loop {
            for signal in signals.pending() {
                if told.is_some() {
                    std::process::exit(KILLED_BY_SIGNAL + signal);
                }
                children.stop(Stop::Signal(signal));
            }
            if started.elapsed() > limit {
                children.stop(Stop::TimeLimit(limit));
            }
            if let (Ok(free), Ok(reserve)) = (guard.free_space(), guard.reserve())
                && free < reserve / 2
            {
                children.stop(Stop::DiskFull {
                    free,
                    place: guard.root().to_owned(),
                });
            }
            if let Err(stop) = children.go_on() {
                let since = *told.get_or_insert_with(Instant::now);
                if since.elapsed() > GRACE {
                    let _ = writeln!(io::stderr(), "comesback: {stop}");
                    std::process::exit(match stop {
                        Stop::Signal(signal) => KILLED_BY_SIGNAL + signal,
                        _ => i32::from(UNFINISHED),
                    });
                }
            }
            thread::sleep(WATCH);
        }
    });
    Ok(())
}
