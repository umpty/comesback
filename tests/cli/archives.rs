use std::fs;
use std::path::PathBuf;
use std::process::Command;

use tar::EntryType as Type;

use crate::common::{Answer, Fingerprint, Place, flip};

fn filled() -> Place {
    let place = Place::new();
    place.fill();
    fs::hard_link(
        place.path("live/docs/file7"),
        place.path("live/docs/file7-again"),
    )
    .expect("one disk");
    place
}

fn tar(place: &Place, name: &str, options: &[&str]) -> PathBuf {
    let archive = place.path(name);
    fs::create_dir_all(archive.parent().expect("a parent")).expect("a new directory");
    let live = place.path("live");
    let status = Command::new("tar")
        .env("COPYFILE_DISABLE", "1")
        .arg("-cf")
        .arg(&archive)
        .args(options)
        .arg("-C")
        .arg(&live)
        .arg(".")
        .status()
        .expect("tar is there");
    assert!(status.success());
    archive
}

fn check(place: &Place, tool: &str, repository: &str, more: &[&str]) -> Answer {
    let live = place.path("live");
    let arguments = [
        &[tool, repository, "--live", live.to_str().expect("UTF-8")],
        more,
    ]
    .concat();
    place.check_json(&arguments)
}

fn text(path: &std::path::Path) -> &str {
    path.to_str().expect("UTF-8")
}

#[test]
fn restores_from_archives_of_every_compression() {
    let place = filled();
    for (name, option) in [
        ("a.tar", None),
        ("a.tgz", Some("-z")),
        ("a.tar.xz", Some("-J")),
        ("a.tar.bz2", Some("-j")),
    ] {
        let archive = tar(&place, name, option.as_slice());
        let before = Fingerprint::of(&archive);
        for more in [&["--everything"][..], &["--max-files", "1000"]] {
            let answer = check(&place, "tar", text(&archive), more);
            assert_eq!(answer.code, Some(0), "{answer:?}");
            assert_eq!(answer.json()["restored"]["equal"], 50, "{answer:?}");
        }
        before.assert_unchanged();
    }
    assert!(place.is_clean());
}

#[test]
fn an_archive_that_was_cut_off_fails() {
    let place = filled();
    for (name, option) in [("a.tar", None), ("a.tgz", Some("-z"))] {
        let archive = tar(&place, name, option.as_slice());
        let content = fs::read(&archive).expect("a file");
        for part in [content.len() / 2, content.len() - 10_000] {
            fs::write(&archive, &content[..part]).expect("space");
            let answer = check(&place, "tar", text(&archive), &[]);
            assert_eq!(answer.code, Some(1), "{answer:?}");
            assert!(answer.has("unreadable_list", "problems"));
        }
        fs::write(&archive, "").expect("space");
        assert_eq!(check(&place, "tar", text(&archive), &[]).code, Some(1));
    }
}

