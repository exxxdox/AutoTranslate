use crate::endpoint::dependent_tail;

#[derive(Default)]
pub(crate) struct EarlySentences {
    window: (u64, u64),
    extra_rows: u64,
    previous: Option<(String, String)>,
    committed: Option<(String, String)>,
}

impl EarlySentences {
    pub(crate) fn start(&mut self, session: u64, segment: u64) -> bool {
        if self.window != (session, segment) {
            if self.window.0 != session {
                self.extra_rows = 0;
            }
            self.window = (session, segment);
            self.previous = None;
            self.committed = None;
            return true;
        }
        false
    }

    pub(crate) fn row(&self) -> u64 {
        self.window.1 + self.extra_rows
    }

    pub(crate) fn interrupt(&mut self) {
        self.previous = None;
    }

    pub(crate) fn confirm<'a>(&mut self, language: &str, text: &'a str) -> Option<(u64, &'a str)> {
        // Only completed decodes of different audio snapshots may confirm one another.
        let (previous_language, previous) =
            self.previous.replace((language.into(), text.into()))?;
        if previous_language != language {
            return None;
        }
        let tail = self.remaining(language, text, false)?;
        let offset = text.len() - tail.len();
        let end = sentence_boundary(tail, language, |end| {
            previous
                .strip_prefix(&text[..offset + end])
                .is_some_and(has_next_sentence)
        })?;
        let row = self.row();
        self.committed = Some((language.into(), text[..offset + end].into()));
        self.extra_rows += 1;
        Some((row, &tail[..end]))
    }

    pub(crate) fn remaining<'a>(
        &self,
        language: &str,
        text: &'a str,
        final_result: bool,
    ) -> Option<&'a str> {
        let Some((committed_language, committed)) = &self.committed else {
            return Some(text);
        };
        let remainder = (committed_language == language)
            .then(|| {
                let prefix = without_end_marks(committed);
                let head = text.get(..prefix.len())?;
                let rest = &text[prefix.len()..];
                // Permit a cosmetic terminal mark change, but never consume part of a revised word.
                (head.eq_ignore_ascii_case(prefix)
                    && (matches!(language, "zh" | "yue" | "ja" | "th")
                        || rest
                            .chars()
                            .next()
                            .is_none_or(|ch| !ch.is_alphanumeric() && ch != '\'')))
                .then(|| {
                    rest.trim_start_matches(|ch: char| {
                        ch.is_whitespace() || ".?!,;:。？！、，；：…".contains(ch)
                    })
                })
            })
            .flatten();
        // A genuine ASR rewrite must reach the final translation intact.
        remainder.or_else(|| final_result.then_some(text))
    }
}

fn has_next_sentence(tail: &str) -> bool {
    tail.trim_start()
        .chars()
        .next()
        .is_some_and(char::is_alphanumeric)
}

fn sentence_boundary(
    text: &str,
    language: &str,
    mut confirmed: impl FnMut(usize) -> bool,
) -> Option<usize> {
    let mut closing = Vec::new();
    let mut boundary = None;
    for (index, mark) in text.char_indices() {
        if closing.last() == Some(&mark) {
            closing.pop();
            continue;
        }
        if let Some(end) = match mark {
            '“' => Some('”'),
            '「' => Some('」'),
            '『' => Some('』'),
            '"' => Some('"'),
            '(' => Some(')'),
            '（' => Some('）'),
            _ => None,
        } {
            closing.push(end);
        }
        if !closing.is_empty() || !".?!。？！".contains(mark) {
            continue;
        }
        let end = index + mark.len_utf8();
        let rest = &text[end..];
        if !has_next_sentence(rest) {
            continue;
        }
        if mark == '.' {
            let last = text[..index].split_whitespace().next_back().unwrap_or("");
            // A space and a sentence start distinguish a period from decimals and most abbreviations.
            if !rest.starts_with(char::is_whitespace)
                || rest.trim_start().starts_with(char::is_lowercase)
                || last.chars().count() <= 1
                || last.ends_with('.')
                || last.rsplit_once('.').is_some_and(|(_, tail)| {
                    tail.chars().count() == 1 && tail.starts_with(char::is_alphabetic)
                })
                || matches!(
                    last.to_ascii_lowercase().as_str(),
                    "dr" | "mr"
                        | "mrs"
                        | "ms"
                        | "prof"
                        | "rev"
                        | "capt"
                        | "lt"
                        | "col"
                        | "sgt"
                        | "st"
                        | "vs"
                        | "etc"
                        | "no"
                )
            {
                continue;
            }
        }
        let candidate = &text[..end];
        if candidate
            .chars()
            .filter(|ch| ch.is_alphanumeric())
            .take(2)
            .count()
            == 2
            && dependent_tail(language, candidate).is_none()
            && confirmed(end)
        {
            boundary = Some(end);
        }
    }
    boundary
}

