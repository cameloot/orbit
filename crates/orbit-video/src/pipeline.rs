use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::sync_channel;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bytes::Bytes;
use orbit_capture::{Capturer, ContentProbe};
use orbit_core::{Demand, EncodedVideoFrame, FrameRate, StreamProfile, Tier, VideoBitrate};
use orbit_gpu::{AsyncReadback, ColorSpace, GpuDevice, Rect, VideoConverter, qpc_100ns};
use windows::Win32::Graphics::Direct3D11::{D3D11_BIND_RENDER_TARGET, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_FORMAT_R8G8B8A8_UNORM,
};

use crate::encoder::{EncodedPacket, H264Encoder, RateControl};
use crate::mf::MfRuntime;
use crate::{ActiveVideo, PipelineEvent, VideoError, VideoPipelineConfig, VideoStats, encode_size, fit_within};

/// Encoder input surfaces in rotation (encoder pipeline depth is ~2-3).
const RING: usize = 6;
const MIN_KEYFRAME_GAP: Duration = Duration::from_millis(1000);
const PROBE_EVERY: Duration = Duration::from_secs(1);
const STALL_AFTER: Duration = Duration::from_secs(4);
/// Longest the capture thread sleeps with nothing to do: bounds how late a
/// keyframe request or a light-stream change can be noticed.
const IDLE_WAIT: Duration = Duration::from_millis(8);
/// Lite encode: 30 fps (60 with the smooth profile), created on demand,
/// dropped when unused.
const LITE_FPS: u32 = 30;
/// Text mode's light encode: full-size text at a reading pace.
const TEXT_LITE_FPS: u32 = 15;
/// Text mode: once the screen stops changing for this long, the last image
/// is encoded again a few times so the encoder spends the idle bits on
/// sharpening it (a scrolled page settles crisp instead of staying soft).
const REFINE_AFTER: Duration = Duration::from_millis(200);
const REFINE_PASSES: u8 = 3;
const LITE_RING: usize = 4;
const LITE_CHECK: Duration = Duration::from_millis(500);
const LITE_IDLE_DROP: Duration = Duration::from_secs(15);
const LITE_RETRY: Duration = Duration::from_secs(30);
/// 720p from this bitrate up, 540p below `LITE_540_BELOW` (hysteresis).
const LITE_720_FROM: u32 = 2500;
const LITE_540_BELOW: u32 = 1800;
/// Quality profile: the light encode keeps 1080p from here (hysteresis below).
const LITE_1080_FROM: u32 = 6000;
const LITE_1080_BELOW: u32 = 5000;
/// Main bitrate changes: cuts apply quickly, raises are spaced out.
const MAIN_CUT_EVERY: Duration = Duration::from_millis(500);
const MAIN_RAISE_EVERY: Duration = Duration::from_secs(2);
const MAIN_MIN_KBPS: u32 = 600;
/// A light-stream resolution change must be wanted this long, and the
/// stream must have lived this long, before the encoder is rebuilt
/// (each rebuild costs a keyframe and a visible hitch).
const LITE_RESIZE_AFTER: Duration = Duration::from_secs(15);
const LITE_MIN_LIFETIME: Duration = Duration::from_secs(45);
/// Once live bitrate changes proved unreliable, the encoder is rebuilt
/// instead, for changes of at least this much and not more often than this.
const REBUILD_MIN_CHANGE_PCT: u32 = 15;
const REBUILD_CUT_EVERY: Duration = Duration::from_secs(3);
const REBUILD_RAISE_EVERY: Duration = Duration::from_secs(10);

/// Some drivers stop enforcing the bitrate after a live change (an RX 5600 XT
/// kept sending 40 to 60 Mbps for a 17 Mbps target). Three seconds in a row
/// well above the target, keyframes aside, means the rate control is gone.
#[derive(Default)]
struct RateWatch {
    over: u32,
}

impl RateWatch {
    fn broken(&mut self, kbps: u32, target: u32, keyframe: bool) -> bool {
        if keyframe || target == 0 {
            return false;
        }
        if kbps > target * 3 / 2 + 300 {
            self.over += 1;
        } else {
            self.over = 0;
        }
        if self.over >= 3 {
            self.over = 0;
            return true;
        }
        false
    }
}

pub type FrameSink = Box<dyn FnMut(Tier, EncodedVideoFrame) + Send>;
pub type KeyframeQuery = Box<dyn FnMut(Tier) -> bool + Send>;
/// Encodes the session needs. With neither, the pipeline captures (for the
/// local preview) but encodes nothing.
pub type DemandQuery = Box<dyn FnMut() -> Demand + Send>;
pub type Events = Arc<dyn Fn(PipelineEvent) + Send + Sync>;

pub struct VideoPipeline {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    pub active: ActiveVideo,
}

