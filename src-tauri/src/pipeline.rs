use crate::asr::{Acceleration, Asr, AsrModel, Backend, Recognition};
use crate::core::{self, AudioJob, Gate, Queue, Segmenter, SpeechGate, samples_to_ms};
use crate::smart_turn::SmartTurn;
use crate::timing::SegmentClock;
use crate::translation::{TranslationError, Translator};
use serde::Serialize;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{self, RecvTimeoutError, TrySendError};
use std::thread;
use std::time::{Duration, Instant};
use whisper_rs::{WhisperVadContext, WhisperVadContextParams};

const TICK: Duration = Duration::from_millis(25);
// Three complete Silero windows keep the gate's probabilities on the current audio frame.
const VAD_WINDOW: usize = 512;
const VAD_WINDOWS_PER_FRAME: usize = 3;
const FRAME: usize = VAD_WINDOWS_PER_FRAME * VAD_WINDOW;
const VAD_CONTEXT_FRAMES: usize = 4;
const VAD_THREADS: i32 = 1;
const QUEUE_CAPACITY: usize = 16;
// Smart Turn can block the audio loop for a few frames; keep enough capture packets buffered.
const PACKET_CAPACITY: usize = 64;
const TURN_THRESHOLD: f32 = 0.5;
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
        "keepProbability": core::KEEP_SPEECH,
        "silentRms": core::SILENT_RMS,
        "startFrames": core::START_FRAMES,
        "releaseFrames": core::RELEASE_FRAMES,
        "preRollMs": samples_to_ms(core::PRE_ROLL),
        "endSilenceMs": samples_to_ms(core::END_SILENCE),
        "japaneseEndSilenceMs": samples_to_ms(core::JAPANESE_END_SILENCE),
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
        route: &'static str,
    },
    Dispatch {
        segment: u64,
        phase: &'static str,
    },
}

fn trace_text(text: &str) -> Option<String> {
    let trimmed = text.trim();
    // shortcut: cap diagnostic previews at 512 characters, extend if the board needs transcripts.
    (!trimmed.is_empty()).then(|| trimmed.chars().take(512).collect())
}

struct Job<T> {
    session: u64,
    segment: u64,
    revision: u64,
    draft_deadline: Option<Instant>,
    clock: Option<SegmentClock>,
    data: T,
}

impl<T> Job<T> {
    fn with_data<U>(self, data: U) -> Job<U> {
        Job {
            session: self.session,
            segment: self.segment,
            revision: self.revision,
            draft_deadline: self.draft_deadline,
            clock: self.clock,
            data,
        }
    }

    fn live(&self, session: &AtomicU64) -> bool {
        self.session == session.load(Relaxed)
            && self
                .draft_deadline
                .is_none_or(|deadline| Instant::now() < deadline)
    }
}

struct Text {
    language: String,
    value: String,
}

#[derive(Default)]
struct JapaneseContinuation {
    pending: Option<JapaneseTail>,
}

struct JapaneseTail {
    job: Job<Text>,
    speech_end: Instant,
    deadline: Instant,
}

impl JapaneseContinuation {
    fn take_ready(&mut self, session: u64, now: Instant) -> Option<Job<Text>> {
        let pending = self.pending.as_ref()?;
        if pending.job.session != session {
            self.pending = None;
        } else if now >= pending.deadline {
            return self
                .pending
                .take()
                .and_then(|tail| finish_japanese(tail.job));
        }
        None
    }

