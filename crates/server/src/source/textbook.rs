use std::collections::HashSet;
use std::sync::LazyLock;

use anyhow::Result;
use regex::Regex;
use wordtts_protocol::{
    GROUP_DISCOURSE_READING, GROUP_SENTENCE_READING, ManuscriptReview, ReviewEntry, ReviewGroup,
    ReviewKind, ReviewReading, SourceSpan, VoiceRole, speaker_key, textbook_lesson_key,
};

use super::Segments;
use super::docx::Paragraph;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Reading {
    Sentence,
    Paragraph,
    Discourse,
    Dialogue,
}

impl Reading {
    fn title(self) -> &'static str {
        match self {
            Self::Sentence => GROUP_SENTENCE_READING,
            Self::Paragraph => "段落跟读",
            Self::Discourse => GROUP_DISCOURSE_READING,
            Self::Dialogue => "对话跟读",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Sentence => "句子",
            Self::Paragraph => "段落",
            Self::Discourse => "语篇",
            Self::Dialogue => "对话",
        }
    }
}

static NUMBERED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([0-9]+)\s*[.．、）)]\s*(.+)").unwrap());
static ARTICLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^语篇\s*([0-9]+)\s*[:：]?\s*$").unwrap());
static CONVERSATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^conversation\s*([0-9]+)\s*[:：.]?$").unwrap());
static SECTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^section\s+([ab]|[0-9]+)(?:\b|\s|$)").unwrap());
static UNIT_HEADING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(?:(?:starter\s*)?unit|u)\s*0*(\d+)\b").unwrap());
static UNIT_RANGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:unit|u)\s*\d{1,2}\s*(?:[-–—~～至、+＋和及与&]|and)\s*(?:(?:starter\s*)?(?:unit|u)\s*)?\d{1,2}(?:[^0-9]|$)")
        .unwrap()
});
static CHINESE_UNIT_HEADING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^第\s*(\d+)\s*单元").unwrap());
static NUMBERED_SECTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^section\s*[0-9]+\s*(?:[a-z][a-z'-]{0,30})?\s*[.：:]?$").unwrap()
});
// 旧版 RE_SECTION_AB：新版 Section A/B 章节标记的证据。
static SECTION_AB: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^section\s+([ab])\s*[：:]?\s*$").unwrap());
static ROLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)^([A-Za-z\p{Han}][A-Za-z\p{Han} .'’-]{0,28})[ \t]*[:：]\s*(.+)$").unwrap()
});

