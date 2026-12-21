use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use orbit_core::{EncodedAudioPacket, PlayoutClock};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use super::common::{AudioThread, float_stereo_48k};
use crate::codec::ContentDecoder;
use crate::{AudioError, PlaybackAudioStats};

/// Above target + this, samples are dropped to keep latency bounded.
const MAX_EXTRA_MS: usize = 100;
const MAX_CONCEAL: u32 = 5;
/// Latency above the target is shed a little at a time (2 ms crossfaded
/// cuts every 50 ms) instead of in one audible jump.
const TRIM_SLACK_MS: usize = 40;
const TRIM_FRAMES: usize = 96;
const TRIM_EVERY: Duration = Duration::from_millis(50);
/// Two underruns this close together: the network needs a deeper buffer.
const UNDERRUN_WINDOW: Duration = Duration::from_secs(10);
const UNDERRUN_STEP_MS: usize = 20;
const UNDERRUN_MAX_MS: usize = 250;
/// A clean stretch this long gives a step of that back.
const UNDERRUN_RELAX: Duration = Duration::from_secs(120);
const DEVICE_CHECK: Duration = Duration::from_secs(2);

fn ms_to_frames(ms: usize) -> usize {
    ms * 48
}

pub struct AudioPlayback {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// Volume stored as f32 bits (0.0..=1.0).
pub fn volume_bits(v: f32) -> u32 {
    v.clamp(0.0, 1.0).to_bits()
}

impl AudioPlayback {
    pub fn start(
        packets: Receiver<EncodedAudioPacket>,
        clock: Arc<PlayoutClock>,
        volume: Arc<AtomicU32>,
        balance: Arc<AtomicBool>,
        target_ms: u32,
        on_stats: Arc<dyn Fn(PlaybackAudioStats) + Send + Sync>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let thread = std::thread::Builder::new()
            .name("orbit-audio-playback".into())
            .spawn(move || {
                let _t = AudioThread::enter();
                let mut st = State::new(target_ms.clamp(20, 500) as usize);
                while !s.load(Ordering::Relaxed) {
                    match run_device(&mut st, &packets, &clock, &volume, &balance, &on_stats, &s) {
                        Ok(Exit::Stop) => break,
                        Ok(Exit::Reopen) => {}
                        Err(e) => {
                            tracing::warn!(error = %e, "audio output unavailable; retrying");
                            // Keep consuming packets so the session never backs up.
                            let until = Instant::now() + Duration::from_millis(500);
                            while Instant::now() < until && !s.load(Ordering::Relaxed) {
                                while packets.try_recv().is_ok() {}
                                std::thread::sleep(Duration::from_millis(20));
                            }
                            st.reset();
                        }
                    }
                }
            })
            .expect("spawn audio playback thread");
        Self { stop, thread: Some(thread) }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for AudioPlayback {
    fn drop(&mut self) {
        self.stop();
    }
}

struct State {
    /// Jitter-buffer base target (ms) chosen by the viewer.
    chosen_ms: usize,
    /// Base target right now (grows after repeated underruns).
    base_ms: usize,
    last_underrun: Option<Instant>,
    relaxed_at: Instant,
    trimmed_at: Instant,
    /// Effective target: base + the clock's adaptive extra delay.
    target_ms: usize,
    decoder: Option<ContentDecoder>,
    pcm: VecDeque<f32>,
    /// Media time (µs) of the first sample in `pcm`.
    head_us: i64,
    epoch: Option<u32>,
    next_seq: Option<u32>,
    prebuffering: bool,
    stats: PlaybackAudioStats,
    scratch: Vec<f32>,
    leveler: crate::Leveler,
}

impl State {
    fn new(target_ms: usize) -> Self {
        Self {
            chosen_ms: target_ms,
            base_ms: target_ms,
            last_underrun: None,
            relaxed_at: Instant::now(),
            trimmed_at: Instant::now(),
            target_ms,
            decoder: ContentDecoder::new().ok(),
            pcm: VecDeque::new(),
            head_us: 0,
            epoch: None,
            next_seq: None,
            prebuffering: true,
            stats: PlaybackAudioStats::default(),
            scratch: vec![0.0; 5760 * 2],
            leveler: crate::Leveler::default(),
        }
    }

    fn reset(&mut self) {
        self.pcm.clear();
        self.next_seq = None;
        self.prebuffering = true;
        if let Some(d) = self.decoder.as_mut() {
            d.reset();
        }
    }

    fn frames(&self) -> usize {
        self.pcm.len() / 2
    }

    fn underrun(&mut self) {
        self.stats.underruns += 1;
        if self.last_underrun.is_some_and(|t| t.elapsed() < UNDERRUN_WINDOW) && self.base_ms < UNDERRUN_MAX_MS {
            self.base_ms = (self.base_ms + UNDERRUN_STEP_MS).min(UNDERRUN_MAX_MS);
            tracing::info!(base_ms = self.base_ms, "audio buffer deepened after underruns");
        }
        self.last_underrun = Some(Instant::now());
        self.relaxed_at = Instant::now();
    }

    /// Gives back buffer depth after a long clean stretch.
    fn relax(&mut self) {
        if self.base_ms > self.chosen_ms && self.relaxed_at.elapsed() >= UNDERRUN_RELAX {
            self.base_ms = (self.base_ms - UNDERRUN_STEP_MS).max(self.chosen_ms);
            self.relaxed_at = Instant::now();
        }
    }

    /// Sheds up to 2 ms of excess latency, crossfading across the cut.
    fn trim(&mut self) {
        if self.prebuffering || self.trimmed_at.elapsed() < TRIM_EVERY {
            return;
        }
        let keep = ms_to_frames(self.target_ms + TRIM_SLACK_MS);
        if self.frames() <= keep + TRIM_FRAMES * 2 {
            return;
        }
        self.trimmed_at = Instant::now();
        let n = TRIM_FRAMES;
        for i in 0..n {
            let t = (i as f32 + 0.5) / n as f32;
            for c in 0..2 {
                let a = self.pcm[(n + i) * 2 + c];
                let b = self.pcm[(2 * n + i) * 2 + c];
                self.pcm[(n + i) * 2 + c] = a * (1.0 - t) + b * t;
            }
        }
        // Frames [n, 2n) now blend into [2n, 3n): drop the latter half.
        self.pcm.drain((2 * n) * 2..(3 * n) * 2);
        self.head_us += (n as i64 * 1_000_000) / 48_000;
    }

    fn push_pcm(&mut self, pts_us: i64, n: usize) {
        if self.pcm.is_empty() {
            self.head_us = pts_us;
        }
        self.pcm.extend(&self.scratch[..n * 2]);
    }

    fn accept(&mut self, p: EncodedAudioPacket, clock: &PlayoutClock) {
        if self.epoch != Some(p.epoch) {
            self.epoch = Some(p.epoch);
            self.reset();
            clock.reset();
        }
        // Taken out for the duration of this call to keep borrows simple.
        let Some(mut dec) = self.decoder.take() else { return };
        if let Some(expected) = self.next_seq {
            let gap = p.seq.wrapping_sub(expected);
            if gap > u32::MAX / 2 {
                self.decoder = Some(dec);
                return; // late or duplicate
            }
            if gap > MAX_CONCEAL {
                // A long outage is discontinuous. Rebuffer at the received
                // packet rather than playing a few samples on a stale clock.
                self.reset();
                dec.reset();
                clock.reset();
            } else {
                // FEC can reconstruct only the packet immediately preceding this one.
                for i in 0..gap {
                    let fec = (i + 1 == gap).then_some(&p.data[..]);
                    if let Ok(n) = dec.conceal(fec, &mut self.scratch) {
                        let pts = p.pts_us.saturating_sub(i64::from(gap - i) * 10_000);
                        self.push_pcm(pts, n);
                        self.stats.concealed_packets += 1;
                    }
                }
            }
        }
        self.next_seq = Some(p.seq.wrapping_add(1));
        if let Ok(n) = dec.decode(&p.data, &mut self.scratch) {
            self.push_pcm(p.pts_us, n);
        }
        self.decoder = Some(dec);
        // Bound latency: drop the oldest audio beyond target + margin.
        let max = ms_to_frames(self.target_ms + MAX_EXTRA_MS.max(self.target_ms));
        if self.frames() > max {
            let drop_frames = self.frames() - ms_to_frames(self.target_ms);
            self.pcm.drain(..drop_frames * 2);
            self.head_us += (drop_frames as i64 * 1_000_000) / 48_000;
        }
    }
}

enum Exit {
    Stop,
    Reopen,
}

fn default_device_id(en: &IMMDeviceEnumerator) -> Option<String> {
    // SAFETY: GetId returns a CoTaskMem string we free after copying.
    unsafe {
        let dev = en.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
        let id = dev.GetId().ok()?;
        let s = id.to_string().ok();
        CoTaskMemFree(Some(id.0 as *const _));
        s
    }
}

fn run_device(
    st: &mut State,
    packets: &Receiver<EncodedAudioPacket>,
    clock: &PlayoutClock,
    volume: &AtomicU32,
    balance: &AtomicBool,
    on_stats: &Arc<dyn Fn(PlaybackAudioStats) + Send + Sync>,
    stop: &AtomicBool,
) -> Result<Exit, AudioError> {
    // SAFETY: COM calls on owned interfaces; the render buffer pointer is only
    // written within GetBuffer/ReleaseBuffer for the frames requested.
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device_id = default_device_id(&en);
        let dev = en.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
        let fmt = float_stereo_48k();
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            300_000,
            0,
            &fmt.Format,
            None,
        )?;
        let event: HANDLE = CreateEventW(None, false, false, None)?;
        struct EventGuard(HANDLE);
        impl Drop for EventGuard {
            fn drop(&mut self) {
                // SAFETY: closing our own event handle once.
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
        let _guard = EventGuard(event);
        client.SetEventHandle(event)?;
        let render: IAudioRenderClient = client.GetService()?;
        let buffer_frames = client.GetBufferSize()? as usize;
        let latency_us = client.GetStreamLatency().unwrap_or(0) / 10;
        client.Start()?;
        tracing::info!(buffer_frames, "audio output started");

        let mut last_check = Instant::now();
        let mut stats_at = Instant::now();
        let result = loop {
            if stop.load(Ordering::Relaxed) {
                break Ok(Exit::Stop);
            }
            loop {
                match packets.try_recv() {
                    Ok(p) => st.accept(p, clock),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        let _ = client.Stop();
                        return Ok(Exit::Stop);
                    }
                }
            }
            let _ = WaitForSingleObject(event, 20);

            let padding = match client.GetCurrentPadding() {
                Ok(p) => p as usize,
                Err(e) if e.code() == AUDCLNT_E_DEVICE_INVALIDATED => break Ok(Exit::Reopen),
                Err(e) => break Err(e.into()),
            };
            let avail = buffer_frames.saturating_sub(padding);
            if avail == 0 {
                continue;
            }
            // Video asked for more delay: refill to the new target once
            // (a short silence of exactly the added amount).
            st.relax();
            let want = st.base_ms + clock.extra_ms() as usize;
            if want > st.target_ms {
                st.target_ms = want;
                st.prebuffering = true;
            } else if want < st.target_ms {
                // Less delay needed now: the trim catches up gradually.
                st.target_ms = want;
            }
            st.trim();
            if st.prebuffering && st.frames() >= ms_to_frames(st.target_ms) {
                st.prebuffering = false;
            }
            let ptr = match render.GetBuffer(avail as u32) {
                Ok(p) => p as *mut f32,
                Err(e) if e.code() == AUDCLNT_E_DEVICE_INVALIDATED => break Ok(Exit::Reopen),
                Err(e) => break Err(e.into()),
            };
            let out = std::slice::from_raw_parts_mut(ptr, avail * 2);
            let gain = if super::capture::SUPPRESS_PLAYBACK.load(Ordering::Relaxed) {
                0.0
            } else {
                f32::from_bits(volume.load(Ordering::Relaxed))
            };
            let take = if st.prebuffering { 0 } else { avail.min(st.frames()) };
            for (o, s) in out.iter_mut().zip(st.pcm.drain(..take * 2)) {
                *o = s;
            }
            st.leveler.process(&mut out[..take * 2], balance.load(Ordering::Relaxed));
            out[..take * 2].iter_mut().for_each(|s| *s *= gain);
            out[take * 2..].iter_mut().for_each(|s| *s = 0.0);
            st.head_us += (take as i64 * 1_000_000) / 48_000;
            if !st.prebuffering && take < avail {
                st.underrun();
                st.prebuffering = true;
            }
            let _ = render.ReleaseBuffer(avail as u32, 0);

            if take > 0 {
                // The sample written last plays after everything queued in the device.
                let queued_us = ((padding + avail) as i64 * 1_000_000) / 48_000;
                clock.publish_audio(st.head_us - queued_us - latency_us);
            }

            if last_check.elapsed() >= DEVICE_CHECK {
                last_check = Instant::now();
                if default_device_id(&en) != device_id {
                    tracing::info!("default audio output changed; switching");
                    break Ok(Exit::Reopen);
                }
            }
            if stats_at.elapsed() >= Duration::from_secs(1) {
                st.stats.buffered_ms = (st.frames() / 48) as u32;
                on_stats(st.stats);
                st.stats = PlaybackAudioStats::default();
                stats_at = Instant::now();
            }
        };
        let _ = client.Stop();
        result
    }
}
