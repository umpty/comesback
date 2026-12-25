use std::fs;
use std::path::PathBuf;

use crate::common::{Fingerprint, Place, by_size, flip};

fn backed_up() -> (Place, PathBuf, String) {
    let place = Place::new();
    place.fill();
    let repository = place.path("repository");
    let name = repository.to_str().expect("UTF-8").to_owned();
    place.tool("restic", &["init", "--quiet", "--repo", &name]);
    backup(&place, &name, &[]);
    (place, repository, name)
}

fn backup(place: &Place, repository: &str, more: &[&str]) {
    let live = place.path("live");
    let live = live.to_str().expect("UTF-8");
    place.tool(
        "restic",
        &[&["--quiet", "--repo", repository, "backup", live], more].concat(),
    );
}

/// The pack that holds the directories, which is the smallest one.
fn tree_pack(repository: &std::path::Path) -> PathBuf {
    by_size(&repository.join("data")).pop().expect("a pack").1
}

#[test]
fn restores_everything_and_changes_nothing() {
    let (place, repository, name) = backed_up();
    let before = Fingerprint::of(&repository);
    let answer = place.check_json(&["restic", &name, "--everything"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    let report = answer.json();
    assert_eq!(report["restored"]["files"], 49);
    assert_eq!(report["restored"]["equal"], 49);
    assert_eq!(report["snapshot"]["files"], 49);
    assert_eq!(report["full_restore"]["measured"], true);
    assert_eq!(
        answer
            .remark("not_files", "not_proven")
            .expect("the link is named")["count"],
        1
    );
    before.assert_unchanged();
    assert!(place.is_clean());
}

#[test]
fn a_seed_picks_the_same_files_with_awkward_names() {
    let (place, repository, name) = backed_up();
    let before = Fingerprint::of(&repository);
    let arguments = [
        "restic",
        &name,
        "--max-files",
        "30",
        "--seed",
        "3",
        "--dry-run",
    ];
    let planned = place.check_json(&arguments).json();
    assert_eq!(planned["outcome"], "planned");
    let answer = place.check_json(&arguments[..6]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    let report = answer.json();
    assert_eq!(report["restored"]["equal"], 30);
    assert_eq!(report["restored"]["bytes"], planned["restored"]["bytes"]);
    assert_eq!(
        answer
            .remark("not_chosen", "not_proven")
            .expect("the rest is named")["count"],
        19
    );
    before.assert_unchanged();
}

#[test]
fn the_cache_of_this_machine_does_not_hide_a_lost_pack() {
    let (place, repository, name) = backed_up();
    fs::remove_file(tree_pack(&repository)).expect("a pack");
    let own = place.tool("restic", &["--repo", &name, "--no-lock", "ls", "latest"]);
    assert!(
        own.contains("file39"),
        "restic itself reads it from its cache"
    );
    let answer = place.check_json(&["restic", &name]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(answer.has("unreadable_list", "problems"));
}

#[test]
fn names_the_file_with_a_flipped_byte() {
    let (place, repository, name) = backed_up();
    flip(&by_size(&repository.join("data"))[0].1, 1_000_000);
    for limit in [&["--everything"][..], &["--max-files", "49"]] {
        let answer = place.check_json(&[&["restic", &name], limit].concat());
        assert_eq!(answer.code, Some(1), "{answer:?}");
        let damaged = answer.remark("damaged", "problems").expect("it is found");
        assert_eq!(damaged["count"], 1);
        assert!(
            damaged["items"][0]["name"]
                .as_str()
                .expect("a path")
                .ends_with("live/large")
        );
        assert_eq!(answer.json()["restored"]["equal"], 48);
    }
}

#[test]
fn damage_shows_when_the_live_file_is_gone_too() {
    let (place, repository, name) = backed_up();
    flip(&by_size(&repository.join("data"))[0].1, 1_000_000);
    fs::remove_file(place.path("live/large")).expect("a live file");
    let answer = place.check_json(&["restic", &name]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(answer.has("damaged", "problems"));
}

#[test]
fn a_wrong_or_missing_password_is_no_answer() {
    let (place, _, name) = backed_up();
    for password in ["wrong", ""] {
        let output = place
            .command(env!("CARGO_BIN_EXE_comesback"))
            .args(["check", "restic", &name])
            .env("RESTIC_PASSWORD", password)
            .output()
            .expect("it starts");
        assert_eq!(output.status.code(), Some(3));
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(
            text.starts_with("UNFINISHED") && text.contains("password"),
            "{text}"
        );
    }
    assert!(place.is_clean());
}

#[test]
fn uses_the_repository_of_the_environment() {
    let (place, _, name) = backed_up();
    let file = place.write("repository-file", format!("{name}\n"));
    for (variable, value) in [
        ("RESTIC_REPOSITORY", name.as_str()),
        ("RESTIC_REPOSITORY_FILE", file.to_str().expect("UTF-8")),
    ] {
        let output = place
            .command(env!("CARGO_BIN_EXE_comesback"))
            .args(["check", "restic"])
            .env(variable, value)
            .output()
            .expect("it starts");
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
    let answer = place.check(&["restic"]);
    assert_eq!(answer.code, Some(3));
    assert!(answer.errors.contains("RESTIC_REPOSITORY"), "{answer:?}");
}

#[test]
fn every_series_is_checked_unless_told_otherwise() {
    let (place, _, name) = backed_up();
    let other = place.write("other/file", "x");
    let other = other.to_str().expect("UTF-8");
    place.tool(
        "restic",
        &[
            "--quiet",
            "--repo",
            &name,
            "backup",
            "--time",
            "2020-01-01 00:00:00",
            other,
        ],
    );
    let answer = place.check(&["restic", &name]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(
        answer.text.contains("passed  restic") && answer.text.contains("FAILED  restic"),
        "{answer:?}"
    );
    assert!(
        answer.text.contains("--max-age allows 2 days"),
        "{answer:?}"
    );
    let answer = place.check_json(&["restic", &name, "--skip", "*other*"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(
        answer
            .remark("other_series", "not_proven")
            .expect("it is named")["count"],
        1
    );
    let answer = place.check(&["restic", &name, "--only", "nothing"]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    let answer = place.check_json(&["restic", &name, "--only", "*live", "--only", "web2:*"]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    let missing = answer.remark("no_series", "problems").expect("it is named");
    assert_eq!(missing["items"][0]["name"], "web2:*");
}

#[test]
fn a_series_that_disappears_is_missed() {
    let (place, _, name) = backed_up();
    let other = place.write("other/file", "x");
    let other = other.to_str().expect("UTF-8");
    place.tool(
        "restic",
        &[
            "--quiet", "--repo", &name, "backup", "--tag", "other", other,
        ],
    );
    assert_eq!(place.check(&["restic", &name]).code, Some(0));
    let snapshots = place.tool(
        "restic",
        &["--repo", &name, "snapshots", "--tag", "other", "--json"],
    );
    let snapshots: serde_json::Value = serde_json::from_str(&snapshots).expect("JSON");
    let id = snapshots[0]["id"].as_str().expect("an id").to_owned();
    place.tool("restic", &["--repo", &name, "forget", &id]);
    for _ in 0..2 {
        let answer = place.check_json(&["restic", &name]);
        assert_eq!(answer.code, Some(1), "{answer:?}");
        assert_eq!(
            answer
                .remark("series_gone", "problems")
                .expect("it is named")["count"],
            1
        );
    }
    assert_eq!(
        place
            .check(&["restic", &name, "--skip", "*/other/file"])
            .code,
        Some(0)
    );
}
