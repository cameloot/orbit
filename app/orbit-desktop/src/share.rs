//! Sharing this participant's own screen (host or guest): capture, encode
//! (main + light on demand) and application audio, feeding the room.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

static SHARE_GENERATION: AtomicU64 = AtomicU64::new(1);

use orbit_audio::{AudioCapture, AudioCaptureConfig, AudioStats};
use orbit_capture::SourceId;
use orbit_core::{
    AudioFormat, Demand, EncodedAudioPacket, EncodedVideoFrame, FrameRate, Resolution, StreamInfo, Tier, VideoCodec,
};
use orbit_session::{MediaSink, Uplink};
use orbit_video::{
    ActiveVideo, PipelineEvent, PreviewSink, VideoError, VideoPipeline, VideoPipelineConfig, VideoStats,
};
use slint::ComponentHandle;

use crate::app::{App, Mode, post};
use crate::forms::VideoChoice;
use crate::stage::{SELF_TILE, stage_mut};
use crate::{Orbit, text};

const BLOCKED_BANNER: &str = "Seu som está fora da transmissão: o Discord (ou outro app de conversa) toca no mesmo dispositivo de saída, e neste Windows não dá para separar. Mande o app de conversa para outro dispositivo (Configurações do Windows > Som > Volume do aplicativo e preferências de dispositivo), escolha outro dispositivo ao criar a sala ou atualize o Windows.";

#[derive(Clone)]
pub struct StreamChoice {
    pub source: SourceId,
    pub source_key: String,
    pub source_title: String,
    pub video: VideoChoice,
    pub cursor: bool,
    pub audio: bool,
    pub automatic_audio: bool,
    pub apps: Vec<String>,
    pub excluded_apps: Vec<String>,
    pub app_gains: std::collections::BTreeMap<String, u8>,
    /// Windows 10: output device whose sound is sent (`None`: the default).
    pub device: Option<String>,
    /// Only this part of the screen (monitors only).
    pub crop: Option<orbit_core::Crop>,
}

/// Where this participant's encoded screen goes.
#[derive(Clone)]
pub enum ShareSink {
    /// The host's own screen (relayed by the local room).
    Host(MediaSink),
    /// A guest's screen (uploaded once to the host).
    Guest(Uplink),
}

impl ShareSink {
    fn send_video(&self, t: Tier, f: EncodedVideoFrame) {
        match self {
            Self::Host(m) => m.send_video(t, f),
            Self::Guest(u) => u.send_video(t, f),
        }
    }

    fn send_audio(&self, p: &EncodedAudioPacket) {
        match self {
            Self::Host(m) => m.send_audio(p),
            Self::Guest(u) => u.send_audio(p),
        }
    }

    fn take_keyframe(&self, t: Tier) -> bool {
        match self {
            Self::Host(m) => m.take_keyframe_request(t),
            Self::Guest(u) => u.take_keyframe_request(t),
        }
    }

    fn demand(&self) -> Demand {
        match self {
            Self::Host(m) => m.demand(),
            Self::Guest(u) => u.demand(),
        }
    }

    fn room_codecs(&self) -> orbit_core::CodecSet {
        match self {
            Self::Host(m) => m.room_codecs(),
            Self::Guest(u) => u.room_codecs(),
        }
    }

    fn allow_pointing(&self, allowed: bool) {
        match self {
            Self::Host(m) => m.allow_pointing(allowed),
            Self::Guest(u) => u.allow_pointing(allowed),
        }
    }

    fn announce(&self, info: Option<StreamInfo>) {
        match (self, info) {
            (Self::Host(m), Some(i)) => m.start_stream(i),
            (Self::Host(m), None) => m.stop_stream(),
            (Self::Guest(u), i) => u.present(i),
        }
    }
}

/// GPU reset recovery: wait for the driver to settle, retry at most this
/// often within the window.
const RESET_RESTART_DELAY: std::time::Duration = std::time::Duration::from_secs(3);
const RESET_WINDOW: std::time::Duration = std::time::Duration::from_secs(600);
const MAX_RESET_RESTARTS: usize = 3;

