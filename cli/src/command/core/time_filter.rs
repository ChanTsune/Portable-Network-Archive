//! This module provides time-based filtering functionality for files.
//! It includes structs for defining time filters and applying them to file metadata.
use std::ops::{Bound, RangeBounds};
use std::time::SystemTime;

use crate::cli::MissingTimePolicy;

/// Build a range with strict boundaries from a `(newer, older)` pair.
///
/// - `newer = Some(t)` becomes `Bound::Excluded(t)` as the start bound
/// - `newer = None`    becomes `Bound::Unbounded` as the start bound
/// - `older = Some(t)` becomes `Bound::Excluded(t)` as the end bound
/// - `older = None`    becomes `Bound::Unbounded` as the end bound
///
/// An inverted pair (newer later than older) is permitted and matches no
/// present timestamp, preserving the legacy behavior where an inverted
/// `(newer, older)` pair silently matches no entry.
pub(crate) fn strict_range(
    newer: Option<SystemTime>,
    older: Option<SystemTime>,
) -> (Bound<SystemTime>, Bound<SystemTime>) {
    (
        newer.map_or(Bound::Unbounded, Bound::Excluded),
        older.map_or(Bound::Unbounded, Bound::Excluded),
    )
}

/// Represents a filter based on time, composing a range of timestamps with a
/// fallback policy for entries missing the compared timestamp.
///
/// The range may be any type implementing [`RangeBounds<SystemTime>`], such
/// as a `(Bound<SystemTime>, Bound<SystemTime>)` pair or a standard range
/// type. An inverted range matches no present timestamp; the missing
/// policy still applies to entries without a timestamp.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TimeFilter<R> {
    range: R,
    missing_policy: MissingTimePolicy,
}

impl<R: RangeBounds<SystemTime>> TimeFilter<R> {
    /// Build a filter from a range and a missing-timestamp policy.
    #[inline]
    pub(crate) fn new(range: R, missing_policy: MissingTimePolicy) -> Self {
        Self {
            range,
            missing_policy,
        }
    }

    /// Determines whether a given timestamp passes this filter's constraints.
    fn matches(&self, time: Option<SystemTime>) -> bool {
        let time = match time {
            Some(t) => t,
            None => {
                // The missing-time policy only applies when there is an
                // actual bound to compare against; an unbounded range
                // accepts every entry.
                if matches!(self.range.start_bound(), Bound::Unbounded)
                    && matches!(self.range.end_bound(), Bound::Unbounded)
                {
                    return true;
                }
                match &self.missing_policy {
                    MissingTimePolicy::Include => return true,
                    MissingTimePolicy::Exclude => return false,
                    MissingTimePolicy::Assume(t) => *t,
                }
            }
        };
        self.range.contains(&time)
    }
}

/// Represents a set of time filters for creation time (`ctime`) and modification time (`mtime`).
///
/// Both filters share the same range type `R`, which defaults to a
/// `(Bound<SystemTime>, Bound<SystemTime>)` pair so that existing
/// annotations naming plain `TimeFilters` keep referring to the range type
/// built from CLI options.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TimeFilters<R = (Bound<SystemTime>, Bound<SystemTime>)> {
    /// A `TimeFilter` for the creation time of a file.
    pub(crate) ctime: TimeFilter<R>,
    /// A `TimeFilter` for the modification time of a file.
    pub(crate) mtime: TimeFilter<R>,
}

impl<R: RangeBounds<SystemTime>> TimeFilters<R> {
    /// Returns `true` if the given times pass both the ctime and mtime filters.
    pub(crate) fn matches(
        &self,
        fs_ctime: Option<SystemTime>,
        fs_mtime: Option<SystemTime>,
    ) -> bool {
        self.ctime.matches(fs_ctime) && self.mtime.matches(fs_mtime)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn now() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(3600)
    }

    fn past() -> SystemTime {
        SystemTime::UNIX_EPOCH
    }

