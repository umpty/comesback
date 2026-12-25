//! The backup programs. Each one lists its snapshots and the files in them,
//! and restores.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use crate::children::{Children, Stop};
use crate::guard::Guard;
use crate::remark::Remark;
use crate::snapshot::{Entry, Listing, Series, Snapshot};

pub(crate) mod borg;
pub(crate) mod directory;
pub(crate) mod kopia;
mod newest;
pub(crate) mod restic;
pub(crate) mod tar;

/// What every call to a backup program needs.
#[derive(Debug)]
pub(crate) struct Tools<'a> {
    pub(crate) children: &'a Children,
    pub(crate) guard: &'a Guard,
}

/// The snapshots of a repository.
#[derive(Debug, Default)]
pub(crate) struct Inventory {
    pub(crate) series: Vec<Series>,
    /// Snapshots that could not be read, for example.
    pub(crate) problems: Vec<Remark>,
    pub(crate) notes: Vec<Remark>,
}

/// What to restore.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Choice<'a> {
    /// All files of a list, with the program restoring the snapshot as a whole.
    Everything,
    Files(&'a [&'a Entry]),
}

/// How a restore went, as far as the program tells.
#[derive(Debug, Default)]
pub(crate) struct Restored {
    /// Files the program itself reports as damaged, and what it says.
    pub(crate) damaged: HashMap<Box<[u8]>, String>,
    /// An error that names no file. Then every file is in doubt that cannot be
    /// compared with something else.
    pub(crate) trouble: Option<String>,
    pub(crate) took: Duration,
}

pub(crate) trait Source {
    /// The repository in words, without a password.
    fn name(&self) -> String;

    /// How far the time of a change can be from the real one in the list of this
    /// program, in nanoseconds: always less than this.
    fn precision(&self) -> i64;

    fn inventory(&self, tools: &Tools) -> Result<Inventory, Stop>;

    /// The files of a snapshot. Fails only when there is no answer at all.
    fn list(&self, snapshot: &Snapshot, tools: &Tools) -> Result<Listing, Stop>;

    /// Restores into `target`, where every file ends up below the path it has
    /// in the list.
    fn restore(
        &self,
        snapshot: &Snapshot,
        listing: &Listing,
        choice: Choice,
        target: &Path,
        tools: &Tools,
    ) -> Result<Restored, Stop>;

    /// The name a restored file has in the list. They differ when a name is not
    /// UTF-8 and the program cannot say so.
    fn listed_name<'a>(&self, restored: &'a [u8]) -> Cow<'a, [u8]>;

    /// Whether a path of this machine is the repository itself, which no backup
    /// is expected to hold.
    fn is_repository(&self, path: &Path) -> bool;

    /// Whether damage would show without anything to compare with.
    fn has_checksums(&self) -> bool {
        true
    }
}