pub struct Share {
    pub sink: ShareSink,
    /// Last chosen source and quality (kept between shares).
    pub choice: Option<StreamChoice>,
    epoch: u32,
    generation: u64,
    compatibility_codec: bool,
    recovery_level: u8,
    video: Option<VideoPipeline>,
    audio: Option<AudioCapture>,
    pub active: Option<ActiveVideo>,
    pub video_stats: VideoStats,
    pub audio_stats: AudioStats,
    pub protected: bool,
    /// An exclusive-fullscreen game is running while sharing.
    pub exclusive: bool,
    /// The capture is a whole monitor (Orbit itself is kept out of it).
    pub monitor: bool,
    /// Pointer marks on this screen go out in the stream (see `StreamInfo`).
    pub marks_in_stream: bool,
    pub busy: bool,
    pub paused: bool,
    /// Automatic restarts after GPU resets, to give up on a driver that
    /// keeps crashing.
    reset_restarts: Vec<std::time::Instant>,
}

impl Share {
    pub fn new(sink: ShareSink) -> Self {
        Self {
            sink,
            choice: None,
            epoch: 0,
            generation: SHARE_GENERATION.fetch_add(1, Ordering::Relaxed),
            compatibility_codec: false,
            recovery_level: 0,
            video: None,
            audio: None,
            active: None,
            monitor: false,
            marks_in_stream: false,
            video_stats: VideoStats::default(),
            audio_stats: AudioStats::default(),
            protected: false,
            exclusive: false,
            busy: false,
            paused: false,
            reset_restarts: Vec::new(),
        }
    }

    pub fn live(&self) -> bool {
        self.video.is_some()
    }

    /// Host can show an exact subscription count. Guest receives aggregate
    /// demand only, so never invent a viewer count.
    pub fn audience(&self) -> String {
        if !self.live() {
            return String::new();
        }
        match &self.sink {
            ShareSink::Host(sink) => tr!("{} assistindo", sink.host_screen_watchers()),
            ShareSink::Guest(sink) if sink.demand() != Demand::NONE => tr!("Há espectadores").into(),
            ShareSink::Guest(_) => tr!("Sem espectadores").into(),
        }
    }

    pub fn audio_live(&self) -> bool {
        self.audio.is_some()
    }

    /// Stops producers first, then (optionally) tells the room. A restart
    /// with new settings skips the announcement: the new start replaces it.
    fn halt(&mut self, announce: bool) {
        self.generation = SHARE_GENERATION.fetch_add(1, Ordering::Relaxed);
        self.video = None;
        self.audio = None;
        self.active = None;
        self.protected = false;
        self.exclusive = false;
        self.video_stats = VideoStats::default();
        self.audio_stats = AudioStats::default();
        if announce {
            self.sink.announce(None);
        }
    }

