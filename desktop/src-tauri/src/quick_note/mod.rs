//! Quick Note capture, open-directory storage, and background processing.
//! Independent of dictation paste, history.db, and meeting stores.

mod directory;
mod gesture;
pub(crate) mod pipeline;
#[cfg(test)]
mod pipeline_tests;
mod recovery;
mod status;
mod storage;
#[cfg(test)]
mod tests;

pub use pipeline::{NoteCleanupRequest, NoteCleanupResponse};
pub use storage::{QuickNoteDirectoryInfo, QuickNoteEntryDetail, QuickNoteEntrySummary};

use crate::audio_toolkit::VadPolicy;
use crate::managers::audio::{AudioRecordingManager, RecordingReadiness, QUICK_NOTE_CAPTURE_ID};
use crate::recording_gate::RecordingPermit;
use directory::{DirectoryPolicy, ForbiddenKind};
use gesture::{
    duration_ms, has_speech_energy, CaptureEffect, CaptureInput, CaptureMachine, CapturePhase,
    CaptureSource, EndReason, Watchdog, WatchdogVerdict,
};
use pipeline::{CapturedPolicy, PipelineWorker};
use serde::Serialize;
use specta::Type;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_opener::OpenerExt;

pub const HOLD_BINDING_ID: &str = "quick_note";
pub const TOGGLE_BINDING_ID: &str = "quick_note_toggle";
const WATCHDOG_TICK: Duration = Duration::from_millis(200);
const READY_TICK: Duration = Duration::from_millis(20);
const EXIT_WAIT: Duration = Duration::from_secs(6);

#[derive(Debug, Clone, Default, Serialize, Type)]
pub struct QuickNoteCaptureStatus {
    pub phase: String,
    pub duration_ms: Option<u64>,
    pub message: Option<String>,
    pub note_id: Option<String>,
    pub recovery_path: Option<String>,
    pub mode: Option<String>,
    pub started_at_ms: Option<u64>,
    pub session_id: u64,
    pub revision: u64,
    pub hint: Option<String>,
    pub limit_soon: bool,
    pub end_reason: Option<String>,
}

struct ActiveCapture {
    session: u64,
    permit: RecordingPermit,
    target: SaveTarget,
    started: Instant,
    cancel_generation: u64,
    readiness: Option<RecordingReadiness>,
    last_tick: SystemTime,
    watchdog: Watchdog,
}

/// Destination and consent fixed when capture starts.
pub(super) struct SaveTarget {
    pub snapshot_root: PathBuf,
    pub custom_root: bool,
    pub folder: PathBuf,
    pub note_id: String,
    pub created_at: String,
    pub policy: CapturedPolicy,
}

/// Everything mutable about capture lives under one lock. Slow work runs
/// outside it; the machine phase reserves the capture meanwhile.
#[derive(Default)]
struct Core {
    machine: CaptureMachine,
    active: Option<ActiveCapture>,
    status: QuickNoteCaptureStatus,
    changing_directory: bool,
    exiting: bool,
}

enum Job {
    Start {
        session: u64,
        reply: Option<Sender<Result<(), String>>>,
    },
    Abort {
        session: u64,
    },
    Stop {
        session: u64,
        reason: EndReason,
    },
}

struct Shared {
    app: AppHandle,
    epoch: Instant,
    core: Mutex<Core>,
    idle: Condvar,
    jobs: Sender<Job>,
    worker: PipelineWorker,
}

pub struct QuickNoteRuntime {
    shared: Arc<Shared>,
}

fn wall_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl Core {
    fn publish(
        &mut self,
        update: impl FnOnce(&mut QuickNoteCaptureStatus),
    ) -> QuickNoteCaptureStatus {
        update(&mut self.status);
        self.status.revision += 1;
        if let Some(started) = self.status.started_at_ms {
            if self.status.phase == "recording" {
                self.status.duration_ms = Some(wall_ms().saturating_sub(started));
            }
        }
        self.status.clone()
    }

    fn enter(&mut self, phase: &str) -> QuickNoteCaptureStatus {
        self.publish(|status| {
            status.phase = phase.into();
            status.hint = None;
        })
    }

    fn finish(
        &mut self,
        session: u64,
        phase: &str,
        update: impl FnOnce(&mut QuickNoteCaptureStatus),
    ) -> QuickNoteCaptureStatus {
        self.machine.finish(session);
        self.publish(|status| {
            status.phase = phase.into();
            status.hint = None;
            status.limit_soon = false;
            status.message = None;
            update(status);
        })
    }
}

