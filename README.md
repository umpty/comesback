<img src=".github/logo.svg" width="72" height="72" alt="">

# comesback

Proves that a restic, BorgBackup, Kopia or tar backup can be restored, by restoring it every night and checking the result.

Not released yet.

## Install and update

```sh
curl -fsSL https://raw.githubusercontent.com/umpty/install/main/install.sh | sh -s -- comesback
```

Run the same command again to update. With Homebrew: `brew install umpty/tap/comesback` and `brew upgrade`. It runs on Linux and macOS.

## Usage

```sh
export RESTIC_PASSWORD_FILE=/etc/restic.password
comesback check restic /srv/backup
```

```
FAILED  restic /srv/backup  web1:/srv/dumps,/srv/www
  problem       live paths that are not in the snapshot, though they are older: 1
                  /srv/www/uploads: 312 files, 4.8 MiB
                --expect-missing PATH accepts this
  snapshot      30406235, 2 min old, 1401 files, 97.7 MiB
  restored      500 files, 41.0 MiB in less than 1 s
  live files    500 equal to the live file
  everything    takes about 1 s to restore, estimated from this run
  at least once 35% of the files, 41% of the data came back, the longest ago on 2026-12-25. The rest takes about 2 more runs like this
  not proven    not restored this time: 901 files, 56.7 MiB
                not checked: 1 symbolic link
                not checked: owners, permissions, extended attributes and empty directories
                files that no run restored yet, the largest first: 901
                  srv/www/shop/page704.html: 126 KiB
                  srv/www/shop/page412.html: 126 KiB
                  srv/www/shop/page1279.html: 126 KiB
                  srv/www/shop/page616.html: 126 KiB
                  srv/www/shop/page1300.html: 126 KiB
                  and 896 more
```

Somebody excluded the uploads. No check of the repository itself can tell.

Each run restores a sample of the newest snapshot into a private temporary directory, compares it byte by byte with the live files that did not change since, and removes it. Files that were never restored and changed ones that wait the longest come first, so over time every file has its turn, large ones too. When more changes every day than a run restores, the answer says so.

| Backup | Command |
|---|---|
| restic, from 0.14 | `comesback check restic [REPOSITORY]` |
| BorgBackup 1.2 and 1.4 | `comesback check borg [REPOSITORY]` |
| Kopia, from 0.17 | `comesback check kopia [CONFIGURATION]` |
| tar, also with gzip, bzip2, xz or zstd | `comesback check tar '/backups/home-*.tar.gz' --live /home` |
| A mirror, by rsync for example | `comesback check directory /mnt/mirror --live /srv` |

The repository and the password come from where the backup program takes them, such as `RESTIC_REPOSITORY` and `BORG_PASSCOMMAND`. When Kopia keeps its password in a keyring, set `KOPIA_PASSWORD`.

### Every night

cron sends what a job prints. With `--quiet` that is every failure, and every gap that you have to know of: a file larger than `--max-size`, a dump without an end, or a directory that is empty in the backup and on the disk, which an unmounted disk looks like. A gap is told when it is new, and then once a week, with exit code 0.

```
30 5 * * * RESTIC_PASSWORD_FILE=/etc/restic.password comesback check restic /srv/backup --quiet
```

As a systemd service, with the settings of the backup job in a file:

```ini
[Service]
Type=oneshot
EnvironmentFile=/etc/restic.env
StateDirectory=comesback
ExecStart=/usr/local/bin/comesback check restic --quiet --state %S/comesback
```

There is no `HOME` in such a service, so `--state` is needed. Without it the run ends with exit code 3, and `comesback history` does not show it.

Exit code 0 means that everything that was checked is right, 1 that something is wrong with the backup, and 3 that there is no answer, because the password was wrong for example. Let it run after the backup, and not while the repository is being pruned.

### Say what you count on

```sh
comesback check restic --require '/srv/dumps/*.sql,max-age=1d,min-size=1M'
comesback check restic --load sqlite=/srv/app/data.db
comesback check restic --load 'postgres:17=/srv/dumps/*.dump'
comesback check restic --also /srv/www --run 'test -s srv/www/index.html'
```