    /// Why the others may not see the picture, for the stage notice.
    pub fn warning(&self) -> &'static str {
        if !self.live() {
            ""
        } else if self.protected {
            tr!(
                "A sua tela está totalmente preta. Conteúdo protegido (DRM), como Netflix ou Disney+, é bloqueado pelo próprio Windows na captura: os outros verão preto. O Orbit não contorna essa proteção."
            )
        } else if self.exclusive {
            tr!(
                "Um jogo está em tela cheia exclusiva: o Windows não deixa nenhum programa capturar a imagem dele (os outros podem ver a área de trabalho ou uma tela preta). Nas opções de vídeo do jogo, escolha \"Janela sem bordas\" ou \"Tela cheia (janela)\"."
            )
        } else {
            ""
        }
    }

    pub fn summary(&self) -> String {
        let Some(c) = &self.choice else { return String::new() };
        let v = &c.video;
        match &self.active {
            Some(a) => format!(
                "{} · {} × {} · {} FPS · {} · {} · {}",
                c.source_title,
                a.width,
                a.height,
                a.fps,
                text::mbps(a.bitrate_kbps),
                codec_name(a.codec),
                a.encoder.name
            ),
            None => format!(
                "{} · {} · {} · {}",
                c.source_title,
                match v.resolution {
                    Resolution::Hd720 => "720p",
                    Resolution::FullHd1080 => "1080p",
                    Resolution::Source => tr!("resolução nativa"),
                },
                match v.frame_rate {
                    FrameRate::Fps30 => "30 FPS",
                    FrameRate::Fps60 => "60 FPS",
                    FrameRate::Fps120 => "120 FPS",
                    FrameRate::Source => tr!("FPS da origem"),
                },
                text::mbps(v.bitrate.kbps())
            ),
        }
    }

    pub fn diagnostics(&self, lines: &mut Vec<(String, String)>) {
        let Some(a) = &self.active else { return };
        let s = &self.video_stats;
        lines.push((
            tr!("Sua tela").into(),
            format!("{} × {} · {} · {}", a.width, a.height, codec_name(a.codec), a.encoder.name),
        ));
        lines.push((tr!("Captura").into(), format!("{} fps", text::dec1(s.capture_fps))));
        lines.push((
            tr!("Codificação").into(),
            format!(
                "{} fps · {} ms · {}",
                text::dec1(s.encode_fps),
                text::dec1(s.encode_latency_ms),
                text::mbps(s.bitrate_kbps)
            ),
        ));
        if s.local_fps_limit > 0 {
            lines.push((tr!("Limite local de FPS").into(), format!("{} FPS", s.local_fps_limit)));
        }
        if let Some(c) = &self.choice
            && s.target_kbps < c.video.bitrate.kbps()
        {
            lines.push((
                tr!("Taxa adaptada").into(),
                tr!("{} de {} (conexão)", text::mbps(s.target_kbps), text::mbps(c.video.bitrate.kbps())),
            ));
        }
        if self.audio.is_some() {
            lines.push((
                tr!("Áudio enviado").into(),
                if self.audio_stats.blocked {
                    tr!("fora: app de conversa no mesmo dispositivo").into()
                } else {
                    tr!("{} fonte(s) · {} kbps", self.audio_stats.active_sources, self.audio_stats.bitrate_kbps)
                },
            ));
        }
    }

    pub fn shutdown(&mut self) {
        if self.live() {
            self.halt(true);
        }
    }
}

pub fn codec_name(c: VideoCodec) -> &'static str {
    c.label()
}

pub fn share_mut(app: &mut App) -> Option<&mut Share> {
    match &mut app.mode {
        Mode::Host(h) => Some(&mut h.share),
        Mode::Viewer(v) => Some(&mut v.share),
        Mode::Idle => None,
    }
}

/// Reads the source/quality section of the create form or the share sheet.
pub fn read_choice(app: &App) -> Result<StreamChoice, String> {
    let ui = app.ui();
    let o = ui.global::<Orbit>();
    let source = app.lists.selected_source(&ui).ok_or(tr!("Escolha o que compartilhar."))?;
    let video = app.read_video_form(&ui)?;
    let per_app = orbit_audio::process_loopback_supported();
    let audio = o.get_create_share_audio();
    let apps: Vec<String> = app
        .lists
        .audio_selected
        .iter()
        .filter(|a| !orbit_audio::is_communication_app(a) && !app.lists.audio_excluded.contains(*a))
        .cloned()
        .collect();
    // Windows 10 sends the PC's sound instead: no apps to pick.
    let automatic_audio = o.get_create_audio_automatic();
    if audio && per_app && !automatic_audio && apps.is_empty() {
        return Err(tr!("Marque ao menos um aplicativo de áudio ou desative o áudio do conteúdo.").into());
    }
    let crop = match (&app.lists.crop, source.id) {
        (Some((key, c)), SourceId::Monitor(_)) if *key == source.key => Some(*c),
        _ => None,
    };
    Ok(StreamChoice {
        source: source.id,
        source_key: source.key.clone(),
        source_title: source.title.clone(),
        video,
        cursor: o.get_create_cursor(),
        audio,
        automatic_audio,
        apps,
        excluded_apps: app.lists.audio_excluded.iter().cloned().collect(),
        app_gains: app.lists.audio_gains.clone(),
        device: app.lists.audio_device.clone(),
        crop,
    })
}

