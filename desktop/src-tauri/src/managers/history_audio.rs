//! Safe recording-path helpers for history WAV export, existence checks, and retry routing.
use crate::settings::RecognitionMode;
use std::fs;
use std::path::{Component, Path, PathBuf};

pub const AUDIO_EXPIRED: &str = "audio_expired";
pub const INVALID_AUDIO_NAME: &str = "invalid_audio_name";
pub const INVALID_EXPORT_PATH: &str = "invalid_export_path";
pub const EXPORT_FAILED: &str = "export_failed";
pub const GATEWAY_UNAVAILABLE: &str = "gateway_unavailable";
pub const EMPTY_TRANSCRIPTION: &str = "empty_transcription";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryRetryRoute {
    /// Cloud-first with a configured gateway: re-run the full WAV through `/v1/dictate`.
    CloudBatch,
    /// User explicitly chose local-only recognition.
    LocalOnly,
    /// Cloud-first but the gateway session is inactive; do not silently fall back.
    CloudUnavailable,
}

pub fn history_retry_route(mode: RecognitionMode, gateway_active: bool) -> HistoryRetryRoute {
    match mode {
        RecognitionMode::LocalOnly => HistoryRetryRoute::LocalOnly,
        RecognitionMode::CloudFirst if gateway_active => HistoryRetryRoute::CloudBatch,
        RecognitionMode::CloudFirst => HistoryRetryRoute::CloudUnavailable,
    }
}

pub fn retry_should_overwrite(raw_text: &str) -> bool {
    !raw_text.trim().is_empty()
}

pub fn retry_cleanup_fallback(
    post_process_requested: bool,
    cleanup_outcome: &str,
) -> (bool, Option<String>) {
    let fallback = post_process_requested
        && !matches!(
            cleanup_outcome,
            "cleaned" | "off" | "short_utterance_fast_path"
        );
    (fallback, fallback.then(|| cleanup_outcome.to_string()))
}

pub fn is_safe_recording_file_name(file_name: &str) -> bool {
    if file_name.is_empty() || file_name.len() > 255 {
        return false;
    }
    if file_name.contains(['/', '\\', '\0', ':']) || file_name.contains("..") {
        return false;
    }
    let path = Path::new(file_name);
    if path.is_absolute() {
        return false;
    }
    let mut components = path.components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(name)), None) => {
            name.to_str() == Some(file_name) && file_name.to_ascii_lowercase().ends_with(".wav")
        }
        _ => false,
    }
}

fn recordings_root(recordings_dir: &Path) -> Result<PathBuf, &'static str> {
    fs::canonicalize(recordings_dir).map_err(|_| AUDIO_EXPIRED)
}

/// Resolve a history WAV that still exists inside `recordings_dir`.
pub fn resolve_existing_recording_wav(
    recordings_dir: &Path,
    file_name: &str,
) -> Result<PathBuf, &'static str> {
    if !is_safe_recording_file_name(file_name) {
        return Err(INVALID_AUDIO_NAME);
    }
    let root = recordings_root(recordings_dir)?;
    let candidate = recordings_dir.join(file_name);
    if !candidate.is_file() {
        return Err(AUDIO_EXPIRED);
    }
    let resolved = fs::canonicalize(&candidate).map_err(|_| AUDIO_EXPIRED)?;
    if !resolved.starts_with(&root) || !resolved.is_file() {
        return Err(INVALID_AUDIO_NAME);
    }
    Ok(resolved)
}

pub fn recording_wav_exists(recordings_dir: &Path, file_name: &str) -> bool {
    resolve_existing_recording_wav(recordings_dir, file_name).is_ok()
}

fn validate_export_destination(
    recordings_dir: &Path,
    destination: &Path,
) -> Result<PathBuf, &'static str> {
    if !destination.is_absolute() || destination.file_name().is_none() {
        return Err(INVALID_EXPORT_PATH);
    }
    let name = destination
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or(INVALID_EXPORT_PATH)?;
    if name.contains([':', '\0']) || name.ends_with(['.', ' ']) || name.contains("..") {
        return Err(INVALID_EXPORT_PATH);
    }
    if destination
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(INVALID_EXPORT_PATH);
    }
    let parent = destination.parent().ok_or(INVALID_EXPORT_PATH)?;
    if !parent.is_dir() {
        return Err(INVALID_EXPORT_PATH);
    }
    let parent = fs::canonicalize(parent).map_err(|_| INVALID_EXPORT_PATH)?;
    if let Ok(root) = recordings_root(recordings_dir) {
        if parent.starts_with(&root) {
            return Err(INVALID_EXPORT_PATH);
        }
    }
    let target = parent.join(name);
    if let Ok(metadata) = fs::symlink_metadata(&target) {
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(INVALID_EXPORT_PATH);
        }
        if let Ok(resolved) = fs::canonicalize(&target) {
            if let Ok(root) = recordings_root(recordings_dir) {
                if resolved.starts_with(&root) {
                    return Err(INVALID_EXPORT_PATH);
                }
            }
        }
    }
    Ok(target)
}

