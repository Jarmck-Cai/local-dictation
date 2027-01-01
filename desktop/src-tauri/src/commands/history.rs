use crate::managers::{
    history::{HistoryEntry, HistoryManager, HistorySearchPage, PaginatedHistory},
    history_audio::{
        history_retry_route, retry_should_overwrite, HistoryRetryRoute, AUDIO_EXPIRED,
        EMPTY_TRANSCRIPTION, GATEWAY_UNAVAILABLE,
    },
    transcription::TranscriptionManager,
};
use crate::settings::get_settings;
use serde::{Deserialize, Serialize};
use specta::Type;
use std::path::PathBuf;
use std::sync::Arc;
use tauri::{AppHandle, State};

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
pub struct HistoryRetryResult {
    pub entry: HistoryEntry,
    /// `"cloud"` after a successful `/v1/dictate` batch retry, `"local"` in local-only mode.
    pub engine: String,
    /// True when recognition succeeded but cleanup kept the raw transcript.
    pub cleanup_fallback: bool,
    pub cleanup_reason: Option<String>,
}

#[tauri::command]
#[specta::specta]
pub async fn search_history_entries(
    history_manager: State<'_, Arc<HistoryManager>>,
    cursor: Option<i64>,
    limit: Option<usize>,
    query: Option<String>,
    anchor_id: Option<i64>,
) -> Result<HistorySearchPage, String> {
    history_manager
        .search_history_entries(cursor, limit, query, anchor_id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
pub async fn get_history_entries(
    _app: AppHandle,
    history_manager: State<'_, Arc<HistoryManager>>,
    cursor: Option<i64>,
    limit: Option<usize>,
) -> Result<PaginatedHistory, String> {
    history_manager
        .get_history_entries(cursor, limit)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
pub async fn toggle_history_entry_saved(
    _app: AppHandle,
    history_manager: State<'_, Arc<HistoryManager>>,
    id: i64,
) -> Result<(), String> {
    history_manager
        .toggle_saved_status(id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
pub async fn get_audio_file_path(
    _app: AppHandle,
    history_manager: State<'_, Arc<HistoryManager>>,
    file_name: String,
) -> Result<String, String> {
    let path = history_manager.get_audio_file_path(&file_name);
    path.to_str()
        .ok_or_else(|| "Invalid file path".to_string())
        .map(|s| s.to_string())
}

#[tauri::command]
#[specta::specta]
pub async fn export_history_entry_audio(
    history_manager: State<'_, Arc<HistoryManager>>,
    id: i64,
    destination: String,
) -> Result<(), String> {
    let entry = history_manager
        .get_entry_by_id(id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("History entry {} not found", id))?;

    history_manager
        .export_entry_wav(&entry.file_name, PathBuf::from(destination).as_path())
        .map_err(|code| code.to_string())
}

#[tauri::command]
#[specta::specta]
pub async fn delete_history_entry(
    _app: AppHandle,
    history_manager: State<'_, Arc<HistoryManager>>,
    id: i64,
) -> Result<(), String> {
    history_manager
        .delete_entry(id)
        .await
        .map_err(|e| e.to_string())
}

async fn load_history_wav_samples(
    history_manager: &HistoryManager,
    file_name: &str,
) -> Result<Vec<f32>, String> {
    let audio_path = history_manager
        .resolve_entry_wav(file_name)
        .map_err(|code| code.to_string())?;
    let samples = crate::audio_toolkit::read_wav_samples(&audio_path)
        .map_err(|_| AUDIO_EXPIRED.to_string())?;
    if samples.is_empty() {
        return Err("empty_audio".to_string());
    }
    Ok(samples)
}

fn persist_retry_result(
    history_manager: &HistoryManager,
    id: i64,
    transcription_text: String,
    post_processed_text: Option<String>,
    post_process_prompt: Option<String>,
    engine: &str,
    cleanup_fallback: bool,
    cleanup_reason: Option<String>,
) -> Result<HistoryRetryResult, String> {
    if !retry_should_overwrite(&transcription_text) {
        return Err(EMPTY_TRANSCRIPTION.to_string());
    }
    let entry = history_manager
        .update_transcription(
            id,
            transcription_text,
            post_processed_text,
            post_process_prompt,
        )
        .map_err(|e| e.to_string())?;
    Ok(HistoryRetryResult {
        entry,
        engine: engine.to_string(),
        cleanup_fallback,
        cleanup_reason,
    })
}

#[tauri::command]
#[specta::specta]
pub async fn retry_history_entry_transcription(
    app: AppHandle,
    history_manager: State<'_, Arc<HistoryManager>>,
    transcription_manager: State<'_, Arc<TranscriptionManager>>,
    id: i64,
) -> Result<HistoryRetryResult, String> {
    let entry = history_manager
        .get_entry_by_id(id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("History entry {} not found", id))?;

    let samples = load_history_wav_samples(&history_manager, &entry.file_name).await?;
    let settings = get_settings(&app);
    let mut cleanup_session = crate::dictation_cleanup::capture_session(&app);
    cleanup_session.suppress_ui_status();
    let mut gateway_session = crate::cloud_gateway::capture_session(&app, &cleanup_session);
    let route = history_retry_route(settings.recognition_mode, gateway_session.is_active());

    match route {
        HistoryRetryRoute::CloudUnavailable => {
            log::warn!(
                "History retry {} refused: cloud-first mode but gateway is not configured",
                id
            );
            Err(GATEWAY_UNAVAILABLE.to_string())
        }
        HistoryRetryRoute::CloudBatch => {
            // Never start the live WebSocket: retry must re-upload the complete WAV
            // through the batch `/v1/dictate` path, including language, strength,
            // natural paragraphs, hint terms, and cleanup guardrails.
            match crate::cloud_gateway::dictate_with_session(
                &app,
                &mut gateway_session,
                &samples,
                &cleanup_session,
            )
            .await
            {
                Ok(processed) => {
                    let (cleanup_fallback, cleanup_reason) =
                        crate::managers::history_audio::retry_cleanup_fallback(
                            processed.post_process_requested,
                            &processed.cleanup_outcome,
                        );
                    persist_retry_result(
                        &history_manager,
                        id,
                        processed.raw_text,
                        processed.post_processed_text,
                        processed.post_process_prompt,
                        "cloud",
                        cleanup_fallback,
                        cleanup_reason,
                    )
                }
                Err(reason) => {
                    log::warn!(
                        "History retry {} cloud batch failed ({reason}); original record kept",
                        id
                    );
                    Err(reason.to_string())
                }
            }
        }
        HistoryRetryRoute::LocalOnly => {
            transcription_manager.initiate_model_load();

            let tm = Arc::clone(&transcription_manager);
            let transcription =
                tauri::async_runtime::spawn_blocking(move || tm.transcribe(samples))
                    .await
                    .map_err(|e| format!("Transcription task panicked: {}", e))?
                    .map_err(|e| e.to_string())?;

            if !retry_should_overwrite(&transcription) {
                return Err(EMPTY_TRANSCRIPTION.to_string());
            }

            let processed =
                crate::actions::process_with_session(&app, &transcription, &cleanup_session, true)
                    .await;
            let (cleanup_fallback, cleanup_reason) =
                crate::managers::history_audio::retry_cleanup_fallback(
                    processed.post_process_requested,
                    &processed.cleanup_outcome,
                );
            persist_retry_result(
                &history_manager,
                id,
                transcription,
                processed.post_processed_text,
                processed.post_process_prompt,
                "local",
                cleanup_fallback,
                cleanup_reason,
            )
        }
    }
}

#[tauri::command]
#[specta::specta]
pub async fn update_history_limit(
    app: AppHandle,
    history_manager: State<'_, Arc<HistoryManager>>,
    limit: usize,
) -> Result<(), String> {
    let mut settings = crate::settings::get_settings(&app);
    settings.history_limit = limit;
    crate::settings::write_settings(&app, settings);

    history_manager
        .cleanup_old_entries()
        .map_err(|e| e.to_string())?;

    Ok(())
}

#[tauri::command]
#[specta::specta]
pub async fn update_recording_retention_period(
    app: AppHandle,
    history_manager: State<'_, Arc<HistoryManager>>,
    period: String,
) -> Result<(), String> {
    use crate::settings::RecordingRetentionPeriod;

    let retention_period = match period.as_str() {
        "never" => RecordingRetentionPeriod::Never,
        "preserve_limit" => RecordingRetentionPeriod::PreserveLimit,
        "days3" => RecordingRetentionPeriod::Days3,
        "weeks2" => RecordingRetentionPeriod::Weeks2,
        "months3" => RecordingRetentionPeriod::Months3,
        _ => return Err(format!("Invalid retention period: {}", period)),
    };

    let mut settings = crate::settings::get_settings(&app);
    settings.recording_retention_period = retention_period;
    crate::settings::write_settings(&app, settings);

    history_manager
        .cleanup_old_entries()
        .map_err(|e| e.to_string())?;

    Ok(())
}