pub(super) fn parse(
    paragraphs: &[Paragraph],
    title: &str,
    segments: &mut Segments,
) -> Result<Option<ManuscriptReview>> {
    if !paragraphs.iter().any(|p| reading(&p.text).is_some()) {
        return Ok(None);
    }
    let mut sections: Vec<(String, &[Paragraph], Option<Reading>)> = Vec::new();
    let mut first = usize::from(paragraphs.first().is_some_and(|p| {
        p.text == title && !is_section(p) && !is_unit_heading(p) && reading(&p.text).is_none()
    }));
    let mut name = "课文".to_owned();
    let mut current_unit: Option<&str> = None;
    let mut last_reading: Option<Reading> = None;
    let mut inherited_reading: Option<Reading> = None;
    let mut seen_section_ab = false;
    for (index, p) in paragraphs.iter().enumerate().skip(first) {
        if let Some(kind) = reading(&p.text) {
            last_reading = Some(kind);
            inherited_reading = None;
        }
        if is_unit_heading(p) {
            if index > first {
                sections.push((name.clone(), &paragraphs[first..index], inherited_reading));
            }
            current_unit = Some(&p.text);
            last_reading = None;
            seen_section_ab = false;
            name = format!("{} / 课文", p.text);
            first = index + 1;
            inherited_reading = None;
            continue;
        }
        // A section label inside an article can be the article's own title.
        // A chapter starts a new set of reading categories.
        if is_section(p) {
            if SECTION_AB.is_match(p.text.trim()) {
                seen_section_ab = true;
            }
            let mut has_reading = false;
            let mut has_payload = false;
            for next in paragraphs[index + 1..]
                .iter()
                .take_while(|next| !is_section(next) && !is_unit_heading(next))
            {
                has_reading |= reading(&next.text).is_some();
                has_payload |= translation(&next.text).is_none()
                    && next.text.chars().any(|c| c.is_ascii_alphabetic());
            }
            // The legacy parser keeps the current non-discourse reading type
            // across a formatted numbered Section heading. These headings
            // split textbook records even when the new section omits another
            // 「段落跟读」/「句子跟读」 marker.
            let carry_reading = !has_reading
                && has_payload
                && p.heading_format
                && NUMBERED_SECTION.is_match(p.text.trim())
                && last_reading.is_some_and(|kind| kind != Reading::Discourse);
            // 旧版 Reading Plus 两种位置都算章节边界：后面紧跟新的跟读小标题，
            // 或跟在语篇跟读文章之后、自己直接带英文正文（不再重复小标题）。
            let boundary = has_reading
                || carry_reading
                || (is_reading_plus(p)
                    && seen_section_ab
                    && has_payload
                    && last_reading == Some(Reading::Discourse));
            if boundary {
                if index > first {
                    sections.push((name.clone(), &paragraphs[first..index], inherited_reading));
                }
                name = match current_unit {
                    Some(unit) => format!("{unit} / {}", p.text),
                    None => p.text.clone(),
                };
                first = index + usize::from(carry_reading);
                inherited_reading = if carry_reading { last_reading } else { None };
                last_reading = inherited_reading;
            }
        }
    }
    sections.push((name, &paragraphs[first..], inherited_reading));
    let mut chapters = Vec::new();
    let mut next_id = 0;
    for (name, content, inherited_kind) in sections {
        let Some(source) = span(content) else {
            continue;
        };
        let mut chapter = ReviewGroup::named(&name, Some(source));
        let chapter_name = name.rsplit(" / ").next().unwrap_or(&name);
        let normalized = textbook_lesson_key(chapter_name);
        let prefix = match normalized.as_str() {
            "understandingideas" => "U",
            "readingforwriting" => "R",
            "sectiona" => "SA",
            "sectionb" => "SB",
            "readingplus" => "RP",
            _ => chapter_name,
        };
        let legacy_female = prefix == "U" && plural_understanding_heading(chapter_name);
        let mut reading_sections: Vec<_> = content
            .iter()
            .enumerate()
            .filter_map(|(index, p)| Some((index, reading(&p.text)?, true)))
            .collect();
        if reading_sections.is_empty()
            && let Some(kind) = inherited_kind
        {
            reading_sections.push((0, kind, false));
        }
        // Reading Plus 章没有自己的跟读小标题时，整章按旧版规则归入语篇跟读。
        if reading_sections.is_empty()
            && prefix == "RP"
            && content.first().is_some_and(is_reading_plus)
        {
            reading_sections.push((0, Reading::Discourse, true));
        }
        for (index, (start, kind, has_marker)) in reading_sections.iter().copied().enumerate() {
            let end = reading_sections
                .get(index + 1)
                .map_or(content.len(), |(index, _, _)| *index);
            let block_start = start + usize::from(has_marker);
            let mut group = ReviewGroup::named(kind.title(), span(&content[block_start..end]));
            let block = &content[block_start..end];
            if matches!(kind, Reading::Discourse | Reading::Dialogue)
                || block
                    .iter()
                    .any(|paragraph| CONVERSATION.is_match(&paragraph.text))
            {
                let mut base = 0;
                let mut article_start = 0;
                let mut article_name = format!("{} 1", kind.label());
                let mut article_conversation = None;
                for (index, paragraph) in block.iter().enumerate() {
                    let Some((name, has_heading, conversation)) = article_boundary(paragraph, kind)
                    else {
                        continue;
                    };
                    if index > article_start {
                        group.groups.push(reading_scope(
                            &article_name,
                            &block[article_start..index],
                            kind,
                            prefix,
                            group.groups.len() + 1,
                            article_conversation,
                            &mut base,
                            &mut next_id,
                            segments,
                            legacy_female,
                        )?);
                    }
                    article_name = name;
                    article_conversation = conversation;
                    article_start = index + usize::from(!has_heading);
                }
                if article_start < block.len() {
                    group.groups.push(reading_scope(
                        &article_name,
                        &block[article_start..],
                        kind,
                        prefix,
                        group.groups.len() + 1,
                        article_conversation,
                        &mut base,
                        &mut next_id,
                        segments,
                        legacy_female,
                    )?);
                }
                group.groups.retain(|article| !article.entries.is_empty());
            } else {
                let mut base = 0;
                group.entries = entries(
                    block,
                    kind,
                    "",
                    prefix,
                    0,
                    None,
                    &mut base,
                    &mut next_id,
                    segments,
                    legacy_female,
                )?;
            }
            if !group.entries.is_empty() || !group.groups.is_empty() {
                chapter.groups.push(group);
            }
        }
        if !chapter.groups.is_empty() {
            chapters.push(chapter);
        }
    }
    Ok((!chapters.is_empty()).then(|| ManuscriptReview::new(ReviewKind::Textbook, chapters)))
}

fn article_boundary(paragraph: &Paragraph, kind: Reading) -> Option<(String, bool, Option<u16>)> {
    if let Some(conversation) = CONVERSATION.captures(&paragraph.text) {
        let number = conversation[1].parse().ok();
        return Some((format!("Conversation {}", &conversation[1]), false, number));
    }
    if let Some(article) = ARTICLE.captures(&paragraph.text) {
        return Some((format!("语篇 {}", &article[1]), false, None));
    }
    numbered_article_heading(paragraph, kind).then(|| (paragraph.text.clone(), true, None))
}

fn numbered_article_heading(paragraph: &Paragraph, kind: Reading) -> bool {
    kind == Reading::Discourse
        && paragraph.heading_format
        && NUMBERED_SECTION.is_match(&paragraph.text)
}

fn paragraph_heading(paragraph: &Paragraph, kind: Reading, dialogue: bool) -> bool {
    if numbered_article_heading(paragraph, kind) {
        return true;
    }
    // 对话里的独立语篇标题也有自己的音频，不能并到下一条台词。
    if kind == Reading::Discourse && dialogue {
        return false;
    }
    let text = &paragraph.text;
    let format_heading = kind == Reading::Paragraph
        && paragraph.heading_format
        && !NUMBERED.is_match(text)
        && role(text).is_none()
        && !text.contains([
            '\n', '.', '!', '?', ',', ';', ':', '。', '！', '？', '，', '；', '：',
        ]);
    (paragraph.heading || format_heading)
        && text.chars().count() <= 65
        && !text.ends_with(['.', '!', '?', '。', '！', '？'])
}

fn reading_scope(
    name: &str,
    paragraphs: &[Paragraph],
    kind: Reading,
    prefix: &str,
    number: usize,
    conversation: Option<u16>,
    base: &mut usize,
    id: &mut u32,
    segments: &mut Segments,
    legacy_female: bool,
) -> Result<ReviewGroup> {
    let mut group = ReviewGroup::named(name, span(paragraphs));
    group.entries = entries(
        paragraphs,
        kind,
        name,
        prefix,
        number,
        conversation,
        base,
        id,
        segments,
        legacy_female,
    )?;
    Ok(group)
}

