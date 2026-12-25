use std::fs;
use std::process::{Command, Stdio};

use crate::common::{Answer, Place, answer};

/// A mirror is the simplest backup, and the demands are the same for all.
fn backed_up(fill: impl FnOnce(&Place)) -> Place {
    let place = Place::new();
    fill(&place);
    let status = Command::new("cp")
        .arg("-Rp")
        .arg(place.path("live"))
        .arg(place.path("mirror"))
        .status();
    assert!(status.expect("cp is there").success());
    place
}

fn check(place: &Place, more: &[&str]) -> Answer {
    let (mirror, live) = (place.path("mirror"), place.path("live"));
    let paths = [
        mirror.to_str().expect("UTF-8"),
        "--live",
        live.to_str().expect("UTF-8"),
    ];
    place.check_json(&[&["directory"], &paths[..], more].concat())
}

fn message(answer: &Answer, kind: &str, list: &str) -> String {
    let found = answer
        .remark(kind, list)
        .unwrap_or_else(|| panic!("no {kind} in {list}: {answer:?}"));
    found["message"].as_str().expect("text").to_owned()
}

#[test]
fn a_required_file_has_to_be_there_and_recent() {
    let place = backed_up(|place| {
        place.write("live/dumps/1.sql", "one");
        place.write("live/dumps/empty", "");
        let old = place.write("live/dumps/old.txt", "old");
        let date = std::time::SystemTime::now() - std::time::Duration::from_hours(80);
        fs::File::options()
            .write(true)
            .open(old)
            .expect("a file")
            .set_modified(date)
            .expect("a date");
    });
    let answer = check(
        &place,
        &[
            "--max-files",
            "1",
            "--seed",
            "1",
            "--require",
            "/dumps/*.sql,max-age=1d,min-size=2",
        ],
    );
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(
        message(&answer, "required", "met"),
        "dumps/1.sql is there, 3 B"
    );
    for (demand, said) in [
        ("dumps/none", "no file in the snapshot is called dumps/none"),
        ("dumps/empty", "dumps/empty has 0 B, and needs 1 B"),
        ("dumps/1.sql,min-size=1K", "needs 1.0 KiB"),
        (
            "dumps/old.txt,max-age=2d",
            "is 3 days old, and 2 days is allowed",
        ),
    ] {
        let answer = check(&place, &["--require", demand]);
        assert_eq!(answer.code, Some(1), "{answer:?}");
        assert!(
            message(&answer, "required", "problems").contains(said),
            "{answer:?}"
        );
    }
}

