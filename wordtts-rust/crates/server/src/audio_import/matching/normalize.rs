use std::borrow::Cow;
use std::sync::LazyLock;

use pinyin::ToPinyin;
use regex::Regex;
use unicode_normalization::UnicodeNormalization;

use super::TextProfile;

const CONTRACTIONS: &[(&str, &str)] = &[
    ("can't", "can not"),
    ("cannot", "can not"),
    ("won't", "will not"),
    ("don't", "do not"),
    ("doesn't", "does not"),
    ("didn't", "did not"),
    ("isn't", "is not"),
    ("aren't", "are not"),
    ("wasn't", "was not"),
    ("weren't", "were not"),
    ("haven't", "have not"),
    ("hasn't", "has not"),
    ("hadn't", "had not"),
    ("couldn't", "could not"),
    ("wouldn't", "would not"),
    ("shouldn't", "should not"),
    ("i'm", "i am"),
    ("you're", "you are"),
    ("we're", "we are"),
    ("they're", "they are"),
    ("i've", "i have"),
    ("we've", "we have"),
    ("they've", "they have"),
    ("i'll", "i will"),
    ("you'll", "you will"),
    ("we'll", "we will"),
    ("they'll", "they will"),
    ("it's", "it is"),
    ("he's", "he is"),
    ("she's", "she is"),
    ("that's", "that is"),
    ("what's", "what is"),
    ("who's", "who is"),
    ("where's", "where is"),
];

const NUMBER_WORDS: &[&str] = &[
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    "eleven",
    "twelve",
    "thirteen",
    "fourteen",
    "fifteen",
    "sixteen",
    "seventeen",
    "eighteen",
    "nineteen",
    "twenty",
    "thirty",
    "forty",
    "fifty",
    "sixty",
    "seventy",
    "eighty",
    "ninety",
    "hundred",
    "thousand",
];

const ORDINALS: &[(&str, &str)] = &[
    ("first", "one"),
    ("second", "two"),
    ("third", "three"),
    ("fourth", "four"),
    ("fifth", "five"),
    ("sixth", "six"),
    ("seventh", "seven"),
    ("eighth", "eight"),
    ("ninth", "nine"),
    ("tenth", "ten"),
    ("eleventh", "eleven"),
    ("twelfth", "twelve"),
    ("thirteenth", "thirteen"),
    ("fourteenth", "fourteen"),
    ("fifteenth", "fifteen"),
    ("sixteenth", "sixteen"),
    ("seventeenth", "seventeen"),
    ("eighteenth", "eighteen"),
    ("nineteenth", "nineteen"),
    ("twentieth", "twenty"),
    ("thirtieth", "thirty"),
    ("fortieth", "forty"),
    ("fiftieth", "fifty"),
    ("sixtieth", "sixty"),
    ("seventieth", "seventy"),
    ("eightieth", "eighty"),
    ("ninetieth", "ninety"),
];