fn span(paragraphs: &[Paragraph]) -> Option<SourceSpan> {
    Some(SourceSpan {
        first: paragraphs.first()?.number,
        last: paragraphs.last()?.number,
    })
}

fn reading(text: &str) -> Option<Reading> {
    match text.trim_end_matches(['：', ':']).trim() {
        GROUP_SENTENCE_READING => Some(Reading::Sentence),
        "段落跟读" => Some(Reading::Paragraph),
        GROUP_DISCOURSE_READING | "整篇跟读" => Some(Reading::Discourse),
        "对话跟读" => Some(Reading::Dialogue),
        _ => None,
    }
}

fn legacy_audio_prefix(prefix: &str) -> Option<String> {
    match prefix {
        "U" | "R" | "SA" | "SB" | "RP" => Some(prefix.to_owned()),
        _ => {
            let normalized = prefix.to_ascii_lowercase();
            if normalized.contains("understanding") {
                Some(String::from("U"))
            } else if normalized.contains("reading plus") {
                Some(String::from("RP"))
            } else if normalized.contains("reading") {
                Some(String::from("R"))
            } else {
                None
            }
        }
    }
}

fn legacy_voice_role(prefix: &str, kind: Reading, article: usize) -> Option<VoiceRole> {
    match (legacy_audio_prefix(prefix)?.as_str(), kind) {
        ("U" | "R", Reading::Sentence | Reading::Paragraph) => Some(VoiceRole::Male),
        ("U", Reading::Discourse) if article <= 1 => Some(VoiceRole::Male),
        ("U" | "R", Reading::Discourse) => Some(VoiceRole::Female),
        _ => None,
    }
}

// 外研版教材使用复数 "Understanding ideas"。旧版只识别单数
// "Understanding Idea" 并套用 U 的男声规则，复数标题则退回默认女声。
// 新版仍把它当作 U 章节保留命名和分组，但音色沿用旧版的默认女声。
fn plural_understanding_heading(chapter_name: &str) -> bool {
    chapter_name
        .split_whitespace()
        .collect::<String>()
        .trim_end_matches(['：', ':'])
        .eq_ignore_ascii_case("understandingideas")
}

fn is_unit_heading(paragraph: &Paragraph) -> bool {
    let text = paragraph.text.trim();
    (UNIT_HEADING.is_match(text) || CHINESE_UNIT_HEADING.is_match(text))
        && !mentions_unit_range(text)
        && (paragraph.heading
            || (text.chars().count() <= 80 && !text.ends_with(['.', '!', '?', '。', '！', '？'])))
}

pub(crate) fn mentions_unit_range(text: &str) -> bool {
    UNIT_RANGE.is_match(text)
}

fn is_section(paragraph: &Paragraph) -> bool {
    let name = section_key(&paragraph.text);
    matches!(
        textbook_lesson_key(&name).as_str(),
        "understandingideas" | "readingforwriting" | "developingideas" | "readingplus"
    ) || (paragraph.text.chars().count() <= 60
        && SECTION.is_match(&name)
        && (paragraph.heading || !name.ends_with(['.', '?', '!'])))
}

// 旧版 RE_CONTENT_HEADING：整段精确匹配的 Reading Plus 标题。
fn is_reading_plus(paragraph: &Paragraph) -> bool {
    textbook_lesson_key(&paragraph.text) == "readingplus"
}

fn section_key(text: &str) -> String {
    text.trim()
        .trim_end_matches(['：', ':'])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn translation(text: &str) -> Option<&str> {
    let (prefix, content) = text.split_once(['：', ':'])?;
    // 旧版只认「中文：」，避免普通冒号句被当译文。
    matches!(prefix.trim(), "中文").then(|| content.trim())
}

struct ReadingParagraph<'a> {
    number: Option<u16>,
    title: Option<&'a str>,
    text: String,
    translation: Option<&'a str>,
    source: SourceSpan,
    standalone_heading: bool,
}

// 对齐旧版 _contains_role_dialogue。单一角色只有在至少两行且每行
// 都标了角色时才构成对话。语篇标题参与判断，译文和结构标题不参与。
fn contains_role_dialogue(paragraphs: &[Paragraph], kind: Reading) -> bool {
    let mut speakers = HashSet::new();
    let mut content_lines = 0;
    let mut role_lines = 0;
    for paragraph in paragraphs {
        if paragraph_heading(paragraph, kind, true) {
            continue;
        }
        for line in paragraph.text.lines().map(str::trim) {
            if line.is_empty()
                || translation(line).is_some()
                || !line.chars().any(|c| c.is_ascii_alphabetic())
            {
                continue;
            }
            content_lines += 1;
            let numbered = NUMBERED.captures(line);
            let text = numbered.as_ref().map_or(line, |m| &m[2]);
            if let Some((name, _)) = role(text) {
                role_lines += 1;
                speakers.insert(speaker_key(name));
                if speakers.len() >= 2 {
                    return true;
                }
            }
        }
    }
    role_lines >= 2 && role_lines == content_lines
}