pub fn remember(app: &mut App, s: &StreamChoice, internet: bool) {
    let c = &mut app.config;
    c.video.resolution = s.video.resolution;
    c.video.frame_rate = s.video.frame_rate;
    c.video.bitrate_kbps = s.video.bitrate;
    c.video.profile = s.video.profile;
    c.video.gpu_budget = s.video.gpu_budget;
    c.video.text_mode = s.video.text;
    c.video.capture_cursor = s.cursor;
    c.audio.share_audio = s.audio;
    c.audio.automatic_apps = s.automatic_audio;
    c.audio.apps = s.apps.clone();
    c.audio.excluded_apps = s.excluded_apps.clone();
    c.audio.app_gains = s.app_gains.clone();
    c.audio.system_device = s.device.clone();
    c.last_room = Some(orbit_config::LastRoom {
        source_key: s.source_key.clone(),
        source_title: s.source_title.clone(),
        internet,
        crop: s.crop,
    });
    app.persist();
}

fn video_error_message(e: &VideoError) -> String {
    match e {
        VideoError::NoEncoder => {
            tr!("Nenhum codificador de vídeo por hardware disponível (NVENC, AMF ou Quick Sync).").into()
        }
        VideoError::CaptureUnsupported => tr!("A captura de tela não é suportada nesta versão do Windows.").into(),
        VideoError::SourceGone => tr!("A tela ou janela escolhida não está mais disponível. Escolha outra.").into(),
        VideoError::Api(_) => {
            tr!("Não foi possível iniciar a captura e codificação de vídeo. Detalhes em orbit.log.").into()
        }
    }
}

/// Starts sharing with the current choice.
pub fn start(app: &mut App) {
    if let Some(sh) = share_mut(app) {
        sh.paused = false;
        sh.recovery_level = 0;
        sh.compatibility_codec = false;
        sh.reset_restarts.clear();
    }
    start_inner(app);
}

