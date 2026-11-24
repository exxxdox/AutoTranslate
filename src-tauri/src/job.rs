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
}
