#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod asr;
mod audio;
mod commands;
mod core;
mod draft;
mod endpoint;
mod japanese;
mod job;
mod language_route;
mod lifecycle;
mod models;
mod pipeline;
mod smart_turn;
mod timing;
mod translation;
mod tray;
mod usage;
mod vad_gain;
mod worker;

use asr::{Acceleration, AsrModel, Backend};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::mpsc;
use std::time::Duration;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{Manager, WindowEvent};

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Settings {
    pub(crate) device_id: Option<String>,
    pub(crate) asr_model: AsrModel,
    pub(crate) font_size: u32,
    pub(crate) opacity: f32,
    pub(crate) position: u32,
    pub(crate) monitor: Option<String>,
    pub(crate) locale: Option<String>,
    pub(crate) acceleration: Acceleration,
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
pub(crate) struct Status {
    pub(crate) state: &'static str,
    pub(crate) message: Option<&'static str>,
    pub(crate) backend: Option<Backend>,
    pub(crate) capture_ready: bool,
    pub(crate) detected_language: Option<String>,
    pub(crate) supported_languages: &'static [&'static str],
}

impl Default for Status {
    fn default() -> Self {
        Self {
            state: "idle",
            message: None,
            backend: None,
            capture_ready: false,
            detected_language: None,
            supported_languages: pipeline::SUPPORTED_LANGUAGES,
        }
    }
}

pub(crate) struct Control {
    pub(crate) settings: Settings,
    pub(crate) status: Status,
    pub(crate) run: Option<Arc<AtomicBool>>,
    pub(crate) quitting: bool,
    pub(crate) subtitle: pipeline::Subtitle,
    pub(crate) timing: Option<timing::Timing>,
}

impl Control {
    pub(crate) fn can_start(&self) -> bool {
        self.run.is_none() && !self.quitting
    }

    pub(crate) fn begin_quit(&mut self) -> bool {
        !std::mem::replace(&mut self.quitting, true)
    }
}

pub(crate) struct Application {
    pub(crate) directory: PathBuf,
    pub(crate) default_model_directory: PathBuf,
    pub(crate) control: Mutex<Control>,
    pub(crate) session: AtomicU64,
    pub(crate) preparing_models: AtomicBool,
    pub(crate) tray: Mutex<Option<tray::TrayMenu>>,
    // Resize events go through one coalescing writer thread, not a disk write per event.
    pub(crate) window_size: mpsc::Sender<[f64; 2]>,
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
            commands::get_settings,
            commands::save_settings,
            commands::list_devices,
            commands::list_monitors,
            models::model_directory,
            models::get_model_status,
            models::get_unused_models,
            models::clean_unused_models,
            models::prepare_models,
            commands::get_status,
            commands::get_subtitle,
            commands::get_timing,
            commands::get_pipeline_config,
            commands::start,
            commands::stop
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
                commands::place_overlay(app.handle(), settings.monitor.as_deref());
            }
            app.manage(Application {
                directory,
                default_model_directory: default_model_directory(&app.path().home_dir()?),
                control: Mutex::new(Control {
                    settings,
                    status: Status::default(),
                    run: None,
                    quitting: false,
                    subtitle: pipeline::Subtitle::clear(0, 0),
                    timing: None,
                }),
                session: AtomicU64::new(0),
                preparing_models: AtomicBool::new(false),
                tray: Mutex::new(None),
                window_size,
            });
            let text = tray::tray_text(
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
                    "toggle" => lifecycle::toggle_run(app),
                    "settings" => lifecycle::show_settings(app),
                    "quit" => {
                        let app = app.clone();
                        std::thread::spawn(move || lifecycle::quit_app(&app));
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
                .replace(tray::TrayMenu {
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
    fn quitting_blocks_start_even_after_the_worker_is_gone() {
        let mut control = super::Control {
            settings: super::Settings::default(),
            status: super::Status::default(),
            run: None,
            quitting: false,
            subtitle: super::pipeline::Subtitle::clear(0, 0),
            timing: None,
        };
        assert!(control.can_start());
        control.run = Some(super::Arc::new(super::AtomicBool::new(false)));
        assert!(!control.can_start());
        assert!(control.begin_quit());
        control.run = None;
        assert!(!control.can_start());
        assert!(!control.begin_quit());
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
