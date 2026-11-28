use crate::asr::Acceleration;
use crate::worker;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

#[derive(Deserialize)]
struct Reply {
    id: u64,
    text: Option<String>,
    error: Option<String>,
    state: Option<String>,
    route: Option<TranslationRoute>,
    ready: Option<bool>,
    #[serde(default)]
    cancelled: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TranslationRoute {
    Passthrough,
    Argos,
    HyMt,
    HyMtVulkan,
}

pub struct Translator {
    process: worker::IsolatedProcess,
    output: Receiver<Reply>,
    id: u64,
    vulkan: bool,
    direct_ready: bool,
}

#[derive(Debug)]
pub enum TranslationError {
    Worker,
    Cancelled,
    CancelTimeout,
    Unsupported,
    Models,
    Request,
}

impl Translator {
    pub fn start(
        executable: &Path,
        model_dir: &Path,
        acceleration: Acceleration,
        stop: &AtomicBool,
    ) -> Result<Self, TranslationError> {
        Self::start_worker(executable, model_dir, acceleration, false, stop)
    }

    pub fn start_without_vulkan(
        executable: &Path,
        model_dir: &Path,
        acceleration: Acceleration,
        stop: &AtomicBool,
    ) -> Result<Self, TranslationError> {
        Self::start_worker(executable, model_dir, acceleration, true, stop)
    }

    fn start_worker(
        executable: &Path,
        model_dir: &Path,
        acceleration: Acceleration,
        disable_vulkan: bool,
        stop: &AtomicBool,
    ) -> Result<Self, TranslationError> {
        let mut command = worker::command(executable);
        command
            .arg(model_dir.join("argos"))
            .args(["--acceleration", acceleration.id()]);
        if disable_vulkan {
            command.arg("--disable-vulkan-translation");
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut process =
            worker::IsolatedProcess::spawn(&mut command).map_err(|_| TranslationError::Worker)?;
        let stdout = process.child.stdout.take().expect("piped stdout");
        let (sender, output) = mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut buffer = Vec::new();
            loop {
                buffer.clear();
                if reader
                    .by_ref()
                    .take(65_536)
                    .read_until(b'\n', &mut buffer)
                    .is_err()
                    || !buffer.ends_with(b"\n")
                {
                    break;
                }
                let Ok(reply) = serde_json::from_slice(&buffer) else {
                    break;
                };
                if sender.send(reply).is_err() {
                    break;
                }
            }
        });
        let mut worker = Self {
            process,
            output,
            id: 0,
            vulkan: acceleration == Acceleration::Gpu && !disable_vulkan,
            direct_ready: false,
        };
        let id = worker.send("", "", false)?;
        receive_reply(
            id,
            worker.process.child.stdin.as_mut().expect("piped stdin"),
            &worker.output,
            stop,
            Duration::from_secs(25),
            || false,
            |_, _| {},
        )?;
        Ok(worker)
    }

    pub fn translate(
        &mut self,
        language: &str,
        text: &str,
        finalized: bool,
        stop: &AtomicBool,
        should_cancel: impl Fn() -> bool,
        mut on_route: impl FnMut(TranslationRoute, bool),
    ) -> Result<String, TranslationError> {
        let direct = (finalized || self.vulkan) && !matches!(language, "zh" | "yue");
        // A GPU final can encounter a cold CPU fallback even after Vulkan was warmed.
        let timeout = if !direct {
            6
        } else if !self.direct_ready || (finalized && self.vulkan) {
            80
        } else {
            20
        };
        let id = self.send(language, text, finalized)?;
        let mut route = None;
        let result = receive_reply(
            id,
            self.process.child.stdin.as_mut().expect("piped stdin"),
            &self.output,
            stop,
            Duration::from_secs(timeout),
            || !finalized && should_cancel(),
            |actual, ready| {
                route = Some(actual);
                on_route(actual, ready);
            },
        );
        if matches!(
            route,
            Some(TranslationRoute::HyMt | TranslationRoute::HyMtVulkan)
        ) {
            self.direct_ready = result.is_ok();
        }
        result
    }

    fn send(
        &mut self,
        language: &str,
        text: &str,
        finalized: bool,
    ) -> Result<u64, TranslationError> {
        let id = self.id;
        self.id += 1;
        writeln!(
            self.process.child.stdin.as_mut().expect("piped stdin"),
            "{}",
            json!({"id": id, "language": language, "text": text, "final": finalized})
        )
        .map_err(|_| TranslationError::Worker)?;
        Ok(id)
    }
}

