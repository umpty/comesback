# Architecture

## Context

The program is started by a person, cron or systemd. It starts the backup program of the user (`restic`, `borg`, `kopia`) and reads what it prints. It reads the live files, writes restored files into a new private directory, and removes them. For a dump it starts a server in a container with docker.

## Components

| Component | Responsible for | May depend on |
|---|---|---|
| `cli` | Arguments, exit codes, signals, the limits of a run | everything |
| `check` | The order of one check, for one series after the other | all below |
| `source` | One module per backup program: list snapshots, list files, restore | `children`, `snapshot` |
| `snapshot` | Snapshots, series, lists of files, and refusing paths that lead outside | `remark` |
| `estimate`, `gaps` | How long a full restore takes, and what a snapshot leaves open | `snapshot` |
| `outdated` | Files of which the backup keeps an old version | `compare`, `record` |
| `choose`, `coverage` | Which files are restored this time, and what all runs restored | `snapshot`, `record` |
| `compare` | Restored files against the list and the live files | `source`, `tree` |
| `live` | Live files that should be in the snapshot and are not | `snapshot`, `pattern` |
| `size` | How large a snapshot is, and what disappeared since the last good one | `snapshot` |
| `demand`, `database` | What the user counts on: required files, databases that load, commands | `children`, `tree`, `compressed` |
| `record`, `history` | What earlier runs restored, in SQLite | `snapshot`, `size` |
| `compressed` | Reading compressed files through the program that made them | `children` |
| `report`, `remark` | The answer as text and JSON | `text` |
| `children` | Starting other programs, and stopping them with everything they started | `guard` |
| `guard` | The private directory and the process that removes it | `tree` |
| `tree` | Opening, creating and removing files below one directory without following a link | nothing |
| `text`, `pattern` | Sizes, durations, safe output, patterns | nothing |

## Concurrency

Threads, one task each. The main thread does the work, step by step. A second one watches for signals, the time limit and the free space, and stops the programs that run. While a program runs, one thread reads its error output.

There are always two processes. The second one, the guard, waits for the first to end and then removes the private directory. The first tells it which programs it started, so that they end too when the first is killed.

## Data

Restored files are in `<temporary>/comesback-<random>/restored`, readable by the user only, for the length of a run.

The record is one SQLite file, `record.db`, in the state directory, readable by the user only. Its version is in `user_version`, now 1. A program refuses a record of a newer version. It holds, for every series:

- which version of every path came back last, and when. A version is a size and a date. Path and version are stored as hashes;
- which paths failed in the last try, stored as a hash. They are tried in every run until they come back;
- which live paths were missing in which snapshot, stored as hashes. One that is missing in a second snapshot is a problem, when the file was made before that;
- the version that the backup had of a file that was another one among the live files, and the date of the live one. A later snapshot has to have that date or a newer one. This is checked in the list, whether the file is in the sample or not;
- how many files and bytes the last good snapshot had, and the path and the number of files of each directory with 20 or more;
- how much the last run left unproven, to tell whether runs keep up with changes;
- which gaps the user was told about, and when. A gap is a kind and a name without its digits, stored as a hash;
- the last 1000 reports, with five items of each remark.

The order of a sample: files that failed before, beyond all limits. Then in turns a path that was never restored and a changed one, the longest wait first. A coin decides which of the two begins, and the largest file that was never restored leads its queue, so that a file nearly as large as the sample finds room. Then unchanged files that came back before, the oldest first.

## Flows

**A check.** Ask the backup program for its snapshots and put them into series. For the newest of each series: read the list of files, refuse unsafe paths, compare the size with the last good one, choose, check the free space, restore, compare each file with the list and the live file, load databases and run commands, search the live files for what is missing, write the record, report, remove.

**A stop.** A signal, the time limit or a full disk gives the one reason. All programs of the run are killed as process groups, every step returns that reason, the guard removes the directory, and the exit code says why. When the program itself is killed, the pipe to the guard closes, and it does the same. The script in a container reads the dump from its input and ends when that ends, so the container goes away too.

## What a pass can hide

A rule that raises no false alarm on a machine in use leaves something undecided. This is what each one could hide, and how it shows. "Told" means that `--quiet` prints it too, when it is new and then once a week.

