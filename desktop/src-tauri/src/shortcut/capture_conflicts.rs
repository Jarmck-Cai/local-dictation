//! Conflict checks for capture shortcuts, evaluated against stored settings.
//! Registration-time checks cannot see them: every shortcut is unregistered
//! while the user records a new one.

use handy_keys::{Hotkey, Modifiers};

pub const CONFLICT_PREFIX: &str = "shortcut_conflict:";

const GROUPS: [Modifiers; 5] = [
    Modifiers::CTRL,
    Modifiers::OPT,
    Modifiers::SHIFT,
    Modifiers::CMD,
    Modifiers::FN,
];

pub fn is_quick_note(id: &str) -> bool {
    matches!(id, "quick_note" | "quick_note_toggle")
}

fn is_capture(id: &str) -> bool {
    is_quick_note(id) || matches!(id, "transcribe" | "transcribe_with_post_process")
}

fn group_overlaps(a: Modifiers, b: Modifiers, group: Modifiers) -> bool {
    let (a, b) = (a & group, b & group);
    (a.is_empty() && b.is_empty()) || a.intersects(b)
}

/// One physical chord can satisfy both bindings.
fn same_chord(a: Hotkey, b: Hotkey) -> bool {
    a.key == b.key
        && GROUPS
            .iter()
            .all(|group| group_overlaps(a.modifiers, b.modifiers, *group))
}

/// Pressing `other` passes through the modifier-only chord `prefix`.
fn is_prefix(prefix: Hotkey, other: Hotkey) -> bool {
    if prefix.key.is_some() || same_chord(prefix, other) {
        return false;
    }
    GROUPS.iter().all(|group| {
        let needed = prefix.modifiers & *group;
        needed.is_empty() || needed.intersects(other.modifiers & *group)
    })
}

fn collides(id: &str, candidate: &str, other_id: &str, other: &str) -> bool {
    let quick = is_quick_note(id) || is_quick_note(other_id);
    if !quick {
        if id != "transcribe" && other_id != "transcribe" {
            return false;
        }
        // Manual paste keeps its own rule: it yields to older bindings.
        if id == "paste_latest_result" || other_id == "paste_latest_result" {
            return false;
        }
    }
    // Prefixes only matter between capture shortcuts: a lone right Ctrl for
    // Quick Note must stay compatible with the default Ctrl+Shift shortcuts.
    let prefixes = quick && is_capture(id) && is_capture(other_id);
    match (candidate.parse::<Hotkey>(), other.parse::<Hotkey>()) {
        (Ok(a), Ok(b)) => same_chord(a, b) || (prefixes && (is_prefix(a, b) || is_prefix(b, a))),
        _ => candidate.trim().eq_ignore_ascii_case(other.trim()),
    }
}

/// The id of a stored binding that `candidate` for `id` would collide with.
pub fn find_conflict<'a>(
    id: &str,
    candidate: &str,
    bindings: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Option<String> {
    if candidate.trim().is_empty() {
        return None;
    }
    bindings
        .into_iter()
        .filter(|(other_id, other)| *other_id != id && !other.trim().is_empty())
        .filter(|(other_id, other)| collides(id, candidate, other_id, other))
        .map(|(other_id, _)| other_id.to_string())
        .min()
}

#[cfg(test)]
mod tests {
    use super::find_conflict;

    const STORED: [(&str, &str); 6] = [
        ("transcribe", "alt_left+super_left"),
        ("quick_note", "ctrl_right"),
        ("quick_note_toggle", ""),
        ("cancel", "escape"),
        ("copy_latest_result", "ctrl+shift+f8"),
        ("paste_latest_result", "ctrl+shift+f9"),
    ];

    fn check(id: &str, candidate: &str) -> Option<String> {
        find_conflict(id, candidate, STORED)
    }

    #[test]
    fn identical_and_side_overlapping_chords_conflict() {
        assert_eq!(
            check("quick_note_toggle", "ctrl_right").as_deref(),
            Some("quick_note")
        );
        assert_eq!(
            check("quick_note_toggle", "ctrl").as_deref(),
            Some("quick_note")
        );
        assert_eq!(
            check("quick_note_toggle", "win+alt").as_deref(),
            Some("transcribe")
        );
        assert_eq!(
            check("quick_note_toggle", "ctrl_left+shift_left+F8").as_deref(),
            Some("copy_latest_result")
        );
        assert_eq!(check("quick_note_toggle", "esc").as_deref(), Some("cancel"));
        assert_eq!(
            check("transcribe", "ctrl+shift+f8").as_deref(),
            Some("copy_latest_result")
        );
        assert_eq!(
            check("copy_latest_result", "alt+super").as_deref(),
            Some("transcribe")
        );
    }

    #[test]
    fn modifier_only_prefix_conflicts_with_quick_note() {
        assert_eq!(
            check("quick_note_toggle", "alt_left").as_deref(),
            Some("transcribe")
        );
        assert_eq!(
            check("quick_note_toggle", "alt_left+super_left+k").as_deref(),
            Some("transcribe")
        );
        assert_eq!(
            check("transcribe", "ctrl_right+shift_right").as_deref(),
            Some("quick_note")
        );
    }

    #[test]
    fn distinct_chords_and_clearing_are_allowed() {
        assert_eq!(check("quick_note_toggle", "f13"), None);
        assert_eq!(check("quick_note_toggle", "ctrl_left+super_left"), None);
        assert_eq!(check("quick_note_toggle", "alt_right+super_right"), None);
        assert_eq!(check("quick_note", "ctrl_right"), None);
        assert_eq!(check("quick_note", ""), None);
        assert_eq!(check("quick_note", "ctrl_left"), None);
    }

    #[test]
    fn default_bindings_do_not_conflict() {
        let defaults = crate::settings::get_default_settings().bindings;
        for (id, binding) in &defaults {
            let others = defaults
                .iter()
                .map(|(other, stored)| (other.as_str(), stored.current_binding.as_str()));
            assert_eq!(
                find_conflict(id, &binding.current_binding, others),
                None,
                "{id}"
            );
        }
    }

    #[test]
    fn unrelated_dictation_rules_are_unchanged() {
        assert_eq!(
            find_conflict(
                "transcribe",
                "ctrl+shift+f9",
                [("paste_latest_result", "ctrl+shift+f9")]
            ),
            None
        );
        assert_eq!(check("transcribe", "shift_left"), None);
        assert_eq!(check("toggle_cloud", "ctrl+shift+f8"), None);
    }
}
