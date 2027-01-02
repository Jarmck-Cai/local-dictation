//! Background Quick Note processing: chunked `/v1/dictate` with local
//! SenseVoice fallback, an immediate raw `note.md`, and optional
//! `POST /v1/notes/cleanup`. Never uses the live WebSocket, dictation
//! history, or clipboard.

use super::recovery::{self, PendingEntry, PendingIndex};
use super::status;
use super::storage::{
    self, write_asr_if_absent, write_manifest, NoteOwnership, PendingNote, PolicySnapshot,
    QuickNoteManifest, SOURCE_WAV,
};
use crate::dictation_cleanup::{self, NoteCleanupOutcome, NotePolicyView};
use futures_util::future::{AbortHandle, AbortRegistration};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::{HashMap, HashSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};

const MAX_WAV_CHUNK_BYTES: usize = 14 * 1024 * 1024;
const WAV_HEADER_BYTES: usize = 44;
const BYTES_PER_SAMPLE: usize = 2;
const NOTE_CLEANUP_TIMEOUT_MS: u64 = 45_000;
const RECOVERY_DELAY: Duration = Duration::from_secs(3);
const CANCELLED: &str = "quick_note_cancelled";

#[derive(Debug, Clone, Serialize, Deserialize, Type, PartialEq)]
pub struct NoteCleanupRequest {
    pub raw_text: String,
    pub language: Option<String>,
    pub hint_terms: Option<Vec<String>>,
    pub duration_ms: Option<u64>,
    pub recorded_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type, PartialEq)]
pub struct NoteCleanupResponse {
    pub title: String,
    pub faithful_markdown: String,
    pub ai_notes_markdown: String,
    pub provider: String,
    pub model: String,
    pub cleanup_ms: u64,
    pub fallback_used: bool,
    pub fallback_reason: Option<String>,
}

impl From<NotePolicyView> for PolicySnapshot {
    fn from(view: NotePolicyView) -> Self {
        Self {
            asr_cloud_allowed: view.asr_cloud_allowed,
            cleanup_mode: view.cleanup_mode.into(),
            cloud_allowed: view.cloud_allowed,
            blocked_reason: view.blocked_reason.map(str::to_string),
        }
    }
}

/// Consent only narrows: both the snapshot and the current settings must allow.
pub fn tighten(snapshot: Option<&PolicySnapshot>, now: &PolicySnapshot) -> PolicySnapshot {
    let Some(snapshot) = snapshot else {
        return PolicySnapshot {
            asr_cloud_allowed: false,
            cleanup_mode: now.cleanup_mode.clone(),
            cloud_allowed: false,
            blocked_reason: Some(
                now.blocked_reason
                    .clone()
                    .unwrap_or_else(|| "policy_missing".into()),
            ),
        };
    };
    let asr_cloud_allowed = snapshot.asr_cloud_allowed && now.asr_cloud_allowed;
    let cloud_allowed = snapshot.cloud_allowed
        && now.cloud_allowed
        && asr_cloud_allowed
        && snapshot.cleanup_mode == "cloud"
        && now.cleanup_mode == "cloud";
    let blocked_reason = if cloud_allowed {
        None
    } else {
        Some(
            now.blocked_reason
                .clone()
                .or_else(|| snapshot.blocked_reason.clone())
                .unwrap_or_else(|| "policy_missing".into()),
        )
    };
    PolicySnapshot {
        asr_cloud_allowed,
        cleanup_mode: if snapshot.cloud_allowed {
            now.cleanup_mode.clone()
        } else {
            snapshot.cleanup_mode.clone()
        },
        cloud_allowed,
        blocked_reason,
    }
}

/// Everything the pipeline needs from the running app.
pub trait PipelineHost: Send + Sync + 'static {
    fn policy(&self) -> PolicySnapshot;
    /// Changes whenever the user revokes cloud cleanup, even if restored.
    fn revocation(&self) -> (u64, &'static str);
    fn cloud_transcribe(&self, samples: &[f32]) -> Result<String, String>;
    fn local_transcribe(&self, samples: &[f32]) -> Result<String, String>;
    fn language(&self) -> String;
    fn hint_terms(&self, raw: &str) -> Vec<String>;
    fn cleanup(
        &self,
        request: &NoteCleanupRequest,
        epoch: Option<u64>,
        cancel: AbortRegistration,
    ) -> NoteCleanupOutcome;
    fn emit(&self, note_id: &str, folder: &Path, active: bool);
}

