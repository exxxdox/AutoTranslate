#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod asr;
mod audio;
mod core;
mod pipeline;
mod smart_turn;
mod timing;
mod translation;
mod usage;

use asr::{Acceleration, AsrModel, Backend};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Manager, Monitor, State, WindowEvent, Wry};

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct Settings {
    device_id: Option<String>,
    asr_model: AsrModel,
    font_size: u32,
    opacity: f32,
    position: u32,
    monitor: Option<String>,
    locale: Option<String>,
    acceleration: Acceleration,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            device_id: None,
            asr_model: AsrModel::Low,
            font_size: 34,
            opacity: 0.75,
            position: 85,
            monitor: None,
            locale: None,
            acceleration: Acceleration::Auto,
        }
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    state: &'static str,
    message: Option<&'static str>,
    backend: Option<Backend>,
    detected_language: Option<String>,
    supported_languages: &'static [&'static str],
}

impl Default for Status {
    fn default() -> Self {
        Self {
            state: "idle",
            message: None,
            backend: None,
            detected_language: None,
            supported_languages: pipeline::SUPPORTED_LANGUAGES,
        }
    }
}

struct Control {
    settings: Settings,
    status: Status,
    run: Option<Arc<AtomicBool>>,
    subtitle: pipeline::Subtitle,
    timing: Option<timing::Timing>,
}

struct Application {
    directory: PathBuf,
    default_model_directory: PathBuf,
    control: Mutex<Control>,
    session: AtomicU64,
    preparing_models: AtomicBool,
    tray: Mutex<Option<TrayMenu>>,
    // Resize events go through one coalescing writer thread, not a disk write per event.
    window_size: mpsc::Sender<[f64; 2]>,
}

struct TrayMenu {
    toggle: MenuItem<Wry>,
    settings: MenuItem<Wry>,
    quit: MenuItem<Wry>,
}

#[derive(Serialize)]
struct OptionItem {
    id: String,
    name: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ModelProgress {
    file: String,
    downloaded: u64,
    total: u64,
}

#[derive(Deserialize, Serialize)]
struct ModelStatus {
    id: String,
    ready: bool,
    installed: usize,
    total: usize,
}

const MODEL_MANIFEST: &str = include_str!("../../sidecar/model-sources.json");

#[derive(Deserialize)]
struct ModelAsset {
    file: String,
    tier: Option<String>,
    runtime: Option<String>,
}

#[derive(Serialize)]
struct UnusedModel {
    file: String,
    bytes: u64,
}

#[tauri::command]
fn get_settings(state: State<'_, Application>) -> Settings {
    state.control.lock().unwrap().settings.clone()
}

#[tauri::command]
fn save_settings(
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
async fn list_devices() -> Result<Vec<OptionItem>, &'static str> {
    tauri::async_runtime::spawn_blocking(|| {
        audio::devices()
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
fn list_monitors(app: AppHandle) -> Vec<OptionItem> {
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

fn place_overlay(app: &AppHandle, selected: Option<&str>) {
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
fn model_directory(state: State<'_, Application>) -> String {
    state.default_model_directory.to_string_lossy().into_owned()
}

fn worker_path() -> Result<PathBuf, &'static str> {
    #[cfg(debug_assertions)]
    {
        let path = std::env::var_os("AUTO_TRANSLATE_ARGOS")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("binaries/argos-worker-x86_64-pc-windows-msvc.exe")
            });
        if path.is_file() {
            return Ok(path);
        }
    }
    let path = std::env::current_exe()
        .map_err(|_| "translator_unavailable")?
        .with_file_name("argos-worker.exe");
    path.is_file()
        .then_some(path)
        .ok_or("translator_unavailable")
}

#[tauri::command]
async fn get_model_status(
    app: AppHandle,
    asr_model: AsrModel,
) -> Result<Vec<ModelStatus>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Application>();
        let output = translation::worker_command(&worker_path()?)
            .arg("--model-status")
            .arg(&state.default_model_directory)
            .args(["--asr-model", asr_model.id()])
            .output()
            .map_err(|_| "model_status_failed")?;
        if !output.status.success() {
            return Err("model_status_failed");
        }
        serde_json::from_slice(&output.stdout).map_err(|_| "model_status_failed")
    })
    .await
    .map_err(|_| "model_status_failed")?
}

