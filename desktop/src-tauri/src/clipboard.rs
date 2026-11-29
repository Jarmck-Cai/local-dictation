use crate::actions::paste_delivery::clipboard_submission;
use crate::actions::paste_delivery::{PasteFailure, Submission};
use crate::dictation_lifecycle::normalize_output;
use crate::input::{self, EnigoState};
#[cfg(target_os = "linux")]
use crate::settings::TypingTool;
use crate::settings::{get_settings, AutoSubmitKey, ClipboardHandling, PasteMethod};
use enigo::{Direction, Enigo, Key, Keyboard};
use log::info;
use std::process::Command;
#[cfg(target_os = "linux")]
use std::sync::OnceLock;
use std::time::Duration;
use tauri::{AppHandle, Manager};
use tauri_plugin_clipboard_manager::ClipboardExt;

#[cfg(target_os = "linux")]
use crate::utils::{is_gnome_wayland, is_kde_wayland, is_wayland};

pub(crate) fn with_enigo<T>(
    app_handle: &AppHandle,
    f: impl FnOnce(&mut Enigo) -> Result<T, String>,
) -> Result<T, String> {
    let enigo_state = app_handle
        .try_state::<EnigoState>()
        .ok_or("Enigo state not initialized")?;
    let mut enigo = enigo_state
        .0
        .lock()
        .map_err(|e| format!("Failed to lock Enigo: {}", e))?;
    f(&mut enigo)
}

fn write_text_to_clipboard(app_handle: &AppHandle, text: &str) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    if is_wayland() && is_wl_copy_available() {
        info!("Using wl-copy for clipboard write on Wayland");
        return write_clipboard_via_wl_copy(text);
    }

    #[cfg(target_os = "windows")]
    let normalized_crlf;
    #[cfg(target_os = "windows")]
    let text = if text.contains('\n') && !text.contains("\r\n") {
        normalized_crlf = text.replace('\n', "\r\n");
        normalized_crlf.as_str()
    } else {
        text
    };

    app_handle
        .clipboard()
        .write_text(text)
        .map_err(|e| format!("Failed to write to clipboard: {}", e))
}

fn finish_clipboard_paste(
    paste_result: Result<(), String>,
    paste_delay_after_ms: u64,
    restore_clipboard: impl FnOnce(),
) -> Result<(), String> {
    std::thread::sleep(Duration::from_millis(paste_delay_after_ms));
    restore_clipboard();
    paste_result
}

/// Pastes text using the clipboard: saves current content, writes text, sends paste keystroke, restores clipboard.
fn paste_via_clipboard(
    text: &str,
    app_handle: &AppHandle,
    paste_method: &PasteMethod,
    paste_delay_ms: u64,
    paste_delay_after_ms: u64,
    is_cancelled: &impl Fn() -> bool,
) -> Result<bool, String> {
    if is_cancelled() {
        return Ok(false);
    }
    let clipboard = app_handle.clipboard();
    let saved_text = clipboard.read_text().ok().filter(|t| !t.is_empty());
    // Only probe for an image when there is no text to restore. Text is by far the
    // common case, and reading an image decodes the full bitmap, so this keeps the
    // text path exactly as cheap as it was before.
    let saved_image = if saved_text.is_none() {
        clipboard.read_image().ok().map(|image| image.to_owned())
    } else {
        None
    };

    // Write text to clipboard first
    write_text_to_clipboard(app_handle, text)?;

    // Capture key injection errors so the original clipboard is restored before
    // propagating them to the caller.
    clipboard_submission(
        || std::thread::sleep(Duration::from_millis(paste_delay_ms)),
        is_cancelled,
        || -> Result<bool, String> {
            // Send paste key combo
            #[cfg(target_os = "linux")]
            let key_combo_sent = try_send_key_combo_linux(paste_method)?;

            #[cfg(not(target_os = "linux"))]
            let key_combo_sent = false;

            // Fall back to enigo if no native tool handled it
            if !key_combo_sent {
                return with_enigo(app_handle, |enigo| {
                    // Lock acquisition can itself wait. Check again at the actual
                    // keyboard boundary, after both that wait and clipboard delay.
                    if is_cancelled() {
                        return Ok(false);
                    }
                    match paste_method {
                        // The legacy path cannot detect a mistimed chord, so it keeps the
                        // conservative 100ms modifier hold.
                        PasteMethod::CtrlV => input::send_paste_ctrl_v(enigo, 100),
                        PasteMethod::CtrlShiftV => input::send_paste_ctrl_shift_v(enigo, 100),
                        PasteMethod::ShiftInsert => input::send_paste_shift_insert(enigo, 100),
                        _ => Err("Invalid paste method for clipboard paste".into()),
                    }
                    .map(|()| true)
                });
            }

            Ok(true)
        },
        || {
            let _ = finish_clipboard_paste(Ok(()), paste_delay_after_ms, || {
                // Restore original clipboard content even when key injection failed.
                // Text takes priority so this path stays identical to the previous behavior;
                // an image is only restored when the clipboard held no text at all, which is
                // the case that used to silently wipe screenshots.
                if let Some(clipboard_content) = saved_text {
                    let _ = write_text_to_clipboard(app_handle, &clipboard_content);
                } else if let Some(image) = saved_image {
                    info!("Restoring image to clipboard");
                    let _ = clipboard.write_image(&image);
                } else {
                    // Nothing was there to begin with — don't leave the transcription behind.
                    let _ = clipboard.clear();
                }
            });
        },
    )
}

