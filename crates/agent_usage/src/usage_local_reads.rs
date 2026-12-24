//! Which local-only agents a read asks.

use std::{collections::HashMap, time::Duration};

use chrono::{DateTime, Utc};

use crate::usage_store::{LocalAgent, PollReason};

/// `agy` and `gh` are command-line programs, slow enough to start that the
/// background reads leave them this long alone.
const SLOW_READ_INTERVAL: Duration = Duration::from_secs(5 * 60);

fn min_interval(agent: LocalAgent) -> Duration {
    match agent {
        LocalAgent::Antigravity | LocalAgent::Copilot => SLOW_READ_INTERVAL,
        LocalAgent::OpenCodeGo | LocalAgent::Gemini | LocalAgent::Cursor => Duration::ZERO,
    }
}

/// When each local-only agent was last asked.
#[derive(Default)]
pub(crate) struct LocalReads {
    asked_at: HashMap<LocalAgent, DateTime<Utc>>,
}

impl LocalReads {
    /// The agents among `shown` to ask now, recorded as asked. A person asking
    /// gets all of them. One that is not shown is forgotten, so that showing it
    /// again reads it at once.
    pub(crate) fn take_due(
        &mut self,
        shown: &[LocalAgent],
        reason: PollReason,
        now: DateTime<Utc>,
    ) -> Vec<LocalAgent> {
        self.asked_at.retain(|agent, _| shown.contains(agent));
        let due: Vec<_> = shown
            .iter()
            .copied()
            .filter(|agent| {
                reason == PollReason::Manual
                    || self.asked_at.get(agent).is_none_or(|asked_at| {
                        // A clock set back makes it due rather than holding it
                        // until the clock catches up.
                        (now - *asked_at)
                            .to_std()
                            .map_or(true, |elapsed| elapsed >= min_interval(*agent))
                    })
            })
            .collect();
        self.asked_at.extend(due.iter().map(|agent| (*agent, now)));
        due
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after(start: DateTime<Utc>, seconds: i64) -> DateTime<Utc> {
        start + chrono::Duration::seconds(seconds)
    }

    #[test]
    fn the_command_line_readers_wait_five_minutes_between_background_reads() {
        let start = Utc::now();
        let every_time = [
            LocalAgent::OpenCodeGo,
            LocalAgent::Gemini,
            LocalAgent::Cursor,
        ];
        for reason in [PollReason::Tick, PollReason::Activation] {
            let mut reads = LocalReads::default();
            assert_eq!(
                reads.take_due(&LocalAgent::ALL, reason, start),
                LocalAgent::ALL.to_vec(),
                "the first read asks them all"
            );
            for seconds in [60, 299] {
                assert_eq!(
                    reads.take_due(&LocalAgent::ALL, reason, after(start, seconds)),
                    every_time.to_vec(),
                    "{reason:?} at +{seconds}s"
                );
            }
            assert_eq!(
                reads.take_due(&LocalAgent::ALL, reason, after(start, 300)),
                LocalAgent::ALL.to_vec()
            );
        }
    }

    /// A person's read asks all of them, and counts as their last read.
    #[test]
    fn a_person_refreshing_is_not_held_back() {
        let start = Utc::now();
        let slow = [LocalAgent::Copilot, LocalAgent::Antigravity];
        let mut reads = LocalReads::default();
        reads.take_due(&slow, PollReason::Tick, start);

        assert_eq!(
            reads.take_due(&slow, PollReason::Manual, after(start, 1)),
            slow.to_vec()
        );
        assert!(
            reads
                .take_due(&slow, PollReason::Tick, after(start, 300))
                .is_empty(),
            "the interval runs from the last read"
        );
        assert_eq!(
            reads.take_due(&slow, PollReason::Tick, after(start, 301)),
            slow.to_vec()
        );
    }

    #[test]
    fn a_clock_set_back_does_not_hold_a_read_off() {
        let start = Utc::now();
        let slow = [LocalAgent::Antigravity];
        let mut reads = LocalReads::default();
        reads.take_due(&slow, PollReason::Tick, start);

        assert_eq!(
            reads.take_due(&slow, PollReason::Tick, after(start, -3600)),
            slow.to_vec()
        );
    }
}
