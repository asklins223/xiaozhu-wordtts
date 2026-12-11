use std::sync::LazyLock;

use regex::Regex;
use wordtts_protocol::VoiceRole;

mod cast;

pub(super) use cast::collect as cast;

#[derive(Default)]
pub(super) struct Evidence {
    male: bool,
    female: bool,
}

pub(super) enum Resolution {
    Unknown,
    Known(VoiceRole),
    Conflict,
}

impl Evidence {
    pub(super) fn record(&mut self, role: VoiceRole) {
        match role {
            VoiceRole::Male => self.male = true,
            VoiceRole::Female => self.female = true,
        }
    }

    pub(super) fn include(&mut self, other: &Self) {
        self.male |= other.male;
        self.female |= other.female;
    }

    pub(super) fn resolution(&self) -> Resolution {
        match (self.male, self.female) {
            (true, false) => Resolution::Known(VoiceRole::Male),
            (false, true) => Resolution::Known(VoiceRole::Female),
            (true, true) => Resolution::Conflict,
            (false, false) => Resolution::Unknown,
        }
    }
}

pub(super) fn collective(name: &str) -> bool {
    matches!(
        wordtts_protocol::speaker_key(name).as_str(),
        "class"
            | "the class"
            | "whole class"
            | "all students"
            | "everyone"
            | "all"
            | "全班"
            | "全班同学"
            | "全体学生"
            | "众人"
            | "齐声"
    )
}

pub(super) fn label(name: &str) -> Option<VoiceRole> {
    let name = name.trim();
    let first = name.split_whitespace().next()?.trim_end_matches('.');
    match first.to_ascii_lowercase().as_str() {
        "mr" | "mister" | "sir" | "uncle" | "grandpa" | "grandfather" | "dad" | "daddy" => {
            Some(VoiceRole::Male)
        }
        "ms" | "mrs" | "miss" | "madam" | "aunt" | "auntie" | "grandma" | "grandmother" | "mom"
        | "mum" | "mommy" | "mummy" => Some(VoiceRole::Female),
        _ if name.ends_with("先生") => Some(VoiceRole::Male),
        _ if name.ends_with("女士") || name.ends_with("太太") => Some(VoiceRole::Female),
        _ => None,
    }
}

fn noun_gender(noun: &str) -> Option<VoiceRole> {
    match noun.trim().to_ascii_lowercase().as_str() {
        "男" | "男生" | "男孩" | "男性" | "男士" | "男声" | "小男孩" | "爸爸" | "父亲" | "哥哥"
        | "弟弟" | "叔叔" | "儿子" | "外公" | "爷爷" | "male" | "boy" | "man" | "father"
        | "dad" | "brother" | "son" | "uncle" | "grandfather" | "grandpa" => Some(VoiceRole::Male),
        "女" | "女生" | "女孩" | "女性" | "女士" | "女声" | "小女孩" | "姑娘" | "小姑娘"
        | "妈妈" | "母亲" | "姐姐" | "妹妹" | "阿姨" | "女儿" | "外婆" | "奶奶" | "female"
        | "girl" | "woman" | "mother" | "mom" | "mum" | "sister" | "daughter" | "aunt"
        | "grandmother" | "grandma" => Some(VoiceRole::Female),
        _ => None,
    }
}

