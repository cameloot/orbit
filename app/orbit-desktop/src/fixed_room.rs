//! "Sala fixa": the room's certificate, key and secret kept between
//! sessions so the invite stays the same. Stored only encrypted for this
//! Windows user (DPAPI): another account or a copied file can't read it.

#![allow(unsafe_code)]

use orbit_security::SavedRoom;
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};

use crate::app::App;

const FILE: &str = "fixed-room.bin";

pub(crate) fn path(app: &App) -> Option<std::path::PathBuf> {
    app.config_dir().map(|d| d.join(FILE))
}

pub fn exists(app: &App) -> bool {
    path(app).is_some_and(|p| p.exists())
}

/// The saved room, or a new one (saved right away).
pub fn load_or_create(app: &App) -> Option<SavedRoom> {
    let saved = path(app).and_then(|p| std::fs::read(p).ok()).and_then(|b| unprotect(&b)).and_then(|mut plain| {
        let room = SavedRoom::from_bytes(&plain);
        plain.iter_mut().for_each(|b| *b = 0);
        room
    });
    match saved {
        Some(room) => Some(room),
        None => {
            let room = SavedRoom::generate()?;
            save_to(path(app), room.to_bytes()).then_some(room)
        }
    }
}

/// Stores the room (after "Novo convite" changed its secret).
pub fn save_to(path: Option<std::path::PathBuf>, mut plain: Vec<u8>) -> bool {
    use std::io::Write;
    let sealed = protect(&plain);
    plain.iter_mut().for_each(|b| *b = 0);
    let (Some(p), Some(sealed)) = (path, sealed) else { return false };
    let tmp = p.with_extension("tmp");
    let result = (|| -> std::io::Result<()> {
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&sealed)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, &p)
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(tmp);
        tracing::warn!(error = %e, "could not save the fixed room");
        return false;
    }
    true
}

pub fn forget(app: &App) {
    if let Some(p) = path(app) {
        let _ = std::fs::remove_file(p);
    }
}

pub(crate) fn protect(plain: &[u8]) -> Option<Vec<u8>> {
    crypt(plain, true)
}

pub(crate) fn unprotect(sealed: &[u8]) -> Option<Vec<u8>> {
    crypt(sealed, false)
}

fn crypt(data: &[u8], seal: bool) -> Option<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr().cast_mut() };
    let mut out = CRYPT_INTEGER_BLOB::default();
    // SAFETY: `input` points at `data` for the call; Windows allocates `out`
    // with LocalAlloc, copied and freed below (wiped first when plaintext).
    unsafe {
        let ok = if seal {
            CryptProtectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        };
        ok.ok()?;
        let bytes = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
        let copy = bytes.to_vec();
        if !seal {
            bytes.iter_mut().for_each(|b| *b = 0);
        }
        let _ = LocalFree(Some(HLOCAL(out.pbData.cast())));
        Some(copy)
    }
}
