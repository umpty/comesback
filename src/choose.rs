//! Which files are restored this time.

use std::collections::HashSet;

use crate::record::{Past, file_key, path_key};
use crate::snapshot::{Entry, total};

/// The most that a sample may hold.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    pub(crate) files: u64,
    pub(crate) bytes: u64,
}

#[derive(Debug, Default)]
pub(crate) struct Chosen<'a> {
    pub(crate) files: Vec<&'a Entry>,
    /// Files that no sample can hold and that were never restored.
    pub(crate) too_large: Vec<&'a Entry>,
    /// Files that failed before, and that no sample can hold.
    pub(crate) not_retried: Vec<&'a Entry>,
}

impl<'a> Chosen<'a> {
    /// Adds files that have to be there, beyond the limits.
    pub(crate) fn add(&mut self, files: impl IntoIterator<Item = &'a Entry>) {
        let mut known: HashSet<&[u8]> = self.files.iter().map(|entry| &*entry.path).collect();
        self.files
            .extend(files.into_iter().filter(|entry| known.insert(&entry.path)));
        self.too_large.retain(|entry| !known.contains(&*entry.path));
        self.not_retried
            .retain(|entry| !known.contains(&*entry.path));
    }

    pub(crate) fn bytes(&self) -> u64 {
        total(self.files.iter().copied())
    }
}

/// What comes first in a sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum First {
    /// Files that were never restored, and changed ones that wait the longest.
    Unproven,
    /// Only the seed counts.
    Seed,
}

/// Picks files in an order that the seed and their paths decide, so the same
/// seed picks the same files of a snapshot on every machine. Files that failed
/// before are always added, or the next run would forget them.
pub(crate) fn sample<'a>(
    files: impl Iterator<Item = &'a Entry>,
    seed: u64,
    limits: Limits,
    past: &Past,
    first: First,
) -> Chosen<'a> {
    let mut chosen = Chosen::default();
    let mut queues = Queues::default();
    for entry in files {
        let fits = entry.size <= limits.bytes;
        let path = path_key(&entry.path);
        if past.failed.contains(&path) {
            let list = if fits {
                &mut chosen.files
            } else {
                &mut chosen.not_retried
            };
            list.push(entry);
            continue;
        }
        let last = past.restored.get(&path);
        let is_proven = last.is_some_and(|version| version.key == file_key(entry));
        let turn = Turn {
            time: last.map_or(0, |version| version.time),
            rank: rank(seed, &entry.path),
            entry,
        };
        match (fits, first, last) {
            (false, ..) if is_proven => {}
            (false, ..) => chosen.too_large.push(entry),
            (true, First::Seed, _) => queues.proven.push(Turn { time: 0, ..turn }),
            (true, First::Unproven, None) => queues.never.push(turn),
            (true, First::Unproven, Some(_)) if is_proven => queues.proven.push(turn),
            (true, First::Unproven, Some(_)) => queues.waiting.push(turn),
        }
    }
    let (mut count, mut bytes) = (0, 0_u64);
    for entry in queues.in_order(rank(seed, b"")[0].is_multiple_of(2)) {
        if count == limits.files {
            break;
        }
        if entry.size <= limits.bytes - bytes {
            bytes += entry.size;
            count += 1;
            chosen.files.push(entry);
        }
    }
    chosen
}

/// A file that waits to be restored.
struct Turn<'a> {
    time: i64,
    rank: [u8; 16],
    entry: &'a Entry,
}

#[derive(Default)]
struct Queues<'a> {
    /// No version of the path was ever restored.
    never: Vec<Turn<'a>>,
    /// An older version was.
    waiting: Vec<Turn<'a>>,
    /// This version was.
    proven: Vec<Turn<'a>>,
}

impl<'a> Queues<'a> {
    /// Files that were never restored and changed ones take turns, so neither
    /// keeps the other from its turn. What stands first in a queue may be as
    /// large as the whole sample, so a coin decides which queue begins.
    fn in_order(mut self, waiting_begins: bool) -> impl Iterator<Item = &'a Entry> {
        for queue in [&mut self.never, &mut self.waiting, &mut self.proven] {
            queue.sort_unstable_by(|one, other| {
                (one.time, one.rank, &one.entry.path).cmp(&(
                    other.time,
                    other.rank,
                    &other.entry.path,
                ))
            });
        }
        // By chance alone a large file would hardly ever fit.
        let sizes = self.never.iter().enumerate();
        if let Some((largest, _)) = sizes.max_by_key(|(_, turn)| turn.entry.size) {
            self.never[..=largest].rotate_right(1);
        }
        let (mut one, mut other) = (self.never.into_iter(), self.waiting.into_iter());
        if waiting_begins {
            std::mem::swap(&mut one, &mut other);
        }
        let both = std::iter::from_fn(move || {
            std::mem::swap(&mut one, &mut other);
            other.next().or_else(|| one.next())
        });
        both.chain(self.proven).map(|turn| turn.entry)
    }
}

