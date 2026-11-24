use crate::asr::Backend;
use crate::pipeline;
use crate::tray::update_tray;
use crate::worker;
use crate::{Application, Control};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};

fn emit_pipeline_trace(app: &AppHandle, session: u64, data: pipeline::TraceData) {
    // Raw recognition is diagnostics-only and must stay within the settings window.
    let _ = app.emit_to(
        "settings",
        "pipeline-trace",
        pipeline::Trace { session, data },
    );
}

pub(crate) fn update_status(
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

pub(crate) fn start_run(app: &AppHandle, state: &Application) -> Result<(), &'static str> {
    let mut control = state.control.lock().unwrap();
    if control.run.is_some() || state.preparing_models.load(Relaxed) {
        return Err("pipeline_busy");
    }
    let models = state.default_model_directory.clone();
    let worker = worker::path()?;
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

pub(crate) fn stop_run(app: &AppHandle, state: &Application, control: &mut Control) {
    if let Some(run) = &control.run {
        run.store(true, Relaxed);
        let session = state.session.fetch_add(1, Relaxed) + 1;
        show_subtitle(app, control, pipeline::Subtitle::clear(session, 0));
        emit_pipeline_trace(app, session, pipeline::TraceData::Reset);
    }
    update_status(app, control, "idle", None, None);
}

pub(crate) fn quit_app(app: &AppHandle) {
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

pub(crate) fn show_settings(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("settings") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

pub(crate) fn toggle_run(app: &AppHandle) {
    let state = app.state::<Application>();
    let running = state.control.lock().unwrap().run.is_some();
    if running {
        stop_run(app, &state, &mut state.control.lock().unwrap());
    } else if !state.preparing_models.load(Relaxed) {
        let _ = start_run(app, &state);
    }
}
