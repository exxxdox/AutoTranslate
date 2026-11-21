use crate::asr::{self, Acceleration, Backend};
use crate::core::{AudioJob, Gate, Phase, Queue, Segmenter, stable_prefix};
use crate::translation::{TranslationError, Translator};
use serde::Serialize;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{self, RecvTimeoutError, TrySendError};
use std::thread;
use std::time::{Duration, Instant};
use whisper_rs::{WhisperState, WhisperVadContext, WhisperVadContextParams};

const TICK: Duration = Duration::from_millis(25);
const FRAME: usize = 1600;
const ASR_MODEL: &str = "ggml-base.bin";
const VAD_MODEL: &str = "ggml-silero-v6.2.0.bin";

#[derive(Clone, Serialize)]
pub struct Subtitle {
    pub text: String,
    pub stage: &'static str,
    pub session: u64,
    pub segment: u64,
}

impl Subtitle {
    pub fn clear(session: u64, segment: u64) -> Self {
        Self {
            text: String::new(),
            stage: "clear",
            session,
            segment,
        }
    }
}

pub enum Event {
    Subtitle(Subtitle),
    Running(Backend, Option<&'static str>),
}

struct Job<T> {
    session: u64,
    segment: u64,
    phase: Phase,
    deadline: Instant,
    data: T,
}

impl<T> Job<T> {
    fn with_data<U>(&self, data: U) -> Job<U> {
        Job {
            session: self.session,
            segment: self.segment,
            phase: self.phase,
            deadline: self.deadline,
            data,
        }
    }

    fn live(&self, session: &AtomicU64) -> bool {
        self.session == session.load(Relaxed) && Instant::now() < self.deadline
    }
}

#[derive(Clone)]
struct Text {
    language: &'static str,
    value: String,
}

enum Output {
    Text(Job<String>),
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
        worker,
        device,
        acceleration,
        stop,
        session,
    } = inputs;
    let asr_path = model_dir.join(ASR_MODEL);
    let vad_path = model_dir.join(VAD_MODEL);
    let vad_bytes = vad_path.to_str().ok_or("model_missing")?;
    if !asr_path.is_file() || !vad_path.is_file() {
        return Err("model_missing");
    }
    let threads = asr_threads();
    let (mut engine, mut backend, mut acceleration_warning) =
        asr::open(&asr_path, threads, acceleration)?;
    let mut vad_params = WhisperVadContextParams::default();
    vad_params.set_n_threads(1);
    let mut vad = WhisperVadContext::new(vad_bytes, vad_params).map_err(|_| "asr_failed")?;
    let translator = Translator::start(worker, model_dir, stop).map_err(translation_status)?;

    let (packets_tx, packets_rx) = mpsc::sync_channel::<Packet>(32);
    let (output_tx, output_rx) = mpsc::channel::<Output>();
    let asr_jobs = Mutex::new(Queue::<Job<Vec<f32>>>::new(4));
    let translation_jobs = Mutex::new(Queue::<Job<Text>>::new(4));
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
        let source = (asr_path.as_path(), backend);
        let queues = (&asr_jobs, &translation_jobs);
        scope.spawn(move || {
            recognize(
                &mut engine,
                source,
                queues.0,
                queues.1,
                stop,
                session,
                output,
            )
        });
        scope.spawn(|| {
            translate(
                translator,
                worker,
                model_dir,
                &translation_jobs,
                stop,
                session,
                output_tx,
            )
        });
        emit(Event::Running(backend, acceleration_warning));

