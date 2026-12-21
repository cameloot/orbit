//! Ordered, latency-bounded frame sending over one QUIC connection.
//!
//! Used by the host toward each viewer and by a presenter toward the host.
//! Frames are numbered contiguously per *lane* at send time (skipped frames
//! never get a number), so the receiver can treat every gap as "in transit".
//! The queue toward the peer is bounded by time, measured from each frame
//! stream's acknowledgement ([`Link`]): past the soft budget newer frames are
//! skipped up to the next keyframe; past the hard budget everything queued is
//! abandoned (streams reset) and the next keyframe on each lane carries the
//! discontinuity flag.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use orbit_core::{EncodedVideoFrame, Tier};
use orbit_network::{FramingError, write_video_frame};
use tokio::sync::{mpsc, watch};

use crate::link::Link;

/// One frame to send. `lane` selects the sequence space (per screen toward a
/// viewer, per encode toward the host).
#[derive(Debug, Clone)]
pub struct Outgoing {
    pub lane: u32,
    pub stream: u32,
    pub tier: Tier,
    pub frame: EncodedVideoFrame,
}

/// Asks the frame's source for a keyframe (`stream`, `tier`).
pub type KeyframeHook = Arc<dyn Fn(u32, Tier) + Send + Sync>;

/// Lets other tasks abandon what is queued toward the peer (tier switch).
pub struct Flow {
    generation: watch::Sender<u64>,
}

impl Default for Flow {
    fn default() -> Self {
        Self { generation: watch::Sender::new(0) }
    }
}

impl Flow {
    /// Drops every frame still queued or in flight. QUIC stops (re)sending
    /// them at once; each lane resumes on a keyframe flagged as discontinuity.
    pub fn abandon(&self, link: &Mutex<Link>) {
        self.generation.send_modify(|g| *g += 1);
        lock_link(link).reset_inflight();
    }

    fn current(&self) -> u64 {
        *self.generation.borrow()
    }
}

pub fn lock_link(l: &Mutex<Link>) -> MutexGuard<'_, Link> {
    l.lock().unwrap_or_else(|p| p.into_inner())
}

struct Lane {
    epoch: u32,
    next_seq: u64,
    /// Skipping non-key frames until the next keyframe.
    dropping: bool,
    /// The next keyframe sent must carry the discontinuity flag.
    resync: bool,
    stream: u32,
    tier: Tier,
}

/// Runs until the channel closes or the connection fails.
pub async fn run_sender(
    conn: quinn::Connection,
    mut rx: mpsc::Receiver<Outgoing>,
    link: Arc<Mutex<Link>>,
    flow: Arc<Flow>,
    need_keyframe: KeyframeHook,
    dropped: Arc<AtomicUsize>,
) {
    let mut lanes: HashMap<u32, Lane> = HashMap::new();
    let mut seen_generation = flow.current();
    // Link bookkeeping uses its own counter: lanes reuse sequence numbers.
    let mut nonce = 0u64;
    while let Some(Outgoing { lane, stream, tier, mut frame }) = rx.recv().await {
        // Abandoned from elsewhere (tier switch): every lane resynchronizes.
        let generation = flow.current();
        if generation != seen_generation {
            seen_generation = generation;
            for l in lanes.values_mut() {
                l.resync = true;
                l.dropping = true;
            }
        }
        let l = lanes.entry(lane).or_insert(Lane {
            epoch: u32::MAX,
            next_seq: 0,
            dropping: false,
            resync: false,
            stream,
            tier,
        });
        (l.stream, l.tier) = (stream, tier);
        if frame.epoch != l.epoch {
            l.epoch = frame.epoch;
            l.next_seq = 0;
            l.dropping = false;
            l.resync = false;
        }
        let now = Instant::now();
        let (soft, hard) = {
            let k = lock_link(&link);
            (k.over_budget(now), k.over_hard_budget(now))
        };
        if hard {
            flow.abandon(&link);
            seen_generation = flow.current();
            lock_link(&link).skipped();
            dropped.fetch_add(1, Ordering::Relaxed);
            for l in lanes.values_mut() {
                l.resync = true;
                l.dropping = true;
                need_keyframe(l.stream, l.tier);
            }
            continue;
        }
        let l = lanes.get_mut(&lane).expect("inserted above");
        if l.dropping {
            if !frame.keyframe {
                continue;
            }
        } else if soft && !frame.keyframe {
            l.dropping = true;
            l.resync = true;
            dropped.fetch_add(1, Ordering::Relaxed);
            lock_link(&link).skipped();
            need_keyframe(stream, tier);
            continue;
        }
        l.dropping = false;
        if std::mem::take(&mut l.resync) {
            frame.discontinuity = true;
        }
        let seq = l.next_seq;
        l.next_seq += 1;
        let id = nonce;
        nonce += 1;
        lock_link(&link).sent(id, frame.data.len(), now);
        let mut gen_rx = flow.generation.subscribe();
        let mine = *gen_rx.borrow_and_update();
        match write_video_frame(&conn, stream, tier, &frame, seq).await {
            Ok(mut send) => {
                let link = link.clone();
                tokio::spawn(async move {
                    loop {
                        tokio::select! {
                            r = send.stopped() => {
                                if matches!(r, Ok(None)) {
                                    lock_link(&link).acked(id, Instant::now());
                                }
                                return;
                            }
                            changed = gen_rx.changed() => {
                                if changed.is_err() || *gen_rx.borrow() != mine {
                                    let _ = send.reset(0u32.into());
                                    return;
                                }
                            }
                        }
                    }
                });
            }
            Err(FramingError::TooLarge | FramingError::Malformed) => {
                // A single invalid local access unit must not kill the sender.
                flow.abandon(&link);
                dropped.fetch_add(1, Ordering::Relaxed);
                for l in lanes.values() {
                    need_keyframe(l.stream, l.tier);
                }
            }
            Err(_) => break,
        }
    }
}
