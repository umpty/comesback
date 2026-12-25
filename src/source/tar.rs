//! Tar archives, plain or compressed with gzip, bzip2, xz or zstd.

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::{File, Metadata};
use std::io::{self, BufRead, Read, Write};
use std::path::Path;
use std::rc::Rc;
use std::time::Instant;

use tar::{Archive, EntryType};

use super::newest::Place;
use super::{Choice, Inventory, Restored, Source, Tools};
use crate::children::Stop;
use crate::compressed;
use crate::remark::{Item, Remark};
use crate::snapshot::{Entry, Kind, Listing, Snapshot, Twice, clean, series};
use crate::text;
use crate::tree::Tree;

const SECOND: i64 = 1_000_000_000;
const BLOCK: u64 = 512;
/// Two blocks of zeros say that nothing is missing at the end.
const END: u64 = 2 * BLOCK;

#[derive(Debug)]
pub(crate) struct Tar {
    place: Place,
    /// Whether the last archive was compressed, with a checksum of its own.
    compressed: Cell<bool>,
}

/// One member of an archive, before its content.
struct Member<'a> {
    /// The place in the archive, from 0.
    number: u64,
    path: Vec<u8>,
    kind: EntryType,
    link: Option<Vec<u8>>,
    size: u64,
    modified: i64,
    /// A form of sparse file that hides its real name and its holes.
    is_packed: bool,
    content: &'a mut dyn Read,
}

impl Tar {
    pub(crate) fn new(archive: Option<OsString>) -> Result<Self, Stop> {
        Ok(Self {
            place: Place::new(archive, "archive")?,
            compressed: Cell::new(false),
        })
    }

    /// Reads an archive to its end. The text says what is wrong with it.
    fn read(
        &self,
        snapshot: &Snapshot,
        tools: &Tools,
        mut visit: impl FnMut(Member) -> io::Result<()>,
    ) -> Result<Option<String>, Stop> {
        let failed = || {
            Stop::io(format!(
                "cannot read {}",
                text::escape(snapshot.id.as_bytes())
            ))
        };
        let mut file = File::open(&snapshot.handle).map_err(failed())?;
        self.compressed
            .set(compressed::is_compressed(&mut file).map_err(failed())?);
        let mut wrong = None;
        let unpacked = compressed::read(&mut file, tools.children, |input| {
            wrong = members(input, &mut |member| {
                tools
                    .children
                    .go_on()
                    .map_err(|stop| io::Error::other(stop.to_string()))?;
                visit(member)
            })
            .map_err(|error| format!("the archive cannot be read to its end: {error}"))
            .err();
            Ok(())
        })?;
        tools.children.go_on()?;
        Ok(match (wrong, unpacked) {
            (Some(wrong), Some(unpacked)) => Some(format!("{wrong}. {unpacked}")),
            (wrong, unpacked) => wrong.or(unpacked),
        })
    }
}

/// Whether an archive is there to its end. The error says what is wrong.
pub(crate) fn read_to_end(input: &mut dyn BufRead) -> io::Result<()> {
    members(input, &mut |_| Ok(()))
}

/// Counts what was read.
struct Counted<R> {
    inner: R,
    read: Rc<Cell<u64>>,
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.read.set(self.read.get() + count as u64);
        Ok(count)
    }
}

/// Visits every member, and checks that the archive ends where it should: one
/// that was cut off between two members looks complete to tar.
fn members(
    input: &mut dyn BufRead,
    visit: &mut dyn FnMut(Member) -> io::Result<()>,
) -> io::Result<()> {
    let read = Rc::new(Cell::new(0));
    let mut archive = Archive::new(Counted {
        inner: input,
        read: Rc::clone(&read),
    });
    let mut end = 0;
    for (number, entry) in (0..).zip(archive.entries()?) {
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        let mut is_packed = false;
        let mut path = entry.path_bytes().into_owned();
        let mut size = entry.size();
        if let Some(extensions) = entry.pax_extensions()? {
            for extension in extensions.flatten() {
                match extension.key_bytes() {
                    b"GNU.sparse.name" => {
                        is_packed = true;
                        path = extension.value_bytes().to_vec();
                    }
                    b"GNU.sparse.realsize" | b"GNU.sparse.size" => {
                        is_packed = true;
                        size = extension
                            .value()
                            .ok()
                            .and_then(|value| value.parse().ok())
                            .unwrap_or(size);
                    }
                    _ => {}
                }
            }
        }
        let seconds = entry
            .header()
            .mtime()
            .ok()
            .and_then(|time| i64::try_from(time).ok())
            .unwrap_or(0);
        let link = entry.link_name_bytes().map(Cow::into_owned);
        let modified = seconds.saturating_mul(SECOND);
        visit(Member {
            number,
            path,
            kind,
            link,
            size,
            modified,
            is_packed,
            content: &mut entry,
        })?;
        io::copy(&mut entry, &mut io::sink())?;
        end = read.get().next_multiple_of(BLOCK);
    }
    io::copy(&mut archive.into_inner(), &mut io::sink())?;
    if read.get() < end + END {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "its end is missing, so it was cut off or is still being written",
        ));
    }
    Ok(())
}

impl Source for Tar {
    fn name(&self) -> String {
        self.place.name()
    }

    fn precision(&self) -> i64 {
        SECOND
    }

    fn inventory(&self, _: &Tools) -> Result<Inventory, Stop> {
        Ok(Inventory {
            series: series(self.place.find(Metadata::is_file)?),
            ..Inventory::default()
        })
    }

