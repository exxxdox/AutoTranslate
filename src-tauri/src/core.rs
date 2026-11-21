use std::collections::VecDeque;
use std::time::Instant;

pub struct Gate {
    session: u64,
    latest: (u64, u64),
    latest_final: bool,
    expiry: Option<Instant>,
}

impl Gate {
    pub fn new(session: u64) -> Self {
        Self {
            session,
            latest: (0, 0),
            latest_final: false,
            expiry: None,
        }
    }

    pub fn accept_revision(
        &mut self,
        session: u64,
        segment: u64,
        revision: u64,
        now: Instant,
        expiry: Instant,
        finalized: bool,
    ) -> bool {
        let next = (segment, revision);
        if session != self.session
            || next <= self.latest
            || (segment == self.latest.0
                && self.expiry.is_none()
                && (self.latest_final || !finalized))
            || now >= expiry
        {
            return false;
        }
        self.latest = next;
        self.latest_final = finalized;
        self.expiry = Some(expiry);
        true
    }

    pub fn expire(&mut self, now: Instant) -> Option<u64> {
        if self.expiry.is_some_and(|deadline| deadline <= now) {
            self.expiry = None;
            // Only a clear of a draft may be followed by a newer final for the same row.
            return Some(if self.latest_final { 0 } else { self.latest.1 });
        }
        None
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

    pub fn push_final(&mut self, job: T, is_draft: impl FnMut(&T) -> bool) -> Option<T> {
        if self.capacity == 0 {
            return Some(job);
        }
        let first_draft = self.jobs.iter().position(is_draft);
        let evicted = if self.jobs.len() == self.capacity {
            // shortcut: sustained overload still evicts the oldest final, revisit if subtitles need a lossless history.
            self.jobs.remove(first_draft.unwrap_or(0))
        } else {
            None
        };
        self.jobs
            .insert(first_draft.unwrap_or(self.jobs.len()), job);
        evicted
    }

    pub fn len(&self) -> usize {
        self.jobs.len()
    }

    pub fn pop(&mut self) -> Option<T> {
        self.jobs.pop_front()
    }

    pub fn retain(&mut self, keep: impl FnMut(&T) -> bool) {
        self.jobs.retain(keep);
    }

    pub fn push_if_space(&mut self, job: T) {
        if self.jobs.len() < self.capacity {
            self.jobs.push_back(job);
        }
    }
}

// Starting a phrase needs two consecutive high-probability frames; keeping it needs a lower
// one. Near-silent frames never count, so music-only passages do not open segments.
const START_SPEECH: f32 = 0.5;
const KEEP_SPEECH: f32 = 0.35;
const SILENT_RMS: f32 = 0.001;
const START_FRAMES: u8 = 2;

#[derive(Default)]
pub struct SpeechGate {
    speaking: bool,
    streak: u8,
}

impl SpeechGate {
    pub fn update(&mut self, samples: &[f32], probabilities: &[f32]) -> bool {
        let audible = samples.iter().map(|sample| sample * sample).sum::<f32>()
            >= SILENT_RMS * SILENT_RMS * samples.len() as f32;
        let recent = || probabilities.iter().rev().take(3).copied();
        if self.speaking {
            self.speaking = audible && recent().any(|value| value >= KEEP_SPEECH);
            self.streak = 0;
        } else if audible && recent().any(|value| value >= START_SPEECH) {
            self.streak += 1;
            if self.streak >= START_FRAMES {
                self.speaking = true;
                self.streak = 0;
            }
        } else {
            self.streak = 0;
        }
        self.speaking
    }

    pub fn reset(&mut self) {
        *self = Self::default();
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
    last_preview: usize,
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
            // 300 ms covers the two-frame start delay plus VAD latency without clipping onsets.
            if self.preroll.len() > 4800 {
                self.preroll.drain(..self.preroll.len() - 4800);
            }
            return None;
        }
        if self.audio.is_empty() {
            self.audio.append(&mut self.preroll);
            self.segment += 1;
            self.last_preview = 0;
        }
        self.audio.extend_from_slice(samples);
        if speech {
            self.voiced += samples.len();
            self.speech_end = Some(observed_at);
            self.quiet = 0;
        } else {
            self.quiet += samples.len();
        }
        // 10 s stays under the 550 KB sidecar request limit after Base64 encoding.
        if self.quiet >= 8_000 || self.audio.len() >= 160_000 {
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

    pub fn preview(&mut self) -> Option<AudioJob> {
        // Reuse the active segment ID so the final decode can replace the draft.
        if self.quiet != 0 || self.voiced.saturating_sub(self.last_preview) < 12_800 {
            return None;
        }
        let speech_end = self.speech_end?;
        self.last_preview = self.voiced;
        Some(AudioJob {
            segment: self.segment,
            speech_ms: self.voiced as u64 / 16,
            speech_end,
            samples: self.audio.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn voiced() -> Vec<f32> {
        vec![0.05; 1600]
    }

    fn silent() -> Vec<f32> {
        vec![0.0; 1600]
    }

    #[test]
    fn speech_starts_only_after_two_voiced_frames() {
        let mut gate = SpeechGate::default();
        assert!(!gate.update(&voiced(), &[0.1, 0.6]));
        assert!(gate.update(&voiced(), &[0.1, 0.6]));
    }

    #[test]
    fn speech_continues_at_the_lower_probability() {
        let mut gate = SpeechGate::default();
        gate.update(&voiced(), &[0.6]);
        assert!(gate.update(&voiced(), &[0.6]));
        assert!(gate.update(&voiced(), &[0.4]));
        assert!(!gate.update(&voiced(), &[0.2]));
    }

    #[test]
    fn near_silence_never_starts_speech() {
        let mut gate = SpeechGate::default();
        let near_silence = vec![0.0005; 1600];
        assert!(!gate.update(&near_silence, &[0.9]));
        assert!(!gate.update(&near_silence, &[0.9]));
    }

    #[test]
    fn reset_forgets_the_speaking_state() {
        let mut gate = SpeechGate::default();
        gate.update(&voiced(), &[0.6]);
        assert!(gate.update(&voiced(), &[0.6]));
        gate.reset();
        assert!(!gate.update(&voiced(), &[0.6]));
    }

    #[test]
    fn segmenter_keeps_three_hundred_milliseconds_of_preroll() {
        let mut segmenter = Segmenter::default();
        for _ in 0..5 {
            // 8000 samples of preroll are capped to the newest 4800.
            assert!(
                segmenter
                    .push(&vec![0.25; 1600], false, Instant::now())
                    .is_none()
            );
        }
        assert!(segmenter.push(&voiced(), true, Instant::now()).is_none());
        assert!(segmenter.push(&voiced(), true, Instant::now()).is_none());
        let mut job = None;
        for _ in 0..5 {
            job = segmenter.push(&silent(), false, Instant::now());
        }
        let job = job.expect("segment closes after 500 ms of silence");
        assert_eq!(job.samples.len(), 9600);
        assert!(job.samples[..4800].iter().all(|sample| *sample == 0.25));
    }

    #[test]
    fn segmenter_cuts_a_long_utterance_at_ten_seconds() {
        let mut segmenter = Segmenter::default();
        let mut job = None;
        for _ in 0..100 {
            job = segmenter.push(&voiced(), true, Instant::now());
            if job.is_some() {
                break;
            }
        }
        let job = job.expect("segment closes at the length limit");
        assert_eq!(job.samples.len(), 160_000);
        assert_eq!(job.speech_ms, 10_000);
    }
}
