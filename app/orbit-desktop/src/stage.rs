//! The stage: the screens this participant watches (any number, focus or
//! grid layout), with hardware decode, per-screen sync and the audio of the
//! focused screen only. Shared by the host and the guests.
//!
//! Only watched screens are received, and only screens shown large (the
//! focused one, the only one, or a grid tile bigger than the light encode)
//! ask for the main encode: small tiles use the light encode, so watching
//! several screens costs a fraction of the bandwidth.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_PLAYBACK_RETRIES: u8 = 2;
const RETRIES_FORGOTTEN: Duration = Duration::from_secs(60);
static WATCH_GENERATION: AtomicU64 = AtomicU64::new(1);

use orbit_audio::{AudioPlayback, PlaybackAudioStats};
use orbit_config::LatencyMode;
use orbit_core::{PlayoutClock, StreamInfo};
use orbit_decoder::{PlaybackEvent, PlaybackStats, VideoPlayback, ViewportSize};
use orbit_gpu::GpuDevice;
use orbit_session::{MediaRouter, Subscription};
use slint::{ComponentHandle, Image, Model, Rgba8Pixel, SharedPixelBuffer, VecModel};

use crate::app::{App, Mode, post};
use crate::{Tile, text};

/// Own volume at or below this is "muted".
const MUTED: f32 = 0.005;

/// Tile id of the participant's own screen (local preview, never received).
pub const SELF_TILE: i32 = -1;
/// A grid tile larger than this (physical px) would upscale the light
/// encode visibly: it asks for the main one.
const LARGE_TILE: (u32, u32) = (1400, 800);
const VIDEO_QUEUE: usize = 6;
const AUDIO_QUEUE: usize = 50;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    Focus,
    Grid,
}

/// A screen someone shares in the room (never this participant's own).
#[derive(Clone)]
pub struct Screen {
    pub name: String,
    pub info: StreamInfo,
}

/// RGBA frames recycled between the thread that fills them and the tile that
/// shows them. A 1080p frame is 8 MB; allocating and zeroing a new one for
/// every frame only churns memory. A buffer still referenced by the renderer
/// is copied on write by Slint, so reuse is always safe.
#[derive(Clone, Default)]
pub struct FramePool(Arc<Mutex<Vec<SharedPixelBuffer<Rgba8Pixel>>>>);

impl FramePool {
    /// Spare buffers kept: the one replaced on screen plus one skipped frame.
    const KEEP: usize = 2;

    fn take(&self, w: u32, h: u32) -> SharedPixelBuffer<Rgba8Pixel> {
        if let Ok(mut spare) = self.0.lock() {
            spare.retain(|b| b.width() == w && b.height() == h);
            if let Some(b) = spare.pop() {
                return b;
            }
        }
        SharedPixelBuffer::new(w, h)
    }

    fn give(&self, b: SharedPixelBuffer<Rgba8Pixel>) {
        if let Ok(mut spare) = self.0.lock()
            && spare.len() < Self::KEEP
        {
            spare.push(b);
        }
    }

    /// Latest-wins hand-off of filled frames to tile `id` on the UI thread:
    /// if the UI is still busy with the previous frame, the newer one
    /// replaces it. `accept` can still refuse the frame there.
    pub fn sink(
        &self,
        id: i32,
        accept: impl Fn(&mut App) -> bool + Send + Sync + 'static,
    ) -> Arc<orbit_video::PreviewFn> {
        let pool = self.clone();
        let accept = Arc::new(accept);
        let slot: Arc<Mutex<Option<SharedPixelBuffer<Rgba8Pixel>>>> = Arc::new(Mutex::new(None));
        Arc::new(move |w, h, fill| {
            let mut buf = pool.take(w, h);
            if !fill(buf.make_mut_bytes()) {
                return pool.give(buf);
            }
            let Ok(mut s) = slot.lock() else { return };
            match s.replace(buf) {
                Some(skipped) => pool.give(skipped),
                None => {
                    let slot = slot.clone();
                    let accept = accept.clone();
                    post(move |app| {
                        let frame = slot.lock().ok().and_then(|mut s| s.take());
                        if let Some(b) = frame
                            && accept(app)
                            && let Some(stage) = stage_mut(app)
                        {
                            stage.set_frame(id, Image::from_rgba8(b));
                        }
                    });
                }
            }
        })
    }
}

struct Watched {
    /// Decode/present thread; stops when dropped.
    playback: VideoPlayback,
    audio: Option<AudioPlayback>,
    /// Effective volume of this screen (room volume × its own), read by its
    /// audio thread.
    volume: Arc<AtomicU32>,
    clock: Arc<PlayoutClock>,
    viewport: Arc<ViewportSize>,
    /// Frame buffers recycled with this screen's tile.
    pool: FramePool,
    stats: PlaybackStats,
    audio_stats: PlaybackAudioStats,
    decoder: String,
    generation: u64,
    started: Instant,
    received_frame: bool,
    requested_key: bool,
    retries: u8,
    failed: bool,
    terminal: bool,
}

pub type KeyframeFn = Arc<dyn Fn(u32) + Send + Sync>;
pub type SubscribeFn = Box<dyn Fn(Vec<Subscription>)>;

