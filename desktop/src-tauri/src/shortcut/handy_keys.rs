//! Handy-keys based keyboard shortcut implementation
//!
//! This module provides an alternative to Tauri's global-shortcut plugin
//! using the handy-keys library for more control over keyboard events.
//!
//! ## Architecture
//!
//! The implementation uses a dedicated manager thread that owns a single
//! `KeyboardListener` (the same blocking listener `HotkeyManager` uses):
//!
//! ```text
//! ┌─────────────────┐     commands      ┌──────────────────────┐
//! │   Main Thread   │ ───────────────▶ │   Manager Thread     │
//! │                 │   (via channel)   │                      │
//! │ - register()    │                   │ - owns listener      │
//! │ - unregister()  │                   │ - matches hotkeys    │
//! └─────────────────┘                   │ - recording emit     │
//!                                       └──────────────────────┘
//! ```
//!
//! This design ensures thread-safety since the listener is only accessed
//! from a single thread. Commands (register/unregister) are sent via an mpsc
//! channel and responses are synchronously awaited.
//!
//! ## Recording Mode
//!
//! Recording reuses the same listener. While recording, raw `KeyEvent`s are
//! converted to `FrontendKeyEvent` and emitted as `handy-keys-event`. A second
//! `KeyboardListener` is never created.

use handy_keys::{BlockingHotkeys, Hotkey, KeyEvent, KeyboardListener};
use log::{debug, error, info, warn};
use serde::Serialize;
use specta::Type;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};

use crate::settings::{self, get_settings, ShortcutBinding};

use super::handler::handle_shortcut_event;

const EVENT_POLL_TIMEOUT: Duration = Duration::from_millis(10);

/// Commands that can be sent to the hotkey manager thread
enum ManagerCommand {
    Register {
        binding_id: String,
        hotkey_string: String,
        response: Sender<Result<(), String>>,
    },
    Unregister {
        binding_id: String,
        response: Sender<Result<(), String>>,
    },
    Shutdown,
}

#[derive(Clone)]
struct RegisteredBinding {
    hotkey: Hotkey,
    hotkey_string: String,
}

/// Hotkey matcher that mirrors `handy_keys::HotkeyManager` press/release rules.
struct HotkeyMatcher {
    bindings: HashMap<String, RegisteredBinding>,
    pressed: HashSet<String>,
}

impl HotkeyMatcher {
    fn new() -> Self {
        Self {
            bindings: HashMap::new(),
            pressed: HashSet::new(),
        }
    }

    fn register(
        &mut self,
        binding_id: &str,
        hotkey: Hotkey,
        hotkey_string: String,
    ) -> Result<(), String> {
        for existing in self.bindings.values() {
            if existing.hotkey == hotkey {
                return Err(format!(
                    "Failed to register hotkey: Hotkey already registered: {}",
                    hotkey
                ));
            }
        }
        self.bindings.insert(
            binding_id.to_string(),
            RegisteredBinding {
                hotkey,
                hotkey_string,
            },
        );
        Ok(())
    }

    fn unregister(&mut self, binding_id: &str) -> Option<Hotkey> {
        self.pressed.remove(binding_id);
        self.bindings
            .remove(binding_id)
            .map(|binding| binding.hotkey)
    }

    fn process_event(&mut self, event: &KeyEvent) -> Vec<(String, String, bool)> {
        let mut results = Vec::new();

        if event.is_key_down {
            let to_press: Vec<String> = self
                .bindings
                .iter()
                .filter(|(id, binding)| {
                    binding.hotkey.modifiers.matches(event.modifiers)
                        && binding.hotkey.key == event.key
                        && !self.pressed.contains(*id)
                })
                .map(|(id, _)| id.clone())
                .collect();

            for id in to_press {
                if let Some(binding) = self.bindings.get(&id) {
                    self.pressed.insert(id.clone());
                    results.push((id, binding.hotkey_string.clone(), true));
                }
            }
        } else {
            let to_release: Vec<String> = self
                .bindings
                .iter()
                .filter(|(id, binding)| {
                    self.pressed.contains(*id)
                        && ((event.key.is_some() && binding.hotkey.key == event.key)
                            || (event.key.is_none()
                                && !binding.hotkey.modifiers.matches(event.modifiers)))
                })
                .map(|(id, _)| id.clone())
                .collect();

            for id in to_release {
                if let Some(binding) = self.bindings.get(&id) {
                    self.pressed.remove(&id);
                    results.push((id, binding.hotkey_string.clone(), false));
                }
            }
        }

        results
    }
}