impl QuickNoteRuntime {
    pub fn new(app: AppHandle) -> Self {
        let (jobs, receiver) = mpsc::channel();
        let core = Core {
            status: QuickNoteCaptureStatus {
                phase: "idle".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let shared = Arc::new(Shared {
            worker: PipelineWorker::start(app.clone()),
            app,
            epoch: Instant::now(),
            core: Mutex::new(core),
            idle: Condvar::new(),
            jobs,
        });
        let control = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("quick-note-control".into())
            .spawn(move || control.run(receiver))
            .expect("quick note control thread");
        Self { shared }
    }

    pub fn handle_shortcut(&self, binding_id: &str, is_pressed: bool) {
        let source = if binding_id == TOGGLE_BINDING_ID {
            CaptureSource::Toggle
        } else {
            CaptureSource::Hold
        };
        let input = if is_pressed {
            CaptureInput::Press(source)
        } else {
            CaptureInput::Release(source)
        };
        self.shared.dispatch(input, None);
    }

    pub fn request_stop(&self) {
        self.shared.dispatch(CaptureInput::Stop, None);
    }

    fn status(&self) -> QuickNoteCaptureStatus {
        let core = self.shared.lock();
        let mut status = core.status.clone();
        if let (Some(started), "recording") = (status.started_at_ms, status.phase.as_str()) {
            status.duration_ms = Some(wall_ms().saturating_sub(started));
        }
        status.hint = None;
        status
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Core> {
        self.core.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn emit(&self, status: Option<QuickNoteCaptureStatus>) {
        if let Some(status) = status {
            let _ = self.app.emit("quick-note-capture-status", status);
        }
    }

    fn dispatch(
        &self,
        input: CaptureInput,
        reply: Option<Sender<Result<(), String>>>,
    ) -> CaptureEffect {
        let now = self.epoch.elapsed();
        let mut core = self.lock();
        if core.exiting {
            return CaptureEffect::None;
        }
        if core.changing_directory && matches!(input, CaptureInput::Press(_)) {
            return CaptureEffect::None;
        }
        let effect = core.machine.handle(input, now);
        let status = self.enqueue(&mut core, effect, reply);
        drop(core);
        self.emit(status);
        effect
    }

    /// Queue under the lock so jobs run in the order effects were decided.
    fn enqueue(
        &self,
        core: &mut Core,
        effect: CaptureEffect,
        reply: Option<Sender<Result<(), String>>>,
    ) -> Option<QuickNoteCaptureStatus> {
        match effect {
            CaptureEffect::None => None,
            CaptureEffect::Start { session, source } => {
                let status = core.publish(|status| {
                    *status = QuickNoteCaptureStatus {
                        phase: "preparing".into(),
                        mode: Some(source.as_str().into()),
                        session_id: session,
                        revision: status.revision,
                        ..Default::default()
                    };
                });
                let _ = self.jobs.send(Job::Start { session, reply });
                Some(status)
            }
            CaptureEffect::Abort { session } => {
                let _ = self.jobs.send(Job::Abort { session });
                None
            }
            CaptureEffect::Stop { session } => {
                let status = core.enter("saving");
                let _ = self.jobs.send(Job::Stop {
                    session,
                    reason: EndReason::User,
                });
                Some(status)
            }
            CaptureEffect::Ignored { .. } => {
                Some(core.publish(|status| status.hint = Some("other_shortcut_ignored".into())))
            }
        }
    }

    fn run(&self, jobs: Receiver<Job>) {
        loop {
            let tick = match &self.lock().active {
                Some(active) if active.readiness.is_some() => Some(READY_TICK),
                Some(_) => Some(WATCHDOG_TICK),
                None => None,
            };
            let job = match tick {
                Some(tick) => match jobs.recv_timeout(tick) {
                    Ok(job) => Some(job),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                },
                None => match jobs.recv() {
                    Ok(job) => Some(job),
                    Err(_) => return,
                },
            };
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                match job {
                    Some(Job::Start { session, reply }) => {
                        let result = self.start(session);
                        if let Err(error) = &result {
                            log::warn!("Quick note start failed: {error}");
                        }
                        if let Some(reply) = reply {
                            let _ = reply.send(result);
                        }
                    }
                    Some(Job::Abort { session }) => {
                        self.complete(session, "empty_discarded", |s| {
                            s.message = Some("released_before_capture".into())
                        })
                    }
                    Some(Job::Stop { session, reason }) => self.stop(session, reason),
                    None => {}
                }
                self.tick();
            }));
            if outcome.is_err() {
                log::error!("Quick note control job panicked");
                let (session, active) = {
                    let mut core = self.lock();
                    (core.machine.session(), core.active.take())
                };
                if let Some(active) = active {
                    self.discard(active);
                }
                self.complete(session, "error", |s| {
                    s.message = Some("quick_note_internal_error".into())
                });
            }
        }
    }

    fn complete(
        &self,
        session: u64,
        phase: &str,
        update: impl FnOnce(&mut QuickNoteCaptureStatus),
    ) {
        let status = {
            let mut core = self.lock();
            if core.machine.session() != session || !core.machine.is_active() {
                return;
            }
            let status = core.finish(session, phase, update);
            self.idle.notify_all();
            status
        };
        self.emit(Some(status));
        self.sync_tray(false);
    }

    fn sync_tray(&self, recording: bool) {
        if self.lock().exiting {
            return;
        }
        // Tray queries may wait for the main thread; the watchdog must not.
        let app = self.app.clone();
        let _ = self
            .app
            .run_on_main_thread(move || crate::tray::set_quick_note_recording(&app, recording));
    }

    fn recorder(&self) -> Option<Arc<AudioRecordingManager>> {
        self.app
            .try_state::<Arc<AudioRecordingManager>>()
            .map(|recorder| Arc::clone(&recorder))
    }

    fn start(&self, session: u64) -> Result<(), String> {
        {
            let core = self.lock();
            if core.machine.session() != session || core.machine.phase() != CapturePhase::Starting {
                // Abandoned before the microphone opened; the queued Abort
                // completes the session.
                return Ok(());
            }
        }
        match self.open(session) {
            Ok(active) => {
                let mut core = self.lock();
                if core.machine.started(session) {
                    core.active = Some(active);
                    drop(core);
                    self.sync_tray(true);
                } else {
                    drop(core);
                    self.discard(active);
                }
                Ok(())
            }
            Err((phase, error)) => {
                let message = error.clone();
                self.complete(session, phase, |s| s.message = Some(message));
                Err(error)
            }
        }
    }

    fn open(&self, session: u64) -> Result<ActiveCapture, (&'static str, String)> {
        let not_ready = || ("error", "quick_note_not_ready".to_string());
        let coordinator = self
            .app
            .try_state::<crate::TranscriptionCoordinator>()
            .ok_or_else(not_ready)?;
        let permit = coordinator
            .try_claim_quick_note_capture()
            .map_err(|reason| ("busy", reason))?;
        let recorder = self.recorder().ok_or_else(not_ready)?;
        if recorder.is_recording() {
            return Err(("busy", "quick_note_dictation_busy".into()));
        }

        let home = home_dir(&self.app).map_err(|e| ("error", e))?;
        let configured = crate::settings::get_settings(&self.app).quick_note_directory;
        let snapshot_root = storage::resolve_directory(configured.as_deref(), &home);
        let custom_root = directory::is_custom(configured.as_deref(), &home);
        if custom_root && !snapshot_root.is_dir() {
            return Err(("error", "quick_note_directory_missing".into()));
        }
        let created = chrono::Local::now();
        let note_id = storage::new_note_id(created);
        let folder = storage::note_folder(&snapshot_root, created, &note_id);
        let policy = self.worker.remember_capture();
        let cancel_generation = recorder.cancel_generation();
        let readiness = recorder
            .try_start_recording(QUICK_NOTE_CAPTURE_ID, VadPolicy::Disabled)
            .map_err(|error| ("error", format!("quick_note_mic_failed:{error}")))?;

        Ok(ActiveCapture {
            session,
            permit,
            target: SaveTarget {
                snapshot_root,
                custom_root,
                folder,
                note_id,
                created_at: created.to_rfc3339(),
                policy,
            },
            started: Instant::now(),
            cancel_generation,
            readiness: Some(readiness),
            last_tick: SystemTime::now(),
            watchdog: Watchdog::default(),
        })
    }

    fn discard(&self, active: ActiveCapture) {
        if let Some(recorder) = self.recorder() {
            let _ = recorder.stop_recording_raw(QUICK_NOTE_CAPTURE_ID, active.cancel_generation);
        }
        drop(active.permit);
    }

    fn tick(&self) {
        let Some(recorder) = self.recorder() else {
            return;
        };
        if self.lock().active.is_none() {
            return;
        }
        let device_failed = recorder.capture_health_error().is_some();
        let now = SystemTime::now();
        let mut became_ready = false;
        let mut stop = None;
        let status = {
            let mut core = self.lock();
            // A queued stop owns the capture now.
            if core.machine.phase() != CapturePhase::Recording {
                return;
            }
            let Some(active) = core.active.as_mut() else {
                return;
            };
            if let Some(readiness) = &active.readiness {
                if readiness.poll() == Some(true) {
                    active.readiness = None;
                    became_ready = true;
                }
            }
            // A clock moved backwards is not evidence of sleep.
            let gap = now.duration_since(active.last_tick).unwrap_or_default();
            active.last_tick = now;
            let verdict = active.watchdog.check(
                active.started.elapsed(),
                gap,
                active.readiness.is_none(),
                device_failed,
            );
            let session = active.session;
            match verdict {
                WatchdogVerdict::Stop(reason) => {
                    if core.machine.force_stop(session) {
                        stop = Some((session, reason));
                        Some(core.enter("saving"))
                    } else {
                        None
                    }
                }
                WatchdogVerdict::WarnLimit => Some(core.publish(|s| {
                    s.limit_soon = true;
                    s.hint = None;
                })),
                WatchdogVerdict::Continue if became_ready => Some(core.publish(|s| {
                    s.phase = "recording".into();
                    s.started_at_ms = Some(wall_ms());
                    s.hint = None;
                })),
                WatchdogVerdict::Continue => None,
            }
        };
        if became_ready && stop.is_none() {
            recorder.apply_mute();
        }
        self.emit(status);
        if let Some((session, reason)) = stop {
            log::warn!(
                "Quick note capture stopped by watchdog: {}",
                reason.as_str()
            );
            self.stop(session, reason);
        }
    }

    fn stop(&self, session: u64, reason: EndReason) {
        let active = {
            let mut core = self.lock();
            if core.active.as_ref().map(|a| a.session) != Some(session) {
                return;
            }
            core.active.take()
        };
        let Some(active) = active else {
            return;
        };
        let samples = self
            .recorder()
            .and_then(|recorder| {
                recorder.stop_recording_raw(QUICK_NOTE_CAPTURE_ID, active.cancel_generation)
            })
            .unwrap_or_default();
        let recorded = duration_ms(samples.len());
        let end_reason = (reason != EndReason::User).then(|| reason.as_str().to_string());

        if reason == EndReason::NoAudio && samples.is_empty() {
            drop(active.permit);
            self.complete(session, "error", |s| {
                s.message = Some("quick_note_no_audio".into());
                s.end_reason = end_reason;
            });
            return;
        }
        if !has_speech_energy(&samples) {
            drop(active.permit);
            let interrupted = matches!(reason, EndReason::DeviceLost | EndReason::SystemSleep);
            self.complete(
                session,
                if interrupted {
                    "error"
                } else {
                    "empty_discarded"
                },
                |s| {
                    s.duration_ms = Some(recorded);
                    s.message = Some(if interrupted {
                        "quick_note_interrupted_empty".into()
                    } else {
                        "silent_tap".into()
                    });
                    s.end_reason = end_reason;
                },
            );
            return;
        }

        let saved = persist_saved_note(&self.worker, &active.target, &samples, end_reason.clone());
        let note_id = active.target.note_id.clone();
        match saved {
            Ok(()) => {
                drop(active.permit);
                self.complete(session, "saved", |s| {
                    s.duration_ms = Some(recorded);
                    s.note_id = Some(note_id.clone());
                    s.end_reason = end_reason;
                });
                // While exiting the job stays indexed and resumes on next start.
                let exiting = self.lock().exiting;
                self.worker.finish_save(
                    &note_id,
                    &active.target.folder,
                    active.target.policy,
                    exiting,
                );
            }
            Err(error) => {
                log::warn!("Quick note save failed: {error}");
                let recovery = crate::portable::app_data_dir(&self.app)
                    .ok()
                    .and_then(|dir| storage::save_recovery_wav(&dir, &note_id, &samples).ok())
                    .map(|path| path.to_string_lossy().into_owned());
                drop(active.permit);
                self.complete(session, "error", |s| {
                    s.duration_ms = Some(recorded);
                    s.message = Some(error);
                    s.note_id = Some(note_id);
                    s.recovery_path = recovery;
                    s.end_reason = end_reason;
                });
            }
        }
    }

    /// Save an in-progress capture before the recorder shuts down.
    fn shutdown(&self) {
        let mut core = self.lock();
        core.exiting = true;
        self.worker.stop_recovery();
        if !core.machine.is_active() {
            return;
        }
        let session = core.machine.session();
        if let Some(owner) = core.machine.owner() {
            log::info!("Saving {} quick note before exit", owner.as_str());
        }
        if core.active.is_some() {
            core.machine.force_stop(session);
            drop(core);
            self.stop(session, EndReason::AppExit);
            return;
        }
        // The control thread is mid-start or mid-save.
        if core.machine.phase() == CapturePhase::Starting {
            let effect = core
                .machine
                .handle(CaptureInput::Stop, self.epoch.elapsed());
            self.enqueue(&mut core, effect, None);
        }
        let _ = self
            .idle
            .wait_timeout_while(core, EXIT_WAIT, |core| core.machine.is_active());
    }

    fn current_root(&self) -> Result<PathBuf, String> {
        let home = home_dir(&self.app)?;
        let settings = crate::settings::get_settings(&self.app);
        Ok(storage::resolve_directory(
            settings.quick_note_directory.as_deref(),
            &home,
        ))
    }
}

/// The single save path for every way a capture can end. The job is indexed
/// with its policy before any file is written.
pub(super) fn persist_saved_note(
    worker: &PipelineWorker,
    target: &SaveTarget,
    samples: &[f32],
    end_reason: Option<String>,
) -> Result<(), String> {
    directory::create_note_folder(&target.snapshot_root, &target.folder, target.custom_root)?;
    worker.begin_save(
        &target.note_id,
        &target.folder,
        &target.policy,
        end_reason.clone(),
    );
    let result = write_saved_files(target, samples, end_reason);
    if result.is_err() {
        worker.abandon_save(&target.folder);
    }
    result
}

fn write_saved_files(
    target: &SaveTarget,
    samples: &[f32],
    end_reason: Option<String>,
) -> Result<(), String> {
    let wav_path = target.folder.join(storage::SOURCE_WAV);
    let audio_sha256 = storage::write_wav(&wav_path, samples)?;
    let manifest = storage::QuickNoteManifest {
        schema_version: storage::SCHEMA_VERSION,
        id: target.note_id.clone(),
        created_at: target.created_at.clone(),
        duration_ms: duration_ms(samples.len()),
        status: "saved".into(),
        audio_sha256: Some(audio_sha256),
        capture_end_reason: end_reason,
        policy: Some(target.policy.snapshot.clone()),
        ..Default::default()
    };
    storage::write_manifest(&target.folder, &manifest)
}

fn home_dir(app: &AppHandle) -> Result<PathBuf, String> {
    app.path()
        .home_dir()
        .map_err(|e| format!("quick_note_home_unavailable:{e}"))
}

fn directory_policy(app: &AppHandle, home: &std::path::Path) -> DirectoryPolicy {
    let mut policy = DirectoryPolicy::default();
    let paths = app.path();
    for root in [
        crate::portable::app_data_dir(app),
        paths.app_data_dir(),
        paths.app_local_data_dir(),
        paths.app_cache_dir(),
        paths.app_config_dir(),
        paths.app_log_dir(),
    ]
    .into_iter()
    .flatten()
    {
        policy.forbid_app_data(&root);
    }
    if let Some(install) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(PathBuf::from))
    {
        policy.forbid_install(install, home);
    }
    policy.forbid(ForbiddenKind::Temp, std::env::temp_dir());
    for var in ["TEMP", "TMP"] {
        if let Some(dir) = std::env::var_os(var) {
            policy.forbid(ForbiddenKind::Temp, PathBuf::from(dir));
        }
    }
    policy.sync_roots = directory::system_sync_roots(home);
    policy
}

