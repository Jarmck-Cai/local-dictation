//! Background Quick Note processing: whole-file `/v1/dictate`, optional
//! `POST /v1/notes/cleanup`, and local SenseVoice fallback. Never uses the
//! live WebSocket, dictation history, or clipboard.

use super::storage::{
    self, write_asr_if_absent, write_manifest, write_note_protecting_edits, QuickNoteManifest,
    ASR_TXT, SOURCE_WAV,
};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use tauri::{AppHandle, Emitter, Manager};

const MAX_WAV_CHUNK_BYTES: usize = 14 * 1024 * 1024;
const WAV_HEADER_BYTES: usize = 44;
const BYTES_PER_SAMPLE: usize = 2;
const NOTE_CLEANUP_TIMEOUT_MS: u64 = 45_000;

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

#[derive(Debug, Clone)]
pub struct PipelineJob {
    pub note_id: String,
    pub folder: PathBuf,
}

pub struct PipelineWorker {
    tx: Sender<PipelineJob>,
}

impl PipelineWorker {
    pub fn start(app: AppHandle) -> Self {
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("quick-note-pipeline".into())
            .spawn(move || worker_loop(app, rx))
            .expect("quick note pipeline thread");
        Self { tx }
    }

    pub fn enqueue(&self, job: PipelineJob) {
        let _ = self.tx.send(job);
    }
}

fn worker_loop(app: AppHandle, rx: Receiver<PipelineJob>) {
    while let Ok(job) = rx.recv() {
        if let Err(error) = process_job(&app, &job) {
            log::warn!("Quick note {} pipeline failed: {error}", job.note_id);
        }
        emit_updated(&app, &job.note_id, &job.folder);
    }
}

pub fn emit_updated(app: &AppHandle, note_id: &str, folder: &Path) {
    let status = storage::read_manifest(folder)
        .map(|manifest| manifest.status)
        .unwrap_or_else(|_| "failed".into());
    let _ = app.emit(
        "quick-note-updated",
        serde_json::json!({ "note_id": note_id, "status": status }),
    );
}

pub fn process_job(app: &AppHandle, job: &PipelineJob) -> Result<(), String> {
    let mut manifest = storage::read_manifest(&job.folder)?;
    if manifest.status == "complete" {
        return Ok(());
    }
    if needs_transcribe(&job.folder, &manifest) {
        transcribe_step(app, &job.folder, &mut manifest)?;
    }
    if manifest.status == "failed" && manifest.failed_step.as_deref() == Some("transcribe") {
        return Ok(());
    }
    cleanup_step(app, &job.folder, &mut manifest)?;
    Ok(())
}

fn needs_transcribe(folder: &Path, manifest: &QuickNoteManifest) -> bool {
    let asr = folder.join(ASR_TXT);
    if asr.is_file() {
        let text = std::fs::read_to_string(&asr).unwrap_or_default();
        if !text.trim().is_empty() {
            return false;
        }
    }
    matches!(
        manifest.status.as_str(),
        "saved" | "transcribing" | "failed" | "transcribed"
    ) && manifest.failed_step.as_deref() != Some("note_cleanup")
        || !asr.is_file()
}

fn transcribe_step(
    app: &AppHandle,
    folder: &Path,
    manifest: &mut QuickNoteManifest,
) -> Result<(), String> {
    manifest.status = "transcribing".into();
    manifest.failed_step = None;
    manifest.error = None;
    write_manifest(folder, manifest)?;

    let wav_path = folder.join(SOURCE_WAV);
    let samples = storage::read_wav_samples(&wav_path)?;
    match transcribe_samples(app, &samples) {
        Ok((text, route)) => {
            write_asr_if_absent(folder, &text)?;
            manifest.status = "transcribed".into();
            manifest.asr_route = Some(route);
            manifest.failed_step = None;
            manifest.error = None;
            write_manifest(folder, manifest)
        }
        Err(error) => {
            manifest.status = "failed".into();
            manifest.failed_step = Some("transcribe".into());
            manifest.error = Some(sanitize_error(&error));
            write_manifest(folder, manifest)?;
            Err(error)
        }
    }
}

fn transcribe_samples(app: &AppHandle, samples: &[f32]) -> Result<(String, String), String> {
    let settings = crate::settings::get_settings(app);
    let cloud_first = settings.recognition_mode == crate::settings::RecognitionMode::CloudFirst;
    if cloud_first {
        match tauri::async_runtime::block_on(crate::cloud_gateway::quick_note_dictate_raw(
            app, samples,
        )) {
            Ok(text) if !text.trim().is_empty() => return Ok((text, "cloud_batch".into())),
            Ok(_) => log::warn!("Quick note cloud dictate returned empty text"),
            Err(reason) => log::warn!("Quick note cloud dictate failed: {reason}"),
        }
    }
    local_transcribe(app, samples).map(|text| (text, "local_sensevoice".into()))
}

