use super::trial_lifecycle::{Close, Trial};
use crate::TranscriptionCoordinator;
use std::sync::{Mutex, MutexGuard};
use tauri::{AppHandle, Emitter, Manager};

const BINDING_PREFIX: &str = "mac-onboarding-trial-";
static STATE: std::sync::LazyLock<Mutex<Trial>> =
    std::sync::LazyLock::new(|| Mutex::new(Trial::default()));

fn state() -> MutexGuard<'static, Trial> {
    STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(crate) fn binding_id(token: u32) -> String {
    format!("{BINDING_PREFIX}{token}")
}

pub(crate) fn binding_token(binding: &str) -> Option<u32> {
    binding.strip_prefix(BINDING_PREFIX)?.parse().ok()
}

pub(crate) fn token() -> Option<u32> {
    state().token()
}

pub(crate) fn claim_start(app: &AppHandle, token: Option<u32>) -> bool {
    match token {
        Some(token) => main_window_focused(app) && state().start(token),
        None => state().token().is_none(),
    }
}

fn main_window_focused(app: &AppHandle) -> bool {
    app.get_webview_window("main")
        .is_some_and(|window| window.is_focused().unwrap_or(false))
}

pub(crate) fn started(app: &AppHandle, token: u32) {
    let cancelled = state().started(token);
    if cancelled {
        cancel_capture(app, token);
    }
}

pub(crate) fn start_failed(app: &AppHandle, token: u32) {
    if state().start_failed(token) {
        emit(app, token, "failed", None);
    }
}

pub(crate) fn listening(token: u32) -> bool {
    state().listening(token)
}

pub(crate) fn running(token: u32) -> bool {
    state().running(token)
}

pub(crate) fn emit(app: &AppHandle, token: u32, phase: &str, text: Option<String>) {
    let _ = app.emit_to(
        "main",
        "mac-onboarding-trial",
        serde_json::json!({ "token": token, "phase": phase, "text": text }),
    );
}

pub(crate) fn finish(app: &AppHandle, token: u32, phase: &str, text: Option<String>) {
    if state().complete(token) {
        emit(app, token, phase, text);
    }
}

pub(crate) fn arm(app: &AppHandle) -> Result<u32, String> {
    if !super::in_progress(app) {
        return Err("trial_unavailable".into());
    }
    if !main_window_focused(app)
        || !crate::input::macos_accessibility_granted()
        || !app
            .try_state::<TranscriptionCoordinator>()
            .is_some_and(|coordinator| coordinator.current_recording_id().is_none())
    {
        return Err("trial_unavailable".into());
    }
    state().arm().ok_or_else(|| "trial_unavailable".into())
}

pub(crate) fn close(app: &AppHandle, token: u32) {
    let close = state().close(token);
    if close == Some(Close::Cancel) {
        cancel_capture(app, token);
    }
}

fn cancel_capture(app: &AppHandle, token: u32) {
    crate::utils::cancel_current_operation(app);
    state().end_close(token);
}

/// UI window callbacks never wait for audio shutdown on the main thread.
pub(crate) fn leave_window(app: &AppHandle) {
    if let Some(token) = token() {
        let close = state().close(token);
        if close == Some(Close::Cancel) {
            let app = app.clone();
            tauri::async_runtime::spawn_blocking(move || cancel_capture(&app, token));
        }
        emit(app, token, "closed", None);
    }
}