#[test]
fn a_flipped_byte_shows_in_the_live_file_or_the_checksum() {
    let place = filled();
    let archive = tar(&place, "a.tar", &[]);
    let content = fs::read(&archive).expect("a file");
    let large = fs::read(place.path("live/large")).expect("a file");
    let start = content
        .windows(64)
        .position(|part| *part == large[..64])
        .expect("it is in there");
    flip(&archive, start as u64 + 1_000_000);
    let answer = check(&place, "tar", text(&archive), &[]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(answer.has("differs", "problems"));
    // Without the live files nothing can tell, and the answer says so.
    let answer = place.check_json(&["tar", text(&archive)]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(
        answer
            .remark("no_checksums", "not_proven")
            .expect("it is named")["count"],
        50
    );
    let compressed = tar(&place, "a.tgz", &["-z"]);
    let middle = compressed.metadata().expect("a file").len() / 2;
    flip(&compressed, middle);
    let answer = place.check_json(&["tar", text(&compressed)]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
}

#[test]
fn takes_the_newest_file_that_matches() {
    let place = filled();
    tar(&place, "backups/home-1.tar", &[]);
    let newest = tar(&place, "backups/home-2.tar", &[]);
    let old = std::time::SystemTime::now() - std::time::Duration::from_hours(100);
    let first = fs::File::options()
        .write(true)
        .open(place.path("backups/home-1.tar"))
        .expect("a file");
    first.set_modified(old).expect("a date");
    fs::write(place.path("backups/home-3.tar.part"), "").expect("space");
    let pattern = place.path("backups/home-*.tar");
    let answer = check(&place, "tar", text(&pattern), &[]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(answer.json()["snapshot"]["label"], "home-2.tar");
    place.write("live/more/file", "x");
    let since = fs::File::options()
        .write(true)
        .open(&newest)
        .expect("a file");
    since
        .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(2))
        .expect("a date");
    let answer = check(&place, "tar", text(&pattern), &[]);
    assert!(answer.has("not_in_snapshot", "problems"), "{answer:?}");
    fs::remove_file(newest).expect("a file");
    let answer = check(&place, "tar", text(&pattern), &[]);
    assert!(answer.has("too_old", "problems"), "{answer:?}");
    let answer = check(&place, "tar", text(&place.path("backups/none-*")), &[]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert_eq!(place.check(&["tar"]).code, Some(3));
}

/// An archive that no backup program makes, but anybody can.
fn hostile(outside: &str) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    let mut add = |name: &str, kind: Type, link: &str, content: &[u8]| {
        let mut header = tar::Header::new_ustar();
        header.set_entry_type(kind);
        header.set_mode(0o4755);
        header.set_size(content.len() as u64);
        let bytes = header.as_mut_bytes();
        bytes[..name.len()].copy_from_slice(name.as_bytes());
        bytes[157..157 + link.len()].copy_from_slice(link.as_bytes());
        header.set_cksum();
        builder.append(&header, content).expect("memory");
    };
    add("../outside/dots", Type::Regular, "", b"x");
    add("a/../../outside/inner", Type::Regular, "", b"x");
    add(&format!("{outside}/absolute"), Type::Regular, "", b"x");
    add("link", Type::Symlink, outside, b"");
    add("link/through", Type::Regular, "", b"x");
    add("hard", Type::Link, &format!("{outside}/kept"), b"");
    add("dots", Type::Link, "../outside/kept", b"");
    add("late", Type::Symlink, outside, b"");
    add("late", Type::Directory, "", b"");
    add("late/file", Type::Regular, "", b"x");
    add("null", Type::Char, "", b"");
    add("pipe", Type::Fifo, "", b"");
    add("suid", Type::Regular, "", b"x");
    add("new\nline\x1b[31m", Type::Regular, "", b"x");
    builder.into_inner().expect("memory")
}

#[test]
fn a_hostile_archive_reaches_nothing_outside() {
    let place = Place::new();
    let kept = place.write("outside/kept", "as it was");
    let outside = kept.parent().expect("a parent");
    let archive = place.write("hostile.tar", hostile(text(outside)));
    let before = Fingerprint::of(outside);
    let answers =
        [&["--everything"][..], &[]].map(|more| check(&place, "tar", text(&archive), more));
    before.assert_unchanged();
    for answer in answers {
        assert_eq!(answer.code, Some(1), "{answer:?}");
        let refused = answer
            .remark("unsafe_path", "problems")
            .expect("they are named");
        assert_eq!(refused["count"], 3, "{refused}");
        assert_eq!(answer.json()["restored"]["files"], 4, "{answer:?}");
        assert!(!answer.has("not_restored", "problems"));
    }
    assert!(place.is_clean());
    let text = place.check(&["tar", text(&archive), "--verbose"]).text;
    assert!(!text.contains('\u{1b}'), "{text}");
}

#[test]
fn a_mirror_is_compared_with_the_live_files() {
    let place = filled();
    let status = Command::new("cp")
        .arg("-Rp")
        .arg(place.path("live"))
        .arg(place.path("mirror"))
        .status();
    assert!(status.expect("cp is there").success());
    let mirror = place.path("mirror");
    let before = Fingerprint::of(&mirror);
    let answer = check(&place, "directory", text(&mirror), &["--everything"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(answer.json()["restored"]["equal"], 50, "{answer:?}");
    before.assert_unchanged();

    let damaged = mirror.join("large");
    let date = damaged
        .metadata()
        .expect("a file")
        .modified()
        .expect("a date");
    flip(&damaged, 5);
    fs::File::options()
        .write(true)
        .open(&damaged)
        .expect("a file")
        .set_modified(date)
        .expect("a date");
    fs::remove_dir_all(mirror.join("odd")).expect("it is there");
    let answer = check(&place, "directory", text(&mirror), &[]);
    assert_eq!(answer.json()["coverage"]["files"], 42);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(
        answer.has("differs", "problems") && answer.has("not_in_snapshot", "problems"),
        "{answer:?}"
    );
    let answer = place.check(&["directory", text(&place.path("live/large"))]);
    assert_eq!(answer.code, Some(3), "{answer:?}");
}

#[test]
fn a_sparse_file_that_is_not_unpacked_counts_as_a_file() {
    let place = Place::new();
    let mut builder = tar::Builder::new(Vec::new());
    let mut add = |name: &str, content: &[u8]| {
        let mut header = tar::Header::new_ustar();
        header.set_size(content.len() as u64);
        header.set_cksum();
        builder
            .append_data(&mut header, name, content)
            .expect("memory");
    };
    add("one", b"x");
    let facts = [
        ("GNU.sparse.major", "1"),
        ("GNU.sparse.minor", "0"),
        ("GNU.sparse.name", "disk"),
        ("GNU.sparse.realsize", "99"),
    ];
    let facts = facts.map(|(key, value)| (key, value.as_bytes()));
    builder.append_pax_extensions(facts).expect("memory");
    let mut header = tar::Header::new_ustar();
    header.set_size(512);
    header.set_cksum();
    builder
        .append_data(&mut header, "GNUSparseFile.0/disk", &[0; 512][..])
        .expect("memory");
    let archive = place.write("a.tar", builder.into_inner().expect("memory"));
    let answer = place.check_json(&["tar", text(&archive)]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    let report = answer.json();
    assert_eq!(
        (&report["snapshot"]["files"], &report["snapshot"]["bytes"]),
        (&2.into(), &100.into())
    );
    assert_eq!(report["coverage"]["files"], 1);
    assert_eq!(
        answer.remark("sparse", "not_proven").expect("it is named")["items"][0]["name"],
        "disk"
    );
    assert!(!answer.has("not_files", "not_proven"));
}
