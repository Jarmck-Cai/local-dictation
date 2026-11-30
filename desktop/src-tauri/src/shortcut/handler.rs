//! Shared shortcut event handling logic
//!
//! This module contains the common logic for handling shortcut events,
//! used by both the Tauri and handy-keys implementations.

use log::warn;
use tauri::Emitter;
use tauri::{AppHandle, Manager};

use crate::actions::ACTION_MAP;
use crate::settings::get_settings;
use crate::transcription_coordinator::is_transcribe_binding;
use crate::TranscriptionCoordinator;

#[path = "press_latch.rs"]
mod press_latch;
static CLOUD_PRESS: press_latch::PressLatch = press_latch::PressLatch::new();

/// Handle a shortcut event from either implementation.
///
/// This function contains the shared logic for:
/// - Looking up the action in ACTION_MAP
/// - Handling the cancel binding (only fires when recording)
/// - Routing transcribe bindings to the coordinator, which applies the
///   configured activation mode (toggle / push-to-talk / hold-or-toggle)
///
/// # Arguments
/// * `app` - The Tauri app handle
/// * `binding_id` - The ID of the binding (e.g., "transcribe", "cancel")
/// * `hotkey_string` - The string representation of the hotkey
/// * `is_pressed` - Whether this is a key press (true) or release (false)
pub fn handle_shortcut_event(
    app: &AppHandle,
    binding_id: &str,
    hotkey_string: &str,
    is_pressed: bool,
) {
    #[cfg(target_os = "macos")]
    if let Some(token) = crate::mac_onboarding::trial::token() {
        if binding_id == "transcribe" {
            if let Some(coordinator) = app.try_state::<TranscriptionCoordinator>() {
                let settings = get_settings(app);
                coordinator.send_input(
                    &crate::mac_onboarding::trial::binding_id(token),
                    hotkey_string,
                    is_pressed,
                    settings.shortcut_activation,
                    std::time::Duration::from_millis(settings.hold_threshold_ms),
                );
            }
        }
        if binding_id != "cancel" {
            return;
        }
    }
    if binding_id == "toggle_cloud" {
        if CLOUD_PRESS.update(is_pressed)
            && crate::dictation_cleanup::toggle_dictation_cloud(app.clone()).is_err()
        {
            warn!("Could not change cloud cleanup pause state");
        }
        return;
    }
    if binding_id == "paste_latest_result" {
        crate::manual_paste::handle_shortcut(app, is_pressed);
        return;
    }
    if binding_id == "copy_latest_result" {
        if is_pressed {
            let copied = crate::clipboard::copy_latest_result(app.clone(), app.state()).is_ok();
            let _ = app.emit("dictation-copy-result", copied);
        }
        return;
    }
    let settings = get_settings(app);

    // Transcribe bindings are handled by the coordinator.
    if is_transcribe_binding(binding_id) {
        if let Some(coordinator) = app.try_state::<TranscriptionCoordinator>() {
            coordinator.send_input(
                binding_id,
                hotkey_string,
                is_pressed,
                settings.shortcut_activation,
                std::time::Duration::from_millis(settings.hold_threshold_ms),
            );
        } else {
            warn!("TranscriptionCoordinator is not initialized");
        }
        return;
    }

    let Some(action) = ACTION_MAP.get(binding_id) else {
        warn!(
            "No action defined in ACTION_MAP for shortcut ID '{}'. Shortcut: '{}', Pressed: {}",
            binding_id, hotkey_string, is_pressed
        );
        return;
    };

    // This binding is registered only while a dictation task is active,
    // including recognition and cleanup after the microphone has closed.
    if binding_id == "cancel" {
        if is_pressed {
            action.start(app, binding_id, hotkey_string);
        }
        return;
    }

    // Remaining bindings (e.g. "test") use simple start/stop on press/release.
    if is_pressed {
        action.start(app, binding_id, hotkey_string);
    } else {
        action.stop(app, binding_id, hotkey_string);
    }
}