static SPECIAL_TAGS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<\|[^|]{1,64}\|>").unwrap());
static CONTRACTION: LazyLock<Regex> = LazyLock::new(|| {
    let words = CONTRACTIONS
        .iter()
        .map(|(word, _)| regex::escape(word))
        .collect::<Vec<_>>()
        .join("|");
    Regex::new(&format!(r"(?i)\b(?:{words})\b")).unwrap()
});
static TITLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(?:mister|missus|doctor)\b").unwrap());
static AREA_UNIT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(^|[^a-z])(km|cm|mm|dm|m)\s*2([^0-9a-z]|$)").unwrap());
static DISCOURSE_ORDINAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\b(?:first|second|third|next|then|last|finally)\b[\s"']*(?:[,.;!?]|$)"#)
        .unwrap()
});
static ENGLISH_ORDINAL: LazyLock<Regex> = LazyLock::new(|| {
    let words = ORDINALS
        .iter()
        .map(|(word, _)| regex::escape(word))
        .collect::<Vec<_>>()
        .join("|");
    Regex::new(&format!(r"(?i)\b(?:{words})\b")).unwrap()
});
static DIGIT_ORDINAL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(\d+)(?:st|nd|rd|th)\b").unwrap());
static ENGLISH_NUMBER: LazyLock<Regex> = LazyLock::new(|| {
    let words = NUMBER_WORDS.join("|");
    Regex::new(&format!(
        r"(?i)\b(?:{words})(?:[\s-]+(?:and[\s-]+)?(?:{words}))*\b"
    ))
    .unwrap()
});
static CHINESE_NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[零〇一二两三四五六七八九十百千万]+").unwrap());
static WHOLE_HOUR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(\d{1,2}):00\b").unwrap());
static OCLOCK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\bo'?clock\b").unwrap());
static NUMERIC_VALUES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+(?:\.\d+)?").unwrap());
static NEGATIONS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(?:not|no|never|neither|without)\b|[不没未无]").unwrap());
static QUESTIONS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(?:who|what|when|where|why|how|which|whose)\b").unwrap());

pub(super) fn profile(raw: String) -> TextProfile {
    let normalized = normalize_base(&raw);
    let number_source = DISCOURSE_ORDINAL.replace_all(&normalized, " ");
    let canonical_text = normalize_numbers(&normalized);
    let canonical = compact(&canonical_text);
    let phonetic = canonical
        .chars()
        .map(|character| {
            character
                .to_pinyin()
                .map_or_else(|| character.to_string(), |value| value.plain().to_string())
        })
        .collect::<String>();
    let number_text = normalize_numbers(&number_source);
    TextProfile {
        original: raw,
        text: canonical,
        phonetic,
        numbers: captures(&NUMERIC_VALUES, &number_text),
        negations: captures(&NEGATIONS, &canonical_text),
        questions: captures(&QUESTIONS, &canonical_text),
    }
}

fn normalize_base(raw: &str) -> String {
    let normalized = raw.nfkc().collect::<String>().replace(['’', '‘'], "'");
    let normalized = SPECIAL_TAGS.replace_all(&normalized, "");
    let normalized = CONTRACTION.replace_all(&normalized, |captures: &regex::Captures<'_>| {
        let word = captures[0].to_lowercase();
        CONTRACTIONS
            .iter()
            .find_map(|(source, target)| (*source == word).then_some(*target))
            .unwrap_or("")
    });
    let normalized = TITLE.replace_all(
        &normalized,
        |captures: &regex::Captures<'_>| match captures[0].to_lowercase().as_str() {
            "mister" => "mr",
            "missus" => "mrs",
            "doctor" => "dr",
            _ => "",
        },
    );
    let normalized = AREA_UNIT.replace_all(&normalized, |captures: &regex::Captures<'_>| {
        let unit = captures[2].to_lowercase();
        let spoken = match unit.as_str() {
            "km" => "square kilometers",
            "cm" => "square centimeters",
            "mm" => "square millimeters",
            "dm" => "square decimeters",
            "m" => "square meters",
            _ => "",
        };
        format!("{} {} {}", &captures[1], spoken, &captures[3])
    });
    normalized
        .to_lowercase()
        .replace('ß', "ss")
        .replace('ſ', "s")
}

fn normalize_numbers(text: &str) -> String {
    let text = ENGLISH_ORDINAL.replace_all(text, |captures: &regex::Captures<'_>| {
        let word = captures[0].to_lowercase();
        ORDINALS
            .iter()
            .find_map(|(source, target)| (*source == word).then_some(*target))
            .unwrap_or("")
    });
    let text = DIGIT_ORDINAL.replace_all(&text, "$1");
    let text = ENGLISH_NUMBER.replace_all(&text, |captures: &regex::Captures<'_>| {
        Cow::Owned(english_number(&captures[0]))
    });
    let text = CHINESE_NUMBER.replace_all(&text, |captures: &regex::Captures<'_>| {
        Cow::Owned(chinese_number(&captures[0]))
    });
    let text = WHOLE_HOUR.replace_all(&text, "$1");
    OCLOCK.replace_all(&text, "").into_owned()
}