fn unused_model_files(
    root: &Path,
    model: AsrModel,
    acceleration: Acceleration,
) -> Result<Vec<UnusedModel>, &'static str> {
    // Junctions can redirect an otherwise regular filename outside the model directory.
    const REPARSE_POINT: u32 = 0x400;
    for directory in root.ancestors() {
        match fs::symlink_metadata(directory) {
            Ok(metadata)
                if metadata.is_dir() && metadata.file_attributes() & REPARSE_POINT == 0 => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && directory == root => {
                return Ok(Vec::new());
            }
            _ => return Err("model_cleanup_failed"),
        }
    }
    let assets: Vec<ModelAsset> =
        serde_json::from_str(MODEL_MANIFEST).map_err(|_| "model_cleanup_failed")?;
    let mut files = Vec::new();
    for asset in assets {
        let unused = asset.tier.as_deref().is_some_and(|tier| tier != model.id())
            || (acceleration == Acceleration::Cpu && asset.runtime.as_deref() == Some("gpu"));
        if !unused {
            continue;
        }
        if Path::new(&asset.file)
            .file_name()
            .and_then(|name| name.to_str())
            != Some(&asset.file)
        {
            return Err("model_cleanup_failed");
        }
        match fs::symlink_metadata(root.join(&asset.file)) {
            Ok(metadata)
                if metadata.is_file() && metadata.file_attributes() & REPARSE_POINT == 0 =>
            {
                files.push(UnusedModel {
                    file: asset.file,
                    bytes: metadata.len(),
                });
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("model_cleanup_failed"),
        }
    }
    Ok(files)
}

fn clean_model_files(
    root: &Path,
    model: AsrModel,
    acceleration: Acceleration,
    confirmed: &[String],
) -> Result<usize, &'static str> {
    let files = unused_model_files(root, model, acceleration)?;
    if !files.iter().map(|item| &item.file).eq(confirmed) {
        return Err("model_cleanup_changed");
    }
    for item in &files {
        fs::remove_file(root.join(&item.file)).map_err(|_| "model_cleanup_failed")?;
    }
    Ok(files.len())
}

#[tauri::command]
async fn get_unused_models(app: AppHandle) -> Result<Vec<UnusedModel>, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Application>();
        let control = state.control.lock().unwrap();
        if control.run.is_some() || state.preparing_models.load(Relaxed) {
            return Err("pipeline_busy");
        }
        unused_model_files(
            &state.default_model_directory,
            control.settings.asr_model,
            control.settings.acceleration,
        )
    })
    .await
    .map_err(|_| "model_cleanup_failed")?
}

#[tauri::command]
async fn clean_unused_models(app: AppHandle, files: Vec<String>) -> Result<usize, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Application>();
        // Keep the current preset and the idle/download state stable until deletion finishes.
        let control = state.control.lock().unwrap();
        if control.run.is_some() || state.preparing_models.load(Relaxed) {
            return Err("pipeline_busy");
        }
        clean_model_files(
            &state.default_model_directory,
            control.settings.asr_model,
            control.settings.acceleration,
            &files,
        )
    })
    .await
    .map_err(|_| "model_cleanup_failed")?
}

