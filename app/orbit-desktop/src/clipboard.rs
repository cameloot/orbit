//! Minimal Unicode text clipboard (Windows). Used to copy invites and to
//! pre-fill the join screen when an invite is already on the clipboard.

#![allow(unsafe_code)]

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::core::{PCWSTR, w};

const FORMAT: u32 = CF_UNICODETEXT.0 as u32;
/// Clipboard text longer than this is ignored when reading.
const MAX_READ_CHARS: usize = 4096;

struct Open;

impl Open {
    fn new() -> Option<Self> {
        // The clipboard may be briefly held by another app; retry a little.
        for _ in 0..5 {
            // SAFETY: no owner window; balanced by CloseClipboard in Drop.
            if unsafe { OpenClipboard(None) }.is_ok() {
                return Some(Open);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        None
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: we own the open clipboard.
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

pub fn set_text(text: &str) -> bool {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let Some(_open) = Open::new() else { return false };
    // SAFETY: the global block is sized for `wide`, written while locked, and
    // ownership passes to the system on SetClipboardData success (freed
    // ourselves otherwise).
    unsafe {
        if EmptyClipboard().is_err() {
            return false;
        }
        let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2) else { return false };
        let ptr = GlobalLock(mem) as *mut u16;
        if ptr.is_null() {
            let _ = GlobalFree(Some(mem));
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        let _ = GlobalUnlock(mem);
        if SetClipboardData(FORMAT, Some(HANDLE(mem.0))).is_err() {
            let _ = GlobalFree(Some(mem));
            return false;
        }
        keep_private();
    }
    true
}

/// An invite is a key to the room: keep it out of the clipboard history
/// (Win+V), cloud clipboard sync and clipboard monitors.
///
/// SAFETY: call with the clipboard open by us, after setting the text.
unsafe fn keep_private() {
    // Their presence is the signal (no data needed).
    set_marker(w!("ExcludeClipboardContentFromMonitorProcessing"), None);
    // A DWORD 0 = "no".
    set_marker(w!("CanIncludeInClipboardHistory"), Some(0));
    set_marker(w!("CanUploadToCloudClipboard"), Some(0));
}

fn set_marker(name: PCWSTR, value: Option<u32>) {
    // SAFETY: registering a format name is a plain query; the block holds
    // exactly one u32 and passes to the system on success (freed otherwise).
    unsafe {
        let format = RegisterClipboardFormatW(name);
        if format == 0 {
            return;
        }
        let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, 4) else { return };
        let ptr = GlobalLock(mem) as *mut u32;
        if ptr.is_null() {
            let _ = GlobalFree(Some(mem));
            return;
        }
        ptr.write(value.unwrap_or(0));
        let _ = GlobalUnlock(mem);
        if SetClipboardData(format, Some(HANDLE(mem.0))).is_err() {
            let _ = GlobalFree(Some(mem));
        }
    }
}

pub fn get_text() -> Option<String> {
    // SAFETY: plain query.
    unsafe { IsClipboardFormatAvailable(FORMAT).ok()? };
    let _open = Open::new()?;
    // SAFETY: the handle belongs to the clipboard and is valid while it is
    // open; the text is NUL-terminated UTF-16, read up to a bounded length.
    unsafe {
        let h = GetClipboardData(FORMAT).ok()?;
        let mem = HGLOBAL(h.0);
        let ptr = GlobalLock(mem) as *const u16;
        if ptr.is_null() {
            return None;
        }
        let mut len = 0;
        while len < MAX_READ_CHARS && *ptr.add(len) != 0 {
            len += 1;
        }
        let s = (len < MAX_READ_CHARS).then(|| String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len)));
        let _ = GlobalUnlock(mem);
        s
    }
}