fn identity(text: &str) -> Option<VoiceRole> {
    static ENGLISH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)^(?:(?:a|an|the|your|his|her|their|our|my)\s+)?",
            r"(?:(?:[\p{L}\p{M}-]+\s+){0,3}[\p{L}\p{M}-]+['’]s\s+)?",
            r"(?:(?:young|new|big|little|younger|elder|older|twin)\s+){0,3}",
            r"(?P<noun>male|boy|man|father|dad|brother|son|uncle|grandfather|grandpa|",
            r"female|girl|woman|mother|mom|mum|sister|daughter|aunt|grandmother|grandma)\b",
        ))
        .unwrap()
    });
    static ENGLISH_TAIL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r#"(?i)^(?:$|[.!,;:"”。，！；：]|['’]$|"#,
            r"(?:at|from|in|of|on|with|who|that|called|named|reading|standing|wearing|assigned|but)\b)",
        ))
        .unwrap()
    });
    static CHINESE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r#"^(?:[^。！？；，、“”"'\n]{1,26}?的\s*)?"#,
            r"(?:(?:一个|一位|一名|个|那位|这位)\s*)?",
            r"(?P<noun>男生|小男孩|男孩|男士|男性|男声|爸爸|父亲|哥哥|弟弟|叔叔|儿子|外公|爷爷|",
            r"女生|小女孩|女孩|小姑娘|姑娘|女士|女性|女声|妈妈|母亲|姐姐|妹妹|阿姨|女儿|外婆|奶奶)",
        ))
        .unwrap()
    });
    let text = text.trim();
    if text
        .trim_end_matches(['"', '”', '\'', '’'])
        .ends_with(['?', '？'])
        || ["不", "并非", "是否", "可能", "也许", "假设", "如果"]
            .iter()
            .any(|prefix| text.starts_with(prefix))
    {
        return None;
    }
    if let Some(noun) = ENGLISH
        .captures(text)
        .and_then(|captures| captures.name("noun"))
    {
        let tail = &text[noun.end()..];
        if ENGLISH_TAIL.is_match(tail.trim_start())
            && !tail
                .trim_start_matches([',', ' '])
                .to_ascii_lowercase()
                .starts_with("or ")
        {
            return noun_gender(noun.as_str());
        }
    }
    let noun = CHINESE.captures(text)?.name("noun")?;
    let tail = text[noun.end()..].trim_start();
    (tail.is_empty()
        || tail.starts_with([
            '。', '，', '、', '！', '；', ':', '：', '.', ',', '!', ';', '"', '”', '’',
        ]))
    .then(|| noun_gender(noun.as_str()))
    .flatten()
}

pub(super) fn introduction(text: &str) -> impl Iterator<Item = VoiceRole> + '_ {
    static ENGLISH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:(?:yes|well|actually|right),\s*)?i(?:\s+am|['’]m)\s+(.+)$").unwrap()
    });
    text.lines().filter_map(|line| {
        let line = line.trim().trim_start_matches(['"', '“', '‘', '\'']);
        let words = line
            .strip_prefix("我就是")
            .or_else(|| line.strip_prefix("我才是"))
            .or_else(|| line.strip_prefix("我正是"))
            .or_else(|| line.strip_prefix("我是"))
            .or_else(|| ENGLISH.captures(line)?.get(1).map(|value| value.as_str()))?;
        identity(words)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_introduction_only_uses_the_current_speakers_identity() {
        let male = [
            "I’m her older brother. Call me Robin.",
            "I’m the boy with the red bag.",
            "我是她的弟弟。",
            "“我才是他的哥哥。”",
        ];
        let female = [
            "I am their aunt.",
            "我是一个女孩！",
            "Yes, I’m the girl who left the book here.",
        ];
        for (texts, expected) in [
            (male.as_slice(), VoiceRole::Male),
            (female.as_slice(), VoiceRole::Female),
        ] {
            for text in texts {
                assert_eq!(introduction(text).collect::<Vec<_>>(), [expected]);
            }
        }
        for text in [
            "My sister is waiting downstairs.",
            "I’m a girl’s coach.",
            "I am her brother's teacher.",
            "I am not the boy with a red hat.",
            "I’m a girl scout leader.",
            "I am a man eater.",
            "I am the boy, or the girl, depending on the script.",
            "Alex said, ‘I am a boy.’",
            "我是来接他的妈妈的。",
            "他说他是弟弟。",
            "Yes, I am not the sister.",
            "Well, if I were her brother, I would call home.",
        ] {
            assert!(introduction(text).next().is_none(), "{text}");
        }
    }
}
