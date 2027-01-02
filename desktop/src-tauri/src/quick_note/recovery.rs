//! Device-local index of unfinished work and the startup reconciliation that
//! decides which of those jobs may continue without the user.

use super::pipeline;
use super::storage::{self, PolicySnapshot, QuickNoteManifest};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const INDEX_FILE: &str = "quick-note-pending.json";
pub const MAX_ASR_AUTO_RETRIES: u32 = 1;
pub const MAX_AUTO_RECOVERIES: u32 = 2;
pub const MAX_RESUMED_PER_START: usize = 3;
pub const MAX_AGE_SECS: i64 = 24 * 60 * 60;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingEntry {
    pub id: String,
    pub folder: PathBuf,
    #[serde(default)]
    pub stage: String,
    #[serde(default)]
    pub queued_at: i64,
    #[serde(default)]
    pub auto_recoveries: u32,
    #[serde(default)]
    pub asr_auto_retries: u32,
    /// A cleanup the user asked for is never replayed after a restart.
    #[serde(default)]
    pub manual_cleanup: bool,
    #[serde(default)]
    pub policy: Option<PolicySnapshot>,
    #[serde(default)]
    pub capture_end_reason: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct IndexFile {
    #[serde(default)]
    entries: Vec<PendingEntry>,
}

pub struct PendingIndex {
    path: Option<PathBuf>,
    entries: Mutex<Vec<PendingEntry>>,
}

impl PendingIndex {
    pub fn load(app_data: Option<&Path>) -> Self {
        let path = app_data.map(|dir| dir.join(INDEX_FILE));
        let entries = path
            .as_ref()
            .and_then(|path| fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice::<IndexFile>(&bytes).ok())
            .map(|file| file.entries)
            .unwrap_or_default();
        Self {
            path,
            entries: Mutex::new(entries),
        }
    }

    pub fn entries(&self) -> Vec<PendingEntry> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn update(&self, change: impl FnOnce(&mut Vec<PendingEntry>)) -> Result<(), String> {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        change(&mut entries);
        let Some(path) = &self.path else {
            return Err("quick_note_index_unavailable".into());
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("quick_note_index_failed:{e}"))?;
        }
        let bytes = serde_json::to_vec_pretty(&IndexFile {
            entries: entries.clone(),
        })
        .map_err(|e| e.to_string())?;
        storage::atomic_write(path, &bytes)
    }

    pub fn insert(&self, entry: PendingEntry) -> Result<(), String> {
        self.update(|entries| {
            entries.retain(|existing| existing.folder != entry.folder);
            entries.push(entry);
        })
    }

    pub fn modify(
        &self,
        folder: &Path,
        change: impl FnOnce(&mut PendingEntry),
    ) -> Result<(), String> {
        self.update(|entries| {
            if let Some(entry) = entries.iter_mut().find(|e| e.folder == folder) {
                change(entry);
            }
        })
    }

    pub fn remove(&self, folder: &Path) {
        if !self.entries().iter().any(|e| e.folder == folder) {
            return;
        }
        if let Err(error) = self.update(|entries| entries.retain(|e| e.folder != folder)) {
            log::warn!("Quick note index update failed: {error}");
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Resume,
    Settled,
    /// The containing root is unreachable; try again on a later start.
    Unavailable,
}

/// Reconcile one indexed job. `resumed` counts jobs already resumed in this
/// start. Returns `true` when the caller should queue the job.
pub fn recover_entry(
    index: &PendingIndex,
    entry: &PendingEntry,
    now: i64,
    resumed: &mut usize,
) -> bool {
    let budget = *resumed < MAX_RESUMED_PER_START;
    match reconcile(index, entry, now, budget) {
        Ok(Decision::Resume) => {
            *resumed += 1;
            return true;
        }
        Ok(Decision::Unavailable) => {}
        Ok(Decision::Settled) => index.remove(&entry.folder),
        Err(error) => {
            log::warn!("Quick note {} recovery failed: {error}", entry.id);
            index.remove(&entry.folder);
        }
    }
    false
}

fn reconcile(
    index: &PendingIndex,
    entry: &PendingEntry,
    now: i64,
    budget: bool,
) -> Result<Decision, String> {
    let folder = entry.folder.as_path();
    let expired = now.saturating_sub(entry.queued_at) > MAX_AGE_SECS;
    if !storage::is_safe_note_folder(folder, &entry.id) {
        // folder = root/YYYY/MM/id
        let root_missing = folder.ancestors().nth(3).is_some_and(|root| !root.is_dir());
        return Ok(if root_missing && !expired {
            Decision::Unavailable
        } else {
            Decision::Settled
        });
    }
    storage::restore_backups(folder)?;
    let mut manifest = match storage::read_manifest(folder) {
        Ok(manifest) => manifest,
        Err(_) => {
            let mut rebuilt = storage::rebuild_manifest(folder)?;
            rebuilt.policy = entry.policy.clone();
            rebuilt.capture_end_reason = entry.capture_end_reason.clone();
            // An interrupted transcription keeps its retry accounting.
            if matches!(entry.stage.as_str(), "transcribing" | "noting") {
                rebuilt.status = entry.stage.clone();
            }
            storage::write_manifest(folder, &rebuilt)?;
            rebuilt
        }
    };
    let had_pending = manifest.pending_note_sha256.is_some();
    let committed = storage::reconcile_pending(folder, &mut manifest);
    if committed || had_pending {
        storage::write_manifest(folder, &manifest)?;
    }
    let asr = storage::read_asr(folder)?;
    let status = manifest.status.clone();

    if committed || status == "failed" || status == "complete" {
        return Ok(Decision::Settled);
    }

    let within_limits = budget && !expired && entry.auto_recoveries < MAX_AUTO_RECOVERIES;
    let limit_reason = "recovery_limit";

    if let Some(asr) = asr {
        if status == "noting" || entry.manual_cleanup {
            return interrupt_cleanup(folder, &mut manifest, &asr, "interrupted");
        }
        if !within_limits {
            return interrupt_cleanup(folder, &mut manifest, &asr, limit_reason);
        }
        manifest.status = "transcribed".into();
        storage::write_manifest(folder, &manifest)?;
        index.modify(folder, |e| {
            e.auto_recoveries += 1;
            e.stage = "transcribed".into();
        })?;
        return Ok(Decision::Resume);
    }

    let mid_transcription = match status.as_str() {
        "saved" => false,
        "transcribing" => true,
        _ => {
            pipeline::mark_failed(folder, &mut manifest, "empty_transcript")?;
            return Ok(Decision::Settled);
        }
    };
    let retries = entry.asr_auto_retries.max(manifest.auto_retries);
    if mid_transcription && retries >= MAX_ASR_AUTO_RETRIES {
        pipeline::mark_failed(folder, &mut manifest, "interrupted")?;
        return Ok(Decision::Settled);
    }
    if !within_limits {
        pipeline::mark_failed(folder, &mut manifest, limit_reason)?;
        return Ok(Decision::Settled);
    }
    // Spend the attempt durably before anything can be sent again.
    let retries = retries + u32::from(mid_transcription);
    index.modify(folder, |e| {
        e.auto_recoveries += 1;
        e.asr_auto_retries = retries;
    })?;
    manifest.auto_retries = retries;
    storage::write_manifest(folder, &manifest)?;
    Ok(Decision::Resume)
}

fn interrupt_cleanup(
    folder: &Path,
    manifest: &mut QuickNoteManifest,
    asr: &str,
    reason: &str,
) -> Result<Decision, String> {
    if let Err(protected) = pipeline::ensure_base_note(folder, manifest, asr)? {
        pipeline::settle_cleanup(folder, manifest, "protected", Some(protected))?;
    } else {
        pipeline::settle_cleanup(folder, manifest, "interrupted", Some(reason))?;
    }
    Ok(Decision::Settled)
}