fn runtime(app: &AppHandle) -> Result<tauri::State<'_, QuickNoteRuntime>, String> {
    app.try_state::<QuickNoteRuntime>()
        .ok_or_else(|| "quick_note_not_ready".into())
}

pub fn initialize(app: &AppHandle) {
    app.manage(QuickNoteRuntime::new(app.clone()));
}

pub fn shutdown(app: &AppHandle) {
    if let Ok(runtime) = runtime(app) {
        runtime.shared.shutdown();
    }
}

pub fn is_capturing(app: &AppHandle) -> bool {
    runtime(app).is_ok_and(|runtime| runtime.shared.lock().machine.is_active())
}

/// Report input from another feature during a capture. Returns whether a
/// capture is running, in which case the caller must drop that input.
pub fn ignore_foreign_input(app: &AppHandle, hint: &str) -> bool {
    let Ok(runtime) = runtime(app) else {
        return false;
    };
    let mut core = runtime.shared.lock();
    if !core.machine.is_active() {
        return false;
    }
    let status = (core.machine.phase() != CapturePhase::Stopping)
        .then(|| core.publish(|s| s.hint = Some(hint.into())));
    drop(core);
    runtime.shared.emit(status);
    true
}

/// Global shortcuts were withdrawn; their pending releases are lost.
pub fn shortcuts_reset(app: &AppHandle) {
    if let Ok(runtime) = runtime(app) {
        let mut core = runtime.shared.lock();
        let effect = core.machine.reset_keys();
        let status = runtime.shared.enqueue(&mut core, effect, None);
        drop(core);
        runtime.shared.emit(status);
    }
}

