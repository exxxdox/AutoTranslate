use crate::asr::{Acceleration, Asr, AsrModel, Backend, Recognition};
use crate::audio::CaptureEvent;
use crate::core::{self, AudioJob, Gate, Queue, Segmenter, SpeechGate, samples_to_ms};
use crate::draft::{DraftPrefix, EarlySentences};
use crate::endpoint::UnfinishedDraft;
use crate::japanese::JapaneseContinuation;
use crate::job::{EarlyDelivery, EarlyText, Job, Text};
use crate::language_route::LanguageRoute;
use crate::smart_turn::SmartTurn;
use crate::timing::SegmentClock;
use crate::translation::{TranslationError, TranslationRoute, Translator};
use crate::vad_gain::vad_gain;
#[cfg(test)]
use crate::vad_gain::{VAD_QUIET_MAX_GAIN, VAD_REGULAR_MAX_GAIN, VAD_REGULAR_PEAK};
use serde::Serialize;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{self, RecvTimeoutError, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use whisper_rs::{WhisperVadContext, WhisperVadContextParams};

const TICK: Duration = Duration::from_millis(25);
// Three complete Silero windows keep the gate's probabilities on the current audio frame.
const VAD_WINDOW: usize = 512;
const VAD_WINDOWS_PER_FRAME: usize = 3;
const FRAME: usize = VAD_WINDOWS_PER_FRAME * VAD_WINDOW;
// Cover the longest end decision and frame alignment, then stop synthesizing PCM until playback resumes.
const IDLE_SILENCE_LIMIT: usize = core::END_SILENCE + core::TURN_HOLD + FRAME * 2;
const IDLE_REPORT_LIMIT: Duration = Duration::from_nanos(
    (IDLE_SILENCE_LIMIT as u64 * 1_000_000_000).div_ceil(core::SAMPLE_RATE as u64),
);
const VAD_CONTEXT_FRAMES: usize = 4;
const VAD_BOOSTED_GAIN: f32 = 8.0;
const VAD_BOOSTED_START: f32 = 0.70;
const VAD_THREADS: i32 = 1;
const QUEUE_CAPACITY: usize = 16;
const VULKAN_DRAFT_INTERVAL: Duration = Duration::from_secs(1);
// Smart Turn can block the audio loop for a few frames; keep enough capture packets buffered.
const PACKET_CAPACITY: usize = 64;
const TURN_THRESHOLD: f32 = 0.5;
const ENDPOINT_DRAFT_AGE: Duration = Duration::from_millis(850);
const TRACE_INTERVAL: Duration = Duration::from_millis(200);
const VAD_MODEL: &str = "ggml-silero-v6.2.0.bin";
/// Subtitle languages with bundled translation support. Keep in sync with the Argos worker.
pub const SUPPORTED_LANGUAGES: &[&str] = &[
    "zh", "yue", "en", "ar", "de", "fr", "es", "pt", "it", "ko", "ru", "th", "vi", "ja",
];

#[derive(Clone, Serialize)]
pub struct Subtitle {
    pub text: String,
    pub stage: &'static str,
    pub session: u64,
    pub segment: u64,
    pub revision: u64,
    pub backlogged: bool,
}

impl Subtitle {
    pub fn clear(session: u64, segment: u64) -> Self {
        Self {
            text: String::new(),
            stage: "clear",
            session,
            segment,
            revision: 0,
            backlogged: false,
        }
    }
}

pub enum Event {
    Subtitle(Subtitle, Option<SegmentClock>),
    Running(Backend, Option<&'static str>),
    CaptureReady(bool),
    DetectedLanguage(Option<String>),
    Trace(Trace),
}

pub fn config() -> serde_json::Value {
    serde_json::json!({
        "sampleRate": core::SAMPLE_RATE,
        "channels": 1,
        "vadWindowSamples": VAD_WINDOW,
        "vadWindowsPerFrame": VAD_WINDOWS_PER_FRAME,
        "vadContextFrames": VAD_CONTEXT_FRAMES,
        "vadThreads": VAD_THREADS,
        "startProbability": core::START_SPEECH,
        "boostedStartProbability": VAD_BOOSTED_START,
        "keepProbability": core::KEEP_SPEECH,
        "silentRms": core::SILENT_RMS,
        "startFrames": core::START_FRAMES,
        "releaseFrames": core::RELEASE_FRAMES,
        "preRollMs": samples_to_ms(core::PRE_ROLL),
        "endSilenceMs": samples_to_ms(core::END_SILENCE),
        "trailingPadMs": samples_to_ms(core::TRAILING_PAD),
        "minSpeechMs": samples_to_ms(core::MIN_SPEECH),
        "previewIntervalMs": samples_to_ms(core::PREVIEW_INTERVAL),
        "longPhraseMs": samples_to_ms(core::LONG_PHRASE),
        "maxAudioMs": samples_to_ms(core::MAX_AUDIO),
        "turnHoldMs": samples_to_ms(core::TURN_HOLD),
        "turnThreshold": TURN_THRESHOLD,
        "smartTurn": true,
        "queueCapacity": QUEUE_CAPACITY
    })
}

#[derive(Clone, Serialize)]
pub struct Trace {
    pub session: u64,
    #[serde(flatten)]
    pub data: TraceData,
}

#[derive(Clone, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum TraceData {
    Reset,
    Audio {
        rms: f32,
        probability: f32,
        gain: f32,
        speech: bool,
        buffered_ms: usize,
        silence_ms: usize,
        end_silence_ms: usize,
    },
    Segment {
        segment: u64,
        phase: &'static str,
        audio_ms: usize,
        speech_ms: u64,
        cut: &'static str,
        pending: usize,
    },
    Turn {
        segment: u64,
        probability: f32,
        accepted: bool,
        unfinished_draft: bool,
    },
    Recognition {
        segment: u64,
        phase: &'static str,
        state: &'static str,
        elapsed_ms: Option<u64>,
        language: Option<String>,
        text: Option<String>,
    },
    Translation {
        segment: u64,
        phase: &'static str,
        state: &'static str,
        elapsed_ms: Option<u64>,
        language: String,
        text: Option<String>,
        route: TranslationRoute,
    },
    Dispatch {
        segment: u64,
        phase: &'static str,
    },
    Loss {
        capture_ms: usize,
        recognition_finals: usize,
        translation_finals: usize,
    },
}

fn trace_text(text: &str) -> Option<String> {
    let trimmed = text.trim();
    // shortcut: cap diagnostic previews at 512 characters, extend if the board needs transcripts.
    (!trimmed.is_empty()).then(|| trimmed.chars().take(512).collect())
}

enum Output {
    Text(Job<String>),
    DetectedLanguage {
        session: u64,
        language: String,
    },
    EndpointDraft {
        session: u64,
        segment: u64,
        speech_end: Instant,
        unfinished: bool,
    },
    Warning(&'static str),
    CaptureReady(bool),
    CpuFallback,
    Failed(&'static str),
    Trace(Trace),
}

struct Packet {
    generation: u64,
    timestamp: Instant,
    event: CaptureEvent,
}

impl Packet {
    fn audio_samples(&self) -> usize {
        match &self.event {
            CaptureEvent::Samples(samples, _) => samples.len(),
            CaptureEvent::Ready(_) | CaptureEvent::Idle(_) | CaptureEvent::Discontinuity => 0,
        }
    }
}

pub struct Inputs<'a> {
    pub model_dir: &'a Path,
    pub asr_model: AsrModel,
    pub worker: &'a Path,
    pub device: Option<&'a str>,
    pub acceleration: Acceleration,
    pub stop: &'a AtomicBool,
    pub session: &'a AtomicU64,
}

pub fn run(inputs: Inputs<'_>, emit: impl Fn(Event)) -> Result<(), &'static str> {
    // Native debug logging can print decoded tokens and paths.
    whisper_rs::install_logging_hooks();
    let Inputs {
        model_dir,
        asr_model,
        worker,
        device,
        acceleration,
        stop,
        session,
    } = inputs;
    let vad_path = model_dir.join(VAD_MODEL);
    let vad_bytes = vad_path.to_str().ok_or("vad_model_missing")?;
    if !vad_path.is_file() {
        return Err("vad_model_missing");
    }
    let (engine, mut backend, mut acceleration_warning) =
        Asr::start(worker, model_dir, asr_model, acceleration, stop)?;
    let mut vad_params = WhisperVadContextParams::default();
    vad_params.set_n_threads(VAD_THREADS);
    let mut vad = WhisperVadContext::new(vad_bytes, vad_params).map_err(|_| "asr_failed")?;
    let translator =
        Translator::start(worker, model_dir, acceleration, stop).map_err(translation_status)?;
    // Smart Turn is an optional quality gate; a missing model falls back to the pause threshold.
    let mut smart_turn = SmartTurn::start(worker, model_dir, stop).ok();
    let mut turn_warning = smart_turn.is_none().then_some("smart_turn_unavailable");

    let (packets_tx, packets_rx) = mpsc::sync_channel::<Packet>(PACKET_CAPACITY);
    let (output_tx, output_rx) = mpsc::channel::<Output>();
    // The translate thread owns output_tx; the main loop keeps its own sender for fallback status.
    let loop_output = output_tx.clone();
    let asr_jobs = RecognitionQueue::new();
    let translation_jobs = Mutex::new(Queue::<Job<Text>>::new(QUEUE_CAPACITY));
    let capture_generation = AtomicU64::new(0);
    let queued_audio_samples = AtomicUsize::new(0);
    let dropped_audio_samples = AtomicUsize::new(0);
    let overrun_backlog = AtomicUsize::new(0);
    let recognition_drops = AtomicUsize::new(0);
    let translation_drops = AtomicUsize::new(0);
    let mut active_session = session.load(Relaxed);

    thread::scope(|scope| {
        let output = output_tx.clone();
        let generation = &capture_generation;
        let queued_samples = &queued_audio_samples;
        let dropped_samples = &dropped_audio_samples;
        let backlog = &overrun_backlog;
        scope.spawn(move || {
            let mut capture_ready = false;
            while !stop.load(Relaxed) {
                let mut idle_complete = false;
                let result = crate::audio::capture(device, stop, |event| {
                    let completes_idle = match &event {
                        CaptureEvent::Ready(ready) => {
                            if !ready {
                                idle_complete = false;
                            }
                            report_capture_readiness(
                                &mut capture_ready,
                                *ready,
                                generation,
                                &output,
                            );
                            return;
                        }
                        CaptureEvent::Discontinuity => {
                            // Discontinuity must invalidate the queue even when it cannot accept a packet.
                            idle_complete = false;
                            generation.fetch_add(1, Relaxed);
                            return;
                        }
                        CaptureEvent::Samples(..) => {
                            idle_complete = false;
                            false
                        }
                        CaptureEvent::Idle(_) if idle_complete => return,
                        CaptureEvent::Idle(elapsed) => *elapsed >= IDLE_REPORT_LIMIT,
                    };
                    let packet = Packet {
                        generation: generation.load(Relaxed),
                        timestamp: Instant::now(),
                        event,
                    };
                    let samples = packet.audio_samples();
                    // Account before publishing so the receiver can safely subtract as soon as it gets the packet.
                    let queued_before = queued_samples.fetch_add(samples, Relaxed);
                    // Idle reports are cumulative, so a dropped tick has no audio to invalidate.
                    if let Err(error) = packets_tx.try_send(packet) {
                        queued_samples.fetch_sub(samples, Relaxed);
                        if matches!(error, TrySendError::Full(_)) && samples > 0 {
                            backlog.fetch_max(queued_before, Relaxed);
                            dropped_samples.fetch_add(samples, Relaxed);
                            generation.fetch_add(1, Relaxed);
                        }
                    } else {
                        // Retry the last cumulative idle report if the queue was full.
                        idle_complete = completes_idle;
                    }
                });
                if result.is_err() && !stop.load(Relaxed) {
                    thread::sleep(Duration::from_millis(400));
                }
            }
        });
        let output = output_tx.clone();
        let source = (worker, model_dir, asr_model, backend);
        let queues = (&asr_jobs, &translation_jobs, &translation_drops);
        scope.spawn(move || recognize(engine, source, queues, stop, session, output));
        scope.spawn(|| {
            translate(
                translator,
                (worker, model_dir, acceleration),
                &translation_jobs,
                stop,
                session,
                output_tx,
            )
        });
        emit(Event::Running(
            backend,
            acceleration_warning.or(turn_warning),
        ));

        let mut gate = Gate::new(active_session);
        let mut segmenter = Segmenter::default();
        let mut speech_gate = SpeechGate::default();
        let mut generation = 0;
        let mut visible_segment = 0;
        let mut last_audio_trace = None::<Instant>;
        let mut last_capture_loss = None::<Instant>;
        let mut reported_loss = (0, 0, 0);
        let mut capture_loss_samples = 0;
        let mut combined = Vec::new();
        let mut last_audio_end = None;
        let mut last_voiced_at = None;
        let mut endpoint_draft = None;
        let mut idle_silence = core::IdleSilence::default();
        let mut recent_audio = Vec::with_capacity(FRAME * (VAD_CONTEXT_FRAMES + 1));
        let mut vad_audio = Vec::with_capacity(FRAME * VAD_CONTEXT_FRAMES);
        let mut result = Ok(());
        while !stop.load(Relaxed) {
            let now = Instant::now();
            if last_capture_loss
                .is_none_or(|last| now.duration_since(last) >= Duration::from_secs(1))
                && dropped_audio_samples.load(Relaxed) > 0
            {
                last_capture_loss = Some(now);
                let dropped = dropped_audio_samples.swap(0, Relaxed);
                capture_loss_samples += dropped;
                let queued = overrun_backlog
                    .swap(0, Relaxed)
                    .max(queued_audio_samples.load(Relaxed));
                eprintln!(
                    "[audio capture] Discarded {} ms of queued or rejected audio ({} ms backlog)",
                    samples_to_ms(dropped),
                    samples_to_ms(queued)
                );
            }
            let mut reset = generation != capture_generation.load(Relaxed);
            while let Ok(output) = output_rx.try_recv() {
                match output {
                    Output::DetectedLanguage {
                        session: detected_session,
                        language,
                    } if !reset
                        && generation == capture_generation.load(Relaxed)
                        && detected_session == session.load(Relaxed) =>
                    {
                        // Detection drives subtitle stitching and the UI only; segmentation is language-independent.
                        emit(Event::DetectedLanguage(Some(language)));
                    }
                    Output::EndpointDraft {
                        session: source_session,
                        segment,
                        speech_end,
                        unfinished,
                    } if !reset && source_session == active_session => {
                        endpoint_draft = unfinished.then_some((segment, speech_end));
                    }
                    Output::Warning(code) => emit(Event::Running(
                        backend,
                        (!code.is_empty())
                            .then_some(code)
                            .or(acceleration_warning)
                            .or(turn_warning),
                    )),
                    Output::CaptureReady(ready) => emit(Event::CaptureReady(ready)),
                    Output::CpuFallback => {
                        backend = Backend::Cpu;
                        acceleration_warning = Some("gpu_fallback");
                        emit(Event::Running(backend, acceleration_warning));
                    }
                    Output::Failed(code) => {
                        result = Err(code);
                        break;
                    }
                    Output::Text(job)
                        if !reset
                            && generation == capture_generation.load(Relaxed)
                            && job.live(session) =>
                    {
                        let now = Instant::now();
                        let expiry = now + Duration::from_secs(4);
                        let expiry = job
                            .draft_deadline
                            .map_or(expiry, |deadline| expiry.min(deadline));
                        let finalized = job.clock.is_some();
                        if gate.accept_revision(
                            job.session,
                            job.segment,
                            job.revision,
                            now,
                            expiry,
                            finalized,
                        ) {
                            visible_segment = job.segment;
                            let asr_pending = asr_jobs.pending.lock().unwrap().len();
                            let translation_pending = translation_jobs.lock().unwrap().len();
                            emit(Event::Subtitle(
                                Subtitle {
                                    text: job.data,
                                    stage: if finalized { "final" } else { "draft" },
                                    session: active_session,
                                    segment: visible_segment,
                                    revision: job.revision,
                                    // Expand the overlay when more results are likely to arrive in a burst.
                                    backlogged: asr_pending + translation_pending >= 3,
                                },
                                job.clock,
                            ));
                        }
                    }
                    Output::Trace(trace)
                        if !reset
                            && generation == capture_generation.load(Relaxed)
                            && trace.session == session.load(Relaxed) =>
                    {
                        emit(Event::Trace(trace));
                    }
                    Output::Text(_)
                    | Output::Trace(_)
                    | Output::DetectedLanguage { .. }
                    | Output::EndpointDraft { .. } => {}
                }
            }
            if result.is_err() {
                break;
            }
            // Reap a stuck or superseded request even if no new audio frame reaches the gate.
            if let Some(error) = smart_turn.as_mut().and_then(|turn| turn.maintain().err()) {
                smart_turn = None;
                turn_warning = Some(error);
                let _ = loop_output.send(Output::Warning(error));
            }
            if let Some(revision) = gate.expire(Instant::now()) {
                let mut cleared = Subtitle::clear(active_session, visible_segment);
                cleared.revision = revision;
                emit(Event::Subtitle(cleared, None));
            }
            let packet = match packets_rx.recv_timeout(TICK) {
                Ok(packet) => Some(packet),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            };
            let current_generation = capture_generation.load(Relaxed);
            reset |= generation != current_generation;
            if reset {
                generation = current_generation;
                active_session = session.fetch_add(1, Relaxed) + 1;
                gate = Gate::new(active_session);
                segmenter = Segmenter::default();
                speech_gate.reset();
                if let Some(turn) = smart_turn.as_mut() {
                    turn.cancel();
                }
                combined.clear();
                last_audio_end = None;
                last_voiced_at = None;
                endpoint_draft = None;
                idle_silence = core::IdleSilence::default();
                recent_audio.clear();
                visible_segment = 0;
                last_audio_trace = None;
                recognition_drops.fetch_add(discard_pending(&asr_jobs.pending), Relaxed);
                translation_drops.fetch_add(discard_pending(&translation_jobs), Relaxed);
                emit(Event::DetectedLanguage(None));
                emit(Event::Subtitle(Subtitle::clear(active_session, 0), None));
                emit(Event::Trace(Trace {
                    session: active_session,
                    data: TraceData::Reset,
                }));
            }
            let loss = (
                samples_to_ms(capture_loss_samples),
                recognition_drops.load(Relaxed),
                translation_drops.load(Relaxed),
            );
            // A capture reset clears trace state, but loss stays visible for the whole run.
            if loss != (0, 0, 0) && (loss != reported_loss || reset) {
                reported_loss = loss;
                emit(Event::Trace(Trace {
                    session: active_session,
                    data: TraceData::Loss {
                        capture_ms: loss.0,
                        recognition_finals: loss.1,
                        translation_finals: loss.2,
                    },
                }));
            }
            let Some(packet) = packet else {
                continue;
            };
            let packet_samples = packet.audio_samples();
            queued_audio_samples.fetch_sub(packet_samples, Relaxed);
            if packet.generation != generation {
                dropped_audio_samples.fetch_add(packet_samples, Relaxed);
                continue;
            }
            let audio_end = match packet.event {
                CaptureEvent::Samples(samples, end) => {
                    idle_silence = core::IdleSilence::default();
                    combined.extend_from_slice(&samples);
                    last_audio_end = Some(end);
                    end
                }
                CaptureEvent::Idle(elapsed) => {
                    let Some(last_end) = last_audio_end else {
                        continue;
                    };
                    idle_silence.extend_until(elapsed, IDLE_SILENCE_LIMIT, &mut combined);
                    last_end + elapsed.min(IDLE_REPORT_LIMIT)
                }
                CaptureEvent::Ready(_) | CaptureEvent::Discontinuity => continue,
            };
            let combined_len = combined.len();
            let mut frames = combined.chunks_exact(FRAME);
            for (index, frame) in frames.by_ref().enumerate() {
                let observed_at = frame_end(audio_end, combined_len - (index + 1) * FRAME);
                let rms = core::frame_rms(frame);
                let audible = rms >= core::SILENT_RMS;
                let (gain, input) = vad_input(
                    frame,
                    audible,
                    speech_gate.active(),
                    &mut recent_audio,
                    &mut vad_audio,
                );
                let probabilities = if let Some(input) = input {
                    if vad.detect_speech(input).is_err() {
                        result = Err("asr_failed");
                        break;
                    }
                    vad.probabilities()
                } else {
                    &[]
                };
                // A strongly amplified background needs more evidence before opening a segment.
                let start_probability = if gain > VAD_BOOSTED_GAIN {
                    VAD_BOOSTED_START
                } else {
                    core::START_SPEECH
                };
                let speech_frame =
                    speech_gate.update_with_onset(audible, probabilities, start_probability);
                let speech = speech_frame.is_speech();
                if speech {
                    last_voiced_at = Some(observed_at);
                }
                // Only a stable tail from this audio window can extend its pause.
                let unfinished_draft = endpoint_draft.is_some_and(|(segment, end)| {
                    segment == segmenter.segment_id()
                        && last_voiced_at.is_some_and(|latest| {
                            latest.saturating_duration_since(end) <= ENDPOINT_DRAFT_AGE
                        })
                });
                let mut turn_error = None;
                let mut turn_score = None;
                let final_audio = match smart_turn.as_mut() {
                    Some(turn) => {
                        if speech {
                            turn.cancel();
                        }
                        let audio = segmenter.push_pending_with_cue(
                            frame,
                            speech_frame,
                            observed_at,
                            unfinished_draft,
                            |audio| match turn.poll(audio) {
                                Ok(probability) => {
                                    turn_score = probability;
                                    probability.map(|value| value >= TURN_THRESHOLD)
                                }
                                Err(error) => {
                                    turn_error = Some(error);
                                    Some(true)
                                }
                            },
                        );
                        if audio.is_some() {
                            turn.cancel();
                        }
                        audio
                    }
                    None => segmenter.push(frame, speech_frame, observed_at),
                };
                if let Some(error) = turn_error {
                    smart_turn = None;
                    turn_warning = Some(error);
                    let _ = loop_output.send(Output::Warning(error));
                }
                if let Some(probability) = turn_score {
                    emit(Event::Trace(Trace {
                        session: active_session,
                        data: TraceData::Turn {
                            segment: segmenter.segment_id(),
                            probability,
                            accepted: probability >= TURN_THRESHOLD,
                            unfinished_draft,
                        },
                    }));
                }
                let now = Instant::now();
                if last_audio_trace.is_none_or(|last| now.duration_since(last) >= TRACE_INTERVAL) {
                    last_audio_trace = Some(now);
                    let probability = probabilities
                        .iter()
                        .rev()
                        .take(VAD_WINDOWS_PER_FRAME)
                        .copied()
                        .fold(0.0, f32::max);
                    emit(Event::Trace(Trace {
                        session: active_session,
                        data: TraceData::Audio {
                            rms,
                            probability,
                            gain,
                            speech,
                            buffered_ms: segmenter.buffered_ms(),
                            silence_ms: segmenter.silence_ms(),
                            end_silence_ms: segmenter.end_silence_ms(),
                        },
                    }));
                }
                let is_final = final_audio.is_some();
                if let Some(audio) = final_audio.or_else(|| {
                    drafts_allowed(
                        translation_jobs.lock().unwrap().len(),
                        queued_audio_samples.load(Relaxed),
                    )
                    .then(|| asr_jobs.preview(&mut segmenter))
                    .flatten()
                }) {
                    // Drafts have a freshness budget. Finals can wait for the bounded queue to drain.
                    let audio_ms = samples_to_ms(audio.samples.len());
                    let budget =
                        Duration::from_secs(6 + (audio.samples.len() / core::SAMPLE_RATE) as u64);
                    let (segment, speech_ms, cut) =
                        (audio.segment, audio.speech_ms, audio.cut.id());
                    let (pending, dropped) = enqueue(
                        &asr_jobs.pending,
                        Job {
                            session: active_session,
                            segment: audio.segment,
                            revision: 0,
                            draft_deadline: (!is_final).then_some(packet.timestamp + budget),
                            clock: is_final.then(|| {
                                SegmentClock::new(
                                    active_session,
                                    audio.segment,
                                    audio.speech_ms,
                                    audio.speech_end,
                                    Instant::now(),
                                )
                            }),
                            data: audio,
                        },
                    );
                    recognition_drops.fetch_add(usize::from(dropped), Relaxed);
                    emit(Event::Trace(Trace {
                        session: active_session,
                        data: TraceData::Segment {
                            segment,
                            phase: phase(is_final),
                            audio_ms,
                            speech_ms,
                            cut,
                            pending,
                        },
                    }));
                }
            }
            if result.is_err() {
                break;
            }
            let remaining = frames.remainder().len();
            combined.drain(..combined.len() - remaining);
        }
        stop.store(true, Relaxed);
        result
    })
}

fn report_capture_readiness(
    current: &mut bool,
    ready: bool,
    generation: &AtomicU64,
    output: &mpsc::Sender<Output>,
) {
    // Translation can clear its own warning while the capture thread is still reconnecting.
    if *current != ready {
        // An opened stream ended. Failed attempts to reopen it do not break audio again.
        if !ready {
            generation.fetch_add(1, Relaxed);
        }
        *current = ready;
        let _ = output.send(Output::CaptureReady(ready));
    }
}

fn frame_end(packet_end: Instant, trailing_samples: usize) -> Instant {
    packet_end - crate::audio::sample_duration(trailing_samples)
}

fn drafts_allowed(translation_pending: usize, capture_pending: usize) -> bool {
    // Give the two shared inference stages and the capture loop headroom before dropping finals.
    translation_pending < 2 && capture_pending < 2 * FRAME
}

fn without_overlap<'a>(previous: &str, current: &'a str, language: &str) -> &'a str {
    let cjk = matches!(language, "zh" | "yue" | "ja");
    let (minimum, maximum) = if cjk { (2, 4) } else { (1, 2) };
    let punctuation =
        |c: char| c.is_ascii_punctuation() || "。！？、，；：﹁﹂「」『』“”‘’".contains(c);
    let tokens = |text: &str| -> Vec<(usize, String)> {
        if cjk {
            text.char_indices()
                .filter(|&(_, c)| !c.is_whitespace() && !punctuation(c))
                .map(|(index, c)| (index + c.len_utf8(), c.to_string()))
                .collect()
        } else {
            let mut end = 0;
            text.split_inclusive(char::is_whitespace)
                .filter_map(|chunk| {
                    end += chunk.len();
                    let word = chunk.trim_end().trim_matches(punctuation);
                    (!word.is_empty()).then(|| (end, word.to_lowercase()))
                })
                .collect()
        }
    };
    let before = tokens(previous);
    let after = tokens(current);
    // Keep ambiguous repetitions if the match would erase the entire new transcript.
    // Avoid clipping embedded Latin words in CJK subtitles or matching short filler words.
    for count in (minimum..=maximum.min(before.len()).min(after.len())).rev() {
        let head = &after[..count];
        if (cjk && head.iter().any(|(_, token)| token.is_ascii()))
            || (!cjk && count == 1 && head[0].1.chars().count() < 3)
        {
            continue;
        }
        if before[before.len() - count..]
            .iter()
            .zip(head)
            .all(|(a, b)| a.1 == b.1)
        {
            if count == after.len() {
                return current;
            }
            return current[head[count - 1].0..].trim_start_matches(|c: char| {
                c.is_whitespace() || "。！？、，；：﹂」』”’,.;:!?".contains(c)
            });
        }
    }
    current
}

fn vad_input<'a>(
    frame: &[f32],
    audible: bool,
    speech_active: bool,
    recent_audio: &mut Vec<f32>,
    vad_audio: &'a mut Vec<f32>,
) -> (f32, Option<&'a [f32]>) {
    recent_audio.extend_from_slice(frame);
    // Each Silero call rebuilds its state from recent context, including skipped quiet frames.
    if recent_audio.len() > FRAME * VAD_CONTEXT_FRAMES {
        recent_audio.drain(..FRAME);
    }
    let gain = vad_gain(recent_audio, speech_active);
    if !audible {
        // The energy gate already rejects this frame regardless of the model score.
        return (gain, None);
    }
    vad_audio.clear();
    vad_audio.extend(recent_audio.iter().map(|sample| sample * gain));
    (gain, Some(vad_audio))
}

