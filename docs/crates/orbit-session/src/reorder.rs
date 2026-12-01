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

pub struct Reorder {
    epoch: Option<u32>,
    next: Option<u64>,
    need_key: bool,
    pending: BTreeMap<u64, EncodedVideoFrame>,
    gap_since: Option<Instant>,
    inflight: HashSet<u64>,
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
            gap_since: None,
            inflight: HashSet::new(),
        }
    }

    pub fn reset(&mut self, epoch: u32) {
        self.epoch = Some(epoch);
        self.next = None;
        self.need_key = true;
        self.pending.clear();
        self.gap_since = None;
        self.inflight.clear();
    }

    /// A frame's header arrived: its payload is on the way.
    pub fn started(&mut self, epoch: u32, seq: u64) {
        if self.epoch.is_none_or(|e| e <= epoch) && self.inflight.len() < 512 {
            self.inflight.insert(seq);
        }
    }

    /// A frame stream failed after its header (reset by the host).
    pub fn failed(&mut self, seq: u64) {
        self.inflight.remove(&seq);
    }

    /// Feed one received frame; appends ready actions to `out`.
    pub fn push(&mut self, f: EncodedVideoFrame, now: Instant, out: &mut Vec<Step>) {
        self.inflight.remove(&f.seq);
        match self.epoch {
            Some(e) if f.epoch < e => return,
            Some(e) if f.epoch == e => {}
            _ => self.reset(f.epoch),
        }
        if self.next.is_some_and(|n| f.seq < n) {
            return; // stale or duplicate
        }
        if f.discontinuity && f.keyframe {
            // The host abandoned everything before this frame.
            let k = f.seq;
            self.pending = self.pending.split_off(&k);
            self.inflight.retain(|s| *s >= k);
            self.next = Some(k);
            self.need_key = false;
            self.gap_since = None;
        }
        if self.pending.len() >= MAX_PENDING {
            self.pending.clear();
            self.need_key = true;
            out.push(Step::NeedKeyframe);
        }
        self.pending.insert(f.seq, f);
        self.drain(now, out);
    }

    /// Call periodically so a gap is resolved even without new frames.
    pub fn tick(&mut self, now: Instant, out: &mut Vec<Step>) {
        let arriving = self.next.is_some_and(|n| self.inflight.contains(&n));
        let limit = if arriving { INFLIGHT_TIMEOUT } else { GAP_TIMEOUT };
        if let Some(since) = self.gap_since
            && now.duration_since(since) >= limit
        {
            self.skip_to_keyframe(out);
            self.drain(now, out);
        }
    }

    pub fn note_decoder_lost_sync(&mut self) {
        self.need_key = true;
        self.next = None;
    }

    fn drain(&mut self, now: Instant, out: &mut Vec<Step>) {
        if self.need_key {
            self.skip_to_keyframe(out);
            if self.need_key {
                return;
            }
        }
        while let Some(n) = self.next {
            match self.pending.remove(&n) {
                Some(f) => {
                    self.next = Some(n + 1);
                    out.push(Step::Deliver(f));
                }
                None => break,
            }
        }
        self.gap_since = if self.pending.is_empty() { None } else { self.gap_since.or(Some(now)) };
    }

    fn skip_to_keyframe(&mut self, out: &mut Vec<Step>) {
        let key = self.pending.iter().find(|(_, f)| f.keyframe).map(|(s, _)| *s);
        match key {
            Some(k) => {
                self.pending = self.pending.split_off(&k);
                self.inflight.retain(|s| *s >= k);
                self.next = Some(k);
                self.need_key = false;
                self.gap_since = None;
            }
            None => {
                if !self.need_key {
                    out.push(Step::NeedKeyframe);
                }
                self.need_key = true;
                // Keep buffered frames: they may follow a keyframe that is
                // still in flight (large IDRs complete after small P-frames).
                // `MAX_PENDING` bounds memory; older ones are discarded when
                // the keyframe arrives.
                self.gap_since = None;
            }
        }
    }
}
