use crate::usage;
use crate::{Application, Control, Status};
use tauri::menu::MenuItem;
use tauri::{AppHandle, Manager, Wry};

pub(crate) struct TrayMenu {
    pub(crate) toggle: MenuItem<Wry>,
    pub(crate) settings: MenuItem<Wry>,
    pub(crate) quit: MenuItem<Wry>,
}

pub(crate) struct TrayText {
    pub(crate) start: &'static str,
    pub(crate) stop: &'static str,
    pub(crate) settings: &'static str,
    pub(crate) quit: &'static str,
}

pub(crate) fn tray_text(locale: Option<&str>) -> TrayText {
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
pub(crate) fn tray_shows_stop(status: &Status) -> bool {
    matches!(status.state, "starting" | "running")
}

pub(crate) fn update_tray(app: &AppHandle, control: &Control) {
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

#[cfg(test)]
mod tests {
    use super::{Status, tray_shows_stop};

    #[test]
    fn tray_shows_stop_only_while_subtitles_are_being_started_or_run() {
        for (state, expected) in [
            ("idle", false),
            ("error", false),
            ("starting", true),
            ("running", true),
        ] {
            let status = Status {
                state,
                ..Status::default()
            };
            assert_eq!(tray_shows_stop(&status), expected, "state {state}");
        }
    }
}
