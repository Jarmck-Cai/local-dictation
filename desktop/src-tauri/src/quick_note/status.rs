//! Single source of the state shown by the list, detail page and overlay.
//! Legacy manifests are interpreted here at read time and never rewritten.

use super::storage::QuickNoteManifest;

// `recording` is the seventh state; it exists only while capturing.
pub const SAVED: &str = "saved";
pub const TRANSCRIBING: &str = "transcribing";
pub const CLEANING: &str = "cleaning";
pub const CLEANUP_FAILED: &str = "cleanup_failed";
pub const NEEDS_RETRY: &str = "needs_retry";
pub const DONE: &str = "done";

pub const RETRY_TRANSCRIBE: &str = "transcribe";
/// Create the base note from `asr.txt`, then clean it if allowed.
pub const RETRY_GENERATE: &str = "generate";
pub const RETRY_CLEANUP: &str = "cleanup";

#[derive(Default)]
pub struct Facts {
    pub active: bool,
    pub has_manifest: bool,
    pub has_audio: bool,
    pub has_asr: bool,
    pub asr_unreadable: bool,
    pub has_note: bool,
    pub note_mode: Option<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct View {
    pub display_state: &'static str,
    pub retry_kind: Option<&'static str>,
    pub error: Option<String>,
    pub cleanup_status: Option<String>,
    pub cleanup_reason: Option<String>,
}

/// Skips the user chose through settings are ordinary completions.
pub fn is_chosen_skip(reason: Option<&str>) -> bool {
    matches!(
        reason,
        None | Some("cleanup_off" | "local_cleanup_unsupported" | "local_only" | "legacy_plain")
    )
}

fn inferred_cleanup(
    manifest: &QuickNoteManifest,
    facts: &Facts,
) -> (Option<String>, Option<String>) {
    if manifest.cleanup_status.is_some() {
        return (
            manifest.cleanup_status.clone(),
            manifest.cleanup_reason.clone(),
        );
    }
    let pair =
        |status: &str, reason: Option<&str>| (Some(status.to_string()), reason.map(str::to_string));
    if manifest.status == "failed" && manifest.failed_step.as_deref() == Some("note_cleanup") {
        return pair("failed", manifest.error.as_deref());
    }
    if manifest.status != "complete" {
        return (None, None);
    }
    match (
        manifest.cleanup_route.as_deref(),
        facts.note_mode.as_deref(),
    ) {
        (Some("cloud"), _) => pair("done", None),
        (Some("cloud_fallback"), _) => pair("fallback", Some("legacy_fallback")),
        (Some("plain"), _) | (None, Some("plain" | "raw")) => pair("skipped", Some("legacy_plain")),
        (None, Some("cleaned")) => pair("done", None),
        _ => (None, None),
    }
}

pub fn derive(manifest: &QuickNoteManifest, facts: &Facts) -> View {
    let (mut cleanup_status, mut cleanup_reason) = inferred_cleanup(manifest, facts);
    let status = manifest.status.as_str();

    if facts.active && facts.has_asr && facts.has_note {
        if let Some(planned) = manifest.cleanup_status.as_deref() {
            if planned != "pending" {
                return settled(cleanup_status, cleanup_reason, None);
            }
        }
    }
    if facts.active {
        let display_state = if facts.has_asr {
            CLEANING
        } else if status == "transcribing" {
            TRANSCRIBING
        } else {
            SAVED
        };
        return View {
            display_state,
            cleanup_status,
            ..View::default()
        };
    }

    let needs_retry = |error: &str, retry_kind| View {
        display_state: NEEDS_RETRY,
        retry_kind,
        error: Some(error.to_string()),
        cleanup_status: None,
        cleanup_reason: None,
    };
    let recorded = manifest.error.as_deref();

    if !facts.has_asr {
        if status == "complete" && facts.has_manifest {
            return settled(cleanup_status, cleanup_reason, None);
        }
        let error = if facts.asr_unreadable {
            "asr_unreadable"
        } else if !facts.has_audio {
            "audio_missing"
        } else if !facts.has_manifest {
            "manifest_missing"
        } else if status == "failed" {
            recorded.unwrap_or("transcribe_failed")
        } else if matches!(status, "transcribed" | "noting") {
            "empty_transcript"
        } else {
            "interrupted"
        };
        let retry = (facts.has_audio && !facts.asr_unreadable).then_some(RETRY_TRANSCRIBE);
        return needs_retry(error, retry);
    }

    let never_written = !facts.has_note && manifest.note_sha256.is_none();
    if never_written {
        let error = if !facts.has_manifest {
            "manifest_missing"
        } else {
            recorded.unwrap_or("interrupted")
        };
        let mut view = needs_retry(error, Some(RETRY_GENERATE));
        view.cleanup_status = cleanup_status;
        view.cleanup_reason = cleanup_reason;
        return view;
    }

    if status != "complete" {
        cleanup_status = Some(
            if status == "failed" {
                "failed"
            } else {
                "interrupted"
            }
            .into(),
        );
        cleanup_reason = Some(recorded.unwrap_or("interrupted").to_string());
    } else if cleanup_status.as_deref() == Some("pending") {
        cleanup_status = Some("interrupted".into());
        cleanup_reason = Some("interrupted".into());
    }
    settled(cleanup_status, cleanup_reason, Some(RETRY_CLEANUP))
}

fn settled(
    cleanup_status: Option<String>,
    cleanup_reason: Option<String>,
    retry: Option<&'static str>,
) -> View {
    let (display_state, retry_kind) = match cleanup_status.as_deref() {
        Some("fallback" | "failed" | "interrupted") => (CLEANUP_FAILED, retry),
        Some("skipped") if !is_chosen_skip(cleanup_reason.as_deref()) => (CLEANUP_FAILED, retry),
        Some("skipped" | "protected") => (DONE, retry),
        _ => (DONE, None),
    };
    View {
        display_state,
        retry_kind,
        error: None,
        cleanup_status,
        cleanup_reason,
    }
}