/// Attempts to send a key combination using Linux-native tools.
/// Returns `Ok(true)` if a native tool handled it, `Ok(false)` to fall back to enigo.
#[cfg(target_os = "linux")]
fn try_send_key_combo_linux(paste_method: &PasteMethod) -> Result<bool, String> {
    if is_wayland() {
        // Wayland: prefer wtype (but not on KDE or GNOME), then dotool, then ydotool
        // Note: wtype doesn't work on KDE (no zwp_virtual_keyboard_manager_v1 support)
        // or on GNOME/Mutter (same reason — Mutter deliberately does not implement
        // the virtual-keyboard-v1 protocol).
        if !is_kde_wayland() && !is_gnome_wayland() && is_wtype_available() {
            info!("Using wtype for key combo");
            send_key_combo_via_wtype(paste_method)?;
            return Ok(true);
        }
        if is_dotool_available() {
            info!("Using dotool for key combo");
            send_key_combo_via_dotool(paste_method)?;
            return Ok(true);
        }
        if is_ydotool_available() {
            info!("Using ydotool for key combo");
            send_key_combo_via_ydotool(paste_method)?;
            return Ok(true);
        }
    } else {
        // X11: prefer xdotool, then ydotool
        if is_xdotool_available() {
            info!("Using xdotool for key combo");
            send_key_combo_via_xdotool(paste_method)?;
            return Ok(true);
        }
        if is_ydotool_available() {
            info!("Using ydotool for key combo");
            send_key_combo_via_ydotool(paste_method)?;
            return Ok(true);
        }
    }

    Ok(false)
}

/// Attempts to type text directly using Linux-native tools.
/// Returns `Ok(true)` if a native tool handled it, `Ok(false)` to fall back to enigo.
#[cfg(target_os = "linux")]
fn try_direct_typing_linux(text: &str, preferred_tool: TypingTool) -> Result<bool, String> {
    // If user specified a tool, try only that one
    if preferred_tool != TypingTool::Auto {
        return match preferred_tool {
            TypingTool::Wtype if is_wtype_available() => {
                info!("Using user-specified wtype");
                type_text_via_wtype(text)?;
                Ok(true)
            }
            TypingTool::Kwtype if is_kwtype_available() => {
                info!("Using user-specified kwtype");
                type_text_via_kwtype(text)?;
                Ok(true)
            }
            TypingTool::Dotool if is_dotool_available() => {
                info!("Using user-specified dotool");
                type_text_via_dotool(text)?;
                Ok(true)
            }
            TypingTool::Ydotool if is_ydotool_available() => {
                info!("Using user-specified ydotool");
                type_text_via_ydotool(text)?;
                Ok(true)
            }
            TypingTool::Xdotool if is_xdotool_available() => {
                info!("Using user-specified xdotool");
                type_text_via_xdotool(text)?;
                Ok(true)
            }
            _ => Err(format!(
                "Typing tool {:?} is not available on this system",
                preferred_tool
            )),
        };
    }

    // Auto mode - existing fallback chain
    if is_wayland() {
        // KDE Wayland: prefer kwtype (uses KDE Fake Input protocol, supports umlauts)
        if is_kde_wayland() && is_kwtype_available() {
            info!("Using kwtype for direct text input on KDE Wayland");
            type_text_via_kwtype(text)?;
            return Ok(true);
        }
        // Wayland: prefer wtype, then dotool, then ydotool
        // Note: wtype doesn't work on KDE (no zwp_virtual_keyboard_manager_v1 support)
        // or on GNOME/Mutter (same reason — Mutter deliberately does not implement
        // the virtual-keyboard-v1 protocol).
        if !is_kde_wayland() && !is_gnome_wayland() && is_wtype_available() {
            info!("Using wtype for direct text input");
            type_text_via_wtype(text)?;
            return Ok(true);
        }
        if is_dotool_available() {
            info!("Using dotool for direct text input");
            type_text_via_dotool(text)?;
            return Ok(true);
        }
        if is_ydotool_available() {
            info!("Using ydotool for direct text input");
            type_text_via_ydotool(text)?;
            return Ok(true);
        }
    } else {
        // X11: prefer xdotool, then ydotool
        if is_xdotool_available() {
            info!("Using xdotool for direct text input");
            type_text_via_xdotool(text)?;
            return Ok(true);
        }
        if is_ydotool_available() {
            info!("Using ydotool for direct text input");
            type_text_via_ydotool(text)?;
            return Ok(true);
        }
    }

    Ok(false)
}

/// Returns the list of available typing tools on this system.
/// Always includes "auto" as the first entry.
#[cfg(target_os = "linux")]
pub fn get_available_typing_tools() -> Vec<String> {
    let mut tools = vec!["auto".to_string()];
    if is_wtype_available() {
        tools.push("wtype".to_string());
    }
    if is_kwtype_available() {
        tools.push("kwtype".to_string());
    }
    if is_dotool_available() {
        tools.push("dotool".to_string());
    }
    if is_ydotool_available() {
        tools.push("ydotool".to_string());
    }
    if is_xdotool_available() {
        tools.push("xdotool".to_string());
    }
    tools
}

