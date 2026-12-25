//! What a snapshot leaves open, whatever is restored from it.

use crate::choose::Chosen;
use crate::record::{Key, path_key};
use crate::remark::{Item, Remark};
use crate::snapshot::{Kind, Listing, Snapshot};
use crate::text;

/// What a remark is about, to know it again. Digits do not count, so that the
/// dump of today is not another one than that of yesterday.
pub(crate) fn gaps(remark: &Remark) -> Vec<Key> {
    /// Another part of the same gap shows in every sample.
    const BY_KIND: [&str; 3] = ["falls_behind", "live_unreadable", "never_restored"];
    if !remark.is_told {
        return Vec::new();
    }
    if remark.items.is_empty() || BY_KIND.contains(&remark.kind) {
        return vec![path_key(remark.kind.as_bytes())];
    }
    let plain = |item: &Item| {
        let name: String = item
            .name
            .split(|character: char| character.is_ascii_digit())
            .collect();
        path_key(format!("{} {name}", remark.kind).as_bytes())
    };
    remark.items.iter().map(plain).collect()
}

/// Paths that were backed up and hold no file: a disk that was not mounted, for
/// example.
pub(crate) fn empty_roots(snapshot: &Snapshot, listing: &Listing) -> Vec<Remark> {
    if listing.all().0 == 0 {
        return vec![Remark::new(
            "no_files",
            "the newest snapshot holds no file at all",
        )];
    }
    let empty: Vec<Item> = snapshot
        .roots
        .iter()
        .filter(|root| !root.is_empty())
        .filter(|root| {
            !listing.files().any(|entry| {
                entry
                    .path
                    .strip_prefix(root.as_slice())
                    .is_some_and(|rest| rest.is_empty() || rest[0] == b'/')
            })
        })
        .map(|root| Item::new([b"/", root.as_slice()].concat()))
        .collect();
    if empty.is_empty() {
        return Vec::new();
    }
    vec![Remark::about(
        "empty_path",
        "paths of the backup without a single file in the newest snapshot",
        empty,
    )]
}

/// What this sample does not prove.
pub(crate) fn unproven(listing: &Listing, chosen: &Chosen) -> Vec<Remark> {
    let mut unproven = Vec::new();
    let (files, bytes) = listing.all();
    let left = files - chosen.files.len() as u64;
    if left > 0 {
        let left_bytes = bytes - chosen.bytes();
        let message = format!(
            "not restored this time: {}, {}",
            text::count(left, "file", "files"),
            text::size(left_bytes)
        );
        unproven.push(Remark::new("not_chosen", message).counted(left));
    }
    if !chosen.too_large.is_empty() {
        let remark = Remark::about(
            "too_large",
            "of these, files larger than --max-size, which no run will restore",
            chosen
                .too_large
                .iter()
                .map(|entry| Item::new(&entry.path).with(text::size(entry.size))),
        );
        unproven.push(remark.told());
    }
    let (links, special) = (listing.count(Kind::Link), listing.count(Kind::Special));
    if links + special > 0 {
        let mut parts = Vec::new();
        if links > 0 {
            parts.push(text::count(links, "symbolic link", "symbolic links"));
        }
        if special > 0 {
            parts.push(text::count(
                special,
                "device, pipe or socket",
                "devices, pipes and sockets",
            ));
        }
        let message = format!("not checked: {}", parts.join(", "));
        unproven.push(Remark::new("not_files", message).counted(links + special));
    }
    unproven.push(Remark::new(
        "metadata",
        "not checked: owners, permissions, extended attributes and empty directories",
    ));
    unproven
}
