//! Quick Note capture, open-directory storage, and background processing.
//! Independent of dictation paste, history.db, and meeting stores.

mod gesture;
pub(crate) mod pipeline;
mod storage;
#[cfg(test)]
mod tests;

pub use pipeline::{NoteCleanupRequest, NoteCleanupResponse};
pub use storage::{QuickNoteDirectoryInfo, QuickNoteEntryDetail, QuickNoteEntrySummary};

use crate::audio_toolkit::VadPolicy;
use crate::managers::audio::AudioRecordingManager;
use crate::recording_gate::RecordingPermit;
use gesture::{duration_ms, has_speech_energy, GestureOutput, HoldGesture};
use pipeline::{PipelineJob, PipelineWorker};
use serde::Serialize;
use specta::Type;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_opener::OpenerExt;

const BINDING_ID: &str = "quick_note";
const MAX_RECORDING: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone, Serialize, Type)]
pub struct QuickNoteCaptureStatus {
    pub phase: String,
    pub duration_ms: Option<u64>,
    pub message: Option<String>,
    pub note_id: Option<String>,
    pub recovery_path: Option<String>,
}

struct ActiveCapture {
    permit: RecordingPermit,
    snapshot_root: PathBuf,
    folder: PathBuf,
    note_id: String,
    created_at: String,
    started: Instant,
    cancel_generation: u64,
    stop: Arc<AtomicBool>,
}

pub struct QuickNoteRuntime {
    app: AppHandle,
    gesture: Mutex<HoldGesture>,
    capture: Mutex<Option<ActiveCapture>>,
    worker: PipelineWorker,
}

impl QuickNoteRuntime {
    pub fn new(app: AppHandle) -> Self {
        let worker = PipelineWorker::start(app.clone());
        Self {
            app,
            gesture: Mutex::new(HoldGesture::new()),
            capture: Mutex::new(None),
            worker,
        }
    }

    pub fn handle_shortcut(&self, is_pressed: bool) {
        let output = {
            let mut gesture = self.gesture.lock().unwrap_or_else(|e| e.into_inner());
            if is_pressed {
                gesture.on_press()
            } else {
                gesture.on_release()
            }
        };
        self.apply_gesture(output);
    }

    pub fn start_from_ui(&self) -> Result<(), String> {
        let output = {
            let mut gesture = self.gesture.lock().unwrap_or_else(|e| e.into_inner());
            gesture.force_preparing()
        };
        if output != GestureOutput::Start {
            return Err("quick_note_busy".into());
        }
        self.begin_capture()
    }

    pub fn stop_from_ui(&self) -> Result<(), String> {
        let output = {
            let mut gesture = self.gesture.lock().unwrap_or_else(|e| e.into_inner());
            gesture.force_release()
        };
        self.apply_gesture(output);
        Ok(())
    }

    fn apply_gesture(&self, output: GestureOutput) {
        match output {
            GestureOutput::None => {}
            GestureOutput::Start => {
                if let Err(error) = self.begin_capture() {
                    log::warn!("Quick note start failed: {error}");
                }
            }
            GestureOutput::AbortPreparing => self.abort_preparing(),
            GestureOutput::Stop => self.finish_capture(false),
        }
    }