    fn accept(
        &mut self,
        mut job: Job<Text>,
        forced: bool,
        (speech_start, speech_end): (Instant, Instant),
        now: Instant,
        mut send: impl FnMut(Job<Text>),
    ) {
        if let Some(expired) = self.take_ready(job.session, now) {
            send(expired);
        }
        let japanese = job.data.language == "ja";
        if let Some(pending) = &self.pending {
            // Use audio timestamps, since adjacent queued recognitions can arrive in a burst.
            if japanese
                && job.segment == pending.job.segment + 1
                && speech_start.saturating_duration_since(pending.speech_end)
                    <= Duration::from_millis(1500)
            {
                // An unfinished sentence keeps its row. A bare connector prefixes a new one.
                job.data.value = format!(
                    "{}、{}",
                    trim_japanese_punctuation(&pending.job.data.value),
                    job.data.value
                );
                if pending.job.clock.is_some() {
                    job.segment = pending.job.segment;
                }
                if let Some(clock) = job.clock.take() {
                    let previous = self.pending.take().and_then(|tail| tail.job.clock);
                    job.clock = Some(match previous {
                        Some(previous) => clock.joining(previous),
                        None => clock,
                    });
                }
                if let Some(job) = finish_japanese(job) {
                    send(job);
                }
                return;
            }
            if let Some(previous) = self
                .pending
                .take()
                .and_then(|tail| finish_japanese(tail.job))
            {
                send(previous);
            }
        }
        if !japanese {
            send(job);
            return;
        }
        // Hold clearly unfinished forced cuts and dangling conjunctions for one more window.
        let complete_end = japanese_subtitle_end(&job.data.value);
        let connective = complete_end < job.data.value.len();
        let incomplete = forced
            && ["ために", "ので", "にもかかわらず", "であれば"]
                .iter()
                .any(|suffix| trim_japanese_punctuation(&job.data.value).ends_with(suffix));
        if job.clock.is_some() && (connective || incomplete) {
            if connective && complete_end > 0 {
                let suffix = job.data.value.split_off(complete_end);
                let next = Job {
                    session: job.session,
                    segment: job.segment,
                    revision: 0,
                    draft_deadline: None,
                    clock: None,
                    data: Text {
                        language: "ja".into(),
                        value: suffix.trim_start().to_owned(),
                    },
                };
                // Release the complete prefix without waiting on a connector.
                send(job);
                job = next;
            }
            self.pending = Some(JapaneseTail {
                job,
                speech_end,
                deadline: now + Duration::from_secs(4),
            });
        } else if let Some(job) = finish_japanese(job) {
            send(job);
        }
    }
}

fn finish_japanese(mut job: Job<Text>) -> Option<Job<Text>> {
    job.data
        .value
        .truncate(japanese_subtitle_end(&job.data.value));
    (!job.data.value.is_empty()).then_some(job)
}

fn trim_japanese_punctuation(text: &str) -> &str {
    text.trim_end_matches(|c: char| c.is_whitespace() || "。！？、!?.,，".contains(c))
}

fn japanese_subtitle_end(text: &str) -> usize {
    let body = trim_japanese_punctuation(text);
    let start = body.rfind(['。', '！', '？', '!', '?']).map_or(0, |index| {
        index + body[index..].chars().next().unwrap().len_utf8()
    });
    // A bare conjunction at the end of a decode is not a subtitle on its own.
    if matches!(body[start..].trim(), "しかし" | "ただし" | "ところが") {
        text[..start].trim_end().len()
    } else {
        text.len()
    }
}