/// Copy a history WAV to a user-chosen absolute destination outside `recordings_dir`.
pub fn export_history_wav(
    recordings_dir: &Path,
    file_name: &str,
    destination: &Path,
) -> Result<(), &'static str> {
    let source = resolve_existing_recording_wav(recordings_dir, file_name)?;
    let target = validate_export_destination(recordings_dir, destination)?;
    if source == target {
        return Err(INVALID_EXPORT_PATH);
    }
    fs::copy(&source, &target).map_err(|_| EXPORT_FAILED)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "qingshu-history-audio-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_wav(path: &Path) {
        let mut file = File::create(path).unwrap();
        file.write_all(b"RIFF").unwrap();
    }

    #[test]
    fn recording_exists_only_for_safe_present_wav() {
        let dir = temp_dir("exists");
        write_wav(&dir.join("handy-1.wav"));
        assert!(recording_wav_exists(&dir, "handy-1.wav"));
        assert!(!recording_wav_exists(&dir, "handy-missing.wav"));
        assert!(!recording_wav_exists(&dir, "../handy-1.wav"));
        assert!(!recording_wav_exists(&dir, "nested/handy-1.wav"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_copies_wav_and_rejects_missing_or_traversal() {
        let recordings = temp_dir("export-src");
        let dest_dir = temp_dir("export-dst");
        write_wav(&recordings.join("handy-2.wav"));
        let destination = dest_dir.join("qingshu-2.wav");
        export_history_wav(&recordings, "handy-2.wav", &destination).unwrap();
        assert_eq!(fs::read(&destination).unwrap(), b"RIFF");

        assert_eq!(
            export_history_wav(&recordings, "handy-missing.wav", &dest_dir.join("out.wav")),
            Err(AUDIO_EXPIRED)
        );
        assert_eq!(
            export_history_wav(&recordings, "../handy-2.wav", &dest_dir.join("escape.wav")),
            Err(INVALID_AUDIO_NAME)
        );
        assert_eq!(
            export_history_wav(&recordings, "handy-2.wav", &recordings.join("copied.wav")),
            Err(INVALID_EXPORT_PATH)
        );
        assert_eq!(
            export_history_wav(&recordings, "handy-2.wav", Path::new("relative.wav")),
            Err(INVALID_EXPORT_PATH)
        );
        let _ = fs::remove_dir_all(&recordings);
        let _ = fs::remove_dir_all(&dest_dir);
    }

    #[test]
    fn retry_route_uses_cloud_batch_only_when_cloud_first_and_gateway_ready() {
        assert_eq!(
            history_retry_route(RecognitionMode::CloudFirst, true),
            HistoryRetryRoute::CloudBatch
        );
        assert_eq!(
            history_retry_route(RecognitionMode::CloudFirst, false),
            HistoryRetryRoute::CloudUnavailable
        );
        assert_eq!(
            history_retry_route(RecognitionMode::LocalOnly, true),
            HistoryRetryRoute::LocalOnly
        );
        assert_eq!(
            history_retry_route(RecognitionMode::LocalOnly, false),
            HistoryRetryRoute::LocalOnly
        );
    }

    #[test]
    fn failed_or_empty_retry_does_not_overwrite_original_text() {
        let original_raw = "original transcript";
        let original_final = "original final";
        let mut raw = original_raw.to_string();
        let mut processed = original_final.to_string();

        let apply = |raw_text: &str, final_text: &str, raw: &mut String, processed: &mut String| {
            if retry_should_overwrite(raw_text) {
                *raw = raw_text.to_string();
                *processed = final_text.to_string();
            }
        };

        apply("", "ignored", &mut raw, &mut processed);
        assert_eq!(raw, original_raw);
        assert_eq!(processed, original_final);

        apply("   ", "ignored", &mut raw, &mut processed);
        assert_eq!(raw, original_raw);
        assert_eq!(processed, original_final);

        apply("new raw", "new final", &mut raw, &mut processed);
        assert_eq!(raw, "new raw");
        assert_eq!(processed, "new final");
    }

    #[test]
    fn retry_cleanup_fallback_reports_kept_raw_text() {
        assert_eq!(retry_cleanup_fallback(true, "cleaned"), (false, None));
        assert_eq!(
            retry_cleanup_fallback(true, "cleanup_timeout"),
            (true, Some("cleanup_timeout".into()))
        );
        assert_eq!(retry_cleanup_fallback(false, "off"), (false, None));
    }
}