pub struct Stage {
    router: Arc<MediaRouter>,
    pub screens: BTreeMap<u32, Screen>,
    watched: BTreeMap<u32, Watched>,
    /// Tiles in display order (`SELF_TILE` or a stream id).
    order: Vec<i32>,
    focus: Option<i32>,
    pub layout: Layout,
    pub tiles: Rc<VecModel<Tile>>,
    keyframe: KeyframeFn,
    subscribe: SubscribeFn,
    /// Room volume (the control bar).
    master: f32,
    /// Each screen's own volume (0 = muted: its audio is not even received).
    tile_volume: std::collections::HashMap<u32, f32>,
    /// Volume before muting, restored by unmuting.
    tile_unmuted: std::collections::HashMap<u32, f32>,
    latency: LatencyMode,
    /// Own preview size (physical px), shared with the capture pipeline.
    pub self_viewport: Arc<ViewportSize>,
    /// Buffers for the own-screen preview.
    pub self_pool: FramePool,
    /// The user closed the own-preview tile: do not bring it back by itself.
    self_hidden: bool,
    /// Last on-screen size per tile, restored after a suspension.
    sizes: std::collections::HashMap<i32, (u32, u32)>,
    /// Window minimized or in the tray: decode continues (audio sync, quick
    /// resume) but frames are converted at a token size and nothing is drawn.
    suspended: bool,
    /// Floating window: only one screen is shown (and heard).
    pip: bool,
    /// Marks shown on tiles: (x, y, name, sequence).
    pings: std::collections::HashMap<i32, (f32, f32, String, u64)>,
    ping_seq: u64,
    /// Loudness balancing between screens (live setting).
    balance: Arc<std::sync::atomic::AtomicBool>,
}

impl Stage {
    pub fn new(
        router: Arc<MediaRouter>,
        keyframe: KeyframeFn,
        subscribe: SubscribeFn,
        volume: f32,
        latency: LatencyMode,
        balance: bool,
    ) -> Self {
        Self {
            router,
            screens: BTreeMap::new(),
            watched: BTreeMap::new(),
            order: Vec::new(),
            focus: None,
            layout: Layout::Focus,
            tiles: Rc::new(VecModel::default()),
            keyframe,
            subscribe,
            master: volume,
            tile_volume: std::collections::HashMap::new(),
            tile_unmuted: std::collections::HashMap::new(),
            latency,
            self_viewport: Arc::new(ViewportSize::default()),
            self_pool: FramePool::default(),
            self_hidden: false,
            sizes: std::collections::HashMap::new(),
            suspended: false,
            pip: false,
            pings: std::collections::HashMap::new(),
            ping_seq: 0,
            balance: Arc::new(std::sync::atomic::AtomicBool::new(balance)),
        }
    }

    /// The one screen the floating window shows: the focused friend's
    /// screen, else the first one watched, else the own preview.
    pub fn pip_tile(&self) -> Option<i32> {
        self.focus
            .filter(|f| *f >= 0 && self.order.contains(f))
            .or_else(|| self.order.iter().copied().find(|t| *t >= 0))
            .or_else(|| self.order.first().copied())
    }

    /// Width / height of the floating window's screen.
    pub fn pip_ratio(&self) -> f32 {
        self.pip_tile()
            .filter(|t| *t >= 0)
            .and_then(|t| self.screens.get(&(t as u32)))
            .map_or(16.0 / 9.0, |s| s.info.width as f32 / s.info.height.max(1) as f32)
    }

    /// Floating window on/off: one screen shown and heard; the others drop
    /// to the light encode and stop drawing (resumed on the way back).
    pub fn set_pip(&mut self, on: bool) {
        if self.pip == on {
            return;
        }
        self.pip = on;
        if !on && !self.suspended {
            let ids: Vec<i32> = self.order.clone();
            for id in ids {
                let (w, h) = self.sizes.get(&id).copied().unwrap_or((0, 0));
                self.push_viewport(id, w, h);
            }
        }
        self.apply();
    }

    pub fn set_latency(&mut self, gpu: &GpuDevice, latency: LatencyMode) {
        if self.latency == latency {
            return;
        }
        self.latency = latency;
        let ids: Vec<u32> = self.watched.keys().copied().collect();
        for id in ids {
            self.retry_playback(gpu, id, 0);
        }
        self.apply();
    }

    /// Give recovered subscriptions a fresh first-frame deadline and keyframe.
    pub fn reconnected(&mut self, gpu: Option<&GpuDevice>) {
        if let Some(gpu) = gpu {
            let retry: Vec<u32> =
                self.watched.iter().filter(|(_, w)| w.failed || w.terminal).map(|(&id, _)| id).collect();
            for id in retry {
                self.retry_playback(gpu, id, 0);
            }
        }
        for (&id, w) in &mut self.watched {
            w.failed |= w.terminal;
            w.started = Instant::now();
            w.received_frame = false;
            w.requested_key = true;
            w.retries = 0;
            w.terminal = false;
            (self.keyframe)(id);
        }
        self.apply();
    }