fn phase(finalized: bool) -> &'static str {
    if finalized { "final" } else { "draft" }
}

fn next_translation(
    jobs: &mut Queue<Job<Text>>,
    last_vulkan_draft: Option<(u64, Instant)>,
    now: Instant,
) -> Option<Job<Text>> {
    let next = jobs.front()?;
    // Finals and OpenCC bypass the Vulkan draft rate limit.
    if next.clock.is_none()
        && !matches!(next.data.language.as_str(), "zh" | "yue")
        && last_vulkan_draft.is_some_and(|(session, started)| {
            next.session == session
                && now.saturating_duration_since(started) < VULKAN_DRAFT_INTERVAL
        })
    {
        return None;
    }
    jobs.pop()
}

fn enqueue<T>(queue: &Mutex<Queue<Job<T>>>, job: Job<T>) -> (usize, bool) {
    let mut queue = queue.lock().unwrap();
    let now = Instant::now();
    let finalized = job.clock.is_some();
    // Stale drafts should not delay a final or use up queue slots.
    queue.retain(|pending| {
        pending.draft_deadline.is_none_or(|deadline| deadline > now)
            && (pending.clock.is_some()
                || pending.session != job.session
                || (pending.segment != job.segment
                    && (!finalized || pending.segment > job.segment)))
    });
    let dropped = if finalized {
        queue
            .push_final(job, |pending| pending.clock.is_none())
            .is_some_and(|evicted| evicted.clock.is_some())
    } else {
        queue.push_if_space(job);
        false
    };
    (queue.len(), dropped)
}

