use std::sync::LazyLock;

use regex::Regex;
use unicode_normalization::UnicodeNormalization;

use super::super::matching::chinese_number;

const NUMBERS: &[&str] = &[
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
];

pub(super) fn han_count(text: &str) -> usize {
    text.chars().filter(|&character| {
        matches!(character, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}')
    }).count()
}

pub(super) fn looks_english(text: &str) -> bool {
    let latin = text.bytes().filter(u8::is_ascii_alphabetic).count();
    let letters = text
        .chars()
        .filter(|character| character.is_alphabetic())
        .count();
    latin > 0 && latin * 5 >= letters * 3
}

pub(super) fn ordinal(text: &str) -> Option<u16> {
    let normalized = text.nfkc().collect::<String>().to_ascii_lowercase();
    if !normalized.is_ascii() || normalized.trim_end().ends_with('、') {
        return None;
    }
    let token = normalized.trim_matches(|character: char| {
        character.is_ascii_whitespace() || character.is_ascii_punctuation()
    });
    let digit_token = ["st", "nd", "rd", "th"]
        .into_iter()
        .find_map(|suffix| {
            token
                .strip_suffix(suffix)
                .filter(|digits| digits.bytes().all(|b| b.is_ascii_digit()))
        })
        .unwrap_or(token);
    if let Ok(number) = digit_token.parse::<u16>() {
        return (1..=20).contains(&number).then_some(number);
    }
    let word = token.trim_end_matches(|character: char| character.is_ascii_digit());
    let direct = NUMBERS.iter().position(|&value| value == word);
    let truncated = || {
        let mut matching = NUMBERS.iter().enumerate().filter(|(_, number)| {
            word.len() > 3 && number.len() == word.len() + 1 && number.starts_with(word)
        });
        let (index, _) = matching.next()?;
        matching.next().is_none().then_some(index)
    };
    direct.or_else(truncated).map(|index| (index + 1) as u16)
}

static QUESTION_CUE: LazyLock<Regex> = LazyLock::new(|| {
    let number = r"(?:[0-9]{1,3}|[一二两三四五六七八九]?十[一二两三四五六七八九]?|[零〇一二两三四五六七八九])";
    Regex::new(&format!(
        r"第\s*(?P<numbers>{number}(?:\s*[至~到—–\-、,，和及]\s*第?\s*{number})*)\s*[一二两三四五六七八九十]*个?问题"
    )).unwrap()
});

pub(super) fn question_numbers(text: &str) -> Option<Vec<u16>> {
    let normalized = text.nfkc().collect::<String>();
    let captures = QUESTION_CUE.captures(&normalized)?;
    let list = captures.name("numbers")?.as_str();
    let numbers = list
        .split(['至', '~', '到', '—', '–', '-', '、', ',', '，', '和', '及'])
        .map(|token| {
            chinese_number(token.trim().trim_start_matches('第').trim())
                .parse()
                .ok()
        })
        .collect::<Option<Vec<u16>>>()?;
    if let [first, last] = numbers.as_slice()
        && list.contains(['至', '~', '到', '—', '–', '-'])
    {
        return (first <= last).then(|| (*first..=*last).collect());
    }
    Some(numbers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_isolated_number_tokens_are_markers() {
        assert_eq!(ordinal("ten0,"), Some(10));
        assert_eq!(ordinal("thre"), Some(3));
        assert_eq!(ordinal("１２th"), Some(12));
        assert_eq!(ordinal("one night"), None);
        assert_eq!(ordinal("3、"), None);
        assert_eq!(ordinal("night"), None);
    }

    #[test]
    fn reads_ranges_and_lists_of_questions_from_announcements() {
        assert_eq!(
            question_numbers("听第2段对话，回答第3、4两个问题。"),
            Some(vec![3, 4])
        );
        assert_eq!(
            question_numbers("请根据所听内容回答第7～10四个问题。"),
            Some(vec![7, 8, 9, 10])
        );
        assert_eq!(question_numbers("回答第七个问题"), Some(vec![7]));
        assert_eq!(question_numbers("听第四段对话"), None);
    }
}