    /// Stops (or resumes) drawing video while the window is not visible.
    pub fn set_suspended(&mut self, on: bool) {
        if self.suspended == on {
            return;
        }
        self.suspended = on;
        if !on {
            for w in self.watched.values_mut() {
                if !w.received_frame {
                    w.started = Instant::now();
                    w.requested_key = false;
                }
            }
        }
        let ids: Vec<i32> = self.order.clone();
        for id in ids {
            let (w, h) = if on { (2, 2) } else { self.sizes.get(&id).copied().unwrap_or((0, 0)) };
            self.push_viewport(id, w, h);
        }
        // Nobody sees the picture: the light encodes are enough until the
        // window comes back (audio is unaffected).
        if !self.order.is_empty() {
            self.apply();
        }
    }

    /// Room volume: scales every screen's own volume.
    pub fn set_volume(&mut self, v: f32) {
        if !v.is_finite() {
            return;
        }
        let v = v.clamp(0.0, 1.0);
        if self.master == v {
            return;
        }
        self.master = v;
        for (s, w) in &self.watched {
            w.volume.store(orbit_audio::volume_bits(self.master * self.own_volume(*s)), Ordering::Relaxed);
        }
    }

    fn own_volume(&self, stream: u32) -> f32 {
        self.tile_volume.get(&stream).copied().unwrap_or(1.0)
    }

    /// One screen's own volume. Muting (0) stops receiving its audio.
    pub fn set_tile_volume(&mut self, stream: u32, v: f32) {
        if !v.is_finite() {
            return;
        }
        let v = v.clamp(0.0, 1.0);
        let old = self.own_volume(stream);
        if old == v {
            return;
        }
        let was_on = old > MUTED;
        self.tile_volume.insert(stream, v);
        if was_on != (v > MUTED) {
            self.apply();
        } else if let Some(w) = self.watched.get(&stream) {
            w.volume.store(orbit_audio::volume_bits(self.master * v), Ordering::Relaxed);
            self.refresh_tile(stream as i32);
        }
    }

    /// Mute / unmute one screen (restores its previous volume).
    pub fn toggle_tile_mute(&mut self, stream: u32) {
        let v = self.own_volume(stream);
        if v > MUTED {
            self.tile_unmuted.insert(stream, v);
            self.set_tile_volume(stream, 0.0);
        } else {
            let back = self.tile_unmuted.remove(&stream).unwrap_or(1.0);
            self.set_tile_volume(stream, back);
        }
    }

    /// Re-reads one tile's audio state into the model (no layout change).
    fn refresh_tile(&mut self, id: i32) {
        let Some(row) = self.tiles.iter().position(|t| t.id == id) else { return };
        if let Some(mut t) = self.tiles.row_data(row) {
            let stream = id as u32;
            t.volume = if id >= 0 { self.own_volume(stream) } else { 0.0 };
            t.audio = id >= 0 && self.watched.get(&stream).is_some_and(|w| w.audio.is_some());
            self.tiles.set_row_data(row, t);
        }
    }

    pub fn set_balance(&self, on: bool) {
        self.balance.store(on, Ordering::Relaxed);
    }

    /// Shows a mark on tile `id`; returns its number for [`Self::clear_ping`].
    pub fn show_ping(&mut self, id: i32, x: f32, y: f32, name: String) -> u64 {
        self.ping_seq += 1;
        self.pings.insert(id, (x, y, name, self.ping_seq));
        self.refresh_ping(id);
        self.ping_seq
    }

    /// Takes the mark down unless a newer one replaced it.
    pub fn clear_ping(&mut self, id: i32, seq: u64) {
        if self.pings.get(&id).is_some_and(|p| p.3 == seq) {
            self.pings.remove(&id);
            self.refresh_ping(id);
        }
    }

    fn refresh_ping(&mut self, id: i32) {
        let Some(row) = self.tiles.iter().position(|t| t.id == id) else { return };
        if let Some(mut t) = self.tiles.row_data(row) {
            let p = self.pings.get(&id);
            t.ping = p.is_some();
            if let Some((x, y, name, _)) = p {
                t.ping_x = *x;
                t.ping_y = *y;
                t.ping_name = name.as_str().into();
            }
            self.tiles.set_row_data(row, t);
        }
    }

    /// Screens being decoded right now.
    pub fn watched_count(&self) -> usize {
        self.watched.len()
    }

    /// Someone else's screen is on the stage.
    pub fn watching_any(&self) -> bool {
        self.order.iter().any(|&id| id >= 0)
    }

    pub fn is_watching(&self, id: i32) -> bool {
        self.order.contains(&id)
    }

    /// Its presenter allowed or blocked pointing at it.
    pub fn set_pointing(&mut self, id: u32, allowed: bool) {
        if let Some(s) = self.screens.get_mut(&id) {
            s.info.pointing = allowed;
        }
    }

    /// Someone else's screen that can't be pointed at: its presenter's name.
    pub fn pointing_blocked(&self, id: i32) -> Option<&str> {
        let s = self.screens.get(&u32::try_from(id).ok()?)?;
        (!s.info.pointing).then_some(s.name.as_str())
    }

    /// Someone else's screen whose pointer marks arrive inside the picture.
    pub fn marks_in_stream(&self, id: i32) -> bool {
        id >= 0 && self.screens.get(&(id as u32)).is_some_and(|s| s.info.marks_in_stream)
    }

    pub fn tile_at(&self, index: usize) -> Option<i32> {
        self.order.get(index).copied()
    }