/// Resume indexed work in the background once transcription is available.
pub fn start_recovery(app: &AppHandle) {
    PipelineWorker::schedule_recovery(app.clone());
}

#[tauri::command]
#[specta::specta]
pub fn quick_note_get_directory_info(app: AppHandle) -> Result<QuickNoteDirectoryInfo, String> {
    let home = home_dir(&app)?;
    let settings = crate::settings::get_settings(&app);
    Ok(directory::describe(
        settings.quick_note_directory.as_deref(),
        &home,
        &directory_policy(&app, &home),
    ))
}

#[tauri::command]
#[specta::specta]
pub fn quick_note_set_directory(
    app: AppHandle,
    path: String,
) -> Result<QuickNoteDirectoryInfo, String> {
    let home = home_dir(&app)?;
    let policy = directory_policy(&app, &home);
    let shared = Arc::clone(&runtime(&app)?.shared);
    {
        let mut core = shared.lock();
        if core.machine.is_active() || core.changing_directory {
            return Err("quick_note_directory_locked".into());
        }
        core.changing_directory = true;
    }
    let result = directory::validate_choice(&path, &home, &policy).map(|stored| {
        let mut settings = crate::settings::get_settings(&app);
        settings.quick_note_directory = stored;
        crate::settings::write_settings(&app, settings);
    });
    shared.lock().changing_directory = false;
    result?;
    let settings = crate::settings::get_settings(&app);
    Ok(directory::describe(
        settings.quick_note_directory.as_deref(),
        &home,
        &policy,
    ))
}

