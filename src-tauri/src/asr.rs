use crate::worker;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AsrModel {
    #[default]
    Low,
    Medium,
    High,
}

impl AsrModel {
    pub fn id(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Acceleration {
    #[default]
    Auto,
    Cpu,
    Gpu,
}

impl Acceleration {
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Cpu => "cpu",
            Self::Gpu => "gpu",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    Cpu,
    Gpu,
}

#[derive(Deserialize)]
struct Reply {
    id: u64,
    backend: Option<Backend>,
    warning: Option<String>,
    error: Option<String>,
    language: Option<String>,
    text: Option<String>,
    #[serde(default)]
    done: bool,
}

pub struct Recognition {
    pub language: Option<String>,
    pub text: String,
}

pub struct Asr {
    child: Child,
    input: Option<ChildStdin>,
    replies: Option<Receiver<Reply>>,
    next_id: u64,
}

impl Asr {
    pub fn start(
        executable: &Path,
        models: &Path,
        model: AsrModel,
        acceleration: Acceleration,
        stop: &AtomicBool,
    ) -> Result<(Self, Backend, Option<&'static str>), &'static str> {
        let mut child = worker::command(executable)
            .arg("--qwen-asr")
            .arg(models)
            .args([
                "--asr-model",
                model.id(),
                "--acceleration",
                acceleration.id(),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "asr_failed")?;
        let input = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let (sender, replies) = mpsc::sync_channel(8);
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
        let ready = worker.receive(0, stop, Instant::now() + Duration::from_secs(75), || {})?;
        let backend = ready.backend.ok_or("asr_failed")?;
        let warning = match ready.warning.as_deref() {
            Some("gpu_unavailable") => Some("gpu_unavailable"),
            Some("gpu_fallback") => Some("gpu_fallback"),
            _ => None,
        };
        Ok((worker, backend, warning))
    }

    pub fn decode(
        &mut self,
        samples: &[f32],
        stop: &AtomicBool,
        mut update: impl FnMut(Option<Recognition>),
    ) -> Result<Recognition, &'static str> {
        let id = self.next_id;
        self.next_id += 1;
        let audio = STANDARD.encode(pcm_wav(samples));
        let input = self.input.as_mut().ok_or("asr_failed")?;
        writeln!(input, "{}", json!({"id": id, "audio": audio})).map_err(|_| "asr_failed")?;
        // Must stay above the sidecar's 30 s HTTP timeout for a 15 s audio window.
        let deadline = Instant::now() + Duration::from_secs(35);
        loop {
            let reply = self.receive(id, stop, deadline, || update(None))?;
            let result = Recognition {
                language: reply.language,
                text: reply.text.unwrap_or_default(),
            };
            if reply.done {
                return Ok(result);
            }
            update(Some(result));
        }
    }

    fn receive(
        &self,
        id: u64,
        stop: &AtomicBool,
        deadline: Instant,
        mut on_wait: impl FnMut(),
    ) -> Result<Reply, &'static str> {
        let replies = self.replies.as_ref().ok_or("asr_failed")?;
        while !stop.load(Relaxed) && Instant::now() < deadline {
            match replies.recv_timeout(Duration::from_millis(50)) {
                Ok(reply) if reply.id == id => {
                    return match reply.error.as_deref() {
                        None => Ok(reply),
                        Some("asr_model_missing") => Err("asr_model_missing"),
                        Some("qwen_runtime_missing") => Err("qwen_runtime_missing"),
                        Some("asr_truncated") => Err("asr_truncated"),
                        _ => Err("asr_failed"),
                    };
                }
                Err(RecvTimeoutError::Timeout) => on_wait(),
                _ => break,
            }
        }
        Err("asr_failed")
    }
}

impl Drop for Asr {
    fn drop(&mut self) {
        // EOF lets the worker shut down llama.cpp and clean up its private runtime.
        drop(self.input.take());
        drop(self.replies.take());
        let deadline = Instant::now() + Duration::from_secs(2);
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

fn pcm_wav(samples: &[f32]) -> Vec<u8> {
    let size = (samples.len() * 2) as u32;
    let mut wav = Vec::with_capacity(44 + size as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + size).to_le_bytes());
    // 16 kHz mono PCM keeps the model input identical to the capture pipeline.
    wav.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\x3e\0\0\0\x7d\0\0\x02\0\x10\0data");
    wav.extend_from_slice(&size.to_le_bytes());
    for &sample in samples {
        wav.extend_from_slice(&((sample.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    wav
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_requests_use_mono_16khz_pcm_with_correct_length() {
        let wav = pcm_wav(&[0.0, -1.0, 1.0]);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[24..28], &16_000_u32.to_le_bytes());
        assert_eq!(&wav[40..44], &6_u32.to_le_bytes());
        assert_eq!(&wav[44..], &[0, 0, 1, 128, 255, 127]);
    }
}
