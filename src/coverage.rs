//! What all runs together restored.

use std::collections::HashSet;

use jiff::Timestamp;

use crate::choose::Chosen;
use crate::record::{Key, Learned, Past, file_key, path_key};
use crate::report::Coverage;
use crate::snapshot::{Kind, Listing, total};

/// Adds up what was restored at least once, and finds what the record can
/// forget.
pub(crate) fn coverage(
    listing: &Listing,
    chosen: &Chosen,
    past: &Past,
    learned: &mut Learned,
    now: Timestamp,
) -> Coverage {
    let good: HashSet<Key> = learned.good.iter().copied().collect();
    let bad: HashSet<Key> = learned.outdated.iter().copied().collect();
    let mut current = HashSet::new();
    let (mut files, mut bytes, mut oldest) = (0, 0, None);
    let (mut new_files, mut new_bytes) = (0, 0);
    for entry in listing.files() {
        let key = file_key(entry);
        let before = past
            .restored
            .get(&key)
            .copied()
            .filter(|_| !bad.contains(&key));
        current.insert(key);
        let time = if good.contains(&key) {
            Some(now.as_second())
        } else {
            before
        };
        if let Some(time) = time {
            files += 1;
            bytes = u64::saturating_add(bytes, entry.size);
            oldest = Some(oldest.map_or(time, |oldest: i64| oldest.min(time)));
            if before.is_none() {
                new_files += 1;
                new_bytes = u64::saturating_add(new_bytes, entry.size);
            }
        }
    }
    if listing.complete {
        let gone = past.restored.keys();
        learned
            .outdated
            .extend(gone.filter(|key| !current.contains(*key)));
        if !past.failed.is_empty() {
            let paths: HashSet<Key> = listing.files().map(|entry| path_key(&entry.path)).collect();
            learned
                .good_paths
                .extend(past.failed.iter().filter(|key| !paths.contains(*key)));
        }
    }
    let never = (
        chosen.too_large.len() as u64,
        total(chosen.too_large.iter().copied()),
    );
    let left_files = listing.count(Kind::File).saturating_sub(files + never.0);
    let left_bytes = listing
        .bytes()
        .saturating_sub(bytes.saturating_add(never.1));
    let runs = |left: u64, new: u64| {
        if left == 0 {
            Some(0)
        } else {
            left.checked_add(new - 1)?.checked_div(new)
        }
    };
    let runs_left = if new_files == 0 {
        None
    } else {
        runs(left_files, new_files).max(runs(left_bytes, new_bytes.max(1)))
    };
    Coverage {
        files,
        bytes,
        oldest: oldest
            .and_then(|time| Timestamp::from_second(time).ok())
            .map(|time| time.to_string()),
        runs_left: runs_left.filter(|runs| *runs > 0),
    }
}
