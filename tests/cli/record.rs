use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::common::{Answer, Place, answer, by_size, flip, noise};

fn backed_up() -> (Place, String) {
    let place = Place::new();
    place.fill();
    let repository = place.path("repository").to_str().expect("UTF-8").to_owned();
    place.tool("restic", &["init", "--quiet", "--repo", &repository]);
    backup(&place, &repository);
    (place, repository)
}

fn backup(place: &Place, repository: &str) {
    place.tool(
        "restic",
        &[
            "--quiet",
            "--repo",
            repository,
            "backup",
            place.path("live").to_str().expect("UTF-8"),
        ],
    );
}

fn check(place: &Place, repository: &str, more: &[&str]) -> Answer {
    place.check_json(&[&["restic", repository], more].concat())
}

fn state(place: &Place) -> PathBuf {
    let below_home = if cfg!(target_os = "macos") {
        "home/Library/Application Support"
    } else {
        "home/.local/state"
    };
    place.path(below_home).join("comesback")
}

fn history(place: &Place, arguments: &[&str]) -> Answer {
    answer(
        place
            .command(env!("CARGO_BIN_EXE_comesback"))
            .arg("history")
            .args(arguments)
            .output()
            .expect("it starts"),
    )
}

#[test]
fn over_time_everything_is_restored_once() {
    let (place, repository) = backed_up();
    let covered: Vec<_> = (0..4)
        .map(|_| check(&place, &repository, &["--max-files", "20"]).json()["coverage"].clone())
        .collect();
    let files: Vec<_> = covered
        .iter()
        .map(|coverage| coverage["files"].as_u64().expect("a number"))
        .collect();
    assert_eq!(files, [20, 40, 49, 49]);
    assert_eq!(covered[2]["runs_left"], serde_json::Value::Null);
    assert_eq!(
        covered[2]["bytes"],
        check(&place, &repository, &[]).json()["snapshot"]["bytes"]
    );

    place.write("live/docs/file1", "a new version");
    backup(&place, &repository);
    let answer = check(&place, &repository, &["--max-files", "1"]);
    assert_eq!(
        answer.json()["coverage"]["files"],
        49,
        "the new version comes first: {answer:?}"
    );
}

#[test]
fn a_dry_run_plans_what_the_next_run_does() {
    let (place, repository) = backed_up();
    for _ in 0..3 {
        let limit = ["--max-files", "7"];
        let planned = check(&place, &repository, &[&limit[..], &["--dry-run"]].concat()).json();
        let done = check(&place, &repository, &limit).json();
        assert_eq!(done["restored"]["files"], 7);
        assert_eq!(done["restored"]["bytes"], planned["restored"]["bytes"]);
    }
}

#[test]
fn a_seed_picks_the_same_files_whatever_was_restored_before() {
    let (place, repository) = backed_up();
    let bytes = || {
        check(&place, &repository, &["--max-files", "9", "--seed", "5"]).json()["restored"]["bytes"]
            .clone()
    };
    assert_eq!(bytes(), bytes());
}

#[test]
fn damage_is_not_forgotten_until_the_file_comes_back() {
    let (place, repository) = backed_up();
    let pack = by_size(&Path::new(&repository).join("data"))[0].1.clone();
    flip(&pack, 1_000_000);
    assert_eq!(check(&place, &repository, &[]).code, Some(1));
    // A new date makes it another version of the same damaged file.
    let large = fs::File::options()
        .write(true)
        .open(place.path("live/large"))
        .expect("a file");
    large
        .set_modified(std::time::SystemTime::now())
        .expect("a date");
    backup(&place, &repository);
    for _ in 0..3 {
        let answer = check(&place, &repository, &["--max-files", "1"]);
        assert_eq!(answer.code, Some(1), "{answer:?}");
        assert!(answer.has("damaged", "problems"));
    }
    let answer = check(
        &place,
        &repository,
        &["--max-files", "1", "--max-size", "1M"],
    );
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(answer.has("failed_before", "problems"));
    flip(&pack, 1_000_000);
    assert_eq!(
        check(&place, &repository, &["--max-files", "1"]).code,
        Some(0)
    );
    let answer = check(
        &place,
        &repository,
        &["--max-files", "1", "--max-size", "1M"],
    );
    assert_eq!(answer.code, Some(0), "{answer:?}");
}