fn discard_pending<T>(queue: &Mutex<Queue<Job<T>>>) -> usize {
    let mut queue = queue.lock().unwrap();
    let mut finals = 0;
    while let Some(job) = queue.pop() {
        finals += usize::from(job.clock.is_some());
    }
    finals
}

struct RecognitionQueue {
    pending: Mutex<Queue<Job<AudioJob>>>,
    active: AtomicBool,
}

impl RecognitionQueue {
    fn new() -> Self {
        Self {
            pending: Mutex::new(Queue::new(QUEUE_CAPACITY)),
            active: AtomicBool::new(false),
        }
    }

    fn preview(&self, segmenter: &mut Segmenter) -> Option<AudioJob> {
        // Avoid copying the growing PCM or consuming the preview interval while ASR is busy.
        let idle = self.pending.lock().unwrap().len() == 0 && !self.active.load(Relaxed);
        if idle { segmenter.preview() } else { None }
    }

    fn pop(&self) -> Option<(Job<AudioJob>, ActiveRecognition<'_>)> {
        let mut pending = self.pending.lock().unwrap();
        let job = pending.pop()?;
        // A dequeued job is already active when the producer next checks the queue.
        self.active.store(true, Relaxed);
        Some((job, ActiveRecognition(&self.active)))
    }
}