/// Check if wtype is available (Wayland text input tool)
#[cfg(target_os = "linux")]
fn is_wtype_available() -> bool {
    Command::new("which")
        .arg("wtype")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

/// Check if dotool is available (another Wayland text input tool)
#[cfg(target_os = "linux")]
fn is_dotool_available() -> bool {
    Command::new("which")
        .arg("dotool")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum YdotoolKeySyntax {
    Symbolic,
    RawKeycodes,
}

#[cfg(target_os = "linux")]
const YDOTOOL_UNKNOWN_HELP_FALLBACK: YdotoolKeySyntax = YdotoolKeySyntax::RawKeycodes;

#[cfg(target_os = "linux")]
static YDOTOOL_KEY_SYNTAX: OnceLock<YdotoolKeySyntax> = OnceLock::new();

/// Classifies `ydotool key --help` output without relying on version or distro metadata.
#[cfg(target_os = "linux")]
fn classify_ydotool_key_syntax(help: &str) -> Option<YdotoolKeySyntax> {
    let help = help.to_ascii_lowercase();

    // Check modern markers first in case a future help message mentions the legacy syntax.
    if help.contains("syntax: <keycode>:<pressed>")
        || help.contains("[keycodes]")
        || help.contains("using raw keycodes")
    {
        Some(YdotoolKeySyntax::RawKeycodes)
    } else if help.contains("separated by plus (+)")
        || (help.contains("<key sequence>") && help.contains("alt+r"))
    {
        Some(YdotoolKeySyntax::Symbolic)
    } else {
        None
    }
}

/// Detects and caches a recognized ydotool key syntax. Unknown or failed probes are not cached,
/// allowing a transient daemon or PATH problem to recover on a later paste attempt.
#[cfg(target_os = "linux")]
fn detect_ydotool_key_syntax() -> YdotoolKeySyntax {
    if let Some(syntax) = YDOTOOL_KEY_SYNTAX.get() {
        return *syntax;
    }

    match Command::new("ydotool").args(["key", "--help"]).output() {
        Ok(output) => {
            // ydotool 0.x writes help to stderr and its exit status varies by build.
            let mut help = String::from_utf8_lossy(&output.stdout).into_owned();
            if !help.is_empty() && !output.stderr.is_empty() {
                help.push('\n');
            }
            help.push_str(&String::from_utf8_lossy(&output.stderr));

            if let Some(syntax) = classify_ydotool_key_syntax(&help) {
                *YDOTOOL_KEY_SYNTAX.get_or_init(|| {
                    info!("Detected ydotool key syntax: {:?}", syntax);
                    syntax
                })
            } else {
                // Preserve Handy's existing behavior and compatibility with current ydotool.
                log::warn!(
                    "Could not recognize ydotool key --help output (exit status {:?}); using raw-keycode syntax",
                    output.status.code()
                );
                YDOTOOL_UNKNOWN_HELP_FALLBACK
            }
        }
        Err(error) => {
            log::warn!(
                "Could not query ydotool key syntax: {}; using raw-keycode syntax",
                error
            );
            YDOTOOL_UNKNOWN_HELP_FALLBACK
        }
    }
}

/// Check if ydotool is available (uinput-based, works on both Wayland and X11)
#[cfg(target_os = "linux")]
fn is_ydotool_available() -> bool {
    Command::new("which")
        .arg("ydotool")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn is_xdotool_available() -> bool {
    Command::new("which")
        .arg("xdotool")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

/// Check if kwtype is available (KDE Wayland virtual keyboard input tool)
#[cfg(target_os = "linux")]
fn is_kwtype_available() -> bool {
    Command::new("which")
        .arg("kwtype")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

/// Check if wl-copy is available (Wayland clipboard tool)
#[cfg(target_os = "linux")]
fn is_wl_copy_available() -> bool {
    Command::new("which")
        .arg("wl-copy")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

/// Type text directly via wtype on Wayland.
#[cfg(target_os = "linux")]
fn type_text_via_wtype(text: &str) -> Result<(), String> {
    let output = Command::new("wtype")
        .arg("--") // Protect against text starting with -
        .arg(text)
        .output()
        .map_err(|e| format!("Failed to execute wtype: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("wtype failed: {}", stderr));
    }

    Ok(())
}

/// Type text directly via xdotool on X11.
#[cfg(target_os = "linux")]
fn type_text_via_xdotool(text: &str) -> Result<(), String> {
    let output = Command::new("xdotool")
        .arg("type")
        .arg("--clearmodifiers")
        .arg("--")
        .arg(text)
        .output()
        .map_err(|e| format!("Failed to execute xdotool: {}", e))?;

    // `--clearmodifiers` restores the modifiers that were held when xdotool
    // started. If the user releases one while xdotool is typing, that synthetic
    // restore can leave the modifier latched on the XTEST keyboard (#1817).
    // Release both sides of Handy's supported push-style modifiers to clear any
    // stale restore. Lock keys are intentionally excluded because key events
    // toggle them.
    //
    // The release is unconditional, so it can make a modifier that is still
    // physically held appear released until the next physical event. This is
    // preferable to leaving a synthetic modifier latched system-wide.
    //
    // Clean up before checking the typing status because xdotool may have
    // changed modifier state before returning an error. Cleanup remains
    // best-effort because the text may already have been partially or fully
    // typed, but failures are logged so they can be diagnosed.
    match Command::new("xdotool")
        .arg("keyup")
        .args([
            "Control_L",
            "Control_R",
            "Shift_L",
            "Shift_R",
            "Alt_L",
            "Alt_R",
            "Super_L",
            "Super_R",
        ])
        .output()
    {
        Ok(cleanup_output) if !cleanup_output.status.success() => {
            let stderr = String::from_utf8_lossy(&cleanup_output.stderr);
            log::warn!(
                "xdotool modifier cleanup failed with status {:?}: {}",
                cleanup_output.status.code(),
                stderr.trim()
            );
        }
        Err(error) => log::warn!("Failed to execute xdotool modifier cleanup: {}", error),
        _ => {}
    }

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("xdotool failed: {}", stderr));
    }

    Ok(())
}

/// Type text directly via dotool (works on both Wayland and X11 via uinput).
#[cfg(target_os = "linux")]
fn type_text_via_dotool(text: &str) -> Result<(), String> {
    use std::io::Write;
    use std::process::Stdio;

    let mut child = Command::new("dotool")
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to spawn dotool: {}", e))?;

    if let Some(mut stdin) = child.stdin.take() {
        // dotool uses "type <text>" command
        writeln!(stdin, "type {}", text)
            .map_err(|e| format!("Failed to write to dotool stdin: {}", e))?;
    }

    let output = child
        .wait_with_output()
        .map_err(|e| format!("Failed to wait for dotool: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("dotool failed: {}", stderr));
    }

    Ok(())
}

/// Type text directly via ydotool (uinput-based, requires ydotoold daemon).
#[cfg(target_os = "linux")]
fn type_text_via_ydotool(text: &str) -> Result<(), String> {
    let output = Command::new("ydotool")
        .arg("type")
        .arg("--")
        .arg(text)
        .output()
        .map_err(|e| format!("Failed to execute ydotool: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("ydotool failed: {}", stderr));
    }

    Ok(())
}

/// Type text directly via kwtype (KDE Wayland virtual keyboard, uses KDE Fake Input protocol).
#[cfg(target_os = "linux")]
fn type_text_via_kwtype(text: &str) -> Result<(), String> {
    let output = Command::new("kwtype")
        .arg("--")
        .arg(text)
        .output()
        .map_err(|e| format!("Failed to execute kwtype: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("kwtype failed: {}", stderr));
    }

    Ok(())
}

/// Write text to clipboard via wl-copy (Wayland clipboard tool).
/// Uses Stdio::null() to avoid blocking on repeated calls — wl-copy forks a
/// daemon that inherits piped fds, causing read_to_end to hang indefinitely.
#[cfg(target_os = "linux")]
fn write_clipboard_via_wl_copy(text: &str) -> Result<(), String> {
    use std::process::Stdio;
    let status = Command::new("wl-copy")
        .arg("--")
        .arg(text)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("Failed to execute wl-copy: {}", e))?;

    if !status.success() {
        return Err("wl-copy failed".into());
    }

    Ok(())
}

/// Send a key combination (e.g., Ctrl+V) via wtype on Wayland.
#[cfg(target_os = "linux")]
fn send_key_combo_via_wtype(paste_method: &PasteMethod) -> Result<(), String> {
    let args: Vec<&str> = match paste_method {
        PasteMethod::CtrlV => vec!["-M", "ctrl", "-k", "v", "-m", "ctrl"],
        PasteMethod::ShiftInsert => vec!["-M", "shift", "-k", "Insert", "-m", "shift"],
        PasteMethod::CtrlShiftV => vec![
            "-M", "ctrl", "-M", "shift", "-k", "v", "-m", "shift", "-m", "ctrl",
        ],
        _ => return Err("Unsupported paste method".into()),
    };

    let output = Command::new("wtype")
        .args(&args)
        .output()
        .map_err(|e| format!("Failed to execute wtype: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("wtype failed: {}", stderr));
    }

    Ok(())
}

/// Send a key combination (e.g., Ctrl+V) via dotool.
#[cfg(target_os = "linux")]
fn send_key_combo_via_dotool(paste_method: &PasteMethod) -> Result<(), String> {
    let command;
    match paste_method {
        PasteMethod::CtrlV => command = "echo key ctrl+v | dotool",
        PasteMethod::ShiftInsert => command = "echo key shift+insert | dotool",
        PasteMethod::CtrlShiftV => command = "echo key ctrl+shift+v | dotool",
        _ => return Err("Unsupported paste method".into()),
    }
    use std::process::Stdio;
    let status = Command::new("sh")
        .arg("-c")
        .arg(command)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("Failed to execute dotool: {}", e))?;
    if !status.success() {
        return Err("dotool failed".into());
    }

    Ok(())
}

#[cfg(target_os = "linux")]
fn ydotool_key_args(
    paste_method: &PasteMethod,
    syntax: YdotoolKeySyntax,
) -> Result<&'static [&'static str], String> {
    let args = match (paste_method, syntax) {
        (PasteMethod::CtrlV, YdotoolKeySyntax::Symbolic) => &["key", "ctrl+v"][..],
        (PasteMethod::CtrlShiftV, YdotoolKeySyntax::Symbolic) => &["key", "ctrl+shift+v"][..],
        (PasteMethod::ShiftInsert, YdotoolKeySyntax::Symbolic) => &["key", "shift+insert"][..],
        (PasteMethod::CtrlV, YdotoolKeySyntax::RawKeycodes) => {
            &["key", "29:1", "47:1", "47:0", "29:0"][..]
        }
        (PasteMethod::CtrlShiftV, YdotoolKeySyntax::RawKeycodes) => {
            &["key", "29:1", "42:1", "47:1", "47:0", "42:0", "29:0"][..]
        }
        (PasteMethod::ShiftInsert, YdotoolKeySyntax::RawKeycodes) => {
            &["key", "42:1", "110:1", "110:0", "42:0"][..]
        }
        _ => return Err("Unsupported paste method".into()),
    };

    Ok(args)
}

/// Send a key combination (e.g., Ctrl+V) via ydotool (requires ydotoold daemon).
#[cfg(target_os = "linux")]
fn send_key_combo_via_ydotool(paste_method: &PasteMethod) -> Result<(), String> {
    let syntax = detect_ydotool_key_syntax();
    let args = ydotool_key_args(paste_method, syntax)?;

    let output = Command::new("ydotool")
        .args(args)
        .output()
        .map_err(|e| format!("Failed to execute ydotool: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("ydotool failed: {}", stderr));
    }

    Ok(())
}

/// Send a key combination (e.g., Ctrl+V) via xdotool on X11.
#[cfg(target_os = "linux")]
fn send_key_combo_via_xdotool(paste_method: &PasteMethod) -> Result<(), String> {
    let key_combo = match paste_method {
        PasteMethod::CtrlV => "ctrl+v",
        PasteMethod::CtrlShiftV => "ctrl+shift+v",
        PasteMethod::ShiftInsert => "shift+Insert",
        _ => return Err("Unsupported paste method".into()),
    };

    let output = Command::new("xdotool")
        .arg("key")
        .arg("--clearmodifiers")
        .arg(key_combo)
        .output()
        .map_err(|e| format!("Failed to execute xdotool: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("xdotool failed: {}", stderr));
    }

    Ok(())
}

/// Pastes text by invoking an external script.
/// The script receives the text to paste as a single argument.
fn paste_via_external_script(text: &str, script_path: &str) -> Result<(), String> {
    info!("Pasting via external script: {}", script_path);

    // Do not capture the script's stdio. Wayland clipboard helpers such as
    // wl-copy may fork a background selection daemon that inherits those file
    // descriptors; waiting for captured output would then block until the
    // clipboard selection is replaced instead of returning after the script
    // itself exits.
    use std::process::Stdio;
    let status = Command::new(script_path)
        .arg(text)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("Failed to execute external script '{}': {}", script_path, e))?;

    if !status.success() {
        return Err(format!(
            "External script '{}' failed with exit code {:?}",
            script_path,
            status.code()
        ));
    }

    Ok(())
}

/// Types text directly by simulating individual key presses.
fn paste_direct(
    text: &str,
    app_handle: &AppHandle,
    #[cfg(target_os = "linux")] typing_tool: TypingTool,
) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        if try_direct_typing_linux(text, typing_tool)? {
            return Ok(());
        }
        info!("Falling back to enigo for direct text input");
    }

    with_enigo(app_handle, |enigo| input::paste_text_direct(enigo, text))
}

pub(crate) fn send_return_key(enigo: &mut Enigo, key_type: AutoSubmitKey) -> Result<(), String> {
    match key_type {
        AutoSubmitKey::Enter => {
            enigo
                .key(Key::Return, Direction::Press)
                .map_err(|e| format!("Failed to press Return key: {}", e))?;
            enigo
                .key(Key::Return, Direction::Release)
                .map_err(|e| format!("Failed to release Return key: {}", e))?;
        }
        AutoSubmitKey::CtrlEnter => {
            enigo
                .key(Key::Control, Direction::Press)
                .map_err(|e| format!("Failed to press Control key: {}", e))?;
            enigo
                .key(Key::Return, Direction::Press)
                .map_err(|e| format!("Failed to press Return key: {}", e))?;
            enigo
                .key(Key::Return, Direction::Release)
                .map_err(|e| format!("Failed to release Return key: {}", e))?;
            enigo
                .key(Key::Control, Direction::Release)
                .map_err(|e| format!("Failed to release Control key: {}", e))?;
        }
        AutoSubmitKey::CmdEnter => {
            enigo
                .key(Key::Meta, Direction::Press)
                .map_err(|e| format!("Failed to press Meta/Cmd key: {}", e))?;
            enigo
                .key(Key::Return, Direction::Press)
                .map_err(|e| format!("Failed to press Return key: {}", e))?;
            enigo
                .key(Key::Return, Direction::Release)
                .map_err(|e| format!("Failed to release Return key: {}", e))?;
            enigo
                .key(Key::Meta, Direction::Release)
                .map_err(|e| format!("Failed to release Meta/Cmd key: {}", e))?;
        }
    }

    Ok(())
}

fn validate_paste_method(paste_method: PasteMethod) -> Result<(), String> {
    match paste_method {
        PasteMethod::Direct | PasteMethod::ExternalScript => Err(
            "This release supports clipboard paste only; direct typing and external scripts are unavailable".into(),
        ),
        _ => Ok(()),
    }
}

pub fn paste(text: String, app_handle: AppHandle) -> Result<(), String> {
    paste_with_cancellation(
        text,
        app_handle,
        || false,
        true,
        #[cfg(target_os = "macos")]
        &mut false,
    )
    .map(|_| ())
}

/// A cancelled automatic task must never inject after a clipboard/keyboard wait.
pub(crate) fn paste_cancellable(
    text: String,
    app_handle: AppHandle,
    #[cfg(target_os = "macos")] is_cancelled: impl Fn() -> bool + Send + Sync + 'static,
    #[cfg(not(target_os = "macos"))] is_cancelled: impl Fn() -> bool,
) -> Result<Submission, PasteFailure> {
    #[cfg(target_os = "macos")]
    let mut clipboard_copied = false;
    #[cfg(not(target_os = "macos"))]
    let clipboard_copied = false;
    paste_with_cancellation(
        text,
        app_handle,
        is_cancelled,
        false,
        #[cfg(target_os = "macos")]
        &mut clipboard_copied,
    )
    .map_err(|code| PasteFailure {
        code,
        clipboard_copied,
    })
}

#[cfg(target_os = "windows")]
fn paste_automatic_windows(
    text: &str,
    app_handle: &AppHandle,
    paste_method: PasteMethod,
    clipboard_handling: ClipboardHandling,
    is_cancelled: &impl Fn() -> bool,
) -> Result<Submission, String> {
    with_enigo(app_handle, |enigo| {
        if is_cancelled() {
            return Ok(Submission::Cancelled);
        }
        let retention = match clipboard_handling {
            ClipboardHandling::DontModify => crate::protected_paste::Retention::Restore,
            ClipboardHandling::CopyToClipboard => crate::protected_paste::Retention::CopyOnSuccess,
            ClipboardHandling::CopyOnFailure => crate::protected_paste::Retention::CopyOnFailure,
        };
        let copy_on_failure_baseline = (clipboard_handling == ClipboardHandling::CopyOnFailure)
            .then(crate::protected_paste::ClipboardBaseline::capture);
        let retain_early_failure = |error: String| -> Result<Submission, String> {
            if let Some(baseline) = copy_on_failure_baseline {
                if error != "manual_paste_cancelled"
                    && error != "manual_paste_clipboard_changed"
                    && error != "rdp_input_submitted_copy_failed"
                {
                    let _ = crate::protected_paste::copy_if_unchanged(text, baseline, is_cancelled);
                }
            }
            Err(error)
        };
        match crate::manual_paste::wait_before_automatic(app_handle, is_cancelled) {
            Ok(()) => {}
            Err(code) if code == "manual_paste_cancelled" => return Ok(Submission::Cancelled),
            Err(code) => return retain_early_failure(code),
        }
        let target = match crate::rdp_input::platform::capture() {
            Ok(target) => target,
            Err(code) => return retain_early_failure(code),
        };
        if let Some(target) = target {
            return match submit_mstsc(
                target,
                text,
                app_handle,
                clipboard_handling == ClipboardHandling::CopyToClipboard,
                is_cancelled,
            ) {
                Ok(()) => Ok(Submission::UnicodeSubmitted),
                Err(code) if code == "manual_paste_cancelled" => Ok(Submission::Cancelled),
                Err(code) => retain_early_failure(code),
            };
        }
        let prepared = std::cell::RefCell::new(None);
        // Acquire the keyboard lock before borrowing the clipboard: an Enigo
        // wait must not sit between the transaction's lease check and its chord.
        match crate::protected_paste::run_with_preflight_and_retention(
            text,
            || {
                *prepared.borrow_mut() = Some(crate::manual_paste::prepare_keyboard(app_handle)?);
                Ok(())
            },
            || {
                let prepared = prepared.borrow();
                let prepared = prepared.as_ref().ok_or("keyboard_unavailable")?;
                crate::manual_paste::send_paste_chord(
                    enigo,
                    paste_method,
                    is_cancelled,
                    app_handle,
                    prepared,
                )
            },
            is_cancelled,
            retention,
        ) {
            Ok(true) => Ok(Submission::ClipboardReadObserved),
            Ok(false) => Err("automatic_paste_unconfirmed".into()),
            Err(code) if code == "manual_paste_cancelled" => Ok(Submission::Cancelled),
            Err(code)
                if matches!(
                    code.as_str(),
                    "manual_paste_prepare_clipboard_busy"
                        | "manual_paste_backup_failed"
                        | "manual_paste_backup_too_large"
                        | "manual_paste_unavailable"
                ) =>
            {
                retain_early_failure(code)
            }
            Err(code) => Err(code),
        }
    })
}

#[cfg(target_os = "windows")]
fn submit_mstsc(
    target: crate::rdp_input::platform::Target,
    text: &str,
    app: &AppHandle,
    copy_result: bool,
    cancelled: &impl Fn() -> bool,
) -> Result<(), String> {
    crate::rdp_input::platform::submit(
        target,
        text,
        copy_result,
        cancelled,
        || {
            crate::manual_paste::prepare_keyboard(app).map_err(|code| match code.as_str() {
                "keys_held" => "keys_held",
                _ => "keyboard_unavailable",
            })
        },
        |prepared| match crate::manual_paste::keyboard_is_held(app, prepared)? {
            true => Err("keys_held"),
            false => Ok(()),
        },
    )
}

fn paste_with_cancellation(
    text: String,
    app_handle: AppHandle,
    #[cfg(target_os = "macos")] is_cancelled: impl Fn() -> bool + Send + Sync + 'static,
    #[cfg(not(target_os = "macos"))] is_cancelled: impl Fn() -> bool,
    allow_reliable: bool,
    #[cfg(target_os = "macos")] clipboard_copied: &mut bool,
) -> Result<Submission, String> {
    if is_cancelled() {
        return Ok(Submission::Cancelled);
    }
    let settings = get_settings(&app_handle);
    let paste_method = settings.paste_method;
    validate_paste_method(paste_method)?;
    let paste_delay_ms = settings.paste_delay_ms;
    let paste_delay_after_ms = settings.paste_delay_after_ms;

    // Apply the same one-line body policy to cleaned text, raw fallback, retry,
    // and history paste. Literal backslashes and paths remain untouched.
    let text = normalize_output(&text);
    if text.is_empty() {
        return Err("No text is available to paste".into());
    }

    // Append a plain space only; this setting can never add Return or Tab.
    let text = if settings.append_trailing_space {
        format!("{} ", text)
    } else {
        text
    };

    info!(
        "Using paste method: {:?}, delay before: {}ms, delay after: {}ms",
        paste_method, paste_delay_ms, paste_delay_after_ms
    );

    // Perform the paste operation
    match paste_method {
        PasteMethod::None => {
            info!("PasteMethod::None selected - skipping paste action");
            #[cfg(any(target_os = "windows", target_os = "macos"))]
            if !allow_reliable {
                if settings.clipboard_handling == ClipboardHandling::CopyToClipboard {
                    write_text_to_clipboard(&app_handle, &text)?;
                }
                return Err("automatic_paste_disabled".into());
            }
        }
        PasteMethod::Direct | PasteMethod::ExternalScript => validate_paste_method(paste_method)?,
        PasteMethod::CtrlV | PasteMethod::CtrlShiftV | PasteMethod::ShiftInsert => {
            #[cfg(target_os = "windows")]
            if !allow_reliable {
                // Never fall back to the timer path after a backup, keyboard,
                // ownership or observation failure; the single attempt may have
                // reached a target already. Copy preference settles under lease.
                return paste_automatic_windows(
                    &text,
                    &app_handle,
                    paste_method,
                    settings.clipboard_handling,
                    &is_cancelled,
                );
            }
            #[cfg(target_os = "macos")]
            if !allow_reliable {
                return match crate::paste_tx::macos::run(
                    text,
                    &app_handle,
                    paste_method,
                    settings.clipboard_handling,
                    is_cancelled,
                    clipboard_copied,
                ) {
                    Ok(true) => Ok(Submission::ClipboardReadObserved),
                    Ok(false) => Err("automatic_paste_unconfirmed".into()),
                    Err(code) if code == "manual_paste_cancelled" => Ok(Submission::Cancelled),
                    Err(code) => Err(code),
                };
            }
            // Debug-gated receipt-sequenced paste (#502): restore the clipboard
            // after the target actually reads the transcript, not on a timer.
            // Never retry an uncertain injection: the coordinator permits one
            // automatic submission per task, and a retry could insert twice.
            #[cfg(target_os = "windows")]
            if settings.reliable_paste && allow_reliable {
                return with_enigo(&app_handle, |enigo| {
                    crate::paste_tx::try_reliable_paste(
                        &text,
                        &app_handle,
                        &paste_method,
                        enigo,
                        false,
                        settings.auto_submit_key,
                        settings.clipboard_handling,
                    )
                    .map(|()| Submission::LegacySubmitted)
                });
            }
            match paste_via_clipboard(
                &text,
                &app_handle,
                &paste_method,
                paste_delay_ms,
                paste_delay_after_ms,
                &is_cancelled,
            ) {
                Ok(false) => return Ok(Submission::Cancelled),
                Ok(true) => {}
                Err(error) => {
                    if settings.clipboard_handling == ClipboardHandling::CopyOnFailure
                        && !is_cancelled()
                    {
                        let _ = write_text_to_clipboard(&app_handle, &text);
                    }
                    return Err(error);
                }
            }
        }
    }

    // After pasting, optionally copy to clipboard based on settings
    if settings.clipboard_handling == ClipboardHandling::CopyToClipboard {
        write_text_to_clipboard(&app_handle, &text)?;
    }

    Ok(Submission::LegacySubmitted)
}

/// Copy a recoverable latest body without reprocessing, pasting, or sending keys.
#[tauri::command]
#[specta::specta]
pub fn copy_latest_result(
    app: AppHandle,
    history_manager: tauri::State<'_, std::sync::Arc<crate::managers::history::HistoryManager>>,
) -> Result<(), String> {
    let text = history_manager
        .get_latest_result_body()
        .map_err(|error| error.to_string())?
        .ok_or("No completed result is available to copy")?;
    write_text_to_clipboard(&app, &text)
}

/// Explicit manual recovery only. Wait for restoration before releasing the
/// coordinator lease; automatic clipboard-copy preferences never apply here.
pub(crate) fn paste_latest_preserving_clipboard(
    text: String,
    app: AppHandle,
    #[cfg(target_os = "macos")] is_cancelled: impl Fn() -> bool + Send + Sync + 'static,
    #[cfg(not(target_os = "macos"))] is_cancelled: impl Fn() -> bool,
) -> Result<bool, String> {
    let settings = get_settings(&app);
    let text = normalize_output(&text);
    if text.is_empty() {
        return Err("manual_paste_invalid_text".into());
    }
    let text = if settings.append_trailing_space {
        format!("{text} ")
    } else {
        text
    };
    // A user explicitly requested recovery even if automatic pasting is off.
    let method = match settings.paste_method {
        PasteMethod::None => PasteMethod::CtrlV,
        PasteMethod::CtrlV | PasteMethod::CtrlShiftV | PasteMethod::ShiftInsert => {
            settings.paste_method
        }
        _ => return Err("manual_paste_unsupported_method".into()),
    };
    #[cfg(target_os = "windows")]
    {
        // No mutex wait may sit between the final lease check and its chord.
        // A new copy while waiting here becomes the later snapshot instead.
        with_enigo(&app, |enigo| {
            if let Some(target) = crate::rdp_input::platform::capture()? {
                // Manual policy uses false for an accepted, unobserved input;
                // true is reserved for a clipboard read receipt.
                return submit_mstsc(target, &text, &app, false, &is_cancelled)
                    .map(|()| false)
                    .map_err(|code| match code.as_str() {
                        "rdp_input_unsupported_text" | "rdp_input_too_long" => {
                            "manual_paste_requires_copy".into()
                        }
                        _ => code,
                    });
            }
            let prepared = std::cell::RefCell::new(None);
            crate::protected_paste::run_with_preflight(
                &text,
                || {
                    *prepared.borrow_mut() = Some(crate::manual_paste::prepare_keyboard(&app)?);
                    Ok(())
                },
                || {
                    let prepared = prepared.borrow();
                    let prepared = prepared.as_ref().ok_or("keyboard_unavailable")?;
                    crate::manual_paste::send_paste_chord(
                        enigo,
                        method,
                        &is_cancelled,
                        &app,
                        prepared,
                    )
                },
                &is_cancelled,
                false,
            )
        })
    }
    #[cfg(target_os = "macos")]
    {
        crate::paste_tx::macos::run(
            text,
            &app,
            method,
            ClipboardHandling::DontModify,
            is_cancelled,
            &mut false,
        )
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = (method, is_cancelled);
        Err("manual_paste_unavailable".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn direct_and_external_script_input_are_rejected() {
        assert!(validate_paste_method(PasteMethod::Direct).is_err());
        assert!(validate_paste_method(PasteMethod::ExternalScript).is_err());
    }

    #[test]
    fn clipboard_input_modes_and_disabled_paste_remain_available() {
        for method in [
            PasteMethod::CtrlV,
            PasteMethod::CtrlShiftV,
            PasteMethod::ShiftInsert,
            PasteMethod::None,
        ] {
            assert!(validate_paste_method(method).is_ok());
        }
    }

    #[cfg(target_os = "linux")]
    const YDOTOOL_0_1_8_HELP: &str = r#"
Usage: key [--delay <ms>] [--key-delay <ms>] [--repeat <times>] [--repeat-delay <ms>] <key sequence> ...
Each key sequence can be any number of modifiers and keys, separated by plus (+)
For example: alt+r Alt+F4 CTRL+alt+f3 aLT+1+2+3 ctrl+Backspace
"#;

    #[cfg(target_os = "linux")]
    const YDOTOOL_1_0_4_HELP: &str = r#"
Usage: key [OPTION]... [KEYCODES]...
Since there's no way to know how many keyboard layouts are there in the world,
we're using raw keycodes now.
Syntax: <keycode>:<pressed>
e.g. 28:1 28:0 means pressing on the Enter button on a standard US keyboard.
"#;

    #[cfg(target_os = "linux")]
    #[test]
    fn classifies_ydotool_0_1_8_symbolic_help() {
        assert_eq!(
            classify_ydotool_key_syntax(YDOTOOL_0_1_8_HELP),
            Some(YdotoolKeySyntax::Symbolic)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn classifies_ydotool_1_0_4_raw_keycode_help() {
        assert_eq!(
            classify_ydotool_key_syntax(YDOTOOL_1_0_4_HELP),
            Some(YdotoolKeySyntax::RawKeycodes)
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unknown_ydotool_help_falls_back_to_raw_keycodes() {
        let syntax = classify_ydotool_key_syntax("unrecognized help output")
            .unwrap_or(YDOTOOL_UNKNOWN_HELP_FALLBACK);

        assert_eq!(syntax, YdotoolKeySyntax::RawKeycodes);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn generates_symbolic_ydotool_arguments_for_all_paste_methods() {
        assert_eq!(
            ydotool_key_args(&PasteMethod::CtrlV, YdotoolKeySyntax::Symbolic).unwrap(),
            ["key", "ctrl+v"]
        );
        assert_eq!(
            ydotool_key_args(&PasteMethod::CtrlShiftV, YdotoolKeySyntax::Symbolic).unwrap(),
            ["key", "ctrl+shift+v"]
        );
        assert_eq!(
            ydotool_key_args(&PasteMethod::ShiftInsert, YdotoolKeySyntax::Symbolic).unwrap(),
            ["key", "shift+insert"]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn generates_raw_ydotool_arguments_for_all_paste_methods() {
        assert_eq!(
            ydotool_key_args(&PasteMethod::CtrlV, YdotoolKeySyntax::RawKeycodes).unwrap(),
            ["key", "29:1", "47:1", "47:0", "29:0"]
        );
        assert_eq!(
            ydotool_key_args(&PasteMethod::CtrlShiftV, YdotoolKeySyntax::RawKeycodes).unwrap(),
            ["key", "29:1", "42:1", "47:1", "47:0", "42:0", "29:0"]
        );
        assert_eq!(
            ydotool_key_args(&PasteMethod::ShiftInsert, YdotoolKeySyntax::RawKeycodes).unwrap(),
            ["key", "42:1", "110:1", "110:0", "42:0"]
        );
    }

    #[test]
    fn clipboard_is_restored_before_key_injection_error_is_returned() {
        let restored = Cell::new(false);
        let result = finish_clipboard_paste(Err("input failed".into()), 0, || {
            restored.set(true);
        });

        assert_eq!(result.unwrap_err(), "input failed");
        assert!(restored.get());
    }

    #[cfg(unix)]
    #[test]
    fn external_script_does_not_wait_for_inherited_stdio() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;
        use std::sync::mpsc;
        use std::thread;

        let script_path = std::env::temp_dir().join(format!(
            "handy-external-script-{}-{}.sh",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock should be after UNIX_EPOCH")
                .as_nanos()
        ));
        fs::write(&script_path, "#!/bin/sh\nsleep 3 &\nexit 0\n").expect("write external script");
        let mut permissions = fs::metadata(&script_path)
            .expect("read external script metadata")
            .permissions();
        permissions.set_mode(0o700);
        fs::set_permissions(&script_path, permissions).expect("make external script executable");

        let (sender, receiver) = mpsc::channel();
        let script_path_for_thread = script_path.clone();
        thread::spawn(move || {
            let result =
                paste_via_external_script("test", script_path_for_thread.to_str().unwrap());
            sender.send(result).expect("send script result");
        });

        let result = receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("external script should return without waiting for its child");
        fs::remove_file(script_path).expect("remove external script");
        assert!(result.is_ok());
    }
}