#[tauri::command]
async fn prepare_models(app: AppHandle, group: String) -> Result<String, &'static str> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Application>();
        let (path, model) = {
            let control = state.control.lock().unwrap();
            // Downloads can replace weights, so they must not overlap an active recognizer.
            if control.run.is_some() || state.preparing_models.swap(true, Relaxed) {
                return Err("pipeline_busy");
            }
            (
                state.default_model_directory.clone(),
                control.settings.asr_model,
            )
        };
        let result = (|| {
            let mut child = translation::worker_command(&worker_path()?)
                .arg("--prepare-models")
                .arg(&path)
                .arg("--asr-model")
                .arg(model.id())
                .arg("--model-group")
                .arg(&group)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .map_err(|_| "model_setup_failed")?;
            if let Some(stderr) = child.stderr.take() {
                // The sidecar reports download progress as prefixed JSON lines.
                for line in BufReader::new(stderr).lines().map_while(|line| line.ok()) {
                    if let Some(payload) = line.strip_prefix("AUTOTRANSLATE_PROGRESS ")
                        && let Ok(progress) = serde_json::from_str::<ModelProgress>(payload)
                    {
                        let _ = app.emit_to("settings", "model-progress", progress);
                    }
                }
            }
            if !child.wait().map_err(|_| "model_setup_failed")?.success() {
                return Err("model_setup_failed");
            }
            Ok(path.to_string_lossy().into_owned())
        })();
        let mut control = state.control.lock().unwrap();
        state.preparing_models.store(false, Relaxed);
        if result.is_ok()
            && control.settings.asr_model == model
            && state.default_model_directory == path
            // A download from a different stage cannot clear the last missing-model error.
            && matches!(
                (control.status.message, group.as_str()),
                (Some("asr_model_missing"), "recognition")
                    | (Some("vad_model_missing"), "vad")
                    | (Some("smart_turn_unavailable"), "smartTurn")
                    | (Some("qwen_runtime_missing"), "runtime" | "gpuRuntime")
                    | (Some("model_missing"), "runtime" | "liveTranslation" | "finalTranslation")
            )
        {
            update_status(&app, &mut control, "idle", None, None);
        }
        result
    })
    .await
    .map_err(|_| "model_setup_failed")?
}

#[tauri::command]
fn get_status(state: State<'_, Application>) -> Status {
    state.control.lock().unwrap().status.clone()
}

#[tauri::command]
fn get_subtitle(state: State<'_, Application>) -> pipeline::Subtitle {
    state.control.lock().unwrap().subtitle.clone()
}

#[tauri::command]
fn get_timing(state: State<'_, Application>) -> Option<timing::Timing> {
    state.control.lock().unwrap().timing.clone()
}

#[tauri::command]
fn get_pipeline_config() -> serde_json::Value {
    pipeline::config()
}

fn emit_pipeline_trace(app: &AppHandle, session: u64, data: pipeline::TraceData) {
    // Raw recognition is diagnostics-only and must stay within the settings window.
    let _ = app.emit_to(
        "settings",
        "pipeline-trace",
        pipeline::Trace { session, data },
    );
}

fn update_status(
    app: &AppHandle,
    control: &mut Control,
    state: &'static str,
    message: Option<&'static str>,
    backend: Option<Backend>,
) {
    if control.status.state == state
        && control.status.message == message
        && control.status.backend == backend
    {
        return;
    }
    control.status.state = state;
    control.status.message = message;
    control.status.backend = backend;
    // A stopped or newly starting session must wait for its own speech.
    if state != "running" {
        control.status.detected_language = None;
    }
    let _ = app.emit("status", &control.status);
    update_tray(app, control);
}

fn show_subtitle(app: &AppHandle, control: &mut Control, subtitle: pipeline::Subtitle) -> bool {
    // The initial subtitle can arrive while the hidden WebView is still loading.
    control.subtitle = subtitle;
    let subtitle = &control.subtitle;
    if let Some(overlay) = app.get_webview_window("overlay") {
        if subtitle.stage != "clear" {
            let _ = overlay.show();
        }
        let dispatched = app.emit_to("overlay", "subtitle", subtitle).is_ok();
        if subtitle.stage == "clear" {
            let _ = overlay.hide();
        }
        return dispatched;
    }
    false
}

