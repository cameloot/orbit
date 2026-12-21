//! Process-tree selection without Windows APIs, shared by automatic and manual capture.
use std::collections::HashMap;

use crate::is_communication_app;

pub(crate) type Processes = HashMap<u32, (String, u32)>;

fn ancestors(mut pid: u32, table: &Processes) -> impl Iterator<Item = u32> + '_ {
    std::iter::from_fn(move || {
        if pid == 0 {
            return None;
        }
        let current = pid;
        pid = table.get(&pid).map_or(0, |(_, parent)| *parent);
        Some(current)
    })
    .take(64)
}

pub(crate) fn communication_ancestor(pid: u32, table: &Processes) -> Option<&str> {
    ancestors(pid, table).find_map(|p| {
        let (name, _) = table.get(&p)?;
        is_communication_app(name).then_some(name.as_str())
    })
}

fn unsafe_root(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().trim_end_matches(".exe"),
        "orbit"
            | "orbit-desktop"
            | "explorer"
            | "svchost"
            | "audiodg"
            | "system"
            | "runtimebroker"
            | "services"
            | "sihost"
            | "taskhostw"
            | "applicationframehost"
            | "dllhost"
            | "conhost"
    )
}

/// Only render-session owners are eligible in automatic mode, never arbitrary
/// ancestors such as Explorer. Manual mode uses explicitly selected names.
pub(crate) fn capture_roots(
    table: &Processes,
    sessions: &[u32],
    manual: Option<&[String]>,
    excluded: &[String],
    me: u32,
) -> Vec<u32> {
    let blocked = |name: &str| is_communication_app(name) || excluded.iter().any(|n| n.eq_ignore_ascii_case(name));
    let candidates: Vec<u32> = match manual {
        Some(apps) => table
            .iter()
            .filter_map(|(&pid, (name, _))| apps.iter().any(|a| a.eq_ignore_ascii_case(name)).then_some(pid))
            .collect(),
        None => sessions.to_vec(),
    };
    let mut roots = Vec::new();
    for pid in candidates {
        let Some((name, _)) = table.get(&pid) else { continue };
        if pid == 0
            || unsafe_root(name)
            || communication_ancestor(pid, table).is_some()
            || ancestors(pid, table).any(|p| p == me || table.get(&p).is_some_and(|(n, _)| blocked(n)))
        {
            continue;
        }
        // Group same-name helper processes but do not climb into launchers.
        let root = ancestors(pid, table)
            .take_while(|p| table.get(p).is_some_and(|(n, _)| n.eq_ignore_ascii_case(name)))
            .last()
            .unwrap_or(pid);
        // Capturing an entire tree must not include Orbit or a known voice app.
        if table.iter().any(|(&p, (n, _))| (p == me || blocked(n)) && ancestors(p, table).any(|a| a == root)) {
            continue;
        }
        roots.push(root);
    }
    roots.sort_unstable();
    roots.dedup();
    let all = roots.clone();
    roots.retain(|&p| !ancestors(p, table).skip(1).any(|a| a != p && all.contains(&a)));
    roots.truncate(16);
    roots
}

#[cfg(test)]
mod tests {
    use super::*;
    fn table() -> Processes {
        [
            (1, ("explorer", 0)),
            (2, ("chrome", 1)),
            (3, ("chrome", 2)),
            (4, ("Discord", 1)),
            (5, ("helper", 4)),
            (6, ("game", 1)),
            (7, ("orbit", 1)),
            (8, ("TS3Client_win64", 1)),
            (9, ("launcher", 1)),
            (10, ("teamspeak", 9)),
            (11, ("music", 1)),
        ]
        .into_iter()
        .map(|(p, (n, parent))| (p, (n.to_owned(), parent)))
        .collect()
    }
    #[test]
    fn user_exclusions_are_case_insensitive_and_override_manual() {
        assert_eq!(capture_roots(&table(), &[3, 6, 11], None, &["CHROME".into()], 7), vec![6, 11]);
        assert!(capture_roots(&table(), &[6], Some(&["game".into()]), &["GAME".into()], 7).is_empty());
    }

    #[test]
    fn automatic_excludes_conversations_and_self_and_deduplicates() {
        assert_eq!(capture_roots(&table(), &[1, 2, 3, 4, 5, 6, 7, 8, 9, 999], None, &[], 7), vec![2, 6]);
    }
    #[test]
    fn manual_selects_only_explicit_apps() {
        assert_eq!(capture_roots(&table(), &[], Some(&["music".into(), "Discord".into()]), &[], 7), vec![11]);
    }
    #[test]
    fn automatic_does_not_capture_an_unknown_or_empty_session() {
        assert!(capture_roots(&table(), &[0, 99], None, &[], 7).is_empty());
    }
    #[test]
    fn new_session_is_detected_and_closed_one_removed() {
        assert_eq!(capture_roots(&table(), &[6], None, &[], 7), vec![6]);
        assert_eq!(capture_roots(&table(), &[11], None, &[], 7), vec![11]);
    }
}