fn english_number(text: &str) -> String {
    let words = text
        .split(|character: char| !character.is_ascii_alphabetic())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>();
    if words.len() > 1 && words.iter().all(|word| english_value(word).is_some()) {
        let first = english_value(&words[0]).unwrap_or(0);
        let second = english_value(&words[1]).unwrap_or(0);
        if words.len() == 2 && first >= 20 && first.is_multiple_of(10) && second < 10 {
            return (first + second).to_string();
        }
        return words
            .iter()
            .map(|word| english_value(word).unwrap_or(0).to_string())
            .collect::<Vec<_>>()
            .join(" ");
    }
    let mut total = 0_u64;
    let mut current = 0_u64;
    for word in words {
        if let Some(value) = english_value(&word) {
            current += u64::from(value);
        } else if word == "hundred" {
            current = current.max(1) * 100;
        } else if word == "thousand" {
            total += current.max(1) * 1000;
            current = 0;
        }
    }
    (total + current).to_string()
}

fn english_value(word: &str) -> Option<u8> {
    let value = match word {
        "zero" => 0,
        "one" => 1,
        "two" => 2,
        "three" => 3,
        "four" => 4,
        "five" => 5,
        "six" => 6,
        "seven" => 7,
        "eight" => 8,
        "nine" => 9,
        "ten" => 10,
        "eleven" => 11,
        "twelve" => 12,
        "thirteen" => 13,
        "fourteen" => 14,
        "fifteen" => 15,
        "sixteen" => 16,
        "seventeen" => 17,
        "eighteen" => 18,
        "nineteen" => 19,
        "twenty" => 20,
        "thirty" => 30,
        "forty" => 40,
        "fifty" => 50,
        "sixty" => 60,
        "seventy" => 70,
        "eighty" => 80,
        "ninety" => 90,
        _ => return None,
    };
    Some(value)
}

pub(super) fn chinese_number(text: &str) -> String {
    if !text
        .chars()
        .any(|character| matches!(character, '十' | '百' | '千' | '万'))
    {
        return text
            .chars()
            .map(|character| match character {
                '零' | '〇' => '0',
                '一' => '1',
                '二' | '两' => '2',
                '三' => '3',
                '四' => '4',
                '五' => '5',
                '六' => '6',
                '七' => '7',
                '八' => '8',
                '九' => '9',
                _ => character,
            })
            .collect();
    }
    let mut total = 0_u64;
    let mut section = 0_u64;
    let mut digit = 0_u64;
    for character in text.chars() {
        match character {
            '零' | '〇' => digit = 0,
            '一' => digit = 1,
            '二' | '两' => digit = 2,
            '三' => digit = 3,
            '四' => digit = 4,
            '五' => digit = 5,
            '六' => digit = 6,
            '七' => digit = 7,
            '八' => digit = 8,
            '九' => digit = 9,
            '万' => {
                total += (section + digit).max(1) * 10_000;
                section = 0;
                digit = 0;
            }
            '十' => {
                section += digit.max(1) * 10;
                digit = 0;
            }
            '百' => {
                section += digit.max(1) * 100;
                digit = 0;
            }
            '千' => {
                section += digit.max(1) * 1000;
                digit = 0;
            }
            _ => {}
        }
    }
    (total + section + digit).to_string()
}

fn compact(text: &str) -> String {
    text.chars()
        .filter(|character| character.is_alphanumeric())
        .collect()
}

fn captures(regex: &Regex, text: &str) -> Vec<String> {
    regex
        .find_iter(text)
        .map(|value| value.as_str().to_lowercase())
        .collect()
}