struct AppHost(AppHandle);

impl PipelineHost for AppHost {
    fn policy(&self) -> PolicySnapshot {
        dictation_cleanup::capture_note_policy(&self.0).view.into()
    }
    fn revocation(&self) -> (u64, &'static str) {
        (
            dictation_cleanup::note_revocation_epoch(),
            dictation_cleanup::note_revocation_reason(),
        )
    }
    fn cloud_transcribe(&self, samples: &[f32]) -> Result<String, String> {
        tauri::async_runtime::block_on(crate::cloud_gateway::quick_note_dictate_chunk(
            &self.0, samples,
        ))
        .map_err(str::to_string)
    }
    fn local_transcribe(&self, samples: &[f32]) -> Result<String, String> {
        let manager = self
            .0
            .try_state::<Arc<crate::managers::transcription::TranscriptionManager>>()
            .ok_or_else(|| "local_model_unavailable".to_string())?;
        manager.initiate_model_load();
        manager
            .transcribe_meeting(samples.to_vec())
            .map_err(|e| format!("local_transcribe_failed:{e}"))
    }
    fn language(&self) -> String {
        crate::settings::get_settings(&self.0).selected_language
    }
    fn hint_terms(&self, raw: &str) -> Vec<String> {
        crate::vocabulary::relevant_terms(&self.0, raw)
    }
    fn cleanup(
        &self,
        request: &NoteCleanupRequest,
        epoch: Option<u64>,
        cancel: AbortRegistration,
    ) -> NoteCleanupOutcome {
        let policy = dictation_cleanup::capture_note_policy(&self.0);
        if let Some(reason) = epoch.and_then(|epoch| policy.revoked_since(epoch)) {
            return NoteCleanupOutcome::Blocked(reason);
        }
        tauri::async_runtime::block_on(dictation_cleanup::run_note_cloud_cleanup(
            &policy, request, cancel,
        ))
    }
    fn emit(&self, note_id: &str, folder: &Path, active: bool) {
        let summary = storage::summarize_detached(folder, active);
        let _ = self.0.emit(
            "quick-note-updated",
            serde_json::json!({
                "note_id": note_id,
                "status": summary.status,
                "display_state": summary.display_state,
                "is_active": summary.is_active,
            }),
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
    New,
    Recovery,
    ManualTranscribe,
    ManualGenerate,
    ManualCleanup,
}

#[derive(Debug, Clone)]
pub struct PipelineJob {
    pub note_id: String,
    pub folder: PathBuf,
    pub kind: JobKind,
    epoch: Option<u64>,
}

impl PipelineJob {
    pub fn new(note_id: String, folder: PathBuf, kind: JobKind) -> Self {
        Self {
            note_id,
            folder,
            kind,
            epoch: None,
        }
    }
}

/// Consent captured when recording started.
#[derive(Debug, Clone)]
pub struct CapturedPolicy {
    pub snapshot: PolicySnapshot,
    epoch: u64,
}

#[derive(Default)]
struct Queue {
    active: HashSet<PathBuf>,
    cancels: HashMap<PathBuf, AbortHandle>,
    deleting: HashSet<PathBuf>,
    /// Indexed jobs from the previous run awaiting reconciliation.
    awaiting_recovery: Vec<PendingEntry>,
}

pub struct Shared {
    host: Box<dyn PipelineHost>,
    pub index: PendingIndex,
    queue: Mutex<Queue>,
    /// Serializes pipeline writes against deletion, retry and recovery.
    io: Mutex<()>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

pub struct PipelineWorker {
    tx: Mutex<Sender<(PipelineJob, AbortRegistration)>>,
    pub shared: Arc<Shared>,
}

impl PipelineWorker {
    pub fn start(app: AppHandle) -> Self {
        let app_data = crate::portable::app_data_dir(&app).ok();
        Self::with_host(Box::new(AppHost(app)), app_data.as_deref())
    }

    pub fn with_host(host: Box<dyn PipelineHost>, app_data: Option<&Path>) -> Self {
        let index = PendingIndex::load(app_data);
        let awaiting_recovery = index.entries();
        let queue = Queue {
            active: awaiting_recovery.iter().map(|e| e.folder.clone()).collect(),
            awaiting_recovery,
            ..Queue::default()
        };
        let shared = Arc::new(Shared {
            host,
            index,
            queue: Mutex::new(queue),
            io: Mutex::new(()),
        });
        let (tx, rx) = mpsc::channel();
        let worker_shared = Arc::clone(&shared);
        thread::Builder::new()
            .name("quick-note-pipeline".into())
            .spawn(move || worker_loop(worker_shared, rx))
            .expect("quick note pipeline thread");
        Self {
            tx: Mutex::new(tx),
            shared,
        }
    }

    pub fn is_active(&self, folder: &Path) -> bool {
        lock(&self.shared.queue).active.contains(folder)
    }

    /// Freeze consent at the moment recording starts.
    pub fn remember_capture(&self) -> CapturedPolicy {
        let (epoch, _) = self.shared.host.revocation();
        CapturedPolicy {
            snapshot: self.shared.host.policy(),
            epoch,
        }
    }

    /// Index a new recording before its files exist, so a crash between the
    /// WAV and the manifest can still be repaired.
    pub fn begin_save(
        &self,
        note_id: &str,
        folder: &Path,
        captured: &CapturedPolicy,
        capture_end_reason: Option<String>,
    ) {
        lock(&self.shared.queue).active.insert(folder.to_path_buf());
        self.index_job(PendingEntry {
            id: note_id.into(),
            folder: folder.to_path_buf(),
            stage: "saved".into(),
            policy: Some(captured.snapshot.clone()),
            capture_end_reason,
            ..PendingEntry::default()
        });
    }

    pub fn abandon_save(&self, folder: &Path) {
        self.shared.index.remove(folder);
        self.shared.release(folder);
    }

    /// Queue a saved recording, or leave it indexed for the next start.
    pub fn finish_save(
        &self,
        note_id: &str,
        folder: &Path,
        captured: CapturedPolicy,
        exiting: bool,
    ) {
        if exiting {
            self.shared.release(folder);
            return;
        }
        let mut job = PipelineJob::new(note_id.into(), folder.to_path_buf(), JobKind::New);
        job.epoch = Some(captured.epoch);
        let _io = lock(&self.shared.io);
        if !folder.is_dir() {
            self.abandon_save(folder);
            return;
        }
        if let Err(error) = self.dispatch(job) {
            log::warn!("Quick note {note_id} was not queued: {error}");
        }
    }

    /// Keep unreconciled jobs untouched for the next start.
    pub fn stop_recovery(&self) {
        lock(&self.shared.queue).awaiting_recovery.clear();
    }

    fn index_job(&self, mut entry: PendingEntry) {
        entry.queued_at = now_secs();
        let note_id = entry.id.clone();
        let result = self.shared.index.insert(entry);
        if let Err(error) = result {
            log::warn!("Quick note {note_id} will not resume after restart: {error}");
        }
    }

    /// Queue a job whose folder is already active. Call with `io` held.
    fn dispatch(&self, mut job: PipelineJob) -> Result<(), String> {
        let (handle, registration) = AbortHandle::new_pair();
        if job.epoch.is_none() {
            job.epoch = Some(self.shared.host.revocation().0);
        }
        let (id, folder) = (job.note_id.clone(), job.folder.clone());
        lock(&self.shared.queue)
            .cancels
            .insert(folder.clone(), handle);
        self.shared.host.emit(&id, &folder, true);
        if lock(&self.tx).send((job, registration)).is_err() {
            self.shared.record_failure(&folder, "worker_unavailable");
            self.shared.finish(&id, &folder);
            return Err("quick_note_worker_unavailable".into());
        }
        Ok(())
    }

    /// Returns once a finished job has emitted its closing event.
    #[cfg(test)]
    pub fn wait_idle_barrier(&self) {
        drop(lock(&self.shared.io));
    }

    #[cfg(test)]
    pub fn enqueue(&self, job: PipelineJob) -> bool {
        let _io = lock(&self.shared.io);
        if !lock(&self.shared.queue).active.insert(job.folder.clone()) {
            return false;
        }
        self.dispatch(job).is_ok()
    }

    pub fn cleanup_blocked_reason(&self) -> Option<String> {
        let now = self.shared.host.policy();
        (!now.cloud_allowed).then(|| now.blocked_reason.unwrap_or_else(|| "cleanup_off".into()))
    }

    /// Admit a user retry under the settings in effect at the click.
    pub fn retry(&self, note_id: &str, folder: &Path) -> Result<(), String> {
        let (epoch, _) = self.shared.host.revocation();
        let policy = self.shared.host.policy();
        let _io = lock(&self.shared.io);
        {
            let mut queue = lock(&self.shared.queue);
            if queue.deleting.contains(folder) {
                return Err("quick_note_deleting".into());
            }
            if !queue.active.insert(folder.to_path_buf()) {
                return Err("quick_note_already_active".into());
            }
        }
        match self.admit_retry(note_id, folder, policy) {
            Ok(kind) => {
                let mut job = PipelineJob::new(note_id.into(), folder.to_path_buf(), kind);
                job.epoch = Some(epoch);
                self.dispatch(job)
            }
            Err(error) => {
                self.shared.release(folder);
                Err(error)
            }
        }
    }

    fn admit_retry(
        &self,
        note_id: &str,
        folder: &Path,
        policy: PolicySnapshot,
    ) -> Result<JobKind, String> {
        if !folder.is_dir() {
            return Err("quick_note_not_found".into());
        }
        let summary = storage::summarize_detached(folder, false);
        let kind = match summary.retry_kind.as_deref() {
            Some(status::RETRY_TRANSCRIBE) => JobKind::ManualTranscribe,
            Some(status::RETRY_GENERATE) => JobKind::ManualGenerate,
            Some(status::RETRY_CLEANUP) => JobKind::ManualCleanup,
            _ => return Err("quick_note_not_retryable".into()),
        };
        if kind == JobKind::ManualCleanup && !policy.cloud_allowed {
            let reason = policy.blocked_reason.as_deref().unwrap_or("cleanup_off");
            return Err(format!("quick_note_cleanup_blocked:{reason}"));
        }
        storage::restore_backups(folder)?;
        let mut manifest = match storage::read_manifest(folder) {
            Ok(manifest) => manifest,
            Err(_) => storage::rebuild_manifest(folder)?,
        };
        storage::reconcile_pending(folder, &mut manifest);
        manifest.policy = Some(policy.clone());
        manifest.auto_retries = 0;
        manifest.failed_step = None;
        manifest.error = None;
        manifest.status = match kind {
            JobKind::ManualTranscribe => "saved",
            JobKind::ManualCleanup => "noting",
            _ => "transcribed",
        }
        .into();
        manifest.cleanup_status = (kind != JobKind::ManualTranscribe).then(|| "pending".into());
        manifest.cleanup_reason = None;
        self.index_job(PendingEntry {
            id: note_id.into(),
            folder: folder.to_path_buf(),
            stage: manifest.status.clone(),
            manual_cleanup: kind == JobKind::ManualCleanup,
            policy: Some(policy),
            capture_end_reason: manifest.capture_end_reason.clone(),
            ..PendingEntry::default()
        });
        if let Err(error) = write_manifest(folder, &manifest) {
            self.shared.index.remove(folder);
            return Err(error);
        }
        Ok(kind)
    }

    /// Cancel any work on `folder`, then delete it. A second concurrent
    /// delete is refused and later pipeline writes are dropped.
    pub fn delete(
        &self,
        folder: &Path,
        remove: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        let cancel = {
            let mut queue = lock(&self.shared.queue);
            if !queue.deleting.insert(folder.to_path_buf()) {
                return Err("quick_note_deleting".into());
            }
            queue.cancels.get(folder).cloned()
        };
        if let Some(cancel) = cancel {
            cancel.abort();
        }
        let _io = lock(&self.shared.io);
        if let Some(cancel) = lock(&self.shared.queue).cancels.get(folder) {
            cancel.abort();
        }
        let result = remove();
        if result.is_ok() {
            self.shared.index.remove(folder);
        } else if lock(&self.shared.queue).cancels.contains_key(folder) {
            self.shared.record_failure(folder, "interrupted");
        }
        let mut queue = lock(&self.shared.queue);
        queue.deleting.remove(folder);
        if result.is_ok() {
            queue.awaiting_recovery.retain(|e| e.folder != folder);
            if !queue.cancels.contains_key(folder) {
                queue.active.remove(folder);
            }
        }
        result
    }

    pub fn schedule_recovery(app: AppHandle) {
        let spawned = thread::Builder::new()
            .name("quick-note-recovery".into())
            .spawn(move || {
                thread::sleep(RECOVERY_DELAY);
                if let Some(runtime) = app.try_state::<super::QuickNoteRuntime>() {
                    runtime.shared.worker.recover(now_secs());
                }
            });
        if let Err(error) = spawned {
            log::warn!("Quick note recovery not started: {error}");
        }
    }

    pub fn recover(&self, now: i64) {
        let mut resumed = 0;
        loop {
            let _io = lock(&self.shared.io);
            let entry = {
                let mut queue = lock(&self.shared.queue);
                if queue.awaiting_recovery.is_empty() {
                    return;
                }
                queue.awaiting_recovery.remove(0)
            };
            let resume = catch_unwind(AssertUnwindSafe(|| {
                recovery::recover_entry(&self.shared.index, &entry, now, &mut resumed)
            }))
            .unwrap_or_else(|_| {
                self.shared.index.remove(&entry.folder);
                false
            });
            if resume {
                let job = PipelineJob::new(entry.id, entry.folder, JobKind::Recovery);
                let _ = self.dispatch(job);
            } else {
                self.shared.release(&entry.folder);
                self.shared.host.emit(&entry.id, &entry.folder, false);
            }
        }
    }
}

fn worker_loop(shared: Arc<Shared>, rx: Receiver<(PipelineJob, AbortRegistration)>) {
    while let Ok((job, registration)) = rx.recv() {
        shared.run(&job, registration);
    }
}

impl Shared {
    fn release(&self, folder: &Path) {
        let mut queue = lock(&self.queue);
        queue.active.remove(folder);
        queue.cancels.remove(folder);
    }

    fn finish(&self, note_id: &str, folder: &Path) {
        self.index.remove(folder);
        self.release(folder);
        self.host.emit(note_id, folder, false);
    }

    fn cancelled(&self, folder: &Path) -> bool {
        lock(&self.queue)
            .cancels
            .get(folder)
            .is_some_and(AbortHandle::is_aborted)
    }

    pub fn run(&self, job: &PipelineJob, registration: AbortRegistration) {
        let mut ctx = Job {
            shared: self,
            job,
            cancel: Some(registration),
        };
        let outcome = catch_unwind(AssertUnwindSafe(|| ctx.process()))
            .unwrap_or_else(|_| Err("pipeline_panicked".into()));
        let _io = lock(&self.io);
        if let Err(error) = outcome {
            if error != CANCELLED && !self.cancelled(&job.folder) {
                log::warn!("Quick note {} pipeline failed: {error}", job.note_id);
                self.record_failure(&job.folder, &error);
            }
        }
        self.finish(&job.note_id, &job.folder);
    }

    /// Leave every stopped job in a state the user can see and retry.
    fn record_failure(&self, folder: &Path, error: &str) {
        let Ok(mut manifest) = storage::read_manifest(folder) else {
            return;
        };
        storage::reconcile_pending(folder, &mut manifest);
        let reason = sanitize_error(error);
        let result = match manifest.status.as_str() {
            "complete" => write_manifest(folder, &manifest),
            "failed" => return,
            _ if manifest.note_sha256.is_some() => {
                settle_cleanup(folder, &mut manifest, "failed", Some(&reason))
            }
            _ => {
                let step = if matches!(storage::read_asr(folder), Ok(Some(_))) {
                    "note_write"
                } else {
                    "transcribe"
                };
                manifest.status = "failed".into();
                manifest.failed_step = Some(step.into());
                manifest.error = Some(reason);
                write_manifest(folder, &manifest)
            }
        };
        if let Err(error) = result {
            log::warn!("Quick note failure was not recorded: {error}");
        }
    }
}

struct Job<'a> {
    shared: &'a Shared,
    job: &'a PipelineJob,
    cancel: Option<AbortRegistration>,
}

impl Job<'_> {
    fn folder(&self) -> &Path {
        &self.job.folder
    }

    fn check(&self) -> Result<(), String> {
        if self.shared.cancelled(self.folder()) || !self.folder().is_dir() {
            Err(CANCELLED.into())
        } else {
            Ok(())
        }
    }

    fn write<T>(&self, change: impl FnOnce(&Path) -> Result<T, String>) -> Result<T, String> {
        let _io = lock(&self.shared.io);
        self.check()?;
        change(self.folder())
    }

    fn stage(&self, manifest: &QuickNoteManifest) -> Result<(), String> {
        self.write(|folder| write_manifest(folder, manifest))?;
        self.announce(manifest);
        Ok(())
    }

    fn announce(&self, manifest: &QuickNoteManifest) {
        let _ = self.shared.index.modify(self.folder(), |entry| {
            entry.stage = manifest.status.clone();
            entry.policy = manifest.policy.clone();
        });
        self.shared
            .host
            .emit(&self.job.note_id, self.folder(), true);
    }

    /// Re-read settings and fold any narrowing into the stored snapshot.
    fn policy(&self, manifest: &mut QuickNoteManifest) -> PolicySnapshot {
        let mut now = self.shared.host.policy();
        let (epoch, reason) = self.shared.host.revocation();
        if now.cloud_allowed && self.job.epoch.is_some_and(|captured| captured != epoch) {
            now.cloud_allowed = false;
            now.blocked_reason = Some(reason.into());
        }
        let effective = tighten(manifest.policy.as_ref(), &now);
        if manifest.policy.is_some() {
            manifest.policy = Some(effective.clone());
        }
        effective
    }

    fn process(&mut self) -> Result<(), String> {
        self.check()?;
        let mut manifest = storage::read_manifest(self.folder())?;
        if manifest.status == "complete" {
            return Ok(());
        }
        let asr = match storage::read_asr(self.folder())? {
            Some(asr) => asr,
            None => {
                if matches!(
                    self.job.kind,
                    JobKind::ManualCleanup | JobKind::ManualGenerate
                ) {
                    return Err("asr_missing".into());
                }
                match self.transcribe(&mut manifest)? {
                    Some(asr) => asr,
                    None => return Ok(()),
                }
            }
        };
        self.cleanup(&mut manifest, &asr)
    }

    fn transcribe(&self, manifest: &mut QuickNoteManifest) -> Result<Option<String>, String> {
        self.policy(manifest);
        manifest.status = "transcribing".into();
        manifest.failed_step = None;
        manifest.error = None;
        self.stage(manifest)?;

        let wav = self.folder().join(SOURCE_WAV);
        if !wav.is_file() {
            return Err("audio_missing".into());
        }
        let samples = storage::read_wav_samples(&wav).map_err(|_| "audio_unreadable")?;
        if samples.is_empty() {
            return Err("audio_unreadable".into());
        }
        let (text, route) = match self.cloud_transcribe(manifest, &samples)? {
            Some(text) => (text, "cloud_batch"),
            None => {
                self.check()?;
                (
                    self.shared.host.local_transcribe(&samples)?,
                    "local_sensevoice",
                )
            }
        };
        manifest.asr_route = Some(route.into());
        if text.trim().is_empty() {
            self.write(|folder| mark_failed(folder, manifest, "empty_transcript"))?;
            return Ok(None);
        }
        let policy = self.policy(manifest);
        manifest.status = "transcribed".into();
        manifest.auto_retries = 0;
        set_planned_cleanup(manifest, &policy);
        let stored = self.write(|folder| {
            write_asr_if_absent(folder, &text)?;
            write_manifest(folder, manifest)?;
            let stored = storage::read_asr(folder)?.unwrap_or(text);
            // A protected note is handled by the cleanup step.
            let _ = ensure_base_note(folder, manifest, &stored)?;
            Ok(stored)
        })?;
        self.announce(manifest);
        Ok(Some(stored))
    }

    fn cloud_transcribe(
        &self,
        manifest: &mut QuickNoteManifest,
        samples: &[f32],
    ) -> Result<Option<String>, String> {
        let mut parts = Vec::new();
        for chunk in split_samples_for_gateway(samples) {
            self.check()?;
            if !self.policy(manifest).asr_cloud_allowed {
                return Ok(None);
            }
            match self.shared.host.cloud_transcribe(chunk) {
                Ok(text) => parts.push(text),
                Err(reason) => {
                    log::warn!("Quick note cloud dictate failed: {reason}");
                    return Ok(None);
                }
            }
        }
        let text = join_transcripts(&parts);
        if text.is_empty() {
            log::warn!("Quick note cloud dictate returned empty text");
            return Ok(None);
        }
        Ok(Some(text))
    }

    fn cleanup(&mut self, manifest: &mut QuickNoteManifest, asr: &str) -> Result<(), String> {
        let policy = self.policy(manifest);
        let manual = self.job.kind == JobKind::ManualCleanup;
        if !manual {
            set_planned_cleanup(manifest, &policy);
            manifest.status = "transcribed".into();
        }
        let base = self.write(|folder| ensure_base_note(folder, manifest, asr))?;
        if let Err(reason) = base {
            if !manual {
                return self.settle(manifest, "protected", Some(reason));
            }
        }
        self.stage(manifest)?;

        let policy = self.policy(manifest);
        if !policy.cloud_allowed {
            return self.settle(manifest, "skipped", policy.blocked_reason.as_deref());
        }

        let request = NoteCleanupRequest {
            raw_text: asr.to_string(),
            language: Some(self.shared.host.language()),
            hint_terms: Some(self.shared.host.hint_terms(asr)),
            duration_ms: Some(manifest.duration_ms),
            recorded_at: Some(manifest.created_at.clone()),
        };
        manifest.status = "noting".into();
        manifest.cleanup_status = Some("pending".into());
        manifest.cleanup_reason = None;
        self.stage(manifest)?;

        let cancel = self.cancel.take().ok_or("pipeline_reentered")?;
        let outcome = self.shared.host.cleanup(&request, self.job.epoch, cancel);
        self.check()?;
        match outcome {
            NoteCleanupOutcome::Blocked(reason) | NoteCleanupOutcome::Aborted(reason) => {
                self.settle(manifest, "skipped", Some(reason))
            }
            NoteCleanupOutcome::Failed(reason) => self.settle(manifest, "failed", Some(reason)),
            NoteCleanupOutcome::Response(response) if response.fallback_used => {
                let reason = sanitize_code(response.fallback_reason.as_deref());
                manifest.cleanup_route = Some("cloud_fallback".into());
                self.settle(manifest, "fallback", Some(&reason))
            }
            NoteCleanupOutcome::Response(response)
                if response.faithful_markdown.trim().is_empty() =>
            {
                self.settle(manifest, "failed", Some("note_cleanup_empty"))
            }
            NoteCleanupOutcome::Response(response) => {
                let title = cleaned_title(&response);
                let markdown = render_cleaned_note(manifest, &response);
                let committed = self.write(|folder| {
                    storage::commit_note(
                        folder,
                        manifest,
                        &markdown,
                        PendingNote {
                            title: Some(title),
                            cleaned: true,
                        },
                    )
                })?;
                match committed {
                    Ok(()) => Ok(()),
                    Err(_) if manual => {
                        let name =
                            self.write(|folder| storage::write_reference_note(folder, &markdown))?;
                        manifest.retry_note_file = Some(name);
                        self.settle(manifest, "protected", Some("reference_saved"))
                    }
                    Err(reason) => self.settle(manifest, "protected", Some(reason)),
                }
            }
        }
    }

    fn settle(
        &self,
        manifest: &mut QuickNoteManifest,
        status: &str,
        reason: Option<&str>,
    ) -> Result<(), String> {
        self.write(|folder| settle_cleanup(folder, manifest, status, reason))
    }
}

fn set_planned_cleanup(manifest: &mut QuickNoteManifest, policy: &PolicySnapshot) {
    if policy.cloud_allowed {
        manifest.cleanup_status = Some("pending".into());
        manifest.cleanup_reason = None;
    } else {
        manifest.cleanup_status = Some("skipped".into());
        manifest.cleanup_reason = policy.blocked_reason.clone();
    }
}

pub fn mark_failed(
    folder: &Path,
    manifest: &mut QuickNoteManifest,
    error: &str,
) -> Result<(), String> {
    manifest.status = "failed".into();
    manifest.failed_step = Some("transcribe".into());
    manifest.error = Some(error.into());
    write_manifest(folder, manifest)
}

/// Record a cleanup outcome that leaves the existing `note.md` in place.
pub fn settle_cleanup(
    folder: &Path,
    manifest: &mut QuickNoteManifest,
    status: &str,
    reason: Option<&str>,
) -> Result<(), String> {
    manifest.status = "complete".into();
    manifest.failed_step = None;
    manifest.error = None;
    manifest.cleanup_status = Some(status.into());
    manifest.cleanup_reason = reason.map(str::to_string);
    if status != "fallback" && manifest.cleanup_route.as_deref() == Some("cloud_fallback") {
        manifest.cleanup_route = Some("plain".into());
    }
    write_manifest(folder, manifest)
}

/// Make sure the raw note exists. An owned note is left as it is.
pub fn ensure_base_note(
    folder: &Path,
    manifest: &mut QuickNoteManifest,
    asr: &str,
) -> Result<Result<(), &'static str>, String> {
    storage::reconcile_pending(folder, manifest);
    match storage::note_ownership(folder, manifest) {
        NoteOwnership::Owned(_) => Ok(Ok(())),
        NoteOwnership::Protected(reason) => Ok(Err(reason)),
        NoteOwnership::Absent => storage::commit_note(
            folder,
            manifest,
            &render_raw_note(manifest, asr),
            PendingNote {
                title: Some(first_sentence(asr)),
                cleaned: false,
            },
        ),
    }
}

