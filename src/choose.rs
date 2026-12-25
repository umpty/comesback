//! Which files are restored this time.

use crate::snapshot::Entry;

/// The most that a sample may hold.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    pub(crate) files: u64,
    pub(crate) bytes: u64,
}

#[derive(Debug, Default)]
pub(crate) struct Chosen<'a> {
    pub(crate) files: Vec<&'a Entry>,
    /// Files that no sample can hold.
    pub(crate) too_large: Vec<&'a Entry>,
}

impl Chosen<'_> {
    pub(crate) fn bytes(&self) -> u64 {
        self.files.iter().map(|entry| entry.size).sum()
    }
}

/// Picks files in an order that only the seed and their paths decide, so the
/// same seed picks the same files of a snapshot on every machine.
pub(crate) fn sample<'a>(
    files: impl Iterator<Item = &'a Entry>,
    seed: u64,
    limits: Limits,
) -> Chosen<'a> {
    let mut chosen = Chosen::default();
    let mut ranked = Vec::new();
    for entry in files {
        if entry.size > limits.bytes {
            chosen.too_large.push(entry);
        } else {
            ranked.push((rank(seed, &entry.path), entry));
        }
    }
    ranked.sort_unstable_by(|one, other| {
        one.0
            .cmp(&other.0)
            .then_with(|| one.1.path.cmp(&other.1.path))
    });
    let mut bytes = 0_u64;
    for (_, entry) in ranked {
        if chosen.files.len() as u64 == limits.files {
            break;
        }
        if bytes + entry.size <= limits.bytes {
            bytes += entry.size;
            chosen.files.push(entry);
        }
    }
    chosen
}

fn rank(seed: u64, path: &[u8]) -> [u8; 16] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&seed.to_le_bytes());
    hasher.update(path);
    let mut rank = [0; 16];
    hasher.finalize_xof().fill(&mut rank);
    rank
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::Kind;
    use crate::snapshot::tests::entry;

    fn names(chosen: &Chosen) -> Vec<String> {
        chosen
            .files
            .iter()
            .map(|entry| String::from_utf8_lossy(&entry.path).into_owned())
            .collect()
    }

    #[test]
    fn the_seed_decides_and_not_the_order_of_the_list() {
        let mut files: Vec<_> = (0..100)
            .map(|number| entry(&format!("f{number}"), Kind::File, 1))
            .collect();
        let limits = Limits {
            files: 10,
            bytes: 1000,
        };
        let one = names(&sample(files.iter(), 7, limits));
        files.reverse();
        assert_eq!(names(&sample(files.iter(), 7, limits)), one);
        assert_ne!(names(&sample(files.iter(), 8, limits)), one);
        assert_eq!(one.len(), 10);
    }

    #[test]
    fn stays_within_the_limits_and_names_what_never_fits() {
        let files = [
            entry("a", Kind::File, 60),
            entry("b", Kind::File, 60),
            entry("c", Kind::File, 30),
            entry("d", Kind::File, 101),
        ];
        for seed in 0..20 {
            let chosen = sample(
                files.iter(),
                seed,
                Limits {
                    files: 10,
                    bytes: 100,
                },
            );
            assert_eq!(chosen.files.len(), 2);
            assert_eq!(chosen.bytes(), 90);
            assert_eq!(chosen.too_large[0].path[..], *b"d");
        }
    }
}
