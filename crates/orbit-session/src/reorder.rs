//! Restores frame order on the viewer.
//!
//! Every frame travels on its own QUIC stream, so a small frame can complete
//! before a larger, older one. The decoder needs strict order from the last
//! keyframe; a missing frame (dropped by the host for congestion, or still in
//! flight) is waited for briefly, then skipped by resynchronizing on a keyframe.

use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant};

use orbit_core::EncodedVideoFrame;

/// Sequence numbers are contiguous per viewer (the host numbers only frames
/// it actually sends), so a gap always means "still in transit": a
/// retransmission, or a stream queued behind a large keyframe. These are only
/// safety nets against a broken connection, not part of normal operation.
pub const GAP_TIMEOUT: Duration = Duration::from_millis(2000);
pub const INFLIGHT_TIMEOUT: Duration = Duration::from_millis(3000);
/// Bound on buffered out-of-order frames.
const MAX_PENDING: usize = 90;
/// A count limit alone could retain 90 maximum-sized frames (720 MiB).
const MAX_PENDING_BYTES: usize = 24 * 1024 * 1024;

pub struct Reorder {
    epoch: Option<u32>,
    next: Option<u64>,
    need_key: bool,
    pending: BTreeMap<u64, EncodedVideoFrame>,
    pending_bytes: usize,
    gap_since: Option<Instant>,
    inflight: HashSet<(u32, u64)>,
}

pub enum Step {
    Deliver(EncodedVideoFrame),
    /// The stream cannot continue until a keyframe arrives.
    NeedKeyframe,
}

impl Reorder {
    pub fn new() -> Self {
        Self {
            epoch: None,
            next: None,
            need_key: true,
            pending: BTreeMap::new(),
            pending_bytes: 0,
            gap_since: None,
            inflight: HashSet::new(),
        }
    }

    pub fn reset(&mut self, epoch: u32) {
        self.epoch = Some(epoch);
        self.next = None;
        self.need_key = true;
        self.clear_pending();
        self.gap_since = None;
        self.inflight.retain(|(e, _)| *e == epoch);
    }

    /// A frame's header arrived: its payload is on the way.
    pub fn started(&mut self, epoch: u32, seq: u64) {
        if self.epoch.is_none_or(|e| e <= epoch)
            && (self.epoch != Some(epoch) || self.next.is_none_or(|n| seq >= n))
            && self.inflight.len() < 512
        {
            self.inflight.insert((epoch, seq));
        }
    }

    /// A frame stream failed after its header (reset by the host).
    pub fn failed(&mut self, epoch: u32, seq: u64) {
        self.inflight.remove(&(epoch, seq));
    }

    fn clear_pending(&mut self) {
        self.pending.clear();
        self.pending_bytes = 0;
    }

    fn discard_before(&mut self, seq: u64) {
        self.pending = self.pending.split_off(&seq);
        self.pending_bytes = self.pending.values().map(|f| f.data.len()).sum();
        let epoch = self.epoch;
        self.inflight.retain(|(e, s)| Some(*e) != epoch || *s >= seq);
    }

    /// Feed one received frame; appends ready actions to `out`.
    pub fn push(&mut self, f: EncodedVideoFrame, now: Instant, out: &mut Vec<Step>) {
        self.failed(f.epoch, f.seq);
        match self.epoch {
            Some(e) if f.epoch < e => return,
            Some(e) if f.epoch == e => {}
            _ => self.reset(f.epoch),
        }
        if f.seq == u64::MAX || self.next.is_some_and(|n| f.seq < n) || self.pending.contains_key(&f.seq) {
            return; // stale, duplicate or invalid sequence number
        }
        if f.discontinuity && f.keyframe {
            // The host abandoned everything before this frame.
            let k = f.seq;
            self.discard_before(k);
            self.next = Some(k);
            self.need_key = false;
            self.gap_since = None;
        }
        if f.data.len() > MAX_PENDING_BYTES {
            return;
        }
        if self.pending.len() >= MAX_PENDING || self.pending_bytes + f.data.len() > MAX_PENDING_BYTES {
            self.clear_pending();
            self.need_key = true;
            self.gap_since = None;
            if !f.keyframe {
                out.push(Step::NeedKeyframe);
            }
        }
        self.pending_bytes += f.data.len();
        self.pending.insert(f.seq, f);
        self.drain(now, out);
    }

    /// Wake only for an actual unresolved gap. In-order traffic and
    /// an idle connection need no periodic reordering timer.
    pub fn deadline(&self) -> Option<Instant> {
        let since = self.gap_since?;
        let arriving = self.epoch.zip(self.next).is_some_and(|key| self.inflight.contains(&key));
        Some(since + if arriving { INFLIGHT_TIMEOUT } else { GAP_TIMEOUT })
    }

    pub fn epoch(&self) -> Option<u32> {
        self.epoch
    }

    /// Resolve a gap even without new frames.
    pub fn tick(&mut self, now: Instant, out: &mut Vec<Step>) {
        if self.deadline().is_some_and(|deadline| now >= deadline) {
            self.gap_since = None;
            if !self.skip_to_keyframe() {
                out.push(Step::NeedKeyframe);
            }
            self.drain(now, out);
        }
    }

    pub fn note_decoder_lost_sync(&mut self) {
        self.need_key = true;
    }