fn entries(
    paragraphs: &[Paragraph],
    kind: Reading,
    scope: &str,
    prefix: &str,
    article: usize,
    conversation: Option<u16>,
    base: &mut usize,
    id: &mut u32,
    segments: &mut Segments,
    legacy_female: bool,
) -> Result<Vec<ReviewEntry>> {
    let dialogue = kind == Reading::Dialogue
        || CONVERSATION.is_match(scope)
        || (kind != Reading::Sentence && contains_role_dialogue(paragraphs, kind));
    let mut content = Vec::<ReadingParagraph>::new();
    let mut heading = None;
    for paragraph in paragraphs {
        if let Some(reference) = translation(&paragraph.text) {
            if let Some(last) = content.last_mut() {
                last.translation = Some(reference);
                last.source.last = paragraph.number;
            }
            continue;
        }
        if paragraph_heading(paragraph, kind, dialogue) {
            heading = Some(paragraph);
            continue;
        }
        let mut lines = paragraph.text.lines();
        let Some(first) = lines
            .next()
            .filter(|text| text.chars().any(|c| c.is_ascii_alphabetic()))
        else {
            continue;
        };
        let numbered = NUMBERED.captures(first);
        let first = numbered
            .as_ref()
            .and_then(|m| m.get(2))
            .map_or(first, |m| m.as_str());
        let mut text = first.to_owned();
        let mut note = None;
        for line in lines {
            if let Some(value) = translation(line) {
                note = Some(value);
            } else {
                text.push('\n');
                text.push_str(line);
            }
        }
        let number = (kind == Reading::Sentence).then(|| {
            numbered
                .as_ref()
                .and_then(|m| m[1].parse().ok())
                .unwrap_or(content.len() as u16 + 1)
        });
        let heading = heading.take();
        let standalone_heading = kind == Reading::Discourse
            && numbered.is_none()
            && !text.contains('\n')
            && text.chars().count() <= 95
            && text.split_whitespace().count() <= 12
            && role_name(&text).is_none()
            && !text.ends_with(['.', '!', '?', ';', ':', '。', '！', '？', '：']);
        content.push(ReadingParagraph {
            number,
            title: heading.map(|heading| heading.text.as_str()),
            text,
            translation: note,
            source: SourceSpan {
                first: heading.map_or(paragraph.number, |heading| heading.number),
                last: paragraph.number,
            },
            standalone_heading,
        });
    }
    if kind == Reading::Sentence {
        content.sort_by_key(|part| part.number);
    }
    let section_format = matches!(prefix, "SA" | "SB" | "RP");
    let legacy_prefix = legacy_audio_prefix(prefix);
    let mut result = Vec::new();
    let mut track = 0;
    let mut conversation_track = 0;
    for (index, item) in content.into_iter().enumerate() {
        let mut materials = Vec::new();
        let parts = if kind == Reading::Sentence {
            vec![(without_role(&item.text).to_owned(), role_name(&item.text))]
        } else if dialogue {
            dialogue_turns(&item.text)
        } else if section_format && item.standalone_heading {
            Vec::new()
        } else {
            sentences(&item.text)
                .into_iter()
                .map(|text| (text, None))
                .collect()
        };
        for (text, role) in parts {
            track += 1;
            // 旧版命名：Section A/B/Reading Plus 下句子、语篇按顺序编号（SA句子1、
            // RP语篇1）；带 Conversation 的段落按「SA-段-C1-1」全局连号，带
            // Conversation 的语篇按「SB语篇-C1-1」逐对话从 1 计数；
            // Understanding Idea/Reading for writing 才按篇章分组（U-语篇1-1）。
            let stem = if section_format {
                Some(match (kind, conversation) {
                    (Reading::Discourse, Some(number)) => {
                        conversation_track += 1;
                        format!("{prefix}语篇-C{number}-{conversation_track}")
                    }
                    (Reading::Paragraph, Some(number)) => {
                        *base += 1;
                        format!("{prefix}-段-C{number}-{base}")
                    }
                    _ => {
                        *base += 1;
                        format!("{prefix}{}{base}", kind.label())
                    }
                })
            } else {
                let suffix = if article > 0 {
                    format!("{}{article}-{track}", kind.label())
                } else {
                    format!("{}{}", kind.label(), item.number.map_or(track, usize::from))
                };
                legacy_prefix
                    .as_ref()
                    .map(|prefix| format!("{prefix}-{suffix}"))
            };
            let category = match kind {
                Reading::Sentence => "句子跟读",
                Reading::Paragraph | Reading::Dialogue => "段落跟读",
                Reading::Discourse => "语篇跟读",
            };
            if let Some(mut material) =
                segments.legacy_material(&text, item.source, category, stem.as_deref(), None)?
            {
                if !legacy_female
                    && let Some(voice_role) = legacy_voice_role(prefix, kind, article)
                    && let Some(segment) = segments
                        .items
                        .iter_mut()
                        .find(|segment| segment.id == material.segment_id)
                {
                    segment.voice_role = Some(voice_role);
                }
                material.role = role;
                materials.push(material);
            }
        }
        if materials.is_empty() && !item.standalone_heading {
            continue;
        }
        *id += 1;
        result.push(ReviewEntry {
            id: *id,
            number: item.number,
            prompt: item.title.map(str::to_owned).unwrap_or_else(|| {
                if kind == Reading::Sentence {
                    without_role(&item.text).to_owned()
                } else {
                    format!("第 {} 段", index + 1)
                }
            }),
            source: Some(item.source),
            materials,
            translation: item.translation.map(str::to_owned),
            reading: Some(ReviewReading {
                text: item.text,
                heading: item.title.map(str::to_owned),
                standalone_heading: item.standalone_heading,
            }),
            ..Default::default()
        });
    }
    Ok(result)
}

fn without_role(text: &str) -> &str {
    role(text).map_or(text, |(_, speech)| speech)
}

fn role_name(text: &str) -> Option<String> {
    role(text).map(|(name, _)| name.to_owned())
}

fn role(text: &str) -> Option<(&str, &str)> {
    let captures = ROLE.captures(text.trim())?;
    let name = captures.get(1)?.as_str().trim();
    let speech = captures.get(2)?.as_str().trim();
    if !valid_role_label(name)
        || speech.starts_with("//")
        || matches!(
            speaker_key(name).as_str(),
            "note"
                | "example"
                | "question"
                | "answer"
                | "translation"
                | "title"
                | "中文"
                | "翻译"
                | "译文"
                | "提示"
                | "说明"
                | "答案"
        )
    {
        return None;
    }
    Some((name, speech))
}

