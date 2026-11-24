use crate::lifecycle::{start_run, stop_run};
use crate::pipeline;
use crate::timing;
use crate::tray::update_tray;
use crate::{Application, Settings};
use serde::Serialize;
use std::fs;
use tauri::{AppHandle, Emitter, Manager, Monitor, State};

#[derive(Serialize)]
pub(crate) struct OptionItem {
    id: String,
    name: String,
}

#[tauri::command]
pub(crate) fn get_settings(state: State<'_, Application>) -> Settings {
    state.control.lock().unwrap().settings.clone()
}

#[tauri::command]
pub(crate) fn save_settings(
    app: AppHandle,
    state: State<'_, Application>,
    settings: Settings,
) -> Result<(), &'static str> {
    if !(16..=64).contains(&settings.font_size)
        || settings.position > 100
        || !(0.0..=1.0).contains(&settings.opacity)
        || !matches!(
            settings.locale.as_deref(),
            None | Some("en" | "zh" | "zh-CN")
        )
    {
        return Err("invalid_settings");
    }
    let mut control = state.control.lock().unwrap();
    fs::create_dir_all(&state.directory).map_err(|_| "settings_write_failed")?;
    let temporary = state.directory.join("settings.tmp");
    let bytes = serde_json::to_vec_pretty(&settings).map_err(|_| "settings_write_failed")?;
    fs::write(&temporary, bytes).map_err(|_| "settings_write_failed")?;
    // Replace only after serializing the complete settings file.
    fs::rename(temporary, state.directory.join("settings.json"))
        .map_err(|_| "settings_write_failed")?;
    if control.settings.device_id != settings.device_id
        || control.settings.asr_model != settings.asr_model
        || control.settings.acceleration != settings.acceleration
    {
        stop_run(&app, &state, &mut control);
    }
    let monitor = settings.monitor.clone();
    control.settings = settings.clone();
    update_tray(&app, &control);
    drop(control);
    place_overlay(&app, monitor.as_deref());
    let _ = app.emit("settings", &settings);
    Ok(())
}

#[tauri::command]
pub(crate) async fn list_devices() -> Result<Vec<OptionItem>, &'static str> {
    tauri::async_runtime::spawn_blocking(|| {
        crate::audio::devices()
            .map(|list| {
                list.into_iter()
                    .map(|(id, name)| OptionItem { id, name })
                    .collect()
            })
            .map_err(|_| "audio_unavailable")
    })
    .await
    .map_err(|_| "audio_unavailable")?
}

#[tauri::command]
pub(crate) fn list_monitors(app: AppHandle) -> Vec<OptionItem> {
    app.available_monitors()
        .unwrap_or_default()
        .iter()
        .map(|monitor| OptionItem {
            id: monitor_id(monitor),
            name: monitor
                .name()
                .cloned()
                .unwrap_or_else(|| monitor_id(monitor)),
        })
        .collect()
}

fn monitor_id(monitor: &Monitor) -> String {
    format!(
        "{}:{}:{}",
        monitor.name().map_or("", String::as_str),
        monitor.position().x,
        monitor.position().y
    )
}

pub(crate) fn place_overlay(app: &AppHandle, selected: Option<&str>) {
    let Some(overlay) = app.get_webview_window("overlay") else {
        return;
    };
    let monitor = selected
        .and_then(|id| {
            app.available_monitors()
                .ok()?
                .into_iter()
                .find(|monitor| monitor_id(monitor) == id)
        })
        .or_else(|| app.primary_monitor().ok().flatten());
    if let Some(monitor) = monitor {
        let _ = overlay.set_position(*monitor.position());
        let _ = overlay.set_size(*monitor.size());
    }
}

#[tauri::command]
pub(crate) fn get_status(state: State<'_, Application>) -> crate::Status {
    state.control.lock().unwrap().status.clone()
}

#[tauri::command]
pub(crate) fn get_subtitle(state: State<'_, Application>) -> pipeline::Subtitle {
    state.control.lock().unwrap().subtitle.clone()
}

#[tauri::command]
pub(crate) fn get_timing(state: State<'_, Application>) -> Option<timing::Timing> {
    state.control.lock().unwrap().timing.clone()
}

#[tauri::command]
pub(crate) fn get_pipeline_config() -> serde_json::Value {
    pipeline::config()
}

#[tauri::command]
pub(crate) fn start(app: AppHandle, state: State<'_, Application>) -> Result<(), &'static str> {
    start_run(&app, &state)
}

#[tauri::command]
pub(crate) fn stop(app: AppHandle, state: State<'_, Application>) {
    stop_run(&app, &state, &mut state.control.lock().unwrap());
}
