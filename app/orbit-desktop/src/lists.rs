//! Capture sources, network adapters and audio applications shown in the
//! create-room screen and the in-room stream settings sheet.

use std::collections::BTreeSet;
use std::net::IpAddr;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use orbit_audio::AudioApp;
use orbit_capture::{CaptureSourceInfo, SourceId};
use orbit_network::{AdapterKind, NetAdapter};
use slint::{ComponentHandle, Image, Model, ModelRc, VecModel};

use crate::{AdapterItem, AppWindow, AudioAppItem, CaptureSource, Orbit, SourceKind};

#[derive(Default)]
pub struct Lists {
    pub sources: Vec<CaptureSourceInfo>,
    screens: Rc<VecModel<CaptureSource>>,
    windows: Rc<VecModel<CaptureSource>>,
    /// Bumped on every refresh; stale thumbnail results are discarded.
    pub thumb_gen: Arc<AtomicU64>,
    pub adapters: Vec<NetAdapter>,
    audio_rows: Vec<AudioApp>,
    audio_running: BTreeSet<String>,
    /// Lower-case executable stems selected for audio capture.
    pub audio_selected: BTreeSet<String>,
    pub audio_excluded: BTreeSet<String>,
    pub audio_gains: std::collections::BTreeMap<String, u8>,
    /// Windows 10: output devices offered for the PC's sound.
    devices: Vec<orbit_audio::OutputDevice>,
    /// Chosen device id; `None` follows Windows' default.
    pub audio_device: Option<String>,
    /// Part of a screen to share, for the screen with this key.
    pub crop: Option<(String, orbit_core::Crop)>,
}

const NO_CAPTURE_WINDOWS: &str =
    "Nenhuma tela ou janela disponível. A captura requer Windows 10 (1903 ou superior) ou Windows 11.";
const NO_ADAPTERS: &str =
    "Nenhuma rede ativa encontrada. Conecte-se à Radmin VPN, ao Tailscale ou a outra rede privada e atualize.";
const AUDIO_UNSUPPORTED: &str = "Neste Windows não dá para separar o som de cada aplicativo (isso pede o Windows 10 versão 2004 ou mais nova, atualizado): vai tudo o que toca no dispositivo escolhido acima. Se o Discord ou outro app de conversa tocar nele, o som fica de fora para ninguém ouvir a conversa. Para ter som, deixe o jogo ou vídeo num dispositivo e o app de conversa em outro (ex.: caixas de som e fone). Enquanto você transmite, o som das telas dos outros fica mudo para você.";
const NO_AUDIO_APPS: &str = "Nenhum aplicativo está reproduzindo áudio. Abra o vídeo e toque em atualizar.";

impl Lists {
    pub fn refresh_sources(&mut self, ui: &AppWindow, keep: Option<SourceId>) {
        self.sources = orbit_capture::list_sources();
        self.thumb_gen.fetch_add(1, Ordering::Relaxed);
        let o = ui.global::<Orbit>();
        let item = |i: usize, s: &CaptureSourceInfo, kind| CaptureSource {
            index: i as i32,
            title: s.title.clone().into(),
            detail: s.detail.clone().into(),
            kind,
            thumb: Image::default(),
            has_thumb: false,
        };
        let mut screens = Vec::new();
        let mut windows = Vec::new();
        for (i, s) in self.sources.iter().enumerate() {
            match s.id {
                SourceId::Monitor(_) => screens.push(item(i, s, SourceKind::Monitor)),
                SourceId::Window(_) => windows.push(item(i, s, SourceKind::Window)),
            }
        }
        self.screens = Rc::new(VecModel::from(screens));
        self.windows = Rc::new(VecModel::from(windows));
        o.set_screen_sources(ModelRc::from(self.screens.clone()));
        o.set_window_sources(ModelRc::from(self.windows.clone()));
        let selected = keep.and_then(|k| self.sources.iter().position(|s| s.id == k)).or(if self.sources.is_empty() {
            None
        } else {
            Some(0)
        });
        let on_window = selected.is_some_and(|i| matches!(self.sources[i].id, SourceId::Window(_)));
        o.set_source_tab(i32::from(on_window));
        o.set_capture_sources_notice(NO_CAPTURE_WINDOWS.into());
        o.set_create_source(selected.map_or(-1, |i| i as i32));
    }

