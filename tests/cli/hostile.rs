//! What a backup program could say or do when somebody else decides what is in
//! the repository. The real programs refuse to store most of it, so a script
//! stands in for them.

use std::fs;

use crate::common::{Answer, Place, answer};

/// A restic that lists these lines and runs this script to restore.
fn restic(place: &Place, list: &str, restore: &str) {
    place.write("list", list);
    place.script(
        "restic",
        &format!(
            r#"#!/bin/sh
case "$*" in
  version) echo "restic 0.20.0" ;;
  *snapshots) echo '[{{"id":"0123456789","time":"'$(date -u +%Y-%m-%dT%H:%M:%SZ)'","hostname":"h","paths":["/a"]}}]' ;;
  *" ls "*) cat '{list}' ;;
  *" restore "*)
    echo "$*" > '{log}'
    while [ $# -gt 0 ]; do
      case "$1" in
        --target) target=$2 ;;
        --include-file) cp "$2" '{log}.include' ;;
      esac
      shift
    done
    cd "$target" || exit 9
    {restore} ;;
esac
"#,
            list = place.path("list").display(),
            log = place.path("log").display()
        ),
    );
}

fn check(place: &Place, arguments: &[&str]) -> Answer {
    let live = place.path("live");
    let arguments = [
        &[
            "restic",
            "/repository",
            "--json",
            "--live",
            live.to_str().expect("UTF-8"),
        ],
        arguments,
    ]
    .concat();
    answer(place.scripted(&arguments).output().expect("it starts"))
}

