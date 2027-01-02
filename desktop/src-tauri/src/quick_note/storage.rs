//! Open three-file Quick Note directories. Authoritative files live in the
//! user-chosen folder; this module never writes SQLite or lock files there.

use super::status;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use specta::Type;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const SCHEMA_VERSION: u32 = 1;
pub const SOURCE_WAV: &str = "source.wav";
pub const ASR_TXT: &str = "asr.txt";
pub const NOTE_MD: &str = "note.md";
pub const MANIFEST_JSON: &str = "manifest.json";
pub const DEFAULT_DIR_NAME: &str = "Qingshu Notes";
const NOTE_ID_LEN: usize = 20;
static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Credential-free consent captured when recording started or retry was clicked.
#[derive(Debug, Clone, Default, Serialize, Deserialize, Type, PartialEq, Eq)]
pub struct PolicySnapshot {
    #[serde(default)]
    pub asr_cloud_allowed: bool,
    #[serde(default)]
    pub cleanup_mode: String,
    #[serde(default)]
    pub cloud_allowed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_reason: Option<String>,
}

/// Metadata of a `note.md` replacement that has been announced but not committed.
#[derive(Debug, Clone, Default, Serialize, Deserialize, Type, PartialEq, Eq)]
pub struct PendingNote {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub cleaned: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, Type, PartialEq, Eq)]
pub struct QuickNoteManifest {
    pub schema_version: u32,
    pub id: String,
    pub created_at: String,
    pub duration_ms: u64,
    pub status: String,
    pub failed_step: Option<String>,
    pub error: Option<String>,
    pub audio_sha256: Option<String>,
    pub asr_route: Option<String>,
    pub cleanup_route: Option<String>,
    pub title: Option<String>,
    pub note_sha256: Option<String>,
    #[serde(default)]
    pub retry_note_file: Option<String>,
    /// Why capture ended when it was not stopped by the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_end_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<PolicySnapshot>,
    /// `pending|done|skipped|fallback|failed|interrupted|protected`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_note_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_note: Option<PendingNote>,
    /// Automatic retries already spent on an interrupted transcription.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub auto_retries: u32,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct QuickNoteDirectoryInfo {
    pub path: String,
    pub default_path: String,
    pub is_default: bool,
    pub exists: bool,
    pub writable: bool,
    pub looks_like_sync_folder: bool,
    pub problem: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct QuickNoteEntrySummary {
    pub id: String,
    pub folder_path: String,
    pub created_at: String,
    pub duration_ms: u64,
    pub title: Option<String>,
    pub preview: Option<String>,
    pub status: String,
    pub failed_step: Option<String>,
    pub error: Option<String>,
    pub note_edited: bool,
    pub has_audio: bool,
    pub has_asr: bool,
    pub has_note: bool,
    pub capture_end_reason: Option<String>,
    pub display_state: String,
    pub is_active: bool,
    pub retry_kind: Option<String>,
    pub cleanup_status: Option<String>,
    pub cleanup_reason: Option<String>,
    pub asr_route: Option<String>,
    pub cleanup_route: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct QuickNoteEntryDetail {
    pub summary: QuickNoteEntrySummary,
    pub note_markdown: Option<String>,
    pub asr_text: Option<String>,
    pub audio_path: Option<String>,
    pub retry_note_files: Vec<String>,
    /// Why a cleanup-only retry cannot run under the current settings.
    pub retry_blocked_reason: Option<String>,
}

pub fn default_directory(home: &Path) -> PathBuf {
    home.join(DEFAULT_DIR_NAME)
}

pub fn resolve_directory(configured: Option<&str>, home: &Path) -> PathBuf {
    match configured.map(str::trim).filter(|value| !value.is_empty()) {
        Some(path) => PathBuf::from(path),
        None => default_directory(home),
    }
}

pub fn looks_like_sync_folder(path: &Path) -> bool {
    let lowered = path.to_string_lossy().to_ascii_lowercase();
    [
        "nutstore",
        "jianguoyun",
        "坚果云",
        "onedrive",
        "dropbox",
        "icloud",
        "google drive",
        "googledrive",
        "nextcloud",
        "syncthing",
        "my drive",
        "我的云端硬盘",
        "baidunetdisk",
        "baidusyncdisk",
        "百度网盘",
        "owncloud",
        "seafile",
        "pcloud",
        "resilio",
        "cloudstorage",
        "mobile documents",
        "box sync",
        "megasync",
    ]
    .iter()
    .any(|needle| lowered.contains(needle))
}

pub fn directory_info(configured: Option<&str>, home: &Path) -> QuickNoteDirectoryInfo {
    let default_path = default_directory(home);
    let path = resolve_directory(configured, home);
    let is_default = path == default_path;
    let exists = path.is_dir();
    let writable = if exists {
        probe_writable(&path)
    } else {
        path.parent().is_some_and(probe_writable)
    };
    QuickNoteDirectoryInfo {
        path: path.to_string_lossy().into_owned(),
        default_path: default_path.to_string_lossy().into_owned(),
        is_default,
        exists,
        writable,
        looks_like_sync_folder: looks_like_sync_folder(&path),
        problem: None,
    }
}

pub fn validate_directory_choice(path: &str, home: &Path) -> Result<Option<String>, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let candidate = PathBuf::from(trimmed);
    if !candidate.is_absolute() {
        return Err("quick_note_directory_not_absolute".into());
    }
    if candidate
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err("quick_note_directory_invalid".into());
    }
    if candidate == default_directory(home) {
        return Ok(None);
    }
    Ok(Some(trimmed.to_string()))
}

