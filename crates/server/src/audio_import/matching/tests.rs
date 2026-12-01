use super::levenshtein::prefix_similarity;
use super::{MatchMethod, MatchOptions, TextMatch, TextProfile, compare_text, compare_transcript};

#[test]
fn edit_similarity_handles_exact_and_single_edit_text() {
    assert_eq!(prefix_similarity("same", "same"), 1.0);
    assert_eq!(prefix_similarity("same", "sane"), 0.75);
    let score = prefix_similarity("whereismrwhitefrom", "whereismrwitefrom");
    assert!(score > 0.8, "score={score}");
}

fn full(source: &str, observed: &str) -> TextMatch {
    compare_text(source, observed, MatchOptions::default())
}

fn assert_complete(source: &str, observed: &str) -> TextMatch {
    let source_profile = TextProfile::new(source);
    let observed_profile = TextProfile::new(observed);
    let result = compare_transcript(&source_profile, &observed_profile, MatchOptions::default());
    assert!(
        result.compatible,
        "{source:?} {source_profile:?} != {observed:?} {observed_profile:?}: {result:?}"
    );
    assert!(
        result.complete,
        "{source:?} {source_profile:?} != {observed:?} {observed_profile:?}: {result:?}"
    );
    result
}

#[test]
fn small_asr_errors_match_without_changing_the_original_transcript() {
    let cases = [
        ("Where is Mr White from?", "Where is mister Wite from?"),
        ("I don't think he's ready.", "I do not think he is ready."),
        (
            "At 7:00 a.m. a robot cooks breakfast.",
            "At seven AM a robot cooks breakfast.",
        ),
        ("She left at 7:30.", "She left at seven thirty."),
        ("你有六十秒钟的时间准备。", "你有60秒钟的时间准备。"),
        (
            "Around the end of the nineteenth century, new technology made it possible.",
            "Around the end of the 19th century, new technology made it possible.",
        ),
        (
            "I visited the countryside last August.",
            "I visited the country side last Augest.",
        ),
        (
            "Peter visited Yangshuo last August.",
            "Peter visited 杨朔 last August.",
        ),
        (
            "Peter visited Beijing last August.",
            "Peter visited 北京 last August.",
        ),
        (
            "你的复述可以这样开始：Peter visited Yangshuo ...",
            "你的复述可以这样开始。Peter visited 杨ang朔。",
        ),
        (
            "你将听到一篇短文，录音播放两遍。",
            "你将听到一篇短文，路音播放两遍。",
        ),
    ];
    for (source, observed) in cases {
        let result = assert_complete(source, observed);
        assert!(result.score >= 0.82, "{source:?}: {result:?}");
        let profile = TextProfile::new(observed);
        assert_eq!(profile.original, observed);
    }
}

#[test]
fn ellipsis_punctuation_does_not_affect_the_spoken_content() {
    let content = "下面你有60秒钟的时间准备，你的复述可以这样开始：Peter visited Yangshuo";
    for ellipsis in ["...", "……", "…", "", " . . . "] {
        let result = assert_complete(&format!("{content}{ellipsis}"), content);
        assert_eq!(result.score, 1.0);
    }
}

#[test]
fn numbers_negations_and_question_words_are_hard_compatibility_gates() {
    let cases = [
        ("下面你有60秒钟的时间准备。", "下面你有十五秒钟的时间准备。"),
        (
            "Please wait fifteen seconds before answering.",
            "Please wait fifty seconds before answering.",
        ),
        ("The price is 1.5 dollars.", "The price is 15 dollars."),
        (
            "The car can drive by itself.",
            "The car cannot drive by itself.",
        ),
        ("How does the man feel?", "Why does the man feel?"),
        ("你有60秒钟的时间准备。", "你没有60秒钟的时间准备。"),
        (
            "Around the end of the nineteenth century.",
            "Around the end of the seventeenth century.",
        ),
    ];
    for (source, observed) in cases {
        let result = full(source, observed);
        assert!(!result.compatible, "{source:?}: {result:?}");
        assert!(!result.complete, "{source:?}: {result:?}");
    }
}

#[test]
fn area_units_match_their_spoken_form_without_creating_a_second_number() {
    let source = "Mount Huangshan is a popular place of interest. It covers an area of 160 km2. It is in Anhui.";
    let observed = "Mount Huangshan is a popular place of interest. It covers an area of 160 square kilometers. It is in Anhui.";
    let result = assert_complete(source, observed);
    assert!(result.score >= 0.99);

    let source = TextProfile::new("面积160 km2的原因");
    let observed = TextProfile::new("面积160 square kilometers的原因");
    assert_eq!(source.numbers, ["160"]);
    let result = compare_transcript(&source, &observed, MatchOptions::default());
    assert!(result.compatible && result.complete);
}

#[test]
fn short_tail_mishearing_is_relaxed_only_at_an_announcement_boundary() {
    let source = "What do people think of Amy?";
    let observed = "what do people think of f";
    let strict = full(source, observed);
    assert!(!strict.complete, "{strict:?}");
    let relaxed = compare_text(
        source,
        observed,
        MatchOptions {
            closing_boundary: true,
            ..MatchOptions::default()
        },
    );
    assert!(relaxed.compatible && relaxed.complete);
}

#[test]
fn long_passage_tail_stays_strict_even_at_an_announcement_boundary() {
    let body = "Peter visited Yangshuo last August. He took a boat down the river and rode a bike in the countryside. What an unforgettable trip!";
    let spoken = body.rsplit_once(" What").unwrap().0;
    let result = compare_text(
        body,
        spoken,
        MatchOptions {
            closing_boundary: true,
            ..MatchOptions::default()
        },
    );
    assert!(!result.complete);
}