#[test]
fn paths_that_lead_outside_are_cut_and_never_asked_for() {
    let place = Place::new();
    let list = r#"{"path":"/a","type":"dir"}
{"path":"/a/good","type":"file","size":2}
{"path":"/a/../../../outside","type":"file","size":1}
{"path":"/a/link","type":"symlink"}
{"path":"/a/link/passwd","type":"file","size":1}
{"path":"/a/twice","type":"dir"}
{"path":"/a/twice","type":"symlink"}
{"path":"/a/twice/passwd","type":"file","size":1}
"#;
    restic(&place, list, "mkdir a; printf ok > a/good");
    let answer = check(&place, &["--everything"]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert_eq!(
        answer
            .remark("unsafe_path", "problems")
            .expect("they are named")["count"],
        4
    );
    assert_eq!(answer.json()["restored"]["files"], 1);
    assert_eq!(
        fs::read_to_string(place.path("log.include")).expect("a file"),
        "/a/good\n"
    );
}

#[test]
fn a_restore_that_goes_wrong_in_every_way_is_seen() {
    let place = Place::new();
    let list: String = ["short", "gone", "link", "pipe", "good", "empty"]
        .map(|name| {
            format!(
                "{{\"path\":\"/a/{name}\",\"type\":\"file\",\"size\":{}}}\n",
                if name == "empty" { 0 } else { 2 }
            )
        })
        .concat();
    let restore = "mkdir a; cd a; printf 1 > short; ln -s good link; mkfifo pipe; printf ok > good; chmod 0 good; : > empty";
    restic(&place, &list, restore);
    let answer = check(&place, &[]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    let paths = |kind: &str| answer.remark(kind, "problems").expect("it is found")["items"].clone();
    assert_eq!(
        paths("wrong_size"),
        serde_json::json!([{"name": "a/short", "detail": "1 B instead of 2 B"}])
    );
    let absent = ["\"a/gone\"", "\"a/link\"", "\"a/pipe\""];
    assert_eq!(
        paths("not_restored").as_array().expect("a list").len(),
        absent.len()
    );
    assert!(
        absent
            .iter()
            .all(|line| paths("not_restored").to_string().contains(line))
    );
    assert_eq!(answer.json()["restored"]["files"], 2);
    assert_eq!(answer.json()["restored"]["gone"], 2);
}

#[test]
fn an_error_without_a_name_puts_every_file_in_doubt() {
    let place = Place::new();
    let list = "{\"path\":\"/a/one\",\"type\":\"file\",\"size\":2}\n{\"path\":\"/a/two\",\"type\":\"file\",\"size\":2}\n";
    restic(
        &place,
        list,
        "mkdir a; printf ok > a/one; printf ok > a/two; echo \"$(printf 'bad \\033[31m') luck\" >&2; exit 1",
    );
    let answer = check(&place, &[]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    let error = answer
        .remark("restore_error", "problems")
        .expect("it is told")["message"]
        .clone();
    assert!(
        error
            .as_str()
            .expect("text")
            .contains("an error. restic says: bad  luck"),
        "{error}"
    );
    assert_eq!(
        answer
            .remark("doubtful", "not_proven")
            .expect("they are named")["count"],
        2
    );
    assert_eq!(answer.json()["restored"]["files"], 0);
}

#[test]
fn output_that_makes_no_sense_is_no_answer() {
    let place = Place::new();
    for (script, said) in [
        ("#!/bin/sh\necho surprise\n", "in an unknown way"),
        ("#!/bin/sh\nexit 7\n", "exit code 7"),
        ("#!/bin/sh\nkill -9 $$\n", "killed by signal 9"),
        ("#!/bin/sh\nhead -c 3000000 /dev/zero\n", "unknown way"),
    ] {
        place.script("restic", script);
        let answer = check(&place, &[]);
        assert_eq!(answer.code, Some(3), "{answer:?}");
        assert!(answer.text.contains(said), "{answer:?}");
    }
    place.script("restic", "#!/bin/sh\necho '[]'\n");
    let answer = check(&place, &[]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(answer.has("no_snapshot", "problems"));
}

#[test]
fn a_file_that_cannot_be_read_is_named() {
    let place = Place::new();
    let list = "{\"path\":\"/a\",\"type\":\"dir\"}\n{\"path\":\"/a/closed\",\"type\":\"file\",\"size\":2,\"mtime\":\"2020-01-01T00:00:00Z\"}\n";
    let live = place.write("live/a/closed", "ok");
    let date = std::time::UNIX_EPOCH + std::time::Duration::from_hours(438_288);
    fs::File::options()
        .write(true)
        .open(&live)
        .expect("a file")
        .set_modified(date)
        .expect("a date");
    fs::set_permissions(&live, std::os::unix::fs::PermissionsExt::from_mode(0o0))
        .expect("our own file");
    if fs::read(&live).is_ok() {
        // Root reads everything.
        return;
    }
    restic(&place, list, "mkdir a; printf ok > a/closed");
    let answer = check(&place, &[]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(
        answer
            .remark("live_unreadable", "not_proven")
            .expect("it is named")["count"],
        1
    );
    assert_eq!(answer.json()["restored"]["alone"], 1);
}

#[test]
fn long_lists_are_cut_in_text_and_counted() {
    let place = Place::new();
    let list = std::array::from_fn::<_, 12, _>(|number| {
        format!("{{\"path\":\"/a/{number}\",\"type\":\"file\",\"size\":2}}\n")
    })
    .concat();
    restic(&place, &list, "true");
    let run = |more: &[&str]| {
        let live = place.path("live");
        let arguments = [
            &[
                "restic",
                "/repository",
                "--live",
                live.to_str().expect("UTF-8"),
            ],
            more,
        ]
        .concat();
        answer(place.scripted(&arguments).output().expect("it starts")).text
    };
    let text = run(&[]);
    assert!(
        text.contains("files that did not come back: 12") && text.contains("and 7 more"),
        "{text}"
    );
    let text = run(&["--verbose", "--color", "always"]);
    assert!(
        text.contains("a/11") && !text.contains("more") && text.starts_with("\u{1b}[1;31mFAILED"),
        "{text}"
    );
}

#[test]
fn sizes_that_no_disk_holds_are_not_restored() {
    let place = Place::new();
    let entry = |name: &str| {
        format!(
            "{{\"path\":\"/a/{name}\",\"type\":\"file\",\"size\":{}}}\n",
            u64::MAX
        )
    };
    restic(&place, &[entry("one"), entry("two")].concat(), "true");
    for arguments in [
        &["--everything"][..],
        &["--max-size", "16777215T", "--also", "a"],
    ] {
        let answer = check(&place, arguments);
        assert_eq!(answer.code, Some(3), "{answer:?}");
        let message = answer.remark("stopped", "problems").expect("it is told")["message"].clone();
        assert!(
            message.as_str().expect("text").contains("not enough space"),
            "{message}"
        );
        assert!(!place.path("log").exists(), "the restore did not start");
    }
    assert!(place.is_clean());
}

#[test]
fn names_that_restic_cannot_tell_apart_are_no_problem_and_not_proven() {
    let place = Place::new();
    let entry = |name: &str| format!("{{\"path\":\"/a/{name}\",\"type\":\"file\",\"size\":2}}\n");
    // A byte that is not UTF-8 comes as this character.
    let list = [entry("odd\u{fffd}"), entry("odd\u{fffd}"), entry("good")].concat();
    restic(&place, &list, "mkdir a; printf ok > a/good");
    for _ in 0..2 {
        let answer = check(&place, &[]);
        assert_eq!(answer.code, Some(0), "{answer:?}");
        let unclear = answer
            .remark("unclear_names", "not_proven")
            .expect("they are named");
        assert_eq!(unclear["count"], 2);
        let report = answer.json();
        assert_eq!(
            (&report["snapshot"]["files"], &report["coverage"]["files"]),
            (&3.into(), &1.into())
        );
    }
}

#[test]
fn every_byte_that_is_not_utf_8_is_one_character() {
    let place = Place::new();
    let (first, second) = (b"\xe2".as_slice(), b"\x82".as_slice());
    let name = std::ffi::OsString::from(
        <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(&[first, second].concat()),
    );
    if fs::write(place.path("live").join(&name), "x").is_err() {
        // macOS refuses such a name.
        return;
    }
    let repository = place.path("repository").to_str().expect("UTF-8").to_owned();
    let live = place.path("live").to_str().expect("UTF-8").to_owned();
    place.tool("restic", &["init", "--quiet", "--repo", &repository]);
    place.tool(
        "restic",
        &["--quiet", "--repo", &repository, "backup", &live],
    );
    let answer = place.check_json(&["restic", &repository]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(answer.json()["restored"]["equal"], 1);
}
