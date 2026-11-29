use std::collections::VecDeque;
use std::time::{Duration, Instant};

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

    pub fn front(&self) -> Option<&T> {
        self.jobs.front()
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
// Guard digital silence and residual noise while allowing quiet loopback speech into Silero.
pub const SILENT_RMS: f32 = 0.00004;
pub const START_FRAMES: u8 = 2;
pub const RELEASE_FRAMES: u8 = 5;
pub const SAMPLE_RATE: usize = 16_000;
pub const PRE_ROLL: usize = 4_800;
pub const TRAILING_PAD: usize = 3_200;
pub const MIN_SPEECH: usize = 2_400;
pub const PREVIEW_INTERVAL: usize = 12_800;
pub const LONG_PHRASE: usize = 128_000;
// Leave time to find a short pause after LONG_PHRASE while bounding the wait for a final.
pub const MAX_AUDIO: usize = 12 * SAMPLE_RATE;
const LIMIT_OVERLAP: usize = 2 * 1_536;
// Allow up to six more 96 ms frames after the regular silence threshold.
pub const TURN_HOLD: usize = 6 * 1_536;
const INCOMPLETE_TURN_HOLD: usize = 2 * 1_536;
// Regular pauses use the same threshold in every language.
pub const END_SILENCE: usize = 8_000;

pub fn samples_to_ms(samples: usize) -> usize {
    samples * 1000 / SAMPLE_RATE
}

#[derive(Default)]
pub struct IdleSilence(usize);

impl IdleSilence {
    pub fn extend_until(
        &mut self,
        elapsed: std::time::Duration,
        limit: usize,
        samples: &mut Vec<f32>,
    ) {
        let elapsed_samples = elapsed.as_nanos() * SAMPLE_RATE as u128 / 1_000_000_000;
        let silence = elapsed_samples.min(limit as u128) as usize;
        // Reports are cumulative so a late or repeated wake cannot add the same silence twice.
        if silence > self.0 {
            samples.resize(samples.len() + silence - self.0, 0.0);
            self.0 = silence;
        }
    }
}

#[derive(Default)]
pub struct SpeechGate {
    speaking: bool,
    streak: u8,
}

#[derive(Clone, Copy)]
pub enum SpeechFrame {
    Quiet,
    Candidate,
    Onset,
    Voiced,
}

impl SpeechFrame {
    pub fn is_speech(self) -> bool {
        matches!(self, Self::Onset | Self::Voiced)
    }
}

impl From<bool> for SpeechFrame {
    fn from(speech: bool) -> Self {
        if speech { Self::Voiced } else { Self::Quiet }
    }
}

pub fn frame_rms(samples: &[f32]) -> f32 {
    (samples.iter().map(|sample| sample * sample).sum::<f32>() / samples.len().max(1) as f32).sqrt()
}

impl SpeechGate {
    pub fn active(&self) -> bool {
        self.speaking
    }

    #[cfg(test)]
    pub fn update(&mut self, samples: &[f32], probabilities: &[f32]) -> bool {
        self.update_with_onset(
            frame_rms(samples) >= SILENT_RMS,
            probabilities,
            START_SPEECH,
        )
        .is_speech()
    }

    pub fn update_with_onset(
        &mut self,
        audible: bool,
        probabilities: &[f32],
        start_probability: f32,
    ) -> SpeechFrame {
        let recent = || probabilities.iter().rev().take(3).copied();
        if self.speaking {
            let voiced = audible && recent().any(|value| value >= KEEP_SPEECH);
            self.streak = if voiced { 0 } else { self.streak + 1 };
            // Brief dropouts keep the lower threshold without counting silence as speech.
            if self.streak == RELEASE_FRAMES {
                self.reset();
            }
            return voiced.into();
        } else if audible && recent().any(|value| value >= start_probability) {
            self.streak += 1;
            if self.streak >= START_FRAMES {
                self.speaking = true;
                self.streak = 0;
                return SpeechFrame::Onset;
            }
            return SpeechFrame::Candidate;
        } else {
            self.streak = 0;
        }
        SpeechFrame::Quiet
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
    pub overlap_samples: usize,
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
    end_decision: Option<(bool, usize)>,
    overlap_samples: usize,
}

impl Segmenter {
    pub fn end_silence_ms(&self) -> usize {
        samples_to_ms(END_SILENCE)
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
        speech: impl Into<SpeechFrame>,
        frame_end: Instant,
    ) -> Option<AudioJob> {
        self.push_gated(samples, speech, frame_end, |_| true)
    }

    pub fn push_gated(
        &mut self,
        samples: &[f32],
        speech_frame: impl Into<SpeechFrame>,
        frame_end: Instant,
        mut confirm_end: impl FnMut(&[f32]) -> bool,
    ) -> Option<AudioJob> {
        self.push_pending(samples, speech_frame, frame_end, |audio| {
            Some(confirm_end(audio))
        })
    }

    pub fn push_pending(
        &mut self,
        samples: &[f32],
        speech_frame: impl Into<SpeechFrame>,
        frame_end: Instant,
        confirm_end: impl FnMut(&[f32]) -> Option<bool>,
    ) -> Option<AudioJob> {
        self.push_pending_with_cue(samples, speech_frame, frame_end, false, confirm_end)
    }

    pub fn push_pending_with_cue(
        &mut self,
        samples: &[f32],
        speech_frame: impl Into<SpeechFrame>,
        frame_end: Instant,
        unfinished: bool,
        mut confirm_end: impl FnMut(&[f32]) -> Option<bool>,
    ) -> Option<AudioJob> {
        let speech_frame = speech_frame.into();
        let speech = speech_frame.is_speech();
        if speech {
            self.end_decision = None;
        }
        if self.audio.is_empty() && !speech {
            if std::mem::take(&mut self.overlap_samples) > 0 {
                self.preroll.clear();
            }
            self.preroll.extend_from_slice(samples);
            // 300 ms covers the two-frame start delay plus VAD latency without clipping onsets.
            if self.preroll.len() > PRE_ROLL {
                self.preroll.drain(..self.preroll.len() - PRE_ROLL);
            }
            return None;
        }
        // Onset confirmation covers the previous frame, already buffered as quiet audio.
        let onset_samples = if matches!(speech_frame, SpeechFrame::Onset) {
            samples.len().min(if self.audio.is_empty() {
                self.preroll.len().saturating_sub(self.overlap_samples)
            } else {
                self.quiet
            })
        } else {
            0
        };
        if self.audio.is_empty() {
            self.audio.append(&mut self.preroll);
            self.segment += 1;
            self.last_preview = 0;
            // The capture clock labels the end of the frame, including both frames at a confirmed onset.
            let onset_duration = Duration::from_nanos(
                (samples.len() + onset_samples) as u64 * 1_000_000_000 / SAMPLE_RATE as u64,
            );
            self.speech_start = Some(frame_end.checked_sub(onset_duration).unwrap_or(frame_end));
        }
        self.audio.extend_from_slice(samples);
        if speech {
            self.voiced += samples.len() + onset_samples;
            self.speech_end = Some(frame_end);
            self.quiet = 0;
        } else {
            self.quiet += samples.len();
        }
        let short_pause_in_long_phrase = self
            .audio
            .len()
            .saturating_sub(self.quiet + self.overlap_samples)
            >= LONG_PHRASE
            && self.quiet >= TRAILING_PAD;
        let over_limit = self.audio.len() + samples.len() > MAX_AUDIO;
        let has_enough_speech = self.voiced >= MIN_SPEECH || self.overlap_samples > 0;
        let cut = if over_limit {
            Cut::Limit
        } else if short_pause_in_long_phrase || self.quiet >= END_SILENCE {
            // Noise bursts shorter than the minimum speech length never reach transcription.
            if has_enough_speech {
                // Pending requests can be polled without delaying the next audio frame.
                let decision = self
                    .end_decision
                    .or_else(|| confirm_end(&self.audio).map(|accepted| (accepted, self.quiet)));
                self.end_decision = decision;
                // Text may briefly veto an acoustic acceptance without restarting the request or moving the cap.
                let ready = decision.is_some_and(|(accepted, quiet_at_decision)| {
                    accepted
                        && (!unfinished || self.quiet >= quiet_at_decision + INCOMPLETE_TURN_HOLD)
                });
                if !ready && self.quiet < END_SILENCE + TURN_HOLD {
                    return None;
                }
            }
            if short_pause_in_long_phrase {
                Cut::LongPause
            } else {
                Cut::Silence
            }
        } else {
            return None;
        };
        self.end_decision = None;
        // A candidate at the cut still needs its next frame to confirm a new onset.
        let mut trim = self.quiet.saturating_sub(TRAILING_PAD);
        if matches!(speech_frame, SpeechFrame::Candidate) {
            self.preroll.extend_from_slice(samples);
            trim = trim.max(samples.len());
        }
        // Keep weak trailing consonants that the VAD may have classified as silence.
        self.audio.truncate(self.audio.len().saturating_sub(trim));
        let audio = std::mem::take(&mut self.audio);
        let voiced = std::mem::take(&mut self.voiced);
        let speech_start = self.speech_start.take()?;
        let speech_end = self.speech_end.take()?;
        self.quiet = 0;
        let overlap_samples = std::mem::take(&mut self.overlap_samples);
        if matches!(cut, Cut::Limit) && speech {
            // Keep acoustic context across a split word without attributing it to the new segment.
            let overlap = LIMIT_OVERLAP.min(audio.len());
            self.preroll
                .extend_from_slice(&audio[audio.len() - overlap..]);
            self.overlap_samples = overlap;
        }
        has_enough_speech.then_some(AudioJob {
            segment: self.segment,
            speech_ms: samples_to_ms(voiced) as u64,
            speech_start,
            speech_end,
            samples: audio,
            overlap_samples,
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
            overlap_samples: self.overlap_samples,
            cut: Cut::Preview,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_confirmed_two_frame_response_reaches_transcription() {
        let mut gate = SpeechGate::default();
        let mut segmenter = Segmenter::default();
        let now = Instant::now();
        let voice = [0.05; 1536];
        let quiet = [0.0; 1536];
        for frame in 0..2 {
            let speech = gate.update_with_onset(true, &[0.9; 3], START_SPEECH);
            let frame_end = now + Duration::from_millis((frame + 1) * 96);
            assert!(segmenter.push(&voice, speech, frame_end).is_none());
        }
        let job = (2..8)
            .find_map(|frame| {
                let speech = gate.update_with_onset(false, &[0.0; 3], START_SPEECH);
                segmenter.push(
                    &quiet,
                    speech,
                    now + Duration::from_millis((frame + 1) * 96),
                )
            })
            .expect("confirmed response");
        assert_eq!(job.speech_ms, 192);
        assert_eq!(job.speech_start, now);
        assert_eq!(job.speech_end, now + Duration::from_millis(192));
        assert_eq!(job.samples.len(), voice.len() * 2 + TRAILING_PAD);
    }

    #[test]
    fn a_candidate_frame_survives_a_cut_on_the_same_frame() {
        let mut gate = SpeechGate::default();
        let mut segmenter = Segmenter::default();
        let now = Instant::now();
        let first_voice = [0.05; 1536];
        let second_voice = [0.08; 1536];
        let quiet = [0.0; 1536];
        for _ in 0..2 {
            let speech = gate.update_with_onset(true, &[0.9; 3], START_SPEECH);
            assert!(segmenter.push(&first_voice, speech, now).is_none());
        }
        for _ in 0..5 {
            let speech = gate.update_with_onset(false, &[], START_SPEECH);
            assert!(segmenter.push(&quiet, speech, now).is_none());
        }
        let speech = gate.update_with_onset(true, &[0.9; 3], START_SPEECH);
        let first = segmenter
            .push(&second_voice, speech, now)
            .expect("the previous phrase ends");
        assert!(!first.samples.contains(&0.08));
        let speech = gate.update_with_onset(true, &[0.9; 3], START_SPEECH);
        assert!(segmenter.push(&second_voice, speech, now).is_none());
        let second = (0..6)
            .find_map(|_| {
                let speech = gate.update_with_onset(false, &[], START_SPEECH);
                segmenter.push(&quiet, speech, now)
            })
            .expect("the next phrase keeps both onset frames");
        assert_eq!(second.speech_ms, 192);
        assert_eq!(second.samples[..3072], [0.08; 3072]);
    }

    #[test]
    fn a_short_voiced_tail_survives_a_continuous_limit_cut() {
        let mut segmenter = Segmenter::default();
        let now = Instant::now();
        let voice = [0.05; 1536];
        let quiet = [0.0; 1536];
        let first = (0..160)
            .find_map(|_| segmenter.push(&voice, true, now))
            .expect("continuous speech reaches the limit");
        assert!(matches!(first.cut, Cut::Limit));
        let next_frame_end = now + Duration::from_millis(96);
        assert!(segmenter.push(&[0.1; 1536], true, next_frame_end).is_none());
        let tail = (0..6)
            .find_map(|frame| {
                segmenter.push(
                    &quiet,
                    false,
                    next_frame_end + Duration::from_millis(96 * (frame + 1)),
                )
            })
            .expect("the continuation is transcribed");
        assert_eq!(tail.segment, first.segment + 1);
        assert_eq!(tail.speech_ms, 96);
        assert_eq!(tail.speech_start, first.speech_end);
        assert_eq!(tail.speech_end, next_frame_end);
        assert_eq!(first.overlap_samples, 0);
        assert_eq!(tail.overlap_samples, 2 * voice.len());
        assert_eq!(tail.samples.len(), 3 * voice.len() + TRAILING_PAD);
        assert_eq!(
            &tail.samples[..tail.overlap_samples],
            &first.samples[first.samples.len() - tail.overlap_samples..]
        );
        assert_eq!(tail.samples[tail.overlap_samples], 0.1);
    }

    #[test]
    fn silence_after_a_limit_cut_discards_audio_overlap() {
        let mut segmenter = Segmenter::default();
        let now = Instant::now();
        let voice = [0.05; 1536];
        let quiet = [0.0; 1536];
        let first = (0..160)
            .find_map(|_| segmenter.push(&voice, true, now))
            .expect("continuous speech reaches the limit");
        assert!(matches!(first.cut, Cut::Limit));
        for _ in 0..12 {
            assert!(segmenter.push(&quiet, false, now).is_none());
        }
        for _ in 0..2 {
            assert!(segmenter.push(&[0.1; 1536], true, now).is_none());
        }
        let next = (0..6)
            .find_map(|_| segmenter.push(&quiet, false, now))
            .expect("the next independent segment is transcribed");
        assert_eq!(next.overlap_samples, 0);
        assert!(!next.samples.contains(&0.05));
    }

    #[test]
    fn segment_diagnostics_report_the_actual_cut_and_active_silence_target() {
        let mut segmenter = Segmenter::default();
        let now = Instant::now();
        assert_eq!(segmenter.end_silence_ms(), 500);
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
    fn gated_and_plain_segmentation_share_the_same_pause_threshold() {
        for gated in [false, true] {
            let mut segmenter = Segmenter::default();
            let now = Instant::now();
            for _ in 0..2 {
                assert!(segmenter.push(&[0.05; 1536], true, now).is_none());
            }
            for frame in 1..=6 {
                let job = if gated {
                    segmenter.push_gated(&[0.0; 1536], false, now, |_| true)
                } else {
                    segmenter.push(&[0.0; 1536], false, now)
                };
                assert_eq!(job.is_some(), frame == 6, "gated: {gated}");
            }
        }
    }

    #[test]
    fn idle_silence_waits_for_the_full_hold_after_smart_turn_rejects() {
        let mut segmenter = Segmenter::default();
        let mut idle = IdleSilence::default();
        let mut pending = Vec::new();
        let start = Instant::now();
        let frame = 1_536;
        let limit = END_SILENCE + TURN_HOLD + frame * 2;
        let mut decisions = 0;
        for _ in 0..2 {
            assert!(segmenter.push(&vec![0.05; frame], true, start).is_none());
        }

        for (ms, expected_final) in [(600, false), (1000, false), (1151, false), (1152, true)] {
            let elapsed = std::time::Duration::from_millis(ms);
            idle.extend_until(elapsed, limit, &mut pending);
            let mut frames = pending.chunks_exact(frame);
            let mut finalized = false;
            for frame in frames.by_ref() {
                finalized |= segmenter
                    .push_gated(frame, false, start + elapsed, |_| {
                        decisions += 1;
                        false
                    })
                    .is_some();
            }
            let remaining = frames.remainder().len();
            pending.drain(..pending.len() - remaining);
            assert_eq!(finalized, expected_final, "idle for {ms} ms");
        }
        assert_eq!(decisions, 1);
    }

    #[test]
    fn idle_silence_never_repeats_elapsed_samples_and_can_start_a_new_pause() {
        let mut idle = IdleSilence::default();
        let mut samples = Vec::new();
        let millis = std::time::Duration::from_millis;
        idle.extend_until(millis(600), 16_000, &mut samples);
        idle.extend_until(millis(600), 16_000, &mut samples);
        idle.extend_until(millis(599), 16_000, &mut samples);
        assert_eq!(samples.len(), 9_600);
        idle.extend_until(millis(2000), 16_000, &mut samples);
        assert_eq!(samples.len(), 16_000);
        assert!(samples.iter().all(|sample| *sample == 0.0));
        idle = IdleSilence::default();
        idle.extend_until(millis(600), 16_000, &mut samples);
        assert_eq!(samples.len(), 25_600);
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
    fn stronger_start_probability_still_uses_the_regular_speech_hold() {
        let mut gate = SpeechGate::default();
        for _ in 0..2 {
            assert!(!gate.update_with_onset(true, &[0.65], 0.70).is_speech());
        }
        assert!(!gate.update_with_onset(true, &[0.71], 0.70).is_speech());
        assert!(gate.update_with_onset(true, &[0.71], 0.70).is_speech());
        assert!(gate.update_with_onset(true, &[0.32], 0.70).is_speech());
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
        let near_silence = vec![0.00001; 1600];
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
    fn smart_turn_can_accept_a_short_pause_in_a_long_segment() {
        let mut segmenter = Segmenter::default();
        let now = Instant::now();
        for _ in 0..84 {
            assert!(segmenter.push(&[0.05; 1536], true, now).is_none());
        }
        let mut polls = 0;
        for frame in 1..=4 {
            let job = segmenter.push_pending(&[0.0; 1536], false, now, |_| {
                polls += 1;
                (frame == 4).then_some(true)
            });
            assert_eq!(job.is_some(), frame == 4);
            if let Some(job) = job {
                assert!(matches!(job.cut, Cut::LongPause));
            }
        }
        assert_eq!(polls, 2);
    }

    #[test]
    fn a_rejected_short_pause_is_not_resubmitted_and_still_has_a_deadline() {
        let mut segmenter = Segmenter::default();
        let now = Instant::now();
        for _ in 0..84 {
            assert!(segmenter.push(&[0.05; 1536], true, now).is_none());
        }
        let mut polls = 0;
        for frame in 1..=12 {
            let job = segmenter.push_pending(&[0.0; 1536], false, now, |_| {
                assert_eq!(frame, 3);
                polls += 1;
                Some(false)
            });
            assert_eq!(job.is_some(), frame == 12);
        }
        assert_eq!(polls, 1);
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
        assert_eq!(job.samples.len(), 4800 + 121 * 1536);
    }

    #[test]
    fn segmenter_cuts_a_long_utterance_at_twelve_seconds() {
        let mut segmenter = Segmenter::default();
        let mut job = None;
        for _ in 0..200 {
            job = segmenter.push(&voiced(), true, Instant::now());
            if job.is_some() {
                break;
            }
        }
        let job = job.expect("segment closes at the length limit");
        assert_eq!(job.samples.len(), 192_000);
        assert_eq!(job.speech_ms, 12_000);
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
    fn smart_turn_pending_accepts_without_waiting_for_the_silence_cap() {
        let mut segmenter = Segmenter::default();
        let now = Instant::now();
        for _ in 0..2 {
            assert!(segmenter.push(&[0.05; 1536], true, now).is_none());
        }
        for frame in 1..=7 {
            let job =
                segmenter.push_pending(&[0.0; 1536], false, now, |_| (frame == 7).then_some(true));
            assert_eq!(job.is_some(), frame == 7);
        }
    }

    #[test]
    fn unfinished_draft_holds_a_confirmed_pause_for_two_frames() {
        let mut segmenter = Segmenter::default();
        let now = Instant::now();
        for _ in 0..2 {
            assert!(segmenter.push(&[0.05; 1536], true, now).is_none());
        }
        let mut polls = 0;
        for frame in 1..=8 {
            let job = segmenter.push_pending_with_cue(&[0.0; 1536], false, now, true, |_| {
                polls += 1;
                Some(true)
            });
            assert_eq!(job.is_some(), frame == 8);
        }
        assert_eq!(polls, 1);
    }

    #[test]
    fn unfinished_draft_cannot_extend_the_existing_silence_cap() {
        let mut segmenter = Segmenter::default();
        let now = Instant::now();
        for _ in 0..2 {
            assert!(segmenter.push(&[0.05; 1536], true, now).is_none());
        }
        for frame in 1..=12 {
            let job = segmenter.push_pending_with_cue(&[0.0; 1536], false, now, true, |_| {
                (frame == 11).then_some(true)
            });
            assert_eq!(job.is_some(), frame == 12);
        }
    }

    #[test]
    fn speech_can_resume_during_the_unfinished_draft_hold() {
        let mut segmenter = Segmenter::default();
        let now = Instant::now();
        for _ in 0..2 {
            assert!(segmenter.push(&[0.05; 1536], true, now).is_none());
        }
        for _ in 0..6 {
            assert!(
                segmenter
                    .push_pending_with_cue(&[0.0; 1536], false, now, true, |_| Some(true))
                    .is_none()
            );
        }
        assert!(segmenter.push(&[0.05; 1536], true, now).is_none());
        let mut polls = 0;
        for frame in 1..=6 {
            let job = segmenter.push_pending_with_cue(&[0.0; 1536], false, now, false, |_| {
                polls += 1;
                Some(true)
            });
            assert_eq!(job.is_some(), frame == 6);
        }
        assert_eq!(polls, 1);
    }

    #[test]
    fn smart_turn_pending_cannot_extend_the_silence_cap() {
        let mut segmenter = Segmenter::default();
        let now = Instant::now();
        for _ in 0..2 {
            assert!(segmenter.push(&[0.05; 1536], true, now).is_none());
        }
        for frame in 1..=12 {
            assert_eq!(
                segmenter
                    .push_pending(&[0.0; 1536], false, now, |_| None)
                    .is_some(),
                frame == 12
            );
        }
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