/// State for the handy-keys shortcut manager
pub struct HandyKeysState {
    /// Channel to send commands to the manager thread (wrapped in Mutex for Sync)
    command_sender: Mutex<Sender<ManagerCommand>>,
    /// Handle to the manager thread (wrapped in Mutex for Sync, allows proper join on drop)
    thread_handle: Mutex<Option<JoinHandle<()>>>,
    /// Flag indicating if we're in recording mode
    is_recording: Arc<AtomicBool>,
    /// The binding ID being recorded (if any)
    recording_binding_id: Mutex<Option<String>>,
}

/// Key event sent to frontend during recording mode
#[derive(Debug, Clone, Serialize, Type)]
pub struct FrontendKeyEvent {
    /// Currently pressed modifier keys
    pub modifiers: Vec<String>,
    /// The key that was pressed (if any)
    pub key: Option<String>,
    /// Whether this is a key down event
    pub is_key_down: bool,
    /// The full hotkey string (e.g., "option+space")
    pub hotkey_string: String,
}

fn frontend_event_from_key(key_event: &KeyEvent) -> FrontendKeyEvent {
    FrontendKeyEvent {
        modifiers: modifiers_to_strings(key_event.modifiers),
        key: key_event.key.map(|k| k.to_string().to_lowercase()),
        is_key_down: key_event.is_key_down,
        hotkey_string: key_event
            .as_hotkey()
            .map(|h| h.to_handy_string())
            .unwrap_or_default(),
    }
}

impl HandyKeysState {
    /// Create a new HandyKeysState
    pub fn new(app: AppHandle) -> Result<Self, String> {
        let (cmd_tx, cmd_rx) = mpsc::channel::<ManagerCommand>();
        let is_recording = Arc::new(AtomicBool::new(false));

        // Start the manager thread
        let app_clone = app.clone();
        let recording_flag = Arc::clone(&is_recording);
        let thread_handle = thread::spawn(move || {
            Self::manager_thread(cmd_rx, app_clone, recording_flag);
        });

        Ok(Self {
            command_sender: Mutex::new(cmd_tx),
            thread_handle: Mutex::new(Some(thread_handle)),
            is_recording,
            recording_binding_id: Mutex::new(None),
        })
    }

