use crate::endpoint::dependent_tail;

const DRAFT_MARKS: [char; 10] = ['。', '！', '？', '!', '?', '、', '，', ',', '；', ';'];
const ANCHOR_DRIFT_CHARS: usize = 24;

#[derive(Default)]
pub(crate) struct EarlySentences {
    window: (u64, u64),
    extra_rows: u64,
    previous: Option<(String, String)>,
    committed: Option<CommittedSentence>,
}

struct CommittedSentence {
    language: String,
    text: String,
    next_start: Option<String>,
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
        let tail = self.exact_remaining(language, text)?;
        let previous_tail = self.exact_remaining(language, &previous);
        if let Some(committed) = &mut self.committed
            && committed.next_start.is_none()
            && let Some(previous_tail) = previous_tail
        {
            // The draft that closed the previous sentence may only have caught the first syllables.
            committed.next_start = shared_draft_anchor(language, tail, previous_tail);
        }
        let offset = text.len() - tail.len();
        let end = sentence_boundary(tail, language, |end| {
            previous
                .strip_prefix(&text[..offset + end])
                .is_some_and(has_next_sentence)
        })?;
        let row = self.row();
        let full_end = offset + end;
        self.committed = Some(CommittedSentence {
            language: language.into(),
            text: text[..full_end].into(),
            next_start: shared_draft_anchor(language, &text[full_end..], &previous[full_end..]),
        });
        self.extra_rows += 1;
        Some((row, &tail[..end]))
    }

    pub(crate) fn remaining<'a>(
        &self,
        language: &str,
        text: &'a str,
        final_result: bool,
    ) -> Option<&'a str> {
        if let Some(tail) = self.exact_remaining(language, text) {
            return Some(tail);
        }
        // Only drafts use the next-sentence anchor. An ASR rewrite still reaches the final intact.
        if final_result {
            return Some(text);
        }
        let committed = self.committed.as_ref()?;
        let anchor = committed.next_start.as_deref()?;
        if committed.language != language || !text.contains(anchor) {
            return None;
        }
        let mut matches = 0;
        let end = sentence_boundary(text, language, |end| {
            let found = starts_with_anchor(language, text[end..].trim_start(), anchor);
            matches += usize::from(found);
            found
        })?;
        // Repeated openings or a distant boundary could skip some of the unsent speech.
        let drift = text[..end]
            .chars()
            .count()
            .abs_diff(committed.text.chars().count());
        (matches == 1 && drift <= ANCHOR_DRIFT_CHARS).then(|| text[end..].trim_start())
    }

    fn exact_remaining<'a>(&self, language: &str, text: &'a str) -> Option<&'a str> {
        let Some(committed) = &self.committed else {
            return Some(text);
        };
        let prefix = without_end_marks(&committed.text);
        let head = text.get(..prefix.len())?;
        let rest = &text[prefix.len()..];
        // Permit a cosmetic terminal mark change, but never consume part of a revised word.
        (committed.language == language
            && head.eq_ignore_ascii_case(prefix)
            && (unspaced_language(language) || rest.chars().next().is_none_or(|ch| !word_char(ch))))
        .then(|| {
            rest.trim_start_matches(|ch: char| {
                ch.is_whitespace() || ".?!,;:。？！、，；：…".contains(ch)
            })
        })
    }
}

fn unspaced_language(language: &str) -> bool {
    matches!(language, "zh" | "yue" | "ja" | "th")
}

fn word_char(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '\'' | '’' | '-')
}

fn draft_anchor<'a>(language: &str, text: &'a str) -> Option<&'a str> {
    // Both settled decodes must include the same recognizable start of the next sentence.
    if unspaced_language(language) {
        let (index, ch) = text
            .char_indices()
            .take_while(|(_, ch)| ch.is_alphanumeric())
            .nth(5)?;
        return Some(&text[..index + ch.len_utf8()]);
    }
    let mut tail = text;
    for _ in 0..3 {
        tail = tail.trim_start();
        let end = tail.find(|ch| !word_char(ch)).unwrap_or(tail.len());
        if end == 0 {
            return None;
        }
        tail = &tail[end..];
    }
    Some(&text[..text.len() - tail.len()])
}

fn starts_with_anchor(language: &str, text: &str, anchor: &str) -> bool {
    text.strip_prefix(anchor).is_some_and(|rest| {
        unspaced_language(language) || rest.chars().next().is_none_or(|ch| !word_char(ch))
    })
}

fn shared_draft_anchor(language: &str, current: &str, previous: &str) -> Option<String> {
    draft_anchor(language, current.trim_start())
        .filter(|anchor| starts_with_anchor(language, previous.trim_start(), anchor))
        .map(str::to_owned)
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
            // Clause punctuation can release a translation draft while an unspaced sentence continues.
            through_draft_boundary(shared)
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
        let complete_punctuation = if unspaced {
            prefix.ends_with(DRAFT_MARKS)
        } else {
            prefix.ends_with(['。', '！', '？', '!', '?'])
        };
        (letters >= 2 && (units >= 2 || (standalone && (last_confirmed || complete_punctuation))))
            .then_some(prefix)
    }
}