pub fn new_note_id(now: chrono::DateTime<chrono::Local>) -> String {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(seq);
    let mix = nanos ^ seq.wrapping_mul(0x9E37_79B9);
    format!(
        "{}-{:04x}",
        now.format("%Y%m%d-%H%M%S"),
        (mix & 0xffff) as u16
    )
}

pub fn note_folder(root: &Path, created: chrono::DateTime<chrono::Local>, id: &str) -> PathBuf {
    root.join(created.format("%Y").to_string())
        .join(created.format("%m").to_string())
        .join(id)
}

pub fn is_note_id(id: &str) -> bool {
    if id.len() != NOTE_ID_LEN {
        return false;
    }
    let bytes = id.as_bytes();
    bytes[0..8].iter().all(u8::is_ascii_digit)
        && bytes[8] == b'-'
        && bytes[9..15].iter().all(u8::is_ascii_digit)
        && bytes[15] == b'-'
        && bytes[16..20].iter().all(u8::is_ascii_hexdigit)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Replace `path` inside an existing folder. The folder is never recreated,
/// so a late write cannot resurrect a deleted entry.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = write_temp(path, bytes)?;
    finish_temp(&tmp, commit_replace(&tmp, path))
}

fn finish_temp(tmp: &Path, result: Result<(), String>) -> Result<(), String> {
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

fn write_temp(path: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
    let parent = path
        .parent()
        .ok_or_else(|| "quick_note_path_invalid".to_string())?;
    refuse_link(parent)?;
    if !parent.is_dir() {
        return Err("quick_note_folder_missing".into());
    }
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(
        ".{}.{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("file"),
        std::process::id(),
        seq
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| format!("quick_note_tmp_failed:{e}"))?;
    let written = file
        .write_all(bytes)
        .map_err(|e| format!("quick_note_write_failed:{e}"))
        .and_then(|_| {
            file.sync_all()
                .map_err(|e| format!("quick_note_sync_failed:{e}"))
        });
    drop(file);
    finish_temp(&tmp, written)?;
    Ok(tmp)
}

/// Install a new file without replacing one that appeared meanwhile.
/// Returns `false` when `path` already exists.
fn install_new(tmp: &Path, path: &Path) -> Result<bool, String> {
    match fs::hard_link(tmp, path) {
        Ok(()) => {
            let _ = fs::remove_file(tmp);
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let _ = fs::remove_file(tmp);
            Ok(false)
        }
        Err(_) => {
            // Volumes without hard links (exFAT, some shares).
            if fs::symlink_metadata(path).is_ok() {
                let _ = fs::remove_file(tmp);
                return Ok(false);
            }
            finish_temp(tmp, commit_replace(tmp, path)).map(|_| true)
        }
    }
}

pub fn write_wav(path: &Path, samples: &[f32]) -> Result<String, String> {
    if path.exists() {
        return Err("quick_note_wav_exists".into());
    }
    let bytes = crate::cloud_gateway::encode_wav_16k_mono_in_memory(samples)
        .map_err(|reason| reason.to_string())?;
    atomic_write(path, &bytes)?;
    Ok(sha256_hex(&bytes))
}

pub fn write_manifest(folder: &Path, manifest: &QuickNoteManifest) -> Result<(), String> {
    let json = serde_json::to_vec_pretty(manifest).map_err(|e| e.to_string())?;
    atomic_write(&folder.join(MANIFEST_JSON), &json)
}

pub fn read_manifest(folder: &Path) -> Result<QuickNoteManifest, String> {
    let bytes = fs::read(folder.join(MANIFEST_JSON)).map_err(|e| e.to_string())?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

pub fn read_optional_text(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok()
}

/// Non-empty transcript, `None` when absent or blank. Read errors propagate
/// so an unreadable transcript is never treated as missing.
pub fn read_asr(folder: &Path) -> Result<Option<String>, String> {
    match fs::read_to_string(folder.join(ASR_TXT)) {
        Ok(text) if text.trim().is_empty() => Ok(None),
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err("asr_unreadable".into()),
    }
}

pub fn write_asr_if_absent(folder: &Path, text: &str) -> Result<bool, String> {
    if read_asr(folder)?.is_some() {
        return Ok(false);
    }
    atomic_write(&folder.join(ASR_TXT), text.as_bytes())?;
    Ok(true)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoteOwnership {
    /// Nothing was ever written; creating `note.md` is safe.
    Absent,
    /// The bytes on disk are exactly what this app wrote.
    Owned(String),
    /// Anything else belongs to the user.
    Protected(&'static str),
}

pub fn note_ownership(folder: &Path, manifest: &QuickNoteManifest) -> NoteOwnership {
    let path = folder.join(NOTE_MD);
    if is_link_path(&path) {
        return NoteOwnership::Protected("note_unreadable");
    }
    match fs::read(&path) {
        Ok(bytes) => ownership_of(&bytes, manifest),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if manifest.note_sha256.is_some() {
                NoteOwnership::Protected("note_missing")
            } else {
                NoteOwnership::Absent
            }
        }
        Err(_) => NoteOwnership::Protected("note_unreadable"),
    }
}

fn ownership_of(bytes: &[u8], manifest: &QuickNoteManifest) -> NoteOwnership {
    let hash = sha256_hex(bytes);
    let known = [&manifest.note_sha256, &manifest.pending_note_sha256];
    if known.iter().any(|k| k.as_deref() == Some(hash.as_str())) {
        NoteOwnership::Owned(hash)
    } else if known.iter().all(|k| k.is_none()) {
        NoteOwnership::Protected("note_unverified")
    } else {
        NoteOwnership::Protected("note_edited")
    }
}

fn apply_commit(manifest: &mut QuickNoteManifest, hash: String, pending: PendingNote) {
    manifest.note_sha256 = Some(hash);
    manifest.pending_note_sha256 = None;
    manifest.pending_note = None;
    if pending.title.is_some() {
        manifest.title = pending.title;
    }
    if pending.cleaned {
        manifest.status = "complete".into();
        manifest.failed_step = None;
        manifest.error = None;
        manifest.cleanup_route = Some("cloud".into());
        manifest.cleanup_status = Some("done".into());
        manifest.cleanup_reason = None;
        manifest.retry_note_file = None;
    } else {
        manifest.cleanup_route = Some("plain".into());
    }
}

/// Settle an interrupted replacement in memory. Returns whether a cleaned
/// note had already reached disk.
pub fn reconcile_pending(folder: &Path, manifest: &mut QuickNoteManifest) -> bool {
    let Some(expected) = manifest.pending_note_sha256.clone() else {
        manifest.pending_note = None;
        return false;
    };
    let pending = manifest.pending_note.take().unwrap_or_default();
    manifest.pending_note_sha256 = None;
    match fs::read(folder.join(NOTE_MD)) {
        Ok(bytes) if sha256_hex(&bytes) == expected => {
            let cleaned = pending.cleaned;
            apply_commit(manifest, expected, pending);
            cleaned
        }
        Ok(_) => {
            // Keep a baseline so later checks still report an edit.
            if manifest.note_sha256.is_none() {
                manifest.note_sha256 = Some(expected);
            }
            false
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(_) => {
            manifest.pending_note_sha256 = Some(expected);
            manifest.pending_note = Some(pending);
            false
        }
    }
}

/// Three-step commit: announce the hash, replace `note.md`, commit metadata.
/// `Ok(Err(reason))` means the file is the user's and was left untouched.
pub fn commit_note(
    folder: &Path,
    manifest: &mut QuickNoteManifest,
    markdown: &str,
    pending: PendingNote,
) -> Result<Result<(), &'static str>, String> {
    reconcile_pending(folder, manifest);
    let path = folder.join(NOTE_MD);
    let hash = sha256_hex(markdown.as_bytes());
    let before = note_ownership(folder, manifest);
    match &before {
        NoteOwnership::Protected(reason) => return Ok(Err(reason)),
        NoteOwnership::Owned(current) if *current == hash => {
            apply_commit(manifest, hash, pending);
            return write_manifest(folder, manifest).map(Ok);
        }
        _ => {}
    }
    manifest.pending_note_sha256 = Some(hash.clone());
    manifest.pending_note = Some(pending.clone());
    write_manifest(folder, manifest)?;

    let tmp = write_temp(&path, markdown.as_bytes())?;
    let now = note_ownership(folder, manifest);
    let conflict = if now != before {
        let _ = fs::remove_file(&tmp);
        Some(match now {
            NoteOwnership::Protected(reason) => reason,
            _ => "note_edited",
        })
    } else if before == NoteOwnership::Absent {
        (!install_new(&tmp, &path)?).then_some("note_unverified")
    } else {
        finish_temp(&tmp, commit_replace(&tmp, &path))?;
        None
    };
    if let Some(reason) = conflict {
        manifest.pending_note_sha256 = None;
        manifest.pending_note = None;
        return Ok(Err(reason));
    }
    apply_commit(manifest, hash, pending);
    write_manifest(folder, manifest).map(Ok)
}

/// Save a numbered reference draft beside a protected `note.md`.
pub fn write_reference_note(folder: &Path, markdown: &str) -> Result<String, String> {
    let mut next = reference_files(folder)
        .iter()
        .filter_map(|name| {
            name.strip_prefix("note.retry-")?
                .strip_suffix(".md")?
                .parse::<u32>()
                .ok()
        })
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    for _ in 0..100 {
        let name = format!("note.retry-{next}.md");
        let path = folder.join(&name);
        let tmp = write_temp(&path, markdown.as_bytes())?;
        if install_new(&tmp, &path)? {
            return Ok(name);
        }
        next = next.saturating_add(1);
    }
    Err("quick_note_reference_failed".into())
}

fn reference_files(folder: &Path) -> Vec<String> {
    let mut files: Vec<String> = safe_files(folder)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .filter(|name| name.starts_with("note.retry-") && name.ends_with(".md"))
                .map(str::to_string)
        })
        .collect();
    files.sort_by_key(|name| (name.len(), name.clone()));
    files
}

/// Put back files stranded by the former two-step Windows replacement.
pub fn restore_backups(folder: &Path) -> Result<(), String> {
    for name in [MANIFEST_JSON, ASR_TXT, NOTE_MD, SOURCE_WAV] {
        let target = folder.join(name);
        let backup = target.with_extension("bak-replace");
        if fs::symlink_metadata(&target).is_err() && backup.is_file() && !is_link_path(&backup) {
            fs::rename(&backup, &target).map_err(|e| format!("quick_note_restore_failed:{e}"))?;
        }
    }
    Ok(())
}

pub fn created_at_from_id(id: &str) -> Option<String> {
    use chrono::TimeZone;
    if !is_note_id(id) {
        return None;
    }
    let naive = chrono::NaiveDateTime::parse_from_str(&id[..15], "%Y%m%d-%H%M%S").ok()?;
    chrono::Local
        .from_local_datetime(&naive)
        .earliest()
        .map(|time| time.to_rfc3339())
}

/// Duration of a complete 16 kHz mono PCM16 recording.
fn complete_wav_duration(bytes: &[u8]) -> Option<u64> {
    let reader = hound::WavReader::new(std::io::Cursor::new(bytes)).ok()?;
    let spec = reader.spec();
    if spec.channels != 1 || spec.sample_rate != 16_000 || spec.bits_per_sample != 16 {
        return None;
    }
    let declared = reader.len() as usize;
    if declared == 0 || bytes.len() < declared * 2 {
        return None;
    }
    let actual = reader.into_samples::<i16>().filter(Result::is_ok).count();
    (actual == declared).then_some((declared as u64) * 1000 / 16_000)
}

/// Rebuild a missing or corrupt manifest from a complete recording. No note
/// baseline is invented, so an existing `note.md` stays protected.
pub fn rebuild_manifest(folder: &Path) -> Result<QuickNoteManifest, String> {
    let id = folder
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|id| is_note_id(id))
        .ok_or("quick_note_id_invalid")?;
    let bytes = fs::read(folder.join(SOURCE_WAV)).map_err(|_| "audio_missing")?;
    let duration_ms = complete_wav_duration(&bytes).ok_or("audio_unreadable")?;
    let manifest_path = folder.join(MANIFEST_JSON);
    if manifest_path.is_file() {
        let kept = folder.join("manifest.corrupt.json");
        if !kept.exists() {
            let _ = fs::copy(&manifest_path, kept);
        }
    }
    Ok(QuickNoteManifest {
        schema_version: SCHEMA_VERSION,
        id: id.into(),
        created_at: created_at_from_id(id).unwrap_or_default(),
        duration_ms,
        status: "saved".into(),
        audio_sha256: Some(sha256_hex(&bytes)),
        ..Default::default()
    })
}

