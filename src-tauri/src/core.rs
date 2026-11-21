use std::collections::VecDeque;
use std::time::Instant;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Phase {
    Preview,
    Final,
}

pub fn stable_prefix<'a>(previous: &str, current: &'a str) -> &'a str {
    let length = previous
        .chars()
        .zip(current.chars())
        .take_while(|(left, right)| left == right)
        .map(|(_, ch)| ch.len_utf8())
        .sum();
    let prefix = &current[..length];
    if length == current.len()
        || current[length..].starts_with(char::is_whitespace)
        || prefix.chars().last().is_some_and(|ch| !ch.is_ascii())
    {
        prefix.trim_end()
    } else {
        prefix
            .rsplit_once(char::is_whitespace)
            .map_or("", |(stable, _)| stable.trim_end())
    }
}

pub struct Gate {
    session: u64,
    latest: Option<(u64, Phase)>,
    expiry: Option<Instant>,
}

impl Gate {
    pub fn new(session: u64) -> Self {
        Self {
            session,
            latest: None,
            expiry: None,
        }
    }

    pub fn accept(
        &mut self,
        session: u64,
        segment: u64,
        phase: Phase,
        now: Instant,
        expiry: Instant,
    ) -> bool {
        if session != self.session || now >= expiry {
            return false;
        }
        if let Some((latest, visible_phase)) = self.latest {
            let waiting_for_final = visible_phase == Phase::Preview
                && self.expiry.is_some_and(|deadline| deadline > now);
            if segment < latest
                || (segment == latest && (phase == Phase::Preview || visible_phase == Phase::Final))
                || (segment > latest && phase == Phase::Preview && waiting_for_final)
            {
                return false;
            }
        }
        self.latest = Some((segment, phase));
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
    jobs: VecDeque<(u64, Phase, T)>,
    capacity: usize,
}

impl<T> Queue<T> {
    pub fn new(capacity: usize) -> Self {
        Self {
            jobs: VecDeque::new(),
            capacity,
        }
    }

    pub fn push(&mut self, segment: u64, phase: Phase, job: T) {
        self.jobs
            .retain(|(id, existing, _)| *id != segment || *existing != Phase::Preview);
        self.jobs.push_back((segment, phase, job));
        if self.jobs.len() > self.capacity {
            // Drop speculative work before making the oldest final wait even longer.
            let oldest_preview = self
                .jobs
                .iter()
                .position(|(_, phase, _)| *phase == Phase::Preview);
            self.jobs.remove(oldest_preview.unwrap_or(0));
        }
    }

    pub fn pop(&mut self) -> Option<T> {
        let index = self
            .jobs
            .iter()
            .position(|(_, phase, _)| *phase == Phase::Final)
            .unwrap_or(0);
        self.jobs.remove(index).map(|(_, _, job)| job)
    }
}

pub struct AudioJob {
    pub segment: u64,
    pub phase: Phase,
    pub samples: Vec<f32>,
}

#[derive(Default)]
pub struct Segmenter {
    audio: Vec<f32>,
    preroll: Vec<f32>,
    quiet: usize,
    voiced: usize,
    segment: u64,
    preview_at: usize,
}

impl Segmenter {
    pub fn push(&mut self, samples: &[f32], speech: bool) -> Option<AudioJob> {
        if self.audio.is_empty() && !speech {
            self.preroll.extend_from_slice(samples);
            if self.preroll.len() > 2400 {
                self.preroll.drain(..self.preroll.len() - 2400);
            }
            return None;
        }
        if self.audio.is_empty() {
            self.audio.append(&mut self.preroll);
            self.preview_at = 16_000;
            self.segment += 1;
        }
        self.audio.extend_from_slice(samples);
        if speech {
            self.voiced += samples.len();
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
            self.quiet = 0;
            return (voiced >= 2400).then_some(AudioJob {
                segment: self.segment,
                phase: Phase::Final,
                samples: audio,
            });
        }
        if speech && self.voiced >= self.preview_at {
            self.preview_at += 16_000;
            return Some(AudioJob {
                segment: self.segment,
                phase: Phase::Preview,
                samples: self.audio.clone(),
            });
        }
        None
    }
}