impl VideoPipeline {
    /// Starts capture + encode on a dedicated thread. Returns once the encoder
    /// is configured (or with the reason it could not be).
    pub fn start(
        gpu: GpuDevice,
        mut cfg: VideoPipelineConfig,
        sink: FrameSink,
        keyframe_wanted: KeyframeQuery,
        demand: DemandQuery,
        events: Events,
    ) -> Result<Self, VideoError> {
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = sync_channel(1);
        let stop2 = stop.clone();
        let thread = std::thread::Builder::new()
            .name("orbit-video".into())
            .spawn(move || {
                init_thread();
                let _mf = match MfRuntime::start() {
                    Ok(m) => m,
                    Err(e) => {
                        let _ = ready_tx.send(Err(VideoError::from(e)));
                        return;
                    }
                };
                match Worker::new(gpu, &mut cfg) {
                    Ok(mut w) => {
                        if ready_tx.send(Ok(w.active.clone())).is_err() || stop2.load(Ordering::Relaxed) {
                            return;
                        }
                        let active = stop2.clone();
                        let mut sink = sink;
                        let guarded: FrameSink = Box::new(move |tier, frame| {
                            if !active.load(Ordering::Relaxed) {
                                sink(tier, frame);
                            }
                        });
                        w.run(&cfg, &stop2, guarded, keyframe_wanted, demand, &events);
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                    }
                }
            })
            .map_err(|e| VideoError::Api(e.to_string()))?;
        let active = match ready_rx.recv_timeout(Duration::from_secs(15)) {
            Ok(result) => result?,
            Err(_) => {
                stop.store(true, Ordering::Relaxed);
                return Err(VideoError::Api("video encoder startup timed out".into()));
            }
        };
        Ok(Self { stop, thread: Some(thread), active })
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let until = Instant::now() + Duration::from_millis(250);
            while !t.is_finished() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            if t.is_finished() {
                let _ = t.join();
            } else {
                tracing::warn!("encoder teardown still waiting on driver; worker detached");
            }
        }
    }
}

impl Drop for VideoPipeline {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The capture/encode thread runs just above normal priority. Not in the
/// multimedia scheduler's realtime band: it wakes only when a frame arrives,
/// and a game in the foreground must keep its CPU time.
fn init_thread() {
    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
    // SAFETY: per-thread initialization calls without pointer arguments.
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
    }
}

struct Preview {
    viewport: std::sync::Arc<orbit_core::ViewportSize>,
    converter: Option<VideoConverter>,
    target: Option<ID3D11Texture2D>,
    readback: Option<AsyncReadback>,
    sink: crate::PreviewSink,
    size: (u32, u32),
    last: Instant,
    every: Duration,
}

/// Reduced encode for viewers on weak links.
struct Lite {
    encoder: H264Encoder,
    ring: Vec<ID3D11Texture2D>,
    ring_next: usize,
    last_surface: Option<usize>,
    converter: Option<VideoConverter>,
    size: (u32, u32),
    kbps: u32,
    fps: u32,
    /// The encoder accepted a bitrate change while running.
    dynamic: bool,
    /// Its bitrate was changed live at least once.
    retuned: bool,
    watch: RateWatch,
    keys: u32,
    last_rate_change: Instant,
    last_encode: Instant,
    pending_key: bool,
    last_key: Instant,
    seq: u64,
    last_pts: i64,
    awaiting_since: Option<Instant>,
    encoded: u32,
    bytes: u64,
    created: Instant,
}

impl Lite {
    fn new(
        gpu: &GpuDevice,
        size: (u32, u32),
        kbps: u32,
        fps: u32,
        dynamic: bool,
        cfg: &VideoPipelineConfig,
    ) -> Result<Self, VideoError> {
        let rate = RateControl {
            quality: if cfg.gpu_budget == orbit_core::GpuBudget::Light { 55 } else { 80 },
            ..RateControl::standard(kbps)
        };
        let encoder = H264Encoder::new(gpu, size.0, size.1, fps, rate, cfg.encoder, cfg.codec)?;
        let ring = (0..LITE_RING).map(|_| gpu.encoder_surface(size.0, size.1)).collect::<Result<Vec<_>, _>>()?;
        let past = Instant::now() - Duration::from_secs(10);
        Ok(Self {
            encoder,
            ring,
            ring_next: 0,
            last_surface: None,
            converter: None,
            size,
            kbps,
            fps,
            dynamic,
            retuned: false,
            watch: RateWatch::default(),
            keys: 0,
            last_rate_change: Instant::now(),
            last_encode: past,
            pending_key: true,
            last_key: past,
            seq: 0,
            last_pts: i64::MIN,
            awaiting_since: None,
            encoded: 0,
            bytes: 0,
            created: Instant::now(),
        })
    }

    fn key_now(&self) -> bool {
        self.pending_key && self.last_key.elapsed() >= MIN_KEYFRAME_GAP
    }

    fn submit(&mut self, surface: usize, pts: i64, key: bool) -> Result<(), VideoError> {
        let s = self.ring[surface].clone();
        self.encoder.submit(&s, pts, key)?;
        self.last_pts = pts;
        self.last_encode = Instant::now();
        self.awaiting_since.get_or_insert_with(Instant::now);
        if key {
            self.pending_key = false;
            self.last_key = Instant::now();
        }
        Ok(())
    }
}

/// Main encode rate control by profile. Quality gives detailed scenes (text,
/// pixel art) a longer burst budget and keyframes less often, so the
/// periodic keyframe does not visibly soften the picture.
fn main_rate(cfg: &VideoPipelineConfig) -> RateControl {
    let kbps = cfg.bitrate.kbps();
    let quality = match cfg.gpu_budget {
        orbit_core::GpuBudget::Light => 55,
        orbit_core::GpuBudget::Balanced => 80,
        orbit_core::GpuBudget::Adaptive | orbit_core::GpuBudget::Quality => 100,
    };
    let mut rate = RateControl::standard(kbps);
    rate.quality = quality;
    rate.vbv_ms = match cfg.profile {
        StreamProfile::Balanced => 500,
        StreamProfile::Quality => 1000,
        StreamProfile::Smooth => 350,
    };
    rate
}