#[derive(Default)]
pub(crate) struct DraftPrefix {
    previous: Option<(u64, u64, String, String)>,
}

impl DraftPrefix {
    pub(crate) fn clear(&mut self) {
        self.previous = None;
    }

    pub(crate) fn observe<'a>(
        &mut self,
        session: u64,
        segment: u64,
        language: &str,
        text: &'a str,
        settled: bool,
    ) -> Option<&'a str> {
        // Observe every raw hypothesis, even if no draft was published from it.
        let previous = self
            .previous
            .replace((session, segment, language.into(), text.into()));
        let (old_session, old_segment, old_language, old_text) = previous?;
        if (old_session, old_segment, old_language.as_str()) != (session, segment, language) {
            return None;
        }
        let shared_bytes: usize = old_text
            .chars()
            .zip(text.chars())
            .take_while(|(old, new)| old == new)
            .map(|(c, _)| c.len_utf8())
            .sum();
        let shared = &text[..shared_bytes];
        let last_confirmed = settled && without_end_marks(&old_text) == without_end_marks(text);
        let unspaced = matches!(language, "ja" | "th");
        let prefix = if last_confirmed {
            shared
        } else if unspaced {
            // Without a word boundary, a common character prefix can end mid-word.
            shared
                .rmatch_indices(['。', '！', '？', '!', '?'])
                .next()
                .map_or("", |(index, mark)| &shared[..index + mark.len()])
        } else if [&old_text[shared_bytes..], &text[shared_bytes..]]
            .iter()
            .all(|next| next.chars().next().is_none_or(char::is_whitespace))
        {
            shared
        } else {
            shared
                .rsplit_once(char::is_whitespace)
                .map_or("", |(left, _)| left)
        };
        let prefix = without_dependent_tail(prefix.trim_end(), language);
        let content = without_end_marks(prefix);
        let units = content.split_whitespace().count();
        let letters = content.chars().filter(|ch| ch.is_alphanumeric()).count();
        let standalone = if matches!(language, "ja" | "ko" | "th") {
            letters >= 2
        } else {
            letters >= 3
                || matches!(
                    content.to_ascii_lowercase().as_str(),
                    "no" | "ok" | "hi" | "sí"
                )
        };
        let complete_punctuation = prefix.ends_with(['。', '！', '？', '!', '?']);
        (letters >= 2 && (units >= 2 || (standalone && (last_confirmed || complete_punctuation))))
            .then_some(prefix)
    }
}

fn without_end_marks(value: &str) -> &str {
    value.trim_end_matches(|ch: char| ch.is_whitespace() || ".?!,;:。？！、，；：…".contains(ch))
}