/// An indexed folder must still be a real note directory.
pub fn is_safe_note_folder(folder: &Path, id: &str) -> bool {
    folder.is_absolute()
        && is_note_id(id)
        && folder.file_name().and_then(|n| n.to_str()) == Some(id)
        && folder.is_dir()
        && refuse_link_chain(folder).is_ok()
}

#[cfg(test)]
pub fn list_entries(root: &Path) -> Result<Vec<QuickNoteEntrySummary>, String> {
    list_entries_with(root, &|_| false)
}

pub fn list_entries_with(
    root: &Path,
    is_active: &dyn Fn(&Path) -> bool,
) -> Result<Vec<QuickNoteEntrySummary>, String> {
    if !root.exists() {
        return Ok(Vec::new());
    }
    refuse_escaping_root(root)?;
    let mut entries = Vec::new();
    for year in safe_children(root)? {
        if !is_year_dir(&year) {
            continue;
        }
        for month in safe_children(&year)? {
            if !is_month_dir(&month) {
                continue;
            }
            for folder in safe_children(&month)? {
                let Some(name) = folder.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if !is_note_id(name) {
                    continue;
                }
                if let Ok(summary) = summarize_folder(root, &folder, is_active) {
                    entries.push(summary);
                }
            }
        }
    }
    entries.sort_by(|a, b| b.created_at.cmp(&a.created_at).then(b.id.cmp(&a.id)));
    Ok(entries)
}