    /// Cancel remaining snapshots and release the picker image models.
    /// Source metadata stays available; the next open rebuilds thumbnails.
    pub fn cancel_thumbnails(&mut self, ui: &AppWindow) {
        self.thumb_gen.fetch_add(1, Ordering::Relaxed);
        self.screens = Rc::new(VecModel::default());
        self.windows = Rc::new(VecModel::default());
        let o = ui.global::<Orbit>();
        o.set_screen_sources(ModelRc::from(self.screens.clone()));
        o.set_window_sources(ModelRc::from(self.windows.clone()));
    }

    /// Applies a thumbnail produced by the background snapshot thread.
    pub fn set_thumb(&self, generation: u64, index: usize, thumb: Image) {
        if generation != self.thumb_gen.load(Ordering::Relaxed) {
            return;
        }
        for model in [&self.screens, &self.windows] {
            for row in 0..model.row_count() {
                if let Some(mut item) = model.row_data(row)
                    && item.index == index as i32
                {
                    item.thumb = thumb;
                    item.has_thumb = true;
                    model.set_row_data(row, item);
                    return;
                }
            }
        }
    }

    pub fn selected_source(&self, ui: &AppWindow) -> Option<&CaptureSourceInfo> {
        usize::try_from(ui.global::<Orbit>().get_create_source()).ok().and_then(|i| self.sources.get(i))
    }

    pub fn refresh_adapters(&mut self, ui: &AppWindow, preferred: Option<IpAddr>) {
        self.adapters = orbit_network::list_adapters();
        let o = ui.global::<Orbit>();
        let items: Vec<AdapterItem> = self
            .adapters
            .iter()
            .map(|a| AdapterItem {
                name: a.name.clone().into(),
                address: a.ip.to_string().into(),
                recommended: a.kind == AdapterKind::PrivateVpn,
            })
            .collect();
        // Remembered adapter, else the first private VPN, else nothing (explicit choice).
        let selected = preferred
            .and_then(|ip| self.adapters.iter().position(|a| a.ip == ip))
            .or_else(|| self.adapters.iter().position(|a| a.kind == AdapterKind::PrivateVpn));
        o.set_adapters(ModelRc::new(VecModel::from(items)));
        o.set_adapters_notice(tr!(NO_ADAPTERS).into());
        o.set_create_adapter(selected.map_or(-1, |i| i as i32));
    }

    pub fn selected_adapter(&self, ui: &AppWindow) -> Option<&NetAdapter> {
        usize::try_from(ui.global::<Orbit>().get_create_adapter()).ok().and_then(|i| self.adapters.get(i))
    }

    pub fn refresh_audio(&mut self, ui: &AppWindow) {
        let o = ui.global::<Orbit>();
        let supported = orbit_audio::process_loopback_supported();
        o.set_audio_supported(supported);
        // Windows 10: no per-app capture, but the PC's sound can still go
        // (held back while a communication app plays on the same device).
        o.set_audio_system(!supported);
        if !supported {
            o.set_audio_notice(tr!(AUDIO_UNSUPPORTED).into());
            self.devices = orbit_audio::list_output_devices();
            self.publish_devices(ui);
            return;
        }
        let mut rows = orbit_audio::list_audio_apps();
        self.audio_running = rows.iter().map(|a| a.exe.to_lowercase()).collect();
        // Remembered apps that are not running right now stay selectable;
        // capture starts automatically when they begin playing.
        for exe in self.audio_selected.iter().chain(&self.audio_excluded).chain(self.audio_gains.keys()) {
            if !rows.iter().any(|r| r.exe.eq_ignore_ascii_case(exe)) && !orbit_audio::is_communication_app(exe) {
                rows.push(AudioApp { exe: exe.clone(), display_name: exe.clone(), active: false, blocked: false });
            }
        }
        self.audio_rows = rows;
        o.set_audio_notice(tr!(NO_AUDIO_APPS).into());
        self.publish_audio(ui);
    }