    /// The main manager thread - owns the KeyboardListener and processes commands
    fn manager_thread(
        cmd_rx: Receiver<ManagerCommand>,
        app: AppHandle,
        is_recording: Arc<AtomicBool>,
    ) {
        info!("handy-keys manager thread started");

        let blocking_hotkeys: BlockingHotkeys = Arc::new(Mutex::new(HashSet::new()));
        let listener = match KeyboardListener::new_with_blocking(blocking_hotkeys.clone()) {
            Ok(listener) => listener,
            Err(e) => {
                error!("Failed to create keyboard listener: {}", e);
                return;
            }
        };

        let mut matcher = HotkeyMatcher::new();

        loop {
            let mut shutdown = false;
            loop {
                match cmd_rx.try_recv() {
                    Ok(cmd) => {
                        if Self::handle_command(cmd, &mut matcher, &blocking_hotkeys) {
                            info!("handy-keys manager thread shutting down");
                            shutdown = true;
                            break;
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        info!("Command channel disconnected, shutting down");
                        shutdown = true;
                        break;
                    }
                }
            }
            if shutdown {
                break;
            }

            match listener.recv_timeout(EVENT_POLL_TIMEOUT) {
                Ok(key_event) => {
                    if is_recording.load(Ordering::SeqCst) {
                        let frontend_event = frontend_event_from_key(&key_event);
                        debug!(
                            "handy-keys recording event: down={} hotkey_len={}",
                            frontend_event.is_key_down,
                            frontend_event.hotkey_string.len()
                        );
                        if let Err(e) = app.emit("handy-keys-event", &frontend_event) {
                            error!("Failed to emit key event: {}", e);
                        }
                    } else {
                        let matches = matcher.process_event(&key_event);
                        for (binding_id, hotkey_string, is_pressed) in matches {
                            debug!(
                                "handy-keys event: binding={}, hotkey={}, state={}",
                                binding_id,
                                hotkey_string,
                                if is_pressed { "Pressed" } else { "Released" }
                            );
                            handle_shortcut_event(&app, &binding_id, &hotkey_string, is_pressed);
                        }
                    }
                }
                Err(handy_keys::Error::Timeout) => {}
                Err(e) => {
                    warn!("handy-keys keyboard listener stopped: {}", e);
                    break;
                }
            }
        }

        info!("handy-keys manager thread stopped");
    }

    /// Returns true when the manager thread should exit.
    fn handle_command(
        cmd: ManagerCommand,
        matcher: &mut HotkeyMatcher,
        blocking_hotkeys: &BlockingHotkeys,
    ) -> bool {
        match cmd {
            ManagerCommand::Register {
                binding_id,
                hotkey_string,
                response,
            } => {
                let result =
                    Self::do_register(matcher, blocking_hotkeys, &binding_id, &hotkey_string);
                let _ = response.send(result);
                false
            }
            ManagerCommand::Unregister {
                binding_id,
                response,
            } => {
                let result = Self::do_unregister(matcher, blocking_hotkeys, &binding_id);
                let _ = response.send(result);
                false
            }
            ManagerCommand::Shutdown => true,
        }
    }

    /// Register a hotkey
    fn do_register(
        matcher: &mut HotkeyMatcher,
        blocking_hotkeys: &BlockingHotkeys,
        binding_id: &str,
        hotkey_string: &str,
    ) -> Result<(), String> {
        let hotkey: Hotkey = hotkey_string
            .parse()
            .map_err(|e| format!("Failed to parse hotkey '{}': {}", hotkey_string, e))?;

        matcher.register(binding_id, hotkey, hotkey_string.to_string())?;

        if let Ok(mut blocking) = blocking_hotkeys.lock() {
            blocking.insert(hotkey);
        }

        debug!(
            "Registered handy-keys shortcut: {} -> {:?}",
            binding_id, hotkey
        );
        Ok(())
    }

    /// Unregister a hotkey
    fn do_unregister(
        matcher: &mut HotkeyMatcher,
        blocking_hotkeys: &BlockingHotkeys,
        binding_id: &str,
    ) -> Result<(), String> {
        if let Some(hotkey) = matcher.unregister(binding_id) {
            if let Ok(mut blocking) = blocking_hotkeys.lock() {
                blocking.remove(&hotkey);
            }
            debug!("Unregistered handy-keys shortcut: {}", binding_id);
        }
        Ok(())
    }

    /// Register a shortcut binding
    pub fn register(&self, binding: &ShortcutBinding) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        self.command_sender
            .lock()
            .map_err(|_| "Failed to lock command_sender")?
            .send(ManagerCommand::Register {
                binding_id: binding.id.clone(),
                hotkey_string: binding.current_binding.clone(),
                response: tx,
            })
            .map_err(|_| "Failed to send register command")?;

        rx.recv()
            .map_err(|_| "Failed to receive register response")?
    }

    /// Unregister a shortcut binding
    pub fn unregister(&self, binding: &ShortcutBinding) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        self.command_sender
            .lock()
            .map_err(|_| "Failed to lock command_sender")?
            .send(ManagerCommand::Unregister {
                binding_id: binding.id.clone(),
                response: tx,
            })
            .map_err(|_| "Failed to send unregister command")?;

