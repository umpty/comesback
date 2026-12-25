//! Files below one directory, reached so that nothing in it leads outside.
//!
//! Every path is opened name by name from an open directory, and a symbolic
//! link on the way is an error.

use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags};
use rustix::io::Errno;

const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const PRIVATE_FILE: Mode = Mode::RUSR.union(Mode::WUSR);

/// A directory and everything below it.
#[derive(Debug)]
pub(crate) struct Tree {
    root: OwnedFd,
    last: Option<(Vec<u8>, OwnedFd)>,
}

/// One name found in a tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Found {
    pub(crate) path: Vec<u8>,
    pub(crate) is_file: bool,
}

impl Tree {
    /// Opens a directory that must not be a symbolic link itself.
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        Ok(Self {
            root: rustix::fs::open(path, DIRECTORY, Mode::empty())?,
            last: None,
        })
    }

    /// Opens a directory of the user, whose path may go through links.
    pub(crate) fn open_followed(path: &Path) -> io::Result<Self> {
        let flags = DIRECTORY.difference(OFlags::NOFOLLOW);
        Ok(Self {
            root: rustix::fs::open(path, flags, Mode::empty())?,
            last: None,
        })
    }

    /// Opens a file for reading. Pipes and devices are not waited for: look at
    /// the type of what is returned.
    pub(crate) fn file(&mut self, path: &[u8]) -> io::Result<File> {
        let (parent, name) = split(path);
        let parent = self.directory(parent, false)?;
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        Ok(File::from(rustix::fs::openat(
            parent,
            name,
            flags,
            Mode::empty(),
        )?))
    }

    /// The same in a tree of our own, where a file without permission to read
    /// it gets that permission.
    pub(crate) fn own_file(&mut self, path: &[u8]) -> io::Result<File> {
        match self.file(path) {
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                let (parent, name) = split(path);
                let parent = self.directory(parent, false)?;
                let stat = rustix::fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
                if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
                    return Err(error);
                }
                rustix::fs::chmodat(parent, name, PRIVATE_FILE, AtFlags::empty())?;
                self.file(path)
            }
            result => result,
        }
    }

    /// Creates the directories above a file.
    pub(crate) fn make_parents(&mut self, path: &[u8]) -> io::Result<()> {
        self.directory(split(path).0, true).map(drop)
    }

    /// Creates a file and the directories above it, for the owner only. A file
    /// that is there already is an error.
    pub(crate) fn create(&mut self, path: &[u8]) -> io::Result<File> {
        let (parent, name) = split(path);
        let parent = self.directory(parent, true)?;
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        Ok(File::from(rustix::fs::openat(
            parent,
            name,
            flags,
            PRIVATE_FILE,
        )?))
    }

    fn directory(&mut self, path: &[u8], create: bool) -> io::Result<&OwnedFd> {
        if path.is_empty() {
            return Ok(&self.root);
        }
        if self.last.as_ref().is_none_or(|(last, _)| last != path) {
            let mut open: Option<OwnedFd> = None;
            for name in path.split(|byte| *byte == b'/') {
                if name.is_empty() || name == b"." || name == b".." {
                    return Err(Errno::INVAL.into());
                }
                let name = OsStr::from_bytes(name);
                let parent = open.as_ref().unwrap_or(&self.root);
                if create {
                    match rustix::fs::mkdirat(parent, name, Mode::RWXU) {
                        Ok(()) | Err(Errno::EXIST) => {}
                        Err(error) => return Err(error.into()),
                    }
                }
                open = Some(rustix::fs::openat(parent, name, DIRECTORY, Mode::empty())?);
            }
            self.last = open.map(|open| (path.to_vec(), open));
        }
        match &self.last {
            Some((_, open)) => Ok(open),
            None => Ok(&self.root),
        }
    }

    /// Everything below the directory, without the directories themselves.
    /// Directories without permission to read them get that permission.
    pub(crate) fn own_files(&mut self) -> io::Result<Vec<Found>> {
        let mut found = Vec::new();
        let mut pending = vec![Vec::new()];
        while let Some(directory) = pending.pop() {
            let open = self.directory(&directory, false)?;
            for entry in Dir::read_from(open)? {
                let entry = entry?;
                let name = entry.file_name().to_bytes();
                if name == b"." || name == b".." {
                    continue;
                }
                let kind = kind(open, name, entry.file_type())?;
                let mut path = directory.clone();
                if !path.is_empty() {
                    path.push(b'/');
                }
                path.extend_from_slice(name);
                if kind == FileType::Directory {
                    make_usable(open, name)?;
                    pending.push(path);
                } else {
                    found.push(Found {
                        path,
                        is_file: kind == FileType::RegularFile,
                    });
                }
            }
        }
        Ok(found)
    }
}

fn split(path: &[u8]) -> (&[u8], &OsStr) {
    match path.iter().rposition(|byte| *byte == b'/') {
        Some(slash) => (&path[..slash], OsStr::from_bytes(&path[slash + 1..])),
        None => (&[], OsStr::from_bytes(path)),
    }
}

