use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use crate::common::{Fingerprint, Place, answer, by_size, flip, noise};

fn backed_up() -> (Place, PathBuf, String) {
    let place = Place::new();
    place.fill();
    fs::hard_link(
        place.path("live/docs/file7"),
        place.path("live/docs/file7-again"),
    )
    .expect("one disk");
    // macOS refuses such a name.
    let _ = fs::write(
        place
            .path("live/odd")
            .join(OsStr::from_bytes(b"latin\xff1")),
        "x",
    );
    let repository = place.path("repository");
    let name = repository.to_str().expect("UTF-8").to_owned();
    place.tool("borg", &["init", "--encryption", "repokey-blake2", &name]);
    create(&place, &name, "home-2026-12-24", &[]);
    (place, repository, name)
}

fn create(place: &Place, repository: &str, archive: &str, more: &[&str]) {
    let live = place.path("live");
    let archive = format!("{repository}::{archive}");
    place.tool(
        "borg",
        &[
            &["create"],
            more,
            &[&archive, live.to_str().expect("UTF-8")],
        ]
        .concat(),
    );
}

#[test]
fn restores_everything_and_changes_nothing() {
    let (place, repository, name) = backed_up();
    let files = fs::read_dir(place.path("live/odd"))
        .expect("it is there")
        .count()
        + 43;
    let before = Fingerprint::of(&repository);
    for arguments in [&["--everything"][..], &["--max-files", "1000"]] {
        let answer = place.check_json(&[&["borg", &name], arguments].concat());
        assert_eq!(answer.code, Some(0), "{answer:?}");
        assert_eq!(answer.json()["series"], "home-*");
        assert_eq!(answer.json()["restored"]["equal"], files, "{answer:?}");
    }
    before.assert_unchanged();
    assert!(place.is_clean());
}

#[test]
fn a_damaged_or_lost_index_is_not_repaired() {
    let (place, repository, name) = backed_up();
    let index = fs::read_dir(&repository)
        .expect("it is there")
        .map(|entry| entry.expect("an entry").path())
        .find(|path| {
            path.file_name()
                .is_some_and(|name| name.as_bytes().starts_with(b"index."))
        })
        .expect("an index");
    flip(&index, 200);
    for _ in 0..2 {
        let before = Fingerprint::of(&repository);
        let answer = place.check_json(&["borg", &name]);
        assert_eq!(answer.code, Some(0), "{answer:?}");
        before.assert_unchanged();
        let _ = fs::remove_file(&index);
    }
}

#[test]
fn what_borg_remembers_stays_as_it_is() {
    let (place, _, name) = backed_up();
    let known = place.path("home/.config/borg");
    let before = Fingerprint::of(&known);
    assert_eq!(place.check(&["borg", &name]).code, Some(0));
    before.assert_unchanged();
    create(&place, &name, "home-2026-12-25", &[]);
}

#[test]
fn names_the_damaged_file_and_restores_the_rest() {
    let place = Place::new();
    for number in 0..9_u8 {
        place.write(
            &format!("live/file{number}"),
            noise(3_000_000)
                .into_iter()
                .map(|byte| byte ^ (number * 28))
                .collect::<Vec<u8>>(),
        );
    }
    let repository = place.path("repository");
    let name = repository.to_str().expect("UTF-8").to_owned();
    place.tool("borg", &["init", "--encryption", "repokey", &name]);
    create(&place, &name, "files", &["--compression", "none"]);
    flip(&by_size(&repository.join("data"))[0].1, 14_000_000);
    for arguments in [&["--everything"][..], &["--max-files", "9"]] {
        let answer = place.check_json(&[&["borg", &name], arguments].concat());
        assert_eq!(answer.code, Some(1), "{answer:?}");
        assert_eq!(
            answer.remark("damaged", "problems").expect("it is found")["count"],
            1
        );
        assert_eq!(answer.json()["restored"]["equal"], 8);
        assert!(!answer.has("restore_error", "problems"));
    }
}

#[test]
fn a_lost_segment_fails() {
    let (place, repository, name) = backed_up();
    fs::remove_file(&by_size(&repository.join("data"))[0].1).expect("a segment");
    let answer = place.check_json(&["borg", &name]);
    assert_ne!(answer.code, Some(0), "{answer:?}");
}