    fn publish_audio(&self, ui: &AppWindow) {
        let running = &self.audio_running;
        let automatic = ui.global::<Orbit>().get_create_audio_automatic();
        let items: Vec<AudioAppItem> = self
            .audio_rows
            .iter()
            .map(|a| {
                let key = a.exe.to_lowercase();
                AudioAppItem {
                    name: a.display_name.clone().into(),
                    detail: if a.blocked {
                        tr!("Comunicação · bloqueado").into()
                    } else if !running.contains(&key) {
                        tr!("não está aberto").into()
                    } else {
                        "".into()
                    },
                    selected: !a.blocked
                        && !self.audio_excluded.contains(&key)
                        && (automatic || self.audio_selected.contains(&key)),
                    gain: f32::from(self.audio_gains.get(&key).copied().unwrap_or(100)) / 100.0,
                    blocked: a.blocked,
                    warn: false,
                    active: a.active,
                }
            })
            .collect();
        ui.global::<Orbit>().set_audio_apps(ModelRc::new(VecModel::from(items)));
    }

    fn publish_devices(&self, ui: &AppWindow) {
        // A chosen device that is gone falls back to the default one.
        let chosen = self.audio_device.as_ref().filter(|id| self.devices.iter().any(|d| &d.id == *id));
        let items: Vec<AudioAppItem> = self
            .devices
            .iter()
            .map(|d| AudioAppItem {
                name: d.name.clone().into(),
                detail: match (&d.talk, d.default) {
                    (Some(app), _) if app != "?" => tr!("{} toca aqui: som fica de fora", app).into(),
                    (Some(_), _) => tr!("não deu para verificar: som fica de fora").into(),
                    (None, true) => tr!("padrão do Windows").into(),
                    (None, false) => "".into(),
                },
                selected: chosen.map_or(d.default, |id| *id == d.id),
                gain: 1.0,
                blocked: false,
                warn: d.talk.is_some(),
                active: false,
            })
            .collect();
        ui.global::<Orbit>().set_audio_apps(ModelRc::new(VecModel::from(items)));
    }

    pub fn toggle_audio(&mut self, ui: &AppWindow, index: i32) {
        if !orbit_audio::process_loopback_supported() {
            let Some(d) = usize::try_from(index).ok().and_then(|i| self.devices.get(i)) else { return };
            // Picking the default device keeps following whatever is default.
            self.audio_device = (!d.default).then(|| d.id.clone());
            return self.publish_devices(ui);
        }
        let Some(row) = usize::try_from(index).ok().and_then(|i| self.audio_rows.get(i)) else { return };
        if row.blocked {
            return;
        }
        let key = row.exe.to_lowercase();
        if !valid_audio_rule(&key) {
            return;
        }
        if ui.global::<Orbit>().get_create_audio_automatic() {
            if !self.audio_excluded.remove(&key)
                && self.audio_excluded.len() < orbit_config::AudioConfig::MAX_AUDIO_RULES
            {
                self.audio_excluded.insert(key);
            }
        } else if self.audio_excluded.remove(&key) {
            if self.audio_selected.len() < orbit_config::AudioConfig::MAX_APPS {
                self.audio_selected.insert(key);
            }
        } else if !self.audio_selected.remove(&key) && self.audio_selected.len() < orbit_config::AudioConfig::MAX_APPS {
            self.audio_selected.insert(key);
        }
        self.publish_audio(ui);
    }

    pub fn set_audio_gain(&mut self, index: i32, value: f32) {
        if !value.is_finite() || !orbit_audio::process_loopback_supported() {
            return;
        }
        let Some(row) = usize::try_from(index).ok().and_then(|i| self.audio_rows.get(i)) else {
            return;
        };
        if row.blocked {
            return;
        }
        let key = row.exe.to_lowercase();
        if !valid_audio_rule(&key) {
            return;
        }
        let value = (value.clamp(0.0, 1.0) * 100.0).round() as u8;
        if value == 100 {
            self.audio_gains.remove(&key);
        } else if self.audio_gains.contains_key(&key)
            || self.audio_gains.len() < orbit_config::AudioConfig::MAX_AUDIO_RULES
        {
            self.audio_gains.insert(key, value);
        }
    }
}

fn valid_audio_rule(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.chars().all(|c| c.is_alphanumeric() || "._- ".contains(c))
}
