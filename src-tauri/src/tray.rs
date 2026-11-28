use crate::usage;
use crate::{Application, Control};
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
    pub(crate) stopping: &'static str,
    pub(crate) settings: &'static str,
    pub(crate) quit: &'static str,
}

pub(crate) fn tray_text(locale: Option<&str>) -> TrayText {
    if usage::uses_chinese(locale) {
        TrayText {
            start: "开启字幕",
            stop: "关闭字幕",
            stopping: "正在停止…",
            settings: "设置",
            quit: "退出",
        }
    } else {
        TrayText {
            start: "Start subtitles",
            stop: "Stop subtitles",
            stopping: "Stopping…",
            settings: "Settings",
            quit: "Quit",
        }
    }
}

fn tray_toggle(text: &TrayText, state: &str) -> (&'static str, bool) {
    match state {
        "starting" | "running" => (text.stop, true),
        "stopping" => (text.stopping, false),
        _ => (text.start, true),
    }
}

pub(crate) fn update_tray(app: &AppHandle, control: &Control) {
    let text = tray_text(control.settings.locale.as_deref());
    let (label, enabled) = tray_toggle(&text, control.status.state);
    if let Some(tray) = app.state::<Application>().tray.lock().unwrap().as_ref() {
        let _ = tray.toggle.set_text(label);
        let _ = tray.toggle.set_enabled(enabled);
        let _ = tray.settings.set_text(text.settings);
        let _ = tray.quit.set_text(text.quit);
    }
}

#[cfg(test)]
mod tests {
    use super::tray_toggle;

    #[test]
    fn stopping_disables_the_tray_toggle_until_the_worker_exits() {
        let text = super::tray_text(Some("en"));
        assert_eq!(tray_toggle(&text, "stopping"), ("Stopping…", false));
        assert_eq!(tray_toggle(&text, "idle"), ("Start subtitles", true));
    }

    #[test]
    fn tray_shows_stop_only_while_subtitles_are_being_started_or_run() {
        let text = super::tray_text(Some("en"));
        assert_eq!(tray_toggle(&text, "starting"), ("Stop subtitles", true));
        assert_eq!(tray_toggle(&text, "running"), ("Stop subtitles", true));
        assert_eq!(tray_toggle(&text, "error"), ("Start subtitles", true));
    }
}