    pub fn focus(&self) -> Option<i32> {
        self.focus
    }

    fn name_of(&self, id: i32) -> String {
        if id == SELF_TILE {
            tr!("Sua tela").into()
        } else {
            self.screens.get(&(id as u32)).map(|s| s.name.clone()).unwrap_or_default()
        }
    }

    /// Starts receiving and decoding a screen.
    pub fn watch(&mut self, gpu: &GpuDevice, stream: u32) {
        if self.watched.contains_key(&stream) || !self.screens.contains_key(&stream) {
            return;
        }
        let (video_tx, video_rx) = sync_channel(VIDEO_QUEUE);
        self.router.attach(stream, video_tx, None);
        let clock = Arc::new(PlayoutClock::with_video_delay(Duration::from_millis(u64::from(self.latency.video_ms()))));
        let viewport = Arc::new(ViewportSize::default());
        let pool = FramePool::default();
        let generation = WATCH_GENERATION.fetch_add(1, Ordering::Relaxed);
        let sink = pool.sink(stream as i32, move |app| {
            stage_mut(app)
                .and_then(|stage| stage.watched.get(&stream))
                .is_some_and(|w| w.generation == generation && !w.failed && !w.terminal)
        });
        let present = Box::new(move |w: u32, h: u32, fill: &mut dyn FnMut(&mut [u8]) -> bool| sink(w, h, fill));
        let kf = self.keyframe.clone();
        let volume = Arc::new(AtomicU32::new(orbit_audio::volume_bits(self.master * self.own_volume(stream))));
        let playback = VideoPlayback::start(
            gpu.clone(),
            video_rx,
            clock.clone(),
            viewport.clone(),
            present,
            Box::new(move || kf(stream)),
            Arc::new(move |e: PlaybackEvent| post(move |app| on_playback(app, stream, generation, e))),
            self.screens.get(&stream).map(|s| s.info.codec).unwrap_or(orbit_core::VideoCodec::H264),
        );
        self.watched.insert(
            stream,
            Watched {
                playback,
                audio: None,
                volume,
                clock,
                viewport,
                pool,
                stats: PlaybackStats::default(),
                audio_stats: PlaybackAudioStats::default(),
                decoder: String::new(),
                generation,
                started: Instant::now(),
                received_frame: false,
                requested_key: false,
                retries: 0,
                failed: false,
                terminal: false,
            },
        );
        self.order.push(stream as i32);
        if self.focus.is_none() {
            self.focus = Some(stream as i32);
        }
    }

    fn retry_playback(&mut self, gpu: &GpuDevice, stream: u32, retries: u8) {
        let (order, focus) = (self.order.clone(), self.focus);
        self.unwatch(stream as i32);
        self.watch(gpu, stream);
        if let Some(w) = self.watched.get_mut(&stream) {
            w.retries = retries;
        }
        self.order = order;
        self.focus = focus;
        (self.keyframe)(stream);
    }

    pub fn unwatch(&mut self, id: i32) {
        if id == SELF_TILE {
            self.self_hidden = true;
        } else if let Some(w) = self.watched.remove(&(id as u32)) {
            self.router.detach(id as u32);
            drop(w);
        }
        self.order.retain(|t| *t != id);
        if self.focus == Some(id) {
            self.focus = self.order.first().copied();
        }
    }

    /// Own preview tile on/off (shown automatically when sharing starts and
    /// nothing else is on stage).
    pub fn show_self(&mut self, on: bool, automatic: bool) {
        if on {
            if automatic && (self.self_hidden || !self.order.is_empty()) {
                return;
            }
            self.self_hidden = false;
            if !self.order.contains(&SELF_TILE) {
                self.order.push(SELF_TILE);
                if self.focus.is_none() {
                    self.focus = Some(SELF_TILE);
                }
            }
        } else {
            self.order.retain(|t| *t != SELF_TILE);
            if self.focus == Some(SELF_TILE) {
                self.focus = self.order.first().copied();
            }
            if !automatic {
                self.self_hidden = true;
            }
        }
    }

    pub fn set_focus(&mut self, id: i32) {
        if self.order.contains(&id) {
            self.focus = Some(id);
        }
    }

    /// A screen became available. Returns whether it was put on stage.
    pub fn screen_started(&mut self, gpu: Option<&GpuDevice>, stream: u32, screen: Screen) -> bool {
        let old_codec = self.screens.get(&stream).map(|s| s.info.codec);
        let old_epoch = self.screens.get(&stream).map(|s| s.info.epoch);
        let epoch = screen.info.epoch;
        let codec = screen.info.codec;
        let restarted = self.screens.insert(stream, screen).is_some();
        if restarted {
            // Same codec: the decoder resets on the new epoch by itself.
            // Another codec needs another decoder: rebuild the playback.
            if (old_codec != Some(codec) || self.watched.get(&stream).is_some_and(|w| w.failed || w.terminal))
                && let Some(gpu) = gpu
                && self.watched.contains_key(&stream)
            {
                let pos = self.order.iter().position(|t| *t == stream as i32);
                let focus = self.focus;
                if let Some(w) = self.watched.remove(&stream) {
                    self.router.detach(stream);
                    drop(w);
                }
                self.order.retain(|t| *t != stream as i32);
                self.watch(gpu, stream);
                if let Some(p) = pos {
                    self.order.retain(|t| *t != stream as i32);
                    self.order.insert(p.min(self.order.len()), stream as i32);
                }
                self.focus = focus;
            }
            if old_epoch != Some(epoch) {
                if let Some(w) = self.watched.get_mut(&stream) {
                    w.received_frame = false;
                    w.started = Instant::now();
                    w.requested_key = false;
                    w.retries = 0;
                }
                self.publish();
            }
            (self.keyframe)(stream);
            return self.watched.contains_key(&stream);
        }
        // Nothing (remote) on stage yet: show it right away.
        if self.watched.is_empty()
            && let Some(gpu) = gpu
        {
            self.watch(gpu, stream);
            self.focus = Some(stream as i32);
            return true;
        }
        false
    }

