use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use regex::Regex;
use wordtts_protocol::{ReviewParagraph, VoiceRole, speaker_key};

use super::{Evidence, identity, introduction, label, noun_gender};

pub(in crate::automation::suggestions::voice) fn collect<'a>(
    paragraphs: &[ReviewParagraph],
    speakers: impl IntoIterator<Item = &'a str>,
) -> BTreeMap<String, Evidence> {
    let speakers = Speakers::new(speakers);
    let mut evidence = BTreeMap::<String, Evidence>::new();
    for line in paragraphs
        .iter()
        .flat_map(|paragraph| paragraph.text.lines())
    {
        let mut cast_list = false;
        for sentence in sentences(line) {
            let sentence = sentence.trim();
            let heading = cast_heading(sentence);
            let is_cast = cast_list || heading.is_some();
            cast_list = is_cast && sentence.ends_with([';', '；']);
            if sentence.ends_with(['?', '？']) {
                continue;
            }
            let statement = heading
                .unwrap_or(sentence)
                .trim_end_matches(['。', '！', '!', '.', ';', '；'])
                .trim();
            if let Some(entries) = declaration_list(statement, is_cast) {
                for (name, gender) in entries {
                    if let Some(name) = speakers.resolve(name) {
                        evidence.entry(name.to_owned()).or_default().record(gender);
                    }
                }
                continue;
            }
            let statement = strip_attribution_prefix(statement);
            let decision = is_cast
                .then(|| cast_entry(statement, &speakers))
                .flatten()
                .or_else(|| attribution(statement, &speakers));
            if let Some((name, gender)) = decision {
                evidence.entry(name.to_owned()).or_default().record(gender);
            }
        }
    }
    evidence
}

fn strip_attribution_prefix(statement: &str) -> &str {
    static CONFIRMED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:(?:针对)?(?:本次|本篇|本稿)(?:配音|录音)\s*[,，:：]\s*)?用户确认\s*")
            .unwrap()
    });
    CONFIRMED
        .find(statement)
        .map(|prefix| &statement[prefix.end()..])
        .or_else(|| statement.strip_prefix("角色"))
        .or_else(|| statement.strip_prefix("说话人"))
        .unwrap_or(statement)
        .trim_start_matches([' ', ':', '：'])
}

struct Speakers {
    full_names: BTreeMap<String, Option<String>>,
    given_names: BTreeMap<String, Option<String>>,
}

impl Speakers {
    fn new(names: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        let mut index = Self {
            full_names: BTreeMap::new(),
            given_names: BTreeMap::new(),
        };
        for key in names
            .into_iter()
            .map(|name| speaker_key(name.as_ref()))
            .collect::<BTreeSet<_>>()
        {
            let name = key.replace('’', "'");
            index
                .full_names
                .entry(name.clone())
                .and_modify(|name| *name = None)
                .or_insert_with(|| Some(key.clone()));
            if let Some(first) = name.split_whitespace().next()
                && first
                    .chars()
                    .all(|ch| ch.is_ascii_alphabetic() || ch == '-')
            {
                index
                    .given_names
                    .entry(first.to_owned())
                    .and_modify(|name| *name = None)
                    .or_insert_with(|| Some(key));
            }
        }
        index
    }

    fn resolve(&self, name: &str) -> Option<&str> {
        let name = speaker_key(&name.replace('’', "'"));
        // A short reference is ambiguous if the manuscript has more than one such given name.
        self.given_names
            .get(&name)
            .or_else(|| self.full_names.get(&name))
            .and_then(Option::as_deref)
    }
}

fn cast_heading(sentence: &str) -> Option<&str> {
    static PREFIX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)^(?:(?:录音角色|配音角色|说话人|角色|角色描述|角色分配|人物|人物分工|",
            r"role assignments?|character assignments?|column headings)\s*[:：]\s*|",
            r"(?:演员表|角色表)\s*(?:列出|写着|写明|写|注明|标注|[:：])?\s*|",
            r"(?:the\s+)?cast(?:\s+list)?(?:\s+says)?(?:\s*[:：]\s*|\s+)|case\s+notes\s+say\s*[:：]\s*)",
        )).unwrap()
    });
    let heading = PREFIX.find(sentence)?;
    Some(&sentence[heading.end()..])
}

