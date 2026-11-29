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
    use super::DraftPrefix;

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