pub fn find_note_folder(root: &Path, note_id: &str) -> Result<PathBuf, String> {
    if !is_note_id(note_id) {
        return Err("quick_note_id_invalid".into());
    }
    refuse_escaping_root(root)?;
    for year in safe_children(root)? {
        if !is_year_dir(&year) {
            continue;
        }
        for month in safe_children(&year)? {
            if !is_month_dir(&month) {
                continue;
            }
            let candidate = month.join(note_id);
            if candidate.is_dir() {
                ensure_inside_root(root, &candidate)?;
                return Ok(candidate);
            }
        }
    }
    Err("quick_note_not_found".into())
}

pub fn entry_detail(
    root: &Path,
    note_id: &str,
    is_active: &dyn Fn(&Path) -> bool,
) -> Result<QuickNoteEntryDetail, String> {
    let folder = find_note_folder(root, note_id)?;
    let summary = summarize_folder(root, &folder, is_active)?;
    Ok(QuickNoteEntryDetail {
        note_markdown: fs::read(folder.join(NOTE_MD))
            .ok()
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned()),
        asr_text: read_optional_text(&folder.join(ASR_TXT)),
        audio_path: folder
            .join(SOURCE_WAV)
            .exists()
            .then(|| folder.join(SOURCE_WAV).to_string_lossy().into_owned()),
        retry_note_files: reference_files(&folder),
        retry_blocked_reason: None,
        summary,
    })
}