fn without_dependent_tail<'a>(mut prefix: &'a str, language: &str) -> &'a str {
    // These endings still govern speech that has not arrived. Do not ask the
    // translation model to invent the rest of that constituent.
    loop {
        let body = without_end_marks(prefix);
        let last = body.split_whitespace().next_back().unwrap_or("");
        if language == "ja"
            && (body.ends_with(['は', 'が', 'を', 'へ', 'や', 'に'])
                || matches!(body, "しかし" | "ただし" | "ところが"))
        {
            return body
                .rmatch_indices(['。', '！', '？', '!', '?'])
                .next()
                .map_or("", |(index, mark)| &body[..index + mark.len()]);
        }
        if language == "ko" && last == body && last.ends_with(['은', '는', '을', '를']) {
            return "";
        }
        if language == "en"
            && matches!(
                last.to_ascii_lowercase().as_str(),
                "a" | "an"
                    | "the"
                    | "and"
                    | "or"
                    | "but"
                    | "because"
                    | "if"
                    | "of"
                    | "at"
                    | "alongside"
                    | "between"
                    | "until"
            )
        {
            prefix = body[..body.len() - last.len()].trim_end();
        } else if language == "ko" && matches!(last, "대한" | "관한" | "위한") {
            let before = body[..body.len() - last.len()].trim_end();
            prefix = before
                .rsplit_once(char::is_whitespace)
                .map_or("", |(left, _)| left.trim_end());
        } else {
            return prefix;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{DraftPrefix, EarlySentences};

    #[test]
    fn finished_sentences_get_their_own_rows_before_the_audio_window_finishes() {
        let mut sentences = EarlySentences::default();
        sentences.start(1, 4);
        assert_eq!(sentences.confirm("zh", "功能今天上线。"), None);
        assert_eq!(sentences.confirm("zh", "功能今天上线。接下来"), None);
        assert_eq!(
            sentences.confirm("zh", "功能今天上线。接下来介绍"),
            Some((4, "功能今天上线。"))
        );
        assert_eq!(sentences.row(), 5);
        assert_eq!(
            sentences.confirm("zh", "功能今天上线。接下来介绍流程。请先"),
            None
        );
        assert_eq!(
            sentences.confirm("zh", "功能今天上线。接下来介绍流程。请先登录"),
            Some((5, "接下来介绍流程。"))
        );
        assert_eq!(
            sentences.remaining("zh", "功能今天上线。接下来介绍流程。请先登录。", true),
            Some("请先登录。")
        );
        sentences.start(1, 5);
        assert_eq!(sentences.row(), 7);
        sentences.start(2, 1);
        assert_eq!(sentences.row(), 1);
    }

    #[test]
    fn unstable_punctuation_and_abbreviations_do_not_commit() {
        let mut sentences = EarlySentences::default();
        sentences.start(1, 1);
        assert_eq!(
            sentences.confirm("en", "Ask Dr. Lee about version 2.5."),
            None
        );
        assert_eq!(
            sentences.confirm("en", "Ask Dr. Lee about version 2.5. Then call"),
            None
        );
        assert_eq!(
            sentences.confirm("en", "Ask Dr. Lee about version 2.5, then call them"),
            None
        );
        assert_eq!(
            sentences.confirm("de", "Ask Dr. Lee about version 2.5. Then call"),
            None
        );
    }

    #[test]
    fn quotations_and_dependent_endings_wait_for_an_outer_sentence_boundary() {
        let mut sentences = EarlySentences::default();
        for (segment, language, fragment, full, expected) in [
            (
                1,
                "en",
                "He asked, \"Is it ready? We are waiting.\"",
                "He asked, \"Is it ready? We are waiting.\" and left. We stayed",
                "He asked, \"Is it ready? We are waiting.\" and left.",
            ),
            (
                2,
                "ja",
                "電車が遅れているので。駅で待ちました",
                "電車が遅れているので。駅で待ちました。次は歩きます",
                "電車が遅れているので。駅で待ちました。",
            ),
        ] {
            sentences.start(1, segment);
            assert_eq!(sentences.confirm(language, fragment), None);
            assert_eq!(sentences.confirm(language, fragment), None);
            assert_eq!(sentences.confirm(language, full), None);
            assert_eq!(
                sentences.confirm(language, full).map(|(_, value)| value),
                Some(expected)
            );
        }
    }

    #[test]
    fn final_reconciliation_never_drops_a_rewritten_source_prefix() {
        let mut sentences = EarlySentences::default();
        sentences.start(1, 1);
        let draft = "The train is ready. We can";
        assert_eq!(sentences.confirm("en", draft), None);
        assert_eq!(
            sentences.confirm("en", draft),
            Some((1, "The train is ready."))
        );
        assert_eq!(sentences.remaining("en", "The train", false), None);
        assert_eq!(
            sentences.remaining("en", "The train is ready.", true),
            Some("")
        );
        assert_eq!(
            sentences.remaining("en", "The train is ready, we can go.", true),
            Some("we can go.")
        );
        let revised = "The train is late. We can take a bus.";
        assert_eq!(sentences.remaining("en", revised, false), None);
        assert_eq!(sentences.remaining("en", revised, true), Some(revised));
    }

    #[test]
    fn whitespace_prefix_waits_for_a_word_boundary_and_holds_the_new_tail() {
        let mut draft = DraftPrefix::default();
        assert_eq!(draft.observe(1, 1, "en", "The tr", false), None);
        assert_eq!(draft.observe(1, 1, "en", "The train", false), None);
        assert_eq!(
            draft.observe(1, 1, "en", "The train leaves", false),
            Some("The train")
        );
        assert_eq!(
            draft.observe(1, 1, "en", "The train leaves at se", false),
            Some("The train leaves")
        );
        assert_eq!(
            draft.observe(1, 1, "en", "The train leaves at seven", false),
            Some("The train leaves")
        );
        assert_eq!(
            draft.observe(1, 1, "en", "The train leaves at seven.", true),
            Some("The train leaves at seven")
        );
    }

    #[test]
    fn candidate_does_not_end_in_an_unfinished_decimal() {
        let mut draft = DraftPrefix::default();
        assert_eq!(draft.observe(1, 1, "en", "It costs 1", false), None);
        assert_eq!(
            draft.observe(1, 1, "en", "It costs 1.5", false),
            Some("It costs")
        );
        assert_eq!(
            draft.observe(1, 1, "en", "It costs 1.5 euros", false),
            Some("It costs 1.5")
        );
    }

    #[test]
    fn korean_draft_omits_a_new_dependent_phrase_even_when_punctuated() {
        let mut draft = DraftPrefix::default();
        let prefix = "교전이 발발한 직후 영국은";
        assert_eq!(draft.observe(1, 1, "ko", prefix, false), None);
        assert_eq!(
            draft.observe(1, 1, "ko", "교전이 발발한 직후 영국은 독일에 대한", false),
            Some(prefix)
        );
        assert_eq!(
            draft.observe(1, 1, "ko", "교전이 발발한 직후 영국은 독일에 대한.", true),
            Some(prefix)
        );
    }

    #[test]
    fn japanese_skips_bare_subject_and_releases_a_stable_sentence() {
        let mut draft = DraftPrefix::default();
        assert_eq!(draft.observe(1, 1, "ja", "電", false), None);
        assert_eq!(draft.observe(1, 1, "ja", "電車が", false), None);
        assert_eq!(draft.observe(1, 1, "ja", "電車が。", true), None);
        assert_eq!(draft.observe(1, 1, "ja", "電車が来た。そ", false), None);
        assert_eq!(
            draft.observe(1, 1, "ja", "電車が来た。それから", false),
            Some("電車が来た。")
        );
    }

    #[test]
    fn a_punctuated_bare_topic_or_adverb_still_waits_for_more_speech() {
        let mut draft = DraftPrefix::default();
        for (segment, language, fragment, punctuated) in [
            (1, "ko", "보고서는", "보고서는."),
            (2, "ja", "本格的に", "本格的に。"),
        ] {
            assert_eq!(draft.observe(1, segment, language, fragment, false), None);
            assert_eq!(draft.observe(1, segment, language, punctuated, true), None);
        }
    }

    #[test]
    fn a_settled_preview_can_confirm_a_short_utterance() {
        let mut draft = DraftPrefix::default();
        assert_eq!(draft.observe(1, 1, "en", "Hello", false), None);
        assert_eq!(draft.observe(1, 1, "en", "Hello.", true), Some("Hello"));
        assert_eq!(draft.observe(1, 2, "ko", "안녕", false), None);
        assert_eq!(draft.observe(1, 2, "ko", "안녕!", true), Some("안녕"));
        assert_eq!(draft.observe(1, 3, "ja", "待て", false), None);
        assert_eq!(draft.observe(1, 3, "ja", "待て！", true), Some("待て"));
    }

    #[test]
    fn confirmations_do_not_cross_segments_sessions_or_languages() {
        let mut draft = DraftPrefix::default();
        for (session, segment, language) in [(1, 1, "en"), (1, 1, "de"), (1, 2, "de"), (2, 2, "de")]
        {
            assert_eq!(
                draft.observe(session, segment, language, "Guten Morgen.", true),
                None
            );
        }
        assert_eq!(
            draft.observe(2, 2, "de", "Guten Morgen.", true),
            Some("Guten Morgen.")
        );
        draft.clear();
        assert_eq!(draft.observe(2, 2, "de", "Guten Morgen.", true), None);
    }

    #[test]
    fn empty_input_does_not_confirm_or_preserve_a_hypothesis() {
        let mut draft = DraftPrefix::default();
        assert_eq!(draft.observe(1, 1, "en", "Hello.", false), None);
        assert_eq!(draft.observe(1, 1, "en", "", true), None);
        assert_eq!(draft.observe(1, 1, "en", "Hello.", true), None);
    }
}