struct ActiveRecognition<'a>(&'a AtomicBool);

impl Drop for ActiveRecognition<'_> {
    fn drop(&mut self) {
        self.0.store(false, Relaxed);
    }
}

fn detect_language(
    last: &mut Option<(u64, String)>,
    session: u64,
    language: &str,
    output: &mpsc::Sender<Output>,
) {
    if !last
        .as_ref()
        .is_some_and(|(seen_session, seen)| *seen_session == session && seen == language)
    {
        *last = Some((session, language.into()));
        let _ = output.send(Output::DetectedLanguage {
            session,
            language: language.into(),
        });
    }
}

fn release_recognition_timers(
    continuation: &mut JapaneseContinuation,
    language_route: &mut LanguageRoute<Job<Text>>,
    (session, now, release_route): (u64, Instant, bool),
    last_detection: &mut Option<(u64, String)>,
    output: &mpsc::Sender<Output>,
    send_text: &mut impl FnMut(Job<Text>),
) {
    // Both timers must advance even while the next ASR request is waiting for its first token.
    if let Some(ready) = continuation.take_ready(session, now) {
        send_text(ready);
    }
    language_route.reset(session);
    let ready = if release_route {
        language_route.release()
    } else {
        language_route.expire(now)
    };
    for job in ready {
        detect_language(last_detection, job.session, &job.data.language, output);
        send_text(job);
    }
}

