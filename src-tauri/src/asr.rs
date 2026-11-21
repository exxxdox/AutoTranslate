use serde::{Deserialize, Serialize};
use std::path::Path;
use whisper_rs::{
    FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperState,
};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AsrModel {
    #[default]
    Low,
    Medium,
    High,
}

impl AsrModel {
    pub fn filename(self) -> &'static str {
        match self {
            Self::Low => "ggml-base.bin",
            Self::Medium => "ggml-small.bin",
            Self::High => "ggml-large-v3-turbo-q5_0.bin",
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

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    Cpu,
    Gpu,
}

type Selection<T> = (T, Backend, Option<&'static str>);

fn select_engine<T>(
    mode: Acceleration,
    gpu_build: bool,
    mut initialize: impl FnMut(bool) -> Result<T, &'static str>,
) -> Result<Selection<T>, &'static str> {
    let warning = if mode == Acceleration::Cpu || !gpu_build {
        (mode == Acceleration::Gpu).then_some("gpu_unavailable")
    } else {
        match initialize(true) {
            Ok(engine) => return Ok((engine, Backend::Gpu, None)),
            Err("gpu_unavailable") => (mode == Acceleration::Gpu).then_some("gpu_unavailable"),
            Err(_) => Some("gpu_fallback"),
        }
    };
    Ok((initialize(false)?, Backend::Cpu, warning))
}

pub fn open(
    path: &Path,
    threads: usize,
    mode: Acceleration,
) -> Result<Selection<WhisperState>, &'static str> {
    select_engine(mode, cfg!(feature = "gpu-vulkan"), |gpu| {
        open_engine(path, threads, gpu)
    })
}

fn open_engine(path: &Path, threads: usize, gpu: bool) -> Result<WhisperState, &'static str> {
    let mut params = WhisperContextParameters::default();
    params.use_gpu(gpu);
    let context = WhisperContext::new_with_params(path, params).map_err(|_| "asr_failed")?;
    if !context.is_multilingual() {
        return Err("asr_failed");
    }
    #[cfg(feature = "gpu-vulkan")]
    if gpu {
        vulkan::prepare_probe();
    }
    let mut state = context.create_state().map_err(|_| "asr_failed")?;
    #[cfg(feature = "gpu-vulkan")]
    if gpu && !vulkan::initialized() {
        return Err("gpu_unavailable");
    }
    // Warm the short encoder context before the first automatic language pass.
    state
        .full(params_for("en", threads), &[0.0; 3200])
        .map_err(|_| "asr_failed")?;
    Ok(state)
}

pub fn params_for(language: &str, threads: usize) -> FullParams<'_, '_> {
    let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
    params.set_language(Some(language)); // detect_language is detection-only in whisper.cpp.
    params.set_n_threads(threads as i32);
    params.set_no_context(true);
    params.set_no_timestamps(true);
    // Leave room for padding a six-second segment without running a 30-second window.
    params.set_audio_ctx(320);
    params.set_print_progress(false);
    params.set_print_realtime(false);
    params.set_print_timestamps(false);
    params.set_print_special(false);
    params
}

#[cfg(feature = "gpu-vulkan")]
mod vulkan {
    use std::ffi::{CStr, c_char, c_int, c_void};
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

    static INITIALIZED: AtomicBool = AtomicBool::new(false);

    pub fn prepare_probe() {
        INITIALIZED.store(false, Relaxed);
        // whisper.cpp can silently return a CPU state even when GPU was requested.
        // Keep only the pinned library's initialization signal and discard native logs.
        unsafe { whisper_rs::set_log_callback(Some(observe_backend), std::ptr::null_mut()) };
    }

    pub fn initialized() -> bool {
        INITIALIZED.load(Relaxed)
    }

    extern "C" fn observe_backend(_: c_int, message: *const c_char, _: *mut c_void) {
        if message.is_null() {
            return;
        }
        // Callback messages are null-terminated and remain valid for this call.
        let bytes = unsafe { CStr::from_ptr(message) }.to_bytes();
        if bytes.starts_with(b"whisper_backend_init_gpu: using Vulkan") {
            INITIALIZED.store(true, Relaxed);
        } else if bytes.starts_with(b"whisper_backend_init_gpu: failed to initialize") {
            INITIALIZED.store(false, Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_mode_does_not_probe_gpu() {
        let (_, backend, warning) = select_engine(Acceleration::Cpu, true, |gpu| {
            assert!(!gpu);
            Ok(())
        })
        .unwrap();
        assert_eq!((backend, warning), (Backend::Cpu, None));
    }

    #[test]
    fn gpu_mode_reports_an_unavailable_backend_and_uses_cpu() {
        let (_, backend, warning) = select_engine(Acceleration::Gpu, false, |gpu| {
            assert!(!gpu);
            Ok(())
        })
        .unwrap();
        assert_eq!((backend, warning), (Backend::Cpu, Some("gpu_unavailable")));
    }

    #[test]
    fn auto_mode_falls_back_after_initialization_failure() {
        let mut attempted = Vec::new();
        let (_, backend, warning) = select_engine(Acceleration::Auto, true, |gpu| {
            attempted.push(gpu);
            if gpu { Err("asr_failed") } else { Ok(()) }
        })
        .unwrap();
        assert_eq!(attempted, [true, false]);
        assert_eq!((backend, warning), (Backend::Cpu, Some("gpu_fallback")));
    }

    #[test]
    fn auto_mode_selects_working_gpu() {
        let (_, backend, warning) = select_engine(Acceleration::Auto, true, |gpu| {
            assert!(gpu);
            Ok(())
        })
        .unwrap();
        assert_eq!((backend, warning), (Backend::Gpu, None));
    }
}