fn cleaned_title(response: &NoteCleanupResponse) -> String {
    let title = response
        .title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if title.is_empty() {
        first_sentence(&response.faithful_markdown)
    } else {
        title
    }
}

pub fn render_cleaned_note(manifest: &QuickNoteManifest, response: &NoteCleanupResponse) -> String {
    render_note(
        manifest,
        "cleaned",
        "## 忠实整理",
        &cleaned_title(response),
        &response.faithful_markdown,
        &response.ai_notes_markdown,
    )
}

/// Deterministic: depends only on the recording identity and transcript.
pub fn render_raw_note(manifest: &QuickNoteManifest, asr: &str) -> String {
    render_note(manifest, "raw", "## 原文", &first_sentence(asr), asr, "")
}

fn render_note(
    manifest: &QuickNoteManifest,
    cleanup_mode: &str,
    heading: &str,
    title: &str,
    body: &str,
    ai_notes: &str,
) -> String {
    let mut out = String::new();
    out.push_str("---\n");
    out.push_str(&format!("id: {}\n", manifest.id));
    out.push_str(&format!("created_at: {}\n", manifest.created_at));
    out.push_str(&format!("duration_ms: {}\n", manifest.duration_ms));
    out.push_str("status: complete\n");
    out.push_str("audio: source.wav\n");
    out.push_str("asr: asr.txt\n");
    out.push_str(&format!("cleanup_mode: {cleanup_mode}\n"));
    out.push_str("---\n\n");
    out.push_str(&format!("# {}\n\n", title.trim()));
    out.push_str(heading);
    out.push_str("\n\n");
    out.push_str(body.trim());
    out.push('\n');
    if !ai_notes.trim().is_empty() {
        out.push_str("\n## AI 理解与疑问\n\n");
        out.push_str(ai_notes.trim());
        out.push('\n');
    }
    out
}