    /// When the last watched screen ends and others are still shared, the
    /// next one takes its place (the stage never goes blank by itself).
    pub fn screen_stopped(&mut self, gpu: Option<&GpuDevice>, stream: u32) {
        let was_watched = self.watched.contains_key(&stream);
        self.unwatch(stream as i32);
        self.screens.remove(&stream);
        if was_watched
            && self.watched.is_empty()
            && let (Some(gpu), Some(next)) = (gpu, self.screens.keys().next().copied())
        {
            self.watch(gpu, next);
            self.focus = Some(next as i32);
        }
    }

    /// Applies the stage choices: every watched screen plays its audio at
    /// its own volume (muted ones are not received), and only screens shown
    /// large get the main encode.
    pub fn apply(&mut self) {
        let remote: Vec<u32> = self
            .order
            .iter()
            .filter(|t| **t >= 0)
            .map(|t| *t as u32)
            .filter(|s| self.watched.get(s).is_some_and(|w| !w.terminal && !w.failed))
            .collect();
        let shown = if self.pip { self.pip_tile() } else { None };
        let audible = |s: u32| {
            (!self.pip || shown == Some(s as i32))
                && self.tile_volume.get(&s).copied().unwrap_or(1.0) > MUTED
                && self.screens.get(&s).is_some_and(|sc| sc.info.audio.is_some())
        };
        let subs: Vec<Subscription> =
            remote.iter().map(|s| Subscription { stream: *s, light: self.is_light(*s), audio: audible(*s) }).collect();
        let want_audio: Vec<u32> = remote.iter().copied().filter(|s| audible(*s)).collect();
        // Audio playback follows the subscription.
        for (stream, w) in self.watched.iter_mut() {
            let want = want_audio.contains(stream);
            if want && w.audio.is_none() {
                let (tx, rx) = sync_channel(AUDIO_QUEUE);
                self.router.set_audio(*stream, Some(tx));
                let s = *stream;
                let generation = w.generation;
                w.audio = Some(AudioPlayback::start(
                    rx,
                    w.clock.clone(),
                    w.volume.clone(),
                    self.balance.clone(),
                    self.latency.audio_ms(),
                    Arc::new(move |st: PlaybackAudioStats| {
                        post(move |app| {
                            if let Some(stage) = stage_mut(app)
                                && let Some(w) = stage.watched.get_mut(&s)
                                && w.generation == generation
                            {
                                w.audio_stats = st;
                            }
                        })
                    }),
                ));
            } else if !want && w.audio.is_some() {
                self.router.set_audio(*stream, None);
                w.audio = None;
            }
        }
        (self.subscribe)(subs);
        self.publish();
    }

    /// Rebuilds the tile model (layout rectangles are computed here).
    fn publish(&mut self) {
        let shown: Vec<i32> = if self.pip {
            let pip = self.pip_tile();
            // Hidden screens stop drawing.
            for id in self.order.iter().filter(|t| Some(**t) != pip) {
                self.push_viewport(*id, 2, 2);
            }
            pip.into_iter().collect()
        } else {
            self.order.clone()
        };
        let n = shown.len();
        let rects = layout_rects(self.layout, n, shown.iter().position(|t| Some(*t) == self.focus));
        let old: Vec<Tile> = self.tiles.iter().collect();
        let tiles: Vec<Tile> = shown
            .iter()
            .zip(rects)
            .map(|(id, r)| {
                let prev = old.iter().find(|t| t.id == *id);
                let light = *id >= 0 && self.is_light(*id as u32);
                Tile {
                    id: *id,
                    name: self.name_of(*id).into(),
                    frame: prev.map(|t| t.frame.clone()).unwrap_or_default(),
                    has_frame: prev.is_some_and(|t| t.has_frame)
                        && (*id == SELF_TILE
                            || self
                                .watched
                                .get(&(*id as u32))
                                .is_some_and(|w| w.received_frame && !w.failed && !w.terminal)),
                    playback_failed: self.watched.get(&(*id as u32)).is_some_and(|w| w.terminal),
                    // Highlighted in the grid (in focus layout size says it).
                    focused: self.layout == Layout::Grid && self.focus == Some(*id) && n > 1,
                    audio: *id >= 0 && self.watched.get(&(*id as u32)).is_some_and(|w| w.audio.is_some()),
                    has_audio: *id >= 0 && self.screens.get(&(*id as u32)).is_some_and(|s| s.info.audio.is_some()),
                    volume: if *id >= 0 { self.own_volume(*id as u32) } else { 0.0 },
                    light,
                    is_self: *id == SELF_TILE,
                    x: r.0,
                    y: r.1,
                    w: r.2,
                    h: r.3,
                    ping: self.pings.contains_key(id),
                    ping_x: self.pings.get(id).map_or(0.0, |p| p.0),
                    ping_y: self.pings.get(id).map_or(0.0, |p| p.1),
                    ping_name: self.pings.get(id).map(|p| p.2.as_str().into()).unwrap_or_default(),
                }
            })
            .collect();
        self.tiles.set_vec(tiles);
    }

