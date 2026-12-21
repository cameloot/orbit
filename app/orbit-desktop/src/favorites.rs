//! Explicitly saved favorites only; no automatic history or recent rooms.
//! Invites are encrypted using the current Windows user's DPAPI.
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::{Orbit, app::App};

const MAX_FAVORITES: usize = 12;
const MAX_FILE: u64 = 128 * 1024;

fn path(app: &App) -> Result<std::path::PathBuf, ()> {
    app.config_dir().map(|d| d.join("favorite-rooms.bin")).ok_or(())
}

fn read(app: &App) -> Result<Vec<(String, String)>, ()> {
    let p = path(app)?;
    let stat = match std::fs::metadata(&p) {
        Ok(stat) => stat,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err(()),
    };
    if stat.len() > MAX_FILE {
        return Err(());
    }
    let sealed = std::fs::read(p).map_err(|_| ())?;
    let mut plain = crate::fixed_room::unprotect(&sealed).ok_or(())?;
    let result = parse(&plain);
    plain.fill(0);
    result
}

fn parse(plain: &[u8]) -> Result<Vec<(String, String)>, ()> {
    let text = std::str::from_utf8(plain).map_err(|_| ())?;
    let mut entries = Vec::new();
    for line in text.lines() {
        let (name, invite) = line.split_once('\t').ok_or(())?;
        if !valid_name(name)
            || invite.len() > 4096
            || entries.len() >= MAX_FAVORITES
            || !invite.get(..8).is_some_and(|prefix| prefix.eq_ignore_ascii_case("orbit://"))
        {
            return Err(());
        }
        entries.push((name.to_owned(), invite.to_owned()));
    }
    Ok(entries)
}

fn valid_name(name: &str) -> bool {
    !name.trim().is_empty() && name.chars().count() <= 32 && !name.chars().any(char::is_control)
}

fn write(app: &App, entries: &[(String, String)]) -> Result<(), ()> {
    let p = path(app)?;
    let mut plain = entries.iter().map(|(name, invite)| format!("{name}\t{invite}\n")).collect::<String>().into_bytes();
    let sealed = crate::fixed_room::protect(&plain);
    plain.fill(0);
    let sealed = sealed.ok_or(())?;
    let tmp = p.with_extension("tmp");
    std::fs::write(&tmp, sealed).map_err(|_| ())?;
    if std::fs::rename(&tmp, &p).is_err() {
        let _ = std::fs::remove_file(tmp);
        return Err(());
    }
    Ok(())
}

fn error(app: &App, message: &str) {
    app.orbit_set(|o| o.set_join_error(message.into()));
}

pub fn refresh(app: &App) {
    let entries = match read(app) {
        Ok(entries) => entries,
        Err(_) => {
            error(app, tr!("Não foi possível abrir os favoritos protegidos."));
            Vec::new()
        }
    };
    let names: Vec<SharedString> = entries.into_iter().map(|(name, _)| name.into()).collect();
    app.orbit_set(|o| o.set_favorite_rooms(ModelRc::new(VecModel::from(names))));
}

pub fn save(app: &mut App) {
    let ui = app.ui();
    let o = ui.global::<Orbit>();
    if o.get_join_busy() {
        return;
    }
    let label = o.get_favorite_label().trim().to_owned();
    let invite = o.get_join_invite().trim().to_owned();
    if !valid_name(&label) {
        return error(app, tr!("Dê um nome de até 32 caracteres ao favorito."));
    }
    if let Err(e) = orbit_security::Invite::decode(&invite) {
        return error(app, crate::text::invite_error(&e));
    }
    let Ok(mut entries) = read(app) else {
        return error(app, tr!("Não foi possível abrir os favoritos protegidos."));
    };
    if let Some(entry) = entries.iter_mut().find(|(name, _)| name.eq_ignore_ascii_case(&label)) {
        entry.1 = invite;
    } else {
        if entries.len() >= MAX_FAVORITES {
            return error(app, tr!("Você pode salvar até 12 favoritos."));
        }
        entries.push((label, invite));
    }
    if write(app, &entries).is_err() {
        return error(app, tr!("Não foi possível salvar o favorito."));
    }
    o.set_favorite_label("".into());
    o.set_join_error("".into());
    o.set_join_hint(tr!("Favorito salvo neste PC.").into());
    refresh(app);
}

pub fn select(app: &mut App, index: i32) {
    let ui = app.ui();
    let o = ui.global::<Orbit>();
    if o.get_join_busy() {
        return;
    }
    let Ok(entries) = read(app) else {
        return error(app, tr!("Não foi possível abrir os favoritos protegidos."));
    };
    let Some((name, invite)) = usize::try_from(index).ok().and_then(|i| entries.get(i)) else {
        return;
    };
    o.set_join_invite(invite.as_str().into());
    o.set_favorite_label(name.as_str().into());
    o.set_join_error("".into());
    o.set_join_hint(tr!("Convite favorito selecionado.").into());
}

pub fn remove(app: &mut App, index: i32) {
    let ui = app.ui();
    if ui.global::<Orbit>().get_join_busy() {
        return;
    }
    let Ok(mut entries) = read(app) else {
        return error(app, tr!("Não foi possível abrir os favoritos protegidos."));
    };
    let Ok(i) = usize::try_from(index) else {
        return;
    };
    if i >= entries.len() {
        return;
    }
    let _ = entries.remove(i);
    if write(app, &entries).is_err() {
        return error(app, tr!("Não foi possível salvar o favorito."));
    }
    refresh(app);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn favorites_file_has_explicit_bounded_entries() {
        assert_eq!(parse(b"Amigos\torbit://abc\n").unwrap(), vec![("Amigos".into(), "orbit://abc".into())]);
        assert!(parse(b"malformed").is_err());
        assert!(parse(b"\torbit://abc").is_err());
        assert!(!valid_name("bad\tname"));
    }
}