fn valid_role_label(name: &str) -> bool {
    if name.is_empty()
        || name.chars().count() > 48
        || name.split_whitespace().count() > 4
        || name.starts_with(|character: char| character.is_ascii_digit())
        || name.contains("://")
        || name.contains('/')
        || name.contains('\\')
    {
        return false;
    }
    // 头衔里的句号不否定角色名（Mr. Yan），其余标点说明它是正文。
    let stripped = {
        let lowered = name.to_ascii_lowercase();
        ["mr.", "mrs.", "ms.", "miss.", "dr.", "prof."]
            .iter()
            .find(|prefix| lowered.starts_with(*prefix))
            .map_or(name, |prefix| name[prefix.len()..].trim_start())
    };
    !stripped.chars().any(|character| {
        matches!(
            character,
            '.' | '!' | '?' | '。' | '！' | '？' | '；' | ';' | '，' | ','
        )
    })
}

fn dialogue_turns(text: &str) -> Vec<(String, Option<String>)> {
    let mut turns = Vec::<(String, Option<String>)>::new();
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if let Some((name, speech)) = role(line) {
            turns.push((speech.to_owned(), Some(name.to_owned())));
        } else if let Some((speech, _)) = turns.last_mut() {
            speech.push('\n');
            speech.push_str(line);
        } else {
            turns.push((line.to_owned(), None));
        }
    }
    turns
}

fn sentences(text: &str) -> Vec<String> {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<_> = text.char_indices().collect();
    let mut parts = Vec::new();
    let mut start = 0;
    let mut quote = None;
    let mut previous = ' ';
    let mut index = 0;
    while let Some((byte, ch)) = chars.get(index).copied() {
        let closed_quote = quote == Some(ch) && matches!(ch, '”' | '"');
        let mut end = index + 1;
        if closed_quote {
            quote = None;
        } else if ch == '“' {
            quote = Some('”');
        } else if ch == '"' {
            quote = Some('"');
        }
        let stops = if closed_quote {
            matches!(previous, '.' | '?' | '!')
        } else {
            quote.is_none()
                && matches!(ch, '.' | '?' | '!')
                && (ch != '.' || !abbreviation(&text[start..=byte], &chars, index))
        };
        if stops {
            while chars.get(end).is_some_and(|(_, c)| matches!(c, ')' | ']')) {
                end += 1;
            }
            let stop = chars.get(end).map_or(text.len(), |(offset, _)| *offset);
            while chars.get(end).is_some_and(|(_, c)| c.is_whitespace()) {
                end += 1;
            }
            if chars
                .get(end)
                .is_some_and(|(_, c)| c.is_uppercase() || (!closed_quote && matches!(c, '“' | '"')))
            {
                parts.push(text[start..stop].trim().to_owned());
                start = chars[end].0;
            }
        }
        previous = ch;
        index += 1;
    }
    if start < text.len() {
        parts.push(text[start..].trim().to_owned());
    }
    parts
}

