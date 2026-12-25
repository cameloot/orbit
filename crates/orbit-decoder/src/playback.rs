use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use orbit_core::{EncodedVideoFrame, PlayoutClock};
use orbit_gpu::{ColorSpace, GpuDevice, Readback, Rect, VideoConverter};
use windows::Win32::Graphics::Direct3D11::{D3D11_BIND_RENDER_TARGET, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_FORMAT_R8G8B8A8_UNORM};
use windows::Win32::Media::MediaFoundation::{MF_VERSION, MFSTARTUP_LITE, MFShutdown, MFStartup};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

use crate::decoder::{DecodedFrame, H264Decoder};
use crate::{DecodeError, PlaybackEvent, PlaybackStats, ViewportSize};

/// Receives `(width, height, fill)`. The implementation provides a buffer of
/// `width * height * 4` bytes and calls `fill` to write RGBA8 pixels into it.
pub type Present = Box<dyn FnMut(u32, u32, &mut dyn FnMut(&mut [u8]) -> bool) + Send>;
pub type Events = Arc<dyn Fn(PlaybackEvent) + Send + Sync>;

/// Late frames this soon after the first picture are start-up noise.
const STARTUP_GRACE: Duration = Duration::from_secs(3);
/// Decode errors in a row, without a picture in between, that count as a
/// dead decoder (the screen is then rebuilt with a bounded retry).
const MAX_DECODE_ERRORS: u32 = 5;
/// Decoded pictures held ahead of presentation (decoder surfaces are scarce).
const MAX_DECODED: usize = 3;
/// Compressed frames are decoded this long before they are due.
const DECODE_AHEAD_US: i64 = 40_000;
/// Compressed frames waiting for their presentation time (~4 s at 60 fps).
/// They are cheap to hold; this is what absorbs the audio-sync delay.
const MAX_PENDING: usize = 240;
/// Byte limit in addition to the count limit: large IDRs can be expensive.
const MAX_PENDING_BYTES: usize = 32 * 1024 * 1024;
/// Frames are shown up to this early (half a 60 Hz frame).
const EARLY_TOLERANCE_US: i64 = 8_000;
/// Beyond this distance from the clock, the timeline is considered broken.
const DISCONTINUITY_US: i64 = 1_500_000;

// COM must be balanced even when Media Foundation fails to start.
struct PlaybackCom(bool);
impl PlaybackCom {
    fn init() -> Self {
        // SAFETY: per-thread COM initialization; Drop runs on this thread.
        Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() })
    }
}
impl Drop for PlaybackCom {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: only after a successful initialization on this thread.
            unsafe {
                CoUninitialize();
            }
        }
    }
}

pub struct VideoPlayback {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl VideoPlayback {
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        gpu: GpuDevice,
        frames: Receiver<EncodedVideoFrame>,
        clock: Arc<PlayoutClock>,
        viewport: Arc<ViewportSize>,
        present: Present,
        request_keyframe: Box<dyn Fn() + Send>,
        events: Events,
        codec: orbit_core::VideoCodec,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let failure = events.clone();
        let thread = std::thread::Builder::new().name("orbit-playback".into()).spawn(move || {
            // SAFETY: per-thread COM/MF initialization, balanced below;
            // the priority call only affects this thread.
            let _com = PlaybackCom::init();
            unsafe {
                // Frames are due on a clock: stay ahead of ordinary work
                // (a game running alongside) like the capture side does.
                let _ = windows::Win32::System::Threading::SetThreadPriority(
                    windows::Win32::System::Threading::GetCurrentThread(),
                    windows::Win32::System::Threading::THREAD_PRIORITY_ABOVE_NORMAL,
                );
            }
            let _mmcss = Mmcss::join();
            // SAFETY: as above.
            unsafe {
                if MFStartup(MF_VERSION, MFSTARTUP_LITE).is_err() {
                    events(PlaybackEvent::Failed("Media Foundation indisponível".into()));
                    return;
                }
            }
            let mut p = Player {
                gpu,
                decoder: None,
                converter: None,
                target: None,
                readback: None,
                queue: VecDeque::new(),
                pending: VecDeque::new(),
                pending_bytes: 0,
                waiting_for_keyframe: true,
                clock,
                viewport,
                present,
                request_keyframe,
                events: events.clone(),
                epoch: None,
                codec,
                errors: 0,
                resyncs: 0,
                decoders: 0,
            };
            p.run(&frames, &s);
            drop(p);
            // SAFETY: balanced with MFStartup above.
            unsafe {
                let _ = MFShutdown();
            }
        });
        let thread = match thread {
            Ok(thread) => Some(thread),
            Err(e) => {
                tracing::warn!(error = %e, "could not start playback worker");
                failure(PlaybackEvent::Failed(e.to_string()));
                None
            }
        };
        Self { stop, thread }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let until = Instant::now() + Duration::from_millis(150);
            while !t.is_finished() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            if t.is_finished() {
                let _ = t.join();
            } else {
                tracing::warn!("decoder teardown still waiting on driver; worker detached");
            }
        }
    }
}

