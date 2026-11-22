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

// Starting a phrase needs two consecutive high-probability frames; keeping it needs a lower one.
pub const START_SPEECH: f32 = 0.5;
pub const KEEP_SPEECH: f32 = 0.30;
pub const SILENT_RMS: f32 = 0.0005;
pub const START_FRAMES: u8 = 2;
pub const RELEASE_FRAMES: u8 = 5;
pub const SAMPLE_RATE: usize = 16_000;
pub const PRE_ROLL: usize = 4_800;
pub const TRAILING_PAD: usize = 3_200;
pub const MIN_SPEECH: usize = 2_400;
pub const PREVIEW_INTERVAL: usize = 12_800;
pub const LONG_PHRASE: usize = 128_000;
pub const MAX_AUDIO: usize = 240_000;
// Six 96 ms frames give Smart Turn one extra chance to reject a mid-sentence pause.
pub const TURN_HOLD: usize = 6 * 1_536;
pub const END_SILENCE: usize = 8_000;
pub const JAPANESE_END_SILENCE: usize = 16_896;

pub fn samples_to_ms(samples: usize) -> usize {
    samples * 1000 / SAMPLE_RATE
}

#[derive(Default)]
pub struct SpeechGate {
    speaking: bool,
    streak: u8,
}

impl SpeechGate {
    pub fn update(&mut self, samples: &[f32], probabilities: &[f32]) -> bool {
        let audible = !samples.is_empty()
            && samples.iter().map(|sample| sample * sample).sum::<f32>()
                >= SILENT_RMS * SILENT_RMS * samples.len() as f32;
        let recent = || probabilities.iter().rev().take(3).copied();
        if self.speaking {
            let voiced = audible && recent().any(|value| value >= KEEP_SPEECH);
            self.streak = if voiced { 0 } else { self.streak + 1 };
            // Brief dropouts keep the lower threshold without counting silence as speech.
            if self.streak == RELEASE_FRAMES {
                self.reset();
            }
            return voiced;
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
    pub speech_start: Instant,
    pub speech_end: Instant,
    pub samples: Vec<f32>,
    pub cut: Cut,
}

#[derive(Clone, Copy)]
pub enum Cut {
    Preview,
    Silence,
    LongPause,
    Limit,
}

impl Cut {
    pub fn id(self) -> &'static str {
        match self {
            Self::Preview => "preview",
            Self::Silence => "silence",
            Self::LongPause => "longPause",
            Self::Limit => "limit",
        }
    }

    pub fn forced(self) -> bool {
        matches!(self, Self::LongPause | Self::Limit)
    }
}

#[derive(Default)]
pub struct Segmenter {
    audio: Vec<f32>,
    preroll: Vec<f32>,
    quiet: usize,
    voiced: usize,
    segment: u64,
    last_preview: usize,
    speech_start: Option<Instant>,
    speech_end: Option<Instant>,
    japanese: bool,
    end_decision: Option<bool>,
}

impl Segmenter {
    pub fn set_language(&mut self, language: Option<&str>) {
        self.japanese = language == Some("ja");
    }

    fn end_silence(&self) -> usize {
        if self.japanese {
            JAPANESE_END_SILENCE
        } else {
            END_SILENCE
        }
    }

    pub fn end_silence_ms(&self) -> usize {
        samples_to_ms(self.end_silence())
    }

    pub fn buffered_ms(&self) -> usize {
        samples_to_ms(self.audio.len())
    }

    pub fn silence_ms(&self) -> usize {
        samples_to_ms(self.quiet)
    }

    pub fn segment_id(&self) -> u64 {
        self.segment
    }

    pub fn push(
        &mut self,
        samples: &[f32],
        speech: bool,
        observed_at: Instant,
    ) -> Option<AudioJob> {
        self.push_gated(samples, speech, observed_at, |_| true)
    }

