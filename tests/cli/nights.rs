//! What happens night after night on a machine that is in use, and what could
//! hide behind it.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use crate::common::{Answer, Place, by_size, flip};

fn text(path: &Path) -> &str {
    path.to_str().expect("UTF-8")
}

fn with_repository() -> (Place, String) {
    let place = Place::new();
    place.fill();
    let repository = text(&place.path("repository")).to_owned();
    place.tool("restic", &["init", "--quiet", "--repo", &repository]);
    (place, repository)
}

fn backup(place: &Place, repository: &str, more: &[&str]) {
    let live = place.path("live");
    let arguments = ["--quiet", "--repo", repository, "backup", text(&live)];
    place.tool("restic", &[&arguments[..], more].concat());
}

fn check(place: &Place, repository: &str, more: &[&str]) -> Answer {
    place.check_json(&[&["restic", repository], more].concat())
}

/// A run that passes and still says this.
fn assert_told(place: &Place, repository: &str, words: &[&str]) {
    let answer = place.check(&["restic", repository, "--quiet"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert!(
        words.iter().all(|word| answer.text.contains(word)),
        "{answer:?}"
    );
}

/// Clocks of file systems are coarse, and dates near a backup say nothing.
fn wait() {
    std::thread::sleep(Duration::from_millis(1200));
}

#[test]
fn files_of_a_service_that_stops_for_its_backup_are_no_problem() {
    let (place, repository) = with_repository();
    place.write("live/svc.db", "a database");
    let night = || {
        for name in ["live/svc.db-wal", "live/svc.pid"] {
            let _ = fs::remove_file(place.path(name));
        }
        backup(&place, &repository, &[]);
        place.write("live/svc.db-wal", "a log");
        place.write("live/svc.pid", "1");
    };
    night();
    assert_eq!(check(&place, &repository, &[]).code, Some(0));
    night();
    assert_told(
        &place,
        &repository,
        &["svc.db-wal", "svc.pid", "--expect-missing"],
    );
    night();
    let answer = check(&place, &repository, &[]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(
        answer
            .remark("come_and_go", "not_proven")
            .expect("they are named")["count"],
        2
    );
}

#[test]
fn a_directory_that_was_emptied_on_purpose_is_named_and_no_problem() {
    let (place, repository) = with_repository();
    for number in 0..25 {
        place.write(&format!("live/mail/new/{number}"), "x");
    }
    fs::create_dir(place.path("live/mail/cur")).expect("a new directory");
    backup(&place, &repository, &[]);
    assert_eq!(check(&place, &repository, &[]).code, Some(0));
    for number in 0..25 {
        let (from, to) = (
            format!("live/mail/new/{number}"),
            format!("live/mail/cur/{number}"),
        );
        fs::rename(place.path(&from), place.path(&to)).expect("one disk");
    }
    backup(&place, &repository, &[]);
    let answer = check(&place, &repository, &["--no-live"]);
    assert_eq!(answer.code, Some(1), "nobody can be asked: {answer:?}");
    assert!(answer.has("emptied", "problems"));
    assert_told(
        &place,
        &repository,
        &["mail/new", "A disk that is not mounted looks the same"],
    );
    // New mail that came after the backup changes nothing about that.
    place.write("live/mail/new/today", "x");
    // It may be such a disk, so it is named until there are files again.
    let answer = check(&place, &repository, &[]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert!(answer.has("empty_too", "not_proven"));
    let answer = check(&place, &repository, &["--accept-smaller"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert!(!check(&place, &repository, &[]).has("empty_too", "not_proven"));
}

#[test]
fn a_directory_that_was_renamed_after_the_backup_waits_for_the_next() {
    let (place, repository) = with_repository();
    for number in 0..5 {
        place.write(&format!("live/uploads/{number}"), "x");
    }
    place.write("live/archive/older", "x");
    wait();
    backup(&place, &repository, &[]);
    let (from, to) = (
        place.path("live/uploads"),
        place.path("live/archive/uploads-2025"),
    );
    fs::rename(from, &to).expect("one disk");
    assert_told(
        &place,
        &repository,
        &["archive/uploads-2025", "though they are older"],
    );
    // A backup that leaves it out hid behind the new name for one night.
    backup(&place, &repository, &["--exclude", text(&to)]);
    let answer = check(&place, &repository, &[]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(answer.has("missing_again", "problems") || answer.has("not_in_snapshot", "problems"));
    backup(&place, &repository, &[]);
    assert_eq!(check(&place, &repository, &[]).code, Some(0));
}

#[test]
fn a_directory_at_the_top_of_a_mirror_can_be_renamed() {
    let place = Place::new();
    for number in 0..25 {
        place.write(&format!("live/uploads/{number}"), "x");
    }
    for number in 0..30 {
        place.write(&format!("live/docs/{number}"), "x");
    }
    mirror(&place, None);
    assert_eq!(check_mirror(&place).code, Some(0));
    fs::rename(place.path("live/uploads"), place.path("live/former")).expect("one disk");
    fs::remove_dir_all(place.path("mirror/uploads")).expect("it is there");
    mirror(&place, None);
    let answer = check_mirror(&place);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert!(answer.has("removed", "not_proven"));
}

#[test]
fn a_release_that_was_replaced_after_the_backup_waits_for_the_next() {
    let (place, repository) = with_repository();
    for number in 0..9 {
        place.write(&format!("live/current/{number}"), "old release");
        place.write(&format!("live/next/{number}"), "new release, longer");
    }
    wait();
    backup(&place, &repository, &[]);
    let path = |name: &str| place.path("live").join(name);
    fs::rename(path("current"), path("former")).expect("one disk");
    fs::rename(path("next"), path("current")).expect("one disk");
    place.write("live/current/log", "written at the start");
    let answer = check(&place, &repository, &[]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(
        answer
            .remark("unsettled", "not_proven")
            .expect("they are named")["count"],
        9
    );
    wait();
    backup(&place, &repository, &[]);
    let answer = check(&place, &repository, &[]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert!(!answer.has("unsettled", "not_proven"));
}

/// A mirror that is brought up to date, apart from one file.
fn mirror(place: &Place, without: Option<&str>) {
    let (live, mirror) = (place.path("live"), place.path("mirror"));
    fs::create_dir_all(&mirror).expect("a new directory");
    for entry in fs::read_dir(&live).expect("it is there") {
        let entry = entry.expect("an entry");
        if entry.file_name().to_str() != without {
            let copy = Command::new("cp")
                .arg("-Rp")
                .arg(entry.path())
                .arg(&mirror)
                .status();
            assert!(copy.expect("cp is there").success());
        }
    }
}

fn check_mirror(place: &Place) -> Answer {
    let (mirror, live) = (place.path("mirror"), place.path("live"));
    place.check_json(&["directory", text(&mirror), "--live", text(&live)])
}

#[test]
fn a_busy_file_that_a_mirror_never_updates_does_not_pass() {
    for without in [None, Some("app.db")] {
        let place = Place::new();
        place.write("live/app.db", "night 0");
        place.write("live/notes", "0");
        mirror(&place, None);
        for night in 1..=4 {
            wait();
            wait();
            place.write("live/app.db", format!("night {night}, and more"));
            let answer = check_mirror(&place);
            let is_missed = without.is_some() && night > 1;
            assert_eq!(
                answer.code,
                Some(i32::from(is_missed)),
                "night {night}: {answer:?}"
            );
            assert_eq!(answer.has("outdated", "problems"), is_missed);
            wait();
            wait();
            place.write("live/notes", format!("night {night}"));
            mirror(&place, without);
        }
    }
}

#[test]
fn a_busy_file_that_is_missing_in_a_mirror_does_not_pass() {
    let place = Place::new();
    place.write("live/app.db", "night 0");
    let mut answers = Vec::new();
    for night in 1..=2 {
        place.write("live/notes", format!("night {night}"));
        mirror(&place, Some("app.db"));
        wait();
        place.write("live/app.db", format!("night {night}"));
        answers.push(check_mirror(&place));
    }
    assert_eq!(answers[0].code, Some(0), "{answers:?}");
    assert_eq!(answers[1].code, Some(1), "{answers:?}");
}

#[test]
fn a_stale_file_below_a_changed_directory_is_named_and_then_fails() {
    let place = Place::new();
    place.write("live/docs/skipped", "one");
    place.write("live/notes", "0");
    mirror(&place, None);
    wait();
    wait();
    place.write("live/docs/skipped", "another size");
    wait();
    wait();
    // The mirror leaves the directory out from now on.
    place.write("live/notes", "1");
    mirror(&place, Some("docs"));
    place.write("live/docs/new", "x");
    fs::remove_file(place.path("live/docs/new")).expect("it is there");
    let answer = check_mirror(&place);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(
        answer
            .remark("unsettled", "not_proven")
            .expect("it is named")["count"],
        1
    );
    wait();
    wait();
    place.write("live/notes", "2");
    mirror(&place, Some("docs"));
    let answer = check_mirror(&place);
    assert_eq!(answer.code, Some(1), "{answer:?}");
}

#[test]
fn the_shared_memory_of_sqlite_is_not_compared() {
    let (place, repository) = with_repository();
    place.write("live/app.db", "a database");
    let path = place.write("live/app.db-shm", "one content");
    let lonely = place.write("live/lonely-shm", "one content");
    backup(&place, &repository, &[]);
    let rewrite = |path: &Path| {
        let date = fs::metadata(path)
            .expect("it is there")
            .modified()
            .expect("a date");
        fs::write(path, "two content").expect("space");
        let file = fs::File::options().write(true).open(path).expect("a file");
        file.set_modified(date).expect("a date");
    };
    rewrite(&path);
    let answer = check(&place, &repository, &[]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(answer.json()["restored"]["alone"], 1);
    rewrite(&lonely);
    let answer = check(&place, &repository, &[]);
    assert!(
        answer.has("differs", "problems"),
        "only next to its database: {answer:?}"
    );
}

#[test]
fn the_clock_of_another_machine_may_be_ahead() {
    let (place, repository) = with_repository();
    let ahead = jiff::Timestamp::now() + Duration::from_mins(2);
    let ahead = ahead.strftime("%Y-%m-%d %H:%M:%S").to_string();
    let live = place.path("live");
    let made = place
        .command("restic")
        .env("TZ", "UTC")
        .args([
            "--quiet",
            "--repo",
            &repository,
            "backup",
            "--host",
            "elsewhere",
            "--time",
            &ahead,
        ])
        .arg(&live)
        .status();
    assert!(made.expect("restic starts").success());
    place.write("live/docs/file3", "changed after the backup");
    place.write("live/docs/new", "made after the backup");
    let answer = check(&place, &repository, &["--live", "/"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(answer.json()["restored"]["changed"], 1);
}

#[test]
fn quiet_tells_every_new_gap_by_name_and_all_of_them_weekly() {
    let (place, repository) = with_repository();
    let quiet = || {
        let arguments = ["restic", &repository, "--quiet", "--max-size", "1M"];
        let answer = place.check(&arguments);
        assert_eq!(answer.code, Some(0), "{answer:?}");
        answer.text
    };
    backup(&place, &repository, &[]);
    assert!(quiet().contains("live/large"));
    assert_eq!(quiet(), "");
    place.write("live/dump-2026-12-25.sql", vec![b'x'; 2_000_000]);
    backup(&place, &repository, &[]);
    assert!(quiet().contains("dump-2026-12-25.sql"));
    fs::rename(
        place.path("live/dump-2026-12-25.sql"),
        place.path("live/dump-2026-12-26.sql"),
    )
    .expect("one disk");
    backup(&place, &repository, &[]);
    assert_eq!(quiet(), "", "the dump of the next day is no news");

    let state = if cfg!(target_os = "macos") {
        "home/Library/Application Support"
    } else {
        "home/.local/state"
    };
    let record = rusqlite::Connection::open(place.path(state).join("comesback/record.db"))
        .expect("a record");
    record
        .execute("UPDATE told SET time = time - 6 * 86400", [])
        .expect("it has the table");
    assert_eq!(quiet(), "");
    record
        .execute("UPDATE told SET time = time - 86400", [])
        .expect("it has the table");
    assert!(quiet().contains("live/large"), "a week has passed");
    assert_eq!(quiet(), "");
}

#[test]
fn quiet_tells_that_a_directory_vanished_everywhere() {
    let (place, repository) = with_repository();
    backup(&place, &repository, &[]);
    assert_told(&place, &repository, &[]);
    fs::remove_dir_all(place.path("live/docs")).expect("it is there");
    for number in 0..30 {
        place.write(&format!("live/other/{number}"), "x");
    }
    backup(&place, &repository, &[]);
    assert_told(&place, &repository, &["live/docs: 41 files before"]);
    assert_eq!(place.check(&["restic", &repository, "--quiet"]).text, "");
}

#[test]
fn one_file_that_keeps_failing_is_no_sign_of_small_runs() {
    let (place, repository) = with_repository();
    backup(&place, &repository, &[]);
    flip(
        &by_size(&Path::new(&repository).join("data"))[0].1,
        1_000_000,
    );
    for _ in 0..3 {
        let answer = check(&place, &repository, &[]);
        assert_eq!(answer.code, Some(1), "{answer:?}");
        assert_eq!(answer.json()["coverage"]["falls_behind"], false);
        assert!(!answer.has("falls_behind", "not_proven"));
    }
}
