//! How long a restore of everything takes.

use std::time::Duration;

use crate::report::FullRestore;

/// How long it takes to restore everything. The time to read the list is the
/// same for one file and for all, and the rest grows with the files or with the
/// bytes, whichever is worse.
pub(crate) fn full_restore(
    took: Duration,
    listed: Duration,
    done: (u64, u64),
    all: (u64, u64),
) -> Option<FullRestore> {
    let took = took.as_secs_f64();
    if done == all {
        return Some(FullRestore {
            seconds: Duration::try_from_secs_f64(took.ceil()).ok()?.as_secs(),
            measured: true,
        });
    }
    if done.0 == 0 || done.1 == 0 {
        return None;
    }
    let share = |all: u64, done: u64| {
        Duration::from_secs(all).as_secs_f64() / Duration::from_secs(done).as_secs_f64()
    };
    let fixed = listed.as_secs_f64().min(took * 0.9);
    // From an instant nothing can be told about hours.
    if took - fixed < 1.0 && share(done.1, all.1) < 0.1 {
        return None;
    }
    let whole = fixed + (took - fixed) * share(all.0, done.0).max(share(all.1, done.1));
    Some(FullRestore {
        seconds: Duration::try_from_secs_f64(whole.ceil()).ok()?.as_secs(),
        measured: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_restore_is_estimated_from_enough_only() {
        let seconds = Duration::from_secs;
        let estimate = |took, listed, done, all| {
            full_restore(seconds(took), seconds(listed), done, all)
                .map(|full| (full.seconds, full.measured))
        };
        assert_eq!(estimate(7, 1, (5, 50), (5, 50)), Some((7, true)));
        assert_eq!(estimate(12, 2, (10, 100), (100, 1000)), Some((102, false)));
        // Many small files or few large ones: the worse of the two counts.
        assert_eq!(estimate(12, 2, (10, 100), (20, 1000)), Some((102, false)));
        assert_eq!(estimate(12, 2, (10, 100), (100, 200)), Some((102, false)));
        assert_eq!(estimate(1, 1, (10, 100), (100, 10_000)), None);
        assert_eq!(estimate(5, 1, (1, 0), (10, 100)), None);
    }
}