        rx.recv()
            .map_err(|_| "Failed to receive unregister response")?
    }

    /// Start recording mode for a specific binding
    pub fn start_recording(&self, _app: &AppHandle, binding_id: String) -> Result<(), String> {
        if self.is_recording.load(Ordering::SeqCst) {
            return Err("Already recording".into());
        }

        {
            let mut binding = self
                .recording_binding_id
                .lock()
                .map_err(|_| "Failed to lock recording_binding_id")?;
            *binding = Some(binding_id);
        }

        self.is_recording.store(true, Ordering::SeqCst);
        debug!("Started handy-keys recording mode");
        Ok(())
    }

    /// Stop recording mode
    pub fn stop_recording(&self) -> Result<(), String> {
        self.is_recording.store(false, Ordering::SeqCst);

        {
            let mut binding = self
                .recording_binding_id
                .lock()
                .map_err(|_| "Failed to lock recording_binding_id")?;
            *binding = None;
        }

        debug!("Stopped handy-keys recording mode");
        Ok(())
    }
}

impl Drop for HandyKeysState {
    fn drop(&mut self) {
        self.is_recording.store(false, Ordering::SeqCst);

        // Send shutdown command
        if let Ok(sender) = self.command_sender.lock() {
            let _ = sender.send(ManagerCommand::Shutdown);
        }

        // Wait for the manager thread to finish
        if let Ok(mut handle) = self.thread_handle.lock() {
            if let Some(h) = handle.take() {
                let _ = h.join();
            }
        }
    }
}

/// Convert handy-keys Modifiers to a list of strings
fn modifiers_to_strings(modifiers: handy_keys::Modifiers) -> Vec<String> {
    let mut result = Vec::new();

    if modifiers.contains(handy_keys::Modifiers::CTRL) {
        result.push("ctrl".to_string());
    }
    if modifiers.contains(handy_keys::Modifiers::OPT) {
        #[cfg(target_os = "macos")]
        result.push("option".to_string());
        #[cfg(not(target_os = "macos"))]
        result.push("alt".to_string());
    }
    if modifiers.contains(handy_keys::Modifiers::SHIFT) {
        result.push("shift".to_string());
    }
    if modifiers.contains(handy_keys::Modifiers::CMD) {
        #[cfg(target_os = "macos")]
        result.push("command".to_string());
        #[cfg(not(target_os = "macos"))]
        result.push("super".to_string());
    }
    if modifiers.contains(handy_keys::Modifiers::FN) {
        result.push("fn".to_string());
    }

    result
}

/// Validate a shortcut string for the HandyKeys implementation.
/// HandyKeys is more permissive: allows modifier-only combos and the fn key.
pub fn validate_shortcut(raw: &str) -> Result<(), String> {
    if raw.trim().is_empty() {
        return Err("Shortcut cannot be empty".into());
    }
    // HandyKeys accepts modifier-only, key-only, and modifier+key combos
    // Just verify the string is parseable
    raw.parse::<Hotkey>()
        .map(|_| ())
        .map_err(|e| format!("Invalid shortcut for HandyKeys: {}", e))
}

/// Initialize handy-keys shortcuts
pub fn init_shortcuts(app: &AppHandle) -> Result<(), String> {
    let state = HandyKeysState::new(app.clone())?;

    let default_bindings = settings::get_default_settings().bindings;
    let user_settings = settings::load_or_create_app_settings(app);

    // Register all bindings except cancel (which is dynamic)
    for (id, default_binding) in default_bindings {
        if id == "cancel" {
            continue;
        }
        // Skip post-processing shortcut when the feature is disabled
        if id == "transcribe_with_post_process" && !user_settings.post_process_enabled {
            continue;
        }

        let binding = user_settings
            .bindings
            .get(&id)
            .cloned()
            .unwrap_or(default_binding);

        if binding.current_binding.trim().is_empty() {
            continue;
        }

        if let Err(e) = crate::manual_paste::ensure_binding_available(app, &binding)
            .and_then(|_| state.register(&binding))
        {
            error!(
                "Failed to register handy-keys shortcut {} during init: {}",
                id, e
            );
        }
    }

    app.manage(state);
    info!("handy-keys shortcuts initialized");
    Ok(())
}