impl Drop for VideoPlayback {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Player {
    gpu: GpuDevice,
    decoder: Option<H264Decoder>,
    converter: Option<VideoConverter>,
    target: Option<(ID3D11Texture2D, (u32, u32))>,
    readback: Option<Readback>,
    queue: VecDeque<DecodedFrame>,
    pending: VecDeque<EncodedVideoFrame>,
    pending_bytes: usize,
    waiting_for_keyframe: bool,
    clock: Arc<PlayoutClock>,
    viewport: Arc<ViewportSize>,
    present: Present,
    request_keyframe: Box<dyn Fn() + Send>,
    events: Events,
    epoch: Option<u32>,
    codec: orbit_core::VideoCodec,
    /// Decode errors since the last picture.
    errors: u32,
    /// Resynchronizations and decoders created so far (logged: memory that
    /// grows along with either one points at the driver).
    resyncs: u32,
    decoders: u32,
}

impl Player {
    fn run(&mut self, frames: &Receiver<EncodedVideoFrame>, stop: &AtomicBool) {
        let mut decoded = Vec::new();
        // decoded, presented, decode ms sum, late
        let mut stats = (0u32, 0u32, 0f32, 0u32);
        let mut last_size = (0, 0);
        let mut stats_at = Instant::now();
        let mut log_at = Instant::now();
        let mut late_streak = 0u32;
        let mut late_window = (0u32, Instant::now());
        // The first seconds after (re)starting are a transient (decoder and
        // audio warming up): late frames then say nothing about the network
        // and must not add permanent delay.
        let mut first_shown: Option<Instant> = None;
        while !stop.load(Ordering::Relaxed) {
            // 1. Receive (wakes early when a frame arrives).
            let wait = self.next_wait();
            match frames.recv_timeout(wait) {
                Ok(f) => {
                    self.accept(f);
                    // A burst must not indefinitely postpone decoding and
                    // presentation while the producer refills the channel.
                    for _ in 0..31 {
                        if stop.load(Ordering::Relaxed) {
                            return;
                        }
                        let Ok(f) = frames.try_recv() else { break };
                        self.accept(f);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }

            // 2. Decode just in time: only frames due soon, never more than
            //    MAX_DECODED pictures ahead. Holding compressed frames instead
            //    of pictures lets playback wait for the audio clock without
            //    dropping anything.
            while self.queue.len() < MAX_DECODED {
                let due = match (self.pending.front(), self.clock.now_us()) {
                    (None, _) => false,
                    (Some(_), None) => true,
                    (Some(f), Some(now)) => {
                        f.pts_us <= now.saturating_add(DECODE_AHEAD_US) || self.pending.len() > MAX_PENDING
                    }
                };
                if !due {
                    break;
                }
                let f = self.pending.pop_front().expect("checked above");
                self.pending_bytes -= f.data.len();
                if !self.ensure_decoder() {
                    return;
                }
                let t0 = Instant::now();
                let mut r = self.decode(&f, &mut decoded);
                if matches!(r, Err(DecodeError::FormatChanged)) && f.keyframe {
                    decoded.clear();
                    self.release_decoder();
                    if !self.ensure_decoder() {
                        return;
                    }
                    r = self.decode(&f, &mut decoded);
                }
                stats.2 += t0.elapsed().as_secs_f32() * 1000.0;
                if let Err(e) = r {
                    decoded.clear();
                    self.release_decoder();
                    if self.gpu_lost() {
                        return;
                    }
                    self.errors += 1;
                    if self.errors >= MAX_DECODE_ERRORS {
                        (self.events)(PlaybackEvent::Failed(e.to_string()));
                        return;
                    }
                    tracing::warn!(error = %e, "decode error; requesting keyframe");
                    self.skip_to_keyframe();
                    (self.request_keyframe)();
                    break;
                }
                stats.0 += decoded.len() as u32;
                if let Some(last) = decoded.last() {
                    last_size = (last.width, last.height);
                    self.errors = 0;
                }
                self.queue.extend(decoded.drain(..));
            }

            // 3. Present what is due, skipping frames already superseded.
            let (presented, late) = self.present_due();
            stats.1 += presented;
            stats.3 += late;
            if presented > 0 && first_shown.is_none() {
                first_shown = Some(Instant::now());
            }
            let settled = first_shown.is_some_and(|t| t.elapsed() >= STARTUP_GRACE);
            if late > 0 && !settled {
                // Warm-up: ignored.
            } else if late > 0 && self.clock.audio_active() {
                // Frames (usually retransmissions) arrive after the audio
                // moved on: ask the audio renderer to play everything later.
                // A single late frame is noise; two within 2 s is a trend.
                if late_window.1.elapsed() > Duration::from_secs(2) {
                    late_window = (0, Instant::now());
                }
                late_window.0 += late;
                if late_window.0 >= 2 && self.clock.bump_extra() {
                    late_window = (0, Instant::now());
                    tracing::info!(extra_ms = self.clock.extra_ms(), "playout delay increased");
                }
            } else if late > 0 {
                late_streak += 1;
                if late_streak >= 3 {
                    // Network jitter is larger than our allowance: add delay.
                    self.clock.delay_video(Duration::from_millis(10));
                    late_streak = 0;
                }
            } else if presented > 0 {
                late_streak = 0;
            }

            let el = stats_at.elapsed();
            if el >= Duration::from_secs(1) {
                if self.gpu_lost() {
                    return;
                }
                if self.clock.relax_extra() {
                    tracing::info!(extra_ms = self.clock.extra_ms(), "playout delay reduced");
                }
                let s = el.as_secs_f32();
                let (w, h) = last_size;
                let st = PlaybackStats {
                    decoded_fps: stats.0 as f32 / s,
                    presented_fps: stats.1 as f32 / s,
                    decode_ms: if stats.0 > 0 { stats.2 / stats.0 as f32 } else { 0.0 },
                    late_frames: stats.3,
                    width: w,
                    height: h,
                };
                if log_at.elapsed() >= Duration::from_secs(5) {
                    log_at = Instant::now();
                    tracing::info!(
                        decoded_fps = %format_args!("{:.1}", st.decoded_fps),
                        presented_fps = %format_args!("{:.1}", st.presented_fps),
                        decode_ms = %format_args!("{:.2}", st.decode_ms),
                        late = st.late_frames,
                        pending = self.pending.len(),
                        audio_clock = self.clock.audio_active(),
                        resyncs = self.resyncs,
                        decoders = self.decoders,
                        "playback"
                    );
                }
                (self.events)(PlaybackEvent::Stats(st));
                stats = (0, 0, 0.0, 0);
                stats_at = Instant::now();
            }
        }
    }

    fn decode(&mut self, f: &EncodedVideoFrame, out: &mut Vec<DecodedFrame>) -> Result<(), DecodeError> {
        let decoder = self.decoder.as_mut().ok_or(DecodeError::NoDecoder)?;
        decoder.decode(&f.data, f.pts_us.saturating_mul(10), out)
    }

    /// Drops the compressed backlog; decoding resumes on the next keyframe.
    fn skip_to_keyframe(&mut self) {
        self.pending.clear();
        self.pending_bytes = 0;
        self.waiting_for_keyframe = true;
    }

    /// Lets go of the decoder and of everything that keeps its surfaces
    /// alive: pictures not shown yet and the converter's cached views.
    fn release_decoder(&mut self) {
        self.queue.clear();
        self.converter = None;
        if self.decoder.take().is_some() {
            // D3D11 destroys released objects on the next flush.
            self.gpu.flush();
        }
    }

    /// After a driver reset nothing made on this device works again. Ending
    /// here frees it (and all its memory) and has the screen rebuilt.
    fn gpu_lost(&self) -> bool {
        let lost = self.gpu.is_lost();
        if lost {
            (self.events)(PlaybackEvent::Failed("GPU device lost (driver reset)".into()));
        }
        lost
    }

    fn accept(&mut self, f: EncodedVideoFrame) {
        if self.epoch != Some(f.epoch) {
            self.epoch = Some(f.epoch);
            self.skip_to_keyframe();
            self.release_decoder();
            self.clock.reset();
            if !f.keyframe {
                (self.request_keyframe)();
            }
        } else if f.keyframe && f.discontinuity {
            // A repair keyframe resets the decoder by itself. Frames received
            // before the gap are intact and still play on time. Never flush
            // the decoder here: it would allocate a new set of surfaces on
            // every repair, tens of MB that some drivers never give back.
            self.resyncs += 1;
        }
        if f.data.len() > MAX_PENDING_BYTES
            || self.pending.len() >= MAX_PENDING * 2
            || self.pending_bytes + f.data.len() > MAX_PENDING_BYTES
        {
            tracing::warn!(pending = self.pending.len(), bytes = self.pending_bytes, "video backlog; resynchronizing");
            self.skip_to_keyframe();
            if !f.keyframe || f.data.len() > MAX_PENDING_BYTES {
                (self.request_keyframe)();
                return;
            }
        }
        if self.waiting_for_keyframe && !f.keyframe {
            return;
        }
        self.waiting_for_keyframe = false;
        self.pending_bytes += f.data.len();
        self.pending.push_back(f);
    }

    fn ensure_decoder(&mut self) -> bool {
        if self.decoder.is_some() {
            return true;
        }
        match H264Decoder::new(&self.gpu, self.codec) {
            Ok(d) => {
                let codec = self.codec.label();
                tracing::info!(gpu = %self.gpu.adapter_name, codec, "hardware decoder ready");
                (self.events)(PlaybackEvent::DecoderReady {
                    name: format!("{codec} DXVA · {}", self.gpu.adapter_name),
                });
                self.decoder = Some(d);
                self.decoders += 1;
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, "decoder unavailable");
                (self.events)(PlaybackEvent::Failed(e.to_string()));
                false
            }
        }
    }

    /// Time until the next thing to do (present the next picture or decode
    /// the next compressed frame), capped so new frames are noticed quickly.
    fn next_wait(&self) -> Duration {
        let Some(now) = self.clock.now_us() else {
            return if self.pending.is_empty() && self.queue.is_empty() {
                Duration::from_millis(20)
            } else {
                Duration::ZERO
            };
        };
        let mut due_in = i64::MAX;
        if let Some(f) = self.queue.front() {
            due_in = due_in.min((f.pts_100ns / 10).saturating_sub(EARLY_TOLERANCE_US).saturating_sub(now));
        }
        if self.queue.len() < MAX_DECODED
            && let Some(f) = self.pending.front()
        {
            due_in = due_in.min(f.pts_us.saturating_sub(DECODE_AHEAD_US).saturating_sub(now));
        }
        if due_in == i64::MAX {
            return Duration::from_millis(20);
        }
        Duration::from_micros(due_in.clamp(0, 20_000) as u64)
    }

    fn present_due(&mut self) -> (u32, u32) {
        let mut late = 0;
        let Some(front_pts) = self.queue.front().map(|f| f.pts_100ns / 10) else { return (0, 0) };
        let now = match self.clock.now_us() {
            Some(n) if front_pts.abs_diff(n) < DISCONTINUITY_US as u64 => n,
            _ => {
                if self.clock.audio_active() {
                    // Audio leads; drop video that is hopelessly behind or wait.
                    match self.clock.now_us() {
                        Some(n) if front_pts < n => {
                            self.queue.pop_front();
                            return (0, 1);
                        }
                        _ => return (0, 0),
                    }
                }
                self.clock.anchor_video(front_pts);
                return (0, 0);
            }
        };
        let mut chosen = None;
        while let Some(f) = self.queue.front() {
            if f.pts_100ns / 10 > now.saturating_add(EARLY_TOLERANCE_US) {
                break;
            }
            if let Some(prev) = chosen.replace(self.queue.pop_front().expect("front exists")) {
                drop::<DecodedFrame>(prev);
                late += 1;
            }
        }
        match chosen {
            Some(f) => match self.show(&f) {
                Ok(()) => (1, late),
                Err(e) => {
                    tracing::debug!(error = %e, "present failed");
                    (0, late)
                }
            },
            None => (0, late),
        }
    }

    fn show(&mut self, f: &DecodedFrame) -> Result<(), crate::DecodeError> {
        let (vw, vh) = self.viewport.get();
        // Suspended (window hidden or covered, or a screen off the floating
        // window): decoding continues, nothing is converted or read back.
        if (1..=2).contains(&vw) && (1..=2).contains(&vh) {
            return Ok(());
        }
        let (vw, vh) = if vw == 0 || vh == 0 { (f.width, f.height) } else { (vw, vh) };
        // Display-sized conversion, never above the stream's own resolution.
        let fit = Rect::fit(f.width, f.height, vw.min(f.width), vh.min(f.height));
        let out = (fit.w.max(2), fit.h.max(2));
        if self.converter.as_ref().is_none_or(|c| c.input_size() != (f.width, f.height) || c.output_size() != out) {
            self.converter = Some(VideoConverter::new(
                &self.gpu,
                (f.width, f.height),
                DXGI_FORMAT_NV12,
                ColorSpace::Bt709Limited,
                out,
                DXGI_FORMAT_R8G8B8A8_UNORM,
                ColorSpace::Rgb,
                60,
            )?);
            self.target =
                Some((self.gpu.texture(out.0, out.1, DXGI_FORMAT_R8G8B8A8_UNORM, D3D11_BIND_RENDER_TARGET)?, out));
            self.readback = Some(Readback::new(&self.gpu, out.0, out.1, DXGI_FORMAT_R8G8B8A8_UNORM)?);
        }
        let (target, _) = self.target.as_ref().expect("set above");
        self.converter.as_mut().expect("set above").blit(
            &f.texture,
            f.slice,
            Rect::full(f.width, f.height),
            target,
            Rect::full(out.0, out.1),
        )?;
        let readback = self.readback.as_ref().expect("set above");
        let target = target.clone();
        (self.present)(out.0, out.1, &mut |buf| readback.read(&target, buf).is_ok());
        Ok(())
    }
}

/// Windows' multimedia scheduler (MMCSS "Playback", as video players use)
/// for the current thread; left on drop.
struct Mmcss(Option<windows::Win32::Foundation::HANDLE>);

impl Mmcss {
    fn join() -> Self {
        let mut index = 0u32;
        // SAFETY: the task name is a static NUL-terminated string.
        let h = unsafe {
            windows::Win32::System::Threading::AvSetMmThreadCharacteristicsW(windows::core::w!("Playback"), &mut index)
        };
        Self(h.ok())
    }
}

impl Drop for Mmcss {
    fn drop(&mut self) {
        if let Some(h) = self.0 {
            // SAFETY: the handle came from AvSetMmThreadCharacteristicsW on
            // this same thread.
            unsafe {
                let _ = windows::Win32::System::Threading::AvRevertMmThreadCharacteristics(h);
            }
        }
    }
}
