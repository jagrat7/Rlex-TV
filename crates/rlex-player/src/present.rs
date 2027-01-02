//! Correlates Rune's encoded native-surface frames (`FrameEncoded::sampled_surfaces`)
//! with window presentation feedback (`FramePresented::seq`) so playback logs can
//! report how many distinct video frames actually reached the display vs repeats.

#![forbid(unsafe_code)]

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, Weak};

use rune::{FrameEncoded, FrameOutcome, FramePresented, NativeSurfaceId, SampledSurfaceFrame};

/// Matches Rune's bounded per-window presentation queue so windows without
/// presentation feedback (such as X11 or headless runs) never accumulate entries.
const MAX_PENDING: usize = 64;

/// Presentation counts since the last read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PresentTally {
    /// Window presents that sampled this surface.
    pub presented: u32,
    /// Presents whose producer frame ID differed from the previous presented frame.
    pub unique: u32,
    /// Presents showing the same producer frame ID as the previous presented frame
    /// (for example while controls animate over a paused or held video frame).
    pub repeated: u32,
    /// Presents that carried a display scanout timestamp.
    pub timestamped: u32,
}

#[derive(Default)]
struct CounterState {
    tally: PresentTally,
    last_frame_id: Option<u64>,
}

/// Per-surface presentation counter owned by [`crate::picture::Pictures`].
#[derive(Default)]
pub(crate) struct PresentCounter(Mutex<CounterState>);

impl PresentCounter {
    fn record(&self, frame_id: u64, has_timestamp: bool) {
        let mut s = self.0.lock().unwrap();
        s.tally.presented = s.tally.presented.saturating_add(1);
        if s.last_frame_id == Some(frame_id) {
            s.tally.repeated = s.tally.repeated.saturating_add(1);
        } else {
            s.tally.unique = s.tally.unique.saturating_add(1);
            s.last_frame_id = Some(frame_id);
        }
        if has_timestamp {
            s.tally.timestamped = s.tally.timestamped.saturating_add(1);
        }
    }

    pub(crate) fn take(&self) -> PresentTally {
        std::mem::take(&mut self.0.lock().unwrap().tally)
    }
}

struct EncodedEntry {
    window: Option<Box<str>>,
    seq: u64,
    surfaces: Vec<SampledSurfaceFrame>,
}

#[derive(Default)]
struct TrackerState {
    pending: VecDeque<EncodedEntry>,
    surfaces: HashMap<NativeSurfaceId, Weak<PresentCounter>>,
}

/// Joins `App::on_frame_encoded` and `App::on_frame_presented` by window and
/// sequence number for watched video surfaces.
#[derive(Clone, Default)]
pub struct PresentTracker(Arc<Mutex<TrackerState>>);

impl PresentTracker {
    pub(crate) fn watch(&self, id: NativeSurfaceId, counter: &Arc<PresentCounter>) {
        let mut state = self.0.lock().unwrap();
        state.surfaces.retain(|_, weak| weak.strong_count() > 0);
        state.surfaces.insert(id, Arc::downgrade(counter));
    }

    pub fn record_encoded(&self, frame: &FrameEncoded) {
        if frame.outcome() != FrameOutcome::Drawn {
            return;
        }
        let sampled = frame.sampled_surfaces();
        if sampled.is_empty() {
            return;
        }
        self.record_encoded_raw(frame.window(), frame.seq(), sampled);
    }

    pub fn record_presented(&self, frame: &FramePresented) {
        self.record_presented_raw(frame.window(), frame.seq(), frame.presented_at().is_some());
    }

    fn record_encoded_raw(&self, window: Option<&str>, seq: u64, sampled: &[SampledSurfaceFrame]) {
        if sampled.is_empty() {
            return;
        }
        let mut state = self.0.lock().unwrap();
        if state.surfaces.is_empty() {
            return;
        }
        if state.pending.len() >= MAX_PENDING {
            state.pending.pop_front();
        }
        state.pending.push_back(EncodedEntry {
            window: window.map(Box::from),
            seq,
            surfaces: sampled.to_vec(),
        });
    }

    fn record_presented_raw(&self, window: Option<&str>, seq: u64, has_timestamp: bool) {
        let mut state = self.0.lock().unwrap();
        let Some(pos) = state
            .pending
            .iter()
            .position(|entry| entry.window.as_deref() == window && entry.seq == seq)
        else {
            return;
        };
        let matched = state.pending.remove(pos).expect("position valid");
        state
            .pending
            .retain(|entry| !(entry.window.as_deref() == window && entry.seq < seq));
        for sample in matched.surfaces {
            let live = state
                .surfaces
                .get(&sample.surface_id)
                .and_then(Weak::upgrade);
            if let Some(counter) = live {
                counter.record(sample.frame_id, has_timestamp);
            } else {
                state.surfaces.remove(&sample.surface_id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::NativeSurface;

    fn sample(surface: &NativeSurface, frame_id: u64) -> SampledSurfaceFrame {
        SampledSurfaceFrame {
            surface_id: surface.id(),
            frame_id,
        }
    }

    #[test]
    fn correlates_distinct_and_repeated_frames_across_out_of_order_publishes() {
        let tracker = PresentTracker::default();
        let surface = NativeSurface::new();
        let counter = Arc::new(PresentCounter::default());
        tracker.watch(surface.id(), &counter);

        // Producer published A then B before draw; window sampled B on seq 1 and seq 2.
        tracker.record_encoded_raw(Some("main"), 1, &[sample(&surface, 2)]);
        tracker.record_encoded_raw(Some("main"), 2, &[sample(&surface, 2)]);
        // Producer publishes C and window draws C on seq 3 before seq 1 feedback arrives.
        tracker.record_encoded_raw(Some("main"), 3, &[sample(&surface, 3)]);

        tracker.record_presented_raw(Some("main"), 1, true);
        tracker.record_presented_raw(Some("main"), 2, false);
        tracker.record_presented_raw(Some("main"), 3, true);

        assert_eq!(
            counter.take(),
            PresentTally {
                presented: 3,
                unique: 2,
                repeated: 1,
                timestamped: 2,
            }
        );
        assert_eq!(counter.take(), PresentTally::default());
    }

    #[test]
    fn bounds_pending_queue_and_prunes_dropped_surfaces() {
        let tracker = PresentTracker::default();
        let surface = NativeSurface::new();
        let counter = Arc::new(PresentCounter::default());
        tracker.watch(surface.id(), &counter);

        for seq in 1..=(MAX_PENDING as u64 + 10) {
            tracker.record_encoded_raw(Some("main"), seq, &[sample(&surface, seq)]);
        }
        assert_eq!(tracker.0.lock().unwrap().pending.len(), MAX_PENDING);

        // Evicted seq 1 does nothing; live seq at tail still correlates.
        tracker.record_presented_raw(Some("main"), 1, true);
        assert_eq!(counter.take().presented, 0);

        let last = MAX_PENDING as u64 + 10;
        tracker.record_presented_raw(Some("main"), last, false);
        assert_eq!(
            counter.take(),
            PresentTally {
                presented: 1,
                unique: 1,
                repeated: 0,
                timestamped: 0,
            }
        );

        // Dropping the counter lets presentation feedback prune cleanly.
        drop(counter);
        tracker.record_encoded_raw(Some("main"), last + 1, &[sample(&surface, 99)]);
        tracker.record_presented_raw(Some("main"), last + 1, true);
        assert!(tracker.0.lock().unwrap().surfaces.is_empty());
    }
}