        let mut gate = Gate::new(active_session);
        let mut segmenter = Segmenter::default();
        let mut generation = 0;
        let mut visible_segment = 0;
        let mut combined = Vec::new();
        let mut recent_audio = Vec::<f32>::new();
        let mut result = Ok(());
        while !stop.load(Relaxed) {
            let mut reset = generation != capture_generation.load(Relaxed);
            while let Ok(output) = output_rx.try_recv() {
                match output {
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
                        let hold = if job.phase == Phase::Preview { 3 } else { 4 };
                        let expiry = job.deadline.min(now + Duration::from_secs(hold));
                        if gate.accept(job.session, job.segment, job.phase, now, expiry) {
                            visible_segment = job.segment;
                            let stage = if job.phase == Phase::Preview {
                                "preview"
                            } else {
                                "final"
                            };
                            emit(Event::Subtitle(Subtitle {
                                text: job.data,
                                stage,
                                session: active_session,
                                segment: visible_segment,
                            }));
                        }
                    }
                    Output::Text(_) => {}
                }
            }
            if result.is_err() {
                break;
            }
            if gate.expire(Instant::now()) {
                emit(Event::Subtitle(Subtitle::clear(
                    active_session,
                    visible_segment,
                )));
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
                combined.clear();
                recent_audio.clear();
                visible_segment = 0;
                *asr_jobs.lock().unwrap() = Queue::new(4);
                *translation_jobs.lock().unwrap() = Queue::new(4);
                emit(Event::Subtitle(Subtitle::clear(active_session, 0)));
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
                if vad.detect_speech(&recent_audio).is_err() {
                    result = Err("asr_failed");
                    break;
                }
                let speech = vad
                    .probabilities()
                    .iter()
                    .rev()
                    .take(3)
                    .any(|value| *value >= 0.5);
                if let Some(AudioJob {
                    segment,
                    phase,
                    samples,
                }) = segmenter.push(frame, speech)
                {
                    let budget = if phase == Phase::Preview { 4 } else { 6 };
                    asr_jobs.lock().unwrap().push(
                        segment,
                        phase,
                        Job {
                            session: active_session,
                            segment,
                            phase,
                            deadline: packet.timestamp + Duration::from_secs(budget),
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

fn recognize(
    state: &mut WhisperState,
    (asr_path, mut backend): (&Path, Backend),
    jobs: &Mutex<Queue<Job<Vec<f32>>>>,
    translation: &Mutex<Queue<Job<Text>>>,
    stop: &AtomicBool,
    session: &AtomicU64,
    output: mpsc::Sender<Output>,
) {
    let threads = asr_threads();
    let mut previous: Option<(u64, u64, Text, bool)> = None;
    while !stop.load(Relaxed) {
        let job = jobs.lock().unwrap().pop();
        let Some(job) = job else {
            thread::sleep(TICK);
            continue;
        };
        if !job.live(session) {
            continue;
        }
        if previous.as_ref().is_some_and(|(epoch, id, _, sent)| {
            *epoch == job.session && *id == job.segment && *sent && job.phase == Phase::Preview
        }) {
            continue;
        }
        #[cfg(test)]
        let decode_start = Instant::now();
        let mut decoded = state.full(asr::params_for("auto", threads), &job.data);
        if decoded.is_err() && backend == Backend::Gpu && !stop.load(Relaxed) {
            match asr::open(asr_path, threads, Acceleration::Cpu) {
                Ok((cpu, _, _)) => {
                    *state = cpu;
                    backend = Backend::Cpu;
                    previous = None;
                    let _ = output.send(Output::CpuFallback);
                    if job.live(session) {
                        decoded = state.full(asr::params_for("auto", threads), &job.data);
                    }
                }
                Err(code) => {
                    let _ = output.send(Output::Failed(code));
                    break;
                }
            }
        }
        if decoded.is_err() {
            let _ = output.send(Output::Warning("asr_failed"));
            continue;
        }
        let language = whisper_rs::get_lang_str(state.full_lang_id_from_state()).unwrap_or("");
        #[cfg(test)]
        eprintln!(
            "ASR: {:?}, {}ms audio, {}ms compute, {language}, {} segments",
            job.phase,
            job.data.len() / 16,
            decode_start.elapsed().as_millis(),
            state.full_n_segments()
        );
        if !matches!(language, "zh" | "en" | "ja" | "ko") {
            if job.phase == Phase::Final {
                let _ = output.send(Output::Warning("unsupported_language"));
            }
            continue;
        }
        let value = state
            .as_iter()
            .filter_map(|segment| segment.to_str_lossy().ok())
            .map(|segment| segment.trim().to_owned())
            .collect::<Vec<_>>()
            .join(" ");
        if value.is_empty() || !job.live(session) {
            continue;
        }
        let text = Text { language, value };
        let ready = if job.phase == Phase::Final {
            previous = None;
            Some(text)
        } else {
            let preview = previous.as_ref().and_then(|(epoch, id, prior, _)| {
                if *epoch != job.session || *id != job.segment || prior.language != text.language {
                    return None;
                }
                let prefix = stable_prefix(&prior.value, &text.value);
                (prefix.chars().count() >= 5).then(|| Text {
                    language,
                    value: prefix.to_owned(),
                })
            });
            previous = Some((job.session, job.segment, text, preview.is_some()));
            preview
        };
        if let Some(text) = ready {
            translation
                .lock()
                .unwrap()
                .push(job.segment, job.phase, job.with_data(text));
        }
    }
}

fn asr_threads() -> usize {
    thread::available_parallelism().map_or(2, |available| available.get().clamp(1, 4))
}

fn translate(
    mut translator: Translator,
    worker: &Path,
    model_dir: &Path,
    jobs: &Mutex<Queue<Job<Text>>>,
    stop: &AtomicBool,
    session: &AtomicU64,
    output: mpsc::Sender<Output>,
) {
    let mut restarted = false;
    while !stop.load(Relaxed) {
        let job = jobs.lock().unwrap().pop();
        let Some(job) = job else {
            thread::sleep(TICK);
            continue;
        };
        if !job.live(session) {
            continue;
        }
        match translator.translate(job.data.language, &job.data.value, stop) {
            Ok(text) if !text.trim().is_empty() && job.live(session) => {
                let _ = output.send(Output::Warning(""));
                let _ = output.send(Output::Text(job.with_data(text)));
                restarted = false;
            }
            Ok(_) => {}
            Err(TranslationError::Worker) if !restarted && !stop.load(Relaxed) => {
                let _ = output.send(Output::Restart);
                drop(translator);
                match Translator::start(worker, model_dir, stop) {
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
        let require_gpu = std::env::var("AUTOTRANSLATE_SMOKE_ACCELERATION").as_deref() == Ok("gpu");
        let acceleration = if require_gpu {
            Acceleration::Gpu
        } else {
            Acceleration::Cpu
        };
        let expected_backend = if require_gpu {
            Backend::Gpu
        } else {
            Backend::Cpu
        };
        let stop = AtomicBool::new(false);
        let session = AtomicU64::new(1);
        let (sender, receiver) = mpsc::channel();
        thread::scope(|scope| {
            let pipeline = scope.spawn(|| {
                run(
                    Inputs {
                        model_dir: Path::new(&model_dir),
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
                    Ok(Event::Running(backend, None)) if backend == expected_backend => {}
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
                while let Ok(event) =
                    receiver.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                {
                    match event {
                        Event::Subtitle(subtitle) if subtitle.stage == "final" => {
                            eprintln!(
                                "Final subtitle: {} characters",
                                subtitle.text.chars().count()
                            );
                            if subtitle.text.contains('国') {
                                chinese = true;
                                break;
                            }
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
                chinese
                    .then_some(())
                    .ok_or_else(|| "No matching final Chinese subtitle from the known audio".into())
            })();
            stop.store(true, Relaxed);
            pipeline.join().unwrap().expect("real pipeline");
            verification.unwrap();
        });
    }
}
