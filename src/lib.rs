//! Proves that a backup can be restored, by restoring it and checking the result.

#![forbid(unsafe_code)]

pub mod cli;

mod check;
mod children;
mod choose;
mod compare;
mod compressed;
mod coverage;
mod database;
mod demand;
mod estimate;
mod gaps;
mod guard;
mod history;
mod live;
mod outdated;
mod pattern;
mod record;
mod remark;
mod report;
mod size;
mod snapshot;
mod source;
mod text;
mod tree;