fn start_run(app: &AppHandle, state: &Application) -> Result<(), &'static str> {
    let mut control = state.control.lock().unwrap();
    if control.run.is_some() || state.preparing_models.load(Relaxed) {
        return Err("pipeline_busy");
    }
    let models = state.default_model_directory.clone();
    let worker = worker_path()?;
    let device = control.settings.device_id.clone();
    let acceleration = control.settings.acceleration;
    let asr_model = control.settings.asr_model;
    let stop = Arc::new(AtomicBool::new(false));
    control.run = Some(Arc::clone(&stop));
    control.timing = None;
    let _ = app.emit("timing", &control.timing);
    let session = state.session.fetch_add(1, Relaxed) + 1;
    emit_pipeline_trace(app, session, pipeline::TraceData::Reset);
    update_status(app, &mut control, "starting", None, None);
    drop(control);
    let app = app.clone();
    std::thread::spawn(move || {
        let state = app.state::<Application>();
        let result = pipeline::run(
            pipeline::Inputs {
                model_dir: &models,
                asr_model,
                worker: &worker,
                device: device.as_deref(),
                acceleration,
                stop: &stop,
                session: &state.session,
            },
            |event| {
                let mut control = state.control.lock().unwrap();
                if stop.load(Relaxed) {
                    return;
                }
                match event {
                    pipeline::Event::Subtitle(subtitle, clock) => {
                        let trace = (subtitle.session, subtitle.segment, subtitle.stage);
                        if !show_subtitle(&app, &mut control, subtitle) {
                            return;
                        }
                        if trace.2 != "clear" {
                            emit_pipeline_trace(
                                &app,
                                trace.0,
                                pipeline::TraceData::Dispatch {
                                    segment: trace.1,
                                    phase: trace.2,
                                },
                            );
                        }
                        if let Some(clock) = clock {
                            let timing = clock.dispatched(Instant::now());
                            #[cfg(debug_assertions)]
                            if let Ok(line) = serde_json::to_string(&timing) {
                                eprintln!("[subtitle timing] {line}");
                            }
                            control.timing = Some(timing);
                            let _ = app.emit("timing", &control.timing);
                        }
                    }
                    pipeline::Event::Running(backend, warning) => {
                        update_status(&app, &mut control, "running", warning, Some(backend))
                    }
                    pipeline::Event::DetectedLanguage(language) => {
                        if control.status.detected_language != language {
                            control.status.detected_language = language;
                            let _ = app.emit("status", &control.status);
                        }
                    }
                    pipeline::Event::Trace(trace) => {
                        if trace.session == state.session.load(Relaxed) {
                            emit_pipeline_trace(&app, trace.session, trace.data);
                        }
                    }
                }
            },
        );
        let mut control = state.control.lock().unwrap();
        control.run = None;
        let session = state.session.fetch_add(1, Relaxed) + 1;
        show_subtitle(&app, &mut control, pipeline::Subtitle::clear(session, 0));
        emit_pipeline_trace(&app, session, pipeline::TraceData::Reset);
        match result {
            Err(code) if control.status.state != "idle" => {
                update_status(&app, &mut control, "error", Some(code), None)
            }
            _ => update_status(&app, &mut control, "idle", None, None),
        }
    });
    Ok(())
}

