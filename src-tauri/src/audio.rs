use crate::core::SAMPLE_RATE;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use wasapi::{Device, DeviceEnumerator, Direction, SampleType, StreamMode, WaveFormat};

const SPEAKER_FRONT_CENTER: u32 = 0x4;
const IDLE_PAUSE: Duration = Duration::from_millis(600);
const ENDPOINT_CHECK: Duration = Duration::from_millis(500);

pub enum CaptureEvent {
    Samples(Vec<f32>),
    Idle(Duration),
    Discontinuity,
}

struct ComApartment;

impl ComApartment {
    fn open() -> Result<Self, String> {
        wasapi::initialize_mta()
            .ok()
            .map_err(|error| error.to_string())?;
        Ok(Self)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        wasapi::deinitialize();
    }
}

pub fn devices() -> Result<Vec<(String, String)>, String> {
    // WebView2's UI thread owns an STA. Enumerate in a separate MTA.
    thread::Builder::new()
        .name("output-devices".into())
        .spawn(|| {
            let _apartment = ComApartment::open()?;
            let enumerator = DeviceEnumerator::new().map_err(|error| error.to_string())?;
            let devices = enumerator
                .get_device_collection(Direction::Render)
                .map_err(|error| error.to_string())?;
            let count = devices
                .get_nbr_devices()
                .map_err(|error| error.to_string())?;
            (0..count)
                .map(|index| {
                    let device = devices.get_device_at_index(index)?;
                    Ok((device.get_id()?, device.get_friendlyname()?))
                })
                .collect::<Result<Vec<_>, wasapi::WasapiError>>()
                .map_err(|error| error.to_string())
        })
        .map_err(|error| error.to_string())?
        .join()
        .map_err(|_| "Output device enumeration failed".to_owned())?
}

pub fn capture(
    device_id: Option<&str>,
    stop: &AtomicBool,
    mut on_packet: impl FnMut(CaptureEvent),
) -> Result<(), String> {
    let _apartment = ComApartment::open()?;
    let enumerator = DeviceEnumerator::new().map_err(|error| error.to_string())?;
    let mut device = match device_id {
        Some(id) => enumerator.get_device(id),
        None => enumerator.get_default_device(Direction::Render),
    }
    .map_err(|error| error.to_string())?;
    if device.get_direction() != Direction::Render {
        return Err("The selected device is not an audio output".into());
    }

    while !stop.load(Ordering::Acquire) {
        match stream_endpoint(
            &device,
            &enumerator,
            device_id.is_none(),
            stop,
            &mut on_packet,
        ) {
            Ok(None) => return Ok(()),
            Ok(Some(next_device)) => {
                on_packet(CaptureEvent::Discontinuity);
                device = next_device;
            }
            Err(error) => {
                on_packet(CaptureEvent::Discontinuity);
                return Err(error.to_string());
            }
        }
    }
    Ok(())
}

fn stream_endpoint(
    device: &Device,
    enumerator: &DeviceEnumerator,
    follow_default: bool,
    stop: &AtomicBool,
    on_packet: &mut impl FnMut(CaptureEvent),
) -> Result<Option<Device>, wasapi::WasapiError> {
    let id = device.get_id()?;
    let mut client = device.get_iaudioclient()?;
    let (buffer_duration_hns, _) = client.get_device_period()?;
    let format = WaveFormat::new(
        32,
        32,
        SampleType::Float,
        SAMPLE_RATE,
        1,
        Some(SPEAKER_FRONT_CENTER),
    );
    // Shared mode handles resampling and channel mixing in the Windows audio engine.
    let mode = StreamMode::EventsShared {
        autoconvert: true,
        buffer_duration_hns,
    };
    client.initialize_client(&format, Direction::Capture, mode, None)?;
    let event = client.set_get_eventhandle()?;
    let source = client.get_audiocaptureclient()?;
    let mut bytes = vec![0; client.get_buffer_size()? as usize * 4];
    client.start_stream()?;

    let result = (|| {
        let mut last_packet = None;
        let mut next_endpoint_check = Instant::now() + ENDPOINT_CHECK;
        while !stop.load(Ordering::Acquire) {
            // Timeout also wakes the loop for device changes and when playback is idle.
            let _ = event.wait_for_event(100);
            if stop.load(Ordering::Acquire) {
                break;
            }
            let now = Instant::now();
            if follow_default && now >= next_endpoint_check {
                let default = enumerator.get_default_device(Direction::Render)?;
                if default.get_id()? != id {
                    return Ok(Some(default));
                }
                next_endpoint_check = now + ENDPOINT_CHECK;
            }
            while !stop.load(Ordering::Acquire) && source.get_next_packet_size()?.unwrap_or(0) > 0 {
                let (frames, info) = source.read_from_device(&mut bytes)?;
                if frames == 0 {
                    break;
                }
                let samples = mono_pcm(&bytes, frames as usize, info.flags.silent);
                // Idle silence can carry repeated WASAPI glitch flags after playback stops.
                if info.flags.data_discontinuity && samples.iter().any(|sample| *sample != 0.0) {
                    on_packet(CaptureEvent::Discontinuity);
                }
                on_packet(CaptureEvent::Samples(samples));
                last_packet = Some(Instant::now());
            }
            if !stop.load(Ordering::Acquire)
                && let Some(elapsed) = idle_duration(last_packet, Instant::now())
            {
                // A paused endpoint can stop sending packets before the segment's silence deadline.
                on_packet(CaptureEvent::Idle(elapsed));
            }
        }
        Ok(None)
    })();
    // A removed endpoint can also refuse Stop. Keep the error that led us here.
    let _ = client.stop_stream();
    result
}

fn idle_duration(last_packet: Option<Instant>, now: Instant) -> Option<Duration> {
    let elapsed = now.checked_duration_since(last_packet?)?;
    (elapsed >= IDLE_PAUSE).then_some(elapsed)
}

fn mono_pcm(raw: &[u8], frames: usize, silent: bool) -> Vec<f32> {
    if silent {
        return vec![0.0; frames];
    }
    raw.chunks_exact(4)
        .take(frames)
        .map(|bytes| {
            let sample = f32::from_le_bytes(bytes.try_into().expect("exact PCM frame"));
            // A non-finite sample would poison the downstream energy estimate and rescaling.
            if sample.is_finite() {
                sample.clamp(-1.0, 1.0)
            } else {
                0.0
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_only_the_packet_frames_and_bounds_invalid_samples() {
        let samples = [0.5_f32, -1.5, f32::NAN, 0.8];
        let bytes: Vec<_> = samples.into_iter().flat_map(f32::to_le_bytes).collect();

        assert_eq!(mono_pcm(&bytes, 3, false), [0.5, -1.0, 0.0]);
    }

    #[test]
    fn ignores_the_buffer_contents_when_wasapi_marks_a_packet_silent() {
        let bytes = f32::to_le_bytes(0.8);

        assert_eq!(mono_pcm(&bytes, 2, true), [0.0, 0.0]);
    }

    #[test]
    fn idle_reports_elapsed_time_until_real_packets_resume() {
        let last = Instant::now();
        assert_eq!(idle_duration(None, last + IDLE_PAUSE), None);
        assert_eq!(idle_duration(Some(last), last), None);
        assert_eq!(
            idle_duration(Some(last), last + IDLE_PAUSE),
            Some(IDLE_PAUSE)
        );
        let later = last + 2 * IDLE_PAUSE;
        assert_eq!(idle_duration(Some(last), later), Some(2 * IDLE_PAUSE));
        assert_eq!(idle_duration(Some(later), later), None);
    }
}