#[test]
fn a_file_from_the_future_has_no_age() {
    let place = backed_up(|place| {
        let path = place.write("live/dump.sql", "x");
        let date = std::time::SystemTime::now() + std::time::Duration::from_hours(48);
        let file = fs::File::options().write(true).open(path).expect("a file");
        file.set_modified(date).expect("a date");
    });
    let answer = check(&place, &["--require", "dump.sql"]);
    assert_eq!(answer.code, Some(0), "{answer:?}");
    let answer = check(&place, &["--require", "dump.sql,max-age=1d"]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(message(&answer, "required", "problems").contains("in the future"));
}

#[test]
fn a_command_runs_among_the_restored_files() {
    let place = backed_up(Place::fill);
    let sample = ["--max-files", "1", "--seed", "1"];
    let answer = check(
        &place,
        &[
            &sample[..],
            &["--also", "docs", "--run", "test $(ls docs | wc -l) -eq 41"],
        ]
        .concat(),
    );
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert!(message(&answer, "run", "met").contains("succeeded"));
    let command = "test \"$COMESBACK_RESTORED\" = \"$PWD\"; echo no luck >&2; exit 4";
    let answer = check(&place, &["--run", command]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(message(&answer, "run", "problems").ends_with("it ended with exit code 4: no luck"));
    let answer = check(&place, &["--also", "nothing/like/it"]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(place.is_clean());
}

#[test]
fn a_sqlite_database_has_to_open() {
    let place = backed_up(|place| {
        let path = place.path("live/app.db");
        let database = rusqlite::Connection::open(&path).expect("a new database");
        database
            .pragma_update(None, "journal_mode", "wal")
            .expect("a log");
        database
            .execute_batch("CREATE TABLE t (a); INSERT INTO t VALUES (1), (2), (3)")
            .expect("a table");
        // Copied while it is open, the rows are only in the log beside it.
        assert!(
            place
                .path("live/app.db-wal")
                .metadata()
                .expect("a log")
                .len()
                > 0
        );
        fs::copy(&path, place.path("live/copy.db")).expect("a copy");
        fs::copy(
            place.path("live/app.db-wal"),
            place.path("live/copy.db-wal"),
        )
        .expect("a copy");
        drop(database);
        let mut damaged = fs::read(&path).expect("a database");
        damaged[4096..].fill(9);
        fs::write(place.path("live/damaged.db"), damaged).expect("space");
    });
    for name in ["app.db", "copy.db"] {
        let load = format!("sqlite={name}");
        let answer = check(
            &place,
            &["--max-files", "1", "--seed", "1", "--load", &load],
        );
        assert_eq!(answer.code, Some(0), "{answer:?}");
        assert_eq!(
            message(&answer, "load", "met"),
            format!("{name} loads into sqlite: 1 table, 3 rows")
        );
    }
    let answer = check(&place, &["--load", "sqlite=damaged.db"]);
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(message(&answer, "load", "problems").contains("does not load into sqlite"));
}

/// Containers are there on Linux and not on every other machine.
fn has_containers() -> bool {
    let found = Command::new("docker")
        .args(["version"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let found = found.is_ok_and(|status| status.success());
    assert!(
        found || std::env::var_os("CI").is_none() || cfg!(target_os = "macos"),
        "docker is there on Linux"
    );
    found
}

const POSTGRES: &str = "\
--
-- PostgreSQL database dump
--
SET client_encoding = 'UTF8';
CREATE TABLE public.\"odd \"\"name\" (id integer, name text);
ALTER TABLE public.\"odd \"\"name\" OWNER TO app;
CREATE TABLE public.one (id integer);
COPY public.\"odd \"\"name\" (id, name) FROM stdin;
1\tann
2\tbob
\\.
INSERT INTO public.one VALUES (1);
--
-- PostgreSQL database dump complete
--
";

const MARIADB: &str = "\
-- MariaDB dump 10.19
CREATE TABLE `odd ``name` (id int, name text);
INSERT INTO `odd ``name` VALUES (1,'ann'),(2,'bob');
CREATE TABLE one (id int);
INSERT INTO one VALUES (1);
-- Dump completed on 2026-12-25
";

#[test]
fn a_dump_has_to_load_into_a_new_server() {
    if !has_containers() {
        return;
    }
    let servers = [
        ("postgres:16-alpine", POSTGRES),
        ("mariadb:11", MARIADB),
        ("mysql:8.4", MARIADB),
    ];
    let place = backed_up(|place| {
        for (server, dump) in servers {
            let kind = server.split(':').next().expect("a kind");
            place.write(&format!("live/{kind}.sql"), dump);
            place.write(&format!("live/{kind}-cut.sql"), &dump[..dump.len() - 45]);
            place.write(
                &format!("live/{kind}-wrong.sql"),
                dump.replace("INSERT INTO", "INSERT INTI"),
            );
            place.write(&format!("live/{kind}-empty.sql"), "SELECT 1;\n");
        }
        // Cut before the second table of a dump without comments, and at the
        // start of the second dump of two.
        let bare = "CREATE TABLE one (id int);\nINSERT INTO one VALUES (1);\n";
        place.write("live/bare.sql", bare);
        place.write("live/two.sql", format!("{MARIADB}{}", &MARIADB[..22]));
        let status = Command::new("gzip")
            .arg("-k")
            .arg(place.path("live/postgres.sql"))
            .status();
        assert!(status.expect("gzip is there").success());
    });
    for (server, _) in servers {
        let kind = server.split(':').next().expect("a kind");
        let load = |name: &str| check(&place, &["--load", &format!("{server}={kind}{name}")]);
        let answer = load(".sql*");
        assert_eq!(answer.code, Some(0), "{answer:?}");
        assert!(
            message(&answer, "load", "met").contains("2 tables, 3 rows"),
            "{answer:?}"
        );
        for (name, said) in [
            ("-cut.sql", "it was cut off"),
            ("-wrong.sql", "syntax"),
            ("-empty.sql", "it holds no table"),
        ] {
            let answer = load(name);
            assert_eq!(answer.code, Some(1), "{answer:?}");
            assert!(
                message(&answer, "load", "problems").contains(said),
                "{answer:?}"
            );
        }
    }
    let load = |name: &str| check(&place, &["--load", &format!("mariadb:11={name}")]);
    let answer = load("bare.sql");
    assert_eq!(answer.code, Some(0), "{answer:?}");
    assert_eq!(
        message(&answer, "dump_end", "not_proven").split(',').next(),
        Some("dumps without a line that marks their end")
    );
    let answer = load("two.sql");
    assert_eq!(answer.code, Some(1), "{answer:?}");
    assert!(message(&answer, "load", "problems").contains("2 dumps begin in it, and 1 ends"));
    let answer = check(&place, &["--load", "postgres:0.0=postgres.sql"]);
    assert_eq!(answer.code, Some(3), "{answer:?}");
    assert!(message(&answer, "stopped", "problems").contains("postgres:0.0 cannot be used"));
}

/// Makes a dump of 5000 rows in this format of `pg_dump`.
fn real_dump(format: &str) -> Vec<u8> {
    let script = format!(
        "docker-entrypoint.sh postgres > /dev/null 2>&1 & until pg_isready -q -h 127.0.0.1; do sleep 0.2; done
         psql -q -U postgres -c 'CREATE TABLE t AS SELECT md5(i::text) FROM generate_series(1, 5000) i' && pg_dump -U postgres {format} && kill %1"
    );
    let output = Command::new("docker")
        .args([
            "run",
            "--rm",
            "--network",
            "none",
            "--env",
            "POSTGRES_HOST_AUTH_METHOD=trust",
        ])
        .args(["--entrypoint", "sh", "postgres:16-alpine", "-c", &script])
        .output()
        .expect("docker is there");
    assert!(
        output.stdout.len() > 50_000,
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

#[test]
fn archives_of_pg_dump_that_were_cut_off_fail() {
    if !has_containers() {
        return;
    }
    let place = backed_up(|place| {
        for (name, format) in [("tar", "-Ft"), ("custom", "-Fc")] {
            let dump = real_dump(format);
            place.write(&format!("live/{name}"), &dump);
            place.write(&format!("live/{name}-half"), &dump[..dump.len() / 2]);
        }
        let tar = fs::read(place.path("live/tar")).expect("a dump");
        place.write("live/tar-end", &tar[..tar.len() - 1000]);
    });
    let load = |name: &str| check(&place, &["--load", &format!("postgres:16-alpine={name}")]);
    for name in ["tar", "custom"] {
        let answer = load(name);
        assert_eq!(answer.code, Some(0), "{answer:?}");
        assert!(message(&answer, "load", "met").contains("1 table, 5000 rows"));
        assert!(!answer.has("dump_end", "not_proven"));
    }
    for name in ["tar-half", "tar-end", "custom-half"] {
        let answer = load(name);
        assert_eq!(answer.code, Some(1), "{answer:?}");
        assert!(answer.has("load", "problems"), "{answer:?}");
    }
}

#[test]
fn a_dump_needs_docker() {
    let place = backed_up(|place| drop(place.write("live/a.sql", "x")));
    let (mirror, live) = (place.path("mirror"), place.path("live"));
    fs::create_dir(place.path("bin")).expect("a new directory");
    let arguments = [
        "directory",
        mirror.to_str().expect("UTF-8"),
        "--live",
        live.to_str().expect("UTF-8"),
        "--load",
        "postgres:17=a.sql",
    ];
    let output = place
        .scripted(&arguments)
        .env("PATH", place.path("bin"))
        .output()
        .expect("it starts");
    let answer = answer(output);
    assert_eq!(answer.code, Some(3), "{answer:?}");
    assert!(answer.text.contains("needs docker"), "{answer:?}");
}