fn start_inner(app: &mut App) {
    if matches!(&app.mode, Mode::Viewer(v) if !v.can_present()) {
        return app.toast(tr!("O anfitrião desativou o compartilhamento de tela para participantes."));
    }
    let gpu = match app.gpu() {
        Ok(g) => g,
        Err(m) => return app.toast(m),
    };
    let encoder = app.config.video.encoder;
    let codec_pref = app.config.video.codec;
    let encode = app.codec_caps().encode;
    let audio_kbps = app.config.audio.bitrate_kbps.kbps();
    let preview_on = app.config.ui.host_preview;
    let overlay_on = app.config.ui.show_pointer_overlay;
    let pointing = app.config.ui.allow_pointing;
    let viewport = stage_mut(app).map(|s| (s.self_viewport.clone(), s.self_pool.clone()));
    let Some(sh) = share_mut(app) else { return };
    let Some(choice) = sh.choice.clone() else { return };
    sh.epoch = sh.epoch.wrapping_add(1);
    sh.generation = SHARE_GENERATION.fetch_add(1, Ordering::Relaxed);
    let generation = sh.generation;
    let codec = if sh.compatibility_codec || sh.recovery_level > 0 {
        VideoCodec::H264
    } else {
        codec_pref.pick(encode, sh.sink.room_codecs())
    };
    let mut video = choice.video;
    if sh.recovery_level > 0 {
        video.frame_rate = FrameRate::Fps30;
        if sh.recovery_level >= 2 {
            video.resolution = Resolution::Hd720;
            video.bitrate =
                orbit_core::VideoBitrate::from_kbps(video.bitrate.kbps().min(8_000)).expect("validated bitrate");
        } else {
            if video.resolution == Resolution::Source {
                video.resolution = Resolution::FullHd1080;
            }
            video.bitrate =
                orbit_core::VideoBitrate::from_kbps(video.bitrate.kbps().min(12_000)).expect("validated bitrate");
        }
    }
    let base = orbit_gpu::qpc_100ns();
    let (s1, s2, s3) = (sh.sink.clone(), sh.sink.clone(), sh.sink.clone());
    // A fullscreen game is captured through its monitor (exclusive
    // fullscreen cannot be captured as a window).
    let (source, whole_monitor) = orbit_capture::capture_target(choice.source);
    sh.monitor = matches!(source, orbit_capture::SourceId::Monitor(_));
    let cfg = VideoPipelineConfig {
        source,
        resolution: video.resolution,
        // Text mode: 30 frames are plenty for reading and leave each one
        // twice the bits.
        frame_rate: if video.text { FrameRate::Fps30 } else { video.frame_rate },
        gpu_budget: video.gpu_budget,
        bitrate: video.bitrate,
        encoder,
        codec,
        profile: choice.video.profile,
        text_mode: choice.video.text,
        capture_cursor: choice.cursor,
        epoch: sh.epoch,
        clock_base_100ns: base,
        // Own-screen tile, fed through recycled buffers; frames that arrive
        // after the share stopped are dropped.
        preview: viewport.filter(|_| preview_on).map(|(viewport, pool)| {
            (
                viewport,
                PreviewSink(pool.sink(SELF_TILE, move |app| {
                    share_mut(app).is_some_and(|s| s.live() && s.generation == generation)
                })),
            )
        }),
        preview_fps: if video.gpu_budget == orbit_core::GpuBudget::Light {
            15
        } else {
            video.frame_rate.fixed().unwrap_or(60).min(60)
        },
        // A window redirected to its monitor (exclusive fullscreen) is never cropped.
        crop: choice.crop.filter(|_| matches!(choice.source, orbit_capture::SourceId::Monitor(_))),
    };
    let events = Arc::new(move |e: PipelineEvent| post(move |app| on_video_event(app, generation, e)));
    let pipeline = VideoPipeline::start(
        gpu,
        cfg,
        Box::new(move |t, f| s1.send_video(t, f)),
        Box::new(move |t| s2.take_keyframe(t)),
        Box::new(move || s3.demand()),
        events,
    );
    let pipeline = match pipeline {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!(error = %e, "video pipeline failed to start");
            sh.sink.announce(None);
            let msg = video_error_message(&e);
            if let Some(stage) = stage_mut(app) {
                stage.show_self(false, true);
                stage.clear_self_frame();
                stage.apply();
            }
            app.toast(msg);
            return crate::room::refresh(app);
        }
    };
    let active = pipeline.active.clone();
    sh.compatibility_codec |= active.codec != codec;
    sh.video = Some(pipeline);
    sh.active = Some(active.clone());

    let mut audio_note = None;
    let system = !orbit_audio::process_loopback_supported();
    if choice.audio && (system || choice.automatic_audio || !choice.apps.is_empty()) {
        let sink = sh.sink.clone();
        let acfg = AudioCaptureConfig {
            system,
            automatic_apps: choice.automatic_audio,
            apps: choice.apps.clone(),
            excluded_apps: choice.excluded_apps.clone(),
            app_gains: choice.app_gains.clone(),
            device: choice.device.clone(),
            bitrate_kbps: audio_kbps,
            epoch: sh.epoch,
            clock_base_100ns: base,
        };
        let on_stats = Arc::new(move |s: AudioStats| {
            post(move |app| {
                let Some(sh) = share_mut(app) else { return };
                if sh.generation != generation || !sh.live() {
                    return;
                }
                let was = sh.audio_stats.blocked;
                sh.audio_stats = s;
                // A banner, not a toast: it stays until the sound is back.
                if s.blocked && !was {
                    app.banner(tr!(BLOCKED_BANNER), true);
                } else if was && !s.blocked {
                    app.banner("", false);
                    app.toast(tr!("O som do PC voltou para a transmissão."));
                }
            })
        });
        match AudioCapture::start(acfg, Box::new(move |p| sink.send_audio(&p)), on_stats) {
            Ok(a) => {
                if a.sources == 0 && !system && !choice.automatic_audio {
                    audio_note =
                        Some(tr!("O áudio dos aplicativos selecionados entra assim que eles estiverem disponíveis."));
                }
                sh.audio = Some(a);
            }
            Err(e) => {
                tracing::warn!(error = %e, "audio capture failed to start");
                audio_note = Some(tr!("O áudio não pôde ser capturado; compartilhando somente vídeo."));
            }
        }
    }
    sh.marks_in_stream = crate::pointer::marks_go_in_stream(overlay_on, sh.monitor);
    sh.sink.announce(Some(StreamInfo {
        epoch: sh.epoch,
        codec: active.codec,
        width: active.width,
        height: active.height,
        fps: active.fps,
        kbps: active.bitrate_kbps,
        profile: choice.video.profile,
        audio: sh.audio.is_some().then_some(AudioFormat::CONTENT),
        marks_in_stream: sh.marks_in_stream,
        pointing,
    }));
    tracing::info!(w = active.width, h = active.height, fps = active.fps, encoder = %active.encoder.name, codec = ?active.codec, "sharing started");
    if let Some(stage) = stage_mut(app) {
        stage.show_self(true, true);
        stage.apply();
    }
    let compatible = active.compatibility_fallback || video != choice.video;
    let note = match (audio_note, whole_monitor) {
        (Some(n), _) => n,
        (None, _) if compatible => tr!("Compartilhando em modo de compatibilidade para maior estabilidade."),
        (None, true) => tr!("Jogo em tela cheia: compartilhando o monitor onde ele está."),
        (None, false) => tr!("Compartilhando sua tela."),
    };
    app.sound(crate::app::SoundKind::Share);
    app.toast(note);
    crate::room::refresh(app);
}