    fn is_light(&self, stream: u32) -> bool {
        if self.suspended {
            return true;
        }
        let id = stream as i32;
        if self.pip {
            return self.pip_tile() != Some(id);
        }
        let remote = self.order.iter().filter(|t| **t >= 0).count();
        let large = match self.layout {
            Layout::Focus => self.focus == Some(id),
            Layout::Grid => self.sizes.get(&id).is_some_and(|(w, h)| *w > LARGE_TILE.0 || *h > LARGE_TILE.1),
        };
        !(remote == 1 || large)
    }

    /// Presenter names follow the roster.
    pub fn set_names(&mut self, roster: &[orbit_session::PeerInfo]) {
        let mut changed = false;
        for (id, s) in self.screens.iter_mut() {
            if let Some(p) = roster.iter().find(|p| p.id == *id)
                && p.name != s.name
            {
                s.name = p.name.clone();
                changed = true;
            }
        }
        if changed {
            self.publish();
        }
    }

    pub fn set_frame(&mut self, id: i32, frame: Image) {
        if let Some(w) = self.watched.get_mut(&(id as u32)) {
            w.received_frame = true;
        }
        let Some(row) = self.tiles.iter().position(|t| t.id == id) else { return };
        if let Some(mut t) = self.tiles.row_data(row) {
            let old = std::mem::replace(&mut t.frame, frame);
            t.has_frame = true;
            self.tiles.set_row_data(row, t);
            // The replaced picture goes back to its producer for reuse.
            let pool =
                if id == SELF_TILE { Some(&self.self_pool) } else { self.watched.get(&(id as u32)).map(|w| &w.pool) };
            if let (Some(pool), Some(b)) = (pool, old.to_rgba8()) {
                pool.give(b);
            }
        }
    }

    pub fn clear_self_frame(&mut self) {
        if let Some(row) = self.tiles.iter().position(|t| t.id == SELF_TILE)
            && let Some(mut t) = self.tiles.row_data(row)
        {
            t.has_frame = false;
            t.frame = Image::default();
            self.tiles.set_row_data(row, t);
        }
    }

    /// Returns true when a grid tile crossed the size threshold and the
    /// subscriptions must be re-applied (its encode changes).
    pub fn set_viewport(&mut self, id: i32, w: u32, h: u32) -> bool {
        let was_light = id >= 0 && self.is_light(id as u32);
        self.sizes.insert(id, (w, h));
        if self.suspended {
            return false;
        }
        self.push_viewport(id, w, h);
        self.layout == Layout::Grid && id >= 0 && was_light != self.is_light(id as u32)
    }

    fn push_viewport(&self, id: i32, w: u32, h: u32) {
        if id == SELF_TILE {
            self.self_viewport.set(w, h);
        } else if let Some(wt) = self.watched.get(&(id as u32)) {
            wt.viewport.set(w, h);
        }
    }

    /// Diagnostics lines for the watched screens.
    pub fn diagnostics(&self, lines: &mut Vec<(String, String)>) {
        for (stream, w) in &self.watched {
            let name = self.screens.get(stream).map(|s| s.name.as_str()).unwrap_or("?");
            let p = &w.stats;
            let info = self.screens.get(stream).map(|s| s.info);
            let mut v = tr!(
                "{} × {} · {} fps · decod. {} ms · {} atras.",
                p.width,
                p.height,
                text::dec1(p.presented_fps),
                text::dec1(p.decode_ms),
                p.late_frames
            );
            if let Some(i) = info
                && p.height > 0
                && p.height + 8 < i.height
            {
                v.push_str(tr!(" · leve"));
            }
            if w.audio.is_some() {
                v.push_str(&tr!(" · áudio {} ms", w.audio_stats.buffered_ms));
            }
            lines.push((tr!("Tela de {}", name), v));
            if !w.decoder.is_empty() && lines.iter().all(|(l, _)| l != tr!("Decodificador")) {
                lines.push((tr!("Decodificador").into(), w.decoder.clone()));
            }
        }
    }

    /// Playback health of the focused screen (reported to the host).
    pub fn focused_stats(&self) -> PlaybackStats {
        self.focus
            .filter(|f| *f >= 0)
            .and_then(|f| self.watched.get(&(f as u32)))
            .or_else(|| self.watched.values().next())
            .map(|w| w.stats)
            .unwrap_or_default()
    }