/// Register a shortcut
pub fn register_shortcut(app: &AppHandle, binding: ShortcutBinding) -> Result<(), String> {
    crate::manual_paste::ensure_binding_available(app, &binding)?;
    let state = app
        .try_state::<HandyKeysState>()
        .ok_or("HandyKeysState not initialized")?;
    state.register(&binding)
}

/// Unregister a shortcut
pub fn unregister_shortcut(app: &AppHandle, binding: ShortcutBinding) -> Result<(), String> {
    let state = app
        .try_state::<HandyKeysState>()
        .ok_or("HandyKeysState not initialized")?;
    state.unregister(&binding)
}

/// Start key recording mode
#[tauri::command]
#[specta::specta]
pub fn start_handy_keys_recording(app: AppHandle, binding_id: String) -> Result<(), String> {
    let settings = get_settings(&app);
    if settings.keyboard_implementation != settings::KeyboardImplementation::HandyKeys {
        return Err("handy-keys is not the active keyboard implementation".into());
    }

    // While Secure Input is active the tap receives no KeyDown/KeyUp, so the
    // recorder would silently capture just the modifier and overwrite the
    // binding with it (issue #1578). Refuse instead; the frontend maps this
    // marker to a localized explanation, and the noted impact makes the
    // warning banner appear with the full story.
    if crate::secure_input::is_enabled_now() {
        crate::secure_input::note_recorder_blocked(&app);
        return Err("secure-input-active".into());
    }

    let state = app
        .try_state::<HandyKeysState>()
        .ok_or("HandyKeysState not initialized")?;

    // Suspend every registered shortcut so a combo that overlaps an existing
    // binding can't fire it (or have its keys swallowed) mid-capture.
    super::suspend_all_shortcuts(&app);

    let result = state.start_recording(&app, binding_id);
    if result.is_err() {
        super::resume_all_shortcuts(&app);
    }
    result
}

