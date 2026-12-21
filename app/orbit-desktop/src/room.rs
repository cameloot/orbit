//! Room view pieces shared by the host and the guests.

use crate::app::{App, Mode};
use crate::share::Share;
use crate::stage::{SELF_TILE, Stage};
use crate::{RoomStatus, ScreenCard};

pub fn refresh(app: &mut App) {
    match &app.mode {
        Mode::Host(_) => crate::host::refresh(app),
        Mode::Viewer(_) => crate::viewer::refresh(app),
        Mode::Idle => {}
    }
    // Sharing a whole monitor: Orbit's own window stays out of the picture
    // (no mirror tunnel, and the invite or room panel never goes out),
    // unless the user wants it seen. Free either way: the compositor does it.
    #[cfg(windows)]
    {
        let hide = app.config.ui.hide_from_share;
        let monitor = crate::share::share_mut(app).is_some_and(|s| s.live() && s.monitor);
        crate::shell::hide_from_capture(&app.ui(), monitor && hide);
    }
}

/// Screens list for the side panel: the own screen first (while sharing),
/// then everyone else's.
pub fn screen_cards(share: &Share, stage: &Stage) -> Vec<ScreenCard> {
    let mut v = Vec::new();
    if share.live() {
        v.push(ScreenCard {
            id: SELF_TILE,
            name: tr!("Sua tela").into(),
            initial: "".into(),
            hue: 0,
            has_audio: false,
            watching: stage.is_watching(SELF_TILE),
            is_self: true,
            focused: stage.focus() == Some(SELF_TILE),
        });
    }
    for (id, s) in &stage.screens {
        let id = *id as i32;
        v.push(ScreenCard {
            id,
            name: s.name.clone().into(),
            initial: crate::text::initial(&s.name).into(),
            hue: crate::text::hue(&s.name),
            has_audio: s.info.audio.is_some(),
            watching: stage.is_watching(id),
            is_self: false,
            focused: stage.focus() == Some(id),
        });
    }
    v
}

#[allow(clippy::too_many_arguments)]
pub fn status(
    share: &Share,
    stage: &Stage,
    is_host: bool,
    level: i32,
    text: String,
    reconnecting: bool,
    can_share: bool,
    joined: bool,
) -> RoomStatus {
    let others = stage.screens.len();
    let unwatched = stage.screens.keys().filter(|s| !stage.is_watching(**s as i32)).count();
    let (title, detail) = if !joined {
        (tr!("Conectando…").to_owned(), String::new())
    } else if unwatched > 0 {
        (
            tr!("Escolha uma tela para assistir").to_owned(),
            if others == 1 {
                tr!("1 tela sendo compartilhada").to_owned()
            } else {
                tr!("{} telas sendo compartilhadas", others)
            },
        )
    } else if share.live() {
        (
            tr!("Você está compartilhando").to_owned(),
            tr!("Sua tela está disponível para os participantes. Você pode abrir a prévia.").to_owned(),
        )
    } else if is_host || can_share {
        (
            tr!("Ninguém está compartilhando").to_owned(),
            tr!("Compartilhe sua tela ou aguarde alguém começar.").to_owned(),
        )
    } else {
        (tr!("Aguardando").to_owned(), tr!("O vídeo aparece aqui quando alguém compartilhar a tela.").to_owned())
    };
    RoomStatus {
        is_host,
        status_level: level,
        status_text: text.into(),
        reconnecting,
        live: share.live(),
        paused: share.paused,
        busy: share.busy,
        stream_summary: share.summary().into(),
        audience: share.audience().into(),
        capture_active: share.live(),
        audio_active: share.audio_live(),
        audio_level: share.audio_stats.peak.min(1.0),
        capture_warning: share.warning().into(),
        can_share: is_host || can_share,
        guests_can_share: can_share,
        waiting_title: title.into(),
        waiting_detail: detail.into(),
    }
}
