use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

use super::{
    Major, Paragraph, UNIT, answer_label, is_paper_title, scoring_annotation, script_label,
};

static ORDINAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:第\s*[一二三四五六七八九十百0-9０-９]+\s*[大部]?题\s*[、.．)）:：]?|[一二三四五六七八九十百0-9０-９]+\s*[、.．)）:：])\s*").unwrap()
});
static SECTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^第\s*([一二三四五六七八九十百0-9０-９]+)\s*节\s*[：:]?\s*").unwrap()
});
// 旧版 text_utils.is_major_section_heading 的 ``Section\\s+[A-Z]\\b`` 分支。
static LATIN_SECTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^Section\s+[A-Z]\b").unwrap());
static TYPE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^(听后记录并转述信息|信息转述及询问信息|信息转述和询问信息|信息转述及询问|",
        r"短文复述及提问|听后记录|听后选择|听后应答|听句应答|听对话应答|模仿朗读|",
        r"听后转述|信息获取|听选信息|回答问题|信息转述|短文复述|询问信息|提问|课文跟读|词汇)",
        r"(?:题型|试题|题)?"
    ))
    .unwrap()
});
static CHINESE_ORDINAL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*[一二三四五六七八九十百]+\s*[、.．)]\s*\S").unwrap());
static SCORE_NOTE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:共\s*[一二两三四五六七八九十百0-9０-９]+\s*(?:小题|道题|题|节|分)|(?:满分|总分|每小?题)\s*[0-9０-９]+(?:[.．][0-9０-９]+)?\s*分)",
    )
    .unwrap()
});
const INSTRUCTION_PREFIXES: [&str; 9] =
    ["请", "根据", "听", "现在", "你", "每", "将", "填写", "回答"];

fn chinese_ordinal_boundary(text: &str) -> bool {
    CHINESE_ORDINAL.is_match(text) && {
        let title = after_ordinal(text.trim());
        !title.is_empty()
            && !INSTRUCTION_PREFIXES
                .iter()
                .any(|prefix| title.starts_with(prefix))
    }
}

pub(super) struct Heading {
    pub start: usize,
    pub kind: Major,
    pub label: &'static str,
    pub keep_in_body: bool,
    pub unrecognized_section: bool,
}

pub(super) fn section(text: &str) -> Option<(&str, &str)> {
    let text = after_ordinal(text.trim());
    let prefix = SECTION.captures(text)?;
    Some((prefix.get(1)?.as_str(), text[prefix.get(0)?.end()..].trim()))
}

pub(super) fn headings(paragraphs: &[Paragraph]) -> Vec<Heading> {
    let mut headings = Vec::new();
    let mut parent = None;
    for (start, paragraph) in paragraphs.iter().enumerate().filter(|(_, p)| !p.table) {
        let text = paragraph.text.trim();
        if is_paper_title(text) || UNIT.is_match(text) {
            parent = None;
        }
        if LATIN_SECTION.is_match(text) {
            headings.push(Heading {
                start,
                kind: Major::Other,
                label: "",
                keep_in_body: false,
                unrecognized_section: false,
            });
            parent = None;
            continue;
        }
        let section = section(text);
        let title = section.map_or_else(|| after_ordinal(text), |(_, name)| name);
        let unrecognized_section = unrecognized_section(text, title);
        let Some((kind, label, subsection)) =
            classify(title, section.is_some() || ORDINAL.is_match(text))
        else {
            // 旧版 is_major_section_heading：任何“第X节”都是边界；中文序号
            // 标题只要不像操作提示也切组。听后应答/听后记录由本组解析器自己
            // 分第一节/第二节，不能让通用边界提前截断。
            let internal_section = section.is_some_and(|(number, _)| {
                matches!(number, "一" | "1" | "１" | "二" | "2" | "２")
                    && matches!(parent, Some(Major::Response) | Some(Major::RecordRetelling))
            });
            if (!internal_section && section.is_some())
                || chinese_ordinal_boundary(text)
                || unrecognized_section
            {
                headings.push(Heading {
                    start,
                    kind: Major::Other,
                    label: "",
                    keep_in_body: false,
                    unrecognized_section,
                });
                parent = None;
            }
            continue;
        };
        let nested = subsection
            && (parent == Some(kind)
                || (parent == Some(Major::RecordRetelling)
                    && kind == Major::InfoRetellingAsk
                    && title.starts_with("信息转述")));
        if nested {
            continue;
        }
        headings.push(Heading {
            start,
            kind,
            label,
            keep_in_body: subsection,
            unrecognized_section: kind == Major::Other && unrecognized_section,
        });
        parent = Some(kind);
    }
    headings
}

fn unrecognized_section(text: &str, title: &str) -> bool {
    let numbered = CHINESE_ORDINAL.is_match(text)
        || ORDINAL
            .find(text)
            .is_some_and(|ordinal| ordinal.as_str().contains("大题"));
    numbered
        && title.chars().count() <= 95
        && !is_paper_title(text)
        && answer_label(title).is_none()
        && script_label(title).is_none()
        && (SCORE_NOTE.is_match(title)
            || [
                "听后填空",
                "听力填空",
                "看图说话",
                "情景问答",
                "口语表达",
                "短文朗读",
            ]
            .iter()
            .any(|name| title.starts_with(name)))
}