/// Stop key recording mode
#[tauri::command]
#[specta::specta]
pub fn stop_handy_keys_recording(app: AppHandle) -> Result<(), String> {
    let settings = get_settings(&app);
    if settings.keyboard_implementation != settings::KeyboardImplementation::HandyKeys {
        return Err("handy-keys is not the active keyboard implementation".into());
    }

    let state = app
        .try_state::<HandyKeysState>()
        .ok_or("HandyKeysState not initialized")?;

    // Restore shortcuts from settings regardless of how recording ended.
    // A commit has already registered the new binding via change_binding;
    // re-registering it here fails cleanly and is ignored.
    let result = state.stop_recording();
    super::resume_all_shortcuts(&app);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use handy_keys::{Key, Modifiers};

    fn make_key_event(modifiers: Modifiers, key: Option<Key>, is_key_down: bool) -> KeyEvent {
        KeyEvent {
            modifiers,
            key,
            is_key_down,
            changed_modifier: None,
        }
    }

    fn make_modifier_event(
        modifiers: Modifiers,
        is_key_down: bool,
        changed: Modifiers,
    ) -> KeyEvent {
        KeyEvent {
            modifiers,
            key: None,
            is_key_down,
            changed_modifier: Some(changed),
        }
    }

    fn register(matcher: &mut HotkeyMatcher, id: &str, spec: &str) {
        let hotkey: Hotkey = spec.parse().unwrap();
        matcher
            .register(id, hotkey, spec.to_string())
            .expect("register");
    }

    #[test]
    fn key_only_hotkey_press_and_release() {
        let mut matcher = HotkeyMatcher::new();
        register(&mut matcher, "transcribe", "f8");

        let pressed =
            matcher.process_event(&make_key_event(Modifiers::empty(), Some(Key::F8), true));
        assert_eq!(pressed, vec![("transcribe".into(), "f8".into(), true)]);

        let released =
            matcher.process_event(&make_key_event(Modifiers::empty(), Some(Key::F8), false));
        assert_eq!(released, vec![("transcribe".into(), "f8".into(), false)]);
    }

    #[test]
    fn no_duplicate_press_events() {
        let mut matcher = HotkeyMatcher::new();
        register(&mut matcher, "transcribe", "f8");

        let event = make_key_event(Modifiers::empty(), Some(Key::F8), true);
        assert_eq!(matcher.process_event(&event).len(), 1);
        assert_eq!(matcher.process_event(&event).len(), 0);
    }

    #[test]
    fn modifier_only_hotkey_matches_left_alt_left_super() {
        let mut matcher = HotkeyMatcher::new();
        register(&mut matcher, "transcribe", "alt_left+super_left");

        let pressed = matcher.process_event(&make_modifier_event(
            Modifiers::OPT_LEFT | Modifiers::CMD_LEFT,
            true,
            Modifiers::CMD_LEFT,
        ));
        assert_eq!(
            pressed,
            vec![("transcribe".into(), "alt_left+super_left".into(), true)]
        );

        let released = matcher.process_event(&make_modifier_event(
            Modifiers::OPT_LEFT,
            false,
            Modifiers::CMD_LEFT,
        ));
        assert_eq!(
            released,
            vec![("transcribe".into(), "alt_left+super_left".into(), false)]
        );
    }

    #[test]
    fn modifier_only_hotkey_not_released_by_unrelated_modifier() {
        let mut matcher = HotkeyMatcher::new();
        register(&mut matcher, "transcribe", "super_left");

        matcher.process_event(&make_modifier_event(
            Modifiers::CMD_LEFT,
            true,
            Modifiers::CMD_LEFT,
        ));
        let extra = matcher.process_event(&make_modifier_event(
            Modifiers::CMD_LEFT | Modifiers::SHIFT_LEFT,
            true,
            Modifiers::SHIFT_LEFT,
        ));
        assert!(extra.is_empty());
        let unrelated_release = matcher.process_event(&make_modifier_event(
            Modifiers::CMD_LEFT,
            false,
            Modifiers::SHIFT_LEFT,
        ));
        assert!(unrelated_release.is_empty());
        assert!(matcher.pressed.contains("transcribe"));
    }

    #[test]
    fn keyed_hotkey_releases_when_modifier_goes_up() {
        let mut matcher = HotkeyMatcher::new();
        register(&mut matcher, "copy", "ctrl+shift+f8");

        matcher.process_event(&make_key_event(
            Modifiers::CTRL_LEFT | Modifiers::SHIFT_LEFT,
            Some(Key::F8),
            true,
        ));
        let released = matcher.process_event(&make_modifier_event(
            Modifiers::SHIFT_LEFT,
            false,
            Modifiers::CTRL_LEFT,
        ));
        assert_eq!(
            released,
            vec![("copy".into(), "ctrl+shift+f8".into(), false)]
        );
    }

    #[test]
    fn recording_frontend_event_keeps_hotkey_string() {
        let event = make_key_event(Modifiers::empty(), Some(Key::F9), true);
        let frontend = frontend_event_from_key(&event);
        assert!(frontend.is_key_down);
        assert_eq!(frontend.key.as_deref(), Some("f9"));
        assert_eq!(frontend.hotkey_string, "f9");
    }

    #[test]
    fn recording_frontend_event_supports_modifier_only() {
        let event = make_modifier_event(
            Modifiers::OPT_LEFT | Modifiers::CMD_LEFT,
            true,
            Modifiers::CMD_LEFT,
        );
        let frontend = frontend_event_from_key(&event);
        assert!(frontend.is_key_down);
        assert!(frontend.key.is_none());
        assert!(!frontend.hotkey_string.is_empty());
    }

    #[test]
    fn unregister_clears_pressed_state() {
        let mut matcher = HotkeyMatcher::new();
        register(&mut matcher, "transcribe", "f8");
        matcher.process_event(&make_key_event(Modifiers::empty(), Some(Key::F8), true));
        matcher.unregister("transcribe");
        assert!(!matcher.pressed.contains("transcribe"));
        let released =
            matcher.process_event(&make_key_event(Modifiers::empty(), Some(Key::F8), false));
        assert!(released.is_empty());
    }
}
