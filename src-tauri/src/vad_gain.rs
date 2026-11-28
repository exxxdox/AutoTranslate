const VAD_TARGET_PEAK: f32 = 0.25;
pub(crate) const VAD_REGULAR_MAX_GAIN: f32 = 4.0;
pub(crate) const VAD_QUIET_MAX_GAIN: f32 = 64.0;
const VAD_QUIET_PEAK: f32 = 0.0016;
pub(crate) const VAD_REGULAR_PEAK: f32 = 0.0040;
const PEAK_BLOCK_SAMPLES: usize = 128;
const PEAK_BLOCKS_REQUIRED: usize = 6;

pub(crate) fn vad_gain(samples: &[f32], speech_active: bool) -> f32 {
    if !speech_active {
        // Keep the established onset behavior for music and other non-speech signals.
        let peak = samples
            .iter()
            .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
        return gain_from_peaks(peak, peak);
    }
    let mut highest = [0.0_f32; PEAK_BLOCKS_REQUIRED];
    for block in samples.chunks(PEAK_BLOCK_SAMPLES) {
        let peak = block
            .iter()
            .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
        if peak > highest[0] {
            highest[0] = peak;
            for index in 1..highest.len() {
                if highest[index - 1] <= highest[index] {
                    break;
                }
                highest.swap(index - 1, index);
            }
        }
    }
    let peak = highest[PEAK_BLOCKS_REQUIRED - 1];
    // A 25 ms sound can overlap up to five 8 ms blocks. Require a sixth block
    // before that peak can lower the gain cap, while sustained background still can.
    let persistent_peak = if samples.len().div_ceil(PEAK_BLOCK_SAMPLES) >= PEAK_BLOCKS_REQUIRED {
        highest[0]
    } else {
        peak
    };
    gain_from_peaks(peak, persistent_peak)
}

fn gain_from_peaks(peak: f32, persistent_peak: f32) -> f32 {
    let quiet = ((VAD_REGULAR_PEAK - persistent_peak) / (VAD_REGULAR_PEAK - VAD_QUIET_PEAK))
        .clamp(0.0, 1.0);
    let gain_cap = VAD_REGULAR_MAX_GAIN + quiet * (VAD_QUIET_MAX_GAIN - VAD_REGULAR_MAX_GAIN);
    // Use the real peak for normalization so a retained transient is not boosted past the target.
    VAD_TARGET_PEAK / peak.clamp(VAD_TARGET_PEAK / gain_cap, VAD_TARGET_PEAK)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transient_tolerance_only_applies_after_speech_has_started() {
        let mut context = [0.0008; 6144];
        context[3000..3400].fill(0.005);
        assert_eq!(vad_gain(&context, false), VAD_REGULAR_MAX_GAIN);
        assert!(vad_gain(&context, true) > VAD_REGULAR_MAX_GAIN);
    }

    #[test]
    fn isolated_transient_does_not_collapse_quiet_gain_at_frame_offsets() {
        for start in [0, 127, 1480, 6144 - 400] {
            let mut context = [0.0008; 6144];
            context[start..start + 400].fill(0.005);
            assert!((vad_gain(&context, true) - 50.0).abs() < 0.01);
        }
    }

    #[test]
    fn sustained_moderate_background_retains_the_regular_cap() {
        let mut context = [0.0008; 6144];
        context[127..127 + 1024].fill(0.006);
        assert_eq!(vad_gain(&context, true), VAD_REGULAR_MAX_GAIN);
    }

    #[test]
    fn an_isolated_high_peak_still_bounds_the_scaled_signal() {
        let mut context = [0.0008; 6144];
        context[2000] = 0.03;
        let gain = vad_gain(&context, true);
        assert!(gain > VAD_REGULAR_MAX_GAIN);
        assert!((0.03 * gain - VAD_TARGET_PEAK).abs() < 0.00001);
    }
}