/// Lite output size for a bitrate: 720p or 540p, and 1080p with the quality
/// profile when the link allows (never above the main size). Text mode
/// always keeps 1080p: small text is unreadable below it, so weak links get
/// fewer frames instead of fewer pixels.
fn lite_size(
    main: (u32, u32),
    kbps: u32,
    current: Option<(u32, u32)>,
    profile: StreamProfile,
    text: bool,
) -> (u32, u32) {
    if text {
        return fit_within(main, (1920, 1080));
    }
    let was = current.map_or(0, |c| c.1);
    let r1080 = profile == StreamProfile::Quality && (kbps >= LITE_1080_FROM || (was > 720 && kbps >= LITE_1080_BELOW));
    let r720 = kbps >= LITE_720_FROM || (was > 540 && kbps >= LITE_540_BELOW);
    let target = if r1080 {
        (1920, 1080)
    } else if r720 {
        (1280, 720)
    } else {
        (960, 540)
    };
    fit_within(main, target)
}

/// The part of a captured frame that is shared (all of it without a crop).
fn source_rect(content: (u32, u32), crop: Option<orbit_core::Crop>) -> Rect {
    match crop {
        Some(c) => {
            let (x, y, w, h) = c.pixels(content.0, content.1);
            Rect { x, y, w, h }
        }
        None => Rect::full(content.0, content.1),
    }
}

fn convert_into(
    gpu: &GpuDevice,
    converter: &mut Option<VideoConverter>,
    frame: &orbit_capture::CapturedFrame,
    crop: Option<orbit_core::Crop>,
    dst: &ID3D11Texture2D,
    out_size: (u32, u32),
    fps: u32,
) -> Result<(), VideoError> {
    let content = frame.content;
    let src = source_rect(content, crop);
    if converter.as_ref().is_none_or(|c| c.input_size() != content) {
        *converter = Some(VideoConverter::new(
            gpu,
            content,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            ColorSpace::Rgb,
            out_size,
            DXGI_FORMAT_NV12,
            ColorSpace::Bt709Limited,
            fps,
        )?);
    }
    let dst_rect = Rect::fit(src.w, src.h, out_size.0, out_size.1);
    converter.as_mut().expect("set above").blit(&frame.texture, 0, src, dst, dst_rect)?;
    Ok(())
}

struct Worker {
    gpu: GpuDevice,
    capturer: Capturer,
    encoder: H264Encoder,
    converter: Option<VideoConverter>,
    ring: Vec<ID3D11Texture2D>,
    ring_next: usize,
    last_surface: Option<usize>,
    out_size: (u32, u32),
    fps: u32,
    probe: Option<ContentProbe>,
    preview: Option<Preview>,
    active: ActiveVideo,
    lite: Option<Lite>,
    /// Lite wanted but could not be created: lite viewers get the main encode.
    lite_failed_at: Option<Instant>,
    /// A different light resolution wanted since this instant.
    lite_resize: Option<((u32, u32), Instant)>,
    /// Main encoder bitrate right now (≤ configured).
    main_kbps: u32,
    /// The main encoder accepts bitrate changes while running.
    main_dynamic: bool,
    main_rate_at: Instant,
    /// The main bitrate was changed live at least once.
    main_retuned: bool,
    main_watch: RateWatch,
    /// Live bitrate changes proved unreliable on this GPU: new light
    /// encoders are rebuilt instead of retuned.
    lite_static: bool,
    /// Shared region of the source.
    crop: Option<orbit_core::Crop>,
}

impl Worker {
    fn new(gpu: GpuDevice, cfg: &mut VideoPipelineConfig) -> Result<Self, VideoError> {
        // Let WGC deliver slightly faster than the target so pacing never
        // starves; "source" rate lifts the compositor's default cap.
        cfg.frame_rate = cfg.gpu_budget.initial_rate(cfg.frame_rate);
        let min_interval = match cfg.frame_rate.fixed() {
            Some(f) => 10_000_000 / i64::from(f) * 9 / 10,
            None => 20_000, // 2 ms
        };
        let capturer = Capturer::start(&gpu, cfg.source, cfg.capture_cursor, Some(min_interval))?;
        let crop = cfg.crop.filter(|c| c.valid());
        let shared = source_rect(capturer.source_size, crop);
        // Prefer the requested quality; progressively lower the cost only
        // when a driver rejects initialization (no permanent preference edits).
        let candidates = crate::compatibility_modes(cfg.codec, cfg.resolution, cfg.frame_rate, cfg.bitrate.kbps());
        let requested = candidates[0];
        let mut tried = Vec::new();
        let mut selected = None;
        let mut last_error = VideoError::NoEncoder;
        for (codec, resolution, frame_rate, kbps) in candidates {
            let size = encode_size((shared.w, shared.h), resolution);
            let fps = frame_rate.fixed().unwrap_or(60);
            let identity = (codec, size, fps, kbps);
            if tried.contains(&identity) {
                continue;
            }
            tried.push(identity);
            cfg.codec = codec;
            cfg.resolution = resolution;
            cfg.frame_rate = frame_rate;
            cfg.bitrate = VideoBitrate::from_kbps(kbps).expect("validated bitrate");
            match H264Encoder::new(&gpu, size.0, size.1, fps, main_rate(cfg), cfg.encoder, codec) {
                Ok(encoder) => {
                    match (0..RING).map(|_| gpu.encoder_surface(size.0, size.1)).collect::<Result<Vec<_>, _>>() {
                        Ok(ring) => {
                            selected = Some((encoder, ring, size, fps));
                            break;
                        }
                        Err(e) => last_error = e.into(),
                    }
                }
                Err(e) => last_error = e,
            }
            tracing::warn!(error = %last_error, ?codec, ?size, fps, kbps, "trying a compatible encoder mode");
        }
        let (encoder, ring, out_size, fps) = selected.ok_or(last_error)?;
        let probe = ContentProbe::new(&gpu).ok();
        let preview = cfg.preview.clone().map(|(viewport, sink)| Preview {
            viewport,
            converter: None,
            target: None,
            readback: None,
            sink,
            size: (0, 0),
            last: Instant::now(),
            every: Duration::from_nanos(1_000_000_000 / u64::from(cfg.preview_fps.clamp(1, 30))),
        });
        let active = ActiveVideo {
            compatibility_fallback: requested != (cfg.codec, cfg.resolution, cfg.frame_rate, cfg.bitrate.kbps()),
            bitrate_kbps: cfg.bitrate.kbps(),
            width: out_size.0,
            height: out_size.1,
            fps,
            encoder: encoder.info.clone(),
            codec: cfg.codec,
        };
        Ok(Self {
            gpu,
            capturer,
            encoder,
            converter: None,
            ring,
            ring_next: 0,
            last_surface: None,
            out_size,
            fps,
            probe,
            preview,
            active,
            lite: None,
            lite_failed_at: None,
            lite_resize: None,
            main_kbps: cfg.bitrate.kbps(),
            main_dynamic: true,
            main_rate_at: Instant::now(),
            main_retuned: false,
            main_watch: RateWatch::default(),
            lite_static: false,
            crop,
        })
    }

