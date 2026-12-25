//! Sizes, durations and names, as people read and write them.

use std::borrow::Cow;
use std::fmt::Write;
use std::path::Path;
use std::time::Duration;

const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

/// Writes a name so that it cannot break a line or control a terminal.
///
/// Control characters, characters that reorder text and bytes that are not
/// UTF-8 are written as escapes, and a backslash is doubled so that the result
/// is unambiguous.
pub(crate) fn escape(name: &[u8]) -> String {
    let mut text = String::with_capacity(name.len());
    for chunk in name.utf8_chunks() {
        for character in chunk.valid().chars() {
            if character == '\\' || is_unsafe(character) {
                text.extend(character.escape_default());
            } else {
                text.push(character);
            }
        }
        for byte in chunk.invalid() {
            let _ = write!(text, "\\x{byte:02x}");
        }
    }
    text
}

/// A name with something in place of every byte that is not UTF-8. Backup
/// programs do this byte by byte.
pub(crate) fn replaced<'a>(name: &'a [u8], replacement: &str) -> Cow<'a, str> {
    if let Ok(name) = std::str::from_utf8(name) {
        return Cow::Borrowed(name);
    }
    let mut text = String::with_capacity(name.len());
    for chunk in name.utf8_chunks() {
        text.push_str(chunk.valid());
        text.extend(chunk.invalid().iter().map(|_| replacement));
    }
    Cow::Owned(text)
}

/// The path of this machine as `escape` writes it.
pub(crate) fn path(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    escape(path.as_os_str().as_bytes())
}

/// Makes a message of another program safe to print on one line, without the
/// passwords that addresses of repositories can hold.
pub(crate) fn message(text: &str) -> String {
    let mut line = String::new();
    for character in without_colours(text.trim()).chars() {
        match character {
            '\t' => line.push(' '),
            character if is_unsafe(character) => line.extend(character.escape_default()),
            character => line.push(character),
        }
    }
    without_password(&line)
}

/// Leaves out what programs send to a terminal to colour their messages.
fn without_colours(text: &str) -> String {
    let mut parts = text.split("\x1b[");
    let mut result = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let end = part.find(|character: char| ('@'..='~').contains(&character));
        result.push_str(end.map_or("", |end| &part[end + 1..]));
    }
    result
}

/// Replaces the password in every `scheme://user:password@host`.
pub(crate) fn without_password(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(position) = rest.find("://") {
        let (before, after) = rest.split_at(position + 3);
        result.push_str(before);
        let end = after
            .find(|character: char| {
                matches!(character, '/' | '?' | '#' | '"' | '\'') || character.is_whitespace()
            })
            .unwrap_or(after.len());
        let (authority, tail) = match after.rfind('@') {
            Some(at) if at > end && !after[..at].contains(char::is_whitespace) => {
                after.split_at(at)
            }
            _ => after.split_at(end),
        };
        let (secret, host) = match authority.rfind('@') {
            Some(at) => authority.split_at(at),
            None if tail.starts_with('@') => (authority, ""),
            None => ("", authority),
        };
        match secret.split_once(':') {
            Some((user, _)) => {
                result.push_str(user);
                result.push_str(":***");
            }
            None => result.push_str(secret),
        }
        result.push_str(host);
        rest = tail;
    }
    result.push_str(rest);
    result
}