#[tauri::command]
#[specta::specta]
pub fn quick_note_list_entries(app: AppHandle) -> Result<Vec<QuickNoteEntrySummary>, String> {
    let runtime = runtime(&app)?.shared.clone();
    storage::list_entries_with(&runtime.current_root()?, &|folder| {
        runtime.worker.is_active(folder)
    })
}

#[tauri::command]
#[specta::specta]
pub fn quick_note_get_entry_detail(
    app: AppHandle,
    note_id: String,
) -> Result<QuickNoteEntryDetail, String> {
    let runtime = runtime(&app)?.shared.clone();
    let mut detail = storage::entry_detail(&runtime.current_root()?, &note_id, &|folder| {
        runtime.worker.is_active(folder)
    })?;
    if detail.summary.retry_kind.as_deref() == Some(status::RETRY_CLEANUP) {
        detail.retry_blocked_reason = runtime.worker.cleanup_blocked_reason();
    }
    Ok(detail)
}

#[tauri::command]
#[specta::specta]
pub fn quick_note_retry_entry(app: AppHandle, note_id: String) -> Result<(), String> {
    let runtime = runtime(&app)?.shared.clone();
    let root = runtime.current_root()?;
    let folder = storage::find_note_folder(&root, &note_id)?;
    runtime.worker.retry(&note_id, &folder)
}