fn abbreviation(text: &str, chars: &[(usize, char)], index: usize) -> bool {
    let token = text
        .rsplit(|c: char| !c.is_ascii_alphabetic() && c != '.')
        .next()
        .unwrap_or("");
    if matches!(
        token.to_ascii_lowercase().as_str(),
        "mr."
            | "mrs."
            | "ms."
            | "dr."
            | "prof."
            | "sr."
            | "jr."
            | "st."
            | "vs."
            | "etc."
            | "e.g."
            | "i.e."
            | "no."
            | "fig."
            | "inc."
            | "p.s."
    ) {
        return true;
    }
    let bytes = token.as_bytes();
    let dotted = bytes.len() >= 4
        && bytes.len().is_multiple_of(2)
        && bytes
            .chunks_exact(2)
            .all(|part| part[0].is_ascii_alphabetic() && part[1] == b'.');
    dotted
        || (chars
            .get(index + 1)
            .is_some_and(|(_, ch)| ch.is_alphabetic())
            && chars.get(index + 2).is_some_and(|(_, ch)| *ch == '.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paragraph(number: u32, text: &str, heading: bool) -> Paragraph {
        Paragraph {
            number,
            text: text.to_owned(),
            heading,
            heading_format: heading,
            centered: false,
            table: false,
            automatic_number: false,
            numbering_number: None,
            marked_red: Vec::new(),
            source_path: None,
        }
    }

    #[test]
    fn unit_headings_keep_each_units_chapters_and_audio_prefix() -> Result<()> {
        let paragraphs = vec![
            paragraph(1, "课文跟读-7上U5-U6", false),
            paragraph(2, "Unit 5", true),
            paragraph(3, "Understanding Idea", true),
            paragraph(4, "句子跟读", true),
            paragraph(5, "Hello from Unit 5.", false),
            paragraph(6, "Unit 6", true),
            paragraph(7, "Understanding Idea", true),
            paragraph(8, "句子跟读", true),
            paragraph(9, "Hello from Unit 6.", false),
        ];
        let mut segments = Segments {
            items: Vec::new(),
            chars: 0,
            ..Segments::default()
        };
        let review = parse(&paragraphs, "课文跟读-7上U5-U6", &mut segments)?.unwrap();
        assert_eq!(
            review
                .groups
                .iter()
                .map(|group| group.title.as_str())
                .collect::<Vec<_>>(),
            ["Unit 5 / Understanding Idea", "Unit 6 / Understanding Idea"]
        );
        assert_eq!(segments.items.len(), 2);
        // 旧版导出对重名音频按 _2 递增分配，解析阶段就固定这个名字。
        assert_eq!(segments.items[0].filename_stem.as_deref(), Some("U-句子1"));
        assert_eq!(
            segments.items[1].filename_stem.as_deref(),
            Some("U-句子1_2")
        );
        Ok(())
    }

    #[test]
    fn a_unit_without_a_chapter_does_not_inherit_the_previous_chapter() -> Result<()> {
        let paragraphs = [
            paragraph(1, "课文跟读-7上U5-U6", false),
            paragraph(2, "Unit 5", true),
            paragraph(3, "Understanding Idea", true),
            paragraph(4, "句子跟读", true),
            paragraph(5, "He goes to school.", false),
            paragraph(6, "第 6 单元", true),
            paragraph(7, "句子跟读", true),
            paragraph(8, "She reads in the library.", false),
        ];
        let mut segments = Segments {
            items: Vec::new(),
            chars: 0,
            ..Segments::default()
        };
        let review = parse(&paragraphs, "课文跟读-7上U5-U6", &mut segments)?.unwrap();
        assert_eq!(review.groups[0].title, "Unit 5 / Understanding Idea");
        assert_eq!(review.groups[1].title, "第 6 单元 / 课文");
        assert_eq!(review.groups[1].groups[0].entries.len(), 1);
        assert_eq!(segments.items.len(), 2);
        Ok(())
    }

    // 基线：旧版 question_types 解析器 2026-12-01 对同一文档实跑计数，
    // 两版对课文跟读的结构切分必须一致。
    #[test]
    fn real_textbook_samples_match_the_legacy_parser_counts() -> Result<()> {
        let directory =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/documents");
        let counts = |file: &str| -> Result<Vec<(String, String, usize, Vec<String>)>> {
            let parsed = crate::source::parse(
                &directory.join(file),
                file.to_owned(),
                wordtts_protocol::SourceFormat::Docx,
            )?;
            let review = parsed
                .manuscript
                .review
                .ok_or_else(|| anyhow::anyhow!("{file} 未生成课文结构"))?;
            let stems = |group: &ReviewGroup| -> Vec<String> {
                group
                    .entries
                    .iter()
                    .chain(
                        group
                            .groups
                            .iter()
                            .flat_map(|article| article.entries.iter()),
                    )
                    .flat_map(|entry| entry.materials.iter())
                    .filter_map(|material| {
                        parsed
                            .manuscript
                            .segments
                            .iter()
                            .find(|segment| segment.id == material.segment_id)
                    })
                    .filter_map(|segment| segment.filename_stem.clone())
                    .collect()
            };
            let mut rows = Vec::new();
            for chapter in &review.groups {
                for group in &chapter.groups {
                    let stems = stems(group);
                    rows.push((
                        chapter.title.clone(),
                        group.title.clone(),
                        stems.len(),
                        stems,
                    ));
                }
            }
            Ok(rows)
        };
        let row = |chapter: &str, group: &str, count: usize, stems: &[&str]| {
            (
                chapter.to_owned(),
                group.to_owned(),
                count,
                stems
                    .iter()
                    .map(|stem| (*stem).to_owned())
                    .collect::<Vec<_>>(),
            )
        };
        let counts = |file: &str| -> Result<Vec<(String, String, usize, Vec<String>)>> {
            counts(file).map(|rows| {
                rows.into_iter()
                    .map(|(chapter, group, count, stems)| {
                        (chapter, group, count, stems.into_iter().take(2).collect())
                    })
                    .collect()
            })
        };
        assert_eq!(
            counts("课文跟读-G7-1.docx")?,
            vec![
                row(
                    "Understanding Idea",
                    "句子跟读",
                    14,
                    &["U-句子1", "U-句子2"]
                ),
                row("Understanding Idea", "段落跟读", 8, &["U-段落1", "U-段落2"]),
                row(
                    "Understanding Idea",
                    "语篇跟读",
                    21,
                    &["U-语篇1-1", "U-语篇1-2"]
                ),
                row(
                    "Reading for writing",
                    "句子跟读",
                    15,
                    &["R-句子1", "R-句子2"]
                ),
                row(
                    "Reading for writing",
                    "段落跟读",
                    9,
                    &["R-段落1", "R-段落2"]
                ),
                row(
                    "Reading for writing",
                    "语篇跟读",
                    15,
                    &["R-语篇1-1", "R-语篇1-2"]
                ),
            ]
        );
        assert_eq!(
            counts("课文跟读人教九上U1.docx")?,
            vec![
                row("Section A", "句子跟读", 10, &["SA句子1", "SA句子2"]),
                row("Section A", "段落跟读", 9, &["SA段落1", "SA段落2"]),
                row("Section B", "句子跟读", 10, &["SB句子1", "SB句子2"]),
                row("Section B", "语篇跟读", 13, &["SB语篇1", "SB语篇2"]),
                row("Reading Plus", "语篇跟读", 26, &["RP语篇1", "RP语篇2"]),
            ]
        );
        Ok(())
    }

    #[test]
    fn plural_understanding_ideas_keeps_u_stems_but_uses_default_female_voice() -> Result<()> {
        let parse_case = |chapter: &str| -> Result<Segments> {
            let paragraphs = vec![
                paragraph(1, "课文跟读", false),
                paragraph(2, chapter, true),
                paragraph(3, "句子跟读", true),
                paragraph(4, "1.Hello there.", false),
            ];
            let mut segments = Segments {
                items: Vec::new(),
                chars: 0,
                ..Segments::default()
            };
            parse(&paragraphs, "课文跟读", &mut segments)?;
            Ok(segments)
        };
        let plural = parse_case("Understanding ideas")?;
        assert_eq!(plural.items[0].filename_stem.as_deref(), Some("U-句子1"));
        assert_eq!(plural.items[0].voice_role, None);
        assert_eq!(
            plural.items[0].utterances().next().unwrap().slot,
            wordtts_protocol::VoiceSlot::English
        );
        let singular = parse_case("Understanding Idea")?;
        assert_eq!(singular.items[0].voice_role, Some(VoiceRole::Male));
        assert_eq!(
            singular.items[0].utterances().next().unwrap().slot,
            wordtts_protocol::VoiceSlot::EnglishMale
        );
        Ok(())
    }

    #[test]
    fn legacy_discourse_dialogue_keeps_each_speaker_turn_whole() -> Result<()> {
        let paragraphs = vec![
            paragraph(1, "课文跟读", false),
            paragraph(2, "Reading for writing", true),
            paragraph(3, "语篇跟读", true),
            paragraph(4, "Auto-loving girl", false),
            paragraph(5, "Host: Welcome! Today our guest is Linda.", false),
            paragraph(6, "Linda: Hello! Thank you.", false),
        ];
        let mut segments = Segments {
            items: Vec::new(),
            chars: 0,
            ..Segments::default()
        };
        let review = parse(&paragraphs, "课文跟读", &mut segments)?.unwrap();
        let texts: Vec<_> = segments
            .items
            .iter()
            .map(|item| item.text.as_str())
            .collect();
        assert_eq!(
            texts,
            [
                "Auto-loving girl",
                "Welcome! Today our guest is Linda.",
                "Hello! Thank you.",
            ]
        );
        let stems: Vec<_> = segments
            .items
            .iter()
            .map(|item| item.filename_stem.as_deref())
            .collect();
        assert_eq!(
            stems,
            [Some("R-语篇1-1"), Some("R-语篇1-2"), Some("R-语篇1-3")]
        );
        let entries = &review.groups[0].groups[0].groups[0].entries;
        assert_eq!(
            entries
                .iter()
                .map(|entry| {
                    entry
                        .materials
                        .first()
                        .and_then(|material| material.role.as_deref())
                })
                .collect::<Vec<_>>(),
            [None, Some("Host"), Some("Linda")]
        );
        Ok(())
    }

    #[test]
    fn repeated_speaker_keeps_turns_when_every_line_has_a_role() -> Result<()> {
        for kind in ["段落跟读", "语篇跟读"] {
            let paragraphs = [
                paragraph(1, "课文跟读", false),
                paragraph(2, "Reading for writing", true),
                paragraph(3, kind, true),
                paragraph(4, "Host: Welcome! Take a seat.", false),
                paragraph(5, "Host: All right. Let us begin.", false),
            ];
            let mut segments = Segments::default();
            let review = parse(&paragraphs, "课文跟读", &mut segments)?.unwrap();
            assert_eq!(segments.items.len(), 2);
            assert_eq!(segments.items[0].text, "Welcome! Take a seat.");
            assert_eq!(segments.items[1].text, "All right. Let us begin.");
            let group = &review.groups[0].groups[0];
            let entries = &group.groups.first().unwrap_or(group).entries;
            assert_eq!(entries.len(), 2);
            for entry in entries {
                assert_eq!(entry.materials.len(), 1);
                assert_eq!(entry.materials[0].role.as_deref(), Some("Host"));
            }
        }
        Ok(())
    }

    #[test]
    fn section_dialogue_reads_its_title_before_the_speakers() -> Result<()> {
        for styled in [false, true] {
            let paragraphs = [
                paragraph(1, "课文跟读", false),
                paragraph(2, "Section B", true),
                paragraph(3, "语篇跟读", true),
                paragraph(4, "Auto-loving girl", styled),
                paragraph(5, "Host: Welcome! Take a seat.", false),
                paragraph(6, "Linda: Hello! Thanks.", false),
            ];
            let mut segments = Segments::default();
            let review = parse(&paragraphs, "课文跟读", &mut segments)?.unwrap();
            let entries = &review.groups[0].groups[0].groups[0].entries;
            assert_eq!(entries.len(), 3);
            assert!(entries[0].reading.as_ref().unwrap().standalone_heading);
            assert_eq!(segments.items.len(), 3);
            for (i, (text, stem, role)) in [
                ("Auto-loving girl", "SB语篇1", None),
                ("Welcome! Take a seat.", "SB语篇2", Some("Host")),
                ("Hello! Thanks.", "SB语篇3", Some("Linda")),
            ]
            .into_iter()
            .enumerate()
            {
                let segment = &segments.items[i];
                assert_eq!(segment.text, text);
                assert_eq!(segment.filename_stem.as_deref(), Some(stem));
                assert_eq!(entries[i].materials.len(), 1);
                assert_eq!(entries[i].materials[0].segment_id, segment.id);
                assert_eq!(entries[i].materials[0].role.as_deref(), role);
            }
        }
        Ok(())
    }

    #[test]
    fn section_prose_keeps_its_title_silent_and_splits_sentences() -> Result<()> {
        for (lines, expected) in [
            (
                vec!["Host: Welcome! Take a seat."],
                vec!["Host: Welcome!", "Take a seat."],
            ),
            (
                vec!["Auto-loving girl", "Welcome! Take a seat."],
                vec!["Welcome!", "Take a seat."],
            ),
            (
                vec![
                    "Auto-loving girl",
                    "Host: Welcome! Take a seat.",
                    "Host: Thank you.",
                ],
                vec!["Host: Welcome!", "Take a seat.", "Host: Thank you."],
            ),
        ] {
            let mut paragraphs = vec![
                paragraph(1, "课文跟读", false),
                paragraph(2, "Section B", true),
                paragraph(3, "语篇跟读", true),
            ];
            for (index, line) in lines.iter().enumerate() {
                paragraphs.push(paragraph(index as u32 + 4, line, false));
            }
            let mut segments = Segments::default();
            let review = parse(&paragraphs, "课文跟读", &mut segments)?.unwrap();
            let entries = &review.groups[0].groups[0].groups[0].entries;
            assert_eq!(
                segments
                    .items
                    .iter()
                    .map(|s| s.text.as_str())
                    .collect::<Vec<_>>(),
                expected
            );
            assert!(
                entries
                    .iter()
                    .flat_map(|entry| &entry.materials)
                    .all(|m| m.role.is_none())
            );
            if lines[0] == "Auto-loving girl" {
                assert!(entries[0].materials.is_empty());
            }
        }
        Ok(())
    }
}

// 基线：旧版 question_types 解析器对用户报障文档的实跑输出。
// Reading Plus 直接跟在语篇跟读文章之后、没有自己的跟读小标题，
// 必须独立成章且内容不并入 Section B；Conversation 段落沿用旧版
// 「SA-段-C1-1」全局连号命名。
#[test]
fn reported_unit6_sample_keeps_reading_plus_chapter_and_legacy_stems() -> Result<()> {
    let file = "reported/课文跟读-7上-Unit6 A Day in the Life.docx";
    let directory =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/documents");
    let parsed = crate::source::parse(
        &directory.join(file),
        file.to_owned(),
        wordtts_protocol::SourceFormat::Docx,
    )?;
    let review = parsed
        .manuscript
        .review
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("{file} 未生成课文结构"))?;
    let rows = review
        .groups
        .iter()
        .flat_map(|chapter| {
            chapter.groups.iter().map(|group| {
                let stems = group
                    .entries
                    .iter()
                    .chain(
                        group
                            .groups
                            .iter()
                            .flat_map(|article| article.entries.iter()),
                    )
                    .flat_map(|entry| entry.materials.iter())
                    .filter_map(|material| {
                        parsed
                            .manuscript
                            .segments
                            .iter()
                            .find(|segment| segment.id == material.segment_id)
                    })
                    .filter_map(|segment| segment.filename_stem.clone())
                    .collect::<Vec<_>>();
                (chapter.title.clone(), group.title.clone(), stems)
            })
        })
        .collect::<Vec<_>>();
    let summary = rows
        .iter()
        .map(|(chapter, group, stems)| {
            (
                chapter.as_str(),
                group.as_str(),
                stems.len(),
                stems.first().map(String::as_str).unwrap_or_default(),
                stems.get(1).map(String::as_str).unwrap_or_default(),
                stems.last().map(String::as_str).unwrap_or_default(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        summary,
        [
            (
                "Unit 6 A Day in the Life / Section A",
                "句子跟读",
                10,
                "SA句子1",
                "SA句子2",
                "SA句子10"
            ),
            (
                "Unit 6 A Day in the Life / Section A",
                "段落跟读",
                33,
                "SA-段-C1-1",
                "SA-段-C1-2",
                "SA-段-C3-33"
            ),
            (
                "Unit 6 A Day in the Life / Section B",
                "句子跟读",
                10,
                "SB句子1",
                "SB句子2",
                "SB句子10"
            ),
            (
                "Unit 6 A Day in the Life / Section B",
                "语篇跟读",
                22,
                "SB语篇1",
                "SB语篇2",
                "SB语篇22"
            ),
            (
                "Unit 6 A Day in the Life / Reading Plus",
                "语篇跟读",
                18,
                "RP语篇1",
                "RP语篇2",
                "RP语篇18"
            ),
        ]
    );
    assert_eq!(parsed.manuscript.segments.len(), 93);
    // Reading Plus 正文按原句保留，时间与特殊字符不丢。
    assert!(
        parsed
            .manuscript
            .segments
            .iter()
            .any(|segment| segment.text.contains("6:30 pm"))
    );
    assert!(
        parsed
            .manuscript
            .segments
            .iter()
            .any(|segment| segment.text.contains("4:00 am"))
    );
    // 中文翻译行挂回对应英文句子。
    let sentence = &review.groups[0].groups[0].entries[0];
    assert_eq!(sentence.translation.as_deref(), Some("现在几点了？"));
    Ok(())
}

// 基线：旧版 question_types 解析器实跑输出（examples/baselines）。
#[test]
fn real_textbook_u2_sample_matches_the_legacy_baseline() -> Result<()> {
    use anyhow::Context;
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    let baseline: serde_json::Value =
        serde_json::from_str(
            &std::fs::read_to_string(root.join(
                "baselines/parse/20260830-listening-choice-questions/docs/课文跟读-7上U2.json",
            ))
            .context("读取课文 U2 基线失败")?,
        )?;
    let legacy = &baseline["parse_results"][0];
    let mut expected: std::collections::BTreeMap<String, usize> = Default::default();
    for item in legacy["items"].as_array().context("基线缺少条目")? {
        *expected
            .entry(item["category"].as_str().unwrap_or_default().to_owned())
            .or_default() += 1;
    }

    let file = "课文跟读-7上U2.docx";
    let parsed = crate::source::parse(
        &root.join("documents").join(file),
        file.to_owned(),
        wordtts_protocol::SourceFormat::Docx,
    )?;
    let review = parsed
        .manuscript
        .review
        .ok_or_else(|| anyhow::anyhow!("{file} 未生成课文结构"))?;
    fn count_materials(group: &ReviewGroup) -> usize {
        group
            .entries
            .iter()
            .flat_map(|entry| &entry.materials)
            .count()
            + group.groups.iter().map(count_materials).sum::<usize>()
    }
    let mut actual: std::collections::BTreeMap<String, usize> = Default::default();
    for chapter in &review.groups {
        for group in &chapter.groups {
            *actual.entry(group.title.clone()).or_default() += count_materials(group);
        }
    }
    assert_eq!(actual, expected);
    Ok(())
}