    fn drain(&mut self, now: Instant, out: &mut Vec<Step>) {
        if self.need_key && !self.skip_to_keyframe() {
            if !self.pending.is_empty() {
                self.gap_since = self.gap_since.or(Some(now));
            }
            return;
        }
        let mut progressed = false;
        while let Some(n) = self.next {
            match self.pending.remove(&n) {
                Some(f) => {
                    self.pending_bytes -= f.data.len();
                    self.next = Some(n + 1);
                    out.push(Step::Deliver(f));
                    progressed = true;
                }
                None => break,
            }
        }
        // The next missing sequence gets its own timeout, not the previous gap's.
        self.gap_since = if self.pending.is_empty() {
            None
        } else if progressed {
            Some(now)
        } else {
            self.gap_since.or(Some(now))
        };
    }

    fn skip_to_keyframe(&mut self) -> bool {
        let key = self.pending.iter().find(|(_, f)| f.keyframe).map(|(s, _)| *s);
        match key {
            Some(k) => {
                self.discard_before(k);
                if let Some(f) = self.pending.get_mut(&k) {
                    f.discontinuity = true;
                }
                self.next = Some(k);
                self.need_key = false;
                self.gap_since = None;
                true
            }
            None => {
                self.need_key = true;
                // Keep buffered frames: they may follow a keyframe still in
                // flight. Byte and frame limits bound memory until it arrives.
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(epoch: u32, seq: u64, keyframe: bool) -> EncodedVideoFrame {
        EncodedVideoFrame {
            epoch,
            seq,
            pts_us: 0,
            keyframe,
            discontinuity: false,
            data: bytes::Bytes::from_static(b"frame"),
        }
    }

    fn delivered(steps: &[Step]) -> Vec<u64> {
        steps
            .iter()
            .filter_map(|s| match s {
                Step::Deliver(f) => Some(f.seq),
                Step::NeedKeyframe => None,
            })
            .collect()
    }

    #[test]
    fn out_of_order_and_duplicates() {
        let now = Instant::now();
        let mut r = Reorder::new();
        let mut out = Vec::new();
        r.push(frame(1, 0, true), now, &mut out);
        r.push(frame(1, 2, false), now, &mut out);
        r.push(frame(1, 2, false), now, &mut out);
        r.push(frame(1, 1, false), now, &mut out);
        r.push(frame(1, 1, false), now, &mut out);
        assert_eq!(delivered(&out), vec![0, 1, 2]);
        assert_eq!(r.pending_bytes, 0);
    }

    #[test]
    fn failures_do_not_remove_new_epoch_inflight_frames() {
        let now = Instant::now();
        let mut r = Reorder::new();
        let mut out = Vec::new();
        r.push(frame(1, 0, true), now, &mut out);
        r.started(2, 1);
        r.push(frame(2, 0, true), now, &mut out);
        r.failed(1, 1);
        assert!(r.inflight.contains(&(2, 1)));
    }

    #[test]
    fn unresolved_initial_gap_requests_another_keyframe() {
        let now = Instant::now();
        let mut r = Reorder::new();
        let mut out = Vec::new();
        r.push(frame(1, 1, false), now, &mut out);
        assert!(out.is_empty());
        r.tick(now + GAP_TIMEOUT, &mut out);
        assert!(matches!(out.as_slice(), [Step::NeedKeyframe]));
        out.clear();
        r.push(frame(1, 2, true), now + GAP_TIMEOUT, &mut out);
        assert_eq!(delivered(&out), vec![2]);
    }

    #[test]
    fn progress_restarts_gap_timeout() {
        let now = Instant::now();
        let mut r = Reorder::new();
        let mut out = Vec::new();
        r.push(frame(1, 0, true), now, &mut out);
        r.push(frame(1, 3, true), now, &mut out);
        r.push(frame(1, 1, false), now + GAP_TIMEOUT / 2, &mut out);
        r.tick(now + GAP_TIMEOUT, &mut out);
        assert_eq!(delivered(&out), vec![0, 1]);
        r.tick(now + GAP_TIMEOUT + GAP_TIMEOUT / 2, &mut out);
        assert_eq!(delivered(&out), vec![0, 1, 3]);
    }

    #[test]
    fn pending_payload_is_bounded() {
        let now = Instant::now();
        let mut r = Reorder::new();
        let mut out = Vec::new();
        r.push(frame(1, 0, true), now, &mut out);
        let data = bytes::Bytes::from(vec![0; MAX_PENDING_BYTES / 3]);
        for seq in 2..8 {
            let mut f = frame(1, seq, false);
            f.data = data.clone();
            r.push(f, now, &mut out);
            assert!(r.pending_bytes <= MAX_PENDING_BYTES);
        }
        assert!(out.iter().any(|s| matches!(s, Step::NeedKeyframe)));
    }

    #[test]
    fn deadline_exists_only_while_a_gap_is_pending() {
        let now = Instant::now();
        let mut r = Reorder::new();
        let mut out = Vec::new();
        assert_eq!(r.deadline(), None);
        r.push(frame(1, 0, true), now, &mut out);
        assert_eq!(r.deadline(), None);
        r.push(frame(1, 2, false), now, &mut out);
        assert_eq!(r.deadline(), Some(now + GAP_TIMEOUT));
        r.started(1, 1);
        assert_eq!(r.deadline(), Some(now + INFLIGHT_TIMEOUT));
        r.failed(1, 1);
        assert_eq!(r.deadline(), Some(now + GAP_TIMEOUT));
        r.push(frame(1, 1, false), now, &mut out);
        assert_eq!(r.deadline(), None);
        assert_eq!(delivered(&out), vec![0, 1, 2]);
    }

    #[test]
    fn largest_sequence_is_rejected_without_overflow() {
        let now = Instant::now();
        let mut r = Reorder::new();
        let mut out = Vec::new();
        r.push(frame(1, u64::MAX, true), now, &mut out);
        assert!(out.is_empty());
    }
}