fn cast_entry<'a>(text: &str, speakers: &'a Speakers) -> Option<(&'a str, VoiceRole)> {
    static PARENTHESIS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^([^（(]{1,60})[（(]([^）)]{1,60})[）)](?:\s*[—–-]\s*.*|\s*)$").unwrap()
    });
    static DESCRIPTION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"^用[“"]([^”"]{1,60})[”"]\s*描述([^，、]{1,60})$"#).unwrap());
    if let Some(parts) = PARENTHESIS.captures(text) {
        if let (Some(role), Some(gender)) = (speakers.resolve(&parts[1]), noun_gender(&parts[2])) {
            return Some((role, gender));
        }
        return Some((speakers.resolve(&parts[2])?, label(&parts[1])?));
    }
    if let Some(parts) = DESCRIPTION.captures(text) {
        return Some((speakers.resolve(&parts[2])?, identity(&parts[1])?));
    }
    let gender = label(text)?;
    let name = text
        .split_once(char::is_whitespace)
        .filter(|(title, _)| label(title).is_some())
        .map_or(text, |(_, name)| name);
    Some((
        speakers.resolve(text).or_else(|| speakers.resolve(name))?,
        gender,
    ))
}

fn relation(text: &str) -> Option<(&str, VoiceRole)> {
    static RELATION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)^(?P<name>[\p{L}\p{M}][\p{L}\p{M} .’'\-]{0,59}?)\s*",
            r"(?:\s+(?:is|was)\s+(?:(?:identified|described|listed)\s+in\s+the\s+cast\s+as\s+)?|",
            r"自称是|出场时被介绍为|(?:的角色\s*)?是|[=＝]{3,})\s*(?P<identity>.+)$",
        ))
        .unwrap()
    });
    let relation = RELATION.captures(text)?;
    let name = relation.name("name")?.as_str();
    Some((name, identity(&relation["identity"])?))
}

fn declaration_list(text: &str, is_cast: bool) -> Option<Vec<(&str, VoiceRole)>> {
    static TABLE_HEADING: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)^(?:(?:the\s+)?column headings(?:\s+(?:are unchanged|stayed attached|are as follows))?",
            r"|role assignments?|character assignments?|角色分配|人物分工)$",
        ))
        .unwrap()
    });
    if text.contains(['"', '“', '”', '「', '」']) {
        return None;
    }
    let body = if is_cast {
        text
    } else {
        let (lead, body) = text.split_once([':', '：'])?;
        let heading = lead.rsplit([',', '，']).next()?.trim();
        let lead = lead.trim().to_ascii_lowercase();
        if ["if ", "假设", "如果"]
            .iter()
            .any(|condition| lead.starts_with(condition))
            || !TABLE_HEADING.is_match(heading)
        {
            return None;
        }
        body
    };
    // A comma can introduce another description of the same person. Split only complete assignments.
    let entries = body
        .split([',', '，', '、'])
        .map(|clause| relation(clause.trim()))
        .collect::<Option<Vec<_>>>()?;
    (entries.len() > 1).then_some(entries)
}

fn attributed_introduction(text: &str) -> Option<(&str, VoiceRole)> {
    static ATTRIBUTION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)^(?P<name>[\p{L}\p{M}][\p{L}\p{M} .’'\-]{0,59}?)\s*",
            r"(?:(?:先|随后)?(?:自我介绍|(?:说明|介绍)(?:了)?自己的身份)|",
            r"\s+(?:tells|told)\s+(?:me|us|them|him|her|everyone|",
            r"(?:the|his|her|their)\s+(?:class|group|audience|teacher|classmates?|friends?|family)))\s*[,，:：]\s*$",
        ))
        .unwrap()
    });
    let (start, opening) = text
        .char_indices()
        .find(|(_, c)| matches!(c, '"' | '“' | '「'))?;
    let closing = match opening {
        '“' => '”',
        '「' => '」',
        _ => '"',
    };
    let prefix = ATTRIBUTION.captures(&text[..start])?;
    let quote = text[start + opening.len_utf8()..].strip_suffix(closing)?;
    if quote.contains(['"', '“', '”', '「', '」']) {
        return None;
    }
    Some((prefix.name("name")?.as_str(), introduction(quote).next()?))
}

fn named_identity(text: &str) -> Option<(&str, VoiceRole)> {
    static REVERSED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)^(?:the|a)\s+(?P<role>[a-z]+)",
            r"(?:\s+(?:in|from)\s+(?:the\s+)?(?:(?:first|second|third|last)\s+)?",
            r"(?:story|dialogue|scene|play|exercise|recording)(?:\s+[0-9]+)?)?",
            r"\s+(?:is|was)\s+(?P<name>[\p{L}\p{M}][\p{L}\p{M} .’'\-]{0,59})$",
        ))
        .unwrap()
    });
    let relation = REVERSED.captures(text)?;
    Some((
        relation.name("name")?.as_str(),
        noun_gender(&relation["role"])?,
    ))
}

