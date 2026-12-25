use std::process::Stdio;

use crate::common::{Place, answer};

fn run(arguments: &[&str]) -> crate::common::Answer {
    answer(
        Place::new()
            .command(env!("CARGO_BIN_EXE_comesback"))
            .args(arguments)
            .output()
            .expect("it starts"),
    )
}

#[test]
fn help_and_version_exit_with_0() {
    for arguments in [
        &["--help"][..],
        &["-h"],
        &["check", "--help"],
        &["--version"],
        &["man"],
        &["man", "check"],
        &["completions", "bash"],
    ] {
        let answer = run(arguments);
        assert_eq!(answer.code, Some(0), "{arguments:?}");
        assert!(
            !answer.text.is_empty() && answer.errors.is_empty(),
            "{arguments:?}"
        );
    }
    assert!(run(&["--help"]).text.contains("Exit codes:"));
    assert_eq!(
        run(&["--version"]).text,
        format!("comesback {}\n", env!("CARGO_PKG_VERSION"))
    );
    assert!(run(&["man", "check"]).text.contains("comesback-check"));
}

#[test]
fn wrong_usage_exits_with_2() {
    for (arguments, said) in [
        (&["check"][..], "required"),
        (&["checks"], "exists: 'check'"),
        (&["check", "restic", "--max-aeg", "1d"], "--max-age"),
        (
            &["check", "restic", "--max-age", "soon"],
            "is not a duration",
        ),
        (&["check", "restic", "--max-size", "1X"], "is not a size"),
        (&["check", "restic", "--max-files", "0"], "0"),
        (
            &["check", "restic", "--everything", "--seed", "1"],
            "cannot be used with",
        ),
        (
            &["check", "restic", "--expect-missing", "/"],
            "matches no path",
        ),
    ] {
        let answer = run(arguments);
        assert_eq!(answer.code, Some(2), "{arguments:?}");
        assert!(
            answer.errors.contains(said) && answer.text.is_empty(),
            "{answer:?}"
        );
    }
}

#[test]
fn a_closed_pipe_is_the_end_of_the_output() {
    let mut child = Place::new()
        .command(env!("CARGO_BIN_EXE_comesback"))
        .args(["completions", "zsh"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("it starts");
    drop(child.stdout.take());
    let output = child.wait_with_output().expect("it ends");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");
}

#[test]
fn the_hidden_guard_removes_only_what_this_program_made() {
    let place = Place::new();
    let kept = place.write("precious/file", "x");
    let precious = place.path("precious");
    let answer = answer(
        place
            .command(env!("CARGO_BIN_EXE_comesback"))
            .arg("__guard")
            .arg(&precious)
            .output()
            .expect("it starts"),
    );
    assert_eq!(answer.code, Some(1));
    assert!(kept.exists());
}
