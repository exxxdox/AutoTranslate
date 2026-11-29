use crate::core::{AudioJob, Cut};
use crate::timing::SegmentClock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

pub(crate) struct Job<T> {
    pub(crate) session: u64,
    pub(crate) segment: u64,
    pub(crate) revision: u64,
    pub(crate) draft_deadline: Option<Instant>,
    pub(crate) clock: Option<SegmentClock>,
    pub(crate) data: T,
}

impl<T> Job<T> {
    pub(crate) fn with_data<U>(self, data: U) -> Job<U> {
        Job {
            session: self.session,
            segment: self.segment,
            revision: self.revision,
            draft_deadline: self.draft_deadline,
            clock: self.clock,
            data,
        }
    }

    pub(crate) fn live(&self, session: &AtomicU64) -> bool {
        self.session == session.load(Relaxed)
            && self
                .draft_deadline
                .is_none_or(|deadline| Instant::now() < deadline)
    }
}

pub(crate) struct Text {
    pub(crate) language: String,
    pub(crate) value: String,
    pub(crate) boundary: SubtitleBoundary,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct SubtitleBoundary {
    pub(crate) leading: bool,
    pub(crate) trailing: bool,
}

impl SubtitleBoundary {
    pub(crate) fn for_audio(audio: &AudioJob, finalized: bool) -> Self {
        // Only actual overlap identifies the next audible segment as a continuation.
        Self {
            leading: audio.overlap_samples > 0,
            trailing: finalized && matches!(audio.cut, Cut::Limit),
        }
    }

    pub(crate) fn mark(self, mut text: String) -> String {
        if self.leading {
            text.insert_str(0, "-- ");
        }
        if self.trailing {
            text.push_str(" --");
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::SubtitleBoundary;
    use crate::core::{AudioJob, Cut};
    use std::time::Instant;

    #[test]
    fn hard_cuts_mark_the_adjacent_subtitle_edges() {
        let now = Instant::now();
        for (cut, overlap_samples, finalized, expected) in [
            (Cut::Limit, 0, false, "字幕"),
            (Cut::Limit, 0, true, "字幕 --"),
            (Cut::Preview, 3072, false, "-- 字幕"),
            (Cut::Silence, 3072, true, "-- 字幕"),
            (Cut::Limit, 3072, true, "-- 字幕 --"),
            (Cut::LongPause, 0, true, "字幕"),
            (Cut::Silence, 0, true, "字幕"),
        ] {
            let audio = AudioJob {
                segment: 1,
                speech_ms: 0,
                speech_start: now,
                speech_end: now,
                samples: Vec::new(),
                overlap_samples,
                cut,
            };
            assert_eq!(
                SubtitleBoundary::for_audio(&audio, finalized).mark("字幕".into()),
                expected
            );
        }
    }
}