    fn future() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(7200)
    }

    #[test]
    fn included_bounds_accept_equal_times() {
        let filter = TimeFilter::new(
            (Bound::Included(past()), Bound::Included(future())),
            MissingTimePolicy::Exclude,
        );
        assert!(filter.matches(Some(past())));
        assert!(filter.matches(Some(now())));
        assert!(filter.matches(Some(future())));
    }

    #[test]
    fn excluded_bounds_reject_equal_times() {
        let filter = TimeFilter::new(
            strict_range(Some(past()), Some(future())),
            MissingTimePolicy::Exclude,
        );
        assert!(!filter.matches(Some(past())));
        assert!(filter.matches(Some(now())));
        assert!(!filter.matches(Some(future())));
    }

    #[test]
    fn inverted_range_rejects_all_times() {
        let filter = TimeFilter::new(
            (Bound::Excluded(future()), Bound::Excluded(past())),
            MissingTimePolicy::Include,
        );
        assert!(!filter.matches(Some(past())));
        assert!(!filter.matches(Some(now())));
        assert!(!filter.matches(Some(future())));
    }

    #[test]
    fn standard_range_types_are_accepted() {
        let filter = TimeFilter::new(past()..future(), MissingTimePolicy::Exclude);
        assert!(filter.matches(Some(past())));
        assert!(filter.matches(Some(now())));
        assert!(!filter.matches(Some(future())));
        let unbounded = TimeFilter::new(.., MissingTimePolicy::Exclude);
        assert!(unbounded.matches(None));
        assert!(unbounded.matches(Some(now())));
    }

    #[test]
    fn test_matches_no_filters() {
        let filters = TimeFilters {
            ctime: TimeFilter::new(strict_range(None, None), MissingTimePolicy::Include),
            mtime: TimeFilter::new(strict_range(None, None), MissingTimePolicy::Include),
        };
        assert!(filters.matches(Some(now()), Some(now())));
        assert!(filters.matches(None, None));
    }

    #[test]
    fn test_matches_newer_ctime() {
        // Case 1: newer_ctime is set, fs_ctime is older -> should not retain
        let filters = TimeFilters {
            ctime: TimeFilter::new(strict_range(Some(now()), None), MissingTimePolicy::Include),
            mtime: TimeFilter::new(strict_range(None, None), MissingTimePolicy::Include),
        };
        assert!(!filters.matches(Some(past()), Some(now())));

        // Case 2: newer_ctime is set, fs_ctime is newer -> should retain
        let filters = TimeFilters {
            ctime: TimeFilter::new(strict_range(Some(past()), None), MissingTimePolicy::Include),
            mtime: TimeFilter::new(strict_range(None, None), MissingTimePolicy::Include),
        };
        assert!(filters.matches(Some(now()), Some(now())));

        // Case 3: newer_ctime is set, fs_ctime is None -> should retain
        let filters = TimeFilters {
            ctime: TimeFilter::new(strict_range(Some(now()), None), MissingTimePolicy::Include),
            mtime: TimeFilter::new(strict_range(None, None), MissingTimePolicy::Include),
        };
        assert!(filters.matches(None, Some(now())));
    }

    #[test]
    fn test_matches_older_ctime() {
        // Case 1: older_ctime is set, fs_ctime is newer -> should not retain
        let filters = TimeFilters {
            ctime: TimeFilter::new(strict_range(None, Some(now())), MissingTimePolicy::Include),
            mtime: TimeFilter::new(strict_range(None, None), MissingTimePolicy::Include),
        };
        assert!(!filters.matches(Some(future()), Some(now())));

        // Case 2: older_ctime is set, fs_ctime is older -> should retain
        let filters = TimeFilters {
            ctime: TimeFilter::new(
                strict_range(None, Some(future())),
                MissingTimePolicy::Include,
            ),
            mtime: TimeFilter::new(strict_range(None, None), MissingTimePolicy::Include),
        };
        assert!(filters.matches(Some(now()), Some(now())));

        // Case 3: older_ctime is set, fs_ctime is None -> should retain
        let filters = TimeFilters {
            ctime: TimeFilter::new(strict_range(None, Some(now())), MissingTimePolicy::Include),
            mtime: TimeFilter::new(strict_range(None, None), MissingTimePolicy::Include),
        };
        assert!(filters.matches(None, Some(now())));
    }

    #[test]
    fn test_matches_newer_mtime() {
        // Case 1: newer_mtime is set, fs_mtime is older -> should not retain
        let filters = TimeFilters {
            ctime: TimeFilter::new(strict_range(None, None), MissingTimePolicy::Include),
            mtime: TimeFilter::new(strict_range(Some(now()), None), MissingTimePolicy::Include),
        };
        assert!(!filters.matches(Some(now()), Some(past())));

        // Case 2: newer_mtime is set, fs_mtime is newer -> should retain
        let filters = TimeFilters {
            ctime: TimeFilter::new(strict_range(None, None), MissingTimePolicy::Include),
            mtime: TimeFilter::new(strict_range(Some(past()), None), MissingTimePolicy::Include),
        };
        assert!(filters.matches(Some(now()), Some(now())));

        // Case 3: newer_mtime is set, fs_mtime is None -> should retain
        let filters = TimeFilters {
            ctime: TimeFilter::new(strict_range(None, None), MissingTimePolicy::Include),
            mtime: TimeFilter::new(strict_range(Some(now()), None), MissingTimePolicy::Include),
        };
        assert!(filters.matches(Some(now()), None));
    }

    #[test]
    fn test_matches_older_mtime() {
        // Case 1: older_mtime is set, fs_mtime is newer -> should not retain
        let filters = TimeFilters {
            ctime: TimeFilter::new(strict_range(None, None), MissingTimePolicy::Include),
            mtime: TimeFilter::new(strict_range(None, Some(now())), MissingTimePolicy::Include),
        };
        assert!(!filters.matches(Some(now()), Some(future())));

        // Case 2: older_mtime is set, fs_mtime is older -> should retain
        let filters = TimeFilters {
            ctime: TimeFilter::new(strict_range(None, None), MissingTimePolicy::Include),
            mtime: TimeFilter::new(
                strict_range(None, Some(future())),
                MissingTimePolicy::Include,
            ),
        };
        assert!(filters.matches(Some(now()), Some(now())));

        // Case 3: older_mtime is set, fs_mtime is None -> should retain
        let filters = TimeFilters {
            ctime: TimeFilter::new(strict_range(None, None), MissingTimePolicy::Include),
            mtime: TimeFilter::new(strict_range(None, Some(now())), MissingTimePolicy::Include),
        };
        assert!(filters.matches(Some(now()), None));
    }

    #[test]
    fn test_matches_all_filters_retain() {
        let filters = TimeFilters {
            ctime: TimeFilter::new(
                strict_range(Some(past()), Some(future())),
                MissingTimePolicy::Include,
            ),
            mtime: TimeFilter::new(
                strict_range(Some(past()), Some(future())),
                MissingTimePolicy::Include,
            ),
        };
        assert!(filters.matches(Some(now()), Some(now())));
    }

    #[test]
    fn test_matches_all_filters_not_retain_ctime() {
        // newer_ctime fails
        let filters = TimeFilters {
            ctime: TimeFilter::new(
                strict_range(Some(now()), Some(future())),
                MissingTimePolicy::Include,
            ),
            mtime: TimeFilter::new(
                strict_range(Some(past()), Some(future())),
                MissingTimePolicy::Include,
            ),
        };
        assert!(!filters.matches(Some(past()), Some(now())));

        // older_ctime fails
        let filters = TimeFilters {
            ctime: TimeFilter::new(
                strict_range(Some(past()), Some(now())),
                MissingTimePolicy::Include,
            ),
            mtime: TimeFilter::new(
                strict_range(Some(past()), Some(future())),
                MissingTimePolicy::Include,
            ),
        };
        assert!(!filters.matches(Some(future()), Some(now())));
    }

    #[test]
    fn test_matches_all_filters_not_retain_mtime() {
        // newer_mtime fails
        let filters = TimeFilters {
            ctime: TimeFilter::new(
                strict_range(Some(past()), Some(future())),
                MissingTimePolicy::Include,
            ),
            mtime: TimeFilter::new(
                strict_range(Some(now()), Some(future())),
                MissingTimePolicy::Include,
            ),
        };
        assert!(!filters.matches(Some(now()), Some(past())));

        // older_mtime fails
        let filters = TimeFilters {
            ctime: TimeFilter::new(
                strict_range(Some(past()), Some(future())),
                MissingTimePolicy::Include,
            ),
            mtime: TimeFilter::new(
                strict_range(Some(past()), Some(now())),
                MissingTimePolicy::Include,
            ),
        };
        assert!(!filters.matches(Some(now()), Some(future())));
    }

    #[test]
    fn test_matches_mixed_filters_and_none_fs_times() {
        // newer_ctime set, fs_ctime is None
        let filters = TimeFilters {
            ctime: TimeFilter::new(strict_range(Some(now()), None), MissingTimePolicy::Include),
            mtime: TimeFilter::new(strict_range(None, None), MissingTimePolicy::Include),
        };
        assert!(filters.matches(None, Some(now())));

        // older_ctime set, fs_ctime is None
        let filters = TimeFilters {
            ctime: TimeFilter::new(strict_range(None, Some(now())), MissingTimePolicy::Include),
            mtime: TimeFilter::new(strict_range(None, None), MissingTimePolicy::Include),
        };
        assert!(filters.matches(None, Some(now())));

        // newer_mtime set, fs_mtime is None
        let filters = TimeFilters {
            ctime: TimeFilter::new(strict_range(None, None), MissingTimePolicy::Include),
            mtime: TimeFilter::new(strict_range(Some(now()), None), MissingTimePolicy::Include),
        };
        assert!(filters.matches(Some(now()), None));

        // older_mtime set, fs_mtime is None
        let filters = TimeFilters {
            ctime: TimeFilter::new(strict_range(None, None), MissingTimePolicy::Include),
            mtime: TimeFilter::new(strict_range(None, Some(now())), MissingTimePolicy::Include),
        };
        assert!(filters.matches(Some(now()), None));
    }

    mod missing_policy {
        use super::*;

        #[test]
        fn include_policy_passes_none_ctime() {
            let filters = TimeFilters {
                ctime: TimeFilter::new(strict_range(Some(now()), None), MissingTimePolicy::Include),
                mtime: TimeFilter::new(strict_range(None, None), MissingTimePolicy::Include),
            };
            assert!(filters.matches(None, Some(now())));
        }

        #[test]
        fn exclude_policy_rejects_none_ctime() {
            let filters = TimeFilters {
                ctime: TimeFilter::new(strict_range(Some(now()), None), MissingTimePolicy::Exclude),
                mtime: TimeFilter::new(strict_range(None, None), MissingTimePolicy::Include),
            };
            assert!(!filters.matches(None, Some(now())));
        }

        #[test]
        fn exclude_policy_rejects_none_mtime() {
            let filters = TimeFilters {
                ctime: TimeFilter::new(strict_range(None, None), MissingTimePolicy::Include),
                mtime: TimeFilter::new(strict_range(Some(now()), None), MissingTimePolicy::Exclude),
            };
            assert!(!filters.matches(Some(now()), None));
        }

        #[test]
        fn assume_epoch_compared_as_older() {
            let filters = TimeFilters {
                ctime: TimeFilter::new(
                    strict_range(Some(now()), None),
                    MissingTimePolicy::Assume(past()),
                ),
                mtime: TimeFilter::new(strict_range(None, None), MissingTimePolicy::Include),
            };
            assert!(!filters.matches(None, Some(now())));
        }

        #[test]
        fn assume_future_compared_as_newer() {
            let filters = TimeFilters {
                ctime: TimeFilter::new(
                    strict_range(Some(now()), None),
                    MissingTimePolicy::Assume(future()),
                ),
                mtime: TimeFilter::new(strict_range(None, None), MissingTimePolicy::Include),
            };
            assert!(filters.matches(None, Some(now())));
        }

        #[test]
        fn assume_future_rejected_by_older_than() {
            let filters = TimeFilters {
                ctime: TimeFilter::new(
                    strict_range(None, Some(now())),
                    MissingTimePolicy::Assume(future()),
                ),
                mtime: TimeFilter::new(strict_range(None, None), MissingTimePolicy::Include),
            };
            assert!(!filters.matches(None, Some(now())));
        }

        #[test]
        fn assume_past_passes_older_than() {
            let filters = TimeFilters {
                ctime: TimeFilter::new(
                    strict_range(None, Some(now())),
                    MissingTimePolicy::Assume(past()),
                ),
                mtime: TimeFilter::new(strict_range(None, None), MissingTimePolicy::Include),
            };
            assert!(filters.matches(None, Some(now())));
        }

        #[test]
        fn exclude_policy_ignored_when_range_unbounded() {
            let filters = TimeFilters {
                ctime: TimeFilter::new(strict_range(None, None), MissingTimePolicy::Exclude),
                mtime: TimeFilter::new(strict_range(None, None), MissingTimePolicy::Exclude),
            };
            assert!(filters.matches(None, None));
        }

        #[test]
        fn policy_ignored_when_time_present() {
            let filters = TimeFilters {
                ctime: TimeFilter::new(strict_range(Some(now()), None), MissingTimePolicy::Exclude),
                mtime: TimeFilter::new(strict_range(None, None), MissingTimePolicy::Include),
            };
            assert!(filters.matches(Some(future()), Some(now())));
        }
    }
}