/// Room capabilities changed (someone without HEVC joined, or the last one
/// left): restart the share with the codec that now fits everyone.
pub fn codecs_changed(app: &mut App) {
    let pref = app.config.video.codec;
    let encode = app.codec_caps().encode;
    let Some(sh) = share_mut(app) else { return };
    let Some(active) = &sh.active else { return };
    let want = if sh.compatibility_codec || sh.recovery_level > 0 {
        VideoCodec::H264
    } else {
        pref.pick(encode, sh.sink.room_codecs())
    };
    if want == active.codec {
        return;
    }
    tracing::info!(?want, "switching share codec for the room");
    sh.halt(false);
    start_inner(app);
}

pub fn stop(app: &mut App) {
    let Some(sh) = share_mut(app) else { return };
    sh.paused = false;
    if !sh.live() {
        sh.generation = SHARE_GENERATION.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let blocked = sh.audio_stats.blocked;
    sh.halt(true);
    if blocked {
        app.banner("", false);
    }
    if let Some(stage) = stage_mut(app) {
        stage.show_self(false, true);
        stage.clear_self_frame();
        stage.apply();
    }
    crate::room::refresh(app);
}

/// Privacy-friendly pause releases both capture devices. Resume starts a
/// fresh epoch using the same choice; remote viewers see the share end and reappear.
pub fn toggle_pause(app: &mut App) {
    let Some(sh) = share_mut(app) else { return };
    if sh.busy {
        return;
    }
    if sh.live() {
        stop(app);
        if let Some(sh) = share_mut(app) {
            sh.paused = true;
        }
        app.toast(tr!("Transmissão pausada. Nenhuma imagem ou som está sendo enviado."));
        crate::room::refresh(app);
    } else if sh.paused && sh.choice.is_some() {
        start(app);
    }
}

pub fn toggle(app: &mut App) {
    let Some(sh) = share_mut(app) else { return };
    if sh.busy {
        return;
    }
    if sh.live() {
        stop(app);
        app.toast(tr!("Compartilhamento parado."));
    } else if sh.choice.is_some() {
        start(app);
    } else {
        open_settings(app);
    }
}

/// Applies the "others may point at my screen" choice to a live share.
pub fn apply_pointing(app: &mut App) {
    let allowed = app.config.ui.allow_pointing;
    if let Some(sh) = share_mut(app)
        && sh.live()
    {
        sh.sink.allow_pointing(allowed);
    }
}

fn on_video_event(app: &mut App, generation: u64, e: PipelineEvent) {
    let Some(sh) = share_mut(app) else { return };
    if sh.generation != generation || !sh.live() {
        return;
    }
    match e {
        PipelineEvent::Stats(s) => sh.video_stats = s,
        PipelineEvent::ProtectedContentSuspected(b) => {
            sh.protected = b;
            crate::room::refresh(app);
        }
        PipelineEvent::SourceClosed => {
            stop(app);
            app.toast(tr!("A janela compartilhada foi fechada. Compartilhamento parado."));
        }
        PipelineEvent::Failed(msg) => {
            tracing::warn!(%msg, "video pipeline failed");
            let reset = app.gpu_lost();
            stop(app);
            // Retry any capture/encoder failure, not only a driver reset.
            // Each retry lowers the workload; no endless restart loop.
            let retry_token = share_mut(app).and_then(|s| {
                s.reset_restarts.retain(|t| t.elapsed() < RESET_WINDOW);
                if s.choice.is_none() || s.recovery_level >= 2 || s.reset_restarts.len() >= MAX_RESET_RESTARTS {
                    return None;
                }
                s.recovery_level += 1;
                s.compatibility_codec = true;
                s.reset_restarts.push(std::time::Instant::now());
                Some(s.generation)
            });
            if let Some(token) = retry_token {
                app.toast(tr!("Falha de vídeo. Retomando em modo de compatibilidade…"));
                slint::Timer::single_shot(
                    if reset { RESET_RESTART_DELAY } else { std::time::Duration::from_secs(1) },
                    move || {
                        crate::app::with_app(|app| {
                            if share_mut(app)
                                .is_some_and(|s| s.generation == token && !s.live() && !s.busy && s.choice.is_some())
                            {
                                start_inner(app);
                            }
                        });
                    },
                );
            } else {
                app.toast(tr!("O compartilhamento parou após tentativas de recuperação. Detalhes em orbit.log."));
            }
        }
    }
}

/// Opens the share sheet (source, quality, audio) with the last choice.
pub fn open_settings(app: &mut App) {
    let ui = app.ui();
    let choice = share_mut(app).and_then(|s| s.choice.clone());
    let (video, cursor, audio, automatic, apps, source) = match &choice {
        Some(s) => (s.video, s.cursor, s.audio, s.automatic_audio, s.apps.clone(), Some(s.source)),
        None => {
            let c = &app.config;
            let last = c
                .last_room
                .as_ref()
                .and_then(|l| orbit_capture::list_sources().into_iter().find(|s| s.key == l.source_key).map(|s| s.id));
            (
                crate::forms::video_from_config(c),
                c.video.capture_cursor,
                c.audio.share_audio,
                c.audio.automatic_apps,
                c.audio.apps.clone(),
                last,
            )
        }
    };
    app.load_stream_form(&ui, video, cursor, audio);
    app.lists.audio_selected = apps.iter().map(|a| a.to_lowercase()).collect();
    app.lists.audio_excluded = choice
        .as_ref()
        .map_or(&app.config.audio.excluded_apps, |s| &s.excluded_apps)
        .iter()
        .map(|a| a.to_ascii_lowercase())
        .collect();
    app.lists.audio_gains = choice.as_ref().map_or(&app.config.audio.app_gains, |s| &s.app_gains).clone();
    ui.global::<Orbit>().set_create_audio_automatic(automatic);
    app.lists.crop = match &choice {
        Some(s) => s.crop.map(|c| (s.source_key.clone(), c)),
        None => app.config.last_room.as_ref().and_then(|l| l.crop.map(|c| (l.source_key.clone(), c))),
    };
    app.refresh_sources(source);
    crate::region::source_changed(app);
    app.lists.refresh_audio(&ui);
    let o = ui.global::<Orbit>();
    o.set_create_audio_automatic(automatic);
    o.set_create_error("".into());
    o.set_stream_settings_open(true);
}

/// "Compartilhar" / "Aplicar" in the share sheet.
pub fn apply_settings(app: &mut App) {
    let choice = match read_choice(app) {
        Ok(s) => s,
        Err(m) => return app.orbit_set(|o| o.set_create_error(m.into())),
    };
    let kept = app.config.last_room.as_ref().is_some_and(|l| l.internet);
    let internet = crate::host::hosting(app).map_or(kept, |h| h.room.internet());
    remember(app, &choice, internet);
    let Some(sh) = share_mut(app) else { return };
    let was_live = sh.live();
    sh.choice = Some(choice);
    app.orbit_set(|o| o.set_stream_settings_open(false));
    if was_live && let Some(sh) = share_mut(app) {
        sh.halt(false);
    }
    start(app);
}

/// Once per second while sharing: notices an exclusive-fullscreen game,
/// whose picture no capture can see.
pub fn tick(app: &mut App) {
    let Some(sh) = share_mut(app) else { return };
    if !sh.live() {
        return;
    }
    let exclusive = orbit_capture::exclusive_fullscreen_running();
    if exclusive != sh.exclusive {
        sh.exclusive = exclusive;
        if exclusive {
            tracing::info!("exclusive fullscreen application detected while sharing");
        }
        crate::room::refresh(app);
    }
}