#[test]
fn wrong_passwords_and_places_are_no_answer() {
    let (place, _, name) = backed_up();
    let output = place
        .command(env!("CARGO_BIN_EXE_comesback"))
        .args(["check", "borg", &name])
        .env("BORG_PASSPHRASE", "wrong")
        .output()
        .expect("it starts");
    let refused = answer(output);
    assert_eq!(refused.code, Some(3), "{refused:?}");
    assert!(
        refused.text.contains("assphrase") && refused.text.contains("incorrect"),
        "{refused:?}"
    );
    let output = place
        .command(env!("CARGO_BIN_EXE_comesback"))
        .args(["check", "borg", &name])
        .env_remove("BORG_PASSPHRASE")
        .output()
        .expect("it starts");
    assert_eq!(
        output.status.code(),
        Some(3),
        "it does not wait for a password"
    );
    for (repository, said) in [
        ("/nowhere", "not a Borg repository"),
        ("/a::b", "without an archive"),
    ] {
        let answer = place.check(&["borg", repository]);
        assert_eq!(answer.code, Some(3));
        assert!(format!("{answer:?}").contains(said), "{answer:?}");
    }
    assert!(place.check(&["borg"]).errors.contains("BORG_REPO"));
}

#[test]
fn every_kind_of_archive_name_is_its_own_series() {
    let (place, _, name) = backed_up();
    create(
        &place,
        &name,
        "etc-2020-01-01",
        &["--timestamp", "2020-01-01T00:00:00"],
    );
    create(
        &place,
        &name,
        "home-2020-01-01",
        &["--timestamp", "2020-01-01T00:00:00"],
    );
    let answer = place.check(&["borg", &name]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(
        answer.text.contains("  home-*\n") && answer.text.contains("  etc-*\n"),
        "{answer:?}"
    );
    let answer = place.check_json(&["borg", &name, "--only", "home-*"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(answer.json()["snapshot"]["id"], "home-2026-12-24");
}

#[test]
fn a_key_file_is_named() {
    let place = Place::new();
    place.write("live/file", "x");
    let name = place.path("repository").to_str().expect("UTF-8").to_owned();
    place.tool("borg", &["init", "--encryption", "keyfile", &name]);
    create(&place, &name, "files", &[]);
    let answer = place.check_json(&["borg", &name]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert!(answer.has("key_file", "not_proven"));
}

#[test]
fn finds_an_excluded_directory() {
    let (place, _, name) = backed_up();
    let excluded = place.path("live/docs");
    let excluded = excluded.to_str().expect("UTF-8");
    create(&place, &name, "part", &["--exclude", excluded]);
    let answer = place.check_json(&["borg", &name, "--only", "part"]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    let missing = answer
        .remark("not_in_snapshot", "problems")
        .expect("it is found");
    assert!(
        missing["items"][0]["name"]
            .as_str()
            .expect("a path")
            .starts_with(excluded)
    );
}

#[test]
fn paths_that_start_elsewhere_get_a_hint() {
    let (place, _, name) = backed_up();
    let archive = format!("{name}::relative");
    let made = place
        .command("borg")
        .args(["create", &archive, "docs", "large"])
        .current_dir(place.path("live"))
        .status();
    assert!(made.expect("borg starts").success());
    let arguments = ["borg", &name, "--only", "relative"];
    let answer = place.check_json(&arguments);
    let hint = answer
        .remark("not_compared", "not_proven")
        .expect("it is told")["message"]
        .clone();
    assert!(
        hint.as_str().expect("text").contains("--live"),
        "{answer:?}"
    );
    let live = place.path("live");
    let live = ["--live", live.to_str().expect("UTF-8")];
    let answer = place.check_json(&[&arguments[..], &live].concat());
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(answer.json()["restored"]["gone"], 0);
}

#[test]
fn names_that_borg_cannot_tell_apart_are_no_problem() {
    let (place, _, name) = backed_up();
    let odd = place.path("live/odd");
    if [b"same\xe1", b"same\xe9"]
        .iter()
        .any(|name| fs::write(odd.join(OsStr::from_bytes(*name)), "x").is_err())
    {
        // macOS refuses such a name.
        return;
    }
    create(&place, &name, "names", &[]);
    let answer = place.check_json(&["borg", &name, "--only", "names"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(
        answer
            .remark("unclear_names", "not_proven")
            .expect("they are named")["count"],
        2
    );
}