#[tauri::command]
fn start(app: AppHandle, state: State<'_, Application>) -> Result<(), &'static str> {
    start_run(&app, &state)
}

fn stop_run(app: &AppHandle, state: &Application, control: &mut Control) {
    if let Some(run) = &control.run {
        run.store(true, Relaxed);
        let session = state.session.fetch_add(1, Relaxed) + 1;
        show_subtitle(app, control, pipeline::Subtitle::clear(session, 0));
        emit_pipeline_trace(app, session, pipeline::TraceData::Reset);
    }
    update_status(app, control, "idle", None, None);
}

#[tauri::command]
fn stop(app: AppHandle, state: State<'_, Application>) {
    stop_run(&app, &state, &mut state.control.lock().unwrap());
}

fn quit_app(app: &AppHandle) {
    let state = app.state::<Application>();
    stop_run(app, &state, &mut state.control.lock().unwrap());
    // Let the translation child observe cancellation before exiting the process.
    for _ in 0..40 {
        if state.control.lock().unwrap().run.is_none() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    app.exit(0);
}

fn show_settings(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("settings") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn toggle_run(app: &AppHandle) {
    let state = app.state::<Application>();
    let running = state.control.lock().unwrap().run.is_some();
    if running {
        stop_run(app, &state, &mut state.control.lock().unwrap());
    } else if !state.preparing_models.load(Relaxed) {
        let _ = start_run(app, &state);
    }
}

struct TrayText {
    start: &'static str,
    stop: &'static str,
    settings: &'static str,
    quit: &'static str,
}

fn tray_text(locale: Option<&str>) -> TrayText {
    if usage::uses_chinese(locale) {
        TrayText {
            start: "开启字幕",
            stop: "关闭字幕",
            settings: "设置",
            quit: "退出",
        }
    } else {
        TrayText {
            start: "Start subtitles",
            stop: "Stop subtitles",
            settings: "Settings",
            quit: "Quit",
        }
    }
}

// Tray follows the user-visible run state, not the worker thread: stop_run sets
// "idle" immediately but keeps `run` alive until the pipeline thread exits, and
// the later update_status("idle") is deduplicated, so a run-based label goes stale.
fn tray_shows_stop(status: &Status) -> bool {
    matches!(status.state, "starting" | "running")
}

fn update_tray(app: &AppHandle, control: &Control) {
    let text = tray_text(control.settings.locale.as_deref());
    let running = tray_shows_stop(&control.status);
    if let Some(tray) = app.state::<Application>().tray.lock().unwrap().as_ref() {
        let _ = tray
            .toggle
            .set_text(if running { text.stop } else { text.start });
        let _ = tray.settings.set_text(text.settings);
        let _ = tray.quit.set_text(text.quit);
    }
}

fn default_model_directory(home: &Path) -> PathBuf {
    // Models use the same home-relative directory as the settings.
    config_directory(home)
}

const WINDOW_SIZE_FILE: &str = "window.json";
const MIN_WINDOW_WIDTH: f64 = 760.0;
const MIN_WINDOW_HEIGHT: f64 = 680.0;

fn config_directory(home: &Path) -> PathBuf {
    // Keep settings next to the models under the user's home, not in roaming AppData.
    home.join(".config").join("auto-translate")
}

fn parse_window_size(bytes: &[u8]) -> Option<(f64, f64)> {
    let [width, height] = serde_json::from_slice::<[f64; 2]>(bytes).ok()?;
    let valid = width.is_finite()
        && height.is_finite()
        && (MIN_WINDOW_WIDTH..=10_000.0).contains(&width)
        && (MIN_WINDOW_HEIGHT..=10_000.0).contains(&height);
    valid.then_some((width, height))
}

fn read_window_size(directory: &Path) -> Option<(f64, f64)> {
    parse_window_size(&fs::read(directory.join(WINDOW_SIZE_FILE)).ok()?)
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            if let Some(window) = app.get_webview_window("settings") {
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
            }
        }))
        .invoke_handler(tauri::generate_handler![
            get_settings,
            save_settings,
            list_devices,
            list_monitors,
            model_directory,
            get_model_status,
            get_unused_models,
            clean_unused_models,
            prepare_models,
            get_status,
            get_subtitle,
            get_timing,
            get_pipeline_config,
            start,
            stop
        ])
        .setup(|app| {
            let directory = config_directory(&app.path().home_dir()?);
            #[cfg(debug_assertions)]
            let directory = std::env::var_os("AUTOTRANSLATE_TEST_DATA")
                .map(PathBuf::from)
                .unwrap_or(directory);
            let _ = fs::create_dir_all(&directory);
            let settings: Settings = fs::read(directory.join("settings.json"))
                .ok()
                .and_then(|data| serde_json::from_slice(&data).ok())
                .unwrap_or_default();
            let (window_size, window_size_events) = mpsc::channel::<[f64; 2]>();
            let size_directory = directory.clone();
            std::thread::spawn(move || {
                while let Ok(mut size) = window_size_events.recv() {
                    // Wait for the drag to pause so one resize writes one file.
                    while let Ok(next) = window_size_events.recv_timeout(Duration::from_millis(300))
                    {
                        size = next;
                    }
                    if let Ok(bytes) = serde_json::to_vec(&size) {
                        let _ = fs::write(size_directory.join(WINDOW_SIZE_FILE), bytes);
                    }
                }
            });
            if let Some((width, height)) = read_window_size(&directory)
                && let Some(window) = app.get_webview_window("settings")
            {
                window.set_size(tauri::LogicalSize::new(width, height))?;
                window.center()?;
            }
            if let Some(overlay) = app.get_webview_window("overlay") {
                overlay.set_ignore_cursor_events(true)?;
                place_overlay(app.handle(), settings.monitor.as_deref());
            }
            app.manage(Application {
                directory,
                default_model_directory: default_model_directory(&app.path().home_dir()?),
                control: Mutex::new(Control {
                    settings,
                    status: Status::default(),
                    run: None,
                    subtitle: pipeline::Subtitle::clear(0, 0),
                    timing: None,
                }),
                session: AtomicU64::new(0),
                preparing_models: AtomicBool::new(false),
                tray: Mutex::new(None),
                window_size,
            });
            let text = tray_text(
                app.state::<Application>()
                    .control
                    .lock()
                    .unwrap()
                    .settings
                    .locale
                    .as_deref(),
            );
            let toggle = MenuItem::with_id(app, "toggle", text.start, true, None::<&str>)?;
            let settings_item =
                MenuItem::with_id(app, "settings", text.settings, true, None::<&str>)?;
            let quit_item = MenuItem::with_id(app, "quit", text.quit, true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&toggle, &settings_item, &quit_item])?;
            let mut tray = TrayIconBuilder::with_id("main")
                .menu(&menu)
                .tooltip("AutoTranslate")
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "toggle" => toggle_run(app),
                    "settings" => show_settings(app),
                    "quit" => {
                        let app = app.clone();
                        std::thread::spawn(move || quit_app(&app));
                    }
                    _ => {}
                });
            if let Some(icon) = app.default_window_icon().cloned() {
                tray = tray.icon(icon);
            }
            tray.build(app)?;
            app.state::<Application>()
                .tray
                .lock()
                .unwrap()
                .replace(TrayMenu {
                    toggle,
                    settings: settings_item,
                    quit: quit_item,
                });
            usage::spawn(app.handle().clone());
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() != "settings" {
                return;
            }
            let size = match event {
                WindowEvent::Resized(size) => {
                    Some((*size).to_logical::<f64>(window.scale_factor().unwrap_or(1.0)))
                }
                WindowEvent::CloseRequested { api, .. } => {
                    api.prevent_close();
                    let size = window.inner_size().ok();
                    let _ = window.hide();
                    // Flush the final drag result instead of waiting for another resize event.
                    size.map(|size| size.to_logical::<f64>(window.scale_factor().unwrap_or(1.0)))
                }
                _ => None,
            };
            let Some(size) = size else { return };
            // A maximized window reports the screen size, not the size the user dragged to.
            if window.is_maximized().unwrap_or(false) {
                return;
            }
            if let Some(state) = window.app_handle().try_state::<Application>() {
                let _ = state.window_size.send([size.width, size.height]);
            }
        })
        .run(tauri::generate_context!())
        .expect("failed to run AutoTranslate");
}