pub fn delete_entry(root: &Path, note_id: &str) -> Result<(), String> {
    let folder = find_note_folder(root, note_id)?;
    ensure_inside_root(root, &folder)?;
    fs::remove_dir_all(&folder).map_err(|e| format!("quick_note_delete_failed:{e}"))
}

pub fn save_recovery_wav(
    app_data: &Path,
    note_id: &str,
    samples: &[f32],
) -> Result<PathBuf, String> {
    let folder = app_data.join("quick-note-recovery").join(note_id);
    fs::create_dir_all(&folder).map_err(|e| format!("quick_note_recovery_mkdir:{e}"))?;
    let path = folder.join(SOURCE_WAV);
    write_wav(&path, samples)?;
    Ok(path)
}

pub fn summarize_detached(folder: &Path, active: bool) -> QuickNoteEntrySummary {
    summarize(folder, active)
}

fn summarize_folder(
    root: &Path,
    folder: &Path,
    is_active: &dyn Fn(&Path) -> bool,
) -> Result<QuickNoteEntrySummary, String> {
    ensure_inside_root(root, folder)?;
    // Sample activity first: a job finishing in between then reads as active
    // with final files, and its closing event triggers another refresh.
    let active = is_active(folder);
    Ok(summarize(folder, active))
}

fn summarize(folder: &Path, active: bool) -> QuickNoteEntrySummary {
    let id = folder
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string();
    let stored = read_manifest(folder).ok().or_else(|| {
        let backup = folder.join(MANIFEST_JSON).with_extension("bak-replace");
        serde_json::from_slice(&fs::read(backup).ok()?).ok()
    });
    let has_manifest = stored.is_some();
    let mut manifest = stored.unwrap_or_else(|| QuickNoteManifest {
        schema_version: SCHEMA_VERSION,
        created_at: created_at_from_id(&id).unwrap_or_default(),
        id: id.clone(),
        status: "saved".into(),
        ..Default::default()
    });
    if !active && manifest.pending_note_sha256.is_some() {
        reconcile_pending(folder, &mut manifest);
    }
    let note_path = folder.join(NOTE_MD);
    let note_bytes = fs::read(&note_path).ok();
    let has_note = note_bytes.is_some() || fs::symlink_metadata(&note_path).is_ok();
    let note_edited = match &note_bytes {
        Some(bytes) => matches!(ownership_of(bytes, &manifest), NoteOwnership::Protected(_)),
        None => has_note || manifest.note_sha256.is_some(),
    };
    let note_text = note_bytes.map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
    let asr = read_asr(folder);
    let has_asr = matches!(asr, Ok(Some(_)));
    let has_audio = folder.join(SOURCE_WAV).is_file();
    let view = status::derive(
        &manifest,
        &status::Facts {
            active,
            has_manifest,
            has_audio,
            has_asr,
            asr_unreadable: asr.is_err(),
            has_note,
            note_mode: note_text.as_deref().and_then(frontmatter_mode),
        },
    );
    let preview = note_text
        .map(|text| preview_line(&text))
        .filter(|line| !line.is_empty())
        .or_else(|| asr.ok().flatten().map(|text| preview_line(&text)));
    QuickNoteEntrySummary {
        id,
        folder_path: folder.to_string_lossy().into_owned(),
        created_at: manifest.created_at,
        duration_ms: manifest.duration_ms,
        title: manifest.title,
        preview,
        status: manifest.status,
        failed_step: manifest.failed_step,
        error: view.error,
        note_edited,
        has_audio,
        has_asr,
        has_note,
        capture_end_reason: manifest.capture_end_reason,
        display_state: view.display_state.into(),
        is_active: active,
        retry_kind: view.retry_kind.map(str::to_string),
        cleanup_status: view.cleanup_status,
        cleanup_reason: view.cleanup_reason,
        asr_route: manifest.asr_route,
        cleanup_route: manifest.cleanup_route,
    }
}