fn attribution<'a>(text: &str, speakers: &'a Speakers) -> Option<(&'a str, VoiceRole)> {
    if let Some((name, gender)) = attributed_introduction(text) {
        return Some((speakers.resolve(name)?, gender));
    }
    if let Some((name, quote)) = text.split_once("自我介绍").and_then(|(name, rest)| {
        Some((
            speakers.resolve(name)?,
            rest.trim_start().strip_prefix([':', '：'])?,
        ))
    }) {
        return Some((name, introduction(quote).next()?));
    }
    if let Some((description, name)) = text.split_once("名叫").or_else(|| text.split_once("名为"))
    {
        return Some((speakers.resolve(name)?, identity(description)?));
    }
    let (name, gender) = relation(text).or_else(|| named_identity(text))?;
    Some((speakers.resolve(name)?, gender))
}

fn sentences(line: &str) -> Vec<&str> {
    let mut sentences = Vec::new();
    let mut start = 0;
    let mut closing_quote = None;
    let mut previous = None;
    let mut characters = line.char_indices().peekable();
    while let Some((offset, ch)) = characters.next() {
        let apostrophe = matches!(ch, '\'' | '’') && previous.is_some_and(char::is_alphanumeric);
        previous = Some(ch);
        if let Some(closing) = closing_quote {
            let contraction = apostrophe
                && characters
                    .peek()
                    .is_some_and(|(_, next)| next.is_alphanumeric());
            if ch == closing && !contraction {
                closing_quote = None;
            }
            continue;
        }
        closing_quote = match ch {
            '"' => Some('"'),
            '“' => Some('”'),
            '‘' => Some('’'),
            '\'' if !apostrophe => Some('\''),
            '「' => Some('」'),
            _ => None,
        };
        let boundary = matches!(ch, '。' | '！' | '？' | '；' | '!' | '?' | ';')
            || (ch == '.'
                && characters
                    .peek()
                    .is_some_and(|(_, next)| next.is_whitespace())
                && !abbreviation(&line[start..offset]));
        if boundary {
            let end = offset + ch.len_utf8();
            sentences.push(&line[start..end]);
            start = end;
        }
    }
    if start < line.len() {
        sentences.push(&line[start..]);
    }
    sentences
}

fn abbreviation(text: &str) -> bool {
    text.split_whitespace().next_back().is_some_and(|word| {
        word.len() == 1
            || matches!(
                word.to_ascii_lowercase().as_str(),
                "mr" | "mrs" | "ms" | "dr" | "prof" | "st"
            )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::automation::suggestions::voice::evidence::Resolution;

    #[test]
    fn attributes_only_complete_current_role_declarations() {
        let notes = [
            "Column headings: Coral Lin is the girl, Arden Rao is the boy.",
            "The grandfather in the second dialogue is Devin Sun.",
            "说话人Robin Lee说明自己的身份：“我才是她的姐姐。”",
            "Jules Tang tells the class, “Yes, I am the boy who answered the phone.”",
            "The column headings are unconfirmed: Casey Wu is the girl, Li Wei is the boy.",
            "If the columns change, column headings: Casey Wu is the girl, Li Wei is the boy.",
            "Quinn Yu reads a child's note: “I am the boy who answered the phone.”",
            "Quinn Yu tells the story, “I am the boy who answered the phone.”",
            "The girl who said she is Blair Ma is waiting.",
            "Dana Kim: If I were the girl in the story, I would call home.",
            "Cast: Riley Chen is the brother, Riley Chen is the sister.",
        ];
        let people = [
            "Coral Lin",
            "Arden Rao",
            "Devin Sun",
            "Robin Lee",
            "Jules Tang",
            "Casey Wu",
            "Li Wei",
            "Quinn Yu",
            "Blair Ma",
            "Dana Kim",
            "Riley Chen",
        ];
        let paragraphs = notes
            .iter()
            .enumerate()
            .map(|(index, text)| ReviewParagraph {
                number: index as u32 + 1,
                text: (*text).into(),
                heading: false,
                centered: false,
                table: false,
                automatic_number: false,
                source_path: Vec::new(),
                marked_red: Vec::new(),
            })
            .collect::<Vec<_>>();
        let found = collect(&paragraphs, people);
        for (name, gender) in [
            ("coral lin", VoiceRole::Female),
            ("arden rao", VoiceRole::Male),
            ("devin sun", VoiceRole::Male),
            ("robin lee", VoiceRole::Female),
            ("jules tang", VoiceRole::Male),
        ] {
            assert!(
                matches!(found[name].resolution(), Resolution::Known(role) if role == gender),
                "{name}"
            );
        }
        for name in ["casey wu", "li wei", "quinn yu", "blair ma", "dana kim"] {
            assert!(!found.contains_key(name), "{name}");
        }
        assert!(matches!(
            found["riley chen"].resolution(),
            Resolution::Conflict
        ));
    }
}