#[tauri::command]
#[specta::specta]
pub fn quick_note_delete_entry(app: AppHandle, note_id: String) -> Result<(), String> {
    let runtime = runtime(&app)?.shared.clone();
    let root = runtime.current_root()?;
    let folder = storage::find_note_folder(&root, &note_id)?;
    runtime
        .worker
        .delete(&folder, || storage::delete_entry(&root, &note_id))
}

#[tauri::command]
#[specta::specta]
pub fn quick_note_open_entry_folder(app: AppHandle, note_id: String) -> Result<(), String> {
    let folder = storage::find_note_folder(&runtime(&app)?.shared.current_root()?, &note_id)?;
    app.opener()
        .open_path(folder.to_string_lossy().as_ref(), None::<String>)
        .map_err(|e| format!("quick_note_open_failed:{e}"))
}

#[tauri::command]
#[specta::specta]
pub fn quick_note_open_root_folder(app: AppHandle) -> Result<(), String> {
    let home = home_dir(&app)?;
    let configured = crate::settings::get_settings(&app).quick_note_directory;
    let root = storage::resolve_directory(configured.as_deref(), &home);
    if !root.is_dir() {
        if directory::is_custom(configured.as_deref(), &home) {
            return Err("quick_note_directory_missing".into());
        }
        std::fs::create_dir_all(&root).map_err(|e| format!("quick_note_mkdir_failed:{e}"))?;
    }
    app.opener()
        .open_path(root.to_string_lossy().as_ref(), None::<String>)
        .map_err(|e| format!("quick_note_open_failed:{e}"))
}

#[tauri::command]
#[specta::specta]
pub fn quick_note_get_capture_status(app: AppHandle) -> Result<QuickNoteCaptureStatus, String> {
    Ok(runtime(&app)?.status())
}

#[tauri::command]
#[specta::specta]
pub async fn quick_note_start_recording(app: AppHandle) -> Result<(), String> {
    let (reply, result) = mpsc::channel();
    let effect = runtime(&app)?
        .shared
        .dispatch(CaptureInput::Press(CaptureSource::Ui), Some(reply));
    if !matches!(effect, CaptureEffect::Start { .. }) {
        return Err("quick_note_busy".into());
    }
    tauri::async_runtime::spawn_blocking(move || result.recv())
        .await
        .map_err(|e| e.to_string())?
        .map_err(|_| "quick_note_internal_error".to_string())?
}

// Stops and saves the running capture, whichever source started it.
#[tauri::command]
#[specta::specta]
pub fn quick_note_stop_recording(app: AppHandle) -> Result<(), String> {
    runtime(&app)?.request_stop();
    Ok(())
}