fn receive_reply(
    id: u64,
    input: &mut impl Write,
    output: &Receiver<Reply>,
    stop: &AtomicBool,
    timeout: Duration,
    should_cancel: impl Fn() -> bool,
    mut on_route: impl FnMut(TranslationRoute, bool),
) -> Result<String, TranslationError> {
    let mut deadline = Instant::now() + timeout;
    let mut route = None;
    let mut ready = false;
    let mut cancelled = false;
    while !stop.load(Ordering::Relaxed) && Instant::now() < deadline {
        if !cancelled && route == Some(TranslationRoute::HyMtVulkan) && should_cancel() {
            writeln!(input, "{}", json!({"cancel": id}))
                .map_err(|_| TranslationError::CancelTimeout)?;
            cancelled = true;
            if ready {
                deadline = deadline.min(Instant::now() + Duration::from_secs(2));
            }
        }
        match output.recv_timeout(Duration::from_millis(25)) {
            Ok(reply) if reply.id == id => {
                if reply.state.as_deref() == Some("working") {
                    let is_ready = reply.ready.unwrap_or(true);
                    if let Some(actual) = reply.route
                        && (route != Some(actual) || ready != is_ready)
                    {
                        route = Some(actual);
                        on_route(actual, is_ready);
                    }
                    // A cancelled cold request can reuse the work of starting the server.
                    if cancelled && is_ready && !ready {
                        deadline = deadline.min(Instant::now() + Duration::from_secs(2));
                    }
                    ready = is_ready;
                    continue;
                }
                if cancelled
                    || reply.cancelled
                    || (route == Some(TranslationRoute::HyMtVulkan) && should_cancel())
                {
                    return Err(TranslationError::Cancelled);
                }
                return match reply.error.as_deref() {
                    Some("missing_models") => Err(TranslationError::Models),
                    Some("unsupported_language") => Err(TranslationError::Unsupported),
                    Some(_) => Err(TranslationError::Request),
                    None => reply.text.ok_or(TranslationError::Worker),
                };
            }
            Err(RecvTimeoutError::Timeout) => {}
            _ => break,
        }
    }
    if cancelled || (route == Some(TranslationRoute::HyMtVulkan) && should_cancel()) {
        Err(TranslationError::CancelTimeout)
    } else {
        Err(TranslationError::Worker)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropping_translator_allows_the_worker_to_clean_up_after_eof() {
        let powershell = Path::new(&std::env::var_os("SystemRoot").unwrap())
            .join("System32/WindowsPowerShell/v1.0/powershell.exe");
        let mut process = worker::IsolatedProcess::spawn(
            worker::command(&powershell)
                .args(["-NoProfile", "-NonInteractive", "-Command"])
                .arg("$null = [Console]::In.ReadToEnd(); [Console]::WriteLine('graceful')")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped()),
        )
        .unwrap();
        let mut stdout = process.child.stdout.take().unwrap();
        let (_sender, output) = mpsc::channel();
        let translator = Translator {
            process,
            output,
            id: 0,
            vulkan: false,
            direct_ready: false,
        };
        drop(translator);

        let mut cleanup_message = String::new();
        stdout.read_to_string(&mut cleanup_message).unwrap();
        assert_eq!(cleanup_message.trim(), "graceful");
    }

    #[test]
    fn vulkan_draft_sends_one_cancel_and_waits_for_the_matching_terminal_reply() {
        let (sender, receiver) = mpsc::channel();
        for line in [
            r#"{"id":8,"state":"working","route":"hyMtVulkan","ready":false}"#,
            r#"{"id":8,"state":"working","route":"hyMtVulkan","ready":true}"#,
            r#"{"id":8,"cancelled":true}"#,
            r#"{"id":9,"text":"定稿"}"#,
        ] {
            sender.send(serde_json::from_str(line).unwrap()).unwrap();
        }
        let mut written = Vec::new();
        let stop = AtomicBool::new(false);
        let mut route = None;
        let result = receive_reply(
            8,
            &mut written,
            &receiver,
            &stop,
            Duration::from_secs(1),
            || true,
            |value, ready| route = Some((value, ready)),
        );
        assert!(matches!(result, Err(TranslationError::Cancelled)));
        assert_eq!(route, Some((TranslationRoute::HyMtVulkan, true)));
        assert_eq!(
            String::from_utf8(written).unwrap().trim(),
            r#"{"cancel":8}"#
        );
        assert_eq!(receiver.try_recv().unwrap().id, 9);
    }

    #[test]
    fn argos_route_does_not_receive_vulkan_preemption_control() {
        let (sender, receiver) = mpsc::channel();
        for line in [
            r#"{"id":3,"state":"working","route":"argos"}"#,
            r#"{"id":3,"text":"草稿"}"#,
        ] {
            sender.send(serde_json::from_str(line).unwrap()).unwrap();
        }
        let mut written = Vec::new();
        let stop = AtomicBool::new(false);
        let result = receive_reply(
            3,
            &mut written,
            &receiver,
            &stop,
            Duration::from_secs(1),
            || true,
            |_, _| {},
        );
        assert_eq!(result.unwrap(), "草稿");
        assert!(written.is_empty());
    }

    #[test]
    fn a_finished_draft_is_suppressed_if_a_final_arrives_with_its_reply() {
        let (sender, receiver) = mpsc::channel();
        for line in [
            r#"{"id":3,"state":"working","route":"hyMtVulkan"}"#,
            r#"{"id":3,"text":"草稿"}"#,
        ] {
            sender.send(serde_json::from_str(line).unwrap()).unwrap();
        }
        let mut written = Vec::new();
        let stop = AtomicBool::new(false);
        let polled = std::cell::Cell::new(false);
        let result = receive_reply(
            3,
            &mut written,
            &receiver,
            &stop,
            Duration::from_secs(1),
            || polled.replace(true),
            |_, _| {},
        );
        assert!(matches!(result, Err(TranslationError::Cancelled)));
        assert!(written.is_empty());
    }
}