enum Output {
    Text(Job<String>),
    DetectedLanguage { session: u64, language: String },
    Warning(&'static str),
    CpuFallback,
    Restart,
    Failed(&'static str),
    Trace(Trace),
}

struct Packet {
    generation: u64,
    timestamp: Instant,
    samples: Vec<f32>,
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
    let asr_jobs = Mutex::new(Queue::<Job<AudioJob>>::new(QUEUE_CAPACITY));
    let translation_jobs = Mutex::new(Queue::<Job<Text>>::new(QUEUE_CAPACITY));
    let capture_generation = AtomicU64::new(0);
    let mut active_session = session.load(Relaxed);

    thread::scope(|scope| {
        let output = output_tx.clone();
        let generation = &capture_generation;
        scope.spawn(move || {
            let mut recovering = false;
            while !stop.load(Relaxed) {
                let result = crate::audio::capture(device, stop, |samples| {
                    let Some(samples) = samples else {
                        // Discontinuity must invalidate the queue even when it cannot accept a packet.
                        generation.fetch_add(1, Relaxed);
                        return;
                    };
                    if recovering {
                        let _ = output.send(Output::Warning(""));
                        recovering = false;
                    }
                    let packet = Packet {
                        generation: generation.load(Relaxed),
                        timestamp: Instant::now(),
                        samples,
                    };
                    if let Err(TrySendError::Full(_)) = packets_tx.try_send(packet) {
                        generation.fetch_add(1, Relaxed);
                    }
                });
                if result.is_err() && !stop.load(Relaxed) {
                    generation.fetch_add(1, Relaxed);
                    if !recovering {
                        let _ = output.send(Output::Warning("audio_unavailable"));
                    }
                    recovering = true;
                    thread::sleep(Duration::from_millis(400));
                }
            }
        });
        let output = output_tx.clone();
        let source = (worker, model_dir, asr_model, backend);
        let queues = (&asr_jobs, &translation_jobs);
        scope.spawn(move || recognize(engine, source, queues.0, queues.1, stop, session, output));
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
        let mut combined = Vec::new();
        let mut recent_audio = Vec::with_capacity(FRAME * (VAD_CONTEXT_FRAMES + 1));
        let mut vad_audio = Vec::with_capacity(FRAME * VAD_CONTEXT_FRAMES);
        let mut result = Ok(());
        while !stop.load(Relaxed) {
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
                        segmenter.set_language(Some(&language));
                        emit(Event::DetectedLanguage(Some(language)));
                    }
                    Output::Warning(code) => emit(Event::Running(
                        backend,
                        (!code.is_empty())
                            .then_some(code)
                            .or(acceleration_warning)
                            .or(turn_warning),
                    )),
                    Output::CpuFallback => {
                        backend = Backend::Cpu;
                        acceleration_warning = Some("gpu_fallback");
                        emit(Event::Running(backend, acceleration_warning));
                    }
                    Output::Restart => reset = true,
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
                            let asr_pending = asr_jobs.lock().unwrap().len();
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
                    Output::Text(_) | Output::Trace(_) | Output::DetectedLanguage { .. } => {}
                }
            }
            if result.is_err() {
                break;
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
                combined.clear();
                recent_audio.clear();
                visible_segment = 0;
                last_audio_trace = None;
                *asr_jobs.lock().unwrap() = Queue::new(QUEUE_CAPACITY);
                *translation_jobs.lock().unwrap() = Queue::new(QUEUE_CAPACITY);
                emit(Event::DetectedLanguage(None));
                emit(Event::Subtitle(Subtitle::clear(active_session, 0), None));
                emit(Event::Trace(Trace {
                    session: active_session,
                    data: TraceData::Reset,
                }));
            }
            let Some(packet) = packet.filter(|packet| packet.generation == generation) else {
                continue;
            };
            combined.extend_from_slice(&packet.samples);
            let mut frames = combined.chunks_exact(FRAME);
            for frame in frames.by_ref() {
                recent_audio.extend_from_slice(frame);
                // Silero needs recent context to avoid treating every short frame as a new recording.
                if recent_audio.len() > FRAME * VAD_CONTEXT_FRAMES {
                    recent_audio.drain(..FRAME);
                }
                let gain = vad_gain(&recent_audio);
                vad_audio.clear();
                vad_audio.extend(recent_audio.iter().map(|sample| sample * gain));
                if vad.detect_speech(&vad_audio).is_err() {
                    result = Err("asr_failed");
                    break;
                }
                let probabilities = vad.probabilities();
                let speech = speech_gate.update(frame, probabilities);
                let mut turn_failed = false;
                let mut turn_score = None;
                let final_audio = match smart_turn.as_mut() {
                    Some(turn) => segmenter.push_gated(frame, speech, packet.timestamp, |audio| {
                        match turn.probability(audio, stop) {
                            Ok(probability) => {
                                turn_score = Some(probability);
                                probability >= TURN_THRESHOLD
                            }
                            Err(_) => {
                                turn_failed = true;
                                true
                            }
                        }
                    }),
                    None => segmenter.push(frame, speech, packet.timestamp),
                };
                if turn_failed {
                    // A dead worker must not add a 500 ms stall to every pause.
                    smart_turn = None;
                    turn_warning = Some("smart_turn_unavailable");
                    let _ = loop_output.send(Output::Warning("smart_turn_unavailable"));
                }
                if let Some(probability) = turn_score {
                    emit(Event::Trace(Trace {
                        session: active_session,
                        data: TraceData::Turn {
                            segment: segmenter.segment_id(),
                            probability,
                            accepted: probability >= TURN_THRESHOLD,
                        },
                    }));
                }
                let now = Instant::now();
                if last_audio_trace.is_none_or(|last| now.duration_since(last) >= TRACE_INTERVAL) {
                    last_audio_trace = Some(now);
                    let rms = (frame.iter().map(|sample| sample * sample).sum::<f32>()
                        / frame.len() as f32)
                        .sqrt();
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
                if let Some(audio) = final_audio.or_else(|| segmenter.preview()) {
                    // Drafts have a freshness budget. Finals can wait for the bounded queue to drain.
                    let audio_ms = samples_to_ms(audio.samples.len());
                    let budget =
                        Duration::from_secs(6 + (audio.samples.len() / core::SAMPLE_RATE) as u64);
                    let (segment, speech_ms, cut) =
                        (audio.segment, audio.speech_ms, audio.cut.id());
                    let pending = enqueue(
                        &asr_jobs,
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

fn vad_gain(samples: &[f32]) -> f32 {
    // Lift quiet playback for VAD while preserving original PCM for recognition.
    let peak = samples
        .iter()
        .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
    0.25 / peak.clamp(0.0625, 0.25)
}

fn phase(finalized: bool) -> &'static str {
    if finalized { "final" } else { "draft" }
}

fn enqueue<T>(queue: &Mutex<Queue<Job<T>>>, job: Job<T>) -> usize {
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
    if finalized {
        let evicted = queue.push_final(job, |pending| pending.clock.is_none());
        if let Some(evicted) = evicted.filter(|pending| pending.clock.is_some()) {
            eprintln!(
                "[subtitle queue] Dropped final segment {} in session {}: queue full",
                evicted.segment, evicted.session
            );
        }
    } else {
        queue.push_if_space(job);
    }
    queue.len()
}

fn recognize(
    mut engine: Asr,
    (worker, models, model, mut backend): (&Path, &Path, AsrModel, Backend),
    jobs: &Mutex<Queue<Job<AudioJob>>>,
    translation: &Mutex<Queue<Job<Text>>>,
    stop: &AtomicBool,
    session: &AtomicU64,
    output: mpsc::Sender<Output>,
) {
    let mut revision = 0;
    let mut last_detection = None::<(u64, String)>;
    let mut last_draft = None::<(u64, u64, Text)>;
    let mut continuation = JapaneseContinuation::default();
    while !stop.load(Relaxed) {
        let mut send_text = |mut job: Job<Text>| {
            revision += 1;
            job.revision = revision;
            enqueue(translation, job);
        };
        if let Some(ready) = continuation.take_ready(session.load(Relaxed), Instant::now()) {
            send_text(ready);
        }
        let Some(mut job) = jobs.lock().unwrap().pop() else {
            thread::sleep(TICK);
            continue;
        };
        if !job.live(session) {
            continue;
        }
        let mut clock = job.clock.take();
        let is_final = clock.is_some();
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
        let mut publish = |result: Recognition, settled: bool| {
            if !job.live(session) {
                return;
            }
            let Some(language) = result.language else {
                return;
            };
            if !last_detection
                .as_ref()
                .is_some_and(|(generation, last)| *generation == job.session && *last == language)
            {
                last_detection = Some((job.session, language.clone()));
                let _ = output.send(Output::DetectedLanguage {
                    session: job.session,
                    language: language.clone(),
                });
            }
            if !SUPPORTED_LANGUAGES.contains(&language.as_str()) {
                if settled {
                    let _ = output.send(Output::Warning("unsupported_language"));
                }
                return;
            }
            let value = result.text.trim();
            if value.is_empty() {
                return;
            }
            let finalized = settled && is_final;
            if let Some((generation, segment, previous)) = &last_draft
                && *generation == job.session
                && *segment == job.segment
            {
                // A longer audio window starts decoding from the beginning. Keep the
                // old line until the new hypothesis catches up or the window finishes.
                if (!settled && value.chars().count() < previous.value.chars().count())
                    || (!finalized && language == previous.language && value == previous.value)
                {
                    return;
                }
            }
            let text = Text {
                language,
                value: value.to_owned(),
            };
            last_draft = Some((
                job.session,
                job.segment,
                Text {
                    language: text.language.clone(),
                    value: text.value.clone(),
                },
            ));
            let mut final_clock = if finalized { clock.take() } else { None };
            if let Some(clock) = &mut final_clock {
                clock.recognized(decode_start, Instant::now());
            }
            continuation.accept(
                Job {
                    session: job.session,
                    segment: job.segment,
                    revision: 0,
                    draft_deadline: (!finalized).then(|| {
                        job.draft_deadline
                            .unwrap_or(decode_start + Duration::from_secs(4))
                    }),
                    clock: final_clock,
                    data: text,
                },
                job.data.cut.forced(),
                (job.data.speech_start, job.data.speech_end),
                Instant::now(),
                &mut send_text,
            );
        };
        let mut result = engine.decode(&job.data.samples, stop, |draft| publish(draft, false));
        if result.is_err() && backend == Backend::Gpu && !stop.load(Relaxed) {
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
                publish(result, true);
            }
            Err(error) if !stop.load(Relaxed) => {
                report("error", elapsed, None, None);
                let _ = output.send(Output::Failed(error));
                break;
            }
            Err(_) => break,
        }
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
    let mut restarted = false;
    while !stop.load(Relaxed) {
        let job = jobs.lock().unwrap().pop();
        let Some(mut job) = job else {
            thread::sleep(TICK);
            continue;
        };
        if !job.live(session) {
            continue;
        }
        let translation_start = Instant::now();
        let finalized = job.clock.is_some();
        let route = match (job.data.language.as_str(), finalized) {
            ("zh" | "yue", _) => "passthrough",
            (_, true) => "hyMt",
            _ => "argos",
        };
        let report = |state, elapsed_ms, text| {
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
        report("working", None, None);
        let translated = translator.translate(&job.data.language, &job.data.value, finalized, stop);
        if job.session == session.load(Relaxed) && !stop.load(Relaxed) {
            let elapsed = Some(translation_start.elapsed().as_millis() as u64);
            match &translated {
                Ok(text) => {
                    let text = trace_text(text);
                    report(if text.is_some() { "done" } else { "empty" }, elapsed, text);
                }
                Err(_) => report("error", elapsed, None),
            }
        }
        if let Some(clock) = &mut job.clock {
            clock.translated(translation_start, Instant::now());
        }
        match translated {
            Ok(text) if !text.trim().is_empty() && job.live(session) => {
                let _ = output.send(Output::Warning(""));
                let _ = output.send(Output::Text(job.with_data(text)));
                restarted = false;
            }
            Ok(_) => {}
            Err(TranslationError::Worker) if !restarted && !stop.load(Relaxed) => {
                let _ = output.send(Output::Restart);
                drop(translator);
                match Translator::start(worker, model_dir, acceleration, stop) {
                    Ok(replacement) => {
                        translator = replacement;
                        restarted = true;
                    }
                    Err(error) => {
                        let _ = output.send(Output::Failed(translation_status(error)));
                        break;
                    }
                }
            }
            Err(TranslationError::Worker) => {
                let _ = output.send(Output::Failed("translator_unavailable"));
                break;
            }
            Err(error) => {
                let _ = output.send(Output::Warning(translation_status(error)));
            }
        }
    }
}

fn translation_status(error: TranslationError) -> &'static str {
    match error {
        TranslationError::Worker => "translator_unavailable",
        TranslationError::Unsupported => "unsupported_language",
        TranslationError::Models => "model_missing",
        TranslationError::Request => "translation_failed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn recognized_job(
        session: u64,
        segment: u64,
        language: &str,
        value: &str,
        final_result: bool,
        now: Instant,
    ) -> Job<Text> {
        Job {
            session,
            segment,
            revision: 0,
            draft_deadline: (!final_result).then_some(now + Duration::from_secs(1)),
            clock: final_result.then(|| SegmentClock::new(session, segment, 800, now, now)),
            data: Text {
                language: language.into(),
                value: value.into(),
            },
        }
    }

    #[test]
    fn japanese_forced_break_joins_the_next_draft_and_final_on_the_original_row() {
        let now = Instant::now();
        let mut continuation = JapaneseContinuation::default();
        let mut jobs = Vec::new();
        continuation.accept(
            recognized_job(1, 4, "ja", "守り抜くがために。", true, now),
            true,
            (now, now),
            now,
            |job| jobs.push(job),
        );
        assert!(jobs.is_empty());
        continuation.accept(
            recognized_job(1, 5, "ja", "数百年も。", false, now),
            false,
            (now, now),
            now,
            |job| jobs.push(job),
        );
        continuation.accept(
            recognized_job(1, 5, "ja", "数百年も続いた。", true, now),
            false,
            (now, now),
            now,
            |job| jobs.push(job),
        );
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[0].data.value, "守り抜くがために、数百年も。");
        assert_eq!(jobs[1].data.value, "守り抜くがために、数百年も続いた。");
        assert!(jobs.iter().all(|job| job.segment == 4));
        assert!(jobs[0].clock.is_none());
        assert!(jobs[1].clock.is_some());
    }

    #[test]
    fn japanese_continuation_expires_or_flushes_on_a_different_language() {
        let now = Instant::now();
        let mut continuation = JapaneseContinuation::default();
        let mut jobs = Vec::new();
        let previous = || recognized_job(1, 4, "ja", "守るために。", true, now);
        continuation.accept(previous(), true, (now, now), now, |job| jobs.push(job));
        assert!(continuation.take_ready(1, now).is_none());
        let expired = continuation
            .take_ready(1, now + Duration::from_secs(5))
            .unwrap();
        assert_eq!(expired.data.value, "守るために。");

        continuation.accept(previous(), true, (now, now), now, |job| jobs.push(job));
        continuation.accept(
            recognized_job(1, 5, "en", "Hello.", true, now),
            false,
            (now, now),
            now,
            |job| jobs.push(job),
        );
        assert_eq!(
            jobs.iter().map(|job| job.segment).collect::<Vec<_>>(),
            [4, 5]
        );
        assert_eq!(jobs[1].data.value, "Hello.");

        continuation.accept(previous(), true, (now, now), now, |_| {
            panic!("unexpected early final")
        });
        assert!(
            continuation
                .take_ready(2, now + Duration::from_secs(5))
                .is_none()
        );
    }

    #[test]
    fn japanese_trailing_connector_does_not_become_a_final_subtitle() {
        let now = Instant::now();
        let mut continuation = JapaneseContinuation::default();
        let mut jobs = Vec::new();
        continuation.accept(
            recognized_job(1, 4, "ja", "渡すわけにはまいらん。しかし。", true, now),
            false,
            (now, now),
            now,
            |job| jobs.push(job),
        );
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].data.value, "渡すわけにはまいらん。");
        assert!(
            continuation
                .take_ready(1, now + Duration::from_secs(5))
                .is_none()
        );
    }

    #[test]
    fn japanese_connector_after_a_complete_sentence_prefixes_the_next_row() {
        let now = Instant::now();
        let mut continuation = JapaneseContinuation::default();
        let mut jobs = Vec::new();
        continuation.accept(
            recognized_job(1, 4, "ja", "渡せない。しかし。", true, now),
            false,
            (now, now),
            now,
            |job| jobs.push(job),
        );
        continuation.accept(
            recognized_job(1, 5, "ja", "考えている。", true, now),
            false,
            (now, now),
            now,
            |job| jobs.push(job),
        );
        assert_eq!(
            jobs.iter().map(|job| job.segment).collect::<Vec<_>>(),
            [4, 5]
        );
        assert_eq!(jobs[0].data.value, "渡せない。");
        assert_eq!(jobs[1].data.value, "しかし、考えている。");
    }

    #[test]
    fn japanese_connector_keeps_its_words_only_with_nearby_speech() {
        let now = Instant::now();
        for (gap, expected) in [(500, vec!["しかし、続いた。"]), (2500, vec!["続いた。"])]
        {
            let mut continuation = JapaneseContinuation::default();
            let mut jobs = Vec::new();
            continuation.accept(
                recognized_job(1, 4, "ja", "しかし。", true, now),
                false,
                (now, now),
                now,
                |job| jobs.push(job),
            );
            let speech_start = now + Duration::from_millis(gap);
            continuation.accept(
                recognized_job(1, 5, "ja", "続いた。", true, speech_start),
                false,
                (speech_start, speech_start),
                now,
                |job| jobs.push(job),
            );
            assert_eq!(
                jobs.iter()
                    .map(|job| job.data.value.as_str())
                    .collect::<Vec<_>>(),
                expected
            );
        }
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

    fn play_fixture(path: &Path) -> Result<(), String> {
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
            let device = enumerator.get_default_device(Direction::Render)?;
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
    #[ignore = "plays a known WAV through the default Windows playback device"]
    fn system_audio_reaches_chinese_subtitles() {
        let model_dir = std::env::var_os("AUTOTRANSLATE_SMOKE_MODELS").expect("model directory");
        let worker = std::env::var_os("AUTOTRANSLATE_SMOKE_WORKER").expect("worker executable");
        let fixture = std::env::var_os("AUTOTRANSLATE_SMOKE_WAV").expect("16 kHz mono WAV fixture");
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
                Ok("gpu") => (Acceleration::Auto, Backend::Gpu, None),
                // Launch this case with the Vulkan driver hidden from the test process.
                Ok("fallback") => (Acceleration::Gpu, Backend::Cpu, Some("gpu_fallback")),
                _ => (Acceleration::Cpu, Backend::Cpu, None),
            };
        let stop = AtomicBool::new(false);
        let session = AtomicU64::new(1);
        let (sender, receiver) = mpsc::channel();
        thread::scope(|scope| {
            let pipeline = scope.spawn(|| {
                run(
                    Inputs {
                        model_dir: Path::new(&model_dir),
                        asr_model,
                        worker: Path::new(&worker),
                        device: None,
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
                thread::sleep(Duration::from_millis(500));
                let played = scope.spawn(|| play_fixture(Path::new(&fixture)));
                let deadline = Instant::now() + Duration::from_secs(60);
                let mut chinese = false;
                let mut detected = false;
                let mut streamed = false;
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
                            if subtitle.text.contains(&expected_text) {
                                chinese = true;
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
                (chinese && detected && streamed)
                    .then_some(())
                    .ok_or_else(|| {
                        "Expected the source language plus draft and final Chinese subtitles".into()
                    })
            })();
            stop.store(true, Relaxed);
            pipeline.join().unwrap().expect("real pipeline");
            verification.unwrap();
        });
    }
}
