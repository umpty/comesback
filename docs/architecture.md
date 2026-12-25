# Architecture

## Context

The program is started by a person, cron or systemd. It starts the backup program of the user (`restic`, `borg`, `kopia`) and reads what it prints. It reads the live files, writes restored files into a new private directory, and removes them.

## Components

| Component | Responsible for | May depend on |
|---|---|---|
| `cli` | Arguments, exit codes, signals, the limits of a run | everything |
| `check` | The order of one check, for one series after the other | all below |
| `source` | One module per backup program: list snapshots, list files, restore | `children`, `snapshot` |
| `snapshot` | Snapshots, series, lists of files, and refusing paths that lead outside | `remark` |
| `choose` | Which files are restored this time | `snapshot` |
| `compare` | Restored files against the list and the live files | `source`, `tree` |
| `live` | Live files that should be in the snapshot and are not | `snapshot`, `pattern` |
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

## Flows

**A check.** Ask the backup program for its snapshots and put them into series. For the newest of each series: read the list of files, refuse unsafe paths, choose, check the free space, restore, compare each file with the list and the live file, search the live files for what is missing, report, remove.

**A stop.** A signal, the time limit or a full disk gives the one reason. All programs of the run are killed as process groups, every step returns that reason, the guard removes the directory, and the exit code says why. When the program itself is killed, the pipe to the guard closes, and it does the same.

## Threats

The user, the backup program and this program are trusted. What is in the repository is not: whoever can write to a machine that is backed up decides what is in it.

| Asset | Entry point | Trust boundary | Threat | Defence |
|---|---|---|---|---|
| The answer | A repository that lost data | The caches of the backup program on this machine | A restore that only works here | restic and Kopia run without their caches, or with new ones for a remote repository. Borg has none for reading |
| The answer | Output of the backup program | Program to program | A file that came back damaged with the right size | An exit code other than 0 is a problem. The files it names are damaged, and every other file that cannot be compared is reported as doubtful, not as restored |
| The repository | Reading it | This program to the repository | A lock or a repaired index changes it | restic runs with `--no-lock`, Kopia with a read only copy of its configuration, Borg with `--bypass-lock`. Borg writes a new index when it finds the old one damaged, lock or not. So for a repository on this machine it gets a directory of its own, with links to the files of the repository, and writes there. What Borg remembers about repositories in the home of the user is copied, too |
| Files outside the private directory | Names, links and devices in a snapshot | Repository to this machine | A restore that writes through a link or above its directory | Lists with `..`, or with a path below something that is not a directory, are cut, and the backup program then restores single files only. Devices are never restored. Every restored file is opened name by name without following a link |
| Restored files | The temporary directory | Other users of the machine | Reading private data | A new directory with a random name for the user only, a mask for everything the programs create, and the guard that removes it |
| Passwords | Environment and files of the backup program | This program to its output | A password in a list of processes, a log or the report | They are passed on in the environment only, as is the address of the repository, and an address is printed without its password |
| The terminal and the log | Names of files, messages of programs | Repository to terminal | Control characters | Everything printed is escaped |
| The disk | Sizes in a list that are wrong | Repository to this machine | A disk that fills up | The free space is checked before, and watched during a restore |
| The time of a run | A repository that does not answer | Network | A job that hangs for ever | `--time-limit`, 12 hours unless changed |

Out of scope: a backup program that was replaced by a hostile one, other processes of the same user, and data that remains on the disk after a file is removed.

## Constraints

Linux and macOS. The reference machine is an Apple M4 Max with an internal disk.

| Budget | Target | Measured by |
|---|---|---|
| Start, 99th percentile of 200 runs of `--version` | under 50 ms | `benches/budgets.rs` |
| What a sample of 500 of 100,000 files takes on top of the time restic needs | under 5 s | `benches/budgets.rs` |
| Memory with 1,000,000 files in a snapshot | under 600 MB | `benches/budgets.rs` |
