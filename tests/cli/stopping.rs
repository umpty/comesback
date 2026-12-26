use std::fs;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::common::Place;

/// A run that hangs in the middle of a restore, with a file already there.
struct Hanging {
    place: Place,
    child: Child,
    restored: PathBuf,
    tool: String,
}

fn hang() -> Hanging {
    let place = Place::new();
    place.script(
        "restic",
        r#"#!/bin/sh
case "$*" in
  version) echo "restic 0.20.0" ;;
  *snapshots) echo '[{"id":"0123456789","time":"2020-01-01T00:00:00Z","hostname":"h","paths":["/a"]}]' ;;
  *" ls "*) echo '{"path":"/a/f","type":"file","size":1}' ;;
  *" restore "*)
    while [ "$1" != --target ]; do shift; done
    mkdir -p "$2/a/locked"
    echo private > "$2/a/f"
    chmod 000 "$2/a/locked"
    sleep 600 &
    echo $$ > "$HOME/tool"
    wait ;;
esac
"#,
    );
    let mut child = place
        .scripted(&["restic", "/nowhere", "--no-live"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("it starts");
    let tool = place.path("home/tool");
    let tool = until("the restore starts", || {
        let ended = child.try_wait().expect("our own child").is_some();
        assert!(!ended, "it ended early: {}", said(&mut child));
        fs::read_to_string(&tool)
            .ok()
            .filter(|pid| pid.ends_with('\n'))
    });
    let run = fs::read_dir(place.path("temporary"))
        .expect("it is there")
        .next()
        .expect("a run")
        .expect("an entry")
        .path();
    let mode = run.metadata().expect("it is there").permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
    Hanging {
        restored: run.join("restored/a/f"),
        tool: tool.trim().to_owned(),
        place,
        child,
    }
}

fn said(child: &mut Child) -> String {
    let output = child.stdout.take().expect("it is piped");
    let errors = child.stderr.take().expect("it is piped");
    std::io::read_to_string(output.chain(errors)).expect("UTF-8")
}

fn until<T>(what: &str, mut look: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(found) = look() {
            return found;
        }
        assert!(start.elapsed() < Duration::from_secs(30), "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn signal(name: &str, process: &str) -> bool {
    Command::new("kill")
        .args([name, process])
        .stderr(Stdio::null())
        .status()
        .expect("kill is there")
        .success()
}

#[test]
fn a_signal_ends_the_run_and_removes_what_was_restored() {
    for (name, code) in [("-INT", 130), ("-TERM", 143), ("-HUP", 129)] {
        let run = hang();
        assert!(run.restored.exists());
        assert!(signal(name, &run.child.id().to_string()));
        let output = run.child.wait_with_output().expect("it ends");
        assert_eq!(output.status.code(), Some(code));
        assert!(String::from_utf8_lossy(&output.stdout).starts_with("UNFINISHED"));
        assert!(run.place.is_clean(), "{name}");
        assert!(!signal("-0", &run.tool), "the tool still runs");
    }
}

#[test]
fn kill_9_cannot_leave_restored_files_behind() {
    let mut run = hang();
    assert!(signal("-KILL", &run.child.id().to_string()));
    assert_eq!(run.child.wait().expect("it ends").signal(), Some(9));
    until("the guard cleans up", || run.place.is_clean().then_some(()));
    until("the tool ends", || (!signal("-0", &run.tool)).then_some(()));
}

#[test]
fn a_run_takes_no_longer_than_it_may() {
    let run = hang();
    signal("-KILL", &run.child.id().to_string());
    let output = run
        .place
        .scripted(&["restic", "/nowhere", "--no-live", "--time-limit", "1s"])
        .output()
        .expect("it starts");
    assert_eq!(output.status.code(), Some(3));
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(text.contains("--time-limit"), "{text}");
    until("the guards clean up", || run.place.is_clean().then_some(()));
}
