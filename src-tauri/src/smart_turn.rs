use crate::translation::worker_command;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::json;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

const WINDOW_SAMPLES: usize = 8 * 16_000;
// The worker answers in tens of milliseconds; a slow reply must not stall the audio loop.
const REQUEST_TIMEOUT: Duration = Duration::from_millis(500);
const START_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Deserialize)]
struct Reply {
    id: u64,
    #[serde(default)]
    ready: bool,
    probability: Option<f32>,
    error: Option<String>,
}

pub struct SmartTurn {
    child: Child,
    input: Option<ChildStdin>,
    replies: Option<Receiver<Reply>>,
    next_id: u64,
}

impl SmartTurn {
    pub fn start(
        executable: &Path,
        models: &Path,
        stop: &AtomicBool,
    ) -> Result<Self, &'static str> {
        let mut child = worker_command(executable)
            .arg("--smart-turn")
            .arg(models)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "smart_turn_unavailable")?;
        let input = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let (sender, replies) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = Vec::new();
            loop {
                line.clear();
                if reader
                    .by_ref()
                    .take(65_536)
                    .read_until(b'\n', &mut line)
                    .is_err()
                    || !line.ends_with(b"\n")
                {
                    break;
                }
                let Ok(reply) = serde_json::from_slice(&line) else {
                    break;
                };
                if sender.send(reply).is_err() {
                    break;
                }
            }
        });
        let worker = Self {
            child,
            input: Some(input),
            replies: Some(replies),
            next_id: 1,
        };
        let ready = worker.receive(0, stop, Instant::now() + START_TIMEOUT)?;
        if !ready.ready || ready.error.is_some() {
            return Err("smart_turn_unavailable");
        }
        Ok(worker)
    }

    pub fn probability(&mut self, samples: &[f32], stop: &AtomicBool) -> Result<f32, &'static str> {
        let id = self.next_id;
        self.next_id += 1;
        let audio = STANDARD.encode(
            recent_window(samples)
                .iter()
                .flat_map(|sample| sample.to_le_bytes())
                .collect::<Vec<_>>(),
        );
        let input = self.input.as_mut().ok_or("smart_turn_unavailable")?;
        writeln!(input, "{}", json!({"id": id, "audio": audio}))
            .map_err(|_| "smart_turn_unavailable")?;
        let reply = self.receive(id, stop, Instant::now() + REQUEST_TIMEOUT)?;
        reply
            .probability
            .filter(|probability| probability.is_finite())
            .map(|probability| probability.clamp(0.0, 1.0))
            .ok_or("smart_turn_unavailable")
    }

    fn receive(
        &self,
        id: u64,
        stop: &AtomicBool,
        deadline: Instant,
    ) -> Result<Reply, &'static str> {
        let replies = self.replies.as_ref().ok_or("smart_turn_unavailable")?;
        while !stop.load(Relaxed) && Instant::now() < deadline {
            match replies.recv_timeout(Duration::from_millis(50)) {
                Ok(reply) if reply.id == id => {
                    return reply
                        .error
                        .is_none()
                        .then_some(reply)
                        .ok_or("smart_turn_unavailable");
                }
                Err(RecvTimeoutError::Timeout) => {}
                _ => break,
            }
        }
        Err("smart_turn_unavailable")
    }
}

fn recent_window(samples: &[f32]) -> &[f32] {
    &samples[samples.len().saturating_sub(WINDOW_SAMPLES)..]
}

impl Drop for SmartTurn {
    fn drop(&mut self) {
        // EOF lets the worker unload ONNX Runtime and exit cleanly.
        drop(self.input.take());
        drop(self.replies.take());
        // Dropping mid-session happens inside the audio loop; do not wait two seconds like a normal stop.
        let deadline = Instant::now() + Duration::from_millis(250);
        while Instant::now() < deadline {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => std::thread::sleep(Duration::from_millis(25)),
                Err(_) => break,
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smart_turn_only_receives_the_latest_eight_seconds() {
        let mut samples = vec![0.0; 9 * 16_000];
        samples[16_000] = 0.5;
        let window = recent_window(&samples);
        assert_eq!(window.len(), WINDOW_SAMPLES);
        assert_eq!(window[0], 0.5);
    }
}