    /// Logged every few seconds.
    pub fn log(&self) {
        for (stream, w) in &self.watched {
            let p = &w.stats;
            tracing::info!(
                stream,
                decoded_fps = %format_args!("{:.1}", p.decoded_fps),
                presented_fps = %format_args!("{:.1}", p.presented_fps),
                decode_ms = %format_args!("{:.2}", p.decode_ms),
                late = p.late_frames,
                w = p.width,
                h = p.height,
                audio = w.audio.is_some(),
                audio_buffer_ms = w.audio_stats.buffered_ms,
                audio_underruns = w.audio_stats.underruns,
                "playback"
            );
        }
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        for s in self.watched.keys() {
            self.router.detach(*s);
        }
        self.watched.clear();
    }
}

/// Normalized (0..1) tile rectangles in display order.
fn layout_rects(layout: Layout, n: usize, focus: Option<usize>) -> Vec<(f32, f32, f32, f32)> {
    match n {
        0 => Vec::new(),
        1 => vec![(0.0, 0.0, 1.0, 1.0)],
        _ if layout == Layout::Focus => {
            // Focused screen large on top, the others in a strip below.
            let f = focus.unwrap_or(0);
            let strip_h = 0.22;
            let others = (n - 1) as f32;
            let w = (1.0 / others).min(0.25);
            let start = (1.0 - w * others) / 2.0;
            let mut k = 0.0;
            (0..n)
                .map(|i| {
                    if i == f {
                        (0.0, 0.0, 1.0, 1.0 - strip_h)
                    } else {
                        let r = (start + k * w, 1.0 - strip_h, w, strip_h);
                        k += 1.0;
                        r
                    }
                })
                .collect()
        }
        _ => {
            let cols = if n <= 4 { 2 } else { 3 };
            let rows = n.div_ceil(cols);
            let (w, h) = (1.0 / cols as f32, 1.0 / rows as f32);
            (0..n)
                .map(|i| {
                    let (c, r) = (i % cols, i / cols);
                    // Center an incomplete last row.
                    let in_row = if r == rows - 1 { n - r * cols } else { cols };
                    let off = (cols - in_row) as f32 * w / 2.0;
                    (off + c as f32 * w, r as f32 * h, w, h)
                })
                .collect()
        }
    }
}

pub fn stage_mut(app: &mut App) -> Option<&mut Stage> {
    match &mut app.mode {
        Mode::Host(h) => Some(&mut h.stage),
        Mode::Viewer(v) => Some(&mut v.stage),
        Mode::Idle => None,
    }
}

fn on_playback(app: &mut App, stream: u32, generation: u64, e: PlaybackEvent) {
    let Some(stage) = stage_mut(app) else { return };
    let Some(w) = stage.watched.get_mut(&stream) else { return };
    if w.generation != generation || w.terminal {
        return;
    }
    match e {
        PlaybackEvent::Stats(s) => w.stats = s,
        PlaybackEvent::DecoderReady { name } => w.decoder = name,
        PlaybackEvent::Failed(msg) => {
            tracing::warn!(%msg, stream, "video playback failed");
            w.failed = true;
            // A dead decoder must not keep requesting bitrate or audio.
            stage.apply();
        }
    }
}

/// Recover only screens with missing first pictures or explicit decoder
/// failures. A static desktop or minimized tile is not a failure.
pub fn tick_health(app: &mut App) {
    let Some(stage) = stage_mut(app) else { return };
    if stage.suspended {
        return;
    }
    let visible = if stage.pip { stage.pip_tile() } else { None };
    let mut retry = Vec::new();
    let mut changed = false;
    for (&stream, w) in &mut stage.watched {
        if w.terminal || (visible.is_some() && visible != Some(stream as i32)) {
            continue;
        }
        // Played well for a while: an old failure no longer counts.
        if w.retries > 0 && w.received_frame && !w.failed && w.started.elapsed() >= RETRIES_FORGOTTEN {
            w.retries = 0;
        }
        if !w.received_frame && !w.requested_key && w.started.elapsed() >= Duration::from_secs(3) {
            (stage.keyframe)(stream);
            w.requested_key = true;
        }
        // Explicit decoder errors can arrive almost immediately. Allow the
        // GPU/decoder to settle with a bounded per-attempt backoff rather than
        // rebuilding on consecutive room ticks.
        let retry_delay = Duration::from_secs(1u64 << w.retries.min(3));
        if (w.failed && w.started.elapsed() >= retry_delay)
            || (!w.received_frame && w.started.elapsed() >= FIRST_FRAME_TIMEOUT)
        {
            if w.retries >= MAX_PLAYBACK_RETRIES {
                w.terminal = true;
                w.failed = true;
                stage.router.detach(stream);
                w.playback.stop();
                changed = true;
                tracing::warn!(stream, "video playback retry limit reached");
            } else {
                retry.push((stream, w.retries + 1));
            }
        }
    }
    if changed {
        stage.apply();
    }
    if retry.is_empty() {
        return;
    }
    let gpu = app.gpu();
    let Some(stage) = stage_mut(app) else { return };
    match gpu {
        Ok(gpu) => {
            for (stream, attempts) in retry {
                tracing::info!(stream, attempts, "retrying video playback");
                stage.retry_playback(&gpu, stream, attempts);
            }
            stage.apply();
        }
        Err(_) => {
            for (stream, attempts) in retry {
                if let Some(w) = stage.watched.get_mut(&stream) {
                    w.retries = attempts;
                    w.started = Instant::now();
                    w.failed = true;
                }
            }
        }
    }
}

