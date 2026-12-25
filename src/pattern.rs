//! Patterns for paths and for names of series.

use crate::text;

/// A pattern over paths. `*` and `?` stay within one name, `**` crosses
/// directories, and `\` takes the next character literally. A pattern that
/// matches a directory covers everything in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pattern {
    written: String,
    parts: Vec<Part>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Part {
    Byte(u8),
    /// One character other than a slash.
    One,
    /// Any number of characters other than a slash.
    Name,
    /// Any number of characters.
    Any,
}

impl Pattern {
    /// Reads a pattern for paths. A slash at the start or the end means nothing.
    pub(crate) fn path(written: &str) -> Result<Self, String> {
        let inner = written.trim_start_matches('/');
        let inner = inner.trim_end_matches('/');
        if inner.is_empty() {
            return Err(format!("'{}' matches no path", text::message(written)));
        }
        let mut parts = Vec::new();
        let mut bytes = inner.bytes().peekable();
        while let Some(byte) = bytes.next() {
            parts.push(match byte {
                b'\\' => Part::Byte(
                    bytes
                        .next()
                        .ok_or("a pattern cannot end with a backslash")?,
                ),
                b'?' => Part::One,
                b'*' if bytes.peek() == Some(&b'*') => {
                    bytes.next();
                    if bytes.peek() == Some(&b'/')
                        && parts.last().is_none_or(|part| *part == Part::Byte(b'/'))
                    {
                        bytes.next();
                    }
                    Part::Any
                }
                b'*' => Part::Name,
                byte => Part::Byte(byte),
            });
        }
        Ok(Self {
            written: written.to_owned(),
            parts,
        })
    }

    /// Reads a pattern for names of series, where `*` matches anything.
    #[expect(
        clippy::unnecessary_wraps,
        reason = "the parser of an option returns a result"
    )]
    pub(crate) fn series(written: &str) -> Result<Self, String> {
        let parts = written
            .bytes()
            .map(|byte| {
                if byte == b'*' {
                    Part::Any
                } else {
                    Part::Byte(byte)
                }
            })
            .collect();
        Ok(Self {
            written: written.to_owned(),
            parts,
        })
    }

    pub(crate) fn written(&self) -> &str {
        &self.written
    }

    /// Whether the whole text matches.
    pub(crate) fn matches(&self, text: &[u8]) -> bool {
        self.lengths(text).last() == Some(&true)
    }

    /// Whether the path or a directory above it matches.
    pub(crate) fn covers(&self, path: &[u8]) -> bool {
        let lengths = self.lengths(path);
        lengths.last() == Some(&true)
            || path
                .iter()
                .zip(&lengths)
                .any(|(byte, matched)| *byte == b'/' && *matched)
    }

    /// For every length, whether that much of the text matches.
    fn lengths(&self, text: &[u8]) -> Vec<bool> {
        let begins = beginnings(text);
        let mut reached = vec![false; text.len() + 1];
        reached[0] = true;
        for part in &self.parts {
            let mut before = reached[0];
            let mut open = before;
            reached[0] = before && matches!(part, Part::Name | Part::Any);
            for (index, byte) in text.iter().enumerate() {
                let here = reached[index + 1];
                reached[index + 1] = match part {
                    Part::Byte(wanted) => before && byte == wanted,
                    Part::One => {
                        before && *byte != b'/' && begins[index] || reached[index] && !begins[index]
                    }
                    Part::Name => {
                        open = open && *byte != b'/' || here;
                        open
                    }
                    Part::Any => {
                        open |= here;
                        open
                    }
                };
                before = here;
            }
        }
        reached
    }
}

/// For every byte, whether a character begins there. A byte that is not UTF-8
/// counts as one.
fn beginnings(text: &[u8]) -> Vec<bool> {
    let mut begins = Vec::with_capacity(text.len());
    for chunk in text.utf8_chunks() {
        for character in chunk.valid().chars() {
            begins.extend((0..character.len_utf8()).map(|byte| byte == 0));
        }
        begins.extend(chunk.invalid().iter().map(|_| true));
    }
    begins
}