    fn list(&self, snapshot: &Snapshot, tools: &Tools) -> Result<Listing, Stop> {
        let mut raw: Vec<Entry> = Vec::new();
        // Which member holds the content of a path, for hard links to it.
        let mut contents: HashMap<Box<[u8]>, (u64, u64)> = HashMap::new();
        let mut packed = Vec::new();
        let wrong = self.read(snapshot, tools, |member| {
            let (mut kind, mut number, mut size) = (kind(member.kind), member.number, member.size);
            if member.kind == EntryType::XGlobalHeader {
                return Ok(());
            }
            if member.is_packed {
                packed.push(Item::new(&member.path));
                kind = Kind::Apart;
            }
            if member.kind == EntryType::Link {
                let target = member.link.as_deref().and_then(clean);
                match target.and_then(|target| contents.get(&target)) {
                    Some(content) => (number, size) = *content,
                    None => kind = Kind::Link,
                }
            }
            if let (Kind::File, Some(path)) = (kind, clean(&member.path)) {
                contents.insert(path, (number, size));
            }
            raw.push(Entry {
                path: member.path.into(),
                kind,
                size,
                modified: member.modified,
                object: Some(number.to_string().into()),
            });
            Ok(())
        })?;
        let mut listing = Listing::new(raw, Twice::LastWins);
        if let Some(wrong) = wrong {
            listing.complete = false;
            listing.problems.push(Remark::new("unreadable_list", wrong));
        }
        if !packed.is_empty() {
            let remark = Remark::about(
                "sparse",
                "sparse files in the format of pax, which are not unpacked here",
                packed,
            );
            listing.notes.push(remark.told());
        }
        Ok(listing)
    }

    fn restore(
        &self,
        snapshot: &Snapshot,
        listing: &Listing,
        choice: Choice,
        target: &Path,
        tools: &Tools,
    ) -> Result<Restored, Stop> {
        let all: Vec<&Entry>;
        let files = match choice {
            Choice::Everything => {
                all = listing.files().collect();
                &all[..]
            }
            Choice::Files(files) => files,
        };
        let mut wanted: HashMap<u64, Vec<&Entry>> = HashMap::new();
        for entry in files {
            let number = entry
                .object
                .as_ref()
                .and_then(|number| number.parse().ok())
                .unwrap_or(u64::MAX);
            wanted.entry(number).or_default().push(entry);
        }
        let mut tree =
            Tree::open(target).map_err(Stop::io("cannot open the directory to restore into"))?;
        let mut restored = Restored::default();
        let started = Instant::now();
        restored.trouble = self.read(snapshot, tools, |member| {
            let Some(entries) = wanted.get(&member.number) else {
                return Ok(());
            };
            let mut copies = Vec::new();
            for entry in entries {
                copies.push(tree.create(&entry.path)?);
            }
            io::copy(member.content, &mut Everywhere(&mut copies))?;
            copies.iter_mut().try_for_each(Write::flush)
        })?;
        restored.took = started.elapsed();
        Ok(restored)
    }

    fn listed_name<'a>(&self, restored: &'a [u8]) -> Cow<'a, [u8]> {
        Cow::Borrowed(restored)
    }

    fn is_repository(&self, path: &Path) -> bool {
        self.place.matches(path)
    }

    fn has_checksums(&self) -> bool {
        self.compressed.get()
    }
}

/// Writes the same into several files.
struct Everywhere<'a>(&'a mut [File]);

impl Write for Everywhere<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .iter_mut()
            .try_for_each(|file| file.write_all(bytes))?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn kind(kind: EntryType) -> Kind {
    /// A directory in an incremental archive of GNU tar.
    const DUMPED: u8 = b'D';
    match kind {
        EntryType::Regular | EntryType::Continuous | EntryType::GNUSparse | EntryType::Link => {
            Kind::File
        }
        EntryType::Directory => Kind::Directory,
        EntryType::Symlink => Kind::Link,
        kind if kind.as_byte() == DUMPED => Kind::Directory,
        _ => Kind::Special,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn archive(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (name, content) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_cksum();
            builder.append_data(&mut header, name, *content).unwrap();
        }
        builder.into_inner().unwrap()
    }

    fn names(bytes: &[u8]) -> io::Result<usize> {
        let mut count = 0;
        members(&mut &*bytes, &mut |_| {
            count += 1;
            Ok(())
        })
        .map(|()| count)
    }

    #[test]
    fn an_archive_that_was_cut_off_anywhere_is_not_complete() {
        for content in [&b"text"[..], &[0; 512], &[0; 2000], b""] {
            let bytes = archive(&[("one", content), ("two", content)]);
            assert_eq!(names(&bytes).unwrap(), 2);
            for length in (0..bytes.len()).step_by(256) {
                assert!(
                    names(&bytes[..length]).is_err(),
                    "{length} of {} bytes",
                    bytes.len()
                );
            }
        }
        assert_eq!(names(&[0; 10240]).unwrap(), 0);
    }

    proptest::proptest! {
        #[test]
        fn damage_anywhere_is_no_panic(position in 0_usize..3072, byte: u8, end in 0_usize..3072) {
            let mut bytes = archive(&[("one", b"text"), ("two", &[7; 600])]);
            let position = position % bytes.len();
            bytes[position] = byte;
            let _ = names(&bytes);
            let _ = names(&bytes[..end.min(bytes.len())]);
        }
    }
}