    fn begin_capture(&self) -> Result<(), String> {
        emit_status(&self.app, "preparing", None, None, None, None);
        let coordinator = self
            .app
            .try_state::<crate::TranscriptionCoordinator>()
            .ok_or_else(|| "quick_note_not_ready".to_string())?;
        let permit = match coordinator.try_claim_quick_note_capture() {
            Ok(permit) => permit,
            Err(reason) => {
                self.reset_gesture_after_failure();
                emit_status(&self.app, "busy", None, Some(reason.clone()), None, None);
                return Err(reason);
            }
        };
        let recorder = self
            .app
            .try_state::<Arc<AudioRecordingManager>>()
            .ok_or_else(|| "quick_note_not_ready".to_string())?;
        if recorder.is_recording() {
            drop(permit);
            self.reset_gesture_after_failure();
            emit_status(
                &self.app,
                "busy",
                None,
                Some("capture_busy".into()),
                None,
                None,
            );
            return Err("capture_busy".into());
        }

        let home = self
            .app
            .path()
            .home_dir()
            .map_err(|e| format!("quick_note_home_unavailable:{e}"))?;
        let settings = crate::settings::get_settings(&self.app);
        let snapshot_root =
            storage::resolve_directory(settings.quick_note_directory.as_deref(), &home);
        let created = chrono::Local::now();
        let note_id = storage::new_note_id(created);
        let folder = storage::note_folder(&snapshot_root, created, &note_id);
        let cancel_generation = recorder.cancel_generation();

        match recorder.try_start_recording(BINDING_ID, VadPolicy::Disabled) {
            Ok(readiness) => {
                let generation = readiness.generation();
                let app = self.app.clone();
                let recorder_clone = Arc::clone(&recorder);
                std::thread::spawn(move || {
                    if readiness.wait() && recorder_clone.is_recording_readiness_current(generation)
                    {
                        recorder_clone.apply_mute();
                        emit_status(&app, "recording", Some(0), None, None, None);
                    }
                });
            }
            Err(error) => {
                drop(permit);
                self.reset_gesture_after_failure();
                emit_status(&self.app, "error", None, Some(error.clone()), None, None);
                return Err(error);
            }
        }

        {
            let mut gesture = self.gesture.lock().unwrap_or_else(|e| e.into_inner());
            if !gesture.mark_recording() {
                drop(permit);
                let _ = recorder.stop_recording_raw(BINDING_ID, cancel_generation);
                gesture.mark_idle_if_released();
                emit_status(
                    &self.app,
                    "empty_discarded",
                    None,
                    Some("released_before_capture".into()),
                    None,
                    None,
                );
                return Ok(());
            }
        }

        let stop = Arc::new(AtomicBool::new(false));
        *self.capture.lock().unwrap_or_else(|e| e.into_inner()) = Some(ActiveCapture {
            permit,
            snapshot_root,
            folder,
            note_id: note_id.clone(),
            created_at: created.to_rfc3339(),
            started: Instant::now(),
            cancel_generation,
            stop: Arc::clone(&stop),
        });

        let app = self.app.clone();
        std::thread::spawn(move || {
            let deadline = Instant::now() + MAX_RECORDING;
            while Instant::now() < deadline {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            if stop.load(Ordering::Acquire) {
                return;
            }
            if let Some(runtime) = app.try_state::<QuickNoteRuntime>() {
                runtime.finish_capture(true);
            }
        });
        Ok(())
    }

    fn abort_preparing(&self) {
        let active = self
            .capture
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(active) = active {
            active.stop.store(true, Ordering::Release);
            if let Some(recorder) = self.app.try_state::<Arc<AudioRecordingManager>>() {
                let _ = recorder.stop_recording_raw(BINDING_ID, active.cancel_generation);
            }
            drop(active.permit);
        }
        self.gesture
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .mark_stopped();
        emit_status(
            &self.app,
            "empty_discarded",
            None,
            Some("released_before_capture".into()),
            None,
            None,
        );
    }

    fn finish_capture(&self, timed_out: bool) {
        let Some(active) = self
            .capture
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        else {
            self.gesture
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .mark_stopped();
            return;
        };
        active.stop.store(true, Ordering::Release);
        let recorder = self.app.try_state::<Arc<AudioRecordingManager>>();
        let samples = recorder
            .as_ref()
            .and_then(|recorder| recorder.stop_recording_raw(BINDING_ID, active.cancel_generation))
            .unwrap_or_default();
        let elapsed = duration_ms(samples.len()).max(active.started.elapsed().as_millis() as u64);

        if !has_speech_energy(&samples) {
            drop(active.permit);
            self.gesture
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .mark_stopped();
            emit_status(
                &self.app,
                "empty_discarded",
                Some(elapsed),
                Some(if timed_out {
                    "max_duration_silent".into()
                } else {
                    "silent_tap".into()
                }),
                None,
                None,
            );
            return;
        }

        match persist_saved_note(&active, &samples) {
            Ok(()) => {
                drop(active.permit);
                self.gesture
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .mark_stopped();
                emit_status(
                    &self.app,
                    "saved",
                    Some(elapsed),
                    None,
                    Some(active.note_id.clone()),
                    None,
                );
                pipeline::emit_updated(&self.app, &active.note_id, &active.folder);
                self.worker.enqueue(PipelineJob {
                    note_id: active.note_id,
                    folder: active.folder,
                });
            }
            Err(error) => {
                let recovery = crate::portable::app_data_dir(&self.app)
                    .ok()
                    .and_then(|dir| {
                        storage::save_recovery_wav(&dir, &active.note_id, &samples).ok()
                    })
                    .map(|path| path.to_string_lossy().into_owned());
                drop(active.permit);
                self.gesture
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .mark_stopped();
                emit_status(
                    &self.app,
                    "error",
                    Some(elapsed),
                    Some(error),
                    Some(active.note_id),
                    recovery,
                );
            }
        }
    }

    fn reset_gesture_after_failure(&self) {
        self.gesture
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .mark_idle_if_released();
    }

    fn current_root(&self) -> Result<PathBuf, String> {
        let home = self
            .app
            .path()
            .home_dir()
            .map_err(|e| format!("quick_note_home_unavailable:{e}"))?;
        let settings = crate::settings::get_settings(&self.app);
        Ok(storage::resolve_directory(
            settings.quick_note_directory.as_deref(),
            &home,
        ))
    }
}

fn persist_saved_note(active: &ActiveCapture, samples: &[f32]) -> Result<(), String> {
    if !active.folder.starts_with(&active.snapshot_root) {
        return Err("quick_note_snapshot_mismatch".into());
    }
    std::fs::create_dir_all(&active.folder).map_err(|e| format!("quick_note_mkdir_failed:{e}"))?;
    let wav_path = active.folder.join(storage::SOURCE_WAV);
    let audio_sha256 = storage::write_wav(&wav_path, samples)?;
    let manifest = storage::QuickNoteManifest {
        schema_version: storage::SCHEMA_VERSION,
        id: active.note_id.clone(),
        created_at: active.created_at.clone(),
        duration_ms: duration_ms(samples.len()),
        status: "saved".into(),
        failed_step: None,
        error: None,
        audio_sha256: Some(audio_sha256),
        asr_route: None,
        cleanup_route: None,
        title: None,
        note_sha256: None,
        retry_note_file: None,
    };
    storage::write_manifest(&active.folder, &manifest)
}

fn emit_status(
    app: &AppHandle,
    phase: &str,
    duration_ms: Option<u64>,
    message: Option<String>,
    note_id: Option<String>,
    recovery_path: Option<String>,
) {
    let _ = app.emit(
        "quick-note-capture-status",
        QuickNoteCaptureStatus {
            phase: phase.into(),
            duration_ms,
            message,
            note_id,
            recovery_path,
        },
    );
}

fn runtime(app: &AppHandle) -> Result<tauri::State<'_, QuickNoteRuntime>, String> {
    app.try_state::<QuickNoteRuntime>()
        .ok_or_else(|| "quick_note_not_ready".into())
}

