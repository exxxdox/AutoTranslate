use crate::timing::SegmentClock;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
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
    pub(crate) early: Option<EarlyText>,
}

impl Text {
    pub(crate) fn restore_early_prefix(&mut self) {
        if let Some(EarlyText::Remainder { missed, full }) = &self.early
            && missed.load(Relaxed)
        {
            self.value.clone_from(full);
        }
    }

    pub(crate) fn max_chars(&self) -> usize {
        let chars = self.value.chars().count();
        match &self.early {
            Some(EarlyText::Remainder { full, .. }) => chars.max(full.chars().count()),
            _ => chars,
        }
    }
}

pub(crate) enum EarlyText {
    Sentence(EarlyDelivery),
    Remainder {
        missed: Arc<AtomicBool>,
        full: String,
    },
}

// A failed or evicted early translation must leave the original text available to the final.
pub(crate) struct EarlyDelivery(Option<Arc<AtomicBool>>);

impl EarlyDelivery {
    pub(crate) fn new(missed: Arc<AtomicBool>) -> Self {
        Self(Some(missed))
    }

    pub(crate) fn delivered(&mut self) {
        self.0 = None;
    }
}

impl Drop for EarlyDelivery {
    fn drop(&mut self) {
        if let Some(missed) = self.0.take() {
            missed.store(true, Relaxed);
        }
    }
}
