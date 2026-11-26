//! Interface language. The Portuguese text in the source is the original;
//! English comes from `translations/en/LC_MESSAGES/orbit-desktop.po`, the
//! same file Slint bundles for the `.slint` strings, so one catalog covers
//! both sides.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

const EN_PO: &str = include_str!("../translations/en/LC_MESSAGES/orbit-desktop.po");

static ENGLISH: AtomicBool = AtomicBool::new(false);
static CATALOG: OnceLock<HashMap<String, String>> = OnceLock::new();

/// Translates a literal: `tr!("Sala criada.")`, or with `{}` placeholders
/// filled in order: `tr!("{} entrou na sala", name)`.
macro_rules! tr {
    ($s:expr) => {
        $crate::i18n::get($s)
    };
    ($s:expr, $($arg:expr),+ $(,)?) => {
        $crate::i18n::fill($crate::i18n::get($s), &[$(&$arg as &dyn std::fmt::Display),+])
    };
}

/// Language picked in Configurações › Aparência.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    Portuguese,
    English,
}

impl Language {
    /// "pt-BR" / "en" as stored in the config; anything else follows Windows.
    pub fn resolve(setting: &str) -> Self {
        match setting {
            "pt-BR" => Self::Portuguese,
            "en" => Self::English,
            _ => system_language(),
        }
    }
}

pub fn set(lang: Language) {
    ENGLISH.store(lang == Language::English, Ordering::Relaxed);
    // Slint: "" is the original text (Portuguese), "en" the bundled catalog.
    let _ = slint::select_bundled_translation(if lang == Language::English { "en" } else { "" });
}

pub fn get(s: &'static str) -> &'static str {
    if !ENGLISH.load(Ordering::Relaxed) {
        return s;
    }
    CATALOG.get_or_init(|| parse(EN_PO)).get(s).map_or(s, |t| t.as_str())
}

pub fn fill(template: &str, args: &[&dyn std::fmt::Display]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    let mut next = 0;
    while let Some(at) = rest.find('{') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        let Some(close) = tail.find('}') else {
            out.push_str(tail);
            return out;
        };
        let inner = &tail[1..close];
        let index = if inner.is_empty() {
            next += 1;
            Some(next - 1)
        } else {
            inner.parse::<usize>().ok()
        };
        match index.and_then(|i| args.get(i)) {
            Some(a) => out.push_str(&a.to_string()),
            None => out.push_str(&tail[..=close]),
        }
        rest = &tail[close + 1..];
    }
    out.push_str(rest);
    out
}

/// Portuguese when Windows is set to Portuguese, English otherwise.
fn system_language() -> Language {
    #[cfg(windows)]
    #[allow(unsafe_code)]
    {
        use windows::Win32::Globalization::GetUserDefaultUILanguage;
        // SAFETY: plain query without arguments.
        let lang = unsafe { GetUserDefaultUILanguage() };
        // Primary language id 0x16 is Portuguese (Brazil and Portugal).
        if lang & 0x3ff == 0x16 { Language::Portuguese } else { Language::English }
    }
    #[cfg(not(windows))]
    {
        let lang = std::env::var("LANG").unwrap_or_default();
        if lang.starts_with("pt") { Language::Portuguese } else { Language::English }
    }
}

/// Minimal .po reader: msgid/msgstr pairs with C escapes, no plurals.
fn parse(po: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let (mut id, mut text, mut field) = (String::new(), String::new(), 0u8);
    let flush = |map: &mut HashMap<String, String>, id: &mut String, text: &mut String| {
        if !id.is_empty() && !text.is_empty() {
            map.insert(std::mem::take(id), std::mem::take(text));
        }
        id.clear();
        text.clear();
    };
    for line in po.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("msgid ") {
            flush(&mut map, &mut id, &mut text);
            field = 1;
            id.push_str(&unquote(rest));
        } else if let Some(rest) = line.strip_prefix("msgstr ") {
            field = 2;
            text.push_str(&unquote(rest));
        } else if line.starts_with('"') {
            match field {
                1 => id.push_str(&unquote(line)),
                2 => text.push_str(&unquote(line)),
                _ => {}
            }
        } else if line.is_empty() || line.starts_with('#') {
            field = 0;
        }
    }
    flush(&mut map, &mut id, &mut text);
    map
}

fn unquote(s: &str) -> String {
    let s = s.trim().trim_start_matches('"').trim_end_matches('"');
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}