/// Writes a path as a pattern that matches it. A question mark stands for what
/// cannot be written.
pub(crate) fn of(path: &[u8]) -> String {
    let mut pattern = String::with_capacity(path.len());
    for chunk in path.utf8_chunks() {
        for character in chunk.valid().chars() {
            match character {
                '*' | '?' | '\\' => pattern.extend(['\\', character]),
                character if text::is_unsafe(character) => pattern.push('?'),
                character => pattern.push(character),
            }
        }
        pattern.extend(chunk.invalid().iter().map(|_| '?'));
    }
    pattern
}

/// Makes a pattern ready to be pasted into a shell.
pub(crate) fn quoted(pattern: &str) -> String {
    let is_plain = |character: char| character.is_alphanumeric() || "/._-+,:@%".contains(character);
    if pattern.chars().all(is_plain) {
        pattern.to_owned()
    } else {
        format!("'{}'", pattern.replace('\'', r"'\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(pattern: &str) -> Pattern {
        Pattern::path(pattern).unwrap()
    }

    #[test]
    fn stars_stay_within_a_name() {
        assert!(path("/srv/*.dump").matches(b"srv/a.dump"));
        assert!(!path("srv/*.dump").matches(b"srv/b/a.dump"));
        assert!(path("srv/**/*.dump").matches(b"srv/b/c/a.dump"));
        assert!(path("srv/**/*.dump").matches(b"srv/a.dump"));
        assert!(path("**/*.iso").matches(b"a.iso"));
        assert!(path("a?c").matches(b"abc"));
        assert!(path("a?c").matches("aéc".as_bytes()));
        assert!(!path("a?c").matches(b"a/c"));
        assert!(!path("a?c").matches(b"ac"));
        assert!(path(r"a\*").matches(b"a*"));
        assert!(!path(r"a\*").matches(b"ab"));
        assert!(path("a*b*c").matches(b"a1b2b3c"));
        assert!(!path("a*b*c").matches(b"a1b2b3"));
    }

    #[test]
    fn a_directory_covers_what_is_in_it() {
        let pattern = path("/home/*/.cache/");
        assert!(pattern.covers(b"home/ann/.cache"));
        assert!(pattern.covers(b"home/ann/.cache/a/b"));
        assert!(!pattern.covers(b"home/ann/.cached/a"));
        assert!(!pattern.covers(b"home/ann"));
    }

    #[test]
    fn refuses_patterns_that_match_nothing() {
        assert!(Pattern::path("").is_err());
        assert!(Pattern::path("//").is_err());
        assert!(Pattern::path("a\\").is_err());
    }

    #[test]
    fn a_series_star_matches_anything() {
        let pattern = Pattern::series("web*:/home*").unwrap();
        assert!(pattern.matches(b"web1:/home/ann"));
        assert!(!pattern.matches(b"db:/home"));
    }

    #[test]
    fn quoted_paths_match_themselves() {
        let quoted = |path: &[u8]| quoted(&of(path));
        assert_eq!(quoted(b"/srv/data"), "/srv/data");
        assert_eq!(quoted(b"/srv/my *files"), r"'/srv/my \*files'");
        assert_eq!(quoted(b"/it's"), r"'/it'\''s'");
        for name in [&b"srv/my *files?"[..], b"srv/back\\slash"] {
            let written = quoted(name);
            assert!(path(written.trim_matches('\'')).matches(name), "{written}");
        }
    }

    proptest::proptest! {
        #[test]
        fn the_pattern_of_a_path_matches_it(name: Vec<u8>) {
            let clean: Vec<u8> = name.into_iter().filter(|byte| !b"/\0".contains(byte)).collect();
            proptest::prop_assume!(!clean.is_empty());
            let pattern = of(&clean);
            proptest::prop_assert!(path(&pattern).matches(&clean), "{pattern}");
        }
    }
}