| Rule | Could hide | Shows as |
|---|---|---|
| A path that is missing in a second snapshot is a problem only when the file was made before that snapshot | A file that is always replaced by a new one and never backed up. A file system that does not store when a file was made | `come_and_go`, told |
| A path that is missing for the first time and was changed since the snapshot may be new there | A file that is never backed up and always changes, for one night | `moved`, and a problem with the next snapshot |
| A directory that is empty in the snapshot, and has no live file that is older, is no problem | A disk that was not mounted at the backup and is not now | `empty_too`, told every week until there are files or `--accept-smaller` |
| A path below a directory that changed since the snapshot may have had another name | An excluded directory, for one night | `below_changed`, told, and a problem with the next snapshot |
| A file that differs, below such a directory, may have been another one | A file that the backup did not update, for one night | `unsettled`, told, and a problem with the next snapshot |
| A file that changed since the snapshot is not compared | A file that the backup never updates, for one night | The number of changed files, and a problem with the next snapshot |
| The shared memory of SQLite, `*-shm` next to its database, is not compared | Damage in a file that SQLite makes anew | The number of files that were not compared |
| The clock of another machine may be ahead by five minutes | What was changed in the five minutes before the backup | As changed since, so the next snapshot decides |

## Threats

The user, the backup program and this program are trusted. What is in the repository is not: whoever can write to a machine that is backed up decides what is in it.

| Asset | Entry point | Trust boundary | Threat | Defence |
|---|---|---|---|---|
| The answer | A repository that lost data | The caches of the backup program on this machine | A restore that only works here | restic and Kopia run without their caches, or with new ones for a remote repository. Borg has none for reading |
| The answer | Output of the backup program | Program to program | A file that came back damaged with the right size | An exit code other than 0 is a problem. The files it names are damaged, and every other file that cannot be compared is reported as doubtful, not as restored, and tried again in every later run |
| The answer | A sample that forgets | One run to the next | Damage that is found once and then missed for months | Paths that failed are in the record and in every later sample. A run that cannot write the record does not pass |
| The answer | A dump | The backup to a server | A dump that was cut off and loads without an error | Every dump that begins in a file has to end in it, an archive in the format of tar has to have its end, and there has to be a table with a row. Without such lines the end is not proven |
| This machine | A dump with commands for the client, a damaged database file | Repository to this machine | Code that runs | A dump is loaded in a container without a network. SQLite opens a file in defensive mode, without trust in its schema |
| The repository | Reading it | This program to the repository | A lock or a repaired index changes it | restic runs with `--no-lock`, Kopia with a read only copy of its configuration, Borg with `--bypass-lock`. Borg writes a new index when it finds the old one damaged, lock or not. So for a repository on this machine it gets a directory of its own, with links to the files of the repository, and writes there. What Borg remembers about repositories in the home of the user is copied, too |
| Files outside the private directory | Names, links and devices in a snapshot | Repository to this machine | A restore that writes through a link or above its directory | Lists with `..`, or with a path below something that is not a directory, are cut, and the backup program then restores single files only. Devices are never restored. Every restored file is opened name by name without following a link |
| Restored files | The temporary directory | Other users of the machine | Reading private data | A new directory with a random name for the user only, a mask for everything the programs create, and the guard that removes it |
| Passwords | Environment and files of the backup program | This program to its output | A password in a list of processes, a log or the report | They are passed on in the environment only, as is the address of the repository, and an address is printed without its password |
| The terminal and the log | Names of files, messages of programs | Repository to terminal | Control characters | Everything printed is escaped |
| The disk | Sizes in a list that are wrong | Repository to this machine | A disk that fills up | The free space is checked before, and watched during a restore |
| The time of a run | A repository that does not answer | Network | A job that hangs for ever | `--time-limit`, 12 hours unless changed |

Out of scope: a hostile dump that forges the answer from inside its container, a backup program that was replaced by a hostile one, Borg on another machine that writes a new index there, other processes of the same user, and data that remains on the disk after a file is removed.

## Constraints

Linux and macOS. The reference machine is an Apple M4 Max with an internal disk.

| Budget | Target | Measured by | Last measured on Linux |
|---|---|---|---|
| Start, 99th percentile of 200 runs of `--version` | under 50 ms | `benches/budgets.rs` | 1 ms |
| What a sample of 500 of 100,000 files takes on top of the time restic needs | under 5 s | `benches/budgets.rs` | 0.9 s |
| Memory with 1,000,000 files in a snapshot | under 600 MB | `benches/budgets.rs` for the first run. By hand with all of them in the record | 310 MB, and 400 MB |
