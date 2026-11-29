use crate::job::{Job, Text};
use std::time::{Duration, Instant};

const CONTINUATION_WAIT: Duration = Duration::from_secs(4);
// Match the sidecar's per-request subtitle limit, measured in Unicode characters.
const TRANSLATION_CHAR_LIMIT: usize = 4096;

#[derive(Default)]
pub(crate) struct JapaneseContinuation {
    pending: Option<JapaneseTail>,
}

struct JapaneseTail {
    job: Job<Text>,
    audio_segment: u64,
    speech_end: Instant,
    deadline: Instant,
}

impl JapaneseContinuation {
    pub(crate) fn take_ready(&mut self, session: u64, now: Instant) -> Option<Job<Text>> {
        let pending = self.pending.as_ref()?;
        if pending.job.session != session {
            self.pending = None;
        } else if now >= pending.deadline {
            return self
                .pending
                .take()
                .and_then(|tail| finish_japanese(tail.job));
        }
        None
    }

    pub(crate) fn accept(
        &mut self,
        mut job: Job<Text>,
        forced: bool,
        (speech_start, speech_end): (Instant, Instant),
        now: Instant,
        mut send: impl FnMut(Job<Text>),
    ) {
        if let Some(expired) = self.take_ready(job.session, now) {
            send(expired);
        }
        let audio_segment = job.segment;
        let japanese = job.data.language == "ja";
        if let Some(pending) = &mut self.pending {
            // Use audio timestamps, since adjacent queued recognitions can arrive in a burst.
            let adjacent = audio_segment == pending.audio_segment + 1
                && speech_start.saturating_duration_since(pending.speech_end)
                    <= Duration::from_millis(1500);
            let joins = adjacent
                && japanese
                && pending.job.data.value.chars().count() + job.data.value.chars().count() + 1
                    <= TRANSLATION_CHAR_LIMIT;
            if adjacent && !joins && job.clock.is_none() {
                // A provisional language change could advance the overlay past the pending row.
                return;
            }
            if joins {
                // An unfinished sentence keeps its row. A bare connector prefixes a new one.
                job.data.value = format!(
                    "{}、{}",
                    trim_japanese_punctuation(&pending.job.data.value),
                    job.data.value
                );
                if pending.job.clock.is_some() {
                    job.segment = pending.job.segment;
                    // The joined row has a single translation, so show its outer boundaries.
                    job.data.boundary.leading = pending.job.data.boundary.leading;
                }
                if let Some(clock) = job.clock.take() {
                    let previous = self.pending.take().and_then(|tail| tail.job.clock);
                    job.clock = Some(match previous {
                        Some(previous) => clock.joining(previous),
                        None => clock,
                    });
                } else {
                    // A confirmed adjacent draft shows that the continuation is still in progress.
                    pending.deadline = now + CONTINUATION_WAIT;
                }
            } else if let Some(previous) = self
                .pending
                .take()
                .and_then(|tail| finish_japanese(tail.job))
            {
                send(previous);
            }
        }
        if !japanese {
            send(job);
            return;
        }
        // Even a merged final can end mid-sentence after another forced cut.
        let complete_end = japanese_subtitle_end(&job.data.value);
        let connective = complete_end < job.data.value.len();
        let incomplete = forced
            && ["ために", "ので", "にもかかわらず", "であれば"]
                .iter()
                .any(|suffix| trim_japanese_punctuation(&job.data.value).ends_with(suffix));
        if job.clock.is_some() && (connective || incomplete) {
            if connective && complete_end > 0 {
                let suffix = job.data.value.split_off(complete_end);
                let next = Job {
                    session: job.session,
                    segment: job.segment,
                    revision: 0,
                    draft_deadline: None,
                    clock: None,
                    data: Text {
                        language: "ja".into(),
                        value: suffix.trim_start().to_owned(),
                        boundary: Default::default(),
                    },
                };
                // Release the complete prefix without waiting on a connector.
                send(job);
                job = next;
            }
            self.pending = Some(JapaneseTail {
                job,
                // The displayed row may still be anchored to an earlier audio window.
                audio_segment,
                speech_end,
                deadline: now + CONTINUATION_WAIT,
            });
        } else if let Some(job) = finish_japanese(job) {
            send(job);
        }
    }
}

fn finish_japanese(mut job: Job<Text>) -> Option<Job<Text>> {
    job.data
        .value
        .truncate(japanese_subtitle_end(&job.data.value));
    (!job.data.value.is_empty()).then_some(job)
}

fn trim_japanese_punctuation(text: &str) -> &str {
    text.trim_end_matches(|c: char| c.is_whitespace() || "。！？、!?.,，".contains(c))
}

