use serde::Serialize;
use std::time::Instant;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Timing {
    session: u64,
    segment: u64,
    speech_ms: u64,
    segmentation_ms: u64,
    asr_queue_ms: u64,
    asr_ms: u64,
    translation_queue_ms: u64,
    translation_ms: u64,
    dispatch_ms: u64,
    end_to_dispatch_ms: u64,
}

pub struct SegmentClock {
    speech_end: Instant,
    previous_end: Instant,
    timing: Timing,
}

impl SegmentClock {
    pub fn new(
        session: u64,
        segment: u64,
        speech_ms: u64,
        speech_end: Instant,
        queued_at: Instant,
    ) -> Self {
        Self {
            speech_end,
            previous_end: queued_at,
            timing: Timing {
                session,
                segment,
                speech_ms,
                segmentation_ms: milliseconds(speech_end, queued_at),
                asr_queue_ms: 0,
                asr_ms: 0,
                translation_queue_ms: 0,
                translation_ms: 0,
                dispatch_ms: 0,
                end_to_dispatch_ms: 0,
            },
        }
    }

    pub fn recognized(&mut self, started: Instant, finished: Instant) {
        self.timing.asr_queue_ms = milliseconds(self.previous_end, started);
        self.timing.asr_ms = milliseconds(started, finished);
        self.previous_end = finished;
    }

    pub fn subtitle_row(&mut self, segment: u64) {
        self.timing.segment = segment;
    }

    pub fn joining(mut self, previous: Self) -> Self {
        // Preserve the displayed row while measuring the pipeline from the last speech frame.
        self.timing.segment = previous.timing.segment;
        self.timing.speech_ms += previous.timing.speech_ms;
        self
    }

    pub fn translated(&mut self, started: Instant, finished: Instant) {
        self.timing.translation_queue_ms = milliseconds(self.previous_end, started);
        self.timing.translation_ms = milliseconds(started, finished);
        self.previous_end = finished;
    }

    pub fn dispatched(mut self, at: Instant) -> Timing {
        self.timing.dispatch_ms = milliseconds(self.previous_end, at);
        self.timing.end_to_dispatch_ms = milliseconds(self.speech_end, at);
        self.timing
    }
}

fn milliseconds(start: Instant, end: Instant) -> u64 {
    end.saturating_duration_since(start).as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joined_subtitle_keeps_the_first_row_and_measures_from_last_speech() {
        let start = Instant::now();
        let at = |ms| start + std::time::Duration::from_millis(ms);
        let first = SegmentClock::new(2, 7, 800, at(100), at(400));
        let mut last = SegmentClock::new(2, 8, 500, at(900), at(1100));
        last.recognized(at(1150), at(1250));
        let mut joined = last.joining(first);
        joined.translated(at(1280), at(1350));
        let result = joined.dispatched(at(1400));
        assert_eq!(
            (result.session, result.segment, result.speech_ms),
            (2, 7, 1300)
        );
        assert_eq!(result.translation_queue_ms, 30);
        assert_eq!(result.end_to_dispatch_ms, 500);
    }
    use std::time::Duration;

    #[test]
    fn measures_each_processing_stage_without_counting_the_speech_twice() {
        let end = Instant::now();
        let at = |ms| end + Duration::from_millis(ms);
        let mut clock = SegmentClock::new(2, 7, 1_400, end, at(510));
        clock.recognized(at(530), at(630));
        clock.translated(at(660), at(860));
        let timing = clock.dispatched(at(880));
        assert_eq!(
            (timing.session, timing.segment, timing.speech_ms),
            (2, 7, 1400)
        );
        assert_eq!(timing.segmentation_ms, 510);
        assert_eq!((timing.asr_queue_ms, timing.asr_ms), (20, 100));
        assert_eq!(
            (timing.translation_queue_ms, timing.translation_ms),
            (30, 200)
        );
        assert_eq!((timing.dispatch_ms, timing.end_to_dispatch_ms), (20, 880));
    }
}
