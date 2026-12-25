//! Measures the budgets in docs/architecture.md. Needs `make setup` before.

use std::error::Error;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const PROGRAM: &str = env!("CARGO_BIN_EXE_comesback");
const FILES: usize = 100_000;
const LISTED: usize = 1_000_000;
const ROUNDS: usize = 5;

fn main() -> Result<()> {
    let place = tempfile::tempdir()?;
    let place = place.path().canonicalize()?;
    start()?;
    sample(&place)?;
    memory(&place)
}

fn start() -> Result<()> {
    let mut times = Vec::new();
    for _ in 0..200 {
        let started = Instant::now();
        Command::new(PROGRAM).arg("--version").output()?;
        times.push(started.elapsed());
    }
    times.sort();
    writeln!(
        io::stdout(),
        "start: median {:?}, 99th percentile {:?}",
        times[100],
        times[197]
    )?;
    Ok(())
}

fn command(place: &Path, tools: &Path, program: &str) -> Command {
    let path = std::env::var("PATH").unwrap_or_default();
    let mut command = Command::new(program);
    command
        .env("PATH", format!("{}:{path}", tools.display()))
        .env("HOME", place)
        .env("TMPDIR", place)
        .env("RESTIC_PASSWORD", "of the benchmark")
        .env("RESTIC_REPOSITORY", place.join("repository"));
    command
}

fn run(command: &mut Command) -> Result<Duration> {
    let started = Instant::now();
    let output = command.output()?;
    if !output.status.success() {
        return Err(format!(
            "{command:?}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(started.elapsed())
}

/// A sample of 500 files, and the time that restic alone takes to list the
/// files and to restore as many.
fn sample(place: &Path) -> Result<()> {
    let tools = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/target/tools/bin"));
    let live = place.join("live");
    for number in 0..FILES {
        let directory = live.join(format!("{}/{}", number % 100, number / 100 % 10));
        if number < 1000 {
            fs::create_dir_all(&directory)?;
        }
        fs::write(
            directory.join(number.to_string()),
            number.to_string().repeat(number % 3000),
        )?;
    }
    let restic = |arguments: &[&str]| run(command(place, &tools, "restic").args(arguments));
    restic(&["init"])?;
    restic(&["backup", "--quiet", live.to_str().ok_or("a path")?])?;
    let mut times = Vec::new();
    for _ in 0..ROUNDS {
        let listed = restic(&["--no-lock", "--no-cache", "--json", "ls", "latest"])?;
        let started = Instant::now();
        let output = command(place, &tools, PROGRAM)
            .args(["check", "restic", "--json"])
            .output()?;
        let whole = started.elapsed();
        let report: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        let restored = report["restored"]["seconds"]
            .as_f64()
            .ok_or("nothing was restored")?;
        let restored = Duration::try_from_secs_f64(restored)?;
        times.push((whole, whole.saturating_sub(listed + restored)));
    }
    times.sort();
    let (whole, own) = times[ROUNDS / 2];
    let (fastest, slowest) = (times[0].0, times[ROUNDS - 1].0);
    writeln!(
        io::stdout(),
        "500 of {FILES} files: median {whole:?}, from {fastest:?} to {slowest:?}, {own:?} of it on top of what restic takes to list and restore"
    )?;
    Ok(())
}

/// The memory with a million files in the list of a program that does nothing.
fn memory(place: &Path) -> Result<()> {
    let tools = place.join("tools");
    fs::create_dir(&tools)?;
    let mut list = String::new();
    for number in 0..LISTED {
        writeln!(
            list,
            "{{\"name\":\"file{number}\",\"type\":\"file\",\"path\":\"/home/somebody/projects/number{}/source/file{number}\",\"size\":1,\"mtime\":\"2026-01-01T00:00:00Z\"}}",
            number % 5000
        )?;
    }
    fs::write(place.join("list"), list)?;
    let script = format!(
        "#!/bin/sh\ncase \"$*\" in\nversion) echo restic 0.20.0;;\n*snapshots) echo '[{{\"id\":\"0123456789\",\"time\":\"'$(date -u +%Y-%m-%dT%H:%M:%SZ)'\",\"hostname\":\"h\",\"paths\":[\"/home\"]}}]';;\n*\" ls \"*) cat '{}/list';;\nesac\n",
        place.display()
    );
    let restic = tools.join("restic");
    fs::write(&restic, script)?;
    fs::set_permissions(&restic, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
    let option = if cfg!(target_os = "macos") {
        "-l"
    } else {
        "-v"
    };
    let started = Instant::now();
    let output = command(place, &tools, "/usr/bin/time")
        .args([option, PROGRAM, "check", "restic", "--no-live"])
        .output()?;
    let said = String::from_utf8_lossy(&output.stderr).into_owned();
    let line = said
        .lines()
        .find(|line| line.to_lowercase().contains("maximum resident set size"))
        .ok_or("no answer of time")?;
    writeln!(
        io::stdout(),
        "{LISTED} files in the list: {} in {:?}",
        line.trim(),
        started.elapsed()
    )?;
    Ok(())
}
