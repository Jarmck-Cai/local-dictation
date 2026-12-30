//! Synchronous, protected clipboard borrowing for manual and automatic output.
//!
//! `Ok(true)` means a delayed-render read was observed after input began. It
//! cannot prove that the target inserted text. The transaction always settles
//! before returning, so the caller must retain its output permit until then.

#[cfg(target_os = "windows")]
#[path = "protected_paste_windows.rs"]
mod platform;
#[cfg(target_os = "windows")]
pub(crate) use platform::{copy_if_unchanged, ClipboardBaseline, CopyLease};
#[cfg(any(target_os = "windows", test))]
#[path = "protected_paste_policy.rs"]
mod policy;
#[cfg(any(target_os = "windows", test))]
pub(crate) use policy::take_last_paste_stages;
#[cfg(target_os = "windows")]
pub(crate) use policy::Retention;

#[cfg(not(any(target_os = "windows", test)))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PasteStages {
    pub prepare_ms: u64,
    pub inject_ms: u64,
    pub wait_read_ms: u64,
    pub restore_ms: u64,
}

#[cfg(not(any(target_os = "windows", test)))]
pub(crate) fn take_last_paste_stages() -> Option<PasteStages> {
    None
}

/// Borrow the clipboard, invoke `inject` once, and settle before returning.
/// This function uses the calling worker thread, including its message pump.
pub(crate) fn run(
    text: &str,
    inject: impl FnOnce() -> Result<(), String>,
    is_cancelled: impl Fn() -> bool,
) -> Result<bool, String> {
    #[cfg(target_os = "windows")]
    {
        platform::run(text, inject, is_cancelled)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (text, inject, is_cancelled);
        Err("manual_paste_unavailable".into())
    }
}

/// Automatic Windows output shares the protected transaction. A copy preference
/// is applied while the transaction still owns the clipboard, never afterwards.
#[cfg(target_os = "windows")]
pub(crate) fn run_automatic(
    text: &str,
    inject: impl FnOnce() -> Result<(), String>,
    is_cancelled: impl Fn() -> bool,
    copy_result: bool,
) -> Result<bool, String> {
    platform::run_automatic(text, inject, is_cancelled, copy_result)
}

#[cfg(target_os = "windows")]
pub(crate) fn run_with_preflight(
    text: &str,
    preflight: impl FnMut() -> Result<(), String>,
    inject: impl FnOnce() -> Result<(), String>,
    is_cancelled: impl Fn() -> bool,
    copy_result: bool,
) -> Result<bool, String> {
    platform::run_with_preflight(text, preflight, inject, is_cancelled, copy_result)
}

#[cfg(target_os = "windows")]
pub(crate) fn run_with_preflight_and_retention(
    text: &str,
    preflight: impl FnMut() -> Result<(), String>,
    inject: impl FnOnce() -> Result<(), String>,
    is_cancelled: impl Fn() -> bool,
    retention: Retention,
    clipboard_copied: &mut bool,
) -> Result<bool, String> {
    platform::run_with_preflight_and_retention(
        text,
        preflight,
        inject,
        is_cancelled,
        retention,
        clipboard_copied,
    )
}