fn split_frontmatter(text: &str) -> (&str, &str) {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if let Some(rest) = text.strip_prefix("---") {
        if let Some(end) = rest.find("\n---") {
            return (&rest[..end], &rest[end + 4..]);
        }
    }
    ("", text)
}

fn frontmatter_mode(text: &str) -> Option<String> {
    split_frontmatter(text).0.lines().find_map(|line| {
        line.strip_prefix("cleanup_mode:")
            .map(|mode| mode.trim().to_string())
    })
}

fn preview_line(text: &str) -> String {
    split_frontmatter(text)
        .1
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("---") && !line.starts_with('#'))
        .unwrap_or("")
        .chars()
        .take(80)
        .collect()
}

fn safe_children(dir: &Path) -> Result<Vec<PathBuf>, String> {
    refuse_link(dir)?;
    let mut out = Vec::new();
    let entries = fs::read_dir(dir).map_err(|e| e.to_string())?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if should_ignore_name(name) {
            continue;
        }
        if is_link_path(&path) {
            continue;
        }
        if path.is_dir() {
            out.push(path);
        }
    }
    Ok(out)
}

fn safe_files(dir: &Path) -> Result<Vec<PathBuf>, String> {
    refuse_link(dir)?;
    let mut out = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())?.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if should_ignore_name(name) || is_link_path(&path) {
            continue;
        }
        if path.is_file() {
            out.push(path);
        }
    }
    Ok(out)
}