/// The user can retry an exhausted tile without leaving the room.
pub fn retry_tile(app: &mut App, stream: i32) {
    if stream < 0 {
        return;
    }
    let gpu = match app.gpu() {
        Ok(gpu) => gpu,
        Err(msg) => return app.toast(msg),
    };
    if let Some(stage) = stage_mut(app)
        && stage.watched.contains_key(&(stream as u32))
    {
        stage.retry_playback(&gpu, stream as u32, 0);
        stage.apply();
    }
}

// ----------------------------------------------------------- UI actions

pub fn toggle_watch(app: &mut App, id: i32) {
    // Closing a tile or showing the existing own-preview does not require
    // creating/probing a GPU device (particularly after a driver reset).
    let Some(watching) = stage_mut(app).map(|stage| stage.is_watching(id)) else { return };
    let gpu = if !watching && id != SELF_TILE { app.gpu().ok() } else { None };
    let Some(stage) = stage_mut(app) else { return };
    if watching {
        stage.unwatch(id);
    } else if id == SELF_TILE {
        stage.show_self(true, false);
    } else if let Some(gpu) = gpu {
        stage.watch(&gpu, id as u32);
    }
    stage.apply();
    crate::room::refresh(app);
}

/// Esc in the room: stop watching everything on the stage; with nothing
/// on it, leave (closing a room with people in it still asks first).
pub fn escape(app: &mut App) {
    if matches!(&app.mode, Mode::Viewer(_)) {
        app.request(crate::app::Confirm::CloseRoom);
        return;
    }
    let Some(stage) = stage_mut(app) else { return };
    if stage.order.is_empty() {
        app.request(crate::app::Confirm::CloseRoom);
        return;
    }
    for id in stage.order.clone() {
        stage.unwatch(id);
    }
    stage.apply();
    crate::room::refresh(app);
    app.toast(tr!("Você parou de ver as telas. Esc de novo sai da sala."));
}

pub fn focus_tile(app: &mut App, id: i32) {
    let Some(stage) = stage_mut(app) else { return };
    if stage.focus() == Some(id) {
        return;
    }
    stage.set_focus(id);
    stage.apply();
}

/// Double-click on a tile among several: mosaic → this one large; on the
/// large one → back to the mosaic.
pub fn zoom_tile(app: &mut App, id: i32) {
    let Some(stage) = stage_mut(app) else { return };
    let back_to_grid = stage.layout == Layout::Focus && stage.focus() == Some(id);
    if !back_to_grid {
        stage.set_focus(id);
    }
    set_layout(app, back_to_grid);
}

pub fn set_layout(app: &mut App, grid: bool) {
    let Some(stage) = stage_mut(app) else { return };
    stage.layout = if grid { Layout::Grid } else { Layout::Focus };
    stage.apply();
    app.orbit_set(|o| o.set_stage_grid(grid));
}

pub fn tile_resized(app: &mut App, id: i32, w: f32, h: f32) {
    let scale = app.ui().window().scale_factor();
    if let Some(stage) = stage_mut(app)
        && stage.set_viewport(id, (w * scale) as u32, (h * scale) as u32)
    {
        // Not from inside the layout pass that reported the size.
        post(|app| {
            if let Some(stage) = stage_mut(app) {
                stage.apply();
            }
        });
    }
}

/// Friends whose volume is remembered, at most.
const PEOPLE_VOLUMES: usize = orbit_config::PlaybackConfig::MAX_PEOPLE_VOLUMES;

pub fn tile_volume(app: &mut App, id: i32, v: f32) {
    if id < 0 || !v.is_finite() {
        return;
    }
    let Some(stage) = stage_mut(app) else { return };
    stage.set_tile_volume(id as u32, v);
    // Remembered per friend (by name) for the next rooms.
    let Some(name) = stage.screens.get(&(id as u32)).map(|s| s.name.clone()) else { return };
    let people = &mut app.config.playback.people_volume;
    if people.contains_key(&name) || people.len() < PEOPLE_VOLUMES {
        people.insert(name, v.clamp(0.0, 1.0));
    }
}

/// A screen appeared: use the volume chosen for this friend last time.
pub fn apply_remembered_volume(app: &mut App, stream: u32, name: &str) {
    let Some(v) = app.config.playback.people_volume.get(name).copied().filter(|v| v.is_finite()) else { return };
    if let Some(stage) = stage_mut(app) {
        stage.set_tile_volume(stream, v);
    }
}

pub fn tile_mute(app: &mut App, id: i32) {
    if id >= 0
        && let Some(stage) = stage_mut(app)
    {
        stage.toggle_tile_mute(id as u32);
    }
}

/// Puts every shared screen on stage (grid).
pub fn watch_all(app: &mut App) {
    let gpu = app.gpu().ok();
    let Some(stage) = stage_mut(app) else { return };
    let Some(gpu) = gpu else { return };
    let ids: Vec<u32> = stage.screens.keys().copied().collect();
    for id in ids {
        stage.watch(&gpu, id);
    }
    let several = stage.order.len() > 1;
    stage.apply();
    if several {
        set_layout(app, true);
    }
    crate::room::refresh(app);
}