fn recognize(
    mut engine: Asr,
    (worker, models, model, mut backend): (&Path, &Path, AsrModel, Backend),
    (jobs, translation, translation_drops): (
        &RecognitionQueue,
        &Mutex<Queue<Job<Text>>>,
        &AtomicUsize,
    ),
    stop: &AtomicBool,
    session: &AtomicU64,
    output: mpsc::Sender<Output>,
) {
    let mut revision = 0;
    let mut last_detection = None::<(u64, String)>;
    let mut last_draft = None::<(u64, u64, String, String)>;
    let mut previous_final = None::<(u64, u64, String, String)>;
    let mut draft_prefix = DraftPrefix::default();
    let mut early = EarlySentences::default();
    let mut early_missed = None::<Arc<AtomicBool>>;
    let mut unfinished = UnfinishedDraft::default();
    let mut language_route = LanguageRoute::<Job<Text>>::default();
    let mut continuation = JapaneseContinuation::default();
    while !stop.load(Relaxed) {
        let mut send_text = |mut job: Job<Text>| {
            revision += 1;
            job.revision = revision;
            let (_, dropped) = enqueue(translation, job);
            translation_drops.fetch_add(usize::from(dropped), Relaxed);
        };
        release_recognition_timers(
            &mut continuation,
            &mut language_route,
            (session.load(Relaxed), Instant::now(), false),
            &mut last_detection,
            &output,
            &mut send_text,
        );
        let Some((mut job, _active)) = jobs.pop() else {
            thread::sleep(TICK);
            continue;
        };
        if !job.live(session) {
            continue;
        }
        language_route.reset(job.session);
        if early.start(job.session, job.segment) {
            early_missed = None;
        }
        let mut clock = job.clock.take();
        let is_final = clock.is_some();
        if is_final {
            unfinished.clear();
        }
        let adjacent = previous_final.as_ref().filter(|(generation, segment, ..)| {
            job.data.overlap_samples > 0
                && *generation == job.session
                && *segment + 1 == job.segment
        });
        let mut final_transcript = None;
        let decode_start = Instant::now();
        let report = |state, elapsed_ms, language, text| {
            let _ = output.send(Output::Trace(Trace {
                session: job.session,
                data: TraceData::Recognition {
                    segment: job.segment,
                    phase: phase(is_final),
                    state,
                    elapsed_ms,
                    language,
                    text,
                },
            }));
        };
        report("working", None, None, None);
        let mut publish = |result: Option<Recognition>, settled: bool| {
            release_recognition_timers(
                &mut continuation,
                &mut language_route,
                (
                    session.load(Relaxed),
                    Instant::now(),
                    result.is_none() && settled,
                ),
                &mut last_detection,
                &output,
                &mut send_text,
            );
            let Some(result) = result else { return };
            if !job.live(session) {
                return;
            }
            if settled && !is_final {
                let cue = unfinished.observe(
                    job.session,
                    job.segment,
                    result.language.as_deref().unwrap_or(""),
                    &result.text,
                );
                let _ = output.send(Output::EndpointDraft {
                    session: job.session,
                    segment: job.segment,
                    speech_end: job.data.speech_end,
                    unfinished: cue,
                });
            }
            let Some(language) = result.language else {
                if settled {
                    draft_prefix.clear();
                    early.interrupt();
                }
                return;
            };
            if !SUPPORTED_LANGUAGES.contains(&language.as_str()) {
                detect_language(&mut last_detection, job.session, &language, &output);
                draft_prefix.clear();
                if settled {
                    early.interrupt();
                    let _ = output.send(Output::Warning("unsupported_language"));
                }
                return;
            }
            let finalized = settled && is_final;
            if !finalized && !drafts_allowed(translation.lock().unwrap().len(), 0) {
                if settled {
                    early.interrupt();
                }
                return;
            }
            let mut value = result.text.trim();
            if let Some((_, _, previous_language, previous)) = adjacent
                && previous_language == &language
            {
                value = without_overlap(previous, value, &language);
            }
            if value.is_empty() {
                draft_prefix.clear();
                if settled {
                    early.interrupt();
                }
                return;
            }
            let direct = matches!(language.as_str(), "zh" | "yue");
            if !finalized && language_route.blocks_draft(direct, job.data.speech_ms, settled) {
                if settled {
                    early.interrupt();
                }
                return;
            }
            if !direct && finalized {
                for ready in language_route.foreign(&language) {
                    continuation.accept(
                        ready,
                        false,
                        (job.data.speech_start, job.data.speech_end),
                        Instant::now(),
                        &mut send_text,
                    );
                }
            }
            if !direct || !finalized {
                detect_language(&mut last_detection, job.session, &language, &output);
            }
            if finalized {
                final_transcript =
                    Some((job.session, job.segment, language.clone(), value.to_owned()));
            }
            let full_value = value;
            if settled && !is_final {
                // Keep existing Japanese continuation ordering if the preceding audio cut mid-sentence.
                if continuation.waiting() {
                    early.interrupt();
                } else if let Some((row, sentence)) = early.confirm(&language, value) {
                    let missed =
                        early_missed.get_or_insert_with(|| Arc::new(AtomicBool::new(false)));
                    let mut clock = SegmentClock::new(
                        job.session,
                        row,
                        job.data.speech_ms,
                        job.data.speech_end,
                        decode_start,
                    );
                    clock.recognized(decode_start, Instant::now());
                    send_text(Job {
                        session: job.session,
                        segment: row,
                        revision: 0,
                        draft_deadline: None,
                        clock: Some(clock),
                        data: Text {
                            language: language.clone(),
                            value: sentence.to_owned(),
                            early: Some(EarlyText::Sentence(EarlyDelivery::new(Arc::clone(
                                missed,
                            )))),
                        },
                    });
                    draft_prefix.clear();
                }
            }
            let row = early.row();
            let Some(value) = early.remaining(&language, value, finalized) else {
                return;
            };
            if value.is_empty() && !finalized {
                return;
            }
            // Confirm foreign draft input before it reaches either translation engine.
            // The complete final and Chinese/Cantonese script conversion keep their original input.
            let value = if finalized || direct {
                draft_prefix.clear();
                value
            } else {
                let Some(prefix) =
                    draft_prefix.observe(job.session, row, &language, value, settled)
                else {
                    return;
                };
                prefix
            };
            if let Some((generation, segment, previous_language, previous)) = &last_draft
                && *generation == job.session
                && *segment == row
            {
                // A longer audio window starts decoding from the beginning. Keep the
                // old line until the new hypothesis catches up or the window finishes.
                if (!finalized
                    && (!settled || !direct)
                    && value.chars().count() < previous.chars().count())
                    || (!finalized && &language == previous_language && value == previous)
                {
                    return;
                }
            }
            let text = Text {
                language,
                value: value.to_owned(),
                // The translation worker sees earlier queue outcomes before it takes this remainder.
                early: early_missed
                    .as_ref()
                    .filter(|_| finalized && value != full_value)
                    .map(|missed| EarlyText::Remainder {
                        missed: Arc::clone(missed),
                        full: full_value.to_owned(),
                    }),
            };
            last_draft = Some((job.session, row, text.language.clone(), text.value.clone()));
            let mut final_clock = if finalized { clock.take() } else { None };
            if let Some(clock) = &mut final_clock {
                clock.subtitle_row(row);
                clock.recognized(decode_start, Instant::now());
            }
            let recognized = Job {
                session: job.session,
                segment: row,
                revision: 0,
                draft_deadline: (!finalized).then(|| {
                    job.draft_deadline
                        .unwrap_or(decode_start + Duration::from_secs(4))
                }),
                clock: final_clock,
                data: text,
            };
            let now = Instant::now();
            let speech = (job.data.speech_start, job.data.speech_end);
            if finalized && direct {
                for ready in language_route.direct(recognized, job.data.speech_ms, now) {
                    detect_language(
                        &mut last_detection,
                        ready.session,
                        &ready.data.language,
                        &output,
                    );
                    continuation.accept(ready, false, speech, now, &mut send_text);
                }
            } else {
                continuation.accept(
                    recognized,
                    job.data.cut.forced(),
                    speech,
                    now,
                    &mut send_text,
                );
            }
        };
        let mut result = engine.decode(&job.data.samples, stop, |draft| publish(draft, false));
        if matches!(&result, Err(error) if *error != "asr_truncated")
            && backend == Backend::Gpu
            && !stop.load(Relaxed)
        {
            publish(None, true);
            // Release GPU resources before attempting to restart on CPU.
            drop(engine);
            match Asr::start(worker, models, model, Acceleration::Cpu, stop) {
                Ok((replacement, _, _)) => {
                    engine = replacement;
                    backend = Backend::Cpu;
                    let _ = output.send(Output::CpuFallback);
                    if !job.live(session) {
                        if job.session == session.load(Relaxed) {
                            report(
                                "empty",
                                Some(decode_start.elapsed().as_millis() as u64),
                                None,
                                None,
                            );
                        }
                        continue;
                    }
                    result = engine.decode(&job.data.samples, stop, |draft| publish(draft, false));
                }
                Err(error) => {
                    report(
                        "error",
                        Some(decode_start.elapsed().as_millis() as u64),
                        None,
                        None,
                    );
                    let _ = output.send(Output::Failed(error));
                    break;
                }
            }
        }
        let elapsed = Some(decode_start.elapsed().as_millis() as u64);
        match result {
            Ok(result) => {
                if job.session == session.load(Relaxed) && !stop.load(Relaxed) {
                    let text = trace_text(&result.text);
                    report(
                        if text.is_some() { "done" } else { "empty" },
                        elapsed,
                        result.language.clone(),
                        text,
                    );
                }
                publish(Some(result), true);
            }
            Err("asr_truncated") if !stop.load(Relaxed) => {
                report("error", elapsed, None, None);
                draft_prefix.clear();
                early.interrupt();
                if is_final && job.live(session) {
                    let _ = output.send(Output::Warning("asr_truncated"));
                }
            }
            Err(error) if !stop.load(Relaxed) => {
                report("error", elapsed, None, None);
                let _ = output.send(Output::Failed(error));
                break;
            }
            Err(_) => break,
        }
        if is_final {
            previous_final = final_transcript;
        }
    }
}

#[derive(Default)]
struct TranslationRecovery {
    retry: Option<(Job<Text>, Instant)>,
    retrying: bool,
    restarted: bool,
    without_vulkan: bool,
}

impl TranslationRecovery {
    fn next(
        &mut self,
        jobs: &mut Queue<Job<Text>>,
        last_vulkan_draft: Option<(u64, Instant)>,
        now: Instant,
    ) -> Option<(Job<Text>, Instant)> {
        // Keep a failed final ahead of every newly queued result and preserve its timing.
        self.retrying = self.retry.is_some();
        self.retry
            .take()
            .or_else(|| next_translation(jobs, last_vulkan_draft, now).map(|job| (job, now)))
    }

    fn restart(&mut self, error: TranslationError, job: Job<Text>, started: Instant) -> bool {
        let finalized = job.clock.is_some();
        match error {
            TranslationError::CancelTimeout if !self.without_vulkan => self.without_vulkan = true,
            TranslationError::Worker if !self.retrying && (finalized || !self.restarted) => {}
            _ => return false,
        }
        self.retry = finalized.then_some((job, started));
        self.restarted = true;
        true
    }

    fn succeeded(&mut self) {
        self.restarted = false;
    }
}