    /// Light encode frame rate: the smooth profile keeps the motion, text
    /// mode trades frames for its full-size picture.
    fn lite_fps(&self, cfg: &VideoPipelineConfig) -> u32 {
        if cfg.text_mode {
            TEXT_LITE_FPS.min(self.fps)
        } else if cfg.profile == StreamProfile::Smooth {
            self.fps.min(60)
        } else {
            LITE_FPS.min(self.fps)
        }
    }

    /// A fresh main encoder at the current bitrate (the next frame is a
    /// keyframe). Used when live bitrate changes are not honoured.
    fn rebuild_main(&mut self, cfg: &VideoPipelineConfig) -> bool {
        let rate = RateControl { kbps: self.main_kbps, ..main_rate(cfg) };
        match H264Encoder::new(&self.gpu, self.out_size.0, self.out_size.1, self.fps, rate, cfg.encoder, cfg.codec) {
            Ok(e) => {
                self.encoder = e;
                self.main_rate_at = Instant::now();
                tracing::info!(kbps = self.main_kbps, "main encoder rebuilt at the new bitrate");
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, "main encoder rebuild failed");
                false
            }
        }
    }

    fn convert(&mut self, frame: &orbit_capture::CapturedFrame, dst: &ID3D11Texture2D) -> Result<(), VideoError> {
        convert_into(&self.gpu, &mut self.converter, frame, self.crop, dst, self.out_size, self.fps)
    }

    /// Creates, retunes or drops the lite encode to match what viewers need.
    fn manage_lite(&mut self, cfg: &VideoPipelineConfig, wanted: Option<u32>, idle_since: &mut Option<Instant>) {
        let Some(kbps) = wanted else {
            if self.lite.is_some() && idle_since.get_or_insert_with(Instant::now).elapsed() >= LITE_IDLE_DROP {
                self.lite = None;
                tracing::info!("light quality stream stopped");
            }
            self.lite_failed_at = None;
            return;
        };
        *idle_since = None;
        let current = self.lite.as_ref().map(|l| l.size);
        let mut size = lite_size(self.out_size, kbps, current, cfg.profile, cfg.text_mode);
        // Resolution changes need to be wanted for a while (bitrate wobbles
        // around the thresholds must not rebuild the encoder every few seconds).
        if let Some(l) = self.lite.as_ref() {
            if l.size == size {
                self.lite_resize = None;
            } else {
                let since = match self.lite_resize {
                    Some((s, t)) if s == size => t,
                    _ => {
                        self.lite_resize = Some((size, Instant::now()));
                        Instant::now()
                    }
                };
                if since.elapsed() < LITE_RESIZE_AFTER || l.created.elapsed() < LITE_MIN_LIFETIME {
                    size = l.size;
                }
            }
        }
        let recreate = match self.lite.as_mut() {
            None => self.lite_failed_at.is_none_or(|t| t.elapsed() >= LITE_RETRY),
            Some(l) if l.size != size => true,
            Some(l) => {
                let diff = l.kbps.abs_diff(kbps) * 100 / l.kbps.max(1);
                if diff >= 8 && l.last_rate_change.elapsed() >= Duration::from_secs(1) {
                    l.last_rate_change = Instant::now();
                    if l.dynamic && l.encoder.set_bitrate(kbps) {
                        l.kbps = kbps;
                        l.retuned = true;
                        false
                    } else {
                        l.dynamic = false;
                        diff >= 25 && l.created.elapsed() >= REBUILD_CUT_EVERY
                    }
                } else {
                    false
                }
            }
        };
        if !recreate {
            return;
        }
        self.lite = None;
        let fps = self.lite_fps(cfg);
        match Lite::new(&self.gpu, size, kbps, fps, !self.lite_static, cfg) {
            Ok(l) => {
                tracing::info!(w = size.0, h = size.1, kbps, "light quality stream ready");
                self.lite = Some(l);
                self.lite_failed_at = None;
            }
            Err(e) => {
                tracing::warn!(error = %e, "light quality stream unavailable; weak links get the main stream");
                self.lite_failed_at = Some(Instant::now());
            }
        }
    }

    /// Follows the bitrate the receivers' links can take (never above the
    /// configured one). Same resolution and frame rate, fewer bits. Returns
    /// true when the encoder was rebuilt (the next frame must be a keyframe).
    fn retune_main(&mut self, wanted: Option<u32>, cfg: &VideoPipelineConfig) -> bool {
        let configured = cfg.bitrate.kbps();
        let Some(k) = wanted else { return false };
        let k = k.clamp(MAIN_MIN_KBPS.min(configured), configured);
        if k == self.main_kbps {
            return false;
        }
        let up = k > self.main_kbps;
        let change = self.main_kbps.abs_diff(k) * 100 / self.main_kbps.max(1);
        if !self.main_dynamic {
            let wait = if up { REBUILD_RAISE_EVERY } else { REBUILD_CUT_EVERY };
            if change < REBUILD_MIN_CHANGE_PCT || self.main_rate_at.elapsed() < wait {
                return false;
            }
            let old = self.main_kbps;
            self.main_kbps = k;
            if self.rebuild_main(cfg) {
                return true;
            }
            self.main_kbps = old;
            return false;
        }
        let wait = if up { MAIN_RAISE_EVERY } else { MAIN_CUT_EVERY };
        if (change < 5 && k != configured) || self.main_rate_at.elapsed() < wait {
            return false;
        }
        self.main_rate_at = Instant::now();
        if self.encoder.set_bitrate(k) {
            self.main_kbps = k;
            self.main_retuned = true;
        } else {
            self.main_dynamic = false;
            tracing::info!("encoder does not accept live bitrate changes; it will be rebuilt instead");
        }
        false
    }

    /// Encodes `frame` for the lite stream when due.
    fn lite_frame(&mut self, frame: &orbit_capture::CapturedFrame, pts: i64) -> Result<(), VideoError> {
        let gpu = self.gpu.clone();
        let crop = self.crop;
        let Some(l) = self.lite.as_mut() else { return Ok(()) };
        let gap = Duration::from_nanos(1_000_000_000 / u64::from(l.fps)) * 85 / 100;
        if l.last_encode.elapsed() < gap || !l.encoder.can_accept() {
            return Ok(());
        }
        let idx = l.ring_next;
        l.ring_next = (idx + 1) % LITE_RING;
        let surface = l.ring[idx].clone();
        convert_into(&gpu, &mut l.converter, frame, crop, &surface, l.size, l.fps)?;
        let key = l.key_now();
        l.submit(idx, pts.max(l.last_pts + 1), key)?;
        l.last_surface = Some(idx);
        Ok(())
    }

    fn preview(&mut self, frame: &orbit_capture::CapturedFrame) -> Result<(), VideoError> {
        let out_size = self.out_size;
        let Some(p) = self.preview.as_mut() else { return Ok(()) };
        if p.last.elapsed() < p.every {
            return Ok(());
        }
        p.last = Instant::now();
        // Displayed size, capped at what viewers actually receive.
        // Nothing on screen (window hidden or covered): no conversion, no
        // readback.
        let (vw, vh) = p.viewport.get();
        if vw <= 2 || vh <= 2 {
            return Ok(());
        }
        let fit = Rect::fit(out_size.0, out_size.1, vw.min(out_size.0), vh.min(out_size.1));
        let size = (fit.w.max(2), fit.h.max(2));
        let content = frame.content;
        let src = source_rect(content, self.crop);
        // Deliver the previous preview if the GPU finished it (never waits).
        if let Some(rb) = p.readback.as_mut()
            && rb.has_pending()
        {
            let (w, h) = rb.size();
            (p.sink.0)(w, h, &mut |buf| rb.try_take(buf));
        }
        if size != p.size || p.target.is_none() {
            p.size = size;
            p.converter = None;
            p.target = Some(self.gpu.texture(size.0, size.1, DXGI_FORMAT_R8G8B8A8_UNORM, D3D11_BIND_RENDER_TARGET)?);
            p.readback = Some(AsyncReadback::new(&self.gpu, size.0, size.1, DXGI_FORMAT_R8G8B8A8_UNORM, 3)?);
        }
        if p.converter.as_ref().is_none_or(|c| c.input_size() != content) {
            p.converter = Some(VideoConverter::new(
                &self.gpu,
                content,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                ColorSpace::Rgb,
                size,
                DXGI_FORMAT_R8G8B8A8_UNORM,
                ColorSpace::Rgb,
                60,
            )?);
        }
        let target = p.target.as_ref().expect("set above");
        let rect = Rect::fit(src.w, src.h, size.0, size.1);
        p.converter.as_mut().expect("set above").blit(&frame.texture, 0, src, target, rect)?;
        p.readback.as_mut().expect("set above").submit(target);
        Ok(())
    }

    fn run(
        &mut self,
        cfg: &VideoPipelineConfig,
        stop: &AtomicBool,
        mut sink: FrameSink,
        mut keyframe_wanted: KeyframeQuery,
        mut demand: DemandQuery,
        events: &Events,
    ) {
        // Pacing is driven by capture: a frame is encoded as soon as it
        // arrives, provided enough time passed since the previous one. A fixed
        // timer would drift against the compositor and skip frames (judder).
        // The 15% tolerance absorbs vsync jitter so a 60 Hz source really
        // yields 60 fps, and a 30 fps target takes every other frame.
        let min_gap = match cfg.frame_rate {
            FrameRate::Source => Duration::ZERO,
            _ => Duration::from_nanos(1_000_000_000 / u64::from(self.fps)) * 85 / 100,
        };
        let mut pacer = crate::pacing::AdaptivePacer::new(self.fps);
        let adaptive = cfg.gpu_budget == orbit_core::GpuBudget::Adaptive;
        let base = cfg.clock_base_100ns;
        let mut packets: Vec<EncodedPacket> = Vec::new();
        let mut seq = 0u64;
        let mut pending: Option<orbit_capture::CapturedFrame> = None;
        let mut pending_key = true;
        let mut main_needs_key = true;
        let mut last_key = Instant::now() - MIN_KEYFRAME_GAP;
        let mut last_encode = Instant::now() - Duration::from_secs(1);
        let mut last_pts = i64::MIN;
        let mut last_output = Instant::now();
        // Set on submit, cleared by any output: detects a hung encoder without
        // confusing it with a static screen (which submits nothing).
        let mut awaiting_output = false;
        let mut waiting_input: Option<Instant> = None;
        let mut last_probe = Instant::now();
        let mut protected = false;
        let mut stats = VideoStats::default();
        let (mut captured, mut encoded, mut bytes, mut dropped, mut keys) = (0u32, 0u32, 0u64, 0u32, 0u32);
        let mut latency_sum = 0f32;
        let mut stats_at = Instant::now();
        let mut log_at = Instant::now();
        let mut lite_check = Instant::now() - LITE_CHECK;
        let mut lite_idle: Option<Instant> = None;
        // Lite viewers exist but no lite encoder: they get the main frames.
        let mut lite_fallback = false;
        let mut lite_on = false;
        let mut lite_needs_key = true;
        let mut lite_seq = 0u64;
        // Somebody receives the main encode (otherwise it idles).
        let mut main_on = false;
        // Text mode passes left to sharpen the image the screen settled on.
        let mut refine_left = 0u8;

        while !stop.load(Ordering::Relaxed) {
            let mut busy = false;

            // 1. Finished packets → network (non-blocking).
            if let Err(e) = self.encoder.poll(&mut packets) {
                events(PipelineEvent::Failed(e.to_string()));
                return;
            }
            for p in packets.drain(..) {
                busy = true;
                last_output = Instant::now();
                awaiting_output = false;
                encoded += 1;
                bytes += p.data.len() as u64;
                latency_sum += p.latency_ms;
                keys += u32::from(p.keyframe);
                if main_needs_key && !p.keyframe {
                    continue;
                }
                let discontinuity = main_needs_key;
                main_needs_key = false;
                let frame = EncodedVideoFrame {
                    epoch: cfg.epoch,
                    seq,
                    pts_us: p.pts_100ns.max(0) / 10,
                    keyframe: p.keyframe,
                    discontinuity,
                    data: Bytes::from(p.data),
                };
                if lite_fallback && (!lite_needs_key || frame.keyframe) {
                    let mut light = frame.clone();
                    light.seq = lite_seq;
                    light.discontinuity = lite_needs_key;
                    lite_needs_key = false;
                    lite_seq = lite_seq.wrapping_add(1);
                    sink(Tier::Lite, light);
                }
                sink(Tier::Main, frame);
                seq += 1;
            }

            // 1b. Lite stream lifecycle and output.
            if lite_check.elapsed() >= LITE_CHECK {
                lite_check = Instant::now();
                let d = demand();
                self.manage_lite(cfg, d.lite_kbps, &mut lite_idle);
                let wanted = d.lite_kbps.is_some();
                if wanted && !lite_on {
                    if let Some(l) = self.lite.as_mut() {
                        l.pending_key = true;
                    }
                    lite_needs_key = true;
                }
                lite_on = wanted;
                if self.retune_main(d.main_kbps, cfg) {
                    pending_key = true;
                    main_needs_key = true;
                    awaiting_output = false;
                }
                let fallback = d.lite_kbps.is_some() && self.lite.as_ref().is_none_or(|l| l.seq == 0);
                if fallback && !lite_fallback {
                    pending_key = true;
                    lite_needs_key = true;
                }
                lite_fallback = fallback;
                let need_main = d.main_kbps.is_some() || lite_fallback;
                if need_main && !main_on {
                    pending_key = true; // resuming: start with a keyframe
                }
                main_on = need_main;
            }
            let mut lite_failed = false;
            if let Some(l) = self.lite.as_mut() {
                if l.encoder.poll(&mut packets).is_err() {
                    lite_failed = true;
                    packets.clear();
                }
                for p in packets.drain(..) {
                    busy = true;
                    l.awaiting_since = None;
                    l.encoded += 1;
                    l.keys += u32::from(p.keyframe);
                    l.bytes += p.data.len() as u64;
                    // Until the new light encoder delivers a real keyframe,
                    // forward main frames only. Never interleave two encoders
                    // in a single decoder's reference-picture history.
                    if !lite_on || ((l.seq == 0 || lite_needs_key) && !p.keyframe) {
                        continue;
                    }
                    let switched = l.seq == 0 || lite_fallback || lite_needs_key;
                    lite_needs_key = false;
                    lite_fallback = false;
                    sink(
                        Tier::Lite,
                        EncodedVideoFrame {
                            epoch: cfg.epoch,
                            seq: lite_seq,
                            pts_us: p.pts_100ns.max(0) / 10,
                            keyframe: p.keyframe,
                            discontinuity: switched,
                            data: Bytes::from(p.data),
                        },
                    );
                    lite_seq = lite_seq.wrapping_add(1);
                    l.seq += 1;
                }
                if l.awaiting_since.is_some_and(|t| t.elapsed() > STALL_AFTER)
                    || (lite_on
                        && l.pending_key
                        && l.last_surface.is_none()
                        && l.created.elapsed() > STALL_AFTER
                        && !l.encoder.can_accept())
                {
                    lite_failed = true;
                }
                if lite_on && keyframe_wanted(Tier::Lite) {
                    l.pending_key = true;
                    if lite_fallback {
                        pending_key = true;
                    }
                }
            } else if lite_fallback && keyframe_wanted(Tier::Lite) {
                pending_key = true;
            }
            if lite_failed {
                tracing::warn!("light quality encoder failed; weak links get the main stream");
                self.lite = None;
                self.lite_failed_at = Some(Instant::now());
                lite_fallback = true;
                lite_needs_key = true;
                pending_key = true;
            }

            if self.capturer.is_closed() {
                events(PipelineEvent::SourceClosed);
                return;
            }

            // Avoid full-rate conversions when nobody receives the main
            // encode. Keep a recent surface for an immediate join/keyframe;
            // preview and light viewers retain their own requested cadence.
            let effective_gap = if main_on {
                if adaptive && pacer.limit() > 0 {
                    Duration::from_nanos(1_000_000_000 / u64::from(pacer.limit())) * 85 / 100
                } else {
                    min_gap
                }
            } else {
                let lite_fps = if lite_on { self.lite.as_ref().map_or(0, |l| l.fps) } else { 0 };
                let preview_fps = self
                    .preview
                    .as_ref()
                    .filter(|p| {
                        let (w, h) = p.viewport.get();
                        w > 2 && h > 2
                    })
                    .map_or(0, |_| cfg.preview_fps.clamp(1, 30));
                let fps = lite_fps.max(preview_fps).max(10).min(self.fps.max(1));
                Duration::from_nanos(1_000_000_000 / u64::from(fps)) * 85 / 100
            };
            // 2. Newest captured frame replaces any older pending one.
            match self.capturer.latest() {
                Ok(Some(f)) => {
                    busy = true;
                    captured += 1;
                    let due = last_encode.elapsed() >= effective_gap;
                    if pending.replace(f).is_some() && due {
                        dropped += 1; // was due but the encoder could not take it
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    events(PipelineEvent::Failed(e.to_string()));
                    return;
                }
            }

            if keyframe_wanted(Tier::Main) {
                pending_key = true;
            }
            let key_now = pending_key && last_key.elapsed() >= MIN_KEYFRAME_GAP;
            let due = last_encode.elapsed() >= effective_gap;

            // 3. Encode when due (the main encode only if somebody receives it;
            //    the light one, preview and probe always see the frame).
            if due && (if main_on { self.encoder.can_accept() } else { !self.encoder.has_inflight() }) {
                if let Some(frame) = pending.take() {
                    busy = true;
                    let pts = (frame.time_100ns - base).max(last_pts + 1);
                    last_pts = pts;
                    // Converted even while the main encode idles (cheap GPU
                    // blit): when it resumes on a static screen, the keyframe
                    // re-encodes the current image, not a stale one.
                    let idx = self.ring_next;
                    self.ring_next = (idx + 1) % RING;
                    let surface = self.ring[idx].clone();
                    if let Err(e) = self.convert(&frame, &surface) {
                        events(PipelineEvent::Failed(e.to_string()));
                        return;
                    }
                    self.last_surface = Some(idx);
                    if main_on {
                        if let Err(e) = self.encoder.submit(&surface, pts, key_now) {
                            events(PipelineEvent::Failed(e.to_string()));
                            return;
                        }
                        refine_left = if cfg.text_mode { REFINE_PASSES } else { 0 };
                        if !awaiting_output {
                            awaiting_output = true;
                            last_output = Instant::now();
                        }
                        if key_now {
                            pending_key = false;
                            last_key = Instant::now();
                        }
                    }
                    last_encode = Instant::now();
                    if last_probe.elapsed() >= PROBE_EVERY {
                        last_probe = Instant::now();
                        if let Some(probe) = self.probe.as_mut()
                            && let Ok(black) = probe.probe(&self.gpu, &frame)
                            && black != protected
                        {
                            protected = black;
                            events(PipelineEvent::ProtectedContentSuspected(black));
                        }
                    }
                    if lite_on && let Err(e) = self.lite_frame(&frame, pts) {
                        tracing::warn!(error = %e, "light quality encode failed");
                        self.lite = None;
                        self.lite_failed_at = Some(Instant::now());
                        lite_fallback = true;
                        lite_needs_key = true;
                        pending_key = true;
                    }
                    if let Err(e) = self.preview(&frame) {
                        tracing::debug!(error = %e, "preview failed");
                    }
                } else if main_on
                    && key_now
                    && let Some(idx) = self.last_surface
                {
                    // Static screen but a viewer needs a keyframe: re-encode
                    // the last image.
                    let surface = self.ring[idx].clone();
                    let pts = (qpc_100ns() - base).max(last_pts + 1);
                    last_pts = pts;
                    if self.encoder.submit(&surface, pts, true).is_ok() {
                        if !awaiting_output {
                            awaiting_output = true;
                            last_output = Instant::now();
                        }
                        pending_key = false;
                        last_key = Instant::now();
                        last_encode = Instant::now();
                    }
                }
            }

            // Text mode: the screen stopped changing, so the same image is
            // encoded again; the encoder spends those bits sharpening it.
            if cfg.text_mode
                && main_on
                && pending.is_none()
                && refine_left > 0
                && last_encode.elapsed() >= REFINE_AFTER
                && self.encoder.can_accept()
                && let Some(idx) = self.last_surface
            {
                let surface = self.ring[idx].clone();
                let pts = (qpc_100ns() - base).max(last_pts + 1);
                last_pts = pts;
                if self.encoder.submit(&surface, pts, false).is_ok() {
                    refine_left -= 1;
                    last_encode = Instant::now();
                    if !awaiting_output {
                        awaiting_output = true;
                        last_output = Instant::now();
                    }
                }
            }

            // Static screen but a lite viewer needs a keyframe.
            if lite_on
                && let Some(l) = self.lite.as_mut()
                && l.key_now()
                && l.encoder.can_accept()
                && let Some(idx) = l.last_surface
            {
                let pts = (qpc_100ns() - base).max(l.last_pts + 1);
                let _ = l.submit(idx, pts, true);
            }

            // An async MFT can hang before issuing its first NeedInput event.
            // It then never submits a frame, so the output watchdog alone
            // would leave remote viewers waiting forever.
            if main_on
                && (pending.is_some() || (pending_key && self.last_surface.is_some()))
                && !self.encoder.can_accept()
            {
                waiting_input.get_or_insert_with(Instant::now);
            } else {
                waiting_input = None;
            }
            if (awaiting_output && last_output.elapsed() > STALL_AFTER)
                || waiting_input.is_some_and(|t| t.elapsed() > STALL_AFTER)
            {
                events(PipelineEvent::Failed("o codificador parou de responder".into()));
                return;
            }

            // 4. Stats, once per second.
            let el = stats_at.elapsed();
            if el >= Duration::from_secs(1) {
                let s = el.as_secs_f32();
                if adaptive && main_on && encoded > 0 {
                    let before = pacer.limit();
                    pacer.observe(captured as f32 / s, encoded as f32 / s, latency_sum / encoded as f32, dropped);
                    if before != pacer.limit() {
                        tracing::info!(previous = before, fps_limit = pacer.limit(), "adaptive local GPU pacing");
                    }
                }
                stats = VideoStats {
                    local_fps_limit: if adaptive { pacer.limit() } else { 0 },
                    capture_fps: captured as f32 / s,
                    encode_fps: encoded as f32 / s,
                    // Idle main encode reports no latency rather than its last one.
                    encode_latency_ms: if encoded > 0 {
                        latency_sum / encoded as f32
                    } else if main_on {
                        stats.encode_latency_ms
                    } else {
                        0.0
                    },
                    bitrate_kbps: (bytes as f32 * 8.0 / 1000.0 / s) as u32,
                    target_kbps: self.main_kbps,
                    dropped_frames: dropped,
                    keyframes: keys,
                };
                events(PipelineEvent::Stats(stats));
                let mut lite_broken = false;
                let (lite_fps, lite_kbps) = match self.lite.as_mut() {
                    Some(l) => {
                        let r = (l.encoded as f32 / s, (l.bytes as f32 * 8.0 / 1000.0 / s) as u32);
                        lite_broken = l.encoded > 0 && l.watch.broken(r.1, l.kbps, l.keys > 0) && l.retuned;
                        (l.encoded, l.bytes, l.keys) = (0, 0, 0);
                        r
                    }
                    None => (0.0, 0),
                };
                // Rate control lost after live changes: rebuild, and stop
                // changing bitrates live on this GPU.
                if lite_broken {
                    tracing::warn!(kbps = lite_kbps, "light encoder ignores its bitrate; rebuilding it");
                    self.lite = None;
                    self.lite_static = true;
                }
                if main_on
                    && encoded > 0
                    && self.main_watch.broken(stats.bitrate_kbps, self.main_kbps, keys > 0)
                    && self.main_retuned
                    && self.main_dynamic
                {
                    tracing::warn!(
                        kbps = stats.bitrate_kbps,
                        target = self.main_kbps,
                        "main encoder ignores its bitrate; rebuilding it"
                    );
                    self.main_dynamic = false;
                    if self.rebuild_main(cfg) {
                        pending_key = true;
                        main_needs_key = true;
                        awaiting_output = false;
                    }
                }
                if log_at.elapsed() >= Duration::from_secs(5) {
                    log_at = Instant::now();
                    tracing::info!(
                        main_on,
                        main_target = self.main_kbps,
                        lite_fps,
                        lite_kbps,
                        capture_fps = stats.capture_fps,
                        encode_fps = stats.encode_fps,
                        encode_ms = stats.encode_latency_ms,
                        kbps = stats.bitrate_kbps,
                        dropped = stats.dropped_frames,
                        keyframes = stats.keyframes,
                        "video"
                    );
                }
                (captured, encoded, bytes, dropped, keys, latency_sum) = (0, 0, 0, 0, 0, 0.0);
                stats_at = Instant::now();
            }

            if !busy {
                // Sleep until the next frame arrives. Bounded by what is due
                // sooner: a held frame's turn, or encoder output (polled every
                // millisecond while a frame is inside an encoder). Otherwise
                // a short idle bound keeps keyframe requests prompt.
                let encoding =
                    (main_on && awaiting_output) || self.lite.as_ref().is_some_and(|l| l.awaiting_since.is_some());
                let timeout = if pending.is_some() {
                    min_gap.saturating_sub(last_encode.elapsed()).max(Duration::from_millis(1))
                } else if encoding {
                    Duration::from_millis(1)
                } else {
                    IDLE_WAIT
                };
                self.capturer.wait(timeout.min(IDLE_WAIT));
            }
        }
    }
}
