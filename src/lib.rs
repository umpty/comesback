//! Proves that a backup can be restored, by restoring it and checking the result.

#![forbid(unsafe_code)]

pub mod cli;

mod check;
mod children;
mod choose;
mod compare;
mod guard;
mod live;
mod pattern;
mod remark;
mod report;
mod snapshot;
mod source;
mod text;
mod tree;