fn translate(
    mut translator: Translator,
    (worker, model_dir, acceleration): (&Path, &Path, Acceleration),
    jobs: &Mutex<Queue<Job<Text>>>,
    stop: &AtomicBool,
    session: &AtomicU64,
    output: mpsc::Sender<Output>,
) {
    let mut recovery = TranslationRecovery::default();
    let mut last_vulkan_draft = None;
    while !stop.load(Relaxed) {
        let job = recovery.next(&mut jobs.lock().unwrap(), last_vulkan_draft, Instant::now());
        let Some((mut job, started)) = job else {
            thread::sleep(TICK);
            continue;
        };
        if !job.live(session) {
            continue;
        }
        job.data.restore_early_prefix();
        if job.data.value.is_empty() {
            continue;
        }
        let translation_start = Instant::now();
        let finalized = job.clock.is_some();
        let report = |route, state, elapsed_ms, text| {
            let _ = output.send(Output::Trace(Trace {
                session: job.session,
                data: TraceData::Translation {
                    segment: job.segment,
                    phase: phase(finalized),
                    state,
                    elapsed_ms,
                    language: job.data.language.clone(),
                    text,
                    route,
                },
            }));
        };
        let mut route = None;
        let should_cancel = || {
            !job.live(session)
                || jobs.lock().unwrap().front().is_some_and(|pending| {
                    pending.session == job.session && pending.clock.is_some()
                })
        };
        let translated = translator.translate(
            &job.data.language,
            &job.data.value,
            finalized,
            stop,
            should_cancel,
            |actual, ready| {
                if !finalized && ready {
                    match actual {
                        TranslationRoute::HyMtVulkan => {
                            last_vulkan_draft = Some((job.session, Instant::now()));
                        }
                        TranslationRoute::Argos => last_vulkan_draft = None,
                        _ => {}
                    }
                }
                if route.replace(actual) != Some(actual) {
                    report(actual, "working", None, None);
                }
            },
        );
        if stop.load(Relaxed) {
            break;
        }
        if let Some(route) = route
            && job.session == session.load(Relaxed)
        {
            let elapsed = Some(translation_start.elapsed().as_millis() as u64);
            match &translated {
                Ok(text) => {
                    let text = trace_text(text);
                    report(
                        route,
                        if text.is_some() { "done" } else { "empty" },
                        elapsed,
                        text,
                    );
                }
                Err(TranslationError::Cancelled | TranslationError::CancelTimeout) => {
                    report(route, "cancelled", elapsed, None);
                }
                Err(_) => report(route, "error", elapsed, None),
            }
        }
        match translated {
            Ok(text) => {
                recovery.succeeded();
                if text.trim().is_empty() || !job.live(session) {
                    continue;
                }
                if let Some(clock) = &mut job.clock {
                    clock.translated(started, Instant::now());
                }
                if let Some(EarlyText::Sentence(delivery)) = &mut job.data.early {
                    delivery.delivered();
                }
                let _ = output.send(Output::Warning(""));
                let _ = output.send(Output::Text(job.with_data(text)));
            }
            Err(TranslationError::Cancelled) => {}
            Err(error @ (TranslationError::Worker | TranslationError::CancelTimeout)) => {
                if !recovery.restart(error, job, started) {
                    let _ = output.send(Output::Failed("translator_unavailable"));
                    break;
                }
                // A failed translator cannot invalidate capture and recognition state.
                drop(translator);
                let replacement = if recovery.without_vulkan {
                    Translator::start_without_vulkan(worker, model_dir, acceleration, stop)
                } else {
                    Translator::start(worker, model_dir, acceleration, stop)
                };
                match replacement {
                    Ok(replacement) => {
                        translator = replacement;
                        last_vulkan_draft = None;
                    }
                    Err(error) => {
                        let _ = output.send(Output::Failed(translation_status(error)));
                        break;
                    }
                }
            }
            Err(error) => {
                let _ = output.send(Output::Warning(translation_status(error)));
            }
        }
    }
}

