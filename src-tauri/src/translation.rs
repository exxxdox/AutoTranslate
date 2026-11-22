use crate::asr::Acceleration;
use serde::Deserialize;
use serde_json::json;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

pub fn worker_command(path: &Path) -> Command {
    let mut command = Command::new(path);
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW keeps the desktop UI limited to subtitles and settings.
    command
}

#[derive(Deserialize)]
struct Reply {
    id: u64,
    text: Option<String>,
    error: Option<String>,
}

pub struct Translator {
    child: Child,
    input: ChildStdin,
    output: Receiver<Reply>,
    id: u64,
    direct_ready: bool,
}

pub enum TranslationError {
    Worker,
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
        let mut child = worker_command(executable)
            .arg(model_dir.join("argos"))
            .args(["--acceleration", acceleration.id()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| TranslationError::Worker)?;
        let input = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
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
            child,
            input,
            output,
            id: 0,
            direct_ready: false,
        };
        worker.request("", "", false, stop, Duration::from_secs(25))?;
        Ok(worker)
    }

    pub fn translate(
        &mut self,
        language: &str,
        text: &str,
        finalized: bool,
        stop: &AtomicBool,
    ) -> Result<String, TranslationError> {
        let direct = finalized && !matches!(language, "zh" | "yue");
        // A first final may verify the model and start both GPU and CPU runtimes.
        let timeout = match (direct, self.direct_ready) {
            (true, false) => 80,
            (true, true) => 20,
            _ => 6,
        };
        let result = self.request(
            language,
            text,
            finalized,
            stop,
            Duration::from_secs(timeout),
        );
        if direct {
            self.direct_ready = result.is_ok();
        }
        result
    }

    fn request(
        &mut self,
        language: &str,
        text: &str,
        finalized: bool,
        stop: &AtomicBool,
        timeout: Duration,
    ) -> Result<String, TranslationError> {
        let id = self.id;
        self.id += 1;
        writeln!(
            self.input,
            "{}",
            json!({"id": id, "language": language, "text": text, "final": finalized})
        )
        .map_err(|_| TranslationError::Worker)?;
        let deadline = Instant::now() + timeout;
        while !stop.load(Ordering::Relaxed) && Instant::now() < deadline {
            match self.output.recv_timeout(Duration::from_millis(50)) {
                Ok(reply) if reply.id == id => {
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
        Err(TranslationError::Worker)
    }
}

impl Drop for Translator {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
