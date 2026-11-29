#[derive(Default)]
pub(crate) struct UnfinishedDraft {
    previous: Option<(u64, u64, String, String)>,
}

impl UnfinishedDraft {
    pub(crate) fn observe(
        &mut self,
        session: u64,
        segment: u64,
        language: &str,
        text: &str,
    ) -> bool {
        // Callers provide settled hypotheses from distinct preview windows.
        // Match a short tail so earlier ASR corrections cannot confirm a different ending.
        let next = dependent_tail(language, text)
            .map(|tail| (session, segment, language.to_owned(), tail));
        let confirmed = next.is_some() && next == self.previous;
        self.previous = next;
        confirmed
    }

    pub(crate) fn clear(&mut self) {
        self.previous = None;
    }
}

pub(crate) fn dependent_tail(language: &str, text: &str) -> Option<String> {
    let text = text.trim_end();
    if text.ends_with(['?', '!', '？', '！']) {
        return None;
    }
    // A preview decode can add a period to an otherwise dependent phrase.
    let body =
        text.trim_end_matches(|ch: char| ch.is_whitespace() || ".。,、，;；:：".contains(ch));
    if matches!(language, "en" | "ko") {
        let mut words = body.split_whitespace().rev();
        let last = words.next()?.to_ascii_lowercase();
        let dependent = if language == "en" {
            matches!(
                last.as_str(),
                "a" | "an" | "the" | "and" | "or" | "but" | "because" | "although" | "unless"
            )
        } else {
            matches!(last.as_str(), "왜냐하면" | "만약" | "비록")
        };
        return dependent.then(|| {
            let previous = words.next().unwrap_or("").to_ascii_lowercase();
            format!("{previous} {last}")
        });
    }
    let endings: &[&str] = match language {
        "ja" => &[
            "ので",
            "ために",
            "なければ",
            "であれば",
            "にもかかわらず",
            "しかし",
            "ただし",
            "ところが",
        ],
        "zh" => &["因为", "如果", "虽然", "除非", "之所以", "但是"],
        _ => return None,
    };
    endings
        .iter()
        .any(|ending| body.ends_with(ending))
        .then(|| {
            let tail_start = body
                .char_indices()
                .rev()
                .nth(7)
                .map_or(0, |(index, _)| index);
            body[tail_start..].to_owned()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dependent_ending_needs_two_settled_drafts() {
        let mut draft = UnfinishedDraft::default();
        assert!(!draft.observe(1, 1, "en", "I was looking at the"));
        assert!(draft.observe(1, 1, "en", "I was looking at the."));
        assert!(!draft.observe(1, 1, "en", "I was looking at the window."));
        assert!(!draft.observe(1, 1, "en", "I was looking at the"));
    }

    #[test]
    fn a_dependent_tail_is_not_a_prefix_of_a_complete_word_or_question() {
        let mut draft = UnfinishedDraft::default();
        for text in ["I liked the orchestra.", "And?", "Who was that?", "theorem"] {
            assert!(!draft.observe(1, 1, "en", text));
            assert!(!draft.observe(1, 1, "en", text));
        }
    }

    #[test]
    fn incomplete_japanese_and_chinese_drafts_still_require_stability() {
        let mut draft = UnfinishedDraft::default();
        for (language, unfinished, finished) in [
            (
                "ja",
                "電車が遅れているので。",
                "電車が遅れているので待ちます。",
            ),
            ("zh", "今天很忙，因为", "今天很忙，因为要交报告。"),
            (
                "ko",
                "좀 늦었어 왜냐하면",
                "좀 늦었어 왜냐하면 일이 많았어.",
            ),
        ] {
            assert!(!draft.observe(1, 1, language, unfinished));
            assert!(draft.observe(1, 1, language, unfinished));
            assert!(!draft.observe(1, 1, language, finished));
            assert!(!draft.observe(1, 1, language, finished));
        }
    }

    #[test]
    fn confirmation_cannot_cross_segment_session_language_or_reset() {
        let mut draft = UnfinishedDraft::default();
        assert!(!draft.observe(1, 1, "en", "I was looking at the"));
        assert!(!draft.observe(1, 2, "en", "I was looking at the"));
        assert!(!draft.observe(2, 2, "en", "I was looking at the"));
        assert!(draft.observe(2, 2, "en", "I was looking at the"));
        assert!(!draft.observe(2, 2, "de", "I was looking at the"));
        assert!(!draft.observe(2, 2, "en", "I was looking at the"));
        draft.clear();
        assert!(!draft.observe(2, 2, "en", "I was looking at the"));
        assert!(draft.observe(2, 2, "en", "I was looking at the"));
    }
}
