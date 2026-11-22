use crate::asr::{Acceleration, Asr, AsrModel, Backend, Recognition};
use crate::core::{AudioJob, Gate, Queue, Segmenter, SpeechGate};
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
const FRAME: usize = 3 * 512;
const QUEUE_CAPACITY: usize = 16;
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

enum Output {
    Text(Job<String>),
    DetectedLanguage { session: u64, language: String },
    Warning(&'static str),
    CpuFallback,
    Restart,
    Failed(&'static str),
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
    let vad_bytes = vad_path.to_str().ok_or("model_missing")?;
    if !vad_path.is_file() {
        return Err("model_missing");
    }
    let (engine, mut backend, mut acceleration_warning) =
        Asr::start(worker, model_dir, asr_model, acceleration, stop)?;
    let mut vad_params = WhisperVadContextParams::default();
    vad_params.set_n_threads(1);
    let mut vad = WhisperVadContext::new(vad_bytes, vad_params).map_err(|_| "asr_failed")?;
    let translator =
        Translator::start(worker, model_dir, acceleration, stop).map_err(translation_status)?;

    let (packets_tx, packets_rx) = mpsc::sync_channel::<Packet>(32);
    let (output_tx, output_rx) = mpsc::channel::<Output>();
    let asr_jobs = Mutex::new(Queue::<Job<Vec<f32>>>::new(QUEUE_CAPACITY));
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
        emit(Event::Running(backend, acceleration_warning));

        let mut gate = Gate::new(active_session);
        let mut segmenter = Segmenter::default();
        let mut speech_gate = SpeechGate::default();
        let mut generation = 0;
        let mut visible_segment = 0;
        let mut combined = Vec::new();
        let mut recent_audio = Vec::with_capacity(FRAME * 5);
        let mut vad_audio = Vec::with_capacity(FRAME * 4);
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
                        emit(Event::DetectedLanguage(Some(language)));
                    }
                    Output::Warning(code) => emit(Event::Running(
                        backend,
                        (!code.is_empty()).then_some(code).or(acceleration_warning),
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
                    Output::Text(_) | Output::DetectedLanguage { .. } => {}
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
                *asr_jobs.lock().unwrap() = Queue::new(QUEUE_CAPACITY);
                *translation_jobs.lock().unwrap() = Queue::new(QUEUE_CAPACITY);
                emit(Event::DetectedLanguage(None));
                emit(Event::Subtitle(Subtitle::clear(active_session, 0), None));
            }
            let Some(packet) = packet.filter(|packet| packet.generation == generation) else {
                continue;
            };
            combined.extend_from_slice(&packet.samples);
            let mut frames = combined.chunks_exact(FRAME);
            for frame in frames.by_ref() {
                recent_audio.extend_from_slice(frame);
                // Silero needs recent context to avoid treating every short frame as a new recording.
                if recent_audio.len() > FRAME * 4 {
                    recent_audio.drain(..FRAME);
                }
                let gain = vad_gain(&recent_audio);
                vad_audio.clear();
                vad_audio.extend(recent_audio.iter().map(|sample| sample * gain));
                if vad.detect_speech(&vad_audio).is_err() {
                    result = Err("asr_failed");
                    break;
                }
                let speech = speech_gate.update(frame, vad.probabilities());
                let final_audio = segmenter.push(frame, speech, packet.timestamp);
                let is_final = final_audio.is_some();
                if let Some(AudioJob {
                    segment,
                    speech_ms,
                    speech_end,
                    samples,
                }) = final_audio.or_else(|| segmenter.preview())
                {
                    // Drafts have a freshness budget. Finals can wait for the bounded queue to drain.
                    let budget = Duration::from_secs(6 + (samples.len() / 16_000) as u64);
                    enqueue(
                        &asr_jobs,
                        Job {
                            session: active_session,
                            segment,
                            revision: 0,
                            draft_deadline: (!is_final).then_some(packet.timestamp + budget),
                            clock: is_final.then(|| {
                                SegmentClock::new(
                                    active_session,
                                    segment,
                                    speech_ms,
                                    speech_end,
                                    Instant::now(),
                                )
                            }),
                            data: samples,
                        },
                    );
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

fn enqueue<T>(queue: &Mutex<Queue<Job<T>>>, job: Job<T>) {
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
}

fn recognize(
    mut engine: Asr,
    (worker, models, model, mut backend): (&Path, &Path, AsrModel, Backend),
    jobs: &Mutex<Queue<Job<Vec<f32>>>>,
    translation: &Mutex<Queue<Job<Text>>>,
    stop: &AtomicBool,
    session: &AtomicU64,
    output: mpsc::Sender<Output>,
) {
    let mut revision = 0;
    let mut last_detection = None::<(u64, String)>;
    let mut last_draft = None::<(u64, u64, Text)>;
    while !stop.load(Relaxed) {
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
            revision += 1;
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
            enqueue(
                translation,
                Job {
                    session: job.session,
                    segment: job.segment,
                    revision,
                    draft_deadline: (!finalized).then(|| {
                        job.draft_deadline
                            .unwrap_or(decode_start + Duration::from_secs(4))
                    }),
                    clock: final_clock,
                    data: text,
                },
            );
        };
        let mut result = engine.decode(&job.data, stop, |draft| publish(draft, false));
        if result.is_err() && backend == Backend::Gpu && !stop.load(Relaxed) {
            // Release GPU resources before attempting to restart on CPU.
            drop(engine);
            match Asr::start(worker, models, model, Acceleration::Cpu, stop) {
                Ok((replacement, _, _)) => {
                    engine = replacement;
                    backend = Backend::Cpu;
                    let _ = output.send(Output::CpuFallback);
                    if !job.live(session) {
                        continue;
                    }
                    result = engine.decode(&job.data, stop, |draft| publish(draft, false));
                }
                Err(error) => {
                    let _ = output.send(Output::Failed(error));
                    break;
                }
            }
        }
        match result {
            Ok(result) => publish(result, true),
            Err(error) if !stop.load(Relaxed) => {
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
        let translated = translator.translate(
            &job.data.language,
            &job.data.value,
            job.clock.is_some(),
            stop,
        );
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
    use wasapi::{DeviceEnumerator, Direction, SampleType, StreamMode, WaveFormat};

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
        samples.resize(samples.len() + 16_000, 0.0);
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
        let fixture = std::env::var_os("AUTOTRANSLATE_SMOKE_WAV").expect("JFK WAV fixture");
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
                let deadline = Instant::now() + Duration::from_secs(25);
                let mut chinese = false;
                let mut detected_english = false;
                let mut streamed = false;
                while let Ok(event) =
                    receiver.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                {
                    match event {
                        Event::DetectedLanguage(Some(language)) if language == "en" => {
                            detected_english = true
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
                            if subtitle.text.contains('国') {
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
                (chinese && detected_english && streamed)
                    .then_some(())
                    .ok_or_else(|| {
                        "Expected detected English plus draft and final Chinese subtitles".into()
                    })
            })();
            stop.store(true, Relaxed);
            pipeline.join().unwrap().expect("real pipeline");
            verification.unwrap();
        });
    }
}
