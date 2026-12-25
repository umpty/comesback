use std::fs;
use std::path::PathBuf;

use crate::common::{Fingerprint, Place, answer, by_size, flip};

/// The tests stay out of the keyring of whoever runs them.
const NO_KEYRING: &str = if cfg!(target_os = "macos") {
    "--no-use-keychain"
} else {
    "--no-use-keyring"
};

fn connected() -> (Place, PathBuf) {
    let place = Place::new();
    place.fill();
    let repository = place.path("repository");
    fs::create_dir(&repository).expect("a new directory");
    let name = repository.to_str().expect("UTF-8");
    let create = [
        "repository",
        "create",
        "filesystem",
        "--path",
        name,
        "--password",
        "of the test",
        NO_KEYRING,
    ];
    place.tool("kopia", &create);
    (place, repository)
}

/// Where Kopia keeps the connection of the user.
fn configuration(place: &Place) -> PathBuf {
    let directory = if cfg!(target_os = "macos") {
        "home/Library/Application Support/kopia"
    } else {
        "home/.config/kopia"
    };
    place.path(directory).join("repository.config")
}

fn snapshot(place: &Place, path: &str) {
    place.tool(
        "kopia",
        &[
            "snapshot",
            "create",
            place.path(path).to_str().expect("UTF-8"),
            NO_KEYRING,
            "--no-auto-maintenance",
        ],
    );
}

fn backed_up() -> (Place, PathBuf) {
    let (place, repository) = connected();
    snapshot(&place, "live");
    (place, repository)
}

#[test]
fn restores_everything_and_changes_nothing() {
    let (place, repository) = backed_up();
    let configuration = configuration(&place);
    let directories = [
        repository.as_path(),
        configuration.parent().expect("a parent"),
    ];
    let before = directories.map(Fingerprint::of);
    for arguments in [&["--everything"][..], &["--max-files", "1000"]] {
        let answer = place.check_json(&[&["kopia"], arguments].concat());
        assert_eq!(answer.code, Some(0), "{answer:?}");
        assert_eq!(answer.json()["restored"]["equal"], 49, "{answer:?}");
    }
    before.iter().for_each(Fingerprint::assert_unchanged);
    assert!(place.is_clean());
}

#[test]
fn the_cache_of_this_machine_does_not_hide_damage() {
    let (place, repository) = backed_up();
    let live = place.path("live");
    let own = place.tool(
        "kopia",
        &[
            "snapshot",
            "list",
            "--json",
            NO_KEYRING,
            live.to_str().expect("UTF-8"),
        ],
    );
    assert!(own.contains("rootEntry"));
    flip(&by_size(&repository.join("p"))[0].1, 1_500_000);
    let answer = place.check_json(&["kopia"]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    let damaged = answer.remark("damaged", "problems").expect("it is found");
    assert_eq!(damaged["count"], 1);
    assert!(
        damaged["paths"][0]
            .as_str()
            .expect("a path")
            .contains("live/large: kopia says")
    );
    let answer = place.check_json(&["kopia", "--everything"]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(answer.has("restore_error", "problems"));
    fs::remove_file(&by_size(&repository.join("p"))[0].1).expect("a pack");
    assert_eq!(place.check(&["kopia"]).code, Some(1));
}

#[test]
fn the_password_comes_from_where_kopia_has_it() {
    let (place, _) = backed_up();
    let configuration = configuration(&place);
    let password = configuration.with_extension("config.kopia-password");
    assert!(password.exists());
    let named = place.check(&["kopia", configuration.to_str().expect("UTF-8")]);
    assert_eq!(named.code, Some(0), "{named:?}");
    fs::remove_file(password).expect("it was there");
    let none = place.check(&["kopia"]);
    assert_eq!(none.code, Some(3), "{none:?}");
    assert!(none.text.contains("KOPIA_PASSWORD"), "{none:?}");
    for (password, code) in [("of the test", 0), ("wrong", 3)] {
        let output = place
            .command(env!("CARGO_BIN_EXE_comesback"))
            .args(["check", "kopia"])
            .env("KOPIA_PASSWORD", password)
            .output()
            .expect("it starts");
        let answer = answer(output);
        assert_eq!(answer.code, Some(code), "{answer:?}");
    }
}

#[test]
fn says_when_kopia_is_not_connected() {
    let place = Place::new();
    let answer = place.check(&["kopia"]);
    assert_eq!(answer.code, Some(3), "{answer:?}");
    assert!(answer.errors.contains("Connect kopia"), "{answer:?}");
    for content in ["nonsense", "[]"] {
        let file = place.write("configuration", content);
        let answer = place.check(&["kopia", file.to_str().expect("UTF-8")]);
        assert!(
            answer.errors.contains("is not a configuration of kopia"),
            "{answer:?}"
        );
    }
}

#[test]
fn a_single_file_is_a_snapshot_too() {
    let (place, _) = connected();
    snapshot(&place, "live/large");
    for arguments in [&["kopia"][..], &["kopia", "--everything"]] {
        let answer = place.check_json(arguments);
        assert_eq!(answer.code, Some(0), "{answer:?}");
        assert_eq!(answer.json()["restored"]["equal"], 1);
    }
}

#[test]
fn finds_an_ignored_directory() {
    let (place, _) = connected();
    place.write("live/.kopiaignore", "docs\n");
    snapshot(&place, "live");
    let answer = place.check_json(&["kopia"]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    let missing = answer
        .remark("not_in_snapshot", "problems")
        .expect("it is found");
    assert!(
        missing["paths"][0]
            .as_str()
            .expect("a path")
            .contains("live/docs  (41 files"),
        "{missing}"
    );
}