pub fn should_ignore_name(name: &str) -> bool {
    let lowered = name.to_ascii_lowercase();
    name.starts_with('.')
        || lowered.contains("conflict")
        || lowered.ends_with(".tmp")
        || lowered.ends_with(".temp")
}

fn is_year_dir(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| name.len() == 4 && name.bytes().all(|b| b.is_ascii_digit()))
}

fn is_month_dir(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| name.len() == 2 && name.bytes().all(|b| b.is_ascii_digit()))
}

pub(super) fn probe_writable(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let probe = dir.join(format!(".qingshu-write-probe-{}.tmp", std::process::id()));
    match OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(_) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

pub(super) fn check_root_links(root: &Path) -> Result<(), String> {
    refuse_link_chain(root).map_err(|_| "quick_note_directory_link".to_string())
}

fn refuse_escaping_root(root: &Path) -> Result<(), String> {
    if is_link_path(root) {
        return Err("quick_note_root_is_link".into());
    }
    Ok(())
}

fn ensure_inside_root(root: &Path, path: &Path) -> Result<(), String> {
    refuse_link_chain(path)?;
    let root_canon = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let path_canon = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !path_canon.starts_with(&root_canon) {
        return Err("quick_note_path_escape".into());
    }
    Ok(())
}

fn refuse_link_chain(path: &Path) -> Result<(), String> {
    for ancestor in path.ancestors() {
        if ancestor.as_os_str().is_empty() {
            break;
        }
        if is_link_path(ancestor) {
            return Err("quick_note_symlink_refused".into());
        }
    }
    Ok(())
}

fn refuse_link(path: &Path) -> Result<(), String> {
    if is_link_path(path) {
        Err("quick_note_symlink_refused".into())
    } else {
        Ok(())
    }
}

fn is_link_path(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|meta| is_link_meta(&meta))
        .unwrap_or(false)
}

fn is_link_meta(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

fn commit_replace(tmp: &Path, target: &Path) -> Result<(), String> {
    let mut last = String::new();
    for attempt in 0..4 {
        match replace_once(tmp, target) {
            Ok(()) => return Ok(()),
            Err(error) => {
                last = error;
                if attempt < 3 {
                    std::thread::sleep(Duration::from_millis(10 << attempt));
                }
            }
        }
    }
    Err(last)
}

/// `fs::rename` replaces an existing target in one step on every platform,
/// so the target never disappears between two renames.
fn replace_once(tmp: &Path, target: &Path) -> Result<(), String> {
    fs::rename(tmp, target).map_err(|e| format!("quick_note_rename_failed:{e}"))?;
    #[cfg(not(windows))]
    if let Some(parent) = target.parent() {
        let _ = fs::File::open(parent).and_then(|dir| dir.sync_all());
    }
    Ok(())
}

pub fn read_wav_samples(path: &Path) -> Result<Vec<f32>, String> {
    crate::audio_toolkit::audio::read_wav_samples(path).map_err(|e| e.to_string())
}
