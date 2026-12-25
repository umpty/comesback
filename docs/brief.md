# Brief

| Field | Value |
|---|---|
| Size | application |
| Blueprint | [cli.md](https://github.com/umpty/handbook/blob/main/blueprints/cli.md) |
| Stack | rust |
| Owner | ssl |

## Problem

A backup that was never restored is a hope. The backup job is green every night, and on the day it counts a pack is missing, a directory was excluded, the disk was not mounted or the snapshot is three weeks old. Restoring by hand is work, so nobody does it often, and nobody can say which part of a large repository was ever restored.

## Users

People who back up their own servers and workstations with restic, BorgBackup, Kopia or tar, and who are at home in a terminal. They have a nightly job already and want a second one that fails when the first one is worth nothing.

## Prior art

The first two were run against the same two restic repositories, each a backup of 312 files. In the first a pack with directories was deleted after the backup, so that a restore on another machine brings back 0 files. In the second a directory was left out by `--exclude`.

| Tool | Used or read | Gets right | Gets wrong | We take |
|---|---|---|---|---|
| backup-restore-tester 0.1.0 | Used | restic, Borg, Kopia and archives. Loads database dumps in a container. Says when a backup last restored | `PASS` for the repository with the lost pack: restic answered from its cache on the machine. `PASS` for the backup without the directory. Takes a lock in a Borg repository, which writes to it. Restores everything or a fixed part, and does not say what stays unproven | The database checks |
| restorable 0.2.0 | Used | One binary. Finds databases by itself. Read only by design | The same two wrong answers, for the same reason. restic only. Compares 3 to 5 files with the repository, through the same cache | One binary |
| borgmatic, spot check | Read, its manual | Compares a sample with the live files, and the number of files | Borg only, bound to its configuration. Compares hashes that Borg reports and restores nothing. Needs tolerances that hide small losses | Comparing with live files |
| `restic check --read-data-subset`, `borg check --verify-data`, `kopia snapshot verify` | Read, their manuals | Read every block, or a share of them | Say nothing about what is not in the snapshot, about its age, or whether a dump in it loads | To be used next to this |

## What makes this one worth using

It never says that a backup is fine when it is not, as far as that can be seen from outside:

1. It reads the repository as a new machine would, without the caches of this one, which hide lost and damaged data.
2. It finds live files that are older than the snapshot and not in it: the excluded directory, the disk that was not mounted.
3. It restores a random sample every night and remembers what was restored, so that over time everything has been restored once. What was not proven is named and counted in every answer.

## Stack

Rust. It ships as one binary to people without a toolchain, reads a lot of data, and has to open files so that hostile content cannot lead it elsewhere ([stack.md](https://github.com/umpty/handbook/blob/main/stack.md), step 3). Python is what glue would ask for, but the opening of files relative to a directory and the handling of processes and signals are the hard part here, not the glue. Go was ruled out for the same system calls.

## Scope

- `comesback check <tool> [repository]` for restic, BorgBackup 1.2 and 1.4, Kopia, tar archives and plain directories.
- A sample or everything, compared with the live files, with the checksums of the repository and with checks of the user: a file that has to be there and be recent, a database dump that loads, a command that succeeds.
- The age of the newest snapshot, an estimate for a full restore, and what stays unproven.
- A record of earlier runs, and `comesback history` to read it.
- Text and JSON, and exit codes for cron and systemd.

## Non goals

- Making backups, repairing or pruning them.
- A daemon, a schedule, a web page, notifications. cron, systemd and their mail do that.
- A configuration file. Every option fits on the line of the job, and secrets stay where the backup program has them.
- Encrypted archives, zip, and formats of other backup programs.
- Owners, permissions, access lists and extended attributes. Every answer says that they are not checked.
- Windows, see Deviations.

## Updates

One command installs and updates it on Linux and macOS, with the umpty installer or Homebrew. The record of earlier runs is one SQLite file with a version in it. A newer version of the program migrates it, an older one refuses it and leaves it alone.

## Budgets

They are in [architecture.md](architecture.md#constraints).

## Entry points

They are in [architecture.md](architecture.md#threats).

## Deviations

- **No Windows build.** The containment of hostile content rests on opening files relative to a directory, on process groups and on permissions of the owner, and all three work differently there.

## Done

- Each of these ends in a failure that names the cause, with the real programs: a flipped byte, a missing pack, a wrong password, a truncated archive, a snapshot of a disk that was not mounted, an excluded directory, a snapshot that is too old, a dump that was cut off.
- A repository is the same before and after every run, by name, size, content and date of every file in it, and also when it is damaged.
- Nothing that was restored remains after the end of a run, after Ctrl-C, after a termination signal and after `kill -9`.
- An archive or a snapshot with absolute paths, `..`, links to the outside, devices and set user id files leaves everything outside the temporary directory untouched.
- Every option, exit code and JSON field is documented and tested.