pub(crate) fn is_unsafe(character: char) -> bool {
    character.is_control()
        || matches!(character, '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// A size such as `4.7 MiB`.
pub(crate) fn size(bytes: u64) -> String {
    let mut unit = 0;
    let mut divisor = 1_u64;
    while unit + 1 < UNITS.len() && bytes / divisor >= 1024 {
        divisor *= 1024;
        unit += 1;
    }
    if unit == 0 {
        return format!("{bytes} B");
    }
    let tenths = u128::from(bytes) * 10 / u128::from(divisor);
    if tenths >= 1000 {
        format!("{} {}", tenths / 10, UNITS[unit])
    } else {
        format!("{}.{} {}", tenths / 10, tenths % 10, UNITS[unit])
    }
}

/// Reads a size such as `4096`, `64K`, `1M` or `2 GiB`. Units are powers of 1024.
pub(crate) fn parse_size(text: &str) -> Result<u64, String> {
    let wrong = || format!("'{text}' is not a size such as 4096, 64K, 500M or 2G");
    let digits = text
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(digits);
    let number: u64 = number.parse().map_err(|_| wrong())?;
    let power = match unit.trim_start().to_ascii_uppercase().as_str() {
        "" | "B" => 0,
        "K" | "KIB" => 1,
        "M" | "MIB" => 2,
        "G" | "GIB" => 3,
        "T" | "TIB" => 4,
        _ => return Err(wrong()),
    };
    number.checked_mul(1024_u64.pow(power)).ok_or_else(wrong)
}

/// A duration in the unit that says enough, such as `14 s` or `5 h`.
pub(crate) fn duration(duration: Duration) -> String {
    let seconds = duration.as_secs();
    match seconds {
        0..120 => format!("{seconds} s"),
        120..7200 => format!("{} min", seconds / MINUTE),
        7200..172_800 => format!("{} h", seconds / HOUR),
        _ => format!("{} days", seconds / DAY),
    }
}

/// Reads a duration such as `90m`, `36h`, `2d` or `1w`.
pub(crate) fn parse_duration(text: &str) -> Result<Duration, String> {
    let wrong = || format!("'{text}' is not a duration such as 90m, 36h, 2d or 1w");
    let digits = text
        .find(|character: char| !character.is_ascii_digit())
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(digits);
    let number: u64 = number.parse().map_err(|_| wrong())?;
    let seconds = match unit {
        "s" => 1,
        "m" => MINUTE,
        "h" => HOUR,
        "d" => DAY,
        "w" => 7 * DAY,
        _ => return Err(wrong()),
    };
    number
        .checked_mul(seconds)
        .filter(|seconds| *seconds > 0 && *seconds <= 100 * 366 * DAY)
        .map(Duration::from_secs)
        .ok_or_else(wrong)
}

/// `1 file` or `12 files`.
pub(crate) fn count(number: u64, one: &str, many: &str) -> String {
    format!("{number} {}", if number == 1 { one } else { many })
}

/// A whole percentage that says 100 only when everything is there, and 0 only
/// when nothing is.
pub(crate) fn percent(part: u64, whole: u64) -> u64 {
    if part >= whole {
        return 100;
    }
    if part == 0 {
        return 0;
    }
    let percent = u128::from(part) * 100 / u128::from(whole);
    u64::try_from(percent).unwrap_or(99).clamp(1, 99)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_what_a_terminal_would_obey() {
        assert_eq!(escape("plain name é".as_bytes()), "plain name é");
        assert_eq!(escape(b"a\nb\x1b[31m"), "a\\nb\\u{1b}[31m");
        assert_eq!(escape(b"back\\slash"), "back\\\\slash");
        assert_eq!(escape("\u{202e}gpj.exe".as_bytes()), "\\u{202e}gpj.exe");
        assert_eq!(escape(b"a\xffb"), "a\\xffb");
        assert_eq!(message(" a\tb\x1bc\n"), "a b\\u{1b}c");
        assert_eq!(message("\x1b[1;31merror\x1b[0m: no\x1b["), "error: no");
    }

    #[test]
    fn hides_passwords_in_addresses() {
        for (text, safe) in [
            (
                "rest:https://me:geheim@host/x",
                "rest:https://me:***@host/x",
            ),
            (
                "open https://me:a/b@host/x: no",
                "open https://me:***@host/x: no",
            ),
            (
                "open \"https://me:p@host\" and ssh://me@host/a:b",
                "open \"https://me:***@host\" and ssh://me@host/a:b",
            ),
            ("https://host/path/a@b", "https://host/path/a@b"),
            ("no address", "no address"),
        ] {
            assert_eq!(without_password(text), safe);
        }
    }

    #[test]
    fn rounds_a_share_away_from_all_and_nothing() {
        assert_eq!(percent(0, 10), 0);
        assert_eq!(percent(1, 100_000), 1);
        assert_eq!(percent(99_999, 100_000), 99);
        assert_eq!(percent(100_000, 100_000), 100);
        assert_eq!(percent(0, 0), 100);
    }

    #[test]
    fn writes_and_reads_sizes() {
        for (bytes, text) in [
            (0, "0 B"),
            (1023, "1023 B"),
            (1024, "1.0 KiB"),
            (150 * 1024, "150 KiB"),
            (3 * 1024 * 1024 / 2, "1.5 MiB"),
            (u64::MAX, "16777215 TiB"),
        ] {
            assert_eq!(size(bytes), text);
        }
        assert_eq!(parse_size("4096"), Ok(4096));
        assert_eq!(parse_size("64K"), Ok(65536));
        assert_eq!(parse_size("2 GiB"), Ok(2 << 30));
        for wrong in ["", "K", "1.5M", "-1", "1X", "99999999999999T"] {
            assert!(parse_size(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn writes_and_reads_durations() {
        for (seconds, text) in [
            (0, "0 s"),
            (119, "119 s"),
            (120, "2 min"),
            (7200, "2 h"),
            (172_800, "2 days"),
        ] {
            assert_eq!(duration(Duration::from_secs(seconds)), text);
        }
        assert_eq!(parse_duration("36h"), Ok(Duration::from_hours(36)));
        assert_eq!(parse_duration("1w"), Ok(Duration::from_hours(168)));
        for wrong in ["", "5", "0d", "d", "1y", "1.5h", "99999999999999999w"] {
            assert!(parse_duration(wrong).is_err(), "{wrong}");
        }
    }

    proptest::proptest! {
        #[test]
        fn nothing_reaches_a_terminal_unescaped(name: Vec<u8>, text: String) {
            proptest::prop_assert!(!escape(&name).chars().any(is_unsafe));
            proptest::prop_assert!(!message(&text).chars().any(is_unsafe));
        }
    }
}