/// Gateway-supplied reasons are stored only as short identifiers.
fn sanitize_code(reason: Option<&str>) -> String {
    reason
        .filter(|r| {
            !r.is_empty()
                && r.len() <= 64
                && r.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
        .unwrap_or("cleanup_fallback")
        .to_string()
}

fn first_sentence(text: &str) -> String {
    let trimmed = text.trim();
    let end = trimmed
        .char_indices()
        .find(|(_, ch)| matches!(ch, '。' | '！' | '？' | '.' | '!' | '?' | '\n'))
        .map(|(idx, ch)| idx + ch.len_utf8())
        .unwrap_or(trimmed.len());
    trimmed[..end].trim().chars().take(40).collect()
}

fn sanitize_error(error: &str) -> String {
    error
        .chars()
        .filter(|ch| !ch.is_control())
        .take(180)
        .collect()
}

pub fn split_samples_for_gateway(samples: &[f32]) -> Vec<&[f32]> {
    let max_samples = (MAX_WAV_CHUNK_BYTES.saturating_sub(WAV_HEADER_BYTES)) / BYTES_PER_SAMPLE;
    if samples.len() <= max_samples {
        return vec![samples];
    }
    samples.chunks(max_samples).collect()
}

pub fn join_transcripts(parts: &[String]) -> String {
    parts
        .iter()
        .map(|part| part.trim())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn dictate_timeout_ms(sample_count: usize) -> u64 {
    let secs = (sample_count / 16_000) as u64;
    (30_000 + secs.saturating_mul(500)).min(180_000)
}

pub fn cleanup_timeout_ms() -> u64 {
    NOTE_CLEANUP_TIMEOUT_MS
}
