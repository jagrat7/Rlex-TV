//! Which seeks are over, from what mpv says about them.

/// mpv answers each seek's command, then restarts playback once for however
/// many it answered since the last restart. One it refuses gets no restart.
#[derive(Default)]
pub(crate) struct Seeks {
    /// The last seek mpv took.
    accepted: u64,
    /// The one the restart that's under way is for.
    running: u64,
    settled: u64,
}

impl Seeks {
    /// mpv answered the command for seek `serial`.
    pub(crate) fn replied(&mut self, serial: u64, ok: bool) {
        if ok {
            self.accepted = serial;
        } else {
            // There's nothing to wait for.
            self.settle(serial);
        }
    }

    pub(crate) fn started(&mut self) {
        self.running = self.accepted;
    }

    pub(crate) fn restarted(&mut self) {
        self.settle(self.running);
    }

    /// Every seek up to this one is over.
    pub(crate) fn settled(&self) -> u64 {
        self.settled
    }

    /// Never back: a restart for an older seek can follow a refusal.
    fn settle(&mut self, serial: u64) {
        self.settled = self.settled.max(serial);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_seek_settles_when_playback_restarts_for_it() {
        let mut seeks = Seeks::default();
        seeks.replied(100, true);
        seeks.started();
        // Asked for while the first is still running: the restart isn't its.
        seeks.replied(101, true);
        seeks.restarted();
        assert_eq!(seeks.settled(), 100);
        seeks.started();
        seeks.restarted();
        assert_eq!(seeks.settled(), 101);
    }

    #[test]
    fn a_refused_seek_settles_at_once_and_stays_settled() {
        let mut seeks = Seeks::default();
        seeks.replied(100, true);
        seeks.started();
        seeks.replied(101, false);
        assert_eq!(seeks.settled(), 101);
        seeks.restarted();
        assert_eq!(seeks.settled(), 101);
    }

    /// Whatever the order, `settled` only grows, and once mpv has nothing left
    /// to do, the newest seek is settled, so nothing waits on it for ever.
    #[tear_pbt::test]
    fn prop_every_seek_settles_and_none_unsettles() {
        use tear_pbt::prelude::*;
        property(gens::vec(gens::u32_range(0..=3), 0..=40), |_cx, steps| {
            let mut seeks = Seeks::default();
            let (mut next, mut before) = (100, 0);
            for step in steps {
                match step {
                    0 | 1 => {
                        seeks.replied(next, step == 0);
                        next += 1;
                    }
                    2 => seeks.started(),
                    _ => seeks.restarted(),
                }
                prop_assert!(seeks.settled() >= before);
                prop_assert!(seeks.settled() < next);
                before = seeks.settled();
            }
            seeks.started();
            seeks.restarted();
            if next > 100 {
                prop_assert_eq!(seeks.settled(), next - 1);
            }
        })
        .check();
    }
}