fn kind(directory: impl AsFd, name: &[u8], known: FileType) -> io::Result<FileType> {
    if known != FileType::Unknown {
        return Ok(known);
    }
    let stat = rustix::fs::statat(
        directory,
        OsStr::from_bytes(name),
        AtFlags::SYMLINK_NOFOLLOW,
    )?;
    Ok(FileType::from_raw_mode(stat.st_mode))
}

fn make_usable(parent: impl AsFd, name: &[u8]) -> io::Result<()> {
    let name = OsStr::from_bytes(name);
    let stat = rustix::fs::statat(&parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
    if FileType::from_raw_mode(stat.st_mode) == FileType::Directory
        && !Mode::from_raw_mode(stat.st_mode).contains(Mode::RWXU)
    {
        rustix::fs::chmodat(parent, name, Mode::RWXU, AtFlags::empty())?;
    }
    Ok(())
}

/// Removes a directory and everything in it, without following a link.
///
/// Directories in it are moved to the top before they are emptied, so the
/// depth of the tree does not matter.
pub(crate) fn remove(path: &Path) -> io::Result<()> {
    let root = match rustix::fs::open(path, DIRECTORY, Mode::empty()) {
        Err(Errno::NOENT) => return Ok(()),
        opened => opened?,
    };
    let mut moved = 0_u64;
    let mut pending = empty(&root, &root, &mut moved)?;
    while let Some(name) = pending.pop() {
        let directory = rustix::fs::openat(&root, &*name, DIRECTORY, Mode::empty())?;
        pending.extend(empty(&root, &directory, &mut moved)?);
        rustix::fs::unlinkat(&root, &*name, AtFlags::REMOVEDIR)?;
    }
    rustix::fs::rmdir(path)?;
    Ok(())
}

fn empty(root: &OwnedFd, directory: &OwnedFd, moved: &mut u64) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in Dir::read_from(directory)? {
        let entry = entry?;
        let name = entry.file_name().to_bytes();
        if name != b"." && name != b".." {
            names.push((name.to_vec(), kind(directory, name, entry.file_type())?));
        }
    }
    let mut directories = Vec::new();
    for (name, kind) in names {
        if kind == FileType::Directory {
            make_usable(directory, &name)?;
            let target = loop {
                *moved += 1;
                let target = format!("removed-{moved}");
                let free = rustix::fs::statat(root, &*target, AtFlags::SYMLINK_NOFOLLOW);
                if matches!(free, Err(Errno::NOENT)) {
                    break target;
                }
            };
            rustix::fs::renameat(directory, OsStr::from_bytes(&name), root, &*target)?;
            directories.push(target);
        } else {
            rustix::fs::unlinkat(directory, OsStr::from_bytes(&name), AtFlags::empty())?;
        }
    }
    Ok(directories)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::{Read, Write};
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn creates_and_reads_below_the_root() {
        let place = tempfile::tempdir().unwrap();
        let mut tree = Tree::open(place.path()).unwrap();
        tree.create(b"a/b/c").unwrap().write_all(b"text").unwrap();
        tree.create(b"a/b/d").unwrap();
        let mut text = String::new();
        tree.file(b"a/b/c")
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "text");
        assert!(tree.create(b"a/b/c").is_err());
        let mode = fs::metadata(place.path().join("a/b/c"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let mut names: Vec<_> = tree
            .own_files()
            .unwrap()
            .into_iter()
            .map(|found| found.path)
            .collect();
        names.sort();
        assert_eq!(names, [b"a/b/c".to_vec(), b"a/b/d".to_vec()]);
    }

    #[test]
    fn never_leaves_the_root() {
        let place = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("secret"), "x").unwrap();
        symlink(outside.path(), place.path().join("link")).unwrap();
        symlink(outside.path().join("secret"), place.path().join("file")).unwrap();
        let mut tree = Tree::open(place.path()).unwrap();
        for path in [
            &b"link/new"[..],
            b"../new",
            b"a/../../new",
            b"a//b",
            b"file",
        ] {
            assert!(tree.create(path).is_err());
        }
        assert!(tree.file(b"link/secret").is_err());
        assert!(tree.file(b"file").is_err());
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 1);
    }

    #[test]
    fn removes_what_a_plain_removal_cannot() {
        let place = tempfile::tempdir().unwrap();
        let outside = place.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("kept"), "x").unwrap();
        let root = place.path().join("root");
        fs::create_dir_all(root.join("locked/inner")).unwrap();
        fs::create_dir(root.join("removed-1")).unwrap();
        fs::write(root.join("locked/inner/file"), "x").unwrap();
        symlink(&outside, root.join("locked/link")).unwrap();
        for directory in ["locked/inner", "locked"] {
            fs::set_permissions(root.join(directory), fs::Permissions::from_mode(0o0)).unwrap();
        }
        let mut tree = Tree::open(&root).unwrap();
        for _ in 0..400 {
            let deep = tree.directory(b"deep", true).unwrap();
            rustix::fs::mkdirat(deep, "next", Mode::RWXU).unwrap();
            let next = rustix::fs::openat(deep, "next", DIRECTORY, Mode::empty()).unwrap();
            tree.last = Some((b"deep".to_vec(), next));
        }
        remove(&root).unwrap();
        assert!(!root.exists());
        assert!(outside.join("kept").exists());
        remove(&root).unwrap();
    }
}
