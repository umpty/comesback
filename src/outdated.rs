//! Files of which the backup keeps an old version.
//!
//! A file that changes all the time is another one at every check, and never
//! looks wrong. So the live version is remembered, and the next snapshot has to
//! have it or a newer one.

use std::collections::HashMap;

use jiff::Timestamp;

use crate::compare::{Live, is_version};
use crate::record::{Change, Key, file_key, path_key};
use crate::remark::Item;
use crate::snapshot::{Entry, Listing};

/// What became of the files that were changed at an earlier check.
#[derive(Debug, Default)]
pub(crate) struct Outdated {
    pub(crate) items: Vec<Item>,
    /// What is to be remembered until the backup has caught up.
    pub(crate) waiting: HashMap<Key, Change>,
}

/// Compares the list of a snapshot with what is remembered. No file has to be
/// restored for that.
pub(crate) fn outdated(
    listing: &Listing,
    live: &Live,
    changed: &HashMap<Key, Change>,
    precision: i64,
    is_expected: &dyn Fn(&[u8]) -> bool,
) -> Outdated {
    let mut outdated = Outdated::default();
    if changed.is_empty() {
        return outdated;
    }
    for entry in listing.files() {
        let path = path_key(&entry.path);
        let Some(change) = changed.get(&path) else {
            continue;
        };
        // A mirror may keep what was deleted.
        let Some(now) = live.look(&entry.path) else {
            continue;
        };
        let is_caught_up =
            is_version(entry, &now, precision) || !is_older(entry, change, precision);
        if is_caught_up || is_expected(&entry.path) {
            continue;
        }
        outdated.waiting.insert(path, *change);
        if change.touched < live.began {
            let date = |time| Timestamp::from_nanosecond(i128::from(time)).unwrap_or_default();
            let (one, other) = (date(entry.modified), date(change.modified));
            let detail = format!("of {one:.0}, and the live one was of {other:.0} before");
            outdated.items.push(Item::new(&entry.path).with(detail));
        }
    }
    outdated
        .items
        .sort_by(|one, other| one.name.cmp(&other.name));
    outdated
}

fn is_older(entry: &Entry, change: &Change, precision: i64) -> bool {
    file_key(entry) == change.version || entry.modified < change.modified.saturating_sub(precision)
}