#[test]
fn a_snapshot_that_lost_half_fails_until_it_is_accepted() {
    let (place, repository) = backed_up();
    assert_eq!(check(&place, &repository, &[]).code, Some(0));
    for name in ["docs", "large"] {
        let path = place.path("live").join(name);
        let _ = fs::remove_dir_all(&path);
        let _ = fs::remove_file(&path);
    }
    fs::create_dir(place.path("live/docs")).expect("a new directory");
    backup(&place, &repository);
    for _ in 0..2 {
        let answer = check(&place, &repository, &[]);
        assert_eq!(answer.code, Some(1), "{answer:?}");
        assert!(answer.has("shrunk", "problems"));
        let emptied = answer
            .remark("empty_too", "not_proven")
            .expect("it is found");
        assert!(
            emptied["items"][0]["name"]
                .as_str()
                .expect("a path")
                .ends_with("live/docs"),
            "{emptied}"
        );
    }
    let answer = check(&place, &repository, &["--accept-smaller"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert!(answer.has("shrunk", "not_proven"));
    assert_eq!(check(&place, &repository, &[]).code, Some(0));
}

#[test]
fn the_first_run_looks_at_the_snapshot_before() {
    let (place, repository) = backed_up();
    fs::remove_dir_all(place.path("live/docs")).expect("it is there");
    fs::create_dir(place.path("live/docs")).expect("a new directory");
    backup(&place, &repository);
    let answer = check(&place, &repository, &["--no-live"]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(answer.has("emptied", "problems"));
}

#[test]
fn the_record_is_private_and_names_no_file() {
    let (place, repository) = backed_up();
    assert_eq!(check(&place, &repository, &["--dry-run"]).code, Some(0));
    assert!(!state(&place).exists(), "a dry run writes nothing");
    assert_eq!(check(&place, &repository, &[]).code, Some(0));
    let file = state(&place).join("record.db");
    assert_eq!(
        file.metadata().expect("it is there").permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        state(&place)
            .metadata()
            .expect("it is there")
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    let content = fs::read(&file).expect("our own file");
    assert!(!content.windows(6).any(|word| word == b"file39"));
}

#[test]
fn history_shows_earlier_runs() {
    let (place, repository) = backed_up();
    let empty = history(&place, &[]);
    assert_eq!((empty.code, empty.text.as_str()), (Some(0), ""));
    check(&place, &repository, &["--max-files", "49"]);
    check(&place, &repository, &["--only", "nothing"]);
    let text = history(&place, &[]).text;
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "{text}");
    assert!(
        lines[0].contains("  passed  ")
            && lines[0].ends_with("49 files restored, 100% came back at least once"),
        "{text}"
    );
    assert!(
        lines[1].contains("  failed  ") && lines[2].contains("no series was asked for"),
        "{text}"
    );
    let last = history(&place, &["--limit", "1", "--json"]).json();
    assert_eq!(last["outcome"], "failed");
    assert!(last["run"].is_string());
}

#[test]
fn a_run_that_cannot_remember_does_not_pass() {
    let (place, repository) = backed_up();
    let file = place.write("not-a-directory", "x");
    let answer = place.check(&[
        "restic",
        &repository,
        "--state",
        file.to_str().expect("UTF-8"),
    ]);
    assert_eq!(answer.code, Some(3), "{answer:?}");
    assert!(
        answer.errors.contains("cannot open the record"),
        "{answer:?}"
    );
    let without_home = place
        .command(env!("CARGO_BIN_EXE_comesback"))
        .args(["check", "restic", &repository])
        .env_remove("HOME")
        .output()
        .expect("it starts");
    assert!(String::from_utf8_lossy(&without_home.stderr).contains("--state"));
}

#[test]
fn a_directory_that_is_no_longer_backed_up_is_missed_without_live_files() {
    let (place, repository) = backed_up();
    let keep = ["--no-live"];
    assert_eq!(check(&place, &repository, &keep).code, Some(0));
    let (live, docs) = (place.path("live"), place.path("live/docs"));
    for number in 0..40 {
        place.write(&format!("live/more/{number}"), "x");
    }
    let arguments = [
        "--quiet",
        "--repo",
        &repository,
        "backup",
        text(&live),
        "--exclude",
        text(&docs),
    ];
    place.tool("restic", &arguments);
    for _ in 0..2 {
        let answer = check(&place, &repository, &keep);
        assert_eq!(answer.code, Some(1), "{answer:?}");
        assert!(
            !answer.has("shrunk", "problems"),
            "it is not half of all: {answer:?}"
        );
        let lost = answer.remark("lost", "problems").expect("it is missed");
        assert_eq!(
            format!("/{}", lost["items"][0]["name"].as_str().expect("a path")),
            text(&docs)
        );
    }
    let answer = check(&place, &repository, &["--no-live", "--accept-smaller"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(check(&place, &repository, &keep).code, Some(0));
}

#[test]
fn a_directory_that_was_removed_is_named_and_no_problem() {
    let (place, repository) = backed_up();
    assert_eq!(check(&place, &repository, &[]).code, Some(0));
    fs::remove_dir_all(place.path("live/docs")).expect("it is there");
    backup(&place, &repository);
    let answer = check(&place, &repository, &[]);
    assert!(answer.has("removed", "not_proven"), "{answer:?}");
    assert!(!answer.has("lost", "problems") && !answer.has("emptied", "problems"));
}

#[test]
fn a_file_that_always_changes_and_is_never_backed_up_is_missed() {
    let place = Place::new();
    place.fill();
    let repository = place.path("repository").to_str().expect("UTF-8").to_owned();
    place.tool("restic", &["init", "--quiet", "--repo", &repository]);
    let live = place.path("live");
    let night = |number: u32| {
        let arguments = [
            "--quiet",
            "--repo",
            &repository,
            "backup",
            text(&live),
            "--exclude",
            "*.db",
        ];
        place.tool("restic", &arguments);
        // One is written in place, and one is replaced.
        let content = format!("night {number}");
        place.write("live/in-place.db", &content);
        let new = place.write("live/new", &content);
        fs::rename(new, live.join("replaced.db")).expect("one disk");
        check(&place, &repository, &[])
    };
    let first = night(1);
    assert_eq!(first.code, Some(0), "both may be new: {first:?}");
    assert_eq!(
        check(&place, &repository, &[]).code,
        Some(0),
        "the same snapshot says nothing new"
    );
    for number in 2..4 {
        let answer = night(number);
        assert_eq!(answer.code, Some(1), "{answer:?}");
        assert_eq!(
            answer
                .remark("missing_again", "problems")
                .expect("they are missed")["count"],
            1
        );
        let replaced = answer
            .remark("come_and_go", "not_proven")
            .expect("it is named");
        assert!(
            replaced["items"][0]["name"]
                .as_str()
                .expect("a path")
                .ends_with("replaced.db")
        );
    }
    assert_eq!(
        check(&place, &repository, &["--expect-missing", "**/*.db"]).code,
        Some(0)
    );
}

#[test]
fn large_files_get_their_turn_and_what_waits_is_named() {
    let place = Place::new();
    let repository = place.path("repository").to_str().expect("UTF-8").to_owned();
    place.tool("restic", &["init", "--quiet", "--repo", &repository]);
    let limits = ["--no-live", "--max-size", "1000000", "--max-files", "8"];
    let night = |number: u8| {
        for file in 0..30_usize {
            let content: Vec<u8> = noise(100_000 + file)
                .iter()
                .map(|byte| byte ^ number)
                .collect();
            place.write(&format!("live/small{file}"), content);
        }
        place.write("live/dump", noise(950_000 + usize::from(number)));
        backup(&place, &repository);
        check(&place, &repository, &limits)
    };
    let first = night(1);
    assert_eq!(first.json()["restored"]["bytes"], 950_001, "{first:?}");
    let waits = first
        .remark("never_restored", "not_proven")
        .expect("they are named");
    assert_eq!(waits["count"], 30);
    assert!(
        waits["items"][0]["name"]
            .as_str()
            .expect("a path")
            .ends_with("live/small29")
    );
    assert!(first.json()["coverage"]["runs_left"].is_u64());
    let second = night(2);
    assert_eq!(
        second.json()["coverage"]["runs_left"],
        serde_json::Value::Null,
        "{second:?}"
    );
    assert_eq!(second.json()["coverage"]["falls_behind"], true);
    assert!(second.has("falls_behind", "not_proven"));
}

#[test]
fn quiet_tells_a_lasting_gap_once() {
    let (place, repository) = backed_up();
    let arguments = ["restic", &repository, "--quiet", "--max-size", "1M"];
    let first = place.check(&arguments);
    assert_eq!(first.code, Some(0), "{first:?}");
    assert!(
        first.text.starts_with("passed") && first.text.contains("live/large"),
        "{first:?}"
    );
    let second = place.check(&arguments);
    assert_eq!((second.code, second.text.as_str()), (Some(0), ""));
}

fn text(path: &Path) -> &str {
    path.to_str().expect("UTF-8")
}
