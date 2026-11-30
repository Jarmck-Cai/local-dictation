use tauri::AppHandle;

#[cfg(target_os = "macos")]
mod progress;
#[cfg(target_os = "macos")]
pub(crate) mod trial;
#[cfg(target_os = "macos")]
mod trial_lifecycle;
#[cfg(target_os = "macos")]
use progress::Progress;
#[cfg(target_os = "macos")]
use tauri_plugin_store::StoreExt;

#[cfg(target_os = "macos")]
const KEY: &str = "mac_onboarding";

#[cfg(target_os = "macos")]
fn store(app: &AppHandle) -> Result<std::sync::Arc<tauri_plugin_store::Store<tauri::Wry>>, String> {
    app.store(crate::portable::store_path(
        crate::settings::SETTINGS_STORE_PATH,
    ))
    .map_err(|_| "onboarding_store_unavailable".into())
}

#[cfg(target_os = "macos")]
fn progress(app: &AppHandle) -> Result<Progress, String> {
    let store = store(app)?;
    if let Some(progress) = store
        .get(KEY)
        .and_then(|value| value.as_str().and_then(Progress::parse))
    {
        return Ok(progress);
    }
    let progress = Progress::initial(store.get("settings").is_some());
    store.set(KEY, progress.key());
    store.save().map_err(|_| "onboarding_store_unavailable")?;
    Ok(progress)
}

/// Run before any ordinary settings read can create a new default store.
#[cfg(target_os = "macos")]
pub(crate) fn initialize(app: &AppHandle) {
    if progress(app).is_err() {
        log::warn!("Could not save initial macOS setup progress");
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn in_progress(app: &AppHandle) -> bool {
    progress(app).is_ok_and(Progress::is_in_progress)
}

#[tauri::command]
#[specta::specta]
pub fn get_mac_onboarding(app: AppHandle) -> Result<String, String> {
    #[cfg(target_os = "macos")]
    return progress(&app).map(|progress| progress.key().to_string());
    #[cfg(not(target_os = "macos"))]
    {
        let _ = app;
        Err("onboarding_unavailable".into())
    }
}

#[tauri::command]
#[specta::specta]
pub fn set_mac_onboarding(app: AppHandle, step: String) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let step = Progress::parse(&step).ok_or("invalid_onboarding_step")?;
        let store = store(&app)?;
        store.set(KEY, step.key());
        store
            .save()
            .map_err(|_| "onboarding_store_unavailable".into())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (app, step);
        Err("onboarding_unavailable".into())
    }
}

#[tauri::command]
#[specta::specta]
pub fn arm_mac_onboarding_trial(app: AppHandle) -> Result<u32, String> {
    #[cfg(target_os = "macos")]
    return trial::arm(&app);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = app;
        Err("onboarding_unavailable".into())
    }
}

#[tauri::command]
#[specta::specta]
pub async fn close_mac_onboarding_trial(app: AppHandle, token: u32) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    return tauri::async_runtime::spawn_blocking(move || trial::close(&app, token))
        .await
        .map_err(|_| "trial_unavailable".into());
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (app, token);
        Err("onboarding_unavailable".into())
    }
}