`--load` writes a dump to a new server in a container without a network, and counts tables and rows. It needs docker. `mysql` and `mariadb` work the same way. A dump that was cut off between two statements loads without an error, so the line that `pg_dump`, `mysqldump` and `mariadb-dump` write at the end has to be there, once for every dump in the file. With `--skip-comments` or `--compact` there is no such line, and the answer names the dump under what is not proven.

### What makes a run fail

- The newest snapshot is older than two days, or `--max-age`.
- A file does not come back, or comes back damaged.
- A file differs from the live one, though that has the same size and date, or did not change since before the backup.
- Kopia could not read a file when it made the snapshot, also when a policy ignores that. `--expect-missing` accepts it.
- A live file or directory is older than the snapshot and not in it. When it was changed or renamed since, or is in a directory that was, the next snapshot decides. `--expect-missing` accepts what you left out on purpose.
- The backup still has the old version of a file that had changed before it began: a mirror that leaves a database out, for example. `--expect-missing` accepts that too.
- The snapshot, or a path in it, holds nothing. Or it lost half of its files or data, or all files of a directory with 20 or more, since the last good run. `--accept-smaller` accepts that once. A directory that was removed from the live files too, or has no live file that is older than the backup, is named and no failure.
- A series of snapshots that earlier runs checked is no longer in the repository. `--skip` accepts it.
- Something you count on is not so. A file dated in the future has no age, so it fails `max-age`.

A file that failed is tried again in every run until it comes back.

A repository can hold snapshots of several machines and paths. The newest of each is checked, and `--only` and `--skip` choose among them. `--everything` restores all files, `--max-files` and `--max-size` change the sample, `--dry-run` tells what the next run restores, and `--json` is for programs. `comesback history` lists earlier runs. `comesback check --help` describes every option and the JSON.

### What it never does

- Write to the repository. restic runs without a lock, Kopia with a copy of its configuration that can only read. Borg writes a new index into a repository that has a damaged one, even without a lock, so for a repository on this machine it gets a stand-in made of links. On another machine nothing can keep Borg from that.
- Trust the caches of this machine. A pack that is lost in the repository can still be in the cache of restic, and then a restore works here and nowhere else.
- Leave restored files behind. A second process removes them, also after Ctrl-C and `kill -9`. When both processes are killed, or after a power cut, the next run does it. Until then the directory holds the restored files, and for Kopia a copy of the file with its password. Only you can read it.
- Say that all is well. What was not restored, not compared or not checked is named and counted in every answer.

It does not replace `restic check`, `borg check` or `kopia snapshot verify`, which read blocks that no snapshot of today needs.

### Good to know

- Restored files are private data on a disk. `--temporary` chooses another one, such as an encrypted one. The free space is checked first.
- Files whose names are not UTF-8 can look the same in the lists of restic and Borg. Those cannot be told apart, are not restored, and are named.
- Paths of a Borg archive that was made with relative paths start in the directory where `borg create` ran. Name it with `--live`.
- A mirror and an archive do not say when they were begun. A file that was changed while it was being copied can be reported as different once.
- Without live files next to it, a plain tar archive or a mirror has nothing that would show a changed byte. The answer says so.
- Kopia restores single files with one call each, about 12 seconds for 300 files over SFTP.
- An honest backup is assumed for `--load` and `--run`: whoever can write the dump decides what it says about itself.

### Speed

A sample of 500 files out of 100,000 in a local restic repository takes 5.4 seconds, median of five runs on Linux with two processors of an Apple M4 Max. All but 0.9 seconds of it are restic. With 1,000,000 files in a snapshot it needs 310 MB of memory in the first run, and 400 MB when all of them are in the record.

## Configuration

There is no configuration file. The record of earlier runs is in `$XDG_STATE_HOME/comesback`, which is `~/.local/state/comesback` on Linux and `~/Library/Application Support/comesback` on macOS unless set. `--state` names another directory. It is readable by its owner only. It holds the names of directories with 20 files or more, and names of files only where there was something to report.

## Development

```sh
make check
```

See [CONTRIBUTING.md](CONTRIBUTING.md) and [docs/architecture.md](docs/architecture.md). `cargo bench` measures the budgets.

## License

[MIT](LICENSE)