    pub fn push_gated(
        &mut self,
        samples: &[f32],
        speech: bool,
        observed_at: Instant,
        mut confirm_end: impl FnMut(&[f32]) -> bool,
    ) -> Option<AudioJob> {
        if speech {
            self.end_decision = None;
        }
        if self.audio.is_empty() && !speech {
            self.preroll.extend_from_slice(samples);
            // 300 ms covers the two-frame start delay plus VAD latency without clipping onsets.
            if self.preroll.len() > PRE_ROLL {
                self.preroll.drain(..self.preroll.len() - PRE_ROLL);
            }
            return None;
        }
        if self.audio.is_empty() {
            self.audio.append(&mut self.preroll);
            self.segment += 1;
            self.last_preview = 0;
            self.speech_start = Some(observed_at);
        }
        self.audio.extend_from_slice(samples);
        if speech {
            self.voiced += samples.len();
            self.speech_end = Some(observed_at);
            self.quiet = 0;
        } else {
            self.quiet += samples.len();
        }
        let short_pause_in_long_phrase = self.audio.len().saturating_sub(self.quiet) >= LONG_PHRASE
            && self.quiet >= TRAILING_PAD;
        let over_limit = self.audio.len() + samples.len() > MAX_AUDIO;
        // Extra context bridges Japanese clause pauses. Both modes keep the 15 s ASR limit.
        let cut = if over_limit {
            Cut::Limit
        } else if self.quiet >= self.end_silence() {
            // Noise bursts shorter than the minimum speech length never reach transcription.
            if self.voiced < MIN_SPEECH {
                Cut::Silence
            } else {
                let confirmed = *self
                    .end_decision
                    .get_or_insert_with(|| confirm_end(&self.audio));
                if confirmed || self.quiet >= self.end_silence() + TURN_HOLD {
                    Cut::Silence
                } else {
                    return None;
                }
            }
        } else if short_pause_in_long_phrase {
            Cut::LongPause
        } else {
            return None;
        };
        self.end_decision = None;
        // Keep weak trailing consonants that the VAD may have classified as silence.
        self.audio.truncate(
            self.audio
                .len()
                .saturating_sub(self.quiet.saturating_sub(TRAILING_PAD)),
        );
        let audio = std::mem::take(&mut self.audio);
        let voiced = std::mem::take(&mut self.voiced);
        let speech_start = self.speech_start.take()?;
        let speech_end = self.speech_end.take()?;
        self.quiet = 0;
        (voiced >= MIN_SPEECH).then_some(AudioJob {
            segment: self.segment,
            speech_ms: samples_to_ms(voiced) as u64,
            speech_start,
            speech_end,
            samples: audio,
            cut,
        })
    }