fn japanese_subtitle_end(text: &str) -> usize {
    let body = trim_japanese_punctuation(text);
    let start = body.rfind(['。', '！', '？', '!', '?']).map_or(0, |index| {
        index + body[index..].chars().next().unwrap().len_utf8()
    });
    // A bare conjunction at the end of a decode is not a subtitle on its own.
    if matches!(body[start..].trim(), "しかし" | "ただし" | "ところが") {
        text[..start].trim_end().len()
    } else {
        text.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timing::SegmentClock;

    fn recognized_job(
        session: u64,
        segment: u64,
        language: &str,
        value: &str,
        final_result: bool,
        now: Instant,
    ) -> Job<Text> {
        Job {
            session,
            segment,
            revision: 0,
            draft_deadline: (!final_result).then_some(now + Duration::from_secs(1)),
            clock: final_result.then(|| SegmentClock::new(session, segment, 800, now, now)),
            data: Text {
                language: language.into(),
                value: value.into(),
                boundary: Default::default(),
            },
        }
    }

    #[test]
    fn japanese_forced_break_joins_the_next_draft_and_final_on_the_original_row() {
        let now = Instant::now();
        let mut continuation = JapaneseContinuation::default();
        let mut jobs = Vec::new();
        continuation.accept(
            recognized_job(1, 4, "ja", "守り抜くがために。", true, now),
            true,
            (now, now),
            now,
            |job| jobs.push(job),
        );
        assert!(jobs.is_empty());
        continuation.accept(
            recognized_job(1, 5, "ja", "数百年も。", false, now),
            false,
            (now, now),
            now,
            |job| jobs.push(job),
        );
        continuation.accept(
            recognized_job(1, 5, "ja", "数百年も続いた。", true, now),
            false,
            (now, now),
            now,
            |job| jobs.push(job),
        );
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[0].data.value, "守り抜くがために、数百年も。");
        assert_eq!(jobs[1].data.value, "守り抜くがために、数百年も続いた。");
        assert!(jobs.iter().all(|job| job.segment == 4));
        assert!(jobs[0].clock.is_none());
        assert!(jobs[1].clock.is_some());
    }

    #[test]
    fn consecutive_forced_breaks_wait_for_completion_on_the_first_row() {
        let now = Instant::now();
        let mut continuation = JapaneseContinuation::default();
        let mut jobs = Vec::new();
        for (segment, value) in [(4, "町を守るために。"), (5, "準備が必要なので。")]
        {
            continuation.accept(
                recognized_job(1, segment, "ja", value, true, now),
                true,
                (now, now),
                now,
                |job| jobs.push(job),
            );
        }
        assert!(jobs.is_empty());

        continuation.accept(
            recognized_job(1, 6, "ja", "先に戻ります。", true, now),
            false,
            (now, now),
            now,
            |job| jobs.push(job),
        );
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].segment, 4);
        assert_eq!(
            jobs[0].data.value,
            "町を守るために、準備が必要なので、先に戻ります。"
        );
        assert!(jobs[0].clock.is_some());
    }

    #[test]
    fn a_joined_subtitle_keeps_only_its_outer_cut_marks() {
        use crate::job::SubtitleBoundary;

        let now = Instant::now();
        let mut continuation = JapaneseContinuation::default();
        let mut first = recognized_job(1, 4, "ja", "町を守るために。", true, now);
        first.data.boundary = SubtitleBoundary {
            leading: false,
            trailing: true,
        };
        continuation.accept(first, true, (now, now), now, |_| panic!("pending sentence"));
        let mut next = recognized_job(1, 5, "ja", "先に戻ります。", true, now);
        next.data.boundary = SubtitleBoundary {
            leading: true,
            trailing: true,
        };
        let mut rendered = Vec::new();
        continuation.accept(next, true, (now, now), now, |job| {
            rendered.push(job.data.boundary.mark(job.data.value));
        });
        assert_eq!(rendered, ["町を守るために、先に戻ります。 --"]);
    }

    #[test]
    fn provisional_language_does_not_displace_a_pending_japanese_final() {
        let now = Instant::now();
        let mut continuation = JapaneseContinuation::default();
        let mut jobs = Vec::new();
        continuation.accept(
            recognized_job(1, 4, "ja", "町を守るために。", true, now),
            true,
            (now, now),
            now,
            |job| jobs.push(job),
        );
        continuation.accept(
            recognized_job(1, 5, "en", "I came back.", false, now),
            false,
            (now, now),
            now,
            |job| jobs.push(job),
        );
        assert!(jobs.is_empty());

        continuation.accept(
            recognized_job(1, 5, "ja", "先に戻りました。", true, now),
            false,
            (now, now),
            now,
            |job| jobs.push(job),
        );
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].segment, 4);
        assert_eq!(jobs[0].data.value, "町を守るために、先に戻りました。");
        assert!(jobs[0].clock.is_some());
    }

    #[test]
    fn adjacent_japanese_draft_keeps_the_tail_live_until_its_final_arrives() {
        let now = Instant::now();
        let mut continuation = JapaneseContinuation::default();
        let mut jobs = Vec::new();
        continuation.accept(
            recognized_job(1, 4, "ja", "町を守るために。", true, now),
            true,
            (now, now),
            now,
            |job| jobs.push(job),
        );
        continuation.accept(
            recognized_job(1, 5, "ja", "先に戻ります", false, now),
            false,
            (now, now),
            now + Duration::from_secs(3),
            |job| jobs.push(job),
        );
        continuation.accept(
            recognized_job(1, 5, "ja", "先に戻りました。", true, now),
            false,
            (now, now),
            now + Duration::from_secs(5),
            |job| jobs.push(job),
        );
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[1].segment, 4);
        assert_eq!(jobs[1].data.value, "町を守るために、先に戻りました。");
    }

    #[test]
    fn long_continuations_stay_within_the_translation_request_limit() {
        let now = Instant::now();
        let mut continuation = JapaneseContinuation::default();
        let mut jobs = Vec::new();
        let first = format!("{}ために。", "あ".repeat(2048));
        let second = format!("{}。", "い".repeat(2048));
        for (segment, value, forced) in [(4, &first, true), (5, &second, false)] {
            continuation.accept(
                recognized_job(1, segment, "ja", value, true, now),
                forced,
                (now, now),
                now,
                |job| jobs.push(job),
            );
        }
        assert_eq!(jobs.len(), 2);
        assert_eq!(jobs[0].data.value, first);
        assert_eq!(jobs[1].data.value, second);
    }

    #[test]
    fn japanese_continuation_expires_or_flushes_on_a_different_language() {
        let now = Instant::now();
        let mut continuation = JapaneseContinuation::default();
        let mut jobs = Vec::new();
        let previous = || recognized_job(1, 4, "ja", "守るために。", true, now);
        continuation.accept(previous(), true, (now, now), now, |job| jobs.push(job));
        assert!(continuation.take_ready(1, now).is_none());
        let expired = continuation
            .take_ready(1, now + Duration::from_secs(5))
            .unwrap();
        assert_eq!(expired.data.value, "守るために。");

        continuation.accept(previous(), true, (now, now), now, |job| jobs.push(job));
        continuation.accept(
            recognized_job(1, 5, "en", "Hello.", true, now),
            false,
            (now, now),
            now,
            |job| jobs.push(job),
        );
        assert_eq!(
            jobs.iter().map(|job| job.segment).collect::<Vec<_>>(),
            [4, 5]
        );
        assert_eq!(jobs[1].data.value, "Hello.");

        continuation.accept(previous(), true, (now, now), now, |_| {
            panic!("unexpected early final")
        });
        assert!(
            continuation
                .take_ready(2, now + Duration::from_secs(5))
                .is_none()
        );
    }

    #[test]
    fn japanese_trailing_connector_does_not_become_a_final_subtitle() {
        let now = Instant::now();
        let mut continuation = JapaneseContinuation::default();
        let mut jobs = Vec::new();
        continuation.accept(
            recognized_job(1, 4, "ja", "渡すわけにはまいらん。しかし。", true, now),
            false,
            (now, now),
            now,
            |job| jobs.push(job),
        );
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].data.value, "渡すわけにはまいらん。");
        assert!(
            continuation
                .take_ready(1, now + Duration::from_secs(5))
                .is_none()
        );
    }

    #[test]
    fn japanese_connector_after_a_complete_sentence_prefixes_the_next_row() {
        let now = Instant::now();
        let mut continuation = JapaneseContinuation::default();
        let mut jobs = Vec::new();
        continuation.accept(
            recognized_job(1, 4, "ja", "渡せない。しかし。", true, now),
            false,
            (now, now),
            now,
            |job| jobs.push(job),
        );
        continuation.accept(
            recognized_job(1, 5, "ja", "考えている。", true, now),
            false,
            (now, now),
            now,
            |job| jobs.push(job),
        );
        assert_eq!(
            jobs.iter().map(|job| job.segment).collect::<Vec<_>>(),
            [4, 5]
        );
        assert_eq!(jobs[0].data.value, "渡せない。");
        assert_eq!(jobs[1].data.value, "しかし、考えている。");
    }

    #[test]
    fn japanese_connector_keeps_its_words_only_with_nearby_speech() {
        let now = Instant::now();
        for (gap, expected) in [(500, vec!["しかし、続いた。"]), (2500, vec!["続いた。"])]
        {
            let mut continuation = JapaneseContinuation::default();
            let mut jobs = Vec::new();
            continuation.accept(
                recognized_job(1, 4, "ja", "しかし。", true, now),
                false,
                (now, now),
                now,
                |job| jobs.push(job),
            );
            let speech_start = now + Duration::from_millis(gap);
            continuation.accept(
                recognized_job(1, 5, "ja", "続いた。", true, speech_start),
                false,
                (speech_start, speech_start),
                now,
                |job| jobs.push(job),
            );
            assert_eq!(
                jobs.iter()
                    .map(|job| job.data.value.as_str())
                    .collect::<Vec<_>>(),
                expected
            );
        }
    }
}
