//! Conversion between UI form state (indices and raw text) and typed values.
//! All user-facing messages are pt-BR.

use orbit_config::{AppConfig, ConfigError, InviteLifetime, LatencyMode, NetworkConfig, ValidationError};
use orbit_core::{
    AudioBitrate, DisplayName, DisplayNameError, EncoderPreference, FrameRate, GpuBudget, Resolution, StreamProfile,
    VideoBitrate,
};

/// Segmented-control index meaning "custom bitrate".
pub const CUSTOM_BITRATE_INDEX: i32 = VideoBitrate::PRESETS.len() as i32;

pub struct VideoForm {
    pub resolution: i32,
    pub fps: i32,
    pub bitrate: i32,
    pub custom_mbps: String,
    pub profile: i32,
    pub gpu_budget: i32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoChoice {
    pub resolution: Resolution,
    pub frame_rate: FrameRate,
    pub bitrate: VideoBitrate,
    pub profile: StreamProfile,
    pub gpu_budget: GpuBudget,
    pub text: bool,
}

/// "Prioridade" options after the three profiles: text mode, which runs on
/// the quality profile (so the wire format stays the same for everyone).
const TEXT_PROFILE_INDEX: i32 = 3;

pub fn index_of<T: PartialEq>(all: &[T], value: &T) -> i32 {
    all.iter().position(|v| v == value).map_or(-1, |i| i as i32)
}

pub fn pick<T: Copy>(all: &[T], index: i32) -> Option<T> {
    usize::try_from(index).ok().and_then(|i| all.get(i).copied())
}

pub fn video_to_form(v: VideoChoice) -> VideoForm {
    let (bitrate, custom_mbps) = match v.bitrate.preset_index() {
        Some(i) => (i as i32, String::new()),
        None => (CUSTOM_BITRATE_INDEX, (v.bitrate.kbps() / 1_000).to_string()),
    };
    VideoForm {
        resolution: index_of(&Resolution::ALL, &v.resolution),
        fps: index_of(&FrameRate::ALL, &v.frame_rate),
        bitrate,
        custom_mbps,
        profile: if v.text { TEXT_PROFILE_INDEX } else { index_of(&StreamProfile::ALL, &v.profile) },
        gpu_budget: index_of(&GpuBudget::ALL, &v.gpu_budget),
    }
}

pub fn video_from_form(form: &VideoForm) -> Result<VideoChoice, String> {
    let resolution = pick(&Resolution::ALL, form.resolution).ok_or(tr!("Selecione uma resolução."))?;
    let frame_rate = pick(&FrameRate::ALL, form.fps).ok_or(tr!("Selecione uma taxa de quadros."))?;
    let bitrate = if form.bitrate == CUSTOM_BITRATE_INDEX {
        let mbps: u32 = form
            .custom_mbps
            .trim()
            .parse()
            .map_err(|_| tr!("Informe a taxa de bits personalizada em Mbps.").to_owned())?;
        VideoBitrate::from_mbps(mbps).map_err(|_| {
            tr!(
                "A taxa de bits deve ficar entre {} e {} Mbps.",
                VideoBitrate::MIN_KBPS / 1_000,
                VideoBitrate::MAX_KBPS / 1_000
            )
        })?
    } else {
        pick(&VideoBitrate::PRESETS, form.bitrate).ok_or(tr!("Selecione uma taxa de bits."))?
    };
    let text = form.profile == TEXT_PROFILE_INDEX;
    let profile =
        if text { StreamProfile::Quality } else { pick(&StreamProfile::ALL, form.profile).unwrap_or_default() };
    Ok(VideoChoice {
        resolution,
        frame_rate,
        bitrate,
        profile,
        text,
        gpu_budget: pick(&GpuBudget::ALL, form.gpu_budget).unwrap_or_default(),
    })
}

pub fn video_from_config(c: &AppConfig) -> VideoChoice {
    video_from_settings(&c.video)
}

pub fn video_from_settings(v: &orbit_config::VideoConfig) -> VideoChoice {
    VideoChoice {
        resolution: v.resolution,
        frame_rate: v.frame_rate,
        bitrate: v.bitrate_kbps,
        profile: v.profile,
        gpu_budget: v.gpu_budget,
        text: v.text_mode,
    }
}

pub fn write_video_settings(target: &mut orbit_config::VideoConfig, v: VideoChoice) {
    target.resolution = v.resolution;
    target.frame_rate = v.frame_rate;
    target.bitrate_kbps = v.bitrate;
    target.profile = v.profile;
    target.gpu_budget = v.gpu_budget;
    target.text_mode = v.text;
}

pub fn parse_display_name(raw: &str) -> Result<DisplayName, String> {
    DisplayName::parse(raw).map_err(|e| match e {
        DisplayNameError::Empty => tr!("Informe seu nome.").into(),
        DisplayNameError::TooLong { max } => tr!("O nome pode ter no máximo {} caracteres.", max),
        DisplayNameError::DisallowedCharacter => tr!("O nome contém caracteres não permitidos.").into(),
    })
}

pub struct SettingsForm {
    pub video: VideoForm,
    pub encoder: i32,
    pub share_audio: bool,
    pub automatic_audio: bool,
    pub audio_bitrate: i32,
    pub port: String,
    pub max_viewers: String,
    pub invite_lifetime: i32,
    pub timeout: String,
    pub overlay: bool,
    pub developer: bool,
    pub preview: bool,
    pub latency: i32,
    /// 0 = automatic (HEVC when possible), 1 = always H.264.
    pub codec: i32,
    pub close_to_tray: bool,
    pub skip_leave_confirmation: bool,
    pub internet_option: bool,
    pub balance: bool,
    pub keep_awake: bool,
    pub notifications: bool,
    pub pointer_overlay: bool,
    pub allow_pointing: bool,
    pub hide_from_share: bool,
}

pub fn settings_to_form(config: &AppConfig) -> SettingsForm {
    SettingsForm {
        video: video_to_form(video_from_config(config)),
        encoder: index_of(&EncoderPreference::ALL, &config.video.encoder),
        share_audio: config.audio.share_audio,
        automatic_audio: config.audio.automatic_apps,
        audio_bitrate: config.audio.bitrate_kbps.preset_index().map_or(-1, |i| i as i32),
        port: config.network.port.to_string(),
        max_viewers: config.network.max_viewers.to_string(),
        invite_lifetime: index_of(&InviteLifetime::ALL, &config.network.invite_lifetime),
        timeout: config.network.connect_timeout_secs.to_string(),
        overlay: config.diagnostics.show_overlay,
        developer: config.diagnostics.developer,
        preview: config.ui.host_preview,
        latency: index_of(&LatencyMode::ALL, &config.playback.latency),
        codec: match config.video.codec {
            orbit_core::CodecPreference::Auto => 0,
            orbit_core::CodecPreference::Hevc => 1,
            orbit_core::CodecPreference::H264 => 2,
        },
        close_to_tray: config.ui.close_to_tray,
        skip_leave_confirmation: config.ui.skip_leave_confirmation,
        internet_option: config.network.internet_option,
        balance: config.playback.balance,
        keep_awake: config.playback.keep_awake,
        notifications: config.ui.notifications,
        pointer_overlay: config.ui.show_pointer_overlay,
        allow_pointing: config.ui.allow_pointing,
        hide_from_share: config.ui.hide_from_share,
    }
}

/// Applies the form on top of `base`, returning a validated config.
pub fn settings_from_form(base: &AppConfig, form: &SettingsForm) -> Result<AppConfig, String> {
    let video = video_from_form(&form.video)?;
    let mut cfg = base.clone();
    cfg.video.resolution = video.resolution;
    cfg.video.frame_rate = video.frame_rate;
    cfg.video.bitrate_kbps = video.bitrate;
    cfg.video.profile = video.profile;
    cfg.video.gpu_budget = video.gpu_budget;
    cfg.video.text_mode = video.text;
    cfg.video.encoder = pick(&EncoderPreference::ALL, form.encoder).unwrap_or_default();
    cfg.audio.share_audio = form.share_audio;
    cfg.audio.automatic_apps = form.automatic_audio;
    if let Some(b) = pick(&AudioBitrate::PRESETS, form.audio_bitrate) {
        cfg.audio.bitrate_kbps = b;
    }
    cfg.network.port = form.port.trim().parse().map_err(|_| message_for(&ValidationError::Port))?;
    cfg.network.max_viewers = form.max_viewers.trim().parse().map_err(|_| message_for(&ValidationError::MaxViewers))?;
    cfg.network.connect_timeout_secs =
        form.timeout.trim().parse().map_err(|_| message_for(&ValidationError::ConnectTimeout))?;
    if let Some(l) = pick(&InviteLifetime::ALL, form.invite_lifetime) {
        cfg.network.invite_lifetime = l;
    }
    cfg.diagnostics.show_overlay = form.overlay;
    cfg.diagnostics.developer = form.developer;
    cfg.ui.host_preview = form.preview;
    cfg.video.codec = match form.codec {
        1 => orbit_core::CodecPreference::Hevc,
        2 => orbit_core::CodecPreference::H264,
        _ => orbit_core::CodecPreference::Auto,
    };
    cfg.ui.close_to_tray = form.close_to_tray;
    cfg.ui.skip_leave_confirmation = form.skip_leave_confirmation;
    cfg.network.internet_option = form.internet_option;
    cfg.playback.balance = form.balance;
    cfg.playback.keep_awake = form.keep_awake;
    cfg.ui.notifications = form.notifications;
    cfg.ui.show_pointer_overlay = form.pointer_overlay;
    cfg.ui.allow_pointing = form.allow_pointing;
    cfg.ui.hide_from_share = form.hide_from_share;
    if let Some(l) = pick(&LatencyMode::ALL, form.latency) {
        cfg.playback.latency = l;
    }
    cfg.validate().map_err(|e| message_for(&e))?;
    Ok(cfg)
}

pub fn message_for(err: &ValidationError) -> String {
    let viewers = NetworkConfig::VIEWERS_RANGE;
    let timeout = NetworkConfig::TIMEOUT_RANGE;
    match err {
        ValidationError::UnsupportedSchema(_) => tr!("Versão do arquivo de configuração não suportada.").into(),
        ValidationError::Port => tr!("A porta deve ficar entre {} e 65535.", NetworkConfig::MIN_PORT),
        ValidationError::ConnectTimeout => {
            tr!("O tempo limite deve ficar entre {} e {} segundos.", timeout.start(), timeout.end())
        }
        ValidationError::MaxViewers => {
            tr!("O máximo de espectadores deve ficar entre {} e {}.", viewers.start(), viewers.end())
        }
        ValidationError::UnspecifiedBindAddress => {
            tr!("O endereço de rede deve ser o de um adaptador específico.").into()
        }
        ValidationError::Volume => tr!("Volume inválido.").into(),
        ValidationError::AudioApps => tr!("Lista de aplicativos de áudio inválida.").into(),
    }
}

pub fn config_error_message(err: &ConfigError) -> String {
    match err {
        ConfigError::Invalid(v) => message_for(v),
        ConfigError::Io(_) | ConfigError::NoConfigDir => {
            tr!("Não foi possível gravar o arquivo de configuração.").into()
        }
        ConfigError::TooLarge | ConfigError::Parse(_) | ConfigError::Serialize(_) => {
            tr!("O arquivo de configuração é inválido.").into()
        }
    }
}
