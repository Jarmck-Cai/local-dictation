//! Open three-file Quick Note directories. Authoritative files live in the
//! user-chosen folder; this module never writes SQLite or lock files there.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use specta::Type;
use std::fs::{self, File, OpenOptions};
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

#[derive(Debug, Clone, Serialize, Deserialize, Type, PartialEq, Eq)]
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
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct QuickNoteEntryDetail {
    pub summary: QuickNoteEntrySummary,
    pub note_markdown: Option<String>,
    pub asr_text: Option<String>,
    pub audio_path: Option<String>,
    pub retry_note_files: Vec<String>,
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

pub fn sha256_file(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|e| format!("quick_note_read_failed:{e}"))?;
    Ok(sha256_hex(&bytes))
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "quick_note_path_invalid".to_string())?;
    fs::create_dir_all(parent).map_err(|e| format!("quick_note_mkdir_failed:{e}"))?;
    refuse_link(parent)?;
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(
        ".{}.{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("file"),
        std::process::id(),
        seq
    ));
    {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|e| format!("quick_note_tmp_failed:{e}"))?;
        file.write_all(bytes)
            .map_err(|e| format!("quick_note_write_failed:{e}"))?;
        file.sync_all()
            .map_err(|e| format!("quick_note_sync_failed:{e}"))?;
    }
    match commit_replace(&tmp, path) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = fs::remove_file(&tmp);
            Err(error)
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

pub fn write_asr_if_absent(folder: &Path, text: &str) -> Result<bool, String> {
    let path = folder.join(ASR_TXT);
    if path.exists() {
        let existing = fs::read_to_string(&path).unwrap_or_default();
        if !existing.trim().is_empty() {
            return Ok(false);
        }
    }
    atomic_write(&path, text.as_bytes())?;
    Ok(true)
}

pub fn write_note_protecting_edits(
    folder: &Path,
    manifest: &QuickNoteManifest,
    markdown: &str,
    now: chrono::DateTime<chrono::Local>,
) -> Result<(String, Option<String>), String> {
    let note_path = folder.join(NOTE_MD);
    if note_path.exists() {
        let current = fs::read(&note_path).map_err(|e| e.to_string())?;
        let current_hash = sha256_hex(&current);
        if manifest
            .note_sha256
            .as_deref()
            .is_some_and(|expected| expected != current_hash)
        {
            let retry_name = format!("note.retry-{}.md", now.format("%Y%m%d-%H%M%S"));
            atomic_write(&folder.join(&retry_name), markdown.as_bytes())?;
            return Ok((current_hash, Some(retry_name)));
        }
    }
    atomic_write(&note_path, markdown.as_bytes())?;
    Ok((sha256_hex(markdown.as_bytes()), None))
}

pub fn list_entries(root: &Path) -> Result<Vec<QuickNoteEntrySummary>, String> {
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
                if let Ok(summary) = summarize_folder(root, &folder) {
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

pub fn entry_detail(root: &Path, note_id: &str) -> Result<QuickNoteEntryDetail, String> {
    let folder = find_note_folder(root, note_id)?;
    let summary = summarize_folder(root, &folder)?;
    let retry_note_files = safe_files(&folder)?
        .into_iter()
        .filter_map(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .filter(|name| name.starts_with("note.retry-") && name.ends_with(".md"))
                .map(str::to_string)
        })
        .collect();
    Ok(QuickNoteEntryDetail {
        note_markdown: read_optional_text(&folder.join(NOTE_MD)),
        asr_text: read_optional_text(&folder.join(ASR_TXT)),
        audio_path: folder
            .join(SOURCE_WAV)
            .exists()
            .then(|| folder.join(SOURCE_WAV).to_string_lossy().into_owned()),
        retry_note_files,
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

fn summarize_folder(root: &Path, folder: &Path) -> Result<QuickNoteEntrySummary, String> {
    ensure_inside_root(root, folder)?;
    let manifest = read_manifest(folder).unwrap_or(QuickNoteManifest {
        schema_version: SCHEMA_VERSION,
        id: folder
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string(),
        created_at: String::new(),
        duration_ms: 0,
        status: "saved".into(),
        failed_step: None,
        error: None,
        audio_sha256: None,
        asr_route: None,
        cleanup_route: None,
        title: None,
        note_sha256: None,
        retry_note_file: None,
        capture_end_reason: None,
    });
    let note_path = folder.join(NOTE_MD);
    let note_edited = match (&manifest.note_sha256, note_path.exists()) {
        (Some(expected), true) => sha256_file(&note_path)
            .map(|actual| actual != *expected)
            .unwrap_or(true),
        _ => false,
    };
    let preview = read_optional_text(&note_path)
        .or_else(|| read_optional_text(&folder.join(ASR_TXT)))
        .map(|text| preview_line(&text));
    Ok(QuickNoteEntrySummary {
        id: manifest.id,
        folder_path: folder.to_string_lossy().into_owned(),
        created_at: manifest.created_at,
        duration_ms: manifest.duration_ms,
        title: manifest.title,
        preview,
        status: manifest.status,
        failed_step: manifest.failed_step,
        error: manifest.error,
        note_edited,
        has_audio: folder.join(SOURCE_WAV).is_file(),
        has_asr: folder.join(ASR_TXT).is_file(),
        has_note: note_path.is_file(),
        capture_end_reason: manifest.capture_end_reason,
    })
}

fn preview_line(text: &str) -> String {
    text.lines()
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

fn replace_once(tmp: &Path, target: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        if target.exists() {
            let backup = target.with_extension("bak-replace");
            let _ = fs::remove_file(&backup);
            fs::rename(target, &backup).map_err(|e| format!("quick_note_replace_failed:{e}"))?;
            match fs::rename(tmp, target) {
                Ok(()) => {
                    let _ = fs::remove_file(&backup);
                    Ok(())
                }
                Err(error) => {
                    let _ = fs::rename(&backup, target);
                    Err(format!("quick_note_replace_failed:{error}"))
                }
            }
        } else {
            fs::rename(tmp, target).map_err(|e| format!("quick_note_rename_failed:{e}"))
        }
    }
    #[cfg(not(windows))]
    {
        fs::rename(tmp, target).map_err(|e| format!("quick_note_rename_failed:{e}"))?;
        if let Some(parent) = target.parent() {
            let _ = File::open(parent).and_then(|dir| dir.sync_all());
        }
        Ok(())
    }
}

pub fn read_wav_samples(path: &Path) -> Result<Vec<f32>, String> {
    crate::audio_toolkit::audio::read_wav_samples(path).map_err(|e| e.to_string())
}