fn rank(seed: u64, path: &[u8]) -> [u8; 16] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&seed.to_le_bytes());
    hasher.update(path);
    let mut rank = [0; 16];
    hasher.finalize_xof().fill(&mut rank);
    rank
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::{Key, Version};
    use crate::snapshot::Kind;
    use crate::snapshot::tests::entry;

    fn names(chosen: &Chosen) -> Vec<String> {
        chosen
            .files
            .iter()
            .map(|entry| String::from_utf8_lossy(&entry.path).into_owned())
            .collect()
    }

    fn by_seed(files: &[Entry], seed: u64, limits: Limits) -> Chosen<'_> {
        sample(
            files.iter(),
            seed,
            limits,
            &Past::default(),
            First::Unproven,
        )
    }

    fn came_back(entry: &Entry, time: i64) -> (Key, Version) {
        (
            path_key(&entry.path),
            Version {
                key: file_key(entry),
                time,
            },
        )
    }

    fn files(count: u32) -> Vec<Entry> {
        (0..count)
            .map(|number| entry(&format!("f{number}"), Kind::File, 1))
            .collect()
    }

    #[test]
    fn the_seed_decides_and_not_the_order_of_the_list() {
        let mut files = files(100);
        let limits = Limits {
            files: 10,
            bytes: 1000,
        };
        let one = names(&by_seed(&files, 7, limits));
        files.reverse();
        assert_eq!(names(&by_seed(&files, 7, limits)), one);
        assert_ne!(names(&by_seed(&files, 8, limits)), one);
        assert_eq!(one.len(), 10);
    }

    #[test]
    fn stays_within_the_limits_and_names_what_never_fits() {
        let files = [
            entry("a", Kind::File, 60),
            entry("b", Kind::File, 60),
            entry("c", Kind::File, 30),
            entry("d", Kind::File, 101),
        ];
        for seed in 0..20 {
            let chosen = by_seed(
                &files,
                seed,
                Limits {
                    files: 10,
                    bytes: 100,
                },
            );
            assert_eq!(chosen.files.len(), 2);
            assert_eq!(chosen.bytes(), 90);
            assert_eq!(chosen.too_large[0].path[..], *b"d");
        }
    }

    #[test]
    fn every_file_gets_its_turn_before_one_comes_back() {
        let files = files(95);
        let limits = Limits {
            files: 10,
            bytes: 1000,
        };
        let mut past = Past::default();
        for run in 0..10 {
            let chosen = sample(files.iter(), run, limits, &past, First::Unproven);
            let is_new = |entry: &&&Entry| past.proven(entry).is_none();
            let new = chosen.files.iter().filter(is_new).count();
            assert_eq!(new, if run == 9 { 5 } else { 10 });
            past.restored.extend(
                chosen
                    .files
                    .iter()
                    .map(|entry| came_back(entry, run.cast_signed())),
            );
        }
        // Now the oldest come first.
        let chosen = sample(files.iter(), 99, limits, &past, First::Unproven);
        let ages: Vec<i64> = chosen
            .files
            .iter()
            .map(|entry| past.proven(entry).unwrap())
            .collect();
        assert!(ages.iter().all(|age| *age <= 1), "{ages:?}");
        let by_seed = names(&sample(files.iter(), 7, limits, &past, First::Seed));
        assert_eq!(
            by_seed,
            names(&sample(
                files.iter(),
                7,
                limits,
                &Past::default(),
                First::Seed
            ))
        );
    }

    #[test]
    fn what_failed_before_is_tried_again_beyond_the_limits() {
        let mut files = files(50);
        files.push(entry("large", Kind::File, 5000));
        let failed = ["f1", "f2", "f3", "large"].map(|path| path_key(path.as_bytes()));
        let past = Past {
            failed: failed.into(),
            ..Past::default()
        };
        for first in [First::Unproven, First::Seed] {
            let chosen = sample(
                files.iter(),
                1,
                Limits {
                    files: 1,
                    bytes: 10,
                },
                &past,
                first,
            );
            assert_eq!(names(&chosen)[..3], ["f1", "f2", "f3"]);
            assert_eq!(chosen.files.len(), 4);
            assert_eq!(chosen.not_retried[0].path[..], *b"large");
        }
    }

    /// Every night all files change and some are new. The dump takes nearly
    /// the whole sample.
    #[test]
    fn a_large_file_that_always_changes_gets_its_turn() {
        let limits = Limits {
            files: 50,
            bytes: 100,
        };
        let mut past = Past::default();
        let mut turns = Vec::new();
        for night in 0..80 {
            let mut files = files(300);
            files.push(entry("dump", Kind::File, 95));
            files.extend(
                (0..60).map(|number| entry(&format!("new{night}-{number}"), Kind::File, 1)),
            );
            for file in &mut files {
                file.modified = night;
            }
            let chosen = sample(
                files.iter(),
                night.cast_unsigned(),
                limits,
                &past,
                First::Unproven,
            );
            if names(&chosen).contains(&"dump".to_owned()) {
                turns.push(night);
            }
            past.restored
                .extend(chosen.files.iter().map(|entry| came_back(entry, night)));
        }
        assert!(turns[0] < 5, "{turns:?}");
        let longest = turns.windows(2).map(|pair| pair[1] - pair[0]).max();
        assert!(longest.is_some_and(|nights| nights < 25), "{turns:?}");
    }

    #[test]
    fn a_large_file_that_was_never_restored_begins() {
        let mut files = files(500);
        files.push(entry("large", Kind::File, 100));
        for seed in 0..10 {
            let chosen = by_seed(
                &files,
                seed,
                Limits {
                    files: 50,
                    bytes: 100,
                },
            );
            assert_eq!(names(&chosen), ["large"]);
        }
    }
}