fn translation_status(error: TranslationError) -> &'static str {
    match error {
        TranslationError::Worker
        | TranslationError::Cancelled
        | TranslationError::CancelTimeout => "translator_unavailable",
        TranslationError::Unsupported => "unsupported_language",
        TranslationError::Models => "model_missing",
        TranslationError::Request => "translation_failed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_from_a_single_packet_have_distinct_sample_end_times() {
        let end = Instant::now();
        assert_eq!(
            frame_end(end, FRAME + 80) + Duration::from_millis(96),
            frame_end(end, 80)
        );
        assert_eq!(frame_end(end, 80) + Duration::from_millis(5), end);
    }

    #[test]
    fn overlap_only_removes_an_exact_adjacent_boundary() {
        assert_eq!(
            without_overlap("It is ready.", "Ready, go now!", "en"),
            "go now!"
        );
        assert_eq!(
            without_overlap("向前出发。", "出发之后再联系。", "zh"),
            "之后再联系。"
        );
        assert_eq!(
            without_overlap("They will go.", "Goal achieved!", "en"),
            "Goal achieved!"
        );
        assert_eq!(without_overlap("走。", "走开吧。", "zh"), "走开吧。");
        assert_eq!(without_overlap("Stop!", "Stop!", "en"), "Stop!");
        assert_eq!(
            without_overlap("again again", "again again", "en"),
            "again again"
        );
        assert_eq!(without_overlap("小心！", "小心！", "zh"), "小心！");
        assert_eq!(
            without_overlap("出发。", "「出发！」她接着说明。", "zh"),
            "她接着说明。"
        );
    }

    #[test]
    fn capture_or_translation_pressure_suppresses_drafts() {
        assert!(drafts_allowed(0, 0));
        assert!(!drafts_allowed(2, 0));
        assert!(!drafts_allowed(0, FRAME * 2));
    }

    #[test]
    fn queue_reports_final_loss_but_not_discarded_drafts() {
        let jobs = Mutex::new(Queue::new(1));
        let now = Instant::now();
        let job = |segment, finalized: bool| Job {
            session: 1,
            segment,
            revision: 0,
            draft_deadline: None,
            clock: finalized.then(|| SegmentClock::new(1, segment, 100, now, now)),
            data: (),
        };
        assert_eq!(enqueue(&jobs, job(1, false)), (1, false));
        assert_eq!(enqueue(&jobs, job(1, true)), (1, false));
        assert_eq!(enqueue(&jobs, job(2, true)), (1, true));
    }

    #[test]
    fn resetting_a_queue_counts_abandoned_finals_only() {
        let jobs = Mutex::new(Queue::new(4));
        let now = Instant::now();
        enqueue(
            &jobs,
            Job {
                session: 1,
                segment: 1,
                revision: 0,
                draft_deadline: None,
                clock: Some(SegmentClock::new(1, 1, 100, now, now)),
                data: (),
            },
        );
        enqueue(
            &jobs,
            Job {
                session: 1,
                segment: 2,
                revision: 0,
                draft_deadline: None,
                clock: None,
                data: (),
            },
        );
        assert_eq!(discard_pending(&jobs), 1);
        assert_eq!(discard_pending(&jobs), 0);
    }

    #[test]
    fn worker_restart_retries_the_failed_final_before_the_pending_queue() {
        let now = Instant::now();
        let failed = final_text_job(1, 4, "en", "First", now);
        let mut queued = Queue::new(4);
        queued.push_final(final_text_job(1, 5, "en", "Second", now), |_| false);
        let mut recovery = TranslationRecovery::default();
        assert!(recovery.restart(TranslationError::Worker, failed, now));
        assert!(!recovery.without_vulkan);
        let (retried, started) = recovery
            .next(&mut queued, None, now + Duration::from_secs(2))
            .unwrap();
        assert_eq!(
            (retried.session, retried.segment, retried.revision),
            (1, 4, 4)
        );
        assert_eq!(started, now);
        assert_eq!(queued.len(), 1);
        assert!(!recovery.restart(TranslationError::Worker, retried, started));
        assert_eq!(recovery.next(&mut queued, None, now).unwrap().0.segment, 5);
    }

    #[test]
    fn cancellation_timeout_retires_vulkan_for_subsequent_worker_starts() {
        let now = Instant::now();
        let mut draft = final_text_job(1, 4, "en", "Draft", now);
        draft.clock = None;
        let mut queued = Queue::new(4);
        queued.push_final(final_text_job(1, 5, "en", "Final", now), |_| false);
        let mut recovery = TranslationRecovery::default();
        assert!(recovery.restart(TranslationError::CancelTimeout, draft, now));
        assert!(recovery.without_vulkan);
        let (final_job, started) = recovery.next(&mut queued, Some((1, now)), now).unwrap();
        assert_eq!(final_job.segment, 5);
        recovery.succeeded();
        assert!(recovery.restart(TranslationError::Worker, final_job, started));
        assert!(recovery.without_vulkan);
    }

    #[test]
    fn a_silent_decode_still_releases_a_japanese_final_on_deadline() {
        let now = Instant::now();
        let mut continuation = JapaneseContinuation::default();
        let mut language_route = LanguageRoute::default();
        let (output, _) = mpsc::channel();
        let mut last_detection = None;
        let mut ready = Vec::new();
        continuation.accept(
            final_text_job(1, 1, "ja", "準備が必要なので。", now),
            true,
            (now, now),
            now,
            |_| panic!("Wait for the possible continuation"),
        );
        for elapsed in [Duration::from_secs(3), Duration::from_secs(4)] {
            release_recognition_timers(
                &mut continuation,
                &mut language_route,
                (1, now + elapsed, false),
                &mut last_detection,
                &output,
                &mut |job| ready.push(job),
            );
            assert_eq!(ready.len(), usize::from(elapsed.as_secs() == 4));
        }
        assert_eq!(ready[0].data.value, "準備が必要なので。");
    }

    #[test]
    fn successful_capture_and_capture_failure_have_their_own_events() {
        let (sender, receiver) = mpsc::channel();
        let mut capture_ready = false;
        let generation = AtomicU64::new(0);
        for ready in [false, true, false, false] {
            report_capture_readiness(&mut capture_ready, ready, &generation, &sender);
        }
        sender.send(Output::Warning("")).ok().unwrap();
        assert_eq!(generation.load(Relaxed), 1);
        assert!(matches!(
            receiver.try_recv(),
            Ok(Output::CaptureReady(true))
        ));
        assert!(matches!(
            receiver.try_recv(),
            Ok(Output::CaptureReady(false))
        ));
        assert!(matches!(receiver.try_recv(), Ok(Output::Warning(""))));
        assert!(receiver.try_recv().is_err());
    }

    fn final_text_job(
        session: u64,
        segment: u64,
        language: &str,
        value: &str,
        now: Instant,
    ) -> Job<Text> {
        Job {
            session,
            segment,
            revision: segment,
            draft_deadline: None,
            clock: Some(SegmentClock::new(session, segment, 200, now, now)),
            data: Text {
                language: language.into(),
                value: value.into(),
                early: None,
            },
        }
    }

    #[test]
    fn an_evicted_early_final_is_restored_in_the_audio_final() {
        let now = Instant::now();
        let jobs = Mutex::new(Queue::new(1));
        let missed = Arc::new(AtomicBool::new(false));
        let mut early = final_text_job(1, 1, "en", "First sentence.", now);
        early.data.early = Some(EarlyText::Sentence(EarlyDelivery::new(Arc::clone(&missed))));
        let mut tail = final_text_job(1, 2, "en", "Next sentence.", now);
        tail.data.early = Some(EarlyText::Remainder {
            missed,
            full: "First sentence. Next sentence.".into(),
        });
        enqueue(&jobs, early);
        assert_eq!(enqueue(&jobs, tail), (1, true));
        let mut tail = jobs.lock().unwrap().pop().unwrap();
        tail.data.restore_early_prefix();
        assert_eq!(tail.data.value, "First sentence. Next sentence.");
    }

    #[test]
    fn a_waiting_final_bypasses_the_vulkan_draft_interval() {
        let now = Instant::now();
        let jobs = Mutex::new(Queue::new(4));
        let text_job = |segment, clock| Job {
            session: 1,
            segment,
            revision: 0,
            draft_deadline: None,
            clock,
            data: Text {
                language: "en".into(),
                value: "Subtitle".into(),
                early: None,
            },
        };
        enqueue(&jobs, text_job(2, None));
        let limiter = Some((1, now));
        assert!(next_translation(&mut jobs.lock().unwrap(), limiter, now).is_none());
        enqueue(
            &jobs,
            text_job(1, Some(SegmentClock::new(1, 1, 200, now, now))),
        );
        let next = next_translation(&mut jobs.lock().unwrap(), limiter, now).unwrap();
        assert!(next.clock.is_some());
        assert_eq!(next.segment, 1);
        let next = next_translation(
            &mut jobs.lock().unwrap(),
            limiter,
            now + VULKAN_DRAFT_INTERVAL,
        )
        .unwrap();
        assert_eq!(next.segment, 2);
    }

    #[test]
    fn vad_quiet_frames_skip_inference_but_remain_in_the_next_input() {
        let mut recent_audio = Vec::new();
        let mut vad_audio = Vec::new();
        let quiet = [0.00001; FRAME];
        let audible = core::frame_rms(&quiet) >= core::SILENT_RMS;
        let (_, input) = vad_input(&quiet, audible, false, &mut recent_audio, &mut vad_audio);
        assert!(input.is_none());

        let audible = [0.125; FRAME];
        let (gain, input) = vad_input(&audible, true, false, &mut recent_audio, &mut vad_audio);
        let input = input.unwrap();
        assert_eq!(gain, 2.0);
        assert_eq!(&input[..FRAME], &[0.00002; FRAME]);
        assert_eq!(&input[FRAME..], &[0.25; FRAME]);
    }

    #[test]
    fn quiet_speech_reaches_vad_with_bounded_gain() {
        let frame = [0.00008; FRAME];
        let mut recent_audio = Vec::new();
        let mut vad_audio = Vec::new();
        let audible = core::frame_rms(&frame) >= core::SILENT_RMS;
        let (gain, input) = vad_input(&frame, audible, false, &mut recent_audio, &mut vad_audio);

        let input = input.expect("low-level speech must reach the VAD");
        assert_eq!(gain, VAD_QUIET_MAX_GAIN);
        assert_eq!(input[FRAME - 1], frame[FRAME - 1] * VAD_QUIET_MAX_GAIN);
        assert_eq!(recent_audio, frame);
    }

    #[test]
    fn ordinary_audio_retains_the_existing_vad_gain() {
        let transition_gain = vad_gain(&[0.0028; FRAME], false);
        assert!(transition_gain > VAD_REGULAR_MAX_GAIN && transition_gain < VAD_QUIET_MAX_GAIN);
        assert_eq!(
            vad_gain(&[VAD_REGULAR_PEAK; FRAME], false),
            VAD_REGULAR_MAX_GAIN
        );
        assert_eq!(vad_gain(&[0.02; FRAME], false), 4.0);
        assert_eq!(vad_gain(&[0.125; FRAME], false), 2.0);
    }

    #[test]
    fn diagnostic_events_keep_kind_and_session_and_bound_text_by_character() {
        let text = "語".repeat(600);
        let trace = Trace {
            session: 4,
            data: TraceData::Recognition {
                segment: 7,
                phase: "final",
                state: "done",
                elapsed_ms: Some(123),
                language: Some("ja".into()),
                text: trace_text(&text),
            },
        };
        let value = serde_json::to_value(trace).unwrap();
        assert_eq!(value["kind"], "recognition");
        assert_eq!(value["session"], 4);
        assert_eq!(value["segment"], 7);
        assert_eq!(value["elapsedMs"], 123);
        assert_eq!(value["text"].as_str().unwrap().chars().count(), 512);
    }
    use wasapi::{DeviceEnumerator, Direction, SampleType, StreamMode, WaveFormat};

    #[test]
    fn draft_waits_for_pending_and_active_recognition_without_consuming_preview() {
        let asr_jobs = RecognitionQueue::new();
        let mut segmenter = Segmenter::default();
        let now = Instant::now();
        for _ in 0..9 {
            assert!(segmenter.push(&[0.05; FRAME], true, now).is_none());
        }
        enqueue(
            &asr_jobs.pending,
            Job {
                session: 1,
                segment: 1,
                revision: 0,
                draft_deadline: None,
                clock: Some(SegmentClock::new(1, 1, 500, now, now)),
                data: AudioJob {
                    segment: 1,
                    speech_ms: 500,
                    speech_start: now,
                    speech_end: now,
                    samples: Vec::new(),
                    overlap_samples: 0,
                    cut: core::Cut::Silence,
                },
            },
        );
        assert!(asr_jobs.preview(&mut segmenter).is_none());

        let (_, active) = asr_jobs.pop().unwrap();
        assert!(asr_jobs.preview(&mut segmenter).is_none());
        drop(active);
        assert_eq!(asr_jobs.preview(&mut segmenter).unwrap().speech_ms, 864);
    }

    #[test]
    fn a_sixteen_segment_backlog_keeps_every_final_live_in_order() {
        let jobs = Mutex::new(Queue::new(QUEUE_CAPACITY));
        let now = Instant::now();
        let old = now - Duration::from_secs(30);
        let session = AtomicU64::new(1);
        enqueue(
            &jobs,
            Job {
                session: 1,
                segment: 1,
                revision: 0,
                draft_deadline: Some(now + Duration::from_secs(1)),
                clock: None,
                data: (),
            },
        );
        for segment in 1..=16 {
            enqueue(
                &jobs,
                Job {
                    session: 1,
                    segment,
                    revision: 0,
                    draft_deadline: None,
                    clock: Some(SegmentClock::new(1, segment, 1000, old, old)),
                    data: (),
                },
            );
        }
        let mut jobs = jobs.into_inner().unwrap();
        for segment in 1..=16 {
            let job = jobs.pop().expect("final job was dropped");
            assert_eq!(job.segment, segment);
            assert!(job.clock.is_some() && job.live(&session));
            assert!(!job.live(&AtomicU64::new(2)));
        }
        assert!(jobs.pop().is_none());
    }

    fn play_fixture(path: &Path, device_id: Option<&str>) -> Result<(), String> {
        let wav = std::fs::read(path).map_err(|error| error.to_string())?;
        let mut chunks = wav.get(12..).ok_or("Invalid fixture header")?;
        let pcm = loop {
            let header = chunks.get(..8).ok_or("Missing fixture audio")?;
            let length = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
            if &header[..4] == b"data" {
                break chunks.get(8..8 + length).ok_or("Truncated fixture audio")?;
            }
            chunks = chunks
                .get(8 + length + length % 2..)
                .ok_or("Invalid fixture chunk")?;
        };
        let mut samples: Vec<f32> = pcm
            .chunks_exact(2)
            .map(|bytes| i16::from_le_bytes([bytes[0], bytes[1]]) as f32 / 32_768.0)
            .collect();
        // Keep the endpoint active long enough for the last speech segment to reach its VAD close.
        samples.resize(samples.len() + 32_000, 0.0);
        let result = (|| -> Result<(), wasapi::WasapiError> {
            wasapi::initialize_mta().ok()?;
            let enumerator = DeviceEnumerator::new()?;
            let device = match device_id {
                Some(id) => enumerator.get_device(id),
                None => enumerator.get_default_device(Direction::Render),
            }?;
            let mut client = device.get_iaudioclient()?;
            let (buffer_duration_hns, _) = client.get_device_period()?;
            let format = WaveFormat::new(32, 32, SampleType::Float, 16_000, 2, None);
            let mode = StreamMode::EventsShared {
                autoconvert: true,
                buffer_duration_hns,
            };
            client.initialize_client(&format, Direction::Render, mode, None)?;
            let event = client.set_get_eventhandle()?;
            let renderer = client.get_audiorenderclient()?;
            client.start_stream()?;
            let mut sent = 0;
            while sent < samples.len() {
                let size =
                    (client.get_available_space_in_frames()? as usize).min(samples.len() - sent);
                if size > 0 {
                    let bytes: Vec<_> = samples[sent..sent + size]
                        .iter()
                        .flat_map(|sample| [sample.to_le_bytes(); 2].concat())
                        .collect();
                    renderer.write_to_device(&bytes, None)?;
                    sent += size;
                }
                let _ = event.wait_for_event(100);
            }
            thread::sleep(Duration::from_millis(100));
            client.stop_stream()?;
            Ok(())
        })();
        wasapi::deinitialize();
        result.map_err(|error| error.to_string())
    }

    #[test]
    #[ignore = "plays a known WAV through a Windows playback device"]
    fn system_audio_reaches_chinese_subtitles() {
        let model_dir = std::env::var_os("AUTOTRANSLATE_SMOKE_MODELS").expect("model directory");
        let worker = std::env::var_os("AUTOTRANSLATE_SMOKE_WORKER").expect("worker executable");
        let fixture = std::env::var_os("AUTOTRANSLATE_SMOKE_WAV").expect("16 kHz mono WAV fixture");
        // Use a spare endpoint if another program is playing through the default output.
        let device = std::env::var("AUTOTRANSLATE_SMOKE_DEVICE")
            .ok()
            .map(|name| {
                let devices = crate::audio::devices().expect("list output devices");
                let mut matches = devices.into_iter().filter(|(_, label)| label == &name);
                let (id, _) = matches.next().expect("named output device");
                assert!(
                    matches.next().is_none(),
                    "named output device must be unique"
                );
                id
            });
        let expected_language =
            std::env::var("AUTOTRANSLATE_SMOKE_LANGUAGE").unwrap_or_else(|_| "en".into());
        let expected_text =
            std::env::var("AUTOTRANSLATE_SMOKE_TEXT").unwrap_or_else(|_| "国".into());
        let asr_model = std::env::var("AUTOTRANSLATE_SMOKE_MODEL")
            .ok()
            .map(|preset| {
                serde_json::from_value(serde_json::Value::String(preset)).expect("model preset")
            })
            .unwrap_or_default();
        let (acceleration, expected_backend, expected_warning) =
            match std::env::var("AUTOTRANSLATE_SMOKE_ACCELERATION").as_deref() {
                Ok("gpu-drafts") => (Acceleration::Gpu, Backend::Gpu, None),
                Ok("gpu") => (Acceleration::Auto, Backend::Gpu, None),
                // Launch this case with the Vulkan driver hidden from the test process.
                Ok("fallback") => (Acceleration::Gpu, Backend::Cpu, Some("gpu_fallback")),
                _ => (Acceleration::Cpu, Backend::Cpu, None),
            };
        let expected_draft_route = if matches!(expected_language.as_str(), "zh" | "yue") {
            TranslationRoute::Passthrough
        } else if expected_backend == Backend::Gpu && acceleration == Acceleration::Gpu {
            TranslationRoute::HyMtVulkan
        } else {
            TranslationRoute::Argos
        };
        let expected_final_route = match expected_draft_route {
            TranslationRoute::Argos => TranslationRoute::HyMt,
            route => route,
        };
        let stop = AtomicBool::new(false);
        let session = AtomicU64::new(1);
        let (sender, receiver) = mpsc::channel();
        let device = device.as_deref();
        thread::scope(|scope| {
            let pipeline = scope.spawn(|| {
                run(
                    Inputs {
                        model_dir: Path::new(&model_dir),
                        asr_model,
                        worker: Path::new(&worker),
                        device,
                        acceleration,
                        stop: &stop,
                        session: &session,
                    },
                    |event| {
                        let _ = sender.send(event);
                    },
                )
            });
            let verification = (|| -> Result<(), String> {
                match receiver.recv_timeout(Duration::from_secs(30)) {
                    Ok(Event::Running(backend, warning))
                        if (backend, warning) == (expected_backend, expected_warning) => {}
                    Ok(Event::Running(backend, warning)) => {
                        return Err(format!(
                            "Expected {expected_backend:?}, got {backend:?}: {warning:?}"
                        ));
                    }
                    _ => return Err("Models or translator did not initialize".into()),
                }
                let capture_deadline = Instant::now() + Duration::from_secs(5);
                loop {
                    match receiver
                        .recv_timeout(capture_deadline.saturating_duration_since(Instant::now()))
                    {
                        Ok(Event::CaptureReady(true)) => break,
                        Ok(_) => {}
                        Err(_) => return Err("Playback endpoint did not open".into()),
                    }
                }
                let played = scope.spawn(|| play_fixture(Path::new(&fixture), device));
                let deadline = Instant::now() + Duration::from_secs(60);
                let mut chinese = false;
                let mut detected = false;
                let mut streamed = false;
                let mut routed = false;
                let mut final_routed = false;
                while let Ok(event) =
                    receiver.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                {
                    match event {
                        Event::DetectedLanguage(Some(language))
                            if language == expected_language =>
                        {
                            detected = true
                        }
                        Event::Subtitle(subtitle, None) if subtitle.stage == "draft" => {
                            streamed |= !subtitle.text.trim().is_empty();
                        }
                        Event::Trace(Trace {
                            data:
                                TraceData::Translation {
                                    phase: "draft",
                                    state: "done",
                                    route,
                                    ..
                                },
                            ..
                        }) if route == expected_draft_route => {
                            routed = true;
                        }
                        Event::Trace(Trace {
                            data:
                                TraceData::Translation {
                                    phase: "final",
                                    state: "done",
                                    route,
                                    ..
                                },
                            ..
                        }) if route == expected_final_route => {
                            final_routed = true;
                        }
                        Event::Subtitle(subtitle, clock) if subtitle.stage == "final" => {
                            let timing = clock
                                .ok_or("Final subtitle is missing stage timings")?
                                .dispatched(Instant::now());
                            let fields =
                                serde_json::to_value(&timing).map_err(|error| error.to_string())?;
                            if fields["session"].as_u64() != Some(subtitle.session)
                                || fields["segment"].as_u64() != Some(subtitle.segment)
                                || fields["speechMs"].as_u64().unwrap_or(0) == 0
                                || fields["endToDispatchMs"].as_u64().unwrap_or(0) == 0
                            {
                                return Err("Invalid final subtitle timing fields".into());
                            }
                            eprintln!("Timing: {fields}");
                            eprintln!(
                                "Final subtitle: {} characters",
                                subtitle.text.chars().count()
                            );
                            chinese |= subtitle.text.contains(&expected_text);
                            if chinese && detected && streamed && routed && final_routed {
                                break;
                            }
                        }
                        Event::Subtitle(subtitle, _) if subtitle.stage != "clear" => {
                            return Err(format!("Unexpected subtitle stage: {}", subtitle.stage));
                        }
                        Event::Running(backend, warning) => {
                            if backend != expected_backend {
                                return Err("ASR changed to an unexpected backend".into());
                            }
                            if let Some(warning) = warning {
                                eprintln!("Pipeline status: {warning}");
                            }
                        }
                        _ => {}
                    }
                }
                played.join().unwrap()?;
                (chinese && detected && streamed && routed && final_routed)
                    .then_some(())
                    .ok_or_else(|| {
                        format!("Expected source language and draft and final subtitles on the selected routes (language={detected}, draft={streamed}, draft route={routed}, final route={final_routed}, expected text={chinese})")
                    })
            })();
            stop.store(true, Relaxed);
            pipeline.join().unwrap().expect("real pipeline");
            verification.unwrap();
        });
    }
}
