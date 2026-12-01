//! Configurable keyboard shortcuts: room keys (single key) and the global
//! "share/stop" combination (modifiers + key).

use orbit_config::Shortcuts;

/// Room actions, in the order shown in Configurações › Atalhos.
pub const ROOM_ACTIONS: [&str; 8] = [
    "Tela cheia",
    "Janela flutuante",
    "Foco / grade",
    "Compartilhar ou parar",
    "Silenciar",
    "Diagnóstico",
    "Painel lateral",
    "Copiar convite (anfitrião)",
];
pub const GLOBAL_ACTION: &str = "Compartilhar ou parar (em qualquer lugar do Windows)";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoomAction {
    Fullscreen,
    Compact,
    Layout,
    Share,
    Mute,
    Diagnostics,
    Panel,
    CopyInvite,
}

const ACTIONS: [RoomAction; 8] = [
    RoomAction::Fullscreen,
    RoomAction::Compact,
    RoomAction::Layout,
    RoomAction::Share,
    RoomAction::Mute,
    RoomAction::Diagnostics,
    RoomAction::Panel,
    RoomAction::CopyInvite,
];

/// Slint reports F1 to F12 as private-use characters U+F704 to U+F70F.
const F_KEY_BASE: u32 = 0xF704;

/// Name of the key in a Slint key event's text, if it can be a shortcut.
pub fn key_name(text: &str) -> Option<String> {
    let mut chars = text.chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    match c {
        'a'..='z' | 'A'..='Z' | '0'..='9' => Some(c.to_ascii_uppercase().to_string()),
        ' ' => Some("Espaço".into()),
        // With Ctrl held, some platforms report the control character.
        '\u{1}'..='\u{1a}' => char::from_u32(u32::from(c) + 0x40).map(|l| l.to_string()),
        _ => {
            let n = u32::from(c);
            (F_KEY_BASE..F_KEY_BASE + 12).contains(&n).then(|| format!("F{}", n - F_KEY_BASE + 1))
        }
    }
}

fn valid_key(name: &str) -> bool {
    match name {
        "Espaço" => true,
        n if n.len() == 1 => n.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()),
        n => n.strip_prefix('F').and_then(|d| d.parse::<u8>().ok()).is_some_and(|d| (1..=12).contains(&d)),
    }
}

/// Modifier bits of a global combination.
pub const CTRL: u32 = 1;
pub const ALT: u32 = 2;
pub const SHIFT: u32 = 4;

/// Parses "Ctrl+Alt+O" into (modifiers, key). At least one modifier.
pub fn parse_global(s: &str) -> Option<(u32, String)> {
    let mut mods = 0;
    let mut key = None;
    for part in s.split('+').map(str::trim) {
        match part {
            "Ctrl" => mods |= CTRL,
            "Alt" => mods |= ALT,
            "Shift" => mods |= SHIFT,
            k if valid_key(k) && key.is_none() => key = Some(k.to_owned()),
            _ => return None,
        }
    }
    (mods != 0).then_some(())?;
    key.map(|k| (mods, k))
}

pub fn format_global(mods: u32, key: &str) -> String {
    let mut s = String::new();
    for (bit, name) in [(CTRL, "Ctrl+"), (ALT, "Alt+"), (SHIFT, "Shift+")] {
        if mods & bit != 0 {
            s.push_str(name);
        }
    }
    s.push_str(key);
    s
}

/// Windows virtual-key code of a key name.
pub fn virtual_key(name: &str) -> Option<u32> {
    match name {
        "Espaço" => Some(0x20),
        n if n.len() == 1 => n.chars().next().map(u32::from),
        n => n.strip_prefix('F').and_then(|d| d.parse::<u32>().ok()).filter(|d| (1..=12).contains(d)).map(|d| 0x6F + d),
    }
}

fn room_keys(s: &Shortcuts) -> [&String; 8] {
    [&s.fullscreen, &s.compact, &s.layout, &s.share, &s.mute, &s.diagnostics, &s.panel, &s.copy_invite]
}

fn room_keys_mut(s: &mut Shortcuts) -> [&mut String; 8] {
    [
        &mut s.fullscreen,
        &mut s.compact,
        &mut s.layout,
        &mut s.share,
        &mut s.mute,
        &mut s.diagnostics,
        &mut s.panel,
        &mut s.copy_invite,
    ]
}

/// Replaces unusable or duplicated entries with the defaults.
pub fn sanitize(s: &mut Shortcuts) {
    let defaults = Shortcuts::default();
    let d = room_keys(&defaults).map(|k| k.clone());
    let mut seen: Vec<String> = Vec::new();
    for (i, k) in room_keys_mut(s).into_iter().enumerate() {
        if !valid_key(k) || seen.contains(k) {
            *k = d[i].clone();
        }
        seen.push(k.clone());
    }
    if parse_global(&s.global_share).is_none() {
        s.global_share = defaults.global_share;
    }
}

pub fn room_key(s: &Shortcuts, i: usize) -> String {
    room_keys(s).get(i).map(|k| (*k).clone()).unwrap_or_default()
}

/// Sets room shortcut `i`; fails if another action already uses the key.
pub fn set_room_key(s: &mut Shortcuts, i: usize, key: &str) -> Result<(), String> {
    if let Some(j) = room_keys(s).iter().position(|k| k.as_str() == key)
        && j != i
    {
        return Err(tr!("“{}” já é usado por “{}”.", display_key(key), tr!(ROOM_ACTIONS[j])));
    }
    if let Some(k) = room_keys_mut(s).into_iter().nth(i) {
        *k = key.to_owned();
    }
    Ok(())
}

/// Action bound to a pressed key (no modifiers) in the room.
pub fn action_for(s: &Shortcuts, text: &str) -> Option<RoomAction> {
    let name = key_name(text)?;
    room_keys(s).iter().position(|k| **k == name).map(|i| ACTIONS[i])
}

/// Key name as shown to the user (the stored name stays the same).
pub fn display_key(key: &str) -> String {
    key.replace("Espaço", tr!("Espaço"))
}
