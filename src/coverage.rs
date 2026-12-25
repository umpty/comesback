//! What all runs together restored.

use std::collections::HashSet;

use jiff::Timestamp;

use crate::choose::Chosen;
use crate::record::{Key, Learned, Past, path_key};
use crate::remark::{Item, Remark};
use crate::report::Coverage;
use crate::snapshot::{Entry, Listing};
use crate::text;

/// Adds up what came back at least once, and finds what the record can forget.
pub(crate) fn coverage(
    listing: &Listing,
    chosen: &Chosen,
    past: &Past,
    learned: &mut Learned,
    now: Timestamp,
) -> Coverage {
    let good: HashSet<Key> = learned.good.iter().map(|(path, _)| *path).collect();
    let not_retried = chosen.not_retried.iter().map(|entry| path_key(&entry.path));
    let bad: HashSet<Key> = learned.failed.iter().copied().chain(not_retried).collect();
    let too_large: HashSet<&[u8]> = chosen.too_large.iter().map(|entry| &*entry.path).collect();
    let mut current = HashSet::new();
    let mut oldest: Option<i64> = None;
    let (mut done, mut new, mut left) = (Sum::default(), Sum::default(), Sum::default());
    for entry in listing.files() {
        let path = path_key(&entry.path);
        current.insert(path);
        let before = past.proven(entry).filter(|_| !bad.contains(&path));
        let time = if good.contains(&path) {
            Some(now.as_second())
        } else {
            before
        };
        match time {
            Some(time) => {
                done.add(entry);
                oldest = Some(oldest.map_or(time, |oldest| oldest.min(time)));
                if past.proven(entry).is_none() {
                    new.add(entry);
                }
            }
            // What fails is a problem of its own, and not a sign of too small runs.
            None if too_large.contains(&*entry.path) || bad.contains(&path) => {}
            None => left.add(entry),
        }
    }
    if listing.complete {
        let is_gone = |path: &&Key| !current.contains(*path);
        learned
            .forgotten
            .extend(past.restored.keys().filter(is_gone));
        learned.resolved.extend(past.failed.iter().filter(is_gone));
    }
    learned.left = Some((left.files, left.bytes));
    // What was unproven before this run and not after the last one has changed
    // in between, and will do so again.
    let changed = |before: Option<u64>, left: u64, new: u64| {
        before.map_or(0, |before| left.saturating_add(new).saturating_sub(before))
    };
    let by_files = changed(past.left.map(|left| left.0), left.files, new.files);
    let by_bytes = changed(past.left.map(|left| left.1), left.bytes, new.bytes);
    let runs_left = runs(left.files, new.files, by_files)
        .and_then(|files| Some(files.max(runs(left.bytes, new.bytes, by_bytes)?)));
    Coverage {
        files: done.files,
        bytes: done.bytes,
        oldest: oldest
            .and_then(|time| Timestamp::from_second(time).ok())
            .map(|time| time.to_string()),
        runs_left: runs_left.filter(|runs| *runs > 0),
        falls_behind: past.left.is_some() && runs_left.is_none(),
    }
}

/// Runs until nothing is left, when each one restores as much as this one and
/// as much changes before each. None when that never ends.
fn runs(left: u64, new: u64, changed: u64) -> Option<u64> {
    if left == 0 {
        return Some(0);
    }
    let progress = new.checked_sub(changed).filter(|progress| *progress > 0)?;
    Some(left.div_ceil(progress))
}

#[derive(Default)]
struct Sum {
    files: u64,
    bytes: u64,
}

impl Sum {
    fn add(&mut self, entry: &Entry) {
        self.files += 1;
        self.bytes = self.bytes.saturating_add(entry.size);
    }
}

/// Names what no run restored in any version, the largest first.
pub(crate) fn never_restored(listing: &Listing, chosen: &Chosen, past: &Past) -> Option<Remark> {
    let known: HashSet<&[u8]> = [&chosen.files, &chosen.too_large, &chosen.not_retried]
        .into_iter()
        .flatten()
        .map(|entry| &*entry.path)
        .collect();
    let mut never: Vec<&Entry> = listing
        .files()
        .filter(|entry| !known.contains(&*entry.path))
        .filter(|entry| !past.restored.contains_key(&path_key(&entry.path)))
        .collect();
    never.sort_by(|one, other| (other.size, &one.path).cmp(&(one.size, &other.path)));
    let items = never
        .iter()
        .map(|entry| Item::new(&entry.path).with(text::size(entry.size)));
    (!never.is_empty()).then(|| {
        Remark::about(
            "never_restored",
            "files that no run restored yet, the largest first",
            items,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_estimate_needs_progress() {
        assert_eq!(runs(0, 0, 0), Some(0));
        assert_eq!(runs(100, 10, 0), Some(10));
        assert_eq!(runs(100, 10, 5), Some(20));
        assert_eq!(runs(101, 10, 5), Some(21));
        assert_eq!(runs(100, 10, 10), None);
        assert_eq!(runs(100, 0, 0), None);
    }
}