fn local_transcribe(app: &AppHandle, samples: &[f32]) -> Result<String, String> {
    let manager = app
        .try_state::<Arc<crate::managers::transcription::TranscriptionManager>>()
        .ok_or_else(|| "local_model_unavailable".to_string())?;
    manager.initiate_model_load();
    manager
        .transcribe_meeting(samples.to_vec())
        .map_err(|e| format!("local_transcribe_failed:{e}"))
}

fn cleanup_step(
    app: &AppHandle,
    folder: &Path,
    manifest: &mut QuickNoteManifest,
) -> Result<(), String> {
    let asr = std::fs::read_to_string(folder.join(ASR_TXT)).unwrap_or_default();
    if asr.trim().is_empty() {
        manifest.status = "failed".into();
        manifest.failed_step = Some("transcribe".into());
        manifest.error = Some("empty_transcript".into());
        write_manifest(folder, manifest)?;
        return Ok(());
    }

    if plain_cleanup_requested(app) {
        let markdown = render_plain_note(manifest, &asr);
        return finish_note(folder, manifest, &markdown, "plain");
    }

    manifest.status = "noting".into();
    write_manifest(folder, manifest)?;

    let request = NoteCleanupRequest {
        raw_text: asr.clone(),
        language: Some(crate::settings::get_settings(app).selected_language),
        hint_terms: Some(crate::vocabulary::active_hint_terms(app, 24)),
        duration_ms: Some(manifest.duration_ms),
        recorded_at: Some(manifest.created_at.clone()),
    };

    match tauri::async_runtime::block_on(crate::cloud_gateway::quick_note_cleanup(app, &request)) {
        Ok(response) => {
            let markdown = render_cleaned_note(manifest, &response);
            manifest.title = Some(response.title.clone());
            finish_note(
                folder,
                manifest,
                &markdown,
                if response.fallback_used {
                    "cloud_fallback"
                } else {
                    "cloud"
                },
            )
        }
        Err(error) => {
            manifest.status = "failed".into();
            manifest.failed_step = Some("note_cleanup".into());
            manifest.error = Some(sanitize_error(&error));
            write_manifest(folder, manifest)?;
            Err(error)
        }
    }
}

fn finish_note(
    folder: &Path,
    manifest: &mut QuickNoteManifest,
    markdown: &str,
    route: &str,
) -> Result<(), String> {
    let now = chrono::Local::now();
    let (hash, retry_file) = write_note_protecting_edits(folder, manifest, markdown, now)?;
    if retry_file.is_none() {
        manifest.note_sha256 = Some(hash);
        if manifest.title.is_none() {
            manifest.title = title_from_markdown(markdown);
        }
    }
    manifest.retry_note_file = retry_file;
    manifest.cleanup_route = Some(route.into());
    manifest.status = "complete".into();
    manifest.failed_step = None;
    manifest.error = None;
    write_manifest(folder, manifest)
}

fn plain_cleanup_requested(app: &AppHandle) -> bool {
    crate::settings::get_settings(app).recognition_mode
        == crate::settings::RecognitionMode::LocalOnly
}

pub fn render_cleaned_note(manifest: &QuickNoteManifest, response: &NoteCleanupResponse) -> String {
    render_note(
        manifest,
        "cleaned",
        &response.title,
        &response.faithful_markdown,
        &response.ai_notes_markdown,
    )
}

pub fn render_plain_note(manifest: &QuickNoteManifest, asr: &str) -> String {
    let title = first_sentence(asr);
    render_note(manifest, "plain", &title, asr, "")
}

fn render_note(
    manifest: &QuickNoteManifest,
    cleanup_mode: &str,
    title: &str,
    faithful: &str,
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
    out.push_str("## 忠实整理\n\n");
    out.push_str(faithful.trim());
    out.push('\n');
    if !ai_notes.trim().is_empty() {
        out.push_str("\n## AI 理解与疑问\n\n");
        out.push_str(ai_notes.trim());
        out.push('\n');
    }
    out
}

fn title_from_markdown(markdown: &str) -> Option<String> {
    markdown.lines().find_map(|line| {
        line.strip_prefix("# ")
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .map(str::to_string)
    })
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

/// Test helper: apply retry protection without a live gateway.
pub fn retry_write_note_for_test(
    folder: &Path,
    manifest: &QuickNoteManifest,
    markdown: &str,
) -> Result<(String, Option<String>), String> {
    write_note_protecting_edits(folder, manifest, markdown, chrono::Local::now())
}