pub fn initialize(app: &AppHandle) {
    app.manage(QuickNoteRuntime::new(app.clone()));
}

#[tauri::command]
#[specta::specta]
pub fn quick_note_get_directory_info(app: AppHandle) -> Result<QuickNoteDirectoryInfo, String> {
    let home = app
        .path()
        .home_dir()
        .map_err(|e| format!("quick_note_home_unavailable:{e}"))?;
    let settings = crate::settings::get_settings(&app);
    Ok(storage::directory_info(
        settings.quick_note_directory.as_deref(),
        &home,
    ))
}

#[tauri::command]
#[specta::specta]
pub fn quick_note_set_directory(
    app: AppHandle,
    path: String,
) -> Result<QuickNoteDirectoryInfo, String> {
    let home = app
        .path()
        .home_dir()
        .map_err(|e| format!("quick_note_home_unavailable:{e}"))?;
    let stored = storage::validate_directory_choice(&path, &home)?;
    let mut settings = crate::settings::get_settings(&app);
    settings.quick_note_directory = stored;
    crate::settings::write_settings(&app, settings);
    quick_note_get_directory_info(app)
}

#[tauri::command]
#[specta::specta]
pub fn quick_note_list_entries(app: AppHandle) -> Result<Vec<QuickNoteEntrySummary>, String> {
    storage::list_entries(&runtime(&app)?.current_root()?)
}

#[tauri::command]
#[specta::specta]
pub fn quick_note_get_entry_detail(
    app: AppHandle,
    note_id: String,
) -> Result<QuickNoteEntryDetail, String> {
    storage::entry_detail(&runtime(&app)?.current_root()?, &note_id)
}

#[tauri::command]
#[specta::specta]
pub fn quick_note_retry_entry(app: AppHandle, note_id: String) -> Result<(), String> {
    let runtime = runtime(&app)?;
    let root = runtime.current_root()?;
    let folder = storage::find_note_folder(&root, &note_id)?;
    runtime.worker.enqueue(PipelineJob { note_id, folder });
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub fn quick_note_delete_entry(app: AppHandle, note_id: String) -> Result<(), String> {
    storage::delete_entry(&runtime(&app)?.current_root()?, &note_id)
}

#[tauri::command]
#[specta::specta]
pub fn quick_note_open_entry_folder(app: AppHandle, note_id: String) -> Result<(), String> {
    let folder = storage::find_note_folder(&runtime(&app)?.current_root()?, &note_id)?;
    app.opener()
        .open_path(folder.to_string_lossy().as_ref(), None::<String>)
        .map_err(|e| format!("quick_note_open_failed:{e}"))
}

#[tauri::command]
#[specta::specta]
pub fn quick_note_open_root_folder(app: AppHandle) -> Result<(), String> {
    let root = runtime(&app)?.current_root()?;
    if !root.exists() {
        std::fs::create_dir_all(&root).map_err(|e| format!("quick_note_mkdir_failed:{e}"))?;
    }
    app.opener()
        .open_path(root.to_string_lossy().as_ref(), None::<String>)
        .map_err(|e| format!("quick_note_open_failed:{e}"))
}

#[tauri::command]
#[specta::specta]
pub fn quick_note_start_recording(app: AppHandle) -> Result<(), String> {
    runtime(&app)?.start_from_ui()
}

#[tauri::command]
#[specta::specta]
pub fn quick_note_stop_recording(app: AppHandle) -> Result<(), String> {
    runtime(&app)?.stop_from_ui()
}