fn after_ordinal(text: &str) -> &str {
    ORDINAL.find(text).map_or(text, |m| &text[m.end()..])
}

// 答案区在下一大题标题处结束，避免后续题号被算成本节答案。
pub(super) fn is_major_boundary(text: &str) -> bool {
    let text = text.trim();
    is_paper_title(text)
        || UNIT.is_match(text)
        || LATIN_SECTION.is_match(text)
        || section(text).is_some()
        || classify(after_ordinal(text), ORDINAL.is_match(text)).is_some()
        || chinese_ordinal_boundary(text)
        || unrecognized_section(text, after_ordinal(text))
}

fn classify(title: &str, numbered: bool) -> Option<(Major, &'static str, bool)> {
    let matched = TYPE.captures(title)?;
    let suffix = title[matched.get(0)?.end()..].trim();
    let suffix = if numbered {
        suffix
            .strip_prefix(['。', '.', '．'])
            .unwrap_or(suffix)
            .trim_start()
    } else {
        suffix
    };
    // 序号可以区分大题的题量说明与正文中的分值注记。
    if !(suffix.is_empty()
        || suffix.starts_with(['(', '（', '【', '：', ':'])
        || (numbered
            && SCORE_NOTE
                .find(suffix)
                .is_some_and(|note| note.start() == 0)))
    {
        return None;
    }
    Some(match matched.get(1)?.as_str() {
        "听后选择" => (Major::Selection, "听后选择", false),
        "听后应答" => (Major::Response, "听后应答", false),
        "听句应答" | "听对话应答" => (Major::Response, "听后应答", true),
        "模仿朗读" => (Major::Imitation, "模仿朗读", false),
        "听后转述" => (Major::Retelling, "听后转述", false),
        "听后记录并转述信息" => (Major::RecordRetelling, "听后记录并转述信息", false),
        "听后记录" => (Major::RecordRetelling, "听后记录并转述信息", true),
        "信息获取" => (Major::InfoAcquisition, "信息获取", false),
        "听选信息" | "回答问题" => (Major::InfoAcquisition, "信息获取", true),
        "信息转述及询问信息" | "信息转述及询问" | "信息转述和询问信息" | "短文复述及提问" => {
            (Major::InfoRetellingAsk, "信息转述及询问", false)
        }
        "信息转述" | "短文复述" | "询问信息" | "提问" => {
            (Major::InfoRetellingAsk, "信息转述及询问", true)
        }
        _ => (Major::Other, "", false),
    })
}

pub(super) fn template_section(name: &str) -> Option<Major> {
    let name = name.trim();
    let name = ["-新题型", "-新", "（新题型）", "(新题型)"]
        .into_iter()
        .find_map(|suffix| name.strip_suffix(suffix))
        .unwrap_or(name)
        .trim();
    match name {
        "听选信息+回答问题" => Some(Major::InfoAcquisition),
        "信息转述+询问信息" | "短文复述+提问" => Some(Major::InfoRetellingAsk),
        "听后记录+信息转述" => Some(Major::RecordRetelling),
        "完形填空" | "完型填空" | "阅读理解" | "语法填空" => Some(Major::Other),
        _ => classify(name, false).and_then(|(kind, _, subsection)| (!subsection).then_some(kind)),
    }
}

pub(super) fn split_markers(paragraphs: &[Paragraph]) -> Cow<'_, [Paragraph]> {
    let offsets = |paragraph: &Paragraph| {
        paragraph
            .text
            .match_indices('\n')
            .filter_map(|(index, _)| {
                let remainder = &paragraph.text[index + 1..];
                let line = remainder.lines().next()?;
                (answer_label(line).is_some()
                    || script_label(line).is_some()
                    || scoring_annotation(line).is_some())
                .then_some(index + 1)
            })
            .collect::<Vec<_>>()
    };
    if !paragraphs.iter().any(|p| !offsets(p).is_empty()) {
        return Cow::Borrowed(paragraphs);
    }
    let mut parts = Vec::new();
    for paragraph in paragraphs {
        let mut starts = offsets(paragraph);
        if starts.is_empty() {
            parts.push(paragraph.clone());
            continue;
        }
        starts.insert(0, 0);
        starts.push(paragraph.text.len());
        for range in starts.windows(2) {
            let raw = &paragraph.text[range[0]..range[1]];
            let value = raw.trim();
            if value.is_empty() {
                continue;
            }
            let start = range[0] + raw.len() - raw.trim_start().len();
            let end = start + value.len();
            let mut part = paragraph.clone();
            part.text = value.to_owned();
            part.heading &= range[0] == 0;
            part.heading_format &= range[0] == 0;
            part.automatic_number &= range[0] == 0;
            part.marked_red = paragraph
                .marked_red
                .iter()
                .filter_map(|mark| {
                    let left = mark.start.max(start);
                    let right = mark.end.min(end);
                    (left < right).then(|| (left - start)..(right - start))
                })
                .collect();
            parts.push(part);
        }
    }
    Cow::Owned(parts)
}
