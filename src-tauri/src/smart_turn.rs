use crate::worker;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::json;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError};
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
    child: Option<Child>,
    requests: TurnRequests,
}

struct TurnRequests {
    input: SyncSender<(u64, Vec<f32>)>,
    replies: Receiver<Reply>,
    next_id: u64,
    pending: Option<Pending>,
}

struct Pending {
    id: u64,
    deadline: Instant,
    cancelled: bool,
    probability: Option<f32>,
}

impl SmartTurn {
    pub fn start(
        executable: &Path,
        models: &Path,
        stop: &AtomicBool,
    ) -> Result<Self, &'static str> {
        let mut child = worker::command(executable)
            .arg("--smart-turn")
            .arg(models)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "smart_turn_unavailable")?;
        let mut stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let (input, requests) = mpsc::sync_channel::<(u64, Vec<f32>)>(1);
        // Encoding and writing can block on a slow worker. Keep both off the capture loop.
        std::thread::spawn(move || {
            while let Ok((id, samples)) = requests.recv() {
                let audio = STANDARD.encode(
                    samples
                        .into_iter()
                        .flat_map(f32::to_le_bytes)
                        .collect::<Vec<_>>(),
                );
                if writeln!(stdin, "{}", json!({"id": id, "audio": audio})).is_err() {
                    break;
                }
            }
        });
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
            child: Some(child),
            requests: TurnRequests::new(input, replies),
        };
        let ready = worker.receive(0, stop, Instant::now() + START_TIMEOUT)?;
        if !ready.ready || ready.error.is_some() {
            return Err("smart_turn_unavailable");
        }
        Ok(worker)
    }

    pub fn poll(&mut self, samples: &[f32]) -> Result<Option<f32>, &'static str> {
        self.requests.poll(samples, Instant::now())
    }

    pub fn cancel(&mut self) {
        self.requests.cancel();
    }

    pub fn maintain(&mut self) -> Result<(), &'static str> {
        self.requests.refresh(Instant::now())
    }

    fn receive(
        &self,
        id: u64,
        stop: &AtomicBool,
        deadline: Instant,
    ) -> Result<Reply, &'static str> {
        while !stop.load(Relaxed) && Instant::now() < deadline {
            match self
                .requests
                .replies
                .recv_timeout(Duration::from_millis(50))
            {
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

impl TurnRequests {
    fn new(input: SyncSender<(u64, Vec<f32>)>, replies: Receiver<Reply>) -> Self {
        Self {
            input,
            replies,
            next_id: 1,
            pending: None,
        }
    }

    fn cancel(&mut self) {
        if let Some(request) = self.pending.as_mut() {
            if request.probability.is_some() {
                self.pending = None;
            } else {
                // Keep its slot until the worker returns, so an old pause cannot fill the queue.
                request.cancelled = true;
            }
        }
    }

    fn refresh(&mut self, now: Instant) -> Result<(), &'static str> {
        let Some(request) = self.pending.as_mut() else {
            return Ok(());
        };
        if request.probability.is_some() {
            return Ok(());
        }
        if now >= request.deadline {
            return Err("smart_turn_unavailable");
        }
        match self.replies.try_recv() {
            Ok(reply) if reply.id == request.id && reply.error.is_none() => {
                let probability = reply
                    .probability
                    .filter(|probability| probability.is_finite())
                    .ok_or("smart_turn_unavailable")?;
                if request.cancelled {
                    self.pending = None;
                } else {
                    request.probability = Some(probability.clamp(0.0, 1.0));
                }
            }
            Err(TryRecvError::Empty) => {}
            _ => return Err("smart_turn_unavailable"),
        }
        Ok(())
    }

    fn poll(&mut self, samples: &[f32], now: Instant) -> Result<Option<f32>, &'static str> {
        self.refresh(now)?;
        if let Some(request) = self.pending.as_ref() {
            let probability = request.probability;
            if probability.is_some() {
                self.pending = None;
            }
            return Ok(probability);
        }
        let id = self.next_id;
        self.input
            .try_send((id, recent_window(samples).to_vec()))
            .map_err(|_| "smart_turn_unavailable")?;
        self.next_id += 1;
        self.pending = Some(Pending {
            id,
            deadline: now + REQUEST_TIMEOUT,
            cancelled: false,
            probability: None,
        });
        Ok(None)
    }
}

fn recent_window(samples: &[f32]) -> &[f32] {
    &samples[samples.len().saturating_sub(WINDOW_SAMPLES)..]
}

impl Drop for SmartTurn {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            std::thread::spawn(move || {
                // Dropping the request sender closes stdin once the writer drains its queue.
                let deadline = Instant::now() + Duration::from_millis(250);
                while Instant::now() < deadline {
                    match child.try_wait() {
                        Ok(Some(_)) => return,
                        Ok(None) => std::thread::sleep(Duration::from_millis(25)),
                        Err(_) => break,
                    }
                }
                // The bundled one-file launcher can have a child holding the blocked pipe open.
                // Retain the process handle so Windows cannot recycle its PID during cleanup.
                match child.try_wait() {
                    Ok(Some(_)) => return,
                    Ok(None) if kill_worker_tree(child.id()) => {}
                    _ => {
                        let _ = child.kill();
                    }
                }
                let _ = child.wait();
            });
        }
    }
}

fn kill_worker_tree(pid: u32) -> bool {
    std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .filter(|root| root.is_absolute())
        .is_some_and(|root| {
            worker::command(&root.join("System32/taskkill.exe"))
                .args(["/F", "/T", "/PID", &pid.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadline_covers_a_request_still_waiting_to_be_written() {
        let (input, _unread_requests) = mpsc::sync_channel(1);
        let (_worker, replies) = mpsc::channel();
        let mut requests = TurnRequests::new(input, replies);
        let sent_at = Instant::now();

        assert_eq!(requests.poll(&[0.0], sent_at), Ok(None));
        assert_eq!(
            requests.poll(&[0.0], sent_at + REQUEST_TIMEOUT),
            Err("smart_turn_unavailable")
        );
    }

    #[test]
    fn next_pause_does_not_use_the_cancelled_requests_reply() {
        let (input, submitted) = mpsc::sync_channel(1);
        let (worker, replies) = mpsc::channel();
        let mut requests = TurnRequests::new(input, replies);
        let now = Instant::now();

        assert_eq!(requests.poll(&[0.1], now), Ok(None));
        let (first, _) = submitted.try_recv().unwrap();
        requests.cancel();
        assert_eq!(requests.poll(&[0.2], now), Ok(None));
        assert!(submitted.try_recv().is_err());
        worker.send(reply(first, 0.9)).unwrap();
        assert_eq!(requests.poll(&[0.2], now), Ok(None));
        let (next, samples) = submitted.try_recv().unwrap();
        assert_ne!(first, next);
        assert_eq!(samples, vec![0.2]);
        worker.send(reply(next, 0.1)).unwrap();
        assert_eq!(requests.poll(&[], now), Ok(Some(0.1)));
    }

    fn reply(id: u64, probability: f32) -> Reply {
        Reply {
            id,
            ready: false,
            probability: Some(probability),
            error: None,
        }
    }

    #[test]
    fn smart_turn_only_receives_the_latest_eight_seconds() {
        let mut samples = vec![0.0; 9 * 16_000];
        samples[16_000] = 0.5;
        let window = recent_window(&samples);
        assert_eq!(window.len(), WINDOW_SAMPLES);
        assert_eq!(window[0], 0.5);
    }
}
