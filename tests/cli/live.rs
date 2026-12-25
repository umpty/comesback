use std::fs;
use std::os::unix::fs::MetadataExt;
use std::time::{Duration, SystemTime};

use crate::common::{Answer, Place};

/// A repository of the live files, made with these options of restic.
fn backed_up(place: &Place, options: &[&str]) -> String {
    let repository = place.path("repository").to_str().expect("UTF-8").to_owned();
    let live = place.path("live").to_str().expect("UTF-8").to_owned();
    place.tool("restic", &["init", "--quiet", "--repo", &repository]);
    place.tool(
        "restic",
        &[
            &["--quiet", "--repo", &repository, "backup", &live],
            options,
        ]
        .concat(),
    );
    repository
}

fn check(place: &Place, repository: &str, options: &[&str]) -> Answer {
    place.check_json(&[&["restic", repository], options].concat())
}

#[test]
fn finds_an_excluded_directory() {
    let place = Place::new();
    place.fill();
    place.write("live/mail/one", "x");
    place.write("live/mail/deep/two", "xy");
    let live = place.path("live").to_str().expect("UTF-8").to_owned();
    let repository = backed_up(&place, &["--exclude", &format!("{live}/mail")]);
    let answer = check(&place, &repository, &[]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    let missing = answer
        .remark("not_in_snapshot", "problems")
        .expect("it is found");
    assert_eq!(
        missing["items"],
        serde_json::json!([{"name": format!("{live}/mail"), "detail": "2 files, 3 B"}])
    );
    let answer = check(
        &place,
        &repository,
        &["--expect-missing", &format!("{live}/mail")],
    );
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(
        answer
            .remark("expected", "not_proven")
            .expect("it is counted")["count"],
        2
    );
}

#[test]
fn finds_a_disk_that_was_not_mounted() {
    let place = Place::new();
    place.write("live/docs/file", "x");
    fs::create_dir(place.path("live/photos")).expect("a new directory");
    place.write("photos/a", "1");
    place.write("photos/b", "2");
    let repository = backed_up(&place, &[]);
    fs::remove_dir(place.path("live/photos")).expect("it is empty");
    fs::rename(place.path("photos"), place.path("live/photos")).expect("one disk");
    // Files on a disk that is mounted later keep all their dates. A rename
    // shows in the date of the directory only.
    let answer = check(&place, &repository, &[]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    let missing = answer
        .remark("not_in_snapshot", "problems")
        .expect("it is found");
    assert!(
        missing["items"][0]["name"]
            .as_str()
            .expect("a path")
            .ends_with("live/photos")
    );
}

#[test]
fn a_backup_of_nothing_fails() {
    let place = Place::new();
    let repository = backed_up(&place, &[]);
    let answer = check(&place, &repository, &[]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(answer.has("no_files", "problems"));
}

#[test]
fn an_empty_path_next_to_a_full_one_fails() {
    let place = Place::new();
    place.write("live/file", "x");
    fs::create_dir(place.path("empty")).expect("a new directory");
    let repository = backed_up(&place, &[place.path("empty").to_str().expect("UTF-8")]);
    let answer = check(&place, &repository, &[]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert_eq!(
        answer
            .remark("empty_path", "problems")
            .expect("it is found")["count"],
        1
    );
}

#[test]
fn changes_since_the_snapshot_are_no_problem() {
    let place = Place::new();
    place.fill();
    let repository = backed_up(&place, &[]);
    place.write("live/docs/file3", "changed");
    place.write("live/docs/new", "new");
    fs::remove_file(place.path("live/docs/file4")).expect("a live file");
    fs::rename(
        place.path("live/docs/file5"),
        place.path("live/docs/file5.old"),
    )
    .expect("one directory");
    let answer = check(&place, &repository, &[]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    let report = answer.json();
    assert_eq!(report["restored"]["changed"], 1);
    assert_eq!(report["restored"]["gone"], 2);
    assert_eq!(report["restored"]["equal"], 46);
    assert_eq!(
        answer.remark("moved", "not_proven").expect("it is named")["count"],
        1
    );
    assert!(answer.has("new", "not_proven"));
}

#[test]
fn a_change_without_a_trace_is_a_problem() {
    let place = Place::new();
    place.fill();
    let repository = backed_up(&place, &[]);
    let path = place.path("live/large");
    let modified = fs::metadata(&path)
        .expect("it is there")
        .modified()
        .expect("a date");
    let mut content = fs::read(&path).expect("a file");
    content[2_000_000] ^= 1;
    fs::write(&path, content).expect("space");
    fs::File::options()
        .write(true)
        .open(&path)
        .expect("a file")
        .set_modified(modified)
        .expect("a date");
    let answer = check(&place, &repository, &[]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    let differs = answer.remark("differs", "problems").expect("it is found");
    assert!(
        differs["items"][0]["name"]
            .as_str()
            .expect("a path")
            .ends_with("live/large")
    );
}

#[test]
fn says_when_nothing_was_compared() {
    let place = Place::new();
    place.fill();
    let repository = backed_up(&place, &["--host", "elsewhere"]);
    let answer = check(&place, &repository, &[]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    let message = answer
        .remark("not_compared", "not_proven")
        .expect("it is named")["message"]
        .clone();
    assert!(message.as_str().expect("text").contains("elsewhere"));
    assert_eq!(answer.json()["restored"]["alone"], 49);
    let answer = check(&place, &repository, &["--live", "/"]);
    assert_eq!(answer.json()["restored"]["equal"], 49);
    let answer = check(&place, &repository, &["--no-live"]);
    assert!(answer.has("not_compared", "not_proven"));
}

#[test]
fn marked_caches_are_named_and_no_problem() {
    let place = Place::new();
    place.write("live/file", "x");
    place.write(
        "live/cache/CACHEDIR.TAG",
        "Signature: 8a477f597d28d172789f06886806bc55\n",
    );
    place.write("live/cache/data", "x");
    let live = place.path("live/cache").to_str().expect("UTF-8").to_owned();
    let repository = backed_up(&place, &["--exclude", &live]);
    let answer = check(&place, &repository, &[]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(
        answer.remark("caches", "not_proven").expect("it is named")["count"],
        1
    );
}

#[test]
fn reading_leaves_the_live_files_as_they_are() {
    let place = Place::new();
    place.fill();
    let repository = backed_up(&place, &[]);
    let path = place.path("live/large");
    let before = fs::metadata(&path).expect("it is there");
    check(&place, &repository, &["--everything"]);
    let after = fs::metadata(&path).expect("it is there");
    assert_eq!(
        (before.mtime_nsec(), before.ctime_nsec()),
        (after.mtime_nsec(), after.ctime_nsec())
    );
    assert!(
        SystemTime::now()
            .duration_since(after.modified().expect("a date"))
            .expect("the past")
            < Duration::from_secs(600)
    );
}

#[test]
fn a_path_that_is_not_here_now_is_named() {
    let place = Place::new();
    place.fill();
    let repository = backed_up(&place, &[]);
    fs::rename(place.path("live"), place.path("elsewhere")).expect("one disk");
    let answer = check(&place, &repository, &[]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(
        answer.remark("absent", "not_proven").expect("it is named")["count"],
        1
    );
    assert!(answer.has("not_compared", "not_proven"));
    let answer = place.check(&["restic", &repository, "--live", "/nowhere"]);
    assert_eq!(answer.code, Some(3), "{answer:?}");
    assert!(
        answer.errors.contains("/nowhere is not a directory"),
        "{answer:?}"
    );
}

#[test]
fn names_can_be_pasted_after_the_option() {
    let place = Place::new();
    place.write("live/file", "x");
    let odd = place.write("live/it's *odd*/one", "x");
    let live = place.path("live").to_str().expect("UTF-8").to_owned();
    let repository = backed_up(&place, &["--exclude", &format!("{live}/it*")]);
    let text = place.check(&["restic", &repository]).text;
    let found = text
        .lines()
        .find(|line| line.contains("odd"))
        .expect("it is named")
        .trim();
    let pattern = found.split_once("': ").expect("a detail").0.to_owned() + "'";
    let pasted = format!("printf %s {pattern}");
    let output = std::process::Command::new("sh")
        .args(["-c", &pasted])
        .output()
        .expect("a shell");
    let pattern = String::from_utf8(output.stdout).expect("UTF-8");
    let answer = check(&place, &repository, &["--expect-missing", &pattern]);
    assert_eq!(answer.code, Some(0), "{odd:?} {pattern} {answer:?}");
}

#[test]
fn a_mirror_that_skipped_files_does_not_pass() {
    let place = Place::new();
    place.fill();
    let copy = std::process::Command::new("cp")
        .arg("-Rp")
        .arg(place.path("live"))
        .arg(place.path("mirror"))
        .status();
    assert!(copy.expect("cp is there").success());
    std::thread::sleep(Duration::from_millis(2100));
    place.write("live/docs/file3", "another size");
    place.write("live/docs/file4", vec![b'x'; 4 * 97]);
    std::thread::sleep(Duration::from_millis(2100));
    // The next copy takes a new file and leaves out what changed.
    place.write("live/docs/new", "new");
    fs::copy(place.path("live/docs/new"), place.path("mirror/docs/new")).expect("a copy");
    let (mirror, live) = (place.path("mirror"), place.path("live"));
    let arguments = [
        "directory",
        mirror.to_str().expect("UTF-8"),
        "--live",
        live.to_str().expect("UTF-8"),
    ];
    let answer = place.check_json(&arguments);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert_eq!(
        answer.remark("stale", "problems").expect("they are found")["count"],
        2
    );
    assert_eq!(answer.json()["restored"]["changed"], 0);
}

#[test]
fn a_backup_of_a_stale_tree_does_not_pass() {
    let place = Place::new();
    let stale = place.write("stale/files/one", "old");
    // The live files are the same paths below another directory.
    let stale = stale.to_str().expect("UTF-8").to_owned();
    let live = place.write(&format!("root{stale}"), "new content");
    std::thread::sleep(Duration::from_millis(2100));
    let repository = place.path("repository").to_str().expect("UTF-8").to_owned();
    let tree = place.path("stale").to_str().expect("UTF-8").to_owned();
    place.tool("restic", &["init", "--quiet", "--repo", &repository]);
    place.tool(
        "restic",
        &["--quiet", "--repo", &repository, "backup", &tree],
    );
    let root = place.path("root").to_str().expect("UTF-8").to_owned();
    let answer = check(&place, &repository, &["--live", &root]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert_eq!(
        answer.remark("stale", "problems").expect("it is found")["count"],
        1
    );
    // A directory that took another name since is no evidence.
    let files = live.parent().expect("a parent");
    fs::rename(files, place.path("elsewhere")).expect("one disk");
    fs::rename(place.path("elsewhere"), files).expect("one disk");
    let answer = check(&place, &repository, &["--live", &root]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(answer.json()["restored"]["changed"], 1);
}

#[test]
fn the_pattern_for_a_name_that_cannot_be_written_works() {
    use std::os::unix::ffi::OsStrExt;
    let place = Place::new();
    place.write("live/file", "x");
    place.write("live/new\nline/one", "x");
    let odd = std::ffi::OsStr::from_bytes(b"odd\xe9\x80");
    let is_odd = fs::write(place.path("live").join(odd), "x").is_ok();
    let live = place.path("live").to_str().expect("UTF-8").to_owned();
    let options = [
        "--exclude",
        &format!("{live}/odd*"),
        "--exclude",
        &format!("{live}/new*"),
    ];
    let repository = backed_up(&place, &options);
    let answer = check(&place, &repository, &[]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    let missing = answer
        .remark("not_in_snapshot", "problems")
        .expect("they are found");
    let items = missing["items"].as_array().expect("a list");
    assert_eq!(items.len(), if is_odd { 2 } else { 1 });
    let mut options = Vec::new();
    for item in items {
        options.extend([
            "--expect-missing",
            item["pattern"].as_str().expect("a pattern"),
        ]);
    }
    let answer = check(&place, &repository, &options);
    assert_eq!(answer.code, Some(0), "{answer:?}");
}