    pub fn preview(&mut self) -> Option<AudioJob> {
        // Reuse the active segment ID so the final decode can replace the draft.
        if self.quiet != 0 || self.voiced.saturating_sub(self.last_preview) < PREVIEW_INTERVAL {
            return None;
        }
        let speech_end = self.speech_end?;
        self.last_preview = self.voiced;
        Some(AudioJob {
            segment: self.segment,
            speech_ms: samples_to_ms(self.voiced) as u64,
            speech_start: self.speech_start?,
            speech_end,
            samples: self.audio.clone(),
            cut: Cut::Preview,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segment_diagnostics_report_the_actual_cut_and_active_silence_target() {
        let mut segmenter = Segmenter::default();
        let now = Instant::now();
        assert_eq!(segmenter.end_silence_ms(), 500);
        segmenter.set_language(Some("ja"));
        assert_eq!(segmenter.end_silence_ms(), 1056);
        segmenter.set_language(None);
        let speech = [0.01; 1536];
        let quiet = [0.0; 1536];
        for _ in 0..7 {
            assert!(segmenter.push(&speech, true, now).is_none());
        }
        assert_eq!(segmenter.buffered_ms(), 672);
        for _ in 0..5 {
            assert!(segmenter.push(&quiet, false, now).is_none());
        }
        assert_eq!(segmenter.silence_ms(), 480);
        let job = segmenter.push(&quiet, false, now).unwrap();
        assert!(matches!(job.cut, Cut::Silence));
        assert_eq!(job.speech_ms, 672);
        assert_eq!(segmenter.buffered_ms(), 0);
    }

    #[test]
    fn only_detected_japanese_extends_the_pause_to_eleven_frames() {
        for (language, expected_frames) in [(None, 6), (Some("en"), 6), (Some("ja"), 11)] {
            let mut segmenter = Segmenter::default();
            let now = Instant::now();
            segmenter.set_language(language);
            for _ in 0..2 {
                assert!(segmenter.push(&[0.05; 1536], true, now).is_none());
            }
            for frame in 1..=expected_frames {
                assert_eq!(
                    segmenter.push(&[0.0; 1536], false, now).is_some(),
                    frame == expected_frames
                );
            }
        }
    }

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
    fn quiet_speech_resumes_after_a_brief_vad_dropout() {
        let mut gate = SpeechGate::default();
        assert!(!gate.update(&voiced(), &[0.7]));
        assert!(gate.update(&voiced(), &[0.7]));
        assert!(!gate.update(&silent(), &[0.1]));
        assert!(!gate.update(&silent(), &[0.1]));
        assert!(gate.update(&[0.0008; 1536], &[0.32]));
    }

    #[test]
    fn silence_requires_a_new_onset_after_a_pause() {
        let mut gate = SpeechGate::default();
        assert!(!gate.update(&voiced(), &[0.7]));
        assert!(gate.update(&voiced(), &[0.7]));
        for _ in 0..6 {
            assert!(!gate.update(&silent(), &[0.9]));
        }
        assert!(!gate.update(&voiced(), &[0.4]));
        assert!(!gate.update(&voiced(), &[0.7]));
        assert!(gate.update(&voiced(), &[0.7]));
    }

    #[test]
    fn near_silence_never_starts_speech() {
        let mut gate = SpeechGate::default();
        let near_silence = vec![0.0001; 1600];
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
        assert_eq!(job.samples.len(), 11_200);
        assert!(job.samples[..4800].iter().all(|sample| *sample == 0.25));
    }

    #[test]
    fn long_segments_use_a_short_pause_before_the_limit() {
        let mut segmenter = Segmenter::default();
        let now = Instant::now();
        for _ in 0..84 {
            assert!(segmenter.push(&[0.05; 1536], true, now).is_none());
        }
        for _ in 0..2 {
            assert!(segmenter.push(&[0.0; 1536], false, now).is_none());
        }
        let job = segmenter.push(&[0.0; 1536], false, now).unwrap();
        assert_eq!(job.speech_ms, 8064);
        assert_eq!(job.samples.len(), 84 * 1536 + 3200);
    }

    #[test]
    fn misaligned_preroll_stays_within_the_asr_window() {
        let mut segmenter = Segmenter::default();
        let now = Instant::now();
        for _ in 0..4 {
            assert!(segmenter.push(&[0.0; 1536], false, now).is_none());
        }
        let mut job = None;
        for _ in 0..200 {
            job = segmenter.push(&[0.05; 1536], true, now);
            if job.is_some() {
                break;
            }
        }
        let job = job.expect("segment closes at the length limit");
        assert_eq!(job.samples.len(), 4800 + 153 * 1536);
    }

    #[test]
    fn segmenter_cuts_a_long_utterance_at_fifteen_seconds() {
        let mut segmenter = Segmenter::default();
        let mut job = None;
        for _ in 0..200 {
            job = segmenter.push(&voiced(), true, Instant::now());
            if job.is_some() {
                break;
            }
        }
        let job = job.expect("segment closes at the length limit");
        assert_eq!(job.samples.len(), 240_000);
        assert_eq!(job.speech_ms, 15_000);
    }

    #[test]
    fn smart_turn_acceptance_keeps_the_existing_pause_cut() {
        let mut segmenter = Segmenter::default();
        let now = Instant::now();
        for _ in 0..2 {
            assert!(
                segmenter
                    .push_gated(&[0.05; 1536], true, now, |_| panic!("speech must not gate"))
                    .is_none()
            );
        }
        let mut calls = 0;
        let mut job = None;
        for frame in 1..=6 {
            job = segmenter.push_gated(&[0.0; 1536], false, now, |_| {
                calls += 1;
                true
            });
            assert_eq!(job.is_some(), frame == 6);
        }
        assert_eq!(calls, 1);
        assert!(matches!(job.unwrap().cut, Cut::Silence));
    }

    #[test]
    fn smart_turn_rejection_holds_the_pause_until_the_maximum() {
        let mut segmenter = Segmenter::default();
        let now = Instant::now();
        for _ in 0..2 {
            assert!(
                segmenter
                    .push_gated(&[0.05; 1536], true, now, |_| true)
                    .is_none()
            );
        }
        let mut calls = 0;
        let mut job = None;
        for frame in 1..=12 {
            job = segmenter.push_gated(&[0.0; 1536], false, now, |_| {
                calls += 1;
                false
            });
            assert_eq!(job.is_some(), frame == 12);
        }
        assert_eq!(calls, 1);
        assert!(matches!(job.unwrap().cut, Cut::Silence));
    }

    #[test]
    fn speech_resumes_after_a_rejected_pause_and_asks_again() {
        let mut segmenter = Segmenter::default();
        let now = Instant::now();
        for _ in 0..2 {
            assert!(
                segmenter
                    .push_gated(&[0.05; 1536], true, now, |_| true)
                    .is_none()
            );
        }
        let mut calls = 0;
        for _ in 0..6 {
            assert!(
                segmenter
                    .push_gated(&[0.0; 1536], false, now, |_| {
                        calls += 1;
                        false
                    })
                    .is_none()
            );
        }
        assert_eq!(calls, 1);
        assert!(
            segmenter
                .push_gated(&[0.05; 1536], true, now, |_| panic!("speech must not gate"))
                .is_none()
        );
        for _ in 0..6 {
            assert!(
                segmenter
                    .push_gated(&[0.0; 1536], false, now, |_| {
                        calls += 1;
                        false
                    })
                    .is_none()
            );
        }
        assert_eq!(calls, 2);
    }
}