#[cfg(test)]
mod tests {
    #[test]
    fn cleanup_only_removes_confirmed_inactive_model_files() {
        use super::{Acceleration, AsrModel, clean_model_files, unused_model_files};
        use std::fs;
        use std::path::Path;
        use std::time::{SystemTime, UNIX_EPOCH};

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join(format!("tmp/unused-models-{nonce}"));
        fs::create_dir_all(&root).unwrap();
        let active = "Qwen3-ASR-0.6B-Q8_0.gguf";
        let inactive = "Qwen3-ASR-0.6B-BF16.gguf";
        let projector = "mmproj-Qwen3-ASR-0.6B-BF16.gguf";
        let gpu = "llama-b12606-bin-win-vulkan-x64.zip";
        let preserved = [
            active,
            "mmproj-Qwen3-ASR-0.6B-Q8_0.gguf",
            "llama-b12606-bin-win-cpu-x64.zip",
            "Hy-MT2-1.8B-Q4_K_M.gguf",
            "ggml-silero-v6.2.0.bin",
            "my-audio.gguf",
        ];
        for name in preserved.into_iter().chain([inactive, projector, gpu]) {
            fs::write(root.join(name), b"fixture").unwrap();
        }
        let non_regular = root.join("Qwen3-ASR-1.7B-Q8_0.gguf");
        fs::create_dir(&non_regular).unwrap();
        fs::write(non_regular.join("keep.txt"), b"fixture").unwrap();

        let files = unused_model_files(&root, AsrModel::Low, Acceleration::Cpu).unwrap();
        assert_eq!(
            files
                .iter()
                .map(|item| item.file.as_str())
                .collect::<Vec<_>>(),
            [inactive, projector, gpu]
        );
        assert!(files.iter().all(|item| item.bytes == 7));
        let confirmed: Vec<_> = files.into_iter().map(|item| item.file).collect();

        assert_eq!(
            clean_model_files(&root, AsrModel::Medium, Acceleration::Cpu, &confirmed),
            Err("model_cleanup_changed")
        );
        assert_eq!(
            clean_model_files(&root, AsrModel::Low, Acceleration::Auto, &confirmed),
            Err("model_cleanup_changed")
        );
        assert!(root.join(inactive).exists() && root.join(gpu).exists());

        assert_eq!(
            clean_model_files(&root, AsrModel::Low, Acceleration::Cpu, &confirmed),
            Ok(3)
        );
        for name in preserved {
            assert!(root.join(name).is_file());
            fs::remove_file(root.join(name)).unwrap();
        }
        assert!(
            [inactive, projector, gpu]
                .iter()
                .all(|name| !root.join(name).exists())
        );
        assert!(non_regular.join("keep.txt").is_file());
        fs::remove_file(non_regular.join("keep.txt")).unwrap();
        fs::remove_dir(non_regular).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn tray_shows_stop_only_while_subtitles_are_being_started_or_run() {
        use super::{Status, tray_shows_stop};
        for (state, expected) in [
            ("idle", false),
            ("error", false),
            ("starting", true),
            ("running", true),
        ] {
            let mut status = Status::default();
            status.state = state;
            assert_eq!(tray_shows_stop(&status), expected, "state {state}");
        }
    }

    #[test]
    fn status_distinguishes_detection_from_languages_supported_for_subtitles() {
        let mut status = super::Status::default();
        let idle = serde_json::to_value(&status).unwrap();
        assert_eq!(idle["detectedLanguage"], serde_json::Value::Null);
        assert_eq!(
            idle["supportedLanguages"],
            serde_json::json!([
                "zh", "yue", "en", "ar", "de", "fr", "es", "pt", "it", "ko", "ru", "th", "vi", "ja"
            ])
        );

        status.detected_language = Some("id".into());
        let detected = serde_json::to_value(&status).unwrap();
        assert_eq!(detected["detectedLanguage"], "id");
        assert_eq!(detected["supportedLanguages"], idle["supportedLanguages"]);
    }

    #[test]
    fn old_settings_load_with_automatic_acceleration() {
        let settings: super::Settings = serde_json::from_str(r#"{"fontSize":40}"#).unwrap();
        assert_eq!(settings.acceleration, super::Acceleration::Auto);
        assert_eq!(settings.asr_model, super::AsrModel::Low);
        assert_eq!(settings.font_size, 40);
    }

    #[test]
    fn saved_recognizer_presets_match_the_download_manifest() {
        let manifest: Vec<serde_json::Value> = serde_json::from_str(super::MODEL_MANIFEST).unwrap();
        for preset in ["low", "medium", "high"] {
            let settings: super::Settings =
                serde_json::from_value(serde_json::json!({"asrModel": preset})).unwrap();
            assert_eq!(settings.asr_model.id(), preset);
            for role in ["weights", "projector"] {
                assert!(
                    manifest
                        .iter()
                        .any(|entry| entry["tier"] == preset && entry["role"] == role)
                );
            }
        }
    }

    #[test]
    fn models_share_the_settings_directory() {
        let home = std::path::Path::new(r"C:\Users\Sample");
        assert_eq!(
            super::default_model_directory(home),
            home.join(r".config\auto-translate")
        );
    }

    #[test]
    fn settings_directory_is_under_the_users_config() {
        let home = std::path::Path::new(r"C:\Users\Sample");
        assert_eq!(
            super::config_directory(home),
            home.join(r".config\auto-translate")
        );
    }

    #[test]
    fn only_plausible_window_sizes_are_restored() {
        use super::parse_window_size;
        assert_eq!(parse_window_size(b"[1100.0, 820.0]"), Some((1100.0, 820.0)));
        assert_eq!(parse_window_size(b"[500.0, 400.0]"), None);
        assert_eq!(parse_window_size(b"[1200.0, 20000.0]"), None);
        assert_eq!(parse_window_size(b"not json"), None);
    }
}