#[test]
fn a_long_correct_prefix_cannot_hide_a_missing_ending() {
    let body = "Peter visited Yangshuo last August. He took a boat down the river and rode a bike in the countryside.";
    let result = full(&format!("{body} What an unforgettable trip!"), body);
    assert!(!result.complete);
}

#[test]
fn a_sentence_opening_discourse_ordinal_is_not_a_quantity_change() {
    let body = "There were many activities to choose from. First, I took a boat down the river.";
    let result = assert_complete(body, &body.replace("First, ", ""));
    assert!(result.compatible);
}

#[test]
fn exact_spelling_outranks_a_pronunciation_only_match() {
    let observed = TextProfile::new("Peter visited Yangshuo last August.");
    let chinese = TextProfile::new("Peter visited 阳朔 last August.");
    let english = TextProfile::new("Peter visited Yangshuo last August.");
    let chinese_match = compare_transcript(&chinese, &observed, MatchOptions::default());
    let english_match = compare_transcript(&english, &observed, MatchOptions::default());
    assert_eq!(chinese_match.method, MatchMethod::Pronunciation);
    assert!(english_match.score > chinese_match.score);
    assert_eq!(english_match.score, 1.0);
    assert!(chinese_match.score <= 0.97);
}

#[test]
fn pinyin_channel_has_a_fixed_discount() {
    let result = assert_complete("阳朔", "yangshuo");
    assert_eq!(result.method, MatchMethod::Pronunciation);
    assert!((result.score - 0.97).abs() < f64::EPSILON);
}

#[test]
fn full_recognition_rejects_a_prefix_of_a_longer_passage() {
    let candidates = full(
        "Peter visited Yangshuo.",
        "Peter visited Yangshuo. He took a boat down the river and rode a bike.",
    );
    assert!(!candidates.complete);
}

#[test]
fn opening_recognition_allows_later_content_and_later_numbers() {
    let result = compare_text(
        "Peter visited Yangshuo. He took a boat down the river and rode a bike.",
        "Peter visited Yangshuo.",
        MatchOptions {
            opening: true,
            ..MatchOptions::default()
        },
    );
    assert!(result.compatible);
    assert_eq!(result.score, 1.0);
    assert!(!result.complete);

    let result = compare_text(
        "One night I had a dream. At 7 AM a robot cooked breakfast.",
        "One night I had a dream.",
        MatchOptions {
            opening: true,
            ..MatchOptions::default()
        },
    );
    assert!(result.compatible);
    assert_eq!(result.score, 1.0);
}

#[test]
fn empty_or_marker_only_recognition_never_matches_an_empty_prefix() {
    for transcript in ["", "...", "<|en|><|NEUTRAL|>"] {
        let result = compare_text(
            "Peter visited Yangshuo.",
            transcript,
            MatchOptions {
                opening: true,
                ..MatchOptions::default()
            },
        );
        assert_eq!(result.score, 0.0);
        assert!(!result.complete);
    }
}

#[test]
fn nfkc_case_and_contractions_share_one_canonical_form() {
    let result = assert_complete("ＤＯＮ’Ｔ stop.", "do not stop");
    assert_eq!(result.score, 1.0);
    assert_eq!(TextProfile::new("Ｃａｎ’ｔ").original, "Ｃａｎ’ｔ");
}

#[test]
fn independent_clock_numbers_are_not_merged_into_one_quantity() {
    let seven_thirty = TextProfile::new("seven thirty");
    let thirty_seven = TextProfile::new("thirty seven");
    assert_eq!(seven_thirty.numbers, ["7", "30"]);
    assert_eq!(thirty_seven.numbers, ["37"]);
    let result = compare_transcript(&seven_thirty, &thirty_seven, MatchOptions::default());
    assert!(!result.compatible);
}

#[test]
fn english_and_chinese_number_phrases_normalize_to_values() {
    assert_eq!(
        TextProfile::new("one hundred and twenty three").numbers,
        ["123"]
    );
    assert_eq!(TextProfile::new("two thousand five").numbers, ["2005"]);
    assert_eq!(TextProfile::new("九十九").numbers, ["99"]);
    assert_eq!(TextProfile::new("第２０篇").numbers, ["20"]);
}

#[test]
fn prefix_compatibility_rejects_changed_observed_facts_but_ignores_later_facts() {
    let source = TextProfile::new("There are four seasons. Do not forget the sixty second guide.");
    let valid = TextProfile::new("There are 4 seasons");
    let changed_number = TextProfile::new("There are 5 seasons");
    let changed_negation = TextProfile::new("There are four seasons. Do not forget");
    let later_negation = TextProfile::new("There are four seasons. Never forget");
    let options = MatchOptions {
        opening: true,
        ..MatchOptions::default()
    };
    assert!(compare_transcript(&source, &valid, options).compatible);
    assert!(!compare_transcript(&source, &changed_number, options).compatible);
    assert!(compare_transcript(&source, &changed_negation, options).compatible);
    assert!(!compare_transcript(&source, &later_negation, options).compatible);
}

#[test]
fn full_compatibility_requires_the_same_fact_sequences() {
    let source = TextProfile::new("There are four seasons. Do not forget.");
    let observed = TextProfile::new("There are four seasons.");
    let result = compare_transcript(&source, &observed, MatchOptions::default());
    assert!(!result.compatible);
    assert!(!result.complete);
}
