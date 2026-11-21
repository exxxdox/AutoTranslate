use std::collections::VecDeque;
use std::time::Instant;

pub struct Gate {
    session: u64,
    latest: u64,
    expiry: Option<Instant>,
}

impl Gate {
    pub fn new(session: u64) -> Self {
        Self {
            session,
            latest: 0,
            expiry: None,
        }
    }

    pub fn accept(&mut self, session: u64, segment: u64, now: Instant, expiry: Instant) -> bool {
        if session != self.session || segment <= self.latest || now >= expiry {
            return false;
        }
        self.latest = segment;
        self.expiry = Some(expiry);
        true
    }

    pub fn expire(&mut self, now: Instant) -> bool {
        if self.expiry.is_some_and(|deadline| deadline <= now) {
            self.expiry = None;
            return true;
        }
        false
    }
}

pub struct Queue<T> {
    jobs: VecDeque<T>,
    capacity: usize,
}

impl<T> Queue<T> {
    pub fn new(capacity: usize) -> Self {
        Self {
            jobs: VecDeque::new(),
            capacity,
        }
    }

    pub fn push(&mut self, job: T) {
        self.jobs.push_back(job);
        if self.jobs.len() > self.capacity {
            // Keep queued work near the currently playing audio when inference falls behind.
            self.jobs.pop_front();
        }
    }

    pub fn pop(&mut self) -> Option<T> {
        self.jobs.pop_front()
    }
}

pub struct AudioJob {
    pub segment: u64,
    pub speech_ms: u64,
    pub speech_end: Instant,
    pub samples: Vec<f32>,
}

#[derive(Default)]
pub struct Segmenter {
    audio: Vec<f32>,
    preroll: Vec<f32>,
    quiet: usize,
    voiced: usize,
    segment: u64,
    speech_end: Option<Instant>,
}

impl Segmenter {
    pub fn push(
        &mut self,
        samples: &[f32],
        speech: bool,
        observed_at: Instant,
    ) -> Option<AudioJob> {
        if self.audio.is_empty() && !speech {
            self.preroll.extend_from_slice(samples);
            if self.preroll.len() > 2400 {
                self.preroll.drain(..self.preroll.len() - 2400);
            }
            return None;
        }
        if self.audio.is_empty() {
            self.audio.append(&mut self.preroll);
            self.segment += 1;
        }
        self.audio.extend_from_slice(samples);
        if speech {
            self.voiced += samples.len();
            self.speech_end = Some(observed_at);
            self.quiet = 0;
        } else {
            self.quiet += samples.len();
        }
        if self.quiet >= 8_000 || self.audio.len() >= 96_000 {
            // Retain a short trailing pad rather than repeatedly decoding the full silence.
            self.audio.truncate(
                self.audio
                    .len()
                    .saturating_sub(self.quiet.saturating_sub(1600)),
            );
            let audio = std::mem::take(&mut self.audio);
            let voiced = std::mem::take(&mut self.voiced);
            let speech_end = self.speech_end.take()?;
            self.quiet = 0;
            return (voiced >= 2400).then_some(AudioJob {
                segment: self.segment,
                speech_ms: voiced as u64 / 16,
                speech_end,
                samples: audio,
            });
        }
        None
    }
}
