use std::time::{Duration, Instant};

// Cap the added live-caption delay when the next segment takes several seconds to complete.
const WAIT: Duration = Duration::from_secs(1);
const CONFIRM_SPEECH_MS: u64 = 1500;

struct Pending<T> {
    deadline: Instant,
    speech_ms: u64,
    values: Vec<T>,
}

pub(crate) struct LanguageRoute<T> {
    session: u64,
    foreign: Option<(String, bool)>,
    pending: Option<Pending<T>>,
}

impl<T> Default for LanguageRoute<T> {
    fn default() -> Self {
        Self {
            session: 0,
            foreign: None,
            pending: None,
        }
    }
}

impl<T> LanguageRoute<T> {
    pub(crate) fn reset(&mut self, session: u64) {
        if self.session != session {
            *self = Self {
                session,
                ..Self::default()
            };
        }
    }

    pub(crate) fn blocks_direct_draft(&self) -> bool {
        self.foreign
            .as_ref()
            .is_some_and(|(_, confirmed)| *confirmed)
    }

    pub(crate) fn waiting(&self) -> bool {
        self.pending.is_some()
    }

    pub(crate) fn release(&mut self) -> Vec<T> {
        self.pending
            .take()
            .map_or_else(Vec::new, |pending| pending.values)
    }

    pub(crate) fn expire(&mut self, now: Instant) -> Vec<T> {
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| now >= pending.deadline)
        {
            // Preserve a plausible isolated code switch when no following speech can corroborate it.
            self.foreign = None;
            self.release()
        } else {
            Vec::new()
        }
    }

    pub(crate) fn foreign(&mut self, language: &str) -> Vec<T> {
        let same = self
            .foreign
            .as_ref()
            .is_some_and(|(last, _)| last == language);
        self.foreign = Some((language.into(), same));
        // Returning to the previous language can still follow a genuine short code switch.
        self.release()
    }

    pub(crate) fn blocks_draft(&self, direct: bool, speech_ms: u64, settled: bool) -> bool {
        self.waiting()
            || (direct && self.blocks_direct_draft() && (!settled || speech_ms < CONFIRM_SPEECH_MS))
    }

    pub(crate) fn direct(&mut self, value: T, speech_ms: u64, now: Instant) -> Vec<T> {
        if !self.blocks_direct_draft() || speech_ms >= CONFIRM_SPEECH_MS {
            self.foreign = None;
            let mut ready = self.release();
            ready.push(value);
            return ready;
        }
        // Count distinct final windows, and require enough aggregate speech to exclude backchannels.
        let pending = self.pending.get_or_insert_with(|| Pending {
            deadline: now + WAIT,
            speech_ms: 0,
            values: Vec::new(),
        });
        pending.speech_ms += speech_ms;
        pending.values.push(value);
        if pending.speech_ms >= CONFIRM_SPEECH_MS {
            self.foreign = None;
            self.release()
        } else {
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after_english() -> LanguageRoute<u8> {
        let mut route = LanguageRoute::default();
        route.reset(1);
        route.foreign("en");
        route.foreign("en");
        route
    }

    #[test]
    fn a_short_code_switch_is_preserved_if_the_next_final_returns_to_english() {
        let now = Instant::now();
        let mut route = after_english();
        assert!(route.blocks_direct_draft());
        assert!(route.direct(1, 864, now).is_empty());
        assert!(route.waiting());
        assert!(route.blocks_draft(false, 1600, true));
        assert_eq!(route.foreign("en"), [1]);
        assert!(!route.waiting());
        assert!(route.expire(now + WAIT).is_empty());
    }

    #[test]
    fn a_real_language_switch_releases_short_confirmations_in_order() {
        let now = Instant::now();
        let mut route = after_english();
        assert!(route.direct(1, 672, now).is_empty());
        assert!(route.direct(2, 288, now).is_empty());
        assert_eq!(route.direct(3, 576, now), [1, 2, 3]);
        assert!(!route.blocks_direct_draft());

        let mut long = after_english();
        assert_eq!(long.direct(4, 1536, now), [4]);
        assert!(!long.blocks_direct_draft());
    }

    #[test]
    fn isolated_switch_releases_on_deadline_and_sessions_do_not_share_evidence() {
        let now = Instant::now();
        let mut route = after_english();
        assert!(route.direct(1, 384, now).is_empty());
        assert!(
            route
                .expire(now + WAIT - Duration::from_millis(1))
                .is_empty()
        );
        assert_eq!(route.expire(now + WAIT), [1]);
        assert!(!route.blocks_direct_draft());
        route.foreign("en");
        route.foreign("en");
        assert!(route.direct(2, 384, now + WAIT).is_empty());
        route.reset(2);
        assert!(route.expire(now + WAIT * 2).is_empty());
        assert_eq!(route.direct(3, 384, now + WAIT * 2), [3]);
    }
}