fn without_end_marks(value: &str) -> &str {
    value.trim_end_matches(|ch: char| ch.is_whitespace() || ".?!,;:。？！、，；：…".contains(ch))
}

fn through_draft_boundary(text: &str) -> &str {
    text.rmatch_indices(DRAFT_MARKS)
        // An ASCII comma after a digit may be inside a number.
        .find(|&(index, mark)| {
            mark != "," || !text[..index].ends_with(|ch: char| ch.is_ascii_digit())
        })
        .map_or("", |(index, mark)| &text[..index + mark.len()])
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
            prefix = through_draft_boundary(body);
            continue;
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
    fn a_rewritten_early_sentence_does_not_pause_the_following_draft() {
        let mut sentences = EarlySentences::default();
        sentences.start(1, 1);
        let first = "此次地震没有达到六点五级。";
        assert_eq!(
            sentences.confirm("zh", &format!("{first}我们用植物做防。")),
            None
        );
        assert_eq!(
            sentences.confirm("zh", &format!("{first}我们用植物做房子，用植物做衣服。")),
            Some((1, first))
        );
        let tail = "我们用植物做房子，用植物做衣服，我们吃的大部分。";
        let revised = format!("此次地震没有达到6.5级。{tail}");
        assert_eq!(sentences.remaining("zh", &revised, false), Some(tail));
        assert_eq!(
            sentences.remaining("zh", &revised, true),
            Some(revised.as_str())
        );
        assert_eq!(sentences.confirm("zh", &revised), None);
        assert_eq!(sentences.row(), 2);
    }

    #[test]
    fn a_fallback_draft_anchor_needs_one_nearby_sentence_start() {
        let mut sentences = EarlySentences::default();
        sentences.start(1, 1);
        sentences.confirm("en", "The meeting starts at six. The next speaker has");
        sentences.confirm(
            "en",
            "The meeting starts at six. The next speaker has joined.",
        );
        let value = "The meeting starts at seven. The next speaker is giving an update";
        assert_eq!(
            sentences.remaining("en", value, false),
            Some("The next speaker is giving an update")
        );
        for value in [
            "The meeting starts at seven, the next speaker is giving an update",
            "The briefing has ended. The next speakerphone is broken.",
            "The briefing has ended. The next speaker is ready. The next speaker will wait.",
            "The meeting was postponed several times because of other things. The next speaker is ready.",
        ] {
            assert_eq!(sentences.remaining("en", value, false), None, "{value}");
        }
    }

    #[test]
    fn an_unspaced_long_sentence_publishes_a_stable_clause_as_a_draft() {
        let mut draft = DraftPrefix::default();
        assert_eq!(
            draft.observe(1, 2, "ja", "準備ができたら、順番", false),
            None
        );
        assert_eq!(
            draft.observe(1, 2, "ja", "準備ができたら、手順を確認して", false),
            Some("準備ができたら、")
        );
    }

    #[test]
    fn a_short_opening_can_establish_a_draft_anchor_after_the_early_final() {
        let mut sentences = EarlySentences::default();
        sentences.start(1, 1);
        sentences.confirm("ja", "お知らせです。まず");
        assert_eq!(
            sentences.confirm("ja", "お知らせです。まずは"),
            Some((1, "お知らせです。"))
        );
        let revised = "ご連絡です。まずは手順を確認してください";
        assert_eq!(sentences.remaining("ja", revised, false), None);
        sentences.confirm("ja", "お知らせです。まずは手順を確認");
        assert_eq!(sentences.remaining("ja", revised, false), None);
        sentences.confirm("ja", "お知らせです。まずは手順を確認して");
        assert_eq!(
            sentences.remaining("ja", revised, false),
            Some("まずは手順を確認してください")
        );
    }

    #[test]
    fn an_incomplete_clause_can_fall_back_to_a_stable_earlier_comma() {
        let mut draft = DraftPrefix::default();
        assert_eq!(
            draft.observe(1, 2, "ja", "準備ができたら、駅に、順番", false),
            None
        );
        assert_eq!(
            draft.observe(1, 2, "ja", "準備ができたら、駅に、手順を確認して", false),
            Some("準備ができたら、")
        );
    }

    #[test]
    fn a_draft_skips_multiple_dependent_fragments_after_a_clause() {
        let mut draft = DraftPrefix::default();
        assert_eq!(
            draft.observe(1, 2, "ja", "準備ができたら、私は、駅に、順番", false),
            None
        );
        assert_eq!(
            draft.observe(
                1,
                2,
                "ja",
                "準備ができたら、私は、駅に、手順を確認して",
                false
            ),
            Some("準備ができたら、")
        );
    }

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
