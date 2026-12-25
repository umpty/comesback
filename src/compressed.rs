//! Compressed files, read through the programs that made them.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek};

use crate::children::{Call, Children, Finished, Stop};

/// The program that unpacks a file that starts like this.
fn program(start: &[u8]) -> Option<&'static str> {
    const KNOWN: [(&[u8], &str); 4] = [
        (b"\x1f\x8b", "gzip"),
        (b"\x28\xb5\x2f\xfd", "zstd"),
        (b"\xfd7zXZ\0", "xz"),
        (b"BZh", "bzip2"),
    ];
    KNOWN
        .iter()
        .find(|(magic, _)| start.starts_with(magic))
        .map(|(_, program)| *program)
}

/// Hands the content of a file to `read`, unpacked when it is compressed. The
/// text is an error of the program that unpacks: the file is damaged or was
/// cut off.
pub(crate) fn read(
    file: &mut File,
    children: &Children,
    read: impl FnOnce(&mut (dyn BufRead + Send)) -> io::Result<()>,
) -> Result<Option<String>, Stop> {
    let failed = || Stop::io("cannot read a file");
    let mut start = Vec::new();
    file.by_ref()
        .take(8)
        .read_to_end(&mut start)
        .map_err(failed())?;
    file.rewind().map_err(failed())?;
    let Some(program) = program(&start) else {
        return read(&mut BufReader::with_capacity(1 << 16, file))
            .map(|()| None)
            .map_err(failed());
    };
    let finished: Finished =
        children.run(&Call::new(program)?.argument("-dc"), Some(file), read)?;
    Ok((!finished.status.success()).then(|| finished.explain(program)))
}

pub(crate) fn is_compressed(file: &mut File) -> io::Result<bool> {
    let mut start = Vec::new();
    file.by_ref().take(8).read_to_end(&mut start)?;
    file.rewind()?;
    Ok(program(&start).is_some())
}
