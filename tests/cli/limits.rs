use crate::common::Place;

fn backed_up() -> (Place, String) {
    let place = Place::new();
    place.fill();
    let repository = place.path("repository").to_str().expect("UTF-8").to_owned();
    let live = place.path("live").to_str().expect("UTF-8").to_owned();
    place.tool("restic", &["init", "--quiet", "--repo", &repository]);
    place.tool(
        "restic",
        &["--quiet", "--repo", &repository, "backup", &live],
    );
    (place, repository)
}

#[test]
fn names_files_that_no_sample_can_hold() {
    let (place, repository) = backed_up();
    let answer = place.check_json(&["restic", &repository, "--max-size", "1M"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    let large = answer
        .remark("too_large", "not_proven")
        .expect("it is named");
    assert_eq!(large["count"], 1);
    assert_eq!(
        answer.json()["full_restore"]["measured"],
        serde_json::Value::Null
    );
}

#[test]
fn a_run_that_restores_nothing_does_not_pass() {
    let place = Place::new();
    place.write("live/large", "more than one byte");
    let repository = place.path("repository").to_str().expect("UTF-8").to_owned();
    place.tool("restic", &["init", "--quiet", "--repo", &repository]);
    place.tool(
        "restic",
        &[
            "--quiet",
            "--repo",
            &repository,
            "backup",
            place.path("live").to_str().expect("UTF-8"),
        ],
    );
    let answer = place.check_json(&["restic", &repository, "--max-size", "1"]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(answer.has("nothing_restored", "problems"));
}

#[test]
fn the_age_is_a_limit() {
    let (place, repository) = backed_up();
    std::thread::sleep(std::time::Duration::from_millis(2100));
    let answer = place.check_json(&["restic", &repository, "--max-age", "1s"]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(answer.has("too_old", "problems"));
}

#[test]
fn quiet_says_nothing_when_all_is_right() {
    let (place, repository) = backed_up();
    let answer = place.check(&["restic", &repository, "--quiet"]);
    assert_eq!(
        (answer.code, answer.text.as_str(), answer.errors.as_str()),
        (Some(0), "", "")
    );
    let answer = place.check(&["restic", &repository, "--quiet", "--only", "nothing"]);
    assert_eq!(answer.code, Some(1));
    assert!(answer.text.starts_with("FAILED"));
}

#[test]
fn says_when_a_place_or_a_program_is_missing() {
    let (place, repository) = backed_up();
    let answer = place.check(&["restic", &repository, "--temporary", "/nowhere"]);
    assert_eq!(answer.code, Some(3), "{answer:?}");
    assert!(answer.errors.contains("cannot restore into /nowhere"));
    let output = place
        .command(env!("CARGO_BIN_EXE_comesback"))
        .args(["check", "restic", &repository])
        .env("PATH", "/nowhere")
        .output()
        .expect("it starts");
    assert_eq!(output.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&output.stdout).contains("restic is not installed"));
}
